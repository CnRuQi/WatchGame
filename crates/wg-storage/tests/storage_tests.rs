use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection};
use wg_core::model::ProcessEntry;
use wg_storage::{
    csv_escape, validate_export_output_path, validate_output_path_with_ext, EndSessionUpdate,
    ExportFormat, FlushBackoff, NewSession, RenderApi, SessionDetail, SessionEndReason,
    SessionSampleRow, StorageDb, StorageError, StorageHandle, SCHEMA_VERSION,
};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "wg-storage-test-{label}-{}-{stamp}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn make_sample(ts_unix_ms: i64, idx: usize) -> SessionSampleRow {
    SessionSampleRow {
        ts_unix_ms,
        fps: 90.0 + (idx % 60) as f32,
        frame_time_ms: 1000.0 / (90.0 + (idx % 60) as f32),
        fps_1_low: 72.5,
        fps_01_low: 58.25,
        cpu_usage_pct: 32.5 + (idx % 20) as f32,
        cpu_temp_c: Some(65.0 + (idx % 12) as f32),
        cpu_clock_mhz: 4550.0,
        cpu_power_w: Some(42.5),
        gpu_usage_pct: 84.0,
        gpu_temp_c: Some(71.5),
        gpu_clock_mhz: Some(1890),
        gpu_power_w: Some(115.0),
        vram_used_mb: 4820.0,
        ram_used_mb: 11240.0,
        disk_temp_c: None,
        net_down_kb_s: 256.5,
        net_up_kb_s: 38.25,
        mouse_polling_hz: None,
    }
}

