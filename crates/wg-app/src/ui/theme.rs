use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Shadow, Stroke,
    Vec2,
};
use wg_core::config::ThemeMode;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWINDOWATTRIBUTE, DWMWA_USE_IMMERSIVE_DARK_MODE,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::window_layout::find_own_window_by_title;

pub const FONT_BOLD_NAME: &str = "cjk_bold";

// MIUIX (HyperOS) 同心圆角层级
pub const RADIUS_CARD: u8 = 16;
pub const RADIUS_MODAL: u8 = 20;
pub const RADIUS_INNER: u8 = 12;
pub const RADIUS_CONTROL: u8 = 10;
pub const RADIUS_SMALL: u8 = 8;

// 统一等高卡片尺寸令牌
pub const OVERVIEW_TOP_CARD_H: f32 = 178.0;
pub const OVERVIEW_BOTTOM_CARD_H: f32 = 260.0;
pub const FPS_HERO_H: f32 = 138.0;
pub const STUDIO_PREVIEW_H: f32 = 112.0;
pub const STUDIO_CARD_MIN_H: f32 = 388.0;
pub const GAMES_CARD_MIN_H: f32 = 520.0;
pub const SETTINGS_CARD_MIN_H: f32 = 330.0;
pub const SELF_CHECK_KPI_H: f32 = 80.0;

#[derive(Debug, Clone, Copy)]
pub struct MiuixPalette {
    pub is_dark: bool,
    pub bg_canvas: Color32,
    pub bg_sidebar: Color32,
    pub bg_surface: Color32,
    pub bg_elevated: Color32,
    pub bg_hover: Color32,
    pub bg_active: Color32,
    pub bg_inset: Color32,
    pub border_hairline: Color32,
    pub border_control: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_tertiary: Color32,
    pub primary_fill: Color32,
    pub primary_accent: Color32,
    pub primary_soft: Color32,
    pub primary_text: Color32,
    pub p_core_accent: Color32,
    pub p_core_soft: Color32,
    pub p_core_text: Color32,
    pub e_core_accent: Color32,
    pub e_core_soft: Color32,
    pub e_core_text: Color32,
    pub status_ok: Color32,
    pub status_ok_text: Color32,
    pub status_ok_soft: Color32,
    pub status_warn: Color32,
    pub status_warn_text: Color32,
    pub status_warn_soft: Color32,
    pub status_danger: Color32,
    pub status_danger_text: Color32,
    pub status_danger_soft: Color32,
    pub ram_accent: Color32,
    pub disk_accent: Color32,
    pub frametime_accent: Color32,
    pub compare_b_accent: Color32,
    pub on_primary: Color32,
    pub switch_track_off: Color32,
    pub chart_grid: Color32,
    pub card_shadow: Shadow,
    pub popup_shadow: Shadow,
}

