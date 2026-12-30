//! 集成测试：在临时目录上驱动「AI 回复解析 → 配置落盘 → 导出 / 导入 → 插件执行」完整链路。
//!
//! 全部测试走库的公开 API，不启动 GUI、不访问网络、不依赖测试执行顺序。

use std::path::{Path, PathBuf};

use quicker_panel::ai::parse_draft;
use quicker_panel::config::{resolve_api_key, ConfigStore, Secrets};
use quicker_panel::executor::{run_action, StepStatus};
use quicker_panel::model::{Action, Config, Step, CONFIG_VERSION};
use quicker_panel::plugin::PluginRegistry;
use serde_json::json;

fn temp_root(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "quicker-panel-it-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("创建临时目录");
    dir
}

fn shell_command_and_args(script: &str) -> (String, Vec<String>) {
    if cfg!(windows) {
        (
            "C:\\Windows\\System32\\cmd.exe".to_owned(),
            vec!["/C".to_owned(), script.to_owned()],
        )
    } else {
        (
            "/bin/sh".to_owned(),
            vec!["-c".to_owned(), script.to_owned()],
        )
    }
}

fn write_manifest(dir: &Path, file: &str, id: &str, script: &str) {
    let (command, args) = shell_command_and_args(script);
    let manifest = json!({
        "id": id,
        "name": "回显插件",
        "description": "把 stdin 收到的参数回显到 stdout",
        "command": command,
        "args": args,
        "params": [
            {"key": "title", "label": "标题", "kind": "text", "required": true}
        ]
    });
    std::fs::write(
        dir.join(file),
        serde_json::to_string_pretty(&manifest).expect("序列化"),
    )
    .expect("写入清单");
}

