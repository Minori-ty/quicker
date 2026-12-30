//! 从 Windows 程序文件（`.exe` / `.lnk` 等）提取软件自带的图标。
//!
//! 实现方式：调用系统自带的 Windows PowerShell（.NET Framework 的 `System.Drawing`），
//! 通过 `Icon.ExtractAssociatedIcon` 读取关联图标，再用 `Bitmap.LockBits` 取出 32 位 BGRA 像素，
//! 以「宽 高 行跨度 + 十六进制像素」的文本格式输出，由本模块转换为 RGBA 并封装成
//! [`IconImage`]。整个流程不引入任何 `unsafe`，也不依赖额外的系统库或第三方解码器。
//!
//! 说明：PowerShell 冷启动约需几百毫秒，所以提取只在「新建打开软件动作」「编辑器里点
//! 使用软件图标」或启动时一次性补全图标时发生，结果随配置持久化，之后不再重复提取。

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::error::IconError;
use crate::model::{Action, IconImage};

/// 提取图标的超时时间。
pub const EXTRACT_TIMEOUT: Duration = Duration::from_secs(5);

/// PowerShell 提取脚本（仅 ASCII，避免命令行编码问题；以 `-EncodedCommand` 传入）。
const PS_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$src = $env:QUICKER_ICON_SOURCE
if ([string]::IsNullOrEmpty($src)) { throw 'missing QUICKER_ICON_SOURCE' }
if ($src.EndsWith('.lnk', [System.StringComparison]::OrdinalIgnoreCase)) {
    try {
        $shell = New-Object -ComObject WScript.Shell
        $target = $shell.CreateShortcut($src).TargetPath
        if ($target -and (Test-Path -LiteralPath $target -PathType Leaf)) { $src = $target }
    } catch { }
}
$icon = [System.Drawing.Icon]::ExtractAssociatedIcon($src)
if ($null -eq $icon) { throw 'no icon' }
$bmp = $icon.ToBitmap()
try {
    $w = $bmp.Width
    $h = $bmp.Height
    $rect = New-Object System.Drawing.Rectangle 0, 0, $w, $h
    $data = $bmp.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    try {
        $stride = $data.Stride
        $bytes = New-Object byte[] ($stride * $h)
        [System.Runtime.InteropServices.Marshal]::Copy($data.Scan0, $bytes, 0, $bytes.Length)
    } finally {
        $bmp.UnlockBits($data)
    }
    Write-Output "$w $h $stride"
    Write-Output ([System.BitConverter]::ToString($bytes).Replace('-', '').ToLowerInvariant())
} finally {
    $bmp.Dispose()
    $icon.Dispose()
}
"#;

/// 把 PowerShell 脚本编码为 `-EncodedCommand` 需要的 base64(UTF-16LE) 文本。
fn encode_ps_command(script: &str) -> String {
    use base64::Engine as _;
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64::engine::general_purpose::STANDARD.encode(utf16)
}

/// 解析十六进制文本为字节；长度为奇数或含非法字符时返回 `None`。
fn decode_hex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if text.is_empty() || !text.len().is_multiple_of(2) {
        return None;
    }
    let digit = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        out.push(digit(pair[0])? << 4 | digit(pair[1])?);
    }
    Some(out)
}

/// 把逐行存储的 BGRA 像素（可能带行填充）转换为紧凑的 RGBA8。
fn bgra_to_rgba(width: usize, height: usize, stride: usize, bytes: &[u8]) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || stride < width.checked_mul(4)? {
        return None;
    }
    let needed = stride.checked_mul(height)?;
    if bytes.len() < needed {
        return None;
    }
    let mut rgba = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        let row = &bytes[y * stride..y * stride + width * 4];
        for px in row.chunks_exact(4) {
            rgba.push(px[2]);
            rgba.push(px[1]);
            rgba.push(px[0]);
            rgba.push(px[3]);
        }
    }
    // 极少数老旧图标没有 alpha 通道，转换后全为 0；此时按不透明处理，避免图标完全不可见。
    if rgba.chunks_exact(4).all(|px| px[3] == 0) {
        for px in rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }
    Some(rgba)
}

