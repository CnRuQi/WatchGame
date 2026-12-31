use std::ffi::c_void;
use std::mem::size_of;
use std::path::Path;

use wg_core::handle::open_process_query_limited;
use wg_core::window_rules::{
    is_shell_or_desktop_class, presenting_process_from_children, UWP_CORE_CLASS, UWP_FRAME_CLASS,
};
use windows::core::PWSTR;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromWindow, HDC, HMONITOR, MONITORINFOEXW,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::{QueryFullProcessImageNameW, PROCESS_NAME_FORMAT};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetAncestor, GetClassNameW, GetDesktopWindow, GetForegroundWindow,
    GetShellWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    GA_ROOTOWNER, MONITORINFOF_PRIMARY,
};

use crate::layout::RectI;

const MIN_TARGET_DIM_PX: i32 = 64;
const MAX_ROOT_OWNER_HOPS: usize = 8;
const FULLSCREEN_TOLERANCE_PX: i32 = 1;

const SHELL_HOST_EXES: &[&str] = &[
    "SearchHost.exe",
    "StartMenuExperienceHost.exe",
    "ShellExperienceHost.exe",
    "LockApp.exe",
    "ShellHost.exe",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForegroundKind {
    /// Desktop, taskbar, shell chrome, invisible/iconic/cloaked window, or missing foreground.
    DesktopOrShell,
    /// Target game window (or unwrapped UWP CoreWindow belonging to `target_pid`).
    TargetGame {
        hwnd: isize,
        pid: u32,
        bounds: RectI,
        is_fullscreen: bool,
    },
    /// Another foreground application window unrelated to `target_pid`.
    OtherApp { hwnd: isize, pid: u32 },
    /// The overlay window itself (kept visible only while unlocked).
    SelfOverlay,
}

/// Pure snapshot of foreground window attributes for deterministic unit testing.
#[derive(Debug, Clone, Copy)]
pub struct ForegroundSnapshot<'a> {
    pub is_null: bool,
    pub is_self_overlay: bool,
    pub is_desktop_or_shell_hwnd: bool,
    pub effective_hwnd: isize,
    pub effective_class: &'a str,
    pub effective_pid: u32,
    pub effective_exe_name: Option<&'a str>,
    pub is_visible: bool,
    pub is_iconic: bool,
    pub cloaked_flags: u32,
    pub uwp_children: &'a [(u32, &'a str)],
    pub uwp_child_visible: bool,
    pub uwp_child_cloaked_flags: u32,
    pub bounds: Option<RectI>,
    pub monitor_rect: Option<RectI>,
}

/// Return `true` if `exe_name` belongs to a known Windows shell host that uses `CoreWindow`.
pub fn is_shell_host_exe(exe_name: &str) -> bool {
    let base = Path::new(exe_name.trim())
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(exe_name.trim());
    SHELL_HOST_EXES.iter().any(|h| h.eq_ignore_ascii_case(base))
}

/// Return `true` if the window class (and optional owner exe for `CoreWindow`) represents
/// Windows desktop or shell UI.
pub fn is_desktop_or_shell_window(class_name: &str, exe_name: Option<&str>) -> bool {
    if is_shell_or_desktop_class(class_name) {
        return true;
    }
    if class_name.trim().eq_ignore_ascii_case(UWP_CORE_CLASS) {
        if let Some(exe) = exe_name {
            return is_shell_host_exe(exe);
        }
    }
    false
}

/// Return `true` if `bounds` covers `monitor_rect` within 1 pixel on all four sides.
pub fn is_rect_fullscreen(bounds: RectI, monitor_rect: Option<RectI>) -> bool {
    let Some(mon) = monitor_rect else {
        return false;
    };
    if mon.width() <= 0 || mon.height() <= 0 {
        return false;
    }
    (bounds.left - mon.left).abs() <= FULLSCREEN_TOLERANCE_PX
        && (bounds.top - mon.top).abs() <= FULLSCREEN_TOLERANCE_PX
        && (bounds.right - mon.right).abs() <= FULLSCREEN_TOLERANCE_PX
        && (bounds.bottom - mon.bottom).abs() <= FULLSCREEN_TOLERANCE_PX
}

