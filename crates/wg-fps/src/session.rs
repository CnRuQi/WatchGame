use std::collections::HashSet;
use std::io;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use chrono::Utc;
use crossbeam_channel::Sender;
use tracing::{debug, info, warn};
use wg_core::config::{GameDetectionConfig, ProcessClassification};
use wg_core::handle::{open_process_query_limited, open_process_wait_handle, CancelSignal, OwnedWinHandle};
use wg_core::model::{ActiveSessionInfo, RenderApi, SessionEndReason};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, WAIT_FAILED, WAIT_OBJECT_0};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayDevicesW, GetMonitorInfoW, MonitorFromWindow, DISPLAY_DEVICEW, MONITORINFO,
    MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::K32EnumProcesses;
use windows::Win32::System::Threading::{
    QueryFullProcessImageNameW, WaitForMultipleObjects, INFINITE, PROCESS_NAME_WIN32,
};

use crate::tracker::{FpsTracker, SessionStatsAccumulator};

/// Active present lookup window used when disambiguating game launcher vs. rendering child PID.
const PRESENT_MATCH_WINDOW_NS: u64 = 2_000_000_000;

/// Lifecycle event emitted by [`SessionManager`] when a game session starts or terminates.
#[derive(Debug, Clone)]
pub enum SessionEvent {
    Started(ActiveSessionInfo),
    Ended {
        info: ActiveSessionInfo,
        end_time_unix: i64,
        duration_s: u64,
        end_reason: SessionEndReason,
        avg_fps: f32,
        low1_fps: f32,
        low01_fps: f32,
    },
}

/// Active game session backed by a kernel process wait handle (`OwnedWinHandle`) and a
/// dedicated `WaitForMultipleObjects` exit listener thread.
pub struct ActiveGameSession {
    info: ActiveSessionInfo,
    start_instant: Instant,
    _proc_handle: Option<OwnedWinHandle>,
    cancel: CancelSignal,
    ended_once: Arc<AtomicBool>,
    stats: Arc<Mutex<SessionStatsAccumulator>>,
    event_tx: Sender<SessionEvent>,
    wait_thread: Option<JoinHandle<()>>,
}

impl ActiveGameSession {
    fn spawn_for_process(
        info: ActiveSessionInfo,
        proc_handle: OwnedWinHandle,
        event_tx: Sender<SessionEvent>,
    ) -> io::Result<Self> {
        let cancel = CancelSignal::new()?;
        let ended_once = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(Mutex::new(SessionStatsAccumulator::new()));
        let start_instant = Instant::now();

        // Duplicate the handle so the listener thread owns its own RAII wait handle
        // independently of the struct field.
        let wait_handle = proc_handle.try_clone()?;
        let cancel_bg = cancel.clone();
        let ended_bg = Arc::clone(&ended_once);
        let stats_bg = Arc::clone(&stats);
        let tx_bg = event_tx.clone();
        let info_bg = info.clone();

        let wait_thread = thread::Builder::new()
            .name(format!("wg-proc-wait-{}", info.pid))
            .spawn(move || {
                let handles = [wait_handle.as_win32(), cancel_bg.event_handle()];
                let rc = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                if rc == WAIT_OBJECT_0 {
                    emit_ended_once(
                        &ended_bg,
                        &info_bg,
                        start_instant,
                        &stats_bg,
                        &tx_bg,
                        SessionEndReason::ProcessExited,
                    );
                } else if rc.0 == WAIT_OBJECT_0.0 + 1 {
                    debug!(pid = info_bg.pid, "process wait cancelled");
                } else if rc == WAIT_FAILED {
                    let err = io::Error::last_os_error();
                    warn!(pid = info_bg.pid, error = %err, "WaitForMultipleObjects failed");
                }
            })?;

        Ok(Self {
            info,
            start_instant,
            _proc_handle: Some(proc_handle),
            cancel,
            ended_once,
            stats,
            event_tx,
            wait_thread: Some(wait_thread),
        })
    }

    fn new_mock_unbounded(info: ActiveSessionInfo, event_tx: Sender<SessionEvent>) -> io::Result<Self> {
        Ok(Self {
            info,
            start_instant: Instant::now(),
            _proc_handle: None,
            cancel: CancelSignal::new()?,
            ended_once: Arc::new(AtomicBool::new(false)),
            stats: Arc::new(Mutex::new(SessionStatsAccumulator::new())),
            event_tx,
            wait_thread: None,
        })
    }

    pub fn is_ended(&self) -> bool {
        self.ended_once.load(Ordering::Acquire)
    }

    pub fn info_snapshot(&self) -> ActiveSessionInfo {
        let mut info = self.info.clone();
        info.elapsed_secs = self.start_instant.elapsed().as_secs();
        info
    }

