use eframe::egui::{
    self, Align2, Color32, CornerRadius, Margin, Pos2, RichText, Sense, Stroke, StrokeKind, Ui,
    Vec2,
};
use wg_core::model::{SessionDetail, SessionSampleRow};
use wg_fps::compute_frametime_histogram;

use super::charts::draw_frametime_histogram;
use super::history_charts::{draw_compare_chart, CompareSeries};
use super::theme::{format_duration, mono_font, regular_font, MiuixPalette, RADIUS_INNER};
use super::widgets::{
    miuix_badge, miuix_button, miuix_card, miuix_card_min_height, miuix_section_header,
    miuix_segmented, ButtonShape, ButtonTone,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareMetric {
    Fps,
    FrameTime,
    GpuTemp,
    GpuPower,
}

fn avg_opt(samples: &[SessionSampleRow], f: impl Fn(&SessionSampleRow) -> Option<f32>) -> Option<f32> {
    let vals: Vec<f32> = samples.iter().filter_map(f).filter(|v| v.is_finite()).collect();
    if vals.is_empty() {
        None
    } else {
        Some(vals.iter().sum::<f32>() / vals.len() as f32)
    }
}

fn p95_ft(samples: &[SessionSampleRow]) -> f32 {
    let mut fts: Vec<f32> = samples
        .iter()
        .map(|s| s.frame_time_ms)
        .filter(|v| v.is_finite() && *v > 0.0)
        .collect();
    if fts.is_empty() {
        return 0.0;
    }
    fts.sort_by(f32::total_cmp);
    let idx = ((fts.len() - 1) as f32 * 0.95).round() as usize;
    fts[idx.min(fts.len() - 1)]
}

#[allow(clippy::too_many_arguments)]
fn delta_tile(
    ui: &mut Ui,
    p: &MiuixPalette,
    w: f32,
    label: &str,
    a: Option<f32>,
    b: Option<f32>,
    unit: &str,
    decimals: usize,
    higher_is_better: bool,
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 72.0), Sense::hover());
    let pt = ui.painter_at(rect);
    pt.rect_filled(rect, CornerRadius::same(RADIUS_INNER), p.bg_inset);
    pt.rect_stroke(rect, CornerRadius::same(RADIUS_INNER), Stroke::new(1.0_f32, p.border_hairline), StrokeKind::Inside);

    pt.text(Pos2::new(rect.left() + 10.0, rect.top() + 14.0), Align2::LEFT_CENTER, label, regular_font(10.0), p.text_tertiary);
    let fmt_v = |v: Option<f32>| v.map(|x| format!("{x:.decimals$}")).unwrap_or_else(|| "--".into());
    pt.text(
        Pos2::new(rect.left() + 10.0, rect.top() + 34.0),
        Align2::LEFT_CENTER,
        format!("{} vs {}", fmt_v(a), fmt_v(b)),
        mono_font(13.0),
        p.text_primary,
    );
    let (d_txt, d_col) = match (a, b) {
        (Some(va), Some(vb)) => {
            let diff = va - vb;
            let good = if higher_is_better { diff >= 0.0 } else { diff <= 0.0 };
            let col = if diff.abs() < 0.05 {
                p.text_secondary
            } else if good {
                p.status_ok_text
            } else {
                p.status_danger_text
            };
            let pct = if vb.abs() > 0.01 {
                format!(" ({:+.1}%)", diff / vb * 100.0)
            } else {
                String::new()
            };
            (format!("{diff:+.decimals$}{unit}{pct}"), col)
        }
        _ => ("--".to_string(), p.text_tertiary),
    };
    pt.text(Pos2::new(rect.left() + 10.0, rect.bottom() - 14.0), Align2::LEFT_CENTER, d_txt, mono_font(10.5), d_col);
}

