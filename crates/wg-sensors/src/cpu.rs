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

const CPU_TEMP_PDH_SOURCE: &str = "ACPI Thermal Zone (PDH)";
const CPU_TEMP_UNAVAILABLE_SOURCE: &str = "unavailable (no sensor driver)";

const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
const PDH_FMT_NOCAP100: u32 = 0x0000_8000;
const PDH_MORE_DATA: u32 = 0x8000_07D2;
const PDH_CSTATUS_VALID_DATA: u32 = 0x0000_0000;
const PDH_CSTATUS_NEW_DATA: u32 = 0x0000_0001;

const PDH_ARRAY_INIT_U64_LEN: usize = 256;
const PDH_ARRAY_MAX_U64_LEN: usize = 131_072;
const PDH_MAX_ARRAY_RETRIES: usize = 3;

const PDH_ENERGY_METER_PATH: &str = r"\Energy Meter(*)\Power";
const PDH_THERMAL_HP_PATH: &str = r"\Thermal Zone Information(*)\High Precision Temperature";
const PDH_THERMAL_STD_PATH: &str = r"\Thermal Zone Information(*)\Temperature";
const PDH_PERF_PCT_PATH: &str = r"\Processor Information(_Total)\% Processor Performance";

const MIN_VALID_TEMP_C: f64 = 15.0;
const MAX_VALID_TEMP_C: f64 = 115.0;
const MIN_VALID_POWER_W: f64 = 0.1;
const MAX_VALID_POWER_W: f64 = 500.0;
const MIN_VALID_PERF_PCT: f64 = 10.0;
const MAX_VALID_PERF_PCT: f64 = 300.0;
const MIN_CALIBRATED_MHZ: f64 = 400.0;
const MAX_CALIBRATED_MHZ: f64 = 7500.0;

type NtQuerySystemInformationFn =
    unsafe extern "system" fn(u32, *mut c_void, u32, *mut u32) -> i32;
type CallNtPowerInformationFn =
    unsafe extern "system" fn(u32, *const c_void, u32, *mut c_void, u32) -> i32;

type PdhOpenQueryWFn = unsafe extern "system" fn(*const u16, usize, *mut usize) -> u32;
type PdhCloseQueryFn = unsafe extern "system" fn(usize) -> u32;
type PdhAddEnglishCounterWFn =
    unsafe extern "system" fn(usize, *const u16, usize, *mut usize) -> u32;
type PdhCollectQueryDataFn = unsafe extern "system" fn(usize) -> u32;
type PdhGetFormattedCounterValueFn =
    unsafe extern "system" fn(usize, u32, *mut u32, *mut PdhFmtCounterValue) -> u32;
