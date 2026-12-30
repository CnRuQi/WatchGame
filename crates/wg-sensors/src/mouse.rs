use std::collections::VecDeque;
use std::time::{Duration, Instant};

const DEFAULT_WINDOW: Duration = Duration::from_secs(1);
const MAX_STORED_EVENTS: usize = 16_384;

/// Passive mouse polling-rate tracker fed by `WM_INPUT` arrival timestamps.
///
/// Uses a 1-second sliding window with zero USB/HID polling and zero kernel handles.
#[derive(Debug)]
pub struct MouseRateTracker {
    window: Duration,
    events: VecDeque<Instant>,
    seen_any: bool,
}

impl Default for MouseRateTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl MouseRateTracker {
    pub fn new() -> Self {
        Self::with_window(DEFAULT_WINDOW)
    }

    pub fn with_window(window: Duration) -> Self {
        let safe_window = if window.is_zero() {
            DEFAULT_WINDOW
        } else {
            window
        };
        Self {
            window: safe_window,
            events: VecDeque::with_capacity(1024),
            seen_any: false,
        }
    }

    /// Record a `WM_INPUT` event arriving right now.
    pub fn record_now(&mut self) {
        self.record_at(Instant::now());
    }

    /// Record a `WM_INPUT` event arriving at `timestamp`.
    pub fn record_at(&mut self, timestamp: Instant) {
        self.seen_any = true;
        if self.events.len() >= MAX_STORED_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(timestamp);
        self.evict_expired(timestamp);
    }

    /// Return the estimated polling rate (Hz) inside the trailing window ending at `now`.
    pub fn polling_hz_at(&mut self, now: Instant) -> u32 {
        self.evict_expired(now);
        if self.events.is_empty() {
            return 0;
        }
        let secs = self.window.as_secs_f64();
        if secs <= 0.0 {
            return 0;
        }
        (self.events.len() as f64 / secs).round() as u32
    }

    /// Return the current polling rate (Hz) as of `Instant::now()`.
    pub fn polling_hz(&mut self) -> u32 {
        self.polling_hz_at(Instant::now())
    }

    /// Return `Some(hz)` only if the tracker has received events and at least one is in-window.
    pub fn polling_hz_if_active(&mut self, now: Instant) -> Option<u32> {
        if !self.seen_any {
            return None;
        }
        let hz = self.polling_hz_at(now);
        (hz > 0).then_some(hz)
    }

    pub fn has_received_events(&self) -> bool {
        self.seen_any
    }

    pub fn clear(&mut self) {
        self.events.clear();
        self.seen_any = false;
    }

    fn evict_expired(&mut self, now: Instant) {
        let Some(cutoff) = now.checked_sub(self.window) else {
            return;
        };
        while let Some(&front) = self.events.front() {
            if front <= cutoff {
                self.events.pop_front();
            } else {
                break;
            }
        }
    }
}
