use std::collections::HashSet;
use std::io;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use chrono::Utc;
use crossbeam_channel::Sender;
use tracing::{debug, info, warn};
use wg_core::config::{GameDetectionConfig, ProcessClassification};
use wg_core::handle::{
    open_process_query_limited, open_process_wait_handle, CancelSignal, OwnedWinHandle,
};
use wg_core::model::{ActiveSessionInfo, PresentMode, RenderApi, SessionEndReason};
use wg_core::window_rules::{
    is_shell_or_desktop_class, presenting_process_from_children, UWP_FRAME_CLASS,
};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    BOOL, ERROR_ACCESS_DENIED, HWND, LPARAM, RECT, WAIT_FAILED, WAIT_OBJECT_0,
};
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
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed,
    GWL_STYLE,
};

use crate::tracker::{current_qpc_ns, FpsTracker, SessionStatsAccumulator};

/// Active present lookup window used when disambiguating game launcher vs. rendering child PID.
const PRESENT_MATCH_WINDOW_NS: u64 = 2_000_000_000;

/// Polling cadence when `open_process_wait_handle` is denied by anti-cheat/elevation.
const PID_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Minimum FPS required for heuristic foreground 3D auto-detection.
pub const HEURISTIC_MIN_FPS: f32 = 20.0;

/// Minimum accumulated frames required for heuristic foreground 3D auto-detection.
pub const HEURISTIC_MIN_SAMPLES: u64 = 45;

/// Allowed brief frame dropout before resetting heuristic enter debounce.
pub const HEURISTIC_RESET_GAP: Duration = Duration::from_secs(1);

/// Idle timeout after which heuristic (non-whitelisted) sessions end automatically.
pub const HEURISTIC_IDLE_TIMEOUT: Duration = Duration::from_secs(10);

/// Window-to-monitor area coverage threshold considered full-screen/borderless 3D evidence.
pub const HEURISTIC_COVERAGE_THRESHOLD: f32 = 0.97;

/// Mask matching a full title-bar window style (`WS_CAPTION = WS_BORDER | WS_DLGFRAME`).
pub const WS_CAPTION_MASK: u32 = 0x00C0_0000;

/// Pure predicate returning `true` when `style` contains `WS_CAPTION` and the window is maximized.
pub fn is_maximized_captioned_style(style: u32, is_zoomed: bool) -> bool {
    is_zoomed && (style & WS_CAPTION_MASK) == WS_CAPTION_MASK
}

/// Return `true` when `hwnd` is a maximized normal desktop window carrying a `WS_CAPTION` bar.
pub fn is_maximized_captioned_window(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
    let is_zoomed = unsafe { IsZoomed(hwnd) }.as_bool();
    is_maximized_captioned_style(style, is_zoomed)
}

/// Minimum recent present frames required to treat a generic JVM process (`javaw.exe` / `java.exe`)
/// as a game when its window title does not match known Minecraft/LWJGL keywords.
pub const JVM_GAME_MIN_PRESENT_FRAMES: u64 = 5;

const JVM_GAME_TITLE_KEYWORDS: &[&str] = &[
    "minecraft",
    "我的世界",
    "lwjgl",
    "badlion",
    "lunar",
    "feather",
];

/// Pure disambiguation predicate for generic JVM executables (`javaw.exe` / `java.exe`).
///
/// Returns `true` when `window_title` contains a known Minecraft/LWJGL client keyword
/// (case-insensitive) **or** `recent_present_frames >= JVM_GAME_MIN_PRESENT_FRAMES`, avoiding
/// false bindings to background Gradle/Maven/IDE Java processes.
pub fn is_likely_game_jvm(window_title: Option<&str>, recent_present_frames: u64) -> bool {
    if recent_present_frames >= JVM_GAME_MIN_PRESENT_FRAMES {
        return true;
    }
    let Some(title) = window_title else {
        return false;
    };
    let lower = title.to_ascii_lowercase();
    JVM_GAME_TITLE_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

/// Guard deciding whether automatic session detection may attach to `exe_name`.
///
/// Non-JVM executables always pass; generic JVM executables must satisfy [`is_likely_game_jvm`].
/// Manual target pinning (`PinTargetProcess`) calls [`SessionManager::start_session`] directly
/// and is never blocked by this check.
pub fn should_allow_auto_session(
    exe_name: &str,
    window_title: Option<&str>,
    recent_present_frames: u64,
) -> bool {
    if GameDetectionConfig::is_generic_jvm_exe(exe_name) {
        is_likely_game_jvm(window_title, recent_present_frames)
    } else {
        true
    }
}

/// How an [`ActiveGameSession`] monitors target process termination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LivenessMode {
    /// Kernel `WaitForMultipleObjects` on `OwnedWinHandle` (`<100ms` exit detection).
    KernelWait,
    /// Handle-less fallback using `K32EnumProcesses` every 2s for elevated/anti-cheat targets.
    PidPolling,
}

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

