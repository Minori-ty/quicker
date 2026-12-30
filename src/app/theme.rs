//! 设计令牌：调色板、强调色、字体与 egui 全局样式。
//!
//! 默认使用明亮的浅色主题：白底卡片 `#FFFFFF` + 浅蓝灰底 `#F1F5F9` + 深绿强调 `#15803D`
//! （文字对比度 ≥ 4.5:1）；同时保留深色主题（科技蓝灰底 `#0F172A` + 荧光绿 `#22C55E`）。
//!
//! 所有颜色都通过 [`Palette`] / [`AccentSet`] 取用，界面代码里不出现裸色值。

use std::sync::Arc;

use eframe::egui::{
    self, Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke,
    ThemePreference,
};

/// 半粗体字族名（Segoe UI Semibold + 微软雅黑 Bold）。
pub const FAMILY_SEMIBOLD: &str = "semibold";
/// 粗体字族名（Segoe UI Bold + 微软雅黑 Bold）。
pub const FAMILY_BOLD: &str = "bold";

/// 半粗体字体。
#[must_use]
pub fn font_semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(Arc::from(FAMILY_SEMIBOLD)))
}

/// 粗体字体。
#[must_use]
pub fn font_bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(Arc::from(FAMILY_BOLD)))
}

/// 正文字体。
#[must_use]
pub fn font_body(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

/// 等宽字体。
#[must_use]
pub fn font_mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

/// 在两个颜色之间线性插值（`t` 夹到 0..=1）。
#[must_use]
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let lerp =
        |x: u8, y: u8| -> u8 { (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8 };
    Color32::from_rgba_unmultiplied(
        lerp(a.r(), b.r()),
        lerp(a.g(), b.g()),
        lerp(a.b(), b.b()),
        lerp(a.a(), b.a()),
    )
}

/// 全部界面颜色的语义令牌。
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    /// 是否深色主题。
    pub is_dark: bool,
    /// 管理窗口内容区底色。
    pub bg: Color32,
    /// 管理窗口侧栏底色。
    pub sidebar: Color32,
    /// 浮窗面板 / 卡片底色。
    pub surface: Color32,
    /// 方格 / 次级卡片 / 输入框容器底色。
    pub surface_raised: Color32,
    /// 悬停态底色。
    pub surface_hover: Color32,
    /// 单行输入框底色。
    pub input_bg: Color32,
    /// 代码块底色。
    pub code_bg: Color32,
    /// 常规描边。
    pub border: Color32,
    /// 强调描边 / 悬停描边。
    pub border_strong: Color32,
    /// 主文字。
    pub text: Color32,
    /// 次要文字（4.5:1 对比度）。
    pub text_muted: Color32,
    /// 辅助 / 占位文字（仅用于非关键信息）。
    pub text_faint: Color32,
    /// 强调色（按钮填充）。
    pub accent: Color32,
    /// 强调色用于文字 / 图标时的变体。
    pub accent_text: Color32,
    /// 强调色填充上的文字。
    pub on_accent: Color32,
    /// 危险色（文字 / 图标）。
    pub danger_text: Color32,
    /// 危险色柔和底。
    pub danger_soft: Color32,
    /// 警告色。
    pub warning: Color32,
    /// 成功色。
    pub success: Color32,
    /// 阴影色（带透明度）。
    pub shadow: Color32,
    /// 模态遮罩色。
    pub scrim: Color32,
}

impl Palette {
    /// 取一个不透明颜色的半透明版本。
    #[must_use]
    pub fn with_alpha(color: Color32, alpha: u8) -> Color32 {
        Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
    }

    /// 给任意颜色套上指定透明度（常用于悬停叠层）。
    #[must_use]
    pub fn tint(&self, color: Color32, alpha: u8) -> Color32 {
        Self::with_alpha(color, alpha)
    }

    /// 强调色的半透明底（用于图标底、选中态、软按钮）。
    #[must_use]
    pub fn accent_soft(&self, alpha: u8) -> Color32 {
        Self::with_alpha(self.accent_text, alpha)
    }

