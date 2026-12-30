//! 矢量线性图标：全部用 egui 画布图元绘制，不依赖 emoji 或位图资源。
//!
//! 统一约定：在边长为 `size` 的正方形内按 0..1 归一化坐标绘制，
//! 线宽一致（默认 1.7px 左右），同一套视觉语言覆盖动作图标与界面功能图标。

use eframe::egui::{
    pos2, vec2, Color32, ColorImage, Context, CornerRadius, Id, Painter, Pos2, Rect, Shape, Stroke,
    StrokeKind, TextureHandle, TextureOptions,
};

use crate::model::{Action, IconId, IconImage};

/// 界面与动作共用的图标集合。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glyph {
    /// 闪电。
    Bolt,
    /// 文件夹。
    Folder,
    /// 终端。
    Terminal,
    /// 地球。
    Globe,
    /// 播放三角。
    Play,
    /// 时钟。
    Clock,
    /// 五角星。
    Star,
    /// 信封。
    Mail,
    /// 文档。
    File,
    /// 齿轮。
    Gear,
    /// 星芒。
    Sparkles,
    /// 房子。
    Home,
    /// 代码尖括号。
    Code,
    /// 立方体。
    Box,
    /// 插头。
    Plug,
    /// 下载。
    Download,
    /// 爱心。
    Heart,
    /// 音符。
    Music,
    /// 加号。
    Plus,
    /// 垃圾桶。
    Trash,
    /// 铅笔。
    Pencil,
    /// 复制。
    Copy,
    /// 关闭叉号。
    Close,
    /// 横线（最小化）。
    Minus,
    /// 向上箭头。
    ArrowUp,
    /// 向下箭头。
    ArrowDown,
    /// 对勾。
    Check,
    /// 警告三角。
    Alert,
    /// 信息圆。
    Info,
    /// 刷新。
    Refresh,
    /// 电源。
    Power,
    /// 导出。
    Export,
}

impl Glyph {
    /// 把动作的持久化图标映射为绘制图标。
    #[must_use]
    pub fn from_action_icon(icon: IconId) -> Self {
        match icon {
            IconId::Bolt => Glyph::Bolt,
            IconId::Folder => Glyph::Folder,
            IconId::Terminal => Glyph::Terminal,
            IconId::Globe => Glyph::Globe,
            IconId::Play => Glyph::Play,
            IconId::Clock => Glyph::Clock,
            IconId::Star => Glyph::Star,
            IconId::Mail => Glyph::Mail,
            IconId::File => Glyph::File,
            IconId::Gear => Glyph::Gear,
            IconId::Sparkles => Glyph::Sparkles,
            IconId::Home => Glyph::Home,
            IconId::Code => Glyph::Code,
            IconId::Box => Glyph::Box,
            IconId::Plug => Glyph::Plug,
            IconId::Download => Glyph::Download,
            IconId::Heart => Glyph::Heart,
            IconId::Music => Glyph::Music,
        }
    }
}

/// 在 `center` 处绘制边长为 `size` 的图标，线宽为 `weight`。
pub fn draw_icon(
    painter: &Painter,
    center: Pos2,
    size: f32,
    glyph: Glyph,
    color: Color32,
    weight: f32,
) {
    let origin = pos2(center.x - size / 2.0, center.y - size / 2.0);
    let stroke = Stroke::new(weight, color);
    let pen = Pen {
        p: painter,
        o: origin,
        s: size,
        st: stroke,
        color,
    };
    pen.glyph(glyph);
}

/// 按缓存键获取位图图标的纹理：内容哈希不变时复用，内容变化（或换了一张图）时重新上传。
///
/// 缓存存放在 egui 的临时数据中（`ctx.data`），图标数据非法时返回 `None`。
pub fn cached_bitmap(ctx: &Context, key: Id, image: &IconImage) -> Option<TextureHandle> {
    let signature = image.content_hash();
    if let Some((cached_sig, handle)) =
        ctx.data_mut(|data| data.get_temp::<(u64, TextureHandle)>(key))
    {
        if cached_sig == signature {
            return Some(handle);
        }
    }
    let pixels = image.decode()?;
    let color = ColorImage::from_rgba_unmultiplied(
        [usize::from(image.width), usize::from(image.height)],
        &pixels,
    );
    let handle = ctx.load_texture(
        format!("bitmap-icon-{signature:016x}"),
        color,
        TextureOptions::LINEAR,
    );
    ctx.data_mut(|data| data.insert_temp(key, (signature, handle.clone())));
    Some(handle)
}

