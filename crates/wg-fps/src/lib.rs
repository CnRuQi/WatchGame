pub mod etw;
pub mod session;
pub mod tracker;

pub use etw::{
    classify_etw_event, stop_orphan_etw_session, EtwEventKind, EtwFpsEngine, EtwSessionGuard,
    D3D9_PROVIDER_GUID, DWM_CORE_PROVIDER_GUID, DXGI_PROVIDER_GUID, DXGKRNL_PROVIDER_GUID,
    ETW_SESSION_NAME, EVENT_ID_D3D9_PRESENT_START, EVENT_ID_D3D9_PRESENT_STOP,
    EVENT_ID_DWM_DXGI_PRESENT_SUCCEEDED, EVENT_ID_DWM_OVERLAY_PRESENT_START,
    EVENT_ID_DWM_PRESENT, EVENT_ID_DWM_SCHEDULE_PRESENT_START, EVENT_ID_DXGI_PRESENT_MPO_START,
    EVENT_ID_DXGI_PRESENT_MPO_STOP, EVENT_ID_DXGI_PRESENT_START, EVENT_ID_DXGI_PRESENT_STOP,
    EVENT_ID_DXGKRNL_PRESENT, INVALID_PROCESSTRACE_HANDLE,
};
pub use session::{
    enumerate_pids, find_child_pids, is_window_on_virtual_display, query_process_image_path,
    scan_for_game, ActiveGameSession, SessionEvent, SessionManager,
};
pub use tracker::{
    compute_lows_from_intervals, current_qpc_ns, qpc_to_ns, query_qpc_frequency, FpsTracker,
    FrameStamp, SessionFpsSummary, SessionStatsAccumulator, API_DEDUP_WINDOW_NS, FRAME_QUEUE_CAP,
    ROLLING_WINDOW_NS, STALE_STREAM_TIMEOUT_NS,
};
pub use wg_core::model::{EtwStatus, FpsMetrics, RenderApi};
