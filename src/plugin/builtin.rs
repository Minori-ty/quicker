//! 内置动作插件：启动程序、打开路径/网址、执行命令、等待、HTTP 请求。
//!
//! 每个插件都是零大小（或仅含静态描述）的普通结构体，编译进主程序，
//! 不需要运行时动态库；需要扩展时优先写外部清单插件（见 [`super::external`]）。

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::{
    param_bool, param_str, param_u64, ActionPlugin, ExecContext, ParamKind, ParamSpec, PluginOrigin,
};
use crate::error::PluginError;

/// 返回全部内置插件。
#[must_use]
pub fn builtin_plugins() -> Vec<Arc<dyn ActionPlugin>> {
    vec![
        Arc::new(LaunchPlugin),
        Arc::new(OpenPlugin),
        Arc::new(ShellPlugin),
        Arc::new(WaitPlugin),
        Arc::new(HttpPlugin),
    ]
}

/// 把命令行参数文本按空白切分，双引号内的空白保留（引号本身被去掉）。
///
/// # Examples
///
/// ```
/// use quicker_panel::plugin::builtin::split_command_line;
/// assert_eq!(
///     split_command_line("--flag \"hello world\"  plain"),
///     vec!["--flag", "hello world", "plain"]
/// );
/// ```
#[must_use]
pub fn split_command_line(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut has_token = false;
    for ch in input.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                has_token = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if has_token {
                    args.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            c => {
                current.push(c);
                has_token = true;
            }
        }
    }
    if has_token {
        args.push(current);
    }
    args
}

/// 判断目标是否应作为 URL 打开，并补全 `www.` 前缀的协议。
fn normalize_url(target: &str) -> Option<String> {
    let lower = target.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("ftp://")
        || lower.starts_with("mailto:")
        || lower.starts_with("ms-")
    {
        return Some(target.to_owned());
    }
    if lower.starts_with("www.") {
        return Some(format!("https://{target}"));
    }
    None
}

fn first_non_empty_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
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

/// 构造系统命令解释器调用。
fn shell_command(command: &str) -> Command {
    #[cfg(windows)]
    {
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", command]);
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", command]);
        cmd
    }
}

// 说明：交给系统外壳打开路径 / 快捷方式统一用 `open::that_detached` 而不是 `open::that`——
// 后者在 Windows 下会用 `cmd /C start` 且不设置 CREATE_NO_WINDOW，从 GUI 进程启动会闪一下黑色终端窗口；
// `that_detached` 会隐藏启动器窗口并立即返回，不阻塞执行线程。

// ---------------------------------------------------------------------------
// launch
// ---------------------------------------------------------------------------

/// Windows 下可直接用 `CreateProcess` 启动的可执行扩展名；其余（`.lnk` 快捷方式、`.msc` 等）
/// 必须交给系统外壳（`ShellExecute`）解析，不能用 `Command::new` 直接执行。
#[cfg(windows)]
fn is_direct_executable(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    matches!(ext.as_deref(), Some("exe" | "bat" | "cmd" | "com"))
}

#[cfg(not(windows))]
fn is_direct_executable(_path: &Path) -> bool {
    true
}

/// 启动程序：`path` 必填，`args` 与 `working_dir` 可选；不等待进程退出。
pub struct LaunchPlugin;

impl ActionPlugin for LaunchPlugin {
    fn id(&self) -> &str {
        "launch"
    }

    fn name(&self) -> &str {
        "启动程序"
    }

    fn description(&self) -> &str {
        "启动指定的可执行程序（.exe / .bat / .cmd），启动后立即返回"
    }

    fn params(&self) -> Vec<ParamSpec> {
        vec![
            ParamSpec::new("path", "程序路径", ParamKind::Path)
                .required()
                .placeholder("C:\\Windows\\System32\\notepad.exe")
                .help("可执行文件的完整路径"),
            ParamSpec::new("args", "启动参数", ParamKind::Text)
                .placeholder("--flag \"带 空格 的值\"")
                .help("传给程序的具体参数为空则不带参数；含空格的参数请用双引号包裹"),
            ParamSpec::new("working_dir", "工作目录", ParamKind::Path)
                .placeholder("D:\\work\\project")
                .help("程序启动时的当前目录，留空则使用程序所在目录"),
        ]
    }