/// Compute the intersection of two screen rectangles, returning `None` if empty.
pub fn intersect_rect(a: RectI, b: RectI) -> Option<RectI> {
    let left = a.left.max(b.left);
    let top = a.top.max(b.top);
    let right = a.right.min(b.right);
    let bottom = a.bottom.min(b.bottom);
    if right > left && bottom > top {
        Some(RectI::new(left, top, right, bottom))
    } else {
        None
    }
}

/// Classify a foreground window purely from extracted metadata (used directly in unit tests).
pub fn classify_foreground_pure(snap: &ForegroundSnapshot<'_>, target_pid: u32) -> ForegroundKind {
    if snap.is_null || snap.is_desktop_or_shell_hwnd {
        return ForegroundKind::DesktopOrShell;
    }
    if snap.is_self_overlay {
        return ForegroundKind::SelfOverlay;
    }
    if is_desktop_or_shell_window(snap.effective_class, snap.effective_exe_name) {
        return ForegroundKind::DesktopOrShell;
    }
    if !snap.is_visible || snap.is_iconic || snap.cloaked_flags != 0 {
        return ForegroundKind::DesktopOrShell;
    }

    let resolved_pid = presenting_process_from_children(
        snap.effective_pid,
        snap.effective_class,
        snap.uwp_children,
    );
    let unwrapped_uwp = resolved_pid != snap.effective_pid;
    if unwrapped_uwp && (!snap.uwp_child_visible || snap.uwp_child_cloaked_flags != 0) {
        return ForegroundKind::DesktopOrShell;
    }

    if target_pid != 0 && resolved_pid == target_pid {
        let Some(raw_bounds) = snap.bounds else {
            return ForegroundKind::DesktopOrShell;
        };
        if raw_bounds.width() < MIN_TARGET_DIM_PX || raw_bounds.height() < MIN_TARGET_DIM_PX {
            return ForegroundKind::DesktopOrShell;
        }
        let is_fullscreen = is_rect_fullscreen(raw_bounds, snap.monitor_rect);
        let bounds = match snap.monitor_rect.and_then(|m| intersect_rect(raw_bounds, m)) {
            Some(clipped) if clipped.width() >= MIN_TARGET_DIM_PX && clipped.height() >= MIN_TARGET_DIM_PX => clipped,
            Some(_) => return ForegroundKind::DesktopOrShell,
            None => raw_bounds,
        };
        return ForegroundKind::TargetGame {
            hwnd: snap.effective_hwnd,
            pid: resolved_pid,
            bounds,
            is_fullscreen,
        };
    }

    ForegroundKind::OtherApp {
        hwnd: snap.effective_hwnd,
        pid: resolved_pid,
    }
}

