use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};
use wg_core::model::{EtwStatus, RenderApi};
use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SUCCESS, ERROR_WMI_INSTANCE_NOT_FOUND};
use windows::Win32::System::Diagnostics::Etw::{
    CloseTrace, ControlTraceW, EnableTraceEx2, OpenTraceW, ProcessTrace, StartTraceW,
    CONTROLTRACE_HANDLE, EVENT_CONTROL_CODE_ENABLE_PROVIDER, EVENT_RECORD,
    EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_LOGFILEW, EVENT_TRACE_PROPERTIES,
    EVENT_TRACE_REAL_TIME_MODE, PROCESSTRACE_HANDLE, PROCESS_TRACE_MODE_EVENT_RECORD,
    PROCESS_TRACE_MODE_REAL_TIME, TRACE_LEVEL_INFORMATION, WNODE_FLAG_TRACED_GUID,
};

use crate::tracker::{qpc_to_ns, query_qpc_frequency, FpsTracker};

/// Fixed ETW real-time trace session name used by WatchGame.
pub const ETW_SESSION_NAME: &str = "WatchGame_ETW_Session";

/// Sentinel invalid consumer handle (`(TRACEHANDLE)-1`).
pub const INVALID_PROCESSTRACE_HANDLE: u64 = u64::MAX;

/// `Microsoft-Windows-DXGI` (`{CA11C036-0102-4A2D-A6AD-F03CFED5D3C9}`).
pub const DXGI_PROVIDER_GUID: GUID = GUID::from_u128(0xCA11_C036_0102_4A2D_A6AD_F03C_FED5_D3C9);

/// `Microsoft-Windows-D3D9` (`{783ACA0A-790E-4D7F-8451-AA850511C6B9}`).
pub const D3D9_PROVIDER_GUID: GUID = GUID::from_u128(0x783A_CA0A_790E_4D7F_8451_AA85_0511_C6B9);

/// `Microsoft-Windows-DxgKrnl` (`{802EC45A-1E99-4B83-9920-87C98277BA9D}`).
pub const DXGKRNL_PROVIDER_GUID: GUID = GUID::from_u128(0x802E_C45A_1E99_4B83_9920_87C9_8277_BA9D);

/// `Microsoft-Windows-Dwm-Core` (`{9E9BBA3C-2E38-40CB-99F4-9E8281425164}`).
pub const DWM_CORE_PROVIDER_GUID: GUID = GUID::from_u128(0x9E9B_BA3C_2E38_40CB_99F4_9E82_8142_5164);

// Event IDs verified via `wevtutil gp <provider> /ge:true` on Windows 11 Build 28000:
pub const EVENT_ID_DXGI_PRESENT_START: u16 = 42;
pub const EVENT_ID_DXGI_PRESENT_STOP: u16 = 43;
pub const EVENT_ID_DXGI_PRESENT_MPO_START: u16 = 55;
pub const EVENT_ID_DXGI_PRESENT_MPO_STOP: u16 = 56;
pub const EVENT_ID_D3D9_PRESENT_START: u16 = 1;
pub const EVENT_ID_D3D9_PRESENT_STOP: u16 = 2;
pub const EVENT_ID_DXGKRNL_PRESENT: u16 = 184;
pub const EVENT_ID_DWM_SCHEDULE_PRESENT_START: u16 = 15;
pub const EVENT_ID_DWM_DXGI_PRESENT_SUCCEEDED: u16 = 141;
pub const EVENT_ID_DWM_OVERLAY_PRESENT_START: u16 = 223;
pub const EVENT_ID_DWM_PRESENT: u16 = 304;

// Provider keywords (verified via `wevtutil`):
const KW_DXGI_EVENTS: u64 = 0x0000_0000_0000_0002;
const KW_D3D9_EVENTS: u64 = 0x0000_0000_0000_0002;
const KW_DXGKRNL_PRESENT: u64 = 0x0000_0000_0800_0000;
const KW_DWM_SCHEDULE: u64 = 0x0000_0000_0000_0080;

const WNODE_CLIENT_CONTEXT_QPC: u32 = 1;

