use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicIsize, Ordering};
use windows::core::{s, w, PCSTR, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetDC, GetDeviceCaps, GetMonitorInfoW, MonitorFromPoint, ReleaseDC, HMONITOR, LOGPIXELSX,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowW, GetCursorPos, GetSystemMetrics, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, SetWindowPos, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE, SWP_NOSIZE,
    SWP_NOZORDER,
};

pub const BASE_INNER_SIZE: (f32, f32) = (1180.0, 760.0);
pub const BASE_MIN_INNER_SIZE: (f32, f32) = (860.0, 560.0);

const MDT_EFFECTIVE_DPI: i32 = 0;

type GetDpiForMonitorFn = unsafe extern "system" fn(HMONITOR, i32, *mut u32, *mut u32) -> i32;

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
    fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *const c_void;
    fn FreeLibrary(h_lib_module: *mut c_void) -> i32;
}

/// 根据活动显示器逻辑工作区计算初始窗口位置、推荐客户区尺寸及最小尺寸下限。
/// 返回 `(pos, inner_size, clamped_min_size)`。
pub fn compute_adaptive_viewport(
    work_logical: (f32, f32, f32, f32),
    base_size: (f32, f32),
    min_size: (f32, f32),
) -> ([f32; 2], [f32; 2], [f32; 2]) {
    let (work_x, work_y, raw_w, raw_h) = work_logical;
    let work_w = if raw_w.is_finite() {
        raw_w.max(1.0)
    } else {
        1280.0
    };
    let work_h = if raw_h.is_finite() {
        raw_h.max(1.0)
    } else {
        720.0
    };
    let base_w = base_size.0.max(1.0);
    let base_h = base_size.1.max(1.0);

    // 紧凑屏安全上限：为窗口标题栏、阴影边框和任务栏留出余量。
    let compact_max_w = (work_w * 0.92).max(1.0);
    let compact_max_h = if work_h > 40.0 {
        (work_h - 40.0) * 0.92
    } else {
        work_h * 0.92
    }
    .max(1.0);

    // 高分/充裕屏幕适度舒展，避免控制台在 2K/4K 屏上显得局促。
    let is_roomy = work_w >= 1600.0 && work_h >= 960.0;
    let (target_w, target_h) = if is_roomy {
        (
            (base_w * 1.05).round().min(work_w * 0.86),
            (base_h * 1.05).round().min(work_h * 0.86),
        )
    } else {
        (base_w, base_h)
    };

    let inner_w = target_w.min(compact_max_w).max(1.0).floor();
    let inner_h = target_h.min(compact_max_h).max(1.0).floor();

    let min_w = min_size.0.max(1.0).min(inner_w).floor();
    let min_h = min_size.1.max(1.0).min(inner_h).floor();

    let pos_x = work_x + (work_w - inner_w) * 0.5;
    let pos_y = work_y + (work_h - inner_h) * 0.5;

    ([pos_x, pos_y], [inner_w, inner_h], [min_w, min_h])
}

/// 探测光标所在活动显示器的 `(HMONITOR, rcWork)`；失败时回退主屏工作区。
fn active_monitor_work_area() -> (Option<HMONITOR>, RECT) {
    let mut pt = POINT::default();
    let has_cursor = unsafe { GetCursorPos(&mut pt).is_ok() };
    let monitor = if has_cursor {
        unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) }
    } else {
        unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) }
    };

    if !monitor.is_invalid() {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(monitor, &mut info).as_bool() }
            && info.rcWork.right > info.rcWork.left
            && info.rcWork.bottom > info.rcWork.top
        {
            return (Some(monitor), info.rcWork);
        }
    }

    let primary = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    if !primary.is_invalid() {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(primary, &mut info).as_bool() }
            && info.rcWork.right > info.rcWork.left
            && info.rcWork.bottom > info.rcWork.top
        {
            return (Some(primary), info.rcWork);
        }
    }

    let w_px = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1280);
    let h_px = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(720);
    (
        None,
        RECT {
            left: 0,
            top: 0,
            right: w_px,
            bottom: h_px,
        },
    )
}

