use std::collections::{HashMap, VecDeque};

use wg_core::model::{FpsMetrics, RenderApi, FRAME_TIME_HISTORY_CAP};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

/// Per-PID ring buffer upper bound to prevent unbounded memory growth.
pub const FRAME_QUEUE_CAP: usize = 4096;

/// Rolling window duration in nanoseconds (5 seconds).
pub const ROLLING_WINDOW_NS: u64 = 5_000_000_000;

/// When no new frame arrives within this interval, FPS drops to zero instead of freezing.
pub const STALE_STREAM_TIMEOUT_NS: u64 = 1_500_000_000;

/// Within this window, if a PID produces DXGI/D3D9 events, DxgKrnl fallback events are ignored
/// to avoid double-counting the same swapchain present.
pub const API_DEDUP_WINDOW_NS: u64 = 1_000_000_000;

const NS_PER_MS: f64 = 1_000_000.0;
const NS_PER_SEC: f64 = 1_000_000_000.0;

/// Single recorded present timestamp for a process.
#[derive(Debug, Clone, Copy)]
pub struct FrameStamp {
    pub timestamp_ns: u64,
    pub api: RenderApi,
}

/// Query the system QPC frequency (ticks per second). Returns `0` on failure.
pub fn query_qpc_frequency() -> i64 {
    let mut freq: i64 = 0;
    if unsafe { QueryPerformanceFrequency(&mut freq) }.is_ok() && freq > 0 {
        freq
    } else {
        0
    }
}

/// Query the current QPC counter converted to nanoseconds.
pub fn current_qpc_ns() -> u64 {
    let freq = query_qpc_frequency();
    if freq <= 0 {
        return 0;
    }
    let mut counter: i64 = 0;
    if unsafe { QueryPerformanceCounter(&mut counter) }.is_ok() && counter > 0 {
        qpc_to_ns(counter, freq)
    } else {
        0
    }
}

/// Convert a QPC tick value into nanoseconds using `u128` arithmetic to avoid overflow.
#[inline]
pub fn qpc_to_ns(qpc_ticks: i64, qpc_freq: i64) -> u64 {
    if qpc_ticks <= 0 || qpc_freq <= 0 {
        return 0;
    }
    let ns = (qpc_ticks as u128).saturating_mul(1_000_000_000u128) / (qpc_freq as u128);
    ns.min(u64::MAX as u128) as u64
}

#[derive(Debug)]
struct PidFrameBuffer {
    stamps: VecDeque<FrameStamp>,
    low_reset_after_ns: u64,
    last_high_prio_ns: u64,
    last_api: RenderApi,
    sample_count: u64,
}

impl PidFrameBuffer {
    fn new() -> Self {
        Self {
            stamps: VecDeque::with_capacity(256),
            low_reset_after_ns: 0,
            last_high_prio_ns: 0,
            last_api: RenderApi::Unknown,
            sample_count: 0,
        }
    }

    fn prune_before(&mut self, cutoff_ns: u64) {
        while let Some(front) = self.stamps.front() {
            if front.timestamp_ns < cutoff_ns {
                self.stamps.pop_front();
            } else {
                break;
            }
        }
    }

    fn push(&mut self, timestamp_ns: u64, api: RenderApi, from_dxgkrnl: bool) -> bool {
        if timestamp_ns == 0 {
            return false;
        }
        if from_dxgkrnl
            && self.last_high_prio_ns > 0
            && timestamp_ns.saturating_sub(self.last_high_prio_ns) <= API_DEDUP_WINDOW_NS
        {
            return false;
        }
        if !from_dxgkrnl && matches!(api, RenderApi::Dxgi | RenderApi::D3D9) {
            self.last_high_prio_ns = timestamp_ns;
        }
        if let Some(back) = self.stamps.back() {
            if timestamp_ns <= back.timestamp_ns {
                return false;
            }
        }
        if timestamp_ns > ROLLING_WINDOW_NS {
            self.prune_before(timestamp_ns - ROLLING_WINDOW_NS);
        }
        if self.stamps.len() >= FRAME_QUEUE_CAP {
            self.stamps.pop_front();
        }
        self.stamps.push_back(FrameStamp { timestamp_ns, api });
        if api != RenderApi::Unknown {
            self.last_api = api;
        }
        self.sample_count = self.sample_count.saturating_add(1);
        true
    }

