use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::Utc;
use crossbeam_channel::unbounded;
use wg_core::config::{AnchorPosition, OverlayConfig, OverlayPreset, TextEdgeStyle};
use wg_core::handle::current_process_handle_count;
use wg_core::model::{
    ActiveSessionInfo, AlertState, BenchmarkStatus, CpuMetrics, DiskMetrics, EtwStatus,
    ExportFormat, FpsMetrics, GpuMetrics, GpuVendor, MemoryMetrics, MetricsSnapshot,
    NetworkMetrics, PawnIoStatus, PresentMode, RenderApi, SessionEndReason, SessionSampleRow,
};
use wg_fps::{SessionEvent, SessionManager};
use wg_overlay::{write_rgba_png, Backdrop, OverlayRenderer};
use wg_sensors::{ProcessScanner, SensorEngine, SensorEngineConfig};
use wg_storage::{StorageDb, StorageHandle};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn unique_temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "WatchGame_selftest_{tag}_{}_{nanos}",
        std::process::id()
    ))
}

pub fn run_selftest(mode: &str, iterations: usize, out_dir: Option<&str>) -> i32 {
    let res = match mode {
        "sensors" => selftest_sensors(),
        "handles" => selftest_handles(iterations.max(1)),
        "session-kill" => selftest_session_kill(),
        "storage" => selftest_storage(),
        "render-overlay" => selftest_render_overlay(out_dir),
        other => Err(format!(
            "unknown --selftest mode '{other}' (expected sensors | handles | session-kill | storage | render-overlay)"
        )),
    };

    match res {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("SELFTEST FAILED [{mode}]: {err}");
            1
        }
    }
}

pub(crate) fn build_demo_game_snapshot() -> MetricsSnapshot {
    let mut per_core_usage_pct = Vec::with_capacity(20);
    let mut per_core_is_p_core = Vec::with_capacity(20);
    let mut per_core_clock_mhz = Vec::with_capacity(20);
    let p_loads = [46.0, 22.0, 58.0, 19.0, 63.0, 31.0, 42.0, 18.0, 51.0, 24.0, 38.0, 16.0];
    let e_loads = [18.0, 22.0, 14.0, 11.0, 26.0, 19.0, 15.0, 12.0];
    for &u in &p_loads {
        per_core_usage_pct.push(u);
        per_core_is_p_core.push(true);
        per_core_clock_mhz.push(4500.0 + (u - 30.0) * 6.0);
    }
    for &u in &e_loads {
        per_core_usage_pct.push(u);
        per_core_is_p_core.push(false);
        per_core_clock_mhz.push(3100.0 + (u - 16.0) * 8.0);
    }

    let mut frame_time_history_ms = Vec::with_capacity(60);
    for i in 0..60usize {
        let wave = ((i as f32) * 0.42).sin() * 0.65 + ((i as f32) * 0.91).cos() * 0.35;
        let ms = match i {
            18 => 21.8,
            37 => 26.4,
            51 => 19.5,
            _ => (8.33 + wave).clamp(6.8, 11.2),
        };
        frame_time_history_ms.push(ms);
    }

    MetricsSnapshot {
        timestamp_unix_ms: Utc::now().timestamp_millis(),
        etw_status: EtwStatus::Active,
        cpu: CpuMetrics {
            model_name: "12th Gen Intel Core i7-12700H".to_string(),
            total_usage_pct: 28.4,
            p_core_usage_pct: Some(35.7),
            e_core_usage_pct: Some(17.1),
            p_core_count: 6,
            e_core_count: 8,
            per_core_usage_pct,
            per_core_is_p_core,
            avg_clock_mhz: 4120.0,
            p_core_clock_mhz: Some(4520.0),
            e_core_clock_mhz: Some(3120.0),
            per_core_clock_mhz,
            temp_c: Some(67.0),
            power_w: Some(45.2),
            temp_source: "PawnIO MSR".to_string(),
            p_core_temp_c: Some(71.0),
            e_core_temp_c: Some(61.0),
            power_pp0_w: Some(36.8),
            time_usage_pct: Some(19.2),
            usage_source: "PDH Utility".to_string(),
            power_source: "PawnIO MSR".to_string(),
            pawnio_status: PawnIoStatus::Installed {
                version: "2.2.0".to_string(),
            },
        },
        gpus: vec![GpuMetrics {
            name: "NVIDIA GeForce RTX 3060 Laptop GPU".to_string(),
            vendor: GpuVendor::Nvidia,
            is_virtual: false,
            luid: None,
            usage_pct: 86.0,
            temp_c: Some(71.0),
            hotspot_temp_c: Some(79.4),
            clock_mhz: Some(1860),
            mem_clock_mhz: Some(7001),
            power_w: Some(79.0),
            power_instant_w: Some(79.0),
            power_avg_w: Some(77.4),
            power_limit_w: Some(80.0),
            fan_pct: Some(62.0),
            fan_rpm: None,
            vram_used_mb: 4820.0,
            vram_total_mb: 6144.0,
            vram_usage_pct: 78.4,
            backend: "NVML".to_string(),
        }],
        memory: MemoryMetrics {
            used_mb: 14540.8,
            total_mb: 32460.8,
            available_mb: 17920.0,
            usage_pct: 44.8,
            commit_used_mb: 18534.4,
            commit_total_mb: 38912.0,
        },
        disks: vec![DiskMetrics {
            name: "NVMe SSD".to_string(),
            mount_point: Some("C:\\".to_string()),
            total_gb: 953.0,
            used_gb: 686.0,
            temp_c: Some(43.0),
            read_mb_s: 14.2,
            write_mb_s: 3.6,
            active_pct: 8.0,
        }],
        network: vec![NetworkMetrics {
            adapter_name: "Intel Wi-Fi 6 AX201".to_string(),
            download_kb_s: 1228.8,
            upload_kb_s: 82.0,
            is_virtual: false,
        }],
        fps: FpsMetrics {
            target_pid: Some(18420),
            fps: 120.0,
            frame_time_ms: 8.3,
            fps_1_low: 94.0,
            fps_01_low: 76.0,
            frame_time_history_ms,
            sample_count: 1440,
            is_degraded: false,
            render_api: RenderApi::D3D12,
            mouse_polling_hz: Some(1000),
            present_mode: PresentMode::HardwareIndependentFlip,
            primary_swapchain: 0x0000_01C4_2200_1000,
        },
        active_session: Some(ActiveSessionInfo {
            session_id: 1,
            exe_name: "StarRail.exe".to_string(),
            exe_path: Some(r"D:\Games\Star Rail\StarRail.exe".to_string()),
            pid: 18420,
            start_time_unix: Utc::now().timestamp() - 862,
            elapsed_secs: 862,
            render_api: RenderApi::D3D12,
            is_mock: false,
        }),
        ..Default::default()
    }
}

