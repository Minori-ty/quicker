//! 领域模型：配置、动作、步骤、外观选项。
//!
//! 这些类型就是落盘 JSON 的结构，也是导入导出的交换格式。
//! 所有字段都带 `#[serde(default)]` 或默认值，保证旧版本配置能平滑加载。

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// 当前配置文件格式版本。
pub const CONFIG_VERSION: u32 = 1;

/// 单个动作允许的最大步骤数。
pub const MAX_STEPS: usize = 12;

/// 面板网格列数（固定 4 列）。
pub const GRID_COLS: usize = 4;

/// 面板网格行数（固定 4 行）。
pub const GRID_ROWS: usize = 4;

/// 面板可容纳的最大动作数（4×4 共 16 格）。
pub const MAX_ACTIONS: usize = GRID_COLS * GRID_ROWS;

/// 单个动作名称的最大字符数（按 Unicode 标量计）。
pub const MAX_NAME_CHARS: usize = 24;

/// 外观主题。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    /// 深色：深蓝灰底 + 荧光绿强调色。
    Dark,
    /// 浅色（默认）：明亮白底卡片 + 深绿强调色。
    #[default]
    Light,
}

impl ThemeMode {
    /// 所有可选主题，按界面展示顺序排列（默认的浅色在前）。
    pub const ALL: [ThemeMode; 2] = [ThemeMode::Light, ThemeMode::Dark];

    /// 主题的中文名称。
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            ThemeMode::Dark => "深色",
            ThemeMode::Light => "浅色",
        }
    }
}

/// 动作图标（全部由矢量图元绘制，不用 emoji）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum IconId {
    /// 闪电：默认图标，通用「快速执行」语义。
    #[default]
    Bolt,
    /// 文件夹。
    Folder,
    /// 终端 / 命令行。
    Terminal,
    /// 地球 / 网页。
    Globe,
    /// 播放三角。
    Play,
    /// 时钟 / 定时。
    Clock,
    /// 五角星。
    Star,
    /// 信封 / 邮件。
    Mail,
    /// 文档。
    File,
    /// 齿轮 / 设置。
    Gear,
    /// 星芒 / AI。
    Sparkles,
    /// 房子 / 主页。
    Home,
    /// 代码尖括号。
    Code,
    /// 立方体 / 软件包。
    Box,
    /// 插头 / 外部插件。
    Plug,
    /// 下载 / 导入。
    Download,
    /// 爱心。
    Heart,
    /// 音符。
    Music,
}

impl IconId {
    /// 所有可选图标，按图标选择器展示顺序排列。
    pub const ALL: [IconId; 18] = [
        IconId::Bolt,
        IconId::Folder,
        IconId::Terminal,
        IconId::Globe,
        IconId::Play,
        IconId::Clock,
        IconId::Star,
        IconId::Mail,
        IconId::File,
        IconId::Gear,
        IconId::Sparkles,
        IconId::Home,
        IconId::Code,
        IconId::Box,
        IconId::Plug,
        IconId::Download,
        IconId::Heart,
        IconId::Music,
    ];

