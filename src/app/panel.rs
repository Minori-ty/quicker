//! 浮窗面板：长按右键呼出，展示 4×4 动作方格网格、右键菜单、新建菜单与底部提示。
//!
//! 面板采用手动坐标布局（像素级可控），所有点击通过 `ui.interact` 命中测试，
//! 过渡动画由 `animate_bool_with_time` 驱动（约 120ms）。
//!
//! 交互约定：
//! - 已占用方格：左键运行；右键弹出「运行 / 编辑 / 复制 / 删除」菜单，「复制」把动作配置以 JSON 放进剪贴板；
//! - 空白方格：悬停浮现「＋」，左键弹出新建菜单（打开软件 / 文件 / 文件夹直接创建，组合动作走 AI 或手动编辑器）；
//!   右键检测剪贴板里的动作配置，合法则可粘贴安装（追加到第一个空格）；
//! - 标题区与底部提示区可按住拖动整个面板（`ViewportCommand::StartDrag` 交给系统移动窗口）。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui::{
    pos2, vec2, Align, Align2, Area, CornerRadius, CursorIcon, Frame, Id, Layout, Margin, Order,
    Painter, Pos2, Rect, RichText, ScrollArea, Sense, Shadow, Stroke, StrokeKind, Ui, UiBuilder,
    ViewportCommand,
};
use serde_json::{json, Value};

use super::icons::{self, draw_icon, Glyph};
use super::theme::{self, accent_colors, mix, AccentSet, Palette};
use super::widgets;
use super::{ManagerPage, QuickerApp};
use crate::installed::InstalledApp;
use crate::model::{
    next_action_id, Accent, Action, IconId, Step, GRID_COLS, GRID_ROWS, MAX_ACTIONS,
};
use crate::plugin::PluginRegistry;

/// 面板内边距（紧凑网格：四周只留很窄的边）。
pub const PANEL_PAD: f32 = 8.0;
/// 单个方格宽（接近正方形，紧凑排列）。
pub const TILE_W: f32 = 100.0;
/// 单个方格高。
pub const TILE_H: f32 = 94.0;
/// 方格间距（紧凑网格只留细缝）。
pub const TILE_GAP: f32 = 4.0;
/// 标题区高度。
pub const PANEL_HEADER_H: f32 = 46.0;
/// 底部提示区高度。
pub const PANEL_FOOTER_H: f32 = 24.0;

/// 计算面板窗口的尺寸：固定 4×4 网格，窗口与可见面板等大（圆角、边框与投影由系统窗口框架绘制）。
///
/// 宽 = 8×2 + 4×100 + 3×4 = 428；高 = 46 + 4×94 + 3×4 + 24 + 4 = 462。
#[must_use]
pub fn panel_window_size() -> eframe::egui::Vec2 {
    let cols = GRID_COLS as f32;
    let rows = GRID_ROWS as f32;
    let width = PANEL_PAD * 2.0 + cols * TILE_W + (cols - 1.0) * TILE_GAP;
    let grid_h = rows * TILE_H + (rows - 1.0) * TILE_GAP;
    let height = PANEL_HEADER_H + grid_h + PANEL_FOOTER_H + 4.0;
    vec2(width, height)
}

/// 方格右键菜单状态。
#[derive(Debug, Clone)]
pub struct TileMenu {
    /// 目标动作 id。
    pub action_id: String,
    /// 菜单期望出现的左上角位置（窗口坐标）。
    pub pos: Pos2,
    /// 是否刚在本帧创建：egui `Area` 首帧返回的矩形尚未定位，需跳过这一帧的「点击外部」判定。
    pub just_opened: bool,
}

/// 空白格「新建菜单」状态。
#[derive(Debug, Clone)]
pub struct CreateMenu {
    /// 菜单期望出现的左上角位置（窗口坐标）。
    pub pos: Pos2,
    /// 是否刚在本帧创建：首帧不参与「点击外部关闭」判定（否则打开菜单的那次点击会把菜单立刻关掉）。
    pub just_opened: bool,
}

/// 空白格右键「粘贴动作」菜单状态。
#[derive(Debug, Clone)]
pub struct PasteMenu {
    /// 右键点中的空格下标（0..MAX_ACTIONS）。
    pub slot: usize,
    /// 菜单期望出现的左上角位置（窗口坐标）。
    pub pos: Pos2,
    /// 剪贴板检测结果：合法动作（待安装并分配新 id）或不可粘贴的原因。
    pub candidate: Result<Action, String>,
    /// 是否刚在本帧创建：egui `Area` 首帧返回的矩形尚未定位，需跳过这一帧的「点击外部」判定。
    pub just_opened: bool,
}

/// 「选择已安装的软件」浮层的扫描状态。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AppScanState {
    /// 正在后台扫描本机已安装的软件。
    #[default]
    Loading,
    /// 扫描完成（已按名称排序）。
    Ready(Vec<InstalledApp>),
    /// 扫描失败（附中文原因）。
    Failed(String),
}

/// 面板内的「选择已安装的软件」浮层状态。
#[derive(Debug, Default)]
pub struct AppPicker {
    /// 搜索关键字。
    pub query: String,
    /// 后台扫描状态。
    pub state: AppScanState,
    /// 本次扫描请求的序号（用于丢弃过期结果）。
    pub seq: u64,
}

/// 按关键字过滤已安装软件（匹配名称、exe 文件名或完整路径，忽略大小写与首尾空白）。
#[must_use]
pub fn filter_apps<'a>(apps: &'a [InstalledApp], query: &str) -> Vec<&'a InstalledApp> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return apps.iter().collect();
    }
    apps.iter()
        .filter(|app| {
            app.name.to_lowercase().contains(&q)
                || app.path.to_string_lossy().to_lowercase().contains(&q)
        })
        .collect()
}

/// 从剪贴板文本解析出可安装的动作：JSON 结构与动作字段合规、插件存在，
/// 且不含模板的静态参数通过插件校验（含 `{{...}}` 模板的步骤在运行时解析后再校验）。
pub(crate) fn parse_pasted_action(text: &str, registry: &PluginRegistry) -> Result<Action, String> {
    let action = Action::from_clipboard_json(text).map_err(|e| e.to_string())?;
    for (i, step) in action.steps.iter().enumerate() {
        let Some(plugin) = registry.get(&step.plugin) else {
            return Err(format!("第 {} 步的插件 `{}` 不存在", i + 1, step.plugin));
        };
        if !params_contain_template(&step.params) {
            plugin
                .validate(&step.params)
                .map_err(|e| format!("第 {} 步参数不符合插件要求：{e}", i + 1))?;
        }
    }
    Ok(action)
}

/// 参数里是否含有 `{{...}}` 模板。
fn params_contain_template(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains("{{"),
        Value::Array(items) => items.iter().any(params_contain_template),
        Value::Object(map) => map.values().any(params_contain_template),
        _ => false,
    }
}

/// 读取系统剪贴板文本（空白格右键检测可粘贴动作配置时使用）。
fn read_system_clipboard_text() -> Option<String> {
    let mut clipboard = arboard::Clipboard::new().ok()?;
    clipboard.get_text().ok()
}

/// 面板的瞬时 UI 状态。
#[derive(Debug, Default)]
pub struct PanelUi {
    /// 当前打开的方格右键菜单。
    pub menu: Option<TileMenu>,
    /// 当前打开的新建菜单（点击空白格「＋」触发）。
    pub create_menu: Option<CreateMenu>,
    /// 当前打开的空白格右键粘贴菜单。
    pub paste_menu: Option<PasteMenu>,
    /// 「打开软件」时先选择已安装软件的浮层。
    pub app_picker: Option<AppPicker>,
}

