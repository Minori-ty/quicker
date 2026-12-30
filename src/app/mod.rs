//! egui 应用外壳：状态机（隐藏 / 浮窗面板 / 管理窗口）、事件循环与窗口控制。
//!
//! 关键设计：
//! - 窗口是「无边框 + 置顶 + 不占任务栏 + 不可拖拽缩放」的单个 OS 窗口，初始隐藏，隐藏时完全不渲染，
//!   仅在收到后台事件（长按右键、AI 返回、执行失败）时通过 `logic()` 被唤醒；
//! - **窗口尺寸始终等于当前界面尺寸**：不预留透明阴影边距，圆角、1px 边框与投影由系统窗口框架
//!   （Win11 DWM）直接绘制，避免透明窗口在 Windows 上出现一圈「玻璃」与双层边框；
//! - 面板与管理窗口复用同一个窗口，通过 `ViewportCommand::InnerSize / OuterPosition / Visible / Focus`
//!   在不同的界面态之间切换；
//! - 所有耗时操作（AI 请求、动作执行）都在后台线程完成，结果经 `mpsc` 回到 `logic()`。

mod icons;
mod manager;
mod panel;
mod theme;
mod tray;
mod widgets;

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, pos2, vec2, Context, Pos2, Vec2, ViewportCommand};

use crate::ai::ActionDraft;
use crate::config::ConfigStore;
use crate::error::AiError;
use crate::executor::{run_action, RunReport};
use crate::hotkey::{is_outside_rect, InputWatcher, WatcherEvent};
use crate::model::{next_action_id, Config};
use crate::plugin::PluginRegistry;

pub use manager::{ManagerPage, ManagerUi};
pub use panel::{panel_window_size, PanelUi};
pub use theme::Palette;
pub use widgets::{Toast, ToastKind};

/// 托盘图标触发的动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    /// 显示面板（托盘左键单击 / 菜单「显示面板」）。
    ShowPanel,
    /// 打开管理窗口（菜单「打开管理窗口」）。
    OpenManager,
    /// 退出程序（菜单「退出快捷面板」）。
    Quit,
}

/// 后台线程发回 UI 线程的事件。
pub enum AppEvent {
    /// 长按右键触发：携带光标物理像素坐标。
    HotkeyShow {
        /// 物理像素 x。
        x: i32,
        /// 物理像素 y。
        y: i32,
    },
    /// AI 生成结束。
    AiDone {
        /// 请求序号（用于丢弃过期结果）。
        seq: u64,
        /// 生成结果。
        result: Result<ActionDraft, AiError>,
    },
    /// 编辑窗口「AI 修改」结束（结果直接替换编辑表单）。
    ModifyAiDone {
        /// 请求序号（用于丢弃过期结果）。
        seq: u64,
        /// 修改后的动作草稿。
        result: Result<ActionDraft, AiError>,
    },
    /// 动作执行结束。
    ExecDone {
        /// 执行报告。
        report: RunReport,
    },
    /// 面板可见时，鼠标左键在面板窗口之外按下（由全局输入监听线程发出，携带点击物理坐标）。
    OutsideClick {
        /// 点击位置物理像素 x。
        x: i32,
        /// 点击位置物理像素 y。
        y: i32,
    },
    /// 托盘图标事件（菜单项 / 左键单击）。
    Tray(TrayAction),
    /// 程序图标提取结束（新建「打开软件」动作后异步补上软件自带图标）。
    IconExtracted {
        /// 目标动作 id。
        action_id: String,
        /// 提取结果。
        result: Result<crate::model::IconImage, crate::error::IconError>,
    },
    /// 重复启动 exe：后来者通知已运行的实例打开管理面板。
    OpenManagerRequested,
    /// 已安装软件扫描结束（「打开软件」选择列表）。
    AppsLoaded {
        /// 扫描请求序号（用于丢弃过期结果）。
        seq: u64,
        /// 扫描结果。
        result: Result<Vec<crate::installed::InstalledApp>, crate::error::InstalledError>,
    },
}

/// 窗口当前所处的界面态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    /// 隐藏（后台待命）。
    Hidden,
    /// 浮窗面板。
    Panel,
    /// 管理窗口（新建组合动作 / 设置）。
    Manager,
    /// 独立的「编辑动作」窗口（右键方格编辑 / AI 草稿微调）。
    Editor,
}

