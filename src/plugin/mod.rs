//! 可插拔动作插件系统。
//!
//! 一个「动作」由 1 个或多个「步骤」组成，每一步调用一个实现了 [`ActionPlugin`]
//! 的插件。插件分两类：
//!
//! - **内置插件**：随程序编译，见 [`builtin`]；
//! - **外部插件**：把清单文件（`plugins/*.json`）放进插件目录即可生效，见 [`external`]。
//!
//! 两类插件走同一套参数描述 [`ParamSpec`]、同一套校验与执行入口，
//! 因此编辑器表单、AI 提示词目录、执行引擎都不需要区分插件来源。

pub mod builtin;
pub mod external;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::error::PluginError;

/// 参数控件的类型，同时决定校验与归一化规则。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ParamKind {
    /// 普通单行文本。
    #[default]
    Text,
    /// 文件或目录路径。
    Path,
    /// 网址。
    Url,
    /// 非负整数。
    Number,
    /// 布尔开关。
    Bool,
}

impl ParamKind {
    /// 中文类型名（用于提示与 AI 提示词）。
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            ParamKind::Text => "文本",
            ParamKind::Path => "路径",
            ParamKind::Url => "网址",
            ParamKind::Number => "非负整数",
            ParamKind::Bool => "布尔",
        }
    }

    fn type_hint(self) -> &'static str {
        match self {
            ParamKind::Text => "必须是文本",
            ParamKind::Path => "必须是路径文本",
            ParamKind::Url => "必须是网址文本",
            ParamKind::Number => "必须是非负整数",
            ParamKind::Bool => "必须是布尔值（true / false）",
        }
    }
}

/// 插件对一个参数的声明。编辑器据此渲染表单，AI 提示词据此生成目录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParamSpec {
    /// 参数键名（写入步骤的 `params`）。
    pub key: String,
    /// 面向用户的标签。
    #[serde(default)]
    pub label: String,
    /// 参数类型。
    #[serde(default)]
    pub kind: ParamKind,
    /// 是否必填。
    #[serde(default)]
    pub required: bool,
    /// 输入框占位提示。
    #[serde(default)]
    pub placeholder: String,
    /// 辅助说明。
    #[serde(default)]
    pub help: String,
}

impl ParamSpec {
    /// 创建一个可选参数。
    #[must_use]
    pub fn new(key: &str, label: &str, kind: ParamKind) -> Self {
        Self {
            key: key.to_owned(),
            label: label.to_owned(),
            kind,
            required: false,
            placeholder: String::new(),
            help: String::new(),
        }
    }

    /// 标记为必填（链式调用）。
    #[must_use]
    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }

    /// 设置占位提示（链式调用）。
    #[must_use]
    pub fn placeholder(mut self, text: &str) -> Self {
        self.placeholder = text.to_owned();
        self
    }

    /// 设置辅助说明（链式调用）。
    #[must_use]
    pub fn help(mut self, text: &str) -> Self {
        self.help = text.to_owned();
        self
    }
}

/// 插件来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginOrigin {
    /// 随程序编译的内置插件。
    Builtin,
    /// 由 `plugins/*.json` 清单加载的外部插件。
    External,
}

/// 传给插件执行的上下文：目前提供协作式取消与可中断等待。
#[derive(Debug)]
pub struct ExecContext<'a> {
    cancel: &'a AtomicBool,
}

impl<'a> ExecContext<'a> {
    /// 基于取消标志创建上下文。
    #[must_use]
    pub fn new(cancel: &'a AtomicBool) -> Self {
        Self { cancel }
    }

    /// 是否已被要求取消。
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// 等待指定毫秒；期间每 25ms 检查一次取消标志。
    ///
    /// 返回 `true` 表示完整等完，`false` 表示等待期间被取消。
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::atomic::AtomicBool;
    /// use quicker_panel::plugin::ExecContext;
    /// let cancel = AtomicBool::new(false);
    /// let ctx = ExecContext::new(&cancel);
    /// assert!(ctx.sleep_interruptible(0));
    /// ```
    #[must_use]
    pub fn sleep_interruptible(&self, ms: u64) -> bool {
        let mut remaining = ms;
        while remaining > 0 {
            if self.is_cancelled() {
                return false;
            }
            let chunk = remaining.min(25);
            std::thread::sleep(Duration::from_millis(chunk));
            remaining -= chunk;
        }
        !self.is_cancelled()
    }
}

/// 动作插件的统一接口。
///
/// 实现者只需提供元信息、参数声明与 `execute`；默认的 `validate` 会按参数声明校验。
pub trait ActionPlugin: Send + Sync {
    /// 稳定唯一 id（小写字母、数字、下划线、连字符），写入步骤的 `plugin` 字段。
    fn id(&self) -> &str;

