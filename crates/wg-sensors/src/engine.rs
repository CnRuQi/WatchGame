use std::io;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use chrono::Utc;
use wg_core::config::{AppConfig, GameDetectionConfig, SensorConfig};
use wg_core::handle::{CancelSignal, HighResTimer};
use wg_core::model::{
    ActiveSessionInfo, EtwStatus, FpsMetrics, MetricsSnapshot, PowerMode, WeatherInfo,
};

use crate::cpu::CpuCollector;
use crate::diagnostics::SelfDiagnosticsCollector;
use crate::disk::DiskCollector;
use crate::gpu::GpuCollector;
use crate::memory::MemoryCollector;
use crate::mouse::MouseRateTracker;
use crate::network::NetworkCollector;

/// Unified trait implemented by every scheduled sensor source.
pub trait MetricSource: Send {
    fn name(&self) -> &'static str;

    /// Minimum polling interval for `mode`.
    ///
    /// Return `Some(Duration::ZERO)` to follow the engine's fast base cadence for `mode`.
    /// Return `None` to pause this source in `mode` (e.g., slow disk buses in `TrayIdle`).
    fn min_interval(&self, mode: PowerMode) -> Option<Duration>;

    /// Refresh this source's fields in `snapshot`.
    fn refresh(&mut self, now: Instant, mode: PowerMode, snapshot: &mut MetricsSnapshot);

    /// Optional hook fired when `PowerMode` changes.
    fn on_mode_change(&mut self, _mode: PowerMode) {}

    /// Optional hook fired when `SensorConfig` is updated at runtime without restarting.
    fn update_sensor_config(&mut self, _cfg: &SensorConfig) {}

    /// Optional hook fired when slow-sensor interval or idle-sleep settings change at runtime.
    fn update_intervals(&mut self, _slow_interval: Duration, _idle_sleep_enabled: bool) {}
}

/// Scheduler sleep backend selected from `SensorConfig::audio_compat_timer_mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimerWaitMode {
    HighResolution,
    AudioCompatStandard,
}

/// Select the scheduler wait strategy without touching Win32 timer handles.
pub fn timer_wait_mode(cfg: &SensorConfig) -> TimerWaitMode {
    if cfg.audio_compat_timer_mode {
        TimerWaitMode::AudioCompatStandard
    } else {
        TimerWaitMode::HighResolution
    }
}

const DEBUG_LOG_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Clone)]
pub struct SensorEngineConfig {
    pub sample_interval: Duration,
    pub slow_sensor_interval: Duration,
    pub idle_sleep_enabled: bool,
    pub game_detection: GameDetectionConfig,
    pub sensors: SensorConfig,
}

impl Default for SensorEngineConfig {
    fn default() -> Self {
        Self {
            sample_interval: Duration::from_millis(1000),
            slow_sensor_interval: Duration::from_secs(15),
            idle_sleep_enabled: true,
            game_detection: GameDetectionConfig::default(),
            sensors: SensorConfig::default(),
        }
    }
}

impl SensorEngineConfig {
    pub fn from_app_config(cfg: &AppConfig) -> Self {
        Self {
            sample_interval: Duration::from_millis(cfg.general.sample_interval_ms.clamp(250, 10_000)),
            slow_sensor_interval: Duration::from_secs(
                cfg.general.slow_sensor_interval_secs.clamp(5, 300),
            ),
            idle_sleep_enabled: cfg.general.idle_sleep_enabled,
            game_detection: cfg.game_detection.clone(),
            sensors: cfg.sensors.clone(),
        }
    }
}

struct SourceSlot {
    source: Box<dyn MetricSource>,
    next_due: Option<Instant>,
}

fn encode_power_mode(mode: PowerMode) -> u8 {
    match mode {
        PowerMode::DesktopVisible => 0,
        PowerMode::InGameOverlay => 1,
        PowerMode::TrayIdle => 2,
    }
}

fn decode_power_mode(raw: u8) -> PowerMode {
    match raw {
        1 => PowerMode::InGameOverlay,
        2 => PowerMode::TrayIdle,
        _ => PowerMode::DesktopVisible,
    }
}

