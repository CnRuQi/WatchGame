use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use crossbeam_channel::unbounded;
use wg_core::config::{
    AnchorPosition, HudItemConfig, OverlayConfig, OverlayPreset, TextEdgeStyle, ThresholdColors,
};
use wg_core::handle::current_process_handle_count;
use wg_core::model::{
    ActiveSessionInfo, CpuMetrics, DiskMetrics, EtwStatus, FpsMetrics, GpuMetrics, GpuVendor,
    MemoryMetrics, MetricsSnapshot, NetworkMetrics, PresentMode, RenderApi, WeatherInfo,
};
use wg_overlay::{
    build_scene, classify_foreground_pure, clamp_font_size_delta, clamp_frame_time_ms, clamp_scale,
    compute_offsets_from_origin, compute_overlay_origin, encode_rgba_png, font_role_px, fps_color,
    keep_snapped_rect, list_available_hud_fonts, list_connected_monitors, parse_hotkey,
    resolve_text_edge, select_primary_gpu, should_show_for_foreground, snap_rect_to_bounds,
    temp_color, write_rgba_png, Backdrop, DibSurface, Edges, FontRole, ForegroundKind,
    ForegroundSnapshot, HotKeyParseError, OverlayController, OverlayEvent, OverlayRenderer, RectI,
    RgbaColor, FRAME_TIME_GRAPH_CAP_MS, MIN_FONT_PX,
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
            ..Default::default()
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
            fps: 120.0,
            frame_time_ms: 8.3,
            fps_1_low: 94.0,
            fps_01_low: 76.0,
            frame_time_history_ms: frame_times,
            sample_count: 1024,
            render_api: RenderApi::D3D12,
            mouse_polling_hz: Some(1000),
            present_mode: PresentMode::HardwareIndependentFlip,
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

fn make_idle_snapshot() -> MetricsSnapshot {
    let mut snap = make_synthetic_snapshot();
    snap.fps = FpsMetrics::default();
    snap.active_session = None;
    snap
}

#[test]
fn compact_bar_idle_hides_fps_and_ft_graph() {
    let snap = make_idle_snapshot();
    let cfg = OverlayConfig {
        preset: OverlayPreset::CompactBar,
        scale: 1.0,
        items: HudItemConfig::default(),
        ..Default::default()
    };

    let scene = build_scene(&cfg, &snap);
    assert_eq!(scene.height, 28, "compact bar height must be 28px at 96 DPI");
    assert!(
        scene.width <= 280,
        "idle compact bar width must be <= 280px, got {}",
        scene.width
    );
    assert!(scene.graph.is_none(), "idle compact bar must hide FT graph");
    assert!(
        scene.labels.iter().all(|l| !l.text.contains("--")),
        "idle compact bar must not contain '--' placeholders: {:?}",
        scene.labels.iter().map(|l| &l.text).collect::<Vec<_>>()
    );
    assert!(
        scene.labels.iter().all(|l| l.text != "FPS"),
        "idle compact bar must collapse FPS tag when hardware metrics exist"
    );

    // Also verify with real DirectWrite measurer.
    let mut renderer = OverlayRenderer::new().expect("OverlayRenderer::new");
    let dw_scene = renderer
        .build_measured_scene(&cfg, &snap, 1.0)
        .expect("build_measured_scene");
    assert_eq!(dw_scene.height, 28);
    assert!(
        dw_scene.width <= 280,
        "DirectWrite idle compact bar width must be <= 280px, got {}",
        dw_scene.width
    );
    assert!(dw_scene.graph.is_none());

    // DetailedCard also folds FPS hero and graph when idle.
    let card_game = build_scene(
        &OverlayConfig {
            preset: OverlayPreset::DetailedCard,
            ..Default::default()
        },
        &make_synthetic_snapshot(),
    );
    let card_idle = build_scene(
        &OverlayConfig {
            preset: OverlayPreset::DetailedCard,
            ..Default::default()
        },
        &snap,
    );
    assert!(card_idle.graph.is_none());
    assert!(
        card_idle.height < card_game.height,
        "idle DetailedCard ({}) must fold shorter than game state ({})",
        card_idle.height,
        card_game.height
    );
    assert!(
        (228..=340).contains(&card_idle.width),
        "idle DetailedCard width {} must stay inside [228, 340]",
        card_idle.width
    );
    assert!(
        card_idle.labels.iter().any(|l| l.text == "IDLE"),
        "idle DetailedCard header badge must be IDLE, got {:?}",
        card_idle.labels.iter().map(|l| &l.text).collect::<Vec<_>>()
    );

    // MinimalFps shows concise FPS ADMIN when ETW lacks permission.
    let mut admin_snap = snap;
    admin_snap.etw_status = EtwStatus::AccessDeniedNeedsAdmin;
    let minimal_admin = build_scene(
        &OverlayConfig {
            preset: OverlayPreset::MinimalFps,
            bg_opacity: 0.0,
            text_edge: TextEdgeStyle::Auto,
            ..Default::default()
        },
        &admin_snap,
    );
    assert_eq!(minimal_admin.height, 28);
    assert_eq!(minimal_admin.text_edge, TextEdgeStyle::Outline8);
    assert_eq!(minimal_admin.bg_color.a, 0.0);
    assert_eq!(minimal_admin.border_color.a, 0.0);
    assert!(minimal_admin.labels.iter().any(|l| l.text == "ADMIN"));
}

#[test]
fn compact_bar_game_width_budget() {
    let snap = make_synthetic_snapshot();
    let cfg = OverlayConfig {
        preset: OverlayPreset::CompactBar,
        scale: 1.0,
        items: HudItemConfig::default(),
        ..Default::default()
    };

    let scene = build_scene(&cfg, &snap);
    assert_eq!(scene.height, 28, "game compact bar height must be 28px");
    assert!(
        scene.width <= 460,
        "approx game compact bar width must be <= 460px, got {}",
        scene.width
    );
    assert!(scene.graph.is_some(), "game compact bar must show mini FT graph");
    assert!(
        scene.graph.as_ref().is_some_and(|g| g.title.is_empty()),
        "mini FT graph must not cover waveform with title text"
    );

    // Verify DirectWrite measurement also stays inside budget.
    let mut renderer = OverlayRenderer::new().expect("OverlayRenderer::new");
    let dw_scene = renderer
        .build_measured_scene(&cfg, &snap, 1.0)
        .expect("build_measured_scene");
    assert_eq!(dw_scene.height, 28);
    assert!(
        dw_scene.width <= 460,
        "DirectWrite game compact bar width must be <= 460px, got {}",
        dw_scene.width
    );
    println!(
        "CompactBar widths: approx={}x{}, dwrite={}x{}",
        scene.width, scene.height, dw_scene.width, dw_scene.height
    );
}

#[test]
fn bg_opacity_single_multiply() {
    let snap = make_synthetic_snapshot();
    let mut cfg = OverlayConfig {
        preset: OverlayPreset::CompactBar,
        bg_opacity: 0.72,
        ..Default::default()
    };
    // Even if bg_color[3] is < 255, alpha must come solely from config.bg_opacity.
    cfg.colors.bg_color = [11, 15, 23, 200];

    let scene = build_scene(&cfg, &snap);
    assert!(
        (0.71..=0.73).contains(&scene.bg_color.a),
        "expected bg_color.a in [0.71, 0.73], got {}",
        scene.bg_color.a
    );
    assert!(
        scene.labels.iter().all(|l| l.color.a >= 0.99),
        "foreground text labels must remain 100% opaque"
    );
    assert_eq!(
        resolve_text_edge(TextEdgeStyle::Auto, 0.72, OverlayPreset::CompactBar),
        TextEdgeStyle::Shadow
    );
    assert_eq!(
        resolve_text_edge(TextEdgeStyle::Auto, 0.20, OverlayPreset::CompactBar),
        TextEdgeStyle::Outline4
    );
    assert_eq!(
        resolve_text_edge(TextEdgeStyle::Auto, 0.0, OverlayPreset::MinimalFps),
        TextEdgeStyle::Outline8
    );

    // Verify rendered RGBA alpha channel on Transparent backdrop.
    let mut renderer = OverlayRenderer::new().expect("OverlayRenderer::new");
    let (rgba, w, h) = renderer
        .render_scene_rgba(&scene, Backdrop::Transparent)
        .expect("render_scene_rgba transparent");
    let px = |x: u32, y: u32| -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
    };
    assert_eq!(px(0, 0)[3], 0, "top-left corner outside radius must be transparent");
    assert_eq!(px(w - 1, 0)[3], 0, "top-right corner outside radius must be transparent");
    assert_eq!(px(0, h - 1)[3], 0, "bottom-left corner outside radius must be transparent");
    assert_eq!(
        px(w - 1, h - 1)[3],
        0,
        "bottom-right corner outside radius must be transparent"
    );
    // Sample inner padding area (pure background plate away from text).
    let plate_alpha = px(4, h / 2)[3];
    assert!(
        (178..=190).contains(&plate_alpha),
        "expected plate alpha in [178, 190], got {plate_alpha}"
    );
    let max_alpha = rgba.as_chunks::<4>().0.iter().map(|p| p[3]).max().unwrap_or(0);
    assert_eq!(max_alpha, 255, "rendered text pixels must reach full opacity 255");
}

