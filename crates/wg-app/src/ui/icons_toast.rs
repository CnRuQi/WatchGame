use eframe::egui::{
    self, Align2, Color32, CornerRadius, Frame, Margin, Pos2, Rect, RichText, Sense, Stroke, Vec2,
};
use wg_core::config::ThemeMode;

use super::theme::{regular_font, MiuixPalette};

pub fn miuix_warning_icon(painter: &egui::Painter, c: Pos2, r: f32, col: Color32) {
    let top = Pos2::new(c.x, c.y - r * 0.85);
    let bl = Pos2::new(c.x - r * 0.9, c.y + r * 0.75);
    let br = Pos2::new(c.x + r * 0.9, c.y + r * 0.75);
    let st = Stroke::new(1.6_f32, col);
    painter.line_segment([top, bl], st);
    painter.line_segment([bl, br], st);
    painter.line_segment([br, top], st);
    painter.line_segment([Pos2::new(c.x, c.y - r * 0.28), Pos2::new(c.x, c.y + r * 0.22)], st);
    painter.circle_filled(Pos2::new(c.x, c.y + r * 0.5), 1.15, col);
}

/// WatchGame 品牌圆角矢量徽标（深海墨底 + 蓝/翠帧率脉冲曲线，零 Emoji）
pub fn miuix_brand_logo(ui: &mut egui::Ui, p: &MiuixPalette, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let painter = ui.painter();
    let icon_bg = if p.is_dark {
        Color32::from_rgb(0x1E, 0x26, 0x36)
    } else {
        Color32::from_rgb(0x16, 0x1D, 0x2B)
    };
    let r = (size * 0.29).round().clamp(6.0, 14.0) as u8;
    painter.rect_filled(rect, CornerRadius::same(r), icon_bg);

    let inner = rect.shrink(size * 0.20);
    let stroke_blue = Stroke::new((size * 0.065).max(1.6), Color32::from_rgb(0x4D, 0x96, 0xFF));
    let stroke_green = Stroke::new((size * 0.065).max(1.6), Color32::from_rgb(0x34, 0xC7, 0x7B));

    let arm = inner.width() * 0.28;
    painter.line_segment([inner.left_top(), Pos2::new(inner.left() + arm, inner.top())], stroke_blue);
    painter.line_segment([inner.left_top(), Pos2::new(inner.left(), inner.top() + arm)], stroke_blue);
    painter.line_segment([inner.right_bottom(), Pos2::new(inner.right() - arm, inner.bottom())], stroke_green);
    painter.line_segment([inner.right_bottom(), Pos2::new(inner.right(), inner.bottom() - arm)], stroke_green);

    let cy = rect.center().y;
    let pts = vec![
        Pos2::new(inner.left(), cy + inner.height() * 0.08),
        Pos2::new(inner.left() + inner.width() * 0.26, cy + inner.height() * 0.08),
        Pos2::new(inner.left() + inner.width() * 0.42, cy - inner.height() * 0.30),
        Pos2::new(inner.left() + inner.width() * 0.60, cy + inner.height() * 0.28),
        Pos2::new(inner.left() + inner.width() * 0.74, cy - inner.height() * 0.04),
        Pos2::new(inner.right(), cy - inner.height() * 0.04),
    ];
    painter.add(egui::Shape::line(pts, stroke_blue));
}

/// 纯矢量主题模式图标（自动半圆 / 太阳 / 月亮，零 Emoji）
pub fn miuix_theme_icon(
    painter: &egui::Painter,
    c: Pos2,
    mode: ThemeMode,
    fg: Color32,
    bg: Color32,
) {
    let st = Stroke::new(1.5_f32, fg);
    match mode {
        ThemeMode::Auto => {
            painter.circle_stroke(c, 5.8, st);
            let steps = 12;
            let mut pts = Vec::with_capacity(steps + 1);
            for i in 0..=steps {
                let ang = std::f32::consts::FRAC_PI_2
                    + (i as f32 / steps as f32) * std::f32::consts::PI;
                pts.push(Pos2::new(c.x + ang.cos() * 5.6, c.y + ang.sin() * 5.6));
            }
            painter.add(egui::Shape::convex_polygon(pts, fg, Stroke::NONE));
        }
        ThemeMode::Light => {
            painter.circle_stroke(c, 3.3, st);
            for i in 0..8 {
                let ang = i as f32 * std::f32::consts::FRAC_PI_4;
                let p0 = Pos2::new(c.x + ang.cos() * 5.2, c.y + ang.sin() * 5.2);
                let p1 = Pos2::new(c.x + ang.cos() * 7.2, c.y + ang.sin() * 7.2);
                painter.line_segment([p0, p1], st);
            }
        }
        ThemeMode::Dark => {
            painter.circle_filled(c, 5.8, fg);
            painter.circle_filled(Pos2::new(c.x + 2.6, c.y - 2.2), 4.8, bg);
        }
    }
}

