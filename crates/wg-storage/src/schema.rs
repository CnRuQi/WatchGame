use rusqlite::{params, Connection};
use tracing::{debug, info, warn};
use wg_core::model::SessionEndReason;

use crate::error::Result;

pub const SCHEMA_VERSION: &str = "1";
pub const BUSY_TIMEOUT_MS: u32 = 3000;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS schema_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS sessions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    exe_name TEXT NOT NULL,
    exe_path TEXT,
    pid INTEGER,
    start_time INTEGER NOT NULL,
    end_time INTEGER,
    gametime_s INTEGER,
    dx_version TEXT NOT NULL DEFAULT 'Unknown',
    avg_fps REAL,
    low1_fps REAL,
    low01_fps REAL,
    is_mock INTEGER NOT NULL DEFAULT 0,
    end_reason TEXT,
    is_benchmark INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS samples (
    session_id INTEGER NOT NULL,
    t_offset_ms INTEGER NOT NULL,
    fps REAL NOT NULL,
    frametime_ms REAL NOT NULL,
    fps_1_low REAL NOT NULL,
    fps_01_low REAL NOT NULL,
    cpu_load REAL NOT NULL,
    cpu_p_load REAL,
    cpu_e_load REAL,
    cpu_temp REAL,
    cpu_power REAL,
    cpu_clock REAL,
    gpu_load REAL,
    gpu_temp REAL,
    gpu_clock INTEGER,
    gpu_power REAL,
    ram_used_mb REAL NOT NULL,
    vram_used_mb REAL,
    net_dl_kb_s REAL NOT NULL,
    net_ul_kb_s REAL NOT NULL,
    PRIMARY KEY(session_id, t_offset_ms),
    FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS process_snapshots (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id INTEGER NOT NULL,
    t_offset_ms INTEGER NOT NULL,
    top_json TEXT NOT NULL,
    FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_proc_snap_session
    ON process_snapshots(session_id, t_offset_ms);
"#;

/// Configure SQLite pragmas for crash-safe WAL persistence and foreign key enforcement.
pub fn configure_connection(conn: &Connection) -> Result<()> {
    let journal_mode: String = conn.query_row("PRAGMA journal_mode = WAL;", [], |row| row.get(0))?;
    conn.execute_batch(&format!(
        "PRAGMA synchronous = NORMAL;\n\
         PRAGMA foreign_keys = ON;\n\
         PRAGMA busy_timeout = {BUSY_TIMEOUT_MS};"
    ))?;
    debug!(journal_mode = %journal_mode, busy_timeout_ms = BUSY_TIMEOUT_MS, "sqlite pragmas configured");
    Ok(())
}

/// Idempotently add `sessions.is_benchmark` for databases created before benchmark tagging existed.
fn ensure_column_sessions_is_benchmark(conn: &Connection) -> Result<()> {
    let mut stmt = conn.prepare("PRAGMA table_info(sessions)")?;
    let mut has_column = false;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    for row in rows {
        if row?.eq_ignore_ascii_case("is_benchmark") {
            has_column = true;
            break;
        }
    }
    drop(stmt);
    if !has_column {
        conn.execute(
            "ALTER TABLE sessions ADD COLUMN is_benchmark INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
        info!("migrated sessions table: added is_benchmark column");
    }
    Ok(())
}

/// Initialize the fixed 4-table schema, run idempotent column migrations, and ensure `schema_version = "1"` is recorded.
pub fn init_schema(conn: &Connection) -> Result<String> {
    conn.execute_batch(SCHEMA_SQL)?;
    ensure_column_sessions_is_benchmark(conn)?;
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_sessions_benchmark ON sessions(is_benchmark, start_time DESC);",
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO schema_meta (key, value) VALUES ('schema_version', ?1)",
        params![SCHEMA_VERSION],
    )?;
    let version: String = conn
        .query_row(
            "SELECT value FROM schema_meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .unwrap_or_else(|_| SCHEMA_VERSION.to_string());
    if version != SCHEMA_VERSION {
        warn!(
            found_version = %version,
            expected_version = SCHEMA_VERSION,
            "database schema version differs from expected version"
        );
    }
    Ok(version)
}

/// Recover sessions left with `end_time IS NULL` after an abrupt termination.
///
/// For each orphan session, `end_time` and `gametime_s` are derived from the maximum
/// sample `t_offset_ms` (falling back to `start_time` / `0` when no samples exist),
/// missing summary FPS fields are backfilled from sample averages, and `end_reason`
/// is set to `'recovered_after_crash'`.
pub fn recover_orphan_sessions(conn: &mut Connection) -> Result<u64> {
    let tx = conn.transaction()?;

    let orphans: Vec<(i64, i64)> = {
        let mut stmt = tx.prepare(
            "SELECT id, start_time FROM sessions WHERE end_time IS NULL ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        out
    };

    if orphans.is_empty() {
        tx.commit()?;
        return Ok(0);
    }

    let mut sample_agg_stmt = tx.prepare(
        "SELECT MAX(t_offset_ms), AVG(fps), AVG(fps_1_low), AVG(fps_01_low) \
         FROM samples WHERE session_id = ?1",
    )?;
    let mut update_stmt = tx.prepare(
        "UPDATE sessions \
         SET end_time = ?1, \
             gametime_s = ?2, \
             avg_fps = COALESCE(avg_fps, ?3), \
             low1_fps = COALESCE(low1_fps, ?4), \
             low01_fps = COALESCE(low01_fps, ?5), \
             end_reason = ?6 \
         WHERE id = ?7 AND end_time IS NULL",
    )?;

    let reason = SessionEndReason::RecoveredAfterCrash.as_str();
    let mut recovered: u64 = 0;

    for (session_id, start_time) in orphans {
        let (max_offset_ms, avg_fps, low1_fps, low01_fps): (
            Option<i64>,
            Option<f64>,
            Option<f64>,
            Option<f64>,
        ) = sample_agg_stmt.query_row(params![session_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;

        let gametime_s = max_offset_ms
            .map(|ms| ms.max(0) / 1000)
            .unwrap_or(0);
        let end_time = start_time.saturating_add(gametime_s);

        let updated = update_stmt.execute(params![
            end_time,
            gametime_s,
            avg_fps,
            low1_fps,
            low01_fps,
            reason,
            session_id
        ])?;
        if updated > 0 {
            recovered = recovered.saturating_add(updated as u64);
        }
    }

    drop(sample_agg_stmt);
    drop(update_stmt);
    tx.commit()?;

    if recovered > 0 {
        info!(recovered, "recovered orphan sessions after crash");
    }
    Ok(recovered)
}