/// Inspect the current system foreground window and classify it relative to `self_hwnd`
/// and `target_pid`.
pub fn classify_foreground(self_hwnd: HWND, target_pid: u32) -> ForegroundKind {
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        return ForegroundKind::DesktopOrShell;
    }
    if fg == self_hwnd {
        return ForegroundKind::SelfOverlay;
    }
    let desktop_hwnd = unsafe { GetDesktopWindow() };
    let shell_hwnd = unsafe { GetShellWindow() };
    if fg == desktop_hwnd || fg == shell_hwnd {
        return ForegroundKind::DesktopOrShell;
    }

    let fg_class = window_class_name(fg);
    let effective_hwnd = if fg_class.trim().eq_ignore_ascii_case(UWP_FRAME_CLASS) {
        fg
    } else {
        let root = root_owner(fg);
        if !root.0.is_null()
            && unsafe { IsWindowVisible(root) }.as_bool()
            && !unsafe { IsIconic(root) }.as_bool()
        {
            root
        } else {
            fg
        }
    };

    if effective_hwnd == self_hwnd {
        return ForegroundKind::SelfOverlay;
    }
    if effective_hwnd == desktop_hwnd || effective_hwnd == shell_hwnd {
        return ForegroundKind::DesktopOrShell;
    }

    let effective_class = if effective_hwnd == fg {
        fg_class
    } else {
        window_class_name(effective_hwnd)
    };
    let effective_pid = window_process_id(effective_hwnd);
    let effective_exe_name = if effective_class.trim().eq_ignore_ascii_case(UWP_CORE_CLASS) {
        process_exe_basename(effective_pid)
    } else {
        None
    };

    let is_visible = unsafe { IsWindowVisible(effective_hwnd) }.as_bool();
    let is_iconic = unsafe { IsIconic(effective_hwnd) }.as_bool();
    let cloaked_flags = window_cloaked_flags(effective_hwnd);

    let uwp_child_storage: Vec<(HWND, u32, String)> =
        if effective_class.trim().eq_ignore_ascii_case(UWP_FRAME_CLASS) {
            enumerate_child_windows(effective_hwnd)
        } else {
            Vec::new()
        };
    let mut uwp_pair_storage: Vec<(u32, &str)> = Vec::with_capacity(uwp_child_storage.len());
    let mut uwp_child_visible = true;
    let mut uwp_child_cloaked_flags = 0u32;
    let mut bounds_hwnd = effective_hwnd;

    if !uwp_child_storage.is_empty() {
        for (_, pid, cls) in &uwp_child_storage {
            uwp_pair_storage.push((*pid, cls.as_str()));
        }
        let resolved = presenting_process_from_children(
            effective_pid,
            &effective_class,
            &uwp_pair_storage,
        );
        if resolved != effective_pid {
            if let Some((child_hwnd, _, _)) = uwp_child_storage
                .iter()
                .find(|(_, pid, cls)| *pid == resolved && cls.trim().eq_ignore_ascii_case(UWP_CORE_CLASS))
            {
                uwp_child_visible = unsafe { IsWindowVisible(*child_hwnd) }.as_bool();
                uwp_child_cloaked_flags = window_cloaked_flags(*child_hwnd);
                if window_frame_rect(*child_hwnd)
                    .is_some_and(|r| r.width() >= MIN_TARGET_DIM_PX && r.height() >= MIN_TARGET_DIM_PX)
                {
                    bounds_hwnd = *child_hwnd;
                }
            }
        }
    }

    let bounds = window_frame_rect(bounds_hwnd).or_else(|| window_frame_rect(effective_hwnd));
    let monitor_rect = monitor_rect_for_hwnd(effective_hwnd);

    let snap = ForegroundSnapshot {
        is_null: false,
        is_self_overlay: false,
        is_desktop_or_shell_hwnd: false,
        effective_hwnd: effective_hwnd.0 as isize,
        effective_class: &effective_class,
        effective_pid,
        effective_exe_name: effective_exe_name.as_deref(),
        is_visible,
        is_iconic,
        cloaked_flags,
        uwp_children: &uwp_pair_storage,
        uwp_child_visible,
        uwp_child_cloaked_flags,
        bounds,
        monitor_rect,
    };

    classify_foreground_pure(&snap, target_pid)
}

/// Walk `GA_ROOTOWNER` up to `MAX_ROOT_OWNER_HOPS` steps, guarding against owner cycles.
pub fn root_owner(hwnd: HWND) -> HWND {
    let mut cur = hwnd;
    for _ in 0..MAX_ROOT_OWNER_HOPS {
        let next = unsafe { GetAncestor(cur, GA_ROOTOWNER) };
        if next.0.is_null() || next == cur {
            break;
        }
        cur = next;
    }
    cur
}

