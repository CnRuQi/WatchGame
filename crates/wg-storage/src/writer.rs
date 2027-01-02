use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, RecvTimeoutError, Sender};
use tracing::{error, warn};
use wg_core::model::{
    ExportFormat, RenderApi, SessionDetail, SessionEndReason, SessionSampleRow, SessionSummary,
    StorageStats,
};

use crate::error::{Result, StorageError};
use crate::store::{
    EndSessionUpdate, NewSession, PendingSample, PendingSnapshot, StorageDb, StorageDetailStats,
};

/// Flush buffered rows when either sample count or snapshot count reaches this threshold.
pub const BATCH_SIZE_THRESHOLD: usize = 100;
/// Flush buffered rows at least once per this interval even when below `BATCH_SIZE_THRESHOLD`.
pub const BATCH_FLUSH_INTERVAL: Duration = Duration::from_secs(5);
/// Base backoff duration after a failed flush attempt.
pub const BATCH_RETRY_BASE: Duration = Duration::from_secs(1);
/// Maximum exponential backoff duration while flushes continue failing.
pub const BATCH_RETRY_MAX: Duration = Duration::from_secs(30);
/// Hard cap on buffered samples while writes are failing (oldest rows are evicted).
pub const MAX_PENDING_SAMPLES: usize = 65_536;
/// Hard cap on buffered process snapshots while writes are failing (oldest rows are evicted).
pub const MAX_PENDING_SNAPSHOTS: usize = 8_192;
/// Bounded channel capacity preventing unbounded memory growth during stalls.
pub const WRITER_CHANNEL_CAPACITY: usize = 16_384;

/// Runtime counters for writer flush health and backoff diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WriterDiagnostics {
    pub flush_attempts: u64,
    pub flush_failures: u64,
    pub dropped_samples: u64,
    pub dropped_snapshots: u64,
}

/// Exponential backoff controller preventing busy-loop retries after SQLite write failures.
#[derive(Debug, Clone)]
pub struct FlushBackoff {
    consecutive_failures: u32,
    next_retry_at: Option<Instant>,
    base: Duration,
    max: Duration,
}

impl Default for FlushBackoff {
    fn default() -> Self {
        Self::new(BATCH_RETRY_BASE, BATCH_RETRY_MAX)
    }
}

impl FlushBackoff {
    pub fn new(base: Duration, max: Duration) -> Self {
        Self {
            consecutive_failures: 0,
            next_retry_at: None,
            base,
            max: max.max(base),
        }
    }

    pub fn record_success(&mut self) {
        self.consecutive_failures = 0;
        self.next_retry_at = None;
    }

    pub fn record_failure(&mut self, now: Instant) -> Duration {
        let shift = self.consecutive_failures.min(16);
        let factor = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
        let delay = self.base.saturating_mul(factor).min(self.max);
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        self.next_retry_at = Some(now + delay);
        delay
    }

    pub fn can_auto_flush(&self, now: Instant) -> bool {
        self.next_retry_at.is_none_or(|deadline| now >= deadline)
    }

    pub fn next_wait(&self, now: Instant, last_flush: Instant, flush_interval: Duration) -> Duration {
        if let Some(deadline) = self.next_retry_at {
            deadline.saturating_duration_since(now)
        } else {
            flush_interval.saturating_sub(now.saturating_duration_since(last_flush))
        }
    }

    pub fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }
}

#[derive(Default)]
struct SharedWriterCounters {
    flush_attempts: AtomicU64,
    flush_failures: AtomicU64,
    dropped_samples: AtomicU64,
    dropped_snapshots: AtomicU64,
}

impl SharedWriterCounters {
    fn snapshot(&self) -> WriterDiagnostics {
        WriterDiagnostics {
            flush_attempts: self.flush_attempts.load(Ordering::Relaxed),
            flush_failures: self.flush_failures.load(Ordering::Relaxed),
            dropped_samples: self.dropped_samples.load(Ordering::Relaxed),
            dropped_snapshots: self.dropped_snapshots.load(Ordering::Relaxed),
        }
    }
}

type ReplyTx<T> = Sender<Result<T>>;

