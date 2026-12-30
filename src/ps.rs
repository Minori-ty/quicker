//! Windows PowerShell 辅助：以 `-EncodedCommand` 方式运行只读脚本并读取文本输出。
//!
//! 仅用于图标提取（[`crate::icon`]）与已安装软件扫描（[`crate::installed`]）。
//! 脚本经 base64(UTF-16LE) 编码后传入，彻底避开命令行转义与中文编码问题；
//! 本模块只调用 [`std::process::Command`]，不接触 FFI / `unsafe`。

use std::ffi::OsStr;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// 一次脚本运行的结果（进程已退出）。
#[derive(Debug, Clone)]
pub struct PsOutput {
    /// 标准输出文本。
    pub stdout: String,
    /// 标准错误文本。
    pub stderr: String,
    /// 退出码是否表示成功。
    pub success: bool,
    /// 进程退出码（被终止时为 `None`）。
    pub exit_code: Option<i32>,
}

/// 运行脚本失败的原因（尚未看脚本自身输出）。
#[derive(Debug)]
pub enum PsError {
    /// 当前系统没有 Windows PowerShell（只在非 Windows 平台构造）。
    #[cfg_attr(windows, allow(dead_code))]
    Unsupported,
    /// 无法启动 `powershell.exe` 或等待其退出时失败。
    Spawn(std::io::Error),
    /// 超过超时时间，进程已被终止。
    Timeout,
}

/// 把脚本编码为 `-EncodedCommand` 要求的 base64(UTF-16LE) 文本。
fn encode_command(script: &str) -> String {
    use base64::Engine as _;
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64::engine::general_purpose::STANDARD.encode(utf16)
}

/// 运行一段 PowerShell 脚本并等待其结束。
///
/// `envs` 作为环境变量传给子进程（用于安全地传递路径，避免命令行转义问题）。
/// 超过 `timeout` 仍未结束会终止进程并返回 [`PsError::Timeout`]。
///
/// # Errors
///
/// 非 Windows 平台返回 [`PsError::Unsupported`]；启动进程失败或等待出错返回 [`PsError::Spawn`]；
/// 超时返回 [`PsError::Timeout`]。
#[cfg(windows)]
pub fn run_script(
    script: &str,
    envs: &[(&str, &OsStr)],
    timeout: Duration,
) -> Result<PsOutput, PsError> {
    use std::io::Read as _;
    use std::os::windows::process::CommandExt as _;

    // 本程序是 GUI 进程（windows 子系统），直接启动控制台程序（powershell.exe）会弹出黑色终端窗口；
    // CREATE_NO_WINDOW 让它不创建控制台窗口，避免选择程序后终端一闪而过。
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let mut command = Command::new("powershell.exe");
    command.creation_flags(CREATE_NO_WINDOW);
    command.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-EncodedCommand",
        &encode_command(script),
    ]);
    for (key, value) in envs {
        command.env(key, value);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(PsError::Spawn)?;

    // 在等待进程退出的同时用两个线程持续读取 stdout / stderr：
    // 扫描已安装软件时输出包含所有图标数据（可达数百 KB），如果等进程退出后再读，
    // 子进程会因管道缓冲区写满而阻塞，双方互相等待直到超时。
    let stdout_reader = {
        let mut pipe = child.stdout.take();
        std::thread::spawn(move || {
            let mut buf = String::new();
            if let Some(pipe) = pipe.as_mut() {
                if let Err(e) = pipe.read_to_string(&mut buf) {
                    log::debug!("读取 PowerShell 标准输出失败：{e}");
                }
            }
            buf
        })
    };
    let stderr_reader = {
        let mut pipe = child.stderr.take();
        std::thread::spawn(move || {
            let mut buf = String::new();
            if let Some(pipe) = pipe.as_mut() {
                if let Err(e) = pipe.read_to_string(&mut buf) {
                    log::debug!("读取 PowerShell 标准错误失败：{e}");
                }
            }
            buf
        })
    };

    let started = Instant::now();
    let wait_result: Result<(), PsError> = loop {
        match child.try_wait() {
            Ok(Some(_)) => break Ok(()),
            Ok(None) => {
                if started.elapsed() > timeout {
                    stop_child(&mut child);
                    break Err(PsError::Timeout);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                stop_child(&mut child);
                break Err(PsError::Spawn(e));
            }
        }
    };
    let stdout = match stdout_reader.join() {
        Ok(text) => text,
        Err(_) => {
            log::warn!("读取 PowerShell 标准输出的线程异常结束");
            String::new()
        }
    };
    let stderr = match stderr_reader.join() {
        Ok(text) => text,
        Err(_) => {
            log::warn!("读取 PowerShell 标准错误的线程异常结束");
            String::new()
        }
    };
    wait_result?;
    let status = child.wait().map_err(PsError::Spawn)?;
    Ok(PsOutput {
        stdout,
        stderr,
        success: status.success(),
        exit_code: status.code(),
    })
}

/// 非 Windows 平台没有 PowerShell，直接返回不支持。
///
/// # Errors
///
/// 总是返回 [`PsError::Unsupported`]。
#[cfg(not(windows))]
pub fn run_script(
    _script: &str,
    _envs: &[(&str, &OsStr)],
    _timeout: Duration,
) -> Result<PsOutput, PsError> {
    Err(PsError::Unsupported)
}

#[cfg(windows)]
fn stop_child(child: &mut std::process::Child) {
    if let Err(e) = child.kill() {
        log::debug!("终止 PowerShell 进程失败：{e}");
    }
    if let Err(e) = child.wait() {
        log::debug!("等待 PowerShell 进程退出失败：{e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoded_command_is_base64_of_utf16le() {
        let encoded = encode_command("abc");
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .expect("合法 base64");
        assert_eq!(bytes, vec![b'a', 0, b'b', 0, b'c', 0]);
    }

    #[cfg(windows)]
    #[test]
    fn runs_script_and_reports_status() {
        let out = run_script("Write-Output 'hi'", &[], Duration::from_secs(10)).expect("应能运行");
        assert!(out.success, "{out:?}");
        assert!(out.stdout.contains("hi"), "{out:?}");
        assert_eq!(out.exit_code, Some(0));
    }
}