#[test]
fn fixed_four_table_schema_and_wal_meta() {
    let dir = TempDirGuard::new("schema");
    let db_path = dir.path.join("watchgame.db");

    let handle = StorageHandle::open(&db_path).expect("open storage");
    let stats = handle.detailed_stats().expect("stats");
    assert_eq!(stats.schema_version, SCHEMA_VERSION);
    assert_eq!(stats.recovered_orphans, 0);
    handle.shutdown();

    let conn = Connection::open(&db_path).expect("open raw sqlite");
    let mut stmt = conn
        .prepare(
            "SELECT name FROM sqlite_master \
             WHERE type = 'table' AND name NOT LIKE 'sqlite_%' \
             ORDER BY name ASC",
        )
        .expect("prepare tables");
    let tables: Vec<String> = stmt
        .query_map([], |row| row.get(0))
        .expect("query tables")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("collect tables");
    assert_eq!(
        tables,
        vec![
            "process_snapshots".to_string(),
            "samples".to_string(),
            "schema_meta".to_string(),
            "sessions".to_string(),
        ]
    );

    let meta_ver: String = conn
        .query_row(
            "SELECT value FROM schema_meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .expect("schema_version row");
    assert_eq!(meta_ver, "1");

    let journal_mode: String = conn
        .query_row("PRAGMA journal_mode;", [], |row| row.get(0))
        .expect("journal_mode");
    assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
}

#[test]
fn bulk_write_10000_samples_perf_and_accuracy() {
    let dir = TempDirGuard::new("bulk10k");
    let db_path = dir.path.join("watchgame.db");
    let handle = StorageHandle::open_with_path(&db_path).expect("open storage");

    let start_unix: i64 = 1_760_000_000;
    let start_ms = start_unix * 1000;
    let sid = handle
        .start_session(
            "StarRail.exe",
            Some(r"D:\Games\StarRail\StarRail.exe".to_string()),
            Some(4242),
            start_unix,
            RenderApi::D3D11,
            false,
        )
        .expect("start session");

    let total: usize = 10_000;
    let t0 = Instant::now();
    for i in 0..total {
        handle
            .push_sample(sid, make_sample(start_ms + (i as i64) * 100, i))
            .expect("push sample");
    }
    handle
        .end_session(
            sid,
            start_unix + 1000,
            1000,
            Some(119.5),
            Some(72.5),
            Some(58.25),
            SessionEndReason::ProcessExited,
        )
        .expect("end session");
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let detail_stats = handle.detailed_stats().expect("detailed stats");
    assert_eq!(detail_stats.stats.session_count, 1);
    assert_eq!(detail_stats.stats.sample_count, total as u64);
    assert_eq!(detail_stats.stats.oldest_session_unix, Some(start_unix));
    assert_eq!(
        detail_stats.stats.db_size_bytes,
        detail_stats.main_db_bytes + detail_stats.wal_size_bytes
    );

    let detail = handle
        .get_session_detail(sid)
        .expect("get detail")
        .expect("session exists");
    assert_eq!(detail.samples.len(), total);
    assert_eq!(detail.summary.sample_count, total as u64);
    assert_eq!(detail.summary.end_reason, Some(SessionEndReason::ProcessExited));
    assert_eq!(detail.samples[0].ts_unix_ms, start_ms);
    assert_eq!(
        detail.samples[total - 1].ts_unix_ms,
        start_ms + ((total - 1) as i64) * 100
    );

    println!(
        "BULK_10K_METRICS elapsed_ms={elapsed_ms:.2} main_db_bytes={} wal_bytes={} total_bytes={}",
        detail_stats.main_db_bytes, detail_stats.wal_size_bytes, detail_stats.stats.db_size_bytes
    );

    handle.checkpoint_wal().expect("checkpoint wal");
    let post_cp = handle.detailed_stats().expect("post checkpoint stats");
    println!(
        "BULK_10K_AFTER_CHECKPOINT main_db_bytes={} wal_bytes={} total_bytes={}",
        post_cp.main_db_bytes, post_cp.wal_size_bytes, post_cp.stats.db_size_bytes
    );
    assert!(post_cp.main_db_bytes > 0);
}

#[test]
fn orphan_sessions_recover_on_reopen() {
    let dir = TempDirGuard::new("orphan");
    let db_path = dir.path.join("watchgame.db");

    // Create schema first.
    {
        let db = StorageDb::open(&db_path).expect("init db");
        assert_eq!(db.recovered_orphan_count(), 0);
    }

    // Simulate abrupt crash: two sessions with end_time = NULL (one with samples, one empty).
    let start_with_samples: i64 = 1_760_001_000;
    let start_empty: i64 = 1_760_002_000;
    let (orphan_with_samples_id, orphan_empty_id) = {
        let conn = Connection::open(&db_path).expect("open raw conn");
        conn.execute(
            "INSERT INTO sessions (exe_name, exe_path, pid, start_time, dx_version, is_mock) \
             VALUES ('cs2.exe', 'D:\\Steam\\cs2.exe', 1001, ?1, 'D3D11', 0)",
            params![start_with_samples],
        )
        .expect("insert orphan 1");
        let id1 = conn.last_insert_rowid();

        for offset_ms in [0_i64, 5_000, 12_500] {
            conn.execute(
                "INSERT INTO samples (
                    session_id, t_offset_ms, fps, frametime_ms, fps_1_low, fps_01_low,
                    cpu_load, ram_used_mb, net_dl_kb_s, net_ul_kb_s
                ) VALUES (?1, ?2, 144.0, 6.94, 90.0, 65.0, 40.0, 8192.0, 100.0, 20.0)",
                params![id1, offset_ms],
            )
            .expect("insert orphan sample");
        }

        conn.execute(
            "INSERT INTO sessions (exe_name, exe_path, pid, start_time, dx_version, is_mock) \
             VALUES ('YuanShen.exe', NULL, 1002, ?1, 'D3D11', 0)",
            params![start_empty],
        )
        .expect("insert orphan 2");
        let id2 = conn.last_insert_rowid();
        (id1, id2)
    };

    // Reopen triggers automatic orphan recovery.
    let handle = StorageHandle::open(&db_path).expect("reopen storage");
    assert_eq!(handle.recovered_orphan_count(), 2);

    let d1 = handle
        .get_session_detail(orphan_with_samples_id)
        .expect("get orphan 1")
        .expect("exists");
    assert_eq!(d1.summary.end_time_unix, Some(start_with_samples + 12));
    assert_eq!(d1.summary.duration_secs, 12);
    assert_eq!(
        d1.summary.end_reason,
        Some(SessionEndReason::RecoveredAfterCrash)
    );
    assert!((d1.summary.avg_fps - 144.0).abs() < 0.01);

    let d2 = handle
        .get_session_detail(orphan_empty_id)
        .expect("get orphan 2")
        .expect("exists");
    assert_eq!(d2.summary.end_time_unix, Some(start_empty));
    assert_eq!(d2.summary.duration_secs, 0);
    assert_eq!(
        d2.summary.end_reason,
        Some(SessionEndReason::RecoveredAfterCrash)
    );

    // Reopening again must be idempotent (0 newly recovered).
    handle.shutdown();
    let reopened = StorageHandle::open(&db_path).expect("reopen again");
    assert_eq!(reopened.recovered_orphan_count(), 0);
}

