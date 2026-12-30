//! 管理窗口（新建组合动作 / 设置）与独立的「编辑动作」窗口。
//!
//! 页面绘制函数是「纯视图 + 返回意图」的形式：它们只借用状态并返回用户触发的操作，
//! 由 [`QuickerApp::ui_manager`] / [`QuickerApp::ui_editor`] 统一应用（持久化、切换页面、
//! 启动后台任务等），这样既避免借用冲突，也让页面逻辑易于阅读。
//!
//! 动作不再有独立的「动作库」列表页：面板上的每个方格就是动作，右键方格 → 编辑会打开
//! 独立的编辑窗口（[`page_editor`]）只编辑该动作。

use std::path::Path;

use eframe::egui::{
    pos2, vec2, Align, Align2, Area, Color32, ComboBox, CornerRadius, CursorIcon, Frame, Id, Label,
    Layout, Margin, Order, Rect, RichText, ScrollArea, Sense, Shadow, Stroke, StrokeKind, TextEdit,
    Ui, UiBuilder, ViewportCommand,
};
use serde_json::Value;

use super::icons::{self, draw_icon, Glyph};
use super::theme::{self, accent_colors, mix, Palette};
use super::widgets::{self, BannerKind, ButtonKind, ToastKind};
use super::QuickerApp;
use crate::ai::ActionDraft;
use crate::config::{env_api_key_present, resolve_api_key, Secrets};
use crate::error::AiError;
use crate::model::{
    Accent, Action, Config, DeepSeekConfig, IconId, Step, ThemeMode, LONG_PRESS_RANGE,
};
use crate::plugin::{
    default_params, normalize_params, param_bool, param_str, ParamKind, ParamSpec, PluginRegistry,
};

/// 管理窗口固定宽度。
pub const MANAGER_W: f32 = 960.0;
/// 管理窗口固定高度。
pub const MANAGER_H: f32 = 660.0;
/// 独立「编辑动作」窗口固定宽度。
pub const EDITOR_W: f32 = 760.0;
/// 独立「编辑动作」窗口固定高度。
pub const EDITOR_H: f32 = 680.0;
const SIDEBAR_W: f32 = 224.0;
const PAD: f32 = 24.0;
const HEADER_AREA: f32 = 78.0;

/// 管理窗口的页面。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ManagerPage {
    /// 用 AI 新建组合动作。
    #[default]
    AiCreate,
    /// 设置与配置迁移。
    Settings,
}

impl ManagerPage {
    const ALL: [ManagerPage; 2] = [ManagerPage::AiCreate, ManagerPage::Settings];

    /// 侧栏显示名。
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            ManagerPage::AiCreate => "新建组合动作",
            ManagerPage::Settings => "设置",
        }
    }

    fn icon(self) -> Glyph {
        match self {
            ManagerPage::AiCreate => Glyph::Sparkles,
            ManagerPage::Settings => Glyph::Gear,
        }
    }
}

/// AI 生成的状态机。
#[derive(Debug, Clone)]
pub enum AiState {
    /// 未开始。
    Idle,
    /// 请求进行中，携带请求序号。
    Loading {
        /// 请求序号。
        seq: u64,
    },
    /// 已生成草稿。
    Ready {
        /// 生成结果。
        draft: ActionDraft,
    },
    /// 失败原因。
    Failed(String),
}

/// 动作编辑器的工作副本。
#[derive(Debug, Clone)]
pub struct ActionForm {
    /// 正在编辑的动作（与配置中的对象解耦）。
    pub action: Action,
    /// 是否为尚未保存的新动作。
    pub is_new: bool,
    /// 校验错误提示。
    pub error: Option<String>,
    /// 各步骤延迟输入框的原始文本（与 `action.steps` 等长，允许暂时为空或非法）。
    pub delay_texts: Vec<String>,
}

impl ActionForm {
    /// 从动作生成工作副本。
    #[must_use]
    pub fn from_action(action: Action, is_new: bool) -> Self {
        let delay_texts = action
            .steps
            .iter()
            .map(|s| s.delay_ms.to_string())
            .collect();
        Self {
            action,
            is_new,
            error: None,
            delay_texts,
        }
    }
}

/// 管理窗口的会话状态。
#[derive(Debug)]
pub struct ManagerUi {
    /// 当前页面。
    pub page: ManagerPage,
    /// 独立编辑窗口的表单（右键方格「编辑」或 AI 草稿微调时装入）。
    pub form: Option<ActionForm>,
    /// AI 需求输入。
    pub ai_prompt: String,
    /// AI 状态。
    pub ai_state: AiState,
    /// 编辑窗口里「AI 修改」的输入要求。
    pub edit_ai_prompt: String,
    /// 编辑窗口里「AI 修改」的状态（成功时直接替换表单并回到 Idle）。
    pub edit_ai_state: AiState,
    /// 已发出的最大 AI 请求序号。
    pub ai_seq: u64,
    /// 待确认的导入配置。
    pub confirm_import: Option<Config>,
    /// 设置页是否明文显示 API Key。
    pub show_key: bool,
    /// 设置页 API Key 输入草稿。
    pub key_draft: String,
    /// 开机自动启动当前是否开启（打开管理窗口时从注册表读取，切换后同步）。
    pub autostart: bool,
}

impl Default for ManagerUi {
    fn default() -> Self {
        Self {
            page: ManagerPage::default(),
            form: None,
            ai_prompt: String::new(),
            ai_state: AiState::Idle,
            edit_ai_prompt: String::new(),
            edit_ai_state: AiState::Idle,
            ai_seq: 0,
            confirm_import: None,
            show_key: false,
            key_draft: String::new(),
            autostart: false,
        }
    }
}

impl ManagerUi {
    /// 打开管理窗口时的状态初始化。
    ///
    /// 每次重新打开都把 AI 页恢复成全新的「输入」状态：上次生成的草稿 / 错误卡片不再保留，
    /// **输入框内容也清空**；关闭期间到达的旧结果会因序号不匹配被丢弃。
    pub fn on_open(&mut self, page: ManagerPage, secrets: &Secrets) {
        self.switch_page(page, secrets);
        self.ai_state = AiState::Idle;
        self.ai_prompt.clear();
    }

    /// 在管理窗口内部切换页面（刷新密钥草稿、开机自启动状态等，不改动 AI 输入与结果状态）。
    pub fn switch_page(&mut self, page: ManagerPage, secrets: &Secrets) {
        self.page = page;
        self.confirm_import = None;
        self.key_draft = secrets.deepseek_api_key.clone();
        self.show_key = false;
        // 开机自启动状态直接从当前用户注册表读取（每次切换页面刷新一次）
        self.autostart =
            crate::autostart::current_exe().is_ok_and(|exe| crate::autostart::is_enabled(&exe));
    }

    /// 接收后台线程返回的 AI 结果；过期序号直接丢弃。
    pub fn finish_ai(&mut self, seq: u64, result: Result<ActionDraft, AiError>) {
        if let AiState::Loading { seq: current } = self.ai_state {
            if current == seq {
                self.ai_state = match result {
                    Ok(draft) => AiState::Ready { draft },
                    Err(e) => AiState::Failed(e.to_string()),
                };
            }
        }
    }

    /// 某动作被删除时同步清理编辑表单。
    pub fn on_action_removed(&mut self, id: &str) {
        if self.form.as_ref().is_some_and(|f| f.action.id == id) {
            self.form = None;
        }
    }
}

/// AI 页的示例提示词。
const AI_EXAMPLES: [&str; 4] = [
    "打开记事本并打开哔哩哔哩首页",
    "启动计算器，再打开我的下载文件夹",
    "先等 1 秒，然后打开命令行窗口",
    "依次打开百度、知乎和 GitHub",
];

/// 从表单构建经过校验的动作（纯函数，便于测试）。
///
/// # Errors
///
/// 名称为空、无步骤、延迟非法、插件不存在或参数未通过插件校验时返回中文错误说明。
pub fn build_action_from_form(
    form: &ActionForm,
    registry: &PluginRegistry,
) -> Result<Action, String> {
    let mut action = form.action.clone();
    action.name = action.name.trim().to_owned();
    action.description = action.description.trim().to_owned();
    if action.name.is_empty() {
        return Err("请填写动作名称".to_owned());
    }
    if action.steps.is_empty() {
        return Err("至少需要添加 1 个步骤".to_owned());
    }
    for (i, step) in action.steps.iter_mut().enumerate() {
        let n = i + 1;
        let raw_delay = form
            .delay_texts
            .get(i)
            .map(|s| s.trim().to_owned())
            .unwrap_or_default();
        let delay = if raw_delay.is_empty() {
            0
        } else {
            match raw_delay.parse::<u64>() {
                Ok(v) if v <= 60_000 => v,
                _ => return Err(format!("第 {n} 步的执行前延迟必须是 0~60000 之间的整数")),
            }
        };
        step.delay_ms = delay;
        let Some(plugin) = registry.get(&step.plugin) else {
            return Err(format!(
                "第 {n} 步使用了不存在的插件 `{}`，请改选可用插件",
                step.plugin
            ));
        };
        let clean = normalize_params(&plugin.params(), &step.params);
        plugin
            .validate(&clean)
            .map_err(|e| format!("第 {n} 步（{}）：{e}", plugin.name()))?;
        step.params = clean;
    }
    action.validate().map_err(|e| e.to_string())?;
    Ok(action)
}

/// 插件下拉列表的最大高度：按插件数量自适应，保证「框选截图 / 上传文件」等排在后面的内置插件
/// 也能直接看到（egui 默认 `combo_height` 只有 200，9 个内置插件会超出高度被折叠进滚动区，
/// 滚动条又是悬浮隐藏的，看起来就像选项缺失）；插件更多时在该高度内滚动。
fn plugin_combo_height(registry: &PluginRegistry) -> f32 {
    let rows = registry.all().len() as f32;
    (rows * 34.0 + 16.0).clamp(200.0, 460.0)
}

fn set_param_string(params: &mut Value, key: &str, value: &str) {
    if !params.is_object() {
        *params = serde_json::json!({});
    }
    if let Some(obj) = params.as_object_mut() {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            obj.remove(key);
        } else {
            obj.insert(key.to_owned(), Value::String(trimmed.to_owned()));
        }
    }
}

fn set_param_value(params: &mut Value, key: &str, value: Value) {
    if !params.is_object() {
        *params = serde_json::json!({});
    }
    if let Some(obj) = params.as_object_mut() {
        obj.insert(key.to_owned(), value);
    }
}

