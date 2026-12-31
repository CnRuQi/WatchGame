use std::ops::RangeInclusive;

use eframe::egui::{
    self, Align2, Color32, CornerRadius, Frame, Margin, Pos2, Rect, RichText, Sense, Stroke,
    StrokeKind, Vec2,
};
use wg_core::config::ThemeMode;

use super::theme::{
    bold_font, mono_font, regular_font, MiuixPalette, RADIUS_CARD, RADIUS_CONTROL, RADIUS_INNER,
    RADIUS_SMALL,
};

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonTone {
    Primary,
    Tonal,
    Secondary,
    Danger,
    DangerSolid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonShape {
    Rounded,
    Pill,
}

pub fn blend_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let k = t.clamp(0.0, 1.0);
    let lerp = |x: u8, y: u8| -> u8 {
        (x as f32 + (y as f32 - x as f32) * k)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgba_unmultiplied(
        lerp(a.r(), b.r()),
        lerp(a.g(), b.g()),
        lerp(a.b(), b.b()),
        lerp(a.a(), b.a()),
    )
}

pub fn shift_tone(c: Color32, is_dark: bool, amount: f32) -> Color32 {
    if is_dark {
        blend_color(c, Color32::WHITE, amount)
    } else {
        blend_color(c, Color32::BLACK, amount)
    }
}

pub fn miuix_card(
    ui: &mut egui::Ui,
    p: &MiuixPalette,
    margin: Margin,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    miuix_card_min_height(ui, p, margin, 0.0, add_contents);
}

/// 等高 MIUIX 卡片：`min_height` 为外框最小总高度，内部内容区自动扣除上下 margin，
/// 配合 `ui.set_min_height` 确保并排 2/3 列卡片底边严格对齐。
pub fn miuix_card_min_height(
    ui: &mut egui::Ui,
    p: &MiuixPalette,
    margin: Margin,
    min_height: f32,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    let stroke_col = if p.is_dark {
        p.border_hairline
    } else {
        Color32::from_rgba_unmultiplied(210, 215, 224, 165)
    };
    let inner_min_h = (min_height - f32::from(margin.top) - f32::from(margin.bottom)).max(0.0);
    Frame::new()
        .fill(p.bg_surface)
        .stroke(Stroke::new(1.0_f32, stroke_col))
        .corner_radius(CornerRadius::same(RADIUS_CARD))
        .shadow(p.card_shadow)
        .inner_margin(margin)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if inner_min_h > 0.0 {
                ui.set_min_height(inner_min_h);
            }
            add_contents(ui);
        });
}

