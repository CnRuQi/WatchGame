use eframe::egui::{
    self, Align2, Color32, CornerRadius, Margin, Pos2, Rect, RichText, Sense, Stroke, StrokeKind,
    Ui, Vec2,
};
use wg_core::config::{AnchorPosition, OverlayConfig, OverlayPreset, PerGameProfile, TextEdgeStyle};
use wg_overlay::{
    build_scene, compute_overlay_origin, RectI, MAX_FONT_SIZE_DELTA, MIN_FONT_SIZE_DELTA,
};

use super::client::UiCmd;
use super::overlay_preview::{draw_overlay_scene_egui, draw_preview_backdrop, PreviewBackdrop, PreviewCache};
use super::theme::{
    bold_font, mono_font, regular_font, MiuixPalette, RADIUS_CONTROL, STUDIO_CARD_MIN_H,
    STUDIO_PREVIEW_H,
};
use super::widgets::{
    miuix_anchor_dot, miuix_badge, miuix_button, miuix_card, miuix_card_min_height, miuix_divider,
    miuix_inset_box, miuix_section_header, miuix_segmented, miuix_slider, miuix_switch,
    miuix_text_edit, ButtonShape, ButtonTone,
};
use super::UiViewCtx;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HotkeySlot {
    Toggle,
    Lock,
    ResetLows,
    CyclePreset,
}

#[derive(Debug)]
pub struct OverlayPage {
    backdrop: PreviewBackdrop,
    prefer_mock_data: bool,
    capturing_hotkey: Option<HotkeySlot>,
    preview: PreviewCache,
    selected_profile_exe: Option<String>,
    new_profile_exe: String,
    adding_profile: bool,
}

impl Default for OverlayPage {
    fn default() -> Self {
        Self::new()
    }
}

impl OverlayPage {
    pub fn new() -> Self {
        Self {
            backdrop: PreviewBackdrop::DarkGame,
            prefer_mock_data: true,
            capturing_hotkey: None,
            preview: PreviewCache::default(),
            selected_profile_exe: None,
            new_profile_exe: String::new(),
            adding_profile: false,
        }
    }

    pub fn release_preview_resources(&mut self) {
        self.preview.release();
    }

    pub fn is_capturing_hotkey(&self) -> bool {
        self.capturing_hotkey.is_some()
    }

    pub fn select_profile(&mut self, exe_name: &str) {
        let trimmed = exe_name.trim();
        if trimmed.is_empty() {
            self.selected_profile_exe = None;
        } else {
            self.selected_profile_exe = Some(trimmed.to_string());
        }
    }

    fn effective_preview_config(&self, ctx: &UiViewCtx<'_>) -> OverlayConfig {
        if let Some(ref exe) = self.selected_profile_exe {
            if let Some(prof) = ctx.draft_config.resolve_profile(exe) {
                let mut eff = PerGameProfile::apply_profile(&ctx.draft_config.overlay, prof);
                eff.preview_mode = ctx.draft_config.overlay.preview_mode;
                return eff;
            }
        }
        ctx.draft_config.overlay.clone()
    }

