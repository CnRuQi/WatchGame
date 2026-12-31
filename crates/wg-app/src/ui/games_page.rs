use eframe::egui::{self, Color32, CornerRadius, Frame, Margin, RichText, ScrollArea, Ui, Vec2};

use super::client::UiCmd;
use super::theme::{bold_font, mono_font, regular_font, GAMES_CARD_MIN_H};
use super::widgets::{
    miuix_badge, miuix_button, miuix_card, miuix_card_min_height, miuix_divider, miuix_inset_box,
    miuix_section_header, miuix_segmented, miuix_switch, ButtonShape, ButtonTone,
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
    blacklist_filter: String,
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
            blacklist_filter: String::new(),
        }
    }

    pub fn is_scanning_procs(&self) -> bool {
        self.subtab == GameListTab::TopProcesses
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
                    ("Top-30 进程", GameListTab::TopProcesses),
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
                            true,
                        )
                        .clicked()
                        {
                            ctx.client.send(UiCmd::RefreshProcesses);
                        }
                    } else if miuix_button(
                        ui,
                        p,
                        "保存名单",
                        Vec2::new(88.0, 28.0),
                        ButtonTone::Primary,
                        ButtonShape::Pill,
                        true,
                    )
                    .clicked()
                    {
                        save_requested = true;
                    }
                });
            });
        });

        let subtab_changed = self.subtab != prev_subtab;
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
        let gd = &mut ctx.draft_config.game_detection;
        let subtab = self.subtab;

        miuix_card_min_height(ui, p, Margin::same(16), GAMES_CARD_MIN_H, |ui| {
            miuix_switch(
                ui,
                p,
                "gd_auto_3d",
                &mut gd.auto_detect_foreground_3d,
                "自动识别前台 3D 游戏（依托 6 大类精确黑名单、3s 去抖与强 3D 证据防误判）",
            );
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(
                    RichText::new(format!(
                        "当前已配置 {} 个游戏库目录识别规则 · 去抖 {}ms · 严格按基名匹配（绝不子串误杀）",
                        gd.game_library_folders.len(),
                        gd.heuristic_enter_debounce_ms
                    ))
                    .font(regular_font(11.0))
                    .color(p.text_tertiary),
                )
                .truncate(),
            );
            ui.add_space(4.0);
            miuix_inset_box(ui, p, Margin::symmetric(10, 6), |ui| {
                ui.label(
                    RichText::new("Minecraft Java / Bedrock 支持：支持窗口化与无边框全屏帧率监测；通用 JVM（javaw.exe / java.exe）已启用标题与出帧消歧防误绑 Gradle/IDE；不 Hook 传统 OpenGL 独占全屏。")
                        .font(regular_font(11.0))
                        .color(p.text_secondary),
                );
            });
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
                if subtab == GameListTab::Blacklist {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.blacklist_filter)
                                .hint_text("筛选进程名…")
                                .desired_width(160.0)
                                .font(mono_font(11.5)),
                        );
                    });
                }
            });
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
                    if !val.is_empty() && !list.iter().any(|x| x.eq_ignore_ascii_case(val)) {
                        list.push(val.to_string());
                        input_buf.clear();
                    }
                }
            });

            ui.add_space(8.0);
            let filter_lower = if subtab == GameListTab::Blacklist {
                self.blacklist_filter.trim().to_ascii_lowercase()
            } else {
                String::new()
            };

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
                            ui.horizontal(|ui| {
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
    }

    fn render_top_processes(&mut self, ui: &mut Ui, ctx: &mut UiViewCtx<'_>) {
        let p = ctx.palette;
        let state = ctx.state;
        let mut add_to_whitelist: Option<String> = None;
        let mut add_to_blacklist: Option<String> = None;
        let mut pin_req: Option<(u32, String, Option<String>)> = None;
        let mut unpin_req = false;
        let active_pid = state.snapshot.active_session.as_ref().map(|s| s.pid);

        miuix_card_min_height(ui, p, Margin::same(16), GAMES_CARD_MIN_H, |ui| {
            ui.horizontal_wrapped(|ui| {
                miuix_section_header(
                    ui,
                    p,
                    "按需 Top-30 进程监控",
                    Some("切离本页签或关闭窗口后立即停扫"),
                );
                if let Some(ref s) = state.snapshot.active_session {
                    if s.pid != 0 {
                        miuix_badge(ui, &format!("监控中: {} (PID {})", s.exe_name, s.pid), p.status_ok_text, p.status_ok_soft);
                    }
                }
            });
            ui.add_space(8.0);
            miuix_inset_box(ui, p, Margin::same(10), |ui| {
                let row_w = ui.available_width();
                let col_pid = 60.0_f32;
                let col_cpu = 60.0_f32;
                let col_mem = 78.0_f32;
                let col_thr = 48.0_f32;
                let col_act = 196.0_f32;
                let fixed_sum = col_pid + col_cpu + col_mem + col_thr + col_act + 40.0;
                let col_name = (row_w - fixed_sum).max(120.0);

                if state.top_processes.is_empty() {
                    ui.label(
                        RichText::new("正在采集进程快照，或点击右上角「立即刷新」…")
                            .font(regular_font(12.0))
                            .color(p.text_tertiary),
                    );
                    return;
                }

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    for (txt, w) in [
                        ("PID", col_pid),
                        ("进程名", col_name),
                        ("CPU%", col_cpu),
                        ("内存 (MB)", col_mem),
                        ("线程", col_thr),
                        ("操作", col_act),
                    ] {
                        ui.add_sized(
                            Vec2::new(w, 22.0),
                            egui::Label::new(
                                RichText::new(txt)
                                    .font(bold_font(11.5))
                                    .color(p.text_secondary),
                            ),
                        );
                    }
                });
                miuix_divider(ui, p, 0.0);

                ScrollArea::vertical()
                    .id_salt("proc_scroll")
                    .max_height(408.0)
                    .show(ui, |ui| {
                        for (idx, proc_entry) in state.top_processes.iter().enumerate() {
                            let is_pinned = active_pid == Some(proc_entry.pid) && proc_entry.pid != 0;
                            let bg = if is_pinned {
                                p.status_ok_soft
                            } else if idx % 2 == 1 {
                                if p.is_dark {
                                    Color32::from_rgba_unmultiplied(255, 255, 255, 8)
                                } else {
                                    Color32::from_rgba_unmultiplied(15, 23, 42, 7)
                                }
                            } else {
                                Color32::TRANSPARENT
                            };
                            Frame::new()
                                .fill(bg)
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::symmetric(0, 3))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 8.0;
                                        ui.add_sized(
                                            Vec2::new(col_pid, 24.0),
                                            egui::Label::new(
                                                RichText::new(proc_entry.pid.to_string())
                                                    .font(mono_font(11.5))
                                                    .color(p.text_secondary),
                                            ),
                                        );
                                        ui.allocate_ui_with_layout(
                                            Vec2::new(col_name, 24.0),
                                            egui::Layout::left_to_right(egui::Align::Center),
                                            |ui| {
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(&proc_entry.name)
                                                            .font(mono_font(11.5))
                                                            .color(if is_pinned { p.status_ok_text } else { p.text_primary }),
                                                    )
                                                    .truncate(),
                                                );
                                            },
                                        );
                                        ui.add_sized(
                                            Vec2::new(col_cpu, 24.0),
                                            egui::Label::new(
                                                RichText::new(format!("{:.1}%", proc_entry.cpu_pct))
                                                    .font(mono_font(11.5))
                                                    .color(p.primary_text),
                                            ),
                                        );
                                        ui.add_sized(
                                            Vec2::new(col_mem, 24.0),
                                            egui::Label::new(
                                                RichText::new(format!("{:.1}", proc_entry.memory_mb))
                                                    .font(mono_font(11.5))
                                                    .color(p.text_primary),
                                            ),
                                        );
                                        ui.add_sized(
                                            Vec2::new(col_thr, 24.0),
                                            egui::Label::new(
                                                RichText::new(proc_entry.thread_count.to_string())
                                                    .font(mono_font(11.5))
                                                    .color(p.text_secondary),
                                            ),
                                        );
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 4.0;
                                            if is_pinned {
                                                if miuix_button(ui, p, "停止", Vec2::new(48.0, 22.0), ButtonTone::DangerSolid, ButtonShape::Pill, true).clicked() {
                                                    unpin_req = true;
                                                }
                                            } else if miuix_button(ui, p, "监控", Vec2::new(48.0, 22.0), ButtonTone::Primary, ButtonShape::Pill, true).clicked() {
                                                pin_req = Some((proc_entry.pid, proc_entry.name.clone(), None));
                                            }
                                            let already_wl = ctx.draft_config.game_detection.whitelist_exes.iter().any(|x| x.eq_ignore_ascii_case(&proc_entry.name));
                                            if already_wl {
                                                miuix_button(ui, p, "已白", Vec2::new(66.0, 22.0), ButtonTone::Secondary, ButtonShape::Pill, false);
                                            } else if miuix_button(ui, p, "+白名单", Vec2::new(66.0, 22.0), ButtonTone::Tonal, ButtonShape::Pill, true).clicked() {
                                                add_to_whitelist = Some(proc_entry.name.clone());
                                            }
                                            let already_bl = ctx.draft_config.game_detection.blacklist_exes.iter().any(|x| x.eq_ignore_ascii_case(&proc_entry.name));
                                            if already_bl {
                                                miuix_button(ui, p, "已拉黑", Vec2::new(56.0, 22.0), ButtonTone::Secondary, ButtonShape::Pill, false);
                                            } else if miuix_button(ui, p, "拉黑", Vec2::new(56.0, 22.0), ButtonTone::Danger, ButtonShape::Pill, true).clicked() {
                                                add_to_blacklist = Some(proc_entry.name.clone());
                                            }
                                        });
                                    });
                                });
                        }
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