impl MiuixPalette {
    /// 云白浅色主题 (HyperOS Light)
    pub fn light() -> Self {
        Self {
            is_dark: false,
            bg_canvas: Color32::from_rgb(0xF7, 0xF7, 0xF7),
            bg_sidebar: Color32::from_rgb(0xF0, 0xF2, 0xF5),
            bg_surface: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            bg_elevated: Color32::from_rgb(0xF1, 0xF3, 0xF6),
            bg_hover: Color32::from_rgb(0xE7, 0xEB, 0xF0),
            bg_active: Color32::from_rgb(0xDC, 0xE2, 0xEA),
            bg_inset: Color32::from_rgb(0xEC, 0xEF, 0xF3),
            border_hairline: Color32::from_rgb(0xE3, 0xE6, 0xEC),
            border_control: Color32::from_rgb(0x82, 0x89, 0x97),
            text_primary: Color32::from_rgb(0x18, 0x1A, 0x20),
            text_secondary: Color32::from_rgb(0x52, 0x58, 0x64),
            text_tertiary: Color32::from_rgb(0x66, 0x6E, 0x7D),
            primary_fill: Color32::from_rgb(0x1D, 0x6C, 0xE8),
            primary_accent: Color32::from_rgb(0x34, 0x82, 0xFF),
            primary_soft: Color32::from_rgb(0xEB, 0xF3, 0xFF),
            primary_text: Color32::from_rgb(0x14, 0x56, 0xC6),
            p_core_accent: Color32::from_rgb(0x2B, 0x7B, 0xF6),
            p_core_soft: Color32::from_rgb(0xEA, 0xF2, 0xFF),
            p_core_text: Color32::from_rgb(0x16, 0x58, 0xC9),
            e_core_accent: Color32::from_rgb(0x16, 0xA3, 0x60),
            e_core_soft: Color32::from_rgb(0xE8, 0xF8, 0xEF),
            e_core_text: Color32::from_rgb(0x0E, 0x7A, 0x46),
            status_ok: Color32::from_rgb(0x16, 0xA3, 0x60),
            status_ok_text: Color32::from_rgb(0x0E, 0x7A, 0x46),
            status_ok_soft: Color32::from_rgb(0xE8, 0xF8, 0xEF),
            status_warn: Color32::from_rgb(0xDF, 0x80, 0x12),
            status_warn_text: Color32::from_rgb(0x9E, 0x52, 0x04),
            status_warn_soft: Color32::from_rgb(0xFF, 0xF4, 0xE5),
            status_danger: Color32::from_rgb(0xD9, 0x36, 0x3E),
            status_danger_text: Color32::from_rgb(0xC2, 0x26, 0x2E),
            status_danger_soft: Color32::from_rgb(0xFD, 0xEC, 0xEE),
            ram_accent: Color32::from_rgb(0xDB, 0x27, 0x77),
            disk_accent: Color32::from_rgb(0xEA, 0x58, 0x0C),
            frametime_accent: Color32::from_rgb(0x63, 0x66, 0xF1),
            compare_b_accent: Color32::from_rgb(0x7C, 0x3A, 0xED),
            on_primary: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            switch_track_off: Color32::from_rgb(0xD2, 0xD7, 0xE0),
            chart_grid: Color32::from_rgb(0xDD, 0xE2, 0xEA),
            card_shadow: Shadow {
                offset: [0, 2],
                blur: 10,
                spread: 0,
                color: Color32::from_rgba_unmultiplied(18, 24, 38, 12),
            },
            popup_shadow: Shadow {
                offset: [0, 6],
                blur: 20,
                spread: 0,
                color: Color32::from_rgba_unmultiplied(18, 24, 38, 28),
            },
        }
    }

    /// 曜石深色主题 (HyperOS Dark)
    pub fn dark() -> Self {
        Self {
            is_dark: true,
            bg_canvas: Color32::from_rgb(0x0F, 0x10, 0x14),
            bg_sidebar: Color32::from_rgb(0x14, 0x16, 0x1B),
            bg_surface: Color32::from_rgb(0x1B, 0x1D, 0x22),
            bg_elevated: Color32::from_rgb(0x26, 0x29, 0x30),
            bg_hover: Color32::from_rgb(0x30, 0x34, 0x3E),
            bg_active: Color32::from_rgb(0x3A, 0x3F, 0x4B),
            bg_inset: Color32::from_rgb(0x14, 0x16, 0x1B),
            border_hairline: Color32::from_rgb(0x2A, 0x2D, 0x36),
            border_control: Color32::from_rgb(0x65, 0x6B, 0x7A),
            text_primary: Color32::from_rgb(0xF0, 0xF2, 0xF5),
            text_secondary: Color32::from_rgb(0xA6, 0xAC, 0xB8),
            text_tertiary: Color32::from_rgb(0x88, 0x8F, 0x9E),
            primary_fill: Color32::from_rgb(0x19, 0x61, 0xD1),
            primary_accent: Color32::from_rgb(0x3B, 0x8B, 0xFF),
            primary_soft: Color32::from_rgb(0x1A, 0x2B, 0x45),
            primary_text: Color32::from_rgb(0x7A, 0xB3, 0xFF),
            p_core_accent: Color32::from_rgb(0x4D, 0x96, 0xFF),
            p_core_soft: Color32::from_rgb(0x1A, 0x2A, 0x42),
            p_core_text: Color32::from_rgb(0x7F, 0xB4, 0xFF),
            e_core_accent: Color32::from_rgb(0x34, 0xC7, 0x7B),
            e_core_soft: Color32::from_rgb(0x16, 0x30, 0x24),
            e_core_text: Color32::from_rgb(0x56, 0xDC, 0x95),
            status_ok: Color32::from_rgb(0x34, 0xC7, 0x7B),
            status_ok_text: Color32::from_rgb(0x52, 0xDA, 0x92),
            status_ok_soft: Color32::from_rgb(0x16, 0x30, 0x24),
            status_warn: Color32::from_rgb(0xF5, 0xA5, 0x24),
            status_warn_text: Color32::from_rgb(0xFF, 0xB8, 0x4D),
            status_warn_soft: Color32::from_rgb(0x33, 0x26, 0x14),
            status_danger: Color32::from_rgb(0xC7, 0x2E, 0x36),
            status_danger_text: Color32::from_rgb(0xFF, 0x7B, 0x80),
            status_danger_soft: Color32::from_rgb(0x38, 0x1C, 0x1F),
            ram_accent: Color32::from_rgb(0xF4, 0x72, 0xB6),
            disk_accent: Color32::from_rgb(0xFB, 0x92, 0x3C),
            frametime_accent: Color32::from_rgb(0x81, 0x8C, 0xF8),
            compare_b_accent: Color32::from_rgb(0xA7, 0x8B, 0xFA),
            on_primary: Color32::from_rgb(0xF5, 0xF7, 0xFA),
            switch_track_off: Color32::from_rgb(0x35, 0x38, 0x42),
            chart_grid: Color32::from_rgb(0x23, 0x27, 0x31),
            card_shadow: Shadow::NONE,
            popup_shadow: Shadow {
                offset: [0, 8],
                blur: 24,
                spread: 0,
                color: Color32::from_rgba_unmultiplied(0, 0, 0, 96),
            },
        }
    }

