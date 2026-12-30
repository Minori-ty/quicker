//! 动作执行引擎：按顺序执行步骤，处理延迟、失败继续与协作式取消。
//!
//! 执行是纯同步、无 UI 依赖的，便于在后台线程运行，也便于单元测试。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use crate::model::Action;
use crate::plugin::{ExecContext, PluginRegistry};

/// 单个步骤的执行结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepStatus {
    /// 成功，附带插件返回的短消息。
    Ok(String),
    /// 失败，附带错误说明。
    Failed(String),
    /// 因取消或前面出现中止性失败而未执行。
    Skipped,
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
}

/// 执行一个动作的全部步骤。
///
/// 行为约定：
/// - 每步开始前先等待 `step.delay_ms`（可被取消打断）；
/// - 步骤失败且 `continue_on_error == false` 时立即中止，后续步骤标记为 [`StepStatus::Skipped`]；
/// - 取消标志置位后不再执行后续步骤，剩余步骤标记为 `Skipped`，`error` 为 `Some("已取消")`。
#[must_use]
pub fn run_action(action: &Action, registry: &PluginRegistry, cancel: &AtomicBool) -> RunReport {
    let started = Instant::now();
    let ctx = ExecContext::new(cancel);
    let mut reports: Vec<StepReport> = Vec::with_capacity(action.steps.len());
    let mut error: Option<String> = None;
    let mut aborted = false;

    for (index, step) in action.steps.iter().enumerate() {
        let plugin = registry.get(&step.plugin);
        let plugin_name = plugin
            .as_ref()
            .map_or_else(String::new, |p| p.name().to_owned());

        if aborted || cancel.load(Ordering::Relaxed) {
            reports.push(skipped(index, &step.plugin, plugin_name, step.delay_ms));
            if !aborted {
                error.get_or_insert_with(|| "已取消".to_owned());
            }
            continue;
        }

        if step.delay_ms > 0 && !ctx.sleep_interruptible(step.delay_ms) {
            reports.push(skipped(index, &step.plugin, plugin_name, step.delay_ms));
            error.get_or_insert_with(|| "已取消".to_owned());
            continue;
        }

        let outcome = match &plugin {
            None => Err(format!(
                "插件 `{}` 不存在，可能对应的外部插件清单已被移除",
                step.plugin
            )),
            Some(plugin) => match plugin.validate(&step.params) {
                Err(e) => Err(e.to_string()),
                Ok(()) => plugin
                    .execute(&step.params, &ctx)
                    .map_err(|e| e.to_string()),
            },
        };

        match outcome {
            Ok(message) => reports.push(StepReport {
                index,
                plugin: step.plugin.clone(),
                plugin_name,
                delay_ms: step.delay_ms,
                status: StepStatus::Ok(message),
            }),
            Err(message) => {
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
        assert_eq!(report.error.as_deref(), Some("已取消"));
        assert!(report.steps.iter().all(|s| s.status == StepStatus::Skipped));
        assert!(log.lock().expect("锁").is_empty());
        assert_eq!(report.summary(), "「被取消」已取消");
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
    fn empty_action_is_trivially_ok() {
        let registry = PluginRegistry::with_builtins();
        let action = Action::new(&[], "空动作", IconId::Bolt, Accent::Green, vec![]);
        let cancel = AtomicBool::new(false);
        let report = run_action(&action, &registry, &cancel);
        assert!(report.ok);
        assert!(report.steps.is_empty());
    }
}
