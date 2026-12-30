use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::time::{Duration, Instant};

use libloading::Library;
use wg_core::model::{CpuMetrics, MetricsSnapshot, PowerMode};
use windows::core::PCWSTR;
use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ,
    REG_VALUE_TYPE,
};
use windows::Win32::System::SystemInformation::{
    GetLogicalProcessorInformationEx, RelationProcessorCore,
    SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
};
use windows::Win32::System::Threading::GetActiveProcessorCount;

use crate::engine::MetricSource;

const SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION_CLASS: u32 = 8;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;
const POWER_INFO_PROCESSOR_INFORMATION: u32 = 11;
const STATUS_BUFFER_TOO_SMALL: i32 = 0xC000_0023u32 as i32;

const CPU_TEMP_UNAVAILABLE_SOURCE: &str = "unavailable (no sensor driver)";

type NtQuerySystemInformationFn =
    unsafe extern "system" fn(u32, *mut c_void, u32, *mut u32) -> i32;
type CallNtPowerInformationFn =
    unsafe extern "system" fn(u32, *const c_void, u32, *mut c_void, u32) -> i32;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SystemProcessorPerformanceInformation {
    pub idle_time: i64,
    pub kernel_time: i64,
    pub user_time: i64,
    pub dpc_time: i64,
    pub interrupt_time: i64,
    pub interrupt_count: u32,
    pub _pad: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ProcessorPowerInformation {
    pub number: u32,
    pub max_mhz: u32,
    pub current_mhz: u32,
    pub mhz_limit: u32,
    pub max_idle_state: u32,
    pub current_idle_state: u32,
}

/// Minimal CPU time counter snapshot for one logical processor (100ns units).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CpuTimeSample {
    pub idle_time: i64,
    pub kernel_time: i64,
    pub user_time: i64,
}

/// Pure representation of one physical core parsed from `RelationProcessorCore`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhysicalCoreInfo {
    pub efficiency_class: u8,
    pub logical_indices: Vec<usize>,
}

/// Derived hybrid/homogeneous CPU topology.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuTopology {
    pub p_core_count: usize,
    pub e_core_count: usize,
    pub logical_count: usize,
    pub per_core_is_p_core: Vec<bool>,
    pub has_hybrid: bool,
}

/// RAII guard for Win32 registry `HKEY`.
struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            // SAFETY: key was opened by `RegOpenKeyExW` and closed once here.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

struct NtDllHandle {
    _lib: Library,
    query_sys_info: NtQuerySystemInformationFn,
}

impl NtDllHandle {
    fn load() -> Option<Self> {
        // SAFETY: loading standard Windows system DLL `ntdll.dll`.
        let lib = unsafe { Library::new("ntdll.dll") }.ok()?;
        let sym = unsafe {
            lib.get::<NtQuerySystemInformationFn>(b"NtQuerySystemInformation\0")
        }
        .ok()?;
        let query_sys_info = *sym;
        Some(Self {
            _lib: lib,
            query_sys_info,
        })
    }
}

struct PowrProfHandle {
    _lib: Library,
    call_nt_power_info: CallNtPowerInformationFn,
}

impl PowrProfHandle {
    fn load() -> Option<Self> {
        // SAFETY: loading standard Windows system DLL `powrprof.dll`.
        let lib = unsafe { Library::new("powrprof.dll") }.ok()?;
        let sym = unsafe {
            lib.get::<CallNtPowerInformationFn>(b"CallNtPowerInformation\0")
        }
        .ok()?;
        let call_nt_power_info = *sym;
        Some(Self {
            _lib: lib,
            call_nt_power_info,
        })
    }
}

