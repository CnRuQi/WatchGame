use eframe::egui::{
    self, Align2, Color32, CornerRadius, Pos2, Rect, Stroke, StrokeKind, Vec2,
};
use wg_core::config::{OverlayConfig, OverlayPreset, TextEdgeStyle};
use wg_overlay::{
    font_role_px, resolve_text_edge, FontRole, OverlayRenderer, OverlayScene, RgbaColor, TextAlign,
};

use super::theme::{bold_font, mono_font, regular_font, RADIUS_INNER};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewBackdrop {
    DarkGame,
    LightSnow,
    HighContrastNeon,
}

#[derive(Default)]
pub struct PreviewCache {
    renderer: Option<OverlayRenderer>,
    init_failed: bool,
    pub texture: Option<egui::TextureHandle>,
    last_key: Option<(OverlayConfig, bool, u32, i64, bool, bool)>,
    pub last_scene_px: (u32, u32),
}

impl std::fmt::Debug for PreviewCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreviewCache")
            .field("has_renderer", &self.renderer.is_some())
            .field("init_failed", &self.init_failed)
            .field("last_scene_px", &self.last_scene_px)
            .finish()
    }
}

impl PreviewCache {
    pub fn release(&mut self) {
        self.renderer = None;
        self.texture = None;
        self.last_key = None;
        self.last_scene_px = (0, 0);
    }

    pub fn ensure_rendered(
        &mut self,
        egui_ctx: &egui::Context,
        ov: &OverlayConfig,
        snapshot: &wg_core::model::MetricsSnapshot,
        using_mock: bool,
        dpi_scale: f32,
    ) -> bool {
        if !self.init_failed && self.renderer.is_none() {
            match OverlayRenderer::new() {
                Ok(r) => self.renderer = Some(r),
                Err(_) => self.init_failed = true,
            }
        }
        let Some(renderer) = self.renderer.as_mut() else {
            return false;
        };
        let key = (
            ov.clone(),
            using_mock,
            (dpi_scale * 100.0).round() as u32,
            if using_mock { 0 } else { snapshot.timestamp_unix_ms },
            snapshot.benchmark.active,
            snapshot.alerts.any(),
        );
        if self.texture.is_none() || self.last_key.as_ref() != Some(&key) {
            let res = renderer
                .build_measured_scene(ov, snapshot, dpi_scale)
                .and_then(|s| renderer.render_scene_rgba(&s, wg_overlay::Backdrop::Transparent));
            match res {
                Ok((rgba, w, h)) => {
                    let img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                    match &mut self.texture {
                        Some(tex) => tex.set(img, egui::TextureOptions::LINEAR),
                        None => {
                            self.texture = Some(egui_ctx.load_texture(
                                "wg_overlay_preview_d2d",
                                img,
                                egui::TextureOptions::LINEAR,
                            ));
                        }
                    }
                    self.last_scene_px = (w, h);
                }
                Err(_) => self.texture = None,
            }
            self.last_key = Some(key);
        }
        self.texture.is_some()
    }
}

fn rgba_to_color32(c: RgbaColor) -> Color32 {
    let ch = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgba_unmultiplied(ch(c.r), ch(c.g), ch(c.b), ch(c.a))
}

