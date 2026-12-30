//! 自绘控件库：按钮、图标按钮、胶囊标签、输入框、横幅、菜单项、加载动画与 Toast。
//!
//! 统一遵循设计规范：8px 间距节奏、10~14px 圆角、150ms 内悬停过渡、
//! 按下有反馈、禁用态降低不透明度、所有可点击目标带手型光标。

use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{
    pos2, vec2, Align2, Area, Color32, Context, CornerRadius, CursorIcon, Frame, Id, Margin, Order,
    Pos2, Rect, Response, RichText, Sense, Shadow, Shape, Stroke, StrokeKind, TextEdit, Ui, Vec2,
};

use super::icons::{draw_icon, Glyph};
use super::theme::{self, mix, Palette};

/// 按钮视觉类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    /// 主操作：强调色实心。
    Primary,
    /// 次操作：浅色底 + 描边。
    Secondary,
    /// 幽灵按钮：仅悬停时出现浅底。
    Ghost,
    /// 危险操作：红色系。
    Danger,
    /// 柔和强调：强调色浅底。
    Soft,
}

/// 横幅类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BannerKind {
    /// 信息 / 提示。
    Info,
    /// 警告。
    Warning,
    /// 错误。
    Error,
}

/// Toast 类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    /// 普通信息。
    Info,
    /// 成功。
    Success,
    /// 错误。
    Error,
}

/// 一条短暂提示（显示在窗口底部居中，只读、无交互按钮）。
#[derive(Debug, Clone)]
pub struct Toast {
    /// 类型（决定图标与颜色）。
    pub kind: ToastKind,
    /// 文本内容。
    pub text: String,
    /// `ctx.input(|i| i.time)` 时间戳，超过后自动消失。
    pub expires_at: f64,
}

fn button_colors(
    pal: &Palette,
    kind: ButtonKind,
    t: f32,
    pressed: bool,
) -> (Color32, Color32, Color32) {
    match kind {
        ButtonKind::Primary => {
            let base = mix(pal.accent, mix(pal.accent, pal.accent_text, 0.4), t);
            let base = if pressed {
                mix(base, Color32::BLACK, 0.16)
            } else {
                base
            };
            (base, pal.on_accent, Color32::TRANSPARENT)
        }
        ButtonKind::Secondary => {
            let bg = mix(pal.surface_raised, pal.surface_hover, t);
            let bg = if pressed {
                mix(bg, pal.surface, 0.3)
            } else {
                bg
            };
            (
                bg,
                pal.text,
                mix(pal.border, pal.border_strong, t.max(0.25)),
            )
        }
        ButtonKind::Ghost => {
            let a = (t * 24.0) as u8;
            let bg = if pressed {
                pal.tint(pal.text, 34)
            } else {
                pal.tint(pal.text, a)
            };
            (
                bg,
                mix(pal.text_muted, pal.text, t.max(0.35)),
                Color32::TRANSPARENT,
            )
        }
        ButtonKind::Danger => {
            let bg = mix(pal.danger_soft, pal.tint(pal.danger_text, 56), t);
            let bg = if pressed {
                mix(bg, pal.danger_text, 0.2)
            } else {
                bg
            };
            (bg, pal.danger_text, pal.tint(pal.danger_text, 84))
        }
        ButtonKind::Soft => {
            let bg = mix(pal.accent_soft(30), pal.accent_soft(58), t);
            let bg = if pressed {
                mix(bg, pal.accent_text, 0.25)
            } else {
                bg
            };
            (bg, pal.accent_text, pal.accent_soft(84))
        }
    }
}

