use std::io::{BufRead, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::AppConfig;
use crate::model::{
    ActiveSessionInfo, CacheCleanupResult, CacheSummary, ExportFormat, MetricsSnapshot,
    ProcessEntry, SessionDetail, SessionSummary, StorageStats, UpdateStateSnapshot,
};

pub const IPC_PIPE_NAME: &str = r"\\.\pipe\WatchGame_IPC_v1";
pub const MAX_IPC_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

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
    let mut buf = String::new();
    let n = reader.read_line(&mut buf)?;
    if n == 0 {
        return Ok(None);
    }
    if buf.len() > MAX_IPC_MESSAGE_BYTES {
        return Err(IpcError::MessageTooLarge(buf.len()));
    }
    decode_line(&buf).map(Some)
}

/// Write one NDJSON message and flush the writer.
pub fn write_message<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> Result<(), IpcError> {
    let line = encode_line(msg)?;
    writer.write_all(line.as_bytes())?;
    writer.flush()?;
    Ok(())
}