/// Realistic game-like backdrops designed to stress-test `bg_opacity = 0.0` Outline8 readability.
pub fn draw_preview_backdrop(painter: &egui::Painter, rect: Rect, backdrop: PreviewBackdrop) {
    let r = CornerRadius::same(RADIUS_INNER);
    match backdrop {
        PreviewBackdrop::DarkGame => {
            painter.rect_filled(rect, r, Color32::from_rgb(0x0B, 0x11, 0x1D));
            // Horizon glow bands simulating night sky + distant city lights.
            let bands = 6;
            let bh = rect.height() / bands as f32;
            for i in 0..bands {
                let y0 = rect.top() + i as f32 * bh;
                let a = (10 + i * 7) as u8;
                painter.rect_filled(
                    Rect::from_min_size(Pos2::new(rect.left(), y0), Vec2::new(rect.width(), bh + 1.0)),
                    if i == 0 || i == bands - 1 { r } else { CornerRadius::ZERO },
                    Color32::from_rgba_unmultiplied(30, 64, 125, a),
                );
            }
            // Subtle simulated HUD line + horizon highlight.
            let hy = rect.top() + rect.height() * 0.62;
            painter.line_segment(
                [Pos2::new(rect.left() + 18.0, hy), Pos2::new(rect.right() - 18.0, hy)],
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(96, 165, 250, 42)),
            );
            painter.circle_filled(
                Pos2::new(rect.left() + rect.width() * 0.24, rect.top() + rect.height() * 0.34),
                64.0,
                Color32::from_rgba_unmultiplied(59, 130, 246, 28),
            );
            painter.circle_filled(
                Pos2::new(rect.left() + rect.width() * 0.78, rect.top() + rect.height() * 0.58),
                74.0,
                Color32::from_rgba_unmultiplied(16, 185, 129, 22),
            );
        }
        PreviewBackdrop::LightSnow => {
            painter.rect_filled(rect, r, Color32::from_rgb(0xDC, 0xE7, 0xF5));
            // Bright snowfield ridge + sunlit cloud highlight to test transparent white-on-white outline.
            painter.circle_filled(
                Pos2::new(rect.left() + rect.width() * 0.28, rect.top() + rect.height() * 0.18),
                96.0,
                Color32::from_rgba_unmultiplied(255, 255, 255, 210),
            );
            painter.circle_filled(
                Pos2::new(rect.left() + rect.width() * 0.68, rect.top() + rect.height() * 0.26),
                82.0,
                Color32::from_rgba_unmultiplied(255, 255, 255, 175),
            );
            let slope = vec![
                Pos2::new(rect.left(), rect.bottom()),
                Pos2::new(rect.left(), rect.top() + rect.height() * 0.56),
                Pos2::new(rect.left() + rect.width() * 0.42, rect.top() + rect.height() * 0.42),
                Pos2::new(rect.left() + rect.width() * 0.75, rect.top() + rect.height() * 0.58),
                Pos2::new(rect.right(), rect.top() + rect.height() * 0.44),
                Pos2::new(rect.right(), rect.bottom()),
            ];
            painter.add(egui::Shape::convex_polygon(
                slope,
                Color32::from_rgba_unmultiplied(248, 250, 252, 220),
                Stroke::NONE,
            ));
            // Subtle bright crosshair/compass lines near top.
            painter.line_segment(
                [Pos2::new(rect.left() + rect.width() * 0.35, rect.top() + 14.0), Pos2::new(rect.left() + rect.width() * 0.65, rect.top() + 14.0)],
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(148, 163, 184, 95)),
            );
        }
        PreviewBackdrop::HighContrastNeon => {
            let colors = [
                Color32::from_rgb(0x9D, 0x17, 0x4D),
                Color32::from_rgb(0x03, 0x69, 0xA1),
                Color32::from_rgb(0xC2, 0x41, 0x0C),
                Color32::from_rgb(0x4C, 0x1D, 0x95),
            ];
            let w4 = rect.width() / 4.0;
            for (i, c) in colors.iter().enumerate() {
                painter.rect_filled(
                    Rect::from_min_max(
                        Pos2::new(rect.left() + i as f32 * w4, rect.top()),
                        Pos2::new(rect.left() + (i + 1) as f32 * w4 + 1.0, rect.bottom()),
                    ),
                    if i == 0 || i == 3 { r } else { CornerRadius::ZERO },
                    *c,
                );
            }
            // Diagonal grid lines for worst-case outline legibility test.
            let mut gx = rect.left() - rect.height();
            while gx < rect.right() {
                painter.line_segment(
                    [Pos2::new(gx, rect.bottom()), Pos2::new(gx + rect.height(), rect.top())],
                    Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 36)),
                );
                gx += 32.0;
            }
        }
    }
    painter.rect_stroke(
        rect,
        r,
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 35)),
        StrokeKind::Inside,
    );
}