fn value_display(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

// ===========================================================================
// QuickerApp：管理窗口外壳
// ===========================================================================

impl QuickerApp {
    /// 渲染管理窗口。
    pub(super) fn ui_manager(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let pal = self.palette;
        let full = ui.max_rect();
        let painter = ui.painter().clone();

        // 窗口底：铺满整窗（圆角与边框由系统窗口框架绘制，避免自定义圆角被裁切）
        painter.rect_filled(full, 0.0, pal.bg);

        // 侧栏
        let side = Rect::from_min_max(
            full.left_top(),
            pos2(full.left() + SIDEBAR_W, full.bottom()),
        );
        painter.rect_filled(side, 0.0, pal.sidebar);
        painter.vline(side.right(), full.y_range(), Stroke::new(1.0, pal.border));

        // 品牌区
        let logo = Rect::from_min_size(
            pos2(full.left() + 20.0, full.top() + 22.0),
            vec2(32.0, 32.0),
        );
        painter.rect_filled(logo, CornerRadius::same(10), pal.accent);
        draw_icon(
            &painter,
            logo.center(),
            18.0,
            Glyph::Bolt,
            pal.on_accent,
            2.0,
        );
        painter.text(
            pos2(logo.right() + 10.0, logo.center().y - 8.0),
            Align2::LEFT_CENTER,
            "管理面板",
            theme::font_semibold(15.0),
            pal.text,
        );
        painter.text(
            pos2(logo.right() + 10.0, logo.center().y + 9.0),
            Align2::LEFT_CENTER,
            "QUICKER PANEL",
            theme::font_body(9.0),
            pal.text_faint,
        );

        // 导航
        let mut nav_clicked: Option<ManagerPage> = None;
        let mut ny = full.top() + 86.0;
        for page in ManagerPage::ALL {
            let rect =
                Rect::from_min_size(pos2(full.left() + 12.0, ny), vec2(SIDEBAR_W - 24.0, 42.0));
            let resp = ui.interact(
                rect,
                ui.make_persistent_id(("nav_item", page.label())),
                Sense::click(),
            );
            let active = self.manager.page == page;
            let t = ctx.animate_bool_with_time(resp.id.with("h"), resp.hovered(), 0.12);
            if resp.hovered() {
                ctx.set_cursor_icon(CursorIcon::PointingHand);
            }
            if active {
                painter.rect(
                    rect,
                    CornerRadius::same(10),
                    pal.accent_soft(28),
                    Stroke::new(1.0, pal.accent_soft(72)),
                    StrokeKind::Inside,
                );
                painter.rect(
                    Rect::from_min_size(
                        pos2(rect.left() + 1.0, rect.center().y - 9.0),
                        vec2(3.0, 18.0),
                    ),
                    CornerRadius::same(2),
                    pal.accent_text,
                    Stroke::NONE,
                    StrokeKind::Inside,
                );
            } else if t > 0.01 {
                painter.rect(
                    rect,
                    CornerRadius::same(10),
                    pal.tint(pal.text, (t * 16.0) as u8),
                    Stroke::NONE,
                    StrokeKind::Inside,
                );
            }
            let fg = if active {
                pal.accent_text
            } else {
                mix(pal.text_muted, pal.text, t)
            };
            draw_icon(
                &painter,
                pos2(rect.left() + 28.0, rect.center().y),
                17.0,
                page.icon(),
                fg,
                1.7,
            );
            painter.text(
                pos2(rect.left() + 46.0, rect.center().y),
                Align2::LEFT_CENTER,
                page.label(),
                theme::font_semibold(13.5),
                fg,
            );
            if resp.clicked() {
                nav_clicked = Some(page);
            }
            ny += 46.0;
        }

        // 侧栏底部提示
        painter.text(
            pos2(full.left() + 22.0, full.bottom() - 52.0),
            Align2::LEFT_CENTER,
            "长按鼠标右键呼出面板",
            theme::font_body(11.0),
            pal.text_faint,
        );
        painter.text(
            pos2(full.left() + 22.0, full.bottom() - 32.0),
            Align2::LEFT_CENTER,
            format!("v{} · 纯 Rust + egui", crate::VERSION),
            theme::font_body(10.5),
            pal.text_faint,
        );

        // 右上角窗口按钮：最小化 + 关闭
        let close_rect = Rect::from_min_size(
            pos2(full.right() - PAD - 30.0, full.top() + 22.0),
            vec2(30.0, 30.0),
        );
        let min_rect = Rect::from_min_size(
            pos2(close_rect.left() - 8.0 - 30.0, full.top() + 22.0),
            vec2(30.0, 30.0),
        );
        let min_id = ui.make_persistent_id("manager_minimize");
        let close_id = ui.make_persistent_id("manager_close");
        if window_control_button(ui, &pal, min_rect, Glyph::Minus, min_id, "最小化到任务栏")
        {
            ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
        }
        if window_control_button(
            ui,
            &pal,
            close_rect,
            Glyph::Close,
            close_id,
            "关闭管理面板（Esc）",
        ) {
            self.hide_window();
            return;
        }

        // 拖动管理窗口：左上品牌区与内容区页面标题（按钮左侧）都可以按住拖动
        let drag_brand = Rect::from_min_size(
            pos2(full.left() + 8.0, full.top() + 10.0),
            vec2(SIDEBAR_W - 16.0, 58.0),
        );
        let drag_title = Rect::from_min_size(
            pos2(full.left() + SIDEBAR_W + PAD, full.top() + 8.0),
            vec2(320.0, 60.0),
        );
        let mut start_drag = false;
        for (salt, rect) in [
            ("manager_drag_brand", drag_brand),
            ("manager_drag_title", drag_title),
        ] {
            let resp = ui.interact(rect, ui.make_persistent_id(salt), Sense::click_and_drag());
            if resp.hovered() || resp.dragged() {
                ctx.set_cursor_icon(CursorIcon::Grab);
            }
            if resp.drag_started() {
                start_drag = true;
            }
        }
        if start_drag {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }

        if let Some(page) = nav_clicked {
            // 窗口内切页只刷新设置状态，不清空 AI 输入（清空只发生在重新打开管理面板时）
            self.manager.switch_page(page, &self.secrets);
        }

        // 内容区
        let content = Rect::from_min_max(pos2(side.right(), full.top()), full.right_bottom());
        let current_page = self.manager.page;
        match current_page {
            ManagerPage::AiCreate => {
                let intent = {
                    let registry = self.registry.clone();
                    ui.scope_builder(UiBuilder::new().max_rect(content), |ui| {
                        page_ai(
                            ui,
                            &pal,
                            &self.config,
                            &self.secrets,
                            &mut self.manager,
                            &registry,
                        )
                    })
                    .inner
                };
                self.apply_ai_intent(intent);
            }
            ManagerPage::Settings => {
                let intent = {
                    let root = self.store.root().to_path_buf();
                    ui.scope_builder(UiBuilder::new().max_rect(content), |ui| {
                        page_settings(
                            ui,
                            &pal,
                            &mut self.config,
                            &mut self.manager,
                            &root,
                            self.font_report.cjk_loaded,
                        )
                    })
                    .inner
                };
                self.apply_settings_intent(intent);
            }
        }

        // 导入确认模态框
        if self.manager.confirm_import.is_some() {
            self.ui_import_modal(ui, &pal, full);
        }
    }

    /// 渲染独立的「编辑动作」窗口（右键方格 → 编辑，或 AI 草稿「在编辑器中微调」）。
    pub(super) fn ui_editor(&mut self, ui: &mut Ui) {
        let pal = self.palette;
        let full = ui.max_rect();
        ui.painter().rect_filled(full, 0.0, pal.bg);
        let registry = self.registry.clone();
        let intent = ui
            .scope_builder(UiBuilder::new().max_rect(full), |ui| {
                page_editor(ui, &pal, &self.config, &registry, &mut self.manager)
            })
            .inner;
        self.apply_editor_intent(intent);
    }

    fn apply_editor_intent(&mut self, intent: EditorIntent) {
        if intent.close {
            self.hide_window();
            return;
        }
        if intent.save {
            self.save_action_form();
        }
        if intent.reset {
            self.reset_action_form();
        }
        if intent.delete {
            if let Some(id) = self.manager.form.as_ref().map(|f| f.action.id.clone()) {
                // 直接删除（无确认、无提示、无撤销），删完回到面板
                self.delete_action(&id);
                self.show_panel_again();
            }
        }
        if intent.ai_modify {
            self.start_editor_ai_modify();
        }
    }

    /// 在后台线程调用 DeepSeek，根据当前编辑中的动作 + 修改要求生成修改后的完整动作。
    fn start_editor_ai_modify(&mut self) {
        let Some(form) = self.manager.form.as_ref() else {
            return;
        };
        let current = form.action.clone();
        let instruction = self.manager.edit_ai_prompt.trim().to_owned();
        if instruction.is_empty() {
            self.manager.edit_ai_state =
                AiState::Failed("请先描述想让 AI 怎么修改这个动作".to_owned());
            return;
        }
        let client = match crate::ai::DeepSeekClient::from_config(
            &self.config.settings.deepseek,
            &self.secrets,
        ) {
            Ok(client) => client,
            Err(e) => {
                self.manager.edit_ai_state = AiState::Failed(e.to_string());
                return;
            }
        };
        self.manager.ai_seq = self.manager.ai_seq.wrapping_add(1);
        let seq = self.manager.ai_seq;
        self.manager.edit_ai_state = AiState::Loading { seq };
        let registry = self.registry.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("quicker-ai-edit".to_owned())
            .spawn(move || {
                let result = client.modify_action(&current, &instruction, &registry);
                if tx
                    .send(super::AppEvent::ModifyAiDone { seq, result })
                    .is_err()
                {
                    log::warn!("事件通道已关闭，AI 修改结果丢弃");
                }
                ctx.request_repaint();
            });
        if let Err(e) = spawned {
            self.manager.edit_ai_state = AiState::Failed(format!("无法启动请求线程：{e}"));
        }
    }

    fn save_action_form(&mut self) {
        let Some(form) = self.manager.form.clone() else {
            return;
        };
        match build_action_from_form(&form, &self.registry) {
            Ok(action) => {
                if let Some(idx) = self.config.index_of(&action.id) {
                    self.config.actions[idx] = action.clone();
                } else {
                    if self.config.actions.len() >= self.config.max_actions() {
                        let msg =
                            "面板已满（4×4 共 16 格），无法新增动作，请先删除部分动作".to_owned();
                        self.set_toast(ToastKind::Error, msg.clone());
                        if let Some(f) = self.manager.form.as_mut() {
                            f.error = Some(msg);
                        }
                        return;
                    }
                    self.config.actions.push(action.clone());
                }
                if self.persist() {
                    self.manager.form = Some(ActionForm::from_action(action.clone(), false));
                    self.set_toast(ToastKind::Success, format!("已保存「{}」", action.name));
                }
            }
            Err(msg) => {
                if let Some(f) = self.manager.form.as_mut() {
                    f.error = Some(msg);
                }
            }
        }
    }

    fn reset_action_form(&mut self) {
        let Some(form) = self.manager.form.clone() else {
            return;
        };
        if form.is_new {
            // 未保存的新动作（如 AI 草稿）点「还原」= 放弃草稿并关闭编辑窗口
            self.hide_window();
        } else if let Some(action) = self
            .config
            .actions
            .iter()
            .find(|a| a.id == form.action.id)
            .cloned()
        {
            self.manager.form = Some(ActionForm::from_action(action, false));
        }
    }

    fn apply_ai_intent(&mut self, intent: AiIntent) {
        if intent.reopen_input {
            // 回到输入状态（保留提示词），再点「生成动作」时新结果会直接替换当前草稿
            self.manager.ai_state = AiState::Idle;
            return;
        }
        if intent.goto_settings {
            // 窗口内切到设置页：保留 AI 输入内容与状态，方便填完 Key 回来继续生成
            self.manager
                .switch_page(ManagerPage::Settings, &self.secrets);
            return;
        }
        if intent.generate {
            self.start_ai_generate();
        }
        if intent.save || intent.edit {
            let draft = match &self.manager.ai_state {
                AiState::Ready { draft } => draft.clone(),
                _ => return,
            };
            if intent.save {
                self.save_ai_draft(draft);
            } else {
                // 「在编辑器中微调」：打开独立的编辑窗口（不切页面、不显示动作列表）
                self.open_editor_form(ActionForm::from_action(draft.action, true));
            }
        }
    }

    /// 在后台线程调用 DeepSeek 生成动作草稿。
    pub(super) fn start_ai_generate(&mut self) {
        let prompt = self.manager.ai_prompt.trim().to_owned();
        if prompt.is_empty() {
            self.manager.ai_state = AiState::Failed(AiError::EmptyPrompt.to_string());
            return;
        }
        let client = match crate::ai::DeepSeekClient::from_config(
            &self.config.settings.deepseek,
            &self.secrets,
        ) {
            Ok(client) => client,
            Err(e) => {
                self.manager.ai_state = AiState::Failed(e.to_string());
                return;
            }
        };
        self.manager.ai_seq = self.manager.ai_seq.wrapping_add(1);
        let seq = self.manager.ai_seq;
        self.manager.ai_state = AiState::Loading { seq };

        let registry = self.registry.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("quicker-ai".to_owned())
            .spawn(move || {
                let result = client.generate_action(&prompt, &registry);
                if tx.send(super::AppEvent::AiDone { seq, result }).is_err() {
                    log::warn!("事件通道已关闭，AI 生成结果丢弃");
                }
                ctx.request_repaint();
            });
        if let Err(e) = spawned {
            self.manager.ai_state = AiState::Failed(format!("无法启动请求线程：{e}"));
        }
    }

    fn save_ai_draft(&mut self, draft: ActionDraft) {
        if self.config.actions.len() >= self.config.max_actions() {
            self.set_toast(
                ToastKind::Error,
                "面板已满（4×4 共 16 格），无法添加；请先删除部分动作".to_owned(),
            );
            return;
        }
        let mut action = draft.action;
        if self.config.index_of(&action.id).is_some() {
            action.id = crate::model::next_action_id(&self.config.actions);
        }
        let name = action.name.clone();
        self.config.actions.push(action);
        if self.persist() {
            self.manager.ai_state = AiState::Idle;
            self.set_toast(ToastKind::Success, format!("已添加到面板：「{name}」"));
        }
    }

    fn apply_settings_intent(&mut self, intent: SettingsIntent) {
        if let Some(err) = intent.error {
            self.set_toast(ToastKind::Error, err);
        }
        if intent.long_press_changed {
            let ms = self.config.settings.long_press_ms;
            self.watcher.set_threshold(ms);
            crate::helper::set_threshold(ms);
        }
        if intent.theme_changed {
            self.apply_theme();
        }
        if intent.persist {
            self.persist();
        }
        if intent.toggle_autostart {
            self.apply_autostart_toggle();
        }
        if intent.save_ai {
            self.save_ai_settings();
        }
        if intent.export {
            self.export_config_flow();
        }
        if intent.import {
            self.import_config_flow();
        }
        if intent.open_dir {
            if let Err(e) = self.store.ensure_dirs() {
                self.set_toast(ToastKind::Error, format!("无法创建配置目录：{e}"));
            } else if let Err(e) = open::that(self.store.root()) {
                self.set_toast(ToastKind::Error, format!("无法打开配置目录：{e}"));
            }
        }
        if intent.quit {
            self.ctx
                .send_viewport_cmd(eframe::egui::ViewportCommand::Close);
        }
    }

    /// 应用设置页「开机自动启动」开关：写入 / 删除 HKCU Run 启动项，并用注册表实际状态回写开关。
    fn apply_autostart_toggle(&mut self) {
        let want = self.manager.autostart;
        let exe = match crate::autostart::current_exe() {
            Ok(exe) => exe,
            Err(e) => {
                self.manager.autostart = false;
                self.set_toast(ToastKind::Error, format!("设置开机自动启动失败：{e}"));
                return;
            }
        };
        let result = if want {
            crate::autostart::enable(&exe)
        } else {
            crate::autostart::disable()
        };
        let actual = crate::autostart::is_enabled(&exe);
        self.manager.autostart = actual;
        match result {
            Ok(()) if actual == want => {
                let msg = if want {
                    "已开启开机自动启动（下次登录 Windows 生效）"
                } else {
                    "已关闭开机自动启动"
                };
                self.set_toast(ToastKind::Success, msg.to_owned());
            }
            Ok(()) => {
                self.set_toast(
                    ToastKind::Error,
                    "启动项写入后校验不一致，请检查系统安全软件是否拦截了注册表修改".to_owned(),
                );
            }
            Err(e) => {
                self.set_toast(ToastKind::Error, format!("设置开机自动启动失败：{e}"));
            }
        }
    }

    fn save_ai_settings(&mut self) {
        let base = self.config.settings.deepseek.base_url.trim().to_owned();
        let lower = base.to_ascii_lowercase();
        if !(lower.starts_with("http://") || lower.starts_with("https://")) {
            self.set_toast(
                ToastKind::Error,
                "Base URL 需以 http:// 或 https:// 开头".to_owned(),
            );
            return;
        }
        // 模型固定为 deepseek-flash（旧配置里其它模型名会被统一迁移）
        self.config.settings.deepseek = DeepSeekConfig {
            base_url: base,
            model: crate::model::DEEPSEEK_MODEL.to_owned(),
        };
        self.secrets.deepseek_api_key = self.manager.key_draft.trim().to_owned();
        match self.store.save_secrets(&self.secrets) {
            Ok(()) => {
                self.manager.key_draft = self.secrets.deepseek_api_key.clone();
                if self.persist() {
                    self.set_toast(ToastKind::Success, "AI 设置已保存".to_owned());
                }
            }
            Err(e) => {
                self.set_toast(ToastKind::Error, format!("保存密钥失败：{e}"));
            }
        }
    }

    fn export_config_flow(&mut self) {
        let picked = rfd::FileDialog::new()
            .set_title("导出配置")
            .set_file_name("quicker-panel-config.json")
            .add_filter("JSON 配置", &["json"])
            .save_file();
        let Some(mut path) = picked else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension("json");
        }
        match self.store.export_to(&self.config, &path) {
            Ok(()) => self.set_toast(
                ToastKind::Success,
                format!("配置已导出：{}", path.display()),
            ),
            Err(e) => self.set_toast(ToastKind::Error, format!("导出失败：{e}")),
        }
    }

    fn import_config_flow(&mut self) {
        let picked = rfd::FileDialog::new()
            .set_title("导入配置")
            .add_filter("JSON 配置", &["json"])
            .pick_file();
        let Some(path) = picked else {
            return;
        };
        match self.store.import_from(&path) {
            Ok(cfg) => {
                self.manager.confirm_import = Some(cfg);
            }
            Err(e) => self.set_toast(ToastKind::Error, format!("导入失败：{e}")),
        }
    }

    fn apply_import(&mut self, mut cfg: Config) {
        cfg.normalize();
        self.config = cfg;
        self.manager.confirm_import = None;
        self.manager.ai_state = AiState::Idle;
        self.watcher
            .set_threshold(self.config.settings.long_press_ms);
        self.apply_theme();
        self.manager.form = None;
        if self.persist() {
            self.set_toast(
                ToastKind::Success,
                format!("配置已导入：共 {} 个动作", self.config.actions.len()),
            );
        }
    }

    fn ui_import_modal(&mut self, ui: &mut Ui, pal: &Palette, full: Rect) {
        let Some(cfg) = self.manager.confirm_import.clone() else {
            return;
        };
        let ctx = ui.ctx().clone();
        ui.painter().rect_filled(full, 0.0, pal.scrim);

        let w = 440.0;
        let pos = pos2(full.center().x - w / 2.0, full.center().y - 110.0);
        let mut confirm = false;
        let mut cancel = false;

        Area::new(Id::unique("import_confirm_modal"))
            .order(Order::Foreground)
            .fixed_pos(pos)
            .show(&ctx, |ui| {
                Frame::new()
                    .fill(pal.surface)
                    .stroke(Stroke::new(1.0, pal.border_strong))
                    .corner_radius(16)
                    .inner_margin(Margin::same(20))
                    .shadow(Shadow {
                        offset: [0, 14],
                        blur: 36,
                        spread: 0,
                        color: pal.shadow,
                    })
                    .show(ui, |ui| {
                        ui.set_width(w - 40.0);
                        ui.spacing_mut().item_spacing = vec2(8.0, 10.0);
                        ui.horizontal(|ui| {
                            let (r, p) = ui.allocate_painter(vec2(20.0, 20.0), Sense::hover());
                            draw_icon(&p, r.rect.center(), 19.0, Glyph::Alert, pal.warning, 1.8);
                            ui.label(
                                RichText::new("导入并覆盖当前配置？")
                                    .font(theme::font_semibold(15.0))
                                    .color(pal.text),
                            );
                        });
                        let theme_label = cfg.settings.theme.label();
                        ui.add(
                            Label::new(
                                RichText::new(format!(
                                    "将导入 {} 个动作（{} 主题）。当前的全部动作与设置会被替换，此操作不可撤销。",
                                    cfg.actions.len(),
                                    theme_label
                                ))
                                .font(theme::font_body(12.5))
                                .color(pal.text_muted),
                            )
                            .wrap(),
                        );
                        ui.add_space(6.0);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if widgets::button(ui, pal, "确认导入", Some(Glyph::Check), ButtonKind::Primary).clicked() {
                                confirm = true;
                            }
                            if widgets::button(ui, pal, "取消", None, ButtonKind::Secondary).clicked() {
                                cancel = true;
                            }
                        });
                    });
            });

        if confirm {
            self.apply_import(cfg);
        } else if cancel {
            self.manager.confirm_import = None;
        }
    }
}