fn build_demo_idle_snapshot() -> MetricsSnapshot {
    let mut snap = build_demo_game_snapshot();
    snap.active_session = None;
    snap.fps = FpsMetrics {
        mouse_polling_hz: Some(1000),
        ..Default::default()
    };
    snap.cpu.total_usage_pct = 14.2;
    snap.cpu.temp_c = Some(52.0);
    snap.cpu.power_w = Some(18.5);
    if let Some(g) = snap.gpus.first_mut() {
        g.usage_pct = 12.0;
        g.temp_c = Some(48.0);
        g.power_w = Some(14.0);
        g.power_instant_w = Some(14.0);
        g.power_avg_w = Some(13.8);
    }
    snap
}

fn build_demo_admin_warn_snapshot() -> MetricsSnapshot {
    let mut snap = build_demo_idle_snapshot();
    snap.etw_status = EtwStatus::AccessDeniedNeedsAdmin;
    snap
}

fn base_overlay_cfg(preset: OverlayPreset) -> OverlayConfig {
    let mut cfg = OverlayConfig {
        preset,
        ..Default::default()
    };
    if matches!(preset, OverlayPreset::DetailedCard | OverlayPreset::FullMonitor) {
        cfg.items.cpu_pe_cores = true;
        cfg.items.cpu_clock = true;
        cfg.items.cpu_power = true;
        cfg.items.gpu_clock = true;
        cfg.items.gpu_fan = true;
        cfg.items.vram = true;
        cfg.items.network = true;
        cfg.items.disk_temp = true;
        cfg.items.session_time = true;
        cfg.items.fps_01_low = true;
        cfg.items.mouse_hz = true;
    }
    if preset == OverlayPreset::MinimalFps {
        cfg.bg_opacity = 0.0;
        cfg.text_edge = TextEdgeStyle::Outline8;
        cfg.items.frame_time = false;
        cfg.items.fps_1_low = false;
    }
    cfg
}

