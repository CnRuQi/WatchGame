use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tracing::warn;
use wg_core::model::{
    ExportFormat, ProcessEntry, ProcessSnapshotRow, RenderApi, SessionDetail, SessionEndReason,
    SessionSampleRow, SessionSummary, StorageStats,
};

use crate::error::{Result, StorageError};
use crate::export::export_session_detail;
use crate::schema::{configure_connection, init_schema, recover_orphan_sessions};

/// Input payload for starting a new monitoring session row.
#[derive(Debug, Clone)]
pub struct NewSession {
    pub exe_name: String,
    pub exe_path: Option<String>,
    pub pid: Option<u32>,
    pub start_time_unix: i64,
    pub render_api: RenderApi,
    pub is_mock: bool,
}

/// Input payload for closing an active monitoring session row.
#[derive(Debug, Clone)]
pub struct EndSessionUpdate {
    pub session_id: i64,
    pub end_time_unix: i64,
    pub gametime_s: i64,
    pub avg_fps: Option<f32>,
    pub low1_fps: Option<f32>,
    pub low01_fps: Option<f32>,
    pub end_reason: SessionEndReason,
}

/// Queued sample item awaiting batch commit.
#[derive(Debug, Clone)]
pub struct PendingSample {
    pub session_id: i64,
    pub sample: SessionSampleRow,
    pub cpu_p_load: Option<f32>,
    pub cpu_e_load: Option<f32>,
}

/// Queued process snapshot item awaiting batch commit.
#[derive(Debug, Clone)]
pub struct PendingSnapshot {
    pub session_id: i64,
    pub t_offset_ms: i64,
    pub top_json: String,
}

/// Extended storage statistics exposing WAL split and startup orphan recovery count.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageDetailStats {
    pub stats: StorageStats,
    pub main_db_bytes: u64,
    pub wal_size_bytes: u64,
    pub recovered_orphans: u64,
    pub schema_version: String,
}

const INSERT_SAMPLE_SQL: &str = "\
INSERT OR REPLACE INTO samples (
    session_id, t_offset_ms, fps, frametime_ms, fps_1_low, fps_01_low,
    cpu_load, cpu_p_load, cpu_e_load, cpu_temp, cpu_power, cpu_clock,
    gpu_load, gpu_temp, gpu_clock, gpu_power, ram_used_mb, vram_used_mb,
    net_dl_kb_s, net_ul_kb_s
) VALUES (
    ?1, ?2, ?3, ?4, ?5, ?6,
    ?7, ?8, ?9, ?10, ?11, ?12,
    ?13, ?14, ?15, ?16, ?17, ?18,
    ?19, ?20
)";

const INSERT_SNAPSHOT_SQL: &str = "\
INSERT INTO process_snapshots (session_id, t_offset_ms, top_json)
VALUES (?1, ?2, ?3)";

/// Single-connection synchronous SQLite store over the fixed 4-table WatchGame schema.
///
/// Used directly for synchronous self-tests/unit tests and exclusively owned by
/// the background writer thread inside `StorageHandle`.
pub struct StorageDb {
    conn: Connection,
    db_path: PathBuf,
    is_memory: bool,
    schema_version: String,
    recovered_orphans: u64,
    session_starts: HashMap<i64, i64>,
}

