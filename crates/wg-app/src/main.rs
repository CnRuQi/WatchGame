#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod daemon;
mod ipc_server;
mod selftest;
mod tray;
mod ui;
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
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND};

const SINGLE_INSTANCE_MUTEX: &str = r"Local\WatchGame_SingleInstance_v1";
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
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == flag {
            return iter.next().cloned();
        }
    }
    None
}

fn wait_for_pid_exit(pid: u32, max_wait: Duration) {
    let Ok(handle) = open_process_wait_handle(pid) else {
        return;
    };
    let start = Instant::now();
    let timeout_ms = max_wait.as_millis().min(10_000) as u32;
    let rc = unsafe { WaitForSingleObject(handle.as_win32(), timeout_ms) };
    if rc == WAIT_OBJECT_0 {
        tracing::info!(pid, elapsed_ms = start.elapsed().as_millis(), "previous instance exited");
    }
}

fn run_ui_process(daemon_pid: Option<u32>, init_log: bool) {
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
        Box::new(move |cc| Ok(Box::new(ui::WatchGameApp::new(cc, daemon_pid)))),
    ) {
        tracing::error!(error = %err, "eframe UI exited with error");
        show_error_dialog(ERROR_DIALOG_TITLE, &format!("主界面启动或运行失败:\n{err}"));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if let Some(mode) = parse_flag_value(&args, "--selftest") {
        ensure_selftest_console();
        let _log_guard = wg_core::init_logging("selftest");
        let iterations = parse_flag_value(&args, "--iterations")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(50);
        let code = selftest::run_selftest(&mode, iterations);
        std::process::exit(code);
    }

    install_panic_hook();

    if args.iter().any(|a| a == "--ui") {
        let daemon_pid = parse_flag_value(&args, "--daemon-pid").and_then(|v| v.parse::<u32>().ok());
        run_ui_process(daemon_pid, true);
        return;
    }

    let _log_guard = wg_core::init_logging("daemon");
    if let Some(wait_pid) =
        parse_flag_value(&args, "--wait-exit-pid").and_then(|v| v.parse::<u32>().ok())
    {
        wait_for_pid_exit(wait_pid, Duration::from_secs(5));
    }

    let start_minimized = args.iter().any(|a| a == "--minimized");
    let _guard = match SingleInstanceGuard::acquire(SINGLE_INSTANCE_MUTEX) {
        Ok(Some(guard)) => guard,
        Ok(None) => {
            if !start_minimized {
                if let Err(err) = ipc_server::send_request(&IpcRequest::ShowUi, 1500) {
                    tracing::warn!(error = %err, "failed to forward ShowUi to existing daemon instance");
                }
            }
            return;
        }
        Err(err) => {
            tracing::error!(error = %err, "failed to acquire single-instance mutex");
            if !start_minimized {
                show_error_dialog(ERROR_DIALOG_TITLE, &format!("创建单实例互斥锁失败:\n{err}"));
            }
            std::process::exit(1);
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
        run_ui_process(None, false);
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