#[test]
fn ai_draft_roundtrip_between_two_hosts() {
    let registry = PluginRegistry::with_builtins();
    let ai_reply = r#"```json
{
  "name": "记事本+B站",
  "icon": "globe",
  "color": "violet",
  "description": "打开记事本并访问 B 站",
  "explanation": "先启动程序，再打开网页",
  "steps": [
    {"plugin": "launch", "params": {"path": "C:\\Windows\\System32\\notepad.exe"}},
    {"plugin": "open", "params": {"target": "www.bilibili.com"}, "delay_ms": "500"}
  ]
}
```"#;
    let draft = parse_draft(ai_reply, &registry).expect("AI 回复应解析成功");
    assert_eq!(draft.action.name, "记事本+B站");
    assert_eq!(draft.action.steps[1].params["target"], "www.bilibili.com");
    assert_eq!(draft.action.steps[1].delay_ms, 500);

    // 主机 A：保存动作 + 密钥
    let store_a = ConfigStore::at(temp_root("host-a"));
    let mut cfg = Config::default();
    cfg.actions.push(draft.action.clone());
    store_a.save(&cfg).expect("保存配置");
    store_a
        .save_secrets(&Secrets {
            deepseek_api_key: "sk-host-a-secret".to_owned(),
        })
        .expect("保存密钥");

    // 导出（不应包含 API Key）
    let bundle = store_a.root().join("bundle.json");
    store_a.export_to(&cfg, &bundle).expect("导出配置");
    let exported = std::fs::read_to_string(&bundle).expect("读取导出文件");
    assert!(
        !exported.contains("sk-host-a-secret"),
        "导出文件绝不能包含密钥"
    );

    // 主机 B：导入并再次保存
    let store_b = ConfigStore::at(temp_root("host-b"));
    let imported = store_b.import_from(&bundle).expect("导入配置");
    assert_eq!(imported.actions, cfg.actions);
    assert_eq!(imported.settings, cfg.settings);
    store_b.save(&imported).expect("主机 B 保存");
    let reloaded = store_b.load();
    assert!(reloaded.notice.is_none());
    assert_eq!(reloaded.config.actions.len(), 1);
    assert_eq!(reloaded.config.actions[0].id, draft.action.id);

    // 主机 B 没有密钥
    assert_eq!(resolve_api_key(&Secrets::default()), None);
}

#[test]
fn external_plugin_manifest_to_execution() {
    let dir = temp_root("plugins");
    write_manifest(&dir, "echo.json", "echo-ext", "echo ext-ok");

    let registry = PluginRegistry::load(&dir);
    assert!(registry.warnings().is_empty(), "{:?}", registry.warnings());
    let plugin = registry.get("echo-ext").expect("应加载到外部插件");
    assert_eq!(plugin.name(), "回显插件");

    let ai_reply = r#"{
        "name": "调用外部插件",
        "icon": "plug",
        "color": "amber",
        "steps": [{"plugin": "echo-ext", "params": {"title": "你好"}}]
    }"#;
    let draft = parse_draft(ai_reply, &registry).expect("引用外部插件的草稿应通过");
    let mut cfg = Config::default();
    cfg.actions.push(draft.action);
    cfg.validate().expect("配置合法");

    let cancel = std::sync::atomic::AtomicBool::new(false);
    let report = run_action(&cfg.actions[0], &registry, &cancel);
    assert!(report.ok, "{report:?}");
    match &report.steps[0].status {
        StepStatus::Ok(message) => assert_eq!(message, "ext-ok"),
        other => panic!("外部插件应执行成功：{other:?}"),
    }
    assert_eq!(report.summary(), "「调用外部插件」执行完成");
}

#[test]
fn broken_manifest_is_reported_but_other_plugins_still_load() {
    let dir = temp_root("plugins-broken");
    write_manifest(&dir, "good.json", "good-ext", "echo ok");
    std::fs::write(dir.join("bad.json"), "{ not-a-manifest").expect("写入坏清单");
    // 与内置插件重名的外部清单应被忽略并给出警告
    write_manifest(&dir, "dup.json", "launch", "echo dup");

    let registry = PluginRegistry::load(&dir);
    assert!(registry.contains("good-ext"));
    assert!(registry.manifest_path("good-ext").is_some());
    assert_eq!(registry.all().len(), 10, "9 个内置 + 1 个有效外部");
    assert_eq!(registry.warnings().len(), 2, "{:?}", registry.warnings());
    // 重名时保留内置 launch，而不是被外部清单覆盖
    assert_eq!(
        registry
            .get("launch")
            .map(|p| p.name().to_owned())
            .as_deref(),
        Some("启动程序")
    );
}

#[test]
fn execution_fails_fast_on_unknown_plugin_and_bad_params() {
    let registry = PluginRegistry::with_builtins();
    let cancel = std::sync::atomic::AtomicBool::new(false);

    let mut cfg = Config::default();
    cfg.actions.push(Action::new(
        &[],
        "未知插件",
        Default::default(),
        Default::default(),
        vec![Step::new("ghost", json!({}))],
    ));
    let report = run_action(&cfg.actions[0], &registry, &cancel);
    assert!(!report.ok);
    assert!(report
        .error
        .as_deref()
        .unwrap_or_default()
        .contains("第 1 步"));
    assert_eq!(report.steps[0].plugin_name, "");
    match &report.steps[0].status {
        StepStatus::Failed(msg) => assert!(msg.contains("不存在"), "{msg}"),
        other => panic!("应失败：{other:?}"),
    }

    // wait 上限校验不通过，不应真的睡 99999ms
    let action = Action::new(
        &[],
        "超长等待",
        Default::default(),
        Default::default(),
        vec![Step::new("wait", json!({"ms": 99_999}))],
    );
    let start = std::time::Instant::now();
    let report = run_action(&action, &registry, &cancel);
    assert!(!report.ok);
    assert!(
        start.elapsed().as_millis() < 1_000,
        "参数校验应在执行前拦截"
    );
    match &report.steps[0].status {
        StepStatus::Failed(msg) => assert!(msg.contains("上限"), "{msg}"),
        other => panic!("应失败：{other:?}"),
    }

    // HTTP 插件非法地址在发请求前就被拦截
    let action = Action::new(
        &[],
        "坏网址",
        Default::default(),
        Default::default(),
        vec![Step::new("http", json!({"url": "ftp://example.com"}))],
    );
    let report = run_action(&action, &registry, &cancel);
    assert!(!report.ok);
    assert!(report.summary().contains("第 1 步"), "{}", report.summary());
}

#[test]
fn import_rejects_tampered_future_and_duplicate_configs() {
    let store = ConfigStore::at(temp_root("tampered"));
    store.ensure_dirs().expect("建目录");

    let future = store.root().join("future.json");
    let text = serde_json::to_string(&Config {
        version: CONFIG_VERSION + 3,
        ..Config::default()
    })
    .expect("序列化");
    std::fs::write(&future, text).expect("写入");
    assert!(store.import_from(&future).is_err());

    let duplicated = store.root().join("dup.json");
    let action = Action::new(
        &[],
        "动作",
        Default::default(),
        Default::default(),
        vec![Step::new("wait", json!({"ms": 1}))],
    );
    let mut cfg = Config::default();
    cfg.actions.push(action.clone());
    cfg.actions.push(action);
    std::fs::write(&duplicated, serde_json::to_string(&cfg).expect("序列化")).expect("写入");
    let err = store.import_from(&duplicated).expect_err("重复 id 应拒绝");
    assert!(err.to_string().contains("重复"), "{err}");

    let garbage = store.root().join("garbage.json");
    std::fs::write(&garbage, "not json at all").expect("写入");
    assert!(store.import_from(&garbage).is_err());
}

#[test]
fn corrupted_config_self_heals_then_saves_cleanly() {
    let root = temp_root("self-heal");
    let store = ConfigStore::at(&root);
    std::fs::write(store.config_path(), "{ definitely broken").expect("写入坏配置");

    let first = store.load();
    assert!(first.notice.is_some(), "应提示已恢复默认配置");
    assert!(first.config.actions.is_empty());

    let mut cfg = first.config;
    cfg.actions.push(Action::new(
        &[],
        "恢复后的动作",
        Default::default(),
        Default::default(),
        vec![Step::new("wait", json!({"ms": 0}))],
    ));
    store.save(&cfg).expect("重新保存");
    let second = store.load();
    assert!(second.notice.is_none());
    assert_eq!(second.config.actions.len(), 1);

    // 之后仍能正常导出导入
    let out = store.root().join("out.json");
    store.export_to(&second.config, &out).expect("导出");
    assert_eq!(store.import_from(&out).expect("导入").actions.len(), 1);
}