/// Pure function splitting physical/logical cores into P-cores and E-cores by `EfficiencyClass`.
///
/// Higher `EfficiencyClass` always denotes higher-performance (P) cores on Windows.
/// Homogeneous CPUs (single distinct efficiency class) report all cores as P-cores with
/// `e_core_count = 0` and `has_hybrid = false`.
pub fn parse_pe_topology(cores: &[PhysicalCoreInfo], total_logical: usize) -> CpuTopology {
    if cores.is_empty() {
        let count = total_logical.max(1);
        return CpuTopology {
            p_core_count: count,
            e_core_count: 0,
            logical_count: count,
            per_core_is_p_core: vec![true; count],
            has_hybrid: false,
        };
    }

    let max_idx = cores
        .iter()
        .flat_map(|c| c.logical_indices.iter().copied())
        .max()
        .map(|m| m + 1)
        .unwrap_or(0);
    let logical_count = total_logical.max(max_idx).max(1);

    let min_class = cores.iter().map(|c| c.efficiency_class).min().unwrap_or(0);
    let max_class = cores.iter().map(|c| c.efficiency_class).max().unwrap_or(0);
    let has_hybrid = max_class > min_class;

    let mut p_core_count = 0usize;
    let mut e_core_count = 0usize;
    let mut per_core_is_p_core = vec![true; logical_count];

    for core in cores {
        let is_p = !has_hybrid || core.efficiency_class == max_class;
        if is_p {
            p_core_count += 1;
        } else {
            e_core_count += 1;
        }
        for &idx in &core.logical_indices {
            if idx < per_core_is_p_core.len() {
                per_core_is_p_core[idx] = is_p;
            }
        }
    }

    CpuTopology {
        p_core_count,
        e_core_count,
        logical_count,
        per_core_is_p_core,
        has_hybrid,
    }
}

/// Compute total and per-logical-core CPU usage percentages from two cumulative snapshots.
///
/// Note: on Windows `kernel_time` already includes `idle_time`, so total time is
/// `d_kernel + d_user` and busy time is `total - d_idle`.
pub fn compute_cpu_usage_deltas(
    prev: &[CpuTimeSample],
    curr: &[CpuTimeSample],
) -> (f32, Vec<f32>) {
    let n = prev.len().min(curr.len());
    if n == 0 {
        return (0.0, vec![0.0; curr.len()]);
    }

    let mut per_core = Vec::with_capacity(curr.len());
    let mut sum_busy: u128 = 0;
    let mut sum_total: u128 = 0;

    for i in 0..n {
        let d_idle = curr[i].idle_time.saturating_sub(prev[i].idle_time).max(0) as u64;
        let d_kernel = curr[i].kernel_time.saturating_sub(prev[i].kernel_time).max(0) as u64;
        let d_user = curr[i].user_time.saturating_sub(prev[i].user_time).max(0) as u64;

        let total = d_kernel.saturating_add(d_user);
        let busy = total.saturating_sub(d_idle);
        let pct = if total == 0 {
            0.0
        } else {
            ((busy as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
        };
        per_core.push(pct);
        sum_busy = sum_busy.saturating_add(busy as u128);
        sum_total = sum_total.saturating_add(total as u128);
    }

    while per_core.len() < curr.len() {
        per_core.push(0.0);
    }

    let total_pct = if sum_total == 0 {
        0.0
    } else {
        ((sum_busy as f64 / sum_total as f64) * 100.0).clamp(0.0, 100.0) as f32
    };
    (total_pct, per_core)
}

/// Aggregate per-logical-core values (usage or clock MHz) into `(P-core avg, E-core avg)`.
pub fn aggregate_core_metrics(
    values: &[f32],
    per_core_is_p_core: &[bool],
    has_hybrid: bool,
) -> (Option<f32>, Option<f32>) {
    if values.is_empty() {
        return (None, None);
    }
    let mut p_sum = 0.0f64;
    let mut p_cnt = 0usize;
    let mut e_sum = 0.0f64;
    let mut e_cnt = 0usize;

    for (i, &val) in values.iter().enumerate() {
        let is_p = per_core_is_p_core.get(i).copied().unwrap_or(true);
        if is_p || !has_hybrid {
            p_sum += val as f64;
            p_cnt += 1;
        } else {
            e_sum += val as f64;
            e_cnt += 1;
        }
    }

    let p_avg = (p_cnt > 0).then(|| (p_sum / p_cnt as f64) as f32);
    let e_avg = (has_hybrid && e_cnt > 0).then(|| (e_sum / e_cnt as f64) as f32);
    (p_avg, e_avg)
}

/// Read the CPU marketing name once from `HKLM\HARDWARE\DESCRIPTION\System\CentralProcessor\0`.
pub fn read_cpu_model_name() -> String {
    let subkey: Vec<u16> = r"HARDWARE\DESCRIPTION\System\CentralProcessor\0"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let value_name: Vec<u16> = "ProcessorNameString"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let mut raw_key = HKEY::default();
    let open_res = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_READ,
            &mut raw_key,
        )
    };
    if open_res.is_err() {
        return "Unknown CPU".to_string();
    }
    let _guard = RegKeyGuard(raw_key);

    let mut value_type = REG_VALUE_TYPE::default();
    let mut buf_bytes: u32 = 0;
    let query_len = unsafe {
        RegQueryValueExW(
            raw_key,
            PCWSTR(value_name.as_ptr()),
            None,
            Some(&mut value_type),
            None,
            Some(&mut buf_bytes),
        )
    };
    if query_len.is_err() || buf_bytes == 0 || value_type != REG_SZ {
        return "Unknown CPU".to_string();
    }

    let mut buf = vec![0u8; buf_bytes as usize];
    let query_val = unsafe {
        RegQueryValueExW(
            raw_key,
            PCWSTR(value_name.as_ptr()),
            None,
            Some(&mut value_type),
            Some(buf.as_mut_ptr()),
            Some(&mut buf_bytes),
        )
    };
    if query_val.is_err() {
        return "Unknown CPU".to_string();
    }

    let u16_count = (buf_bytes as usize) / 2;
    let wide: Vec<u16> = (0..u16_count)
        .map(|i| u16::from_le_bytes([buf[i * 2], buf[i * 2 + 1]]))
        .collect();
    let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    let name = String::from_utf16_lossy(&wide[..end]).trim().to_string();
    if name.is_empty() {
        "Unknown CPU".to_string()
    } else {
        name
    }
}