/// 9 宫格定位板内的纯几何锚点标记
pub fn miuix_anchor_dot(painter: &egui::Painter, rect: Rect, row: usize, col: usize, color: Color32) {
    let pad_x = rect.width() * 0.24;
    let pad_y = rect.height() * 0.24;
    let x = match col {
        0 => rect.left() + pad_x,
        1 => rect.center().x,
        _ => rect.right() - pad_x,
    };
    let y = match row {
        0 => rect.top() + pad_y,
        1 => rect.center().y,
        _ => rect.bottom() - pad_y,
    };
    let dot_w = if col == 1 { 10.0 } else { 8.0 };
    let dot_h = if row == 1 { 8.0 } else { 6.0 };
    painter.rect_filled(
        Rect::from_center_size(Pos2::new(x, y), Vec2::new(dot_w, dot_h)),
        CornerRadius::same(3),
        color,
    );
}

/// 小巧锁头矢量图标（用于顶栏独立锁定按钮）
pub fn miuix_lock_icon(painter: &egui::Painter, c: Pos2, locked: bool, col: Color32) {
    let st = Stroke::new(1.4_f32, col);
    let body = Rect::from_center_size(Pos2::new(c.x, c.y + 1.8), Vec2::new(8.5, 6.2));
    painter.rect_stroke(body, CornerRadius::same(1), st, egui::StrokeKind::Inside);
    let shackle_x = if locked { c.x } else { c.x + 1.8 };
    painter.line_segment(
        [Pos2::new(shackle_x - 2.4, body.top()), Pos2::new(shackle_x - 2.4, c.y - 3.6)],
        st,
    );
    painter.line_segment(
        [Pos2::new(shackle_x - 2.4, c.y - 3.6), Pos2::new(shackle_x + 2.4, c.y - 3.6)],
        st,
    );
    if locked {
        painter.line_segment(
            [Pos2::new(shackle_x + 2.4, c.y - 3.6), Pos2::new(shackle_x + 2.4, body.top())],
            st,
        );
    }
}

/// 小巧眼睛矢量图标（用于顶栏独立预览按钮）
pub fn miuix_eye_icon(painter: &egui::Painter, c: Pos2, active: bool, col: Color32) {
    let st = Stroke::new(1.3_f32, col);
    let pts_top = [
        Pos2::new(c.x - 6.0, c.y),
        Pos2::new(c.x - 2.5, c.y - 3.4),
        Pos2::new(c.x + 2.5, c.y - 3.4),
        Pos2::new(c.x + 6.0, c.y),
    ];
    let pts_bot = [
        Pos2::new(c.x - 6.0, c.y),
        Pos2::new(c.x - 2.5, c.y + 3.4),
        Pos2::new(c.x + 2.5, c.y + 3.4),
        Pos2::new(c.x + 6.0, c.y),
    ];
    painter.add(egui::Shape::line(pts_top.to_vec(), st));
    painter.add(egui::Shape::line(pts_bot.to_vec(), st));
    if active {
        painter.circle_filled(c, 2.0, col);
    } else {
        painter.circle_stroke(c, 1.8, st);
    }
}

/// MIUIX 底部悬浮胶囊 Snackbar
pub fn miuix_toast(ctx: &egui::Context, p: &MiuixPalette, text: &str, is_err: bool, alpha: f32) {
    let accent = if is_err {
        p.status_danger_text
    } else {
        p.status_ok_text
    };
    let base_bg = if is_err {
        p.status_danger_soft
    } else {
        p.bg_surface
    };
    let a_bg = ((if p.is_dark { 246.0 } else { 250.0 }) * alpha).round() as u8;
    let a_fg = (255.0 * alpha).round() as u8;
    let fill = Color32::from_rgba_unmultiplied(base_bg.r(), base_bg.g(), base_bg.b(), a_bg);
    let accent_a = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), a_fg);
    let text_col = Color32::from_rgba_unmultiplied(
        p.text_primary.r(),
        p.text_primary.g(),
        p.text_primary.b(),
        a_fg,
    );
    let stroke_col = Color32::from_rgba_unmultiplied(
        accent.r(),
        accent.g(),
        accent.b(),
        (135.0 * alpha).round() as u8,
    );

    egui::Area::new(egui::Id::new("wg_miuix_toast"))
        .anchor(Align2::CENTER_BOTTOM, Vec2::new(0.0, -16.0))
        .order(egui::Order::Foreground)
        .interactable(false)
        .show(ctx, |ui| {
            Frame::new()
                .fill(fill)
                .stroke(Stroke::new(1.0_f32, stroke_col))
                .corner_radius(CornerRadius::same(16))
                .shadow(p.popup_shadow)
                .inner_margin(Margin::symmetric(14, 9))
                .show(ui, |ui| {
                    ui.set_max_width(640.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if is_err {
                            let (icon_rect, _) =
                                ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                            miuix_warning_icon(ui.painter(), icon_rect.center(), 6.5, accent_a);
                        } else {
                            let (dot_rect, _) =
                                ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                            ui.painter().circle_filled(dot_rect.center(), 3.8, accent_a);
                        }
                        ui.add(
                            egui::Label::new(
                                RichText::new(text)
                                    .font(regular_font(12.0))
                                    .color(text_col),
                            )
                            .wrap(),
                        );
                    });
                });
        });
}
