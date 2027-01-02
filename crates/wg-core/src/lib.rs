pub mod config;
pub mod handle;
pub mod ipc;
pub mod logging;
pub mod model;
pub mod security;
pub mod window_rules;

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const GITHUB_REPO: &str = "CnRuQi/WatchGame";

pub use config::{
    exe_dir, is_portable_mode, is_portable_mode_from, resolve_default_data_dir_from,
    resolve_portable_data_dir_from, AlertConfig, AnchorPosition, AppConfig, BenchmarkConfig,
    ConfigError, GameDetectionConfig, GeneralConfig, HudItemConfig, OverlayConfig, OverlayPreset,
    PerGameProfile, ProcessClassification, ProxyMode, ReportConfig, SensorConfig, TextEdgeStyle,
    ThemeMode, ThresholdColors, UpdateConfig, BUILTIN_BLACKLIST_REV,
};
pub use handle::{
    current_process_handle_count, is_current_process_elevated, is_low_integrity_process,
    open_process_query_limited, open_process_wait_handle, CancelSignal, HighResTimer,
    JobObjectGuard, OwnedWinHandle, SingleInstanceGuard,
};
pub use ipc::{
    decode_line, encode_line, read_message, write_message, IpcError, IpcRequest, IpcResponse,
    IPC_PIPE_NAME, MAX_IPC_MESSAGE_BYTES, init_instance_suffix, instance_suffix, ipc_pipe_name,
};
pub use logging::{default_log_dir, init_logging, LogGuard};
pub use security::{current_user_security_attributes, SecurityAttributesGuard};
pub use model::{
    ActiveSessionInfo, AlertState, BenchmarkResult, BenchmarkStatus, CacheCleanupResult,
    CacheSummary, CpuMetrics, DiagPoint, DiskMetrics, EtwStatus, ExportFormat, FpsMetrics,
    FrameTimeHistogram, GpuMetrics, GpuVendor, MemoryMetrics, MetricsSnapshot, NetworkMetrics,
    PawnIoStatus, PowerMode, PresentMode, ProcessEntry, ProcessSnapshotRow, RenderApi,
    SelfDiagnostics, SessionDetail, SessionEndReason, SessionSampleRow, SessionSummary,
    StorageStats, UpdateInfo, UpdateStateSnapshot, UpdateStatus, WeatherInfo,
    FRAME_TIME_HISTORY_CAP,
};
pub use window_rules::{
    is_shell_or_desktop_class, presenting_process_from_children, UWP_CORE_CLASS, UWP_FRAME_CLASS,
};
