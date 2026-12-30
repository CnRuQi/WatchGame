pub mod cpu;
pub mod diagnostics;
pub mod disk;
pub mod engine;
pub mod gpu;
pub mod memory;
pub mod mouse;
pub mod network;
pub mod process;

pub use cpu::{
    aggregate_core_metrics, apply_turbo_calibration, calibrate_turbo_clock_mhz,
    compute_cpu_usage_deltas, kelvin_to_celsius, parse_pe_topology, read_cpu_model_name,
    select_cpu_power_w, select_max_valid_temp, tenths_kelvin_to_celsius, CpuCollector,
    CpuTimeSample, CpuTopology, PhysicalCoreInfo,
};
pub use diagnostics::{SelfDiagnosticsCollector, DIAG_HISTORY_CAP};
pub use disk::{DiskCollector, DiskIoSample};
pub use engine::{MetricSource, SensorEngine, SensorEngineConfig};
pub use gpu::{
    build_gpu_metrics_from_raw, detect_gpu_vendor, filter_real_gpus, filter_real_gpus_with_limit,
    is_virtual_gpu, GpuCollector, GpuProvider, NvapiProvider, NvmlProvider, RawGpuAdapter,
};
pub use memory::MemoryCollector;
pub use mouse::MouseRateTracker;
pub use network::{
    compute_net_rates, is_virtual_or_ignored_interface, NetworkCollector, RawNetCounters,
};
pub use process::ProcessScanner;
pub use wg_core::model::{
    ActiveSessionInfo, CpuMetrics, DiagPoint, DiskMetrics, EtwStatus, FpsMetrics, GpuMetrics,
    GpuVendor, MemoryMetrics, MetricsSnapshot, NetworkMetrics, PowerMode, ProcessEntry,
    SelfDiagnostics,
};

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use wg_core::handle::current_process_handle_count;

    use super::*;

    #[test]
    fn network_rate_deltas_and_virtual_filtering() {
        assert!(is_virtual_or_ignored_interface(
            "Loopback Pseudo-Interface 1",
            "Software Loopback Interface 1",
            24,
            true,
            false,
            false
        ));
        assert!(is_virtual_or_ignored_interface(
            "Tunnel",
            "Microsoft Teredo Tunneling Adapter",
            131,
            true,
            true,
            false
        ));
        assert!(is_virtual_or_ignored_interface(
            "GameViewer",
            "GameViewer Virtual Adapter",
            6,
            true,
            true,
            false
        ));
        assert!(!is_virtual_or_ignored_interface(
            "Wi-Fi",
            "Intel(R) Wi-Fi 6 AX201 160MHz",
            71,
            true,
            true,
            false
        ));

        let mut prev = HashMap::new();
        prev.insert(
            100,
            RawNetCounters {
                luid: 100,
                adapter_name: "Wi-Fi".into(),
                in_octets: 10_240,
                out_octets: 2_048,
                is_virtual: false,
            },
        );
        let curr = vec![
            RawNetCounters {
                luid: 100,
                adapter_name: "Wi-Fi".into(),
                in_octets: 10_240 + 204_800, // +200 KiB
                out_octets: 2_048 + 51_200,  // +50 KiB
                is_virtual: false,
            },
            RawNetCounters {
                luid: 200, // brand new adapter -> 0 baseline
                adapter_name: "Ethernet".into(),
                in_octets: 999_999,
                out_octets: 888_888,
                is_virtual: false,
            },
        ];

        let rates = compute_net_rates(&prev, &curr, 2.0);
        assert_eq!(rates.len(), 2);
        assert_eq!(rates[0].adapter_name, "Wi-Fi");
        assert!((rates[0].download_kb_s - 100.0).abs() < 0.01);
        assert!((rates[0].upload_kb_s - 25.0).abs() < 0.01);
        assert_eq!(rates[1].adapter_name, "Ethernet");
        assert_eq!(rates[1].download_kb_s, 0.0);
        assert_eq!(rates[1].upload_kb_s, 0.0);
    }

    #[test]
    fn mouse_rate_tracker_sliding_window() {
        let mut tracker = MouseRateTracker::new();
        let base = Instant::now();
        assert_eq!(tracker.polling_hz_at(base), 0);
        assert_eq!(tracker.polling_hz_if_active(base), None);

        // Simulate 1000Hz stream for 1 second (1000 events, 1ms apart).
        for i in 0..1000u64 {
            tracker.record_at(base + Duration::from_millis(i));
        }
        assert_eq!(tracker.polling_hz_at(base + Duration::from_millis(999)), 1000);
        assert_eq!(
            tracker.polling_hz_if_active(base + Duration::from_millis(999)),
            Some(1000)
        );
        // Advance 500ms with no new events -> half evicted.
        assert_eq!(tracker.polling_hz_at(base + Duration::from_millis(1499)), 500);
        // Advance past 1 full second -> decayed to 0.
        assert_eq!(tracker.polling_hz_at(base + Duration::from_millis(2005)), 0);
        assert_eq!(
            tracker.polling_hz_if_active(base + Duration::from_millis(2005)),
            None
        );
    }

    #[test]
    fn cpu_collector_50_rounds_no_handle_leak() {
        let mut collector = CpuCollector::new();
        let _warm = collector.sample();
        let before = current_process_handle_count();
        for _ in 0..50 {
            let m = collector.sample();
            assert!(!m.per_core_usage_pct.is_empty());
        }
        let after = current_process_handle_count();
        let delta = after as i64 - before as i64;
        println!("CpuCollector 50 rounds: before={before}, after={after}, delta={delta}");
        assert!(
            delta.abs() <= 2,
            "handle leak detected across 50 CpuCollector rounds: before={before}, after={after}"
        );
    }

    #[test]
    fn process_scanner_50_rounds_no_handle_leak() {
        let mut scanner = ProcessScanner::new();
        // Warm up caches/buffers before baseline.
        let warm = scanner.scan_top(30);
        assert!(!warm.is_empty(), "expected at least one running process");

        let before = current_process_handle_count();
        for _ in 0..50 {
            let top = scanner.scan_top(30);
            assert!(!top.is_empty());
            assert!(top.len() <= 30);
        }
        let after = current_process_handle_count();
        let delta = after as i64 - before as i64;
        println!("ProcessScanner 50 rounds: before={before}, after={after}, delta={delta}");
        assert!(
            delta.abs() <= 2,
            "handle leak detected across 50 ProcessScanner rounds: before={before}, after={after}"
        );
    }

    #[test]
    fn tray_idle_pauses_slow_source() {
        struct CountingSource {
            name: &'static str,
            hits: Arc<AtomicUsize>,
            pause_in_idle: bool,
        }
        impl MetricSource for CountingSource {
            fn name(&self) -> &'static str {
                self.name
            }
            fn min_interval(&self, mode: PowerMode) -> Option<Duration> {
                match mode {
                    PowerMode::TrayIdle if self.pause_in_idle => None,
                    _ => Some(Duration::ZERO),
                }
            }
            fn refresh(&mut self, _now: Instant, _mode: PowerMode, _snap: &mut MetricsSnapshot) {
                self.hits.fetch_add(1, Ordering::Relaxed);
            }
        }

        let slow_hits = Arc::new(AtomicUsize::new(0));
        let cfg = SensorEngineConfig {
            sample_interval: Duration::from_millis(60),
            slow_sensor_interval: Duration::from_secs(5),
            idle_sleep_enabled: true,
            ..Default::default()
        };
        let mut engine = SensorEngine::with_sources(
            cfg,
            vec![Box::new(CountingSource {
                name: "disk",
                hits: Arc::clone(&slow_hits),
                pause_in_idle: true,
            })],
        );
        engine.set_power_mode(PowerMode::TrayIdle);
        engine.start().expect("start engine");
        std::thread::sleep(Duration::from_millis(180));
        engine.stop();
        assert_eq!(
            slow_hits.load(Ordering::Relaxed),
            0,
            "slow source must stay paused in TrayIdle"
        );
    }

    #[test]
    fn live_sensor_engine_smoke_test() {
        let engine = SensorEngine::new(SensorEngineConfig::default());
        let _first = engine.poll_once_sync();
        std::thread::sleep(Duration::from_millis(200));
        let snap = engine.poll_once_sync();

        println!("CPU model: {}", snap.cpu.model_name);
        println!(
            "CPU cores: P={} E={} logical={} total_usage={:.1}% p_usage={:?} e_usage={:?} avg_mhz={:.0} p_mhz={:?} e_mhz={:?}",
            snap.cpu.p_core_count,
            snap.cpu.e_core_count,
            snap.cpu.per_core_usage_pct.len(),
            snap.cpu.total_usage_pct,
            snap.cpu.p_core_usage_pct,
            snap.cpu.e_core_usage_pct,
            snap.cpu.avg_clock_mhz,
            snap.cpu.p_core_clock_mhz,
            snap.cpu.e_core_clock_mhz
        );
        println!(
            "CPU temp: {:?} ({}) power_w: {:?}",
            snap.cpu.temp_c, snap.cpu.temp_source, snap.cpu.power_w
        );
        for g in &snap.gpus {
            println!(
                "GPU: {} vendor={:?} virtual={} usage={:.1}% temp={:?} clk={:?} mem_clk={:?} pwr={:?} fan_pct={:?} fan_rpm={:?} vram={:.0}/{:.0}MB backend={}",
                g.name,
                g.vendor,
                g.is_virtual,
                g.usage_pct,
                g.temp_c,
                g.clock_mhz,
                g.mem_clock_mhz,
                g.power_w,
                g.fan_pct,
                g.fan_rpm,
                g.vram_used_mb,
                g.vram_total_mb,
                g.backend
            );
        }
        println!(
            "RAM: {:.0}/{:.0} MB ({:.1}%)",
            snap.memory.used_mb, snap.memory.total_mb, snap.memory.usage_pct
        );
        for d in &snap.disks {
            println!(
                "Disk: {} mount={:?} {:.1}/{:.1} GB temp={:?}",
                d.name, d.mount_point, d.used_gb, d.total_gb, d.temp_c
            );
        }
        for n in &snap.network {
            println!(
                "Net: {} down={:.1} KB/s up={:.1} KB/s",
                n.adapter_name, n.download_kb_s, n.upload_kb_s
            );
        }
        println!(
            "Diag: handles={} baseline={} delta={} priv={:.1}MB ws={:.1}MB cpu={:.2}% elevated={}",
            snap.diagnostics.handle_count,
            snap.diagnostics.handle_baseline,
            snap.diagnostics.handle_delta,
            snap.diagnostics.private_mb,
            snap.diagnostics.working_set_mb,
            snap.diagnostics.cpu_pct,
            snap.diagnostics.is_elevated
        );

        assert!(!snap.cpu.model_name.is_empty());
        assert_ne!(snap.cpu.model_name, "Unknown CPU");
        assert!(!snap.cpu.per_core_usage_pct.is_empty());
        assert!(snap.memory.total_mb > 1024.0);
        assert!(!snap.gpus.is_empty(), "expected at least one real GPU");
        assert!(snap.gpus.iter().all(|g| !g.is_virtual));
        assert!(
            snap.cpu
                .model_name
                .contains("12700H"),
            "unexpected CPU model: {}",
            snap.cpu.model_name
        );
        assert_eq!(snap.cpu.p_core_count, 6);
        assert_eq!(snap.cpu.e_core_count, 8);
        assert_eq!(snap.cpu.per_core_usage_pct.len(), 20);
        let rtx_count = snap.gpus.iter().filter(|g| g.name.contains("3060")).count();
        assert_eq!(
            rtx_count, 1,
            "expected exactly 1 deduplicated RTX 3060 Laptop entry, got: {:?}",
            snap.gpus
        );
        // Verify NVML-first avoided eagerly loading nvapi64.dll or dxgi.dll in this process.
        let mut collector = GpuCollector::new(wg_core::config::GameDetectionConfig::default(), true);
        let direct = collector.sample();
        assert!(!direct.is_empty());
        assert_eq!(collector.loaded_providers(), vec!["NVML"]);
        assert_eq!(direct[0].backend, "NVML");
        if let Ok(kernel32) = unsafe { libloading::Library::new("kernel32.dll") } {
            type GetModuleHandleAFn = unsafe extern "system" fn(*const std::ffi::c_char) -> usize;
            if let Ok(get_mod) = unsafe { kernel32.get::<GetModuleHandleAFn>(b"GetModuleHandleA\0") }
            {
                let nvapi_mod = unsafe { get_mod(c"nvapi64.dll".as_ptr()) };
                let d3d11_mod = unsafe { get_mod(c"d3d11.dll".as_ptr()) };
                let nvwgf2_mod = unsafe { get_mod(c"nvwgf2umx.dll".as_ptr()) };
                let nvgpucomp_mod = unsafe { get_mod(c"nvgpucomp64.dll".as_ptr()) };
                let dxgi_mod = unsafe { get_mod(c"dxgi.dll".as_ptr()) };
                println!(
                    "Module check: nvapi64={nvapi_mod:#x}, d3d11={d3d11_mod:#x}, nvwgf2umx={nvwgf2_mod:#x}, nvgpucomp64={nvgpucomp_mod:#x}, dxgi={dxgi_mod:#x}"
                );
                assert_eq!(nvapi_mod, 0, "nvapi64.dll must not be loaded in NVML-first mode");
                assert_eq!(d3d11_mod, 0, "d3d11.dll must not be loaded in NVML-first mode");
                assert_eq!(nvwgf2_mod, 0, "nvwgf2umx.dll must not be loaded in NVML-first mode");
                assert_eq!(nvgpucomp_mod, 0, "nvgpucomp64.dll must not be loaded in NVML-first mode");
            }
        }
    }
}
