use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::time::{Duration, Instant};

use wg_core::config::SensorConfig;
use wg_core::handle::OwnedWinHandle;
use wg_core::model::{DiskMetrics, MetricsSnapshot, PowerMode};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Ioctl::{
    PropertyStandardQuery, StorageDeviceProperty, StorageDeviceTemperatureProperty,
    DISK_PERFORMANCE, IOCTL_DISK_PERFORMANCE, IOCTL_STORAGE_QUERY_PROPERTY,
    STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_QUERY, STORAGE_TEMPERATURE_DATA_DESCRIPTOR,
    VOLUME_DISK_EXTENTS,
};
use windows::Win32::System::IO::DeviceIoControl;

use crate::engine::MetricSource;

const DRIVE_FIXED: u32 = 3;
// CTL_CODE(IOCTL_VOLUME_BASE /* 0x56 */, 0, METHOD_BUFFERED, FILE_ANY_ACCESS)
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
const MAX_PHYSICAL_DRIVES: u32 = 8;
const ACCESS_DENIED_COOLDOWN: Duration = Duration::from_secs(300);
const DEBUG_LOG_INTERVAL: Duration = Duration::from_secs(1);
const BYTES_PER_GIB: f64 = 1024.0 * 1024.0 * 1024.0;
const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;

#[derive(Debug, Clone, Copy, Default)]
pub struct DiskIoSample {
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub read_time_100ns: i64,
    pub write_time_100ns: i64,
    pub idle_time_100ns: i64,
    pub sampled_at: Option<Instant>,
}

#[derive(Debug)]
enum PhysicalDriveAccess {
    Unprobed,
    Open(OwnedWinHandle),
    Denied { next_retry: Instant },
    Absent,
}

#[derive(Debug)]
struct PhysicalDriveState {
    index: u32,
    access: PhysicalDriveAccess,
    model_name: Option<String>,
    temp_supported: bool,
    perf_supported: bool,
    last_temp_c: Option<f32>,
    last_read_mb_s: f32,
    last_write_mb_s: f32,
    last_active_pct: f32,
    prev_io: DiskIoSample,
}

impl PhysicalDriveState {
    fn new(index: u32) -> Self {
        Self {
            index,
            access: PhysicalDriveAccess::Unprobed,
            model_name: None,
            temp_supported: true,
            perf_supported: true,
            last_temp_c: None,
            last_read_mb_s: 0.0,
            last_write_mb_s: 0.0,
            last_active_pct: 0.0,
            prev_io: DiskIoSample::default(),
        }
    }