fn verify_and_write_case(
    renderer: &mut OverlayRenderer,
    out_dir: &Path,
    filename: &str,
    cfg: &OverlayConfig,
    snap: &MetricsSnapshot,
    dpi_scale: f32,
    backdrop: Backdrop,
) -> Result<serde_json::Value, String> {
    let scene = renderer
        .build_measured_scene(cfg, snap, dpi_scale)
        .map_err(|e| format!("{filename} build_measured_scene failed: {e}"))?;
    let (rgba, width, height) = renderer
        .render_scene_rgba(&scene, backdrop)
        .map_err(|e| format!("{filename} render_scene_rgba failed: {e}"))?;
    let path = out_dir.join(filename);
    write_rgba_png(&path, &rgba, width, height)
        .map_err(|e| format!("{filename} write_rgba_png failed: {e}"))?;

    let bytes = fs::metadata(&path)
        .map_err(|e| format!("{filename} stat failed: {e}"))?
        .len();
    if bytes < 64 {
        return Err(format!("{filename} unexpectedly small ({bytes} bytes)"));
    }

    let mut checks = serde_json::Map::new();
    match filename {
        "compact_game_dark.png" | "compact_game_snow.png" => {
            if height != 34 || width > 460 {
                return Err(format!(
                    "{filename} size assertion failed: got {width}x{height} (expected h=34, w<=460)"
                ));
            }
        }
        "compact_idle_dark.png" => {
            let has_dashes = scene.labels.iter().any(|l| l.text.contains("--"));
            if has_dashes || scene.graph.is_some() || width > 280 || height != 34 {
                return Err(format!(
                    "{filename} idle assertion failed: size={width}x{height}, has_dashes={has_dashes}, has_graph={}",
                    scene.graph.is_some()
                ));
            }
        }
        "compact_dpi150_neon.png" => {
            if height != 51 {
                return Err(format!(
                    "{filename} DPI 1.5x assertion failed: got {width}x{height} (expected h=51)"
                ));
            }
        }
        "detailed_game_dark.png" => {
            if !(228..=268).contains(&width) {
                return Err(format!(
                    "{filename} width assertion failed: got {width}x{height} (expected w in 228..=268)"
                ));
            }
        }
        "detailed_idle_snow.png" => {
            if !(228..=268).contains(&width) || scene.graph.is_some() {
                return Err(format!(
                    "{filename} idle assertion failed: size={width}x{height}, has_graph={}",
                    scene.graph.is_some()
                ));
            }
        }
        "full_monitor_dark.png" => {
            if !(320..=400).contains(&width) || scene.bar_grids.is_empty() {
                return Err(format!(
                    "{filename} full_monitor assertion failed: size={width}x{height}, bar_grids={}",
                    scene.bar_grids.len()
                ));
            }
        }
        "minimal_admin_warn.png" => {
            let has_admin = scene.labels.iter().any(|l| l.text.contains("ADMIN"));
            if !has_admin {
                return Err(format!("{filename} missing ADMIN label"));
            }
        }
        "compact_alpha.png" => {
            let pixel_alpha = |x: u32, y: u32| -> u8 {
                let idx = ((y as usize) * (width as usize) + (x as usize)) * 4 + 3;
                rgba.get(idx).copied().unwrap_or(0)
            };
            let corner_tl = pixel_alpha(0, 0);
            let corner_tr = pixel_alpha(width.saturating_sub(1), 0);
            let corner_bl = pixel_alpha(0, height.saturating_sub(1));
            let corner_br = pixel_alpha(width.saturating_sub(1), height.saturating_sub(1));
            let max_alpha = rgba
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| p[3])
                .max()
                .unwrap_or(0);
            // Sample top-row interior plate pixels (away from rounded corners and glyphs).
            let mut plate_samples = Vec::new();
            let y_plate = 2.min(height.saturating_sub(1));
            for x in (width / 6)..(width * 5 / 6) {
                plate_samples.push(pixel_alpha(x, y_plate));
            }
            let plate_median = if plate_samples.is_empty() {
                0
            } else {
                plate_samples.sort_unstable();
                plate_samples[plate_samples.len() / 2]
            };
            checks.insert("corners_alpha".into(), serde_json::json!([corner_tl, corner_tr, corner_bl, corner_br]));
            checks.insert("plate_alpha_median".into(), serde_json::json!(plate_median));
            checks.insert("max_alpha".into(), serde_json::json!(max_alpha));
            if corner_tl != 0 || corner_tr != 0 || corner_bl != 0 || corner_br != 0 {
                return Err(format!(
                    "{filename} corners not transparent: [{corner_tl},{corner_tr},{corner_bl},{corner_br}]"
                ));
            }
            if !(212..=226).contains(&plate_median) {
                return Err(format!(
                    "{filename} plate alpha out of [212,226]: {plate_median}"
                ));
            }
            if max_alpha != 255 {
                return Err(format!(
                    "{filename} expected opaque glyph alpha=255, got {max_alpha}"
                ));
            }
        }
        "compact_transparent_snow.png"
        | "compact_transparent_dark.png"
        | "compact_rec_alert_snow.png" => {
            if height != 34 {
                return Err(format!(
                    "{filename} height assertion failed: got {width}x{height} (expected h=34)"
                ));
            }
            for lbl in &scene.labels {
                if lbl.rect.x < 0.0 || lbl.rect.x + lbl.rect.w > width as f32 + 0.5 {
                    return Err(format!(
                        "{filename} label '{}' clipped out of bounds [0,{width}]: x={} w={}",
                        lbl.text, lbl.rect.x, lbl.rect.w
                    ));
                }
            }
            if filename == "compact_rec_alert_snow.png" {
                let has_rec = scene.labels.iter().any(|l| l.text.contains("REC"));
                if !has_rec || scene.alert_glow.is_none() {
                    return Err(format!(
                        "{filename} missing REC badge ({has_rec}) or alert_glow ({})",
                        scene.alert_glow.is_some()
                    ));
                }
            }
        }
        _ => {}
    }

    Ok(serde_json::json!({
        "file": filename,
        "width": width,
        "height": height,
        "bytes": bytes,
        "checks": checks,
    }))
}