// ===========================================================================
// 页面意图
// ===========================================================================

#[derive(Debug, Default)]
struct EditorIntent {
    save: bool,
    reset: bool,
    delete: bool,
    close: bool,
    ai_modify: bool,
}

#[derive(Debug, Default)]
struct AiIntent {
    generate: bool,
    save: bool,
    edit: bool,
    goto_settings: bool,
    /// 从结果卡片点「修改描述」：回到输入状态，保留提示词以便调整后重新生成。
    reopen_input: bool,
}

#[derive(Debug, Default)]
struct SettingsIntent {
    error: Option<String>,
    save_ai: bool,
    export: bool,
    import: bool,
    open_dir: bool,
    quit: bool,
    theme_changed: bool,
    long_press_changed: bool,
    toggle_autostart: bool,
    persist: bool,
}

// ===========================================================================
// 通用页面骨架
// ===========================================================================

fn content_inner(full: Rect) -> Rect {
    Rect::from_min_max(
        pos2(full.left() + PAD, full.top()),
        pos2(full.right() - PAD, full.bottom()),
    )
}

fn header_rect(inner: Rect) -> Rect {
    Rect::from_min_size(
        pos2(inner.left(), inner.top() + 14.0),
        vec2(inner.width(), 52.0),
    )
}

fn body_rect(full: Rect, inner: Rect) -> Rect {
    Rect::from_min_max(
        pos2(inner.left(), full.top() + HEADER_AREA),
        pos2(inner.right(), full.bottom() - 18.0),
    )
}

