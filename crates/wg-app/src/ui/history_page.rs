use chrono::{DateTime, Local};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, Frame, Margin, Pos2, RichText, ScrollArea, Sense,
    Stroke, StrokeKind, Ui, Vec2,
};
use wg_core::model::{ExportFormat, SessionEndReason, SessionSampleRow, SessionSummary};
use wg_fps::compute_frametime_histogram;

use super::charts::draw_frametime_histogram;
use super::client::UiCmd;
use super::history_charts::{draw_line_chart, ChartSeries};
use super::history_compare::{render_compare_view, CompareMetric};
use super::theme::{bold_font, format_duration, mono_font, regular_font, MiuixPalette, RADIUS_INNER};
use super::widgets::{
    miuix_badge, miuix_button, miuix_card, miuix_card_min_height, miuix_inset_box,
    miuix_section_header, miuix_segmented, ButtonShape, ButtonTone,
};
use super::UiViewCtx;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChartTab {
    Fps,
    FrameTime,
    Usage,
    Thermal,
}

#[derive(Debug)]
pub struct HistoryPage {
    selected_session_id: Option<i64>,
    compare_b_id: Option<i64>,
    compare_mode: bool,
    compare_metric: CompareMetric,
    confirm_delete_id: Option<i64>,
    confirm_clear_all: bool,
    chart_tab: ChartTab,
}

#[derive(Debug, Default)]
struct ReportStats {
    avg_ft: f32,
    p95_ft: f32,
    p99_ft: f32,
    stutters: usize,
    stutter_pct: f32,
    avg_cpu: f32,
    max_cpu: f32,
    avg_cpu_temp: Option<f32>,
    max_cpu_temp: Option<f32>,
    avg_cpu_power: Option<f32>,
    max_cpu_power: Option<f32>,
    avg_gpu: f32,
    max_gpu: f32,
    avg_gpu_temp: Option<f32>,
    max_gpu_temp: Option<f32>,
    avg_gpu_power: Option<f32>,
    max_gpu_power: Option<f32>,
    peak_vram_mb: f32,
    peak_ram_mb: f32,
    avg_cpu_clock: f32,
    avg_gpu_clock: Option<f32>,
}

fn percentile(sorted: &[f32], p: f32) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f32 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn collect_f32(samples: &[SessionSampleRow], f: impl Fn(&SessionSampleRow) -> Option<f32>) -> Vec<f32> {
    samples.iter().filter_map(f).filter(|v| v.is_finite()).collect()
}

fn avg_opt(vals: &[f32]) -> Option<f32> {
    if vals.is_empty() {
        None
    } else {
        Some(vals.iter().sum::<f32>() / vals.len() as f32)
    }
}

fn max_opt(vals: &[f32]) -> Option<f32> {
    vals.iter().copied().reduce(f32::max)
}

impl ReportStats {
    fn compute(summary: &SessionSummary, samples: &[SessionSampleRow]) -> Self {
        let mut st = Self::default();
        let fts: Vec<f32> = samples.iter().map(|s| s.frame_time_ms).filter(|v| v.is_finite() && *v > 0.0).collect();
        if !fts.is_empty() {
            st.avg_ft = fts.iter().sum::<f32>() / fts.len() as f32;
            let mut sorted = fts.clone();
            sorted.sort_by(f32::total_cmp);
            st.p95_ft = percentile(&sorted, 0.95);
            st.p99_ft = percentile(&sorted, 0.99);
        }
        // Stutter = frame time spikes beyond 33.3 ms (below 30 FPS instantaneous).
        let mut spike_idx: Vec<usize> = fts
            .iter()
            .enumerate()
            .filter(|(_, v)| **v > 33.34)
            .map(|(i, _)| i)
            .collect();
        let mut merged = 0usize;
        let mut last: Option<usize> = None;
        for i in spike_idx.drain(..) {
            if last.is_none_or(|l| i > l + 1) {
                merged += 1;
            }
            last = Some(i);
        }
        st.stutters = merged;
        st.stutter_pct = if fts.is_empty() { 0.0 } else { merged as f32 / fts.len() as f32 * 100.0 };

        let cpu: Vec<f32> = samples.iter().map(|s| s.cpu_usage_pct).collect();
        let gpu: Vec<f32> = samples.iter().map(|s| s.gpu_usage_pct).collect();
        if !cpu.is_empty() {
            st.avg_cpu = cpu.iter().sum::<f32>() / cpu.len() as f32;
            st.max_cpu = cpu.iter().copied().reduce(f32::max).unwrap_or(0.0);
        }
        if !gpu.is_empty() {
            st.avg_gpu = gpu.iter().sum::<f32>() / gpu.len() as f32;
            st.max_gpu = gpu.iter().copied().reduce(f32::max).unwrap_or(0.0);
        }
        let cpu_t = collect_f32(samples, |s| s.cpu_temp_c);
        let gpu_t = collect_f32(samples, |s| s.gpu_temp_c);
        let cpu_p = collect_f32(samples, |s| s.cpu_power_w);
        let gpu_p = collect_f32(samples, |s| s.gpu_power_w);
        st.avg_cpu_temp = avg_opt(&cpu_t);
        st.max_cpu_temp = max_opt(&cpu_t);
        st.avg_gpu_temp = avg_opt(&gpu_t);
        st.max_gpu_temp = max_opt(&gpu_t);
        st.avg_cpu_power = avg_opt(&cpu_p);
        st.max_cpu_power = max_opt(&cpu_p);
        st.avg_gpu_power = avg_opt(&gpu_p);
        st.max_gpu_power = max_opt(&gpu_p);
        st.peak_vram_mb = samples.iter().map(|s| s.vram_used_mb).fold(0.0_f32, f32::max);
        st.peak_ram_mb = samples.iter().map(|s| s.ram_used_mb).fold(0.0_f32, f32::max);
        let clocks = collect_f32(samples, |s| Some(s.cpu_clock_mhz).filter(|v| *v > 0.0));
        st.avg_cpu_clock = avg_opt(&clocks).unwrap_or(0.0);
        st.avg_gpu_clock = avg_opt(&collect_f32(samples, |s| s.gpu_clock_mhz.map(|v| v as f32)));
        let _ = summary;
        st
    }
}

