//! 单实例控制：重复启动 exe 时不再开第二个程序，也不弹出管理面板，后启动的进程直接静默退出。
//!
//! 全部用安全 Rust 实现（`std::fs` 文件锁）：
//! - 配置目录下的 `instance.lock` 由首个实例用独占文件锁（`File::try_lock`）持有到进程结束；
//! - 后来的实例拿不到锁 → 记一条日志后直接退出，不创建窗口、不发通知、不打扰已运行的实例；
//! - 锁在进程退出（包括崩溃）时由系统自动释放。
//!
//! 锁文件只做互斥不写内容（Windows 的文件锁是强制的，别的进程读不了被锁文件）。

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

/// 锁文件名（位于配置根目录）。
const LOCK_FILE: &str = "instance.lock";

/// 旧版本用来通知首个实例打开管理面板的端口文件（新版本不再使用，拿到锁时顺手清理）。
const LEGACY_PORT_FILE: &str = "instance.port";

/// 启动判定结果。
pub enum InstanceRole {
    /// 本进程是唯一实例，持有文件锁直到进程结束。
    Primary(PrimaryInstance),
    /// 已有实例在运行：本进程应直接静默退出。
    Secondary,
}

/// 首个实例持有的文件锁；存活期间一直持有，进程退出时由系统自动释放。
#[derive(Debug)]
pub struct PrimaryInstance {
    _lock_file: Option<File>,
}

impl PrimaryInstance {
    /// 持有一个只用于占位、没有可用锁文件的实例（单实例检测自身失败时的兜底）。
    fn without_lock() -> Self {
        Self { _lock_file: None }
    }
}

/// 尝试成为唯一实例；若已有实例在运行则返回 [`InstanceRole::Secondary`]（调用方直接退出）。
///
/// 单实例检测自身出错（例如配置目录不可写）时只记警告并按「首个实例」继续，不阻止程序启动。
pub fn acquire(root: &Path) -> InstanceRole {
    match try_acquire(root) {
        Ok(Some(primary)) => InstanceRole::Primary(primary),
        Ok(None) => InstanceRole::Secondary,
        Err(e) => {
            log::warn!("单实例检测失败，按首个实例继续：{e}");
            InstanceRole::Primary(PrimaryInstance::without_lock())
        }
    }
}

/// 返回 `Ok(Some(primary))` 表示拿到锁；`Ok(None)` 表示已有实例在运行。
fn try_acquire(root: &Path) -> std::io::Result<Option<PrimaryInstance>> {
    if let Err(e) = fs::create_dir_all(root) {
        log::debug!("创建配置目录失败（{}）：{e}", root.display());
    }
    let lock_path: PathBuf = root.join(LOCK_FILE);
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)?;
    match lock_file.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(None),
        Err(fs::TryLockError::Error(e)) => return Err(e),
    }

    // 首个实例：清理旧版本遗留的端口文件（新版本不再使用 UDP 通知）
    let legacy_port = root.join(LEGACY_PORT_FILE);
    if legacy_port.exists() {
        if let Err(e) = fs::remove_file(&legacy_port) {
            log::debug!("清理旧单实例端口文件失败：{e}");
        }
    }
    Ok(Some(PrimaryInstance {
        _lock_file: Some(lock_file),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "quicker-single-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("创建测试目录");
        dir
    }

    #[test]
    fn second_instance_is_rejected_while_lock_held() {
        let root = temp_root("lock");
        let first = match acquire(&root) {
            InstanceRole::Primary(primary) => primary,
            InstanceRole::Secondary => panic!("首次启动应成为主实例"),
        };
        assert!(root.join(LOCK_FILE).exists());
        assert!(matches!(acquire(&root), InstanceRole::Secondary));
        // 释放首个实例持有的锁后应能再次成为主实例
        drop(first);
        assert!(matches!(acquire(&root), InstanceRole::Primary(_)));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn primary_removes_legacy_port_file() {
        let root = temp_root("legacy-port");
        fs::write(root.join(LEGACY_PORT_FILE), "47823\n").expect("写入旧端口文件");
        assert!(matches!(acquire(&root), InstanceRole::Primary(_)));
        assert!(!root.join(LEGACY_PORT_FILE).exists(), "旧端口文件应被清理");
        let _ = fs::remove_dir_all(&root);
    }
}
