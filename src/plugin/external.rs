//! 外部插件：把清单 JSON 放进 `plugins/` 目录即可热插拔，无需重新编译主程序。
//!
//! 清单格式（`plugins/<id>.json`）：
//!
//! ```json
//! {
//!   "id": "notify",
//!   "name": "系统通知",
//!   "description": "弹出系统通知",
//!   "command": "C:/tools/notify.exe",
//!   "args": ["--json"],
//!   "params": [
//!     { "key": "title", "label": "标题", "kind": "text", "required": true }
//!   ]
//! }
//! ```
//!
//! 执行协议：主程序启动 `command args...`，把
//! `{"plugin":"<id>","params":{...}}` 写入子进程 stdin 后关闭；
//! 退出码 0 视为成功（stdout 首个非空行作为成功提示），非 0 视为失败（stderr 末个非空行作为错误说明）。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{validate_against, ActionPlugin, ExecContext, ParamSpec, PluginOrigin};
use crate::error::PluginError;

/// [`load_plugins_dir`] 的返回类型：成功加载的插件（含清单路径）与警告列表。
pub type PluginScanResult = (Vec<(Arc<dyn ActionPlugin>, PathBuf)>, Vec<String>);

/// 外部插件清单文件结构。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginManifest {
    /// 插件 id（小写字母、数字、下划线、连字符，1~32 位）。
    pub id: String,
    /// 中文名称。
    pub name: String,
    /// 一句话说明。
    #[serde(default)]
    pub description: String,
    /// 可执行文件路径（建议写绝对路径）。
    pub command: String,
    /// 固定附加参数。
    #[serde(default)]
    pub args: Vec<String>,
    /// 参数声明。
    #[serde(default)]
    pub params: Vec<ParamSpec>,
}

/// 由清单驱动的外部插件。
#[derive(Debug, Clone)]
pub struct ExternalPlugin {
    manifest: PluginManifest,
    manifest_path: PathBuf,
}

impl ExternalPlugin {
    /// 从清单文件读取并校验。
    ///
    /// # Errors
    ///
    /// 读取失败返回 [`PluginError::InvalidManifest`]；JSON 非法返回 [`PluginError::InvalidManifest`]；
    /// 字段不满足约束返回 [`PluginError::InvalidManifest`]。
    pub fn from_manifest_file(path: &Path) -> Result<Self, PluginError> {
        let text = std::fs::read_to_string(path).map_err(|e| {
            PluginError::InvalidManifest(format!("读取 {} 失败：{e}", path.display()))
        })?;
        Self::from_json(&text, path)
    }

    /// 从 JSON 文本解析并校验清单。
    ///
    /// # Errors
    ///
    /// JSON 非法或字段不满足约束时返回 [`PluginError::InvalidManifest`]。
    pub fn from_json(text: &str, manifest_path: &Path) -> Result<Self, PluginError> {
        let manifest: PluginManifest = serde_json::from_str(text)
            .map_err(|e| PluginError::InvalidManifest(format!("JSON 解析失败：{e}")))?;
        validate_manifest(&manifest)?;
        Ok(Self {
            manifest,
            manifest_path: manifest_path.to_path_buf(),
        })
    }

    /// 清单文件路径。
    #[must_use]
    pub fn manifest_path(&self) -> &Path {
        &self.manifest_path
    }

    /// 清单内容。
    #[must_use]
    pub fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }
}

/// 校验清单字段：id / name / command 必填，参数键名合法且不重复。
///
/// # Errors
///
/// 任一约束不满足时返回 [`PluginError::InvalidManifest`]。
pub fn validate_manifest(manifest: &PluginManifest) -> Result<(), PluginError> {
    let id = manifest.id.trim();
    if id.is_empty() || id.len() > 32 {
        return Err(PluginError::InvalidManifest(
            "id 长度需为 1~32 个字符".to_owned(),
        ));
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        return Err(PluginError::InvalidManifest(format!(
            "id `{id}` 只能包含小写字母、数字、下划线与连字符"
        )));
    }
    if manifest.name.trim().is_empty() {
        return Err(PluginError::InvalidManifest("name 不能为空".to_owned()));
    }
    if manifest.command.trim().is_empty() {
        return Err(PluginError::InvalidManifest("command 不能为空".to_owned()));
    }
    let mut seen = std::collections::BTreeSet::new();
    for spec in &manifest.params {
        let key = spec.key.trim();
        if key.is_empty() {
            return Err(PluginError::InvalidManifest("参数 key 不能为空".to_owned()));
        }
        let mut chars = key.chars();
        let head_ok = chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
        let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !(head_ok && rest_ok) {
            return Err(PluginError::InvalidManifest(format!(
                "参数 key `{key}` 只能包含字母、数字与下划线，且不能以数字开头"
            )));
        }
        if !seen.insert(key.to_owned()) {
            return Err(PluginError::InvalidManifest(format!(
                "参数 key `{key}` 重复"
            )));
        }
    }
    Ok(())
}