/// 绘制一个带文案（可选图标）的按钮，可指定高度与是否可用。
pub fn button_sized(
    ui: &mut Ui,
    pal: &Palette,
    enabled: bool,
    label: &str,
    icon: Option<Glyph>,
    kind: ButtonKind,
    height: f32,
) -> Response {
    let (_, fg_static, _) = button_colors(pal, kind, 0.0, false);
    let fg_static = if enabled {
        fg_static
    } else {
        pal.fade(fg_static, 0.42)
    };
    let font = theme::font_semibold(13.0);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font, fg_static);
    let icon_w = if icon.is_some() { 15.0 + 6.0 } else { 0.0 };
    let width = (28.0 + icon_w + galley.size().x).max(height);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), sense);

    let hovered = enabled && resp.hovered();
    let t = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("hover"), hovered, 0.12);
    if hovered {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let pressed = enabled && resp.is_pointer_button_down_on();

    let (bg, fg, border) = button_colors(pal, kind, t, pressed);
    let (bg, fg, border) = if enabled {
        (bg, fg, border)
    } else {
        (
            pal.fade(bg, 0.45),
            pal.fade(fg, 0.45),
            pal.fade(border, 0.45),
        )
    };

    let p = ui.painter();
    let r = rect.shrink(0.5);
    p.rect(
        r,
        CornerRadius::same(10),
        bg,
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );

    let content_w = icon_w + galley.size().x;
    let x0 = rect.center().x - content_w / 2.0;
    if let Some(g) = icon {
        draw_icon(p, pos2(x0 + 7.5, rect.center().y), 15.0, g, fg, 1.7);
    }
    p.galley(
        pos2(x0 + icon_w, rect.center().y - galley.size().y / 2.0),
        galley,
        fg,
    );
    resp
}

/// 标准高度（34px）的按钮，始终可用。
pub fn button(
    ui: &mut Ui,
    pal: &Palette,
    label: &str,
    icon: Option<Glyph>,
    kind: ButtonKind,
) -> Response {
    button_sized(ui, pal, true, label, icon, kind, 34.0)
}

/// 可禁用状态的按钮。
pub fn button_ex(
    ui: &mut Ui,
    pal: &Palette,
    enabled: bool,
    label: &str,
    icon: Option<Glyph>,
    kind: ButtonKind,
) -> Response {
    button_sized(ui, pal, enabled, label, icon, kind, 34.0)
}

/// 正方形图标按钮（表格 / 卡片头部的操作按钮）。
pub fn icon_button(
    ui: &mut Ui,
    pal: &Palette,
    glyph: Glyph,
    box_size: f32,
    tooltip: &str,
    kind: ButtonKind,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(box_size, box_size), Sense::click());
    let t = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("hover"), resp.hovered(), 0.12);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let pressed = resp.is_pointer_button_down_on();
    let (bg, fg, border) = match kind {
        ButtonKind::Danger => (
            mix(pal.danger_soft, pal.tint(pal.danger_text, 56), t),
            pal.danger_text,
            Color32::TRANSPARENT,
        ),
        _ => {
            let a = (t * 26.0) as u8;
            let bg = if pressed {
                pal.tint(pal.text, 36)
            } else {
                pal.tint(pal.text, a)
            };
            (
                bg,
                mix(pal.text_muted, pal.text, t.max(0.3)),
                Color32::TRANSPARENT,
            )
        }
    };
    let p = ui.painter();
    let r = rect.shrink(1.0);
    p.rect(
        r,
        CornerRadius::same(8),
        bg,
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    draw_icon(
        p,
        rect.center(),
        (box_size * 0.52).max(13.0),
        glyph,
        fg,
        1.7,
    );
    if tooltip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tooltip)
    }
}