fn query_physical_cores() -> Vec<PhysicalCoreInfo> {
    let mut required_bytes: u32 = 0;
    let first = unsafe {
        GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut required_bytes)
    };
    if first.is_ok() || required_bytes == 0 {
        return Vec::new();
    }
    if windows::core::Error::from_win32().code() != ERROR_INSUFFICIENT_BUFFER.to_hresult() {
        // Still try if Windows populated required_bytes cleanly.
        if required_bytes < size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>() as u32 {
            return Vec::new();
        }
    }

    let mut buf = vec![0u8; required_bytes as usize];
    let second = unsafe {
        GetLogicalProcessorInformationEx(
            RelationProcessorCore,
            Some(buf.as_mut_ptr() as *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX),
            &mut required_bytes,
        )
    };
    if second.is_err() {
        return Vec::new();
    }

    let total_bytes = (required_bytes as usize).min(buf.len());
    let mut group_offsets: Vec<usize> = Vec::new();
    let mut offset = 0usize;
    let mut cores = Vec::new();

    while offset + size_of::<u32>() * 2 <= total_bytes {
        let ptr = unsafe { buf.as_ptr().add(offset) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX };
        // SAFETY: buffer size checked above; use read_unaligned in case a record is not 8-byte aligned.
        let entry = unsafe { ptr::read_unaligned(ptr) };
        let rec_size = entry.Size as usize;
        if rec_size < 16 || offset + rec_size > total_bytes {
            break;
        }

        if entry.Relationship == RelationProcessorCore {
            let proc_rel = unsafe { entry.Anonymous.Processor };
            let efficiency_class = proc_rel.EfficiencyClass;
            let group_count = proc_rel.GroupCount as usize;
            let group_mask_base = unsafe {
                let proc_ptr = ptr::addr_of!((*ptr).Anonymous.Processor);
                ptr::addr_of!((*proc_ptr).GroupMask) as *const windows::Win32::System::SystemInformation::GROUP_AFFINITY
            };

            let mut logical_indices = Vec::new();
            for g in 0..group_count {
                let affinity_end = (group_mask_base as usize)
                    .saturating_sub(buf.as_ptr() as usize)
                    .saturating_add((g + 1) * size_of::<windows::Win32::System::SystemInformation::GROUP_AFFINITY>());
                if affinity_end > offset + rec_size {
                    break;
                }
                let affinity = unsafe { ptr::read_unaligned(group_mask_base.add(g)) };
                let group = affinity.Group as usize;
                let base_idx = group_base_offset(group, &mut group_offsets);
                let mut mask = affinity.Mask;
                while mask != 0 {
                    let bit = mask.trailing_zeros() as usize;
                    logical_indices.push(base_idx + bit);
                    mask &= mask - 1;
                }
            }

            cores.push(PhysicalCoreInfo {
                efficiency_class,
                logical_indices,
            });
        }

        offset += rec_size;
    }

    cores
}