/// 为配置里缺少图标的「打开软件」简单动作补全软件自带图标；有改动返回 `true`。
///
/// 只处理「单步 launch」动作（面板空白格直接新建的那种），不会覆盖组合动作或已选定的图标。
fn backfill_launch_icons(config: &mut Config) -> bool {
    let mut changed = false;
    for action in &mut config.actions {
        if action.icon_image.is_some() {
            continue;
        }
        let Some(target) = crate::icon::simple_launch_target(action) else {
            continue;
        };
        if !target.is_file() {
            continue;
        }
        match crate::icon::attach_program_icon(action, &target) {
            Ok(()) => changed = true,
            Err(e) => log::warn!("补全「{}」的软件图标失败：{e}", action.name),
        }
    }
    changed
}

/// 把逻辑坐标的窗口矩形换算为物理像素矩形，并向四周外扩 2px 作为判定容差。
fn physical_rect(pos: Pos2, size: Vec2, ppp: f32) -> (i32, i32, i32, i32) {
    let ppp = if ppp > 0.1 { ppp } else { 1.0 };
    (
        (pos.x * ppp).floor() as i32 - 2,
        (pos.y * ppp).floor() as i32 - 2,
        ((pos.x + size.x) * ppp).ceil() as i32 + 2,
        ((pos.y + size.y) * ppp).ceil() as i32 + 2,
    )
}

/// 应用主结构。
pub struct QuickerApp {
    pub(super) ctx: Context,
    pub(super) store: ConfigStore,
    pub(super) config: Config,
    pub(super) secrets: crate::config::Secrets,
    pub(super) registry: Arc<PluginRegistry>,
    pub(super) palette: Palette,
    pub(super) font_report: theme::FontReport,
    pub(super) mode: Mode,
    pub(super) panel: PanelUi,
    pub(super) manager: ManagerUi,
    pub(super) tx: Sender<AppEvent>,
    rx: Receiver<AppEvent>,
    pub(super) watcher: InputWatcher,
    /// 系统托盘图标；`None` 表示创建失败（不影响主功能）。
    _tray: Option<tray::TrayHandle>,
    /// 当前界面显示出来的时刻（用于跳过窗口移动过渡帧里的旧位置同步）。
    shown_at: Instant,
    /// 在此之前收到的「窗口外点击」事件一律忽略（用于关闭系统文件对话框后的余波）。
    pub(super) ignore_outside_click_until: Instant,
    last_sent_size: Option<Vec2>,
    last_panel_pos: Option<Pos2>,
    /// 当前登记给输入监听线程的面板物理矩形（`[left, top, right, bottom)`，已含容差）。
    last_panel_rect: Option<(i32, i32, i32, i32)>,
    /// 管理面板打开时长按呼出快捷面板：记录面板关闭后要回到的管理页（`None` 表示关闭后直接隐藏）。
    panel_returns_to: Option<manager::ManagerPage>,
    pub(super) toast: Option<Toast>,
    first_frame: bool,
    exec_in_flight: usize,
    /// 已安装软件扫描请求序号（面板「选择已安装的软件」浮层用）。
    pub(super) app_scan_seq: u64,
    /// 已安装软件扫描结果缓存（同一次运行内再次打开列表无需重新扫描）。
    pub(super) installed_apps: Option<Vec<crate::installed::InstalledApp>>,
}

impl QuickerApp {
    /// 构建应用：加载配置与密钥、装载插件、安装字体样式、启动长按监听。
    #[must_use]
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let ctx = cc.egui_ctx.clone();
        let font_report = theme::install_fonts(&ctx);
        if !font_report.cjk_loaded {
            log::warn!(
                "未找到系统中文字体（msyh.ttc / Deng.ttf / simhei.ttf），中文可能显示为方框"
            );
        }

        let store = ConfigStore::discover();
        let load = store.load();
        let mut config = load.config;
        // 旧配置里的「打开软件」动作没有软件图标：启动时补全一次并落盘（之后不再重复提取）。
        if backfill_launch_icons(&mut config) {
            if let Err(e) = store.save(&config) {
                log::warn!("保存补全的程序图标失败：{e}");
            }
        }
        let secrets = store.load_secrets();
        if let Err(e) = store.ensure_dirs() {
            log::warn!("创建配置目录失败：{e}");
        }
        let registry = Arc::new(PluginRegistry::load(&store.plugins_dir()));
        for warning in registry.warnings() {
            log::warn!("插件加载警告：{warning}");
        }

        let mode_theme = config.settings.theme;
        let palette = theme::palette(mode_theme);
        theme::apply_style(&ctx, mode_theme, &palette);