/// 胶囊标签（示例提示、分段选项、筛选）。
pub fn chip(ui: &mut Ui, pal: &Palette, label: &str, selected: bool) -> Response {
    let fg_base = if selected {
        pal.accent_text
    } else {
        pal.text_muted
    };
    let font = theme::font_body(12.0);
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, fg_base);
    let width = galley.size().x + 22.0;
    let height = 28.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let t = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("hover"), resp.hovered(), 0.12);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let (bg, border, fg) = if selected {
        (
            mix(pal.accent_soft(44), pal.accent_soft(64), t),
            pal.accent_soft(120),
            pal.accent_text,
        )
    } else {
        (
            mix(pal.surface_raised, pal.surface_hover, t),
            mix(pal.border, pal.border_strong, t),
            mix(pal.text_muted, pal.text, t),
        )
    };
    let p = ui.painter();
    p.rect(
        rect.shrink(0.5),
        CornerRadius::same(14),
        bg,
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    p.galley(
        pos2(
            rect.center().x - galley.size().x / 2.0,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        fg,
    );
    resp
}

/// 小型圆角徽标（步骤数、类型标记等），由调用方放在水平布局中。
pub fn badge(ui: &mut Ui, pal: &Palette, text: &str, fg: Color32, bg: Color32) -> Response {
    let font = theme::font_semibold(10.5);
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, fg);
    let (rect, resp) = ui.allocate_exact_size(
        vec2(galley.size().x + 12.0, galley.size().y + 5.0),
        Sense::hover(),
    );
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(6), bg);
    p.galley(
        pos2(
            rect.center().x - galley.size().x / 2.0,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        pal.text,
    );
    resp
}

/// 单行输入框的内边距：左右 10、上下 8。
///
/// 上下边距特意用 8 而不是 7：egui 计算输入框最小内高时用的字体行高（16px）比实际
/// 文字 galley 高度（15px，等宽字体下更明显）多 1px，那多出来的 1px 总是落在文字下方，
/// 加上像素取整，7px 边距在 125% / 150% / 200% DPI 下文字整体偏上 0.3~1.2px；
/// 8px 边距让内容区与行高对齐，各 DPI 下文字都能垂直居中（见单元测试）。
pub const INPUT_MARGIN: Margin = Margin::symmetric(10, 8);

/// 单行输入框（跟随主题样式）。
pub fn text_input(
    ui: &mut Ui,
    pal: &Palette,
    id: Id,
    value: &mut String,
    hint: &str,
    width: f32,
) -> Response {
    ui.add(
        TextEdit::singleline(value)
            .id(id)
            .hint_text(
                RichText::new(hint)
                    .color(pal.text_faint)
                    .font(theme::font_body(12.5)),
            )
            .font(theme::font_body(13.0))
            .text_color(pal.text)
            .desired_width(width)
            .margin(INPUT_MARGIN),
    )
}

/// 多行输入框。
pub fn text_area(
    ui: &mut Ui,
    pal: &Palette,
    id: Id,
    value: &mut String,
    hint: &str,
    width: f32,
    rows: usize,
) -> Response {
    ui.add(
        TextEdit::multiline(value)
            .id(id)
            .hint_text(
                RichText::new(hint)
                    .color(pal.text_faint)
                    .font(theme::font_body(13.0)),
            )
            .font(theme::font_body(13.0))
            .text_color(pal.text)
            .desired_width(width)
            .desired_rows(rows)
            .margin(Margin::same(10)),
    )
}

/// 内联横幅：左侧图标 + 自动换行的说明文字，整行宽度。
pub fn banner(ui: &mut Ui, pal: &Palette, kind: BannerKind, text: &str) -> Response {
    let (icon, fg, bg, border) = match kind {
        BannerKind::Info => (
            Glyph::Info,
            pal.accent_text,
            pal.accent_soft(26),
            pal.accent_soft(72),
        ),
        BannerKind::Warning => (
            Glyph::Alert,
            pal.warning,
            pal.tint(pal.warning, 24),
            pal.tint(pal.warning, 78),
        ),
        BannerKind::Error => (
            Glyph::Alert,
            pal.danger_text,
            pal.danger_soft,
            pal.tint(pal.danger_text, 78),
        ),
    };
    let width = ui.available_width().max(80.0);
    let text_w = (width - 24.0 - 18.0 - 8.0).max(40.0);
    let galley = ui
        .painter()
        .layout(text.to_owned(), theme::font_body(12.5), pal.text, text_w);
    let height = galley.size().y.max(18.0) + 20.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let p = ui.painter();
    p.rect(
        rect,
        CornerRadius::same(10),
        bg,
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    draw_icon(
        p,
        pos2(rect.left() + 12.0 + 8.0, rect.top() + 10.0 + 9.0),
        17.0,
        icon,
        fg,
        1.8,
    );
    p.galley(
        pos2(rect.left() + 12.0 + 18.0 + 8.0, rect.top() + 10.0),
        galley,
        pal.text,
    );
    resp
}

/// 右键菜单里的一行（图标 + 文字）。
pub fn menu_item(ui: &mut Ui, pal: &Palette, glyph: Glyph, label: &str, danger: bool) -> Response {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 32.0), Sense::click());
    let t = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("hover"), resp.hovered(), 0.1);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let (bg, fg) = if danger {
        (pal.fade(pal.danger_soft, t), pal.danger_text)
    } else {
        (
            pal.fade(pal.surface_hover, t),
            mix(pal.text_muted, pal.text, t),
        )
    };
    let p = ui.painter();
    p.rect(
        rect,
        CornerRadius::same(8),
        bg,
        Stroke::NONE,
        StrokeKind::Inside,
    );
    draw_icon(
        p,
        pos2(rect.left() + 17.0, rect.center().y),
        15.0,
        glyph,
        fg,
        1.7,
    );
    p.text(
        pos2(rect.left() + 34.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        theme::font_body(12.5),
        fg,
    );
    resp
}