    fn reset_lows(&mut self) {
        self.low_reset_after_ns = self.stamps.back().map_or(0, |s| s.timestamp_ns);
    }

    fn count_within(&self, now_ns: u64, within_ns: u64) -> u64 {
        let cutoff = now_ns.saturating_sub(within_ns);
        self.stamps
            .iter()
            .rev()
            .take_while(|s| s.timestamp_ns >= cutoff && s.timestamp_ns <= now_ns)
            .count() as u64
    }
}

/// Thread-safe-compatible (via external `Mutex`) per-PID present tracker and FPS calculator.
#[derive(Debug, Default)]
pub struct FpsTracker {
    pids: HashMap<u32, PidFrameBuffer>,
    scratch_dts_ms: Vec<f64>,
    scratch_low_dts_ms: Vec<f64>,
    qpc_freq: i64,
}

impl FpsTracker {
    pub fn new() -> Self {
        Self {
            pids: HashMap::new(),
            scratch_dts_ms: Vec::with_capacity(256),
            scratch_low_dts_ms: Vec::with_capacity(256),
            qpc_freq: query_qpc_frequency(),
        }
    }

    /// Record a present event using a nanosecond timestamp.
    ///
    /// Returns `true` if accepted into the buffer.
    pub fn record_present(&mut self, pid: u32, timestamp_ns: u64, api: RenderApi) -> bool {
        self.record_present_with_source(pid, timestamp_ns, api, false)
    }

    /// Record a present event using a raw QPC tick timestamp.
    pub fn record_present_qpc(&mut self, pid: u32, qpc_ticks: i64, api: RenderApi) -> bool {
        let ns = qpc_to_ns(qpc_ticks, self.qpc_freq);
        self.record_present_with_source(pid, ns, api, false)
    }

    /// Record a present event while optionally marking it as a lower-priority `DxgKrnl` fallback.
    ///
    /// Hot-path friendly for ETW callbacks: zero string formatting and minimal allocations.
    pub fn record_present_with_source(
        &mut self,
        pid: u32,
        timestamp_ns: u64,
        api: RenderApi,
        from_dxgkrnl: bool,
    ) -> bool {
        if pid == 0 || timestamp_ns == 0 {
            return false;
        }
        let buf = self.pids.entry(pid).or_insert_with(PidFrameBuffer::new);
        buf.push(timestamp_ns, api, from_dxgkrnl)
    }

    /// Reset 1% Low and 0.1% Low calculation baseline for a single PID or all tracked PIDs.
    pub fn reset_lows(&mut self, pid: Option<u32>) {
        match pid {
            Some(target) => {
                if let Some(buf) = self.pids.get_mut(&target) {
                    buf.reset_lows();
                }
            }
            None => {
                for buf in self.pids.values_mut() {
                    buf.reset_lows();
                }
            }
        }
    }

    /// Drop all buffered frame timestamps for `pid`.
    pub fn remove_pid(&mut self, pid: u32) {
        self.pids.remove(&pid);
    }

    /// Return the current buffered frame count for `pid` (useful for tests/diagnostics).
    pub fn buffered_frames(&self, pid: u32) -> usize {
        self.pids.get(&pid).map_or(0, |b| b.stamps.len())
    }

    /// Return `(pid, present_count, last_api)` for PIDs that presented within `within_ns` of now,
    /// sorted by present count descending.
    pub fn active_present_pids(&self, within_ns: u64) -> Vec<(u32, u64, RenderApi)> {
        self.active_present_pids_at(current_qpc_ns(), within_ns)
    }

    /// Deterministic version of [`Self::active_present_pids`] parameterized by `now_ns`.
    pub fn active_present_pids_at(
        &self,
        now_ns: u64,
        within_ns: u64,
    ) -> Vec<(u32, u64, RenderApi)> {
        let mut out: Vec<(u32, u64, RenderApi)> = self
            .pids
            .iter()
            .filter_map(|(&pid, buf)| {
                let count = buf.count_within(now_ns, within_ns);
                if count > 0 {
                    Some((pid, count, buf.last_api))
                } else {
                    None
                }
            })
            .collect();
        out.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out
    }