    /// 图标的中文名称（用于无障碍标签与提示）。
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            IconId::Bolt => "闪电",
            IconId::Folder => "文件夹",
            IconId::Terminal => "终端",
            IconId::Globe => "网页",
            IconId::Play => "播放",
            IconId::Clock => "时钟",
            IconId::Star => "星标",
            IconId::Mail => "邮件",
            IconId::File => "文档",
            IconId::Gear => "设置",
            IconId::Sparkles => "AI",
            IconId::Home => "主页",
            IconId::Code => "代码",
            IconId::Box => "软件包",
            IconId::Plug => "插件",
            IconId::Download => "下载",
            IconId::Heart => "收藏",
            IconId::Music => "音乐",
        }
    }

    /// 规范的 snake_case 标识（与序列化结果一致，用于提示词与配置）。
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            IconId::Bolt => "bolt",
            IconId::Folder => "folder",
            IconId::Terminal => "terminal",
            IconId::Globe => "globe",
            IconId::Play => "play",
            IconId::Clock => "clock",
            IconId::Star => "star",
            IconId::Mail => "mail",
            IconId::File => "file",
            IconId::Gear => "gear",
            IconId::Sparkles => "sparkles",
            IconId::Home => "home",
            IconId::Code => "code",
            IconId::Box => "box",
            IconId::Plug => "plug",
            IconId::Download => "download",
            IconId::Heart => "heart",
            IconId::Music => "music",
        }
    }

    /// 宽松解析：接受规范 id（snake_case）以及常见别名，未知输入回退到 [`IconId::Bolt`]。
    ///
    /// 主要用于消化大模型输出的图标名，避免因为一个近义词导致整次生成失败。
    ///
    /// # Examples
    ///
    /// ```
    /// use quicker_panel::model::IconId;
    /// assert_eq!(IconId::from_lenient("web"), IconId::Globe);
    /// assert_eq!(IconId::from_lenient("不存在的图标"), IconId::Bolt);
    /// ```
    #[must_use]
    pub fn from_lenient(raw: &str) -> Self {
        let key = raw.trim().to_ascii_lowercase();
        let key = key.strip_prefix("icon_").unwrap_or(&key);
        match key {
            "bolt" | "lightning" | "flash" | "zap" | "rocket" | "launch" => IconId::Bolt,
            "folder" | "dir" | "directory" => IconId::Folder,
            "terminal" | "shell" | "cmd" | "command" | "console" => IconId::Terminal,
            "globe" | "web" | "browser" | "internet" | "link" | "url" | "website" => IconId::Globe,
            "play" | "app" | "run" => IconId::Play,
            "clock" | "time" | "timer" | "wait" | "schedule" => IconId::Clock,
            "star" | "favorite" | "bookmark" => IconId::Star,
            "mail" | "email" | "envelope" => IconId::Mail,
            "file" | "document" | "doc" | "note" => IconId::File,
            "gear" | "settings" | "setting" | "cog" | "config" => IconId::Gear,
            "sparkles" | "sparkle" | "ai" | "magic" | "wand" => IconId::Sparkles,
            "home" | "house" => IconId::Home,
            "code" | "dev" | "programming" => IconId::Code,
            "box" | "package" | "cube" | "app_box" => IconId::Box,
            "plug" | "plugin" | "extension" | "puzzle" => IconId::Plug,
            "download" | "import" | "save" => IconId::Download,
            "heart" | "love" | "like" => IconId::Heart,
            "music" | "audio" | "song" => IconId::Music,
            _ => IconId::Bolt,
        }
    }
}

/// 动作的主题强调色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Accent {
    /// 翠绿（默认）。
    #[default]
    Green,
    /// 天蓝。
    Sky,
    /// 紫罗兰。
    Violet,
    /// 琥珀黄。
    Amber,
    /// 玫红。
    Rose,
    /// 青绿。
    Teal,
}

impl Accent {
    /// 所有可选强调色，按选择器展示顺序排列。
    pub const ALL: [Accent; 6] = [
        Accent::Green,
        Accent::Sky,
        Accent::Violet,
        Accent::Amber,
        Accent::Rose,
        Accent::Teal,
    ];

    /// 强调色的中文名称。
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Accent::Green => "翠绿",
            Accent::Sky => "天蓝",
            Accent::Violet => "紫罗兰",
            Accent::Amber => "琥珀",
            Accent::Rose => "玫红",
            Accent::Teal => "青绿",
        }
    }

    /// 规范的 snake_case 标识（与序列化结果一致，用于提示词与配置）。
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Accent::Green => "green",
            Accent::Sky => "sky",
            Accent::Violet => "violet",
            Accent::Amber => "amber",
            Accent::Rose => "rose",
            Accent::Teal => "teal",
        }
    }

    /// 宽松解析：接受规范 id 与常见别名，未知输入回退到 [`Accent::Green`]。
    ///
    /// # Examples
    ///
    /// ```
    /// use quicker_panel::model::Accent;
    /// assert_eq!(Accent::from_lenient("blue"), Accent::Sky);
    /// assert_eq!(Accent::from_lenient("unknown"), Accent::Green);
    /// ```
    #[must_use]
    pub fn from_lenient(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "green" | "emerald" | "lime" => Accent::Green,
            "sky" | "blue" | "cyan" => Accent::Sky,
            "violet" | "purple" | "indigo" => Accent::Violet,
            "amber" | "yellow" | "orange" | "gold" => Accent::Amber,
            "rose" | "red" | "pink" => Accent::Rose,
            "teal" | "mint" | "aqua" => Accent::Teal,
            _ => Accent::Green,
        }
    }
}

/// 本程序固定使用的 DeepSeek 模型（DeepSeek-V4.1-Flash，价格低、速度快、支持 JSON Output）。
pub const DEEPSEEK_MODEL: &str = "deepseek-flash";

/// DeepSeek（OpenAI 兼容）接口配置；API Key 单独存放在 secrets 文件中，不在此结构里。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeepSeekConfig {
    /// 服务基地址，不含 `/chat/completions` 后缀。
    pub base_url: String,
    /// 模型名称；保留字段以兼容旧配置，加载时会被统一规范为 [`DEEPSEEK_MODEL`]。
    pub model: String,
}