    /// 按透明度缩放一个本身已带透明度的颜色。
    #[must_use]
    pub fn fade(&self, color: Color32, factor: f32) -> Color32 {
        let a = (f32::from(color.a()) * factor.clamp(0.0, 1.0)).round() as u8;
        Self::with_alpha(color, a)
    }
}

/// 某个强调色在当前主题下的四个派生色。
#[derive(Debug, Clone, Copy)]
pub struct AccentSet {
    /// 图标 / 文字主色。
    pub text: Color32,
    /// 图标底 / 选中底（半透明）。
    pub soft: Color32,
    /// 悬停时的图标底（更明显）。
    pub soft_hover: Color32,
    /// 强调描边（半透明）。
    pub border: Color32,
    /// 原始饱和色（色板展示用）。
    pub swatch: Color32,
}

/// 返回当前主题的调色板。
#[must_use]
pub fn palette(mode: crate::model::ThemeMode) -> Palette {
    match mode {
        crate::model::ThemeMode::Dark => Palette {
            is_dark: true,
            bg: Color32::from_rgb(0x0F, 0x17, 0x2A),
            sidebar: Color32::from_rgb(0x0B, 0x12, 0x20),
            surface: Color32::from_rgb(0x16, 0x20, 0x34),
            surface_raised: Color32::from_rgb(0x1D, 0x2A, 0x44),
            surface_hover: Color32::from_rgb(0x26, 0x36, 0x57),
            input_bg: Color32::from_rgb(0x0E, 0x16, 0x26),
            code_bg: Color32::from_rgb(0x0B, 0x13, 0x22),
            border: Color32::from_rgb(0x2B, 0x3A, 0x55),
            border_strong: Color32::from_rgb(0x47, 0x55, 0x69),
            text: Color32::from_rgb(0xF1, 0xF5, 0xF9),
            text_muted: Color32::from_rgb(0x9A, 0xAA, 0xBE),
            text_faint: Color32::from_rgb(0x6B, 0x7C, 0x95),
            accent: Color32::from_rgb(0x22, 0xC5, 0x5E),
            accent_text: Color32::from_rgb(0x4A, 0xDE, 0x80),
            on_accent: Color32::from_rgb(0x05, 0x2E, 0x16),
            danger_text: Color32::from_rgb(0xF8, 0x71, 0x71),
            danger_soft: Color32::from_rgba_unmultiplied(0xF8, 0x71, 0x71, 36),
            warning: Color32::from_rgb(0xFB, 0xBF, 0x24),
            success: Color32::from_rgb(0x4A, 0xDE, 0x80),
            shadow: Color32::from_rgba_unmultiplied(0x02, 0x06, 0x17, 150),
            scrim: Color32::from_rgba_unmultiplied(0x02, 0x06, 0x17, 170),
        },
        crate::model::ThemeMode::Light => Palette {
            is_dark: false,
            bg: Color32::from_rgb(0xF1, 0xF5, 0xF9),
            sidebar: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            surface: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            surface_raised: Color32::from_rgb(0xF4, 0xF7, 0xFA),
            surface_hover: Color32::from_rgb(0xE7, 0xEE, 0xF6),
            input_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            code_bg: Color32::from_rgb(0xF1, 0xF5, 0xF9),
            border: Color32::from_rgb(0xD5, 0xDE, 0xE8),
            border_strong: Color32::from_rgb(0xAF, 0xBD, 0xCD),
            text: Color32::from_rgb(0x0F, 0x17, 0x2A),
            text_muted: Color32::from_rgb(0x4B, 0x5B, 0x74),
            text_faint: Color32::from_rgb(0x69, 0x78, 0x8D),
            accent: Color32::from_rgb(0x15, 0x80, 0x3D),
            accent_text: Color32::from_rgb(0x15, 0x80, 0x3D),
            on_accent: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            danger_text: Color32::from_rgb(0xB9, 0x1C, 0x1C),
            danger_soft: Color32::from_rgba_unmultiplied(0xDC, 0x26, 0x26, 24),
            warning: Color32::from_rgb(0xB4, 0x53, 0x09),
            success: Color32::from_rgb(0x15, 0x80, 0x3D),
            shadow: Color32::from_rgba_unmultiplied(0x0F, 0x17, 0x2A, 46),
            scrim: Color32::from_rgba_unmultiplied(0x0F, 0x17, 0x2A, 110),
        },
    }
}

