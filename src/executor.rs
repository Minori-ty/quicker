//! 动作执行引擎：按顺序执行步骤，处理延迟、失败继续与协作式取消。
//!
//! 执行是纯同步、无 UI 依赖的，便于在后台线程运行，也便于单元测试。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use serde_json::Value;

use crate::error::PluginError;
use crate::model::Action;
use crate::plugin::{ExecContext, PluginRegistry};

/// 把步骤参数里字符串中的 `{{prev}}`（上一步输出）与 `{{stepN}}`（第 N 步输出，1 起始）
/// 替换为对应步骤成功时的输出文本；引用的步骤失败 / 未执行 / 未知占位符分别替换为空串 / 原样保留。
///
/// # Examples
///
/// ```
/// use quicker_panel::executor::resolve_templates;
/// use serde_json::json;
///
/// let outputs = vec![Some("https://envs.sh/abc.png".to_owned())];
/// let resolved = resolve_templates(
///     &json!({
///         "target": "https://lens.google.com/uploadbyurl?url={{prev|urlencode}}&hl=zh-CN",
///         "raw": "{{step1}}",
///         "n": 3
///     }),
///     &outputs,
/// );
/// assert_eq!(
///     resolved["target"],
///     "https://lens.google.com/uploadbyurl?url=https%3A%2F%2Fenvs.sh%2Fabc.png&hl=zh-CN"
/// );
/// assert_eq!(resolved["raw"], "https://envs.sh/abc.png");
/// assert_eq!(resolved["n"], 3);
/// ```
#[must_use]
pub fn resolve_templates(value: &Value, outputs: &[Option<String>]) -> Value {
    match value {
        Value::String(text) => Value::String(substitute_string(text, outputs)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|v| resolve_templates(v, outputs))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), resolve_templates(v, outputs)))
                .collect(),
        ),
        other => other.clone(),
    }
}

enum TemplateRef {
    Prev,
    Step(usize),
}

fn substitute_string(text: &str, outputs: &[Option<String>]) -> String {
    if !text.contains("{{") {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end_rel) = after.find("}}") else {
            out.push_str(rest);
            return out;
        };
        let placeholder_end = start + 2 + end_rel + 2;
        let raw_key = after[..end_rel].trim();
        // 支持 `{{prev}}` / `{{stepN}}`，以及加 `|urlencode`（或 `|url`）对值做 URL 查询参数编码
        let (name, filter_known, url_encode) = match raw_key.split_once('|') {
            Some((k, f)) => {
                let f = f.trim();
                let ok = f.eq_ignore_ascii_case("urlencode") || f.eq_ignore_ascii_case("url");
                (k.trim(), ok, ok)
            }
            None => (raw_key, true, false),
        };
        let target = if !filter_known {
            None
        } else if name.eq_ignore_ascii_case("prev") {
            Some(TemplateRef::Prev)
        } else {
            name.strip_prefix("step")
                .or_else(|| name.strip_prefix("STEP"))
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|n| *n >= 1)
                .map(TemplateRef::Step)
        };
        match target {
            Some(target) => {
                out.push_str(&rest[..start]);
                let value = match target {
                    TemplateRef::Prev => outputs.last().and_then(|o| o.as_deref()),
                    TemplateRef::Step(n) => outputs.get(n - 1).and_then(|o| o.as_deref()),
                };
                if let Some(v) = value {
                    if url_encode {
                        out.push_str(&percent_encode(v));
                    } else {
                        out.push_str(v);
                    }
                }
            }
            // 未知占位符 / 过滤器：原样保留
            None => out.push_str(&rest[..placeholder_end]),
        }
        rest = &rest[placeholder_end..];
    }
    out.push_str(rest);
    out
}

/// 对模板值做 URL 查询参数编码（保留 RFC 3986 非保留字符，其余按 UTF-8 字节转 `%XX`）。
fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push_str(&format!("{byte:02X}"));
        }
    }
    out
}