fn selftest_render_overlay(out_dir_arg: Option<&str>) -> Result<(), String> {
    let out_dir = match out_dir_arg {
        Some(raw) if !raw.trim().is_empty() => PathBuf::from(raw.trim()),
        _ => std::env::temp_dir().join("wg-overlay-selftest"),
    };
    fs::create_dir_all(&out_dir)
        .map_err(|e| format!("failed to create output dir '{}': {e}", out_dir.display()))?;

    let mut renderer = OverlayRenderer::new()
        .map_err(|e| format!("OverlayRenderer::new failed: {e}"))?;

    let game_snap = build_demo_game_snapshot();
    let idle_snap = build_demo_idle_snapshot();
    let admin_snap = build_demo_admin_warn_snapshot();

    let compact_cfg = base_overlay_cfg(OverlayPreset::CompactBar);
    let mut compact_blur_cfg = compact_cfg.clone();
    compact_blur_cfg.bg_blur = true;
    // Rich opt-in layout (what existing power users may have enabled) for overlap review.
    let mut compact_rich_cfg = compact_cfg.clone();
    compact_rich_cfg.items.fps_1_low = true;
    compact_rich_cfg.items.frame_time = true;
    compact_rich_cfg.items.cpu_clock = true;
    compact_rich_cfg.items.cpu_power = true;
    compact_rich_cfg.items.gpu_clock = true;
    compact_rich_cfg.items.gpu_power = true;
    compact_rich_cfg.items.vram = true;
    let mut compact_transparent_cfg = compact_cfg.clone();
    compact_transparent_cfg.bg_opacity = 0.0;
    compact_transparent_cfg.anchor = AnchorPosition::TopCenter;
    let mut rec_alert_snap = game_snap.clone();
    rec_alert_snap.benchmark = BenchmarkStatus {
        active: true,
        target_exe: Some("StarRail.exe".to_string()),
        elapsed_secs: 24.0,
        remaining_secs: Some(36.0),
        frame_count: 2880,
        last_result: None,
    };
    rec_alert_snap.alerts = AlertState {
        cpu_overheat: true,
        gpu_overheat: true,
        low_fps: false,
        summary: "CPU/GPU 高温".to_string(),
    };
    let minimal_cfg = base_overlay_cfg(OverlayPreset::MinimalFps);
    let detailed_cfg = base_overlay_cfg(OverlayPreset::DetailedCard);
    let full_cfg = base_overlay_cfg(OverlayPreset::FullMonitor);

    let cases: [(&str, &OverlayConfig, &MetricsSnapshot, f32, Backdrop); 16] = [
        ("compact_game_dark.png", &compact_cfg, &game_snap, 1.0, Backdrop::DarkGame),
        ("compact_game_snow.png", &compact_cfg, &game_snap, 1.0, Backdrop::LightSnow),
        ("compact_idle_dark.png", &compact_cfg, &idle_snap, 1.0, Backdrop::DarkGame),
        ("compact_dpi150_neon.png", &compact_cfg, &game_snap, 1.5, Backdrop::HighContrastNeon),
        ("minimal_outline_dark.png", &minimal_cfg, &game_snap, 1.0, Backdrop::DarkGame),
        ("minimal_outline_snow.png", &minimal_cfg, &game_snap, 1.0, Backdrop::LightSnow),
        ("minimal_admin_warn.png", &minimal_cfg, &admin_snap, 1.0, Backdrop::DarkGame),
        ("detailed_game_dark.png", &detailed_cfg, &game_snap, 1.0, Backdrop::DarkGame),
        ("detailed_idle_snow.png", &detailed_cfg, &idle_snap, 1.0, Backdrop::LightSnow),
        ("full_monitor_dark.png", &full_cfg, &game_snap, 1.0, Backdrop::DarkGame),
        ("compact_alpha.png", &compact_cfg, &game_snap, 1.0, Backdrop::Transparent),
        ("compact_blur_dark.png", &compact_blur_cfg, &game_snap, 1.0, Backdrop::DarkGame),
        ("compact_rich_dark.png", &compact_rich_cfg, &game_snap, 1.0, Backdrop::DarkGame),
        ("compact_transparent_snow.png", &compact_transparent_cfg, &game_snap, 1.0, Backdrop::LightSnow),
        ("compact_transparent_dark.png", &compact_transparent_cfg, &game_snap, 1.0, Backdrop::DarkGame),
        ("compact_rec_alert_snow.png", &compact_transparent_cfg, &rec_alert_snap, 1.0, Backdrop::LightSnow),
    ];

    let mut results = Vec::with_capacity(cases.len());
    for (filename, cfg, snap, dpi_scale, backdrop) in cases {
        let entry = verify_and_write_case(&mut renderer, &out_dir, filename, cfg, snap, dpi_scale, backdrop)?;
        results.push(entry);
    }

    let report = serde_json::json!({
        "test": "render-overlay",
        "out_dir": out_dir.to_string_lossy(),
        "count": results.len(),
        "files": results,
    });
    println!("{}", serde_json::to_string_pretty(&report).unwrap_or_else(|_| report.to_string()));
    println!(
        "SELFTEST RENDER-OVERLAY OK: {} images written to {}",
        cases.len(),
        out_dir.display()
    );
    Ok(())
}