fn end_reason_label(r: Option<SessionEndReason>) -> &'static str {
    match r {
        Some(SessionEndReason::ProcessExited) => "游戏退出",
        Some(SessionEndReason::UserStopped) => "手动结束",
        Some(SessionEndReason::AppShutdown) => "程序关闭",
        Some(SessionEndReason::RecoveredAfterCrash) => "异常恢复",
        Some(SessionEndReason::IdleTimeout) => "空闲结束",
        None => "进行中",
    }
}

fn fmt_temp(v: Option<f32>) -> String {
    v.map(|t| format!("{t:.0}°C")).unwrap_or_else(|| "--".into())
}

fn fmt_opt(v: Option<f32>, unit: &str, digits: usize) -> String {
    match v {
        Some(x) => format!("{x:.digits$}{unit}"),
        None => "--".into(),
    }
}

fn fmt_clock(mhz: f32) -> String {
    if mhz > 0.0 {
        format!("{:.2} GHz", mhz / 1000.0)
    } else {
        "--".into()
    }
}

impl HistoryPage {
    pub fn new() -> Self {
        Self {
            selected_session_id: None,
            compare_b_id: None,
            compare_mode: false,
            compare_metric: CompareMetric::Fps,
            confirm_delete_id: None,
            confirm_clear_all: false,
            chart_tab: ChartTab::Fps,
        }
    }

