use std::collections::{HashMap, HashSet};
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

use crate::cpu::{
    is_valid_pdh_status, read_wide_cstr_bounded, OwnedPdhQuery, PdhFmtCounterValueItemW,
    PDH_ARRAY_INIT_U64_LEN, PDH_FMT_DOUBLE, PDH_FMT_NOCAP100, PDH_MIN_PRIME_DELAY,
};
use crate::engine::MetricSource;

const DRIVE_FIXED: u32 = 3;
// CTL_CODE(IOCTL_VOLUME_BASE /* 0x56 */, 0, METHOD_BUFFERED, FILE_ANY_ACCESS)
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
const MAX_PHYSICAL_DRIVES: u32 = 8;
const ACCESS_DENIED_COOLDOWN: Duration = Duration::from_secs(300);
const DEBUG_LOG_INTERVAL: Duration = Duration::from_secs(1);
const DISK_IO_DESKTOP_INTERVAL: Duration = Duration::from_secs(1);
const DISK_IO_OVERLAY_INTERVAL: Duration = Duration::from_secs(2);
const BYTES_PER_GIB: f64 = 1024.0 * 1024.0 * 1024.0;
const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;

const PDH_DISK_READ_BYTES_PATH: &str = r"\PhysicalDisk(*)\Disk Read Bytes/sec";
const PDH_DISK_WRITE_BYTES_PATH: &str = r"\PhysicalDisk(*)\Disk Write Bytes/sec";
const PDH_DISK_TIME_PCT_PATH: &str = r"\PhysicalDisk(*)\% Disk Time";

/// Parsed `\PhysicalDisk(*)` instance identifier (e.g. `"0 c: d:"`, `"1 g:"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhysicalDiskKey {
    pub disk_index: Option<u32>,
    pub drive_letters: Vec<char>,
}

/// Parse a PDH `\PhysicalDisk(*)` instance name.
///
/// Ignores `"_Total"` (case-insensitive). Extracts an optional leading physical disk index and
/// all uppercase drive letters (`"0 c: d:"` -> `disk_index: Some(0), drive_letters: ['C', 'D']`).
pub fn parse_physical_disk_instance(name: &str) -> Option<PhysicalDiskKey> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("_Total") {
        return None;
    }

    let mut tokens = trimmed.split_ascii_whitespace();
    let first = tokens.next()?;
    let mut disk_index = None;
    let mut drive_letters = Vec::new();

    let parse_letter = |tok: &str| -> Option<char> {
        let bytes = tok.as_bytes();
        if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            Some(bytes[0].to_ascii_uppercase() as char)
        } else {
            None
        }
    };

    if let Ok(idx) = first.parse::<u32>() {
        disk_index = Some(idx);
    } else if let Some(letter) = parse_letter(first) {
        drive_letters.push(letter);
    }

    for tok in tokens {
        if let Some(letter) = parse_letter(tok) {
            if !drive_letters.contains(&letter) {
                drive_letters.push(letter);
            }
        }
    }

    if disk_index.is_none() && drive_letters.is_empty() {
        return None;
    }

    Some(PhysicalDiskKey {
        disk_index,
        drive_letters,
    })
}

#[derive(Debug, Clone, Copy, Default)]
struct DiskIoRate {
    read_mb_s: Option<f32>,
    write_mb_s: Option<f32>,
    active_pct: Option<f32>,
}

#[derive(Debug, Clone, Copy)]
enum DiskCounterKind {
    ReadMbS,
    WriteMbS,
    ActivePct,
}

/// Non-admin PDH collector for `\PhysicalDisk(*)` throughput and busy percentage.
///
/// Reuses [`OwnedPdhQuery`] in its own query handle so `disable_drive_scan = true` and
/// `release_idle_resources()` can close it independently without disturbing CPU PDH counters.
struct PdhDiskSensors {
    query: OwnedPdhQuery,
    read_counter: Option<usize>,
    write_counter: Option<usize>,
    active_counter: Option<usize>,
    array_buf: Vec<u64>,
    name_scratch: String,
    by_disk: HashMap<u32, DiskIoRate>,
    by_letter: HashMap<char, DiskIoRate>,
    has_baseline: bool,
    primed_at: Option<Instant>,
}