/// Render full A/B side-by-side comparison report. Returns `(swap_requested, exit_requested)`.
pub fn render_compare_view(
    ui: &mut Ui,
    p: &MiuixPalette,
    det_a: &SessionDetail,
    det_b: &SessionDetail,
    metric: &mut CompareMetric,
) -> (bool, bool) {
    let mut swap = false;
    let mut exit = false;
    let sa = &det_a.summary;
    let sb = &det_b.summary;

    miuix_card(ui, p, Margin::symmetric(14, 10), |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 5.0);
            miuix_badge(ui, &format!("A · {} ({})", sa.exe_name, format_duration(sa.duration_secs)), p.primary_text, p.primary_soft);
            if miuix_button(ui, p, "⇄ 交换 A/B", Vec2::new(84.0, 24.0), ButtonTone::Secondary, ButtonShape::Pill, true).clicked() {
                swap = true;
            }
            miuix_badge(
                ui,
                &format!("B · {} ({})", sb.exe_name, format_duration(sb.duration_secs)),
                p.compare_b_accent,
                if p.is_dark { Color32::from_rgb(0x27, 0x1F, 0x3D) } else { Color32::from_rgb(0xF3, 0xEE, 0xFF) },
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if miuix_button(ui, p, "退出对比", Vec2::new(72.0, 24.0), ButtonTone::Tonal, ButtonShape::Pill, true).clicked() {
                    exit = true;
                }
            });
        });
    });

    ui.add_space(10.0);

    let p95_a = p95_ft(&det_a.samples);
    let p95_b = p95_ft(&det_b.samples);
    let gpu_t_a = avg_opt(&det_a.samples, |s| s.gpu_temp_c);
    let gpu_t_b = avg_opt(&det_b.samples, |s| s.gpu_temp_c);
    let gpu_p_a = avg_opt(&det_a.samples, |s| s.gpu_power_w);
    let gpu_p_b = avg_opt(&det_b.samples, |s| s.gpu_power_w);

    miuix_card(ui, p, Margin::symmetric(12, 10), |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
            let w = ((ui.available_width() - 5.0 * 8.0) / 6.0).max(88.0);
            delta_tile(ui, p, w, "Δ Avg FPS", Some(sa.avg_fps), Some(sb.avg_fps), " FPS", 1, true);
            delta_tile(ui, p, w, "Δ 1% Low", Some(sa.fps_1_low), Some(sb.fps_1_low), " FPS", 1, true);
            delta_tile(ui, p, w, "Δ 0.1% Low", Some(sa.fps_01_low), Some(sb.fps_01_low), " FPS", 1, true);
            delta_tile(ui, p, w, "Δ P95 帧时间", (p95_a > 0.0).then_some(p95_a), (p95_b > 0.0).then_some(p95_b), " ms", 2, false);
            delta_tile(ui, p, w, "Δ GPU 温度", gpu_t_a, gpu_t_b, "°C", 1, false);
            delta_tile(ui, p, w, "Δ GPU 功耗", gpu_p_a, gpu_p_b, " W", 1, false);
        });
    });

    ui.add_space(10.0);

    miuix_card(ui, p, Margin::same(14), |ui| {
        ui.horizontal_wrapped(|ui| {
            miuix_section_header(ui, p, "归一化双线叠加（按会话进度 0%–100%）", None);
            let opts = [
                ("帧率", CompareMetric::Fps),
                ("帧时间", CompareMetric::FrameTime),
                ("GPU 温度", CompareMetric::GpuTemp),
                ("GPU 功耗", CompareMetric::GpuPower),
            ];
            miuix_segmented(ui, p, "cmp_metric_seg", &opts, metric);
        });
        ui.add_space(8.0);
        let extract = |samples: &[SessionSampleRow], m: CompareMetric| -> Vec<f32> {
            samples
                .iter()
                .map(|s| match m {
                    CompareMetric::Fps => s.fps,
                    CompareMetric::FrameTime => s.frame_time_ms,
                    CompareMetric::GpuTemp => s.gpu_temp_c.unwrap_or(f32::NAN),
                    CompareMetric::GpuPower => s.gpu_power_w.unwrap_or(f32::NAN),
                })
                .collect()
        };
        let unit = match metric {
            CompareMetric::Fps => "FPS",
            CompareMetric::FrameTime => "ms",
            CompareMetric::GpuTemp => "°C",
            CompareMetric::GpuPower => "W",
        };
        let va = extract(&det_a.samples, *metric);
        let vb = extract(&det_b.samples, *metric);
        draw_compare_chart(
            ui,
            p,
            CompareSeries {
                label_a: &sa.exe_name,
                vals_a: &va,
                label_b: &sb.exe_name,
                vals_b: &vb,
                unit,
            },
            260.0,
        );
    });

    ui.add_space(10.0);

    let fts_a: Vec<f32> = det_a.samples.iter().map(|s| s.frame_time_ms).collect();
    let fts_b: Vec<f32> = det_b.samples.iter().map(|s| s.frame_time_ms).collect();
    let hist_a = compute_frametime_histogram(&fts_a);
    let hist_b = compute_frametime_histogram(&fts_b);

    ui.columns(2, |cols| {
        miuix_card_min_height(&mut cols[0], p, Margin::same(14), 168.0, |ui| {
            miuix_section_header(ui, p, "4 区间帧时间分布对比", None);
            ui.add_space(8.0);
            draw_frametime_histogram(ui, p, &hist_a, Some(&hist_b));
        });
        miuix_card_min_height(&mut cols[1], p, Margin::same(14), 168.0, |ui| {
            miuix_section_header(ui, p, "关键变化结论", None);
            ui.add_space(8.0);
            let d_avg = sa.avg_fps - sb.avg_fps;
            let d_1l = sa.fps_1_low - sb.fps_1_low;
            let lines = [
                (
                    if d_avg >= 0.0 { p.status_ok_text } else { p.status_danger_text },
                    format!("平均帧率 A 相比 B {d_avg:+.1} FPS（{:.1} vs {:.1}）", sa.avg_fps, sb.avg_fps),
                ),
                (
                    if d_1l >= 0.0 { p.status_ok_text } else { p.status_danger_text },
                    format!("1% Low A 相比 B {d_1l:+.1} FPS（{:.1} vs {:.1}）", sa.fps_1_low, sb.fps_1_low),
                ),
                (
                    if p95_a <= p95_b { p.status_ok_text } else { p.status_warn_text },
                    format!("P95 帧时间 A 为 {p95_a:.2}ms，B 为 {p95_b:.2}ms（Δ {:+.2}ms）", p95_a - p95_b),
                ),
                (
                    p.text_secondary,
                    match (gpu_t_a, gpu_t_b, gpu_p_a, gpu_p_b) {
                        (Some(ta), Some(tb), Some(pa), Some(pb)) => {
                            format!("GPU 均温 {:+.1}°C · 均耗 {:+.1}W", ta - tb, pa - pb)
                        }
                        _ => "部分温度/功耗样本缺失，跳过差值对比".to_string(),
                    },
                ),
            ];
            for (col, txt) in lines {
                ui.horizontal_wrapped(|ui| {
                    let (dr, _) = ui.allocate_exact_size(Vec2::new(10.0, 16.0), Sense::hover());
                    ui.painter().circle_filled(dr.center(), 2.8, col);
                    ui.label(RichText::new(txt).font(regular_font(11.5)).color(p.text_secondary));
                });
                ui.add_space(4.0);
            }
        });
    });

    (swap, exit)
}
