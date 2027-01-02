use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};
use wg_core::model::{EtwStatus, PresentMode, RenderApi};
use wg_core::handle::is_current_process_elevated;
use wg_core::ipc::instance_suffix;
use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    BOOLEAN, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, ERROR_SUCCESS,
    ERROR_WMI_INSTANCE_NOT_FOUND,
};
use windows::Win32::System::Diagnostics::Etw::{
    CloseTrace, ControlTraceW, EnableTraceEx2, OpenTraceW, ProcessTrace, StartTraceW,
    CONTROLTRACE_HANDLE, ENABLE_TRACE_PARAMETERS, ENABLE_TRACE_PARAMETERS_VERSION_2,
    EVENT_CONTROL_CODE_ENABLE_PROVIDER, EVENT_ENABLE_PROPERTY_IGNORE_KEYWORD_0,
    EVENT_FILTER_DESCRIPTOR, EVENT_FILTER_EVENT_ID, EVENT_FILTER_TYPE_EVENT_ID, EVENT_RECORD,
    EVENT_TRACE_CONTROL_QUERY, EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_CONTROL_UPDATE,
    EVENT_TRACE_LOGFILEW,
    EVENT_TRACE_PROPERTIES, EVENT_TRACE_REAL_TIME_MODE, MAX_EVENT_FILTER_EVENT_ID_COUNT,
    PROCESSTRACE_HANDLE, PROCESS_TRACE_MODE_EVENT_RECORD, PROCESS_TRACE_MODE_REAL_TIME,
    WNODE_FLAG_TRACED_GUID,
};

use crate::tracker::{
    current_qpc_ns, qpc_to_ns, query_qpc_frequency, FpsTracker, DXGKRNL_BLIT_FALLBACK_CHAIN_BIT,
    DXGKRNL_FALLBACK_CHAIN_BIT, MAX_FUTURE_SKEW_NS,
};

/// Preserve raw QPC timestamps (`EventHeader.TimeStamp`) in `ProcessTrace` instead of converting
/// them into 1601-epoch FILETIME values.
pub const PROCESS_TRACE_MODE_RAW_TIMESTAMP: u32 = 0x0000_1000;

/// Consumer mode flags passed to `EVENT_TRACE_LOGFILEW.ProcessTraceMode`.
pub const ETW_PROCESS_TRACE_MODE: u32 = PROCESS_TRACE_MODE_REAL_TIME
    | PROCESS_TRACE_MODE_EVENT_RECORD
    | PROCESS_TRACE_MODE_RAW_TIMESTAMP;

/// Missing from Windows SDK headers (`ntwmi.h`): interpret `FlushTimer` in milliseconds.
pub const EVENT_TRACE_USE_MS_FLUSH_TIMER: u32 = 0x0000_0010;

/// Controller session `LogFileMode` flags: real-time mode with millisecond flush timer.
pub const ETW_LOG_FILE_MODE: u32 = EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_USE_MS_FLUSH_TIMER;

/// Flush interval in milliseconds (10ms eliminates 1-second burst arrival jitter).
pub const ETW_FLUSH_TIMER_MS: u32 = 10;

/// Flush interval in milliseconds when WatchGame is in idle mode (500ms cuts flush wakeups 50x).
pub const ETW_IDLE_FLUSH_TIMER_MS: u32 = 500;

/// ETW buffer size in kilobytes.
pub const ETW_BUFFER_SIZE_KB: u32 = 64;

/// Minimum session buffer pool count.
pub const ETW_MIN_BUFFERS: u32 = 32;

/// Maximum session buffer pool count (32 MB ceiling at 64 KB buffers).
pub const ETW_MAX_BUFFERS: u32 = 512;

/// `evntcons.h`: WOW64 / 32-bit process event header flag (4-byte pointers inside `UserData`).
pub const EVENT_HEADER_FLAG_32_BIT_HEADER: u16 = 0x0020;

/// `evntcons.h`: native 64-bit process event header flag (8-byte pointers inside `UserData`).
pub const EVENT_HEADER_FLAG_64_BIT_HEADER: u16 = 0x0040;

/// Maximum number of Event IDs accepted in a single `EVENT_FILTER_EVENT_ID` descriptor.
pub const MAX_EVENT_IDS: usize = MAX_EVENT_FILTER_EVENT_ID_COUNT as usize;

/// Fixed ETW real-time trace session name used by WatchGame.
pub const ETW_SESSION_NAME: &str = "WatchGame_ETW_Session";
const ERROR_ALREADY_EXISTS_WIN32: u32 = 0xB7; // 183

/// Effective ETW session name for this process namespace. Appending `instance_suffix()` keeps
/// isolated development / test instances from stopping or colliding with a running daemon's trace.
pub fn effective_etw_session_name() -> String {
    let suffix = instance_suffix();
    if suffix.is_empty() {
        ETW_SESSION_NAME.to_string()
    } else {
        format!("{ETW_SESSION_NAME}{suffix}")
    }
}

/// Sentinel invalid consumer handle (`(TRACEHANDLE)-1`).
pub const INVALID_PROCESSTRACE_HANDLE: u64 = u64::MAX;

/// `Microsoft-Windows-DXGI` (`{CA11C036-0102-4A2D-A6AD-F03CFED5D3C9}`).
pub const DXGI_PROVIDER_GUID: GUID = GUID::from_u128(0xCA11_C036_0102_4A2D_A6AD_F03C_FED5_D3C9);

/// `Microsoft-Windows-D3D9` (`{783ACA0A-790E-4D7F-8451-AA850511C6B9}`).
pub const D3D9_PROVIDER_GUID: GUID = GUID::from_u128(0x783A_CA0A_790E_4D7F_8451_AA85_0511_C6B9);

/// `Microsoft-Windows-DxgKrnl` (`{802EC45A-1E99-4B83-9920-87C98277BA9D}`).
pub const DXGKRNL_PROVIDER_GUID: GUID = GUID::from_u128(0x802E_C45A_1E99_4B83_9920_87C9_8277_BA9D);

/// `Microsoft-Windows-Dwm-Core` (`{9E9BBA3C-2E38-40CB-99F4-9E8281425164}`).
pub const DWM_CORE_PROVIDER_GUID: GUID = GUID::from_u128(0x9E9B_BA3C_2E38_40CB_99F4_9E82_8142_5164);

/// `Microsoft-Windows-Win32k` (`{8C416C79-D49B-4F01-A467-E56D3AA8234C}`).
pub const WIN32K_PROVIDER_GUID: GUID = GUID::from_u128(0x8C41_6C79_D49B_4F01_A467_E56D_3AA8_234C);

// Verified Event IDs (Windows 11 Build 28000 TDH manifest + PresentMon headers):
pub const EVENT_ID_DXGI_PRESENT_START: u16 = 42;
pub const EVENT_ID_DXGI_PRESENT_STOP: u16 = 43;
pub const EVENT_ID_DXGI_PRESENT_MPO_START: u16 = 55;
pub const EVENT_ID_DXGI_PRESENT_MPO_STOP: u16 = 56;
pub const EVENT_ID_D3D9_PRESENT_START: u16 = 1;
pub const EVENT_ID_D3D9_PRESENT_STOP: u16 = 2;
pub const EVENT_ID_DXGKRNL_PRESENT: u16 = 184;
pub const EVENT_ID_DXGKRNL_FLIP: u16 = 168;
pub const EVENT_ID_DXGKRNL_INDEPENDENT_FLIP: u16 = 266;
pub const EVENT_ID_DXGKRNL_MMIO_FLIP: u16 = 116;
pub const EVENT_ID_DXGKRNL_MMIO_FLIP_MPO: u16 = 259;
pub const EVENT_ID_DXGKRNL_BLIT: u16 = 166;
pub const EVENT_ID_DXGKRNL_VSYNC_DPC: u16 = 17;
pub const EVENT_ID_DXGKRNL_PRESENT_HISTORY_START: u16 = 171;
pub const EVENT_ID_DXGKRNL_PRESENT_HISTORY_INFO: u16 = 172;
pub const EVENT_ID_DWM_SCHEDULE_PRESENT_START: u16 = 15;
pub const EVENT_ID_DWM_DXGI_PRESENT_SUCCEEDED: u16 = 141;
pub const EVENT_ID_DWM_OVERLAY_PRESENT_START: u16 = 223;
pub const EVENT_ID_DWM_PRESENT: u16 = 304;
pub const EVENT_ID_WIN32K_TOKEN_SURFACE: u16 = 201;
pub const EVENT_ID_WIN32K_TOKEN_STATE_CHANGED: u16 = 301;

// Provider keywords (NEVER set DxgKrnl Performance 0x4000_0000_0000_0000):
pub const KW_DXGI_EVENTS: u64 = 0x0000_0000_0000_0002;
pub const KW_D3D9_EVENTS: u64 = 0x0000_0000_0000_0002;
/// `Present (0x0800_0000) | Base (0x1)` for both Windows 10 and Windows 11 compatibility.
pub const KW_DXGKRNL_PRESENT: u64 = 0x0000_0000_0800_0001;
/// `Overlay (0x200) | Scheduling (0x80) | Composition (0x1)` covering Win10/11 events 15/141/223/304.
pub const KW_DWM_SCHEDULE: u64 = 0x0000_0000_0000_0281;
/// `Updates (0x1000)` for Win32k token size & IndependentFlip events 201/301.
pub const KW_WIN32K_UPDATES: u64 = 0x0000_0000_0000_1000;

// DXGI Present Flags:
pub const DXGI_PRESENT_TEST: u32 = 0x0000_0001;
pub const DXGI_PRESENT_DO_NOT_SEQUENCE: u32 = 0x0000_0002;
pub const DXGI_PRESENT_RESTART: u32 = 0x0000_0004;
pub const DXGI_PRESENT_DO_NOT_WAIT: u32 = 0x0000_0008;
pub const DXGI_PRESENT_ALLOW_TEARING: u32 = 0x0000_0200;

