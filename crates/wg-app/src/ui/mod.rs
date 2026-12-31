mod charts;
mod client;
mod games_page;
mod history_page;
mod overlay_page;
mod overview;
mod settings_extra;
mod settings_page;
mod theme;
mod widgets;

use std::sync::atomic::AtomicIsize;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align2, Color32, CornerRadius, Frame, Margin, Pos2, Rect, RichText, ScrollArea, Sense,
    Stroke, StrokeKind, Ui, Vec2, ViewportCommand,
};
use wg_core::config::AppConfig;
use wg_core::handle::OwnedWinHandle;
use wg_core::model::{PowerMode, UpdateStatus};
use wg_core::APP_VERSION;
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::System::Threading::WaitForSingleObject;

use self::client::{UiCmd, UiIpcClient, UiSharedState};
use self::games_page::GamesPage;
use self::history_page::HistoryPage;
use self::overlay_page::OverlayPage;
use self::overview::OverviewPage;
use self::settings_page::SettingsPage;
use self::theme::{
    apply_miuix_visuals, bold_font, cycle_theme_mode, detect_windows_dark_mode, format_duration,
    install_miuix_fonts, mono_font, regular_font, resolve_is_dark, sync_window_dwm_theme,
    theme_mode_short_label, theme_mode_tooltip, MiuixPalette, RADIUS_CONTROL, RADIUS_INNER,
};
use self::widgets::{
    miuix_badge, miuix_brand_logo, miuix_divider, miuix_status_chip, miuix_theme_icon, miuix_toast,
    miuix_warning_icon,
};

pub const WINDOW_TITLE: &str = "WatchGame 游戏硬件与帧率监控";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Realtime,
    HudStudio,
    History,
    GamesAndProcesses,
    SettingsAndUpdates,
}

impl Tab {
    const ALL: [(Tab, &'static str, &'static str); 5] = [
        (Tab::Realtime, "实时监控", "FPS / CPU / GPU / IO"),
        (Tab::HudStudio, "浮窗配置", "预览、样式与热键"),
        (Tab::History, "历史报告", "会话曲线与导出"),
        (Tab::GamesAndProcesses, "游戏与进程", "名单与 Top-30"),
        (Tab::SettingsAndUpdates, "设置与更新", "常规、更新与自检"),
    ];

    fn header_copy(self) -> (&'static str, &'static str) {
        match self {
            Tab::Realtime => ("实时监控", "首屏总览帧率、处理器、显卡、磁盘与网络走势"),
            Tab::HudStudio => ("浮窗配置", "实时预览并定制 Direct2D 无焦点游戏浮窗"),
            Tab::History => ("历史报告", "回顾 SQLite 游戏会话多指标曲线并支持导出"),
            Tab::GamesAndProcesses => ("游戏与进程", "管理精确白/黑名单与自动发现，按需扫 Top-30"),
            Tab::SettingsAndUpdates => ("设置与更新", "外观、传感器、软件更新及自身资源自检"),
        }
    }
}

pub struct UiViewCtx<'a> {
    pub palette: &'a MiuixPalette,
    pub state: &'a UiSharedState,
    pub client: &'a UiIpcClient,
    pub draft_config: &'a mut AppConfig,
    pub toast_fn: &'a mut dyn FnMut(String, bool),
}