/// 单个步骤的执行结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepStatus {
    /// 成功，附带插件返回的短消息。
    Ok(String),
    /// 失败，附带错误说明。
    Failed(String),
    /// 用户在步骤执行过程中主动取消（[`PluginError::Cancelled`]）。
    Cancelled,
    /// 因取消或前面出现中止性失败而未执行。
    Skipped,
}

/// 取消时的统一错误说明（见 [`RunReport::is_cancelled`]）。
const CANCELLED_ERROR: &str = "已取消";

/// 步骤失败的内部归类：区分普通失败与主动取消。
enum StepFailure {
    Failed(String),
    Cancelled,
}

/// 单个步骤的执行报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepReport {
    /// 步骤序号（从 0 开始）。
    pub index: usize,
    /// 插件 id。
    pub plugin: String,
    /// 插件中文名；插件不存在时为空串。
    pub plugin_name: String,
    /// 执行前延迟（毫秒）。
    pub delay_ms: u64,
    /// 结果。
    pub status: StepStatus,
}

/// 一次动作运行的完整报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunReport {
    /// 动作名称。
    pub action_name: String,
    /// 是否所有步骤都成功。
    pub ok: bool,
    /// 每一步的报告，长度与动作步骤数一致。
    pub steps: Vec<StepReport>,
    /// 总耗时（毫秒）。
    pub duration_ms: u64,
    /// 导致中止的错误说明（如「第 2 步失败：…」或「已取消」）。
    pub error: Option<String>,
}

impl RunReport {
    /// 生成一行面向用户的中文摘要（用于 toast / 日志）。
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::atomic::AtomicBool;
    /// use quicker_panel::executor::run_action;
    /// use quicker_panel::model::{Action, IconId, Accent, Step};
    /// use quicker_panel::plugin::PluginRegistry;
    /// use serde_json::json;
    ///
    /// let registry = PluginRegistry::with_builtins();
    /// let action = Action::new(&[], "等待一下", IconId::Clock, Accent::Sky, vec![
    ///     Step::new("wait", json!({"ms": 0})),
    /// ]);
    /// let cancel = AtomicBool::new(false);
    /// let report = run_action(&action, &registry, &cancel);
    /// assert!(report.ok);
    /// assert_eq!(report.summary(), "「等待一下」执行完成");
    /// ```
    #[must_use]
    pub fn summary(&self) -> String {
        if self.ok {
            return format!("「{}」执行完成", self.action_name);
        }
        if let Some(err) = &self.error {
            return format!("「{}」{err}", self.action_name);
        }
        // 没有中止性错误，但存在 continue_on_error 的失败步骤。
        if let Some((idx, msg)) = self.steps.iter().find_map(|s| match &s.status {
            StepStatus::Failed(msg) => Some((s.index, msg.clone())),
            _ => None,
        }) {
            return format!("「{}」第 {} 步失败：{msg}", self.action_name, idx + 1);
        }
        format!("「{}」执行未完成", self.action_name)
    }

    /// 本次执行是否因取消而中止（取消标志置位，或某步骤返回 [`PluginError::Cancelled`]）。
    ///
    /// 取消与失败不同：界面层可以据此不弹错误提示、不把面板重新带回前台。
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::atomic::AtomicBool;
    /// use quicker_panel::executor::run_action;
    /// use quicker_panel::model::{Accent, Action, IconId};
    /// use quicker_panel::plugin::PluginRegistry;
    ///
    /// let action = Action::new(&[], "空动作", IconId::Bolt, Accent::Sky, vec![]);
    /// let registry = PluginRegistry::with_builtins();
    /// let report = run_action(&action, &registry, &AtomicBool::new(false));
    /// assert!(!report.is_cancelled());
    /// ```
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        !self.ok && self.error.as_deref() == Some(CANCELLED_ERROR)
    }
}

