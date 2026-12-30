//! 单实例控制：重复启动 exe 时不再开第二个程序，而是通知已运行的实例打开管理面板。
//!
//! 全部用安全 Rust 实现（`std::fs` 文件锁 + `std::net::UdpSocket`）：
//! - 配置目录下的 `instance.lock` 由首个实例用独占文件锁（`File::try_lock`）持有到进程结束；
//! - 首个实例绑定 `127.0.0.1` 的临时 UDP 端口，把端口写进 `instance.port`，后台线程监听
//!   `OPEN_MANAGER` 数据报并回调应用；
//! - 后来的实例拿不到锁 → 读取端口发一条数据报 → 直接退出。
//!
//! 锁文件只做互斥不写内容（Windows 的文件锁是强制的，别的进程读不了被锁文件），
//! 端口单独放在不锁的 `instance.port` 里。锁在进程退出（包括崩溃）时由系统自动释放。

use std::fs::{self, File, OpenOptions};
use std::net::{SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

/// 后启动的实例发给首个实例的指令。
const OPEN_MANAGER_CMD: &[u8] = b"OPEN_MANAGER";

/// 锁文件名（位于配置根目录）。
const LOCK_FILE: &str = "instance.lock";
/// 首个实例监听的端口文件名（位于配置根目录）。
const PORT_FILE: &str = "instance.port";

/// 启动判定结果。
pub enum InstanceRole {
    /// 本进程是唯一实例，拿到监听句柄（交给 [`PrimaryInstance::start_listener`]）。
    Primary(PrimaryInstance),
    /// 已有实例在运行：已经通知它打开管理面板，本进程应直接退出。
    Secondary,
}

/// 首个实例持有的锁与监听端口；`start_listener` 之后锁一直由监听线程持有。
pub struct PrimaryInstance {
    lock_file: Option<File>,
    socket: Option<UdpSocket>,
}

impl PrimaryInstance {
    /// 在后台线程监听后续实例的「打开管理面板」请求；收到后调用 `on_open_manager`。
    ///
    /// 监听线程存活期间一直持有文件锁（进程退出时自动释放）。没有可用锁 / 端口时直接返回。
    pub fn start_listener(self, on_open_manager: impl Fn() + Send + 'static) {
        let PrimaryInstance { lock_file, socket } = self;
        let Some(socket) = socket else {
            return;
        };
        let spawned = thread::Builder::new()
            .name("quicker-single".to_owned())
            .spawn(move || {
                // 把锁带进线程：只要监听线程活着，别的进程就抢不到锁
                let _lock_guard = lock_file;
                let mut buf = [0u8; 64];
                loop {
                    match socket.recv_from(&mut buf) {
                        Ok((n, _)) => {
                            if &buf[..n] == OPEN_MANAGER_CMD {
                                log::info!("收到重复启动通知，交给界面线程打开管理面板");
                                on_open_manager();
                            }
                        }
                        Err(e) => {
                            log::debug!("单实例监听出错：{e}");
                            thread::sleep(Duration::from_millis(200));
                        }
                    }
                }
            });
        if let Err(e) = spawned {
            log::warn!("无法启动单实例监听线程：{e}");
        }
    }
}

/// 尝试成为唯一实例；若已有实例在运行则通知它打开管理面板并返回 [`InstanceRole::Secondary`]。
///
/// 单实例检测自身出错（例如配置目录不可写）时只记警告并按「首个实例」继续，不阻止程序启动。
pub fn acquire(root: &Path) -> InstanceRole {
    match try_acquire(root) {
        Ok(Some(primary)) => InstanceRole::Primary(primary),
        Ok(None) => InstanceRole::Secondary,
        Err(e) => {
            log::warn!("单实例检测失败，按首个实例继续：{e}");
            InstanceRole::Primary(PrimaryInstance {
                lock_file: None,
                socket: None,
            })
        }
    }
}

/// 返回 `Ok(Some(primary))` 表示拿到锁；`Ok(None)` 表示已有实例且已通知它。
fn try_acquire(root: &Path) -> std::io::Result<Option<PrimaryInstance>> {
    if let Err(e) = fs::create_dir_all(root) {
        log::debug!("创建配置目录失败（{}）：{e}", root.display());
    }
    let lock_path = root.join(LOCK_FILE);
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)?;
    match lock_file.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => {
            notify_primary(root);
            return Ok(None);
        }
        Err(fs::TryLockError::Error(e)) => return Err(e),
    }

    // 成为首个实例：绑定临时 UDP 端口并写入 instance.port（重试几次防端口文件短暂被占）
    let socket = UdpSocket::bind("127.0.0.1:0")?;
    let port = socket.local_addr()?.port();
    write_port_file(root, port)?;
    Ok(Some(PrimaryInstance {
        lock_file: Some(lock_file),
        socket: Some(socket),
    }))
}

