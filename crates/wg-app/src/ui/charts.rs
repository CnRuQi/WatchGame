use eframe::egui::{self, Align2, Color32, CornerRadius, Pos2, Rect, Sense, Stroke, StrokeKind, Ui};
use wg_core::model::{DiagPoint, SessionSampleRow};

use super::theme::{mono_font, regular_font, MiuixPalette, RADIUS_INNER};

const FRAMETIME_CAP_MS: f32 = 50.0;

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

/// 无轴无网格迷你趋势线（对齐 nano-stat Sparkline 节奏），用于硬件总览卡 60 点实时走势。
pub fn draw_sparkline(
    ui: &mut Ui,
    p: &MiuixPalette,
    data: &[f32],
    color: Color32,
    max_val: f32,
    height: f32,
) {
    let desired = egui::vec2(ui.available_width().max(48.0), height.max(20.0));
    let (rect, _resp) = ui.allocate_exact_size(desired, Sense::hover());
    let painter = ui.painter_at(rect);

    let bg = if p.is_dark {
        p.bg_inset
    } else {
        Color32::from_rgba_unmultiplied(15, 23, 42, 8)
    };
    painter.rect_filled(rect, CornerRadius::same(8), bg);

    if data.is_empty() {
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
    let pts: Vec<Pos2> = if n == 1 {
        let v = data[0].max(0.0);
        let y = plot.bottom() - (v / ceiling).clamp(0.0, 1.0) * plot.height();
        vec![Pos2::new(plot.left(), y), Pos2::new(plot.right(), y)]
    } else {
        data.iter()
            .enumerate()
            .map(|(i, &raw)| {
                let v = if raw.is_finite() { raw.max(0.0) } else { 0.0 };
                let x = plot.left() + (i as f32 / (n - 1) as f32) * plot.width();
                let y = plot.bottom() - (v / ceiling).clamp(0.0, 1.0) * plot.height();
                Pos2::new(x, y)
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
    painter.add(egui::Shape::line(pts, Stroke::new(1.8_f32, color)));
}

pub fn draw_frametime_chart(ui: &mut Ui, p: &MiuixPalette, history: &[f32], height: f32) {
    let desired = egui::vec2(ui.available_width().max(120.0), height);
    let (rect, _resp) = ui.allocate_exact_size(desired, Sense::hover());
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
    painter.text(
        Pos2::new(plot_rect.right() + 6.0, plot_rect.top()),
        Align2::LEFT_TOP,
        "50ms",
        mono_font(9.5),
        p.text_tertiary,
    );
    painter.text(
        Pos2::new(plot_rect.right() + 6.0, plot_rect.bottom()),
        Align2::LEFT_BOTTOM,
        "0ms",
        mono_font(9.5),
        p.text_tertiary,
    );

    if history.len() < 2 {
        painter.text(
            plot_rect.center(),
            Align2::CENTER_CENTER,
            "等待帧时间采样...",
            regular_font(12.0),
            p.text_tertiary,
        );
        return;
    }

    let n = history.len();
    let mut pts = Vec::with_capacity(n);
    for (i, &ms) in history.iter().enumerate() {
        let x = plot_rect.left() + (i as f32 / (n - 1) as f32) * plot_rect.width();
        let y = y_of(ms);
        pts.push(Pos2::new(x, y));
    }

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
    painter.add(egui::Shape::line(pts, Stroke::new(2.0_f32, line_col)));

    let peak = history.iter().copied().fold(0.0_f32, f32::max);
    let last = history.last().copied().unwrap_or(0.0);
    painter.text(
        Pos2::new(plot_rect.left() + 4.0, plot_rect.top()),
        Align2::LEFT_TOP,
        format!("当前 {last:.1}ms  峰值 {peak:.1}ms  (封顶 50ms)"),
        mono_font(10.0),
        p.text_secondary,
    );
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
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "暂无逻辑核数据",
            regular_font(11.5),
            p.text_tertiary,
        );
        return;
    }

    let plot = rect.shrink2(egui::vec2(10.0, 12.0));
    let n = usages.len();
    let slot_w = plot.width() / n as f32;
    let gap = (slot_w * 0.22).clamp(2.0, 6.0);
    let bar_w = (slot_w - gap).max(2.5);
    let hover_pos = resp.hover_pos();
    let mut hovered_info: Option<String> = None;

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
        let bar_color = if is_p {
            p.p_core_accent
        } else {
            p.e_core_accent
        };
        if filled_h > 0.5 {
            let fg_bar = Rect::from_min_max(
                Pos2::new(x, bg_bar.bottom() - filled_h.max(2.0)),
                bg_bar.max,
            );
            painter.rect_filled(fg_bar, CornerRadius::same(br), bar_color);
        }

        if n <= 24 || i % 2 == 0 {
            painter.text(
                Pos2::new(x + bar_w * 0.5, plot.bottom()),
                Align2::CENTER_BOTTOM,
                format!("{i}"),
                mono_font(8.5),
                if is_p {
                    p.text_secondary
                } else {
                    p.e_core_text
                },
            );
        }

        if let Some(hp) = hover_pos {
            if hp.x >= x && hp.x <= x + bar_w && hp.y >= rect.top() && hp.y <= rect.bottom() {
                hovered_info = Some(format!(
                    "逻辑核 #{i} ({})  占用 {clamped:.1}%  频率 {clk:.0} MHz",
                    if is_p { "P核" } else { "E核" }
                ));
            }
        }
    }

    if let Some(tip) = hovered_info {
        resp.on_hover_text(tip);
    }
}

pub fn draw_session_multi_chart(
    ui: &mut Ui,
    p: &MiuixPalette,
    samples: &[SessionSampleRow],
    height: f32,
) {
    let desired = egui::vec2(ui.available_width().max(160.0), height);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::hover());
    let painter = ui.painter_at(rect);

    draw_chart_backdrop(&painter, rect, p);

    if samples.len() < 2 {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "样本数不足，无法绘制曲线",
            regular_font(12.0),
            p.text_tertiary,
        );
        return;
    }

    let plot = rect.shrink2(egui::vec2(14.0, 26.0));
    for frac in [0.0_f32, 0.25, 0.5, 0.75, 1.0] {
        let y = plot.bottom() - frac * plot.height();
        painter.line_segment(
            [Pos2::new(plot.left(), y), Pos2::new(plot.right(), y)],
            Stroke::new(1.0_f32, p.chart_grid),
        );
    }

    let max_fps = samples
        .iter()
        .map(|s| s.fps)
        .fold(60.0_f32, f32::max)
        .max(60.0)
        * 1.1;

    let stride = (samples.len() / 240).max(1);
    let step_indices: Vec<usize> = (0..samples.len()).step_by(stride).collect();
    let count = step_indices.len();

    let x_of = |pos: usize| -> f32 {
        if count <= 1 {
            plot.left()
        } else {
            plot.left() + (pos as f32 / (count - 1) as f32) * plot.width()
        }
    };

    let mut fps_pts = Vec::with_capacity(count);
    let mut cpu_pts = Vec::with_capacity(count);
    let mut gpu_pts = Vec::with_capacity(count);

    for (pos, &idx) in step_indices.iter().enumerate() {
        let s = &samples[idx];
        let x = x_of(pos);
        fps_pts.push(Pos2::new(
            x,
            plot.bottom() - (s.fps / max_fps).clamp(0.0, 1.0) * plot.height(),
        ));
        cpu_pts.push(Pos2::new(
            x,
            plot.bottom() - (s.cpu_usage_pct / 100.0).clamp(0.0, 1.0) * plot.height(),
        ));
        gpu_pts.push(Pos2::new(
            x,
            plot.bottom() - (s.gpu_usage_pct / 100.0).clamp(0.0, 1.0) * plot.height(),
        ));
    }

    let fps_col = p.status_ok_text;
    let cpu_col = p.primary_accent;
    let gpu_col = p.status_warn_text;

    painter.add(egui::Shape::line(cpu_pts, Stroke::new(1.6_f32, cpu_col)));
    painter.add(egui::Shape::line(gpu_pts, Stroke::new(1.6_f32, gpu_col)));
    painter.add(egui::Shape::line(fps_pts, Stroke::new(2.2_f32, fps_col)));

    // Clean legend dots (zero Unicode bullets/emojis).
    let ly = rect.top() + 12.0;
    let mut lx = plot.left();
    for (col, label) in [
        (fps_col, format!("FPS (0-{max_fps:.0})")),
        (cpu_col, "CPU% (0-100)".to_string()),
        (gpu_col, "GPU% (0-100)".to_string()),
    ] {
        painter.circle_filled(Pos2::new(lx + 4.0, ly), 3.5, col);
        let galley = painter.layout_no_wrap(label, regular_font(10.5), p.text_secondary);
        let w = galley.size().x;
        painter.galley(
            Pos2::new(lx + 11.0, ly - galley.size().y * 0.5),
            galley,
            p.text_secondary,
        );
        lx += w + 26.0;
    }

    if let Some(hp) = resp.hover_pos() {
        if plot.contains(hp) {
            let frac = ((hp.x - plot.left()) / plot.width()).clamp(0.0, 1.0);
            let idx = ((samples.len() - 1) as f32 * frac).round() as usize;
            let s = &samples[idx.min(samples.len() - 1)];
            let cursor_col = Color32::from_rgba_unmultiplied(
                p.text_tertiary.r(),
                p.text_tertiary.g(),
                p.text_tertiary.b(),
                150,
            );
            painter.line_segment(
                [Pos2::new(hp.x, plot.top()), Pos2::new(hp.x, plot.bottom())],
                Stroke::new(1.0_f32, cursor_col),
            );
            resp.on_hover_text(format!(
                "样本 #{idx}\nFPS: {:.1} (1% Low: {:.1})\nFrameTime: {:.2} ms\nCPU: {:.1}% | GPU: {:.1}%\nRAM: {:.0} MB | VRAM: {:.0} MB",
                s.fps, s.fps_1_low, s.frame_time_ms, s.cpu_usage_pct, s.gpu_usage_pct, s.ram_used_mb, s.vram_used_mb
            ));
        }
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
    let (rect, _resp) = ui.allocate_exact_size(desired, Sense::hover());
    let painter = ui.painter_at(rect);

    draw_chart_backdrop(&painter, rect, p);

    if history.is_empty() {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "等待自检句柄采样...",
            regular_font(11.5),
            p.text_tertiary,
        );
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
    if n >= 2 {
        let pts: Vec<Pos2> = history
            .iter()
            .enumerate()
            .map(|(i, pt)| {
                let x = plot.left() + (i as f32 / (n - 1) as f32) * plot.width();
                Pos2::new(x, y_of(pt.handle_count as f32))
            })
            .collect();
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
        painter.add(egui::Shape::line(pts, Stroke::new(2.0_f32, line_col)));
    } else if let Some(pt) = history.first() {
        painter.circle_filled(
            Pos2::new(plot.center().x, y_of(pt.handle_count as f32)),
            3.5,
            line_col,
        );
    }

    painter.text(
        Pos2::new(plot.left() + 2.0, rect.top() + 5.0),
        Align2::LEFT_TOP,
        format!("区间 {:.0} ~ {:.0} (点位 {n})", lo, hi),
        mono_font(9.5),
        p.text_secondary,
    );
}