impl Default for DeepSeekConfig {
    fn default() -> Self {
        Self {
            base_url: "https://api.deepseek.com".to_owned(),
            model: DEEPSEEK_MODEL.to_owned(),
        }
    }
}

impl DeepSeekConfig {
    /// 拼接完整的 Chat Completions 地址。
    ///
    /// 允许用户在 `base_url` 里带或不带 `/v1`，也允许末尾带斜杠。
    ///
    /// # Examples
    ///
    /// ```
    /// use quicker_panel::model::DeepSeekConfig;
    /// let cfg = DeepSeekConfig::default();
    /// assert_eq!(cfg.endpoint(), "https://api.deepseek.com/chat/completions");
    /// ```
    #[must_use]
    pub fn endpoint(&self) -> String {
        let base = self.base_url.trim().trim_end_matches('/');
        let base = if base.is_empty() {
            "https://api.deepseek.com"
        } else {
            base
        };
        format!("{base}/chat/completions")
    }
}

/// 面板与 AI 的全局设置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// 长按右键触发面板的时长（毫秒）。
    pub long_press_ms: u64,
    /// 主题。
    pub theme: ThemeMode,
    /// DeepSeek 接入配置。
    pub deepseek: DeepSeekConfig,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            long_press_ms: 380,
            theme: ThemeMode::Light,
            deepseek: DeepSeekConfig::default(),
        }
    }
}

/// 允许的长按触发时长范围（包含两端，毫秒）。
pub const LONG_PRESS_RANGE: std::ops::RangeInclusive<u64> = 180..=1500;

impl Settings {
    /// 把数值字段夹到合法区间，修复手改配置可能写出的越界值。
    pub fn clamp_in_place(&mut self) {
        self.long_press_ms = self
            .long_press_ms
            .clamp(*LONG_PRESS_RANGE.start(), *LONG_PRESS_RANGE.end());
        self.deepseek.base_url = self.deepseek.base_url.trim().to_owned();
        if self.deepseek.base_url.is_empty() {
            self.deepseek.base_url = DeepSeekConfig::default().base_url;
        }
        // 只使用 deepseek-flash：旧配置里的 deepseek-chat / deepseek-reasoner 等统一迁移为 flash
        self.deepseek.model = DEEPSEEK_MODEL.to_owned();
    }
}

/// 动作里的单个执行步骤：调用哪个插件、传什么参数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    /// 插件 id（对应 [`crate::plugin::ActionPlugin::id`]）。
    pub plugin: String,
    /// 传给插件的参数对象；缺省为空对象。
    #[serde(default)]
    pub params: serde_json::Value,
    /// 执行本步骤前先等待的毫秒数。
    #[serde(default)]
    pub delay_ms: u64,
    /// 本步骤失败时是否继续执行后续步骤。
    #[serde(default)]
    pub continue_on_error: bool,
}

impl Step {
    /// 构造一个无延迟、失败即中止的步骤。
    #[must_use]
    pub fn new(plugin: impl Into<String>, params: serde_json::Value) -> Self {
        Self {
            plugin: plugin.into(),
            params,
            delay_ms: 0,
            continue_on_error: false,
        }
    }

    /// 设置执行前延迟（链式调用）。
    #[must_use]
    pub fn with_delay_ms(mut self, delay_ms: u64) -> Self {
        self.delay_ms = delay_ms;
        self
    }
}

/// 位图图标的边长上限（像素）。
pub const MAX_ICON_SIDE: u16 = 256;

/// 位图图标的最小边长（像素）。
pub const MIN_ICON_SIDE: u16 = 4;

/// 从程序文件提取出的位图图标（RGBA8 未压缩像素，随配置一起导出 / 导入）。
///
/// 主要用于「打开软件」动作：显示目标软件自己的图标而不是内置矢量图标。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IconImage {
    /// 图标宽度（像素）。
    pub width: u16,
    /// 图标高度（像素）。
    pub height: u16,
    /// RGBA8 像素数据的标准 base64 编码（逐行、每像素 4 字节，长度为 `width * height * 4`）。
    pub rgba: String,
}

