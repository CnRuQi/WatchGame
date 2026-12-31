use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;

use tracing::{debug, warn};
use wg_core::config::{OverlayConfig, TextEdgeStyle};
use wg_core::model::MetricsSnapshot;
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{COLORREF, D2DERR_RECREATE_TARGET, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP,
    D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1BitmapBrush, ID2D1DCRenderTarget, ID2D1Factory, ID2D1Geometry,
    ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_BITMAP_BRUSH_PROPERTIES, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_FLAT, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_DASH,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_EXTEND_MODE_CLAMP, D2D1_EXTEND_MODE_WRAP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_GAMMA_2_2,
    D2D1_LAYER_OPTIONS_NONE, D2D1_LAYER_PARAMETERS, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_LINE_JOIN_ROUND, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
    D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout, IDWriteTextLayout1,
    IDWriteTypography, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_FEATURE,
    DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS,
    DWRITE_TEXT_RANGE, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA,
    AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP,
    HDC, HGDIOBJ,
};
use windows::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA};

use crate::controller::OverlayError;
use crate::layout::{
    build_scene_scaled, clamp_font_size_delta, font_role_px, DrawBarGrid, DrawGraph, DrawLabel,
    FontRole, OverlayScene, RectF, RgbaColor, TextAlign, TextMeasurer,
};

const MAX_MEASURE_CACHE_ENTRIES: usize = 512;

const PREFERRED_HUD_FONTS: &[&str] = &[
    "Microsoft YaHei UI",
    "Microsoft YaHei",
    "Segoe UI",
    "Segoe UI Variable",
    "Cascadia Mono",
    "Cascadia Code",
    "Consolas",
    "JetBrains Mono",
    "Sarasa Mono SC",
    "Sarasa Gothic SC",
    "MiSans",
    "MiSans Semibold",
    "HarmonyOS Sans SC",
    "Noto Sans CJK SC",
    "Noto Sans SC",
    "PingFang SC",
    "Source Han Sans SC",
    "Arial",
    "Courier New",
];

/// Enumerate installed HUD-friendly fonts using the DirectWrite system font collection.
///
/// Returned names are deduplicated (case-insensitively) and ordered by visual clarity preference.
pub fn list_available_hud_fonts() -> Vec<String> {
    let dwrite: IDWriteFactory = match unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) } {
        Ok(f) => f,
        Err(_) => return Vec::new(),
    };
    let mut collection = None;
    if unsafe { dwrite.GetSystemFontCollection(&mut collection, false) }.is_err() {
        return Vec::new();
    }
    let Some(coll) = collection else {
        return Vec::new();
    };
    let mut installed = Vec::new();
    for &name in PREFERRED_HUD_FONTS {
        let wide = to_wide_null(name);
        let mut index = 0u32;
        let mut exists = windows::Win32::Foundation::BOOL(0);
        if unsafe { coll.FindFamilyName(PCWSTR(wide.as_ptr()), &mut index, &mut exists) }.is_ok()
            && exists.as_bool()
            && !installed
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(name))
        {
            installed.push(name.to_string());
        }
    }
    installed
}

/// Procedural backdrop used by offline RGBA/PNG exports to verify readability across scenes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backdrop {
    /// Keep straight alpha intact (corners transparent, plate semi-transparent, text opaque).
    Transparent,
    /// Dark night-time game scene gradient (`#0E1522` -> `#1E293B`).
    DarkGame,
    /// Bright snowfield scene gradient (`#DCE4EE` -> `#F4F7FB`) to expose low-contrast text.
    LightSnow,
    /// High-saturation multi-tone neon blocks to stress-test text outline separation.
    HighContrastNeon,
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn to_d2d_color(c: RgbaColor) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a,
    }
}

fn to_d2d_rect(r: RectF) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.x,
        top: r.y,
        right: r.right(),
        bottom: r.bottom(),
    }
}

fn font_role_tracking_em(role: FontRole) -> f32 {
    match role {
        FontRole::Title => 0.02,
        FontRole::Tag => 0.04,
        FontRole::Label => 0.02,
        FontRole::HeroValue => -0.02,
        FontRole::Value | FontRole::Unit | FontRole::Small => 0.0,
    }
}

unsafe fn configure_text_layout(
    layout: &IDWriteTextLayout,
    role: FontRole,
    len: u32,
    scale: f32,
    font_size_delta: f32,
    tabular_typo: Option<&IDWriteTypography>,
) {
    let range = DWRITE_TEXT_RANGE {
        startPosition: 0,
        length: len,
    };
    if uses_tabular_figures(role) {
        if let Some(typo) = tabular_typo {
            let _ = layout.SetTypography(typo, range);
        }
    }
    let tracking_em = font_role_tracking_em(role);
    if tracking_em.abs() > 0.001 {
        if let Ok(layout1) = layout.cast::<IDWriteTextLayout1>() {
            let extra = font_role_px(role, scale, font_size_delta) * tracking_em;
            let _ = layout1.SetCharacterSpacing(extra * 0.5, extra * 0.5, 0.0, range);
        }
    }
}

fn uses_tabular_figures(role: FontRole) -> bool {
    matches!(
        role,
        FontRole::Value | FontRole::HeroValue | FontRole::Unit | FontRole::Small
    )
}

/// RAII 32bpp top-down premultiplied BGRA DIB surface backed by a compatible memory DC.
///
/// On `Drop`, restores `prev_bitmap` before deleting `bitmap` and `hdc` to avoid GDI leaks.
pub struct DibSurface {
    hdc: HDC,
    bitmap: HBITMAP,
    prev_bitmap: HGDIOBJ,
    bits: *mut u8,
    width: u32,
    height: u32,
}

impl DibSurface {
    pub fn new(width: u32, height: u32) -> Result<Self, OverlayError> {
        let width = width.max(1);
        let height = height.max(1);

        let hdc = unsafe { CreateCompatibleDC(HDC::default()) };
        if hdc.0.is_null() {
            return Err(OverlayError::Gdi("CreateCompatibleDC returned null".into()));
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            bmiColors: [Default::default()],
        };

        let mut bits_ptr: *mut c_void = null_mut();
        let bitmap =
            match unsafe { CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) } {
                Ok(bmp) if !bmp.0.is_null() && !bits_ptr.is_null() => bmp,
                Ok(bmp) => {
                    if !bmp.0.is_null() {
                        let _ = unsafe { DeleteObject(HGDIOBJ(bmp.0)) };
                    }
                    let _ = unsafe { DeleteDC(hdc) };
                    return Err(OverlayError::Gdi(
                        "CreateDIBSection returned null bitmap or pixel buffer".into(),
                    ));
                }
                Err(err) => {
                    let _ = unsafe { DeleteDC(hdc) };
                    return Err(OverlayError::Gdi(format!("CreateDIBSection failed: {err}")));
                }
            };

