//! 全 crate 统一的错误类型。
//!
//! 每个可恢复的失败分支都有明确的枚举变体，配合 `thiserror` 生成中文可读消息，
//! 生产代码中不出现 `unwrap()` / `expect()` / `panic!`。

use thiserror::Error;

/// 配置读写、导入导出相关的错误。
#[derive(Debug, Error)]
pub enum ConfigError {
    /// 无法确定配置目录（例如系统未提供 AppData）且回退目录也不可用。
    #[error("配置目录不可用：{0}")]
    DirUnavailable(String),

    /// 文件系统 I/O 失败。
    #[error("读写文件失败（{path}）：{source}")]
    Io {
        /// 出错的文件路径。
        path: String,
        /// 底层 I/O 错误。
        #[source]
        source: std::io::Error,
    },

    /// JSON 解析或序列化失败。
    #[error("配置 JSON 解析失败：{0}")]
    Parse(#[from] serde_json::Error),

    /// 配置声明的版本号高于当前程序支持的版本。
    #[error("配置版本 {found} 高于当前支持的最高版本 {supported}，请升级程序")]
    UnsupportedVersion {
        /// 配置文件中的版本号。
        found: u32,
        /// 程序支持的最高版本号。
        supported: u32,
    },

    /// 配置内容未通过结构校验。
    #[error("配置校验失败：{0}")]
    Invalid(String),
}

/// 插件参数校验与执行阶段的错误。
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PluginError {
    /// 引用了注册表中不存在的插件 id。
    #[error("插件 `{0}` 不存在")]
    NotFound(String),

    /// 参数缺失、类型不对或取值非法。
    #[error("参数校验失败：{0}")]
    InvalidParams(String),

    /// 插件执行失败（进程启动失败、非零退出码、网络错误等）。
    #[error("{0}")]
    Execution(String),

    /// 用户在步骤执行过程中主动取消（例如框选截图时按 Esc / 右键）。
    /// 执行引擎把它视为「已取消」而不是失败：后续步骤跳过，界面不弹错误提示。
    #[error("已取消")]
    Cancelled,

    /// 外部插件清单（manifest）内容不合法。
    #[error("插件清单无效：{0}")]
    InvalidManifest(String),
}

/// 框选截图助手（常驻遮罩进程）相关的错误。
#[derive(Debug, Error)]
pub enum ShotError {
    /// 当前系统不支持框选截图（仅 Windows 实现）。
    #[error("当前系统不支持框选截图")]
    Unsupported,

    /// 无法启动截图助手进程。
    #[error("启动截图助手失败：{0}")]
    Spawn(String),

    /// 截图助手未能在限定时间内就绪。
    #[error("截图助手启动失败：{0}")]
    Startup(String),

    /// 截图助手执行出错（遮罩脚本抛错、进程退出等）。
    #[error("{0}")]
    Worker(String),

    /// 截图助手返回了无法识别的结果。
    #[error("截图助手返回了无法识别的结果：{0}")]
    BadReply(String),

    /// 等待用户框选超时，遮罩进程已被结束。
    #[error("截图超时：未在 3 分钟内完成框选")]
    Timeout,
}

/// 调用 DeepSeek（或兼容 OpenAI Chat Completions 的服务）时的错误。
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AiError {
    /// 本地没有可用的 API Key，也没有设置环境变量 `DEEPSEEK_API_KEY`。
    #[error("尚未配置 DeepSeek API Key，请先在「设置 → DeepSeek AI」中填写")]
    MissingKey,

    /// 用户输入的描述为空或只有空白字符。
    #[error("请先描述你想让这个动作做什么")]
    EmptyPrompt,

    /// 请求无法发出或读取响应失败。
    #[error("网络请求失败：{0}")]
    Network(String),

    /// 服务端返回了非 2xx 状态码。
    #[error("DeepSeek 返回错误 {status}：{message}")]
    Api {
        /// HTTP 状态码。
        status: u16,
        /// 面向用户的中文说明。
        message: String,
    },

    /// 模型回复不是合法的 JSON 动作描述。
    #[error("AI 返回内容无法解析为动作：{0}")]
    BadResponse(String),

    /// 模型给出的动作未通过插件校验（未知插件、缺参数等）。
    #[error("AI 生成的动作未通过校验：{0}")]
    InvalidDraft(String),
}

/// 从程序文件提取自带图标时的错误。
#[derive(Debug, Error)]
pub enum IconError {
    /// 目标文件不存在。
    #[error("文件不存在：{0}")]
    NotFound(String),

    /// 当前系统不支持提取程序图标（仅 Windows 实现）。
    #[error("当前系统不支持提取程序图标")]
    Unsupported,

    /// 无法启动图标提取进程（Windows PowerShell）。
    #[error("无法启动图标提取进程：{0}")]
    Spawn(#[source] std::io::Error),

    /// 图标提取超时。
    #[error("提取程序图标超时")]
    Timeout,

    /// 文件没有关联图标或提取结果为空。
    #[error("未能从该文件读取到图标")]
    NoIcon,

    /// 提取进程返回的数据格式不符合预期。
    #[error("图标数据格式异常：{0}")]
    BadData(String),
}

/// 扫描已安装软件时的错误。
#[derive(Debug, Error)]
pub enum InstalledError {
    /// 当前系统不支持扫描已安装软件（仅 Windows 实现）。
    #[error("当前系统不支持扫描已安装软件")]
    Unsupported,

    /// 无法启动扫描进程。
    #[error("无法启动软件扫描进程：{0}")]
    Spawn(#[source] std::io::Error),

    /// 扫描超时。
    #[error("扫描已安装软件超时")]
    Timeout,

    /// 扫描输出格式异常。
    #[error("已安装软件列表格式异常：{0}")]
    BadData(String),
}

/// 读写开机自启动项时的错误。
#[derive(Debug, Error)]
pub enum AutostartError {
    /// 无法获取当前程序路径。
    #[error("无法获取当前程序路径：{0}")]
    ExePath(String),

    /// `reg.exe` 返回了非预期错误。
    #[error("{0}")]
    Registry(String),

    /// 当前系统不支持开机自启动（仅 Windows 实现）。
    #[error("当前系统不支持开机自启动")]
    Unsupported,
}