impl IconImage {
    /// 由 RGBA8 像素数据构造；尺寸越界或数据长度不匹配时返回 `None`。
    ///
    /// # Examples
    ///
    /// ```
    /// use quicker_panel::model::IconImage;
    /// let icon = IconImage::from_rgba(4, 4, &[255; 64]).expect("4×4 合法");
    /// assert_eq!(icon.decode().map(|v| v.len()), Some(64));
    /// assert!(IconImage::from_rgba(4, 4, &[255; 63]).is_none());
    /// assert!(IconImage::from_rgba(2, 2, &[255; 16]).is_none(), "小于最小边长 4 应拒绝");
    /// ```
    #[must_use]
    pub fn from_rgba(width: u16, height: u16, rgba: &[u8]) -> Option<Self> {
        if !(MIN_ICON_SIDE..=MAX_ICON_SIDE).contains(&width)
            || !(MIN_ICON_SIDE..=MAX_ICON_SIDE).contains(&height)
        {
            return None;
        }
        let expected = usize::from(width) * usize::from(height) * 4;
        if rgba.len() != expected {
            return None;
        }
        use base64::Engine as _;
        Some(Self {
            width,
            height,
            rgba: base64::engine::general_purpose::STANDARD.encode(rgba),
        })
    }

    /// 解码并校验像素数据；尺寸非法、base64 损坏或长度不匹配时返回 `None`。
    #[must_use]
    pub fn decode(&self) -> Option<Vec<u8>> {
        if !(MIN_ICON_SIDE..=MAX_ICON_SIDE).contains(&self.width)
            || !(MIN_ICON_SIDE..=MAX_ICON_SIDE).contains(&self.height)
        {
            return None;
        }
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(self.rgba.as_bytes())
            .ok()?;
        let expected = usize::from(self.width) * usize::from(self.height) * 4;
        if bytes.len() != expected {
            return None;
        }
        Some(bytes)
    }

    /// 像素数据是否合法。
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.decode().is_some()
    }

    /// 内容指纹（用于界面纹理缓存；内容变化时缓存失效）。
    #[must_use]
    pub fn content_hash(&self) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.width.hash(&mut hasher);
        self.height.hash(&mut hasher);
        self.rgba.hash(&mut hasher);
        hasher.finish()
    }
}

/// 面板上的一个动作（对应一个小方格）。一个动作可以包含多个步骤，即「组合动作」。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Action {
    /// 稳定唯一 id，用于选中、编辑与删除时定位。
    pub id: String,
    /// 方格上显示的名称。
    pub name: String,
    /// 内置矢量图标（没有自定义位图图标时使用）。
    #[serde(default)]
    pub icon: IconId,
    /// 强调色。
    #[serde(default)]
    pub color: Accent,
    /// 一句话说明（可选），在编辑器与 AI 结果里展示。
    #[serde(default)]
    pub description: String,
    /// 步骤列表，按顺序执行。
    #[serde(default)]
    pub steps: Vec<Step>,
    /// 自定义位图图标（例如从「打开软件」的目标程序提取的图标）。
    /// 存在且合法时优先于 `icon` 字段显示；不合法数据会在加载 / 保存时被丢弃。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_image: Option<IconImage>,
}

impl Action {
    /// 生成一个新动作：自动分配唯一 id。
    #[must_use]
    pub fn new(
        existing: &[Action],
        name: impl Into<String>,
        icon: IconId,
        color: Accent,
        steps: Vec<Step>,
    ) -> Self {
        Self {
            id: next_action_id(existing),
            name: name.into(),
            icon,
            color,
            description: String::new(),
            steps,
            icon_image: None,
        }
    }

