use std::cell::Cell;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Instant};

use arc_swap::ArcSwap;
use crossbeam_channel::{unbounded, Receiver, Sender};
use thiserror::Error;
use tracing::{debug, error, warn};
use wg_core::config::OverlayConfig;
use wg_core::model::MetricsSnapshot;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    BOOL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RIDEV_INPUTSINK, RIDEV_REMOVE, RID_INPUT, RIM_TYPEMOUSE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows, GetMessageW,
    GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, KillTimer, PostMessageW, PostQuitMessage, RegisterClassExW, SetTimer,
    SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage,
    UnregisterClassW, CHILDID_SELF, EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_FOREGROUND,
    EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, GWL_EXSTYLE, GW_OWNER, HTCAPTION,
    HWND_TOPMOST, MA_NOACTIVATE, MSG, OBJID_WINDOW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOWNOACTIVATE, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WM_CLOSE, WM_DESTROY,
    WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_HOTKEY, WM_INPUT, WM_LBUTTONUP, WM_MOUSEACTIVATE,
    WM_NCHITTEST, WM_NCDESTROY, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::hotkey::HotKeyRegistration;
use crate::layout::{compute_offsets_from_origin, compute_overlay_origin, RectI};
use crate::renderer::OverlayRenderer;

static CLASS_SEQ: AtomicU64 = AtomicU64::new(1);

const WM_APP_CMD: u32 = WM_APP + 101;
const WM_APP_TRACK: u32 = WM_APP + 102;
const TIMER_REFRESH_ID: usize = 1;
const REFRESH_INTERVAL_MS: u32 = 250;

const HOTKEY_TOGGLE_VISIBLE_ID: i32 = 1;
const HOTKEY_TOGGLE_LOCK_ID: i32 = 2;
const HOTKEY_RESET_LOWS_ID: i32 = 3;

thread_local! {
    static HOOK_OVERLAY_HWND: Cell<isize> = const { Cell::new(0) };
    static HOOK_TARGET_PID: Cell<u32> = const { Cell::new(0) };
    static HOOK_TRACK_PENDING: Cell<bool> = const { Cell::new(false) };
}

#[derive(Debug, Error)]
pub enum OverlayError {
    #[error("Win32 error: {0}")]
    Win32(String),
    #[error("GDI error: {0}")]
    Gdi(String),
    #[error("Direct2D error: {0}")]
    Direct2D(String),
    #[error("DirectWrite error: {0}")]
    DirectWrite(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlayEvent {
    ToggleVisible,
    ToggleLock,
    ResetLows,
    PositionDragged { offset_x: i32, offset_y: i32 },
    MouseActivity { timestamp_ns: u64 },
}

#[derive(Debug, Clone, Copy, Default)]
pub struct OverlayOptions {
    /// Register passive `RIDEV_INPUTSINK` mouse raw input and emit `OverlayEvent::MouseActivity`.
    pub enable_mouse_raw_input: bool,
}

enum OverlayCommand {
    UpdateConfig(OverlayConfig),
    SetVisible(bool),
    SetPreview(bool),
    SetLocked(bool),
    SetTargetPid(Option<u32>),
    SetExcludeFromCapture(bool),
    SetMouseRawInput(bool),
    ForceRedraw,
    Shutdown,
}

struct OwnedWindowClass {
    name: Vec<u16>,
    hinstance: windows::Win32::Foundation::HINSTANCE,
    registered: bool,
}

impl OwnedWindowClass {
    fn register(class_name: &str) -> Result<Self, OverlayError> {
        let name = to_wide_null(class_name);
        let hmodule = unsafe { GetModuleHandleW(None) }
            .map_err(|e| OverlayError::Win32(format!("GetModuleHandleW failed: {e}")))?;
        let hinstance = windows::Win32::Foundation::HINSTANCE(hmodule.0);

        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(overlay_wnd_proc),
            hInstance: hinstance,
            lpszClassName: PCWSTR(name.as_ptr()),
            ..Default::default()
        };

        let atom = unsafe { RegisterClassExW(&wc) };
        if atom == 0 {
            return Err(OverlayError::Win32(format!(
                "RegisterClassExW failed for {class_name}"
            )));
        }

        Ok(Self {
            name,
            hinstance,
            registered: true,
        })
    }

    fn as_pcwstr(&self) -> PCWSTR {
        PCWSTR(self.name.as_ptr())
    }
}

impl Drop for OwnedWindowClass {
    fn drop(&mut self) {
        if self.registered {
            self.registered = false;
            let _ = unsafe { UnregisterClassW(PCWSTR(self.name.as_ptr()), self.hinstance) };
        }
    }
}

struct OwnedHwnd {
    hwnd: HWND,
}

impl OwnedHwnd {
    fn new(hwnd: HWND) -> Result<Self, OverlayError> {
        if hwnd.0.is_null() {
            return Err(OverlayError::Win32("CreateWindowExW returned null".into()));
        }
        Ok(Self { hwnd })
    }