#[test]
fn export_csv_and_json_handles_chinese_and_special_chars() {
    let dir = TempDirGuard::new("export");
    let db_path = dir.path.join("watchgame.db");
    let handle = StorageHandle::open(&db_path).expect("open storage");

    let exe_name = "黑神话,\"悟空\".exe";
    let exe_path = r#"D:\游戏,合集\"黑神话"\b1-Win64-Shipping.exe"#;
    let start_unix: i64 = 1_760_003_000;
    let start_ms = start_unix * 1000;

    let sid = handle
        .start_session(
            exe_name,
            Some(exe_path.to_string()),
            Some(8888),
            start_unix,
            RenderApi::D3D12,
            true,
        )
        .expect("start session");

    for i in 0..3 {
        handle
            .push_sample(sid, make_sample(start_ms + (i as i64) * 1000, i))
            .expect("push sample");
    }

    let entries = vec![ProcessEntry {
        pid: 8888,
        name: exe_name.to_string(),
        exe_path: Some(exe_path.to_string()),
        cpu_pct: 55.2,
        memory_mb: 6144.0,
        thread_count: 64,
    }];
    handle
        .push_process_snapshot(
            sid,
            1000,
            serde_json::to_string(&entries).expect("serialize entries"),
        )
        .expect("push snapshot");

    handle
        .end_session(
            sid,
            start_unix + 3,
            3,
            Some(91.0),
            Some(72.5),
            Some(58.25),
            SessionEndReason::UserStopped,
        )
        .expect("end session");

    let csv_path = dir.path.join("exports").join("会话_导出.csv");
    let csv_rows = handle
        .export_session(sid, ExportFormat::Csv, &csv_path)
        .expect("export csv");
    assert_eq!(csv_rows, 3);
    let csv_content = fs::read_to_string(&csv_path).expect("read csv");
    let lines: Vec<&str> = csv_content.lines().collect();
    assert_eq!(lines.len(), 4);
    assert!(lines[0].starts_with("session_id,exe_name,exe_path,render_api,"));
    assert!(lines[1].contains(&*csv_escape(exe_name)));
    assert!(lines[1].contains(&*csv_escape(exe_path)));
    assert!(lines[1].contains("D3D12"));

    // Overwriting an existing export file must remain atomic and succeed.
    let json_path = dir.path.join("exports").join("会话_导出.json");
    let json_rows = handle
        .export_session(sid, ExportFormat::Json, &json_path)
        .expect("export json");
    assert_eq!(json_rows, 3);
    let json_bytes = fs::read(&json_path).expect("read json");
    let decoded: SessionDetail = serde_json::from_slice(&json_bytes).expect("parse json");
    assert_eq!(decoded.summary.exe_name, exe_name);
    assert_eq!(decoded.summary.exe_path.as_deref(), Some(exe_path));
    assert_eq!(decoded.summary.render_api, RenderApi::D3D12);
    assert_eq!(decoded.samples.len(), 3);
    assert_eq!(decoded.process_snapshots.len(), 1);
    assert_eq!(decoded.process_snapshots[0].entries[0].pid, 8888);

    // Missing session returns SessionNotFound.
    let missing_err = handle
        .export_session(999_999, ExportFormat::Json, &dir.path.join("missing.json"))
        .expect_err("missing session should error");
    assert!(matches!(missing_err, StorageError::SessionNotFound(999_999)));

    assert_eq!(csv_escape("plain"), "plain");
    assert_eq!(csv_escape("a,b"), "\"a,b\"");
    assert_eq!(csv_escape("a\"b"), "\"a\"\"b\"");
    assert_eq!(csv_escape("a\nb"), "\"a\nb\"");
}

