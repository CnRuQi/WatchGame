use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crossbeam_channel::unbounded;
use wg_core::config::GameDetectionConfig;
use wg_core::handle::{current_process_handle_count, is_current_process_elevated};
use wg_core::model::{EtwStatus, RenderApi, SessionEndReason, FRAME_TIME_HISTORY_CAP};
use wg_fps::{
    classify_etw_event, find_child_pids, is_window_on_virtual_display, scan_for_game,
    stop_orphan_etw_session, EtwEventKind, EtwFpsEngine, FpsTracker, SessionEvent, SessionManager,
    SessionStatsAccumulator, D3D9_PROVIDER_GUID, DWM_CORE_PROVIDER_GUID, DXGI_PROVIDER_GUID,
    DXGKRNL_PROVIDER_GUID, EVENT_ID_D3D9_PRESENT_START, EVENT_ID_D3D9_PRESENT_STOP,
    EVENT_ID_DWM_DXGI_PRESENT_SUCCEEDED, EVENT_ID_DWM_OVERLAY_PRESENT_START,
    EVENT_ID_DWM_PRESENT, EVENT_ID_DWM_SCHEDULE_PRESENT_START, EVENT_ID_DXGI_PRESENT_MPO_START,
    EVENT_ID_DXGI_PRESENT_MPO_STOP, EVENT_ID_DXGI_PRESENT_START, EVENT_ID_DXGI_PRESENT_STOP,
    EVENT_ID_DXGKRNL_PRESENT, FRAME_QUEUE_CAP, STALE_STREAM_TIMEOUT_NS,
};
use windows::Win32::Foundation::HWND;

fn assert_approx(actual: f32, expected: f32, tol: f32, label: &str) {
    let diff = (actual - expected).abs();
    assert!(
        diff <= tol,
        "{label}: expected {expected} +/- {tol}, got {actual} (diff={diff})"
    );
}

#[test]
fn fps_tracker_constant_60_and_120_fps() {
    let mut tracker = FpsTracker::new();
    let pid60 = 1001;
    let base_ns = 10_000_000_000u64;

    // 61 frames spaced over exactly 1.0s => 60 intervals => 60.0 fps
    for i in 0..=60u64 {
        let ts = base_ns + (i * 1_000_000_000) / 60;
        assert!(tracker.record_present(pid60, ts, RenderApi::Dxgi));
    }
    let m60 = tracker.snapshot(Some(pid60), base_ns + 1_000_000_000);
    assert_approx(m60.fps, 60.0, 0.05, "60fps avg");
    assert_approx(m60.frame_time_ms, 16.6667, 0.05, "60fps frametime");
    assert_approx(m60.fps_1_low, 60.0, 0.1, "60fps 1% low");
    assert_approx(m60.fps_01_low, 60.0, 0.1, "60fps 0.1% low");
    assert_eq!(m60.frame_time_history_ms.len(), 60);
    assert_eq!(m60.render_api, RenderApi::Dxgi);

    let pid120 = 1002;
    // 121 frames over 1.0s => 120 intervals => 120.0 fps
    for i in 0..=120u64 {
        let ts = base_ns + (i * 1_000_000_000) / 120;
        assert!(tracker.record_present(pid120, ts, RenderApi::D3D9));
    }
    let m120 = tracker.snapshot(Some(pid120), base_ns + 1_000_000_000);
    assert_approx(m120.fps, 120.0, 0.1, "120fps avg");
    assert_approx(m120.frame_time_ms, 8.3333, 0.05, "120fps frametime");
    assert_approx(m120.fps_1_low, 120.0, 0.2, "120fps 1% low");
    assert_eq!(m120.frame_time_history_ms.len(), FRAME_TIME_HISTORY_CAP);
}

