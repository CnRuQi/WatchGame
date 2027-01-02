use eframe::egui::{self, Margin, RichText, Ui, Vec2};

use super::client::UiCmd;
use super::theme::{format_bytes, mono_font, regular_font};
use super::widgets::{
    miuix_badge, miuix_button, miuix_card, miuix_divider, miuix_inset_box, miuix_section_header,
    miuix_slider, miuix_switch, ButtonShape, ButtonTone,
};
use super::UiViewCtx;

pub fn render_driver_optimization_card(ui: &mut Ui, ctx: &mut UiViewCtx<'_>) {
    let p = ctx.palette;
    let mut save_now = false;

    miuix_card(ui, p, Margin::same(14), |ui| {
        ui.horizontal_wrapped(|ui| {
            miuix_section_header(ui, p, "驱动与硬件采集优化", Some("变更保存后免重启实时生效"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if miuix_button(
                    ui,
                    p,
                    "恢复默认",
                    Vec2::new(76.0, 26.0),
                    ButtonTone::Secondary,
                    ButtonShape::Pill,
                    true,
                )
                .clicked()
                {
                    ctx.draft_config.sensors.reset_defaults();
                    save_now = true;
                    (ctx.toast_fn)("已恢复默认采集参数并即时应用".to_string(), false);
                }
                if miuix_button(
                    ui,
                    p,
                    "音频兼容模式",
                    Vec2::new(98.0, 26.0),
                    ButtonTone::Tonal,
                    ButtonShape::Pill,
                    true,
                )
                .clicked()
                {
                    ctx.draft_config.sensors.apply_audio_compat_preset();
                    save_now = true;
                    (ctx.toast_fn)("已启用音频兼容模式（低抖动定时/停用磁盘与 ACPI 轮询）".to_string(), false);
                }
            });
        });

        ui.add_space(8.0);

        let sc = &mut ctx.draft_config.sensors;
        ui.columns(2, |cols| {
            cols[0].spacing_mut().item_spacing.y = 5.0;
            cols[1].spacing_mut().item_spacing.y = 5.0;

            if miuix_switch(&mut cols[0], p, "sen_debug_mode", &mut sc.debug_mode, "调试日志模式（限频输出传感器详情）").changed() {
                save_now = true;
            }
            if miuix_switch(&mut cols[0], p, "sen_pawnio_msr", &mut sc.enable_pawnio_msr, "启用 PawnIO MSR 读取 CPU 温度/功耗").changed() {
                save_now = true;
            }
            if miuix_switch(&mut cols[0], p, "sen_disable_drive", &mut sc.disable_drive_scan, "禁用磁盘温度与扫描（省电/防唤醒）").changed() {
                save_now = true;
            }
            if miuix_switch(&mut cols[0], p, "sen_safe_storage", &mut sc.safe_storage_mode, "安全存储模式（仅标准 OS 查询）").changed() {
                save_now = true;
            }

            if miuix_switch(&mut cols[1], p, "sen_disable_gpu_ext", &mut sc.disable_gpu_ext_sensors, "禁用 GPU 扩展传感器（停用 NVAPI 热点）").changed() {
                if sc.disable_gpu_ext_sensors {
                    sc.gpu_hotspot_nvapi = false;
                }
                save_now = true;
            }
            if miuix_switch(&mut cols[1], p, "sen_instant_pwr_opt", &mut sc.prefer_instant_gpu_power, "GPU 功耗优先显示瞬时值").on_hover_text("优先读取 NVML 瞬时功率（Field 186）；关闭时回退平均功率").changed() {
                save_now = true;
            }
            if miuix_switch(&mut cols[1], p, "sen_disable_acpi", &mut sc.disable_acpi_thermal, "禁用 ACPI Thermal Zone 温度回退").changed() {
                save_now = true;
            }
            if miuix_switch(&mut cols[1], p, "sen_audio_compat", &mut sc.audio_compat_timer_mode, "音频兼容低抖动等待模式（停用高精度定时器）").changed() {
                save_now = true;
            }
        });
    });

    if save_now {
        ctx.client
            .send(UiCmd::SaveConfigQuiet(Box::new(ctx.draft_config.clone())));
    }
}