/// 严格 3 行骨架 + 固定高度的 KPI 砖块：
/// 顶部 `11px` 标签 + 中间统一 `22px` Bold Mono 数值 + 底部 `10.5px` 副标。
#[allow(clippy::too_many_arguments)]
pub fn miuix_kpi_tile(
    ui: &mut egui::Ui,
    p: &MiuixPalette,
    label: &str,
    value: &str,
    sub: &str,
    value_color: Color32,
    sub_color: Color32,
    fixed_height: f32,
) {
    let w = ui.available_width().max(60.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, fixed_height), Sense::hover());
    let stroke_col = if p.is_dark {
        p.border_hairline
    } else {
        Color32::from_rgba_unmultiplied(210, 215, 224, 165)
    };
    let painter = ui.painter();
    painter.add(p.card_shadow.as_shape(rect, CornerRadius::same(RADIUS_CARD)));
    painter.rect_filled(rect, CornerRadius::same(RADIUS_CARD), p.bg_surface);
    painter.rect_stroke(
        rect,
        CornerRadius::same(RADIUS_CARD),
        Stroke::new(1.0_f32, stroke_col),
        StrokeKind::Inside,
    );

    let pad_y = ((fixed_height - 62.0) * 0.5).clamp(7.0, 12.0);
    let inner = rect.shrink2(Vec2::new(14.0, pad_y));
    let label_h = 15.0_f32;
    let sub_h = 14.0_f32;
    let value_h = (inner.height() - label_h - sub_h - 4.0).max(24.0);

    let label_rect = Rect::from_min_size(inner.min, Vec2::new(inner.width(), label_h));
    let value_rect = Rect::from_min_size(
        Pos2::new(inner.left(), label_rect.bottom() + 2.0),
        Vec2::new(inner.width(), value_h),
    );
    let sub_rect = Rect::from_min_size(
        Pos2::new(inner.left(), inner.bottom() - sub_h),
        Vec2::new(inner.width(), sub_h),
    );

    let clip = inner.intersect(ui.clip_rect());
    let mut row_label = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(label_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    row_label.set_clip_rect(clip);
    row_label.add(
        egui::Label::new(
            RichText::new(label)
                .font(regular_font(11.0))
                .color(p.text_tertiary),
        )
        .truncate(),
    );

    let mut row_val = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(value_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    row_val.set_clip_rect(clip);
    row_val.add(
        egui::Label::new(
            RichText::new(value)
                .font(mono_font(22.0))
                .strong()
                .color(value_color),
        )
        .truncate(),
    );

    let mut row_sub = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(sub_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    row_sub.set_clip_rect(clip);
    row_sub.add(
        egui::Label::new(
            RichText::new(sub)
                .font(regular_font(10.5))
                .color(sub_color),
        )
        .truncate(),
    );

    if !sub.is_empty() {
        resp.on_hover_text(format!("{label}: {value} ({sub})"));
    }
}

/// 紧凑等高次级 KPI 小砖块（用于帧率卡片内部 4 项指标统一字号与高度）。
pub fn miuix_compact_metric(
    ui: &mut egui::Ui,
    p: &MiuixPalette,
    label: &str,
    value: &str,
    value_color: Color32,
    fixed_height: f32,
) {
    let w = ui.available_width().max(54.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, fixed_height), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), p.bg_inset);
    painter.rect_stroke(
        rect,
        CornerRadius::same(RADIUS_CONTROL),
        Stroke::new(1.0_f32, p.border_hairline),
        StrokeKind::Inside,
    );

    let inner = rect.shrink2(Vec2::new(9.0, 5.0));
    let label_rect = Rect::from_min_size(inner.min, Vec2::new(inner.width(), 13.0));
    let value_rect = Rect::from_min_size(
        Pos2::new(inner.left(), inner.bottom() - 20.0),
        Vec2::new(inner.width(), 20.0),
    );
    let clip = inner.intersect(ui.clip_rect());

    let mut row_label = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(label_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    row_label.set_clip_rect(clip);
    row_label.add(
        egui::Label::new(
            RichText::new(label)
                .font(regular_font(10.0))
                .color(p.text_tertiary),
        )
        .truncate(),
    );

    let mut row_val = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(value_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    row_val.set_clip_rect(clip);
    row_val.add(
        egui::Label::new(
            RichText::new(value)
                .font(mono_font(15.5))
                .strong()
                .color(value_color),
        )
        .truncate(),
    );

    resp.on_hover_text(format!("{label}: {value}"));
}

pub fn miuix_inset_box(
    ui: &mut egui::Ui,
    p: &MiuixPalette,
    margin: Margin,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    Frame::new()
        .fill(p.bg_inset)
        .stroke(Stroke::new(1.0_f32, p.border_hairline))
        .corner_radius(CornerRadius::same(RADIUS_INNER))
        .inner_margin(margin)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui);
        });
}

pub fn miuix_divider(ui: &mut egui::Ui, p: &MiuixPalette, indent: f32) {
    let w = ui.available_width().max(16.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 2.0), Sense::hover());
    let x0 = (rect.left() + indent).min(rect.right());
    let x1 = (rect.right() - indent).max(x0);
    ui.painter().line_segment(
        [Pos2::new(x0, rect.center().y), Pos2::new(x1, rect.center().y)],
        Stroke::new(1.0_f32, p.border_hairline),
    );
}

