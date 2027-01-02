use std::time::Instant;

use eframe::egui;

/// Automation hook: render every tab through the real UI and save PNG captures (dev/CI use).
pub struct ShotConfig {
    pub dir: std::path::PathBuf,
    pub dark: bool,
    pub settle_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShotKind {
    Plain,
    History,
    Processes,
    DarkHistory,
}

pub struct ShotState {
    pub cfg: ShotConfig,
    pub steps: Vec<(ShotKind, &'static str)>,
    pub idx: usize,
    pub step_started: Instant,
    pub requested: bool,
}

impl ShotState {
    pub fn new(cfg: ShotConfig) -> Self {
        let mut steps: Vec<(ShotKind, &'static str)> = vec![
            (ShotKind::Plain, "01_realtime.png"),
            (ShotKind::History, "02_history_report.png"),
            (ShotKind::Plain, "03_overlay_studio.png"),
            (ShotKind::Plain, "04_game_lists.png"),
            (ShotKind::Processes, "05_process_monitor.png"),
            (ShotKind::Plain, "06_settings.png"),
        ];
        if cfg.dark {
            steps.push((ShotKind::DarkHistory, "07_history_dark.png"));
        }
        Self {
            cfg,
            steps,
            idx: 0,
            step_started: Instant::now(),
            requested: false,
        }
    }
}

pub fn save_color_image_png(path: &std::path::Path, image: &egui::ColorImage) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let w = std::io::BufWriter::new(file);
    let mut enc = png::Encoder::new(w, image.size[0] as u32, image.size[1] as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    let mut bytes = Vec::with_capacity(image.pixels.len() * 4);
    for px in &image.pixels {
        bytes.extend_from_slice(&px.to_array());
    }
    writer.write_image_data(&bytes).map_err(|e| e.to_string())?;
    Ok(())
}
