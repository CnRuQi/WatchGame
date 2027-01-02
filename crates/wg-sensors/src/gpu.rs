use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr};
use std::mem::size_of;
use std::time::{Duration, Instant};

use libloading::Library;
use wg_core::config::{GameDetectionConfig, SensorConfig};
use wg_core::model::{GpuMetrics, GpuVendor, MetricsSnapshot, PowerMode};
use windows::core::Interface;
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter3, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO,
};

use crate::cpu::{
    is_valid_pdh_status, read_wide_cstr_bounded, OwnedPdhQuery, PdhFmtCounterValueItemW,
    PDH_ARRAY_INIT_U64_LEN, PDH_FMT_DOUBLE, PDH_FMT_NOCAP100, PDH_MIN_PRIME_DELAY,
};
use crate::engine::MetricSource;

const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;
const DEBUG_LOG_INTERVAL: Duration = Duration::from_secs(1);
const PDH_GPU_ENGINE_UTIL_PATH: &str = r"\GPU Engine(*)\Utilization Percentage";

// NVML constants
const NVML_SUCCESS: i32 = 0;
const NVML_TEMPERATURE_GPU: u32 = 0;
const NVML_CLOCK_GRAPHICS: u32 = 0;
const NVML_CLOCK_MEM: u32 = 2;
const NVML_FI_DEV_POWER_AVERAGE: u32 = 185;
const NVML_FI_DEV_POWER_INSTANT: u32 = 186;
const NVML_VALUE_TYPE_UNSIGNED_INT: u32 = 1;

// NVAPI public interface IDs
const NVAPI_OK: i32 = 0;
const NVAPI_NOT_SUPPORTED: i32 = -104;
const NVAPI_NO_IMPLEMENTATION: i32 = -106;
const NVAPI_ID_INITIALIZE: u32 = 0x0150_E828;
const NVAPI_ID_UNLOAD: u32 = 0xD22B_DD7E;
const NVAPI_ID_ENUM_PHYSICAL_GPUS: u32 = 0xE5AC_921F;
const NVAPI_ID_GPU_GET_FULL_NAME: u32 = 0xCEEE_8E9F;
const NVAPI_ID_GPU_GET_THERMAL_SETTINGS: u32 = 0xE364_0A56;
const NVAPI_ID_GPU_GET_THERMAL_SENSORS: u32 = 0x65FE_3AAD;
const NVAPI_ID_GPU_GET_ALL_CLOCK_FREQUENCIES: u32 = 0xDCB6_16C3;
const NVAPI_ID_GPU_GET_TACH_READING: u32 = 0x5F60_8315;
const NVAPI_MAX_PHYSICAL_GPUS: usize = 64;
const NVAPI_MAX_THERMAL_SENSORS: usize = 3;
const NVAPI_THERMAL_SENSOR_RESERVED_COUNT: usize = 8;
const NVAPI_THERMAL_SENSOR_TEMPERATURE_COUNT: usize = 32;
const NVAPI_MAX_PUBLIC_CLOCKS: usize = 32;
const NVAPI_THERMAL_TARGET_ALL: i32 = 15;
const NVAPI_CLOCK_DOMAIN_GRAPHICS: usize = 0;
const NVAPI_CLOCK_DOMAIN_MEMORY: usize = 4;

/// Raw adapter metadata before virtual-adapter filtering.
#[derive(Debug, Clone)]
pub struct RawGpuAdapter {
    pub name: String,
    pub vendor_id: u32,
    pub is_software: bool,
    pub luid: Option<i64>,
    pub vram_total_mb: f32,
    pub vram_used_mb: f32,
    pub backend: String,
}

/// Detect GPU vendor from PCI vendor ID, falling back to adapter name matching.
pub fn detect_gpu_vendor(vendor_id: u32, name: &str) -> GpuVendor {
    match vendor_id {
        0x10DE => GpuVendor::Nvidia,
        0x1002 | 0x1022 => GpuVendor::Amd,
        0x8086 => GpuVendor::Intel,
        _ => {
            let lower = name.to_ascii_lowercase();
            if lower.contains("nvidia") || lower.contains("geforce") || lower.contains("rtx") || lower.contains("gtx") {
                GpuVendor::Nvidia
            } else if lower.contains("amd") || lower.contains("radeon") {
                GpuVendor::Amd
            } else if lower.contains("intel") || lower.contains("iris") || lower.contains("uhd") || lower.contains("arc") {
                GpuVendor::Intel
            } else {
                GpuVendor::Other
            }
        }
    }
}

/// Check whether an adapter is virtual/software via DXGI flag or `GameDetectionConfig` keywords.
pub fn is_virtual_gpu(name: &str, is_dxgi_software: bool, cfg: &GameDetectionConfig) -> bool {
    is_dxgi_software || cfg.is_virtual_adapter_name(name)
}

/// Filter out virtual/software GPUs and order real GPUs discrete-first (NVIDIA/AMD > Intel > Other,
/// then higher VRAM first).
///
/// Windows Indirect Display Drivers (e.g., GameViewer/MuMu/Zako) can expose cloned DXGI render
/// adapters carrying the primary GPU's description, vendor ID, and VRAM with distinct LUIDs.
/// Deduplicate clones sharing `(vendor, normalized_name, rounded_vram_mb)`, preserving earlier
/// entries (DXGI lists the primary hardware adapter first) and higher VRAM usage.
pub fn filter_real_gpus(adapters: &[GpuMetrics]) -> Vec<GpuMetrics> {
    filter_real_gpus_with_limit(adapters, |_, _| None)
}

/// Variant of [`filter_real_gpus`] accepting an optional physical device count limit per
/// `(vendor, name)` (e.g., from NVML) so genuine multi-GPU setups with identical cards are kept
/// while virtual IDD clones are collapsed.
pub fn filter_real_gpus_with_limit<F>(adapters: &[GpuMetrics], physical_count: F) -> Vec<GpuMetrics>
where
    F: Fn(GpuVendor, &str) -> Option<usize>,
{
    let non_virtual: Vec<GpuMetrics> = adapters
        .iter()
        .filter(|g| !g.is_virtual)
        .cloned()
        .collect();

    let mut grouped: std::collections::HashMap<(u8, String, u32), Vec<GpuMetrics>> =
        std::collections::HashMap::new();
    let mut order: Vec<(u8, String, u32)> = Vec::new();
    for gpu in non_virtual {
        let key = (
            vendor_priority(gpu.vendor),
            gpu.name.trim().to_ascii_lowercase(),
            gpu.vram_total_mb.round().max(0.0) as u32,
        );
        let bucket = grouped.entry(key.clone()).or_insert_with(|| {
            order.push(key.clone());
            Vec::new()
        });
        bucket.push(gpu);
    }

    let mut real = Vec::with_capacity(order.len());
    for key in order {
        let Some(mut bucket) = grouped.remove(&key) else {
            continue;
        };
        if bucket.len() > 1 {
            let max_keep = physical_count(bucket[0].vendor, &bucket[0].name)
                .unwrap_or(1)
                .max(1);
            // Prefer entries with observed VRAM usage while preserving DXGI primary order on ties.
            let mut indexed: Vec<(usize, GpuMetrics)> = bucket.drain(..).enumerate().collect();
            indexed.sort_by(|(ia, a), (ib, b)| {
                b.vram_used_mb
                    .total_cmp(&a.vram_used_mb)
                    .then_with(|| ia.cmp(ib))
            });
            for (_, g) in indexed.into_iter().take(max_keep) {
                real.push(g);
            }
        } else if let Some(g) = bucket.pop() {
            real.push(g);
        }
    }

    real.sort_by(|a, b| {
        vendor_priority(a.vendor)
            .cmp(&vendor_priority(b.vendor))
            .then_with(|| b.vram_total_mb.total_cmp(&a.vram_total_mb))
            .then_with(|| a.name.cmp(&b.name))
    });
    real
}

fn vendor_priority(vendor: GpuVendor) -> u8 {
    match vendor {
        GpuVendor::Nvidia => 0,
        GpuVendor::Amd => 1,
        GpuVendor::Intel => 2,
        GpuVendor::Other => 3,
    }
}

/// Provider trait for layered GPU telemetry enrichment (DXGI base -> NVML -> NVAPI).
pub trait GpuProvider: Send {
    fn name(&self) -> &'static str;
    fn enrich(&mut self, adapters: &mut [GpuMetrics]);

    /// Optional physical device count matching `(vendor, name)` used to collapse IDD clones
    /// without hiding genuine identical multi-GPU cards.
    fn physical_device_count(&self, _vendor: GpuVendor, _name: &str) -> Option<usize> {
        None
    }
}

