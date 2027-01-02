use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::time::{Duration, Instant};

use wg_core::model::{MetricsSnapshot, NetworkMetrics, PowerMode};
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;

use crate::engine::MetricSource;

const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
const IF_TYPE_TUNNEL: u32 = 131;

/// Raw octet counters sampled for one network interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawNetCounters {
    pub luid: u64,
    pub adapter_name: String,
    pub in_octets: u64,
    pub out_octets: u64,
    pub is_virtual: bool,
}

/// RAII guard calling `FreeMibTable` on drop.
struct MibIfTableGuard(*mut MIB_IF_TABLE2);

impl Drop for MibIfTableGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: pointer was allocated by `GetIfTable2` and freed exactly once here.
            unsafe { FreeMibTable(self.0 as *const c_void) };
            self.0 = ptr::null_mut();
        }
    }
}

fn utf16_z_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end]).trim().to_string()
}

/// Determine whether a network interface should be excluded (loopback, tunnel, filter, virtual).
pub fn is_virtual_or_ignored_interface(
    alias: &str,
    description: &str,
    if_type: u32,
    oper_status_up: bool,
    is_hardware: bool,
    is_filter: bool,
) -> bool {
    if !oper_status_up {
        return true;
    }
    if if_type == IF_TYPE_SOFTWARE_LOOPBACK || if_type == IF_TYPE_TUNNEL {
        return true;
    }
    if is_filter || !is_hardware {
        return true;
    }

    let combined = format!("{} {}", alias.to_ascii_lowercase(), description.to_ascii_lowercase());
    const IGNORED_KEYWORDS: &[&str] = &[
        "loopback",
        "virtual",
        "hyper-v",
        "vmware",
        "vbox",
        "virtualbox",
        "tap-windows",
        "wintun",
        "teredo",
        "isatap",
        "miniport",
        "npcap",
        "qos packet scheduler",
        "lightweight filter",
        "bluetooth device (personal area",
        "gameviewer",
        "mumu",
        "zako",
        "parsec",
    ];
    IGNORED_KEYWORDS.iter().any(|kw| combined.contains(kw))
}

/// Pure delta computation turning cumulative interface octet counters into KB/s rates.
pub fn compute_net_rates(
    prev: &HashMap<u64, RawNetCounters>,
    curr: &[RawNetCounters],
    elapsed_secs: f64,
) -> Vec<NetworkMetrics> {
    let valid_elapsed = elapsed_secs.is_finite() && elapsed_secs > 0.001;
    let mut out = Vec::with_capacity(curr.len());
    for entry in curr {
        let (download_kb_s, upload_kb_s) = match prev.get(&entry.luid) {
            Some(old) if valid_elapsed => {
                let rx_bytes = entry.in_octets.saturating_sub(old.in_octets);
                let tx_bytes = entry.out_octets.saturating_sub(old.out_octets);
                let down = (rx_bytes as f64 / 1024.0 / elapsed_secs) as f32;
                let up = (tx_bytes as f64 / 1024.0 / elapsed_secs) as f32;
                (down.max(0.0), up.max(0.0))
            }
            _ => (0.0, 0.0),
        };
        out.push(NetworkMetrics {
            adapter_name: entry.adapter_name.clone(),
            download_kb_s,
            upload_kb_s,
            is_virtual: entry.is_virtual,
        });
    }
    out.sort_by(|a, b| {
        (b.download_kb_s + b.upload_kb_s)
            .total_cmp(&(a.download_kb_s + a.upload_kb_s))
            .then_with(|| a.adapter_name.cmp(&b.adapter_name))
    });
    out
}

/// Network throughput collector backed by `GetIfTable2` with RAII `FreeMibTable`.
#[derive(Debug)]
pub struct NetworkCollector {
    prev_counters: HashMap<u64, RawNetCounters>,
    prev_instant: Option<Instant>,
    idle_sleep_enabled: bool,
}

impl Default for NetworkCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl NetworkCollector {
    pub fn new() -> Self {
        Self {
            prev_counters: HashMap::new(),
            prev_instant: None,
            idle_sleep_enabled: true,
        }
    }

    pub fn sample(&mut self, now: Instant) -> Vec<NetworkMetrics> {
        let curr = match query_raw_interfaces() {
            Ok(rows) => rows,
            Err(_) => return Vec::new(),
        };

        let elapsed = self
            .prev_instant
            .map(|t| now.saturating_duration_since(t).as_secs_f64())
            .unwrap_or(0.0);
        let rates = compute_net_rates(&self.prev_counters, &curr, elapsed);

        self.prev_counters.clear();
        for row in curr {
            self.prev_counters.insert(row.luid, row);
        }
        self.prev_instant = Some(now);
        rates
    }
}

fn query_raw_interfaces() -> Result<Vec<RawNetCounters>, windows::core::Error> {
    let mut table_ptr: *mut MIB_IF_TABLE2 = ptr::null_mut();
    // SAFETY: GetIfTable2 writes a heap-allocated table pointer freed by MibIfTableGuard.
    unsafe { GetIfTable2(&mut table_ptr) }.ok()?;
    let guard = MibIfTableGuard(table_ptr);
    if guard.0.is_null() {
        return Ok(Vec::new());
    }

    // SAFETY: table pointer is valid and non-null until `guard` drops.
    let table = unsafe { &*guard.0 };
    let count = table.NumEntries as usize;
    let rows = unsafe { std::slice::from_raw_parts(table.Table.as_ptr(), count) };

    let mut result = Vec::with_capacity(count.min(16));
    for row in rows {
        let alias = utf16_z_to_string(&row.Alias);
        let desc = utf16_z_to_string(&row.Description);
        let flags = row.InterfaceAndOperStatusFlags._bitfield;
        // MIB_IF_ROW2 flags bit 0 = HardwareInterface, bit 1 = FilterInterface.
        let is_hardware = (flags & 0x01) != 0;
        let is_filter = (flags & 0x02) != 0;
        let oper_up = row.OperStatus == IfOperStatusUp;

        if is_virtual_or_ignored_interface(
            &alias,
            &desc,
            row.Type,
            oper_up,
            is_hardware,
            is_filter,
        ) {
            continue;
        }

        let adapter_name = if !alias.is_empty() {
            alias
        } else if !desc.is_empty() {
            desc
        } else {
            format!("Interface {}", row.InterfaceIndex)
        };

        // SAFETY: accessing the `Value` field of `NET_LUID_LH` union (plain u64).
        let luid = unsafe { row.InterfaceLuid.Value };
        result.push(RawNetCounters {
            luid,
            adapter_name,
            in_octets: row.InOctets,
            out_octets: row.OutOctets,
            is_virtual: false,
        });
    }
    Ok(result)
}

impl MetricSource for NetworkCollector {
    fn name(&self) -> &'static str {
        "network"
    }

    fn min_interval(&self, mode: PowerMode) -> Option<Duration> {
        match mode {
            PowerMode::DesktopVisible => Some(Duration::ZERO),
            PowerMode::InGameOverlay => Some(Duration::from_secs(2)),
            PowerMode::TrayIdle => {
                if self.idle_sleep_enabled {
                    None
                } else {
                    Some(Duration::from_secs(2))
                }
            }
        }
    }

    fn refresh(&mut self, now: Instant, _mode: PowerMode, snapshot: &mut MetricsSnapshot) {
        snapshot.network = self.sample(now);
    }

    fn update_intervals(&mut self, _slow_interval: Duration, idle_sleep_enabled: bool) {
        self.idle_sleep_enabled = idle_sleep_enabled;
    }
}
