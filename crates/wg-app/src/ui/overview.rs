use std::collections::VecDeque;

use eframe::egui::{self, Margin, RichText, ScrollArea, Ui, Vec2};
use wg_core::model::{EtwStatus, MetricsSnapshot};

use super::charts::{draw_core_bars, draw_frametime_chart, draw_sparkline, SparklineMeta};
use super::client::UiCmd;
use super::theme::{
    bold_font, format_duration, format_speed_kb, fps_color, mono_font, regular_font, temp_colors,
    FPS_HERO_H, OVERVIEW_BOTTOM_CARD_H, OVERVIEW_TOP_CARD_H,
};
use super::widgets::{
    miuix_badge, miuix_button, miuix_card, miuix_card_min_height, miuix_compact_metric,
    miuix_divider, miuix_inset_box, miuix_progress_bar, miuix_section_header, miuix_source_badge,
    miuix_status_chip, ButtonShape, ButtonTone,
};
use super::UiViewCtx;

const SPARKLINE_CAP: usize = 60;

fn push_ring(buf: &mut VecDeque<f32>, value: f32) {
    let clean = if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    };
    if buf.len() >= SPARKLINE_CAP {
        buf.pop_front();
    }
    buf.push_back(clean);
}

#[derive(Debug, Default)]
pub struct OverviewPage {
    last_snapshot_ts_ms: i64,
    cpu_history: VecDeque<f32>,
    gpu_history: VecDeque<f32>,
    ram_history: VecDeque<f32>,
    net_down_history: VecDeque<f32>,
    disk_rw_history: VecDeque<f32>,
}

impl OverviewPage {
    pub fn new() -> Self {
        Self {
            last_snapshot_ts_ms: 0,
            cpu_history: VecDeque::with_capacity(SPARKLINE_CAP),
            gpu_history: VecDeque::with_capacity(SPARKLINE_CAP),
            ram_history: VecDeque::with_capacity(SPARKLINE_CAP),
            net_down_history: VecDeque::with_capacity(SPARKLINE_CAP),
            disk_rw_history: VecDeque::with_capacity(SPARKLINE_CAP),
        }
    }

    pub fn is_in_game_view(snap: &MetricsSnapshot) -> bool {
        snap.active_session.is_some() || (snap.fps.fps.is_finite() && snap.fps.fps > 0.0)
    }

    pub fn record_snapshot(&mut self, snap: &MetricsSnapshot) {
        if snap.timestamp_unix_ms <= 0 || snap.timestamp_unix_ms == self.last_snapshot_ts_ms {
            return;
        }
        self.last_snapshot_ts_ms = snap.timestamp_unix_ms;
        push_ring(&mut self.cpu_history, snap.cpu.total_usage_pct);
        let gpu_pct = snap
            .gpus
            .iter()
            .find(|g| !g.is_virtual)
            .or_else(|| snap.gpus.first())
            .map_or(0.0, |g| g.usage_pct);
        push_ring(&mut self.gpu_history, gpu_pct);
        push_ring(&mut self.ram_history, snap.memory.usage_pct);
        let net_down: f32 = snap.network.iter().map(|n| n.download_kb_s.max(0.0)).sum();
        push_ring(&mut self.net_down_history, net_down);
        let disk_rw: f32 = snap
            .disks
            .iter()
            .map(|d| d.read_mb_s.max(0.0) + d.write_mb_s.max(0.0))
            .sum();
        push_ring(&mut self.disk_rw_history, disk_rw);
    }

