mod charts;
mod client;
mod games_page;
mod history_charts;
mod history_compare;
mod history_page;
mod icons_toast;
mod overlay_page;
mod overlay_preview;
mod overview;
mod settings_extra;
mod settings_page;
mod shot;
mod theme;
mod widgets;

pub use self::shot::ShotConfig;
use self::shot::{save_color_image_png, ShotKind, ShotState};

use std::sync::atomic::AtomicIsize;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align2, Color32, CornerRadius, Frame, Margin, Pos2, Rect, RichText, ScrollArea, Sense,
    Stroke, StrokeKind, Ui, Vec2, ViewportCommand,
};
use wg_core::config::{AppConfig, ThemeMode};
use wg_core::handle::OwnedWinHandle;
use wg_core::model::{PowerMode, UpdateStatus};
use wg_core::APP_VERSION;
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::System::Threading::WaitForSingleObject;

use self::client::{UiCmd, UiIpcClient, UiSharedState};
use self::games_page::{GameListTab, GamesPage};
use self::history_page::HistoryPage;
use self::overlay_page::OverlayPage;
use self::overview::OverviewPage;
use self::settings_page::SettingsPage;
use self::theme::{
    apply_miuix_visuals, bold_font, cycle_theme_mode, detect_windows_dark_mode, format_duration,
    install_miuix_fonts, regular_font, resolve_is_dark, sync_window_dwm_theme,
    theme_mode_short_label, theme_mode_tooltip, MiuixPalette, RADIUS_CONTROL,
};
use self::widgets::{
    miuix_brand_logo, miuix_divider, miuix_eye_icon, miuix_lock_icon, miuix_status_chip,
    miuix_theme_icon, miuix_toast, miuix_warning_icon,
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

/// Hand-drawn 18px monochrome line icons for the sidebar (no icon font / emoji dependency).
fn nav_icon(painter: &egui::Painter, c: Pos2, tab: Tab, col: Color32) {
    let s = Stroke::new(1.6_f32, col);
    match tab {
        Tab::Realtime => {
            for (i, h) in [6.0_f32, 11.0, 15.0].iter().enumerate() {
                let x = c.x - 6.0 + i as f32 * 6.0;
                painter.line_segment([Pos2::new(x, c.y + 7.0), Pos2::new(x, c.y + 7.0 - h)], Stroke::new(2.2_f32, col));
            }
        }
        Tab::HudStudio => {
            let r = Rect::from_center_size(c, Vec2::new(17.0, 12.0));
            painter.rect_stroke(r, CornerRadius::same(3), s, StrokeKind::Inside);
            painter.line_segment([Pos2::new(c.x - 5.0, c.y - 1.0), Pos2::new(c.x + 5.0, c.y - 1.0)], Stroke::new(1.3_f32, col));
            painter.line_segment([Pos2::new(c.x - 3.0, c.y + 2.5), Pos2::new(c.x + 1.0, c.y + 2.5)], Stroke::new(1.3_f32, col));
        }
        Tab::History => {
            let pts = vec![
                Pos2::new(c.x - 7.0, c.y + 5.0),
                Pos2::new(c.x - 3.0, c.y - 1.0),
                Pos2::new(c.x + 1.0, c.y + 2.0),
                Pos2::new(c.x + 3.5, c.y - 5.0),
                Pos2::new(c.x + 7.0, c.y - 2.0),
            ];
            painter.add(egui::Shape::line(pts, s));
            painter.line_segment([Pos2::new(c.x - 8.0, c.y + 8.0), Pos2::new(c.x + 8.0, c.y + 8.0)], Stroke::new(1.2_f32, col));
        }
        Tab::GamesAndProcesses => {
            for i in 0..3 {
                let y = c.y - 5.0 + i as f32 * 5.0;
                painter.circle_filled(Pos2::new(c.x - 6.0, y), 1.5, col);
                painter.line_segment([Pos2::new(c.x - 2.0, y), Pos2::new(c.x + 7.0, y)], Stroke::new(1.6_f32, col));
            }
        }
        Tab::SettingsAndUpdates => {
            painter.circle_stroke(c, 3.6, s);
            for i in 0..4 {
                let a = i as f32 * std::f32::consts::FRAC_PI_2 + 0.4;
                let (sa, ca) = a.sin_cos();
                painter.line_segment([
                    Pos2::new(c.x + ca * 5.0, c.y + sa * 5.0),
                    Pos2::new(c.x + ca * 7.5, c.y + sa * 7.5),
                ], Stroke::new(2.0_f32, col));
            }
        }
    }
}

pub struct UiViewCtx<'a> {
    pub palette: &'a MiuixPalette,
    pub state: &'a UiSharedState,
    pub client: &'a UiIpcClient,
    pub draft_config: &'a mut AppConfig,
    pub toast_fn: &'a mut dyn FnMut(String, bool),
    pub jump_to_profile: &'a mut Option<String>,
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
    shot: Option<ShotState>,
}

