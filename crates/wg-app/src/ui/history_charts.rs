use eframe::egui::{
    self, Align2, Color32, CornerRadius, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2,
};
use wg_core::model::SessionSampleRow;

use super::charts::paint_chart_tooltip;
use super::theme::{mono_font, regular_font, MiuixPalette, RADIUS_INNER};
use super::widgets::blend_color;

pub struct ChartSeries<'a> {
    pub label: &'a str,
    pub color: Color32,
    pub values: Vec<f32>,
    pub fill: bool,
    pub unit: &'a str,
    pub decimals: usize,
    pub right_axis: bool,
    pub dashed: bool,
}

impl<'a> ChartSeries<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        label: &'a str,
        color: Color32,
        samples: &[SessionSampleRow],
        f: impl Fn(&SessionSampleRow) -> Option<f32>,
        fill: bool,
        unit: &'a str,
        decimals: usize,
    ) -> Self {
        let values = samples
            .iter()
            .map(|s| f(s).filter(|v| v.is_finite()).unwrap_or(f32::NAN))
            .collect();
        Self {
            label,
            color,
            values,
            fill,
            unit,
            decimals,
            right_axis: false,
            dashed: false,
        }
    }

    pub fn right_axis_dashed(mut self) -> Self {
        self.right_axis = true;
        self.dashed = true;
        self
    }

    pub fn at(&self, idx: usize) -> Option<f32> {
        self.values.get(idx).copied().filter(|v| v.is_finite())
    }
}

/// Compute clean axis bounds and tick step (`{1, 2, 2.5, 5, 10} * 10^k`) so Y labels are readable.
pub fn nice_ticks(lo: f32, hi: f32, intervals: usize) -> (f32, f32, f32) {
    let k = intervals.max(1) as f32;
    let raw_span = (hi - lo).max(1.0);
    let raw_step = raw_span / k;
    let exp = raw_step.log10().floor();
    let base = 10.0_f32.powf(exp);
    let n = raw_step / base;
    let mult = if n <= 1.0 {
        1.0
    } else if n <= 2.0 {
        2.0
    } else if n <= 2.5 {
        2.5
    } else if n <= 5.0 {
        5.0
    } else {
        10.0
    };
    let step = mult * base;
    let y_lo = (lo / step).floor() * step;
    let y_lo = if lo >= 0.0 { y_lo.max(0.0) } else { y_lo };
    let y_hi = y_lo + step * k;
    if y_hi < hi {
        (y_lo, y_lo + step * (k + 1.0), step)
    } else {
        (y_lo, y_hi, step)
    }
}

pub fn rel_secs(samples: &[SessionSampleRow], idx: usize) -> f32 {
    let base = samples.first().map(|s| s.ts_unix_ms).unwrap_or(0);
    let cur = samples.get(idx).map(|s| s.ts_unix_ms).unwrap_or(base);
    if base > 0 && cur >= base {
        (cur - base) as f32 / 1000.0
    } else {
        idx as f32
    }
}

pub fn fmt_mmss(secs: f32) -> String {
    let s = secs.max(0.0).round() as u32;
    format!("{:02}:{:02}", s / 60, s % 60)
}

fn format_tick(val: f32, step: f32) -> String {
    if step >= 1.0 {
        format!("{val:.0}")
    } else if step >= 0.1 {
        format!("{val:.1}")
    } else {
        format!("{val:.2}")
    }
}

fn draw_dashed_polyline(painter: &egui::Painter, seg: &[Pos2], stroke: Stroke) {
    let mut draw = true;
    let mut rem = 6.0_f32;
    for pair in seg.windows(2) {
        let mut a = pair[0];
        let b = pair[1];
        let mut dist = a.distance(b);
        if dist < 0.01 {
            continue;
        }
        let dir = (b - a) / dist;
        while dist > 0.01 {
            let take = dist.min(rem);
            let next = a + dir * take;
            if draw {
                painter.line_segment([a, next], stroke);
            }
            a = next;
            dist -= take;
            rem -= take;
            if rem <= 0.01 {
                draw = !draw;
                rem = if draw { 6.0 } else { 4.0 };
            }
        }
    }
}

