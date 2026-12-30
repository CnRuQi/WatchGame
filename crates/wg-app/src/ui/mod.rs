mod charts;
mod client;
mod theme;
mod widgets;

use std::sync::atomic::AtomicIsize;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, Frame, Margin, Pos2, Rect, RichText, ScrollArea, Sense,
    Stroke, StrokeKind, Ui, Vec2, ViewportCommand,
};
use wg_core::config::{AnchorPosition, AppConfig, OverlayPreset, ProxyMode, ThemeMode};
use wg_core::model::{EtwStatus, ExportFormat, PowerMode, SessionEndReason, UpdateStatus};
use wg_core::{APP_VERSION, GITHUB_REPO};

use self::charts::{
    draw_core_bars, draw_frametime_chart, draw_handle_chart, draw_session_multi_chart,
};
use self::client::{UiCmd, UiIpcClient, UiSharedState};
use self::theme::{
    apply_miuix_visuals, bold_font, cycle_theme_mode, detect_windows_dark_mode, format_bytes,
    format_duration, format_speed_kb, fps_color, install_miuix_fonts, mono_font, open_url,
    regular_font, resolve_is_dark, sync_window_dwm_theme, temp_colors, theme_mode_short_label,
    theme_mode_tooltip, MiuixPalette, RADIUS_CONTROL, RADIUS_INNER,
};
use self::widgets::{
    miuix_anchor_dot, miuix_badge, miuix_brand_logo, miuix_button, miuix_card, miuix_divider,
    miuix_inset_box, miuix_progress_bar, miuix_section_header, miuix_segmented, miuix_setting_row,
    miuix_slider, miuix_status_chip, miuix_switch, miuix_theme_icon, miuix_toast,
    miuix_warning_icon, ButtonShape, ButtonTone,
};

pub const WINDOW_TITLE: &str = "WatchGame 游戏硬件与帧率监控";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Realtime,
    HudStudio,
    History,
    GamesAndProcesses,
    Diagnostics,
}