    pub fn record_fps(&self, fps: f32, low1: f32, low01: f32) {
        let mut stats = self.stats.lock().unwrap_or_else(|e| e.into_inner());
        stats.record_sample(fps, low1, low01);
    }

    pub fn record_frame_time_ms(&self, dt_ms: f32) {
        let mut stats = self.stats.lock().unwrap_or_else(|e| e.into_inner());
        stats.record_frame_time_ms(dt_ms);
    }

    fn finish(mut self, reason: SessionEndReason) -> Option<SessionEvent> {
        let emitted = emit_ended_once(
            &self.ended_once,
            &self.info,
            self.start_instant,
            &self.stats,
            &self.event_tx,
            reason,
        );
        self.cancel.cancel();
        if let Some(handle) = self.wait_thread.take() {
            let _ = handle.join();
        }
        emitted
    }
}

impl Drop for ActiveGameSession {
    fn drop(&mut self) {
        let _ = emit_ended_once(
            &self.ended_once,
            &self.info,
            self.start_instant,
            &self.stats,
            &self.event_tx,
            SessionEndReason::AppShutdown,
        );
        self.cancel.cancel();
        if let Some(handle) = self.wait_thread.take() {
            let _ = handle.join();
        }
    }
}

fn emit_ended_once(
    ended_once: &AtomicBool,
    info: &ActiveSessionInfo,
    start_instant: Instant,
    stats: &Mutex<SessionStatsAccumulator>,
    event_tx: &Sender<SessionEvent>,
    reason: SessionEndReason,
) -> Option<SessionEvent> {
    if ended_once
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return None;
    }

    let summary = stats.lock().unwrap_or_else(|e| e.into_inner()).summarize();
    let duration_s = start_instant.elapsed().as_secs();
    let mut final_info = info.clone();
    final_info.elapsed_secs = duration_s;

    let event = SessionEvent::Ended {
        info: final_info,
        end_time_unix: Utc::now().timestamp(),
        duration_s,
        end_reason: reason,
        avg_fps: summary.avg_fps,
        low1_fps: summary.low1_fps,
        low01_fps: summary.low01_fps,
    };
    let _ = event_tx.send(event.clone());
    info!(
        session_id = info.session_id,
        pid = info.pid,
        exe = %info.exe_name,
        reason = reason.as_str(),
        duration_s,
        avg_fps = summary.avg_fps,
        "game session ended"
    );
    Some(event)
}

/// Manages at most one active game session with kernel-event-driven termination.
pub struct SessionManager {
    event_tx: Sender<SessionEvent>,
    next_session_id: i64,
    active: Option<ActiveGameSession>,
}

impl SessionManager {
    pub fn new(event_tx: Sender<SessionEvent>) -> Self {
        Self {
            event_tx,
            next_session_id: 1,
            active: None,
        }
    }

    /// Reap an already-ended session (joins its exited waiter thread).
    pub fn reap_ended(&mut self) {
        if self.active.as_ref().is_some_and(ActiveGameSession::is_ended) {
            if let Some(mut session) = self.active.take() {
                session.cancel.cancel();
                if let Some(handle) = session.wait_thread.take() {
                    let _ = handle.join();
                }
            }
        }
    }

    /// Start tracking a live OS process via `WaitForMultipleObjects` on its kernel handle.
    pub fn start_session(
        &mut self,
        pid: u32,
        exe_name: impl Into<String>,
        exe_path: Option<String>,
        render_api: RenderApi,
        is_mock: bool,
    ) -> io::Result<ActiveSessionInfo> {
        self.reap_ended();
        if self.active.is_some() {
            let _ = self.stop_active_session(SessionEndReason::UserStopped);
        }

        let proc_handle = open_process_wait_handle(pid)?;
        let session_id = self.next_session_id;
        self.next_session_id = self.next_session_id.saturating_add(1);

        let info = ActiveSessionInfo {
            session_id,
            exe_name: exe_name.into(),
            exe_path,
            pid,
            start_time_unix: Utc::now().timestamp(),
            elapsed_secs: 0,
            render_api,
            is_mock,
        };

        let session =
            ActiveGameSession::spawn_for_process(info.clone(), proc_handle, self.event_tx.clone())?;
        self.active = Some(session);
        let _ = self.event_tx.send(SessionEvent::Started(info.clone()));
        info!(
            session_id = info.session_id,
            pid = info.pid,
            exe = %info.exe_name,
            is_mock,
            "game session started"
        );
        Ok(info)
    }