pub fn miuix_section_header(
    ui: &mut egui::Ui,
    p: &MiuixPalette,
    title: &str,
    subtitle: Option<&str>,
) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.label(
            RichText::new(title)
                .font(bold_font(14.0))
                .color(p.text_primary),
        );
        if let Some(sub) = subtitle {
            ui.label(
                RichText::new(sub)
                    .font(regular_font(11.5))
                    .color(p.text_tertiary),
            );
        }
    });
}

pub fn miuix_setting_row(
    ui: &mut egui::Ui,
    p: &MiuixPalette,
    title: &str,
    description: Option<&str>,
    right_ui: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(
                RichText::new(title)
                    .font(bold_font(12.5))
                    .color(p.text_primary),
            );
            if let Some(desc) = description {
                ui.label(
                    RichText::new(desc)
                        .font(regular_font(11.0))
                        .color(p.text_tertiary),
                );
            }
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), right_ui);
    });
}

pub fn miuix_status_chip(
    ui: &mut egui::Ui,
    text: &str,
    dot_color: Color32,
    text_color: Color32,
    fill: Color32,
) -> egui::Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), bold_font(11.0), text_color);
    let pad_x = 9.0_f32;
    let dot_r = 3.2_f32;
    let gap = 5.0_f32;
    let total_w = pad_x * 2.0 + dot_r * 2.0 + gap + galley.size().x;
    let total_h = (galley.size().y + 8.0).max(22.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(total_w, total_h), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same((total_h * 0.5).round() as u8), fill);
    painter.circle_filled(
        Pos2::new(rect.left() + pad_x + dot_r, rect.center().y),
        dot_r,
        dot_color,
    );
    painter.galley(
        Pos2::new(
            rect.left() + pad_x + dot_r * 2.0 + gap,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        text_color,
    );
    resp
}

pub fn miuix_badge(
    ui: &mut egui::Ui,
    text: &str,
    text_color: Color32,
    fill: Color32,
) -> egui::Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), bold_font(10.5), text_color);
    let total_w = galley.size().x + 12.0;
    let total_h = (galley.size().y + 6.0).max(18.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(total_w, total_h), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same((total_h * 0.5).round() as u8), fill);
    painter.galley(
        Pos2::new(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        text_color,
    );
    resp
}

/// 统一传感器来源徽章（无 Emoji，18px 紧凑胶囊，自动按源语义着色）。
pub fn miuix_source_badge(ui: &mut egui::Ui, p: &MiuixPalette, source: &str) -> egui::Response {
    let label = if source.trim().is_empty() {
        "未知"
    } else {
        source.trim()
    };
    let (fg, bg) = super::theme::source_badge_colors(p, label);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), bold_font(10.0), fg);
    let total_w = galley.size().x + 11.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(total_w, 18.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(9), bg);
    painter.galley(
        Pos2::new(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        fg,
    );
    resp
}

fn button_colors(p: &MiuixPalette, tone: ButtonTone, enabled: bool) -> (Color32, Color32, Color32) {
    if !enabled {
        return (p.bg_elevated, Color32::TRANSPARENT, p.text_tertiary);
    }
    match tone {
        ButtonTone::Primary => (p.primary_fill, Color32::TRANSPARENT, p.on_primary),
        ButtonTone::Tonal => (p.primary_soft, Color32::TRANSPARENT, p.primary_text),
        ButtonTone::Secondary => (p.bg_elevated, p.border_hairline, p.text_primary),
        ButtonTone::Danger => (p.status_danger_soft, Color32::TRANSPARENT, p.status_danger_text),
        ButtonTone::DangerSolid => (p.status_danger, Color32::TRANSPARENT, p.on_primary),
    }
}