    pub fn render(&mut self, ui: &mut Ui, ctx: &mut UiViewCtx<'_>) {
        let p = ctx.palette;
        self.handle_hotkey_capture(ui, ctx);

        // If selected profile was deleted externally, fall back to global default.
        if let Some(ref exe) = self.selected_profile_exe {
            if ctx.draft_config.resolve_profile(exe).is_none() {
                self.selected_profile_exe = None;
            }
        }

        let mut save_requested = false;
        let mut preview_toggle: Option<bool> = None;
        let mut visible_toggle: Option<bool> = None;

        // Compact single-row top controls bar with Per-Game Profile selector.
        miuix_card(ui, p, Margin::symmetric(14, 7), |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(10.0, 5.0);
                let ov = &mut ctx.draft_config.overlay;
                if miuix_switch(ui, p, "ov_enabled", &mut ov.enabled, "启用浮窗").changed() {
                    visible_toggle = Some(ov.enabled);
                }
                miuix_switch(ui, p, "ov_locked", &mut ov.locked, "锁定位置");
                miuix_switch(ui, p, "ov_exclude_cap", &mut ov.exclude_from_capture, "防录屏");

                ui.label(RichText::new("方案").font(regular_font(11.5)).color(p.text_secondary));
                let cur_prof_label = self.selected_profile_exe.as_deref().unwrap_or("全局默认");
                egui::ComboBox::from_id_salt("ov_profile_combo")
                    .selected_text(cur_prof_label)
                    .width(132.0)
                    .show_ui(ui, |ui| {
                        if ui.selectable_label(self.selected_profile_exe.is_none(), "全局默认").clicked() {
                            self.selected_profile_exe = None;
                        }
                        let names: Vec<String> = ctx
                            .draft_config
                            .per_game_profiles
                            .iter()
                            .map(|pr| pr.exe_name.clone())
                            .collect();
                        for name in names {
                            let sel = self
                                .selected_profile_exe
                                .as_deref()
                                .is_some_and(|e| e.eq_ignore_ascii_case(&name));
                            if ui.selectable_label(sel, format!("{name} · 专属")).clicked() {
                                self.selected_profile_exe = Some(name);
                            }
                        }
                    });
                if miuix_button(ui, p, "+ 专属", Vec2::new(58.0, 24.0), ButtonTone::Secondary, ButtonShape::Pill, true).clicked() {
                    self.adding_profile = !self.adding_profile;
                }
                if let Some(ref exe) = self.selected_profile_exe.clone() {
                    if miuix_button(ui, p, "删除方案", Vec2::new(66.0, 24.0), ButtonTone::Danger, ButtonShape::Pill, true).clicked() {
                        ctx.draft_config.per_game_profiles.retain(|pr| !pr.exe_name.eq_ignore_ascii_case(exe));
                        self.selected_profile_exe = None;
                        save_requested = true;
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let save_lbl = if self.selected_profile_exe.is_some() { "保存方案" } else { "应用并保存" };
                    if miuix_button(ui, p, save_lbl, Vec2::new(92.0, 26.0), ButtonTone::Primary, ButtonShape::Pill, true).clicked() {
                        save_requested = true;
                    }
                    let preview_on = ctx.draft_config.overlay.preview_mode;
                    if miuix_button(
                        ui,
                        p,
                        if preview_on { "停止桌面预览" } else { "桌面预览" },
                        Vec2::new(92.0, 26.0),
                        ButtonTone::Tonal,
                        ButtonShape::Pill,
                        true,
                    )
                    .clicked()
                    {
                        ctx.draft_config.overlay.preview_mode = !preview_on;
                        preview_toggle = Some(!preview_on);
                    }
                });
            });