// D3D9 Present Flags:
pub const D3DPRESENT_DONOTWAIT: u32 = 0x0000_0001;
pub const D3DPRESENT_DONOTFLIP: u32 = 0x0000_0004;
pub const D3DPRESENT_FLIPRESTART: u32 = 0x0000_0008;
pub const D3DPRESENT_FORCEIMMEDIATE: u32 = 0x0000_0100;

// DxgKrnl 184 D3DKMT_PRESENTFLAGS:
pub const D3DKMT_PRESENT_FLIP: u32 = 0x0000_0004;
pub const D3DKMT_PRESENT_FLIP_DO_NOT_FLIP: u32 = 0x0000_0008;
pub const D3DKMT_PRESENT_PRESENT_HISTORY_TOKEN_ONLY: u32 = 0x0020_0000;

// DxgKrnl 116 MMIOFlip flags:
const MMIO_FLIP_IMMEDIATE: u32 = 0x0000_0002;

// DxgKrnl 171 PresentModel exclusions:
const D3DKMT_PM_REDIRECTED_GDI: u32 = 1;
const D3DKMT_PM_REDIRECTED_COMPOSITION: u32 = 7;

// Win32k 301 TokenState::InFrame:
const WIN32K_TOKEN_STATE_IN_FRAME: u32 = 3;

// Present_Stop non-visible success codes:
pub const DXGI_STATUS_OCCLUDED: u32 = 0x087A_0001;
pub const DXGI_STATUS_NO_DESKTOP_ACCESS: u32 = 0x087A_0005;
pub const DXGI_STATUS_MODE_CHANGE_IN_PROGRESS: u32 = 0x087A_0008;
pub const S_PRESENT_OCCLUDED: u32 = 0x0876_0878;

const TRACE_LEVEL_INFORMATION: u8 = 4;
const TRACE_LEVEL_VERBOSE: u8 = 5;
const WNODE_CLIENT_CONTEXT_QPC: u32 = 1;
const CLOCK_TYPE_QPC: u32 = 1;
const CLOCK_TYPE_SYSTEM_TIME: u32 = 2;
const CLOCK_TYPE_CPU_CYCLE: u32 = 3;

const PENDING_START_STALE_NS: u64 = 2_000_000_000;
const BLIT_HISTORY_PAIR_NS: u64 = 50_000_000;
const IMMEDIATE_FALLBACK_START_THRESHOLD: u64 = 60;
const IMMEDIATE_FALLBACK_SPAN_NS: u64 = 1_000_000_000;

const DXGI_EVENT_IDS: &[u16] = &[
    EVENT_ID_DXGI_PRESENT_START,
    EVENT_ID_DXGI_PRESENT_STOP,
    EVENT_ID_DXGI_PRESENT_MPO_START,
    EVENT_ID_DXGI_PRESENT_MPO_STOP,
];

const D3D9_EVENT_IDS: &[u16] = &[EVENT_ID_D3D9_PRESENT_START, EVENT_ID_D3D9_PRESENT_STOP];

const DXGKRNL_EVENT_IDS: &[u16] = &[
    EVENT_ID_DXGKRNL_PRESENT,
    EVENT_ID_DXGKRNL_FLIP,
    EVENT_ID_DXGKRNL_INDEPENDENT_FLIP,
    EVENT_ID_DXGKRNL_MMIO_FLIP,
    EVENT_ID_DXGKRNL_MMIO_FLIP_MPO,
    EVENT_ID_DXGKRNL_BLIT,
    EVENT_ID_DXGKRNL_PRESENT_HISTORY_START,
    EVENT_ID_DXGKRNL_PRESENT_HISTORY_INFO,
];

const DWM_CORE_EVENT_IDS: &[u16] = &[
    EVENT_ID_DWM_SCHEDULE_PRESENT_START,
    EVENT_ID_DWM_DXGI_PRESENT_SUCCEEDED,
    EVENT_ID_DWM_OVERLAY_PRESENT_START,
    EVENT_ID_DWM_PRESENT,
];

const WIN32K_EVENT_IDS: &[u16] = &[
    EVENT_ID_WIN32K_TOKEN_SURFACE,
    EVENT_ID_WIN32K_TOKEN_STATE_CHANGED,
];

/// Declarative provider enablement specification including kernel Event ID whitelist filter.
#[derive(Debug, Clone, Copy)]
pub struct EtwProviderSpec {
    pub guid: GUID,
    pub label: &'static str,
    pub level: u8,
    pub match_any_keyword: u64,
    pub event_ids: &'static [u16],
    pub required: bool,
}

/// Default providers enabled by [`EtwSessionGuard::enable_default_providers`].
pub const DEFAULT_ETW_PROVIDERS: &[EtwProviderSpec] = &[
    EtwProviderSpec {
        guid: DXGI_PROVIDER_GUID,
        label: "Microsoft-Windows-DXGI",
        level: TRACE_LEVEL_VERBOSE,
        match_any_keyword: KW_DXGI_EVENTS,
        event_ids: DXGI_EVENT_IDS,
        required: true,
    },
    EtwProviderSpec {
        guid: D3D9_PROVIDER_GUID,
        label: "Microsoft-Windows-D3D9",
        level: TRACE_LEVEL_VERBOSE,
        match_any_keyword: KW_D3D9_EVENTS,
        event_ids: D3D9_EVENT_IDS,
        required: true,
    },
    EtwProviderSpec {
        guid: DXGKRNL_PROVIDER_GUID,
        label: "Microsoft-Windows-DxgKrnl",
        level: TRACE_LEVEL_INFORMATION,
        match_any_keyword: KW_DXGKRNL_PRESENT,
        event_ids: DXGKRNL_EVENT_IDS,
        required: false,
    },
    EtwProviderSpec {
        guid: DWM_CORE_PROVIDER_GUID,
        label: "Microsoft-Windows-Dwm-Core",
        level: TRACE_LEVEL_VERBOSE,
        match_any_keyword: KW_DWM_SCHEDULE,
        event_ids: DWM_CORE_EVENT_IDS,
        required: false,
    },
    EtwProviderSpec {
        guid: WIN32K_PROVIDER_GUID,
        label: "Microsoft-Windows-Win32k",
        level: TRACE_LEVEL_INFORMATION,
        match_any_keyword: KW_WIN32K_UPDATES,
        event_ids: WIN32K_EVENT_IDS,
        required: false,
    },
];

/// Health and packet-loss counters exposed by [`EtwFpsEngine::health_stats`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EtwHealthStats {
    pub events_lost: u32,
    pub buffers_lost: u32,
    pub decode_fallback_count: u64,
    pub present_events: u64,
    pub dwm_events: u64,
    pub filtered_events: u64,
    pub dxgkrnl_fallback_events: u64,
    pub unpaired_starts: u64,
    pub filtered_test_presents: u64,
    pub filtered_invisible_stops: u64,
    pub is_degraded: bool,
}

/// `EVENT_FILTER_EVENT_ID` followed immediately by inline slots for the remaining Event IDs.
#[repr(C)]
pub struct EventIdFilter {
    pub header: EVENT_FILTER_EVENT_ID,
    pub more: [u16; MAX_EVENT_IDS - 1],
}

impl EventIdFilter {
    /// Construct a kernel whitelist Event ID filter containing `ids` (maximum 64 IDs).
    pub fn new(ids: &[u16]) -> Result<Self, u32> {
        let count = u16::try_from(ids.len())
            .ok()
            .filter(|&c| usize::from(c) <= MAX_EVENT_IDS)
            .ok_or(ERROR_INVALID_PARAMETER.0)?;
        let mut filter = Self {
            header: EVENT_FILTER_EVENT_ID {
                FilterIn: BOOLEAN(1),
                Reserved: 0,
                Count: count,
                Events: [0],
            },
            more: [0; MAX_EVENT_IDS - 1],
        };
        let slots = filter.header.Events.iter_mut().chain(filter.more.iter_mut());
        for (slot, &id) in slots.zip(ids) {
            *slot = id;
        }
        Ok(filter)
    }

    /// Exact byte size covering the 4-byte header plus `Count` entries (`4 + count * 2`).
    pub fn size(&self) -> u32 {
        (offset_of!(EVENT_FILTER_EVENT_ID, Events)
            + usize::from(self.header.Count) * size_of::<u16>()) as u32
    }
}

/// Classified ETW event action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EtwEventKind {
    /// Primary swapchain present start event (DXGI 42/55, D3D9 1).
    FramePresent { api: RenderApi },
    /// Kernel-level fallback present event (DxgKrnl 184), deduplicated per PID against DXGI/D3D9.
    FallbackPresent { api: RenderApi },
    /// DWM compositor present event tracked only as diagnostic counter.
    DwmPresent,
    /// Ignored event (including Stop events 43/56/2 when classified solely by ID).
    Ignored,
}

/// Pure classifier mapping `(ProviderId, EventId)` to [`EtwEventKind`].
#[inline]
pub fn classify_etw_event(provider_id: &GUID, event_id: u16) -> EtwEventKind {
    if *provider_id == DXGI_PROVIDER_GUID {
        match event_id {
            EVENT_ID_DXGI_PRESENT_START | EVENT_ID_DXGI_PRESENT_MPO_START => {
                EtwEventKind::FramePresent {
                    api: RenderApi::Dxgi,
                }
            }
            _ => EtwEventKind::Ignored,
        }
    } else if *provider_id == D3D9_PROVIDER_GUID {
        match event_id {
            EVENT_ID_D3D9_PRESENT_START => EtwEventKind::FramePresent {
                api: RenderApi::D3D9,
            },
            _ => EtwEventKind::Ignored,
        }
    } else if *provider_id == DXGKRNL_PROVIDER_GUID {
        match event_id {
            EVENT_ID_DXGKRNL_PRESENT => EtwEventKind::FallbackPresent {
                api: RenderApi::Unknown,
            },
            _ => EtwEventKind::Ignored,
        }
    } else if *provider_id == DWM_CORE_PROVIDER_GUID {
        match event_id {
            EVENT_ID_DWM_SCHEDULE_PRESENT_START
            | EVENT_ID_DWM_DXGI_PRESENT_SUCCEEDED
            | EVENT_ID_DWM_OVERLAY_PRESENT_START
            | EVENT_ID_DWM_PRESENT => EtwEventKind::DwmPresent,
            _ => EtwEventKind::Ignored,
        }
    } else {
        EtwEventKind::Ignored
    }
}

