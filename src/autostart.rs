//! 开机自启动：读写当前用户（HKCU）的 Windows 启动项。
//!
//! 位置：`HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 下的 `QuickerPanel` 值
//! （`REG_SZ`，数据为带双引号的当前 exe 绝对路径并附带 [`STARTUP_FLAG`]，允许路径含空格）。
//! 开机自启动时程序以 `--startup` 静默启动：只驻留托盘并等待长按右键，不显示快捷面板或管理面板。
//!
//! 实现：通过 `winreg` 对注册表 API 的安全封装完成（本 crate 不出现 `unsafe`，
//! 也不启动外部进程）；只作用于当前用户，无需管理员权限。非 Windows 平台返回
//! [`AutostartError::Unsupported`]，程序其余功能不受影响。

use std::path::{Path, PathBuf};

use crate::error::AutostartError;

/// 启动项在 HKCU 下的子键路径。
pub const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// 启动项值名。
pub const VALUE_NAME: &str = "QuickerPanel";
/// 开机自启动时附加的命令行开关：静默启动（不显示任何窗口，只驻留托盘）。
pub const STARTUP_FLAG: &str = "--startup";

/// 生成写入启动项的命令行目标：带双引号的 exe 绝对路径 + [`STARTUP_FLAG`]。
///
/// # Examples
///
/// ```
/// use std::path::Path;
/// use quicker_panel::autostart::command_target;
/// let target = command_target(Path::new(r"D:\Tools\quicker panel\quicker-panel.exe"));
/// assert!(target.starts_with('"') && target.ends_with("--startup"));
/// assert!(target.contains("quicker-panel.exe"));
/// ```
#[must_use]
pub fn command_target(exe: &Path) -> String {
    format!("\"{}\" {STARTUP_FLAG}", exe.display())
}

/// 把注册表里登记的命令行拆成（exe 路径, 附加参数是否只有 `--startup`）。
fn split_target(registered: &str) -> (&str, bool) {
    let trimmed = registered.trim();
    let (path, tail) = if let Some(rest) = trimmed.strip_prefix('"') {
        match rest.split_once('"') {
            Some((path, tail)) => (path, tail.trim()),
            None => (rest, ""),
        }
    } else if let Some((path, tail)) = trimmed.split_once(' ') {
        (path.trim(), tail.trim())
    } else {
        (trimmed, "")
    };
    let only_startup = tail.is_empty() || tail == STARTUP_FLAG;
    (path.trim(), only_startup)
}

/// 注册表里登记的命令行是否带 [`STARTUP_FLAG`]。
#[must_use]
pub fn has_startup_flag(registered: &str) -> bool {
    split_target(registered).1 && registered.contains(STARTUP_FLAG)
}

/// 比较注册表里登记的数据与给定 exe 路径是否指向同一个程序。
///
/// 允许路径带或不带双引号，也允许旧版本只写路径、新版本附带 `--startup`；
/// 附带其他未知参数（如 `--hidden`）不算指向同一启动目标。
///
/// # Examples
///
/// ```
/// use std::path::Path;
/// use quicker_panel::autostart::same_target;
/// assert!(same_target("\"C:\\App\\quicker.exe\"", Path::new(r"c:\app\QUICKER.EXE")));
/// assert!(same_target("\"C:\\App\\quicker.exe\" --startup", Path::new(r"c:\app\QUICKER.EXE")));
/// assert!(!same_target("\"C:\\Other\\x.exe\"", Path::new(r"C:\App\quicker.exe")));
/// ```
#[must_use]
pub fn same_target(registered: &str, exe: &Path) -> bool {
    let (clean, only_startup) = split_target(registered);
    if !only_startup {
        return false;
    }
    let exe_text = exe.to_string_lossy();
    let exe_trimmed = exe_text.trim();
    clean.eq_ignore_ascii_case(exe_trimmed) || clean == exe_trimmed
}