    fn ensure_open(&mut self, now: Instant) {
        match &self.access {
            PhysicalDriveAccess::Open(_) | PhysicalDriveAccess::Absent => return,
            PhysicalDriveAccess::Denied { next_retry } if now < *next_retry => return,
            PhysicalDriveAccess::Unprobed | PhysicalDriveAccess::Denied { .. } => {}
        }

        let path = format!(r"\\.\PhysicalDrive{}", self.index);
        let wide = to_wide_null(&path);
        // Open with desired_access = 0 (metadata query only) to maximize non-admin compatibility.
        let opened = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                Default::default(),
                None,
            )
        };
        match opened {
            Ok(raw) => match OwnedWinHandle::from_win32(raw) {
                Ok(handle) => {
                    self.model_name = query_device_model_name(&handle);
                    self.access = PhysicalDriveAccess::Open(handle);
                }
                Err(_) => {
                    self.access = PhysicalDriveAccess::Denied {
                        next_retry: now + ACCESS_DENIED_COOLDOWN,
                    };
                }
            },
            Err(err) => {
                let code = win_error_code(&err);
                if code == ERROR_ACCESS_DENIED.0 {
                    self.access = PhysicalDriveAccess::Denied {
                        next_retry: now + ACCESS_DENIED_COOLDOWN,
                    };
                } else if code == ERROR_FILE_NOT_FOUND.0 || code == ERROR_PATH_NOT_FOUND.0 {
                    self.access = PhysicalDriveAccess::Absent;
                } else {
                    self.access = PhysicalDriveAccess::Denied {
                        next_retry: now + ACCESS_DENIED_COOLDOWN,
                    };
                }
            }
        }
    }

    fn poll(&mut self, now: Instant, safe_storage_mode: bool) {
        self.ensure_open(now);
        let PhysicalDriveAccess::Open(ref handle) = self.access else {
            return;
        };

        let mut hit_access_denied = false;

        // Safe storage mode strictly uses standard OS IOCTL_STORAGE_QUERY_PROPERTY.
        // Raw ATA/SMART pass-through IOCTLs are intentionally never issued here.
        let _storage_query_only = safe_storage_mode;

        if self.temp_supported {
            match query_drive_temperature(handle) {
                TempQueryResult::Temp(t) => self.last_temp_c = Some(t),
                TempQueryResult::AccessDenied => {
                    self.last_temp_c = None;
                    hit_access_denied = true;
                }
                TempQueryResult::Unsupported => {
                    self.last_temp_c = None;
                    self.temp_supported = false;
                }
                TempQueryResult::Unavailable => {
                    self.last_temp_c = None;
                }
            }
        }

        if self.perf_supported {
            match query_disk_performance(handle) {
                PerfQueryResult::Ok(curr) => {
                    if let Some(prev_at) = self.prev_io.sampled_at {
                        let elapsed = now.saturating_duration_since(prev_at).as_secs_f64();
                        if elapsed > 0.05 {
                            let d_read = curr.read_bytes.saturating_sub(self.prev_io.read_bytes);
                            let d_write = curr.write_bytes.saturating_sub(self.prev_io.write_bytes);
                            self.last_read_mb_s = (d_read as f64 / BYTES_PER_MIB / elapsed) as f32;
                            self.last_write_mb_s =
                                (d_write as f64 / BYTES_PER_MIB / elapsed) as f32;

                            let d_rw = (curr.read_time_100ns.saturating_sub(self.prev_io.read_time_100ns))
                                .saturating_add(curr.write_time_100ns.saturating_sub(self.prev_io.write_time_100ns))
                                .max(0) as f64;
                            let d_idle = curr
                                .idle_time_100ns
                                .saturating_sub(self.prev_io.idle_time_100ns)
                                .max(0) as f64;
                            let total = d_rw + d_idle;
                            self.last_active_pct = if total > 0.0 {
                                ((d_rw / total) * 100.0).clamp(0.0, 100.0) as f32
                            } else {
                                0.0
                            };
                        }
                    }
                    self.prev_io = DiskIoSample {
                        sampled_at: Some(now),
                        ..curr
                    };
                }
                PerfQueryResult::AccessDenied => {
                    self.perf_supported = false;
                    self.last_read_mb_s = 0.0;
                    self.last_write_mb_s = 0.0;
                    self.last_active_pct = 0.0;
                }
                PerfQueryResult::Unsupported => {
                    self.perf_supported = false;
                    self.last_read_mb_s = 0.0;
                    self.last_write_mb_s = 0.0;
                    self.last_active_pct = 0.0;
                }
            }
        }

        if hit_access_denied && !self.perf_supported {
            // Release denied handle and wait for cooldown instead of retrying every loop.
            self.access = PhysicalDriveAccess::Denied {
                next_retry: now + ACCESS_DENIED_COOLDOWN,
            };
        }
    }
}

enum TempQueryResult {
    Temp(f32),
    AccessDenied,
    Unsupported,
    Unavailable,
}

enum PerfQueryResult {
    Ok(DiskIoSample),
    AccessDenied,
    Unsupported,
}

/// Low-frequency disk capacity, temperature, and optional I/O throughput collector.
///
/// Physical drive handles are cached as `OwnedWinHandle`s and access-denied paths enter a
/// 5-minute cooldown instead of reopening on every poll. Paused automatically in `TrayIdle`,
/// and skipped completely when `SensorConfig::disable_drive_scan` is enabled.
/// Uses standard OS `IOCTL_STORAGE_QUERY_PROPERTY` only (no raw ATA pass-through).
pub struct DiskCollector {
    slow_interval: Duration,
    idle_sleep_enabled: bool,
    sensor_config: SensorConfig,
    drives: Vec<PhysicalDriveState>,
    volume_to_disk: HashMap<char, u32>,
    volumes_mapped: bool,
    last_debug_log: Option<Instant>,
}

