use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use chrono::Utc;
use wg_core::model::{
    BenchmarkResult, BenchmarkStatus, FpsMetrics, FrameTimeHistogram, PresentMode, RenderApi,
    FRAME_TIME_HISTORY_CAP,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

/// High-bit tag applied to synthetic `DxgKrnl` fallback swapchain keys so they never collide with
/// user-mode `IDXGISwapChain` / `IDirect3DSwapChain9` pointers.
pub const DXGKRNL_FALLBACK_CHAIN_BIT: u64 = 0x8000_0000_0000_0000;

/// Secondary synthetic key tag applied to `DxgKrnl 166 (Blit_Info, bRedirectedPresent=1)` fallback
/// streams (used by windowed/borderless OpenGL `wglSwapBuffers`) so they stay isolated from both
/// user-mode swapchain pointers and `DxgKrnl 184` fallback streams.
pub const DXGKRNL_BLIT_FALLBACK_CHAIN_BIT: u64 = 0x4000_0000_0000_0000;

/// Per-swapchain ring buffer upper bound (covers ~800 FPS over a 10s Low window).
pub const FRAME_QUEUE_CAP: usize = 8192;

/// Display FPS rolling window duration (1.0 second) for fast scene-change responsiveness.
pub const DISPLAY_FPS_WINDOW_NS: u64 = 1_000_000_000;

/// Steady-state 1% / 0.1% Low rolling window duration (10.0 seconds).
pub const LOW_WINDOW_NS: u64 = 10_000_000_000;

/// Backward-compatible alias for the longest rolling window maintained per swapchain.
pub const ROLLING_WINDOW_NS: u64 = LOW_WINDOW_NS;

/// When no new frame arrives within this interval, FPS drops to zero instead of freezing.
pub const STALE_STREAM_TIMEOUT_NS: u64 = 1_500_000_000;

/// Inactive swapchains are pruned after 4.0 seconds (aligned with PresentMon `OutputThread`).
pub const DEAD_CHAIN_CLEANUP_NS: u64 = 4_000_000_000;

/// Challengers must sustain a decisive advantage for 2.0 seconds before replacing an active primary.
pub const PRIMARY_SWITCH_HYSTERESIS_NS: u64 = 2_000_000_000;

/// Within this window, if a PID produces DXGI/D3D9 events, DxgKrnl fallback events are suppressed.
pub const API_DEDUP_WINDOW_NS: u64 = 1_000_000_000;

/// Single frame intervals longer than 1.0s represent pauses/loading/Alt+Tab and are excluded from
/// 1% / 0.1% Low and frametime history.
pub const PAUSE_GAP_CUTOFF_NS: u64 = 1_000_000_000;

/// Maximum tolerated forward QPC clock skew between ETW event timestamps and caller `now_ns`.
pub const MAX_FUTURE_SKEW_NS: u64 = 50_000_000;

/// Minimum display-window span before emitting non-zero average FPS (cold-start protection).
pub const MIN_SPAN_NS: u64 = 100_000_000;

/// Minimum valid frame interval in milliseconds (rejects duplicate/sub-0.1ms anomalies).
pub const MIN_VALID_DT_MS: f64 = 0.1;

/// DXGI flag indicating the swapchain permits tearing (variable refresh / unthrottled borderless).
const DXGI_PRESENT_ALLOW_TEARING: u32 = 0x0000_0200;

/// Cap per-stream pending session frame-time queue when not actively drained.
const SESSION_DT_QUEUE_CAP: usize = 2048;

/// Duration of the per-stream `PresentMode` majority-vote window (1.0 second).
const MODE_VOTE_WINDOW_NS: u64 = 1_000_000_000;

/// Extend the display FPS calculation to the most recent 2 intervals when frame cadence is slow.
const SLOW_FRAME_EXTEND_THRESHOLD_NS: u64 = 500_000_000;

/// Minimum dimension threshold above which a swapchain is not classified as a tiny probe/helper.
const TINY_SURFACE_THRESHOLD: u32 = 64;

/// Minimum known dimensions eligible for resolution-area scoring advantage.
const AREA_SCORE_MIN_W: u32 = 640;
const AREA_SCORE_MIN_H: u32 = 360;

/// Upper bound on raw cadence count in swapchain scoring to avoid tiny high-FPS popups dominating.
const SCORE_CADENCE_CAP: u64 = 1000;

/// Number of `PresentMode` variants for allocation-free vote counting.
const PRESENT_MODE_COUNT: usize = 8;

const NS_PER_MS: f64 = 1_000_000.0;

/// Single recorded present timestamp for a swapchain.
#[derive(Debug, Clone, Copy)]
pub struct FrameStamp {
    pub timestamp_ns: u64,
    pub api: RenderApi,
}

/// Summary of an actively presenting process returned by [`FpsTracker::recent_presenting_pids`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PresentingPidInfo {
    pub pid: u32,
    pub recent_frames: u64,
    pub fps_hint: f32,
    pub api: RenderApi,
    pub present_mode: PresentMode,
    pub allows_tearing: bool,
    pub primary_swapchain: Option<u64>,
    pub last_ts_ns: u64,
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

#[inline]
fn present_mode_index(mode: PresentMode) -> usize {
    match mode {
        PresentMode::Unknown => 0,
        PresentMode::HardwareLegacyFlip => 1,
        PresentMode::HardwareLegacyCopyToFrontBuffer => 2,
        PresentMode::HardwareIndependentFlip => 3,
        PresentMode::HardwareComposedIndependentFlip => 4,
        PresentMode::ComposedFlip => 5,
        PresentMode::ComposedCopyGpuGdi => 6,
        PresentMode::ComposedCopyCpuGdi => 7,
    }
}

#[inline]
fn present_mode_from_index(idx: usize) -> PresentMode {
    match idx {
        1 => PresentMode::HardwareLegacyFlip,
        2 => PresentMode::HardwareLegacyCopyToFrontBuffer,
        3 => PresentMode::HardwareIndependentFlip,
        4 => PresentMode::HardwareComposedIndependentFlip,
        5 => PresentMode::ComposedFlip,
        6 => PresentMode::ComposedCopyGpuGdi,
        7 => PresentMode::ComposedCopyCpuGdi,
        _ => PresentMode::Unknown,
    }
}

#[derive(Debug)]
struct ModeVoter {
    votes: [u32; PRESENT_MODE_COUNT],
    window_start_ns: u64,
    last_mode: PresentMode,
    voted_mode: PresentMode,
}

impl Default for ModeVoter {
    fn default() -> Self {
        Self {
            votes: [0; PRESENT_MODE_COUNT],
            window_start_ns: 0,
            last_mode: PresentMode::Unknown,
            voted_mode: PresentMode::Unknown,
        }
    }
}

impl ModeVoter {
    fn record(&mut self, mode: PresentMode, ts_ns: u64) {
        if mode == PresentMode::Unknown {
            return;
        }
        if ts_ns > 0
            && (self.window_start_ns == 0
                || ts_ns.saturating_sub(self.window_start_ns) >= MODE_VOTE_WINDOW_NS)
        {
            self.votes = [0; PRESENT_MODE_COUNT];
            self.window_start_ns = ts_ns;
        }
        let idx = present_mode_index(mode);
        self.votes[idx] = self.votes[idx].saturating_add(1);
        self.last_mode = mode;

        let mut best_idx = 0usize;
        let mut best_count = 0u32;
        for (i, &count) in self.votes.iter().enumerate().skip(1) {
            if count > best_count || (count == best_count && count > 0 && i == idx) {
                best_count = count;
                best_idx = i;
            }
        }
        if best_count > 0 {
            self.voted_mode = present_mode_from_index(best_idx);
        }
    }

    fn effective_mode(&self) -> PresentMode {
        if self.voted_mode != PresentMode::Unknown {
            self.voted_mode
        } else {
            self.last_mode
        }
    }
}

#[derive(Debug)]
struct SwapChainStream {
    addr: u64,
    api: RenderApi,
    stamps: VecDeque<FrameStamp>,
    last_ts_ns: u64,
    mode_voter: ModeVoter,
    allows_tearing: bool,
    dest_width: u32,
    dest_height: u32,
    sample_count: u64,
    is_dxgkrnl_fallback: bool,
    pending_session_dts_ms: VecDeque<f32>,
}

impl SwapChainStream {
    fn new(addr: u64, api: RenderApi, is_dxgkrnl_fallback: bool) -> Self {
        Self {
            addr,
            api,
            stamps: VecDeque::with_capacity(256),
            last_ts_ns: 0,
            mode_voter: ModeVoter::default(),
            allows_tearing: false,
            dest_width: 0,
            dest_height: 0,
            sample_count: 0,
            is_dxgkrnl_fallback,
            pending_session_dts_ms: VecDeque::with_capacity(256),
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

    fn push(
        &mut self,
        ts_ns: u64,
        api: RenderApi,
        present_flags: u32,
        sync_interval: i32,
    ) -> bool {
        if ts_ns == 0 {
            return false;
        }
        let prev_ts_ns = if let Some(back) = self.stamps.back() {
            if ts_ns < back.timestamp_ns {
                return false;
            }
            Some(back.timestamp_ns)
        } else {
            None
        };

        if ts_ns > LOW_WINDOW_NS {
            self.prune_before(ts_ns - LOW_WINDOW_NS);
        }
        if self.stamps.len() >= FRAME_QUEUE_CAP {
            self.stamps.pop_front();
        }
        self.stamps.push_back(FrameStamp {
            timestamp_ns: ts_ns,
            api,
        });
        if api != RenderApi::Unknown {
            self.api = api;
        }
        if (present_flags & DXGI_PRESENT_ALLOW_TEARING) != 0 && sync_interval == 0 {
            self.allows_tearing = true;
        }
        self.last_ts_ns = ts_ns;
        self.sample_count = self.sample_count.saturating_add(1);

        if let Some(prev) = prev_ts_ns {
            if ts_ns > prev {
                let dt_ns = ts_ns - prev;
                let dt_ms = dt_ns as f64 / NS_PER_MS;
                if dt_ms >= MIN_VALID_DT_MS && dt_ns <= PAUSE_GAP_CUTOFF_NS {
                    if self.pending_session_dts_ms.len() >= SESSION_DT_QUEUE_CAP {
                        self.pending_session_dts_ms.pop_front();
                    }
                    self.pending_session_dts_ms.push_back(dt_ms as f32);
                }
            }
        }
        true
    }

    fn count_within(&self, cutoff_ns: u64, upper_ns: u64) -> u64 {
        self.stamps
            .iter()
            .rev()
            .filter(|s| s.timestamp_ns <= upper_ns)
            .take_while(|s| s.timestamp_ns >= cutoff_ns)
            .count() as u64
    }

    fn last_valid_ts_at_or_before(&self, upper_ns: u64) -> Option<u64> {
        self.stamps
            .iter()
            .rev()
            .find(|s| s.timestamp_ns <= upper_ns)
            .map(|s| s.timestamp_ns)
    }

    fn is_tiny(&self) -> bool {
        self.dest_width > 0
            && self.dest_height > 0
            && (self.dest_width <= TINY_SURFACE_THRESHOLD
                || self.dest_height <= TINY_SURFACE_THRESHOLD)
    }

    fn area_bucket(&self) -> u64 {
        if self.dest_width >= AREA_SCORE_MIN_W && self.dest_height >= AREA_SCORE_MIN_H {
            (self.dest_width as u64).saturating_mul(self.dest_height as u64)
        } else {
            0
        }
    }

    fn effective_mode(&self) -> PresentMode {
        self.mode_voter.effective_mode()
    }

    #[inline]
    fn is_dxgkrnl_blit_fallback(&self) -> bool {
        self.is_dxgkrnl_fallback && (self.addr & DXGKRNL_BLIT_FALLBACK_CHAIN_BIT) != 0
    }
}

#[derive(Debug, Clone, Copy)]
struct ChainScore {
    addr: u64,
    tier_hw: u8,
    tier_cadence: u8,
    area_bucket: u64,
    recent_1500ms: u64,
}

impl ChainScore {
    fn tuple(self) -> (u8, u8, u64, u64, u64) {
        (
            self.tier_hw,
            self.tier_cadence,
            self.area_bucket,
            self.recent_1500ms,
            self.addr,
        )
    }

    /// Return `true` when `self` holds a decisive advantage over `current` that qualifies to
    /// start/continue the 2-second primary-chain switch hysteresis timer.
    fn decisively_beats(self, current: ChainScore) -> bool {
        if self.tier_hw != current.tier_hw {
            return self.tier_hw > current.tier_hw;
        }
        if self.area_bucket != current.area_bucket {
            // Known area beats unknown or meaningfully larger (>1.25x) surface.
            return if current.area_bucket == 0 {
                true
            } else if self.area_bucket == 0 {
                false
            } else {
                self.area_bucket.saturating_mul(4) > current.area_bucket.saturating_mul(5)
            };
        }
        if self.tier_cadence != current.tier_cadence {
            return self.tier_cadence > current.tier_cadence;
        }
        self.recent_1500ms.saturating_mul(4) > current.recent_1500ms.saturating_mul(5)
    }
}

#[derive(Debug)]
struct PidFrameState {
    chains: HashMap<u64, SwapChainStream>,
    primary_chain: Option<u64>,
    challenger: Option<(u64, u64)>, // (candidate_addr, first_won_ns)
    last_high_prio_ns: u64,
    last_dxgkrnl_present_ns: u64,
    low_reset_after_ns: u64,
    pid_mode_voter: ModeVoter,
    pid_allows_tearing: bool,
    pid_surface_size: (u32, u32),
}

impl PidFrameState {
    fn new() -> Self {
        Self {
            chains: HashMap::new(),
            primary_chain: None,
            challenger: None,
            last_high_prio_ns: 0,
            last_dxgkrnl_present_ns: 0,
            low_reset_after_ns: 0,
            pid_mode_voter: ModeVoter::default(),
            pid_allows_tearing: false,
            pid_surface_size: (0, 0),
        }
    }

    fn is_fallback_allowed(&self, now_ns: u64) -> bool {
        self.last_high_prio_ns == 0
            || now_ns.saturating_sub(self.last_high_prio_ns) > API_DEDUP_WINDOW_NS
    }

    fn is_blit_fallback_allowed(&self, now_ns: u64) -> bool {
        self.is_fallback_allowed(now_ns)
            && (self.last_dxgkrnl_present_ns == 0
                || now_ns.saturating_sub(self.last_dxgkrnl_present_ns) > API_DEDUP_WINDOW_NS)
    }

    fn prune_dead_chains(&mut self, now_ns: u64) {
        let dead_before = now_ns.saturating_sub(DEAD_CHAIN_CLEANUP_NS);
        self.chains
            .retain(|_, chain| !chain.stamps.is_empty() && chain.last_ts_ns >= dead_before);
        if let Some(primary) = self.primary_chain {
            if !self.chains.contains_key(&primary) {
                self.primary_chain = None;
                self.challenger = None;
            }
        }
        if let Some((cand, _)) = self.challenger {
            if !self.chains.contains_key(&cand) {
                self.challenger = None;
            }
        }
    }

    fn score_eligible_chains(&self, now_ns: u64) -> Vec<ChainScore> {
        let upper_ns = now_ns.saturating_add(MAX_FUTURE_SKEW_NS);
        let active_cutoff = now_ns.saturating_sub(STALE_STREAM_TIMEOUT_NS);
        let cadence_cutoff = now_ns.saturating_sub(DISPLAY_FPS_WINDOW_NS);
        let allow_fallback = self.is_fallback_allowed(now_ns);
        let allow_blit_fallback = self.is_blit_fallback_allowed(now_ns);

        let mut candidates: Vec<(&SwapChainStream, ChainScore)> = Vec::new();
        for chain in self.chains.values() {
            if chain.stamps.is_empty() {
                continue;
            }
            if chain.is_dxgkrnl_fallback && !allow_fallback {
                continue;
            }
            if chain.is_dxgkrnl_blit_fallback() && !allow_blit_fallback {
                continue;
            }
            let Some(last_valid_ns) = chain.last_valid_ts_at_or_before(upper_ns) else {
                continue;
            };
            if last_valid_ns < active_cutoff {
                continue;
            }
            let recent_1s = chain.count_within(cadence_cutoff, upper_ns);
            let recent_1500ms = chain
                .count_within(active_cutoff, upper_ns)
                .min(SCORE_CADENCE_CAP);
            let mode = chain.effective_mode();
            let score = ChainScore {
                addr: chain.addr,
                tier_hw: u8::from(mode.is_hardware() || chain.allows_tearing),
                tier_cadence: u8::from(recent_1s >= 5),
                area_bucket: chain.area_bucket(),
                recent_1500ms,
            };
            candidates.push((chain, score));
        }

        let has_non_tiny = candidates.iter().any(|(c, _)| !c.is_tiny());
        if has_non_tiny {
            candidates.retain(|(c, _)| !c.is_tiny());
        }

        candidates.into_iter().map(|(_, s)| s).collect()
    }

    fn select_primary_immutable(&self, now_ns: u64) -> Option<u64> {
        let scores = self.score_eligible_chains(now_ns);
        let best = scores.iter().copied().max_by_key(|s| s.tuple())?;
        let Some(cur_addr) = self.primary_chain else {
            return Some(best.addr);
        };
        let Some(cur_score) = scores.iter().copied().find(|s| s.addr == cur_addr) else {
            return Some(best.addr);
        };
        if best.addr == cur_addr {
            return Some(cur_addr);
        }
        if best.decisively_beats(cur_score) {
            if let Some((cand_addr, since_ns)) = self.challenger {
                if cand_addr == best.addr
                    && now_ns.saturating_sub(since_ns) >= PRIMARY_SWITCH_HYSTERESIS_NS
                {
                    return Some(best.addr);
                }
            }
        }
        Some(cur_addr)
    }

    fn update_primary(&mut self, now_ns: u64) -> Option<u64> {
        let scores = self.score_eligible_chains(now_ns);
        let Some(best) = scores.iter().copied().max_by_key(|s| s.tuple()) else {
            self.challenger = None;
            return self.primary_chain.filter(|a| self.chains.contains_key(a));
        };

        let Some(cur_addr) = self.primary_chain else {
            self.primary_chain = Some(best.addr);
            self.challenger = None;
            return Some(best.addr);
        };

        let Some(cur_score) = scores.iter().copied().find(|s| s.addr == cur_addr) else {
            // Former primary went stale or became excluded -> switch immediately.
            self.primary_chain = Some(best.addr);
            self.challenger = None;
            return Some(best.addr);
        };

        if best.addr == cur_addr {
            self.challenger = None;
            return Some(cur_addr);
        }

        if best.decisively_beats(cur_score) {
            match self.challenger {
                Some((cand_addr, since_ns)) if cand_addr == best.addr => {
                    if now_ns.saturating_sub(since_ns) >= PRIMARY_SWITCH_HYSTERESIS_NS {
                        self.primary_chain = Some(best.addr);
                        self.challenger = None;
                        return Some(best.addr);
                    }
                }
                _ => {
                    self.challenger = Some((best.addr, now_ns));
                }
            }
        } else {
            self.challenger = None;
        }
        Some(cur_addr)
    }

    fn fallback_chain_for_snapshot(&self) -> Option<u64> {
        if let Some(primary) = self.primary_chain {
            if self.chains.contains_key(&primary) {
                return Some(primary);
            }
        }
        self.chains
            .values()
            .max_by_key(|c| (c.last_ts_ns, c.sample_count, c.addr))
            .map(|c| c.addr)
    }

    fn reset_lows(&mut self) {
        let max_ts = self
            .chains
            .values()
            .filter_map(|c| c.stamps.back().map(|s| s.timestamp_ns))
            .max()
            .unwrap_or(0);
        self.low_reset_after_ns = max_ts;
    }

    fn total_sample_count(&self) -> u64 {
        if let Some(primary) = self.primary_chain {
            if let Some(chain) = self.chains.get(&primary) {
                return chain.sample_count;
            }
        }
        self.chains
            .values()
            .map(|c| c.sample_count)
            .max()
            .unwrap_or(0)
    }
}

/// Thread-safe-compatible (via external `Mutex`) per-PID, per-swapchain present tracker and FPS
/// calculator.
#[derive(Debug, Default)]
pub struct FpsTracker {
    pids: HashMap<u32, PidFrameState>,
    scratch_low_dts_ms: Vec<f64>,
    scratch_all_dts: Vec<(u64, u64, f64)>, // (end_ts_ns, dt_ns, dt_ms)
    qpc_freq: i64,
    clock_degraded: bool,
    last_global_prune_ns: u64,
}

impl FpsTracker {
    pub fn new() -> Self {
        Self {
            pids: HashMap::new(),
            scratch_low_dts_ms: Vec::with_capacity(512),
            scratch_all_dts: Vec::with_capacity(512),
            qpc_freq: query_qpc_frequency(),
            clock_degraded: false,
            last_global_prune_ns: 0,
        }
    }

    /// Mark whether the upstream ETW clock header failed validation (`ReservedFlags != 1` or
    /// `PerfFreq <= 0`), surfacing `FpsMetrics.is_degraded`.
    pub fn set_clock_degraded(&mut self, degraded: bool) {
        self.clock_degraded = degraded;
    }

    /// Record a present event using a nanosecond timestamp on the default swapchain (`0`).
    pub fn record_present(&mut self, pid: u32, timestamp_ns: u64, api: RenderApi) -> bool {
        self.record_swapchain_present(pid, 0, timestamp_ns, api, 0, -1, false)
    }

    /// Record a present event using a raw QPC tick timestamp on the default swapchain (`0`).
    pub fn record_present_qpc(&mut self, pid: u32, qpc_ticks: i64, api: RenderApi) -> bool {
        let ns = qpc_to_ns(qpc_ticks, self.qpc_freq);
        self.record_swapchain_present(pid, 0, ns, api, 0, -1, false)
    }

    /// Record a present event while optionally marking it as a lower-priority `DxgKrnl` fallback.
    pub fn record_present_with_source(
        &mut self,
        pid: u32,
        timestamp_ns: u64,
        api: RenderApi,
        from_dxgkrnl: bool,
    ) -> bool {
        let chain_addr = if from_dxgkrnl {
            DXGKRNL_FALLBACK_CHAIN_BIT
        } else {
            0
        };
        self.record_swapchain_present(pid, chain_addr, timestamp_ns, api, 0, -1, from_dxgkrnl)
    }

    /// Record a DXGI/D3D9/DxgKrnl visible present scoped strictly to `(pid, swapchain_addr)`.
    ///
    /// Returns `true` if accepted into the swapchain buffer.
    #[allow(clippy::too_many_arguments)]
    pub fn record_swapchain_present(
        &mut self,
        pid: u32,
        swapchain_addr: u64,
        ts_ns: u64,
        api: RenderApi,
        present_flags: u32,
        sync_interval: i32,
        from_dxgkrnl: bool,
    ) -> bool {
        if pid == 0 || ts_ns == 0 {
            return false;
        }
        let is_blit_fallback =
            from_dxgkrnl && (swapchain_addr & DXGKRNL_BLIT_FALLBACK_CHAIN_BIT) != 0;
        let state = self.pids.entry(pid).or_insert_with(PidFrameState::new);
        if from_dxgkrnl && !state.is_fallback_allowed(ts_ns) {
            return false;
        }
        if is_blit_fallback && !state.is_blit_fallback_allowed(ts_ns) {
            return false;
        }
        if !from_dxgkrnl && matches!(api, RenderApi::Dxgi | RenderApi::D3D9) {
            state.last_high_prio_ns = state.last_high_prio_ns.max(ts_ns);
        }

        let key = if from_dxgkrnl {
            swapchain_addr | DXGKRNL_FALLBACK_CHAIN_BIT
        } else {
            swapchain_addr
        };
        let pid_mode = state.pid_mode_voter.effective_mode();
        let pid_tearing = state.pid_allows_tearing;
        let pid_size = state.pid_surface_size;

        let chain = state.chains.entry(key).or_insert_with(|| {
            let mut stream = SwapChainStream::new(key, api, from_dxgkrnl);
            if pid_mode != PresentMode::Unknown {
                stream.mode_voter.record(pid_mode, ts_ns);
            }
            stream.allows_tearing = pid_tearing;
            if pid_size.0 > 0 && pid_size.1 > 0 {
                stream.dest_width = pid_size.0;
                stream.dest_height = pid_size.1;
            }
            stream
        });

        let accepted = chain.push(ts_ns, api, present_flags, sync_interval);
        if accepted && chain.allows_tearing {
            state.pid_allows_tearing = true;
        }
        if accepted && from_dxgkrnl && !is_blit_fallback {
            state.last_dxgkrnl_present_ns = state.last_dxgkrnl_present_ns.max(ts_ns);
        }

        if self.pids.len() > 64
            && ts_ns.saturating_sub(self.last_global_prune_ns) >= DEAD_CHAIN_CLEANUP_NS
        {
            self.last_global_prune_ns = ts_ns;
            self.prune_dead_streams(ts_ns);
        }
        accepted
    }

    /// Remove dead swapchains and empty PID states older than [`DEAD_CHAIN_CLEANUP_NS`].
    pub fn prune_dead_streams(&mut self, now_ns: u64) {
        self.pids.retain(|_, state| {
            state.prune_dead_chains(now_ns);
            !state.chains.is_empty()
        });
    }

    /// Record a `PresentMode` observation for `pid` (applied to PID state and active primary chain).
    pub fn update_present_mode(&mut self, pid: u32, mode: PresentMode) {
        self.update_present_mode_at(pid, mode, 0);
    }

    /// Record a `PresentMode` observation at a specific timestamp for majority voting.
    pub fn update_present_mode_at(&mut self, pid: u32, mode: PresentMode, ts_ns: u64) {
        if pid == 0 || mode == PresentMode::Unknown {
            return;
        }
        let state = self.pids.entry(pid).or_insert_with(PidFrameState::new);
        let effective_ts = if ts_ns > 0 {
            ts_ns
        } else {
            state
                .chains
                .values()
                .map(|c| c.last_ts_ns)
                .max()
                .unwrap_or(0)
        };
        state.pid_mode_voter.record(mode, effective_ts);
        if let Some(primary) = state.fallback_chain_for_snapshot() {
            if let Some(chain) = state.chains.get_mut(&primary) {
                chain.mode_voter.record(mode, effective_ts);
            }
        }
    }

    /// Explicitly set a `PresentMode` on a specific `(pid, swapchain_addr)` stream.
    pub fn set_swapchain_present_mode(&mut self, pid: u32, swapchain_addr: u64, mode: PresentMode) {
        if pid == 0 || mode == PresentMode::Unknown {
            return;
        }
        let state = self.pids.entry(pid).or_insert_with(PidFrameState::new);
        let chain = state
            .chains
            .entry(swapchain_addr)
            .or_insert_with(|| {
                SwapChainStream::new(
                    swapchain_addr,
                    RenderApi::Unknown,
                    (swapchain_addr & DXGKRNL_FALLBACK_CHAIN_BIT) != 0,
                )
            });
        chain.mode_voter.record(mode, chain.last_ts_ns);
    }

    /// Mark that `pid` has exhibited immediate/tearing presentation (`FlipImmediate` or `ALLOW_TEARING`).
    pub fn mark_allows_tearing(&mut self, pid: u32) {
        if pid == 0 {
            return;
        }
        let state = self.pids.entry(pid).or_insert_with(PidFrameState::new);
        state.pid_allows_tearing = true;
        if let Some(primary) = state.fallback_chain_for_snapshot() {
            if let Some(chain) = state.chains.get_mut(&primary) {
                chain.allows_tearing = true;
            }
        }
    }

    /// Promote a `ComposedFlip` PID/chain to `HardwareIndependentFlip` upon `MMIOFlip_Info (116)`.
    pub fn upgrade_composed_to_independent_flip(&mut self, pid: u32) {
        let Some(state) = self.pids.get_mut(&pid) else {
            return;
        };
        if state.pid_mode_voter.effective_mode() == PresentMode::ComposedFlip {
            let ts = state
                .chains
                .values()
                .map(|c| c.last_ts_ns)
                .max()
                .unwrap_or(0);
            state
                .pid_mode_voter
                .record(PresentMode::HardwareIndependentFlip, ts);
        }
        if let Some(primary) = state.fallback_chain_for_snapshot() {
            if let Some(chain) = state.chains.get_mut(&primary) {
                if chain.effective_mode() == PresentMode::ComposedFlip
                    || chain.effective_mode() == PresentMode::Unknown
                {
                    chain
                        .mode_voter
                        .record(PresentMode::HardwareIndependentFlip, chain.last_ts_ns);
                }
            }
        }
    }

    /// Update destination surface dimensions for `pid` (from Win32k event `201`).
    pub fn update_surface_size(&mut self, pid: u32, width: u32, height: u32) {
        if pid == 0 || width == 0 || height == 0 {
            return;
        }
        let state = self.pids.entry(pid).or_insert_with(PidFrameState::new);
        state.pid_surface_size = (width, height);
        if let Some(primary) = state.fallback_chain_for_snapshot() {
            if let Some(chain) = state.chains.get_mut(&primary) {
                chain.dest_width = width;
                chain.dest_height = height;
            }
        }
    }

    /// Explicitly set destination surface dimensions for a specific `(pid, swapchain_addr)`.
    pub fn set_swapchain_surface_size(
        &mut self,
        pid: u32,
        swapchain_addr: u64,
        width: u32,
        height: u32,
    ) {
        if pid == 0 || width == 0 || height == 0 {
            return;
        }
        let state = self.pids.entry(pid).or_insert_with(PidFrameState::new);
        let chain = state
            .chains
            .entry(swapchain_addr)
            .or_insert_with(|| {
                SwapChainStream::new(
                    swapchain_addr,
                    RenderApi::Unknown,
                    (swapchain_addr & DXGKRNL_FALLBACK_CHAIN_BIT) != 0,
                )
            });
        chain.dest_width = width;
        chain.dest_height = height;
    }

    /// Reset 1% Low and 0.1% Low calculation baseline for a single PID or all tracked PIDs.
    pub fn reset_lows(&mut self, pid: Option<u32>) {
        match pid {
            Some(target) => {
                if let Some(state) = self.pids.get_mut(&target) {
                    state.reset_lows();
                }
            }
            None => {
                for state in self.pids.values_mut() {
                    state.reset_lows();
                }
            }
        }
    }

    /// Drop all buffered frame timestamps for `pid`.
    pub fn remove_pid(&mut self, pid: u32) {
        self.pids.remove(&pid);
    }

    /// Return the buffered frame count on the primary (or largest) swapchain for `pid`.
    pub fn buffered_frames(&self, pid: u32) -> usize {
        let Some(state) = self.pids.get(&pid) else {
            return 0;
        };
        if let Some(primary) = state.fallback_chain_for_snapshot() {
            return state.chains.get(&primary).map_or(0, |c| c.stamps.len());
        }
        0
    }

    /// Return the currently locked primary swapchain address for `pid`, if any.
    pub fn primary_swapchain_for_pid(&self, pid: u32) -> Option<u64> {
        self.pids.get(&pid).and_then(|s| s.primary_chain)
    }

    /// Drain newly recorded valid frame intervals (in ms) from `pid`'s primary swapchain since
    /// the last call, clearing secondary chain queues to prevent stale accumulation or leaks.
    pub fn drain_session_frame_times_ms(&mut self, pid: u32) -> Vec<f32> {
        let Some(state) = self.pids.get_mut(&pid) else {
            return Vec::new();
        };
        let Some(primary) = state.fallback_chain_for_snapshot() else {
            return Vec::new();
        };
        let mut drained = Vec::new();
        for (&addr, chain) in state.chains.iter_mut() {
            if addr == primary {
                drained.reserve(chain.pending_session_dts_ms.len());
                while let Some(dt) = chain.pending_session_dts_ms.pop_front() {
                    drained.push(dt);
                }
            } else {
                chain.pending_session_dts_ms.clear();
            }
        }
        drained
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
            .recent_presenting_pids(now_ns, within_ns)
            .into_iter()
            .map(|info| (info.pid, info.recent_frames, info.api))
            .collect();
        out.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out
    }

    /// Return all PIDs presenting within `within_ns` of `now_ns`, ordered by hardware flip/tearing
    /// priority first, then frame count descending.
    pub fn recent_presenting_pids(&self, now_ns: u64, within_ns: u64) -> Vec<PresentingPidInfo> {
        let upper_ns = now_ns.saturating_add(MAX_FUTURE_SKEW_NS);
        let cutoff_ns = now_ns.saturating_sub(within_ns);
        let fps_cutoff_ns = now_ns.saturating_sub(DISPLAY_FPS_WINDOW_NS);

        let mut out = Vec::new();
        for (&pid, state) in &self.pids {
            let Some(chain_addr) = state.select_primary_immutable(now_ns) else {
                continue;
            };
            let Some(chain) = state.chains.get(&chain_addr) else {
                continue;
            };
            let recent_frames = chain.count_within(cutoff_ns, upper_ns);
            if recent_frames == 0 {
                continue;
            }
            let Some(last_ts_ns) = chain.last_valid_ts_at_or_before(upper_ns) else {
                continue;
            };
            let fps_hint = compute_chain_fps_hint(chain, fps_cutoff_ns, upper_ns);
            let mode = {
                let cm = chain.effective_mode();
                if cm != PresentMode::Unknown {
                    cm
                } else {
                    state.pid_mode_voter.effective_mode()
                }
            };
            out.push(PresentingPidInfo {
                pid,
                recent_frames,
                fps_hint,
                api: chain.api,
                present_mode: mode,
                allows_tearing: chain.allows_tearing || state.pid_allows_tearing,
                primary_swapchain: Some(chain_addr),
                last_ts_ns,
            });
        }

        out.sort_unstable_by(|a, b| {
            let a_hw = a.present_mode.is_hardware() || a.allows_tearing;
            let b_hw = b.present_mode.is_hardware() || b.allows_tearing;
            b_hw.cmp(&a_hw)
                .then_with(|| b.recent_frames.cmp(&a.recent_frames))
                .then_with(|| a.pid.cmp(&b.pid))
        });
        out
    }

    /// Return `Some(fg_pid)` if the resolved foreground PID is actively presenting 3D frames
    /// meeting `min_fps` and `min_frames` at `now_ns`.
    pub fn active_foreground_3d_pid(
        &self,
        fg_pid: u32,
        now_ns: u64,
        min_fps: f32,
        min_frames: usize,
    ) -> Option<u32> {
        if fg_pid == 0 {
            return None;
        }
        let state = self.pids.get(&fg_pid)?;
        let chain_addr = state.select_primary_immutable(now_ns)?;
        let chain = state.chains.get(&chain_addr)?;
        let upper_ns = now_ns.saturating_add(MAX_FUTURE_SKEW_NS);
        let active_cutoff = now_ns.saturating_sub(STALE_STREAM_TIMEOUT_NS);
        let last_valid_ns = chain.last_valid_ts_at_or_before(upper_ns)?;
        if last_valid_ns < active_cutoff {
            return None;
        }
        if (chain.sample_count as usize) < min_frames {
            return None;
        }
        let fps = compute_chain_fps_hint(chain, now_ns.saturating_sub(DISPLAY_FPS_WINDOW_NS), upper_ns);
        if fps >= min_fps {
            Some(fg_pid)
        } else {
            None
        }
    }

    /// Compute an [`FpsMetrics`] snapshot for `pid` at `now_ns`.
    ///
    /// Uses `1s` rolling window for display FPS (extending to 2 intervals on slow cadence),
    /// `10s` rolling window for 1% / 0.1% Low (excluding `>1s` pause gaps), and enforces
    /// [`MAX_FUTURE_SKEW_NS`] (50ms) against timestamps ahead of `now_ns`.
    pub fn snapshot(&mut self, pid: Option<u32>, now_ns: u64) -> FpsMetrics {
        let Some(target_pid) = pid else {
            return FpsMetrics::default();
        };
        let Some(state) = self.pids.get_mut(&target_pid) else {
            return FpsMetrics {
                target_pid: Some(target_pid),
                is_degraded: self.clock_degraded,
                ..FpsMetrics::default()
            };
        };

        state.prune_dead_chains(now_ns);
        let low_cutoff = now_ns.saturating_sub(LOW_WINDOW_NS);
        let upper_ns = now_ns.saturating_add(MAX_FUTURE_SKEW_NS);

        for chain in state.chains.values_mut() {
            chain.prune_before(low_cutoff);
        }

        let primary_addr = state
            .update_primary(now_ns)
            .or_else(|| state.fallback_chain_for_snapshot());

        let Some(chain_addr) = primary_addr else {
            return FpsMetrics {
                target_pid: Some(target_pid),
                is_degraded: self.clock_degraded,
                ..FpsMetrics::default()
            };
        };

        let low_reset_after_ns = state.low_reset_after_ns;
        let pid_mode = state.pid_mode_voter.effective_mode();
        let total_samples = state.total_sample_count();
        let Some(chain) = state.chains.get(&chain_addr) else {
            return FpsMetrics {
                target_pid: Some(target_pid),
                sample_count: total_samples,
                is_degraded: self.clock_degraded,
                ..FpsMetrics::default()
            };
        };

        let present_mode = {
            let cm = chain.effective_mode();
            if cm != PresentMode::Unknown {
                cm
            } else {
                pid_mode
            }
        };
        let render_api = chain.api;
        let sample_count = chain.sample_count;

        self.scratch_all_dts.clear();
        self.scratch_low_dts_ms.clear();

        let mut prev_ns: Option<u64> = None;
        let mut last_valid_ns: u64 = 0;
        let mut saw_future_skew = false;

        for stamp in &chain.stamps {
            if stamp.timestamp_ns > upper_ns {
                saw_future_skew = true;
                break;
            }
            if let Some(prev) = prev_ns {
                if stamp.timestamp_ns > prev {
                    let dt_ns = stamp.timestamp_ns - prev;
                    let dt_ms = dt_ns as f64 / NS_PER_MS;
                    if dt_ms >= MIN_VALID_DT_MS && dt_ns <= PAUSE_GAP_CUTOFF_NS {
                        self.scratch_all_dts.push((stamp.timestamp_ns, dt_ns, dt_ms));
                        if prev >= low_reset_after_ns {
                            self.scratch_low_dts_ms.push(dt_ms);
                        }
                    }
                }
            }
            prev_ns = Some(stamp.timestamp_ns);
            last_valid_ns = stamp.timestamp_ns;
        }

        let is_degraded = self.clock_degraded || saw_future_skew;
        let interval_count = self.scratch_all_dts.len();
        if interval_count == 0 {
            return FpsMetrics {
                target_pid: Some(target_pid),
                sample_count,
                is_degraded,
                render_api,
                present_mode,
                primary_swapchain: chain_addr,
                ..FpsMetrics::default()
            };
        }

        let history_start = interval_count.saturating_sub(FRAME_TIME_HISTORY_CAP);
        let frame_time_history_ms: Vec<f32> = self.scratch_all_dts[history_start..]
            .iter()
            .map(|&(_, _, dt_ms)| dt_ms as f32)
            .collect();

        if now_ns.saturating_sub(last_valid_ns) > STALE_STREAM_TIMEOUT_NS {
            return FpsMetrics {
                target_pid: Some(target_pid),
                frame_time_history_ms,
                sample_count,
                is_degraded,
                render_api,
                present_mode,
                primary_swapchain: chain_addr,
                ..FpsMetrics::default()
            };
        }

        // Display FPS window (1.0s anchored at the newest valid frame, extending to 2 intervals
        // when frames are spaced > 500ms apart).
        let display_cutoff = last_valid_ns.saturating_sub(DISPLAY_FPS_WINDOW_NS);
        let mut display_span_ns: u64 = 0;
        let mut display_sum_ms: f64 = 0.0;
        let mut display_count: usize = 0;
        for &(end_ts_ns, dt_ns, dt_ms) in self.scratch_all_dts.iter().rev() {
            if end_ts_ns >= display_cutoff || (display_count < 2 && dt_ns > SLOW_FRAME_EXTEND_THRESHOLD_NS)
            {
                display_span_ns = display_span_ns.saturating_add(dt_ns);
                display_sum_ms += dt_ms;
                display_count += 1;
            } else {
                break;
            }
        }

        let (fps, frame_time_ms) = if display_count > 0 && display_span_ns >= MIN_SPAN_NS && display_sum_ms > 0.0
        {
            let avg_ft_ms = display_sum_ms / display_count as f64;
            ((1000.0 / avg_ft_ms) as f32, avg_ft_ms as f32)
        } else {
            (0.0, 0.0)
        };

        let (fps_1_low, fps_01_low) = compute_lows_from_intervals(&mut self.scratch_low_dts_ms);

        FpsMetrics {
            target_pid: Some(target_pid),
            fps,
            frame_time_ms,
            fps_1_low,
            fps_01_low,
            frame_time_history_ms,
            sample_count,
            is_degraded,
            render_api,
            mouse_polling_hz: None,
            present_mode,
            primary_swapchain: chain_addr,
        }
    }
}

fn compute_chain_fps_hint(chain: &SwapChainStream, cutoff_ns: u64, upper_ns: u64) -> f32 {
    let mut prev_ns: Option<u64> = None;
    let mut sum_ms = 0.0f64;
    let mut span_ns = 0u64;
    let mut count = 0usize;

    for stamp in &chain.stamps {
        if stamp.timestamp_ns > upper_ns {
            break;
        }
        if stamp.timestamp_ns < cutoff_ns {
            continue;
        }
        if let Some(prev) = prev_ns {
            if stamp.timestamp_ns > prev {
                let dt_ns = stamp.timestamp_ns - prev;
                let dt_ms = dt_ns as f64 / NS_PER_MS;
                if dt_ms >= MIN_VALID_DT_MS && dt_ns <= PAUSE_GAP_CUTOFF_NS {
                    sum_ms += dt_ms;
                    span_ns = span_ns.saturating_add(dt_ns);
                    count += 1;
                }
            }
        }
        prev_ns = Some(stamp.timestamp_ns);
    }

    if count == 0 || span_ns == 0 || sum_ms <= 0.0 {
        return 0.0;
    }
    (1000.0 / (sum_ms / count as f64)) as f32
}

/// CapFrameX R-8 quantile estimator on an ascending-sorted slice (`tau` in `[0.0, 1.0]`).
pub fn quantile_r8(sorted_asc: &[f64], tau: f64) -> Option<f64> {
    let n = sorted_asc.len();
    if n == 0 || !(0.0..=1.0).contains(&tau) || !tau.is_finite() {
        return None;
    }
    let h = (n as f64 + 1.0 / 3.0) * tau + 1.0 / 3.0;
    let hf = h.floor() as usize;
    if hf == 0 || tau == 0.0 {
        return sorted_asc.first().copied();
    }
    if hf >= n || tau == 1.0 {
        return sorted_asc.last().copied();
    }
    let a = sorted_asc[hf - 1];
    let b = sorted_asc[hf];
    Some(a + (h - hf as f64) * (b - a))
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

/// Upper bound on raw frame-time samples retained inside a single [`BenchmarkCapture`] run.
pub const BENCHMARK_SAMPLE_CAP: usize = 200_000;

/// Frame duration threshold (ms) above which a frame counts as a stutter (`> 33.34ms`, `< 30 FPS`).
pub const BENCHMARK_STUTTER_THRESHOLD_MS: f32 = 33.34;

const HIST_BUCKET_UNDER_8_3_MS: f32 = 8.3;
const HIST_BUCKET_UNDER_16_7_MS: f32 = 16.7;

/// Bucket valid positive finite frame durations (ms) into the 4-bin [`FrameTimeHistogram`]:
/// `< 8.3ms`, `[8.3, 16.7)ms`, `[16.7, 33.34]ms`, and `> 33.34ms`.
pub fn compute_frametime_histogram(frame_times_ms: &[f32]) -> FrameTimeHistogram {
    let mut hist = FrameTimeHistogram::default();
    for &dt in frame_times_ms {
        if !dt.is_finite() || dt <= 0.0 {
            continue;
        }
        if dt < HIST_BUCKET_UNDER_8_3_MS {
            hist.under_8_3_ms = hist.under_8_3_ms.saturating_add(1);
        } else if dt < HIST_BUCKET_UNDER_16_7_MS {
            hist.ms_8_3_to_16_7 = hist.ms_8_3_to_16_7.saturating_add(1);
        } else if dt <= BENCHMARK_STUTTER_THRESHOLD_MS {
            hist.ms_16_7_to_33_3 = hist.ms_16_7_to_33_3.saturating_add(1);
        } else {
            hist.over_33_3_ms = hist.over_33_3_ms.saturating_add(1);
        }
    }
    hist
}

/// Pure, bounded-memory benchmark capture state machine driven by caller-supplied `Instant`.
#[derive(Debug, Clone)]
pub struct BenchmarkCapture {
    exe_name: String,
    started_at: Instant,
    duration_limit: Option<Duration>,
    frame_times_ms: Vec<f32>,
    active: bool,
    last_result: Option<BenchmarkResult>,
}

impl BenchmarkCapture {
    /// Start capturing frame times for `exe_name`.
    ///
    /// Passing `duration_secs == None` or `Some(0)` configures manual stop mode (`is_expired`
    /// always returns `false`).
    pub fn start(exe_name: impl Into<String>, duration_secs: Option<u32>, now: Instant) -> Self {
        let duration_limit = duration_secs
            .filter(|&secs| secs > 0)
            .map(|secs| Duration::from_secs(u64::from(secs)));
        Self {
            exe_name: exe_name.into(),
            started_at: now,
            duration_limit,
            frame_times_ms: Vec::new(),
            active: true,
            last_result: None,
        }
    }

    /// Append valid positive finite frame durations (ms) up to [`BENCHMARK_SAMPLE_CAP`].
    pub fn push_frame_times_ms(&mut self, dts_ms: &[f32]) {
        if !self.active {
            return;
        }
        for &dt in dts_ms {
            if self.frame_times_ms.len() >= BENCHMARK_SAMPLE_CAP {
                break;
            }
            if dt.is_finite() && dt > 0.0 {
                self.frame_times_ms.push(dt);
            }
        }
    }

    /// Return `true` while capture is active and has not yet been finished.
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Return `true` when capture is active and its configured duration limit has elapsed.
    pub fn is_expired(&self, now: Instant) -> bool {
        self.active
            && self
                .duration_limit
                .is_some_and(|limit| now.saturating_duration_since(self.started_at) >= limit)
    }

    /// Produce a [`BenchmarkStatus`] snapshot at `now`.
    pub fn status(&self, now: Instant) -> BenchmarkStatus {
        if !self.active {
            let last_count = self.last_result.as_ref().map_or(0, |r| r.sample_count);
            let last_dur = self.last_result.as_ref().map_or(0.0, |r| r.duration_secs);
            return BenchmarkStatus {
                active: false,
                target_exe: None,
                elapsed_secs: last_dur,
                remaining_secs: None,
                frame_count: last_count,
                last_result: self.last_result.clone(),
            };
        }
        let elapsed = now.saturating_duration_since(self.started_at);
        let remaining_secs = self
            .duration_limit
            .map(|limit| limit.saturating_sub(elapsed).as_secs_f32());
        BenchmarkStatus {
            active: true,
            target_exe: Some(self.exe_name.clone()),
            elapsed_secs: elapsed.as_secs_f32(),
            remaining_secs,
            frame_count: self.frame_times_ms.len() as u64,
            last_result: self.last_result.clone(),
        }
    }

    /// Stop capture, compute exact summary metrics and 4-bucket histogram, record `last_result`,
    /// and return it. Calling `finish` again after completion returns the stored result.
    pub fn finish(&mut self, now: Instant) -> BenchmarkResult {
        if !self.active {
            return self.last_result.clone().unwrap_or_default();
        }
        self.active = false;

        let duration_secs = now.saturating_duration_since(self.started_at).as_secs_f32();
        let sample_count = self.frame_times_ms.len() as u64;
        let histogram = compute_frametime_histogram(&self.frame_times_ms);

        let (avg_fps, fps_1_low, fps_01_low, p95_ft_ms, p99_ft_ms, stutter_pct) =
            if sample_count == 0 {
                (0.0, 0.0, 0.0, 0.0, 0.0, 0.0)
            } else {
                let mut sum_ms = 0.0f64;
                let mut dts_f64 = Vec::with_capacity(self.frame_times_ms.len());
                for &dt in &self.frame_times_ms {
                    let v = dt as f64;
                    sum_ms += v;
                    dts_f64.push(v);
                }
                let avg_fps = if sum_ms > 0.0 {
                    (1000.0 * sample_count as f64 / sum_ms) as f32
                } else {
                    0.0
                };
                let (fps_1_low, fps_01_low) = compute_lows_from_intervals(&mut dts_f64);
                // `compute_lows_from_intervals` sorts descending; reverse for ascending R-8 quantiles.
                dts_f64.reverse();
                let p95_ft_ms = quantile_r8(&dts_f64, 0.95).unwrap_or(0.0) as f32;
                let p99_ft_ms = quantile_r8(&dts_f64, 0.99).unwrap_or(0.0) as f32;
                let stutter_pct = (histogram.over_33_3_ms as f64 * 100.0 / sample_count as f64) as f32;
                (avg_fps, fps_1_low, fps_01_low, p95_ft_ms, p99_ft_ms, stutter_pct)
            };

        self.frame_times_ms.clear();
        let result = BenchmarkResult {
            exe_name: self.exe_name.clone(),
            duration_secs,
            sample_count,
            avg_fps,
            fps_1_low,
            fps_01_low,
            p95_ft_ms,
            p99_ft_ms,
            stutter_pct,
            histogram,
            finished_unix_ms: Utc::now().timestamp_millis(),
        };
        self.last_result = Some(result.clone());
        result
    }
}