/// 若自启动项指向当前 exe 但仍是旧格式（缺少 `--startup`），静默升级为静默启动命令。
///
/// 仅当自启动已开启且指向当前程序时生效；未开启、指向其他程序或已是新格式时不改动注册表。
pub fn ensure_current_command(exe: &Path) {
    let Ok(Some(value)) = query() else {
        return;
    };
    if same_target(&value, exe) && !has_startup_flag(&value) {
        match enable(exe) {
            Ok(()) => log::info!("已把开机自启动项升级为静默启动（{STARTUP_FLAG}）"),
            Err(e) => log::warn!("升级开机自启动项失败：{e}"),
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::{command_target, AutostartError, Path, RUN_SUBKEY, VALUE_NAME};
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, KEY_WRITE};
    use winreg::RegKey;

    /// 读取当前登记的命令行；未登记时返回 `Ok(None)`。
    pub fn query() -> Result<Option<String>, AutostartError> {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let key = match hkcu.open_subkey_with_flags(RUN_SUBKEY, KEY_READ) {
            Ok(key) => key,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(AutostartError::Registry(format!("打开启动项失败：{e}"))),
        };
        match key.get_value::<String, _>(VALUE_NAME) {
            Ok(value) => Ok(Some(value)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(AutostartError::Registry(format!("读取启动项失败：{e}"))),
        }
    }

    /// 写入启动项（已存在则覆盖，保证登记的 exe 路径是最新的）。
    pub fn enable(exe: &Path) -> Result<(), AutostartError> {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let (key, _) = hkcu
            .create_subkey_with_flags(RUN_SUBKEY, KEY_WRITE)
            .map_err(|e| AutostartError::Registry(format!("打开启动项失败：{e}")))?;
        key.set_value(VALUE_NAME, &command_target(exe))
            .map_err(|e| AutostartError::Registry(format!("写入启动项失败：{e}")))
    }

    /// 删除启动项（本来就不存在时视为成功）。
    pub fn disable() -> Result<(), AutostartError> {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let key = match hkcu.open_subkey_with_flags(RUN_SUBKEY, KEY_SET_VALUE) {
            Ok(key) => key,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(AutostartError::Registry(format!("打开启动项失败：{e}"))),
        };
        match key.delete_value(VALUE_NAME) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(AutostartError::Registry(format!("删除启动项失败：{e}"))),
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{AutostartError, Path};

    /// 非 Windows 平台不支持。
    pub fn query() -> Result<Option<String>, AutostartError> {
        Err(AutostartError::Unsupported)
    }

    /// 非 Windows 平台不支持。
    pub fn enable(_exe: &Path) -> Result<(), AutostartError> {
        Err(AutostartError::Unsupported)
    }

    /// 非 Windows 平台不支持。
    pub fn disable() -> Result<(), AutostartError> {
        Err(AutostartError::Unsupported)
    }
}

/// 读取当前登记的自启动命令行；未登记时返回 `Ok(None)`。
///
/// # Errors
///
/// 读取注册表失败时返回 [`AutostartError::Registry`]；非 Windows 平台返回
/// [`AutostartError::Unsupported`]。
pub fn query() -> Result<Option<String>, AutostartError> {
    imp::query()
}

/// 判断当前是否已把 `exe` 登记为开机自启动（查询失败按未开启处理）。
#[must_use]
pub fn is_enabled(exe: &Path) -> bool {
    matches!(query(), Ok(Some(data)) if same_target(&data, exe))
}

/// 开启开机自启动：把 `exe` 写入当前用户启动项。
///
/// # Errors
///
/// 写入注册表失败时返回 [`AutostartError::Registry`]；非 Windows 平台返回
/// [`AutostartError::Unsupported`]。
pub fn enable(exe: &Path) -> Result<(), AutostartError> {
    imp::enable(exe)
}

/// 关闭开机自启动：删除当前用户启动项（不存在时视为成功）。
///
/// # Errors
///
/// 删除注册表值失败时返回 [`AutostartError::Registry`]；非 Windows 平台返回
/// [`AutostartError::Unsupported`]。
pub fn disable() -> Result<(), AutostartError> {
    imp::disable()
}

/// 当前可执行文件路径。
///
/// # Errors
///
/// 无法获取自身路径时返回 [`AutostartError::ExePath`]。
pub fn current_exe() -> Result<PathBuf, AutostartError> {
    std::env::current_exe().map_err(|e| AutostartError::ExePath(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_target_quotes_path_and_appends_startup_flag() {
        assert_eq!(
            command_target(Path::new(r"D:\Tools\quicker panel\quicker-panel.exe")),
            "\"D:\\Tools\\quicker panel\\quicker-panel.exe\" --startup"
        );
        assert_eq!(
            command_target(Path::new(r"C:\a.exe")),
            "\"C:\\a.exe\" --startup"
        );
    }

    #[test]
    fn same_target_ignores_quotes_whitespace_case_and_accepts_startup_flag() {
        let exe = Path::new(r"C:\Apps\Quicker\quicker-panel.exe");
        assert!(same_target("\"C:\\Apps\\Quicker\\quicker-panel.exe\"", exe));
        assert!(same_target(
            "\"C:\\Apps\\Quicker\\quicker-panel.exe\" --startup",
            exe
        ));
        assert!(same_target("  c:\\apps\\quicker\\QUICKER-PANEL.EXE  ", exe));
        assert!(same_target("C:\\Apps\\Quicker\\quicker-panel.exe", exe));
        assert!(same_target(
            "C:\\Apps\\Quicker\\quicker-panel.exe --startup",
            exe
        ));
        assert!(!same_target(
            "\"C:\\Apps\\Quicker\\quicker-panel.exe\" --hidden",
            exe
        ));
        assert!(!same_target("", exe));
        assert!(!same_target("\"C:\\Other\\quicker-panel.exe\"", exe));
        assert!(!same_target(
            "\"C:\\Other\\quicker-panel.exe\" --startup",
            exe
        ));
    }

    #[test]
    fn startup_flag_detection_distinguishes_legacy_entry() {
        assert!(has_startup_flag(
            "\"C:\\Apps\\quicker-panel.exe\" --startup"
        ));
        assert!(!has_startup_flag("\"C:\\Apps\\quicker-panel.exe\""));
        assert!(!has_startup_flag("C:\\Apps\\quicker-panel.exe"));
        assert!(STARTUP_FLAG.starts_with("--"));
    }

    #[test]
    fn query_on_unregistered_exe_is_false_and_never_panics() {
        // 只读查询：不对注册表做任何修改
        let exe = Path::new(r"C:\definitely\not\registered\quicker-panel.exe");
        assert!(!is_enabled(exe));
        // query() 在不支持/异常时要么 Ok(Some/None) 要么 Err，不能 panic
        if let Ok(Some(data)) = query() {
            assert!(!data.is_empty());
        }
    }
}