fn base_fast_interval(mode: PowerMode, cfg: &SensorEngineConfig) -> Duration {
    match mode {
        PowerMode::DesktopVisible | PowerMode::InGameOverlay => cfg.sample_interval,
        PowerMode::TrayIdle => {
            if cfg.idle_sleep_enabled {
                cfg.sample_interval
                    .saturating_mul(5)
                    .max(Duration::from_secs(5))
            } else {
                cfg.sample_interval
                    .saturating_mul(2)
                    .max(Duration::from_secs(2))
            }
        }
    }
}

fn effective_interval(
    source: &dyn MetricSource,
    mode: PowerMode,
    cfg: &SensorEngineConfig,
) -> Option<Duration> {
    let raw = source.min_interval(mode)?;
    let base = base_fast_interval(mode, cfg);
    if raw.is_zero() {
        Some(base)
    } else {
        Some(raw.max(base))
    }
}

/// Multi-rate native sensor scheduler backed by `std::thread`, optional `HighResTimer`, and
/// `CancelSignal` (switching to standard low-overhead waits when `audio_compat_timer_mode` is
/// enabled).
///
/// Readers access the latest `MetricsSnapshot` lock-free through `Arc<ArcSwap<MetricsSnapshot>>`.
pub struct SensorEngine {
    cfg: Arc<ArcSwap<SensorEngineConfig>>,
    snapshot: Arc<ArcSwap<MetricsSnapshot>>,
    sources: Arc<Mutex<Vec<SourceSlot>>>,
    mouse_tracker: Arc<Mutex<MouseRateTracker>>,
    power_mode: Arc<AtomicU8>,
    stop_signal: Option<CancelSignal>,
    wake_signal: Arc<Mutex<Option<CancelSignal>>>,
    worker: Option<JoinHandle<()>>,
}

impl SensorEngine {
    /// Construct a `SensorEngine` wired with all standard hardware collectors.
    ///
    /// Does not spawn a background thread until [`Self::start`] is called, allowing callers such
    /// as `--selftest sensors` to invoke [`Self::poll_once_sync`] directly.
    pub fn new(cfg: SensorEngineConfig) -> Self {
        let sources: Vec<Box<dyn MetricSource>> = vec![
            Box::new(CpuCollector::new_with_sensor_config(cfg.sensors.clone())),
            Box::new(GpuCollector::new_with_sensor_config(
                cfg.game_detection.clone(),
                cfg.idle_sleep_enabled,
                cfg.sensors.clone(),
            )),
            Box::new(MemoryCollector::new()),
            Box::new(NetworkCollector::new()),
            Box::new(DiskCollector::new_with_sensor_config(
                cfg.slow_sensor_interval,
                cfg.idle_sleep_enabled,
                cfg.sensors.clone(),
            )),
            Box::new(SelfDiagnosticsCollector::new()),
        ];
        Self::with_sources(cfg, sources)
    }

    pub fn with_sources(cfg: SensorEngineConfig, sources: Vec<Box<dyn MetricSource>>) -> Self {
        let slots = sources
            .into_iter()
            .map(|source| SourceSlot {
                source,
                next_due: None,
            })
            .collect();
        let initial = MetricsSnapshot {
            timestamp_unix_ms: Utc::now().timestamp_millis(),
            power_mode: PowerMode::DesktopVisible,
            ..Default::default()
        };
        Self {
            cfg: Arc::new(ArcSwap::from_pointee(cfg)),
            snapshot: Arc::new(ArcSwap::from_pointee(initial)),
            sources: Arc::new(Mutex::new(slots)),
            mouse_tracker: Arc::new(Mutex::new(MouseRateTracker::new())),
            power_mode: Arc::new(AtomicU8::new(encode_power_mode(PowerMode::DesktopVisible))),
            stop_signal: None,
            wake_signal: Arc::new(Mutex::new(None)),
            worker: None,
        }
    }