impl PanelUi {
    /// 每次重新打开面板时重置瞬时状态。
    pub fn reset_for_open(&mut self) {
        self.menu = None;
        self.create_menu = None;
        self.paste_menu = None;
        self.app_picker = None;
    }
}

/// 「直接新建」的简单动作类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimpleActionKind {
    /// 打开软件（`launch` 插件）。
    Launch,
    /// 打开文件（`open` 插件）。
    OpenFile,
    /// 打开文件夹（`open` 插件）。
    OpenFolder,
}

fn short_name(stem: &str, max_chars: usize) -> String {
    let trimmed = stem.trim();
    if trimmed.is_empty() {
        return "新动作".to_owned();
    }
    if trimmed.chars().count() <= max_chars {
        trimmed.to_owned()
    } else {
        let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_owned()
    } else {
        let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// 由「选中的文件 / 文件夹」直接构造一个单步简单动作（纯函数，便于测试）。
///
/// - `Launch` → `launch` 插件，图标 Play，描述「启动 xxx」；
/// - `OpenFile` → `open` 插件，图标 File，描述「打开 xxx」；
/// - `OpenFolder` → `open` 插件，图标 Folder，描述「打开文件夹 xxx」；
/// - 名称取文件名（去扩展名）截断到 12 个字符；强调色按当前动作数在 6 种颜色间轮换。
#[must_use]
pub fn build_simple_action(kind: SimpleActionKind, path: &Path, existing: &[Action]) -> Action {
    let path_text = path.to_string_lossy().into_owned();
    let file_name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let stem = path
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| file_name.clone());
    let name = short_name(&stem, 12);
    let (icon, description, step) = match kind {
        SimpleActionKind::Launch => (
            IconId::Play,
            format!("启动 {file_name}"),
            Step::new("launch", json!({ "path": path_text })),
        ),
        SimpleActionKind::OpenFile => (
            IconId::File,
            format!("打开 {file_name}"),
            Step::new("open", json!({ "target": path_text })),
        ),
        SimpleActionKind::OpenFolder => (
            IconId::Folder,
            format!("打开文件夹 {file_name}"),
            Step::new("open", json!({ "target": path_text })),
        ),
    };
    let color = Accent::ALL[existing.len() % Accent::ALL.len()];
    Action {
        id: next_action_id(existing),
        name,
        icon,
        color,
        description: truncate_chars(&description, 48),
        steps: vec![step],
        icon_image: None,
    }
}

/// 方格的图标、名称与强调色。
struct TileFace<'a> {
    glyph: Glyph,
    /// 自定义软件图标纹理；存在时优先于 `glyph`。
    bitmap: Option<eframe::egui::TextureHandle>,
    name: &'a str,
    accent: &'a AccentSet,
}

fn paint_tile(p: &Painter, pal: &Palette, rect: Rect, t: f32, pressed: bool, face: &TileFace<'_>) {
    let TileFace {
        glyph,
        bitmap,
        name,
        accent,
    } = face;
    // 紧凑方格：贴在一起的平面小块，不投影、不上浮，悬停只改底色与描边（与 Quicker 类似的紧凑网格观感）
    let mut bg = mix(pal.surface_raised, pal.surface_hover, t);
    if pressed {
        bg = mix(bg, pal.surface, 0.22);
    }
    let border = mix(pal.border, accent.border, t);
    p.rect(
        rect,
        CornerRadius::same(9),
        bg,
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );

    let icon_center = pos2(rect.center().x, rect.top() + 33.0);
    if let Some(texture) = bitmap {
        // 软件自带图标直接放大显示（不再套彩色底块）
        icons::paint_bitmap(p, icon_center, 40.0, texture);
    } else {
        let chip = Rect::from_center_size(icon_center, vec2(42.0, 42.0));
        let chip_bg = mix(accent.soft, accent.soft_hover, t);
        p.rect(
            chip,
            CornerRadius::same(11),
            chip_bg,
            Stroke::new(1.0, pal.fade(accent.border, 0.55 + 0.45 * t)),
            StrokeKind::Inside,
        );
        draw_icon(p, icon_center, 23.0, *glyph, accent.text, 1.9);
    }

    let font = theme::font_body(12.0);
    let fitted = icons::fit_text(p, name, font.clone(), TILE_W - 10.0);
    p.text(
        pos2(rect.center().x, rect.bottom() - 17.0),
        Align2::CENTER_CENTER,
        fitted,
        font,
        pal.text,
    );
}

fn paint_empty_slot(p: &Painter, pal: &Palette, rect: Rect, t: f32) {
    // 静止态：比已占用方格更淡的浅色块（深色主题半透明弱化）；悬停时整格变亮并浮现「＋」。
    let base = if pal.is_dark {
        pal.fade(pal.surface_raised, 0.34)
    } else {
        mix(pal.surface_raised, pal.border, 0.38)
    };
    let fill = mix(base, pal.surface_hover, t);
    let border = pal.fade(pal.accent_soft(130), t);
    p.rect(
        rect,
        CornerRadius::same(9),
        fill,
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );

    let center = rect.center();
    // 静止态的小圆点随悬停淡出
    if t < 0.99 {
        p.circle_filled(center, 2.5, pal.fade(pal.border_strong, (1.0 - t) * 0.85));
    }
    // 悬停态浮现的「＋」图标底与图形
    if t > 0.01 {
        let chip = Rect::from_center_size(center, vec2(38.0, 38.0));
        p.rect(
            chip,
            CornerRadius::same(12),
            pal.accent_soft((6.0 + 30.0 * t) as u8),
            Stroke::new(1.0, pal.accent_soft((10.0 + 60.0 * t) as u8)),
            StrokeKind::Inside,
        );
        draw_icon(
            p,
            center,
            19.0,
            Glyph::Plus,
            pal.fade(pal.accent_text, t),
            1.9,
        );
    }
}

fn tile_tooltip(action: &Action) -> String {
    let mut lines: Vec<String> = Vec::new();
    if !action.description.trim().is_empty() {
        lines.push(action.description.clone());
    }
    lines.push(format!(
        "{} 个步骤 · 左键运行，右键编辑或删除",
        action.steps.len()
    ));
    lines.join("\n")
}

fn popup_frame(pal: &Palette, pad: f32) -> Frame {
    Frame::new()
        .fill(pal.surface_raised)
        .stroke(Stroke::new(1.0, pal.border_strong))
        .corner_radius(13)
        .inner_margin(Margin::same(pad as i8))
        .shadow(Shadow {
            offset: [0, 8],
            blur: 24,
            spread: 0,
            color: pal.shadow,
        })
}

/// 把弹窗左上角夹在面板内部。
fn clamp_menu_pos(pos: Pos2, panel: Rect, menu_w: f32, menu_h: f32) -> Pos2 {
    let x = pos.x.clamp(
        panel.left() + 8.0,
        (panel.right() - 8.0 - menu_w).max(panel.left() + 8.0),
    );
    let y = pos.y.clamp(
        panel.top() + 8.0,
        (panel.bottom() - 8.0 - menu_h).max(panel.top() + 8.0),
    );
    pos2(x, y)
}

