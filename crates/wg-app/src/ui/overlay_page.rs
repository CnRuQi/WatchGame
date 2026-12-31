use eframe::egui::{
    self, Align2, Color32, CornerRadius, Margin, Pos2, Rect, RichText, Sense, Stroke, StrokeKind,
    Ui, Vec2,
};
use wg_core::config::{AnchorPosition, OverlayConfig, OverlayPreset, TextEdgeStyle};
use wg_overlay::{
    build_scene, compute_overlay_origin, font_role_px, resolve_text_edge, Backdrop, FontRole,
    OverlayRenderer, OverlayScene, RectI, RgbaColor, TextAlign, MAX_FONT_SIZE_DELTA,
    MIN_FONT_SIZE_DELTA,
};

use super::client::UiCmd;
use super::theme::{
    bold_font, mono_font, regular_font, MiuixPalette, RADIUS_CONTROL, RADIUS_INNER,
    STUDIO_CARD_MIN_H, STUDIO_PREVIEW_H,
};
use super::widgets::{
    miuix_anchor_dot, miuix_button, miuix_card, miuix_card_min_height, miuix_divider,
    miuix_inset_box, miuix_section_header, miuix_segmented, miuix_slider, miuix_switch,
    ButtonShape, ButtonTone,
};
use super::UiViewCtx;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreviewBackdrop {
    DarkGame,
    LightSnow,
    HighContrastNeon,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HotkeySlot {
    Toggle,
    Lock,
    ResetLows,
    CyclePreset,
}

#[derive(Default)]
struct PreviewCache {
    renderer: Option<OverlayRenderer>,
    init_failed: bool,
    texture: Option<egui::TextureHandle>,
    last_key: Option<(OverlayConfig, bool, u32, i64)>,
    last_scene_px: (u32, u32),
}

impl std::fmt::Debug for PreviewCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreviewCache")
            .field("has_renderer", &self.renderer.is_some())
            .field("init_failed", &self.init_failed)
            .field("last_scene_px", &self.last_scene_px)
            .finish()
    }
}

impl PreviewCache {
    fn release(&mut self) {
        self.renderer = None;
        self.texture = None;
        self.last_key = None;
        self.last_scene_px = (0, 0);
    }

    fn ensure_rendered(
        &mut self,
        egui_ctx: &egui::Context,
        ov: &OverlayConfig,
        snapshot: &wg_core::model::MetricsSnapshot,
        using_mock: bool,
        dpi_scale: f32,
    ) -> bool {
        if !self.init_failed && self.renderer.is_none() {
            match OverlayRenderer::new() {
                Ok(r) => self.renderer = Some(r),
                Err(_) => self.init_failed = true,
            }
        }
        let Some(renderer) = self.renderer.as_mut() else { return false; };
        let key = (
            ov.clone(),
            using_mock,
            (dpi_scale * 100.0).round() as u32,
            if using_mock { 0 } else { snapshot.timestamp_unix_ms },
        );
        if self.texture.is_none() || self.last_key.as_ref() != Some(&key) {
            let res = renderer
                .build_measured_scene(ov, snapshot, dpi_scale)
                .and_then(|s| renderer.render_scene_rgba(&s, Backdrop::Transparent));
            match res {
                Ok((rgba, w, h)) => {
                    let img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                    match &mut self.texture {
                        Some(tex) => tex.set(img, egui::TextureOptions::LINEAR),
                        None => self.texture = Some(egui_ctx.load_texture("wg_overlay_preview_d2d", img, egui::TextureOptions::LINEAR)),
                    }
                    self.last_scene_px = (w, h);
                }
                Err(_) => self.texture = None,
            }
            self.last_key = Some(key);
        }
        self.texture.is_some()
    }
}

