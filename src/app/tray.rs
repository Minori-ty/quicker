//! 系统托盘：在 Windows 通知区域显示应用图标，并提供「显示面板 / 打开管理窗口 / 退出」菜单。
//!
//! 说明：
//! - 托盘用 `tray-icon`（原生 Win32 通知区域）创建，图标复用 `assets/icon_32.rgba`；
//! - 左键单击图标 → 显示面板（`with_menu_on_left_click(false)`，右键才弹菜单）；
//! - 菜单与点击事件由 tray-icon 的回调触发，这里只做「发消息 + 唤醒 UI 线程」，
//!   由 `QuickerApp::logic` 统一处理，避免跨线程操作窗口状态。

use std::sync::mpsc::Sender;
use std::sync::Arc;

use eframe::egui::Context;
use tray_icon::menu::accelerator::Accelerator;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use super::{AppEvent, TrayAction};

/// 托盘图标原始 RGBA（32×32），由 `assets/icon_32.rgba` 在编译期嵌入。
const TRAY_ICON_RGBA: &[u8] = include_bytes!("../../assets/icon_32.rgba");
/// 托盘图标边长（像素）。
const TRAY_ICON_SIZE: u32 = 32;

/// 托盘句柄：持有它才能保持托盘图标显示，丢弃即从通知区域移除。
pub struct TrayHandle {
    /// 托盘图标本体（仅用于维持生命周期）。
    _tray: TrayIcon,
    /// 菜单项需要与托盘同生命周期持有，避免菜单资源被提前释放。
    _show: MenuItem,
    _manage: MenuItem,
    _quit: MenuItem,
}

impl TrayHandle {
    /// 创建托盘图标并注册菜单与左键点击事件（事件经 `tx` 发回 UI 线程并唤醒重绘）。
    ///
    /// # Errors
    ///
    /// 图标数据非法、菜单构建失败或系统通知区域创建失败时返回中文错误说明。
    pub fn install(tx: Sender<AppEvent>, wake: Context) -> Result<Self, String> {
        let show = MenuItem::new("显示面板", true, None::<Accelerator>);
        let manage = MenuItem::new("打开管理窗口", true, None::<Accelerator>);
        let quit = MenuItem::new("退出快捷面板", true, None::<Accelerator>);
        let separator = PredefinedMenuItem::separator();

        let menu = Menu::new();
        menu.append_items(&[&show, &manage, &separator, &quit])
            .map_err(|e| format!("构建托盘菜单失败：{e}"))?;

        let icon =
            tray_icon::Icon::from_rgba(TRAY_ICON_RGBA.to_vec(), TRAY_ICON_SIZE, TRAY_ICON_SIZE)
                .map_err(|e| format!("托盘图标数据无效：{e}"))?;

        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("快捷面板 · 长按右键呼出面板")
            .with_icon(icon)
            .with_menu_on_left_click(false)
            .build()
            .map_err(|e| format!("创建托盘图标失败：{e}"))?;

        // 菜单事件：按 MenuId 分发。回调可能运行在托盘线程，只做发消息 + 唤醒。
        let show_id = show.id().clone();
        let manage_id = manage.id().clone();
        let quit_id = quit.id().clone();
        let tx_menu = tx.clone();
        let wake_menu = wake.clone();
        let _prev_menu_handler =
            MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
                let action = if *event.id() == show_id {
                    Some(TrayAction::ShowPanel)
                } else if *event.id() == manage_id {
                    Some(TrayAction::OpenManager)
                } else if *event.id() == quit_id {
                    Some(TrayAction::Quit)
                } else {
                    None
                };
                if let Some(action) = action {
                    if tx_menu.send(AppEvent::Tray(action)).is_err() {
                        log::debug!("事件接收端已关闭，忽略托盘菜单事件");
                    }
                    wake_menu.request_repaint();
                }
            })));

        // 左键单击托盘图标 → 显示面板（右键仍弹菜单）
        let tx_click = tx;
        let wake_click = wake;
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                if tx_click
                    .send(AppEvent::Tray(TrayAction::ShowPanel))
                    .is_err()
                {
                    log::debug!("事件接收端已关闭，忽略托盘点击事件");
                }
                wake_click.request_repaint();
            }
        }));

        Ok(Self {
            _tray: tray,
            _show: show,
            _manage: manage,
            _quit: quit,
        })
    }
}
