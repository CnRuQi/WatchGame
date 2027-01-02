use eframe::egui::{
    self, Align2, Color32, CornerRadius, LayerId, Order, Pos2, Rect, Sense, Stroke, StrokeKind, Ui,
    Vec2,
};
use wg_core::model::{DiagPoint, FrameTimeHistogram};

use super::theme::{
    bold_font, histogram_bucket_colors, mono_font, regular_font, MiuixPalette, RADIUS_INNER,
    RADIUS_SMALL,
};

const FRAMETIME_CAP_MS: f32 = 50.0;

#[derive(Debug, Clone, Copy)]
pub struct SparklineMeta<'a> {
    pub label: &'a str,
    pub unit: &'a str,
    pub decimals: usize,
    pub sample_interval_ms: u64,
}

fn draw_dashed_hline(painter: &egui::Painter, rect: Rect, y: f32, color: Color32) {
    let mut x = rect.left();
    let step = 6.0;
    let gap = 4.0;
    let stroke = Stroke::new(1.0_f32, color);
    while x < rect.right() {
        let x2 = (x + step).min(rect.right());
        painter.line_segment([Pos2::new(x, y), Pos2::new(x2, y)], stroke);
        x += step + gap;
    }
}

fn draw_chart_backdrop(painter: &egui::Painter, rect: Rect, p: &MiuixPalette) {
    painter.rect_filled(rect, CornerRadius::same(RADIUS_INNER), p.bg_inset);
    painter.rect_stroke(
        rect,
        CornerRadius::same(RADIUS_INNER),
        Stroke::new(1.0_f32, p.border_hairline),
        StrokeKind::Inside,
    );
}

fn compute_tooltip_rect(
    anchor_x: f32,
    anchor_y: f32,
    chart_rect: Rect,
    screen: Rect,
    box_w: f32,
    box_h: f32,
) -> Rect {
    let screen_left = if screen.left().is_finite() { screen.left() } else { 0.0 };
    let screen_top = if screen.top().is_finite() { screen.top() } else { 0.0 };
    let screen_right = if screen.right().is_finite() && screen.right() >= screen_left {
        screen.right()
    } else {
        screen_left + 1.0
    };
    let screen_bottom = if screen.bottom().is_finite() && screen.bottom() >= screen_top {
        screen.bottom()
    } else {
        screen_top + 1.0
    };

    let safe_w = if box_w.is_finite() { box_w.max(0.0) } else { 124.0 };
    let safe_h = if box_h.is_finite() { box_h.max(0.0) } else { 24.0 };
    let safe_x = if anchor_x.is_finite() { anchor_x } else { screen_left + 8.0 };
    let safe_y = if anchor_y.is_finite() { anchor_y } else { screen_top + 8.0 };

    let pad = 8.0_f32;
    let max_bx = (screen_right - safe_w - pad).max(screen_left + pad);
    let raw_bx = if safe_x + 12.0 + safe_w > screen_right - pad {
        (safe_x - 12.0 - safe_w).max(screen_left + pad)
    } else {
        safe_x + 12.0
    };
    let bx = raw_bx.clamp(screen_left + pad, max_bx);

    let chart_top = if chart_rect.top().is_finite() { chart_rect.top() } else { safe_y };
    let chart_bottom = if chart_rect.bottom().is_finite() && chart_rect.bottom() >= chart_top {
        chart_rect.bottom()
    } else {
        chart_top
    };

    let min_y = chart_top - 4.0;
    let max_y = chart_bottom - safe_h;
    let preferred_y = if min_y.is_finite() && max_y.is_finite() && max_y >= min_y {
        safe_y.clamp(min_y, max_y)
    } else {
        let above_y = chart_top - safe_h - 6.0;
        if above_y >= screen_top + pad {
            above_y
        } else {
            chart_bottom + 6.0
        }
    };

    let max_by = (screen_bottom - safe_h - pad).max(screen_top + pad);
    let by = preferred_y.clamp(screen_top + pad, max_by);

    Rect::from_min_size(Pos2::new(bx, by), Vec2::new(safe_w, safe_h))
}

