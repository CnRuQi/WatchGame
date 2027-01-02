pub mod error;
pub mod export;
pub mod schema;
pub mod store;
pub mod writer;

pub use error::{Result, StorageError};
pub use export::{
    csv_escape, export_session_detail, render_csv, validate_export_output_path,
    validate_output_path_with_ext, write_file_atomic,
};
pub use schema::{
    configure_connection, init_schema, recover_orphan_sessions, BUSY_TIMEOUT_MS, SCHEMA_VERSION,
};
pub use store::{
    EndSessionUpdate, NewSession, PendingSample, PendingSnapshot, StorageDb, StorageDetailStats,
};
pub use writer::{
    FlushBackoff, StorageHandle, WriterDiagnostics, BATCH_FLUSH_INTERVAL, BATCH_RETRY_BASE,
    BATCH_RETRY_MAX, BATCH_SIZE_THRESHOLD, MAX_PENDING_SAMPLES, MAX_PENDING_SNAPSHOTS,
    WRITER_CHANNEL_CAPACITY,
};
pub use wg_core::model::{
    ExportFormat, ProcessSnapshotRow, RenderApi, SessionDetail, SessionEndReason, SessionSampleRow,
    SessionSummary, StorageStats,
};