        let prev_bitmap = unsafe { SelectObject(hdc, HGDIOBJ(bitmap.0)) };
        if prev_bitmap.0.is_null() || prev_bitmap.0 as isize == -1 {
            let _ = unsafe { DeleteObject(HGDIOBJ(bitmap.0)) };
            let _ = unsafe { DeleteDC(hdc) };
            return Err(OverlayError::Gdi(
                "SelectObject failed for DIB bitmap".into(),
            ));
        }

        let byte_len = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        let bits = bits_ptr as *mut u8;
        // SAFETY: `CreateDIBSection` allocated `width * height * 4` writable bytes.
        unsafe { std::ptr::write_bytes(bits, 0, byte_len) };

        Ok(Self {
            hdc,
            bitmap,
            prev_bitmap,
            bits,
            width,
            height,
        })
    }

    #[inline]
    pub fn hdc(&self) -> HDC {
        self.hdc
    }

    #[inline]
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Borrow the raw 32bpp premultiplied BGRA pixel buffer.
    pub fn pixels(&self) -> &[u8] {
        let byte_len = (self.width as usize)
            .saturating_mul(self.height as usize)
            .saturating_mul(4);
        // SAFETY: `bits` stays valid for the lifetime of `self`.
        unsafe { std::slice::from_raw_parts(self.bits, byte_len) }
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.prev_bitmap.is_invalid() {
                let _ = SelectObject(self.hdc, self.prev_bitmap);
            }
            if !self.bitmap.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            }
            if !self.hdc.is_invalid() {
                let _ = DeleteDC(self.hdc);
            }
        }
    }
}

const FONT_ROLE_COUNT: usize = 7;
const FORMAT_SLOT_COUNT: usize = FONT_ROLE_COUNT * 3;

#[derive(Debug, Clone, PartialEq, Eq)]
struct FormatKey {
    scale_pct: u32,
    font_delta_tenths: i32,
    font_family: String,
}

impl FormatKey {
    fn from_params(scale: f32, font_size_delta: f32, font_family: &str) -> Self {
        Self {
            scale_pct: (scale * 100.0).round() as u32,
            font_delta_tenths: (clamp_font_size_delta(font_size_delta) * 10.0).round() as i32,
            font_family: font_family.trim().to_string(),
        }
    }
}

struct FormatSet {
    key: FormatKey,
    slots: [IDWriteTextFormat; FORMAT_SLOT_COUNT],
}

impl FormatSet {
    fn role_index(role: FontRole) -> usize {
        match role {
            FontRole::Title => 0,
            FontRole::Tag => 1,
            FontRole::Label => 2,
            FontRole::Value => 3,
            FontRole::Unit => 4,
            FontRole::HeroValue => 5,
            FontRole::Small => 6,
        }
    }

    fn slot_index(role: FontRole, align: TextAlign) -> usize {
        let a = match align {
            TextAlign::Left => 0,
            TextAlign::Center => 1,
            TextAlign::Right => 2,
        };
        Self::role_index(role) * 3 + a
    }

    fn get(&self, role: FontRole, align: TextAlign) -> &IDWriteTextFormat {
        &self.slots[Self::slot_index(role, align)]
    }

    fn create(
        dwrite: &IDWriteFactory,
        ui_family: &[u16],
        mono_family: &[u16],
        scale: f32,
        font_size_delta: f32,
        requested_family: &str,
    ) -> Result<Self, OverlayError> {
        let zh_locale = to_wide_null("zh-CN");
        let make = |family: &[u16],
                    size: f32,
                    weight: DWRITE_FONT_WEIGHT,
                    align: TextAlign|
         -> Result<IDWriteTextFormat, OverlayError> {
            let font_px = size.max(crate::layout::MIN_FONT_PX);
            let fmt = unsafe {
                dwrite.CreateTextFormat(
                    PCWSTR(family.as_ptr()),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    font_px,
                    PCWSTR(zh_locale.as_ptr()),
                )
            }
            .map_err(|e| OverlayError::DirectWrite(format!("CreateTextFormat failed: {e}")))?;

            let dwrite_align = match align {
                TextAlign::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                TextAlign::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                TextAlign::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            };
            unsafe {
                let _ = fmt.SetTextAlignment(dwrite_align);
                let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
                let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            }
            Ok(fmt)
        };

        let aligns = [TextAlign::Left, TextAlign::Center, TextAlign::Right];
        let roles = [
            (
                FontRole::Title,
                ui_family,
                font_role_px(FontRole::Title, scale, font_size_delta),
                DWRITE_FONT_WEIGHT_BOLD,
            ),
            (
                FontRole::Tag,
                ui_family,
                font_role_px(FontRole::Tag, scale, font_size_delta),
                DWRITE_FONT_WEIGHT_BOLD,
            ),
            (
                FontRole::Label,
                ui_family,
                font_role_px(FontRole::Label, scale, font_size_delta),
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
            ),
            (
                FontRole::Value,
                mono_family,
                font_role_px(FontRole::Value, scale, font_size_delta),
                DWRITE_FONT_WEIGHT_BOLD,
            ),
            (
                FontRole::Unit,
                mono_family,
                font_role_px(FontRole::Unit, scale, font_size_delta),
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
            ),
            (
                FontRole::HeroValue,
                mono_family,
                font_role_px(FontRole::HeroValue, scale, font_size_delta),
                DWRITE_FONT_WEIGHT_BOLD,
            ),
            (
                FontRole::Small,
                mono_family,
                font_role_px(FontRole::Small, scale, font_size_delta),
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
            ),
        ];

        let mut list = Vec::with_capacity(FORMAT_SLOT_COUNT);
        for (_, fam, sz, wt) in roles {
            for align in aligns {
                list.push(make(fam, sz, wt, align)?);
            }
        }
        let slots: [IDWriteTextFormat; FORMAT_SLOT_COUNT] = list
            .try_into()
            .map_err(|_| OverlayError::DirectWrite("unexpected text format slot count".into()))?;

        Ok(Self {
            key: FormatKey::from_params(scale, font_size_delta, requested_family),
            slots,
        })
    }
}

/// DirectWrite text-width measurer backed by `IDWriteTextLayout` and OpenType `tnum` figures.
pub struct DWriteMeasurer<'a> {
    dwrite: &'a IDWriteFactory,
    formats: &'a FormatSet,
    tabular_typo: Option<&'a IDWriteTypography>,
    cache: &'a mut HashMap<(FontRole, u32, i32, String), f32>,
    utf16_scratch: &'a mut Vec<u16>,
}

