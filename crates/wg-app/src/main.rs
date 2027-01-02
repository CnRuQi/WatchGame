#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod cache_cleanup;
mod daemon;
mod ipc_server;
mod selftest;
mod tray;
mod ui;
mod weather;
mod window_layout;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use wg_core::handle::{open_process_wait_handle, SingleInstanceGuard};
use wg_core::ipc::IpcRequest;
use windows::core::PCWSTR;
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::System::Console::{
    AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
};
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND};

fn single_instance_mutex_name() -> String {
    format!(r"Local\WatchGame_SingleInstance_v1{}", wg_core::ipc::instance_suffix())
}
pub(crate) const ERROR_DIALOG_TITLE: &str = "WatchGame 启动错误";
static PANIC_DIALOG_SHOWN: AtomicBool = AtomicBool::new(false);

fn to_wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(crate) fn show_error_dialog(title: &str, message: &str) {
    let title_w = to_wide_null(title);
    let msg_w = to_wide_null(message);
    unsafe {
        let _ = MessageBoxW(
            None,
            PCWSTR(msg_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        );
    }
}

fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if PANIC_DIALOG_SHOWN.swap(true, Ordering::AcqRel) {
            return;
        }
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "未知 panic 信息".to_string()
        };
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_string());
        let detail = format!("程序发生未预期错误 ({location}):\n{payload}");

        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            tracing::error!(location = %location, panic = %payload, "WatchGame panicked");
            default_hook(info);
        }));
        show_error_dialog(ERROR_DIALOG_TITLE, &detail);
    }));
}

fn ensure_selftest_console() {
    let stdout = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    let needs_attach = match stdout {
        Ok(h) => h.is_invalid() || h.0.is_null(),
        Err(_) => true,
    };
    if needs_attach {
        let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
}

fn parse_flag_value(args: &[String], flag: &str) -> Option<String> {
    let prefix = format!("{flag}=");
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == flag {
            return iter.next().cloned();
        }
        if let Some(rest) = arg.strip_prefix(&prefix) {
            return Some(rest.to_string());
        }
    }
    None
}

fn parse_startup_delay_secs(args: &[String]) -> u32 {
    parse_flag_value(args, "--startup-delay")
        .and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or(0)
        .min(300)
}

fn sleep_startup_delay(secs: u32) {
    let total = secs.min(300);
    if total == 0 {
        return;
    }
    for _ in 0..(total * 4) {
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn parse_selftest_out_dir(args: &[String]) -> Option<String> {
    if let Some(dir) = parse_flag_value(args, "--out-dir") {
        return Some(dir);
    }
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--selftest" {
            let _mode = iter.next()?;
            if let Some(next) = iter.next() {
                if !next.starts_with("--") {
                    return Some(next.clone());
                }
            }
            return None;
        }
    }
    None
}

fn wait_for_pid_exit(pid: u32, max_wait: Duration) {
    let start = Instant::now();
    match open_process_wait_handle(pid) {
        Ok(handle) => {
            let timeout_ms = max_wait.as_millis().min(30_000) as u32;
            tracing::info!(pid, timeout_ms, "waiting for previous instance process to exit");
            let rc = unsafe { WaitForSingleObject(handle.as_win32(), timeout_ms) };
            tracing::info!(pid, signaled = rc == WAIT_OBJECT_0, elapsed_ms = start.elapsed().as_millis(), "wait for previous instance finished");
        }
        Err(err) => {
            // Process may already have exited; record it and continue to mutex acquisition (which is
            // retried below rather than silently aborting the restart).
            tracing::info!(pid, error = %err, "previous instance process handle not openable (already exited?)");
        }
    }
}

fn run_ui_process(daemon_pid: Option<u32>, init_log: bool, initial_tab: Option<ui::Tab>, shot: Option<ui::ShotConfig>) {
    let _log_guard = if init_log {
        Some(wg_core::init_logging("ui"))
    } else {
        None
    };
    let (rgba, width, height) = tray::load_window_icon_rgba();
    let icon = eframe::egui::IconData {
        rgba,
        width,
        height,
    };

    let (pos, inner, min_inner) = window_layout::initial_viewport_layout();
    let viewport = eframe::egui::ViewportBuilder::default()
        .with_title(ui::WINDOW_TITLE)
        .with_position(pos)
        .with_inner_size(inner)
        .with_min_inner_size(min_inner)
        .with_icon(Arc::new(icon))
        .with_visible(true);

    let native_options = eframe::NativeOptions {
        viewport,
        persist_window: false,
        ..Default::default()
    };

    if let Err(err) = eframe::run_native(
        ui::WINDOW_TITLE,
        native_options,
        Box::new(move |cc| Ok(Box::new(ui::WatchGameApp::new(cc, daemon_pid, initial_tab, shot)))),
    ) {
        tracing::error!(error = %err, "eframe UI exited with error");
        show_error_dialog(ERROR_DIALOG_TITLE, &format!("主界面启动或运行失败:\n{err}"));
    }
}

