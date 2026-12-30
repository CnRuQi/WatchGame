use std::fs;
use std::io::Cursor;
use std::str::FromStr;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use wg_core::config::{
    candidate_data_dirs_from, probe_dir_writable, resolve_default_data_dir_from,
    resolve_portable_data_dir_from, select_writable_data_dir,
};
use wg_core::logging::{
    try_build_rolling_appender, try_build_rolling_appender_with_fallback,
};
use wg_core::{
    current_process_handle_count, decode_line, encode_line, init_logging,
    is_current_process_elevated, is_low_integrity_process, is_portable_mode_from,
    open_process_query_limited, open_process_wait_handle, read_message, write_message,
    ActiveSessionInfo, AnchorPosition, AppConfig, CancelSignal, ExportFormat, GameDetectionConfig,
    HighResTimer, IpcRequest, IpcResponse, JobObjectGuard, MetricsSnapshot, OverlayPreset,
    OwnedWinHandle, ProcessClassification, ProxyMode, RenderApi, SessionDetail, SessionEndReason,
    SessionSummary, SingleInstanceGuard, StorageStats, ThemeMode, UpdateConfig, UpdateInfo,
    UpdateStateSnapshot, UpdateStatus, APP_VERSION, GITHUB_REPO,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

fn unique_tag() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{}_{}", std::process::id(), nanos)
}

#[test]
fn owned_win_handle_rejects_invalid_values() {
    assert!(OwnedWinHandle::from_win32(HANDLE(std::ptr::null_mut())).is_err());
    assert!(OwnedWinHandle::from_win32(INVALID_HANDLE_VALUE).is_err());
}

#[test]
fn owned_win_handle_zero_leak_vs_intentional_leak() {
    let pid = std::process::id();
    const ITERS: usize = 64;

    // Warm up handle count queries before taking baseline.
    let _ = current_process_handle_count();
    let owned_before = current_process_handle_count();
    assert!(owned_before > 0);

    for _ in 0..ITERS {
        let h = open_process_query_limited(pid).expect("open self query handle");
        assert_ne!(h.raw_value(), 0);
        let cloned = h.try_clone().expect("clone handle");
        assert_ne!(cloned.raw_value(), 0);
        drop(cloned);
        drop(h);
    }

    let owned_after = current_process_handle_count();
    let owned_delta = owned_after as i64 - owned_before as i64;
    println!("OwnedWinHandle ({ITERS} iters): before={owned_before}, after={owned_after}, delta={owned_delta}");
    assert!(
        owned_delta <= 4,
        "OwnedWinHandle leaked handles: before={owned_before}, after={owned_after}, delta={owned_delta}"
    );

    // Wait handle helper also closes cleanly.
    let wait_h = open_process_wait_handle(pid).expect("open self wait handle");
    assert_ne!(wait_h.raw_value(), 0);
    drop(wait_h);

    // Control test: intentionally retain raw handles without OwnedWinHandle.
    let leak_before = current_process_handle_count();
    let mut leaked: Vec<HANDLE> = Vec::with_capacity(ITERS);
    for _ in 0..ITERS {
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
            .expect("raw OpenProcess");
        leaked.push(raw);
    }
    let leak_during = current_process_handle_count();
    let leak_delta = leak_during as i64 - leak_before as i64;

    // Clean up control handles immediately so the test process does not remain polluted.
    for raw in leaked {
        let _ = unsafe { CloseHandle(raw) };
    }
    let leak_after_cleanup = current_process_handle_count();
    println!(
        "Control leak ({ITERS} iters): before={leak_before}, during={leak_during}, delta={leak_delta}, after_cleanup={leak_after_cleanup}"
    );

    assert!(
        leak_delta >= (ITERS as i64 - 8),
        "Control leak test did not grow handle count as expected: before={leak_before}, during={leak_during}"
    );
    assert!(
        (leak_after_cleanup as i64 - leak_before as i64) <= 4,
        "Control cleanup did not restore handle count: before={leak_before}, after={leak_after_cleanup}"
    );
}