    #[inline]
    fn get(&self) -> HWND {
        self.hwnd
    }

    fn destroy_now(&mut self) {
        if !self.hwnd.0.is_null() {
            let hwnd = self.hwnd;
            self.hwnd = HWND::default();
            if unsafe { IsWindow(hwnd) }.as_bool() {
                let _ = unsafe { DestroyWindow(hwnd) };
            }
        }
    }
}

impl Drop for OwnedHwnd {
    fn drop(&mut self) {
        self.destroy_now();
    }
}

struct WinEventHooks {
    hooks: Vec<HWINEVENTHOOK>,
}

impl WinEventHooks {
    fn install() -> Self {
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let ranges = [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
        ];
        let mut hooks = Vec::with_capacity(ranges.len());
        for (min_ev, max_ev) in ranges {
            let hook = unsafe { SetWinEventHook(min_ev, max_ev, None, Some(win_event_proc), 0, 0, flags) };
            if !hook.is_invalid() {
                hooks.push(hook);
            } else {
                warn!(min_ev, max_ev, "SetWinEventHook returned null handle");
            }
        }
        Self { hooks }
    }
}

impl Drop for WinEventHooks {
    fn drop(&mut self) {
        for hook in self.hooks.drain(..) {
            if !hook.is_invalid() {
                let _ = unsafe { UnhookWinEvent(hook) };
            }
        }
    }
}

struct RawInputGuard {
    hwnd: HWND,
    active: bool,
}

impl RawInputGuard {
    fn new(hwnd: HWND) -> Self {
        Self {
            hwnd,
            active: false,
        }
    }

    fn set_enabled(&mut self, enable: bool) {
        if self.active == enable {
            return;
        }
        let device = if enable {
            RAWINPUTDEVICE {
                usUsagePage: 0x01, // Generic Desktop Controls
                usUsage: 0x02,     // Mouse
                dwFlags: RIDEV_INPUTSINK,
                hwndTarget: self.hwnd,
            }
        } else {
            RAWINPUTDEVICE {
                usUsagePage: 0x01,
                usUsage: 0x02,
                dwFlags: RIDEV_REMOVE,
                hwndTarget: HWND::default(),
            }
        };
        let ok = unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32) };
        if ok.is_ok() {
            self.active = enable;
        } else {
            warn!(enable, "RegisterRawInputDevices failed for passive mouse hook");
        }
    }
}

impl Drop for RawInputGuard {
    fn drop(&mut self) {
        self.set_enabled(false);
    }
}

struct HotKeySet {
    toggle_visible: Option<HotKeyRegistration>,
    toggle_lock: Option<HotKeyRegistration>,
    reset_lows: Option<HotKeyRegistration>,
    bound_toggle: String,
    bound_lock: String,
    bound_reset: String,
}

impl HotKeySet {
    fn empty() -> Self {
        Self {
            toggle_visible: None,
            toggle_lock: None,
            reset_lows: None,
            bound_toggle: String::new(),
            bound_lock: String::new(),
            bound_reset: String::new(),
        }
    }