            if self.adding_profile {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    miuix_text_edit(ui, p, &mut self.new_profile_exe, "输入游戏 EXE 名，如 StarRail.exe", 240.0);
                    if miuix_button(ui, p, "创建", Vec2::new(56.0, 26.0), ButtonTone::Primary, ButtonShape::Rounded, true).clicked() {
                        let exe = self.new_profile_exe.trim().to_string();
                        if !exe.is_empty() {
                            if ctx.draft_config.resolve_profile(&exe).is_none() {
                                ctx.draft_config.per_game_profiles.push(PerGameProfile {
                                    exe_name: exe.clone(),
                                    preset: Some(ctx.draft_config.overlay.preset),
                                    anchor: Some(ctx.draft_config.overlay.anchor),
                                    bg_opacity: Some(ctx.draft_config.overlay.bg_opacity),
                                    scale: Some(ctx.draft_config.overlay.scale),
                                    enabled: Some(ctx.draft_config.overlay.enabled),
                                });
                            }
                            self.selected_profile_exe = Some(exe);
                            self.new_profile_exe.clear();
                            self.adding_profile = false;
                            save_requested = true;
                        }
                    }
                    if miuix_button(ui, p, "取消", Vec2::new(48.0, 26.0), ButtonTone::Secondary, ButtonShape::Rounded, true).clicked() {
                        self.adding_profile = false;
                    }
                });
            }

            if let Some(ref exe) = self.selected_profile_exe {
                ui.add_space(5.0);
                miuix_badge(
                    ui,
                    &format!("正在编辑专属方案：{exe}（仅影响该游戏，不改动全局默认）"),
                    p.primary_text,
                    p.primary_soft,
                );
            }
        });

        if let Some(on) = visible_toggle {
            ctx.client.send(UiCmd::SetOverlayVisible(on));
        }
        if let Some(on) = preview_toggle {
            ctx.client.send(UiCmd::SetOverlayPreview(on));
        }

        ui.add_space(8.0);

        // Adaptive preview stage height (fixes V-04 first-screen clipping!).
        let stage_cfg = self.effective_preview_config(ctx);
        self.render_preview_stage(ui, ctx, &stage_cfg);

        ui.add_space(8.0);

        let avail = ui.available_width();
        let mut capture_req = self.capturing_hotkey;
        let fonts = &ctx.state.available_fonts;
        let monitors = &ctx.state.connected_monitors;
        let editing_profile = self.selected_profile_exe.clone();

        if let Some(exe) = editing_profile {
            if let Some(idx) = ctx
                .draft_config
                .per_game_profiles
                .iter()
                .position(|pr| pr.exe_name.eq_ignore_ascii_case(&exe))
            {
                let base_ov = ctx.draft_config.overlay.clone();
                render_profile_editor_card(ui, p, &mut ctx.draft_config.per_game_profiles[idx], &base_ov);
                ui.add_space(8.0);
            }
        }

        if avail >= 720.0 {
            ui.columns(2, |cols| {
                render_layout_card(
                    &mut cols[0],
                    p,
                    &mut ctx.draft_config.overlay,
                    &mut capture_req,
                    fonts,
                    monitors,
                );
                render_items_card(&mut cols[1], p, &mut ctx.draft_config.overlay);
            });
        } else {
            render_layout_card(ui, p, &mut ctx.draft_config.overlay, &mut capture_req, fonts, monitors);
            ui.add_space(8.0);
            render_items_card(ui, p, &mut ctx.draft_config.overlay);
        }
        self.capturing_hotkey = capture_req;

        if save_requested {
            ctx.client.send(UiCmd::SaveConfig(Box::new(ctx.draft_config.clone())));
        }
    }

    fn handle_hotkey_capture(&mut self, ui: &Ui, ctx: &mut UiViewCtx<'_>) {
        let Some(slot) = self.capturing_hotkey else {
            return;
        };
        let mut captured: Option<String> = None;
        let mut cancelled = false;
        let mut missing_mod = false;

        ui.input(|input| {
            for ev in &input.events {
                if let egui::Event::Key {
                    key,
                    pressed: true,
                    repeat: false,
                    modifiers,
                    ..
                } = ev
                {
                    if *key == egui::Key::Escape {
                        cancelled = true;
                        break;
                    }
                    let is_fn_key = matches!(
                        key,
                        egui::Key::F1 | egui::Key::F2 | egui::Key::F3 | egui::Key::F4
                            | egui::Key::F5 | egui::Key::F6 | egui::Key::F7 | egui::Key::F8
                            | egui::Key::F9 | egui::Key::F10 | egui::Key::F11 | egui::Key::F12
                    );
                    if !(modifiers.ctrl || modifiers.alt || modifiers.shift) && !is_fn_key {
                        missing_mod = true;
                        continue;
                    }
                    if let Some(key_name) = egui_key_label(*key) {
                        let mut parts = Vec::with_capacity(4);
                        if modifiers.ctrl { parts.push("Ctrl"); }
                        if modifiers.alt { parts.push("Alt"); }
                        if modifiers.shift { parts.push("Shift"); }
                        parts.push(key_name);
                        captured = Some(parts.join("+"));
                        break;
                    }
                }
            }
        });

        if cancelled {
            self.capturing_hotkey = None;
            (ctx.toast_fn)("已取消热键录制".to_string(), false);
            return;
        }
        if let Some(combo) = captured {
            let ov = &mut ctx.draft_config.overlay;
            let bench_hk = &ctx.draft_config.benchmark.hotkey_benchmark;
            let others: [&str; 4] = match slot {
                HotkeySlot::Toggle => [&ov.hotkey_toggle_lock, &ov.hotkey_reset_lows, &ov.hotkey_cycle_preset, bench_hk],
                HotkeySlot::Lock => [&ov.hotkey_toggle, &ov.hotkey_reset_lows, &ov.hotkey_cycle_preset, bench_hk],
                HotkeySlot::ResetLows => [&ov.hotkey_toggle, &ov.hotkey_toggle_lock, &ov.hotkey_cycle_preset, bench_hk],
                HotkeySlot::CyclePreset => [&ov.hotkey_toggle, &ov.hotkey_toggle_lock, &ov.hotkey_reset_lows, bench_hk],
            };
            if others.iter().any(|o| !o.is_empty() && combo.eq_ignore_ascii_case(o)) {
                (ctx.toast_fn)(format!("热键 {combo} 与其他操作冲突"), true);
            } else {
                match slot {
                    HotkeySlot::Toggle => ov.hotkey_toggle = combo.clone(),
                    HotkeySlot::Lock => ov.hotkey_toggle_lock = combo.clone(),
                    HotkeySlot::ResetLows => ov.hotkey_reset_lows = combo.clone(),
                    HotkeySlot::CyclePreset => ov.hotkey_cycle_preset = combo.clone(),
                }
                (ctx.toast_fn)(format!("已录制热键: {combo}（请点击「应用并保存」生效）"), false);
            }
            self.capturing_hotkey = None;
        } else if missing_mod {
            (ctx.toast_fn)("非功能键请配合 Ctrl / Alt / Shift 组合".to_string(), true);
        }
    }

    fn render_preview_stage(&mut self, ui: &mut Ui, ctx: &UiViewCtx<'_>, ov: &OverlayConfig) {
        let p = ctx.palette;
        let stage_h = match ov.preset {
            OverlayPreset::CompactBar | OverlayPreset::MinimalFps => STUDIO_PREVIEW_H,
            OverlayPreset::DetailedCard => 168.0,
            OverlayPreset::FullMonitor => 204.0,
        };

        miuix_card(ui, p, Margin::symmetric(14, 8), |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);
                miuix_section_header(ui, p, "实时预览舞台", Some("Direct2D 离屏 1:1 像素预览（忠实显示 0% 透明）"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let data_opts = [("模拟 120 FPS", true), ("真实数据", false)];
                    miuix_segmented(ui, p, "ov_data_src", &data_opts, &mut self.prefer_mock_data);
                    let bg_opts = [
                        ("深色夜景", PreviewBackdrop::DarkGame),
                        ("浅色雪地", PreviewBackdrop::LightSnow),
                        ("霓虹网格", PreviewBackdrop::HighContrastNeon),
                    ];
                    miuix_segmented(ui, p, "ov_bg_seg", &bg_opts, &mut self.backdrop);
                });
            });
            ui.add_space(5.0);

            let stage_w = ui.available_width().max(240.0);
            let (stage_rect, _) = ui.allocate_exact_size(Vec2::new(stage_w, stage_h), Sense::hover());

            let demo_snap;
            let live_has_fps = ctx.state.snapshot.fps.fps > 0.0;
            let using_mock = self.prefer_mock_data || !live_has_fps;
            let snapshot_ref = if !self.prefer_mock_data && live_has_fps {
                &ctx.state.snapshot
            } else if self.prefer_mock_data {
                demo_snap = crate::selftest::build_demo_game_snapshot();
                &demo_snap
            } else {
                &ctx.state.snapshot
            };

            let dpi_scale = ui.ctx().pixels_per_point().clamp(1.0, 2.0);
            let d2d_ready = self.preview.ensure_rendered(ui.ctx(), ov, snapshot_ref, using_mock, dpi_scale);

            let painter = ui.painter_at(stage_rect);
            draw_preview_backdrop(&painter, stage_rect, self.backdrop);

            let vp_scale_x = stage_rect.width() / 1920.0;
            let vp_scale_y = stage_rect.height() / 1080.0;
            let ox = (ov.offset_x.clamp(0.0, 600.0) * vp_scale_x).round() as i32;
            let oy = (ov.offset_y.clamp(0.0, 600.0) * vp_scale_y).round() as i32;
            let bounds = RectI::new(
                stage_rect.left().round() as i32 + 6,
                stage_rect.top().round() as i32 + 6,
                stage_rect.right().round() as i32 - 6,
                stage_rect.bottom().round() as i32 - 6,
            );

            let (logical_w, logical_h, mode_tag) = if d2d_ready {
                if let Some(ref tex) = self.preview.texture {
                    let (pw, ph) = self.preview.last_scene_px;
                    let lw = (pw as f32 / dpi_scale).max(1.0);
                    let lh = (ph as f32 / dpi_scale).max(1.0);
                    let fit_ratio = ((stage_rect.width() - 24.0) / lw)
                        .min((stage_rect.height() - 16.0) / lh)
                        .clamp(0.25, 1.0);
                    let draw_w = (lw * fit_ratio).round() as i32;
                    let draw_h = (lh * fit_ratio).round() as i32;
                    let (origin_x, origin_y) = compute_overlay_origin(bounds, (draw_w, draw_h), ov.anchor, ox, oy);
                    let img_rect = Rect::from_min_size(Pos2::new(origin_x as f32, origin_y as f32), Vec2::new(draw_w as f32, draw_h as f32));
                    painter.image(tex.id(), img_rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                    (lw.round() as u32, lh.round() as u32, "Direct2D")
                } else {
                    (0, 0, "回退渲染")
                }
            } else {
                let scene = build_scene(ov, snapshot_ref);
                let fit_ratio = ((stage_rect.width() - 24.0) / scene.width.max(1) as f32)
                    .min((stage_rect.height() - 16.0) / scene.height.max(1) as f32)
                    .clamp(0.25, 1.0);
                let draw_w = (scene.width as f32 * fit_ratio).round() as i32;
                let draw_h = (scene.height as f32 * fit_ratio).round() as i32;
                let (origin_x, origin_y) = compute_overlay_origin(bounds, (draw_w, draw_h), ov.anchor, ox, oy);
                draw_overlay_scene_egui(&painter, Pos2::new(origin_x as f32, origin_y as f32), fit_ratio, &scene);
                (scene.width, scene.height, "回退渲染")
            };

            let hint_col = match self.backdrop {
                PreviewBackdrop::LightSnow => Color32::from_rgba_unmultiplied(15, 23, 42, 130),
                _ => Color32::from_rgba_unmultiplied(248, 250, 252, 125),
            };
            painter.text(
                Pos2::new(stage_rect.right() - 10.0, stage_rect.bottom() - 5.0),
                Align2::RIGHT_BOTTOM,
                format!("1920 × 1080 模拟视口 · {logical_w} × {logical_h} px · {mode_tag}"),
                mono_font(9.5),
                hint_col,
            );
        });
    }
}