#[test]
fn uwp_cloaked_shell_classification() {
    let mon = Some(RectI::new(0, 0, 1920, 1080));
    let full = Some(RectI::new(0, 0, 1920, 1080));
    let base = ForegroundSnapshot {
        is_null: false,
        is_self_overlay: false,
        is_desktop_or_shell_hwnd: false,
        effective_hwnd: 1001,
        effective_class: "UnityWndClass",
        effective_pid: 4242,
        effective_exe_name: None,
        is_visible: true,
        is_iconic: false,
        cloaked_flags: 0,
        uwp_children: &[],
        uwp_child_visible: true,
        uwp_child_cloaked_flags: 0,
        bounds: full,
        monitor_rect: mon,
    };

    // Normal fullscreen game matches TargetGame.
    assert_eq!(
        classify_foreground_pure(&base, 4242),
        ForegroundKind::TargetGame {
            hwnd: 1001,
            pid: 4242,
            bounds: RectI::new(0, 0, 1920, 1080),
            is_fullscreen: true,
        }
    );

    // DWMWA_CLOAKED != 0 hides (virtual desktop / suspended UWP).
    let cloaked = ForegroundSnapshot {
        cloaked_flags: 2,
        ..base
    };
    assert_eq!(
        classify_foreground_pure(&cloaked, 4242),
        ForegroundKind::DesktopOrShell
    );

    // Desktop / taskbar / shell classes hide.
    for cls in ["Progman", "WorkerW", "Shell_TrayWnd", "MultitaskingViewFrame"] {
        let shell = ForegroundSnapshot {
            effective_class: cls,
            ..base
        };
        assert_eq!(
            classify_foreground_pure(&shell, 4242),
            ForegroundKind::DesktopOrShell,
            "class {cls} must be classified as DesktopOrShell"
        );
    }

    // SearchHost / StartMenu CoreWindow hides, while a real game CoreWindow passes.
    let search_core = ForegroundSnapshot {
        effective_class: "Windows.UI.Core.CoreWindow",
        effective_exe_name: Some("SearchHost.exe"),
        ..base
    };
    assert_eq!(
        classify_foreground_pure(&search_core, 4242),
        ForegroundKind::DesktopOrShell
    );

    // UWP ApplicationFrameWindow unwraps Windows.UI.Core.CoreWindow child PID.
    let uwp_children = [(7777u32, "Windows.UI.Core.CoreWindow")];
    let uwp_frame = ForegroundSnapshot {
        effective_class: "ApplicationFrameWindow",
        effective_pid: 1200, // ApplicationFrameHost.exe
        uwp_children: &uwp_children,
        ..base
    };
    assert_eq!(
        classify_foreground_pure(&uwp_frame, 7777),
        ForegroundKind::TargetGame {
            hwnd: 1001,
            pid: 7777,
            bounds: RectI::new(0, 0, 1920, 1080),
            is_fullscreen: true,
        }
    );

    // Cloaked UWP child hides even if host frame reports uncloaked.
    let uwp_cloaked_child = ForegroundSnapshot {
        uwp_child_cloaked_flags: 1,
        ..uwp_frame
    };
    assert_eq!(
        classify_foreground_pure(&uwp_cloaked_child, 7777),
        ForegroundKind::DesktopOrShell
    );

    // Other app returns OtherApp.
    let other = ForegroundSnapshot {
        effective_pid: 9999,
        ..base
    };
    assert_eq!(
        classify_foreground_pure(&other, 4242),
        ForegroundKind::OtherApp {
            hwnd: 1001,
            pid: 9999
        }
    );

    // Self overlay returns SelfOverlay.
    let self_ov = ForegroundSnapshot {
        is_self_overlay: true,
        ..base
    };
    assert_eq!(
        classify_foreground_pure(&self_ov, 4242),
        ForegroundKind::SelfOverlay
    );
}