    pub fn render(&mut self, ui: &mut Ui, ctx: &mut UiViewCtx<'_>) {
        // Auto-open the newest report so the page is never a blank two-pane shell.
        if self.selected_session_id.is_none() && !ctx.state.sessions.is_empty() {
            if let Some(first) = ctx.state.sessions.first() {
                self.selected_session_id = Some(first.id);
                ctx.client.send(UiCmd::LoadSessionDetail(first.id));
            }
        }

        let avail = ui.available_width();
        if avail >= 860.0 {
            let gap = 12.0_f32;
            let safe_pad = 2.0_f32;
            let list_w = (avail * 0.26).clamp(256.0, 288.0).round();
            let right_w = (avail - list_w - gap - safe_pad).max(320.0).floor();
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                ui.allocate_ui_with_layout(
                    Vec2::new(list_w, ui.available_height()),
                    egui::Layout::top_down(egui::Align::LEFT),
                    |ui| {
                        ui.set_min_width(list_w);
                        ui.set_max_width(list_w);
                        self.render_list(ui, ctx);
                    },
                );
                ui.allocate_ui_with_layout(
                    Vec2::new(right_w, ui.available_height()),
                    egui::Layout::top_down(egui::Align::LEFT),
                    |ui| {
                        ui.set_min_width(right_w);
                        ui.set_max_width(right_w);
                        self.render_detail(ui, ctx);
                    },
                );
            });
        } else {
            self.render_list(ui, ctx);
            ui.add_space(10.0);
            self.render_detail(ui, ctx);
        }
    }

    fn render_list(&mut self, ui: &mut Ui, ctx: &UiViewCtx<'_>) {
        let p = ctx.palette;
        let state = ctx.state;
        miuix_card(ui, p, Margin::same(12), |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("历史报告").font(bold_font(14.0)).color(p.text_primary));
                miuix_badge(ui, &format!("{}", state.sessions.len()), p.text_secondary, p.bg_elevated);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if miuix_button(ui, p, "刷新", Vec2::new(44.0, 22.0), ButtonTone::Tonal, ButtonShape::Pill, true).clicked() {
                        ctx.client.send(UiCmd::RefreshSessions);
                    }
                    if self.confirm_clear_all {
                        if miuix_button(ui, p, "取消", Vec2::new(40.0, 22.0), ButtonTone::Secondary, ButtonShape::Pill, true).clicked() {
                            self.confirm_clear_all = false;
                        }
                        if miuix_button(ui, p, "确认", Vec2::new(42.0, 22.0), ButtonTone::DangerSolid, ButtonShape::Pill, true).clicked() {
                            ctx.client.send(UiCmd::CleanupCache {
                                clear_logs: false,
                                vacuum_db: false,
                                clear_history: true,
                                prune_keep_latest: None,
                            });
                            self.confirm_clear_all = false;
                            self.selected_session_id = None;
                            self.compare_b_id = None;
                            self.compare_mode = false;
                        }
                    } else if !state.sessions.is_empty()
                        && miuix_button(ui, p, "清空", Vec2::new(44.0, 22.0), ButtonTone::Danger, ButtonShape::Pill, true).clicked()
                    {
                        self.confirm_clear_all = true;
                    }
                });
            });
            ui.add_space(8.0);
            if state.sessions.is_empty() {
                Frame::new()
                    .fill(p.bg_inset)
                    .corner_radius(CornerRadius::same(RADIUS_INNER))
                    .inner_margin(Margin::same(14))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new("还没有游戏记录").font(bold_font(12.0)).color(p.text_secondary));
                        ui.add_space(2.0);
                        ui.label(RichText::new("启动白名单游戏或自动识别到的游戏后，会话结束时会自动生成性能报告。").font(regular_font(11.0)).color(p.text_tertiary));
                    });
                return;
            }
            ScrollArea::vertical()
                .id_salt("history_list_scroll")
                .auto_shrink([false, true])
                .max_height(640.0)
                .show(ui, |ui| {
                    let scroll_w = ui.available_width();
                    ui.set_max_width(scroll_w);
                    for s in state.sessions.iter() {
                        let selected = self.selected_session_id == Some(s.id);
                        let is_b = self.compare_b_id == Some(s.id);
                        let dt = DateTime::from_timestamp(s.start_time_unix, 0)
                            .map(|t| t.with_timezone(&Local).format("%m-%d %H:%M").to_string())
                            .unwrap_or_else(|| "--".into());
                        let fill = if selected { p.primary_soft } else { Color32::TRANSPARENT };
                        let stroke = if selected {
                            p.primary_accent
                        } else if is_b {
                            p.compare_b_accent
                        } else {
                            p.border_hairline
                        };
                        let mut set_as_b_clicked = false;
                        let resp = Frame::new()
                            .fill(fill)
                            .stroke(Stroke::new(1.0_f32, stroke))
                            .corner_radius(CornerRadius::same(RADIUS_INNER))
                            .inner_margin(Margin::symmetric(8, 8))
                            .show(ui, |ui| {
                                let item_w = ui.available_width();
                                ui.set_width(item_w);
                                ui.set_max_width(item_w);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    let a = s.exe_name.chars().next().unwrap_or('G').to_ascii_uppercase();
                                    let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
                                    let icon_col = if selected { p.primary_accent } else if is_b { p.compare_b_accent } else { p.text_tertiary };
                                    ui.painter().rect_filled(icon_rect, CornerRadius::same(8), if selected { p.bg_surface } else { p.bg_elevated });
                                    ui.painter().text(icon_rect.center(), Align2::CENTER_CENTER, a.to_string(), bold_font(12.0), icon_col);
                                    let text_w = (ui.available_width() - 2.0).max(80.0);
                                    ui.allocate_ui_with_layout(
                                        Vec2::new(text_w, 34.0),
                                        egui::Layout::top_down(egui::Align::LEFT),
                                        |ui| {
                                            ui.set_max_width(text_w);
                                            ui.spacing_mut().item_spacing.y = 2.0;
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 4.0;
                                                let mut badge_reserve = 0.0_f32;
                                                if s.is_benchmark {
                                                    badge_reserve += 54.0;
                                                }
                                                if s.is_mock {
                                                    badge_reserve += 38.0;
                                                }
                                                let name_w = (ui.available_width() - badge_reserve).max(40.0);
                                                ui.allocate_ui_with_layout(
                                                    Vec2::new(name_w, 18.0),
                                                    egui::Layout::left_to_right(egui::Align::Center),
                                                    |ui| {
                                                        ui.set_max_width(name_w);
                                                        ui.add(
                                                            egui::Label::new(
                                                                RichText::new(&s.exe_name)
                                                                    .font(bold_font(12.0))
                                                                    .color(if selected { p.primary_text } else { p.text_primary }),
                                                            )
                                                            .truncate(),
                                                        );
                                                    },
                                                );
                                                if s.is_benchmark {
                                                    miuix_badge(ui, "BENCH", p.status_danger_text, p.status_danger_soft);
                                                }
                                                if s.is_mock {
                                                    miuix_badge(ui, "模拟", p.text_secondary, p.bg_elevated);
                                                }
                                            });
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(format!(
                                                        "{dt} · {} · {}",
                                                        format_duration(s.duration_secs),
                                                        end_reason_label(s.end_reason)
                                                    ))
                                                    .font(regular_font(10.0))
                                                    .color(p.text_tertiary),
                                                )
                                                .truncate(),
                                            );
                                        },
                                    );
                                });
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(format!("均帧 {:.0}", s.avg_fps)).font(mono_font(11.0)).strong().color(if s.avg_fps >= 60.0 { p.status_ok_text } else if s.avg_fps >= 30.0 { p.status_warn_text } else { p.status_danger_text }));
                                    ui.label(RichText::new(format!("1%L {:.0}", s.fps_1_low)).font(mono_font(10.5)).color(p.primary_text));
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if !selected {
                                            let b_lbl = if is_b { "对比 B" } else { "设 B" };
                                            if miuix_button(
                                                ui,
                                                p,
                                                b_lbl,
                                                Vec2::new(if is_b { 48.0 } else { 38.0 }, 18.0),
                                                if is_b { ButtonTone::Primary } else { ButtonTone::Secondary },
                                                ButtonShape::Pill,
                                                true,
                                            )
                                            .clicked()
                                            {
                                                set_as_b_clicked = true;
                                            }
                                        }
                                        ui.label(RichText::new(format!("{} 点", s.sample_count)).font(mono_font(10.0)).color(p.text_tertiary));
                                    });
                                });
                            })
                            .response;
                        if set_as_b_clicked {
                            self.compare_b_id = Some(s.id);
                            self.compare_mode = true;
                            ctx.client.send(UiCmd::LoadCompareDetail(s.id));
                        } else {
                            let ir = ui.interact(resp.rect, ui.id().with(("sess", s.id)), Sense::click());
                            if !selected && ir.hovered() {
                                ui.painter().rect_stroke(resp.rect, CornerRadius::same(RADIUS_INNER), Stroke::new(1.0_f32, p.border_control), StrokeKind::Inside);
                            }
                            if ir.clicked() {
                                self.selected_session_id = Some(s.id);
                                self.confirm_delete_id = None;
                                ctx.client.send(UiCmd::LoadSessionDetail(s.id));
                            }
                        }
                        ui.add_space(5.0);
                    }
                });
        });
    }

    fn render_detail(&mut self, ui: &mut Ui, ctx: &mut UiViewCtx<'_>) {
        let p = ctx.palette;
        let detail = match (&ctx.state.selected_detail, self.selected_session_id) {
            (Some(d), Some(sel)) if d.summary.id == sel => Some(d.as_ref()),
            _ => None,
        };
        let Some(detail) = detail else {
            miuix_card(ui, p, Margin::same(20), |ui| {
                ui.set_min_height(280.0);
                ui.vertical_centered(|ui| {
                    ui.add_space(70.0);
                    ui.label(RichText::new("选择一条历史会话查看完整性能报告").font(bold_font(14.0)).color(p.text_secondary));
                    ui.add_space(4.0);
                    ui.label(RichText::new("报告包含帧率摘要、硬件负载、帧时间分布与多指标曲线").font(regular_font(11.0)).color(p.text_tertiary));
                });
            });
            return;
        };

        if self.compare_mode {
            if let (Some(det_b), Some(bid)) = (&ctx.state.compare_detail, self.compare_b_id) {
                if det_b.summary.id == bid && bid != detail.summary.id {
                    let (swap, exit) = render_compare_view(ui, p, detail, det_b.as_ref(), &mut self.compare_metric);
                    if swap {
                        let a_id = detail.summary.id;
                        self.selected_session_id = Some(bid);
                        self.compare_b_id = Some(a_id);
                        ctx.client.send(UiCmd::LoadSessionDetail(bid));
                        ctx.client.send(UiCmd::LoadCompareDetail(a_id));
                    }
                    if exit {
                        self.compare_mode = false;
                    }
                    return;
                }
            }
        }

        let sum = &detail.summary;
        let samples = &detail.samples;
        let stats = ReportStats::compute(sum, samples);
        let export_dir = wg_core::config::AppConfig::default_data_dir().join("exports");

        // ---- Report header -------------------------------------------------------------
        miuix_card(ui, p, Margin::symmetric(16, 12), |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(&sum.exe_name).font(bold_font(18.0)).color(p.text_primary));
                miuix_badge(ui, sum.render_api.as_str(), p.primary_text, p.primary_soft);
                if sum.is_benchmark {
                    miuix_badge(ui, "BENCH", p.status_danger_text, p.status_danger_soft);
                }
                if sum.is_mock {
                    miuix_badge(ui, "模拟数据", p.status_warn_text, p.status_warn_soft);
                }
                miuix_badge(ui, end_reason_label(sum.end_reason), p.status_ok_text, p.status_ok_soft);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if self.confirm_delete_id == Some(sum.id) {
                        if miuix_button(ui, p, "取消", Vec2::new(44.0, 26.0), ButtonTone::Secondary, ButtonShape::Pill, true).clicked() {
                            self.confirm_delete_id = None;
                        }
                        if miuix_button(ui, p, "确认删除", Vec2::new(68.0, 26.0), ButtonTone::DangerSolid, ButtonShape::Pill, true).clicked() {
                            ctx.client.send(UiCmd::DeleteSession(sum.id));
                            self.confirm_delete_id = None;
                            self.selected_session_id = None;
                        }
                    } else {
                        if miuix_button(ui, p, "删除", Vec2::new(46.0, 26.0), ButtonTone::Danger, ButtonShape::Pill, true).clicked() {
                            self.confirm_delete_id = Some(sum.id);
                        }
                        if miuix_button(ui, p, "JSON", Vec2::new(50.0, 26.0), ButtonTone::Secondary, ButtonShape::Pill, true).clicked() {
                            ctx.client.send(UiCmd::ExportSession {
                                session_id: sum.id,
                                format: ExportFormat::Json,
                                output_path: export_dir.join(format!("session_{}.json", sum.id)).to_string_lossy().to_string(),
                            });
                        }
                        if miuix_button(ui, p, "CSV", Vec2::new(46.0, 26.0), ButtonTone::Secondary, ButtonShape::Pill, true).clicked() {
                            ctx.client.send(UiCmd::ExportSession {
                                session_id: sum.id,
                                format: ExportFormat::Csv,
                                output_path: export_dir.join(format!("session_{}.csv", sum.id)).to_string_lossy().to_string(),
                            });
                        }
                        if miuix_button(ui, p, "A/B 对比", Vec2::new(72.0, 26.0), ButtonTone::Tonal, ButtonShape::Pill, true).clicked() {
                            if let Some(bid) = self.compare_b_id.filter(|&b| b != sum.id) {
                                self.compare_mode = true;
                                ctx.client.send(UiCmd::LoadCompareDetail(bid));
                            } else {
                                (ctx.toast_fn)("请从左侧列表点击另一场次的「设 B」开始对比".to_string(), false);
                            }
                        }
                    }
                });
            });
            ui.add_space(4.0);
            let started = DateTime::from_timestamp(sum.start_time_unix, 0)
                .map(|t| t.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S").to_string())
                .unwrap_or_else(|| "--".into());
            ui.label(
                RichText::new(format!(
                    "开始于 {started}  ·  时长 {}  ·  PID {}  ·  共 {} 个采样点",
                    format_duration(sum.duration_secs),
                    sum.pid,
                    samples.len()
                ))
                .font(regular_font(10.5))
                .color(p.text_tertiary),
            );
        });
        ui.add_space(10.0);

        // ---- KPI tiles -----------------------------------------------------------------
        let avg_ft = if stats.avg_ft > 0.0 { stats.avg_ft } else if sum.avg_fps > 0.0 { 1000.0 / sum.avg_fps } else { 0.0 };
        let fps_col = if sum.avg_fps >= 60.0 { p.status_ok_text } else if sum.avg_fps >= 30.0 { p.status_warn_text } else { p.status_danger_text };
        miuix_card(ui, p, Margin::symmetric(12, 10), |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
                let w = ((ui.available_width() - 5.0 * 8.0 - 1.0) / 6.0).floor().max(72.0);
                kpi_tile(ui, p, w, "平均帧率", &format!("{:.1}", sum.avg_fps), "FPS", fps_col);
                kpi_tile(ui, p, w, "1% Low 帧", &format!("{:.1}", sum.fps_1_low), "FPS", p.primary_text);
                kpi_tile(ui, p, w, "0.1% Low 帧", &format!("{:.1}", sum.fps_01_low), "FPS", p.text_primary);
                kpi_tile(ui, p, w, "最高帧率", &format!("{:.1}", sum.max_fps), "FPS", p.status_ok_text);
                kpi_tile(ui, p, w, "最低帧率", &format!("{:.1}", sum.min_fps), "FPS", p.status_warn_text);
                kpi_tile(ui, p, w, "平均帧时间", &format!("{avg_ft:.2}"), "ms", p.text_primary);
            });
        });
        ui.add_space(10.0);

        // ---- Chart card ----------------------------------------------------------------
        miuix_card(ui, p, Margin::same(14), |ui| {
            ui.horizontal_wrapped(|ui| {
                miuix_section_header(ui, p, "性能曲线", None);
                let opts = [
                    ("帧率", ChartTab::Fps),
                    ("帧时间", ChartTab::FrameTime),
                    ("硬件占用", ChartTab::Usage),
                    ("温度与功耗", ChartTab::Thermal),
                ];
                let mut cur = self.chart_tab;
                miuix_segmented(ui, p, "history_chart_tab", &opts, &mut cur);
                self.chart_tab = cur;
            });
            ui.add_space(8.0);
            if samples.len() < 2 {
                miuix_inset_box(ui, p, Margin::same(14), |ui| {
                    ui.set_min_height(200.0);
                    ui.centered_and_justified(|ui| {
                        ui.label(RichText::new("采样点不足，至少需要 2 个样本才能绘制曲线").font(regular_font(12.0)).color(p.text_tertiary));
                    });
                });
            } else {
                let series = match self.chart_tab {
                    ChartTab::Fps => vec![
                        ChartSeries::new("平均帧率", p.status_ok_text, samples, |s| Some(s.fps), true, "FPS", 1),
                        ChartSeries::new("1% Low", p.primary_accent, samples, |s| Some(s.fps_1_low), false, "FPS", 1),
                    ],
                    ChartTab::FrameTime => vec![
                        ChartSeries::new("帧时间", p.frametime_accent, samples, |s| Some(s.frame_time_ms), true, "ms", 2),
                    ],
                    ChartTab::Usage => vec![
                        ChartSeries::new("CPU 占用", p.primary_accent, samples, |s| Some(s.cpu_usage_pct), true, "%", 1),
                        ChartSeries::new("GPU 占用", p.status_ok_text, samples, |s| Some(s.gpu_usage_pct), false, "%", 1),
                    ],
                    ChartTab::Thermal => vec![
                        ChartSeries::new("CPU 温度", p.status_danger_text, samples, |s| s.cpu_temp_c, false, "°C", 1),
                        ChartSeries::new("GPU 温度", p.status_warn_text, samples, |s| s.gpu_temp_c, false, "°C", 1),
                        ChartSeries::new("CPU 功耗", Color32::from_rgb(0x8B, 0x5C, 0xF6), samples, |s| s.cpu_power_w, false, "W", 1).right_axis_dashed(),
                        ChartSeries::new("GPU 功耗", Color32::from_rgb(0x06, 0xB6, 0xD4), samples, |s| s.gpu_power_w, false, "W", 1).right_axis_dashed(),
                    ],
                };
                draw_line_chart(ui, p, samples, &series, 262.0);
                ui.add_space(10.0);

                // Always-on secondary context: distinct frametime accent + thermals.
                let mini = ui.available_width() >= 620.0;
                let draw_mini_ft = |ui: &mut Ui| {
                    let s = [ChartSeries::new("帧时间", p.frametime_accent, samples, |r| Some(r.frame_time_ms), true, "ms", 2)];
                    ui.label(RichText::new("帧时间 · ms").font(bold_font(11.0)).color(p.text_secondary));
                    ui.add_space(4.0);
                    draw_line_chart(ui, p, samples, &s, 132.0);
                };
                let draw_mini_temp = |ui: &mut Ui| {
                    let s = [
                        ChartSeries::new("CPU 温度", p.status_danger_text, samples, |r| r.cpu_temp_c, false, "°C", 1),
                        ChartSeries::new("GPU 温度", p.status_warn_text, samples, |r| r.gpu_temp_c, false, "°C", 1),
                    ];
                    ui.label(RichText::new("温度走势 · °C").font(bold_font(11.0)).color(p.text_secondary));
                    ui.add_space(4.0);
                    draw_line_chart(ui, p, samples, &s, 132.0);
                };
                if mini {
                    ui.columns(2, |cols| {
                        draw_mini_ft(&mut cols[0]);
                        draw_mini_temp(&mut cols[1]);
                    });
                } else {
                    draw_mini_ft(ui);
                    ui.add_space(8.0);
                    draw_mini_temp(ui);
                }
            }
        });
        ui.add_space(10.0);

        // ---- 4-bucket frame-time distribution histogram --------------------------------
        let fts: Vec<f32> = samples.iter().map(|s| s.frame_time_ms).collect();
        let hist = compute_frametime_histogram(&fts);
        miuix_card(ui, p, Margin::same(14), |ui| {
            miuix_section_header(ui, p, "4 区间帧时间分布直方图", Some(&format!("共 {} 帧", hist.total())));
            ui.add_space(8.0);
            draw_frametime_histogram(ui, p, &hist, None);
        });
        ui.add_space(10.0);

        // ---- Insights + detailed statistics (equal height) -----------------------------
        let insights = build_insights(sum, &stats);
        ui.columns(2, |cols| {
            miuix_card_min_height(&mut cols[0], p, Margin::same(14), 286.0, |ui| {
                miuix_section_header(ui, p, "报告解读", None);
                ui.add_space(8.0);
                for (col, text) in &insights {
                    ui.horizontal_wrapped(|ui| {
                        let (dot_rect, _) = ui.allocate_exact_size(Vec2::new(12.0, 18.0), Sense::hover());
                        ui.painter().circle_filled(dot_rect.center(), 3.0, *col);
                        ui.add(egui::Label::new(RichText::new(text).font(regular_font(11.5)).color(p.text_secondary)).wrap());
                    });
                    ui.add_space(6.0);
                }
            });
            miuix_card_min_height(&mut cols[1], p, Margin::same(14), 286.0, |ui| {
                miuix_section_header(ui, p, "详细数据", None);
                ui.add_space(6.0);
                let frame_rows: Vec<(&str, String)> = vec![
                    ("平均帧率", format!("{:.1} FPS", sum.avg_fps)),
                    ("1% Low / 0.1% Low", format!("{:.1} / {:.1} FPS", sum.fps_1_low, sum.fps_01_low)),
                    ("最高 / 最低帧率", format!("{:.1} / {:.1} FPS", sum.max_fps, sum.min_fps)),
                    ("帧时间 平均 / P95 / P99", format!("{:.2} / {:.2} / {:.2} ms", stats.avg_ft, stats.p95_ft, stats.p99_ft)),
                    ("卡顿次数 (>33.3ms)", format!("{} 次 · {:.1}%", stats.stutters, stats.stutter_pct)),
                ];
                stat_group(ui, p, "帧率表现", &frame_rows);
                ui.add_space(6.0);
                let hw_rows: Vec<(&str, String)> = vec![
                    ("CPU 平均 / 峰值占用", format!("{:.1}% / {:.1}%", stats.avg_cpu, stats.max_cpu)),
                    ("CPU 平均 / 峰值温度", format!("{} / {}", fmt_temp(stats.avg_cpu_temp), fmt_temp(stats.max_cpu_temp))),
                    ("CPU 平均 / 峰值功耗", format!("{} / {}", fmt_opt(stats.avg_cpu_power, " W", 1), fmt_opt(stats.max_cpu_power, " W", 1))),
                    ("CPU 平均频率", fmt_clock(stats.avg_cpu_clock)),
                    ("GPU 平均 / 峰值占用", format!("{:.1}% / {:.1}%", stats.avg_gpu, stats.max_gpu)),
                    ("GPU 平均 / 峰值温度", format!("{} / {}", fmt_temp(stats.avg_gpu_temp), fmt_temp(stats.max_gpu_temp))),
                    ("GPU 平均 / 峰值功耗", format!("{} / {}", fmt_opt(stats.avg_gpu_power, " W", 1), fmt_opt(stats.max_gpu_power, " W", 1))),
                    ("GPU 平均频率", stats.avg_gpu_clock.map(fmt_clock).unwrap_or_else(|| "--".into())),
                    ("显存 / 内存 峰值占用", format!("{:.0} MB / {:.0} MB", stats.peak_vram_mb, stats.peak_ram_mb)),
                ];
                stat_group(ui, p, "硬件负载", &hw_rows);
            });
        });
    }
}