    pub fn for_dark(is_dark: bool) -> Self {
        if is_dark {
            Self::dark()
        } else {
            Self::light()
        }
    }
}

/// Snap requested text sizes onto a small type scale. epaint rasterizes a separate glyph atlas
/// entry for every distinct pixel size; quantizing cuts atlas memory and rasterization work
/// substantially for CJK interfaces without a visible layout change.
#[inline]
fn snap_font_size(size: f32) -> f32 {
    const SCALE: [f32; 11] = [10.0, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 18.0, 22.0, 28.0, 36.0];
    let mut best = SCALE[0];
    let mut best_d = f32::MAX;
    for s in SCALE {
        let d = (s - size).abs();
        if d < best_d {
            best = s;
            best_d = d;
        }
    }
    best
}

#[inline]
pub fn bold_font(size: f32) -> FontId {
    FontId::new(snap_font_size(size), FontFamily::Name(FONT_BOLD_NAME.into()))
}

#[inline]
pub fn regular_font(size: f32) -> FontId {
    FontId::proportional(snap_font_size(size))
}

#[inline]
pub fn mono_font(size: f32) -> FontId {
    FontId::monospace(snap_font_size(size))
}

pub fn resolve_is_dark(mode: ThemeMode, system_dark: bool) -> bool {
    match mode {
        ThemeMode::Auto => system_dark,
        ThemeMode::Light => false,
        ThemeMode::Dark => true,
    }
}

pub fn cycle_theme_mode(mode: ThemeMode) -> ThemeMode {
    match mode {
        ThemeMode::Auto => ThemeMode::Light,
        ThemeMode::Light => ThemeMode::Dark,
        ThemeMode::Dark => ThemeMode::Auto,
    }
}

pub fn theme_mode_short_label(mode: ThemeMode) -> &'static str {
    match mode {
        ThemeMode::Auto => "跟随系统",
        ThemeMode::Light => "云白浅色",
        ThemeMode::Dark => "曜石深色",
    }
}

pub fn theme_mode_tooltip(mode: ThemeMode) -> &'static str {
    match mode {
        ThemeMode::Auto => "外观：跟随系统（点击切换为云白浅色）",
        ThemeMode::Light => "外观：云白浅色（点击切换为曜石深色）",
        ThemeMode::Dark => "外观：曜石深色（点击切换为跟随系统）",
    }
}

pub fn detect_windows_dark_mode() -> bool {
    let mut val: u32 = 1;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut val as *mut u32 as *mut c_void),
            Some(&mut size),
        )
    };
    if status.is_ok() {
        val == 0
    } else {
        false
    }
}