/// 写入端口文件（先写临时文件再改名，避免后来者读到半截内容）。
fn write_port_file(root: &Path, port: u16) -> std::io::Result<()> {
    let path = root.join(PORT_FILE);
    let tmp = root.join(format!("{PORT_FILE}.tmp"));
    fs::write(&tmp, format!("{port}\n"))?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

/// 读取首个实例的端口并发送「打开管理面板」数据报。
///
/// 首个实例刚拿到锁、还没来得及写端口文件时，短暂重试几次。
fn notify_primary(root: &Path) {
    let path: PathBuf = root.join(PORT_FILE);
    let deadline = Instant::now() + Duration::from_millis(800);
    let mut told = false;
    while !told && Instant::now() < deadline {
        match read_port(&path) {
            Some(port) => {
                match UdpSocket::bind("127.0.0.1:0").and_then(|s| {
                    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
                    s.send_to(OPEN_MANAGER_CMD, addr).map(|_| ())
                }) {
                    Ok(()) => told = true,
                    Err(e) => log::debug!("通知已运行实例失败：{e}"),
                }
            }
            None => thread::sleep(Duration::from_millis(40)),
        }
    }
    if !told {
        log::warn!("已有实例在运行，但未能通知它打开管理面板");
    }
}

/// 从端口文件内容解析端口（取第一行数字，范围 1..=65535）。
fn parse_port(text: &str) -> Option<u16> {
    text.lines()
        .next()?
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|p| *p != 0)
}

fn read_port(path: &Path) -> Option<u16> {
    let text = fs::read_to_string(path).ok()?;
    parse_port(&text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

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
    fn parses_port_lines() {
        assert_eq!(parse_port("47823\n"), Some(47823));
        assert_eq!(parse_port(" 1234 "), Some(1234));
        assert_eq!(parse_port("0\n"), None);
        assert_eq!(parse_port("abc\n"), None);
        assert_eq!(parse_port(""), None);
        assert_eq!(parse_port("70000"), None);
    }

    #[test]
    fn second_instance_signals_first_and_exits() {
        let root = temp_root("signal");
        let InstanceRole::Primary(primary) = acquire(&root) else {
            panic!("首次启动应成为主实例");
        };
        assert!(root.join(LOCK_FILE).exists());
        let port = read_port(&root.join(PORT_FILE)).expect("应写入监听端口");
        assert_ne!(port, 0);

        let (tx, rx) = mpsc::channel::<()>();
        primary.start_listener(move || {
            let _ = tx.send(());
        });

        // 第二次启动：拿不到锁，向首个实例发通知后返回 Secondary
        match acquire(&root) {
            InstanceRole::Secondary => {}
            InstanceRole::Primary(_) => panic!("第二次启动应判定为已有实例"),
        }
        rx.recv_timeout(Duration::from_secs(3))
            .expect("首个实例应收到「打开管理面板」通知");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn stale_garbage_port_file_is_ignored() {
        let root = temp_root("garbage");
        fs::write(root.join(PORT_FILE), "not-a-port\n").expect("写入坏端口文件");
        assert_eq!(read_port(&root.join(PORT_FILE)), None);
        let _ = fs::remove_dir_all(&root);
    }
}