/// Convert raw DXGI-like adapter records into `GpuMetrics` with explicit `is_virtual` marking.
pub fn build_gpu_metrics_from_raw(raw: &[RawGpuAdapter], cfg: &GameDetectionConfig) -> Vec<GpuMetrics> {
    let mut seen_luids = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        if let Some(luid) = item.luid {
            if !seen_luids.insert(luid) {
                continue;
            }
        }
        let is_virtual = is_virtual_gpu(&item.name, item.is_software, cfg);
        let vram_usage_pct = if item.vram_total_mb > 0.0 {
            (item.vram_used_mb / item.vram_total_mb * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        out.push(GpuMetrics {
            name: item.name.clone(),
            vendor: detect_gpu_vendor(item.vendor_id, &item.name),
            is_virtual,
            luid: item.luid,
            usage_pct: 0.0,
            temp_c: None,
            hotspot_temp_c: None,
            clock_mhz: None,
            mem_clock_mhz: None,
            power_w: None,
            power_instant_w: None,
            power_avg_w: None,
            power_limit_w: None,
            fan_pct: None,
            fan_rpm: None,
            vram_used_mb: item.vram_used_mb,
            vram_total_mb: item.vram_total_mb,
            vram_usage_pct,
            backend: item.backend.clone(),
        });
    }
    out
}

fn utf16_z_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end]).trim().to_string()
}

type CreateDxgiFactory1Fn = unsafe extern "system" fn(
    *const windows::core::GUID,
    *mut *mut c_void,
) -> windows::core::HRESULT;

pub(crate) fn enumerate_dxgi_adapters() -> Vec<RawGpuAdapter> {
    // Load dxgi.dll dynamically so NVML + lightweight nvapi64 never import dxgi.dll at startup.
    let lib = match unsafe { Library::new("dxgi.dll") } {
        Ok(l) => l,
        Err(_) => return Vec::new(),
    };
    let create_factory = match unsafe { lib.get::<CreateDxgiFactory1Fn>(b"CreateDXGIFactory1\0") } {
        Ok(sym) => *sym,
        Err(_) => return Vec::new(),
    };
    let mut raw_factory: *mut c_void = std::ptr::null_mut();
    let hr = unsafe { create_factory(&IDXGIFactory1::IID, &mut raw_factory) };
    if hr.is_err() || raw_factory.is_null() {
        return Vec::new();
    }
    let factory: IDXGIFactory1 = unsafe { IDXGIFactory1::from_raw(raw_factory) };

    let mut adapters = Vec::new();
    let mut index = 0u32;
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(index) } {
        index += 1;
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        let name = utf16_z_to_string(&desc.Description);
        let is_software = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0;
        let luid = Some(((desc.AdapterLuid.HighPart as i64) << 32) | (desc.AdapterLuid.LowPart as i64));

        let mut vram_total_mb = (desc.DedicatedVideoMemory as f64 / BYTES_PER_MIB) as f32;
        let mut vram_used_mb = 0.0f32;
        if let Ok(adapter3) = adapter.cast::<IDXGIAdapter3>() {
            let mut mem_info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            if unsafe {
                adapter3.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut mem_info)
            }
            .is_ok()
            {
                vram_used_mb = (mem_info.CurrentUsage as f64 / BYTES_PER_MIB) as f32;
                if vram_total_mb <= 0.0 && mem_info.Budget > 0 {
                    vram_total_mb = (mem_info.Budget as f64 / BYTES_PER_MIB) as f32;
                }
            }
        }

        adapters.push(RawGpuAdapter {
            name,
            vendor_id: desc.VendorId,
            is_software,
            luid,
            vram_total_mb,
            vram_used_mb,
            backend: "DXGI".to_string(),
        });
    }
    adapters
}