#[test]
fn fps_tracker_stutter_spikes_lows_and_history_cap() {
    let mut tracker = FpsTracker::new();
    let pid = 2001;
    let mut ts = 20_000_000_000u64;
    tracker.record_present(pid, ts, RenderApi::Dxgi);

    // 1000 intervals within a 5s rolling window:
    // Use 4ms baseline so 1000 intervals stay comfortably inside 5s:
    // 990 * 4ms (3960ms) + 9 * 33.333ms (300ms) + 1 * 100ms = 4360ms (< 5000ms)
    for _ in 0..990 {
        ts += 4_000_000;
        tracker.record_present(pid, ts, RenderApi::Dxgi);
    }
    for _ in 0..9 {
        ts += 33_333_333;
        tracker.record_present(pid, ts, RenderApi::Dxgi);
    }
    ts += 100_000_000;
    tracker.record_present(pid, ts, RenderApi::Dxgi);

    let m = tracker.snapshot(Some(pid), ts);
    // Slowest 1% (10 intervals): mean = (100 + 9 * 33.3333) / 10 = 40.0ms => 25.0 fps
    assert_approx(m.fps_1_low, 25.0, 0.2, "stutter 1% low");
    // Slowest 0.1% (1 interval): 100.0ms => 10.0 fps
    assert_approx(m.fps_01_low, 10.0, 0.2, "stutter 0.1% low");
    assert_eq!(m.frame_time_history_ms.len(), FRAME_TIME_HISTORY_CAP);

    // Reset lows and append smooth 60fps frames; old spikes must be excluded from lows.
    tracker.reset_lows(Some(pid));
    for _ in 0..20 {
        ts += 16_666_667;
        tracker.record_present(pid, ts, RenderApi::Dxgi);
    }
    let after_reset = tracker.snapshot(Some(pid), ts);
    assert_approx(after_reset.fps_1_low, 60.0, 0.2, "reset 1% low");
    assert_approx(after_reset.fps_01_low, 60.0, 0.2, "reset 0.1% low");
}

#[test]
fn fps_tracker_short_sequence_degradation() {
    let mut tracker = FpsTracker::new();
    let pid = 2002;
    let mut ts = 5_000_000_000u64;
    tracker.record_present(pid, ts, RenderApi::Dxgi);

    // 5 intervals (< 10) with one 50ms hitch -> slowest 1 frame => 20.0 fps
    for dt in [10_000_000u64, 10_000_000, 50_000_000, 10_000_000, 10_000_000] {
        ts += dt;
        tracker.record_present(pid, ts, RenderApi::Dxgi);
    }
    let m = tracker.snapshot(Some(pid), ts);
    assert_approx(m.fps_1_low, 20.0, 0.1, "short 1% low");
    assert_approx(m.fps_01_low, 20.0, 0.1, "short 0.1% low");
}

#[test]
fn fps_tracker_capacity_cap_4096_dedup_and_stale() {
    let mut tracker = FpsTracker::new();
    let pid = 3001;
    let base_ns = 100_000_000_000u64;

    // 5000 frames spaced 0.9ms apart => 4.5s total span (all inside 5s window), capped at 4096
    for i in 0..5000u64 {
        tracker.record_present(pid, base_ns + i * 900_000, RenderApi::Dxgi);
    }
    assert_eq!(tracker.buffered_frames(pid), FRAME_QUEUE_CAP);

    // Stale stream beyond STALE_STREAM_TIMEOUT_NS drops FPS to 0.
    let stale_now = base_ns + 5000 * 900_000 + STALE_STREAM_TIMEOUT_NS + 1_000_000;
    let stale = tracker.snapshot(Some(pid), stale_now);
    assert_eq!(stale.fps, 0.0);

    // DxgKrnl deduplication when DXGI is active on the same PID.
    let dxgi_pid = 3002;
    let fb_pid = 3003;
    assert!(tracker.record_present_with_source(dxgi_pid, base_ns, RenderApi::Dxgi, false));
    assert!(!tracker.record_present_with_source(
        dxgi_pid,
        base_ns + 8_000_000,
        RenderApi::Unknown,
        true
    ));
    assert!(tracker.record_present_with_source(fb_pid, base_ns, RenderApi::Unknown, true));
    assert!(tracker.record_present_with_source(
        fb_pid,
        base_ns + 16_000_000,
        RenderApi::Unknown,
        true
    ));

    let active = tracker.active_present_pids_at(base_ns + 20_000_000, 1_000_000_000);
    assert_eq!(active[0].0, fb_pid);
    assert_eq!(active[0].1, 2);
    assert!(active.iter().any(|&(p, c, _)| p == dxgi_pid && c == 1));

    tracker.remove_pid(dxgi_pid);
    assert_eq!(tracker.buffered_frames(dxgi_pid), 0);
}