/// 不可点击的菜单项：灰色文字 + 无悬停高亮（用于说明当前没有可执行操作）。
pub fn menu_item_disabled(ui: &mut Ui, pal: &Palette, glyph: Glyph, label: &str) -> Response {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
    let fg = mix(pal.text_faint, pal.surface, 0.28);
    let p = ui.painter();
    draw_icon(
        p,
        pos2(rect.left() + 17.0, rect.center().y),
        15.0,
        glyph,
        fg,
        1.7,
    );
    p.text(
        pos2(rect.left() + 34.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        theme::font_body(12.5),
        fg,
    );
    resp
}

/// 旋转加载指示器（自动请求重绘）。
pub fn spinner(ui: &mut Ui, pal: &Palette, size: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let t = ui.ctx().input(|i| i.time) as f32;
    let p = ui.painter();
    let c = rect.center();
    let r = size * 0.36;
    p.circle_stroke(c, r, Stroke::new(2.0, pal.accent_soft(56)));
    let n = 24;
    let start = t * 4.2;
    let arc: Vec<Pos2> = (0..=n)
        .map(|i| {
            let a = start + std::f32::consts::TAU * 0.72 * i as f32 / n as f32;
            pos2(c.x + r * a.cos(), c.y + r * a.sin())
        })
        .collect();
    p.add(Shape::line(arc, Stroke::new(2.0, pal.accent_text)));
    ui.ctx().request_repaint();
    resp
}

/// 绘制窗口底部的 Toast（自动过期由调用方负责）。
pub fn show_toast(ctx: &Context, pal: &Palette, toast: &Toast) {
    let (glyph, color) = match toast.kind {
        ToastKind::Info => (Glyph::Info, pal.accent_text),
        ToastKind::Success => (Glyph::Check, pal.success),
        ToastKind::Error => (Glyph::Alert, pal.danger_text),
    };
    Area::new(Id::unique("app_toast"))
        .order(Order::Foreground)
        .interactable(false)
        .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -16.0))
        .show(ctx, |ui| {
            Frame::new()
                .fill(pal.surface_raised)
                .stroke(Stroke::new(1.0, pal.border_strong))
                .corner_radius(12)
                .inner_margin(Margin::symmetric(14, 9))
                .show(ui, |ui| {
                    ui.set_max_width(420.0);
                    ui.horizontal(|ui| {
                        let (r, p) = ui.allocate_painter(vec2(16.0, 18.0), Sense::hover());
                        draw_icon(&p, r.rect.center(), 16.0, glyph, color, 1.8);
                        let galley = ui.painter().layout(
                            toast.text.clone(),
                            theme::font_body(12.5),
                            pal.text,
                            360.0,
                        );
                        let (text_rect, _) = ui.allocate_exact_size(
                            galley.size().max(vec2(20.0, 18.0)),
                            Sense::hover(),
                        );
                        ui.painter().galley(text_rect.min, galley, pal.text);
                    });
                });
        });
}

