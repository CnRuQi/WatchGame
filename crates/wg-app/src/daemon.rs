use std::collections::VecDeque;
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use chrono::Utc;
use crossbeam_channel::unbounded;
use tracing::{debug, info, warn};
use wg_core::config::AppConfig;
use wg_core::handle::{
    is_current_process_elevated, open_process_query_limited, CancelSignal, HighResTimer,
    JobObjectGuard,
};
use wg_core::ipc::{IpcRequest, IpcResponse};
use wg_core::model::{
    ActiveSessionInfo, EtwStatus, FpsMetrics, PowerMode, RenderApi, SessionEndReason,
    SessionSampleRow, FRAME_TIME_HISTORY_CAP,
};
use wg_fps::{
    current_qpc_ns, scan_for_game, EtwFpsEngine, FpsTracker, SessionEvent, SessionManager,
};
use wg_overlay::{OverlayController, OverlayEvent, OverlayOptions};
use wg_sensors::{ProcessScanner, SensorEngine, SensorEngineConfig};
use wg_storage::StorageHandle;
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{QueryFullProcessImageNameW, PROCESS_NAME_WIN32};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW,
    GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, IsIconic, PostMessageW,
    RegisterClassW, SetForegroundWindow, ShowWindow, TranslateMessage, UnregisterClassW,
    HWND_MESSAGE, MSG, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, WM_APP, WM_CLOSE, WNDCLASSW,
};

use crate::autostart;
use crate::ipc_server::IpcServer;
use crate::tray::{TrayAction, TrayController};

#[path = "updater.rs"]
pub(crate) mod updater;

const WM_APP_QUIT: u32 = WM_APP + 201;
const WM_APP_SYNC_TRAY: u32 = WM_APP + 202;

const GAME_SCAN_INTERVAL: Duration = Duration::from_secs(2);
const PROCESS_SNAPSHOT_INTERVAL: Duration = Duration::from_secs(60);
const UI_HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(5);
const MOUSE_WINDOW_NS: u64 = 1_000_000_000;
const MOUSE_STALE_TIMEOUT: Duration = Duration::from_millis(1500);
const MOUSE_MAX_EVENTS: usize = 16_384;
const FOREGROUND_PREVIEW_MIN_FPS: f32 = 5.0;
const FOREGROUND_PREVIEW_MIN_SAMPLES: u64 = 5;

fn query_foreground_pid() -> Option<u32> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid: u32 = 0;
    let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

fn query_process_exe_basename(pid: u32) -> Option<String> {
    let handle = open_process_query_limited(pid).ok()?;
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(
            handle.as_win32(),
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    };
    if ok.is_err() || len == 0 {
        return None;
    }
    let slice_len = (len as usize).min(buf.len());
    let path = String::from_utf16_lossy(&buf[..slice_len]);
    let base = path
        .trim()
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_string();
    (!base.is_empty()).then_some(base)
}

fn is_foreground_preview_eligible(
    fg_pid: u32,
    self_pid: u32,
    exe_name: &str,
    blacklist_exes: &[String],
) -> bool {
    if fg_pid == 0 || fg_pid == self_pid || exe_name.trim().is_empty() {
        return false;
    }
    !blacklist_exes
        .iter()
        .any(|b| b.eq_ignore_ascii_case(exe_name))
}

/// Accurate sliding-window mouse polling-rate tracker driven directly by `OverlayEvent::MouseActivity::timestamp_ns`.
///
/// Using the Win32 raw-input arrival timestamp preserves exact inter-event spacing even when the
/// daemon loop drains events in 500ms batches.
#[derive(Debug, Default)]
struct TimestampMouseWindow {
    events_ns: VecDeque<u64>,
    last_ts_ns: u64,
    last_wall: Option<Instant>,
}

impl TimestampMouseWindow {
    fn record(&mut self, ts_ns: u64, now_wall: Instant) {
        if ts_ns < self.last_ts_ns {
            // Producer restarted or clock reset; start a fresh window.
            self.events_ns.clear();
        }
        self.last_ts_ns = ts_ns;
        self.last_wall = Some(now_wall);
        if self.events_ns.len() >= MOUSE_MAX_EVENTS {
            self.events_ns.pop_front();
        }
        self.events_ns.push_back(ts_ns);
        let cutoff = ts_ns.saturating_sub(MOUSE_WINDOW_NS);
        while let Some(&front) = self.events_ns.front() {
            if front < cutoff {
                self.events_ns.pop_front();
            } else {
                break;
            }
        }
    }

    fn current_hz(&mut self, now_wall: Instant) -> Option<u32> {
        let last_wall = self.last_wall?;
        if now_wall.saturating_duration_since(last_wall) > MOUSE_STALE_TIMEOUT {
            self.events_ns.clear();
            return None;
        }
        let cutoff = self.last_ts_ns.saturating_sub(MOUSE_WINDOW_NS);
        while let Some(&front) = self.events_ns.front() {
            if front < cutoff {
                self.events_ns.pop_front();
            } else {
                break;
            }
        }
        if self.events_ns.len() < 2 {
            return None;
        }
        let span_ns = self
            .events_ns
            .back()
            .copied()
            .unwrap_or(0)
            .saturating_sub(self.events_ns.front().copied().unwrap_or(0));
        // Extrapolate short bursts accurately once at least 50ms of events exist, or count / 1s
        // once the window is full.
        let hz = if span_ns >= MOUSE_WINDOW_NS / 2 {
            ((self.events_ns.len().saturating_sub(1) as f64) / (span_ns as f64 / 1_000_000_000.0))
                .round() as u32
        } else {
            self.events_ns.len() as u32
        };
        (hz > 0).then_some(hz)
    }
}

struct HiddenMsgWindow {
    hwnd: HWND,
    class_name: Vec<u16>,
    hinstance: HINSTANCE,
}