/// 返回某个强调色在当前主题下的派生色集合。
#[must_use]
pub fn accent_colors(accent: crate::model::Accent, pal: &Palette) -> AccentSet {
    use crate::model::Accent;
    if pal.is_dark {
        let (swatch, text) = match accent {
            Accent::Green => (
                Color32::from_rgb(0x22, 0xC5, 0x5E),
                Color32::from_rgb(0x4A, 0xDE, 0x80),
            ),
            Accent::Sky => (
                Color32::from_rgb(0x38, 0xBD, 0xF8),
                Color32::from_rgb(0x7D, 0xD3, 0xFC),
            ),
            Accent::Violet => (
                Color32::from_rgb(0xA7, 0x8B, 0xFA),
                Color32::from_rgb(0xC4, 0xB5, 0xFD),
            ),
            Accent::Amber => (
                Color32::from_rgb(0xFB, 0xBF, 0x24),
                Color32::from_rgb(0xFC, 0xD3, 0x4D),
            ),
            Accent::Rose => (
                Color32::from_rgb(0xFB, 0x71, 0x85),
                Color32::from_rgb(0xFD, 0xA4, 0xAF),
            ),
            Accent::Teal => (
                Color32::from_rgb(0x2D, 0xD4, 0xBF),
                Color32::from_rgb(0x5E, 0xEA, 0xD4),
            ),
        };
        AccentSet {
            text,
            soft: Palette::with_alpha(text, 34),
            soft_hover: Palette::with_alpha(text, 54),
            border: Palette::with_alpha(text, 96),
            swatch,
        }
    } else {
        let swatch = match accent {
            Accent::Green => Color32::from_rgb(0x16, 0xA3, 0x4A),
            Accent::Sky => Color32::from_rgb(0x02, 0x84, 0xC7),
            Accent::Violet => Color32::from_rgb(0x7C, 0x3A, 0xED),
            Accent::Amber => Color32::from_rgb(0xD9, 0x77, 0x06),
            Accent::Rose => Color32::from_rgb(0xE1, 0x1D, 0x48),
            Accent::Teal => Color32::from_rgb(0x0D, 0x94, 0x88),
        };
        let text = match accent {
            Accent::Green => Color32::from_rgb(0x15, 0x80, 0x3D),
            Accent::Sky => Color32::from_rgb(0x03, 0x69, 0xA1),
            Accent::Violet => Color32::from_rgb(0x6D, 0x28, 0xD9),
            Accent::Amber => Color32::from_rgb(0xB4, 0x53, 0x09),
            Accent::Rose => Color32::from_rgb(0xBE, 0x12, 0x3C),
            Accent::Teal => Color32::from_rgb(0x0F, 0x76, 0x6E),
        };
        AccentSet {
            text,
            soft: Palette::with_alpha(swatch, 30),
            soft_hover: Palette::with_alpha(swatch, 50),
            border: Palette::with_alpha(swatch, 110),
            swatch,
        }
    }
}

/// 字体安装结果。
#[derive(Debug, Clone, Copy, Default)]
pub struct FontReport {
    /// 是否成功加载了中文字体（缺失时中文会显示为方框）。
    pub cjk_loaded: bool,
}

fn try_load_font(fonts: &mut FontDefinitions, name: &str, candidates: &[(&str, u32)]) -> bool {
    for (path, index) in candidates {
        match std::fs::read(path) {
            Ok(bytes) => {
                let mut data = FontData::from_owned(bytes);
                data.index = *index;
                fonts.font_data.insert(name.to_owned(), Arc::new(data));
                return true;
            }
            Err(e) => log::debug!("字体 {path} 不可用：{e}"),
        }
    }
    false
}