/// 空状态提示块：图标圆底 + 标题 + 自动换行的说明，全部按同一中轴线手工居中绘制。
///
/// 与 egui 的 `vertical_centered` 不同，这里图标、标题与多行说明都严格对齐到
/// 「当前可用宽度的中点」，在左右两栏并排显示时也能保持对齐。
pub fn empty_state(ui: &mut Ui, pal: &Palette, glyph: Glyph, title: &str, hint: &str) {
    let width = ui.available_width().max(96.0);
    let title_font = theme::font_semibold(14.0);
    let title_galley = ui
        .painter()
        .layout_no_wrap(title.to_owned(), title_font, pal.text);
    let title_size = title_galley.size();

    let hint_wrap = (width - 32.0).clamp(96.0, 250.0);
    // 注意：wrap 后按左对齐排版，再把整个文本块居中绘制。
    // 不能用 `LayoutJob::halign = Center`：它会把每行坐标围绕 0 居中（出现负 x），
    // 而 galley.size() 仍是块宽，导致 `cx - 宽/2` 绘制时整体向左偏移半个块宽。
    let mut job = LayoutJob::default();
    job.wrap.max_width = hint_wrap;
    job.append(
        hint,
        0.0,
        TextFormat {
            font_id: theme::font_body(12.0),
            color: pal.text_muted,
            ..TextFormat::default()
        },
    );
    let hint_galley = ui.painter().layout_job(job);

    let radius = 28.0;
    let gap_icon_title = 12.0;
    let gap_title_hint = 6.0;
    let total_h =
        radius * 2.0 + gap_icon_title + title_size.y + gap_title_hint + hint_galley.size().y;
    let (rect, _) = ui.allocate_exact_size(vec2(width, total_h), Sense::hover());
    let p = ui.painter();
    let cx = rect.center().x;
    let icon_center = pos2(cx, rect.top() + radius);
    p.circle_filled(icon_center, radius, pal.surface_raised);
    p.circle_stroke(icon_center, radius, Stroke::new(1.0, pal.border));
    draw_icon(p, icon_center, 24.0, glyph, pal.text_faint, 1.7);

    let title_y = icon_center.y + radius + gap_icon_title;
    p.galley(
        pos2(cx - title_size.x / 2.0, title_y),
        title_galley,
        pal.text,
    );
    let hint_y = title_y + title_size.y + gap_title_hint;
    p.galley(
        pos2(cx - hint_galley.size().x / 2.0, hint_y),
        hint_galley,
        pal.text_muted,
    );
}

/// 便捷：取一个带描边的卡片 `Frame`。
pub fn card_frame(pal: &Palette, margin: i8) -> Frame {
    Frame::new()
        .fill(pal.surface)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(14)
        .inner_margin(Margin::same(margin))
}

/// 便捷：浅色内嵌卡片（用于步骤卡片等）。
pub fn inset_frame(pal: &Palette, margin: i8) -> Frame {
    Frame::new()
        .fill(pal.surface_raised)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(12)
        .inner_margin(Margin::same(margin))
}

/// 把滑杆上的像素位置换算为对齐到 `step` 的数值（纯函数，便于测试）。
#[must_use]
pub fn slider_value_at(
    px: f32,
    track_left: f32,
    track_width: f32,
    min: u64,
    max: u64,
    step: u64,
) -> u64 {
    if max <= min || track_width <= 0.0 {
        return min;
    }
    let t = f64::from(((px - track_left) / track_width).clamp(0.0, 1.0));
    let raw = min as f64 + t * (max - min) as f64;
    let step = step.max(1) as f64;
    let snapped = ((raw - min as f64 + step / 2.0) / step).floor() * step + min as f64;
    (snapped.round().max(min as f64) as u64).min(max)
}

