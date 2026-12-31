use chrono::{DateTime, Local};
use eframe::egui::{self, CornerRadius, Frame, Margin, RichText, ScrollArea, Sense, Stroke, Ui, Vec2};
use wg_core::config::AppConfig;
use wg_core::model::{ExportFormat, SessionEndReason};

use super::charts::draw_session_multi_chart;
use super::client::UiCmd;
use super::theme::{
    bold_font, format_duration, mono_font, regular_font, HISTORY_CARD_MIN_H, RADIUS_INNER,
};
use super::widgets::{
    miuix_badge, miuix_button, miuix_card_min_height, miuix_inset_box, miuix_section_header,
    ButtonShape, ButtonTone,
};
use super::UiViewCtx;

#[derive(Debug, Default)]
pub struct HistoryPage {
    selected_session_id: Option<i64>,
    confirm_delete_id: Option<i64>,
    confirm_clear_all: bool,
}

impl HistoryPage {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn render(&mut self, ui: &mut Ui, ctx: &mut UiViewCtx<'_>) {
        let avail = ui.available_width();
        if avail >= 720.0 {
            ui.columns(2, |cols| {
                self.render_list(&mut cols[0], ctx);
                self.render_detail(&mut cols[1], ctx);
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
        miuix_card_min_height(ui, p, Margin::same(16), HISTORY_CARD_MIN_H, |ui| {
            ui.horizontal(|ui| {
                miuix_section_header(
                    ui,
                    p,
                    "历史游戏会话",
                    Some(&format!("{} 条", state.sessions.len())),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if miuix_button(
                        ui,
                        p,
                        "刷新",
                        Vec2::new(54.0, 26.0),
                        ButtonTone::Tonal,
                        ButtonShape::Pill,
                        true,
                    )
                    .clicked()
                    {
                        ctx.client.send(UiCmd::RefreshSessions);
                    }
                    if !state.sessions.is_empty() {
                        if self.confirm_clear_all {
                            if miuix_button(ui, p, "取消", Vec2::new(48.0, 26.0), ButtonTone::Secondary, ButtonShape::Pill, true).clicked() {
                                self.confirm_clear_all = false;
                            }
                            if miuix_button(ui, p, "确认清空", Vec2::new(72.0, 26.0), ButtonTone::DangerSolid, ButtonShape::Pill, true).clicked() {
                                ctx.client.send(UiCmd::CleanupCache {
                                    clear_logs: false,
                                    vacuum_db: false,
                                    clear_history: true,
                                    prune_keep_latest: None,
                                });
                                self.confirm_clear_all = false;
                                self.selected_session_id = None;
                            }
                        } else if miuix_button(ui, p, "清空全部历史", Vec2::new(92.0, 26.0), ButtonTone::Danger, ButtonShape::Pill, true).clicked() {
                            self.confirm_clear_all = true;
                        }
                    }
                });
            });
            ui.add_space(8.0);
            if state.sessions.is_empty() {
                Frame::new()
                    .fill(p.bg_inset)
                    .stroke(Stroke::new(1.0_f32, p.border_hairline))
                    .corner_radius(CornerRadius::same(RADIUS_INNER))
                    .inner_margin(Margin::same(16))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.set_min_height(436.0);
                        ui.centered_and_justified(|ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(
                                        "暂无历史记录。\n运行白名单或自动识别的游戏，或前往「设置与更新 -> 常规与外观」启动模拟会话。",
                                    )
                                    .font(regular_font(12.0))
                                    .color(p.text_tertiary),
                                )
                                .wrap(),
                            );
                        });
                    });
                return;
            }