    /// Start the background collection thread (idempotent if already running).
    pub fn start(&mut self) -> io::Result<()> {
        if self.worker.is_some() {
            return Ok(());
        }
        let initial_timer = match timer_wait_mode(&self.cfg.load().sensors) {
            TimerWaitMode::HighResolution => Some(HighResTimer::new()?),
            TimerWaitMode::AudioCompatStandard => None,
        };
        let stop_signal = CancelSignal::new()?;
        let wake_signal = CancelSignal::new()?;

        let thread_cfg = Arc::clone(&self.cfg);
        let thread_snapshot = Arc::clone(&self.snapshot);
        let thread_sources = Arc::clone(&self.sources);
        let thread_mouse = Arc::clone(&self.mouse_tracker);
        let thread_mode = Arc::clone(&self.power_mode);
        let thread_stop = stop_signal.clone();
        let thread_wake = wake_signal.clone();

        let handle = thread::Builder::new()
            .name("wg-sensors".to_string())
            .spawn(move || {
                run_scheduler_loop(
                    thread_cfg,
                    initial_timer,
                    thread_stop,
                    thread_wake,
                    thread_mode,
                    thread_snapshot,
                    thread_sources,
                    thread_mouse,
                );
            })?;

        self.stop_signal = Some(stop_signal);
        if let Ok(mut guard) = self.wake_signal.lock() {
            *guard = Some(wake_signal);
        }
        self.worker = Some(handle);
        Ok(())
    }

    /// Load the active engine configuration lock-free.
    pub fn config(&self) -> Arc<SensorEngineConfig> {
        self.cfg.load_full()
    }

    /// Hot-update engine intervals and `SensorConfig` flags without restarting the worker thread.
    ///
    /// Notifies all registered sources, resets their due times, and immediately signals wakeup.
    pub fn update_config(&self, cfg: SensorEngineConfig) {
        let prev = self.cfg.load_full();
        self.cfg.store(Arc::new(cfg.clone()));

        if let Ok(mut slots) = self.sources.lock() {
            for slot in slots.iter_mut() {
                slot.source
                    .update_intervals(cfg.slow_sensor_interval, cfg.idle_sleep_enabled);
                slot.source.update_sensor_config(&cfg.sensors);
                slot.next_due = None;
            }
        }

        if cfg.sensors.disable_drive_scan {
            self.snapshot.rcu(|cur| {
                let mut next = (**cur).clone();
                next.disks.clear();
                next
            });
        }

        if cfg.sensors.debug_mode || prev.sensors.debug_mode {
            tracing::info!(
                sample_interval_ms = cfg.sample_interval.as_millis() as u64,
                slow_sensor_interval_secs = cfg.slow_sensor_interval.as_secs(),
                idle_sleep_enabled = cfg.idle_sleep_enabled,
                ?cfg.sensors,
                "sensor engine config hot-updated"
            );
        }

        if let Ok(guard) = self.wake_signal.lock() {
            if let Some(wake) = guard.as_ref() {
                wake.cancel();
            }
        }
    }

    /// Shared lock-free snapshot handle.
    pub fn snapshot(&self) -> Arc<ArcSwap<MetricsSnapshot>> {
        Arc::clone(&self.snapshot)
    }

    /// Load the latest snapshot lock-free.
    pub fn latest(&self) -> Arc<MetricsSnapshot> {
        self.snapshot.load_full()
    }

    pub fn current_power_mode(&self) -> PowerMode {
        decode_power_mode(self.power_mode.load(Ordering::Acquire))
    }

    /// Dynamically adjust scheduling cadence and immediately wake the worker thread.
    pub fn set_power_mode(&self, mode: PowerMode) {
        let prev = decode_power_mode(
            self.power_mode
                .swap(encode_power_mode(mode), Ordering::AcqRel),
        );
        self.snapshot.rcu(|cur| {
            let mut next = (**cur).clone();
            next.power_mode = mode;
            next
        });
        if prev != mode {
            if let Ok(guard) = self.wake_signal.lock() {
                if let Some(wake) = guard.as_ref() {
                    wake.cancel();
                }
            }
        }
    }

    /// Merge updated FPS metrics into the shared snapshot without clobbering sensor fields.
    pub fn update_fps(&self, mut fps: FpsMetrics) {
        if let Ok(mut tracker) = self.mouse_tracker.lock() {
            if tracker.has_received_events() {
                fps.mouse_polling_hz = tracker.polling_hz_if_active(Instant::now());
            }
        }
        self.snapshot.rcu(|cur| {
            let mut next = (**cur).clone();
            next.fps = fps.clone();
            next
        });
    }

