pub const UWP_FRAME_CLASS: &str = "ApplicationFrameWindow";
pub const UWP_CORE_CLASS: &str = "Windows.UI.Core.CoreWindow";

const SHELL_OR_DESKTOP_CLASSES: &[&str] = &[
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "MultitaskingViewFrame",
    "ForegroundStaging",
    "NotifyIconOverflowWindow",
];

/// Return `true` when `class` identifies a Windows desktop or shell chrome window.
///
/// Note: `Windows.UI.Core.CoreWindow` is intentionally excluded because UWP games also use it;
/// callers must filter shell hosts by process name when checking CoreWindow instances.
pub fn is_shell_or_desktop_class(class: &str) -> bool {
    let trimmed = class.trim();
    SHELL_OR_DESKTOP_CLASSES
        .iter()
        .any(|c| c.eq_ignore_ascii_case(trimmed))
}

/// Resolve the true presenting process ID from a top-level frame and its child windows.
///
/// For UWP host frames (`ApplicationFrameWindow`), returns the PID of the first child window
/// whose class is `Windows.UI.Core.CoreWindow` and whose PID is non-zero and distinct from
/// `frame_owner_pid`. Otherwise returns `frame_owner_pid`.
pub fn presenting_process_from_children(
    frame_owner_pid: u32,
    frame_class: &str,
    children: &[(u32, &str)],
) -> u32 {
    if frame_class.trim().eq_ignore_ascii_case(UWP_FRAME_CLASS) {
        for &(child_pid, child_class) in children {
            if child_pid != 0
                && child_pid != frame_owner_pid
                && child_class.trim().eq_ignore_ascii_case(UWP_CORE_CLASS)
            {
                return child_pid;
            }
        }
    }
    frame_owner_pid
}
