use std::ffi::c_void;
use std::fmt;
use std::mem::size_of;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use thiserror::Error;
use tracing::{debug, warn};
use wg_core::handle::OwnedWinHandle;
use wg_core::model::PawnIoStatus;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_INVALID_DATA, ERROR_INVALID_FUNCTION,
    ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, ERROR_PATH_NOT_FOUND, GENERIC_READ,
    GENERIC_WRITE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::SystemInformation::GROUP_AFFINITY;
use windows::Win32::System::Threading::{
    CreateMutexW, GetActiveProcessorCount, GetActiveProcessorGroupCount, GetCurrentThread,
    OpenMutexW, ReleaseMutex, SetThreadGroupAffinity, WaitForSingleObject, INFINITE,
    MUTEX_MODIFY_STATE, SYNCHRONIZATION_SYNCHRONIZE,
};

use crate::cpu::CpuTopology;

const PAWNIO_DEVICE_PATH: &str = r"\\?\GLOBALROOT\Device\PawnIO";
const PIO_DEVICE_TYPE: u32 = 41394;

const fn ctl_code(function: u32) -> u32 {
    // METHOD_BUFFERED (0) | FILE_ANY_ACCESS (0)
    (PIO_DEVICE_TYPE << 16) | (function << 2)
}

pub const IOCTL_PIO_LOAD_BINARY: u32 = ctl_code(0x821);
pub const IOCTL_PIO_EXECUTE_FN: u32 = ctl_code(0x841);
pub const IOCTL_PIO_VERSION: u32 = ctl_code(0x861);

/// Fixed 32-byte ASCII NUL-terminated function name header expected by `IOCTL_PIO_EXECUTE_FN`.
pub const PAWNIO_NAME_FIELD_LEN: usize = 32;

/// Minimum PawnIO driver version accepted (2.1.0 updated signature to fix anti-cheat blocks).
pub const PAWNIO_MIN_VERSION: PawnVersion = PawnVersion {
    major: 2,
    minor: 1,
    patch: 0,
};

pub const INTEL_MSR_MODULE: &str = "IntelMSR.bin";
pub const AMD_F17_MODULE: &str = "AMDFamily17.bin";
pub const INTEL_MSR_SHA256: &str =
    "d6ed85d65ab17a22f813ef98207d6d537155ee2ded5976a21cb48413c9b92e5f";
pub const AMD_F17_SHA256: &str =
    "dae74615761b78bdf064dfb3e136252ddcc6fc727d88f14738d0e5800d427a91";

pub const MSR_IA32_TEMPERATURE_TARGET: u32 = 0x1A2;
pub const MSR_IA32_THERM_STATUS: u32 = 0x19C;
pub const MSR_IA32_PACKAGE_THERM_STATUS: u32 = 0x1B1;
pub const MSR_RAPL_POWER_UNIT: u32 = 0x606;
pub const MSR_PKG_ENERGY_STATUS: u32 = 0x611;
pub const MSR_PP0_ENERGY_STATUS: u32 = 0x639;

pub const MSR_AMD_PWR_UNIT: u32 = 0xC001_0299;
pub const MSR_AMD_CORE_ENERGY_STAT: u32 = 0xC001_029A;
pub const MSR_AMD_PKG_ENERGY_STAT: u32 = 0xC001_029B;
pub const SMN_AMD_THM_TCON_CUR_TMP: u32 = 0x0005_9800;

pub const AMD_PCI_MUTEX_NAME: &str = r"Global\Access_PCI";
const PCI_MUTEX_TIMEOUT: Duration = Duration::from_millis(500);

const RAPL_MIN_DT_SECS: f64 = 0.05;
const RAPL_MAX_DT_SECS: f64 = 600.0;
const MIN_VALID_TEMP_C: f32 = 15.0;
const MAX_VALID_TEMP_C: f32 = 115.0;
const AMD_MIN_VALID_TEMP_C: f32 = 0.0;
const AMD_MAX_VALID_TEMP_C: f32 = 125.0;
const MIN_VALID_POWER_W: f64 = 0.1;
const MAX_VALID_POWER_W: f64 = 500.0;

/// Initial retry interval (in sample polls) after an open/probe failure.
pub const PAWN_RETRY_BASE_POLLS: u32 = 30;
/// Maximum retry interval (in sample polls) after repeated open/probe failures.
pub const PAWN_RETRY_MAX_POLLS: u32 = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PawnVersion {
    pub major: u8,
    pub minor: u8,
    pub patch: u8,
}

impl fmt::Display for PawnVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Debug, Error)]
pub enum PawnError {
    #[error("PawnIO driver is not installed")]
    NotInstalled,
    #[error("PawnIO device requires administrator privileges")]
    AccessDenied,
    #[error("PawnIO module does not support this CPU or chipset")]
    NotSupported,
    #[error("PawnIO function name exceeds 31 ASCII bytes")]
    NameTooLong,
    #[error("PawnIO driver does not report its version (< 2.1.0)")]
    NoVersion,
    #[error("PawnIO DeviceIoControl failed with Win32 error {0}")]
    Io(u32),
}

/// Split PawnIO's 32-bit version word `(major << 16) | (minor << 8) | patch`.
#[inline]
pub const fn decode_version(raw: u32) -> PawnVersion {
    let [patch, minor, major, _] = raw.to_le_bytes();
    PawnVersion {
        major,
        minor,
        patch,
    }
}