    pub fn render(&self, ui: &mut Ui, ctx: &mut UiViewCtx<'_>) {
        let snap = &ctx.state.snapshot;
        let in_game = Self::is_in_game_view(snap);
        let avail = ui.available_width();

        if in_game {
            self.render_game_status_bar(ui, ctx);
            ui.add_space(10.0);
            self.render_fps_hero(ui, ctx);
            ui.add_space(10.0);
        } else {
            self.render_idle_status_bar(ui, ctx);
            ui.add_space(10.0);
        }

        // 3 equal-height hardware summary cards with 60-pt axis-free sparklines.
        let cpu_slice: Vec<f32> = self.cpu_history.iter().copied().collect();
        let gpu_slice: Vec<f32> = self.gpu_history.iter().copied().collect();
        let ram_slice: Vec<f32> = self.ram_history.iter().copied().collect();
        let net_slice: Vec<f32> = self.net_down_history.iter().copied().collect();
        let disk_slice: Vec<f32> = self.disk_rw_history.iter().copied().collect();

        if avail >= 760.0 {
            ui.columns(3, |cols| {
                self.render_cpu_summary_card(&mut cols[0], ctx, &cpu_slice, in_game);
                self.render_gpu_summary_card(&mut cols[1], ctx, &gpu_slice, in_game);
                self.render_ram_summary_card(&mut cols[2], ctx, &ram_slice, in_game);
            });
        } else {
            self.render_cpu_summary_card(ui, ctx, &cpu_slice, in_game);
            ui.add_space(10.0);
            self.render_gpu_summary_card(ui, ctx, &gpu_slice, in_game);
            ui.add_space(10.0);
            self.render_ram_summary_card(ui, ctx, &ram_slice, in_game);
        }

        ui.add_space(10.0);

        let bottom_h = if in_game {
            232.0
        } else {
            OVERVIEW_BOTTOM_CARD_H
        };
        if avail >= 720.0 {
            ui.columns(2, |cols| {
                self.render_pe_cores_card(&mut cols[0], ctx, bottom_h);
                self.render_disk_net_card(&mut cols[1], ctx, &disk_slice, &net_slice, bottom_h);
            });
        } else {
            self.render_pe_cores_card(ui, ctx, bottom_h);
            ui.add_space(10.0);
            self.render_disk_net_card(ui, ctx, &disk_slice, &net_slice, bottom_h);
        }
    }