fn read_first_existing(paths: &[String]) -> Option<Vec<u8>> {
    for p in paths {
        if let Ok(bytes) = std::fs::read(p) {
            return Some(bytes);
        }
    }
    None
}

pub fn install_miuix_fonts(ctx: &egui::Context) {
    // Start from an empty face set: egui's bundled Latin/emoji faces are several MB that this
    // Chinese-first UI never uses once a CJK face is available. Only fall back to the bundled
    // defaults when no system CJK font can be found.
    let mut fonts = FontDefinitions::default();
    fonts.font_data.clear();
    fonts.families.clear();

    let local_fonts_dir = std::env::var_os("LOCALAPPDATA")
        .map(|d| std::path::PathBuf::from(d).join("Microsoft").join("Windows").join("Fonts"))
        .unwrap_or_default();
    let local = |name: &str| local_fonts_dir.join(name).to_string_lossy().to_string();

    let regular_candidates = [
        local("MiSans-Regular.ttf"),
        "C:/Windows/Fonts/MiSans-Regular.ttf".to_string(),
        "C:/Windows/Fonts/msyh.ttc".to_string(),
        "C:/Windows/Fonts/simhei.ttf".to_string(),
        "C:/Windows/Fonts/segoeui.ttf".to_string(),
        "C:/Windows/Fonts/arial.ttf".to_string(),
    ];
    let bold_candidates = [
        local("MiSans-Semibold.ttf"),
        local("MiSans-Bold.ttf"),
        "C:/Windows/Fonts/MiSans-Semibold.ttf".to_string(),
        "C:/Windows/Fonts/MiSans-Bold.ttf".to_string(),
        "C:/Windows/Fonts/msyhbd.ttc".to_string(),
        "C:/Windows/Fonts/simhei.ttf".to_string(),
        "C:/Windows/Fonts/segoeuib.ttf".to_string(),
    ];
    let mono_candidates = [
        "C:/Windows/Fonts/CascadiaMono.ttf".to_string(),
        "C:/Windows/Fonts/consola.ttf".to_string(),
        "C:/Windows/Fonts/cour.ttf".to_string(),
    ];

    let Some(regular_bytes) = read_first_existing(&regular_candidates) else {
        // No usable system font: restore egui defaults and bind the bold family name to its
        // proportional family so `bold_font(...)` never panics on missing family bindings.
        let mut fallback = FontDefinitions::default();
        if let Some(prop) = fallback.families.get(&FontFamily::Proportional).cloned() {
            fallback.families.insert(FontFamily::Name(FONT_BOLD_NAME.into()), prop);
        }
        ctx.set_fonts(fallback);
        return;
    };
    fonts
        .font_data
        .insert("cjk_ui".to_owned(), Arc::new(FontData::from_owned(regular_bytes)));
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .push("cjk_ui".to_owned());

    let mut bold_chain = Vec::new();
    if let Some(bytes) = read_first_existing(&bold_candidates) {
        fonts
            .font_data
            .insert(FONT_BOLD_NAME.to_owned(), Arc::new(FontData::from_owned(bytes)));
        bold_chain.push(FONT_BOLD_NAME.to_owned());
    }
    bold_chain.push("cjk_ui".to_owned());
    fonts
        .families
        .insert(FontFamily::Name(FONT_BOLD_NAME.into()), bold_chain);

    let mono_entry = fonts.families.entry(FontFamily::Monospace).or_default();
    if let Some(bytes) = read_first_existing(&mono_candidates) {
        fonts
            .font_data
            .insert("ui_mono".to_owned(), Arc::new(FontData::from_owned(bytes)));
        mono_entry.push("ui_mono".to_owned());
    }
    mono_entry.push("cjk_ui".to_owned());

    ctx.set_fonts(fonts);
}