// ============================================================================
// NVML dynamic provider (`nvml.dll`, loaded once, zero link-time dependency)
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NvmlUtilization {
    gpu: u32,
    memory: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NvmlFieldValue {
    field_id: u32,
    scope_id: u32,
    timestamp: i64,
    latency_usec: i64,
    value_type: u32,
    nvml_return: i32,
    value: u64,
}

fn decode_nvml_power_field_w(fv: &NvmlFieldValue) -> Option<f32> {
    if fv.nvml_return != NVML_SUCCESS || fv.value_type != NVML_VALUE_TYPE_UNSIGNED_INT {
        return None;
    }
    let mw = fv.value as u32;
    (mw > 0 && mw < 2_000_000).then_some(mw as f32 / 1000.0)
}

fn select_primary_gpu_power_w(
    instant_w: Option<f32>,
    avg_w: Option<f32>,
    prefer_instant: bool,
) -> Option<f32> {
    if prefer_instant {
        instant_w.or(avg_w)
    } else {
        avg_w.or(instant_w)
    }
}

type NvmlInitFn = unsafe extern "system" fn() -> i32;
type NvmlShutdownFn = unsafe extern "system" fn() -> i32;
type NvmlDeviceGetCountFn = unsafe extern "system" fn(*mut u32) -> i32;
type NvmlDeviceGetHandleByIndexFn = unsafe extern "system" fn(u32, *mut usize) -> i32;
type NvmlDeviceGetNameFn = unsafe extern "system" fn(usize, *mut c_char, u32) -> i32;
type NvmlDeviceGetUtilizationRatesFn = unsafe extern "system" fn(usize, *mut NvmlUtilization) -> i32;
type NvmlDeviceGetTemperatureFn = unsafe extern "system" fn(usize, u32, *mut u32) -> i32;
type NvmlDeviceGetClockInfoFn = unsafe extern "system" fn(usize, u32, *mut u32) -> i32;
type NvmlDeviceGetPowerUsageFn = unsafe extern "system" fn(usize, *mut u32) -> i32;
type NvmlDeviceGetFieldValuesFn =
    unsafe extern "system" fn(usize, i32, *mut NvmlFieldValue) -> i32;
type NvmlDeviceGetPowerLimitFn = unsafe extern "system" fn(usize, *mut u32) -> i32;
type NvmlDeviceGetMemoryInfoFn = unsafe extern "system" fn(usize, *mut NvmlMemory) -> i32;
type NvmlDeviceGetFanSpeedFn = unsafe extern "system" fn(usize, *mut u32) -> i32;

struct NvmlDevice {
    handle: usize,
    name: String,
}

pub struct NvmlProvider {
    _lib: Library,
    shutdown_fn: Option<NvmlShutdownFn>,
    get_util: Option<NvmlDeviceGetUtilizationRatesFn>,
    get_temp: Option<NvmlDeviceGetTemperatureFn>,
    get_clock: Option<NvmlDeviceGetClockInfoFn>,
    get_power: Option<NvmlDeviceGetPowerUsageFn>,
    get_field_values: Option<NvmlDeviceGetFieldValuesFn>,
    get_enforced_power_limit: Option<NvmlDeviceGetPowerLimitFn>,
    get_power_limit: Option<NvmlDeviceGetPowerLimitFn>,
    get_memory: Option<NvmlDeviceGetMemoryInfoFn>,
    get_fan: Option<NvmlDeviceGetFanSpeedFn>,
    devices: Vec<NvmlDevice>,
}

impl NvmlProvider {
    pub fn try_load() -> Option<Self> {
        let candidates = [
            "nvml.dll",
            r"C:\Windows\System32\nvml.dll",
            r"C:\Program Files\NVIDIA Corporation\NVSMI\nvml.dll",
        ];
        let mut loaded = None;
        for path in candidates {
            if let Ok(lib) = unsafe { Library::new(path) } {
                loaded = Some(lib);
                break;
            }
        }
        let lib = loaded?;

        let init_fn = unsafe {
            lib.get::<NvmlInitFn>(b"nvmlInit_v2\0")
                .or_else(|_| lib.get::<NvmlInitFn>(b"nvmlInit\0"))
                .ok()
                .map(|s| *s)
        }?;
        if unsafe { init_fn() } != NVML_SUCCESS {
            return None;
        }

        let shutdown_fn = unsafe { lib.get::<NvmlShutdownFn>(b"nvmlShutdown\0").ok().map(|s| *s) };
        let get_count = unsafe {
            lib.get::<NvmlDeviceGetCountFn>(b"nvmlDeviceGetCount_v2\0")
                .or_else(|_| lib.get::<NvmlDeviceGetCountFn>(b"nvmlDeviceGetCount\0"))
                .ok()
                .map(|s| *s)
        };
        let get_handle = unsafe {
            lib.get::<NvmlDeviceGetHandleByIndexFn>(b"nvmlDeviceGetHandleByIndex_v2\0")
                .or_else(|_| lib.get::<NvmlDeviceGetHandleByIndexFn>(b"nvmlDeviceGetHandleByIndex\0"))
                .ok()
                .map(|s| *s)
        };
        let get_name = unsafe {
            lib.get::<NvmlDeviceGetNameFn>(b"nvmlDeviceGetName\0")
                .ok()
                .map(|s| *s)
        };
        let get_util = unsafe {
            lib.get::<NvmlDeviceGetUtilizationRatesFn>(b"nvmlDeviceGetUtilizationRates\0")
                .ok()
                .map(|s| *s)
        };
        let get_temp = unsafe {
            lib.get::<NvmlDeviceGetTemperatureFn>(b"nvmlDeviceGetTemperature\0")
                .ok()
                .map(|s| *s)
        };
        let get_clock = unsafe {
            lib.get::<NvmlDeviceGetClockInfoFn>(b"nvmlDeviceGetClockInfo\0")
                .ok()
                .map(|s| *s)
        };
        let get_power = unsafe {
            lib.get::<NvmlDeviceGetPowerUsageFn>(b"nvmlDeviceGetPowerUsage\0")
                .ok()
                .map(|s| *s)
        };
        let get_field_values = unsafe {
            lib.get::<NvmlDeviceGetFieldValuesFn>(b"nvmlDeviceGetFieldValues\0")
                .ok()
                .map(|s| *s)
        };
        let get_enforced_power_limit = unsafe {
            lib.get::<NvmlDeviceGetPowerLimitFn>(b"nvmlDeviceGetEnforcedPowerLimit\0")
                .ok()
                .map(|s| *s)
        };
        let get_power_limit = unsafe {
            lib.get::<NvmlDeviceGetPowerLimitFn>(b"nvmlDeviceGetPowerManagementLimit\0")
                .ok()
                .map(|s| *s)
        };
        let get_memory = unsafe {
            lib.get::<NvmlDeviceGetMemoryInfoFn>(b"nvmlDeviceGetMemoryInfo\0")
                .ok()
                .map(|s| *s)
        };
        let get_fan = unsafe {
            lib.get::<NvmlDeviceGetFanSpeedFn>(b"nvmlDeviceGetFanSpeed\0")
                .ok()
                .map(|s| *s)
        };

        let mut devices = Vec::new();
        if let (Some(count_fn), Some(handle_fn)) = (get_count, get_handle) {
            let mut count: u32 = 0;
            if unsafe { count_fn(&mut count) } == NVML_SUCCESS {
                for idx in 0..count {
                    let mut handle: usize = 0;
                    if unsafe { handle_fn(idx, &mut handle) } != NVML_SUCCESS || handle == 0 {
                        continue;
                    }
                    let mut name = String::new();
                    if let Some(name_fn) = get_name {
                        let mut buf = [0 as c_char; 96];
                        if unsafe { name_fn(handle, buf.as_mut_ptr(), buf.len() as u32) }
                            == NVML_SUCCESS
                        {
                            name = unsafe { CStr::from_ptr(buf.as_ptr()) }
                                .to_string_lossy()
                                .trim()
                                .to_string();
                        }
                    }
                    devices.push(NvmlDevice { handle, name });
                }
            }
        }

        if devices.is_empty() {
            if let Some(shutdown) = shutdown_fn {
                unsafe {
                    let _ = shutdown();
                }
            }
            return None;
        }

        Some(Self {
            _lib: lib,
            shutdown_fn,
            get_util,
            get_temp,
            get_clock,
            get_power,
            get_field_values,
            get_enforced_power_limit,
            get_power_limit,
            get_memory,
            get_fan,
            devices,
        })
    }

    /// Directly enumerate physical NVIDIA GPUs through NVML without loading DXGI or NVAPI.
    ///
    /// Returns only non-virtual devices for which at least one NVML metric succeeded so callers
    /// can cleanly fall back to DXGI if NVML returns no usable data.
    pub fn sample_devices(&self) -> Vec<GpuMetrics> {
        self.sample_devices_with_options(&GameDetectionConfig::default(), true)
    }

    pub fn sample_devices_with_config(&self, cfg: &GameDetectionConfig) -> Vec<GpuMetrics> {
        self.sample_devices_with_options(cfg, true)
    }

    pub fn sample_devices_with_options(
        &self,
        cfg: &GameDetectionConfig,
        prefer_instant_power: bool,
    ) -> Vec<GpuMetrics> {
        let mut out = Vec::new();
        for dev in &self.devices {
            if !dev.name.is_empty() && cfg.is_virtual_adapter_name(&dev.name) {
                continue;
            }
            let name = if dev.name.is_empty() {
                "NVIDIA GPU".to_string()
            } else {
                dev.name.clone()
            };
            let mut gpu = GpuMetrics {
                name,
                vendor: GpuVendor::Nvidia,
                is_virtual: false,
                luid: None,
                backend: "NVML".to_string(),
                ..Default::default()
            };
            if self.populate_metrics(dev, &mut gpu, prefer_instant_power) {
                out.push(gpu);
            }
        }
        out.sort_by(|a, b| {
            b.vram_total_mb
                .total_cmp(&a.vram_total_mb)
                .then_with(|| a.name.cmp(&b.name))
        });
        out
    }

    fn populate_metrics(
        &self,
        dev: &NvmlDevice,
        gpu: &mut GpuMetrics,
        prefer_instant_power: bool,
    ) -> bool {
        let mut touched = false;

        if let Some(f) = self.get_util {
            let mut util = NvmlUtilization::default();
            if unsafe { f(dev.handle, &mut util) } == NVML_SUCCESS {
                gpu.usage_pct = (util.gpu as f32).clamp(0.0, 100.0);
                touched = true;
            }
        }
        if let Some(f) = self.get_temp {
            let mut temp: u32 = 0;
            if unsafe { f(dev.handle, NVML_TEMPERATURE_GPU, &mut temp) } == NVML_SUCCESS
                && temp > 0
                && temp < 140
            {
                gpu.temp_c = Some(temp as f32);
                touched = true;
            }
        }
        if let Some(f) = self.get_clock {
            let mut gfx_mhz: u32 = 0;
            if unsafe { f(dev.handle, NVML_CLOCK_GRAPHICS, &mut gfx_mhz) } == NVML_SUCCESS
                && gfx_mhz > 0
            {
                gpu.clock_mhz = Some(gfx_mhz);
                touched = true;
            }
            let mut mem_mhz: u32 = 0;
            if unsafe { f(dev.handle, NVML_CLOCK_MEM, &mut mem_mhz) } == NVML_SUCCESS
                && mem_mhz > 0
            {
                gpu.mem_clock_mhz = Some(mem_mhz);
                touched = true;
            }
        }

        let mut avg_power_w = None;
        let mut instant_power_w = None;
        if let Some(f) = self.get_field_values {
            let mut values = [
                NvmlFieldValue {
                    field_id: NVML_FI_DEV_POWER_AVERAGE,
                    ..Default::default()
                },
                NvmlFieldValue {
                    field_id: NVML_FI_DEV_POWER_INSTANT,
                    ..Default::default()
                },
            ];
            if unsafe { f(dev.handle, values.len() as i32, values.as_mut_ptr()) } == NVML_SUCCESS {
                avg_power_w = decode_nvml_power_field_w(&values[0]);
                instant_power_w = decode_nvml_power_field_w(&values[1]);
            }
        }
        if avg_power_w.is_none() {
            if let Some(f) = self.get_power {
                let mut mw: u32 = 0;
                if unsafe { f(dev.handle, &mut mw) } == NVML_SUCCESS && mw > 0 && mw < 2_000_000 {
                    avg_power_w = Some(mw as f32 / 1000.0);
                }
            }
        }
        if avg_power_w.is_some() || instant_power_w.is_some() {
            gpu.power_avg_w = avg_power_w;
            gpu.power_instant_w = instant_power_w;
            gpu.power_w =
                select_primary_gpu_power_w(instant_power_w, avg_power_w, prefer_instant_power);
            touched = true;
        }

        let mut limit_mw: u32 = 0;
        let got_limit = self
            .get_enforced_power_limit
            .is_some_and(|f| unsafe { f(dev.handle, &mut limit_mw) } == NVML_SUCCESS && limit_mw > 0)
            || self
                .get_power_limit
                .is_some_and(|f| unsafe { f(dev.handle, &mut limit_mw) } == NVML_SUCCESS && limit_mw > 0);
        if got_limit && limit_mw < 2_000_000 {
            gpu.power_limit_w = Some(limit_mw as f32 / 1000.0);
            touched = true;
        }
        if let Some(f) = self.get_memory {
            let mut mem = NvmlMemory::default();
            if unsafe { f(dev.handle, &mut mem) } == NVML_SUCCESS && mem.total > 0 {
                gpu.vram_total_mb = (mem.total as f64 / BYTES_PER_MIB) as f32;
                gpu.vram_used_mb = (mem.used as f64 / BYTES_PER_MIB) as f32;
                gpu.vram_usage_pct = if gpu.vram_total_mb > 0.0 {
                    (gpu.vram_used_mb / gpu.vram_total_mb * 100.0).clamp(0.0, 100.0)
                } else {
                    0.0
                };
                touched = true;
            }
        }
        if let Some(f) = self.get_fan {
            let mut fan: u32 = 0;
            if unsafe { f(dev.handle, &mut fan) } == NVML_SUCCESS && fan <= 100 {
                gpu.fan_pct = Some(fan as f32);
                touched = true;
            }
        }

        if touched {
            gpu.backend = "NVML".to_string();
        }
        touched
    }

    fn find_device(&self, adapter_name: &str, nvidia_count: usize) -> Option<&NvmlDevice> {
        let target = adapter_name.to_ascii_lowercase();
        if let Some(dev) = self.devices.iter().find(|d| {
            let dn = d.name.to_ascii_lowercase();
            !dn.is_empty() && (dn == target || dn.contains(&target) || target.contains(&dn))
        }) {
            return Some(dev);
        }
        if self.devices.len() == 1 && nvidia_count == 1 {
            return self.devices.first();
        }
        None
    }

    pub fn enrich_with_power_pref(
        &mut self,
        adapters: &mut [GpuMetrics],
        prefer_instant_power: bool,
    ) {
        let nvidia_count = adapters
            .iter()
            .filter(|g| g.vendor == GpuVendor::Nvidia)
            .count();

        for gpu in adapters.iter_mut() {
            if gpu.vendor != GpuVendor::Nvidia {
                continue;
            }
            let Some(dev) = self.find_device(&gpu.name, nvidia_count) else {
                continue;
            };
            let _ = self.populate_metrics(dev, gpu, prefer_instant_power);
        }
    }
}

impl Drop for NvmlProvider {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown_fn {
            unsafe {
                let _ = shutdown();
            }
        }
    }
}