#[test]
fn delete_session_cascades_samples_and_process_snapshots() {
    let dir = TempDirGuard::new("cascade");
    let db_path = dir.path.join("watchgame.db");
    let handle = StorageHandle::open(&db_path).expect("open storage");

    let start_unix: i64 = 1_760_004_000;
    let sid1 = handle
        .start_session("GameA.exe", None, Some(10), start_unix, RenderApi::Vulkan, false)
        .expect("start s1");
    let sid2 = handle
        .start_session("GameB.exe", None, Some(20), start_unix + 10, RenderApi::D3D11, false)
        .expect("start s2");

    for i in 0..5 {
        handle
            .push_sample(sid1, make_sample(start_unix * 1000 + i * 1000, i as usize))
            .expect("push s1 sample");
        handle
            .push_sample(sid2, make_sample((start_unix + 10) * 1000 + i * 1000, i as usize))
            .expect("push s2 sample");
    }
    handle
        .push_process_snapshot(sid1, 1000, "[]")
        .expect("push s1 snap");
    handle
        .push_process_snapshot(sid1, 2000, "not-valid-json")
        .expect("push s1 corrupt snap");
    handle
        .push_process_snapshot(sid2, 1000, "[]")
        .expect("push s2 snap");
    handle.flush().expect("flush");

    // Corrupt snapshot JSON degrades gracefully instead of panicking.
    let s1_detail = handle
        .get_session_detail(sid1)
        .expect("get s1")
        .expect("s1 exists");
    assert_eq!(s1_detail.process_snapshots.len(), 2);
    assert!(s1_detail.process_snapshots[1].entries.is_empty());

    assert!(handle.delete_session(sid1).expect("delete s1"));
    assert!(!handle.delete_session(sid1).expect("delete s1 again"));
    assert!(handle.get_session_detail(sid1).expect("get deleted").is_none());
    assert_eq!(handle.process_snapshot_count(sid1).expect("s1 snaps"), 0);

    // Remaining session stays intact.
    assert_eq!(handle.process_snapshot_count(sid2).expect("s2 snaps"), 1);
    let stats = handle.storage_stats().expect("stats");
    assert_eq!(stats.session_count, 1);
    assert_eq!(stats.sample_count, 5);

    handle.shutdown();
    // Double-check directly through SQLite that no orphan child rows remain.
    let conn = Connection::open(&db_path).expect("raw sqlite");
    let s1_samples: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM samples WHERE session_id = ?1",
            params![sid1],
            |r| r.get(0),
        )
        .expect("count s1 samples");
    let s1_snaps: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM process_snapshots WHERE session_id = ?1",
            params![sid1],
            |r| r.get(0),
        )
        .expect("count s1 snaps");
    assert_eq!(s1_samples, 0);
    assert_eq!(s1_snaps, 0);
}

