use std::io;
#[cfg(test)]
use std::io::Write;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tracing::{debug, warn};
use wg_core::handle::{CancelSignal, OwnedWinHandle};
use wg_core::security::current_user_security_attributes;
use wg_core::ipc::{
    decode_line, encode_line, IpcRequest, IpcResponse, ipc_pipe_name, MAX_IPC_MESSAGE_BYTES,
};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_MORE_DATA, ERROR_NO_DATA, ERROR_PIPE_BUSY,
    ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForMultipleObjects};

const PIPE_BUF_SIZE: u32 = 64 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(3);

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn win_code(err: &windows::core::Error) -> u32 {
    let hr = err.code().0 as u32;
    if (hr & 0xFFFF_0000) == 0x8007_0000 {
        hr & 0xFFFF
    } else {
        hr
    }
}

fn create_manual_event() -> io::Result<OwnedWinHandle> {
    let raw = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
        .map_err(|e| io::Error::from_raw_os_error(win_code(&e) as i32))?;
    OwnedWinHandle::from_win32(raw)
}

fn create_pipe_instance(pipe_name_wide: &[u16]) -> io::Result<OwnedWinHandle> {
    let sa = current_user_security_attributes();
    let raw = unsafe {
        CreateNamedPipeW(
            PCWSTR(pipe_name_wide.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            PIPE_BUF_SIZE,
            PIPE_BUF_SIZE,
            1000,
            sa.as_ref().map(|g| g.as_ptr()),
        )
    };
    OwnedWinHandle::from_win32(raw)
}

fn cancel_and_drain(pipe: &OwnedWinHandle, ov: &OVERLAPPED) {
    let _ = unsafe { CancelIoEx(pipe.as_win32(), Some(ov)) };
    let mut transferred = 0u32;
    let _ = unsafe { GetOverlappedResult(pipe.as_win32(), ov, &mut transferred, true) };
}

enum WaitOutcome {
    Ready,
    Cancelled,
    TimedOut,
    Failed(io::Error),
}

fn wait_overlapped(
    pipe: &OwnedWinHandle,
    ov: &OVERLAPPED,
    ov_event: &OwnedWinHandle,
    cancel: &CancelSignal,
    timeout_ms: u32,
) -> WaitOutcome {
    let handles = [cancel.event_handle(), ov_event.as_win32()];
    let rc = unsafe { WaitForMultipleObjects(&handles, false, timeout_ms) };
    if rc == WAIT_OBJECT_0 {
        cancel_and_drain(pipe, ov);
        WaitOutcome::Cancelled
    } else if rc.0 == WAIT_OBJECT_0.0 + 1 {
        WaitOutcome::Ready
    } else if rc == WAIT_TIMEOUT {
        cancel_and_drain(pipe, ov);
        WaitOutcome::TimedOut
    } else if rc == WAIT_FAILED {
        let err = io::Error::last_os_error();
        cancel_and_drain(pipe, ov);
        WaitOutcome::Failed(err)
    } else {
        cancel_and_drain(pipe, ov);
        WaitOutcome::Cancelled
    }
}

fn connect_client(
    pipe: &OwnedWinHandle,
    ov_event: &OwnedWinHandle,
    cancel: &CancelSignal,
) -> io::Result<bool> {
    if cancel.is_cancelled() {
        return Ok(false);
    }
    let _ = unsafe { ResetEvent(ov_event.as_win32()) };
    let ov = OVERLAPPED {
        hEvent: ov_event.as_win32(),
        ..Default::default()
    };

    match unsafe { ConnectNamedPipe(pipe.as_win32(), Some(&ov as *const _ as *mut _)) } {
        Ok(()) => Ok(true),
        Err(err) => {
            let code = win_code(&err);
            if code == ERROR_PIPE_CONNECTED.0 {
                Ok(true)
            } else if code == ERROR_IO_PENDING.0 {
                match wait_overlapped(pipe, &ov, ov_event, cancel, u32::MAX) {
                    WaitOutcome::Ready => {
                        let mut dummy = 0u32;
                        unsafe { GetOverlappedResult(pipe.as_win32(), &ov, &mut dummy, false) }
                            .map(|_| true)
                            .map_err(|e| io::Error::from_raw_os_error(win_code(&e) as i32))
                    }
                    WaitOutcome::Cancelled | WaitOutcome::TimedOut => Ok(false),
                    WaitOutcome::Failed(e) => Err(e),
                }
            } else {
                Err(io::Error::from_raw_os_error(code as i32))
            }
        }
    }
}

fn read_line_overlapped(
    pipe: &OwnedWinHandle,
    ov_event: &OwnedWinHandle,
    cancel: &CancelSignal,
    timeout: Duration,
) -> io::Result<Option<String>> {
    let deadline = Instant::now() + timeout;
    let mut acc: Vec<u8> = Vec::with_capacity(512);
    let mut chunk = [0u8; 4096];

    loop {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "IPC read timed out",
            ));
        }

        let _ = unsafe { ResetEvent(ov_event.as_win32()) };
        let ov = OVERLAPPED {
            hEvent: ov_event.as_win32(),
            ..Default::default()
        };
        let mut bytes_read = 0u32;
        let read_res = unsafe {
            ReadFile(
                pipe.as_win32(),
                Some(&mut chunk),
                Some(&mut bytes_read),
                Some(&ov as *const _ as *mut _),
            )
        };

        let n = match read_res {
            Ok(()) => bytes_read as usize,
            Err(err) => {
                let code = win_code(&err);
                if code == ERROR_IO_PENDING.0 {
                    let wait_ms = rem.as_millis().min((u32::MAX - 1) as u128).max(1) as u32;
                    match wait_overlapped(pipe, &ov, ov_event, cancel, wait_ms) {
                        WaitOutcome::Ready => {
                            let mut transferred = 0u32;
                            match unsafe {
                                GetOverlappedResult(pipe.as_win32(), &ov, &mut transferred, false)
                            } {
                                Ok(()) => transferred as usize,
                                Err(e) => {
                                    let ec = win_code(&e);
                                    if ec == ERROR_BROKEN_PIPE.0 || ec == ERROR_NO_DATA.0 {
                                        break;
                                    }
                                    if ec == ERROR_MORE_DATA.0 {
                                        transferred as usize
                                    } else {
                                        return Err(io::Error::from_raw_os_error(ec as i32));
                                    }
                                }
                            }
                        }
                        WaitOutcome::Cancelled => return Ok(None),
                        WaitOutcome::TimedOut => {
                            return Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                "IPC read timed out",
                            ));
                        }
                        WaitOutcome::Failed(e) => return Err(e),
                    }
                } else if code == ERROR_BROKEN_PIPE.0 || code == ERROR_NO_DATA.0 {
                    break;
                } else if code == ERROR_MORE_DATA.0 {
                    bytes_read as usize
                } else {
                    return Err(io::Error::from_raw_os_error(code as i32));
                }
            }
        };

        if n == 0 {
            break;
        }
        acc.extend_from_slice(&chunk[..n]);
        if acc.len() > MAX_IPC_MESSAGE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "IPC message exceeds limit",
            ));
        }
        if let Some(pos) = acc.iter().position(|&b| b == b'\n') {
            acc.truncate(pos + 1);
            let s = String::from_utf8(acc)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            return Ok(Some(s));
        }
    }

    if acc.is_empty() {
        Ok(None)
    } else {
        let s =
            String::from_utf8(acc).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok(Some(s))
    }
}