    fn sync(&mut self, hwnd: HWND, cfg: &OverlayConfig) {
        if self.bound_toggle != cfg.hotkey_toggle {
            self.toggle_visible = None;
            self.bound_toggle = cfg.hotkey_toggle.clone();
            if !cfg.hotkey_toggle.trim().is_empty() {
                self.toggle_visible =
                    HotKeyRegistration::try_register(hwnd, HOTKEY_TOGGLE_VISIBLE_ID, &cfg.hotkey_toggle);
            }
        }
        if self.bound_lock != cfg.hotkey_toggle_lock {
            self.toggle_lock = None;
            self.bound_lock = cfg.hotkey_toggle_lock.clone();
            if !cfg.hotkey_toggle_lock.trim().is_empty() {
                self.toggle_lock =
                    HotKeyRegistration::try_register(hwnd, HOTKEY_TOGGLE_LOCK_ID, &cfg.hotkey_toggle_lock);
            }
        }
        if self.bound_reset != cfg.hotkey_reset_lows {
            self.reset_lows = None;
            self.bound_reset = cfg.hotkey_reset_lows.clone();
            if !cfg.hotkey_reset_lows.trim().is_empty() {
                self.reset_lows =
                    HotKeyRegistration::try_register(hwnd, HOTKEY_RESET_LOWS_ID, &cfg.hotkey_reset_lows);
            }
        }
    }

    fn clear(&mut self) {
        self.toggle_visible = None;
        self.toggle_lock = None;
        self.reset_lows = None;
    }
}

struct WindowState {
    config: OverlayConfig,
    snapshot: Arc<ArcSwap<MetricsSnapshot>>,
    event_tx: Sender<OverlayEvent>,
    cmd_rx: Receiver<OverlayCommand>,
    renderer: Option<OverlayRenderer>,
    renderer_active: Arc<AtomicBool>,
    target_pid: Option<u32>,
    visible: bool,
    timer_active: bool,
    dragging: bool,
    last_size: (i32, i32),
    last_bounds: RectI,
    last_origin: (i32, i32),
    hotkeys: HotKeySet,
    raw_input: RawInputGuard,
    epoch: Instant,
    raw_buf: Vec<u8>,
}

