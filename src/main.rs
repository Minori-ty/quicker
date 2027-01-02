//! 程序入口：解析启动参数、初始化日志、拉起 egui 窗口。
//!
//! 业务逻辑全部在库 [`quicker_panel`] 中；这里保持极薄。
//! 支持 `--check`（打印配置目录 / 插件 / 密钥状态后退出，便于排障）、`--help`、`--version`。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui;
use quicker_panel::app::QuickerApp;
use quicker_panel::autostart;
use quicker_panel::config::{resolve_api_key, ConfigStore, API_KEY_ENV};
use quicker_panel::plugin::PluginRegistry;
use quicker_panel::single;
use quicker_panel::VERSION;

/// 窗口 / 任务栏图标（64×64 原始 RGBA），由 `assets/icon_64.rgba` 编译期嵌入。
const APP_ICON_RGBA: &[u8] = include_bytes!("../assets/icon_64.rgba");

fn main() -> eframe::Result {
    init_logging();
    // 开机自启动（注册表启动项）会附带 `--startup`：只驻留托盘、不弹面板/管理面板。
    let startup_flag = autostart::STARTUP_FLAG;
    let start_hidden = std::env::args().skip(1).any(|arg| arg == startup_flag);
    let args: Vec<String> = std::env::args()
        .skip(1)
        .filter(|arg| arg != startup_flag)
        .collect();
    match args.first().map(String::as_str) {
        Some("--check") => {
            print!("{}", diagnostics());
            return Ok(());
        }
        Some("--autostart") => {
            std::process::exit(run_autostart_cli(&args));
        }
        Some("--help" | "-h") => {
            print_help();
            return Ok(());
        }
        Some("--version" | "-V") => {
            println!("quicker-panel {VERSION}");
            return Ok(());
        }
        Some(other) => {
            eprintln!("未知参数：{other}\n");
            print_help();
            std::process::exit(2);
        }
        None => {}
    }

    // 旧版本的自启动项只写了 exe 路径：静默升级为附带 `--startup` 的命令，避免开机弹窗
    if let Ok(exe) = autostart::current_exe() {
        autostart::ensure_current_command(&exe);
    }

    // 单实例：已经有实例在运行时，本进程直接静默退出（不弹管理面板、不做任何通知）
    let store = ConfigStore::discover();
    let primary = match single::acquire(store.root()) {
        single::InstanceRole::Secondary => {
            log::info!("已有实例在运行，本次启动静默退出");
            return Ok(());
        }
        single::InstanceRole::Primary(primary) => primary,
    };

    let panel_size = quicker_panel::app::panel_window_size();
    let options = eframe::NativeOptions {
        // 说明：窗口默认不属于置顶（管理面板允许被其他软件点击前置），置顶只在浮窗面板模式下
        // 通过 WindowLevel::AlwaysOnTop 动态切换；窗口需显示在任务栏中（管理面板可最小化 / 从任务栏恢复）。
        viewport: egui::ViewportBuilder::default()
            .with_title("快捷面板")
            .with_decorations(false)
            .with_transparent(true)
            .with_visible(false)
            .with_taskbar(true)
            .with_resizable(false)
            .with_icon(egui::IconData {
                rgba: APP_ICON_RGBA.to_vec(),
                width: 64,
                height: 64,
            })
            .with_drag_and_drop(false)
            // 初始尺寸 / 位置与面板首帧一致（居中），避免首次显示瞬间出现尺寸跳变
            .with_inner_size([panel_size.x, panel_size.y]),
        centered: true,
        ..Default::default()
    };

    eframe::run_native(
        "quicker-panel",
        options,
        Box::new(move |cc| {
            let mut app = QuickerApp::new(cc);
            app.attach_single_instance(primary);
            app.set_start_hidden(start_hidden);
            Ok(Box::new(app))
        }),
    )
}

fn init_logging() {
    let env = env_logger::Env::default().default_filter_or("info");
    if env_logger::Builder::from_env(env).try_init().is_err() {
        // 全局 logger 已初始化（例如测试环境），忽略即可。
    }
}