fn query_dpi_via_shcore(monitor: HMONITOR) -> Option<u32> {
    let dll = w!("shcore.dll");
    let mut loaded_here = false;
    let mut hmod = unsafe { GetModuleHandleW(dll.as_ptr()) };
    if hmod.is_null() {
        hmod = unsafe { LoadLibraryW(dll.as_ptr()) };
        if hmod.is_null() {
            return None;
        }
        loaded_here = true;
    }

    let proc_name: PCSTR = s!("GetDpiForMonitor");
    let proc_addr = unsafe { GetProcAddress(hmod, proc_name.as_ptr()) };
    let dpi = if !proc_addr.is_null() {
        let func: GetDpiForMonitorFn = unsafe { std::mem::transmute(proc_addr) };
        let mut dpi_x: u32 = 0;
        let mut dpi_y: u32 = 0;
        let hr = unsafe { func(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
        if hr == 0 && dpi_x > 0 {
            Some(dpi_x)
        } else {
            None
        }
    } else {
        None
    };

    if loaded_here {
        unsafe {
            let _ = FreeLibrary(hmod);
        }
    }
    dpi
}

fn query_dpi_via_dc() -> Option<u32> {
    let hdc = unsafe { GetDC(None) };
    if hdc.is_invalid() {
        return None;
    }
    let dpi_x = unsafe { GetDeviceCaps(hdc, LOGPIXELSX) };
    unsafe {
        let _ = ReleaseDC(None, hdc);
    }
    if dpi_x > 0 {
        Some(dpi_x as u32)
    } else {
        None
    }
}

fn monitor_dpi_scale(monitor: Option<HMONITOR>) -> f32 {
    let dpi = monitor
        .and_then(query_dpi_via_shcore)
        .or_else(query_dpi_via_dc)
        .unwrap_or(96);
    ((dpi as f32) / 96.0).clamp(1.0, 3.0)
}

/// 基于当前活动显示器工作区与 DPI 缩放计算启动 viewport 参数。
pub fn initial_viewport_layout() -> ([f32; 2], [f32; 2], [f32; 2]) {
    let (monitor, rc) = active_monitor_work_area();
    let scale = monitor_dpi_scale(monitor);
    let work_logical = (
        rc.left as f32 / scale,
        rc.top as f32 / scale,
        (rc.right - rc.left) as f32 / scale,
        (rc.bottom - rc.top) as f32 / scale,
    );
    compute_adaptive_viewport(work_logical, BASE_INNER_SIZE, BASE_MIN_INNER_SIZE)
}

struct WindowSearchCtx<'a> {
    target_pid: u32,
    target_title: &'a str,
    found: HWND,
}

unsafe extern "system" fn enum_own_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam.0 as *mut WindowSearchCtx<'_>) };
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid != ctx.target_pid {
        return BOOL(1);
    }
    let mut buf = [0u16; 256];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if len > 0 {
        let title = String::from_utf16_lossy(&buf[..len as usize]);
        if title == ctx.target_title {
            ctx.found = hwnd;
            return BOOL(0);
        }
    }
    BOOL(1)
}