#[test]
fn concurrent_producers_and_readers_stay_consistent() {
    let dir = TempDirGuard::new("concurrent");
    let db_path = dir.path.join("watchgame.db");
    let handle = StorageHandle::open(&db_path).expect("open storage");

    let start_unix: i64 = 1_760_005_000;
    let start_ms = start_unix * 1000;
    let sid = handle
        .start_session(
            "Cyberpunk2077.exe",
            Some(r"C:\Games\Cyberpunk2077.exe".to_string()),
            Some(5555),
            start_unix,
            RenderApi::D3D12,
            false,
        )
        .expect("start session");

    let writer_threads = 4_usize;
    let per_writer = 250_usize;
    let mut joins = Vec::new();

    for w in 0..writer_threads {
        let h = handle.clone();
        joins.push(thread::spawn(move || {
            for i in 0..per_writer {
                let unique_idx = w * per_writer + i;
                h.push_sample(sid, make_sample(start_ms + (unique_idx as i64) * 50, unique_idx))
                    .expect("concurrent push");
            }
        }));
    }

    for _ in 0..2 {
        let h = handle.clone();
        joins.push(thread::spawn(move || {
            let mut prev_count = 0_u64;
            for _ in 0..20 {
                let list = h.list_sessions(10).expect("concurrent list");
                assert!(!list.is_empty());
                assert!(list[0].sample_count >= prev_count);
                prev_count = list[0].sample_count;
                if let Some(detail) = h.get_session_detail(sid).expect("concurrent detail") {
                    assert_eq!(detail.samples.len() as u64, detail.summary.sample_count);
                }
                thread::yield_now();
            }
        }));
    }

    for join in joins {
        join.join().expect("thread panicked");
    }

    let final_detail = handle
        .get_session_detail(sid)
        .expect("final detail")
        .expect("exists");
    let expected = (writer_threads * per_writer) as u64;
    assert_eq!(final_detail.summary.sample_count, expected);
    assert_eq!(final_detail.samples.len() as u64, expected);

    // Ensure shutdown closes channel cleanly.
    handle.shutdown();
    let err = handle.flush().expect_err("flush after shutdown should fail");
    assert!(matches!(err, StorageError::ChannelClosed));
}

#[test]
fn synchronous_storage_db_and_fk_batch_isolation() {
    let mut db = StorageDb::open_in_memory().expect("open in-memory");
    let start_unix: i64 = 1_760_006_000;
    let sid = db
        .start_session(&NewSession {
            exe_name: "dota2.exe".to_string(),
            exe_path: None,
            pid: Some(777),
            start_time_unix: start_unix,
            render_api: RenderApi::Vulkan,
            is_mock: false,
        })
        .expect("start");

    // Mix valid and invalid session_id in one batch: valid row must still persist.
    let valid_item = wg_storage::PendingSample {
        session_id: sid,
        sample: make_sample(start_unix * 1000, 0),
        cpu_p_load: Some(45.0),
        cpu_e_load: Some(20.0),
    };
    let bad_item = wg_storage::PendingSample {
        session_id: 999_999,
        sample: make_sample(start_unix * 1000 + 1000, 1),
        cpu_p_load: None,
        cpu_e_load: None,
    };
    db.flush_batch(&[valid_item, bad_item], &[], None)
        .expect("isolated fk flush");
    assert_eq!(db.sample_count_for_session(sid).expect("count"), 1);

    db.end_session(&EndSessionUpdate {
        session_id: sid,
        end_time_unix: start_unix + 5,
        gametime_s: 5,
        avg_fps: Some(90.0),
        low1_fps: Some(72.5),
        low01_fps: Some(58.25),
        end_reason: SessionEndReason::AppShutdown,
    })
    .expect("end");

    let list = db.list_sessions(5).expect("list");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].end_reason, Some(SessionEndReason::AppShutdown));
}

#[test]
fn flush_backoff_exponential_and_reset() {
    let base = Duration::from_secs(1);
    let max = Duration::from_secs(30);
    let mut backoff = FlushBackoff::new(base, max);
    let t0 = Instant::now();

    assert!(backoff.can_auto_flush(t0));
    let expected = [1, 2, 4, 8, 16, 30, 30];
    for (idx, secs) in expected.iter().enumerate() {
        let now = t0 + Duration::from_secs(idx as u64 * 40);
        let delay = backoff.record_failure(now);
        assert_eq!(delay, Duration::from_secs(*secs));
        assert!(!backoff.can_auto_flush(now + Duration::from_millis(500)));
        assert!(backoff.can_auto_flush(now + delay));
    }

    backoff.record_success();
    assert_eq!(backoff.consecutive_failures(), 0);
    assert!(backoff.can_auto_flush(t0));
}