#[derive(Debug)]
pub struct OverlayPage {
    backdrop: PreviewBackdrop,
    prefer_mock_data: bool,
    capturing_hotkey: Option<HotkeySlot>,
    preview: PreviewCache,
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
        }
    }

    pub fn release_preview_resources(&mut self) {
        self.preview.release();
    }

    pub fn is_capturing_hotkey(&self) -> bool {
        self.capturing_hotkey.is_some()
    }

    pub fn render(&mut self, ui: &mut Ui, ctx: &mut UiViewCtx<'_>) {
        let p = ctx.palette;
        self.handle_hotkey_capture(ui, ctx);

        let mut save_requested = false;
        let mut preview_toggle: Option<bool> = None;
        let mut visible_toggle: Option<bool> = None;

        // Compact single-row top controls bar.
        miuix_card(ui, p, Margin::symmetric(14, 10), |ui| {
            let ov = &mut ctx.draft_config.overlay;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(16.0, 6.0);
                if miuix_switch(ui, p, "ov_enabled", &mut ov.enabled, "启用浮窗").changed() {
                    visible_toggle = Some(ov.enabled);
                }
                miuix_switch(ui, p, "ov_locked", &mut ov.locked, "锁定位置");
                miuix_switch(ui, p, "ov_exclude_cap", &mut ov.exclude_from_capture, "防录屏");

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if miuix_button(
                        ui,
                        p,
                        "应用并保存",
                        Vec2::new(98.0, 28.0),
                        ButtonTone::Primary,
                        ButtonShape::Pill,
                        true,
                    )
                    .clicked()
                    {
                        save_requested = true;
                    }
                    if miuix_button(
                        ui,
                        p,
                        if ov.preview_mode { "停止桌面预览" } else { "桌面预览" },
                        Vec2::new(98.0, 28.0),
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
        });

        if let Some(on) = visible_toggle {
            ctx.client.send(UiCmd::SetOverlayVisible(on));
        }
        if let Some(on) = preview_toggle {
            ctx.client.send(UiCmd::SetOverlayPreview(on));
        }

        ui.add_space(10.0);

        // Pinned 176px WYSIWYG live preview stage reusing `wg_overlay::build_scene`.
        self.render_preview_stage(ui, ctx);

        ui.add_space(10.0);

        let avail = ui.available_width();
        let mut capture_req = self.capturing_hotkey;
        let fonts = &ctx.state.available_fonts;
        let monitors = &ctx.state.connected_monitors;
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
            render_layout_card(
                ui,
                p,
                &mut ctx.draft_config.overlay,
                &mut capture_req,
                fonts,
                monitors,
            );
            ui.add_space(10.0);
            render_items_card(ui, p, &mut ctx.draft_config.overlay);
        }
        self.capturing_hotkey = capture_req;

        if save_requested {
            ctx.client
                .send(UiCmd::SaveConfig(Box::new(ctx.draft_config.clone())));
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
                        egui::Key::F1
                            | egui::Key::F2
                            | egui::Key::F3
                            | egui::Key::F4
                            | egui::Key::F5
                            | egui::Key::F6
                            | egui::Key::F7
                            | egui::Key::F8
                            | egui::Key::F9
                            | egui::Key::F10
                            | egui::Key::F11
                            | egui::Key::F12
                    );
                    let has_mod = modifiers.ctrl || modifiers.alt || modifiers.shift;
                    if !has_mod && !is_fn_key {
                        missing_mod = true;
                        continue;
                    }
                    if let Some(key_name) = egui_key_label(*key) {
                        let mut parts = Vec::with_capacity(4);
                        if modifiers.ctrl {
                            parts.push("Ctrl");
                        }
                        if modifiers.alt {
                            parts.push("Alt");
                        }
                        if modifiers.shift {
                            parts.push("Shift");
                        }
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
            let conflict = match slot {
                HotkeySlot::Toggle => {
                    combo.eq_ignore_ascii_case(&ov.hotkey_toggle_lock)
                        || combo.eq_ignore_ascii_case(&ov.hotkey_reset_lows)
                        || combo.eq_ignore_ascii_case(&ov.hotkey_cycle_preset)
                }
                HotkeySlot::Lock => {
                    combo.eq_ignore_ascii_case(&ov.hotkey_toggle)
                        || combo.eq_ignore_ascii_case(&ov.hotkey_reset_lows)
                        || combo.eq_ignore_ascii_case(&ov.hotkey_cycle_preset)
                }
                HotkeySlot::ResetLows => {
                    combo.eq_ignore_ascii_case(&ov.hotkey_toggle)
                        || combo.eq_ignore_ascii_case(&ov.hotkey_toggle_lock)
                        || combo.eq_ignore_ascii_case(&ov.hotkey_cycle_preset)
                }
                HotkeySlot::CyclePreset => {
                    combo.eq_ignore_ascii_case(&ov.hotkey_toggle)
                        || combo.eq_ignore_ascii_case(&ov.hotkey_toggle_lock)
                        || combo.eq_ignore_ascii_case(&ov.hotkey_reset_lows)
                }
            };
            if conflict {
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

    fn render_preview_stage(&mut self, ui: &mut Ui, ctx: &UiViewCtx<'_>) {
        let p = ctx.palette;
        miuix_card(ui, p, Margin::symmetric(14, 10), |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);
                miuix_section_header(ui, p, "实时预览舞台", Some("Direct2D 离屏实渲 1:1 像素级预览"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let data_opts = [("模拟 120 FPS", true), ("真实数据", false)];
                    miuix_segmented(ui, p, "ov_data_src", &data_opts, &mut self.prefer_mock_data);
                    let bg_opts = [
                        ("深色夜景", PreviewBackdrop::DarkGame),
                        ("浅色雪地", PreviewBackdrop::LightSnow),
                        ("高饱和霓虹", PreviewBackdrop::HighContrastNeon),
                    ];
                    miuix_segmented(ui, p, "ov_bg_seg", &bg_opts, &mut self.backdrop);
                });
            });
            ui.add_space(6.0);

            let stage_w = ui.available_width().max(240.0);
            let (stage_rect, _) =
                ui.allocate_exact_size(Vec2::new(stage_w, STUDIO_PREVIEW_H), Sense::hover());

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
            let d2d_ready = self.preview.ensure_rendered(
                ui.ctx(),
                &ctx.draft_config.overlay,
                snapshot_ref,
                using_mock,
                dpi_scale,
            );

            let painter = ui.painter_at(stage_rect);
            draw_preview_backdrop(&painter, stage_rect, self.backdrop);

            let vp_scale_x = stage_rect.width() / 1920.0;
            let vp_scale_y = stage_rect.height() / 1080.0;
            let ox = (ctx.draft_config.overlay.offset_x.clamp(0.0, 600.0) * vp_scale_x).round() as i32;
            let oy = (ctx.draft_config.overlay.offset_y.clamp(0.0, 600.0) * vp_scale_y).round() as i32;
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
                        .min((stage_rect.height() - 18.0) / lh)
                        .clamp(0.25, 1.0);
                    let draw_w = (lw * fit_ratio).round() as i32;
                    let draw_h = (lh * fit_ratio).round() as i32;
                    let (origin_x, origin_y) = compute_overlay_origin(
                        bounds,
                        (draw_w, draw_h),
                        ctx.draft_config.overlay.anchor,
                        ox,
                        oy,
                    );
                    let img_rect = Rect::from_min_size(
                        Pos2::new(origin_x as f32, origin_y as f32),
                        Vec2::new(draw_w as f32, draw_h as f32),
                    );
                    painter.image(
                        tex.id(),
                        img_rect,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                    (lw.round() as u32, lh.round() as u32, "Direct2D")
                } else {
                    (0, 0, "回退渲染")
                }
            } else {
                let scene = build_scene(&ctx.draft_config.overlay, snapshot_ref);
                let fit_ratio = ((stage_rect.width() - 24.0) / scene.width.max(1) as f32)
                    .min((stage_rect.height() - 18.0) / scene.height.max(1) as f32)
                    .clamp(0.25, 1.0);
                let draw_w = (scene.width as f32 * fit_ratio).round() as i32;
                let draw_h = (scene.height as f32 * fit_ratio).round() as i32;
                let (origin_x, origin_y) = compute_overlay_origin(
                    bounds,
                    (draw_w, draw_h),
                    ctx.draft_config.overlay.anchor,
                    ox,
                    oy,
                );
                draw_overlay_scene_egui(
                    &painter,
                    Pos2::new(origin_x as f32, origin_y as f32),
                    fit_ratio,
                    &scene,
                );
                (scene.width, scene.height, "回退渲染")
            };

            // Subtle viewport resolution caption.
            let hint_col = match self.backdrop {
                PreviewBackdrop::LightSnow => Color32::from_rgba_unmultiplied(15, 23, 42, 130),
                _ => Color32::from_rgba_unmultiplied(248, 250, 252, 125),
            };
            painter.text(
                Pos2::new(stage_rect.right() - 10.0, stage_rect.bottom() - 6.0),
                Align2::RIGHT_BOTTOM,
                format!("1920 × 1080 模拟视口 · {logical_w} × {logical_h} px · {mode_tag}"),
                mono_font(9.5),
                hint_col,
            );
        });
    }
}