pub fn render_alerts_and_benchmark_card(
    ui: &mut Ui,
    ctx: &mut UiViewCtx<'_>,
    capturing_bench_hotkey: &mut bool,
) {
    let p = ctx.palette;
    let mut save_now = false;

    if *capturing_bench_hotkey {
        let mut captured: Option<String> = None;
        let mut cancelled = false;
        ui.input(|input| {
            for ev in &input.events {
                if let egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. } = ev {
                    if *key == egui::Key::Escape {
                        cancelled = true;
                        break;
                    }
                    let is_fn = matches!(
                        key,
                        egui::Key::F1 | egui::Key::F2 | egui::Key::F3 | egui::Key::F4
                            | egui::Key::F5 | egui::Key::F6 | egui::Key::F7 | egui::Key::F8
                            | egui::Key::F9 | egui::Key::F10 | egui::Key::F11 | egui::Key::F12
                    );
                    if !(modifiers.ctrl || modifiers.alt || modifiers.shift) && !is_fn {
                        continue;
                    }
                    let key_name = format!("{key:?}").replace("Num", "");
                    let mut parts = Vec::new();
                    if modifiers.ctrl { parts.push("Ctrl".to_string()); }
                    if modifiers.alt { parts.push("Alt".to_string()); }
                    if modifiers.shift { parts.push("Shift".to_string()); }
                    parts.push(key_name);
                    captured = Some(parts.join("+"));
                    break;
                }
            }
        });
        if cancelled {
            *capturing_bench_hotkey = false;
        } else if let Some(combo) = captured {
            ctx.draft_config.benchmark.hotkey_benchmark = combo.clone();
            *capturing_bench_hotkey = false;
            save_now = true;
            (ctx.toast_fn)(format!("已绑定录帧热键: {combo}"), false);
        }
    }

    miuix_card(ui, p, Margin::same(14), |ui| {
        ui.columns(2, |cols| {
            cols[0].spacing_mut().item_spacing.y = 5.0;
            cols[1].spacing_mut().item_spacing.y = 5.0;

            miuix_section_header(&mut cols[0], p, "硬件高温 / 掉帧告警", None);
            let alerts = &mut ctx.draft_config.alerts;
            if miuix_switch(&mut cols[0], p, "al_enabled", &mut alerts.enabled, "启用超温 / 低帧率告警").changed() {
                save_now = true;
            }
            let cpu_t_lbl = format!("{:.0}°C", alerts.cpu_temp_threshold_c);
            miuix_slider(&mut cols[0], p, "CPU 温度告警线", &mut alerts.cpu_temp_threshold_c, 50.0..=110.0, p.status_warn, &cpu_t_lbl);
            let gpu_t_lbl = format!("{:.0}°C", alerts.gpu_temp_threshold_c);
            miuix_slider(&mut cols[0], p, "GPU 温度告警线", &mut alerts.gpu_temp_threshold_c, 50.0..=105.0, p.status_warn, &gpu_t_lbl);
            let fps_lbl = if alerts.low_fps_threshold <= 0.0 {
                "关闭".to_string()
            } else {
                format!("{:.0} FPS", alerts.low_fps_threshold)
            };
            miuix_slider(&mut cols[0], p, "低帧率告警线", &mut alerts.low_fps_threshold, 0.0..=240.0, p.status_danger, &fps_lbl);
            cols[0].horizontal_wrapped(|ui| {
                if miuix_switch(ui, p, "al_tray", &mut alerts.tray_notify, "托盘通知提醒（默认关）").changed() {
                    save_now = true;
                }
                for cd in [30u32, 60, 180, 300] {
                    let lbl = format!("{cd}s");
                    if miuix_button(
                        ui,
                        p,
                        &lbl,
                        Vec2::new(42.0, 20.0),
                        if alerts.cooldown_secs == cd { ButtonTone::Primary } else { ButtonTone::Secondary },
                        ButtonShape::Pill,
                        true,
                    )
                    .clicked()
                    {
                        alerts.cooldown_secs = cd;
                        save_now = true;
                    }
                }
            });

            miuix_section_header(&mut cols[1], p, "Benchmark 基准录帧", None);
            let bench = &mut ctx.draft_config.benchmark;
            cols[1].horizontal(|ui| {
                ui.label(RichText::new("录帧热键").font(regular_font(12.0)).color(p.text_secondary));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if miuix_button(ui, p, "清空", Vec2::new(44.0, 22.0), ButtonTone::Secondary, ButtonShape::Rounded, !bench.hotkey_benchmark.is_empty()).clicked() {
                        bench.hotkey_benchmark.clear();
                        *capturing_bench_hotkey = false;
                        save_now = true;
                    }
                    let txt = if *capturing_bench_hotkey {
                        "请按下组合键…"
                    } else if bench.hotkey_benchmark.is_empty() {
                        "未绑定"
                    } else {
                        bench.hotkey_benchmark.as_str()
                    };
                    if miuix_button(
                        ui,
                        p,
                        txt,
                        Vec2::new(118.0, 22.0),
                        if *capturing_bench_hotkey { ButtonTone::Tonal } else { ButtonTone::Secondary },
                        ButtonShape::Rounded,
                        true,
                    )
                    .clicked()
                    {
                        *capturing_bench_hotkey = !*capturing_bench_hotkey;
                    }
                });
            });
            cols[1].horizontal_wrapped(|ui| {
                ui.label(RichText::new("默认时长").font(regular_font(11.5)).color(p.text_secondary));
                for d in [0u32, 30, 60, 120] {
                    let lbl = if d == 0 { "手动".to_string() } else { format!("{d}s") };
                    if miuix_button(
                        ui,
                        p,
                        &lbl,
                        Vec2::new(48.0, 22.0),
                        if bench.default_duration_secs == d { ButtonTone::Primary } else { ButtonTone::Secondary },
                        ButtonShape::Pill,
                        true,
                    )
                    .clicked()
                    {
                        bench.default_duration_secs = d;
                        save_now = true;
                    }
                }
            });
            let mut dur_f = bench.default_duration_secs as f32;
            let dur_lbl = if bench.default_duration_secs == 0 {
                "手动停止".to_string()
            } else {
                format!("{} s", bench.default_duration_secs)
            };
            if miuix_slider(&mut cols[1], p, "录帧自动时长", &mut dur_f, 0.0..=600.0, p.primary_accent, &dur_lbl).changed() {
                bench.default_duration_secs = (dur_f / 10.0).round() as u32 * 10;
            }
            if miuix_switch(&mut cols[1], p, "bm_autosave", &mut bench.auto_save_history, "录帧结束自动标记基准会话（BENCH）").changed() {
                save_now = true;
            }
        });
    });

    if save_now {
        ctx.client
            .send(UiCmd::SaveConfigQuiet(Box::new(ctx.draft_config.clone())));
    }
}