#[test]
fn write_failure_backs_off_without_busy_spin_or_silent_drop() {
    let dir = TempDirGuard::new("backoff");
    let db_path = dir.path.join("watchgame.db");

    // Initialize schema and add a trigger that aborts every insert into `samples`.
    {
        let _db = StorageDb::open(&db_path).expect("init db");
        let conn = Connection::open(&db_path).expect("open raw conn");
        conn.execute_batch(
            "CREATE TRIGGER fail_sample_insert BEFORE INSERT ON samples \
             BEGIN SELECT RAISE(ABORT, 'simulated disk full'); END;",
        )
        .expect("create fail trigger");
    }

    let handle = StorageHandle::open(&db_path).expect("open storage");
    let start_unix: i64 = 1_760_007_000;
    let start_ms = start_unix * 1000;
    let sid = handle
        .start_session("EldenRing.exe", None, Some(3030), start_unix, RenderApi::D3D12, false)
        .expect("start session");

    // Push 250 samples (> BATCH_SIZE_THRESHOLD=100). Without backoff, the writer would retry
    // synchronously on every sample past #100 (151 attempts).
    for i in 0..250 {
        handle
            .push_sample(sid, make_sample(start_ms + (i as i64) * 100, i))
            .expect("push sample");
    }
    thread::sleep(Duration::from_millis(250));
    let diag_after_burst = handle.writer_diagnostics();
    assert_eq!(diag_after_burst.flush_attempts, 1);
    assert_eq!(diag_after_burst.flush_failures, 1);
    assert_eq!(diag_after_burst.dropped_samples, 0);

    // Waiting briefly without new input must NOT spin in a tight retry loop.
    thread::sleep(Duration::from_millis(250));
    let diag_after_wait = handle.writer_diagnostics();
    assert_eq!(diag_after_wait.flush_attempts, 1);
    assert_eq!(diag_after_wait.flush_failures, 1);

    // Even when `end_session` hits a missing session while the buffer flush also fails,
    // buffered samples must remain retained instead of being cleared silently.
    let end_err = handle
        .end_session(
            999_999,
            start_unix + 30,
            30,
            None,
            None,
            None,
            SessionEndReason::UserStopped,
        )
        .expect_err("missing session under failing trigger must error");
    assert!(matches!(end_err, StorageError::Sqlite(_)));

    // Drop trigger to simulate recovery; explicit flush must persist all 250 retained samples.
    {
        let conn = Connection::open(&db_path).expect("open raw conn");
        conn.execute_batch("DROP TRIGGER fail_sample_insert;")
            .expect("drop trigger");
    }
    handle.flush().expect("recovery flush");
    let detail = handle
        .get_session_detail(sid)
        .expect("get detail")
        .expect("session exists");
    assert_eq!(detail.samples.len(), 250);
    assert_eq!(handle.writer_diagnostics().dropped_samples, 0);

    // Also verify the SessionNotFound recovery branch persists valid queued samples.
    for i in 250..255 {
        handle
            .push_sample(sid, make_sample(start_ms + (i as i64) * 100, i))
            .expect("push sample");
    }
    let missing_end = handle
        .end_session(
            999_999,
            start_unix + 35,
            35,
            None,
            None,
            None,
            SessionEndReason::UserStopped,
        )
        .expect_err("missing session must return SessionNotFound");
    assert!(matches!(missing_end, StorageError::SessionNotFound(999_999)));
    let detail_after = handle
        .get_session_detail(sid)
        .expect("get detail after")
        .expect("session exists");
    assert_eq!(detail_after.samples.len(), 255);
}