    fn execute(&self, params: &Value, _ctx: &ExecContext<'_>) -> Result<String, PluginError> {
        let path = param_str(params, "path");
        let program = Path::new(&path);
        if !program.is_file() {
            return Err(PluginError::Execution(format!("找不到可执行文件：{path}")));
        }
        let file_name = program
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&path);
        let args = split_command_line(&param_str(params, "args"));
        let work_dir = param_str(params, "working_dir");

        // 快捷方式 / 管理控制台等交给系统外壳打开（等价于在资源管理器里双击，自动解析 .lnk、触发 UAC）。
        if !is_direct_executable(program) {
            if !args.is_empty() || !work_dir.is_empty() {
                return Err(PluginError::Execution(format!(
                    "「{file_name}」需要通过系统外壳打开，不支持直接附加启动参数或工作目录；请改为指向 .exe"
                )));
            }
            open::that_detached(program)
                .map_err(|e| PluginError::Execution(format!("启动失败（{path}）：{e}")))?;
            log::info!("已通过系统外壳启动 {path}");
            return Ok(format!("已启动 {file_name}"));
        }

        let mut cmd = Command::new(program);
        cmd.args(&args);
        if !work_dir.is_empty() {
            let dir = Path::new(&work_dir);
            if !dir.is_dir() {
                return Err(PluginError::Execution(format!(
                    "工作目录不存在：{work_dir}"
                )));
            }
            cmd.current_dir(dir);
        } else if let Some(parent) = program.parent().filter(|p| !p.as_os_str().is_empty()) {
            // 默认工作目录设为程序所在目录，与双击启动一致：
            // 有些程序（例如 QQ 等大型客户端）会按相对路径寻找自身资源，继承本进程的当前目录可能启动失败。
            cmd.current_dir(parent);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        match cmd.spawn() {
            Ok(child) => {
                log::info!("已启动进程 pid={} path={path}", child.id());
                Ok(format!("已启动 {file_name}"))
            }
            Err(e) => {
                // ERROR_ELEVATION_REQUIRED = 740：程序清单要求管理员权限，直接 CreateProcess 会被拒绝；
                // 退回系统外壳（ShellExecute）弹出 UAC 提权启动。
                let needs_elevation = e.raw_os_error() == Some(740);
                if needs_elevation && args.is_empty() && work_dir.is_empty() {
                    open::that_detached(program).map_err(|shell_err| {
                        PluginError::Execution(format!("启动失败（{path}）：{shell_err}"))
                    })?;
                    log::info!("已通过系统外壳提权启动 {path}");
                    return Ok(format!("已启动 {file_name}"));
                }
                Err(PluginError::Execution(format!("启动失败（{path}）：{e}")))
            }
        }
    }

    fn origin(&self) -> PluginOrigin {
        PluginOrigin::Builtin
    }
}

// ---------------------------------------------------------------------------
// open
// ---------------------------------------------------------------------------

/// 打开路径或网址：交给系统默认程序处理。
pub struct OpenPlugin;

impl ActionPlugin for OpenPlugin {
    fn id(&self) -> &str {
        "open"
    }

    fn name(&self) -> &str {
        "打开路径 / 网址"
    }

    fn description(&self) -> &str {
        "用系统默认程序打开文件、文件夹或网址（http/https 走默认浏览器）"
    }

    fn params(&self) -> Vec<ParamSpec> {
        vec![ParamSpec::new("target", "路径或网址", ParamKind::Text)
            .required()
            .placeholder("https://example.com 或 D:\\文档\\报告.pdf")
            .help("网址（http/https/www. 开头）交给默认浏览器；其余按文件或文件夹路径处理")]
    }