impl HiddenMsgWindow {
    fn create() -> Option<Self> {
        let hmodule = unsafe { GetModuleHandleW(None) }.ok()?;
        let hinstance = HINSTANCE(hmodule.0);
        let name = format!("WatchGameDaemonMsg_{}", std::process::id());
        let class_name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(hidden_wnd_proc),
            hInstance: hinstance,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        if unsafe { RegisterClassW(&wc) } == 0 {
            return None;
        }
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(class_name.as_ptr()),
                w!("WatchGameDaemon"),
                Default::default(),
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                None,
                hinstance,
                None,
            )
        }
        .ok()?;
        Some(Self {
            hwnd,
            class_name,
            hinstance,
        })
    }

    fn raw_hwnd(&self) -> isize {
        self.hwnd.0 as isize
    }
}

impl Drop for HiddenMsgWindow {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            let _ = unsafe { DestroyWindow(self.hwnd) };
            self.hwnd = HWND::default();
        }
        let _ = unsafe { UnregisterClassW(PCWSTR(self.class_name.as_ptr()), self.hinstance) };
    }
}

unsafe extern "system" fn hidden_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn focus_existing_ui_window() {
    let title: Vec<u16> = crate::ui::WINDOW_TITLE
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    if let Ok(hwnd) = unsafe { FindWindowW(None, PCWSTR(title.as_ptr())) } {
        if !hwnd.0.is_null() {
            unsafe {
                let cmd = if IsIconic(hwnd).as_bool() {
                    SW_RESTORE
                } else {
                    SW_SHOW
                };
                let _ = ShowWindow(hwnd, cmd);
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }
}

fn post_close_ui_window() {
    let title: Vec<u16> = crate::ui::WINDOW_TITLE
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    if let Ok(hwnd) = unsafe { FindWindowW(None, PCWSTR(title.as_ptr())) } {
        if !hwnd.0.is_null() {
            let _ = unsafe { PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
    }
}

fn post_window_msg(hwnd_raw: &AtomicIsize, msg: u32) {
    let raw = hwnd_raw.load(Ordering::Acquire);
    if raw != 0 {
        let _ = unsafe {
            PostMessageW(
                HWND(raw as *mut std::ffi::c_void),
                msg,
                WPARAM(0),
                LPARAM(0),
            )
        };
    }
}

struct DaemonContext {
    config: Arc<ArcSwap<AppConfig>>,
    config_lock: Mutex<()>,
    config_path: PathBuf,
    start_instant: Instant,
    is_elevated: bool,
    embedded_mode: bool,
    shutdown: CancelSignal,
    tray_hwnd: AtomicIsize,
    ui_last_heartbeat_ms: AtomicU64,
    process_scan_active: AtomicBool,
    mock_forced_preview: AtomicBool,
    mock_tick: AtomicU64,
    mock_history: Mutex<Vec<f32>>,
    ui_child: Mutex<Option<Child>>,
    job_object: Option<JobObjectGuard>,
    storage: StorageHandle,
    sensors: Arc<SensorEngine>,
    scanner: Mutex<ProcessScanner>,
    tracker: Arc<Mutex<FpsTracker>>,
    etw: Mutex<Option<EtwFpsEngine>>,
    sessions: Mutex<SessionManager>,
    active_db_session: Mutex<Option<(i64, ActiveSessionInfo)>>,
    overlay: Mutex<Option<OverlayController>>,
    updater: Arc<updater::UpdateManager>,
}

impl DaemonContext {
    fn now_ms(&self) -> u64 {
        self.start_instant.elapsed().as_millis().min(u64::MAX as u128) as u64
    }

    fn touch_ui_heartbeat(&self) {
        self.ui_last_heartbeat_ms
            .store(self.now_ms(), Ordering::Release);
    }

    fn is_ui_alive(&self) -> bool {
        let mut guard = self.ui_child.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(child) = guard.as_mut() {
            match child.try_wait() {
                Ok(None) => return true,
                _ => {
                    *guard = None;
                }
            }
        }
        false
    }

    fn has_recent_ui_activity(&self) -> bool {
        if self.is_ui_alive() {
            return true;
        }
        let last = self.ui_last_heartbeat_ms.load(Ordering::Acquire);
        last > 0 && self.now_ms().saturating_sub(last) <= UI_HEARTBEAT_TIMEOUT.as_millis() as u64
    }

    fn request_shutdown(&self) {
        self.shutdown.cancel();
        post_window_msg(&self.tray_hwnd, WM_APP_QUIT);
    }

    fn notify_tray_sync(&self) {
        post_window_msg(&self.tray_hwnd, WM_APP_SYNC_TRAY);
    }

    fn spawn_or_show_ui(&self) -> Result<(), String> {
        self.touch_ui_heartbeat();
        if self.embedded_mode {
            focus_existing_ui_window();
            return Ok(());
        }
        let already_alive = {
            let mut guard = self.ui_child.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(child) = guard.as_mut() {
                if matches!(child.try_wait(), Ok(None)) {
                    true
                } else {
                    *guard = None;
                    false
                }
            } else {
                false
            }
        };
        if already_alive {
            focus_existing_ui_window();
            return Ok(());
        }

        let exe_path = std::env::current_exe().map_err(|err| {
            let msg = format!("解析当前程序路径失败: {err}");
            warn!(error = %err, "failed to resolve current_exe for UI launch");
            msg
        })?;
        let pid_str = std::process::id().to_string();
        match Command::new(exe_path)
            .args(["--ui", "--daemon-pid", &pid_str])
            .spawn()
        {
            Ok(child) => {
                if let Some(job) = &self.job_object {
                    let raw = HANDLE(child.as_raw_handle());
                    if let Err(err) = job.assign_process(raw) {
                        warn!(error = %err, "failed to assign UI child process to JobObject");
                    }
                }
                info!(ui_pid = child.id(), "spawned WatchGame UI child process");
                let mut guard = self.ui_child.lock().unwrap_or_else(|e| e.into_inner());
                *guard = Some(child);
                Ok(())
            }
            Err(err) => {
                warn!(error = %err, "failed to spawn WatchGame UI child process");
                Err(err.to_string())
            }
        }
    }

    fn terminate_ui_child(&self) {
        let mut guard = self.ui_child.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut child) = guard.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn update_config_and_save<F>(&self, mutate: F) -> AppConfig
    where
        F: FnOnce(&mut AppConfig),
    {
        let _lock = self.config_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = (**self.config.load()).clone();
        mutate(&mut next);
        next.sanitize();
        if let Err(err) = next.save_to(&self.config_path) {
            warn!(error = %err, path = %self.config_path.display(), "failed to persist config");
        }
        self.config.store(Arc::new(next.clone()));

        if let Some(overlay) = self.overlay.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            overlay.update_config(next.overlay.clone());
        }
        self.notify_tray_sync();
        next
    }

    fn apply_overlay_only<F>(&self, mutate: F)
    where
        F: FnOnce(&mut AppConfig),
    {
        let _ = self.update_config_and_save(mutate);
    }

    fn sync_autostart_from_config(cfg: &AppConfig) {
        let current = autostart::is_enabled();
        if current != cfg.general.autostart {
            if let Err(err) = autostart::set_enabled(cfg.general.autostart) {
                warn!(error = %err, "failed to sync autostart registry setting");
            }
        }
    }

    fn handle_session_events(&self, rx: &crossbeam_channel::Receiver<SessionEvent>) {
        while let Ok(ev) = rx.try_recv() {
            match ev {
                SessionEvent::Started(mut info) => {
                    let db_id = match self.storage.start_session(
                        info.exe_name.clone(),
                        info.exe_path.clone(),
                        if info.pid == 0 { None } else { Some(info.pid) },
                        info.start_time_unix,
                        info.render_api,
                        info.is_mock,
                    ) {
                        Ok(id) => id,
                        Err(err) => {
                            warn!(error = %err, "failed to create session row in SQLite");
                            info.session_id
                        }
                    };
                    info.session_id = db_id;
                    self.sessions
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .set_active_session_id(db_id);
                    *self
                        .active_db_session
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some((db_id, info.clone()));
                    self.sensors.update_active_session(Some(info.clone()));

                    if let Some(overlay) =
                        self.overlay.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                    {
                        if info.pid != 0 {
                            overlay.set_target_pid(Some(info.pid));
                        } else if info.is_mock {
                            self.mock_forced_preview.store(true, Ordering::Release);
                            self.mock_tick.store(0, Ordering::Release);
                            self.mock_history
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .clear();
                            overlay.set_preview(true);
                        }
                    }
                    self.notify_tray_sync();
                }
                SessionEvent::Ended {
                    info,
                    end_time_unix,
                    duration_s,
                    end_reason,
                    avg_fps,
                    low1_fps,
                    low01_fps,
                } => {
                    if info.pid != 0 {
                        self.tracker
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove_pid(info.pid);
                    }
                    let db_id = {
                        let mut active = self
                            .active_db_session
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        active
                            .take()
                            .map(|(id, _)| id)
                            .unwrap_or(info.session_id)
                    };

                    if let Err(err) = self.storage.end_session(
                        db_id,
                        end_time_unix,
                        duration_s as i64,
                        if avg_fps > 0.0 { Some(avg_fps) } else { None },
                        if low1_fps > 0.0 { Some(low1_fps) } else { None },
                        if low01_fps > 0.0 {
                            Some(low01_fps)
                        } else {
                            None
                        },
                        end_reason,
                    ) {
                        warn!(error = %err, db_id, "failed to finalize session row in SQLite");
                    }

                    self.sensors.update_active_session(None);
                    self.sensors.update_fps(FpsMetrics::default());

                    if let Some(overlay) =
                        self.overlay.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                    {
                        overlay.set_target_pid(None);
                        if self.mock_forced_preview.swap(false, Ordering::AcqRel) {
                            let cfg = self.config.load();
                            overlay.set_preview(cfg.overlay.preview_mode);
                        }
                    }
                    self.notify_tray_sync();
                }
            }
        }
    }

    fn handle_ipc(&self, req: IpcRequest) -> IpcResponse {
        match req {
            IpcRequest::Ping => IpcResponse::Pong {
                pid: std::process::id(),
                is_elevated: self.is_elevated,
                uptime_secs: self.start_instant.elapsed().as_secs(),
            },
            IpcRequest::ShowUi => {
                if let Err(err) = self.spawn_or_show_ui() {
                    warn!(error = %err, "ShowUi IPC failed to launch UI");
                }
                IpcResponse::Ack
            }
            IpcRequest::Shutdown => {
                let shutdown = self.shutdown.clone();
                let tray_raw = self.tray_hwnd.load(Ordering::Acquire);
                let embedded_mode = self.embedded_mode;
                let _ = thread::Builder::new()
                    .name("wg-shutdown-delay".into())
                    .spawn(move || {
                        thread::sleep(Duration::from_millis(60));
                        shutdown.cancel();
                        if embedded_mode {
                            post_close_ui_window();
                        } else if tray_raw != 0 {
                            let _ = unsafe {
                                PostMessageW(
                                    HWND(tray_raw as *mut std::ffi::c_void),
                                    WM_APP_QUIT,
                                    WPARAM(0),
                                    LPARAM(0),
                                )
                            };
                        }
                    });
                IpcResponse::Ack
            }
            IpcRequest::GetSnapshot => {
                self.touch_ui_heartbeat();
                let snap = (*self.sensors.latest()).clone();
                IpcResponse::Snapshot(snap)
            }
            IpcRequest::GetConfig => {
                self.touch_ui_heartbeat();
                let cfg = (**self.config.load()).clone();
                IpcResponse::Config(cfg)
            }
            IpcRequest::UpdateConfig(new_cfg) => {
                self.touch_ui_heartbeat();
                let saved = self.update_config_and_save(|cfg| {
                    *cfg = new_cfg;
                });
                Self::sync_autostart_from_config(&saved);
                IpcResponse::Config(saved)
            }
            IpcRequest::SetOverlayPreview(enabled) => {
                self.touch_ui_heartbeat();
                self.mock_forced_preview.store(false, Ordering::Release);
                self.apply_overlay_only(|cfg| cfg.overlay.preview_mode = enabled);
                IpcResponse::Ack
            }
            IpcRequest::SetOverlayVisible(enabled) => {
                self.touch_ui_heartbeat();
                self.apply_overlay_only(|cfg| cfg.overlay.enabled = enabled);
                IpcResponse::Ack
            }
            IpcRequest::SetOverlayLocked(locked) => {
                self.touch_ui_heartbeat();
                self.apply_overlay_only(|cfg| cfg.overlay.locked = locked);
                IpcResponse::Ack
            }
            IpcRequest::ResetFpsLows => {
                self.tracker
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .reset_lows(None);
                IpcResponse::Ack
            }
            IpcRequest::SetProcessScanActive(active) => {
                self.touch_ui_heartbeat();
                self.process_scan_active.store(active, Ordering::Release);
                IpcResponse::Ack
            }
            IpcRequest::GetTopProcesses => {
                self.touch_ui_heartbeat();
                if !self.process_scan_active.load(Ordering::Acquire) {
                    return IpcResponse::TopProcesses(Vec::new());
                }
                let entries = self
                    .scanner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .scan_top(30);
                IpcResponse::TopProcesses(entries)
            }
            IpcRequest::ListSessions { limit } => {
                self.touch_ui_heartbeat();
                match self.storage.list_sessions(limit.clamp(1, 500)) {
                    Ok(list) => IpcResponse::Sessions(list),
                    Err(err) => IpcResponse::Error(err.to_string()),
                }
            }
            IpcRequest::GetSessionDetail { session_id } => {
                self.touch_ui_heartbeat();
                match self.storage.get_session_detail(session_id) {
                    Ok(Some(detail)) => IpcResponse::SessionDetail(detail),
                    Ok(None) => IpcResponse::Error(format!("session {session_id} not found")),
                    Err(err) => IpcResponse::Error(err.to_string()),
                }
            }
            IpcRequest::DeleteSession { session_id } => {
                self.touch_ui_heartbeat();
                match self.storage.delete_session(session_id) {
                    Ok(_) => IpcResponse::Ack,
                    Err(err) => IpcResponse::Error(err.to_string()),
                }
            }
            IpcRequest::ExportSession {
                session_id,
                format,
                output_path,
            } => {
                self.touch_ui_heartbeat();
                let path = PathBuf::from(&output_path);
                match self.storage.export_session(session_id, format, &path) {
                    Ok(_row_count) => {
                        let byte_count = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                        IpcResponse::Exported {
                            output_path,
                            byte_count,
                        }
                    }
                    Err(err) => IpcResponse::Error(err.to_string()),
                }
            }
            IpcRequest::StartMockSession { exe_name } => {
                self.touch_ui_heartbeat();
                let name = if exe_name.trim().is_empty() {
                    "MockGame.exe".to_string()
                } else {
                    exe_name.trim().to_string()
                };
                match self
                    .sessions
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .start_mock_session(name)
                {
                    Ok(info) => IpcResponse::SessionStarted(info),
                    Err(err) => IpcResponse::Error(err.to_string()),
                }
            }
            IpcRequest::StopMockSession => {
                self.touch_ui_heartbeat();
                let _ = self
                    .sessions
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .stop_active_session(SessionEndReason::UserStopped);
                IpcResponse::Ack
            }
            IpcRequest::GetStorageStats => {
                self.touch_ui_heartbeat();
                match self.storage.storage_stats() {
                    Ok(stats) => IpcResponse::StorageStats(stats),
                    Err(err) => IpcResponse::Error(err.to_string()),
                }
            }
            IpcRequest::RequestElevateRestart => match launch_elevated_self(true) {
                Ok(()) => {
                    self.schedule_delayed_shutdown(80, "wg-elevate-exit");
                    IpcResponse::Ack
                }
                Err(err) => IpcResponse::Error(err),
            },
            IpcRequest::CheckForUpdates => {
                self.touch_ui_heartbeat();
                let update_cfg = self.config.load().update.clone();
                IpcResponse::UpdateState(self.updater.start_check(update_cfg))
            }
            IpcRequest::GetUpdateState => {
                self.touch_ui_heartbeat();
                IpcResponse::UpdateState(self.updater.snapshot())
            }
            IpcRequest::DownloadUpdate => {
                self.touch_ui_heartbeat();
                let update_cfg = self.config.load().update.clone();
                match self.updater.start_download(update_cfg) {
                    Ok(snap) => IpcResponse::UpdateState(snap),
                    Err(err) => IpcResponse::Error(err),
                }
            }
            IpcRequest::CancelUpdateDownload => {
                self.touch_ui_heartbeat();
                IpcResponse::UpdateState(self.updater.cancel_download())
            }
            IpcRequest::ApplyDownloadedUpdate => {
                self.touch_ui_heartbeat();
                match self.updater.apply_downloaded(std::process::id()) {
                    Ok(snap) => {
                        self.schedule_delayed_shutdown(80, "wg-update-exit");
                        IpcResponse::UpdateState(snap)
                    }
                    Err(err) => IpcResponse::Error(err),
                }
            }
        }
    }

    fn schedule_delayed_shutdown(&self, delay_ms: u64, thread_name: &str) {
        let shutdown = self.shutdown.clone();
        let tray_raw = self.tray_hwnd.load(Ordering::Acquire);
        let embedded_mode = self.embedded_mode;
        let _ = thread::Builder::new()
            .name(thread_name.into())
            .spawn(move || {
                thread::sleep(Duration::from_millis(delay_ms));
                shutdown.cancel();
                if embedded_mode {
                    post_close_ui_window();
                } else if tray_raw != 0 {
                    let _ = unsafe {
                        PostMessageW(
                            HWND(tray_raw as *mut std::ffi::c_void),
                            WM_APP_QUIT,
                            WPARAM(0),
                            LPARAM(0),
                        )
                    };
                }
            });
    }

    fn build_mock_fps_metrics(&self, existing_mouse: Option<u32>) -> FpsMetrics {
        let tick = self.mock_tick.fetch_add(1, Ordering::Relaxed);
        let t = tick as f32 * 0.25;
        let fps = (118.0 + (t * 0.9).sin() * 18.0 + (t * 2.1).cos() * 6.0).clamp(48.0, 165.0);
        let dt_ms = 1000.0 / fps;
        let spike = if tick.is_multiple_of(17) { 1.45 } else { 1.0 };
        let frame_time_ms = (dt_ms * spike).min(48.0);
        let mut hist = self.mock_history.lock().unwrap_or_else(|e| e.into_inner());
        if hist.len() >= FRAME_TIME_HISTORY_CAP {
            hist.remove(0);
        }
        hist.push(frame_time_ms);
        FpsMetrics {
            target_pid: Some(0),
            fps,
            frame_time_ms,
            fps_1_low: (fps * 0.78).max(30.0),
            fps_01_low: (fps * 0.64).max(20.0),
            frame_time_history_ms: hist.clone(),
            sample_count: tick + 1,
            is_degraded: false,
            render_api: RenderApi::Dxgi,
            mouse_polling_hz: existing_mouse.or(Some(1000)),
        }
    }
}

pub fn launch_elevated_self(show_ui: bool) -> Result<(), String> {
    let exe_path = std::env::current_exe().map_err(|e| format!("获取自身路径失败: {e}"))?;
    let mut args = format!("--wait-exit-pid {}", std::process::id());
    if !show_ui {
        args.push_str(" --minimized");
    }
    let exe_wide: Vec<u16> = exe_path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let args_wide: Vec<u16> = args.encode_utf16().chain(std::iter::once(0)).collect();

    let res = unsafe {
        ShellExecuteW(
            None,
            w!("runas"),
            PCWSTR(exe_wide.as_ptr()),
            PCWSTR(args_wide.as_ptr()),
            None,
            SW_SHOWNORMAL,
        )
    };
    let code = res.0 as isize;
    if code <= 32 {
        return Err(format!(
            "管理员重启被取消或失败 (ShellExecuteW code={code})"
        ));
    }
    Ok(())
}

struct DaemonInit {
    ctx: Arc<DaemonContext>,
    config: AppConfig,
    db_path: PathBuf,
    shutdown: CancelSignal,
    session_event_rx: crossbeam_channel::Receiver<SessionEvent>,
    overlay_event_rx: crossbeam_channel::Receiver<OverlayEvent>,
}

fn init_daemon_context(embedded_mode: bool) -> Result<DaemonInit, i32> {
    let config_path = AppConfig::default_config_path();
    let config = match AppConfig::load_from(&config_path) {
        Ok(cfg) => cfg,
        Err(err) => {
            warn!(error = %err, "failed to load config; using defaults");
            AppConfig::default()
        }
    };
    if !config_path.exists() {
        if let Err(err) = config.save_to(&config_path) {
            warn!(error = %err, path = %config_path.display(), "failed to write initial default config");
        }
    }

    let db_path = config.default_db_path();
    let storage = match StorageHandle::open_with_path(&db_path) {
        Ok(s) => s,
        Err(err) => {
            warn!(error = %err, path = %db_path.display(), "failed to open SQLite file; falling back to in-memory DB");
            match StorageHandle::open_in_memory() {
                Ok(mem) => mem,
                Err(mem_err) => {
                    tracing::error!(error = %mem_err, "failed to initialize storage");
                    return Err(1);
                }
            }
        }
    };

    let is_elevated = is_current_process_elevated();
    let shutdown = match CancelSignal::new() {
        Ok(s) => s,
        Err(err) => {
            tracing::error!(error = %err, "failed to create shutdown CancelSignal");
            return Err(1);
        }
    };

    let job_object = if embedded_mode {
        None
    } else {
        match JobObjectGuard::new() {
            Ok(job) => Some(job),
            Err(err) => {
                warn!(error = %err, "JobObjectGuard creation failed; UI child cleanup will rely on exit monitor");
                None
            }
        }
    };

    let mut sensor_engine = SensorEngine::new(SensorEngineConfig::from_app_config(&config));
    if let Err(err) = sensor_engine.start() {
        warn!(error = %err, "failed to start SensorEngine worker thread");
    }
    let sensors = Arc::new(sensor_engine);

    let tracker = Arc::new(Mutex::new(FpsTracker::new()));
    let etw_engine = EtwFpsEngine::start(Arc::clone(&tracker));
    let initial_etw_status = etw_engine.wait_until_initialized(Duration::from_millis(250));
    sensors.update_etw_status(initial_etw_status);

    let (session_event_tx, session_event_rx) = unbounded::<SessionEvent>();
    let session_manager = SessionManager::new(session_event_tx);

    let (overlay_event_tx, overlay_event_rx) = unbounded::<OverlayEvent>();
    let overlay_controller = match OverlayController::spawn_with_options(
        config.overlay.clone(),
        sensors.snapshot(),
        overlay_event_tx,
        OverlayOptions {
            enable_mouse_raw_input: true,
        },
    ) {
        Ok(ctrl) => Some(ctrl),
        Err(err) => {
            warn!(error = %err, "failed to start overlay controller; continuing headless");
            None
        }
    };

    let ctx = Arc::new(DaemonContext {
        config: Arc::new(ArcSwap::from_pointee(config.clone())),
        config_lock: Mutex::new(()),
        config_path,
        start_instant: Instant::now(),
        is_elevated,
        embedded_mode,
        shutdown: shutdown.clone(),
        tray_hwnd: AtomicIsize::new(0),
        ui_last_heartbeat_ms: AtomicU64::new(0),
        process_scan_active: AtomicBool::new(false),
        mock_forced_preview: AtomicBool::new(false),
        mock_tick: AtomicU64::new(0),
        mock_history: Mutex::new(Vec::with_capacity(FRAME_TIME_HISTORY_CAP)),
        ui_child: Mutex::new(None),
        job_object,
        storage,
        sensors,
        scanner: Mutex::new(ProcessScanner::new()),
        tracker,
        etw: Mutex::new(Some(etw_engine)),
        sessions: Mutex::new(session_manager),
        active_db_session: Mutex::new(None),
        overlay: Mutex::new(overlay_controller),
        updater: Arc::new(updater::UpdateManager::new(
            wg_core::APP_VERSION,
            wg_core::is_portable_mode(),
        )),
    });

    Ok(DaemonInit {
        ctx,
        config,
        db_path,
        shutdown,
        session_event_rx,
        overlay_event_rx,
    })
}

fn start_ipc_and_loop(
    ctx: &Arc<DaemonContext>,
    shutdown: &CancelSignal,
    session_event_rx: crossbeam_channel::Receiver<SessionEvent>,
    overlay_event_rx: crossbeam_channel::Receiver<OverlayEvent>,
) -> (Option<IpcServer>, Option<JoinHandle<()>>) {
    let ipc_server = {
        let ctx_ipc = Arc::clone(ctx);
        match IpcServer::start(shutdown.clone(), move |req| ctx_ipc.handle_ipc(req)) {
            Ok(server) => Some(server),
            Err(err) => {
                warn!(error = %err, "failed to start IPC server");
                None
            }
        }
    };

    let loop_handle = {
        let ctx_bg = Arc::clone(ctx);
        let cancel_bg = shutdown.clone();
        thread::Builder::new()
            .name("wg-daemon-loop".to_string())
            .spawn(move || {
                daemon_background_loop(ctx_bg, cancel_bg, session_event_rx, overlay_event_rx);
            })
            .ok()
    };

    (ipc_server, loop_handle)
}

fn shutdown_daemon_components(
    ctx: &Arc<DaemonContext>,
    shutdown: &CancelSignal,
    ipc_server: &mut Option<IpcServer>,
    loop_handle: &mut Option<JoinHandle<()>>,
) {
    info!("WatchGame daemon shutting down");
    ctx.updater.cancel_active();
    shutdown.cancel();

    if let Some(mut ipc) = ipc_server.take() {
        ipc.stop();
    }
    if let Some(handle) = loop_handle.take() {
        let _ = handle.join();
    }
    ctx.terminate_ui_child();
    if let Some(mut overlay) = ctx
        .overlay
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    {
        overlay.shutdown();
    }
    if let Some(mut etw) = ctx.etw.lock().unwrap_or_else(|e| e.into_inner()).take() {
        etw.stop();
    }
    let _ = ctx.storage.flush();
    ctx.storage.shutdown();
    info!("WatchGame daemon exited cleanly");
}

/// In-process daemon runtime used under Low Mandatory Level so the main thread can host `eframe`
/// directly without creating a tray icon or spawning a child process.
pub struct EmbeddedDaemon {
    ctx: Arc<DaemonContext>,
    shutdown: CancelSignal,
    ipc_server: Option<IpcServer>,
    loop_handle: Option<JoinHandle<()>>,
}

impl EmbeddedDaemon {
    pub fn shutdown(mut self) {
        shutdown_daemon_components(
            &self.ctx,
            &self.shutdown,
            &mut self.ipc_server,
            &mut self.loop_handle,
        );
    }
}

pub fn start_embedded_daemon() -> Result<EmbeddedDaemon, i32> {
    let init = init_daemon_context(true)?;
    let (ipc_server, loop_handle) = start_ipc_and_loop(
        &init.ctx,
        &init.shutdown,
        init.session_event_rx,
        init.overlay_event_rx,
    );
    init.ctx.touch_ui_heartbeat();
    info!(
        pid = std::process::id(),
        elevated = init.ctx.is_elevated,
        data_dir = %AppConfig::default_data_dir().display(),
        config = %init.ctx.config_path.display(),
        db = %init.db_path.display(),
        mode = "embedded_low_il",
        "WatchGame daemon ready"
    );
    Ok(EmbeddedDaemon {
        ctx: init.ctx,
        shutdown: init.shutdown,
        ipc_server,
        loop_handle,
    })
}

pub fn run_daemon(start_minimized: bool) -> i32 {
    let init = match init_daemon_context(false) {
        Ok(i) => i,
        Err(code) => return code,
    };
    let ctx = init.ctx;
    let config = init.config;
    let db_path = init.db_path;
    let shutdown = init.shutdown;
    let is_elevated = ctx.is_elevated;

    // Hidden Win32 message window keeps tray-icon event loop clean & responsive to cross-thread quit.
    let hidden_win = HiddenMsgWindow::create();
    if let Some(ref w) = hidden_win {
        ctx.tray_hwnd.store(w.raw_hwnd(), Ordering::Release);
    }

    let tray = {
        let ctx_tray = Arc::clone(&ctx);
        match TrayController::new(
            &config.overlay,
            autostart::is_enabled(),
            is_elevated,
            move |action| match action {
                TrayAction::ShowUi => {
                    if let Err(err) = ctx_tray.spawn_or_show_ui() {
                        warn!(error = %err, "tray ShowUi failed to launch UI");
                    }
                }
                TrayAction::ToggleOverlayVisible => {
                    ctx_tray.apply_overlay_only(|c| c.overlay.enabled = !c.overlay.enabled);
                }
                TrayAction::ToggleOverlayPreview => {
                    ctx_tray.mock_forced_preview.store(false, Ordering::Release);
                    ctx_tray
                        .apply_overlay_only(|c| c.overlay.preview_mode = !c.overlay.preview_mode);
                }
                TrayAction::ToggleOverlayLock => {
                    ctx_tray.apply_overlay_only(|c| c.overlay.locked = !c.overlay.locked);
                }
                TrayAction::ToggleAutostart => {
                    let target = !autostart::is_enabled();
                    match autostart::set_enabled(target) {
                        Ok(()) => {
                            let _ = ctx_tray
                                .update_config_and_save(|c| c.general.autostart = target);
                        }
                        Err(err) => {
                            warn!(error = %err, "failed to toggle autostart");
                        }
                    }
                }
                TrayAction::ElevateRestart => {
                    if launch_elevated_self(true).is_ok() {
                        ctx_tray.request_shutdown();
                    }
                }
                TrayAction::Quit => ctx_tray.request_shutdown(),
            },
        ) {
            Ok(t) => Some(t),
            Err(err) => {
                warn!(error = %err, "failed to create system tray icon");
                None
            }
        }
    };

    let (mut ipc_server, mut loop_handle) = start_ipc_and_loop(
        &ctx,
        &shutdown,
        init.session_event_rx,
        init.overlay_event_rx,
    );

    if !start_minimized {
        if let Err(err) = ctx.spawn_or_show_ui() {
            tracing::error!(error = %err, "initial UI launch failed");
            crate::show_error_dialog(
                crate::ERROR_DIALOG_TITLE,
                &format!("无法启动 WatchGame 主界面进程:\n{err}"),
            );
        }
    }

    info!(
        pid = std::process::id(),
        elevated = is_elevated,
        data_dir = %AppConfig::default_data_dir().display(),
        config = %ctx.config_path.display(),
        db = %db_path.display(),
        "WatchGame daemon ready"
    );

    // Win32 message pump for tray-icon and cross-thread control notifications.
    if hidden_win.is_some() {
        let mut msg = MSG::default();
        while !shutdown.is_cancelled() {
            let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            if ret.0 <= 0 {
                break;
            }
            if msg.message == WM_APP_QUIT {
                break;
            }
            if msg.message == WM_APP_SYNC_TRAY {
                if let Some(ref tray_ctrl) = tray {
                    let cfg = ctx.config.load();
                    let in_game = ctx
                        .active_db_session
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .is_some();
                    tray_ctrl.sync_state(
                        &cfg.overlay,
                        autostart::is_enabled(),
                        in_game,
                        is_elevated,
                    );
                }
                continue;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    } else {
        while !shutdown.is_cancelled() {
            let _ = shutdown.wait_timeout(Duration::from_millis(250));
        }
    }

    drop(tray);
    drop(hidden_win);
    shutdown_daemon_components(&ctx, &shutdown, &mut ipc_server, &mut loop_handle);
    0
}

fn daemon_background_loop(
    ctx: Arc<DaemonContext>,
    cancel: CancelSignal,
    session_event_rx: crossbeam_channel::Receiver<SessionEvent>,
    overlay_event_rx: crossbeam_channel::Receiver<OverlayEvent>,
) {
    let timer = HighResTimer::new().ok();
    let mut last_scan = Instant::now() - GAME_SCAN_INTERVAL;
    let mut last_sample_write = Instant::now() - Duration::from_secs(10);
    let mut last_proc_snapshot = Instant::now();
    let mut mouse_window = TimestampMouseWindow::default();

    while !cancel.is_cancelled() {
        let loop_now = Instant::now();
        // 1. Drain overlay events (hotkeys, dragged offsets, passive raw mouse events).
        while let Ok(ev) = overlay_event_rx.try_recv() {
            match ev {
                OverlayEvent::ToggleVisible => {
                    ctx.apply_overlay_only(|c| c.overlay.enabled = !c.overlay.enabled);
                }
                OverlayEvent::ToggleLock => {
                    ctx.apply_overlay_only(|c| c.overlay.locked = !c.overlay.locked);
                }
                OverlayEvent::ResetLows => {
                    ctx.tracker
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .reset_lows(None);
                }
                OverlayEvent::PositionDragged { offset_x, offset_y } => {
                    ctx.apply_overlay_only(|c| {
                        c.overlay.offset_x = offset_x as f32;
                        c.overlay.offset_y = offset_y as f32;
                    });
                }
                OverlayEvent::MouseActivity { timestamp_ns } => {
                    mouse_window.record(timestamp_ns, loop_now);
                }
            }
        }
        let mouse_hz = mouse_window.current_hz(loop_now);

        // 2. Drain session lifecycle events and persist starts/ends to SQLite.
        ctx.handle_session_events(&session_event_rx);

        // 3. Reap exited game sessions (kernel wait thread already set ended_once).
        let active_info = {
            let mut mgr = ctx.sessions.lock().unwrap_or_else(|e| e.into_inner());
            mgr.reap_ended();
            mgr.active_session()
        };
        // Re-drain in case reaping coincided with exit event.
        ctx.handle_session_events(&session_event_rx);

        let cfg = ctx.config.load();
        let etw_status = ctx
            .etw
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|e| e.status())
            .unwrap_or(EtwStatus::Stopped);
        let is_etw_active = matches!(etw_status, EtwStatus::Active);
        ctx.sensors.update_etw_status(etw_status);

        // 4. PowerMode switching.
        let next_mode = if active_info.is_some() {
            PowerMode::InGameOverlay
        } else if ctx.has_recent_ui_activity() {
            PowerMode::DesktopVisible
        } else if cfg.general.idle_sleep_enabled {
            PowerMode::TrayIdle
        } else {
            PowerMode::DesktopVisible
        };
        ctx.sensors.set_power_mode(next_mode);

        // 5. Push FPS snapshot & record game samples.
        let now_instant = Instant::now();
        if let Some(mut info) = active_info {
            let current_db_id = ctx
                .active_db_session
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|(id, _)| *id)
                .unwrap_or(info.session_id);
            info.session_id = current_db_id;
            ctx.sensors.update_active_session(Some(info.clone()));

            let latest_snap = ctx.sensors.latest();
            let fps_metrics = if info.is_mock && info.pid == 0 {
                ctx.build_mock_fps_metrics(mouse_hz)
            } else {
                let mut tracker = ctx.tracker.lock().unwrap_or_else(|e| e.into_inner());
                let mut m = tracker.snapshot(Some(info.pid), current_qpc_ns());
                m.mouse_polling_hz = mouse_hz;
                m
            };

            ctx.sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .record_session_fps(
                    fps_metrics.fps,
                    fps_metrics.fps_1_low,
                    fps_metrics.fps_01_low,
                );
            ctx.sensors.update_fps(fps_metrics.clone());

            let sample_interval =
                Duration::from_millis(cfg.general.sample_interval_ms.clamp(250, 10_000));
            if now_instant.duration_since(last_sample_write) >= sample_interval {
                last_sample_write = now_instant;
                let gpu = latest_snap
                    .gpus
                    .iter()
                    .find(|g| !g.is_virtual)
                    .or_else(|| latest_snap.gpus.first());
                let disk_temp = latest_snap.disks.iter().filter_map(|d| d.temp_c).next();
                let (net_down, net_up) = latest_snap.network.iter().fold((0.0f32, 0.0f32), |acc, n| {
                    (acc.0 + n.download_kb_s, acc.1 + n.upload_kb_s)
                });
                let sample = SessionSampleRow {
                    ts_unix_ms: Utc::now().timestamp_millis(),
                    fps: fps_metrics.fps,
                    frame_time_ms: fps_metrics.frame_time_ms,
                    fps_1_low: fps_metrics.fps_1_low,
                    fps_01_low: fps_metrics.fps_01_low,
                    cpu_usage_pct: latest_snap.cpu.total_usage_pct,
                    cpu_temp_c: latest_snap.cpu.temp_c,
                    cpu_clock_mhz: latest_snap.cpu.avg_clock_mhz,
                    cpu_power_w: latest_snap.cpu.power_w,
                    gpu_usage_pct: gpu.map_or(0.0, |g| g.usage_pct),
                    gpu_temp_c: gpu.and_then(|g| g.temp_c),
                    gpu_clock_mhz: gpu.and_then(|g| g.clock_mhz),
                    gpu_power_w: gpu.and_then(|g| g.power_w),
                    vram_used_mb: gpu.map_or(0.0, |g| g.vram_used_mb),
                    ram_used_mb: latest_snap.memory.used_mb,
                    disk_temp_c: disk_temp,
                    net_down_kb_s: net_down,
                    net_up_kb_s: net_up,
                    mouse_polling_hz: fps_metrics.mouse_polling_hz,
                };
                let _ = ctx.storage.push_sample_with_pe(
                    current_db_id,
                    sample,
                    latest_snap.cpu.p_core_usage_pct,
                    latest_snap.cpu.e_core_usage_pct,
                );
            }

            if cfg.general.record_process_snapshots
                && now_instant.duration_since(last_proc_snapshot) >= PROCESS_SNAPSHOT_INTERVAL
            {
                last_proc_snapshot = now_instant;
                let top = ctx
                    .scanner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .scan_top(15);
                if let Ok(json) = serde_json::to_string(&top) {
                    let offset_ms =
                        (Utc::now().timestamp() - info.start_time_unix).max(0) * 1000;
                    let _ = ctx
                        .storage
                        .push_process_snapshot(current_db_id, offset_ms, json);
                }
            }
        } else {
            ctx.sensors.update_active_session(None);
            let mut next_fps = FpsMetrics {
                mouse_polling_hz: mouse_hz,
                ..Default::default()
            };
            if is_etw_active {
                if let Some(fg_pid) = query_foreground_pid() {
                    let self_pid = std::process::id();
                    if fg_pid != self_pid {
                        if let Some(exe_name) = query_process_exe_basename(fg_pid) {
                            if is_foreground_preview_eligible(
                                fg_pid,
                                self_pid,
                                &exe_name,
                                &cfg.game_detection.blacklist_exes,
                            ) {
                                let mut tracker =
                                    ctx.tracker.lock().unwrap_or_else(|e| e.into_inner());
                                let mut m = tracker.snapshot(Some(fg_pid), current_qpc_ns());
                                if m.fps >= FOREGROUND_PREVIEW_MIN_FPS
                                    && m.sample_count >= FOREGROUND_PREVIEW_MIN_SAMPLES
                                {
                                    m.mouse_polling_hz = mouse_hz;
                                    next_fps = m;
                                }
                            }
                        }
                    }
                }
            }
            let prev_fps = ctx.sensors.latest().fps.clone();
            let is_idle_fps = next_fps.target_pid.is_none() && next_fps.fps == 0.0;
            let was_idle_fps = prev_fps.target_pid.is_none() && prev_fps.fps == 0.0;
            if !(is_idle_fps
                && was_idle_fps
                && prev_fps.mouse_polling_hz == next_fps.mouse_polling_hz)
            {
                ctx.sensors.update_fps(next_fps);
            }
            // 6. Periodically scan exact whitelist for game launch when idle.
            if now_instant.duration_since(last_scan) >= GAME_SCAN_INTERVAL {
                last_scan = now_instant;
                let tracker_guard = ctx.tracker.lock().unwrap_or_else(|e| e.into_inner());
                let started = {
                    let mut mgr = ctx.sessions.lock().unwrap_or_else(|e| e.into_inner());
                    scan_for_game(&cfg.game_detection, &tracker_guard, &mut mgr)
                };
                drop(tracker_guard);
                if started.is_some() {
                    last_proc_snapshot = Instant::now();
                    ctx.handle_session_events(&session_event_rx);
                }
            }
        }

        let wait_dur = Duration::from_millis(500);
        if let Some(ref t) = timer {
            if t.sleep_or_cancel(wait_dur, &cancel).unwrap_or(false) {
                break;
            }
        } else if cancel.wait_timeout(wait_dur) {
            break;
        }
    }

    // Close active session with AppShutdown and persist synchronously before exiting loop.
    let _ = ctx
        .sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .stop_active_session(SessionEndReason::AppShutdown);
    ctx.handle_session_events(&session_event_rx);
    debug!("daemon background loop exited");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batched_mouse_timestamps_preserve_1000hz_rate() {
        let mut window = TimestampMouseWindow::default();
        let wall = Instant::now();
        // Simulate 1000 Hz mouse drained all at once after a 1s batch delay.
        for i in 0..=1000u64 {
            window.record(1_000_000_000 + i * 1_000_000, wall);
        }
        assert_eq!(window.current_hz(wall), Some(1000));
        // Still fresh inside 1.5s stale window.
        assert_eq!(
            window.current_hz(wall + Duration::from_millis(500)),
            Some(1000)
        );
        // Decays cleanly after stale timeout.
        assert_eq!(window.current_hz(wall + Duration::from_secs(2)), None);
    }

    #[test]
    fn batched_500ms_burst_estimates_true_rate() {
        let mut window = TimestampMouseWindow::default();
        let wall = Instant::now();
        // Simulate 500ms worth of 1000 Hz events drained together in one tick.
        for i in 0..=500u64 {
            window.record(500_000_000 + i * 1_000_000, wall);
        }
        assert_eq!(window.current_hz(wall), Some(1000));
    }

    #[test]
    fn foreground_preview_eligibility_filters_self_and_blacklist() {
        let blacklist = vec!["WatchGame.exe".to_string(), "chrome.exe".to_string()];
        assert!(!is_foreground_preview_eligible(0, 100, "game.exe", &blacklist));
        assert!(!is_foreground_preview_eligible(100, 100, "game.exe", &blacklist));
        assert!(!is_foreground_preview_eligible(200, 100, "CHROME.EXE", &blacklist));
        assert!(!is_foreground_preview_eligible(200, 100, "", &blacklist));
        assert!(is_foreground_preview_eligible(200, 100, "UnlistedApp3D.exe", &blacklist));
    }
}