impl StorageDb {
    /// Open (or create) a SQLite database at `path`, initialize schema, and recover orphan sessions.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let db_path = path.as_ref().to_path_buf();
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(&db_path)?;
        Self::from_connection(conn, db_path, false)
    }

    /// Open an isolated in-memory database (primarily for tests and self-checks).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::from_connection(conn, PathBuf::from(":memory:"), true)
    }

    fn from_connection(mut conn: Connection, db_path: PathBuf, is_memory: bool) -> Result<Self> {
        configure_connection(&conn)?;
        let schema_version = init_schema(&conn)?;
        let recovered_orphans = recover_orphan_sessions(&mut conn)?;
        Ok(Self {
            conn,
            db_path,
            is_memory,
            schema_version,
            recovered_orphans,
            session_starts: HashMap::new(),
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn schema_version(&self) -> &str {
        &self.schema_version
    }

    pub fn recovered_orphan_count(&self) -> u64 {
        self.recovered_orphans
    }

    /// Insert a new active session row (`end_time = NULL`) and return its `session_id`.
    pub fn start_session(&mut self, session: &NewSession) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO sessions (
                exe_name, exe_path, pid, start_time, dx_version, is_mock
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                session.exe_name,
                session.exe_path,
                session.pid.map(i64::from),
                session.start_time_unix,
                session.render_api.as_str(),
                if session.is_mock { 1_i64 } else { 0_i64 },
            ],
        )?;
        let id = self.conn.last_insert_rowid();
        self.session_starts.insert(id, session.start_time_unix);
        Ok(id)
    }

    fn lookup_session_start(&mut self, session_id: i64) -> Option<i64> {
        if let Some(&start_time) = self.session_starts.get(&session_id) {
            return Some(start_time);
        }
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT start_time FROM sessions WHERE id = ?1",
                params![session_id],
                |row| row.get(0),
            )
            .optional()
            .ok()
            .flatten();
        if let Some(st) = found {
            self.session_starts.insert(session_id, st);
        }
        found
    }

    fn resolve_sample_offset(starts: &HashMap<i64, i64>, sample: &PendingSample) -> i64 {
        let start_ms = starts
            .get(&sample.session_id)
            .copied()
            .unwrap_or(0)
            .saturating_mul(1000);
        sample.sample.ts_unix_ms.saturating_sub(start_ms).max(0)
    }

    fn warm_session_starts(&mut self, samples: &[PendingSample]) {
        for sample in samples {
            if !self.session_starts.contains_key(&sample.session_id) {
                let _ = self.lookup_session_start(sample.session_id);
            }
        }
    }

    fn exec_sample_stmt(
        stmt: &mut rusqlite::CachedStatement<'_>,
        item: &PendingSample,
        t_offset_ms: i64,
    ) -> rusqlite::Result<usize> {
        let s = &item.sample;
        stmt.execute(params![
            item.session_id,
            t_offset_ms,
            f64::from(s.fps),
            f64::from(s.frame_time_ms),
            f64::from(s.fps_1_low),
            f64::from(s.fps_01_low),
            f64::from(s.cpu_usage_pct),
            item.cpu_p_load.map(f64::from),
            item.cpu_e_load.map(f64::from),
            s.cpu_temp_c.map(f64::from),
            s.cpu_power_w.map(f64::from),
            f64::from(s.cpu_clock_mhz),
            f64::from(s.gpu_usage_pct),
            s.gpu_temp_c.map(f64::from),
            s.gpu_clock_mhz.map(i64::from),
            s.gpu_power_w.map(f64::from),
            f64::from(s.ram_used_mb),
            f64::from(s.vram_used_mb),
            f64::from(s.net_down_kb_s),
            f64::from(s.net_up_kb_s),
        ])
    }

    fn is_fk_violation(err: &rusqlite::Error) -> bool {
        matches!(
            err,
            rusqlite::Error::SqliteFailure(inner, _)
                if inner.code == rusqlite::ErrorCode::ConstraintViolation
                    && inner.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY
        )
    }

    /// Commit queued samples, queued snapshots, and an optional session-close update in one transaction.
    ///
    /// Note: `sample.ts_unix_ms` is stored as `t_offset_ms = max(0, ts_unix_ms - start_time_unix * 1000)`.
    /// If a batch hits a foreign-key violation (for example, a sample for a deleted session), the writer
    /// retries row-by-row so valid rows in the same batch are not lost.
    pub fn flush_batch(
        &mut self,
        samples: &[PendingSample],
        snapshots: &[PendingSnapshot],
        end_update: Option<&EndSessionUpdate>,
    ) -> Result<()> {
        if samples.is_empty() && snapshots.is_empty() && end_update.is_none() {
            return Ok(());
        }

        self.warm_session_starts(samples);
        let starts = &self.session_starts;

        let batch_res = (|| -> Result<()> {
            let tx = self.conn.transaction()?;
            if !samples.is_empty() {
                let mut stmt = tx.prepare_cached(INSERT_SAMPLE_SQL)?;
                for item in samples {
                    let t_offset_ms = Self::resolve_sample_offset(starts, item);
                    Self::exec_sample_stmt(&mut stmt, item, t_offset_ms)?;
                }
            }
            if !snapshots.is_empty() {
                let mut stmt = tx.prepare_cached(INSERT_SNAPSHOT_SQL)?;
                for snap in snapshots {
                    stmt.execute(params![
                        snap.session_id,
                        snap.t_offset_ms.max(0),
                        snap.top_json,
                    ])?;
                }
            }
            if let Some(end) = end_update {
                Self::apply_end_session_in_tx(&tx, end)?;
            }
            tx.commit()?;
            Ok(())
        })();

        match batch_res {
            Ok(()) => {
                if let Some(end) = end_update {
                    self.session_starts.remove(&end.session_id);
                }
                Ok(())
            }
            Err(StorageError::Sqlite(ref sq_err)) if Self::is_fk_violation(sq_err) => {
                self.flush_batch_isolated(samples, snapshots, end_update)
            }
            Err(err) => Err(err),
        }
    }

    fn flush_batch_isolated(
        &mut self,
        samples: &[PendingSample],
        snapshots: &[PendingSnapshot],
        end_update: Option<&EndSessionUpdate>,
    ) -> Result<()> {
        let starts = &self.session_starts;
        let tx = self.conn.transaction()?;

        if !samples.is_empty() {
            let mut stmt = tx.prepare_cached(INSERT_SAMPLE_SQL)?;
            for item in samples {
                let t_offset_ms = Self::resolve_sample_offset(starts, item);
                if let Err(err) = Self::exec_sample_stmt(&mut stmt, item, t_offset_ms) {
                    if Self::is_fk_violation(&err) {
                        warn!(
                            session_id = item.session_id,
                            t_offset_ms,
                            "dropping sample for missing or deleted session"
                        );
                    } else {
                        return Err(err.into());
                    }
                }
            }
        }
        if !snapshots.is_empty() {
            let mut stmt = tx.prepare_cached(INSERT_SNAPSHOT_SQL)?;
            for snap in snapshots {
                if let Err(err) = stmt.execute(params![
                    snap.session_id,
                    snap.t_offset_ms.max(0),
                    snap.top_json,
                ]) {
                    if Self::is_fk_violation(&err) {
                        warn!(
                            session_id = snap.session_id,
                            t_offset_ms = snap.t_offset_ms,
                            "dropping process snapshot for missing or deleted session"
                        );
                    } else {
                        return Err(err.into());
                    }
                }
            }
        }
        if let Some(end) = end_update {
            Self::apply_end_session_in_tx(&tx, end)?;
        }

        tx.commit()?;
        if let Some(end) = end_update {
            self.session_starts.remove(&end.session_id);
        }
        Ok(())
    }

    fn apply_end_session_in_tx(
        tx: &rusqlite::Transaction<'_>,
        end: &EndSessionUpdate,
    ) -> Result<()> {
        let updated = tx.execute(
            "UPDATE sessions \
             SET end_time = ?1, gametime_s = ?2, avg_fps = ?3, low1_fps = ?4, low01_fps = ?5, end_reason = ?6 \
             WHERE id = ?7",
            params![
                end.end_time_unix,
                end.gametime_s.max(0),
                end.avg_fps.map(f64::from),
                end.low1_fps.map(f64::from),
                end.low01_fps.map(f64::from),
                end.end_reason.as_str(),
                end.session_id,
            ],
        )?;
        if updated == 0 {
            return Err(StorageError::SessionNotFound(end.session_id));
        }
        Ok(())
    }

    /// Close a session directly without any extra queued samples.
    pub fn end_session(&mut self, end: &EndSessionUpdate) -> Result<()> {
        self.flush_batch(&[], &[], Some(end))
    }

    /// Mark or clear the benchmark flag on an existing session row.
    pub fn mark_session_benchmark(&mut self, session_id: i64, is_benchmark: bool) -> Result<()> {
        let updated = self.conn.execute(
            "UPDATE sessions SET is_benchmark = ?1 WHERE id = ?2",
            params![if is_benchmark { 1_i64 } else { 0_i64 }, session_id],
        )?;
        if updated == 0 {
            return Err(StorageError::SessionNotFound(session_id));
        }
        Ok(())
    }

    fn map_session_summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionSummary> {
        let id: i64 = row.get(0)?;
        let exe_name: String = row.get(1)?;
        let exe_path: Option<String> = row.get(2)?;
        let pid: Option<i64> = row.get(3)?;
        let start_time_unix: i64 = row.get(4)?;
        let end_time_unix: Option<i64> = row.get(5)?;
        let gametime_s: Option<i64> = row.get(6)?;
        let dx_version: String = row.get(7)?;
        let stored_avg_fps: Option<f64> = row.get(8)?;
        let stored_low1_fps: Option<f64> = row.get(9)?;
        let stored_low01_fps: Option<f64> = row.get(10)?;
        let is_mock_raw: i64 = row.get(11)?;
        let end_reason_raw: Option<String> = row.get(12)?;

        let sample_count: i64 = row.get(13)?;
        let agg_avg_fps: Option<f64> = row.get(14)?;
        let agg_max_fps: Option<f64> = row.get(15)?;
        let agg_min_fps: Option<f64> = row.get(16)?;
        let agg_avg_cpu: Option<f64> = row.get(17)?;
        let agg_max_cpu_temp: Option<f64> = row.get(18)?;
        let agg_avg_gpu: Option<f64> = row.get(19)?;
        let agg_max_gpu_temp: Option<f64> = row.get(20)?;
        let agg_max_ram: Option<f64> = row.get(21)?;
        let agg_max_vram: Option<f64> = row.get(22)?;
        let is_benchmark_raw: i64 = row.get(23)?;

        let duration_secs = gametime_s
            .or_else(|| end_time_unix.map(|e| e.saturating_sub(start_time_unix)))
            .unwrap_or(0)
            .max(0) as u64;

        Ok(SessionSummary {
            id,
            exe_name,
            exe_path,
            pid: pid.and_then(|v| u32::try_from(v).ok()).unwrap_or(0),
            start_time_unix,
            end_time_unix,
            duration_secs,
            end_reason: end_reason_raw.and_then(|s| s.parse::<SessionEndReason>().ok()),
            avg_fps: stored_avg_fps.or(agg_avg_fps).unwrap_or(0.0) as f32,
            fps_1_low: stored_low1_fps.unwrap_or(0.0) as f32,
            fps_01_low: stored_low01_fps.unwrap_or(0.0) as f32,
            max_fps: agg_max_fps.unwrap_or(0.0) as f32,
            min_fps: agg_min_fps.unwrap_or(0.0) as f32,
            avg_cpu_pct: agg_avg_cpu.unwrap_or(0.0) as f32,
            max_cpu_temp_c: agg_max_cpu_temp.map(|v| v as f32),
            avg_gpu_pct: agg_avg_gpu.unwrap_or(0.0) as f32,
            max_gpu_temp_c: agg_max_gpu_temp.map(|v| v as f32),
            max_ram_used_mb: agg_max_ram.unwrap_or(0.0) as f32,
            max_vram_used_mb: agg_max_vram.unwrap_or(0.0) as f32,
            render_api: dx_version.parse::<RenderApi>().unwrap_or(RenderApi::Unknown),
            sample_count: sample_count.max(0) as u64,
            is_mock: is_mock_raw != 0,
            is_benchmark: is_benchmark_raw != 0,
        })
    }

    const SESSION_SUMMARY_SELECT: &str = "\
SELECT
    s.id, s.exe_name, s.exe_path, s.pid, s.start_time, s.end_time, s.gametime_s,
    s.dx_version, s.avg_fps, s.low1_fps, s.low01_fps, s.is_mock, s.end_reason,
    (SELECT COUNT(*) FROM samples WHERE session_id = s.id),
    (SELECT AVG(fps) FROM samples WHERE session_id = s.id),
    (SELECT MAX(fps) FROM samples WHERE session_id = s.id),
    (SELECT MIN(fps) FROM samples WHERE session_id = s.id),
    (SELECT AVG(cpu_load) FROM samples WHERE session_id = s.id),
    (SELECT MAX(cpu_temp) FROM samples WHERE session_id = s.id),
    (SELECT AVG(gpu_load) FROM samples WHERE session_id = s.id),
    (SELECT MAX(gpu_temp) FROM samples WHERE session_id = s.id),
    (SELECT MAX(ram_used_mb) FROM samples WHERE session_id = s.id),
    (SELECT MAX(vram_used_mb) FROM samples WHERE session_id = s.id),
    s.is_benchmark