fn render_layout_card(
    ui: &mut Ui,
    p: &MiuixPalette,
    ov: &mut OverlayConfig,
    capturing: &mut Option<HotkeySlot>,
    available_fonts: &[String],
    connected_monitors: &[String],
) {
    miuix_card_min_height(ui, p, Margin::same(14), STUDIO_CARD_MIN_H, |ui| {
        ui.spacing_mut().item_spacing.y = 5.0;
        miuix_section_header(ui, p, "预设与定位", None);

        let preset_opts = [
            ("紧凑横条", OverlayPreset::CompactBar),
            ("极简帧率", OverlayPreset::MinimalFps),
            ("详细卡片", OverlayPreset::DetailedCard),
            ("全核诊断", OverlayPreset::FullMonitor),
        ];
        miuix_segmented(ui, p, "hud_preset_seg", &preset_opts, &mut ov.preset);

        ui.horizontal(|ui| {
            ui.label(RichText::new("目标显示器").font(regular_font(11.5)).color(p.text_secondary));
            let cur_mon = ov.monitor_name.as_deref().filter(|s| !s.is_empty()).unwrap_or("自动跟随游戏屏");
            egui::ComboBox::from_id_salt("hud_monitor_combo").selected_text(cur_mon).width(168.0).show_ui(ui, |ui| {
                if ui.selectable_label(ov.monitor_name.as_deref().is_none_or(str::is_empty), "自动跟随游戏屏").clicked() {
                    ov.monitor_name = None;
                }
                for m in connected_monitors {
                    let sel = ov.monitor_name.as_deref() == Some(m.as_str());
                    if ui.selectable_label(sel, m).clicked() {
                        ov.monitor_name = Some(m.clone());
                    }
                }
            });
        });

        ui.add_space(2.0);
        ui.label(
            RichText::new("9 宫格锚点定位")
                .font(regular_font(11.5))
                .color(p.text_secondary),
        );
        let anchors = [
            [AnchorPosition::TopLeft, AnchorPosition::TopCenter, AnchorPosition::TopRight],
            [AnchorPosition::MiddleLeft, AnchorPosition::MiddleCenter, AnchorPosition::MiddleRight],
            [AnchorPosition::BottomLeft, AnchorPosition::BottomCenter, AnchorPosition::BottomRight],
        ];
        miuix_inset_box(ui, p, Margin::same(8), |ui| {
            egui::Grid::new("anchor_grid").spacing([8.0, 6.0]).show(ui, |ui| {
                for (r, row_anchors) in anchors.iter().enumerate() {
                    for (c, &anchor) in row_anchors.iter().enumerate() {
                        let sel = ov.anchor == anchor;
                        let (rect, resp) =
                            ui.allocate_exact_size(Vec2::new(56.0, 28.0), Sense::click());
                        let bg = if sel {
                            p.primary_fill
                        } else if resp.hovered() {
                            p.bg_hover
                        } else {
                            p.bg_surface
                        };
                        let painter = ui.painter();
                        painter.rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), bg);
                        painter.rect_stroke(
                            rect,
                            CornerRadius::same(RADIUS_CONTROL),
                            Stroke::new(
                                1.0_f32,
                                if sel { p.primary_fill } else { p.border_hairline },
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
        miuix_slider(
            ui, p, "字号微调", &mut ov.font_size_delta,
            MIN_FONT_SIZE_DELTA..=MAX_FONT_SIZE_DELTA, p.primary_accent, &fsize_str,
        );

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);
            miuix_switch(ui, p, "ov_bg_blur", &mut ov.bg_blur, "毛玻璃质感底板");
            ui.label(RichText::new("字体").font(regular_font(11.5)).color(p.text_secondary));
            let cur_font = if ov.font_family.trim().is_empty() { "默认字体" } else { ov.font_family.trim() };
            egui::ComboBox::from_id_salt("hud_font_combo").selected_text(cur_font).width(142.0).show_ui(ui, |ui| {
                if ui.selectable_label(ov.font_family.trim().is_empty(), "默认字体").clicked() {
                    ov.font_family.clear();
                }
                for f in available_fonts {
                    if ui.selectable_label(ov.font_family == *f, f).clicked() {
                        ov.font_family = f.clone();
                    }
                }
            });
        });

        ui.horizontal(|ui| {
            ui.label(
                RichText::new("文字边缘")
                    .font(regular_font(11.5))
                    .color(p.text_secondary),
            );
            let edge_opts = [
                ("智能", TextEdgeStyle::Auto),
                ("阴影", TextEdgeStyle::Shadow),
                ("4向描边", TextEdgeStyle::Outline4),
                ("8向描边", TextEdgeStyle::Outline8),
            ];
            miuix_segmented(ui, p, "hud_edge_seg", &edge_opts, &mut ov.text_edge);
        });

        ui.add_space(2.0);
        miuix_divider(ui, p, 0.0);
        miuix_section_header(ui, p, "全局热键", Some("点击录制，Esc 取消，清空则禁用"));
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
        ui.label(
            RichText::new(label)
                .font(regular_font(12.0))
                .color(p.text_secondary),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if miuix_button(ui, p, "清空", Vec2::new(44.0, 24.0), ButtonTone::Secondary, ButtonShape::Rounded, !current.is_empty()).clicked() {
                current.clear();
                if active {
                    *capturing = None;
                }
            }
            let txt = if active { "请按下组合键…" } else if current.is_empty() { "已禁用" } else { current.as_str() };
            let btn = egui::Button::new(
                RichText::new(txt)
                    .font(mono_font(11.0))
                    .color(if active { p.primary_text } else if current.is_empty() { p.text_tertiary } else { p.text_primary }),
            )
            .fill(if active { p.primary_soft } else { p.bg_inset })
            .stroke(Stroke::new(
                1.0_f32,
                if active { p.primary_accent } else { p.border_hairline },
            ))
            .corner_radius(CornerRadius::same(RADIUS_CONTROL))
            .min_size(Vec2::new(124.0, 24.0));
            if ui.add(btn).clicked() {
                *capturing = if active { None } else { Some(slot) };
            }
        });
    });
}

fn render_items_card(ui: &mut Ui, p: &MiuixPalette, ov: &mut OverlayConfig) {
    miuix_card_min_height(ui, p, Margin::same(14), STUDIO_CARD_MIN_H, |ui| {
        ui.spacing_mut().item_spacing.y = 5.0;
        miuix_section_header(ui, p, "监控项开关", Some("4 组精简布局"));
        let items = &mut ov.items;

        miuix_inset_box(ui, p, Margin::symmetric(10, 6), |ui| {
            ui.label(RichText::new("帧率").font(bold_font(11.0)).color(p.primary_text));
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(14.0, 3.0);
                miuix_switch(ui, p, "it_fps", &mut items.fps, "FPS");
                miuix_switch(ui, p, "it_1l", &mut items.fps_1_low, "1% Low");
                miuix_switch(ui, p, "it_01l", &mut items.fps_01_low, "0.1% Low");
                miuix_switch(ui, p, "it_ft", &mut items.frame_time, "帧时间");
                miuix_switch(ui, p, "it_ftg", &mut items.frame_time_graph, "FT 曲线");
            });
        });

        miuix_inset_box(ui, p, Margin::symmetric(10, 6), |ui| {
            ui.label(RichText::new("处理器").font(bold_font(11.0)).color(p.p_core_text));
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(14.0, 3.0);
                miuix_switch(ui, p, "it_cpu", &mut items.cpu_usage, "占用");
                miuix_switch(ui, p, "it_ctmp", &mut items.cpu_temp, "温度");
                miuix_switch(ui, p, "it_cclk", &mut items.cpu_clock, "频率");
                miuix_switch(ui, p, "it_cpwr", &mut items.cpu_power, "功耗");
                miuix_switch(ui, p, "it_pe", &mut items.cpu_pe_cores, "P/E 核");
            });
        });

        miuix_inset_box(ui, p, Margin::symmetric(10, 6), |ui| {
            ui.label(RichText::new("显卡").font(bold_font(11.0)).color(p.status_ok_text));
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(14.0, 3.0);
                miuix_switch(ui, p, "it_gpu", &mut items.gpu_usage, "占用");
                miuix_switch(ui, p, "it_gtmp", &mut items.gpu_temp, "温度");
                miuix_switch(ui, p, "it_gclk", &mut items.gpu_clock, "频率");
                miuix_switch(ui, p, "it_gpwr", &mut items.gpu_power, "功耗");
                miuix_switch(ui, p, "it_gfan", &mut items.gpu_fan, "风扇");
                miuix_switch(ui, p, "it_vram", &mut items.vram, "显存");
            });
        });

        miuix_inset_box(ui, p, Margin::symmetric(10, 6), |ui| {
            ui.label(RichText::new("系统").font(bold_font(11.0)).color(p.text_secondary));
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(14.0, 3.0);
                miuix_switch(ui, p, "it_ram", &mut items.ram, "内存");
                miuix_switch(ui, p, "it_net", &mut items.network, "网络");
                miuix_switch(ui, p, "it_disk", &mut items.disk_temp, "盘温");
                miuix_switch(ui, p, "it_time", &mut items.session_time, "时长");
                miuix_switch(ui, p, "it_mhz", &mut items.mouse_hz, "鼠标 Hz");
                miuix_switch(ui, p, "it_wthr", &mut items.weather, "天气");
            });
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
            ui.spacing_mut().item_spacing = Vec2::new(10.0, 4.0);
            ui.label(RichText::new("正常").font(regular_font(11.5)).color(p.text_secondary));
            ui.color_edit_button_srgba_unmultiplied(&mut col.color_good);
            ui.label(RichText::new("警告").font(regular_font(11.5)).color(p.text_secondary));
            ui.color_edit_button_srgba_unmultiplied(&mut col.color_warn);
            ui.label(RichText::new("危险").font(regular_font(11.5)).color(p.text_secondary));
            ui.color_edit_button_srgba_unmultiplied(&mut col.color_crit);
            ui.label(RichText::new("背景").font(regular_font(11.5)).color(p.text_secondary));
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