type PdhGetFormattedCounterArrayWFn = unsafe extern "system" fn(
    usize,
    u32,
    *mut u32,
    *mut u32,
    *mut PdhFmtCounterValueItemW,
) -> u32;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct PdhFmtCounterValue {
    c_status: u32,
    _pad: u32,
    double_value: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct PdhFmtCounterValueItemW {
    sz_name: *mut u16,
    fmt_value: PdhFmtCounterValue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnergyMeterTier {
    Package,
    CorePp0,
    Other,
}

/// RAII wrapper around a PDH query handle opened once via `PdhOpenQueryW`.
///
/// The `lib` handle is kept as a struct field so `Drop` always closes the query
/// before `pdh.dll` is unloaded. No raw `HANDLE`/`PDH_HQUERY` type is stored.
struct OwnedPdhQuery {
    _lib: Library,
    query_id: usize,
    close_query: PdhCloseQueryFn,
    add_english_counter_w: PdhAddEnglishCounterWFn,
    collect_query_data: PdhCollectQueryDataFn,
    get_formatted_counter_value: PdhGetFormattedCounterValueFn,
    get_formatted_counter_array_w: PdhGetFormattedCounterArrayWFn,
}

impl OwnedPdhQuery {
    fn open() -> Option<Self> {
        // SAFETY: loading standard Windows system DLL `pdh.dll`.
        let lib = unsafe { Library::new("pdh.dll") }.ok()?;
        let open_query = *unsafe { lib.get::<PdhOpenQueryWFn>(b"PdhOpenQueryW\0") }.ok()?;
        let close_query = *unsafe { lib.get::<PdhCloseQueryFn>(b"PdhCloseQuery\0") }.ok()?;
        let add_english_counter_w =
            *unsafe { lib.get::<PdhAddEnglishCounterWFn>(b"PdhAddEnglishCounterW\0") }.ok()?;
        let collect_query_data =
            *unsafe { lib.get::<PdhCollectQueryDataFn>(b"PdhCollectQueryData\0") }.ok()?;
        let get_formatted_counter_value = *unsafe {
            lib.get::<PdhGetFormattedCounterValueFn>(b"PdhGetFormattedCounterValue\0")
        }
        .ok()?;
        let get_formatted_counter_array_w = *unsafe {
            lib.get::<PdhGetFormattedCounterArrayWFn>(b"PdhGetFormattedCounterArrayW\0")
        }
        .ok()?;

        let mut query_id: usize = 0;
        let status = unsafe { open_query(ptr::null(), 0, &mut query_id) };
        if status != 0 || query_id == 0 {
            return None;
        }

        Some(Self {
            _lib: lib,
            query_id,
            close_query,
            add_english_counter_w,
            collect_query_data,
            get_formatted_counter_value,
            get_formatted_counter_array_w,
        })
    }

    fn add_english_counter(&self, path: &str) -> Option<usize> {
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let mut counter_id: usize = 0;
        let status =
            unsafe { (self.add_english_counter_w)(self.query_id, wide.as_ptr(), 0, &mut counter_id) };
        if status == 0 && counter_id != 0 {
            Some(counter_id)
        } else {
            None
        }
    }

    fn collect(&self) -> bool {
        unsafe { (self.collect_query_data)(self.query_id) == 0 }
    }

    fn get_formatted_double(&self, counter_id: usize) -> Option<f64> {
        let mut counter_type: u32 = 0;
        let mut value = PdhFmtCounterValue::default();
        let status = unsafe {
            (self.get_formatted_counter_value)(
                counter_id,
                PDH_FMT_DOUBLE | PDH_FMT_NOCAP100,
                &mut counter_type,
                &mut value,
            )
        };
        if status == 0 && is_valid_pdh_status(value.c_status) && value.double_value.is_finite() {
            Some(value.double_value)
        } else {
            None
        }
    }

    /// Fetch counter array items into a reusable 8-byte-aligned `u64` buffer.
    ///
    /// Returns `(item_count, buf_bytes_used)` where `item_count * size_of::<PdhFmtCounterValueItemW>() <= buf_bytes_used`.
    fn get_formatted_array(&self, counter_id: usize, buf: &mut Vec<u64>) -> Option<(usize, usize)> {
        if buf.is_empty() {
            buf.resize(PDH_ARRAY_INIT_U64_LEN, 0);
        }

        for _ in 0..PDH_MAX_ARRAY_RETRIES {
            let mut buf_size = (buf.len() * size_of::<u64>()) as u32;
            let mut item_count: u32 = 0;
            let status = unsafe {
                (self.get_formatted_counter_array_w)(
                    counter_id,
                    PDH_FMT_DOUBLE | PDH_FMT_NOCAP100,
                    &mut buf_size,
                    &mut item_count,
                    buf.as_mut_ptr() as *mut PdhFmtCounterValueItemW,
                )
            };
            if status == PDH_MORE_DATA {
                let needed_u64 = (buf_size as usize).div_ceil(size_of::<u64>()).max(buf.len() * 2);
                if needed_u64 > PDH_ARRAY_MAX_U64_LEN {
                    return None;
                }
                buf.resize(needed_u64, 0);
                continue;
            }
            if status != 0 {
                return None;
            }
            let used_bytes = (buf_size as usize).min(buf.len() * size_of::<u64>());
            let count = item_count as usize;
            let items_bytes = count.checked_mul(size_of::<PdhFmtCounterValueItemW>())?;
            if items_bytes > used_bytes {
                return None;
            }
            return Some((count, used_bytes));
        }

        None
    }
}

impl Drop for OwnedPdhQuery {
    fn drop(&mut self) {
        if self.query_id != 0 {
            // SAFETY: `query_id` was opened by `PdhOpenQueryW` and closed once here before `_lib` drops.
            unsafe {
                let _ = (self.close_query)(self.query_id);
            }
            self.query_id = 0;
        }
    }
}

#[inline]
fn is_valid_pdh_status(c_status: u32) -> bool {
    c_status == PDH_CSTATUS_VALID_DATA || c_status == PDH_CSTATUS_NEW_DATA
}

fn read_wide_cstr_bounded(ptr: *const u16, base: *const u8, buf_end: *const u8, out: &mut String) {
    out.clear();
    if ptr.is_null() {
        return;
    }
    let addr = ptr as usize;
    let base_addr = base as usize;
    let end_addr = buf_end as usize;
    if addr < base_addr || addr >= end_addr || !addr.is_multiple_of(size_of::<u16>()) {
        return;
    }
    let max_u16 = (end_addr - addr) / size_of::<u16>();
    let scan_len = max_u16.min(512);
    // SAFETY: `ptr` is aligned and lies strictly within `[base, buf_end)` for `scan_len` u16 elements.
    let slice = unsafe { std::slice::from_raw_parts(ptr, scan_len) };
    let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    for ch in std::char::decode_utf16(slice[..len].iter().copied()) {
        out.push(ch.unwrap_or(char::REPLACEMENT_CHARACTER));
    }
}

/// Persistent PDH sensor bundle keeping a single query handle and reusable buffers.
struct PdhCpuSensors {
    query: OwnedPdhQuery,
    energy_counter: Option<usize>,
    tz_hp_counter: Option<usize>,
    tz_std_counter: Option<usize>,
    perf_pct_counter: Option<usize>,
    array_buf: Vec<u64>,
    temp_vals: Vec<f64>,
    name_scratch: String,
    has_baseline: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct PdhCpuReading {
    power_w: Option<f32>,
    temp_c: Option<f32>,
    perf_pct: Option<f64>,
}

impl PdhCpuSensors {
    fn open() -> Option<Self> {
        let query = OwnedPdhQuery::open()?;
        let energy_counter = query.add_english_counter(PDH_ENERGY_METER_PATH);
        let tz_hp_counter = query.add_english_counter(PDH_THERMAL_HP_PATH);
        let tz_std_counter = query.add_english_counter(PDH_THERMAL_STD_PATH);
        let perf_pct_counter = query.add_english_counter(PDH_PERF_PCT_PATH);

        if energy_counter.is_none()
            && tz_hp_counter.is_none()
            && tz_std_counter.is_none()
            && perf_pct_counter.is_none()
        {
            return None;
        }

        // Prime baseline sample so rate/percentage counters are ready on the first poll.
        let has_baseline = query.collect();

        Some(Self {
            query,
            energy_counter,
            tz_hp_counter,
            tz_std_counter,
            perf_pct_counter,
            array_buf: Vec::with_capacity(PDH_ARRAY_INIT_U64_LEN),
            temp_vals: Vec::with_capacity(16),
            name_scratch: String::with_capacity(64),
            has_baseline,
        })
    }

    fn sample(&mut self) -> PdhCpuReading {
        if !self.query.collect() {
            return PdhCpuReading::default();
        }
        if !self.has_baseline {
            self.has_baseline = true;
        }

        let power_w = self.sample_power_w();
        let temp_c = self
            .sample_thermal_zone(self.tz_hp_counter, true)
            .or_else(|| self.sample_thermal_zone(self.tz_std_counter, false));
        let perf_pct = self
            .perf_pct_counter
            .and_then(|c| self.query.get_formatted_double(c))
            .filter(|v| v.is_finite() && (MIN_VALID_PERF_PCT..=MAX_VALID_PERF_PCT).contains(v));

        PdhCpuReading {
            power_w,
            temp_c,
            perf_pct,
        }
    }

    fn sample_power_w(&mut self) -> Option<f32> {
        let counter = self.energy_counter?;
        let (item_count, used_bytes) = self.query.get_formatted_array(counter, &mut self.array_buf)?;
        let base = self.array_buf.as_ptr() as *const u8;
        // SAFETY: `used_bytes <= array_buf.len() * size_of::<u64>()` and `item_count * size_of::<Item>() <= used_bytes`.
        let buf_end = unsafe { base.add(used_bytes) };
        let items = unsafe {
            std::slice::from_raw_parts(base as *const PdhFmtCounterValueItemW, item_count)
        };

        let mut best_pkg: Option<f32> = None;
        let mut best_pp0: Option<f32> = None;
        for item in items {
            if !is_valid_pdh_status(item.fmt_value.c_status) {
                continue;
            }
            let Some(watts) = milliwatts_to_watts(item.fmt_value.double_value) else {
                continue;
            };
            read_wide_cstr_bounded(item.sz_name, base, buf_end, &mut self.name_scratch);
            match classify_energy_meter_instance(&self.name_scratch) {
                EnergyMeterTier::Package => {
                    best_pkg = Some(best_pkg.map_or(watts, |prev| prev.max(watts)));
                }
                EnergyMeterTier::CorePp0 => {
                    best_pp0 = Some(best_pp0.map_or(watts, |prev| prev.max(watts)));
                }
                EnergyMeterTier::Other => {}
            }
        }
        best_pkg.or(best_pp0)
    }

    fn sample_thermal_zone(&mut self, counter: Option<usize>, is_high_precision: bool) -> Option<f32> {
        let counter = counter?;
        let (item_count, _used_bytes) = self.query.get_formatted_array(counter, &mut self.array_buf)?;
        let items = unsafe {
            std::slice::from_raw_parts(
                self.array_buf.as_ptr() as *const PdhFmtCounterValueItemW,
                item_count,
            )
        };
        self.temp_vals.clear();
        for item in items {
            if is_valid_pdh_status(item.fmt_value.c_status) && item.fmt_value.double_value.is_finite()
            {
                self.temp_vals.push(item.fmt_value.double_value);
            }
        }
        select_max_valid_temp(&self.temp_vals, is_high_precision)
    }
}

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

/// Convert ACPI thermal zone tenths-of-Kelvin (`High Precision Temperature`) to Celsius.
///
/// Returns `None` outside `15.0..=115.0 °C` or for non-finite inputs.
pub fn tenths_kelvin_to_celsius(raw: f64) -> Option<f32> {
    if !raw.is_finite() {
        return None;
    }
    let celsius = raw / 10.0 - 273.15;
    (MIN_VALID_TEMP_C..=MAX_VALID_TEMP_C)
        .contains(&celsius)
        .then_some(celsius as f32)
}

/// Convert ACPI thermal zone Kelvin (`Temperature`) to Celsius.
///
/// Returns `None` outside `15.0..=115.0 °C` or for non-finite inputs.
pub fn kelvin_to_celsius(raw: f64) -> Option<f32> {
    if !raw.is_finite() {
        return None;
    }
    let celsius = raw - 273.15;
    (MIN_VALID_TEMP_C..=MAX_VALID_TEMP_C)
        .contains(&celsius)
        .then_some(celsius as f32)
}

/// Select the highest valid CPU thermal-zone temperature (in °C) from raw PDH samples.
pub fn select_max_valid_temp(values: &[f64], is_high_precision: bool) -> Option<f32> {
    let mut best: Option<f32> = None;
    for &raw in values {
        let converted = if is_high_precision {
            tenths_kelvin_to_celsius(raw)
        } else {
            kelvin_to_celsius(raw)
        };
        if let Some(c) = converted {
            best = Some(best.map_or(c, |prev| prev.max(c)));
        }
    }
    best
}

#[inline]
fn milliwatts_to_watts(raw_mw: f64) -> Option<f32> {
    if !raw_mw.is_finite() || raw_mw <= 0.0 {
        return None;
    }
    let watts = raw_mw / 1000.0;
    (MIN_VALID_POWER_W..=MAX_VALID_POWER_W)
        .contains(&watts)
        .then_some(watts as f32)
}

#[inline]
fn classify_energy_meter_instance(name: &str) -> EnergyMeterTier {
    let lower = name.to_ascii_lowercase();
    if lower.contains("_pkg") {
        EnergyMeterTier::Package
    } else if lower.contains("_pp0") {
        EnergyMeterTier::CorePp0
    } else {
        EnergyMeterTier::Other
    }
}

/// Pick CPU power in watts from `(instance_name, milliwatts)` pairs.
///
/// Prefers valid positive `_pkg` readings (`0.1..=500.0 W`), falling back to `_pp0`.
pub fn select_cpu_power_w(samples: &[(&str, f64)]) -> Option<f32> {
    let mut best_pkg: Option<f32> = None;
    let mut best_pp0: Option<f32> = None;
    for &(name, raw_mw) in samples {
        let Some(watts) = milliwatts_to_watts(raw_mw) else {
            continue;
        };
        match classify_energy_meter_instance(name) {
            EnergyMeterTier::Package => {
                best_pkg = Some(best_pkg.map_or(watts, |prev| prev.max(watts)));
            }
            EnergyMeterTier::CorePp0 => {
                best_pp0 = Some(best_pp0.map_or(watts, |prev| prev.max(watts)));
            }
            EnergyMeterTier::Other => {}
        }
    }
    best_pkg.or(best_pp0)
}

/// Calibrate effective turbo frequency (MHz) from base `max_mhz` and PDH `% Processor Performance`.
pub fn calibrate_turbo_clock_mhz(base_max_mhz: f32, perf_pct: f64) -> Option<f32> {
    if !base_max_mhz.is_finite()
        || base_max_mhz <= 0.0
        || !perf_pct.is_finite()
        || !(MIN_VALID_PERF_PCT..=MAX_VALID_PERF_PCT).contains(&perf_pct)
    {
        return None;
    }
    let eff = (base_max_mhz as f64) * (perf_pct / 100.0);
    Some(eff.clamp(MIN_CALIBRATED_MHZ, MAX_CALIBRATED_MHZ) as f32)
}

/// Apply turbo calibration proportionally across `per_core_clocks` and return calibrated average MHz.
pub fn apply_turbo_calibration(
    per_core_clocks: &mut [f32],
    per_core_max_mhz: &[f32],
    base_max_mhz: f32,
    perf_pct: f64,
) -> Option<f32> {
    let calibrated_avg = calibrate_turbo_clock_mhz(base_max_mhz, perf_pct)?;
    let mut raw_sum = 0.0f64;
    let mut raw_cnt = 0usize;
    for &clk in per_core_clocks.iter() {
        if clk > 0.0 && clk.is_finite() {
            raw_sum += clk as f64;
            raw_cnt += 1;
        }
    }

    if raw_cnt > 0 {
        let raw_avg = raw_sum / raw_cnt as f64;
        if raw_avg > 0.0 {
            let scale = (calibrated_avg as f64) / raw_avg;
            for clk in per_core_clocks.iter_mut() {
                if *clk > 0.0 && clk.is_finite() {
                    *clk = ((*clk as f64) * scale).clamp(MIN_CALIBRATED_MHZ, MAX_CALIBRATED_MHZ)
                        as f32;
                }
            }
            return Some(calibrated_avg);
        }
    }

    for (i, clk) in per_core_clocks.iter_mut().enumerate() {
        let core_max = per_core_max_mhz.get(i).copied().unwrap_or(base_max_mhz);
        if let Some(eff) = calibrate_turbo_clock_mhz(core_max, perf_pct) {
            *clk = eff;
        }
    }
    Some(calibrated_avg)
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

/// Low-overhead CPU collector combining:
/// - `HKLM\...\CentralProcessor\0\ProcessorNameString` (cached once)
/// - `GetLogicalProcessorInformationEx(RelationProcessorCore)` (P/E core split)
/// - dynamic `ntdll.dll!NtQuerySystemInformation(8)` (total + per-core usage)
/// - dynamic `powrprof.dll!CallNtPowerInformation(11)` (base/current per-core clock MHz)
/// - persistent single-handle RAII PDH query (`Energy Meter`, `Thermal Zone`, `% Processor Performance`).
pub struct CpuCollector {
    model_name: String,
    topology: CpuTopology,
    ntdll: Option<NtDllHandle>,
    powrprof: Option<PowrProfHandle>,
    pdh: Option<PdhCpuSensors>,
    perf_buf: Vec<SystemProcessorPerformanceInformation>,
    power_buf: Vec<ProcessorPowerInformation>,
    prev_samples: Vec<CpuTimeSample>,
    curr_samples: Vec<CpuTimeSample>,
    max_clocks_buf: Vec<f32>,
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
            pdh: PdhCpuSensors::open(),
            perf_buf: vec![SystemProcessorPerformanceInformation::default(); logical],
            power_buf: vec![ProcessorPowerInformation::default(); logical],
            prev_samples: Vec::with_capacity(logical),
            curr_samples: Vec::with_capacity(logical),
            max_clocks_buf: Vec::with_capacity(logical),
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

        let pdh_reading = self
            .pdh
            .as_mut()
            .map(PdhCpuSensors::sample)
            .unwrap_or_default();

        let (mut per_core_clock_mhz, base_max_mhz) = self.query_clocks_mhz();
        let avg_clock_mhz = if let Some(calibrated) = pdh_reading.perf_pct.and_then(|pct| {
            apply_turbo_calibration(&mut per_core_clock_mhz, &self.max_clocks_buf, base_max_mhz, pct)
        }) {
            calibrated
        } else {
            let mut sum = 0.0f64;
            let mut cnt = 0usize;
            for &c in &per_core_clock_mhz {
                if c > 0.0 {
                    sum += c as f64;
                    cnt += 1;
                }
            }
            if cnt == 0 {
                0.0
            } else {
                (sum / cnt as f64) as f32
            }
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

        let temp_source = if pdh_reading.temp_c.is_some() {
            CPU_TEMP_PDH_SOURCE.to_string()
        } else {
            CPU_TEMP_UNAVAILABLE_SOURCE.to_string()
        };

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
            temp_c: pdh_reading.temp_c,
            power_w: pdh_reading.power_w,
            temp_source,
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

    fn query_clocks_mhz(&mut self) -> (Vec<f32>, f32) {
        let target_len = self.topology.logical_count.max(1);
        self.max_clocks_buf.clear();
        let Some(pp) = self.powrprof.as_ref() else {
            return (vec![0.0; target_len], 0.0);
        };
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
                return (vec![0.0; target_len], 0.0);
            }
            let mut clocks = Vec::with_capacity(target_len);
            let mut max_sum = 0.0f64;
            let mut max_cnt = 0usize;
            self.max_clocks_buf.reserve(target_len);
            for item in self.power_buf.iter().take(target_len) {
                let max_mhz = if item.max_mhz > 0 && item.max_mhz < 15_000 {
                    max_sum += item.max_mhz as f64;
                    max_cnt += 1;
                    item.max_mhz as f32
                } else {
                    0.0
                };
                self.max_clocks_buf.push(max_mhz);

                let mhz = item.current_mhz;
                if mhz > 0 && mhz < 15_000 {
                    clocks.push(mhz as f32);
                } else if max_mhz > 0.0 {
                    clocks.push(max_mhz);
                } else {
                    clocks.push(0.0);
                }
            }
            let base_max_mhz = if max_cnt > 0 {
                (max_sum / max_cnt as f64) as f32
            } else {
                0.0
            };
            return (clocks, base_max_mhz);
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
        assert_eq!(size_of::<PdhFmtCounterValue>(), 16);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(size_of::<PdhFmtCounterValueItemW>(), 24);
    }

    #[test]
    fn pdh_temperature_conversions_and_max_selection() {
        let hp = tenths_kelvin_to_celsius(3422.0).expect("valid tenths kelvin");
        assert!((hp - 69.05).abs() < 0.01);
        assert_eq!(tenths_kelvin_to_celsius(0.0), None);
        assert_eq!(tenths_kelvin_to_celsius(2732.0), None); // 0.05 C rejected
        assert_eq!(tenths_kelvin_to_celsius(4500.0), None); // 176.85 C rejected
        assert_eq!(tenths_kelvin_to_celsius(f64::NAN), None);

        let std_c = kelvin_to_celsius(337.0).expect("valid kelvin");
        assert!((std_c - 63.85).abs() < 0.01);
        assert_eq!(kelvin_to_celsius(200.0), None);

        assert_eq!(
            select_max_valid_temp(&[0.0, 3200.0, 3422.0, 9999.0], true).map(|v| (v * 10.0).round()),
            Some(691.0)
        );
        assert_eq!(
            select_max_valid_temp(&[0.0, 330.0, 337.0], false).map(|v| (v * 10.0).round()),
            Some(639.0)
        );
        assert_eq!(select_max_valid_temp(&[0.0, 273.0], false), None);
    }

    #[test]
    fn pdh_power_selection_prefers_pkg_over_pp0_and_filters_invalid() {
        let samples = [
            ("rapl_package0_dram", 0.0),
            ("rapl_package0_pp0", 31_197.89),
            ("rapl_package0_pkg", 46_301.04),
            ("_total", 0.0),
        ];
        let power = select_cpu_power_w(&samples).expect("pkg power");
        assert!((power - 46.301).abs() < 0.01);

        let fallback_samples = [
            ("rapl_package0_pkg", 0.0),
            ("RAPL_PACKAGE0_PP0", 28_500.0),
            ("rapl_package0_dram", 1_500.0),
        ];
        let pp0 = select_cpu_power_w(&fallback_samples).expect("pp0 fallback");
        assert!((pp0 - 28.5).abs() < 0.01);

        let invalid_samples = [
            ("rapl_package0_pkg", 50.0),       // 0.05 W < 0.1 W
            ("rapl_package0_pp0", 900_000.0),  // 900 W > 500 W
            ("rapl_package0_dram", 5_000.0),   // unrelated domain
        ];
        assert_eq!(select_cpu_power_w(&invalid_samples), None);
    }

    #[test]
    fn pdh_turbo_calibration_scales_and_clamps() {
        let eff = calibrate_turbo_clock_mhz(2700.0, 132.20).expect("valid calibration");
        assert!((eff - 3569.4).abs() < 0.5);
        assert_eq!(calibrate_turbo_clock_mhz(2700.0, 5.0), None);
        assert_eq!(calibrate_turbo_clock_mhz(2700.0, 350.0), None);
        assert_eq!(calibrate_turbo_clock_mhz(0.0, 132.20), None);
        assert_eq!(calibrate_turbo_clock_mhz(5000.0, 200.0), Some(7500.0));
        assert_eq!(calibrate_turbo_clock_mhz(1000.0, 20.0), Some(400.0));

        let mut clocks = vec![2700.0, 2700.0, 2000.0, 2000.0];
        let maxes = vec![2700.0; 4];
        let avg = apply_turbo_calibration(&mut clocks, &maxes, 2700.0, 132.20)
            .expect("calibrated avg");
        assert!((avg - 3569.4).abs() < 0.5);
        assert!(clocks[0] > clocks[2]);
        assert!((clocks[0] / clocks[2] - 2700.0 / 2000.0).abs() < 0.01);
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