    /// 中文名称。
    fn name(&self) -> &str;

    /// 一句话说明（用于插件页与 AI 提示词）。
    fn description(&self) -> &str;

    /// 参数声明列表。
    fn params(&self) -> Vec<ParamSpec>;

    /// 按参数声明校验 `params`。
    ///
    /// # Errors
    ///
    /// 参数不是对象、缺少必填项或类型不符时返回 [`PluginError::InvalidParams`]。
    fn validate(&self, params: &Value) -> Result<(), PluginError> {
        validate_against(&self.params(), params)
    }

    /// 执行插件，返回一句面向用户的短消息（成功提示）。
    ///
    /// # Errors
    ///
    /// 执行失败时返回 [`PluginError::Execution`] 等错误。
    fn execute(&self, params: &Value, ctx: &ExecContext<'_>) -> Result<String, PluginError>;

    /// 插件来源。
    fn origin(&self) -> PluginOrigin {
        PluginOrigin::Builtin
    }
}

/// 读取字符串参数（自动去首尾空白，缺失时为空串）。
#[must_use]
pub fn param_str(params: &Value, key: &str) -> String {
    params
        .get(key)
        .map(value_to_trimmed_string)
        .unwrap_or_default()
}

fn value_to_trimmed_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.trim().to_owned(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

/// 读取非负整数参数（接受数字或数字字符串）。
#[must_use]
pub fn param_u64(params: &Value, key: &str) -> Option<u64> {
    let value = params.get(key)?;
    match value {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

/// 读取布尔参数（接受布尔值或 `"true"` / `"false"` / `"1"` / `"0"`）。
#[must_use]
pub fn param_bool(params: &Value, key: &str) -> Option<bool> {
    let value = params.get(key)?;
    match value {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => Some(n.as_i64().unwrap_or(0) != 0),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Some(true),
            "false" | "0" | "no" | "off" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// 按声明类型把单个参数值归一化；无法转换时返回 `None`。
#[must_use]
pub fn coerce_value(kind: ParamKind, value: &Value) -> Option<Value> {
    match kind {
        ParamKind::Text | ParamKind::Path | ParamKind::Url => match value {
            Value::String(s) => Some(Value::String(s.trim().to_owned())),
            Value::Number(n) => Some(Value::String(n.to_string())),
            Value::Bool(b) => Some(Value::String(b.to_string())),
            _ => None,
        },
        ParamKind::Number => match value {
            Value::Number(n) => n.as_u64().map(|u| json!(u)),
            Value::String(s) => s.trim().parse::<u64>().ok().map(|u| json!(u)),
            _ => None,
        },
        ParamKind::Bool => param_bool(&json!({ "v": value }), "v").map(Value::Bool),
    }
}

/// 按参数声明校验 `params`。
///
/// # Errors
///
/// 参数不是对象、缺少必填项或类型不符时返回 [`PluginError::InvalidParams`]。
///
/// # Examples
///
/// ```
/// use serde_json::json;
/// use quicker_panel::plugin::{validate_against, ParamKind, ParamSpec};
/// let specs = [ParamSpec::new("ms", "毫秒", ParamKind::Number).required()];
/// assert!(validate_against(&specs, &json!({"ms": "500"})).is_ok());
/// assert!(validate_against(&specs, &json!({})).is_err());
/// ```
pub fn validate_against(specs: &[ParamSpec], params: &Value) -> Result<(), PluginError> {
    let Some(obj) = params.as_object() else {
        return Err(PluginError::InvalidParams(
            "参数必须是 JSON 对象".to_owned(),
        ));
    };
    for spec in specs {
        let label = if spec.label.is_empty() {
            spec.key.as_str()
        } else {
            spec.label.as_str()
        };
        let Some(raw) = obj.get(&spec.key) else {
            if spec.required {
                return Err(PluginError::InvalidParams(format!(
                    "缺少必填参数「{label}」（{}）",
                    spec.key
                )));
            }
            continue;
        };
        if is_blank(raw) {
            if spec.required {
                return Err(PluginError::InvalidParams(format!(
                    "必填参数「{label}」（{}）不能为空",
                    spec.key
                )));
            }
            continue;
        }
        if coerce_value(spec.kind, raw).is_none() {
            return Err(PluginError::InvalidParams(format!(
                "参数「{label}」（{}）{}",
                spec.key,
                spec.kind.type_hint()
            )));
        }
    }
    Ok(())
}

/// 把参数对象归一化为干净的形态：只保留声明过的键、按类型转换、丢弃空的可选项。
///
/// 未在声明里的键会被丢弃，避免把模型幻觉出来的字段写进配置。
#[must_use]
pub fn normalize_params(specs: &[ParamSpec], params: &Value) -> Value {
    let mut out = Map::new();
    let Some(obj) = params.as_object() else {
        return Value::Object(out);
    };
    for spec in specs {
        let Some(raw) = obj.get(&spec.key) else {
            continue;
        };
        if is_blank(raw) {
            continue;
        }
        if let Some(value) = coerce_value(spec.kind, raw) {
            out.insert(spec.key.clone(), value);
        }
    }
    Value::Object(out)
}

/// 为某个插件生成带默认值的空参数对象（布尔参数预置为 `false`）。
#[must_use]
pub fn default_params(specs: &[ParamSpec]) -> Value {
    let mut out = Map::new();
    for spec in specs {
        match spec.kind {
            ParamKind::Bool => {
                out.insert(spec.key.clone(), Value::Bool(false));
            }
            ParamKind::Number => {
                out.insert(spec.key.clone(), Value::String(String::new()));
            }
            _ => {
                out.insert(spec.key.clone(), Value::String(String::new()));
            }
        }
    }
    Value::Object(out)
}

fn is_blank(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        _ => false,
    }
}

/// 插件注册表：内置插件 + 外部清单插件，按 id 索引。
#[derive(Clone)]
pub struct PluginRegistry {
    plugins: Vec<Arc<dyn ActionPlugin>>,
    warnings: Vec<String>,
    manifests: BTreeMap<String, PathBuf>,
}

impl Default for PluginRegistry {
    fn default() -> Self {
        Self::with_builtins()
    }
}

impl PluginRegistry {
    /// 只包含内置插件的注册表。
    #[must_use]
    pub fn with_builtins() -> Self {
        let mut registry = Self {
            plugins: Vec::new(),
            warnings: Vec::new(),
            manifests: BTreeMap::new(),
        };
        for plugin in builtin::builtin_plugins() {
            registry.register(plugin);
        }
        registry
    }

    /// 加载内置插件，并扫描 `plugins_dir/*.json` 装载外部插件。
    ///
    /// 目录不存在不算错误；单个清单损坏只会记入 [`Self::warnings`]，不影响其他插件。
    #[must_use]
    pub fn load(plugins_dir: &Path) -> Self {
        let mut registry = Self::with_builtins();
        let (external, warnings) = external::load_plugins_dir(plugins_dir);
        registry.warnings.extend(warnings);
        for (plugin, path) in external {
            let id = plugin.id().to_owned();
            registry.manifests.insert(id.clone(), path);
            registry.register(plugin);
        }
        registry
    }

    /// 注册一个插件；id 重复或为空时记入警告并忽略。
    pub fn register(&mut self, plugin: Arc<dyn ActionPlugin>) {
        let id = plugin.id().to_owned();
        if id.trim().is_empty() {
            self.warnings
                .push(format!("插件「{}」的 id 为空，已忽略", plugin.name()));
            return;
        }
        if self.plugins.iter().any(|p| p.id() == id) {
            self.warnings
                .push(format!("插件 id `{id}` 重复，已忽略后注册的同名插件"));
            return;
        }
        self.plugins.push(plugin);
    }

    /// 按 id 查找插件。
    #[must_use]
    pub fn get(&self, id: &str) -> Option<Arc<dyn ActionPlugin>> {
        self.plugins.iter().find(|p| p.id() == id).cloned()
    }

    /// 按 id 判断插件是否存在。
    #[must_use]
    pub fn contains(&self, id: &str) -> bool {
        self.plugins.iter().any(|p| p.id() == id)
    }

    /// 全部插件（内置在前、外部在后，按注册顺序）。
    #[must_use]
    pub fn all(&self) -> &[Arc<dyn ActionPlugin>] {
        &self.plugins
    }

    /// 加载阶段产生的警告（损坏的清单、重复 id 等）。
    #[must_use]
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// 外部插件清单文件路径（内置插件返回 `None`）。
    #[must_use]
    pub fn manifest_path(&self, id: &str) -> Option<&Path> {
        self.manifests.get(id).map(PathBuf::as_path)
    }

    /// 生成给大模型看的插件目录文本（含每个参数的键、类型、是否必填与说明）。
    #[must_use]
    pub fn prompt_catalog(&self) -> String {
        let mut out = String::new();
        for plugin in &self.plugins {
            out.push_str(&format!(
                "### {} — {}\n{}\n参数：\n",
                plugin.id(),
                plugin.name(),
                plugin.description()
            ));
            let params = plugin.params();
            if params.is_empty() {
                out.push_str("- （无参数）\n");
            }
            for spec in params {
                let label = if spec.label.is_empty() {
                    spec.key.as_str()
                } else {
                    spec.label.as_str()
                };
                let need = if spec.required { "必填" } else { "选填" };
                out.push_str(&format!("- `{}`（{}，{}）", spec.key, label, need));
                if !spec.help.is_empty() {
                    out.push_str(&format!("：{}", spec.help));
                }
                if !spec.placeholder.is_empty() {
                    out.push_str(&format!("，例如 `{}`", spec.placeholder));
                }
                out.push('\n');
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_requires_mandatory_and_checks_types() {
        let specs = [
            ParamSpec::new("ms", "毫秒", ParamKind::Number).required(),
            ParamSpec::new("flag", "开关", ParamKind::Bool),
        ];
        assert!(validate_against(&specs, &json!({"ms": 100})).is_ok());
        assert!(validate_against(&specs, &json!({"ms": "100", "flag": "true"})).is_ok());

        let err = validate_against(&specs, &json!({})).expect_err("缺必填");
        assert!(err.to_string().contains("毫秒"), "{err}");

        assert!(validate_against(&specs, &json!({"ms": ""})).is_err());
        assert!(validate_against(&specs, &json!({"ms": -1})).is_err());
        assert!(validate_against(&specs, &json!({"ms": 1.5})).is_err());
        assert!(validate_against(&specs, &json!({"ms": "abc"})).is_err());
        assert!(validate_against(&specs, &json!({"ms": 1, "flag": "maybe"})).is_err());
        assert!(validate_against(&specs, &json!(["not", "object"])).is_err());
    }

    #[test]
    fn normalize_drops_unknown_and_blank_and_coerces() {
        let specs = [
            ParamSpec::new("path", "路径", ParamKind::Path).required(),
            ParamSpec::new("ms", "毫秒", ParamKind::Number),
            ParamSpec::new("flag", "开关", ParamKind::Bool),
        ];
        let raw = json!({
            "path": "  C:\\a.exe ", "ms": "250", "flag": "true", "unknown": 1, "extra": ""
        });
        let clean = normalize_params(&specs, &raw);
        assert_eq!(clean, json!({"path": "C:\\a.exe", "ms": 250, "flag": true}));

        let clean = normalize_params(
            &specs,
            &json!({"path": "x", "ms": "", "flag": false, "junk": "y"}),
        );
        assert_eq!(clean, json!({"path": "x", "flag": false}));
    }

    #[test]
    fn registry_skips_duplicate_ids_with_warning() {
        struct Dup;
        impl ActionPlugin for Dup {
            fn id(&self) -> &str {
                "launch"
            }
            fn name(&self) -> &str {
                "重复插件"
            }
            fn description(&self) -> &str {
                ""
            }
            fn params(&self) -> Vec<ParamSpec> {
                Vec::new()
            }
            fn execute(&self, _p: &Value, _c: &ExecContext<'_>) -> Result<String, PluginError> {
                Ok(String::new())
            }
        }
        let mut registry = PluginRegistry::with_builtins();
        let before = registry.all().len();
        registry.register(Arc::new(Dup));
        assert_eq!(registry.all().len(), before);
        assert!(registry.warnings().iter().any(|w| w.contains("重复")));
    }

    #[test]
    fn prompt_catalog_lists_every_plugin_and_params() {
        let registry = PluginRegistry::with_builtins();
        let catalog = registry.prompt_catalog();
        for plugin in registry.all() {
            assert!(catalog.contains(plugin.id()));
        }
        assert!(catalog.contains("`path`"));
        assert!(catalog.contains("必填"));
    }

    #[test]
    fn sleep_interruptible_stops_when_cancelled() {
        let cancel = AtomicBool::new(true);
        let ctx = ExecContext::new(&cancel);
        assert!(!ctx.sleep_interruptible(10_000));
        cancel.store(false, Ordering::Relaxed);
        assert!(ctx.sleep_interruptible(1));
    }

    #[test]
    fn param_helpers_read_values() {
        let params = json!({"s": " hi ", "n": " 42 ", "b": "yes", "bad": {}});
        assert_eq!(param_str(&params, "s"), "hi");
        assert_eq!(param_str(&params, "bad"), "");
        assert_eq!(param_u64(&params, "n"), Some(42));
        assert_eq!(param_bool(&params, "b"), Some(true));
        assert_eq!(param_bool(&params, "missing"), None);
    }
}