/// Shared unclipped floating tooltip rendered onto `Order::Tooltip` with auto left/right flip.
pub fn paint_chart_tooltip(
    ui: &Ui,
    p: &MiuixPalette,
    anchor_x: f32,
    anchor_y: f32,
    chart_rect: Rect,
    title: &str,
    rows: &[(Color32, &str, String)],
) {
    let layer = LayerId::new(Order::Tooltip, egui::Id::new("wg_chart_tooltip_layer"));
    let painter = ui.ctx().layer_painter(layer);

    let title_g = painter.layout_no_wrap(title.to_string(), mono_font(10.5), p.text_secondary);
    let mut content_w = title_g.size().x + 20.0;
    let mut row_galleys = Vec::with_capacity(rows.len());
    for (col, label, val) in rows {
        let lg = painter.layout_no_wrap((*label).to_string(), regular_font(10.5), p.text_secondary);
        let vg = painter.layout_no_wrap(val.clone(), mono_font(11.0), p.text_primary);
        let need = 22.0 + lg.size().x + 12.0 + vg.size().x + 12.0;
        if need > content_w {
            content_w = need;
        }
        row_galleys.push((*col, lg, vg));
    }
    let box_w = if content_w.is_finite() {
        content_w.clamp(124.0, 290.0)
    } else {
        124.0
    };
    let line_h = 17.0_f32;
    let box_h = 24.0 + line_h * rows.len() as f32 + 6.0;

    let screen = ui.ctx().screen_rect();
    let tip = compute_tooltip_rect(anchor_x, anchor_y, chart_rect, screen, box_w, box_h);

    painter.add(p.popup_shadow.as_shape(tip, CornerRadius::same(RADIUS_SMALL)));
    painter.rect_filled(tip, CornerRadius::same(RADIUS_SMALL), p.bg_surface);
    painter.rect_stroke(
        tip,
        CornerRadius::same(RADIUS_SMALL),
        Stroke::new(1.0_f32, p.border_control),
        StrokeKind::Inside,
    );
    painter.galley(
        Pos2::new(tip.left() + 10.0, tip.top() + 6.0),
        title_g,
        p.text_secondary,
    );
    for (i, (col, lg, vg)) in row_galleys.into_iter().enumerate() {
        let cy = tip.top() + 24.0 + (i as f32 + 0.5) * line_h;
        painter.circle_filled(Pos2::new(tip.left() + 13.0, cy), 3.0, col);
        painter.galley(
            Pos2::new(tip.left() + 21.0, cy - lg.size().y * 0.5),
            lg,
            p.text_secondary,
        );
        let vw = vg.size().x;
        painter.galley(
            Pos2::new(tip.right() - 10.0 - vw, cy - vg.size().y * 0.5),
            vg,
            p.text_primary,
        );
    }
}

/// 无轴无网格迷你趋势线（支持悬停十字准星、精确 Tooltip 与冷启动预热提示）。
pub fn draw_sparkline(
    ui: &mut Ui,
    p: &MiuixPalette,
    data: &[f32],
    color: Color32,
    max_val: f32,
    height: f32,
    meta: Option<SparklineMeta<'_>>,
) {
    let desired = egui::vec2(ui.available_width().max(48.0), height.max(20.0));
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::hover());
    let painter = ui.painter_at(rect);

    let bg = if p.is_dark {
        p.bg_inset
    } else {
        Color32::from_rgba_unmultiplied(15, 23, 42, 8)
    };
    painter.rect_filled(rect, CornerRadius::same(8), bg);

    if data.is_empty() {
        painter.text(
            Pos2::new(rect.left() + 8.0, rect.center().y),
            Align2::LEFT_CENTER,
            "采样预热中…",
            regular_font(9.5),
            p.text_tertiary,
        );
        return;
    }

    let plot = rect.shrink2(egui::vec2(2.0, 4.0));
    let ceiling = if max_val.is_finite() && max_val > 0.0 {
        max_val
    } else {
        data.iter()
            .copied()
            .filter(|v| v.is_finite())
            .fold(1.0_f32, f32::max)
            .max(1.0)
    };

    let n = data.len();
    let y_of = |raw: f32| -> f32 {
        let v = if raw.is_finite() { raw.max(0.0) } else { 0.0 };
        plot.bottom() - (v / ceiling).clamp(0.0, 1.0) * plot.height()
    };
    let pts: Vec<Pos2> = if n == 1 {
        let y = y_of(data[0]);
        vec![Pos2::new(plot.left(), y), Pos2::new(plot.right(), y)]
    } else {
        data.iter()
            .enumerate()
            .map(|(i, &raw)| {
                let x = plot.left() + (i as f32 / (n - 1) as f32) * plot.width();
                Pos2::new(x, y_of(raw))
            })
            .collect()
    };

    let fill_col = Color32::from_rgba_unmultiplied(
        color.r(),
        color.g(),
        color.b(),
        if p.is_dark { 42 } else { 30 },
    );
    for pair in pts.windows(2) {
        let poly = vec![
            pair[0],
            pair[1],
            Pos2::new(pair[1].x, rect.bottom() - 1.0),
            Pos2::new(pair[0].x, rect.bottom() - 1.0),
        ];
        painter.add(egui::Shape::convex_polygon(poly, fill_col, Stroke::NONE));
    }
    painter.add(egui::Shape::line(pts.clone(), Stroke::new(1.8_f32, color)));

    // Cold-start polish: hint + end dot when fewer than 3 samples have arrived.
    if n < 3 {
        if let Some(last_pt) = pts.last() {
            painter.circle_filled(*last_pt, 2.5, color);
        }
        if height >= 36.0 {
            painter.text(
                Pos2::new(rect.left() + 8.0, rect.bottom() - 5.0),
                Align2::LEFT_BOTTOM,
                "采样预热中…",
                regular_font(9.5),
                p.text_tertiary,
            );
        }
    }

    if let (Some(hp), Some(m)) = (resp.hover_pos(), meta) {
        if rect.contains(hp) && !data.is_empty() {
            let frac = ((hp.x - plot.left()) / plot.width().max(1.0)).clamp(0.0, 1.0);
            let idx = if n == 1 {
                0
            } else {
                ((n - 1) as f32 * frac).round() as usize
            };
            let cx = if n == 1 { plot.right() } else { pts[idx].x };
            let cy = y_of(data[idx]);
            painter.line_segment(
                [Pos2::new(cx, plot.top()), Pos2::new(cx, rect.bottom())],
                Stroke::new(1.0_f32, p.border_control),
            );
            painter.circle_filled(Pos2::new(cx, cy), 4.0, p.bg_surface);
            painter.circle_filled(Pos2::new(cx, cy), 2.5, color);
            let secs_ago = ((n.saturating_sub(1).saturating_sub(idx)) as u64 * m.sample_interval_ms) as f32 / 1000.0;
            let title = if secs_ago < 0.2 {
                "当前".to_string()
            } else {
                format!("-{secs_ago:.0}s")
            };
            let dec = m.decimals;
            let val_txt = format!("{:.dec$} {}", data[idx].max(0.0), m.unit);
            paint_chart_tooltip(ui, p, cx, rect.top(), rect, &title, &[(color, m.label, val_txt)]);
        }
    }
}