/// 执行一个动作的全部步骤。
///
/// 行为约定：
/// - 每步开始前先等待 `step.delay_ms`（可被取消打断）；
/// - 步骤参数中的 `{{prev}}` / `{{stepN}}` 会替换成先前步骤成功时的输出文本；
/// - 步骤失败且 `continue_on_error == false` 时立即中止，后续步骤标记为 [`StepStatus::Skipped`]；
/// - 插件返回 [`PluginError::Cancelled`] 时该步骤标记为 [`StepStatus::Cancelled`]、后续步骤标记为 `Skipped`，
///   `error` 为 `Some("已取消")`（此时 [`RunReport::is_cancelled`] 为 `true`），不受 `continue_on_error` 影响；
/// - 取消标志置位后不再执行后续步骤，剩余步骤标记为 `Skipped`，`error` 为 `Some("已取消")`。
#[must_use]
pub fn run_action(action: &Action, registry: &PluginRegistry, cancel: &AtomicBool) -> RunReport {
    let started = Instant::now();
    let ctx = ExecContext::new(cancel);
    let mut reports: Vec<StepReport> = Vec::with_capacity(action.steps.len());
    let mut outputs: Vec<Option<String>> = Vec::with_capacity(action.steps.len());
    let mut error: Option<String> = None;
    let mut aborted = false;

    for (index, step) in action.steps.iter().enumerate() {
        let plugin = registry.get(&step.plugin);
        let plugin_name = plugin
            .as_ref()
            .map_or_else(String::new, |p| p.name().to_owned());

        if aborted || cancel.load(Ordering::Relaxed) {
            reports.push(skipped(index, &step.plugin, plugin_name, step.delay_ms));
            outputs.push(None);
            if !aborted {
                error.get_or_insert_with(|| CANCELLED_ERROR.to_owned());
            }
            continue;
        }

        if step.delay_ms > 0 && !ctx.sleep_interruptible(step.delay_ms) {
            reports.push(skipped(index, &step.plugin, plugin_name, step.delay_ms));
            outputs.push(None);
            error.get_or_insert_with(|| CANCELLED_ERROR.to_owned());
            continue;
        }

        let params = resolve_templates(&step.params, &outputs);
        let outcome = match &plugin {
            None => Err(StepFailure::Failed(format!(
                "插件 `{}` 不存在，可能对应的外部插件清单已被移除",
                step.plugin
            ))),
            Some(plugin) => match plugin.validate(&params) {
                Err(PluginError::Cancelled) => Err(StepFailure::Cancelled),
                Err(e) => Err(StepFailure::Failed(e.to_string())),
                Ok(()) => match plugin.execute(&params, &ctx) {
                    Ok(message) => Ok(message),
                    Err(PluginError::Cancelled) => Err(StepFailure::Cancelled),
                    Err(e) => Err(StepFailure::Failed(e.to_string())),
                },
            },
        };

        match outcome {
            Ok(message) => {
                outputs.push(Some(message.clone()));
                reports.push(StepReport {
                    index,
                    plugin: step.plugin.clone(),
                    plugin_name,
                    delay_ms: step.delay_ms,
                    status: StepStatus::Ok(message),
                });
            }
            Err(StepFailure::Cancelled) => {
                outputs.push(None);
                reports.push(StepReport {
                    index,
                    plugin: step.plugin.clone(),
                    plugin_name,
                    delay_ms: step.delay_ms,
                    status: StepStatus::Cancelled,
                });
                error.get_or_insert_with(|| CANCELLED_ERROR.to_owned());
                aborted = true;
            }
            Err(StepFailure::Failed(message)) => {
                outputs.push(None);
                let abort = !step.continue_on_error;
                let failure = format!("第 {} 步失败：{message}", index + 1);
                reports.push(StepReport {
                    index,
                    plugin: step.plugin.clone(),
                    plugin_name,
                    delay_ms: step.delay_ms,
                    status: StepStatus::Failed(message.clone()),
                });
                if abort {
                    error.get_or_insert(failure);
                    aborted = true;
                }
            }
        }
    }

    let ok = error.is_none()
        && reports
            .iter()
            .all(|r| matches!(r.status, StepStatus::Ok(_)));

    RunReport {
        action_name: action.name.clone(),
        ok,
        steps: reports,
        duration_ms: started.elapsed().as_millis().try_into().unwrap_or(u64::MAX),
        error,
    }
}