/// Encode an `IOCTL_PIO_EXECUTE_FN` payload: 32-byte zero-padded ASCII function name followed by
/// little-endian `u64` argument words.
pub fn encode_execute(func: &str, input: &[u64]) -> Result<Vec<u8>, PawnError> {
    let bytes = func.as_bytes();
    if bytes.len() >= PAWNIO_NAME_FIELD_LEN || !func.is_ascii() || bytes.contains(&0) {
        return Err(PawnError::NameTooLong);
    }
    let arg_bytes = input
        .len()
        .checked_mul(size_of::<u64>())
        .ok_or(PawnError::Io(ERROR_INVALID_PARAMETER.0))?;
    let mut buf = Vec::with_capacity(PAWNIO_NAME_FIELD_LEN + arg_bytes);
    buf.extend_from_slice(bytes);
    buf.resize(PAWNIO_NAME_FIELD_LEN, 0);
    for word in input {
        buf.extend_from_slice(&word.to_le_bytes());
    }
    Ok(buf)
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn extract_win32_code(err: &windows::core::Error) -> u32 {
    let raw = err.code().0 as u32;
    if (raw & 0xFFFF_0000) == 0x8007_0000 {
        raw & 0xFFFF
    } else {
        raw
    }
}

fn map_win32_error(err: &windows::core::Error, loading_module: bool) -> PawnError {
    let code = extract_win32_code(err);
    if code == ERROR_FILE_NOT_FOUND.0 || code == ERROR_PATH_NOT_FOUND.0 {
        PawnError::NotInstalled
    } else if code == ERROR_ACCESS_DENIED.0 {
        PawnError::AccessDenied
    } else if loading_module && code == ERROR_NOT_SUPPORTED.0 {
        PawnError::NotSupported
    } else {
        PawnError::Io(code)
    }
}

fn open_device_handle() -> Result<OwnedWinHandle, PawnError> {
    let wide = to_wide_null(PAWNIO_DEVICE_PATH);
    let raw = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            (GENERIC_READ | GENERIC_WRITE).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .map_err(|err| map_win32_error(&err, false))?;

    OwnedWinHandle::from_win32(raw)
        .map_err(|io_err| PawnError::Io(io_err.raw_os_error().unwrap_or(0) as u32))
}

fn len_u32(len: usize) -> Result<u32, PawnError> {
    u32::try_from(len).map_err(|_| PawnError::Io(ERROR_INVALID_PARAMETER.0))
}

/// Direct `DeviceIoControl` client for PawnIO (bypasses `PawnIOLib.dll` and its hardcoded 2.0.0
/// version return bug). Owns an `OwnedWinHandle` with zero raw `HANDLE` storage.
#[derive(Debug)]
pub struct PawnModule {
    handle: OwnedWinHandle,
}

impl PawnModule {
    /// Query the installed PawnIO driver version via `IOCTL_PIO_VERSION` without loading a module.
    pub fn probe_version() -> Result<PawnVersion, PawnError> {
        let handle = open_device_handle()?;
        let mut raw: u32 = 0;
        let mut written: u32 = 0;
        let res = unsafe {
            DeviceIoControl(
                handle.as_win32(),
                IOCTL_PIO_VERSION,
                None,
                0,
                Some((&mut raw as *mut u32).cast::<c_void>()),
                size_of::<u32>() as u32,
                Some(&mut written),
                None,
            )
        };
        res.map_err(|err| {
            let code = extract_win32_code(&err);
            if code == ERROR_INVALID_FUNCTION.0 || code == ERROR_NOT_SUPPORTED.0 {
                PawnError::NoVersion
            } else {
                map_win32_error(&err, false)
            }
        })?;
        if written != size_of::<u32>() as u32 {
            return Err(PawnError::Io(ERROR_INVALID_DATA.0));
        }
        Ok(decode_version(raw))
    }

    /// Classify the current machine's PawnIO availability into `PawnIoStatus`.
    pub fn probe_status() -> PawnIoStatus {
        classify_probe_result(Self::probe_version())
    }

    /// Open a fresh device handle and load a signed PawnIO module binary into it.
    pub fn load(blob: &[u8]) -> Result<Self, PawnError> {
        let blob_len = len_u32(blob.len())?;
        let handle = open_device_handle()?;
        unsafe {
            DeviceIoControl(
                handle.as_win32(),
                IOCTL_PIO_LOAD_BINARY,
                Some(blob.as_ptr().cast::<c_void>()),
                blob_len,
                None,
                0,
                None,
                None,
            )
        }
        .map_err(|err| map_win32_error(&err, true))?;
        Ok(Self { handle })
    }

    /// Execute `func` in the loaded module with `input` words and return up to `out_len` `u64` words.
    pub fn execute(&self, func: &str, input: &[u64], out_len: usize) -> Result<Vec<u64>, PawnError> {
        let request = encode_execute(func, input)?;
        let request_len = len_u32(request.len())?;
        let mut out = vec![0u64; out_len];
        let out_bytes = len_u32(
            out.len()
                .checked_mul(size_of::<u64>())
                .ok_or(PawnError::Io(ERROR_INVALID_PARAMETER.0))?,
        )?;
        let mut written: u32 = 0;
        let out_ptr = if out_bytes == 0 {
            None
        } else {
            Some(out.as_mut_ptr().cast::<c_void>())
        };
        unsafe {
            DeviceIoControl(
                self.handle.as_win32(),
                IOCTL_PIO_EXECUTE_FN,
                Some(request.as_ptr().cast::<c_void>()),
                request_len,
                out_ptr,
                out_bytes,
                Some(&mut written),
                None,
            )
        }
        .map_err(|err| map_win32_error(&err, false))?;
        out.truncate((written as usize) / size_of::<u64>());
        Ok(out)
    }
}

/// Map a `probe_version()` result into `PawnIoStatus`.
pub fn classify_probe_result(result: Result<PawnVersion, PawnError>) -> PawnIoStatus {
    match result {
        Ok(version) if version >= PAWNIO_MIN_VERSION => PawnIoStatus::Installed {
            version: version.to_string(),
        },
        Ok(version) => PawnIoStatus::TooOld {
            version: Some(version.to_string()),
        },
        Err(PawnError::NoVersion) => PawnIoStatus::TooOld { version: None },
        Err(PawnError::NotInstalled) => PawnIoStatus::NotInstalled,
        Err(PawnError::AccessDenied) => PawnIoStatus::NeedsAdmin,
        Err(err) => PawnIoStatus::Unsupported(err.to_string()),
    }
}

/// Pure Intel TjMax decoder from `MSR_IA32_TEMPERATURE_TARGET` (`0x1A2`, bits `[23:16]`).
pub fn decode_intel_tjmax(msr_1a2: u64) -> Option<f32> {
    let tjmax = ((msr_1a2 >> 16) & 0xFF) as u32;
    if tjmax == 0 {
        None
    } else {
        Some(tjmax as f32)
    }
}

/// Pure Intel digital thermal sensor decoder from `0x19C`/`0x1B1`.
///
/// Requires valid bit 31 (`0x8000_0000`) and finite positive `tjmax_c`.
pub fn decode_intel_temp_c(therm_status: u64, tjmax_c: f32) -> Option<f32> {
    if !tjmax_c.is_finite() || tjmax_c <= 0.0 || (therm_status & 0x8000_0000) == 0 {
        return None;
    }
    let delta_t = ((therm_status >> 16) & 0x7F) as f32;
    let temp_c = tjmax_c - delta_t;
    (MIN_VALID_TEMP_C..=MAX_VALID_TEMP_C)
        .contains(&temp_c)
        .then_some(temp_c)
}

/// Pure Intel RAPL energy unit decoder from `MSR_RAPL_POWER_UNIT` (`0x606`, bits `[12:8]`).
///
/// Core CPUs use `1 / 2^esu` Joules; Silvermont/Airmont Atom parts use `2^esu` micro-Joules.
pub fn decode_intel_energy_unit_j(msr_606: u64, is_atom_silvermont: bool) -> Option<f64> {
    let esu = ((msr_606 >> 8) & 0x1F) as u32;
    if esu == 0 || esu > 20 {
        return None;
    }
    let scale = 1u64.checked_shl(esu)? as f64;
    let unit = if is_atom_silvermont {
        1e-6 * scale
    } else {
        1.0 / scale
    };
    (unit.is_finite() && unit > 0.0).then_some(unit)
}

/// Compute average power (Watts) across a 32-bit wrapping RAPL energy counter.
///
/// Uses `u32::wrapping_sub` (exact wraparound, no off-by-one error) and rejects intervals outside
/// `0.05s..=600.0s` or powers outside `0.1W..=500.0W`.
pub fn compute_rapl_power_w(
    prev_raw: u32,
    curr_raw: u32,
    energy_unit_j: f64,
    dt_secs: f64,
) -> Option<f32> {
    if !energy_unit_j.is_finite()
        || energy_unit_j <= 0.0
        || !dt_secs.is_finite()
        || !(RAPL_MIN_DT_SECS..=RAPL_MAX_DT_SECS).contains(&dt_secs)
    {
        return None;
    }
    let delta = curr_raw.wrapping_sub(prev_raw);
    if delta == 0 {
        return None;
    }
    let watts = (delta as f64 * energy_unit_j) / dt_secs;
    (watts.is_finite() && (MIN_VALID_POWER_W..=MAX_VALID_POWER_W).contains(&watts))
        .then_some(watts as f32)
}

/// Linux `k10temp` fixed Tctl offset for AMD Family `0x17` (Zen / Zen+) parts.
pub fn amd_k10temp_offset(family: u32, brand: &str) -> f64 {
    const OFFSETS: [(&str, f64); 8] = [
        ("1600X", 20.0),
        ("1700X", 20.0),
        ("1800X", 20.0),
        ("2700X", 10.0),
        ("Threadripper 19", 27.0),
        ("Threadripper 29", 27.0),
        ("TR 19", 27.0),
        ("TR 29", 27.0),
    ];
    if family != 0x17 {
        return 0.0;
    }
    OFFSETS
        .iter()
        .find(|(pattern, _)| brand.contains(pattern))
        .map_or(0.0, |&(_, offset)| offset)
}

/// Pure AMD Zen (`0x17..=0x1A`) Tctl decoder from SMN `0x0005_9800`.
pub fn decode_amd_tctl_c(smn_raw: u32, family: u32, brand: &str) -> Option<f32> {
    let range_adj = (smn_raw & 0x0008_0000) != 0 || (smn_raw & 0x0003_0000) == 0x0003_0000;
    let mut temp_c = ((smn_raw >> 21) & 0x7FF) as f64 * 0.125;
    if range_adj {
        temp_c -= 49.0;
    }
    temp_c -= amd_k10temp_offset(family, brand);
    if !temp_c.is_finite() {
        return None;
    }
    let val = temp_c as f32;
    (AMD_MIN_VALID_TEMP_C..=AMD_MAX_VALID_TEMP_C)
        .contains(&val)
        .then_some(val)
}

/// Pure AMD energy unit decoder from `MSR_PWR_UNIT` (`0xC001_0299`, bits `[12:8]`).
pub fn decode_amd_energy_unit_j(msr_c001_0299: u64) -> Option<f64> {
    let esu = ((msr_c001_0299 >> 8) & 0x1F) as i32;
    if esu <= 0 || esu > 20 {
        return None;
    }
    let unit = 0.5_f64.powi(esu);
    (unit.is_finite() && unit > 0.0).then_some(unit)
}

/// Build the ordered module search paths:
/// `<exe_dir>\modules\<file>` -> `%ProgramData%\WatchGame\modules\<file>` -> `%LOCALAPPDATA%\WatchGame\modules\<file>`.
pub fn candidate_module_paths(file: &str) -> Vec<PathBuf> {
    let mut paths = Vec::with_capacity(3);
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            paths.push(dir.join("modules").join(file));
        }
    }
    if let Some(program_data) = std::env::var_os("ProgramData").filter(|s| !s.is_empty()) {
        paths.push(
            PathBuf::from(program_data)
                .join("WatchGame")
                .join("modules")
                .join(file),
        );
    }
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA").filter(|s| !s.is_empty()) {
        paths.push(
            PathBuf::from(local_app_data)
                .join("WatchGame")
                .join("modules")
                .join(file),
        );
    }
    paths
}