impl WatchGameApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        daemon_pid: Option<u32>,
        initial_tab: Option<Tab>,
        shot: Option<ShotConfig>,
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
            shot: shot.map(ShotState::new),
        }
    }

    /// Drive automated UI captures: switch tabs, wait for real data, request framebuffer PNGs.
    fn advance_shot(&mut self, ctx: &egui::Context) {
        let Some(mut st) = self.shot.take() else { return };
        if st.idx >= st.steps.len() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            self.shot = None;
            return;
        }
        // Apply the pending transition for the first frame of a step.
        if !st.requested && st.step_started.elapsed() < Duration::from_millis(30) && st.idx == 0 {
            // first step already active
        } else if !st.requested && st.step_started.elapsed() < Duration::from_millis(5) {
        }
        if st.requested {
            let captured = ctx.input(|i| {
                i.events.iter().find_map(|ev| match ev {
                    egui::Event::Screenshot { image, .. } => Some(image.clone()),
                    _ => None,
                })
            });
            if let Some(image) = captured {
                let name = st.steps[st.idx].1;
                let path = st.cfg.dir.join(name);
                if let Err(err) = save_color_image_png(&path, &image) {
                    eprintln!("wg shot save failed: {err}");
                }
                st.idx += 1;
                st.requested = false;
                st.step_started = Instant::now();
                if st.idx >= st.steps.len() {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    self.shot = None;
                    return;
                }
                self.enter_shot_step(ctx, &st);
            }
            ctx.request_repaint();
            self.shot = Some(st);
            return;
        }
        if st.step_started.elapsed() < Duration::from_millis(120) {
            // just entered a new step; rendering has happened for the first time
        }
        // readiness conditions use the live shared state without deep cloning.
        let ready = {
            let guard = self.client.snapshot_state();
            let kind = st.steps[st.idx].0;
            let base = guard.connected || guard.snapshot.timestamp_unix_ms > 0;
            match kind {
                ShotKind::History | ShotKind::DarkHistory => base && guard.selected_detail.is_some() && !guard.sessions.is_empty(),
                ShotKind::Processes => guard.top_processes.len() >= 3 && guard.top_processes.iter().any(|p| p.cpu_pct > 0.0),
                ShotKind::Plain => base,
            }
        };
        let settle = Duration::from_millis(match st.steps[st.idx].0 {
            ShotKind::Processes | ShotKind::History | ShotKind::DarkHistory => st.cfg.settle_ms.max(400),
            ShotKind::Plain => 500,
        });
        if ready && st.step_started.elapsed() >= settle {
            ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default()));
            st.requested = true;
        }
        ctx.request_repaint_after(Duration::from_millis(80));
        self.shot = Some(st);
    }

    fn enter_shot_step(&mut self, _ctx: &egui::Context, st: &ShotState) {
        let (kind, _) = st.steps[st.idx];
        match kind {
            ShotKind::Plain => {
                let tab = match st.idx {
                    0 => Tab::Realtime,
                    2 => Tab::HudStudio,
                    3 => Tab::GamesAndProcesses,
                    _ => Tab::SettingsAndUpdates,
                };
                if tab == Tab::GamesAndProcesses {
                    self.games_page.set_subtab(GameListTab::Whitelist);
                }
                self.switch_tab(tab);
                if self.active_tab == tab && tab == Tab::GamesAndProcesses {
                    self.sync_polling_flags();
                }
            }
            ShotKind::Processes => {
                self.games_page.set_subtab(GameListTab::TopProcesses);
                self.switch_tab(Tab::GamesAndProcesses);
                self.sync_polling_flags();
                self.client.send(UiCmd::RefreshProcesses);
            }
            ShotKind::History => {
                self.switch_tab(Tab::History);
                self.client.send(UiCmd::RefreshSessions);
            }
            ShotKind::DarkHistory => {
                self.draft_config.general.theme_mode = ThemeMode::Dark;
                self.switch_tab(Tab::History);
                self.client.send(UiCmd::RefreshSessions);
            }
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
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.add_space(4.0);
                miuix_brand_logo(ui, p, 36.0);
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(RichText::new("WatchGame").font(bold_font(16.0)).color(p.text_primary));
                    ui.label(RichText::new(format!("v{APP_VERSION} · {}", if is_portable { "便携版" } else { "安装版" })).font(regular_font(10.0)).color(p.text_tertiary));
                });
            });
            ui.add_space(18.0);
            ui.label(RichText::new("工作台").font(regular_font(10.0)).color(p.text_tertiary));
            ui.add_space(4.0);
            for (tab, title, _sub) in Tab::ALL {
                let sel = self.active_tab == tab;
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 40.0), Sense::click());
                let fill = if sel { p.primary_soft } else if resp.hovered() {
                    if p.is_dark { p.bg_hover } else { Color32::from_rgb(0xE8, 0xEC, 0xF2) }
                } else { Color32::TRANSPARENT };
                let painter = ui.painter();
                painter.rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), fill);
                if sel {
                    let bar = Rect::from_center_size(Pos2::new(rect.left() + 4.0, rect.center().y), Vec2::new(3.0, 18.0));
                    painter.rect_filled(bar, CornerRadius::same(2), p.primary_accent);
                }
                let icon_col = if sel { p.primary_text } else if resp.hovered() { p.text_primary } else { p.text_secondary };
                nav_icon(painter, Pos2::new(rect.left() + 24.0, rect.center().y), tab, icon_col);
                painter.text(Pos2::new(rect.left() + 42.0, rect.center().y), Align2::LEFT_CENTER, title, if sel { bold_font(12.5) } else { regular_font(12.5) }, if sel { p.primary_text } else { p.text_primary });
                if resp.clicked() { self.switch_tab(tab); }
                ui.add_space(2.0);
            }
            ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                ui.add_space(4.0);
                let (ct, dc, tc, fc) = if state.connected {
                    ("数据已连接", p.status_ok, p.status_ok_text, p.status_ok_soft)
                } else {
                    ("正在连接服务…", p.status_warn, p.status_warn_text, p.status_warn_soft)
                };
                miuix_status_chip(ui, ct, dc, tc, fc);
                ui.add_space(10.0);
                let mode = self.draft_config.general.theme_mode;
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 34.0), Sense::click());
                let bg = if resp.hovered() { p.bg_hover } else { p.bg_surface };
                let painter = ui.painter();
                painter.rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), bg);
                painter.rect_stroke(rect, CornerRadius::same(RADIUS_CONTROL), Stroke::new(1.0_f32, p.border_hairline), StrokeKind::Inside);
                miuix_theme_icon(painter, Pos2::new(rect.left() + 18.0, rect.center().y), mode, p.text_primary, bg);
                painter.text(Pos2::new(rect.left() + 34.0, rect.center().y), Align2::LEFT_CENTER, format!("外观 · {}", theme_mode_short_label(mode)), regular_font(11.0), p.text_primary);
                if resp.on_hover_text(theme_mode_tooltip(mode)).clicked() {
                    let next = cycle_theme_mode(mode);
                    self.draft_config.general.theme_mode = next;
                    self.client.send(UiCmd::SaveConfigQuiet(Box::new(self.draft_config.clone())));
                    self.local_toast = Some((format!("已切换外观为{}", theme_mode_short_label(next)), false, Instant::now()));
                }
                ui.add_space(8.0);
                let mode_text = match state.snapshot.power_mode {
                    PowerMode::InGameOverlay => ("正在记录游戏会话", p.status_ok),
                    PowerMode::DesktopVisible => ("控制台活跃", p.primary_accent),
                    PowerMode::TrayIdle => ("后台节能待机", p.text_tertiary),
                };
                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                    ui.painter().circle_filled(dot_rect.center(), 3.0, mode_text.1);
                    ui.label(RichText::new(mode_text.0).font(regular_font(11.0)).color(p.text_secondary));
                });
                ui.add_space(6.0);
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
                let preview_on = self.draft_config.overlay.preview_mode;
                let locked = self.draft_config.overlay.locked;
                let (action, _) = header_action_buttons(
                    ui,
                    p,
                    state.snapshot.diagnostics.is_elevated,
                    locked,
                    preview_on,
                );
                match action {
                    Some(HeaderAction::ElevateRestart) => {
                        self.client.send(UiCmd::RequestElevateRestart);
                    }
                    Some(HeaderAction::ToggleLock) => {
                        self.draft_config.overlay.locked = !locked;
                        self.client.send(UiCmd::SetOverlayLocked(!locked));
                    }
                    Some(HeaderAction::TogglePreview) => {
                        self.draft_config.overlay.preview_mode = !preview_on;
                        self.client.send(UiCmd::SetOverlayPreview(!preview_on));
                    }
                    None => {}
                }
                if let Some(ref s) = state.snapshot.active_session {
                    let short = if s.exe_name.chars().count() > 14 { format!("{}…", s.exe_name.chars().take(12).collect::<String>()) } else { s.exe_name.clone() };
                    let tag = format!("{}{short} · {}", if s.is_mock { "模拟 " } else { "" }, format_duration(s.elapsed_secs));
                    miuix_status_chip(ui, &tag, p.status_ok, p.status_ok_text, p.status_ok_soft);
                }
            });
        });
        let y = full_rect.bottom() - 0.5;
        ui.painter().line_segment([Pos2::new(full_rect.left() + 14.0, y), Pos2::new(full_rect.right() - 14.0, y)], Stroke::new(1.0_f32, p.border_hairline));
    }
}