/// 获取动作自定义位图图标（例如软件自带图标）的纹理，带缓存。
///
/// 缓存按「动作 id」索引并用图标内容哈希校验：内容变化（重新提取 / 清除 / 导入其他配置）
/// 会重新上传纹理，内容不变时每帧零开销。没有自定义图标或图标数据非法时返回 `None`，
/// 调用方回退到内置矢量图标。
pub fn action_bitmap(ctx: &Context, action: &Action) -> Option<TextureHandle> {
    let image = action.icon_image.as_ref()?;
    cached_bitmap(
        ctx,
        Id::unique(("action_bitmap", action.id.as_str())),
        image,
    )
}

/// 以 `center` 为中心绘制边长为 `size` 的位图图标。
pub fn paint_bitmap(painter: &Painter, center: Pos2, size: f32, texture: &TextureHandle) {
    let rect = Rect::from_center_size(center, vec2(size, size));
    painter.image(
        texture.id(),
        rect,
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        Color32::WHITE,
    );
}

struct Pen<'a> {
    p: &'a Painter,
    o: Pos2,
    s: f32,
    st: Stroke,
    color: Color32,
}

impl Pen<'_> {
    fn pt(&self, x: f32, y: f32) -> Pos2 {
        pos2(self.o.x + x * self.s, self.o.y + y * self.s)
    }

    fn pts(&self, pts: &[(f32, f32)]) -> Vec<Pos2> {
        pts.iter().map(|&(x, y)| self.pt(x, y)).collect()
    }

    fn line(&self, pts: &[(f32, f32)]) {
        self.p.add(Shape::line(self.pts(pts), self.st));
    }

    fn closed(&self, pts: &[(f32, f32)]) {
        self.p.add(Shape::closed_line(self.pts(pts), self.st));
    }

    fn disc(&self, x: f32, y: f32, r: f32) {
        self.p.circle_filled(self.pt(x, y), r * self.s, self.color);
    }

    fn circle(&self, x: f32, y: f32, r: f32) {
        self.p.circle_stroke(self.pt(x, y), r * self.s, self.st);
    }

    fn rect(&self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32) {
        let rect = Rect::from_min_max(self.pt(x0, y0), self.pt(x1, y1));
        let cr = CornerRadius::same((radius * self.s).round().clamp(0.0, 255.0) as u8);
        self.p.rect_stroke(rect, cr, self.st, StrokeKind::Inside);
    }

    fn filled_poly(&self, pts: &[(f32, f32)]) {
        self.p.add(Shape::convex_polygon(
            self.pts(pts),
            self.color,
            Stroke::NONE,
        ));
    }

    fn arc(&self, cx: f32, cy: f32, r: f32, start_deg: f32, end_deg: f32) -> Vec<(f32, f32)> {
        let steps = 24;
        (0..=steps)
            .map(|i| {
                let t = i as f32 / steps as f32;
                let a = (start_deg + (end_deg - start_deg) * t).to_radians();
                (cx + r * a.cos(), cy + r * a.sin())
            })
            .collect()
    }

    fn glyph(&self, glyph: Glyph) {
        match glyph {
            Glyph::Bolt => self.closed(&[
                (0.58, 0.06),
                (0.22, 0.56),
                (0.46, 0.56),
                (0.41, 0.94),
                (0.80, 0.42),
                (0.54, 0.42),
            ]),
            Glyph::Folder => self.closed(&[
                (0.10, 0.80),
                (0.10, 0.24),
                (0.38, 0.24),
                (0.46, 0.35),
                (0.90, 0.35),
                (0.90, 0.80),
            ]),
            Glyph::Terminal => {
                self.rect(0.08, 0.14, 0.92, 0.86, 0.14);
                self.line(&[(0.26, 0.38), (0.42, 0.50), (0.26, 0.62)]);
                self.line(&[(0.52, 0.62), (0.72, 0.62)]);
            }
            Glyph::Globe => {
                self.circle(0.5, 0.5, 0.40);
                self.line(&[(0.10, 0.50), (0.90, 0.50)]);
                let ellipse: Vec<(f32, f32)> = (0..=24)
                    .map(|i| {
                        let a = std::f32::consts::TAU * i as f32 / 24.0;
                        (0.5 + 0.18 * a.sin(), 0.5 - 0.40 * a.cos())
                    })
                    .collect();
                self.closed(&ellipse);
            }
            Glyph::Play => self.filled_poly(&[(0.32, 0.18), (0.82, 0.50), (0.32, 0.82)]),
            Glyph::Clock => {
                self.circle(0.5, 0.5, 0.40);
                self.line(&[(0.50, 0.50), (0.50, 0.24)]);
                self.line(&[(0.50, 0.50), (0.68, 0.60)]);
            }
            Glyph::Star => {
                let mut pts = Vec::with_capacity(10);
                for i in 0..10 {
                    let angle = (-90.0 + i as f32 * 36.0).to_radians();
                    let r = if i % 2 == 0 { 0.42 } else { 0.18 };
                    pts.push((0.5 + r * angle.cos(), 0.5 + r * angle.sin()));
                }
                self.closed(&pts);
            }
            Glyph::Mail => {
                self.rect(0.10, 0.22, 0.90, 0.78, 0.10);
                self.line(&[(0.15, 0.29), (0.50, 0.56), (0.85, 0.29)]);
            }
            Glyph::File => {
                self.closed(&[
                    (0.24, 0.08),
                    (0.58, 0.08),
                    (0.78, 0.28),
                    (0.78, 0.92),
                    (0.24, 0.92),
                ]);
                self.line(&[(0.58, 0.08), (0.58, 0.28), (0.78, 0.28)]);
                self.line(&[(0.36, 0.52), (0.66, 0.52)]);
                self.line(&[(0.36, 0.68), (0.66, 0.68)]);
            }
            Glyph::Gear => {
                self.circle(0.5, 0.5, 0.30);
                self.circle(0.5, 0.5, 0.12);
                for i in 0..8 {
                    let angle = (i as f32 * 45.0).to_radians();
                    let (c, s) = (angle.cos(), angle.sin());
                    self.line(&[
                        (0.5 + 0.31 * c, 0.5 + 0.31 * s),
                        (0.5 + 0.44 * c, 0.5 + 0.44 * s),
                    ]);
                }
            }
            Glyph::Sparkles => {
                self.closed(&[
                    (0.40, 0.08),
                    (0.48, 0.32),
                    (0.72, 0.40),
                    (0.48, 0.48),
                    (0.40, 0.72),
                    (0.32, 0.48),
                    (0.08, 0.40),
                    (0.32, 0.32),
                ]);
                self.closed(&[
                    (0.76, 0.60),
                    (0.80, 0.72),
                    (0.92, 0.76),
                    (0.80, 0.80),
                    (0.76, 0.92),
                    (0.72, 0.80),
                    (0.60, 0.76),
                    (0.72, 0.72),
                ]);
            }
            Glyph::Home => {
                self.line(&[(0.10, 0.50), (0.50, 0.12), (0.90, 0.50)]);
                self.line(&[(0.22, 0.44), (0.22, 0.88), (0.78, 0.88), (0.78, 0.44)]);
                self.line(&[(0.42, 0.88), (0.42, 0.64), (0.58, 0.64), (0.58, 0.88)]);
            }
            Glyph::Code => {
                self.line(&[(0.38, 0.26), (0.14, 0.50), (0.38, 0.74)]);
                self.line(&[(0.62, 0.26), (0.86, 0.50), (0.62, 0.74)]);
                self.line(&[(0.56, 0.16), (0.44, 0.84)]);
            }
            Glyph::Box => {
                self.closed(&[(0.50, 0.10), (0.88, 0.30), (0.50, 0.50), (0.12, 0.30)]);
                self.line(&[
                    (0.12, 0.30),
                    (0.12, 0.70),
                    (0.50, 0.90),
                    (0.88, 0.70),
                    (0.88, 0.30),
                ]);
                self.line(&[(0.50, 0.50), (0.50, 0.90)]);
            }
            Glyph::Plug => {
                self.line(&[(0.38, 0.08), (0.38, 0.28)]);
                self.line(&[(0.62, 0.08), (0.62, 0.28)]);
                self.closed(&[
                    (0.27, 0.58),
                    (0.27, 0.42),
                    (0.50, 0.28),
                    (0.73, 0.42),
                    (0.73, 0.58),
                ]);
                self.line(&[(0.50, 0.58), (0.50, 0.92)]);
            }
            Glyph::Download => {
                self.line(&[(0.50, 0.10), (0.50, 0.62)]);
                self.line(&[(0.32, 0.44), (0.50, 0.62), (0.68, 0.44)]);
                self.line(&[(0.16, 0.76), (0.16, 0.88), (0.84, 0.88), (0.84, 0.76)]);
            }
            Glyph::Heart => {
                let pts: Vec<(f32, f32)> = (0..=28)
                    .map(|i| {
                        let t = std::f32::consts::TAU * i as f32 / 28.0;
                        let x = 16.0 * t.sin().powi(3);
                        let y = 13.0 * t.cos()
                            - 5.0 * (2.0 * t).cos()
                            - 2.0 * (3.0 * t).cos()
                            - (4.0 * t).cos();
                        (0.5 + x / 38.0, 0.47 - y / 38.0)
                    })
                    .collect();
                self.closed(&pts);
            }
            Glyph::Music => {
                self.disc(0.28, 0.76, 0.11);
                self.disc(0.72, 0.68, 0.11);
                self.line(&[(0.38, 0.76), (0.38, 0.22)]);
                self.line(&[(0.82, 0.68), (0.82, 0.14)]);
                self.closed(&[(0.38, 0.22), (0.82, 0.14), (0.82, 0.28), (0.38, 0.36)]);
            }
            Glyph::Plus => {
                self.line(&[(0.50, 0.18), (0.50, 0.82)]);
                self.line(&[(0.18, 0.50), (0.82, 0.50)]);
            }
            Glyph::Trash => {
                self.line(&[(0.14, 0.28), (0.86, 0.28)]);
                self.line(&[(0.38, 0.28), (0.38, 0.14), (0.62, 0.14), (0.62, 0.28)]);
                self.line(&[(0.22, 0.28), (0.28, 0.88), (0.72, 0.88), (0.78, 0.28)]);
                self.line(&[(0.42, 0.42), (0.44, 0.74)]);
                self.line(&[(0.58, 0.42), (0.56, 0.74)]);
            }
            Glyph::Pencil => {
                self.closed(&[
                    (0.66, 0.12),
                    (0.88, 0.34),
                    (0.38, 0.84),
                    (0.14, 0.88),
                    (0.18, 0.64),
                ]);
                self.line(&[(0.58, 0.20), (0.80, 0.42)]);
            }
            Glyph::Copy => {
                self.rect(0.14, 0.14, 0.62, 0.62, 0.09);
                self.rect(0.38, 0.38, 0.86, 0.86, 0.09);
            }
            Glyph::Close => {
                self.line(&[(0.22, 0.22), (0.78, 0.78)]);
                self.line(&[(0.78, 0.22), (0.22, 0.78)]);
            }
            Glyph::Minus => {
                self.line(&[(0.20, 0.50), (0.80, 0.50)]);
            }
            Glyph::ArrowUp => {
                self.line(&[(0.50, 0.84), (0.50, 0.18)]);
                self.line(&[(0.28, 0.40), (0.50, 0.18), (0.72, 0.40)]);
            }
            Glyph::ArrowDown => {
                self.line(&[(0.50, 0.16), (0.50, 0.82)]);
                self.line(&[(0.28, 0.60), (0.50, 0.82), (0.72, 0.60)]);
            }
            Glyph::Check => self.line(&[(0.18, 0.54), (0.42, 0.78), (0.82, 0.26)]),
            Glyph::Alert => {
                self.closed(&[(0.50, 0.10), (0.92, 0.86), (0.08, 0.86)]);
                self.line(&[(0.50, 0.38), (0.50, 0.62)]);
                self.disc(0.50, 0.74, 0.045);
            }
            Glyph::Info => {
                self.circle(0.50, 0.50, 0.42);
                self.line(&[(0.50, 0.46), (0.50, 0.72)]);
                self.disc(0.50, 0.32, 0.05);
            }
            Glyph::Refresh => {
                let arc = self.arc(0.50, 0.50, 0.35, -30.0, 250.0);
                self.line(&arc);
                let end_deg = 250.0_f32.to_radians();
                let end = (0.50 + 0.35 * end_deg.cos(), 0.50 + 0.35 * end_deg.sin());
                for offset in [-0.55_f32, 0.55] {
                    let a = end_deg + std::f32::consts::PI + offset;
                    let tip = (end.0 + 0.17 * a.cos(), end.1 + 0.17 * a.sin());
                    self.line(&[(tip.0, tip.1), end]);
                }
            }
            Glyph::Power => {
                let arc = self.arc(0.50, 0.52, 0.36, 125.0, 415.0);
                self.line(&arc);
                self.line(&[(0.50, 0.08), (0.50, 0.50)]);
            }
            Glyph::Export => {
                self.line(&[(0.50, 0.66), (0.50, 0.14)]);
                self.line(&[(0.32, 0.32), (0.50, 0.14), (0.68, 0.32)]);
                self.line(&[(0.16, 0.72), (0.16, 0.88), (0.84, 0.88), (0.84, 0.72)]);
            }
        }
    }
}