#[test]
fn negative_monitor_clamp_and_edge_snap() {
    let left_mon = RectI::new(-1920, -200, 0, 880);
    let size = (240, 28);

    // Out-of-bounds negative offsets clamp to 0 inward margin without going off-screen.
    assert_eq!(
        compute_overlay_origin(left_mon, size, AnchorPosition::TopLeft, -100, -100),
        (-1920, -200)
    );
    assert_eq!(
        compute_overlay_origin(left_mon, size, AnchorPosition::BottomRight, -50, -50),
        (-240, 852)
    );

    // Huge offsets stay strictly inside negative monitor coordinates.
    assert_eq!(
        compute_overlay_origin(left_mon, size, AnchorPosition::TopLeft, 9999, 9999),
        (-240, 852)
    );

    // Round-trip inverse stays strictly non-negative across corner anchors.
    for anchor in [
        AnchorPosition::TopLeft,
        AnchorPosition::TopRight,
        AnchorPosition::BottomLeft,
        AnchorPosition::BottomRight,
    ] {
        let origin = compute_overlay_origin(left_mon, size, anchor, 16, 24);
        assert!(origin.0 >= left_mon.left && origin.0 + size.0 <= left_mon.right);
        assert!(origin.1 >= left_mon.top && origin.1 + size.1 <= left_mon.bottom);
        let rt = compute_offsets_from_origin(left_mon, size, anchor, origin.0, origin.1);
        assert_eq!(rt, (16, 24), "round trip mismatch for {anchor:?}");
        assert!(rt.0 >= 0 && rt.1 >= 0);
    }

    // Snap near right+bottom edge on negative monitor and keep flush when expanding.
    let proposed = RectI::new(-248, 845, -8, 873);
    let (snapped, edges) = snap_rect_to_bounds(proposed, left_mon, 12);
    assert_eq!(
        edges,
        Edges {
            left: false,
            top: false,
            right: true,
            bottom: true
        }
    );
    assert_eq!(snapped, RectI::new(-240, 852, 0, 880));

    let expanded = keep_snapped_rect((400, 42), snapped, left_mon, edges);
    assert_eq!(expanded, RectI::new(-400, 838, 0, 880));
}