    /// Compute an [`FpsMetrics`] snapshot for `pid` at `now_ns`.
    pub fn snapshot(&mut self, pid: Option<u32>, now_ns: u64) -> FpsMetrics {
        let Some(target_pid) = pid else {
            return FpsMetrics::default();
        };
        let Some(buf) = self.pids.get_mut(&target_pid) else {
            return FpsMetrics {
                target_pid: Some(target_pid),
                ..FpsMetrics::default()
            };
        };

        let cutoff = now_ns.saturating_sub(ROLLING_WINDOW_NS);
        buf.prune_before(cutoff);

        // Build frame intervals strictly within [cutoff, now_ns].
        self.scratch_dts_ms.clear();
        self.scratch_low_dts_ms.clear();

        let mut prev_ns: Option<u64> = None;
        let mut first_valid_ns: Option<u64> = None;
        let mut last_valid_ns: u64 = 0;

        for stamp in &buf.stamps {
            if stamp.timestamp_ns > now_ns {
                break;
            }
            if first_valid_ns.is_none() {
                first_valid_ns = Some(stamp.timestamp_ns);
            }
            if let Some(prev) = prev_ns {
                if stamp.timestamp_ns > prev {
                    let dt_ms = (stamp.timestamp_ns - prev) as f64 / NS_PER_MS;
                    self.scratch_dts_ms.push(dt_ms);
                    if prev >= buf.low_reset_after_ns {
                        self.scratch_low_dts_ms.push(dt_ms);
                    }
                }
            }
            prev_ns = Some(stamp.timestamp_ns);
            last_valid_ns = stamp.timestamp_ns;
        }

        let interval_count = self.scratch_dts_ms.len();
        if interval_count == 0 {
            return FpsMetrics {
                target_pid: Some(target_pid),
                sample_count: buf.sample_count,
                render_api: buf.last_api,
                ..FpsMetrics::default()
            };
        }

        let history_start = interval_count.saturating_sub(FRAME_TIME_HISTORY_CAP);
        let frame_time_history_ms: Vec<f32> = self.scratch_dts_ms[history_start..]
            .iter()
            .map(|&v| v as f32)
            .collect();

        if now_ns.saturating_sub(last_valid_ns) > STALE_STREAM_TIMEOUT_NS {
            return FpsMetrics {
                target_pid: Some(target_pid),
                frame_time_history_ms,
                sample_count: buf.sample_count,
                render_api: buf.last_api,
                ..FpsMetrics::default()
            };
        }

        let first_ns = first_valid_ns.unwrap_or(last_valid_ns);
        let span_ns = last_valid_ns.saturating_sub(first_ns);
        let fps = if span_ns > 0 {
            (interval_count as f64 / (span_ns as f64 / NS_PER_SEC)) as f32
        } else {
            0.0
        };
        let frame_time_ms = if span_ns > 0 {
            ((span_ns as f64 / NS_PER_MS) / interval_count as f64) as f32
        } else {
            0.0
        };

        let (fps_1_low, fps_01_low) = compute_lows_from_intervals(&mut self.scratch_low_dts_ms);

        FpsMetrics {
            target_pid: Some(target_pid),
            fps,
            frame_time_ms,
            fps_1_low,
            fps_01_low,
            frame_time_history_ms,
            sample_count: buf.sample_count,
            is_degraded: false,
            render_api: buf.last_api,
            mouse_polling_hz: None,
        }
    }
}