impl Tab {
    const ALL: [(Tab, &'static str, &'static str); 5] = [
        (Tab::Realtime, "实时监控", "FPS / CPU / GPU / IO"),
        (Tab::HudStudio, "浮窗配置", "HUD 样式与热键"),
        (Tab::History, "历史报告", "SQLite 曲线与导出"),
        (Tab::GamesAndProcesses, "游戏名单与进程", "白名单与按需 Top-30"),
        (Tab::Diagnostics, "系统自检与设置", "句柄监控与软件更新"),
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GameListTab {
    Whitelist,
    CustomPaths,
    Blacklist,
    TopProcesses,
}

pub struct WatchGameApp {
    client: UiIpcClient,
    active_tab: Tab,
    game_list_subtab: GameListTab,
    draft_config: AppConfig,
    has_draft_config: bool,
    new_whitelist: String,
    new_custom_path: String,
    new_blacklist: String,
    selected_session_id: Option<i64>,
    confirm_delete_id: Option<i64>,
    mock_exe_name: String,
    is_low_il: bool,
    is_portable: bool,
    centered_once: bool,
    dwm_synced_once: bool,
    hwnd_cache: AtomicIsize,
    system_dark: bool,
    last_system_theme_poll: Instant,
    applied_dark: Option<bool>,
    local_toast: Option<(String, bool, Instant)>,
}

impl WatchGameApp {
    pub fn new(cc: &eframe::CreationContext<'_>, daemon_pid: Option<u32>) -> Self {
        install_miuix_fonts(&cc.egui_ctx);
        let system_dark = detect_windows_dark_mode();
        let initial_palette = MiuixPalette::for_dark(system_dark);
        apply_miuix_visuals(&cc.egui_ctx, &initial_palette);

        let client = UiIpcClient::spawn(daemon_pid, cc.egui_ctx.clone());
        let is_low_il = wg_core::handle::is_low_integrity_process();
        let is_portable = wg_core::is_portable_mode();

        Self {
            client,
            active_tab: Tab::Realtime,
            game_list_subtab: GameListTab::Whitelist,
            draft_config: AppConfig::default(),
            has_draft_config: false,
            new_whitelist: String::new(),
            new_custom_path: String::new(),
            new_blacklist: String::new(),
            selected_session_id: None,
            confirm_delete_id: None,
            mock_exe_name: "StarRail.exe".to_string(),
            is_low_il,
            is_portable,
            centered_once: false,
            dwm_synced_once: false,
            hwnd_cache: AtomicIsize::new(0),
            system_dark,
            last_system_theme_poll: Instant::now(),
            applied_dark: Some(system_dark),
            local_toast: None,
        }
    }

    fn show_local_toast(&mut self, msg: impl Into<String>, is_err: bool) {
        self.local_toast = Some((msg.into(), is_err, Instant::now()));
    }

    fn effective_is_portable(&self, state: &UiSharedState) -> bool {
        state
            .update_state
            .as_ref()
            .map(|u| u.is_portable)
            .unwrap_or(self.is_portable)
    }

    fn sync_process_scan_flag(&self) {
        let should_scan = self.active_tab == Tab::GamesAndProcesses
            && self.game_list_subtab == GameListTab::TopProcesses;
        self.client.send(UiCmd::SetProcessScanActive(should_scan));
    }

    fn switch_tab(&mut self, next: Tab) {
        if self.active_tab == next {
            return;
        }
        let was_diag = self.active_tab == Tab::Diagnostics;
        let is_diag = next == Tab::Diagnostics;
        if was_diag && !is_diag {
            self.client.send(UiCmd::SetUpdatePolling(false));
        } else if !was_diag && is_diag {
            self.client.send(UiCmd::SetUpdatePolling(true));
            self.client.send(UiCmd::RefreshStorageStats);
            self.client.send(UiCmd::GetUpdateState);
        }
        if next == Tab::History {
            self.client.send(UiCmd::RefreshSessions);
        }
        self.active_tab = next;
        self.sync_process_scan_flag();
    }

    fn save_update_cfg_if_dirty(&self, state: &UiSharedState) {
        let dirty = self.has_draft_config
            && state
                .config
                .as_ref()
                .is_none_or(|c| c.update != self.draft_config.update);
        if dirty {
            self.client
                .send(UiCmd::SaveConfigQuiet(Box::new(self.draft_config.clone())));
        }
    }

    fn render_sidebar(&mut self, ui: &mut Ui, p: &MiuixPalette, state: &UiSharedState) {
        let is_portable = self.effective_is_portable(state);
        ui.vertical(|ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add_space(2.0);
                miuix_brand_logo(ui, p, 36.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.label(
                        RichText::new("WatchGame")
                            .font(bold_font(15.5))
                            .color(p.text_primary),
                    );
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        miuix_badge(
                            ui,
                            &format!("v{APP_VERSION}"),
                            p.primary_text,
                            p.primary_soft,
                        );
                        miuix_badge(
                            ui,
                            if is_portable { "便携版" } else { "安装版" },
                            p.text_secondary,
                            p.bg_elevated,
                        );
                    });
                });
            });

            ui.add_space(12.0);
            miuix_divider(ui, p, 2.0);
            ui.add_space(8.0);

            for (tab, title, sub) in Tab::ALL {
                let selected = self.active_tab == tab;
                let w = ui.available_width();
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 46.0), Sense::click());
                let fill = if selected {
                    p.primary_soft
                } else if resp.hovered() {
                    p.bg_elevated
                } else {
                    Color32::TRANSPARENT
                };
                let painter = ui.painter();
                painter.rect_filled(rect, CornerRadius::same(RADIUS_INNER), fill);
                if selected {
                    let bar = Rect::from_center_size(
                        Pos2::new(rect.left() + 5.0, rect.center().y),
                        Vec2::new(3.5, 22.0),
                    );
                    painter.rect_filled(bar, CornerRadius::same(2), p.primary_accent);
                }
                let text_x = rect.left() + 14.0;
                painter.text(
                    Pos2::new(text_x, rect.center().y - 7.5),
                    Align2::LEFT_CENTER,
                    title,
                    if selected {
                        bold_font(12.5)
                    } else {
                        regular_font(12.5)
                    },
                    if selected {
                        p.primary_text
                    } else {
                        p.text_primary
                    },
                );
                painter.text(
                    Pos2::new(text_x, rect.center().y + 8.5),
                    Align2::LEFT_CENTER,
                    sub,
                    regular_font(10.0),
                    if selected {
                        p.text_secondary
                    } else {
                        p.text_tertiary
                    },
                );
                if resp.clicked() {
                    self.switch_tab(tab);
                }
                ui.add_space(3.0);
            }

            ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                ui.add_space(4.0);
                // Connection chip
                let (conn_text, dot_col, text_col, fill_col) = if state.connected {
                    ("守护进程已连接", p.status_ok, p.status_ok_text, p.status_ok_soft)
                } else {
                    ("等待守护进程...", p.status_warn, p.status_warn_text, p.status_warn_soft)
                };
                miuix_status_chip(ui, conn_text, dot_col, text_col, fill_col);
                ui.add_space(6.0);

                // Power mode + handle readout
                let diag = &state.snapshot.diagnostics;
                ui.label(
                    RichText::new(format!("句柄 {} (Δ{:+})", diag.handle_count, diag.handle_delta))
                        .font(mono_font(10.5))
                        .color(if diag.handle_delta > 15 {
                            p.status_warn_text
                        } else {
                            p.text_tertiary
                        }),
                );
                let mode_text = match state.snapshot.power_mode {
                    PowerMode::InGameOverlay => "状态：游戏监测",
                    PowerMode::DesktopVisible => "状态：控制台活跃",
                    PowerMode::TrayIdle => "状态：后台节能",
                };
                ui.label(
                    RichText::new(mode_text)
                        .font(regular_font(11.0))
                        .color(p.text_secondary),
                );
                ui.add_space(6.0);

                // One-click theme cycle button
                let mode = self.draft_config.general.theme_mode;
                let w = ui.available_width();
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 34.0), Sense::click());
                let bg = if resp.hovered() {
                    p.bg_hover
                } else {
                    p.bg_elevated
                };
                let painter = ui.painter();
                painter.rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), bg);
                painter.rect_stroke(
                    rect,
                    CornerRadius::same(RADIUS_CONTROL),
                    Stroke::new(1.0_f32, p.border_hairline),
                    StrokeKind::Inside,
                );
                miuix_theme_icon(
                    painter,
                    Pos2::new(rect.left() + 18.0, rect.center().y),
                    mode,
                    p.text_primary,
                    bg,
                );
                painter.text(
                    Pos2::new(rect.left() + 34.0, rect.center().y),
                    Align2::LEFT_CENTER,
                    format!("外观：{}", theme_mode_short_label(mode)),
                    regular_font(11.5),
                    p.text_primary,
                );
                if resp.on_hover_text(theme_mode_tooltip(mode)).clicked() {
                    let next = cycle_theme_mode(mode);
                    self.draft_config.general.theme_mode = next;
                    self.client
                        .send(UiCmd::SaveConfigQuiet(Box::new(self.draft_config.clone())));
                    self.show_local_toast(
                        format!("已切换外观为{}", theme_mode_short_label(next)),
                        false,
                    );
                }

                ui.add_space(4.0);
                miuix_divider(ui, p, 2.0);
            });
        });
    }

    fn render_header(&mut self, ui: &mut Ui, p: &MiuixPalette, state: &UiSharedState) {
        Frame::new()
            .fill(p.bg_surface)
            .stroke(Stroke::new(1.0_f32, p.border_hairline))
            .inner_margin(Margin::symmetric(14, 9))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);

                    if let Some(ref session) = state.snapshot.active_session {
                        let tag = if session.is_mock {
                            format!(
                                "模拟会话：{} ({})",
                                session.exe_name,
                                format_duration(session.elapsed_secs)
                            )
                        } else {
                            format!(
                                "游戏中：{} · PID {} · {}",
                                session.exe_name,
                                session.pid,
                                format_duration(session.elapsed_secs)
                            )
                        };
                        miuix_status_chip(ui, &tag, p.status_ok, p.status_ok_text, p.status_ok_soft);
                    } else {
                        miuix_status_chip(
                            ui,
                            "待机 · 未检测到白名单游戏",
                            p.text_tertiary,
                            p.text_secondary,
                            p.bg_elevated,
                        );
                    }

                    match &state.snapshot.etw_status {
                        EtwStatus::Active => miuix_status_chip(
                            ui,
                            "ETW 帧率已启用",
                            p.status_ok,
                            p.status_ok_text,
                            p.status_ok_soft,
                        ),
                        EtwStatus::AccessDeniedNeedsAdmin => miuix_status_chip(
                            ui,
                            "ETW 需管理员提权",
                            p.status_warn,
                            p.status_warn_text,
                            p.status_warn_soft,
                        ),
                        EtwStatus::Stopped => miuix_status_chip(
                            ui,
                            "ETW 未运行",
                            p.text_tertiary,
                            p.text_secondary,
                            p.bg_elevated,
                        ),
                        EtwStatus::Failed(msg) => miuix_status_chip(
                            ui,
                            &format!("ETW 异常：{msg}"),
                            p.status_danger,
                            p.status_danger_text,
                            p.status_danger_soft,
                        ),
                    };

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let preview_on = self.draft_config.overlay.preview_mode;
                        if miuix_button(
                            ui,
                            p,
                            if preview_on {
                                "关闭浮窗预览"
                            } else {
                                "桌面预览浮窗"
                            },
                            Vec2::new(104.0, 28.0),
                            if preview_on {
                                ButtonTone::Tonal
                            } else {
                                ButtonTone::Secondary
                            },
                            ButtonShape::Pill,
                            true,
                        )
                        .clicked()
                        {
                            self.draft_config.overlay.preview_mode = !preview_on;
                            self.client.send(UiCmd::SetOverlayPreview(!preview_on));
                        }

                        let locked = self.draft_config.overlay.locked;
                        if miuix_button(
                            ui,
                            p,
                            if locked { "解锁拖动" } else { "锁定浮窗" },
                            Vec2::new(78.0, 28.0),
                            ButtonTone::Secondary,
                            ButtonShape::Pill,
                            true,
                        )
                        .clicked()
                        {
                            self.draft_config.overlay.locked = !locked;
                            self.client.send(UiCmd::SetOverlayLocked(!locked));
                        }

                        if !state.snapshot.diagnostics.is_elevated {
                            let resp = ui.add(
                                egui::Button::new(
                                    RichText::new("管理员提权启用 ETW")
                                        .font(bold_font(11.5))
                                        .color(p.status_warn_text),
                                )
                                .fill(p.status_warn_soft)
                                .stroke(Stroke::new(1.0_f32, p.status_warn))
                                .corner_radius(CornerRadius::same(14))
                                .min_size(Vec2::new(136.0, 28.0)),
                            );
                            if resp.clicked() {
                                self.client.send(UiCmd::RequestElevateRestart);
                            }
                        }
                    });
                });
            });
    }

    fn render_realtime(&mut self, ui: &mut Ui, p: &MiuixPalette, state: &UiSharedState) {
        let snap = &state.snapshot;
        let colors = &self.draft_config.overlay.colors;
        let avail = ui.available_width();

        // Hero FPS & FrameTime Card
        miuix_card(ui, p, Margin::same(16), |ui| {
            ui.horizontal_wrapped(|ui| {
                miuix_section_header(
                    ui,
                    p,
                    "帧率与帧生成时间",
                    Some(&format!("渲染接口：{}", snap.fps.render_api.as_str())),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if miuix_button(
                        ui,
                        p,
                        "重置 Low",
                        Vec2::new(72.0, 26.0),
                        ButtonTone::Secondary,
                        ButtonShape::Pill,
                        true,
                    )
                    .clicked()
                    {
                        self.client.send(UiCmd::ResetFpsLows);
                    }
                    if let Some(hz) = snap.fps.mouse_polling_hz {
                        miuix_status_chip(
                            ui,
                            &format!("鼠标 {hz} Hz"),
                            p.primary_accent,
                            p.primary_text,
                            p.primary_soft,
                        );
                    }
                });
            });
            ui.add_space(10.0);

            let fcol = fps_color(
                p,
                snap.fps.fps,
                colors.fps_good_threshold,
                colors.fps_warn_threshold,
            );
            let kpis = [
                (
                    "实时 FPS",
                    if snap.fps.fps > 0.0 {
                        format!("{:.1}", snap.fps.fps)
                    } else {
                        "--".to_string()
                    },
                    fcol,
                    30.0,
                ),
                (
                    "1% LOW",
                    if snap.fps.fps_1_low > 0.0 {
                        format!("{:.1}", snap.fps.fps_1_low)
                    } else {
                        "--".to_string()
                    },
                    p.text_primary,
                    25.0,
                ),
                (
                    "0.1% LOW",
                    if snap.fps.fps_01_low > 0.0 {
                        format!("{:.1}", snap.fps.fps_01_low)
                    } else {
                        "--".to_string()
                    },
                    p.text_secondary,
                    25.0,
                ),
                (
                    "FRAME TIME",
                    if snap.fps.frame_time_ms > 0.0 {
                        format!("{:.2} ms", snap.fps.frame_time_ms)
                    } else {
                        "--".to_string()
                    },
                    p.primary_text,
                    22.0,
                ),
            ];

            if avail >= 560.0 {
                ui.columns(4, |cols| {
                    for (idx, (label, val, col, sz)) in kpis.iter().enumerate() {
                        miuix_inset_box(&mut cols[idx], p, Margin::symmetric(12, 10), |ui| {
                            ui.label(
                                RichText::new(*label)
                                    .font(regular_font(10.5))
                                    .color(p.text_tertiary),
                            );
                            ui.label(
                                RichText::new(val)
                                    .font(mono_font(*sz))
                                    .strong()
                                    .color(*col),
                            );
                        });
                    }
                });
            } else {
                ui.columns(2, |cols| {
                    for (idx, (label, val, col, sz)) in kpis.iter().enumerate() {
                        let col_idx = idx % 2;
                        if idx >= 2 {
                            cols[col_idx].add_space(6.0);
                        }
                        miuix_inset_box(&mut cols[col_idx], p, Margin::symmetric(12, 10), |ui| {
                            ui.label(
                                RichText::new(*label)
                                    .font(regular_font(10.5))
                                    .color(p.text_tertiary),
                            );
                            ui.label(
                                RichText::new(val)
                                    .font(mono_font(*sz))
                                    .strong()
                                    .color(*col),
                            );
                        });
                    }
                });
            }

            ui.add_space(10.0);
            draw_frametime_chart(ui, p, &snap.fps.frame_time_history_ms, 118.0);
        });

        ui.add_space(10.0);

        // CPU + GPU row
        let render_cpu_card = |ui: &mut Ui| {
            miuix_card(ui, p, Margin::same(16), |ui| {
                miuix_section_header(ui, p, "处理器 (CPU)", None);
                ui.label(
                    RichText::new(&snap.cpu.model_name)
                        .font(regular_font(12.0))
                        .color(p.text_secondary),
                );
                ui.add_space(6.0);

                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!("{:.1}%", snap.cpu.total_usage_pct))
                            .font(mono_font(26.0))
                            .strong()
                            .color(p.primary_text),
                    );
                    let (dot, tc, bg) =
                        temp_colors(p, snap.cpu.temp_c, colors.temp_warn_c, colors.temp_crit_c);
                    let t_str = snap
                        .cpu
                        .temp_c
                        .map(|t| format!("温度 {t:.0}°C"))
                        .unwrap_or_else(|| "温度 无驱动".to_string());
                    miuix_status_chip(ui, &t_str, dot, tc, bg);
                    miuix_status_chip(
                        ui,
                        &format!("{:.0} MHz", snap.cpu.avg_clock_mhz),
                        p.text_tertiary,
                        p.text_secondary,
                        p.bg_elevated,
                    );
                    if let Some(w) = snap.cpu.power_w {
                        miuix_status_chip(
                            ui,
                            &format!("{w:.1} W"),
                            p.status_warn,
                            p.status_warn_text,
                            p.status_warn_soft,
                        );
                    }
                });

                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    let p_txt = format!(
                        "P核 ({})  {}  {}",
                        snap.cpu.p_core_count,
                        snap.cpu
                            .p_core_usage_pct
                            .map(|v| format!("{v:.1}%"))
                            .unwrap_or_else(|| "--".into()),
                        snap.cpu
                            .p_core_clock_mhz
                            .map(|v| format!("{v:.0}MHz"))
                            .unwrap_or_default()
                    );
                    let e_txt = format!(
                        "E核 ({})  {}  {}",
                        snap.cpu.e_core_count,
                        snap.cpu
                            .e_core_usage_pct
                            .map(|v| format!("{v:.1}%"))
                            .unwrap_or_else(|| "--".into()),
                        snap.cpu
                            .e_core_clock_mhz
                            .map(|v| format!("{v:.0}MHz"))
                            .unwrap_or_default()
                    );
                    miuix_status_chip(ui, &p_txt, p.p_core_accent, p.p_core_text, p.p_core_soft);
                    miuix_status_chip(ui, &e_txt, p.e_core_accent, p.e_core_text, p.e_core_soft);
                });

                ui.add_space(8.0);
                draw_core_bars(
                    ui,
                    p,
                    &snap.cpu.per_core_usage_pct,
                    &snap.cpu.per_core_is_p_core,
                    &snap.cpu.per_core_clock_mhz,
                    118.0,
                );
                if !snap.cpu.temp_source.is_empty() {
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(format!("温度来源：{}", snap.cpu.temp_source))
                            .font(regular_font(10.5))
                            .color(p.text_tertiary),
                    );
                }
            });
        };

        let render_gpu_card = |ui: &mut Ui| {
            miuix_card(ui, p, Margin::same(16), |ui| {
                miuix_section_header(ui, p, "显卡 (GPU)", Some("已过滤虚拟显示适配器"));
                ui.add_space(6.0);
                if snap.gpus.is_empty() {
                    ui.label(
                        RichText::new("未检测到物理 GPU")
                            .font(regular_font(12.0))
                            .color(p.text_tertiary),
                    );
                } else {
                    for (idx, g) in snap.gpus.iter().enumerate() {
                        if idx > 0 {
                            ui.add_space(6.0);
                        }
                        miuix_inset_box(ui, p, Margin::same(12), |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(&g.name)
                                        .font(bold_font(12.5))
                                        .color(p.text_primary),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        miuix_badge(ui, &g.backend, p.text_secondary, p.bg_elevated);
                                    },
                                );
                            });
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format!("{:.0}%", g.usage_pct))
                                        .font(mono_font(22.0))
                                        .strong()
                                        .color(p.status_ok_text),
                                );
                                let (dot, tc, bg) =
                                    temp_colors(p, g.temp_c, colors.temp_warn_c, colors.temp_crit_c);
                                miuix_status_chip(
                                    ui,
                                    &g.temp_c
                                        .map(|t| format!("{t:.0}°C"))
                                        .unwrap_or_else(|| "--".into()),
                                    dot,
                                    tc,
                                    bg,
                                );
                                if let Some(clk) = g.clock_mhz {
                                    miuix_status_chip(
                                        ui,
                                        &format!("{clk} MHz"),
                                        p.primary_accent,
                                        p.primary_text,
                                        p.primary_soft,
                                    );
                                }
                                if let Some(pwr) = g.power_w {
                                    miuix_status_chip(
                                        ui,
                                        &format!("{pwr:.1} W"),
                                        p.status_warn,
                                        p.status_warn_text,
                                        p.status_warn_soft,
                                    );
                                }
                                if let Some(fan) = g.fan_pct {
                                    miuix_status_chip(
                                        ui,
                                        &format!("风扇 {fan:.0}%"),
                                        p.text_tertiary,
                                        p.text_secondary,
                                        p.bg_elevated,
                                    );
                                } else if let Some(rpm) = g.fan_rpm {
                                    miuix_status_chip(
                                        ui,
                                        &format!("{rpm} RPM"),
                                        p.text_tertiary,
                                        p.text_secondary,
                                        p.bg_elevated,
                                    );
                                }
                            });
                            ui.add_space(4.0);
                            let vram_ratio = if g.vram_total_mb > 0.0 {
                                g.vram_used_mb / g.vram_total_mb
                            } else {
                                0.0
                            };
                            miuix_progress_bar(
                                ui,
                                p,
                                vram_ratio,
                                p.primary_accent,
                                9.0,
                                Some("显存 (VRAM)"),
                                Some(&format!(
                                    "{:.0} / {:.0} MB ({:.0}%)",
                                    g.vram_used_mb,
                                    g.vram_total_mb,
                                    vram_ratio * 100.0
                                )),
                            );
                        });
                    }
                }
            });
        };

        if avail >= 760.0 {
            ui.columns(2, |cols| {
                render_cpu_card(&mut cols[0]);
                render_gpu_card(&mut cols[1]);
            });
        } else {
            render_cpu_card(ui);
            ui.add_space(10.0);
            render_gpu_card(ui);
        }

        ui.add_space(10.0);

        // Memory / Disk / Network row
        let render_ram_card = |ui: &mut Ui| {
            miuix_card(ui, p, Margin::same(16), |ui| {
                miuix_section_header(ui, p, "内存 (RAM)", None);
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!("{:.1}%", snap.memory.usage_pct))
                        .font(mono_font(22.0))
                        .strong()
                        .color(p.primary_text),
                );
                ui.add_space(4.0);
                miuix_progress_bar(
                    ui,
                    p,
                    snap.memory.usage_pct / 100.0,
                    p.primary_accent,
                    9.0,
                    Some("已用 / 总量"),
                    Some(&format!(
                        "{:.1} / {:.1} GB",
                        snap.memory.used_mb / 1024.0,
                        snap.memory.total_mb / 1024.0
                    )),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "可用 {:.1} GB · 提交 {:.1}/{:.1} GB",
                        snap.memory.available_mb / 1024.0,
                        snap.memory.commit_used_mb / 1024.0,
                        snap.memory.commit_total_mb / 1024.0
                    ))
                    .font(regular_font(11.0))
                    .color(p.text_tertiary),
                );
            });
        };

        let render_disk_card = |ui: &mut Ui| {
            miuix_card(ui, p, Margin::same(16), |ui| {
                miuix_section_header(ui, p, "磁盘 (Disk)", None);
                ui.add_space(6.0);
                for d in snap.disks.iter().take(4) {
                    let ratio = if d.total_gb > 0.0 {
                        d.used_gb / d.total_gb
                    } else {
                        0.0
                    };
                    ui.horizontal(|ui| {
                        let label = d.mount_point.as_deref().unwrap_or(&d.name);
                        ui.label(
                            RichText::new(label)
                                .font(mono_font(12.0))
                                .strong()
                                .color(p.text_primary),
                        );
                        if let Some(temp) = d.temp_c {
                            let (dot, tc, bg) = temp_colors(p, Some(temp), 55.0, 68.0);
                            miuix_status_chip(ui, &format!("{temp:.0}°C"), dot, tc, bg);
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!("{:.0}/{:.0} GB", d.used_gb, d.total_gb))
                                    .font(mono_font(10.5))
                                    .color(p.text_secondary),
                            );
                        });
                    });
                    miuix_progress_bar(ui, p, ratio, p.status_ok, 7.0, None, None);
                    if d.read_mb_s > 0.01 || d.write_mb_s > 0.01 {
                        ui.label(
                            RichText::new(format!(
                                "读 {:.1} MB/s · 写 {:.1} MB/s",
                                d.read_mb_s, d.write_mb_s
                            ))
                            .font(mono_font(10.0))
                            .color(p.text_tertiary),
                        );
                    }
                    ui.add_space(3.0);
                }
            });
        };

        let render_net_card = |ui: &mut Ui| {
            miuix_card(ui, p, Margin::same(16), |ui| {
                miuix_section_header(ui, p, "网络 (Network)", Some("物理网卡"));
                ui.add_space(6.0);
                if snap.network.is_empty() {
                    ui.label(
                        RichText::new("暂无活跃物理网卡")
                            .font(regular_font(12.0))
                            .color(p.text_tertiary),
                    );
                } else {
                    for n in snap.network.iter().take(4) {
                        ui.label(
                            RichText::new(&n.adapter_name)
                                .font(bold_font(11.5))
                                .color(p.text_primary),
                        );
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("下行 {:.1} KB/s", n.download_kb_s))
                                    .font(mono_font(11.0))
                                    .color(p.status_ok_text),
                            );
                            ui.label(
                                RichText::new(format!("上行 {:.1} KB/s", n.upload_kb_s))
                                    .font(mono_font(11.0))
                                    .color(p.primary_text),
                            );
                        });
                        ui.add_space(4.0);
                    }
                }
            });
        };

        if avail >= 840.0 {
            ui.columns(3, |cols| {
                render_ram_card(&mut cols[0]);
                render_disk_card(&mut cols[1]);
                render_net_card(&mut cols[2]);
            });
        } else {
            render_ram_card(ui);
            ui.add_space(10.0);
            render_disk_card(ui);
            ui.add_space(10.0);
            render_net_card(ui);
        }
    }

    fn render_hud_studio(&mut self, ui: &mut Ui, p: &MiuixPalette) {
        let mut save_requested = false;
        let mut preview_toggle: Option<bool> = None;
        let mut visible_toggle: Option<bool> = None;
        let avail = ui.available_width();

        {
            let ov = &mut self.draft_config.overlay;
            miuix_card(ui, p, Margin::same(16), |ui| {
                ui.horizontal_wrapped(|ui| {
                    miuix_section_header(
                        ui,
                        p,
                        "浮窗配置 (HUD Studio)",
                        Some("Direct2D 分层无焦点窗口"),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if miuix_button(
                            ui,
                            p,
                            "应用并保存",
                            Vec2::new(98.0, 30.0),
                            ButtonTone::Primary,
                            ButtonShape::Pill,
                            true,
                        )
                        .clicked()
                        {
                            save_requested = true;
                        }
                        let preview_label = if ov.preview_mode {
                            "停止桌面预览"
                        } else {
                            "一键桌面预览"
                        };
                        if miuix_button(
                            ui,
                            p,
                            preview_label,
                            Vec2::new(104.0, 30.0),
                            ButtonTone::Tonal,
                            ButtonShape::Pill,
                            true,
                        )
                        .clicked()
                        {
                            ov.preview_mode = !ov.preview_mode;
                            preview_toggle = Some(ov.preview_mode);
                        }
                    });
                });

                ui.add_space(10.0);
                miuix_inset_box(ui, p, Margin::symmetric(14, 10), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(20.0, 8.0);
                        if miuix_switch(ui, p, "ov_enabled", &mut ov.enabled, "启用浮窗").changed()
                        {
                            visible_toggle = Some(ov.enabled);
                        }
                        miuix_switch(ui, p, "ov_locked", &mut ov.locked, "锁定位置 (鼠标穿透)");
                        miuix_switch(
                            ui,
                            p,
                            "ov_exclude_cap",
                            &mut ov.exclude_from_capture,
                            "防录屏 (WDA_EXCLUDEFROMCAPTURE)",
                        );
                    });
                });
            });
        }

        if let Some(on) = visible_toggle {
            self.client.send(UiCmd::SetOverlayVisible(on));
        }
        if let Some(on) = preview_toggle {
            self.client.send(UiCmd::SetOverlayPreview(on));
        }
        if save_requested {
            self.client
                .send(UiCmd::SaveConfig(Box::new(self.draft_config.clone())));
        }

        ui.add_space(10.0);

        let ov = &mut self.draft_config.overlay;
        let render_layout_card = |ui: &mut Ui, ov: &mut wg_core::config::OverlayConfig| {
            miuix_card(ui, p, Margin::same(16), |ui| {
                miuix_section_header(ui, p, "预设与定位", None);
                ui.add_space(8.0);

                ui.label(
                    RichText::new("布局预设")
                        .font(regular_font(12.0))
                        .color(p.text_secondary),
                );
                let preset_opts = [
                    ("紧凑横条", OverlayPreset::CompactBar),
                    ("竖向卡片", OverlayPreset::VerticalCard),
                    ("多核详情", OverlayPreset::MultiCoreDetailed),
                    ("极简帧率", OverlayPreset::MinimalFps),
                ];
                miuix_segmented(ui, p, "hud_preset_seg", &preset_opts, &mut ov.preset);

                ui.add_space(10.0);
                ui.label(
                    RichText::new("9 宫格锚点定位")
                        .font(regular_font(12.0))
                        .color(p.text_secondary),
                );
                let anchors = [
                    [
                        AnchorPosition::TopLeft,
                        AnchorPosition::TopCenter,
                        AnchorPosition::TopRight,
                    ],
                    [
                        AnchorPosition::MiddleLeft,
                        AnchorPosition::MiddleCenter,
                        AnchorPosition::MiddleRight,
                    ],
                    [
                        AnchorPosition::BottomLeft,
                        AnchorPosition::BottomCenter,
                        AnchorPosition::BottomRight,
                    ],
                ];
                miuix_inset_box(ui, p, Margin::same(10), |ui| {
                    egui::Grid::new("anchor_grid")
                        .spacing([8.0, 8.0])
                        .show(ui, |ui| {
                            for (r, row_anchors) in anchors.iter().enumerate() {
                                for (c, &anchor) in row_anchors.iter().enumerate() {
                                    let sel = ov.anchor == anchor;
                                    let (rect, resp) = ui.allocate_exact_size(
                                        Vec2::new(56.0, 34.0),
                                        Sense::click(),
                                    );
                                    let bg = if sel {
                                        p.primary_fill
                                    } else if resp.hovered() {
                                        p.bg_hover
                                    } else {
                                        p.bg_surface
                                    };
                                    let painter = ui.painter();
                                    painter.rect_filled(
                                        rect,
                                        CornerRadius::same(RADIUS_CONTROL),
                                        bg,
                                    );
                                    painter.rect_stroke(
                                        rect,
                                        CornerRadius::same(RADIUS_CONTROL),
                                        Stroke::new(
                                            1.0_f32,
                                            if sel {
                                                p.primary_fill
                                            } else {
                                                p.border_hairline
                                            },
                                        ),
                                        StrokeKind::Inside,
                                    );
                                    miuix_anchor_dot(
                                        painter,
                                        rect,
                                        r,
                                        c,
                                        if sel { p.on_primary } else { p.text_secondary },
                                    );
                                    if resp.clicked() {
                                        ov.anchor = anchor;
                                    }
                                }
                                ui.end_row();
                            }
                        });
                });

                ui.add_space(10.0);
                let ox_str = format!("{:.0} px", ov.offset_x);
                miuix_slider(
                    ui,
                    p,
                    "水平偏移 X",
                    &mut ov.offset_x,
                    -600.0..=600.0,
                    p.primary_accent,
                    &ox_str,
                );
                let oy_str = format!("{:.0} px", ov.offset_y);
                miuix_slider(
                    ui,
                    p,
                    "垂直偏移 Y",
                    &mut ov.offset_y,
                    -400.0..=400.0,
                    p.primary_accent,
                    &oy_str,
                );
                let scale_str = format!("{:.2}x", ov.scale);
                miuix_slider(
                    ui,
                    p,
                    "缩放比例",
                    &mut ov.scale,
                    0.75..=2.0,
                    p.primary_accent,
                    &scale_str,
                );
                let opa_str = format!("{:.0}%", ov.bg_opacity * 100.0);
                miuix_slider(
                    ui,
                    p,
                    "背景不透明度",
                    &mut ov.bg_opacity,
                    0.05..=1.0,
                    p.primary_accent,
                    &opa_str,
                );

                ui.add_space(10.0);
                miuix_divider(ui, p, 0.0);
                ui.add_space(8.0);
                miuix_section_header(ui, p, "全局热键", None);
                ui.add_space(4.0);
                egui::Grid::new("hotkey_grid")
                    .num_columns(2)
                    .spacing([14.0, 8.0])
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("显示/隐藏浮窗")
                                .font(regular_font(12.0))
                                .color(p.text_secondary),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut ov.hotkey_toggle)
                                .desired_width(160.0)
                                .font(mono_font(12.0)),
                        );
                        ui.end_row();
                        ui.label(
                            RichText::new("锁定/解锁拖动")
                                .font(regular_font(12.0))
                                .color(p.text_secondary),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut ov.hotkey_toggle_lock)
                                .desired_width(160.0)
                                .font(mono_font(12.0)),
                        );
                        ui.end_row();
                        ui.label(
                            RichText::new("重置 1%/0.1% Low")
                                .font(regular_font(12.0))
                                .color(p.text_secondary),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut ov.hotkey_reset_lows)
                                .desired_width(160.0)
                                .font(mono_font(12.0)),
                        );
                        ui.end_row();
                    });
            });
        };

        let render_items_card = |ui: &mut Ui, ov: &mut wg_core::config::OverlayConfig| {
            miuix_card(ui, p, Margin::same(16), |ui| {
                miuix_section_header(ui, p, "监控项开关", None);
                ui.add_space(8.0);
                let items = &mut ov.items;
                miuix_inset_box(ui, p, Margin::same(12), |ui| {
                    egui::Grid::new("hud_items_grid")
                        .num_columns(2)
                        .spacing([20.0, 8.0])
                        .show(ui, |ui| {
                            miuix_switch(ui, p, "it_fps", &mut items.fps, "FPS 帧率");
                            miuix_switch(ui, p, "it_1l", &mut items.fps_1_low, "1% Low");
                            ui.end_row();
                            miuix_switch(ui, p, "it_01l", &mut items.fps_01_low, "0.1% Low");
                            miuix_switch(ui, p, "it_ft", &mut items.frame_time, "FrameTime");
                            ui.end_row();
                            miuix_switch(
                                ui,
                                p,
                                "it_ftg",
                                &mut items.frame_time_graph,
                                "帧时间折线",
                            );
                            miuix_switch(ui, p, "it_cpu", &mut items.cpu_usage, "CPU 占用");
                            ui.end_row();
                            miuix_switch(ui, p, "it_pe", &mut items.cpu_pe_cores, "P/E 核分离");
                            miuix_switch(ui, p, "it_cclk", &mut items.cpu_clock, "CPU 频率");
                            ui.end_row();
                            miuix_switch(ui, p, "it_ctmp", &mut items.cpu_temp, "CPU 温度");
                            miuix_switch(ui, p, "it_cpwr", &mut items.cpu_power, "CPU 功耗");
                            ui.end_row();
                            miuix_switch(ui, p, "it_gpu", &mut items.gpu_usage, "GPU 占用");
                            miuix_switch(ui, p, "it_gtmp", &mut items.gpu_temp, "GPU 温度");
                            ui.end_row();
                            miuix_switch(ui, p, "it_gclk", &mut items.gpu_clock, "GPU 频率");
                            miuix_switch(ui, p, "it_gpwr", &mut items.gpu_power, "GPU 功耗");
                            ui.end_row();
                            miuix_switch(ui, p, "it_gfan", &mut items.gpu_fan, "GPU 风扇");
                            miuix_switch(ui, p, "it_vram", &mut items.vram, "显存 VRAM");
                            ui.end_row();
                            miuix_switch(ui, p, "it_ram", &mut items.ram, "内存 RAM");
                            miuix_switch(ui, p, "it_net", &mut items.network, "网络速率");
                            ui.end_row();
                            miuix_switch(ui, p, "it_disk", &mut items.disk_temp, "硬盘温度");
                            miuix_switch(ui, p, "it_time", &mut items.session_time, "游玩时长");
                            ui.end_row();
                            miuix_switch(ui, p, "it_mhz", &mut items.mouse_hz, "鼠标回报率");
                            ui.end_row();
                        });
                });

                ui.add_space(12.0);
                miuix_section_header(ui, p, "阈值着色", None);
                ui.add_space(6.0);
                let col = &mut ov.colors;
                let g_str = format!("{:.0}", col.fps_good_threshold);
                miuix_slider(
                    ui,
                    p,
                    "FPS 正常阈值",
                    &mut col.fps_good_threshold,
                    30.0..=240.0,
                    p.status_ok,
                    &g_str,
                );
                let w_str = format!("{:.0}", col.fps_warn_threshold);
                miuix_slider(
                    ui,
                    p,
                    "FPS 警告阈值",
                    &mut col.fps_warn_threshold,
                    15.0..=120.0,
                    p.status_warn,
                    &w_str,
                );
                let tw_str = format!("{:.0}°C", col.temp_warn_c);
                miuix_slider(
                    ui,
                    p,
                    "温度警告线",
                    &mut col.temp_warn_c,
                    50.0..=90.0,
                    p.status_warn,
                    &tw_str,
                );
                let tc_str = format!("{:.0}°C", col.temp_crit_c);
                miuix_slider(
                    ui,
                    p,
                    "温度危险线",
                    &mut col.temp_crit_c,
                    65.0..=105.0,
                    p.status_danger,
                    &tc_str,
                );

                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(10.0, 6.0);
                    ui.label(
                        RichText::new("正常")
                            .font(regular_font(12.0))
                            .color(p.text_secondary),
                    );
                    ui.color_edit_button_srgba_unmultiplied(&mut col.color_good);
                    ui.label(
                        RichText::new("警告")
                            .font(regular_font(12.0))
                            .color(p.text_secondary),
                    );
                    ui.color_edit_button_srgba_unmultiplied(&mut col.color_warn);
                    ui.label(
                        RichText::new("危险")
                            .font(regular_font(12.0))
                            .color(p.text_secondary),
                    );
                    ui.color_edit_button_srgba_unmultiplied(&mut col.color_crit);
                    ui.label(
                        RichText::new("背景")
                            .font(regular_font(12.0))
                            .color(p.text_secondary),
                    );
                    ui.color_edit_button_srgba_unmultiplied(&mut col.bg_color);
                });
            });
        };

        if avail >= 760.0 {
            ui.columns(2, |cols| {
                render_layout_card(&mut cols[0], ov);
                render_items_card(&mut cols[1], ov);
            });
        } else {
            render_layout_card(ui, ov);
            ui.add_space(10.0);
            render_items_card(ui, ov);
        }
    }

    fn render_history(&mut self, ui: &mut Ui, p: &MiuixPalette, state: &UiSharedState) {
        let avail = ui.available_width();

        let render_list = |this: &mut Self, ui: &mut Ui| {
            miuix_card(ui, p, Margin::same(16), |ui| {
                ui.horizontal(|ui| {
                    miuix_section_header(
                        ui,
                        p,
                        "历史游戏会话",
                        Some(&format!("{} 条", state.sessions.len())),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if miuix_button(
                            ui,
                            p,
                            "刷新",
                            Vec2::new(56.0, 26.0),
                            ButtonTone::Tonal,
                            ButtonShape::Pill,
                            true,
                        )
                        .clicked()
                        {
                            this.client.send(UiCmd::RefreshSessions);
                        }
                    });
                });
                ui.add_space(8.0);
                ScrollArea::vertical()
                    .id_salt("history_list_scroll")
                    .max_height(500.0)
                    .show(ui, |ui| {
                        if state.sessions.is_empty() {
                            miuix_inset_box(ui, p, Margin::same(14), |ui| {
                                ui.label(
                                    RichText::new("暂无历史记录。运行白名单游戏或前往「系统自检与设置」启动模拟会话。")
                                        .font(regular_font(12.0))
                                        .color(p.text_tertiary),
                                );
                            });
                        }
                        for s in &state.sessions {
                            let selected = this.selected_session_id == Some(s.id);
                            let dt = DateTime::from_timestamp(s.start_time_unix, 0)
                                .map(|t| t.with_timezone(&Local).format("%m-%d %H:%M").to_string())
                                .unwrap_or_else(|| "-".into());
                            let reason_label = match s.end_reason {
                                Some(SessionEndReason::ProcessExited) => "进程退出",
                                Some(SessionEndReason::UserStopped) => "手动停止",
                                Some(SessionEndReason::AppShutdown) => "程序关闭",
                                Some(SessionEndReason::RecoveredAfterCrash) => "崩溃恢复",
                                None => "进行中",
                            };
                            let fill = if selected {
                                p.primary_soft
                            } else {
                                p.bg_inset
                            };
                            let stroke = if selected {
                                p.primary_accent
                            } else {
                                p.border_hairline
                            };
                            let resp = Frame::new()
                                .fill(fill)
                                .stroke(Stroke::new(1.0_f32, stroke))
                                .corner_radius(CornerRadius::same(RADIUS_INNER))
                                .inner_margin(Margin::symmetric(12, 9))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(&s.exe_name)
                                                .font(bold_font(12.5))
                                                .color(if selected {
                                                    p.primary_text
                                                } else {
                                                    p.text_primary
                                                }),
                                        );
                                        if s.is_mock {
                                            miuix_badge(
                                                ui,
                                                "模拟",
                                                p.primary_text,
                                                p.primary_soft,
                                            );
                                        }
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    RichText::new(dt)
                                                        .font(mono_font(10.5))
                                                        .color(p.text_tertiary),
                                                );
                                            },
                                        );
                                    });
                                    ui.add_space(2.0);
                                    ui.label(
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
                                    );
                                })
                                .response;
                            if ui
                                .interact(
                                    resp.rect,
                                    ui.id().with(("sess", s.id)),
                                    Sense::click(),
                                )
                                .clicked()
                            {
                                this.selected_session_id = Some(s.id);
                                this.confirm_delete_id = None;
                                this.client.send(UiCmd::LoadSessionDetail(s.id));
                            }
                            ui.add_space(6.0);
                        }
                    });
            });
        };

        let render_detail = |this: &mut Self, ui: &mut Ui| {
            miuix_card(ui, p, Margin::same(16), |ui| {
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
                            this.client.send(UiCmd::ExportSession {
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
                            this.client.send(UiCmd::ExportSession {
                                session_id: sum.id,
                                format: ExportFormat::Json,
                                output_path: out.to_string_lossy().to_string(),
                            });
                        }

                        if this.confirm_delete_id == Some(sum.id) {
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
                                this.client.send(UiCmd::DeleteSession(sum.id));
                                this.confirm_delete_id = None;
                                this.selected_session_id = None;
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
                                this.confirm_delete_id = None;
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
                            this.confirm_delete_id = Some(sum.id);
                        }
                    });
                    ui.add_space(8.0);
                    miuix_inset_box(ui, p, Margin::symmetric(12, 8), |ui| {
                        ui.label(
                            RichText::new(format!(
                                "时长 {}  |  均帧 {:.1}  |  1% Low {:.1}  |  0.1% Low {:.1}  |  样本 {}",
                                format_duration(sum.duration_secs),
                                sum.avg_fps,
                                sum.fps_1_low,
                                sum.fps_01_low,
                                detail.samples.len()
                            ))
                            .font(mono_font(11.5))
                            .color(p.text_secondary),
                        );
                    });
                    ui.add_space(10.0);
                    draw_session_multi_chart(ui, p, &detail.samples, 280.0);
                } else {
                    miuix_inset_box(ui, p, Margin::same(18), |ui| {
                        ui.label(
                            RichText::new("请在列表中选择一个历史会话，查看多指标时间曲线与导出选项。")
                                .font(regular_font(12.0))
                                .color(p.text_tertiary),
                        );
                    });
                }
            });
        };

        if avail >= 760.0 {
            ui.columns(2, |cols| {
                render_list(self, &mut cols[0]);
                render_detail(self, &mut cols[1]);
            });
        } else {
            render_list(self, ui);
            ui.add_space(10.0);
            render_detail(self, ui);
        }
    }

    fn render_games_and_processes(&mut self, ui: &mut Ui, p: &MiuixPalette, state: &UiSharedState) {
        let mut save_requested = false;
        let prev_subtab = self.game_list_subtab;

        miuix_card(ui, p, Margin::same(16), |ui| {
            ui.horizontal_wrapped(|ui| {
                miuix_section_header(
                    ui,
                    p,
                    "游戏名单与进程",
                    Some("精确匹配防误判，Top-30 按需扫描"),
                );
                if self.game_list_subtab != GameListTab::TopProcesses {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if miuix_button(
                            ui,
                            p,
                            "保存名单",
                            Vec2::new(88.0, 30.0),
                            ButtonTone::Primary,
                            ButtonShape::Pill,
                            true,
                        )
                        .clicked()
                        {
                            save_requested = true;
                        }
                    });
                }
            });
            ui.add_space(10.0);

            let opts = [
                ("白名单", GameListTab::Whitelist),
                ("自定义路径", GameListTab::CustomPaths),
                ("黑名单", GameListTab::Blacklist),
                ("Top-30 进程", GameListTab::TopProcesses),
            ];
            miuix_segmented(ui, p, "games_subtab_seg", &opts, &mut self.game_list_subtab);
        });

        if self.game_list_subtab != prev_subtab {
            self.sync_process_scan_flag();
        }

        ui.add_space(10.0);

        match self.game_list_subtab {
            GameListTab::Whitelist | GameListTab::CustomPaths | GameListTab::Blacklist => {
                let gd = &mut self.draft_config.game_detection;
                miuix_card(ui, p, Margin::same(16), |ui| {
                    miuix_switch(
                        ui,
                        p,
                        "gd_heuristic",
                        &mut gd.allow_heuristic_dxgi_fullscreen,
                        "允许启发式全屏 DXGI 识别（默认关闭以防误判）",
                    );
                    ui.add_space(10.0);
                    miuix_divider(ui, p, 0.0);
                    ui.add_space(10.0);

                    let (title, hint, input_buf, list, warn_style, id_salt) =
                        match self.game_list_subtab {
                            GameListTab::Whitelist => (
                                "白名单进程名",
                                "输入游戏 EXE 名称，例如 StarRail.exe",
                                &mut self.new_whitelist,
                                &mut gd.whitelist_exes,
                                false,
                                "wl_scroll",
                            ),
                            GameListTab::CustomPaths => (
                                "自定义游戏完整路径",
                                "输入游戏可执行文件完整路径，例如 D:\\Games\\Foo\\game.exe",
                                &mut self.new_custom_path,
                                &mut gd.custom_game_paths,
                                false,
                                "cp_scroll",
                            ),
                            _ => (
                                "显式黑名单（含自排除）",
                                "输入要强制忽略的进程名，例如 chrome.exe",
                                &mut self.new_blacklist,
                                &mut gd.blacklist_exes,
                                true,
                                "bl_scroll",
                            ),
                        };

                    miuix_section_header(ui, p, title, Some(&format!("{} 项", list.len())));
                    ui.add_space(6.0);

                    ui.horizontal(|ui| {
                        let input_w = (ui.available_width() - 86.0).max(160.0);
                        ui.add(
                            egui::TextEdit::singleline(input_buf)
                                .hint_text(hint)
                                .desired_width(input_w)
                                .font(mono_font(12.0)),
                        );
                        if miuix_button(
                            ui,
                            p,
                            "添加",
                            Vec2::new(72.0, 28.0),
                            ButtonTone::Tonal,
                            ButtonShape::Rounded,
                            true,
                        )
                        .clicked()
                        {
                            let val = input_buf.trim();
                            if !val.is_empty()
                                && !list.iter().any(|x| x.eq_ignore_ascii_case(val))
                            {
                                list.push(val.to_string());
                                input_buf.clear();
                            }
                        }
                    });

                    ui.add_space(8.0);
                    miuix_inset_box(ui, p, Margin::same(10), |ui| {
                        ScrollArea::vertical()
                            .id_salt(id_salt)
                            .max_height(320.0)
                            .show(ui, |ui| {
                                if list.is_empty() {
                                    ui.label(
                                        RichText::new("当前列表为空")
                                            .font(regular_font(12.0))
                                            .color(p.text_tertiary),
                                    );
                                }
                                let mut remove_idx = None;
                                for (i, item) in list.iter().enumerate() {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(item)
                                                .font(mono_font(12.0))
                                                .color(if warn_style {
                                                    p.status_warn_text
                                                } else {
                                                    p.text_primary
                                                }),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if miuix_button(
                                                    ui,
                                                    p,
                                                    "移除",
                                                    Vec2::new(50.0, 22.0),
                                                    ButtonTone::Danger,
                                                    ButtonShape::Rounded,
                                                    true,
                                                )
                                                .clicked()
                                                {
                                                    remove_idx = Some(i);
                                                }
                                            },
                                        );
                                    });
                                    if i + 1 < list.len() {
                                        miuix_divider(ui, p, 0.0);
                                    }
                                }
                                if let Some(i) = remove_idx {
                                    list.remove(i);
                                }
                            });
                    });
                });
            }
            GameListTab::TopProcesses => {
                miuix_card(ui, p, Margin::same(16), |ui| {
                    ui.horizontal(|ui| {
                        miuix_section_header(
                            ui,
                            p,
                            "按需 Top-30 进程监控",
                            Some("切离本页签或关闭窗口后立即停扫"),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if miuix_button(
                                ui,
                                p,
                                "立即刷新",
                                Vec2::new(78.0, 28.0),
                                ButtonTone::Tonal,
                                ButtonShape::Pill,
                                true,
                            )
                            .clicked()
                            {
                                self.client.send(UiCmd::RefreshProcesses);
                            }
                        });
                    });
                    ui.add_space(8.0);
                    miuix_inset_box(ui, p, Margin::same(10), |ui| {
                        ScrollArea::vertical()
                            .id_salt("proc_scroll")
                            .max_height(380.0)
                            .show(ui, |ui| {
                                if state.top_processes.is_empty() {
                                    ui.label(
                                        RichText::new("正在采集进程快照，或点击「立即刷新」…")
                                            .font(regular_font(12.0))
                                            .color(p.text_tertiary),
                                    );
                                } else {
                                    egui::Grid::new("proc_table")
                                        .striped(true)
                                        .spacing([22.0, 6.0])
                                        .show(ui, |ui| {
                                            for hdr in ["PID", "进程名", "CPU%", "内存 (MB)", "线程"]
                                            {
                                                ui.label(
                                                    RichText::new(hdr)
                                                        .font(bold_font(11.5))
                                                        .color(p.text_secondary),
                                                );
                                            }
                                            ui.end_row();
                                            for proc_entry in &state.top_processes {
                                                ui.label(
                                                    RichText::new(proc_entry.pid.to_string())
                                                        .font(mono_font(11.5))
                                                        .color(p.text_secondary),
                                                );
                                                ui.label(
                                                    RichText::new(&proc_entry.name)
                                                        .font(mono_font(11.5))
                                                        .color(p.text_primary),
                                                );
                                                ui.label(
                                                    RichText::new(format!(
                                                        "{:.1}%",
                                                        proc_entry.cpu_pct
                                                    ))
                                                    .font(mono_font(11.5))
                                                    .color(p.primary_text),
                                                );
                                                ui.label(
                                                    RichText::new(format!(
                                                        "{:.1}",
                                                        proc_entry.memory_mb
                                                    ))
                                                    .font(mono_font(11.5))
                                                    .color(p.text_primary),
                                                );
                                                ui.label(
                                                    RichText::new(
                                                        proc_entry.thread_count.to_string(),
                                                    )
                                                    .font(mono_font(11.5))
                                                    .color(p.text_secondary),
                                                );
                                                ui.end_row();
                                            }
                                        });
                                }
                            });
                    });
                });
            }
        }

        if save_requested {
            self.client
                .send(UiCmd::SaveConfig(Box::new(self.draft_config.clone())));
        }
    }

    fn render_update_card(&mut self, ui: &mut Ui, p: &MiuixPalette, state: &UiSharedState) {
        let is_portable = self.effective_is_portable(state);
        let update_snap = state.update_state.as_ref();
        let status = update_snap.map(|s| &s.status);
        let current_ver = update_snap
            .map(|s| s.current_version.as_str())
            .unwrap_or(APP_VERSION);
        let is_busy = matches!(
            status,
            Some(UpdateStatus::Checking | UpdateStatus::Downloading { .. } | UpdateStatus::Applying)
        );
        let is_ready = matches!(status, Some(UpdateStatus::ReadyToInstall { .. }));

        miuix_card(ui, p, Margin::same(16), |ui| {
            ui.horizontal_wrapped(|ui| {
                miuix_brand_logo(ui, p, 40.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("软件更新与关于")
                                .font(bold_font(15.0))
                                .color(p.text_primary),
                        );
                        miuix_badge(
                            ui,
                            &format!("v{current_ver}"),
                            p.primary_text,
                            p.primary_soft,
                        );
                        miuix_badge(
                            ui,
                            if is_portable { "便携版" } else { "安装版" },
                            p.text_secondary,
                            p.bg_elevated,
                        );
                    });
                    let repo_url = format!("https://github.com/{GITHUB_REPO}");
                    let link_resp = ui.add(
                        egui::Label::new(
                            RichText::new(&repo_url)
                                .font(mono_font(11.0))
                                .color(p.primary_text)
                                .underline(),
                        )
                        .sense(Sense::click()),
                    );
                    if link_resp
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text("在浏览器中打开 GitHub 仓库")
                        .clicked()
                    {
                        if let Err(err) = open_url(&repo_url) {
                            self.show_local_toast(err, true);
                        }
                    }
                });
            });

            ui.add_space(12.0);
            miuix_inset_box(ui, p, Margin::same(14), |ui| {
                let ucfg = &mut self.draft_config.update;
                miuix_setting_row(
                    ui,
                    p,
                    "更新通道与代理",
                    Some("支持跟随系统代理、自定义 HTTP/SOCKS5 代理或直连"),
                    |ui| {
                        let opts = [
                            ("跟随系统", ProxyMode::System),
                            ("自定义", ProxyMode::Custom),
                            ("直连", ProxyMode::Direct),
                        ];
                        miuix_segmented(ui, p, "proxy_mode_seg", &opts, &mut ucfg.proxy_mode);
                    },
                );

                if ucfg.proxy_mode == ProxyMode::Custom {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("代理地址")
                                .font(regular_font(12.0))
                                .color(p.text_secondary),
                        );
                        let w = (ui.available_width() - 8.0).max(180.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut ucfg.custom_proxy_url)
                                .hint_text("例如 http://127.0.0.1:7890 或 socks5://127.0.0.1:1080")
                                .desired_width(w)
                                .font(mono_font(11.5)),
                        );
                    });
                }

                ui.add_space(8.0);
                miuix_divider(ui, p, 0.0);
                ui.add_space(8.0);

                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(22.0, 8.0);
                    miuix_switch(
                        ui,
                        p,
                        "upd_prerelease",
                        &mut ucfg.include_prerelease,
                        "包含测试版 (Beta)",
                    );
                    miuix_switch(
                        ui,
                        p,
                        "upd_auto_check",
                        &mut ucfg.auto_check_on_startup,
                        "启动时自动检查更新",
                    );
                });
            });

            ui.add_space(10.0);

            // Status chip + details
            match status {
                None | Some(UpdateStatus::Idle) => {
                    miuix_status_chip(
                        ui,
                        "尚未检查更新",
                        p.text_tertiary,
                        p.text_secondary,
                        p.bg_elevated,
                    );
                }
                Some(UpdateStatus::Checking) => {
                    miuix_status_chip(
                        ui,
                        "正在检查 GitHub 更新…",
                        p.primary_accent,
                        p.primary_text,
                        p.primary_soft,
                    );
                }
                Some(UpdateStatus::UpToDate { checked_at_unix }) => {
                    let ts = DateTime::from_timestamp(*checked_at_unix, 0)
                        .map(|t| t.with_timezone(&Local).format("%H:%M:%S").to_string())
                        .unwrap_or_else(|| "刚刚".to_string());
                    miuix_status_chip(
                        ui,
                        &format!("已是最新版本（检查于 {ts}）"),
                        p.status_ok,
                        p.status_ok_text,
                        p.status_ok_soft,
                    );
                }
                Some(UpdateStatus::Available(info)) => {
                    ui.horizontal_wrapped(|ui| {
                        miuix_status_chip(
                            ui,
                            &format!("发现新版本 v{}", info.version),
                            p.primary_accent,
                            p.primary_text,
                            p.primary_soft,
                        );
                        if info.is_prerelease {
                            miuix_badge(ui, "Beta 预发布", p.status_warn_text, p.status_warn_soft);
                        }
                        if info.size_bytes > 0 {
                            miuix_badge(
                                ui,
                                &format_bytes(info.size_bytes),
                                p.text_secondary,
                                p.bg_elevated,
                            );
                        }
                    });
                    ui.add_space(6.0);
                    render_release_notes_box(ui, p, info);
                }
                Some(UpdateStatus::Downloading {
                    version,
                    downloaded_bytes,
                    total_bytes,
                    speed_kb_s,
                }) => {
                    let ratio = if *total_bytes > 0 {
                        *downloaded_bytes as f32 / *total_bytes as f32
                    } else {
                        0.0
                    };
                    let right_text = if *total_bytes > 0 {
                        format!(
                            "{} / {} · {}",
                            format_bytes(*downloaded_bytes),
                            format_bytes(*total_bytes),
                            format_speed_kb(*speed_kb_s)
                        )
                    } else {
                        format!(
                            "{} · {}",
                            format_bytes(*downloaded_bytes),
                            format_speed_kb(*speed_kb_s)
                        )
                    };
                    miuix_inset_box(ui, p, Margin::same(12), |ui| {
                        miuix_progress_bar(
                            ui,
                            p,
                            ratio,
                            p.primary_accent,
                            10.0,
                            Some(&format!("正在下载 v{version}")),
                            Some(&right_text),
                        );
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if miuix_button(
                                        ui,
                                        p,
                                        "取消下载",
                                        Vec2::new(82.0, 26.0),
                                        ButtonTone::Danger,
                                        ButtonShape::Pill,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        self.client.send(UiCmd::CancelUpdateDownload);
                                    }
                                },
                            );
                        });
                    });
                }
                Some(UpdateStatus::ReadyToInstall { info, .. }) => {
                    ui.horizontal_wrapped(|ui| {
                        miuix_status_chip(
                            ui,
                            &format!("v{} 已下载并校验通过，可立即安装重启", info.version),
                            p.status_ok,
                            p.status_ok_text,
                            p.status_ok_soft,
                        );
                    });
                    ui.add_space(6.0);
                    render_release_notes_box(ui, p, info);
                }
                Some(UpdateStatus::Applying) => {
                    miuix_status_chip(
                        ui,
                        "正在重启更新…",
                        p.primary_accent,
                        p.primary_text,
                        p.primary_soft,
                    );
                }
                Some(UpdateStatus::Error(err)) => {
                    miuix_inset_box(ui, p, Margin::symmetric(12, 9), |ui| {
                        ui.horizontal_wrapped(|ui| {
                            let (icon_rect, _) =
                                ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                            miuix_warning_icon(
                                ui.painter(),
                                icon_rect.center(),
                                6.5,
                                p.status_danger_text,
                            );
                            ui.label(
                                RichText::new(format!("更新出错：{err}"))
                                    .font(regular_font(12.0))
                                    .color(p.status_danger_text),
                            );
                        });
                    });
                }
            }

            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);

                if miuix_button(
                    ui,
                    p,
                    if matches!(status, Some(UpdateStatus::Checking)) {
                        "检查中…"
                    } else {
                        "检查更新"
                    },
                    Vec2::new(88.0, 30.0),
                    ButtonTone::Tonal,
                    ButtonShape::Pill,
                    !is_busy,
                )
                .clicked()
                {
                    self.save_update_cfg_if_dirty(state);
                    self.client.send(UiCmd::CheckForUpdates);
                }

                if matches!(status, Some(UpdateStatus::Available(info)) if info.has_update)
                    && miuix_button(
                        ui,
                        p,
                        "下载更新",
                        Vec2::new(88.0, 30.0),
                        ButtonTone::Tonal,
                        ButtonShape::Pill,
                        !is_busy,
                    )
                    .clicked()
                {
                    self.save_update_cfg_if_dirty(state);
                    self.client.send(UiCmd::DownloadUpdate);
                }

                if miuix_button(
                    ui,
                    p,
                    "立即安装并重启",
                    Vec2::new(118.0, 30.0),
                    if is_ready {
                        ButtonTone::Primary
                    } else {
                        ButtonTone::Secondary
                    },
                    ButtonShape::Pill,
                    is_ready,
                )
                .clicked()
                {
                    self.client.send(UiCmd::ApplyDownloadedUpdate);
                }

                let releases_url = format!("https://github.com/{GITHUB_REPO}/releases");
                if miuix_button(
                    ui,
                    p,
                    "打开 GitHub 发布页",
                    Vec2::new(136.0, 30.0),
                    ButtonTone::Secondary,
                    ButtonShape::Pill,
                    true,
                )
                .clicked()
                {
                    if let Err(err) = open_url(&releases_url) {
                        self.show_local_toast(err, true);
                    }
                }
            });
        });
    }

    fn render_diagnostics(&mut self, ui: &mut Ui, p: &MiuixPalette, state: &UiSharedState) {
        let diag = &state.snapshot.diagnostics;
        let avail = ui.available_width();
        let is_update_ready = matches!(
            state.update_state.as_ref().map(|s| &s.status),
            Some(UpdateStatus::ReadyToInstall { .. })
        );

        miuix_card(ui, p, Margin::same(16), |ui| {
            miuix_section_header(ui, p, "WatchGame 自身资源与句柄自检", None);
            ui.add_space(8.0);

            let kpis = [
                (
                    "当前句柄数",
                    format!("{}", diag.handle_count),
                    format!("基线 {} · 差值 {:+}", diag.handle_baseline, diag.handle_delta),
                    p.primary_text,
                    if diag.handle_delta > 15 {
                        p.status_warn_text
                    } else {
                        p.status_ok_text
                    },
                ),
                (
                    "内存占用",
                    format!("{:.1} MB", diag.working_set_mb),
                    format!("私有 {:.1} MB", diag.private_mb),
                    p.text_primary,
                    p.text_secondary,
                ),
                (
                    "自身 CPU / 权限",
                    format!("{:.2}%", diag.cpu_pct),
                    format!(
                        "{} · 运行 {}",
                        if diag.is_elevated { "管理员" } else { "标准用户" },
                        format_duration(diag.uptime_secs)
                    ),
                    p.status_ok_text,
                    p.text_secondary,
                ),
                (
                    "SQLite 存储",
                    state
                        .storage_stats
                        .as_ref()
                        .map(|st| format_bytes(st.db_size_bytes))
                        .unwrap_or_else(|| "--".to_string()),
                    state
                        .storage_stats
                        .as_ref()
                        .map(|st| format!("{} 会话 · {} 样本", st.session_count, st.sample_count))
                        .unwrap_or_else(|| "等待统计…".to_string()),
                    p.primary_text,
                    p.text_secondary,
                ),
            ];

            if avail >= 580.0 {
                ui.columns(4, |cols| {
                    for (idx, (label, val, sub, vc, sc)) in kpis.iter().enumerate() {
                        miuix_inset_box(&mut cols[idx], p, Margin::symmetric(12, 10), |ui| {
                            ui.label(
                                RichText::new(*label)
                                    .font(regular_font(10.5))
                                    .color(p.text_tertiary),
                            );
                            ui.label(
                                RichText::new(val)
                                    .font(mono_font(21.0))
                                    .strong()
                                    .color(*vc),
                            );
                            ui.label(RichText::new(sub).font(mono_font(10.0)).color(*sc));
                        });
                    }
                });
            } else {
                ui.columns(2, |cols| {
                    for (idx, (label, val, sub, vc, sc)) in kpis.iter().enumerate() {
                        let col_idx = idx % 2;
                        if idx >= 2 {
                            cols[col_idx].add_space(6.0);
                        }
                        miuix_inset_box(&mut cols[col_idx], p, Margin::symmetric(12, 10), |ui| {
                            ui.label(
                                RichText::new(*label)
                                    .font(regular_font(10.5))
                                    .color(p.text_tertiary),
                            );
                            ui.label(
                                RichText::new(val)
                                    .font(mono_font(21.0))
                                    .strong()
                                    .color(*vc),
                            );
                            ui.label(RichText::new(sub).font(mono_font(10.0)).color(*sc));
                        });
                    }
                });
            }

            ui.add_space(10.0);
            draw_handle_chart(ui, p, &diag.history, diag.handle_baseline, 134.0);
        });

        ui.add_space(10.0);

        let mut save_settings = false;
        let mut theme_changed_quiet = false;

        let mut render_settings = |ui: &mut Ui, g: &mut wg_core::config::GeneralConfig| {
            miuix_card(ui, p, Margin::same(16), |ui| {
                miuix_section_header(ui, p, "常规与外观设置", None);
                ui.add_space(8.0);

                miuix_setting_row(ui, p, "界面外观", Some("即时切换云白浅色与曜石深色"), |ui| {
                    let opts = [
                        ("跟随系统", ThemeMode::Auto),
                        ("云白浅色", ThemeMode::Light),
                        ("曜石深色", ThemeMode::Dark),
                    ];
                    if miuix_segmented(ui, p, "diag_theme_seg", &opts, &mut g.theme_mode) {
                        theme_changed_quiet = true;
                    }
                });
                ui.add_space(8.0);
                miuix_divider(ui, p, 0.0);
                ui.add_space(8.0);

                let mut interval_f = g.sample_interval_ms as f32;
                let interval_str = format!("{} ms", g.sample_interval_ms);
                if miuix_slider(
                    ui,
                    p,
                    "采样周期",
                    &mut interval_f,
                    250.0..=5000.0,
                    p.primary_accent,
                    &interval_str,
                )
                .changed()
                {
                    g.sample_interval_ms = (interval_f / 50.0).round() as u64 * 50;
                }

                let mut slow_f = g.slow_sensor_interval_secs as f32;
                let slow_str = format!("{} s", g.slow_sensor_interval_secs);
                if miuix_slider(
                    ui,
                    p,
                    "慢总线周期",
                    &mut slow_f,
                    5.0..=120.0,
                    p.primary_accent,
                    &slow_str,
                )
                .changed()
                {
                    g.slow_sensor_interval_secs = slow_f.round() as u64;
                }

                ui.add_space(6.0);
                miuix_switch(
                    ui,
                    p,
                    "gen_sleep",
                    &mut g.idle_sleep_enabled,
                    "托盘空闲自动降频休眠",
                );
                miuix_switch(
                    ui,
                    p,
                    "gen_procsnap",
                    &mut g.record_process_snapshots,
                    "游戏中每 60s 记录 Top 进程快照",
                );
                miuix_switch(
                    ui,
                    p,
                    "gen_autostart",
                    &mut g.autostart,
                    "开机自启动 (最小化到托盘)",
                );

                ui.add_space(10.0);
                if miuix_button(
                    ui,
                    p,
                    "保存设置",
                    Vec2::new(92.0, 30.0),
                    if is_update_ready {
                        ButtonTone::Tonal
                    } else {
                        ButtonTone::Primary
                    },
                    ButtonShape::Pill,
                    true,
                )
                .clicked()
                {
                    save_settings = true;
                }
            });
        };

        let render_mock = |ui: &mut Ui, mock_name: &mut String, client: &UiIpcClient| {
            miuix_card(ui, p, Margin::same(16), |ui| {
                miuix_section_header(ui, p, "联调与模拟测试", None);
                ui.add_space(6.0);
                ui.label(
                    RichText::new("无需启动游戏即可触发模拟会话，验证浮窗预览、实时曲线与 SQLite 落库导出。")
                        .font(regular_font(12.0))
                        .color(p.text_secondary),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("模拟进程名")
                            .font(regular_font(12.0))
                            .color(p.text_secondary),
                    );
                    let w = (ui.available_width() - 8.0).max(120.0);
                    ui.add(
                        egui::TextEdit::singleline(mock_name)
                            .desired_width(w)
                            .font(mono_font(12.0)),
                    );
                });
                ui.add_space(10.0);
                let is_mock_running = state
                    .snapshot
                    .active_session
                    .as_ref()
                    .is_some_and(|s| s.is_mock);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                    if !is_mock_running {
                        if miuix_button(
                            ui,
                            p,
                            "启动模拟会话",
                            Vec2::new(112.0, 30.0),
                            ButtonTone::Tonal,
                            ButtonShape::Pill,
                            true,
                        )
                        .clicked()
                        {
                            client.send(UiCmd::StartMockSession(mock_name.clone()));
                        }
                    } else if miuix_button(
                        ui,
                        p,
                        "停止模拟会话",
                        Vec2::new(112.0, 30.0),
                        ButtonTone::Secondary,
                        ButtonShape::Pill,
                        true,
                    )
                    .clicked()
                    {
                        client.send(UiCmd::StopMockSession);
                    }
                    if miuix_button(
                        ui,
                        p,
                        "退出后台守护进程",
                        Vec2::new(124.0, 30.0),
                        ButtonTone::Danger,
                        ButtonShape::Pill,
                        true,
                    )
                    .clicked()
                    {
                        client.send(UiCmd::ShutdownDaemon);
                    }
                });
            });
        };

        if avail >= 760.0 {
            ui.columns(2, |cols| {
                render_settings(&mut cols[0], &mut self.draft_config.general);
                render_mock(&mut cols[1], &mut self.mock_exe_name, &self.client);
            });
        } else {
            render_settings(ui, &mut self.draft_config.general);
            ui.add_space(10.0);
            render_mock(ui, &mut self.mock_exe_name, &self.client);
        }

        if theme_changed_quiet {
            self.client
                .send(UiCmd::SaveConfigQuiet(Box::new(self.draft_config.clone())));
        }
        if save_settings {
            self.client
                .send(UiCmd::SaveConfig(Box::new(self.draft_config.clone())));
        }

        ui.add_space(10.0);
        self.render_update_card(ui, p, state);
    }
}

