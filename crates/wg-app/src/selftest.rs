use std::fs;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::Utc;
use crossbeam_channel::unbounded;
use wg_core::handle::current_process_handle_count;
use wg_core::model::{ExportFormat, RenderApi, SessionEndReason, SessionSampleRow};
use wg_fps::{SessionEvent, SessionManager};
use wg_sensors::{ProcessScanner, SensorEngine, SensorEngineConfig};
use wg_storage::{StorageDb, StorageHandle};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn unique_temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "WatchGame_selftest_{tag}_{}_{nanos}",
        std::process::id()
    ))
}

pub fn run_selftest(mode: &str, iterations: usize) -> i32 {
    let res = match mode {
        "sensors" => selftest_sensors(),
        "handles" => selftest_handles(iterations.max(1)),
        "session-kill" => selftest_session_kill(),
        "storage" => selftest_storage(),
        other => Err(format!(
            "unknown --selftest mode '{other}' (expected sensors | handles | session-kill | storage)"
        )),
    };

    match res {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("SELFTEST FAILED [{mode}]: {err}");
            1
        }
    }
}

fn selftest_sensors() -> Result<(), String> {
    let engine = SensorEngine::new(SensorEngineConfig::default());
    let _baseline = engine.poll_once_sync();
    thread::sleep(Duration::from_millis(250));
    let snap = engine.poll_once_sync();

    let json = serde_json::to_string_pretty(&snap)
        .map_err(|e| format!("failed to serialize snapshot JSON: {e}"))?;
    println!("{json}");

    if snap.cpu.model_name.trim().is_empty() || snap.cpu.model_name == "Unknown CPU" {
        return Err(format!("invalid CPU model name: '{}'", snap.cpu.model_name));
    }
    if snap.cpu.per_core_usage_pct.is_empty() {
        return Err("CPU per-core usage vector is empty".to_string());
    }
    if snap.cpu.p_core_count == 0 && snap.cpu.e_core_count == 0 {
        return Err("CPU P/E core topology counts are both zero".to_string());
    }
    if snap.gpus.is_empty() {
        return Err("no real GPU detected after virtual adapter filtering".to_string());
    }
    if snap.gpus.iter().any(|g| g.is_virtual) {
        return Err("virtual GPU leaked into real GPU list".to_string());
    }
    // Check deduplication by lowercase trimmed GPU name.
    let mut seen_names = std::collections::HashSet::new();
    for g in &snap.gpus {
        let key = g.name.trim().to_ascii_lowercase();
        if !seen_names.insert(key) {
            return Err(format!("duplicate GPU entry detected: '{}'", g.name));
        }
    }
    if snap.memory.total_mb <= 1024.0 {
        return Err(format!(
            "implausible total RAM: {:.1} MB",
            snap.memory.total_mb
        ));
    }
    if snap.disks.is_empty() {
        return Err("no disks detected".to_string());
    }
    if snap
        .network
        .iter()
        .any(|n| !n.download_kb_s.is_finite() || !n.upload_kb_s.is_finite())
    {
        return Err("non-finite network throughput detected".to_string());
    }

    println!(
        "SELFTEST SENSORS OK: cpu='{}' P={} E={} gpus={} ram={:.0}/{:.0}MB disks={} net={}",
        snap.cpu.model_name,
        snap.cpu.p_core_count,
        snap.cpu.e_core_count,
        snap.gpus.len(),
        snap.memory.used_mb,
        snap.memory.total_mb,
        snap.disks.len(),
        snap.network.len()
    );
    Ok(())
}

