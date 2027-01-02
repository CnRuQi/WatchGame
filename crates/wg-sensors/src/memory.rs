use std::mem::size_of;
use std::time::{Duration, Instant};

use wg_core::model::{MemoryMetrics, MetricsSnapshot, PowerMode};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

use crate::engine::MetricSource;

const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;

/// Zero-handle collector backed by `GlobalMemoryStatusEx`.
#[derive(Debug)]
pub struct MemoryCollector {
    idle_sleep_enabled: bool,
}

impl Default for MemoryCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryCollector {
    pub fn new() -> Self {
        Self {
            idle_sleep_enabled: true,
        }
    }

    pub fn sample(&self) -> MemoryMetrics {
        let mut status = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
        if ok.is_err() {
            return MemoryMetrics::default();
        }

        let total_mb = (status.ullTotalPhys as f64 / BYTES_PER_MIB) as f32;
        let available_mb = (status.ullAvailPhys as f64 / BYTES_PER_MIB) as f32;
        let used_mb = (total_mb - available_mb).max(0.0);
        let usage_pct = if total_mb > 0.0 {
            (used_mb / total_mb * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        let commit_total_mb = (status.ullTotalPageFile as f64 / BYTES_PER_MIB) as f32;
        let commit_used_mb = (status
            .ullTotalPageFile
            .saturating_sub(status.ullAvailPageFile) as f64
            / BYTES_PER_MIB) as f32;

        MemoryMetrics {
            used_mb,
            total_mb,
            available_mb,
            usage_pct,
            commit_used_mb,
            commit_total_mb,
        }
    }
}

impl MetricSource for MemoryCollector {
    fn name(&self) -> &'static str {
        "memory"
    }

    fn min_interval(&self, mode: PowerMode) -> Option<Duration> {
        match mode {
            PowerMode::DesktopVisible | PowerMode::InGameOverlay => Some(Duration::ZERO),
            PowerMode::TrayIdle => {
                if self.idle_sleep_enabled {
                    None
                } else {
                    Some(Duration::ZERO)
                }
            }
        }
    }

    fn refresh(&mut self, _now: Instant, _mode: PowerMode, snapshot: &mut MetricsSnapshot) {
        snapshot.memory = self.sample();
    }

    fn update_intervals(&mut self, _slow_interval: Duration, idle_sleep_enabled: bool) {
        self.idle_sleep_enabled = idle_sleep_enabled;
    }
}