FROM sessions s";

    /// Return recent sessions ordered by `start_time DESC, id DESC`, each enriched with `sample_count`.
    pub fn list_sessions(&self, limit: usize) -> Result<Vec<SessionSummary>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let sql = format!(
            "{} ORDER BY s.start_time DESC, s.id DESC LIMIT ?1",
            Self::SESSION_SUMMARY_SELECT
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let cap = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = stmt.query_map(params![cap], Self::map_session_summary)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Fetch a full session (summary + ordered samples + decoded process snapshots).
    ///
    /// Note: The fixed 4-table schema does not store `disk_temp_c` or `mouse_polling_hz`,
    /// so those two fields return as `None` when loaded from SQLite.
    pub fn get_session_detail(&self, session_id: i64) -> Result<Option<SessionDetail>> {
        let sql = format!("{} WHERE s.id = ?1", Self::SESSION_SUMMARY_SELECT);
        let summary = self
            .conn
            .query_row(&sql, params![session_id], Self::map_session_summary)
            .optional()?;
        let Some(summary) = summary else {
            return Ok(None);
        };

        let start_ms = summary.start_time_unix.saturating_mul(1000);

        let mut samples = Vec::with_capacity(summary.sample_count as usize);
        {
            let mut stmt = self.conn.prepare_cached(
                "SELECT
                    t_offset_ms, fps, frametime_ms, fps_1_low, fps_01_low,
                    cpu_load, cpu_temp, cpu_clock, cpu_power,
                    gpu_load, gpu_temp, gpu_clock, gpu_power,
                    vram_used_mb, ram_used_mb, net_dl_kb_s, net_ul_kb_s
                 FROM samples
                 WHERE session_id = ?1
                 ORDER BY t_offset_ms ASC",
            )?;
            let rows = stmt.query_map(params![session_id], |row| {
                let t_offset_ms: i64 = row.get(0)?;
                let gpu_load: Option<f64> = row.get(9)?;
                let gpu_clock: Option<i64> = row.get(11)?;
                let vram_used_mb: Option<f64> = row.get(13)?;
                Ok(SessionSampleRow {
                    ts_unix_ms: start_ms.saturating_add(t_offset_ms),
                    fps: row.get::<_, f64>(1)? as f32,
                    frame_time_ms: row.get::<_, f64>(2)? as f32,
                    fps_1_low: row.get::<_, f64>(3)? as f32,
                    fps_01_low: row.get::<_, f64>(4)? as f32,
                    cpu_usage_pct: row.get::<_, f64>(5)? as f32,
                    cpu_temp_c: row.get::<_, Option<f64>>(6)?.map(|v| v as f32),
                    cpu_clock_mhz: row.get::<_, Option<f64>>(7)?.unwrap_or(0.0) as f32,
                    cpu_power_w: row.get::<_, Option<f64>>(8)?.map(|v| v as f32),
                    gpu_usage_pct: gpu_load.unwrap_or(0.0) as f32,
                    gpu_temp_c: row.get::<_, Option<f64>>(10)?.map(|v| v as f32),
                    gpu_clock_mhz: gpu_clock.and_then(|v| u32::try_from(v).ok()),
                    gpu_power_w: row.get::<_, Option<f64>>(12)?.map(|v| v as f32),
                    vram_used_mb: vram_used_mb.unwrap_or(0.0) as f32,
                    ram_used_mb: row.get::<_, f64>(14)? as f32,
                    disk_temp_c: None,
                    net_down_kb_s: row.get::<_, f64>(15)? as f32,
                    net_up_kb_s: row.get::<_, f64>(16)? as f32,
                    mouse_polling_hz: None,
                })
            })?;
            for row in rows {
                samples.push(row?);
            }
        }

        let mut process_snapshots = Vec::new();
        {
            let mut stmt = self.conn.prepare_cached(
                "SELECT t_offset_ms, top_json FROM process_snapshots \
                 WHERE session_id = ?1 ORDER BY t_offset_ms ASC, id ASC",
            )?;
            let rows = stmt.query_map(params![session_id], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (t_offset_ms, top_json) = row?;
                let entries: Vec<ProcessEntry> = match serde_json::from_str(&top_json) {
                    Ok(v) => v,
                    Err(err) => {
                        warn!(
                            session_id,
                            t_offset_ms,
                            error = %err,
                            "invalid process snapshot json; emitting empty entries"
                        );
                        Vec::new()
                    }
                };
                process_snapshots.push(ProcessSnapshotRow {
                    ts_unix_ms: start_ms.saturating_add(t_offset_ms),
                    entries,
                });
            }
        }

        Ok(Some(SessionDetail {
            summary,
            samples,
            process_snapshots,
        }))
    }

    /// Delete a session and cascade-delete all related `samples` and `process_snapshots`.
    pub fn delete_session(&mut self, session_id: i64) -> Result<bool> {
        let deleted = self
            .conn
            .execute("DELETE FROM sessions WHERE id = ?1", params![session_id])?;
        self.session_starts.remove(&session_id);
        Ok(deleted > 0)
    }

    /// Delete older **ended** sessions (`end_time IS NOT NULL`), keeping the latest `keep_latest`
    /// ended sessions ordered by `start_time DESC, id DESC`.
    ///
    /// Passing `keep_latest == 0` is a no-op and returns `Ok(0)`.
    /// Active sessions (`end_time IS NULL`) are never touched.
    pub fn prune_old_sessions(&mut self, keep_latest: u32) -> Result<u64> {
        if keep_latest == 0 {
            return Ok(0);
        }

        let tx = self.conn.transaction()?;
        let to_delete: Vec<i64> = {
            let mut stmt = tx.prepare(
                "SELECT id FROM sessions \
                 WHERE end_time IS NOT NULL \
                 ORDER BY start_time DESC, id DESC \
                 LIMIT -1 OFFSET ?1",
            )?;
            let rows = stmt.query_map(params![i64::from(keep_latest)], |row| row.get(0))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            out
        };

        if to_delete.is_empty() {
            tx.commit()?;
            return Ok(0);
        }

        let mut deleted: u64 = 0;
        {
            let mut del_samples = tx.prepare_cached("DELETE FROM samples WHERE session_id = ?1")?;
            let mut del_snaps =
                tx.prepare_cached("DELETE FROM process_snapshots WHERE session_id = ?1")?;
            let mut del_session = tx.prepare_cached("DELETE FROM sessions WHERE id = ?1")?;
            for id in &to_delete {
                del_samples.execute(params![id])?;
                del_snaps.execute(params![id])?;
                deleted = deleted.saturating_add(del_session.execute(params![id])? as u64);
            }
        }
        tx.commit()?;

        for id in &to_delete {
            self.session_starts.remove(id);
        }
        Ok(deleted)
    }

    /// Delete all **ended** sessions (`end_time IS NOT NULL`) along with their `samples` and
    /// `process_snapshots`, leaving any active session untouched so in-flight writes never fail.
    pub fn delete_all_sessions(&mut self) -> Result<u64> {
        let tx = self.conn.transaction()?;
        let to_delete: Vec<i64> = {
            let mut stmt = tx.prepare("SELECT id FROM sessions WHERE end_time IS NOT NULL")?;
            let rows = stmt.query_map([], |row| row.get(0))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            out
        };

        if to_delete.is_empty() {
            tx.commit()?;
            return Ok(0);
        }

        tx.execute(
            "DELETE FROM samples WHERE session_id IN (SELECT id FROM sessions WHERE end_time IS NOT NULL)",
            [],
        )?;
        tx.execute(
            "DELETE FROM process_snapshots WHERE session_id IN (SELECT id FROM sessions WHERE end_time IS NOT NULL)",
            [],
        )?;
        let deleted = tx.execute("DELETE FROM sessions WHERE end_time IS NOT NULL", [])? as u64;
        tx.commit()?;

        for id in &to_delete {
            self.session_starts.remove(id);
        }
        Ok(deleted)
    }

    /// Checkpoint WAL (`TRUNCATE`) and run `VACUUM` on disk-backed databases.
    /// In-memory databases return `Ok(())` safely.
    pub fn vacuum_and_checkpoint(&self) -> Result<()> {
        if self.is_memory {
            return Ok(());
        }
        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")?;
        Ok(())
    }

    /// Export a session atomically to CSV or JSON. Returns the number of sample rows written.
    pub fn export_session(
        &self,
        session_id: i64,
        format: ExportFormat,
        output_path: &Path,
    ) -> Result<usize> {
        // Validate destination first so an invalid/dangerous path is rejected even if session_id
        // does not exist and regardless of caller path (IPC or direct).
        crate::export::validate_export_output_path(format, output_path)?;
        let detail = self
            .get_session_detail(session_id)?
            .ok_or(StorageError::SessionNotFound(session_id))?;
        export_session_detail(&detail, format, output_path)
    }

    fn file_size_or_zero(path: &Path) -> u64 {
        fs::metadata(path).map(|m| m.len()).unwrap_or(0)
    }

    fn wal_path(&self) -> PathBuf {
        let mut wal = self.db_path.as_os_str().to_os_string();
        wal.push("-wal");
        PathBuf::from(wal)
    }

    /// Collect database storage stats including `main_db + wal` size, row counts, and oldest session.
    pub fn detailed_stats(&self) -> Result<StorageDetailStats> {
        let (session_count, oldest_session_unix): (i64, Option<i64>) = self.conn.query_row(
            "SELECT COUNT(*), MIN(start_time) FROM sessions",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let sample_count: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM samples", [], |row| row.get(0))?;

        let (main_db_bytes, wal_size_bytes) = if self.is_memory {
            (0, 0)
        } else {
            (
                Self::file_size_or_zero(&self.db_path),
                Self::file_size_or_zero(&self.wal_path()),
            )
        };

        Ok(StorageDetailStats {
            stats: StorageStats {
                db_path: self.db_path.to_string_lossy().into_owned(),
                db_size_bytes: main_db_bytes.saturating_add(wal_size_bytes),
                session_count: session_count.max(0) as u64,
                sample_count: sample_count.max(0) as u64,
                oldest_session_unix,
            },
            main_db_bytes,
            wal_size_bytes,
            recovered_orphans: self.recovered_orphans,
            schema_version: self.schema_version.clone(),
        })
    }

    pub fn storage_stats(&self) -> Result<StorageStats> {
        Ok(self.detailed_stats()?.stats)
    }

    /// Return the total count of `samples` rows for a session (useful for verification tests).
    pub fn sample_count_for_session(&self, session_id: i64) -> Result<u64> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM samples WHERE session_id = ?1",
            params![session_id],
            |row| row.get(0),
        )?;
        Ok(count.max(0) as u64)
    }

    /// Return the total count of `process_snapshots` rows for a session.
    pub fn process_snapshot_count_for_session(&self, session_id: i64) -> Result<u64> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM process_snapshots WHERE session_id = ?1",
            params![session_id],
            |row| row.get(0),
        )?;
        Ok(count.max(0) as u64)
    }

    /// Return raw `top_json` strings for a session ordered by `t_offset_ms ASC, id ASC`.
    pub fn list_raw_process_snapshots(&self, session_id: i64) -> Result<Vec<(i64, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT t_offset_ms, top_json FROM process_snapshots \
             WHERE session_id = ?1 ORDER BY t_offset_ms ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Checkpoint WAL back into the main database file (`TRUNCATE` mode).
    pub fn checkpoint_wal(&self) -> Result<()> {
        if self.is_memory {
            return Ok(());
        }
        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        Ok(())
    }
}