/// Active game session backed by either a kernel process wait handle (`OwnedWinHandle`) or a
/// handle-less `PidPolling` fallback for anti-cheat/elevated targets.
pub struct ActiveGameSession {
    info: ActiveSessionInfo,
    start_instant: Instant,
    _proc_handle: Option<OwnedWinHandle>,
    liveness_mode: LivenessMode,
    is_heuristic: bool,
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
        is_heuristic: bool,
        event_tx: Sender<SessionEvent>,
    ) -> io::Result<Self> {
        let cancel = CancelSignal::new()?;
        let ended_once = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(Mutex::new(SessionStatsAccumulator::new()));
        let start_instant = Instant::now();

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
            liveness_mode: LivenessMode::KernelWait,
            is_heuristic,
            cancel,
            ended_once,
            stats,
            event_tx,
            wait_thread: Some(wait_thread),
        })
    }

    fn spawn_pid_polling(
        info: ActiveSessionInfo,
        is_heuristic: bool,
        event_tx: Sender<SessionEvent>,
    ) -> io::Result<Self> {
        let cancel = CancelSignal::new()?;
        let ended_once = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(Mutex::new(SessionStatsAccumulator::new()));
        let start_instant = Instant::now();

        let cancel_bg = cancel.clone();
        let ended_bg = Arc::clone(&ended_once);
        let stats_bg = Arc::clone(&stats);
        let tx_bg = event_tx.clone();
        let info_bg = info.clone();

        let wait_thread = thread::Builder::new()
            .name(format!("wg-pid-poll-{}", info.pid))
            .spawn(move || loop {
                if cancel_bg.wait_timeout(PID_POLL_INTERVAL) {
                    debug!(pid = info_bg.pid, "PidPolling wait cancelled");
                    break;
                }
                match enumerate_pids() {
                    Ok(pids) if !pids.contains(&info_bg.pid) => {
                        emit_ended_once(
                            &ended_bg,
                            &info_bg,
                            start_instant,
                            &stats_bg,
                            &tx_bg,
                            SessionEndReason::ProcessExited,
                        );
                        break;
                    }
                    Ok(_) => {}
                    Err(err) => {
                        debug!(pid = info_bg.pid, error = %err, "PidPolling enumerate failed");
                    }
                }
            })?;

        Ok(Self {
            info,
            start_instant,
            _proc_handle: None,
            liveness_mode: LivenessMode::PidPolling,
            is_heuristic,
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
            liveness_mode: LivenessMode::PidPolling,
            is_heuristic: false,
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

    pub fn liveness_mode(&self) -> LivenessMode {
        self.liveness_mode
    }

    pub fn is_heuristic(&self) -> bool {
        self.is_heuristic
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

/// Manages at most one active game session with kernel-event-driven termination or `PidPolling`
/// fallback for elevated/anti-cheat targets.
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

    /// Start tracking a live OS process via `WaitForMultipleObjects`, degrading gracefully to
    /// handle-less [`LivenessMode::PidPolling`] if `open_process_wait_handle` returns
    /// `ERROR_ACCESS_DENIED` (e.g. elevated or anti-cheat protected game).
    pub fn start_session(
        &mut self,
        pid: u32,
        exe_name: impl Into<String>,
        exe_path: Option<String>,
        render_api: RenderApi,
        is_mock: bool,
    ) -> io::Result<ActiveSessionInfo> {
        self.start_session_internal(pid, exe_name.into(), exe_path, render_api, is_mock, false)
    }

    /// Start a heuristic (auto-detected foreground 3D) session subject to idle timeout closing.
    pub fn start_heuristic_session(
        &mut self,
        pid: u32,
        exe_name: impl Into<String>,
        exe_path: Option<String>,
        render_api: RenderApi,
    ) -> io::Result<ActiveSessionInfo> {
        self.start_session_internal(pid, exe_name.into(), exe_path, render_api, false, true)
    }

    /// Start an automatically detected session, applying generic JVM disambiguation when
    /// `exe_name` is `javaw.exe` or `java.exe`. Returns `Ok(None)` when skipped.
    ///
    /// Manual target pinning (`PinTargetProcess`) should call [`Self::start_session`] directly so
    /// it is never intercepted by JVM disambiguation.
    #[allow(clippy::too_many_arguments)]
    pub fn start_auto_session(
        &mut self,
        pid: u32,
        exe_name: impl Into<String>,
        exe_path: Option<String>,
        render_api: RenderApi,
        is_heuristic: bool,
        window_title: Option<&str>,
        recent_present_frames: u64,
    ) -> io::Result<Option<ActiveSessionInfo>> {
        let exe_name = exe_name.into();
        if !should_allow_auto_session(&exe_name, window_title, recent_present_frames) {
            debug!(
                pid,
                exe = %exe_name,
                recent_present_frames,
                "skipping generic JVM auto session (not identified as a game)"
            );
            return Ok(None);
        }
        self.start_session_internal(pid, exe_name, exe_path, render_api, false, is_heuristic)
            .map(Some)
    }

    fn start_session_internal(
        &mut self,
        pid: u32,
        exe_name: String,
        exe_path: Option<String>,
        render_api: RenderApi,
        is_mock: bool,
        is_heuristic: bool,
    ) -> io::Result<ActiveSessionInfo> {
        self.reap_ended();
        if self.active.is_some() {
            let _ = self.stop_active_session(SessionEndReason::UserStopped);
        }

        let session_id = self.next_session_id;
        self.next_session_id = self.next_session_id.saturating_add(1);

        let info = ActiveSessionInfo {
            session_id,
            exe_name,
            exe_path,
            pid,
            start_time_unix: Utc::now().timestamp(),
            elapsed_secs: 0,
            render_api,
            is_mock,
        };

        let session = match open_process_wait_handle(pid) {
            Ok(proc_handle) => ActiveGameSession::spawn_for_process(
                info.clone(),
                proc_handle,
                is_heuristic,
                self.event_tx.clone(),
            )?,
            Err(err) if err.raw_os_error() == Some(ERROR_ACCESS_DENIED.0 as i32) => {
                // Verify target PID actually exists before entering handle-less PidPolling mode.
                if !enumerate_pids().is_ok_and(|pids| pids.contains(&pid)) {
                    return Err(err);
                }
                warn!(
                    pid,
                    exe = %info.exe_name,
                    "open_process_wait_handle denied; falling back to PidPolling liveness mode"
                );
                ActiveGameSession::spawn_pid_polling(
                    info.clone(),
                    is_heuristic,
                    self.event_tx.clone(),
                )?
            }
            Err(err) => return Err(err),
        };

        let mode = session.liveness_mode();
        self.active = Some(session);
        let _ = self.event_tx.send(SessionEvent::Started(info.clone()));
        info!(
            session_id = info.session_id,
            pid = info.pid,
            exe = %info.exe_name,
            is_mock,
            is_heuristic,
            liveness = ?mode,
            "game session started"
        );
        Ok(info)
    }

    /// Start a synthetic mock session without binding a real external process.
    pub fn start_mock_session(
        &mut self,
        exe_name: impl Into<String>,
    ) -> io::Result<ActiveSessionInfo> {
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

    /// Return the active session's liveness mode (`KernelWait` or `PidPolling`).
    pub fn active_liveness_mode(&self) -> Option<LivenessMode> {
        self.active
            .as_ref()
            .filter(|s| !s.is_ended())
            .map(ActiveGameSession::liveness_mode)
    }

    /// Return whether the active session was opened by heuristic 3D auto-detection.
    pub fn is_active_heuristic(&self) -> bool {
        self.active
            .as_ref()
            .filter(|s| !s.is_ended())
            .is_some_and(ActiveGameSession::is_heuristic)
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

/// Candidate descriptor fed into [`HeuristicAutoDetectState`].
#[derive(Debug, Clone)]
pub struct HeuristicCandidate {
    pub pid: u32,
    pub exe_name: String,
    pub exe_path: Option<String>,
    pub fps: f32,
    pub sample_count: u64,
    pub present_mode: PresentMode,
    pub allows_tearing: bool,
    pub monitor_coverage: f32,
    pub is_maximized_captioned: bool,
}

/// Return `true` when at least one strong 3D game signal is satisfied.
pub fn has_strong_3d_evidence(
    present_mode: PresentMode,
    allows_tearing: bool,
    exe_path: Option<&str>,
    monitor_coverage: f32,
    config: &GameDetectionConfig,
) -> bool {
    has_strong_3d_evidence_with_window(
        present_mode,
        allows_tearing,
        exe_path,
        monitor_coverage,
        false,
        config,
    )
}

/// Return `true` when at least one strong 3D game signal is satisfied, excluding maximized
/// desktop windows with `WS_CAPTION` from counting as fullscreen coverage evidence.
pub fn has_strong_3d_evidence_with_window(
    present_mode: PresentMode,
    allows_tearing: bool,
    exe_path: Option<&str>,
    monitor_coverage: f32,
    is_maximized_captioned: bool,
    config: &GameDetectionConfig,
) -> bool {
    let is_game_lib = exe_path.is_some_and(|p| config.is_game_library_path(p));
    if is_game_lib {
        return true;
    }
    if is_maximized_captioned {
        return false;
    }
    present_mode.is_hardware()
        || allows_tearing
        || monitor_coverage >= HEURISTIC_COVERAGE_THRESHOLD
}

/// Stateful debounce and idle-timeout machine for heuristic foreground 3D auto-detection.
#[derive(Debug, Default)]
pub struct HeuristicAutoDetectState {
    pending_pid: Option<u32>,
    pending_since: Option<Instant>,
    last_qualified: Option<Instant>,
    last_session_present: Option<Instant>,
}

impl HeuristicAutoDetectState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset_pending(&mut self) {
        self.pending_pid = None;
        self.pending_since = None;
        self.last_qualified = None;
    }

    pub fn reset_all(&mut self) {
        self.reset_pending();
        self.last_session_present = None;
    }

    /// Evaluate the current foreground candidate against `config` and debounce threshold.
    ///
    /// Returns `Some(pid)` once all criteria remain satisfied for `heuristic_enter_debounce_ms`.
    pub fn evaluate_candidate(
        &mut self,
        candidate: Option<&HeuristicCandidate>,
        self_pid: u32,
        config: &GameDetectionConfig,
        now: Instant,
    ) -> Option<u32> {
        if !config.auto_detect_foreground_3d {
            self.reset_pending();
            return None;
        }
        let Some(cand) = candidate else {
            self.reset_pending();
            return None;
        };
        if cand.pid == 0 || cand.pid == self_pid {
            self.reset_pending();
            return None;
        }
        if config.classify_process(&cand.exe_name, cand.exe_path.as_deref())
            == ProcessClassification::Blacklisted
        {
            self.reset_pending();
            return None;
        }

        let is_game_lib = cand
            .exe_path
            .as_deref()
            .is_some_and(|p| config.is_game_library_path(p));
        if cand.is_maximized_captioned && !is_game_lib {
            self.reset_pending();
            return None;
        }

        let meets_evidence = cand.fps.is_finite()
            && cand.fps >= HEURISTIC_MIN_FPS
            && cand.sample_count >= HEURISTIC_MIN_SAMPLES
            && has_strong_3d_evidence_with_window(
                cand.present_mode,
                cand.allows_tearing,
                cand.exe_path.as_deref(),
                cand.monitor_coverage,
                cand.is_maximized_captioned,
                config,
            );

        if !meets_evidence {
            if let (Some(pid), Some(last_ok)) = (self.pending_pid, self.last_qualified) {
                if pid == cand.pid && now.duration_since(last_ok) < HEURISTIC_RESET_GAP {
                    return None;
                }
            }
            self.reset_pending();
            return None;
        }

        let debounce = Duration::from_millis(config.heuristic_enter_debounce_ms.clamp(1000, 15_000));
        match (self.pending_pid, self.pending_since) {
            (Some(pid), Some(since)) if pid == cand.pid => {
                self.last_qualified = Some(now);
                if now.duration_since(since) >= debounce {
                    self.reset_pending();
                    self.last_session_present = Some(now);
                    return Some(cand.pid);
                }
            }
            _ => {
                self.pending_pid = Some(cand.pid);
                self.pending_since = Some(now);
                self.last_qualified = Some(now);
            }
        }
        None
    }

    /// Track idle time for an active heuristic session. Returns `true` when it should close with
    /// [`SessionEndReason::IdleTimeout`]. Whitelisted sessions never time out.
    pub fn should_end_idle_heuristic(
        &mut self,
        is_heuristic_session: bool,
        has_recent_present: bool,
        now: Instant,
    ) -> bool {
        if !is_heuristic_session {
            self.last_session_present = None;
            return false;
        }
        if has_recent_present {
            self.last_session_present = Some(now);
            return false;
        }
        let last = *self.last_session_present.get_or_insert(now);
        now.duration_since(last) >= HEURISTIC_IDLE_TIMEOUT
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
    let raw =
        unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.map_err(io::Error::other)?;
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

fn window_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())])
}

/// Query the cached window caption text of `hwnd`, returning `None` for null, empty, or blank
/// titles.
pub fn query_window_title(hwnd: HWND) -> Option<String> {
    if hwnd.0.is_null() {
        return None;
    }
    let mut buf = [0u16; 512];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if len <= 0 {
        return None;
    }
    let title = String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]);
    let trimmed = title.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

struct ProcessTitleSearch {
    pid: u32,
    first_title: Option<String>,
    game_title: Option<String>,
}

unsafe extern "system" fn enum_process_title_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if lparam.0 == 0 {
        return BOOL(0);
    }
    let search = &mut *(lparam.0 as *mut ProcessTitleSearch);
    let mut win_pid: u32 = 0;
    let _ = GetWindowThreadProcessId(hwnd, Some(&mut win_pid));
    if win_pid != search.pid || !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    if let Some(title) = query_window_title(hwnd) {
        if is_likely_game_jvm(Some(&title), 0) {
            search.game_title = Some(title);
            return BOOL(0);
        }
        if search.first_title.is_none() {
            search.first_title = Some(title);
        }
    }
    BOOL(1)
}

/// Find the best visible top-level window title owned by `pid`, preferring one that matches known
/// game keywords when a process owns multiple windows.
pub fn query_process_window_title(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let mut search = ProcessTitleSearch {
        pid,
        first_title: None,
        game_title: None,
    };
    let _ = unsafe {
        EnumWindows(
            Some(enum_process_title_proc),
            LPARAM((&mut search as *mut ProcessTitleSearch) as isize),
        )
    };
    search.game_title.or(search.first_title)
}

unsafe extern "system" fn enum_uwp_child_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if lparam.0 == 0 {
        return BOOL(0);
    }
    let children = &mut *(lparam.0 as *mut Vec<(u32, String)>);
    let mut pid: u32 = 0;
    let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != 0 {
        let class = window_class_name(hwnd);
        if !class.is_empty() {
            children.push((pid, class));
        }
    }
    BOOL(1)
}

