//! 框选截图服务：常驻后台「截图助手」进程 + 请求队列，让遮罩几乎即时出现、拖动不闪烁。
//!
//! 为什么不是每次截图都启动一次 PowerShell：Windows PowerShell 冷启动（约 0.5s）+
//! 现场编译 C#（约 0.4s）+ WinForms 首次加载，会让点下动作到遮罩出现要等上几秒；
//! 而旧脚本用 PowerShell 事件处理 `Paint` / `MouseMove`，每次移动都要在脚本层重绘整屏
//! 且没有双缓冲，所以拖动时屏幕一直闪。
//!
//! 现在改为：程序启动时后台预热一个常驻 PowerShell 进程（[`prewarm`]），它只加载一次
//! .NET 并编译一个 C# 遮罩窗口（双缓冲 + 只重绘选区脏区）；之后每次截图只往它的
//! stdin 写一行 `SHOT <base64(路径)>`，遮罩通常一两百毫秒内出现。进程异常退出时
//! 会自动丢弃并在下次请求时重启。

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::error::ShotError;

/// 等待框选的最长时间：用户最多可在遮罩上停留 3 分钟。
pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(180);

/// 截图助手启动（加载 .NET + 编译遮罩窗口）的超时时间。
const STARTUP_TIMEOUT: Duration = Duration::from_secs(25);

/// 一次成功框选的结果（裁剪后的像素尺寸）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShotReply {
    /// 完成框选，返回选区宽高。
    Ok {
        /// 选区宽度（物理像素）。
        width: u32,
        /// 选区高度（物理像素）。
        height: u32,
    },
    /// 用户按 Esc / 右键取消。
    Cancelled,
}

/// 常驻截图助手脚本：一次性编译 C# 遮罩窗口类，然后循环读取 stdin 的 `SHOT` 请求。
///
/// 协议（全部 ASCII，路径用 base64(UTF-8) 传递以避开中文编码问题）：
/// - 就绪后向 stdout 输出 `READY`；
/// - 请求 `SHOT <base64(utf8 输出路径)>`；
/// - 回包 `OK <宽> <高>` / `CANCELLED` / `ERROR <base64(utf8 原因)>`。
const WORKER_SCRIPT: &str = r##"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
Add-Type -TypeDefinition @"
using System;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using System.Windows.Forms;

public static class ShotNative {
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr value);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
    [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint idAttach, uint idAttachTo, bool fAttach);
}

public sealed class ShotOverlayForm : Form {
    private readonly Bitmap fullImage;
    private readonly SolidBrush dimBrush;
    private readonly Font labelFont;
    private readonly Font hintFont;
    private readonly SolidBrush labelBg;
    private readonly SolidBrush labelFg;
    private readonly SolidBrush hintBg;
    private readonly Pen borderPen;
    private Point start;
    private Point current;
    private bool selecting;
    private bool done;
    private bool cancelled;
    private Rectangle result;

    public bool Done { get { return done; } }
    public bool Cancelled { get { return cancelled; } }
    public Rectangle Result { get { return result; } }

    public ShotOverlayForm(Bitmap full, Rectangle bounds) {
        fullImage = full;
        dimBrush = new SolidBrush(Color.FromArgb(150, 0, 0, 0));
        labelFont = new Font("Segoe UI", 10f);
        hintFont = new Font("Microsoft YaHei UI", 9.5f);
        labelBg = new SolidBrush(Color.FromArgb(215, 15, 23, 42));
        labelFg = new SolidBrush(Color.White);
        hintBg = new SolidBrush(Color.FromArgb(215, 15, 23, 42));
        borderPen = new Pen(Color.FromArgb(255, 34, 197, 94), 2f);
        FormBorderStyle = FormBorderStyle.None;
        StartPosition = FormStartPosition.Manual;
        Bounds = bounds;
        TopMost = true;
        ShowInTaskbar = false;
        AutoScaleMode = AutoScaleMode.None;
        KeyPreview = true;
        Cursor = Cursors.Cross;
        BackColor = Color.Black;
        SetStyle(ControlStyles.OptimizedDoubleBuffer | ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint | ControlStyles.ResizeRedraw, true);
        UpdateStyles();
    }