enum WriteCmd {
    StartSession {
        session: NewSession,
        reply: ReplyTx<i64>,
    },
    PushSample(PendingSample),
    PushProcessSnapshot(PendingSnapshot),
    Flush {
        reply: ReplyTx<()>,
    },
    EndSession {
        update: EndSessionUpdate,
        reply: ReplyTx<()>,
    },
    MarkSessionBenchmark {
        session_id: i64,
        is_benchmark: bool,
        reply: ReplyTx<()>,
    },
    ListSessions {
        limit: usize,
        reply: ReplyTx<Vec<SessionSummary>>,
    },
    GetSessionDetail {
        session_id: i64,
        reply: ReplyTx<Option<SessionDetail>>,
    },
    DeleteSession {
        session_id: i64,
        reply: ReplyTx<bool>,
    },
    PruneOldSessions {
        keep_latest: u32,
        reply: ReplyTx<u64>,
    },
    DeleteAllSessions {
        reply: ReplyTx<u64>,
    },
    VacuumAndCheckpoint {
        reply: ReplyTx<()>,
    },
    ExportSession {
        session_id: i64,
        format: ExportFormat,
        output_path: PathBuf,
        reply: ReplyTx<usize>,
    },
    StorageStats {
        reply: ReplyTx<StorageDetailStats>,
    },
    ProcessSnapshotCount {
        session_id: i64,
        reply: ReplyTx<u64>,
    },
    CheckpointWal {
        reply: ReplyTx<()>,
    },
    Shutdown,
}

struct StorageInner {
    db_path: PathBuf,
    recovered_orphans: u64,
    counters: Arc<SharedWriterCounters>,
    tx: Mutex<Option<Sender<WriteCmd>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl StorageInner {
    fn sender(&self) -> Result<Sender<WriteCmd>> {
        let guard = self.tx.lock().unwrap_or_else(|e| e.into_inner());
        guard.clone().ok_or(StorageError::ChannelClosed)
    }

    fn shutdown_inner(&self) {
        let tx = {
            let mut guard = self.tx.lock().unwrap_or_else(|e| e.into_inner());
            guard.take()
        };
        if let Some(sender) = tx {
            let _ = sender.send(WriteCmd::Shutdown);
        }
        let handle = {
            let mut guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
            guard.take()
        };
        if let Some(join) = handle {
            if join.join().is_err() {
                warn!("storage writer thread panicked during shutdown");
            }
        }
    }
}

impl Drop for StorageInner {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

/// Cloneable handle to the dedicated single-writer SQLite thread.
///
/// The background thread exclusively owns the `rusqlite::Connection`, batches sample
/// and snapshot writes (flushing every 100 items or 5 seconds), and automatically flushes
/// pending data before every read/export/end command for strong consistency.
#[derive(Clone)]
pub struct StorageHandle {
    inner: Arc<StorageInner>,
}

impl StorageHandle {
    /// Open (or create) the database at `path`, run crash recovery, and spawn the writer thread.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let db = StorageDb::open(path)?;
        Self::spawn_with_db(db)
    }

    /// Alias of `open` for explicit path construction (e.g., CLI `--selftest storage` and tests).
    pub fn open_with_path(path: impl AsRef<Path>) -> Result<Self> {
        Self::open(path)
    }

    /// Open an isolated in-memory database backed by the dedicated writer thread.
    pub fn open_in_memory() -> Result<Self> {
        let db = StorageDb::open_in_memory()?;
        Self::spawn_with_db(db)
    }

