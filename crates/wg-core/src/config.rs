use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
static DEFAULT_DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("config io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("config parse error: {0}")]
    TomlDe(#[from] toml::de::Error),
    #[error("config serialize error: {0}")]
    TomlSer(#[from] toml::ser::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AnchorPosition {
    #[default]
    TopLeft,
    TopCenter,
    TopRight,
    MiddleLeft,
    MiddleCenter,
    MiddleRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl AnchorPosition {
    /// Return normalized anchor point `(x, y)` in `[0.0, 1.0]`.
    pub fn as_normalized(self) -> (f32, f32) {
        match self {
            Self::TopLeft => (0.0, 0.0),
            Self::TopCenter => (0.5, 0.0),
            Self::TopRight => (1.0, 0.0),
            Self::MiddleLeft => (0.0, 0.5),
            Self::MiddleCenter => (0.5, 0.5),
            Self::MiddleRight => (1.0, 0.5),
            Self::BottomLeft => (0.0, 1.0),
            Self::BottomCenter => (0.5, 1.0),
            Self::BottomRight => (1.0, 1.0),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_corner_radius() -> f32 {
    8.0
}

fn default_hotkey_cycle_preset() -> String {
    "Ctrl+Shift+P".to_string()
}

fn default_weather_refresh_mins() -> u32 {
    30
}

fn default_heuristic_enter_debounce_ms() -> u64 {
    3000
}

fn default_game_library_folders() -> Vec<String> {
    vec![
        r"\steamapps\common\",
        r"\Epic Games\",
        r"\GOG Galaxy\Games\",
        r"\GOG Games\",
        r"\XboxGames\",
        r"\Ubisoft Game Launcher\games\",
        r"\EA Games\",
        r"\Origin Games\",
        r"\Amazon Games\Library\",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum OverlayPreset {
    #[default]
    CompactBar,
    MinimalFps,
    #[serde(alias = "VerticalCard")]
    DetailedCard,
    #[serde(alias = "MultiCoreDetailed")]
    FullMonitor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TextEdgeStyle {
    #[default]
    Auto,
    Shadow,
    Outline4,
    Outline8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HudItemConfig {
    pub fps: bool,
    pub fps_1_low: bool,
    pub fps_01_low: bool,
    pub frame_time: bool,
    pub frame_time_graph: bool,
    pub cpu_usage: bool,
    pub cpu_pe_cores: bool,
    pub cpu_clock: bool,
    pub cpu_temp: bool,
    pub cpu_power: bool,
    pub gpu_usage: bool,
    pub gpu_temp: bool,
    pub gpu_clock: bool,
    pub gpu_power: bool,
    pub gpu_fan: bool,
    pub vram: bool,
    pub ram: bool,
    pub network: bool,
    pub disk_temp: bool,
    pub session_time: bool,
    pub mouse_hz: bool,
    #[serde(default)]
    pub weather: bool,
}

impl Default for HudItemConfig {
    fn default() -> Self {
        Self {
            fps: true,
            fps_1_low: false,
            fps_01_low: false,
            frame_time: false,
            frame_time_graph: false,
            cpu_usage: true,
            cpu_pe_cores: false,
            cpu_clock: false,
            cpu_temp: true,
            cpu_power: false,
            gpu_usage: true,
            gpu_temp: true,
            gpu_clock: false,
            gpu_power: false,
            gpu_fan: false,
            vram: false,
            ram: false,
            network: false,
            disk_temp: false,
            session_time: false,
            mouse_hz: false,
            weather: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThresholdColors {
    pub fps_good_threshold: f32,
    pub fps_warn_threshold: f32,
    pub temp_warn_c: f32,
    pub temp_crit_c: f32,
    pub color_good: [u8; 4],
    pub color_warn: [u8; 4],
    pub color_crit: [u8; 4],
    pub color_text: [u8; 4],
    pub color_muted: [u8; 4],
    pub color_accent: [u8; 4],
    pub bg_color: [u8; 4],
}

impl Default for ThresholdColors {
    fn default() -> Self {
        Self {
            fps_good_threshold: 60.0,
            fps_warn_threshold: 30.0,
            temp_warn_c: 75.0,
            temp_crit_c: 88.0,
            color_good: [74, 222, 128, 255],
            color_warn: [250, 204, 21, 255],
            color_crit: [248, 113, 113, 255],
            color_text: [248, 250, 252, 255],
            color_muted: [176, 189, 208, 255],
            color_accent: [56, 189, 248, 255],
            bg_color: [11, 15, 23, 255],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayConfig {
    pub enabled: bool,
    #[serde(skip)]
    pub preview_mode: bool,
    pub locked: bool,
    pub preset: OverlayPreset,
    pub anchor: AnchorPosition,
    pub offset_x: f32,
    pub offset_y: f32,
    pub scale: f32,
    pub bg_opacity: f32,
    #[serde(default)]
    pub bg_blur: bool,
    #[serde(default)]
    pub font_family: String,
    #[serde(default)]
    pub font_size_delta: f32,
    #[serde(default)]
    pub text_edge: TextEdgeStyle,
    #[serde(default)]
    pub monitor_name: Option<String>,
    #[serde(default = "default_corner_radius")]
    pub corner_radius_px: f32,
    pub exclude_from_capture: bool,
    pub hotkey_toggle: String,
    pub hotkey_toggle_lock: String,
    pub hotkey_reset_lows: String,
    #[serde(default = "default_hotkey_cycle_preset")]
    pub hotkey_cycle_preset: String,
    pub items: HudItemConfig,
    pub colors: ThresholdColors,
    /// Layout revision. Old CompactBar configs (rev < 2) are migrated once to the lean,
    /// high-contrast GamePP-style defaults because the previous rainbow/frosted look was
    /// unreadable over gameplay.
    #[serde(default)]
    pub layout_rev: u32,
}

/// Current overlay layout revision.
pub const OVERLAY_LAYOUT_REV: u32 = 2;

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            preview_mode: false,
            locked: true,
            preset: OverlayPreset::CompactBar,
            anchor: AnchorPosition::TopLeft,
            offset_x: 16.0,
            offset_y: 16.0,
            scale: 1.0,
            bg_opacity: 0.86,
            bg_blur: false,
            font_family: String::new(),
            font_size_delta: 0.0,
            text_edge: TextEdgeStyle::Auto,
            monitor_name: None,
            corner_radius_px: default_corner_radius(),
            exclude_from_capture: false,
            hotkey_toggle: "Ctrl+Shift+O".to_string(),
            hotkey_toggle_lock: "Ctrl+Shift+L".to_string(),
            hotkey_reset_lows: "Ctrl+Shift+R".to_string(),
            hotkey_cycle_preset: default_hotkey_cycle_preset(),
            items: HudItemConfig::default(),
            colors: ThresholdColors::default(),
            layout_rev: OVERLAY_LAYOUT_REV,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProcessClassification {
    WhitelistedGame,
    CustomGame,
    Blacklisted,
    Unknown,
}

impl ProcessClassification {
    pub fn is_game(self) -> bool {
        matches!(self, Self::WhitelistedGame | Self::CustomGame)
    }
}

/// Current built-in blacklist revision. Older configs (rev < `BUILTIN_BLACKLIST_REV`) receive a
/// one-time case-insensitive union merge of default blacklist entries without removing user rules.
pub const BUILTIN_BLACKLIST_REV: u32 = 2;

fn default_blacklist_exes() -> Vec<String> {
    vec![
        // Monitoring & overlay tools
        "WatchGame.exe",
        "GamePPLite.exe",
        "scrshot.exe",
        "DeepSeek Harness.exe",
        "PresentMon.exe",
        "CapFrameX.exe",
        "RTSS.exe",
        "MSIAfterburner.exe",
        "HWiNFO64.exe",
        "NVIDIA Overlay.exe",
        "NVIDIA Share.exe",
        "NVIDIA App.exe",
        "AMDRSServ.exe",
        "AMDRSSrcExt.exe",
        "RadeonSoftware.exe",
        "GameBar.exe",
        "OverwolfBrowser.exe",
        "obs64.exe",
        "obs-browser-page.exe",
        // Windows shell & system processes
        "explorer.exe",
        "dwm.exe",
        "ApplicationFrameHost.exe",
        "SearchHost.exe",
        "ShellExperienceHost.exe",
        "StartMenuExperienceHost.exe",
        "TextInputHost.exe",
        "SystemSettings.exe",
        "Taskmgr.exe",
        "RuntimeBroker.exe",
        "svchost.exe",
        "cmd.exe",
        "conhost.exe",
        "WindowsTerminal.exe",
        "powershell.exe",
        "pwsh.exe",
        "rundll32.exe",
        "tabtip.exe",
        // Browsers, WebView2 & Electron
        "chrome.exe",
        "msedge.exe",
        "msedgewebview2.exe",
        "firefox.exe",
        "brave.exe",
        "opera.exe",
        "vivaldi.exe",
        "electron.exe",
        "iexplore.exe",
        // IDE, AI editors, notes, chat, office & media
        "Code.exe",
        "Code - Insiders.exe",
        "devenv.exe",
        "Cursor.exe",
        "Antigravity.exe",
        "Trae.exe",
        "Windsurf.exe",
        "Notion.exe",
        "Obsidian.exe",
        "idea64.exe",
        "clion64.exe",
        "rider64.exe",
        "pycharm64.exe",
        "goland64.exe",
        "webstorm64.exe",
        "sublime_text.exe",
        "zed.exe",
        "Postman.exe",
        "Discord.exe",
        "DiscordCanary.exe",
        "DiscordPTB.exe",
        "Teams.exe",
        "Slack.exe",
        "Telegram.exe",
        "WeChat.exe",
        "Weixin.exe",
        "WeChatAppEx.exe",
        "WXWork.exe",
        "QQ.exe",
        "QQNT.exe",
        "TIM.exe",
        "Feishu.exe",
        "Lark.exe",
        "DingTalk.exe",
        "wps.exe",
        "wpp.exe",
        "et.exe",
        "WINWORD.EXE",
        "EXCEL.EXE",
        "POWERPNT.EXE",
        "Spotify.exe",
        "cloudmusic.exe",
        "QQMusic.exe",
        "Bilibili.exe",
        "vlc.exe",
        "mpv.exe",
        "PotPlayerMini64.exe",
        "PotPlayerMini.exe",
        // Desktop utilities, file/task managers & proxy clients
        "rustyfiles.exe",
        "argus-admin.exe",
        "argus-service.exe",
        "Snipaste.exe",
        "PixPin.exe",
        "ShareX.exe",
        "Everything.exe",
        "Listary.exe",
        "SystemInformer.exe",
        "ProcessHacker.exe",
        "procexp.exe",
        "procexp64.exe",
        "MiSmartShareHandoff.exe",
        "MiSmartShareHost.exe",
        "PowerToys.Settings.exe",
        "PowerToys.Peek.UI.exe",
        "v2rayN.exe",
        "mihomo.exe",
        "Clash Verge.exe",
        // Game platform launchers & web helpers
        "steam.exe",
        "steamwebhelper.exe",
        "EpicGamesLauncher.exe",
        "EpicWebHelper.exe",
        "EpicOnlineServicesUIHelper.exe",
        "Battle.net.exe",
        "EADesktop.exe",
        "EACefSubProcess.exe",
        "EALauncher.exe",
        "EALaunchHelper.exe",
        "GalaxyClient.exe",
        "GalaxyClient Helper.exe",
        "UbisoftGameLauncher64.exe",
        "UplayWebCore.exe",
        "Origin.exe",
        "XboxApp.exe",
        "XboxPcApp.exe",
        "LeagueClient.exe",
        "LeagueClientUxRender.exe",
        "REDlauncher.exe",
        "REDprelauncher.exe",
        "SocialClubHelper.exe",
        "HYP.exe",
        // Remote streaming & virtual display clients
        "parsecd.exe",
        "AnyDesk.exe",
        "GameViewer.exe",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameDetectionConfig {
    pub whitelist_exes: Vec<String>,
    pub custom_game_paths: Vec<String>,
    pub blacklist_exes: Vec<String>,
    #[serde(default)]
    pub builtin_blacklist_rev: u32,
    pub virtual_adapter_keywords: Vec<String>,
    pub allow_heuristic_dxgi_fullscreen: bool,
    #[serde(default = "default_true")]
    pub auto_detect_foreground_3d: bool,
    #[serde(default = "default_game_library_folders")]
    pub game_library_folders: Vec<String>,
    #[serde(default = "default_heuristic_enter_debounce_ms")]
    pub heuristic_enter_debounce_ms: u64,
}

impl Default for GameDetectionConfig {
    fn default() -> Self {
        Self {
            whitelist_exes: vec![
                "StarRail.exe",
                "YuanShen.exe",
                "GenshinImpact.exe",
                "ZenlessZoneZero.exe",
                "BH3.exe",
                "Client-Win64-Shipping.exe",
                "b1-Win64-Shipping.exe",
                "cs2.exe",
                "dota2.exe",
                "League of Legends.exe",
                "VALORANT-Win64-Shipping.exe",
                "VALORANT.exe",
                "eldenring.exe",
                "Cyberpunk2077.exe",
                "NarakaBladepoint.exe",
                "TslGame.exe",
                "r5apex.exe",
                "DeltaForceClient-Win64-Shipping.exe",
                "MonsterHunterWilds.exe",
                "MonsterHunterWorld.exe",
                "MonsterHunterRise.exe",
                "GTA5.exe",
                "GTA5_Enhanced.exe",
                "PlayGTAV.exe",
                "RDR2.exe",
                "witcher3.exe",
                "Overwatch.exe",
                "Wow.exe",
                "ffxiv_dx11.exe",
                "destiny2.exe",
                "Warframe.x64.exe",
                "RainbowSix.exe",
                "RainbowSix_Vulkan.exe",
                "EscapeFromTarkov.exe",
                "Palworld-Win64-Shipping.exe",
                "helldivers2.exe",
                "ForzaHorizon5.exe",
                "bg3.exe",
                "bg3_dx11.exe",
                "sekiro.exe",
                "DarkSoulsIII.exe",
                "ArmoredCore6.exe",
                "Wuthering Waves.exe",
                "InfinityNikki.exe",
                "X6Game-Win64-Shipping.exe",
                "cod.exe",
                "bf2042.exe",
                "Discovery.exe",
                "deadlock.exe",
                "project8.exe",
                "PathOfExileSteam.exe",
                "PathOfExile_x64.exe",
                "Diablo IV.exe",
                "Hades.exe",
                "Hades2.exe",
                "Terraria.exe",
                "Stardew Valley.exe",
                "javaw.exe",
                "Minecraft.Windows.exe",
                "RocketLeague.exe",
                "FortniteClient-Win64-Shipping.exe",
                "RustClient.exe",
                "HollowKnight.exe",
                "Balatro.exe",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            custom_game_paths: Vec::new(),
            blacklist_exes: default_blacklist_exes(),
            builtin_blacklist_rev: BUILTIN_BLACKLIST_REV,
            virtual_adapter_keywords: vec![
                "GameViewer",
                "MuMu",
                "Zako",
                "Parsec",
                "Virtual",
                "Microsoft Basic",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            allow_heuristic_dxgi_fullscreen: false,
            auto_detect_foreground_3d: true,
            game_library_folders: default_game_library_folders(),
            heuristic_enter_debounce_ms: default_heuristic_enter_debounce_ms(),
        }
    }
}

fn normalize_win_path(path: &str) -> String {
    path.trim()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

fn extract_exe_basename(input: &str) -> &str {
    input
        .trim()
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(input.trim())
}

impl GameDetectionConfig {
    /// Classify a process strictly by exact basename/path rules (never substring matching).
    ///
    /// Precedence: explicit blacklist -> custom game path -> exact whitelist -> unknown.
    pub fn classify_process(&self, exe_name: &str, exe_path: Option<&str>) -> ProcessClassification {
        let base_from_name = extract_exe_basename(exe_name);
        let base_from_path = exe_path.map(extract_exe_basename);

        let is_blacklisted = |candidate: &str| {
            !candidate.is_empty()
                && self
                    .blacklist_exes
                    .iter()
                    .any(|b| b.eq_ignore_ascii_case(candidate))
        };
        if is_blacklisted(base_from_name) || base_from_path.is_some_and(is_blacklisted) {
            return ProcessClassification::Blacklisted;
        }

        if let Some(raw_path) = exe_path {
            let norm_path = normalize_win_path(raw_path);
            if !norm_path.is_empty()
                && self.custom_game_paths.iter().any(|entry| {
                    let norm_entry = normalize_win_path(entry);
                    !norm_entry.is_empty() && norm_entry == norm_path
                })
            {
                return ProcessClassification::CustomGame;
            }
        }

        let is_whitelisted = |candidate: &str| {
            !candidate.is_empty()
                && self
                    .whitelist_exes
                    .iter()
                    .any(|w| w.eq_ignore_ascii_case(candidate))
        };
        if is_whitelisted(base_from_name) || base_from_path.is_some_and(is_whitelisted) {
            return ProcessClassification::WhitelistedGame;
        }

        ProcessClassification::Unknown
    }

    /// Check whether a GPU or display adapter name matches configured virtual display keywords.
    pub fn is_virtual_adapter_name(&self, name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        self.virtual_adapter_keywords.iter().any(|kw| {
            let kw_trimmed = kw.trim();
            !kw_trimmed.is_empty() && lower.contains(&kw_trimmed.to_ascii_lowercase())
        })
    }

    /// Check whether an executable path resides under a configured game library folder,
    /// explicitly excluding Epic Launcher and WindowsApps.
    pub fn is_game_library_path(&self, exe_path: &str) -> bool {
        let norm = normalize_win_path(exe_path);
        if norm.is_empty()
            || norm.contains(r"\epic games\launcher\")
            || norm.contains(r"\windowsapps\")
        {
            return false;
        }
        self.game_library_folders.iter().any(|folder| {
            let norm_folder = folder.trim().replace('/', "\\").to_ascii_lowercase();
            !norm_folder.is_empty() && norm.contains(&norm_folder)
        })
    }
    /// Check whether an executable name (or path) is a generic JVM host (`javaw.exe` / `java.exe`).
    pub fn is_generic_jvm_exe(exe_name: &str) -> bool {
        let base = extract_exe_basename(exe_name);
        base.eq_ignore_ascii_case("javaw.exe") || base.eq_ignore_ascii_case("java.exe")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SensorConfig {
    #[serde(default)]
    pub debug_mode: bool,
    #[serde(default = "default_true")]
    pub enable_pawnio_msr: bool,
    #[serde(default)]
    pub disable_drive_scan: bool,
    #[serde(default = "default_true")]
    pub safe_storage_mode: bool,
    #[serde(default)]
    pub disable_gpu_ext_sensors: bool,
    #[serde(default = "default_true")]
    pub gpu_hotspot_nvapi: bool,
    #[serde(default = "default_true")]
    pub prefer_instant_gpu_power: bool,
    #[serde(default)]
    pub disable_acpi_thermal: bool,
    #[serde(default)]
    pub audio_compat_timer_mode: bool,
}

impl Default for SensorConfig {
    fn default() -> Self {
        Self {
            debug_mode: false,
            enable_pawnio_msr: true,
            disable_drive_scan: false,
            safe_storage_mode: true,
            disable_gpu_ext_sensors: false,
            gpu_hotspot_nvapi: true,
            prefer_instant_gpu_power: true,
            disable_acpi_thermal: false,
            audio_compat_timer_mode: false,
        }
    }
}

impl SensorConfig {
    /// Return whether extended GPU sensors (NVAPI hotspot, etc.) are effectively enabled,
    /// respecting both the legacy `gpu_hotspot_nvapi` flag and `disable_gpu_ext_sensors`.
    pub fn effective_gpu_ext_sensors_enabled(&self) -> bool {
        self.gpu_hotspot_nvapi && !self.disable_gpu_ext_sensors
    }

    /// Apply the audio-compatibility safe preset to minimize timer and hardware probe jitter.
    pub fn apply_audio_compat_preset(&mut self) {
        self.audio_compat_timer_mode = true;
        self.disable_drive_scan = true;
        self.disable_acpi_thermal = true;
        self.safe_storage_mode = true;
        self.disable_gpu_ext_sensors = true;
        self.gpu_hotspot_nvapi = false;
    }

    /// Reset all sensor options back to their default values.
    pub fn reset_defaults(&mut self) {
        *self = Self::default();
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReportConfig {
    #[serde(default = "default_true")]
    pub disable_auto_popup: bool,
    #[serde(default)]
    pub popup_report_after_game: bool,
    #[serde(default)]
    pub max_retained_sessions: u32,
    #[serde(default)]
    pub show_weather_location: bool,
    #[serde(default)]
    pub weather_city: String,
    #[serde(default = "default_weather_refresh_mins")]
    pub weather_refresh_mins: u32,
}

impl Default for ReportConfig {
    fn default() -> Self {
        Self {
            disable_auto_popup: true,
            popup_report_after_game: false,
            max_retained_sessions: 0,
            show_weather_location: false,
            weather_city: String::new(),
            weather_refresh_mins: default_weather_refresh_mins(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemeMode {
    #[default]
    Auto,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ProxyMode {
    #[default]
    System,
    Custom,
    Direct,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateConfig {
    pub auto_check_on_startup: bool,
    pub include_prerelease: bool,
    pub proxy_mode: ProxyMode,
    pub custom_proxy_url: String,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            auto_check_on_startup: false,
            include_prerelease: true,
            proxy_mode: ProxyMode::System,
            custom_proxy_url: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub sample_interval_ms: u64,
    pub slow_sensor_interval_secs: u64,
    pub idle_sleep_enabled: bool,
    pub autostart: bool,
    #[serde(default)]
    pub autostart_delay_secs: u32,
    pub record_process_snapshots: bool,
    pub db_path: Option<String>,
    pub theme_mode: ThemeMode,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            sample_interval_ms: 1000,
            slow_sensor_interval_secs: 15,
            idle_sleep_enabled: true,
            autostart: false,
            autostart_delay_secs: 0,
            record_process_snapshots: false,
            db_path: None,
            theme_mode: ThemeMode::Auto,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertConfig {
    pub enabled: bool,
    pub cpu_temp_threshold_c: f32,
    pub gpu_temp_threshold_c: f32,
    pub low_fps_threshold: f32,
    pub tray_notify: bool,
    pub cooldown_secs: u32,
}

impl Default for AlertConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            cpu_temp_threshold_c: 88.0,
            gpu_temp_threshold_c: 85.0,
            low_fps_threshold: 30.0,
            tray_notify: false,
            cooldown_secs: 60,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BenchmarkConfig {
    pub hotkey_benchmark: String,
    pub default_duration_secs: u32,
    pub auto_save_history: bool,
}

impl Default for BenchmarkConfig {
    fn default() -> Self {
        Self {
            hotkey_benchmark: "Ctrl+Shift+B".to_string(),
            default_duration_secs: 60,
            auto_save_history: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PerGameProfile {
    pub exe_name: String,
    pub preset: Option<OverlayPreset>,
    pub anchor: Option<AnchorPosition>,
    pub bg_opacity: Option<f32>,
    pub scale: Option<f32>,
    pub enabled: Option<bool>,
}

impl PerGameProfile {
    /// Apply non-`None` per-game overrides onto a clone of the base overlay configuration.
    pub fn apply_profile(base: &OverlayConfig, profile: &PerGameProfile) -> OverlayConfig {
        let mut out = base.clone();
        if let Some(preset) = profile.preset {
            out.preset = preset;
        }
        if let Some(anchor) = profile.anchor {
            out.anchor = anchor;
        }
        if let Some(opacity) = profile.bg_opacity.filter(|v| v.is_finite()) {
            out.bg_opacity = opacity.clamp(0.0, 1.0);
        }
        if let Some(scale) = profile.scale.filter(|v| v.is_finite()) {
            out.scale = scale.clamp(0.75, 2.0);
        }
        if let Some(enabled) = profile.enabled {
            out.enabled = enabled;
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AppConfig {
    pub general: GeneralConfig,
    pub overlay: OverlayConfig,
    pub game_detection: GameDetectionConfig,
    pub update: UpdateConfig,
    #[serde(default)]
    pub sensors: SensorConfig,
    #[serde(default)]
    pub reports: ReportConfig,
    #[serde(default)]
    pub alerts: AlertConfig,
    #[serde(default)]
    pub benchmark: BenchmarkConfig,
    #[serde(default)]
    pub per_game_profiles: Vec<PerGameProfile>,
}

/// Directory containing the currently running executable.
pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Resolve portable data directory for an arbitrary executable directory without touching global
/// `OnceLock` state.
///
/// Returns `Some(dir.join("data"))` only when `dir.join("portable.flag")` exists as a regular file
/// and `dir.join("data")` passes an actual write/delete probe.
pub fn resolve_portable_data_dir_from(dir: &Path) -> Option<PathBuf> {
    if !dir.join("portable.flag").is_file() {
        return None;
    }
    let data_dir = dir.join("data");
    probe_dir_writable(&data_dir).then_some(data_dir)
}

/// Return whether the given executable directory activates portable mode.
pub fn is_portable_mode_from(dir: &Path) -> bool {
    resolve_portable_data_dir_from(dir).is_some()
}

/// Resolve the default data directory: portable mode (`exe_dir/portable.flag` + writable
/// `exe_dir/data`) takes highest priority, otherwise picks the first writable fallback candidate.
pub fn resolve_default_data_dir_from(exe_directory: &Path, candidates: &[PathBuf]) -> PathBuf {
    if let Some(portable_dir) = resolve_portable_data_dir_from(exe_directory) {
        return portable_dir;
    }
    select_writable_data_dir(candidates)
}

/// Return whether this running instance resolved to portable mode (`exe_dir/data`).
pub fn is_portable_mode() -> bool {
    static IS_PORTABLE: OnceLock<bool> = OnceLock::new();
    *IS_PORTABLE.get_or_init(|| {
        let exe = exe_dir();
        let resolved = AppConfig::default_data_dir();
        exe.join("portable.flag").is_file() && resolved == exe.join("data")
    })
}

/// Build ordered candidate data directories for WatchGame without probing the filesystem.
///
/// Order: `%LOCALAPPDATA%\WatchGame`, `%USERPROFILE%\AppData\LocalLow\WatchGame`, `%TEMP%\WatchGame`.
pub fn candidate_data_dirs_from(
    local_app_data: Option<PathBuf>,
    user_profile: Option<PathBuf>,
    temp_dir: PathBuf,
) -> Vec<PathBuf> {
    let mut candidates = Vec::with_capacity(3);
    let mut push_unique = |path: PathBuf| {
        if !path.as_os_str().is_empty() && !candidates.iter().any(|c| c == &path) {
            candidates.push(path);
        }
    };

    if let Some(dir) = local_app_data.filter(|p| !p.as_os_str().is_empty()) {
        push_unique(dir.join("WatchGame"));
    }
    if let Some(profile) = user_profile.filter(|p| !p.as_os_str().is_empty()) {
        push_unique(profile.join("AppData").join("LocalLow").join("WatchGame"));
    }
    if !temp_dir.as_os_str().is_empty() {
        push_unique(temp_dir.join("WatchGame"));
    }
    candidates
}

/// Ordered candidate data directories resolved from the current process environment.
pub fn candidate_data_dirs() -> Vec<PathBuf> {
    candidate_data_dirs_from(
        std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
        std::env::var_os("USERPROFILE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
        std::env::temp_dir(),
    )
}

/// Probe whether `dir` can actually be created, written to, and deleted from by the current
/// process token (including Low Mandatory Level processes where `create_dir_all` on an existing
/// Medium-IL directory succeeds even though file creation fails with `ERROR_ACCESS_DENIED`).
pub fn probe_dir_writable(dir: &Path) -> bool {
    if dir.as_os_str().is_empty() || fs::create_dir_all(dir).is_err() {
        return false;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let probe_path = dir.join(format!(".wg_write_probe.{}.{stamp}.{seq}", std::process::id()));

    let write_ok = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe_path)?;
        file.write_all(b"ok")?;
        drop(file);
        Ok(())
    })();

    let remove_ok = fs::remove_file(&probe_path).is_ok();
    write_ok.is_ok() && remove_ok
}

/// Pick the first writable directory from `candidates`, falling back to the last candidate (or
/// `%TEMP%\WatchGame` if `candidates` is empty).
pub fn select_writable_data_dir(candidates: &[PathBuf]) -> PathBuf {
    for dir in candidates {
        if probe_dir_writable(dir) {
            return dir.clone();
        }
    }
    candidates
        .last()
        .cloned()
        .unwrap_or_else(|| std::env::temp_dir().join("WatchGame"))
}

impl AppConfig {
    /// Return the writable WatchGame data directory (cached for the process lifetime).
    ///
    /// Highest priority: portable mode (`exe_dir\portable.flag` exists and `exe_dir\data` is
    /// writable). Otherwise probes `%LOCALAPPDATA%\WatchGame`, then falls back to
    /// `%USERPROFILE%\AppData\LocalLow\WatchGame` (writable under Low Mandatory Level) and
    /// `%TEMP%\WatchGame`.
    pub fn default_data_dir() -> PathBuf {
        DEFAULT_DATA_DIR
            .get_or_init(|| resolve_default_data_dir_from(&exe_dir(), &candidate_data_dirs()))
            .clone()
    }

    pub fn default_config_path() -> PathBuf {
        Self::default_data_dir().join("config.toml")
    }

    pub fn default_db_path(&self) -> PathBuf {
        self.general
            .db_path
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| Self::default_data_dir().join("watchgame.db"))
    }

    /// Look up a per-game overlay profile by exact executable basename (case-insensitive).
    pub fn resolve_profile(&self, exe_name: &str) -> Option<&PerGameProfile> {
        let target = extract_exe_basename(exe_name);
        if target.is_empty() {
            return None;
        }
        self.per_game_profiles.iter().find(|p| {
            let candidate = extract_exe_basename(&p.exe_name);
            !candidate.is_empty() && candidate.eq_ignore_ascii_case(target)
        })
    }

    pub fn sanitize(&mut self) {
        // One-time visual migration for pre-redesign CompactBar configurations.
        if self.overlay.preset == OverlayPreset::CompactBar && self.overlay.layout_rev < OVERLAY_LAYOUT_REV {
            let defaults = OverlayConfig::default();
            self.overlay.items = defaults.items.clone();
            self.overlay.bg_opacity = defaults.bg_opacity;
            self.overlay.bg_blur = false;
            self.overlay.text_edge = defaults.text_edge;
            self.overlay.layout_rev = OVERLAY_LAYOUT_REV;
        }
        // One-time incremental union merge for legacy blacklist configurations.
        if self.game_detection.builtin_blacklist_rev < BUILTIN_BLACKLIST_REV {
            for entry in default_blacklist_exes() {
                if !self
                    .game_detection
                    .blacklist_exes
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(&entry))
                {
                    self.game_detection.blacklist_exes.push(entry);
                }
            }
            self.game_detection.builtin_blacklist_rev = BUILTIN_BLACKLIST_REV;
        }
        self.general.sample_interval_ms = self.general.sample_interval_ms.clamp(250, 10_000);
        self.general.slow_sensor_interval_secs =
            self.general.slow_sensor_interval_secs.clamp(5, 300);
        self.general.autostart_delay_secs = self.general.autostart_delay_secs.clamp(0, 300);
        self.overlay.scale = if self.overlay.scale.is_finite() {
            self.overlay.scale.clamp(0.75, 2.0)
        } else {
            1.0
        };
        self.overlay.bg_opacity = if self.overlay.bg_opacity.is_finite() {
            self.overlay.bg_opacity.clamp(0.0, 1.0)
        } else {
            0.86
        };
        self.overlay.font_family = self.overlay.font_family.trim().to_string();
        self.overlay.font_size_delta = if self.overlay.font_size_delta.is_finite() {
            self.overlay.font_size_delta.clamp(-3.0, 6.0)
        } else {
            0.0
        };
        self.overlay.offset_x = if self.overlay.offset_x.is_finite() {
            self.overlay.offset_x.clamp(0.0, 600.0)
        } else {
            16.0
        };
        self.overlay.offset_y = if self.overlay.offset_y.is_finite() {
            self.overlay.offset_y.clamp(0.0, 600.0)
        } else {
            16.0
        };
        self.overlay.corner_radius_px = if self.overlay.corner_radius_px.is_finite() {
            self.overlay.corner_radius_px.clamp(0.0, 14.0)
        } else {
            default_corner_radius()
        };
        self.overlay.monitor_name = self
            .overlay
            .monitor_name
            .take()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.game_detection.heuristic_enter_debounce_ms = self
            .game_detection
            .heuristic_enter_debounce_ms
            .clamp(1_000, 15_000);
        self.update.custom_proxy_url = self.update.custom_proxy_url.trim().to_string();
        self.reports.weather_city = self.reports.weather_city.trim().to_string();
        self.reports.weather_refresh_mins = self.reports.weather_refresh_mins.clamp(10, 180);
        self.alerts.cpu_temp_threshold_c = if self.alerts.cpu_temp_threshold_c.is_finite() {
            self.alerts.cpu_temp_threshold_c.clamp(50.0, 110.0)
        } else {
            88.0
        };
        self.alerts.gpu_temp_threshold_c = if self.alerts.gpu_temp_threshold_c.is_finite() {
            self.alerts.gpu_temp_threshold_c.clamp(50.0, 105.0)
        } else {
            85.0
        };
        self.alerts.low_fps_threshold = if self.alerts.low_fps_threshold.is_finite() {
            self.alerts.low_fps_threshold.clamp(0.0, 240.0)
        } else {
            30.0
        };
        self.alerts.cooldown_secs = self.alerts.cooldown_secs.clamp(10, 600);
        self.benchmark.hotkey_benchmark = self.benchmark.hotkey_benchmark.trim().to_string();
        self.benchmark.default_duration_secs = self.benchmark.default_duration_secs.clamp(0, 600);
        for profile in &mut self.per_game_profiles {
            profile.exe_name = profile.exe_name.trim().to_string();
            profile.bg_opacity = profile
                .bg_opacity
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(0.0, 1.0));
            profile.scale = profile
                .scale
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(0.75, 2.0));
        }
        self.per_game_profiles.retain(|p| !p.exe_name.is_empty());
    }

    /// Load TOML configuration from `path`. Missing files yield `AppConfig::default()`.
    pub fn load_from(path: &Path) -> Result<Self, ConfigError> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        let mut cfg: Self = toml::from_str(&raw)?;
        cfg.sanitize();
        Ok(cfg)
    }

    /// Atomically write TOML configuration to `path` via temp file + sync + rename.
    pub fn save_to(&self, path: &Path) -> Result<(), ConfigError> {
        let mut normalized = self.clone();
        normalized.sanitize();

        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }

        let content = toml::to_string_pretty(&normalized)?;
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config.toml");
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp_path = parent.join(format!(
            ".{file_name}.{}.{stamp}.{seq}.tmp",
            std::process::id()
        ));

        let write_result = (|| -> std::io::Result<()> {
            let mut file = File::create(&tmp_path)?;
            file.write_all(content.as_bytes())?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp_path, path)
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(ConfigError::Io(err));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn default_whitelist_has_50_plus_unique_entries_without_blacklist_conflict() {
        let cfg = GameDetectionConfig::default();
        assert!(
            cfg.whitelist_exes.len() >= 50,
            "expected >= 50 default games, got {}",
            cfg.whitelist_exes.len()
        );
        let mut seen = HashSet::new();
        for exe in &cfg.whitelist_exes {
            assert!(!exe.trim().is_empty(), "whitelist entry must not be empty");
            let key = exe.to_ascii_lowercase();
            assert!(
                seen.insert(key),
                "duplicate whitelist entry (case-insensitive): {exe}"
            );
            assert!(
                !cfg.blacklist_exes
                    .iter()
                    .any(|b| b.eq_ignore_ascii_case(exe)),
                "whitelist entry conflicts with blacklist: {exe}"
            );
        }

        let mut seen_blacklist = HashSet::new();
        for exe in &cfg.blacklist_exes {
            assert!(!exe.trim().is_empty(), "blacklist entry must not be empty");
            let key = exe.to_ascii_lowercase();
            assert!(
                seen_blacklist.insert(key),
                "duplicate blacklist entry (case-insensitive): {exe}"
            );
        }
    }
}