/// Compute `(fps_1_low, fps_01_low)` as the reciprocal of the mean of the slowest 1% / 0.1%
/// frame intervals. When fewer than 10 intervals are available, falls back to the slowest frame.
pub fn compute_lows_from_intervals(dts_ms: &mut [f64]) -> (f32, f32) {
    let n = dts_ms.len();
    if n == 0 {
        return (0.0, 0.0);
    }
    dts_ms.sort_unstable_by(|a, b| b.total_cmp(a));

    let low1_count = if n < 10 {
        1
    } else {
        ((n as f64) * 0.01).ceil().max(1.0) as usize
    }
    .min(n);
    let low01_count = if n < 10 {
        1
    } else {
        ((n as f64) * 0.001).ceil().max(1.0) as usize
    }
    .min(n);

    let mean_slow_1 = dts_ms[..low1_count].iter().sum::<f64>() / low1_count as f64;
    let mean_slow_01 = dts_ms[..low01_count].iter().sum::<f64>() / low01_count as f64;

    let fps_1_low = if mean_slow_1 > 0.0 {
        (1000.0 / mean_slow_1) as f32
    } else {
        0.0
    };
    let fps_01_low = if mean_slow_01 > 0.0 {
        (1000.0 / mean_slow_01) as f32
    } else {
        0.0
    };
    (fps_1_low, fps_01_low)
}

/// Summary metrics produced at the end of a game session.
#[derive(Debug, Clone, Copy, Default)]
pub struct SessionFpsSummary {
    pub avg_fps: f32,
    pub low1_fps: f32,
    pub low01_fps: f32,
}

const LOW_WINDOW_CAP: usize = 4096;
const FINE_BUCKETS: usize = 2000; // 0..100ms @ 0.05ms resolution
const COARSE_BUCKETS: usize = 800; // 100..500ms @ 0.5ms resolution
const TAIL_BUCKETS: usize = 300; // 500..2000ms @ 5ms resolution
const TOTAL_HIST_BUCKETS: usize = FINE_BUCKETS + COARSE_BUCKETS + TAIL_BUCKETS + 1;

/// Bounded-memory accumulator for whole-session average FPS, 1% Low, and 0.1% Low.
#[derive(Debug, Clone)]
pub struct SessionStatsAccumulator {
    fps_sum: f64,
    fps_count: u64,
    low1_windows: Vec<f32>,
    low01_windows: Vec<f32>,
    histogram: Box<[u64; TOTAL_HIST_BUCKETS]>,
    hist_total_frames: u64,
    overflow_sum_ms: f64,
    overflow_count: u64,
}

impl Default for SessionStatsAccumulator {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionStatsAccumulator {
    pub fn new() -> Self {
        Self {
            fps_sum: 0.0,
            fps_count: 0,
            low1_windows: Vec::new(),
            low01_windows: Vec::new(),
            histogram: Box::new([0u64; TOTAL_HIST_BUCKETS]),
            hist_total_frames: 0,
            overflow_sum_ms: 0.0,
            overflow_count: 0,
        }
    }

    /// Record a periodic FPS sample (e.g. 1 Hz snapshot from the active session).
    pub fn record_sample(&mut self, fps: f32, low1_fps: f32, low01_fps: f32) {
        if fps.is_finite() && fps > 0.0 {
            self.fps_sum += fps as f64;
            self.fps_count = self.fps_count.saturating_add(1);
        }
        if low1_fps.is_finite() && low1_fps > 0.0 {
            push_slowest_bounded(&mut self.low1_windows, low1_fps, LOW_WINDOW_CAP);
        }
        if low01_fps.is_finite() && low01_fps > 0.0 {
            push_slowest_bounded(&mut self.low01_windows, low01_fps, LOW_WINDOW_CAP);
        }
    }

    /// Record an individual frame duration (ms) into the fixed-memory histogram.
    ///
    /// When present, histogram data provides exact session-wide 1% Low and 0.1% Low metrics.
    pub fn record_frame_time_ms(&mut self, dt_ms: f32) {
        if !dt_ms.is_finite() || dt_ms <= 0.0 {
            return;
        }
        let dt = dt_ms as f64;
        let idx = if dt < 100.0 {
            (dt / 0.05).floor() as usize
        } else if dt < 500.0 {
            FINE_BUCKETS + ((dt - 100.0) / 0.5).floor() as usize
        } else if dt < 2000.0 {
            FINE_BUCKETS + COARSE_BUCKETS + ((dt - 500.0) / 5.0).floor() as usize
        } else {
            self.overflow_sum_ms += dt;
            self.overflow_count = self.overflow_count.saturating_add(1);
            TOTAL_HIST_BUCKETS - 1
        };
        let clamped = idx.min(TOTAL_HIST_BUCKETS - 1);
        self.histogram[clamped] = self.histogram[clamped].saturating_add(1);
        self.hist_total_frames = self.hist_total_frames.saturating_add(1);
    }