impl ActionPlugin for ExternalPlugin {
    fn id(&self) -> &str {
        &self.manifest.id
    }

    fn name(&self) -> &str {
        &self.manifest.name
    }

    fn description(&self) -> &str {
        &self.manifest.description
    }

    fn params(&self) -> Vec<ParamSpec> {
        self.manifest.params.clone()
    }

    fn validate(&self, params: &Value) -> Result<(), PluginError> {
        validate_against(&self.manifest.params, params)
    }

    fn execute(&self, params: &Value, _ctx: &ExecContext<'_>) -> Result<String, PluginError> {
        let mut cmd = Command::new(&self.manifest.command);
        cmd.args(&self.manifest.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn().map_err(|e| {
            PluginError::Execution(format!(
                "无法启动外部插件 `{}`（{}）：{e}",
                self.manifest.id, self.manifest.command
            ))
        })?;

        if let Some(mut stdin) = child.stdin.take() {
            let payload = serde_json::json!({
                "plugin": self.manifest.id,
                "params": params,
            });
            if let Err(e) = stdin.write_all(payload.to_string().as_bytes()) {
                // 插件可能不读取 stdin 就直接退出（EPIPE），不是致命错误。
                log::debug!("写入插件 stdin 失败（{}）：{e}", self.manifest.id);
            }
        }

        let output = child.wait_with_output().map_err(|e| {
            PluginError::Execution(format!("等待外部插件 `{}` 退出失败：{e}", self.manifest.id))
        })?;

        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let message = first_non_empty_line(&stdout)
                .unwrap_or_else(|| format!("{} 执行完成", self.manifest.name));
            Ok(message)
        } else {
            let code = output
                .status
                .code()
                .map_or_else(|| "未知".to_owned(), |c| c.to_string());
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = last_non_empty_line(&stderr)
                .unwrap_or_else(|| format!("{} 执行失败", self.manifest.name));
            Err(PluginError::Execution(format!(
                "外部插件 `{}` 退出码 {code}：{detail}",
                self.manifest.id
            )))
        }
    }

    fn origin(&self) -> PluginOrigin {
        PluginOrigin::External
    }
}

fn first_non_empty_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| truncate_chars(line, 160))
}

fn last_non_empty_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .map(|line| truncate_chars(line, 160))
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_owned()
    } else {
        let mut out: String = text.chars().take(max).collect();
        out.push('…');
        out
    }
}