#[test]
fn job_object_and_single_instance_guard_work() {
    let job = JobObjectGuard::new().expect("create job object");
    assert!(!job.as_win32().0.is_null());

    let mutex_name = format!(r"Local\WatchGame_TestMutex_{}", unique_tag());
    let first = SingleInstanceGuard::acquire(&mutex_name).expect("first acquire");
    assert!(first.is_some(), "first mutex acquire must succeed");

    let second = SingleInstanceGuard::acquire(&mutex_name).expect("second acquire");
    assert!(second.is_none(), "second mutex acquire must return None");

    drop(first);
    let third = SingleInstanceGuard::acquire(&mutex_name).expect("third acquire after drop");
    assert!(third.is_some(), "mutex must be re-acquirable after drop");
}

#[test]
fn elevation_query_does_not_panic() {
    let _elevated = is_current_process_elevated();
}

#[test]
fn integrity_level_query_returns_false_in_medium_il() {
    assert!(!is_low_integrity_process());
}

#[test]
fn high_res_timer_sleep_and_cancel_wakeup() {
    let timer = HighResTimer::new().expect("create high-res timer");
    let start = Instant::now();
    timer
        .sleep_duration(Duration::from_millis(12))
        .expect("sleep duration");
    assert!(
        start.elapsed() >= Duration::from_millis(6),
        "timer returned too early: {:?}",
        start.elapsed()
    );

    let cancel = CancelSignal::new().expect("create cancel signal");
    let cancel_clone = cancel.clone();
    let t0 = Instant::now();
    let waiter = thread::spawn(move || timer.sleep_or_cancel(Duration::from_secs(5), &cancel_clone));
    thread::sleep(Duration::from_millis(25));
    cancel.cancel();
    let cancelled = waiter.join().expect("join timer thread").expect("timer ok");
    assert!(cancelled, "sleep_or_cancel must report cancelled");
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "sleep_or_cancel took too long to wake: {:?}",
        t0.elapsed()
    );
}

#[test]
fn cancel_signal_timeout_cancel_and_reset() {
    let signal = CancelSignal::new().expect("create cancel signal");
    assert!(!signal.is_cancelled());
    assert!(!signal.wait_timeout(Duration::from_millis(15)));

    let s2 = signal.clone();
    let handle = thread::spawn(move || {
        let start = Instant::now();
        let woke = s2.wait_timeout(Duration::from_secs(5));
        (woke, start.elapsed())
    });

    thread::sleep(Duration::from_millis(20));
    signal.cancel();
    let (woke, elapsed) = handle.join().expect("join waiter");
    assert!(woke);
    assert!(elapsed < Duration::from_secs(1));
    assert!(signal.is_cancelled());

    signal.reset();
    assert!(!signal.is_cancelled());
    assert!(!signal.wait_timeout(Duration::from_millis(10)));
}