    fn execute(&self, params: &Value, _ctx: &ExecContext<'_>) -> Result<String, PluginError> {
        let target = param_str(params, "target");
        if let Some(url) = normalize_url(&target) {
            open::that_detached(&url)
                .map_err(|e| PluginError::Execution(format!("打开网址失败（{url}）：{e}")))?;
            return Ok(format!("已打开 {url}"));
        }
        let path = Path::new(&target);
        if !path.exists() {
            return Err(PluginError::Execution(format!("路径不存在：{target}")));
        }
        open::that_detached(path)
            .map_err(|e| PluginError::Execution(format!("打开路径失败（{target}）：{e}")))?;
        Ok(format!("已打开 {target}"))
    }

    fn origin(&self) -> PluginOrigin {
        PluginOrigin::Builtin
    }
}

// ---------------------------------------------------------------------------
// shell
// ---------------------------------------------------------------------------

/// 执行命令：通过系统命令解释器运行一条命令。
pub struct ShellPlugin;

impl ActionPlugin for ShellPlugin {
    fn id(&self) -> &str {
        "shell"
    }

    fn name(&self) -> &str {
        "执行命令"
    }

    fn description(&self) -> &str {
        "通过系统命令解释器执行一条命令（Windows 为 cmd /C，隐藏控制台窗口）"
    }

    fn params(&self) -> Vec<ParamSpec> {
        vec![
            ParamSpec::new("command", "命令", ParamKind::Text)
                .required()
                .placeholder("ipconfig")
                .help("完整命令文本，整体交给命令解释器执行；启动图形程序可用 start \"\" 程序名"),
            ParamSpec::new("cwd", "工作目录", ParamKind::Path)
                .placeholder("D:\\work")
                .help("命令执行时的工作目录，留空沿用当前目录"),
            ParamSpec::new("detach", "后台执行", ParamKind::Bool)
                .help("勾选后不等待命令结束、不读取输出，适合启动常驻程序"),
        ]
    }

    fn execute(&self, params: &Value, _ctx: &ExecContext<'_>) -> Result<String, PluginError> {
        let command = param_str(params, "command");
        let detach = param_bool(params, "detach").unwrap_or(false);
        let work_dir = param_str(params, "cwd");

        let mut cmd = shell_command(&command);
        if !work_dir.is_empty() {
            let dir = Path::new(&work_dir);
            if !dir.is_dir() {
                return Err(PluginError::Execution(format!(
                    "工作目录不存在：{work_dir}"
                )));
            }
            cmd.current_dir(dir);
        }
        cmd.stdin(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        if detach {
            let child = cmd
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| PluginError::Execution(format!("启动命令失败：{e}")))?;
            log::info!("后台命令 pid={} cmd={command}", child.id());
            return Ok("已在后台执行命令".to_owned());
        }

        let output = cmd
            .output()
            .map_err(|e| PluginError::Execution(format!("执行命令失败：{e}")))?;
        if output.status.success() {
            Ok("命令执行完成".to_owned())
        } else {
            let code = output
                .status
                .code()
                .map_or_else(|| "未知".to_owned(), |c| c.to_string());
            let stderr = String::from_utf8_lossy(&output.stderr);
            match first_non_empty_line(&stderr) {
                Some(line) => Err(PluginError::Execution(format!("命令退出码 {code}：{line}"))),
                None => Err(PluginError::Execution(format!("命令退出码 {code}"))),
            }
        }
    }

    fn origin(&self) -> PluginOrigin {
        PluginOrigin::Builtin
    }
}

// ---------------------------------------------------------------------------
// wait
// ---------------------------------------------------------------------------

/// 等待：暂停若干毫秒（可被取消打断）。
pub struct WaitPlugin;

/// 等待时长的上限（毫秒）。
pub const MAX_WAIT_MS: u64 = 60_000;

impl ActionPlugin for WaitPlugin {
    fn id(&self) -> &str {
        "wait"
    }

    fn name(&self) -> &str {
        "等待"
    }

    fn description(&self) -> &str {
        "暂停指定毫秒后继续执行后续步骤，常用于等待程序启动或页面加载"
    }

