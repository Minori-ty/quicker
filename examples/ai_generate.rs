//! 命令行试用 DeepSeek 动作生成（不启动 GUI）：
//!
//! ```text
//! cargo run --example ai_generate -- "打开记事本并打开 B 站"
//! ```
//!
//! 读取与主程序相同的配置目录（`QUICKER_PANEL_HOME` 可覆盖）与密钥
//! （环境变量 `DEEPSEEK_API_KEY` 优先于 `secrets.json`）。

use quicker_panel::ai::DeepSeekClient;
use quicker_panel::config::ConfigStore;
use quicker_panel::plugin::PluginRegistry;

fn main() {
    let store = ConfigStore::discover();
    let config = store.load().config;
    let secrets = store.load_secrets();
    let registry = PluginRegistry::load(&store.plugins_dir());

    let prompt = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    let prompt = if prompt.trim().is_empty() {
        "打开记事本并打开哔哩哔哩首页".to_owned()
    } else {
        prompt
    };

    let client = match DeepSeekClient::from_config(&config.settings.deepseek, &secrets) {
        Ok(client) => client,
        Err(e) => {
            eprintln!("无法初始化客户端：{e}");
            std::process::exit(1);
        }
    };
    println!("模型：{} - {}", client.model(), client.endpoint());
    println!("需求：{prompt}");

    let started = std::time::Instant::now();
    match client.generate_action(&prompt, &registry) {
        Ok(draft) => {
            println!("耗时：{} ms", started.elapsed().as_millis());
            let action = &draft.action;
            println!(
                "动作：{} [图标 {} / 配色 {}]",
                action.name,
                action.icon.key(),
                action.color.key()
            );
            if !action.description.is_empty() {
                println!("说明：{}", action.description);
            }
            if !draft.explanation.is_empty() {
                println!("思路：{}", draft.explanation);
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
        Err(e) => {
            eprintln!("生成失败：{e}");
            std::process::exit(1);
        }
    }
}
