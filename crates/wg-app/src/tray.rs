use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use wg_core::config::{OverlayConfig, OverlayPreset};

const ICON_32_RGBA: &[u8] = include_bytes!("../../../assets/icon_32.rgba");
const ICON_64_RGBA: &[u8] = include_bytes!("../../../assets/icon_64.rgba");

pub fn load_window_icon_rgba() -> (Vec<u8>, u32, u32) {
    (ICON_64_RGBA.to_vec(), 64, 64)
}

pub fn load_tray_icon_rgba() -> (Vec<u8>, u32, u32) {
    (ICON_32_RGBA.to_vec(), 32, 32)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ShowUi,
    OpenOverlaySettings,
    ToggleOverlayVisible,
    ToggleOverlayLock,
    SetPreset(OverlayPreset),
    ToggleBenchmark,
    ToggleAutostart,
    ElevateRestart,
    Quit,
}

const PRESET_MENU_ITEMS: [(OverlayPreset, &str); 4] = [
    (OverlayPreset::CompactBar, "紧凑横条"),
    (OverlayPreset::MinimalFps, "极简帧率"),
    (OverlayPreset::DetailedCard, "详细卡片"),
    (OverlayPreset::FullMonitor, "全核诊断"),
];

pub struct TrayController {
    tray_icon: TrayIcon,
    visible_item: CheckMenuItem,
    lock_item: CheckMenuItem,
    preset_items: [(OverlayPreset, CheckMenuItem); 4],
    benchmark_item: MenuItem,
    autostart_item: CheckMenuItem,
    last_state: AtomicI32,
    last_benchmark_active: AtomicI32,
    last_tooltip: Mutex<String>,
}

