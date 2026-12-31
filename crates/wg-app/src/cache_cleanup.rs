use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use wg_core::model::{CacheCleanupResult, CacheSummary};
use wg_storage::StorageHandle;

fn file_size_if_exists(path: &Path) -> u64 {
    fs::metadata(path)
        .ok()
        .filter(|m| m.is_file())
        .map_or(0, |m| m.len())
}

fn dir_size_recursive(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if let Ok(meta) = entry.metadata() {
            if meta.is_file() {
                total = total.saturating_add(meta.len());
            } else if meta.is_dir() {
                total = total.saturating_add(dir_size_recursive(&path));
            }
        }
    }
    total
}

fn is_update_temp_entry(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("watchgame_update") || lower.starts_with("watchgame-update")
}

fn list_temp_update_entries(temp_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(temp_dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            is_update_temp_entry(&name).then_some(e.path())
        })
        .collect()
}

fn entry_size(path: &Path) -> u64 {
    if path.is_dir() {
        dir_size_recursive(path)
    } else {
        file_size_if_exists(path)
    }
}

fn wal_sidecar_paths(db_path: &Path) -> (PathBuf, PathBuf) {
    let raw = db_path.as_os_str().to_string_lossy();
    (PathBuf::from(format!("{raw}-wal")), PathBuf::from(format!("{raw}-shm")))
}

pub fn compute_cache_summary(
    data_dir: &Path,
    db_path: &Path,
    session_count: u64,
) -> CacheSummary {
    let logs_dir = data_dir.join("logs");
    let updates_dir = data_dir.join("updates");
    let (wal_path, shm_path) = wal_sidecar_paths(db_path);

    let mut temp_bytes = dir_size_recursive(&updates_dir);
    for path in list_temp_update_entries(&std::env::temp_dir()) {
        temp_bytes = temp_bytes.saturating_add(entry_size(&path));
    }

    CacheSummary {
        log_bytes: dir_size_recursive(&logs_dir),
        db_bytes: file_size_if_exists(db_path),
        wal_bytes: file_size_if_exists(&wal_path).saturating_add(file_size_if_exists(&shm_path)),
        temp_bytes,
        session_count,
    }
}

fn clear_old_logs(logs_dir: &Path, today_tag: &str) -> (u64, u32) {
    let Ok(entries) = fs::read_dir(logs_dir) else {
        return (0, 0);
    };
    let mut freed = 0u64;
    let mut deleted = 0u32;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        // Never touch config.toml even if misplaced, and skip today's active rolling log files.
        if name.eq_ignore_ascii_case("config.toml") || name.contains(today_tag) {
            continue;
        }
        let size = file_size_if_exists(&path);
        if fs::remove_file(&path).is_ok() {
            freed = freed.saturating_add(size);
            deleted = deleted.saturating_add(1);
        }
    }
    (freed, deleted)
}

fn clear_updates_and_temp(data_dir: &Path, temp_dir: &Path) -> (u64, u32) {
    let mut freed = 0u64;
    let mut deleted = 0u32;

    let updates_dir = data_dir.join("updates");
    if let Ok(entries) = fs::read_dir(&updates_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let sz = entry_size(&path);
            let ok = if path.is_dir() {
                fs::remove_dir_all(&path).is_ok()
            } else {
                fs::remove_file(&path).is_ok()
            };
            if ok {
                freed = freed.saturating_add(sz);
                deleted = deleted.saturating_add(1);
            }
        }
    }

    for path in list_temp_update_entries(temp_dir) {
        let sz = entry_size(&path);
        let ok = if path.is_dir() {
            fs::remove_dir_all(&path).is_ok()
        } else {
            fs::remove_file(&path).is_ok()
        };
        if ok {
            freed = freed.saturating_add(sz);
            deleted = deleted.saturating_add(1);
        }
    }

    (freed, deleted)
}

#[allow(clippy::too_many_arguments)]
pub fn perform_cache_cleanup(
    data_dir: &Path,
    db_path: &Path,
    storage: &StorageHandle,
    clear_logs: bool,
    vacuum_db: bool,
    clear_history: bool,
    prune_keep_latest: Option<u32>,
) -> Result<CacheCleanupResult, String> {
    let before = compute_cache_summary(data_dir, db_path, 0);
    let mut freed_bytes = 0u64;
    let mut deleted_files = 0u32;
    let mut deleted_sessions = 0u64;

    if clear_logs {
        let today = Utc::now().format("%Y-%m-%d").to_string();
        let (f1, d1) = clear_old_logs(&data_dir.join("logs"), &today);
        let (f2, d2) = clear_updates_and_temp(data_dir, &std::env::temp_dir());
        freed_bytes = freed_bytes.saturating_add(f1).saturating_add(f2);
        deleted_files = deleted_files.saturating_add(d1).saturating_add(d2);
    }

    if clear_history {
        deleted_sessions = deleted_sessions.saturating_add(
            storage
                .delete_all_sessions()
                .map_err(|e| format!("清空历史会话失败: {e}"))?,
        );
    } else if let Some(keep) = prune_keep_latest {
        if keep > 0 {
            deleted_sessions = deleted_sessions.saturating_add(
                storage
                    .prune_old_sessions(keep)
                    .map_err(|e| format!("裁剪旧会话失败: {e}"))?,
            );
        }
    }

    if vacuum_db {
        storage
            .vacuum_and_checkpoint()
            .map_err(|e| format!("压缩优化数据库失败: {e}"))?;
        let after = compute_cache_summary(data_dir, db_path, 0);
        let db_before = before.db_bytes.saturating_add(before.wal_bytes);
        let db_after = after.db_bytes.saturating_add(after.wal_bytes);
        freed_bytes = freed_bytes.saturating_add(db_before.saturating_sub(db_after));
    }

    Ok(CacheCleanupResult {
        freed_bytes,
        deleted_files,
        deleted_sessions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn cleanup_skips_today_log_and_never_touches_config() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!("wg_cache_test_{}_{nanos}", std::process::id()));
        let logs = root.join("logs");
        let updates = root.join("updates");
        fs::create_dir_all(&logs).expect("mkdir logs");
        fs::create_dir_all(&updates).expect("mkdir updates");

        let cfg = root.join("config.toml");
        fs::write(&cfg, "keep=true").expect("write config");
        let today = Utc::now().format("%Y-%m-%d").to_string();
        let today_log = logs.join(format!("watchgame-daemon.{today}.log"));
        let old_log = logs.join("watchgame-daemon.2020-01-01.log");
        let old_upd = updates.join("pkg.zip");
        fs::write(&today_log, "active").expect("write today");
        fs::write(&old_log, vec![1u8; 128]).expect("write old");
        fs::write(&old_upd, vec![2u8; 64]).expect("write upd");

        let (f1, d1) = clear_old_logs(&logs, &today);
        let (f2, d2) = clear_updates_and_temp(&root, &root.join("nonexistent_temp"));
        assert_eq!((f1, d1), (128, 1));
        assert_eq!((f2, d2), (64, 1));
        assert!(cfg.exists());
        assert!(today_log.exists());
        assert!(!old_log.exists());
        assert!(!old_upd.exists());

        let _ = fs::remove_dir_all(&root);
    }
}
