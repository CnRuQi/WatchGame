use std::fs;
use std::path::{Path, PathBuf};

use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::EnvFilter;

use crate::config::{candidate_data_dirs, AppConfig};

/// Keeps the background log writer alive. Hold this in `main()` until shutdown.
pub struct LogGuard {
    _worker: Option<WorkerGuard>,
}

/// Default log directory under the resolved writable WatchGame data directory (`logs`).
pub fn default_log_dir() -> PathBuf {
    AppConfig::default_data_dir().join("logs")
}

/// Ordered candidate log directories: resolved `default_log_dir()` followed by all standard
/// candidate data directories' `logs` subdirectories (deduplicated).
pub fn candidate_log_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::with_capacity(4);
    let mut push_unique = |path: PathBuf| {
        if !path.as_os_str().is_empty() && !dirs.iter().any(|d| d == &path) {
            dirs.push(path);
        }
    };
    push_unique(default_log_dir());
    for data_dir in candidate_data_dirs() {
        push_unique(data_dir.join("logs"));
    }
    dirs
}

fn sanitize_component(component: &str) -> String {
    let cleaned: String = component
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "app".to_string()
    } else {
        cleaned
    }
}

/// Build a daily rolling file appender without panicking on unwritable or invalid paths.
pub fn try_build_rolling_appender(log_dir: &Path, prefix: &str) -> Result<RollingFileAppender, String> {
    fs::create_dir_all(log_dir).map_err(|err| format!("create_dir_all failed: {err}"))?;
    RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix(prefix)
        .build(log_dir)
        .map_err(|err| format!("rolling appender build failed: {err}"))
}

/// Try each candidate log directory in order and return the first successfully created appender.
pub fn try_build_rolling_appender_with_fallback(
    candidates: &[PathBuf],
    prefix: &str,
) -> Option<(RollingFileAppender, PathBuf)> {
    for dir in candidates {
        if let Ok(appender) = try_build_rolling_appender(dir, prefix) {
            return Some((appender, dir.clone()));
        }
    }
    None
}

/// Initialize daily rolling file logging under the first writable WatchGame log directory.
///
/// Defaults to `INFO` (overridable via `RUST_LOG`). Falls back across
/// `%LOCALAPPDATA%\WatchGame\logs`, `%USERPROFILE%\AppData\LocalLow\WatchGame\logs`, and
/// `%TEMP%\WatchGame\logs`, and finally to `tracing_subscriber::fmt()` without ever panicking.
pub fn init_logging(component: &str) -> LogGuard {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let prefix = format!("watchgame-{}.log", sanitize_component(component));
    let candidates = candidate_log_dirs();

    if let Some((file_appender, _chosen_dir)) =
        try_build_rolling_appender_with_fallback(&candidates, &prefix)
    {
        let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);
        let installed = tracing_subscriber::fmt()
            .with_writer(non_blocking)
            .with_env_filter(filter)
            .with_ansi(false)
            .with_target(true)
            .try_init()
            .is_ok();
        return LogGuard {
            _worker: if installed { Some(guard) } else { None },
        };
    }

    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .try_init();
    LogGuard { _worker: None }
}
