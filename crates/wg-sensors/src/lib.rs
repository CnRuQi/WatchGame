pub mod cpu;
pub mod diagnostics;
pub mod disk;
pub mod engine;
pub mod gpu;
pub mod memory;
pub mod mouse;
pub mod network;
pub mod pawnio;
pub mod process;

pub use cpu::{
    aggregate_core_metrics, apply_per_core_perf_clocks, apply_turbo_calibration,
    calibrate_turbo_clock_mhz, clamp_processor_utility_pct, compute_cpu_usage_deltas,
    kelvin_to_celsius, parse_pe_topology, parse_processor_instance_name, read_cpu_model_name,
    select_cpu_power_w, select_cpu_temp_source, select_max_valid_temp, tenths_kelvin_to_celsius,
    CpuCollector, CpuTimeSample, CpuTopology, PhysicalCoreInfo, ProcInstance,
};
pub use diagnostics::{SelfDiagnosticsCollector, DIAG_HISTORY_CAP};
pub use disk::{parse_physical_disk_instance, DiskCollector, DiskIoSample, PhysicalDiskKey};
pub use engine::{
    timer_wait_mode, MetricSource, SensorEngine, SensorEngineConfig, TimerWaitMode,
};
pub use gpu::{
    aggregate_gpu_engine_utilization, build_gpu_metrics_from_raw, detect_gpu_vendor,
    filter_real_gpus, filter_real_gpus_with_limit, is_nvapi_tach_unsupported, is_virtual_gpu,
    parse_gpu_engine_instance, GpuCollector, GpuProvider, NvapiProvider, NvmlProvider,
    RawGpuAdapter,
};
pub use memory::MemoryCollector;
pub use mouse::MouseRateTracker;
pub use network::{
    compute_net_rates, is_virtual_or_ignored_interface, NetworkCollector, RawNetCounters,
};
pub use pawnio::{
    amd_k10temp_offset, candidate_module_paths, classify_probe_result, compute_rapl_power_w,
    decode_amd_energy_unit_j, decode_amd_tctl_c, decode_intel_energy_unit_j, decode_intel_temp_c,
    decode_intel_tjmax, decode_version, encode_execute, find_module_path, sha256_hex,
    verify_module_sha256, GlobalMutexGuard, PawnBackoff, PawnCpuReader, PawnCpuReading,
    PawnError, PawnModule, PawnVersion, ThreadAffinityGuard, AMD_F17_MODULE, AMD_F17_SHA256,
    AMD_PCI_MUTEX_NAME, INTEL_MSR_MODULE, INTEL_MSR_SHA256, IOCTL_PIO_EXECUTE_FN,
    IOCTL_PIO_LOAD_BINARY, IOCTL_PIO_VERSION, MSR_AMD_CORE_ENERGY_STAT, MSR_AMD_PKG_ENERGY_STAT,
    MSR_AMD_PWR_UNIT, MSR_IA32_PACKAGE_THERM_STATUS, MSR_IA32_TEMPERATURE_TARGET,
    MSR_IA32_THERM_STATUS, MSR_PKG_ENERGY_STATUS, MSR_PP0_ENERGY_STATUS, MSR_RAPL_POWER_UNIT,
    PAWNIO_MIN_VERSION, SMN_AMD_THM_TCON_CUR_TMP,
};
pub use process::ProcessScanner;
pub use wg_core::model::{
    ActiveSessionInfo, CpuMetrics, DiagPoint, DiskMetrics, EtwStatus, FpsMetrics, GpuMetrics,
    GpuVendor, MemoryMetrics, MetricsSnapshot, NetworkMetrics, PawnIoStatus, PowerMode,
    ProcessEntry, SelfDiagnostics, WeatherInfo,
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
            "CPU cores: P={} E={} logical={} total_usage={:.1}% ({}) time_usage={:?} p_usage={:?} e_usage={:?} avg_mhz={:.0} p_mhz={:?} e_mhz={:?}",
            snap.cpu.p_core_count,
            snap.cpu.e_core_count,
            snap.cpu.per_core_usage_pct.len(),
            snap.cpu.total_usage_pct,
            snap.cpu.usage_source,
            snap.cpu.time_usage_pct,
            snap.cpu.p_core_usage_pct,
            snap.cpu.e_core_usage_pct,
            snap.cpu.avg_clock_mhz,
            snap.cpu.p_core_clock_mhz,
            snap.cpu.e_core_clock_mhz
        );
        println!(
            "CPU temp: {:?} ({}) power_w: {:?} ({}) pp0: {:?} pawnio: {:?}",
            snap.cpu.temp_c,
            snap.cpu.temp_source,
            snap.cpu.power_w,
            snap.cpu.power_source,
            snap.cpu.power_pp0_w,
            snap.cpu.pawnio_status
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
        assert_eq!(snap.cpu.usage_source, "PDH Utility");
        assert!(snap.cpu.time_usage_pct.is_some());
        let rtx_count = snap.gpus.iter().filter(|g| g.name.contains("3060")).count();
        assert_eq!(
            rtx_count, 1,
            "expected exactly 1 deduplicated RTX 3060 Laptop entry, got: {:?}",
            snap.gpus
        );
        // Verify NVML + lightweight nvapi64 hotspot path avoids loading D3D/DXGI/UMD stacks.
        let mut collector = GpuCollector::new_with_sensor_config(
            wg_core::config::GameDetectionConfig::default(),
            true,
            wg_core::config::SensorConfig {
                gpu_hotspot_nvapi: true,
                prefer_instant_gpu_power: true,
                ..Default::default()
            },
        );
        let direct = collector.sample();
        assert!(!direct.is_empty());
        assert_eq!(direct[0].backend, "NVML");
        println!(
            "GPU v2 sample: providers={:?} power_w={:?} instant={:?} avg={:?} limit={:?} temp={:?} hotspot={:?}",
            collector.loaded_providers(),
            direct[0].power_w,
            direct[0].power_instant_w,
            direct[0].power_avg_w,
            direct[0].power_limit_w,
            direct[0].temp_c,
            direct[0].hotspot_temp_c
        );
        assert_d3d_modules_not_loaded();
    }

    fn assert_d3d_modules_not_loaded() {
        if let Ok(kernel32) = unsafe { libloading::Library::new("kernel32.dll") } {
            type GetModuleHandleAFn = unsafe extern "system" fn(*const std::ffi::c_char) -> usize;
            if let Ok(get_mod) = unsafe { kernel32.get::<GetModuleHandleAFn>(b"GetModuleHandleA\0") }
            {
                let d3d11_mod = unsafe { get_mod(c"d3d11.dll".as_ptr()) };
                let dxgi_mod = unsafe { get_mod(c"dxgi.dll".as_ptr()) };
                let nvwgf2_mod = unsafe { get_mod(c"nvwgf2umx.dll".as_ptr()) };
                let nvgpucomp_mod = unsafe { get_mod(c"nvgpucomp64.dll".as_ptr()) };
                println!(
                    "Module check: d3d11={d3d11_mod:#x}, dxgi={dxgi_mod:#x}, nvwgf2umx={nvwgf2_mod:#x}, nvgpucomp64={nvgpucomp_mod:#x}"
                );
                assert_eq!(d3d11_mod, 0, "d3d11.dll must not be loaded");
                assert_eq!(dxgi_mod, 0, "dxgi.dll must not be loaded");
                assert_eq!(nvwgf2_mod, 0, "nvwgf2umx.dll must not be loaded");
                assert_eq!(nvgpucomp_mod, 0, "nvgpucomp64.dll must not be loaded");
            }
        }
    }

    #[test]
    fn nvml_plus_light_nvapi_does_not_load_d3d() {
        let mut collector = GpuCollector::new_with_sensor_config(
            wg_core::config::GameDetectionConfig::default(),
            true,
            wg_core::config::SensorConfig {
                gpu_hotspot_nvapi: true,
                prefer_instant_gpu_power: true,
                ..Default::default()
            },
        );
        let gpus = collector.sample();
        assert!(!gpus.is_empty(), "expected at least one physical GPU");
        assert_eq!(gpus[0].backend, "NVML");
        assert_d3d_modules_not_loaded();
    }

    #[test]
    fn pawnio_disabled_skips_probe_and_resets_on_reenable() {
        let topo = parse_pe_topology(&[], 4);
        let (reader, status) = PawnCpuReader::try_open_with_enabled(false, &topo, "Test CPU");
        assert!(reader.is_none());
        assert_eq!(
            status,
            PawnIoStatus::Unsupported("disabled by user".to_string())
        );

        let disabled_cfg = wg_core::config::SensorConfig {
            enable_pawnio_msr: false,
            debug_mode: true,
            ..Default::default()
        };
        let mut cpu = CpuCollector::new_with_sensor_config(disabled_cfg.clone());
        assert_eq!(
            cpu.pawnio_status(),
            &PawnIoStatus::Unsupported("disabled by user".to_string())
        );
        let snap = cpu.sample();
        assert_eq!(
            snap.pawnio_status,
            PawnIoStatus::Unsupported("disabled by user".to_string())
        );

        // Hot-re-enable resets backoff status out of disabled.
        let mut reenabled_cfg = disabled_cfg;
        reenabled_cfg.enable_pawnio_msr = true;
        cpu.apply_sensor_config(&reenabled_cfg);
        assert_eq!(cpu.pawnio_status(), &PawnIoStatus::Unknown);
    }

    #[test]
    fn disable_acpi_thermal_and_pawnio_yields_disabled_temp_source() {
        assert_eq!(
            select_cpu_temp_source(Some(68.0), Some(55.0), true, false),
            (Some(68.0), "PawnIO DTS")
        );
        assert_eq!(
            select_cpu_temp_source(None, Some(55.0), true, false),
            (Some(55.0), "ACPI Thermal Zone (PDH)")
        );
        assert_eq!(
            select_cpu_temp_source(None, Some(55.0), false, false),
            (Some(55.0), "ACPI Thermal Zone (PDH)")
        );
        assert_eq!(
            select_cpu_temp_source(None, Some(55.0), true, true),
            (None, "unavailable (no sensor driver)")
        );
        assert_eq!(
            select_cpu_temp_source(Some(68.0), Some(55.0), false, true),
            (None, "disabled")
        );

        let cfg = wg_core::config::SensorConfig {
            enable_pawnio_msr: false,
            disable_acpi_thermal: true,
            debug_mode: true,
            ..Default::default()
        };
        let mut cpu = CpuCollector::new_with_sensor_config(cfg.clone());
        let metrics = cpu.sample();
        assert_eq!(metrics.temp_c, None);
        assert_eq!(metrics.temp_source, "disabled");

        // Toggle ACPI thermal back on via hot update.
        let mut restored = cfg;
        restored.disable_acpi_thermal = false;
        cpu.apply_sensor_config(&restored);
        assert!(!cpu.sensor_config().disable_acpi_thermal);
    }

    #[test]
    fn disk_collector_respects_disable_drive_scan_and_safe_storage_mode() {
        let cfg = wg_core::config::SensorConfig {
            disable_drive_scan: true,
            safe_storage_mode: true,
            debug_mode: true,
            ..Default::default()
        };
        let mut disk = DiskCollector::new_with_sensor_config(Duration::from_secs(15), true, cfg);
        assert_eq!(disk.min_interval(PowerMode::DesktopVisible), None);
        assert_eq!(disk.min_interval(PowerMode::InGameOverlay), None);
        assert_eq!(disk.min_interval(PowerMode::TrayIdle), None);
        assert!(disk.sample(Instant::now()).is_empty());

        let mut snap = MetricsSnapshot {
            disks: vec![DiskMetrics {
                name: "stale".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        disk.refresh(Instant::now(), PowerMode::DesktopVisible, &mut snap);
        assert!(snap.disks.is_empty(), "stale disks must be cleared");

        // Re-enable scan and verify fast IO min_interval & safe_storage_mode update.
        let enabled_cfg = wg_core::config::SensorConfig {
            disable_drive_scan: false,
            safe_storage_mode: false,
            debug_mode: true,
            ..Default::default()
        };
        disk.apply_sensor_config(&enabled_cfg);
        assert_eq!(
            disk.min_interval(PowerMode::DesktopVisible),
            Some(Duration::from_secs(1))
        );
        assert_eq!(
            disk.min_interval(PowerMode::InGameOverlay),
            Some(Duration::from_secs(2))
        );
        assert_eq!(disk.min_interval(PowerMode::TrayIdle), None);
        assert!(!disk.sensor_config().safe_storage_mode);

        // Hot-disable again to ensure no handle lingers.
        let re_disabled = wg_core::config::SensorConfig {
            disable_drive_scan: true,
            safe_storage_mode: true,
            ..Default::default()
        };
        disk.apply_sensor_config(&re_disabled);
        assert_eq!(disk.min_interval(PowerMode::DesktopVisible), None);
        assert!(disk.sensor_config().safe_storage_mode);
    }

    #[test]
    fn gpu_collector_respects_effective_ext_sensors_and_power_pref() {
        let cfg_disabled_ext = wg_core::config::SensorConfig {
            disable_gpu_ext_sensors: true,
            gpu_hotspot_nvapi: true,
            prefer_instant_gpu_power: false,
            debug_mode: true,
            ..Default::default()
        };
        assert!(!cfg_disabled_ext.effective_gpu_ext_sensors_enabled());
        let mut collector = GpuCollector::new_with_sensor_config(
            wg_core::config::GameDetectionConfig::default(),
            true,
            cfg_disabled_ext.clone(),
        );
        let gpus = collector.sample();
        assert!(
            !collector.loaded_providers().contains(&"NVAPI"),
            "NVAPI must not load when disable_gpu_ext_sensors=true"
        );
        if let Some(g) = gpus.first() {
            assert_eq!(g.hotspot_temp_c, None);
            assert_eq!(g.power_w, g.power_avg_w.or(g.power_instant_w));
        }

        let cfg_legacy_off = wg_core::config::SensorConfig {
            disable_gpu_ext_sensors: false,
            gpu_hotspot_nvapi: false,
            prefer_instant_gpu_power: true,
            ..Default::default()
        };
        assert!(!cfg_legacy_off.effective_gpu_ext_sensors_enabled());
        collector.apply_sensor_config(&cfg_legacy_off);
        let _ = collector.sample();
        assert!(!collector.loaded_providers().contains(&"NVAPI"));
        assert!(collector.sensor_config().prefer_instant_gpu_power);

        assert_d3d_modules_not_loaded();
    }

    #[test]
    fn audio_compat_timer_mode_and_hot_update_without_restart() {
        assert_eq!(
            timer_wait_mode(&wg_core::config::SensorConfig::default()),
            TimerWaitMode::HighResolution
        );
        let mut audio_cfg = wg_core::config::SensorConfig::default();
        audio_cfg.apply_audio_compat_preset();
        assert_eq!(timer_wait_mode(&audio_cfg), TimerWaitMode::AudioCompatStandard);

        struct SpySource {
            hits: Arc<AtomicUsize>,
            last_sensor_cfg: Arc<std::sync::Mutex<Option<wg_core::config::SensorConfig>>>,
            last_intervals: Arc<std::sync::Mutex<Option<(Duration, bool)>>>,
        }
        impl MetricSource for SpySource {
            fn name(&self) -> &'static str {
                "spy"
            }
            fn min_interval(&self, _mode: PowerMode) -> Option<Duration> {
                Some(Duration::ZERO)
            }
            fn refresh(&mut self, _now: Instant, _mode: PowerMode, _snap: &mut MetricsSnapshot) {
                self.hits.fetch_add(1, Ordering::Relaxed);
            }
            fn update_sensor_config(&mut self, cfg: &wg_core::config::SensorConfig) {
                if let Ok(mut g) = self.last_sensor_cfg.lock() {
                    *g = Some(cfg.clone());
                }
            }
            fn update_intervals(&mut self, slow_interval: Duration, idle_sleep_enabled: bool) {
                if let Ok(mut g) = self.last_intervals.lock() {
                    *g = Some((slow_interval, idle_sleep_enabled));
                }
            }
        }

        let hits = Arc::new(AtomicUsize::new(0));
        let last_sensor_cfg = Arc::new(std::sync::Mutex::new(None));
        let last_intervals = Arc::new(std::sync::Mutex::new(None));

        let initial_cfg = SensorEngineConfig {
            sample_interval: Duration::from_secs(60),
            slow_sensor_interval: Duration::from_secs(30),
            idle_sleep_enabled: true,
            sensors: wg_core::config::SensorConfig {
                audio_compat_timer_mode: true,
                debug_mode: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut engine = SensorEngine::with_sources(
            initial_cfg,
            vec![Box::new(SpySource {
                hits: Arc::clone(&hits),
                last_sensor_cfg: Arc::clone(&last_sensor_cfg),
                last_intervals: Arc::clone(&last_intervals),
            })],
        );

        // Seed stale disk entry and verify hot-enabling disable_drive_scan clears it immediately.
        engine.snapshot().rcu(|cur| {
            let mut next = (**cur).clone();
            next.disks.push(DiskMetrics {
                name: "old-disk".into(),
                ..Default::default()
            });
            next
        });

        engine.start().expect("start audio-compat engine");
        let wait_start = Instant::now();
        while hits.load(Ordering::Relaxed) < 1 && wait_start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(hits.load(Ordering::Relaxed), 1, "initial poll should run once");

        // Hot-update while sleeping for 60s: must wake immediately without restart.
        let mut updated_sensors = wg_core::config::SensorConfig::default();
        updated_sensors.apply_audio_compat_preset();
        updated_sensors.debug_mode = true;
        updated_sensors.enable_pawnio_msr = false;
        let updated_cfg = SensorEngineConfig {
            sample_interval: Duration::from_secs(60),
            slow_sensor_interval: Duration::from_secs(7),
            idle_sleep_enabled: false,
            sensors: updated_sensors.clone(),
            ..Default::default()
        };
        engine.update_config(updated_cfg);

        let wake_start = Instant::now();
        while hits.load(Ordering::Relaxed) < 2 && wake_start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            hits.load(Ordering::Relaxed) >= 2,
            "update_config must wake scheduler immediately without waiting 60s"
        );
        assert!(
            engine.latest().disks.is_empty(),
            "disable_drive_scan=true must clear disks on update_config"
        );
        assert_eq!(
            last_sensor_cfg.lock().expect("lock").as_ref(),
            Some(&updated_sensors)
        );
        assert_eq!(
            *last_intervals.lock().expect("lock"),
            Some((Duration::from_secs(7), false))
        );

        // Hot-switch back to high-resolution timer mode without restart.
        let mut hres_cfg = (*engine.config()).clone();
        hres_cfg.sensors.audio_compat_timer_mode = false;
        engine.update_config(hres_cfg);
        assert_eq!(
            timer_wait_mode(&engine.config().sensors),
            TimerWaitMode::HighResolution
        );

        // Weather update merges cleanly and persists across polls.
        let weather = WeatherInfo {
            city: "Chengdu".into(),
            temp_c: 22.5,
            condition: "Clear".into(),
            updated_unix_ms: 1_700_000_000_000,
        };
        engine.update_weather(Some(weather.clone()));
        let polled = engine.poll_once_sync();
        assert_eq!(polled.weather, Some(weather));
        engine.update_weather(None);
        assert_eq!(engine.latest().weather, None);

        engine.stop();
    }

    #[test]
    fn physical_disk_instance_parser_handles_multi_volume_and_total() {
        assert_eq!(parse_physical_disk_instance("_Total"), None);
        assert_eq!(parse_physical_disk_instance("_total"), None);
        assert_eq!(parse_physical_disk_instance(""), None);
        assert_eq!(
            parse_physical_disk_instance("0 c: d:"),
            Some(PhysicalDiskKey {
                disk_index: Some(0),
                drive_letters: vec!['C', 'D'],
            })
        );
        assert_eq!(
            parse_physical_disk_instance("1 g:"),
            Some(PhysicalDiskKey {
                disk_index: Some(1),
                drive_letters: vec!['G'],
            })
        );
        assert_eq!(
            parse_physical_disk_instance("2 m: p:"),
            Some(PhysicalDiskKey {
                disk_index: Some(2),
                drive_letters: vec!['M', 'P'],
            })
        );
        assert_eq!(
            parse_physical_disk_instance("3"),
            Some(PhysicalDiskKey {
                disk_index: Some(3),
                drive_letters: vec![],
            })
        );
        assert_eq!(
            parse_physical_disk_instance("c:"),
            Some(PhysicalDiskKey {
                disk_index: None,
                drive_letters: vec!['C'],
            })
        );
    }

    #[test]
    fn gpu_collector_lazy_load_does_not_map_nvml_or_nvapi_in_new() {
        fn module_handle(name: &std::ffi::CStr) -> usize {
            let Ok(kernel32) = (unsafe { libloading::Library::new("kernel32.dll") }) else {
                return 0;
            };
            type GetModuleHandleAFn = unsafe extern "system" fn(*const std::ffi::c_char) -> usize;
            let Ok(get_mod) =
                (unsafe { kernel32.get::<GetModuleHandleAFn>(b"GetModuleHandleA\0") })
            else {
                return 0;
            };
            unsafe { get_mod(name.as_ptr()) }
        }

        if std::env::var_os("WG_TEST_LAZY_GPU_CHILD").is_some() {
            assert_eq!(
                module_handle(c"nvml.dll"),
                0,
                "nvml.dll must not be loaded before GpuCollector::new"
            );
            assert_eq!(
                module_handle(c"nvapi64.dll"),
                0,
                "nvapi64.dll must not be loaded before GpuCollector::new"
            );

            let mut collector = GpuCollector::new_with_sensor_config(
                wg_core::config::GameDetectionConfig::default(),
                true,
                wg_core::config::SensorConfig::default(),
            );
            assert!(collector.loaded_providers().is_empty());
            assert_eq!(
                module_handle(c"nvml.dll"),
                0,
                "nvml.dll must not be loaded by GpuCollector::new"
            );
            assert_eq!(
                module_handle(c"nvapi64.dll"),
                0,
                "nvapi64.dll must not be loaded by GpuCollector::new"
            );

            let gpus = collector.sample();
            assert!(!gpus.is_empty());
            assert_d3d_modules_not_loaded();
            return;
        }

        let exe = std::env::current_exe().expect("current test exe");
        let output = std::process::Command::new(exe)
            .env("WG_TEST_LAZY_GPU_CHILD", "1")
            .args([
                "--exact",
                "tests::gpu_collector_lazy_load_does_not_map_nvml_or_nvapi_in_new",
                "--nocapture",
            ])
            .output()
            .expect("spawn lazy gpu child test");
        assert!(
            output.status.success(),
            "child test failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn tray_idle_all_sources_return_none_and_wake_immediately() {
        let mut cpu = CpuCollector::new();
        let mut gpu = GpuCollector::new(wg_core::config::GameDetectionConfig::default(), true);
        let mut mem = MemoryCollector::new();
        let mut net = NetworkCollector::new();
        let mut disk = DiskCollector::new(Duration::from_secs(15), true);
        let mut diag = SelfDiagnosticsCollector::new();

        assert_eq!(cpu.min_interval(PowerMode::TrayIdle), None);
        assert_eq!(gpu.min_interval(PowerMode::TrayIdle), None);
        assert_eq!(mem.min_interval(PowerMode::TrayIdle), None);
        assert_eq!(net.min_interval(PowerMode::TrayIdle), None);
        assert_eq!(disk.min_interval(PowerMode::TrayIdle), None);
        assert_eq!(diag.min_interval(PowerMode::TrayIdle), None);

        // When idle_sleep_enabled=false, every source remains active in TrayIdle.
        cpu.update_intervals(Duration::from_secs(15), false);
        gpu.update_intervals(Duration::from_secs(15), false);
        mem.update_intervals(Duration::from_secs(15), false);
        net.update_intervals(Duration::from_secs(15), false);
        disk.update_intervals(Duration::from_secs(15), false);
        diag.update_intervals(Duration::from_secs(15), false);

        assert!(cpu.min_interval(PowerMode::TrayIdle).is_some());
        assert!(gpu.min_interval(PowerMode::TrayIdle).is_some());
        assert!(mem.min_interval(PowerMode::TrayIdle).is_some());
        assert!(net.min_interval(PowerMode::TrayIdle).is_some());
        assert!(disk.min_interval(PowerMode::TrayIdle).is_some());
        assert!(diag.min_interval(PowerMode::TrayIdle).is_some());

        // Scheduler integration: TrayIdle parks with 0 polls, leaving TrayIdle refreshes at once.
        struct WakeSpySource {
            hits: Arc<AtomicUsize>,
        }
        impl MetricSource for WakeSpySource {
            fn name(&self) -> &'static str {
                "wake_spy"
            }
            fn min_interval(&self, mode: PowerMode) -> Option<Duration> {
                match mode {
                    PowerMode::TrayIdle => None,
                    _ => Some(Duration::from_secs(60)),
                }
            }
            fn refresh(&mut self, _now: Instant, _mode: PowerMode, _snap: &mut MetricsSnapshot) {
                self.hits.fetch_add(1, Ordering::Relaxed);
            }
        }

        let hits = Arc::new(AtomicUsize::new(0));
        let cfg = SensorEngineConfig {
            sample_interval: Duration::from_secs(60),
            slow_sensor_interval: Duration::from_secs(60),
            idle_sleep_enabled: true,
            ..Default::default()
        };
        let mut engine = SensorEngine::with_sources(
            cfg,
            vec![Box::new(WakeSpySource {
                hits: Arc::clone(&hits),
            })],
        );
        engine.set_power_mode(PowerMode::TrayIdle);
        engine.start().expect("start engine");
        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(hits.load(Ordering::Relaxed), 0, "must sleep in TrayIdle");

        engine.set_power_mode(PowerMode::DesktopVisible);
        let start = Instant::now();
        while hits.load(Ordering::Relaxed) < 1 && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            hits.load(Ordering::Relaxed),
            1,
            "leaving TrayIdle must reset next_due and wake immediately"
        );
        engine.stop();
    }

    #[test]
    fn enter_deep_idle_10_rounds_no_handle_growth_and_cooldown() {
        let mut engine = SensorEngine::new(SensorEngineConfig::default());
        // Warm up once so PDH/NVML/NVAPI/physical drives initialize before baseline.
        let _ = engine.poll_once_sync();
        std::thread::sleep(Duration::from_millis(80));
        let _ = engine.poll_once_sync();
        engine.set_power_mode(PowerMode::TrayIdle);
        engine.start().expect("start engine");

        // Warm one sleep/wake cycle so OS one-time caches settle before baseline measurement.
        let first_trim = engine.enter_deep_idle();
        assert!(first_trim, "first enter_deep_idle should trim working set");
        let second_trim = engine.enter_deep_idle();
        assert!(
            !second_trim,
            "immediate repeat enter_deep_idle must hit 30s cooldown"
        );
        engine.set_power_mode(PowerMode::DesktopVisible);
        let _ = engine.poll_once_sync();
        std::thread::sleep(Duration::from_millis(80));
        let _ = engine.poll_once_sync();

        let before = current_process_handle_count();
        for _ in 0..10 {
            engine.set_power_mode(PowerMode::TrayIdle);
            let _ = engine.enter_deep_idle();
            engine.set_power_mode(PowerMode::DesktopVisible);
            let _ = engine.poll_once_sync();
        }
        // Wait for the background scheduler thread to settle after the final wake (recreating
        // HighResTimer after enter_deep_idle released it), matching the warmup sequence above.
        std::thread::sleep(Duration::from_millis(150));
        let _ = engine.poll_once_sync();
        let after = current_process_handle_count();
        let delta = after as i64 - before as i64;
        println!("enter_deep_idle 10 rounds: before={before}, after={after}, delta={delta}");
        assert!(
            after <= before && after + 2 >= before,
            "expected no handle growth or unexpected drop across 10 deep-idle/wake rounds (before={before}, after={after}, delta={delta})"
        );
        engine.stop();
    }

    #[test]
    fn update_benchmark_and_alerts_early_return_when_unchanged() {
        let engine = SensorEngine::new(SensorEngineConfig::default());
        let snap_handle = engine.snapshot();

        let ptr_before = Arc::as_ptr(&snap_handle.load_full());
        engine.update_benchmark(wg_core::model::BenchmarkStatus::default());
        engine.update_alerts(wg_core::model::AlertState::default());
        let ptr_after_noop = Arc::as_ptr(&snap_handle.load_full());
        assert_eq!(
            ptr_before, ptr_after_noop,
            "unchanged benchmark/alerts must not allocate or swap snapshot"
        );

        let bench = wg_core::model::BenchmarkStatus {
            active: true,
            target_exe: Some("Game.exe".into()),
            elapsed_secs: 12.5,
            remaining_secs: Some(47.5),
            frame_count: 1500,
            last_result: None,
        };
        engine.update_benchmark(bench.clone());
        let ptr_after_bench = Arc::as_ptr(&snap_handle.load_full());
        assert_ne!(ptr_after_noop, ptr_after_bench);
        assert_eq!(engine.latest().benchmark, bench);

        engine.update_benchmark(bench);
        assert_eq!(
            Arc::as_ptr(&snap_handle.load_full()),
            ptr_after_bench,
            "identical benchmark status must early-return"
        );

        let alerts = wg_core::model::AlertState {
            cpu_overheat: true,
            gpu_overheat: false,
            low_fps: false,
            summary: "CPU 92C".into(),
        };
        engine.update_alerts(alerts.clone());
        let ptr_after_alerts = Arc::as_ptr(&snap_handle.load_full());
        assert_ne!(ptr_after_bench, ptr_after_alerts);
        assert_eq!(engine.latest().alerts, alerts);

        engine.update_alerts(alerts);
        assert_eq!(
            Arc::as_ptr(&snap_handle.load_full()),
            ptr_after_alerts,
            "identical alerts must early-return"
        );
    }
}
