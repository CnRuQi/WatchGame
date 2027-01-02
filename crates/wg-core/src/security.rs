//! Explicit per-user security descriptors for named kernel objects (named pipe, single-instance
//! mutex, cross-process UI events).
//!
//! Without an explicit descriptor, objects created by an elevated daemon inherit a DACL that
//! grants write access only to elevated Administrators — and objects created by High Integrity
//! processes carry a High IL default label, so Medium IL (non-elevated) clients get
//! `ERROR_ACCESS_DENIED` (verified on real hardware: `NamedPipeClientStream` connect failed with
//! access denied against an elevated WatchGame daemon while succeeding against a non-elevated one).
//!
//! The descriptor grants access to Local SYSTEM (`SY`), Administrators (`BA`), and the current
//! user SID (both elevated and non-elevated tokens of the same user share that SID). It also assigns
//! a Medium mandatory integrity label (`S:(ML;;NW;;;ME)`) so Medium IL processes can open and write
//! the pipe, while Low IL sandboxed processes and other Windows user accounts are denied access.

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::OnceLock;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_USER, TokenUser,
    TOKEN_QUERY,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::handle::OwnedWinHandle;

/// RAII owner of a self-relative `SECURITY_DESCRIPTOR` plus `SECURITY_ATTRIBUTES`.
pub struct SecurityAttributesGuard {
    sa: SECURITY_ATTRIBUTES,
    desc: PSECURITY_DESCRIPTOR,
}

impl SecurityAttributesGuard {
    pub fn as_ptr(&self) -> *const SECURITY_ATTRIBUTES {
        &self.sa
    }
}

impl Drop for SecurityAttributesGuard {
    fn drop(&mut self) {
        if !self.desc.0.is_null() {
            unsafe {
                let _ = LocalFree(HLOCAL(self.desc.0));
            }
            self.desc.0 = std::ptr::null_mut();
        }
    }
}

fn current_user_sid_string() -> Option<String> {
    let mut token_raw = windows::Win32::Foundation::HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token_raw) }.ok()?;
    let token = OwnedWinHandle::from_win32(token_raw).ok()?;

    let mut needed = 0u32;
    let _ = unsafe { GetTokenInformation(token.as_win32(), TokenUser, None, 0, &mut needed) };
    if needed < size_of::<TOKEN_USER>() as u32 {
        return None;
    }
    // TokenUser returns a SID_AND_ATTRIBUTES followed by the variable-length SID bytes.
    let mut buf = vec![0u8; needed as usize];
    unsafe {
        GetTokenInformation(
            token.as_win32(),
            TokenUser,
            Some(buf.as_mut_ptr() as *mut c_void),
            needed,
            &mut needed,
        )
    }
    .ok()?;
    let tu = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
    let sid = tu.User.Sid;
    if sid.0.is_null() {
        return None;
    }
    let mut pwstr = PWSTR::null();
    unsafe { ConvertSidToStringSidW(sid, &mut pwstr) }.ok()?;
    if pwstr.is_null() {
        return None;
    }
    let mut len = 0usize;
    unsafe {
        while *pwstr.0.add(len) != 0 {
            len += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(pwstr.0, len));
        let _ = LocalFree(HLOCAL(pwstr.0 as *mut c_void));
        Some(s)
    }
}

fn sddl_string() -> Option<&'static str> {
    static SDDL: OnceLock<Option<String>> = OnceLock::new();
    SDDL.get_or_init(|| {
        current_user_sid_string().map(|sid| {
            format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{sid})S:(ML;;NW;;;ME)")
        })
    })
    .as_deref()
}

/// Build a `SECURITY_ATTRIBUTES` granting access to the current user + SYSTEM + Administrators
/// with a Medium integrity label. Returns `None` if the OS refuses to build the descriptor (callers
/// fall back to passing `None` security attributes rather than failing startup).
pub fn current_user_security_attributes() -> Option<SecurityAttributesGuard> {
    let sddl = sddl_string()?;
    let wide: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
    let mut desc = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(wide.as_ptr()),
            1, // SDDL_REVISION_1
            &mut desc,
            None,
        )
    }
    .ok()?;
    if desc.0.is_null() {
        return None;
    }
    Some(SecurityAttributesGuard {
        sa: SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: desc.0,
            bInheritHandle: windows::Win32::Foundation::FALSE,
        },
        desc,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_user_security_attributes_build_and_convert() {
        let sid = current_user_sid_string().expect("current user SID");
        assert!(sid.starts_with("S-1-"), "expected SID string, got {sid}");
        let guard = current_user_security_attributes().expect("build SD");
        assert_eq!(
            guard.sa.nLength as usize,
            size_of::<SECURITY_ATTRIBUTES>()
        );
        assert!(!guard.sa.lpSecurityDescriptor.is_null());
    }
}
