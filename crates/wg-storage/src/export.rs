use std::borrow::Cow;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use wg_core::model::{ExportFormat, SessionDetail};

use crate::error::Result;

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

/// Export a `SessionDetail` to CSV or JSON atomically. Returns the number of exported sample rows.
pub fn export_session_detail(
    detail: &SessionDetail,
    format: ExportFormat,
    output_path: &Path,
) -> Result<usize> {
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