impl WindowState {
    fn sync_lock_style(&self, hwnd: HWND) {
        let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        let desired = if self.config.locked {
            ex_style | WS_EX_TRANSPARENT.0
        } else {
            ex_style & !WS_EX_TRANSPARENT.0
        };
        if desired != ex_style {
            unsafe {
                let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, desired as isize);
                let _ = SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED | SWP_NOACTIVATE,
                );
            }
        }
    }

    fn sync_capture_affinity(&self, hwnd: HWND) {
        let affinity = if self.config.exclude_from_capture {
            WDA_EXCLUDEFROMCAPTURE
        } else {
            WDA_NONE
        };
        if let Err(err) = unsafe { SetWindowDisplayAffinity(hwnd, affinity) } {
            warn!(
                exclude = self.config.exclude_from_capture,
                error = %err,
                "SetWindowDisplayAffinity failed"
            );
        }
    }

    fn set_timer_active(&mut self, hwnd: HWND, active: bool) {
        if self.timer_active == active {
            return;
        }
        if active {
            let res = unsafe { SetTimer(hwnd, TIMER_REFRESH_ID, REFRESH_INTERVAL_MS, None) };
            self.timer_active = res != 0;
        } else {
            let _ = unsafe { KillTimer(hwnd, TIMER_REFRESH_ID) };
            self.timer_active = false;
        }
    }

    fn resolve_target_bounds(&self, self_hwnd: HWND) -> Option<RectI> {
        if self.config.preview_mode {
            return Some(primary_work_area(self_hwnd));
        }
        let pid = self.target_pid?;
        let target_hwnd = find_main_window_for_pid(pid, self_hwnd)?;
        if unsafe { IsIconic(target_hwnd) }.as_bool()
            || !unsafe { IsWindowVisible(target_hwnd) }.as_bool()
        {
            return None;
        }
        let rect = get_window_frame_rect(target_hwnd)?;
        if rect.width() < 64 || rect.height() < 64 {
            return None;
        }
        Some(rect)
    }

    fn update_visibility_and_draw(&mut self, hwnd: HWND, force_redraw: bool) {
        if !self.config.enabled {
            self.hide(hwnd);
            return;
        }
        let Some(bounds) = self.resolve_target_bounds(hwnd) else {
            self.hide(hwnd);
            return;
        };

        let created_renderer = self.renderer.is_none();
        if created_renderer {
            match OverlayRenderer::new() {
                Ok(r) => {
                    self.renderer = Some(r);
                    self.renderer_active.store(true, Ordering::Release);
                }
                Err(err) => {
                    error!(error = %err, "lazy OverlayRenderer initialization failed");
                    self.hide(hwnd);
                    return;
                }
            }
        }

        let bounds_changed = bounds != self.last_bounds;
        self.last_bounds = bounds;

        let need_render = force_redraw || !self.visible || created_renderer;
        if need_render {
            let snap = self.snapshot.load();
            let Some(renderer) = self.renderer.as_mut() else {
                return;
            };
            match renderer.render_snapshot(&self.config, &snap) {
                Ok((w, h)) => {
                    self.last_size = (w as i32, h as i32);
                }
                Err(err) => {
                    error!(error = %err, "overlay frame render failed");
                    return;
                }
            }
        }

        if !self.dragging {
            let origin = compute_overlay_origin(
                bounds,
                self.last_size,
                self.config.anchor,
                self.config.offset_x.round() as i32,
                self.config.offset_y.round() as i32,
            );
            if need_render || bounds_changed || origin != self.last_origin {
                self.last_origin = origin;
                if let Some(renderer) = self.renderer.as_ref() {
                    if let Err(err) = renderer.present_to_window(hwnd, origin.0, origin.1) {
                        warn!(error = %err, "overlay UpdateLayeredWindow failed");
                    }
                }
            }
        }

        if !self.visible {
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                let _ = SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    self.last_origin.0,
                    self.last_origin.1,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            self.visible = true;
            self.set_timer_active(hwnd, true);
        } else if bounds_changed && !self.dragging {
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    self.last_origin.0,
                    self.last_origin.1,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                );
            }
        }
    }

    fn hide(&mut self, hwnd: HWND) {
        self.set_timer_active(hwnd, false);
        if self.visible {
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
            self.visible = false;
        }
        if self.renderer.take().is_some() {
            self.renderer_active.store(false, Ordering::Release);
            debug!("overlay renderer released while hidden");
        }
    }

    fn handle_drag_end(&mut self, hwnd: HWND) {
        if !self.dragging {
            return;
        }
        self.dragging = false;
        if let Some(rect) = get_window_frame_rect(hwnd) {
            let bounds = self.last_bounds;
            let (ox, oy) = compute_offsets_from_origin(
                bounds,
                self.last_size,
                self.config.anchor,
                rect.left,
                rect.top,
            );
            self.config.offset_x = ox as f32;
            self.config.offset_y = oy as f32;
            let clamped = compute_overlay_origin(
                bounds,
                self.last_size,
                self.config.anchor,
                ox,
                oy,
            );
            if clamped != (rect.left, rect.top) {
                self.last_origin = clamped;
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        HWND_TOPMOST,
                        clamped.0,
                        clamped.1,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            } else {
                self.last_origin = (rect.left, rect.top);
            }
            let _ = self.event_tx.try_send(OverlayEvent::PositionDragged {
                offset_x: ox,
                offset_y: oy,
            });
        }
    }

    fn process_commands(&mut self, hwnd: HWND) -> bool {
        let mut need_redraw = false;
        let mut need_track = false;
        while let Ok(cmd) = self.cmd_rx.try_recv() {
            match cmd {
                OverlayCommand::UpdateConfig(cfg) => {
                    self.config = cfg;
                    self.sync_lock_style(hwnd);
                    self.sync_capture_affinity(hwnd);
                    self.hotkeys.sync(hwnd, &self.config);
                    need_redraw = true;
                }
                OverlayCommand::SetVisible(enabled) => {
                    self.config.enabled = enabled;
                    need_redraw = true;
                }
                OverlayCommand::SetPreview(preview) => {
                    self.config.preview_mode = preview;
                    need_redraw = true;
                }
                OverlayCommand::SetLocked(locked) => {
                    self.config.locked = locked;
                    self.sync_lock_style(hwnd);
                    need_track = true;
                }
                OverlayCommand::SetTargetPid(pid) => {
                    self.target_pid = pid;
                    HOOK_TARGET_PID.with(|c| c.set(pid.unwrap_or(0)));
                    need_redraw = true;
                }
                OverlayCommand::SetExcludeFromCapture(exclude) => {
                    self.config.exclude_from_capture = exclude;
                    self.sync_capture_affinity(hwnd);
                }
                OverlayCommand::SetMouseRawInput(enable) => {
                    self.raw_input.set_enabled(enable);
                }
                OverlayCommand::ForceRedraw => {
                    need_redraw = true;
                }
                OverlayCommand::Shutdown => {
                    self.set_timer_active(hwnd, false);
                    self.hotkeys.clear();
                    self.raw_input.set_enabled(false);
                    if self.renderer.take().is_some() {
                        self.renderer_active.store(false, Ordering::Release);
                    }
                    return true;
                }
            }
        }
        if need_redraw || need_track {
            self.update_visibility_and_draw(hwnd, need_redraw);
        }
        false
    }

    fn handle_raw_input(&mut self, lparam: LPARAM) {
        let hraw = HRAWINPUT(lparam.0 as *mut c_void);
        let mut size = 0u32;
        let header_sz = size_of::<RAWINPUTHEADER>() as u32;
        let rc = unsafe { GetRawInputData(hraw, RID_INPUT, None, &mut size, header_sz) };
        if rc != 0 || size == 0 || size > 4096 {
            return;
        }
        if self.raw_buf.len() < size as usize {
            self.raw_buf.resize(size as usize, 0);
        }
        let read = unsafe {
            GetRawInputData(
                hraw,
                RID_INPUT,
                Some(self.raw_buf.as_mut_ptr() as *mut c_void),
                &mut size,
                header_sz,
            )
        };
        if read == u32::MAX || (read as usize) < size_of::<RAWINPUTHEADER>() {
            return;
        }
        // SAFETY: buffer is sized for `RAWINPUTHEADER` and queried via `GetRawInputData`.
        let raw = unsafe { &*(self.raw_buf.as_ptr() as *const RAWINPUT) };
        if raw.header.dwType == RIM_TYPEMOUSE.0 {
            let timestamp_ns = self.epoch.elapsed().as_nanos().min(u64::MAX as u128) as u64;
            let _ = self
                .event_tx
                .try_send(OverlayEvent::MouseActivity { timestamp_ns });
        }
    }
}

