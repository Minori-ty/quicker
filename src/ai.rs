//! DeepSeek（OpenAI 兼容 Chat Completions）动作生成。
//!
//! 流程：把插件目录（[`PluginRegistry::prompt_catalog`]）与输出格式约定拼进系统提示词，
//! 用户一句话描述作为 user 消息，强制模型返回 JSON；随后对返回内容做**严格但友好**的解析：
//! 提取 JSON → 归一化参数 → 用插件自己的 `validate` 校验，任何一步不通过都会给出中文原因。
//!
//! 纯函数（提示词构造、响应解析、草稿校验）与网络调用分离，前者全部可单元测试。

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::config::{resolve_api_key, Secrets};
use crate::error::{AiError, PluginError};
use crate::model::{
    next_action_id, Accent, Action, DeepSeekConfig, IconId, Step, MAX_NAME_CHARS, MAX_STEPS,
};
use crate::plugin::{normalize_params, PluginRegistry};

/// 模型返回的动作草稿：已分配 id、参数已归一化并通过插件校验，等待用户确认保存。
#[derive(Debug, Clone, PartialEq)]
pub struct ActionDraft {
    /// 生成的动作。
    pub action: Action,
    /// 模型给出的拆解说明。
    pub explanation: String,
}

/// DeepSeek Chat Completions 客户端（阻塞式，建议在后台线程调用）。
#[derive(Debug, Clone)]
pub struct DeepSeekClient {
    endpoint: String,
    model: String,
    api_key: String,
}

impl DeepSeekClient {
    /// 直接由地址、模型与密钥构造。
    #[must_use]
    pub fn new(base_url: &str, model: &str, api_key: &str) -> Self {
        let cfg = DeepSeekConfig {
            base_url: base_url.to_owned(),
            model: model.to_owned(),
        };
        Self {
            endpoint: cfg.endpoint(),
            model: cfg.model,
            api_key: api_key.trim().to_owned(),
        }
    }

    /// 由配置 + 密钥文件构造；两处都没有密钥时返回 [`AiError::MissingKey`]。
    ///
    /// # Errors
    ///
    /// 未配置 API Key 时返回 [`AiError::MissingKey`]。
    pub fn from_config(cfg: &DeepSeekConfig, secrets: &Secrets) -> Result<Self, AiError> {
        let key = resolve_api_key(secrets).ok_or(AiError::MissingKey)?;
        Ok(Self::new(&cfg.base_url, &cfg.model, &key))
    }

    /// 实际请求的完整地址（测试与日志用）。
    #[must_use]
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// 使用的模型名。
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }

    /// 调用模型生成动作草稿。
    ///
    /// # Errors
    ///
    /// - [`AiError::EmptyPrompt`]：需求描述为空；
    /// - [`AiError::Network`]：网络错误或超时；
    /// - [`AiError::Api`]：服务端返回 4xx/5xx；
    /// - [`AiError::BadResponse`] / [`AiError::InvalidDraft`]：返回内容不可用。
    pub fn generate_action(
        &self,
        prompt: &str,
        registry: &PluginRegistry,
    ) -> Result<ActionDraft, AiError> {
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return Err(AiError::EmptyPrompt);
        }
        if self.api_key.is_empty() {
            return Err(AiError::MissingKey);
        }

        let body = build_request_body(&self.model, prompt, registry);
        let agent = crate::net::build_agent(Duration::from_secs(90), false);

        let response = agent
            .post(&self.endpoint)
            .header("Authorization", &format!("Bearer {}", self.api_key))
            .header("Content-Type", "application/json")
            .send_json(&body)
            .map_err(map_ureq_error)?;

        let status = response.status().as_u16();
        let text = response
            .into_body()
            .read_to_string()
            .map_err(|e| AiError::Network(format!("读取响应失败：{e}")))?;

        if status >= 400 {
            return Err(api_status_error(status, &text));
        }

        let value: Value = serde_json::from_str(&text)
            .map_err(|e| AiError::BadResponse(format!("响应不是合法 JSON：{e}")))?;
        let content = parse_chat_response(&value)?;
        parse_draft(&content, registry)
    }
}