        let (tx, rx) = mpsc::channel::<AppEvent>();
        let tx_hot = tx.clone();
        let ctx_hot = ctx.clone();
        let watcher = InputWatcher::spawn(config.settings.long_press_ms, move |ev| {
            let app_ev = match ev {
                WatcherEvent::LongPress { x, y } => AppEvent::HotkeyShow { x, y },
                WatcherEvent::OutsideLeftClick { x, y } => AppEvent::OutsideClick { x, y },
            };
            if tx_hot.send(app_ev).is_err() {
                log::debug!("事件接收端已关闭，忽略输入事件");
            }
            ctx_hot.request_repaint();
        });

        // 长按右键由常驻助手的鼠标钩子识别（守卫期间它吞掉了右键按下，轮询线程看不到这次按下），
        // 助手主动发出 LONGPRESS 后，经同一个 HotkeyShow 事件交给界面线程处理。
        let tx_press = tx.clone();
        let ctx_press = ctx.clone();
        crate::helper::set_long_press_callback(move |x, y| {
            if tx_press.send(AppEvent::HotkeyShow { x, y }).is_err() {
                log::debug!("事件接收端已关闭，忽略长按事件");
            }
            ctx_press.request_repaint();
        });

        let tray = match tray::TrayHandle::install(tx.clone(), ctx.clone()) {
            Ok(handle) => Some(handle),
            Err(e) => {
                log::warn!("系统托盘图标不可用：{e}");
                None
            }
        };

