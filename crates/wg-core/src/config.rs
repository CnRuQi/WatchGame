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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum OverlayPreset {
    #[default]
    CompactBar,
    VerticalCard,
    MultiCoreDetailed,
    MinimalFps,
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
}

impl Default for HudItemConfig {
    fn default() -> Self {
        Self {
            fps: true,
            fps_1_low: true,
            fps_01_low: false,
            frame_time: true,
            frame_time_graph: true,
            cpu_usage: true,
            cpu_pe_cores: false,
            cpu_clock: true,
            cpu_temp: true,
            cpu_power: true,
            gpu_usage: true,
            gpu_temp: true,
            gpu_clock: true,
            gpu_power: true,
            gpu_fan: false,
            vram: true,
            ram: true,
            network: false,
            disk_temp: false,
            session_time: true,
            mouse_hz: false,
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
            color_text: [241, 245, 249, 255],
            color_muted: [148, 163, 184, 255],
            color_accent: [56, 189, 248, 255],
            bg_color: [15, 23, 42, 220],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayConfig {
    pub enabled: bool,
    pub preview_mode: bool,
    pub locked: bool,
    pub preset: OverlayPreset,
    pub anchor: AnchorPosition,
    pub offset_x: f32,
    pub offset_y: f32,
    pub scale: f32,
    pub bg_opacity: f32,
    pub exclude_from_capture: bool,
    pub hotkey_toggle: String,
    pub hotkey_toggle_lock: String,
    pub hotkey_reset_lows: String,
    pub items: HudItemConfig,
    pub colors: ThresholdColors,
}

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
            bg_opacity: 0.78,
            exclude_from_capture: false,
            hotkey_toggle: "Ctrl+Shift+O".to_string(),
            hotkey_toggle_lock: "Ctrl+Shift+L".to_string(),
            hotkey_reset_lows: "Ctrl+Shift+R".to_string(),
            items: HudItemConfig::default(),
            colors: ThresholdColors::default(),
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameDetectionConfig {
    pub whitelist_exes: Vec<String>,
    pub custom_game_paths: Vec<String>,
    pub blacklist_exes: Vec<String>,
    pub virtual_adapter_keywords: Vec<String>,
    pub allow_heuristic_dxgi_fullscreen: bool,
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
            blacklist_exes: vec![
                "WatchGame.exe",
                "GamePPLite.exe",
                "scrshot.exe",
                "DeepSeek Harness.exe",
                "electron.exe",
                "Code.exe",
                "chrome.exe",
                "msedge.exe",
                "explorer.exe",
                "dwm.exe",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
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
            record_process_snapshots: false,
            db_path: None,
            theme_mode: ThemeMode::Auto,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AppConfig {
    pub general: GeneralConfig,
    pub overlay: OverlayConfig,
    pub game_detection: GameDetectionConfig,
    pub update: UpdateConfig,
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

    pub fn sanitize(&mut self) {
        self.general.sample_interval_ms = self.general.sample_interval_ms.clamp(250, 10_000);
        self.general.slow_sensor_interval_secs =
            self.general.slow_sensor_interval_secs.clamp(5, 300);
        self.overlay.scale = self.overlay.scale.clamp(0.5, 3.0);
        self.overlay.bg_opacity = self.overlay.bg_opacity.clamp(0.0, 1.0);
        self.update.custom_proxy_url = self.update.custom_proxy_url.trim().to_string();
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
    }
}
