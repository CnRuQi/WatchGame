use wg_core::config::{AnchorPosition, OverlayConfig, OverlayPreset, ThresholdColors};
use wg_core::model::{GpuMetrics, MetricsSnapshot, RenderApi};

pub const MIN_OVERLAY_SCALE: f32 = 0.75;
pub const MAX_OVERLAY_SCALE: f32 = 2.0;
pub const FRAME_TIME_GRAPH_CAP_MS: f32 = 50.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RgbaColor {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl RgbaColor {
    pub const TRANSPARENT: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };

    pub fn from_u8(rgba: [u8; 4]) -> Self {
        Self {
            r: rgba[0] as f32 / 255.0,
            g: rgba[1] as f32 / 255.0,
            b: rgba[2] as f32 / 255.0,
            a: rgba[3] as f32 / 255.0,
        }
    }

    pub fn with_alpha(self, a: f32) -> Self {
        Self {
            a: a.clamp(0.0, 1.0),
            ..self
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self {
            x,
            y,
            w: w.max(0.0),
            h: h.max(0.0),
        }
    }

    #[inline]
    pub fn right(self) -> f32 {
        self.x + self.w
    }

    #[inline]
    pub fn bottom(self) -> f32 {
        self.y + self.h
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RectI {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl RectI {
    pub fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right: right.max(left),
            bottom: bottom.max(top),
        }
    }

    #[inline]
    pub fn width(self) -> i32 {
        self.right.saturating_sub(self.left)
    }

    #[inline]
    pub fn height(self) -> i32 {
        self.bottom.saturating_sub(self.top)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontRole {
    Title,
    Label,
    Value,
    HeroValue,
    Small,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DrawLabel {
    pub rect: RectF,
    pub text: String,
    pub color: RgbaColor,
    pub font: FontRole,
    pub align: TextAlign,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DrawBar {
    pub rect: RectF,
    pub ratio: f32,
    pub fill: RgbaColor,
    pub track: RgbaColor,
    pub radius: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DrawDivider {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
    pub color: RgbaColor,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DrawGraph {
    pub rect: RectF,
    pub title: String,
    pub samples_ms: Vec<f32>,
    pub cap_ms: f32,
    pub line_color: RgbaColor,
    pub fill_color: RgbaColor,
    pub grid_color: RgbaColor,
    pub warn_line_ms: Option<f32>,
    pub title_color: RgbaColor,
    pub bg_color: RgbaColor,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OverlayScene {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub corner_radius: f32,
    pub bg_color: RgbaColor,
    pub border_color: RgbaColor,
    pub sheen_color: RgbaColor,
    pub accent_bar: Option<(RectF, RgbaColor)>,
    pub labels: Vec<DrawLabel>,
    pub bars: Vec<DrawBar>,
    pub dividers: Vec<DrawDivider>,
    pub graph: Option<DrawGraph>,
}

/// Clamp user-supplied overlay scale into `[0.75, 2.0]`, replacing non-finite values with `1.0`.
pub fn clamp_scale(scale: f32) -> f32 {
    if !scale.is_finite() {
        1.0
    } else {
        scale.clamp(MIN_OVERLAY_SCALE, MAX_OVERLAY_SCALE)
    }
}

/// Clamp a frame-time sample into `[0.0, cap_ms]` so spikes do not flatten the graph.
pub fn clamp_frame_time_ms(ms: f32, cap_ms: f32) -> f32 {
    let cap = if cap_ms.is_finite() && cap_ms > 0.0 {
        cap_ms
    } else {
        FRAME_TIME_GRAPH_CAP_MS
    };
    if !ms.is_finite() || ms <= 0.0 {
        0.0
    } else {
        ms.min(cap)
    }
}

/// Map an FPS reading to green/yellow/red (or muted when inactive/invalid).
pub fn fps_color(fps: f32, colors: &ThresholdColors) -> RgbaColor {
    if !fps.is_finite() || fps <= 0.0 {
        RgbaColor::from_u8(colors.color_muted)
    } else if fps >= colors.fps_good_threshold {
        RgbaColor::from_u8(colors.color_good)
    } else if fps >= colors.fps_warn_threshold {
        RgbaColor::from_u8(colors.color_warn)
    } else {
        RgbaColor::from_u8(colors.color_crit)
    }
}

/// Map a temperature reading (°C) to green/yellow/red (or muted when non-finite).
pub fn temp_color(temp_c: f32, colors: &ThresholdColors) -> RgbaColor {
    if !temp_c.is_finite() {
        RgbaColor::from_u8(colors.color_muted)
    } else if temp_c >= colors.temp_crit_c {
        RgbaColor::from_u8(colors.color_crit)
    } else if temp_c >= colors.temp_warn_c {
        RgbaColor::from_u8(colors.color_warn)
    } else {
        RgbaColor::from_u8(colors.color_good)
    }
}

/// Pick the preferred physical GPU, falling back to the first adapter if all are virtual.
pub fn select_primary_gpu(gpus: &[GpuMetrics]) -> Option<&GpuMetrics> {
    gpus.iter()
        .find(|g| !g.is_virtual)
        .or_else(|| gpus.first())
}

/// Compute clamped top-left overlay screen coordinates from a 9-grid anchor and offsets.
pub fn compute_overlay_origin(
    bounds: RectI,
    overlay_size: (i32, i32),
    anchor: AnchorPosition,
    offset_x: i32,
    offset_y: i32,
) -> (i32, i32) {
    let bw = bounds.width().max(0);
    let bh = bounds.height().max(0);
    let ow = overlay_size.0.max(0);
    let oh = overlay_size.1.max(0);

    let raw_x = match anchor {
        AnchorPosition::TopLeft | AnchorPosition::MiddleLeft | AnchorPosition::BottomLeft => {
            bounds.left.saturating_add(offset_x)
        }
        AnchorPosition::TopCenter | AnchorPosition::MiddleCenter | AnchorPosition::BottomCenter => {
            bounds
                .left
                .saturating_add((bw - ow) / 2)
                .saturating_add(offset_x)
        }
        AnchorPosition::TopRight | AnchorPosition::MiddleRight | AnchorPosition::BottomRight => {
            bounds
                .right
                .saturating_sub(ow)
                .saturating_sub(offset_x)
        }
    };

    let raw_y = match anchor {
        AnchorPosition::TopLeft | AnchorPosition::TopCenter | AnchorPosition::TopRight => {
            bounds.top.saturating_add(offset_y)
        }
        AnchorPosition::MiddleLeft | AnchorPosition::MiddleCenter | AnchorPosition::MiddleRight => {
            bounds
                .top
                .saturating_add((bh - oh) / 2)
                .saturating_add(offset_y)
        }
        AnchorPosition::BottomLeft | AnchorPosition::BottomCenter | AnchorPosition::BottomRight => {
            bounds
                .bottom
                .saturating_sub(oh)
                .saturating_sub(offset_y)
        }
    };

    let max_x = bounds.left.saturating_add((bw - ow).max(0));
    let max_y = bounds.top.saturating_add((bh - oh).max(0));

    (
        raw_x.clamp(bounds.left, max_x),
        raw_y.clamp(bounds.top, max_y),
    )
}

/// Inverse of [`compute_overlay_origin`] for persisting dragged window coordinates.
pub fn compute_offsets_from_origin(
    bounds: RectI,
    overlay_size: (i32, i32),
    anchor: AnchorPosition,
    origin_x: i32,
    origin_y: i32,
) -> (i32, i32) {
    let bw = bounds.width().max(0);
    let bh = bounds.height().max(0);
    let ow = overlay_size.0.max(0);
    let oh = overlay_size.1.max(0);

    let max_x = bounds.left.saturating_add((bw - ow).max(0));
    let max_y = bounds.top.saturating_add((bh - oh).max(0));
    let x = origin_x.clamp(bounds.left, max_x);
    let y = origin_y.clamp(bounds.top, max_y);

    let ox = match anchor {
        AnchorPosition::TopLeft | AnchorPosition::MiddleLeft | AnchorPosition::BottomLeft => {
            x.saturating_sub(bounds.left)
        }
        AnchorPosition::TopCenter | AnchorPosition::MiddleCenter | AnchorPosition::BottomCenter => {
            x.saturating_sub(bounds.left.saturating_add((bw - ow) / 2))
        }
        AnchorPosition::TopRight | AnchorPosition::MiddleRight | AnchorPosition::BottomRight => {
            bounds.right.saturating_sub(ow).saturating_sub(x)
        }
    };

    let oy = match anchor {
        AnchorPosition::TopLeft | AnchorPosition::TopCenter | AnchorPosition::TopRight => {
            y.saturating_sub(bounds.top)
        }
        AnchorPosition::MiddleLeft | AnchorPosition::MiddleCenter | AnchorPosition::MiddleRight => {
            y.saturating_sub(bounds.top.saturating_add((bh - oh) / 2))
        }
        AnchorPosition::BottomLeft | AnchorPosition::BottomCenter | AnchorPosition::BottomRight => {
            bounds.bottom.saturating_sub(oh).saturating_sub(y)
        }
    };

    (ox, oy)
}

fn format_fps(fps: f32) -> String {
    if !fps.is_finite() || fps <= 0.0 {
        "--".to_string()
    } else {
        format!("{fps:.0}")
    }
}

fn format_ms(ms: f32) -> String {
    if !ms.is_finite() || ms <= 0.0 {
        "-- ms".to_string()
    } else {
        format!("{ms:.1} ms")
    }
}

fn format_pct(pct: f32) -> String {
    if !pct.is_finite() {
        "--%".to_string()
    } else {
        format!("{:.0}%", pct.clamp(0.0, 100.0))
    }
}

fn format_temp_opt(temp: Option<f32>) -> String {
    match temp {
        Some(t) if t.is_finite() => format!("{t:.0}°C"),
        _ => "--°C".to_string(),
    }
}

fn format_clock_ghz(mhz: f32) -> String {
    if !mhz.is_finite() || mhz <= 0.0 {
        "--".to_string()
    } else {
        format!("{:.2}G", mhz / 1000.0)
    }
}

fn format_clock_mhz_opt(mhz: Option<u32>) -> String {
    match mhz {
        Some(v) if v > 0 => format!("{v}MHz"),
        _ => "--".to_string(),
    }
}

fn format_power_opt(power_w: Option<f32>) -> String {
    match power_w {
        Some(w) if w.is_finite() && w >= 0.0 => format!("{w:.0}W"),
        _ => "--W".to_string(),
    }
}

fn format_rate_kb(kb_s: f32) -> String {
    if !kb_s.is_finite() || kb_s <= 0.0 {
        "0K".to_string()
    } else if kb_s >= 1024.0 {
        format!("{:.1}M", kb_s / 1024.0)
    } else {
        format!("{kb_s:.0}K")
    }
}

fn format_gb_pair(used_mb: f32, total_mb: f32) -> String {
    if !total_mb.is_finite() || total_mb <= 0.0 {
        return "--".to_string();
    }
    let used_gb = (used_mb.max(0.0)) / 1024.0;
    let total_gb = total_mb / 1024.0;
    format!("{used_gb:.1}/{total_gb:.0}G")
}

fn format_duration(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = s.chars().take(keep).collect();
    out.push('…');
    out
}

fn base_palette(config: &OverlayConfig) -> (RgbaColor, RgbaColor, RgbaColor, RgbaColor, RgbaColor, RgbaColor) {
    let c = &config.colors;
    let bg_alpha = (if config.bg_opacity.is_finite() {
        config.bg_opacity.clamp(0.05, 1.0)
    } else {
        0.78
    }) * (c.bg_color[3] as f32 / 255.0).clamp(0.35, 1.0);
    let bg = RgbaColor::from_u8(c.bg_color).with_alpha(bg_alpha.clamp(0.05, 0.96));
    let border = RgbaColor {
        r: 0.72,
        g: 0.80,
        b: 0.92,
        a: 0.22,
    };
    let sheen = RgbaColor {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 0.045,
    };
    let text = RgbaColor::from_u8(c.color_text);
    let muted = RgbaColor::from_u8(c.color_muted);
    let accent = RgbaColor::from_u8(c.color_accent);
    (bg, border, sheen, text, muted, accent)
}

fn bar_track_color() -> RgbaColor {
    RgbaColor {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 0.11,
    }
}

fn divider_color() -> RgbaColor {
    RgbaColor {
        r: 0.72,
        g: 0.80,
        b: 0.92,
        a: 0.14,
    }
}

fn make_graph(
    rect: RectF,
    title: String,
    history: &[f32],
    accent: RgbaColor,
    muted: RgbaColor,
) -> DrawGraph {
    let samples_ms = history
        .iter()
        .map(|&v| clamp_frame_time_ms(v, FRAME_TIME_GRAPH_CAP_MS))
        .collect();
    DrawGraph {
        rect,
        title,
        samples_ms,
        cap_ms: FRAME_TIME_GRAPH_CAP_MS,
        line_color: accent,
        fill_color: accent.with_alpha(0.18),
        grid_color: RgbaColor {
            r: 0.82,
            g: 0.88,
            b: 0.96,
            a: 0.12,
        },
        warn_line_ms: Some(16.67),
        title_color: muted,
        bg_color: RgbaColor {
            r: 0.02,
            g: 0.04,
            b: 0.09,
            a: 0.32,
        },
    }
}

fn sum_network_kb(snapshot: &MetricsSnapshot) -> (f32, f32) {
    let mut down = 0.0f32;
    let mut up = 0.0f32;
    for net in &snapshot.network {
        if !net.is_virtual {
            if net.download_kb_s.is_finite() {
                down += net.download_kb_s.max(0.0);
            }
            if net.upload_kb_s.is_finite() {
                up += net.upload_kb_s.max(0.0);
            }
        }
    }
    if down == 0.0 && up == 0.0 {
        for net in &snapshot.network {
            if net.download_kb_s.is_finite() {
                down += net.download_kb_s.max(0.0);
            }
            if net.upload_kb_s.is_finite() {
                up += net.upload_kb_s.max(0.0);
            }
        }
    }
    (down, up)
}

fn max_disk_temp(snapshot: &MetricsSnapshot) -> Option<f32> {
    snapshot
        .disks
        .iter()
        .filter_map(|d| d.temp_c.filter(|t| t.is_finite()))
        .reduce(f32::max)
}

fn session_elapsed(snapshot: &MetricsSnapshot) -> Option<u64> {
    snapshot.active_session.as_ref().map(|s| s.elapsed_secs)
}

fn render_api_label(api: RenderApi) -> &'static str {
    if api == RenderApi::Unknown {
        "WAIT"
    } else {
        api.as_str()
    }
}

/// Build a complete, resolution-scaled overlay scene for the active preset.
pub fn build_scene(config: &OverlayConfig, snapshot: &MetricsSnapshot) -> OverlayScene {
    let s = clamp_scale(config.scale);
    match config.preset {
        OverlayPreset::MinimalFps => build_minimal_fps(config, snapshot, s),
        OverlayPreset::CompactBar => build_compact_bar(config, snapshot, s),
        OverlayPreset::VerticalCard => build_vertical_card(config, snapshot, s),
        OverlayPreset::MultiCoreDetailed => build_multicore_detailed(config, snapshot, s),
    }
}

fn build_minimal_fps(config: &OverlayConfig, snapshot: &MetricsSnapshot, s: f32) -> OverlayScene {
    let (bg, border, sheen, text, muted, accent) = base_palette(config);
    let show_ft = config.items.frame_time;
    let base_w = if show_ft { 126.0 } else { 78.0 };
    let base_h = 34.0;
    let width = (base_w * s).round().max(1.0) as u32;
    let height = (base_h * s).round().max(1.0) as u32;

    let fps_c = fps_color(snapshot.fps.fps, &config.colors);
    let mut labels = Vec::new();
    let mut dividers = Vec::new();

    labels.push(DrawLabel {
        rect: RectF::new(10.0 * s, 3.0 * s, 34.0 * s, 28.0 * s),
        text: format_fps(snapshot.fps.fps),
        color: fps_c,
        font: FontRole::HeroValue,
        align: TextAlign::Right,
    });
    labels.push(DrawLabel {
        rect: RectF::new(47.0 * s, 11.0 * s, 24.0 * s, 16.0 * s),
        text: "FPS".to_string(),
        color: muted,
        font: FontRole::Small,
        align: TextAlign::Left,
    });

    if show_ft {
        dividers.push(DrawDivider {
            x1: 72.0 * s,
            y1: 8.0 * s,
            x2: 72.0 * s,
            y2: 26.0 * s,
            color: divider_color(),
        });
        labels.push(DrawLabel {
            rect: RectF::new(77.0 * s, 9.0 * s, 43.0 * s, 18.0 * s),
            text: format_ms(snapshot.fps.frame_time_ms),
            color: text,
            font: FontRole::Small,
            align: TextAlign::Right,
        });
    }

    OverlayScene {
        width,
        height,
        scale: s,
        corner_radius: 7.0 * s,
        bg_color: bg,
        border_color: border,
        sheen_color: sheen,
        accent_bar: Some((RectF::new(0.0, 6.0 * s, 2.5 * s, 22.0 * s), accent)),
        labels,
        bars: Vec::new(),
        dividers,
        graph: None,
    }
}

struct BarCell {
    title: String,
    value: String,
    value_color: RgbaColor,
    base_width: f32,
}

fn build_compact_bar(config: &OverlayConfig, snapshot: &MetricsSnapshot, s: f32) -> OverlayScene {
    let (bg, border, sheen, text, muted, accent) = base_palette(config);
    let items = &config.items;
    let c = &config.colors;
    let gpu = select_primary_gpu(&snapshot.gpus);

    let mut cells: Vec<BarCell> = Vec::new();
    if items.fps {
        cells.push(BarCell {
            title: "FPS".to_string(),
            value: format_fps(snapshot.fps.fps),
            value_color: fps_color(snapshot.fps.fps, c),
            base_width: 48.0,
        });
    }
    if items.fps_1_low {
        cells.push(BarCell {
            title: "1% LOW".to_string(),
            value: format_fps(snapshot.fps.fps_1_low),
            value_color: fps_color(snapshot.fps.fps_1_low, c),
            base_width: 48.0,
        });
    }
    if items.fps_01_low {
        cells.push(BarCell {
            title: "0.1%L".to_string(),
            value: format_fps(snapshot.fps.fps_01_low),
            value_color: fps_color(snapshot.fps.fps_01_low, c),
            base_width: 46.0,
        });
    }
    if items.frame_time {
        cells.push(BarCell {
            title: "FT".to_string(),
            value: format_ms(snapshot.fps.frame_time_ms),
            value_color: text,
            base_width: 58.0,
        });
    }
    if items.cpu_usage || items.cpu_temp || items.cpu_clock || items.cpu_power {
        let mut parts = Vec::new();
        let mut val_color = text;
        if items.cpu_usage {
            parts.push(format_pct(snapshot.cpu.total_usage_pct));
        }
        if items.cpu_temp {
            if let Some(t) = snapshot.cpu.temp_c {
                val_color = temp_color(t, c);
            }
            parts.push(format_temp_opt(snapshot.cpu.temp_c));
        }
        if items.cpu_clock {
            parts.push(format_clock_ghz(snapshot.cpu.avg_clock_mhz));
        }
        if items.cpu_power {
            parts.push(format_power_opt(snapshot.cpu.power_w));
        }
        let bw = 20.0 + parts.iter().map(|p| p.len() as f32 * 6.8 + 6.0).sum::<f32>();
        cells.push(BarCell {
            title: "CPU".to_string(),
            value: parts.join(" "),
            value_color: val_color,
            base_width: bw.max(58.0),
        });
    }
    if items.cpu_pe_cores {
        let p = snapshot
            .cpu
            .p_core_usage_pct
            .map(format_pct)
            .unwrap_or_else(|| "--".to_string());
        let e = snapshot
            .cpu
            .e_core_usage_pct
            .map(format_pct)
            .unwrap_or_else(|| "--".to_string());
        cells.push(BarCell {
            title: "P/E CORE".to_string(),
            value: format!("P{p} E{e}"),
            value_color: accent,
            base_width: 82.0,
        });
    }
    if items.gpu_usage || items.gpu_temp || items.gpu_clock || items.gpu_power || items.gpu_fan {
        let mut parts = Vec::new();
        let mut val_color = text;
        if let Some(g) = gpu {
            if items.gpu_usage {
                parts.push(format_pct(g.usage_pct));
            }
            if items.gpu_temp {
                if let Some(t) = g.temp_c {
                    val_color = temp_color(t, c);
                }
                parts.push(format_temp_opt(g.temp_c));
            }
            if items.gpu_clock {
                parts.push(format_clock_mhz_opt(g.clock_mhz));
            }
            if items.gpu_power {
                parts.push(format_power_opt(g.power_w));
            }
            if items.gpu_fan {
                parts.push(
                    g.fan_pct
                        .map(format_pct)
                        .unwrap_or_else(|| "--%".to_string()),
                );
            }
        } else {
            parts.push("--".to_string());
        }
        let bw = 20.0 + parts.iter().map(|p| p.len() as f32 * 6.8 + 6.0).sum::<f32>();
        cells.push(BarCell {
            title: "GPU".to_string(),
            value: parts.join(" "),
            value_color: val_color,
            base_width: bw.max(58.0),
        });
    }
    if items.vram {
        let val = gpu
            .map(|g| format_gb_pair(g.vram_used_mb, g.vram_total_mb))
            .unwrap_or_else(|| "--".to_string());
        cells.push(BarCell {
            title: "VRAM".to_string(),
            value: val,
            value_color: text,
            base_width: 68.0,
        });
    }
    if items.ram {
        cells.push(BarCell {
            title: "RAM".to_string(),
            value: format_gb_pair(snapshot.memory.used_mb, snapshot.memory.total_mb),
            value_color: text,
            base_width: 72.0,
        });
    }
    if items.network {
        let (down, up) = sum_network_kb(snapshot);
        cells.push(BarCell {
            title: "NET".to_string(),
            value: format!("↓{} ↑{}", format_rate_kb(down), format_rate_kb(up)),
            value_color: text,
            base_width: 96.0,
        });
    }
    if items.disk_temp {
        let t = max_disk_temp(snapshot);
        cells.push(BarCell {
            title: "DISK".to_string(),
            value: format_temp_opt(t),
            value_color: t.map(|v| temp_color(v, c)).unwrap_or(muted),
            base_width: 50.0,
        });
    }
    if items.mouse_hz {
        let hz = snapshot
            .fps
            .mouse_polling_hz
            .map(|v| format!("{v}Hz"))
            .unwrap_or_else(|| "--Hz".to_string());
        cells.push(BarCell {
            title: "MOUSE".to_string(),
            value: hz,
            value_color: text,
            base_width: 56.0,
        });
    }
    if items.session_time {
        let dur = session_elapsed(snapshot)
            .map(format_duration)
            .unwrap_or_else(|| "00:00".to_string());
        cells.push(BarCell {
            title: "TIME".to_string(),
            value: dur,
            value_color: muted,
            base_width: 56.0,
        });
    }

    if cells.is_empty() {
        cells.push(BarCell {
            title: "FPS".to_string(),
            value: format_fps(snapshot.fps.fps),
            value_color: fps_color(snapshot.fps.fps, c),
            base_width: 54.0,
        });
    }

    let base_h = 42.0f32;
    let pad_l = 12.0f32;
    let pad_r = 10.0f32;
    let gap = 10.0f32;
    let graph_w = if items.frame_time_graph { 86.0 } else { 0.0 };

    let mut base_w = pad_l + pad_r;
    for (i, cell) in cells.iter().enumerate() {
        if i > 0 {
            base_w += gap;
        }
        base_w += cell.base_width;
    }
    if graph_w > 0.0 {
        base_w += gap + graph_w;
    }

    let width = (base_w * s).round().max(1.0) as u32;
    let height = (base_h * s).round().max(1.0) as u32;

    let mut labels = Vec::with_capacity(cells.len() * 2);
    let mut dividers = Vec::with_capacity(cells.len());
    let mut x = pad_l;

    for (i, cell) in cells.iter().enumerate() {
        if i > 0 {
            let dx = x - gap * 0.5;
            dividers.push(DrawDivider {
                x1: dx * s,
                y1: 9.0 * s,
                x2: dx * s,
                y2: (base_h - 9.0) * s,
                color: divider_color(),
            });
        }
        labels.push(DrawLabel {
            rect: RectF::new(x * s, 5.0 * s, cell.base_width * s, 12.0 * s),
            text: cell.title.clone(),
            color: muted,
            font: FontRole::Label,
            align: TextAlign::Left,
        });
        labels.push(DrawLabel {
            rect: RectF::new(x * s, 18.0 * s, cell.base_width * s, 18.0 * s),
            text: cell.value.clone(),
            color: cell.value_color,
            font: FontRole::Value,
            align: TextAlign::Left,
        });
        x += cell.base_width + gap;
    }

    let graph = if graph_w > 0.0 {
        let dx = x - gap * 0.5;
        dividers.push(DrawDivider {
            x1: dx * s,
            y1: 9.0 * s,
            x2: dx * s,
            y2: (base_h - 9.0) * s,
            color: divider_color(),
        });
        Some(make_graph(
            RectF::new(x * s, 7.0 * s, graph_w * s, (base_h - 14.0) * s),
            "FT".to_string(),
            &snapshot.fps.frame_time_history_ms,
            accent,
            muted,
        ))
    } else {
        None
    };

    OverlayScene {
        width,
        height,
        scale: s,
        corner_radius: 8.0 * s,
        bg_color: bg,
        border_color: border,
        sheen_color: sheen,
        accent_bar: Some((RectF::new(0.0, 8.0 * s, 3.0 * s, (base_h - 16.0) * s), accent)),
        labels,
        bars: Vec::new(),
        dividers,
        graph,
    }
}

fn build_vertical_card(config: &OverlayConfig, snapshot: &MetricsSnapshot, s: f32) -> OverlayScene {
    let (bg, border, sheen, text, muted, accent) = base_palette(config);
    let items = &config.items;
    let c = &config.colors;
    let gpu = select_primary_gpu(&snapshot.gpus);

    let base_w = 248.0f32;
    let pad = 12.0f32;
    let inner_w = base_w - pad * 2.0;

    let mut labels = Vec::new();
    let mut bars = Vec::new();
    let mut dividers = Vec::new();
    let mut graph = None;
    let mut y = 10.0f32;

    // Header
    let title = snapshot
        .active_session
        .as_ref()
        .map(|sess| truncate_chars(&sess.exe_name, 16))
        .unwrap_or_else(|| "WATCHGAME".to_string());
    labels.push(DrawLabel {
        rect: RectF::new((pad + 6.0) * s, y * s, (inner_w - 86.0) * s, 16.0 * s),
        text: title,
        color: text,
        font: FontRole::Title,
        align: TextAlign::Left,
    });
    let api_text = if items.session_time {
        if let Some(secs) = session_elapsed(snapshot) {
            format!("{} · {}", render_api_label(snapshot.fps.render_api), format_duration(secs))
        } else {
            render_api_label(snapshot.fps.render_api).to_string()
        }
    } else {
        render_api_label(snapshot.fps.render_api).to_string()
    };
    labels.push(DrawLabel {
        rect: RectF::new((base_w - pad - 86.0) * s, y * s, 86.0 * s, 16.0 * s),
        text: api_text,
        color: muted,
        font: FontRole::Small,
        align: TextAlign::Right,
    });
    y += 21.0;

    dividers.push(DrawDivider {
        x1: pad * s,
        y1: y * s,
        x2: (base_w - pad) * s,
        y2: y * s,
        color: divider_color(),
    });
    y += 8.0;

    // FPS Hero section
    if items.fps || items.fps_1_low || items.fps_01_low || items.frame_time || items.mouse_hz {
        labels.push(DrawLabel {
            rect: RectF::new(pad * s, (y + 1.0) * s, 68.0 * s, 30.0 * s),
            text: format_fps(snapshot.fps.fps),
            color: fps_color(snapshot.fps.fps, c),
            font: FontRole::HeroValue,
            align: TextAlign::Left,
        });
        labels.push(DrawLabel {
            rect: RectF::new(pad * s, (y + 28.0) * s, 44.0 * s, 12.0 * s),
            text: "FPS".to_string(),
            color: muted,
            font: FontRole::Label,
            align: TextAlign::Left,
        });

        let mut stat_rows: Vec<(String, String, RgbaColor)> = Vec::new();
        if items.fps_1_low {
            stat_rows.push((
                "1% LOW".to_string(),
                format_fps(snapshot.fps.fps_1_low),
                fps_color(snapshot.fps.fps_1_low, c),
            ));
        }
        if items.fps_01_low {
            stat_rows.push((
                "0.1% LOW".to_string(),
                format_fps(snapshot.fps.fps_01_low),
                fps_color(snapshot.fps.fps_01_low, c),
            ));
        }
        if items.frame_time {
            stat_rows.push((
                "FRAMETIME".to_string(),
                format_ms(snapshot.fps.frame_time_ms),
                text,
            ));
        }
        if items.mouse_hz {
            let hz = snapshot
                .fps
                .mouse_polling_hz
                .map(|v| format!("{v} Hz"))
                .unwrap_or_else(|| "-- Hz".to_string());
            stat_rows.push(("MOUSE".to_string(), hz, muted));
        }

        let right_x = pad + 82.0;
        let right_w = inner_w - 82.0;
        let mut sy = y;
        for (lbl, val, col) in &stat_rows {
            labels.push(DrawLabel {
                rect: RectF::new(right_x * s, sy * s, 68.0 * s, 13.0 * s),
                text: lbl.clone(),
                color: muted,
                font: FontRole::Label,
                align: TextAlign::Left,
            });
            labels.push(DrawLabel {
                rect: RectF::new((right_x + 68.0) * s, sy * s, (right_w - 68.0) * s, 13.0 * s),
                text: val.clone(),
                color: *col,
                font: FontRole::Small,
                align: TextAlign::Right,
            });
            sy += 13.5;
        }
        y = (y + 42.0).max(sy + 4.0);
    }

    if items.frame_time_graph {
        let gh = 44.0;
        graph = Some(make_graph(
            RectF::new(pad * s, y * s, inner_w * s, gh * s),
            "FT 0–50ms".to_string(),
            &snapshot.fps.frame_time_history_ms,
            accent,
            muted,
        ));
        y += gh + 9.0;
    }

    // CPU section
    let has_cpu = items.cpu_usage
        || items.cpu_temp
        || items.cpu_clock
        || items.cpu_power
        || items.cpu_pe_cores;
    if has_cpu {
        dividers.push(DrawDivider {
            x1: pad * s,
            y1: y * s,
            x2: (base_w - pad) * s,
            y2: y * s,
            color: divider_color(),
        });
        y += 6.0;
        let mut detail = Vec::new();
        if items.cpu_temp {
            detail.push(format_temp_opt(snapshot.cpu.temp_c));
        }
        if items.cpu_clock {
            detail.push(format_clock_ghz(snapshot.cpu.avg_clock_mhz));
        }
        if items.cpu_power {
            detail.push(format_power_opt(snapshot.cpu.power_w));
        }
        let temp_col = snapshot
            .cpu
            .temp_c
            .map(|t| temp_color(t, c))
            .unwrap_or(text);
        labels.push(DrawLabel {
            rect: RectF::new(pad * s, y * s, 72.0 * s, 14.0 * s),
            text: format!("CPU  {}", format_pct(snapshot.cpu.total_usage_pct)),
            color: accent,
            font: FontRole::Small,
            align: TextAlign::Left,
        });
        labels.push(DrawLabel {
            rect: RectF::new((pad + 74.0) * s, y * s, (inner_w - 74.0) * s, 14.0 * s),
            text: detail.join(" · "),
            color: if items.cpu_temp { temp_col } else { text },
            font: FontRole::Small,
            align: TextAlign::Right,
        });
        y += 16.0;
        bars.push(DrawBar {
            rect: RectF::new(pad * s, y * s, inner_w * s, 4.5 * s),
            ratio: (snapshot.cpu.total_usage_pct / 100.0).clamp(0.0, 1.0),
            fill: accent,
            track: bar_track_color(),
            radius: 2.2 * s,
        });
        y += 8.5;
        if items.cpu_pe_cores {
            let p_str = snapshot
                .cpu
                .p_core_usage_pct
                .map(format_pct)
                .unwrap_or_else(|| "--".to_string());
            let e_str = snapshot
                .cpu
                .e_core_usage_pct
                .map(format_pct)
                .unwrap_or_else(|| "--".to_string());
            labels.push(DrawLabel {
                rect: RectF::new(pad * s, y * s, inner_w * s, 13.0 * s),
                text: format!(
                    "P-Core ({}) {p_str}   ·   E-Core ({}) {e_str}",
                    snapshot.cpu.p_core_count, snapshot.cpu.e_core_count
                ),
                color: muted,
                font: FontRole::Label,
                align: TextAlign::Left,
            });
            y += 15.0;
        }
    }

    // GPU section
    let has_gpu = items.gpu_usage
        || items.gpu_temp
        || items.gpu_clock
        || items.gpu_power
        || items.gpu_fan
        || items.vram;
    if has_gpu {
        dividers.push(DrawDivider {
            x1: pad * s,
            y1: y * s,
            x2: (base_w - pad) * s,
            y2: y * s,
            color: divider_color(),
        });
        y += 6.0;
        let gpu_col = RgbaColor::from_u8(c.color_good);
        let usage = gpu.map(|g| g.usage_pct).unwrap_or(0.0);
        let mut detail = Vec::new();
        if let Some(g) = gpu {
            if items.gpu_temp {
                detail.push(format_temp_opt(g.temp_c));
            }
            if items.gpu_clock {
                detail.push(format_clock_mhz_opt(g.clock_mhz));
            }
            if items.gpu_power {
                detail.push(format_power_opt(g.power_w));
            }
            if items.gpu_fan {
                if let Some(fan) = g.fan_pct {
                    detail.push(format!("F{}", format_pct(fan)));
                }
            }
        }
        let temp_col = gpu
            .and_then(|g| g.temp_c)
            .map(|t| temp_color(t, c))
            .unwrap_or(text);
        labels.push(DrawLabel {
            rect: RectF::new(pad * s, y * s, 72.0 * s, 14.0 * s),
            text: format!("GPU  {}", format_pct(usage)),
            color: gpu_col,
            font: FontRole::Small,
            align: TextAlign::Left,
        });
        labels.push(DrawLabel {
            rect: RectF::new((pad + 74.0) * s, y * s, (inner_w - 74.0) * s, 14.0 * s),
            text: detail.join(" · "),
            color: if items.gpu_temp { temp_col } else { text },
            font: FontRole::Small,
            align: TextAlign::Right,
        });
        y += 16.0;
        bars.push(DrawBar {
            rect: RectF::new(pad * s, y * s, inner_w * s, 4.5 * s),
            ratio: (usage / 100.0).clamp(0.0, 1.0),
            fill: gpu_col,
            track: bar_track_color(),
            radius: 2.2 * s,
        });
        y += 8.5;
        if items.vram {
            let (used, total, pct) = gpu
                .map(|g| (g.vram_used_mb, g.vram_total_mb, g.vram_usage_pct))
                .unwrap_or((0.0, 0.0, 0.0));
            labels.push(DrawLabel {
                rect: RectF::new(pad * s, y * s, 56.0 * s, 13.0 * s),
                text: "VRAM".to_string(),
                color: muted,
                font: FontRole::Label,
                align: TextAlign::Left,
            });
            labels.push(DrawLabel {
                rect: RectF::new((pad + 56.0) * s, y * s, (inner_w - 56.0) * s, 13.0 * s),
                text: format!("{} ({})", format_gb_pair(used, total), format_pct(pct)),
                color: text,
                font: FontRole::Label,
                align: TextAlign::Right,
            });
            y += 15.0;
        }
    }

    // Memory / Network / Disk footer
    if items.ram || items.network || items.disk_temp {
        dividers.push(DrawDivider {
            x1: pad * s,
            y1: y * s,
            x2: (base_w - pad) * s,
            y2: y * s,
            color: divider_color(),
        });
        y += 6.0;
        if items.ram {
            labels.push(DrawLabel {
                rect: RectF::new(pad * s, y * s, 56.0 * s, 13.0 * s),
                text: "RAM".to_string(),
                color: muted,
                font: FontRole::Label,
                align: TextAlign::Left,
            });
            labels.push(DrawLabel {
                rect: RectF::new((pad + 56.0) * s, y * s, (inner_w - 56.0) * s, 13.0 * s),
                text: format!(
                    "{} ({})",
                    format_gb_pair(snapshot.memory.used_mb, snapshot.memory.total_mb),
                    format_pct(snapshot.memory.usage_pct)
                ),
                color: text,
                font: FontRole::Label,
                align: TextAlign::Right,
            });
            y += 15.0;
        }
        if items.network {
            let (down, up) = sum_network_kb(snapshot);
            labels.push(DrawLabel {
                rect: RectF::new(pad * s, y * s, 44.0 * s, 13.0 * s),
                text: "NET".to_string(),
                color: muted,
                font: FontRole::Label,
                align: TextAlign::Left,
            });
            labels.push(DrawLabel {
                rect: RectF::new((pad + 44.0) * s, y * s, (inner_w - 44.0) * s, 13.0 * s),
                text: format!("↓{}/s  ↑{}/s", format_rate_kb(down), format_rate_kb(up)),
                color: text,
                font: FontRole::Label,
                align: TextAlign::Right,
            });
            y += 15.0;
        }
        if items.disk_temp {
            let t = max_disk_temp(snapshot);
            labels.push(DrawLabel {
                rect: RectF::new(pad * s, y * s, 60.0 * s, 13.0 * s),
                text: "DISK TEMP".to_string(),
                color: muted,
                font: FontRole::Label,
                align: TextAlign::Left,
            });
            labels.push(DrawLabel {
                rect: RectF::new((pad + 60.0) * s, y * s, (inner_w - 60.0) * s, 13.0 * s),
                text: format_temp_opt(t),
                color: t.map(|v| temp_color(v, c)).unwrap_or(muted),
                font: FontRole::Label,
                align: TextAlign::Right,
            });
            y += 15.0;
        }
    }

    let base_h = (y + 8.0).max(96.0);
    let width = (base_w * s).round().max(1.0) as u32;
    let height = (base_h * s).round().max(1.0) as u32;

    OverlayScene {
        width,
        height,
        scale: s,
        corner_radius: 10.0 * s,
        bg_color: bg,
        border_color: border,
        sheen_color: sheen,
        accent_bar: Some((RectF::new(pad * s, 11.0 * s, 3.0 * s, 13.0 * s), accent)),
        labels,
        bars,
        dividers,
        graph,
    }
}

fn build_multicore_detailed(
    config: &OverlayConfig,
    snapshot: &MetricsSnapshot,
    s: f32,
) -> OverlayScene {
    let (bg, border, sheen, text, muted, accent) = base_palette(config);
    let c = &config.colors;
    let gpu = select_primary_gpu(&snapshot.gpus);
    let e_core_color = RgbaColor {
        r: 0.56,
        g: 0.68,
        b: 0.98,
        a: 1.0,
    };
    let gpu_col = RgbaColor::from_u8(c.color_good);

    let base_w = 336.0f32;
    let pad = 12.0f32;
    let inner_w = base_w - pad * 2.0;

    let mut labels = Vec::new();
    let mut bars = Vec::new();
    let mut dividers = Vec::new();
    let mut y = 10.0f32;

    // Header
    let title = snapshot
        .active_session
        .as_ref()
        .map(|sess| format!("{} · MULTI-CORE", truncate_chars(&sess.exe_name, 18)))
        .unwrap_or_else(|| "WATCHGAME · MULTI-CORE".to_string());
    labels.push(DrawLabel {
        rect: RectF::new((pad + 6.0) * s, y * s, (inner_w - 104.0) * s, 16.0 * s),
        text: title,
        color: text,
        font: FontRole::Title,
        align: TextAlign::Left,
    });
    let sess_txt = session_elapsed(snapshot)
        .map(|d| format!("{} · {}", render_api_label(snapshot.fps.render_api), format_duration(d)))
        .unwrap_or_else(|| render_api_label(snapshot.fps.render_api).to_string());
    labels.push(DrawLabel {
        rect: RectF::new((base_w - pad - 104.0) * s, y * s, 104.0 * s, 16.0 * s),
        text: sess_txt,
        color: muted,
        font: FontRole::Small,
        align: TextAlign::Right,
    });
    y += 20.0;
    dividers.push(DrawDivider {
        x1: pad * s,
        y1: y * s,
        x2: (base_w - pad) * s,
        y2: y * s,
        color: divider_color(),
    });
    y += 7.0;

    // FPS summary + inline graph
    labels.push(DrawLabel {
        rect: RectF::new(pad * s, (y + 2.0) * s, 68.0 * s, 28.0 * s),
        text: format_fps(snapshot.fps.fps),
        color: fps_color(snapshot.fps.fps, c),
        font: FontRole::HeroValue,
        align: TextAlign::Left,
    });
    labels.push(DrawLabel {
        rect: RectF::new(pad * s, (y + 30.0) * s, 102.0 * s, 12.0 * s),
        text: format!(
            "1%L {} · {}",
            format_fps(snapshot.fps.fps_1_low),
            format_ms(snapshot.fps.frame_time_ms)
        ),
        color: muted,
        font: FontRole::Label,
        align: TextAlign::Left,
    });
    let graph = Some(make_graph(
        RectF::new((pad + 108.0) * s, y * s, (inner_w - 108.0) * s, 42.0 * s),
        "FRAMETIME 0–50ms".to_string(),
        &snapshot.fps.frame_time_history_ms,
        accent,
        muted,
    ));
    y += 49.0;

    dividers.push(DrawDivider {
        x1: pad * s,
        y1: y * s,
        x2: (base_w - pad) * s,
        y2: y * s,
        color: divider_color(),
    });
    y += 7.0;

    // CPU header + total
    let cpu_header = truncate_chars(
        if snapshot.cpu.model_name.trim().is_empty() {
            "CPU"
        } else {
            snapshot.cpu.model_name.trim()
        },
        26,
    );
    labels.push(DrawLabel {
        rect: RectF::new(pad * s, y * s, 174.0 * s, 14.0 * s),
        text: cpu_header,
        color: text,
        font: FontRole::Small,
        align: TextAlign::Left,
    });
    labels.push(DrawLabel {
        rect: RectF::new((pad + 174.0) * s, y * s, (inner_w - 174.0) * s, 14.0 * s),
        text: format!(
            "{} · {} · {}",
            format_pct(snapshot.cpu.total_usage_pct),
            format_temp_opt(snapshot.cpu.temp_c),
            format_power_opt(snapshot.cpu.power_w)
        ),
        color: snapshot
            .cpu
            .temp_c
            .map(|t| temp_color(t, c))
            .unwrap_or(accent),
        font: FontRole::Small,
        align: TextAlign::Right,
    });
    y += 17.0;

    // P-Core row
    let p_pct = snapshot
        .cpu
        .p_core_usage_pct
        .unwrap_or(snapshot.cpu.total_usage_pct);
    let p_clk = snapshot
        .cpu
        .p_core_clock_mhz
        .unwrap_or(snapshot.cpu.avg_clock_mhz);
    labels.push(DrawLabel {
        rect: RectF::new(pad * s, y * s, 68.0 * s, 13.0 * s),
        text: format!("P-CORE ({})", snapshot.cpu.p_core_count),
        color: accent,
        font: FontRole::Label,
        align: TextAlign::Left,
    });
    bars.push(DrawBar {
        rect: RectF::new((pad + 70.0) * s, (y + 3.5) * s, 142.0 * s, 6.0 * s),
        ratio: (p_pct / 100.0).clamp(0.0, 1.0),
        fill: accent,
        track: bar_track_color(),
        radius: 3.0 * s,
    });
    labels.push(DrawLabel {
        rect: RectF::new((pad + 216.0) * s, y * s, (inner_w - 216.0) * s, 13.0 * s),
        text: format!("{} · {}", format_pct(p_pct), format_clock_ghz(p_clk)),
        color: text,
        font: FontRole::Label,
        align: TextAlign::Right,
    });
    y += 16.0;

    // E-Core row
    let e_pct = snapshot
        .cpu
        .e_core_usage_pct
        .unwrap_or(snapshot.cpu.total_usage_pct);
    let e_clk = snapshot
        .cpu
        .e_core_clock_mhz
        .unwrap_or(snapshot.cpu.avg_clock_mhz);
    labels.push(DrawLabel {
        rect: RectF::new(pad * s, y * s, 68.0 * s, 13.0 * s),
        text: format!("E-CORE ({})", snapshot.cpu.e_core_count),
        color: e_core_color,
        font: FontRole::Label,
        align: TextAlign::Left,
    });
    bars.push(DrawBar {
        rect: RectF::new((pad + 70.0) * s, (y + 3.5) * s, 142.0 * s, 6.0 * s),
        ratio: (e_pct / 100.0).clamp(0.0, 1.0),
        fill: e_core_color,
        track: bar_track_color(),
        radius: 3.0 * s,
    });
    labels.push(DrawLabel {
        rect: RectF::new((pad + 216.0) * s, y * s, (inner_w - 216.0) * s, 13.0 * s),
        text: format!("{} · {}", format_pct(e_pct), format_clock_ghz(e_clk)),
        color: text,
        font: FontRole::Label,
        align: TextAlign::Right,
    });
    y += 18.0;

    // Per-core mini bar grid (vertical bars simulated as horizontal fill track? We use vertical filled rect height!)
    let core_count = snapshot.cpu.per_core_usage_pct.len();
    if core_count > 0 {
        let max_h = 30.0f32;
        let gap = 2.0f32;
        let bar_w = ((inner_w - gap * (core_count.saturating_sub(1) as f32)) / core_count as f32)
            .max(2.0);
        for (idx, &usage) in snapshot.cpu.per_core_usage_pct.iter().enumerate() {
            let is_p = snapshot
                .cpu
                .per_core_is_p_core
                .get(idx)
                .copied()
                .unwrap_or(true);
            let col = if is_p { accent } else { e_core_color };
            let bx = pad + idx as f32 * (bar_w + gap);
            let ratio = if usage.is_finite() {
                (usage / 100.0).clamp(0.04, 1.0)
            } else {
                0.04
            };
            // Track background full height
            bars.push(DrawBar {
                rect: RectF::new(bx * s, y * s, bar_w * s, max_h * s),
                ratio: 0.0,
                fill: col,
                track: bar_track_color(),
                radius: 1.5 * s,
            });
            // Filled vertical bar anchored at bottom
            let fill_h = max_h * ratio;
            bars.push(DrawBar {
                rect: RectF::new(bx * s, (y + max_h - fill_h) * s, bar_w * s, fill_h * s),
                ratio: 1.0,
                fill: col,
                track: RgbaColor::TRANSPARENT,
                radius: 1.5 * s,
            });
        }
        y += max_h + 7.0;
    }

    dividers.push(DrawDivider {
        x1: pad * s,
        y1: y * s,
        x2: (base_w - pad) * s,
        y2: y * s,
        color: divider_color(),
    });
    y += 7.0;

    // GPU & VRAM
    let gpu_name = gpu
        .map(|g| truncate_chars(&g.name, 22))
        .unwrap_or_else(|| "GPU".to_string());
    let gpu_usage = gpu.map(|g| g.usage_pct).unwrap_or(0.0);
    let gpu_temp = gpu.and_then(|g| g.temp_c);
    let gpu_clk = gpu.and_then(|g| g.clock_mhz);
    let gpu_pwr = gpu.and_then(|g| g.power_w);
    labels.push(DrawLabel {
        rect: RectF::new(pad * s, y * s, 160.0 * s, 14.0 * s),
        text: gpu_name,
        color: gpu_col,
        font: FontRole::Small,
        align: TextAlign::Left,
    });
    labels.push(DrawLabel {
        rect: RectF::new((pad + 160.0) * s, y * s, (inner_w - 160.0) * s, 14.0 * s),
        text: format!(
            "{} · {} · {} · {}",
            format_pct(gpu_usage),
            format_temp_opt(gpu_temp),
            format_clock_mhz_opt(gpu_clk),
            format_power_opt(gpu_pwr)
        ),
        color: gpu_temp.map(|t| temp_color(t, c)).unwrap_or(text),
        font: FontRole::Small,
        align: TextAlign::Right,
    });
    y += 16.0;
    bars.push(DrawBar {
        rect: RectF::new(pad * s, y * s, inner_w * s, 5.0 * s),
        ratio: (gpu_usage / 100.0).clamp(0.0, 1.0),
        fill: gpu_col,
        track: bar_track_color(),
        radius: 2.5 * s,
    });
    y += 9.0;

    let (v_used, v_tot, v_pct) = gpu
        .map(|g| (g.vram_used_mb, g.vram_total_mb, g.vram_usage_pct))
        .unwrap_or((0.0, 0.0, 0.0));
    labels.push(DrawLabel {
        rect: RectF::new(pad * s, y * s, 44.0 * s, 13.0 * s),
        text: "VRAM".to_string(),
        color: muted,
        font: FontRole::Label,
        align: TextAlign::Left,
    });
    bars.push(DrawBar {
        rect: RectF::new((pad + 48.0) * s, (y + 3.5) * s, 152.0 * s, 5.0 * s),
        ratio: (v_pct / 100.0).clamp(0.0, 1.0),
        fill: gpu_col.with_alpha(0.78),
        track: bar_track_color(),
        radius: 2.5 * s,
    });
    labels.push(DrawLabel {
        rect: RectF::new((pad + 206.0) * s, y * s, (inner_w - 206.0) * s, 13.0 * s),
        text: format_gb_pair(v_used, v_tot),
        color: text,
        font: FontRole::Label,
        align: TextAlign::Right,
    });
    y += 16.0;

    // RAM + NET + DISK
    dividers.push(DrawDivider {
        x1: pad * s,
        y1: y * s,
        x2: (base_w - pad) * s,
        y2: y * s,
        color: divider_color(),
    });
    y += 6.0;

    let (net_down, net_up) = sum_network_kb(snapshot);
    let (disk_r, disk_w) = snapshot
        .disks
        .iter()
        .fold((0.0f32, 0.0f32), |(r, w), d| (r + d.read_mb_s.max(0.0), w + d.write_mb_s.max(0.0)));
    let disk_t = max_disk_temp(snapshot);

    labels.push(DrawLabel {
        rect: RectF::new(pad * s, y * s, 152.0 * s, 13.0 * s),
        text: format!(
            "RAM {} ({})",
            format_gb_pair(snapshot.memory.used_mb, snapshot.memory.total_mb),
            format_pct(snapshot.memory.usage_pct)
        ),
        color: text,
        font: FontRole::Label,
        align: TextAlign::Left,
    });
    labels.push(DrawLabel {
        rect: RectF::new((pad + 154.0) * s, y * s, (inner_w - 154.0) * s, 13.0 * s),
        text: format!("NET ↓{}/s ↑{}/s", format_rate_kb(net_down), format_rate_kb(net_up)),
        color: muted,
        font: FontRole::Label,
        align: TextAlign::Right,
    });
    y += 15.0;

    labels.push(DrawLabel {
        rect: RectF::new(pad * s, y * s, 180.0 * s, 13.0 * s),
        text: format!("DISK R {disk_r:.1}MB/s · W {disk_w:.1}MB/s"),
        color: muted,
        font: FontRole::Label,
        align: TextAlign::Left,
    });
    labels.push(DrawLabel {
        rect: RectF::new((pad + 180.0) * s, y * s, (inner_w - 180.0) * s, 13.0 * s),
        text: format_temp_opt(disk_t),
        color: disk_t.map(|t| temp_color(t, c)).unwrap_or(muted),
        font: FontRole::Label,
        align: TextAlign::Right,
    });
    y += 18.0;

    let base_h = (y + 6.0).max(200.0);
    let width = (base_w * s).round().max(1.0) as u32;
    let height = (base_h * s).round().max(1.0) as u32;

    OverlayScene {
        width,
        height,
        scale: s,
        corner_radius: 10.0 * s,
        bg_color: bg,
        border_color: border,
        sheen_color: sheen,
        accent_bar: Some((RectF::new(pad * s, 11.0 * s, 3.0 * s, 13.0 * s), accent)),
        labels,
        bars,
        dividers,
        graph,
    }
}