#[test]
fn app_config_toml_round_trip_and_sanitize() {
    let temp_dir = std::env::temp_dir().join(format!("wg_core_cfg_{}", unique_tag()));
    let cfg_path = temp_dir.join("nested").join("config.toml");

    // Missing file returns default.
    let missing = AppConfig::load_from(&cfg_path).expect("load missing config");
    assert_eq!(missing, AppConfig::default());

    let mut cfg = AppConfig::default();
    cfg.general.sample_interval_ms = 500;
    cfg.general.slow_sensor_interval_secs = 20;
    cfg.general.idle_sleep_enabled = false;
    cfg.overlay.anchor = AnchorPosition::BottomRight;
    cfg.overlay.preset = OverlayPreset::MultiCoreDetailed;
    cfg.overlay.scale = 1.25;
    cfg.overlay.bg_opacity = 0.65;
    cfg.overlay.exclude_from_capture = true;
    cfg.overlay.items.cpu_pe_cores = true;
    cfg.game_detection
        .custom_game_paths
        .push(r"D:\Games\MyCustomGame\game.exe".to_string());

    cfg.save_to(&cfg_path).expect("save config atomically");
    let loaded = AppConfig::load_from(&cfg_path).expect("reload config");
    assert_eq!(loaded, cfg);

    // Partial TOML fills missing fields with defaults and clamps invalid ranges.
    let partial_path = temp_dir.join("partial.toml");
    fs::write(
        &partial_path,
        "[general]\nsample_interval_ms = 10\n[overlay]\nscale = 99.0\nbg_opacity = -2.0\n",
    )
    .expect("write partial toml");
    let partial = AppConfig::load_from(&partial_path).expect("load partial config");
    assert_eq!(partial.general.sample_interval_ms, 250);
    assert!((partial.overlay.scale - 3.0).abs() < f32::EPSILON);
    assert!((partial.overlay.bg_opacity - 0.0).abs() < f32::EPSILON);
    assert!(partial.overlay.enabled);
    assert!(!partial.game_detection.allow_heuristic_dxgi_fullscreen);

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn game_detection_classification_and_virtual_adapters() {
    let mut cfg = GameDetectionConfig::default();
    cfg.custom_game_paths
        .push(r"E:\Steam\steamapps\common\IndieTitle\IndieTitle.exe".to_string());

    // Exact whitelist match (case-insensitive).
    assert_eq!(
        cfg.classify_process("StarRail.exe", Some(r"D:\Games\Star Rail\StarRail.exe")),
        ProcessClassification::WhitelistedGame
    );
    assert_eq!(
        cfg.classify_process("starrail.exe", None),
        ProcessClassification::WhitelistedGame
    );
    assert_eq!(
        cfg.classify_process(
            "b1-win64-shipping.exe",
            Some(r"G:\BlackMyth\b1\Binaries\Win64\b1-Win64-Shipping.exe")
        ),
        ProcessClassification::WhitelistedGame
    );
    assert!(cfg.classify_process("cs2.exe", None).is_game());

    // Custom path exact match with slash normalization.
    assert_eq!(
        cfg.classify_process(
            "IndieTitle.exe",
            Some("e:/steam/steamapps/common/indietitle/indietitle.exe")
        ),
        ProcessClassification::CustomGame
    );

    // Non-substring safety check.
    assert_eq!(
        cfg.classify_process("MyStarRail.exe", None),
        ProcessClassification::Unknown
    );
    assert_eq!(
        cfg.classify_process("cs2_launcher.exe", None),
        ProcessClassification::Unknown
    );

    // Blacklist & self-exclusion.
    for blocked in [
        "WatchGame.exe",
        "watchgame.exe",
        "GamePPLite.exe",
        "scrshot.exe",
        "DeepSeek Harness.exe",
        "electron.exe",
        "Code.exe",
        "chrome.exe",
        "msedge.exe",
        "explorer.exe",
        "dwm.exe",
    ] {
        assert_eq!(
            cfg.classify_process(blocked, None),
            ProcessClassification::Blacklisted,
            "{blocked} must be blacklisted"
        );
    }

    // Blacklist takes precedence over custom paths.
    cfg.custom_game_paths
        .push(r"C:\Apps\WatchGame.exe".to_string());
    assert_eq!(
        cfg.classify_process("WatchGame.exe", Some(r"C:\Apps\WatchGame.exe")),
        ProcessClassification::Blacklisted
    );

    // Virtual adapter filtering.
    assert!(cfg.is_virtual_adapter_name("GameViewer Virtual Display Adapter"));
    assert!(cfg.is_virtual_adapter_name("MuMu Virtual Display"));
    assert!(cfg.is_virtual_adapter_name("Zako Virtual Display"));
    assert!(cfg.is_virtual_adapter_name("Microsoft Basic Render Driver"));
    assert!(cfg.is_virtual_adapter_name("Parsec Virtual Display Adapter"));
    assert!(!cfg.is_virtual_adapter_name("NVIDIA GeForce RTX 3060 Laptop GPU"));
    assert!(!cfg.is_virtual_adapter_name("Intel(R) Iris(R) Xe Graphics"));
}

#[test]
fn enum_string_conversions() {
    for reason in [
        SessionEndReason::ProcessExited,
        SessionEndReason::UserStopped,
        SessionEndReason::AppShutdown,
        SessionEndReason::RecoveredAfterCrash,
    ] {
        let s = reason.as_str();
        assert_eq!(SessionEndReason::from_str(s).unwrap(), reason);
    }
    assert_eq!(
        RenderApi::from_str("D3D12").unwrap(),
        RenderApi::D3D12
    );
    assert_eq!(
        RenderApi::from_str("vulkan").unwrap(),
        RenderApi::Vulkan
    );
}

#[test]
fn ipc_ndjson_round_trip_all_variants() {
    let requests = vec![
        IpcRequest::Ping,
        IpcRequest::ShowUi,
        IpcRequest::Shutdown,
        IpcRequest::GetSnapshot,
        IpcRequest::GetConfig,
        IpcRequest::UpdateConfig(AppConfig::default()),
        IpcRequest::SetOverlayPreview(true),
        IpcRequest::SetOverlayVisible(false),
        IpcRequest::SetOverlayLocked(true),
        IpcRequest::ResetFpsLows,
        IpcRequest::SetProcessScanActive(true),
        IpcRequest::GetTopProcesses,
        IpcRequest::ListSessions { limit: 50 },
        IpcRequest::GetSessionDetail { session_id: 7 },
        IpcRequest::DeleteSession { session_id: 7 },
        IpcRequest::ExportSession {
            session_id: 7,
            format: ExportFormat::Csv,
            output_path: r"C:\tmp\session_7.csv".to_string(),
        },
        IpcRequest::StartMockSession {
            exe_name: "StarRail.exe".to_string(),
        },
        IpcRequest::StopMockSession,
        IpcRequest::GetStorageStats,
        IpcRequest::RequestElevateRestart,
        IpcRequest::CheckForUpdates,
        IpcRequest::GetUpdateState,
        IpcRequest::DownloadUpdate,
        IpcRequest::CancelUpdateDownload,
        IpcRequest::ApplyDownloadedUpdate,
    ];

    for req in requests {
        let line = encode_line(&req).expect("encode request");
        assert!(line.ends_with('\n'));
        assert_eq!(line.matches('\n').count(), 1, "must be single-line NDJSON");
        let decoded: IpcRequest = decode_line(&line).expect("decode request");
        assert_eq!(
            serde_json::to_value(&decoded).unwrap(),
            serde_json::to_value(&req).unwrap()
        );
    }

    let responses = vec![
        IpcResponse::Pong {
            pid: 1234,
            is_elevated: false,
            uptime_secs: 42,
        },
        IpcResponse::Ack,
        IpcResponse::Snapshot(MetricsSnapshot::default()),
        IpcResponse::Config(AppConfig::default()),
        IpcResponse::TopProcesses(vec![]),
        IpcResponse::Sessions(vec![SessionSummary::default()]),
        IpcResponse::SessionDetail(SessionDetail::default()),
        IpcResponse::Exported {
            output_path: "out.json".to_string(),
            byte_count: 1024,
        },
        IpcResponse::SessionStarted(ActiveSessionInfo::default()),
        IpcResponse::StorageStats(StorageStats::default()),
        IpcResponse::UpdateState(UpdateStateSnapshot {
            current_version: APP_VERSION.to_string(),
            is_portable: true,
            status: UpdateStatus::Available(UpdateInfo {
                version: "1.0.0".to_string(),
                tag_name: "v1.0.0".to_string(),
                title: "WatchGame v1.0.0".to_string(),
                has_update: true,
                ..Default::default()
            }),
        }),
        IpcResponse::Error("line1\nline2".to_string()),
    ];

    let mut wire = Vec::new();
    for resp in &responses {
        write_message(&mut wire, resp).expect("write response");
    }
    let mut cursor = Cursor::new(wire);
    for expected in &responses {
        let decoded: IpcResponse = read_message(&mut cursor)
            .expect("read response")
            .expect("expected message before EOF");
        assert_eq!(
            serde_json::to_value(&decoded).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
    }
    let eof: Option<IpcResponse> = read_message(&mut cursor).expect("read EOF");
    assert!(eof.is_none());

    assert!(decode_line::<IpcRequest>("   \n").is_err());
}

#[test]
fn init_logging_is_idempotent() {
    let _g1 = init_logging("test");
    let _g2 = init_logging("test");
    tracing::info!("logging test ok");
}

#[test]
fn data_dir_probe_and_fallback_work_without_global_cache_pollution() {
    let root = std::env::temp_dir().join(format!("wg_core_probe_{}", unique_tag()));
    fs::create_dir_all(&root).expect("create probe root");

    // Regular file standing in for an unwritable/invalid directory path.
    let blocking_file = root.join("not_a_dir");
    fs::write(&blocking_file, b"block").expect("create blocking file");
    assert!(!probe_dir_writable(&blocking_file));

    let local_low_fallback = root.join("local_low_dir");
    let temp_fallback = root.join("temp_dir");

    // Candidate ordering and deduplication.
    let ordered = candidate_data_dirs_from(
        Some(root.join("local")),
        Some(root.join("profile")),
        root.join("tmp"),
    );
    assert_eq!(
        ordered,
        vec![
            root.join("local").join("WatchGame"),
            root.join("profile")
                .join("AppData")
                .join("LocalLow")
                .join("WatchGame"),
            root.join("tmp").join("WatchGame"),
        ]
    );
    let dedup = candidate_data_dirs_from(
        Some(root.join("same")),
        None,
        root.join("same"),
    );
    assert_eq!(dedup, vec![root.join("same").join("WatchGame")]);

    // First candidate unwritable -> selects second writable candidate and leaves no probe file.
    let picked = select_writable_data_dir(&[
        blocking_file.clone(),
        local_low_fallback.clone(),
        temp_fallback.clone(),
    ]);
    assert_eq!(picked, local_low_fallback);
    assert!(probe_dir_writable(&local_low_fallback));
    let leftovers: Vec<_> = fs::read_dir(&local_low_fallback)
        .expect("read chosen dir")
        .collect();
    assert!(leftovers.is_empty(), "probe file must be cleaned up");

    // First two unwritable -> selects third candidate.
    let blocking_file_2 = root.join("not_a_dir_2");
    fs::write(&blocking_file_2, b"block2").expect("create second blocking file");
    let picked_third = select_writable_data_dir(&[
        blocking_file.clone(),
        blocking_file_2.clone(),
        temp_fallback.clone(),
    ]);
    assert_eq!(picked_third, temp_fallback);

    // All unwritable -> returns last candidate without panicking.
    let picked_last = select_writable_data_dir(&[blocking_file, blocking_file_2.clone()]);
    assert_eq!(picked_last, blocking_file_2);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn rolling_appender_handles_invalid_paths_without_panicking() {
    let root = std::env::temp_dir().join(format!("wg_core_log_{}", unique_tag()));
    fs::create_dir_all(&root).expect("create log test root");

    let blocking_file = root.join("file_not_dir");
    fs::write(&blocking_file, b"x").expect("create blocking file");

    // Single invalid directory returns Err instead of panicking.
    assert!(try_build_rolling_appender(&blocking_file, "watchgame-test.log").is_err());

    // All invalid candidates return None without panicking.
    assert!(
        try_build_rolling_appender_with_fallback(
            std::slice::from_ref(&blocking_file),
            "watchgame-test.log"
        )
        .is_none()
    );

    // Falls back cleanly to the first valid candidate directory.
    let fallback_dir = root.join("fallback_logs");
    let built = try_build_rolling_appender_with_fallback(
        &[blocking_file, fallback_dir.clone()],
        "watchgame-test.log",
    );
    let (appender, chosen_dir) = built.expect("should fall back to valid log dir");
    assert_eq!(chosen_dir, fallback_dir);
    drop(appender);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn version_constants_and_new_config_fields_backward_compatible() {
    assert_eq!(APP_VERSION, "1.0.0-beta");
    assert_eq!(GITHUB_REPO, "CnRuQi/WatchGame");

    let defaults = AppConfig::default();
    assert_eq!(defaults.general.theme_mode, ThemeMode::Auto);
    assert_eq!(defaults.update, UpdateConfig::default());
    assert!(!defaults.update.auto_check_on_startup);
    assert!(defaults.update.include_prerelease);
    assert_eq!(defaults.update.proxy_mode, ProxyMode::System);
    assert!(defaults.update.custom_proxy_url.is_empty());

    let root = std::env::temp_dir().join(format!("wg_core_compat_{}", unique_tag()));
    fs::create_dir_all(&root).expect("create compat root");
    let legacy_path = root.join("legacy.toml");
    // Simulate a pre-1.0.0-beta config lacking theme_mode and [update].
    fs::write(
        &legacy_path,
        "[general]\nsample_interval_ms = 500\nautostart = true\n",
    )
    .expect("write legacy toml");
    let loaded = AppConfig::load_from(&legacy_path).expect("load legacy toml");
    assert_eq!(loaded.general.sample_interval_ms, 500);
    assert!(loaded.general.autostart);
    assert_eq!(loaded.general.theme_mode, ThemeMode::Auto);
    assert_eq!(loaded.update.proxy_mode, ProxyMode::System);
    assert!(loaded.update.include_prerelease);

    let mut custom = loaded;
    custom.general.theme_mode = ThemeMode::Dark;
    custom.update.proxy_mode = ProxyMode::Custom;
    custom.update.custom_proxy_url = "  http://127.0.0.1:7890  ".to_string();
    custom.save_to(&legacy_path).expect("save updated config");
    let reloaded = AppConfig::load_from(&legacy_path).expect("reload updated config");
    assert_eq!(reloaded.general.theme_mode, ThemeMode::Dark);
    assert_eq!(reloaded.update.proxy_mode, ProxyMode::Custom);
    assert_eq!(reloaded.update.custom_proxy_url, "http://127.0.0.1:7890");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn portable_mode_detection_requires_flag_and_writable_data_dir() {
    let root = std::env::temp_dir().join(format!("wg_core_portable_{}", unique_tag()));
    let app_dir = root.join("app");
    let fallback_dir = root.join("fallback");
    fs::create_dir_all(&app_dir).expect("create app dir");
    fs::create_dir_all(&fallback_dir).expect("create fallback dir");

    // Without portable.flag -> falls back to candidate directory.
    assert!(!is_portable_mode_from(&app_dir));
    assert_eq!(resolve_portable_data_dir_from(&app_dir), None);
    assert_eq!(
        resolve_default_data_dir_from(&app_dir, std::slice::from_ref(&fallback_dir)),
        fallback_dir
    );

    // With portable.flag and writable data dir -> chooses app_dir/data.
    fs::write(app_dir.join("portable.flag"), b"").expect("create portable.flag");
    assert!(is_portable_mode_from(&app_dir));
    assert_eq!(
        resolve_portable_data_dir_from(&app_dir),
        Some(app_dir.join("data"))
    );
    assert_eq!(
        resolve_default_data_dir_from(&app_dir, std::slice::from_ref(&fallback_dir)),
        app_dir.join("data")
    );

    // With portable.flag but `data` blocked by a regular file -> gracefully falls back.
    let blocked_dir = root.join("blocked_app");
    fs::create_dir_all(&blocked_dir).expect("create blocked app dir");
    fs::write(blocked_dir.join("portable.flag"), b"").expect("create blocked portable.flag");
    fs::write(blocked_dir.join("data"), b"not a directory").expect("create blocking data file");
    assert!(!is_portable_mode_from(&blocked_dir));
    assert_eq!(
        resolve_default_data_dir_from(&blocked_dir, std::slice::from_ref(&fallback_dir)),
        fallback_dir
    );

    let _ = fs::remove_dir_all(&root);
}