impl TextMeasurer for DWriteMeasurer<'_> {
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
        if text.is_empty() {
            return 0.0;
        }
        let scale_pct = (scale * 100.0).round() as u32;
        let delta_tenths = (clamp_font_size_delta(font_size_delta) * 10.0).round() as i32;
        let key = (role, scale_pct, delta_tenths, text.to_string());
        if let Some(&cached) = self.cache.get(&key) {
            return cached;
        }

        self.utf16_scratch.clear();
        self.utf16_scratch.extend(text.encode_utf16());
        let len = self.utf16_scratch.len() as u32;

        let fmt = self.formats.get(role, TextAlign::Left);
        let width = unsafe {
            let layout = match self.dwrite.CreateTextLayout(
                self.utf16_scratch,
                fmt,
                4096.0,
                256.0,
            ) {
                Ok(l) => l,
                Err(_) => return 0.0,
            };
            configure_text_layout(
                &layout,
                role,
                len,
                scale,
                font_size_delta,
                self.tabular_typo,
            );
            let mut metrics = DWRITE_TEXT_METRICS::default();
            if layout.GetMetrics(&mut metrics).is_ok() {
                metrics.widthIncludingTrailingWhitespace.max(metrics.width)
            } else {
                0.0
            }
        };

        if self.cache.len() >= MAX_MEASURE_CACHE_ENTRIES {
            self.cache.clear();
        }
        self.cache.insert(key, width);
        width
    }
}

fn create_tabular_typography(dwrite: &IDWriteFactory) -> Option<IDWriteTypography> {
    unsafe {
        let typo = dwrite.CreateTypography().ok()?;
        let feat = DWRITE_FONT_FEATURE {
            nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
            parameter: 1,
        };
        if typo.AddFontFeature(feat).is_ok() {
            Some(typo)
        } else {
            None
        }
    }
}

fn pick_installed_font(dwrite: &IDWriteFactory, candidates: &[&str], fallback: &str) -> Vec<u16> {
    let mut collection = None;
    let ok = unsafe { dwrite.GetSystemFontCollection(&mut collection, false) }.is_ok();
    if ok {
        if let Some(coll) = collection {
            for name in candidates {
                let wide = to_wide_null(name);
                let mut index = 0u32;
                let mut exists = windows::Win32::Foundation::BOOL(0);
                if unsafe { coll.FindFamilyName(PCWSTR(wide.as_ptr()), &mut index, &mut exists) }
                    .is_ok()
                    && exists.as_bool()
                {
                    return wide;
                }
            }
        }
    }
    to_wide_null(fallback)
}

fn find_exact_installed_font(dwrite: &IDWriteFactory, name: &str) -> Option<Vec<u16>> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut collection = None;
    if unsafe { dwrite.GetSystemFontCollection(&mut collection, false) }.is_err() {
        return None;
    }
    let coll = collection?;
    let wide = to_wide_null(trimmed);
    let mut index = 0u32;
    let mut exists = windows::Win32::Foundation::BOOL(0);
    if unsafe { coll.FindFamilyName(PCWSTR(wide.as_ptr()), &mut index, &mut exists) }.is_ok()
        && exists.as_bool()
    {
        Some(wide)
    } else {
        None
    }
}

/// Build a deterministic 32x32 premultiplied BGRA micro-grain brush simulating frosted glass.
fn create_frosted_noise_brush(rt: &ID2D1DCRenderTarget) -> Option<ID2D1BitmapBrush> {
    const DIM: u32 = 32;
    let mut px = [0u8; (DIM * DIM * 4) as usize];
    let mut state: u32 = 0x9E37_79B9;
    for chunk in px.as_chunks_mut::<4>().0 {
        // Xorshift32 deterministic grain (zero per-frame flicker).
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        let v = (state & 0xFF) as u8;
        let a = if v > 192 {
            14u8
        } else if v > 128 {
            8u8
        } else if v < 48 {
            6u8
        } else {
            0u8
        };
        if a > 0 {
            let shade = if v >= 128 { 255u16 } else { 140u16 };
            let pm = ((shade * a as u16) / 255) as u8;
            chunk[0] = pm;
            chunk[1] = pm;
            chunk[2] = pm;
            chunk[3] = a;
        }
    }

    let bmp_props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
    };
    let size = D2D_SIZE_U {
        width: DIM,
        height: DIM,
    };
    let bitmap =
        unsafe { rt.CreateBitmap(size, Some(px.as_ptr() as *const c_void), DIM * 4, &bmp_props) }
            .ok()?;
    let brush_props = D2D1_BITMAP_BRUSH_PROPERTIES {
        extendModeX: D2D1_EXTEND_MODE_WRAP,
        extendModeY: D2D1_EXTEND_MODE_WRAP,
        interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    };
    unsafe { rt.CreateBitmapBrush(&bitmap, Some(&brush_props), None) }.ok()
}

fn create_dc_render_target(
    factory: &ID2D1Factory,
) -> Result<(ID2D1DCRenderTarget, ID2D1SolidColorBrush), OverlayError> {
    let props = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        usage: Default::default(),
        minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
    };

    let rt = unsafe { factory.CreateDCRenderTarget(&props) }
        .map_err(|e| OverlayError::Direct2D(format!("CreateDCRenderTarget failed: {e}")))?;

    unsafe {
        rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        // Grayscale AA produces clean premultiplied alpha edges on transparent layered windows.
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
    }

    let initial_color = D2D1_COLOR_F {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };
    let brush = unsafe { rt.CreateSolidColorBrush(&initial_color, None) }
        .map_err(|e| OverlayError::Direct2D(format!("CreateSolidColorBrush failed: {e}")))?;

    Ok((rt, brush))
}

/// Direct2D + DirectWrite renderer drawing into a reusable premultiplied 32bpp `DibSurface`.
pub struct OverlayRenderer {
    d2d_factory: ID2D1Factory,
    dwrite_factory: IDWriteFactory,
    render_target: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
    frosted_noise_brush: Option<ID2D1BitmapBrush>,
    stroke_style: Option<ID2D1StrokeStyle>,
    dash_style: Option<ID2D1StrokeStyle>,
    tabular_typo: Option<IDWriteTypography>,
    ui_font_family: Vec<u16>,
    mono_font_family: Vec<u16>,
    formats: Option<FormatSet>,
    measure_cache: HashMap<(FontRole, u32, i32, String), f32>,
    surface: Option<DibSurface>,
    utf16_scratch: Vec<u16>,
    surface_recreate_count: u32,
    target_recreate_count: u32,
}

impl OverlayRenderer {
    pub fn new() -> Result<Self, OverlayError> {
        let d2d_factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
                .map_err(|e| OverlayError::Direct2D(format!("D2D1CreateFactory failed: {e}")))?;

        let dwrite_factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }
                .map_err(|e| OverlayError::DirectWrite(format!("DWriteCreateFactory failed: {e}")))?;

        let (render_target, brush) = create_dc_render_target(&d2d_factory)?;
        let frosted_noise_brush = create_frosted_noise_brush(&render_target);