        let mut app = Self {
            ctx,
            store,
            config,
            secrets,
            registry,
            palette,
            font_report,
            mode: Mode::Hidden,
            panel: PanelUi::default(),
            manager: ManagerUi::default(),
            tx,
            rx,
            watcher,
            _tray: tray,
            shown_at: Instant::now(),
            ignore_outside_click_until: Instant::now(),
            last_sent_size: None,
            last_panel_pos: None,
            last_panel_rect: None,
            panel_returns_to: None,
            toast: None,
            first_frame: true,
            exec_in_flight: 0,
            app_scan_seq: 0,
            installed_apps: None,
        };
        if let Some(notice) = load.notice {
            app.toast = Some(Toast {
                kind: ToastKind::Error,
                text: notice,
                expires_at: 10.0,
            });
        }
        // 后台预热常驻助手（加载 .NET + 编译双缓冲遮罩窗口 + 安装右键松开钩子）
        crate::helper::set_threshold(app.config.settings.long_press_ms);
        crate::helper::prewarm();
        app
    }

    /// 接管单实例监听：后续启动的实例发来「打开管理面板」请求时交给界面线程处理。
    pub fn attach_single_instance(&mut self, primary: crate::single::PrimaryInstance) {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        primary.start_listener(move || {
            if tx.send(AppEvent::OpenManagerRequested).is_err() {
                log::debug!("事件接收端已关闭，忽略重复启动通知");
            }
            ctx.request_repaint();
        });
    }

    fn now(&self) -> f64 {
        self.ctx.input(|i| i.time)
    }

    /// 设置一条 Toast 提示（自动滚动过期时间）。
    pub(super) fn set_toast(&mut self, kind: ToastKind, text: String) {
        let expires_at = self.now() + if kind == ToastKind::Error { 6.0 } else { 4.5 };
        self.toast = Some(Toast {
            kind,
            text,
            expires_at,
        });
    }

    /// 把当前配置写入磁盘；失败时弹出错误 Toast 并返回 `false`。
    pub(super) fn persist(&mut self) -> bool {
        match self.store.save(&self.config) {
            Ok(()) => true,
            Err(e) => {
                self.set_toast(ToastKind::Error, format!("保存配置失败：{e}"));
                false
            }
        }
    }

    /// 按当前主题重建调色板并刷新 egui 全局样式。
    pub(super) fn apply_theme(&mut self) {
        let mode = self.config.settings.theme;
        self.palette = theme::palette(mode);
        theme::apply_style(&self.ctx, mode, &self.palette);
    }

    fn viewport_info(&self) -> egui::ViewportInfo {
        self.ctx.input(|i| i.viewport().clone())
    }

    fn send_show_commands(&mut self, pos: Pos2, size: Vec2, title: &str, level: egui::WindowLevel) {
        // 若窗口此前被最小化到任务栏，切回任何界面时都要先恢复显示
        self.ctx
            .send_viewport_cmd(ViewportCommand::Minimized(false));
        self.ctx
            .send_viewport_cmd(ViewportCommand::Title(title.to_owned()));
        self.ctx
            .send_viewport_cmd(ViewportCommand::WindowLevel(level));
        self.ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
        self.ctx
            .send_viewport_cmd(ViewportCommand::OuterPosition(pos));
        self.ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        self.ctx.send_viewport_cmd(ViewportCommand::Focus);
        self.last_sent_size = Some(size);
        self.shown_at = Instant::now();
        self.ctx.request_repaint();
    }

    /// 把当前窗口从最小化恢复并带到前台（托盘菜单 / 点击托盘图标时使用）。
    fn bring_to_front(&self) {
        self.ctx
            .send_viewport_cmd(ViewportCommand::Minimized(false));
        self.ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        self.ctx.send_viewport_cmd(ViewportCommand::Focus);
    }

    /// 当前屏幕的物理像素 / 逻辑点比例（取不到时按 1.0）。
    fn pixels_per_point(&self) -> f32 {
        self.viewport_info()
            .native_pixels_per_point
            .filter(|v| *v > 0.1)
            .unwrap_or(1.0)
    }

    fn panel_size(&self) -> Vec2 {
        // 固定 4×4 网格：窗口尺寸与动作数量无关
        panel::panel_window_size()
    }

    /// 把面板放到指定逻辑坐标（左上角）；面板保持在该位置直到再次切换。
    fn enter_panel(&mut self, pos: Pos2, size: Vec2) {
        self.mode = Mode::Panel;
        self.panel.reset_for_open();
        self.watcher.set_suppressed(true);
        // 面板可见时关闭「吞掉长按右键松开」：面板内右键与长按右键保持原生行为
        crate::helper::set_guard(false);
        self.last_panel_pos = Some(pos);
        // 先把「目标位置」的物理矩形同步给输入监听线程，而不是等下一帧从窗口读回实际位置：
        // 窗口移动是异步的，刚显示时 egui 读到的 outer_rect 可能还是旧位置/过渡值，
        // 此时若用户立刻点击方格，会被误判为「点在面板外」而只关闭面板、不执行动作。
        let rect = physical_rect(pos, size, self.pixels_per_point());
        self.last_panel_rect = Some(rect);
        self.watcher.set_outside_close(Some(rect));
        // 浮窗面板置顶显示（快捷面板）；管理面板 / 编辑窗口则切回普通窗口层级
        self.send_show_commands(pos, size, "快捷面板", egui::WindowLevel::AlwaysOnTop);
    }

    /// 以光标为中心呼出面板（物理像素坐标来自全局轮询）。
    pub(super) fn show_panel_at_physical(&mut self, px: i32, py: i32) {
        let size = self.panel_size();
        let vp = self.viewport_info();
        let ppp = vp
            .native_pixels_per_point
            .filter(|v| *v > 0.1)
            .unwrap_or(1.0);
        let cursor = pos2(px as f32 / ppp, py as f32 / ppp);
        let mut pos = cursor - vec2(14.0, 14.0);
        if let Some(mon) = vp.monitor_size {
            let max_x = (mon.x - size.x - 4.0).max(0.0);
            let max_y = (mon.y - size.y - 4.0).max(0.0);
            pos.x = pos.x.clamp(max_x.min(4.0), max_x);
            pos.y = pos.y.clamp(max_y.min(4.0), max_y);
        }
        log::debug!(
            "长按呼出面板：物理光标=({px},{py}) ppp={ppp} 逻辑位置={pos:?} 屏幕={:?}",
            vp.monitor_size
        );
        self.enter_panel(pos.max(pos2(0.0, 0.0)), size);
    }

    /// 在屏幕中央（略偏上）显示面板，用于首次启动与缺少光标位置时的兜底。
    pub(super) fn show_panel_centered(&mut self) {
        let size = self.panel_size();
        let vp = self.viewport_info();
        let mon = vp.monitor_size.unwrap_or(vec2(1280.0, 800.0));
        // 与 NativeOptions::centered 的初始位置保持一致（屏幕正中），避免首帧位置跳变
        let pos = pos2(
            ((mon.x - size.x) / 2.0).max(0.0),
            ((mon.y - size.y) / 2.0).max(0.0),
        );
        self.enter_panel(pos, size);
    }

    /// 打开管理窗口（新建组合动作 / 设置）并切到指定页面。
    pub(super) fn open_manager(&mut self, page: ManagerPage) {
        let size = vec2(manager::MANAGER_W, manager::MANAGER_H);
        let vp = self.viewport_info();
        let mon = vp.monitor_size.unwrap_or(vec2(1440.0, 900.0));
        let pos = pos2(
            ((mon.x - size.x) / 2.0).max(0.0),
            ((mon.y - size.y) / 2.0).max(0.0),
        );
        self.mode = Mode::Manager;
        self.panel.menu = None;
        self.panel.create_menu = None;
        self.panel.paste_menu = None;
        self.last_panel_rect = None;
        self.panel_returns_to = None;
        // 管理面板打开时仍允许长按右键呼出快捷面板，所以不暂停长按检测，并开启右键松开守卫
        self.watcher.set_suppressed(false);
        crate::helper::set_guard(true);
        self.watcher.set_outside_close(None);
        self.manager.on_open(page, &self.secrets);
        // 管理面板是普通窗口：不置顶（允许其他软件点击前置），显示在任务栏中
        self.send_show_commands(pos, size, "管理面板", egui::WindowLevel::Normal);
    }

    /// 打开独立的「编辑动作」窗口并装入表单（右键方格编辑，或 AI 草稿「在编辑器中微调」）。
    pub(super) fn open_editor_form(&mut self, form: manager::ActionForm) {
        let size = vec2(manager::EDITOR_W, manager::EDITOR_H);
        let vp = self.viewport_info();
        let mon = vp.monitor_size.unwrap_or(vec2(1440.0, 900.0));
        let pos = pos2(
            ((mon.x - size.x) / 2.0).max(0.0),
            ((mon.y - size.y) / 2.0).max(0.0),
        );
        self.mode = Mode::Editor;
        self.panel.menu = None;
        self.panel.create_menu = None;
        self.panel.paste_menu = None;
        self.panel.app_picker = None;
        self.last_panel_rect = None;
        self.panel_returns_to = None;
        self.watcher.set_suppressed(true);
        crate::helper::set_guard(false);
        self.watcher.set_outside_close(None);
        self.manager.form = Some(form);
        self.manager.edit_ai_prompt.clear();
        self.manager.edit_ai_state = manager::AiState::Idle;
        // 编辑窗口同样是普通窗口（不置顶、显示在任务栏）
        self.send_show_commands(pos, size, "编辑动作", egui::WindowLevel::Normal);
    }

    /// 右键方格「编辑」：按动作 id 打开独立编辑窗口。
    pub(super) fn open_action_editor(&mut self, action_id: &str) {
        let Some(action) = self
            .config
            .actions
            .iter()
            .find(|a| a.id == action_id)
            .cloned()
        else {
            return;
        };
        self.open_editor_form(manager::ActionForm::from_action(action, false));
    }

    /// 重新展示面板（回到上次位置，没有则居中）。
    pub(super) fn show_panel_again(&mut self) {
        let size = self.panel_size();
        match self.last_panel_pos {
            Some(pos) => self.enter_panel(pos, size),
            None => self.show_panel_centered(),
        }
    }

    /// 关闭浮窗面板：如果它是在管理面板打开时长按呼出的，就回到原来的管理页；否则隐藏窗口。
    pub(super) fn dismiss_panel(&mut self) {
        if let Some(page) = self.panel_returns_to.take() {
            self.open_manager(page);
        } else {
            self.hide_window();
        }
    }

    /// 隐藏窗口并回到后台待命状态。
    pub(super) fn hide_window(&mut self) {
        self.mode = Mode::Hidden;
        self.panel.menu = None;
        self.panel.create_menu = None;
        self.panel.paste_menu = None;
        self.panel.app_picker = None;
        self.last_panel_rect = None;
        self.panel_returns_to = None;
        self.watcher.set_suppressed(false);
        crate::helper::set_guard(true);
        self.watcher.set_outside_close(None);
        self.last_sent_size = None;
        self.ctx.send_viewport_cmd(ViewportCommand::Visible(false));
    }

    /// 处理托盘菜单 / 点击事件。
    fn handle_tray_action(&mut self, action: TrayAction) {
        match action {
            TrayAction::ShowPanel => match self.mode {
                Mode::Hidden => self.show_panel_centered(),
                // 面板 / 管理窗口 / 编辑窗口可见时不强行切换，只把当前窗口带到前台（含从最小化恢复）
                Mode::Panel | Mode::Manager | Mode::Editor => self.bring_to_front(),
            },
            TrayAction::OpenManager => match self.mode {
                Mode::Manager => self.bring_to_front(),
                _ => self.open_manager(ManagerPage::AiCreate),
            },
            TrayAction::Quit => {
                self.ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }
    }

    /// 在后台线程执行动作；面板模式下会先隐藏面板。
    pub(super) fn trigger_action(&mut self, action_id: &str) {
        let Some(action) = self
            .config
            .actions
            .iter()
            .find(|a| a.id == action_id)
            .cloned()
        else {
            return;
        };
        log::debug!("触发动作：{}（{}）", action.name, action.id);
        if action.steps.is_empty() {
            self.set_toast(
                ToastKind::Error,
                format!("「{}」没有可执行的步骤", action.name),
            );
            return;
        }
        if self.mode == Mode::Panel {
            // 点击方格执行动作：面板关闭后不再回到管理面板
            self.panel_returns_to = None;
            self.hide_window();
        }
        let registry = self.registry.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.exec_in_flight += 1;
        let spawned = std::thread::Builder::new()
            .name("quicker-exec".to_owned())
            .spawn(move || {
                let report = run_action(&action, &registry, &cancel);
                if tx.send(AppEvent::ExecDone { report }).is_err() {
                    log::warn!("事件通道已关闭，执行结果丢弃");
                }
                ctx.request_repaint();
            });
        if let Err(e) = spawned {
            self.exec_in_flight = self.exec_in_flight.saturating_sub(1);
            self.set_toast(ToastKind::Error, format!("无法启动执行线程：{e}"));
        }
    }

    /// 把动作配置序列化为 JSON 复制到系统剪贴板（可在任意空白格右键粘贴安装）。
    pub(super) fn copy_action_to_clipboard(&mut self, action_id: &str) {
        let Some(action) = self
            .config
            .actions
            .iter()
            .find(|a| a.id == action_id)
            .cloned()
        else {
            return;
        };
        match action.to_clipboard_json() {
            Ok(json) => {
                self.ctx.copy_text(json);
                log::info!("已复制动作配置到剪贴板：{}（{}）", action.name, action.id);
                self.set_toast(
                    ToastKind::Success,
                    format!("已复制「{}」的配置，可在空白格右键粘贴", action.name),
                );
            }
            Err(e) => {
                log::warn!("复制动作配置失败：{e}");
                self.set_toast(ToastKind::Error, format!("复制动作配置失败：{e}"));
            }
        }
    }

    /// 把剪贴板中已校验的动作配置安装到面板（追加到第一个空格，自动分配新 id）。
    pub(super) fn paste_action(&mut self, mut action: crate::model::Action) {
        if self.config.actions.len() >= self.config.max_actions() {
            self.set_toast(ToastKind::Error, "面板已满，无法再安装动作".to_owned());
            return;
        }
        action.id = next_action_id(&self.config.actions);
        action.name = action.name.trim().to_owned();
        action.description = action.description.trim().to_owned();
        let name = action.name.clone();
        log::info!("从剪贴板安装动作：{}（{}）", action.name, action.id);
        self.config.actions.push(action);
        if self.persist() {
            self.set_toast(ToastKind::Success, format!("已安装动作「{name}」"));
        }
    }

    /// 删除一个动作并立即落盘：直接删除，不弹提示、不提供撤销。
    pub(super) fn delete_action(&mut self, action_id: &str) {
        let Some(idx) = self.config.index_of(action_id) else {
            return;
        };
        let removed = self.config.actions.remove(idx);
        self.manager.on_action_removed(&removed.id);
        log::info!("已删除动作：{}（{}）", removed.name, removed.id);
        self.persist();
    }

    fn handle_event(&mut self, ev: AppEvent) {
        match ev {
            AppEvent::HotkeyShow { x, y } => {
                log::debug!("收到长按右键事件：({x},{y}) 当前模式={:?}", self.mode);
                match self.mode {
                    Mode::Hidden => {
                        self.panel_returns_to = None;
                        self.show_panel_at_physical(x, y);
                    }
                    Mode::Manager => {
                        // 管理面板打开时也可长按右键呼出快捷面板：面板暂时接管窗口，
                        // 关闭面板（Esc / 点外面）后回到原来的管理页；若点了方格执行动作则不再回来。
                        self.panel_returns_to = Some(self.manager.page);
                        self.show_panel_at_physical(x, y);
                    }
                    Mode::Panel | Mode::Editor => {}
                }
            }
            AppEvent::AiDone { seq, result } => {
                self.manager.finish_ai(seq, result);
            }
            AppEvent::ModifyAiDone { seq, result } => {
                let waiting = matches!(
                    self.manager.edit_ai_state,
                    manager::AiState::Loading { seq: current } if current == seq
                );
                if !waiting {
                    return;
                }
                match result {
                    Ok(draft) => {
                        let is_new = self.manager.form.as_ref().is_some_and(|f| f.is_new);
                        self.manager.form =
                            Some(manager::ActionForm::from_action(draft.action, is_new));
                        self.manager.edit_ai_state = manager::AiState::Idle;
                        self.set_toast(
                            ToastKind::Success,
                            "AI 已按你的要求修改动作内容，确认后点击保存修改".to_owned(),
                        );
                    }
                    Err(e) => {
                        self.manager.edit_ai_state = manager::AiState::Failed(e.to_string());
                    }
                }
            }
            AppEvent::OutsideClick { x, y } => {
                log::debug!("收到窗口外点击事件：({x},{y}) 模式={:?}", self.mode);
                // 只有长按呼出的浮窗面板才响应「点击外部关闭」；管理窗口不自动关闭
                if self.mode != Mode::Panel || Instant::now() < self.ignore_outside_click_until {
                    return;
                }
                // 双重校验：若点击点其实落在当前面板矩形内（例如监听线程读到的是移动前的旧矩形），
                // 绝不能把它当成「点在外面」而关闭面板——那会让这一下点击直接丢失。
                if let Some(rect) = self.last_panel_rect {
                    if !is_outside_rect(x, y, rect) {
                        log::debug!("忽略面板内的「外部点击」事件：({x},{y}) rect={rect:?}");
                        return;
                    }
                }
                self.dismiss_panel();
            }
            AppEvent::Tray(action) => self.handle_tray_action(action),
            AppEvent::OpenManagerRequested => {
                log::info!("检测到重复启动：打开管理面板");
                match self.mode {
                    Mode::Manager => self.bring_to_front(),
                    _ => self.open_manager(ManagerPage::AiCreate),
                }
            }
            AppEvent::IconExtracted { action_id, result } => match result {
                Ok(image) => {
                    // 只补全仍存在且尚未选定图标的动作（期间用户可能已删除或手动改了图标）
                    if let Some(action) = self
                        .config
                        .actions
                        .iter_mut()
                        .find(|a| a.id == action_id && a.icon_image.is_none())
                    {
                        action.icon_image = Some(image);
                        self.persist();
                    }
                }
                Err(e) => log::warn!("提取程序图标失败：{e}"),
            },
            AppEvent::AppsLoaded { seq, result } => {
                if let Ok(apps) = &result {
                    self.installed_apps = Some(apps.clone());
                }
                if let Some(picker) = self.panel.app_picker.as_mut() {
                    if picker.seq == seq {
                        picker.state = match result {
                            Ok(apps) => panel::AppScanState::Ready(apps),
                            Err(e) => panel::AppScanState::Failed(e.to_string()),
                        };
                    }
                }
            }
            AppEvent::ExecDone { report } => {
                self.exec_in_flight = self.exec_in_flight.saturating_sub(1);
                if report.ok {
                    log::info!("动作执行成功：{}", report.summary());
                    return;
                }
                if report.is_cancelled() {
                    // 用户主动取消（例如框选截图时按 Esc / 右键）：安静结束，不弹错误、不把面板带回前台
                    log::info!("动作已取消：{}", report.action_name);
                    return;
                }
                let summary = report.summary();
                log::warn!("动作执行失败：{summary}");
                if self.mode == Mode::Hidden {
                    let size = self.panel_size();
                    match self.last_panel_pos {
                        Some(pos) => self.enter_panel(pos, size),
                        None => self.show_panel_centered(),
                    }
                }
                self.set_toast(ToastKind::Error, summary);
            }
        }
    }
}