    fn spawn_with_db(db: StorageDb) -> Result<Self> {
        let db_path = db.db_path().to_path_buf();
        let recovered_orphans = db.recovered_orphan_count();
        let counters = Arc::new(SharedWriterCounters::default());
        let worker_counters = Arc::clone(&counters);
        let (tx, rx) = bounded::<WriteCmd>(WRITER_CHANNEL_CAPACITY);

        let worker = thread::Builder::new()
            .name("wg-storage-writer".to_string())
            .spawn(move || writer_loop(db, rx, worker_counters))?;

        Ok(Self {
            inner: Arc::new(StorageInner {
                db_path,
                recovered_orphans,
                counters,
                tx: Mutex::new(Some(tx)),
                worker: Mutex::new(Some(worker)),
            }),
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.inner.db_path
    }

    pub fn recovered_orphan_count(&self) -> u64 {
        self.inner.recovered_orphans
    }

    pub fn writer_diagnostics(&self) -> WriterDiagnostics {
        self.inner.counters.snapshot()
    }

    fn request<T>(&self, build: impl FnOnce(ReplyTx<T>) -> WriteCmd) -> Result<T> {
        let tx = self.inner.sender()?;
        let (reply_tx, reply_rx) = bounded(1);
        tx.send(build(reply_tx))
            .map_err(|_| StorageError::ChannelClosed)?;
        reply_rx.recv().map_err(|_| StorageError::WorkerTerminated)?
    }

    /// Create a new active session row and wait synchronously for its `session_id`.
    #[allow(clippy::too_many_arguments)]
    pub fn start_session(
        &self,
        exe_name: impl Into<String>,
        exe_path: Option<String>,
        pid: Option<u32>,
        start_time_unix: i64,
        render_api: RenderApi,
        is_mock: bool,
    ) -> Result<i64> {
        let session = NewSession {
            exe_name: exe_name.into(),
            exe_path,
            pid,
            start_time_unix,
            render_api,
            is_mock,
        };
        self.request(|reply| WriteCmd::StartSession { session, reply })
    }

    /// Enqueue a sample for batched transactional insertion.
    ///
    /// Uses a bounded channel (`16_384`) so bursts never drop silently while capping memory.
    pub fn push_sample(&self, session_id: i64, sample: SessionSampleRow) -> Result<()> {
        self.push_sample_with_pe(session_id, sample, None, None)
    }

    /// Enqueue a sample along with optional hybrid P-core / E-core load percentages.
    pub fn push_sample_with_pe(
        &self,
        session_id: i64,
        sample: SessionSampleRow,
        cpu_p_load: Option<f32>,
        cpu_e_load: Option<f32>,
    ) -> Result<()> {
        let tx = self.inner.sender()?;
        tx.send(WriteCmd::PushSample(PendingSample {
            session_id,
            sample,
            cpu_p_load,
            cpu_e_load,
        }))
        .map_err(|_| StorageError::ChannelClosed)
    }

    /// Non-blocking sample enqueue that returns `StorageError::QueueFull` under backpressure.
    pub fn try_push_sample(&self, session_id: i64, sample: SessionSampleRow) -> Result<()> {
        let tx = self.inner.sender()?;
        match tx.try_send(WriteCmd::PushSample(PendingSample {
            session_id,
            sample,
            cpu_p_load: None,
            cpu_e_load: None,
        })) {
            Ok(()) => Ok(()),
            Err(crossbeam_channel::TrySendError::Full(_)) => Err(StorageError::QueueFull),
            Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                Err(StorageError::ChannelClosed)
            }
        }
    }

    /// Enqueue a process snapshot JSON payload for batched insertion.
    pub fn push_process_snapshot(
        &self,
        session_id: i64,
        t_offset_ms: i64,
        top_json: impl Into<String>,
    ) -> Result<()> {
        let tx = self.inner.sender()?;
        tx.send(WriteCmd::PushProcessSnapshot(PendingSnapshot {
            session_id,
            t_offset_ms,
            top_json: top_json.into(),
        }))
        .map_err(|_| StorageError::ChannelClosed)
    }

    /// Force all buffered samples and process snapshots to commit immediately.
    pub fn flush(&self) -> Result<()> {
        self.request(|reply| WriteCmd::Flush { reply })
    }

    /// Flush buffered rows and finalize the session summary in the same SQLite transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn end_session(
        &self,
        session_id: i64,
        end_time_unix: i64,
        gametime_s: i64,
        avg_fps: Option<f32>,
        low1_fps: Option<f32>,
        low01_fps: Option<f32>,
        end_reason: SessionEndReason,
    ) -> Result<()> {
        let update = EndSessionUpdate {
            session_id,
            end_time_unix,
            gametime_s,
            avg_fps,
            low1_fps,
            low01_fps,
            end_reason,
        };
        self.request(|reply| WriteCmd::EndSession { update, reply })
    }

    /// Flush pending buffers and mark or clear the benchmark flag on an existing session row.
    pub fn mark_session_benchmark(&self, session_id: i64, is_benchmark: bool) -> Result<()> {
        self.request(|reply| WriteCmd::MarkSessionBenchmark {
            session_id,
            is_benchmark,
            reply,
        })
    }