fn write_all_overlapped(
    pipe: &OwnedWinHandle,
    ov_event: &OwnedWinHandle,
    cancel: &CancelSignal,
    data: &[u8],
    timeout: Duration,
) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    let mut written_total = 0usize;

    while written_total < data.len() {
        if cancel.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "IPC cancelled"));
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "IPC write timed out",
            ));
        }

        let _ = unsafe { ResetEvent(ov_event.as_win32()) };
        let ov = OVERLAPPED {
            hEvent: ov_event.as_win32(),
            ..Default::default()
        };
        let mut bytes_written = 0u32;
        let res = unsafe {
            WriteFile(
                pipe.as_win32(),
                Some(&data[written_total..]),
                Some(&mut bytes_written),
                Some(&ov as *const _ as *mut _),
            )
        };

        let n = match res {
            Ok(()) => bytes_written as usize,
            Err(err) => {
                let code = win_code(&err);
                if code == ERROR_IO_PENDING.0 {
                    let wait_ms = rem.as_millis().min((u32::MAX - 1) as u128).max(1) as u32;
                    match wait_overlapped(pipe, &ov, ov_event, cancel, wait_ms) {
                        WaitOutcome::Ready => {
                            let mut transferred = 0u32;
                            unsafe {
                                GetOverlappedResult(pipe.as_win32(), &ov, &mut transferred, false)
                            }
                            .map_err(|e| io::Error::from_raw_os_error(win_code(&e) as i32))?;
                            transferred as usize
                        }
                        WaitOutcome::Cancelled => {
                            return Err(io::Error::new(
                                io::ErrorKind::Interrupted,
                                "IPC cancelled",
                            ));
                        }
                        WaitOutcome::TimedOut => {
                            return Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                "IPC write timed out",
                            ));
                        }
                        WaitOutcome::Failed(e) => return Err(e),
                    }
                } else {
                    return Err(io::Error::from_raw_os_error(code as i32));
                }
            }
        };

        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "IPC write returned 0 bytes",
            ));
        }
        written_total += n;
    }

    Ok(())
}