/// 加载系统字体（Segoe UI / 微软雅黑 / Consolas）并注册 `semibold`、`bold` 两个字族。
///
/// 找不到中文字体时不报错，只在返回的 [`FontReport`] 里标记 `cjk_loaded = false`；
/// 其余字体（egui 自带 Ubuntu-Light / Hack）继续作为兜底。
pub fn install_fonts(ctx: &Context) -> FontReport {
    let mut fonts = FontDefinitions::default();

    let latin_regular = try_load_font(
        &mut fonts,
        "ui-latin",
        &[("C:/Windows/Fonts/segoeui.ttf", 0)],
    );
    let latin_semibold = try_load_font(
        &mut fonts,
        "ui-latin-semi",
        &[
            ("C:/Windows/Fonts/seguisb.ttf", 0),
            ("C:/Windows/Fonts/segoeuib.ttf", 0),
        ],
    );
    let latin_bold = try_load_font(
        &mut fonts,
        "ui-latin-bold",
        &[
            ("C:/Windows/Fonts/segoeuib.ttf", 0),
            ("C:/Windows/Fonts/seguisb.ttf", 0),
        ],
    );
    let cjk_regular = try_load_font(
        &mut fonts,
        "ui-cjk",
        &[
            ("C:/Windows/Fonts/msyh.ttc", 0),
            ("C:/Windows/Fonts/msyh.ttf", 0),
            ("C:/Windows/Fonts/Deng.ttf", 0),
            ("C:/Windows/Fonts/simhei.ttf", 0),
            ("C:/Windows/Fonts/simsun.ttc", 0),
        ],
    );
    let cjk_bold = try_load_font(
        &mut fonts,
        "ui-cjk-bold",
        &[
            ("C:/Windows/Fonts/msyhbd.ttc", 0),
            ("C:/Windows/Fonts/msyhbd.ttf", 0),
            ("C:/Windows/Fonts/simhei.ttf", 0),
        ],
    );
    let mono_regular = try_load_font(
        &mut fonts,
        "ui-mono",
        &[
            ("C:/Windows/Fonts/consola.ttf", 0),
            ("C:/Windows/Fonts/cour.ttf", 0),
        ],
    );

    let default_prop = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let default_mono = fonts
        .families
        .get(&FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();

    let mut proportional = Vec::new();
    if latin_regular {
        proportional.push("ui-latin".to_owned());
    }
    if cjk_regular {
        proportional.push("ui-cjk".to_owned());
    }
    proportional.extend(default_prop.iter().cloned());
    fonts
        .families
        .insert(FontFamily::Proportional, proportional);

    let mut semibold = Vec::new();
    if latin_semibold {
        semibold.push("ui-latin-semi".to_owned());
    } else if latin_bold {
        semibold.push("ui-latin-bold".to_owned());
    }
    if cjk_bold {
        semibold.push("ui-cjk-bold".to_owned());
    } else if cjk_regular {
        semibold.push("ui-cjk".to_owned());
    }
    semibold.extend(default_prop.iter().cloned());
    fonts
        .families
        .insert(FontFamily::Name(Arc::from(FAMILY_SEMIBOLD)), semibold);

    let mut bold = Vec::new();
    if latin_bold {
        bold.push("ui-latin-bold".to_owned());
    }
    if cjk_bold {
        bold.push("ui-cjk-bold".to_owned());
    } else if cjk_regular {
        bold.push("ui-cjk".to_owned());
    }
    bold.extend(default_prop.iter().cloned());
    fonts
        .families
        .insert(FontFamily::Name(Arc::from(FAMILY_BOLD)), bold);

    let mut mono = Vec::new();
    if mono_regular {
        mono.push("ui-mono".to_owned());
    }
    if cjk_regular {
        mono.push("ui-cjk".to_owned());
    }
    mono.extend(default_mono);
    fonts.families.insert(FontFamily::Monospace, mono);

    ctx.set_fonts(fonts);

    FontReport {
        cjk_loaded: cjk_regular,
    }
}

/// 应用主题对应的 egui 全局样式（文字层级、控件圆角、描边、选中色等）。
///
/// 我们的大部分界面是自绘的，这里主要让 `TextEdit` / `ComboBox` / `Checkbox` /
/// `Slider` / 滚动条等标准控件与自定义画风一致。
pub fn apply_style(ctx: &Context, mode: crate::model::ThemeMode, pal: &Palette) {
    ctx.set_theme(match mode {
        crate::model::ThemeMode::Dark => ThemePreference::Dark,
        crate::model::ThemeMode::Light => ThemePreference::Light,
    });
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (egui::TextStyle::Small, font_body(11.5)),
            (egui::TextStyle::Body, font_body(13.0)),
            (egui::TextStyle::Button, font_semibold(13.0)),
            (egui::TextStyle::Heading, font_bold(20.0)),
            (egui::TextStyle::Monospace, font_mono(12.0)),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(10.0, 6.0);
        style.spacing.interact_size = egui::vec2(32.0, 30.0);
        style.spacing.scroll = egui::style::ScrollStyle::floating();
        style.animation_time = 0.12;

        let v = &mut style.visuals;
        v.dark_mode = pal.is_dark;
        v.override_text_color = Some(pal.text);
        v.panel_fill = Color32::TRANSPARENT;
        v.window_fill = pal.surface;
        v.window_stroke = Stroke::new(1.0, pal.border);
        v.window_corner_radius = CornerRadius::same(14);
        v.extreme_bg_color = pal.input_bg;
        v.faint_bg_color = pal.surface_raised;
        v.text_edit_bg_color = Some(pal.input_bg);
        v.selection = egui::style::Selection {
            bg_fill: pal.accent_soft(56),
            stroke: Stroke::new(1.0, pal.accent_text),
        };
        v.hyperlink_color = pal.accent_text;
        v.error_fg_color = pal.danger_text;
        v.warn_fg_color = pal.warning;

        let r10 = CornerRadius::same(10);
        v.widgets.noninteractive.bg_fill = pal.surface_raised;
        v.widgets.noninteractive.weak_bg_fill = pal.surface_raised;
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, pal.border);
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, pal.text_muted);
        v.widgets.noninteractive.corner_radius = r10;

        v.widgets.inactive.bg_fill = pal.input_bg;
        v.widgets.inactive.weak_bg_fill = pal.surface_raised;
        v.widgets.inactive.bg_stroke = Stroke::new(1.0, pal.border);
        v.widgets.inactive.fg_stroke = Stroke::new(1.0, pal.text);
        v.widgets.inactive.corner_radius = r10;

        v.widgets.hovered.bg_fill = pal.surface_hover;
        v.widgets.hovered.weak_bg_fill = pal.surface_hover;
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, pal.border_strong);
        v.widgets.hovered.fg_stroke = Stroke::new(1.0, pal.text);
        v.widgets.hovered.corner_radius = r10;
        v.widgets.hovered.expansion = 0.0;

        v.widgets.active.bg_fill = pal.surface_hover;
        v.widgets.active.weak_bg_fill = pal.surface_hover;
        v.widgets.active.bg_stroke = Stroke::new(1.2, pal.accent_text);
        v.widgets.active.fg_stroke = Stroke::new(1.0, pal.text);
        v.widgets.active.corner_radius = r10;
        v.widgets.active.expansion = 0.0;

        v.widgets.open.bg_fill = pal.surface_hover;
        v.widgets.open.weak_bg_fill = pal.surface_hover;
        v.widgets.open.bg_stroke = Stroke::new(1.0, pal.border_strong);
        v.widgets.open.fg_stroke = Stroke::new(1.0, pal.text);
        v.widgets.open.corner_radius = r10;
    });
}
