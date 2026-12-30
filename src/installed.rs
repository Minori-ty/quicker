//! 扫描本机已安装的软件（开始菜单快捷方式 + 注册表卸载项）。
//!
//! Windows 下通过系统 PowerShell 一次性枚举：先扫描当前用户与所有用户的开始菜单
//! `Programs` 目录下的 `.lnk`（经 `WScript.Shell` 解析目标），再读取注册表 Uninstall
//! 项的 `DisplayName` / `DisplayIcon`；只保留真实存在的 `.exe`，按路径去重（开始菜单优先），
//! 结果按名称排序。名称与路径都以 UTF-8 的 base64 文本输出，避免控制台代码页导致中文乱码。

use std::path::PathBuf;
use std::time::Duration;

use crate::error::InstalledError;
use crate::ps::{run_script, PsError};

/// 扫描超时（注册表 + 大量快捷方式时 PowerShell 可能较慢）。
pub const SCAN_TIMEOUT: Duration = Duration::from_secs(12);

/// 最多返回的软件数量（防止极端环境下列表过长拖慢界面）。
pub const MAX_APPS: usize = 300;

/// PowerShell 扫描脚本：输出若干行 `base64(名称)\tbase64(exe 路径)`。
const PS_SCRIPT: &str = r#"
$ErrorActionPreference = 'SilentlyContinue'
$shell = New-Object -ComObject WScript.Shell
$seen = @{}
$lines = New-Object System.Collections.ArrayList
$skipLeaf = @('explorer.exe', 'unins000.exe', 'uninst.exe', 'uninstall.exe', 'setup.exe', 'update.exe', 'updater.exe')
function Add-App([string]$name, [string]$path) {
    if ([string]::IsNullOrWhiteSpace($name) -or [string]::IsNullOrWhiteSpace($path)) { return }
    $p = $path.Trim().Trim('"')
    if (-not $p.ToLowerInvariant().EndsWith('.exe')) { return }
    $leaf = [System.IO.Path]::GetFileName($p).ToLowerInvariant()
    if ($skipLeaf -contains $leaf) { return }
    if ($leaf.StartsWith('unins') -or $leaf.StartsWith('uninst')) { return }
    if (-not (Test-Path -LiteralPath $p -PathType Leaf)) { return }
    $key = $p.ToLowerInvariant()
    if ($seen.ContainsKey($key)) { return }
    $seen[$key] = $true
    $n = ($name -replace '\s+', ' ').Trim()
    if ($n.Length -eq 0) { $n = [System.IO.Path]::GetFileNameWithoutExtension($p) }
    $bName = [Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes($n))
    $bPath = [Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes($p))
    [void]$lines.Add($bName + "`t" + $bPath)
}
$dirs = @()
try {
    $sm = [Environment]::GetFolderPath('StartMenu')
    if ($sm) { $dirs += (Join-Path $sm 'Programs') }
    $csm = [Environment]::GetFolderPath('CommonStartMenu')
    if ($csm) { $dirs += (Join-Path $csm 'Programs') }
} catch { }
foreach ($dir in $dirs) {
    if (-not (Test-Path -LiteralPath $dir)) { continue }
    Get-ChildItem -LiteralPath $dir -Recurse -Filter '*.lnk' | ForEach-Object {
        try {
            $sc = $shell.CreateShortcut($_.FullName)
            $name = [System.IO.Path]::GetFileNameWithoutExtension($_.Name)
            Add-App $name $sc.TargetPath
        } catch { }
    }
}
$regRoots = @(
    'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*',
    'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*',
    'HKCU:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*'
)
foreach ($root in $regRoots) {
    Get-ItemProperty -Path $root | ForEach-Object {
        $name = $_.DisplayName
        $icon = $_.DisplayIcon
        if (-not $name -or -not $icon) { return }
        if ($name -match '卸载|Uninstall|Update|更新') { return }
        $p = ($icon -split ',')[0].Trim().Trim('"')
        Add-App $name $p
    }
}
$lines | Sort-Object
"#;

/// 一个已安装的软件条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledApp {
    /// 显示名称（开始菜单快捷方式名或注册表显示名）。
    pub name: String,
    /// 可执行文件完整路径（真实存在的 `.exe`）。
    pub path: PathBuf,
}