impl PdhDiskSensors {
    fn open() -> Option<Self> {
        let query = OwnedPdhQuery::open()?;
        let read_counter = query.add_english_counter(PDH_DISK_READ_BYTES_PATH);
        let write_counter = query.add_english_counter(PDH_DISK_WRITE_BYTES_PATH);
        let active_counter = query.add_english_counter(PDH_DISK_TIME_PCT_PATH);
        if read_counter.is_none() && write_counter.is_none() && active_counter.is_none() {
            return None;
        }
        let has_baseline = query.collect();
        let primed_at = has_baseline.then(Instant::now);
        Some(Self {
            query,
            read_counter,
            write_counter,
            active_counter,
            array_buf: Vec::with_capacity(PDH_ARRAY_INIT_U64_LEN),
            name_scratch: String::with_capacity(64),
            by_disk: HashMap::with_capacity(8),
            by_letter: HashMap::with_capacity(8),
            has_baseline,
            primed_at,
        })
    }

    /// Collect fresh PDH rates. Returns `true` when primed rates are available in `by_disk`/`by_letter`.
    fn sample(&mut self) -> bool {
        if !self.query.collect() {
            return false;
        }
        if !self.has_baseline {
            self.has_baseline = true;
            self.primed_at = Some(Instant::now());
            return false;
        }
        if !self
            .primed_at
            .is_some_and(|t| t.elapsed() >= PDH_MIN_PRIME_DELAY)
        {
            return false;
        }

        self.by_disk.clear();
        self.by_letter.clear();

        let mut any = false;
        if let Some(c) = self.read_counter {
            any |= self.read_counter_into(c, PDH_FMT_DOUBLE, DiskCounterKind::ReadMbS);
        }
        if let Some(c) = self.write_counter {
            any |= self.read_counter_into(c, PDH_FMT_DOUBLE, DiskCounterKind::WriteMbS);
        }
        if let Some(c) = self.active_counter {
            any |= self.read_counter_into(
                c,
                PDH_FMT_DOUBLE | PDH_FMT_NOCAP100,
                DiskCounterKind::ActivePct,
            );
        }
        any
    }

    fn read_counter_into(&mut self, counter: usize, flags: u32, kind: DiskCounterKind) -> bool {
        let Some((item_count, used_bytes)) =
            self.query
                .get_formatted_array_with_flags(counter, flags, &mut self.array_buf)
        else {
            return false;
        };

        let base = self.array_buf.as_ptr() as *const u8;
        // SAFETY: `used_bytes <= array_buf.len() * size_of::<u64>()` and `item_count * size_of::<Item>() <= used_bytes`.
        let buf_end = unsafe { base.add(used_bytes) };
        let items = unsafe {
            std::slice::from_raw_parts(base as *const PdhFmtCounterValueItemW, item_count)
        };

        let mut any = false;
        for item in items {
            if !is_valid_pdh_status(item.fmt_value.c_status) {
                continue;
            }
            let raw = item.fmt_value.double_value;
            if !raw.is_finite() || raw < 0.0 {
                continue;
            }
            read_wide_cstr_bounded(item.sz_name, base, buf_end, &mut self.name_scratch);
            let Some(key) = parse_physical_disk_instance(&self.name_scratch) else {
                continue;
            };
            let converted = match kind {
                DiskCounterKind::ReadMbS | DiskCounterKind::WriteMbS => {
                    (raw / BYTES_PER_MIB).max(0.0) as f32
                }
                DiskCounterKind::ActivePct => raw.clamp(0.0, 100.0) as f32,
            };
            let apply = |slot: &mut DiskIoRate| match kind {
                DiskCounterKind::ReadMbS => slot.read_mb_s = Some(converted),
                DiskCounterKind::WriteMbS => slot.write_mb_s = Some(converted),
                DiskCounterKind::ActivePct => slot.active_pct = Some(converted),
            };
            if let Some(idx) = key.disk_index {
                apply(self.by_disk.entry(idx).or_default());
                any = true;
            }
            for letter in key.drive_letters {
                apply(self.by_letter.entry(letter).or_default());
                any = true;
            }
        }
        any
    }

    fn lookup(&self, disk_index: Option<u32>, drive_letter: Option<char>) -> Option<DiskIoRate> {
        disk_index
            .and_then(|idx| self.by_disk.get(&idx).copied())
            .or_else(|| drive_letter.and_then(|ch| self.by_letter.get(&ch).copied()))
    }
}