fn skipped(index: usize, plugin: &str, plugin_name: String, delay_ms: u64) -> StepReport {
    StepReport {
        index,
        plugin: plugin.to_owned(),
        plugin_name,
        delay_ms,
        status: StepStatus::Skipped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::PluginError;
    use crate::model::{Accent, IconId, Step};
    use crate::plugin::{ActionPlugin, ParamKind, ParamSpec};
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};

    struct Recorder {
        log: Arc<Mutex<Vec<String>>>,
    }

    impl ActionPlugin for Recorder {
        fn id(&self) -> &str {
            "rec"
        }
        fn name(&self) -> &str {
            "记录器"
        }
        fn description(&self) -> &str {
            "记录调用顺序"
        }
        fn params(&self) -> Vec<ParamSpec> {
            vec![ParamSpec::new("tag", "标签", ParamKind::Text).required()]
        }
        fn execute(&self, params: &Value, _ctx: &ExecContext<'_>) -> Result<String, PluginError> {
            let tag = params
                .get("tag")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if let Ok(mut log) = self.log.lock() {
                log.push(tag.clone());
            }
            Ok(format!("ok:{tag}"))
        }
    }

    struct Canceller;

    impl ActionPlugin for Canceller {
        fn id(&self) -> &str {
            "cancel"
        }
        fn name(&self) -> &str {
            "退出选择"
        }
        fn description(&self) -> &str {
            "总是返回已取消"
        }
        fn params(&self) -> Vec<ParamSpec> {
            Vec::new()
        }
        fn execute(&self, _params: &Value, _ctx: &ExecContext<'_>) -> Result<String, PluginError> {
            Err(PluginError::Cancelled)
        }
    }

    struct Bomb;

    impl ActionPlugin for Bomb {
        fn id(&self) -> &str {
            "bomb"
        }
        fn name(&self) -> &str {
            "炸弹"
        }
        fn description(&self) -> &str {
            "总是失败"
        }
        fn params(&self) -> Vec<ParamSpec> {
            Vec::new()
        }
        fn execute(&self, _params: &Value, _ctx: &ExecContext<'_>) -> Result<String, PluginError> {
            Err(PluginError::Execution("炸了".to_owned()))
        }
    }

    fn registry() -> (PluginRegistry, Arc<Mutex<Vec<String>>>) {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut registry = PluginRegistry::with_builtins();
        registry.register(Arc::new(Recorder { log: log.clone() }));
        registry.register(Arc::new(Bomb));
        (registry, log)
    }

    fn step(plugin: &str, params: Value) -> Step {
        Step::new(plugin, params)
    }

    #[test]
    fn runs_steps_in_order_and_reports_messages() {
        let (registry, log) = registry();
        let action = Action::new(
            &[],
            "顺序执行",
            IconId::Bolt,
            Accent::Green,
            vec![
                step("rec", json!({"tag": "one"})),
                step("rec", json!({"tag": "two"})),
            ],
        );
        let cancel = AtomicBool::new(false);
        let report = run_action(&action, &registry, &cancel);
        assert!(report.ok, "{report:?}");
        assert_eq!(report.steps.len(), 2);
        assert_eq!(*log.lock().expect("锁"), vec!["one", "two"]);
        assert_eq!(report.steps[0].status, StepStatus::Ok("ok:one".to_owned()));
        assert_eq!(report.steps[1].plugin_name, "记录器");
        assert_eq!(report.summary(), "「顺序执行」执行完成");
    }

    #[test]
    fn failure_aborts_and_skips_remaining_steps() {
        let (registry, log) = registry();
        let action = Action::new(
            &[],
            "中途失败",
            IconId::Bolt,
            Accent::Green,
            vec![
                step("rec", json!({"tag": "first"})),
                step("bomb", json!({})),
                step("rec", json!({"tag": "never"})),
            ],
        );
        let cancel = AtomicBool::new(false);
        let report = run_action(&action, &registry, &cancel);
        assert!(!report.ok);
        assert_eq!(
            report.steps[1].status,
            StepStatus::Failed("炸了".to_owned())
        );
        assert_eq!(report.steps[2].status, StepStatus::Skipped);
        assert_eq!(*log.lock().expect("锁"), vec!["first"]);
        assert_eq!(report.error.as_deref(), Some("第 2 步失败：炸了"));
        assert_eq!(report.summary(), "「中途失败」第 2 步失败：炸了");
    }

    #[test]
    fn continue_on_error_keeps_going_but_marks_report_failed() {
        let (registry, log) = registry();
        let mut bomb = step("bomb", json!({}));
        bomb.continue_on_error = true;
        let action = Action::new(
            &[],
            "失败继续",
            IconId::Bolt,
            Accent::Green,
            vec![bomb, step("rec", json!({"tag": "after"}))],
        );
        let cancel = AtomicBool::new(false);
        let report = run_action(&action, &registry, &cancel);
        assert!(!report.ok);
        assert!(report.error.is_none());
        assert_eq!(*log.lock().expect("锁"), vec!["after"]);
        assert_eq!(report.summary(), "「失败继续」第 1 步失败：炸了");
    }

    #[test]
    fn cancel_stops_before_first_step() {
        let (registry, log) = registry();
        let action = Action::new(
            &[],
            "被取消",
            IconId::Bolt,
            Accent::Green,
            vec![
                step("rec", json!({"tag": "a"})),
                step("rec", json!({"tag": "b"})),
            ],
        );
        let cancel = AtomicBool::new(true);
        let report = run_action(&action, &registry, &cancel);
        assert!(!report.ok);
        assert!(report.is_cancelled());
        assert_eq!(report.error.as_deref(), Some("已取消"));
        assert!(report.steps.iter().all(|s| s.status == StepStatus::Skipped));
        assert!(log.lock().expect("锁").is_empty());
        assert_eq!(report.summary(), "「被取消」已取消");
    }

    #[test]
    fn plugin_cancellation_aborts_with_cancelled_status() {
        let (mut registry, log) = registry();
        registry.register(Arc::new(Canceller));
        let mut cancel_step = step("cancel", json!({}));
        // 取消不同于失败：即使勾了「失败仍继续」也立即中止
        cancel_step.continue_on_error = true;
        let action = Action::new(
            &[],
            "用户取消",
            IconId::Bolt,
            Accent::Green,
            vec![
                step("rec", json!({"tag": "first"})),
                cancel_step,
                step("rec", json!({"tag": "never"})),
            ],
        );
        let cancel = AtomicBool::new(false);
        let report = run_action(&action, &registry, &cancel);
        assert!(!report.ok);
        assert!(report.is_cancelled());
        assert_eq!(report.error.as_deref(), Some("已取消"));
        assert_eq!(report.steps[1].status, StepStatus::Cancelled);
        assert_eq!(report.steps[2].status, StepStatus::Skipped);
        assert_eq!(*log.lock().expect("锁"), vec!["first"]);
        assert_eq!(report.summary(), "「用户取消」已取消");
    }

    #[test]
    fn unknown_plugin_and_invalid_params_are_reported() {
        let (registry, _log) = registry();
        let action = Action::new(
            &[],
            "坏插件",
            IconId::Bolt,
            Accent::Green,
            vec![step("ghost", json!({}))],
        );
        let cancel = AtomicBool::new(false);
        let report = run_action(&action, &registry, &cancel);
        assert!(!report.ok);
        assert_eq!(report.steps[0].plugin_name, "");
        match &report.steps[0].status {
            StepStatus::Failed(msg) => assert!(msg.contains("不存在"), "{msg}"),
            other => panic!("应为失败：{other:?}"),
        }

        let action = Action::new(
            &[],
            "缺参数",
            IconId::Bolt,
            Accent::Green,
            vec![step("rec", json!({}))],
        );
        let report = run_action(&action, &registry, &cancel);
        assert!(!report.ok);
        match &report.steps[0].status {
            StepStatus::Failed(msg) => assert!(msg.contains("缺少必填参数"), "{msg}"),
            other => panic!("应为失败：{other:?}"),
        }
    }

    #[test]
    fn delay_runs_before_step_and_can_be_cancelled() {
        let (registry, log) = registry();
        let action = Action::new(
            &[],
            "带延迟",
            IconId::Bolt,
            Accent::Green,
            vec![step("rec", json!({"tag": "slow"})).with_delay_ms(30)],
        );
        let cancel = AtomicBool::new(false);
        let report = run_action(&action, &registry, &cancel);
        assert!(report.ok);
        assert!(
            report.duration_ms >= 25,
            "延迟应真实发生：{}",
            report.duration_ms
        );
        assert_eq!(*log.lock().expect("锁"), vec!["slow"]);

        // 另一线程在延迟期间取消
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel2 = cancel.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            cancel2.store(true, Ordering::Relaxed);
        });
        let action = Action::new(
            &[],
            "延迟中被取消",
            IconId::Bolt,
            Accent::Green,
            vec![step("rec", json!({"tag": "never"})).with_delay_ms(5_000)],
        );
        let start = Instant::now();
        let report = run_action(&action, &registry, &cancel);
        assert!(handle.join().is_ok());
        assert!(!report.ok);
        assert_eq!(report.error.as_deref(), Some("已取消"));
        assert_eq!(report.steps[0].status, StepStatus::Skipped);
        assert!(start.elapsed().as_millis() < 1_000, "取消应及时生效");
    }

    #[test]
    fn step_outputs_fill_prev_and_step_templates() {
        let (registry, log) = registry();
        let action = Action::new(
            &[],
            "模板替换",
            IconId::Bolt,
            Accent::Green,
            vec![
                step("rec", json!({"tag": "abc"})),
                step("rec", json!({"tag": "x-{{prev}}-{{step1}}"})),
                step("rec", json!({"tag": "{{step2}}|{{step9}}|{{unknown}}"})),
                step("rec", json!({"tag": "{{prev|urlencode}}"})),
            ],
        );
        let cancel = AtomicBool::new(false);
        let report = run_action(&action, &registry, &cancel);
        assert!(report.ok, "{report:?}");
        assert_eq!(
            *log.lock().expect("锁"),
            vec![
                "abc".to_owned(),
                "x-ok:abc-ok:abc".to_owned(),
                "ok:x-ok:abc-ok:abc||{{unknown}}".to_owned(),
                // prev = 第 3 步输出 "ok:ok:x-ok:abc-ok:abc||{{unknown}}" 经过 URL 编码
                "ok%3Aok%3Ax-ok%3Aabc-ok%3Aabc%7C%7C%7B%7Bunknown%7D%7D".to_owned(),
            ]
        );
    }

    #[test]
    fn failed_step_output_yields_empty_template() {
        let (registry, log) = registry();
        let mut bomb = step("bomb", json!({}));
        bomb.continue_on_error = true;
        let action = Action::new(
            &[],
            "失败后继续",
            IconId::Bolt,
            Accent::Green,
            vec![bomb, step("rec", json!({"tag": "v={{prev}}!"}))],
        );
        let cancel = AtomicBool::new(false);
        let report = run_action(&action, &registry, &cancel);
        assert!(!report.ok);
        assert_eq!(*log.lock().expect("锁"), vec!["v=!".to_owned()]);
    }

    #[test]
    fn empty_action_is_trivially_ok() {
        let registry = PluginRegistry::with_builtins();
        let action = Action::new(&[], "空动作", IconId::Bolt, Accent::Green, vec![]);
        let cancel = AtomicBool::new(false);
        let report = run_action(&action, &registry, &cancel);
        assert!(report.ok);
        assert!(report.steps.is_empty());
    }
}