fn render_release_notes_box(ui: &mut Ui, p: &MiuixPalette, info: &wg_core::model::UpdateInfo) {
    miuix_inset_box(ui, p, Margin::same(12), |ui| {
        ui.horizontal_wrapped(|ui| {
            let heading = if info.title.trim().is_empty() {
                format!("{} ({})", info.tag_name, info.version)
            } else {
                info.title.clone()
            };
            ui.label(
                RichText::new(heading)
                    .font(bold_font(12.5))
                    .color(p.text_primary),
            );
            if !info.published_at.is_empty() {
                miuix_badge(ui, &info.published_at, p.text_secondary, p.bg_elevated);
            }
            if !info.asset_name.is_empty() {
                miuix_badge(ui, &info.asset_name, p.text_secondary, p.bg_elevated);
            }
        });
        ui.add_space(4.0);
        ScrollArea::vertical()
            .id_salt("update_notes_scroll")
            .max_height(130.0)
            .show(ui, |ui| {
                let body = if info.release_notes.trim().is_empty() {
                    "暂无更新说明。"
                } else {
                    info.release_notes.trim()
                };
                ui.add(
                    egui::Label::new(
                        RichText::new(body)
                            .font(regular_font(11.5))
                            .color(p.text_secondary),
                    )
                    .wrap(),
                );
            });
    });
}