    /// 校验动作的结构完整性（不涉及插件参数，参数由插件自己校验）。
    ///
    /// # Errors
    ///
    /// 当名称为空、超过 [`MAX_NAME_CHARS`]、步骤数为空或超过 [`MAX_STEPS`]、
    /// 步骤参数不是 JSON 对象时返回 [`ConfigError::Invalid`]。
    pub fn validate(&self) -> Result<(), crate::error::ConfigError> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err(crate::error::ConfigError::Invalid(
                "动作名称不能为空".to_owned(),
            ));
        }
        if name.chars().count() > MAX_NAME_CHARS {
            return Err(crate::error::ConfigError::Invalid(format!(
                "动作名称「{name}」超过 {MAX_NAME_CHARS} 个字符"
            )));
        }
        if let Some(image) = &self.icon_image {
            if !image.is_valid() {
                return Err(crate::error::ConfigError::Invalid(format!(
                    "动作「{name}」的自定义图标数据无效（尺寸越界或像素数据损坏）"
                )));
            }
        }
        if self.steps.is_empty() {
            return Err(crate::error::ConfigError::Invalid(format!(
                "动作「{name}」至少需要 1 个步骤"
            )));
        }
        if self.steps.len() > MAX_STEPS {
            return Err(crate::error::ConfigError::Invalid(format!(
                "动作「{name}」最多 {MAX_STEPS} 个步骤，当前 {} 个",
                self.steps.len()
            )));
        }
        for (i, step) in self.steps.iter().enumerate() {
            if step.plugin.trim().is_empty() {
                return Err(crate::error::ConfigError::Invalid(format!(
                    "动作「{name}」第 {} 步没有指定插件",
                    i + 1
                )));
            }
            if !step.params.is_object() {
                return Err(crate::error::ConfigError::Invalid(format!(
                    "动作「{name}」第 {} 步的参数必须是 JSON 对象",
                    i + 1
                )));
            }
            if step.delay_ms > 60_000 {
                return Err(crate::error::ConfigError::Invalid(format!(
                    "动作「{name}」第 {} 步的延迟超过 60000 ms",
                    i + 1
                )));
            }
        }
        Ok(())
    }

    /// 序列化为可放进剪贴板传递的动作配置 JSON（格式化输出，含自定义图标等全部字段）。
    ///
    /// # Errors
    ///
    /// 理论上的序列化失败会以 [`crate::error::ConfigError::Parse`] 返回。
    pub fn to_clipboard_json(&self) -> Result<String, crate::error::ConfigError> {
        let mut clean = self.clone();
        clean.name = clean.name.trim().to_owned();
        clean.description = clean.description.trim().to_owned();
        Ok(serde_json::to_string_pretty(&clean)?)
    }

    /// 解析并校验来自剪贴板的单动作配置 JSON（`id` 可省略，粘贴安装时会重新分配）。
    ///
    /// 只做结构校验（同 [`Action::validate`]）；插件是否存在、静态参数是否合法由调用方检查。
    ///
    /// # Errors
    ///
    /// 内容为空、不是合法 JSON、缺少必需字段或不满足 [`Action::validate`] 时返回
    /// [`crate::error::ConfigError::Invalid`]。
    pub fn from_clipboard_json(text: &str) -> Result<Self, crate::error::ConfigError> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(crate::error::ConfigError::Invalid("剪贴板为空".to_owned()));
        }
        let parsed: ClipboardAction = serde_json::from_str(trimmed).map_err(|e| {
            crate::error::ConfigError::Invalid(format!("不是合法的动作配置 JSON：{e}"))
        })?;
        let action = Self {
            id: parsed.id.trim().to_owned(),
            name: parsed.name.trim().to_owned(),
            icon: parsed.icon,
            color: parsed.color,
            description: parsed.description.trim().to_owned(),
            steps: parsed.steps,
            icon_image: parsed.icon_image,
        };
        action.validate()?;
        Ok(action)
    }
}

/// 剪贴板动作配置的解析形态：`id` 可省略（粘贴时会分配新 id）。
#[derive(Deserialize)]
struct ClipboardAction {
    #[serde(default)]
    id: String,
    name: String,
    #[serde(default)]
    icon: IconId,
    #[serde(default)]
    color: Accent,
    #[serde(default)]
    description: String,
    #[serde(default)]
    steps: Vec<Step>,
    #[serde(default)]
    icon_image: Option<IconImage>,
}

/// 完整配置：设置 + 有序的动作列表（动作顺序即面板方格顺序）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// 配置格式版本。
    pub version: u32,
    /// 全局设置。
    pub settings: Settings,
    /// 面板上的动作，按显示顺序排列。
    pub actions: Vec<Action>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            settings: Settings::default(),
            actions: Vec::new(),
        }
    }
}

impl Config {
    /// 面板可容纳的最大方格数（固定 4×4 共 [`MAX_ACTIONS`] 格）。
    #[must_use]
    pub fn max_actions(&self) -> usize {
        MAX_ACTIONS
    }

    /// 把设置夹到合法区间并清理动作数据（去空白名称、非法参数）。
    ///
    /// 用于加载时容错：不因个别字段异常就丢弃整份配置。
    pub fn normalize(&mut self) {
        self.version = CONFIG_VERSION;
        self.settings.clamp_in_place();
        let max = self.max_actions();
        if self.actions.len() > max {
            self.actions.truncate(max);
        }
        for action in &mut self.actions {
            action.name = action.name.trim().to_owned();
            if action.name.chars().count() > MAX_NAME_CHARS {
                action.name = action.name.chars().take(MAX_NAME_CHARS).collect();
            }
            if !action.params_are_objects() {
                action.steps.retain(|s| s.params.is_object());
            }
            // 损坏的自定义图标不应导致整份配置不可用：丢弃后回退到内置矢量图标
            if action
                .icon_image
                .as_ref()
                .is_some_and(|img| !img.is_valid())
            {
                action.icon_image = None;
            }
        }
        self.actions.retain(|a| !a.name.is_empty());
    }