pub fn draw_frametime_chart(ui: &mut Ui, p: &MiuixPalette, history: &[f32], height: f32) {
    let desired = egui::vec2(ui.available_width().max(120.0), height);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::hover());
    let painter = ui.painter_at(rect);

    draw_chart_backdrop(&painter, rect, p);

    let plot = rect.shrink2(egui::vec2(10.0, 12.0));
    let plot_w = plot.width() - 48.0;
    let plot_rect = Rect::from_min_max(
        plot.min,
        Pos2::new(plot.left() + plot_w.max(20.0), plot.bottom()),
    );

    let y_of = |ms: f32| -> f32 {
        let frac = (ms / FRAMETIME_CAP_MS).clamp(0.0, 1.0);
        plot_rect.bottom() - frac * plot_rect.height()
    };

    let ok_line = Color32::from_rgba_unmultiplied(
        p.status_ok_text.r(),
        p.status_ok_text.g(),
        p.status_ok_text.b(),
        if p.is_dark { 150 } else { 130 },
    );
    let warn_line = Color32::from_rgba_unmultiplied(
        p.status_warn_text.r(),
        p.status_warn_text.g(),
        p.status_warn_text.b(),
        if p.is_dark { 150 } else { 130 },
    );
    for (ms, label, col, label_col) in [
        (16.67_f32, "16.7ms", ok_line, p.status_ok_text),
        (33.33_f32, "33.3ms", warn_line, p.status_warn_text),
    ] {
        let y = y_of(ms);
        draw_dashed_hline(&painter, plot_rect, y, col);
        painter.text(
            Pos2::new(plot_rect.right() + 6.0, y),
            Align2::LEFT_CENTER,
            label,
            mono_font(9.5),
            label_col,
        );
    }
    painter.text(Pos2::new(plot_rect.right() + 6.0, plot_rect.top()), Align2::LEFT_TOP, "50ms", mono_font(9.5), p.text_tertiary);
    painter.text(Pos2::new(plot_rect.right() + 6.0, plot_rect.bottom()), Align2::LEFT_BOTTOM, "0ms", mono_font(9.5), p.text_tertiary);

    if history.len() < 2 {
        painter.text(plot_rect.center(), Align2::CENTER_CENTER, "等待帧时间采样...", regular_font(12.0), p.text_tertiary);
        return;
    }

    let n = history.len();
    let pts: Vec<Pos2> = history
        .iter()
        .enumerate()
        .map(|(i, &ms)| {
            Pos2::new(
                plot_rect.left() + (i as f32 / (n - 1) as f32) * plot_rect.width(),
                y_of(ms),
            )
        })
        .collect();

    let line_col = p.primary_accent;
    let fill_col = Color32::from_rgba_unmultiplied(
        line_col.r(),
        line_col.g(),
        line_col.b(),
        if p.is_dark { 36 } else { 28 },
    );
    for pair in pts.windows(2) {
        let poly = vec![
            pair[0],
            pair[1],
            Pos2::new(pair[1].x, plot_rect.bottom()),
            Pos2::new(pair[0].x, plot_rect.bottom()),
        ];
        painter.add(egui::Shape::convex_polygon(poly, fill_col, Stroke::NONE));
    }
    painter.add(egui::Shape::line(pts.clone(), Stroke::new(2.0_f32, line_col)));

    let peak = history.iter().copied().fold(0.0_f32, f32::max);
    let last = history.last().copied().unwrap_or(0.0);
    painter.text(
        Pos2::new(plot_rect.left() + 4.0, plot_rect.top()),
        Align2::LEFT_TOP,
        format!("当前 {last:.1}ms  峰值 {peak:.1}ms  (封顶 50ms)"),
        mono_font(10.0),
        p.text_secondary,
    );

    if let Some(hp) = resp.hover_pos() {
        if plot_rect.contains(hp) {
            let frac = ((hp.x - plot_rect.left()) / plot_rect.width()).clamp(0.0, 1.0);
            let idx = ((n - 1) as f32 * frac).round() as usize;
            let ms = history[idx].max(0.01);
            let pt = pts[idx];
            let (tag, tag_col) = if ms > 33.34 {
                ("卡顿", p.status_danger_text)
            } else if ms >= 16.67 {
                ("偏高", p.status_warn_text)
            } else {
                ("流畅", p.status_ok_text)
            };
            painter.line_segment(
                [Pos2::new(pt.x, plot_rect.top()), Pos2::new(pt.x, plot_rect.bottom())],
                Stroke::new(1.0_f32, p.border_control),
            );
            painter.circle_filled(pt, 4.5, p.bg_surface);
            painter.circle_filled(pt, 3.0, tag_col);
            let eq_fps = (1000.0 / ms).min(999.0);
            paint_chart_tooltip(
                ui,
                p,
                pt.x,
                plot_rect.top(),
                plot_rect,
                &format!("帧 #{idx} · {tag}"),
                &[
                    (tag_col, "帧时间", format!("{ms:.2} ms")),
                    (p.primary_accent, "等效帧率", format!("≈{eq_fps:.0} FPS")),
                ],
            );
        }
    }
}