    /// Merge updated ETW status into the shared snapshot.
    pub fn update_etw_status(&self, status: EtwStatus) {
        self.snapshot.rcu(|cur| {
            let mut next = (**cur).clone();
            next.etw_status = status.clone();
            next
        });
    }

    /// Merge updated active game session metadata into the shared snapshot.
    pub fn update_active_session(&self, session: Option<ActiveSessionInfo>) {
        self.snapshot.rcu(|cur| {
            let mut next = (**cur).clone();
            next.active_session = session.clone();
            next
        });
    }

    /// Merge updated weather information into the shared snapshot.
    pub fn update_weather(&self, weather: Option<WeatherInfo>) {
        self.snapshot.rcu(|cur| {
            let mut next = (**cur).clone();
            next.weather = weather.clone();
            next
        });
    }

    /// Feed a passive `WM_INPUT` mouse timestamp into the engine's `MouseRateTracker`.
    pub fn record_mouse_input(&self) {
        if let Ok(mut tracker) = self.mouse_tracker.lock() {
            tracker.record_now();
        }
    }

    /// Synchronously poll every registered source once and return the resulting snapshot.
    pub fn poll_once_sync(&self) -> MetricsSnapshot {
        let now = Instant::now();
        let mode = self.current_power_mode();
        let cfg = self.cfg.load_full();
        let mut staged = (**self.snapshot.load()).clone();

        if let Ok(mut slots) = self.sources.lock() {
            for slot in slots.iter_mut() {
                if slot.source.name() == "disk" && cfg.sensors.disable_drive_scan {
                    staged.disks.clear();
                    slot.next_due = None;
                    continue;
                }
                slot.source.refresh(now, mode, &mut staged);
                slot.next_due =
                    effective_interval(slot.source.as_ref(), mode, &cfg).map(|d| now + d);
            }
        }

        let mouse_hz = self
            .mouse_tracker
            .lock()
            .ok()
            .and_then(|mut t| t.polling_hz_if_active(now));
        let ts_ms = Utc::now().timestamp_millis();

        // `ArcSwap::rcu` returns the previous value; return the newly committed snapshot instead.
        self.snapshot.rcu(|cur| {
            let mut next = (**cur).clone();
            next.timestamp_unix_ms = ts_ms;
            next.power_mode = mode;
            next.cpu = staged.cpu.clone();
            next.gpus = staged.gpus.clone();
            next.memory = staged.memory.clone();
            next.disks = staged.disks.clone();
            next.network = staged.network.clone();
            next.diagnostics = staged.diagnostics.clone();
            if mouse_hz.is_some() {
                next.fps.mouse_polling_hz = mouse_hz;
            }
            next
        });
        (*self.snapshot.load_full()).clone()
    }