/// Locate a signed PawnIO module file across the sanctioned external `modules\` directories.
pub fn find_module_path(file: &str) -> Option<PathBuf> {
    candidate_module_paths(file)
        .into_iter()
        .find(|p| p.is_file())
}

/// Compute lowercase hexadecimal SHA-256 digest (pure Rust FIPS 180-4, zero extra crate deps).
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5, 0x3956_c25b, 0x59f1_11f1, 0x923f_82a4, 0xab1c_5ed5,
        0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3, 0x72be_5d74, 0x80de_b1fe, 0x9bdc_06a7, 0xc19b_f174,
        0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc, 0x2de9_2c6f, 0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da,
        0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7, 0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967,
        0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc, 0x5338_0d13, 0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85,
        0xa2bf_e8a1, 0xa81a_664b, 0xc24b_8b70, 0xc76c_51a3, 0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070,
        0x19a4_c116, 0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5, 0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
        0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208, 0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7, 0xc671_78f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09_e667, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a,
        0x510e_527f, 0x9b05_688c, 0x1f83_d9ab, 0x5be0_cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    let (chunks, _) = padded.as_chunks::<64>();
    for chunk in chunks {
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let off = i * 4;
            *word = u32::from_be_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut hex = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{word:08x}");
    }
    hex
}

