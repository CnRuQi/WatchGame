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
use wg_core::config::{AppConfig, OverlayConfig, OverlayPreset, PerGameProfile};
use wg_core::handle::{
    is_current_process_elevated, open_process_query_limited, CancelSignal, HighResTimer,
    JobObjectGuard, OwnedWinHandle,
};
use wg_core::ipc::{IpcRequest, IpcResponse};
use wg_core::model::{
    ActiveSessionInfo, AlertState, BenchmarkStatus, EtwStatus, FpsMetrics, PowerMode, PresentMode,
    RenderApi, SessionEndReason, SessionSampleRow, FRAME_TIME_HISTORY_CAP,
};
use wg_fps::{
    current_qpc_ns, query_foreground_presenting_pid, scan_for_foreground_heuristic, scan_for_game,
    BenchmarkCapture, EtwFpsEngine, FpsTracker, HeuristicAutoDetectState, SessionEvent,
    SessionManager,
};
use wg_overlay::{OverlayController, OverlayEvent, OverlayOptions};
use wg_sensors::{ProcessScanner, SensorEngine, SensorEngineConfig};
use wg_storage::StorageHandle;
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CreateEventW, OpenEventW, QueryFullProcessImageNameW, SetEvent, EVENT_MODIFY_STATE,
    PROCESS_NAME_WIN32,
};
use windows::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW,
    GetMessageW, IsIconic, PostMessageW, RegisterClassW, SetForegroundWindow, ShowWindow,
    TranslateMessage, UnregisterClassW, HWND_MESSAGE, MSG, SW_SHOW, SW_SHOWNORMAL, WM_APP,
    WM_CLOSE, WNDCLASSW,
};

use crate::autostart;
use crate::cache_cleanup;
use crate::ipc_server::IpcServer;
use crate::tray::{TrayAction, TrayController};
use crate::weather::WeatherController;

#[path = "updater.rs"]
pub(crate) mod updater;

const WM_APP_QUIT: u32 = WM_APP + 201;
const WM_APP_SYNC_TRAY: u32 = WM_APP + 202;
const WM_APP_SYNC_TOOLTIP: u32 = WM_APP + 203;
const TRAY_TOOLTIP_INTERVAL: Duration = Duration::from_secs(2);
const DEEP_IDLE_AFTER: Duration = Duration::from_secs(30);
const GAME_SCAN_IDLE_INTERVAL: Duration = Duration::from_secs(2);
const MIN_HEURISTIC_SESSION_SECS: u64 = 3;
const DIAGNOSTICS_LOG_TAIL_LINES: usize = 100;
const DIAGNOSTICS_LOG_READ_CAP_BYTES: u64 = 512 * 1024;
pub(crate) fn open_overlay_tab_event_name() -> String {
    format!(r"Local\WatchGame_OpenOverlayTab_v1{}", wg_core::ipc::instance_suffix())
}
pub(crate) fn open_history_tab_event_name() -> String {
    format!(r"Local\WatchGame_OpenHistoryTab_v1{}", wg_core::ipc::instance_suffix())
}

const GAME_SCAN_INTERVAL: Duration = Duration::from_secs(1);
const ETW_HEALTH_INTERVAL: Duration = Duration::from_secs(2);
const PROCESS_SNAPSHOT_INTERVAL: Duration = Duration::from_secs(60);
const UI_HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(5);
const MOUSE_WINDOW_NS: u64 = 1_000_000_000;
const MOUSE_STALE_TIMEOUT: Duration = Duration::from_millis(1500);
const MOUSE_MAX_EVENTS: usize = 16_384;
const FOREGROUND_PREVIEW_MIN_FPS: f32 = 5.0;
const FOREGROUND_PREVIEW_MIN_SAMPLES: u64 = 5;

fn signal_named_event(name: &str) {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let sa = wg_core::current_user_security_attributes();
    let opened = unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wide.as_ptr())) }
        .or_else(|_| unsafe { CreateEventW(sa.as_ref().map(|g| g.as_ptr()), false, false, PCWSTR(wide.as_ptr())) });
    if let Ok(raw) = opened {
        if let Ok(handle) = OwnedWinHandle::from_win32(raw) {
            let _ = unsafe { SetEvent(handle.as_win32()) };
        }
    }
}

fn create_named_event(name: &str) -> Option<OwnedWinHandle> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let sa = wg_core::current_user_security_attributes();
    let raw = unsafe { CreateEventW(sa.as_ref().map(|g| g.as_ptr()), false, false, PCWSTR(wide.as_ptr())) }.ok()?;
    OwnedWinHandle::from_win32(raw).ok()
}

fn signal_open_overlay_tab_event() {
    signal_named_event(&open_overlay_tab_event_name());
}

fn signal_open_history_tab_event() {
    signal_named_event(&open_history_tab_event_name());
}

pub(crate) fn create_open_overlay_tab_event() -> Option<OwnedWinHandle> {
    create_named_event(&open_overlay_tab_event_name())
}