    /// Summarize whole-session `(avg_fps, low1_fps, low01_fps)`.
    pub fn summarize(&self) -> SessionFpsSummary {
        let avg_fps = if self.fps_count > 0 {
            (self.fps_sum / self.fps_count as f64) as f32
        } else if self.hist_total_frames > 0 {
            let mean_ms = self.histogram_mean_ms(self.hist_total_frames);
            if mean_ms > 0.0 {
                (1000.0 / mean_ms) as f32
            } else {
                0.0
            }
        } else {
            0.0
        };

        let (low1_fps, low01_fps) = if self.hist_total_frames > 0 {
            let low1_count = if self.hist_total_frames < 10 {
                1
            } else {
                ((self.hist_total_frames as f64) * 0.01).ceil().max(1.0) as u64
            };
            let low01_count = if self.hist_total_frames < 10 {
                1
            } else {
                ((self.hist_total_frames as f64) * 0.001).ceil().max(1.0) as u64
            };
            (
                self.histogram_slowest_fps(low1_count),
                self.histogram_slowest_fps(low01_count),
            )
        } else {
            (
                slowest_decile_mean_fps(&self.low1_windows),
                slowest_decile_mean_fps(&self.low01_windows),
            )
        };

        SessionFpsSummary {
            avg_fps,
            low1_fps,
            low01_fps,
        }
    }

    fn bucket_midpoint_ms(&self, idx: usize) -> f64 {
        if idx < FINE_BUCKETS {
            (idx as f64 + 0.5) * 0.05
        } else if idx < FINE_BUCKETS + COARSE_BUCKETS {
            100.0 + ((idx - FINE_BUCKETS) as f64 + 0.5) * 0.5
        } else if idx < FINE_BUCKETS + COARSE_BUCKETS + TAIL_BUCKETS {
            500.0 + ((idx - FINE_BUCKETS - COARSE_BUCKETS) as f64 + 0.5) * 5.0
        } else if self.overflow_count > 0 {
            self.overflow_sum_ms / self.overflow_count as f64
        } else {
            2000.0
        }
    }

    fn histogram_mean_ms(&self, total: u64) -> f64 {
        if total == 0 {
            return 0.0;
        }
        let mut sum = 0.0;
        for (idx, &count) in self.histogram.iter().enumerate() {
            if count > 0 {
                sum += self.bucket_midpoint_ms(idx) * count as f64;
            }
        }
        sum / total as f64
    }

    fn histogram_slowest_fps(&self, target_count: u64) -> f32 {
        if target_count == 0 {
            return 0.0;
        }
        let mut remaining = target_count;
        let mut sum_ms = 0.0;
        let mut taken = 0u64;
        for idx in (0..TOTAL_HIST_BUCKETS).rev() {
            let count = self.histogram[idx];
            if count == 0 {
                continue;
            }
            let take = count.min(remaining);
            sum_ms += self.bucket_midpoint_ms(idx) * take as f64;
            taken += take;
            remaining -= take;
            if remaining == 0 {
                break;
            }
        }
        if taken == 0 || sum_ms <= 0.0 {
            0.0
        } else {
            (1000.0 / (sum_ms / taken as f64)) as f32
        }
    }
}

fn push_slowest_bounded(buf: &mut Vec<f32>, val: f32, cap: usize) {
    if buf.len() < cap {
        buf.push(val);
        return;
    }
    if let Some((max_idx, &max_val)) = buf
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
    {
        if val < max_val {
            buf[max_idx] = val;
        }
    }
}

fn slowest_decile_mean_fps(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable_by(|a, b| a.total_cmp(b));
    let k = ((sorted.len() as f64) * 0.1).ceil().max(1.0) as usize;
    let sum: f64 = sorted[..k].iter().map(|&v| v as f64).sum();
    (sum / k as f64) as f32
}