fn selftest_handles(iterations: usize) -> Result<(), String> {
    let engine = SensorEngine::new(SensorEngineConfig::default());
    let mut scanner = ProcessScanner::new();

    // Warm up caches, lazily loaded DLLs (NVML/NVAPI/DXGI), and disk handles.
    for _ in 0..3 {
        let _ = engine.poll_once_sync();
        let _ = scanner.scan_top(30);
    }

    let before = current_process_handle_count();
    let start = Instant::now();
    for _ in 0..iterations {
        let _ = engine.poll_once_sync();
        let top = scanner.scan_top(30);
        if top.is_empty() {
            return Err("ProcessScanner::scan_top(30) returned empty list".to_string());
        }
    }
    let elapsed_ms = start.elapsed().as_millis();
    let after = current_process_handle_count();
    let delta = after as i64 - before as i64;

    let report = serde_json::json!({
        "test": "handles",
        "iterations": iterations,
        "elapsed_ms": elapsed_ms,
        "before": before,
        "after": after,
        "delta": delta,
        "threshold": 5
    });
    println!("{report}");
    println!("before={before} after={after} delta={delta} iterations={iterations} elapsed_ms={elapsed_ms}");

    if delta > 5 {
        return Err(format!(
            "handle leak exceeded threshold: before={before}, after={after}, delta={delta} (> 5)"
        ));
    }
    Ok(())
}

fn selftest_session_kill() -> Result<(), String> {
    let temp_dir = unique_temp_dir("session_kill");
    fs::create_dir_all(&temp_dir).map_err(|e| format!("create temp dir failed: {e}"))?;
    let db_path = temp_dir.join("session_kill.db");

    let result = (|| -> Result<(), String> {
        let storage = StorageHandle::open_with_path(&db_path)
            .map_err(|e| format!("open temp storage failed: {e}"))?;
        let (event_tx, event_rx) = unbounded::<SessionEvent>();
        let mut manager = SessionManager::new(event_tx);

        // Warm up handle baseline after SQLite writer thread and channels are established.
        let handles_before = current_process_handle_count();

        let mut child = Command::new("cmd")
            .args(["/c", "ping", "-n", "30", "127.0.0.1", ">nul"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("failed to spawn test child process: {e}"))?;
        let pid = child.id();

        let started_unix = Utc::now().timestamp();
        let db_id = storage
            .start_session(
                "ping-selftest.exe",
                None,
                Some(pid),
                started_unix,
                RenderApi::Unknown,
                true,
            )
            .map_err(|e| format!("storage.start_session failed: {e}"))?;

        let info = manager
            .start_session(pid, "ping-selftest.exe", None, RenderApi::Unknown, true)
            .map_err(|e| format!("SessionManager::start_session failed: {e}"))?;
        manager.set_active_session_id(db_id);

        // Drain the Started event.
        let _ = event_rx.recv_timeout(Duration::from_millis(500));

        thread::sleep(Duration::from_millis(300));

        let kill_issued = Instant::now();
        let kill_status = Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("failed to execute taskkill: {e}"))?;
        if !kill_status.success() {
            return Err(format!("taskkill failed with status {kill_status}"));
        }

        let ended_event = loop {
            let rem = Duration::from_millis(1000).saturating_sub(kill_issued.elapsed());
            if rem.is_zero() {
                return Err("timed out (>1000ms) waiting for SessionEvent::Ended".to_string());
            }
            match event_rx.recv_timeout(rem) {
                Ok(SessionEvent::Ended {
                    end_time_unix,
                    duration_s,
                    end_reason,
                    avg_fps,
                    low1_fps,
                    low01_fps,
                    ..
                }) => {
                    break (
                        end_time_unix,
                        duration_s,
                        end_reason,
                        avg_fps,
                        low1_fps,
                        low01_fps,
                    );
                }
                Ok(SessionEvent::Started(_)) => continue,
                Err(_) => {
                    return Err("timed out waiting for SessionEvent::Ended".to_string());
                }
            }
        };
        let detect_ms = kill_issued.elapsed().as_millis();

        let (end_time_unix, duration_s, end_reason, avg_fps, low1_fps, low01_fps) = ended_event;
        if end_reason != SessionEndReason::ProcessExited {
            return Err(format!(
                "expected end_reason=process_exited, got {:?}",
                end_reason
            ));
        }

        manager.reap_ended();
        let _ = child.wait();
        drop(child);

        storage
            .end_session(
                db_id,
                end_time_unix,
                duration_s as i64,
                Some(avg_fps),
                Some(low1_fps),
                Some(low01_fps),
                end_reason,
            )
            .map_err(|e| format!("storage.end_session failed: {e}"))?;

        let detail = storage
            .get_session_detail(db_id)
            .map_err(|e| format!("storage.get_session_detail failed: {e}"))?
            .ok_or_else(|| "saved session row missing".to_string())?;

        if detail.summary.end_time_unix.is_none() {
            return Err("DB end_time is NULL after ProcessExited".to_string());
        }
        if detail.summary.end_reason != Some(SessionEndReason::ProcessExited) {
            return Err(format!(
                "DB end_reason mismatch: {:?}",
                detail.summary.end_reason
            ));
        }

        drop(manager);
        let handles_after = current_process_handle_count();
        let delta = handles_after as i64 - handles_before as i64;
        storage.shutdown();

        let report = serde_json::json!({
            "test": "session-kill",
            "session_id": info.session_id,
            "db_id": db_id,
            "pid": pid,
            "detect_ms": detect_ms,
            "end_reason": end_reason.as_str(),
            "before": handles_before,
            "after": handles_after,
            "delta": delta,
        });
        println!("{report}");
        println!(
            "detect_ms={detect_ms} end_reason={} before={handles_before} after={handles_after} delta={delta}",
            end_reason.as_str()
        );

        if detect_ms >= 1000 {
            return Err(format!(
                "process exit detection too slow: {detect_ms}ms (>= 1000ms)"
            ));
        }
        if delta > 5 {
            return Err(format!(
                "handle leak during session-kill: before={handles_before}, after={handles_after}, delta={delta}"
            ));
        }
        Ok(())
    })();

    let _ = fs::remove_dir_all(&temp_dir);
    result
}