fn selftest_sensors() -> Result<(), String> {
    let engine = SensorEngine::new(SensorEngineConfig::default());
    let _baseline = engine.poll_once_sync();
    thread::sleep(Duration::from_millis(250));
    let snap = engine.poll_once_sync();

    let json = serde_json::to_string_pretty(&snap)
        .map_err(|e| format!("failed to serialize snapshot JSON: {e}"))?;
    println!("{json}");

    if snap.cpu.model_name.trim().is_empty() || snap.cpu.model_name == "Unknown CPU" {
        return Err(format!("invalid CPU model name: '{}'", snap.cpu.model_name));
    }
    if snap.cpu.per_core_usage_pct.is_empty() {
        return Err("CPU per-core usage vector is empty".to_string());
    }
    if snap.cpu.p_core_count == 0 && snap.cpu.e_core_count == 0 {
        return Err("CPU P/E core topology counts are both zero".to_string());
    }
    if snap.gpus.is_empty() {
        return Err("no real GPU detected after virtual adapter filtering".to_string());
    }
    if snap.gpus.iter().any(|g| g.is_virtual) {
        return Err("virtual GPU leaked into real GPU list".to_string());
    }
    let mut seen_names = std::collections::HashSet::new();
    for g in &snap.gpus {
        let key = g.name.trim().to_ascii_lowercase();
        if !seen_names.insert(key) {
            return Err(format!("duplicate GPU entry detected: '{}'", g.name));
        }
    }
    if snap.memory.total_mb <= 1024.0 {
        return Err(format!(
            "implausible total RAM: {:.1} MB",
            snap.memory.total_mb
        ));
    }
    if snap.disks.is_empty() {
        return Err("no disks detected".to_string());
    }
    if snap
        .network
        .iter()
        .any(|n| !n.download_kb_s.is_finite() || !n.upload_kb_s.is_finite())
    {
        return Err("non-finite network throughput detected".to_string());
    }

    println!(
        "SELFTEST SENSORS OK: cpu='{}' P={} E={} gpus={} ram={:.0}/{:.0}MB disks={} net={}",
        snap.cpu.model_name,
        snap.cpu.p_core_count,
        snap.cpu.e_core_count,
        snap.gpus.len(),
        snap.memory.used_mb,
        snap.memory.total_mb,
        snap.disks.len(),
        snap.network.len()
    );
    Ok(())
}