pub fn miuix_button_widget<'a>(
    p: &MiuixPalette,
    text: &'a str,
    min_size: Vec2,
    tone: ButtonTone,
    shape: ButtonShape,
    enabled: bool,
) -> egui::Button<'a> {
    let (fill, stroke, fg) = button_colors(p, tone, enabled);
    let radius = match shape {
        ButtonShape::Rounded => RADIUS_CONTROL,
        ButtonShape::Pill => (min_size.y * 0.5).round().clamp(10.0, 20.0) as u8,
    };
    let font = if matches!(tone, ButtonTone::Primary | ButtonTone::DangerSolid) {
        bold_font(12.0)
    } else {
        regular_font(12.0)
    };
    egui::Button::new(RichText::new(text).font(font).color(fg))
        .fill(fill)
        .stroke(if stroke == Color32::TRANSPARENT {
            Stroke::NONE
        } else {
            Stroke::new(1.0_f32, stroke)
        })
        .corner_radius(CornerRadius::same(radius))
        .min_size(min_size)
}

pub fn miuix_button(
    ui: &mut egui::Ui,
    p: &MiuixPalette,
    text: &str,
    min_size: Vec2,
    tone: ButtonTone,
    shape: ButtonShape,
    enabled: bool,
) -> egui::Response {
    ui.add_enabled(
        enabled,
        miuix_button_widget(p, text, min_size, tone, shape, enabled),
    )
}

/// MIUIX (HyperOS) 40×22 全圆胶囊开关（带平滑位移与按压微展宽）
pub fn miuix_switch(
    ui: &mut egui::Ui,
    p: &MiuixPalette,
    id_salt: &str,
    checked: &mut bool,
    label: &str,
) -> egui::Response {
    let sw_w = 40.0_f32;
    let sw_h = 22.0_f32;
    let has_label = !label.is_empty();
    let gap = if has_label { 8.0_f32 } else { 0.0_f32 };
    let galley = has_label.then(|| {
        ui.painter()
            .layout_no_wrap(label.to_string(), regular_font(12.0), p.text_primary)
    });
    let label_w = galley.as_ref().map_or(0.0, |g| g.size().x + 2.0);
    let total_w = sw_w + gap + label_w;
    let total_h = sw_h.max(24.0);

    let (rect, mut resp) = ui.allocate_exact_size(Vec2::new(total_w, total_h), Sense::click());
    if resp.clicked() {
        *checked = !*checked;
        resp.mark_changed();
    }

    let anim_id = ui.make_persistent_id(id_salt);
    let t = ui.ctx().animate_bool_with_time(anim_id, *checked, 0.14);

    let sw_rect = Rect::from_min_size(
        Pos2::new(rect.left(), rect.center().y - sw_h * 0.5),
        Vec2::new(sw_w, sw_h),
    );
    let track_base = blend_color(p.switch_track_off, p.primary_accent, t);
    let track_col = if resp.hovered() {
        shift_tone(track_base, p.is_dark, 0.06)
    } else {
        track_base
    };

    let painter = ui.painter();
    if resp.has_focus() {
        painter.rect_stroke(
            sw_rect.expand(2.5),
            CornerRadius::same(14),
            Stroke::new(1.5_f32, p.primary_text),
            StrokeKind::Outside,
        );
    }
    painter.rect_filled(sw_rect, CornerRadius::same(11), track_col);

    let knob_pad = 3.0_f32;
    let knob_d = sw_h - knob_pad * 2.0;
    let stretch = if resp.is_pointer_button_down_on() {
        3.0_f32
    } else {
        0.0_f32
    };
    let travel = sw_w - knob_pad * 2.0 - knob_d - stretch;
    let knob_x = sw_rect.left() + knob_pad + t * travel;
    let knob_rect = Rect::from_min_size(
        Pos2::new(knob_x, sw_rect.top() + knob_pad),
        Vec2::new(knob_d + stretch, knob_d),
    );
    painter.rect_filled(
        knob_rect.translate(Vec2::new(0.0, 1.0)),
        CornerRadius::same(8),
        Color32::from_rgba_unmultiplied(0, 0, 0, 28),
    );
    painter.rect_filled(knob_rect, CornerRadius::same(8), Color32::WHITE);

    if let Some(g) = galley {
        painter.galley(
            Pos2::new(sw_rect.right() + gap, rect.center().y - g.size().y * 0.5),
            g,
            p.text_primary,
        );
    }

    resp
}