impl QuickerApp {
    /// 渲染浮窗面板（窗口与面板等大，铺满整窗）。
    pub(super) fn ui_panel(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let pal = self.palette;
        let panel = ui.max_rect();
        let painter = ui.painter().clone();

        // 面板铺满整个窗口：窗口尺寸 = 面板尺寸，不留透明边距；
        // 圆角、1px 边框与投影交给系统窗口框架（Win11 DWM）。
        painter.rect_filled(panel, 0.0, pal.surface);

        // 「选择已安装的软件」浮层铺满整个面板（此时不渲染方格网格与底部提示）
        if self.panel.app_picker.is_some() {
            self.ui_app_picker(ui, &pal, panel);
            return;
        }

        // ---------- 标题区 ----------
        let header_top = panel.top() + 9.0;
        let logo = Rect::from_min_size(
            pos2(panel.left() + PANEL_PAD + 2.0, header_top + 2.0),
            vec2(26.0, 26.0),
        );
        painter.rect_filled(logo, CornerRadius::same(8), pal.accent);
        draw_icon(
            &painter,
            logo.center(),
            15.0,
            Glyph::Bolt,
            pal.on_accent,
            1.9,
        );

        let title_font = theme::font_semibold(15.0);
        let title_galley = painter.layout_no_wrap("快捷面板".to_owned(), title_font, pal.text);
        let title_pos = pos2(logo.right() + 8.0, logo.center().y);
        let title_w = title_galley.size().x;
        painter.galley(
            pos2(title_pos.x, title_pos.y - title_galley.size().y / 2.0),
            title_galley,
            pal.text,
        );
        painter.text(
            pos2(title_pos.x + title_w + 7.0, title_pos.y + 1.0),
            Align2::LEFT_CENTER,
            format!("{} / {MAX_ACTIONS}", self.config.actions.len()),
            theme::font_body(11.0),
            pal.text_faint,
        );

        // 「管理」按钮
        let manage_rect = Rect::from_min_size(
            pos2(panel.right() - PANEL_PAD - 62.0, header_top + 1.0),
            vec2(62.0, 28.0),
        );
        let manage_resp = ui
            .interact(
                manage_rect,
                ui.make_persistent_id("panel_manage_btn"),
                Sense::click(),
            )
            .on_hover_text("打开管理面板：新建组合动作 / 设置 / 退出");
        let mt = ctx.animate_bool_with_time(manage_resp.id.with("h"), manage_resp.hovered(), 0.12);
        if manage_resp.hovered() {
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
        painter.rect(
            manage_rect,
            CornerRadius::same(8),
            pal.tint(pal.text, (mt * 22.0) as u8),
            Stroke::NONE,
            StrokeKind::Inside,
        );
        draw_icon(
            &painter,
            pos2(manage_rect.left() + 18.0, manage_rect.center().y),
            14.0,
            Glyph::Gear,
            mix(pal.text_muted, pal.text, mt),
            1.6,
        );
        painter.text(
            pos2(manage_rect.left() + 29.0, manage_rect.center().y),
            Align2::LEFT_CENTER,
            "管理",
            theme::font_body(12.0),
            mix(pal.text_muted, pal.text, mt),
        );

        // ---------- 拖动面板：标题区（管理按钮左侧）与底部提示区 ----------
        let drag_header = Rect::from_min_max(
            pos2(panel.left() + 6.0, panel.top() + 4.0),
            pos2(manage_rect.left() - 4.0, panel.top() + PANEL_HEADER_H - 2.0),
        );
        let drag_footer = Rect::from_min_max(
            pos2(panel.left() + PANEL_PAD, panel.bottom() - PANEL_FOOTER_H),
            pos2(panel.right() - PANEL_PAD, panel.bottom() - 3.0),
        );
        let mut drag_started = false;
        for (salt, rect) in [
            ("panel_drag_header", drag_header),
            ("panel_drag_footer", drag_footer),
        ] {
            let resp = ui.interact(rect, ui.make_persistent_id(salt), Sense::click_and_drag());
            if resp.hovered() || resp.dragged() {
                ctx.set_cursor_icon(CursorIcon::Grab);
            }
            if resp.drag_started() {
                drag_started = true;
            }
        }
        if drag_started {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }

        // ---------- 4×4 动作网格 ----------
        let grid_left = panel.left() + PANEL_PAD;
        let grid_top = panel.top() + PANEL_HEADER_H;

        let mut clicked_action: Option<String> = None;
        let mut tile_menu_open: Option<(String, Pos2)> = None;
        let mut create_menu_open: Option<Pos2> = None;
        let mut paste_menu_open: Option<(usize, Pos2)> = None;

        for i in 0..MAX_ACTIONS {
            let col = i % GRID_COLS;
            let row = i / GRID_COLS;
            let rect = Rect::from_min_size(
                pos2(
                    grid_left + col as f32 * (TILE_W + TILE_GAP),
                    grid_top + row as f32 * (TILE_H + TILE_GAP),
                ),
                vec2(TILE_W, TILE_H),
            );

            if i < self.config.actions.len() {
                let action = &self.config.actions[i];
                let resp = ui.interact(
                    rect,
                    ui.make_persistent_id(("tile", action.id.as_str())),
                    Sense::click(),
                );
                let hovered = resp.hovered();
                let t = ctx.animate_bool_with_time(resp.id.with("hover"), hovered, 0.12);
                if hovered {
                    ctx.set_cursor_icon(CursorIcon::PointingHand);
                }
                let pressed = resp.is_pointer_button_down_on();
                let accent = accent_colors(action.color, &pal);
                let face = TileFace {
                    glyph: Glyph::from_action_icon(action.icon),
                    bitmap: icons::action_bitmap(&ctx, action),
                    name: &action.name,
                    accent: &accent,
                };
                paint_tile(&painter, &pal, rect, t, pressed, &face);
                let tooltip = tile_tooltip(action);
                let resp = resp.on_hover_text(tooltip);
                if resp.clicked() {
                    clicked_action = Some(action.id.clone());
                }
                if resp.secondary_clicked() {
                    let pos = ctx
                        .input(|inp| inp.pointer.interact_pos())
                        .unwrap_or_else(|| rect.left_top());
                    tile_menu_open = Some((action.id.clone(), pos));
                }
            } else {
                // 空白格子：鼠标悬停时浮现「＋」，左键弹出新建菜单，右键检测剪贴板里的动作配置
                let resp = ui
                    .interact(
                        rect,
                        ui.make_persistent_id(("tile_empty", i)),
                        Sense::click(),
                    )
                    .on_hover_text(
                        "左键新建动作（打开软件 / 文件 / 文件夹 / AI 生成）；右键粘贴剪贴板里的动作配置",
                    );
                let hovered = resp.hovered();
                let t = ctx.animate_bool_with_time(resp.id.with("hover"), hovered, 0.14);
                if hovered {
                    ctx.set_cursor_icon(CursorIcon::PointingHand);
                }
                paint_empty_slot(&painter, &pal, rect, t);
                if resp.clicked() {
                    create_menu_open = Some(
                        ctx.input(|inp| inp.pointer.interact_pos())
                            .unwrap_or_else(|| rect.left_top()),
                    );
                }
                if resp.secondary_clicked() {
                    let pos = ctx
                        .input(|inp| inp.pointer.interact_pos())
                        .unwrap_or_else(|| rect.left_top());
                    paste_menu_open = Some((i, pos));
                }
            }
        }

        // ---------- 底部提示（Toast 显示时让位，避免文字被半遮挡） ----------
        if self.toast.is_none() {
            painter.text(
                pos2(
                    panel.center().x,
                    panel.bottom() - PANEL_FOOTER_H / 2.0 - 1.0,
                ),
                Align2::CENTER_CENTER,
                "左键运行 · 右键编辑 / 复制 / 删除 · 空白格右键粘贴 · Esc 关闭",
                theme::font_body(10.5),
                pal.text_faint,
            );
        }

        // ---------- 交互结果 ----------
        if manage_resp.clicked() {
            self.open_manager(ManagerPage::AiCreate);
        }
        if let Some(id) = clicked_action {
            self.trigger_action(&id);
        }
        if let Some((id, pos)) = tile_menu_open {
            self.panel.create_menu = None;
            self.panel.paste_menu = None;
            self.panel.menu = Some(TileMenu {
                action_id: id,
                pos,
                just_opened: true,
            });
        }
        if let Some(pos) = create_menu_open {
            self.panel.menu = None;
            self.panel.paste_menu = None;
            self.panel.create_menu = Some(CreateMenu {
                pos,
                just_opened: true,
            });
        }
        if let Some((slot, pos)) = paste_menu_open {
            self.panel.menu = None;
            self.panel.create_menu = None;
            self.panel.app_picker = None;
            let candidate = self.clipboard_paste_candidate();
            self.panel.paste_menu = Some(PasteMenu {
                slot,
                pos,
                candidate,
                just_opened: true,
            });
        }

        // ---------- 弹窗 ----------
        if self.panel.menu.is_some() {
            self.ui_tile_menu(ui, &pal, panel);
        } else if self.panel.create_menu.is_some() {
            self.ui_create_menu(ui, &pal, panel);
        } else if self.panel.paste_menu.is_some() {
            self.ui_paste_menu(ui, &pal, panel);
        }
    }

    fn ui_tile_menu(&mut self, ui: &mut Ui, pal: &Palette, panel: Rect) {
        let ctx = ui.ctx().clone();
        let Some(menu) = self.panel.menu.clone() else {
            return;
        };
        let Some(idx) = self.config.index_of(&menu.action_id) else {
            self.panel.menu = None;
            return;
        };
        let action = self.config.actions[idx].clone();

        let menu_w = 176.0;
        let header_h = 28.0;
        let pad = 6.0;
        let menu_h = pad * 2.0 + header_h + 4.0 * 32.0 + 4.0;
        let pos = clamp_menu_pos(menu.pos, panel, menu_w, menu_h);

        let mut run = false;
        let mut edit = false;
        let mut copy = false;
        let mut delete = false;

        let area = Area::new(Id::unique("tile_context_menu"))
            .order(Order::Foreground)
            .fixed_pos(pos)
            .show(&ctx, |ui| {
                popup_frame(pal, pad).show(ui, |ui| {
                    ui.set_width(menu_w - pad * 2.0);
                    ui.spacing_mut().item_spacing = vec2(0.0, 2.0);
                    let name = icons::fit_text(
                        ui.painter(),
                        &action.name,
                        theme::font_semibold(11.5),
                        menu_w - pad * 2.0 - 16.0,
                    );
                    let (head_rect, _) =
                        ui.allocate_exact_size(vec2(menu_w - pad * 2.0, header_h), Sense::hover());
                    ui.painter().text(
                        pos2(head_rect.left() + 10.0, head_rect.center().y),
                        Align2::LEFT_CENTER,
                        name,
                        theme::font_semibold(11.5),
                        pal.text_faint,
                    );
                    if widgets::menu_item(ui, pal, Glyph::Play, "运行", false).clicked() {
                        run = true;
                    }
                    if widgets::menu_item(ui, pal, Glyph::Pencil, "编辑", false).clicked() {
                        edit = true;
                    }
                    if widgets::menu_item(ui, pal, Glyph::Copy, "复制", false).clicked() {
                        copy = true;
                    }
                    if widgets::menu_item(ui, pal, Glyph::Trash, "删除", true).clicked() {
                        delete = true;
                    }
                });
            });
        let area_rect = area.response.rect;
        let just_opened = self
            .panel
            .menu
            .as_mut()
            .is_some_and(|m| std::mem::take(&mut m.just_opened));
        let clicked_outside = !just_opened
            && ctx.input(|i| {
                i.pointer.any_click()
                    && !area_rect.contains(i.pointer.interact_pos().unwrap_or(Pos2::ZERO))
            });

        if run {
            self.panel.menu = None;
            self.trigger_action(&menu.action_id);
        } else if edit {
            self.panel.menu = None;
            // 右键「编辑」：打开独立的「编辑动作」窗口，只编辑这一个动作
            self.open_action_editor(&menu.action_id);
        } else if copy {
            self.panel.menu = None;
            self.copy_action_to_clipboard(&menu.action_id);
        } else if delete {
            self.panel.menu = None;
            self.delete_action(&menu.action_id);
        } else if clicked_outside {
            self.panel.menu = None;
        }
    }

    fn ui_create_menu(&mut self, ui: &mut Ui, pal: &Palette, panel: Rect) {
        let ctx = ui.ctx().clone();
        let Some(menu) = self.panel.create_menu.clone() else {
            return;
        };
        let menu_w = 204.0;
        let header_h = 26.0;
        let sep_h = 26.0;
        let pad = 6.0;
        let menu_h = pad * 2.0 + header_h + 3.0 * 32.0 + sep_h + 32.0 + 12.0;
        let pos = clamp_menu_pos(menu.pos, panel, menu_w, menu_h);

        let mut launch = false;
        let mut open_file = false;
        let mut open_folder = false;
        let mut ai = false;

        let area = Area::new(Id::unique("tile_create_menu"))
            .order(Order::Foreground)
            .fixed_pos(pos)
            .show(&ctx, |ui| {
                popup_frame(pal, pad).show(ui, |ui| {
                    ui.set_width(menu_w - pad * 2.0);
                    ui.spacing_mut().item_spacing = vec2(0.0, 2.0);
                    let content_w = menu_w - pad * 2.0;
                    let (head_rect, _) =
                        ui.allocate_exact_size(vec2(content_w, header_h), Sense::hover());
                    ui.painter().text(
                        pos2(head_rect.left() + 10.0, head_rect.center().y),
                        Align2::LEFT_CENTER,
                        "新建动作",
                        theme::font_semibold(11.5),
                        pal.text_faint,
                    );
                    if widgets::menu_item(ui, pal, Glyph::Play, "打开软件…", false).clicked()
                    {
                        launch = true;
                    }
                    if widgets::menu_item(ui, pal, Glyph::File, "打开文件…", false).clicked()
                    {
                        open_file = true;
                    }
                    if widgets::menu_item(ui, pal, Glyph::Folder, "打开文件夹…", false).clicked()
                    {
                        open_folder = true;
                    }
                    // 分组标题 + 分隔线
                    let (sep_rect, _) =
                        ui.allocate_exact_size(vec2(content_w, sep_h), Sense::hover());
                    let p = ui.painter();
                    p.hline(
                        (sep_rect.left() + 6.0)..=(sep_rect.right() - 6.0),
                        sep_rect.center().y - 9.0,
                        Stroke::new(1.0, pal.border),
                    );
                    p.text(
                        pos2(sep_rect.left() + 10.0, sep_rect.center().y + 3.0),
                        Align2::LEFT_CENTER,
                        "组合动作",
                        theme::font_semibold(11.0),
                        pal.text_faint,
                    );
                    if widgets::menu_item(ui, pal, Glyph::Sparkles, "AI 生成组合动作…", false)
                        .clicked()
                    {
                        ai = true;
                    }
                });
            });
        let area_rect = area.response.rect;
        let just_opened = self
            .panel
            .create_menu
            .as_mut()
            .is_some_and(|m| std::mem::take(&mut m.just_opened));
        let clicked_outside = !just_opened
            && ctx.input(|i| {
                i.pointer.any_click()
                    && !area_rect.contains(i.pointer.interact_pos().unwrap_or(Pos2::ZERO))
            });

        if launch {
            self.panel.create_menu = None;
            // 打开软件：先列已安装的软件，找不到再「从其他位置选择程序…」
            self.open_app_picker();
        } else if open_file {
            self.panel.create_menu = None;
            self.pick_and_create_simple(SimpleActionKind::OpenFile);
        } else if open_folder {
            self.panel.create_menu = None;
            self.pick_and_create_simple(SimpleActionKind::OpenFolder);
        } else if ai {
            self.panel.create_menu = None;
            self.open_manager(ManagerPage::AiCreate);
        } else if clicked_outside {
            self.panel.create_menu = None;
        }
    }

    /// 读取系统剪贴板并校验是否为可安装的动作配置。
    fn clipboard_paste_candidate(&self) -> Result<Action, String> {
        let text = read_system_clipboard_text().ok_or_else(|| "剪贴板里没有文本内容".to_owned())?;
        parse_pasted_action(&text, &self.registry)
    }

    /// 空白格右键菜单：展示剪贴板检测结果——合法则提供「安装「动作名」」，否则说明不可粘贴的原因。
    fn ui_paste_menu(&mut self, ui: &mut Ui, pal: &Palette, panel: Rect) {
        let ctx = ui.ctx().clone();
        let Some(menu) = self.panel.paste_menu.clone() else {
            return;
        };
        let menu_w = 236.0;
        let header_h = 26.0;
        let footer_h = 18.0;
        let pad = 6.0;
        let content_w = menu_w - pad * 2.0;
        let menu_h = pad * 2.0 + header_h + 2.0 + 32.0 + 2.0 + footer_h;
        let pos = clamp_menu_pos(menu.pos, panel, menu_w, menu_h);
        let next_slot = self.config.actions.len() + 1;
        let mut install = false;

        let area = Area::new(Id::unique("tile_paste_menu"))
            .order(Order::Foreground)
            .fixed_pos(pos)
            .show(&ctx, |ui| {
                popup_frame(pal, pad).show(ui, |ui| {
                    ui.set_width(content_w);
                    ui.spacing_mut().item_spacing = vec2(0.0, 2.0);
                    let (head_rect, _) =
                        ui.allocate_exact_size(vec2(content_w, header_h), Sense::hover());
                    ui.painter().text(
                        pos2(head_rect.left() + 10.0, head_rect.center().y),
                        Align2::LEFT_CENTER,
                        "粘贴动作",
                        theme::font_semibold(11.5),
                        pal.text_faint,
                    );
                    ui.painter().text(
                        pos2(head_rect.right() - 10.0, head_rect.center().y),
                        Align2::RIGHT_CENTER,
                        format!("安装到第 {next_slot} 格"),
                        theme::font_body(10.5),
                        pal.text_faint,
                    );
                    match &menu.candidate {
                        Ok(action) => {
                            let label = icons::fit_text(
                                ui.painter(),
                                &format!("安装「{}」", action.name),
                                theme::font_body(12.5),
                                content_w - 34.0 - 8.0,
                            );
                            if widgets::menu_item(ui, pal, Glyph::Copy, &label, false).clicked() {
                                install = true;
                            }
                            let detail = if action.description.is_empty() {
                                format!("共 {} 个步骤", action.steps.len())
                            } else {
                                format!("{} 个步骤 · {}", action.steps.len(), action.description)
                            };
                            let detail = icons::fit_text(
                                ui.painter(),
                                &detail,
                                theme::font_body(10.5),
                                content_w - 20.0,
                            );
                            let (foot_rect, _) =
                                ui.allocate_exact_size(vec2(content_w, footer_h), Sense::hover());
                            ui.painter().text(
                                pos2(foot_rect.left() + 10.0, foot_rect.center().y),
                                Align2::LEFT_CENTER,
                                detail,
                                theme::font_body(10.5),
                                pal.text_faint,
                            );
                        }
                        Err(reason) => {
                            let label = icons::fit_text(
                                ui.painter(),
                                "剪贴板里没有有效的动作配置",
                                theme::font_body(12.5),
                                content_w - 34.0 - 8.0,
                            );
                            widgets::menu_item_disabled(ui, pal, Glyph::Alert, &label);
                            let detail = icons::fit_text(
                                ui.painter(),
                                reason,
                                theme::font_body(10.5),
                                content_w - 20.0,
                            );
                            let (foot_rect, _) =
                                ui.allocate_exact_size(vec2(content_w, footer_h), Sense::hover());
                            ui.painter().text(
                                pos2(foot_rect.left() + 10.0, foot_rect.center().y),
                                Align2::LEFT_CENTER,
                                detail,
                                theme::font_body(10.5),
                                pal.text_faint,
                            );
                        }
                    }
                });
            });
        let area_rect = area.response.rect;
        let just_opened = self
            .panel
            .paste_menu
            .as_mut()
            .is_some_and(|m| std::mem::take(&mut m.just_opened));
        let clicked_outside = !just_opened
            && ctx.input(|i| {
                i.pointer.any_click()
                    && !area_rect.contains(i.pointer.interact_pos().unwrap_or(Pos2::ZERO))
            });
        if install {
            self.panel.paste_menu = None;
            if let Ok(action) = &menu.candidate {
                self.paste_action(action.clone());
            }
        } else if clicked_outside {
            self.panel.paste_menu = None;
        }
    }

    /// 打开「选择已安装的软件」浮层并在后台扫描已安装的软件（同一次运行内复用扫描缓存）。
    pub(super) fn open_app_picker(&mut self) {
        self.panel.menu = None;
        self.panel.create_menu = None;
        self.panel.paste_menu = None;
        if let Some(apps) = self.installed_apps.clone() {
            self.panel.app_picker = Some(AppPicker {
                query: String::new(),
                state: AppScanState::Ready(apps),
                seq: self.app_scan_seq,
            });
        } else {
            self.panel.app_picker = Some(AppPicker::default());
            self.start_app_scan();
        }
    }

    /// （重新）启动已安装软件扫描线程；结果经 `AppEvent::AppsLoaded` 回到 UI 线程。
    fn start_app_scan(&mut self) {
        self.app_scan_seq = self.app_scan_seq.wrapping_add(1);
        let seq = self.app_scan_seq;
        if let Some(picker) = self.panel.app_picker.as_mut() {
            picker.state = AppScanState::Loading;
            picker.seq = seq;
        }
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("quicker-apps".to_owned())
            .spawn(move || {
                let result = crate::installed::list_installed_apps();
                if tx
                    .send(super::AppEvent::AppsLoaded { seq, result })
                    .is_err()
                {
                    log::debug!("事件通道已关闭，已安装软件列表丢弃");
                }
                ctx.request_repaint();
            });
        if let Err(e) = spawned {
            log::warn!("无法启动已安装软件扫描线程：{e}");
            if let Some(picker) = self.panel.app_picker.as_mut() {
                if picker.seq == seq {
                    picker.state = AppScanState::Failed(format!("无法启动扫描线程：{e}"));
                }
            }
        }
    }

    /// 渲染「选择已安装的软件」浮层：标题、搜索框、可滚动软件列表、底部「从其他位置选择程序…」。
    fn ui_app_picker(&mut self, ui: &mut Ui, pal: &Palette, panel: Rect) {
        let ctx = ui.ctx().clone();
        let painter = ui.painter().clone();
        // 软件选择浮层沿用宽松内边距（不随主面板的紧凑网格缩小）
        let pad = 18.0;
        let picker_header_h = 54.0;

        // ---------- 标题区 ----------
        let header_top = panel.top() + 12.0;
        let logo =
            Rect::from_min_size(pos2(panel.left() + pad, header_top + 2.0), vec2(30.0, 30.0));
        painter.rect(
            logo,
            CornerRadius::same(9),
            pal.surface_raised,
            Stroke::new(1.0, pal.border),
            StrokeKind::Inside,
        );
        draw_icon(
            &painter,
            logo.center(),
            16.0,
            Glyph::Box,
            pal.accent_text,
            1.8,
        );
        let title_font = theme::font_semibold(15.0);
        let title_galley =
            painter.layout_no_wrap("选择已安装的软件".to_owned(), title_font, pal.text);
        let title_x = logo.right() + 10.0;
        painter.galley(
            pos2(title_x, logo.center().y - title_galley.size().y / 2.0),
            title_galley,
            pal.text,
        );

        // 「取消」按钮
        let cancel_rect = Rect::from_min_size(
            pos2(panel.right() - pad - 56.0, header_top + 2.0),
            vec2(56.0, 30.0),
        );
        let cancel_resp = ui
            .interact(
                cancel_rect,
                ui.make_persistent_id("app_picker_cancel"),
                Sense::click(),
            )
            .on_hover_text("返回（Esc）");
        let ct = ctx.animate_bool_with_time(cancel_resp.id.with("h"), cancel_resp.hovered(), 0.12);
        if cancel_resp.hovered() {
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
        let cancel = cancel_resp.clicked();
        painter.rect(
            cancel_rect,
            CornerRadius::same(9),
            pal.tint(pal.text, (ct * 22.0) as u8),
            Stroke::NONE,
            StrokeKind::Inside,
        );
        painter.text(
            cancel_rect.center(),
            Align2::CENTER_CENTER,
            "取消",
            theme::font_body(12.5),
            mix(pal.text_muted, pal.text, ct),
        );

        // 标题区可拖动（取消按钮左侧）
        let drag_rect = Rect::from_min_max(
            pos2(panel.left() + 6.0, panel.top() + 6.0),
            pos2(
                cancel_rect.left() - 4.0,
                panel.top() + picker_header_h - 2.0,
            ),
        );
        let drag_resp = ui.interact(
            drag_rect,
            ui.make_persistent_id("app_picker_drag"),
            Sense::click_and_drag(),
        );
        if drag_resp.hovered() || drag_resp.dragged() {
            ctx.set_cursor_icon(CursorIcon::Grab);
        }
        if drag_resp.drag_started() {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }

        let inner_left = panel.left() + pad;
        let inner_w = panel.width() - pad * 2.0;
        let search_top = panel.top() + picker_header_h;
        let footer_h = 46.0;
        let list_rect = Rect::from_min_max(
            pos2(inner_left, search_top + 40.0),
            pos2(inner_left + inner_w, panel.bottom() - footer_h),
        );
        let footer_rect = Rect::from_min_max(
            pos2(inner_left, panel.bottom() - footer_h + 6.0),
            pos2(inner_left + inner_w, panel.bottom() - 8.0),
        );

        let mut chosen: Option<InstalledApp> = None;
        let mut choose_custom = false;
        let mut retry = false;

        {
            let Some(picker) = self.panel.app_picker.as_mut() else {
                return;
            };

            // 搜索框
            let search_rect =
                Rect::from_min_size(pos2(inner_left, search_top), vec2(inner_w, 34.0));
            ui.scope_builder(UiBuilder::new().max_rect(search_rect), |ui| {
                widgets::text_input(
                    ui,
                    pal,
                    Id::unique("app_picker_search"),
                    &mut picker.query,
                    "搜索软件名称或路径…",
                    (inner_w - 26.0).max(80.0),
                );
            });

            // 软件列表
            ui.scope_builder(UiBuilder::new().max_rect(list_rect), |ui| {
                match &picker.state {
                    AppScanState::Loading => {
                        let center_box =
                            Rect::from_center_size(list_rect.center(), vec2(250.0, 90.0));
                        ui.scope_builder(UiBuilder::new().max_rect(center_box), |ui| {
                            ui.vertical_centered(|ui| {
                                ui.add_space(14.0);
                                widgets::spinner(ui, pal, 28.0);
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new("正在扫描已安装的软件…")
                                        .font(theme::font_body(12.0))
                                        .color(pal.text_muted),
                                );
                            });
                        });
                    }
                    AppScanState::Failed(message) => {
                        ui.add_space(18.0);
                        widgets::banner(ui, pal, widgets::BannerKind::Error, message);
                        ui.add_space(10.0);
                        if widgets::button(
                            ui,
                            pal,
                            "重试",
                            Some(Glyph::Refresh),
                            widgets::ButtonKind::Secondary,
                        )
                        .clicked()
                        {
                            retry = true;
                        }
                    }
                    AppScanState::Ready(apps) => {
                        let filtered = filter_apps(apps, &picker.query);
                        if filtered.is_empty() {
                            ui.add_space(44.0);
                            widgets::empty_state(
                                ui,
                                pal,
                                Glyph::Box,
                                "没有找到匹配的软件",
                                "换个关键字，或点击下方「从其他位置选择程序…」手动指定可执行文件",
                            );
                        } else {
                            ScrollArea::vertical()
                                .id_salt("app_picker_list")
                                .auto_shrink([false, false])
                                .show_rows(ui, 36.0, filtered.len(), |ui, range| {
                                    for i in range {
                                        if let Some(app) = filtered.get(i) {
                                            if app_picker_row(ui, pal, app) {
                                                chosen = Some((*app).clone());
                                            }
                                        }
                                    }
                                });
                        }
                    }
                }
            });

            // 底部：自定义位置 + 数量
            ui.scope_builder(UiBuilder::new().max_rect(footer_rect), |ui| {
                ui.horizontal(|ui| {
                    if widgets::button(
                        ui,
                        pal,
                        "从其他位置选择程序…",
                        Some(Glyph::Folder),
                        widgets::ButtonKind::Secondary,
                    )
                    .clicked()
                    {
                        choose_custom = true;
                    }
                    if let AppScanState::Ready(apps) = &picker.state {
                        let count = filter_apps(apps, &picker.query).len();
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!("{count} 个软件"))
                                    .font(theme::font_body(11.0))
                                    .color(pal.text_faint),
                            );
                        });
                    }
                });
            });
        }

        if let Some(app) = chosen {
            self.panel.app_picker = None;
            self.add_installed_app(&app);
        } else if choose_custom {
            self.panel.app_picker = None;
            self.pick_and_create_simple(SimpleActionKind::Launch);
        } else if retry {
            self.start_app_scan();
        } else if cancel {
            self.panel.app_picker = None;
        }
    }

    /// 用系统文件对话框选择目标，然后直接创建简单动作（取消则什么都不做，面板保持打开）。
    fn pick_and_create_simple(&mut self, kind: SimpleActionKind) {
        let picked = match kind {
            SimpleActionKind::Launch => rfd::FileDialog::new()
                .set_title("选择要打开的软件")
                .add_filter(
                    "程序与快捷方式",
                    &["exe", "bat", "cmd", "lnk", "com", "msc"],
                )
                .pick_file(),
            SimpleActionKind::OpenFile => rfd::FileDialog::new()
                .set_title("选择要打开的文件")
                .pick_file(),
            SimpleActionKind::OpenFolder => rfd::FileDialog::new()
                .set_title("选择要打开的文件夹")
                .pick_folder(),
        };
        // 系统对话框打开期间与关闭后的短暂时间里，忽略输入监听线程发来的「窗口外点击」，
        // 避免对话框里的点击或焦点回落被误判为「点了面板外面」而把面板关掉。
        self.ignore_outside_click_until = Instant::now() + Duration::from_millis(500);
        let Some(path) = picked else {
            return;
        };
        self.add_simple_action(kind, &path);
    }

    /// 把简单动作追加到面板并落盘。
    pub(super) fn add_simple_action(&mut self, kind: SimpleActionKind, path: &Path) {
        let action = build_simple_action(kind, path, &self.config.actions);
        self.commit_new_action(action);
    }

    /// 从「已安装的软件」列表添加打开软件动作：名称用软件显示名而不是 exe 文件名。
    fn add_installed_app(&mut self, app: &InstalledApp) {
        let mut action =
            build_simple_action(SimpleActionKind::Launch, &app.path, &self.config.actions);
        action.name = short_name(&app.name, 12);
        action.description = truncate_chars(&format!("启动 {}", app.name), 48);
        // 扫描阶段已批量提取好软件图标，直接沿用，不必再启动脚本单独提取一次
        if let Some(icon) = &app.icon {
            action.icon_image = Some(icon.clone());
        }
        if let Err(e) = action.validate() {
            self.set_toast(super::ToastKind::Error, e.to_string());
            return;
        }
        self.commit_new_action(action);
    }

    /// 追加新动作并落盘；若是「打开软件」单步动作则后台提取软件图标，完成后回填。
    fn commit_new_action(&mut self, action: Action) {
        if self.config.actions.len() >= MAX_ACTIONS {
            self.set_toast(
                super::ToastKind::Error,
                format!("面板已满（4×4 共 {MAX_ACTIONS} 格），请先删除部分动作"),
            );
            return;
        }
        let name = action.name.clone();
        let action_id = action.id.clone();
        let launch_target = if action.icon_image.is_none() {
            crate::icon::simple_launch_target(&action)
        } else {
            None
        };
        self.config.actions.push(action);
        if self.persist() {
            if let Some(target) = launch_target {
                self.spawn_launch_icon_extraction(action_id, target);
            }
            self.set_toast(
                super::ToastKind::Success,
                format!("已添加「{name}」到面板，右键方格可编辑"),
            );
        }
    }

    /// 在后台线程提取目标程序图标（PowerShell 冷启动约 1 秒，不能卡住 UI）；
    /// 成功后经 `AppEvent::IconExtracted` 回填并落盘，失败则保留内置矢量图标。
    fn spawn_launch_icon_extraction(&self, action_id: String, target: PathBuf) {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("quicker-icon".to_owned())
            .spawn(move || {
                let result = crate::icon::extract_file_icon(&target);
                if tx
                    .send(super::AppEvent::IconExtracted { action_id, result })
                    .is_err()
                {
                    log::debug!("事件通道已关闭，图标提取结果丢弃");
                }
                ctx.request_repaint();
            });
        if let Err(e) = spawned {
            log::warn!("无法启动图标提取线程：{e}");
        }
    }
}