    /// Flush pending buffers and list recent sessions ordered by `start_time DESC`.
    pub fn list_sessions(&self, limit: usize) -> Result<Vec<SessionSummary>> {
        self.request(|reply| WriteCmd::ListSessions { limit, reply })
    }

    /// Flush pending buffers and return full session detail (summary + samples + snapshots).
    pub fn get_session_detail(&self, session_id: i64) -> Result<Option<SessionDetail>> {
        self.request(|reply| WriteCmd::GetSessionDetail { session_id, reply })
    }

    /// Flush pending buffers, delete the session, and cascade-delete child rows.
    pub fn delete_session(&self, session_id: i64) -> Result<bool> {
        self.request(|reply| WriteCmd::DeleteSession { session_id, reply })
    }

    /// Flush pending buffers and prune older **ended** sessions, keeping `keep_latest` newest ones.
    /// Passing `0` is a no-op and returns `Ok(0)`.
    pub fn prune_old_sessions(&self, keep_latest: u32) -> Result<u64> {
        self.request(|reply| WriteCmd::PruneOldSessions { keep_latest, reply })
    }

    /// Flush pending buffers and delete all **ended** sessions and their child rows.
    pub fn delete_all_sessions(&self) -> Result<u64> {
        self.request(|reply| WriteCmd::DeleteAllSessions { reply })
    }

    /// Flush pending buffers, checkpoint WAL (`TRUNCATE`), and run `VACUUM`.
    pub fn vacuum_and_checkpoint(&self) -> Result<()> {
        self.request(|reply| WriteCmd::VacuumAndCheckpoint { reply })
    }

    /// Flush pending buffers and atomically export a session to CSV or JSON.
    pub fn export_session(
        &self,
        session_id: i64,
        format: ExportFormat,
        output_path: &Path,
    ) -> Result<usize> {
        self.request(|reply| WriteCmd::ExportSession {
            session_id,
            format,
            output_path: output_path.to_path_buf(),
            reply,
        })
    }

    /// Flush pending buffers and return `wg_core::model::StorageStats` (`db + wal` bytes).
    pub fn storage_stats(&self) -> Result<StorageStats> {
        Ok(self.detailed_stats()?.stats)
    }

    /// Flush pending buffers and return extended stats including WAL split and orphan recovery count.
    pub fn detailed_stats(&self) -> Result<StorageDetailStats> {
        self.request(|reply| WriteCmd::StorageStats { reply })
    }

    /// Flush pending buffers and return the number of stored `process_snapshots` rows for a session.
    pub fn process_snapshot_count(&self, session_id: i64) -> Result<u64> {
        self.request(|reply| WriteCmd::ProcessSnapshotCount { session_id, reply })
    }

    /// Flush pending buffers and run `PRAGMA wal_checkpoint(TRUNCATE)`.
    pub fn checkpoint_wal(&self) -> Result<()> {
        self.request(|reply| WriteCmd::CheckpointWal { reply })
    }