/// MIUIX 分段胶囊切换器（`bg_inset` 底座 + `bg_surface` 高亮胶囊块，预留粗体宽度防抖动）
pub fn miuix_segmented<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    p: &MiuixPalette,
    id_salt: &str,
    options: &[(&str, T)],
    current: &mut T,
) -> bool {
    let mut changed = false;
    let inner_h = 26.0_f32;
    let pad = 3.0_f32;

    Frame::new()
        .fill(p.bg_inset)
        .stroke(Stroke::new(1.0_f32, p.border_hairline))
        .corner_radius(CornerRadius::same(16))
        .inner_margin(Margin::same(pad as i8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (idx, (label, val)) in options.iter().enumerate() {
                    let active = *current == *val;
                    let font = if active {
                        bold_font(12.0)
                    } else {
                        regular_font(12.0)
                    };
                    let text_col = if active {
                        p.primary_text
                    } else {
                        p.text_secondary
                    };
                    let reserve = ui.painter().layout_no_wrap(
                        (*label).to_string(),
                        bold_font(12.0),
                        text_col,
                    );
                    let w = reserve.size().x + 22.0;
                    let (rect, resp) =
                        ui.allocate_exact_size(Vec2::new(w, inner_h), Sense::click());
                    let _ = ui.make_persistent_id((id_salt, idx));

                    if active {
                        ui.painter()
                            .rect_filled(rect, CornerRadius::same(13), p.bg_surface);
                        if !p.is_dark {
                            ui.painter().rect_stroke(
                                rect,
                                CornerRadius::same(13),
                                Stroke::new(
                                    1.0_f32,
                                    Color32::from_rgba_unmultiplied(15, 23, 42, 16),
                                ),
                                StrokeKind::Inside,
                            );
                        }
                    } else if resp.hovered() {
                        ui.painter()
                            .rect_filled(rect, CornerRadius::same(13), p.bg_hover);
                    }
                    ui.painter()
                        .text(rect.center(), Align2::CENTER_CENTER, *label, font, text_col);
                    if resp.clicked() && !active {
                        *current = *val;
                        changed = true;
                    }
                }
            });
        });

    changed
}

pub fn miuix_readout_pill(ui: &mut egui::Ui, p: &MiuixPalette, text: &str, width: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 24.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(RADIUS_SMALL), p.bg_inset);
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        mono_font(11.0),
        p.text_primary,
    );
}