/// Return raw `DWMWA_CLOAKED` flags (`0` when visible or if DWM query fails).
pub fn window_cloaked_flags(hwnd: HWND) -> u32 {
    let mut cloaked = 0u32;
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut c_void,
            size_of::<u32>() as u32,
        )
    };
    if hr.is_ok() {
        cloaked
    } else {
        0
    }
}

/// Return `true` when `hwnd` is cloaked by DWM (virtual desktop, suspended UWP, shell).
pub fn is_window_cloaked(hwnd: HWND) -> bool {
    window_cloaked_flags(hwnd) != 0
}

/// Read the Win32 window class name, returning an empty string on failure.
pub fn window_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    let slice = buf.get(..len as usize).unwrap_or(&[]);
    String::from_utf16_lossy(slice)
}

/// Return the owning PID of `hwnd`, or `0` if invalid/closed.
pub fn window_process_id(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// Query a process's executable basename using a short-lived RAII `OwnedWinHandle`.
fn process_exe_basename(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let handle = open_process_query_limited(pid).ok()?;
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(
            handle.as_win32(),
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    };
    if ok.is_err() || len == 0 {
        return None;
    }
    let full = String::from_utf16_lossy(buf.get(..len as usize)?);
    Path::new(&full)
        .file_name()
        .and_then(|s| s.to_str())
        .map(String::from)
}

fn enumerate_child_windows(parent: HWND) -> Vec<(HWND, u32, String)> {
    let mut children: Vec<(HWND, u32, String)> = Vec::new();
    let _ = unsafe {
        EnumChildWindows(
            parent,
            Some(collect_child_cb),
            LPARAM(&mut children as *mut _ as isize),
        )
    };
    children
}

unsafe extern "system" fn collect_child_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ptr = lparam.0 as *mut Vec<(HWND, u32, String)>;
    if let Some(children) = ptr.as_mut() {
        children.push((hwnd, window_process_id(hwnd), window_class_name(hwnd)));
    }
    BOOL(1)
}

/// Query visible window bounds via `DWMWA_EXTENDED_FRAME_BOUNDS`, falling back to `GetWindowRect`.
pub fn window_frame_rect(hwnd: HWND) -> Option<RectI> {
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
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok()
        && rect.right > rect.left
        && rect.bottom > rect.top
    {
        return Some(RectI::new(rect.left, rect.top, rect.right, rect.bottom));
    }
    None
}

fn monitor_info_for_handle(hmon: HMONITOR) -> Option<MONITORINFOEXW> {
    if hmon.0.is_null() {
        return None;
    }
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if unsafe { GetMonitorInfoW(hmon, &mut info.monitorInfo) }.as_bool() {
        Some(info)
    } else {
        None
    }
}

fn decode_sz_device(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(buf.get(..end).unwrap_or(&[]))
}

fn monitor_dpi_for_handle(hmon: HMONITOR) -> Option<u32> {
    if hmon.0.is_null() {
        return None;
    }
    let mut dpi_x = 0u32;
    let mut dpi_y = 0u32;
    if unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_ok()
        && dpi_x >= 48
    {
        Some(dpi_x)
    } else {
        None
    }
}

/// Return full monitor bounds (`rcMonitor`) for the monitor nearest to `hwnd`.
pub fn monitor_rect_for_hwnd(hwnd: HWND) -> Option<RectI> {
    let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let info = monitor_info_for_handle(hmon)?;
    let r = info.monitorInfo.rcMonitor;
    (r.right > r.left && r.bottom > r.top).then(|| RectI::new(r.left, r.top, r.right, r.bottom))
}

/// Return work-area bounds (`rcWork`, excluding taskbar) for the monitor nearest to `hwnd`.
pub fn monitor_work_rect_for_hwnd(hwnd: HWND) -> Option<RectI> {
    let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let info = monitor_info_for_handle(hmon)?;
    let r = info.monitorInfo.rcWork;
    (r.right > r.left && r.bottom > r.top).then(|| RectI::new(r.left, r.top, r.right, r.bottom))
}