impl DiskCollector {
    pub fn new(slow_interval: Duration, idle_sleep_enabled: bool) -> Self {
        Self::new_with_sensor_config(slow_interval, idle_sleep_enabled, SensorConfig::default())
    }

    pub fn new_with_sensor_config(
        slow_interval: Duration,
        idle_sleep_enabled: bool,
        sensor_config: SensorConfig,
    ) -> Self {
        let clamped = slow_interval.max(Duration::from_secs(5));
        let drives = (0..MAX_PHYSICAL_DRIVES)
            .map(PhysicalDriveState::new)
            .collect();
        Self {
            slow_interval: clamped,
            idle_sleep_enabled,
            sensor_config,
            drives,
            volume_to_disk: HashMap::new(),
            volumes_mapped: false,
            last_debug_log: None,
        }
    }

    pub fn sensor_config(&self) -> &SensorConfig {
        &self.sensor_config
    }

    /// Apply updated `SensorConfig` flags immediately.
    ///
    /// When `disable_drive_scan` becomes `true`, all cached physical drive handles are closed
    /// immediately to avoid holding open handles to sleeping drives.
    pub fn apply_sensor_config(&mut self, cfg: &SensorConfig) {
        let prev_disable = self.sensor_config.disable_drive_scan;
        let prev_safe = self.sensor_config.safe_storage_mode;
        let prev_debug = self.sensor_config.debug_mode;
        self.sensor_config = cfg.clone();

        if cfg.disable_drive_scan {
            let had_open = self
                .drives
                .iter()
                .any(|d| matches!(d.access, PhysicalDriveAccess::Open(_)));
            if had_open || !prev_disable {
                for drive in &mut self.drives {
                    drive.access = PhysicalDriveAccess::Unprobed;
                }
                self.volume_to_disk.clear();
                self.volumes_mapped = false;
            }
            if (!prev_disable) || cfg.debug_mode || prev_debug {
                tracing::info!(
                    disable_drive_scan = true,
                    released_handles = had_open,
                    "disk scan disabled by configuration"
                );
            }
        } else if (prev_disable || prev_safe != cfg.safe_storage_mode)
            && (cfg.debug_mode || prev_debug)
        {
            tracing::info!(
                disable_drive_scan = cfg.disable_drive_scan,
                safe_storage_mode = cfg.safe_storage_mode,
                "disk sensor configuration updated"
            );
        }
    }