fn group_base_offset(group: usize, cache: &mut Vec<usize>) -> usize {
    if group == 0 {
        return 0;
    }
    while cache.len() <= group {
        let g = cache.len();
        let prev_total = if g == 0 {
            0
        } else {
            let prev_count = unsafe { GetActiveProcessorCount((g - 1) as u16) } as usize;
            cache[g - 1].saturating_add(prev_count)
        };
        cache.push(prev_total);
    }
    cache[group]
}

/// Zero-handle CPU collector combining:
/// - `HKLM\...\CentralProcessor\0\ProcessorNameString` (cached once)
/// - `GetLogicalProcessorInformationEx(RelationProcessorCore)` (P/E core split)
/// - dynamic `ntdll.dll!NtQuerySystemInformation(8)` (total + per-core usage)
/// - dynamic `powrprof.dll!CallNtPowerInformation(11)` (per-core clock MHz)
/// - honest `temp_c: None` when no safe sensor driver is present.
pub struct CpuCollector {
    model_name: String,
    topology: CpuTopology,
    ntdll: Option<NtDllHandle>,
    powrprof: Option<PowrProfHandle>,
    perf_buf: Vec<SystemProcessorPerformanceInformation>,
    power_buf: Vec<ProcessorPowerInformation>,
    prev_samples: Vec<CpuTimeSample>,
    curr_samples: Vec<CpuTimeSample>,
}

impl CpuCollector {
    pub fn new() -> Self {
        let model_name = read_cpu_model_name();
        let detected_logical = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        let cores = query_physical_cores();
        let topology = parse_pe_topology(&cores, detected_logical);
        let logical = topology.logical_count.max(1);

        let mut collector = Self {
            model_name,
            topology,
            ntdll: NtDllHandle::load(),
            powrprof: PowrProfHandle::load(),
            perf_buf: vec![SystemProcessorPerformanceInformation::default(); logical],
            power_buf: vec![ProcessorPowerInformation::default(); logical],
            prev_samples: Vec::with_capacity(logical),
            curr_samples: Vec::with_capacity(logical),
        };
        // Prime initial cumulative counter baseline so the first caller poll after a brief pause
        // already reflects real CPU utilization.
        if let Some(samples) = collector.query_perf_counters() {
            collector.prev_samples = samples;
        }
        collector
    }

    pub fn topology(&self) -> &CpuTopology {
        &self.topology
    }

    pub fn model_name(&self) -> &str {
        &self.model_name
    }

    pub fn sample(&mut self) -> CpuMetrics {
        let (total_usage_pct, per_core_usage_pct) = match self.query_perf_counters() {
            Some(curr) => {
                let res = if self.prev_samples.is_empty() {
                    (0.0, vec![0.0; curr.len()])
                } else {
                    compute_cpu_usage_deltas(&self.prev_samples, &curr)
                };
                self.prev_samples = curr;
                res
            }
            None => (0.0, vec![0.0; self.topology.logical_count]),
        };

        let per_core_clock_mhz = self.query_clocks_mhz();
        let nonzero_clocks: Vec<f32> = per_core_clock_mhz
            .iter()
            .copied()
            .filter(|&c| c > 0.0)
            .collect();
        let avg_clock_mhz = if nonzero_clocks.is_empty() {
            0.0
        } else {
            (nonzero_clocks.iter().map(|&c| c as f64).sum::<f64>() / nonzero_clocks.len() as f64)
                as f32
        };

        let (p_core_usage_pct, e_core_usage_pct) = aggregate_core_metrics(
            &per_core_usage_pct,
            &self.topology.per_core_is_p_core,
            self.topology.has_hybrid,
        );
        let (p_core_clock_mhz, e_core_clock_mhz) = aggregate_clock_metrics(
            &per_core_clock_mhz,
            &self.topology.per_core_is_p_core,
            self.topology.has_hybrid,
        );

        let core_len = per_core_usage_pct
            .len()
            .max(self.topology.per_core_is_p_core.len());
        let mut per_core_is_p_core = self.topology.per_core_is_p_core.clone();
        per_core_is_p_core.resize(core_len, true);

        CpuMetrics {
            model_name: self.model_name.clone(),
            total_usage_pct,
            p_core_usage_pct,
            e_core_usage_pct,
            p_core_count: self.topology.p_core_count,
            e_core_count: self.topology.e_core_count,
            per_core_usage_pct,
            per_core_is_p_core,
            avg_clock_mhz,
            p_core_clock_mhz,
            e_core_clock_mhz,
            per_core_clock_mhz,
            temp_c: None,
            power_w: None,
            temp_source: CPU_TEMP_UNAVAILABLE_SOURCE.to_string(),
        }
    }