pub fn draw_core_bars(
    ui: &mut Ui,
    p: &MiuixPalette,
    usages: &[f32],
    is_p_core: &[bool],
    clocks_mhz: &[f32],
    height: f32,
) {
    let desired = egui::vec2(ui.available_width().max(120.0), height);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::hover());
    let painter = ui.painter_at(rect);

    draw_chart_backdrop(&painter, rect, p);

    if usages.is_empty() {
        painter.text(rect.center(), Align2::CENTER_CENTER, "暂无逻辑核数据", regular_font(11.5), p.text_tertiary);
        return;
    }

    let plot = rect.shrink2(egui::vec2(10.0, 12.0));
    let n = usages.len();
    let slot_w = plot.width() / n as f32;
    let gap = (slot_w * 0.22).clamp(2.0, 6.0);
    let bar_w = (slot_w - gap).max(2.5);
    let hover_pos = resp.hover_pos();
    let mut hovered: Option<(usize, bool, f32, f32, Rect)> = None;

    let track_col = if p.is_dark {
        Color32::from_rgb(0x20, 0x24, 0x2D)
    } else {
        Color32::from_rgb(0xDE, 0xE3, 0xEC)
    };

    for (i, &pct) in usages.iter().enumerate() {
        let is_p = is_p_core.get(i).copied().unwrap_or(true);
        let clk = clocks_mhz.get(i).copied().unwrap_or(0.0);
        let clamped = pct.clamp(0.0, 100.0);
        let x = plot.left() + i as f32 * slot_w + gap * 0.5;
        let bg_bar = Rect::from_min_max(
            Pos2::new(x, plot.top()),
            Pos2::new(x + bar_w, plot.bottom() - 14.0),
        );
        let br = (bar_w * 0.35).round().clamp(2.0, 5.0) as u8;
        painter.rect_filled(bg_bar, CornerRadius::same(br), track_col);

        let filled_h = bg_bar.height() * (clamped / 100.0);
        let bar_color = if is_p { p.p_core_accent } else { p.e_core_accent };
        if filled_h > 0.5 {
            let fg_bar = Rect::from_min_max(
                Pos2::new(x, bg_bar.bottom() - filled_h.max(2.0)),
                bg_bar.max,
            );
            painter.rect_filled(fg_bar, CornerRadius::same(br), bar_color);
        }

        if let Some(hp) = hover_pos {
            if hp.x >= x - gap * 0.5 && hp.x <= x + bar_w + gap * 0.5 && rect.contains(hp) {
                hovered = Some((i, is_p, clamped, clk, bg_bar));
                painter.rect_stroke(
                    bg_bar.expand(1.5),
                    CornerRadius::same(br),
                    Stroke::new(1.3_f32, p.primary_accent),
                    StrokeKind::Outside,
                );
            }
        }

        if n <= 24 || i % 2 == 0 {
            painter.text(
                Pos2::new(x + bar_w * 0.5, plot.bottom()),
                Align2::CENTER_BOTTOM,
                format!("{i}"),
                mono_font(8.5),
                if is_p { p.text_secondary } else { p.e_core_text },
            );
        }
    }

    if let Some((i, is_p, clamped, clk, bar_rect)) = hovered {
        let kind = if is_p { "P核" } else { "E核" };
        let col = if is_p { p.p_core_accent } else { p.e_core_accent };
        paint_chart_tooltip(
            ui,
            p,
            bar_rect.center().x,
            bar_rect.top(),
            rect,
            &format!("逻辑核 #{i} ({kind})"),
            &[
                (col, "占用率", format!("{clamped:.1}%")),
                (p.text_secondary, "频率", format!("{:.2} GHz", clk / 1000.0)),
            ],
        );
    }
}