impl Drop for WatchGameApp {
    fn drop(&mut self) {
        // Cleanup requests are sent off-thread by UiIpcClient::shutdown() so closing the window
        // never enqueues new IPC commands into the worker that is trying to exit.
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeaderAction {
    ElevateRestart,
    ToggleLock,
    TogglePreview,
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct HeaderButtonRects {
    pub elevate: Option<Rect>,
    pub lock: Option<Rect>,
    pub preview: Option<Rect>,
}

/// Right-side header action buttons shared by the live header and headless click tests.
/// Order inside `right_to_left` is unchanged: elevate pill, then two independent lock/preview pills.
pub(crate) fn header_action_buttons(
    ui: &mut Ui,
    p: &MiuixPalette,
    is_elevated: bool,
    locked: bool,
    preview_on: bool,
) -> (Option<HeaderAction>, HeaderButtonRects) {
    let mut action = None;
    let mut rects = HeaderButtonRects::default();
    if !is_elevated {
        let btn = egui::Button::new(RichText::new("管理员提权").font(bold_font(11.5)).color(p.status_warn_text))
            .fill(p.status_warn_soft)
            .stroke(Stroke::new(1.0_f32, p.status_warn))
            .corner_radius(CornerRadius::same(14))
            .min_size(Vec2::new(86.0, 28.0));
        let resp = ui.add(btn).on_hover_text("以管理员身份重启并启用 ETW 帧率采集与 PawnIO MSR");
        rects.elevate = Some(resp.rect);
        if resp.clicked() {
            action = Some(HeaderAction::ElevateRestart);
        }
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let lock_fg = if locked { p.primary_text } else { p.text_secondary };
        let lock_fill = if locked { p.primary_soft } else { p.bg_surface };
        let lock_stroke = if locked { p.primary_accent } else { p.border_hairline };
        let (lrect, lresp) = ui.allocate_exact_size(Vec2::new(if locked { 72.0 } else { 62.0 }, 28.0), Sense::click());
        let lhover = if lresp.hovered() && !locked { p.bg_hover } else { lock_fill };
        ui.painter().rect_filled(lrect, CornerRadius::same(14), lhover);
        ui.painter().rect_stroke(lrect, CornerRadius::same(14), Stroke::new(1.0_f32, lock_stroke), StrokeKind::Inside);
        miuix_lock_icon(ui.painter(), Pos2::new(lrect.left() + 16.0, lrect.center().y), locked, lock_fg);
        ui.painter().text(
            Pos2::new(lrect.left() + 26.0, lrect.center().y),
            Align2::LEFT_CENTER,
            if locked { "已锁定" } else { "锁定" },
            if locked { bold_font(11.0) } else { regular_font(11.0) },
            lock_fg,
        );
        rects.lock = Some(lresp.rect);
        if lresp.on_hover_text("切换浮窗锁定/鼠标穿透").clicked() {
            action = Some(HeaderAction::ToggleLock);
        }

        let prev_fg = if preview_on { p.primary_text } else { p.text_secondary };
        let prev_fill = if preview_on { p.primary_soft } else { p.bg_surface };
        let prev_stroke = if preview_on { p.primary_accent } else { p.border_hairline };
        let (prect, presp) = ui.allocate_exact_size(Vec2::new(if preview_on { 76.0 } else { 64.0 }, 28.0), Sense::click());
        let phover = if presp.hovered() && !preview_on { p.bg_hover } else { prev_fill };
        ui.painter().rect_filled(prect, CornerRadius::same(14), phover);
        ui.painter().rect_stroke(prect, CornerRadius::same(14), Stroke::new(1.0_f32, prev_stroke), StrokeKind::Inside);
        miuix_eye_icon(ui.painter(), Pos2::new(prect.left() + 16.0, prect.center().y), preview_on, prev_fg);
        ui.painter().text(
            Pos2::new(prect.left() + 28.0, prect.center().y),
            Align2::LEFT_CENTER,
            if preview_on { "预览中" } else { "预览" },
            if preview_on { bold_font(11.0) } else { regular_font(11.0) },
            prev_fg,
        );
        rects.preview = Some(presp.rect);
        if presp.on_hover_text("临时在桌面预览浮窗（关闭主窗自动隐藏）").clicked() {
            action = Some(HeaderAction::TogglePreview);
        }
    });
    (action, rects)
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

        let sb = egui::SidePanel::left("wg_sidebar").resizable(false).exact_width(208.0)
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
        let mut jump_to_profile: Option<String> = None;
        let mut polling_changed = false;
        egui::CentralPanel::default().frame(Frame::new().fill(palette.bg_canvas).inner_margin(Margin::same(12))).show(ctx, |ui| {
            ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                let mut toast_fn = |msg: String, is_err: bool| pending_toast = Some((msg, is_err));
                let mut vc = UiViewCtx {
                    palette: &palette,
                    state: &state,
                    client: &self.client,
                    draft_config: &mut self.draft_config,
                    toast_fn: &mut toast_fn,
                    jump_to_profile: &mut jump_to_profile,
                };
                match self.active_tab {
                    Tab::Realtime => self.overview.render(ui, &mut vc),
                    Tab::HudStudio => self.overlay_page.render(ui, &mut vc),
                    Tab::History => self.history_page.render(ui, &mut vc),
                    Tab::GamesAndProcesses => polling_changed = self.games_page.render(ui, &mut vc),
                    Tab::SettingsAndUpdates => polling_changed = self.settings_page.render(ui, &mut vc),
                }
            });
        });
        if let Some(exe) = jump_to_profile {
            self.overlay_page.select_profile(&exe);
            self.switch_tab(Tab::HudStudio);
        }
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
        // The IPC worker calls request_repaint() whenever a fresh snapshot/session arrives, so
        // the UI only needs a slow safety tick. Animate faster only for live progress/toasts.
        let urgent = self.overlay_page.is_capturing_hotkey() || update_busy || toast_active;
        ctx.request_repaint_after(Duration::from_millis(if urgent { 80 } else { 1200 }));
        if self.shot.is_some() {
            self.advance_shot(ctx);
        }
    }
}


