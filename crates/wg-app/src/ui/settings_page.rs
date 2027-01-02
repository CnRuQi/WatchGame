use chrono::{DateTime, Local};
use eframe::egui::{self, Margin, RichText, ScrollArea, Sense, Ui, Vec2};
use wg_core::config::{ProxyMode, ThemeMode};
use wg_core::model::{EtwStatus, PawnIoStatus, UpdateInfo, UpdateStatus};
use wg_core::{APP_VERSION, GITHUB_REPO};

use super::charts::draw_handle_chart;
use super::client::{UiCmd, UiSharedState};
use super::theme::{
    bold_font, format_bytes, format_duration, format_speed_kb, mono_font, open_url, regular_font,
    MiuixPalette, SELF_CHECK_KPI_H, SETTINGS_CARD_MIN_H,
};
use super::widgets::{
    miuix_badge, miuix_brand_logo, miuix_button, miuix_card, miuix_card_min_height, miuix_divider,
    miuix_inset_box, miuix_kpi_tile, miuix_progress_bar, miuix_section_header, miuix_segmented,
    miuix_setting_row, miuix_slider, miuix_source_badge, miuix_status_chip, miuix_switch,
    miuix_text_edit, miuix_warning_icon, ButtonShape, ButtonTone,
};
use super::settings_extra::{
    render_alerts_and_benchmark_card, render_cache_cleanup_card, render_driver_optimization_card,
};
use super::UiViewCtx;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsSubTab {
    General,
    Updates,
    SelfCheck,
}

#[derive(Debug)]
pub struct SettingsPage {
    subtab: SettingsSubTab,
    mock_exe_name: String,
    is_portable: bool,
    confirm_clear_all_cache: bool,
    capturing_bench_hotkey: bool,
}

impl SettingsPage {
    pub fn new(is_portable: bool) -> Self {
        Self {
            subtab: SettingsSubTab::General,
            mock_exe_name: "StarRail.exe".to_string(),
            is_portable,
            confirm_clear_all_cache: false,
            capturing_bench_hotkey: false,
        }
    }

    pub fn needs_stats_poll(&self) -> bool {
        self.subtab == SettingsSubTab::SelfCheck
    }

    fn effective_is_portable(&self, state: &UiSharedState) -> bool {
        state
            .update_state
            .as_ref()
            .map(|u| u.is_portable)
            .unwrap_or(self.is_portable)
    }

    fn save_update_cfg_if_dirty(&self, ctx: &UiViewCtx<'_>) {
        let dirty = ctx
            .state
            .config
            .as_ref()
            .is_none_or(|c| c.update != ctx.draft_config.update);
        if dirty {
            ctx.client
                .send(UiCmd::SaveConfigQuiet(Box::new(ctx.draft_config.clone())));
        }
    }