pub struct WatchGameApp {
    client: UiIpcClient,
    active_tab: Tab,
    draft_config: AppConfig,
    has_draft_config: bool,
    overview: OverviewPage,
    overlay_page: OverlayPage,
    history_page: HistoryPage,
    games_page: GamesPage,
    settings_page: SettingsPage,
    open_overlay_event: Option<OwnedWinHandle>,
    open_history_event: Option<OwnedWinHandle>,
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
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        daemon_pid: Option<u32>,
        initial_tab: Option<Tab>,
    ) -> Self {
        install_miuix_fonts(&cc.egui_ctx);
        let system_dark = detect_windows_dark_mode();
        apply_miuix_visuals(&cc.egui_ctx, &MiuixPalette::for_dark(system_dark));
        let client = UiIpcClient::spawn(daemon_pid, cc.egui_ctx.clone());
        let is_low_il = wg_core::handle::is_low_integrity_process();
        let is_portable = wg_core::is_portable_mode();
        Self {
            client,
            active_tab: initial_tab.unwrap_or(Tab::Realtime),
            draft_config: AppConfig::default(),
            has_draft_config: false,
            overview: OverviewPage::new(),
            overlay_page: OverlayPage::new(),
            history_page: HistoryPage::new(),
            games_page: GamesPage::new(),
            settings_page: SettingsPage::new(is_portable),
            open_overlay_event: crate::daemon::create_open_overlay_tab_event(),
            open_history_event: crate::daemon::create_open_history_tab_event(),
            is_low_il, is_portable, centered_once: false, dwm_synced_once: false,
            hwnd_cache: AtomicIsize::new(0), system_dark,
            last_system_theme_poll: Instant::now(), applied_dark: Some(system_dark), local_toast: None,
        }
    }

    fn effective_is_portable(&self, state: &UiSharedState) -> bool {
        state.update_state.as_ref().map(|u| u.is_portable).unwrap_or(self.is_portable)
    }

    fn sync_polling_flags(&self) {
        let scan_procs = self.active_tab == Tab::GamesAndProcesses && self.games_page.is_scanning_procs();
        let poll_stats = self.active_tab == Tab::SettingsAndUpdates && self.settings_page.needs_stats_poll();
        let poll_updates = self.active_tab == Tab::SettingsAndUpdates;
        self.client.send(UiCmd::SetProcessScanActive(scan_procs));
        self.client.send(UiCmd::SetStatsPolling(poll_stats));
        self.client.send(UiCmd::SetUpdatePolling(poll_updates));
    }

    fn switch_tab(&mut self, next: Tab) {
        if self.active_tab == next { return; }
        if self.active_tab == Tab::HudStudio { self.overlay_page.release_preview_resources(); }
        self.active_tab = next;
        if next == Tab::History {
            self.client.send(UiCmd::RefreshSessions);
        } else if next == Tab::SettingsAndUpdates {
            self.client.send(UiCmd::GetUpdateState);
            if self.settings_page.needs_stats_poll() { self.client.send(UiCmd::RefreshStorageStats); }
        }
        self.sync_polling_flags();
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
                    ui.label(RichText::new("WatchGame").font(bold_font(15.5)).color(p.text_primary));
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        miuix_badge(ui, &format!("v{APP_VERSION}"), p.primary_text, p.primary_soft);
                        miuix_badge(ui, if is_portable { "便携版" } else { "安装版" }, p.text_secondary, p.bg_surface);
                    });
                });
            });
            ui.add_space(12.0);
            miuix_divider(ui, p, 2.0);
            ui.add_space(8.0);
            for (tab, title, sub) in Tab::ALL {
                let sel = self.active_tab == tab;
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 46.0), Sense::click());
                let fill = if sel { p.primary_soft } else if resp.hovered() {
                    if p.is_dark { p.bg_elevated } else { Color32::from_rgb(0xE6, 0xEA, 0xF0) }
                } else { Color32::TRANSPARENT };
                let painter = ui.painter();
                painter.rect_filled(rect, CornerRadius::same(RADIUS_INNER), fill);
                if sel {
                    let bar = Rect::from_center_size(Pos2::new(rect.left() + 5.0, rect.center().y), Vec2::new(3.5, 22.0));
                    painter.rect_filled(bar, CornerRadius::same(2), p.primary_accent);
                }
                let tx = rect.left() + 14.0;
                painter.text(Pos2::new(tx, rect.center().y - 7.5), Align2::LEFT_CENTER, title, if sel { bold_font(12.5) } else { regular_font(12.5) }, if sel { p.primary_text } else { p.text_primary });
                painter.text(Pos2::new(tx, rect.center().y + 8.5), Align2::LEFT_CENTER, sub, regular_font(10.0), if sel { p.text_secondary } else { p.text_tertiary });
                if resp.clicked() { self.switch_tab(tab); }
                ui.add_space(3.0);
            }
            ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                ui.add_space(4.0);
                let (ct, dc, tc, fc) = if state.connected {
                    ("守护进程已连接", p.status_ok, p.status_ok_text, p.status_ok_soft)
                } else {
                    ("等待守护进程...", p.status_warn, p.status_warn_text, p.status_warn_soft)
                };
                miuix_status_chip(ui, ct, dc, tc, fc);
                ui.add_space(6.0);
                let diag = &state.snapshot.diagnostics;
                ui.label(RichText::new(format!("句柄 {} (Δ{:+})", diag.handle_count, diag.handle_delta)).font(mono_font(10.5)).color(if diag.handle_delta > 15 { p.status_warn_text } else { p.text_tertiary }));
                let mode_text = match state.snapshot.power_mode {
                    PowerMode::InGameOverlay => "状态：游戏监测",
                    PowerMode::DesktopVisible => "状态：控制台活跃",
                    PowerMode::TrayIdle => "状态：后台节能",
                };
                ui.label(RichText::new(mode_text).font(regular_font(11.0)).color(p.text_secondary));
                ui.add_space(6.0);
                let mode = self.draft_config.general.theme_mode;
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 34.0), Sense::click());
                let bg = if resp.hovered() { p.bg_hover } else { p.bg_surface };
                let painter = ui.painter();
                painter.rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), bg);
                painter.rect_stroke(rect, CornerRadius::same(RADIUS_CONTROL), Stroke::new(1.0_f32, p.border_hairline), StrokeKind::Inside);
                miuix_theme_icon(painter, Pos2::new(rect.left() + 18.0, rect.center().y), mode, p.text_primary, bg);
                painter.text(Pos2::new(rect.left() + 34.0, rect.center().y), Align2::LEFT_CENTER, format!("外观：{}", theme_mode_short_label(mode)), regular_font(11.5), p.text_primary);
                if resp.on_hover_text(theme_mode_tooltip(mode)).clicked() {
                    let next = cycle_theme_mode(mode);
                    self.draft_config.general.theme_mode = next;
                    self.client.send(UiCmd::SaveConfigQuiet(Box::new(self.draft_config.clone())));
                    self.local_toast = Some((format!("已切换外观为{}", theme_mode_short_label(next)), false, Instant::now()));
                }
                ui.add_space(4.0);
                miuix_divider(ui, p, 2.0);
            });
        });
    }

    fn render_header(&mut self, ui: &mut Ui, p: &MiuixPalette, state: &UiSharedState) {
        let (title, subtitle) = self.active_tab.header_copy();
        let full_rect = ui.max_rect();
        ui.horizontal_centered(|ui| {
            let right_w = if !state.snapshot.diagnostics.is_elevated { 368.0 } else { 270.0 };
            let left_w = (ui.available_width() - right_w).max(160.0);
            ui.allocate_ui_with_layout(Vec2::new(left_w, 42.0), egui::Layout::top_down(egui::Align::LEFT), |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.add(egui::Label::new(RichText::new(title).font(bold_font(16.5)).color(p.text_primary)).truncate());
                ui.add(egui::Label::new(RichText::new(subtitle).font(regular_font(11.5)).color(p.text_tertiary)).truncate());
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                // Single admin elevation pill in top bar (no duplicate buttons elsewhere).
                if !state.snapshot.diagnostics.is_elevated {
                    let btn = egui::Button::new(RichText::new("管理员提权").font(bold_font(11.5)).color(p.status_warn_text))
                        .fill(p.status_warn_soft)
                        .stroke(Stroke::new(1.0_f32, p.status_warn))
                        .corner_radius(CornerRadius::same(14))
                        .min_size(Vec2::new(86.0, 28.0));
                    if ui.add(btn).on_hover_text("以管理员身份重启并启用 ETW 帧率采集与 PawnIO MSR").clicked() {
                        self.client.send(UiCmd::RequestElevateRestart);
                    }
                }
                let preview_on = self.draft_config.overlay.preview_mode;
                let locked = self.draft_config.overlay.locked;
                Frame::new().fill(p.bg_surface).stroke(Stroke::new(1.0_f32, p.border_hairline)).corner_radius(CornerRadius::same(14)).inner_margin(Margin::same(2)).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        let lock_btn = egui::Button::new(RichText::new(if locked { "已锁定" } else { "锁定" }).font(regular_font(11.0)).color(if locked { p.primary_text } else { p.text_secondary }))
                            .fill(if locked { p.primary_soft } else { Color32::TRANSPARENT }).stroke(Stroke::NONE).corner_radius(CornerRadius::same(12)).min_size(Vec2::new(50.0, 24.0));
                        if ui.add(lock_btn).on_hover_text("切换浮窗锁定/鼠标穿透").clicked() {
                            self.draft_config.overlay.locked = !locked;
                            self.client.send(UiCmd::SetOverlayLocked(!locked));
                        }
                        let prev_btn = egui::Button::new(RichText::new(if preview_on { "预览中" } else { "预览" }).font(if preview_on { bold_font(11.0) } else { regular_font(11.0) }).color(if preview_on { p.primary_text } else { p.text_secondary }))
                            .fill(if preview_on { p.primary_soft } else { Color32::TRANSPARENT }).stroke(Stroke::NONE).corner_radius(CornerRadius::same(12)).min_size(Vec2::new(52.0, 24.0));
                        if ui.add(prev_btn).on_hover_text("临时在桌面预览浮窗（关闭主窗自动隐藏）").clicked() {
                            self.draft_config.overlay.preview_mode = !preview_on;
                            self.client.send(UiCmd::SetOverlayPreview(!preview_on));
                        }
                    });
                });
                if let Some(ref s) = state.snapshot.active_session {
                    let short = if s.exe_name.chars().count() > 14 { format!("{}…", s.exe_name.chars().take(12).collect::<String>()) } else { s.exe_name.clone() };
                    let tag = format!("{}{short} · {}", if s.is_mock { "模拟 " } else { "" }, format_duration(s.elapsed_secs));
                    miuix_status_chip(ui, &tag, p.status_ok, p.status_ok_text, p.status_ok_soft);
                } else {
                    miuix_status_chip(ui, "游戏待机", p.text_tertiary, p.text_secondary, p.bg_elevated);
                }
            });
        });
        let y = full_rect.bottom() - 0.5;
        ui.painter().line_segment([Pos2::new(full_rect.left() + 14.0, y), Pos2::new(full_rect.right() - 14.0, y)], Stroke::new(1.0_f32, p.border_hairline));
    }
}

