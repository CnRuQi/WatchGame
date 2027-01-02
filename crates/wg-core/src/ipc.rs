use std::io::{BufRead, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::{AppConfig, OverlayPreset};
use crate::model::{
    ActiveSessionInfo, BenchmarkStatus, CacheCleanupResult, CacheSummary, ExportFormat,
    MetricsSnapshot, ProcessEntry, SessionDetail, SessionSummary, StorageStats,
    UpdateStateSnapshot,
};

pub const IPC_PIPE_NAME: &str = r"\\.\pipe\WatchGame_IPC_v1";
pub const MAX_IPC_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

fn suffix_cell() -> &'static std::sync::OnceLock<String> {
    static SUFFIX: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    &SUFFIX
}

fn sanitize_suffix(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(24)
        .collect::<String>()
}

/// Explicitly initialize the instance suffix (used by `--instance-suffix` CLI flag on process start).
/// Must be called before any IPC/mutex name is computed; subsequent calls are no-ops once set.
pub fn init_instance_suffix(raw: &str) {
    let _ = suffix_cell().set(sanitize_suffix(raw));
}

/// Optional per-instance namespace suffix (`WATCHGAME_INSTANCE_SUFFIX` or `--instance-suffix`) used by
/// isolated development / screenshot / elevated-restart sessions to avoid colliding namespaces.
pub fn instance_suffix() -> String {
    suffix_cell()
        .get_or_init(|| {
            std::env::var("WATCHGAME_INSTANCE_SUFFIX")
                .map(|raw| sanitize_suffix(&raw))
                .unwrap_or_default()
        })
        .clone()
}

/// Effective named-pipe path for this process (defaults to [`IPC_PIPE_NAME`]).
pub fn ipc_pipe_name() -> String {
    format!("{IPC_PIPE_NAME}{}", instance_suffix())
}

#[derive(Debug, Error)]
pub enum IpcError {
    #[error("ipc io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("ipc json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("ipc message is empty")]
    EmptyMessage,
    #[error("ipc message exceeds max size ({0} bytes)")]
    MessageTooLarge(usize),
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum IpcRequest {
    Ping,
    ShowUi,
    Shutdown,
    GetSnapshot,
    GetConfig,
    UpdateConfig(AppConfig),
    SetOverlayPreview(bool),
    SetOverlayVisible(bool),
    SetOverlayLocked(bool),
    ResetFpsLows,
    SetProcessScanActive(bool),
    SetStatsPolling(bool),
    GetTopProcesses,
    ListSessions {
        limit: usize,
    },
    GetSessionDetail {
        session_id: i64,
    },
    DeleteSession {
        session_id: i64,
    },
    ExportSession {
        session_id: i64,
        format: ExportFormat,
        output_path: String,
    },
    StartMockSession {
        exe_name: String,
    },
    StopMockSession,
    GetStorageStats,
    RequestElevateRestart,
    CheckForUpdates,
    GetUpdateState,
    DownloadUpdate,
    CancelUpdateDownload,
    ApplyDownloadedUpdate,
    PinTargetProcess {
        pid: u32,
        exe_name: String,
        exe_path: Option<String>,
    },
    UnpinTargetProcess,
    GetCacheSummary,
    CleanupCache {
        clear_logs: bool,
        vacuum_db: bool,
        clear_history: bool,
        prune_keep_latest: Option<u32>,
    },
    StartBenchmark {
        duration_secs: Option<u32>,
    },
    StopBenchmark,
    SetOverlayPreset(OverlayPreset),
    ExportDiagnostics {
        output_path: String,
    },
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum IpcResponse {
    Pong {
        pid: u32,
        is_elevated: bool,
        uptime_secs: u64,
    },
    Ack,
    Snapshot(MetricsSnapshot),
    /// Authoritative runtime overlay preview flag (`preview_mode` is `#[serde(skip)]` on `AppConfig`,
    /// so returning `Config` alone cannot carry it across IPC).
    OverlayPreviewState {
        enabled: bool,
    },
    Config(AppConfig),
    TopProcesses(Vec<ProcessEntry>),
    Sessions(Vec<SessionSummary>),
    SessionDetail(SessionDetail),
    Exported {
        output_path: String,
        byte_count: u64,
    },
    SessionStarted(ActiveSessionInfo),
    StorageStats(StorageStats),
    CacheSummary(CacheSummary),
    CacheCleanup(CacheCleanupResult),
    UpdateState(UpdateStateSnapshot),
    Benchmark(BenchmarkStatus),
    DiagnosticsExported {
        path: String,
        bytes: u64,
    },
    Error(String),
}

/// Encode a single NDJSON line ending with `\n`.
pub fn encode_line<T: Serialize>(msg: &T) -> Result<String, IpcError> {
    let mut line = serde_json::to_string(msg)?;
    if line.len() + 1 > MAX_IPC_MESSAGE_BYTES {
        return Err(IpcError::MessageTooLarge(line.len() + 1));
    }
    line.push('\n');
    Ok(line)
}

/// Decode a single NDJSON line.
pub fn decode_line<T: DeserializeOwned>(line: &str) -> Result<T, IpcError> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err(IpcError::EmptyMessage);
    }
    if trimmed.len() > MAX_IPC_MESSAGE_BYTES {
        return Err(IpcError::MessageTooLarge(trimmed.len()));
    }
    Ok(serde_json::from_str(trimmed)?)
}

/// Read one NDJSON message from a buffered reader. Returns `Ok(None)` on clean EOF.
pub fn read_message<R: BufRead, T: DeserializeOwned>(reader: &mut R) -> Result<Option<T>, IpcError> {
    let mut bytes: Vec<u8> = Vec::with_capacity(512);
    loop {
        let (take, hit_nl, eof) = {
            let avail = reader.fill_buf()?;
            if avail.is_empty() {
                (0usize, false, true)
            } else if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
                (pos + 1, true, false)
            } else {
                (avail.len(), false, false)
            }
        };
        if eof {
            break;
        }
        if bytes.len() + take > MAX_IPC_MESSAGE_BYTES {
            return Err(IpcError::MessageTooLarge(bytes.len() + take));
        }
        {
            let avail = reader.fill_buf()?;
            bytes.extend_from_slice(&avail[..take]);
        }
        reader.consume(take);
        if hit_nl {
            break;
        }
    }
    if bytes.is_empty() {
        return Ok(None);
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|e| IpcError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))?;
    decode_line(text).map(Some)
}

/// Write one NDJSON message and flush the writer.
pub fn write_message<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> Result<(), IpcError> {
    let line = encode_line(msg)?;
    writer.write_all(line.as_bytes())?;
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod bounded_read_tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn read_message_bounds_allocation_on_unterminated_stream() {
        let oversize = MAX_IPC_MESSAGE_BYTES + 65_536;
        let mut raw = Vec::with_capacity(oversize);
        raw.extend(std::iter::repeat_n(b'a', oversize)); // no newline at all
        let mut cursor = Cursor::new(raw);
        let err = read_message::<_, serde_json::Value>(&mut cursor).expect_err("oversized line must fail");
        assert!(matches!(err, IpcError::MessageTooLarge(_)));
        // Cursor position proves read_line stopped near MAX_IPC_MESSAGE_BYTES, not at EOF.
        assert!((cursor.position() as usize) <= MAX_IPC_MESSAGE_BYTES + 1);
    }
}