    fn render_idle_status_bar(&self, ui: &mut Ui, ctx: &UiViewCtx<'_>) {
        let p = ctx.palette;
        let snap = &ctx.state.snapshot;
        let diag = &snap.diagnostics;
        let needs_admin =
            !diag.is_elevated || matches!(snap.etw_status, EtwStatus::AccessDeniedNeedsAdmin);

        miuix_card(ui, p, Margin::symmetric(14, 7), |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);
                let (label, dot, fg, bg) = if needs_admin {
                    (
                        "游戏待机 · ETW 需管理员提权",
                        p.status_warn,
                        p.status_warn_text,
                        p.status_warn_soft,
                    )
                } else if matches!(snap.etw_status, EtwStatus::Active) {
                    (
                        "游戏待机 · ETW 就绪",
                        p.status_ok,
                        p.status_ok_text,
                        p.status_ok_soft,
                    )
                } else if matches!(snap.etw_status, EtwStatus::Failed(_)) {
                    (
                        "游戏待机 · ETW 异常",
                        p.status_danger,
                        p.status_danger_text,
                        p.status_danger_soft,
                    )
                } else {
                    (
                        "游戏待机 · ETW 未运行",
                        p.text_tertiary,
                        p.text_secondary,
                        p.bg_elevated,
                    )
                };
                miuix_status_chip(ui, label, dot, fg, bg);
                miuix_source_badge(ui, p, "ETW");
                if snap.alerts.any() {
                    miuix_status_chip(
                        ui,
                        &format!("告警 · {}", snap.alerts.summary),
                        p.status_danger,
                        p.status_danger_text,
                        p.status_danger_soft,
                    );
                }
                if ctx.draft_config.reports.show_weather_location {
                    if let Some(ref w) = snap.weather {
                        miuix_badge(
                            ui,
                            &format!("{} {:.0}°C {}", w.city, w.temp_c, w.condition),
                            p.primary_text,
                            p.primary_soft,
                        );
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if snap.benchmark.active {
                        if miuix_button(
                            ui,
                            p,
                            &format!("REC {:.0}s · 停止", snap.benchmark.elapsed_secs),
                            Vec2::new(112.0, 24.0),
                            ButtonTone::DangerSolid,
                            ButtonShape::Pill,
                            true,
                        )
                        .clicked()
                        {
                            ctx.client.send(UiCmd::StopBenchmark);
                        }
                    } else if let Some(ref res) = snap.benchmark.last_result {
                        miuix_badge(
                            ui,
                            &format!("上次录帧 {:.0} FPS", res.avg_fps),
                            p.primary_text,
                            p.primary_soft,
                        );
                    }
                    miuix_badge(
                        ui,
                        &format!("采样 {}ms", ctx.draft_config.general.sample_interval_ms),
                        p.text_secondary,
                        p.bg_elevated,
                    );
                    if snap.cpu.p_core_count > 0 || snap.cpu.e_core_count > 0 {
                        miuix_badge(
                            ui,
                            &format!("P/E {}+{}", snap.cpu.p_core_count, snap.cpu.e_core_count),
                            p.text_secondary,
                            p.bg_elevated,
                        );
                    }
                });
            });
        });
    }

    fn render_game_status_bar(&self, ui: &mut Ui, ctx: &UiViewCtx<'_>) {
        let p = ctx.palette;
        let snap = &ctx.state.snapshot;
        let pm_label = snap.fps.present_mode.short_label();

        miuix_card(ui, p, Margin::symmetric(14, 7), |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);
                if let Some(ref s) = snap.active_session {
                    let prefix = if s.is_mock { "模拟 " } else { "" };
                    let chip_txt = format!("{prefix}{} · {}", s.exe_name, format_duration(s.elapsed_secs));
                    miuix_status_chip(ui, &chip_txt, p.status_ok, p.status_ok_text, p.status_ok_soft);
                } else {
                    miuix_status_chip(ui, "检测到前台帧率", p.status_ok, p.status_ok_text, p.status_ok_soft);
                }

                let api_txt = if pm_label.is_empty() {
                    snap.fps.render_api.as_str().to_string()
                } else {
                    format!("{} · {pm_label}", snap.fps.render_api.as_str())
                };
                miuix_badge(ui, &api_txt, p.primary_text, p.primary_soft);
                miuix_source_badge(ui, p, "ETW");

                if let Some(hz) = snap.fps.mouse_polling_hz {
                    miuix_badge(ui, &format!("鼠标 {hz}Hz"), p.text_secondary, p.bg_elevated);
                }
                if snap.alerts.any() {
                    miuix_status_chip(
                        ui,
                        &format!("告警 · {}", snap.alerts.summary),
                        p.status_danger,
                        p.status_danger_text,
                        p.status_danger_soft,
                    );
                }
                if ctx.draft_config.reports.show_weather_location {
                    if let Some(ref w) = snap.weather {
                        miuix_badge(
                            ui,
                            &format!("{} {:.0}°C {}", w.city, w.temp_c, w.condition),
                            p.primary_text,
                            p.primary_soft,
                        );
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if miuix_button(
                        ui,
                        p,
                        "重置 Low",
                        Vec2::new(72.0, 24.0),
                        ButtonTone::Secondary,
                        ButtonShape::Pill,
                        true,
                    )
                    .clicked()
                    {
                        ctx.client.send(UiCmd::ResetFpsLows);
                    }
                    if snap.benchmark.active {
                        if miuix_button(
                            ui,
                            p,
                            &format!("REC {:.0}s · 停止", snap.benchmark.elapsed_secs),
                            Vec2::new(112.0, 24.0),
                            ButtonTone::DangerSolid,
                            ButtonShape::Pill,
                            true,
                        )
                        .clicked()
                        {
                            ctx.client.send(UiCmd::StopBenchmark);
                        }
                    } else if miuix_button(
                        ui,
                        p,
                        "开始录帧",
                        Vec2::new(74.0, 24.0),
                        ButtonTone::Tonal,
                        ButtonShape::Pill,
                        snap.active_session.is_some(),
                    )
                    .on_hover_text("录制当前游戏帧时间基准（1% Low / P95 / P99 / 4区间直方图）")
                    .clicked()
                    {
                        ctx.client.send(UiCmd::StartBenchmark(None));
                    }
                });
            });
        });
    }

    fn render_fps_hero(&self, ui: &mut Ui, ctx: &UiViewCtx<'_>) {
        let p = ctx.palette;
        let snap = &ctx.state.snapshot;
        let colors = &ctx.draft_config.overlay.colors;
        let has_live_fps = snap.fps.fps.is_finite() && snap.fps.fps > 0.0;
        let f_col = if has_live_fps {
            fps_color(p, snap.fps.fps, colors.fps_good_threshold, colors.fps_warn_threshold)
        } else {
            p.text_tertiary
        };

        miuix_card_min_height(ui, p, Margin::symmetric(14, 12), FPS_HERO_H, |ui| {
            let avail_w = ui.available_width();
            let left_w = (avail_w * 0.48).clamp(260.0, 460.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                ui.allocate_ui_with_layout(
                    Vec2::new(left_w, 114.0),
                    egui::Layout::top_down(egui::Align::LEFT),
                    |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            let hero_text = if has_live_fps {
                                format!("{:.0}", snap.fps.fps)
                            } else {
                                "暂停".to_string()
                            };
                            ui.label(
                                RichText::new(hero_text)
                                    .font(mono_font(34.0))
                                    .strong()
                                    .color(f_col),
                            );
                            ui.vertical(|ui| {
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new("FPS")
                                        .font(bold_font(12.5))
                                        .color(p.text_secondary),
                                );
                                let sub = if has_live_fps {
                                    "当前实时帧率"
                                } else {
                                    "已切后台"
                                };
                                ui.label(
                                    RichText::new(sub)
                                        .font(regular_font(10.5))
                                        .color(p.text_tertiary),
                                );
                            });
                        });
                        ui.add_space(6.0);
                        ui.columns(3, |cols| {
                            miuix_compact_metric(
                                &mut cols[0],
                                p,
                                "1% Low",
                                &if snap.fps.fps_1_low > 0.0 {
                                    format!("{:.0}", snap.fps.fps_1_low)
                                } else {
                                    "--".into()
                                },
                                p.text_primary,
                                46.0,
                            );
                            miuix_compact_metric(
                                &mut cols[1],
                                p,
                                "0.1% Low",
                                &if snap.fps.fps_01_low > 0.0 {
                                    format!("{:.0}", snap.fps.fps_01_low)
                                } else {
                                    "--".into()
                                },
                                p.text_secondary,
                                46.0,
                            );
                            miuix_compact_metric(
                                &mut cols[2],
                                p,
                                "帧时间",
                                &if snap.fps.frame_time_ms > 0.0 {
                                    format!("{:.1}ms", snap.fps.frame_time_ms)
                                } else {
                                    "--".into()
                                },
                                p.primary_text,
                                46.0,
                            );
                        });
                    },
                );

                ui.vertical(|ui| {
                    draw_frametime_chart(ui, p, &snap.fps.frame_time_history_ms, 114.0);
                });
            });
        });
    }

    fn render_cpu_summary_card(
        &self,
        ui: &mut Ui,
        ctx: &UiViewCtx<'_>,
        history: &[f32],
        _in_game: bool,
    ) {
        let p = ctx.palette;
        let cpu = &ctx.state.snapshot.cpu;
        let colors = &ctx.draft_config.overlay.colors;
        let src_badge = if !cpu.power_source.is_empty() && cpu.power_source.contains("MSR") {
            "PawnIO MSR"
        } else if !cpu.usage_source.is_empty() {
            cpu.usage_source.as_str()
        } else {
            "PDH"
        };

        miuix_card_min_height(ui, p, Margin::same(14), OVERVIEW_TOP_CARD_H, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("处理器 CPU")
                        .font(bold_font(12.5))
                        .color(p.text_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    miuix_source_badge(ui, p, src_badge);
                });
            });

            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{:.1}%", cpu.total_usage_pct))
                        .font(mono_font(22.0))
                        .strong()
                        .color(p.primary_text),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (_, tc, _) =
                        temp_colors(p, cpu.temp_c, colors.temp_warn_c, colors.temp_crit_c);
                    let temp_txt = cpu
                        .temp_c
                        .map(|t| format!("{t:.0}°C"))
                        .unwrap_or_else(|| "--".into());
                    ui.label(
                        RichText::new(temp_txt)
                            .font(mono_font(12.0))
                            .strong()
                            .color(tc),
                    );
                });
            });

            draw_sparkline(
                ui,
                p,
                history,
                p.primary_accent,
                100.0,
                58.0,
                Some(SparklineMeta {
                    label: "CPU 占用",
                    unit: "%",
                    decimals: 1,
                    sample_interval_ms: ctx.draft_config.general.sample_interval_ms,
                }),
            );
            ui.add_space(4.0);

            ui.horizontal(|ui| {
                let pwr = cpu
                    .power_w
                    .map(|w| format!("功耗 {w:.0}W"))
                    .unwrap_or_else(|| "功耗 --".into());
                let clk = if cpu.avg_clock_mhz > 0.0 {
                    format!("均频 {:.2}G", cpu.avg_clock_mhz / 1000.0)
                } else {
                    "均频 --".into()
                };
                ui.label(
                    RichText::new(pwr)
                        .font(mono_font(10.5))
                        .color(p.text_secondary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(clk)
                            .font(mono_font(10.5))
                            .color(p.text_secondary),
                    );
                });
            });
        });
    }

    fn render_gpu_summary_card(
        &self,
        ui: &mut Ui,
        ctx: &UiViewCtx<'_>,
        history: &[f32],
        _in_game: bool,
    ) {
        let p = ctx.palette;
        let gpu = ctx
            .state
            .snapshot
            .gpus
            .iter()
            .find(|g| !g.is_virtual)
            .or_else(|| ctx.state.snapshot.gpus.first());
        let colors = &ctx.draft_config.overlay.colors;

        miuix_card_min_height(ui, p, Margin::same(14), OVERVIEW_TOP_CARD_H, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("显卡 GPU")
                        .font(bold_font(12.5))
                        .color(p.text_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let badge = gpu.map(|g| g.backend.as_str()).unwrap_or("无");
                    miuix_source_badge(ui, p, badge);
                });
            });

            if let Some(g) = gpu {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("{:.0}%", g.usage_pct))
                            .font(mono_font(22.0))
                            .strong()
                            .color(p.status_ok_text),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (_, tc, _) =
                            temp_colors(p, g.temp_c, colors.temp_warn_c, colors.temp_crit_c);
                        let mut parts = Vec::new();
                        if let Some(t) = g.temp_c {
                            parts.push(format!("{t:.0}°C"));
                        }
                        if let Some(hs) = g.hotspot_temp_c {
                            parts.push(format!("热点 {hs:.0}°"));
                        }
                        if let Some(w) = g.power_w {
                            parts.push(format!("{w:.0}W"));
                        }
                        ui.label(
                            RichText::new(parts.join(" · "))
                                .font(mono_font(11.0))
                                .strong()
                                .color(tc),
                        );
                    });
                });

                draw_sparkline(
                    ui,
                    p,
                    history,
                    p.status_ok,
                    100.0,
                    58.0,
                    Some(SparklineMeta {
                        label: "GPU 占用",
                        unit: "%",
                        decimals: 0,
                        sample_interval_ms: ctx.draft_config.general.sample_interval_ms,
                    }),
                );
                ui.add_space(4.0);

                ui.horizontal(|ui| {
                    let vram_txt = if g.vram_total_mb > 0.0 {
                        format!(
                            "显存 {:.1}/{:.1} GB",
                            g.vram_used_mb / 1024.0,
                            g.vram_total_mb / 1024.0
                        )
                    } else {
                        "显存 --".into()
                    };
                    let clk_txt = g
                        .clock_mhz
                        .map(|c| format!("{c}MHz"))
                        .unwrap_or_else(|| "--".into());
                    ui.label(
                        RichText::new(vram_txt)
                            .font(mono_font(10.5))
                            .color(p.text_secondary),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let right = match g.power_limit_w {
                            Some(lim) if lim > 0.0 => format!("{clk_txt} · 限 {lim:.0}W"),
                            _ => clk_txt,
                        };
                        ui.label(
                            RichText::new(right)
                                .font(mono_font(10.5))
                                .color(p.text_secondary),
                        );
                    });
                });
            } else {
                ui.label(
                    RichText::new("--")
                        .font(mono_font(22.0))
                        .color(p.text_tertiary),
                );
                draw_sparkline(ui, p, &[], p.status_ok, 100.0, 58.0, None);
                ui.label(
                    RichText::new("未检测到物理 GPU")
                        .font(regular_font(11.0))
                        .color(p.text_tertiary),
                );
            }
        });
    }

    fn render_ram_summary_card(
        &self,
        ui: &mut Ui,
        ctx: &UiViewCtx<'_>,
        history: &[f32],
        in_game: bool,
    ) {
        let p = ctx.palette;
        let mem = &ctx.state.snapshot.memory;
        let gpu = ctx
            .state
            .snapshot
            .gpus
            .iter()
            .find(|g| !g.is_virtual)
            .or_else(|| ctx.state.snapshot.gpus.first());

        miuix_card_min_height(ui, p, Margin::same(14), OVERVIEW_TOP_CARD_H, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(if in_game { "内存 & 显存" } else { "内存 RAM" })
                        .font(bold_font(12.5))
                        .color(p.text_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    miuix_source_badge(ui, p, "WIN");
                });
            });

            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{:.1} GB", mem.used_mb / 1024.0))
                        .font(mono_font(22.0))
                        .strong()
                        .color(p.ram_accent),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!(
                            "/ {:.1} GB ({:.0}%)",
                            mem.total_mb / 1024.0,
                            mem.usage_pct
                        ))
                        .font(mono_font(11.0))
                        .color(p.text_secondary),
                    );
                });
            });

            draw_sparkline(
                ui,
                p,
                history,
                p.ram_accent,
                100.0,
                58.0,
                Some(SparklineMeta {
                    label: "内存占用",
                    unit: "%",
                    decimals: 1,
                    sample_interval_ms: ctx.draft_config.general.sample_interval_ms,
                }),
            );
            ui.add_space(4.0);

            if in_game {
                if let Some(g) = gpu.filter(|g| g.vram_total_mb > 0.0) {
                    let ratio = (g.vram_used_mb / g.vram_total_mb).clamp(0.0, 1.0);
                    miuix_progress_bar(
                        ui,
                        p,
                        ratio,
                        p.compare_b_accent,
                        6.0,
                        Some("VRAM"),
                        Some(&format!(
                            "{:.1}/{:.1} GB ({:.0}%)",
                            g.vram_used_mb / 1024.0,
                            g.vram_total_mb / 1024.0,
                            ratio * 100.0
                        )),
                    );
                    return;
                }
            }
            ui.add(
                egui::Label::new(
                    RichText::new(format!(
                        "可用 {:.1} GB · 提交 {:.1}/{:.1} GB",
                        mem.available_mb / 1024.0,
                        mem.commit_used_mb / 1024.0,
                        mem.commit_total_mb / 1024.0
                    ))
                    .font(mono_font(10.5))
                    .color(p.text_secondary),
                )
                .truncate(),
            );
        });
    }

    fn render_pe_cores_card(
        &self,
        ui: &mut Ui,
        ctx: &UiViewCtx<'_>,
        min_h: f32,
    ) {
        let p = ctx.palette;
        let cpu = &ctx.state.snapshot.cpu;
        let bar_h = (min_h - 126.0).clamp(96.0, 128.0);

        miuix_card_min_height(ui, p, Margin::same(14), min_h, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.horizontal(|ui| {
                miuix_section_header(ui, p, "处理器核心与 P/E 调度", None);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    if !cpu.temp_source.is_empty() {
                        let short_src = if cpu.temp_source.contains("ACPI Thermal Zone") {
                            "ACPI 回退"
                        } else {
                            cpu.temp_source.as_str()
                        };
                        miuix_source_badge(ui, p, short_src).on_hover_text(&cpu.temp_source);
                    }
                    miuix_badge(
                        ui,
                        &format!("{}P + {}E", cpu.p_core_count, cpu.e_core_count),
                        p.text_secondary,
                        p.bg_elevated,
                    );
                });
            });

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                let p_txt = format!(
                    "P核 {} · {}",
                    cpu.p_core_usage_pct
                        .map(|v| format!("{v:.0}%"))
                        .unwrap_or_else(|| "--".into()),
                    cpu.p_core_clock_mhz
                        .map(|v| format!("{:.1}G", v / 1000.0))
                        .unwrap_or_else(|| "--".into()),
                );
                let e_txt = format!(
                    "E核 {} · {}",
                    cpu.e_core_usage_pct
                        .map(|v| format!("{v:.0}%"))
                        .unwrap_or_else(|| "--".into()),
                    cpu.e_core_clock_mhz
                        .map(|v| format!("{:.1}G", v / 1000.0))
                        .unwrap_or_else(|| "--".into()),
                );
                miuix_status_chip(ui, &p_txt, p.p_core_accent, p.p_core_text, p.p_core_soft);
                miuix_status_chip(ui, &e_txt, p.e_core_accent, p.e_core_text, p.e_core_soft);
                if let Some(w) = cpu.power_w {
                    miuix_badge(ui, &format!("{w:.0}W"), p.status_warn_text, p.status_warn_soft);
                }
            });

            draw_core_bars(
                ui,
                p,
                &cpu.per_core_usage_pct,
                &cpu.per_core_is_p_core,
                &cpu.per_core_clock_mhz,
                bar_h,
            );

            ui.horizontal(|ui| {
                let pe_temp = match (cpu.p_core_temp_c, cpu.e_core_temp_c) {
                    (Some(pt), Some(et)) => format!("P核 {pt:.0}°C · E核 {et:.0}°C"),
                    _ if !cpu.model_name.is_empty() => cpu.model_name.clone(),
                    _ => "等待处理器信息".to_string(),
                };
                ui.add(
                    egui::Label::new(
                        RichText::new(pe_temp)
                            .font(regular_font(10.5))
                            .color(p.text_tertiary),
                    )
                    .truncate(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(t_pct) = cpu.time_usage_pct {
                        ui.label(
                            RichText::new(format!("时间占比 {t_pct:.1}%"))
                                .font(mono_font(10.0))
                                .color(p.text_tertiary),
                        )
                        .on_hover_text("OS % Processor Time（传统口径），与主读数 % Processor Utility（超频归一化）对照");
                    }
                });
            });
        });
    }

    fn render_disk_net_card(
        &self,
        ui: &mut Ui,
        ctx: &UiViewCtx<'_>,
        disk_slice: &[f32],
        net_slice: &[f32],
        min_h: f32,
    ) {
        let p = ctx.palette;
        let snap = &ctx.state.snapshot;
        let interval_ms = ctx.draft_config.general.sample_interval_ms;

        let (disk_scroll_h, spark_h) = if min_h < 250.0 {
            (58.0, 26.0)
        } else {
            (72.0, 30.0)
        };

        miuix_card_min_height(ui, p, Margin::same(14), min_h, |ui| {
            // Keep compact vertical spacing & row min-height so disk list + 2 sparklines never
            // overflow `min_h` past the adjacent P/E cores card (V-08).
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.spacing_mut().interact_size.y = 18.0;
            ui.horizontal(|ui| {
                miuix_section_header(ui, p, "磁盘吞吐与网络 IO", None);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    miuix_source_badge(ui, p, "PDH");
                });
            });

            ScrollArea::vertical()
                .id_salt("overview_disk_scroll")
                .max_height(disk_scroll_h)
                .show(ui, |ui| {
                    if snap.disks.is_empty() {
                        miuix_inset_box(ui, p, Margin::same(8), |ui| {
                            ui.label(
                                RichText::new("暂未获取到磁盘信息")
                                    .font(regular_font(11.0))
                                    .color(p.text_tertiary),
                            );
                        });
                    } else {
                        for d in &snap.disks {
                            let ratio = if d.total_gb > 0.0 {
                                d.used_gb / d.total_gb
                            } else {
                                0.0
                            };
                            let label = d.mount_point.as_deref().unwrap_or(&d.name);
                            let temp_str = d
                                .temp_c
                                .map(|t| format!(" {t:.0}°C"))
                                .unwrap_or_default();
                            let right = format!(
                                "{:.0}/{:.0}G · R{:.1}/W{:.1}M",
                                d.used_gb, d.total_gb, d.read_mb_s, d.write_mb_s
                            );
                            let bar_col = if ratio >= 0.9 {
                                p.status_danger
                            } else if ratio >= 0.78 {
                                p.status_warn
                            } else {
                                p.status_ok
                            };
                            miuix_progress_bar(
                                ui,
                                p,
                                ratio,
                                bar_col,
                                5.0,
                                Some(&format!("{label}{temp_str}")),
                                Some(&right),
                            );
                        }
                    }
                });

            let disk_now: f32 = snap
                .disks
                .iter()
                .map(|d| d.read_mb_s.max(0.0) + d.write_mb_s.max(0.0))
                .sum();
            let disk_peak: f32 = disk_slice.iter().copied().fold(0.0_f32, f32::max);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("磁盘吞吐")
                        .font(bold_font(10.5))
                        .color(p.text_secondary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let txt = if disk_peak > 0.0 {
                        format!("{disk_now:.1} MB/s · 峰值 {disk_peak:.1}")
                    } else {
                        "0.0 MB/s".to_string()
                    };
                    ui.label(
                        RichText::new(txt)
                            .font(mono_font(10.0))
                            .color(p.disk_accent),
                    );
                });
            });
            draw_sparkline(
                ui,
                p,
                disk_slice,
                p.disk_accent,
                0.0,
                spark_h,
                Some(SparklineMeta {
                    label: "磁盘吞吐",
                    unit: "MB/s",
                    decimals: 1,
                    sample_interval_ms: interval_ms,
                }),
            );
            miuix_divider(ui, p, 0.0);

            if let Some(n) = snap.network.first() {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(&n.adapter_name)
                                .font(bold_font(11.0))
                                .color(p.text_primary),
                        )
                        .truncate(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let total_down: f32 = snap.network.iter().map(|x| x.download_kb_s).sum();
                        let total_up: f32 = snap.network.iter().map(|x| x.upload_kb_s).sum();
                        ui.label(
                            RichText::new(format!("↑ {}", format_speed_kb(total_up)))
                                .font(mono_font(10.5))
                                .color(p.status_ok_text),
                        );
                        ui.label(
                            RichText::new(format!("↓ {}", format_speed_kb(total_down)))
                                .font(mono_font(10.5))
                                .color(p.primary_text),
                        );
                    });
                });
            } else {
                ui.label(
                    RichText::new("暂无活跃物理网卡")
                        .font(regular_font(11.0))
                        .color(p.text_tertiary),
                );
            }
            draw_sparkline(
                ui,
                p,
                net_slice,
                p.primary_accent,
                0.0,
                spark_h,
                Some(SparklineMeta {
                    label: "网络下行",
                    unit: "KB/s",
                    decimals: 0,
                    sample_interval_ms: interval_ms,
                }),
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wg_core::model::{ActiveSessionInfo, FpsMetrics};

    #[test]
    fn overview_dual_state_and_ring_buffer_cap() {
        let mut page = OverviewPage::new();
        let mut snap = MetricsSnapshot::default();
        assert!(!OverviewPage::is_in_game_view(&snap));

        snap.fps = FpsMetrics { fps: 120.0, ..Default::default() };
        assert!(OverviewPage::is_in_game_view(&snap));

        snap.fps.fps = 0.0;
        snap.active_session = Some(ActiveSessionInfo::default());
        assert!(OverviewPage::is_in_game_view(&snap));

        for i in 1..=80i64 {
            snap.timestamp_unix_ms = i;
            snap.cpu.total_usage_pct = i as f32;
            page.record_snapshot(&snap);
        }
        assert_eq!(page.cpu_history.len(), SPARKLINE_CAP);
        assert_eq!(page.cpu_history.back().copied(), Some(80.0));
    }
}
