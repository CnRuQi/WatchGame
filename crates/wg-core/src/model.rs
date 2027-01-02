use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

pub const FRAME_TIME_HISTORY_CAP: usize = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PowerMode {
    #[default]
    DesktopVisible,
    InGameOverlay,
    TrayIdle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum EtwStatus {
    Active,
    AccessDeniedNeedsAdmin,
    Failed(String),
    #[default]
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum RenderApi {
    #[default]
    Unknown,
    D3D9,
    D3D10,
    D3D11,
    D3D12,
    Vulkan,
    OpenGL,
    Dxgi,
}

impl RenderApi {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Unknown => "Unknown",
            Self::D3D9 => "D3D9",
            Self::D3D10 => "D3D10",
            Self::D3D11 => "D3D11",
            Self::D3D12 => "D3D12",
            Self::Vulkan => "Vulkan",
            Self::OpenGL => "OpenGL",
            Self::Dxgi => "DXGI",
        }
    }
}

impl fmt::Display for RenderApi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RenderApi {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "unknown" => Ok(Self::Unknown),
            "d3d9" | "dx9" => Ok(Self::D3D9),
            "d3d10" | "dx10" => Ok(Self::D3D10),
            "d3d11" | "dx11" => Ok(Self::D3D11),
            "d3d12" | "dx12" => Ok(Self::D3D12),
            "vulkan" | "vk" => Ok(Self::Vulkan),
            "opengl" | "gl" => Ok(Self::OpenGL),
            "dxgi" => Ok(Self::Dxgi),
            other => Err(format!("unknown render api: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum GpuVendor {
    Nvidia,
    Amd,
    Intel,
    #[default]
    Other,
}

impl GpuVendor {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Nvidia => "NVIDIA",
            Self::Amd => "AMD",
            Self::Intel => "Intel",
            Self::Other => "Other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PresentMode {
    #[default]
    Unknown,
    HardwareLegacyFlip,
    HardwareLegacyCopyToFrontBuffer,
    HardwareIndependentFlip,
    HardwareComposedIndependentFlip,
    ComposedFlip,
    ComposedCopyGpuGdi,
    ComposedCopyCpuGdi,
}

impl PresentMode {
    pub fn is_hardware(self) -> bool {
        matches!(
            self,
            Self::HardwareLegacyFlip
                | Self::HardwareLegacyCopyToFrontBuffer
                | Self::HardwareIndependentFlip
                | Self::HardwareComposedIndependentFlip
        )
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Unknown => "",
            Self::HardwareLegacyFlip => "Flip",
            Self::HardwareLegacyCopyToFrontBuffer => "Copy",
            Self::HardwareIndependentFlip => "Indep",
            Self::HardwareComposedIndependentFlip => "MPO",
            Self::ComposedFlip => "C-Flip",
            Self::ComposedCopyGpuGdi | Self::ComposedCopyCpuGdi => "GDI",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PawnIoStatus {
    #[default]
    Unknown,
    Installed {
        version: String,
    },
    TooOld {
        version: Option<String>,
    },
    NotInstalled,
    NeedsAdmin,
    ModuleMissing {
        file: String,
    },
    Unsupported(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SessionEndReason {
    ProcessExited,
    #[default]
    UserStopped,
    AppShutdown,
    RecoveredAfterCrash,
    IdleTimeout,
}

impl SessionEndReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ProcessExited => "process_exited",
            Self::UserStopped => "user_stopped",
            Self::AppShutdown => "app_shutdown",
            Self::RecoveredAfterCrash => "recovered_after_crash",
            Self::IdleTimeout => "idle_timeout",
        }
    }
}

impl fmt::Display for SessionEndReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SessionEndReason {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "process_exited" | "processexited" => Ok(Self::ProcessExited),
            "user_stopped" | "userstopped" => Ok(Self::UserStopped),
            "app_shutdown" | "appshutdown" => Ok(Self::AppShutdown),
            "recovered_after_crash" | "recoveredaftercrash" => Ok(Self::RecoveredAfterCrash),
            "idle_timeout" | "idletimeout" => Ok(Self::IdleTimeout),
            other => Err(format!("unknown session end reason: {other}")),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CpuMetrics {
    pub model_name: String,
    pub total_usage_pct: f32,
    pub p_core_usage_pct: Option<f32>,
    pub e_core_usage_pct: Option<f32>,
    pub p_core_count: usize,
    pub e_core_count: usize,
    pub per_core_usage_pct: Vec<f32>,
    pub per_core_is_p_core: Vec<bool>,
    pub avg_clock_mhz: f32,
    pub p_core_clock_mhz: Option<f32>,
    pub e_core_clock_mhz: Option<f32>,
    pub per_core_clock_mhz: Vec<f32>,
    pub temp_c: Option<f32>,
    pub power_w: Option<f32>,
    pub temp_source: String,
    #[serde(default)]
    pub p_core_temp_c: Option<f32>,
    #[serde(default)]
    pub e_core_temp_c: Option<f32>,
    #[serde(default)]
    pub power_pp0_w: Option<f32>,
    #[serde(default)]
    pub time_usage_pct: Option<f32>,
    #[serde(default)]
    pub usage_source: String,
    #[serde(default)]
    pub power_source: String,
    #[serde(default)]
    pub pawnio_status: PawnIoStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GpuMetrics {
    pub name: String,
    pub vendor: GpuVendor,
    pub is_virtual: bool,
    pub luid: Option<i64>,
    pub usage_pct: f32,
    pub temp_c: Option<f32>,
    pub hotspot_temp_c: Option<f32>,
    pub clock_mhz: Option<u32>,
    pub mem_clock_mhz: Option<u32>,
    pub power_w: Option<f32>,
    #[serde(default)]
    pub power_instant_w: Option<f32>,
    #[serde(default)]
    pub power_avg_w: Option<f32>,
    #[serde(default)]
    pub power_limit_w: Option<f32>,
    pub fan_pct: Option<f32>,
    pub fan_rpm: Option<u32>,
    pub vram_used_mb: f32,
    pub vram_total_mb: f32,
    pub vram_usage_pct: f32,
    pub backend: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MemoryMetrics {
    pub used_mb: f32,
    pub total_mb: f32,
    pub available_mb: f32,
    pub usage_pct: f32,
    pub commit_used_mb: f32,
    pub commit_total_mb: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DiskMetrics {
    pub name: String,
    pub mount_point: Option<String>,
    pub total_gb: f32,
    pub used_gb: f32,
    pub temp_c: Option<f32>,
    pub read_mb_s: f32,
    pub write_mb_s: f32,
    pub active_pct: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NetworkMetrics {
    pub adapter_name: String,
    pub download_kb_s: f32,
    pub upload_kb_s: f32,
    pub is_virtual: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FpsMetrics {
    pub target_pid: Option<u32>,
    pub fps: f32,
    pub frame_time_ms: f32,
    pub fps_1_low: f32,
    pub fps_01_low: f32,
    pub frame_time_history_ms: Vec<f32>,
    pub sample_count: u64,
    pub is_degraded: bool,
    pub render_api: RenderApi,
    pub mouse_polling_hz: Option<u32>,
    #[serde(default)]
    pub present_mode: PresentMode,
    #[serde(default)]
    pub primary_swapchain: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProcessEntry {
    pub pid: u32,
    pub name: String,
    pub exe_path: Option<String>,
    pub cpu_pct: f32,
    pub memory_mb: f32,
    pub thread_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ActiveSessionInfo {
    pub session_id: i64,
    pub exe_name: String,
    pub exe_path: Option<String>,
    pub pid: u32,
    pub start_time_unix: i64,
    pub elapsed_secs: u64,
    pub render_api: RenderApi,
    pub is_mock: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DiagPoint {
    pub ts_unix: i64,
    pub handle_count: u32,
    pub private_mb: f32,
    pub working_set_mb: f32,
    pub cpu_pct: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SelfDiagnostics {
    pub handle_count: u32,
    pub handle_baseline: u32,
    pub handle_delta: i32,
    pub private_mb: f32,
    pub working_set_mb: f32,
    pub cpu_pct: f32,
    pub uptime_secs: u64,
    pub is_elevated: bool,
    pub history: Vec<DiagPoint>,
    #[serde(default)]
    pub etw_events_lost: u32,
    #[serde(default)]
    pub etw_buffers_lost: u32,
    #[serde(default)]
    pub etw_decode_fallback_count: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct WeatherInfo {
    pub city: String,
    pub temp_c: f32,
    pub condition: String,
    pub updated_unix_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct FrameTimeHistogram {
    pub under_8_3_ms: u64,
    pub ms_8_3_to_16_7: u64,
    pub ms_16_7_to_33_3: u64,
    pub over_33_3_ms: u64,
}

impl FrameTimeHistogram {
    /// Total number of frame-time samples recorded across all four buckets.
    pub fn total(&self) -> u64 {
        self.under_8_3_ms
            .saturating_add(self.ms_8_3_to_16_7)
            .saturating_add(self.ms_16_7_to_33_3)
            .saturating_add(self.over_33_3_ms)
    }

    /// Percentage share `[0.0, 100.0]` for each bucket; returns zeros when empty.
    pub fn bucket_pcts(&self) -> [f32; 4] {
        let total = self.total();
        if total == 0 {
            return [0.0; 4];
        }
        let denom = total as f64;
        [
            (self.under_8_3_ms as f64 * 100.0 / denom) as f32,
            (self.ms_8_3_to_16_7 as f64 * 100.0 / denom) as f32,
            (self.ms_16_7_to_33_3 as f64 * 100.0 / denom) as f32,
            (self.over_33_3_ms as f64 * 100.0 / denom) as f32,
        ]
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct BenchmarkResult {
    pub exe_name: String,
    pub duration_secs: f32,
    pub sample_count: u64,
    pub avg_fps: f32,
    pub fps_1_low: f32,
    pub fps_01_low: f32,
    pub p95_ft_ms: f32,
    pub p99_ft_ms: f32,
    pub stutter_pct: f32,
    pub histogram: FrameTimeHistogram,
    pub finished_unix_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct BenchmarkStatus {
    pub active: bool,
    pub target_exe: Option<String>,
    pub elapsed_secs: f32,
    pub remaining_secs: Option<f32>,
    pub frame_count: u64,
    pub last_result: Option<BenchmarkResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AlertState {
    pub cpu_overheat: bool,
    pub gpu_overheat: bool,
    pub low_fps: bool,
    pub summary: String,
}

impl AlertState {
    /// Return `true` when any alert flag is currently active.
    pub fn any(&self) -> bool {
        self.cpu_overheat || self.gpu_overheat || self.low_fps
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MetricsSnapshot {
    pub timestamp_unix_ms: i64,
    pub power_mode: PowerMode,
    pub etw_status: EtwStatus,
    pub cpu: CpuMetrics,
    pub gpus: Vec<GpuMetrics>,
    pub memory: MemoryMetrics,
    pub disks: Vec<DiskMetrics>,
    pub network: Vec<NetworkMetrics>,
    pub fps: FpsMetrics,
    pub active_session: Option<ActiveSessionInfo>,
    pub diagnostics: SelfDiagnostics,
    #[serde(default)]
    pub weather: Option<WeatherInfo>,
    #[serde(default)]
    pub benchmark: BenchmarkStatus,
    #[serde(default)]
    pub alerts: AlertState,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionSummary {
    pub id: i64,
    pub exe_name: String,
    pub exe_path: Option<String>,
    pub pid: u32,
    pub start_time_unix: i64,
    pub end_time_unix: Option<i64>,
    pub duration_secs: u64,
    pub end_reason: Option<SessionEndReason>,
    pub avg_fps: f32,
    pub fps_1_low: f32,
    pub fps_01_low: f32,
    pub max_fps: f32,
    pub min_fps: f32,
    pub avg_cpu_pct: f32,
    pub max_cpu_temp_c: Option<f32>,
    pub avg_gpu_pct: f32,
    pub max_gpu_temp_c: Option<f32>,
    pub max_ram_used_mb: f32,
    pub max_vram_used_mb: f32,
    pub render_api: RenderApi,
    pub sample_count: u64,
    pub is_mock: bool,
    #[serde(default)]
    pub is_benchmark: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionSampleRow {
    pub ts_unix_ms: i64,
    pub fps: f32,
    pub frame_time_ms: f32,
    pub fps_1_low: f32,
    pub fps_01_low: f32,
    pub cpu_usage_pct: f32,
    pub cpu_temp_c: Option<f32>,
    pub cpu_clock_mhz: f32,
    pub cpu_power_w: Option<f32>,
    pub gpu_usage_pct: f32,
    pub gpu_temp_c: Option<f32>,
    pub gpu_clock_mhz: Option<u32>,
    pub gpu_power_w: Option<f32>,
    pub vram_used_mb: f32,
    pub ram_used_mb: f32,
    pub disk_temp_c: Option<f32>,
    pub net_down_kb_s: f32,
    pub net_up_kb_s: f32,
    pub mouse_polling_hz: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProcessSnapshotRow {
    pub ts_unix_ms: i64,
    pub entries: Vec<ProcessEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionDetail {
    pub summary: SessionSummary,
    pub samples: Vec<SessionSampleRow>,
    #[serde(default)]
    pub process_snapshots: Vec<ProcessSnapshotRow>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    #[default]
    Csv,
    Json,
}

impl ExportFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
        }
    }

    pub fn extension(&self) -> &'static str {
        self.as_str()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StorageStats {
    pub db_path: String,
    pub db_size_bytes: u64,
    pub session_count: u64,
    pub sample_count: u64,
    pub oldest_session_unix: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CacheSummary {
    pub log_bytes: u64,
    pub db_bytes: u64,
    pub wal_bytes: u64,
    pub temp_bytes: u64,
    pub session_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CacheCleanupResult {
    pub freed_bytes: u64,
    pub deleted_files: u32,
    pub deleted_sessions: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct UpdateInfo {
    pub version: String,
    pub tag_name: String,
    pub title: String,
    pub release_notes: String,
    pub published_at: String,
    pub asset_name: String,
    pub size_bytes: u64,
    pub download_url: String,
    pub sha256: Option<String>,
    pub is_prerelease: bool,
    pub has_update: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub enum UpdateStatus {
    #[default]
    Idle,
    Checking,
    UpToDate {
        checked_at_unix: i64,
    },
    Available(UpdateInfo),
    Downloading {
        version: String,
        downloaded_bytes: u64,
        total_bytes: u64,
        speed_kb_s: f32,
    },
    ReadyToInstall {
        info: UpdateInfo,
        zip_path: String,
    },
    Applying,
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct UpdateStateSnapshot {
    pub current_version: String,
    pub is_portable: bool,
    pub status: UpdateStatus,
}