/// Return the device name (e.g. `\\.\DISPLAY1`) of the monitor nearest to `hwnd`.
pub fn monitor_device_name_for_hwnd(hwnd: HWND) -> Option<String> {
    let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let info = monitor_info_for_handle(hmon)?;
    let name = decode_sz_device(&info.szDevice);
    (!name.is_empty()).then_some(name)
}

/// Query effective per-monitor DPI for `hwnd`, falling back to `GetDpiForWindow` then `96`.
pub fn monitor_dpi_for_hwnd(hwnd: HWND) -> u32 {
    let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    if let Some(dpi) = monitor_dpi_for_handle(hmon) {
        return dpi;
    }
    let win_dpi = unsafe { GetDpiForWindow(hwnd) };
    if win_dpi >= 48 {
        win_dpi
    } else {
        96
    }
}

struct MonitorSearchCtx<'a> {
    target_name: &'a str,
    use_work_area: bool,
    found: Option<(RectI, String, u32)>,
}

unsafe extern "system" fn enum_monitors_cb(
    hmon: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let ptr = lparam.0 as *mut MonitorSearchCtx<'_>;
    let Some(ctx) = ptr.as_mut() else {
        return BOOL(0);
    };
    if let Some(info) = monitor_info_for_handle(hmon) {
        let name = decode_sz_device(&info.szDevice);
        if name.eq_ignore_ascii_case(ctx.target_name) {
            let r = if ctx.use_work_area {
                info.monitorInfo.rcWork
            } else {
                info.monitorInfo.rcMonitor
            };
            if r.right > r.left && r.bottom > r.top {
                let dpi = monitor_dpi_for_handle(hmon).unwrap_or(96);
                ctx.found = Some((RectI::new(r.left, r.top, r.right, r.bottom), name, dpi));
                return BOOL(0);
            }
        }
    }
    BOOL(1)
}

/// Look up a monitor by its Win32 device name (e.g. `\\.\DISPLAY1`), returning
/// `(bounds, device_name, effective_dpi)`.
pub fn monitor_rect_for_name(monitor_name: &str, use_work_area: bool) -> Option<(RectI, String, u32)> {
    let trimmed = monitor_name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut ctx = MonitorSearchCtx {
        target_name: trimmed,
        use_work_area,
        found: None,
    };
    let _ = unsafe {
        EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(enum_monitors_cb),
            LPARAM(&mut ctx as *mut _ as isize),
        )
    };
    ctx.found
}

unsafe extern "system" fn collect_monitors_cb(
    hmon: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let ptr = lparam.0 as *mut Vec<(bool, String)>;
    let Some(list) = ptr.as_mut() else {
        return BOOL(0);
    };
    if let Some(info) = monitor_info_for_handle(hmon) {
        let name = decode_sz_device(&info.szDevice);
        if !name.trim().is_empty() {
            let is_primary = (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0;
            list.push((is_primary, name));
        }
    }
    BOOL(1)
}

/// Enumerate connected display monitor device names (e.g. `\\.\DISPLAY1`, `\\.\DISPLAY2`),
/// ordered with the primary monitor first and remaining monitors sorted by name, deduplicated.
pub fn list_connected_monitors() -> Vec<String> {
    let mut found: Vec<(bool, String)> = Vec::new();
    let _ = unsafe {
        EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(collect_monitors_cb),
            LPARAM(&mut found as *mut _ as isize),
        )
    };
    found.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.to_ascii_lowercase().cmp(&b.1.to_ascii_lowercase()))
    });
    let mut result: Vec<String> = Vec::with_capacity(found.len());
    for (_, name) in found {
        if !result.iter().any(|existing| existing.eq_ignore_ascii_case(&name)) {
            result.push(name);
        }
    }
    result
}