/// 自绘整数滑杆：可见轨道 + 强调色填充进度 + 圆形手柄，支持点击定位与按住拖动。
///
/// 不用 egui 内置 `Slider`：它的轨道颜色来自 `Visuals`，在本项目的浅色令牌下几乎不可见。
pub fn slider_u64(
    ui: &mut Ui,
    pal: &Palette,
    value: &mut u64,
    min: u64,
    max: u64,
    step: u64,
    width: f32,
) -> Response {
    let height = 28.0;
    let (rect, mut resp) = ui.allocate_exact_size(vec2(width, height), Sense::click_and_drag());
    let track = Rect::from_min_max(
        pos2(rect.left() + 7.0, rect.center().y - 3.5),
        pos2(rect.right() - 7.0, rect.center().y + 3.5),
    );

    let old = *value;
    if resp.clicked() || resp.dragged() {
        if let Some(pos) = resp.interact_pointer_pos() {
            *value = slider_value_at(pos.x, track.left(), track.width(), min, max, step);
        }
    }
    if *value != old {
        resp.mark_changed();
    }

    let t = if max > min {
        ((*value).clamp(min, max) - min) as f32 / (max - min) as f32
    } else {
        0.0
    };
    let active = resp.hovered() || resp.dragged();
    let grow = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("hover"), active, 0.12);
    if active {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    let p = ui.painter();
    // 轨道底色
    p.rect_filled(
        track,
        CornerRadius::same(4),
        pal.fade(pal.border_strong, 0.5),
    );
    // 已选进度
    let handle_x = track.left() + track.width() * t;
    if handle_x > track.left() + 0.5 {
        let fill = Rect::from_min_max(track.min, pos2(handle_x, track.max.y));
        p.rect_filled(fill, CornerRadius::same(4), pal.accent_text);
    }
    // 手柄
    let radius = 8.0 + 1.5 * grow;
    let center = pos2(handle_x, rect.center().y);
    if grow > 0.01 {
        let sh = Shadow {
            offset: [0, 2],
            blur: 8,
            spread: 0,
            color: pal.fade(pal.shadow, grow * 0.8),
        };
        p.add(sh.as_shape(
            Rect::from_center_size(center, vec2(radius * 2.0, radius * 2.0)),
            CornerRadius::same(radius as u8),
        ));
    }
    p.circle_filled(center, radius, pal.surface);
    p.circle_stroke(center, radius, Stroke::new(2.0, pal.accent_text));
    resp
}

/// 开关式切换控件（开：强调色轨道 + 白色圆钮居右；关：灰色轨道 + 圆钮居左）。
///
/// 点击切换 `value` 并标记 `changed()`；圆钮位置带 140ms 过渡动画。
pub fn toggle_switch(ui: &mut Ui, pal: &Palette, value: &mut bool) -> Response {
    let (rect, mut resp) = ui.allocate_exact_size(vec2(44.0, 24.0), Sense::click());
    if resp.clicked() {
        *value = !*value;
        resp.mark_changed();
    }
    let t = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("on"), *value, 0.14);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let p = ui.painter();
    let track = mix(pal.fade(pal.border_strong, 0.55), pal.accent_text, t);
    p.rect(
        rect,
        CornerRadius::same(12),
        track,
        Stroke::NONE,
        StrokeKind::Inside,
    );
    let center = pos2(
        rect.left() + 12.0 + (rect.width() - 24.0) * t,
        rect.center().y,
    );
    p.circle_filled(center, 8.5, Color32::WHITE);
    p.circle_stroke(center, 8.5, Stroke::new(1.0, pal.fade(pal.text, 0.12)));
    resp
}