#[test]
fn session_stats_accumulator_histogram_and_samples() {
    let mut hist = SessionStatsAccumulator::new();
    for _ in 0..990 {
        hist.record_frame_time_ms(10.0);
    }
    for _ in 0..9 {
        hist.record_frame_time_ms(33.33);
    }
    hist.record_frame_time_ms(100.0);
    let summary = hist.summarize();
    assert_approx(summary.low1_fps, 25.0, 0.3, "hist 1% low");
    assert_approx(summary.low01_fps, 10.0, 0.3, "hist 0.1% low");

    let mut sampled = SessionStatsAccumulator::new();
    for _ in 0..9 {
        sampled.record_sample(60.0, 50.0, 40.0);
    }
    sampled.record_sample(60.0, 20.0, 10.0);
    let s = sampled.summarize();
    assert_approx(s.avg_fps, 60.0, 0.05, "sample avg fps");
    assert_approx(s.low1_fps, 20.0, 0.05, "sample 1% low");
    assert_approx(s.low01_fps, 10.0, 0.05, "sample 0.1% low");
}

#[test]
fn etw_event_classifier_matches_verified_ids() {
    assert_eq!(
        classify_etw_event(&DXGI_PROVIDER_GUID, EVENT_ID_DXGI_PRESENT_START),
        EtwEventKind::FramePresent {
            api: RenderApi::Dxgi
        }
    );
    assert_eq!(
        classify_etw_event(&DXGI_PROVIDER_GUID, EVENT_ID_DXGI_PRESENT_MPO_START),
        EtwEventKind::FramePresent {
            api: RenderApi::Dxgi
        }
    );
    assert_eq!(
        classify_etw_event(&DXGI_PROVIDER_GUID, EVENT_ID_DXGI_PRESENT_STOP),
        EtwEventKind::Ignored
    );
    assert_eq!(
        classify_etw_event(&DXGI_PROVIDER_GUID, EVENT_ID_DXGI_PRESENT_MPO_STOP),
        EtwEventKind::Ignored
    );
    assert_eq!(
        classify_etw_event(&D3D9_PROVIDER_GUID, EVENT_ID_D3D9_PRESENT_START),
        EtwEventKind::FramePresent {
            api: RenderApi::D3D9
        }
    );
    assert_eq!(
        classify_etw_event(&D3D9_PROVIDER_GUID, EVENT_ID_D3D9_PRESENT_STOP),
        EtwEventKind::Ignored
    );
    assert_eq!(
        classify_etw_event(&DXGKRNL_PROVIDER_GUID, EVENT_ID_DXGKRNL_PRESENT),
        EtwEventKind::FallbackPresent {
            api: RenderApi::Unknown
        }
    );
    for id in [
        EVENT_ID_DWM_SCHEDULE_PRESENT_START,
        EVENT_ID_DWM_DXGI_PRESENT_SUCCEEDED,
        EVENT_ID_DWM_OVERLAY_PRESENT_START,
        EVENT_ID_DWM_PRESENT,
    ] {
        assert_eq!(
            classify_etw_event(&DWM_CORE_PROVIDER_GUID, id),
            EtwEventKind::DwmPresent
        );
    }
}

#[test]
fn etw_engine_gracefully_degrades_without_admin() {
    let _ = stop_orphan_etw_session();
    let tracker = std::sync::Arc::new(std::sync::Mutex::new(FpsTracker::new()));
    let mut engine = EtwFpsEngine::start(tracker);
    let status = engine.wait_until_initialized(Duration::from_secs(2));
    let elevated = is_current_process_elevated();
    println!("ETW status (elevated={elevated}): {status:?}");

    if elevated {
        assert!(matches!(status, EtwStatus::Active | EtwStatus::Failed(_)));
    } else {
        assert_eq!(status, EtwStatus::AccessDeniedNeedsAdmin);
        assert!(!engine.is_running());
    }

    engine.stop();
    assert!(!engine.is_running());
    drop(engine);
}