fn render_profile_editor_card(
    ui: &mut Ui,
    p: &MiuixPalette,
    prof: &mut PerGameProfile,
    base: &OverlayConfig,
) {
    miuix_card(ui, p, Margin::symmetric(14, 10), |ui| {
        ui.horizontal_wrapped(|ui| {
            miuix_section_header(ui, p, &format!("专属方案参数 · {}", prof.exe_name), Some("留空则继承全局默认"));
        });
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(14.0, 6.0);
            let mut en = prof.enabled.unwrap_or(base.enabled);
            if miuix_switch(ui, p, "prof_en", &mut en, "启用浮窗").changed() {
                prof.enabled = Some(en);
            }
            let cur_preset = prof.preset.unwrap_or(base.preset);
            let mut sel_preset = cur_preset;
            let preset_opts = [
                ("紧凑", OverlayPreset::CompactBar),
                ("极简", OverlayPreset::MinimalFps),
                ("详细", OverlayPreset::DetailedCard),
                ("全核", OverlayPreset::FullMonitor),
            ];
            if miuix_segmented(ui, p, "prof_preset_seg", &preset_opts, &mut sel_preset) {
                prof.preset = Some(sel_preset);
            }
            let mut opa = prof.bg_opacity.unwrap_or(base.bg_opacity);
            let opa_lbl = format!("{:.0}%", opa * 100.0);
            if miuix_slider(ui, p, "不透明度", &mut opa, 0.0..=1.0, p.primary_accent, &opa_lbl).changed() {
                prof.bg_opacity = Some(opa);
            }
            let mut sc = prof.scale.unwrap_or(base.scale);
            let sc_lbl = format!("{sc:.2}x");
            if miuix_slider(ui, p, "缩放", &mut sc, 0.75..=2.0, p.primary_accent, &sc_lbl).changed() {
                prof.scale = Some(sc);
            }
        });
    });
}

