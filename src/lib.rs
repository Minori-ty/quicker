//! # quicker_panel
//!
//! 纯 Rust 实现的桌面快捷面板（Quicker 风格）核心库：
//!
//! - [`model`]：配置 / 动作 / 步骤 / 外观的数据模型；
//! - [`config`]：配置落盘、密钥分离、导出导入与损坏自愈；
//! - [`plugin`]：可插拔动作插件（内置 9 个 + 外部清单插件）；
//! - [`executor`]：组合动作的顺序执行引擎；
//! - [`ai`]：基于 DeepSeek 的自然语言生成组合动作；
//! - [`hotkey`]：全局「长按右键」检测；
//! - [`autostart`]：开机自启动（写入当前用户注册表启动项）；
//! - [`icon`]：从程序文件提取软件自带图标（「打开软件」动作使用）；
//! - [`app`]：egui 界面（浮窗面板 + 管理窗口）。
//!
//! 库与二进制分离：`main.rs` 只负责解析启动参数、初始化日志与拉起 GUI，
//! 其余逻辑都在库里，可独立测试。

pub mod ai;
pub mod app;
pub mod autostart;
pub mod config;
pub mod error;
pub mod executor;
mod helper;
pub mod hotkey;
pub mod icon;
pub mod installed;
pub mod model;
pub mod net;
pub mod plugin;
mod ps;
pub mod single;

/// 程序版本（取自 Cargo.toml）。
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