pub(crate) fn create_open_history_tab_event() -> Option<OwnedWinHandle> {
    create_named_event(&open_history_tab_event_name())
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
                    SW_SHOWNORMAL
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

#[derive(Debug, Clone)]
struct PinnedTarget {
    pid: u32,
    exe_name: String,
    exe_path: Option<String>,
}

fn next_overlay_preset(current: OverlayPreset) -> OverlayPreset {
    match current {
        OverlayPreset::CompactBar => OverlayPreset::MinimalFps,
        OverlayPreset::MinimalFps => OverlayPreset::DetailedCard,
        OverlayPreset::DetailedCard => OverlayPreset::FullMonitor,
        OverlayPreset::FullMonitor => OverlayPreset::CompactBar,
    }
}

struct DaemonContext {
    config: Arc<ArcSwap<AppConfig>>,
    config_lock: Mutex<()>,
    config_path: PathBuf,
    db_path: PathBuf,
    start_instant: Instant,
    is_elevated: bool,
    embedded_mode: bool,
    shutdown: CancelSignal,
    tray_hwnd: AtomicIsize,
    ui_last_heartbeat_ms: AtomicU64,
    process_scan_active: AtomicBool,
    stats_polling_active: AtomicBool,
    etw_health: Mutex<(u32, u32, u64)>,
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
    active_session_is_heuristic: AtomicBool,
    active_session_frame_samples: AtomicU64,
    active_profile_exe: Mutex<Option<String>>,
    benchmark: Mutex<Option<BenchmarkCapture>>,
    last_alert_notify_at: Mutex<Option<Instant>>,
    tray_tooltip_text: Mutex<String>,
    pinned_target: Mutex<Option<PinnedTarget>>,
    overlay: Mutex<Option<OverlayController>>,
    weather: Mutex<WeatherController>,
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

    fn spawn_or_show_ui(&self, open_overlay_tab: bool) -> Result<(), String> {
        self.spawn_or_show_ui_tab(open_overlay_tab.then_some("overlay"))
    }

    fn spawn_or_show_ui_tab(&self, tab: Option<&str>) -> Result<(), String> {
        self.touch_ui_heartbeat();
        match tab {
            Some("overlay") => signal_open_overlay_tab_event(),
            Some("history") => signal_open_history_tab_event(),
            _ => {}
        }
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
        let suffix = wg_core::ipc::instance_suffix();
        let mut args = vec!["--ui", "--daemon-pid", &pid_str];
        if !suffix.is_empty() {
            args.push("--instance-suffix");
            args.push(&suffix);
        }
        if let Some(tab_name) = tab {
            args.push("--tab");
            args.push(tab_name);
        }
        match Command::new(exe_path).args(&args).spawn() {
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

    fn effective_overlay_for(&self, cfg: &AppConfig) -> OverlayConfig {
        let profile_exe = self
            .active_profile_exe
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(exe) = profile_exe {
            if let Some(profile) = cfg.resolve_profile(&exe) {
                let mut eff = PerGameProfile::apply_profile(&cfg.overlay, profile);
                eff.preview_mode = cfg.overlay.preview_mode;
                return eff;
            }
        }
        cfg.overlay.clone()
    }

    fn push_effective_overlay(&self, cfg: &AppConfig, force_redraw: bool) {
        let eff = self.effective_overlay_for(cfg);
        if let Some(overlay) = self.overlay.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            overlay.update_config(eff);
            overlay.set_benchmark_hotkey(cfg.benchmark.hotkey_benchmark.clone());
            if force_redraw {
                overlay.force_redraw();
            }
        }
    }

    fn start_benchmark(&self, duration_secs: Option<u32>) -> Result<BenchmarkStatus, String> {
        let active = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_session();
        let Some(info) = active else {
            return Err("请先启动或强绑游戏会话（或启动模拟会话）后再开始 Benchmark 录帧".to_string());
        };
        let cfg = self.config.load();
        let effective_duration = match duration_secs {
            Some(secs) => Some(secs),
            None => Some(cfg.benchmark.default_duration_secs),
        };
        let now = Instant::now();
        let cap = BenchmarkCapture::start(info.exe_name, effective_duration, now);
        let status = cap.status(now);
        *self.benchmark.lock().unwrap_or_else(|e| e.into_inner()) = Some(cap);
        self.sensors.update_benchmark(status.clone());
        self.notify_tray_sync();
        Ok(status)
    }

    fn stop_benchmark(&self, mark_history: bool, override_db_id: Option<i64>) -> BenchmarkStatus {
        let now = Instant::now();
        let status = {
            let mut guard = self.benchmark.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cap) = guard.as_mut() {
                if cap.is_active() {
                    let _ = cap.finish(now);
                }
                cap.status(now)
            } else {
                BenchmarkStatus::default()
            }
        };
        self.sensors.update_benchmark(status.clone());
        if mark_history && self.config.load().benchmark.auto_save_history {
            let db_id = override_db_id.or_else(|| {
                self.active_db_session
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .map(|(id, _)| *id)
            });
            if let Some(id) = db_id {
                if let Err(err) = self.storage.mark_session_benchmark(id, true) {
                    warn!(error = %err, db_id = id, "failed to mark session as benchmark");
                }
            }
        }
        self.notify_tray_sync();
        status
    }

    fn toggle_benchmark(&self) {
        let is_active = self
            .benchmark
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(BenchmarkCapture::is_active);
        if is_active {
            let _ = self.stop_benchmark(true, None);
        } else if let Err(err) = self.start_benchmark(None) {
            warn!(error = %err, "benchmark toggle failed");
        }
    }

    fn is_benchmark_active(&self) -> bool {
        self.benchmark
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(BenchmarkCapture::is_active)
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

        self.push_effective_overlay(&next, false);
        self.notify_tray_sync();
        next
    }

    fn apply_overlay_only<F>(&self, mutate: F)
    where
        F: FnOnce(&mut AppConfig),
    {
        let _ = self.update_config_and_save(mutate);
    }

    /// Update runtime-only `overlay.preview_mode` strictly in memory (never written to disk).
    /// Returns the effective in-memory config so IPC callers can echo actual state to UI.
    fn set_preview_runtime(&self, enabled: bool) -> AppConfig {
        let next = {
            let _lock = self.config_lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut next = (**self.config.load()).clone();
            next.overlay.preview_mode = enabled;
            // Explicit preview must be able to show the overlay even if the user previously turned
            // the persistent overlay switch off (kept in memory only; not saved to config.toml).
            if enabled && !next.overlay.enabled {
                next.overlay.enabled = true;
            }
            self.config.store(Arc::new(next.clone()));
            next
        };
        self.push_effective_overlay(&next, true);
        self.notify_tray_sync();
        next
    }

    fn apply_etw_health_to_snapshot(&self, snap: &mut wg_core::model::MetricsSnapshot) {
        let (events_lost, buffers_lost, decode_fallback) = *self
            .etw_health
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        snap.diagnostics.etw_events_lost = events_lost;
        snap.diagnostics.etw_buffers_lost = buffers_lost;
        snap.diagnostics.etw_decode_fallback_count = decode_fallback;
    }

    fn sync_autostart_from_config(cfg: &AppConfig) {
        let current = autostart::read_command();
        if cfg.general.autostart {
            let Ok(exe_path) = std::env::current_exe() else {
                return;
            };
            let desired = autostart::desired_command(&exe_path, cfg.general.autostart_delay_secs);
            if current.as_deref() != Some(desired.as_str()) {
                if let Err(err) = autostart::set_enabled(true, cfg.general.autostart_delay_secs) {
                    warn!(error = %err, "failed to sync autostart registry setting");
                }
            }
        } else if current.is_some() {
            if let Err(err) = autostart::set_enabled(false, 0) {
                warn!(error = %err, "failed to disable autostart registry setting");
            }
        }
    }

    fn handle_session_events(&self, rx: &crossbeam_channel::Receiver<SessionEvent>) {
        while let Ok(ev) = rx.try_recv() {
            match ev {
                SessionEvent::Started(mut info) => {
                    let is_heur = self
                        .sessions
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .is_active_heuristic();
                    self.active_session_is_heuristic
                        .store(is_heur, Ordering::Release);
                    self.active_session_frame_samples
                        .store(0, Ordering::Release);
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

                    if !info.is_mock {
                        self.mock_forced_preview.store(false, Ordering::Release);
                        let _lock = self.config_lock.lock().unwrap_or_else(|e| e.into_inner());
                        let mut next = (**self.config.load()).clone();
                        if next.overlay.preview_mode {
                            next.overlay.preview_mode = false;
                            self.config.store(Arc::new(next.clone()));
                            info!(
                                pid = info.pid,
                                exe = %info.exe_name,
                                "auto-disabled overlay preview_mode for real game session"
                            );
                        }
                        let matched_profile = next.resolve_profile(&info.exe_name).cloned();
                        *self
                            .active_profile_exe
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) =
                            matched_profile.as_ref().map(|_| info.exe_name.clone());
                        if let Some(overlay) =
                            self.overlay.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                        {
                            if let Some(profile) = matched_profile {
                                let eff = PerGameProfile::apply_profile(&next.overlay, &profile);
                                info!(exe = %info.exe_name, "applying in-memory per-game overlay profile");
                                overlay.update_config(eff);
                            } else {
                                overlay.update_config(next.overlay.clone());
                            }
                        }
                    }

                    if let Some(overlay) =
                        self.overlay.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                    {
                        if !info.is_mock {
                            overlay.set_preview(false);
                        }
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
                    let was_heuristic = self
                        .active_session_is_heuristic
                        .swap(false, Ordering::AcqRel);
                    let session_samples = self
                        .active_session_frame_samples
                        .swap(0, Ordering::AcqRel);

                    let bench_was_active = self.is_benchmark_active();
                    if bench_was_active {
                        let _ = self.stop_benchmark(true, Some(db_id));
                    }

                    let drop_noise = was_heuristic
                        && !info.is_mock
                        && !bench_was_active
                        && duration_s < MIN_HEURISTIC_SESSION_SECS
                        && session_samples == 0;
                    if drop_noise {
                        info!(
                            db_id,
                            exe = %info.exe_name,
                            duration_s,
                            "dropping <3s zero-sample heuristic noise session"
                        );
                        if let Err(err) = self.storage.delete_session(db_id) {
                            warn!(error = %err, db_id, "failed to delete heuristic noise session");
                        }
                    } else if let Err(err) = self.storage.end_session(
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

                    {
                        let mut pinned = self
                            .pinned_target
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        if pinned.as_ref().is_some_and(|t| t.pid == info.pid) {
                            info!(pid = info.pid, exe = %info.exe_name, "clearing pinned target after session ended");
                            *pinned = None;
                        }
                    }

                    let cfg_snapshot = self.config.load();
                    if !drop_noise && !info.is_mock && cfg_snapshot.reports.max_retained_sessions > 0 {
                        let keep = cfg_snapshot.reports.max_retained_sessions;
                        if let Err(err) = self.storage.prune_old_sessions(keep) {
                            warn!(error = %err, keep, "failed to auto-prune old sessions");
                        }
                    }

                    let had_profile = self
                        .active_profile_exe
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                        .is_some();
                    if let Some(overlay) =
                        self.overlay.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                    {
                        overlay.set_target_pid(None);
                        if had_profile {
                            overlay.update_config(cfg_snapshot.overlay.clone());
                        }
                        if self.mock_forced_preview.swap(false, Ordering::AcqRel) {
                            overlay.set_preview(cfg_snapshot.overlay.preview_mode);
                        }
                    }
                    if !drop_noise
                        && !info.is_mock
                        && !cfg_snapshot.reports.disable_auto_popup
                        && cfg_snapshot.reports.popup_report_after_game
                    {
                        if let Err(err) = self.spawn_or_show_ui_tab(Some("history")) {
                            warn!(error = %err, "failed to auto-popup history report after game");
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
                if let Err(err) = self.spawn_or_show_ui(false) {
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
                let mut snap = (*self.sensors.latest()).clone();
                self.apply_etw_health_to_snapshot(&mut snap);
                IpcResponse::Snapshot(snap)
            }
            IpcRequest::GetConfig => {
                self.touch_ui_heartbeat();
                let cfg = (**self.config.load()).clone();
                IpcResponse::Config(cfg)
            }
            IpcRequest::UpdateConfig(new_cfg) => {
                self.touch_ui_heartbeat();
                let has_real_game = self
                    .active_db_session
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .is_some_and(|(_, info)| !info.is_mock);
                let saved = self.update_config_and_save(|cfg| {
                    // Preserve active runtime preview state in memory (it is `#[serde(skip)]`).
                    let keep_preview = cfg.overlay.preview_mode && !has_real_game;
                    *cfg = new_cfg;
                    cfg.overlay.preview_mode = keep_preview;
                });
                Self::sync_autostart_from_config(&saved);
                self.sensors
                    .update_config(SensorEngineConfig::from_app_config(&saved));
                self.weather
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .update_config(&saved.reports, &saved.update);
                IpcResponse::Config(saved)
            }
            IpcRequest::SetOverlayPreview(enabled) => {
                self.touch_ui_heartbeat();
                self.mock_forced_preview.store(false, Ordering::Release);
                self.set_preview_runtime(enabled);
                IpcResponse::OverlayPreviewState {
                    enabled: self.config.load().overlay.preview_mode,
                }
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
            IpcRequest::SetOverlayPreset(preset) => {
                self.touch_ui_heartbeat();
                self.apply_overlay_only(|cfg| cfg.overlay.preset = preset);
                IpcResponse::Ack
            }
            IpcRequest::StartBenchmark { duration_secs } => {
                self.touch_ui_heartbeat();
                match self.start_benchmark(duration_secs) {
                    Ok(status) => IpcResponse::Benchmark(status),
                    Err(err) => IpcResponse::Error(err),
                }
            }
            IpcRequest::StopBenchmark => {
                self.touch_ui_heartbeat();
                IpcResponse::Benchmark(self.stop_benchmark(true, None))
            }
            IpcRequest::ExportDiagnostics { output_path } => {
                self.touch_ui_heartbeat();
                match self.export_diagnostics_json(&output_path) {
                    Ok(bytes) => IpcResponse::DiagnosticsExported {
                        path: output_path,
                        bytes,
                    },
                    Err(err) => IpcResponse::Error(err),
                }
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
            IpcRequest::SetStatsPolling(active) => {
                self.touch_ui_heartbeat();
                self.stats_polling_active.store(active, Ordering::Release);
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
            IpcRequest::RequestElevateRestart => {
                if self.is_elevated {
                    return IpcResponse::Error("当前已以管理员权限运行，无需重复提权".to_string());
                }
                match launch_elevated_self(true) {
                    Ok(()) => {
                        info!("elevated restart process verified; scheduling predecessor shutdown");
                        self.schedule_delayed_shutdown(250, "wg-elevate-exit");
                        IpcResponse::Ack
                    }
                    Err(err) => {
                        warn!(error = %err, "elevate restart failed; keeping current non-elevated daemon running");
                        IpcResponse::Error(err)
                    }
                }
            }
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
            IpcRequest::PinTargetProcess {
                pid,
                exe_name,
                exe_path,
            } => {
                self.touch_ui_heartbeat();
                if pid == 0 {
                    return IpcResponse::Error("无法强绑 PID 0 进程".to_string());
                }
                let clean_name = if exe_name.trim().is_empty() {
                    query_process_exe_basename(pid).unwrap_or_else(|| format!("pid_{pid}.exe"))
                } else {
                    exe_name.trim().to_string()
                };
                {
                    let mut mgr = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
                    if mgr.active_session().is_some_and(|s| s.pid != pid) {
                        let _ = mgr.stop_active_session(SessionEndReason::UserStopped);
                    }
                    match mgr.start_session(
                        pid,
                        clean_name.clone(),
                        exe_path.clone(),
                        RenderApi::Unknown,
                        false,
                    ) {
                        Ok(info) => {
                            *self
                                .pinned_target
                                .lock()
                                .unwrap_or_else(|e| e.into_inner()) = Some(PinnedTarget {
                                pid,
                                exe_name: clean_name,
                                exe_path,
                            });
                            if let Some(overlay) =
                                self.overlay.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                            {
                                overlay.set_target_pid(Some(pid));
                            }
                            self.sensors.set_power_mode(PowerMode::InGameOverlay);
                            self.sensors.update_active_session(Some(info.clone()));
                            IpcResponse::SessionStarted(info)
                        }
                        Err(err) => IpcResponse::Error(format!("强绑目标进程失败: {err}")),
                    }
                }
            }
            IpcRequest::UnpinTargetProcess => {
                self.touch_ui_heartbeat();
                let removed = self
                    .pinned_target
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                if let Some(target) = removed {
                    info!(pid = target.pid, exe = %target.exe_name, path = ?target.exe_path, "unpinned target process");
                    let mut mgr = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
                    if mgr.active_session().is_some_and(|s| s.pid == target.pid) {
                        let _ = mgr.stop_active_session(SessionEndReason::UserStopped);
                    }
                }
                if let Some(overlay) =
                    self.overlay.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                {
                    overlay.set_target_pid(None);
                }
                IpcResponse::Ack
            }
            IpcRequest::GetCacheSummary => {
                self.touch_ui_heartbeat();
                let session_count = self
                    .storage
                    .storage_stats()
                    .map(|s| s.session_count)
                    .unwrap_or(0);
                let summary = cache_cleanup::compute_cache_summary(
                    &AppConfig::default_data_dir(),
                    &self.db_path,
                    session_count,
                );
                IpcResponse::CacheSummary(summary)
            }
            IpcRequest::CleanupCache {
                clear_logs,
                vacuum_db,
                clear_history,
                prune_keep_latest,
            } => {
                self.touch_ui_heartbeat();
                match cache_cleanup::perform_cache_cleanup(
                    &AppConfig::default_data_dir(),
                    &self.db_path,
                    &self.storage,
                    clear_logs,
                    vacuum_db,
                    clear_history,
                    prune_keep_latest,
                ) {
                    Ok(res) => IpcResponse::CacheCleanup(res),
                    Err(err) => IpcResponse::Error(err),
                }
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

    fn export_diagnostics_json(&self, output_path: &str) -> Result<u64, String> {
        let out_path = PathBuf::from(output_path);
        wg_storage::validate_output_path_with_ext("json", &out_path)
            .map_err(|e| format!("导出路径不合法: {e}"))?;

        let mut cfg_redacted = (**self.config.load()).clone();
        if !cfg_redacted.update.custom_proxy_url.trim().is_empty() {
            cfg_redacted.update.custom_proxy_url = "<redacted>".to_string();
        }
        if !cfg_redacted.reports.weather_city.trim().is_empty() {
            cfg_redacted.reports.weather_city = "<redacted>".to_string();
        }

        let mut snap = (*self.sensors.latest()).clone();
        self.apply_etw_health_to_snapshot(&mut snap);
        let (etw_events_lost, etw_buffers_lost, etw_decode_fallback_count) = *self
            .etw_health
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let recent_logs = read_recent_log_lines(DIAGNOSTICS_LOG_TAIL_LINES);

        let bundle = serde_json::json!({
            "exported_at_unix_ms": Utc::now().timestamp_millis(),
            "app_version": wg_core::APP_VERSION,
            "is_elevated": self.is_elevated,
            "is_portable": wg_core::is_portable_mode(),
            "instance_suffix": wg_core::ipc::instance_suffix(),
            "etw_health": {
                "status": snap.etw_status,
                "events_lost": etw_events_lost,
                "buffers_lost": etw_buffers_lost,
                "decode_fallback_count": etw_decode_fallback_count,
            },
            "config_redacted": cfg_redacted,
            "snapshot": snap,
            "recent_logs": recent_logs,
        });
        let bytes = serde_json::to_vec_pretty(&bundle)
            .map_err(|e| format!("序列化诊断报告失败: {e}"))?;
        wg_storage::write_file_atomic(&out_path, &bytes)
            .map_err(|e| format!("写入诊断报告失败: {e}"))?;
        Ok(bytes.len() as u64)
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
            present_mode: PresentMode::HardwareIndependentFlip,
            primary_swapchain: 0,
        }
    }
}

pub fn launch_elevated_self(show_ui: bool) -> Result<(), String> {
    let exe_path = std::env::current_exe().map_err(|e| format!("获取自身路径失败: {e}"))?;
    let mut args = format!("--wait-exit-pid {}", std::process::id());
    let suffix = wg_core::ipc::instance_suffix();
    if !suffix.is_empty() {
        // Environment variables are not propagated by `runas` elevation; pass suffix on argv.
        args.push_str(&format!(" --instance-suffix {suffix}"));
    }
    if !show_ui {
        args.push_str(" --minimized");
    }
    let dir = exe_path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("C:/"));
    let exe_wide: Vec<u16> = exe_path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let dir_wide: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let args_wide: Vec<u16> = args.encode_utf16().chain(std::iter::once(0)).collect();

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe_wide.as_ptr()),
        lpParameters: PCWSTR(args_wide.as_ptr()),
        lpDirectory: PCWSTR(dir_wide.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };

    unsafe { ShellExecuteExW(&mut sei) }
        .map_err(|e| format!("管理员授权请求未完成（可能已取消 UAC）: {e}"))?;

    if sei.hProcess.is_invalid() || sei.hProcess.0.is_null() {
        // With SEE_MASK_NOCLOSEPROCESS a newly created process MUST return hProcess. A null handle
        // means ShellExecuteExW did not launch a new process — never shut down the current daemon.
        return Err("系统未创建管理员子进程，已保持当前实例继续运行".to_string());
    }
    let proc_guard = OwnedWinHandle::from_win32(sei.hProcess)
        .map_err(|e| format!("封装新进程句柄失败: {e}"))?;
    info!(
        child_pid = unsafe { windows::Win32::System::Threading::GetProcessId(proc_guard.as_win32()) },
        elevated_parent = is_current_process_elevated(),
        "verified elevated restart process created"
    );
    Ok(())
}

use std::os::windows::ffi::OsStrExt as _OsStrExtForLaunch;

struct DaemonInit {
    ctx: Arc<DaemonContext>,
    config: AppConfig,
    db_path: PathBuf,
    shutdown: CancelSignal,
    session_event_rx: crossbeam_channel::Receiver<SessionEvent>,
    overlay_event_rx: crossbeam_channel::Receiver<OverlayEvent>,
}

fn init_daemon_context(embedded_mode: bool, start_minimized: bool) -> Result<DaemonInit, i32> {
    let config_path = AppConfig::default_config_path();
    let mut config = match AppConfig::load_from(&config_path) {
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
    if config.overlay.preview_mode {
        info!("clearing persisted overlay preview_mode on daemon startup");
        config.overlay.preview_mode = false;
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

    let start_in_tray_idle = start_minimized && config.general.idle_sleep_enabled;
    let mut sensor_engine = SensorEngine::new(SensorEngineConfig::from_app_config(&config));
    if start_in_tray_idle {
        // Preset TrayIdle before starting the sensor worker so cold minimized launches never
        // execute an initial DesktopVisible poll that maps nvml.dll/nvapi64.dll/PDH.
        sensor_engine.set_power_mode(PowerMode::TrayIdle);
    }
    if let Err(err) = sensor_engine.start() {
        warn!(error = %err, "failed to start SensorEngine worker thread");
    }
    let sensors = Arc::new(sensor_engine);

    let tracker = Arc::new(Mutex::new(FpsTracker::new()));
    let etw_engine = EtwFpsEngine::start(Arc::clone(&tracker));
    let initial_etw_status = etw_engine.wait_until_initialized(Duration::from_millis(250));
    if start_in_tray_idle {
        let _ = etw_engine.set_idle_mode(true);
    }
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
        Ok(ctrl) => {
            ctrl.set_benchmark_hotkey(config.benchmark.hotkey_benchmark.clone());
            Some(ctrl)
        }
        Err(err) => {
            warn!(error = %err, "failed to start overlay controller; continuing headless");
            None
        }
    };

    let weather_ctrl = WeatherController::new(Arc::clone(&sensors), &config.reports, &config.update);

    let ctx = Arc::new(DaemonContext {
        config: Arc::new(ArcSwap::from_pointee(config.clone())),
        config_lock: Mutex::new(()),
        config_path,
        db_path: db_path.clone(),
        start_instant: Instant::now(),
        is_elevated,
        embedded_mode,
        shutdown: shutdown.clone(),
        tray_hwnd: AtomicIsize::new(0),
        ui_last_heartbeat_ms: AtomicU64::new(0),
        process_scan_active: AtomicBool::new(false),
        stats_polling_active: AtomicBool::new(false),
        etw_health: Mutex::new((0, 0, 0)),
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
        active_session_is_heuristic: AtomicBool::new(false),
        active_session_frame_samples: AtomicU64::new(0),
        active_profile_exe: Mutex::new(None),
        benchmark: Mutex::new(None),
        last_alert_notify_at: Mutex::new(None),
        tray_tooltip_text: Mutex::new(String::new()),
        pinned_target: Mutex::new(None),
        overlay: Mutex::new(overlay_controller),
        weather: Mutex::new(weather_ctrl),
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
    ctx.weather
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .shutdown();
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
    let init = init_daemon_context(true, false)?;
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
    let init = match init_daemon_context(false, start_minimized) {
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
                    if let Err(err) = ctx_tray.spawn_or_show_ui(false) {
                        warn!(error = %err, "tray ShowUi failed to launch UI");
                    }
                }
                TrayAction::OpenOverlaySettings => {
                    if let Err(err) = ctx_tray.spawn_or_show_ui(true) {
                        warn!(error = %err, "tray OpenOverlaySettings failed to launch UI");
                    }
                }
                TrayAction::ToggleOverlayVisible => {
                    ctx_tray.apply_overlay_only(|c| c.overlay.enabled = !c.overlay.enabled);
                }
                TrayAction::ToggleOverlayLock => {
                    ctx_tray.apply_overlay_only(|c| c.overlay.locked = !c.overlay.locked);
                }
                TrayAction::SetPreset(preset) => {
                    ctx_tray.apply_overlay_only(|c| c.overlay.preset = preset);
                }
                TrayAction::ToggleBenchmark => {
                    ctx_tray.toggle_benchmark();
                }
                TrayAction::ToggleAutostart => {
                    let target = !autostart::is_enabled();
                    let delay = ctx_tray.config.load().general.autostart_delay_secs;
                    match autostart::set_enabled(target, delay) {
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
                    if ctx_tray.is_elevated {
                        let _ = ctx_tray.spawn_or_show_ui(false);
                    } else {
                        match launch_elevated_self(true) {
                            Ok(()) => ctx_tray.request_shutdown(),
                            Err(err) => warn!(error = %err, "tray elevate restart failed; keeping current instance"),
                        }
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
        if let Err(err) = ctx.spawn_or_show_ui(false) {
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
                        ctx.is_benchmark_active(),
                        is_elevated,
                    );
                }
                continue;
            }
            if msg.message == WM_APP_SYNC_TOOLTIP {
                if let Some(ref tray_ctrl) = tray {
                    let tip = ctx
                        .tray_tooltip_text
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    if !tip.is_empty() {
                        tray_ctrl.update_tooltip(&tip);
                    }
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
    let mut timer: Option<HighResTimer> = None;
    let mut last_scan = Instant::now() - GAME_SCAN_INTERVAL;
    let mut last_etw_health = Instant::now() - ETW_HEALTH_INTERVAL;
    let mut last_sample_write = Instant::now() - Duration::from_secs(10);
    let mut last_tray_tooltip = Instant::now() - TRAY_TOOLTIP_INTERVAL;
    let mut last_proc_snapshot = Instant::now();
    let mut last_session_sample_count: u64 = 0;
    let mut idle_entered_at: Option<Instant> = None;
    let mut deep_idle_entered = false;
    let mut heuristic_state = HeuristicAutoDetectState::new();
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
                OverlayEvent::CyclePreset => {
                    ctx.apply_overlay_only(|c| {
                        c.overlay.preset = next_overlay_preset(c.overlay.preset);
                    });
                }
                OverlayEvent::ToggleBenchmark => {
                    ctx.toggle_benchmark();
                }
                OverlayEvent::PositionDragged { offset_x, offset_y } => {
                    ctx.apply_overlay_only(|c| {
                        c.overlay.offset_x = (offset_x as f32).clamp(0.0, 600.0);
                        c.overlay.offset_y = (offset_y as f32).clamp(0.0, 600.0);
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

        // 3. Reap exited game sessions (kernel wait thread or PidPolling already set ended_once).
        let (active_info, is_active_heuristic) = {
            let mut mgr = ctx.sessions.lock().unwrap_or_else(|e| e.into_inner());
            mgr.reap_ended();
            (mgr.active_session(), mgr.is_active_heuristic())
        };
        // Re-drain in case reaping coincided with exit event.
        ctx.handle_session_events(&session_event_rx);

        let cfg = ctx.config.load();
        let ui_recent = ctx.has_recent_ui_activity();

        // Preview auto-hides only when the requesting UI disconnects (>5s). It must NOT be cancelled
        // by heuristic/non-mock background "game" sessions (e.g. WeChat/Weixin windows), which used
        // to make clicking Preview look like it did nothing.
        if cfg.overlay.preview_mode && !ui_recent {
            info!(ui_recent, "auto-disabling runtime overlay preview_mode after UI disconnect");
            ctx.set_preview_runtime(false);
        } else if !ui_recent && ctx.mock_forced_preview.swap(false, Ordering::AcqRel) {
            if let Some(overlay) = ctx.overlay.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                overlay.set_preview(false);
            }
            ctx.notify_tray_sync();
        }

        let etw_status = ctx
            .etw
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|e| e.status())
            .unwrap_or(EtwStatus::Stopped);
        let is_etw_active = matches!(etw_status, EtwStatus::Active);
        ctx.sensors.update_etw_status(etw_status);

        let now_instant = Instant::now();
        let session_active = active_info.is_some();
        let is_tray_idle = !session_active && !ui_recent && cfg.general.idle_sleep_enabled;

        // Dynamically toggle ETW flush timer between 500ms (idle) and 10ms (active).
        if let Some(etw) = ctx.etw.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = etw.set_idle_mode(is_tray_idle);
        }

        // Deep TrayIdle state machine: release idle handles & trim WS after 30s continuous idle.
        if is_tray_idle {
            let entered = *idle_entered_at.get_or_insert(now_instant);
            if !deep_idle_entered && now_instant.duration_since(entered) >= DEEP_IDLE_AFTER {
                let trimmed = ctx.sensors.enter_deep_idle();
                deep_idle_entered = true;
                debug!(trimmed, "entered deep TrayIdle mode after 30s continuous idle");
            }
            // Drop HighResTimer while idle so the loop sleeps without timer resolution overhead.
            timer = None;
        } else {
            idle_entered_at = None;
            deep_idle_entered = false;
        }

        // Periodically refresh ETW health counters only when active and not in TrayIdle.
        if is_etw_active
            && !is_tray_idle
            && now_instant.duration_since(last_etw_health) >= ETW_HEALTH_INTERVAL
        {
            last_etw_health = now_instant;
            let health = ctx
                .etw
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|e| {
                    let h = e.health_stats();
                    (h.events_lost, h.buffers_lost, h.decode_fallback_count)
                })
                .unwrap_or((0, 0, 0));
            *ctx.etw_health.lock().unwrap_or_else(|e| e.into_inner()) = health;
            let cur = ctx.sensors.latest();
            if cur.diagnostics.etw_events_lost != health.0
                || cur.diagnostics.etw_buffers_lost != health.1
                || cur.diagnostics.etw_decode_fallback_count != health.2
            {
                ctx.sensors.snapshot().rcu(|cur| {
                    let mut next = (**cur).clone();
                    next.diagnostics.etw_events_lost = health.0;
                    next.diagnostics.etw_buffers_lost = health.1;
                    next.diagnostics.etw_decode_fallback_count = health.2;
                    next
                });
            }
        }

        // 4. PowerMode switching.
        let next_mode = if session_active {
            PowerMode::InGameOverlay
        } else if ui_recent {
            PowerMode::DesktopVisible
        } else if cfg.general.idle_sleep_enabled {
            PowerMode::TrayIdle
        } else {
            PowerMode::DesktopVisible
        };
        ctx.sensors.set_power_mode(next_mode);

        // 5. Push FPS snapshot, feed session histogram & record game samples.
        let mut active_fps_for_alert: Option<FpsMetrics> = None;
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
            if is_active_heuristic {
                ctx.active_session_is_heuristic
                    .store(true, Ordering::Release);
            }

            let latest_snap = ctx.sensors.latest();
            let (fps_metrics, drained_dts) = if info.is_mock && info.pid == 0 {
                let m = ctx.build_mock_fps_metrics(mouse_hz);
                let dt = if m.frame_time_ms > 0.0 {
                    vec![m.frame_time_ms]
                } else {
                    Vec::new()
                };
                (m, dt)
            } else {
                let mut tracker = ctx.tracker.lock().unwrap_or_else(|e| e.into_inner());
                let drained = tracker.drain_session_frame_times_ms(info.pid);
                let mut m = tracker.snapshot(Some(info.pid), current_qpc_ns());
                m.mouse_polling_hz = mouse_hz;
                (m, drained)
            };

            if !drained_dts.is_empty() {
                ctx.active_session_frame_samples
                    .fetch_add(drained_dts.len() as u64, Ordering::Relaxed);
            } else if fps_metrics.fps > 0.0 {
                ctx.active_session_frame_samples
                    .fetch_add(1, Ordering::Relaxed);
            }

            // Advance active benchmark capture machine.
            let bench_expired = {
                let mut guard = ctx.benchmark.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(cap) = guard.as_mut() {
                    if cap.is_active() {
                        cap.push_frame_times_ms(&drained_dts);
                        if cap.is_expired(now_instant) {
                            true
                        } else {
                            let st = cap.status(now_instant);
                            ctx.sensors.update_benchmark(st);
                            false
                        }
                    } else {
                        false
                    }
                } else {
                    false
                }
            };
            if bench_expired {
                let _ = ctx.stop_benchmark(true, Some(current_db_id));
            }

            let has_recent_present = !drained_dts.is_empty()
                || fps_metrics.fps > 0.0
                || fps_metrics.sample_count > last_session_sample_count;
            last_session_sample_count = fps_metrics.sample_count;

            {
                let mgr = ctx.sessions.lock().unwrap_or_else(|e| e.into_inner());
                for dt_ms in drained_dts {
                    mgr.record_session_frame_time_ms(dt_ms);
                }
                mgr.record_session_fps(
                    fps_metrics.fps,
                    fps_metrics.fps_1_low,
                    fps_metrics.fps_01_low,
                );
            }
            ctx.sensors.update_fps(fps_metrics.clone());
            active_fps_for_alert = Some(fps_metrics.clone());

            if is_active_heuristic
                && heuristic_state.should_end_idle_heuristic(true, has_recent_present, now_instant)
            {
                info!(
                    pid = info.pid,
                    exe = %info.exe_name,
                    "ending idle heuristic session with IdleTimeout"
                );
                let _ = ctx
                    .sessions
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .stop_active_session(SessionEndReason::IdleTimeout);
                last_session_sample_count = 0;
                ctx.handle_session_events(&session_event_rx);
                continue;
            }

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
            last_session_sample_count = 0;
            ctx.sensors.update_active_session(None);
            let mut next_fps = FpsMetrics {
                mouse_polling_hz: mouse_hz,
                ..Default::default()
            };
            if is_etw_active && (ui_recent || cfg.overlay.preview_mode) {
                if let Some((_fg_hwnd, fg_pid)) = query_foreground_presenting_pid() {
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
            // 6. Periodically scan exact whitelist, then heuristic foreground 3D auto-detect.
            let scan_interval = if is_tray_idle {
                GAME_SCAN_IDLE_INTERVAL
            } else {
                GAME_SCAN_INTERVAL
            };
            if now_instant.duration_since(last_scan) >= scan_interval {
                last_scan = now_instant;
                let tracker_guard = ctx.tracker.lock().unwrap_or_else(|e| e.into_inner());
                let started = {
                    let mut mgr = ctx.sessions.lock().unwrap_or_else(|e| e.into_inner());
                    let wl = scan_for_game(&cfg.game_detection, &tracker_guard, &mut mgr);
                    if wl.is_some() {
                        heuristic_state.reset_all();
                        wl
                    } else if is_etw_active && cfg.game_detection.auto_detect_foreground_3d {
                        scan_for_foreground_heuristic(
                            &cfg.game_detection,
                            &tracker_guard,
                            &mut mgr,
                            &mut heuristic_state,
                            now_instant,
                        )
                    } else {
                        heuristic_state.reset_pending();
                        None
                    }
                };
                drop(tracker_guard);
                if started.is_some() {
                    last_proc_snapshot = Instant::now();
                    ctx.handle_session_events(&session_event_rx);
                }
            }
        }

        // 7. Evaluate hardware overheat & low-FPS alerts (always silent when TrayIdle).
        if !is_tray_idle {
            let latest_for_alerts = ctx.sensors.latest();
            let alerts = evaluate_alerts(
                &cfg.alerts,
                &latest_for_alerts,
                session_active,
                active_fps_for_alert.as_ref(),
            );
            ctx.sensors.update_alerts(alerts.clone());

            if cfg.alerts.tray_notify && alerts.any() {
                let cooldown = Duration::from_secs(u64::from(cfg.alerts.cooldown_secs));
                let should_notify = {
                    let mut last_notify = ctx
                        .last_alert_notify_at
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    let due = last_notify.is_none_or(|t| now_instant.duration_since(t) >= cooldown);
                    if due {
                        *last_notify = Some(now_instant);
                    }
                    due
                };
                if should_notify {
                    warn!(summary = %alerts.summary, "hardware alert triggered");
                    let tip = format!("WatchGame 告警 · {}", alerts.summary);
                    *ctx.tray_tooltip_text
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = tip;
                    post_window_msg(&ctx.tray_hwnd, WM_APP_SYNC_TOOLTIP);
                    last_tray_tooltip = now_instant;
                }
            }

            // 8. Throttled live tray tooltip summary in DesktopVisible / InGameOverlay modes.
            if now_instant.duration_since(last_tray_tooltip) >= TRAY_TOOLTIP_INTERVAL {
                last_tray_tooltip = now_instant;
                let tip = format_tray_tooltip(&latest_for_alerts, session_active);
                *ctx.tray_tooltip_text
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = tip;
                post_window_msg(&ctx.tray_hwnd, WM_APP_SYNC_TOOLTIP);
            }
        }

        // Deep TrayIdle uses plain wait_timeout(2000ms) with zero HighResTimer; active modes use
        // HighResTimer unless audio compatibility mode disables it.
        if is_tray_idle {
            if cancel.wait_timeout(Duration::from_millis(2000)) {
                break;
            }
        } else {
            let wait_dur = if session_active || ui_recent {
                Duration::from_millis(500)
            } else {
                Duration::from_millis(1000)
            };
            if !cfg.sensors.audio_compat_timer_mode {
                if timer.is_none() {
                    timer = HighResTimer::new().ok();
                }
                if let Some(ref t) = timer {
                    if t.sleep_or_cancel(wait_dur, &cancel).unwrap_or(false) {
                        break;
                    }
                } else if cancel.wait_timeout(wait_dur) {
                    break;
                }
            } else {
                timer = None;
                if cancel.wait_timeout(wait_dur) {
                    break;
                }
            }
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

fn evaluate_alerts(
    cfg: &wg_core::config::AlertConfig,
    snap: &wg_core::model::MetricsSnapshot,
    session_active: bool,
    fps_opt: Option<&FpsMetrics>,
) -> AlertState {
    if !cfg.enabled {
        return AlertState::default();
    }
    let cpu_overheat = snap
        .cpu
        .temp_c
        .is_some_and(|t| t.is_finite() && t >= cfg.cpu_temp_threshold_c);
    let gpu = snap
        .gpus
        .iter()
        .find(|g| !g.is_virtual)
        .or_else(|| snap.gpus.first());
    let gpu_overheat = gpu
        .and_then(|g| g.temp_c)
        .is_some_and(|t| t.is_finite() && t >= cfg.gpu_temp_threshold_c);
    let low_fps = session_active
        && cfg.low_fps_threshold > 0.0
        && fps_opt.is_some_and(|f| f.sample_count > 0 && f.fps.is_finite() && f.fps > 0.0 && f.fps < cfg.low_fps_threshold);

    let mut parts = Vec::new();
    if cpu_overheat {
        if let Some(t) = snap.cpu.temp_c {
            parts.push(format!("CPU {t:.0}°C"));
        }
    }
    if gpu_overheat {
        if let Some(t) = gpu.and_then(|g| g.temp_c) {
            parts.push(format!("GPU {t:.0}°C"));
        }
    }
    if low_fps {
        if let Some(f) = fps_opt {
            parts.push(format!("帧率 {:.0} FPS", f.fps));
        }
    }
    AlertState {
        cpu_overheat,
        gpu_overheat,
        low_fps,
        summary: parts.join(" · "),
    }
}

fn format_tray_tooltip(snap: &wg_core::model::MetricsSnapshot, session_active: bool) -> String {
    let cpu_t = snap
        .cpu
        .temp_c
        .map(|t| format!(" {t:.0}°C"))
        .unwrap_or_default();
    let cpu_part = format!("CPU {:.0}%{cpu_t}", snap.cpu.total_usage_pct);
    let mut parts = vec![cpu_part];
    if let Some(g) = snap
        .gpus
        .iter()
        .find(|g| !g.is_virtual)
        .or_else(|| snap.gpus.first())
    {
        let gt = g.temp_c.map(|t| format!(" {t:.0}°C")).unwrap_or_default();
        parts.push(format!("GPU {:.0}%{gt}", g.usage_pct));
    }
    if session_active && snap.fps.fps > 0.0 {
        parts.push(format!("{:.0} FPS", snap.fps.fps));
    }
    if snap.benchmark.active {
        parts.push(format!("REC {:.0}s", snap.benchmark.elapsed_secs));
    }
    format!("WatchGame · {}", parts.join(" | "))
}

fn read_recent_log_lines(max_lines: usize) -> Vec<String> {
    use std::io::{Read, Seek, SeekFrom};
    let log_dir = AppConfig::default_data_dir().join("logs");
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let Ok(entries) = std::fs::read_dir(&log_dir) else {
        return Vec::new();
    };
    let mut candidates: Vec<(bool, std::time::SystemTime, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let path = e.path();
            if !path.is_file() {
                return None;
            }
            let name = path.file_name()?.to_string_lossy().to_string();
            if !name.contains(".log") {
                return None;
            }
            let is_today = name.contains(&today);
            let mtime = e
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            Some((is_today, mtime, path))
        })
        .collect();
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let Some((_, _, chosen)) = candidates.into_iter().next() else {
        return Vec::new();
    };
    let Ok(mut file) = std::fs::File::open(chosen) else {
        return Vec::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len > DIAGNOSTICS_LOG_READ_CAP_BYTES {
        let _ = file.seek(SeekFrom::Start(len - DIAGNOSTICS_LOG_READ_CAP_BYTES));
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<String> = text.lines().map(ToOwned::to_owned).collect();
    if lines.len() > max_lines {
        lines.drain(..lines.len() - max_lines);
    }
    lines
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