fn render_layout_card(
    ui: &mut Ui,
    p: &MiuixPalette,
    ov: &mut OverlayConfig,
    capturing: &mut Option<HotkeySlot>,
    available_fonts: &[String],
    connected_monitors: &[String],
) {
    miuix_card_min_height(ui, p, Margin::same(12), STUDIO_CARD_MIN_H, |ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        miuix_section_header(ui, p, "预设与定位", None);

        let preset_opts = [
            ("紧凑横条", OverlayPreset::CompactBar),
            ("极简帧率", OverlayPreset::MinimalFps),
            ("详细卡片", OverlayPreset::DetailedCard),
            ("全核诊断", OverlayPreset::FullMonitor),
        ];
        miuix_segmented(ui, p, "hud_preset_seg", &preset_opts, &mut ov.preset);

        // Side-by-side 9-grid anchor + Monitor/Edge/Blur (eliminates 45% wasted right area, fixes V-04 & V-15).
        let anchors = [
            [AnchorPosition::TopLeft, AnchorPosition::TopCenter, AnchorPosition::TopRight],
            [AnchorPosition::MiddleLeft, AnchorPosition::MiddleCenter, AnchorPosition::MiddleRight],
            [AnchorPosition::BottomLeft, AnchorPosition::BottomCenter, AnchorPosition::BottomRight],
        ];
        let draw_anchor_grid = |ui: &mut Ui, ov: &mut OverlayConfig| {
            miuix_inset_box(ui, p, Margin::same(6), |ui| {
                egui::Grid::new("anchor_grid").spacing([5.0, 5.0]).show(ui, |ui| {
                    for (r, row_anchors) in anchors.iter().enumerate() {
                        for (c, &anchor) in row_anchors.iter().enumerate() {
                            let sel = ov.anchor == anchor;
                            let (rect, resp) = ui.allocate_exact_size(Vec2::new(46.0, 24.0), Sense::click());
                            let bg = if sel { p.primary_fill } else if resp.hovered() { p.bg_hover } else { p.bg_surface };
                            let painter = ui.painter();
                            painter.rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), bg);
                            painter.rect_stroke(rect, CornerRadius::same(RADIUS_CONTROL), Stroke::new(1.0_f32, if sel { p.primary_fill } else { p.border_hairline }), StrokeKind::Inside);
                            miuix_anchor_dot(painter, rect, r, c, if sel { p.on_primary } else { p.text_secondary });
                            if resp.clicked() { ov.anchor = anchor; }
                        }
                        ui.end_row();
                    }
                });
            });
        };
        let draw_anchor_opts = |ui: &mut Ui, ov: &mut OverlayConfig| {
            ui.spacing_mut().item_spacing.y = 5.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(RichText::new("显示器").font(regular_font(11.0)).color(p.text_secondary));
                let cur_mon = ov.monitor_name.as_deref().filter(|s| !s.is_empty()).unwrap_or("自动跟随游戏屏");
                let combo_w = (ui.available_width() - 4.0).clamp(100.0, 196.0);
                egui::ComboBox::from_id_salt("hud_monitor_combo").selected_text(cur_mon).width(combo_w).show_ui(ui, |ui| {
                    if ui.selectable_label(ov.monitor_name.as_deref().is_none_or(str::is_empty), "自动跟随游戏屏").clicked() {
                        ov.monitor_name = None;
                    }
                    for m in connected_monitors {
                        let sel = ov.monitor_name.as_deref() == Some(m.as_str());
                        if ui.selectable_label(sel, m).clicked() { ov.monitor_name = Some(m.clone()); }
                    }
                });
            });
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                ui.label(RichText::new("边缘").font(regular_font(11.0)).color(p.text_secondary));
                let edge_opts = [
                    ("智能", TextEdgeStyle::Auto),
                    ("阴影", TextEdgeStyle::Shadow),
                    ("4向", TextEdgeStyle::Outline4),
                    ("8向", TextEdgeStyle::Outline8),
                ];
                miuix_segmented(ui, p, "hud_edge_seg", &edge_opts, &mut ov.text_edge);
            });
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);
                miuix_switch(ui, p, "ov_bg_blur", &mut ov.bg_blur, "毛玻璃底板");
                let cur_font = if ov.font_family.trim().is_empty() { "默认字体" } else { ov.font_family.trim() };
                let font_w = (ui.available_width() - 4.0).clamp(96.0, 130.0);
                egui::ComboBox::from_id_salt("hud_font_combo").selected_text(cur_font).width(font_w).show_ui(ui, |ui| {
                    if ui.selectable_label(ov.font_family.trim().is_empty(), "默认字体").clicked() {
                        ov.font_family.clear();
                    }
                    for f in available_fonts {
                        if ui.selectable_label(ov.font_family == *f, f).clicked() { ov.font_family = f.clone(); }
                    }
                });
            });
        };

        let inner_w = ui.available_width();
        let grid_box_w = 162.0_f32;
        let col_gap = 10.0_f32;
        if inner_w >= 410.0 {
            let right_col_w = (inner_w - grid_box_w - col_gap).max(160.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = col_gap;
                ui.allocate_ui_with_layout(
                    Vec2::new(grid_box_w, 94.0),
                    egui::Layout::top_down(egui::Align::LEFT),
                    |ui| {
                        ui.set_min_width(grid_box_w);
                        ui.set_max_width(grid_box_w);
                        draw_anchor_grid(ui, ov);
                    },
                );
                ui.allocate_ui_with_layout(
                    Vec2::new(right_col_w, 94.0),
                    egui::Layout::top_down(egui::Align::LEFT),
                    |ui| {
                        ui.set_min_width(right_col_w);
                        ui.set_max_width(right_col_w);
                        draw_anchor_opts(ui, ov);
                    },
                );
            });
        } else {
            ui.allocate_ui_with_layout(
                Vec2::new(grid_box_w, 94.0),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    ui.set_min_width(grid_box_w);
                    ui.set_max_width(grid_box_w);
                    draw_anchor_grid(ui, ov);
                },
            );
            ui.add_space(4.0);
            draw_anchor_opts(ui, ov);
        }

        let ox_str = format!("{:.0} px", ov.offset_x);
        miuix_slider(ui, p, "距锚点水平边距", &mut ov.offset_x, 0.0..=600.0, p.primary_accent, &ox_str);
        let oy_str = format!("{:.0} px", ov.offset_y);
        miuix_slider(ui, p, "距锚点垂直边距", &mut ov.offset_y, 0.0..=600.0, p.primary_accent, &oy_str);
        let scale_str = format!("{:.2}x", ov.scale);
        miuix_slider(ui, p, "缩放比例", &mut ov.scale, 0.75..=2.0, p.primary_accent, &scale_str);
        let opa_str = format!("{:.0}%", ov.bg_opacity * 100.0);
        miuix_slider(ui, p, "背景不透明度", &mut ov.bg_opacity, 0.0..=1.0, p.primary_accent, &opa_str);
        let rad_str = format!("{:.0} px", ov.corner_radius_px);
        miuix_slider(ui, p, "圆角半径", &mut ov.corner_radius_px, 0.0..=14.0, p.primary_accent, &rad_str);
        let fsize_str = format!("{:+.1} px", ov.font_size_delta);
        miuix_slider(ui, p, "字号微调", &mut ov.font_size_delta, MIN_FONT_SIZE_DELTA..=MAX_FONT_SIZE_DELTA, p.primary_accent, &fsize_str);

        ui.add_space(2.0);
        miuix_divider(ui, p, 0.0);
        miuix_section_header(ui, p, "全局热键", Some("点击录制，Esc 取消"));
        render_hotkey_row(ui, p, "显示 / 隐藏浮窗", &mut ov.hotkey_toggle, HotkeySlot::Toggle, capturing);
        render_hotkey_row(ui, p, "锁定 / 解锁拖动", &mut ov.hotkey_toggle_lock, HotkeySlot::Lock, capturing);
        render_hotkey_row(ui, p, "重置 1% / 0.1% Low", &mut ov.hotkey_reset_lows, HotkeySlot::ResetLows, capturing);
        render_hotkey_row(ui, p, "轮换监控方案", &mut ov.hotkey_cycle_preset, HotkeySlot::CyclePreset, capturing);
    });
}