/// 按当前进程 PID 与标题精确查找本进程顶层窗口（避免误匹配其他同名窗口）。
pub fn find_own_window_by_title(title: &str) -> Option<HWND> {
    let current_pid = unsafe { GetCurrentProcessId() };
    let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    if let Ok(hwnd) = unsafe { FindWindowW(PCWSTR::null(), PCWSTR(title_wide.as_ptr())) } {
        if !hwnd.is_invalid() {
            let mut pid: u32 = 0;
            unsafe {
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
            }
            if pid == current_pid {
                return Some(hwnd);
            }
        }
    }

    let mut ctx = WindowSearchCtx {
        target_pid: current_pid,
        target_title: title,
        found: HWND::default(),
    };
    let _ = unsafe {
        EnumWindows(
            Some(enum_own_window_proc),
            LPARAM(&mut ctx as *mut WindowSearchCtx<'_> as isize),
        )
    };
    if !ctx.found.is_invalid() {
        Some(ctx.found)
    } else {
        None
    }
}

/// 首帧外框物理像素精确居中校准：使用 `GetWindowRect` 抵消标题栏与边框带来的偏移。
/// 仅在真实找到窗口、读取矩形并完成 `SetWindowPos` 后返回 `true`。
pub fn center_window_once(hwnd_atomic: &AtomicIsize, title: &str) -> bool {
    let mut raw = hwnd_atomic.load(Ordering::Acquire);
    if raw == 0 {
        let Some(hwnd) = find_own_window_by_title(title) else {
            return false;
        };
        raw = hwnd.0 as isize;
        hwnd_atomic.store(raw, Ordering::Release);
    }
    if raw == 0 {
        return false;
    }

    let hwnd = HWND(raw as *mut c_void);
    let mut win_rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut win_rect) }.is_err() {
        return false;
    }
    let win_w = win_rect.right - win_rect.left;
    let win_h = win_rect.bottom - win_rect.top;
    if win_w <= 0 || win_h <= 0 {
        return false;
    }

    let (_, work) = active_monitor_work_area();
    let work_w = work.right - work.left;
    let work_h = work.bottom - work.top;
    let target_x = work.left + ((work_w - win_w) / 2).max(0);
    let target_y = work.top + ((work_h - win_h) / 2).max(0);

    unsafe {
        SetWindowPos(
            hwnd,
            None,
            target_x,
            target_y,
            0,
            0,
            SWP_NOZORDER | SWP_NOSIZE | SWP_NOACTIVATE,
        )
        .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_centered(work: (f32, f32, f32, f32), pos: [f32; 2], inner: [f32; 2]) {
        let work_cx = work.0 + work.2 * 0.5;
        let work_cy = work.1 + work.3 * 0.5;
        let win_cx = pos[0] + inner[0] * 0.5;
        let win_cy = pos[1] + inner[1] * 0.5;
        assert!(
            (win_cx - work_cx).abs() < 0.01 && (win_cy - work_cy).abs() < 0.01,
            "not centered: work=({work_cx},{work_cy}), win=({win_cx},{win_cy})"
        );
    }

    #[test]
    fn adaptive_viewport_2560x1440_expands_comfortably() {
        let work = (0.0, 0.0, 2560.0, 1440.0);
        let (pos, inner, min_inner) =
            compute_adaptive_viewport(work, BASE_INNER_SIZE, BASE_MIN_INNER_SIZE);

        assert_eq!(inner, [1239.0, 798.0]);
        assert_eq!(min_inner, [860.0, 560.0]);
        assert!(inner[0] <= work.2 * 0.86 && inner[1] <= work.3 * 0.86);
        assert_centered(work, pos, inner);
    }

    #[test]
    fn adaptive_viewport_1080p_150pct_shrinks_within_work_area() {
        let work = (0.0, 0.0, 1280.0, 680.0);
        let (pos, inner, min_inner) =
            compute_adaptive_viewport(work, BASE_INNER_SIZE, BASE_MIN_INNER_SIZE);

        assert!(inner[0] <= work.2 * 0.92);
        assert!(inner[1] <= (work.3 - 40.0) * 0.92);
        assert_eq!(inner, [1177.0, 588.0]);
        assert_eq!(min_inner, [860.0, 560.0]);
        assert!(min_inner[0] <= inner[0] && min_inner[1] <= inner[1]);
        assert_centered(work, pos, inner);
    }

    #[test]
    fn adaptive_viewport_1366x768_fits_without_overflow() {
        let work = (0.0, 0.0, 1366.0, 768.0);
        let (pos, inner, min_inner) =
            compute_adaptive_viewport(work, BASE_INNER_SIZE, BASE_MIN_INNER_SIZE);

        assert!(inner[0] <= work.2 * 0.92);
        assert!(inner[1] <= (work.3 - 40.0) * 0.92);
        assert_eq!(inner, [1180.0, 669.0]);
        assert_eq!(min_inner, [860.0, 560.0]);
        assert!(min_inner[0] <= inner[0] && min_inner[1] <= inner[1]);
        assert_centered(work, pos, inner);
    }

    #[test]
    fn adaptive_viewport_negative_secondary_monitor_centers_correctly() {
        let work = (-1920.0, -120.0, 1920.0, 1040.0);
        let (pos, inner, min_inner) =
            compute_adaptive_viewport(work, BASE_INNER_SIZE, BASE_MIN_INNER_SIZE);

        assert_eq!(inner, [1239.0, 798.0]);
        assert_eq!(min_inner, [860.0, 560.0]);
        assert!(pos[0] >= work.0 && pos[0] + inner[0] <= work.0 + work.2);
        assert!(pos[1] >= work.1 && pos[1] + inner[1] <= work.1 + work.3);
        assert_centered(work, pos, inner);
    }

    #[test]
    fn adaptive_viewport_clamps_min_size_on_tiny_screen() {
        let work = (0.0, 0.0, 600.0, 460.0);
        let (pos, inner, min_inner) =
            compute_adaptive_viewport(work, BASE_INNER_SIZE, BASE_MIN_INNER_SIZE);

        assert_eq!(inner, [552.0, 386.0]);
        assert_eq!(min_inner, [552.0, 386.0]);
        assert!(min_inner[0] <= inner[0] && min_inner[1] <= inner[1]);
        assert_centered(work, pos, inner);
    }
}