#[cfg(test)]
mod header_click_tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn run_frame(ctx: &egui::Context, events: Vec<egui::Event>, out: &mut (Option<HeaderAction>, HeaderButtonRects)) {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 120.0));
        let raw = egui::RawInput {
            screen_rect: Some(screen),
            events,
            ..Default::default()
        };
        let p = MiuixPalette::dark();
        let result = Rc::new(RefCell::new(*out));
        let result_in = Rc::clone(&result);
        let _ = ctx.run(raw, move |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mut r = result_in.borrow_mut();
                    *r = header_action_buttons(ui, &p, false, true, false);
                });
            });
        });
        *out = *result.borrow();
    }

    fn click_at(ctx: &egui::Context, pos: Pos2, out: &mut (Option<HeaderAction>, HeaderButtonRects)) -> Option<HeaderAction> {
        run_frame(ctx, vec![egui::Event::PointerMoved(pos)], out);
        run_frame(ctx, vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        }], out);
        run_frame(ctx, vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        }], out);
        let action = out.0;
        if action.is_none() {
            // run one extra settled frame in case egui defers click resolution
            run_frame(ctx, vec![], out);
            out.0
        } else {
            action
        }
    }

    #[test]
    fn header_preview_and_elevate_buttons_respond_to_real_pointer_clicks() {
        let ctx = egui::Context::default();
        install_miuix_fonts(&ctx);
        let mut state: (Option<HeaderAction>, HeaderButtonRects) = (None, HeaderButtonRects::default());
        run_frame(&ctx, vec![], &mut state);
        run_frame(&ctx, vec![], &mut state);
        let rects = state.1;

        let p_prev = rects.preview.expect("preview button rect must exist");
        let act = click_at(&ctx, p_prev.center(), &mut state);
        assert_eq!(act, Some(HeaderAction::TogglePreview), "clicking preview button rect must return TogglePreview");

        run_frame(&ctx, vec![], &mut state);
        let p_elev = state.1.elevate.expect("elevate button rect must exist when not elevated");
        let act2 = click_at(&ctx, p_elev.center(), &mut state);
        assert_eq!(act2, Some(HeaderAction::ElevateRestart), "clicking elevate button rect must return ElevateRestart");

        run_frame(&ctx, vec![], &mut state);
        let p_lock = state.1.lock.expect("lock button rect must exist");
        let act3 = click_at(&ctx, p_lock.center(), &mut state);
        assert_eq!(act3, Some(HeaderAction::ToggleLock), "clicking lock button rect must return ToggleLock");
    }
}