    pub fn sample(&mut self, now: Instant) -> Vec<DiskMetrics> {
        if self.sensor_config.disable_drive_scan {
            if self.sensor_config.debug_mode
                && self
                    .last_debug_log
                    .is_none_or(|last| now.saturating_duration_since(last) >= DEBUG_LOG_INTERVAL)
            {
                self.last_debug_log = Some(now);
                tracing::debug!(
                    disable_drive_scan = true,
                    safe_storage_mode = self.sensor_config.safe_storage_mode,
                    "disk sensor scan skipped"
                );
            }
            return Vec::new();
        }

        let logical = query_logical_drives();
        if !self.volumes_mapped {
            for (letter, _, _) in &logical {
                if let Some(disk_idx) = map_volume_to_physical_disk(*letter) {
                    self.volume_to_disk.insert(*letter, disk_idx);
                }
            }
            self.volumes_mapped = true;
        }

        let safe_storage_mode = self.sensor_config.safe_storage_mode;
        for drive in &mut self.drives {
            drive.poll(now, safe_storage_mode);
        }

        let mut out = Vec::with_capacity(logical.len());
        let mut attached_disks = std::collections::HashSet::new();

        for (letter, total_gb, used_gb) in logical {
            let disk_state = self
                .volume_to_disk
                .get(&letter)
                .and_then(|&idx| self.drives.get(idx as usize));

            let (name, temp_c, read_mb_s, write_mb_s, active_pct) = match disk_state {
                Some(d) => {
                    attached_disks.insert(d.index);
                    let label = d
                        .model_name
                        .clone()
                        .unwrap_or_else(|| format!("PhysicalDrive{}", d.index));
                    (
                        format!("{letter}: ({label})"),
                        d.last_temp_c,
                        d.last_read_mb_s,
                        d.last_write_mb_s,
                        d.last_active_pct,
                    )
                }
                None => (format!("{letter}:"), None, 0.0, 0.0, 0.0),
            };

            out.push(DiskMetrics {
                name,
                mount_point: Some(format!("{letter}:\\")),
                total_gb,
                used_gb,
                temp_c,
                read_mb_s,
                write_mb_s,
                active_pct,
            });
        }

        // Surface any accessible physical drive that didn't match a mapped drive letter.
        for d in &self.drives {
            if matches!(d.access, PhysicalDriveAccess::Open(_)) && !attached_disks.contains(&d.index)
            {
                let label = d
                    .model_name
                    .clone()
                    .unwrap_or_else(|| format!("PhysicalDrive{}", d.index));
                out.push(DiskMetrics {
                    name: label,
                    mount_point: None,
                    total_gb: 0.0,
                    used_gb: 0.0,
                    temp_c: d.last_temp_c,
                    read_mb_s: d.last_read_mb_s,
                    write_mb_s: d.last_write_mb_s,
                    active_pct: d.last_active_pct,
                });
            }
        }

        if self.sensor_config.debug_mode
            && self
                .last_debug_log
                .is_none_or(|last| now.saturating_duration_since(last) >= DEBUG_LOG_INTERVAL)
        {
            self.last_debug_log = Some(now);
            tracing::debug!(
                disk_count = out.len(),
                safe_storage_mode = self.sensor_config.safe_storage_mode,
                query_method = "IOCTL_STORAGE_QUERY_PROPERTY",
                "disk sensor debug summary"
            );
        }

        out
    }
}

fn query_logical_drives() -> Vec<(char, f32, f32)> {
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26u32 {
        if (mask & (1u32 << i)) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root = format!("{letter}:\\");
        let wide = to_wide_null(&root);
        let drive_type = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };
        if drive_type != DRIVE_FIXED {
            continue;
        }
        let mut free_avail: u64 = 0;
        let mut total_bytes: u64 = 0;
        let mut total_free: u64 = 0;
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                PCWSTR(wide.as_ptr()),
                Some(&mut free_avail),
                Some(&mut total_bytes),
                Some(&mut total_free),
            )
        };
        if ok.is_ok() && total_bytes > 0 {
            let total_gb = (total_bytes as f64 / BYTES_PER_GIB) as f32;
            let used_gb = (total_bytes.saturating_sub(total_free) as f64 / BYTES_PER_GIB) as f32;
            out.push((letter, total_gb, used_gb));
        }
    }
    out
}

fn map_volume_to_physical_disk(letter: char) -> Option<u32> {
    let path = format!(r"\\.\{letter}:");
    let wide = to_wide_null(&path);
    let raw = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        )
    }
    .ok()?;
    let handle = OwnedWinHandle::from_win32(raw).ok()?;

    let mut extents = VOLUME_DISK_EXTENTS::default();
    let mut returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle.as_win32(),
            IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            None,
            0,
            Some(&mut extents as *mut _ as *mut c_void),
            size_of::<VOLUME_DISK_EXTENTS>() as u32,
            Some(&mut returned),
            None,
        )
    };
    if ok.is_ok() && extents.NumberOfDiskExtents > 0 {
        Some(extents.Extents[0].DiskNumber)
    } else {
        None
    }
}

fn query_device_model_name(handle: &OwnedWinHandle) -> Option<String> {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut buf = [0u8; 1024];
    let mut returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle.as_win32(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(&query as *const _ as *const c_void),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(buf.as_mut_ptr() as *mut c_void),
            buf.len() as u32,
            Some(&mut returned),
            None,
        )
    };
    if ok.is_err() || (returned as usize) < size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
        return None;
    }

    let desc = unsafe { std::ptr::read_unaligned(buf.as_ptr() as *const STORAGE_DEVICE_DESCRIPTOR) };
    let prod_off = desc.ProductIdOffset as usize;
    let bytes_len = (returned as usize).min(buf.len());
    if prod_off == 0 || prod_off >= bytes_len {
        return None;
    }
    let slice = &buf[prod_off..bytes_len];
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    let name = String::from_utf8_lossy(&slice[..end]).trim().to_string();
    (!name.is_empty()).then_some(name)
}