    /// Start a synthetic mock session without binding a real external process.
    pub fn start_mock_session(&mut self, exe_name: impl Into<String>) -> io::Result<ActiveSessionInfo> {
        self.reap_ended();
        if self.active.is_some() {
            let _ = self.stop_active_session(SessionEndReason::UserStopped);
        }

        let session_id = self.next_session_id;
        self.next_session_id = self.next_session_id.saturating_add(1);
        let info = ActiveSessionInfo {
            session_id,
            exe_name: exe_name.into(),
            exe_path: None,
            pid: 0,
            start_time_unix: Utc::now().timestamp(),
            elapsed_secs: 0,
            render_api: RenderApi::Dxgi,
            is_mock: true,
        };
        let session = ActiveGameSession::new_mock_unbounded(info.clone(), self.event_tx.clone())?;
        self.active = Some(session);
        let _ = self.event_tx.send(SessionEvent::Started(info.clone()));
        Ok(info)
    }

    /// Start a mock session bound to a real process PID so kill/exit events are still exercised.
    pub fn start_mock_session_for_pid(
        &mut self,
        pid: u32,
        exe_name: impl Into<String>,
    ) -> io::Result<ActiveSessionInfo> {
        self.start_session(pid, exe_name, None, RenderApi::Dxgi, true)
    }

    /// Update the stored session ID (for example after SQLite allocates a persistent row ID).
    pub fn set_active_session_id(&mut self, session_id: i64) {
        if let Some(active) = self.active.as_mut() {
            active.info.session_id = session_id;
        }
    }

    /// Stop the current active session deterministically, emitting `Ended` at most once.
    pub fn stop_active_session(&mut self, reason: SessionEndReason) -> Option<SessionEvent> {
        self.active.take().and_then(|s| s.finish(reason))
    }

    /// Return the currently live session metadata, or `None` once ended.
    pub fn active_session(&self) -> Option<ActiveSessionInfo> {
        self.active
            .as_ref()
            .filter(|s| !s.is_ended())
            .map(ActiveGameSession::info_snapshot)
    }

    /// Return the PID of the active live session, or `None` if idle or exited.
    pub fn active_pid(&self) -> Option<u32> {
        self.active
            .as_ref()
            .filter(|s| !s.is_ended())
            .map(|s| s.info.pid)
    }

    /// Feed a periodic FPS sample into the active session's statistics accumulator.
    pub fn record_session_fps(&self, fps: f32, low1: f32, low01: f32) {
        if let Some(active) = self.active.as_ref() {
            if !active.is_ended() {
                active.record_fps(fps, low1, low01);
            }
        }
    }

    /// Feed an individual frame time (ms) into the active session's histogram accumulator.
    pub fn record_session_frame_time_ms(&self, dt_ms: f32) {
        if let Some(active) = self.active.as_ref() {
            if !active.is_ended() {
                active.record_frame_time_ms(dt_ms);
            }
        }
    }
}

/// Enumerate active PIDs using `K32EnumProcesses` (no snapshot handle created).
pub fn enumerate_pids() -> io::Result<Vec<u32>> {
    let mut cap = 1024usize;
    loop {
        let mut pids = vec![0u32; cap];
        let mut needed_bytes: u32 = 0;
        let buf_bytes = (pids.len() * size_of::<u32>()) as u32;
        let ok = unsafe { K32EnumProcesses(pids.as_mut_ptr(), buf_bytes, &mut needed_bytes) };
        if !ok.as_bool() {
            return Err(io::Error::last_os_error());
        }
        let count = (needed_bytes as usize) / size_of::<u32>();
        if (needed_bytes as usize) < (buf_bytes as usize) || cap >= 65_536 {
            pids.truncate(count.min(pids.len()));
            return Ok(pids);
        }
        cap *= 2;
    }
}

/// Query the full Win32 image path for `pid` using a scoped `OwnedWinHandle`.
pub fn query_process_image_path(pid: u32) -> io::Result<String> {
    let handle = open_process_query_limited(pid)?;
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            handle.as_win32(),
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .map_err(io::Error::other)?;
    Ok(String::from_utf16_lossy(&buf[..len as usize]))
}

/// Find direct child PIDs of `parent_pid`.
///
/// Immediately wraps the ToolHelp snapshot handle in [`OwnedWinHandle`] so it is always closed.
pub fn find_child_pids(parent_pid: u32) -> io::Result<Vec<u32>> {
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
        .map_err(io::Error::other)?;
    let snapshot = OwnedWinHandle::from_win32(raw)?;

    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut children = Vec::new();
    if unsafe { Process32FirstW(snapshot.as_win32(), &mut entry) }.is_ok() {
        loop {
            if entry.th32ParentProcessID == parent_pid && entry.th32ProcessID != parent_pid {
                children.push(entry.th32ProcessID);
            }
            if unsafe { Process32NextW(snapshot.as_win32(), &mut entry) }.is_err() {
                break;
            }
        }
    }
    Ok(children)
}