    protected override void Dispose(bool disposing) {
        if (disposing) {
            labelFont.Dispose();
            hintFont.Dispose();
            labelBg.Dispose();
            labelFg.Dispose();
            dimBrush.Dispose();
            hintBg.Dispose();
            borderPen.Dispose();
        }
        base.Dispose(disposing);
    }

    private static Rectangle MakeRect(Point a, Point b) {
        int x = Math.Min(a.X, b.X);
        int y = Math.Min(a.Y, b.Y);
        return new Rectangle(x, y, Math.Abs(a.X - b.X), Math.Abs(a.Y - b.Y));
    }

    private static Rectangle DirtyRect(Point a, Point b) {
        Rectangle r = MakeRect(a, b);
        r.Inflate(16, 44);
        return r;
    }

    protected override void OnPaint(PaintEventArgs e) {
        Graphics g = e.Graphics;
        Rectangle clip = e.ClipRectangle;
        if (clip.Width <= 0 || clip.Height <= 0) return;
        g.DrawImage(fullImage, clip, clip, GraphicsUnit.Pixel);
        g.FillRectangle(dimBrush, clip);
        if (selecting || done) {
            Rectangle sel = MakeRect(start, current);
            if (sel.Width > 0 && sel.Height > 0) {
                g.DrawImage(fullImage, sel, sel, GraphicsUnit.Pixel);
                g.DrawRectangle(borderPen, sel.X, sel.Y, sel.Width, sel.Height);
                string text = sel.Width.ToString() + " x " + sel.Height.ToString();
                SizeF size = g.MeasureString(text, labelFont);
                int lx = sel.X + 4;
                int ly = sel.Y - (int)size.Height - 6;
                if (ly < 0) ly = sel.Y + 4;
                g.FillRectangle(labelBg, lx, ly, (int)size.Width + 10, (int)size.Height + 4);
                g.DrawString(text, labelFont, labelFg, lx + 5f, ly + 1f);
            }
        } else if (!done) {
            string hint = "拖动鼠标框选区域 · Esc / 右键取消";
            SizeF hs = g.MeasureString(hint, hintFont);
            int hw = (int)hs.Width + 28;
            int hh = (int)hs.Height + 12;
            int hx = (ClientRectangle.Width - hw) / 2;
            int hy = ClientRectangle.Height - hh - 56;
            g.FillRectangle(hintBg, hx, hy, hw, hh);
            g.DrawString(hint, hintFont, labelFg, hx + 14f, hy + 5f);
        }
    }

    protected override void OnMouseDown(MouseEventArgs e) {
        if (e.Button == MouseButtons.Right) {
            cancelled = true;
            Close();
            return;
        }
        if (e.Button == MouseButtons.Left) {
            selecting = true;
            done = false;
            start = e.Location;
            current = e.Location;
            Invalidate();
        }
    }

    protected override void OnMouseMove(MouseEventArgs e) {
        if (!selecting) return;
        Point old = current;
        current = e.Location;
        Rectangle dirty = Rectangle.Union(DirtyRect(start, old), DirtyRect(start, current));
        dirty.Intersect(ClientRectangle);
        if (dirty.Width > 0 && dirty.Height > 0) Invalidate(dirty);
    }

    protected override void OnMouseUp(MouseEventArgs e) {
        if (e.Button == MouseButtons.Left && selecting) {
            selecting = false;
            current = e.Location;
            Rectangle r = MakeRect(start, current);
            r.Intersect(ClientRectangle);
            if (r.Width < 2 || r.Height < 2) {
                done = false;
                Invalidate();
                return;
            }
            result = r;
            done = true;
            Close();
        }
    }

    protected override void OnKeyDown(KeyEventArgs e) {
        if (e.KeyCode == Keys.Escape) {
            cancelled = true;
            Close();
            return;
        }
        base.OnKeyDown(e);
    }