/// 绘制页面标题与副标题；副标题按 `reserve_right`（右侧按钮 / 关闭按钮占用的宽度）
/// 截断并加省略号，避免与右上角操作按钮重叠遮挡。
fn paint_page_header(
    ui: &Ui,
    pal: &Palette,
    rect: Rect,
    title: &str,
    subtitle: &str,
    reserve_right: f32,
) {
    let p = ui.painter();
    p.text(
        pos2(rect.left(), rect.top() + 16.0),
        Align2::LEFT_CENTER,
        title,
        theme::font_bold(21.0),
        pal.text,
    );
    let sub_font = theme::font_body(12.0);
    let max_w = (rect.width() - reserve_right).max(80.0);
    let fitted = icons::fit_text(p, subtitle, sub_font.clone(), max_w);
    p.text(
        pos2(rect.left(), rect.top() + 42.0),
        Align2::LEFT_CENTER,
        fitted,
        sub_font,
        pal.text_muted,
    );
}

/// 自绘窗口控制按钮（右上角的最小化 / 关闭）；返回是否被点击。
fn window_control_button(
    ui: &mut Ui,
    pal: &Palette,
    rect: Rect,
    glyph: Glyph,
    id: Id,
    tooltip: &str,
) -> bool {
    let ctx = ui.ctx().clone();
    let resp = ui.interact(rect, id, Sense::click()).on_hover_text(tooltip);
    let t = ctx.animate_bool_with_time(resp.id.with("h"), resp.hovered(), 0.12);
    if resp.hovered() {
        ctx.set_cursor_icon(CursorIcon::PointingHand);
    }
    let p = ui.painter();
    p.rect(
        rect,
        CornerRadius::same(9),
        pal.tint(pal.text, (t * 24.0) as u8),
        Stroke::NONE,
        StrokeKind::Inside,
    );
    draw_icon(
        p,
        rect.center(),
        15.0,
        glyph,
        mix(pal.text_muted, pal.text, t),
        1.7,
    );
    resp.clicked()
}

/// 页面之间的通用滚动容器。
fn page_scroll<R>(ui: &mut Ui, body: Rect, salt: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
        ScrollArea::vertical()
            .id_salt(salt)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 10.0);
                add(ui)
            })
            .inner
    })
    .inner
}

fn hint_text(ui: &mut Ui, pal: &Palette, text: &str) {
    ui.add(
        Label::new(
            RichText::new(text)
                .font(theme::font_body(11.5))
                .color(pal.text_faint),
        )
        .wrap(),
    );
}

fn field_label(ui: &mut Ui, pal: &Palette, label: &str, required: bool) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(
            RichText::new(label)
                .font(theme::font_semibold(12.0))
                .color(pal.text_muted),
        );
        if required {
            ui.label(
                RichText::new("必填")
                    .font(theme::font_body(10.5))
                    .color(pal.danger_text),
            );
        }
    });
}

// ===========================================================================
// 独立「编辑动作」窗口
// ===========================================================================

/// 独立的「编辑动作」窗口（右键方格 → 编辑，或 AI 草稿的「在编辑器中微调」）：
/// 标题、副标题、关闭按钮、可拖动标题区与可滚动的动作编辑表单。
fn page_editor(
    ui: &mut Ui,
    pal: &Palette,
    config: &Config,
    registry: &PluginRegistry,
    manager: &mut ManagerUi,
) -> EditorIntent {
    let mut intent = EditorIntent::default();
    let ctx = ui.ctx().clone();
    let full = ui.max_rect();
    let inner = content_inner(full);
    let header = header_rect(inner);
    let subtitle = match manager.form.as_ref() {
        Some(form) if !form.action.name.trim().is_empty() => format!(
            "修改「{}」的名称、图标、说明与执行步骤，保存后立即生效",
            form.action.name.trim()
        ),
        _ => "修改名称、图标、说明与执行步骤，保存后立即生效".to_owned(),
    };
    paint_page_header(ui, pal, header, "编辑动作", &subtitle, 84.0);

    // 右上角窗口按钮：最小化 + 关闭（与主管理面板同一位置与样式）
    let close_rect = Rect::from_min_size(
        pos2(full.right() - PAD - 30.0, full.top() + 22.0),
        vec2(30.0, 30.0),
    );
    let min_rect = Rect::from_min_size(
        pos2(close_rect.left() - 8.0 - 30.0, full.top() + 22.0),
        vec2(30.0, 30.0),
    );
    let min_id = ui.make_persistent_id("editor_minimize");
    let close_id = ui.make_persistent_id("editor_close");
    if window_control_button(ui, pal, min_rect, Glyph::Minus, min_id, "最小化到任务栏") {
        ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
    }
    if window_control_button(
        ui,
        pal,
        close_rect,
        Glyph::Close,
        close_id,
        "关闭编辑窗口（Esc）",
    ) {
        intent.close = true;
    }

    // 拖动：标题区（最小化按钮左侧）
    let drag_rect = Rect::from_min_max(
        pos2(full.left() + 8.0, full.top() + 8.0),
        pos2(min_rect.left() - 6.0, full.top() + HEADER_AREA - 6.0),
    );
    let drag_resp = ui.interact(
        drag_rect,
        ui.make_persistent_id("editor_drag"),
        Sense::click_and_drag(),
    );
    if drag_resp.hovered() || drag_resp.dragged() {
        ctx.set_cursor_icon(CursorIcon::Grab);
    }
    if drag_resp.drag_started() {
        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
    }

    let body = body_rect(full, inner);
    ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
        ScrollArea::vertical()
            .id_salt("action_editor")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                let Some(form) = manager.form.as_mut() else {
                    ui.add_space(20.0);
                    widgets::empty_state(
                        ui,
                        pal,
                        Glyph::Pencil,
                        "没有正在编辑的动作",
                        "右键点击面板方格选择「编辑」，或用 AI 生成组合动作后选择「在编辑器中微调」",
                    );
                    return;
                };

                let dirty = form.is_new
                    || config
                        .actions
                        .iter()
                        .find(|a| a.id == form.action.id)
                        .is_none_or(|a| a != &form.action);

                // 名称 + 未保存标记
                ui.horizontal(|ui| {
                    field_label(ui, pal, "动作名称", true);
                    if dirty {
                        widgets::badge(
                            ui,
                            pal,
                            if form.is_new { "新动作 · 未保存" } else { "有未保存修改" },
                            pal.warning,
                            pal.tint(pal.warning, 24),
                        );
                    }
                });
                widgets::text_input(
                    ui,
                    pal,
                    Id::unique(("form_name", form.action.id.as_str())),
                    &mut form.action.name,
                    "例如：打开工作环境",
                    ui.available_width(),
                );

                field_label(ui, pal, "一句话说明", false);
                widgets::text_input(
                    ui,
                    pal,
                    Id::unique(("form_desc", form.action.id.as_str())),
                    &mut form.action.description,
                    "可选：说明这个动作做什么，鼠标悬停方格时显示",
                    ui.available_width(),
                );

                // AI 按当前动作修改：结果直接替换下面表单内容（可继续手动调整后保存）
                editor_ai_card(
                    ui,
                    pal,
                    &mut manager.edit_ai_prompt,
                    &mut manager.edit_ai_state,
                    &mut intent,
                );

                // 图标 & 强调色
                widgets::inset_frame(pal, 12).show(ui, |ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    field_label(ui, pal, "图标", false);
                    ui.horizontal_wrapped(|ui| {
                        for icon in IconId::ALL {
                            let selected =
                                form.action.icon_image.is_none() && form.action.icon == icon;
                            if icon_choice(ui, pal, icon, selected) {
                                form.action.icon = icon;
                                // 选择内置矢量图标即视为放弃自定义软件图标
                                form.action.icon_image = None;
                            }
                        }
                    });
                    // 软件自带图标：已有时可清除；没有时可为含「启动程序」步骤的动作提取
                    if form.action.icon_image.is_some() {
                        ui.horizontal(|ui| {
                            let (preview, _) =
                                ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
                            if let Some(texture) = icons::action_bitmap(ui.ctx(), &form.action) {
                                icons::paint_bitmap(ui.painter(), preview.center(), 18.0, &texture);
                            }
                            ui.label(
                                RichText::new("正在使用软件自带图标")
                                    .font(theme::font_body(11.5))
                                    .color(pal.text_muted),
                            );
                            if widgets::chip(ui, pal, "改用矢量图标", false).clicked() {
                                form.action.icon_image = None;
                            }
                        });
                    } else if let Some(target) = crate::icon::launch_target(&form.action) {
                        if target.is_file()
                            && widgets::chip(ui, pal, "使用软件自带图标", false).clicked()
                        {
                            match crate::icon::attach_program_icon(&mut form.action, &target) {
                                Ok(()) => form.error = None,
                                Err(e) => form.error = Some(format!("提取软件图标失败：{e}")),
                            }
                        }
                    }
                    ui.add_space(4.0);
                    field_label(ui, pal, "强调色", false);
                    ui.horizontal(|ui| {
                        for accent in Accent::ALL {
                            let selected = form.action.color == accent;
                            if color_swatch(ui, pal, accent, selected) {
                                form.action.color = accent;
                            }
                        }
                        ui.add_space(4.0);
                        let set = accent_colors(form.action.color, pal);
                        let icon_label = if form.action.icon_image.is_some() {
                            "软件图标"
                        } else {
                            form.action.icon.label()
                        };
                        ui.label(
                            RichText::new(format!(
                                "{} · {}",
                                form.action.color.label(),
                                icon_label
                            ))
                            .font(theme::font_body(11.5))
                            .color(set.text),
                        );
                    });
                });

                // 步骤标题 + 添加步骤
                ui.add_space(2.0);
                let mut pick_plugin: Option<String> = None;
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("执行步骤")
                            .font(theme::font_semibold(14.0))
                            .color(pal.text),
                    );
                    ui.label(
                        RichText::new(format!("· 按顺序执行，共 {} 步", form.action.steps.len()))
                            .font(theme::font_body(11.5))
                            .color(pal.text_faint),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ComboBox::from_id_salt("add_step_combo")
                            .selected_text(
                                RichText::new("＋ 添加步骤")
                                    .font(theme::font_semibold(12.0))
                                    .color(pal.accent_text),
                            )
                            .width(132.0)
                            .height(plugin_combo_height(registry))
                            .show_ui(ui, |ui| {
                                for plugin in registry.all() {
                                    if ui
                                        .selectable_label(
                                            false,
                                            format!("{} · {}", plugin.name(), plugin.id()),
                                        )
                                        .clicked()
                                    {
                                        pick_plugin = Some(plugin.id().to_owned());
                                    }
                                }
                            });
                    });
                });
                if let Some(pid) = pick_plugin {
                    if let Some(plugin) = registry.get(&pid) {
                        form.action
                            .steps
                            .push(Step::new(pid, default_params(&plugin.params())));
                        form.delay_texts.push("0".to_owned());
                        form.error = None;
                    }
                }

                if form.action.steps.is_empty() {
                    widgets::banner(
                        ui,
                        pal,
                        BannerKind::Info,
                        "这个动作还没有步骤：点击右上角「＋ 添加步骤」，从内置插件（启动程序 / 打开路径 / 执行命令 / 读取剪贴板 / 读取选中文本 / 等待 / HTTP 请求 / 框选截图 / 上传文件）或外部插件里选择。",
                    );
                }

                let mut move_up: Option<usize> = None;
                let mut move_down: Option<usize> = None;
                let mut remove: Option<usize> = None;
                let step_count = form.action.steps.len();
                for i in 0..step_count {
                    let step = &mut form.action.steps[i];
                    let delay_text = &mut form.delay_texts[i];
                    widgets::inset_frame(pal, 12).show(ui, |ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);

                        // 第 1 行：序号 + 插件选择 + 排序 / 删除
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
                            ui.painter()
                                .circle_filled(r.center(), 12.0, pal.accent_soft(36));
                            ui.painter().text(
                                r.center(),
                                Align2::CENTER_CENTER,
                                (i + 1).to_string(),
                                theme::font_semibold(11.5),
                                pal.accent_text,
                            );
                            let known = registry.get(&step.plugin);
                            let current_name = known
                                .as_ref()
                                .map_or_else(|| format!("未知插件 {}", step.plugin), |p| p.name().to_owned());
                            let mut new_plugin: Option<String> = None;
                            ComboBox::from_id_salt(("step_plugin", i))
                                .selected_text(
                                    RichText::new(current_name)
                                        .font(theme::font_body(12.5))
                                        .color(if known.is_some() { pal.text } else { pal.danger_text }),
                                )
                                .width(150.0)
                                .height(plugin_combo_height(registry))
                                .show_ui(ui, |ui| {
                                    for plugin in registry.all() {
                                        let sel = plugin.id() == step.plugin;
                                        if ui
                                            .selectable_label(
                                                sel,
                                                format!("{} · {}", plugin.name(), plugin.id()),
                                            )
                                            .clicked()
                                            && !sel
                                        {
                                            new_plugin = Some(plugin.id().to_owned());
                                        }
                                    }
                                });
                            if let Some(pid) = new_plugin {
                                if let Some(plugin) = registry.get(&pid) {
                                    step.plugin = pid;
                                    step.params = default_params(&plugin.params());
                                }
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if widgets::icon_button(ui, pal, Glyph::Trash, 28.0, "删除此步骤", ButtonKind::Danger).clicked() {
                                    remove = Some(i);
                                }
                                if widgets::icon_button(ui, pal, Glyph::ArrowDown, 28.0, "下移", ButtonKind::Ghost).clicked() {
                                    move_down = Some(i);
                                }
                                if widgets::icon_button(ui, pal, Glyph::ArrowUp, 28.0, "上移", ButtonKind::Ghost).clicked() {
                                    move_up = Some(i);
                                }
                            });
                        });

                        // 第 2 行：延迟 + 失败继续
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("执行前延迟")
                                    .font(theme::font_body(11.5))
                                    .color(pal.text_muted),
                            );
                            widgets::text_input(
                                ui,
                                pal,
                                ui.make_persistent_id(("step_delay", i)),
                                delay_text,
                                "0",
                                64.0,
                            );
                            ui.label(
                                RichText::new("ms")
                                    .font(theme::font_body(11.5))
                                    .color(pal.text_faint),
                            );
                            ui.add_space(8.0);
                            ui.checkbox(
                                &mut step.continue_on_error,
                                RichText::new("失败仍继续")
                                    .font(theme::font_body(12.0))
                                    .color(pal.text_muted),
                            );
                        });

                        // 参数表单
                        match registry.get(&step.plugin) {
                            None => {
                                widgets::banner(
                                    ui,
                                    pal,
                                    BannerKind::Error,
                                    &format!(
                                        "未知插件 `{}`：可能来自某个已移除的外部插件清单，请在上方改选可用插件。",
                                        step.plugin
                                    ),
                                );
                            }
                            Some(plugin) => {
                                for spec in plugin.params() {
                                    param_field(ui, pal, &spec, i, &mut step.params);
                                }
                            }
                        }
                    });
                }

                if let Some(i) = remove {
                    remove_step(form, i);
                }
                if let Some(i) = move_up {
                    if i > 0 {
                        form.action.steps.swap(i, i - 1);
                        form.delay_texts.swap(i, i - 1);
                    }
                }
                if let Some(i) = move_down {
                    if i + 1 < form.action.steps.len() {
                        form.action.steps.swap(i, i + 1);
                        form.delay_texts.swap(i, i + 1);
                    }
                }

                if let Some(err) = &form.error {
                    widgets::banner(ui, pal, BannerKind::Error, err);
                }

                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    if widgets::button(
                        ui,
                        pal,
                        if form.is_new { "保存新动作" } else { "保存修改" },
                        Some(Glyph::Check),
                        ButtonKind::Primary,
                    )
                    .clicked()
                    {
                        intent.save = true;
                    }
                    if widgets::button(ui, pal, "还原", Some(Glyph::Refresh), ButtonKind::Ghost).clicked() {
                        intent.reset = true;
                    }
                    if !form.is_new {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if widgets::button(ui, pal, "删除动作", Some(Glyph::Trash), ButtonKind::Danger).clicked() {
                                intent.delete = true;
                            }
                        });
                    }
                });
                ui.add_space(8.0);
            });
    });

    intent
}

