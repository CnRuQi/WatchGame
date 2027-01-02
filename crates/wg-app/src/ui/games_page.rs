use eframe::egui::{
    self, Align2, Color32, CornerRadius, Id, Margin, Pos2, Rect, Response, RichText, ScrollArea,
    Sense, Stroke, StrokeKind, Ui, Vec2,
};
use wg_core::config::PerGameProfile;
use wg_core::model::ProcessEntry;

use super::client::UiCmd;
use super::theme::{bold_font, mono_font, regular_font, MiuixPalette, GAMES_CARD_MIN_H};
use super::widgets::{
    blend_color, miuix_badge, miuix_button, miuix_card, miuix_card_min_height, miuix_divider,
    miuix_inset_box, miuix_section_header, miuix_segmented, miuix_switch, miuix_text_edit,
    ButtonShape, ButtonTone,
};
use super::UiViewCtx;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameListTab {
    Whitelist,
    CustomPaths,
    Blacklist,
    TopProcesses,
}

const BLACKLIST_CATEGORIES: [(&str, &str); 6] = [
    ("监控工具", "WatchGame / RTSS / Afterburner / HWiNFO / OBS / Overlay"),
    ("系统外壳", "explorer / dwm / SearchHost / Taskmgr / PowerShell"),
    ("浏览器/WebView", "chrome / msedge / msedgewebview2 / firefox / electron"),
    ("IDE/社交/媒体", "Code / devenv / Discord / WeChat / QQ / VLC"),
    ("游戏启动器", "steam / EpicGamesLauncher / Battle.net / EA / HYP"),
    ("串流/远程", "parsecd / AnyDesk / GameViewer"),
];

#[derive(Debug)]
pub struct GamesPage {
    subtab: GameListTab,
    new_whitelist: String,
    new_custom_path: String,
    new_blacklist: String,
    list_filter: String,
    /// Snapshot captured the moment the pointer entered the process table. While hovered the
    /// table renders exclusively from this frozen list so rows can never shift under the cursor.
    frozen_procs: Option<Vec<ProcessEntry>>,
    hover_paused: bool,
    table_rect: Rect,
}

impl Default for GamesPage {
    fn default() -> Self {
        Self::new()
    }
}

impl GamesPage {
    pub fn new() -> Self {
        Self {
            subtab: GameListTab::Whitelist,
            new_whitelist: String::new(),
            new_custom_path: String::new(),
            new_blacklist: String::new(),
            list_filter: String::new(),
            frozen_procs: None,
            hover_paused: false,
            table_rect: Rect::NOTHING,
        }
    }

    pub fn is_scanning_procs(&self) -> bool {
        self.subtab == GameListTab::TopProcesses
    }

    pub fn set_subtab(&mut self, tab: GameListTab) {
        self.subtab = tab;
    }