fn main() {
    // Declare Per-Monitor DPI Awareness v2 before creating any window or calling eframe.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    // Initialize namespace suffix from CLI early (environment variables do NOT survive `runas`).
    if let Some(sfx) = parse_flag_value(&args, "--instance-suffix") {
        wg_core::init_instance_suffix(&sfx);
    }

    if let Some(mode) = parse_flag_value(&args, "--selftest") {
        ensure_selftest_console();
        let _log_guard = wg_core::init_logging("selftest");
        let iterations = parse_flag_value(&args, "--iterations")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(50);
        let out_dir = parse_selftest_out_dir(&args);
        let code = selftest::run_selftest(&mode, iterations, out_dir.as_deref());
        std::process::exit(code);
    }

    install_panic_hook();

    if args.iter().any(|a| a == "--ui") {
        let daemon_pid = parse_flag_value(&args, "--daemon-pid").and_then(|v| v.parse::<u32>().ok());
        let initial_tab = parse_flag_value(&args, "--tab").and_then(|t| {
            if t.eq_ignore_ascii_case("overlay") {
                Some(ui::Tab::HudStudio)
            } else if t.eq_ignore_ascii_case("history") {
                Some(ui::Tab::History)
            } else {
                None
            }
        });
        let shot = parse_flag_value(&args, "--shot-dir").map(|d| ui::ShotConfig {
            dir: std::path::PathBuf::from(d),
            dark: !args.iter().any(|a| a == "--shot-no-dark"),
            settle_ms: parse_flag_value(&args, "--shot-settle-ms").and_then(|v| v.parse::<u64>().ok()).unwrap_or(900),
        });
        run_ui_process(daemon_pid, true, initial_tab, shot);
        return;
    }

    let startup_delay = parse_startup_delay_secs(&args);
    if startup_delay > 0 {
        sleep_startup_delay(startup_delay);
    }

    let _log_guard = wg_core::init_logging("daemon");
    if let Some(wait_pid) =
        parse_flag_value(&args, "--wait-exit-pid").and_then(|v| v.parse::<u32>().ok())
    {
        wait_for_pid_exit(wait_pid, Duration::from_secs(5));
    }

    let is_handoff_restart = parse_flag_value(&args, "--wait-exit-pid").is_some();
    if let Some(wait_pid) =
        parse_flag_value(&args, "--wait-exit-pid").and_then(|v| v.parse::<u32>().ok())
    {
        wait_for_pid_exit(wait_pid, Duration::from_secs(15));
    }

    let start_minimized = args.iter().any(|a| a == "--minimized");
    let mutex_name = single_instance_mutex_name();
    // Handoff restarts retry mutex acquisition for up to 12s to absorb old-process teardown races
    // (previously a single `Ok(None)` silently exited the newly elevated daemon).
    let acquire_deadline = if is_handoff_restart {
        Instant::now() + Duration::from_secs(12)
    } else {
        Instant::now()
    };
    let _guard = loop {
        match SingleInstanceGuard::acquire(&mutex_name) {
            Ok(Some(guard)) => {
                if is_handoff_restart {
                    tracing::info!("acquired single-instance mutex after restart handoff");
                }
                break guard;
            }
            Ok(None) => {
                if Instant::now() < acquire_deadline {
                    std::thread::sleep(Duration::from_millis(120));
                    continue;
                }
                tracing::warn!("single-instance mutex still owned by another live instance; forwarding ShowUi");
                if !start_minimized {
                    let _ = ipc_server::send_request(&IpcRequest::ShowUi, 1500);
                }
                return;
            }
            Err(err) => {
                if err.raw_os_error() == Some(5) && Instant::now() < acquire_deadline {
                    std::thread::sleep(Duration::from_millis(120));
                    continue;
                }
                if err.raw_os_error() == Some(5) {
                    let _ = ipc_server::send_request(&IpcRequest::ShowUi, 1500);
                } else if !start_minimized {
                    show_error_dialog(ERROR_DIALOG_TITLE, &format!("创建单实例互斥锁失败:\n{err}"));
                }
                std::process::exit(1);
            }
        }
    };

    if !start_minimized && wg_core::handle::is_low_integrity_process() {
        tracing::info!(
            "Low Mandatory Level detected; starting embedded single-process foreground mode"
        );
        let embedded = match daemon::start_embedded_daemon() {
            Ok(d) => d,
            Err(code) => {
                tracing::error!(exit_code = code, "embedded daemon failed to start");
                show_error_dialog(
                    ERROR_DIALOG_TITLE,
                    &format!(
                        "低完整性单进程模式初始化失败 (code={code})。\n请检查 WatchGame 日志目录中的诊断信息。"
                    ),
                );
                std::process::exit(code);
            }
        };
        run_ui_process(None, false, None, None);
        embedded.shutdown();
        return;
    }

    let code = daemon::run_daemon(start_minimized);
    if code != 0 {
        tracing::error!(exit_code = code, "daemon exited with non-zero code");
        if !start_minimized {
            show_error_dialog(
                ERROR_DIALOG_TITLE,
                &format!("后台守护进程异常退出 (code={code})。\n请检查 WatchGame 日志目录中的诊断信息。"),
            );
        }
        std::process::exit(code);
    }
}