impl Drop for WatchGameApp {
    fn drop(&mut self) {
        self.client.send(UiCmd::SetOverlayPreview(false));
        self.client.send(UiCmd::SetStatsPolling(false));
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
        if self.open_overlay_event.as_ref().is_some_and(|ev| unsafe { WaitForSingleObject(ev.as_win32(), 0) } == WAIT_OBJECT_0) {
            self.switch_tab(Tab::HudStudio);
        } else if self.open_history_event.as_ref().is_some_and(|ev| unsafe { WaitForSingleObject(ev.as_win32(), 0) } == WAIT_OBJECT_0) {
            self.switch_tab(Tab::History);
        }
        if !self.centered_once {
            self.centered_once = crate::window_layout::center_window_once(&self.hwnd_cache, WINDOW_TITLE);
        }
        let state = self.client.snapshot_state();
        self.overview.record_snapshot(&state.snapshot);
        if (!self.has_draft_config || state.config_dirty_sync) && state.config.is_some() {
            if let Some(ref cfg) = state.config {
                self.draft_config = cfg.clone();
                self.has_draft_config = true;
            }
            self.client.clear_config_sync_flag();
        }
        if self.last_system_theme_poll.elapsed() >= Duration::from_secs(2) {
            self.last_system_theme_poll = Instant::now();
            self.system_dark = detect_windows_dark_mode();
        }
        let is_dark = resolve_is_dark(self.draft_config.general.theme_mode, self.system_dark);
        let palette = MiuixPalette::for_dark(is_dark);
        if self.applied_dark != Some(is_dark) {
            apply_miuix_visuals(ctx, &palette);
            self.dwm_synced_once = sync_window_dwm_theme(&self.hwnd_cache, WINDOW_TITLE, &palette);
            self.applied_dark = Some(is_dark);
        } else if !self.dwm_synced_once {
            self.dwm_synced_once = sync_window_dwm_theme(&self.hwnd_cache, WINDOW_TITLE, &palette);
        }

        let sb = egui::SidePanel::left("wg_sidebar").resizable(false).exact_width(196.0)
            .frame(Frame::new().fill(palette.bg_sidebar).stroke(Stroke::NONE).inner_margin(Margin::same(12)))
            .show(ctx, |ui| self.render_sidebar(ui, &palette, &state)).response.rect;
        ctx.layer_painter(egui::LayerId::new(egui::Order::Middle, egui::Id::new("wg_sidebar_right_hairline")))
            .line_segment([Pos2::new(sb.right() - 0.5, sb.top()), Pos2::new(sb.right() - 0.5, sb.bottom())], Stroke::new(1.0_f32, palette.border_hairline));
        egui::TopBottomPanel::top("wg_topbar").exact_height(56.0)
            .frame(Frame::new().fill(palette.bg_canvas).stroke(Stroke::NONE).inner_margin(Margin::symmetric(14, 0)))
            .show(ctx, |ui| self.render_header(ui, &palette, &state));
        if self.is_low_il {
            egui::TopBottomPanel::top("wg_low_il_banner")
                .frame(Frame::new().fill(palette.status_warn_soft).stroke(Stroke::new(1.0_f32, palette.status_warn)).inner_margin(Margin::symmetric(14, 6)))
                .show(ctx, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let (r, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                        miuix_warning_icon(ui.painter(), r.center(), 6.5, palette.status_warn_text);
                        ui.label(RichText::new("当前位于低完整性目录（Low IL），已自动切换单进程前台模式（系统托盘不可用）。如需后台托盘常驻，请运行 %LOCALAPPDATA%\\WatchGame\\WatchGame.exe 或复制到常规目录。").font(regular_font(11.5)).color(palette.status_warn_text));
                    });
                });
        }

        let mut pending_toast: Option<(String, bool)> = None;
        let mut polling_changed = false;
        egui::CentralPanel::default().frame(Frame::new().fill(palette.bg_canvas).inner_margin(Margin::same(12))).show(ctx, |ui| {
            ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                let mut toast_fn = |msg: String, is_err: bool| pending_toast = Some((msg, is_err));
                let mut vc = UiViewCtx { palette: &palette, state: &state, client: &self.client, draft_config: &mut self.draft_config, toast_fn: &mut toast_fn };
                match self.active_tab {
                    Tab::Realtime => self.overview.render(ui, &mut vc),
                    Tab::HudStudio => self.overlay_page.render(ui, &mut vc),
                    Tab::History => self.history_page.render(ui, &mut vc),
                    Tab::GamesAndProcesses => polling_changed = self.games_page.render(ui, &mut vc),
                    Tab::SettingsAndUpdates => polling_changed = self.settings_page.render(ui, &mut vc),
                }
            });
        });
        if polling_changed { self.sync_polling_flags(); }
        if let Some((msg, is_err)) = pending_toast { self.local_toast = Some((msg, is_err, Instant::now())); }

        let active_toast = match (&self.local_toast, &state.toast) {
            (Some(a), Some(b)) => Some(if a.2 >= b.2 { a } else { b }),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let mut toast_active = false;
        if let Some((msg, is_err, ts)) = active_toast {
            let elapsed = ts.elapsed().as_secs_f32();
            if elapsed < 4.0 {
                toast_active = true;
                miuix_toast(ctx, &palette, msg, *is_err, if elapsed > 3.2 { ((4.0 - elapsed) / 0.8).clamp(0.0, 1.0) } else { 1.0 });
            }
        }
        let update_busy = matches!(state.update_state.as_ref().map(|u| &u.status), Some(UpdateStatus::Checking | UpdateStatus::Downloading { .. } | UpdateStatus::Applying));
        let fast = self.active_tab == Tab::Realtime || OverviewPage::is_in_game_view(&state.snapshot) || self.overlay_page.is_capturing_hotkey() || update_busy || toast_active;
        ctx.request_repaint_after(Duration::from_millis(if fast { 250 } else { 1000 }));
    }
}