fn render_hotkey_row(
    ui: &mut Ui,
    p: &MiuixPalette,
    label: &str,
    current: &mut String,
    slot: HotkeySlot,
    capturing: &mut Option<HotkeySlot>,
) {
    let active = *capturing == Some(slot);
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).font(regular_font(11.5)).color(p.text_secondary));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if miuix_button(ui, p, "清空", Vec2::new(42.0, 22.0), ButtonTone::Secondary, ButtonShape::Rounded, !current.is_empty()).clicked() {
                current.clear();
                if active { *capturing = None; }
            }
            let txt = if active { "请按下组合键…" } else if current.is_empty() { "已禁用" } else { current.as_str() };
            let btn = egui::Button::new(
                RichText::new(txt).font(mono_font(11.0)).color(if active { p.primary_text } else if current.is_empty() { p.text_tertiary } else { p.text_primary }),
            )
            .fill(if active { p.primary_soft } else { p.bg_inset })
            .stroke(Stroke::new(1.0_f32, if active { p.primary_accent } else { p.border_hairline }))
            .corner_radius(CornerRadius::same(RADIUS_CONTROL))
            .min_size(Vec2::new(118.0, 22.0));
            if ui.add(btn).clicked() {
                *capturing = if active { None } else { Some(slot) };
            }
        });
    });
}