/// 解析 PowerShell 脚本的输出（第一行 `宽 高 行跨度`，第二行 BGRA 十六进制）。
fn parse_ps_output(stdout: &str) -> Result<IconImage, IconError> {
    let mut lines = stdout.lines().map(str::trim).filter(|l| !l.is_empty());
    let header = lines
        .next()
        .ok_or_else(|| IconError::BadData("提取进程没有输出".to_owned()))?;
    let hex = lines
        .next()
        .ok_or_else(|| IconError::BadData("提取进程没有输出像素数据".to_owned()))?;
    let dims: Vec<usize> = header
        .split_whitespace()
        .map(|part| part.parse::<usize>())
        .collect::<Result<_, _>>()
        .map_err(|_| IconError::BadData(format!("无法解析图标尺寸：{header}")))?;
    let [width, height, stride] = dims.as_slice() else {
        return Err(IconError::BadData(format!(
            "图标尺寸字段数量不对：{header}"
        )));
    };
    let bytes = decode_hex(hex)
        .ok_or_else(|| IconError::BadData("图标像素不是合法的十六进制文本".to_owned()))?;
    let rgba = bgra_to_rgba(*width, *height, *stride, &bytes)
        .ok_or_else(|| IconError::BadData(format!("像素数据与尺寸不匹配：{header}")))?;
    let width = u16::try_from(*width).map_err(|_| IconError::BadData("图标过宽".to_owned()))?;
    let height = u16::try_from(*height).map_err(|_| IconError::BadData("图标过高".to_owned()))?;
    IconImage::from_rgba(width, height, &rgba)
        .ok_or_else(|| IconError::BadData(format!("图标尺寸不受支持：{width}×{height}")))
}

/// 从指定文件提取关联图标（Windows 下通过 PowerShell + System.Drawing，32×32 左右）。
///
/// # Errors
///
/// 文件不存在返回 [`IconError::NotFound`]；非 Windows 平台返回 [`IconError::Unsupported`]；
/// 提取进程启动失败、超时、文件无图标或输出异常时返回对应错误。
pub fn extract_file_icon(path: &Path) -> Result<IconImage, IconError> {
    if !path.is_file() {
        return Err(IconError::NotFound(path.display().to_string()));
    }
    #[cfg(windows)]
    {
        extract_on_windows(path)
    }
    #[cfg(not(windows))]
    {
        Err(IconError::Unsupported)
    }
}

#[cfg(windows)]
fn extract_on_windows(path: &Path) -> Result<IconImage, IconError> {
    use std::io::Read as _;

    let started = Instant::now();
    let mut child = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-EncodedCommand",
            &encode_ps_command(PS_SCRIPT),
        ])
        .env("QUICKER_ICON_SOURCE", path.as_os_str())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(IconError::Spawn)?;

    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if started.elapsed() > EXTRACT_TIMEOUT {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(IconError::Timeout);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(IconError::Spawn(e));
            }
        }
    }

    let mut stdout = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        let _ = pipe.read_to_string(&mut stdout);
    }
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_string(&mut stderr);
    }
    let status = child.wait().map_err(IconError::Spawn)?;
    if !status.success() {
        let reason = stderr
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map_or_else(|| format!("退出码 {:?}", status.code()), str::to_owned);
        return Err(IconError::BadData(format!("提取进程失败：{reason}")));
    }
    let image = parse_ps_output(&stdout)?;
    log::debug!(
        "已提取程序图标 {}×{}（{} ms）：{}",
        image.width,
        image.height,
        started.elapsed().as_millis(),
        path.display()
    );
    Ok(image)
}