fn query_drive_temperature(handle: &OwnedWinHandle) -> TempQueryResult {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceTemperatureProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut buf = [0u8; 512];
    let mut returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle.as_win32(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(&query as *const _ as *const c_void),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(buf.as_mut_ptr() as *mut c_void),
            buf.len() as u32,
            Some(&mut returned),
            None,
        )
    };
    if let Err(err) = ok {
        let code = win_error_code(&err);
        return if code == ERROR_ACCESS_DENIED.0 {
            TempQueryResult::AccessDenied
        } else {
            TempQueryResult::Unsupported
        };
    }
    if (returned as usize) < size_of::<STORAGE_TEMPERATURE_DATA_DESCRIPTOR>() {
        return TempQueryResult::Unavailable;
    }
    let desc = unsafe {
        std::ptr::read_unaligned(buf.as_ptr() as *const STORAGE_TEMPERATURE_DATA_DESCRIPTOR)
    };
    if desc.InfoCount == 0 {
        return TempQueryResult::Unavailable;
    }
    let temp = desc.TemperatureInfo[0].Temperature as f32;
    if (-20.0..=120.0).contains(&temp) {
        TempQueryResult::Temp(temp)
    } else {
        TempQueryResult::Unavailable
    }
}

fn query_disk_performance(handle: &OwnedWinHandle) -> PerfQueryResult {
    let mut perf = DISK_PERFORMANCE::default();
    let mut returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle.as_win32(),
            IOCTL_DISK_PERFORMANCE,
            None,
            0,
            Some(&mut perf as *mut _ as *mut c_void),
            size_of::<DISK_PERFORMANCE>() as u32,
            Some(&mut returned),
            None,
        )
    };
    match ok {
        Ok(()) => PerfQueryResult::Ok(DiskIoSample {
            read_bytes: perf.BytesRead.max(0) as u64,
            write_bytes: perf.BytesWritten.max(0) as u64,
            read_time_100ns: perf.ReadTime,
            write_time_100ns: perf.WriteTime,
            idle_time_100ns: perf.IdleTime,
            sampled_at: None,
        }),
        Err(err) => {
            if win_error_code(&err) == ERROR_ACCESS_DENIED.0 {
                PerfQueryResult::AccessDenied
            } else {
                PerfQueryResult::Unsupported
            }
        }
    }
}

fn win_error_code(err: &windows::core::Error) -> u32 {
    let raw = err.code().0 as u32;
    if (raw & 0xFFFF_0000) == 0x8007_0000 {
        raw & 0xFFFF
    } else {
        raw
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

impl MetricSource for DiskCollector {
    fn name(&self) -> &'static str {
        "disk"
    }

    fn min_interval(&self, mode: PowerMode) -> Option<Duration> {
        if self.sensor_config.disable_drive_scan {
            return None;
        }
        match mode {
            PowerMode::DesktopVisible => Some(self.slow_interval),
            PowerMode::InGameOverlay => Some(self.slow_interval.saturating_mul(2)),
            PowerMode::TrayIdle => {
                if self.idle_sleep_enabled {
                    None
                } else {
                    Some(self.slow_interval.saturating_mul(2))
                }
            }
        }
    }

    fn refresh(&mut self, now: Instant, _mode: PowerMode, snapshot: &mut MetricsSnapshot) {
        if self.sensor_config.disable_drive_scan {
            snapshot.disks.clear();
            return;
        }
        snapshot.disks = self.sample(now);
    }

    fn update_sensor_config(&mut self, cfg: &SensorConfig) {
        self.apply_sensor_config(cfg);
    }

    fn update_intervals(&mut self, slow_interval: Duration, idle_sleep_enabled: bool) {
        self.slow_interval = slow_interval.max(Duration::from_secs(5));
        self.idle_sleep_enabled = idle_sleep_enabled;
    }
}