/// Classified ETW event action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EtwEventKind {
    /// Primary swapchain present start event (DXGI 42/55, D3D9 1).
    FramePresent { api: RenderApi },
    /// Kernel-level fallback present event (DxgKrnl 184), deduplicated per PID against DXGI/D3D9.
    FallbackPresent { api: RenderApi },
    /// DWM compositor present event tracked only as diagnostic counter.
    DwmPresent,
    /// Ignored event (including Stop events 43/56/2 to prevent double-counting).
    Ignored,
}

/// Pure classifier mapping `(ProviderId, EventId)` to [`EtwEventKind`].
#[inline]
pub fn classify_etw_event(provider_id: &GUID, event_id: u16) -> EtwEventKind {
    if *provider_id == DXGI_PROVIDER_GUID {
        match event_id {
            EVENT_ID_DXGI_PRESENT_START | EVENT_ID_DXGI_PRESENT_MPO_START => {
                EtwEventKind::FramePresent {
                    api: RenderApi::Dxgi,
                }
            }
            _ => EtwEventKind::Ignored,
        }
    } else if *provider_id == D3D9_PROVIDER_GUID {
        match event_id {
            EVENT_ID_D3D9_PRESENT_START => EtwEventKind::FramePresent {
                api: RenderApi::D3D9,
            },
            _ => EtwEventKind::Ignored,
        }
    } else if *provider_id == DXGKRNL_PROVIDER_GUID {
        match event_id {
            EVENT_ID_DXGKRNL_PRESENT => EtwEventKind::FallbackPresent {
                api: RenderApi::Unknown,
            },
            _ => EtwEventKind::Ignored,
        }
    } else if *provider_id == DWM_CORE_PROVIDER_GUID {
        match event_id {
            EVENT_ID_DWM_SCHEDULE_PRESENT_START
            | EVENT_ID_DWM_DXGI_PRESENT_SUCCEEDED
            | EVENT_ID_DWM_OVERLAY_PRESENT_START
            | EVENT_ID_DWM_PRESENT => EtwEventKind::DwmPresent,
            _ => EtwEventKind::Ignored,
        }
    } else {
        EtwEventKind::Ignored
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 8-byte aligned storage for `EVENT_TRACE_PROPERTIES` plus trailing logger/logfile strings.
struct TracePropertiesBuffer {
    words: Vec<u64>,
    total_bytes: usize,
}

impl TracePropertiesBuffer {
    fn new(session_name: &str) -> Self {
        let header_bytes = size_of::<EVENT_TRACE_PROPERTIES>();
        let name_bytes = (session_name.encode_utf16().count() + 1) * size_of::<u16>();
        let total_bytes = header_bytes + name_bytes + 128;
        let word_len = total_bytes.div_ceil(size_of::<u64>());
        let mut buf = Self {
            words: vec![0u64; word_len],
            total_bytes,
        };
        buf.init(session_name, header_bytes, name_bytes);
        buf
    }

    fn init(&mut self, session_name: &str, header_bytes: usize, name_bytes: usize) {
        let props = self.as_mut_ptr();
        // SAFETY: `words` is zero-initialized, 8-byte aligned, and at least `size_of::<EVENT_TRACE_PROPERTIES>()`.
        unsafe {
            (*props).Wnode.BufferSize = self.total_bytes as u32;
            (*props).Wnode.Flags = WNODE_FLAG_TRACED_GUID;
            (*props).Wnode.ClientContext = WNODE_CLIENT_CONTEXT_QPC;
            (*props).LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
            (*props).BufferSize = 64;
            (*props).MinimumBuffers = 4;
            (*props).MaximumBuffers = 64;
            (*props).FlushTimer = 1;
            (*props).LoggerNameOffset = header_bytes as u32;

            let name_dst = (self.words.as_mut_ptr() as *mut u8).add(header_bytes) as *mut u16;
            let wide = to_wide_null(session_name);
            let copy_len = wide.len().min(name_bytes / size_of::<u16>());
            std::ptr::copy_nonoverlapping(wide.as_ptr(), name_dst, copy_len);
        }
    }

    fn as_mut_ptr(&mut self) -> *mut EVENT_TRACE_PROPERTIES {
        self.words.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES
    }
}

/// Stop any orphaned `WatchGame_ETW_Session` left behind by a previous crash.
///
/// Returns the Win32 status code (`0` or `ERROR_WMI_INSTANCE_NOT_FOUND` indicate no live session).
pub fn stop_orphan_etw_session() -> u32 {
    stop_etw_session_by_handle(0, ETW_SESSION_NAME)
}

fn stop_etw_session_by_handle(session_handle: u64, name: &str) -> u32 {
    let mut props = TracePropertiesBuffer::new(name);
    let wide = to_wide_null(name);
    let rc = unsafe {
        ControlTraceW(
            CONTROLTRACE_HANDLE {
                Value: session_handle,
            },
            PCWSTR(wide.as_ptr()),
            props.as_mut_ptr(),
            EVENT_TRACE_CONTROL_STOP,
        )
    };
    if rc != ERROR_SUCCESS && rc != ERROR_WMI_INSTANCE_NOT_FOUND {
        if rc == ERROR_ACCESS_DENIED {
            debug!(session = name, "ControlTraceW STOP denied (non-admin)");
        } else {
            warn!(session = name, code = rc.0, "ControlTraceW STOP returned error");
        }
    }
    rc.0
}

/// RAII guard owning an ETW controller session handle (`u64`) and optional consumer handle (`u64`).
///
/// On `Drop`, guarantees `ControlTraceW(STOP)` followed by `CloseTrace`.
pub struct EtwSessionGuard {
    session_name: String,
    session_handle: u64,
    trace_handle: u64,
    stopped: bool,
}

impl EtwSessionGuard {
    /// Clean up any stale session with the same name and start a fresh real-time ETW session.
    pub fn start(session_name: &str) -> Result<Self, u32> {
        let _ = stop_etw_session_by_handle(0, session_name);

        let mut props = TracePropertiesBuffer::new(session_name);
        let wide = to_wide_null(session_name);
        let mut handle = CONTROLTRACE_HANDLE::default();

        let rc = unsafe {
            StartTraceW(&mut handle, PCWSTR(wide.as_ptr()), props.as_mut_ptr())
        };
        if rc != ERROR_SUCCESS {
            return Err(rc.0);
        }

        Ok(Self {
            session_name: session_name.to_string(),
            session_handle: handle.Value,
            trace_handle: INVALID_PROCESSTRACE_HANDLE,
            stopped: false,
        })
    }

    pub fn enable_default_providers(&self) -> Result<(), u32> {
        let providers: &[(GUID, u64, &str)] = &[
            (DXGI_PROVIDER_GUID, KW_DXGI_EVENTS, "Microsoft-Windows-DXGI"),
            (D3D9_PROVIDER_GUID, KW_D3D9_EVENTS, "Microsoft-Windows-D3D9"),
            (
                DXGKRNL_PROVIDER_GUID,
                KW_DXGKRNL_PRESENT,
                "Microsoft-Windows-DxgKrnl",
            ),
            (
                DWM_CORE_PROVIDER_GUID,
                KW_DWM_SCHEDULE,
                "Microsoft-Windows-Dwm-Core",
            ),
        ];

        for &(guid, keyword, label) in providers {
            let rc = unsafe {
                EnableTraceEx2(
                    CONTROLTRACE_HANDLE {
                        Value: self.session_handle,
                    },
                    &guid,
                    EVENT_CONTROL_CODE_ENABLE_PROVIDER.0,
                    TRACE_LEVEL_INFORMATION as u8,
                    keyword,
                    0,
                    0,
                    None,
                )
            };
            if rc != ERROR_SUCCESS {
                warn!(provider = label, code = rc.0, "EnableTraceEx2 failed");
                if guid == DXGI_PROVIDER_GUID || guid == D3D9_PROVIDER_GUID {
                    return Err(rc.0);
                }
            }
        }
        Ok(())
    }

    pub fn set_trace_handle(&mut self, handle: u64) {
        self.trace_handle = handle;
    }

    pub fn session_handle(&self) -> u64 {
        self.session_handle
    }

    pub fn trace_handle(&self) -> u64 {
        self.trace_handle
    }

    pub fn stop_session(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        let _ = stop_etw_session_by_handle(self.session_handle, &self.session_name);
    }

    pub fn close_trace(&mut self) {
        if self.trace_handle != INVALID_PROCESSTRACE_HANDLE {
            let handle = PROCESSTRACE_HANDLE {
                Value: self.trace_handle,
            };
            self.trace_handle = INVALID_PROCESSTRACE_HANDLE;
            let rc = unsafe { CloseTrace(handle) };
            if rc != ERROR_SUCCESS {
                debug!(code = rc.0, "CloseTrace returned non-zero");
            }
        }
    }
}

impl Drop for EtwSessionGuard {
    fn drop(&mut self) {
        self.stop_session();
        self.close_trace();
    }
}

struct EtwCallbackContext {
    tracker: Arc<Mutex<FpsTracker>>,
    qpc_freq: i64,
    present_event_count: AtomicU64,
    dwm_present_count: AtomicU64,
    last_process_error: AtomicU32,
}

/// ETW event callback kept allocation-free and panic-free on the hot path.
unsafe extern "system" fn event_record_callback(record_ptr: *mut EVENT_RECORD) {
    if record_ptr.is_null() {
        return;
    }
    let record = &*record_ptr;
    if record.UserContext.is_null() {
        return;
    }
    let ctx = &*(record.UserContext as *const EtwCallbackContext);
    let kind = classify_etw_event(
        &record.EventHeader.ProviderId,
        record.EventHeader.EventDescriptor.Id,
    );

    match kind {
        EtwEventKind::FramePresent { api } => {
            let ts_ns = qpc_to_ns(record.EventHeader.TimeStamp, ctx.qpc_freq);
            if ts_ns == 0 {
                return;
            }
            let pid = record.EventHeader.ProcessId;
            let mut tracker = ctx.tracker.lock().unwrap_or_else(|e| e.into_inner());
            if tracker.record_present_with_source(pid, ts_ns, api, false) {
                ctx.present_event_count.fetch_add(1, Ordering::Relaxed);
            }
        }
        EtwEventKind::FallbackPresent { api } => {
            let ts_ns = qpc_to_ns(record.EventHeader.TimeStamp, ctx.qpc_freq);
            if ts_ns == 0 {
                return;
            }
            let pid = record.EventHeader.ProcessId;
            let mut tracker = ctx.tracker.lock().unwrap_or_else(|e| e.into_inner());
            if tracker.record_present_with_source(pid, ts_ns, api, true) {
                ctx.present_event_count.fetch_add(1, Ordering::Relaxed);
            }
        }
        EtwEventKind::DwmPresent => {
            ctx.dwm_present_count.fetch_add(1, Ordering::Relaxed);
        }
        EtwEventKind::Ignored => {}
    }
}

struct SharedSessionControl {
    session_handle: u64,
    session_name: String,
    stopped: bool,
}

struct EtwControlState {
    stop_requested: bool,
    active: Option<SharedSessionControl>,
}

/// Real-time Win32 ETW frame-rate engine running `ProcessTrace` on a dedicated background thread.
///
/// When started without administrator privileges (`ERROR_ACCESS_DENIED`), transitions immediately
/// to [`EtwStatus::AccessDeniedNeedsAdmin`] and exits the worker thread with no retry loop.
pub struct EtwFpsEngine {
    tracker: Arc<Mutex<FpsTracker>>,
    status: Arc<Mutex<EtwStatus>>,
    running: Arc<AtomicBool>,
    session_control: Arc<Mutex<EtwControlState>>,
    ctx: Arc<EtwCallbackContext>,
    worker: Option<JoinHandle<()>>,
}

impl EtwFpsEngine {
    /// Start the ETW engine asynchronously against `tracker`.
    pub fn start(tracker: Arc<Mutex<FpsTracker>>) -> Self {
        let status = Arc::new(Mutex::new(EtwStatus::Stopped));
        let running = Arc::new(AtomicBool::new(true));
        let session_control = Arc::new(Mutex::new(EtwControlState {
            stop_requested: false,
            active: None,
        }));
        let ctx = Arc::new(EtwCallbackContext {
            tracker: Arc::clone(&tracker),
            qpc_freq: query_qpc_frequency(),
            present_event_count: AtomicU64::new(0),
            dwm_present_count: AtomicU64::new(0),
            last_process_error: AtomicU32::new(0),
        });

        let status_bg = Arc::clone(&status);
        let running_bg = Arc::clone(&running);
        let ctrl_bg = Arc::clone(&session_control);
        let ctx_bg = Arc::clone(&ctx);

        let worker = thread::Builder::new()
            .name("wg-etw-consumer".to_string())
            .spawn(move || {
                run_etw_thread(status_bg, running_bg, ctrl_bg, ctx_bg);
            });

        let worker = match worker {
            Ok(handle) => Some(handle),
            Err(err) => {
                running.store(false, Ordering::Release);
                *status.lock().unwrap_or_else(|e| e.into_inner()) =
                    EtwStatus::Failed(format!("failed to spawn ETW thread: {err}"));
                None
            }
        };

        Self {
            tracker,
            status,
            running,
            session_control,
            ctx,
            worker,
        }
    }

    pub fn status(&self) -> EtwStatus {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    pub fn tracker(&self) -> Arc<Mutex<FpsTracker>> {
        Arc::clone(&self.tracker)
    }

    pub fn present_event_count(&self) -> u64 {
        self.ctx.present_event_count.load(Ordering::Relaxed)
    }

    pub fn dwm_present_count(&self) -> u64 {
        self.ctx.dwm_present_count.load(Ordering::Relaxed)
    }

    pub fn last_process_error(&self) -> u32 {
        self.ctx.last_process_error.load(Ordering::Relaxed)
    }

    /// Wait until the engine leaves its initial startup phase (either Active, AccessDenied, or Failed).
    pub fn wait_until_initialized(&self, timeout: Duration) -> EtwStatus {
        let deadline = Instant::now() + timeout;
        loop {
            let current = self.status();
            if current != EtwStatus::Stopped || !self.is_running() {
                return current;
            }
            if Instant::now() >= deadline {
                return current;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Stop the active ETW session first (unblocking `ProcessTrace`) and join the worker thread.
    pub fn stop(&mut self) {
        self.stop_session_controller();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        self.running.store(false, Ordering::Release);
        let mut st = self.status.lock().unwrap_or_else(|e| e.into_inner());
        if *st == EtwStatus::Active {
            *st = EtwStatus::Stopped;
        }
    }

    fn stop_session_controller(&self) {
        let mut guard = self
            .session_control
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.stop_requested = true;
        if let Some(ctrl) = guard.active.as_mut() {
            if !ctrl.stopped {
                ctrl.stopped = true;
                let _ = stop_etw_session_by_handle(ctrl.session_handle, &ctrl.session_name);
            }
        }
    }
}

impl Drop for EtwFpsEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_etw_thread(
    status: Arc<Mutex<EtwStatus>>,
    running: Arc<AtomicBool>,
    session_control: Arc<Mutex<EtwControlState>>,
    ctx: Arc<EtwCallbackContext>,
) {
    struct RunningReset(Arc<AtomicBool>);
    impl Drop for RunningReset {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }
    let _reset = RunningReset(running);

    if ctx.qpc_freq <= 0 {
        *status.lock().unwrap_or_else(|e| e.into_inner()) =
            EtwStatus::Failed("QueryPerformanceFrequency failed".to_string());
        return;
    }

    let mut session = match EtwSessionGuard::start(ETW_SESSION_NAME) {
        Ok(guard) => guard,
        Err(code) if code == ERROR_ACCESS_DENIED.0 => {
            info!(
                session = ETW_SESSION_NAME,
                "ETW StartTraceW denied (non-admin); degrading to AccessDeniedNeedsAdmin"
            );
            *status.lock().unwrap_or_else(|e| e.into_inner()) =
                EtwStatus::AccessDeniedNeedsAdmin;
            return;
        }
        Err(code) => {
            warn!(session = ETW_SESSION_NAME, code, "ETW StartTraceW failed");
            *status.lock().unwrap_or_else(|e| e.into_inner()) =
                EtwStatus::Failed(format!("StartTraceW failed with Win32 error {code}"));
            return;
        }
    };

    if let Err(code) = session.enable_default_providers() {
        let new_status = if code == ERROR_ACCESS_DENIED.0 {
            EtwStatus::AccessDeniedNeedsAdmin
        } else {
            EtwStatus::Failed(format!("EnableTraceEx2 failed with Win32 error {code}"))
        };
        *status.lock().unwrap_or_else(|e| e.into_inner()) = new_status;
        return;
    }

    {
        let mut ctrl = session_control.lock().unwrap_or_else(|e| e.into_inner());
        if ctrl.stop_requested {
            // Stop raced ahead of session publication; let EtwSessionGuard::drop close it.
            return;
        }
        ctrl.active = Some(SharedSessionControl {
            session_handle: session.session_handle(),
            session_name: ETW_SESSION_NAME.to_string(),
            stopped: false,
        });
    }

    let mut logger_name = to_wide_null(ETW_SESSION_NAME);
    let raw_ctx = Arc::into_raw(Arc::clone(&ctx)) as *mut c_void;

    let mut logfile = EVENT_TRACE_LOGFILEW {
        LoggerName: PWSTR(logger_name.as_mut_ptr()),
        Context: raw_ctx,
        ..Default::default()
    };
    logfile.Anonymous1.ProcessTraceMode =
        PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
    logfile.Anonymous2.EventRecordCallback = Some(event_record_callback);

    let trace_handle = unsafe { OpenTraceW(&mut logfile) };
    if trace_handle.Value == INVALID_PROCESSTRACE_HANDLE {
        let err = std::io::Error::last_os_error();
        let code = err.raw_os_error().unwrap_or(0) as u32;
        // Reclaim the raw Arc pointer before returning since ProcessTrace will never run.
        unsafe {
            let _ = Arc::from_raw(raw_ctx as *const EtwCallbackContext);
        }
        *status.lock().unwrap_or_else(|e| e.into_inner()) = if code == ERROR_ACCESS_DENIED.0 {
            EtwStatus::AccessDeniedNeedsAdmin
        } else {
            EtwStatus::Failed(format!("OpenTraceW failed: {err}"))
        };
        clear_shared_control(&session_control);
        return;
    }

    session.set_trace_handle(trace_handle.Value);
    *status.lock().unwrap_or_else(|e| e.into_inner()) = EtwStatus::Active;
    info!(session = ETW_SESSION_NAME, "ETW real-time FPS trace active");

    let handles = [trace_handle];
    let rc = unsafe { ProcessTrace(&handles, None, None) };
    ctx.last_process_error.store(rc.0, Ordering::Relaxed);

    // Ensure session is stopped and consumer handle is closed BEFORE reclaiming `raw_ctx`.
    session.stop_session();
    session.close_trace();
    clear_shared_control(&session_control);

    // SAFETY: Matches `Arc::into_raw` above; `CloseTrace` has completed and callbacks cannot fire.
    unsafe {
        let _ = Arc::from_raw(raw_ctx as *const EtwCallbackContext);
    }

    let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
    if rc == ERROR_SUCCESS {
        *st = EtwStatus::Stopped;
    } else if rc == ERROR_ACCESS_DENIED {
        *st = EtwStatus::AccessDeniedNeedsAdmin;
    } else if *st == EtwStatus::Active {
        *st = EtwStatus::Failed(format!("ProcessTrace exited with Win32 error {}", rc.0));
    }
}

fn clear_shared_control(session_control: &Arc<Mutex<EtwControlState>>) {
    let mut ctrl = session_control.lock().unwrap_or_else(|e| e.into_inner());
    ctrl.active = None;
}