pub fn render_cache_cleanup_card(
    ui: &mut Ui,
    ctx: &mut UiViewCtx<'_>,
    confirm_clear_all: &mut bool,
) {
    let p = ctx.palette;
    let summary = ctx.state.cache_summary.as_ref();
    let keep_policy = ctx.draft_config.reports.max_retained_sessions;

    miuix_card(ui, p, Margin::same(14), |ui| {
        ui.horizontal_wrapped(|ui| {
            miuix_section_header(ui, p, "存储与缓存清理", Some("不会触碰 config.toml 或当天活跃日志"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if miuix_button(
                    ui,
                    p,
                    "刷新统计",
                    Vec2::new(76.0, 26.0),
                    ButtonTone::Tonal,
                    ButtonShape::Pill,
                    true,
                )
                .clicked()
                {
                    ctx.client.send(UiCmd::RefreshCacheSummary);
                }
            });
        });

        ui.add_space(8.0);
        miuix_inset_box(ui, p, Margin::symmetric(12, 9), |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(16.0, 6.0);
                let (log_s, db_s, wal_s, tmp_s, cnt_s) = if let Some(s) = summary {
                    (
                        format_bytes(s.log_bytes),
                        format_bytes(s.db_bytes),
                        format_bytes(s.wal_bytes),
                        format_bytes(s.temp_bytes),
                        format!("{} 条", s.session_count),
                    )
                } else {
                    ("--".into(), "--".into(), "--".into(), "--".into(), "--".into())
                };
                for (k, v) in [
                    ("历史日志", log_s),
                    ("主数据库", db_s),
                    ("WAL/SHM", wal_s),
                    ("更新临时包", tmp_s),
                    ("历史会话数", cnt_s),
                ] {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(RichText::new(k).font(regular_font(10.5)).color(p.text_tertiary));
                        ui.label(RichText::new(v).font(mono_font(12.0)).strong().color(p.text_primary));
                    });
                }
            });
        });

        if let Some(ref msg) = ctx.state.last_cleanup_msg {
            ui.add_space(6.0);
            miuix_badge(ui, msg, p.status_ok_text, p.status_ok_soft);
        }

        ui.add_space(8.0);
        miuix_divider(ui, p, 0.0);
        ui.add_space(8.0);

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
            if miuix_button(
                ui,
                p,
                "清理日志与临时缓存",
                Vec2::new(132.0, 28.0),
                ButtonTone::Secondary,
                ButtonShape::Pill,
                true,
            )
            .clicked()
            {
                ctx.client.send(UiCmd::CleanupCache {
                    clear_logs: true,
                    vacuum_db: false,
                    clear_history: false,
                    prune_keep_latest: None,
                });
            }
            if miuix_button(
                ui,
                p,
                "压缩优化数据库 (VACUUM)",
                Vec2::new(164.0, 28.0),
                ButtonTone::Tonal,
                ButtonShape::Pill,
                true,
            )
            .clicked()
            {
                ctx.client.send(UiCmd::CleanupCache {
                    clear_logs: false,
                    vacuum_db: true,
                    clear_history: false,
                    prune_keep_latest: None,
                });
            }
            let prune_label = if keep_policy > 0 {
                format!("按策略裁剪 (保留 {keep_policy} 条)")
            } else {
                "裁剪旧会话 (需先设保留数)".to_string()
            };
            if miuix_button(
                ui,
                p,
                &prune_label,
                Vec2::new(172.0, 28.0),
                ButtonTone::Secondary,
                ButtonShape::Pill,
                keep_policy > 0,
            )
            .clicked()
            {
                ctx.client.send(UiCmd::CleanupCache {
                    clear_logs: false,
                    vacuum_db: true,
                    clear_history: false,
                    prune_keep_latest: Some(keep_policy),
                });
            }

            if *confirm_clear_all {
                if miuix_button(
                    ui,
                    p,
                    "确认清空历史",
                    Vec2::new(98.0, 28.0),
                    ButtonTone::DangerSolid,
                    ButtonShape::Pill,
                    true,
                )
                .clicked()
                {
                    ctx.client.send(UiCmd::CleanupCache {
                        clear_logs: false,
                        vacuum_db: true,
                        clear_history: true,
                        prune_keep_latest: None,
                    });
                    *confirm_clear_all = false;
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
                    *confirm_clear_all = false;
                }
            } else if miuix_button(
                ui,
                p,
                "清空全部历史",
                Vec2::new(98.0, 28.0),
                ButtonTone::Danger,
                ButtonShape::Pill,
                true,
            )
            .clicked()
            {
                *confirm_clear_all = true;
            }
        });

    });
}