fn render_items_card(ui: &mut Ui, p: &MiuixPalette, ov: &mut OverlayConfig) {
    miuix_card_min_height(ui, p, Margin::same(12), STUDIO_CARD_MIN_H, |ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        miuix_section_header(ui, p, "监控项开关", Some("3 列对齐布局"));
        let items = &mut ov.items;

        render_switch_grid(ui, p, "帧率", p.primary_text, "grid_fps", |ui| {
            miuix_switch(ui, p, "it_fps", &mut items.fps, "FPS");
            miuix_switch(ui, p, "it_1l", &mut items.fps_1_low, "1% Low");
            miuix_switch(ui, p, "it_01l", &mut items.fps_01_low, "0.1% Low");
            ui.end_row();
            miuix_switch(ui, p, "it_ft", &mut items.frame_time, "帧时间");
            miuix_switch(ui, p, "it_ftg", &mut items.frame_time_graph, "FT 曲线");
            ui.end_row();
        });

        render_switch_grid(ui, p, "处理器", p.p_core_text, "grid_cpu", |ui| {
            miuix_switch(ui, p, "it_cpu", &mut items.cpu_usage, "占用");
            miuix_switch(ui, p, "it_ctmp", &mut items.cpu_temp, "温度");
            miuix_switch(ui, p, "it_cclk", &mut items.cpu_clock, "频率");
            ui.end_row();
            miuix_switch(ui, p, "it_cpwr", &mut items.cpu_power, "功耗");
            miuix_switch(ui, p, "it_pe", &mut items.cpu_pe_cores, "P/E 核");
            ui.end_row();
        });

        render_switch_grid(ui, p, "显卡", p.status_ok_text, "grid_gpu", |ui| {
            miuix_switch(ui, p, "it_gpu", &mut items.gpu_usage, "占用");
            miuix_switch(ui, p, "it_gtmp", &mut items.gpu_temp, "温度");
            miuix_switch(ui, p, "it_gclk", &mut items.gpu_clock, "频率");
            ui.end_row();
            miuix_switch(ui, p, "it_gpwr", &mut items.gpu_power, "功耗");
            miuix_switch(ui, p, "it_gfan", &mut items.gpu_fan, "风扇");
            miuix_switch(ui, p, "it_vram", &mut items.vram, "显存");
            ui.end_row();
        });

        render_switch_grid(ui, p, "系统", p.text_secondary, "grid_sys", |ui| {
            miuix_switch(ui, p, "it_ram", &mut items.ram, "内存");
            miuix_switch(ui, p, "it_net", &mut items.network, "网络");
            miuix_switch(ui, p, "it_disk", &mut items.disk_temp, "盘温");
            ui.end_row();
            miuix_switch(ui, p, "it_time", &mut items.session_time, "时长");
            miuix_switch(ui, p, "it_mhz", &mut items.mouse_hz, "鼠标 Hz");
            miuix_switch(ui, p, "it_wthr", &mut items.weather, "天气");
            ui.end_row();
        });

        ui.add_space(2.0);
        miuix_section_header(ui, p, "阈值着色", None);
        let col = &mut ov.colors;
        let g_str = format!("{:.0}", col.fps_good_threshold);
        miuix_slider(ui, p, "FPS 正常阈值", &mut col.fps_good_threshold, 30.0..=240.0, p.status_ok, &g_str);
        let w_str = format!("{:.0}", col.fps_warn_threshold);
        miuix_slider(ui, p, "FPS 警告阈值", &mut col.fps_warn_threshold, 15.0..=120.0, p.status_warn, &w_str);
        let tw_str = format!("{:.0}°C", col.temp_warn_c);
        miuix_slider(ui, p, "温度警告线", &mut col.temp_warn_c, 50.0..=90.0, p.status_warn, &tw_str);
        let tc_str = format!("{:.0}°C", col.temp_crit_c);
        miuix_slider(ui, p, "温度危险线", &mut col.temp_crit_c, 65.0..=105.0, p.status_danger, &tc_str);

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);
            ui.label(RichText::new("正常").font(regular_font(11.0)).color(p.text_secondary));
            ui.color_edit_button_srgba_unmultiplied(&mut col.color_good);
            ui.label(RichText::new("警告").font(regular_font(11.0)).color(p.text_secondary));
            ui.color_edit_button_srgba_unmultiplied(&mut col.color_warn);
            ui.label(RichText::new("危险").font(regular_font(11.0)).color(p.text_secondary));
            ui.color_edit_button_srgba_unmultiplied(&mut col.color_crit);
            ui.label(RichText::new("背景").font(regular_font(11.0)).color(p.text_secondary));
            ui.color_edit_button_srgba_unmultiplied(&mut col.bg_color);
            for (tip, rgb) in [
                ("深邃黑", [11, 15, 23, 255]),
                ("海蓝灰", [18, 28, 44, 255]),
                ("曜石紫", [28, 20, 42, 255]),
                ("墨绿", [14, 30, 26, 255]),
                ("极地白", [244, 247, 252, 255]),
            ] {
                let (sr, sr_resp) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::click());
                ui.painter().rect_filled(sr, CornerRadius::same(4), Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
                ui.painter().rect_stroke(sr, CornerRadius::same(4), Stroke::new(1.0_f32, p.border_hairline), StrokeKind::Inside);
                if sr_resp.on_hover_text(tip).clicked() {
                    col.bg_color = rgb;
                }
            }
        });
    });
}