pub fn draw_handle_chart(
    ui: &mut Ui,
    p: &MiuixPalette,
    history: &[DiagPoint],
    baseline: u32,
    height: f32,
) {
    let desired = egui::vec2(ui.available_width().max(160.0), height);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::hover());
    let painter = ui.painter_at(rect);

    draw_chart_backdrop(&painter, rect, p);

    if history.is_empty() {
        painter.text(rect.center(), Align2::CENTER_CENTER, "等待自检句柄采样...", regular_font(11.5), p.text_tertiary);
        return;
    }

    let min_v = history
        .iter()
        .map(|pt| pt.handle_count)
        .chain(std::iter::once(baseline))
        .filter(|&v| v > 0)
        .min()
        .unwrap_or(0);
    let max_v = history
        .iter()
        .map(|pt| pt.handle_count)
        .chain(std::iter::once(baseline))
        .max()
        .unwrap_or(100);
    let pad = ((max_v - min_v) as f32 * 0.25).max(10.0);
    let lo = (min_v as f32 - pad).max(0.0);
    let hi = max_v as f32 + pad;
    let span = (hi - lo).max(1.0);

    let plot = rect.shrink2(egui::vec2(12.0, 22.0));
    let y_of = |v: f32| -> f32 { plot.bottom() - ((v - lo) / span).clamp(0.0, 1.0) * plot.height() };

    for frac in [0.0_f32, 0.5, 1.0] {
        let y = plot.bottom() - frac * plot.height();
        painter.line_segment(
            [Pos2::new(plot.left(), y), Pos2::new(plot.right(), y)],
            Stroke::new(1.0_f32, p.chart_grid),
        );
    }

    if baseline > 0 {
        let by = y_of(baseline as f32);
        let dash_col = Color32::from_rgba_unmultiplied(
            p.status_ok_text.r(),
            p.status_ok_text.g(),
            p.status_ok_text.b(),
            160,
        );
        draw_dashed_hline(&painter, plot, by, dash_col);
        painter.text(
            Pos2::new(plot.right() - 2.0, by - 3.0),
            Align2::RIGHT_BOTTOM,
            format!("基线 {baseline}"),
            mono_font(9.5),
            p.status_ok_text,
        );
    }

    let n = history.len();
    let line_col = p.primary_accent;
    let pts: Vec<Pos2> = if n >= 2 {
        history
            .iter()
            .enumerate()
            .map(|(i, pt)| {
                let x = plot.left() + (i as f32 / (n - 1) as f32) * plot.width();
                Pos2::new(x, y_of(pt.handle_count as f32))
            })
            .collect()
    } else {
        vec![Pos2::new(plot.center().x, y_of(history[0].handle_count as f32))]
    };

    if n >= 2 {
        let fill_col = Color32::from_rgba_unmultiplied(
            line_col.r(),
            line_col.g(),
            line_col.b(),
            if p.is_dark { 28 } else { 22 },
        );
        for pair in pts.windows(2) {
            let poly = vec![
                pair[0],
                pair[1],
                Pos2::new(pair[1].x, plot.bottom()),
                Pos2::new(pair[0].x, plot.bottom()),
            ];
            painter.add(egui::Shape::convex_polygon(poly, fill_col, Stroke::NONE));
        }
        painter.add(egui::Shape::line(pts.clone(), Stroke::new(2.0_f32, line_col)));
    } else {
        painter.circle_filled(pts[0], 3.5, line_col);
    }

    painter.text(
        Pos2::new(plot.left() + 2.0, rect.top() + 5.0),
        Align2::LEFT_TOP,
        format!("区间 {:.0} ~ {:.0} (点位 {n})", lo, hi),
        mono_font(9.5),
        p.text_secondary,
    );

    if let Some(hp) = resp.hover_pos() {
        if plot.contains(hp) && !pts.is_empty() {
            let frac = ((hp.x - plot.left()) / plot.width().max(1.0)).clamp(0.0, 1.0);
            let idx = if n == 1 {
                0
            } else {
                ((n - 1) as f32 * frac).round() as usize
            };
            let pt = pts[idx];
            let hc = history[idx].handle_count;
            let delta = hc as i64 - baseline as i64;
            painter.line_segment(
                [Pos2::new(pt.x, plot.top()), Pos2::new(pt.x, plot.bottom())],
                Stroke::new(1.0_f32, p.border_control),
            );
            painter.circle_filled(pt, 4.5, p.bg_surface);
            painter.circle_filled(pt, 3.0, line_col);
            paint_chart_tooltip(
                ui,
                p,
                pt.x,
                plot.top(),
                plot,
                &format!("点位 #{idx}"),
                &[(line_col, "句柄数", format!("{hc} (Δ {delta:+})"))],
            );
        }
    }
}