/// 扫描本机已安装的软件（开始菜单快捷方式 + 注册表卸载项，按 exe 路径去重、按名称排序）。
///
/// # Errors
///
/// 非 Windows 平台返回 [`InstalledError::Unsupported`]；扫描进程启动失败 / 超时 /
/// 输出异常时返回对应错误。
pub fn list_installed_apps() -> Result<Vec<InstalledApp>, InstalledError> {
    let output = run_script(PS_SCRIPT, &[], SCAN_TIMEOUT).map_err(|e| match e {
        PsError::Unsupported => InstalledError::Unsupported,
        PsError::Spawn(io_err) => InstalledError::Spawn(io_err),
        PsError::Timeout => InstalledError::Timeout,
    })?;
    if !output.success {
        let reason = output
            .stderr
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map_or_else(|| format!("退出码 {:?}", output.exit_code), str::to_owned);
        return Err(InstalledError::BadData(format!("扫描进程失败：{reason}")));
    }
    Ok(parse_apps_output(&output.stdout))
}

fn decode_text(field: &str) -> Option<String> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(field.trim().as_bytes())
        .ok()?;
    String::from_utf8(bytes).ok()
}

/// 解析扫描输出（每行 `base64(名称)\tbase64(路径)`），跳过坏行，按路径去重、按名称排序。
fn parse_apps_output(stdout: &str) -> Vec<InstalledApp> {
    let mut apps: Vec<InstalledApp> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((name_field, path_field)) = line.split_once('\t') else {
            continue;
        };
        let (Some(name), Some(path)) = (decode_text(name_field), decode_text(path_field)) else {
            continue;
        };
        let name = name.trim();
        let path = path.trim();
        if name.is_empty() || path.is_empty() {
            continue;
        }
        let key = path.to_lowercase();
        if !seen.insert(key) {
            continue;
        }
        apps.push(InstalledApp {
            name: name.to_owned(),
            path: PathBuf::from(path),
        });
        if apps.len() >= MAX_APPS {
            break;
        }
    }
    apps.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.path.cmp(&b.path))
    });
    apps
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b64(text: &str) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(text.as_bytes())
    }

    fn line(name: &str, path: &str) -> String {
        format!("{}\t{}", b64(name), b64(path))
    }

    #[test]
    fn parses_dedups_and_sorts_apps() {
        let stdout = [
            line("微信", r"D:\Apps\WeChat\WeChat.exe"),
            line("QQ", r"D:\software\NTQQ\QQ.exe"),
            // 同一路径（大小写不同）只保留第一条
            line("腾讯QQ", r"d:\SOFTWARE\NTQQ\qq.exe"),
            "坏行没有制表符".to_owned(),
            format!("{}\t!!!", b64("坏路径")),
            format!("{}\t{}", b64("  "), b64(r"C:\a.exe")),
            String::new(),
            line("计算器", r"C:\Windows\System32\calc.exe"),
        ]
        .join("\n");
        let apps = parse_apps_output(&stdout);
        let names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, vec!["QQ", "微信", "计算器"], "按名称排序且路径去重");
        assert_eq!(apps[0].path, PathBuf::from(r"D:\software\NTQQ\QQ.exe"));
        assert_eq!(apps[1].name, "微信");
    }

    #[test]
    fn empty_output_gives_empty_list() {
        assert!(parse_apps_output("").is_empty());
        assert!(parse_apps_output("\n\n").is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn scans_real_installed_apps_when_available() {
        match list_installed_apps() {
            Ok(apps) => {
                let mut seen = std::collections::BTreeSet::new();
                for app in &apps {
                    assert!(!app.name.trim().is_empty());
                    assert!(app.path.is_file(), "路径应真实存在：{}", app.path.display());
                    let ext = app
                        .path
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(str::to_ascii_lowercase);
                    assert_eq!(
                        ext.as_deref(),
                        Some("exe"),
                        "只应包含 exe：{}",
                        app.path.display()
                    );
                    assert!(
                        seen.insert(app.path.to_string_lossy().to_lowercase()),
                        "exe 路径不应重复：{}",
                        app.path.display()
                    );
                }
                assert!(apps.len() <= MAX_APPS);
                eprintln!("扫描到 {} 个已安装软件", apps.len());
            }
            // 极少数精简系统没有 PowerShell / COM：不因环境差异让测试失败
            Err(InstalledError::Spawn(_)) | Err(InstalledError::Unsupported) => {}
            Err(other) => panic!("扫描已安装软件失败：{other}"),
        }
    }
}
