use std::ffi::c_void;
use std::io;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, ERROR_INVALID_PARAMETER, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenElevation,
    TokenIntegrityLevel, TOKEN_ELEVATION, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};

const SECURITY_MANDATORY_MEDIUM_RID: u32 = 0x0000_2000;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, CreateWaitableTimerExW, GetCurrentProcess, GetProcessHandleCount,
    OpenProcess, OpenProcessToken, ResetEvent, SetEvent, SetWaitableTimer, WaitForMultipleObjects,
    WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, SYNCHRONIZATION_ACCESS_RIGHTS,
    TIMER_ALL_ACCESS,
};

fn win_err_to_io(err: windows::core::Error) -> io::Error {
    let code = err.code().0 as u32;
    if (code & 0xFFFF_0000) == 0x8007_0000 {
        io::Error::from_raw_os_error((code & 0xFFFF) as i32)
    } else {
        io::Error::other(err)
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// RAII wrapper around a Win32 kernel `HANDLE`, backed by `std::os::windows::io::OwnedHandle`.
///
/// Always prefer storing `OwnedWinHandle` instead of raw `HANDLE` inside structs.
#[derive(Debug)]
pub struct OwnedWinHandle {
    inner: OwnedHandle,
}

impl OwnedWinHandle {
    /// Take ownership of a Win32 `HANDLE`. Returns an error for null or `INVALID_HANDLE_VALUE`.
    ///
    /// # Safety
    /// The caller must transfer exclusive ownership of a valid, open handle that is not a
    /// pseudo-handle (e.g. do not pass `GetCurrentProcess()`).
    pub fn from_win32(handle: HANDLE) -> io::Result<Self> {
        if handle.0.is_null() || handle == INVALID_HANDLE_VALUE {
            let last = io::Error::last_os_error();
            return if last.raw_os_error().unwrap_or(0) != 0 {
                Err(last)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid or null Win32 handle",
                ))
            };
        }
        // SAFETY: Caller transfers ownership of a validated non-null, non-INVALID handle.
        let owned = unsafe { OwnedHandle::from_raw_handle(handle.0 as RawHandle) };
        Ok(Self { inner: owned })
    }

    /// Borrow the underlying Win32 `HANDLE` for immediate Win32 API calls.
    #[inline]
    pub fn as_win32(&self) -> HANDLE {
        HANDLE(self.inner.as_raw_handle())
    }

    /// Duplicate this kernel handle via `DuplicateHandle`.
    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            inner: self.inner.try_clone()?,
        })
    }

    /// Raw handle integer value strictly for logging/debugging.
    #[inline]
    pub fn raw_value(&self) -> isize {
        self.inner.as_raw_handle() as isize
    }
}

/// Open a process handle with `PROCESS_QUERY_LIMITED_INFORMATION`.
pub fn open_process_query_limited(pid: u32) -> io::Result<OwnedWinHandle> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
        .map_err(win_err_to_io)?;
    OwnedWinHandle::from_win32(handle)
}

/// Open a process handle with `SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION`.
pub fn open_process_wait_handle(pid: u32) -> io::Result<OwnedWinHandle> {
    let handle = unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        )
    }
    .map_err(win_err_to_io)?;
    OwnedWinHandle::from_win32(handle)
}

/// RAII Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
#[derive(Debug)]
pub struct JobObjectGuard {
    handle: OwnedWinHandle,
}