#[test]
fn prune_delete_all_and_vacuum_preserve_active_sessions_and_clean_orphans() {
    let dir = TempDirGuard::new("prune_vacuum");
    let db_path = dir.path.join("watchgame.db");
    let handle = StorageHandle::open(&db_path).expect("open storage");

    let base_ts: i64 = 1_760_010_000;
    let mut ended_ids = Vec::new();
    for idx in 0..4_i64 {
        let start_unix = base_ts + idx * 100;
        let sid = handle
            .start_session(
                format!("Game{idx}.exe"),
                None,
                Some(1000 + idx as u32),
                start_unix,
                RenderApi::D3D12,
                false,
            )
            .expect("start ended session");
        handle
            .push_sample(sid, make_sample(start_unix * 1000, idx as usize))
            .expect("push sample");
        handle
            .push_process_snapshot(sid, 500, "[]")
            .expect("push snap");
        handle
            .end_session(
                sid,
                start_unix + 10,
                10,
                Some(120.0),
                Some(90.0),
                Some(75.0),
                SessionEndReason::ProcessExited,
            )
            .expect("end session");
        ended_ids.push(sid);
    }

    // Active (unended) session must survive both prune and delete_all.
    let active_start = base_ts + 1000;
    let active_sid = handle
        .start_session(
            "ActiveGame.exe",
            None,
            Some(9999),
            active_start,
            RenderApi::Vulkan,
            false,
        )
        .expect("start active session");
    handle
        .push_sample(active_sid, make_sample(active_start * 1000, 1))
        .expect("push active sample");
    handle
        .push_process_snapshot(active_sid, 250, "[]")
        .expect("push active snap");
    handle.flush().expect("flush active");

    // prune_old_sessions(0) is a no-op.
    assert_eq!(handle.prune_old_sessions(0).expect("prune 0"), 0);
    assert_eq!(handle.storage_stats().expect("stats").session_count, 5);

    // prune_old_sessions(2) removes the oldest 2 ended sessions (0, 1), keeps 2, 3 + active.
    assert_eq!(handle.prune_old_sessions(2).expect("prune 2"), 2);
    assert!(handle.get_session_detail(ended_ids[0]).expect("d0").is_none());
    assert!(handle.get_session_detail(ended_ids[1]).expect("d1").is_none());
    assert!(handle.get_session_detail(ended_ids[2]).expect("d2").is_some());
    assert!(handle.get_session_detail(ended_ids[3]).expect("d3").is_some());
    assert!(handle.get_session_detail(active_sid).expect("da").is_some());
    assert_eq!(handle.process_snapshot_count(ended_ids[0]).expect("sn0"), 0);
    assert_eq!(handle.process_snapshot_count(ended_ids[1]).expect("sn1"), 0);
    assert_eq!(handle.process_snapshot_count(active_sid).expect("sna"), 1);

    // delete_all_sessions removes remaining ended sessions (2, 3), keeps active session intact.
    assert_eq!(handle.delete_all_sessions().expect("delete all ended"), 2);
    assert!(handle.get_session_detail(ended_ids[2]).expect("d2").is_none());
    assert!(handle.get_session_detail(ended_ids[3]).expect("d3").is_none());
    assert!(handle.get_session_detail(active_sid).expect("da").is_some());
    assert_eq!(handle.storage_stats().expect("stats").session_count, 1);

    // Disk vacuum_and_checkpoint succeeds.
    handle.vacuum_and_checkpoint().expect("disk vacuum");
    handle.shutdown();

    // Verify no orphan child rows remain in SQLite directly.
    let conn = Connection::open(&db_path).expect("open raw sqlite");
    let orphan_samples: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM samples WHERE session_id != ?1",
            params![active_sid],
            |r| r.get(0),
        )
        .expect("orphan samples");
    let orphan_snaps: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM process_snapshots WHERE session_id != ?1",
            params![active_sid],
            |r| r.get(0),
        )
        .expect("orphan snaps");
    assert_eq!(orphan_samples, 0);
    assert_eq!(orphan_snaps, 0);

    // In-memory StorageDb vacuum_and_checkpoint also succeeds safely.
    let mut mem = StorageDb::open_in_memory().expect("open mem");
    assert_eq!(mem.prune_old_sessions(0).expect("mem prune 0"), 0);
    assert_eq!(mem.delete_all_sessions().expect("mem delete all"), 0);
    mem.vacuum_and_checkpoint().expect("mem vacuum");
}