fn selftest_storage() -> Result<(), String> {
    let temp_dir = unique_temp_dir("storage");
    fs::create_dir_all(&temp_dir).map_err(|e| format!("create temp dir failed: {e}"))?;
    let db_path = temp_dir.join("bench.db");
    let csv_path = temp_dir.join("session.csv");
    let json_path = temp_dir.join("session.json");

    let result = (|| -> Result<(), String> {
        let total_start = Instant::now();
        let storage = StorageHandle::open_with_path(&db_path)
            .map_err(|e| format!("open temp db failed: {e}"))?;

        let base_ts = Utc::now().timestamp();
        let session_id = storage
            .start_session(
                "SelftestGame.exe",
                Some(r"C:\Games\SelftestGame.exe".to_string()),
                Some(4242),
                base_ts,
                RenderApi::D3D12,
                true,
            )
            .map_err(|e| format!("start_session failed: {e}"))?;

        const SAMPLE_COUNT: usize = 10_000;
        let write_start = Instant::now();
        for i in 0..SAMPLE_COUNT {
            let phase = (i as f32) * 0.05;
            let fps = 90.0 + phase.sin() * 20.0;
            let sample = SessionSampleRow {
                ts_unix_ms: base_ts * 1000 + (i as i64) * 100,
                fps,
                frame_time_ms: 1000.0 / fps,
                fps_1_low: fps - 12.0,
                fps_01_low: fps - 20.0,
                cpu_usage_pct: 38.0 + phase.cos() * 10.0,
                cpu_temp_c: Some(68.0 + phase.sin() * 4.0),
                cpu_clock_mhz: 4200.0,
                cpu_power_w: Some(42.0),
                gpu_usage_pct: 84.0 + phase.sin() * 8.0,
                gpu_temp_c: Some(71.0 + phase.cos() * 3.0),
                gpu_clock_mhz: Some(1860),
                gpu_power_w: Some(105.0),
                vram_used_mb: 4820.0,
                ram_used_mb: 11200.0,
                disk_temp_c: Some(43.0),
                net_down_kb_s: 120.0,
                net_up_kb_s: 34.0,
                mouse_polling_hz: Some(1000),
            };
            storage
                .push_sample(session_id, sample)
                .map_err(|e| format!("push_sample #{i} failed: {e}"))?;
        }
        storage
            .end_session(
                session_id,
                base_ts + 1000,
                1000,
                Some(90.0),
                Some(78.0),
                Some(70.0),
                SessionEndReason::UserStopped,
            )
            .map_err(|e| format!("end_session failed: {e}"))?;
        let write_ms = write_start.elapsed().as_millis();

        let csv_rows = storage
            .export_session(session_id, ExportFormat::Csv, &csv_path)
            .map_err(|e| format!("export CSV failed: {e}"))?;
        let json_rows = storage
            .export_session(session_id, ExportFormat::Json, &json_path)
            .map_err(|e| format!("export JSON failed: {e}"))?;

        let csv_bytes = fs::metadata(&csv_path)
            .map_err(|e| format!("stat exported CSV failed: {e}"))?
            .len();
        let json_bytes = fs::metadata(&json_path)
            .map_err(|e| format!("stat exported JSON failed: {e}"))?
            .len();

        let csv_text =
            fs::read_to_string(&csv_path).map_err(|e| format!("read exported CSV failed: {e}"))?;
        let csv_lines = csv_text.lines().count();
        if csv_rows != SAMPLE_COUNT || csv_bytes == 0 || csv_lines != SAMPLE_COUNT + 1 {
            return Err(format!(
                "CSV export mismatch: rows={csv_rows}, bytes={csv_bytes}, lines={csv_lines} (expected {} rows / {} lines)",
                SAMPLE_COUNT,
                SAMPLE_COUNT + 1
            ));
        }

        let json_text = fs::read_to_string(&json_path)
            .map_err(|e| format!("read exported JSON failed: {e}"))?;
        let parsed: serde_json::Value =
            serde_json::from_str(&json_text).map_err(|e| format!("invalid exported JSON: {e}"))?;
        let json_sample_len = parsed
            .get("samples")
            .and_then(|v| v.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        if json_rows != SAMPLE_COUNT || json_bytes == 0 || json_sample_len != SAMPLE_COUNT {
            return Err(format!(
                "JSON export mismatch: rows={json_rows}, bytes={json_bytes}, samples={json_sample_len}"
            ));
        }

        // Simulate crash orphan session row directly via StorageDb and verify recovery on reopen.
        let orphan_id = storage
            .start_session(
                "OrphanGame.exe",
                None,
                Some(9999),
                base_ts + 2000,
                RenderApi::Vulkan,
                true,
            )
            .map_err(|e| format!("start orphan session failed: {e}"))?;
        storage.flush().map_err(|e| format!("flush failed: {e}"))?;
        storage.shutdown();

        let reopened =
            StorageDb::open(&db_path).map_err(|e| format!("reopen db for recovery failed: {e}"))?;
        let recovered = reopened.recovered_orphan_count();
        let orphan_detail = reopened
            .get_session_detail(orphan_id)
            .map_err(|e| format!("read orphan detail failed: {e}"))?
            .ok_or_else(|| "orphan session row missing after recovery".to_string())?;
        if recovered < 1 || orphan_detail.summary.end_reason != Some(SessionEndReason::RecoveredAfterCrash) {
            return Err(format!(
                "orphan recovery failed: recovered={recovered}, end_reason={:?}",
                orphan_detail.summary.end_reason
            ));
        }
        let stats = reopened
            .detailed_stats()
            .map_err(|e| format!("detailed_stats failed: {e}"))?;
        let total_ms = total_start.elapsed().as_millis();

        let report = serde_json::json!({
            "test": "storage",
            "samples": SAMPLE_COUNT,
            "write_ms": write_ms,
            "total_ms": total_ms,
            "csv_rows": csv_rows,
            "csv_bytes": csv_bytes,
            "csv_lines": csv_lines,
            "json_rows": json_rows,
            "json_bytes": json_bytes,
            "db_bytes": stats.stats.db_size_bytes,
            "wal_bytes": stats.wal_size_bytes,
            "recovered_orphans": recovered,
        });
        println!("{report}");
        println!(
            "SELFTEST STORAGE OK: samples={SAMPLE_COUNT} write_ms={write_ms} total_ms={total_ms} csv={csv_bytes}B({csv_rows}r) json={json_bytes}B({json_rows}r) recovered={recovered}"
        );
        Ok(())
    })();

    let _ = fs::remove_dir_all(&temp_dir);
    result
}