fn selftest_handles(iterations: usize) -> Result<(), String> {
    let engine = SensorEngine::new(SensorEngineConfig::default());
    let mut scanner = ProcessScanner::new();

    for _ in 0..3 {
        let _ = engine.poll_once_sync();
        let _ = scanner.scan_top(30);
    }

    let before = current_process_handle_count();
    let start = Instant::now();
    for _ in 0..iterations {
        let _ = engine.poll_once_sync();
        let top = scanner.scan_top(30);
        if top.is_empty() {
            return Err("ProcessScanner::scan_top(30) returned empty list".to_string());
        }
    }
    let elapsed_ms = start.elapsed().as_millis();
    let after = current_process_handle_count();
    let delta = after as i64 - before as i64;

    let report = serde_json::json!({
        "test": "handles",
        "iterations": iterations,
        "elapsed_ms": elapsed_ms,
        "before": before,
        "after": after,
        "delta": delta,
        "threshold": 5
    });
    println!("{report}");
    println!("before={before} after={after} delta={delta} iterations={iterations} elapsed_ms={elapsed_ms}");

    if delta > 5 {
        return Err(format!(
            "handle leak exceeded threshold: before={before}, after={after}, delta={delta} (> 5)"
        ));
    }
    Ok(())
}

fn selftest_session_kill() -> Result<(), String> {
    let temp_dir = unique_temp_dir("session_kill");
    fs::create_dir_all(&temp_dir).map_err(|e| format!("create temp dir failed: {e}"))?;
    let db_path = temp_dir.join("session_kill.db");

    let result = (|| -> Result<(), String> {
        let storage = StorageHandle::open_with_path(&db_path)
            .map_err(|e| format!("open temp storage failed: {e}"))?;
        let (event_tx, event_rx) = unbounded::<SessionEvent>();
        let mut manager = SessionManager::new(event_tx);

        let handles_before = current_process_handle_count();

        let mut child = Command::new("cmd")
            .args(["/c", "ping", "-n", "30", "127.0.0.1", ">nul"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("failed to spawn test child process: {e}"))?;
        let pid = child.id();

        let started_unix = Utc::now().timestamp();
        let db_id = storage
            .start_session(
                "ping-selftest.exe",
                None,
                Some(pid),
                started_unix,
                RenderApi::Unknown,
                true,
            )
            .map_err(|e| format!("storage.start_session failed: {e}"))?;

        let info = manager
            .start_session(pid, "ping-selftest.exe", None, RenderApi::Unknown, true)
            .map_err(|e| format!("SessionManager::start_session failed: {e}"))?;
        manager.set_active_session_id(db_id);

        let _ = event_rx.recv_timeout(Duration::from_millis(500));

        thread::sleep(Duration::from_millis(300));

        let kill_issued = Instant::now();
        let kill_status = Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("failed to execute taskkill: {e}"))?;
        if !kill_status.success() {
            return Err(format!("taskkill failed with status {kill_status}"));
        }

        let ended_event = loop {
            let rem = Duration::from_millis(1000).saturating_sub(kill_issued.elapsed());
            if rem.is_zero() {
                return Err("timed out (>1000ms) waiting for SessionEvent::Ended".to_string());
            }
            match event_rx.recv_timeout(rem) {
                Ok(SessionEvent::Ended {
                    end_time_unix,
                    duration_s,
                    end_reason,
                    avg_fps,
                    low1_fps,
                    low01_fps,
                    ..
                }) => {
                    break (
                        end_time_unix,
                        duration_s,
                        end_reason,
                        avg_fps,
                        low1_fps,
                        low01_fps,
                    );
                }
                Ok(SessionEvent::Started(_)) => continue,
                Err(_) => {
                    return Err("timed out waiting for SessionEvent::Ended".to_string());
                }
            }
        };
        let detect_ms = kill_issued.elapsed().as_millis();

        let (end_time_unix, duration_s, end_reason, avg_fps, low1_fps, low01_fps) = ended_event;
        if end_reason != SessionEndReason::ProcessExited {
            return Err(format!(
                "expected end_reason=process_exited, got {:?}",
                end_reason
            ));
        }

        manager.reap_ended();
        let _ = child.wait();
        drop(child);

        storage
            .end_session(
                db_id,
                end_time_unix,
                duration_s as i64,
                Some(avg_fps),
                Some(low1_fps),
                Some(low01_fps),
                end_reason,
            )
            .map_err(|e| format!("storage.end_session failed: {e}"))?;

        let detail = storage
            .get_session_detail(db_id)
            .map_err(|e| format!("storage.get_session_detail failed: {e}"))?
            .ok_or_else(|| "saved session row missing".to_string())?;

        if detail.summary.end_time_unix.is_none() {
            return Err("DB end_time is NULL after ProcessExited".to_string());
        }
        if detail.summary.end_reason != Some(SessionEndReason::ProcessExited) {
            return Err(format!(
                "DB end_reason mismatch: {:?}",
                detail.summary.end_reason
            ));
        }

        drop(manager);
        let handles_after = current_process_handle_count();
        let delta = handles_after as i64 - handles_before as i64;
        storage.shutdown();

        let report = serde_json::json!({
            "test": "session-kill",
            "session_id": info.session_id,
            "db_id": db_id,
            "pid": pid,
            "detect_ms": detect_ms,
            "end_reason": end_reason.as_str(),
            "before": handles_before,
            "after": handles_after,
            "delta": delta,
        });
        println!("{report}");
        println!(
            "detect_ms={detect_ms} end_reason={} before={handles_before} after={handles_after} delta={delta}",
            end_reason.as_str()
        );

        if detect_ms >= 1000 {
            return Err(format!(
                "process exit detection too slow: {detect_ms}ms (>= 1000ms)"
            ));
        }
        if delta > 5 {
            return Err(format!(
                "handle leak during session-kill: before={handles_before}, after={handles_after}, delta={delta}"
            ));
        }
        Ok(())
    })();

    let _ = fs::remove_dir_all(&temp_dir);
    result
}