pub fn verify_module_sha256(bytes: &[u8], expected_hex: &str) -> bool {
    sha256_hex(bytes).eq_ignore_ascii_case(expected_hex.trim())
}

/// RAII thread affinity guard pinned to a logical processor via `SetThreadGroupAffinity`.
///
/// Uses the `GetCurrentThread()` pseudo-handle only during calls; stores no raw `HANDLE`.
pub struct ThreadAffinityGuard {
    prev: GROUP_AFFINITY,
    active: bool,
}

impl ThreadAffinityGuard {
    /// Pin the calling thread to `logical_idx` (mapped across Windows processor groups).
    pub fn pin_logical(logical_idx: usize) -> Option<Self> {
        let (group, bit) = logical_index_to_group_bit(logical_idx)?;
        if bit >= usize::BITS as usize {
            return None;
        }
        let target = GROUP_AFFINITY {
            Mask: 1usize << bit,
            Group: group,
            Reserved: [0; 3],
        };
        let mut prev = GROUP_AFFINITY::default();
        let ok = unsafe { SetThreadGroupAffinity(GetCurrentThread(), &target, Some(&mut prev)) };
        if ok.as_bool() {
            Some(Self { prev, active: true })
        } else {
            None
        }
    }
}

impl Drop for ThreadAffinityGuard {
    fn drop(&mut self) {
        if self.active {
            let mut ignored = GROUP_AFFINITY::default();
            unsafe {
                let _ = SetThreadGroupAffinity(
                    GetCurrentThread(),
                    &self.prev,
                    Some(&mut ignored),
                );
            }
            self.active = false;
        }
    }
}

fn logical_index_to_group_bit(logical_idx: usize) -> Option<(u16, usize)> {
    let group_count = unsafe { GetActiveProcessorGroupCount() };
    let mut rem = logical_idx;
    for group in 0..group_count {
        let count = unsafe { GetActiveProcessorCount(group) } as usize;
        if count == 0 {
            continue;
        }
        if rem < count {
            return Some((group, rem));
        }
        rem -= count;
    }
    None
}

/// RAII guard for named cross-process mutexes (e.g. `Global\Access_PCI` for AMD SMN access).
///
/// Stores only `OwnedWinHandle` (never raw `HANDLE`) and releases mutex ownership before closing.
pub struct GlobalMutexGuard {
    handle: OwnedWinHandle,
}

impl GlobalMutexGuard {
    pub fn acquire(name: &str, timeout: Duration) -> Result<Option<Self>, u32> {
        let wide = to_wide_null(name);
        let millis = u32::try_from(timeout.as_millis())
            .unwrap_or(u32::MAX)
            .min(INFINITE.saturating_sub(1));

        let created = unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) };
        let raw = match created {
            Ok(h) => h,
            Err(denied) if extract_win32_code(&denied) == ERROR_ACCESS_DENIED.0 => unsafe {
                OpenMutexW(
                    SYNCHRONIZATION_SYNCHRONIZE | MUTEX_MODIFY_STATE,
                    false,
                    PCWSTR(wide.as_ptr()),
                )
            }
            .map_err(|_| extract_win32_code(&denied))?,
            Err(other) => return Err(extract_win32_code(&other)),
        };

        let handle =
            OwnedWinHandle::from_win32(raw).map_err(|e| e.raw_os_error().unwrap_or(0) as u32)?;
        let waited = unsafe { WaitForSingleObject(handle.as_win32(), millis) };
        if waited == WAIT_OBJECT_0 || waited == WAIT_ABANDONED {
            Ok(Some(Self { handle }))
        } else if waited == WAIT_TIMEOUT {
            Ok(None)
        } else {
            Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32)
        }
    }
}

