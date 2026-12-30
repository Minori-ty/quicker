//! 命令行试用 DeepSeek 动作生成与修改（不启动 GUI）：
//!
//! ```text
//! cargo run --example ai_generate -- "打开记事本并打开 B 站"
//! cargo run --example ai_generate -- --modify "把延迟改成 800 毫秒，并把名称改成图片搜索"
//! ```
//!
//! 读取与主程序相同的配置目录（`QUICKER_PANEL_HOME` 可覆盖）与密钥
//! （环境变量 `DEEPSEEK_API_KEY` 优先于 `secrets.json`）。

use quicker_panel::ai::DeepSeekClient;
use quicker_panel::config::ConfigStore;
use quicker_panel::model::{Accent, Action, IconId, Step};
use quicker_panel::plugin::PluginRegistry;
use serde_json::json;

fn main() {
    let store = ConfigStore::discover();
    let config = store.load().config;
    let secrets = store.load_secrets();
    let registry = PluginRegistry::load(&store.plugins_dir());

    let args = std::env::args().skip(1).collect::<Vec<_>>();

    let client = match DeepSeekClient::from_config(&config.settings.deepseek, &secrets) {
        Ok(client) => client,
        Err(e) => {
            eprintln!("无法初始化客户端：{e}");
            std::process::exit(1);
        }
    };
    println!("模型：{} - {}", client.model(), client.endpoint());

    if args.first().map(String::as_str) == Some("--modify") {
        let instruction = args[1..].join(" ");
        let instruction = if instruction.trim().is_empty() {
            "把打开步骤的延迟改成 800 毫秒".to_owned()
        } else {
            instruction
        };
        let mut current = Action::new(&[], "以图搜图", IconId::Globe, Accent::Sky, vec![]);
        current.description = "框选截图 → 上传 → 以图搜图".to_owned();
        current.steps = vec![
            Step::new("screenshot", json!({})),
            Step::new("upload", json!({ "path": "{{prev}}" })),
            Step::new(
                "open",
                json!({ "target": "https://lens.google.com/uploadbyurl?url={{prev|urlencode}}&hl=zh-CN" }),
            )
            .with_delay_ms(300),
        ];
        println!("当前动作：{}", current.name);
        println!("修改要求：{instruction}");
        let started = std::time::Instant::now();
        match client.modify_action(&current, &instruction, &registry) {
            Ok(draft) => {
                println!("耗时：{} ms", started.elapsed().as_millis());
                print_action(&draft.action);
                println!("id 是否保持不变：{}", draft.action.id == current.id);
                if !draft.explanation.is_empty() {
                    println!("思路：{}", draft.explanation);
                }
            }
            Err(e) => {
                eprintln!("修改失败：{e}");
                std::process::exit(1);
            }
        }
        return;
    }

    let prompt = args.join(" ");
    let prompt = if prompt.trim().is_empty() {
        "打开记事本并打开哔哩哔哩首页".to_owned()
    } else {
        prompt
    };
    println!("需求：{prompt}");

    let started = std::time::Instant::now();
    match client.generate_action(&prompt, &registry) {
        Ok(draft) => {
            println!("耗时：{} ms", started.elapsed().as_millis());
            print_action(&draft.action);
            if !draft.explanation.is_empty() {
                println!("思路：{}", draft.explanation);
            }
        }
        Err(e) => {
            eprintln!("生成失败：{e}");
            std::process::exit(1);
        }
    }
}

fn print_action(action: &Action) {
    println!(
        "动作：{} [图标 {} / 配色 {}]",
        action.name,
        action.icon.key(),
        action.color.key()
    );
    if !action.description.is_empty() {
        println!("说明：{}", action.description);
    }
    for (i, step) in action.steps.iter().enumerate() {
        let mut flags = Vec::new();
        if step.delay_ms > 0 {
            flags.push(format!("延迟 {} ms", step.delay_ms));
        }
        if step.continue_on_error {
            flags.push("失败仍继续".to_owned());
        }
        println!(
            "  {}. {} {} {}",
            i + 1,
            step.plugin,
            step.params,
            flags.join(" · ")
        );
    }
}