impl JobObjectGuard {
    pub fn new() -> io::Result<Self> {
        let raw = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.map_err(win_err_to_io)?;
        let handle = OwnedWinHandle::from_win32(raw)?;

        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

        unsafe {
            SetInformationJobObject(
                handle.as_win32(),
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const c_void,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .map_err(win_err_to_io)?;

        Ok(Self { handle })
    }

    pub fn assign_process(&self, handle: HANDLE) -> io::Result<()> {
        unsafe { AssignProcessToJobObject(self.handle.as_win32(), handle) }.map_err(win_err_to_io)
    }

    pub fn assign_owned_process(&self, handle: &OwnedWinHandle) -> io::Result<()> {
        self.assign_process(handle.as_win32())
    }

    #[inline]
    pub fn as_win32(&self) -> HANDLE {
        self.handle.as_win32()
    }
}

/// Named Win32 mutex guard enforcing single-instance semantics.
#[derive(Debug)]
pub struct SingleInstanceGuard {
    _handle: OwnedWinHandle,
}

impl SingleInstanceGuard {
    /// Attempt to acquire the named mutex.
    ///
    /// Returns `Ok(None)` when another instance already owns the mutex name.
    pub fn acquire(name: &str) -> io::Result<Option<Self>> {
        let wide = to_wide_null(name);
        let sa = crate::security::current_user_security_attributes();
        let raw = unsafe { CreateMutexW(sa.as_ref().map(|g| g.as_ptr()), false, PCWSTR(wide.as_ptr())) }
            .map_err(win_err_to_io)?;
        let last_err = unsafe { GetLastError() };
        let handle = OwnedWinHandle::from_win32(raw)?;

        if last_err == ERROR_ALREADY_EXISTS {
            return Ok(None);
        }
        Ok(Some(Self { _handle: handle }))
    }
}

/// Waitable timer backed by `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`.
///
/// Never calls `timeBeginPeriod(1)`. Falls back to a standard waitable timer only if the OS
/// rejects the high-resolution flag with `ERROR_INVALID_PARAMETER`.
#[derive(Debug)]
pub struct HighResTimer {
    handle: OwnedWinHandle,
    high_res: bool,
}

impl HighResTimer {
    pub fn new() -> io::Result<Self> {
        let access = TIMER_ALL_ACCESS.0 | SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0000).0;
        match unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                access,
            )
        } {
            Ok(raw) => Ok(Self {
                handle: OwnedWinHandle::from_win32(raw)?,
                high_res: true,
            }),
            Err(err) => {
                let io_err = win_err_to_io(err);
                if io_err.raw_os_error() == Some(ERROR_INVALID_PARAMETER.0 as i32) {
                    let raw = unsafe {
                        CreateWaitableTimerExW(None, PCWSTR::null(), 0, access)
                    }
                    .map_err(win_err_to_io)?;
                    Ok(Self {
                        handle: OwnedWinHandle::from_win32(raw)?,
                        high_res: false,
                    })
                } else {
                    Err(io_err)
                }
            }
        }
    }

    pub fn is_high_resolution(&self) -> bool {
        self.high_res
    }

    fn arm(&self, dur: Duration) -> io::Result<()> {
        let hundred_ns = (dur.as_nanos() / 100)
            .max(1)
            .min(i64::MAX as u128) as i64;
        let due_time = -hundred_ns;
        unsafe { SetWaitableTimer(self.handle.as_win32(), &due_time, 0, None, None, false) }
            .map_err(win_err_to_io)
    }

    pub fn sleep_duration(&self, dur: Duration) -> io::Result<()> {
        if dur.is_zero() {
            return Ok(());
        }
        self.arm(dur)?;
        let rc = unsafe { WaitForSingleObject(self.handle.as_win32(), INFINITE) };
        if rc == WAIT_OBJECT_0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// Sleep for `dur` or wake immediately when `cancel` is signalled.
    ///
    /// Returns `Ok(true)` if cancelled, `Ok(false)` if the timer elapsed.
    pub fn sleep_or_cancel(&self, dur: Duration, cancel: &CancelSignal) -> io::Result<bool> {
        if cancel.is_cancelled() {
            return Ok(true);
        }
        if dur.is_zero() {
            return Ok(cancel.is_cancelled());
        }
        self.arm(dur)?;
        let handles = [cancel.event_handle(), self.handle.as_win32()];
        let rc = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
        if rc == WAIT_OBJECT_0 {
            Ok(true)
        } else if rc.0 == WAIT_OBJECT_0.0 + 1 {
            Ok(cancel.is_cancelled())
        } else if rc == WAIT_FAILED {
            Err(io::Error::last_os_error())
        } else {
            Ok(cancel.is_cancelled())
        }
    }
}