/// 已安装软件列表的一行（36 高 + 系统 8px 行距 = 44px 节距）；返回是否被点击。
fn app_picker_row(ui: &mut Ui, pal: &Palette, app: &InstalledApp) -> bool {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 36.0), Sense::click());
    let t = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("h"), resp.hovered(), 0.12);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let icon = app.icon.as_ref().and_then(|image| {
        icons::cached_bitmap(
            ui.ctx(),
            Id::unique(("app_picker_icon", app.path.as_path())),
            image,
        )
    });
    let p = ui.painter();
    let r = rect.shrink2(vec2(0.0, 1.0));
    if t > 0.01 {
        p.rect(
            r,
            CornerRadius::same(9),
            pal.accent_soft((8.0 + 24.0 * t) as u8),
            Stroke::NONE,
            StrokeKind::Inside,
        );
    }
    let chip = Rect::from_center_size(pos2(r.left() + 4.0 + 14.0, r.center().y), vec2(28.0, 28.0));
    if let Some(texture) = &icon {
        p.rect(
            chip,
            CornerRadius::same(8),
            pal.surface_raised,
            Stroke::new(1.0, pal.border),
            StrokeKind::Inside,
        );
        icons::paint_bitmap(p, chip.center(), 20.0, texture);
    } else {
        p.rect(
            chip,
            CornerRadius::same(8),
            pal.surface_raised,
            Stroke::new(1.0, pal.border),
            StrokeKind::Inside,
        );
        draw_icon(
            p,
            chip.center(),
            14.0,
            Glyph::Box,
            mix(pal.text_muted, pal.accent_text, t),
            1.6,
        );
    }
    let text_x = chip.right() + 10.0;
    let max_w = (r.right() - 8.0 - text_x).max(20.0);
    let name_font = theme::font_semibold(12.5);
    let name = icons::fit_text(p, &app.name, name_font.clone(), max_w);
    p.text(
        pos2(text_x, r.center().y - 7.5),
        Align2::LEFT_CENTER,
        name,
        name_font,
        pal.text,
    );
    let path_text = app.path.display().to_string();
    let path_font = theme::font_body(10.5);
    let path_fitted = icons::fit_text(p, &path_text, path_font.clone(), max_w);
    p.text(
        pos2(text_x, r.center().y + 8.0),
        Align2::LEFT_CENTER,
        path_fitted,
        path_font,
        pal.text_faint,
    );
    resp.on_hover_text(path_text).clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_size_is_fixed_4x4() {
        // 4 列 4 行：宽 = 8*2 + 4*100 + 3*4 = 428；高 = 46 + 4*94 + 3*4 + 24 + 4 = 462
        assert_eq!(panel_window_size(), vec2(428.0, 462.0));
        assert_eq!(MAX_ACTIONS, GRID_COLS * GRID_ROWS);
        assert_eq!(MAX_ACTIONS, 16);
    }

    #[test]
    fn reset_clears_all_menus() {
        let mut ui = PanelUi {
            menu: Some(TileMenu {
                action_id: "a".to_owned(),
                pos: pos2(1.0, 2.0),
                just_opened: true,
            }),
            create_menu: Some(CreateMenu {
                pos: pos2(3.0, 4.0),
                just_opened: true,
            }),
            paste_menu: Some(PasteMenu {
                slot: 1,
                pos: pos2(5.0, 6.0),
                candidate: Err("无效".to_owned()),
                just_opened: true,
            }),
            app_picker: Some(AppPicker::default()),
        };
        ui.reset_for_open();
        assert!(ui.menu.is_none());
        assert!(ui.create_menu.is_none());
        assert!(ui.paste_menu.is_none());
        assert!(ui.app_picker.is_none());
    }

    #[test]
    fn pasted_action_validates_structure_plugins_and_static_params() {
        let registry = PluginRegistry::with_builtins();
        let valid = r#"{
            "id": "a-source",
            "name": "打开记事本",
            "icon": "file",
            "color": "sky",
            "description": "测试粘贴",
            "steps": [{"plugin": "launch", "params": {"path": "C:\\Windows\\System32\\notepad.exe"}}]
        }"#;
        let action = parse_pasted_action(valid, &registry).expect("合法动作配置应可粘贴");
        assert_eq!(action.name, "打开记事本");
        assert_eq!(action.steps.len(), 1);

        // 省略 id 也能解析（粘贴时会重新分配）
        let without_id = r#"{"name":"等待","steps":[{"plugin":"wait","params":{"ms":200}}]}"#;
        let action = parse_pasted_action(without_id, &registry).expect("省略 id 应可粘贴");
        assert_eq!(action.name, "等待");
        assert!(action.id.is_empty());

        // 模板参数跳过静态校验，但结构仍要合法
        let templated = r#"{"name":"打开上一步网址","steps":[
            {"plugin":"clipboard","params":{}},
            {"plugin":"open","params":{"target":"{{prev}}"}}
        ]}"#;
        assert!(parse_pasted_action(templated, &registry).is_ok());

        // 各类不符合规范的输入
        let cases = [
            ("", "剪贴板为空"),
            ("not json", "不是合法的动作配置 JSON"),
            (r#"{"name":"空步骤","steps":[]}"#, "至少需要 1 个步骤"),
            (
                r#"{"name":"","steps":[{"plugin":"wait","params":{"ms":1}}]}"#,
                "名称不能为空",
            ),
            (
                r#"{"name":"未知插件","steps":[{"plugin":"ghost","params":{}}]}"#,
                "不存在",
            ),
            (
                r#"{"name":"坏参数","steps":[{"plugin":"wait","params":{}}]}"#,
                "不符合插件要求",
            ),
            (
                r#"{"name":"坏图标","steps":[{"plugin":"wait","params":{"ms":1}}],"icon_image":{"width":4,"height":4,"rgba":"!!!"}}"#,
                "图标数据无效",
            ),
        ];
        for (text, expected) in cases {
            let err = parse_pasted_action(text, &registry).expect_err("应拒绝不规范配置");
            assert!(err.contains(expected), "错误「{err}」应包含「{expected}」");
        }
    }

    #[test]
    fn action_clipboard_json_roundtrips() {
        let mut action = Action::new(
            &[],
            " 以图搜图 ",
            IconId::Globe,
            Accent::Sky,
            vec![Step::new("screenshot", json!({}))],
        );
        action.description = " 截图搜索 ".to_owned();
        let json = action.to_clipboard_json().expect("序列化");
        assert!(json.contains("\"name\": \"以图搜图\""), "{json}");
        let parsed = Action::from_clipboard_json(&json).expect("反序列化");
        assert_eq!(parsed.name, "以图搜图");
        assert_eq!(parsed.description, "截图搜索");
        assert_eq!(parsed.id, action.id);
        assert_eq!(parsed.steps, action.steps);
    }

    #[test]
    fn filter_apps_matches_name_and_path_case_insensitively() {
        let apps = vec![
            InstalledApp {
                name: "QQ".to_owned(),
                path: PathBuf::from(r"D:\software\NTQQ\QQ.exe"),
                icon: None,
            },
            InstalledApp {
                name: "微信".to_owned(),
                path: PathBuf::from(r"D:\Apps\WeChat\WeChat.exe"),
                icon: None,
            },
            InstalledApp {
                name: "Visual Studio Code".to_owned(),
                path: PathBuf::from(r"C:\Program Files\Microsoft VS Code\Code.exe"),
                icon: None,
            },
        ];
        assert_eq!(filter_apps(&apps, "").len(), 3, "空关键字返回全部");
        assert_eq!(filter_apps(&apps, "  ").len(), 3, "纯空白返回全部");
        let names = |q: &str| -> Vec<String> {
            filter_apps(&apps, q)
                .into_iter()
                .map(|a| a.name.clone())
                .collect()
        };
        assert_eq!(names("qq"), vec!["QQ"], "名称忽略大小写");
        assert_eq!(names("WECHAT"), vec!["微信"], "exe 文件名 / 路径匹配");
        assert_eq!(names("visual"), vec!["Visual Studio Code"]);
        assert_eq!(names("code.exe"), vec!["Visual Studio Code"]);
        assert!(names("不存在的软件").is_empty());
    }

    #[test]
    fn menu_position_is_clamped_inside_panel() {
        let panel = Rect::from_min_size(Pos2::ZERO, panel_window_size());
        let inside = clamp_menu_pos(pos2(100.0, 120.0), panel, 200.0, 240.0);
        assert_eq!(inside, pos2(100.0, 120.0));

        let top_left = clamp_menu_pos(pos2(-50.0, -20.0), panel, 200.0, 240.0);
        assert_eq!(top_left, pos2(8.0, 8.0));

        let bottom_right = clamp_menu_pos(pos2(9999.0, 9999.0), panel, 200.0, 240.0);
        assert_eq!(bottom_right, pos2(428.0 - 8.0 - 200.0, 462.0 - 8.0 - 240.0));
    }

    #[test]
    fn build_simple_action_for_launch() {
        let path = Path::new(r"D:\Tools\VSCode\Code.exe");
        let action = build_simple_action(SimpleActionKind::Launch, path, &[]);
        assert_eq!(action.name, "Code");
        assert_eq!(action.icon, IconId::Play);
        assert_eq!(action.color, Accent::Green);
        assert_eq!(action.description, "启动 Code.exe");
        assert_eq!(action.steps.len(), 1);
        assert_eq!(action.steps[0].plugin, "launch");
        assert_eq!(
            action.steps[0].params,
            json!({"path": r"D:\Tools\VSCode\Code.exe"})
        );
        action.validate().expect("生成的动作应合法");
        assert!(action.id.starts_with("a-"));
    }

    #[test]
    fn build_simple_action_for_file_and_folder_rotates_accent() {
        let existing = vec![build_simple_action(
            SimpleActionKind::Launch,
            Path::new(r"C:\a.exe"),
            &[],
        )];
        let file = build_simple_action(
            SimpleActionKind::OpenFile,
            Path::new(r"D:\文档\季度报告.docx"),
            &existing,
        );
        assert_eq!(file.name, "季度报告");
        assert_eq!(file.icon, IconId::File);
        assert_eq!(file.color, Accent::Sky, "第二个动作轮到第二个强调色");
        assert_eq!(file.steps[0].plugin, "open");
        assert_eq!(
            file.steps[0].params,
            json!({"target": r"D:\文档\季度报告.docx"})
        );
        assert_ne!(file.id, existing[0].id);

        let folder = build_simple_action(
            SimpleActionKind::OpenFolder,
            Path::new(r"D:\work"),
            &existing,
        );
        assert_eq!(folder.name, "work");
        assert_eq!(folder.icon, IconId::Folder);
        assert!(folder.description.starts_with("打开文件夹"));
        assert_eq!(folder.steps[0].params, json!({"target": r"D:\work"}));
    }

    #[test]
    fn simple_action_name_is_truncated_and_never_empty() {
        let long = build_simple_action(
            SimpleActionKind::OpenFile,
            Path::new("C:/very-long-file-name-that-exceeds-limit.pdf"),
            &[],
        );
        assert_eq!(long.name.chars().count(), 12, "{}", long.name);
        assert!(long.name.ends_with('…'));
        long.validate().expect("截断后合法");

        let no_stem = build_simple_action(SimpleActionKind::OpenFolder, Path::new("C:/"), &[]);
        assert!(!no_stem.name.is_empty());
        no_stem.validate().expect("兜底名称合法");
    }

    #[test]
    fn accent_cycles_through_all_six_colors() {
        let mut existing: Vec<Action> = Vec::new();
        for i in 0..7 {
            let action =
                build_simple_action(SimpleActionKind::Launch, Path::new("C:/app.exe"), &existing);
            assert_eq!(action.color, Accent::ALL[i % Accent::ALL.len()]);
            existing.push(action);
        }
    }
}
