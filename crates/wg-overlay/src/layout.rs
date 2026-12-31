use wg_core::config::{
    AnchorPosition, OverlayConfig, OverlayPreset, TextEdgeStyle, ThresholdColors,
};
use wg_core::model::{EtwStatus, GpuMetrics, MetricsSnapshot, RenderApi, WeatherInfo};

pub const MIN_OVERLAY_SCALE: f32 = 0.75;
pub const MAX_OVERLAY_SCALE: f32 = 2.0;
pub const MIN_FONT_SIZE_DELTA: f32 = -3.0;
pub const MAX_FONT_SIZE_DELTA: f32 = 6.0;
pub const MIN_FONT_PX: f32 = 7.5;
pub const MIN_OVERLAY_OFFSET: f32 = 0.0;
pub const MAX_OVERLAY_OFFSET: f32 = 600.0;
pub const FRAME_TIME_GRAPH_CAP_MS: f32 = 50.0;
pub const EDGE_SNAP_DISTANCE_PX: f32 = 12.0;
const MAX_BAR_GRID_CORES: usize = 32;

// High-contrast semantic tokens aligned with study_overlay_ui.md §2.1.A.
const TAG_FPS_U8: [u8; 4] = [251, 191, 36, 255]; // #FBBF24
const TAG_CPU_U8: [u8; 4] = [56, 189, 248, 255]; // #38BDF8
const TAG_ECORE_U8: [u8; 4] = [129, 140, 248, 255]; // #818CF8
const TAG_GPU_U8: [u8; 4] = [52, 211, 153, 255]; // #34D399
const TAG_VRAM_U8: [u8; 4] = [192, 132, 252, 255]; // #C084FC
const TAG_RAM_U8: [u8; 4] = [244, 114, 182, 255]; // #F472B6
const TAG_NET_U8: [u8; 4] = [96, 165, 250, 255]; // #60A5FA
const TAG_DISK_U8: [u8; 4] = [253, 186, 116, 255]; // #FDBA74
const TAG_WEATHER_U8: [u8; 4] = [125, 211, 252, 255]; // #7DD3FC
const TEXT_UNIT_U8: [u8; 4] = [203, 213, 225, 255]; // #CBD5E1
const STATE_WARN_U8: [u8; 4] = [250, 204, 21, 255]; // #FACC15
const STATE_CRIT_U8: [u8; 4] = [248, 113, 113, 255]; // #F87171
const BG_GRAPH_U8: [u8; 4] = [6, 9, 15, 166]; // #06090F @ 65%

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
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

/// Which monitor edges a floating overlay window is snapped flush against.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Edges {
    pub left: bool,
    pub top: bool,
    pub right: bool,
    pub bottom: bool,
}

impl Edges {
    #[inline]
    pub fn any(self) -> bool {
        self.left || self.top || self.right || self.bottom
    }
}

/// Snap `proposed` flush to any edge of `bounds` it crosses or comes within `distance` pixels of.
pub fn snap_rect_to_bounds(proposed: RectI, bounds: RectI, distance: i32) -> (RectI, Edges) {
    let dist = distance.max(0);
    let (left, right, flush_left, flush_right) =
        snap_axis((proposed.left, proposed.right), (bounds.left, bounds.right), dist);
    let (top, bottom, flush_top, flush_bottom) =
        snap_axis((proposed.top, proposed.bottom), (bounds.top, bounds.bottom), dist);
    (
        RectI::new(left, top, right, bottom),
        Edges {
            left: flush_left,
            top: flush_top,
            right: flush_right,
            bottom: flush_bottom,
        },
    )
}

fn snap_axis(span: (i32, i32), bounds: (i32, i32), distance: i32) -> (i32, i32, bool, bool) {
    let (low, high) = span;
    let length = high.saturating_sub(low).max(0);
    if length > bounds.1.saturating_sub(bounds.0) || low <= bounds.0.saturating_add(distance) {
        (bounds.0, bounds.0.saturating_add(length), true, false)
    } else if high >= bounds.1.saturating_sub(distance) {
        (bounds.1.saturating_sub(length), bounds.1, false, true)
    } else {
        (low, high, false, false)
    }
}

/// Return which edges of `bounds` `window` currently touches exactly.
pub fn touching_edges(window: RectI, bounds: RectI) -> Edges {
    Edges {
        left: window.left == bounds.left,
        top: window.top == bounds.top,
        right: window.right == bounds.right,
        bottom: window.bottom == bounds.bottom,
    }
}

/// Keep a resized window flush to any previously snapped edges, then clamp inside `bounds`.
pub fn keep_snapped_rect(size: (i32, i32), current: RectI, bounds: RectI, edges: Edges) -> RectI {
    let (left, right) = place_snapped_axis(
        size.0.max(0),
        (current.left, current.right),
        (bounds.left, bounds.right),
        (edges.left, edges.right),
    );
    let (top, bottom) = place_snapped_axis(
        size.1.max(0),
        (current.top, current.bottom),
        (bounds.top, bounds.bottom),
        (edges.top, edges.bottom),
    );
    RectI::new(left, top, right, bottom)
}

fn place_snapped_axis(
    length: i32,
    current: (i32, i32),
    bounds: (i32, i32),
    flush: (bool, bool),
) -> (i32, i32) {
    let max_low = bounds.1.saturating_sub(length).max(bounds.0);
    let low = match flush {
        (true, _) => bounds.0,
        (false, true) => current.1.saturating_sub(length),
        (false, false) => current.0,
    };
    let clamped = low.clamp(bounds.0, max_low);
    (clamped, clamped.saturating_add(length))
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
    Tag,
    Label,
    Value,
    Unit,
    HeroValue,
    Small,
}

/// Logical 96-DPI font size in pixels for each semantic role.
pub fn font_role_base_px(role: FontRole) -> f32 {
    match role {
        FontRole::HeroValue => 20.0,
        FontRole::Value => 12.5,
        FontRole::Title => 11.5,
        FontRole::Tag => 10.5,
        FontRole::Small => 10.5,
        FontRole::Label => 10.0,
        FontRole::Unit => 10.0,
    }
}

/// Compute effective font size in physical pixels for `role`, applying clamped `font_size_delta`
/// and `scale` with a minimum floor of [`MIN_FONT_PX`] (`7.5px`).
pub fn font_role_px(role: FontRole, scale: f32, font_size_delta: f32) -> f32 {
    let base = font_role_base_px(role);
    let delta = clamp_font_size_delta(font_size_delta);
    let eff_scale = scale.max(0.5);
    ((base + delta) * eff_scale).max(MIN_FONT_PX)
}

/// Abstraction for measuring rendered text width in physical pixels.
pub trait TextMeasurer {
    fn measure_width(&mut self, text: &str, role: FontRole, scale: f32) -> f32;

    fn measure_width_with_delta(
        &mut self,
        text: &str,
        role: FontRole,
        scale: f32,
        font_size_delta: f32,
    ) -> f32 {
        let base = font_role_base_px(role).max(1.0);
        let eff_px = font_role_px(role, scale, font_size_delta);
        self.measure_width(text, role, eff_px / base)
    }
}

/// Unicode display-width estimator used when DirectWrite is unavailable (tests, egui previews).
#[derive(Debug, Default, Clone, Copy)]
pub struct ApproxMeasurer;

impl ApproxMeasurer {
    fn is_mono(role: FontRole) -> bool {
        matches!(
            role,
            FontRole::Value | FontRole::HeroValue | FontRole::Unit | FontRole::Small
        )
    }

    fn char_factor(ch: char, mono: bool) -> f32 {
        match ch {
            ' ' => 0.30,
            '.' | ',' | ':' | ';' | '!' | '|' | '\'' | '`' => 0.34,
            '·' => 0.56,
            '°' => 0.44,
            '/' | '\\' | '-' => 0.44,
            '(' | ')' | '[' | ']' => 0.38,
            '↓' | '↑' | '→' | '←' => 0.56,
            '…' => 0.78,
            c if c.is_ascii_digit() => {
                if mono {
                    0.56
                } else {
                    0.54
                }
            }
            '%' | 'W' | 'M' | 'G' => {
                if mono {
                    0.58
                } else {
                    0.70
                }
            }
            c if c.is_ascii_uppercase() => {
                if mono {
                    0.56
                } else {
                    0.62
                }
            }
            c if c.is_ascii_lowercase() => {
                if mono {
                    0.55
                } else {
                    0.50
                }
            }
            c if c.is_ascii() => {
                if mono {
                    0.55
                } else {
                    0.52
                }
            }
            c if (c as u32) >= 0x2E80 => 1.00,
            _ => 0.62,
        }
    }
}

impl TextMeasurer for ApproxMeasurer {
    fn measure_width(&mut self, text: &str, role: FontRole, scale: f32) -> f32 {
        self.measure_width_with_delta(text, role, scale, 0.0)
    }