/// Resolve the active foreground window handle (as `isize`) and its true presenting PID,
/// unwrapping UWP `ApplicationFrameWindow` hosts to their child `Windows.UI.Core.CoreWindow` PID.
///
/// Returns `None` on lock screen/UAC desktop or Windows shell/desktop classes.
pub fn query_foreground_presenting_pid() -> Option<(isize, u32)> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    let class = window_class_name(hwnd);
    if is_shell_or_desktop_class(&class) {
        return None;
    }

    let mut owner_pid: u32 = 0;
    let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner_pid)) };
    if owner_pid == 0 {
        return None;
    }

    let resolved_pid = if class.trim().eq_ignore_ascii_case(UWP_FRAME_CLASS) {
        let mut children: Vec<(u32, String)> = Vec::new();
        let _ = unsafe {
            EnumChildWindows(
                hwnd,
                Some(enum_uwp_child_proc),
                LPARAM((&mut children as *mut Vec<(u32, String)>) as isize),
            )
        };
        let refs: Vec<(u32, &str)> = children
            .iter()
            .map(|(pid, cls)| (*pid, cls.as_str()))
            .collect();
        presenting_process_from_children(owner_pid, &class, &refs)
    } else {
        owner_pid
    };

    Some((hwnd.0 as isize, resolved_pid))
}