/// Thread-safe handle driving the dedicated Win32 layered overlay window thread.
pub struct OverlayController {
    cmd_tx: Sender<OverlayCommand>,
    hwnd_raw: Arc<std::sync::atomic::AtomicIsize>,
    running: Arc<AtomicBool>,
    renderer_active: Arc<AtomicBool>,
    join_handle: Option<JoinHandle<()>>,
}

impl OverlayController {
    pub fn spawn(
        config: OverlayConfig,
        snapshot: Arc<ArcSwap<MetricsSnapshot>>,
        event_tx: Sender<OverlayEvent>,
    ) -> Result<Self, OverlayError> {
        Self::spawn_with_options(config, snapshot, event_tx, OverlayOptions::default())
    }

    pub fn spawn_with_options(
        config: OverlayConfig,
        snapshot: Arc<ArcSwap<MetricsSnapshot>>,
        event_tx: Sender<OverlayEvent>,
        options: OverlayOptions,
    ) -> Result<Self, OverlayError> {
        let (cmd_tx, cmd_rx) = unbounded::<OverlayCommand>();
        let (ready_tx, ready_rx) = crossbeam_channel::bounded::<Result<isize, OverlayError>>(1);
        let hwnd_raw = Arc::new(std::sync::atomic::AtomicIsize::new(0));
        let running = Arc::new(AtomicBool::new(true));
        let renderer_active = Arc::new(AtomicBool::new(false));
        let init = ThreadInit {
            config,
            snapshot,
            event_tx,
            cmd_rx,
            options,
            hwnd_slot: Arc::clone(&hwnd_raw),
            renderer_active: Arc::clone(&renderer_active),
        };
        let running_flag = Arc::clone(&running);

        let handle = thread::Builder::new()
            .name("wg-overlay-ui".to_string())
            .spawn(move || {
                let hwnd_slot = Arc::clone(&init.hwnd_slot);
                let renderer_flag = Arc::clone(&init.renderer_active);
                let res = run_overlay_thread(init, ready_tx);
                if let Err(err) = res {
                    error!(error = %err, "overlay thread exited with error");
                }
                renderer_flag.store(false, Ordering::Release);
                hwnd_slot.store(0, Ordering::Release);
                running_flag.store(false, Ordering::Release);
            })
            .map_err(|e| OverlayError::Win32(format!("failed to spawn overlay thread: {e}")))?;

        match ready_rx.recv() {
            Ok(Ok(_)) => Ok(Self {
                cmd_tx,
                hwnd_raw,
                running,
                renderer_active,
                join_handle: Some(handle),
            }),
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                let _ = handle.join();
                Err(OverlayError::Win32(
                    "overlay thread terminated before initialization completed".into(),
                ))
            }
        }
    }

    fn send(&self, cmd: OverlayCommand) {
        if self.cmd_tx.send(cmd).is_ok() {
            let raw = self.hwnd_raw.load(Ordering::Acquire);
            if raw != 0 {
                let _ = unsafe { PostMessageW(HWND(raw as *mut c_void), WM_APP_CMD, WPARAM(0), LPARAM(0)) };
            }
        }
    }

    pub fn update_config(&self, config: OverlayConfig) {
        self.send(OverlayCommand::UpdateConfig(config));
    }

    pub fn set_visible(&self, visible: bool) {
        self.send(OverlayCommand::SetVisible(visible));
    }

    pub fn set_preview(&self, preview: bool) {
        self.send(OverlayCommand::SetPreview(preview));
    }

    pub fn set_locked(&self, locked: bool) {
        self.send(OverlayCommand::SetLocked(locked));
    }

    pub fn set_target_pid(&self, pid: Option<u32>) {
        self.send(OverlayCommand::SetTargetPid(pid));
    }

    pub fn set_exclude_from_capture(&self, exclude: bool) {
        self.send(OverlayCommand::SetExcludeFromCapture(exclude));
    }

    pub fn set_mouse_raw_input(&self, enabled: bool) {
        self.send(OverlayCommand::SetMouseRawInput(enabled));
    }

    pub fn force_redraw(&self) {
        self.send(OverlayCommand::ForceRedraw);
    }

    #[inline]
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// Return whether the Direct2D/DirectWrite renderer and DIB backing surface are currently allocated.
    #[inline]
    pub fn has_active_renderer(&self) -> bool {
        self.renderer_active.load(Ordering::Acquire)
    }

    pub fn shutdown(&mut self) {
        if let Some(handle) = self.join_handle.take() {
            self.send(OverlayCommand::Shutdown);
            let _ = handle.join();
        }
    }
}