    fn measure_width_with_delta(
        &mut self,
        text: &str,
        role: FontRole,
        scale: f32,
        font_size_delta: f32,
    ) -> f32 {
        let px = font_role_px(role, scale, font_size_delta);
        let mono = Self::is_mono(role);
        text.chars()
            .map(|ch| Self::char_factor(ch, mono) * px)
            .sum()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DrawLabel {
    pub rect: RectF,
    pub text: String,
    pub color: RgbaColor,
    pub font: FontRole,
    pub align: TextAlign,
    pub edge_override: Option<TextEdgeStyle>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DrawBar {
    pub rect: RectF,
    pub ratio: f32,
    pub fill: RgbaColor,
    pub track: RgbaColor,
    pub radius: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CoreBarItem {
    pub usage_pct: f32,
    pub is_p_core: bool,
}

/// Dedicated vertical per-core utilization bar matrix primitive (replaces dual `DrawBar` hack).
#[derive(Debug, Clone, PartialEq)]
pub struct DrawBarGrid {
    pub rect: RectF,
    pub items: Vec<CoreBarItem>,
    pub p_color: RgbaColor,
    pub e_color: RgbaColor,
    pub high_cap_color: RgbaColor,
    pub track_color: RgbaColor,
    pub gap: f32,
    pub radius: f32,
    pub cap_height: f32,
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
    pub crit_line_ms: Option<f32>,
    pub spike_threshold_ms: Option<f32>,
    pub spike_color: RgbaColor,
    pub title_color: RgbaColor,
    pub bg_color: RgbaColor,
    pub show_labels: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OverlayScene {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub corner_radius: f32,
    pub bg_color: RgbaColor,
    pub bg_blur: bool,
    pub font_family: String,
    pub font_size_delta: f32,
    pub border_color: RgbaColor,
    pub text_edge: TextEdgeStyle,
    pub accent_bar: Option<(RectF, RgbaColor)>,
    pub labels: Vec<DrawLabel>,
    pub bars: Vec<DrawBar>,
    pub bar_grids: Vec<DrawBarGrid>,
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

/// Clamp user-supplied font size delta into `[-3.0, 6.0]`, replacing non-finite values with `0.0`.
pub fn clamp_font_size_delta(delta: f32) -> f32 {
    if !delta.is_finite() {
        0.0
    } else {
        delta.clamp(MIN_FONT_SIZE_DELTA, MAX_FONT_SIZE_DELTA)
    }
}

fn clamp_bg_opacity(opacity: f32) -> f32 {
    if !opacity.is_finite() {
        0.72
    } else {
        opacity.clamp(0.0, 1.0)
    }
}

fn clamp_corner_radius(radius: f32) -> f32 {
    if !radius.is_finite() {
        8.0
    } else {
        radius.clamp(0.0, 14.0)
    }
}

fn clamp_dpi_scale(dpi_scale: f32) -> f32 {
    if !dpi_scale.is_finite() {
        1.0
    } else {
        dpi_scale.clamp(0.5, 4.0)
    }
}

/// Resolve `TextEdgeStyle::Auto` based on effective background opacity and preset.
pub fn resolve_text_edge(
    configured: TextEdgeStyle,
    bg_opacity: f32,
    preset: OverlayPreset,
) -> TextEdgeStyle {
    match configured {
        TextEdgeStyle::Auto => {
            if clamp_bg_opacity(bg_opacity) < 0.35 {
                if preset == OverlayPreset::MinimalFps {
                    TextEdgeStyle::Outline8
                } else {
                    TextEdgeStyle::Outline4
                }
            } else {
                TextEdgeStyle::Shadow
            }
        }
        explicit => explicit,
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

/// Compute clamped top-left overlay screen coordinates from a 9-grid anchor and non-negative
/// inward offsets (`offset_x >= 0`, `offset_y >= 0`).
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
    let ox = offset_x.max(0);
    let oy = offset_y.max(0);

    let raw_x = match anchor {
        AnchorPosition::TopLeft | AnchorPosition::MiddleLeft | AnchorPosition::BottomLeft => {
            bounds.left.saturating_add(ox)
        }
        AnchorPosition::TopCenter | AnchorPosition::MiddleCenter | AnchorPosition::BottomCenter => {
            bounds
                .left
                .saturating_add((bw - ow) / 2)
                .saturating_add(ox)
        }
        AnchorPosition::TopRight | AnchorPosition::MiddleRight | AnchorPosition::BottomRight => {
            bounds.right.saturating_sub(ow).saturating_sub(ox)
        }
    };

    let raw_y = match anchor {
        AnchorPosition::TopLeft | AnchorPosition::TopCenter | AnchorPosition::TopRight => {
            bounds.top.saturating_add(oy)
        }
        AnchorPosition::MiddleLeft | AnchorPosition::MiddleCenter | AnchorPosition::MiddleRight => {
            bounds
                .top
                .saturating_add((bh - oh) / 2)
                .saturating_add(oy)
        }
        AnchorPosition::BottomLeft | AnchorPosition::BottomCenter | AnchorPosition::BottomRight => {
            bounds.bottom.saturating_sub(oh).saturating_sub(oy)
        }
    };

    let max_x = bounds.left.saturating_add((bw - ow).max(0));
    let max_y = bounds.top.saturating_add((bh - oh).max(0));

    (
        raw_x.clamp(bounds.left, max_x),
        raw_y.clamp(bounds.top, max_y),
    )
}

/// Inverse of [`compute_overlay_origin`] returning non-negative inward offsets clamped inside
/// `bounds`.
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

    (ox.max(0), oy.max(0))
}

fn has_valid_fps(snapshot: &MetricsSnapshot) -> bool {
    snapshot.fps.fps.is_finite() && snapshot.fps.fps > 0.0
}

fn has_valid_ft_history(snapshot: &MetricsSnapshot) -> bool {
    has_valid_fps(snapshot)
        && snapshot
            .fps
            .frame_time_history_ms
            .iter()
            .any(|&v| v.is_finite() && v > 0.0)
}

fn format_fps(fps: f32) -> String {
    if !fps.is_finite() || fps <= 0.0 {
        "--".to_string()
    } else {
        format!("{fps:.0}")
    }
}

fn format_ms_num(ms: f32) -> String {
    if !ms.is_finite() || ms <= 0.0 {
        "--".to_string()
    } else {
        format!("{ms:.1}")
    }
}

fn format_ms(ms: f32) -> String {
    if !ms.is_finite() || ms <= 0.0 {
        "-- ms".to_string()
    } else {
        format!("{ms:.1}ms")
    }
}

fn format_pct_num(pct: f32) -> String {
    if !pct.is_finite() {
        "--".to_string()
    } else {
        format!("{:.0}", pct.clamp(0.0, 100.0))
    }
}

fn format_pct(pct: f32) -> String {
    if !pct.is_finite() {
        "--%".to_string()
    } else {
        format!("{:.0}%", pct.clamp(0.0, 100.0))
    }
}

fn format_temp_num(temp: Option<f32>) -> String {
    match temp {
        Some(t) if t.is_finite() => format!("{t:.0}"),
        _ => "--".to_string(),
    }
}

fn format_temp_opt(temp: Option<f32>) -> String {
    match temp {
        Some(t) if t.is_finite() => format!("{t:.0}°C"),
        _ => "--°C".to_string(),
    }
}

fn format_clock_ghz_num(mhz: f32) -> String {
    if !mhz.is_finite() || mhz <= 0.0 {
        "--".to_string()
    } else {
        format!("{:.1}", mhz / 1000.0)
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
        Some(v) if v > 0 => format!("{v}M"),
        _ => "--".to_string(),
    }
}

fn format_power_num(power_w: Option<f32>) -> String {
    match power_w {
        Some(w) if w.is_finite() && w >= 0.0 => format!("{w:.0}"),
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

fn format_gb_single_num(used_mb: f32, total_mb: f32) -> String {
    if !total_mb.is_finite() || total_mb <= 0.0 {
        return "--".to_string();
    }
    format!("{:.1}", used_mb.max(0.0) / 1024.0)
}

fn format_gb_pair(used_mb: f32, total_mb: f32) -> String {
    if !total_mb.is_finite() || total_mb <= 0.0 {
        return "--".to_string();
    }
    let used_gb = used_mb.max(0.0) / 1024.0;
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

struct Palette {
    opacity: f32,
    bg: RgbaColor,
    border: RgbaColor,
    divider: RgbaColor,
    track: RgbaColor,
    text: RgbaColor,
    unit: RgbaColor,
    muted: RgbaColor,
    tag_fps: RgbaColor,
    tag_cpu: RgbaColor,
    tag_ecore: RgbaColor,
    tag_gpu: RgbaColor,
    tag_vram: RgbaColor,
    tag_ram: RgbaColor,
    tag_net: RgbaColor,
    tag_disk: RgbaColor,
    tag_weather: RgbaColor,
    warn: RgbaColor,
    crit: RgbaColor,
    graph_bg: RgbaColor,
}

fn build_palette(config: &OverlayConfig) -> Palette {
    let c = &config.colors;
    let opacity = clamp_bg_opacity(config.bg_opacity);
    // Single multiply: background alpha is controlled solely by `config.bg_opacity`.
    let bg = RgbaColor::from_u8(c.bg_color).with_alpha(opacity);
    let border_alpha = if opacity < 0.15 { 0.0 } else { 0.14 };
    let border = RgbaColor {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: border_alpha,
    };
    let divider = RgbaColor {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: if opacity < 0.15 { 0.28 } else { 0.18 },
    };
    let track = RgbaColor {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 0.12,
    };

    Palette {
        opacity,
        bg,
        border,
        divider,
        track,
        text: RgbaColor::from_u8(c.color_text).with_alpha(1.0),
        unit: RgbaColor::from_u8(TEXT_UNIT_U8),
        muted: RgbaColor::from_u8(c.color_muted).with_alpha(1.0),
        tag_fps: RgbaColor::from_u8(TAG_FPS_U8),
        tag_cpu: RgbaColor::from_u8(TAG_CPU_U8),
        tag_ecore: RgbaColor::from_u8(TAG_ECORE_U8),
        tag_gpu: RgbaColor::from_u8(TAG_GPU_U8),
        tag_vram: RgbaColor::from_u8(TAG_VRAM_U8),
        tag_ram: RgbaColor::from_u8(TAG_RAM_U8),
        tag_net: RgbaColor::from_u8(TAG_NET_U8),
        tag_disk: RgbaColor::from_u8(TAG_DISK_U8),
        tag_weather: RgbaColor::from_u8(TAG_WEATHER_U8),
        warn: RgbaColor::from_u8(STATE_WARN_U8),
        crit: RgbaColor::from_u8(STATE_CRIT_U8),
        graph_bg: RgbaColor::from_u8(BG_GRAPH_U8),
    }
}

fn compute_spike_threshold(samples_ms: &[f32]) -> Option<f32> {
    let mut positive: Vec<f32> = samples_ms
        .iter()
        .copied()
        .filter(|&v| v.is_finite() && v > 0.0)
        .collect();
    if positive.len() < 4 {
        return None;
    }
    positive.sort_by(|a, b| a.total_cmp(b));
    let median = positive[positive.len() / 2];
    Some((median * 2.0).max(16.7))
}

fn make_graph(
    rect: RectF,
    title: String,
    history: &[f32],
    line_color: RgbaColor,
    pal: &Palette,
    show_labels: bool,
    crit_line_ms: Option<f32>,
) -> DrawGraph {
    let samples_ms: Vec<f32> = history
        .iter()
        .map(|&v| clamp_frame_time_ms(v, FRAME_TIME_GRAPH_CAP_MS))
        .collect();
    let spike_threshold_ms = compute_spike_threshold(&samples_ms);
    DrawGraph {
        rect,
        title,
        samples_ms,
        cap_ms: FRAME_TIME_GRAPH_CAP_MS,
        line_color,
        fill_color: line_color.with_alpha(0.18),
        grid_color: RgbaColor {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 0.12,
        },
        warn_line_ms: Some(16.67),
        crit_line_ms,
        spike_threshold_ms,
        spike_color: pal.crit,
        title_color: pal.muted,
        bg_color: pal.graph_bg,
        show_labels,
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

fn header_badge(snapshot: &MetricsSnapshot, show_time: bool) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(3);
    let pm = snapshot.fps.present_mode.short_label();
    if !pm.is_empty() {
        parts.push(pm.to_string());
    }
    if snapshot.active_session.is_some() || snapshot.fps.render_api != RenderApi::Unknown {
        parts.push(render_api_label(snapshot.fps.render_api).to_string());
    }
    if show_time {
        if let Some(secs) = session_elapsed(snapshot) {
            parts.push(format_duration(secs));
        }
    }
    if parts.is_empty() {
        "IDLE".to_string()
    } else {
        parts.join(" · ")
    }
}

fn format_weather_short(weather: &WeatherInfo) -> Option<String> {
    let city = weather.city.trim();
    let cond = weather.condition.trim();
    let temp = if weather.temp_c.is_finite() {
        Some(format!("{:.0}°C", weather.temp_c))
    } else {
        None
    };
    let mut parts: Vec<String> = Vec::with_capacity(3);
    if !city.is_empty() {
        parts.push(truncate_chars(city, 6));
    }
    if let Some(t) = temp {
        parts.push(t);
    }
    if !cond.is_empty() {
        parts.push(truncate_chars(cond, 4));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn active_weather_text(config: &OverlayConfig, snapshot: &MetricsSnapshot) -> Option<String> {
    if !config.items.weather {
        return None;
    }
    snapshot.weather.as_ref().and_then(format_weather_short)
}

fn measure_with_floor(
    measurer: &mut dyn TextMeasurer,
    text: &str,
    template: &str,
    role: FontRole,
    scale: f32,
    font_size_delta: f32,
) -> f32 {
    let actual = measurer.measure_width_with_delta(text, role, scale, font_size_delta);
    if template.is_empty() {
        actual
    } else {
        actual.max(measurer.measure_width_with_delta(template, role, scale, font_size_delta))
    }
}

/// Measure text width in logical 96-DPI pixels regardless of whether `measurer` is
/// `ApproxMeasurer` (scale-dependent return) or `DWriteMeasurer` (uses pre-scaled `FormatSet`).
fn measure_logical_w(
    measurer: &mut dyn TextMeasurer,
    text: &str,
    role: FontRole,
    s: f32,
    font_size_delta: f32,
) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    measurer.measure_width_with_delta(text, role, s, font_size_delta) / s.max(0.5)
}

/// Place a left/right label pair inside `[x, x + avail_w]` at row `y` with height `h`, ensuring
/// the right-aligned box is wide enough for `right_w + right_pad` and separated from the left box
/// by at least `gap` (logical coordinates, scaled by `s`).
#[allow(clippy::too_many_arguments)]
fn push_lr_pair(
    labels: &mut Vec<DrawLabel>,
    x: f32,
    y: f32,
    avail_w: f32,
    h: f32,
    s: f32,
    gap: f32,
    right_pad: f32,
    left: (String, RgbaColor, FontRole, f32),
    right: (String, RgbaColor, FontRole, f32),
) {
    let r_w = (right.3 + right_pad).min(avail_w).max(0.0);
    let max_left_w = (avail_w - r_w - gap).max(0.0);
    let l_w = (left.3 + 2.0).min(max_left_w).max(0.0);
    labels.push(lbl(
        RectF::new(x * s, y * s, l_w * s, h * s),
        left.0,
        left.1,
        left.2,
        TextAlign::Left,
    ));
    labels.push(lbl(
        RectF::new((x + avail_w - r_w) * s, y * s, r_w * s, h * s),
        right.0,
        right.1,
        right.2,
        TextAlign::Right,
    ));
}

fn lbl(rect: RectF, text: String, color: RgbaColor, font: FontRole, align: TextAlign) -> DrawLabel {
    DrawLabel {
        rect,
        text,
        color,
        font,
        align,
        edge_override: None,
    }
}

/// Build an overlay scene at 96-DPI user scale using [`ApproxMeasurer`].
///
/// Reused directly by `wg-app`'s `overlay_page.rs` WYSIWYG preview so there is a single layout
/// source of truth.
pub fn build_scene(config: &OverlayConfig, snapshot: &MetricsSnapshot) -> OverlayScene {
    let mut measurer = ApproxMeasurer;
    build_scene_with_measurer(config, snapshot, &mut measurer)
}

/// Build an overlay scene at 96-DPI user scale using the caller-provided [`TextMeasurer`].
pub fn build_scene_with_measurer(
    config: &OverlayConfig,
    snapshot: &MetricsSnapshot,
    measurer: &mut dyn TextMeasurer,
) -> OverlayScene {
    build_scene_scaled(config, snapshot, 1.0, measurer)
}

/// Build an overlay scene with both user scale (`0.75..=2.0`) and monitor `dpi_scale`.
pub fn build_scene_scaled(
    config: &OverlayConfig,
    snapshot: &MetricsSnapshot,
    dpi_scale: f32,
    measurer: &mut dyn TextMeasurer,
) -> OverlayScene {
    let s = clamp_scale(config.scale) * clamp_dpi_scale(dpi_scale);
    match config.preset {
        OverlayPreset::CompactBar => build_compact_bar(config, snapshot, s, measurer),
        OverlayPreset::MinimalFps => build_minimal_fps(config, snapshot, s, measurer),
        OverlayPreset::DetailedCard => build_detailed_card(config, snapshot, s, measurer),
        OverlayPreset::FullMonitor => build_full_monitor(config, snapshot, s, measurer),
    }
}

#[derive(Clone)]
struct SpanItem {
    text: String,
    template: &'static str,
    role: FontRole,
    color: RgbaColor,
    gap_before: f32, // physical px already multiplied by s
    y_offset: f32,   // physical px already multiplied by s
}

fn build_minimal_fps(
    config: &OverlayConfig,
    snapshot: &MetricsSnapshot,
    s: f32,
    measurer: &mut dyn TextMeasurer,
) -> OverlayScene {
    let pal = build_palette(config);
    let c = &config.colors;
    let font_family = config.font_family.trim().to_string();
    let font_delta = clamp_font_size_delta(config.font_size_delta);
    let edge = resolve_text_edge(config.text_edge, pal.opacity, OverlayPreset::MinimalFps);
    let has_fps = has_valid_fps(snapshot);
    let base_h = 28.0 + font_delta.max(0.0) * 1.2;
    let pad_x = 6.0 * s;

    let mut labels = Vec::new();
    let mut dividers = Vec::new();
    let mut x = pad_x;
    let row_h = base_h * s;

    if !has_fps {
        let is_admin = matches!(snapshot.etw_status, EtwStatus::AccessDeniedNeedsAdmin);
        let tag_text = "FPS";
        let tag_w =
            measurer.measure_width_with_delta(tag_text, FontRole::Tag, s, font_delta) + 2.0 * s;
        let state_text = if is_admin { "ADMIN" } else { "--" };
        let state_color = if is_admin { pal.warn } else { pal.muted };
        let state_w =
            measurer.measure_width_with_delta(state_text, FontRole::Value, s, font_delta) + 2.0 * s;

        labels.push(lbl(
            RectF::new(x, 0.0, tag_w, row_h),
            tag_text.to_string(),
            if is_admin { pal.warn } else { pal.muted },
            FontRole::Tag,
            TextAlign::Left,
        ));
        x += tag_w + 3.0 * s;
        labels.push(lbl(
            RectF::new(x, 0.0, state_w, row_h),
            state_text.to_string(),
            state_color,
            FontRole::Value,
            TextAlign::Left,
        ));
        x += state_w;
    } else {
        let fps_txt = format_fps(snapshot.fps.fps);
        let fps_w =
            measure_with_floor(measurer, &fps_txt, "999", FontRole::HeroValue, s, font_delta)
                + 2.0 * s;
        labels.push(lbl(
            RectF::new(x, -0.5 * s, fps_w, row_h),
            fps_txt,
            fps_color(snapshot.fps.fps, c),
            FontRole::HeroValue,
            TextAlign::Right,
        ));
        x += fps_w + 2.5 * s;

        let unit_w =
            measurer.measure_width_with_delta("FPS", FontRole::Unit, s, font_delta) + 1.5 * s;
        labels.push(lbl(
            RectF::new(x, 1.5 * s, unit_w, row_h),
            "FPS".to_string(),
            pal.unit,
            FontRole::Unit,
            TextAlign::Left,
        ));
        x += unit_w;

        let show_1l = config.items.fps_1_low;
        let show_ft = config.items.frame_time;
        if show_1l || show_ft {
            x += 5.0 * s;
            dividers.push(DrawDivider {
                x1: x,
                y1: 7.0 * s,
                x2: x,
                y2: (base_h - 7.0) * s,
                color: pal.divider,
            });
            x += 5.0 * s;
        }
        if show_1l {
            let tag_w =
                measurer.measure_width_with_delta("1%", FontRole::Label, s, font_delta) + 1.0 * s;
            labels.push(lbl(
                RectF::new(x, 1.0 * s, tag_w, row_h),
                "1%".to_string(),
                pal.muted,
                FontRole::Label,
                TextAlign::Left,
            ));
            x += tag_w + 2.0 * s;
            let val_txt = format_fps(snapshot.fps.fps_1_low);
            let val_w =
                measure_with_floor(measurer, &val_txt, "99", FontRole::Small, s, font_delta)
                    + 1.5 * s;
            labels.push(lbl(
                RectF::new(x, 0.5 * s, val_w, row_h),
                val_txt,
                fps_color(snapshot.fps.fps_1_low, c),
                FontRole::Small,
                TextAlign::Left,
            ));
            x += val_w;
            if show_ft {
                x += 5.0 * s;
            }
        }
        if show_ft {
            let ft_txt = format_ms(snapshot.fps.frame_time_ms);
            let ft_w =
                measure_with_floor(measurer, &ft_txt, "99.9ms", FontRole::Small, s, font_delta)
                    + 2.0 * s;
            labels.push(lbl(
                RectF::new(x, 0.5 * s, ft_w, row_h),
                ft_txt,
                pal.text,
                FontRole::Small,
                TextAlign::Left,
            ));
            x += ft_w;
        }
    }

    let width = (x + pad_x).round().max(1.0) as u32;
    let height = (base_h * s).round().max(1.0) as u32;

    OverlayScene {
        width,
        height,
        scale: s,
        corner_radius: clamp_corner_radius(config.corner_radius_px).min(6.0) * s,
        bg_color: pal.bg,
        bg_blur: config.bg_blur,
        font_family,
        font_size_delta: font_delta,
        border_color: pal.border,
        text_edge: edge,
        accent_bar: None,
        labels,
        bars: Vec::new(),
        bar_grids: Vec::new(),
        dividers,
        graph: None,
    }
}

fn push_value_with_unit(
    spans: &mut Vec<SpanItem>,
    value: (String, &'static str),
    value_color: RgbaColor,
    unit: (&'static str, RgbaColor),
    gap_before: f32,
    s: f32,
) {
    spans.push(SpanItem {
        text: value.0,
        template: value.1,
        role: FontRole::Value,
        color: value_color,
        gap_before: gap_before * s,
        y_offset: 0.0,
    });
    if !unit.0.is_empty() {
        spans.push(SpanItem {
            text: unit.0.to_string(),
            template: unit.0,
            role: FontRole::Unit,
            color: unit.1,
            gap_before: 0.3 * s,
            y_offset: 0.5 * s,
        });
    }
}

fn build_compact_bar(
    config: &OverlayConfig,
    snapshot: &MetricsSnapshot,
    s: f32,
    measurer: &mut dyn TextMeasurer,
) -> OverlayScene {
    let pal = build_palette(config);
    let c = &config.colors;
    let items = &config.items;
    let font_family = config.font_family.trim().to_string();
    let font_delta = clamp_font_size_delta(config.font_size_delta);
    let edge = resolve_text_edge(config.text_edge, pal.opacity, OverlayPreset::CompactBar);
    let gpu = select_primary_gpu(&snapshot.gpus);
    let has_fps = has_valid_fps(snapshot);
    let show_graph = has_fps && items.frame_time_graph && has_valid_ft_history(snapshot);

    let mut groups: Vec<(Vec<SpanItem>, bool)> = Vec::with_capacity(8);

    // Group 1: FPS (completely folded when no valid FPS samples exist).
    if has_fps
        && (items.fps || items.fps_1_low || items.fps_01_low || items.frame_time || show_graph)
    {
        let mut g = Vec::new();
        let mut first_metric = true;
        if items.fps {
            g.push(SpanItem {
                text: "FPS".to_string(),
                template: "",
                role: FontRole::Tag,
                color: pal.tag_fps,
                gap_before: 0.0,
                y_offset: 0.3 * s,
            });
            g.push(SpanItem {
                text: format_fps(snapshot.fps.fps),
                template: "999",
                role: FontRole::Value,
                color: fps_color(snapshot.fps.fps, c),
                gap_before: 2.5 * s,
                y_offset: 0.0,
            });
            first_metric = false;
        }
        if items.fps_1_low {
            g.push(SpanItem {
                text: "1%L".to_string(),
                template: "",
                role: FontRole::Label,
                color: pal.muted,
                gap_before: if first_metric { 0.0 } else { 3.5 * s },
                y_offset: 0.4 * s,
            });
            g.push(SpanItem {
                text: format_fps(snapshot.fps.fps_1_low),
                template: "99",
                role: FontRole::Value,
                color: fps_color(snapshot.fps.fps_1_low, c),
                gap_before: 1.5 * s,
                y_offset: 0.0,
            });
            first_metric = false;
        }
        if items.fps_01_low {
            g.push(SpanItem {
                text: ".1%L".to_string(),
                template: "",
                role: FontRole::Label,
                color: pal.muted,
                gap_before: if first_metric { 0.0 } else { 3.5 * s },
                y_offset: 0.4 * s,
            });
            g.push(SpanItem {
                text: format_fps(snapshot.fps.fps_01_low),
                template: "99",
                role: FontRole::Value,
                color: fps_color(snapshot.fps.fps_01_low, c),
                gap_before: 1.5 * s,
                y_offset: 0.0,
            });
            first_metric = false;
        }
        if items.frame_time {
            push_value_with_unit(
                &mut g,
                (format_ms_num(snapshot.fps.frame_time_ms), "99.9"),
                pal.text,
                ("ms", pal.unit),
                if first_metric { 0.0 } else { 3.5 },
                s,
            );
        }
        groups.push((g, show_graph));
    }

    // Group 2: CPU
    if items.cpu_usage || items.cpu_temp || items.cpu_clock || items.cpu_power {
        let mut g = Vec::new();
        g.push(SpanItem {
            text: "CPU".to_string(),
            template: "",
            role: FontRole::Tag,
            color: pal.tag_cpu,
            gap_before: 0.0,
            y_offset: 0.3 * s,
        });
        let mut first = true;
        if items.cpu_usage {
            push_value_with_unit(
                &mut g,
                (format_pct_num(snapshot.cpu.total_usage_pct), "99"),
                pal.text,
                ("%", pal.unit),
                if first { 2.0 } else { 2.5 },
                s,
            );
            first = false;
        }
        if items.cpu_temp {
            let t_col = snapshot
                .cpu
                .temp_c
                .map(|t| temp_color(t, c))
                .unwrap_or(pal.muted);
            push_value_with_unit(
                &mut g,
                (format_temp_num(snapshot.cpu.temp_c), "99"),
                t_col,
                ("°", t_col),
                if first { 2.0 } else { 2.5 },
                s,
            );
            first = false;
        }
        if items.cpu_clock {
            push_value_with_unit(
                &mut g,
                (format_clock_ghz_num(snapshot.cpu.avg_clock_mhz), "9.9"),
                pal.text,
                ("G", pal.unit),
                if first { 2.0 } else { 2.5 },
                s,
            );
            first = false;
        }
        if items.cpu_power {
            push_value_with_unit(
                &mut g,
                (format_power_num(snapshot.cpu.power_w), "99"),
                pal.text,
                ("W", pal.unit),
                if first { 2.0 } else { 2.5 },
                s,
            );
        }
        groups.push((g, false));
    }

    // Group 3: P/E core summary (optional)
    if items.cpu_pe_cores {
        let mut g = Vec::new();
        g.push(SpanItem {
            text: "P".to_string(),
            template: "",
            role: FontRole::Tag,
            color: pal.tag_cpu,
            gap_before: 0.0,
            y_offset: 0.3 * s,
        });
        push_value_with_unit(
            &mut g,
            (
                snapshot
                    .cpu
                    .p_core_usage_pct
                    .map(format_pct_num)
                    .unwrap_or_else(|| "--".to_string()),
                "99",
            ),
            pal.text,
            ("%", pal.unit),
            1.5,
            s,
        );
        g.push(SpanItem {
            text: "E".to_string(),
            template: "",
            role: FontRole::Tag,
            color: pal.tag_ecore,
            gap_before: 3.5 * s,
            y_offset: 0.3 * s,
        });
        push_value_with_unit(
            &mut g,
            (
                snapshot
                    .cpu
                    .e_core_usage_pct
                    .map(format_pct_num)
                    .unwrap_or_else(|| "--".to_string()),
                "99",
            ),
            pal.text,
            ("%", pal.unit),
            1.5,
            s,
        );
        groups.push((g, false));
    }

    // Group 4: GPU
    if items.gpu_usage || items.gpu_temp || items.gpu_clock || items.gpu_power || items.gpu_fan {
        let mut g = Vec::new();
        g.push(SpanItem {
            text: "GPU".to_string(),
            template: "",
            role: FontRole::Tag,
            color: pal.tag_gpu,
            gap_before: 0.0,
            y_offset: 0.3 * s,
        });
        if let Some(dev) = gpu {
            let mut first = true;
            if items.gpu_usage {
                push_value_with_unit(
                    &mut g,
                    (format_pct_num(dev.usage_pct), "99"),
                    pal.text,
                    ("%", pal.unit),
                    if first { 2.0 } else { 2.5 },
                    s,
                );
                first = false;
            }
            if items.gpu_temp {
                let t_col = dev.temp_c.map(|t| temp_color(t, c)).unwrap_or(pal.muted);
                push_value_with_unit(
                    &mut g,
                    (format_temp_num(dev.temp_c), "99"),
                    t_col,
                    ("°", t_col),
                    if first { 2.0 } else { 2.5 },
                    s,
                );
                first = false;
            }
            if items.gpu_clock {
                let clk = dev.clock_mhz.map(|v| v.to_string()).unwrap_or_else(|| "--".into());
                push_value_with_unit(
                    &mut g,
                    (clk, "9999"),
                    pal.text,
                    ("M", pal.unit),
                    if first { 2.0 } else { 2.5 },
                    s,
                );
                first = false;
            }
            if items.gpu_power {
                push_value_with_unit(
                    &mut g,
                    (format_power_num(dev.power_w), "99"),
                    pal.text,
                    ("W", pal.unit),
                    if first { 2.0 } else { 2.5 },
                    s,
                );
                first = false;
            }
            if items.gpu_fan {
                push_value_with_unit(
                    &mut g,
                    (
                        dev.fan_pct
                            .map(format_pct_num)
                            .unwrap_or_else(|| "--".to_string()),
                        "99",
                    ),
                    pal.text,
                    ("%", pal.unit),
                    if first { 2.0 } else { 2.5 },
                    s,
                );
            }
        } else {
            g.push(SpanItem {
                text: "--".to_string(),
                template: "",
                role: FontRole::Value,
                color: pal.muted,
                gap_before: 2.5 * s,
                y_offset: 0.0,
            });
        }
        groups.push((g, false));
    }

    // Group 5: VRAM
    if items.vram {
        let mut g = Vec::new();
        g.push(SpanItem {
            text: "VRAM".to_string(),
            template: "",
            role: FontRole::Tag,
            color: pal.tag_vram,
            gap_before: 0.0,
            y_offset: 0.3 * s,
        });
        let val = gpu
            .map(|dev| format_gb_pair(dev.vram_used_mb, dev.vram_total_mb))
            .unwrap_or_else(|| "--".to_string());
        g.push(SpanItem {
            text: val,
            template: "9.9/99G",
            role: FontRole::Value,
            color: pal.text,
            gap_before: 2.5 * s,
            y_offset: 0.0,
        });
        groups.push((g, false));
    }

    // Group 6: RAM (compact single value e.g. 14.2G)
    if items.ram {
        let mut g = Vec::new();
        g.push(SpanItem {
            text: "RAM".to_string(),
            template: "",
            role: FontRole::Tag,
            color: pal.tag_ram,
            gap_before: 0.0,
            y_offset: 0.3 * s,
        });
        push_value_with_unit(
            &mut g,
            (
                format_gb_single_num(snapshot.memory.used_mb, snapshot.memory.total_mb),
                "99.9",
            ),
            pal.text,
            ("G", pal.unit),
            2.5,
            s,
        );
        groups.push((g, false));
    }

    // Group 7: Network
    if items.network {
        let (down, up) = sum_network_kb(snapshot);
        let mut g = Vec::new();
        g.push(SpanItem {
            text: "NET".to_string(),
            template: "",
            role: FontRole::Tag,
            color: pal.tag_net,
            gap_before: 0.0,
            y_offset: 0.3 * s,
        });
        g.push(SpanItem {
            text: format!("↓{} ↑{}", format_rate_kb(down), format_rate_kb(up)),
            template: "",
            role: FontRole::Small,
            color: pal.text,
            gap_before: 2.5 * s,
            y_offset: 0.2 * s,
        });
        groups.push((g, false));
    }

    // Group 8: Disk temp
    if items.disk_temp {
        let t = max_disk_temp(snapshot);
        let t_col = t.map(|v| temp_color(v, c)).unwrap_or(pal.muted);
        let mut g = Vec::new();
        g.push(SpanItem {
            text: "DISK".to_string(),
            template: "",
            role: FontRole::Tag,
            color: pal.tag_disk,
            gap_before: 0.0,
            y_offset: 0.3 * s,
        });
        push_value_with_unit(
            &mut g,
            (format_temp_num(t), "99"),
            t_col,
            ("°", t_col),
            2.5,
            s,
        );
        groups.push((g, false));
    }

    // Group 9: Mouse polling rate
    if items.mouse_hz {
        let g = vec![
            SpanItem {
                text: "HZ".to_string(),
                template: "",
                role: FontRole::Tag,
                color: pal.muted,
                gap_before: 0.0,
                y_offset: 0.3 * s,
            },
            SpanItem {
                text: snapshot
                    .fps
                    .mouse_polling_hz
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "--".to_string()),
                template: "1000",
                role: FontRole::Value,
                color: pal.text,
                gap_before: 2.0 * s,
                y_offset: 0.0,
            },
        ];
        groups.push((g, false));
    }

    // Group 10: Session timer
    if items.session_time {
        let g = vec![SpanItem {
            text: session_elapsed(snapshot)
                .map(format_duration)
                .unwrap_or_else(|| "00:00".to_string()),
            template: "00:00",
            role: FontRole::Small,
            color: pal.muted,
            gap_before: 0.0,
            y_offset: 0.2 * s,
        }];
        groups.push((g, false));
    }

    // Group 11: Weather short tag (zero footprint when disabled or missing)
    if let Some(wx_text) = active_weather_text(config, snapshot) {
        let g = vec![SpanItem {
            text: wx_text,
            template: "",
            role: FontRole::Small,
            color: pal.tag_weather,
            gap_before: 0.0,
            y_offset: 0.2 * s,
        }];
        groups.push((g, false));
    }

    // Extreme fallback: user disabled every hardware metric while no FPS is available yet.
    if groups.is_empty() {
        let is_admin = matches!(snapshot.etw_status, EtwStatus::AccessDeniedNeedsAdmin);
        let mut g = Vec::new();
        g.push(SpanItem {
            text: "FPS".to_string(),
            template: "",
            role: FontRole::Tag,
            color: if is_admin { pal.warn } else { pal.tag_fps },
            gap_before: 0.0,
            y_offset: 0.3 * s,
        });
        g.push(SpanItem {
            text: if is_admin { "ADMIN" } else { "--" }.to_string(),
            template: "",
            role: FontRole::Value,
            color: if is_admin { pal.warn } else { pal.muted },
            gap_before: 3.0 * s,
            y_offset: 0.0,
        });
        groups.push((g, false));
    }

    let base_h = 28.0f32 + font_delta.max(0.0) * 1.2;
    let row_h = base_h * s;
    let pad_x = 7.0 * s;
    let div_pad = 4.0 * s;
    let mini_graph_w = 46.0 * s;
    let mini_graph_h = 18.0 * s;

    let mut labels = Vec::with_capacity(groups.len() * 4);
    let mut dividers = Vec::with_capacity(groups.len());
    let mut graph = None;
    let mut x = pad_x;

    for (gi, (spans, attach_graph)) in groups.into_iter().enumerate() {
        if gi > 0 {
            x += div_pad;
            dividers.push(DrawDivider {
                x1: x,
                y1: 7.0 * s,
                x2: x,
                y2: (base_h - 7.0) * s,
                color: pal.divider,
            });
            x += 1.0 * s + div_pad;
        }
        let has_spans = !spans.is_empty();
        for sp in spans {
            x += sp.gap_before;
            let w = measure_with_floor(measurer, &sp.text, sp.template, sp.role, s, font_delta)
                .max(1.0);
            labels.push(lbl(
                RectF::new(x, sp.y_offset, w + 1.5 * s, row_h),
                sp.text,
                sp.color,
                sp.role,
                TextAlign::Left,
            ));
            x += w;
        }
        if attach_graph {
            if has_spans {
                x += 4.0 * s;
            }
            let gy = ((base_h - 18.0) * 0.5) * s;
            graph = Some(make_graph(
                RectF::new(x, gy, mini_graph_w, mini_graph_h),
                String::new(),
                &snapshot.fps.frame_time_history_ms,
                pal.tag_cpu,
                &pal,
                false,
                None,
            ));
            x += mini_graph_w;
        }
    }

    let width = (x + pad_x).round().max(1.0) as u32;
    let height = row_h.round().max(1.0) as u32;

    OverlayScene {
        width,
        height,
        scale: s,
        corner_radius: clamp_corner_radius(config.corner_radius_px) * s,
        bg_color: pal.bg,
        bg_blur: config.bg_blur,
        font_family,
        font_size_delta: font_delta,
        border_color: pal.border,
        text_edge: edge,
        accent_bar: None,
        labels,
        bars: Vec::new(),
        bar_grids: Vec::new(),
        dividers,
        graph,
    }
}

fn card_corner_radius(config: &OverlayConfig) -> f32 {
    let base = clamp_corner_radius(config.corner_radius_px);
    if base <= 0.01 {
        0.0
    } else {
        (base + 2.0).clamp(2.0, 14.0)
    }
}

fn build_detailed_card(
    config: &OverlayConfig,
    snapshot: &MetricsSnapshot,
    s: f32,
    measurer: &mut dyn TextMeasurer,
) -> OverlayScene {
    let pal = build_palette(config);
    let c = &config.colors;
    let items = &config.items;
    let font_family = config.font_family.trim().to_string();
    let font_delta = clamp_font_size_delta(config.font_size_delta);
    let weather_text = active_weather_text(config, snapshot);
    let edge = resolve_text_edge(config.text_edge, pal.opacity, OverlayPreset::DetailedCard);
    let gpu = select_primary_gpu(&snapshot.gpus);
    let has_fps = has_valid_fps(snapshot);
    let has_hist = has_valid_ft_history(snapshot);

    let pad = 12.0f32;
    let right_pad = 4.0f32;
    let pair_gap = 8.0f32;
    let header_gap = 10.0f32;
    let detail_gap = 10.0f32;
    let mut needed_w = 228.0f32;

    // Pre-format and measure every row so `base_w` dynamically fits without left-clipping.
    let title = snapshot
        .active_session
        .as_ref()
        .map(|sess| truncate_chars(&sess.exe_name, 16))
        .unwrap_or_else(|| "WATCHGAME".to_string());
    let badge = header_badge(snapshot, items.session_time);
    let title_w = measure_logical_w(measurer, &title, FontRole::Title, s, font_delta);
    let badge_w = measure_logical_w(measurer, &badge, FontRole::Small, s, font_delta);
    needed_w = needed_w.max(pad * 2.0 + title_w + header_gap + badge_w + right_pad);

    let show_fps_hero = has_fps
        && (items.fps || items.fps_1_low || items.fps_01_low || items.frame_time || items.mouse_hz);
    let mut mouse_drawn_in_fps = false;
    let mut stat_rows: Vec<(&'static str, String, RgbaColor, f32, f32)> = Vec::new();
    let hero_col_w = 78.0f32;
    let hero_fps_txt = format_fps(snapshot.fps.fps);
    let hero_fps_w = measure_logical_w(measurer, &hero_fps_txt, FontRole::HeroValue, s, font_delta);
    let hero_left_w = hero_col_w.max(hero_fps_w + 8.0);
    if show_fps_hero {
        let mut push_stat = |name: &'static str, val: String, col: RgbaColor| {
            let nw = measure_logical_w(measurer, name, FontRole::Label, s, font_delta);
            let vw = measure_logical_w(measurer, &val, FontRole::Small, s, font_delta);
            needed_w = needed_w.max(pad * 2.0 + hero_left_w + nw + pair_gap + vw + right_pad);
            stat_rows.push((name, val, col, nw, vw));
        };
        if items.fps_1_low {
            push_stat(
                "1% LOW",
                format_fps(snapshot.fps.fps_1_low),
                fps_color(snapshot.fps.fps_1_low, c),
            );
        }
        if items.fps_01_low {
            push_stat(
                "0.1% LOW",
                format_fps(snapshot.fps.fps_01_low),
                fps_color(snapshot.fps.fps_01_low, c),
            );
        }
        if items.frame_time {
            push_stat(
                "FRAMETIME",
                format_ms(snapshot.fps.frame_time_ms),
                pal.text,
            );
        }
        if items.mouse_hz {
            let hz = snapshot
                .fps
                .mouse_polling_hz
                .map(|v| format!("{v}Hz"))
                .unwrap_or_else(|| "--Hz".to_string());
            push_stat("MOUSE", hz, pal.muted);
            mouse_drawn_in_fps = true;
        }
    }

    let has_cpu = items.cpu_usage
        || items.cpu_temp
        || items.cpu_clock
        || items.cpu_power
        || items.cpu_pe_cores;
    let cpu_pct_txt = format_pct(snapshot.cpu.total_usage_pct);
    let cpu_tag_w = measure_logical_w(measurer, "CPU", FontRole::Tag, s, font_delta);
    let cpu_pct_w = measure_logical_w(measurer, &cpu_pct_txt, FontRole::Small, s, font_delta);
    let cpu_detail = {
        let mut d = Vec::new();
        if items.cpu_temp {
            d.push(format_temp_opt(snapshot.cpu.temp_c));
        }
        if items.cpu_clock {
            d.push(format_clock_ghz(snapshot.cpu.avg_clock_mhz));
        }
        if items.cpu_power {
            d.push(format_power_opt(snapshot.cpu.power_w));
        }
        d.join(" · ")
    };
    let cpu_detail_w = measure_logical_w(measurer, &cpu_detail, FontRole::Small, s, font_delta);
    let cpu_left_w = cpu_tag_w + 4.0 + cpu_pct_w + 2.0;
    if has_cpu {
        needed_w = needed_w.max(
            pad * 2.0
                + cpu_left_w
                + if cpu_detail.is_empty() {
                    0.0
                } else {
                    detail_gap + cpu_detail_w + right_pad
                },
        );
    }

    let show_pe =
        has_cpu && items.cpu_pe_cores && (snapshot.cpu.p_core_count > 0 || snapshot.cpu.e_core_count > 0);
    let pe_left_txt = format!(
        "P({}) {}",
        snapshot.cpu.p_core_count,
        snapshot
            .cpu
            .p_core_usage_pct
            .map(format_pct)
            .unwrap_or_else(|| "--".to_string())
    );
    let pe_right_txt = format!(
        "E({}) {}",
        snapshot.cpu.e_core_count,
        snapshot
            .cpu
            .e_core_usage_pct
            .map(format_pct)
            .unwrap_or_else(|| "--".to_string())
    );
    let pe_left_w = measure_logical_w(measurer, &pe_left_txt, FontRole::Label, s, font_delta);
    let pe_right_w = measure_logical_w(measurer, &pe_right_txt, FontRole::Label, s, font_delta);
    if show_pe {
        needed_w = needed_w.max(pad * 2.0 + pe_left_w + pair_gap + pe_right_w + right_pad);
    }

    let has_gpu = items.gpu_usage
        || items.gpu_temp
        || items.gpu_clock
        || items.gpu_power
        || items.gpu_fan
        || items.vram;
    let gpu_usage = gpu.map(|g| g.usage_pct).unwrap_or(0.0);
    let gpu_pct_txt = format_pct(gpu_usage);
    let gpu_tag_w = measure_logical_w(measurer, "GPU", FontRole::Tag, s, font_delta);
    let gpu_pct_w = measure_logical_w(measurer, &gpu_pct_txt, FontRole::Small, s, font_delta);
    let gpu_detail = {
        let mut d = Vec::new();
        if let Some(dev) = gpu {
            if items.gpu_temp {
                d.push(format_temp_opt(dev.temp_c));
            }
            if items.gpu_clock {
                d.push(format_clock_mhz_opt(dev.clock_mhz));
            }
            if items.gpu_power {
                d.push(format_power_opt(dev.power_w));
            }
            if items.gpu_fan {
                if let Some(fan) = dev.fan_pct {
                    d.push(format!("F{}", format_pct(fan)));
                }
            }
        }
        d.join(" · ")
    };
    let gpu_detail_w = measure_logical_w(measurer, &gpu_detail, FontRole::Small, s, font_delta);
    let gpu_left_w = gpu_tag_w + 4.0 + gpu_pct_w + 2.0;
    if has_gpu {
        needed_w = needed_w.max(
            pad * 2.0
                + gpu_left_w
                + if gpu_detail.is_empty() {
                    0.0
                } else {
                    detail_gap + gpu_detail_w + right_pad
                },
        );
    }

    let vram_txt = if has_gpu && items.vram {
        let (used, total, pct) = gpu
            .map(|g| (g.vram_used_mb, g.vram_total_mb, g.vram_usage_pct))
            .unwrap_or((0.0, 0.0, 0.0));
        format!("{} ({})", format_gb_pair(used, total), format_pct(pct))
    } else {
        String::new()
    };
    let vram_lbl_w = measure_logical_w(measurer, "VRAM", FontRole::Label, s, font_delta);
    let vram_val_w = measure_logical_w(measurer, &vram_txt, FontRole::Label, s, font_delta);
    if has_gpu && items.vram {
        needed_w = needed_w.max(pad * 2.0 + vram_lbl_w + pair_gap + vram_val_w + right_pad);
    }

    let show_mouse_footer = items.mouse_hz && !mouse_drawn_in_fps;
    let ram_val = if items.ram {
        format!(
            "{} ({})",
            format_gb_pair(snapshot.memory.used_mb, snapshot.memory.total_mb),
            format_pct(snapshot.memory.usage_pct)
        )
    } else {
        String::new()
    };
    let ram_lbl_w = measure_logical_w(measurer, "RAM", FontRole::Label, s, font_delta);
    let ram_val_w = measure_logical_w(measurer, &ram_val, FontRole::Label, s, font_delta);
    if items.ram {
        needed_w = needed_w.max(pad * 2.0 + ram_lbl_w + pair_gap + ram_val_w + right_pad);
    }

    let net_val = if items.network {
        let (down, up) = sum_network_kb(snapshot);
        format!("↓{} ↑{}", format_rate_kb(down), format_rate_kb(up))
    } else {
        String::new()
    };
    let net_lbl_w = measure_logical_w(measurer, "NET", FontRole::Label, s, font_delta);
    let net_val_w = measure_logical_w(measurer, &net_val, FontRole::Label, s, font_delta);
    if items.network {
        needed_w = needed_w.max(pad * 2.0 + net_lbl_w + pair_gap + net_val_w + right_pad);
    }

    let disk_t = max_disk_temp(snapshot);
    let disk_val = if items.disk_temp {
        format_temp_opt(disk_t)
    } else {
        String::new()
    };
    let disk_lbl_w = measure_logical_w(measurer, "DISK", FontRole::Label, s, font_delta);
    let disk_val_w = measure_logical_w(measurer, &disk_val, FontRole::Label, s, font_delta);
    if items.disk_temp {
        needed_w = needed_w.max(pad * 2.0 + disk_lbl_w + pair_gap + disk_val_w + right_pad);
    }

    let mouse_val = if show_mouse_footer {
        snapshot
            .fps
            .mouse_polling_hz
            .map(|v| format!("{v}Hz"))
            .unwrap_or_else(|| "--Hz".to_string())
    } else {
        String::new()
    };
    let mouse_lbl_w = measure_logical_w(measurer, "MOUSE", FontRole::Label, s, font_delta);
    let mouse_val_w = measure_logical_w(measurer, &mouse_val, FontRole::Label, s, font_delta);
    if show_mouse_footer {
        needed_w = needed_w.max(pad * 2.0 + mouse_lbl_w + pair_gap + mouse_val_w + right_pad);
    }

    let wx_lbl_w = measure_logical_w(measurer, "WX", FontRole::Label, s, font_delta);
    let wx_val_w = weather_text
        .as_deref()
        .map(|w| measure_logical_w(measurer, w, FontRole::Label, s, font_delta))
        .unwrap_or(0.0);
    if weather_text.is_some() {
        needed_w = needed_w.max(pad * 2.0 + wx_lbl_w + pair_gap + wx_val_w + right_pad);
    }

    let base_w = needed_w.clamp(228.0, 340.0);
    let inner_w = base_w - pad * 2.0;

    let mut labels = Vec::new();
    let mut bars = Vec::new();
    let mut dividers = Vec::new();
    let mut graph = None;
    let mut y = 10.0f32;

    // Header (18px)
    push_lr_pair(
        &mut labels,
        pad,
        y,
        inner_w,
        16.0,
        s,
        header_gap,
        right_pad,
        (title, pal.text, FontRole::Title, title_w),
        (badge, pal.muted, FontRole::Small, badge_w),
    );
    y += 20.0;

    // FPS Hero section — folded completely when no valid FPS samples exist.
    if show_fps_hero {
        dividers.push(DrawDivider {
            x1: pad * s,
            y1: y * s,
            x2: (base_w - pad) * s,
            y2: y * s,
            color: pal.divider,
        });
        y += 7.0;

        labels.push(lbl(
            RectF::new(pad * s, y * s, hero_left_w * s, 26.0 * s),
            hero_fps_txt,
            fps_color(snapshot.fps.fps, c),
            FontRole::HeroValue,
            TextAlign::Left,
        ));
        labels.push(lbl(
            RectF::new(pad * s, (y + 25.0) * s, 44.0 * s, 13.0 * s),
            "FPS".to_string(),
            pal.tag_fps,
            FontRole::Label,
            TextAlign::Left,
        ));

        let right_x = pad + hero_left_w;
        let right_avail = (inner_w - hero_left_w).max(0.0);
        let mut sy = y;
        for (name, val, col, nw, vw) in stat_rows {
            push_lr_pair(
                &mut labels,
                right_x,
                sy,
                right_avail,
                13.5,
                s,
                pair_gap,
                right_pad,
                (name.to_string(), pal.muted, FontRole::Label, nw),
                (val, col, FontRole::Small, vw),
            );
            sy += 14.5;
        }
        y = (y + 40.0).max(sy + 3.0);
    }

    if has_fps && has_hist && items.frame_time_graph {
        let gh = 40.0;
        graph = Some(make_graph(
            RectF::new(pad * s, y * s, inner_w * s, gh * s),
            String::new(),
            &snapshot.fps.frame_time_history_ms,
            pal.tag_cpu,
            &pal,
            true,
            None,
        ));
        y += gh + 8.0;
    }

    // CPU section
    if has_cpu {
        dividers.push(DrawDivider {
            x1: pad * s,
            y1: y * s,
            x2: (base_w - pad) * s,
            y2: y * s,
            color: pal.divider,
        });
        y += 6.0;
        let temp_col = snapshot
            .cpu
            .temp_c
            .map(|t| temp_color(t, c))
            .unwrap_or(pal.text);
        let tag_box_w = cpu_tag_w + 4.0;
        let pct_box_w = cpu_pct_w + 2.0;
        let detail_box_w = if cpu_detail.is_empty() {
            0.0
        } else {
            (cpu_detail_w + right_pad).min(inner_w)
        };
        let max_left_after_detail = if cpu_detail.is_empty() {
            inner_w
        } else {
            (inner_w - detail_box_w - detail_gap).max(0.0)
        };
        let tag_clamped = tag_box_w.min(max_left_after_detail);
        let pct_clamped = pct_box_w.min((max_left_after_detail - tag_clamped).max(0.0));
        labels.push(lbl(
            RectF::new(pad * s, y * s, tag_clamped * s, 14.0 * s),
            "CPU".to_string(),
            pal.tag_cpu,
            FontRole::Tag,
            TextAlign::Left,
        ));
        labels.push(lbl(
            RectF::new((pad + tag_clamped) * s, y * s, pct_clamped * s, 14.0 * s),
            cpu_pct_txt,
            pal.text,
            FontRole::Small,
            TextAlign::Left,
        ));
        if !cpu_detail.is_empty() {
            labels.push(lbl(
                RectF::new(
                    (base_w - pad - detail_box_w) * s,
                    y * s,
                    detail_box_w * s,
                    14.0 * s,
                ),
                cpu_detail,
                if items.cpu_temp { temp_col } else { pal.text },
                FontRole::Small,
                TextAlign::Right,
            ));
        }
        y += 16.0;
        bars.push(DrawBar {
            rect: RectF::new(pad * s, y * s, inner_w * s, 4.0 * s),
            ratio: (snapshot.cpu.total_usage_pct / 100.0).clamp(0.0, 1.0),
            fill: pal.tag_cpu,
            track: pal.track,
            radius: 2.0 * s,
        });
        y += 8.0;
        if show_pe {
            push_lr_pair(
                &mut labels,
                pad,
                y,
                inner_w,
                13.0,
                s,
                pair_gap,
                right_pad,
                (pe_left_txt, pal.tag_cpu, FontRole::Label, pe_left_w),
                (pe_right_txt, pal.tag_ecore, FontRole::Label, pe_right_w),
            );
            y += 15.0;
        }
    }

    // GPU section
    if has_gpu {
        dividers.push(DrawDivider {
            x1: pad * s,
            y1: y * s,
            x2: (base_w - pad) * s,
            y2: y * s,
            color: pal.divider,
        });
        y += 6.0;
        let temp_col = gpu
            .and_then(|g| g.temp_c)
            .map(|t| temp_color(t, c))
            .unwrap_or(pal.text);
        let tag_box_w = gpu_tag_w + 4.0;
        let pct_box_w = gpu_pct_w + 2.0;
        let detail_box_w = if gpu_detail.is_empty() {
            0.0
        } else {
            (gpu_detail_w + right_pad).min(inner_w)
        };
        let max_left_after_detail = if gpu_detail.is_empty() {
            inner_w
        } else {
            (inner_w - detail_box_w - detail_gap).max(0.0)
        };
        let tag_clamped = tag_box_w.min(max_left_after_detail);
        let pct_clamped = pct_box_w.min((max_left_after_detail - tag_clamped).max(0.0));
        labels.push(lbl(
            RectF::new(pad * s, y * s, tag_clamped * s, 14.0 * s),
            "GPU".to_string(),
            pal.tag_gpu,
            FontRole::Tag,
            TextAlign::Left,
        ));
        labels.push(lbl(
            RectF::new((pad + tag_clamped) * s, y * s, pct_clamped * s, 14.0 * s),
            gpu_pct_txt,
            pal.text,
            FontRole::Small,
            TextAlign::Left,
        ));
        if !gpu_detail.is_empty() {
            labels.push(lbl(
                RectF::new(
                    (base_w - pad - detail_box_w) * s,
                    y * s,
                    detail_box_w * s,
                    14.0 * s,
                ),
                gpu_detail,
                if items.gpu_temp { temp_col } else { pal.text },
                FontRole::Small,
                TextAlign::Right,
            ));
        }
        y += 16.0;
        bars.push(DrawBar {
            rect: RectF::new(pad * s, y * s, inner_w * s, 4.0 * s),
            ratio: (gpu_usage / 100.0).clamp(0.0, 1.0),
            fill: pal.tag_gpu,
            track: pal.track,
            radius: 2.0 * s,
        });
        y += 8.0;
        if items.vram {
            push_lr_pair(
                &mut labels,
                pad,
                y,
                inner_w,
                14.0,
                s,
                pair_gap,
                right_pad,
                ("VRAM".to_string(), pal.tag_vram, FontRole::Label, vram_lbl_w),
                (vram_txt, pal.text, FontRole::Label, vram_val_w),
            );
            y += 16.0;
        }
    }

    // System footer
    if items.ram || items.network || items.disk_temp || show_mouse_footer || weather_text.is_some()
    {
        dividers.push(DrawDivider {
            x1: pad * s,
            y1: y * s,
            x2: (base_w - pad) * s,
            y2: y * s,
            color: pal.divider,
        });
        y += 6.0;
        if items.ram {
            push_lr_pair(
                &mut labels,
                pad,
                y,
                inner_w,
                14.0,
                s,
                pair_gap,
                right_pad,
                ("RAM".to_string(), pal.tag_ram, FontRole::Label, ram_lbl_w),
                (ram_val, pal.text, FontRole::Label, ram_val_w),
            );
            y += 16.0;
        }
        if items.network {
            push_lr_pair(
                &mut labels,
                pad,
                y,
                inner_w,
                14.0,
                s,
                pair_gap,
                right_pad,
                ("NET".to_string(), pal.tag_net, FontRole::Label, net_lbl_w),
                (net_val, pal.text, FontRole::Label, net_val_w),
            );
            y += 16.0;
        }
        if items.disk_temp {
            push_lr_pair(
                &mut labels,
                pad,
                y,
                inner_w,
                14.0,
                s,
                pair_gap,
                right_pad,
                ("DISK".to_string(), pal.tag_disk, FontRole::Label, disk_lbl_w),
                (
                    disk_val,
                    disk_t.map(|v| temp_color(v, c)).unwrap_or(pal.muted),
                    FontRole::Label,
                    disk_val_w,
                ),
            );
            y += 16.0;
        }
        if show_mouse_footer {
            push_lr_pair(
                &mut labels,
                pad,
                y,
                inner_w,
                14.0,
                s,
                pair_gap,
                right_pad,
                ("MOUSE".to_string(), pal.muted, FontRole::Label, mouse_lbl_w),
                (mouse_val, pal.text, FontRole::Label, mouse_val_w),
            );
            y += 16.0;
        }
        if let Some(wx_text) = weather_text {
            push_lr_pair(
                &mut labels,
                pad,
                y,
                inner_w,
                14.0,
                s,
                pair_gap,
                right_pad,
                ("WX".to_string(), pal.tag_weather, FontRole::Label, wx_lbl_w),
                (wx_text, pal.text, FontRole::Label, wx_val_w),
            );
            y += 16.0;
        }
    }

    let base_h = (y + 6.0).max(76.0);
    let width = (base_w * s).round().max(1.0) as u32;
    let height = (base_h * s).round().max(1.0) as u32;

    OverlayScene {
        width,
        height,
        scale: s,
        corner_radius: card_corner_radius(config) * s,
        bg_color: pal.bg,
        bg_blur: config.bg_blur,
        font_family,
        font_size_delta: font_delta,
        border_color: pal.border,
        text_edge: edge,
        accent_bar: None,
        labels,
        bars,
        bar_grids: Vec::new(),
        dividers,
        graph,
    }
}

fn build_full_monitor(
    config: &OverlayConfig,
    snapshot: &MetricsSnapshot,
    s: f32,
    measurer: &mut dyn TextMeasurer,
) -> OverlayScene {
    let pal = build_palette(config);
    let c = &config.colors;
    let font_family = config.font_family.trim().to_string();
    let font_delta = clamp_font_size_delta(config.font_size_delta);
    let weather_text = active_weather_text(config, snapshot);
    let edge = resolve_text_edge(config.text_edge, pal.opacity, OverlayPreset::FullMonitor);
    let gpu = select_primary_gpu(&snapshot.gpus);
    let has_fps = has_valid_fps(snapshot);

    let pad = 12.0f32;
    let right_pad = 4.0f32;
    let pair_gap = 10.0f32;
    let bar_gap = 6.0f32;
    let mut needed_w = 320.0f32;

    // Pre-format and measure every row so `base_w` dynamically fits cleanly in [320, 400].
    let title = snapshot
        .active_session
        .as_ref()
        .map(|sess| truncate_chars(&sess.exe_name, 18))
        .unwrap_or_else(|| "WATCHGAME".to_string());
    let badge = header_badge(snapshot, true);
    let title_w = measure_logical_w(measurer, &title, FontRole::Title, s, font_delta);
    let badge_w = measure_logical_w(measurer, &badge, FontRole::Small, s, font_delta);
    needed_w = needed_w.max(pad * 2.0 + title_w + pair_gap + badge_w + right_pad);

    let hero_txt = format_fps(snapshot.fps.fps);
    let lows_txt = format!(
        "1%L {}  .1%L {}",
        format_fps(snapshot.fps.fps_1_low),
        format_fps(snapshot.fps.fps_01_low)
    );
    let ft_txt = format!("FT {}", format_ms(snapshot.fps.frame_time_ms));
    let left_fps_w = measure_logical_w(measurer, &hero_txt, FontRole::HeroValue, s, font_delta)
        .max(measure_logical_w(measurer, &lows_txt, FontRole::Label, s, font_delta))
        .max(measure_logical_w(measurer, &ft_txt, FontRole::Label, s, font_delta))
        .max(96.0);
    if has_fps {
        needed_w = needed_w.max(pad * 2.0 + left_fps_w + 8.0 + 160.0);
    }

    let cpu_header = truncate_chars(
        if snapshot.cpu.model_name.trim().is_empty() {
            "CPU"
        } else {
            snapshot.cpu.model_name.trim()
        },
        26,
    );
    let cpu_stats = format!(
        "{} · {} · {}",
        format_pct(snapshot.cpu.total_usage_pct),
        format_temp_opt(snapshot.cpu.temp_c),
        format_power_opt(snapshot.cpu.power_w)
    );
    let cpu_header_w = measure_logical_w(measurer, &cpu_header, FontRole::Small, s, font_delta);
    let cpu_stats_w = measure_logical_w(measurer, &cpu_stats, FontRole::Small, s, font_delta);
    needed_w = needed_w.max(pad * 2.0 + cpu_header_w + pair_gap + cpu_stats_w + right_pad);

    let p_pct = snapshot
        .cpu
        .p_core_usage_pct
        .unwrap_or(snapshot.cpu.total_usage_pct);
    let p_clk = snapshot
        .cpu
        .p_core_clock_mhz
        .unwrap_or(snapshot.cpu.avg_clock_mhz);
    let p_lbl = format!("P-CORE ({})", snapshot.cpu.p_core_count);
    let p_val = format!("{} · {}", format_pct(p_pct), format_clock_ghz(p_clk));
    let p_lbl_w = measure_logical_w(measurer, &p_lbl, FontRole::Label, s, font_delta);
    let p_val_w = measure_logical_w(measurer, &p_val, FontRole::Label, s, font_delta);

    let e_pct = snapshot
        .cpu
        .e_core_usage_pct
        .unwrap_or(snapshot.cpu.total_usage_pct);
    let e_clk = snapshot
        .cpu
        .e_core_clock_mhz
        .unwrap_or(snapshot.cpu.avg_clock_mhz);
    let e_lbl = format!("E-CORE ({})", snapshot.cpu.e_core_count);
    let e_val = format!("{} · {}", format_pct(e_pct), format_clock_ghz(e_clk));
    let e_lbl_w = measure_logical_w(measurer, &e_lbl, FontRole::Label, s, font_delta);
    let e_val_w = measure_logical_w(measurer, &e_val, FontRole::Label, s, font_delta);
    let pe_lbl_w = p_lbl_w.max(e_lbl_w).max(62.0) + 2.0;
    let pe_val_w = p_val_w.max(e_val_w) + right_pad;
    needed_w = needed_w.max(pad * 2.0 + pe_lbl_w + bar_gap * 2.0 + 72.0 + pe_val_w);

    let gpu_name = gpu
        .map(|g| truncate_chars(&g.name, 19))
        .unwrap_or_else(|| "GPU".to_string());
    let gpu_usage = gpu.map(|g| g.usage_pct).unwrap_or(0.0);
    let gpu_temp = gpu.and_then(|g| g.temp_c);
    let gpu_clk = gpu.and_then(|g| g.clock_mhz);
    let gpu_pwr = gpu.and_then(|g| g.power_w);
    let gpu_fan = gpu.and_then(|g| g.fan_pct);
    let mut gpu_stats = format!(
        "{} · {} · {} · {}",
        format_pct(gpu_usage),
        format_temp_opt(gpu_temp),
        format_clock_mhz_opt(gpu_clk),
        format_power_opt(gpu_pwr)
    );
    if let Some(fan) = gpu_fan {
        gpu_stats.push_str(&format!(" · F{}", format_pct(fan)));
    }
    let gpu_name_w = measure_logical_w(measurer, &gpu_name, FontRole::Small, s, font_delta);
    let gpu_stats_w = measure_logical_w(measurer, &gpu_stats, FontRole::Small, s, font_delta);
    needed_w = needed_w.max(pad * 2.0 + gpu_name_w + pair_gap + gpu_stats_w + right_pad);

    let (v_used, v_tot, v_pct) = gpu
        .map(|g| (g.vram_used_mb, g.vram_total_mb, g.vram_usage_pct))
        .unwrap_or((0.0, 0.0, 0.0));
    let vram_val = format_gb_pair(v_used, v_tot);
    let vram_lbl_w = measure_logical_w(measurer, "VRAM", FontRole::Label, s, font_delta).max(40.0) + 2.0;
    let vram_val_w = measure_logical_w(measurer, &vram_val, FontRole::Label, s, font_delta) + right_pad;
    needed_w = needed_w.max(pad * 2.0 + vram_lbl_w + bar_gap * 2.0 + 72.0 + vram_val_w);

    let (net_down, net_up) = sum_network_kb(snapshot);
    let (disk_r, disk_w) = snapshot.disks.iter().fold((0.0f32, 0.0f32), |(r, w), d| {
        (r + d.read_mb_s.max(0.0), w + d.write_mb_s.max(0.0))
    });
    let disk_t = max_disk_temp(snapshot);

    let ram_left = format!(
        "RAM {} ({})",
        format_gb_pair(snapshot.memory.used_mb, snapshot.memory.total_mb),
        format_pct(snapshot.memory.usage_pct)
    );
    let net_right = format!("NET ↓{} ↑{}", format_rate_kb(net_down), format_rate_kb(net_up));
    let ram_left_w = measure_logical_w(measurer, &ram_left, FontRole::Label, s, font_delta);
    let net_right_w = measure_logical_w(measurer, &net_right, FontRole::Label, s, font_delta);
    needed_w = needed_w.max(pad * 2.0 + ram_left_w + pair_gap + net_right_w + right_pad);

    let disk_left = format!("DISK R {disk_r:.1} · W {disk_w:.1} MB/s");
    let right_bottom = match (disk_t, snapshot.fps.mouse_polling_hz) {
        (Some(t), Some(hz)) => format!("{t:.0}°C · {hz}Hz"),
        (Some(t), None) => format!("{t:.0}°C"),
        (None, Some(hz)) => format!("{hz}Hz"),
        (None, None) => "--".to_string(),
    };
    let disk_left_w = measure_logical_w(measurer, &disk_left, FontRole::Label, s, font_delta);
    let right_bottom_w = measure_logical_w(measurer, &right_bottom, FontRole::Label, s, font_delta);
    needed_w = needed_w.max(pad * 2.0 + disk_left_w + pair_gap + right_bottom_w + right_pad);

    let wx_lbl_w = measure_logical_w(measurer, "WX", FontRole::Label, s, font_delta);
    let wx_val_w = weather_text
        .as_deref()
        .map(|w| measure_logical_w(measurer, w, FontRole::Label, s, font_delta))
        .unwrap_or(0.0);
    if weather_text.is_some() {
        needed_w = needed_w.max(pad * 2.0 + wx_lbl_w + pair_gap + wx_val_w + right_pad);
    }

    let base_w = needed_w.clamp(320.0, 400.0);
    let inner_w = base_w - pad * 2.0;

    let mut labels = Vec::new();
    let mut bars = Vec::new();
    let mut bar_grids = Vec::new();
    let mut dividers = Vec::new();
    let mut graph = None;
    let mut y = 10.0f32;

    // Header (18px)
    push_lr_pair(
        &mut labels,
        pad,
        y,
        inner_w,
        16.0,
        s,
        pair_gap,
        right_pad,
        (title, pal.text, FontRole::Title, title_w),
        (badge, pal.muted, FontRole::Small, badge_w),
    );
    y += 20.0;
    dividers.push(DrawDivider {
        x1: pad * s,
        y1: y * s,
        x2: (base_w - pad) * s,
        y2: y * s,
        color: pal.divider,
    });
    y += 7.0;

    // FPS + large FT graph (or compact idle line when no FPS)
    if has_fps {
        labels.push(lbl(
            RectF::new(pad * s, y * s, left_fps_w * s, 24.0 * s),
            hero_txt,
            fps_color(snapshot.fps.fps, c),
            FontRole::HeroValue,
            TextAlign::Left,
        ));
        labels.push(lbl(
            RectF::new(pad * s, (y + 24.0) * s, (left_fps_w + 2.0) * s, 13.0 * s),
            lows_txt,
            pal.muted,
            FontRole::Label,
            TextAlign::Left,
        ));
        labels.push(lbl(
            RectF::new(pad * s, (y + 37.0) * s, (left_fps_w + 2.0) * s, 13.0 * s),
            ft_txt,
            pal.text,
            FontRole::Label,
            TextAlign::Left,
        ));

        let graph_x = pad + left_fps_w + 8.0;
        let graph_w = (base_w - pad - graph_x).max(120.0);
        graph = Some(make_graph(
            RectF::new(graph_x * s, y * s, graph_w * s, 50.0 * s),
            String::new(),
            &snapshot.fps.frame_time_history_ms,
            pal.tag_cpu,
            &pal,
            true,
            Some(33.33),
        ));
        y += 56.0;
    } else {
        let is_admin = matches!(snapshot.etw_status, EtwStatus::AccessDeniedNeedsAdmin);
        let msg = if is_admin {
            "需管理员启用 ETW"
        } else {
            "等待游戏画面呈现 · ETW 已就绪"
        };
        labels.push(lbl(
            RectF::new(pad * s, y * s, inner_w * s, 18.0 * s),
            msg.to_string(),
            if is_admin { pal.warn } else { pal.muted },
            FontRole::Label,
            TextAlign::Left,
        ));
        y += 22.0;
    }

    dividers.push(DrawDivider {
        x1: pad * s,
        y1: y * s,
        x2: (base_w - pad) * s,
        y2: y * s,
        color: pal.divider,
    });
    y += 7.0;

    // CPU hybrid overview
    push_lr_pair(
        &mut labels,
        pad,
        y,
        inner_w,
        14.0,
        s,
        pair_gap,
        right_pad,
        (cpu_header, pal.text, FontRole::Small, cpu_header_w),
        (
            cpu_stats,
            snapshot
                .cpu
                .temp_c
                .map(|t| temp_color(t, c))
                .unwrap_or(pal.tag_cpu),
            FontRole::Small,
            cpu_stats_w,
        ),
    );
    y += 17.0;

    // P-Core & E-Core rows
    let pe_bar_x = pad + pe_lbl_w + bar_gap;
    let pe_bar_w = (inner_w - pe_lbl_w - pe_val_w - bar_gap * 2.0).max(20.0);
    labels.push(lbl(
        RectF::new(pad * s, y * s, pe_lbl_w * s, 13.0 * s),
        p_lbl,
        pal.tag_cpu,
        FontRole::Label,
        TextAlign::Left,
    ));
    bars.push(DrawBar {
        rect: RectF::new(pe_bar_x * s, (y + 4.0) * s, pe_bar_w * s, 5.0 * s),
        ratio: (p_pct / 100.0).clamp(0.0, 1.0),
        fill: pal.tag_cpu,
        track: pal.track,
        radius: 2.5 * s,
    });
    labels.push(lbl(
        RectF::new((base_w - pad - pe_val_w) * s, y * s, pe_val_w * s, 13.0 * s),
        p_val,
        pal.text,
        FontRole::Label,
        TextAlign::Right,
    ));
    y += 16.0;

    labels.push(lbl(
        RectF::new(pad * s, y * s, pe_lbl_w * s, 13.0 * s),
        e_lbl,
        pal.tag_ecore,
        FontRole::Label,
        TextAlign::Left,
    ));
    bars.push(DrawBar {
        rect: RectF::new(pe_bar_x * s, (y + 4.0) * s, pe_bar_w * s, 5.0 * s),
        ratio: (e_pct / 100.0).clamp(0.0, 1.0),
        fill: pal.tag_ecore,
        track: pal.track,
        radius: 2.5 * s,
    });
    labels.push(lbl(
        RectF::new((base_w - pad - pe_val_w) * s, y * s, pe_val_w * s, 13.0 * s),
        e_val,
        pal.text,
        FontRole::Label,
        TextAlign::Right,
    ));
    y += 18.0;

    // Dedicated vertical per-core utilization matrix (up to 32 logical cores).
    let core_count = snapshot.cpu.per_core_usage_pct.len().min(MAX_BAR_GRID_CORES);
    if core_count > 0 {
        let grid_h = 32.0f32;
        let core_items: Vec<CoreBarItem> = snapshot
            .cpu
            .per_core_usage_pct
            .iter()
            .take(core_count)
            .enumerate()
            .map(|(idx, &usage_pct)| CoreBarItem {
                usage_pct: if usage_pct.is_finite() {
                    usage_pct.clamp(0.0, 100.0)
                } else {
                    0.0
                },
                is_p_core: snapshot
                    .cpu
                    .per_core_is_p_core
                    .get(idx)
                    .copied()
                    .unwrap_or(true),
            })
            .collect();
        bar_grids.push(DrawBarGrid {
            rect: RectF::new(pad * s, y * s, inner_w * s, grid_h * s),
            items: core_items,
            p_color: pal.tag_cpu,
            e_color: pal.tag_ecore,
            high_cap_color: pal.warn,
            track_color: RgbaColor {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 0.10,
            },
            gap: 2.0 * s,
            radius: 1.5 * s,
            cap_height: 1.5 * s,
        });
        y += grid_h + 7.0;
    }

    dividers.push(DrawDivider {
        x1: pad * s,
        y1: y * s,
        x2: (base_w - pad) * s,
        y2: y * s,
        color: pal.divider,
    });
    y += 7.0;

    // GPU & VRAM section
    push_lr_pair(
        &mut labels,
        pad,
        y,
        inner_w,
        14.0,
        s,
        pair_gap,
        right_pad,
        (gpu_name, pal.tag_gpu, FontRole::Small, gpu_name_w),
        (
            gpu_stats,
            gpu_temp.map(|t| temp_color(t, c)).unwrap_or(pal.text),
            FontRole::Small,
            gpu_stats_w,
        ),
    );
    y += 16.0;
    bars.push(DrawBar {
        rect: RectF::new(pad * s, y * s, inner_w * s, 4.5 * s),
        ratio: (gpu_usage / 100.0).clamp(0.0, 1.0),
        fill: pal.tag_gpu,
        track: pal.track,
        radius: 2.2 * s,
    });
    y += 9.0;

    let vram_bar_x = pad + vram_lbl_w + bar_gap;
    let vram_bar_w = (inner_w - vram_lbl_w - vram_val_w - bar_gap * 2.0).max(20.0);
    labels.push(lbl(
        RectF::new(pad * s, y * s, vram_lbl_w * s, 13.0 * s),
        "VRAM".to_string(),
        pal.tag_vram,
        FontRole::Label,
        TextAlign::Left,
    ));
    bars.push(DrawBar {
        rect: RectF::new(vram_bar_x * s, (y + 4.0) * s, vram_bar_w * s, 4.5 * s),
        ratio: (v_pct / 100.0).clamp(0.0, 1.0),
        fill: pal.tag_vram,
        track: pal.track,
        radius: 2.2 * s,
    });
    labels.push(lbl(
        RectF::new((base_w - pad - vram_val_w) * s, y * s, vram_val_w * s, 13.0 * s),
        vram_val,
        pal.text,
        FontRole::Label,
        TextAlign::Right,
    ));
    y += 16.0;

    // Bottom 2-column compact table (RAM + DISK R/W | NET + DISK °C / MOUSE)
    dividers.push(DrawDivider {
        x1: pad * s,
        y1: y * s,
        x2: (base_w - pad) * s,
        y2: y * s,
        color: pal.divider,
    });
    y += 6.0;

    push_lr_pair(
        &mut labels,
        pad,
        y,
        inner_w,
        15.0,
        s,
        pair_gap,
        right_pad,
        (ram_left, pal.tag_ram, FontRole::Label, ram_left_w),
        (net_right, pal.tag_net, FontRole::Label, net_right_w),
    );
    y += 15.0;

    push_lr_pair(
        &mut labels,
        pad,
        y,
        inner_w,
        15.0,
        s,
        pair_gap,
        right_pad,
        (disk_left, pal.tag_disk, FontRole::Label, disk_left_w),
        (
            right_bottom,
            disk_t.map(|t| temp_color(t, c)).unwrap_or(pal.muted),
            FontRole::Label,
            right_bottom_w,
        ),
    );
    y += 17.0;

    if let Some(wx_text) = weather_text {
        push_lr_pair(
            &mut labels,
            pad,
            y,
            inner_w,
            15.0,
            s,
            pair_gap,
            right_pad,
            ("WX".to_string(), pal.tag_weather, FontRole::Label, wx_lbl_w),
            (wx_text, pal.text, FontRole::Label, wx_val_w),
        );
        y += 16.0;
    }

    let base_h = (y + 6.0).max(168.0);
    let width = (base_w * s).round().max(1.0) as u32;
    let height = (base_h * s).round().max(1.0) as u32;

    OverlayScene {
        width,
        height,
        scale: s,
        corner_radius: card_corner_radius(config) * s,
        bg_color: pal.bg,
        bg_blur: config.bg_blur,
        font_family,
        font_size_delta: font_delta,
        border_color: pal.border,
        text_edge: edge,
        accent_bar: None,
        labels,
        bars,
        bar_grids,
        dividers,
        graph,
    }
}