    fn params(&self) -> Vec<ParamSpec> {
        vec![ParamSpec::new("ms", "等待毫秒", ParamKind::Number)
            .required()
            .placeholder("800")
            .help("等待时长（毫秒），最大 60000")]
    }

    fn validate(&self, params: &Value) -> Result<(), PluginError> {
        super::validate_against(&self.params(), params)?;
        let ms = param_u64(params, "ms").unwrap_or(0);
        if ms > MAX_WAIT_MS {
            return Err(PluginError::InvalidParams(format!(
                "等待时长 {ms} ms 超过上限 {MAX_WAIT_MS} ms"
            )));
        }
        Ok(())
    }

    fn execute(&self, params: &Value, ctx: &ExecContext<'_>) -> Result<String, PluginError> {
        let ms = param_u64(params, "ms").ok_or_else(|| {
            PluginError::InvalidParams("缺少必填参数「等待毫秒」（ms）".to_owned())
        })?;
        if ms > MAX_WAIT_MS {
            return Err(PluginError::InvalidParams(format!(
                "等待时长 {ms} ms 超过上限 {MAX_WAIT_MS} ms"
            )));
        }
        if ctx.sleep_interruptible(ms) {
            Ok(format!("等待 {ms} ms"))
        } else {
            Err(PluginError::Execution("已取消".to_owned()))
        }
    }

    fn origin(&self) -> PluginOrigin {
        PluginOrigin::Builtin
    }
}

// ---------------------------------------------------------------------------
// http
// ---------------------------------------------------------------------------

/// HTTP 请求：触发 Webhook 或简单接口调用。
pub struct HttpPlugin;

impl ActionPlugin for HttpPlugin {
    fn id(&self) -> &str {
        "http"
    }

    fn name(&self) -> &str {
        "HTTP 请求"
    }

    fn description(&self) -> &str {
        "发送 HTTP 请求（GET / POST / PUT / DELETE），可用于触发 Webhook 或接口"
    }

    fn params(&self) -> Vec<ParamSpec> {
        vec![
            ParamSpec::new("url", "请求地址", ParamKind::Url)
                .required()
                .placeholder("https://example.com/hook"),
            ParamSpec::new("method", "请求方法", ParamKind::Text)
                .placeholder("GET")
                .help("GET / POST / PUT / DELETE，留空默认 GET"),
            ParamSpec::new("body", "请求体", ParamKind::Text)
                .placeholder("{\"key\": \"value\"}")
                .help("合法 JSON 时按 application/json 发送，否则按纯文本发送；GET 忽略此项"),
        ]
    }