fn rgba_to_color32(c: RgbaColor) -> Color32 {
    let ch = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgba_unmultiplied(ch(c.r), ch(c.g), ch(c.b), ch(c.a))
}

fn draw_preview_backdrop(painter: &egui::Painter, rect: Rect, backdrop: PreviewBackdrop) {
    let r = CornerRadius::same(RADIUS_INNER);
    let base = match backdrop {
        PreviewBackdrop::DarkGame => Color32::from_rgb(0x0E, 0x15, 0x22),
        PreviewBackdrop::LightSnow => Color32::from_rgb(0xE2, 0xEA, 0xF4),
        PreviewBackdrop::HighContrastNeon => Color32::from_rgb(0x1E, 0x10, 0x38),
    };
    painter.rect_filled(rect, r, base);
    match backdrop {
        PreviewBackdrop::DarkGame => {
            painter.circle_filled(Pos2::new(rect.left() + rect.width() * 0.22, rect.top() + rect.height() * 0.35), 90.0, Color32::from_rgba_unmultiplied(37, 99, 235, 34));
            painter.circle_filled(Pos2::new(rect.left() + rect.width() * 0.78, rect.top() + rect.height() * 0.7), 110.0, Color32::from_rgba_unmultiplied(52, 211, 153, 24));
        }
        PreviewBackdrop::LightSnow => {
            painter.circle_filled(Pos2::new(rect.left() + rect.width() * 0.25, rect.top() + rect.height() * 0.25), 110.0, Color32::from_rgba_unmultiplied(255, 255, 255, 190));
            painter.rect_filled(Rect::from_min_max(Pos2::new(rect.left(), rect.center().y), rect.max), CornerRadius::same(RADIUS_INNER), Color32::from_rgba_unmultiplied(244, 247, 251, 180));
        }
        PreviewBackdrop::HighContrastNeon => {
            let w3 = rect.width() / 3.0;
            painter.rect_filled(Rect::from_min_max(rect.min, Pos2::new(rect.left() + w3, rect.bottom())), CornerRadius::ZERO, Color32::from_rgba_unmultiplied(236, 72, 153, 95));
            painter.rect_filled(Rect::from_min_max(Pos2::new(rect.left() + w3, rect.top()), Pos2::new(rect.left() + w3 * 2.0, rect.bottom())), CornerRadius::ZERO, Color32::from_rgba_unmultiplied(14, 165, 233, 95));
            painter.rect_filled(Rect::from_min_max(Pos2::new(rect.left() + w3 * 2.0, rect.top()), rect.max), CornerRadius::ZERO, Color32::from_rgba_unmultiplied(251, 146, 60, 105));
        }
    }
    painter.rect_stroke(rect, r, Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 35)), StrokeKind::Inside);
}