    protected override void OnShown(EventArgs e) {
        base.OnShown(e);
        try {
            IntPtr handle = Handle;
            IntPtr fg = ShotNative.GetForegroundWindow();
            uint fgPid = 0;
            uint fgThread = ShotNative.GetWindowThreadProcessId(fg, out fgPid);
            uint curThread = ShotNative.GetCurrentThreadId();
            if (fgThread != 0 && fgThread != curThread) ShotNative.AttachThreadInput(curThread, fgThread, true);
            ShotNative.ShowWindow(handle, 5);
            ShotNative.SetForegroundWindow(handle);
            Activate();
            if (fgThread != 0 && fgThread != curThread) ShotNative.AttachThreadInput(curThread, fgThread, false);
        } catch { }
        Invalidate();
    }
}

public static class ShotRunner {
    private static Bitmap bufferFull;
    private static int bufferW;
    private static int bufferH;

    private static Bitmap EnsureBuffer(int w, int h) {
        if (bufferFull == null || bufferW != w || bufferH != h) {
            if (bufferFull != null) bufferFull.Dispose();
            bufferFull = new Bitmap(w, h, PixelFormat.Format32bppArgb);
            bufferW = w;
            bufferH = h;
        }
        return bufferFull;
    }

    public static string Capture(string outPath) {
        Rectangle vs = SystemInformation.VirtualScreen;
        Bitmap full = EnsureBuffer(vs.Width, vs.Height);
        using (Graphics g = Graphics.FromImage(full)) {
            g.CopyFromScreen(vs.Left, vs.Top, 0, 0, vs.Size, CopyPixelOperation.SourceCopy);
        }
        using (ShotOverlayForm form = new ShotOverlayForm(full, vs)) {
            Application.Run(form);
            if (!form.Done || form.Cancelled) return "CANCELLED";
            Rectangle r = form.Result;
            r.Intersect(new Rectangle(0, 0, vs.Width, vs.Height));
            using (Bitmap crop = full.Clone(r, PixelFormat.Format32bppArgb)) {
                crop.Save(outPath, ImageFormat.Png);
            }
            return "OK " + r.Width.ToString() + " " + r.Height.ToString();
        }
    }
}
"@ -ReferencedAssemblies System.Windows.Forms, System.Drawing
try {
    if (-not [ShotNative]::SetProcessDpiAwarenessContext([IntPtr](-4))) { [ShotNative]::SetProcessDPIAware() | Out-Null }
} catch {
    try { [ShotNative]::SetProcessDPIAware() | Out-Null } catch { }
}
[Console]::Out.WriteLine('READY')
[Console]::Out.Flush()
while ($true) {
    $line = [Console]::In.ReadLine()
    if ($null -eq $line) { break }
    $line = $line.Trim()
    if ($line.Length -eq 0) { continue }
    if (-not $line.StartsWith('SHOT ')) {
        $bad = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes('未知指令'))
        [Console]::Out.WriteLine('ERROR ' + $bad)
        [Console]::Out.Flush()
        continue
    }
    $result = ''
    try {
        $path = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($line.Substring(5)))
        $result = [ShotRunner]::Capture($path)
    } catch {
        $msg = $_.Exception.Message
        if ($_.Exception.InnerException -ne $null) { $msg = $msg + '：' + $_.Exception.InnerException.Message }
        $result = 'ERROR ' + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($msg))
    }
    [Console]::Out.WriteLine($result)
    [Console]::Out.Flush()
}
"##;

/// 常驻截图助手子进程句柄。
struct Worker {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Err(e) = self.child.kill() {
            log::debug!("结束截图助手进程失败：{e}");
        }
        if let Err(e) = self.child.wait() {
            log::debug!("等待截图助手进程退出失败：{e}");
        }
    }
}

fn slot() -> &'static Mutex<Option<Worker>> {
    static SLOT: OnceLock<Mutex<Option<Worker>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn lock_slot() -> MutexGuard<'static, Option<Worker>> {
    slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 后台预热截图助手（程序启动时调用一次，不阻塞调用方）。
///
/// 预热完成后第一次截图无需等待 PowerShell 启动与 C# 编译；重复调用无副作用。
pub fn prewarm() {
    let spawned = thread::Builder::new()
        .name("quicker-shot-warm".to_owned())
        .spawn(|| {
            let mut guard = lock_slot();
            if let Err(e) = ensure_worker(&mut guard) {
                log::warn!("预热截图助手失败：{e}");
            }
        });
    if let Err(e) = spawned {
        log::warn!("无法启动截图助手预热线程：{e}");
    }
}