/// 扫描插件目录，返回成功加载的插件及对应清单路径，外加所有失败/异常说明。
///
/// 目录不存在时返回空列表（不视为错误）。目录内的非 `.json` 文件会被忽略。
#[must_use]
pub fn load_plugins_dir(dir: &Path) -> PluginScanResult {
    let mut loaded: Vec<(Arc<dyn ActionPlugin>, PathBuf)> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (loaded, warnings),
        Err(e) => {
            warnings.push(format!("读取插件目录 {} 失败：{e}", dir.display()));
            return (loaded, warnings);
        }
    };

    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        })
        .collect();
    paths.sort();

    for path in paths {
        let file_name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        match ExternalPlugin::from_manifest_file(&path) {
            Ok(plugin) => loaded.push((Arc::new(plugin), path)),
            Err(e) => warnings.push(format!("插件清单 {file_name} 无效：{e}")),
        }
    }

    (loaded, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::PluginRegistry;
    use serde_json::json;
    use std::sync::atomic::AtomicBool;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "quicker-panel-plugin-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        dir
    }

    fn manifest_json(id: &str, command: &str, args: &[&str]) -> String {
        json!({
            "id": id,
            "name": "测试插件",
            "description": "用于测试",
            "command": command,
            "args": args,
            "params": [
                {"key": "title", "label": "标题", "kind": "text", "required": true},
                {"key": "count", "label": "次数", "kind": "number"}
            ]
        })
        .to_string()
    }

    #[test]
    fn manifest_loads_and_exposes_metadata() {
        let dir = temp_dir("load");
        let path = dir.join("demo.json");
        std::fs::write(
            &path,
            manifest_json("demo", "C:/tools/demo.exe", &["--json"]),
        )
        .expect("写入清单");
        let plugin = ExternalPlugin::from_manifest_file(&path).expect("加载清单");
        assert_eq!(plugin.id(), "demo");
        assert_eq!(plugin.name(), "测试插件");
        assert_eq!(plugin.params().len(), 2);
        assert_eq!(plugin.origin(), PluginOrigin::External);
        assert_eq!(plugin.manifest_path(), path.as_path());
        assert!(plugin
            .validate(&json!({"title": "你好", "count": "3"}))
            .is_ok());
        assert!(plugin.validate(&json!({"count": 3})).is_err());
    }

    #[test]
    fn invalid_manifests_report_specific_reason() {
        let path = Path::new("x.json");
        let base: PluginManifest =
            serde_json::from_str(&manifest_json("demo", "a.exe", &[])).expect("基准清单合法");

        let mut bad_id = base.clone();
        bad_id.id = "Bad ID!".to_owned();
        assert!(validate_manifest(&bad_id).is_err());

        let mut empty_name = base.clone();
        empty_name.name = "  ".to_owned();
        assert!(validate_manifest(&empty_name).is_err());

        let mut empty_cmd = base.clone();
        empty_cmd.command = String::new();
        assert!(validate_manifest(&empty_cmd).is_err());

        let mut dup_param = base.clone();
        dup_param.params.push(dup_param.params[0].clone());
        assert!(validate_manifest(&dup_param).is_err());

        let mut bad_key = base;
        bad_key.params[0].key = "1bad-key".to_owned();
        assert!(validate_manifest(&bad_key).is_err());

        assert!(ExternalPlugin::from_json("{", path).is_err());
    }

    #[test]
    fn load_dir_skips_broken_and_non_json_files() {
        let dir = temp_dir("scan");
        std::fs::write(
            dir.join("good.json"),
            manifest_json("good", "C:/tools/good.exe", &[]),
        )
        .expect("写入");
        std::fs::write(dir.join("broken.json"), "{ not json").expect("写入");
        std::fs::write(dir.join("readme.txt"), "ignored").expect("写入");

        let (plugins, warnings) = load_plugins_dir(&dir);
        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0].0.id(), "good");
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("broken.json"));
    }

    #[test]
    fn load_missing_dir_is_silent() {
        let dir = temp_dir("missing").join("nope");
        let (plugins, warnings) = load_plugins_dir(&dir);
        assert!(plugins.is_empty());
        assert!(warnings.is_empty());
    }

    #[test]
    fn registry_load_merges_external_and_flags_builtin_collision() {
        let dir = temp_dir("registry");
        std::fs::write(
            dir.join("a.json"),
            manifest_json("echo-test", "C:/tools/echo.exe", &[]),
        )
        .expect("写入");
        std::fs::write(
            dir.join("b.json"),
            manifest_json("launch", "C:/tools/x.exe", &[]),
        )
        .expect("写入");

        let registry = PluginRegistry::load(&dir);
        assert!(registry.contains("echo-test"));
        assert!(registry.contains("launch"));
        assert!(registry.manifest_path("echo-test").is_some());
        assert!(
            registry.warnings().iter().any(|w| w.contains("重复")),
            "{:?}",
            registry.warnings()
        );
    }

    #[test]
    fn external_plugin_runs_process_and_reports_output() {
        let dir = temp_dir("exec");
        let (command, args, fail_args): (&str, Vec<&str>, Vec<&str>) = if cfg!(windows) {
            (
                "C:\\Windows\\System32\\cmd.exe",
                vec!["/C", "echo plugin-ok"],
                vec!["/C", "exit 5"],
            )
        } else {
            (
                "/bin/sh",
                vec!["-c", "echo plugin-ok"],
                vec!["-c", "exit 5"],
            )
        };
        if !Path::new(command).is_file() {
            return;
        }

        let ok_path = dir.join("ok.json");
        std::fs::write(&ok_path, manifest_json("echo-test", command, &args)).expect("写入");
        let plugin = ExternalPlugin::from_manifest_file(&ok_path).expect("加载");
        let cancel = AtomicBool::new(false);
        let ctx = ExecContext::new(&cancel);
        let msg = plugin
            .execute(&json!({"title": "x"}), &ctx)
            .expect("应执行成功");
        assert_eq!(msg, "plugin-ok");

        let fail_args_ref: Vec<&str> = fail_args.clone();
        let fail_path = dir.join("fail.json");
        std::fs::write(
            &fail_path,
            manifest_json("fail-test", command, &fail_args_ref),
        )
        .expect("写入");
        let plugin = ExternalPlugin::from_manifest_file(&fail_path).expect("加载");
        let err = plugin
            .execute(&json!({"title": "x"}), &ctx)
            .expect_err("退出码非 0 应报错");
        assert!(err.to_string().contains("退出码 5"), "{err}");

        // 命令不存在时给出可读错误
        let ghost_path = dir.join("ghost.json");
        std::fs::write(
            &ghost_path,
            manifest_json("ghost", "Z:/definitely/missing.exe", &[]),
        )
        .expect("写入");
        let ghost = ExternalPlugin::from_manifest_file(&ghost_path).expect("加载");
        let err = ghost
            .execute(&json!({"title": "x"}), &ctx)
            .expect_err("启动失败应报错");
        assert!(err.to_string().contains("无法启动外部插件"), "{err}");
    }
}