#[test]
fn legacy_sessions_table_migrates_is_benchmark_idempotently_and_persists_flag() {
    let dir = TempDirGuard::new("bench_migrate");
    let db_path = dir.path.join("legacy.db");

    // Create a pre-v2.1 database whose `sessions` table lacks `is_benchmark`.
    let start_unix: i64 = 1_760_020_000;
    let legacy_id = {
        let conn = Connection::open(&db_path).expect("create legacy db");
        conn.execute_batch(
            "CREATE TABLE schema_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO schema_meta (key, value) VALUES ('schema_version', '1');
             CREATE TABLE sessions (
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
                 end_reason TEXT
             );
             INSERT INTO sessions (exe_name, start_time, end_time, gametime_s, dx_version, avg_fps, end_reason)
             VALUES ('StarRail.exe', 1760020000, 1760020060, 60, 'D3D11', 118.5, 'user_stopped');",
        )
        .expect("seed legacy schema");
        conn.last_insert_rowid()
    };

    // First open migrates `sessions.is_benchmark` cleanly without losing existing rows.
    let handle = StorageHandle::open(&db_path).expect("open migrated db");
    let sessions = handle.list_sessions(10).expect("list sessions");
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, legacy_id);
    assert_eq!(sessions[0].exe_name, "StarRail.exe");
    assert!(!sessions[0].is_benchmark);

    // Mark and clear via StorageHandle.
    handle
        .mark_session_benchmark(legacy_id, true)
        .expect("mark benchmark true");
    let detail = handle
        .get_session_detail(legacy_id)
        .expect("get detail")
        .expect("exists");
    assert!(detail.summary.is_benchmark);

    let err = handle
        .mark_session_benchmark(999_999, true)
        .expect_err("missing session must error");
    assert!(matches!(err, StorageError::SessionNotFound(999_999)));

    let bench_sid = handle
        .start_session("cs2.exe", None, Some(42), start_unix + 100, RenderApi::D3D11, false)
        .expect("start bench session");
    handle
        .mark_session_benchmark(bench_sid, true)
        .expect("mark new session benchmark");
    handle
        .mark_session_benchmark(legacy_id, false)
        .expect("clear benchmark flag");
    handle.shutdown();

    // Reopening again must be idempotent and retain exact flags.
    let mut reopened = StorageDb::open(&db_path).expect("reopen migrated db");
    let rows = reopened.list_sessions(10).expect("list reopened");
    assert_eq!(rows.len(), 2);
    let cs2_row = rows.iter().find(|r| r.id == bench_sid).expect("cs2 row");
    let star_row = rows.iter().find(|r| r.id == legacy_id).expect("star row");
    assert!(cs2_row.is_benchmark);
    assert!(!star_row.is_benchmark);
    reopened
        .mark_session_benchmark(bench_sid, false)
        .expect("clear via StorageDb");
    assert!(
        !reopened
            .get_session_detail(bench_sid)
            .expect("detail")
            .expect("exists")
            .summary
            .is_benchmark
    );
}

#[test]
fn validate_output_path_with_ext_hardens_device_unc_and_traversal() {
    let base = std::env::temp_dir().join("wg_diag_path_test");
    assert!(validate_output_path_with_ext("json", &base.join("diag.json")).is_ok());
    assert!(validate_output_path_with_ext(".zip", &base.join("bundle.ZIP")).is_ok());
    assert!(validate_export_output_path(ExportFormat::Csv, &base.join("ok.csv")).is_ok());
    assert!(validate_output_path_with_ext("json", &base.join("sub\\..\\diag.json")).is_err());
    assert!(validate_output_path_with_ext("json", std::path::Path::new(r"\\.\pipe\evil.json")).is_err());
    assert!(validate_output_path_with_ext("json", std::path::Path::new(r"\\?\C:\tmp\evil.json")).is_err());
    assert!(validate_output_path_with_ext("zip", std::path::Path::new(r"\\server\share\out.zip")).is_err());
    assert!(validate_output_path_with_ext("json", std::path::Path::new(r"C:\ProgramData\WatchGame\diag.json")).is_err());
}