struct CachedDiskEntry {
    metrics: DiskMetrics,
    disk_index: Option<u32>,
    drive_letter: Option<char>,
}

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

    fn poll(&mut self, now: Instant, safe_storage_mode: bool, poll_ioctl_perf: bool) {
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

        if poll_ioctl_perf && self.perf_supported {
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

/// Disk capacity, temperature, and live I/O throughput collector.
///
/// Combines a slow (15s default) physical-drive capacity/temperature pass using standard OS
/// `IOCTL_STORAGE_QUERY_PROPERTY` (no raw ATA pass-through) with a non-admin fast (1-2s) PDH
/// `\PhysicalDisk(*)` query for `read_mb_s`/`write_mb_s`/`active_pct` (`IOCTL_DISK_PERFORMANCE`
/// remains a fallback when PDH is unavailable). Paused completely in `TrayIdle` when
/// `idle_sleep_enabled` is `true`, and skipped/released completely when
/// `SensorConfig::disable_drive_scan` is enabled.
pub struct DiskCollector {
    slow_interval: Duration,
    idle_sleep_enabled: bool,
    sensor_config: SensorConfig,
    drives: Vec<PhysicalDriveState>,
    volume_to_disk: HashMap<char, u32>,
    volumes_mapped: bool,
    pdh_disk: Option<PdhDiskSensors>,
    pdh_disk_load_attempted: bool,
    cached_disks: Vec<CachedDiskEntry>,
    last_slow_poll: Option<Instant>,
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
            pdh_disk: None,
            pdh_disk_load_attempted: false,
            cached_disks: Vec::new(),
            last_slow_poll: None,
            last_debug_log: None,
        }
    }

    pub fn sensor_config(&self) -> &SensorConfig {
        &self.sensor_config
    }

    fn release_open_resources(&mut self) -> bool {
        let had_open_drive = self
            .drives
            .iter()
            .any(|d| matches!(d.access, PhysicalDriveAccess::Open(_)));
        let had_pdh = self.pdh_disk.take().is_some();
        self.pdh_disk_load_attempted = false;
        for drive in &mut self.drives {
            if matches!(drive.access, PhysicalDriveAccess::Open(_)) {
                drive.access = PhysicalDriveAccess::Unprobed;
            }
        }
        self.volume_to_disk.clear();
        self.volumes_mapped = false;
        self.last_slow_poll = None;
        had_open_drive || had_pdh
    }

    /// Apply updated `SensorConfig` flags immediately.
    ///
    /// When `disable_drive_scan` becomes `true`, all cached physical drive handles and the PDH
    /// `\PhysicalDisk(*)` query are closed immediately to avoid holding open handles.
    pub fn apply_sensor_config(&mut self, cfg: &SensorConfig) {
        let prev_disable = self.sensor_config.disable_drive_scan;
        let prev_safe = self.sensor_config.safe_storage_mode;
        let prev_debug = self.sensor_config.debug_mode;
        self.sensor_config = cfg.clone();

        if cfg.disable_drive_scan {
            let released = self.release_open_resources();
            self.cached_disks.clear();
            if (!prev_disable) || released || cfg.debug_mode || prev_debug {
                tracing::info!(
                    disable_drive_scan = true,
                    released_handles = released,
                    "disk scan disabled by configuration"
                );
            }
        } else {
            if prev_disable {
                self.last_slow_poll = None;
                self.pdh_disk_load_attempted = false;
            }
            if (prev_disable || prev_safe != cfg.safe_storage_mode)
                && (cfg.debug_mode || prev_debug)
            {
                tracing::info!(
                    disable_drive_scan = cfg.disable_drive_scan,
                    safe_storage_mode = cfg.safe_storage_mode,
                    "disk sensor configuration updated"
                );
            }
        }
    }

    pub fn sample(&mut self, now: Instant) -> Vec<DiskMetrics> {
        self.sample_with_cadence(now, PowerMode::DesktopVisible, true)
    }

    fn sample_with_cadence(
        &mut self,
        now: Instant,
        mode: PowerMode,
        force_slow: bool,
    ) -> Vec<DiskMetrics> {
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

        if self.pdh_disk.is_none() && !self.pdh_disk_load_attempted {
            self.pdh_disk_load_attempted = true;
            self.pdh_disk = PdhDiskSensors::open();
        }

        let slow_period = match mode {
            PowerMode::InGameOverlay => self.slow_interval.saturating_mul(2),
            _ => self.slow_interval,
        };
        let slow_due = force_slow
            || self.cached_disks.is_empty()
            || self
                .last_slow_poll
                .is_none_or(|last| now.saturating_duration_since(last) >= slow_period);

        if slow_due {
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
            let poll_ioctl_perf = self.pdh_disk.is_none();
            for drive in &mut self.drives {
                drive.poll(now, safe_storage_mode, poll_ioctl_perf);
            }

            let mut entries = Vec::with_capacity(logical.len());
            let mut attached_disks = HashSet::new();

            for (letter, total_gb, used_gb) in logical {
                let disk_index = self.volume_to_disk.get(&letter).copied();
                let disk_state = disk_index.and_then(|idx| self.drives.get(idx as usize));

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

                entries.push(CachedDiskEntry {
                    metrics: DiskMetrics {
                        name,
                        mount_point: Some(format!("{letter}:\\")),
                        total_gb,
                        used_gb,
                        temp_c,
                        read_mb_s,
                        write_mb_s,
                        active_pct,
                    },
                    disk_index,
                    drive_letter: Some(letter.to_ascii_uppercase()),
                });
            }

            // Surface any accessible physical drive that didn't match a mapped drive letter.
            for d in &self.drives {
                if matches!(d.access, PhysicalDriveAccess::Open(_))
                    && !attached_disks.contains(&d.index)
                {
                    let label = d
                        .model_name
                        .clone()
                        .unwrap_or_else(|| format!("PhysicalDrive{}", d.index));
                    entries.push(CachedDiskEntry {
                        metrics: DiskMetrics {
                            name: label,
                            mount_point: None,
                            total_gb: 0.0,
                            used_gb: 0.0,
                            temp_c: d.last_temp_c,
                            read_mb_s: d.last_read_mb_s,
                            write_mb_s: d.last_write_mb_s,
                            active_pct: d.last_active_pct,
                        },
                        disk_index: Some(d.index),
                        drive_letter: None,
                    });
                }
            }

            self.cached_disks = entries;
            self.last_slow_poll = Some(now);
        }

        let mut pdh_updated = false;
        if let Some(pdh) = self.pdh_disk.as_mut() {
            if pdh.sample() {
                pdh_updated = true;
                for entry in &mut self.cached_disks {
                    if let Some(rate) = pdh.lookup(entry.disk_index, entry.drive_letter) {
                        if let Some(r) = rate.read_mb_s {
                            entry.metrics.read_mb_s = r;
                        }
                        if let Some(w) = rate.write_mb_s {
                            entry.metrics.write_mb_s = w;
                        }
                        if let Some(a) = rate.active_pct {
                            entry.metrics.active_pct = a;
                        }
                    }
                }
            }
        }

        let out: Vec<DiskMetrics> = self
            .cached_disks
            .iter()
            .map(|e| e.metrics.clone())
            .collect();

        if self.sensor_config.debug_mode
            && self
                .last_debug_log
                .is_none_or(|last| now.saturating_duration_since(last) >= DEBUG_LOG_INTERVAL)
        {
            self.last_debug_log = Some(now);
            tracing::debug!(
                disk_count = out.len(),
                slow_due,
                pdh_updated,
                safe_storage_mode = self.sensor_config.safe_storage_mode,
                query_method = if self.pdh_disk.is_some() {
                    "PDH PhysicalDisk + IOCTL_STORAGE_QUERY_PROPERTY"
                } else {
                    "IOCTL_STORAGE_QUERY_PROPERTY"
                },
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
            PowerMode::DesktopVisible => Some(DISK_IO_DESKTOP_INTERVAL),
            PowerMode::InGameOverlay => Some(DISK_IO_OVERLAY_INTERVAL),
            PowerMode::TrayIdle => {
                if self.idle_sleep_enabled {
                    None
                } else {
                    Some(self.slow_interval.saturating_mul(2))
                }
            }
        }
    }

    fn refresh(&mut self, now: Instant, mode: PowerMode, snapshot: &mut MetricsSnapshot) {
        if self.sensor_config.disable_drive_scan {
            snapshot.disks.clear();
            return;
        }
        snapshot.disks = self.sample_with_cadence(now, mode, false);
    }

    fn update_sensor_config(&mut self, cfg: &SensorConfig) {
        self.apply_sensor_config(cfg);
    }

    fn update_intervals(&mut self, slow_interval: Duration, idle_sleep_enabled: bool) {
        self.slow_interval = slow_interval.max(Duration::from_secs(5));
        self.idle_sleep_enabled = idle_sleep_enabled;
    }

    fn release_idle_resources(&mut self) {
        let released = self.release_open_resources();
        if released && self.sensor_config.debug_mode {
            tracing::debug!("released physical drive and PDH disk handles for deep idle");
        }
    }
}