/// Compute the fraction `[0.0, 1.0]` of the monitor containing `hwnd` covered by `hwnd`.
///
/// Supports multi-monitor setups including negative virtual-screen coordinates. Returns `0.0`
/// for null, minimized, or off-monitor windows.
pub fn window_monitor_coverage(hwnd: HWND) -> f32 {
    if hwnd.0.is_null() || unsafe { IsIconic(hwnd) }.as_bool() {
        return 0.0;
    }
    let mut win_rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut win_rect) }.is_err() {
        return 0.0;
    }
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    if monitor.0.is_null() {
        return 0.0;
    }
    let mut mi = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &mut mi) }.as_bool() {
        return 0.0;
    }

    let mon_w = (mi.rcMonitor.right - mi.rcMonitor.left).max(0) as f64;
    let mon_h = (mi.rcMonitor.bottom - mi.rcMonitor.top).max(0) as f64;
    let mon_area = mon_w * mon_h;
    if mon_area <= 0.0 {
        return 0.0;
    }

    let inter_left = win_rect.left.max(mi.rcMonitor.left);
    let inter_top = win_rect.top.max(mi.rcMonitor.top);
    let inter_right = win_rect.right.min(mi.rcMonitor.right);
    let inter_bottom = win_rect.bottom.min(mi.rcMonitor.bottom);
    let inter_w = (inter_right - inter_left).max(0) as f64;
    let inter_h = (inter_bottom - inter_top).max(0) as f64;
    ((inter_w * inter_h) / mon_area).clamp(0.0, 1.0) as f32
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
/// Falls back to handle-less [`LivenessMode::PidPolling`] automatically if `open_process_wait_handle`
/// is denied (e.g. elevated/anti-cheat games such as `StarRail.exe`).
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

    let mut candidates: Vec<(u32, String, String, Option<String>, u64)> = Vec::new();
    for pid in pids {
        if pid == 0 || pid == self_pid {
            continue;
        }
        let Ok(exe_path) = query_process_image_path(pid) else {
            continue;
        };
        let exe_name = extract_basename(&exe_path).to_string();
        if !config.classify_process(&exe_name, Some(&exe_path)).is_game() {
            continue;
        }
        let recent_frames = active_presents
            .iter()
            .find(|&&(p, _, _)| p == pid)
            .map_or(0, |&(_, count, _)| count);
        let window_title = if GameDetectionConfig::is_generic_jvm_exe(&exe_name) {
            let title = if recent_frames >= JVM_GAME_MIN_PRESENT_FRAMES {
                None
            } else {
                query_process_window_title(pid)
            };
            if !is_likely_game_jvm(title.as_deref(), recent_frames) {
                debug!(
                    pid,
                    exe = %exe_name,
                    recent_frames,
                    "skipping generic JVM whitelist candidate (no game title or sufficient presents)"
                );
                continue;
            }
            title
        } else {
            None
        };
        candidates.push((pid, exe_name, exe_path, window_title, recent_frames));
    }

    if candidates.is_empty() {
        return None;
    }

    let candidate_pids: HashSet<u32> = candidates.iter().map(|c| c.0).collect();

    let mut chosen: Option<(u32, String, String, RenderApi, Option<String>, u64)> = None;
    for &(present_pid, count, api) in &active_presents {
        if candidate_pids.contains(&present_pid) {
            if let Some((_, name, path, title, _)) = candidates.iter().find(|c| c.0 == present_pid) {
                chosen = Some((present_pid, name.clone(), path.clone(), api, title.clone(), count));
                break;
            }
        }
    }

    if chosen.is_none() && !active_presents.is_empty() {
        for (parent_pid, parent_name, parent_path, _, _) in &candidates {
            if let Ok(children) = find_child_pids(*parent_pid) {
                for &(present_pid, count, api) in &active_presents {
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
                        let child_title = if GameDetectionConfig::is_generic_jvm_exe(&name)
                            && count < JVM_GAME_MIN_PRESENT_FRAMES
                        {
                            query_process_window_title(present_pid)
                        } else {
                            None
                        };
                        if !should_allow_auto_session(&name, child_title.as_deref(), count) {
                            continue;
                        }
                        chosen = Some((present_pid, name, path, api, child_title, count));
                        break;
                    }
                }
            }
            if chosen.is_some() {
                break;
            }
        }
    }

    let (pid, exe_name, exe_path, render_api, window_title, recent_frames) =
        chosen.unwrap_or_else(|| {
            let (pid, name, path, title, frames) = candidates[0].clone();
            (pid, name, path, RenderApi::Unknown, title, frames)
        });

    match manager.start_auto_session(
        pid,
        exe_name,
        Some(exe_path),
        render_api,
        false,
        window_title.as_deref(),
        recent_frames,
    ) {
        Ok(info) => info,
        Err(err) => {
            debug!(pid, error = %err, "failed to attach session to candidate game process");
            None
        }
    }
}