impl Drop for WatchGameApp {
    fn drop(&mut self) {
        self.client.send(UiCmd::SetProcessScanActive(false));
        self.client.send(UiCmd::SetUpdatePolling(false));
    }
}

impl eframe::App for WatchGameApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.client.has_daemon_exited() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }

        // 首帧精确居中校准（抵消标题栏与边框偏移）
        if !self.centered_once {
            self.centered_once =
                crate::window_layout::center_window_once(&self.hwnd_cache, WINDOW_TITLE);
        }

        let state = self.client.snapshot_state();
        if (!self.has_draft_config || state.config_dirty_sync) && state.config.is_some() {
            if let Some(ref cfg) = state.config {
                self.draft_config = cfg.clone();
                self.has_draft_config = true;
            }
            self.client.clear_config_sync_flag();
        }

        // 每 2s 轮询系统深浅色以支持 ThemeMode::Auto
        if self.last_system_theme_poll.elapsed() >= Duration::from_secs(2) {
            self.last_system_theme_poll = Instant::now();
            self.system_dark = detect_windows_dark_mode();
        }

        let is_dark = resolve_is_dark(self.draft_config.general.theme_mode, self.system_dark);
        let palette = MiuixPalette::for_dark(is_dark);

        if self.applied_dark != Some(is_dark) {
            apply_miuix_visuals(ctx, &palette);
            self.dwm_synced_once =
                sync_window_dwm_theme(&self.hwnd_cache, WINDOW_TITLE, &palette);
            self.applied_dark = Some(is_dark);
        } else if !self.dwm_synced_once {
            self.dwm_synced_once =
                sync_window_dwm_theme(&self.hwnd_cache, WINDOW_TITLE, &palette);
        }

        egui::SidePanel::left("wg_sidebar")
            .resizable(false)
            .exact_width(196.0)
            .frame(
                Frame::new()
                    .fill(palette.bg_surface)
                    .stroke(Stroke::new(1.0_f32, palette.border_hairline))
                    .inner_margin(Margin::same(12)),
            )
            .show(ctx, |ui| self.render_sidebar(ui, &palette, &state));

        egui::TopBottomPanel::top("wg_topbar")
            .frame(Frame::NONE)
            .show(ctx, |ui| self.render_header(ui, &palette, &state));

        if self.is_low_il {
            egui::TopBottomPanel::top("wg_low_il_banner")
                .frame(
                    Frame::new()
                        .fill(palette.status_warn_soft)
                        .stroke(Stroke::new(1.0_f32, palette.status_warn))
                        .inner_margin(Margin::symmetric(14, 7)),
                )
                .show(ctx, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let (icon_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                        miuix_warning_icon(
                            ui.painter(),
                            icon_rect.center(),
                            6.5,
                            palette.status_warn_text,
                        );
                        ui.label(
                            RichText::new(
                                "当前位于低完整性目录（Low IL），已自动切换单进程前台模式（系统托盘不可用）。如需后台托盘常驻，请运行 %LOCALAPPDATA%\\WatchGame\\WatchGame.exe 或复制到常规目录。",
                            )
                            .font(regular_font(12.0))
                            .color(palette.status_warn_text),
                        );
                    });
                });
        }

        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(palette.bg_canvas)
                    .inner_margin(Margin::same(12)),
            )
            .show(ctx, |ui| {
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.active_tab {
                        Tab::Realtime => self.render_realtime(ui, &palette, &state),
                        Tab::HudStudio => self.render_hud_studio(ui, &palette),
                        Tab::History => self.render_history(ui, &palette, &state),
                        Tab::GamesAndProcesses => {
                            self.render_games_and_processes(ui, &palette, &state)
                        }
                        Tab::Diagnostics => self.render_diagnostics(ui, &palette, &state),
                    });
            });

        // Show latest toast (local UI toast takes precedence if newer).
        let active_toast = match (&self.local_toast, &state.toast) {
            (Some(a), Some(b)) => {
                if a.2 >= b.2 {
                    Some(a)
                } else {
                    Some(b)
                }
            }
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        if let Some((msg, is_err, ts)) = active_toast {
            let elapsed = ts.elapsed().as_secs_f32();
            if elapsed < 4.0 {
                let alpha = if elapsed > 3.2 {
                    ((4.0 - elapsed) / 0.8).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                miuix_toast(ctx, &palette, msg, *is_err, alpha);
            }
        }

        ctx.request_repaint_after(Duration::from_millis(250));
    }
}