    /// Returns `true` when the user switched subtabs (caller syncs `SetStatsPolling`).
    pub fn render(&mut self, ui: &mut Ui, ctx: &mut UiViewCtx<'_>) -> bool {
        let p = ctx.palette;
        let prev_sub = self.subtab;

        let mut save_top_requested = false;
        miuix_card(ui, p, Margin::symmetric(14, 8), |ui| {
            ui.horizontal(|ui| {
                let opts = [
                    ("常规与外观", SettingsSubTab::General),
                    ("软件更新与关于", SettingsSubTab::Updates),
                    ("系统自检", SettingsSubTab::SelfCheck),
                ];
                miuix_segmented(ui, p, "settings_subtab_seg", &opts, &mut self.subtab);
                if self.subtab == SettingsSubTab::General {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if miuix_button(
                            ui,
                            p,
                            "保存设置",
                            Vec2::new(88.0, 28.0),
                            ButtonTone::Primary,
                            ButtonShape::Pill,
                            true,
                        )
                        .clicked()
                        {
                            save_top_requested = true;
                        }
                    });
                }
            });
        });
        if save_top_requested {
            ctx.client
                .send(UiCmd::SaveConfig(Box::new(ctx.draft_config.clone())));
        }

        let changed = self.subtab != prev_sub;
        if changed {
            match self.subtab {
                SettingsSubTab::Updates => ctx.client.send(UiCmd::GetUpdateState),
                SettingsSubTab::SelfCheck => {
                    ctx.client.send(UiCmd::RefreshStorageStats);
                    ctx.client.send(UiCmd::RefreshCacheSummary);
                }
                SettingsSubTab::General => {}
            }
        }

        ui.add_space(10.0);

        match self.subtab {
            SettingsSubTab::General => self.render_general(ui, ctx),
            SettingsSubTab::Updates => self.render_updates(ui, ctx),
            SettingsSubTab::SelfCheck => self.render_self_check(ui, ctx),
        }
        changed
    }

    fn render_general(&mut self, ui: &mut Ui, ctx: &mut UiViewCtx<'_>) {
        let avail = ui.available_width();
        let mut save_settings = false;
        let mut theme_changed_quiet = false;

        if avail >= 720.0 {
            ui.columns(2, |cols| {
                self.render_general_left(&mut cols[0], ctx, &mut save_settings, &mut theme_changed_quiet);
                self.render_general_right(&mut cols[1], ctx);
            });
        } else {
            self.render_general_left(ui, ctx, &mut save_settings, &mut theme_changed_quiet);
            ui.add_space(10.0);
            self.render_general_right(ui, ctx);
        }

        if theme_changed_quiet {
            ctx.client
                .send(UiCmd::SaveConfigQuiet(Box::new(ctx.draft_config.clone())));
        }
        if save_settings {
            ctx.client
                .send(UiCmd::SaveConfig(Box::new(ctx.draft_config.clone())));
        }
        ui.add_space(10.0);
        render_alerts_and_benchmark_card(ui, ctx, &mut self.capturing_bench_hotkey);
        ui.add_space(10.0);
        render_driver_optimization_card(ui, ctx);
    }

    fn render_general_left(
        &self,
        ui: &mut Ui,
        ctx: &mut UiViewCtx<'_>,
        save_settings: &mut bool,
        theme_changed_quiet: &mut bool,
    ) {
        let p = ctx.palette;
        let g = &mut ctx.draft_config.general;

        miuix_card_min_height(ui, p, Margin::same(16), SETTINGS_CARD_MIN_H, |ui| {
            miuix_section_header(ui, p, "常规与启动", None);
            ui.add_space(8.0);

            miuix_setting_row(ui, p, "界面外观", Some("即时切换云白浅色与曜石深色"), |ui| {
                let opts = [
                    ("跟随系统", ThemeMode::Auto),
                    ("云白浅色", ThemeMode::Light),
                    ("曜石深色", ThemeMode::Dark),
                ];
                if miuix_segmented(ui, p, "diag_theme_seg", &opts, &mut g.theme_mode) {
                    *theme_changed_quiet = true;
                }
            });
            ui.add_space(6.0);
            miuix_divider(ui, p, 0.0);
            ui.add_space(6.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                ui.label(RichText::new("采集间隔快捷档").font(regular_font(11.5)).color(p.text_secondary));
                for ms in [250u64, 500, 1000, 2000] {
                    let sel = g.sample_interval_ms == ms;
                    if miuix_button(ui, p, &format!("{ms}ms"), Vec2::new(56.0, 22.0), if sel { ButtonTone::Primary } else { ButtonTone::Secondary }, ButtonShape::Pill, true).clicked() {
                        g.sample_interval_ms = ms;
                        *theme_changed_quiet = true;
                    }
                }
            });
            let mut interval_f = g.sample_interval_ms as f32;
            let interval_str = format!("{} ms", g.sample_interval_ms);
            if miuix_slider(ui, p, "采样周期 (实时生效)", &mut interval_f, 250.0..=5000.0, p.primary_accent, &interval_str).changed() {
                g.sample_interval_ms = (interval_f / 50.0).round() as u64 * 50;
            }
            let mut slow_f = g.slow_sensor_interval_secs as f32;
            let slow_str = format!("{} s", g.slow_sensor_interval_secs);
            if miuix_slider(ui, p, "慢总线周期", &mut slow_f, 5.0..=120.0, p.primary_accent, &slow_str).changed() {
                g.slow_sensor_interval_secs = slow_f.round() as u64;
            }

            ui.add_space(4.0);
            miuix_switch(ui, p, "gen_sleep", &mut g.idle_sleep_enabled, "托盘空闲自动降频（深度休眠并修剪内存）");
            miuix_switch(ui, p, "gen_procsnap", &mut g.record_process_snapshots, "游戏中每 60s 记录 Top 进程快照");
            miuix_switch(ui, p, "gen_autostart", &mut g.autostart, "开机自启动（最小化到托盘）");
            ui.add_enabled_ui(g.autostart, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                    ui.label(RichText::new("开机延迟").font(regular_font(11.5)).color(p.text_secondary));
                    for d in [0u32, 10, 30, 60] {
                        let lbl = if d == 0 { "无".to_string() } else { format!("{d}s") };
                        if miuix_button(ui, p, &lbl, Vec2::new(42.0, 22.0), if g.autostart_delay_secs == d { ButtonTone::Primary } else { ButtonTone::Secondary }, ButtonShape::Pill, g.autostart).clicked() {
                            g.autostart_delay_secs = d;
                        }
                    }
                    if !g.autostart {
                        ui.label(RichText::new("开启自启后可调").font(regular_font(10.5)).color(p.text_tertiary));
                    }
                });
                let mut delay_f = g.autostart_delay_secs as f32;
                let delay_str = format!("{} s", g.autostart_delay_secs);
                if miuix_slider(ui, p, "开机延迟启动", &mut delay_f, 0.0..=300.0, p.primary_accent, &delay_str).changed() {
                    g.autostart_delay_secs = delay_f.round().clamp(0.0, 300.0) as u32;
                }
            });

            let _ = save_settings;
        });
    }

    fn render_general_right(&mut self, ui: &mut Ui, ctx: &mut UiViewCtx<'_>) {
        let p = ctx.palette;
        let r = &mut ctx.draft_config.reports;
        miuix_card_min_height(ui, p, Margin::same(16), SETTINGS_CARD_MIN_H, |ui| {
            miuix_section_header(ui, p, "报告、留存与天气", None);
            ui.add_space(6.0);
            miuix_switch(ui, p, "rep_no_popup", &mut r.disable_auto_popup, "禁用自动弹出（默认开，安静后台落库）");
            miuix_switch(ui, p, "rep_after_game", &mut r.popup_report_after_game, "游戏结束后自动唤起历史报告（需关闭上一项）");
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                ui.label(RichText::new("保留最近会话").font(regular_font(11.5)).color(p.text_secondary));
                for n in [0u32, 20, 50, 100, 500] {
                    let lbl = if n == 0 { "无限制".to_string() } else { format!("{n}") };
                    if miuix_button(ui, p, &lbl, Vec2::new(50.0, 22.0), if r.max_retained_sessions == n { ButtonTone::Primary } else { ButtonTone::Secondary }, ButtonShape::Pill, true).clicked() {
                        r.max_retained_sessions = n;
                    }
                }
            });
            miuix_switch(ui, p, "rep_weather", &mut r.show_weather_location, "显示天气与位置信息（默认关 · 零联网）");
            if r.show_weather_location {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("城市").font(regular_font(11.5)).color(p.text_secondary));
                    miuix_text_edit(ui, p, &mut r.weather_city, "留空按 IP 定位，如北京", 180.0);
                    ui.label(RichText::new("刷新(分)").font(regular_font(11.5)).color(p.text_secondary));
                    ui.add(egui::DragValue::new(&mut r.weather_refresh_mins).range(10..=180));
                });
            }
            ui.add_space(10.0);
            miuix_divider(ui, p, 0.0);
            ui.add_space(10.0);
            miuix_section_header(ui, p, "联调与守护控制", None);
            ui.add_space(6.0);
            miuix_inset_box(ui, p, Margin::same(10), |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("模拟进程名")
                            .font(regular_font(12.0))
                            .color(p.text_secondary),
                    );
                    let w = (ui.available_width() - 8.0).max(120.0);
                    miuix_text_edit(ui, p, &mut self.mock_exe_name, "StarRail.exe", w);
                });
                ui.add_space(10.0);
                // Wrap button in `ui.horizontal` so `ui.columns(2)` never stretches it full width (V-03).
                ui.horizontal(|ui| {
                    let is_mock_running = ctx
                        .state
                        .snapshot
                        .active_session
                        .as_ref()
                        .is_some_and(|s| s.is_mock);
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
                            ctx.client
                                .send(UiCmd::StartMockSession(self.mock_exe_name.clone()));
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
                        ctx.client.send(UiCmd::StopMockSession);
                    }
                });
            });

            ui.add_space(14.0);
            miuix_divider(ui, p, 0.0);
            ui.add_space(12.0);

            miuix_setting_row(
                ui,
                p,
                "后台守护进程",
                Some("终止 WatchGame 常驻采集与托盘服务"),
                |ui| {
                    if miuix_button(
                        ui,
                        p,
                        "退出后台守护进程",
                        Vec2::new(126.0, 30.0),
                        ButtonTone::Danger,
                        ButtonShape::Pill,
                        true,
                    )
                    .clicked()
                    {
                        ctx.client.send(UiCmd::ShutdownDaemon);
                    }
                },
            );
        });
    }

    fn render_updates(&mut self, ui: &mut Ui, ctx: &mut UiViewCtx<'_>) {
        let p = ctx.palette;
        let state = ctx.state;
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

        miuix_card_min_height(ui, p, Margin::same(16), SETTINGS_CARD_MIN_H, |ui| {
            ui.horizontal_wrapped(|ui| {
                miuix_brand_logo(ui, p, 40.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("WatchGame")
                                .font(bold_font(15.0))
                                .color(p.text_primary),
                        );
                        miuix_badge(ui, &format!("v{current_ver}"), p.primary_text, p.primary_soft);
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
                            (ctx.toast_fn)(err, true);
                        }
                    }
                });
            });

            ui.add_space(12.0);
            miuix_inset_box(ui, p, Margin::same(14), |ui| {
                let ucfg = &mut ctx.draft_config.update;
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
                        miuix_text_edit(
                            ui,
                            p,
                            &mut ucfg.custom_proxy_url,
                            "例如 http://127.0.0.1:7890 或 socks5://127.0.0.1:1080",
                            w,
                        );
                    });
                }

                ui.add_space(8.0);
                miuix_divider(ui, p, 0.0);
                ui.add_space(8.0);

                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(22.0, 8.0);
                    miuix_switch(ui, p, "upd_prerelease", &mut ucfg.include_prerelease, "包含测试版 (Beta)");
                    miuix_switch(ui, p, "upd_auto_check", &mut ucfg.auto_check_on_startup, "启动时自动检查更新");
                });
            });

            ui.add_space(12.0);
            match status {
                None | Some(UpdateStatus::Idle) => {
                    miuix_status_chip(ui, "尚未检查更新", p.text_tertiary, p.text_secondary, p.bg_elevated);
                }
                Some(UpdateStatus::Checking) => {
                    miuix_status_chip(ui, "正在检查 GitHub 更新…", p.primary_accent, p.primary_text, p.primary_soft);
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
                            miuix_badge(ui, &format_bytes(info.size_bytes), p.text_secondary, p.bg_elevated);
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
                        format!("{} · {}", format_bytes(*downloaded_bytes), format_speed_kb(*speed_kb_s))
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
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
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
                                ctx.client.send(UiCmd::CancelUpdateDownload);
                            }
                        });
                    });
                }
                Some(UpdateStatus::ReadyToInstall { info, .. }) => {
                    miuix_status_chip(
                        ui,
                        &format!("v{} 已下载并校验通过，可立即安装重启", info.version),
                        p.status_ok,
                        p.status_ok_text,
                        p.status_ok_soft,
                    );
                    ui.add_space(6.0);
                    render_release_notes_box(ui, p, info);
                }
                Some(UpdateStatus::Applying) => {
                    miuix_status_chip(ui, "正在重启更新…", p.primary_accent, p.primary_text, p.primary_soft);
                }
                Some(UpdateStatus::Error(err)) => {
                    miuix_inset_box(ui, p, Margin::symmetric(12, 9), |ui| {
                        ui.horizontal_wrapped(|ui| {
                            let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                            miuix_warning_icon(ui.painter(), icon_rect.center(), 6.5, p.status_danger_text);
                            ui.label(
                                RichText::new(format!("更新出错：{err}"))
                                    .font(regular_font(12.0))
                                    .color(p.status_danger_text),
                            );
                        });
                    });
                }
            }

            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                if miuix_button(
                    ui,
                    p,
                    if matches!(status, Some(UpdateStatus::Checking)) { "检查中…" } else { "检查更新" },
                    Vec2::new(88.0, 30.0),
                    ButtonTone::Tonal,
                    ButtonShape::Pill,
                    !is_busy,
                )
                .clicked()
                {
                    self.save_update_cfg_if_dirty(ctx);
                    ctx.client.send(UiCmd::CheckForUpdates);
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
                    self.save_update_cfg_if_dirty(ctx);
                    ctx.client.send(UiCmd::DownloadUpdate);
                }

                if miuix_button(
                    ui,
                    p,
                    "立即安装并重启",
                    Vec2::new(118.0, 30.0),
                    if is_ready { ButtonTone::Primary } else { ButtonTone::Secondary },
                    ButtonShape::Pill,
                    is_ready,
                )
                .clicked()
                {
                    ctx.client.send(UiCmd::ApplyDownloadedUpdate);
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
                        (ctx.toast_fn)(err, true);
                    }
                }
            });
        });
    }

    fn render_self_check(&mut self, ui: &mut Ui, ctx: &mut UiViewCtx<'_>) {
        let p = ctx.palette;
        let snap = &ctx.state.snapshot;
        let diag = &snap.diagnostics;
        let avail = ui.available_width();

        let kpis = [
            (
                "当前句柄数",
                format!("{}", diag.handle_count),
                format!("基线 {} · 差值 {:+}", diag.handle_baseline, diag.handle_delta),
                p.primary_text,
                if diag.handle_delta > 15 { p.status_warn_text } else { p.status_ok_text },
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
                ctx.state
                    .storage_stats
                    .as_ref()
                    .map(|st| format_bytes(st.db_size_bytes))
                    .unwrap_or_else(|| "--".to_string()),
                ctx.state
                    .storage_stats
                    .as_ref()
                    .map(|st| format!("{} 会话 · {} 样本", st.session_count, st.sample_count))
                    .unwrap_or_else(|| "正在读取统计…".to_string()),
                p.primary_text,
                p.text_secondary,
            ),
        ];

        if avail >= 580.0 {
            ui.columns(4, |cols| {
                for (i, (label, val, sub, vc, sc)) in kpis.iter().enumerate() {
                    miuix_kpi_tile(&mut cols[i], p, label, val, sub, *vc, *sc, SELF_CHECK_KPI_H);
                }
            });
        } else {
            ui.columns(2, |cols| {
                for (i, (label, val, sub, vc, sc)) in kpis.iter().enumerate() {
                    let c = i % 2;
                    if i >= 2 {
                        cols[c].add_space(8.0);
                    }
                    miuix_kpi_tile(&mut cols[c], p, label, val, sub, *vc, *sc, SELF_CHECK_KPI_H);
                }
            });
        }

        ui.add_space(10.0);

        // Unified sensor sources, ETW packet loss health & PawnIO status guidance.
        miuix_card(ui, p, Margin::same(14), |ui| {
            ui.horizontal_wrapped(|ui| {
                miuix_section_header(ui, p, "采集源与健康度", None);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if miuix_button(
                        ui,
                        p,
                        "导出诊断报告 (.json)",
                        Vec2::new(142.0, 26.0),
                        ButtonTone::Tonal,
                        ButtonShape::Pill,
                        true,
                    )
                    .on_hover_text("导出脱敏配置、当前快照、ETW 健康度及最近 100 行当日日志（自动隐藏代理与城市等隐私）")
                    .clicked()
                    {
                        let filename = format!(
                            "diagnostics-{}.json",
                            Local::now().format("%Y%m%d-%H%M%S")
                        );
                        let out_path = wg_core::config::AppConfig::default_data_dir()
                            .join(filename)
                            .to_string_lossy()
                            .to_string();
                        ctx.client.send(UiCmd::ExportDiagnostics(out_path));
                    }
                });
            });
            if let Some((ref msg, is_err)) = ctx.state.last_diag_export {
                ui.add_space(4.0);
                miuix_badge(
                    ui,
                    msg,
                    if is_err { p.status_danger_text } else { p.status_ok_text },
                    if is_err { p.status_danger_soft } else { p.status_ok_soft },
                );
            }
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 5.0);
                let usage_src = if snap.cpu.usage_source.is_empty() { "PDH" } else { &snap.cpu.usage_source };
                let temp_src = if snap.cpu.temp_source.is_empty() { "unavailable" } else { &snap.cpu.temp_source };
                let pwr_src = if snap.cpu.power_source.is_empty() { "unavailable" } else { &snap.cpu.power_source };
                let gpu_src = snap.gpus.first().map(|g| g.backend.as_str()).unwrap_or("无");
                let etw_tag = match &snap.etw_status {
                    EtwStatus::Active => "ETW 活跃",
                    EtwStatus::AccessDeniedNeedsAdmin => "ETW 需提权",
                    EtwStatus::Failed(_) => "ETW 异常",
                    EtwStatus::Stopped => "ETW 停止",
                };

                ui.label(RichText::new("CPU占用").font(regular_font(11.0)).color(p.text_tertiary));
                miuix_source_badge(ui, p, usage_src);
                ui.label(RichText::new("CPU温度").font(regular_font(11.0)).color(p.text_tertiary));
                miuix_source_badge(ui, p, temp_src);
                ui.label(RichText::new("CPU功耗").font(regular_font(11.0)).color(p.text_tertiary));
                miuix_source_badge(ui, p, pwr_src);
                ui.label(RichText::new("GPU").font(regular_font(11.0)).color(p.text_tertiary));
                miuix_source_badge(ui, p, gpu_src);
                ui.label(RichText::new("帧率").font(regular_font(11.0)).color(p.text_tertiary));
                miuix_source_badge(ui, p, etw_tag);
            });

            ui.add_space(6.0);
            miuix_inset_box(ui, p, Margin::symmetric(12, 8), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(16.0, 4.0);
                    let loss_col = if diag.etw_events_lost > 0 || diag.etw_buffers_lost > 0 {
                        p.status_warn_text
                    } else {
                        p.status_ok_text
                    };
                    ui.label(
                        RichText::new(format!("ETW 丢事件: {}", diag.etw_events_lost))
                            .font(mono_font(11.0))
                            .color(loss_col),
                    );
                    ui.label(
                        RichText::new(format!("ETW 丢缓冲: {}", diag.etw_buffers_lost))
                            .font(mono_font(11.0))
                            .color(loss_col),
                    );
                    ui.label(
                        RichText::new(format!("解码回退: {}", diag.etw_decode_fallback_count))
                            .font(mono_font(11.0))
                            .color(p.text_secondary),
                    );
                });
            });

            ui.add_space(6.0);
            let (pawn_msg, pawn_fg, pawn_bg, show_pawn_link) = match &snap.cpu.pawnio_status {
                PawnIoStatus::Installed { version } => (
                    format!("PawnIO v{version} 已就绪（核心级 MSR 温度/功耗可用）"),
                    p.status_ok_text,
                    p.status_ok_soft,
                    false,
                ),
                PawnIoStatus::NeedsAdmin => (
                    "PawnIO 已安装，但需管理员权限开启核心级 MSR（当前回退 PDH EMI / ACPI）".to_string(),
                    p.status_warn_text,
                    p.status_warn_soft,
                    false,
                ),
                PawnIoStatus::TooOld { version } => (
                    format!(
                        "PawnIO 版本过旧 ({})，请升级至 >= 2.1.0",
                        version.as_deref().unwrap_or("未知")
                    ),
                    p.status_warn_text,
                    p.status_warn_soft,
                    true,
                ),
                PawnIoStatus::NotInstalled => (
                    "未检测到 PawnIO 驱动（当前使用 PDH EMI / ACPI 回退；WatchGame 不内置驱动本体）".to_string(),
                    p.text_secondary,
                    p.bg_elevated,
                    true,
                ),
                PawnIoStatus::ModuleMissing { file } => (
                    format!("缺少 PawnIO.Modules 签名模块: {file}（应位于程序目录 modules\\）"),
                    p.status_warn_text,
                    p.status_warn_soft,
                    true,
                ),
                PawnIoStatus::Unsupported(reason) => (
                    format!("当前平台不支持 PawnIO MSR: {reason}"),
                    p.text_tertiary,
                    p.bg_elevated,
                    false,
                ),
                PawnIoStatus::Unknown => (
                    "正在探测 PawnIO 驱动状态…".to_string(),
                    p.text_tertiary,
                    p.bg_elevated,
                    false,
                ),
            };
            miuix_inset_box(ui, p, Margin::symmetric(12, 8), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);
                    miuix_badge(ui, "PawnIO", pawn_fg, pawn_bg);
                    ui.label(RichText::new(pawn_msg).font(regular_font(11.5)).color(pawn_fg));
                    if show_pawn_link {
                        let url = "https://pawnio.eu";
                        let resp = ui.add(
                            egui::Label::new(
                                RichText::new("前往 pawnio.eu")
                                    .font(bold_font(11.0))
                                    .color(p.primary_text)
                                    .underline(),
                            )
                            .sense(Sense::click()),
                        );
                        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            if let Err(err) = open_url(url) {
                                (ctx.toast_fn)(err, true);
                            }
                        }
                    }
                });
            });
        });

        ui.add_space(10.0);
        render_cache_cleanup_card(ui, ctx, &mut self.confirm_clear_all_cache);

        ui.add_space(10.0);

        miuix_card_min_height(ui, p, Margin::same(16), 240.0, |ui| {
            miuix_section_header(
                ui,
                p,
                "句柄零泄漏趋势",
                Some("持续监测 WatchGame 自身进程句柄基线偏移"),
            );
            ui.add_space(10.0);
            draw_handle_chart(ui, p, &diag.history, diag.handle_baseline, 180.0);
        });
    }
}

fn render_release_notes_box(ui: &mut Ui, p: &MiuixPalette, info: &UpdateInfo) {
    miuix_inset_box(ui, p, Margin::same(12), |ui| {
        ui.horizontal_wrapped(|ui| {
            let heading = if info.title.trim().is_empty() {
                format!("{} ({})", info.tag_name, info.version)
            } else {
                info.title.clone()
            };
            ui.label(RichText::new(heading).font(bold_font(12.5)).color(p.text_primary));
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