fn axis_bounds(list: &[&ChartSeries<'_>]) -> (f32, f32, f32) {
    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    for s in list {
        for v in s.values.iter().filter(|v| v.is_finite()) {
            lo = lo.min(*v);
            hi = hi.max(*v);
        }
    }
    if !lo.is_finite() || !hi.is_finite() {
        return (0.0, 100.0, 25.0);
    }
    let span = (hi - lo).max(1.0);
    let zero_based = lo >= 0.0 && lo < span * 0.35;
    let eff_lo = if zero_based { 0.0 } else { (lo - span * 0.1).max(0.0) };
    let eff_hi = hi + span * 0.12;
    nice_ticks(eff_lo, eff_hi, 4)
}

pub fn draw_line_chart(
    ui: &mut Ui,
    p: &MiuixPalette,
    samples: &[SessionSampleRow],
    series: &[ChartSeries<'_>],
    height: f32,
) {
    let desired = Vec2::new(ui.available_width().max(160.0), height);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(RADIUS_INNER), p.bg_inset);
    painter.rect_stroke(rect, CornerRadius::same(RADIUS_INNER), Stroke::new(1.0_f32, p.border_hairline), StrokeKind::Inside);

    let active: Vec<&ChartSeries<'_>> = series
        .iter()
        .filter(|s| s.values.iter().any(|v| v.is_finite()))
        .collect();
    if samples.len() < 2 || active.is_empty() {
        painter.text(rect.center(), Align2::CENTER_CENTER, "暂无可绘制的数据", regular_font(11.5), p.text_tertiary);
        return;
    }

    let left_series: Vec<&ChartSeries<'_>> = active.iter().copied().filter(|s| !s.right_axis).collect();
    let right_series: Vec<&ChartSeries<'_>> = active.iter().copied().filter(|s| s.right_axis).collect();
    let has_right = !right_series.is_empty();

    // Legend row (top-left inside card).
    let mut lx = rect.left() + 12.0;
    let ly = rect.top() + 13.0;
    for s in &active {
        if s.dashed {
            painter.line_segment([Pos2::new(lx, ly), Pos2::new(lx + 9.0, ly)], Stroke::new(2.0_f32, s.color));
        } else {
            painter.circle_filled(Pos2::new(lx + 4.0, ly), 3.5, s.color);
        }
        let g = painter.layout_no_wrap(s.label.to_string(), regular_font(10.5), p.text_secondary);
        let w = g.size().x;
        painter.galley(Pos2::new(lx + 11.0, ly - g.size().y * 0.5), g, p.text_secondary);
        lx += w + 24.0;
    }

    let left = rect.left() + 44.0;
    let right = rect.right() - if has_right { 44.0 } else { 12.0 };
    let top = rect.top() + 28.0;
    let bottom = rect.bottom() - 22.0;
    let plot = Rect::from_min_max(Pos2::new(left, top), Pos2::new(right, bottom));
    let n = samples.len();

    let (lo_l, hi_l, step_l) = axis_bounds(if left_series.is_empty() { &active } else { &left_series });
    let span_l = (hi_l - lo_l).max(0.001);
    let (lo_r, hi_r, step_r) = if has_right { axis_bounds(&right_series) } else { (0.0, 1.0, 1.0) };
    let span_r = (hi_r - lo_r).max(0.001);

    let x_of = |idx: usize| -> f32 { plot.left() + (idx as f32 / (n - 1) as f32) * plot.width() };
    let y_of_series = |s: &ChartSeries<'_>, v: f32| -> f32 {
        if s.right_axis && has_right {
            plot.bottom() - ((v - lo_r) / span_r).clamp(0.0, 1.0) * plot.height()
        } else {
            plot.bottom() - ((v - lo_l) / span_l).clamp(0.0, 1.0) * plot.height()
        }
    };

    // Grid & Y labels (clean nice ticks).
    let grid_col = blend_color(p.chart_grid, p.bg_inset, 0.25);
    let left_unit = left_series.first().or_else(|| active.first()).map(|s| s.unit).unwrap_or("");
    let right_unit = right_series.first().map(|s| s.unit).unwrap_or("");
    for i in 0..=4 {
        let frac = i as f32 / 4.0;
        let y = plot.bottom() - frac * plot.height();
        painter.line_segment([Pos2::new(plot.left(), y), Pos2::new(plot.right(), y)], Stroke::new(1.0_f32, grid_col));
        let val_l = lo_l + frac * span_l;
        let lbl_l = if i == 4 && !left_unit.is_empty() && left_unit != "%" {
            format!("{}{left_unit}", format_tick(val_l, step_l))
        } else if left_unit == "%" && i == 4 {
            format!("{}%", format_tick(val_l, step_l))
        } else {
            format_tick(val_l, step_l)
        };
        painter.text(Pos2::new(plot.left() - 6.0, y), Align2::RIGHT_CENTER, lbl_l, mono_font(9.5), p.text_tertiary);
        if has_right {
            let val_r = lo_r + frac * span_r;
            let lbl_r = if i == 4 && !right_unit.is_empty() {
                format!("{}{right_unit}", format_tick(val_r, step_r))
            } else {
                format_tick(val_r, step_r)
            };
            painter.text(Pos2::new(plot.right() + 6.0, y), Align2::LEFT_CENTER, lbl_r, mono_font(9.5), p.text_tertiary);
        }
    }

    // X labels.
    for i in 0..=4 {
        let frac = i as f32 / 4.0;
        let idx = ((n - 1) as f32 * frac).round() as usize;
        let x = plot.left() + frac * plot.width();
        let align = if i == 0 { Align2::LEFT_TOP } else if i == 4 { Align2::RIGHT_TOP } else { Align2::CENTER_TOP };
        painter.text(Pos2::new(x, plot.bottom() + 6.0), align, fmt_mmss(rel_secs(samples, idx)), mono_font(10.0), p.text_tertiary);
    }

    let stride = (n / 360).max(1);
    let mut idxs: Vec<usize> = (0..n).step_by(stride).collect();
    if *idxs.last().unwrap_or(&0) != n - 1 {
        idxs.push(n - 1);
    }

    for s in &active {
        let mut seg: Vec<Pos2> = Vec::with_capacity(idxs.len());
        let flush = |painter: &egui::Painter, seg: &mut Vec<Pos2>, s: &ChartSeries<'_>| {
            if seg.len() < 2 {
                seg.clear();
                return;
            }
            if s.fill {
                let fill_col = Color32::from_rgba_unmultiplied(s.color.r(), s.color.g(), s.color.b(), if p.is_dark { 44 } else { 26 });
                for pair in seg.windows(2) {
                    let poly = vec![pair[0], pair[1], Pos2::new(pair[1].x, plot.bottom()), Pos2::new(pair[0].x, plot.bottom())];
                    painter.add(egui::Shape::convex_polygon(poly, fill_col, Stroke::NONE));
                }
            }
            let st = Stroke::new(1.9_f32, s.color);
            if s.dashed {
                draw_dashed_polyline(painter, seg, st);
            } else {
                painter.add(egui::Shape::line(seg.clone(), st));
            }
            seg.clear();
        };
        for &idx in &idxs {
            if let Some(v) = s.at(idx) {
                seg.push(Pos2::new(x_of(idx), y_of_series(s, v)));
            } else {
                flush(&painter, &mut seg, s);
            }
        }
        flush(&painter, &mut seg, s);
    }

    if let Some(hp) = resp.hover_pos() {
        if plot.contains(hp) {
            let frac = ((hp.x - plot.left()) / plot.width()).clamp(0.0, 1.0);
            let idx = ((n - 1) as f32 * frac).round() as usize;
            let cx = x_of(idx);
            painter.line_segment([Pos2::new(cx, plot.top()), Pos2::new(cx, plot.bottom())], Stroke::new(1.0_f32, p.border_control));
            let mut tip_rows = Vec::with_capacity(active.len());
            for s in &active {
                if let Some(v) = s.at(idx) {
                    let pt = Pos2::new(cx, y_of_series(s, v));
                    painter.circle_filled(pt, 4.5, p.bg_surface);
                    painter.circle_filled(pt, 3.0, s.color);
                    let dec = s.decimals;
                    let txt = if s.unit.is_empty() {
                        format!("{v:.dec$}")
                    } else {
                        format!("{v:.dec$} {}", s.unit)
                    };
                    tip_rows.push((s.color, s.label, txt));
                } else {
                    tip_rows.push((s.color, s.label, "--".to_string()));
                }
            }
            paint_chart_tooltip(
                ui,
                p,
                cx,
                plot.top(),
                plot,
                &format!("时间 {}", fmt_mmss(rel_secs(samples, idx))),
                &tip_rows,
            );
        }
    }
}