    fn query_perf_counters(&mut self) -> Option<Vec<CpuTimeSample>> {
        let nt = self.ntdll.as_ref()?;
        loop {
            let buf_bytes = (self.perf_buf.len() * size_of::<SystemProcessorPerformanceInformation>()) as u32;
            let mut return_len: u32 = 0;
            let status = unsafe {
                (nt.query_sys_info)(
                    SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION_CLASS,
                    self.perf_buf.as_mut_ptr() as *mut c_void,
                    buf_bytes,
                    &mut return_len,
                )
            };
            if status == STATUS_INFO_LENGTH_MISMATCH {
                let needed = (return_len as usize)
                    .div_ceil(size_of::<SystemProcessorPerformanceInformation>())
                    .max(self.perf_buf.len() * 2);
                if needed > 1024 {
                    return None;
                }
                self.perf_buf
                    .resize(needed, SystemProcessorPerformanceInformation::default());
                continue;
            }
            if status < 0 {
                return None;
            }
            let count = (return_len as usize / size_of::<SystemProcessorPerformanceInformation>())
                .min(self.perf_buf.len());
            self.curr_samples.clear();
            self.curr_samples.reserve(count);
            for item in &self.perf_buf[..count] {
                self.curr_samples.push(CpuTimeSample {
                    idle_time: item.idle_time,
                    kernel_time: item.kernel_time,
                    user_time: item.user_time,
                });
            }
            return Some(self.curr_samples.clone());
        }
    }

    fn query_clocks_mhz(&mut self) -> Vec<f32> {
        let Some(pp) = self.powrprof.as_ref() else {
            return vec![0.0; self.topology.logical_count];
        };
        let target_len = self.topology.logical_count.max(1);
        if self.power_buf.len() < target_len {
            self.power_buf
                .resize(target_len, ProcessorPowerInformation::default());
        }

        loop {
            let out_bytes = (self.power_buf.len() * size_of::<ProcessorPowerInformation>()) as u32;
            let status = unsafe {
                (pp.call_nt_power_info)(
                    POWER_INFO_PROCESSOR_INFORMATION,
                    ptr::null(),
                    0,
                    self.power_buf.as_mut_ptr() as *mut c_void,
                    out_bytes,
                )
            };
            if status == STATUS_BUFFER_TOO_SMALL && self.power_buf.len() < 1024 {
                self.power_buf
                    .resize(self.power_buf.len() * 2, ProcessorPowerInformation::default());
                continue;
            }
            if status != 0 {
                return vec![0.0; target_len];
            }
            let mut clocks = Vec::with_capacity(target_len);
            for item in self.power_buf.iter().take(target_len) {
                let mhz = item.current_mhz;
                if mhz > 0 && mhz < 15_000 {
                    clocks.push(mhz as f32);
                } else if item.max_mhz > 0 && item.max_mhz < 15_000 {
                    clocks.push(item.max_mhz as f32);
                } else {
                    clocks.push(0.0);
                }
            }
            return clocks;
        }
    }
}

impl Default for CpuCollector {
    fn default() -> Self {
        Self::new()
    }
}

fn aggregate_clock_metrics(
    clocks: &[f32],
    per_core_is_p_core: &[bool],
    has_hybrid: bool,
) -> (Option<f32>, Option<f32>) {
    let mut p_sum = 0.0f64;
    let mut p_cnt = 0usize;
    let mut e_sum = 0.0f64;
    let mut e_cnt = 0usize;

    for (i, &val) in clocks.iter().enumerate() {
        if val <= 0.0 {
            continue;
        }
        let is_p = per_core_is_p_core.get(i).copied().unwrap_or(true);
        if is_p || !has_hybrid {
            p_sum += val as f64;
            p_cnt += 1;
        } else {
            e_sum += val as f64;
            e_cnt += 1;
        }
    }

    let p_avg = (p_cnt > 0).then(|| (p_sum / p_cnt as f64) as f32);
    let e_avg = (has_hybrid && e_cnt > 0).then(|| (e_sum / e_cnt as f64) as f32);
    (p_avg, e_avg)
}