    pub fn render(&mut self, ui: &mut Ui, ctx: &mut UiViewCtx<'_>) -> bool {
        let p = ctx.palette;
        let mut save_requested = false;
        let prev_subtab = self.subtab;

        miuix_card(ui, p, Margin::symmetric(14, 10), |ui| {
            ui.horizontal_wrapped(|ui| {
                let opts = [
                    ("白名单", GameListTab::Whitelist),
                    ("自定义路径", GameListTab::CustomPaths),
                    ("黑名单", GameListTab::Blacklist),
                    ("进程监控", GameListTab::TopProcesses),
                ];
                miuix_segmented(ui, p, "games_subtab_seg", &opts, &mut self.subtab);

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.subtab == GameListTab::TopProcesses {
                        if miuix_button(
                            ui,
                            p,
                            "立即刷新",
                            Vec2::new(82.0, 28.0),
                            ButtonTone::Tonal,
                            ButtonShape::Pill,
                            !self.hover_paused,
                        )
                        .on_hover_text("重新采集一次进程列表（鼠标位于表格上时自动暂停刷新）")
                        .clicked()
                            && !self.hover_paused
                        {
                            ctx.client.send(UiCmd::RefreshProcesses);
                        }
                    } else {
                        let dirty = ctx
                            .state
                            .config
                            .as_ref()
                            .is_some_and(|c| c.game_detection != ctx.draft_config.game_detection);
                        let save_lbl = if dirty { "保存名单 •" } else { "保存名单" };
                        if miuix_button(
                            ui,
                            p,
                            save_lbl,
                            Vec2::new(92.0, 28.0),
                            if dirty { ButtonTone::Primary } else { ButtonTone::Tonal },
                            ButtonShape::Pill,
                            true,
                        )
                        .clicked()
                        {
                            save_requested = true;
                        }
                    }
                });
            });
        });

        let subtab_changed = self.subtab != prev_subtab;
        if subtab_changed && self.subtab != GameListTab::TopProcesses {
            self.hover_paused = false;
            self.frozen_procs = None;
            self.table_rect = Rect::NOTHING;
            ctx.client.send(UiCmd::SetProcessPollPaused(false));
        }
        ui.add_space(10.0);

        match self.subtab {
            GameListTab::Whitelist | GameListTab::CustomPaths | GameListTab::Blacklist => {
                self.render_list_card(ui, ctx);
            }
            GameListTab::TopProcesses => {
                self.render_top_processes(ui, ctx);
            }
        }

        if save_requested {
            ctx.client
                .send(UiCmd::SaveConfig(Box::new(ctx.draft_config.clone())));
        }
        subtab_changed
    }

    fn render_list_card(&mut self, ui: &mut Ui, ctx: &mut UiViewCtx<'_>) {
        let p = ctx.palette;
        let profiles_snapshot = ctx.draft_config.per_game_profiles.clone();
        let mut open_profile_req: Option<String> = None;
        let mut clear_profile_req: Option<String> = None;
        let gd = &mut ctx.draft_config.game_detection;
        let subtab = self.subtab;

        miuix_card_min_height(ui, p, Margin::same(16), GAMES_CARD_MIN_H, |ui| {
            miuix_switch(
                ui,
                p,
                "gd_auto_3d",
                &mut gd.auto_detect_foreground_3d,
                "自动识别前台游戏（未加入白名单时也自动记录会话）",
            );
            ui.add_space(2.0);
            ui.label(
                RichText::new(format!(
                    "已配置 {} 个游戏目录 · 识别窗口化与无边框全屏游戏，不注入、不修改游戏进程",
                    gd.game_library_folders.len()
                ))
                .font(regular_font(11.0))
                .color(p.text_tertiary),
            );
            ui.add_space(8.0);
            miuix_divider(ui, p, 0.0);
            ui.add_space(8.0);

            if subtab == GameListTab::Blacklist {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                    for (cat, desc) in BLACKLIST_CATEGORIES {
                        miuix_badge(ui, cat, p.status_warn_text, p.status_warn_soft)
                            .on_hover_text(desc);
                    }
                });
                ui.add_space(6.0);
            }

            let (title, hint, input_buf, list, warn_style, id_salt) = match subtab {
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
                    "显式精确黑名单（6 大类，含自排除）",
                    "输入要强制忽略的 EXE 基名，例如 chrome.exe",
                    &mut self.new_blacklist,
                    &mut gd.blacklist_exes,
                    true,
                    "bl_scroll",
                ),
            };

            ui.horizontal(|ui| {
                miuix_section_header(ui, p, title, Some(&format!("{} 项", list.len())));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    miuix_text_edit(ui, p, &mut self.list_filter, "筛选进程名…", 180.0);
                });
            });
            ui.add_space(6.0);

            ui.horizontal(|ui| {
                let input_w = (ui.available_width() - 86.0).max(160.0);
                miuix_text_edit(ui, p, input_buf, hint, input_w);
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
                    if !val.is_empty() && !list.iter().any(|x| x.eq_ignore_ascii_case(val)) {
                        list.push(val.to_string());
                        input_buf.clear();
                    }
                }
            });

            ui.add_space(8.0);
            let filter_lower = self.list_filter.trim().to_ascii_lowercase();

            miuix_inset_box(ui, p, Margin::same(10), |ui| {
                let scroll_h = if subtab == GameListTab::Blacklist {
                    306.0
                } else {
                    336.0
                };
                ScrollArea::vertical()
                    .id_salt(id_salt)
                    .max_height(scroll_h)
                    .show(ui, |ui| {
                        if list.is_empty() {
                            ui.label(
                                RichText::new("当前列表为空")
                                    .font(regular_font(12.0))
                                    .color(p.text_tertiary),
                            );
                        }
                        let mut remove_idx = None;
                        let mut shown = 0usize;
                        for (i, item) in list.iter().enumerate() {
                            if !filter_lower.is_empty()
                                && !item.to_ascii_lowercase().contains(&filter_lower)
                            {
                                continue;
                            }
                            if shown > 0 {
                                miuix_divider(ui, p, 0.0);
                            }
                            shown += 1;
                            let matched_prof = (subtab == GameListTab::Whitelist).then(|| {
                                profiles_snapshot
                                    .iter()
                                    .find(|pr| pr.exe_name.eq_ignore_ascii_case(item))
                            }).flatten();
                            ui.horizontal(|ui| {
                                ui.set_min_height(30.0);
                                let first = item.chars().next().unwrap_or('G').to_ascii_uppercase();
                                let (icon_r, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
                                ui.painter().rect_filled(icon_r, CornerRadius::same(6), if warn_style { p.status_warn_soft } else { p.bg_elevated });
                                ui.painter().text(
                                    icon_r.center(),
                                    Align2::CENTER_CENTER,
                                    first.to_string(),
                                    bold_font(11.0),
                                    if warn_style { p.status_warn_text } else { p.primary_text },
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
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
                                        if subtab == GameListTab::Whitelist {
                                            if let Some(prof) = matched_prof {
                                                if miuix_button(
                                                    ui,
                                                    p,
                                                    "清方案",
                                                    Vec2::new(52.0, 22.0),
                                                    ButtonTone::Secondary,
                                                    ButtonShape::Rounded,
                                                    true,
                                                )
                                                .on_hover_text("清除该游戏的专属浮窗方案，恢复全局默认")
                                                .clicked()
                                                {
                                                    clear_profile_req = Some(item.clone());
                                                }
                                                let tip = format!(
                                                    "专属浮窗方案：preset={:?}, anchor={:?}, opacity={:?}, scale={:?}",
                                                    prof.preset, prof.anchor, prof.bg_opacity, prof.scale
                                                );
                                                if miuix_button(
                                                    ui,
                                                    p,
                                                    "专属浮窗",
                                                    Vec2::new(66.0, 22.0),
                                                    ButtonTone::Tonal,
                                                    ButtonShape::Pill,
                                                    true,
                                                )
                                                .on_hover_text(tip)
                                                .clicked()
                                                {
                                                    open_profile_req = Some(item.clone());
                                                }
                                            } else if miuix_button(
                                                ui,
                                                p,
                                                "默认",
                                                Vec2::new(48.0, 22.0),
                                                ButtonTone::Secondary,
                                                ButtonShape::Pill,
                                                true,
                                            )
                                            .on_hover_text("点击为该游戏创建并编辑专属浮窗方案")
                                            .clicked()
                                            {
                                                open_profile_req = Some(item.clone());
                                            }
                                        }
                                        ui.with_layout(
                                            egui::Layout::left_to_right(egui::Align::Center),
                                            |ui| {
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(item)
                                                            .font(mono_font(12.0))
                                                            .color(if warn_style {
                                                                p.status_warn_text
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
                        }
                        if shown == 0 && !list.is_empty() {
                            ui.label(
                                RichText::new("无匹配进程名")
                                    .font(regular_font(12.0))
                                    .color(p.text_tertiary),
                            );
                        }
                        if let Some(i) = remove_idx {
                            list.remove(i);
                        }
                    });
            });
        });

        if let Some(exe) = clear_profile_req {
            ctx.draft_config
                .per_game_profiles
                .retain(|pr| !pr.exe_name.eq_ignore_ascii_case(&exe));
            ctx.client
                .send(UiCmd::SaveConfigQuiet(Box::new(ctx.draft_config.clone())));
            (ctx.toast_fn)(format!("已清除 {exe} 专属浮窗方案"), false);
        }
        if let Some(exe) = open_profile_req {
            if ctx.draft_config.resolve_profile(&exe).is_none() {
                ctx.draft_config.per_game_profiles.push(PerGameProfile {
                    exe_name: exe.clone(),
                    preset: Some(ctx.draft_config.overlay.preset),
                    anchor: Some(ctx.draft_config.overlay.anchor),
                    bg_opacity: Some(ctx.draft_config.overlay.bg_opacity),
                    scale: Some(ctx.draft_config.overlay.scale),
                    enabled: Some(ctx.draft_config.overlay.enabled),
                });
                ctx.client
                    .send(UiCmd::SaveConfigQuiet(Box::new(ctx.draft_config.clone())));
            }
            *ctx.jump_to_profile = Some(exe);
        }
    }

    fn render_top_processes(&mut self, ui: &mut Ui, ctx: &mut UiViewCtx<'_>) {
        let p = ctx.palette;
        let pointer_over = self
            .table_rect
            .is_positive()
            && ui
                .ctx()
                .pointer_hover_pos()
                .is_some_and(|pos| self.table_rect.contains(pos));

        // Freeze display on pointer entry; resume with the latest sample once the pointer leaves.
        if pointer_over {
            if self.frozen_procs.is_none() {
                self.frozen_procs = Some(ctx.state.top_processes.as_ref().clone());
            }
        } else {
            self.frozen_procs = None;
        }
        if pointer_over != self.hover_paused {
            self.hover_paused = pointer_over;
            ctx.client.send(UiCmd::SetProcessPollPaused(pointer_over));
        }

        let mut add_to_whitelist: Option<String> = None;
        let mut add_to_blacklist: Option<String> = None;
        let mut pin_req: Option<(u32, String, Option<String>)> = None;
        let mut unpin_req = false;
        let active_pid = ctx.state.snapshot.active_session.as_ref().map(|s| s.pid);
        let rows: &[ProcessEntry] = self
            .frozen_procs
            .as_deref()
            .unwrap_or_else(|| ctx.state.top_processes.as_ref().as_slice());
        let paused_ui = self.hover_paused;

        miuix_card_min_height(ui, p, Margin::same(16), GAMES_CARD_MIN_H, |ui| {
            ui.horizontal_wrapped(|ui| {
                miuix_section_header(ui, p, "进程监控", None);
                if paused_ui {
                    miuix_badge(ui, "已暂停刷新", p.primary_text, p.primary_soft);
                } else {
                    ui.label(
                        RichText::new("实时刷新 · 鼠标移入表格即暂停，方便准确点击")
                            .font(regular_font(11.0))
                            .color(p.text_tertiary),
                    );
                }
                if let Some(ref s) = ctx.state.snapshot.active_session {
                    if s.pid != 0 {
                        miuix_badge(
                            ui,
                            &format!("监控中 · {} (PID {})", s.exe_name, s.pid),
                            p.status_ok_text,
                            p.status_ok_soft,
                        );
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    miuix_text_edit(ui, p, &mut self.list_filter, "筛选进程名…", 180.0);
                });
            });
            ui.add_space(8.0);

            let cols = TableCols::new(ui.available_width() - 20.0);
            // Snap scroll body height down to an integer multiple of row height (36px) to avoid slicing the last row (V-16).
            let raw_body_h = (ui.available_height() - 96.0).clamp(216.0, 432.0);
            let body_max_h = (raw_body_h / 36.0).floor() * 36.0;
            let table_top = ui.cursor().min + Vec2::new(10.0, 10.0);
            let table_left = ui.cursor().min.x + 10.0;
            let proc_filter = self.list_filter.trim().to_ascii_lowercase();

            miuix_inset_box(ui, p, Margin::symmetric(10, 8), |ui| {
                if rows.is_empty() {
                    let (rect, _) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), 180.0),
                        Sense::hover(),
                    );
                    ui.painter().text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        "正在读取进程列表…",
                        regular_font(12.0),
                        p.text_tertiary,
                    );
                    return;
                }

                // Header (painted with the exact same column geometry as the rows below).
                let (head_rect, _) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), 32.0),
                    Sense::hover(),
                );
                paint_table_header(ui.painter(), p, head_rect, &cols);

                ScrollArea::vertical()
                    .id_salt("proc_scroll")
                    .max_height(body_max_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for proc_entry in rows.iter() {
                            if !proc_filter.is_empty()
                                && !proc_entry.name.to_ascii_lowercase().contains(&proc_filter)
                            {
                                continue;
                            }
                            let is_pinned = active_pid == Some(proc_entry.pid) && proc_entry.pid != 0;
                            let (row_rect, row_resp) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), 36.0),
                                Sense::hover(),
                            );
                            let painter = ui.painter();
                            if row_resp.hovered() {
                                painter.rect_filled(
                                    row_rect,
                                    CornerRadius::same(8),
                                    if p.is_dark { p.bg_hover } else { Color32::from_rgb(0xEC, 0xF2, 0xFB) },
                                );
                            } else if is_pinned {
                                painter.rect_filled(row_rect, CornerRadius::same(8), p.status_ok_soft);
                            }
                            let y = row_rect.center().y;
                            let ox = row_rect.left();
                            painter.text(
                                Pos2::new(ox + cols.pid_x, y),
                                Align2::LEFT_CENTER,
                                proc_entry.pid.to_string(),
                                mono_font(11.0),
                                p.text_tertiary,
                            );
                            let name_col = if is_pinned { p.status_ok_text } else { p.text_primary };
                            let name = truncate_to_width(painter, &proc_entry.name, mono_font(12.0), cols.name_w, name_col);
                            painter.galley(Pos2::new(ox + cols.name_x, y - name.size().y * 0.5), name, name_col);
                            painter.text(
                                Pos2::new(ox + cols.cpu_right, y),
                                Align2::RIGHT_CENTER,
                                format!("{:.1}%", proc_entry.cpu_pct),
                                mono_font(12.0),
                                if proc_entry.cpu_pct >= 25.0 { p.status_warn_text } else { p.text_primary },
                            );
                            painter.text(
                                Pos2::new(ox + cols.mem_right, y),
                                Align2::RIGHT_CENTER,
                                format!("{:.1}", proc_entry.memory_mb),
                                mono_font(12.0),
                                p.text_primary,
                            );
                            if cols.show_threads {
                                painter.text(
                                    Pos2::new(ox + cols.threads_right, y),
                                    Align2::RIGHT_CENTER,
                                    proc_entry.thread_count.to_string(),
                                    mono_font(11.0),
                                    p.text_secondary,
                                );
                            }

                            // Action pills: real hit targets with unique ids keyed by PID.
                            let bx = ox + cols.actions_x;
                            if is_pinned {
                                if paint_action(ui, p, pill_rect(bx, y, 52.0), ("pin", proc_entry.pid), "停止", ActionKind::DangerSolid, true).clicked() {
                                    unpin_req = true;
                                }
                            } else if paint_action(ui, p, pill_rect(bx, y, 52.0), ("pin", proc_entry.pid), "监控", ActionKind::Primary, true).clicked() {
                                pin_req = Some((proc_entry.pid, proc_entry.name.clone(), proc_entry.exe_path.clone()));
                            }
                            let already_wl = ctx.draft_config.game_detection.whitelist_exes.iter().any(|x| x.eq_ignore_ascii_case(&proc_entry.name));
                            if already_wl {
                                paint_action(ui, p, pill_rect(bx + 58.0, y, 72.0), ("wl", proc_entry.pid), "已加入", ActionKind::Disabled, false);
                            } else if paint_action(ui, p, pill_rect(bx + 58.0, y, 72.0), ("wl", proc_entry.pid), "+白名单", ActionKind::Tonal, true).clicked() {
                                add_to_whitelist = Some(proc_entry.name.clone());
                            }
                            let already_bl = ctx.draft_config.game_detection.blacklist_exes.iter().any(|x| x.eq_ignore_ascii_case(&proc_entry.name));
                            if already_bl {
                                paint_action(ui, p, pill_rect(bx + 136.0, y, 62.0), ("bl", proc_entry.pid), "已拉黑", ActionKind::Disabled, false);
                            } else if paint_action(ui, p, pill_rect(bx + 136.0, y, 62.0), ("bl", proc_entry.pid), "拉黑", ActionKind::Danger, true).clicked() {
                                add_to_blacklist = Some(proc_entry.name.clone());
                            }
                        }
                    });
            });
            self.table_rect = Rect::from_min_size(
                Pos2::new(table_left, table_top.y),
                Vec2::new(cols.total_w, 32.0 + 16.0 + (rows.len() as f32 * 36.0).min(body_max_h)),
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("共 {} 项 · 按 CPU 占用排序", rows.len()))
                        .font(regular_font(11.0))
                        .color(p.text_tertiary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let hint = if self.hover_paused {
                        "刷新已暂停，移开鼠标后自动恢复"
                    } else {
                        "约 1.2 秒刷新一次 · 悬停表格可冻结列表"
                    };
                    ui.label(RichText::new(hint).font(regular_font(11.0)).color(if self.hover_paused { p.primary_text } else { p.text_tertiary }));
                });
            });
        });

        if unpin_req {
            ctx.client.send(UiCmd::UnpinTargetProcess);
        }
        if let Some((pid, exe_name, exe_path)) = pin_req {
            ctx.client.send(UiCmd::PinTargetProcess { pid, exe_name, exe_path });
        }
        if let Some(exe_raw) = add_to_whitelist {
            let exe = exe_raw.trim();
            if !exe.is_empty() && !ctx.draft_config.game_detection.whitelist_exes.iter().any(|x| x.eq_ignore_ascii_case(exe)) {
                ctx.draft_config.game_detection.whitelist_exes.push(exe.to_string());
                ctx.client.send(UiCmd::SaveConfigQuiet(Box::new(ctx.draft_config.clone())));
                (ctx.toast_fn)(format!("已将 {exe} 加入白名单"), false);
            }
        }
        if let Some(exe_raw) = add_to_blacklist {
            let exe = exe_raw.trim();
            if !exe.is_empty() && !ctx.draft_config.game_detection.blacklist_exes.iter().any(|x| x.eq_ignore_ascii_case(exe)) {
                ctx.draft_config.game_detection.blacklist_exes.push(exe.to_string());
                ctx.client.send(UiCmd::SaveConfigQuiet(Box::new(ctx.draft_config.clone())));
                (ctx.toast_fn)(format!("已将 {exe} 加入黑名单"), false);
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct TableCols {
    total_w: f32,
    pid_x: f32,
    name_x: f32,
    name_w: f32,
    cpu_right: f32,
    mem_right: f32,
    threads_right: f32,
    actions_x: f32,
    show_threads: bool,
}

impl TableCols {
    fn new(row_w: f32) -> Self {
        let row_w = row_w.max(620.0);
        let show_threads = row_w >= 860.0;
        let pad = 12.0;
        let gap = 12.0;
        let w_pid = 58.0;
        let w_cpu = 66.0;
        let w_mem = 82.0;
        let w_thr = if show_threads { 48.0 } else { 0.0 };
        let w_act = 198.0;
        let fixed = pad * 2.0 + w_pid + w_cpu + w_mem + w_thr + w_act + gap * 5.0;
        let name_w = (row_w - fixed).max(140.0);
        let w_name = name_w;
        let pid_x = pad;
        let name_x = pid_x + w_pid + gap;
        let cpu_right = name_x + w_name + gap + w_cpu;
        let mem_right = cpu_right + gap + w_mem;
        let threads_right = mem_right + gap + w_thr;
        let actions_x = row_w - pad - w_act;
        Self { total_w: row_w, pid_x, name_x, name_w, cpu_right, mem_right, threads_right, actions_x, show_threads }
    }
}

fn paint_table_header(painter: &egui::Painter, p: &MiuixPalette, rect: Rect, c: &TableCols) {
    painter.rect_filled(rect, CornerRadius::same(8), p.bg_elevated);
    let y = rect.center().y;
    let lx = rect.left();
    let font = bold_font(11.0);
    let col = p.text_secondary;
    painter.text(Pos2::new(lx + c.pid_x, y), Align2::LEFT_CENTER, "PID", font.clone(), col);
    painter.text(Pos2::new(lx + c.name_x, y), Align2::LEFT_CENTER, "进程名", font.clone(), col);
    painter.text(Pos2::new(lx + c.cpu_right, y), Align2::RIGHT_CENTER, "CPU 占用", font.clone(), col);
    painter.text(Pos2::new(lx + c.mem_right, y), Align2::RIGHT_CENTER, "内存 (MB)", font.clone(), col);
    if c.show_threads {
        painter.text(Pos2::new(lx + c.threads_right, y), Align2::RIGHT_CENTER, "线程", font.clone(), col);
    }
    painter.text(Pos2::new(lx + c.actions_x + 99.0, y), Align2::CENTER_CENTER, "操作", font, col);
}

fn pill_rect(x: f32, center_y: f32, w: f32) -> Rect {
    Rect::from_min_size(Pos2::new(x, center_y - 13.0), Vec2::new(w, 26.0))
}

fn truncate_to_width(painter: &egui::Painter, text: &str, font: egui::FontId, max_w: f32, color: Color32) -> std::sync::Arc<egui::Galley> {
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

#[derive(Debug, Clone, Copy)]
enum ActionKind {
    Primary,
    Tonal,
    Danger,
    DangerSolid,
    Disabled,
}

/// Custom-painted pill action inside a table row. Returns the real egui Response so clicks,
/// hover highlighting and cursor feedback behave like a native button.
fn paint_action(ui: &mut Ui, p: &MiuixPalette, rect: Rect, id_key: (&str, u32), label: &str, kind: ActionKind, enabled: bool) -> Response {
    let id = Id::new(("wg_proc_action", id_key.0, id_key.1));
    let resp = ui.interact(rect, id, if enabled { Sense::click() } else { Sense::hover() });
    let (fill, fg, stroke) = match kind {
        ActionKind::Primary => (p.primary_fill, p.on_primary, Color32::TRANSPARENT),
        ActionKind::Tonal => (p.primary_soft, p.primary_text, Color32::TRANSPARENT),
        ActionKind::Danger => (p.status_danger_soft, p.status_danger_text, Color32::TRANSPARENT),
        ActionKind::DangerSolid => (p.status_danger, p.on_primary, Color32::TRANSPARENT),
        ActionKind::Disabled => (p.bg_inset, p.text_secondary, p.border_control),
    };
    let fill = if enabled && resp.hovered() {
        blend_color(fill, Color32::WHITE, if p.is_dark { 0.14 } else { 0.10 })
    } else if enabled && resp.is_pointer_button_down_on() {
        blend_color(fill, Color32::BLACK, 0.10)
    } else {
        fill
    };
    let painter = ui.painter_at(ui.clip_rect());
    painter.rect_filled(rect, CornerRadius::same(13), fill);
    if stroke != Color32::TRANSPARENT {
        painter.rect_stroke(rect, CornerRadius::same(13), Stroke::new(1.0_f32, stroke), StrokeKind::Inside);
    }
    painter.text(rect.center(), Align2::CENTER_CENTER, label, regular_font(11.0), fg);
    resp
}