impl TrayController {
    pub fn new(
        overlay_cfg: &OverlayConfig,
        autostart_enabled: bool,
        is_elevated: bool,
        on_action: impl Fn(TrayAction) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let show_item = MenuItem::new("打开主面板", true, None);
        let overlay_cfg_item = MenuItem::new("打开浮窗配置", true, None);
        let visible_item = CheckMenuItem::new("显示/隐藏浮窗", true, overlay_cfg.enabled, None);
        let lock_item = CheckMenuItem::new("锁定拖动位置", true, overlay_cfg.locked, None);
        let preset_submenu = Submenu::new("切换监控方案", true);
        let preset_items: [(OverlayPreset, CheckMenuItem); 4] = PRESET_MENU_ITEMS.map(|(preset, label)| {
            let item = CheckMenuItem::new(label, true, overlay_cfg.preset == preset, None);
            let _ = preset_submenu.append(&item);
            (preset, item)
        });
        let benchmark_item = MenuItem::new("开始 Benchmark 录帧", true, None);
        let autostart_item = CheckMenuItem::new("开机自启", true, autostart_enabled, None);
        let elevate_item = if !is_elevated {
            Some(MenuItem::new("以管理员身份重启", true, None))
        } else {
            None
        };
        let quit_item = MenuItem::new("退出", true, None);

        let show_id = show_item.id().clone();
        let overlay_cfg_id = overlay_cfg_item.id().clone();
        let visible_id = visible_item.id().clone();
        let lock_id = lock_item.id().clone();
        let preset_ids: [(OverlayPreset, _); 4] = preset_items
            .iter()
            .map(|(preset, item)| (*preset, item.id().clone()))
            .collect::<Vec<_>>()
            .try_into()
            .unwrap_or_else(|_| unreachable!());
        let benchmark_id = benchmark_item.id().clone();
        let autostart_id = autostart_item.id().clone();
        let elevate_id = elevate_item.as_ref().map(|item| item.id().clone());
        let quit_id = quit_item.id().clone();

        let menu = Menu::new();
        let _ = menu.append(&show_item);
        let _ = menu.append(&overlay_cfg_item);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&visible_item);
        let _ = menu.append(&lock_item);
        let _ = menu.append(&preset_submenu);
        let _ = menu.append(&benchmark_item);
        let _ = menu.append(&PredefinedMenuItem::separator());
        if let Some(ref item) = elevate_item {
            let _ = menu.append(item);
        }
        let _ = menu.append(&autostart_item);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&quit_item);

        let (rgba, width, height) = load_tray_icon_rgba();
        let icon = Icon::from_rgba(rgba, width, height)
            .map_err(|e| format!("创建托盘图标失败: {e}"))?;

        let tooltip = if is_elevated {
            "WatchGame - 游戏硬件监控 (管理员)"
        } else {
            "WatchGame - 游戏硬件监控"
        };

        let tray_icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(tooltip)
            .with_icon(icon)
            .with_menu_on_left_click(false)
            .build()
            .map_err(|e| format!("创建系统托盘失败: {e}"))?;

        let cb_tray = Arc::new(on_action);
        let cb_menu = Arc::clone(&cb_tray);

        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            let wake = matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } | TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                }
            );
            if wake {
                cb_tray(TrayAction::ShowUi);
            }
        }));

        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            if event.id == show_id {
                cb_menu(TrayAction::ShowUi);
            } else if event.id == overlay_cfg_id {
                cb_menu(TrayAction::OpenOverlaySettings);
            } else if event.id == visible_id {
                cb_menu(TrayAction::ToggleOverlayVisible);
            } else if event.id == lock_id {
                cb_menu(TrayAction::ToggleOverlayLock);
            } else if let Some((preset, _)) = preset_ids.iter().find(|(_, id)| *id == event.id) {
                cb_menu(TrayAction::SetPreset(*preset));
            } else if event.id == benchmark_id {
                cb_menu(TrayAction::ToggleBenchmark);
            } else if event.id == autostart_id {
                cb_menu(TrayAction::ToggleAutostart);
            } else if elevate_id.as_ref() == Some(&event.id) {
                cb_menu(TrayAction::ElevateRestart);
            } else if event.id == quit_id {
                cb_menu(TrayAction::Quit);
            }
        }));

        Ok(Self {
            tray_icon,
            visible_item,
            lock_item,
            preset_items,
            benchmark_item,
            autostart_item,
            last_state: AtomicI32::new(-1),
            last_benchmark_active: AtomicI32::new(-1),
            last_tooltip: Mutex::new(tooltip.to_string()),
        })
    }

    pub fn sync_state(
        &self,
        overlay_cfg: &OverlayConfig,
        autostart_enabled: bool,
        in_game: bool,
        benchmark_active: bool,
        is_elevated: bool,
    ) {
        if self.visible_item.is_checked() != overlay_cfg.enabled {
            self.visible_item.set_checked(overlay_cfg.enabled);
        }
        if self.lock_item.is_checked() != overlay_cfg.locked {
            self.lock_item.set_checked(overlay_cfg.locked);
        }
        for (preset, item) in &self.preset_items {
            let should_check = overlay_cfg.preset == *preset;
            if item.is_checked() != should_check {
                item.set_checked(should_check);
            }
        }
        let bench_code = i32::from(benchmark_active);
        if self.last_benchmark_active.swap(bench_code, Ordering::Relaxed) != bench_code {
            self.benchmark_item.set_text(if benchmark_active {
                "停止 Benchmark 录帧"
            } else {
                "开始 Benchmark 录帧"
            });
        }
        if self.autostart_item.is_checked() != autostart_enabled {
            self.autostart_item.set_checked(autostart_enabled);
        }

        let code = (in_game as i32)
            | ((overlay_cfg.preview_mode as i32) << 1)
            | ((is_elevated as i32) << 2);
        if self.last_state.swap(code, Ordering::Relaxed) != code {
            let tip = match (in_game, overlay_cfg.preview_mode, is_elevated) {
                (true, _, true) => "WatchGame - 监控游戏中 (管理员)",
                (true, _, false) => "WatchGame - 监控游戏中",
                (false, true, _) => "WatchGame - 浮窗预览模式",
                (false, false, true) => "WatchGame - 后台待机 (管理员)",
                (false, false, false) => "WatchGame - 后台待机",
            };
            self.update_tooltip(tip);
        }
    }

    pub fn update_tooltip(&self, tooltip: &str) {
        let mut last = self.last_tooltip.lock().unwrap_or_else(|e| e.into_inner());
        if last.as_str() == tooltip {
            return;
        }
        if self.tray_icon.set_tooltip(Some(tooltip)).is_ok() {
            last.clear();
            last.push_str(tooltip);
        }
    }
}

impl Drop for TrayController {
    fn drop(&mut self) {
        TrayIconEvent::set_event_handler::<fn(TrayIconEvent)>(None);
        MenuEvent::set_event_handler::<fn(MenuEvent)>(None);
    }
}
