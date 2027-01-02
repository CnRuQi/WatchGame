use std::collections::VecDeque;
use std::mem::size_of;
use std::time::{Duration, Instant};

use chrono::Utc;
use wg_core::handle::{current_process_handle_count, is_current_process_elevated};
use wg_core::model::{DiagPoint, MetricsSnapshot, PowerMode, SelfDiagnostics};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

use crate::engine::MetricSource;

pub const DIAG_HISTORY_CAP: usize = 180;
const DEFAULT_WARMUP_SAMPLES: u64 = 3;
const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;

#[inline]
fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

/// Self-monitoring collector tracking WatchGame's own handle count, RAM, and CPU usage.
///
/// Uses only the pseudo-handle from `GetCurrentProcess()`, opening zero kernel handles.
#[derive(Debug)]
pub struct SelfDiagnosticsCollector {
    start_instant: Instant,
    is_elevated: bool,
    logical_cpu_count: usize,
    warmup_samples: u64,
    sample_count: u64,
    handle_baseline: Option<u32>,
    prev_proc_time: Option<(u64, Instant)>,
    history: VecDeque<DiagPoint>,
    idle_sleep_enabled: bool,
}

impl Default for SelfDiagnosticsCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl SelfDiagnosticsCollector {
    pub fn new() -> Self {
        Self::with_warmup(DEFAULT_WARMUP_SAMPLES)
    }

    pub fn with_warmup(warmup_samples: u64) -> Self {
        let logical_cpu_count = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        Self {
            start_instant: Instant::now(),
            is_elevated: is_current_process_elevated(),
            logical_cpu_count,
            warmup_samples: warmup_samples.max(1),
            sample_count: 0,
            handle_baseline: None,
            prev_proc_time: None,
            history: VecDeque::with_capacity(DIAG_HISTORY_CAP),
            idle_sleep_enabled: true,
        }
    }

    pub fn sample(&mut self) -> SelfDiagnostics {
        let now = Instant::now();
        let handle_count = current_process_handle_count();
        let (private_mb, working_set_mb) = query_current_process_memory_mb();
        let cpu_pct = self.sample_cpu_pct(now);

        self.sample_count = self.sample_count.saturating_add(1);
        if self.handle_baseline.is_none() && self.sample_count >= self.warmup_samples {
            self.handle_baseline = Some(handle_count);
        }
        let baseline = self.handle_baseline.unwrap_or(handle_count);
        let handle_delta = (handle_count as i64 - baseline as i64)
            .clamp(i32::MIN as i64, i32::MAX as i64) as i32;

        let point = DiagPoint {
            ts_unix: Utc::now().timestamp(),
            handle_count,
            private_mb,
            working_set_mb,
            cpu_pct,
        };
        if self.history.len() >= DIAG_HISTORY_CAP {
            self.history.pop_front();
        }
        self.history.push_back(point);

        SelfDiagnostics {
            handle_count,
            handle_baseline: baseline,
            handle_delta,
            private_mb,
            working_set_mb,
            cpu_pct,
            uptime_secs: self.start_instant.elapsed().as_secs(),
            is_elevated: self.is_elevated,
            history: self.history.iter().cloned().collect(),
            etw_events_lost: 0,
            etw_buffers_lost: 0,
            etw_decode_fallback_count: 0,
        }
    }

    fn sample_cpu_pct(&mut self, now: Instant) -> f32 {
        let mut create = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let ok = unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut create,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        };
        if ok.is_err() {
            return 0.0;
        }
        let total_100ns = filetime_to_u64(kernel).saturating_add(filetime_to_u64(user));
        let cpu_pct = match self.prev_proc_time {
            Some((prev_100ns, prev_at)) => {
                let elapsed_100ns = now.saturating_duration_since(prev_at).as_nanos() / 100;
                let capacity = elapsed_100ns.saturating_mul(self.logical_cpu_count.max(1) as u128);
                if capacity == 0 {
                    0.0
                } else {
                    let delta = total_100ns.saturating_sub(prev_100ns) as f64;
                    ((delta / capacity as f64) * 100.0).clamp(0.0, 100.0) as f32
                }
            }
            None => 0.0,
        };
        self.prev_proc_time = Some((total_100ns, now));
        cpu_pct
    }
}

fn query_current_process_memory_mb() -> (f32, f32) {
    let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
            size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        )
    };
    if !ok.as_bool() {
        return (0.0, 0.0);
    }
    let private_mb = (pmc.PrivateUsage as f64 / BYTES_PER_MIB) as f32;
    let working_set_mb = (pmc.WorkingSetSize as f64 / BYTES_PER_MIB) as f32;
    (private_mb, working_set_mb)
}

impl MetricSource for SelfDiagnosticsCollector {
    fn name(&self) -> &'static str {
        "diagnostics"
    }

    fn min_interval(&self, mode: PowerMode) -> Option<Duration> {
        match mode {
            PowerMode::DesktopVisible => Some(Duration::ZERO),
            PowerMode::InGameOverlay => Some(Duration::from_secs(2)),
            PowerMode::TrayIdle => {
                if self.idle_sleep_enabled {
                    None
                } else {
                    Some(Duration::from_secs(10))
                }
            }
        }
    }

    fn refresh(&mut self, _now: Instant, _mode: PowerMode, snapshot: &mut MetricsSnapshot) {
        snapshot.diagnostics = self.sample();
    }

    fn update_intervals(&mut self, _slow_interval: Duration, idle_sleep_enabled: bool) {
        self.idle_sleep_enabled = idle_sleep_enabled;
    }
}