fn spawn_sleeper() -> std::process::Child {
    Command::new("ping")
        .args(["-n", "30", "127.0.0.1"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn ping sleeper")
}

fn force_kill_pid(pid: u32) {
    let _ = Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[test]
fn session_detects_taskkill_under_1s_and_returns_handles_to_baseline() {
    let (tx, rx) = unbounded();
    let mut manager = SessionManager::new(tx);

    // Warm-up run to stabilize OS DLL/thread pool handle count baseline.
    let mut warm = spawn_sleeper();
    let warm_pid = warm.id();
    manager
        .start_session(warm_pid, "ping.exe", None, RenderApi::Dxgi, true)
        .expect("start warm session");
    let _ = rx.recv_timeout(Duration::from_secs(1)).expect("Started");
    force_kill_pid(warm_pid);
    let _ = rx.recv_timeout(Duration::from_secs(2)).expect("Ended");
    let _ = warm.wait();
    manager.reap_ended();

    let baseline = current_process_handle_count();
    let mut max_kill_ms = 0u128;

    for iter in 0..10u32 {
        let mut child = spawn_sleeper();
        let pid = child.id();
        manager
            .start_session(pid, "ping.exe", None, RenderApi::Dxgi, true)
            .expect("start child session");

        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(SessionEvent::Started(info)) => assert_eq!(info.pid, pid),
            other => panic!("expected Started event, got {other:?}"),
        }

        let kill_started = Instant::now();
        force_kill_pid(pid);
        let ended = rx
            .recv_timeout(Duration::from_millis(1000))
            .expect("Ended event must arrive within 1000ms of taskkill /F");
        let elapsed_ms = kill_started.elapsed().as_millis();
        max_kill_ms = max_kill_ms.max(elapsed_ms);

        match ended {
            SessionEvent::Ended {
                info, end_reason, ..
            } => {
                assert_eq!(info.pid, pid);
                assert_eq!(end_reason, SessionEndReason::ProcessExited);
            }
            other => panic!("expected Ended event, got {other:?}"),
        }
        assert!(manager.active_session().is_none());
        let _ = child.wait();
        manager.reap_ended();
        println!("kill iter={iter} pid={pid} detect_ms={elapsed_ms}");
    }

    let after = current_process_handle_count();
    let delta = (after as i64) - (baseline as i64);
    println!("handle check (10 kill cycles): baseline={baseline}, after={after}, delta={delta}, max_detect_ms={max_kill_ms}");
    assert!(
        delta <= 2,
        "handle leak detected across 10 kill cycles: baseline={baseline}, after={after}, delta={delta}"
    );
}

#[test]
fn session_stop_and_drop_emit_ended_exactly_once() {
    let (tx, rx) = unbounded();
    {
        let mut manager = SessionManager::new(tx.clone());
        let mut child = spawn_sleeper();
        let pid = child.id();
        manager
            .start_session(pid, "ping.exe", None, RenderApi::Dxgi, true)
            .expect("start session");
        manager.record_session_fps(60.0, 48.0, 35.0);

        let stopped = manager.stop_active_session(SessionEndReason::UserStopped);
        assert!(matches!(
            stopped,
            Some(SessionEvent::Ended {
                end_reason: SessionEndReason::UserStopped,
                ..
            })
        ));
        // Second stop must be a no-op.
        assert!(manager
            .stop_active_session(SessionEndReason::AppShutdown)
            .is_none());
        drop(manager);

        force_kill_pid(pid);
        let _ = child.wait();
    }

    let events: Vec<SessionEvent> = rx.try_iter().collect();
    let started_count = events
        .iter()
        .filter(|e| matches!(e, SessionEvent::Started(_)))
        .count();
    let ended_count = events
        .iter()
        .filter(|e| matches!(e, SessionEvent::Ended { .. }))
        .count();
    assert_eq!(started_count, 1);
    assert_eq!(ended_count, 1);

    // Dropping SessionManager with an active mock session emits AppShutdown once.
    let (tx2, rx2) = unbounded();
    {
        let mut manager2 = SessionManager::new(tx2);
        manager2
            .start_mock_session("MockGame.exe")
            .expect("start mock");
    }
    let events2: Vec<SessionEvent> = rx2.try_iter().collect();
    assert_eq!(events2.len(), 2);
    assert!(matches!(
        events2[1],
        SessionEvent::Ended {
            end_reason: SessionEndReason::AppShutdown,
            ..
        }
    ));
}

#[test]
fn process_helpers_and_scan_guardrails() {
    let before = current_process_handle_count();
    for _ in 0..10 {
        let _ = find_child_pids(std::process::id()).expect("find_child_pids");
    }
    let after = current_process_handle_count();
    assert!((after as i64) - (before as i64) <= 1);

    let cfg = GameDetectionConfig::default();
    assert!(!is_window_on_virtual_display(HWND::default(), &cfg));

    let (tx, _rx) = unbounded();
    let mut manager = SessionManager::new(tx);
    let tracker = FpsTracker::new();
    // Ensure self PID / blacklisted processes are never attached by scan_for_game.
    let mut strict_cfg = GameDetectionConfig {
        whitelist_exes: vec![std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default()],
        ..GameDetectionConfig::default()
    };
    strict_cfg.custom_game_paths.clear();
    assert!(scan_for_game(&strict_cfg, &tracker, &mut manager).is_none());
}