fn kpi_tile(ui: &mut Ui, p: &MiuixPalette, w: f32, label: &str, value: &str, unit: &str, accent: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 62.0), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(RADIUS_INNER), p.bg_inset);
    painter.rect_stroke(rect, CornerRadius::same(RADIUS_INNER), Stroke::new(1.0_f32, p.border_hairline), StrokeKind::Inside);
    let lp = Pos2::new(rect.left() + 10.0, rect.top() + 15.0);
    let lg = truncate_galley(&painter, label, regular_font(10.0), p.text_tertiary, (rect.width() - 20.0).max(20.0));
    painter.galley(lp - Vec2::new(0.0, lg.size().y * 0.5), lg, p.text_tertiary);
    let vp = Pos2::new(rect.left() + 10.0, rect.top() + 42.0);
    let vg = painter.layout_no_wrap(value.to_string(), mono_font(22.0), accent);
    let vw = vg.size().x;
    painter.galley(vp - Vec2::new(0.0, vg.size().y * 0.5), vg, accent);
    let ug = painter.layout_no_wrap(unit.to_string(), regular_font(10.0), p.text_tertiary);
    if 10.0 + vw + 4.0 + ug.size().x <= rect.width() - 6.0 {
        painter.galley(Pos2::new(vp.x + vw + 4.0, vp.y + 3.0 - ug.size().y * 0.5), ug, p.text_tertiary);
    }
}