fn render_switch_grid(
    ui: &mut Ui,
    p: &MiuixPalette,
    group_title: &str,
    title_col: Color32,
    id_salt: &str,
    add_rows: impl FnOnce(&mut Ui),
) {
    miuix_inset_box(ui, p, Margin::symmetric(10, 5), |ui| {
        ui.label(RichText::new(group_title).font(bold_font(11.0)).color(title_col));
        let col_w = ((ui.available_width() - 16.0) / 3.0).max(96.0);
        egui::Grid::new(id_salt)
            .num_columns(3)
            .min_col_width(col_w)
            .spacing([8.0, 3.0])
            .show(ui, add_rows);
    });
}

fn egui_key_label(key: egui::Key) -> Option<&'static str> {
    use egui::Key::*;
    Some(match key {
        A => "A", B => "B", C => "C", D => "D", E => "E", F => "F", G => "G", H => "H",
        I => "I", J => "J", K => "K", L => "L", M => "M", N => "N", O => "O", P => "P",
        Q => "Q", R => "R", S => "S", T => "T", U => "U", V => "V", W => "W", X => "X",
        Y => "Y", Z => "Z",
        Num0 => "0", Num1 => "1", Num2 => "2", Num3 => "3", Num4 => "4",
        Num5 => "5", Num6 => "6", Num7 => "7", Num8 => "8", Num9 => "9",
        F1 => "F1", F2 => "F2", F3 => "F3", F4 => "F4", F5 => "F5", F6 => "F6",
        F7 => "F7", F8 => "F8", F9 => "F9", F10 => "F10", F11 => "F11", F12 => "F12",
        Insert => "Insert", Delete => "Delete", Home => "Home", End => "End",
        PageUp => "PageUp", PageDown => "PageDown",
        _ => return None,
    })
}
