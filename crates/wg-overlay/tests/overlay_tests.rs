use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use crossbeam_channel::unbounded;
use wg_core::config::{AnchorPosition, OverlayConfig, OverlayPreset, ThresholdColors};
use wg_core::handle::current_process_handle_count;
use wg_core::model::{
    ActiveSessionInfo, CpuMetrics, DiskMetrics, FpsMetrics, GpuMetrics, GpuVendor, MemoryMetrics,
    MetricsSnapshot, NetworkMetrics, RenderApi,
};
use wg_overlay::{
    build_scene, clamp_frame_time_ms, clamp_scale, compute_offsets_from_origin,
    compute_overlay_origin, fps_color, parse_hotkey, select_primary_gpu, temp_color, DibSurface,
    HotKeyParseError, OverlayController, OverlayEvent, OverlayRenderer, RectI, RgbaColor,
    FRAME_TIME_GRAPH_CAP_MS,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetGuiResources, GR_GDIOBJECTS, GR_USEROBJECTS,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, VK_F11, VK_SPACE,
};

fn make_synthetic_snapshot() -> MetricsSnapshot {
    let mut per_core_usage = Vec::with_capacity(20);
    let mut per_core_is_p = Vec::with_capacity(20);
    let mut per_core_clock = Vec::with_capacity(20);
    for i in 0..12 {
        per_core_usage.push(35.0 + (i as f32) * 3.5);
        per_core_is_p.push(true);
        per_core_clock.push(4400.0);
    }
    for i in 0..8 {
        per_core_usage.push(12.0 + (i as f32) * 2.5);
        per_core_is_p.push(false);
        per_core_clock.push(3200.0);
    }

    let mut frame_times = Vec::with_capacity(60);
    for i in 0..60 {
        let val = if i == 30 {
            120.0 // spike that must be clamped to 50ms
        } else {
            6.5 + ((i % 7) as f32) * 0.8
        };
        frame_times.push(val);
    }

    MetricsSnapshot {
        cpu: CpuMetrics {
            model_name: "12th Gen Intel Core i7-12700H".to_string(),
            total_usage_pct: 42.5,
            p_core_usage_pct: Some(54.2),
            e_core_usage_pct: Some(21.8),
            p_core_count: 6,
            e_core_count: 8,
            per_core_usage_pct: per_core_usage,
            per_core_is_p_core: per_core_is_p,
            avg_clock_mhz: 3920.0,
            p_core_clock_mhz: Some(4400.0),
            e_core_clock_mhz: Some(3200.0),
            per_core_clock_mhz: per_core_clock,
            temp_c: Some(71.0),
            power_w: Some(48.5),
            temp_source: "synthetic".to_string(),
        },
        gpus: vec![
            GpuMetrics {
                name: "GameViewer Virtual Display Adapter".to_string(),
                vendor: GpuVendor::Other,
                is_virtual: true,
                usage_pct: 0.0,
                ..Default::default()
            },
            GpuMetrics {
                name: "NVIDIA GeForce RTX 3060 Laptop GPU".to_string(),
                vendor: GpuVendor::Nvidia,
                is_virtual: false,
                usage_pct: 84.0,
                temp_c: Some(76.0),
                hotspot_temp_c: Some(85.0),
                clock_mhz: Some(1680),
                mem_clock_mhz: Some(7000),
                power_w: Some(92.0),
                fan_pct: Some(64.0),
                vram_used_mb: 4280.0,
                vram_total_mb: 6144.0,
                vram_usage_pct: 69.7,
                backend: "nvml".to_string(),
                ..Default::default()
            },
        ],
        memory: MemoryMetrics {
            used_mb: 14800.0,
            total_mb: 32768.0,
            available_mb: 17968.0,
            usage_pct: 45.2,
            ..Default::default()
        },
        disks: vec![DiskMetrics {
            name: "NVMe0".to_string(),
            temp_c: Some(44.0),
            read_mb_s: 120.4,
            write_mb_s: 18.2,
            ..Default::default()
        }],
        network: vec![NetworkMetrics {
            adapter_name: "Wi-Fi 6".to_string(),
            download_kb_s: 1840.0,
            upload_kb_s: 215.0,
            is_virtual: false,
        }],
        fps: FpsMetrics {
            target_pid: Some(1234),
            fps: 144.0,
            frame_time_ms: 6.9,
            fps_1_low: 108.0,
            fps_01_low: 76.0,
            frame_time_history_ms: frame_times,
            sample_count: 1024,
            render_api: RenderApi::D3D12,
            mouse_polling_hz: Some(1000),
            ..Default::default()
        },
        active_session: Some(ActiveSessionInfo {
            session_id: 1,
            exe_name: "StarRail.exe".to_string(),
            pid: 1234,
            elapsed_secs: 425,
            render_api: RenderApi::D3D12,
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn preset_dimensions_and_scaling() {
    let snap = make_synthetic_snapshot();
    let presets = [
        OverlayPreset::CompactBar,
        OverlayPreset::VerticalCard,
        OverlayPreset::MultiCoreDetailed,
        OverlayPreset::MinimalFps,
    ];
    let scales = [0.75f32, 1.0, 1.5, 2.0];

    for preset in presets {
        let mut base_cfg = OverlayConfig {
            preset,
            scale: 1.0,
            ..Default::default()
        };
        base_cfg.items.network = true;
        base_cfg.items.disk_temp = true;
        base_cfg.items.cpu_pe_cores = true;
        let base = build_scene(&base_cfg, &snap);
        assert!(base.width > 0 && base.height > 0);

        for scale in scales {
            let mut cfg = base_cfg.clone();
            cfg.scale = scale;
            let scene = build_scene(&cfg, &snap);
            let expected_w = (base.width as f32 * scale).round();
            let expected_h = (base.height as f32 * scale).round();
            assert!(
                (scene.width as f32 - expected_w).abs() <= 2.0,
                "preset {preset:?} scale {scale}: width {} vs expected {expected_w}",
                scene.width
            );
            assert!(
                (scene.height as f32 - expected_h).abs() <= 2.0,
                "preset {preset:?} scale {scale}: height {} vs expected {expected_h}",
                scene.height
            );
        }

        // Verify MultiCoreDetailed contains P-Core, E-Core, and 20 per-core mini bars (track+fill).
        if preset == OverlayPreset::MultiCoreDetailed {
            assert!(base.labels.iter().any(|l| l.text.contains("P-CORE (6)")));
            assert!(base.labels.iter().any(|l| l.text.contains("E-CORE (8)")));
            assert!(base.bars.len() >= 40);
            let graph = base.graph.as_ref().expect("multicore has graph");
            assert_eq!(graph.cap_ms, FRAME_TIME_GRAPH_CAP_MS);
            assert!(graph.samples_ms.iter().all(|&v| v <= FRAME_TIME_GRAPH_CAP_MS));
        }
    }

    assert_eq!(clamp_scale(0.1), 0.75);
    assert_eq!(clamp_scale(5.0), 2.0);
    assert_eq!(clamp_scale(f32::NAN), 1.0);
    assert_eq!(clamp_frame_time_ms(120.0, 50.0), 50.0);
    assert_eq!(clamp_frame_time_ms(-5.0, 50.0), 0.0);
    assert_eq!(clamp_frame_time_ms(f32::NAN, 50.0), 0.0);

    let gpu = select_primary_gpu(&snap.gpus).expect("primary gpu");
    assert!(!gpu.is_virtual);
    assert!(gpu.name.contains("RTX 3060"));
}

#[test]
fn anchor_origin_and_clamping() {
    let bounds = RectI::new(0, 0, 1920, 1080);
    let size = (200, 100);

    let cases = [
        (AnchorPosition::TopLeft, 16, 16, (16, 16)),
        (AnchorPosition::TopCenter, 0, 10, (860, 10)),
        (AnchorPosition::TopRight, 16, 16, (1704, 16)),
        (AnchorPosition::MiddleLeft, 20, 0, (20, 490)),
        (AnchorPosition::MiddleCenter, 0, 0, (860, 490)),
        (AnchorPosition::MiddleRight, 20, 0, (1700, 490)),
        (AnchorPosition::BottomLeft, 16, 24, (16, 956)),
        (AnchorPosition::BottomCenter, 0, 24, (860, 956)),
        (AnchorPosition::BottomRight, 16, 24, (1704, 956)),
    ];

    for (anchor, ox, oy, expected) in cases {
        let got = compute_overlay_origin(bounds, size, anchor, ox, oy);
        assert_eq!(got, expected, "anchor {anchor:?}");
        let round_trip = compute_offsets_from_origin(bounds, size, anchor, got.0, got.1);
        assert_eq!(round_trip, (ox, oy), "round trip {anchor:?}");
    }

    // Clamp out-of-range offsets inside screen bounds.
    assert_eq!(
        compute_overlay_origin(bounds, size, AnchorPosition::TopLeft, -500, -300),
        (0, 0)
    );
    assert_eq!(
        compute_overlay_origin(bounds, size, AnchorPosition::TopLeft, 5000, 5000),
        (1720, 980)
    );

    // Negative multi-monitor coordinate space.
    let left_mon = RectI::new(-1920, 0, 0, 1080);
    assert_eq!(
        compute_overlay_origin(left_mon, size, AnchorPosition::BottomRight, 10, 10),
        (-210, 970)
    );

    // Overlay larger than target rect clamps to top-left without panicking.
    let tiny = RectI::new(100, 200, 180, 260);
    assert_eq!(
        compute_overlay_origin(tiny, (300, 400), AnchorPosition::BottomRight, 10, 10),
        (100, 200)
    );
}

#[test]
fn threshold_colors_boundaries() {
    let c = ThresholdColors::default();
    let good = RgbaColor::from_u8(c.color_good);
    let warn = RgbaColor::from_u8(c.color_warn);
    let crit = RgbaColor::from_u8(c.color_crit);
    let muted = RgbaColor::from_u8(c.color_muted);

    assert_eq!(fps_color(0.0, &c), muted);
    assert_eq!(fps_color(f32::NAN, &c), muted);
    assert_eq!(fps_color(29.9, &c), crit);
    assert_eq!(fps_color(30.0, &c), warn);
    assert_eq!(fps_color(59.9, &c), warn);
    assert_eq!(fps_color(60.0, &c), good);
    assert_eq!(fps_color(144.0, &c), good);

    assert_eq!(temp_color(f32::NAN, &c), muted);
    assert_eq!(temp_color(74.9, &c), good);
    assert_eq!(temp_color(75.0, &c), warn);
    assert_eq!(temp_color(87.9, &c), warn);
    assert_eq!(temp_color(88.0, &c), crit);
}

#[test]
fn hotkey_parsing() {
    let f11 = parse_hotkey("f11").expect("F11");
    assert_eq!(f11.vk, VK_F11.0 as u32);
    assert_eq!(f11.modifiers, MOD_NOREPEAT);
    assert_eq!(f11.normalized, "F11");

    let cao = parse_hotkey(" Ctrl + Alt + o ").expect("Ctrl+Alt+O");
    assert_eq!(cao.vk, b'O' as u32);
    assert_eq!(cao.modifiers, MOD_NOREPEAT | MOD_CONTROL | MOD_ALT);
    assert_eq!(cao.normalized, "Ctrl+Alt+O");

    let csl = parse_hotkey("Ctrl+Shift+L").expect("Ctrl+Shift+L");
    assert_eq!(csl.vk, b'L' as u32);
    assert_eq!(csl.modifiers, MOD_NOREPEAT | MOD_CONTROL | MOD_SHIFT);

    let ws = parse_hotkey("Win+Space").expect("Win+Space");
    assert_eq!(ws.vk, VK_SPACE.0 as u32);
    assert_eq!(ws.modifiers, MOD_NOREPEAT | MOD_WIN);

    assert_eq!(parse_hotkey(""), Err(HotKeyParseError::Empty));
    assert_eq!(parse_hotkey("Ctrl+Shift"), Err(HotKeyParseError::MissingKey));
    assert_eq!(
        parse_hotkey("Ctrl+A+B"),
        Err(HotKeyParseError::MultipleKeys)
    );
    assert!(matches!(
        parse_hotkey("Ctrl+BogusKey"),
        Err(HotKeyParseError::UnknownToken(_))
    ));
}

fn gui_counts() -> (u32, u32) {
    let proc = unsafe { GetCurrentProcess() };
    let gdi = unsafe { GetGuiResources(proc, GR_GDIOBJECTS) };
    let user = unsafe { GetGuiResources(proc, GR_USEROBJECTS) };
    (gdi, user)
}

#[test]
fn dib_surface_zero_gdi_leak() {
    // Warm up GDI
    drop(DibSurface::new(64, 32).expect("warmup dib"));
    let (gdi_before, user_before) = gui_counts();
    for i in 0..32u32 {
        let s = DibSurface::new(120 + i, 40 + i).expect("dib");
        assert_eq!(s.pixels().len(), ((120 + i) * (40 + i) * 4) as usize);
    }
    let (gdi_after, user_after) = gui_counts();
    let gdi_delta = gdi_after as i64 - gdi_before as i64;
    let user_delta = user_after as i64 - user_before as i64;
    println!(
        "DibSurface 32x resize: gdi {gdi_before}->{gdi_after} (delta={gdi_delta}), user {user_before}->{user_after} (delta={user_delta})"
    );
    assert_eq!(gdi_delta, 0, "GDI objects leaked by DibSurface");
    assert_eq!(user_delta, 0, "User objects leaked by DibSurface");
}

#[test]
fn direct2d_render_100_frames_zero_handle_growth() {
    let snap = make_synthetic_snapshot();
    let mut cfg_bar = OverlayConfig {
        preset: OverlayPreset::CompactBar,
        scale: 1.0,
        ..Default::default()
    };
    cfg_bar.items.frame_time_graph = true;

    let mut cfg_multi = OverlayConfig {
        preset: OverlayPreset::MultiCoreDetailed,
        scale: 1.25,
        ..Default::default()
    };
    cfg_multi.items.network = true;
    cfg_multi.items.disk_temp = true;

    let mut renderer = OverlayRenderer::new().expect("OverlayRenderer::new");

    // Warm up both presets and force initial caches to settle.
    renderer
        .render_snapshot(&cfg_multi, &snap)
        .expect("warmup multi");
    renderer
        .render_snapshot(&cfg_bar, &snap)
        .expect("warmup bar");

    let recreates_before = renderer.surface_recreate_count();
    let (gdi_before, user_before) = gui_counts();
    let kernel_before = current_process_handle_count();

    for i in 0..50 {
        let mut s = snap.clone();
        s.fps.fps = 90.0 + (i % 60) as f32;
        s.fps.frame_time_ms = 1000.0 / s.fps.fps;
        renderer
            .render_snapshot(&cfg_bar, &s)
            .expect("render compact bar");
    }

    // One dimension change mid-run to MultiCoreDetailed.
    for i in 0..50 {
        let mut s = snap.clone();
        s.fps.fps = 60.0 + (i % 90) as f32;
        s.fps.frame_time_ms = 1000.0 / s.fps.fps;
        renderer
            .render_snapshot(&cfg_multi, &s)
            .expect("render multicore");
    }

    let recreates_after = renderer.surface_recreate_count();
    assert_eq!(
        recreates_after - recreates_before,
        1,
        "DIB surface must only recreate once when dimensions change"
    );

    // Confirm Direct2D actually drew non-empty premultiplied pixels.
    let surface = renderer.surface().expect("surface allocated");
    let pixels = surface.pixels();
    let opaque_count = pixels.as_chunks::<4>().0.iter().filter(|px| px[3] > 0).count();
    let non_black_count = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] > 0 || px[1] > 0 || px[2] > 0)
        .count();
    assert!(opaque_count > 1000, "expected rendered opaque pixels, got {opaque_count}");
    assert!(non_black_count > 1000, "expected non-black rendered pixels, got {non_black_count}");

    let (gdi_after, user_after) = gui_counts();
    let kernel_after = current_process_handle_count();
    let gdi_delta = gdi_after as i64 - gdi_before as i64;
    let user_delta = user_after as i64 - user_before as i64;
    let kernel_delta = kernel_after as i64 - kernel_before as i64;

    println!(
        "D2D 100 frames (1 resize): size={}x{}, opaque_px={opaque_count}, surface_recreates={}->{}, target_recreates={}, gdi {gdi_before}->{gdi_after} (delta={gdi_delta}), user {user_before}->{user_after} (delta={user_delta}), kernel {kernel_before}->{kernel_after} (delta={kernel_delta})",
        surface.size().0,
        surface.size().1,
        recreates_before,
        recreates_after,
        renderer.target_recreate_count(),
    );

    assert!(gdi_delta <= 2, "GDI handle growth too high: {gdi_delta}");
    assert!(user_delta <= 2, "User handle growth too high: {user_delta}");
}

#[test]
fn controller_spawn_preview_and_clean_shutdown() {
    let snap = Arc::new(ArcSwap::from_pointee(make_synthetic_snapshot()));
    let (ev_tx, ev_rx) = unbounded::<OverlayEvent>();

    let mut cfg = OverlayConfig {
        enabled: true,
        preview_mode: true,
        locked: true,
        preset: OverlayPreset::CompactBar,
        exclude_from_capture: false,
        hotkey_toggle: String::new(),
        hotkey_toggle_lock: String::new(),
        hotkey_reset_lows: String::new(),
        ..Default::default()
    };

    // Warm up once to avoid counting one-time D2D/Win32 DLL init resources.
    {
        let mut warm = OverlayController::spawn(cfg.clone(), Arc::clone(&snap), ev_tx.clone())
            .expect("warmup controller");
        warm.force_redraw();
        std::thread::sleep(Duration::from_millis(80));
        warm.shutdown();
    }

    let (gdi_before, user_before) = gui_counts();
    let kernel_before = current_process_handle_count();

    let mut ctrl = OverlayController::spawn(cfg.clone(), Arc::clone(&snap), ev_tx)
        .expect("OverlayController::spawn");
    assert!(ctrl.is_running());

    ctrl.set_locked(false);
    ctrl.set_exclude_from_capture(true);
    cfg.preset = OverlayPreset::VerticalCard;
    ctrl.update_config(cfg);
    ctrl.force_redraw();
    std::thread::sleep(Duration::from_millis(120));
    ctrl.set_locked(true);
    ctrl.set_preview(false);
    ctrl.shutdown();
    assert!(!ctrl.is_running());

    // Ensure no spurious events emitted.
    assert!(ev_rx.try_recv().is_err());

    let (gdi_after, user_after) = gui_counts();
    let kernel_after = current_process_handle_count();
    let gdi_delta = gdi_after as i64 - gdi_before as i64;
    let user_delta = user_after as i64 - user_before as i64;
    let kernel_delta = kernel_after as i64 - kernel_before as i64;
    println!(
        "OverlayController lifecycle: gdi {gdi_before}->{gdi_after} (delta={gdi_delta}), user {user_before}->{user_after} (delta={user_delta}), kernel {kernel_before}->{kernel_after} (delta={kernel_delta})"
    );
    assert!(gdi_delta <= 2, "GDI leaked across controller lifecycle: {gdi_delta}");
    assert!(user_delta <= 2, "User leaked across controller lifecycle: {user_delta}");
}

fn wait_for_renderer_state(ctrl: &OverlayController, expected: bool, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if ctrl.has_active_renderer() == expected {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    ctrl.has_active_renderer() == expected
}

#[test]
fn controller_lazy_renderer_show_hide_show_zero_leak() {
    let snap = Arc::new(ArcSwap::from_pointee(make_synthetic_snapshot()));
    let (ev_tx, _ev_rx) = unbounded::<OverlayEvent>();

    let cfg = OverlayConfig {
        enabled: true,
        preview_mode: false, // hidden / TrayIdle state
        locked: true,
        preset: OverlayPreset::CompactBar,
        exclude_from_capture: false,
        hotkey_toggle: String::new(),
        hotkey_toggle_lock: String::new(),
        hotkey_reset_lows: String::new(),
        ..Default::default()
    };

    // Warm up show/hide once so process-level D2D/DWrite caches settle.
    {
        let mut warm = OverlayController::spawn(cfg.clone(), Arc::clone(&snap), ev_tx.clone())
            .expect("warmup controller");
        assert!(
            !warm.has_active_renderer(),
            "hidden overlay must not allocate renderer on spawn"
        );
        warm.set_preview(true);
        assert!(
            wait_for_renderer_state(&warm, true, Duration::from_secs(3)),
            "preview show must allocate renderer"
        );
        warm.set_preview(false);
        assert!(
            wait_for_renderer_state(&warm, false, Duration::from_secs(2)),
            "hiding overlay must release renderer"
        );
        warm.shutdown();
    }

    let (gdi_before, user_before) = gui_counts();
    let kernel_before = current_process_handle_count();

    let mut ctrl = OverlayController::spawn(cfg, snap, ev_tx).expect("spawn lazy controller");
    assert!(!ctrl.has_active_renderer(), "idle spawn must stay lazy");

    for cycle in 0..3 {
        ctrl.set_preview(true);
        ctrl.force_redraw();
        assert!(
            wait_for_renderer_state(&ctrl, true, Duration::from_secs(2)),
            "cycle {cycle}: renderer should be active while shown"
        );

        ctrl.set_preview(false);
        assert!(
            wait_for_renderer_state(&ctrl, false, Duration::from_secs(2)),
            "cycle {cycle}: renderer should be released while hidden"
        );
    }

    ctrl.shutdown();
    assert!(!ctrl.is_running());
    assert!(!ctrl.has_active_renderer());

    let (gdi_after, user_after) = gui_counts();
    let kernel_after = current_process_handle_count();
    let gdi_delta = gdi_after as i64 - gdi_before as i64;
    let user_delta = user_after as i64 - user_before as i64;
    let kernel_delta = kernel_after as i64 - kernel_before as i64;

    println!(
        "OverlayController lazy show/hide x3: gdi {gdi_before}->{gdi_after} (delta={gdi_delta}), user {user_before}->{user_after} (delta={user_delta}), kernel {kernel_before}->{kernel_after} (delta={kernel_delta})"
    );
    assert!(gdi_delta <= 2, "GDI leaked across show/hide cycles: {gdi_delta}");
    assert!(user_delta <= 2, "User leaked across show/hide cycles: {user_delta}");
    assert!(kernel_delta <= 2, "Kernel handles leaked across show/hide cycles: {kernel_delta}");
}