/// Evaluate the active foreground presenting window (with UWP `CoreWindow` unwrapping) for
/// heuristic 3D game auto-detection after whitelist matching has found no candidate.
pub fn scan_for_foreground_heuristic(
    config: &GameDetectionConfig,
    tracker: &FpsTracker,
    manager: &mut SessionManager,
    state: &mut HeuristicAutoDetectState,
    now: Instant,
) -> Option<ActiveSessionInfo> {
    manager.reap_ended();
    if manager.active_session().is_some() || !config.auto_detect_foreground_3d {
        return None;
    }

    let (hwnd_raw, fg_pid) = query_foreground_presenting_pid()?;
    let self_pid = std::process::id();
    if fg_pid == 0 || fg_pid == self_pid {
        state.evaluate_candidate(None, self_pid, config, now);
        return None;
    }

    let now_ns = current_qpc_ns();
    let active = tracker.recent_presenting_pids(now_ns, PRESENT_MATCH_WINDOW_NS);

    let matched = active
        .iter()
        .copied()
        .find(|info| info.pid == fg_pid)
        .or_else(|| {
            let children = find_child_pids(fg_pid).ok()?;
            active
                .iter()
                .copied()
                .find(|info| info.pid != self_pid && children.contains(&info.pid))
        });

    let Some(present_info) = matched else {
        state.evaluate_candidate(None, self_pid, config, now);
        return None;
    };

    let exe_path = query_process_image_path(present_info.pid).ok();
    let exe_name = exe_path
        .as_deref()
        .map(extract_basename)
        .unwrap_or("")
        .to_string();
    if exe_name.is_empty() {
        state.evaluate_candidate(None, self_pid, config, now);
        return None;
    }

    let hwnd = HWND(hwnd_raw as *mut std::ffi::c_void);
    let window_title = if GameDetectionConfig::is_generic_jvm_exe(&exe_name) {
        let title = query_window_title(hwnd);
        if !is_likely_game_jvm(title.as_deref(), present_info.recent_frames) {
            state.evaluate_candidate(None, self_pid, config, now);
            return None;
        }
        title
    } else {
        None
    };

    let coverage = window_monitor_coverage(hwnd);
    let is_maximized_captioned = is_maximized_captioned_window(hwnd);
    let candidate = HeuristicCandidate {
        pid: present_info.pid,
        exe_name: exe_name.clone(),
        exe_path: exe_path.clone(),
        fps: present_info.fps_hint,
        sample_count: present_info.recent_frames,
        present_mode: present_info.present_mode,
        allows_tearing: present_info.allows_tearing,
        monitor_coverage: coverage,
        is_maximized_captioned,
    };

    let ready_pid = state.evaluate_candidate(Some(&candidate), self_pid, config, now)?;
    match manager.start_auto_session(
        ready_pid,
        exe_name,
        exe_path,
        present_info.api,
        true,
        window_title.as_deref(),
        present_info.recent_frames,
    ) {
        Ok(info) => info,
        Err(err) => {
            debug!(
                pid = ready_pid,
                error = %err,
                "failed to start heuristic foreground 3D session"
            );
            None
        }
    }
}