#[test]
fn png_export_produces_valid_png_header_and_chunks() {
    let w = 8u32;
    let h = 4u32;
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            rgba.extend_from_slice(&[(x * 32) as u8, (y * 64) as u8, 200, 255]);
        }
    }

    let png = encode_rgba_png(&rgba, w, h).expect("encode_rgba_png");
    assert_eq!(&png[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);

    // Walk all chunks and verify lengths, order, and trailing IEND.
    let mut pos = 8usize;
    let mut chunks = Vec::new();
    while pos < png.len() {
        let len = u32::from_be_bytes(png[pos..pos + 4].try_into().expect("len bytes")) as usize;
        let ctype = std::str::from_utf8(&png[pos + 4..pos + 8]).expect("chunk ascii");
        let data = &png[pos + 8..pos + 8 + len];
        chunks.push((ctype.to_string(), data.to_vec()));
        pos += 12 + len;
    }
    assert_eq!(pos, png.len(), "chunk boundaries must match exact file length");
    assert_eq!(chunks.len(), 3);
    assert_eq!(chunks[0].0, "IHDR");
    assert_eq!(chunks[0].1.len(), 13);
    assert_eq!(u32::from_be_bytes(chunks[0].1[0..4].try_into().expect("w")), w);
    assert_eq!(u32::from_be_bytes(chunks[0].1[4..8].try_into().expect("h")), h);
    assert_eq!(chunks[0].1[8], 8); // bit depth
    assert_eq!(chunks[0].1[9], 6); // RGBA color type

    assert_eq!(chunks[1].0, "IDAT");
    assert_eq!(&chunks[1].1[0..2], &[0x78, 0x01], "zlib header");
    assert_eq!(chunks[2].0, "IEND");
    assert!(chunks[2].1.is_empty());

    // Verify write_rgba_png creates parent dirs and writes identical bytes.
    let tmp_path = std::env::temp_dir()
        .join(format!("wg_overlay_png_test_{}", std::process::id()))
        .join("sample.png");
    write_rgba_png(&tmp_path, &rgba, w, h).expect("write_rgba_png");
    let disk = std::fs::read(&tmp_path).expect("read png back");
    assert_eq!(disk, png);
    let _ = std::fs::remove_dir_all(tmp_path.parent().expect("parent dir"));

    // Invalid buffer size must return error cleanly.
    assert!(encode_rgba_png(&[0; 12], w, h).is_err());
    assert!(encode_rgba_png(&[], 0, h).is_err());
}