impl eframe::App for QuickerApp {
    /// 隐藏状态下也会被调用：处理后台事件与首次启动展示。
    fn logic(&mut self, _ctx: &Context, _frame: &mut eframe::Frame) {
        while let Ok(ev) = self.rx.try_recv() {
            self.handle_event(ev);
        }
        if self.first_frame {
            self.first_frame = false;
            self.show_panel_centered();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.mode == Mode::Hidden {
            return;
        }

        // Esc：先关浮层（菜单 / 模态框），再隐藏窗口
        let esc = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        // 面板关闭只由三种方式触发：点击面板外（全局监听）、Esc、点击方格执行；
        // 不再用「失焦自动隐藏」——Windows 常因前台锁定拒绝后台进程抢焦点，
        // 那样会在面板刚弹出不到 1 秒就把它自己藏掉，用户看到的现象就是「点了没反应」。
        if esc {
            match self.mode {
                Mode::Panel => {
                    // 有浮层时先关浮层（选择已安装软件 → 右键 / 新建菜单），再按一次 Esc 才关闭面板
                    if self.panel.app_picker.take().is_none()
                        && self.panel.create_menu.take().is_none()
                        && self.panel.paste_menu.take().is_none()
                        && self.panel.menu.take().is_none()
                    {
                        self.dismiss_panel();
                        return;
                    }
                }
                Mode::Manager => {
                    if self.manager.confirm_import.is_some() {
                        self.manager.confirm_import = None;
                    } else {
                        self.hide_window();
                        return;
                    }
                }
                Mode::Editor => {
                    self.hide_window();
                    return;
                }
                Mode::Hidden => {}
            }
        }

        match self.mode {
            Mode::Panel => {
                self.ui_panel(ui);
                // 拖动面板后同步最新的窗口位置：执行失败需要重新展示面板时回到用户拖到的位置
                let vp = ctx.input(|i| {
                    (
                        i.viewport().outer_rect,
                        i.viewport().native_pixels_per_point.unwrap_or(1.0),
                    )
                });
                // 刚显示后的头 250ms 内，窗口可能还在从旧位置/旧尺寸移动过来，
                // 此时 egui 读到的 outer_rect 可能是过渡帧的旧值；保持 enter_panel 里
                // 按目标位置算好的矩形，避免把正确矩形覆盖成旧位置。
                let settled = self.shown_at.elapsed() >= Duration::from_millis(250);
                if let Some(rect) = vp.0 {
                    if settled && (rect.size() - self.panel_size()).length() < 4.0 {
                        self.last_panel_pos = Some(rect.min);
                        // 拖动面板后同步实际的窗口矩形（逻辑坐标 → 物理像素，外扩 2px 容差），
                        // 登记给输入监听线程用于「左键点在面板外 → 立即关闭面板」。
                        let ppp = if vp.1 > 0.1 { vp.1 } else { 1.0 };
                        let physical = physical_rect(rect.min, rect.size(), ppp);
                        self.last_panel_rect = Some(physical);
                        self.watcher.set_outside_close(Some(physical));
                    }
                }
            }
            Mode::Manager => {
                // 管理窗口不响应「点击外部关闭」
                self.watcher.set_outside_close(None);
                self.ui_manager(ui);
            }
            Mode::Editor => {
                // 独立编辑窗口不响应「点击外部关闭」
                self.watcher.set_outside_close(None);
                self.ui_editor(ui);
            }
            Mode::Hidden => {}
        }

        // 保持窗口尺寸与当前界面一致（动作增删 / 列数变化会改变面板高度）
        let desired = match self.mode {
            Mode::Panel => self.panel_size(),
            Mode::Manager => vec2(manager::MANAGER_W, manager::MANAGER_H),
            Mode::Editor => vec2(manager::EDITOR_W, manager::EDITOR_H),
            Mode::Hidden => Vec2::ZERO,
        };
        if self.mode != Mode::Hidden && self.last_sent_size != Some(desired) {
            self.ctx
                .send_viewport_cmd(ViewportCommand::InnerSize(desired));
            self.last_sent_size = Some(desired);
        }

        // Toast 浮层（自动过期）
        if let Some(toast) = self.toast.clone() {
            let now = self.now();
            if now >= toast.expires_at {
                self.toast = None;
            } else {
                widgets::show_toast(&ctx, &self.palette, &toast);
                ctx.request_repaint_after(Duration::from_millis(120));
            }
        }
    }

    /// 清屏色保持全透明：界面总会铺满整窗，透明只作为窗口切换 / 重排瞬间的兜底，
    /// 避免出现一帧黑底或白底闪烁。
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_rect_scales_with_dpi_and_pads_by_two_pixels() {
        // 100%：左上 (100,50)、410×508 → 物理 (98,48)-(512,560)
        assert_eq!(
            physical_rect(pos2(100.0, 50.0), vec2(410.0, 508.0), 1.0),
            (98, 48, 512, 560)
        );
        // 150%：长按呼出面板的典型位置（逻辑 319.3,319.3）
        let rect = physical_rect(pos2(319.3, 319.3), vec2(410.0, 508.0), 1.5);
        assert_eq!(rect, (476, 476, 1096, 1243));
        // 面板内任意一点（例如第一个方格中心）不应被判为「面板外」
        let tile_center = (571, 632);
        assert!(!is_outside_rect(tile_center.0, tile_center.1, rect));
        assert!(is_outside_rect(400, 632, rect));
        // ppp 非法时按 1.0 处理，不产生除零 / NaN
        assert_eq!(
            physical_rect(pos2(10.0, 20.0), vec2(100.0, 50.0), 0.0),
            (8, 18, 112, 72)
        );
    }
}