        let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: D2D1_CAP_STYLE_ROUND,
            endCap: D2D1_CAP_STYLE_ROUND,
            dashCap: D2D1_CAP_STYLE_ROUND,
            lineJoin: D2D1_LINE_JOIN_ROUND,
            miterLimit: 2.0,
            ..Default::default()
        };
        let stroke_style = unsafe { d2d_factory.CreateStrokeStyle(&stroke_props, None) }.ok();

        let dash_props = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: D2D1_CAP_STYLE_FLAT,
            endCap: D2D1_CAP_STYLE_FLAT,
            dashCap: D2D1_CAP_STYLE_FLAT,
            dashStyle: D2D1_DASH_STYLE_DASH,
            ..Default::default()
        };
        let dash_style = unsafe { d2d_factory.CreateStrokeStyle(&dash_props, None) }.ok();

        let tabular_typo = create_tabular_typography(&dwrite_factory);

        let ui_font_family = pick_installed_font(
            &dwrite_factory,
            &["MiSans Semibold", "Microsoft YaHei UI", "Segoe UI"],
            "Segoe UI",
        );
        let mono_font_family = pick_installed_font(
            &dwrite_factory,
            &["Cascadia Mono", "Consolas", "JetBrains Mono", "Courier New"],
            "Consolas",
        );

        debug!("OverlayRenderer initialized (Direct2D DC target + DirectWrite + tnum)");

        Ok(Self {
            d2d_factory,
            dwrite_factory,
            render_target,
            brush,
            frosted_noise_brush,
            stroke_style,
            dash_style,
            tabular_typo,
            ui_font_family,
            mono_font_family,
            formats: None,
            measure_cache: HashMap::new(),
            surface: None,
            utf16_scratch: Vec::with_capacity(128),
            surface_recreate_count: 0,
            target_recreate_count: 0,
        })
    }

    /// Number of times the backing DIB surface was allocated or resized.
    #[inline]
    pub fn surface_recreate_count(&self) -> u32 {
        self.surface_recreate_count
    }

    /// Number of times the Direct2D DC render target was recreated after `D2DERR_RECREATE_TARGET`.
    #[inline]
    pub fn target_recreate_count(&self) -> u32 {
        self.target_recreate_count
    }

    pub fn surface(&self) -> Option<&DibSurface> {
        self.surface.as_ref()
    }

    fn ensure_surface(&mut self, width: u32, height: u32) -> Result<(), OverlayError> {
        let target_w = width.max(1);
        let target_h = height.max(1);
        if let Some(existing) = &self.surface {
            if existing.size() == (target_w, target_h) {
                return Ok(());
            }
        }
        let surface = DibSurface::new(target_w, target_h)?;
        self.surface = Some(surface);
        self.surface_recreate_count = self.surface_recreate_count.saturating_add(1);
        Ok(())
    }

    fn ensure_formats(
        &mut self,
        scale: f32,
        font_family: &str,
        font_size_delta: f32,
    ) -> Result<(), OverlayError> {
        let desired = FormatKey::from_params(scale, font_size_delta, font_family);
        if let Some(existing) = &self.formats {
            if existing.key == desired {
                return Ok(());
            }
        }
        self.measure_cache.clear();
        let (ui_fam, mono_fam) = match find_exact_installed_font(&self.dwrite_factory, font_family)
        {
            Some(custom) => (custom.clone(), custom),
            None => (self.ui_font_family.clone(), self.mono_font_family.clone()),
        };
        self.formats = Some(FormatSet::create(
            &self.dwrite_factory,
            &ui_fam,
            &mono_fam,
            scale,
            font_size_delta,
            font_family,
        )?);
        Ok(())
    }

    /// Build a scene measured accurately with DirectWrite for the given `dpi_scale`.
    pub fn build_measured_scene(
        &mut self,
        config: &OverlayConfig,
        snapshot: &MetricsSnapshot,
        dpi_scale: f32,
    ) -> Result<OverlayScene, OverlayError> {
        let eff_scale = crate::layout::clamp_scale(config.scale)
            * if dpi_scale.is_finite() {
                dpi_scale.clamp(0.5, 4.0)
            } else {
                1.0
            };
        let font_delta = clamp_font_size_delta(config.font_size_delta);
        self.ensure_formats(eff_scale, &config.font_family, font_delta)?;
        let Some(formats) = self.formats.as_ref() else {
            return Err(OverlayError::DirectWrite(
                "text format cache missing after initialization".into(),
            ));
        };
        let mut measurer = DWriteMeasurer {
            dwrite: &self.dwrite_factory,
            formats,
            tabular_typo: self.tabular_typo.as_ref(),
            cache: &mut self.measure_cache,
            utf16_scratch: &mut self.utf16_scratch,
        };
        Ok(build_scene_scaled(config, snapshot, dpi_scale, &mut measurer))
    }

    /// Build scene layout from config & metrics snapshot at 96 DPI and render into the DIB surface.
    pub fn render_snapshot(
        &mut self,
        config: &OverlayConfig,
        snapshot: &MetricsSnapshot,
    ) -> Result<(u32, u32), OverlayError> {
        self.render_snapshot_scaled(config, snapshot, 1.0)
    }

    /// Build scene layout using DirectWrite measurement at `dpi_scale` and render into the DIB.
    pub fn render_snapshot_scaled(
        &mut self,
        config: &OverlayConfig,
        snapshot: &MetricsSnapshot,
        dpi_scale: f32,
    ) -> Result<(u32, u32), OverlayError> {
        let scene = self.build_measured_scene(config, snapshot, dpi_scale)?;
        self.render_scene(&scene)?;
        Ok((scene.width, scene.height))
    }

    /// Render a prebuilt [`OverlayScene`], recreating the DC render target once on
    /// `D2DERR_RECREATE_TARGET`.
    pub fn render_scene(&mut self, scene: &OverlayScene) -> Result<(), OverlayError> {
        self.ensure_surface(scene.width, scene.height)?;
        self.ensure_formats(scene.scale, &scene.font_family, scene.font_size_delta)?;

        match self.draw_scene_once(scene) {
            Ok(()) => Ok(()),
            Err(err_hr) if err_hr == D2DERR_RECREATE_TARGET.into() => {
                warn!("D2DERR_RECREATE_TARGET received; recreating DC render target once");
                let (rt, brush) = create_dc_render_target(&self.d2d_factory)?;
                self.frosted_noise_brush = create_frosted_noise_brush(&rt);
                self.render_target = rt;
                self.brush = brush;
                self.target_recreate_count = self.target_recreate_count.saturating_add(1);
                self.draw_scene_once(scene).map_err(|e| {
                    OverlayError::Direct2D(format!("EndDraw failed after recreate: {e}"))
                })
            }
            Err(e) => Err(OverlayError::Direct2D(format!("Direct2D draw failed: {e}"))),
        }
    }

    /// Render `scene` offline into a straight 8-bit RGBA buffer `(rgba, width, height)` without
    /// touching any `HWND`.
    pub fn render_scene_rgba(
        &mut self,
        scene: &OverlayScene,
        backdrop: Backdrop,
    ) -> Result<(Vec<u8>, u32, u32), OverlayError> {
        self.render_scene(scene)?;
        let Some(surface) = self.surface.as_ref() else {
            return Err(OverlayError::Gdi("surface missing after render".into()));
        };
        let (w, h) = surface.size();
        let bgra = surface.pixels();
        let mut rgba = Vec::with_capacity(bgra.len());

        for y in 0..h {
            let row_start = (y as usize).saturating_mul(w as usize).saturating_mul(4);
            for x in 0..w {
                let idx = row_start + (x as usize) * 4;
                let b = bgra.get(idx).copied().unwrap_or(0);
                let g = bgra.get(idx + 1).copied().unwrap_or(0);
                let r = bgra.get(idx + 2).copied().unwrap_or(0);
                let a = bgra.get(idx + 3).copied().unwrap_or(0);

                match backdrop {
                    Backdrop::Transparent => {
                        if a == 0 {
                            rgba.extend_from_slice(&[0, 0, 0, 0]);
                        } else {
                            let inv = 255.0 / (a as f32);
                            let sr = ((r as f32) * inv).round().clamp(0.0, 255.0) as u8;
                            let sg = ((g as f32) * inv).round().clamp(0.0, 255.0) as u8;
                            let sb = ((b as f32) * inv).round().clamp(0.0, 255.0) as u8;
                            rgba.extend_from_slice(&[sr, sg, sb, a]);
                        }
                    }
                    _ => {
                        let [br, bg, bb] = sample_backdrop_rgb(backdrop, x, y, w, h);
                        let inv_a = 255u32.saturating_sub(a as u32);
                        let out_r = ((r as u32) + ((br as u32) * inv_a + 127) / 255).min(255) as u8;
                        let out_g = ((g as u32) + ((bg as u32) * inv_a + 127) / 255).min(255) as u8;
                        let out_b = ((b as u32) + ((bb as u32) * inv_a + 127) / 255).min(255) as u8;
                        rgba.extend_from_slice(&[out_r, out_g, out_b, 255]);
                    }
                }
            }
        }

        Ok((rgba, w, h))
    }

    fn draw_scene_once(&mut self, scene: &OverlayScene) -> windows::core::Result<()> {
        let Some(surface) = self.surface.as_ref() else {
            return Ok(());
        };
        let Some(formats) = self.formats.as_ref() else {
            return Ok(());
        };
        let (w, h) = surface.size();
        let bind_rect = RECT {
            left: 0,
            top: 0,
            right: w as i32,
            bottom: h as i32,
        };

        let rt = &self.render_target;
        let brush = &self.brush;

        unsafe {
            rt.BindDC(surface.hdc(), &bind_rect)?;
            rt.BeginDraw();
            rt.Clear(Some(&to_d2d_color(RgbaColor::TRANSPARENT)));

            // Rounded plate: single-layer dark backdrop or layered frosted glass when `bg_blur` is enabled.
            if scene.bg_color.a > 0.005 || scene.border_color.a > 0.005 {
                let plate = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: 0.5,
                        top: 0.5,
                        right: w as f32 - 0.5,
                        bottom: h as f32 - 0.5,
                    },
                    radiusX: scene.corner_radius,
                    radiusY: scene.corner_radius,
                };
                if scene.bg_color.a > 0.005 {
                    brush.SetColor(&to_d2d_color(scene.bg_color));
                    rt.FillRoundedRectangle(&plate, brush);

                    if scene.bg_blur {
                        draw_frosted_plate_layers(
                            &self.d2d_factory,
                            rt,
                            brush,
                            self.frosted_noise_brush.as_ref(),
                            &plate,
                            scene.bg_color.a,
                            w as f32,
                            h as f32,
                        );
                    }
                }
                if scene.border_color.a > 0.005 && !scene.bg_blur {
                    brush.SetColor(&to_d2d_color(scene.border_color));
                    rt.DrawRoundedRectangle(&plate, brush, 1.0, None);
                }
            }

            // Optional accent bar (unused by CompactBar v2, preserved on scene contract).
            if let Some((rect, color)) = scene.accent_bar {
                let pill = D2D1_ROUNDED_RECT {
                    rect: to_d2d_rect(rect),
                    radiusX: 1.5,
                    radiusY: 1.5,
                };
                brush.SetColor(&to_d2d_color(color));
                rt.FillRoundedRectangle(&pill, brush);
            }

            // Dividers (pixel-aligned for razor-sharp 1px hairlines).
            for div in &scene.dividers {
                brush.SetColor(&to_d2d_color(div.color));
                let x1 = div.x1.round() + 0.5;
                let x2 = if (div.x1 - div.x2).abs() < 0.01 {
                    x1
                } else {
                    div.x2.round() + 0.5
                };
                let y1 = if (div.y1 - div.y2).abs() < 0.01 {
                    div.y1.round() + 0.5
                } else {
                    div.y1.round()
                };
                let y2 = if (div.y1 - div.y2).abs() < 0.01 {
                    y1
                } else {
                    div.y2.round()
                };
                rt.DrawLine(
                    D2D_POINT_2F { x: x1, y: y1 },
                    D2D_POINT_2F { x: x2, y: y2 },
                    brush,
                    1.0,
                    None,
                );
            }

            // Horizontal progress bars
            for bar in &scene.bars {
                if bar.track.a > 0.001 {
                    let track_rr = D2D1_ROUNDED_RECT {
                        rect: to_d2d_rect(bar.rect),
                        radiusX: bar.radius,
                        radiusY: bar.radius,
                    };
                    brush.SetColor(&to_d2d_color(bar.track));
                    rt.FillRoundedRectangle(&track_rr, brush);
                }
                let ratio = bar.ratio.clamp(0.0, 1.0);
                if ratio > 0.0 && bar.fill.a > 0.001 {
                    let fill_rect =
                        RectF::new(bar.rect.x, bar.rect.y, bar.rect.w * ratio, bar.rect.h);
                    let fill_rr = D2D1_ROUNDED_RECT {
                        rect: to_d2d_rect(fill_rect),
                        radiusX: bar.radius,
                        radiusY: bar.radius,
                    };
                    brush.SetColor(&to_d2d_color(bar.fill));
                    rt.FillRoundedRectangle(&fill_rr, brush);
                }
            }

            // Per-core vertical bar grids
            for grid in &scene.bar_grids {
                draw_bar_grid(rt, brush, grid);
            }

            // Frame-time vector line graph
            if let Some(graph) = &scene.graph {
                draw_graph(
                    &self.d2d_factory,
                    rt,
                    brush,
                    self.stroke_style.as_ref(),
                    self.dash_style.as_ref(),
                    graph,
                    formats,
                    &mut self.utf16_scratch,
                    scene.scale,
                );
            }

            // Labels with tabular figures and configurable shadow / 4-way / 8-way outline
            for label in &scene.labels {
                let edge = label.edge_override.unwrap_or(scene.text_edge);
                draw_text_with_edge(
                    &self.dwrite_factory,
                    rt,
                    brush,
                    formats,
                    self.tabular_typo.as_ref(),
                    label,
                    edge,
                    scene.scale,
                    scene.font_size_delta,
                    &mut self.utf16_scratch,
                );
            }

            rt.EndDraw(None, None)
        }
    }

    /// Push the rendered premultiplied DIB surface onto a layered `HWND`.
    pub fn present_to_window(
        &self,
        hwnd: HWND,
        origin_x: i32,
        origin_y: i32,
    ) -> Result<(), OverlayError> {
        let Some(surface) = self.surface.as_ref() else {
            return Ok(());
        };
        let (w, h) = surface.size();
        let pt_dst = POINT {
            x: origin_x,
            y: origin_y,
        };
        let pt_src = POINT { x: 0, y: 0 };
        let size = SIZE {
            cx: w as i32,
            cy: h as i32,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };

        unsafe {
            UpdateLayeredWindow(
                hwnd,
                HDC::default(),
                Some(&pt_dst),
                Some(&size),
                surface.hdc(),
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
        }
        .map_err(|e| OverlayError::Win32(format!("UpdateLayeredWindow failed: {e}")))
    }
}