#[test]
fn preset_dimensions_and_scaling() {
    let snap = make_synthetic_snapshot();
    let presets = [
        OverlayPreset::CompactBar,
        OverlayPreset::DetailedCard,
        OverlayPreset::FullMonitor,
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
                (scene.width as f32 - expected_w).abs() <= 4.0,
                "preset {preset:?} scale {scale}: width {} vs expected {expected_w}",
                scene.width
            );
            assert!(
                (scene.height as f32 - expected_h).abs() <= 2.0,
                "preset {preset:?} scale {scale}: height {} vs expected {expected_h}",
                scene.height
            );
        }

        // Verify FullMonitor uses dedicated DrawBarGrid for 20 logical cores.
        if preset == OverlayPreset::FullMonitor {
            assert!(
                (320..=400).contains(&base.width),
                "FullMonitor width {} must stay inside [320, 400]",
                base.width
            );
            assert!(base.labels.iter().any(|l| l.text.contains("P-CORE (6)")));
            assert!(base.labels.iter().any(|l| l.text.contains("E-CORE (8)")));
            assert_eq!(base.bar_grids.len(), 1);
            assert_eq!(base.bar_grids[0].items.len(), 20);
            let graph = base.graph.as_ref().expect("full monitor has graph");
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

    assert_eq!(
        compute_overlay_origin(bounds, size, AnchorPosition::TopLeft, -500, -300),
        (0, 0)
    );
    assert_eq!(
        compute_overlay_origin(bounds, size, AnchorPosition::TopLeft, 5000, 5000),
        (1720, 980)
    );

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
        preset: OverlayPreset::FullMonitor,
        scale: 1.25,
        ..Default::default()
    };
    cfg_multi.items.network = true;
    cfg_multi.items.disk_temp = true;

    let mut renderer = OverlayRenderer::new().expect("OverlayRenderer::new");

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

    for i in 0..50 {
        let mut s = snap.clone();
        s.fps.fps = 60.0 + (i % 90) as f32;
        s.fps.frame_time_ms = 1000.0 / s.fps.fps;
        renderer
            .render_snapshot(&cfg_multi, &s)
            .expect("render full monitor");
    }

    let recreates_after = renderer.surface_recreate_count();
    assert_eq!(
        recreates_after - recreates_before,
        1,
        "DIB surface must only recreate once when dimensions change"
    );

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
        hotkey_cycle_preset: String::new(),
        ..Default::default()
    };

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
    cfg.preset = OverlayPreset::DetailedCard;
    ctrl.update_config(cfg);
    ctrl.force_redraw();
    std::thread::sleep(Duration::from_millis(120));
    ctrl.set_locked(true);
    ctrl.set_preview(false);
    ctrl.shutdown();
    assert!(!ctrl.is_running());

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
        preview_mode: false,
        locked: true,
        preset: OverlayPreset::CompactBar,
        exclude_from_capture: false,
        hotkey_toggle: String::new(),
        hotkey_toggle_lock: String::new(),
        hotkey_reset_lows: String::new(),
        hotkey_cycle_preset: String::new(),
        ..Default::default()
    };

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

#[test]
fn foreground_visibility_rules_hide_when_unfocused_and_allow_unlocked_interaction() {
    let game_pid = 4242;
    let other_pid = 9999;

    assert!(!should_show_for_foreground(0, 0, false, false, true));
    assert!(should_show_for_foreground(game_pid, game_pid, false, true, false));
    assert!(should_show_for_foreground(game_pid, game_pid, false, false, false));
    assert!(!should_show_for_foreground(game_pid, other_pid, false, true, false));
    assert!(!should_show_for_foreground(game_pid, other_pid, false, false, false));
    assert!(should_show_for_foreground(game_pid, other_pid, true, false, false));
    assert!(!should_show_for_foreground(game_pid, other_pid, true, true, false));
    assert!(should_show_for_foreground(game_pid, other_pid, false, false, true));
    assert!(!should_show_for_foreground(game_pid, other_pid, false, true, true));
}

#[test]
fn custom_font_family_and_size_delta_scene_and_render() {
    let snap = make_synthetic_snapshot();
    assert_eq!(clamp_font_size_delta(-10.0), -3.0);
    assert_eq!(clamp_font_size_delta(20.0), 6.0);
    assert_eq!(clamp_font_size_delta(f32::NAN), 0.0);

    // Minimum floor must stay >= 7.5 even at smallest scale and negative delta.
    assert!(font_role_px(FontRole::Label, 0.75, -3.0) >= MIN_FONT_PX);
    assert!(font_role_px(FontRole::Unit, 0.5, -3.0) >= 7.5);
    assert!(
        font_role_px(FontRole::Value, 1.0, 4.0) > font_role_px(FontRole::Value, 1.0, 0.0),
        "positive font_size_delta must increase rendered px"
    );

    let base_cfg = OverlayConfig {
        preset: OverlayPreset::CompactBar,
        scale: 1.0,
        font_family: String::new(),
        font_size_delta: 0.0,
        ..Default::default()
    };
    let larger_cfg = OverlayConfig {
        font_family: "  Consolas  ".to_string(),
        font_size_delta: 4.0,
        ..base_cfg.clone()
    };
    let missing_font_cfg = OverlayConfig {
        font_family: "NonExistentWatchGameFont_XYZ".to_string(),
        font_size_delta: -2.0,
        ..base_cfg.clone()
    };

    let base_scene = build_scene(&base_cfg, &snap);
    let larger_scene = build_scene(&larger_cfg, &snap);
    let missing_scene = build_scene(&missing_font_cfg, &snap);

    assert_eq!(larger_scene.font_family, "Consolas");
    assert_eq!(larger_scene.font_size_delta, 4.0);
    assert!(larger_scene.width > base_scene.width);
    assert!(larger_scene.height > base_scene.height);
    assert_eq!(missing_scene.font_family, "NonExistentWatchGameFont_XYZ");
    assert_eq!(missing_scene.font_size_delta, -2.0);
    assert!(missing_scene.width < base_scene.width);

    // DirectWrite rendering must succeed both for an installed font and fallback gracefully for missing font.
    let mut renderer = OverlayRenderer::new().expect("OverlayRenderer::new");
    let (w1, h1) = renderer
        .render_snapshot(&larger_cfg, &snap)
        .expect("render custom font");
    assert!(w1 > 0 && h1 > 0);
    let (w2, h2) = renderer
        .render_snapshot(&missing_font_cfg, &snap)
        .expect("render fallback font");
    assert!(w2 > 0 && h2 > 0);
}