fn remove_step(form: &mut ActionForm, i: usize) {
    if i < form.action.steps.len() {
        form.action.steps.remove(i);
    }
    if i < form.delay_texts.len() {
        form.delay_texts.remove(i);
    }
}

/// 编辑窗口里的「AI 修改当前动作」卡片：输入要求 → 后台请求 → 结果直接替换表单内容。
fn editor_ai_card(
    ui: &mut Ui,
    pal: &Palette,
    prompt: &mut String,
    state: &mut AiState,
    intent: &mut EditorIntent,
) {
    widgets::inset_frame(pal, 12).show(ui, |ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
        ui.horizontal(|ui| {
            let (r, p) = ui.allocate_painter(vec2(18.0, 18.0), Sense::hover());
            draw_icon(
                &p,
                r.rect.center(),
                16.0,
                Glyph::Sparkles,
                pal.accent_text,
                1.7,
            );
            ui.label(
                RichText::new("AI 修改当前动作")
                    .font(theme::font_semibold(13.0))
                    .color(pal.text),
            );
            ui.label(
                RichText::new("根据当前动作内容修改，结果直接替换下方表单，保存后生效")
                    .font(theme::font_body(11.0))
                    .color(pal.text_faint),
            );
        });
        let width = ui.available_width().max(120.0);
        widgets::text_area(
            ui,
            pal,
            Id::unique("editor_ai_prompt"),
            prompt,
            "例如：把等待时间改成 1 秒，并在最后打开 B 站；或追加一步打开文件夹",
            width,
            2,
        );
        let loading = matches!(state, AiState::Loading { .. });
        ui.horizontal(|ui| {
            if loading {
                let _spin = widgets::spinner(ui, pal, 18.0);
                ui.label(
                    RichText::new("AI 正在根据当前动作修改…")
                        .font(theme::font_body(12.5))
                        .color(pal.text_muted),
                );
            } else if widgets::button_ex(
                ui,
                pal,
                !prompt.trim().is_empty(),
                "AI 修改",
                Some(Glyph::Sparkles),
                ButtonKind::Primary,
            )
            .clicked()
            {
                intent.ai_modify = true;
            }
        });
        if let AiState::Failed(msg) = state {
            widgets::banner(ui, pal, BannerKind::Error, msg);
        }
    });
}

fn icon_choice(ui: &mut Ui, pal: &Palette, icon: IconId, selected: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(34.0, 34.0), Sense::click());
    let t = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("h"), resp.hovered(), 0.12);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let bg = if selected {
        pal.accent_soft(40)
    } else {
        mix(pal.surface_raised, pal.surface_hover, t)
    };
    let border = if selected {
        pal.accent_soft(130)
    } else {
        mix(pal.border, pal.border_strong, t)
    };
    let fg = if selected {
        pal.accent_text
    } else {
        mix(pal.text_muted, pal.text, t)
    };
    let p = ui.painter();
    p.rect(
        rect.shrink(0.5),
        CornerRadius::same(9),
        bg,
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    draw_icon(
        p,
        rect.center(),
        17.0,
        Glyph::from_action_icon(icon),
        fg,
        1.7,
    );
    resp.clone().on_hover_text(icon.label());
    resp.clicked()
}

fn color_swatch(ui: &mut Ui, pal: &Palette, accent: Accent, selected: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::click());
    let t = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("h"), resp.hovered(), 0.12);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let set = accent_colors(accent, pal);
    let p = ui.painter();
    let center = rect.center();
    if selected || t > 0.01 {
        p.circle_stroke(
            center,
            13.5,
            Stroke::new(
                1.5,
                if selected {
                    pal.text
                } else {
                    pal.fade(pal.text, t)
                },
            ),
        );
    }
    p.circle_filled(center, 9.5, set.swatch);
    if selected {
        let check_color = if accent == Accent::Amber && !pal.is_dark {
            Color32::from_rgb(0x1C, 0x12, 0x04)
        } else {
            Color32::from_rgb(0xFF, 0xFF, 0xFF)
        };
        draw_icon(p, center, 11.0, Glyph::Check, check_color, 2.2);
    }
    resp.clone().on_hover_text(accent.label());
    resp.clicked()
}

fn param_field(
    ui: &mut Ui,
    pal: &Palette,
    spec: &ParamSpec,
    step_index: usize,
    params: &mut Value,
) {
    let key = spec.key.as_str();
    let label = if spec.label.is_empty() {
        key
    } else {
        spec.label.as_str()
    };
    let param_id = ui.make_persistent_id(("step_param", step_index, key));
    match spec.kind {
        ParamKind::Bool => {
            let mut checked = param_bool(params, key).unwrap_or(false);
            if ui
                .checkbox(
                    &mut checked,
                    RichText::new(label)
                        .font(theme::font_body(12.5))
                        .color(pal.text),
                )
                .changed()
            {
                set_param_value(params, key, Value::Bool(checked));
            }
            if !spec.help.is_empty() {
                hint_text(ui, pal, &spec.help);
            }
        }
        ParamKind::Number => {
            field_label(ui, pal, label, spec.required);
            let mut text = param_str(params, key);
            let resp = widgets::text_input(ui, pal, param_id, &mut text, &spec.placeholder, 120.0);
            if resp.changed() {
                set_param_string(params, key, &text);
            }
            if !spec.help.is_empty() {
                hint_text(ui, pal, &spec.help);
            }
        }
        ParamKind::Path => {
            field_label(ui, pal, label, spec.required);
            let mut text = param_str(params, key);
            let picked = ui
                .horizontal(|ui| {
                    let width = (ui.available_width() - 84.0).max(140.0);
                    let resp =
                        widgets::text_input(ui, pal, param_id, &mut text, &spec.placeholder, width);
                    if resp.changed() {
                        set_param_string(params, key, &text);
                    }
                    widgets::button(ui, pal, "浏览…", Some(Glyph::Folder), ButtonKind::Secondary)
                        .clicked()
                })
                .inner;
            if picked {
                if let Some(path) = rfd::FileDialog::new()
                    .set_title(format!("选择{label}"))
                    .pick_file()
                {
                    set_param_string(params, key, &path.to_string_lossy());
                }
            }
            if !spec.help.is_empty() {
                hint_text(ui, pal, &spec.help);
            }
        }
        ParamKind::Text | ParamKind::Url => {
            field_label(ui, pal, label, spec.required);
            let mut text = param_str(params, key);
            let width = ui.available_width().max(120.0);
            let resp = widgets::text_input(ui, pal, param_id, &mut text, &spec.placeholder, width);
            if resp.changed() {
                set_param_string(params, key, &text);
            }
            if !spec.help.is_empty() {
                hint_text(ui, pal, &spec.help);
            }
        }
    }
}

