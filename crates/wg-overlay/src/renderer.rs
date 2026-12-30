use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;

use tracing::{debug, warn};
use wg_core::config::OverlayConfig;
use wg_core::model::MetricsSnapshot;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, D2DERR_RECREATE_TARGET, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_PIXEL_FORMAT,
    D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush, ID2D1StrokeStyle,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_CAP_STYLE_ROUND, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_LINE_JOIN_ROUND,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA,
    AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP,
    HDC, HGDIOBJ,
};
use windows::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA};

use crate::controller::OverlayError;
use crate::layout::{build_scene, DrawGraph, FontRole, OverlayScene, RectF, RgbaColor, TextAlign};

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
        let bitmap = match unsafe {
            CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
        } {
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

struct FormatSet {
    scale_pct: u32,
    slots: [IDWriteTextFormat; 15],
}

impl FormatSet {
    fn slot_index(role: FontRole, align: TextAlign) -> usize {
        let r = match role {
            FontRole::Title => 0,
            FontRole::Label => 1,
            FontRole::Value => 2,
            FontRole::HeroValue => 3,
            FontRole::Small => 4,
        };
        let a = match align {
            TextAlign::Left => 0,
            TextAlign::Center => 1,
            TextAlign::Right => 2,
        };
        r * 3 + a
    }

    fn get(&self, role: FontRole, align: TextAlign) -> &IDWriteTextFormat {
        &self.slots[Self::slot_index(role, align)]
    }

    fn create(
        dwrite: &IDWriteFactory,
        ui_family: &[u16],
        mono_family: &[u16],
        scale: f32,
    ) -> Result<Self, OverlayError> {
        let make = |family: &[u16],
                    size: f32,
                    weight: DWRITE_FONT_WEIGHT,
                    align: TextAlign|
         -> Result<IDWriteTextFormat, OverlayError> {
            let fmt = unsafe {
                dwrite.CreateTextFormat(
                    PCWSTR(family.as_ptr()),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size.max(6.0),
                    PCWSTR(to_wide_null("zh-CN").as_ptr()),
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
            (FontRole::Title, ui_family, 10.5 * scale, DWRITE_FONT_WEIGHT_BOLD),
            (FontRole::Label, ui_family, 8.8 * scale, DWRITE_FONT_WEIGHT_SEMI_BOLD),
            (FontRole::Value, mono_family, 11.2 * scale, DWRITE_FONT_WEIGHT_BOLD),
            (
                FontRole::HeroValue,
                mono_family,
                21.0 * scale,
                DWRITE_FONT_WEIGHT_BOLD,
            ),
            (FontRole::Small, mono_family, 9.6 * scale, DWRITE_FONT_WEIGHT_NORMAL),
        ];

        let mut list = Vec::with_capacity(15);
        for (_, fam, sz, wt) in roles {
            for align in aligns {
                list.push(make(fam, sz, wt, align)?);
            }
        }
        let slots: [IDWriteTextFormat; 15] = list
            .try_into()
            .map_err(|_| OverlayError::DirectWrite("unexpected text format slot count".into()))?;

        Ok(Self {
            scale_pct: (scale * 100.0).round() as u32,
            slots,
        })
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
    stroke_style: Option<ID2D1StrokeStyle>,
    ui_font_family: Vec<u16>,
    mono_font_family: Vec<u16>,
    formats: Option<FormatSet>,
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

        let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: D2D1_CAP_STYLE_ROUND,
            endCap: D2D1_CAP_STYLE_ROUND,
            dashCap: D2D1_CAP_STYLE_ROUND,
            lineJoin: D2D1_LINE_JOIN_ROUND,
            miterLimit: 2.0,
            ..Default::default()
        };
        let stroke_style = unsafe { d2d_factory.CreateStrokeStyle(&stroke_props, None) }.ok();

        let ui_font_family = pick_installed_font(
            &dwrite_factory,
            &["Microsoft YaHei UI", "Microsoft YaHei", "Segoe UI", "Arial"],
            "Segoe UI",
        );
        let mono_font_family = pick_installed_font(
            &dwrite_factory,
            &["Consolas", "Cascadia Mono", "Courier New", "Segoe UI"],
            "Consolas",
        );

        debug!("OverlayRenderer initialized (Direct2D DC target + DirectWrite)");

        Ok(Self {
            d2d_factory,
            dwrite_factory,
            render_target,
            brush,
            stroke_style,
            ui_font_family,
            mono_font_family,
            formats: None,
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

    fn ensure_formats(&mut self, scale: f32) -> Result<(), OverlayError> {
        let scale_pct = (scale * 100.0).round() as u32;
        if let Some(existing) = &self.formats {
            if existing.scale_pct == scale_pct {
                return Ok(());
            }
        }
        self.formats = Some(FormatSet::create(
            &self.dwrite_factory,
            &self.ui_font_family,
            &self.mono_font_family,
            scale,
        )?);
        Ok(())
    }

    /// Build scene layout from config & metrics snapshot and render into the DIB surface.
    pub fn render_snapshot(
        &mut self,
        config: &OverlayConfig,
        snapshot: &MetricsSnapshot,
    ) -> Result<(u32, u32), OverlayError> {
        let scene = build_scene(config, snapshot);
        self.render_scene(&scene)?;
        Ok((scene.width, scene.height))
    }

    /// Render a prebuilt [`OverlayScene`], recreating the DC render target once on
    /// `D2DERR_RECREATE_TARGET`.
    pub fn render_scene(&mut self, scene: &OverlayScene) -> Result<(), OverlayError> {
        self.ensure_surface(scene.width, scene.height)?;
        self.ensure_formats(scene.scale)?;

        match self.draw_scene_once(scene) {
            Ok(()) => Ok(()),
            Err(err_hr) if err_hr == D2DERR_RECREATE_TARGET.into() => {
                warn!("D2DERR_RECREATE_TARGET received; recreating DC render target once");
                let (rt, brush) = create_dc_render_target(&self.d2d_factory)?;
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

            // Rounded frosted background plate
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
            brush.SetColor(&to_d2d_color(scene.bg_color));
            rt.FillRoundedRectangle(&plate, brush);

            // Subtle upper sheen
            if scene.sheen_color.a > 0.001 {
                let sheen_plate = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: 1.0,
                        top: 1.0,
                        right: w as f32 - 1.0,
                        bottom: (h as f32 * 0.42).max(8.0),
                    },
                    radiusX: (scene.corner_radius - 0.5).max(1.0),
                    radiusY: (scene.corner_radius - 0.5).max(1.0),
                };
                brush.SetColor(&to_d2d_color(scene.sheen_color));
                rt.FillRoundedRectangle(&sheen_plate, brush);
            }

            // 1px outer hairline border
            brush.SetColor(&to_d2d_color(scene.border_color));
            rt.DrawRoundedRectangle(&plate, brush, 1.0, None);

            // Optional accent pill bar
            if let Some((rect, color)) = scene.accent_bar {
                let pill = D2D1_ROUNDED_RECT {
                    rect: to_d2d_rect(rect),
                    radiusX: 1.5,
                    radiusY: 1.5,
                };
                brush.SetColor(&to_d2d_color(color));
                rt.FillRoundedRectangle(&pill, brush);
            }

            // Dividers
            for div in &scene.dividers {
                brush.SetColor(&to_d2d_color(div.color));
                rt.DrawLine(
                    D2D_POINT_2F {
                        x: div.x1,
                        y: div.y1,
                    },
                    D2D_POINT_2F {
                        x: div.x2,
                        y: div.y2,
                    },
                    brush,
                    1.0,
                    None,
                );
            }

            // Progress & per-core mini bars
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
                    let fill_rect = RectF::new(bar.rect.x, bar.rect.y, bar.rect.w * ratio, bar.rect.h);
                    let fill_rr = D2D1_ROUNDED_RECT {
                        rect: to_d2d_rect(fill_rect),
                        radiusX: bar.radius,
                        radiusY: bar.radius,
                    };
                    brush.SetColor(&to_d2d_color(bar.fill));
                    rt.FillRoundedRectangle(&fill_rr, brush);
                }
            }

            // FrameTime vector line graph
            if let Some(graph) = &scene.graph {
                draw_graph(
                    &self.d2d_factory,
                    rt,
                    brush,
                    self.stroke_style.as_ref(),
                    graph,
                    formats,
                    &mut self.utf16_scratch,
                    scene.scale,
                );
            }

            // Text labels
            for label in &scene.labels {
                self.utf16_scratch.clear();
                self.utf16_scratch.extend(label.text.encode_utf16());
                brush.SetColor(&to_d2d_color(label.color));
                let fmt = formats.get(label.font, label.align);
                rt.DrawText(
                    &self.utf16_scratch,
                    fmt,
                    &to_d2d_rect(label.rect),
                    brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    Default::default(),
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

#[allow(clippy::too_many_arguments)]
unsafe fn draw_graph(
    factory: &ID2D1Factory,
    rt: &ID2D1DCRenderTarget,
    brush: &ID2D1SolidColorBrush,
    stroke_style: Option<&ID2D1StrokeStyle>,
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
        radiusX: 4.0 * scale,
        radiusY: 4.0 * scale,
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

    // Subtle mid grid line & 16.67ms (60Hz) reference line
    brush.SetColor(&to_d2d_color(graph.grid_color));
    let mid_y = plot_t + plot_h * 0.5;
    rt.DrawLine(
        D2D_POINT_2F { x: plot_l, y: mid_y },
        D2D_POINT_2F { x: plot_r, y: mid_y },
        brush,
        0.75,
        None,
    );
    if let Some(warn_ms) = graph.warn_line_ms {
        let ratio = (warn_ms / cap).clamp(0.0, 1.0);
        let wy = plot_b - ratio * plot_h;
        brush.SetColor(&to_d2d_color(RgbaColor {
            r: 0.98,
            g: 0.80,
            b: 0.08,
            a: 0.25,
        }));
        rt.DrawLine(
            D2D_POINT_2F { x: plot_l, y: wy },
            D2D_POINT_2F { x: plot_r, y: wy },
            brush,
            0.75,
            None,
        );
    }

    if graph.samples_ms.len() >= 2 {
        let n = graph.samples_ms.len();
        let step_x = plot_w / (n - 1) as f32;
        let sample_pt = |idx: usize, val: f32| -> D2D_POINT_2F {
            let ratio = (val.clamp(0.0, cap)) / cap;
            D2D_POINT_2F {
                x: plot_l + idx as f32 * step_x,
                y: plot_b - ratio * plot_h,
            }
        };

        // Area fill geometry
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

        // Stroke line geometry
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
                    rt.DrawGeometry(&line_geo, brush, (1.3 * scale).clamp(1.0, 2.4), stroke_style);
                }
            }
        }
    }

    if !graph.title.is_empty() {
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
