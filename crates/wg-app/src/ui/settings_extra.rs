use eframe::egui::{self, Margin, RichText, Ui, Vec2};

use super::client::UiCmd;
use super::theme::{bold_font, format_bytes, mono_font, regular_font};
use super::widgets::{
    miuix_badge, miuix_button, miuix_card, miuix_divider, miuix_inset_box, miuix_section_header,
    miuix_switch, ButtonShape, ButtonTone,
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

        ui.add_space(6.0);
        miuix_inset_box(ui, p, Margin::symmetric(10, 7), |ui| {
            ui.label(
                RichText::new("安全说明：WatchGame 不含 Ring0 HWiNFO 驱动，天然不访问 EC / SMBus / SW SMI / Corsair USB，无系统死锁与反作弊风险。")
                    .font(regular_font(11.0))
                    .color(p.status_ok_text),
            );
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
            if miuix_switch(&mut cols[1], p, "sen_instant_pwr_opt", &mut sc.prefer_instant_gpu_power, "GPU 功耗优先显示瞬时值 (NVML 186)").changed() {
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

        ui.add_space(4.0);
        ui.label(
            RichText::new("提示：清空全部历史仅删除已结束的历史会话及采样点，不影响当前进行中的游戏会话。")
                .font(bold_font(10.5))
                .color(p.text_tertiary),
        );
    });
}