/// Fallback egui painter for `wg_overlay::OverlayScene` when offscreen Direct2D is unavailable.
fn draw_overlay_scene_egui(painter: &egui::Painter, origin: Pos2, ratio: f32, scene: &OverlayScene) {
    let map_rect = |rx: f32, ry: f32, rw: f32, rh: f32| {
        Rect::from_min_size(Pos2::new(origin.x + rx * ratio, origin.y + ry * ratio), Vec2::new(rw * ratio, rh * ratio))
    };
    let plate = map_rect(0.0, 0.0, scene.width as f32, scene.height as f32);
    let r = CornerRadius::same((scene.corner_radius * ratio).round().clamp(0.0, 20.0) as u8);
    if scene.bg_color.a > 0.005 {
        painter.rect_filled(plate, r, rgba_to_color32(scene.bg_color));
        if scene.bg_blur {
            let hi = Rect::from_min_max(plate.min + Vec2::splat(1.0), plate.max - Vec2::splat(1.0));
            painter.rect_stroke(hi, r, Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 34)), StrokeKind::Inside);
        }
    }
    if scene.border_color.a > 0.005 {
        painter.rect_stroke(plate, r, Stroke::new(1.0_f32, rgba_to_color32(scene.border_color)), StrokeKind::Inside);
    }
    if let Some((br, col)) = scene.accent_bar {
        painter.rect_filled(map_rect(br.x, br.y, br.w, br.h), CornerRadius::same(2), rgba_to_color32(col));
    }
    for d in &scene.dividers {
        painter.line_segment([Pos2::new(origin.x + d.x1 * ratio, origin.y + d.y1 * ratio), Pos2::new(origin.x + d.x2 * ratio, origin.y + d.y2 * ratio)], Stroke::new(1.0_f32, rgba_to_color32(d.color)));
    }
    for b in &scene.bars {
        let br = map_rect(b.rect.x, b.rect.y, b.rect.w, b.rect.h);
        let rad = CornerRadius::same((b.radius * ratio).round().clamp(0.0, 12.0) as u8);
        painter.rect_filled(br, rad, rgba_to_color32(b.track));
        let fw = br.width() * b.ratio.clamp(0.0, 1.0);
        if fw > 0.5 {
            painter.rect_filled(Rect::from_min_size(br.min, Vec2::new(fw, br.height())), rad, rgba_to_color32(b.fill));
        }
    }
    for g in &scene.bar_grids {
        if g.items.is_empty() { continue; }
        let gr = map_rect(g.rect.x, g.rect.y, g.rect.w, g.rect.h);
        let (n, gap) = (g.items.len(), g.gap * ratio);
        let slot_w = (gr.width() - gap * (n.saturating_sub(1) as f32)) / n as f32;
        let rad = CornerRadius::same((g.radius * ratio).round().clamp(0.0, 6.0) as u8);
        for (i, item) in g.items.iter().enumerate() {
            let slot = Rect::from_min_size(Pos2::new(gr.left() + i as f32 * (slot_w + gap), gr.top()), Vec2::new(slot_w.max(1.0), gr.height()));
            painter.rect_filled(slot, rad, rgba_to_color32(g.track_color));
            let frac = (item.usage_pct / 100.0).clamp(0.0, 1.0);
            let fh = (slot.height() * frac).max(if frac > 0.01 { 1.5 } else { 0.0 });
            if fh > 0.5 {
                let col = if item.is_p_core { g.p_color } else { g.e_color };
                painter.rect_filled(Rect::from_min_max(Pos2::new(slot.left(), slot.bottom() - fh), slot.max), rad, rgba_to_color32(col));
            }
        }
    }
    if let Some(ref gr) = scene.graph {
        let r_box = map_rect(gr.rect.x, gr.rect.y, gr.rect.w, gr.rect.h);
        painter.rect_filled(r_box, CornerRadius::same(3), rgba_to_color32(gr.bg_color));
        let cap = gr.cap_ms.max(1.0);
        if gr.samples_ms.len() >= 2 {
            let n = gr.samples_ms.len();
            let pts: Vec<(Pos2, f32)> = gr.samples_ms.iter().enumerate().map(|(i, &ms)| {
                (Pos2::new(r_box.left() + (i as f32 / (n - 1) as f32) * r_box.width(), r_box.bottom() - (ms / cap).clamp(0.0, 1.0) * r_box.height()), ms)
            }).collect();
            for pair in pts.windows(2) {
                let col = if gr.spike_threshold_ms.is_some_and(|th| pair[0].1 >= th || pair[1].1 >= th) { gr.spike_color } else { gr.line_color };
                painter.line_segment([pair[0].0, pair[1].0], Stroke::new(1.25_f32, rgba_to_color32(col)));
            }
        }
    }
    let gap = (3.0 * ratio).max(2.0);
    let mut prev_right_by_row: Vec<(f32, f32)> = Vec::new();
    let shadow_col = Color32::from_rgba_unmultiplied(0, 0, 0, 220);
    let t = (scene.scale * ratio).clamp(0.8, 2.0);
    for lbl in &scene.labels {
        let lr = map_rect(lbl.rect.x, lbl.rect.y, lbl.rect.w, lbl.rect.h);
        let (mut x, align) = match lbl.align {
            TextAlign::Left => (lr.left(), Align2::LEFT_CENTER),
            TextAlign::Center => (lr.center().x, Align2::CENTER_CENTER),
            TextAlign::Right => (lr.right(), Align2::RIGHT_CENTER),
        };
        let px = (font_role_px(lbl.font, scene.scale, scene.font_size_delta) * ratio).max(7.5);
        let font = match lbl.font {
            FontRole::HeroValue | FontRole::Value | FontRole::Unit | FontRole::Small => mono_font(px),
            FontRole::Title | FontRole::Tag => bold_font(px),
            FontRole::Label => regular_font(px),
        };
        let w = painter.layout_no_wrap(lbl.text.clone(), font.clone(), Color32::WHITE).size().x;
        let cy = lr.center().y;
        if align == Align2::LEFT_CENTER {
            if let Some((_, prev_r)) = prev_right_by_row.iter_mut().find(|(ry, _)| (*ry - cy).abs() <= 4.0 * ratio.max(1.0)) {
                x = x.max(*prev_r + gap);
                *prev_r = x + w;
            } else {
                prev_right_by_row.push((cy, x + w));
            }
        }
        let pos = Pos2::new(x, cy);
        let edge = lbl.edge_override.unwrap_or_else(|| resolve_text_edge(scene.text_edge, scene.bg_color.a, OverlayPreset::CompactBar));
        if matches!(edge, TextEdgeStyle::Outline4 | TextEdgeStyle::Outline8) {
            for (dx, dy) in [(-t, 0.0), (t, 0.0), (0.0, -t), (0.0, t)] {
                painter.text(pos + Vec2::new(dx, dy), align, &lbl.text, font.clone(), shadow_col);
            }
        } else {
            painter.text(pos + Vec2::new(t, t), align, &lbl.text, font.clone(), shadow_col);
        }
        painter.text(pos, align, &lbl.text, font, rgba_to_color32(lbl.color));
    }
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
