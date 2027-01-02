use std::collections::{HashMap, HashSet};
use std::mem::size_of;
use std::time::Instant;

use wg_core::handle::open_process_query_limited;
use wg_core::model::ProcessEntry;
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, FILETIME};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{
    K32EnumProcesses, K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
};

const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;
const INITIAL_PID_CAP: usize = 1024;
const MAX_PID_CAP: usize = 65_536;

#[inline]
fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn basename_from_path(path: &str) -> String {
    path.rsplit(['\\', '/'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string()
}

#[derive(Debug, Clone, Copy)]
struct ProcTimeSample {
    create_time_100ns: u64,
    total_time_100ns: u64,
    sampled_at: Instant,
}

/// On-demand Top-N process scanner backed by `K32EnumProcesses` (no `CreateToolhelp32Snapshot`).
///
/// Every opened process handle is immediately wrapped in `OwnedWinHandle` and released before
/// moving to the next PID. Never run this continuously in the background when hidden.
#[derive(Debug)]
pub struct ProcessScanner {
    pid_buf: Vec<u32>,
    name_buf: Vec<u16>,
    prev_times: HashMap<u32, ProcTimeSample>,
    live_pids: HashSet<u32>,
    logical_cpu_count: usize,
}

impl Default for ProcessScanner {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessScanner {
    pub fn new() -> Self {
        let logical_cpu_count = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        Self {
            pid_buf: vec![0u32; INITIAL_PID_CAP],
            name_buf: vec![0u16; 512],
            prev_times: HashMap::with_capacity(256),
            live_pids: HashSet::with_capacity(256),
            logical_cpu_count,
        }
    }

    /// Enumerate live processes and return up to `top_n` sorted by CPU% desc, then memory desc.
    pub fn scan_top(&mut self, top_n: usize) -> Vec<ProcessEntry> {
        let now = Instant::now();
        let pid_count = self.enumerate_pids();
        self.live_pids.clear();

        let mut entries = Vec::with_capacity(pid_count.min(256));
        let cpu_count = self.logical_cpu_count.max(1) as u128;
        let thread_counts = query_thread_counts();

        for i in 0..pid_count {
            let pid = self.pid_buf[i];
            if pid == 0 {
                continue;
            }
            self.live_pids.insert(pid);

            let Ok(handle) = open_process_query_limited(pid) else {
                continue;
            };
            let raw = handle.as_win32();

            let mut cpu_pct = 0.0f32;
            let mut create_ft = FILETIME::default();
            let mut exit_ft = FILETIME::default();
            let mut kernel_ft = FILETIME::default();
            let mut user_ft = FILETIME::default();
            if unsafe { GetProcessTimes(raw, &mut create_ft, &mut exit_ft, &mut kernel_ft, &mut user_ft) }.is_ok() {
                let create_100ns = filetime_to_u64(create_ft);
                let total_100ns =
                    filetime_to_u64(kernel_ft).saturating_add(filetime_to_u64(user_ft));
                if let Some(prev) = self.prev_times.get(&pid) {
                    if prev.create_time_100ns == create_100ns {
                        let elapsed_100ns =
                            now.saturating_duration_since(prev.sampled_at).as_nanos() / 100;
                        let capacity = elapsed_100ns.saturating_mul(cpu_count);
                        if capacity > 0 {
                            let delta = total_100ns.saturating_sub(prev.total_time_100ns) as f64;
                            cpu_pct = ((delta / capacity as f64) * 100.0).clamp(0.0, 100.0) as f32;
                        }
                    }
                }
                self.prev_times.insert(
                    pid,
                    ProcTimeSample {
                        create_time_100ns: create_100ns,
                        total_time_100ns: total_100ns,
                        sampled_at: now,
                    },
                );
            }

            let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
                cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
                ..Default::default()
            };
            let memory_mb = if unsafe {
                K32GetProcessMemoryInfo(
                    raw,
                    &mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
                    size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
                )
            }
            .as_bool()
            {
                let bytes = if pmc.PrivateUsage > 0 {
                    pmc.PrivateUsage
                } else {
                    pmc.WorkingSetSize
                };
                (bytes as f64 / BYTES_PER_MIB) as f32
            } else {
                0.0
            };

            let exe_path = self.query_image_path(raw);
            let name = exe_path
                .as_deref()
                .map(basename_from_path)
                .unwrap_or_else(|| format!("pid-{pid}"));

            // `handle` (`OwnedWinHandle`) is dropped right here at end of iteration.
            entries.push(ProcessEntry {
                pid,
                name,
                exe_path,
                cpu_pct,
                memory_mb,
                thread_count: thread_counts.get(&pid).copied().unwrap_or(0),
            });
        }

        // Drop exited PIDs so the delta table stays bounded.
        self.prev_times.retain(|pid, _| self.live_pids.contains(pid));

        entries.sort_by(|a, b| {
            b.cpu_pct
                .total_cmp(&a.cpu_pct)
                .then_with(|| b.memory_mb.total_cmp(&a.memory_mb))
                .then_with(|| a.pid.cmp(&b.pid))
        });
        if top_n < entries.len() {
            entries.truncate(top_n);
        }
        entries
    }

    fn enumerate_pids(&mut self) -> usize {
        loop {
            let cap_bytes = (self.pid_buf.len() * size_of::<u32>()) as u32;
            let mut bytes_returned: u32 = 0;
            let ok = unsafe { K32EnumProcesses(self.pid_buf.as_mut_ptr(), cap_bytes, &mut bytes_returned) };
            if !ok.as_bool() {
                return 0;
            }
            if bytes_returned < cap_bytes || self.pid_buf.len() >= MAX_PID_CAP {
                return (bytes_returned as usize / size_of::<u32>()).min(self.pid_buf.len());
            }
            let next_len = (self.pid_buf.len() * 2).min(MAX_PID_CAP);
            self.pid_buf.resize(next_len, 0);
        }
    }

    fn query_image_path(&mut self, handle: windows::Win32::Foundation::HANDLE) -> Option<String> {
        let mut len = self.name_buf.len() as u32;
        if len == 0 {
            self.name_buf.resize(512, 0);
            len = self.name_buf.len() as u32;
        }
        let ok = unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_FORMAT(0),
                PWSTR(self.name_buf.as_mut_ptr()),
                &mut len,
            )
        };
        if ok.is_ok() && len > 0 {
            let slice_len = (len as usize).min(self.name_buf.len());
            return Some(String::from_utf16_lossy(&self.name_buf[..slice_len]));
        }
        None
    }
}

/// Enumerate per-process thread counts with one short-lived Toolhelp snapshot. The handle is
/// closed before returning; counts are joined onto the K32EnumProcesses result by PID.
fn query_thread_counts() -> HashMap<u32, u32> {
    let mut counts = HashMap::with_capacity(256);
    let snapshot = match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) } {
        Ok(h) if !h.is_invalid() => h,
        _ => return counts,
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut ok = unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok();
    while ok {
        counts.insert(entry.th32ProcessID, entry.cntThreads);
        ok = unsafe { Process32NextW(snapshot, &mut entry) }.is_ok();
    }
    let _ = unsafe { CloseHandle(snapshot) };
    counts
}
