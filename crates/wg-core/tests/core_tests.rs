use std::fs;
use std::io::Cursor;
use std::str::FromStr;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use wg_core::config::{
    candidate_data_dirs_from, OVERLAY_LAYOUT_REV, probe_dir_writable, resolve_default_data_dir_from,
    resolve_portable_data_dir_from, select_writable_data_dir,
};
use wg_core::logging::{
    try_build_rolling_appender, try_build_rolling_appender_with_fallback,
};
use wg_core::{
    current_process_handle_count, decode_line, encode_line, init_logging,
    is_current_process_elevated, is_low_integrity_process, is_portable_mode_from,
    is_shell_or_desktop_class, open_process_query_limited, open_process_wait_handle,
    presenting_process_from_children, read_message, write_message, ActiveSessionInfo,
    AlertConfig, AlertState, AnchorPosition, AppConfig, BenchmarkConfig, BenchmarkResult,
    BenchmarkStatus, CancelSignal, CpuMetrics, ExportFormat, FpsMetrics, FrameTimeHistogram,
    GameDetectionConfig, GpuMetrics, HighResTimer, HudItemConfig, IpcRequest, IpcResponse,
    JobObjectGuard, MetricsSnapshot, OverlayConfig, OverlayPreset, OwnedWinHandle, PawnIoStatus,
    PerGameProfile, PresentMode, ProcessClassification, ProxyMode, RenderApi, SelfDiagnostics,
    SensorConfig, SessionDetail, SessionEndReason, SessionSummary, SingleInstanceGuard,
    StorageStats, TextEdgeStyle, ThemeMode, ThresholdColors, UpdateConfig, UpdateInfo,
    UpdateStateSnapshot, UpdateStatus, APP_VERSION, BUILTIN_BLACKLIST_REV, GITHUB_REPO,
    UWP_CORE_CLASS, UWP_FRAME_CLASS, CacheCleanupResult, CacheSummary, ReportConfig, WeatherInfo,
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
    cfg.overlay.preset = OverlayPreset::FullMonitor;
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
        "[general]\nsample_interval_ms = 10\n[overlay]\nscale = 99.0\nbg_opacity = -2.0\noffset_x = -40.0\noffset_y = 999.0\ncorner_radius_px = 40.0\n[game_detection]\nheuristic_enter_debounce_ms = 200\n",
    )
    .expect("write partial toml");
    let partial = AppConfig::load_from(&partial_path).expect("load partial config");
    assert_eq!(partial.general.sample_interval_ms, 250);
    assert!((partial.overlay.scale - 2.0).abs() < f32::EPSILON);
    // Old CompactBar configs are migrated once to the high-contrast dark plate default.
    assert!((partial.overlay.bg_opacity - 0.86).abs() < f32::EPSILON);
    assert!((partial.overlay.offset_x - 0.0).abs() < f32::EPSILON);
    assert!((partial.overlay.offset_y - 600.0).abs() < f32::EPSILON);
    assert!((partial.overlay.corner_radius_px - 14.0).abs() < f32::EPSILON);
    assert_eq!(partial.game_detection.heuristic_enter_debounce_ms, 1_000);
    assert!(partial.overlay.enabled);
    assert!(!partial.game_detection.allow_heuristic_dxgi_fullscreen);
    assert!(partial.game_detection.auto_detect_foreground_3d);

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
        SessionEndReason::IdleTimeout,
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
        IpcRequest::SetStatsPolling(false),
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
    let preview_states = [true, false];
    for enabled in preview_states {
        let line = encode_line(&IpcResponse::OverlayPreviewState { enabled }).expect("encode preview state");
        let decoded: IpcResponse = decode_line(&line).expect("decode preview state");
        assert!(matches!(decoded, IpcResponse::OverlayPreviewState { enabled: e } if e == enabled));
    }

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

#[test]
fn preview_mode_is_never_persisted_and_legacy_true_becomes_false() {
    let mut cfg = AppConfig::default();
    cfg.overlay.preview_mode = true;

    let json = serde_json::to_string(&cfg).expect("serialize config json");
    assert!(
        !json.contains("preview_mode"),
        "JSON must omit preview_mode: {json}"
    );
    let toml_text = toml::to_string_pretty(&cfg).expect("serialize config toml");
    assert!(
        !toml_text.contains("preview_mode"),
        "TOML must omit preview_mode: {toml_text}"
    );

    let legacy_json = r#"{"overlay":{"preview_mode":true,"enabled":true}}"#;
    let from_json: AppConfig = serde_json::from_str(legacy_json).expect("decode legacy json");
    assert!(!from_json.overlay.preview_mode);
    assert!(from_json.overlay.enabled);

    let legacy_toml = "[overlay]\npreview_mode = true\nenabled = true\n";
    let from_toml: AppConfig = toml::from_str(legacy_toml).expect("decode legacy toml");
    assert!(!from_toml.overlay.preview_mode);
    assert!(from_toml.overlay.enabled);
}