#[test]
fn bg_blur_frosted_plate_renders_with_transparent_corners() {
    let snap = make_synthetic_snapshot();
    let base_cfg = OverlayConfig {
        preset: OverlayPreset::CompactBar,
        bg_opacity: 0.72,
        bg_blur: false,
        ..Default::default()
    };
    let blur_cfg = OverlayConfig {
        bg_blur: true,
        ..base_cfg.clone()
    };

    let base_scene = build_scene(&base_cfg, &snap);
    let blur_scene = build_scene(&blur_cfg, &snap);
    assert!(!base_scene.bg_blur);
    assert!(blur_scene.bg_blur);

    let mut renderer = OverlayRenderer::new().expect("OverlayRenderer::new");
    let (rgba_plain, w1, h1) = renderer
        .render_scene_rgba(&base_scene, Backdrop::Transparent)
        .expect("render plain");
    let (rgba_blur, w2, h2) = renderer
        .render_scene_rgba(&blur_scene, Backdrop::Transparent)
        .expect("render bg_blur");
    assert_eq!((w1, h1), (w2, h2));

    let px = |buf: &[u8], x: u32, y: u32| -> [u8; 4] {
        let i = ((y * w2 + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    };
    assert_eq!(px(&rgba_blur, 0, 0)[3], 0, "top-left corner must stay alpha==0");
    assert_eq!(px(&rgba_blur, w2 - 1, 0)[3], 0, "top-right corner must stay alpha==0");
    assert_eq!(px(&rgba_blur, 0, h2 - 1)[3], 0, "bottom-left corner must stay alpha==0");
    assert_eq!(
        px(&rgba_blur, w2 - 1, h2 - 1)[3],
        0,
        "bottom-right corner must stay alpha==0"
    );

    let nonzero_px = rgba_blur.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count();
    assert!(nonzero_px > 1000, "frosted plate must draw visible pixels");
    assert_ne!(
        rgba_plain, rgba_blur,
        "bg_blur=true must visually differ from plain single-layer plate"
    );
}

#[test]
fn weather_item_toggle_and_missing_data_fold() {
    let mut snap_with_wx = make_synthetic_snapshot();
    snap_with_wx.weather = Some(WeatherInfo {
        city: "北京".to_string(),
        temp_c: 18.2,
        condition: "晴".to_string(),
        updated_unix_ms: 1_700_000_000_000,
    });
    let snap_no_wx = make_synthetic_snapshot();

    for preset in [
        OverlayPreset::CompactBar,
        OverlayPreset::DetailedCard,
        OverlayPreset::FullMonitor,
    ] {
        let mut cfg_off = OverlayConfig {
            preset,
            ..Default::default()
        };
        cfg_off.items.weather = false;
        let mut cfg_on = cfg_off.clone();
        cfg_on.items.weather = true;

        let s_off_wx = build_scene(&cfg_off, &snap_with_wx);
        let s_on_no_wx = build_scene(&cfg_on, &snap_no_wx);
        let s_on_wx = build_scene(&cfg_on, &snap_with_wx);

        assert!(
            s_off_wx.labels.iter().all(|l| !l.text.contains("北京")),
            "{preset:?}: weather off must not render weather label"
        );
        assert!(
            s_on_no_wx
                .labels
                .iter()
                .all(|l| l.text != "WX" && !l.text.contains("北京")),
            "{preset:?}: missing weather data must not reserve placeholder"
        );
        assert_eq!(
            (s_off_wx.width, s_off_wx.height),
            (s_on_no_wx.width, s_on_no_wx.height),
            "{preset:?}: missing weather must have zero footprint"
        );
        assert!(
            s_on_wx
                .labels
                .iter()
                .any(|l| l.text == "北京 18°C 晴"),
            "{preset:?}: enabled weather with data must display short label"
        );
    }
}

#[test]
fn enum_fonts_and_monitors_smoke() {
    let fonts = list_available_hud_fonts();
    println!("available HUD fonts ({}): {:?}", fonts.len(), fonts);
    assert!(!fonts.is_empty(), "expected at least one installed HUD font");

    let monitors = list_connected_monitors();
    println!("connected monitors ({}): {:?}", monitors.len(), monitors);
    assert!(!monitors.is_empty(), "expected at least one connected monitor");
}

#[test]
fn detailed_and_full_monitor_no_label_truncation_or_overlap() {
    use wg_overlay::{ApproxMeasurer, OverlayScene, TextAlign, TextMeasurer};

    fn make_qa_game_snapshot() -> MetricsSnapshot {
        let mut snap = make_synthetic_snapshot();
        snap.cpu.total_usage_pct = 28.0;
        snap.cpu.p_core_usage_pct = Some(36.0);
        snap.cpu.e_core_usage_pct = Some(17.0);
        snap.cpu.avg_clock_mhz = 4120.0;
        snap.cpu.p_core_clock_mhz = Some(4520.0);
        snap.cpu.e_core_clock_mhz = Some(3120.0);
        snap.cpu.temp_c = Some(67.0);
        snap.cpu.power_w = Some(45.0);
        if let Some(gpu) = snap.gpus.iter_mut().find(|g| !g.is_virtual) {
            gpu.name = "NVIDIA GeForce RTX 3060 Laptop GPU".to_string();
            gpu.usage_pct = 86.0;
            gpu.temp_c = Some(71.0);
            gpu.clock_mhz = Some(1860);
            gpu.power_w = Some(79.0);
            gpu.fan_pct = Some(62.0);
            gpu.vram_used_mb = 4812.0;
            gpu.vram_total_mb = 6144.0;
            gpu.vram_usage_pct = 78.3;
        }
        snap.memory.used_mb = 14540.0;
        snap.memory.total_mb = 32768.0;
        snap.memory.usage_pct = 44.4;
        snap.disks[0].temp_c = Some(43.0);
        snap.disks[0].read_mb_s = 14.2;
        snap.disks[0].write_mb_s = 3.6;
        snap.network[0].download_kb_s = 1229.0;
        snap.network[0].upload_kb_s = 82.0;
        snap.fps.fps = 120.0;
        snap.fps.frame_time_ms = 8.3;
        snap.fps.fps_1_low = 94.0;
        snap.fps.fps_01_low = 76.0;
        snap.fps.present_mode = PresentMode::HardwareIndependentFlip;
        snap.fps.render_api = RenderApi::D3D12;
        snap.fps.mouse_polling_hz = Some(1000);
        snap.active_session = Some(ActiveSessionInfo {
            session_id: 1,
            exe_name: "StarRail.exe".to_string(),
            pid: 1234,
            elapsed_secs: 14 * 60 + 22, // 14:22
            render_api: RenderApi::D3D12,
            ..Default::default()
        });
        snap
    }

    fn make_qa_idle_snapshot() -> MetricsSnapshot {
        let mut snap = make_qa_game_snapshot();
        snap.fps = FpsMetrics {
            mouse_polling_hz: Some(1000),
            ..Default::default()
        };
        snap.active_session = None;
        snap.cpu.total_usage_pct = 14.0;
        snap.cpu.temp_c = Some(52.0);
        snap.cpu.power_w = Some(18.0);
        if let Some(gpu) = snap.gpus.iter_mut().find(|g| !g.is_virtual) {
            gpu.usage_pct = 12.0;
            gpu.temp_c = Some(48.0);
            gpu.clock_mhz = Some(1860);
            gpu.power_w = Some(14.0);
            gpu.fan_pct = Some(62.0);
        }
        snap
    }

    fn assert_scene_labels_fit(name: &str, scene: &OverlayScene) {
        let mut approx = ApproxMeasurer;
        for (i, a) in scene.labels.iter().enumerate() {
            let est_w =
                approx.measure_width_with_delta(&a.text, a.font, scene.scale, scene.font_size_delta);
            assert!(
                a.rect.w + 0.5 >= est_w,
                "{name}: label '{}' rect.w ({:.1}) < approx text width ({:.1}) [align={:?}]",
                a.text,
                a.rect.w,
                est_w,
                a.align
            );
            assert!(
                a.rect.x >= -0.5 && a.rect.right() <= scene.width as f32 + 0.5,
                "{name}: label '{}' out of bounds: x={:.1}..{:.1}, scene.w={}",
                a.text,
                a.rect.x,
                a.rect.right(),
                scene.width
            );
            for b in scene.labels.iter().skip(i + 1) {
                let y_overlap = (a.rect.y.max(b.rect.y)) < (a.rect.bottom().min(b.rect.bottom()) - 2.0 * scene.scale);
                if !y_overlap {
                    continue;
                }
                let (left, right) = if a.rect.x <= b.rect.x { (a, b) } else { (b, a) };
                assert!(
                    left.rect.right() <= right.rect.x + 0.05,
                    "{name}: overlapping labels on same row: '{}' [{:.1}..{:.1}] vs '{}' [{:.1}..{:.1}]",
                    left.text,
                    left.rect.x,
                    left.rect.right(),
                    right.text,
                    right.rect.x,
                    right.rect.right(),
                );
                if right.align == TextAlign::Right {
                    assert!(
                        right.rect.x - left.rect.right() >= 3.5 * scene.scale,
                        "{name}: insufficient gap ({:.1}px) between '{}' and right-aligned '{}'",
                        right.rect.x - left.rect.right(),
                        left.text,
                        right.text
                    );
                }
            }
        }
    }

    let game_snap = make_qa_game_snapshot();
    let idle_snap = make_qa_idle_snapshot();

    let mut cfg_detailed = OverlayConfig {
        preset: OverlayPreset::DetailedCard,
        scale: 1.0,
        ..Default::default()
    };
    cfg_detailed.items.cpu_usage = true;
    cfg_detailed.items.cpu_temp = true;
    cfg_detailed.items.cpu_clock = true;
    cfg_detailed.items.cpu_power = true;
    cfg_detailed.items.cpu_pe_cores = true;
    cfg_detailed.items.gpu_usage = true;
    cfg_detailed.items.gpu_temp = true;
    cfg_detailed.items.gpu_clock = true;
    cfg_detailed.items.gpu_power = true;
    cfg_detailed.items.gpu_fan = true;
    cfg_detailed.items.vram = true;
    cfg_detailed.items.ram = true;
    cfg_detailed.items.network = true;
    cfg_detailed.items.disk_temp = true;
    cfg_detailed.items.mouse_hz = true;
    cfg_detailed.items.session_time = true;

    let cfg_full = OverlayConfig {
        preset: OverlayPreset::FullMonitor,
        scale: 1.0,
        ..Default::default()
    };

    let cases = [
        ("detailed_game_dark", &cfg_detailed, &game_snap, 228..=340, Backdrop::DarkGame),
        ("detailed_idle_snow", &cfg_detailed, &idle_snap, 228..=340, Backdrop::LightSnow),
        ("full_monitor_dark", &cfg_full, &game_snap, 320..=400, Backdrop::DarkGame),
    ];

    let mut renderer = OverlayRenderer::new().expect("OverlayRenderer::new");
    let out_dir = std::env::temp_dir().join("wg_overlay_fix_qa");

    for (name, cfg, snap, width_range, backdrop) in cases {
        let approx_scene = build_scene(cfg, snap);
        assert!(
            width_range.contains(&approx_scene.width),
            "{name} approx width {} out of {:?}",
            approx_scene.width,
            width_range
        );
        assert_scene_labels_fit(&format!("{name}/approx"), &approx_scene);

        let dw_scene = renderer
            .build_measured_scene(cfg, snap, 1.0)
            .expect("build_measured_scene");
        assert!(
            width_range.contains(&dw_scene.width),
            "{name} dwrite width {} out of {:?}",
            dw_scene.width,
            width_range
        );
        assert_scene_labels_fit(&format!("{name}/dwrite"), &dw_scene);
        println!(
            "{name}: approx={}x{}, dwrite={}x{}",
            approx_scene.width, approx_scene.height, dw_scene.width, dw_scene.height
        );

        if name == "detailed_game_dark" {
            assert!(dw_scene.labels.iter().any(|l| l.text == "Indep · D3D12 · 14:22"));
            assert!(dw_scene.labels.iter().any(|l| l.text == "71°C · 1860M · 79W · F62%"));
        } else if name == "detailed_idle_snow" {
            assert!(dw_scene.labels.iter().any(|l| l.text == "IDLE"));
            assert!(dw_scene.labels.iter().any(|l| l.text == "48°C · 1860M · 14W · F62%"));
            assert!(dw_scene.labels.iter().all(|l| l.text != "MON"));
        } else if name == "full_monitor_dark" {
            assert!(dw_scene.labels.iter().any(|l| l.text == "86% · 71°C · 1860M · 79W · F62%"));
        }

        let (rgba, w, h) = renderer
            .render_scene_rgba(&dw_scene, backdrop)
            .expect("render_scene_rgba");
        let _ = write_rgba_png(&out_dir.join(format!("{name}.png")), &rgba, w, h);
    }
}