    /// Flush all buffered data and gracefully stop and join the writer thread.
    pub fn shutdown(&self) {
        self.inner.shutdown_inner();
    }
}

fn push_bounded<T>(buf: &mut Vec<T>, item: T, cap: usize, dropped: &AtomicU64, kind: &str) {
    if buf.len() >= cap {
        let evict = buf.len() - cap + 1;
        buf.drain(..evict);
        let total_dropped = dropped.fetch_add(evict as u64, Ordering::Relaxed) + evict as u64;
        if total_dropped == evict as u64 || total_dropped.is_multiple_of(1000) {
            warn!(
                kind,
                evicted = evict,
                total_dropped,
                cap,
                "evicted oldest buffered items while storage writes are failing"
            );
        }
    }
    buf.push(item);
}

#[allow(clippy::too_many_arguments)]
fn flush_buffers(
    db: &mut StorageDb,
    samples: &mut Vec<PendingSample>,
    snapshots: &mut Vec<PendingSnapshot>,
    end_update: Option<&EndSessionUpdate>,
    last_flush: &mut Instant,
    backoff: &mut FlushBackoff,
    counters: &SharedWriterCounters,
) -> Result<()> {
    let now = Instant::now();
    counters.flush_attempts.fetch_add(1, Ordering::Relaxed);
    let res = db.flush_batch(samples, snapshots, end_update);
    match &res {
        Ok(()) => {
            samples.clear();
            snapshots.clear();
            *last_flush = now;
            backoff.record_success();
        }
        Err(StorageError::SessionNotFound(_)) => {
            // The end_update target was missing; attempt to persist buffered rows separately
            // and only clear them if that write succeeds so IO errors never drop data silently.
            if !samples.is_empty() || !snapshots.is_empty() {
                counters.flush_attempts.fetch_add(1, Ordering::Relaxed);
                match db.flush_batch(samples, snapshots, None) {
                    Ok(()) => {
                        samples.clear();
                        snapshots.clear();
                        *last_flush = now;
                        backoff.record_success();
                    }
                    Err(retry_err) => {
                        counters.flush_failures.fetch_add(1, Ordering::Relaxed);
                        let delay = backoff.record_failure(now);
                        *last_flush = now;
                        error!(
                            error = %retry_err,
                            retry_in_ms = delay.as_millis() as u64,
                            pending_samples = samples.len(),
                            pending_snapshots = snapshots.len(),
                            "buffer flush failed while handling missing end_session target"
                        );
                    }
                }
            }
        }
        Err(err) => {
            counters.flush_failures.fetch_add(1, Ordering::Relaxed);
            let delay = backoff.record_failure(now);
            *last_flush = now;
            error!(
                error = %err,
                retry_in_ms = delay.as_millis() as u64,
                pending_samples = samples.len(),
                pending_snapshots = snapshots.len(),
                "batch flush failed; backing off"
            );
        }
    }
    res
}

fn writer_loop(
    mut db: StorageDb,
    rx: crossbeam_channel::Receiver<WriteCmd>,
    counters: Arc<SharedWriterCounters>,
) {
    let mut pending_samples: Vec<PendingSample> = Vec::with_capacity(BATCH_SIZE_THRESHOLD);
    let mut pending_snapshots: Vec<PendingSnapshot> = Vec::with_capacity(BATCH_SIZE_THRESHOLD);
    let mut last_flush = Instant::now();
    let mut backoff = FlushBackoff::default();

    loop {
        let now = Instant::now();
        let has_pending = !pending_samples.is_empty() || !pending_snapshots.is_empty();
        let timeout = if has_pending {
            backoff.next_wait(now, last_flush, BATCH_FLUSH_INTERVAL)
        } else {
            BATCH_FLUSH_INTERVAL
        };

        let cmd = match rx.recv_timeout(timeout) {
            Ok(cmd) => cmd,
            Err(RecvTimeoutError::Timeout) => {
                if !pending_samples.is_empty() || !pending_snapshots.is_empty() {
                    let _ = flush_buffers(
                        &mut db,
                        &mut pending_samples,
                        &mut pending_snapshots,
                        None,
                        &mut last_flush,
                        &mut backoff,
                        &counters,
                    );
                } else {
                    last_flush = Instant::now();
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => {
                if !pending_samples.is_empty() || !pending_snapshots.is_empty() {
                    let _ = flush_buffers(
                        &mut db,
                        &mut pending_samples,
                        &mut pending_snapshots,
                        None,
                        &mut last_flush,
                        &mut backoff,
                        &counters,
                    );
                }
                break;
            }
        };

        match cmd {
            WriteCmd::StartSession { session, reply } => {
                let _ = reply.send(db.start_session(&session));
            }
            WriteCmd::PushSample(sample) => {
                push_bounded(
                    &mut pending_samples,
                    sample,
                    MAX_PENDING_SAMPLES,
                    &counters.dropped_samples,
                    "sample",
                );
                if pending_samples.len() >= BATCH_SIZE_THRESHOLD
                    && backoff.can_auto_flush(Instant::now())
                {
                    let _ = flush_buffers(
                        &mut db,
                        &mut pending_samples,
                        &mut pending_snapshots,
                        None,
                        &mut last_flush,
                        &mut backoff,
                        &counters,
                    );
                }
            }
            WriteCmd::PushProcessSnapshot(snap) => {
                push_bounded(
                    &mut pending_snapshots,
                    snap,
                    MAX_PENDING_SNAPSHOTS,
                    &counters.dropped_snapshots,
                    "process_snapshot",
                );
                if pending_snapshots.len() >= BATCH_SIZE_THRESHOLD
                    && backoff.can_auto_flush(Instant::now())
                {
                    let _ = flush_buffers(
                        &mut db,
                        &mut pending_samples,
                        &mut pending_snapshots,
                        None,
                        &mut last_flush,
                        &mut backoff,
                        &counters,
                    );
                }
            }
            WriteCmd::Flush { reply } => {
                let res = flush_buffers(
                    &mut db,
                    &mut pending_samples,
                    &mut pending_snapshots,
                    None,
                    &mut last_flush,
                    &mut backoff,
                    &counters,
                );
                let _ = reply.send(res);
            }
            WriteCmd::EndSession { update, reply } => {
                let res = flush_buffers(
                    &mut db,
                    &mut pending_samples,
                    &mut pending_snapshots,
                    Some(&update),
                    &mut last_flush,
                    &mut backoff,
                    &counters,
                );
                let _ = reply.send(res);
            }
            WriteCmd::MarkSessionBenchmark {
                session_id,
                is_benchmark,
                reply,
            } => {
                let res = flush_buffers(
                    &mut db,
                    &mut pending_samples,
                    &mut pending_snapshots,
                    None,
                    &mut last_flush,
                    &mut backoff,
                    &counters,
                )
                .and_then(|()| db.mark_session_benchmark(session_id, is_benchmark));
                let _ = reply.send(res);
            }
            WriteCmd::ListSessions { limit, reply } => {
                let res = flush_buffers(
                    &mut db,
                    &mut pending_samples,
                    &mut pending_snapshots,
                    None,
                    &mut last_flush,
                    &mut backoff,
                    &counters,
                )
                .and_then(|()| db.list_sessions(limit));
                let _ = reply.send(res);
            }
            WriteCmd::GetSessionDetail { session_id, reply } => {
                let res = flush_buffers(
                    &mut db,
                    &mut pending_samples,
                    &mut pending_snapshots,
                    None,
                    &mut last_flush,
                    &mut backoff,
                    &counters,
                )
                .and_then(|()| db.get_session_detail(session_id));
                let _ = reply.send(res);
            }
            WriteCmd::DeleteSession { session_id, reply } => {
                let res = flush_buffers(
                    &mut db,
                    &mut pending_samples,
                    &mut pending_snapshots,
                    None,
                    &mut last_flush,
                    &mut backoff,
                    &counters,
                )
                .and_then(|()| db.delete_session(session_id));
                let _ = reply.send(res);
            }
            WriteCmd::PruneOldSessions { keep_latest, reply } => {
                let res = flush_buffers(
                    &mut db,
                    &mut pending_samples,
                    &mut pending_snapshots,
                    None,
                    &mut last_flush,
                    &mut backoff,
                    &counters,
                )
                .and_then(|()| db.prune_old_sessions(keep_latest));
                let _ = reply.send(res);
            }
            WriteCmd::DeleteAllSessions { reply } => {
                let res = flush_buffers(
                    &mut db,
                    &mut pending_samples,
                    &mut pending_snapshots,
                    None,
                    &mut last_flush,
                    &mut backoff,
                    &counters,
                )
                .and_then(|()| db.delete_all_sessions());
                let _ = reply.send(res);
            }
            WriteCmd::VacuumAndCheckpoint { reply } => {
                let res = flush_buffers(
                    &mut db,
                    &mut pending_samples,
                    &mut pending_snapshots,
                    None,
                    &mut last_flush,
                    &mut backoff,
                    &counters,
                )
                .and_then(|()| db.vacuum_and_checkpoint());
                let _ = reply.send(res);
            }
            WriteCmd::ExportSession {
                session_id,
                format,
                output_path,
                reply,
            } => {
                let res = flush_buffers(
                    &mut db,
                    &mut pending_samples,
                    &mut pending_snapshots,
                    None,
                    &mut last_flush,
                    &mut backoff,
                    &counters,
                )
                .and_then(|()| db.export_session(session_id, format, &output_path));
                let _ = reply.send(res);
            }
            WriteCmd::StorageStats { reply } => {
                let res = flush_buffers(
                    &mut db,
                    &mut pending_samples,
                    &mut pending_snapshots,
                    None,
                    &mut last_flush,
                    &mut backoff,
                    &counters,
                )
                .and_then(|()| db.detailed_stats());
                let _ = reply.send(res);
            }
            WriteCmd::ProcessSnapshotCount { session_id, reply } => {
                let res = flush_buffers(
                    &mut db,
                    &mut pending_samples,
                    &mut pending_snapshots,
                    None,
                    &mut last_flush,
                    &mut backoff,
                    &counters,
                )
                .and_then(|()| db.process_snapshot_count_for_session(session_id));
                let _ = reply.send(res);
            }
            WriteCmd::CheckpointWal { reply } => {
                let res = flush_buffers(
                    &mut db,
                    &mut pending_samples,
                    &mut pending_snapshots,
                    None,
                    &mut last_flush,
                    &mut backoff,
                    &counters,
                )
                .and_then(|()| db.checkpoint_wal());
                let _ = reply.send(res);
            }
            WriteCmd::Shutdown => {
                // Drain any messages queued before shutdown so no accepted push is lost.
                while let Ok(pending) = rx.try_recv() {
                    match pending {
                        WriteCmd::PushSample(s) => {
                            push_bounded(
                                &mut pending_samples,
                                s,
                                MAX_PENDING_SAMPLES,
                                &counters.dropped_samples,
                                "sample",
                            );
                        }
                        WriteCmd::PushProcessSnapshot(p) => {
                            push_bounded(
                                &mut pending_snapshots,
                                p,
                                MAX_PENDING_SNAPSHOTS,
                                &counters.dropped_snapshots,
                                "process_snapshot",
                            );
                        }
                        WriteCmd::Flush { reply } => {
                            let res = flush_buffers(
                                &mut db,
                                &mut pending_samples,
                                &mut pending_snapshots,
                                None,
                                &mut last_flush,
                                &mut backoff,
                                &counters,
                            );
                            let _ = reply.send(res);
                        }
                        WriteCmd::EndSession { update, reply } => {
                            let res = flush_buffers(
                                &mut db,
                                &mut pending_samples,
                                &mut pending_snapshots,
                                Some(&update),
                                &mut last_flush,
                                &mut backoff,
                                &counters,
                            );
                            let _ = reply.send(res);
                        }
                        WriteCmd::Shutdown => {}
                        WriteCmd::ListSessions { reply, .. } => {
                            let _ = reply.send(Err(StorageError::ChannelClosed));
                        }
                        WriteCmd::GetSessionDetail { reply, .. } => {
                            let _ = reply.send(Err(StorageError::ChannelClosed));
                        }
                        WriteCmd::DeleteSession { reply, .. } => {
                            let _ = reply.send(Err(StorageError::ChannelClosed));
                        }
                        WriteCmd::PruneOldSessions { reply, .. } => {
                            let _ = reply.send(Err(StorageError::ChannelClosed));
                        }
                        WriteCmd::DeleteAllSessions { reply } => {
                            let _ = reply.send(Err(StorageError::ChannelClosed));
                        }
                        WriteCmd::VacuumAndCheckpoint { reply } => {
                            let _ = reply.send(Err(StorageError::ChannelClosed));
                        }
                        WriteCmd::ExportSession { reply, .. } => {
                            let _ = reply.send(Err(StorageError::ChannelClosed));
                        }
                        WriteCmd::StorageStats { reply } => {
                            let _ = reply.send(Err(StorageError::ChannelClosed));
                        }
                        WriteCmd::ProcessSnapshotCount { reply, .. } => {
                            let _ = reply.send(Err(StorageError::ChannelClosed));
                        }
                        WriteCmd::CheckpointWal { reply } => {
                            let _ = reply.send(Err(StorageError::ChannelClosed));
                        }
                        WriteCmd::StartSession { reply, .. } => {
                            let _ = reply.send(Err(StorageError::ChannelClosed));
                        }
                        WriteCmd::MarkSessionBenchmark { reply, .. } => {
                            let _ = reply.send(Err(StorageError::ChannelClosed));
                        }
                    }
                }
                if !pending_samples.is_empty() || !pending_snapshots.is_empty() {
                    let _ = flush_buffers(
                        &mut db,
                        &mut pending_samples,
                        &mut pending_snapshots,
                        None,
                        &mut last_flush,
                        &mut backoff,
                        &counters,
                    );
                }
                break;
            }
        }
    }
}