impl MetricSource for CpuCollector {
    fn name(&self) -> &'static str {
        "cpu"
    }

    fn min_interval(&self, _mode: PowerMode) -> Option<Duration> {
        Some(Duration::ZERO)
    }

    fn refresh(&mut self, _now: Instant, _mode: PowerMode, snapshot: &mut MetricsSnapshot) {
        snapshot.cpu = self.sample();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn struct_sizes_match_windows_abi() {
        assert_eq!(size_of::<SystemProcessorPerformanceInformation>(), 48);
        assert_eq!(size_of::<ProcessorPowerInformation>(), 24);
    }

    #[test]
    fn pe_topology_splits_alder_lake_6p_8e() {
        let mut cores = Vec::new();
        // 6 P-cores (EfficiencyClass = 1, 2 HT threads each = 12T)
        for i in 0..6 {
            cores.push(PhysicalCoreInfo {
                efficiency_class: 1,
                logical_indices: vec![i * 2, i * 2 + 1],
            });
        }
        // 8 E-cores (EfficiencyClass = 0, 1 thread each = 8T)
        for i in 0..8 {
            cores.push(PhysicalCoreInfo {
                efficiency_class: 0,
                logical_indices: vec![12 + i],
            });
        }

        let topo = parse_pe_topology(&cores, 20);
        assert!(topo.has_hybrid);
        assert_eq!(topo.p_core_count, 6);
        assert_eq!(topo.e_core_count, 8);
        assert_eq!(topo.logical_count, 20);
        assert_eq!(topo.per_core_is_p_core.len(), 20);
        assert_eq!(topo.per_core_is_p_core.iter().filter(|&&b| b).count(), 12);
        assert_eq!(topo.per_core_is_p_core.iter().filter(|&&b| !b).count(), 8);

        let usages: Vec<f32> = (0..20).map(|i| if i < 12 { 50.0 } else { 25.0 }).collect();
        let (p_avg, e_avg) = aggregate_core_metrics(&usages, &topo.per_core_is_p_core, topo.has_hybrid);
        assert_eq!(p_avg, Some(50.0));
        assert_eq!(e_avg, Some(25.0));
    }

    #[test]
    fn pe_topology_handles_homogeneous_cpu() {
        let cores: Vec<PhysicalCoreInfo> = (0..8)
            .map(|i| PhysicalCoreInfo {
                efficiency_class: 0,
                logical_indices: vec![i * 2, i * 2 + 1],
            })
            .collect();
        let topo = parse_pe_topology(&cores, 16);
        assert!(!topo.has_hybrid);
        assert_eq!(topo.p_core_count, 8);
        assert_eq!(topo.e_core_count, 0);
        assert!(topo.per_core_is_p_core.iter().all(|&b| b));

        let usages = vec![40.0; 16];
        let (p_avg, e_avg) = aggregate_core_metrics(&usages, &topo.per_core_is_p_core, topo.has_hybrid);
        assert_eq!(p_avg, Some(40.0));
        assert_eq!(e_avg, None);
    }

    #[test]
    fn cpu_delta_accounts_for_idle_inside_kernel_time() {
        let prev = vec![
            CpuTimeSample { idle_time: 100, kernel_time: 150, user_time: 50 },
            CpuTimeSample { idle_time: 200, kernel_time: 200, user_time: 0 },
        ];
        let curr = vec![
            // d_idle=50, d_kernel=100 (includes 50 idle), d_user=100 -> total=200, busy=150 -> 75%
            CpuTimeSample { idle_time: 150, kernel_time: 250, user_time: 150 },
            // d_idle=200, d_kernel=200, d_user=0 -> total=200, busy=0 -> 0%
            CpuTimeSample { idle_time: 400, kernel_time: 400, user_time: 0 },
        ];
        let (total, per_core) = compute_cpu_usage_deltas(&prev, &curr);
        assert!((per_core[0] - 75.0).abs() < 0.01);
        assert!((per_core[1] - 0.0).abs() < 0.01);
        assert!((total - 37.5).abs() < 0.01);
    }
}