/// Thread-safe cancellation token paired with a manual-reset Win32 Event.
#[derive(Debug, Clone)]
pub struct CancelSignal {
    flag: Arc<AtomicBool>,
    event: Arc<OwnedWinHandle>,
}

impl CancelSignal {
    pub fn new() -> io::Result<Self> {
        let raw = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
            .map_err(win_err_to_io)?;
        let event = OwnedWinHandle::from_win32(raw)?;
        Ok(Self {
            flag: Arc::new(AtomicBool::new(false)),
            event: Arc::new(event),
        })
    }

    pub fn cancel(&self) {
        self.flag.store(true, Ordering::Release);
        let _ = unsafe { SetEvent(self.event.as_win32()) };
    }

    pub fn reset(&self) {
        self.flag.store(false, Ordering::Release);
        let _ = unsafe { ResetEvent(self.event.as_win32()) };
    }

    #[inline]
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }

    #[inline]
    pub fn event_handle(&self) -> HANDLE {
        self.event.as_win32()
    }

    /// Wait up to `dur` for cancellation. Returns `true` if cancelled before timeout.
    pub fn wait_timeout(&self, dur: Duration) -> bool {
        if self.is_cancelled() {
            return true;
        }
        let timeout_ms = dur.as_millis().min((u32::MAX - 1) as u128) as u32;
        let rc = unsafe { WaitForSingleObject(self.event.as_win32(), timeout_ms) };
        if rc == WAIT_TIMEOUT {
            self.is_cancelled()
        } else {
            rc == WAIT_OBJECT_0 || self.is_cancelled()
        }
    }
}

/// Return whether the current process token is elevated (Administrator).
///
/// Fails closed to `false` on any Win32 error.
pub fn is_current_process_elevated() -> bool {
    let mut raw_token = HANDLE::default();
    let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) };
    if opened.is_err() {
        return false;
    }
    let Ok(token) = OwnedWinHandle::from_win32(raw_token) else {
        return false;
    };

    let mut elevation = TOKEN_ELEVATION::default();
    let mut return_len: u32 = 0;
    let ok = unsafe {
        GetTokenInformation(
            token.as_win32(),
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut c_void),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut return_len,
        )
    };
    ok.is_ok() && elevation.TokenIsElevated != 0
}

/// Return whether the current process token runs below Medium Mandatory Level (e.g. Low IL).
///
/// Fails closed to `false` on any Win32 error.
pub fn is_low_integrity_process() -> bool {
    let mut raw_token = HANDLE::default();
    let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) };
    if opened.is_err() {
        return false;
    }
    let Ok(token) = OwnedWinHandle::from_win32(raw_token) else {
        return false;
    };

    let mut required_len: u32 = 0;
    let _ = unsafe {
        GetTokenInformation(
            token.as_win32(),
            TokenIntegrityLevel,
            None,
            0,
            &mut required_len,
        )
    };
    if required_len < size_of::<TOKEN_MANDATORY_LABEL>() as u32 {
        return false;
    }

    let mut buf = vec![0u64; (required_len as usize).div_ceil(size_of::<u64>())];
    let mut returned_len: u32 = 0;
    let ok = unsafe {
        GetTokenInformation(
            token.as_win32(),
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr() as *mut c_void),
            (buf.len() * size_of::<u64>()) as u32,
            &mut returned_len,
        )
    };
    if ok.is_err() {
        return false;
    }

    let label = unsafe { &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL) };
    let sid = label.Label.Sid;
    if sid.0.is_null() {
        return false;
    }
    let count_ptr = unsafe { GetSidSubAuthorityCount(sid) };
    if count_ptr.is_null() {
        return false;
    }
    let count = unsafe { *count_ptr };
    if count == 0 {
        return false;
    }
    let rid_ptr = unsafe { GetSidSubAuthority(sid, (count - 1) as u32) };
    if rid_ptr.is_null() {
        return false;
    }
    unsafe { *rid_ptr < SECURITY_MANDATORY_MEDIUM_RID }
}

/// Return the open kernel handle count of the current process (`0` if the query fails).
pub fn current_process_handle_count() -> u32 {
    let mut count: u32 = 0;
    if unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) }.is_ok() {
        count
    } else {
        0
    }
}