/// Return `true` when an HRESULT/NTSTATUS failure bit (`0x8000_0000`) is set.
#[inline]
pub fn is_hresult_failed(hr: u32) -> bool {
    (hr & 0x8000_0000) != 0
}

/// Return `true` when a `Present_Stop` status code represents a visible presented frame.
#[inline]
pub fn is_visible_present_stop(api: RenderApi, hr: u32) -> bool {
    if is_hresult_failed(hr) {
        return false;
    }
    match api {
        RenderApi::Dxgi => !matches!(
            hr,
            DXGI_STATUS_OCCLUDED
                | DXGI_STATUS_NO_DESKTOP_ACCESS
                | DXGI_STATUS_MODE_CHANGE_IN_PROGRESS
        ),
        RenderApi::D3D9 => hr != S_PRESENT_OCCLUDED,
        _ => true,
    }
}

#[inline]
fn pointer_size(header_flags: u16) -> usize {
    if (header_flags & EVENT_HEADER_FLAG_32_BIT_HEADER) != 0 {
        4
    } else {
        8
    }
}

#[inline]
fn read_u32_le(data: &[u8], off: usize) -> Option<u32> {
    let end = off.checked_add(4)?;
    let bytes: [u8; 4] = data.get(off..end)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

#[inline]
fn read_u64_le(data: &[u8], off: usize) -> Option<u64> {
    let end = off.checked_add(8)?;
    let bytes: [u8; 8] = data.get(off..end)?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

#[inline]
fn read_ptr(data: &[u8], off: usize, ptr_size: usize) -> Option<u64> {
    if ptr_size == 4 {
        read_u32_le(data, off).map(u64::from)
    } else {
        read_u64_le(data, off)
    }
}

/// Parsed packed payload fields extracted from `EVENT_RECORD.UserData`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodedEventUserData {
    DxgiPresentStart {
        swapchain: u64,
        flags: u32,
        sync_interval: i32,
    },
    DxgiPresentStop {
        result: u32,
    },
    D3D9PresentStart {
        swapchain: u64,
        flags: u32,
        mapped_dxgi_flags: u32,
        sync_interval: i32,
    },
    D3D9PresentStop {
        result: u32,
    },
    DxgKrnlPresentInfo {
        h_context: u32,
        h_window: u64,
        vid_pn_source_id: u32,
        flip_interval: u32,
        flags: u32,
        return_status: u32,
    },
    DxgKrnlFlipInfo {
        flip_interval: u32,
        mmio_flip: bool,
    },
    DxgKrnlIndependentFlipInfo {
        submit_sequence: u32,
        flip_interval: u32,
    },
    DxgKrnlMmioFlipInfo {
        vid_pn_source_id: u32,
        submit_sequence: u32,
        flags: u32,
    },
    DxgKrnlMmioFlipMpoInfo {
        vid_pn_source_id: u32,
        layer_index: u32,
        submit_sequence: u32,
    },
    DxgKrnlBlitInfo {
        hwnd: u64,
        b_redirected_present: bool,
    },
    DxgKrnlPresentHistoryStart {
        token: u64,
        model: u32,
        token_data: u64,
    },
    Win32kTokenSurface {
        swapchain_index: u32,
        dest_width: u32,
        dest_height: u32,
    },
    Win32kTokenStateChanged {
        new_state: u32,
        independent_flip: bool,
    },
    DwmPresent,
}

/// Safely decode packed little-endian `EVENT_RECORD.UserData` with zero alignment assumptions.
///
/// Respects `EVENT_HEADER_FLAG_32_BIT_HEADER (0x20)` for WOW64 events. Returns `None` for
/// truncated or unrecognized payloads without panicking.
pub fn decode_event_userdata(
    provider_id: &GUID,
    event_id: u16,
    header_flags: u16,
    data: &[u8],
) -> Option<DecodedEventUserData> {
    let ptr_size = pointer_size(header_flags);

    if *provider_id == DXGI_PROVIDER_GUID {
        match event_id {
            EVENT_ID_DXGI_PRESENT_START | EVENT_ID_DXGI_PRESENT_MPO_START => {
                let swapchain = read_ptr(data, 0, ptr_size)?;
                let flags = read_u32_le(data, ptr_size)?;
                let sync_interval = read_u32_le(data, ptr_size + 4)? as i32;
                Some(DecodedEventUserData::DxgiPresentStart {
                    swapchain,
                    flags,
                    sync_interval,
                })
            }
            EVENT_ID_DXGI_PRESENT_STOP | EVENT_ID_DXGI_PRESENT_MPO_STOP => {
                let result = read_u32_le(data, 0)?;
                Some(DecodedEventUserData::DxgiPresentStop { result })
            }
            _ => None,
        }
    } else if *provider_id == D3D9_PROVIDER_GUID {
        match event_id {
            EVENT_ID_D3D9_PRESENT_START => {
                let swapchain = read_ptr(data, 0, ptr_size)?;
                let flags = read_u32_le(data, ptr_size)?;
                let mut mapped_dxgi_flags = 0u32;
                if (flags & D3DPRESENT_DONOTFLIP) != 0 {
                    mapped_dxgi_flags |= DXGI_PRESENT_DO_NOT_SEQUENCE;
                }
                if (flags & D3DPRESENT_DONOTWAIT) != 0 {
                    mapped_dxgi_flags |= DXGI_PRESENT_DO_NOT_WAIT;
                }
                if (flags & D3DPRESENT_FLIPRESTART) != 0 {
                    mapped_dxgi_flags |= DXGI_PRESENT_RESTART;
                }
                let sync_interval = if (flags & D3DPRESENT_FORCEIMMEDIATE) != 0 {
                    0
                } else {
                    -1
                };
                Some(DecodedEventUserData::D3D9PresentStart {
                    swapchain,
                    flags,
                    mapped_dxgi_flags,
                    sync_interval,
                })
            }
            EVENT_ID_D3D9_PRESENT_STOP => {
                let result = read_u32_le(data, 0)?;
                Some(DecodedEventUserData::D3D9PresentStop { result })
            }
            _ => None,
        }
    } else if *provider_id == DXGKRNL_PROVIDER_GUID {
        match event_id {
            // Packed without C padding: hContext (0..4), hWindow (4..4+ptr_size).
            EVENT_ID_DXGKRNL_PRESENT => {
                let h_context = read_u32_le(data, 0)?;
                let h_window = read_ptr(data, 4, ptr_size)?;
                let vid_pn_source_id = read_u32_le(data, 4 + ptr_size)?;
                let flip_interval = read_u32_le(data, 8 + ptr_size)?;
                let flags = read_u32_le(data, 12 + ptr_size)?;
                let return_status = read_u32_le(data, 16 + ptr_size)?;
                Some(DecodedEventUserData::DxgKrnlPresentInfo {
                    h_context,
                    h_window,
                    vid_pn_source_id,
                    flip_interval,
                    flags,
                    return_status,
                })
            }
            EVENT_ID_DXGKRNL_FLIP => {
                let flip_interval = read_u32_le(data, 2 * ptr_size + 4)?;
                let mmio_flip = read_u32_le(data, 2 * ptr_size + 12)? != 0;
                Some(DecodedEventUserData::DxgKrnlFlipInfo {
                    flip_interval,
                    mmio_flip,
                })
            }
            EVENT_ID_DXGKRNL_INDEPENDENT_FLIP => {
                let submit_sequence = read_u32_le(data, ptr_size)?;
                let flip_interval = read_u32_le(data, 2 * ptr_size + 8)?;
                Some(DecodedEventUserData::DxgKrnlIndependentFlipInfo {
                    submit_sequence,
                    flip_interval,
                })
            }
            EVENT_ID_DXGKRNL_MMIO_FLIP => {
                let vid_pn_source_id = read_u32_le(data, ptr_size)?;
                let submit_sequence = read_u32_le(data, ptr_size + 4)?;
                let flags = read_u32_le(data, 2 * ptr_size + 28)?;
                Some(DecodedEventUserData::DxgKrnlMmioFlipInfo {
                    vid_pn_source_id,
                    submit_sequence,
                    flags,
                })
            }
            EVENT_ID_DXGKRNL_MMIO_FLIP_MPO => {
                let vid_pn_source_id = read_u32_le(data, ptr_size)?;
                let layer_index = read_u32_le(data, ptr_size + 4)?;
                let submit_seq_u64 = read_u64_le(data, ptr_size + 8)?;
                Some(DecodedEventUserData::DxgKrnlMmioFlipMpoInfo {
                    vid_pn_source_id,
                    layer_index,
                    submit_sequence: (submit_seq_u64 >> 32) as u32,
                })
            }
            EVENT_ID_DXGKRNL_BLIT => {
                let hwnd = read_ptr(data, 0, ptr_size)?;
                let b_redirected_present = read_u32_le(data, 4 * ptr_size + 12)? != 0;
                Some(DecodedEventUserData::DxgKrnlBlitInfo {
                    hwnd,
                    b_redirected_present,
                })
            }
            EVENT_ID_DXGKRNL_PRESENT_HISTORY_START | EVENT_ID_DXGKRNL_PRESENT_HISTORY_INFO => {
                let token = read_ptr(data, ptr_size, ptr_size)?;
                let model = read_u32_le(data, 2 * ptr_size)?;
                let token_data = read_u64_le(data, 2 * ptr_size + 8)?;
                Some(DecodedEventUserData::DxgKrnlPresentHistoryStart {
                    token,
                    model,
                    token_data,
                })
            }
            _ => None,
        }
    } else if *provider_id == WIN32K_PROVIDER_GUID {
        match event_id {
            EVENT_ID_WIN32K_TOKEN_SURFACE => {
                let swapchain_index = read_u32_le(data, 2 * ptr_size)?;
                let dest_width = read_u32_le(data, 2 * ptr_size + 32)?;
                let dest_height = read_u32_le(data, 2 * ptr_size + 36)?;
                Some(DecodedEventUserData::Win32kTokenSurface {
                    swapchain_index,
                    dest_width,
                    dest_height,
                })
            }
            EVENT_ID_WIN32K_TOKEN_STATE_CHANGED => {
                let new_state = read_u32_le(data, ptr_size + 16)?;
                let independent_flip = read_u32_le(data, ptr_size + 20)? != 0;
                Some(DecodedEventUserData::Win32kTokenStateChanged {
                    new_state,
                    independent_flip,
                })
            }
            _ => None,
        }
    } else if *provider_id == DWM_CORE_PROVIDER_GUID {
        match event_id {
            EVENT_ID_DWM_SCHEDULE_PRESENT_START
            | EVENT_ID_DWM_DXGI_PRESENT_SUCCEEDED
            | EVENT_ID_DWM_OVERLAY_PRESENT_START
            | EVENT_ID_DWM_PRESENT => Some(DecodedEventUserData::DwmPresent),
            _ => None,
        }
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy)]
struct PendingPresent {
    pid: u32,
    swapchain_addr: u64,
    start_ts_ns: u64,
    api: RenderApi,
    flags: u32,
    sync_interval: i32,
}

#[derive(Default)]
struct EtwAtomicCounters {
    events_lost: AtomicU32,
    buffers_lost: AtomicU32,
    decode_fallback_count: AtomicU64,
    present_events: AtomicU64,
    dxgkrnl_fallback_events: AtomicU64,
    dwm_events: AtomicU64,
    filtered_events: AtomicU64,
    unpaired_starts: AtomicU64,
    filtered_test_presents: AtomicU64,
    filtered_invisible_stops: AtomicU64,
    is_degraded: AtomicBool,
}

impl EtwAtomicCounters {
    fn snapshot(&self) -> EtwHealthStats {
        EtwHealthStats {
            events_lost: self.events_lost.load(Ordering::Relaxed),
            buffers_lost: self.buffers_lost.load(Ordering::Relaxed),
            decode_fallback_count: self.decode_fallback_count.load(Ordering::Relaxed),
            present_events: self.present_events.load(Ordering::Relaxed),
            dwm_events: self.dwm_events.load(Ordering::Relaxed),
            filtered_events: self.filtered_events.load(Ordering::Relaxed),
            dxgkrnl_fallback_events: self.dxgkrnl_fallback_events.load(Ordering::Relaxed),
            unpaired_starts: self.unpaired_starts.load(Ordering::Relaxed),
            filtered_test_presents: self.filtered_test_presents.load(Ordering::Relaxed),
            filtered_invisible_stops: self.filtered_invisible_stops.load(Ordering::Relaxed),
            is_degraded: self.is_degraded.load(Ordering::Acquire),
        }
    }
}

/// Pure `Start`/`Stop` pairing and Present filtering state machine, shared by the live ETW
/// callback and deterministic unit tests.
#[derive(Debug, Default)]
pub struct PresentPairingState {
    pending_by_tid: HashMap<u32, PendingPresent>,
    recent_redirected_blit_tid: HashMap<u32, u64>,
    last_prune_ns: u64,
    first_unpaired_start_ns: u64,
    consecutive_starts_without_stop: u64,
    immediate_fallback: bool,
    pub decode_fallback_count: u64,
    pub present_events: u64,
    pub dxgkrnl_fallback_events: u64,
    pub dwm_events: u64,
    pub filtered_events: u64,
    pub unpaired_starts: u64,
    pub filtered_test_presents: u64,
    pub filtered_invisible_stops: u64,
    pub is_degraded: bool,
}

impl PresentPairingState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn pending_count(&self) -> usize {
        self.pending_by_tid.len()
    }

    pub fn health_snapshot(&self) -> EtwHealthStats {
        EtwHealthStats {
            events_lost: 0,
            buffers_lost: 0,
            decode_fallback_count: self.decode_fallback_count,
            present_events: self.present_events,
            dwm_events: self.dwm_events,
            filtered_events: self.filtered_events,
            dxgkrnl_fallback_events: self.dxgkrnl_fallback_events,
            unpaired_starts: self.unpaired_starts,
            filtered_test_presents: self.filtered_test_presents,
            filtered_invisible_stops: self.filtered_invisible_stops,
            is_degraded: self.is_degraded,
        }
    }

    fn maybe_prune(&mut self, ts_ns: u64) {
        if self.pending_by_tid.len() > 256
            || ts_ns.saturating_sub(self.last_prune_ns) >= PENDING_START_STALE_NS
        {
            self.last_prune_ns = ts_ns;
            let cutoff = ts_ns.saturating_sub(PENDING_START_STALE_NS);
            self.pending_by_tid.retain(|_, p| p.start_ts_ns >= cutoff);
            let blit_cutoff = ts_ns.saturating_sub(BLIT_HISTORY_PAIR_NS);
            self.recent_redirected_blit_tid
                .retain(|_, t| *t >= blit_cutoff);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_present_start(
        &mut self,
        pid: u32,
        tid: u32,
        ts_ns: u64,
        api: RenderApi,
        swapchain_addr: u64,
        flags: u32,
        sync_interval: i32,
        tracker: &mut FpsTracker,
    ) -> bool {
        if (flags & DXGI_PRESENT_TEST) != 0 {
            self.filtered_test_presents = self.filtered_test_presents.saturating_add(1);
            self.filtered_events = self.filtered_events.saturating_add(1);
            return false;
        }
        if (flags & DXGI_PRESENT_DO_NOT_SEQUENCE) != 0 {
            self.filtered_events = self.filtered_events.saturating_add(1);
            return false;
        }

        if self.immediate_fallback {
            let accepted = tracker.record_swapchain_present(
                pid,
                swapchain_addr,
                ts_ns,
                api,
                flags,
                sync_interval,
                false,
            );
            if accepted {
                self.present_events = self.present_events.saturating_add(1);
            }
            return accepted;
        }

        if self.pending_by_tid.contains_key(&tid) {
            self.unpaired_starts = self.unpaired_starts.saturating_add(1);
        }
        if self.first_unpaired_start_ns == 0 {
            self.first_unpaired_start_ns = ts_ns;
        }
        self.consecutive_starts_without_stop = self.consecutive_starts_without_stop.saturating_add(1);
        if self.consecutive_starts_without_stop >= IMMEDIATE_FALLBACK_START_THRESHOLD
            && ts_ns.saturating_sub(self.first_unpaired_start_ns) >= IMMEDIATE_FALLBACK_SPAN_NS
        {
            self.immediate_fallback = true;
            self.is_degraded = true;
        }

        self.pending_by_tid.insert(
            tid,
            PendingPresent {
                pid,
                swapchain_addr,
                start_ts_ns: ts_ns,
                api,
                flags,
                sync_interval,
            },
        );
        self.maybe_prune(ts_ns);
        false
    }

    fn handle_present_stop(
        &mut self,
        pid: u32,
        tid: u32,
        api: RenderApi,
        result: u32,
        tracker: &mut FpsTracker,
    ) -> bool {
        let Some(pending) = self.pending_by_tid.remove(&tid) else {
            return false;
        };
        if pending.pid != pid || pending.api != api {
            self.unpaired_starts = self.unpaired_starts.saturating_add(1);
            return false;
        }

        self.consecutive_starts_without_stop = 0;
        self.first_unpaired_start_ns = 0;
        self.immediate_fallback = false;

        if !is_visible_present_stop(pending.api, result) {
            self.filtered_invisible_stops = self.filtered_invisible_stops.saturating_add(1);
            self.filtered_events = self.filtered_events.saturating_add(1);
            return false;
        }

        let accepted = tracker.record_swapchain_present(
            pending.pid,
            pending.swapchain_addr,
            pending.start_ts_ns,
            pending.api,
            pending.flags,
            pending.sync_interval,
            false,
        );
        if accepted {
            self.present_events = self.present_events.saturating_add(1);
        }
        accepted
    }

    /// Process a raw ETW event payload through decoding, Start/Stop pairing, and filtering.
    ///
    /// Returns `true` if a visible frame was committed to `tracker`.
    #[allow(clippy::too_many_arguments)]
    pub fn process_raw_event(
        &mut self,
        provider_id: &GUID,
        event_id: u16,
        header_flags: u16,
        event_version: u8,
        pid: u32,
        tid: u32,
        ts_ns: u64,
        data: &[u8],
        tracker: &mut FpsTracker,
    ) -> bool {
        let Some(decoded) = decode_event_userdata(provider_id, event_id, header_flags, data) else {
            // Degrade truncated Present_Start events cleanly so FPS still updates if OS changes layout.
            match classify_etw_event(provider_id, event_id) {
                EtwEventKind::FramePresent { api } => {
                    self.decode_fallback_count = self.decode_fallback_count.saturating_add(1);
                    let accepted =
                        tracker.record_swapchain_present(pid, 0, ts_ns, api, 0, -1, false);
                    if accepted {
                        self.present_events = self.present_events.saturating_add(1);
                    }
                    return accepted;
                }
                EtwEventKind::FallbackPresent { .. } => {
                    self.decode_fallback_count = self.decode_fallback_count.saturating_add(1);
                    let accepted = tracker.record_swapchain_present(
                        pid,
                        DXGKRNL_FALLBACK_CHAIN_BIT,
                        ts_ns,
                        RenderApi::Unknown,
                        0,
                        -1,
                        true,
                    );
                    if accepted {
                        self.dxgkrnl_fallback_events =
                            self.dxgkrnl_fallback_events.saturating_add(1);
                        self.present_events = self.present_events.saturating_add(1);
                    }
                    return accepted;
                }
                EtwEventKind::DwmPresent => {
                    self.dwm_events = self.dwm_events.saturating_add(1);
                }
                EtwEventKind::Ignored => {
                    if (*provider_id == DXGI_PROVIDER_GUID
                        && matches!(
                            event_id,
                            EVENT_ID_DXGI_PRESENT_STOP | EVENT_ID_DXGI_PRESENT_MPO_STOP
                        ))
                        || (*provider_id == D3D9_PROVIDER_GUID
                            && event_id == EVENT_ID_D3D9_PRESENT_STOP)
                    {
                        self.decode_fallback_count = self.decode_fallback_count.saturating_add(1);
                    }
                }
            }
            return false;
        };

        match decoded {
            DecodedEventUserData::DxgiPresentStart {
                swapchain,
                flags,
                sync_interval,
            } => self.handle_present_start(
                pid,
                tid,
                ts_ns,
                RenderApi::Dxgi,
                swapchain,
                flags,
                sync_interval,
                tracker,
            ),
            DecodedEventUserData::DxgiPresentStop { result } => {
                self.handle_present_stop(pid, tid, RenderApi::Dxgi, result, tracker)
            }
            DecodedEventUserData::D3D9PresentStart {
                swapchain,
                mapped_dxgi_flags,
                sync_interval,
                ..
            } => self.handle_present_start(
                pid,
                tid,
                ts_ns,
                RenderApi::D3D9,
                swapchain,
                mapped_dxgi_flags,
                sync_interval,
                tracker,
            ),
            DecodedEventUserData::D3D9PresentStop { result } => {
                self.handle_present_stop(pid, tid, RenderApi::D3D9, result, tracker)
            }
            DecodedEventUserData::DxgKrnlPresentInfo {
                h_window,
                flip_interval,
                flags,
                return_status,
                ..
            } => {
                if return_status != 0
                    || (flags
                        & (D3DKMT_PRESENT_FLIP_DO_NOT_FLIP
                            | D3DKMT_PRESENT_PRESENT_HISTORY_TOKEN_ONLY))
                        != 0
                {
                    self.filtered_events = self.filtered_events.saturating_add(1);
                    return false;
                }
                let fallback_chain =
                    DXGKRNL_FALLBACK_CHAIN_BIT | (h_window & !DXGKRNL_BLIT_FALLBACK_CHAIN_BIT);
                let accepted = tracker.record_swapchain_present(
                    pid,
                    fallback_chain,
                    ts_ns,
                    RenderApi::Unknown,
                    0,
                    flip_interval as i32,
                    true,
                );
                if accepted {
                    self.dxgkrnl_fallback_events = self.dxgkrnl_fallback_events.saturating_add(1);
                    self.present_events = self.present_events.saturating_add(1);
                }
                accepted
            }
            DecodedEventUserData::DxgKrnlFlipInfo { .. } => {
                tracker.update_present_mode_at(pid, PresentMode::HardwareLegacyFlip, ts_ns);
                false
            }
            DecodedEventUserData::DxgKrnlIndependentFlipInfo { .. } => {
                tracker.update_present_mode_at(pid, PresentMode::HardwareIndependentFlip, ts_ns);
                false
            }
            DecodedEventUserData::DxgKrnlMmioFlipInfo { flags, .. } => {
                if (flags & MMIO_FLIP_IMMEDIATE) != 0 {
                    tracker.mark_allows_tearing(pid);
                }
                tracker.upgrade_composed_to_independent_flip(pid);
                false
            }
            DecodedEventUserData::DxgKrnlMmioFlipMpoInfo { layer_index, .. } => {
                if layer_index >= 1 {
                    tracker.update_present_mode_at(
                        pid,
                        PresentMode::HardwareComposedIndependentFlip,
                        ts_ns,
                    );
                }
                false
            }
            DecodedEventUserData::DxgKrnlBlitInfo {
                hwnd,
                b_redirected_present,
            } => {
                if b_redirected_present {
                    tracker.update_present_mode_at(pid, PresentMode::ComposedCopyCpuGdi, ts_ns);
                    self.recent_redirected_blit_tid.insert(tid, ts_ns);
                    let blit_chain =
                        DXGKRNL_FALLBACK_CHAIN_BIT | DXGKRNL_BLIT_FALLBACK_CHAIN_BIT | hwnd;
                    let accepted = tracker.record_swapchain_present(
                        pid,
                        blit_chain,
                        ts_ns,
                        RenderApi::Unknown,
                        0,
                        -1,
                        true,
                    );
                    if accepted {
                        self.dxgkrnl_fallback_events =
                            self.dxgkrnl_fallback_events.saturating_add(1);
                        self.present_events = self.present_events.saturating_add(1);
                    }
                    accepted
                } else {
                    tracker.update_present_mode_at(
                        pid,
                        PresentMode::HardwareLegacyCopyToFrontBuffer,
                        ts_ns,
                    );
                    false
                }
            }
            DecodedEventUserData::DxgKrnlPresentHistoryStart { model, .. } => {
                if model == D3DKMT_PM_REDIRECTED_GDI || model == D3DKMT_PM_REDIRECTED_COMPOSITION {
                    self.filtered_events = self.filtered_events.saturating_add(1);
                    return false;
                }
                if let Some(&blit_ts) = self.recent_redirected_blit_tid.get(&tid) {
                    if ts_ns.saturating_sub(blit_ts) <= BLIT_HISTORY_PAIR_NS {
                        tracker.update_present_mode_at(pid, PresentMode::ComposedCopyGpuGdi, ts_ns);
                    }
                }
                false
            }
            DecodedEventUserData::Win32kTokenSurface {
                dest_width,
                dest_height,
                ..
            } => {
                if event_version >= 1 && dest_width > 0 && dest_height > 0 {
                    tracker.update_surface_size(pid, dest_width, dest_height);
                }
                false
            }
            DecodedEventUserData::Win32kTokenStateChanged {
                new_state,
                independent_flip,
            } => {
                if new_state == WIN32K_TOKEN_STATE_IN_FRAME && independent_flip {
                    tracker.update_present_mode_at(
                        pid,
                        PresentMode::HardwareIndependentFlip,
                        ts_ns,
                    );
                }
                false
            }
            DecodedEventUserData::DwmPresent => {
                self.dwm_events = self.dwm_events.saturating_add(1);
                false
            }
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 8-byte aligned storage for `EVENT_TRACE_PROPERTIES` plus trailing logger/logfile strings.
pub struct TracePropertiesBuffer {
    words: Vec<u64>,
    total_bytes: usize,
}

impl TracePropertiesBuffer {
    pub fn new(session_name: &str) -> Self {
        let header_bytes = size_of::<EVENT_TRACE_PROPERTIES>();
        let name_bytes = (session_name.encode_utf16().count() + 1) * size_of::<u16>();
        let total_bytes = header_bytes + name_bytes + 1024;
        let word_len = total_bytes.div_ceil(size_of::<u64>());
        let mut buf = Self {
            words: vec![0u64; word_len],
            total_bytes,
        };
        buf.init(session_name, header_bytes, name_bytes);
        buf
    }

    fn init(&mut self, session_name: &str, header_bytes: usize, name_bytes: usize) {
        let props = self.as_mut_ptr();
        // SAFETY: `words` is zero-initialized, 8-byte aligned, and at least `size_of::<EVENT_TRACE_PROPERTIES>()`.
        unsafe {
            (*props).Wnode.BufferSize = self.total_bytes as u32;
            (*props).Wnode.Flags = WNODE_FLAG_TRACED_GUID;
            (*props).Wnode.ClientContext = WNODE_CLIENT_CONTEXT_QPC;
            (*props).LogFileMode = ETW_LOG_FILE_MODE;
            (*props).BufferSize = ETW_BUFFER_SIZE_KB;
            (*props).MinimumBuffers = ETW_MIN_BUFFERS;
            (*props).MaximumBuffers = ETW_MAX_BUFFERS;
            (*props).FlushTimer = ETW_FLUSH_TIMER_MS;
            (*props).LoggerNameOffset = header_bytes as u32;

            let name_dst = (self.words.as_mut_ptr() as *mut u8).add(header_bytes) as *mut u16;
            let wide = to_wide_null(session_name);
            let copy_len = wide.len().min(name_bytes / size_of::<u16>());
            std::ptr::copy_nonoverlapping(wide.as_ptr(), name_dst, copy_len);
        }
    }

    fn as_mut_ptr(&mut self) -> *mut EVENT_TRACE_PROPERTIES {
        self.words.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES
    }

    fn wnode_guid(&self) -> GUID {
        let props = self.words.as_ptr() as *const EVENT_TRACE_PROPERTIES;
        // SAFETY: `words` holds a valid `EVENT_TRACE_PROPERTIES` header.
        unsafe { (*props).Wnode.Guid }
    }

    fn losses(&self) -> (u32, u32) {
        let props = self.words.as_ptr() as *const EVENT_TRACE_PROPERTIES;
        // SAFETY: `words` holds a valid `EVENT_TRACE_PROPERTIES` header.
        unsafe {
            let events_lost = (*props).EventsLost;
            let buffers_lost = (*props)
                .LogBuffersLost
                .saturating_add((*props).RealTimeBuffersLost);
            (events_lost, buffers_lost)
        }
    }

    /// Configure an `EVENT_TRACE_PROPERTIES` buffer (typically returned by
    /// `ControlTraceW(EVENT_TRACE_CONTROL_QUERY)`) for `EVENT_TRACE_CONTROL_UPDATE` to change only
    /// `FlushTimer` while preserving real-time millisecond flush flags and buffer ceiling.
    pub fn prepare_flush_timer_update(&mut self, idle: bool) {
        let props = self.as_mut_ptr();
        let target_ms = if idle {
            ETW_IDLE_FLUSH_TIMER_MS
        } else {
            ETW_FLUSH_TIMER_MS
        };
        // SAFETY: `words` is zero-initialized, 8-byte aligned, and holds `EVENT_TRACE_PROPERTIES`.
        unsafe {
            (*props).Wnode.BufferSize = self.total_bytes as u32;
            (*props).LogFileNameOffset = 0;
            (*props).LogFileMode |= EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_USE_MS_FLUSH_TIMER;
            (*props).MaximumBuffers = 0;
            (*props).FlushTimer = target_ms;
        }
    }

    /// Expose configured `LogFileNameOffset` for unit testing.
    pub fn log_file_name_offset(&self) -> u32 {
        let props = self.words.as_ptr() as *const EVENT_TRACE_PROPERTIES;
        // SAFETY: `words` holds a valid `EVENT_TRACE_PROPERTIES` header.
        unsafe { (*props).LogFileNameOffset }
    }

    /// Expose configured `(log_file_mode, flush_timer_ms, min_buffers, max_buffers)` for testing.
    pub fn configured_params(&self) -> (u32, u32, u32, u32) {
        let props = self.words.as_ptr() as *const EVENT_TRACE_PROPERTIES;
        // SAFETY: `words` holds a valid `EVENT_TRACE_PROPERTIES` header.
        unsafe {
            (
                (*props).LogFileMode,
                (*props).FlushTimer,
                (*props).MinimumBuffers,
                (*props).MaximumBuffers,
            )
        }
    }
}

/// Stop any orphaned `WatchGame_ETW_Session` left behind by a previous crash.
///
/// Returns the Win32 status code (`0` or `ERROR_WMI_INSTANCE_NOT_FOUND` indicate no live session).
pub fn stop_orphan_etw_session() -> u32 {
    stop_etw_session_by_handle(0, &effective_etw_session_name())
}

fn query_etw_session_losses(session_handle: u64, name: &str) -> Option<(u32, u32)> {
    let mut props = TracePropertiesBuffer::new(name);
    let wide = to_wide_null(name);
    let instance_name = if session_handle != 0 {
        PCWSTR::null()
    } else {
        PCWSTR(wide.as_ptr())
    };
    let rc = unsafe {
        ControlTraceW(
            CONTROLTRACE_HANDLE {
                Value: session_handle,
            },
            instance_name,
            props.as_mut_ptr(),
            EVENT_TRACE_CONTROL_QUERY,
        )
    };
    if rc == ERROR_SUCCESS {
        Some(props.losses())
    } else {
        None
    }
}

fn update_etw_flush_timer(session_handle: u64, name: &str, idle: bool) -> bool {
    let mut props = TracePropertiesBuffer::new(name);
    let wide = to_wide_null(name);
    let instance_name = if session_handle != 0 {
        PCWSTR::null()
    } else {
        PCWSTR(wide.as_ptr())
    };
    let query_rc = unsafe {
        ControlTraceW(
            CONTROLTRACE_HANDLE {
                Value: session_handle,
            },
            instance_name,
            props.as_mut_ptr(),
            EVENT_TRACE_CONTROL_QUERY,
        )
    };
    if query_rc != ERROR_SUCCESS {
        debug!(
            session = name,
            code = query_rc.0,
            idle,
            "ControlTraceW QUERY before FlushTimer update failed"
        );
        return false;
    }

    props.prepare_flush_timer_update(idle);
    let update_rc = unsafe {
        ControlTraceW(
            CONTROLTRACE_HANDLE {
                Value: session_handle,
            },
            instance_name,
            props.as_mut_ptr(),
            EVENT_TRACE_CONTROL_UPDATE,
        )
    };
    if update_rc != ERROR_SUCCESS {
        debug!(
            session = name,
            code = update_rc.0,
            idle,
            "ControlTraceW UPDATE FlushTimer returned non-zero"
        );
        return false;
    }

    debug!(
        session = name,
        idle,
        flush_ms = if idle {
            ETW_IDLE_FLUSH_TIMER_MS
        } else {
            ETW_FLUSH_TIMER_MS
        },
        "updated ETW FlushTimer"
    );
    true
}

fn stop_etw_session_by_handle(session_handle: u64, name: &str) -> u32 {
    let mut props = TracePropertiesBuffer::new(name);
    let wide = to_wide_null(name);
    let rc = unsafe {
        ControlTraceW(
            CONTROLTRACE_HANDLE {
                Value: session_handle,
            },
            PCWSTR(wide.as_ptr()),
            props.as_mut_ptr(),
            EVENT_TRACE_CONTROL_STOP,
        )
    };
    if rc != ERROR_SUCCESS && rc != ERROR_WMI_INSTANCE_NOT_FOUND {
        if rc == ERROR_ACCESS_DENIED {
            debug!(session = name, "ControlTraceW STOP denied (non-admin)");
        } else {
            warn!(session = name, code = rc.0, "ControlTraceW STOP returned error");
        }
    }
    rc.0
}

/// RAII guard owning an ETW controller session handle (`u64`) and optional consumer handle (`u64`).
///
/// On `Drop`, guarantees `ControlTraceW(STOP)` followed by `CloseTrace`.
pub struct EtwSessionGuard {
    session_name: String,
    session_handle: u64,
    session_guid: GUID,
    trace_handle: u64,
    stopped: bool,
}

impl EtwSessionGuard {
    /// Clean up any stale session with the same name and start a fresh real-time ETW session.
    pub fn start(session_name: &str) -> Result<Self, u32> {
        let _ = stop_etw_session_by_handle(0, session_name);

        let mut props = TracePropertiesBuffer::new(session_name);
        let wide = to_wide_null(session_name);
        let mut handle = CONTROLTRACE_HANDLE::default();

        let mut rc = unsafe { StartTraceW(&mut handle, PCWSTR(wide.as_ptr()), props.as_mut_ptr()) };
        if rc.0 == ERROR_ALREADY_EXISTS_WIN32 {
            // A session with this name is still tearing down or held by another namespace; give
            // teardown a brief window and retry once before reporting failure.
            std::thread::sleep(std::time::Duration::from_millis(120));
            let _ = stop_etw_session_by_handle(0, session_name);
            props = TracePropertiesBuffer::new(session_name);
            rc = unsafe { StartTraceW(&mut handle, PCWSTR(wide.as_ptr()), props.as_mut_ptr()) };
        }
        if rc != ERROR_SUCCESS {
            return Err(rc.0);
        }

        Ok(Self {
            session_name: session_name.to_string(),
            session_handle: handle.Value,
            session_guid: props.wnode_guid(),
            trace_handle: INVALID_PROCESSTRACE_HANDLE,
            stopped: false,
        })
    }

    /// Enable the default provider set with `ENABLE_TRACE_PARAMETERS_VERSION_2` and kernel
    /// `EVENT_FILTER_EVENT_ID` whitelists.
    pub fn enable_default_providers(&self) -> Result<(), u32> {
        for spec in DEFAULT_ETW_PROVIDERS {
            let filter = EventIdFilter::new(spec.event_ids)?;
            let mut descriptor = EVENT_FILTER_DESCRIPTOR {
                Ptr: (&filter as *const EventIdFilter) as usize as u64,
                Size: filter.size(),
                Type: EVENT_FILTER_TYPE_EVENT_ID,
            };
            let params = ENABLE_TRACE_PARAMETERS {
                Version: ENABLE_TRACE_PARAMETERS_VERSION_2,
                EnableProperty: EVENT_ENABLE_PROPERTY_IGNORE_KEYWORD_0,
                SourceId: self.session_guid,
                EnableFilterDesc: &mut descriptor,
                FilterDescCount: 1,
                ..Default::default()
            };
            let enable_params = if spec.event_ids.is_empty() {
                None
            } else {
                Some(&params as *const ENABLE_TRACE_PARAMETERS)
            };

            let rc = unsafe {
                EnableTraceEx2(
                    CONTROLTRACE_HANDLE {
                        Value: self.session_handle,
                    },
                    &spec.guid,
                    EVENT_CONTROL_CODE_ENABLE_PROVIDER.0,
                    spec.level,
                    spec.match_any_keyword,
                    0,
                    0,
                    enable_params,
                )
            };
            if rc != ERROR_SUCCESS {
                warn!(provider = spec.label, code = rc.0, "EnableTraceEx2 failed");
                if spec.required {
                    return Err(rc.0);
                }
            }
        }
        Ok(())
    }

    pub fn query_losses(&self) -> Option<(u32, u32)> {
        if self.stopped {
            return None;
        }
        query_etw_session_losses(self.session_handle, &self.session_name)
    }

    pub fn set_trace_handle(&mut self, handle: u64) {
        self.trace_handle = handle;
    }

    pub fn session_handle(&self) -> u64 {
        self.session_handle
    }

    pub fn trace_handle(&self) -> u64 {
        self.trace_handle
    }

    pub fn stop_session(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        let _ = stop_etw_session_by_handle(self.session_handle, &self.session_name);
    }

    pub fn close_trace(&mut self) {
        if self.trace_handle != INVALID_PROCESSTRACE_HANDLE {
            let handle = PROCESSTRACE_HANDLE {
                Value: self.trace_handle,
            };
            self.trace_handle = INVALID_PROCESSTRACE_HANDLE;
            let rc = unsafe { CloseTrace(handle) };
            if rc != ERROR_SUCCESS {
                debug!(code = rc.0, "CloseTrace returned non-zero");
            }
        }
    }
}

impl Drop for EtwSessionGuard {
    fn drop(&mut self) {
        self.stop_session();
        self.close_trace();
    }
}

struct EtwCallbackContext {
    tracker: Arc<Mutex<FpsTracker>>,
    pairing: Mutex<PresentPairingState>,
    counters: EtwAtomicCounters,
    clock_type: AtomicU32,
    clock_freq: AtomicI64,
    anchor_event_ts: AtomicI64,
    anchor_qpc_ns: AtomicU64,
    stop_requested: AtomicBool,
    last_process_error: AtomicU32,
}

impl EtwCallbackContext {
    fn event_timestamp_to_ns(&self, raw_ts: i64) -> u64 {
        if raw_ts <= 0 {
            return 0;
        }
        let clock_type = self.clock_type.load(Ordering::Relaxed);
        let freq = self.clock_freq.load(Ordering::Relaxed);
        match clock_type {
            CLOCK_TYPE_QPC => qpc_to_ns(raw_ts, freq),
            CLOCK_TYPE_SYSTEM_TIME => {
                // Anchor FILETIME (100ns units) onto monotonic QPC nanoseconds if clock degraded.
                let anchor_ev = match self.anchor_event_ts.compare_exchange(
                    0,
                    raw_ts,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => raw_ts,
                    Err(existing) => existing,
                };
                let anchor_qpc = self.anchor_qpc_ns.load(Ordering::Relaxed);
                if anchor_ev > 0 && raw_ts >= anchor_ev {
                    anchor_qpc.saturating_add(((raw_ts - anchor_ev) as u64).saturating_mul(100))
                } else {
                    current_qpc_ns()
                }
            }
            CLOCK_TYPE_CPU_CYCLE if freq > 0 => {
                let anchor_ev = match self.anchor_event_ts.compare_exchange(
                    0,
                    raw_ts,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => raw_ts,
                    Err(existing) => existing,
                };
                let anchor_qpc = self.anchor_qpc_ns.load(Ordering::Relaxed);
                if anchor_ev > 0 && raw_ts >= anchor_ev {
                    let delta_ns = qpc_to_ns(raw_ts - anchor_ev, freq);
                    anchor_qpc.saturating_add(delta_ns)
                } else {
                    current_qpc_ns()
                }
            }
            _ => current_qpc_ns(),
        }
    }
}

unsafe extern "system" fn buffer_callback(logfile_ptr: *mut EVENT_TRACE_LOGFILEW) -> u32 {
    let res = catch_unwind(AssertUnwindSafe(|| {
        let Some(logfile) = logfile_ptr.as_ref() else {
            return 0u32;
        };
        if logfile.Context.is_null() {
            return 0u32;
        }
        let ctx = &*(logfile.Context as *const EtwCallbackContext);
        u32::from(!ctx.stop_requested.load(Ordering::Relaxed))
    }));
    res.unwrap_or(0)
}

/// ETW event callback kept allocation-free (no logging/formatting) and unwind-proof across C FFI.
unsafe extern "system" fn event_record_callback(record_ptr: *mut EVENT_RECORD) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let Some(record) = record_ptr.as_ref() else {
            return;
        };
        if record.UserContext.is_null() {
            return;
        }
        let ctx = &*(record.UserContext as *const EtwCallbackContext);
        let header = &record.EventHeader;
        let ts_ns = ctx.event_timestamp_to_ns(header.TimeStamp);
        if ts_ns == 0 {
            return;
        }

        // Guard live stream against corrupt far-future timestamps (e.g. broken clock domain).
        let now_ns = current_qpc_ns();
        if now_ns > 0 && ts_ns > now_ns.saturating_add(MAX_FUTURE_SKEW_NS) {
            ctx.counters
                .decode_fallback_count
                .fetch_add(1, Ordering::Relaxed);
            ctx.counters.is_degraded.store(true, Ordering::Release);
            return;
        }

        let user_data: &[u8] = if !record.UserData.is_null() && record.UserDataLength > 0 {
            std::slice::from_raw_parts(
                record.UserData as *const u8,
                usize::from(record.UserDataLength),
            )
        } else {
            &[]
        };

        let mut pairing = ctx.pairing.lock().unwrap_or_else(|e| e.into_inner());
        let mut tracker = ctx.tracker.lock().unwrap_or_else(|e| e.into_inner());

        let prev_present = pairing.present_events;
        let prev_fallback = pairing.dxgkrnl_fallback_events;
        let prev_dwm = pairing.dwm_events;
        let prev_filtered = pairing.filtered_events;
        let prev_unpaired = pairing.unpaired_starts;
        let prev_test = pairing.filtered_test_presents;
        let prev_invis = pairing.filtered_invisible_stops;
        let prev_decode_fb = pairing.decode_fallback_count;

        let _ = pairing.process_raw_event(
            &header.ProviderId,
            header.EventDescriptor.Id,
            header.Flags,
            header.EventDescriptor.Version,
            header.ProcessId,
            header.ThreadId,
            ts_ns,
            user_data,
            &mut tracker,
        );

        let d_present = pairing.present_events.saturating_sub(prev_present);
        let d_fallback = pairing.dxgkrnl_fallback_events.saturating_sub(prev_fallback);
        let d_dwm = pairing.dwm_events.saturating_sub(prev_dwm);
        let d_filtered = pairing.filtered_events.saturating_sub(prev_filtered);
        let d_unpaired = pairing.unpaired_starts.saturating_sub(prev_unpaired);
        let d_test = pairing.filtered_test_presents.saturating_sub(prev_test);
        let d_invis = pairing.filtered_invisible_stops.saturating_sub(prev_invis);
        let d_decode_fb = pairing.decode_fallback_count.saturating_sub(prev_decode_fb);
        let degraded = pairing.is_degraded;
        drop(tracker);
        drop(pairing);

        if d_present > 0 {
            ctx.counters
                .present_events
                .fetch_add(d_present, Ordering::Relaxed);
        }
        if d_fallback > 0 {
            ctx.counters
                .dxgkrnl_fallback_events
                .fetch_add(d_fallback, Ordering::Relaxed);
        }
        if d_dwm > 0 {
            ctx.counters.dwm_events.fetch_add(d_dwm, Ordering::Relaxed);
        }
        if d_filtered > 0 {
            ctx.counters
                .filtered_events
                .fetch_add(d_filtered, Ordering::Relaxed);
        }
        if d_unpaired > 0 {
            ctx.counters
                .unpaired_starts
                .fetch_add(d_unpaired, Ordering::Relaxed);
        }
        if d_test > 0 {
            ctx.counters
                .filtered_test_presents
                .fetch_add(d_test, Ordering::Relaxed);
        }
        if d_invis > 0 {
            ctx.counters
                .filtered_invisible_stops
                .fetch_add(d_invis, Ordering::Relaxed);
        }
        if d_decode_fb > 0 {
            ctx.counters
                .decode_fallback_count
                .fetch_add(d_decode_fb, Ordering::Relaxed);
        }
        if degraded {
            ctx.counters.is_degraded.store(true, Ordering::Release);
        }
    }));
}

struct SharedSessionControl {
    session_handle: u64,
    session_name: String,
    stopped: bool,
}

struct EtwControlState {
    stop_requested: bool,
    active: Option<SharedSessionControl>,
}

/// Real-time Win32 ETW frame-rate engine running `ProcessTrace` on a dedicated background thread.
///
/// When started without administrator privileges (`ERROR_ACCESS_DENIED`), transitions immediately
/// to [`EtwStatus::AccessDeniedNeedsAdmin`] and exits the worker thread with no retry loop.
pub struct EtwFpsEngine {
    tracker: Arc<Mutex<FpsTracker>>,
    status: Arc<Mutex<EtwStatus>>,
    running: Arc<AtomicBool>,
    idle_mode: AtomicBool,
    session_control: Arc<Mutex<EtwControlState>>,
    ctx: Arc<EtwCallbackContext>,
    worker: Option<JoinHandle<()>>,
}

impl EtwFpsEngine {
    /// Start the ETW engine asynchronously against `tracker`.
    pub fn start(tracker: Arc<Mutex<FpsTracker>>) -> Self {
        let status = Arc::new(Mutex::new(EtwStatus::Stopped));
        let running = Arc::new(AtomicBool::new(true));
        let session_control = Arc::new(Mutex::new(EtwControlState {
            stop_requested: false,
            active: None,
        }));
        let ctx = Arc::new(EtwCallbackContext {
            tracker: Arc::clone(&tracker),
            pairing: Mutex::new(PresentPairingState::new()),
            counters: EtwAtomicCounters::default(),
            clock_type: AtomicU32::new(CLOCK_TYPE_QPC),
            clock_freq: AtomicI64::new(query_qpc_frequency()),
            anchor_event_ts: AtomicI64::new(0),
            anchor_qpc_ns: AtomicU64::new(0),
            stop_requested: AtomicBool::new(false),
            last_process_error: AtomicU32::new(0),
        });

        let status_bg = Arc::clone(&status);
        let running_bg = Arc::clone(&running);
        let ctrl_bg = Arc::clone(&session_control);
        let ctx_bg = Arc::clone(&ctx);

        let worker = thread::Builder::new()
            .name("wg-etw-consumer".to_string())
            .spawn(move || {
                run_etw_thread(status_bg, running_bg, ctrl_bg, ctx_bg);
            });

        let worker = match worker {
            Ok(handle) => Some(handle),
            Err(err) => {
                running.store(false, Ordering::Release);
                *status.lock().unwrap_or_else(|e| e.into_inner()) =
                    EtwStatus::Failed(format!("failed to spawn ETW thread: {err}"));
                None
            }
        };

        Self {
            tracker,
            status,
            running,
            idle_mode: AtomicBool::new(false),
            session_control,
            ctx,
            worker,
        }
    }

    pub fn status(&self) -> EtwStatus {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    pub fn tracker(&self) -> Arc<Mutex<FpsTracker>> {
        Arc::clone(&self.tracker)
    }

    pub fn health_stats(&self) -> EtwHealthStats {
        self.ctx.counters.snapshot()
    }

    /// Switch the live ETW session's `FlushTimer` between active (`10ms`) and idle (`500ms`)
    /// modes via `ControlTraceW(EVENT_TRACE_CONTROL_QUERY -> EVENT_TRACE_CONTROL_UPDATE)`.
    ///
    /// Returns `false` safely (with no status change or error spam) when no live session exists
    /// (e.g. non-admin degradation or stopped engine) or if Windows denies/rejects the update.
    /// When the session is live and already in the requested mode, skips the syscall and returns
    /// `true` idempotently.
    pub fn set_idle_mode(&self, idle: bool) -> bool {
        let target = {
            let guard = self
                .session_control
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard
                .active
                .as_ref()
                .filter(|c| !c.stopped)
                .map(|c| (c.session_handle, c.session_name.clone()))
        };
        let Some((handle, name)) = target else {
            return false;
        };
        if self.idle_mode.load(Ordering::Acquire) == idle {
            return true;
        }
        if update_etw_flush_timer(handle, &name, idle) {
            self.idle_mode.store(idle, Ordering::Release);
            true
        } else {
            false
        }
    }

    /// Return whether the engine is currently configured for idle ETW flush cadence (`500ms`).
    pub fn is_idle_mode(&self) -> bool {
        self.idle_mode.load(Ordering::Acquire)
    }

    /// Query `ControlTraceW(EVENT_TRACE_CONTROL_QUERY)` for `(events_lost, buffers_lost)` and
    /// update the cached values exposed by [`Self::health_stats`].
    pub fn query_session_losses(&self) -> Option<(u32, u32)> {
        let target = {
            let guard = self
                .session_control
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard
                .active
                .as_ref()
                .filter(|c| !c.stopped)
                .map(|c| (c.session_handle, c.session_name.clone()))
        }?;
        let losses = query_etw_session_losses(target.0, &target.1)?;
        self.ctx
            .counters
            .events_lost
            .store(losses.0, Ordering::Relaxed);
        self.ctx
            .counters
            .buffers_lost
            .store(losses.1, Ordering::Relaxed);
        Some(losses)
    }

    pub fn present_event_count(&self) -> u64 {
        self.ctx.counters.present_events.load(Ordering::Relaxed)
    }

    pub fn dwm_present_count(&self) -> u64 {
        self.ctx.counters.dwm_events.load(Ordering::Relaxed)
    }

    pub fn last_process_error(&self) -> u32 {
        self.ctx.last_process_error.load(Ordering::Relaxed)
    }

    /// Wait until the engine leaves its initial startup phase (either Active, AccessDenied, or Failed).
    pub fn wait_until_initialized(&self, timeout: Duration) -> EtwStatus {
        let deadline = Instant::now() + timeout;
        loop {
            let current = self.status();
            if current != EtwStatus::Stopped || !self.is_running() {
                return current;
            }
            if Instant::now() >= deadline {
                return current;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Stop the active ETW session first (unblocking `ProcessTrace`) and join the worker thread.
    pub fn stop(&mut self) {
        self.ctx.stop_requested.store(true, Ordering::Release);
        self.stop_session_controller();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        self.running.store(false, Ordering::Release);
        let mut st = self.status.lock().unwrap_or_else(|e| e.into_inner());
        if *st == EtwStatus::Active {
            *st = EtwStatus::Stopped;
        }
    }

    fn stop_session_controller(&self) {
        let target = {
            let mut guard = self
                .session_control
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.stop_requested = true;
            if let Some(ctrl) = guard.active.as_mut() {
                if !ctrl.stopped {
                    ctrl.stopped = true;
                    Some((ctrl.session_handle, ctrl.session_name.clone()))
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some((handle, name)) = target {
            if let Some((events_lost, buffers_lost)) = query_etw_session_losses(handle, &name) {
                self.ctx
                    .counters
                    .events_lost
                    .store(events_lost, Ordering::Relaxed);
                self.ctx
                    .counters
                    .buffers_lost
                    .store(buffers_lost, Ordering::Relaxed);
            }
            let _ = stop_etw_session_by_handle(handle, &name);
        }
    }
}

impl Drop for EtwFpsEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

fn validate_logfile_header(
    reserved_flags: u32,
    perf_freq: i64,
    cpu_mhz: u32,
    ctx: &EtwCallbackContext,
) {
    let fallback_qpc_freq = query_qpc_frequency();
    if reserved_flags == CLOCK_TYPE_QPC && perf_freq > 0 {
        ctx.clock_type.store(CLOCK_TYPE_QPC, Ordering::Relaxed);
        ctx.clock_freq.store(perf_freq, Ordering::Relaxed);
        return;
    }

    warn!(
        reserved_flags,
        perf_freq,
        cpu_mhz,
        "ETW LogfileHeader timestamp clock mismatch (expected QPC=1 & PerfFreq>0); degrading"
    );
    ctx.counters.is_degraded.store(true, Ordering::Release);
    ctx.tracker
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .set_clock_degraded(true);

    match reserved_flags {
        CLOCK_TYPE_QPC => {
            ctx.clock_type.store(CLOCK_TYPE_QPC, Ordering::Relaxed);
            ctx.clock_freq.store(fallback_qpc_freq, Ordering::Relaxed);
        }
        CLOCK_TYPE_CPU_CYCLE if cpu_mhz > 0 => {
            let approx_freq = (cpu_mhz as i64).saturating_mul(1_000_000);
            ctx.clock_type
                .store(CLOCK_TYPE_CPU_CYCLE, Ordering::Relaxed);
            ctx.clock_freq.store(approx_freq, Ordering::Relaxed);
            ctx.anchor_qpc_ns.store(current_qpc_ns(), Ordering::Relaxed);
        }
        other => {
            ctx.clock_type.store(other, Ordering::Relaxed);
            ctx.clock_freq.store(10_000_000, Ordering::Relaxed);
            ctx.anchor_qpc_ns.store(current_qpc_ns(), Ordering::Relaxed);
        }
    }
}

fn run_etw_thread(
    status: Arc<Mutex<EtwStatus>>,
    running: Arc<AtomicBool>,
    session_control: Arc<Mutex<EtwControlState>>,
    ctx: Arc<EtwCallbackContext>,
) {
    struct RunningReset(Arc<AtomicBool>);
    impl Drop for RunningReset {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }
    let _reset = RunningReset(running);

    if ctx.clock_freq.load(Ordering::Relaxed) <= 0 {
        *status.lock().unwrap_or_else(|e| e.into_inner()) =
            EtwStatus::Failed("QueryPerformanceFrequency failed".to_string());
        return;
    }

    let session_name = effective_etw_session_name();
    let mut session = match EtwSessionGuard::start(&session_name) {
        Ok(guard) => guard,
        Err(code)
            if code == ERROR_ACCESS_DENIED.0
                || (code == ERROR_ALREADY_EXISTS_WIN32 && !is_current_process_elevated()) =>
        {
            info!(
                session = %session_name,
                code,
                "ETW session unavailable without admin rights; degrading to AccessDeniedNeedsAdmin"
            );
            *status.lock().unwrap_or_else(|e| e.into_inner()) =
                EtwStatus::AccessDeniedNeedsAdmin;
            return;
        }
        Err(code) => {
            warn!(session = %session_name, code, "ETW StartTraceW failed");
            *status.lock().unwrap_or_else(|e| e.into_inner()) =
                EtwStatus::Failed(format!("StartTraceW failed with Win32 error {code}"));
            return;
        }
    };

    if let Err(code) = session.enable_default_providers() {
        let new_status = if code == ERROR_ACCESS_DENIED.0 {
            EtwStatus::AccessDeniedNeedsAdmin
        } else {
            EtwStatus::Failed(format!("EnableTraceEx2 failed with Win32 error {code}"))
        };
        *status.lock().unwrap_or_else(|e| e.into_inner()) = new_status;
        return;
    }

    {
        let mut ctrl = session_control.lock().unwrap_or_else(|e| e.into_inner());
        if ctrl.stop_requested {
            return;
        }
        ctrl.active = Some(SharedSessionControl {
            session_handle: session.session_handle(),
            session_name: session_name.clone(),
            stopped: false,
        });
    }

    let mut logger_name = to_wide_null(&session_name);
    let raw_ctx = Arc::into_raw(Arc::clone(&ctx)) as *mut c_void;

    let mut logfile = EVENT_TRACE_LOGFILEW {
        LoggerName: PWSTR(logger_name.as_mut_ptr()),
        BufferCallback: Some(buffer_callback),
        Context: raw_ctx,
        ..Default::default()
    };
    logfile.Anonymous1.ProcessTraceMode = ETW_PROCESS_TRACE_MODE;
    logfile.Anonymous2.EventRecordCallback = Some(event_record_callback);

    let trace_handle = unsafe { OpenTraceW(&mut logfile) };
    if trace_handle.Value == INVALID_PROCESSTRACE_HANDLE {
        let err = std::io::Error::last_os_error();
        let code = err.raw_os_error().unwrap_or(0) as u32;
        unsafe {
            let _ = Arc::from_raw(raw_ctx as *const EtwCallbackContext);
        }
        *status.lock().unwrap_or_else(|e| e.into_inner()) = if code == ERROR_ACCESS_DENIED.0 {
            EtwStatus::AccessDeniedNeedsAdmin
        } else {
            EtwStatus::Failed(format!("OpenTraceW failed: {err}"))
        };
        clear_shared_control(&session_control);
        return;
    }

    validate_logfile_header(
        logfile.LogfileHeader.ReservedFlags,
        logfile.LogfileHeader.PerfFreq,
        unsafe { logfile.LogfileHeader.Anonymous2.Anonymous.CpuSpeedInMHz },
        &ctx,
    );

    session.set_trace_handle(trace_handle.Value);
    *status.lock().unwrap_or_else(|e| e.into_inner()) = EtwStatus::Active;
    info!(session = %session_name, "ETW real-time FPS trace active");

    let handles = [trace_handle];
    let rc = unsafe { ProcessTrace(&handles, None, None) };
    ctx.last_process_error.store(rc.0, Ordering::Relaxed);

    if let Some((events_lost, buffers_lost)) = session.query_losses() {
        ctx.counters
            .events_lost
            .store(events_lost, Ordering::Relaxed);
        ctx.counters
            .buffers_lost
            .store(buffers_lost, Ordering::Relaxed);
    }

    session.stop_session();
    session.close_trace();
    clear_shared_control(&session_control);

    // SAFETY: Matches `Arc::into_raw` above; `CloseTrace` has completed and callbacks cannot fire.
    unsafe {
        let _ = Arc::from_raw(raw_ctx as *const EtwCallbackContext);
    }

    let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
    if rc == ERROR_SUCCESS {
        *st = EtwStatus::Stopped;
    } else if rc == ERROR_ACCESS_DENIED {
        *st = EtwStatus::AccessDeniedNeedsAdmin;
    } else if *st == EtwStatus::Active {
        *st = EtwStatus::Failed(format!("ProcessTrace exited with Win32 error {}", rc.0));
    }
}

fn clear_shared_control(session_control: &Arc<Mutex<EtwControlState>>) {
    let mut ctrl = session_control.lock().unwrap_or_else(|e| e.into_inner());
    ctrl.active = None;
}
