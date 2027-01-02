use std::borrow::Cow;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use wg_core::model::{ExportFormat, SessionDetail};

use crate::error::{Result, StorageError};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

const CSV_HEADER: &str = "session_id,exe_name,exe_path,render_api,ts_unix_ms,t_offset_ms,fps,frame_time_ms,fps_1_low,fps_01_low,cpu_usage_pct,cpu_temp_c,cpu_clock_mhz,cpu_power_w,gpu_usage_pct,gpu_temp_c,gpu_clock_mhz,gpu_power_w,vram_used_mb,ram_used_mb,net_down_kb_s,net_up_kb_s\n";

/// Escape a single CSV field according to RFC 4180.
pub fn csv_escape(field: &str) -> Cow<'_, str> {
    if field.contains([',', '"', '\r', '\n']) {
        let mut escaped = String::with_capacity(field.len() + 2);
        escaped.push('"');
        for ch in field.chars() {
            if ch == '"' {
                escaped.push('"');
            }
            escaped.push(ch);
        }
        escaped.push('"');
        Cow::Owned(escaped)
    } else {
        Cow::Borrowed(field)
    }
}

fn push_opt_f32(out: &mut String, value: Option<f32>) {
    if let Some(v) = value {
        use std::fmt::Write as _;
        let _ = write!(out, "{v:.3}");
    }
}

fn push_opt_u32(out: &mut String, value: Option<u32>) {
    if let Some(v) = value {
        use std::fmt::Write as _;
        let _ = write!(out, "{v}");
    }
}

/// Render a full session into RFC 4180 UTF-8 CSV bytes.
pub fn render_csv(detail: &SessionDetail) -> String {
    use std::fmt::Write as _;

    let summary = &detail.summary;
    let exe_name_escaped = csv_escape(&summary.exe_name);
    let exe_path_escaped = csv_escape(summary.exe_path.as_deref().unwrap_or(""));
    let api_escaped = csv_escape(summary.render_api.as_str());
    let start_ms = summary.start_time_unix.saturating_mul(1000);

    let mut out = String::with_capacity(CSV_HEADER.len() + detail.samples.len().saturating_mul(160));
    out.push_str(CSV_HEADER);

    for s in &detail.samples {
        let t_offset_ms = s.ts_unix_ms.saturating_sub(start_ms).max(0);
        let _ = write!(
            out,
            "{},{},{},{},{},{},{:.3},{:.3},{:.3},{:.3},{:.3},",
            summary.id,
            exe_name_escaped,
            exe_path_escaped,
            api_escaped,
            s.ts_unix_ms,
            t_offset_ms,
            s.fps,
            s.frame_time_ms,
            s.fps_1_low,
            s.fps_01_low,
            s.cpu_usage_pct,
        );
        push_opt_f32(&mut out, s.cpu_temp_c);
        let _ = write!(out, ",{:.3},", s.cpu_clock_mhz);
        push_opt_f32(&mut out, s.cpu_power_w);
        let _ = write!(out, ",{:.3},", s.gpu_usage_pct);
        push_opt_f32(&mut out, s.gpu_temp_c);
        out.push(',');
        push_opt_u32(&mut out, s.gpu_clock_mhz);
        out.push(',');
        push_opt_f32(&mut out, s.gpu_power_w);
        let _ = writeln!(
            out,
            ",{:.3},{:.3},{:.3},{:.3}",
            s.vram_used_mb, s.ram_used_mb, s.net_down_kb_s, s.net_up_kb_s,
        );
    }

    out
}