pub struct CompareSeries<'a> {
    pub label_a: &'a str,
    pub vals_a: &'a [f32],
    pub label_b: &'a str,
    pub vals_b: &'a [f32],
    pub unit: &'a str,
}

/// Normalized dual-line overlay chart used by A/B session comparison.
pub fn draw_compare_chart(
    ui: &mut Ui,
    p: &MiuixPalette,
    data: CompareSeries<'_>,
    height: f32,
) {
    let CompareSeries {
        label_a,
        vals_a,
        label_b,
        vals_b,
        unit,
    } = data;
    let desired = Vec2::new(ui.available_width().max(180.0), height);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(RADIUS_INNER), p.bg_inset);
    painter.rect_stroke(rect, CornerRadius::same(RADIUS_INNER), Stroke::new(1.0_f32, p.border_hairline), StrokeKind::Inside);

    if vals_a.len() < 2 && vals_b.len() < 2 {
        painter.text(rect.center(), Align2::CENTER_CENTER, "双场次样本不足，无法叠加对比", regular_font(11.5), p.text_tertiary);
        return;
    }

    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    for v in vals_a.iter().chain(vals_b.iter()).filter(|v| v.is_finite()) {
        lo = lo.min(*v);
        hi = hi.max(*v);
    }
    if !lo.is_finite() || !hi.is_finite() {
        return;
    }
    let span = (hi - lo).max(1.0);
    let (y_lo, y_hi, step) = nice_ticks((lo - span * 0.1).max(0.0), hi + span * 0.12, 4);
    let y_span = (y_hi - y_lo).max(0.001);

    let plot = Rect::from_min_max(
        Pos2::new(rect.left() + 44.0, rect.top() + 26.0),
        Pos2::new(rect.right() - 14.0, rect.bottom() - 22.0),
    );
    let y_of = |v: f32| plot.bottom() - ((v - y_lo) / y_span).clamp(0.0, 1.0) * plot.height();

    // Legend.
    let col_a = p.primary_accent;
    let col_b = p.compare_b_accent;
    painter.circle_filled(Pos2::new(rect.left() + 16.0, rect.top() + 13.0), 3.5, col_a);
    let ga = painter.layout_no_wrap(format!("A · {label_a}"), regular_font(10.5), p.text_secondary);
    let wa = ga.size().x;
    painter.galley(Pos2::new(rect.left() + 24.0, rect.top() + 13.0 - ga.size().y * 0.5), ga, p.text_secondary);
    let bx_l = rect.left() + 40.0 + wa;
    painter.line_segment([Pos2::new(bx_l, rect.top() + 13.0), Pos2::new(bx_l + 10.0, rect.top() + 13.0)], Stroke::new(2.0_f32, col_b));
    let gb = painter.layout_no_wrap(format!("B · {label_b}"), regular_font(10.5), p.text_secondary);
    painter.galley(Pos2::new(bx_l + 14.0, rect.top() + 13.0 - gb.size().y * 0.5), gb, p.text_secondary);

    let grid_col = blend_color(p.chart_grid, p.bg_inset, 0.25);
    for i in 0..=4 {
        let frac = i as f32 / 4.0;
        let y = plot.bottom() - frac * plot.height();
        painter.line_segment([Pos2::new(plot.left(), y), Pos2::new(plot.right(), y)], Stroke::new(1.0_f32, grid_col));
        painter.text(Pos2::new(plot.left() - 6.0, y), Align2::RIGHT_CENTER, format_tick(y_lo + frac * y_span, step), mono_font(9.5), p.text_tertiary);
        let x = plot.left() + frac * plot.width();
        painter.text(Pos2::new(x, plot.bottom() + 6.0), if i == 0 { Align2::LEFT_TOP } else if i == 4 { Align2::RIGHT_TOP } else { Align2::CENTER_TOP }, format!("{:.0}%", frac * 100.0), mono_font(9.5), p.text_tertiary);
    }

    let build_pts = |vals: &[f32]| -> Vec<Pos2> {
        let len = vals.len();
        if len < 2 { return Vec::new(); }
        let stride = (len / 280).max(1);
        let mut pts = Vec::new();
        for i in (0..len).step_by(stride) {
            if vals[i].is_finite() {
                pts.push(Pos2::new(plot.left() + (i as f32 / (len - 1) as f32) * plot.width(), y_of(vals[i])));
            }
        }
        if let Some(&last) = vals.last().filter(|v| v.is_finite()) {
            pts.push(Pos2::new(plot.right(), y_of(last)));
        }
        pts
    };
    let pts_a = build_pts(vals_a);
    let pts_b = build_pts(vals_b);
    if pts_a.len() >= 2 {
        painter.add(egui::Shape::line(pts_a, Stroke::new(2.0_f32, col_a)));
    }
    if pts_b.len() >= 2 {
        draw_dashed_polyline(&painter, &pts_b, Stroke::new(1.8_f32, col_b));
    }

    if let Some(hp) = resp.hover_pos() {
        if plot.contains(hp) {
            let frac = ((hp.x - plot.left()) / plot.width()).clamp(0.0, 1.0);
            let cx = plot.left() + frac * plot.width();
            painter.line_segment([Pos2::new(cx, plot.top()), Pos2::new(cx, plot.bottom())], Stroke::new(1.0_f32, p.border_control));
            let va = (!vals_a.is_empty()).then(|| vals_a[((vals_a.len() - 1) as f32 * frac).round() as usize]).filter(|v| v.is_finite());
            let vb = (!vals_b.is_empty()).then(|| vals_b[((vals_b.len() - 1) as f32 * frac).round() as usize]).filter(|v| v.is_finite());
            let mut rows = vec![
                (col_a, "场次 A", va.map(|v| format!("{v:.1} {unit}")).unwrap_or_else(|| "--".into())),
                (col_b, "场次 B", vb.map(|v| format!("{v:.1} {unit}")).unwrap_or_else(|| "--".into())),
            ];
            if let (Some(a), Some(b)) = (va, vb) {
                rows.push((p.text_secondary, "差值 A-B", format!("{:+.1} {unit}", a - b)));
            }
            paint_chart_tooltip(ui, p, cx, plot.top(), plot, &format!("进度 {:.0}%", frac * 100.0), &rows);
        }
    }
}