fn selftest_storage() -> Result<(), String> {
    let temp_dir = unique_temp_dir("storage");
    fs::create_dir_all(&temp_dir).map_err(|e| format!("create temp dir failed: {e}"))?;
    let db_path = temp_dir.join("bench.db");
    let csv_path = temp_dir.join("session.csv");
    let json_path = temp_dir.join("session.json");

    let result = (|| -> Result<(), String> {
        let total_start = Instant::now();
        let storage = StorageHandle::open_with_path(&db_path)
            .map_err(|e| format!("open temp db failed: {e}"))?;

        let base_ts = Utc::now().timestamp();
        let session_id = storage
            .start_session(
                "SelftestGame.exe",
                Some(r"C:\Games\SelftestGame.exe".to_string()),
                Some(4242),
                base_ts,
                RenderApi::D3D12,
                true,
            )
            .map_err(|e| format!("start_session failed: {e}"))?;

        const SAMPLE_COUNT: usize = 10_000;
        let write_start = Instant::now();
        for i in 0..SAMPLE_COUNT {
            let phase = (i as f32) * 0.05;
            let fps = 90.0 + phase.sin() * 20.0;
            let sample = SessionSampleRow {
                ts_unix_ms: base_ts * 1000 + (i as i64) * 100,
                fps,
                frame_time_ms: 1000.0 / fps,
                fps_1_low: fps - 12.0,
                fps_01_low: fps - 20.0,
                cpu_usage_pct: 38.0 + phase.cos() * 10.0,
                cpu_temp_c: Some(68.0 + phase.sin() * 4.0),
                cpu_clock_mhz: 4200.0,
                cpu_power_w: Some(42.0),
                gpu_usage_pct: 84.0 + phase.sin() * 8.0,
                gpu_temp_c: Some(71.0 + phase.cos() * 3.0),
                gpu_clock_mhz: Some(1860),
                gpu_power_w: Some(105.0),
                vram_used_mb: 4820.0,
                ram_used_mb: 11200.0,
                disk_temp_c: Some(43.0),
                net_down_kb_s: 120.0,
                net_up_kb_s: 34.0,
                mouse_polling_hz: Some(1000),
            };
            storage
                .push_sample(session_id, sample)
                .map_err(|e| format!("push_sample #{i} failed: {e}"))?;
        }
        storage
            .end_session(
                session_id,
                base_ts + 1000,
                1000,
                Some(90.0),
                Some(78.0),
                Some(70.0),
                SessionEndReason::UserStopped,
            )
            .map_err(|e| format!("end_session failed: {e}"))?;
        let write_ms = write_start.elapsed().as_millis();

        let csv_rows = storage
            .export_session(session_id, ExportFormat::Csv, &csv_path)
            .map_err(|e| format!("export CSV failed: {e}"))?;
        let json_rows = storage
            .export_session(session_id, ExportFormat::Json, &json_path)
            .map_err(|e| format!("export JSON failed: {e}"))?;

        let csv_bytes = fs::metadata(&csv_path)
            .map_err(|e| format!("stat exported CSV failed: {e}"))?
            .len();
        let json_bytes = fs::metadata(&json_path)
            .map_err(|e| format!("stat exported JSON failed: {e}"))?
            .len();

        let csv_text =
            fs::read_to_string(&csv_path).map_err(|e| format!("read exported CSV failed: {e}"))?;
        let csv_lines = csv_text.lines().count();
        if csv_rows != SAMPLE_COUNT || csv_bytes == 0 || csv_lines != SAMPLE_COUNT + 1 {
            return Err(format!(
                "CSV export mismatch: rows={csv_rows}, bytes={csv_bytes}, lines={csv_lines} (expected {} rows / {} lines)",
                SAMPLE_COUNT,
                SAMPLE_COUNT + 1
            ));
        }

        let json_text = fs::read_to_string(&json_path)
            .map_err(|e| format!("read exported JSON failed: {e}"))?;
        let parsed: serde_json::Value =
            serde_json::from_str(&json_text).map_err(|e| format!("invalid exported JSON: {e}"))?;
        let json_sample_len = parsed
            .get("samples")
            .and_then(|v| v.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        if json_rows != SAMPLE_COUNT || json_bytes == 0 || json_sample_len != SAMPLE_COUNT {
            return Err(format!(
                "JSON export mismatch: rows={json_rows}, bytes={json_bytes}, samples={json_sample_len}"
            ));
        }

        let orphan_id = storage
            .start_session(
                "OrphanGame.exe",
                None,
                Some(9999),
                base_ts + 2000,
                RenderApi::Vulkan,
                true,
            )
            .map_err(|e| format!("start orphan session failed: {e}"))?;
        storage.flush().map_err(|e| format!("flush failed: {e}"))?;
        storage.shutdown();

        let reopened =
            StorageDb::open(&db_path).map_err(|e| format!("reopen db for recovery failed: {e}"))?;
        let recovered = reopened.recovered_orphan_count();
        let orphan_detail = reopened
            .get_session_detail(orphan_id)
            .map_err(|e| format!("read orphan detail failed: {e}"))?
            .ok_or_else(|| "orphan session row missing after recovery".to_string())?;
        if recovered < 1 || orphan_detail.summary.end_reason != Some(SessionEndReason::RecoveredAfterCrash) {
            return Err(format!(
                "orphan recovery failed: recovered={recovered}, end_reason={:?}",
                orphan_detail.summary.end_reason
            ));
        }
        let stats = reopened
            .detailed_stats()
            .map_err(|e| format!("detailed_stats failed: {e}"))?;
        let total_ms = total_start.elapsed().as_millis();

        let report = serde_json::json!({
            "test": "storage",
            "samples": SAMPLE_COUNT,
            "write_ms": write_ms,
            "total_ms": total_ms,
            "csv_rows": csv_rows,
            "csv_bytes": csv_bytes,
            "csv_lines": csv_lines,
            "json_rows": json_rows,
            "json_bytes": json_bytes,
            "db_bytes": stats.stats.db_size_bytes,
            "wal_bytes": stats.wal_size_bytes,
            "recovered_orphans": recovered,
        });
        println!("{report}");
        println!(
            "SELFTEST STORAGE OK: samples={SAMPLE_COUNT} write_ms={write_ms} total_ms={total_ms} csv={csv_bytes}B({csv_rows}r) json={json_bytes}B({json_rows}r) recovered={recovered}"
        );
        Ok(())
    })();

    let _ = fs::remove_dir_all(&temp_dir);
    result
}