/// 取动作里第一个「启动程序」步骤指向的路径（用于提取软件图标）。
#[must_use]
pub fn launch_target(action: &Action) -> Option<PathBuf> {
    action
        .steps
        .iter()
        .find(|step| step.plugin == "launch")
        .and_then(|step| step.params.get("path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

/// 若动作是「单步打开软件」（面板空白格直接新建的那种），返回目标程序路径。
#[must_use]
pub fn simple_launch_target(action: &Action) -> Option<PathBuf> {
    if action.steps.len() == 1 && action.steps[0].plugin == "launch" {
        launch_target(action)
    } else {
        None
    }
}

/// 为动作提取并附加目标程序自带的图标；失败时保持原图标不变并返回错误。
///
/// # Errors
///
/// 同 [`extract_file_icon`]。
pub fn attach_program_icon(action: &mut Action, path: &Path) -> Result<(), IconError> {
    let image = extract_file_icon(path)?;
    action.icon_image = Some(image);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Accent, IconId, Step};
    use serde_json::json;

    #[test]
    fn hex_decoding_handles_valid_and_invalid_input() {
        assert_eq!(decode_hex("00ff10Ab"), Some(vec![0x00, 0xff, 0x10, 0xab]));
        assert_eq!(decode_hex(" 0a0b "), Some(vec![10, 11]));
        assert_eq!(decode_hex(""), None);
        assert_eq!(decode_hex("abc"), None);
        assert_eq!(decode_hex("zz"), None);
    }

    #[test]
    fn bgra_rows_convert_to_rgba_with_stride_padding() {
        // 2×2，stride=12（每行末尾 4 字节填充）
        let mut bytes = Vec::new();
        // 第 0 行：像素 (B=1,G=2,R=3,A=4)、(B=5,G=6,R=7,A=8)，再补 4 字节
        bytes.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 0xEE, 0xEE, 0xEE, 0xEE]);
        // 第 1 行：像素 (9,10,11,12)、(13,14,15,16)，再补 4 字节
        bytes.extend_from_slice(&[9, 10, 11, 12, 13, 14, 15, 16, 0xEE, 0xEE, 0xEE, 0xEE]);
        let rgba = bgra_to_rgba(2, 2, 12, &bytes).expect("转换成功");
        assert_eq!(
            rgba,
            vec![3, 2, 1, 4, 7, 6, 5, 8, 11, 10, 9, 12, 15, 14, 13, 16]
        );

        // 全透明（旧图标无 alpha）时自动按不透明处理
        let opaque = bgra_to_rgba(1, 1, 4, &[10, 20, 30, 0]).expect("转换成功");
        assert_eq!(opaque, vec![30, 20, 10, 255]);

        // 非法参数
        assert!(bgra_to_rgba(0, 1, 4, &[0; 4]).is_none());
        assert!(
            bgra_to_rgba(2, 2, 4, &[0; 16]).is_none(),
            "stride 小于行字节数"
        );
        assert!(bgra_to_rgba(2, 2, 8, &[0; 8]).is_none(), "数据不足");
    }

    #[test]
    fn ps_output_parses_into_icon_image() {
        // 4×4 图标（满足最小边长 4）：每像素 BGRA 4 字节，stride = 16
        let mut hex = String::new();
        let mut expected_rgba = Vec::new();
        for i in 0..16u8 {
            let (b, g, r, a) = (
                i.wrapping_mul(4),
                i.wrapping_mul(4) + 1,
                i.wrapping_mul(4) + 2,
                255,
            );
            hex.push_str(&format!("{b:02x}{g:02x}{r:02x}{a:02x}"));
            expected_rgba.extend_from_slice(&[r, g, b, a]);
        }
        let stdout = format!("4 4 16\n{hex}\n");
        let image = parse_ps_output(&stdout).expect("解析成功");
        assert_eq!((image.width, image.height), (4, 4));
        assert_eq!(image.decode().expect("解码成功"), expected_rgba);

        assert!(parse_ps_output("").is_err());
        assert!(parse_ps_output("4 4 16\n").is_err());
        assert!(parse_ps_output("x y z\n00").is_err());
        assert!(parse_ps_output("4 4 16\nzz").is_err());
        assert!(parse_ps_output("4 4 8\n00000000").is_err());
        assert!(
            parse_ps_output("2 2 8\n00000000").is_err(),
            "小于最小边长应拒绝"
        );
    }

    #[test]
    fn encoded_command_is_non_empty_base64_of_utf16() {
        let encoded = encode_ps_command("abc");
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .expect("合法 base64");
        assert_eq!(bytes, vec![b'a', 0, b'b', 0, b'c', 0]);
    }

    #[test]
    fn missing_file_is_reported_as_not_found() {
        let err =
            extract_file_icon(Path::new(r"Z:\definitely\not\here.exe")).expect_err("不存在应报错");
        assert!(matches!(err, IconError::NotFound(_)), "{err}");
    }

    #[cfg(windows)]
    #[test]
    fn extracts_real_icon_from_notepad_when_available() {
        let notepad = Path::new(r"C:\Windows\System32\notepad.exe");
        if !notepad.is_file() {
            return;
        }
        match extract_file_icon(notepad) {
            Ok(image) => {
                assert!(image.width >= 16 && image.height >= 16, "{image:?}");
                let pixels = image.decode().expect("像素数据合法");
                assert_eq!(
                    pixels.len(),
                    usize::from(image.width) * usize::from(image.height) * 4
                );
                let has_opaque = pixels.chunks_exact(4).any(|px| px[3] > 0);
                assert!(has_opaque, "图标不应全透明");
            }
            // 极少数精简系统可能没有 PowerShell / System.Drawing：不因环境差异让测试失败
            Err(IconError::Spawn(_)) => {}
            Err(other) => panic!("提取 notepad 图标失败：{other}"),
        }
    }

    #[test]
    fn launch_target_picks_first_launch_step_only() {
        let mut action = Action::new(
            &[],
            "QQ",
            IconId::Play,
            Accent::Green,
            vec![Step::new(
                "launch",
                json!({"path": "  D:\\software\\NTQQ\\QQ.exe  "}),
            )],
        );
        assert_eq!(
            launch_target(&action),
            Some(PathBuf::from(r"D:\software\NTQQ\QQ.exe"))
        );
        assert_eq!(
            simple_launch_target(&action),
            Some(PathBuf::from(r"D:\software\NTQQ\QQ.exe"))
        );

        action.steps.push(Step::new("wait", json!({"ms": 100})));
        assert!(
            simple_launch_target(&action).is_none(),
            "多步组合动作不自动覆盖图标"
        );
        assert!(launch_target(&action).is_some(), "仍可手动提取程序图标");

        let no_launch = Action::new(
            &[],
            "文件夹",
            IconId::Folder,
            Accent::Green,
            vec![Step::new("open", json!({"target": "D:\\work"}))],
        );
        assert!(launch_target(&no_launch).is_none());
    }
}