fn extract_basename(path: &str) -> &str {
    path.trim()
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(path.trim())
}

fn wide_slice_to_string(slice: &[u16]) -> String {
    let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..len])
}

/// Return `true` when `hwnd` is displayed on a monitor whose adapter matches configured virtual
/// display keywords (e.g. `GameViewer`, `MuMu`, `Zako`, `Parsec`).
pub fn is_window_on_virtual_display(hwnd: HWND, config: &GameDetectionConfig) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    if monitor.0.is_null() {
        return false;
    }

    let mut info_ex = MONITORINFOEXW::default();
    info_ex.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let ok = unsafe {
        GetMonitorInfoW(
            monitor,
            (&mut info_ex as *mut MONITORINFOEXW).cast::<MONITORINFO>(),
        )
    };
    if !ok.as_bool() {
        return false;
    }

    let device_name = wide_slice_to_string(&info_ex.szDevice);
    let mut idx = 0u32;
    loop {
        let mut adapter = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        let found = unsafe { EnumDisplayDevicesW(PCWSTR::null(), idx, &mut adapter, 0) };
        if !found.as_bool() {
            break;
        }
        if wide_slice_to_string(&adapter.DeviceName).eq_ignore_ascii_case(&device_name) {
            let adapter_desc = wide_slice_to_string(&adapter.DeviceString);
            return config.is_virtual_adapter_name(&adapter_desc);
        }
        idx += 1;
    }
    false
}

/// Scan running processes for an exact whitelist/custom-path game match and start a session.
///
/// Never uses polling to *end* an active session: session termination is strictly driven by
/// [`ActiveGameSession`]'s kernel `WaitForMultipleObjects` handle wait.
pub fn scan_for_game(
    config: &GameDetectionConfig,
    tracker: &FpsTracker,
    manager: &mut SessionManager,
) -> Option<ActiveSessionInfo> {
    manager.reap_ended();
    if manager.active_session().is_some() {
        return None;
    }

    let self_pid = std::process::id();
    let pids = enumerate_pids().ok()?;
    let active_presents = tracker.active_present_pids(PRESENT_MATCH_WINDOW_NS);

    let mut candidates: Vec<(u32, String, String)> = Vec::new();
    for pid in pids {
        if pid == 0 || pid == self_pid {
            continue;
        }
        let Ok(exe_path) = query_process_image_path(pid) else {
            continue;
        };
        let exe_name = extract_basename(&exe_path).to_string();
        if config.classify_process(&exe_name, Some(&exe_path)).is_game() {
            candidates.push((pid, exe_name, exe_path));
        }
    }

    if candidates.is_empty() {
        return None;
    }

    let candidate_pids: HashSet<u32> = candidates.iter().map(|c| c.0).collect();

    // Prefer a candidate PID (or a rendering child PID of a whitelisted launcher) that is
    // actively presenting frames to avoid attaching to a launcher process.
    let mut chosen: Option<(u32, String, String, RenderApi)> = None;
    for &(present_pid, _count, api) in &active_presents {
        if candidate_pids.contains(&present_pid) {
            if let Some((_, name, path)) = candidates.iter().find(|c| c.0 == present_pid) {
                chosen = Some((present_pid, name.clone(), path.clone(), api));
                break;
            }
        }
    }

    if chosen.is_none() && !active_presents.is_empty() {
        for (parent_pid, parent_name, parent_path) in &candidates {
            if let Ok(children) = find_child_pids(*parent_pid) {
                for &(present_pid, _count, api) in &active_presents {
                    if present_pid == self_pid || !children.contains(&present_pid) {
                        continue;
                    }
                    let (name, path) = query_process_image_path(present_pid)
                        .map(|p| (extract_basename(&p).to_string(), p))
                        .unwrap_or_else(|_| (parent_name.clone(), parent_path.clone()));
                    let cls = config.classify_process(&name, Some(&path));
                    if cls != ProcessClassification::Blacklisted
                        && (cls.is_game() || api != RenderApi::Unknown)
                    {
                        chosen = Some((present_pid, name, path, api));
                        break;
                    }
                }
            }
            if chosen.is_some() {
                break;
            }
        }
    }

    let (pid, exe_name, exe_path, render_api) = chosen.unwrap_or_else(|| {
        let (pid, name, path) = candidates[0].clone();
        (pid, name, path, RenderApi::Unknown)
    });

    match manager.start_session(pid, exe_name, Some(exe_path), render_api, false) {
        Ok(info) => Some(info),
        Err(err) => {
            debug!(pid, error = %err, "failed to attach session to candidate game process");
            None
        }
    }
}