/// 请求一次框选截图：遮罩由常驻助手弹出并阻塞到用户完成 / 取消 / 超时。
///
/// 成功且用户完成框选时，图片已写入 `path`（PNG），返回选区尺寸；
/// 用户按 Esc / 右键取消返回 [`ShotReply::Cancelled`]。
///
/// # Errors
///
/// 非 Windows 平台返回 [`ShotError::Unsupported`]；助手启动失败返回 [`ShotError::Spawn`] /
/// [`ShotError::Startup`]；超过 `timeout` 返回 [`ShotError::Timeout`]；遮罩脚本内部出错
/// 或进程异常退出返回 [`ShotError::Worker`]。
pub fn capture(path: &Path, timeout: Duration) -> Result<ShotReply, ShotError> {
    let mut guard = lock_slot();
    ensure_worker(&mut guard)?;
    let Some(worker) = guard.as_mut() else {
        return Err(ShotError::Worker("截图助手不可用".to_owned()));
    };
    let line = build_request_line(path);
    let written = worker
        .stdin
        .write_all(line.as_bytes())
        .and_then(|()| worker.stdin.flush());
    if let Err(e) = written {
        // 进程可能已退出：丢弃助手，下次请求会重新启动
        guard.take();
        return Err(ShotError::Worker(format!("无法向截图助手发送请求：{e}")));
    }

    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            // 超时：结束遮罩进程，避免挡住桌面
            guard.take();
            return Err(ShotError::Timeout);
        }
        match worker
            .lines
            .recv_timeout(remaining.min(Duration::from_millis(200)))
        {
            Ok(reply) => {
                let trimmed = reply.trim();
                if trimmed.is_empty() {
                    continue;
                }
                return parse_reply(trimmed);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                guard.take();
                return Err(ShotError::Worker("截图助手进程已退出".to_owned()));
            }
        }
    }
}

/// 确保助手进程已启动并就绪（加载 .NET、编译遮罩窗口完成）。
fn ensure_worker(slot: &mut Option<Worker>) -> Result<(), ShotError> {
    if slot.is_some() {
        return Ok(());
    }
    let worker = spawn_worker()?;
    wait_ready(&worker)?;
    *slot = Some(worker);
    Ok(())
}

/// 启动助手进程并接上 stdin / stdout 管道；stdout 由独立线程按行转发到通道。
#[cfg(windows)]
fn spawn_worker() -> Result<Worker, ShotError> {
    use std::os::windows::process::CommandExt as _;

    // GUI 进程直接启动控制台程序（Windows PowerShell）会弹出黑色终端窗口
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let encoded = crate::ps::encode_command(WORKER_SCRIPT);
    let mut child = Command::new("powershell.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "-NoProfile",
            "-Sta",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-EncodedCommand",
            &encoded,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| ShotError::Spawn(e.to_string()))?;

    let Some(stdin) = child.stdin.take() else {
        stop_child(&mut child);
        return Err(ShotError::Spawn("无法获取截图助手的标准输入".to_owned()));
    };
    let Some(stdout) = child.stdout.take() else {
        stop_child(&mut child);
        return Err(ShotError::Spawn("无法获取截图助手的标准输出".to_owned()));
    };
    let (tx, rx) = mpsc::channel::<String>();
    let reader = thread::Builder::new()
        .name("quicker-shot-out".to_owned())
        .spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut buf = String::new();
            loop {
                buf.clear();
                match reader.read_line(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let line = buf.trim_end_matches(['\r', '\n']).to_owned();
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                }
            }
        });
    if let Err(e) = reader {
        stop_child(&mut child);
        return Err(ShotError::Spawn(format!("无法启动截图输出读取线程：{e}")));
    }
    Ok(Worker {
        child,
        stdin,
        lines: rx,
    })
}

/// 非 Windows 平台没有 Windows PowerShell / WinForms，直接返回不支持。
#[cfg(not(windows))]
fn spawn_worker() -> Result<Worker, ShotError> {
    Err(ShotError::Unsupported)
}