            ScrollArea::vertical()
                .id_salt("history_list_scroll")
                .max_height(468.0)
                .show(ui, |ui| {
                    for s in &state.sessions {
                        let selected = self.selected_session_id == Some(s.id);
                        let dt = DateTime::from_timestamp(s.start_time_unix, 0)
                            .map(|t| t.with_timezone(&Local).format("%m-%d %H:%M").to_string())
                            .unwrap_or_else(|| "-".into());
                        let reason_label = match s.end_reason {
                            Some(SessionEndReason::ProcessExited) => "进程退出",
                            Some(SessionEndReason::UserStopped) => "手动停止",
                            Some(SessionEndReason::AppShutdown) => "程序关闭",
                            Some(SessionEndReason::RecoveredAfterCrash) => "崩溃恢复",
                            Some(SessionEndReason::IdleTimeout) => "空闲结束",
                            None => "进行中",
                        };
                        let fill = if selected { p.primary_soft } else { p.bg_inset };
                        let stroke = if selected { p.primary_accent } else { p.border_hairline };
                        let resp = Frame::new()
                            .fill(fill)
                            .stroke(Stroke::new(1.0_f32, stroke))
                            .corner_radius(CornerRadius::same(RADIUS_INNER))
                            .inner_margin(Margin::symmetric(12, 9))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                RichText::new(dt)
                                                    .font(mono_font(10.5))
                                                    .color(p.text_tertiary),
                                            );
                                            if s.is_mock {
                                                miuix_badge(ui, "模拟", p.primary_text, p.primary_soft);
                                            }
                                            ui.with_layout(
                                                egui::Layout::left_to_right(egui::Align::Center),
                                                |ui| {
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(&s.exe_name)
                                                                .font(bold_font(12.5))
                                                                .color(if selected {
                                                                    p.primary_text
                                                                } else {
                                                                    p.text_primary
                                                                }),
                                                        )
                                                        .truncate(),
                                                    );
                                                },
                                            );
                                        },
                                    );
                                });
                                ui.add_space(2.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!(
                                            "时长 {} · 均帧 {:.1} · 1%L {:.1} · 0.1%L {:.1} · {} · {} 点",
                                            format_duration(s.duration_secs),
                                            s.avg_fps,
                                            s.fps_1_low,
                                            s.fps_01_low,
                                            reason_label,
                                            s.sample_count
                                        ))
                                        .font(mono_font(10.5))
                                        .color(p.text_secondary),
                                    )
                                    .truncate(),
                                );
                            })
                            .response;
                        if ui
                            .interact(resp.rect, ui.id().with(("sess", s.id)), Sense::click())
                            .clicked()
                        {
                            self.selected_session_id = Some(s.id);
                            self.confirm_delete_id = None;
                            ctx.client.send(UiCmd::LoadSessionDetail(s.id));
                        }
                        ui.add_space(6.0);
                    }
                });
        });
    }

    fn render_detail(&mut self, ui: &mut Ui, ctx: &UiViewCtx<'_>) {
        let p = ctx.palette;
        let state = ctx.state;
        miuix_card_min_height(ui, p, Margin::same(16), HISTORY_CARD_MIN_H, |ui| {
            miuix_section_header(ui, p, "会话详情与多指标曲线", None);
            ui.add_space(8.0);
            if let Some(ref detail) = state.selected_detail {
                let sum = &detail.summary;
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(&sum.exe_name)
                            .font(bold_font(15.5))
                            .color(p.text_primary),
                    );
                    miuix_badge(ui, sum.render_api.as_str(), p.primary_text, p.primary_soft);
                });
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                    let export_dir = AppConfig::default_data_dir().join("exports");
                    if miuix_button(
                        ui,
                        p,
                        "导出 CSV",
                        Vec2::new(78.0, 28.0),
                        ButtonTone::Secondary,
                        ButtonShape::Rounded,
                        true,
                    )
                    .clicked()
                    {
                        let out = export_dir.join(format!("session_{}.csv", sum.id));
                        ctx.client.send(UiCmd::ExportSession {
                            session_id: sum.id,
                            format: ExportFormat::Csv,
                            output_path: out.to_string_lossy().to_string(),
                        });
                    }
                    if miuix_button(
                        ui,
                        p,
                        "导出 JSON",
                        Vec2::new(82.0, 28.0),
                        ButtonTone::Secondary,
                        ButtonShape::Rounded,
                        true,
                    )
                    .clicked()
                    {
                        let out = export_dir.join(format!("session_{}.json", sum.id));
                        ctx.client.send(UiCmd::ExportSession {
                            session_id: sum.id,
                            format: ExportFormat::Json,
                            output_path: out.to_string_lossy().to_string(),
                        });
                    }

                    if self.confirm_delete_id == Some(sum.id) {
                        if miuix_button(
                            ui,
                            p,
                            "确认删除",
                            Vec2::new(76.0, 28.0),
                            ButtonTone::DangerSolid,
                            ButtonShape::Pill,
                            true,
                        )
                        .clicked()
                        {
                            ctx.client.send(UiCmd::DeleteSession(sum.id));
                            self.confirm_delete_id = None;
                            self.selected_session_id = None;
                        }
                        if miuix_button(
                            ui,
                            p,
                            "取消",
                            Vec2::new(56.0, 28.0),
                            ButtonTone::Secondary,
                            ButtonShape::Pill,
                            true,
                        )
                        .clicked()
                        {
                            self.confirm_delete_id = None;
                        }
                    } else if miuix_button(
                        ui,
                        p,
                        "删除会话",
                        Vec2::new(76.0, 28.0),
                        ButtonTone::Danger,
                        ButtonShape::Pill,
                        true,
                    )
                    .clicked()
                    {
                        self.confirm_delete_id = Some(sum.id);
                    }
                });
                ui.add_space(8.0);
                let avg_peak = |vals: Vec<f32>| -> String {
                    if vals.is_empty() {
                        "--".to_string()
                    } else {
                        let sum: f32 = vals.iter().copied().sum();
                        let peak = vals.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                        format!("{:.1}/{:.1}", sum / vals.len() as f32, peak)
                    }
                };
                let cpu_t = avg_peak(detail.samples.iter().filter_map(|s| s.cpu_temp_c).collect());
                let cpu_p = avg_peak(detail.samples.iter().filter_map(|s| s.cpu_power_w).collect());
                let gpu_t = avg_peak(detail.samples.iter().filter_map(|s| s.gpu_temp_c).collect());
                let gpu_p = avg_peak(detail.samples.iter().filter_map(|s| s.gpu_power_w).collect());
                miuix_inset_box(ui, p, Margin::symmetric(10, 8), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(12.0, 4.0);
                        for (lbl, val, col) in [
                            ("均帧", format!("{:.1}", sum.avg_fps), p.status_ok_text),
                            ("1% Low", format!("{:.1}", sum.fps_1_low), p.primary_text),
                            ("0.1% Low", format!("{:.1}", sum.fps_01_low), p.text_primary),
                            ("时长", format_duration(sum.duration_secs), p.text_primary),
                            ("CPU 温/功", format!("{cpu_t}°C · {cpu_p}W"), p.p_core_text),
                            ("GPU 温/功", format!("{gpu_t}°C · {gpu_p}W"), p.status_ok_text),
                        ] {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.label(RichText::new(lbl).font(regular_font(10.0)).color(p.text_tertiary));
                                ui.label(RichText::new(val).font(mono_font(11.0)).strong().color(col));
                            });
                        }
                    });
                });
                ui.add_space(10.0);
                draw_session_multi_chart(ui, p, &detail.samples, 302.0);
            } else {
                Frame::new()
                    .fill(p.bg_inset)
                    .stroke(Stroke::new(1.0_f32, p.border_hairline))
                    .corner_radius(CornerRadius::same(RADIUS_INNER))
                    .inner_margin(Margin::same(16))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.set_min_height(436.0);
                        ui.centered_and_justified(|ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(
                                        "请在左侧列表中选择一个历史会话，\n查看多指标时间曲线与 CSV/JSON 导出。",
                                    )
                                    .font(regular_font(12.0))
                                    .color(p.text_tertiary),
                                )
                                .wrap(),
                            );
                        });
                    });
            }
        });
    }
}