/// Fallback egui painter for `wg_overlay::OverlayScene` when offscreen Direct2D is unavailable.
pub fn draw_overlay_scene_egui(painter: &egui::Painter, origin: Pos2, ratio: f32, scene: &OverlayScene) {
    let map_rect = |rx: f32, ry: f32, rw: f32, rh: f32| {
        Rect::from_min_size(
            Pos2::new(origin.x + rx * ratio, origin.y + ry * ratio),
            Vec2::new(rw * ratio, rh * ratio),
        )
    };
    let plate = map_rect(0.0, 0.0, scene.width as f32, scene.height as f32);
    let r = CornerRadius::same((scene.corner_radius * ratio).round().clamp(0.0, 20.0) as u8);
    if scene.bg_color.a > 0.005 {
        painter.rect_filled(plate, r, rgba_to_color32(scene.bg_color));
    }
    if scene.border_color.a > 0.005 {
        painter.rect_stroke(plate, r, Stroke::new(1.0_f32, rgba_to_color32(scene.border_color)), StrokeKind::Inside);
    }
    if let Some((br, col)) = scene.accent_bar {
        painter.rect_filled(map_rect(br.x, br.y, br.w, br.h), CornerRadius::same(2), rgba_to_color32(col));
    }
    for d in &scene.dividers {
        painter.line_segment(
            [Pos2::new(origin.x + d.x1 * ratio, origin.y + d.y1 * ratio), Pos2::new(origin.x + d.x2 * ratio, origin.y + d.y2 * ratio)],
            Stroke::new(1.0_f32, rgba_to_color32(d.color)),
        );
    }
    for pill in &scene.pills {
        let pr = map_rect(pill.rect.x, pill.rect.y, pill.rect.w, pill.rect.h);
        let rad = CornerRadius::same((pill.radius * ratio).round().clamp(0.0, 12.0) as u8);
        painter.rect_filled(pr, rad, rgba_to_color32(pill.fill));
        if pill.stroke.a > 0.005 {
            painter.rect_stroke(pr, rad, Stroke::new(1.0_f32, rgba_to_color32(pill.stroke)), StrokeKind::Inside);
        }
        if let Some((dx, dy, dr, dc)) = pill.dot {
            painter.circle_filled(Pos2::new(origin.x + dx * ratio, origin.y + dy * ratio), dr * ratio, rgba_to_color32(dc));
        }
    }
    let shadow_col = Color32::from_rgba_unmultiplied(8, 10, 16, 235);
    let t = (scene.scale * ratio).clamp(0.8, 2.0);
    for lbl in &scene.labels {
        let lr = map_rect(lbl.rect.x, lbl.rect.y, lbl.rect.w, lbl.rect.h);
        let (x, align) = match lbl.align {
            TextAlign::Left => (lr.left(), Align2::LEFT_CENTER),
            TextAlign::Center => (lr.center().x, Align2::CENTER_CENTER),
            TextAlign::Right => (lr.right(), Align2::RIGHT_CENTER),
        };
        let px = (font_role_px(lbl.font, scene.scale, scene.font_size_delta) * ratio).max(7.5);
        let font = match lbl.font {
            FontRole::HeroValue | FontRole::Value | FontRole::Unit | FontRole::Small => mono_font(px),
            FontRole::Title | FontRole::Tag => bold_font(px),
            FontRole::Label => regular_font(px),
        };
        let pos = Pos2::new(x, lr.center().y);
        let edge = lbl.edge_override.unwrap_or_else(|| resolve_text_edge(scene.text_edge, scene.bg_color.a, OverlayPreset::CompactBar));
        if matches!(edge, TextEdgeStyle::Outline4 | TextEdgeStyle::Outline8) {
            for (dx, dy) in [(-t, 0.0), (t, 0.0), (0.0, -t), (0.0, t)] {
                painter.text(pos + Vec2::new(dx, dy), align, &lbl.text, font.clone(), shadow_col);
            }
        } else {
            painter.text(pos + Vec2::new(t, t), align, &lbl.text, font.clone(), shadow_col);
        }
        painter.text(pos, align, &lbl.text, font, rgba_to_color32(lbl.color));
    }
}