    fn validate(&self, params: &Value) -> Result<(), PluginError> {
        super::validate_against(&self.params(), params)?;
        let url = param_str(params, "url");
        let lower = url.to_ascii_lowercase();
        if !(lower.starts_with("http://") || lower.starts_with("https://")) {
            return Err(PluginError::InvalidParams(
                "请求地址需以 http:// 或 https:// 开头".to_owned(),
            ));
        }
        let method = param_str(params, "method").to_ascii_uppercase();
        let method = if method.is_empty() {
            "GET".to_owned()
        } else {
            method
        };
        if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "DELETE") {
            return Err(PluginError::InvalidParams(format!(
                "不支持的请求方法 `{method}`，仅支持 GET / POST / PUT / DELETE"
            )));
        }
        Ok(())
    }

    fn execute(&self, params: &Value, _ctx: &ExecContext<'_>) -> Result<String, PluginError> {
        self.validate(params)?;
        let url = param_str(params, "url");
        let method = param_str(params, "method").to_ascii_uppercase();
        let method = if method.is_empty() {
            "GET".to_owned()
        } else {
            method
        };
        let body = param_str(params, "body");

        let agent = crate::net::build_agent(Duration::from_secs(20), false);

        let response = match method.as_str() {
            "GET" => agent.get(&url).call(),
            "DELETE" => agent.delete(&url).call(),
            "POST" | "PUT" => {
                let builder = if method == "POST" {
                    agent.post(&url)
                } else {
                    agent.put(&url)
                };
                if body.is_empty() {
                    builder.send("")
                } else if let Ok(json_body) = serde_json::from_str::<Value>(&body) {
                    builder.send_json(json_body)
                } else {
                    builder.send(body.as_str())
                }
            }
            other => {
                return Err(PluginError::InvalidParams(format!(
                    "不支持的请求方法 `{other}`"
                )));
            }
        };

        let response = response.map_err(|e| match e {
            ureq::Error::Timeout(_) => PluginError::Execution("HTTP 请求超时（20 秒）".to_owned()),
            other => PluginError::Execution(format!("HTTP 请求失败：{other}")),
        })?;
        let status = response.status().as_u16();
        let text = response
            .into_body()
            .read_to_string()
            .map_err(|e| PluginError::Execution(format!("读取响应失败：{e}")))?;
        if (200..300).contains(&status) {
            Ok(format!("HTTP {status}"))
        } else {
            let snippet = first_non_empty_line(&text).unwrap_or_default();
            if snippet.is_empty() {
                Err(PluginError::Execution(format!("HTTP {status}")))
            } else {
                Err(PluginError::Execution(format!("HTTP {status}：{snippet}")))
            }
        }
    }

    fn origin(&self) -> PluginOrigin {
        PluginOrigin::Builtin
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::PluginRegistry;
    use serde_json::json;
    use std::sync::atomic::AtomicBool;

    fn ctx_with(cancel: &AtomicBool) -> ExecContext<'_> {
        ExecContext::new(cancel)
    }

    #[test]
    fn split_command_line_handles_quotes_and_spaces() {
        assert_eq!(split_command_line(""), Vec::<String>::new());
        assert_eq!(split_command_line("   "), Vec::<String>::new());
        assert_eq!(
            split_command_line("a  b\tc"),
            vec!["a".to_owned(), "b".to_owned(), "c".to_owned()]
        );
        assert_eq!(
            split_command_line("\"a b\" c \"\" d"),
            vec![
                "a b".to_owned(),
                "c".to_owned(),
                String::new(),
                "d".to_owned()
            ]
        );
    }

    #[test]
    fn builtin_registry_contains_all_five_plugins() {
        let registry = PluginRegistry::with_builtins();
        for id in ["launch", "open", "shell", "wait", "http"] {
            let plugin = registry.get(id).unwrap_or_else(|| panic!("缺少插件 {id}"));
            assert!(!plugin.name().is_empty());
            assert!(!plugin.description().is_empty());
            assert!(registry.manifest_path(id).is_none());
            assert_eq!(plugin.origin(), PluginOrigin::Builtin);
        }
        assert!(registry.warnings().is_empty());
    }

    #[test]
    fn launch_reports_missing_program_and_missing_workdir() {
        let cancel = AtomicBool::new(false);
        let ctx = ctx_with(&cancel);
        let plugin = LaunchPlugin;
        let err = plugin
            .execute(&json!({"path": "Z:\\definitely\\missing.exe"}), &ctx)
            .expect_err("不存在应报错");
        assert!(err.to_string().contains("找不到可执行文件"), "{err}");

        let self_exe = std::env::current_exe().expect("当前 exe");
        let err = plugin
            .execute(
                &json!({"path": self_exe.to_string_lossy(), "working_dir": "Z:\\missing-dir"}),
                &ctx,
            )
            .expect_err("工作目录不存在应报错");
        assert!(err.to_string().contains("工作目录不存在"), "{err}");
    }

    #[test]
    fn launch_classifies_direct_executables_and_shell_targets() {
        if !cfg!(windows) {
            return;
        }
        assert!(is_direct_executable(Path::new(r"C:\Apps\QQ.exe")));
        assert!(is_direct_executable(Path::new(r"C:\Apps\run.BAT")));
        assert!(is_direct_executable(Path::new(r"C:\Apps\tool.cmd")));
        assert!(!is_direct_executable(Path::new(
            r"C:\Users\me\Desktop\QQ.lnk"
        )));
        assert!(!is_direct_executable(Path::new(
            r"C:\Windows\System32\devmgmt.msc"
        )));
    }

    #[test]
    fn launch_spawns_real_process() {
        // 用系统自带的 cmd 跑一个立即退出的命令，验证 spawn 成功且不阻塞。
        let cancel = AtomicBool::new(false);
        let ctx = ctx_with(&cancel);
        let cmd = if cfg!(windows) {
            "C:\\Windows\\System32\\cmd.exe"
        } else {
            "/bin/sh"
        };
        if !Path::new(cmd).is_file() {
            return;
        }
        let args = if cfg!(windows) {
            "/C exit 0".to_owned()
        } else {
            "-c true".to_owned()
        };
        let msg = LaunchPlugin
            .execute(&json!({"path": cmd, "args": args}), &ctx)
            .expect("应能启动");
        assert!(msg.starts_with("已启动"), "{msg}");
    }

    #[test]
    fn open_rejects_missing_path_but_accepts_url_shape() {
        let cancel = AtomicBool::new(false);
        let ctx = ctx_with(&cancel);
        let plugin = OpenPlugin;
        assert!(plugin
            .validate(&json!({"target": "https://example.com"}))
            .is_ok());
        assert!(plugin.validate(&json!({})).is_err());
        let err = plugin
            .execute(&json!({"target": "Z:\\no\\such\\file.txt"}), &ctx)
            .expect_err("路径不存在应报错");
        assert!(err.to_string().contains("路径不存在"), "{err}");
    }

    #[test]
    fn normalize_url_detects_schemes() {
        assert_eq!(
            normalize_url("https://a.com/x"),
            Some("https://a.com/x".to_owned())
        );
        assert_eq!(
            normalize_url("WWW.example.com"),
            Some("https://WWW.example.com".to_owned())
        );
        assert_eq!(
            normalize_url("mailto:a@b.c"),
            Some("mailto:a@b.c".to_owned())
        );
        assert_eq!(normalize_url("C:\\Windows"), None);
    }

    #[test]
    fn wait_validates_range_and_rejects_cancel() {
        let cancel = AtomicBool::new(false);
        let ctx = ctx_with(&cancel);
        let plugin = WaitPlugin;
        assert!(plugin.validate(&json!({"ms": 10})).is_ok());
        assert!(plugin.validate(&json!({"ms": MAX_WAIT_MS + 1})).is_err());
        assert!(plugin.validate(&json!({"ms": -5})).is_err());
        assert!(plugin.execute(&json!({"ms": 0}), &ctx).is_ok());

        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(plugin.execute(&json!({"ms": 5}), &ctx).is_err());
    }

    #[test]
    fn shell_reports_exit_code_and_missing_dir() {
        let cancel = AtomicBool::new(false);
        let ctx = ctx_with(&cancel);
        let plugin = ShellPlugin;
        assert!(plugin.validate(&json!({})).is_err());

        let err = plugin
            .execute(
                &json!({"command": "echo hi", "cwd": "Z:\\no-such-dir"}),
                &ctx,
            )
            .expect_err("工作目录不存在");
        assert!(err.to_string().contains("工作目录不存在"), "{err}");

        let err = plugin
            .execute(&json!({"command": "exit 3"}), &ctx)
            .expect_err("非零退出码应报错");
        assert!(err.to_string().contains("退出码 3"), "{err}");

        let ok_cmd = if cfg!(windows) { "exit 0" } else { "true" };
        assert!(plugin.execute(&json!({"command": ok_cmd}), &ctx).is_ok());
    }

    #[test]
    fn http_validates_url_and_method() {
        let plugin = HttpPlugin;
        assert!(plugin
            .validate(&json!({"url": "https://example.com"}))
            .is_ok());
        assert!(plugin
            .validate(&json!({"url": "https://example.com", "method": "post"}))
            .is_ok());
        assert!(plugin
            .validate(&json!({"url": "ftp://example.com"}))
            .is_err());
        assert!(plugin
            .validate(&json!({"url": "https://example.com", "method": "TRACE"}))
            .is_err());
        assert!(plugin.validate(&json!({})).is_err());
    }
}