/// HyperOS 标志性厚胶囊滑块（24px 全圆角槽 + 饱满圆润填充条 + 端头竖白条 + 固定宽读数）
#[allow(clippy::too_many_arguments)]
pub fn miuix_slider(
    ui: &mut egui::Ui,
    p: &MiuixPalette,
    label: &str,
    value: &mut f32,
    range: RangeInclusive<f32>,
    accent: Color32,
    readout: &str,
) -> egui::Response {
    let mut out_resp: Option<egui::Response> = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.add_sized(
            Vec2::new(112.0, 24.0),
            egui::Label::new(
                RichText::new(label)
                    .font(regular_font(12.0))
                    .color(p.text_secondary),
            ),
        );

        let readout_w = 62.0_f32;
        let w = (ui.available_width() - readout_w - 10.0).max(80.0);
        let h = 22.0_f32;
        let r = 11_u8;
        let (rect, mut resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click_and_drag());

        let min = *range.start();
        let max = *range.end();
        let span = (max - min).max(f32::EPSILON);
        let pad_x = 12.0_f32;
        let usable_w = (rect.width() - pad_x).max(1.0);

        if resp.dragged() || resp.clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let t = ((pos.x - (rect.left() + pad_x * 0.5)) / usable_w).clamp(0.0, 1.0);
                let next = (min + t * span).clamp(min, max);
                if (next - *value).abs() > 0.0005 {
                    *value = next;
                    resp.mark_changed();
                }
            }
        }

        let frac = ((*value - min) / span).clamp(0.0, 1.0);
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(r), p.bg_inset);
        if resp.hovered() || resp.dragged() {
            painter.rect_stroke(
                rect,
                CornerRadius::same(r),
                Stroke::new(1.2_f32, blend_color(p.border_control, accent, 0.55)),
                StrokeKind::Inside,
            );
        }

        let fill_w = if frac > 0.001 {
            (h + (w - h) * frac).clamp(h, w)
        } else {
            0.0
        };
        if fill_w > 0.0 {
            let active_rect = Rect::from_min_size(rect.min, Vec2::new(fill_w, h));
            painter.rect_filled(active_rect, CornerRadius::same(r), accent);
            let bar_x = (rect.left() + fill_w - 8.5).max(rect.left() + 8.0);
            painter.rect_filled(
                Rect::from_center_size(Pos2::new(bar_x, rect.center().y), Vec2::new(2.8, 9.5)),
                CornerRadius::same(2),
                Color32::from_rgba_unmultiplied(255, 255, 255, 235),
            );
        } else {
            painter.circle_filled(Pos2::new(rect.left() + 11.0, rect.center().y), 2.8, p.border_control);
        }

        miuix_readout_pill(ui, p, readout, readout_w);
        out_resp = Some(resp);
    });
    match out_resp {
        Some(r) => r,
        None => ui.allocate_response(Vec2::ZERO, Sense::hover()),
    }
}

/// MIUIX 胶囊进度条（标签位于条上方，确保浅/深双色下文字均达 WCAG AA）
pub fn miuix_progress_bar(
    ui: &mut egui::Ui,
    p: &MiuixPalette,
    ratio: f32,
    color: Color32,
    height: f32,
    label_left: Option<&str>,
    label_right: Option<&str>,
) {
    if label_left.is_some() || label_right.is_some() {
        ui.horizontal(|ui| {
            if let Some(left) = label_left {
                ui.label(
                    RichText::new(left)
                        .font(regular_font(11.0))
                        .color(p.text_secondary),
                );
            }
            if let Some(right) = label_right {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(right)
                            .font(mono_font(10.5))
                            .color(p.text_secondary),
                    );
                });
            }
        });
    }
    let clamped = ratio.clamp(0.0, 1.0);
    let bar_h = height.max(6.0);
    let radius = (bar_h * 0.5).round().clamp(3.0, 12.0) as u8;
    let desired = Vec2::new(ui.available_width().max(40.0), bar_h);
    let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(radius), p.bg_inset);
    if clamped > 0.005 {
        let fill_w = (rect.width() * clamped).max(bar_h.min(rect.width()));
        let fill = Rect::from_min_size(rect.min, Vec2::new(fill_w, rect.height()));
        painter.rect_filled(fill, CornerRadius::same(radius), color);
    }
}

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

    // Corner HUD bracket accents
    let arm = inner.width() * 0.28;
    painter.line_segment([inner.left_top(), Pos2::new(inner.left() + arm, inner.top())], stroke_blue);
    painter.line_segment([inner.left_top(), Pos2::new(inner.left(), inner.top() + arm)], stroke_blue);
    painter.line_segment([inner.right_bottom(), Pos2::new(inner.right() - arm, inner.bottom())], stroke_green);
    painter.line_segment([inner.right_bottom(), Pos2::new(inner.right(), inner.bottom() - arm)], stroke_green);

    // Frame-rate heartbeat pulse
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
    let stroke_col =
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), (135.0 * alpha).round() as u8);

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