// ===========================================================================
// AI 新建页面
// ===========================================================================

fn page_ai(
    ui: &mut Ui,
    pal: &Palette,
    config: &Config,
    secrets: &Secrets,
    manager: &mut ManagerUi,
    registry: &PluginRegistry,
) -> AiIntent {
    let mut intent = AiIntent::default();
    let full = ui.max_rect();
    let inner = content_inner(full);
    let header = header_rect(inner);
    paint_page_header(
        ui,
        pal,
        header,
        "新建组合动作",
        "用一句话描述需求，DeepSeek 拆成有序步骤并自动校验参数",
        // 右上角最小化 + 关闭两个按钮（30 + 8 + 30）+ 边距
        84.0,
    );

    let body = body_rect(full, inner);
    page_scroll(ui, body, "ai_page_scroll", |ui| {
        // API 状态条
        let ready = resolve_api_key(secrets).is_some();
        if ready {
            status_row(
                ui,
                pal,
                Glyph::Check,
                pal.success,
                &format!("DeepSeek 已就绪 · 模型 {}", config.settings.deepseek.model),
                None,
            );
        } else if status_row(
            ui,
            pal,
            Glyph::Alert,
            pal.warning,
            "尚未配置 DeepSeek API Key，生成动作前需要先填写",
            Some("去设置"),
        ) {
            intent.goto_settings = true;
        }

        // 已有生成结果时，结果卡片直接替换输入区域（点「修改描述」可回到输入状态）
        if let AiState::Ready { draft } = &manager.ai_state {
            draft_card_ui(ui, pal, draft, registry, &mut intent);
        } else {
            // 输入卡片
            widgets::card_frame(pal, 14).show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                ui.label(
                    RichText::new("描述你想一键完成的事")
                        .font(theme::font_semibold(13.0))
                        .color(pal.text),
                );
                let width = ui.available_width().max(120.0);
                let _prompt_resp = widgets::text_area(
                    ui,
                    pal,
                    Id::unique("ai_prompt"),
                    &mut manager.ai_prompt,
                    "例如：打开工作环境——启动 VS Code 打开 D:\\work，再打开公司内网",
                    width,
                    4,
                );
                ui.label(
                    RichText::new("试试这些")
                        .font(theme::font_body(11.5))
                        .color(pal.text_faint),
                );
                ui.horizontal_wrapped(|ui| {
                    for example in AI_EXAMPLES {
                        if widgets::chip(ui, pal, example, false).clicked() {
                            manager.ai_prompt = example.to_owned();
                        }
                    }
                });
                ui.add_space(2.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let loading = matches!(manager.ai_state, AiState::Loading { .. });
                    if loading {
                        let _spin = widgets::spinner(ui, pal, 18.0);
                        ui.label(
                            RichText::new("正在生成…")
                                .font(theme::font_body(12.5))
                                .color(pal.text_muted),
                        );
                    } else if widgets::button_ex(
                        ui,
                        pal,
                        !manager.ai_prompt.trim().is_empty(),
                        "生成动作",
                        Some(Glyph::Sparkles),
                        ButtonKind::Primary,
                    )
                    .clicked()
                    {
                        intent.generate = true;
                    }
                });
            });

            match &manager.ai_state {
                AiState::Idle | AiState::Ready { .. } => {}
                AiState::Loading { .. } => {
                    widgets::card_frame(pal, 14).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let _spin = widgets::spinner(ui, pal, 20.0);
                            ui.label(
                                RichText::new("正在请求 DeepSeek 生成动作，通常需要 3~15 秒…")
                                    .font(theme::font_body(12.5))
                                    .color(pal.text_muted),
                            );
                        });
                    });
                }
                AiState::Failed(msg) => {
                    widgets::banner(ui, pal, BannerKind::Error, msg);
                    if widgets::button(ui, pal, "重试", Some(Glyph::Refresh), ButtonKind::Secondary)
                        .clicked()
                    {
                        intent.generate = true;
                    }
                }
            }
        }
    });

    intent
}

fn status_row(
    ui: &mut Ui,
    pal: &Palette,
    glyph: Glyph,
    color: Color32,
    text: &str,
    action: Option<&str>,
) -> bool {
    let mut clicked = false;
    Frame::new()
        .fill(pal.surface)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(12)
        .inner_margin(Margin::symmetric(14, 9))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                let (r, p) = ui.allocate_painter(vec2(16.0, 18.0), Sense::hover());
                draw_icon(&p, r.rect.center(), 16.0, glyph, color, 1.8);
                ui.label(
                    RichText::new(text)
                        .font(theme::font_body(12.5))
                        .color(pal.text),
                );
                if let Some(label) = action {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::button(ui, pal, label, None, ButtonKind::Soft).clicked() {
                            clicked = true;
                        }
                    });
                }
            });
        });
    clicked
}

fn draft_card_ui(
    ui: &mut Ui,
    pal: &Palette,
    draft: &ActionDraft,
    registry: &PluginRegistry,
    intent: &mut AiIntent,
) {
    let action = &draft.action;
    let accent = accent_colors(action.color, pal);
    widgets::card_frame(pal, 16).show(ui, |ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 10.0);

        // 头部：图标 + 名称 + 描述
        ui.horizontal(|ui| {
            let (chip, _) = ui.allocate_exact_size(vec2(44.0, 44.0), Sense::hover());
            ui.painter().rect(
                chip,
                CornerRadius::same(12),
                accent.soft,
                Stroke::new(1.0, accent.border),
                StrokeKind::Inside,
            );
            if let Some(texture) = icons::action_bitmap(ui.ctx(), action) {
                icons::paint_bitmap(ui.painter(), chip.center(), 26.0, &texture);
            } else {
                draw_icon(
                    ui.painter(),
                    chip.center(),
                    22.0,
                    Glyph::from_action_icon(action.icon),
                    accent.text,
                    1.8,
                );
            }
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 2.0);
                ui.label(
                    RichText::new(&action.name)
                        .font(theme::font_bold(17.0))
                        .color(pal.text),
                );
                if !action.description.is_empty() {
                    ui.label(
                        RichText::new(&action.description)
                            .font(theme::font_body(12.0))
                            .color(pal.text_muted),
                    );
                }
            });
        });

        if !draft.explanation.is_empty() {
            Frame::new()
                .fill(pal.accent_soft(22))
                .corner_radius(10)
                .inner_margin(Margin::symmetric(12, 9))
                .show(ui, |ui| {
                    ui.set_max_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (r, p) = ui.allocate_painter(vec2(16.0, 16.0), Sense::hover());
                        draw_icon(
                            &p,
                            r.rect.center(),
                            15.0,
                            Glyph::Sparkles,
                            pal.accent_text,
                            1.7,
                        );
                        ui.add(
                            Label::new(
                                RichText::new(&draft.explanation)
                                    .font(theme::font_body(12.5))
                                    .color(pal.text),
                            )
                            .wrap(),
                        );
                    });
                });
        }

        ui.label(
            RichText::new(format!("执行步骤 · {}", action.steps.len()))
                .font(theme::font_semibold(12.5))
                .color(pal.text_muted),
        );

        for (i, step) in action.steps.iter().enumerate() {
            let plugin_name = registry
                .get(&step.plugin)
                .map_or_else(|| step.plugin.clone(), |p| p.name().to_owned());
            Frame::new()
                .fill(pal.surface_raised)
                .stroke(Stroke::new(1.0, pal.border))
                .corner_radius(10)
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 5.0);
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                        ui.painter()
                            .circle_filled(r.center(), 10.0, pal.accent_soft(36));
                        ui.painter().text(
                            r.center(),
                            Align2::CENTER_CENTER,
                            (i + 1).to_string(),
                            theme::font_semibold(10.5),
                            pal.accent_text,
                        );
                        ui.label(
                            RichText::new(plugin_name)
                                .font(theme::font_semibold(12.5))
                                .color(pal.text),
                        );
                        widgets::badge(
                            ui,
                            pal,
                            &step.plugin,
                            pal.text_muted,
                            pal.tint(pal.text, 16),
                        );
                        if step.delay_ms > 0 {
                            widgets::badge(
                                ui,
                                pal,
                                &format!("延迟 {} ms", step.delay_ms),
                                pal.warning,
                                pal.tint(pal.warning, 26),
                            );
                        }
                        if step.continue_on_error {
                            widgets::badge(
                                ui,
                                pal,
                                "失败仍继续",
                                pal.warning,
                                pal.tint(pal.warning, 26),
                            );
                        }
                    });
                    if let Some(obj) = step.params.as_object() {
                        for (key, value) in obj {
                            let val = value_display(value);
                            ui.horizontal(|ui| {
                                ui.add_space(26.0);
                                ui.label(
                                    RichText::new(key.to_string())
                                        .font(theme::font_mono(11.0))
                                        .color(pal.text_faint),
                                );
                                widgets::spacer(ui, vec2(2.0, 14.0));
                                ui.add(
                                    Label::new(
                                        RichText::new(val)
                                            .font(theme::font_body(12.0))
                                            .color(pal.text),
                                    )
                                    .wrap(),
                                );
                            });
                        }
                    }
                });
        }

        ui.add_space(2.0);
        ui.horizontal(|ui| {
            if widgets::button(
                ui,
                pal,
                "保存到面板",
                Some(Glyph::Check),
                ButtonKind::Primary,
            )
            .clicked()
            {
                intent.save = true;
            }
            if widgets::button(
                ui,
                pal,
                "在编辑器中微调",
                Some(Glyph::Pencil),
                ButtonKind::Secondary,
            )
            .clicked()
            {
                intent.edit = true;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::button(ui, pal, "重新生成", Some(Glyph::Refresh), ButtonKind::Ghost)
                    .clicked()
                {
                    intent.generate = true;
                }
                if widgets::button(ui, pal, "修改描述", Some(Glyph::Pencil), ButtonKind::Ghost)
                    .clicked()
                {
                    intent.reopen_input = true;
                }
            });
        });
    });
}

// ===========================================================================
// 设置页面
// ===========================================================================

fn settings_card(ui: &mut Ui, pal: &Palette, title: &str, add: impl FnOnce(&mut Ui)) {
    widgets::card_frame(pal, 16).show(ui, |ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 10.0);
        ui.label(
            RichText::new(title)
                .font(theme::font_semibold(14.0))
                .color(pal.text),
        );
        add(ui);
    });
}