    /// Gracefully signal cancellation and join the collection thread.
    pub fn stop(&mut self) {
        if let Some(stop) = &self.stop_signal {
            stop.cancel();
        }
        if let Ok(guard) = self.wake_signal.lock() {
            if let Some(wake) = guard.as_ref() {
                wake.cancel();
            }
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        self.stop_signal = None;
        if let Ok(mut guard) = self.wake_signal.lock() {
            *guard = None;
        }
    }
}

impl Drop for SensorEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

#[allow(clippy::too_many_arguments)]
fn run_scheduler_loop(
    cfg_swap: Arc<ArcSwap<SensorEngineConfig>>,
    mut timer: Option<HighResTimer>,
    stop: CancelSignal,
    wake: CancelSignal,
    mode_atomic: Arc<AtomicU8>,
    snapshot: Arc<ArcSwap<MetricsSnapshot>>,
    sources: Arc<Mutex<Vec<SourceSlot>>>,
    mouse_tracker: Arc<Mutex<MouseRateTracker>>,
) {
    let mut last_mode = decode_power_mode(mode_atomic.load(Ordering::Acquire));
    let mut last_debug_log: Option<Instant> = None;

    loop {
        if stop.is_cancelled() {
            break;
        }
        // Reset wake BEFORE reading config/mode and computing next_sleep so concurrent mode
        // changes, config hot-updates, or stop requests can never be missed.
        wake.reset();

        let now = Instant::now();
        let cfg = cfg_swap.load_full();
        let mode = decode_power_mode(mode_atomic.load(Ordering::Acquire));
        let mode_changed = mode != last_mode;
        if mode_changed {
            last_mode = mode;
        }

        let mut next_earliest: Option<Instant> = None;
        let mut refreshed_any = false;
        let mut refreshed_flags = Vec::new();
        let mut staged = (**snapshot.load()).clone();

        if let Ok(mut slots) = sources.lock() {
            refreshed_flags.reserve(slots.len());
            for slot in slots.iter_mut() {
                if mode_changed {
                    slot.source.on_mode_change(mode);
                    slot.next_due = None;
                }
                let Some(interval) = effective_interval(slot.source.as_ref(), mode, &cfg) else {
                    slot.next_due = None;
                    refreshed_flags.push(None);
                    continue;
                };
                let is_due = slot.next_due.is_none_or(|due| now >= due);
                if is_due {
                    slot.source.refresh(now, mode, &mut staged);
                    let due = now + interval;
                    slot.next_due = Some(due);
                    refreshed_any = true;
                    refreshed_flags.push(Some(slot.source.name()));
                    next_earliest = Some(next_earliest.map_or(due, |e| e.min(due)));
                } else if let Some(due) = slot.next_due {
                    refreshed_flags.push(None);
                    next_earliest = Some(next_earliest.map_or(due, |e| e.min(due)));
                }
            }
        }

        if refreshed_any {
            let mouse_hz = mouse_tracker.lock().ok().and_then(|mut t| {
                if t.has_received_events() {
                    Some(t.polling_hz_if_active(now))
                } else {
                    None
                }
            });
            let ts_ms = Utc::now().timestamp_millis();
            snapshot.rcu(|cur| {
                let mut next = (**cur).clone();
                next.timestamp_unix_ms = ts_ms;
                next.power_mode = mode;
                for name in refreshed_flags.iter().flatten() {
                    match *name {
                        "cpu" => next.cpu = staged.cpu.clone(),
                        "gpu" => next.gpus = staged.gpus.clone(),
                        "memory" => next.memory = staged.memory.clone(),
                        "network" => next.network = staged.network.clone(),
                        "disk" => next.disks = staged.disks.clone(),
                        "diagnostics" => next.diagnostics = staged.diagnostics.clone(),
                        _ => {}
                    }
                }
                if cfg.sensors.disable_drive_scan {
                    next.disks.clear();
                }
                if let Some(hz_opt) = mouse_hz {
                    next.fps.mouse_polling_hz = hz_opt;
                }
                next
            });
        }

        let wait_mode = timer_wait_mode(&cfg.sensors);
        if cfg.sensors.debug_mode
            && last_debug_log
                .is_none_or(|last| now.saturating_duration_since(last) >= DEBUG_LOG_INTERVAL)
        {
            last_debug_log = Some(now);
            let snap = snapshot.load();
            tracing::debug!(
                ?mode,
                ?wait_mode,
                cpu_temp_c = ?snap.cpu.temp_c,
                cpu_temp_source = %snap.cpu.temp_source,
                pawnio_status = ?snap.cpu.pawnio_status,
                gpu_count = snap.gpus.len(),
                disk_count = snap.disks.len(),
                has_weather = snap.weather.is_some(),
                "sensor engine scheduler summary"
            );
        }

        if stop.is_cancelled() {
            break;
        }

        let sleep_dur = next_earliest
            .map(|due| due.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|| Duration::from_secs(10));

        match wait_mode {
            TimerWaitMode::AudioCompatStandard => {
                // Immediately release any previously created high-resolution waitable timer handle.
                if timer.take().is_some() && cfg.sensors.debug_mode {
                    tracing::info!("released HighResTimer handle for audio_compat_timer_mode");
                }
                let _ = wake.wait_timeout(sleep_dur);
            }
            TimerWaitMode::HighResolution => {
                if timer.is_none() {
                    timer = HighResTimer::new().ok();
                }
                if let Some(t) = timer.as_ref() {
                    let _ = t.sleep_or_cancel(sleep_dur, &wake);
                } else {
                    let _ = wake.wait_timeout(sleep_dur);
                }
            }
        }
    }
}