impl Drop for OverlayController {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct ThreadInit {
    config: OverlayConfig,
    snapshot: Arc<ArcSwap<MetricsSnapshot>>,
    event_tx: Sender<OverlayEvent>,
    cmd_rx: Receiver<OverlayCommand>,
    options: OverlayOptions,
    hwnd_slot: Arc<std::sync::atomic::AtomicIsize>,
    renderer_active: Arc<AtomicBool>,
}

fn run_overlay_thread(
    init: ThreadInit,
    ready_tx: Sender<Result<isize, OverlayError>>,
) -> Result<(), OverlayError> {
    let ThreadInit {
        config,
        snapshot,
        event_tx,
        cmd_rx,
        options,
        hwnd_slot,
        renderer_active,
    } = init;
    let seq = CLASS_SEQ.fetch_add(1, Ordering::Relaxed);
    let class_name = format!("WatchGameOverlay_{}_{seq}", std::process::id());
    let window_class = match OwnedWindowClass::register(&class_name) {
        Ok(c) => c,
        Err(err) => {
            let _ = ready_tx.send(Err(OverlayError::Win32(err.to_string())));
            return Err(err);
        }
    };

    let ex_style = WS_EX_LAYERED
        | WS_EX_TOPMOST
        | WS_EX_NOACTIVATE
        | WS_EX_TOOLWINDOW
        | if config.locked {
            WS_EX_TRANSPARENT
        } else {
            windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(0)
        };

    let title = to_wide_null("WatchGame Overlay");
    let raw_hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            window_class.as_pcwstr(),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            window_class.hinstance,
            None,
        )
    };
    let mut hwnd_guard = match raw_hwnd {
        Ok(h) => match OwnedHwnd::new(h) {
            Ok(g) => g,
            Err(err) => {
                let _ = ready_tx.send(Err(OverlayError::Win32(err.to_string())));
                return Err(err);
            }
        },
        Err(err) => {
            let e = OverlayError::Win32(format!("CreateWindowExW failed: {err}"));
            let _ = ready_tx.send(Err(OverlayError::Win32(e.to_string())));
            return Err(e);
        }
    };

    let hwnd = hwnd_guard.get();
    hwnd_slot.store(hwnd.0 as isize, Ordering::Release);
    HOOK_OVERLAY_HWND.with(|c| c.set(hwnd.0 as isize));
    HOOK_TARGET_PID.with(|c| c.set(0));
    HOOK_TRACK_PENDING.with(|c| c.set(false));

    let mut state = Box::new(WindowState {
        config,
        snapshot,
        event_tx,
        cmd_rx,
        renderer: None,
        renderer_active: Arc::clone(&renderer_active),
        target_pid: None,
        visible: false,
        timer_active: false,
        dragging: false,
        last_size: (1, 1),
        last_bounds: RectI::new(0, 0, 1, 1),
        last_origin: (0, 0),
        hotkeys: HotKeySet::empty(),
        raw_input: RawInputGuard::new(hwnd),
        epoch: Instant::now(),
        raw_buf: Vec::with_capacity(64),
    });

    state.sync_capture_affinity(hwnd);
    state.hotkeys.sync(hwnd, &state.config);
    state.raw_input.set_enabled(options.enable_mouse_raw_input);

    let state_ptr = Box::into_raw(state);
    unsafe {
        let _ = SetWindowLongPtrW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            state_ptr as isize,
        );
    }

    let _win_event_hooks = WinEventHooks::install();

    // Perform initial visibility/render check before signalling readiness.
    unsafe {
        (*state_ptr).update_visibility_and_draw(hwnd, true);
    }
    let _ = ready_tx.send(Ok(hwnd.0 as isize));

    let mut msg = MSG::default();
    loop {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 <= 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Clear thread-local hook references before tearing down window and state.
    HOOK_OVERLAY_HWND.with(|c| c.set(0));
    HOOK_TARGET_PID.with(|c| c.set(0));
    HOOK_TRACK_PENDING.with(|c| c.set(false));
    drop(_win_event_hooks);

    unsafe {
        (*state_ptr).hide(hwnd);
        (*state_ptr).hotkeys.clear();
        (*state_ptr).raw_input.set_enabled(false);
        let _ = SetWindowLongPtrW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            0,
        );
    }
    hwnd_guard.destroy_now();
    // SAFETY: `GWLP_USERDATA` is cleared and window destroyed; we have exclusive ownership.
    unsafe {
        drop(Box::from_raw(state_ptr));
    }
    drop(window_class);

    debug!("overlay thread exited cleanly");
    Ok(())
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state_ptr = GetWindowLongPtrW(
        hwnd,
        windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
    ) as *mut WindowState;

    if !state_ptr.is_null() {
        let state = &mut *state_ptr;
        match msg {
            WM_APP_CMD => {
                if state.process_commands(hwnd) {
                    PostQuitMessage(0);
                }
                return LRESULT(0);
            }
            WM_APP_TRACK => {
                HOOK_TRACK_PENDING.with(|c| c.set(false));
                state.update_visibility_and_draw(hwnd, false);
                return LRESULT(0);
            }
            WM_TIMER => {
                if wparam.0 == TIMER_REFRESH_ID {
                    state.update_visibility_and_draw(hwnd, true);
                    return LRESULT(0);
                }
            }
            WM_HOTKEY => {
                match wparam.0 as i32 {
                    HOTKEY_TOGGLE_VISIBLE_ID => {
                        let _ = state.event_tx.try_send(OverlayEvent::ToggleVisible);
                    }
                    HOTKEY_TOGGLE_LOCK_ID => {
                        let _ = state.event_tx.try_send(OverlayEvent::ToggleLock);
                    }
                    HOTKEY_RESET_LOWS_ID => {
                        let _ = state.event_tx.try_send(OverlayEvent::ResetLows);
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_NCHITTEST => {
                if !state.config.locked {
                    return LRESULT(HTCAPTION as isize);
                }
            }
            WM_MOUSEACTIVATE => {
                return LRESULT(MA_NOACTIVATE as isize);
            }
            WM_ENTERSIZEMOVE => {
                state.dragging = true;
                return LRESULT(0);
            }
            WM_EXITSIZEMOVE | WM_LBUTTONUP => {
                state.handle_drag_end(hwnd);
                if msg == WM_EXITSIZEMOVE {
                    return LRESULT(0);
                }
            }
            WM_INPUT => {
                state.handle_raw_input(lparam);
            }
            WM_CLOSE => {
                PostQuitMessage(0);
                return LRESULT(0);
            }
            WM_DESTROY => {
                state.set_timer_active(hwnd, false);
                state.hotkeys.clear();
                state.raw_input.set_enabled(false);
                PostQuitMessage(0);
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            _ => {}
        }
    }

    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 || hwnd.0.is_null() {
        return;
    }
    let overlay_raw = HOOK_OVERLAY_HWND.with(|c| c.get());
    if overlay_raw == 0 || hwnd.0 as isize == overlay_raw {
        return;
    }
    let target_pid = HOOK_TARGET_PID.with(|c| c.get());
    if target_pid == 0 {
        return;
    }

    let should_notify = if event == EVENT_SYSTEM_FOREGROUND {
        true
    } else {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        pid == target_pid
    };

    if !should_notify {
        return;
    }

    let already_pending = HOOK_TRACK_PENDING.with(|c| {
        if c.get() {
            true
        } else {
            c.set(true);
            false
        }
    });
    if !already_pending {
        let _ = PostMessageW(
            HWND(overlay_raw as *mut c_void),
            WM_APP_TRACK,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

struct EnumCtx {
    target_pid: u32,
    self_hwnd: HWND,
    best_hwnd: HWND,
    best_area: i64,
}

unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumCtx);
    if hwnd == ctx.self_hwnd {
        return BOOL(1);
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != ctx.target_pid {
        return BOOL(1);
    }
    let visible = IsWindowVisible(hwnd).as_bool();
    let iconic = IsIconic(hwnd).as_bool();
    if !visible && !iconic {
        return BOOL(1);
    }
    if let Ok(owner) = GetWindow(hwnd, GW_OWNER) {
        if !owner.0.is_null() {
            return BOOL(1);
        }
    }
    let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
        return BOOL(1);
    }

    let area = if iconic {
        1
    } else if let Some(r) = get_window_frame_rect(hwnd) {
        (r.width() as i64).saturating_mul(r.height() as i64)
    } else {
        0
    };

    if area > ctx.best_area {
        ctx.best_area = area;
        ctx.best_hwnd = hwnd;
    }
    BOOL(1)
}

fn find_main_window_for_pid(pid: u32, self_hwnd: HWND) -> Option<HWND> {
    let mut ctx = EnumCtx {
        target_pid: pid,
        self_hwnd,
        best_hwnd: HWND::default(),
        best_area: -1,
    };
    let _ = unsafe { EnumWindows(Some(enum_windows_cb), LPARAM(&mut ctx as *mut _ as isize)) };
    if ctx.best_hwnd.0.is_null() {
        None
    } else {
        Some(ctx.best_hwnd)
    }
}

fn get_window_frame_rect(hwnd: HWND) -> Option<RectI> {
    let mut dwm_rect = RECT::default();
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut dwm_rect as *mut _ as *mut c_void,
            size_of::<RECT>() as u32,
        )
    };
    if hr.is_ok() && dwm_rect.right > dwm_rect.left && dwm_rect.bottom > dwm_rect.top {
        return Some(RectI::new(
            dwm_rect.left,
            dwm_rect.top,
            dwm_rect.right,
            dwm_rect.bottom,
        ));
    }

    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
        return Some(RectI::new(rect.left, rect.top, rect.right, rect.bottom));
    }
    None
}

fn primary_work_area(hwnd: HWND) -> RectI {
    let hmon = unsafe {
        let m = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if m.0.is_null() {
            MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY)
        } else {
            m
        }
    };
    if !hmon.0.is_null() {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(hmon, &mut info) }.as_bool() {
            let r = info.rcWork;
            if r.right > r.left && r.bottom > r.top {
                return RectI::new(r.left, r.top, r.right, r.bottom);
            }
        }
    }
    RectI::new(0, 0, 1920, 1080)
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