pub struct IpcServer {
    cancel: CancelSignal,
    worker: Option<JoinHandle<()>>,
}

impl IpcServer {
    pub fn start(
        cancel: CancelSignal,
        handler: impl Fn(IpcRequest) -> IpcResponse + Send + Sync + 'static,
    ) -> io::Result<Self> {
        Self::start_named(ipc_pipe_name(), cancel, handler)
    }

    fn start_named(
        pipe_name: String,
        cancel: CancelSignal,
        handler: impl Fn(IpcRequest) -> IpcResponse + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let handler = Arc::new(handler);
        let cancel_bg = cancel.clone();
        let worker = thread::Builder::new()
            .name("wg-ipc-server".to_string())
            .spawn(move || server_loop(&pipe_name, cancel_bg, handler))?;
        Ok(Self {
            cancel,
            worker: Some(worker),
        })
    }

    pub fn stop(&mut self) {
        self.cancel.cancel();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn server_loop(
    pipe_name: &str,
    cancel: CancelSignal,
    handler: Arc<dyn Fn(IpcRequest) -> IpcResponse + Send + Sync>,
) {
    let pipe_wide = to_wide_null(pipe_name);
    let ov_event = match create_manual_event() {
        Ok(e) => e,
        Err(err) => {
            warn!(error = %err, "failed to create IPC overlapped event");
            return;
        }
    };

    let mut current_pipe: Option<OwnedWinHandle> = None;

    while !cancel.is_cancelled() {
        let pipe = match current_pipe.take() {
            Some(p) => p,
            None => match create_pipe_instance(&pipe_wide) {
                Ok(p) => p,
                Err(err) => {
                    warn!(error = %err, "CreateNamedPipeW failed; backing off");
                    if cancel.wait_timeout(Duration::from_millis(200)) {
                        break;
                    }
                    continue;
                }
            },
        };

        let connected = match connect_client(&pipe, &ov_event, &cancel) {
            Ok(c) => c,
            Err(err) => {
                debug!(error = %err, "ConnectNamedPipe error");
                continue;
            }
        };

        // Pre-create the next listening instance before handling/closing `pipe` so rapid
        // back-to-back clients never hit ERROR_FILE_NOT_FOUND between requests.
        if !cancel.is_cancelled() {
            match create_pipe_instance(&pipe_wide) {
                Ok(next) => current_pipe = Some(next),
                Err(err) => warn!(error = %err, "failed to pre-create standby IPC pipe instance"),
            }
        }

        if !connected || cancel.is_cancelled() {
            let _ = unsafe { DisconnectNamedPipe(pipe.as_win32()) };
            continue;
        }

        match read_line_overlapped(&pipe, &ov_event, &cancel, IO_TIMEOUT) {
            Ok(Some(line)) => {
                let response = match decode_line::<IpcRequest>(&line) {
                    Ok(req) => handler(req),
                    Err(err) => IpcResponse::Error(format!("invalid IPC request: {err}")),
                };
                if let Ok(encoded) = encode_line(&response) {
                    if write_all_overlapped(
                        &pipe,
                        &ov_event,
                        &cancel,
                        encoded.as_bytes(),
                        IO_TIMEOUT,
                    )
                    .is_ok()
                    {
                        // Drain outbound pipe buffer before disconnecting so clients never see len=0.
                        let _ = unsafe { FlushFileBuffers(pipe.as_win32()) };
                    }
                }
            }
            Ok(None) => {}
            Err(err) => {
                debug!(error = %err, "IPC read failed");
            }
        }

        let _ = unsafe { DisconnectNamedPipe(pipe.as_win32()) };
    }
    drop(current_pipe);

    debug!("IPC server loop exited");
}

#[cfg(test)]
struct SyncPipeIo(OwnedWinHandle);

#[cfg(test)]
impl io::Read for SyncPipeIo {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut n = 0u32;
        match unsafe { ReadFile(self.0.as_win32(), Some(buf), Some(&mut n), None) } {
            Ok(()) => Ok(n as usize),
            Err(err) => {
                let code = win_code(&err);
                if code == ERROR_BROKEN_PIPE.0 || code == ERROR_NO_DATA.0 {
                    Ok(0)
                } else if code == ERROR_MORE_DATA.0 {
                    Ok(n as usize)
                } else {
                    Err(io::Error::from_raw_os_error(code as i32))
                }
            }
        }
    }
}

#[cfg(test)]
impl Write for SyncPipeIo {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut n = 0u32;
        unsafe { WriteFile(self.0.as_win32(), Some(buf), Some(&mut n), None) }
            .map(|_| n as usize)
            .map_err(|e| io::Error::from_raw_os_error(win_code(&e) as i32))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
fn open_pipe_client(pipe_name: &str, timeout_ms: u32) -> Result<OwnedWinHandle, String> {
    open_pipe_client_mode(pipe_name, timeout_ms, false)
}

fn open_pipe_client_mode(
    pipe_name: &str,
    timeout_ms: u32,
    overlapped: bool,
) -> Result<OwnedWinHandle, String> {
    let pipe_wide = to_wide_null(pipe_name);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
    let flags = if overlapped {
        FILE_FLAG_OVERLAPPED
    } else {
        Default::default()
    };

    loop {
        match unsafe {
            CreateFileW(
                PCWSTR(pipe_wide.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                flags,
                None,
            )
        } {
            Ok(raw) => {
                return OwnedWinHandle::from_win32(raw)
                    .map_err(|e| format!("封装 IPC 管道句柄失败: {e}"));
            }
            Err(err) => {
                let code = win_code(&err);
                let rem = deadline.saturating_duration_since(Instant::now());
                if code == ERROR_PIPE_BUSY.0 && !rem.is_zero() {
                    let wait_ms = rem.as_millis().clamp(20, 200) as u32;
                    let _ = unsafe { WaitNamedPipeW(PCWSTR(pipe_wide.as_ptr()), wait_ms) };
                    continue;
                }
                return Err(format!("连接 WatchGame 守护进程失败 (code={code}): {err}"));
            }
        }
    }
}

/// Send one NDJSON IPC request over `\\.\pipe\WatchGame_IPC_v1` and receive one response.
pub fn send_request(req: &IpcRequest, timeout_ms: u32) -> Result<IpcResponse, String> {
    send_request_to(&ipc_pipe_name(), req, timeout_ms)
}

fn send_request_to(
    pipe_name: &str,
    req: &IpcRequest,
    timeout_ms: u32,
) -> Result<IpcResponse, String> {
    // Use overlapped I/O for BOTH write and read: previously timeout_ms only bounded Connect(),
    // while a stalled server caused ReadFile on a synchronous handle to block forever (freezing
    // the UI IPC worker and preventing UI shutdown).
    let budget = Duration::from_millis(timeout_ms.max(50) as u64);
    let start = Instant::now();
    let handle = open_pipe_client_mode(pipe_name, timeout_ms, true)?;
    let cancel = CancelSignal::new().map_err(|e| format!("创建 IPC 取消事件失败: {e}"))?;
    let ov_event = create_manual_event().map_err(|e| format!("创建 IPC 完成事件失败: {e}"))?;
    let line = encode_line(req).map_err(|e| format!("编码 IPC 请求失败: {e}"))?;
    let line = line.as_bytes();

    let remaining = |start: Instant, budget: Duration| budget.saturating_sub(start.elapsed());
    write_all_overlapped(&handle, &ov_event, &cancel, line, remaining(start, budget))
        .map_err(|e| format!("发送 IPC 请求失败: {e}"))?;
    match read_line_overlapped(&handle, &ov_event, &cancel, remaining(start, budget)) {
        Ok(Some(text)) => decode_line::<IpcResponse>(&text)
            .map_err(|e| format!("解析 IPC 响应失败: {e}")),
        Ok(None) => Err("守护进程提前关闭了 IPC 连接".to_string()),
        Err(err) => Err(format!("读取 IPC 响应失败: {err}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;
    use wg_core::ipc::{read_message, write_message};
    use std::time::{SystemTime, UNIX_EPOCH};
    use wg_core::model::MetricsSnapshot;

    fn unique_pipe_name() -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!(
            r"\\.\pipe\WatchGame_IPC_Test_{}_{nanos}",
            std::process::id()
        )
    }

    #[test]
    fn named_pipe_preserves_responses_including_delayed_reads() {
        let pipe_name = unique_pipe_name();
        let cancel = CancelSignal::new().expect("cancel signal");
        let cancel_for_handler = cancel.clone();
        let mut server = IpcServer::start_named(pipe_name.clone(), cancel, move |req| match req {
            IpcRequest::Ping => IpcResponse::Pong {
                pid: 42,
                is_elevated: false,
                uptime_secs: 7,
            },
            IpcRequest::GetSnapshot => {
                let mut snap = MetricsSnapshot::default();
                snap.cpu.model_name = "Test CPU i7-12700H".to_string();
                IpcResponse::Snapshot(snap)
            }
            IpcRequest::Shutdown => {
                let c = cancel_for_handler.clone();
                let _ = thread::spawn(move || {
                    thread::sleep(Duration::from_millis(30));
                    c.cancel();
                });
                IpcResponse::Ack
            }
            _ => IpcResponse::Ack,
        })
        .expect("start test ipc server");

        // Wait briefly for CreateNamedPipeW to bind.
        thread::sleep(Duration::from_millis(50));

        for i in 0..10 {
            let pong = send_request_to(&pipe_name, &IpcRequest::Ping, 2000)
                .unwrap_or_else(|e| panic!("ping #{i} failed: {e}"));
            assert!(
                matches!(
                    pong,
                    IpcResponse::Pong {
                        pid: 42,
                        is_elevated: false,
                        uptime_secs: 7
                    }
                ),
                "unexpected ping response: {pong:?}"
            );

            let snap = send_request_to(&pipe_name, &IpcRequest::GetSnapshot, 2000)
                .unwrap_or_else(|e| panic!("snapshot #{i} failed: {e}"));
            match snap {
                IpcResponse::Snapshot(s) => assert_eq!(s.cpu.model_name, "Test CPU i7-12700H"),
                other => panic!("unexpected snapshot response: {other:?}"),
            }
        }

        // Delayed client read: simulates .NET client pausing between WriteLine and ReadLine.
        // Without FlushFileBuffers before DisconnectNamedPipe, the kernel drops the bytes.
        let handle = open_pipe_client(&pipe_name, 2000).expect("open delayed client pipe");
        let mut io = SyncPipeIo(handle);
        write_message(&mut io, &IpcRequest::Ping).expect("write delayed ping");
        thread::sleep(Duration::from_millis(120));
        let mut reader = BufReader::new(io);
        let resp: Option<IpcResponse> = read_message(&mut reader).expect("read delayed ping");
        assert!(matches!(resp, Some(IpcResponse::Pong { pid: 42, .. })));

        // Shutdown must deliver Ack cleanly before server exits.
        let ack = send_request_to(&pipe_name, &IpcRequest::Shutdown, 2000)
            .expect("shutdown request failed");
        assert!(
            matches!(ack, IpcResponse::Ack),
            "expected Ack for Shutdown, got: {ack:?}"
        );

        server.stop();
    }

    #[test]
    fn send_request_times_out_when_handler_stalls() {
        let pipe_name = format!("{}_timeout_{}", unique_pipe_name(), std::process::id());
        let cancel = CancelSignal::new().expect("cancel");
        let mut server = IpcServer::start_named(pipe_name.clone(), cancel.clone(), move |req| match req {
            IpcRequest::Ping => {
                thread::sleep(Duration::from_millis(900));
                IpcResponse::Pong { pid: 1, is_elevated: false, uptime_secs: 0 }
            }
            _ => IpcResponse::Ack,
        })
        .expect("start timeout test server");
        thread::sleep(Duration::from_millis(50));

        let t0 = Instant::now();
        let res = send_request_to(&pipe_name, &IpcRequest::Ping, 200);
        let elapsed = t0.elapsed();
        assert!(res.is_err(), "expected timeout error, got {res:?}");
        assert!(
            elapsed < Duration::from_millis(800),
            "send_request_to ignored timeout_ms and blocked for {elapsed:?}"
        );

        // Cancel server so its sleep finishes quickly? Handler sleep is bounded at 900ms;
        // server.stop() waits for the handler to return and sees cancel on ConnectNamedPipe.
        cancel.cancel();
        server.stop();
    }

    #[test]
    fn consecutive_overlapped_client_requests_succeed_under_pressure() {
        let pipe_name = unique_pipe_name();
        let cancel = CancelSignal::new().expect("cancel");
        let mut server = IpcServer::start_named(pipe_name.clone(), cancel, move |req| match req {
            IpcRequest::Ping => IpcResponse::Pong {
                pid: std::process::id(),
                is_elevated: true,
                uptime_secs: 99,
            },
            _ => IpcResponse::Ack,
        })
        .expect("start overlapped client server");
        thread::sleep(Duration::from_millis(50));

        for _ in 0..30 {
            let r = send_request_to(&pipe_name, &IpcRequest::Ping, 1500)
                .expect("overlapped ping should succeed");
            assert!(matches!(r, IpcResponse::Pong { is_elevated: true, .. }));
        }
        server.stop();
    }
}