impl Drop for GlobalMutexGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.handle.as_win32());
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PawnCpuReading {
    pub pkg_temp_c: Option<f32>,
    pub core_max_temp_c: Option<f32>,
    pub p_core_temp_c: Option<f32>,
    pub e_core_temp_c: Option<f32>,
    pub pkg_power_w: Option<f32>,
    pub pp0_power_w: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CpuVendorKind {
    Intel,
    Amd,
    Other,
}

#[derive(Debug, Clone, Copy)]
struct CpuIdInfo {
    vendor: CpuVendorKind,
    family: u32,
    model: u32,
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn detect_cpuid() -> CpuIdInfo {
    #[cfg(target_arch = "x86")]
    use core::arch::x86::__cpuid;
    #[cfg(target_arch = "x86_64")]
    use core::arch::x86_64::__cpuid;

    let leaf0 = __cpuid(0);
    let mut vendor_bytes = [0u8; 12];
    vendor_bytes[0..4].copy_from_slice(&leaf0.ebx.to_le_bytes());
    vendor_bytes[4..8].copy_from_slice(&leaf0.edx.to_le_bytes());
    vendor_bytes[8..12].copy_from_slice(&leaf0.ecx.to_le_bytes());

    let vendor = match &vendor_bytes {
        b"GenuineIntel" => CpuVendorKind::Intel,
        b"AuthenticAMD" => CpuVendorKind::Amd,
        _ => CpuVendorKind::Other,
    };

    if leaf0.eax < 1 {
        return CpuIdInfo {
            vendor,
            family: 0,
            model: 0,
        };
    }

    let leaf1 = __cpuid(1);
    let eax = leaf1.eax;
    let base_family = (eax >> 8) & 0xF;
    let ext_family = (eax >> 20) & 0xFF;
    let family = if base_family == 0xF {
        base_family + ext_family
    } else {
        base_family
    };
    let base_model = (eax >> 4) & 0xF;
    let ext_model = (eax >> 16) & 0xF;
    let model = if base_family == 0x6 || base_family == 0xF {
        (ext_model << 4) | base_model
    } else {
        base_model
    };

    CpuIdInfo {
        vendor,
        family,
        model,
    }
}

#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
fn detect_cpuid() -> CpuIdInfo {
    CpuIdInfo {
        vendor: CpuVendorKind::Other,
        family: 0,
        model: 0,
    }
}

fn is_intel_silvermont_airmont(family: u32, model: u32) -> bool {
    family == 0x06 && matches!(model, 0x37 | 0x4A | 0x4D | 0x5A | 0x5D | 0x4C)
}

enum PawnBackend {
    IntelMsr {
        tjmax_c: f32,
        energy_unit_j: Option<f64>,
    },
    AmdFamily17 {
        family: u32,
        brand: String,
        energy_unit_j: Option<f64>,
    },
}

/// High-precision CPU temperature and RAPL power reader backed by PawnIO direct IOCTL.
pub struct PawnCpuReader {
    module: PawnModule,
    backend: PawnBackend,
    prev_pkg_energy: Option<u32>,
    prev_pp0_energy: Option<u32>,
    last_energy_at: Option<Instant>,
}

impl PawnCpuReader {
    /// Probe PawnIO driver only when `enabled` is `true`; otherwise skip opening any device
    /// handle and return `PawnIoStatus::Unsupported("disabled by user")`.
    pub fn try_open_with_enabled(
        enabled: bool,
        topology: &CpuTopology,
        model_name: &str,
    ) -> (Option<Self>, PawnIoStatus) {
        if !enabled {
            return (
                None,
                PawnIoStatus::Unsupported("disabled by user".to_string()),
            );
        }
        Self::try_open(topology, model_name)
    }

    /// Probe PawnIO driver, locate and SHA-256-verify the signed module, and initialize cached
    /// constants (`TjMax`, `RAPL` unit).
    pub fn try_open(_topology: &CpuTopology, model_name: &str) -> (Option<Self>, PawnIoStatus) {
        let status = PawnModule::probe_status();
        let version = match &status {
            PawnIoStatus::Installed { version } => version.clone(),
            _ => return (None, status),
        };

        let cpuid = detect_cpuid();
        let (module_file, expected_sha) = match cpuid.vendor {
            CpuVendorKind::Intel => (INTEL_MSR_MODULE, INTEL_MSR_SHA256),
            CpuVendorKind::Amd if (0x17..=0x1A).contains(&cpuid.family) => {
                (AMD_F17_MODULE, AMD_F17_SHA256)
            }
            CpuVendorKind::Amd => {
                return (
                    None,
                    PawnIoStatus::Unsupported(format!(
                        "AMD family {:#x} not supported by {AMD_F17_MODULE}",
                        cpuid.family
                    )),
                );
            }
            CpuVendorKind::Other => {
                return (
                    None,
                    PawnIoStatus::Unsupported("unsupported CPU vendor for PawnIO MSR".to_string()),
                );
            }
        };

        let Some(module_path) = find_module_path(module_file) else {
            return (
                None,
                PawnIoStatus::ModuleMissing {
                    file: module_file.to_string(),
                },
            );
        };

        let blob = match std::fs::read(&module_path) {
            Ok(b) => b,
            Err(err) => {
                return (
                    None,
                    PawnIoStatus::Unsupported(format!("failed to read {module_file}: {err}")),
                );
            }
        };

        if !verify_module_sha256(&blob, expected_sha) {
            return (
                None,
                PawnIoStatus::Unsupported(format!("{module_file} SHA-256 verification failed")),
            );
        }

        let module = match PawnModule::load(&blob) {
            Ok(m) => m,
            Err(PawnError::NotInstalled) => return (None, PawnIoStatus::NotInstalled),
            Err(PawnError::AccessDenied) => return (None, PawnIoStatus::NeedsAdmin),
            Err(PawnError::NotSupported) => {
                return (
                    None,
                    PawnIoStatus::Unsupported(format!(
                        "{module_file} rejected this CPU/chipset"
                    )),
                );
            }
            Err(err) => return (None, PawnIoStatus::Unsupported(err.to_string())),
        };

        let backend = match cpuid.vendor {
            CpuVendorKind::Intel => {
                let raw_tjmax = match read_msr(&module, MSR_IA32_TEMPERATURE_TARGET) {
                    Ok(v) => v,
                    Err(err) => {
                        return (
                            None,
                            PawnIoStatus::Unsupported(format!(
                                "failed to read Intel TjMax MSR 0x1A2: {err}"
                            )),
                        );
                    }
                };
                let Some(tjmax_c) = decode_intel_tjmax(raw_tjmax) else {
                    return (
                        None,
                        PawnIoStatus::Unsupported("Intel CPU reported TjMax = 0".to_string()),
                    );
                };
                let is_atom = is_intel_silvermont_airmont(cpuid.family, cpuid.model);
                let energy_unit_j = read_msr(&module, MSR_RAPL_POWER_UNIT)
                    .ok()
                    .and_then(|v| decode_intel_energy_unit_j(v, is_atom));
                PawnBackend::IntelMsr {
                    tjmax_c,
                    energy_unit_j,
                }
            }
            CpuVendorKind::Amd => {
                let energy_unit_j = read_msr(&module, MSR_AMD_PWR_UNIT)
                    .ok()
                    .and_then(decode_amd_energy_unit_j);
                PawnBackend::AmdFamily17 {
                    family: cpuid.family,
                    brand: model_name.to_string(),
                    energy_unit_j,
                }
            }
            CpuVendorKind::Other => {
                return (
                    None,
                    PawnIoStatus::Unsupported("unsupported CPU vendor".to_string()),
                );
            }
        };

        debug!(%version, module = module_file, "PawnIO CPU reader opened");
        (
            Some(Self {
                module,
                backend,
                prev_pkg_energy: None,
                prev_pp0_energy: None,
                last_energy_at: None,
            }),
            PawnIoStatus::Installed { version },
        )
    }

    /// Sample temperatures and RAPL power counters (zero `Sleep(1)` calls).
    pub fn sample(&mut self, now: Instant, topology: &CpuTopology) -> PawnCpuReading {
        match &self.backend {
            PawnBackend::IntelMsr {
                tjmax_c,
                energy_unit_j,
            } => {
                let tjmax_c = *tjmax_c;
                let energy_unit_j = *energy_unit_j;
                self.sample_intel(now, topology, tjmax_c, energy_unit_j)
            }
            PawnBackend::AmdFamily17 {
                family,
                brand,
                energy_unit_j,
            } => {
                let family = *family;
                let energy_unit_j = *energy_unit_j;
                let tctl = read_amd_smn_tctl(&self.module, family, brand);
                let pkg_raw = read_msr(&self.module, MSR_AMD_PKG_ENERGY_STAT)
                    .ok()
                    .map(|v| v as u32);
                let core_raw = read_msr(&self.module, MSR_AMD_CORE_ENERGY_STAT)
                    .ok()
                    .map(|v| v as u32);
                let (pkg_power_w, pp0_power_w) =
                    self.update_rapl_powers(now, energy_unit_j, pkg_raw, core_raw);
                PawnCpuReading {
                    pkg_temp_c: tctl,
                    core_max_temp_c: tctl,
                    p_core_temp_c: None,
                    e_core_temp_c: None,
                    pkg_power_w,
                    pp0_power_w,
                }
            }
        }
    }

    fn sample_intel(
        &mut self,
        now: Instant,
        topology: &CpuTopology,
        tjmax_c: f32,
        energy_unit_j: Option<f64>,
    ) -> PawnCpuReading {
        let pkg_temp_c = {
            let _pin = ThreadAffinityGuard::pin_logical(0);
            read_msr(&self.module, MSR_IA32_PACKAGE_THERM_STATUS)
                .ok()
                .and_then(|v| decode_intel_temp_c(v, tjmax_c))
        };

        let mut core_max_temp_c: Option<f32> = None;
        let mut p_sum = 0.0f64;
        let mut p_cnt = 0usize;
        let mut e_sum = 0.0f64;
        let mut e_cnt = 0usize;

        let max_class = topology
            .cores
            .iter()
            .map(|c| c.efficiency_class)
            .max()
            .unwrap_or(0);

        for core in &topology.cores {
            let Some(&logical_idx) = core.logical_indices.first() else {
                continue;
            };
            let _pin = ThreadAffinityGuard::pin_logical(logical_idx);
            let Some(temp) = read_msr(&self.module, MSR_IA32_THERM_STATUS)
                .ok()
                .and_then(|v| decode_intel_temp_c(v, tjmax_c))
            else {
                continue;
            };
            core_max_temp_c = Some(core_max_temp_c.map_or(temp, |m| m.max(temp)));
            if !topology.has_hybrid || core.efficiency_class == max_class {
                p_sum += temp as f64;
                p_cnt += 1;
            } else {
                e_sum += temp as f64;
                e_cnt += 1;
            }
        }

        let p_core_temp_c = (p_cnt > 0).then(|| (p_sum / p_cnt as f64) as f32);
        let e_core_temp_c = (topology.has_hybrid && e_cnt > 0).then(|| (e_sum / e_cnt as f64) as f32);

        let (pkg_raw, pp0_raw) = {
            let _pin = ThreadAffinityGuard::pin_logical(0);
            let pkg = read_msr(&self.module, MSR_PKG_ENERGY_STATUS)
                .ok()
                .map(|v| v as u32);
            let pp0 = read_msr(&self.module, MSR_PP0_ENERGY_STATUS)
                .ok()
                .map(|v| v as u32);
            (pkg, pp0)
        };

        let (pkg_power_w, pp0_power_w) =
            self.update_rapl_powers(now, energy_unit_j, pkg_raw, pp0_raw);

        PawnCpuReading {
            pkg_temp_c,
            core_max_temp_c,
            p_core_temp_c,
            e_core_temp_c,
            pkg_power_w,
            pp0_power_w,
        }
    }

    fn update_rapl_powers(
        &mut self,
        now: Instant,
        energy_unit_j: Option<f64>,
        pkg_raw: Option<u32>,
        pp0_raw: Option<u32>,
    ) -> (Option<f32>, Option<f32>) {
        let Some(unit_j) = energy_unit_j else {
            return (None, None);
        };
        let dt_opt = self
            .last_energy_at
            .map(|prev| now.saturating_duration_since(prev).as_secs_f64());

        // If interval is too short (< 0.05s), keep previous baseline intact so the next call
        // gets a valid window. If too long (> 600s), reset baseline without reporting a spike.
        if let Some(dt) = dt_opt {
            if dt < RAPL_MIN_DT_SECS {
                return (None, None);
            }
        }

        let pkg_power_w = match (self.prev_pkg_energy, pkg_raw, dt_opt) {
            (Some(prev), Some(curr), Some(dt)) => compute_rapl_power_w(prev, curr, unit_j, dt),
            _ => None,
        };
        let pp0_power_w = match (self.prev_pp0_energy, pp0_raw, dt_opt) {
            (Some(prev), Some(curr), Some(dt)) => compute_rapl_power_w(prev, curr, unit_j, dt),
            _ => None,
        };

        if let Some(curr) = pkg_raw {
            self.prev_pkg_energy = Some(curr);
        }
        if let Some(curr) = pp0_raw {
            self.prev_pp0_energy = Some(curr);
        }
        if pkg_raw.is_some() || pp0_raw.is_some() {
            self.last_energy_at = Some(now);
        }

        (pkg_power_w, pp0_power_w)
    }
}

fn read_msr(module: &PawnModule, msr: u32) -> Result<u64, PawnError> {
    let out = module.execute("ioctl_read_msr", &[msr as u64], 1)?;
    out.first()
        .copied()
        .ok_or(PawnError::Io(ERROR_INVALID_DATA.0))
}

fn read_amd_smn_tctl(module: &PawnModule, family: u32, brand: &str) -> Option<f32> {
    let _guard = match GlobalMutexGuard::acquire(AMD_PCI_MUTEX_NAME, PCI_MUTEX_TIMEOUT) {
        Ok(Some(g)) => g,
        Ok(None) => {
            debug!("Global\\Access_PCI mutex busy; skipping AMD SMN read");
            return None;
        }
        Err(code) => {
            debug!(win32_error = code, "failed to acquire Global\\Access_PCI");
            return None;
        }
    };
    let out = module
        .execute("ioctl_read_smn", &[SMN_AMD_THM_TCON_CUR_TMP as u64], 1)
        .ok()?;
    let raw = u32::try_from(*out.first()?).ok()?;
    decode_amd_tctl_c(raw, family, brand)
}

/// Exponential backoff controller preventing repeated `CreateFileW` calls or log spam when PawnIO
/// is missing, outdated, unelevated, missing modules, or unsupported.
#[derive(Debug, Clone)]
pub struct PawnBackoff {
    status: PawnIoStatus,
    given_up: bool,
    attempt: u32,
    countdown: u32,
    last_logged_status: Option<PawnIoStatus>,
}

impl Default for PawnBackoff {
    fn default() -> Self {
        Self::new()
    }
}

impl PawnBackoff {
    pub fn new() -> Self {
        Self {
            status: PawnIoStatus::Unknown,
            given_up: false,
            attempt: 0,
            countdown: 0,
            last_logged_status: None,
        }
    }

    pub fn status(&self) -> &PawnIoStatus {
        &self.status
    }

    pub fn is_given_up(&self) -> bool {
        self.given_up
    }

    /// Returns `true` when it is permitted to attempt `PawnCpuReader::try_open`.
    /// When returning `false`, decrements the internal retry countdown.
    pub fn should_try_open(&mut self) -> bool {
        if self.given_up {
            return false;
        }
        if self.countdown > 0 {
            self.countdown -= 1;
            return false;
        }
        true
    }

    /// Record the outcome of an open attempt and arm the next exponential backoff interval.
    pub fn record_outcome(&mut self, opened: bool, status: PawnIoStatus) {
        let changed = self.last_logged_status.as_ref() != Some(&status);
        if changed {
            if opened {
                debug!(?status, "PawnIO sensor backend active");
            } else {
                warn!(?status, "PawnIO unavailable; falling back to PDH/ACPI");
            }
            self.last_logged_status = Some(status.clone());
        }

        self.status = status.clone();
        if opened {
            self.attempt = 0;
            self.countdown = 0;
            self.given_up = false;
            return;
        }

        if matches!(status, PawnIoStatus::Unsupported(_)) {
            self.given_up = true;
            self.countdown = u32::MAX;
            return;
        }

        let shift = self.attempt.min(4);
        let delay = PAWN_RETRY_BASE_POLLS
            .saturating_mul(1u32 << shift)
            .min(PAWN_RETRY_MAX_POLLS);
        self.attempt = self.attempt.saturating_add(1);
        self.countdown = delay;
    }

    /// Current remaining polls before the next retry attempt.
    pub fn remaining_polls(&self) -> u32 {
        self.countdown
    }

    /// Mark PawnIO disabled by configuration without probing the driver.
    pub fn set_disabled(&mut self, reason: impl Into<String>) {
        let status = PawnIoStatus::Unsupported(reason.into());
        if self.last_logged_status.as_ref() != Some(&status) {
            tracing::info!(?status, "PawnIO disabled by configuration; using PDH/ACPI fallback");
            self.last_logged_status = Some(status.clone());
        }
        self.status = status;
        self.given_up = true;
        self.countdown = u32::MAX;
    }

    /// Reset backoff state after PawnIO is re-enabled at runtime so the next poll can retry.
    pub fn reset_for_reenable(&mut self) {
        self.status = PawnIoStatus::Unknown;
        self.given_up = false;
        self.attempt = 0;
        self.countdown = 0;
        self.last_logged_status = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_fips_180_4_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn pawnio_execute_encoding_and_limits() {
        assert_eq!(IOCTL_PIO_LOAD_BINARY, 0xA1B2_2084);
        assert_eq!(IOCTL_PIO_EXECUTE_FN, 0xA1B2_2104);
        assert_eq!(IOCTL_PIO_VERSION, 0xA1B2_2184);

        let buf = encode_execute("ioctl_read_smn", &[0x0005_9800]).expect("valid encoding");
        assert_eq!(buf.len(), 40);
        assert_eq!(&buf[..14], b"ioctl_read_smn");
        assert!(buf[14..32].iter().all(|&b| b == 0));
        assert_eq!(&buf[32..], &0x0005_9800u64.to_le_bytes());

        assert!(matches!(
            encode_execute(&"x".repeat(32), &[]),
            Err(PawnError::NameTooLong)
        ));
        assert!(matches!(
            encode_execute("bad\0name", &[]),
            Err(PawnError::NameTooLong)
        ));
        assert!(encode_execute(&"a".repeat(31), &[]).is_ok());

        let v = |major, minor, patch| PawnVersion {
            major,
            minor,
            patch,
        };
        assert_eq!(decode_version(0x0002_0200), v(2, 2, 0));
        assert_eq!(decode_version(0x0002_0100), v(2, 1, 0));
        assert_eq!(decode_version(0x0002_0100).to_string(), "2.1.0");
        assert!(decode_version(0x0002_0009) < PAWNIO_MIN_VERSION);
    }

    #[test]
    fn intel_tjmax_and_dts_conversion() {
        assert_eq!(decode_intel_tjmax(0x0064_0000), Some(100.0));
        assert_eq!(decode_intel_tjmax(0), None);
        assert_eq!(decode_intel_tjmax(0xFF00_0000), None);

        let temp = decode_intel_temp_c(0x8835_0000, 100.0).expect("valid DTS");
        assert!((temp - 47.0).abs() < 1e-5);
        // Valid bit 31 cleared -> None
        assert_eq!(decode_intel_temp_c(0x0835_0000, 100.0), None);
        // Zero TjMax -> None
        assert_eq!(decode_intel_temp_c(0x8835_0000, 0.0), None);
        // Out of plausible range -> None
        assert_eq!(decode_intel_temp_c(0x885F_0000, 100.0), None); // 5°C
    }

    #[test]
    fn rapl_32bit_wraparound_and_dt_bounds() {
        let core_unit = decode_intel_energy_unit_j(14 << 8, false).expect("esu=14");
        assert!((core_unit - (1.0 / 16384.0)).abs() < 1e-12);
        let atom_unit = decode_intel_energy_unit_j(5 << 8, true).expect("atom esu=5");
        assert!((atom_unit - 32e-6).abs() < 1e-12);
        assert_eq!(decode_intel_energy_unit_j(0, false), None);
        assert_eq!(decode_intel_energy_unit_j(25 << 8, false), None);

        // Exact 32-bit wraparound: 0xFFFF_F000 -> 0x0000_1000 == 0x2000 (8192 ticks).
        let prev = 0xFFFF_F000u32;
        let curr = 0x0000_1000u32;
        assert_eq!(curr.wrapping_sub(prev), 0x2000);
        let unit = 0.01_f64;
        let p = compute_rapl_power_w(prev, curr, unit, 1.0).expect("wraparound power");
        assert!((p - 81.92).abs() < 1e-3, "got {p}");

        // dt bounds: < 0.05s or > 600s rejected
        assert_eq!(compute_rapl_power_w(100, 200, unit, 0.04), None);
        assert!(compute_rapl_power_w(100, 200, unit, 0.05).is_some());
        assert!(compute_rapl_power_w(0, 6000, unit, 600.0).is_some());
        assert_eq!(compute_rapl_power_w(0, 6000, unit, 600.1), None);
    }

    #[test]
    fn amd_tctl_range_and_k10temp_offsets() {
        // Zen 4: RANGE_SEL bit 19 set -> subtract 49°C
        let t_zen4 = decode_amd_tctl_c(0x5F3B_0000, 0x19, "AMD Ryzen 7 7700X 8-Core Processor")
            .expect("zen4 tctl");
        assert!((t_zen4 - 46.125).abs() < 1e-5, "got {t_zen4}");

        // Range bit 19 clear and TJ_SEL != 0b11 -> no 49°C offset
        let t_no_range = decode_amd_tctl_c(0x5F30_0000, 0x19, "AMD Ryzen 7 7700X 8-Core Processor")
            .expect("no range");
        assert!((t_no_range - 95.125).abs() < 1e-5, "got {t_no_range}");

        // TJ_SEL bits [17:16] == 0b11 -> also triggers -49°C
        let t_tjsel = decode_amd_tctl_c(0x5F33_0000, 0x19, "AMD Ryzen 7 7700X")
            .expect("tjsel");
        assert!((t_tjsel - 46.125).abs() < 1e-5, "got {t_tjsel}");

        // k10temp offsets for family 0x17 only
        assert!((amd_k10temp_offset(0x17, "AMD Ryzen 7 1700X Eight-Core Processor") - 20.0).abs() < 1e-9);
        assert!((amd_k10temp_offset(0x17, "AMD Ryzen 7 2700X Eight-Core Processor") - 10.0).abs() < 1e-9);
        assert!((amd_k10temp_offset(0x17, "AMD Ryzen Threadripper 2950X") - 27.0).abs() < 1e-9);
        assert!((amd_k10temp_offset(0x17, "TR 2950X") - 27.0).abs() < 1e-9);
        assert!(amd_k10temp_offset(0x17, "AMD Ryzen 7 2700 Eight-Core Processor").abs() < 1e-9);
        assert!(amd_k10temp_offset(0x19, "AMD Ryzen 7 1700X").abs() < 1e-9);

        let amd_unit = decode_amd_energy_unit_j(16 << 8).expect("amd esu=16");
        assert!((amd_unit - (1.0 / 65536.0)).abs() < 1e-12);
        assert_eq!(decode_amd_energy_unit_j(0), None);
    }

    #[test]
    fn pawnio_fallback_and_backoff() {
        assert_eq!(
            classify_probe_result(Err(PawnError::AccessDenied)),
            PawnIoStatus::NeedsAdmin
        );
        assert_eq!(
            classify_probe_result(Err(PawnError::NotInstalled)),
            PawnIoStatus::NotInstalled
        );
        assert_eq!(
            classify_probe_result(Err(PawnError::NoVersion)),
            PawnIoStatus::TooOld { version: None }
        );
        assert_eq!(
            classify_probe_result(Ok(PawnVersion {
                major: 2,
                minor: 0,
                patch: 0
            })),
            PawnIoStatus::TooOld {
                version: Some("2.0.0".to_string())
            }
        );
        assert_eq!(
            classify_probe_result(Ok(PawnVersion {
                major: 2,
                minor: 2,
                patch: 0
            })),
            PawnIoStatus::Installed {
                version: "2.2.0".to_string()
            }
        );

        let mut backoff = PawnBackoff::new();
        assert!(backoff.should_try_open());
        backoff.record_outcome(false, PawnIoStatus::NeedsAdmin);
        assert_eq!(backoff.status(), &PawnIoStatus::NeedsAdmin);
        assert_eq!(backoff.remaining_polls(), 30);
        for _ in 0..30 {
            assert!(!backoff.should_try_open());
        }
        assert!(backoff.should_try_open());
        backoff.record_outcome(false, PawnIoStatus::NeedsAdmin);
        assert_eq!(backoff.remaining_polls(), 60);

        // Unsupported transitions to permanent GivenUp.
        backoff.record_outcome(false, PawnIoStatus::Unsupported("not supported".into()));
        assert!(backoff.is_given_up());
        for _ in 0..500 {
            assert!(!backoff.should_try_open());
        }
    }

    #[test]
    #[ignore = "needs PawnIO >= 2.1.0, IntelMSR.bin in modules\\, and an elevated terminal"]
    fn live_pawnio_intel_msr_admin() {
        let topo = crate::cpu::CpuCollector::new().topology().clone();
        let model = crate::cpu::read_cpu_model_name();
        let (reader_opt, status) = PawnCpuReader::try_open(&topo, &model);
        assert!(
            matches!(status, PawnIoStatus::Installed { .. }),
            "unexpected status: {status:?}"
        );
        let mut reader = reader_opt.expect("PawnCpuReader should open when elevated");
        let _warm = reader.sample(Instant::now(), &topo);
        std::thread::sleep(Duration::from_millis(200));
        let reading = reader.sample(Instant::now(), &topo);
        println!("live PawnIO reading: {reading:?}");
        assert!(reading.pkg_temp_c.is_some_and(|t| (20.0..=105.0).contains(&t)));
        assert!(reading.pkg_power_w.is_some_and(|p| p > 1.0));
    }
}