    /// 为导入或保存前做严格校验。
    ///
    /// # Errors
    ///
    /// 版本号过高、动作数量超限、动作 id 重复或任一动作不满足 [`Action::validate`] 时返回错误。
    pub fn validate(&self) -> Result<(), crate::error::ConfigError> {
        use crate::error::ConfigError;

        if self.version > CONFIG_VERSION {
            return Err(ConfigError::UnsupportedVersion {
                found: self.version,
                supported: CONFIG_VERSION,
            });
        }
        if !LONG_PRESS_RANGE.contains(&self.settings.long_press_ms) {
            return Err(ConfigError::Invalid(format!(
                "长按触发时长 {} ms 不在 {LONG_PRESS_RANGE:?} 范围内",
                self.settings.long_press_ms
            )));
        }
        let max = self.max_actions();
        if self.actions.len() > max {
            return Err(ConfigError::Invalid(format!(
                "动作数量 {} 超过面板容量上限 {max}（{GRID_COLS}×{GRID_ROWS} 网格）",
                self.actions.len()
            )));
        }
        let mut seen = std::collections::BTreeSet::new();
        for action in &self.actions {
            if !seen.insert(action.id.as_str()) {
                return Err(ConfigError::Invalid(format!("动作 id 重复：{}", action.id)));
            }
            if action.id.trim().is_empty() {
                return Err(ConfigError::Invalid("动作 id 不能为空".to_owned()));
            }
            action.validate()?;
        }
        Ok(())
    }

    /// 序列化为便于阅读与交换的 JSON（导出用）。
    ///
    /// # Errors
    ///
    /// 理论上的序列化失败（例如自定义序列化实现报错）会以 [`ConfigError::Parse`] 返回。
    pub fn to_export_json(&self) -> Result<String, crate::error::ConfigError> {
        let mut clean = self.clone();
        clean.normalize();
        Ok(serde_json::to_string_pretty(&clean)?)
    }

    /// 从导出文件内容恢复配置，并做完整的版本检查与结构校验。
    ///
    /// # Errors
    ///
    /// JSON 非法、版本过高或校验失败时返回对应 [`crate::error::ConfigError`]。
    pub fn from_import_json(text: &str) -> Result<Self, crate::error::ConfigError> {
        let config: Self = serde_json::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    /// 按 id 查找动作下标。
    #[must_use]
    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.actions.iter().position(|a| a.id == id)
    }
}

impl Action {
    fn params_are_objects(&self) -> bool {
        self.steps.iter().all(|s| s.params.is_object())
    }
}