fn setting_row(ui: &mut Ui, pal: &Palette, title: &str, desc: &str, right: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.set_max_width(330.0);
            ui.spacing_mut().item_spacing = vec2(8.0, 2.0);
            ui.label(
                RichText::new(title)
                    .font(theme::font_semibold(13.0))
                    .color(pal.text),
            );
            if !desc.is_empty() {
                ui.add(
                    Label::new(
                        RichText::new(desc)
                            .font(theme::font_body(11.5))
                            .color(pal.text_muted),
                    )
                    .wrap(),
                );
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            right(ui);
        });
    });
}

fn page_settings(
    ui: &mut Ui,
    pal: &Palette,
    config: &mut Config,
    manager: &mut ManagerUi,
    root: &Path,
    cjk_loaded: bool,
) -> SettingsIntent {
    let mut intent = SettingsIntent::default();
    let full = ui.max_rect();
    let inner = content_inner(full);
    let header = header_rect(inner);
    paint_page_header(
        ui,
        pal,
        header,
        "设置",
        "面板行为、DeepSeek 接入与配置迁移；修改会立即生效并写入本机配置",
        // 右上角最小化 + 关闭两个按钮（30 + 8 + 30）+ 边距
        84.0,
    );

    let body = body_rect(full, inner);
    page_scroll(ui, body, "settings_page_scroll", |ui| {
        if !cjk_loaded {
            widgets::banner(
                ui,
                pal,
                BannerKind::Warning,
                "未找到系统中文字体（msyh.ttc 等），中文可能显示为方框。请确认系统已安装「微软雅黑」。",
            );
        }

        // ---- 面板行为 ----
        settings_card(ui, pal, "面板行为", |ui| {
            setting_row(
                ui,
                pal,
                "长按右键触发时长",
                "按住鼠标右键超过该时长即呼出面板（180 ~ 1500 ms）",
                |ui| {
                    ui.label(
                        RichText::new(format!("{} ms", config.settings.long_press_ms))
                            .font(theme::font_mono(12.0))
                            .color(pal.accent_text),
                    );
                    let resp = widgets::slider_u64(
                        ui,
                        pal,
                        &mut config.settings.long_press_ms,
                        *LONG_PRESS_RANGE.start(),
                        *LONG_PRESS_RANGE.end(),
                        10,
                        180.0,
                    );
                    if resp.changed() {
                        intent.long_press_changed = true;
                        if resp.drag_stopped() || !resp.dragged() {
                            intent.persist = true;
                        }
                    }
                },
            );

            setting_row(
                ui,
                pal,
                "外观主题",
                "浅色（默认）：明亮白底卡片 + 深绿强调；深色：科技蓝灰底 + 荧光绿",
                |ui| {
                    for mode in ThemeMode::ALL {
                        if widgets::chip(ui, pal, mode.label(), config.settings.theme == mode)
                            .clicked()
                            && config.settings.theme != mode
                        {
                            config.settings.theme = mode;
                            intent.theme_changed = true;
                            intent.persist = true;
                        }
                    }
                },
            );

            setting_row(
                ui,
                pal,
                "开机自动启动",
                "登录 Windows 后自动在后台启动快捷面板（写入当前用户启动项，无需管理员权限；换 exe 位置后重新打开一次开关即可更新路径）",
                |ui| {
                    if widgets::toggle_switch(ui, pal, &mut manager.autostart).changed() {
                        intent.toggle_autostart = true;
                    }
                },
            );
        });

        // ---- DeepSeek AI ----
        settings_card(ui, pal, "DeepSeek AI", |ui| {
            field_label(ui, pal, "API Key", false);
            ui.horizontal(|ui| {
                ui.add(
                    TextEdit::singleline(&mut manager.key_draft)
                        .id(Id::unique("settings_api_key"))
                        .password(!manager.show_key)
                        .hint_text(
                            RichText::new("sk-...")
                                .font(theme::font_body(12.5))
                                .color(pal.text_faint),
                        )
                        .font(theme::font_mono(12.5))
                        .text_color(pal.text)
                        .desired_width(320.0)
                        .margin(widgets::INPUT_MARGIN),
                );
                if widgets::button(
                    ui,
                    pal,
                    if manager.show_key { "隐藏" } else { "显示" },
                    None,
                    ButtonKind::Ghost,
                )
                .clicked()
                {
                    manager.show_key = !manager.show_key;
                }
                if widgets::chip(ui, pal, "保存 AI 设置", true).clicked() {
                    intent.save_ai = true;
                }
            });
            hint_text(
                ui,
                pal,
                "API Key 仅保存在本机 secrets.json，不会随导出的配置一起迁移；换机后重新填写即可。",
            );
            if env_api_key_present() {
                ui.label(
                    RichText::new("已检测到环境变量 DEEPSEEK_API_KEY，将优先使用环境变量。")
                        .font(theme::font_body(11.5))
                        .color(pal.accent_text),
                );
            }

            ui.add_space(2.0);
            setting_row(
                ui,
                pal,
                "模型",
                "固定使用 deepseek-flash（DeepSeek-V4.1-Flash）：速度快、成本低，支持 JSON Output；不再提供其他模型切换",
                |ui| {
                    Frame::new()
                        .fill(pal.accent_soft(30))
                        .stroke(Stroke::new(1.0, pal.accent_soft(80)))
                        .corner_radius(9)
                        .inner_margin(Margin::symmetric(12, 7))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(crate::model::DEEPSEEK_MODEL)
                                    .font(theme::font_mono(12.0))
                                    .color(pal.accent_text),
                            );
                        });
                },
            );

            field_label(ui, pal, "Base URL", false);
            widgets::text_input(
                ui,
                pal,
                Id::unique("settings_base_url"),
                &mut config.settings.deepseek.base_url,
                "https://api.deepseek.com",
                ui.available_width().min(420.0),
            );
            hint_text(
                ui,
                pal,
                "默认 https://api.deepseek.com；任何兼容 OpenAI Chat Completions 的服务都可以填在这里（末尾无需 /chat/completions）。修改后点击「保存 AI 设置」。",
            );
        });

        // ---- 配置与迁移 ----
        settings_card(ui, pal, "配置与迁移", |ui| {
            hint_text(
                ui,
                pal,
                "导出的 JSON 包含全部动作、图标配色、面板与模型设置，不包含 API Key 与外部插件清单（外部插件按主机路径配置，换机后重新放入插件目录即可）。",
            );
            ui.horizontal(|ui| {
                if widgets::button(
                    ui,
                    pal,
                    "导出配置…",
                    Some(Glyph::Export),
                    ButtonKind::Primary,
                )
                .clicked()
                {
                    intent.export = true;
                }
                if widgets::button(
                    ui,
                    pal,
                    "导入配置…",
                    Some(Glyph::Download),
                    ButtonKind::Secondary,
                )
                .clicked()
                {
                    intent.import = true;
                }
                if widgets::button(
                    ui,
                    pal,
                    "打开配置目录",
                    Some(Glyph::Folder),
                    ButtonKind::Ghost,
                )
                .clicked()
                {
                    intent.open_dir = true;
                }
            });
            ui.label(
                RichText::new(format!("配置目录：{}", root.display()))
                    .font(theme::font_mono(11.0))
                    .color(pal.text_faint),
            );
        });

        // ---- 退出 ----
        settings_card(ui, pal, "退出", |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_max_width(330.0);
                    ui.label(
                        RichText::new("退出后长按右键呼出面板也会停止工作")
                            .font(theme::font_body(12.0))
                            .color(pal.text_muted),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::button(
                        ui,
                        pal,
                        "退出快捷面板",
                        Some(Glyph::Power),
                        ButtonKind::Danger,
                    )
                    .clicked()
                    {
                        intent.quit = true;
                    }
                });
            });
        });
        ui.add_space(8.0);
    });

    intent
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::error::PluginError;
    use crate::plugin::{ActionPlugin, ExecContext};
    use serde_json::json;

    fn registry() -> PluginRegistry {
        PluginRegistry::with_builtins()
    }

    fn action_with(step: Step) -> Action {
        Action::new(&[], "测试动作", IconId::Bolt, Accent::Green, vec![step])
    }

    #[test]
    fn plugin_combo_height_fits_all_builtin_plugins() {
        let reg = registry();
        assert!(reg.contains("screenshot"));
        assert!(reg.contains("upload"));
        let rows = reg.all().len();
        // 编辑器插件下拉框高度必须容纳全部内置插件（默认 200 会截断到前 6 个左右）
        let h = plugin_combo_height(&reg);
        assert!(h >= rows as f32 * 34.0, "高度 {h} 应容纳 {rows} 个插件");
        assert!(h <= 460.0, "不要超出编辑窗口高度：{h}");
        // 外部插件再多也封顶 460（内部滚动）
        let mut reg2 = reg.clone();
        for i in 0..30 {
            let id = format!("ext-{i}");
            reg2.register(Arc::new(TestPlugin(id)));
        }
        assert!((plugin_combo_height(&reg2) - 460.0).abs() < f32::EPSILON);
    }

    /// 测试用外部插件：只有 id / 名称，无参数。
    struct TestPlugin(String);
    impl ActionPlugin for TestPlugin {
        fn id(&self) -> &str {
            &self.0
        }
        fn name(&self) -> &str {
            "测试插件"
        }
        fn description(&self) -> &str {
            "测试"
        }
        fn params(&self) -> Vec<ParamSpec> {
            Vec::new()
        }
        fn execute(&self, _params: &Value, _ctx: &ExecContext<'_>) -> Result<String, PluginError> {
            Ok(String::new())
        }
    }

    #[test]
    fn build_action_trims_and_normalizes() {
        let mut action = action_with(Step::new(
            "launch",
            json!({"path": "  C:\\Windows\\System32\\notepad.exe  ", "args": 123, "junk": true}),
        ));
        action.name = "  打开记事本  ".to_owned();
        action.description = "  说明  ".to_owned();
        let mut form = ActionForm::from_action(action, false);
        form.delay_texts = vec![" 250 ".to_owned()];
        let built = build_action_from_form(&form, &registry()).expect("应通过校验");
        assert_eq!(built.name, "打开记事本");
        assert_eq!(built.description, "说明");
        assert_eq!(built.steps[0].delay_ms, 250);
        assert_eq!(
            built.steps[0].params,
            json!({"path": "C:\\Windows\\System32\\notepad.exe", "args": "123"})
        );
    }

    #[test]
    fn build_action_reports_specific_errors() {
        let reg = registry();

        let mut action = action_with(Step::new("wait", json!({"ms": 10})));
        action.name = "   ".to_owned();
        let form = ActionForm::from_action(action, true);
        assert!(build_action_from_form(&form, &reg)
            .expect_err("空名称")
            .contains("名称"));

        let form = ActionForm::from_action(action_with(Step::new("ghost", json!({}))), false);
        let err = build_action_from_form(&form, &reg).expect_err("未知插件");
        assert!(err.contains("第 1 步") && err.contains("ghost"), "{err}");

        let form = ActionForm::from_action(action_with(Step::new("launch", json!({}))), false);
        let err = build_action_from_form(&form, &reg).expect_err("缺必填参数");
        assert!(err.contains("第 1 步") && err.contains("程序路径"), "{err}");

        let mut form =
            ActionForm::from_action(action_with(Step::new("wait", json!({"ms": 1}))), false);
        form.delay_texts = vec!["abc".to_owned()];
        let err = build_action_from_form(&form, &reg).expect_err("延迟非法");
        assert!(err.contains("延迟"), "{err}");

        form.delay_texts = vec!["999999".to_owned()];
        assert!(build_action_from_form(&form, &reg).is_err());

        form.delay_texts = vec![String::new()];
        assert_eq!(
            build_action_from_form(&form, &reg)
                .expect("空延迟视为 0")
                .steps[0]
                .delay_ms,
            0
        );

        let mut action = action_with(Step::new("wait", json!({"ms": 1})));
        action.steps.clear();
        let form = ActionForm::from_action(action, true);
        assert!(build_action_from_form(&form, &reg)
            .expect_err("空步骤")
            .contains("步骤"));
    }

    fn sample_config() -> Config {
        let mut cfg = Config::default();
        cfg.actions
            .push(action_with(Step::new("wait", json!({"ms": 1}))));
        let mut second = action_with(Step::new("wait", json!({"ms": 2})));
        second.id = "a-second".to_owned();
        second.name = "第二个".to_owned();
        // 带自定义位图图标，让离屏冒烟测试覆盖「程序图标」的纹理上传与列表 / 编辑器渲染
        let pixels: Vec<u8> = (0..16u8)
            .flat_map(|i| [i.wrapping_mul(16), 255 - i.wrapping_mul(16), 128, 255])
            .collect();
        second.icon_image = crate::model::IconImage::from_rgba(4, 4, &pixels);
        cfg.actions.push(second);
        cfg
    }

    #[test]
    fn manager_on_open_switches_page_without_touching_editor_form() {
        let secrets = Secrets::default();
        let mut ui = ManagerUi::default();
        assert_eq!(ui.page, ManagerPage::AiCreate, "默认页为新建组合动作");
        assert_eq!(
            ManagerPage::ALL,
            [ManagerPage::AiCreate, ManagerPage::Settings]
        );
        assert_eq!(ManagerPage::AiCreate.label(), "新建组合动作");
        assert_eq!(ManagerPage::Settings.label(), "设置");

        ui.form = Some(ActionForm::from_action(
            action_with(Step::new("wait", json!({"ms": 1}))),
            false,
        ));
        ui.on_open(ManagerPage::Settings, &secrets);
        assert_eq!(ui.page, ManagerPage::Settings);
        assert!(ui.form.is_some(), "切换管理页面不应清空独立编辑窗口的表单");
        assert!(ui.confirm_import.is_none());
    }

    #[test]
    fn manager_on_open_resets_ai_page_back_to_input() {
        let secrets = Secrets::default();
        let draft = ActionDraft {
            action: action_with(Step::new("wait", json!({"ms": 1}))),
            explanation: "x".to_owned(),
        };
        let mut ui = ManagerUi {
            ai_prompt: "打开记事本".to_owned(),
            ai_state: AiState::Ready {
                draft: draft.clone(),
            },
            ..ManagerUi::default()
        };
        ui.on_open(ManagerPage::AiCreate, &secrets);
        assert!(
            matches!(ui.ai_state, AiState::Idle),
            "重新打开管理面板应回到 AI 输入状态"
        );
        assert!(
            ui.ai_prompt.is_empty(),
            "重新打开管理面板应清空 AI 输入框内容：{:?}",
            ui.ai_prompt
        );

        // 窗口内切到设置页（去填 Key）不清空输入；关闭后重新打开才清空
        ui.ai_prompt = "打开记事本".to_owned();
        ui.switch_page(ManagerPage::Settings, &secrets);
        assert_eq!(ui.ai_prompt, "打开记事本", "窗口内切页保留输入内容");
        ui.on_open(ManagerPage::AiCreate, &secrets);
        assert!(ui.ai_prompt.is_empty(), "重新打开后输入框清空");

        // 关闭期间旧请求的结果：重新打开后不再是 Loading，迟到的结果按序号丢弃
        ui.ai_state = AiState::Loading { seq: 9 };
        ui.on_open(ManagerPage::AiCreate, &secrets);
        assert!(matches!(ui.ai_state, AiState::Idle));
        ui.finish_ai(9, Ok(draft));
        assert!(
            matches!(ui.ai_state, AiState::Idle),
            "旧结果不应把界面重新切回结果卡片"
        );
    }

    #[test]
    fn manager_finish_ai_ignores_stale_sequence() {
        let mut ui = ManagerUi {
            ai_state: AiState::Loading { seq: 3 },
            ..ManagerUi::default()
        };
        let draft = ActionDraft {
            action: action_with(Step::new("wait", json!({"ms": 1}))),
            explanation: "x".to_owned(),
        };
        ui.finish_ai(2, Ok(draft.clone()));
        assert!(matches!(ui.ai_state, AiState::Loading { seq: 3 }));

        ui.finish_ai(3, Ok(draft));
        assert!(matches!(ui.ai_state, AiState::Ready { .. }));

        ui.ai_state = AiState::Loading { seq: 4 };
        ui.finish_ai(4, Err(AiError::MissingKey));
        match &ui.ai_state {
            AiState::Failed(msg) => assert!(msg.contains("API Key"), "{msg}"),
            other => panic!("应为 Failed：{other:?}"),
        }
    }

    #[test]
    fn manager_action_removed_clears_only_matching_form() {
        let cfg = sample_config();
        let mut ui = ManagerUi {
            form: Some(ActionForm::from_action(cfg.actions[1].clone(), false)),
            ..ManagerUi::default()
        };
        ui.on_action_removed("other-id");
        assert!(ui.form.is_some(), "删除其他动作不应清空当前表单");
        ui.on_action_removed("a-second");
        assert!(ui.form.is_none());
    }

    #[test]
    fn param_helpers_update_json_object() {
        let mut params = json!("not-an-object");
        set_param_string(&mut params, "path", "  C:\\a.exe ");
        assert_eq!(params, json!({"path": "C:\\a.exe"}));
        set_param_string(&mut params, "path", "   ");
        assert_eq!(params, json!({}), "空串删除键");
        set_param_value(&mut params, "flag", Value::Bool(true));
        assert_eq!(params, json!({"flag": true}));
    }

    #[test]
    fn value_display_renders_scalars() {
        assert_eq!(value_display(&json!("abc")), "abc");
        assert_eq!(value_display(&json!(12)), "12");
        assert_eq!(value_display(&json!(true)), "true");
    }

    /// 无窗口冒烟测试：在离屏 egui 上下文里把独立编辑窗口、AI 页、设置页的各种状态
    /// 都真实布局 + 三角化一遍，任何非法尺寸、越界切片或字体缺失导致的 panic 都会在这里暴露。
    #[test]
    fn ui_smoke_all_pages_render_headless() {
        use eframe::egui::{vec2, Context, Pos2, RawInput, Rect};

        let ctx = Context::default();
        let _font_report = theme::install_fonts(&ctx);
        let pal = theme::palette(ThemeMode::Dark);
        theme::apply_style(&ctx, ThemeMode::Dark, &pal);

        let registry = PluginRegistry::with_builtins();
        let mut config = sample_config();
        let secrets = Secrets::default();
        let mut manager = ManagerUi::default();
        manager.on_open(ManagerPage::AiCreate, &secrets);

        let root = std::path::PathBuf::from("C:/nonexistent/config");
        let manager_screen = Rect::from_min_size(Pos2::ZERO, vec2(MANAGER_W, MANAGER_H));
        let editor_screen = Rect::from_min_size(Pos2::ZERO, vec2(EDITOR_W, EDITOR_H));

        // ---- 独立编辑窗口：有表单（含自定义软件图标）/ 异常分支 / 无表单空状态 ----
        let pass_editor = |manager: &mut ManagerUi, config: &mut Config, pal: &Palette| {
            for _ in 0..2 {
                let raw = RawInput {
                    screen_rect: Some(editor_screen),
                    ..RawInput::default()
                };
                let mut output = ctx.run_ui(raw, |ui| {
                    let _ = page_editor(ui, pal, config, &registry, manager);
                });
                let _ = ctx.tessellate(output.shapes, output.pixels_per_point);
                // 离屏环境没有真实纹理上传方，丢弃纹理增量前需显式清空
                output.textures_delta.clear();
            }
        };
        manager.form = Some(ActionForm::from_action(config.actions[1].clone(), false));
        pass_editor(&mut manager, &mut config, &pal);

        if let Some(form) = manager.form.as_mut() {
            form.error = Some("第 1 步（启动程序）：缺少必填参数「程序路径」（path）".to_owned());
            form.action.steps.push(Step::new("ghost-plugin", json!({})));
            form.delay_texts.push("0".to_owned());
        }
        pass_editor(&mut manager, &mut config, &pal);

        manager.form = None;
        pass_editor(&mut manager, &mut config, &pal);

        // AI 草稿编辑器：新动作（未保存徽标 + 组合步骤）
        let draft = ActionDraft {
            action: Action::new(
                &[],
                "打开记事本并打开 B 站",
                IconId::Globe,
                Accent::Violet,
                vec![
                    Step::new(
                        "launch",
                        json!({"path": "C:////Windows////System32////notepad.exe"}),
                    ),
                    Step::new("open", json!({"target": "https://www.bilibili.com"}))
                        .with_delay_ms(600),
                ],
            ),
            explanation: "先启动程序，等待 600ms 后再打开网页".to_owned(),
        };
        let mut draft_in_editor = draft.clone();
        draft_in_editor.action.steps[1].continue_on_error = true;
        manager.form = Some(ActionForm::from_action(draft_in_editor.action, true));
        pass_editor(&mut manager, &mut config, &pal);

        // ---- 管理窗口：AI 页各状态 + 设置页 ----
        let pass_manager = |manager: &mut ManagerUi, config: &mut Config, pal: &Palette| {
            for _ in 0..2 {
                let raw = RawInput {
                    screen_rect: Some(manager_screen),
                    ..RawInput::default()
                };
                let mut output = ctx.run_ui(raw, |ui| {
                    let _ = page_ai(ui, pal, config, &secrets, manager, &registry);
                    let _ = page_settings(ui, pal, config, manager, &root, true);
                });
                let _ = ctx.tessellate(output.shapes, output.pixels_per_point);
                output.textures_delta.clear();
            }
        };
        manager.ai_prompt = "打开记事本并打开 B 站".to_owned();
        manager.ai_state = AiState::Loading { seq: 1 };
        pass_manager(&mut manager, &mut config, &pal);
        manager.ai_state = AiState::Failed("DeepSeek 返回错误 401：API Key 无效".to_owned());
        pass_manager(&mut manager, &mut config, &pal);
        let mut draft_for_ai = draft;
        draft_for_ai.action.steps[1].continue_on_error = true;
        manager.ai_state = AiState::Ready {
            draft: draft_for_ai,
        };
        pass_manager(&mut manager, &mut config, &pal);

        // 浅色主题同样整体走一遍
        let light = theme::palette(ThemeMode::Light);
        theme::apply_style(&ctx, ThemeMode::Light, &light);
        manager.ai_state = AiState::Idle;
        manager.form = Some(ActionForm::from_action(config.actions[0].clone(), false));
        pass_editor(&mut manager, &mut config, &light);
        pass_manager(&mut manager, &mut config, &light);
    }
}