/// 结束子进程（启动失败清理用）。
fn stop_child(child: &mut Child) {
    if let Err(e) = child.kill() {
        log::debug!("结束截图助手进程失败：{e}");
    }
    if let Err(e) = child.wait() {
        log::debug!("等待截图助手进程退出失败：{e}");
    }
}

/// 等待助手输出 `READY`（期间其它输出只记日志）。
fn wait_ready(worker: &Worker) -> Result<(), ShotError> {
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ShotError::Startup("截图助手未在限定时间内就绪".to_owned()));
        }
        match worker.lines.recv_timeout(remaining) {
            Ok(line) if line.trim() == "READY" => return Ok(()),
            Ok(line) => log::debug!("截图助手启动输出：{line}"),
            Err(RecvTimeoutError::Timeout) => {
                return Err(ShotError::Startup("截图助手未在限定时间内就绪".to_owned()));
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(ShotError::Startup("截图助手进程意外退出".to_owned()));
            }
        }
    }
}

/// 构造发往助手的请求行：`SHOT <base64(UTF-8 路径)>\n`。
fn build_request_line(path: &Path) -> String {
    use base64::Engine as _;
    let encoded =
        base64::engine::general_purpose::STANDARD.encode(path.to_string_lossy().as_bytes());
    format!("SHOT {encoded}\n")
}

/// 解析助手回包。
fn parse_reply(line: &str) -> Result<ShotReply, ShotError> {
    if line == "CANCELLED" {
        return Ok(ShotReply::Cancelled);
    }
    if let Some(rest) = line.strip_prefix("OK ") {
        let mut parts = rest.split_whitespace();
        let width = parts.next().and_then(|s| s.parse::<u32>().ok());
        let height = parts.next().and_then(|s| s.parse::<u32>().ok());
        return match (width, height) {
            (Some(width), Some(height)) => Ok(ShotReply::Ok { width, height }),
            _ => Err(ShotError::BadReply(line.to_owned())),
        };
    }
    if let Some(rest) = line.strip_prefix("ERROR ") {
        use base64::Engine as _;
        let message = base64::engine::general_purpose::STANDARD
            .decode(rest.trim())
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .unwrap_or_else(|| "截图助手返回未知错误".to_owned());
        return Err(ShotError::Worker(message));
    }
    Err(ShotError::BadReply(line.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_line_base64_encodes_utf8_path() {
        let line = build_request_line(Path::new("C:\\截图\\a b.png"));
        assert!(line.starts_with("SHOT "), "{line}");
        assert!(line.ends_with('\n'), "{line}");
        let payload = line.trim_end().strip_prefix("SHOT ").expect("前缀");
        use base64::Engine as _;
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(payload)
            .expect("合法 base64");
        assert_eq!(
            String::from_utf8(decoded).expect("UTF-8"),
            "C:\\截图\\a b.png"
        );
    }

    #[test]
    fn parses_worker_replies() {
        assert_eq!(
            parse_reply("OK 600 400").expect("ok"),
            ShotReply::Ok {
                width: 600,
                height: 400
            }
        );
        assert_eq!(
            parse_reply("CANCELLED").expect("cancel"),
            ShotReply::Cancelled
        );

        use base64::Engine as _;
        let encoded = base64::engine::general_purpose::STANDARD.encode("截图失败：测试");
        let err = parse_reply(&format!("ERROR {encoded}")).expect_err("应为错误");
        assert!(
            matches!(&err, ShotError::Worker(msg) if msg.contains("截图失败：测试")),
            "{err}"
        );
        assert!(matches!(parse_reply("WHAT"), Err(ShotError::BadReply(_))));
        assert!(matches!(parse_reply("OK x y"), Err(ShotError::BadReply(_))));
    }

    #[cfg(windows)]
    #[test]
    fn warm_worker_reports_ready() {
        let worker = spawn_worker().expect("应能启动截图助手");
        wait_ready(&worker).expect("截图助手应报告 READY");
        // worker 离开作用域时由 Drop 结束子进程
    }
}