/// 生成一个在当前动作列表中不重复的动作 id。
///
/// 采用「时间戳 + 进程内自增」的形式：不需要额外随机数依赖，也便于阅读与排查。
///
/// # Examples
///
/// ```
/// use quicker_panel::model::next_action_id;
/// let id = next_action_id(&[]);
/// assert!(id.starts_with("a-"));
/// ```
#[must_use]
pub fn next_action_id(existing: &[Action]) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    loop {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = format!("a-{:x}{:02x}", nanos, seq % 256);
        if !existing.iter().any(|a| a.id == candidate) {
            return candidate;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_action() -> Action {
        Action {
            id: "a-1".to_owned(),
            name: "打开记事本".to_owned(),
            icon: IconId::File,
            color: Accent::Sky,
            description: String::new(),
            steps: vec![Step::new(
                "launch",
                json!({"path": "C:\\Windows\\System32\\notepad.exe"}),
            )],
            icon_image: None,
        }
    }

    #[test]
    fn default_appearance_is_bright_light_theme() {
        let cfg = Config::default();
        assert_eq!(cfg.settings.theme, ThemeMode::Light);
        assert_eq!(ThemeMode::default(), ThemeMode::Light);
        assert_eq!(ThemeMode::ALL[0], ThemeMode::Light);
        assert_eq!(ThemeMode::Light.label(), "浅色");
        // 序列化结果与配置兼容性：theme 字段仍为 snake_case 字符串
        let text = serde_json::to_string(&cfg.settings).expect("序列化");
        assert!(text.contains("\"theme\":\"light\""), "{text}");
    }

    #[test]
    fn icon_lenient_parses_aliases_and_falls_back() {
        assert_eq!(IconId::from_lenient(" web "), IconId::Globe);
        assert_eq!(IconId::from_lenient("icon_ai"), IconId::Sparkles);
        assert_eq!(IconId::from_lenient("rocket"), IconId::Bolt);
        assert_eq!(IconId::from_lenient("???"), IconId::Bolt);
    }

    #[test]
    fn accent_lenient_parses_aliases_and_falls_back() {
        assert_eq!(Accent::from_lenient("Purple"), Accent::Violet);
        assert_eq!(Accent::from_lenient("orange"), Accent::Amber);
        assert_eq!(Accent::from_lenient("nope"), Accent::Green);
    }

    #[test]
    fn endpoint_appends_suffix_once() {
        let mut cfg = DeepSeekConfig::default();
        assert_eq!(cfg.endpoint(), "https://api.deepseek.com/chat/completions");
        cfg.base_url = "https://api.deepseek.com/v1/".to_owned();
        assert_eq!(
            cfg.endpoint(),
            "https://api.deepseek.com/v1/chat/completions"
        );
        cfg.base_url = "  ".to_owned();
        assert_eq!(cfg.endpoint(), "https://api.deepseek.com/chat/completions");
    }

    #[test]
    fn validate_rejects_empty_name_and_steps() {
        let mut action = sample_action();
        assert!(action.validate().is_ok());

        action.name = "   ".to_owned();
        assert!(action.validate().is_err());

        let mut action = sample_action();
        action.steps.clear();
        assert!(action.validate().is_err());

        let mut action = sample_action();
        action.steps[0].params = json!("not-an-object");
        assert!(action.validate().is_err());
    }

    #[test]
    fn validate_rejects_too_long_name_and_too_many_steps() {
        let mut action = sample_action();
        action.name = "很".repeat(MAX_NAME_CHARS + 1);
        assert!(action.validate().is_err());

        let mut action = sample_action();
        action.steps = (0..=MAX_STEPS)
            .map(|_| Step::new("wait", json!({"ms": 1})))
            .collect();
        assert!(action.validate().is_err());
    }

    #[test]
    fn config_roundtrip_json() {
        let mut cfg = Config::default();
        cfg.actions.push(sample_action());
        let text = cfg.to_export_json().expect("导出成功");
        let back = Config::from_import_json(&text).expect("导入成功");
        assert_eq!(cfg, back);
    }

    #[test]
    fn config_import_rejects_newer_version_and_duplicate_ids() {
        let cfg = Config {
            version: CONFIG_VERSION + 1,
            ..Config::default()
        };
        let text = serde_json::to_string(&cfg).expect("序列化");
        assert!(matches!(
            Config::from_import_json(&text),
            Err(crate::error::ConfigError::UnsupportedVersion { .. })
        ));

        let mut cfg = Config::default();
        cfg.actions.push(sample_action());
        cfg.actions.push(sample_action());
        let text = serde_json::to_string(&cfg).expect("序列化");
        assert!(matches!(
            Config::from_import_json(&text),
            Err(crate::error::ConfigError::Invalid(_))
        ));
    }

    #[test]
    fn normalize_clamps_settings_and_truncates_actions() {
        let mut cfg = Config::default();
        cfg.settings.long_press_ms = 5;
        cfg.settings.deepseek.base_url = "  ".to_owned();
        for i in 0..30 {
            cfg.actions.push(Action {
                id: format!("a-{i}"),
                name: format!("动作{i}"),
                icon: IconId::Bolt,
                color: Accent::Green,
                description: String::new(),
                steps: vec![Step::new("wait", json!({"ms": 1}))],
                icon_image: None,
            });
        }
        cfg.normalize();
        assert_eq!(cfg.settings.long_press_ms, 180);
        assert_eq!(cfg.actions.len(), MAX_ACTIONS);
        assert_eq!(cfg.actions.len(), 16);
        assert_eq!(cfg.settings.deepseek.base_url, "https://api.deepseek.com");
    }

    #[test]
    fn next_action_id_avoids_collisions() {
        let mut existing = Vec::new();
        let mut ids = std::collections::BTreeSet::new();
        for _ in 0..50 {
            let id = next_action_id(&existing);
            assert!(ids.insert(id.clone()), "id 出现重复：{id}");
            existing.push(Action {
                id,
                name: "x".to_owned(),
                icon: IconId::Bolt,
                color: Accent::Green,
                description: String::new(),
                steps: vec![Step::new("wait", json!({"ms": 1}))],
                icon_image: None,
            });
        }
    }

    #[test]
    fn step_builder_sets_delay() {
        let step = Step::new("wait", json!({"ms": 10})).with_delay_ms(250);
        assert_eq!(step.delay_ms, 250);
        assert!(!step.continue_on_error);
    }

    #[test]
    fn grid_is_fixed_4x4_with_sixteen_slots() {
        let cfg = Config::default();
        assert_eq!((GRID_COLS, GRID_ROWS), (4, 4));
        assert_eq!(MAX_ACTIONS, 16);
        assert_eq!(cfg.max_actions(), 16);
    }

    #[test]
    fn validate_rejects_more_than_sixteen_actions() {
        let mut cfg = Config::default();
        for i in 0..=MAX_ACTIONS {
            cfg.actions.push(Action {
                id: format!("a-{i}"),
                name: format!("动作{i}"),
                icon: IconId::Bolt,
                color: Accent::Green,
                description: String::new(),
                steps: vec![Step::new("wait", json!({"ms": 1}))],
                icon_image: None,
            });
        }
        let err = cfg.validate().expect_err("17 个动作应超限");
        assert!(err.to_string().contains("上限 16"), "{err}");
        assert!(err.to_string().contains("4×4"), "{err}");
    }

    #[test]
    fn icon_image_validates_and_roundtrips_through_config() {
        let pixels: Vec<u8> = (0..64u8).map(|i| i.wrapping_mul(4)).collect();
        let image = IconImage::from_rgba(4, 4, &pixels).expect("4×4 合法");
        assert_eq!(image.decode().as_deref(), Some(pixels.as_slice()));
        assert!(image.is_valid());
        assert_eq!(image.content_hash(), image.clone().content_hash());

        // 尺寸越界 / 数据长度不匹配
        assert!(IconImage::from_rgba(4, 4, &pixels[..63]).is_none());
        assert!(
            IconImage::from_rgba(2, 2, &[255; 16]).is_none(),
            "小于最小边长 4"
        );
        assert!(IconImage::from_rgba(MAX_ICON_SIDE + 1, 4, &pixels).is_none());
        let broken = IconImage {
            width: 4,
            height: 4,
            rgba: "not-base64!!".to_owned(),
        };
        assert!(!broken.is_valid());

        // 带位图图标的动作可完整导出导入
        let mut action = sample_action();
        action.icon_image = Some(image);
        action.validate().expect("带合法图标的动作应通过校验");
        let text = serde_json::to_string(&action).expect("序列化");
        assert!(text.contains("icon_image"), "{text}");
        let back: Action = serde_json::from_str(&text).expect("反序列化");
        assert_eq!(back, action);

        // 无位图图标时导出省略该字段，保持配置简洁
        let plain = serde_json::to_string(&sample_action()).expect("序列化");
        assert!(!plain.contains("icon_image"), "{plain}");

        // 校验拒绝损坏的图标；normalize 丢弃损坏图标并回退
        let mut bad = sample_action();
        bad.icon_image = Some(broken);
        assert!(bad.validate().is_err());
        let mut cfg = Config::default();
        cfg.actions.push(bad);
        cfg.normalize();
        assert!(cfg.actions[0].icon_image.is_none());
    }

    #[test]
    fn legacy_columns_field_is_ignored_on_load() {
        // 旧配置里带 `columns` 字段也应能正常加载（serde 默认忽略未知字段）
        let legacy = r#"{"version":1,"settings":{"long_press_ms":300,"theme":"light","columns":5,"deepseek":{"base_url":"https://api.deepseek.com","model":"deepseek-chat"}},"actions":[]}"#;
        let cfg: Config = serde_json::from_str(legacy).expect("旧配置可加载");
        assert_eq!(cfg.settings.long_press_ms, 300);
        let exported = cfg.to_export_json().expect("导出");
        assert!(
            !exported.contains("columns"),
            "导出不再包含 columns：{exported}"
        );
    }

    #[test]
    fn model_is_always_normalized_to_flash() {
        assert_eq!(DeepSeekConfig::default().model, DEEPSEEK_MODEL);
        assert_eq!(DEEPSEEK_MODEL, "deepseek-flash");
        let legacy = r#"{"version":1,"settings":{"long_press_ms":300,"theme":"light","deepseek":{"base_url":"https://api.deepseek.com","model":"deepseek-reasoner"}},"actions":[]}"#;
        let mut cfg: Config = serde_json::from_str(legacy).expect("旧配置可加载");
        cfg.normalize();
        assert_eq!(
            cfg.settings.deepseek.model, "deepseek-flash",
            "旧模型应自动迁移为 deepseek-flash"
        );
        cfg.settings.deepseek.model = "deepseek-chat".to_owned();
        cfg.normalize();
        assert_eq!(cfg.settings.deepseek.model, "deepseek-flash");
    }
}