impl GpuProvider for NvmlProvider {
    fn name(&self) -> &'static str {
        "NVML"
    }

    fn enrich(&mut self, adapters: &mut [GpuMetrics]) {
        self.enrich_with_power_pref(adapters, true);
    }
    fn physical_device_count(&self, vendor: GpuVendor, name: &str) -> Option<usize> {
        if vendor != GpuVendor::Nvidia {
            return None;
        }
        let target = name.trim().to_ascii_lowercase();
        let exact = self
            .devices
            .iter()
            .filter(|d| {
                let dn = d.name.to_ascii_lowercase();
                !dn.is_empty() && (dn == target || dn.contains(&target) || target.contains(&dn))
            })
            .count();
        if exact > 0 {
            Some(exact)
        } else {
            Some(self.devices.len().max(1))
        }
    }
}

// ============================================================================
// NVAPI dynamic provider (`nvapi64.dll`, optional supplementary telemetry)
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NvGpuThermalSensor {
    controller: i32,
    default_min_temp: i32,
    default_max_temp: i32,
    current_temp: i32,
    target: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvGpuThermalSettingsV2 {
    version: u32,
    count: u32,
    sensor: [NvGpuThermalSensor; NVAPI_MAX_THERMAL_SENSORS],
}

impl Default for NvGpuThermalSettingsV2 {
    fn default() -> Self {
        Self {
            version: (size_of::<Self>() as u32) | (2 << 16),
            count: 0,
            sensor: [NvGpuThermalSensor::default(); NVAPI_MAX_THERMAL_SENSORS],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvGpuThermalSensorsV2 {
    version: u32,
    mask: u32,
    reserved: [i32; NVAPI_THERMAL_SENSOR_RESERVED_COUNT],
    temperatures: [i32; NVAPI_THERMAL_SENSOR_TEMPERATURE_COUNT],
}

impl NvGpuThermalSensorsV2 {
    fn with_mask(mask: u32) -> Self {
        Self {
            version: (size_of::<Self>() as u32) | (2 << 16),
            mask,
            reserved: [0; NVAPI_THERMAL_SENSOR_RESERVED_COUNT],
            temperatures: [0; NVAPI_THERMAL_SENSOR_TEMPERATURE_COUNT],
        }
    }
}

impl Default for NvGpuThermalSensorsV2 {
    fn default() -> Self {
        Self::with_mask(0)
    }
}

fn is_blackwell_gpu(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.contains("RTX 50") || upper.contains("BLACKWELL")
}

fn decode_nvapi_hotspot_c(sensors: &NvGpuThermalSensorsV2, gpu_name: &str) -> Option<f32> {
    if is_blackwell_gpu(gpu_name) {
        return None;
    }
    let raw = sensors.temperatures[1];
    if raw <= 0 {
        return None;
    }
    let temp_c = raw as f32 / 256.0;
    (temp_c.is_finite() && (1.0..=140.0).contains(&temp_c)).then_some(temp_c)
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NvGpuClockDomain {
    flags: u32,
    frequency_khz: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvGpuClockFrequenciesV2 {
    version: u32,
    clock_type: u32,
    domain: [NvGpuClockDomain; NVAPI_MAX_PUBLIC_CLOCKS],
}

impl Default for NvGpuClockFrequenciesV2 {
    fn default() -> Self {
        Self {
            version: (size_of::<Self>() as u32) | (2 << 16),
            clock_type: 0, // NV_GPU_CLOCK_FREQUENCIES_CURRENT_FREQ
            domain: [NvGpuClockDomain::default(); NVAPI_MAX_PUBLIC_CLOCKS],
        }
    }
}

type NvApiQueryInterfaceFn = unsafe extern "system" fn(u32) -> *const c_void;
type NvApiInitFn = unsafe extern "system" fn() -> i32;
type NvApiUnloadFn = unsafe extern "system" fn() -> i32;
type NvApiEnumPhysicalGpusFn = unsafe extern "system" fn(*mut usize, *mut u32) -> i32;
type NvApiGpuGetFullNameFn = unsafe extern "system" fn(usize, *mut c_char) -> i32;
type NvApiGpuGetThermalSettingsFn =
    unsafe extern "system" fn(usize, u32, *mut NvGpuThermalSettingsV2) -> i32;
type NvApiGpuGetThermalSensorsFn =
    unsafe extern "system" fn(usize, *mut NvGpuThermalSensorsV2) -> i32;
type NvApiGpuGetAllClockFrequenciesFn =
    unsafe extern "system" fn(usize, *mut NvGpuClockFrequenciesV2) -> i32;
type NvApiGpuGetTachReadingFn = unsafe extern "system" fn(usize, *mut u32) -> i32;

/// Return `true` when `NvAPI_GPU_GetTachReading` reports an unsupported hardware/EC error code.
#[inline]
pub fn is_nvapi_tach_unsupported(rc: i32) -> bool {
    matches!(rc, NVAPI_NOT_SUPPORTED | NVAPI_NO_IMPLEMENTATION)
}

/// Parse a PDH `\GPU Engine(*)` instance name into `(adapter_luid, engtype_lower)`.
///
/// Uses `rsplit_once("_engtype_")` so suffixes containing underscores (e.g. `security_1`,
/// `video_decode`) are preserved intact rather than truncated.
pub fn parse_gpu_engine_instance(name: &str) -> Option<(i64, String)> {
    let lower = name.trim().to_ascii_lowercase();
    let (prefix, engtype) = lower.rsplit_once("_engtype_")?;
    if engtype.is_empty() {
        return None;
    }

    let luid_start = prefix.find("_luid_0x")?;
    let after_luid = &prefix[luid_start + "_luid_0x".len()..];
    let (high_str, rest) = after_luid.split_once('_')?;
    let after_low_prefix = rest.strip_prefix("0x")?;
    let low_str = after_low_prefix
        .split_once('_')
        .map_or(after_low_prefix, |(low, _)| low);

    let high = u32::from_str_radix(high_str, 16).ok()?;
    let low = u32::from_str_radix(low_str, 16).ok()?;
    let luid = ((high as i32 as i64) << 32) | (low as i64);
    Some((luid, engtype.to_string()))
}

/// Aggregate `(luid, engtype, pct)` engine samples into per-LUID total utilization (`0.0..=100.0`).
///
/// Mirrors Windows Task Manager semantics: sum across PIDs per `(luid, engtype_lower)`, then take
/// the maximum engine sum for each `luid`.
pub fn aggregate_gpu_engine_utilization(samples: &[(i64, &str, f64)]) -> HashMap<i64, f32> {
    let mut totals: HashMap<(i64, String), f64> = HashMap::new();
    for &(luid, engtype, pct) in samples {
        if !pct.is_finite() || pct < 0.0 || engtype.is_empty() {
            continue;
        }
        *totals
            .entry((luid, engtype.to_ascii_lowercase()))
            .or_insert(0.0) += pct;
    }
    let mut per_luid: HashMap<i64, f32> = HashMap::new();
    for ((luid, _), sum) in totals {
        let clamped = sum.clamp(0.0, 100.0) as f32;
        per_luid
            .entry(luid)
            .and_modify(|prev| *prev = prev.max(clamped))
            .or_insert(clamped);
    }
    per_luid
}

/// Non-admin PDH fallback collector for `\GPU Engine(*)\Utilization Percentage` (AMD/Intel/Other).
struct PdhGpuEngineCollector {
    query: OwnedPdhQuery,
    counter: usize,
    array_buf: Vec<u64>,
    name_scratch: String,
    totals: HashMap<(i64, String), f64>,
    per_luid: HashMap<i64, f32>,
    has_baseline: bool,
    primed_at: Option<Instant>,
}

impl PdhGpuEngineCollector {
    fn open() -> Option<Self> {
        let query = OwnedPdhQuery::open()?;
        let counter = query.add_english_counter(PDH_GPU_ENGINE_UTIL_PATH)?;
        let has_baseline = query.collect();
        let primed_at = has_baseline.then(Instant::now);
        Some(Self {
            query,
            counter,
            array_buf: Vec::with_capacity(PDH_ARRAY_INIT_U64_LEN),
            name_scratch: String::with_capacity(96),
            totals: HashMap::with_capacity(32),
            per_luid: HashMap::with_capacity(4),
            has_baseline,
            primed_at,
        })
    }

    fn fill_usage(&mut self, adapters: &mut [GpuMetrics]) {
        if !self.query.collect() {
            return;
        }
        if !self.has_baseline {
            self.has_baseline = true;
            self.primed_at = Some(Instant::now());
            return;
        }
        if !self
            .primed_at
            .is_some_and(|t| t.elapsed() >= PDH_MIN_PRIME_DELAY)
        {
            return;
        }
        let Some((item_count, used_bytes)) = self.query.get_formatted_array_with_flags(
            self.counter,
            PDH_FMT_DOUBLE | PDH_FMT_NOCAP100,
            &mut self.array_buf,
        ) else {
            return;
        };

        let base = self.array_buf.as_ptr() as *const u8;
        // SAFETY: `used_bytes <= array_buf.len() * size_of::<u64>()` and `item_count * size_of::<Item>() <= used_bytes`.
        let buf_end = unsafe { base.add(used_bytes) };
        let items = unsafe {
            std::slice::from_raw_parts(base as *const PdhFmtCounterValueItemW, item_count)
        };

        self.totals.clear();
        for item in items {
            if !is_valid_pdh_status(item.fmt_value.c_status) {
                continue;
            }
            let val = item.fmt_value.double_value;
            if !val.is_finite() || val < 0.0 {
                continue;
            }
            read_wide_cstr_bounded(item.sz_name, base, buf_end, &mut self.name_scratch);
            let Some((luid, engtype)) = parse_gpu_engine_instance(&self.name_scratch) else {
                continue;
            };
            *self.totals.entry((luid, engtype)).or_insert(0.0) += val;
        }

        self.per_luid.clear();
        for (&(luid, _), &sum) in &self.totals {
            let clamped = sum.clamp(0.0, 100.0) as f32;
            self.per_luid
                .entry(luid)
                .and_modify(|prev| *prev = prev.max(clamped))
                .or_insert(clamped);
        }

        for gpu in adapters.iter_mut() {
            if gpu.is_virtual || gpu.usage_pct > 0.0 {
                continue;
            }
            if let Some(luid) = gpu.luid {
                if let Some(&usage) = self.per_luid.get(&luid) {
                    gpu.usage_pct = usage;
                }
            }
        }
    }
}

struct NvapiDevice {
    handle: usize,
    name: String,
    thermal_sensors_mask: u32,
    tach_supported: bool,
}

pub struct NvapiProvider {
    _lib: Library,
    unload_fn: Option<NvApiUnloadFn>,
    get_thermal: Option<NvApiGpuGetThermalSettingsFn>,
    get_thermal_sensors: Option<NvApiGpuGetThermalSensorsFn>,
    get_clocks: Option<NvApiGpuGetAllClockFrequenciesFn>,
    get_tach: Option<NvApiGpuGetTachReadingFn>,
    devices: Vec<NvapiDevice>,
}

impl NvapiProvider {
    pub fn try_load() -> Option<Self> {
        let candidates = ["nvapi64.dll", r"C:\Windows\System32\nvapi64.dll"];
        let mut loaded = None;
        for path in candidates {
            if let Ok(lib) = unsafe { Library::new(path) } {
                loaded = Some(lib);
                break;
            }
        }
        let lib = loaded?;
        let query_iface = unsafe {
            lib.get::<NvApiQueryInterfaceFn>(b"nvapi_QueryInterface\0")
                .ok()
                .map(|s| *s)
        }?;

        let init_fn: NvApiInitFn = resolve_nvapi_fn(query_iface, NVAPI_ID_INITIALIZE)?;
        if unsafe { init_fn() } != NVAPI_OK {
            return None;
        }

        let unload_fn: Option<NvApiUnloadFn> = resolve_nvapi_fn(query_iface, NVAPI_ID_UNLOAD);
        let enum_gpus: Option<NvApiEnumPhysicalGpusFn> =
            resolve_nvapi_fn(query_iface, NVAPI_ID_ENUM_PHYSICAL_GPUS);
        let get_name: Option<NvApiGpuGetFullNameFn> =
            resolve_nvapi_fn(query_iface, NVAPI_ID_GPU_GET_FULL_NAME);
        let get_thermal: Option<NvApiGpuGetThermalSettingsFn> =
            resolve_nvapi_fn(query_iface, NVAPI_ID_GPU_GET_THERMAL_SETTINGS);
        let get_thermal_sensors: Option<NvApiGpuGetThermalSensorsFn> =
            resolve_nvapi_fn(query_iface, NVAPI_ID_GPU_GET_THERMAL_SENSORS);
        let get_clocks: Option<NvApiGpuGetAllClockFrequenciesFn> =
            resolve_nvapi_fn(query_iface, NVAPI_ID_GPU_GET_ALL_CLOCK_FREQUENCIES);
        let get_tach: Option<NvApiGpuGetTachReadingFn> =
            resolve_nvapi_fn(query_iface, NVAPI_ID_GPU_GET_TACH_READING);

        let mut devices = Vec::new();
        if let Some(enum_fn) = enum_gpus {
            let mut handles = [0usize; NVAPI_MAX_PHYSICAL_GPUS];
            let mut count: u32 = 0;
            if unsafe { enum_fn(handles.as_mut_ptr(), &mut count) } == NVAPI_OK {
                for &handle in handles.iter().take((count as usize).min(NVAPI_MAX_PHYSICAL_GPUS)) {
                    if handle == 0 {
                        continue;
                    }
                    let mut name = String::new();
                    if let Some(name_fn) = get_name {
                        let mut buf = [0 as c_char; 64];
                        if unsafe { name_fn(handle, buf.as_mut_ptr()) } == NVAPI_OK {
                            name = unsafe { CStr::from_ptr(buf.as_ptr()) }
                                .to_string_lossy()
                                .trim()
                                .to_string();
                        }
                    }
                    let thermal_sensors_mask =
                        get_thermal_sensors.map_or(0, |f| probe_thermal_sensors_mask(f, handle));
                    devices.push(NvapiDevice {
                        handle,
                        name,
                        thermal_sensors_mask,
                        tach_supported: true,
                    });
                }
            }
        }

        if devices.is_empty() {
            if let Some(unload) = unload_fn {
                unsafe {
                    let _ = unload();
                }
            }
            return None;
        }

        Some(Self {
            _lib: lib,
            unload_fn,
            get_thermal,
            get_thermal_sensors,
            get_clocks,
            get_tach,
            devices,
        })
    }

    /// Lightweight enrichment used on the NVML-first fast path.
    ///
    /// Calls `NvAPI_GPU_GetThermalSensors (0x65FE3AAD)` for Hotspot temperature and optional
    /// `NvAPI_GPU_GetTachReading (0x5F608315)` for desktop NVIDIA fan RPM (with one-shot
    /// `tach_supported` fuse on `-104 NVAPI_NOT_SUPPORTED`) without touching DXGI/D3D11 or
    /// overwriting the primary `backend` label.
    pub fn enrich_hotspot_only(&mut self, adapters: &mut [GpuMetrics]) {
        if self.get_thermal_sensors.is_none() && self.get_tach.is_none() {
            return;
        }
        let nvidia_count = adapters
            .iter()
            .filter(|g| g.vendor == GpuVendor::Nvidia)
            .count();

        for gpu in adapters.iter_mut() {
            if gpu.vendor != GpuVendor::Nvidia {
                continue;
            }
            let Some(dev_idx) = self.find_device_idx(&gpu.name, nvidia_count) else {
                continue;
            };
            let handle = self.devices[dev_idx].handle;
            let mask = self.devices[dev_idx].thermal_sensors_mask;

            if gpu.hotspot_temp_c.is_none() && mask != 0 && !is_blackwell_gpu(&gpu.name) {
                if let Some(get_sensors) = self.get_thermal_sensors {
                    let mut sensors = NvGpuThermalSensorsV2::with_mask(mask);
                    if unsafe { get_sensors(handle, &mut sensors) } == NVAPI_OK {
                        if let Some(hotspot) = decode_nvapi_hotspot_c(&sensors, &gpu.name) {
                            gpu.hotspot_temp_c = Some(hotspot);
                        }
                    }
                }
            }

            if gpu.fan_rpm.is_none() && self.devices[dev_idx].tach_supported {
                if let Some(get_tach) = self.get_tach {
                    let mut rpm: u32 = 0;
                    let rc = unsafe { get_tach(handle, &mut rpm) };
                    if rc == NVAPI_OK && (1..20_000).contains(&rpm) {
                        gpu.fan_rpm = Some(rpm);
                    } else if is_nvapi_tach_unsupported(rc) {
                        self.devices[dev_idx].tach_supported = false;
                    }
                }
            }
        }
    }

    fn find_device_idx(&self, adapter_name: &str, nvidia_count: usize) -> Option<usize> {
        let target = adapter_name.to_ascii_lowercase();
        if let Some(idx) = self.devices.iter().position(|d| {
            let dn = d.name.to_ascii_lowercase();
            !dn.is_empty() && (dn == target || dn.contains(&target) || target.contains(&dn))
        }) {
            return Some(idx);
        }
        if self.devices.len() == 1 && nvidia_count == 1 {
            return Some(0);
        }
        None
    }
}

unsafe fn transmute_nvapi<T: Copy>(ptr: *const c_void) -> T {
    debug_assert_eq!(size_of::<T>(), size_of::<*const c_void>());
    std::mem::transmute_copy(&ptr)
}

fn resolve_nvapi_fn<T: Copy>(query: NvApiQueryInterfaceFn, id: u32) -> Option<T> {
    let ptr = unsafe { query(id) };
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { transmute_nvapi(ptr) })
    }
}

fn probe_thermal_sensors_mask(get_sensors: NvApiGpuGetThermalSensorsFn, handle: usize) -> u32 {
    let mut best_mask = 0u32;
    for bit in 0..32u32 {
        let test_mask = 1u32 << bit;
        let mut sensors = NvGpuThermalSensorsV2::with_mask(test_mask);
        if unsafe { get_sensors(handle, &mut sensors) } == NVAPI_OK {
            best_mask |= test_mask;
        } else {
            break;
        }
    }
    best_mask
}

impl Drop for NvapiProvider {
    fn drop(&mut self) {
        if let Some(unload) = self.unload_fn {
            unsafe {
                let _ = unload();
            }
        }
    }
}

impl GpuProvider for NvapiProvider {
    fn name(&self) -> &'static str {
        "NVAPI"
    }

    fn enrich(&mut self, adapters: &mut [GpuMetrics]) {
        let nvidia_count = adapters
            .iter()
            .filter(|g| g.vendor == GpuVendor::Nvidia)
            .count();

        for gpu in adapters.iter_mut() {
            if gpu.vendor != GpuVendor::Nvidia {
                continue;
            }
            let Some(dev_idx) = self.find_device_idx(&gpu.name, nvidia_count) else {
                continue;
            };
            let handle = self.devices[dev_idx].handle;
            let mask = self.devices[dev_idx].thermal_sensors_mask;
            let mut supplemented = false;

            if gpu.temp_c.is_none() {
                if let Some(f) = self.get_thermal {
                    let mut settings = NvGpuThermalSettingsV2::default();
                    if unsafe { f(handle, NVAPI_THERMAL_TARGET_ALL as u32, &mut settings) }
                        == NVAPI_OK
                    {
                        for sensor in settings
                            .sensor
                            .iter()
                            .take((settings.count as usize).min(NVAPI_MAX_THERMAL_SENSORS))
                        {
                            if sensor.target == 1 && (1..140).contains(&sensor.current_temp) {
                                gpu.temp_c = Some(sensor.current_temp as f32);
                                supplemented = true;
                                break;
                            }
                        }
                    }
                }
            }

            if gpu.hotspot_temp_c.is_none() && mask != 0 && !is_blackwell_gpu(&gpu.name) {
                if let Some(f) = self.get_thermal_sensors {
                    let mut sensors = NvGpuThermalSensorsV2::with_mask(mask);
                    if unsafe { f(handle, &mut sensors) } == NVAPI_OK {
                        if let Some(hotspot) = decode_nvapi_hotspot_c(&sensors, &gpu.name) {
                            gpu.hotspot_temp_c = Some(hotspot);
                            supplemented = true;
                        }
                    }
                }
            }

            if gpu.clock_mhz.is_none() || gpu.mem_clock_mhz.is_none() {
                if let Some(f) = self.get_clocks {
                    let mut clocks = NvGpuClockFrequenciesV2::default();
                    if unsafe { f(handle, &mut clocks) } == NVAPI_OK {
                        if gpu.clock_mhz.is_none() {
                            let gfx = clocks.domain[NVAPI_CLOCK_DOMAIN_GRAPHICS];
                            if (gfx.flags & 1) != 0 && gfx.frequency_khz > 0 {
                                let mhz = gfx.frequency_khz / 1000;
                                if (50..=6000).contains(&mhz) {
                                    gpu.clock_mhz = Some(mhz);
                                    supplemented = true;
                                }
                            }
                        }
                        if gpu.mem_clock_mhz.is_none() {
                            let mem = clocks.domain[NVAPI_CLOCK_DOMAIN_MEMORY];
                            if (mem.flags & 1) != 0 && mem.frequency_khz > 0 {
                                let mhz = mem.frequency_khz / 1000;
                                if (50..=15_000).contains(&mhz) {
                                    gpu.mem_clock_mhz = Some(mhz);
                                    supplemented = true;
                                }
                            }
                        }
                    }
                }
            }

            if gpu.fan_rpm.is_none() && self.devices[dev_idx].tach_supported {
                if let Some(f) = self.get_tach {
                    let mut rpm: u32 = 0;
                    let rc = unsafe { f(handle, &mut rpm) };
                    if rc == NVAPI_OK && (1..20_000).contains(&rpm) {
                        gpu.fan_rpm = Some(rpm);
                        supplemented = true;
                    } else if is_nvapi_tach_unsupported(rc) {
                        self.devices[dev_idx].tach_supported = false;
                    }
                }
            }

            if supplemented {
                gpu.backend = if gpu.backend.is_empty() || gpu.backend == "DXGI" {
                    "NVAPI".to_string()
                } else if !gpu.backend.contains("NVAPI") {
                    format!("{}+NVAPI", gpu.backend)
                } else {
                    gpu.backend.clone()
                };
            }
        }
    }
    fn physical_device_count(&self, vendor: GpuVendor, name: &str) -> Option<usize> {
        if vendor != GpuVendor::Nvidia {
            return None;
        }
        let target = name.trim().to_ascii_lowercase();
        let exact = self
            .devices
            .iter()
            .filter(|d| {
                let dn = d.name.to_ascii_lowercase();
                !dn.is_empty() && (dn == target || dn.contains(&target) || target.contains(&dn))
            })
            .count();
        if exact > 0 {
            Some(exact)
        } else {
            Some(self.devices.len().max(1))
        }
    }
}

/// Return non-virtual NVML devices directly when at least one is available, otherwise invoke
/// `dxgi_fallback` without eagerly initializing DXGI/NVAPI in the fast path.
pub(crate) fn select_nvml_first<F>(
    nvml_devices: Vec<GpuMetrics>,
    game_detection: &GameDetectionConfig,
    dxgi_fallback: F,
) -> Vec<GpuMetrics>
where
    F: FnOnce() -> Vec<GpuMetrics>,
{
    let mut direct: Vec<GpuMetrics> = nvml_devices
        .into_iter()
        .filter(|g| !g.is_virtual && !game_detection.is_virtual_adapter_name(&g.name))
        .collect();
    if !direct.is_empty() {
        direct.sort_by(|a, b| {
            b.vram_total_mb
                .total_cmp(&a.vram_total_mb)
                .then_with(|| a.name.cmp(&b.name))
        });
        return direct;
    }

    dxgi_fallback()
}

/// NVML-first GPU collector avoiding `CreateDXGIFactory1` and full D3D driver stacks.
///
/// Both `nvml.dll` and `nvapi64.dll` are lazily loaded on the first active `sample()` call (not
/// inside `new()` / `new_with_sensor_config()`), saving ~25 MB on cold minimized launches.
/// On NVIDIA GPUs, optionally loads lightweight `nvapi64.dll` strictly for Hotspot temperature
/// and optional desktop fan tach reading (with `-104` one-shot fuse) when
/// `SensorConfig::effective_gpu_ext_sensors_enabled()` is `true`. Only falls back to
/// `CreateDXGIFactory1` + non-admin PDH `\GPU Engine(*)\Utilization Percentage` when NVML is
/// unavailable or yields zero usable physical GPUs.
pub struct GpuCollector {
    game_detection: GameDetectionConfig,
    idle_sleep_enabled: bool,
    sensor_config: SensorConfig,
    nvml_load_attempted: bool,
    nvml: Option<NvmlProvider>,
    nvapi_load_attempted: bool,
    nvapi: Option<NvapiProvider>,
    pdh_gpu_load_attempted: bool,
    pdh_gpu: Option<PdhGpuEngineCollector>,
    last_debug_log: Option<Instant>,
}

impl GpuCollector {
    pub fn new(game_detection: GameDetectionConfig, idle_sleep_enabled: bool) -> Self {
        Self::new_with_sensor_config(game_detection, idle_sleep_enabled, SensorConfig::default())
    }

    pub fn new_with_sensor_config(
        game_detection: GameDetectionConfig,
        idle_sleep_enabled: bool,
        sensor_config: SensorConfig,
    ) -> Self {
        Self {
            game_detection,
            idle_sleep_enabled,
            sensor_config,
            nvml_load_attempted: false,
            nvml: None,
            nvapi_load_attempted: false,
            nvapi: None,
            pdh_gpu_load_attempted: false,
            pdh_gpu: None,
            last_debug_log: None,
        }
    }

    pub fn sensor_config(&self) -> &SensorConfig {
        &self.sensor_config
    }

    /// Apply updated `SensorConfig` flags immediately (unloading `nvapi64` when extended GPU
    /// sensors are disabled).
    pub fn apply_sensor_config(&mut self, cfg: &SensorConfig) {
        let prev_ext = self.sensor_config.effective_gpu_ext_sensors_enabled();
        let prev_instant = self.sensor_config.prefer_instant_gpu_power;
        let prev_debug = self.sensor_config.debug_mode;
        self.sensor_config = cfg.clone();

        let ext_enabled = cfg.effective_gpu_ext_sensors_enabled();
        if !ext_enabled {
            let released = self.nvapi.take().is_some();
            self.nvapi_load_attempted = false;
            if released || prev_ext || cfg.debug_mode || prev_debug {
                tracing::info!(
                    released_nvapi = released,
                    "GPU extended sensors (NVAPI hotspot) disabled by configuration"
                );
            }
        } else if !prev_ext {
            self.nvapi_load_attempted = false;
            if cfg.debug_mode || prev_debug {
                tracing::info!("GPU extended sensors (NVAPI hotspot) enabled by configuration");
            }
        }

        if prev_instant != cfg.prefer_instant_gpu_power && (cfg.debug_mode || prev_debug) {
            tracing::info!(
                prefer_instant_gpu_power = cfg.prefer_instant_gpu_power,
                "GPU primary power reporting mode updated"
            );
        }
    }

    pub fn loaded_providers(&self) -> Vec<&'static str> {
        let mut names = Vec::new();
        if self.nvml.is_some() {
            names.push("NVML");
        }
        if self.nvapi.is_some() {
            names.push("NVAPI");
        }
        names
    }

    pub fn sample(&mut self) -> Vec<GpuMetrics> {
        let now = Instant::now();
        let prefer_instant_power = self.sensor_config.prefer_instant_gpu_power;
        let ext_sensors_enabled = self.sensor_config.effective_gpu_ext_sensors_enabled();

        if !self.nvml_load_attempted {
            self.nvml_load_attempted = true;
            self.nvml = NvmlProvider::try_load();
        }

        if !ext_sensors_enabled && self.nvapi.take().is_some() {
            self.nvapi_load_attempted = false;
        }

        let nvml_direct = self
            .nvml
            .as_ref()
            .map(|p| p.sample_devices_with_options(&self.game_detection, prefer_instant_power))
            .unwrap_or_default();

        let game_detection = &self.game_detection;
        let nvml = &mut self.nvml;
        let nvapi_load_attempted = &mut self.nvapi_load_attempted;
        let nvapi = &mut self.nvapi;
        let pdh_gpu_load_attempted = &mut self.pdh_gpu_load_attempted;
        let pdh_gpu = &mut self.pdh_gpu;

        let mut used_nvml_fast_path = true;
        let mut gpus = select_nvml_first(nvml_direct, game_detection, || {
            used_nvml_fast_path = false;
            let raw = enumerate_dxgi_adapters();
            let marked = build_gpu_metrics_from_raw(&raw, game_detection);
            let mut real = filter_real_gpus_with_limit(&marked, |vendor, name| {
                nvml.as_ref()
                    .and_then(|p| p.physical_device_count(vendor, name))
            });

            if let Some(p) = nvml.as_mut() {
                p.enrich_with_power_pref(&mut real, prefer_instant_power);
            }

            if ext_sensors_enabled && real.iter().any(|g| g.vendor == GpuVendor::Nvidia) {
                if !*nvapi_load_attempted {
                    *nvapi_load_attempted = true;
                    *nvapi = NvapiProvider::try_load();
                }
                if let Some(p) = nvapi.as_mut() {
                    p.enrich(&mut real);
                }
            }

            if real
                .iter()
                .any(|g| !g.is_virtual && g.usage_pct == 0.0 && g.luid.is_some())
            {
                if !*pdh_gpu_load_attempted {
                    *pdh_gpu_load_attempted = true;
                    *pdh_gpu = PdhGpuEngineCollector::open();
                }
                if let Some(pdh) = pdh_gpu.as_mut() {
                    pdh.fill_usage(&mut real);
                }
            }
            real
        });

        if used_nvml_fast_path
            && ext_sensors_enabled
            && gpus.iter().any(|g| g.vendor == GpuVendor::Nvidia)
        {
            if !*nvapi_load_attempted {
                *nvapi_load_attempted = true;
                *nvapi = NvapiProvider::try_load();
            }
            if let Some(p) = nvapi.as_mut() {
                p.enrich_hotspot_only(&mut gpus);
            }
        }

        if self.sensor_config.debug_mode
            && self
                .last_debug_log
                .is_none_or(|last| now.saturating_duration_since(last) >= DEBUG_LOG_INTERVAL)
        {
            self.last_debug_log = Some(now);
            let primary = gpus.first();
            tracing::debug!(
                gpu_count = gpus.len(),
                nvml_fast_path = used_nvml_fast_path,
                ext_sensors_enabled,
                prefer_instant_power,
                nvapi_loaded = self.nvapi.is_some(),
                primary_backend = primary.map(|g| g.backend.as_str()).unwrap_or("none"),
                primary_power_w = ?primary.and_then(|g| g.power_w),
                primary_hotspot_c = ?primary.and_then(|g| g.hotspot_temp_c),
                "gpu sensor debug summary"
            );
        }

        gpus
    }
}

impl MetricSource for GpuCollector {
    fn name(&self) -> &'static str {
        "gpu"
    }

    fn min_interval(&self, mode: PowerMode) -> Option<Duration> {
        match mode {
            PowerMode::DesktopVisible | PowerMode::InGameOverlay => Some(Duration::ZERO),
            PowerMode::TrayIdle => {
                if self.idle_sleep_enabled {
                    None
                } else {
                    Some(Duration::from_secs(5))
                }
            }
        }
    }

    fn refresh(&mut self, _now: Instant, _mode: PowerMode, snapshot: &mut MetricsSnapshot) {
        snapshot.gpus = self.sample();
    }

    fn update_sensor_config(&mut self, cfg: &SensorConfig) {
        self.apply_sensor_config(cfg);
    }

    fn update_intervals(&mut self, _slow_interval: Duration, idle_sleep_enabled: bool) {
        self.idle_sleep_enabled = idle_sleep_enabled;
    }

    /// Release `nvapi64.dll` (~6.15 MB) and any PDH `\GPU Engine(*)` query handle for deep idle.
    ///
    /// `nvml.dll` is intentionally retained once loaded because repeated `nvmlShutdown` +
    /// `FreeLibrary` cycles can leak internal driver handles or stall/crash on certain NVIDIA
    /// driver builds; cold minimized launches avoid mapping `nvml.dll` via lazy initialization.
    fn release_idle_resources(&mut self) {
        let released_nvapi = self.nvapi.take().is_some();
        self.nvapi_load_attempted = false;
        let released_pdh = self.pdh_gpu.take().is_some();
        self.pdh_gpu_load_attempted = false;
        if (released_nvapi || released_pdh) && self.sensor_config.debug_mode {
            tracing::debug!(released_nvapi, released_pdh, "released GPU idle resources");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_virtual_adapters_and_orders_discrete_first() {
        let cfg = GameDetectionConfig::default();
        let raw = vec![
            RawGpuAdapter {
                name: "GameViewer Virtual Display Adapter".into(),
                vendor_id: 0x0000,
                is_software: false,
                luid: Some(1),
                vram_total_mb: 0.0,
                vram_used_mb: 0.0,
                backend: "DXGI".into(),
            },
            RawGpuAdapter {
                name: "Intel(R) Iris(R) Xe Graphics".into(),
                vendor_id: 0x8086,
                is_software: false,
                luid: Some(2),
                vram_total_mb: 128.0,
                vram_used_mb: 64.0,
                backend: "DXGI".into(),
            },
            RawGpuAdapter {
                name: "MuMu Virtual Display".into(),
                vendor_id: 0x1234,
                is_software: false,
                luid: Some(3),
                vram_total_mb: 0.0,
                vram_used_mb: 0.0,
                backend: "DXGI".into(),
            },
            RawGpuAdapter {
                name: "Zako HDR Display".into(),
                vendor_id: 0x5678,
                is_software: false,
                luid: Some(4),
                vram_total_mb: 0.0,
                vram_used_mb: 0.0,
                backend: "DXGI".into(),
            },
            RawGpuAdapter {
                name: "Microsoft Basic Render Driver".into(),
                vendor_id: 0x1414,
                is_software: true,
                luid: Some(5),
                vram_total_mb: 0.0,
                vram_used_mb: 0.0,
                backend: "DXGI".into(),
            },
            RawGpuAdapter {
                name: "NVIDIA GeForce RTX 3060 Laptop GPU".into(),
                vendor_id: 0x10DE,
                is_software: false,
                luid: Some(6),
                vram_total_mb: 6144.0,
                vram_used_mb: 1536.0,
                backend: "DXGI".into(),
            },
        ];

        let marked = build_gpu_metrics_from_raw(&raw, &cfg);
        assert_eq!(marked.iter().filter(|g| g.is_virtual).count(), 4);

        let real = filter_real_gpus(&marked);
        assert_eq!(real.len(), 2);
        assert_eq!(real[0].name, "NVIDIA GeForce RTX 3060 Laptop GPU");
        assert_eq!(real[0].vendor, GpuVendor::Nvidia);
        assert!((real[0].vram_usage_pct - 25.0).abs() < 0.01);
        assert_eq!(real[1].name, "Intel(R) Iris(R) Xe Graphics");
        assert_eq!(real[1].vendor, GpuVendor::Intel);
    }

    #[test]
    fn deduplicates_identical_luids() {
        let cfg = GameDetectionConfig::default();
        let raw = vec![
            RawGpuAdapter {
                name: "NVIDIA GeForce RTX 3060 Laptop GPU".into(),
                vendor_id: 0x10DE,
                is_software: false,
                luid: Some(42),
                vram_total_mb: 6144.0,
                vram_used_mb: 512.0,
                backend: "DXGI".into(),
            },
            RawGpuAdapter {
                name: "NVIDIA GeForce RTX 3060 Laptop GPU".into(),
                vendor_id: 0x10DE,
                is_software: false,
                luid: Some(42),
                vram_total_mb: 6144.0,
                vram_used_mb: 512.0,
                backend: "DXGI".into(),
            },
        ];
        let marked = build_gpu_metrics_from_raw(&raw, &cfg);
        assert_eq!(marked.len(), 1);
    }

    #[test]
    fn collapses_idd_cloned_adapters_while_preserving_multi_gpu() {
        let cfg = GameDetectionConfig::default();
        let raw: Vec<RawGpuAdapter> = (1..=4)
            .map(|luid| RawGpuAdapter {
                name: "NVIDIA GeForce RTX 3060 Laptop GPU".into(),
                vendor_id: 0x10DE,
                is_software: false,
                luid: Some(luid),
                vram_total_mb: 5994.0,
                vram_used_mb: if luid == 2 { 512.0 } else { 0.0 },
                backend: "DXGI".into(),
            })
            .collect();
        let marked = build_gpu_metrics_from_raw(&raw, &cfg);

        // Single physical GPU (3 IDD clones) -> collapsed to 1, preferring the one with usage.
        let single = filter_real_gpus_with_limit(&marked, |_, _| Some(1));
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].luid, Some(2));

        // Dual physical identical GPUs -> preserves 2 entries.
        let dual = filter_real_gpus_with_limit(&marked, |_, _| Some(2));
        assert_eq!(dual.len(), 2);
    }

    #[test]
    fn nvml_first_skips_dxgi_and_nvapi_and_filters_virtual_names() {
        let cfg = GameDetectionConfig::default();
        let nvml_sample = vec![
            GpuMetrics {
                name: "GameViewer Virtual Display Adapter".into(),
                vendor: GpuVendor::Nvidia,
                is_virtual: false,
                vram_total_mb: 0.0,
                backend: "NVML".into(),
                ..Default::default()
            },
            GpuMetrics {
                name: "NVIDIA GeForce RTX 3060 Laptop GPU".into(),
                vendor: GpuVendor::Nvidia,
                is_virtual: false,
                vram_total_mb: 6144.0,
                vram_used_mb: 1500.0,
                backend: "NVML".into(),
                ..Default::default()
            },
        ];

        let mut fallback_called = false;
        let res = select_nvml_first(nvml_sample, &cfg, || {
            fallback_called = true;
            Vec::new()
        });
        assert!(!fallback_called, "DXGI/NVAPI fallback must not run when NVML returns >=1 real GPU");
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].name, "NVIDIA GeForce RTX 3060 Laptop GPU");
        assert_eq!(res[0].backend, "NVML");

        // Fallback path: NVML returns empty -> DXGI fallback runs and filters virtual adapters.
        let mut dxgi_fallback_called = false;
        let fallback = select_nvml_first(Vec::new(), &cfg, || {
            dxgi_fallback_called = true;
            let raw = vec![
                RawGpuAdapter {
                    name: "GameViewer Virtual Display Adapter".into(),
                    vendor_id: 0x0000,
                    is_software: false,
                    luid: Some(8),
                    vram_total_mb: 0.0,
                    vram_used_mb: 0.0,
                    backend: "DXGI".into(),
                },
                RawGpuAdapter {
                    name: "Intel(R) Iris(R) Xe Graphics".into(),
                    vendor_id: 0x8086,
                    is_software: false,
                    luid: Some(9),
                    vram_total_mb: 128.0,
                    vram_used_mb: 32.0,
                    backend: "DXGI".into(),
                },
            ];
            let marked = build_gpu_metrics_from_raw(&raw, &cfg);
            filter_real_gpus(&marked)
        });
        assert!(dxgi_fallback_called);
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].vendor, GpuVendor::Intel);
    }

    #[test]
    fn nvapi_struct_sizes_match_spec() {
        assert_eq!(size_of::<NvGpuThermalSettingsV2>(), 68);
        assert_eq!(size_of::<NvGpuClockFrequenciesV2>(), 264);
    }

    #[test]
    fn nvml_field_value_and_nvapi_thermal_sensors_abi() {
        assert_eq!(size_of::<NvmlFieldValue>(), 40);
        assert_eq!(std::mem::offset_of!(NvmlFieldValue, field_id), 0);
        assert_eq!(std::mem::offset_of!(NvmlFieldValue, scope_id), 4);
        assert_eq!(std::mem::offset_of!(NvmlFieldValue, timestamp), 8);
        assert_eq!(std::mem::offset_of!(NvmlFieldValue, latency_usec), 16);
        assert_eq!(std::mem::offset_of!(NvmlFieldValue, value_type), 24);
        assert_eq!(std::mem::offset_of!(NvmlFieldValue, nvml_return), 28);
        assert_eq!(std::mem::offset_of!(NvmlFieldValue, value), 32);

        assert_eq!(size_of::<NvGpuThermalSensorsV2>(), 168);
        let sensors = NvGpuThermalSensorsV2::with_mask(0x1ff);
        assert_eq!(sensors.version, 168 | (2 << 16));
        assert_eq!(sensors.mask, 0x1ff);

        let fv_ok = NvmlFieldValue {
            field_id: NVML_FI_DEV_POWER_INSTANT,
            value_type: NVML_VALUE_TYPE_UNSIGNED_INT,
            nvml_return: NVML_SUCCESS,
            value: 79_250,
            ..Default::default()
        };
        assert_eq!(decode_nvml_power_field_w(&fv_ok), Some(79.25));
        assert_eq!(
            select_primary_gpu_power_w(Some(79.25), Some(40.0), true),
            Some(79.25)
        );
        assert_eq!(
            select_primary_gpu_power_w(Some(79.25), Some(40.0), false),
            Some(40.0)
        );
        assert_eq!(
            select_primary_gpu_power_w(None, Some(40.0), true),
            Some(40.0)
        );

        let mut s = NvGpuThermalSensorsV2::with_mask(0x1ff);
        s.temperatures[1] = (57.28_f32 * 256.0) as i32;
        let hs = decode_nvapi_hotspot_c(&s, "NVIDIA GeForce RTX 3060 Laptop GPU")
            .expect("hotspot decoded");
        assert!((hs - 57.28).abs() < 0.05);
        assert_eq!(
            decode_nvapi_hotspot_c(&s, "NVIDIA GeForce RTX 5090"),
            None
        );
    }

    #[test]
    fn tray_idle_gpu_respects_idle_sleep_flag() {
        let sleeping = GpuCollector::new(GameDetectionConfig::default(), true);
        assert_eq!(sleeping.min_interval(PowerMode::TrayIdle), None);
        assert!(
            sleeping.loaded_providers().is_empty(),
            "GpuCollector::new must lazily defer loading nvml.dll/nvapi64.dll"
        );
        let active = GpuCollector::new(GameDetectionConfig::default(), false);
        assert_eq!(
            active.min_interval(PowerMode::TrayIdle),
            Some(Duration::from_secs(5))
        );
        assert!(active.loaded_providers().is_empty());
    }

    #[test]
    fn gpu_engine_instance_parser_and_aggregation() {
        let standard =
            r"pid_10536_luid_0x00000000_0x00013166_phys_0_eng_0_engtype_3d";
        let (luid, eng) = parse_gpu_engine_instance(standard).expect("standard 3d");
        assert_eq!(luid, 0x0001_3166);
        assert_eq!(eng, "3d");

        // Underscore inside engtype (`security_1`) must not be truncated.
        let sec =
            r"pid_10536_luid_0x00000000_0x00013166_phys_0_eng_13_engtype_security_1";
        let (luid2, eng2) = parse_gpu_engine_instance(sec).expect("security_1 edge");
        assert_eq!(luid2, 0x0001_3166);
        assert_eq!(eng2, "security_1");

        // HighPart preserved.
        let high = "pid_4_luid_0x00000002_0x0000abcd_phys_0_eng_1_engtype_Video_Decode";
        let (luid3, eng3) = parse_gpu_engine_instance(high).expect("high luid");
        assert_eq!(luid3, (2i64 << 32) | 0xabcd);
        assert_eq!(eng3, "video_decode");

        assert_eq!(parse_gpu_engine_instance("invalid"), None);
        assert_eq!(parse_gpu_engine_instance("pid_4_engtype_3d"), None);
        assert_eq!(
            parse_gpu_engine_instance("pid_4_luid_0x0_0x1_engtype_"),
            None
        );

        let samples = [
            (0x100, "3d", 12.5),
            (0x100, "3D", 7.5),
            (0x100, "copy", 5.0),
            (0x100, "security_1", 2.0),
            (0x200, "videodecode", 145.0), // clamped to 100.0
            (0x200, "3d", f64::NAN),
        ];
        let agg = aggregate_gpu_engine_utilization(&samples);
        assert_eq!(agg.get(&0x100).copied(), Some(20.0));
        assert_eq!(agg.get(&0x200).copied(), Some(100.0));

        assert!(is_nvapi_tach_unsupported(-104));
        assert!(!is_nvapi_tach_unsupported(0));
    }
}