/// Atomically write `bytes` to `output_path` via same-directory temp file, `sync_all`, and rename.
pub fn write_file_atomic(output_path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = output_path.parent().unwrap_or_else(|| Path::new("."));
    if !parent.as_os_str().is_empty() {
        fs::create_dir_all(parent)?;
    }

    let file_name = output_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("export.dat");
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = parent.join(format!(
        ".{file_name}.{}.{stamp}.{seq}.tmp",
        std::process::id()
    ));

    let write_res = (|| -> std::io::Result<()> {
        let mut file = File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, output_path)
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    Ok(())
}

/// Validate an export or diagnostic output destination before creating or overwriting any file.
///
/// Export and diagnostic IPC handlers may run elevated; restrict output paths to absolute local
/// drive paths with the expected extension, rejecting device/UNC prefixes, `..` traversal, and
/// Windows system/program directories.
pub fn validate_output_path_with_ext(expected_ext: &str, output_path: &Path) -> Result<()> {
    let expected = expected_ext.trim_start_matches('.');
    let raw = output_path.to_string_lossy();
    if raw.starts_with(r"\\.\") || raw.starts_with(r"\\?\") || raw.starts_with(r"\\") {
        return Err(StorageError::InvalidArgument(
            "导出路径不能使用设备路径或远程 UNC 路径".to_string(),
        ));
    }
    if !output_path.is_absolute() {
        return Err(StorageError::InvalidArgument(
            "导出路径必须是绝对路径".to_string(),
        ));
    }
    if output_path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(StorageError::InvalidArgument(
            "导出路径不能包含上级目录跳转 (..)".to_string(),
        ));
    }
    let ext = output_path
        .extension()
        .map(|e| e.to_string_lossy().to_string())
        .unwrap_or_default();
    if !ext.eq_ignore_ascii_case(expected) {
        return Err(StorageError::InvalidArgument(format!(
            "导出文件扩展名必须为 .{expected}"
        )));
    }
    let path_str = raw.replace('/', "\\").to_lowercase();
    let mut forbidden: Vec<String> = Vec::new();
    if let Some(root) = std::env::var_os("SystemDrive").or_else(|| std::env::var_os("SystemRoot").map(|w| {
        let s = w.to_string_lossy().to_string();
        s.chars().take(3).collect::<String>().into()
    })) {
        let drive = root.to_string_lossy().replace('/', "\\");
        let drive = drive.trim_end_matches('\\').to_string();
        for sub in ["\\windows", "\\program files", "\\program files (x86)", "\\programdata"] {
            forbidden.push(format!("{drive}{sub}"));
        }
    }
    forbidden.extend([
        "c:\\windows".to_string(),
        "c:\\program files".to_string(),
        "c:\\program files (x86)".to_string(),
        "c:\\programdata".to_string(),
    ]);
    for f in &forbidden {
        if path_str == *f || path_str.starts_with(&format!("{f}\\")) {
            return Err(StorageError::InvalidArgument(
                "导出路径不能位于系统或程序安装目录内".to_string(),
            ));
        }
    }
    Ok(())
}

/// Validate a session export destination before any file is created or overwritten.
pub fn validate_export_output_path(format: ExportFormat, output_path: &Path) -> Result<()> {
    validate_output_path_with_ext(format.extension(), output_path)
}

pub fn export_session_detail(
    detail: &SessionDetail,
    format: ExportFormat,
    output_path: &Path,
) -> Result<usize> {
    validate_export_output_path(format, output_path)?;
    match format {
        ExportFormat::Csv => {
            let csv = render_csv(detail);
            write_file_atomic(output_path, csv.as_bytes())?;
        }
        ExportFormat::Json => {
            let json = serde_json::to_vec_pretty(detail)?;
            write_file_atomic(output_path, &json)?;
        }
    }
    Ok(detail.samples.len())
}

#[cfg(test)]
mod export_path_tests {
    use super::*;

    #[test]
    fn export_path_rejects_traversal_extensions_and_system_dirs() {
        let base = std::env::temp_dir().join("wg_export_path_test");
        assert!(validate_export_output_path(ExportFormat::Csv, &base.join("ok.csv")).is_ok());
        assert!(validate_export_output_path(ExportFormat::Json, &base.join("ok.JSON")).is_ok());
        assert!(validate_export_output_path(ExportFormat::Csv, &base.join("bad.json")).is_err());
        assert!(validate_export_output_path(ExportFormat::Csv, &base.join("run.bat")).is_err());
        assert!(validate_export_output_path(ExportFormat::Csv, Path::new("relative.csv")).is_err());
        assert!(validate_export_output_path(
            ExportFormat::Csv,
            Path::new(r"C:\Windows\System32\evil.csv")
        )
        .is_err());
        assert!(validate_export_output_path(
            ExportFormat::Json,
            Path::new(r"c:\Program Files\WatchGame\evil.json")
        )
        .is_err());
    }
}