pub fn apply_miuix_visuals(ctx: &egui::Context, p: &MiuixPalette) {
    let mut visuals = if p.is_dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    visuals.dark_mode = p.is_dark;
    visuals.override_text_color = Some(p.text_primary);
    visuals.window_fill = p.bg_surface;
    visuals.panel_fill = p.bg_canvas;
    visuals.faint_bg_color = p.bg_inset;
    visuals.extreme_bg_color = p.bg_inset;
    visuals.window_stroke = Stroke::new(1.0_f32, p.border_hairline);
    visuals.window_corner_radius = CornerRadius::same(RADIUS_MODAL);
    visuals.menu_corner_radius = CornerRadius::same(RADIUS_INNER);
    visuals.window_shadow = p.popup_shadow;
    visuals.popup_shadow = p.popup_shadow;

    let r_ctrl = CornerRadius::same(RADIUS_CONTROL);

    visuals.widgets.noninteractive.bg_fill = p.bg_surface;
    visuals.widgets.noninteractive.weak_bg_fill = p.bg_surface;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border_hairline);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text_primary);
    visuals.widgets.noninteractive.corner_radius = r_ctrl;

    visuals.widgets.inactive.bg_fill = p.bg_elevated;
    visuals.widgets.inactive.weak_bg_fill = p.bg_elevated;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border_hairline);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.text_primary);
    visuals.widgets.inactive.corner_radius = r_ctrl;

    visuals.widgets.hovered.bg_fill = p.bg_hover;
    visuals.widgets.hovered.weak_bg_fill = p.bg_hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.border_control);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, p.text_primary);
    visuals.widgets.hovered.corner_radius = r_ctrl;

    visuals.widgets.active.bg_fill = p.bg_active;
    visuals.widgets.active.weak_bg_fill = p.bg_active;
    visuals.widgets.active.bg_stroke = Stroke::new(1.4_f32, p.primary_accent);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, p.text_primary);
    visuals.widgets.active.corner_radius = r_ctrl;

    visuals.widgets.open.bg_fill = p.bg_hover;
    visuals.widgets.open.weak_bg_fill = p.bg_hover;
    visuals.widgets.open.bg_stroke = Stroke::new(1.4_f32, p.primary_accent);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, p.text_primary);
    visuals.widgets.open.corner_radius = r_ctrl;

    visuals.selection.bg_fill = p.primary_soft;
    visuals.selection.stroke = Stroke::new(1.5_f32, p.primary_text);
    visuals.hyperlink_color = p.primary_text;
    visuals.warn_fg_color = p.status_warn_text;
    visuals.error_fg_color = p.status_danger_text;

    let target_theme = if p.is_dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    };
    ctx.set_theme(target_theme);
    ctx.set_visuals_of(egui::Theme::Dark, visuals.clone());
    ctx.set_visuals_of(egui::Theme::Light, visuals);

    ctx.style_mut(|style| {
        style.spacing.item_spacing = Vec2::new(8.0, 8.0);
        style.spacing.button_padding = Vec2::new(10.0, 5.0);
        style.spacing.interact_size.y = 26.0;
        style.spacing.combo_height = 240.0;
        style.spacing.scroll.bar_width = 6.0;
        style.spacing.scroll.floating = true;
    });
}

#[inline]
fn to_colorref(c: Color32) -> u32 {
    (c.r() as u32) | ((c.g() as u32) << 8) | ((c.b() as u32) << 16)
}

/// 按 `pid == GetCurrentProcessId()` + 标题精确匹配窗口并同步 DWM 沉浸式深浅色与标题栏颜色。
pub fn sync_window_dwm_theme(hwnd_atomic: &AtomicIsize, title: &str, p: &MiuixPalette) -> bool {
    let mut raw = hwnd_atomic.load(Ordering::Acquire);
    if raw == 0 {
        let Some(hwnd) = find_own_window_by_title(title) else {
            return false;
        };
        raw = hwnd.0 as isize;
        hwnd_atomic.store(raw, Ordering::Release);
    }
    if raw == 0 {
        return false;
    }

    let hwnd = HWND(raw as *mut c_void);
    let use_dark: i32 = i32::from(p.is_dark);
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &use_dark as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        )
    };
    let caption_color: u32 = to_colorref(p.bg_canvas);
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(35), // DWMWA_CAPTION_COLOR (Windows 11)
            &caption_color as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
        )
    };
    true
}