fn lerp_u8(a: f32, b: f32, t: f32) -> u8 {
    (a + (b - a) * t.clamp(0.0, 1.0)).round().clamp(0.0, 255.0) as u8
}

fn sample_backdrop_rgb(backdrop: Backdrop, x: u32, y: u32, w: u32, h: u32) -> [u8; 3] {
    let tx = if w > 1 { x as f32 / (w - 1) as f32 } else { 0.0 };
    let ty = if h > 1 { y as f32 / (h - 1) as f32 } else { 0.0 };
    let t = (tx * 0.65 + ty * 0.35).clamp(0.0, 1.0);

    match backdrop {
        Backdrop::Transparent => [0, 0, 0],
        Backdrop::DarkGame => {
            // #0E1522 -> #1E293B with subtle cool glow pocket
            let dx = tx - 0.72;
            let dy = ty - 0.32;
            let glow = (1.0 - (dx * dx + dy * dy).sqrt() * 2.2).max(0.0) * 18.0;
            [
                lerp_u8(14.0, 30.0 + glow * 0.6, t),
                lerp_u8(21.0, 41.0 + glow, t),
                lerp_u8(34.0, 59.0 + glow * 1.3, t),
            ]
        }
        Backdrop::LightSnow => {
            // #DCE4EE -> #F4F7FB bright snowfield with highlight patches
            let patch = (((tx * 7.0).sin() * (ty * 5.0).cos()) * 0.5 + 0.5) * 14.0;
            [
                lerp_u8(220.0, 244.0 + patch * 0.7, t),
                lerp_u8(228.0, 247.0 + patch * 0.6, t),
                lerp_u8(238.0, 251.0 + patch * 0.3, t),
            ]
        }
        Backdrop::HighContrastNeon => {
            // Diagonal high-saturation purple / cyan / bright-orange game flash blocks
            let band = (tx * 3.0 + ty * 1.5).floor() as i32;
            match band.rem_euclid(3) {
                0 => [
                    lerp_u8(54.0, 168.0, ty),
                    lerp_u8(16.0, 52.0, ty),
                    lerp_u8(130.0, 240.0, ty),
                ],
                1 => [
                    lerp_u8(12.0, 40.0, ty),
                    lerp_u8(160.0, 224.0, ty),
                    lerp_u8(210.0, 248.0, ty),
                ],
                _ => [
                    lerp_u8(245.0, 255.0, ty),
                    lerp_u8(116.0, 196.0, ty),
                    lerp_u8(24.0, 68.0, ty),
                ],
            }
        }
    }
}