fn print_help() {
    println!(
        "快捷面板 quicker-panel {VERSION}\n\n\
用法：\n  \
quicker-panel              启动程序（长按鼠标右键呼出面板）\n  \
quicker-panel --check      打印配置目录、动作、插件与密钥状态后退出\n  \
quicker-panel --autostart on|off|status   开启 / 关闭 / 查看开机自启动\n  \
quicker-panel --startup    开机自启动专用：静默启动（只驻留托盘，不显示面板）\n  \
quicker-panel --version    显示版本\n  \
quicker-panel --help       显示本帮助\n\n\
环境变量：\n  \
{API_KEY_ENV}      DeepSeek API Key（优先于 secrets.json）\n  \
QUICKER_PANEL_HOME  覆盖配置根目录（便携模式）"
    );
}

/// 处理 `--autostart on|off|status` 子命令，返回进程退出码。
fn run_autostart_cli(args: &[String]) -> i32 {
    let exe = match autostart::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let action = args.get(1).map(String::as_str).unwrap_or("status");
    match action {
        "on" => match autostart::enable(&exe) {
            Ok(()) => {
                println!("已开启开机自启动：{}", exe.display());
                if autostart::is_enabled(&exe) {
                    0
                } else {
                    eprintln!("写入后校验失败：启动项内容与当前程序不一致");
                    1
                }
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        },
        "off" => match autostart::disable() {
            Ok(()) => {
                println!("已关闭开机自启动");
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        },
        "status" => {
            match autostart::query() {
                Ok(Some(value)) => {
                    let current = autostart::same_target(&value, &exe);
                    println!(
                        "已开启：{value}（{}）",
                        if current {
                            "指向当前程序"
                        } else {
                            "不是当前程序路径"
                        }
                    );
                }
                Ok(None) => println!("未开启"),
                Err(e) => {
                    println!("查询失败：{e}");
                    return 1;
                }
            }
            0
        }
        other => {
            eprintln!("未知子命令：{other}（可用 on / off / status）");
            2
        }
    }
}

/// 生成 `--check` 的诊断文本。
fn diagnostics() -> String {
    let mut out = String::new();
    let store = ConfigStore::discover();
    let load = store.load();
    let secrets = store.load_secrets();
    let registry = PluginRegistry::load(&store.plugins_dir());

    out.push_str(&format!("quicker-panel {VERSION}\n"));
    out.push_str(&format!("配置目录：{}\n", store.root().display()));
    out.push_str(&format!(
        "配置版本：{} · 动作 {} 个 · 4×4 网格 · 主题 {} · 长按 {} ms\n",
        load.config.version,
        load.config.actions.len(),
        load.config.settings.theme.label(),
        load.config.settings.long_press_ms
    ));
    for (i, action) in load.config.actions.iter().enumerate() {
        let steps: Vec<String> = action
            .steps
            .iter()
            .map(|s| format!("{}×{}", s.plugin, s.delay_ms))
            .collect();
        out.push_str(&format!(
            "  {:>2}. {} [{}] 步骤 {}：{}\n",
            i + 1,
            action.name,
            action.icon.key(),
            action.steps.len(),
            steps.join(", ")
        ));
    }
    if let Some(notice) = &load.notice {
        out.push_str(&format!("配置提示：{notice}\n"));
    }
    out.push_str(&format!(
        "插件：共 {} 个（警告 {} 条）\n",
        registry.all().len(),
        registry.warnings().len()
    ));
    for plugin in registry.all() {
        out.push_str(&format!(
            "  - {}（{}）：{} 个参数\n",
            plugin.id(),
            plugin.name(),
            plugin.params().len()
        ));
    }
    for warning in registry.warnings() {
        out.push_str(&format!("  ! {warning}\n"));
    }
    out.push_str(&format!(
        "DeepSeek Key：{}\n",
        if resolve_api_key(&secrets).is_some() {
            "已配置"
        } else {
            "未配置"
        }
    ));
    out.push_str(&format!(
        "DeepSeek 模型：{} @ {}\n",
        load.config.settings.deepseek.model,
        load.config.settings.deepseek.endpoint()
    ));
    let autostart_text = match autostart::current_exe() {
        Ok(exe) => match autostart::query() {
            Ok(Some(value)) if autostart::same_target(&value, &exe) => format!("已开启（{value}）"),
            Ok(Some(value)) => format!("已开启，但指向其他程序：{value}"),
            Ok(None) => "未开启".to_owned(),
            Err(e) => format!("查询失败：{e}"),
        },
        Err(e) => format!("无法获取程序路径：{e}"),
    };
    out.push_str(&format!("开机自启动：{autostart_text}\n"));
    out
}