pub fn open_url(url: &str) -> Result<(), String> {
    let url_wide: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    let res = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(url_wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = res.0 as isize;
    if code <= 32 {
        Err(format!("无法打开浏览器链接 (code={code})"))
    } else {
        Ok(())
    }
}

pub fn fps_color(p: &MiuixPalette, fps: f32, good: f32, warn: f32) -> Color32 {
    if fps <= 0.0 {
        p.text_tertiary
    } else if fps >= good {
        p.status_ok_text
    } else if fps >= warn {
        p.status_warn_text
    } else {
        p.status_danger_text
    }
}

pub fn temp_colors(p: &MiuixPalette, temp: Option<f32>, warn: f32, crit: f32) -> (Color32, Color32, Color32) {
    match temp {
        None => (p.text_tertiary, p.text_secondary, p.bg_elevated),
        Some(t) if t >= crit => (p.status_danger, p.status_danger_text, p.status_danger_soft),
        Some(t) if t >= warn => (p.status_warn, p.status_warn_text, p.status_warn_soft),
        Some(_) => (p.status_ok, p.status_ok_text, p.status_ok_soft),
    }
}

pub fn format_duration(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_speed_kb(kb_s: f32) -> String {
    if kb_s >= 1024.0 {
        format!("{:.2} MB/s", kb_s / 1024.0)
    } else {
        format!("{:.0} KB/s", kb_s.max(0.0))
    }
}

/// 4-bucket frame-time distribution palette `(bar, text, soft_bg)` with WCAG AA text contrast.
pub fn histogram_bucket_colors(p: &MiuixPalette, idx: usize) -> (Color32, Color32, Color32) {
    if p.is_dark {
        match idx {
            0 => (Color32::from_rgb(0x38, 0xBD, 0xF8), Color32::from_rgb(0x7D, 0xD3, 0xFC), Color32::from_rgb(0x13, 0x2B, 0x3D)),
            1 => (Color32::from_rgb(0x34, 0xC7, 0x7B), Color32::from_rgb(0x52, 0xDA, 0x92), Color32::from_rgb(0x16, 0x30, 0x24)),
            2 => (Color32::from_rgb(0xF5, 0xA5, 0x24), Color32::from_rgb(0xFF, 0xB8, 0x4D), Color32::from_rgb(0x33, 0x26, 0x14)),
            _ => (Color32::from_rgb(0xE0, 0x52, 0x59), Color32::from_rgb(0xFF, 0x7B, 0x80), Color32::from_rgb(0x38, 0x1C, 0x1F)),
        }
    } else {
        match idx {
            0 => (Color32::from_rgb(0x0E, 0xA5, 0xE9), Color32::from_rgb(0x03, 0x69, 0xA1), Color32::from_rgb(0xE0, 0xF2, 0xFE)),
            1 => (Color32::from_rgb(0x16, 0xA3, 0x60), Color32::from_rgb(0x0E, 0x7A, 0x46), Color32::from_rgb(0xE8, 0xF8, 0xEF)),
            2 => (Color32::from_rgb(0xDF, 0x80, 0x12), Color32::from_rgb(0x9E, 0x52, 0x04), Color32::from_rgb(0xFF, 0xF4, 0xE5)),
            _ => (Color32::from_rgb(0xD9, 0x36, 0x3E), Color32::from_rgb(0xC2, 0x26, 0x2E), Color32::from_rgb(0xFD, 0xEC, 0xEE)),
        }
    }
}

/// 统一数据来源徽章配色（PawnIO MSR / NVML / ETW / PDH / ACPI / WIN / 回退）。
pub fn source_badge_colors(p: &MiuixPalette, source: &str) -> (Color32, Color32) {
    let lower = source.trim().to_ascii_lowercase();
    if lower.contains("pawnio") || lower.contains("msr") || lower.contains("nvml") {
        (p.status_ok_text, p.status_ok_soft)
    } else if lower.contains("etw") {
        (p.primary_text, p.primary_soft)
    } else if lower.contains("acpi") || lower.contains("fallback") || lower.contains("回退") {
        (p.status_warn_text, p.status_warn_soft)
    } else if lower.contains("unavailable") || lower.contains("异常") || lower.contains("缺失") {
        (p.status_danger_text, p.status_danger_soft)
    } else {
        (p.text_secondary, p.bg_elevated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relative_luminance(c: Color32) -> f64 {
        let chan = |v: u8| {
            let s = (v as f64) / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * chan(c.r()) + 0.7152 * chan(c.g()) + 0.0722 * chan(c.b())
    }

    fn contrast_ratio(a: Color32, b: Color32) -> f64 {
        let l1 = relative_luminance(a);
        let l2 = relative_luminance(b);
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    fn assert_palette_wcag(name: &str, p: &MiuixPalette) {
        let pairs_text = [
            ("text_primary/surface", p.text_primary, p.bg_surface),
            ("text_primary/canvas", p.text_primary, p.bg_canvas),
            ("text_primary/sidebar", p.text_primary, p.bg_sidebar),
            ("text_primary/inset", p.text_primary, p.bg_inset),
            ("text_secondary/surface", p.text_secondary, p.bg_surface),
            ("text_secondary/sidebar", p.text_secondary, p.bg_sidebar),
            ("text_tertiary/surface", p.text_tertiary, p.bg_surface),
            ("text_tertiary/sidebar", p.text_tertiary, p.bg_sidebar),
            ("on_primary/primary_fill", p.on_primary, p.primary_fill),
            ("on_primary/status_danger", p.on_primary, p.status_danger),
            ("primary_text/primary_soft", p.primary_text, p.primary_soft),
            ("p_core_text/p_core_soft", p.p_core_text, p.p_core_soft),
            ("e_core_text/e_core_soft", p.e_core_text, p.e_core_soft),
            ("status_ok_text/status_ok_soft", p.status_ok_text, p.status_ok_soft),
            ("status_warn_text/status_warn_soft", p.status_warn_text, p.status_warn_soft),
            ("status_danger_text/status_danger_soft", p.status_danger_text, p.status_danger_soft),
        ];
        for (label, fg, bg) in pairs_text {
            let ratio = contrast_ratio(fg, bg);
            assert!(
                ratio >= 4.5,
                "{name} WCAG AA text fail: {label} = {ratio:.2}:1 (expected >= 4.5)"
            );
        }

        for i in 0..4 {
            let (_, fg, bg) = histogram_bucket_colors(p, i);
            let ratio = contrast_ratio(fg, bg);
            assert!(
                ratio >= 4.5,
                "{name} WCAG AA histogram bucket {i} fail: {ratio:.2}:1 (expected >= 4.5)"
            );
        }

        let pairs_ui = [
            ("border_control/surface", p.border_control, p.bg_surface),
            ("primary_accent/surface", p.primary_accent, p.bg_surface),
            ("status_danger/surface", p.status_danger, p.bg_surface),
        ];
        for (label, fg, bg) in pairs_ui {
            let ratio = contrast_ratio(fg, bg);
            assert!(
                ratio >= 3.0,
                "{name} WCAG 1.4.11 non-text fail: {label} = {ratio:.2}:1 (expected >= 3.0)"
            );
        }
    }

    #[test]
    fn miuix_light_and_dark_palettes_meet_wcag_aa() {
        let light = MiuixPalette::light();
        let dark = MiuixPalette::dark();
        assert_ne!(dark.bg_canvas, Color32::BLACK);
        assert_palette_wcag("Light", &light);
        assert_palette_wcag("Dark", &dark);
        assert!(resolve_is_dark(ThemeMode::Auto, true));
        assert!(!resolve_is_dark(ThemeMode::Auto, false));
        assert!(!resolve_is_dark(ThemeMode::Light, true));
        assert!(resolve_is_dark(ThemeMode::Dark, false));
        assert_eq!(cycle_theme_mode(ThemeMode::Auto), ThemeMode::Light);
        assert_eq!(cycle_theme_mode(ThemeMode::Light), ThemeMode::Dark);
        assert_eq!(cycle_theme_mode(ThemeMode::Dark), ThemeMode::Auto);
        for pal in [&light, &dark] {
            assert_eq!(source_badge_colors(pal, "PawnIO MSR"), (pal.status_ok_text, pal.status_ok_soft));
            assert_eq!(source_badge_colors(pal, "NVML"), (pal.status_ok_text, pal.status_ok_soft));
            assert_eq!(source_badge_colors(pal, "ETW"), (pal.primary_text, pal.primary_soft));
            assert_eq!(source_badge_colors(pal, "ACPI Thermal Zone"), (pal.status_warn_text, pal.status_warn_soft));
            assert_eq!(source_badge_colors(pal, "PDH Utility"), (pal.text_secondary, pal.bg_elevated));
            assert_eq!(source_badge_colors(pal, "unavailable"), (pal.status_danger_text, pal.status_danger_soft));
        }
    }
}