unsafe fn draw_bar_grid(
    rt: &ID2D1DCRenderTarget,
    brush: &ID2D1SolidColorBrush,
    grid: &DrawBarGrid,
) {
    let count = grid.items.len();
    if count == 0 || grid.rect.w <= 1.0 || grid.rect.h <= 1.0 {
        return;
    }
    let total_gap = grid.gap * (count.saturating_sub(1) as f32);
    let bar_w = ((grid.rect.w - total_gap) / count as f32).max(1.5);
    let max_h = grid.rect.h;
    let cap_h = grid.cap_height.max(1.0);

    for (idx, item) in grid.items.iter().enumerate() {
        let bx = grid.rect.x + idx as f32 * (bar_w + grid.gap);
        let track_rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: bx,
                top: grid.rect.y,
                right: bx + bar_w,
                bottom: grid.rect.y + max_h,
            },
            radiusX: grid.radius,
            radiusY: grid.radius,
        };
        brush.SetColor(&to_d2d_color(grid.track_color));
        rt.FillRoundedRectangle(&track_rr, brush);

        let ratio = if item.usage_pct.is_finite() {
            (item.usage_pct / 100.0).clamp(0.05, 1.0)
        } else {
            0.05
        };
        let fill_h = (max_h * ratio).max(cap_h);
        let fill_top = grid.rect.y + max_h - fill_h;
        let base_color = if item.is_p_core {
            grid.p_color
        } else {
            grid.e_color
        };

        let fill_rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: bx,
                top: fill_top,
                right: bx + bar_w,
                bottom: grid.rect.y + max_h,
            },
            radiusX: grid.radius,
            radiusY: grid.radius,
        };
        brush.SetColor(&to_d2d_color(base_color.with_alpha(0.86)));
        rt.FillRoundedRectangle(&fill_rr, brush);

        // Bright top cap; turns amber warning color under heavy load (>=90%).
        let cap_color = if item.usage_pct >= 90.0 {
            grid.high_cap_color
        } else {
            RgbaColor {
                r: (base_color.r + 0.28).min(1.0),
                g: (base_color.g + 0.28).min(1.0),
                b: (base_color.b + 0.28).min(1.0),
                a: 1.0,
            }
        };
        let cap_rect = D2D_RECT_F {
            left: bx,
            top: fill_top,
            right: bx + bar_w,
            bottom: (fill_top + cap_h).min(grid.rect.y + max_h),
        };
        brush.SetColor(&to_d2d_color(cap_color));
        rt.FillRectangle(&cap_rect, brush);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_frosted_plate_layers(
    factory: &ID2D1Factory,
    rt: &ID2D1DCRenderTarget,
    brush: &ID2D1SolidColorBrush,
    noise_brush: Option<&ID2D1BitmapBrush>,
    plate: &D2D1_ROUNDED_RECT,
    bg_alpha: f32,
    w: f32,
    h: f32,
) {
    let factor = bg_alpha.clamp(0.18, 1.0);
    // 1. Subtle vertical frosted gradient sheen (bright top -> cool mist -> soft dark bottom).
    let stops = [
        D2D1_GRADIENT_STOP {
            position: 0.0,
            color: D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 0.14 * factor,
            },
        },
        D2D1_GRADIENT_STOP {
            position: 0.42,
            color: D2D1_COLOR_F {
                r: 0.86,
                g: 0.91,
                b: 0.98,
                a: 0.05 * factor,
            },
        },
        D2D1_GRADIENT_STOP {
            position: 1.0,
            color: D2D1_COLOR_F {
                r: 0.04,
                g: 0.06,
                b: 0.11,
                a: 0.14 * factor,
            },
        },
    ];
    if let Ok(stop_coll) =
        rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
    {
        let grad_props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: D2D_POINT_2F {
                x: 0.0,
                y: plate.rect.top,
            },
            endPoint: D2D_POINT_2F {
                x: 0.0,
                y: plate.rect.bottom,
            },
        };
        if let Ok(grad_brush) = rt.CreateLinearGradientBrush(&grad_props, None, &stop_coll) {
            rt.FillRoundedRectangle(plate, &grad_brush);
        }
    }

    // 2. Masked fine micro-grain noise texture strictly clipped to the rounded plate.
    if let Some(nb) = noise_brush {
        nb.SetOpacity((0.65 * factor).clamp(0.15, 0.85));
        if let Ok(geo) = factory.CreateRoundedRectangleGeometry(plate) {
            if let (Ok(mask), Ok(layer)) = (geo.cast::<ID2D1Geometry>(), rt.CreateLayer(None)) {
                let params = D2D1_LAYER_PARAMETERS {
                    contentBounds: plate.rect,
                    geometricMask: std::mem::ManuallyDrop::new(Some(mask)),
                    maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                    maskTransform: windows::Foundation::Numerics::Matrix3x2::identity(),
                    opacity: 1.0,
                    opacityBrush: std::mem::ManuallyDrop::new(None),
                    layerOptions: D2D1_LAYER_OPTIONS_NONE,
                };
                rt.PushLayer(&params, &layer);
                rt.FillRectangle(&plate.rect, nb);
                rt.PopLayer();
            }
        }
    }

    // 3. Soft shadow outer rim (aligned inside surface edges so corners stay alpha==0).
    brush.SetColor(&to_d2d_color(RgbaColor {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.36 * factor,
    }));
    rt.DrawRoundedRectangle(plate, brush, 1.0, None);

    // 4. Crisp frosted inner highlight stroke inset by 1px.
    if w > 4.0 && h > 4.0 {
        let inner = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: plate.rect.left + 1.0,
                top: plate.rect.top + 1.0,
                right: plate.rect.right - 1.0,
                bottom: plate.rect.bottom - 1.0,
            },
            radiusX: (plate.radiusX - 1.0).max(0.0),
            radiusY: (plate.radiusY - 1.0).max(0.0),
        };
        brush.SetColor(&to_d2d_color(RgbaColor {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 0.22 * factor,
        }));
        rt.DrawRoundedRectangle(&inner, brush, 1.0, None);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_text_with_edge(
    dwrite: &IDWriteFactory,
    rt: &ID2D1DCRenderTarget,
    brush: &ID2D1SolidColorBrush,
    formats: &FormatSet,
    tabular_typo: Option<&IDWriteTypography>,
    label: &DrawLabel,
    edge: TextEdgeStyle,
    scale: f32,
    font_size_delta: f32,
    utf16_buf: &mut Vec<u16>,
) {
    if label.text.is_empty() || label.rect.w <= 0.5 || label.rect.h <= 0.5 {
        return;
    }

    utf16_buf.clear();
    utf16_buf.extend(label.text.encode_utf16());
    let len = utf16_buf.len() as u32;
    let fmt = formats.get(label.font, label.align);

    let x = label.rect.x.round();
    let y = label.rect.y.round();
    let w = label.rect.w.max(1.0);
    let h = label.rect.h.max(1.0);

    // Build a TextLayout when tabular figures or character spacing apply.
    let layout: Option<IDWriteTextLayout> =
        if uses_tabular_figures(label.font) || font_role_tracking_em(label.font).abs() > 0.001 {
            if let Ok(tl) = dwrite.CreateTextLayout(utf16_buf, fmt, w, h) {
                configure_text_layout(&tl, label.font, len, scale, font_size_delta, tabular_typo);
                Some(tl)
            } else {
                None
            }
        } else {
            None
        };

    let draw_at = |dx: f32, dy: f32, col: RgbaColor| {
        brush.SetColor(&to_d2d_color(col));
        if let Some(tl) = &layout {
            rt.DrawTextLayout(
                D2D_POINT_2F { x: x + dx, y: y + dy },
                tl,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        } else {
            let r = D2D_RECT_F {
                left: x + dx,
                top: y + dy,
                right: x + dx + w,
                bottom: y + dy + h,
            };
            rt.DrawText(
                utf16_buf,
                fmt,
                &r,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                Default::default(),
            );
        }
    };

    if label.color.a > 0.05 {
        match edge {
            TextEdgeStyle::Shadow | TextEdgeStyle::Auto => {
                let off = (1.0 * scale).clamp(1.0, 2.5);
                draw_at(off, off, RgbaColor { r: 0.0, g: 0.0, b: 0.0, a: 0.85 });
            }
            TextEdgeStyle::Outline4 => {
                let t = (1.0 * scale).clamp(1.0, 2.5);
                let ink = RgbaColor { r: 0.0, g: 0.0, b: 0.0, a: 0.92 };
                draw_at(-t, 0.0, ink);
                draw_at(t, 0.0, ink);
                draw_at(0.0, -t, ink);
                draw_at(0.0, t, ink);
            }
            TextEdgeStyle::Outline8 => {
                let t = (1.2 * scale).clamp(1.0, 2.8);
                let d = t * 0.7;
                let ink_card = RgbaColor { r: 0.0, g: 0.0, b: 0.0, a: 0.92 };
                let ink_diag = RgbaColor { r: 0.0, g: 0.0, b: 0.0, a: 0.80 };
                draw_at(-d, -d, ink_diag);
                draw_at(d, -d, ink_diag);
                draw_at(-d, d, ink_diag);
                draw_at(d, d, ink_diag);
                draw_at(-t, 0.0, ink_card);
                draw_at(t, 0.0, ink_card);
                draw_at(0.0, -t, ink_card);
                draw_at(0.0, t, ink_card);
            }
        }
    }

    draw_at(0.0, 0.0, label.color);
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_graph(
    factory: &ID2D1Factory,
    rt: &ID2D1DCRenderTarget,
    brush: &ID2D1SolidColorBrush,
    stroke_style: Option<&ID2D1StrokeStyle>,
    dash_style: Option<&ID2D1StrokeStyle>,
    graph: &DrawGraph,
    formats: &FormatSet,
    utf16_buf: &mut Vec<u16>,
    scale: f32,
) {
    let r = graph.rect;
    if r.w < 8.0 || r.h < 8.0 {
        return;
    }

    let bg_rr = D2D1_ROUNDED_RECT {
        rect: to_d2d_rect(r),
        radiusX: 3.0 * scale,
        radiusY: 3.0 * scale,
    };
    brush.SetColor(&to_d2d_color(graph.bg_color));
    rt.FillRoundedRectangle(&bg_rr, brush);

    let pad = 2.0 * scale;
    let plot_l = r.x + pad;
    let plot_r = r.right() - pad;
    let plot_t = r.y + pad;
    let plot_b = r.bottom() - pad;
    let plot_w = (plot_r - plot_l).max(1.0);
    let plot_h = (plot_b - plot_t).max(1.0);
    let cap = graph.cap_ms.max(1.0);

    // Reference lines: 16.67ms (60Hz green dashed) and optional 33.33ms (30Hz yellow dashed).
    if let Some(warn_ms) = graph.warn_line_ms {
        let ratio = (warn_ms / cap).clamp(0.0, 1.0);
        let wy = (plot_b - ratio * plot_h).round() + 0.5;
        brush.SetColor(&to_d2d_color(RgbaColor {
            r: 74.0 / 255.0,
            g: 222.0 / 255.0,
            b: 128.0 / 255.0,
            a: 0.34,
        }));
        rt.DrawLine(
            D2D_POINT_2F { x: plot_l, y: wy },
            D2D_POINT_2F { x: plot_r, y: wy },
            brush,
            0.8,
            dash_style,
        );
    }
    if let Some(crit_ms) = graph.crit_line_ms {
        let ratio = (crit_ms / cap).clamp(0.0, 1.0);
        let cy = (plot_b - ratio * plot_h).round() + 0.5;
        brush.SetColor(&to_d2d_color(RgbaColor {
            r: 250.0 / 255.0,
            g: 204.0 / 255.0,
            b: 21.0 / 255.0,
            a: 0.28,
        }));
        rt.DrawLine(
            D2D_POINT_2F { x: plot_l, y: cy },
            D2D_POINT_2F { x: plot_r, y: cy },
            brush,
            0.8,
            dash_style,
        );
    }

    if graph.samples_ms.len() >= 2 {
        let n = graph.samples_ms.len();
        let step_x = plot_w / (n - 1) as f32;
        let sample_pt = |idx: usize, val: f32| -> D2D_POINT_2F {
            let ratio = val.clamp(0.0, cap) / cap;
            D2D_POINT_2F {
                x: plot_l + idx as f32 * step_x,
                y: plot_b - ratio * plot_h,
            }
        };

        // Area fill beneath curve
        if let Ok(fill_geo) = factory.CreatePathGeometry() {
            if let Ok(sink) = fill_geo.Open() {
                let first = sample_pt(0, graph.samples_ms[0]);
                sink.BeginFigure(
                    D2D_POINT_2F {
                        x: first.x,
                        y: plot_b,
                    },
                    D2D1_FIGURE_BEGIN_FILLED,
                );
                sink.AddLine(first);
                for (i, &val) in graph.samples_ms.iter().enumerate().skip(1) {
                    sink.AddLine(sample_pt(i, val));
                }
                sink.AddLine(D2D_POINT_2F {
                    x: plot_r,
                    y: plot_b,
                });
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                if sink.Close().is_ok() {
                    brush.SetColor(&to_d2d_color(graph.fill_color));
                    rt.FillGeometry(&fill_geo, brush, None);
                }
            }
        }

        // Main stroke line
        let line_w = (1.25 * scale).clamp(1.0, 2.2);
        if let Ok(line_geo) = factory.CreatePathGeometry() {
            if let Ok(sink) = line_geo.Open() {
                let first = sample_pt(0, graph.samples_ms[0]);
                sink.BeginFigure(first, D2D1_FIGURE_BEGIN_HOLLOW);
                for (i, &val) in graph.samples_ms.iter().enumerate().skip(1) {
                    sink.AddLine(sample_pt(i, val));
                }
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                if sink.Close().is_ok() {
                    brush.SetColor(&to_d2d_color(graph.line_color));
                    rt.DrawGeometry(&line_geo, brush, line_w, stroke_style);
                }
            }
        }

        // Highlight spike segments (> 2 * median) in coral red
        if let Some(thresh) = graph.spike_threshold_ms {
            brush.SetColor(&to_d2d_color(graph.spike_color));
            for i in 1..n {
                let prev = graph.samples_ms[i - 1];
                let curr = graph.samples_ms[i];
                if prev > thresh || curr > thresh {
                    rt.DrawLine(
                        sample_pt(i - 1, prev),
                        sample_pt(i, curr),
                        brush,
                        line_w * 1.15,
                        stroke_style,
                    );
                }
            }
        }
    }

    // Optional right-aligned scale labels on larger graphs (DetailedCard / FullMonitor).
    if graph.show_labels && r.h >= 30.0 * scale {
        let fmt = formats.get(FontRole::Label, TextAlign::Right);
        let label_w = 34.0 * scale;
        let label_h = 11.0 * scale;
        let label_x = plot_r - label_w - 1.5 * scale;
        let scale_marks: &[(f32, &str)] = &[
            (plot_t - 1.0 * scale, "50ms"),
            (plot_b - (16.67 / cap) * plot_h - label_h * 0.5, "16.7"),
            (plot_b - label_h, "0ms"),
        ];
        brush.SetColor(&to_d2d_color(graph.title_color.with_alpha(0.75)));
        for &(my, txt) in scale_marks {
            utf16_buf.clear();
            utf16_buf.extend(txt.encode_utf16());
            let mr = D2D_RECT_F {
                left: label_x,
                top: my.clamp(plot_t - 1.0 * scale, plot_b - label_h),
                right: plot_r - 1.5 * scale,
                bottom: (my + label_h).clamp(plot_t + label_h, plot_b + 1.0 * scale),
            };
            rt.DrawText(
                utf16_buf,
                fmt,
                &mr,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                Default::default(),
            );
        }
    } else if !graph.title.is_empty() {
        utf16_buf.clear();
        utf16_buf.extend(graph.title.encode_utf16());
        brush.SetColor(&to_d2d_color(graph.title_color.with_alpha(0.72)));
        let title_rect = D2D_RECT_F {
            left: plot_l + 2.0 * scale,
            top: plot_t,
            right: plot_r - 2.0 * scale,
            bottom: plot_t + 11.0 * scale,
        };
        let fmt = formats.get(FontRole::Label, TextAlign::Left);
        rt.DrawText(
            utf16_buf,
            fmt,
            &title_rect,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            Default::default(),
        );
    }
}
