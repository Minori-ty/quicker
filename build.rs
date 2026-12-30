//! 构建脚本：在 Windows 上把 `assets/icon.ico` 编译进可执行文件资源，
//! 让资源管理器里的 exe、任务栏与 Alt+Tab 都显示应用 Logo。

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // winresource 依赖环境变量 RC_PATH 定位资源编译器；在部分环境里它自动探测失败，
    // 这里主动在 Windows SDK 目录中查找 rc.exe 并注入。
    if let Some(rc) = find_rc_exe() {
        std::env::set_var("RC_PATH", &rc);
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/icon.ico");
    if let Err(e) = res.compile() {
        // 图标只是外观增强：资源编译器不可用时不让整个构建失败
        println!("cargo:warning=嵌入 exe 图标失败（不影响功能）：{e}");
    }
}

/// 在 Windows Kits 目录下查找 `rc.exe`（优先 x64，版本号新的优先）。
fn find_rc_exe() -> Option<PathBuf> {
    if let Some(rc) = std::env::var_os("RC_PATH") {
        let path = PathBuf::from(rc);
        if path.is_file() {
            return Some(path);
        }
    }
    let kits_root = std::env::var_os("ProgramFiles(x86)")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:/Program Files (x86)"));
    let bin_root = kits_root.join("Windows Kits").join("10").join("bin");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(&bin_root)
        .ok()?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.is_dir())
        .collect();
    versions.sort();
    versions.reverse();
    for version in versions {
        for arch in ["x64", "x86", "arm64"] {
            let candidate = version.join(arch).join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}