/// 便捷：固定尺寸的占位盒（用于对齐图标与文字）。
pub fn spacer(ui: &mut Ui, size: Vec2) {
    ui.allocate_exact_size(size, Sense::hover());
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Pos2, RawInput};

    fn run_frame(
        ctx: &Context,
        screen: Rect,
        events: Vec<eframe::egui::Event>,
        add: impl FnMut(&mut Ui),
    ) -> eframe::egui::FullOutput {
        let raw = RawInput {
            screen_rect: Some(screen),
            events,
            ..RawInput::default()
        };
        let mut out = ctx.run_ui(raw, add);
        out.textures_delta.clear();
        out
    }

    #[test]
    fn slider_value_at_snaps_to_step_and_clamps() {
        // 轨道 0..180 像素对应 180..1500ms，步进 10
        assert_eq!(slider_value_at(-50.0, 0.0, 180.0, 180, 1500, 10), 180);
        assert_eq!(slider_value_at(0.0, 0.0, 180.0, 180, 1500, 10), 180);
        assert_eq!(slider_value_at(180.0, 0.0, 180.0, 180, 1500, 10), 1500);
        assert_eq!(slider_value_at(500.0, 0.0, 180.0, 180, 1500, 10), 1500);
        // 中点附近：t=0.5 → 840 → 对齐到 840
        assert_eq!(slider_value_at(90.0, 0.0, 180.0, 180, 1500, 10), 840);
        // 383 → 380；387 → 390（180..1500 映射到 0..180 像素）
        let px = |v: f32| (v - 180.0) / (1500.0 - 180.0) * 180.0;
        assert_eq!(slider_value_at(px(383.0), 0.0, 180.0, 180, 1500, 10), 380);
        assert_eq!(slider_value_at(px(387.0), 0.0, 180.0, 180, 1500, 10), 390);
        assert_eq!(slider_value_at(px(381.0), 0.0, 180.0, 180, 1500, 10), 380);
        // 退化输入
        assert_eq!(slider_value_at(10.0, 0.0, 0.0, 300, 1500, 10), 300);
        assert_eq!(slider_value_at(10.0, 0.0, 100.0, 500, 500, 10), 500);
        assert_eq!(
            slider_value_at(10.0, 0.0, 100.0, 0, 100, 0),
            10,
            "step=0 按 1 处理"
        );
    }

    #[test]
    fn empty_state_text_blocks_are_centered_on_available_width() {
        let ctx = Context::default();
        let _ = theme::install_fonts(&ctx);
        let pal = theme::palette(crate::model::ThemeMode::Light);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(300.0, 260.0));
        // 模拟左栏 232 宽 + 20 左边距：可用宽度 232，中心 x = 216
        let output = run_frame(&ctx, screen, Vec::new(), |ui| {
            ui.scope_builder(
                eframe::egui::UiBuilder::new().max_rect(Rect::from_min_size(pos2(20.0, 0.0), vec2(232.0, 260.0))),
                |ui| {
                    empty_state(ui, &pal, Glyph::Sparkles, "还没有动作", "点击面板空白格的 ＋ 直接新建：打开软件、文件或文件夹；组合动作可以用 AI 生成");
                },
            );
        });
        let mut checked = 0;
        for clipped in &output.shapes {
            if let Shape::Text(text) = &clipped.shape {
                let center_x = text.pos.x + text.galley.size().x / 2.0;
                assert!(
                    (center_x - 136.0).abs() < 1.5,
                    "文本「{}」中心 x={center_x} 偏离可用区中心 136（pos.x={}, 宽={}）",
                    text.galley.text(),
                    text.pos.x,
                    text.galley.size().x
                );
                checked += 1;
            }
        }
        assert!(checked >= 2, "应至少绘制标题与说明两块文字，实际 {checked}");
    }

    #[test]
    fn slider_updates_value_on_click_and_marks_changed() {
        use eframe::egui::{Event, Modifiers, PointerButton};
        let ctx = Context::default();
        let pal = theme::palette(crate::model::ThemeMode::Light);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(260.0, 80.0));
        let mut value: u64 = 380;
        let mut changed_count = 0;

        // egui 的命中测试基于上一帧的控件矩形：因此先跑一帧「移动」注册控件，再按下、抬起。
        let pos = pos2(150.0, 30.0);
        let frames: [Vec<Event>; 3] = [
            vec![Event::PointerMoved(pos)],
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
            vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            }],
        ];
        for events in frames {
            let _ = run_frame(&ctx, screen, events, |ui| {
                let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(220.0, 40.0));
                ui.scope_builder(
                    eframe::egui::UiBuilder::new()
                        .id_salt("slider_test")
                        .max_rect(rect),
                    |ui| {
                        let resp = slider_u64(ui, &pal, &mut value, 180, 1500, 10, 200.0);
                        if resp.changed() {
                            changed_count += 1;
                        }
                    },
                );
            });
        }
        assert!(changed_count >= 1, "点击滑杆后 changed 应被标记");
        assert_ne!(value, 380, "点击滑杆中部后数值应改变");
        assert!(
            (180..=1500).contains(&value) && value.is_multiple_of(10),
            "value={value}"
        );
        // 点击位置 x=150：控件 rect 左边 10、轨道左 17、宽 186 → t≈0.715 → 约 1120ms
        assert!(
            (1050..=1190).contains(&value),
            "value={value} 应接近点击位置对应的值"
        );
    }
    #[test]
    fn singleline_input_text_is_vertically_centered() {
        // 复现 API Key 输入框（等宽 12.5 + 密码掩码）与普通输入框（正文 13）：
        // 100% 与 150% DPI 下文字（galley）中心相对输入框外框中心的偏移都必须 < 0.35 逻辑像素。
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(560.0, 160.0));
        for ppp in [1.0_f32, 1.5] {
            for (font, password) in [
                (theme::font_mono(12.5), true),
                (theme::font_body(13.0), false),
            ] {
                let ctx = Context::default();
                let _ = theme::install_fonts(&ctx);
                let pal = theme::palette(crate::model::ThemeMode::Light);
                theme::apply_style(&ctx, crate::model::ThemeMode::Light, &pal);
                ctx.set_pixels_per_point(ppp);
                let mut value = "sk-test-000000000000000000000000000000".to_owned();
                let mut measured: Option<(f32, f32)> = None;
                for _ in 0..2 {
                    let _ = run_frame(&ctx, screen, vec![], |ui| {
                        let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(400.0, 100.0));
                        ui.scope_builder(
                            eframe::egui::UiBuilder::new()
                                .id_salt("input_center_test")
                                .max_rect(rect),
                            |ui| {
                                let out = TextEdit::singleline(&mut value)
                                    .id(Id::unique("input_center_api"))
                                    .password(password)
                                    .font(font.clone())
                                    .desired_width(320.0)
                                    .margin(INPUT_MARGIN)
                                    .show(ui);
                                let r = out.response.response.rect;
                                let g = out.galley_pos;
                                let gs = out.galley.size();
                                measured = Some(((g.y + gs.y / 2.0) - r.center().y, r.height()));
                            },
                        );
                    });
                }
                let (offset, height) = measured.expect("应完成一帧输入框渲染");
                assert!(
                    offset.abs() < 0.35,
                    "ppp={ppp} font={font:?} 文字中心偏离输入框中心 {offset:+.2}px（框高 {height:.2}）"
                );
                assert!(
                    (29.0..=34.0).contains(&height),
                    "ppp={ppp} 输入框高度异常：{height:.2}"
                );
            }
        }
    }

    #[test]
    fn toggle_switch_flips_value_on_click() {
        use eframe::egui::{Event, Modifiers, PointerButton};
        let ctx = Context::default();
        let pal = theme::palette(crate::model::ThemeMode::Light);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(200.0, 80.0));
        let mut value = false;
        let mut changed = 0;
        let pos = pos2(40.0, 30.0);
        let frames: [Vec<Event>; 3] = [
            vec![Event::PointerMoved(pos)],
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
            vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            }],
        ];
        for events in frames {
            let _ = run_frame(&ctx, screen, events, |ui| {
                let rect = Rect::from_min_size(pos2(18.0, 18.0), vec2(60.0, 30.0));
                ui.scope_builder(
                    eframe::egui::UiBuilder::new()
                        .id_salt("toggle_test")
                        .max_rect(rect),
                    |ui| {
                        if toggle_switch(ui, &pal, &mut value).changed() {
                            changed += 1;
                        }
                    },
                );
            });
        }
        assert!(value, "点击后开关应变为开启");
        assert!(changed >= 1, "changed 应被标记");
    }
}