fn map_ureq_error(error: ureq::Error) -> AiError {
    match error {
        ureq::Error::Timeout(_) => {
            AiError::Network("请求超时（90 秒），请检查网络或稍后重试".to_owned())
        }
        other => AiError::Network(other.to_string()),
    }
}

fn api_status_error(status: u16, body_text: &str) -> AiError {
    let detail = serde_json::from_str::<Value>(body_text)
        .ok()
        .and_then(|v| {
            v.get("error")
                .and_then(|e| e.get("message").or(Some(e)))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .map(|m| truncate_chars(m.trim(), 160))
        .filter(|m| !m.is_empty());

    let hint = match status {
        401 => "API Key 无效或已过期，请检查「设置 → DeepSeek AI」",
        402 => "账户余额不足，请前往 DeepSeek 平台充值",
        429 => "请求过于频繁或额度受限，请稍后重试",
        500..=599 => "DeepSeek 服务暂时不可用，请稍后重试",
        _ => "请求被拒绝",
    };
    let message = match detail {
        Some(d) => format!("{hint}（{d}）"),
        None => hint.to_owned(),
    };
    AiError::Api { status, message }
}

fn truncate_chars(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_owned();
    }
    if max <= 1 {
        return text.chars().take(max).collect();
    }
    let mut out: String = text.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// 构造系统提示词：角色、插件目录、输出格式、规则与一个示例。
#[must_use]
pub fn build_system_prompt(registry: &PluginRegistry) -> String {
    let catalog = registry.prompt_catalog();
    let icons = IconId::ALL
        .iter()
        .map(|i| format!("{}（{}）", i.key(), i.label()))
        .collect::<Vec<_>>()
        .join("、");
    let accents = Accent::ALL
        .iter()
        .map(|a| format!("{}（{}）", a.key(), a.label()))
        .collect::<Vec<_>>()
        .join("、");

    format!(
        r#"你是 Windows 桌面「快捷面板」的动作设计助手。用户用一句自然语言描述想一键完成的事，你要把它拆成 1~{MAX_STEPS} 个有序步骤，并只输出一个 JSON 对象。

## 可用插件（steps[].plugin 只能取下列 id）
{catalog}
## 输出格式（只输出 JSON 本身，不要 Markdown 代码块，不要额外解释）
{{
  "name": "动作名，不超过 12 个字",
  "icon": "从这些 id 中选一个：{icons}",
  "color": "从这些 id 中选一个：{accents}",
  "description": "一句话说明，不超过 40 个字",
  "explanation": "用一两句话说明拆解思路",
  "steps": [
    {{"plugin": "插件 id", "params": {{"参数键": "值"}}, "delay_ms": 0, "continue_on_error": false}}
  ]
}}

## 规则
1. 只能使用上面列出的 plugin 与参数键，不得发明新插件或新参数；必填参数必须给出非空值。
2. 步骤按执行顺序排列；上一步的结果需要时间生效时，在后面的步骤上设置 delay_ms（例如启动程序后等 800ms 再打开网页）。
3. 所有路径用 Windows 绝对路径，JSON 字符串里的反斜杠写成双反斜杠（如 "C:\\Windows\\System32\\notepad.exe"）。不要编造可能不存在的用户目录文件。
4. 启动常见系统程序：优先用 shell 执行 `start "" 程序名`（如 `start "" calc`、`start "" mspaint`），或用 launch 调用确定存在的系统路径（C:\Windows\System32\notepad.exe、C:\Windows\System32\mspaint.exe、C:\Windows\explorer.exe、C:\Windows\System32\calc.exe）。打开命令行窗口用 shell 的 `start "" cmd /k`。
5. 打开网址、文件夹、文件用 open；有多个目标就拆成多个 open 步骤。
6. 需要等待用 wait（ms）；逐条执行命令用 shell；不要生成破坏性命令（如 format、reg delete、shutdown、删除用户文件）。
7. 只输出合法 JSON：不要注释、不要尾随逗号。

## 示例
用户需求：打开记事本并打开 B 站
{{"name":"记事本+B站","icon":"file","color":"sky","description":"启动记事本并打开哔哩哔哩","explanation":"先启动记事本，等 600ms 让程序就绪后再用默认浏览器打开 B 站。","steps":[{{"plugin":"launch","params":{{"path":"C:\\Windows\\System32\\notepad.exe"}}}},{{"plugin":"open","params":{{"target":"https://www.bilibili.com"}},"delay_ms":600}}]}}"#
    )
}

/// 构造 Chat Completions 请求体。
///
/// `deepseek-reasoner` 系列不支持 `response_format`，因此仅在普通对话模型上附带该字段。
#[must_use]
pub fn build_request_body(model: &str, prompt: &str, registry: &PluginRegistry) -> Value {
    let mut body = json!({
        "model": model,
        "messages": [
            {"role": "system", "content": build_system_prompt(registry)},
            {"role": "user", "content": format!("用户需求：{}\n请输出 JSON。", prompt.trim())},
        ],
        "temperature": 0.2,
        "stream": false,
        "max_tokens": 1500,
    });
    if !model.to_ascii_lowercase().contains("reasoner") {
        if let Some(obj) = body.as_object_mut() {
            obj.insert("response_format".to_owned(), json!({"type": "json_object"}));
        }
    }
    body
}

/// 从 Chat Completions 响应体中取出助手回复文本。
///
/// # Errors
///
/// 响应结构缺失 `choices[0].message.content` 或内容为空时返回 [`AiError::BadResponse`]。
pub fn parse_chat_response(body: &Value) -> Result<String, AiError> {
    let content = body
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match content {
        Some(text) => Ok(text.to_owned()),
        None => {
            let detail = body
                .get("error")
                .and_then(|e| e.get("message").or(Some(e)))
                .and_then(Value::as_str)
                .unwrap_or("响应中没有 choices[0].message.content");
            Err(AiError::BadResponse(truncate_chars(detail, 160)))
        }
    }
}

/// 从模型回复中提取第一个完整的 JSON 对象（自动跳过 Markdown 代码块与前后闲话）。
///
/// # Errors
///
/// 找不到 `{...}` 或内容不是合法 JSON 时返回 [`AiError::BadResponse`]。
pub fn extract_json_object(content: &str) -> Result<Value, AiError> {
    let bytes = content.as_bytes();
    let mut start = None;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut end = None;

    for (i, &b) in bytes.iter().enumerate() {
        if start.is_none() {
            if b == b'{' {
                start = Some(i);
                depth = 1;
                in_string = false;
                escaped = false;
            }
            continue;
        }
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }

    let (Some(s), Some(e)) = (start, end) else {
        return Err(AiError::BadResponse(
            "回复中没有找到完整的 JSON 对象".to_owned(),
        ));
    };
    let slice = content.get(s..=e).unwrap_or_default();
    let value: Value = serde_json::from_str(slice)
        .map_err(|e| AiError::BadResponse(format!("JSON 语法错误：{e}")))?;
    if !value.is_object() {
        return Err(AiError::BadResponse(
            "模型输出的顶层必须是 JSON 对象".to_owned(),
        ));
    }
    Ok(value)
}

/// 把模型回复文本解析成经过校验的 [`ActionDraft`]。
///
/// 容错策略：
/// - 支持顶层直接是动作对象，或包一层 `{"action": {...}, "explanation": "..."}`；
/// - 未知 `icon` / `color` 回退到默认值；超长名称/说明截断；
/// - `delay_ms` / `continue_on_error` 接受数字/布尔及其字符串形式；
/// - 参数先按插件声明归一化（丢弃未声明键、字符串数字转数字），再用插件 `validate` 严格校验；
/// - 未知插件、缺必填参数、步骤数为 0 或超过上限都会返回带步骤序号的中文错误。
///
/// # Errors
///
/// 返回 [`AiError::BadResponse`] 或 [`AiError::InvalidDraft`]。
pub fn parse_draft(content: &str, registry: &PluginRegistry) -> Result<ActionDraft, AiError> {
    let value = extract_json_object(content)?;
    parse_draft_value(&value, registry)
}

fn parse_draft_value(value: &Value, registry: &PluginRegistry) -> Result<ActionDraft, AiError> {
    let (action_value, outer_explanation) = match value.get("action") {
        Some(inner @ Value::Object(_)) => (
            inner.clone(),
            value
                .get("explanation")
                .and_then(Value::as_str)
                .map(str::to_owned),
        ),
        _ => (
            value.clone(),
            value
                .get("explanation")
                .and_then(Value::as_str)
                .map(str::to_owned),
        ),
    };
    let Some(obj) = action_value.as_object() else {
        return Err(AiError::BadResponse("动作必须是 JSON 对象".to_owned()));
    };

    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || "AI 动作".to_owned(),
            |s| truncate_chars(s, MAX_NAME_CHARS),
        );
    let icon = obj
        .get("icon")
        .and_then(Value::as_str)
        .map_or_else(IconId::default, IconId::from_lenient);
    let color = obj
        .get("color")
        .and_then(Value::as_str)
        .map_or_else(Accent::default, Accent::from_lenient);
    let description = obj
        .get("description")
        .and_then(Value::as_str)
        .map(|s| truncate_chars(s.trim(), 60))
        .unwrap_or_default();
    let explanation = outer_explanation
        .or_else(|| {
            obj.get("explanation")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .map(|s| truncate_chars(s.trim(), 400))
        .unwrap_or_default();

    let raw_steps = obj
        .get("steps")
        .and_then(Value::as_array)
        .ok_or_else(|| AiError::InvalidDraft("缺少 steps 数组".to_owned()))?;
    if raw_steps.is_empty() {
        return Err(AiError::InvalidDraft(
            "steps 不能为空，至少需要 1 个步骤".to_owned(),
        ));
    }
    if raw_steps.len() > MAX_STEPS {
        return Err(AiError::InvalidDraft(format!(
            "步骤数 {} 超过上限 {MAX_STEPS}",
            raw_steps.len()
        )));
    }

    let mut steps = Vec::with_capacity(raw_steps.len());
    for (i, raw_step) in raw_steps.iter().enumerate() {
        let n = i + 1;
        let Some(step_obj) = raw_step.as_object() else {
            return Err(AiError::InvalidDraft(format!("第 {n} 步必须是 JSON 对象")));
        };
        let plugin_id = step_obj
            .get("plugin")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AiError::InvalidDraft(format!("第 {n} 步缺少 plugin")))?;
        let Some(plugin) = registry.get(plugin_id) else {
            return Err(AiError::InvalidDraft(format!(
                "第 {n} 步使用了不存在的插件 `{plugin_id}`"
            )));
        };

        let raw_params = match step_obj.get("params") {
            None | Some(Value::Null) => json!({}),
            Some(params @ Value::Object(_)) => params.clone(),
            Some(_) => {
                return Err(AiError::InvalidDraft(format!(
                    "第 {n} 步的 params 必须是 JSON 对象"
                )));
            }
        };
        let params = normalize_params(&plugin.params(), &raw_params);
        plugin
            .validate(&params)
            .map_err(|e| AiError::InvalidDraft(format!("第 {n} 步（{}）：{e}", plugin.name())))?;

        let delay_ms = step_obj
            .get("delay_ms")
            .and_then(value_as_u64)
            .unwrap_or(0)
            .min(60_000);
        let continue_on_error = step_obj
            .get("continue_on_error")
            .and_then(value_as_bool)
            .unwrap_or(false);

        steps.push(Step {
            plugin: plugin.id().to_owned(),
            params,
            delay_ms,
            continue_on_error,
        });
    }

    let action = Action {
        id: next_action_id(&[]),
        name,
        icon,
        color,
        description,
        steps,
        icon_image: None,
    };
    action
        .validate()
        .map_err(|e| AiError::InvalidDraft(e.to_string()))?;

    Ok(ActionDraft {
        action,
        explanation,
    })
}

fn value_as_u64(value: &Value) -> Option<u64> {
    match value {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn value_as_bool(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Some(true),
            "false" | "0" | "no" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// 把 [`PluginError`] 转成可读字符串（给日志/提示复用）。
#[must_use]
pub fn plugin_error_text(error: &PluginError) -> String {
    error.to_string()
}

/// 生成草稿时使用的注册表类型别名，明确要求线程安全共享。
pub type SharedRegistry = Arc<PluginRegistry>;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn registry() -> PluginRegistry {
        PluginRegistry::with_builtins()
    }

    #[test]
    fn system_prompt_contains_catalog_and_icon_keys() {
        let prompt = build_system_prompt(&registry());
        assert!(prompt.contains("launch"));
        assert!(prompt.contains("`path`"));
        assert!(prompt.contains("sparkles"));
        assert!(prompt.contains("green"));
        assert!(prompt.contains("只输出"));
    }

    #[test]
    fn request_body_has_messages_and_conditional_response_format() {
        let reg = registry();
        let body = build_request_body("deepseek-chat", "  打开记事本 ", &reg);
        assert_eq!(body["model"], "deepseek-chat");
        assert_eq!(body["response_format"]["type"], "json_object");
        assert_eq!(body["messages"][0]["role"], "system");
        assert!(body["messages"][1]["content"]
            .as_str()
            .unwrap_or_default()
            .contains("打开记事本"));

        let body = build_request_body("deepseek-reasoner", "x", &reg);
        assert!(body.get("response_format").is_none());
    }

    #[test]
    fn parse_chat_response_reads_content_and_reports_errors() {
        let body = json!({"choices":[{"message":{"role":"assistant","content":" {\"a\":1} "}}]});
        assert_eq!(parse_chat_response(&body).expect("有内容"), "{\"a\":1}");

        let empty = json!({"choices":[]});
        assert!(matches!(
            parse_chat_response(&empty),
            Err(AiError::BadResponse(_))
        ));

        let err = json!({"error":{"message":"bad key"}});
        let msg = parse_chat_response(&err).expect_err("应报错").to_string();
        assert!(msg.contains("bad key"), "{msg}");
    }

    #[test]
    fn extract_json_handles_fences_prose_and_nested_braces() {
        let v = extract_json_object("```json\n{\"name\":\"a\"}\n```").expect("代码块");
        assert_eq!(v["name"], "a");

        let v = extract_json_object("好的，结果如下：{\"x\":{\"y\":\"}\"},\"z\":1} 希望有帮助")
            .expect("带闲话");
        assert_eq!(v["z"], 1);
        assert_eq!(v["x"]["y"], "}");

        assert!(extract_json_object("没有 JSON").is_err());
        assert!(extract_json_object("{broken").is_err());
    }

    #[test]
    fn parse_draft_accepts_valid_and_normalizes() {
        let content = r#"{
            "name": "打开记事本并打开 B 站",
            "icon": "rocket",
            "color": "blue",
            "description": "启动记事本后打开网页",
            "explanation": "先启动再等待",
            "steps": [
                {"plugin": "launch", "params": {"path": "C:\\Windows\\System32\\notepad.exe", "bogus": 1}},
                {"plugin": "open", "params": {"target": "www.bilibili.com"}, "delay_ms": "600", "continue_on_error": "true"}
            ]
        }"#;
        let draft = parse_draft(content, &registry()).expect("应通过");
        assert_eq!(draft.action.name, "打开记事本并打开 B 站");
        assert_eq!(draft.action.icon, IconId::Bolt);
        assert_eq!(draft.action.color, Accent::Sky);
        assert_eq!(draft.explanation, "先启动再等待");
        assert_eq!(draft.action.steps.len(), 2);
        assert_eq!(
            draft.action.steps[0].params,
            json!({"path": "C:\\Windows\\System32\\notepad.exe"})
        );
        assert_eq!(draft.action.steps[1].delay_ms, 600);
        assert!(draft.action.steps[1].continue_on_error);
        assert!(draft.action.id.starts_with("a-"));
    }

    #[test]
    fn parse_draft_supports_action_wrapper_and_defaults() {
        let content = json!({
            "action": {"steps": [{"plugin": "wait", "params": {"ms": "10"}}]},
            "explanation": "外层说明"
        })
        .to_string();
        let draft = parse_draft(&content, &registry()).expect("包装格式");
        assert_eq!(draft.action.name, "AI 动作");
        assert_eq!(draft.action.icon, IconId::Bolt);
        assert_eq!(draft.action.color, Accent::Green);
        assert_eq!(draft.action.steps[0].params["ms"], json!(10));
        assert_eq!(draft.explanation, "外层说明");
    }

    #[test]
    fn parse_draft_reports_specific_validation_failures() {
        let reg = registry();

        let unknown = r#"{"steps":[{"plugin":"nope","params":{}}]}"#;
        let msg = parse_draft(unknown, &reg)
            .expect_err("未知插件")
            .to_string();
        assert!(msg.contains("第 1 步") && msg.contains("nope"), "{msg}");

        let missing = r#"{"steps":[{"plugin":"launch","params":{}}]}"#;
        let msg = parse_draft(missing, &reg).expect_err("缺参数").to_string();
        assert!(msg.contains("第 1 步") && msg.contains("程序路径"), "{msg}");

        let empty = r#"{"steps":[]}"#;
        assert!(parse_draft(empty, &reg).is_err());

        let no_steps = r#"{"name":"x"}"#;
        assert!(parse_draft(no_steps, &reg).is_err());

        let bad_params = r#"{"steps":[{"plugin":"wait","params":[1,2]}]}"#;
        assert!(parse_draft(bad_params, &reg).is_err());

        let too_many = json!({"steps": (0..=MAX_STEPS).map(|_| json!({"plugin":"wait","params":{"ms":1}})).collect::<Vec<_>>()});
        let msg = parse_draft(&too_many.to_string(), &reg)
            .expect_err("太多步骤")
            .to_string();
        assert!(msg.contains("上限"), "{msg}");

        let second_step_bad = r#"{"steps":[{"plugin":"wait","params":{"ms":1}},{"plugin":"http","params":{"url":"ftp://x"}}]}"#;
        let msg = parse_draft(second_step_bad, &reg)
            .expect_err("第二步非法")
            .to_string();
        assert!(msg.contains("第 2 步"), "{msg}");
    }

    #[test]
    fn parse_draft_truncates_long_name() {
        let long_name = "超".repeat(MAX_NAME_CHARS + 8);
        let content =
            json!({"name": long_name, "steps": [{"plugin":"wait","params":{"ms":1}}]}).to_string();
        let draft = parse_draft(&content, &registry()).expect("截断后合法");
        assert_eq!(draft.action.name.chars().count(), MAX_NAME_CHARS);
    }

    #[test]
    fn client_requires_key_and_reports_empty_prompt() {
        let cfg = DeepSeekConfig::default();
        assert!(matches!(
            DeepSeekClient::from_config(&cfg, &Secrets::default()),
            Err(AiError::MissingKey)
        ));
        let client = DeepSeekClient::new("https://api.deepseek.com/", "deepseek-chat", "sk-x");
        assert_eq!(
            client.endpoint(),
            "https://api.deepseek.com/chat/completions"
        );
        assert_eq!(client.model(), "deepseek-chat");
        let msg = client
            .generate_action("   ", &registry())
            .expect_err("空输入应被拦截");
        assert!(matches!(msg, AiError::EmptyPrompt));
    }

    #[test]
    fn api_status_errors_are_human_readable() {
        let err = api_status_error(401, r#"{"error":{"message":"Authentication Fails"}}"#);
        match err {
            AiError::Api { status, message } => {
                assert_eq!(status, 401);
                assert!(message.contains("API Key"));
                assert!(message.contains("Authentication Fails"));
            }
            other => panic!("应为 Api 错误：{other:?}"),
        }
        let err = api_status_error(503, "not json");
        assert!(err.to_string().contains("暂时不可用"));
    }
}