/// Reusable 4-bucket frame-time distribution histogram (`<8.3 / 8.3–16.7 / 16.7–33.3 / >33.3 ms`).
/// When `compare_b` is supplied, renders A/B dual percentages per bucket card.
pub fn draw_frametime_histogram(
    ui: &mut Ui,
    p: &MiuixPalette,
    hist: &FrameTimeHistogram,
    compare_b: Option<&FrameTimeHistogram>,
) {
    const BUCKETS: [(&str, &str); 4] = [
        ("< 8.3 ms", "> 120 FPS"),
        ("8.3–16.7 ms", "60–120 FPS"),
        ("16.7–33.3 ms", "30–60 FPS"),
        ("> 33.3 ms", "< 30 FPS"),
    ];
    let total = hist.total();
    if total == 0 && compare_b.is_none_or(|b| b.total() == 0) {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width().max(120.0), 48.0), Sense::hover());
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            "暂无有效帧时间分布数据",
            regular_font(11.5),
            p.text_tertiary,
        );
        return;
    }

    let pcts_a = hist.bucket_pcts();
    let counts_a = [
        hist.under_8_3_ms,
        hist.ms_8_3_to_16_7,
        hist.ms_16_7_to_33_3,
        hist.over_33_3_ms,
    ];
    let pcts_b = compare_b.map(FrameTimeHistogram::bucket_pcts);
    let counts_b = compare_b.map(|b| {
        [
            b.under_8_3_ms,
            b.ms_8_3_to_16_7,
            b.ms_16_7_to_33_3,
            b.over_33_3_ms,
        ]
    });

    // 100% stacked summary bar (Session A).
    let bar_w = ui.available_width().max(120.0);
    let (bar_rect, bar_resp) = ui.allocate_exact_size(Vec2::new(bar_w, 12.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(bar_rect, CornerRadius::same(6), p.bg_inset);
    let mut x = bar_rect.left();
    for (i, &pct) in pcts_a.iter().enumerate() {
        let seg_w = bar_rect.width() * (pct / 100.0).clamp(0.0, 1.0);
        if seg_w > 0.5 {
            let (bar_col, _, _) = histogram_bucket_colors(p, i);
            let seg = Rect::from_min_max(
                Pos2::new(x, bar_rect.top()),
                Pos2::new((x + seg_w).min(bar_rect.right()), bar_rect.bottom()),
            );
            painter.rect_filled(seg, CornerRadius::same(if i == 0 || i == 3 { 4 } else { 0 }), bar_col);
            x += seg_w;
        }
    }
    if let Some(hp) = bar_resp.hover_pos() {
        if bar_rect.contains(hp) {
            let rel = ((hp.x - bar_rect.left()) / bar_rect.width().max(1.0) * 100.0).clamp(0.0, 100.0);
            let mut acc = 0.0_f32;
            let mut hit = 3usize;
            for (i, &pct) in pcts_a.iter().enumerate() {
                acc += pct;
                if rel <= acc {
                    hit = i;
                    break;
                }
            }
            let (bar_col, _, _) = histogram_bucket_colors(p, hit);
            paint_chart_tooltip(
                ui,
                p,
                hp.x,
                bar_rect.top(),
                bar_rect,
                &format!("{} ({})", BUCKETS[hit].0, BUCKETS[hit].1),
                &[(bar_col, "占比", format!("{:.1}% · {} 帧", pcts_a[hit], counts_a[hit]))],
            );
        }
    }

    ui.add_space(8.0);
    let gap = 8.0_f32;
    let card_w = ((ui.available_width() - gap * 3.0) / 4.0).max(76.0);
    let card_h = if compare_b.is_some() { 76.0 } else { 62.0 };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        for i in 0..4 {
            let (bar_col, txt_col, soft_bg) = histogram_bucket_colors(p, i);
            let (crect, cresp) = ui.allocate_exact_size(Vec2::new(card_w, card_h), Sense::hover());
            let pt = ui.painter();
            pt.rect_filled(crect, CornerRadius::same(RADIUS_SMALL), soft_bg);
            if cresp.hovered() {
                pt.rect_stroke(
                    crect,
                    CornerRadius::same(RADIUS_SMALL),
                    Stroke::new(1.2_f32, bar_col),
                    StrokeKind::Inside,
                );
            }
            pt.rect_filled(
                Rect::from_min_size(crect.min, Vec2::new(crect.width(), 3.0)),
                CornerRadius::same(2),
                bar_col,
            );
            pt.text(
                Pos2::new(crect.left() + 8.0, crect.top() + 14.0),
                Align2::LEFT_CENTER,
                BUCKETS[i].0,
                bold_font(10.5),
                txt_col,
            );
            pt.text(
                Pos2::new(crect.left() + 8.0, crect.top() + 34.0),
                Align2::LEFT_CENTER,
                format!("{:.1}%", pcts_a[i]),
                mono_font(15.0),
                txt_col,
            );
            if let (Some(pb), Some(cb)) = (pcts_b, counts_b) {
                pt.text(
                    Pos2::new(crect.left() + 8.0, crect.bottom() - 22.0),
                    Align2::LEFT_CENTER,
                    format!("A {} 帧", counts_a[i]),
                    mono_font(9.5),
                    txt_col,
                );
                pt.text(
                    Pos2::new(crect.left() + 8.0, crect.bottom() - 10.0),
                    Align2::LEFT_CENTER,
                    format!("B {:.1}% ({} 帧)", pb[i], cb[i]),
                    mono_font(9.5),
                    p.compare_b_accent,
                );
            } else {
                pt.text(
                    Pos2::new(crect.left() + 8.0, crect.bottom() - 10.0),
                    Align2::LEFT_CENTER,
                    format!("{} · {} 帧", BUCKETS[i].1, counts_a[i]),
                    regular_font(9.5),
                    txt_col,
                );
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_inside_screen(tip: Rect, screen: Rect, box_w: f32, box_h: f32) {
        assert!(tip.min.x.is_finite() && tip.min.y.is_finite());
        assert!(tip.max.x.is_finite() && tip.max.y.is_finite());
        assert!((tip.width() - box_w).abs() < 0.01);
        assert!((tip.height() - box_h).abs() < 0.01);
        assert!(tip.left() >= screen.left() + 8.0 - 0.01);
        assert!(tip.top() >= screen.top() + 8.0 - 0.01);
        if box_w <= screen.width() - 16.0 {
            assert!(tip.right() <= screen.right() - 8.0 + 0.01);
        }
        if box_h <= screen.height() - 16.0 {
            assert!(tip.bottom() <= screen.bottom() - 8.0 + 0.01);
        }
    }

    #[test]
    fn tooltip_placement_never_panics_on_short_sparkline_or_nan() {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0));

        // Exact user log repro: chart_rect.top() = 514.875, height = 30.0, box_h = 65.0
        // Previously panicked with min = 510.875 > max = 479.875.
        let repro = Rect::from_min_size(Pos2::new(120.0, 514.875), Vec2::new(260.0, 30.0));
        let tip = compute_tooltip_rect(220.0, 514.875, repro, screen, 160.0, 65.0);
        assert_inside_screen(tip, screen, 160.0, 65.0);
        assert!((tip.bottom() - (repro.top() - 6.0)).abs() < 0.01);

        // Zero-height chart.
        let zero_h = Rect::from_min_size(Pos2::new(100.0, 300.0), Vec2::new(200.0, 0.0));
        let tip_zero = compute_tooltip_rect(150.0, 300.0, zero_h, screen, 140.0, 65.0);
        assert_inside_screen(tip_zero, screen, 140.0, 65.0);

        // Near top edge: flips below chart instead of clipping off the top.
        let near_top = Rect::from_min_size(Pos2::new(100.0, 18.0), Vec2::new(200.0, 30.0));
        let tip_top = compute_tooltip_rect(150.0, 18.0, near_top, screen, 140.0, 65.0);
        assert_inside_screen(tip_top, screen, 140.0, 65.0);
        assert!((tip_top.top() - (near_top.bottom() + 6.0)).abs() < 0.01);

        // Near bottom edge: stays above chart and inside screen bottom.
        let near_bottom = Rect::from_min_size(Pos2::new(100.0, 686.0), Vec2::new(200.0, 30.0));
        let tip_bot = compute_tooltip_rect(150.0, 686.0, near_bottom, screen, 140.0, 65.0);
        assert_inside_screen(tip_bot, screen, 140.0, 65.0);
        assert!(tip_bot.bottom() <= near_bottom.top() - 5.9);

        // Near right edge: flips to the left side of the anchor.
        let near_right = Rect::from_min_size(Pos2::new(1000.0, 400.0), Vec2::new(260.0, 30.0));
        let tip_right = compute_tooltip_rect(1240.0, 400.0, near_right, screen, 180.0, 65.0);
        assert_inside_screen(tip_right, screen, 180.0, 65.0);
        assert!(tip_right.right() <= 1240.0);

        // NaN / infinite inputs never panic and remain finite inside screen bounds.
        let nan_rect = Rect::from_min_max(Pos2::new(f32::NAN, f32::NAN), Pos2::new(f32::NAN, f32::NAN));
        let tip_nan = compute_tooltip_rect(f32::NAN, f32::INFINITY, nan_rect, screen, f32::NAN, f32::NEG_INFINITY);
        assert!(tip_nan.min.x.is_finite() && tip_nan.min.y.is_finite());
        assert!(tip_nan.max.x.is_finite() && tip_nan.max.y.is_finite());
        assert!(tip_nan.left() >= screen.left() + 8.0 - 0.01);
        assert!(tip_nan.top() >= screen.top() + 8.0 - 0.01);

        // Tall chart preserves in-chart vertical clamping.
        let tall = Rect::from_min_size(Pos2::new(100.0, 120.0), Vec2::new(400.0, 220.0));
        let tip_tall = compute_tooltip_rect(250.0, 120.0, tall, screen, 150.0, 65.0);
        assert_inside_screen(tip_tall, screen, 150.0, 65.0);
        assert!((tip_tall.top() - 120.0).abs() < 0.01);
    }

    #[test]
    fn hovering_compact_30px_sparkline_does_not_panic() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0));
        let p = MiuixPalette::dark();
        let samples = [12.0_f32, 24.5, 31.0, 28.0, 42.0, 39.5];
        let meta = SparklineMeta {
            label: "CPU 占用",
            unit: "%",
            decimals: 1,
            sample_interval_ms: 1000,
        };
        let mut spark_rect = Rect::NOTHING;

        // First frame allocates sparkline rect at a realistic lower-page y position (~514.875).
        let raw1 = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let _ = ctx.run(raw1, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.add_space(506.0);
                let before = ui.cursor().min;
                draw_sparkline(ui, &p, &samples, p.primary_accent, 100.0, 30.0, Some(meta));
                spark_rect = Rect::from_min_size(before, Vec2::new(260.0, 30.0));
            });
        });

        // Second frame hovers directly over the 30px sparkline to trigger paint_chart_tooltip.
        let hover_pos = spark_rect.center();
        let raw2 = egui::RawInput {
            screen_rect: Some(screen),
            events: vec![egui::Event::PointerMoved(hover_pos)],
            ..Default::default()
        };
        let out = ctx.run(raw2, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.add_space(506.0);
                draw_sparkline(ui, &p, &samples, p.primary_accent, 100.0, 30.0, Some(meta));
            });
        });
        assert!(!out.shapes.is_empty());
    }
}