#[test]
fn overlay_preset_aliases_and_v2_defaults_and_clamping() {
    let detailed: OverlayPreset = serde_json::from_str(r#""VerticalCard""#).expect("alias");
    assert_eq!(detailed, OverlayPreset::DetailedCard);
    let full: OverlayPreset = serde_json::from_str(r#""MultiCoreDetailed""#).expect("alias");
    assert_eq!(full, OverlayPreset::FullMonitor);
    assert_eq!(
        serde_json::to_string(&OverlayPreset::DetailedCard).unwrap(),
        r#""DetailedCard""#
    );
    assert_eq!(
        serde_json::to_string(&OverlayPreset::FullMonitor).unwrap(),
        r#""FullMonitor""#
    );

    let toml_aliases = "[overlay]\npreset = \"VerticalCard\"\n";
    let cfg_v: AppConfig = toml::from_str(toml_aliases).expect("toml VerticalCard alias");
    assert_eq!(cfg_v.overlay.preset, OverlayPreset::DetailedCard);
    let cfg_m: AppConfig =
        toml::from_str("[overlay]\npreset = \"MultiCoreDetailed\"\n").expect("toml alias");
    assert_eq!(cfg_m.overlay.preset, OverlayPreset::FullMonitor);

    let mut cfg = AppConfig::default();
    assert_eq!(cfg.overlay.text_edge, TextEdgeStyle::Auto);
    assert_eq!(cfg.overlay.monitor_name, None);
    assert!((cfg.overlay.corner_radius_px - 8.0).abs() < f32::EPSILON);
    assert!((cfg.overlay.scale - 1.0).abs() < f32::EPSILON);
    assert!((cfg.overlay.bg_opacity - 0.86).abs() < f32::EPSILON);
    assert!((cfg.overlay.offset_x - 16.0).abs() < f32::EPSILON);
    assert!((cfg.overlay.offset_y - 16.0).abs() < f32::EPSILON);
    assert_eq!(cfg.sensors, SensorConfig::default());
    assert!(cfg.sensors.gpu_hotspot_nvapi);
    assert!(cfg.sensors.prefer_instant_gpu_power);

    let colors = ThresholdColors::default();
    assert_eq!(colors.bg_color, [11, 15, 23, 255]);
    assert_eq!(colors.color_muted, [176, 189, 208, 255]);

    let items = HudItemConfig::default();
    let enabled_flags = [
        items.fps,
        items.fps_1_low,
        items.fps_01_low,
        items.frame_time,
        items.frame_time_graph,
        items.cpu_usage,
        items.cpu_pe_cores,
        items.cpu_clock,
        items.cpu_temp,
        items.cpu_power,
        items.gpu_usage,
        items.gpu_temp,
        items.gpu_clock,
        items.gpu_power,
        items.gpu_fan,
        items.vram,
        items.ram,
        items.network,
        items.disk_temp,
        items.session_time,
        items.mouse_hz,
    ];
    // Lean GamePP-style default set: FPS + CPU/GPU temperature & load only.
    assert_eq!(enabled_flags.iter().filter(|&&v| v).count(), 5);
    assert!(
        items.fps
            && items.cpu_usage
            && items.cpu_temp
            && items.gpu_usage
            && items.gpu_temp
            && !items.fps_1_low
            && !items.frame_time
            && !items.frame_time_graph
            && !items.gpu_power
            && !items.ram
    );

    // Lower/upper bounds and non-finite guards.
    cfg.overlay.scale = 0.2;
    cfg.overlay.offset_x = -25.0;
    cfg.overlay.offset_y = -1.0;
    cfg.overlay.corner_radius_px = -5.0;
    cfg.overlay.monitor_name = Some("  ".to_string());
    cfg.game_detection.heuristic_enter_debounce_ms = 500;
    cfg.sanitize();
    assert!((cfg.overlay.scale - 0.75).abs() < f32::EPSILON);
    assert!((cfg.overlay.offset_x - 0.0).abs() < f32::EPSILON);
    assert!((cfg.overlay.offset_y - 0.0).abs() < f32::EPSILON);
    assert!((cfg.overlay.corner_radius_px - 0.0).abs() < f32::EPSILON);
    assert_eq!(cfg.overlay.monitor_name, None);
    assert_eq!(cfg.game_detection.heuristic_enter_debounce_ms, 1_000);

    cfg.overlay.scale = 5.0;
    cfg.overlay.offset_x = 800.0;
    cfg.overlay.offset_y = 601.0;
    cfg.overlay.corner_radius_px = 99.0;
    cfg.overlay.monitor_name = Some(r"  \\.\DISPLAY1  ".to_string());
    cfg.game_detection.heuristic_enter_debounce_ms = 30_000;
    cfg.sanitize();
    assert!((cfg.overlay.scale - 2.0).abs() < f32::EPSILON);
    assert!((cfg.overlay.offset_x - 600.0).abs() < f32::EPSILON);
    assert!((cfg.overlay.offset_y - 600.0).abs() < f32::EPSILON);
    assert!((cfg.overlay.corner_radius_px - 14.0).abs() < f32::EPSILON);
    assert_eq!(cfg.overlay.monitor_name.as_deref(), Some(r"\\.\DISPLAY1"));
    assert_eq!(cfg.game_detection.heuristic_enter_debounce_ms, 15_000);

    cfg.overlay.scale = f32::NAN;
    cfg.overlay.bg_opacity = f32::INFINITY;
    cfg.overlay.offset_x = f32::NEG_INFINITY;
    cfg.overlay.offset_y = f32::NAN;
    cfg.overlay.corner_radius_px = f32::NAN;
    cfg.sanitize();
    assert!((cfg.overlay.scale - 1.0).abs() < f32::EPSILON);
    assert!((cfg.overlay.bg_opacity - 0.86).abs() < f32::EPSILON);
    assert!((cfg.overlay.offset_x - 16.0).abs() < f32::EPSILON);
    assert!((cfg.overlay.offset_y - 16.0).abs() < f32::EPSILON);
    assert!((cfg.overlay.corner_radius_px - 8.0).abs() < f32::EPSILON);
}

#[test]
fn present_mode_pawnio_status_and_legacy_metrics_serde() {
    let cases = [
        (PresentMode::Unknown, false, ""),
        (PresentMode::HardwareLegacyFlip, true, "Flip"),
        (PresentMode::HardwareLegacyCopyToFrontBuffer, true, "Copy"),
        (PresentMode::HardwareIndependentFlip, true, "Indep"),
        (PresentMode::HardwareComposedIndependentFlip, true, "MPO"),
        (PresentMode::ComposedFlip, false, "C-Flip"),
        (PresentMode::ComposedCopyGpuGdi, false, "GDI"),
        (PresentMode::ComposedCopyCpuGdi, false, "GDI"),
    ];
    for (mode, expected_hw, expected_label) in cases {
        assert_eq!(mode.is_hardware(), expected_hw, "{mode:?}");
        assert_eq!(mode.short_label(), expected_label, "{mode:?}");
        let encoded = serde_json::to_string(&mode).expect("encode present mode");
        let decoded: PresentMode = serde_json::from_str(&encoded).expect("decode present mode");
        assert_eq!(decoded, mode);
    }

    assert_eq!(PawnIoStatus::default(), PawnIoStatus::Unknown);
    for status in [
        PawnIoStatus::Unknown,
        PawnIoStatus::Installed {
            version: "2.2.0".to_string(),
        },
        PawnIoStatus::TooOld {
            version: Some("2.0.0".to_string()),
        },
        PawnIoStatus::TooOld { version: None },
        PawnIoStatus::NotInstalled,
        PawnIoStatus::NeedsAdmin,
        PawnIoStatus::ModuleMissing {
            file: "IntelMSR.bin".to_string(),
        },
        PawnIoStatus::Unsupported("no msr".to_string()),
    ] {
        let s = serde_json::to_string(&status).expect("encode pawnio status");
        let back: PawnIoStatus = serde_json::from_str(&s).expect("decode pawnio status");
        assert_eq!(back, status);
    }

    // Legacy JSON lacking newly added fields deserializes cleanly via #[serde(default)].
    let cpu: CpuMetrics = serde_json::from_str(
        r#"{"model_name":"i7","total_usage_pct":20.0,"p_core_usage_pct":null,"e_core_usage_pct":null,"p_core_count":6,"e_core_count":8,"per_core_usage_pct":[],"per_core_is_p_core":[],"avg_clock_mhz":3500.0,"p_core_clock_mhz":null,"e_core_clock_mhz":null,"per_core_clock_mhz":[],"temp_c":null,"power_w":null,"temp_source":"PDH"}"#,
    )
    .expect("legacy cpu metrics");
    assert_eq!(cpu.p_core_temp_c, None);
    assert_eq!(cpu.e_core_temp_c, None);
    assert_eq!(cpu.power_pp0_w, None);
    assert_eq!(cpu.time_usage_pct, None);
    assert!(cpu.usage_source.is_empty());
    assert!(cpu.power_source.is_empty());
    assert_eq!(cpu.pawnio_status, PawnIoStatus::Unknown);

    let gpu: GpuMetrics = serde_json::from_str(
        r#"{"name":"RTX","vendor":"Nvidia","is_virtual":false,"luid":null,"usage_pct":50.0,"temp_c":60.0,"hotspot_temp_c":null,"clock_mhz":null,"mem_clock_mhz":null,"power_w":40.0,"fan_pct":null,"fan_rpm":null,"vram_used_mb":100.0,"vram_total_mb":6144.0,"vram_usage_pct":1.6,"backend":"NVML"}"#,
    )
    .expect("legacy gpu metrics");
    assert_eq!(gpu.power_instant_w, None);
    assert_eq!(gpu.power_avg_w, None);
    assert_eq!(gpu.power_limit_w, None);

    let fps: FpsMetrics = serde_json::from_str(
        r#"{"target_pid":null,"fps":0.0,"frame_time_ms":0.0,"fps_1_low":0.0,"fps_01_low":0.0,"frame_time_history_ms":[],"sample_count":0,"is_degraded":false,"render_api":"Unknown","mouse_polling_hz":null}"#,
    )
    .expect("legacy fps metrics");
    assert_eq!(fps.present_mode, PresentMode::Unknown);
    assert_eq!(fps.primary_swapchain, 0);

    let diag: SelfDiagnostics = serde_json::from_str(
        r#"{"handle_count":100,"handle_baseline":98,"handle_delta":2,"private_mb":30.0,"working_set_mb":40.0,"cpu_pct":0.5,"uptime_secs":10,"is_elevated":false,"history":[]}"#,
    )
    .expect("legacy diagnostics");
    assert_eq!(diag.etw_events_lost, 0);
    assert_eq!(diag.etw_buffers_lost, 0);
    assert_eq!(diag.etw_decode_fallback_count, 0);
}

#[test]
fn expanded_blacklist_and_game_library_detection_defaults() {
    let cfg = GameDetectionConfig::default();
    assert!(cfg.auto_detect_foreground_3d);
    assert_eq!(cfg.heuristic_enter_debounce_ms, 3_000);
    assert!(cfg.game_library_folders.len() >= 9);

    for blocked in [
        // Monitoring / overlay
        "PresentMon.exe",
        "CapFrameX.exe",
        "RTSS.exe",
        "MSIAfterburner.exe",
        "HWiNFO64.exe",
        "obs64.exe",
        // Shell / system
        "ApplicationFrameHost.exe",
        "SearchHost.exe",
        "Taskmgr.exe",
        "WindowsTerminal.exe",
        // Browser / WebView2
        "msedgewebview2.exe",
        "firefox.exe",
        "brave.exe",
        // IDE / chat / media
        "devenv.exe",
        "Discord.exe",
        "WeChat.exe",
        "vlc.exe",
        // Launchers / helpers
        "steam.exe",
        "steamwebhelper.exe",
        "EpicGamesLauncher.exe",
        "Battle.net.exe",
        "HYP.exe",
        // Remote streaming
        "parsecd.exe",
        "AnyDesk.exe",
        "GameViewer.exe",
    ] {
        assert_eq!(
            cfg.classify_process(blocked, None),
            ProcessClassification::Blacklisted,
            "{blocked} must be blacklisted"
        );
    }

    assert!(cfg.is_game_library_path(r"D:\SteamLibrary\steamapps\common\Hades\Hades.exe"));
    assert!(cfg.is_game_library_path("e:/epic games/mygame/game.exe"));
    assert!(cfg.is_game_library_path(r"C:\XboxGames\Halo\Content\halo.exe"));
    assert!(!cfg.is_game_library_path(r"C:\Program Files\Epic Games\Launcher\Engine\Binaries\EpicGamesLauncher.exe"));
    assert!(!cfg.is_game_library_path(r"C:\Program Files\WindowsApps\App\app.exe"));
    assert!(!cfg.is_game_library_path(r"C:\Tools\editor.exe"));
}

#[test]
fn window_rules_shell_classes_and_uwp_child_unwrap() {
    for cls in [
        "Progman",
        "WorkerW",
        "Shell_TrayWnd",
        "Shell_SecondaryTrayWnd",
        "MultitaskingViewFrame",
        "ForegroundStaging",
        "NotifyIconOverflowWindow",
        "progman",
    ] {
        assert!(is_shell_or_desktop_class(cls), "{cls} should be shell");
    }
    assert!(!is_shell_or_desktop_class(UWP_CORE_CLASS));
    assert!(!is_shell_or_desktop_class(UWP_FRAME_CLASS));
    assert!(!is_shell_or_desktop_class("UnityWndClass"));
    assert!(!is_shell_or_desktop_class(""));

    // UWP frame unwraps to distinct non-zero CoreWindow child.
    assert_eq!(
        presenting_process_from_children(
            100,
            UWP_FRAME_CLASS,
            &[(100, UWP_CORE_CLASS), (0, UWP_CORE_CLASS), (200, "Other"), (300, UWP_CORE_CLASS)]
        ),
        300
    );
    // UWP frame with no qualifying CoreWindow keeps host PID.
    assert_eq!(
        presenting_process_from_children(100, UWP_FRAME_CLASS, &[(100, UWP_CORE_CLASS)]),
        100
    );
    // Non-UWP frame returns frame owner even when CoreWindow child exists.
    assert_eq!(
        presenting_process_from_children(100, "UnityWndClass", &[(200, UWP_CORE_CLASS)]),
        100
    );
}

#[test]
fn settings_v330_defaults_legacy_compat_and_clamping() {
    let defaults = AppConfig::default();
    assert!(!defaults.overlay.bg_blur);
    assert!(defaults.overlay.font_family.is_empty());
    assert!((defaults.overlay.font_size_delta - 0.0).abs() < f32::EPSILON);
    assert_eq!(defaults.overlay.hotkey_cycle_preset, "Ctrl+Shift+P");
    assert!(!defaults.overlay.items.weather);

    assert!(!defaults.sensors.debug_mode);
    assert!(defaults.sensors.enable_pawnio_msr);
    assert!(!defaults.sensors.disable_drive_scan);
    assert!(defaults.sensors.safe_storage_mode);
    assert!(!defaults.sensors.disable_gpu_ext_sensors);
    assert!(defaults.sensors.gpu_hotspot_nvapi);
    assert!(defaults.sensors.prefer_instant_gpu_power);
    assert!(!defaults.sensors.disable_acpi_thermal);
    assert!(!defaults.sensors.audio_compat_timer_mode);
    assert!(defaults.sensors.effective_gpu_ext_sensors_enabled());

    assert_eq!(defaults.reports, ReportConfig::default());
    assert!(defaults.reports.disable_auto_popup);
    assert!(!defaults.reports.popup_report_after_game);
    assert_eq!(defaults.reports.max_retained_sessions, 0);
    assert!(!defaults.reports.show_weather_location);
    assert!(defaults.reports.weather_city.is_empty());
    assert_eq!(defaults.reports.weather_refresh_mins, 30);
    assert_eq!(defaults.general.autostart_delay_secs, 0);

    // Legacy JSON omitting all new fields deserializes to exact defaults and preserves legacy false.
    let legacy_json = r#"{"general":{"autostart":true},"overlay":{"scale":1.1},"sensors":{"gpu_hotspot_nvapi":false}}"#;
    let mut legacy: AppConfig = serde_json::from_str(legacy_json).expect("decode legacy config");
    legacy.sanitize();
    assert!(legacy.general.autostart);
    assert_eq!(legacy.general.autostart_delay_secs, 0);
    assert!(!legacy.overlay.bg_blur);
    assert!(legacy.overlay.font_family.is_empty());
    assert!((legacy.overlay.font_size_delta - 0.0).abs() < f32::EPSILON);
    assert_eq!(legacy.overlay.hotkey_cycle_preset, "Ctrl+Shift+P");
    assert!(!legacy.overlay.items.weather);
    assert!(!legacy.sensors.gpu_hotspot_nvapi);
    assert!(!legacy.sensors.disable_gpu_ext_sensors);
    assert!(!legacy.sensors.effective_gpu_ext_sensors_enabled());
    assert!(legacy.sensors.enable_pawnio_msr);
    assert!(legacy.sensors.safe_storage_mode);
    assert!(legacy.reports.disable_auto_popup);
    assert_eq!(legacy.reports.weather_refresh_mins, 30);

    // Clamping bounds and non-finite guards.
    let mut clamped = AppConfig::default();
    clamped.overlay.font_family = "  JetBrains Mono  ".to_string();
    clamped.overlay.font_size_delta = -10.0;
    clamped.reports.weather_city = "  Chengdu  ".to_string();
    clamped.reports.weather_refresh_mins = 1;
    clamped.general.autostart_delay_secs = 999;
    clamped.sanitize();
    assert_eq!(clamped.overlay.font_family, "JetBrains Mono");
    assert!((clamped.overlay.font_size_delta - (-3.0)).abs() < f32::EPSILON);
    assert_eq!(clamped.reports.weather_city, "Chengdu");
    assert_eq!(clamped.reports.weather_refresh_mins, 10);
    assert_eq!(clamped.general.autostart_delay_secs, 300);

    clamped.overlay.font_size_delta = 12.0;
    clamped.reports.weather_refresh_mins = 999;
    clamped.sanitize();
    assert!((clamped.overlay.font_size_delta - 6.0).abs() < f32::EPSILON);
    assert_eq!(clamped.reports.weather_refresh_mins, 180);

    clamped.overlay.font_size_delta = f32::NAN;
    clamped.sanitize();
    assert!((clamped.overlay.font_size_delta - 0.0).abs() < f32::EPSILON);
}

#[test]
fn sensor_presets_and_jvm_detection_helper() {
    let mut sensors = SensorConfig::default();
    assert!(sensors.effective_gpu_ext_sensors_enabled());

    sensors.disable_gpu_ext_sensors = true;
    assert!(!sensors.effective_gpu_ext_sensors_enabled());

    sensors.reset_defaults();
    assert_eq!(sensors, SensorConfig::default());
    assert!(sensors.effective_gpu_ext_sensors_enabled());

    sensors.apply_audio_compat_preset();
    assert!(sensors.audio_compat_timer_mode);
    assert!(sensors.disable_drive_scan);
    assert!(sensors.disable_acpi_thermal);
    assert!(sensors.safe_storage_mode);
    assert!(sensors.disable_gpu_ext_sensors);
    assert!(!sensors.gpu_hotspot_nvapi);
    assert!(!sensors.effective_gpu_ext_sensors_enabled());

    sensors.reset_defaults();
    assert_eq!(sensors, SensorConfig::default());

    assert!(GameDetectionConfig::is_generic_jvm_exe("javaw.exe"));
    assert!(GameDetectionConfig::is_generic_jvm_exe("JAVA.EXE"));
    assert!(GameDetectionConfig::is_generic_jvm_exe(
        r"C:\Program Files\Java\jdk-21\bin\javaw.exe"
    ));
    assert!(GameDetectionConfig::is_generic_jvm_exe(
        "D:/MC/runtime/bin/Java.exe"
    ));
    assert!(!GameDetectionConfig::is_generic_jvm_exe("javaw_custom.exe"));
    assert!(!GameDetectionConfig::is_generic_jvm_exe("Minecraft.exe"));
    assert!(!GameDetectionConfig::is_generic_jvm_exe(""));
}

#[test]
fn new_ipc_variants_and_weather_cache_models_round_trip() {
    let requests = vec![
        IpcRequest::PinTargetProcess {
            pid: 4242,
            exe_name: "javaw.exe".to_string(),
            exe_path: Some(r"D:\MC\runtime\bin\javaw.exe".to_string()),
        },
        IpcRequest::UnpinTargetProcess,
        IpcRequest::GetCacheSummary,
        IpcRequest::CleanupCache {
            clear_logs: true,
            vacuum_db: true,
            clear_history: false,
            prune_keep_latest: Some(20),
        },
    ];
    for req in requests {
        let line = encode_line(&req).expect("encode new ipc request");
        let back: IpcRequest = decode_line(&line).expect("decode new ipc request");
        assert_eq!(
            serde_json::to_value(&back).unwrap(),
            serde_json::to_value(&req).unwrap()
        );
    }

    let summary = CacheSummary {
        log_bytes: 1024,
        db_bytes: 4096,
        wal_bytes: 512,
        temp_bytes: 256,
        session_count: 12,
    };
    let cleanup = CacheCleanupResult {
        freed_bytes: 1792,
        deleted_files: 3,
        deleted_sessions: 4,
    };
    for resp in [
        IpcResponse::CacheSummary(summary.clone()),
        IpcResponse::CacheCleanup(cleanup.clone()),
    ] {
        let line = encode_line(&resp).expect("encode new ipc response");
        let back: IpcResponse = decode_line(&line).expect("decode new ipc response");
        assert_eq!(
            serde_json::to_value(&back).unwrap(),
            serde_json::to_value(&resp).unwrap()
        );
    }

    let weather = WeatherInfo {
        city: "Chengdu".to_string(),
        temp_c: 22.5,
        condition: "Cloudy".to_string(),
        updated_unix_ms: 1_760_000_000_000,
    };
    let snap = MetricsSnapshot {
        weather: Some(weather.clone()),
        ..Default::default()
    };
    let snap_json = serde_json::to_string(&snap).expect("encode snapshot with weather");
    let snap_back: MetricsSnapshot = serde_json::from_str(&snap_json).expect("decode snapshot");
    assert_eq!(snap_back.weather, Some(weather));

    // Legacy MetricsSnapshot JSON without `weather` decodes to None.
    let mut legacy_val = serde_json::to_value(MetricsSnapshot::default()).expect("to value");
    legacy_val
        .as_object_mut()
        .expect("object")
        .remove("weather");
    let legacy_snap: MetricsSnapshot =
        serde_json::from_value(legacy_val).expect("decode legacy snapshot");
    assert_eq!(legacy_snap.weather, None);
}

#[test]
fn legacy_compact_bar_config_migrates_once_to_lean_dark_layout() {
    let raw = "[overlay]\npreset = \"CompactBar\"\nbg_opacity = 0.45\nbg_blur = true\ntext_edge = \"Shadow\"\n[overlay.items]\nfps = true\ncpu_usage = true\ncpu_clock = true\ncpu_temp = true\ncpu_power = true\ngpu_usage = true\ngpu_temp = true\ngpu_clock = true\ngpu_power = true\nvram = true\n";
    let mut cfg: AppConfig = toml::from_str(raw).expect("legacy toml");
    assert_eq!(cfg.overlay.layout_rev, 0, "legacy configs have no layout revision");
    cfg.sanitize();
    assert_eq!(cfg.overlay.layout_rev, OVERLAY_LAYOUT_REV);
    assert!((cfg.overlay.bg_opacity - 0.86).abs() < f32::EPSILON);
    assert!(!cfg.overlay.bg_blur, "frosted layering must be dropped for crisp CompactBar text");
    assert_eq!(cfg.overlay.text_edge, TextEdgeStyle::Auto);
    assert!(cfg.overlay.items.fps && cfg.overlay.items.cpu_temp && cfg.overlay.items.cpu_usage);
    assert!(cfg.overlay.items.gpu_temp && cfg.overlay.items.gpu_usage);
    assert!(!cfg.overlay.items.cpu_clock && !cfg.overlay.items.vram);
    assert!(!cfg.overlay.items.fps_1_low && !cfg.overlay.items.frame_time_graph);

    // Migration is one-shot: a user re-enabling optional metrics keeps them on later loads.
    cfg.overlay.items.cpu_clock = true;
    let toml_text = toml::to_string_pretty(&cfg).expect("serialize");
    let mut reloaded: AppConfig = toml::from_str(&toml_text).expect("reload");
    reloaded.sanitize();
    assert!(reloaded.overlay.items.cpu_clock, "explicit opt-in after migration must stick");
    assert!((reloaded.overlay.bg_opacity - 0.86).abs() < f32::EPSILON);
}

#[test]
fn legacy_blacklist_migrates_incrementally_once_and_preserves_user_entries() {
    let raw = r#"
[game_detection]
whitelist_exes = ["MyIndieGame.exe", "StarRail.exe"]
blacklist_exes = [
    "WatchGame.exe",
    "GamePPLite.exe",
    "scrshot.exe",
    "DeepSeek Harness.exe",
    "electron.exe",
    "Code.exe",
    "chrome.exe",
    "msedge.exe",
    "explorer.exe",
    "dwm.exe",
    "CustomBlockedTool.exe"
]
"#;
    let mut cfg: AppConfig = toml::from_str(raw).expect("parse legacy blacklist");
    assert_eq!(cfg.game_detection.builtin_blacklist_rev, 0);
    cfg.sanitize();
    assert_eq!(cfg.game_detection.builtin_blacklist_rev, BUILTIN_BLACKLIST_REV);
    assert_eq!(
        cfg.game_detection.whitelist_exes,
        vec!["MyIndieGame.exe", "StarRail.exe"],
        "user whitelist must not be deleted or overwritten"
    );
    assert!(cfg
        .game_detection
        .blacklist_exes
        .iter()
        .any(|e| e == "CustomBlockedTool.exe"));

    for expected in [
        "Weixin.exe",
        "WeChat.exe",
        "QQNT.exe",
        "Feishu.exe",
        "Lark.exe",
        "DingTalk.exe",
        "Cursor.exe",
        "Antigravity.exe",
        "Trae.exe",
        "Windsurf.exe",
        "Notion.exe",
        "Obsidian.exe",
        "rustyfiles.exe",
        "argus-admin.exe",
        "Snipaste.exe",
        "PixPin.exe",
        "ShareX.exe",
        "Everything.exe",
        "wps.exe",
        "WINWORD.EXE",
        "EXCEL.EXE",
        "POWERPNT.EXE",
        "cloudmusic.exe",
        "QQMusic.exe",
        "Bilibili.exe",
        "v2rayN.exe",
        "mihomo.exe",
        "Clash Verge.exe",
    ] {
        assert!(
            cfg.game_detection
                .blacklist_exes
                .iter()
                .any(|e| e.eq_ignore_ascii_case(expected)),
            "migrated blacklist missing {expected}"
        );
    }

    // Re-running sanitize must not duplicate entries.
    let count_after_first = cfg.game_detection.blacklist_exes.len();
    cfg.sanitize();
    assert_eq!(cfg.game_detection.blacklist_exes.len(), count_after_first);

    // One-shot semantics: user manually removing a default entry after rev bump keeps it removed.
    cfg.game_detection
        .blacklist_exes
        .retain(|e| !e.eq_ignore_ascii_case("Weixin.exe"));
    let saved = toml::to_string_pretty(&cfg).expect("serialize");
    let mut reloaded: AppConfig = toml::from_str(&saved).expect("reload");
    reloaded.sanitize();
    assert_eq!(reloaded.game_detection.builtin_blacklist_rev, BUILTIN_BLACKLIST_REV);
    assert!(
        !reloaded
            .game_detection
            .blacklist_exes
            .iter()
            .any(|e| e.eq_ignore_ascii_case("Weixin.exe")),
        "deleted default entry must not be re-added after migration rev"
    );
    assert!(reloaded
        .game_detection
        .blacklist_exes
        .iter()
        .any(|e| e == "CustomBlockedTool.exe"));
}

#[test]
fn alert_benchmark_and_per_game_profile_compat_sanitize_and_apply() {
    let legacy: AppConfig =
        toml::from_str("[general]\nsample_interval_ms = 1000\n").expect("decode legacy");
    assert_eq!(legacy.alerts, AlertConfig::default());
    assert!(legacy.alerts.enabled);
    assert!(!legacy.alerts.tray_notify);
    assert!((legacy.alerts.cpu_temp_threshold_c - 88.0).abs() < f32::EPSILON);
    assert!((legacy.alerts.gpu_temp_threshold_c - 85.0).abs() < f32::EPSILON);
    assert!((legacy.alerts.low_fps_threshold - 30.0).abs() < f32::EPSILON);
    assert_eq!(legacy.alerts.cooldown_secs, 60);

    assert_eq!(legacy.benchmark, BenchmarkConfig::default());
    assert_eq!(legacy.benchmark.hotkey_benchmark, "Ctrl+Shift+B");
    assert_eq!(legacy.benchmark.default_duration_secs, 60);
    assert!(legacy.benchmark.auto_save_history);
    assert!(legacy.per_game_profiles.is_empty());

    let mut cfg = legacy;
    cfg.alerts.cpu_temp_threshold_c = 150.0;
    cfg.alerts.gpu_temp_threshold_c = 20.0;
    cfg.alerts.low_fps_threshold = 500.0;
    cfg.alerts.cooldown_secs = 2;
    cfg.benchmark.hotkey_benchmark = "  Ctrl+Alt+B  ".to_string();
    cfg.benchmark.default_duration_secs = 9999;
    cfg.per_game_profiles = vec![
        PerGameProfile {
            exe_name: "  StarRail.exe  ".to_string(),
            preset: Some(OverlayPreset::MinimalFps),
            anchor: Some(AnchorPosition::TopCenter),
            bg_opacity: Some(1.8),
            scale: Some(0.5),
            enabled: Some(false),
        },
        PerGameProfile {
            exe_name: "cs2.exe".to_string(),
            preset: None,
            anchor: None,
            bg_opacity: Some(f32::NAN),
            scale: Some(f32::INFINITY),
            enabled: None,
        },
        PerGameProfile {
            exe_name: "   ".to_string(),
            ..Default::default()
        },
    ];
    cfg.sanitize();

    assert!((cfg.alerts.cpu_temp_threshold_c - 110.0).abs() < f32::EPSILON);
    assert!((cfg.alerts.gpu_temp_threshold_c - 50.0).abs() < f32::EPSILON);
    assert!((cfg.alerts.low_fps_threshold - 240.0).abs() < f32::EPSILON);
    assert_eq!(cfg.alerts.cooldown_secs, 10);
    assert_eq!(cfg.benchmark.hotkey_benchmark, "Ctrl+Alt+B");
    assert_eq!(cfg.benchmark.default_duration_secs, 600);
    assert_eq!(cfg.per_game_profiles.len(), 2);

    let star = cfg
        .resolve_profile(r"D:\Games\StarRail\starrail.exe")
        .expect("case-insensitive basename lookup");
    assert_eq!(star.bg_opacity, Some(1.0));
    assert_eq!(star.scale, Some(0.75));
    assert!(cfg.resolve_profile("Unknown.exe").is_none());

    let base = OverlayConfig {
        preset: OverlayPreset::DetailedCard,
        anchor: AnchorPosition::BottomLeft,
        bg_opacity: 0.72,
        scale: 1.25,
        enabled: true,
        offset_x: 42.0,
        ..Default::default()
    };

    let overridden = PerGameProfile::apply_profile(&base, star);
    assert_eq!(overridden.preset, OverlayPreset::MinimalFps);
    assert_eq!(overridden.anchor, AnchorPosition::TopCenter);
    assert!((overridden.bg_opacity - 1.0).abs() < f32::EPSILON);
    assert!((overridden.scale - 0.75).abs() < f32::EPSILON);
    assert!(!overridden.enabled);
    assert!((overridden.offset_x - 42.0).abs() < f32::EPSILON, "untouched fields persist");

    let cs2 = cfg.resolve_profile("CS2.EXE").expect("cs2 profile");
    assert_eq!(cs2.bg_opacity, None);
    assert_eq!(cs2.scale, None);
    let unchanged = PerGameProfile::apply_profile(&base, cs2);
    assert_eq!(unchanged, base);

    // Non-finite values on alerts sanitize to defaults, and TOML round-trip preserves everything.
    cfg.alerts.cpu_temp_threshold_c = f32::NAN;
    cfg.alerts.gpu_temp_threshold_c = f32::INFINITY;
    cfg.alerts.low_fps_threshold = f32::NEG_INFINITY;
    cfg.alerts.cooldown_secs = 9999;
    cfg.sanitize();
    assert!((cfg.alerts.cpu_temp_threshold_c - 88.0).abs() < f32::EPSILON);
    assert!((cfg.alerts.gpu_temp_threshold_c - 85.0).abs() < f32::EPSILON);
    assert!((cfg.alerts.low_fps_threshold - 30.0).abs() < f32::EPSILON);
    assert_eq!(cfg.alerts.cooldown_secs, 600);

    let toml_text = toml::to_string_pretty(&cfg).expect("serialize full cfg");
    let reloaded: AppConfig = toml::from_str(&toml_text).expect("reload full cfg");
    assert_eq!(reloaded, cfg);
}

#[test]
fn benchmark_alert_models_and_new_ipc_variants_round_trip() {
    let empty_hist = FrameTimeHistogram::default();
    assert_eq!(empty_hist.total(), 0);
    assert_eq!(empty_hist.bucket_pcts(), [0.0; 4]);

    let hist = FrameTimeHistogram {
        under_8_3_ms: 50,
        ms_8_3_to_16_7: 30,
        ms_16_7_to_33_3: 15,
        over_33_3_ms: 5,
    };
    assert_eq!(hist.total(), 100);
    assert_eq!(hist.bucket_pcts(), [50.0, 30.0, 15.0, 5.0]);

    let alert = AlertState::default();
    assert!(!alert.any());
    assert!(AlertState {
        gpu_overheat: true,
        ..Default::default()
    }
    .any());

    // Legacy MetricsSnapshot / SessionSummary without new fields deserialize with defaults.
    let mut snap_val = serde_json::to_value(MetricsSnapshot::default()).expect("snap to json");
    let snap_obj = snap_val.as_object_mut().expect("object");
    snap_obj.remove("benchmark");
    snap_obj.remove("alerts");
    let snap_back: MetricsSnapshot = serde_json::from_value(snap_val).expect("legacy snap");
    assert!(!snap_back.benchmark.active);
    assert!(!snap_back.alerts.any());

    let mut sum_val = serde_json::to_value(SessionSummary::default()).expect("summary to json");
    sum_val.as_object_mut().expect("object").remove("is_benchmark");
    let sum_back: SessionSummary = serde_json::from_value(sum_val).expect("legacy summary");
    assert!(!sum_back.is_benchmark);

    let reqs = vec![
        IpcRequest::StartBenchmark {
            duration_secs: Some(60),
        },
        IpcRequest::StartBenchmark {
            duration_secs: None,
        },
        IpcRequest::StopBenchmark,
        IpcRequest::SetOverlayPreset(OverlayPreset::DetailedCard),
        IpcRequest::ExportDiagnostics {
            output_path: r"C:\tmp\diag.json".to_string(),
        },
    ];
    for req in reqs {
        let line = encode_line(&req).expect("encode req");
        let back: IpcRequest = decode_line(&line).expect("decode req");
        assert_eq!(
            serde_json::to_value(&back).unwrap(),
            serde_json::to_value(&req).unwrap()
        );
    }

    let status = BenchmarkStatus {
        active: true,
        target_exe: Some("cs2.exe".to_string()),
        elapsed_secs: 12.5,
        remaining_secs: Some(47.5),
        frame_count: 2400,
        last_result: Some(BenchmarkResult {
            exe_name: "cs2.exe".to_string(),
            duration_secs: 60.0,
            sample_count: 11_000,
            avg_fps: 183.3,
            fps_1_low: 120.5,
            fps_01_low: 95.0,
            p95_ft_ms: 8.2,
            p99_ft_ms: 10.4,
            stutter_pct: 0.4,
            histogram: hist,
            finished_unix_ms: 1_760_000_060_000,
        }),
    };
    let resps = vec![
        IpcResponse::Benchmark(status),
        IpcResponse::DiagnosticsExported {
            path: r"C:\tmp\diag.json".to_string(),
            bytes: 4096,
        },
    ];
    for resp in resps {
        let line = encode_line(&resp).expect("encode resp");
        let back: IpcResponse = decode_line(&line).expect("decode resp");
        assert_eq!(
            serde_json::to_value(&back).unwrap(),
            serde_json::to_value(&resp).unwrap()
        );
    }
}