/// 按最大宽度截断文本并追加省略号（用 galley 实测宽度，中英文混排都准确）。
#[must_use]
pub fn fit_text(
    painter: &Painter,
    text: &str,
    font: eframe::egui::FontId,
    max_width: f32,
) -> String {
    let full = painter.layout_no_wrap(text.to_owned(), font.clone(), Color32::WHITE);
    if full.size().x <= max_width {
        return text.to_owned();
    }
    let ellipsis = "…";
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let mut candidate: String = chars.iter().collect();
        candidate.push_str(ellipsis);
        let galley = painter.layout_no_wrap(candidate.clone(), font.clone(), Color32::WHITE);
        if galley.size().x <= max_width {
            return candidate;
        }
    }
    ellipsis.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Accent, IconImage};
    use eframe::egui::RawInput;

    fn run_with_bitmap(ctx: &Context, action: &Action) -> Option<eframe::egui::TextureId> {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(120.0, 80.0));
        let raw = RawInput {
            screen_rect: Some(screen),
            ..RawInput::default()
        };
        let mut first = None;
        let mut second = None;
        let mut output = ctx.run_ui(raw, |_ui| {
            first = action_bitmap(ctx, action);
            second = action_bitmap(ctx, action);
        });
        output.textures_delta.clear();
        let id = first.map(|handle| handle.id());
        assert_eq!(
            id,
            second.map(|handle| handle.id()),
            "同一帧内两次获取应返回同一个缓存纹理"
        );
        id
    }

    #[test]
    fn action_bitmap_caches_and_invalidates_when_image_changes() {
        let ctx = Context::default();
        let pixels: Vec<u8> = (0..64u8).collect();
        let mut action = Action::new(&[], "打开软件", IconId::Bolt, Accent::Green, Vec::new());

        // 没有位图图标 → 返回 None（调用方回退矢量图标）
        assert!(run_with_bitmap(&ctx, &action).is_none());

        action.icon_image = IconImage::from_rgba(4, 4, &pixels);
        let first = run_with_bitmap(&ctx, &action).expect("应生成位图纹理");
        let again = run_with_bitmap(&ctx, &action).expect("应命中缓存");
        assert_eq!(first, again, "内容不变时复用缓存纹理");

        // 内容变化 → 缓存失效，重新上传
        action.icon_image = IconImage::from_rgba(4, 4, &[200u8; 64]);
        let changed = run_with_bitmap(&ctx, &action).expect("应重新生成纹理");
        assert_ne!(first, changed, "图标内容变化后纹理应更新");

        // 损坏的图标数据 → 返回 None，不 panic
        action.icon_image = Some(IconImage {
            width: 4,
            height: 4,
            rgba: "!!!not-base64!!!".to_owned(),
        });
        assert!(run_with_bitmap(&ctx, &action).is_none());
    }
}