fn truncate_galley(painter: &egui::Painter, text: &str, font: egui::FontId, color: Color32, max_w: f32) -> std::sync::Arc<egui::Galley> {
    let full = painter.layout_no_wrap(text.to_string(), font.clone(), color);
    if full.size().x <= max_w {
        return full;
    }
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let candidate = format!("{}…", chars.iter().collect::<String>());
        let g = painter.layout_no_wrap(candidate, font.clone(), color);
        if g.size().x <= max_w {
            return g;
        }
    }
    painter.layout_no_wrap("…".to_string(), font, color)
}

fn stat_group(ui: &mut Ui, p: &MiuixPalette, title: &str, rows: &[(&str, String)]) {
    ui.label(RichText::new(title).font(bold_font(11.5)).color(p.primary_text));
    ui.add_space(3.0);
    for (label, value) in rows {
        ui.horizontal(|ui| {
            ui.label(RichText::new(*label).font(regular_font(11.0)).color(p.text_secondary));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new(value).font(mono_font(11.0)).color(p.text_primary));
            });
        });
        ui.add_space(1.0);
    }
}

fn build_insights(sum: &SessionSummary, st: &ReportStats) -> Vec<(Color32, String)> {
    let mut out: Vec<(Color32, String)> = Vec::new();
    let ok = Color32::from_rgb(0x16, 0xA3, 0x60);
    let warn = Color32::from_rgb(0xDF, 0x80, 0x12);
    let bad = Color32::from_rgb(0xD9, 0x36, 0x3E);
    let info = Color32::from_rgb(0x34, 0x82, 0xFF);

    let (c, verdict) = if sum.avg_fps >= 120.0 {
        (ok, "高刷流畅")
    } else if sum.avg_fps >= 60.0 {
        (ok, "流畅")
    } else if sum.avg_fps >= 30.0 {
        (warn, "基本可玩，建议降低画质")
    } else {
        (bad, "帧率偏低，体验明显卡顿")
    };
    out.push((c, format!("平均帧率 {:.1} FPS · {verdict}", sum.avg_fps)));

    let stab = if sum.avg_fps > 0.0 { sum.fps_1_low / sum.avg_fps } else { 0.0 };
    let (c, s) = if stab >= 0.85 {
        (ok, "稳定性优秀")
    } else if stab >= 0.7 {
        (ok, "稳定性良好")
    } else if stab >= 0.5 {
        (warn, "存在一定波动")
    } else {
        (bad, "波动较大，建议检查后台占用或功耗限制")
    };
    out.push((c, format!("1% Low 为平均帧率的 {:.0}% · {s}", stab * 100.0)));

    if st.avg_ft > 0.0 {
        let (c, s) = if st.stutters == 0 {
            (ok, "全程无超过 33.3ms 的卡顿帧")
        } else if st.stutter_pct <= 1.0 {
            (warn, "偶发卡顿帧，可留意峰值出现时段")
        } else {
            (bad, "卡顿帧占比较高")
        };
        out.push((c, format!("检测到 {} 次卡顿（占 {:.1}%）· {s}", st.stutters, st.stutter_pct)));
    }

    out.push((
        info,
        format!(
            "CPU 平均占用 {:.1}%、峰值 {:.1}%；最高温度 {}{}",
            st.avg_cpu,
            st.max_cpu,
            fmt_temp(st.max_cpu_temp),
            st.max_cpu_power.map(|w| format!("，峰值功耗 {w:.1}W")).unwrap_or_default()
        ),
    ));
    let gpu_power = st
        .max_gpu_power
        .map(|w| format!("，峰值功耗 {w:.1}W"))
        .unwrap_or_default();
    out.push((
        Color32::from_rgb(0x16, 0xA3, 0x60),
        format!(
            "GPU 平均占用 {:.1}%、峰值 {:.1}%；最高温度 {}{}；显存峰值 {:.0} MB",
            st.avg_gpu, st.max_gpu, fmt_temp(st.max_gpu_temp), gpu_power, st.peak_vram_mb
        ),
    ));
    if st.peak_ram_mb > 0.0 {
        out.push((
            info,
            format!("系统内存峰值占用 {:.1} GB · 全程 {} 个采样点", st.peak_ram_mb / 1024.0, sum.sample_count),
        ));
    }
    out
}
