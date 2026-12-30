//! 常驻 Windows 助手服务：一个启动时预热的 PS 进程，负责三件对延迟敏感的原生工作。
//!
//! 1. **框选截图**：加载 .NET 并编译一个 C# 遮罩窗口（双缓冲 + 只重绘选区脏区），
//!    每次截图只往 stdin 写一行 `SHOT <base64(路径)>`，遮罩通常一两百毫秒内出现。
//!    不这样做的话：PS 冷启动（约 0.5s）+ 现场编译 C#（约 0.4s）+ WinForms 首次加载，
//!    点下动作要等几秒；而用 PS 脚本事件处理 `Paint` / `MouseMove`，每次移动都要在
//!    脚本层重绘整屏且没有双缓冲，拖动时屏幕一直闪。
//!
//! 2. **阻止长按右键时弹原生右键菜单**：助手在 UI 线程装了一个低级鼠标钩子（WH_MOUSE_LL）。
//!    守卫开启时（隐藏待命 / 管理面板可见，见 [`set_guard`]）所有右键「按下」先被吞掉暂存：
//!    - 若在阈值（[`set_threshold`]）内松开 → 补发一次完整的原生右键点击（按下+抬起），
//!      所以普通右键菜单 / 托盘菜单行为完全不变；
//!    - 若按住达到阈值（长按）→ 直接吞掉整次右键，目标窗口（资源管理器目录背景、桌面等）
//!      从未收到右键消息，不会再弹原生右键菜单；同时应用的长按检测弹出快捷面板；
//!    - 按住右键拖动超过 8px → 立刻补发按下的右键，后续移动与松开正常送达。
//!
//!    面板弹出后守卫随即关闭，面板内的右键菜单与长按右键不受任何影响。
//!
//! 3. **读取鼠标选中的文本**：`COPY <等待毫秒>` 在独立 STA 线程里记录剪贴板序号、向当前前台窗口
//!    模拟一次 Ctrl+C、等待剪贴板变化并读出新文本，再把原剪贴板文本还原；终端窗口（Ctrl+C 会变成
//!    中断信号）与前台是本程序时直接跳过。这样「读取选中文本」只需一两百毫秒，且不破坏剪贴板。
//!
//! 进程在程序启动时由 [`prewarm`] 后台预热；异常退出时自动丢弃并在下次请求时重启。

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::error::ShotError;

/// 等待框选的最长时间：用户最多可在遮罩上停留 3 分钟。
pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(180);

/// 助手启动（加载 .NET + 编译遮罩窗口）的超时时间。
const STARTUP_TIMEOUT: Duration = Duration::from_secs(25);

/// 等待 GUARD / THRESHOLD 指令回包的超时时间（正常只需几毫秒，超时视为助手失联并重置）。
const COMMAND_TIMEOUT: Duration = Duration::from_millis(300);

/// 长按阈值默认值（与设置页默认值一致；助手就绪后会被应用的实际配置覆盖）。
const DEFAULT_THRESHOLD_MS: u64 = 380;

/// 助手钩子识别到「长按右键达到阈值」时的回调（参数为光标物理屏幕坐标）。
type LongPressCallback = dyn Fn(i32, i32) + Send + Sync;

/// 长按右键事件回调（由读线程在收到助手主动发出的 `LONGPRESS x y` 行时调用）。
static LONG_PRESS_CALLBACK: OnceLock<Box<LongPressCallback>> = OnceLock::new();

/// 是否允许助手吞掉「长按后的右键松开」（`false` 时完全不干预鼠标，面板内右键正常）。
static GUARD_ENABLED: AtomicBool = AtomicBool::new(false);

/// 长按触发阈值（毫秒），助手就绪时同步过去。
static THRESHOLD_MS: AtomicU64 = AtomicU64::new(DEFAULT_THRESHOLD_MS);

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

/// 常驻助手脚本：一次性编译 C# 遮罩窗口、低级鼠标钩子与指令循环，然后由 `HelperProgram::Run` 驱动。
///
/// 协议（全部 ASCII，路径用 base64(UTF-8) 传递以避开中文编码问题）：
/// - 就绪后向 stdout 输出 `READY`；
/// - `SHOT <base64(utf8 输出路径)>` → 回包 `OK <宽> <高>` / `CANCELLED` / `ERROR <base64(utf8 原因)>`；
/// - `GUARD <0|1>` → 开/关右键守卫（暂存右键按下、长按吞掉、短按补发点击），回包 `DONE`；
/// - `THRESHOLD <毫秒>` → 设置长按阈值，回包 `DONE`；
/// - `COPY <等待毫秒>` → 向前台窗口模拟 Ctrl+C 尝试复制选中文本，回包
///   `TEXT <base64(utf8 文本)>`（成功读取并已还原原剪贴板）/ `NONE`（没有选中文本、前台是终端或本程序）/
///   `ERROR <base64(utf8 原因)>`；
/// - 助手主动输出 `LONGPRESS <x> <y>` → 守卫下按住右键达到阈值（物理屏幕坐标），
///   由读线程交给 [`set_long_press_callback`] 注册的回调，不进入请求-回包通道。
const WORKER_SCRIPT: &str = r##"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
Add-Type -TypeDefinition @"
using System;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using System.Threading;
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
            // 助手主线程已有 Application.Run 消息循环，这里必须用 ShowDialog 启动模态遮罩
            // （同一线程嵌套 Application.Run 会抛 InvalidOperationException）
            form.ShowDialog();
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

public static class SelectionCopy {
    [DllImport("user32.dll")] private static extern uint GetClipboardSequenceNumber();
    [DllImport("user32.dll")] private static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetClassName(IntPtr hWnd, System.Text.StringBuilder sb, int maxCount);
    [DllImport("user32.dll")] private static extern void keybd_event(byte bVk, byte bScan, uint dwFlags, UIntPtr dwExtraInfo);

    private static string ClassName(IntPtr hWnd) {
        System.Text.StringBuilder sb = new System.Text.StringBuilder(256);
        GetClassName(hWnd, sb, sb.Capacity);
        return sb.ToString();
    }

    private static bool IsTerminalClass(string cls) {
        return cls == "ConsoleWindowClass" || cls == "CASCADIA_HOSTING_WINDOW_CLASS" || cls == "mintty";
    }

    public static string Copy(int waitMs) {
        IntPtr fg = GetForegroundWindow();
        if (fg == IntPtr.Zero) return "NONE";
        uint pid;
        GetWindowThreadProcessId(fg, out pid);
        if (pid == 0) return "NONE";
        // 前台还是本程序（面板尚未完全隐藏）或助手自身：不发按键
        try {
            string name = System.Diagnostics.Process.GetProcessById((int)pid).ProcessName.ToLowerInvariant();
            if (name == "quicker-panel" || name == "powershell" || name == "pwsh") return "NONE";
        } catch { }
        // 终端里无选区时按 Ctrl+C 会变成中断信号，直接跳过（交给调用方退回剪贴板）
        if (IsTerminalClass(ClassName(fg))) return "NONE";

        string oldText = null;
        bool hadText = false;
        try {
            if (Clipboard.ContainsText()) {
                oldText = Clipboard.GetText();
                hadText = true;
            }
        } catch { }

        uint before = GetClipboardSequenceNumber();
        keybd_event(0x11, 0, 0, UIntPtr.Zero);
        keybd_event(0x43, 0, 0, UIntPtr.Zero);
        keybd_event(0x43, 0, 2, UIntPtr.Zero);
        keybd_event(0x11, 0, 2, UIntPtr.Zero);

        int waited = 0;
        while (waited < waitMs) {
            Thread.Sleep(10);
            waited += 10;
            if (GetClipboardSequenceNumber() != before) break;
        }
        if (GetClipboardSequenceNumber() == before) return "NONE";

        string copied = null;
        for (int i = 0; i < 12; i++) {
            try {
                if (Clipboard.ContainsText()) {
                    copied = Clipboard.GetText();
                    break;
                }
            } catch { }
            Thread.Sleep(10);
        }

        // 还原原剪贴板文本，避免搜索动作把用户剪贴板里原来的内容顶掉
        try {
            if (hadText && !string.IsNullOrEmpty(oldText)) Clipboard.SetText(oldText);
            else Clipboard.Clear();
        } catch { }

        if (string.IsNullOrEmpty(copied)) return "NONE";
        return "TEXT " + Convert.ToBase64String(System.Text.Encoding.UTF8.GetBytes(copied));
    }
}

public static class HelperProgram {
    private delegate IntPtr LowLevelMouseProc(int nCode, IntPtr wParam, IntPtr lParam);
    private const uint REPLAY_MAGIC = 0x514B5231; // 标记助手自己补发的右键事件，钩子原样放行
    private static Form messageForm;
    private static LowLevelMouseProc hookProc;
    private static IntPtr hookHandle = IntPtr.Zero;
    private static volatile bool guardEnabled = false;
    private static volatile int thresholdMs = 380;
    // 守卫开启时：右键按下先被吞掉并暂存（deferred），松开时再决定是「长按呼出面板」还是「补发普通右键点击」
    private static bool deferred = false;
    private static int rightDownTick = 0;
    private static int rightDownX = 0;
    private static int rightDownY = 0;
    private static System.Windows.Forms.Timer holdTimer;
    private static bool longFired = false;
    private static readonly object writeLock = new object();

    [StructLayout(LayoutKind.Sequential)]
    private struct MSLLHOOKSTRUCT {
        public int x;
        public int y;
        public uint mouseData;
        public uint flags;
        public uint time;
        public IntPtr dwExtraInfo;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct MOUSEINPUT {
        public int dx;
        public int dy;
        public uint mouseData;
        public uint dwFlags;
        public uint time;
        public IntPtr dwExtraInfo;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct INPUT {
        public uint type;
        public MOUSEINPUT mi;
    }

    [DllImport("user32.dll", SetLastError = true)]
    private static extern IntPtr SetWindowsHookEx(int idHook, LowLevelMouseProc lpfn, IntPtr hMod, uint dwThreadId);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool UnhookWindowsHookEx(IntPtr hhk);
    [DllImport("user32.dll")]
    private static extern IntPtr CallNextHookEx(IntPtr hhk, int nCode, IntPtr wParam, IntPtr lParam);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr GetModuleHandle(string lpModuleName);
    [DllImport("kernel32.dll")]
    private static extern uint GetTickCount();
    [DllImport("user32.dll", SetLastError = true)]
    private static extern uint SendInput(uint nInputs, ref INPUT pInputs, int cbSize);

    private static void WriteLine(string text) {
        lock (writeLock) {
            Console.Out.WriteLine(text);
            Console.Out.Flush();
        }
    }

    private static string Error(string message) {
        return "ERROR " + Convert.ToBase64String(System.Text.Encoding.UTF8.GetBytes(message));
    }

    private static void SendRightButton(uint flags) {
        INPUT inp = new INPUT();
        inp.type = 0;
        inp.mi.dx = 0;
        inp.mi.dy = 0;
        inp.mi.mouseData = 0;
        inp.mi.dwFlags = flags;
        inp.mi.time = 0;
        inp.mi.dwExtraInfo = new IntPtr(REPLAY_MAGIC);
        SendInput(1, ref inp, Marshal.SizeOf(typeof(INPUT)));
    }

    private static void HoldTimerTick(object sender, EventArgs e) {
        holdTimer.Stop();
        if (!deferred || longFired) return;
        if (!guardEnabled) {
            // 按住期间守卫被关掉：把暂存的右键按下补发出去，后续松开按普通右键处理
            deferred = false;
            SendRightButton(0x0008);
            return;
        }
        longFired = true;
        WriteLine("LONGPRESS " + rightDownX.ToString() + " " + rightDownY.ToString());
    }

    private static IntPtr HookCallback(int nCode, IntPtr wParam, IntPtr lParam) {
        if (nCode >= 0) {
            MSLLHOOKSTRUCT info = (MSLLHOOKSTRUCT)Marshal.PtrToStructure(lParam, typeof(MSLLHOOKSTRUCT));
            if (info.dwExtraInfo != new IntPtr(REPLAY_MAGIC)) {
                int msg = wParam.ToInt32();
                if (msg == 0x0204) {
                    if (guardEnabled) {
                        // 右键按下：先吞掉并暂存，由计时器在达到阈值时发出 LONGPRESS；松开时再决定补发点击
                        deferred = true;
                        longFired = false;
                        rightDownTick = unchecked((int)GetTickCount());
                        rightDownX = info.x;
                        rightDownY = info.y;
                        holdTimer.Stop();
                        holdTimer.Interval = thresholdMs < 1 ? 1 : thresholdMs;
                        holdTimer.Start();
                        return (IntPtr)1;
                    }
                } else if (msg == 0x0205) {
                    if (deferred) {
                        deferred = false;
                        holdTimer.Stop();
                        uint held = unchecked((uint)(unchecked((int)GetTickCount()) - rightDownTick));
                        if (longFired) {
                            longFired = false;
                            // 长按：吞掉松开，目标窗口从未收到右键消息，不会弹原生右键菜单
                            return (IntPtr)1;
                        }
                        if (held >= (uint)thresholdMs) {
                            // 松开时才刚好达到阈值：补发 LONGPRESS 并吞掉松开
                            WriteLine("LONGPRESS " + rightDownX.ToString() + " " + rightDownY.ToString());
                            return (IntPtr)1;
                        }
                        // 短按：补发一次完整的右键点击（按下+抬起），原生右键菜单照常出现
                        SendRightButton(0x0008);
                        SendRightButton(0x0010);
                        return (IntPtr)1;
                    }
                } else if (msg == 0x0200) {
                    if (deferred) {
                        int dx = info.x - rightDownX;
                        int dy = info.y - rightDownY;
                        if (dx > 8 || dx < -8 || dy > 8 || dy < -8) {
                            // 按住右键拖动：取消暂存，补发按下的右键，后续移动与松开正常送达
                            deferred = false;
                            longFired = false;
                            holdTimer.Stop();
                            SendRightButton(0x0008);
                        }
                    }
                }
            }
        }
        return CallNextHookEx(hookHandle, nCode, wParam, lParam);
    }

    private static void HandleLine(string line) {
        if (line == null) {
            try { messageForm.BeginInvoke((Action)(() => Application.ExitThread())); } catch { }
            return;
        }
        line = line.Trim();
        if (line.Length == 0) return;
        if (line.StartsWith("GUARD ")) {
            guardEnabled = line.Substring(6).Trim() == "1";
            WriteLine("DONE");
            return;
        }
        if (line.StartsWith("THRESHOLD ")) {
            int ms;
            if (int.TryParse(line.Substring(10).Trim(), out ms) && ms >= 1) {
                thresholdMs = ms;
                WriteLine("DONE");
            } else {
                WriteLine(Error("非法的阈值"));
            }
            return;
        }
        if (line == "COPY" || line.StartsWith("COPY ")) {
            int waitMs = 260;
            if (line.Length > 5) {
                int parsed;
                if (int.TryParse(line.Substring(5).Trim(), out parsed)) waitMs = parsed;
            }
            if (waitMs < 20) waitMs = 20;
            if (waitMs > 2000) waitMs = 2000;
            Thread copier = new Thread(() => {
                string result;
                try {
                    result = SelectionCopy.Copy(waitMs);
                } catch (Exception ex) {
                    result = Error(ex.Message);
                }
                WriteLine(result);
            });
            copier.IsBackground = true;
            copier.SetApartmentState(ApartmentState.STA);
            copier.Start();
            return;
        }
        if (line.StartsWith("SHOT ")) {
            string payload = line.Substring(5);
            try {
                messageForm.BeginInvoke((Action)(() => {
                    string result;
                    try {
                        string path = System.Text.Encoding.UTF8.GetString(Convert.FromBase64String(payload));
                        result = ShotRunner.Capture(path);
                    } catch (Exception ex) {
                        result = Error(ex.Message);
                    }
                    WriteLine(result);
                }));
            } catch (Exception ex) {
                WriteLine(Error(ex.Message));
            }
            return;
        }
        WriteLine(Error("未知指令"));
    }

    private static void ReaderLoop() {
        while (true) {
            string line = null;
            try { line = Console.In.ReadLine(); } catch { line = null; }
            HandleLine(line);
            if (line == null) break;
        }
    }

    public static void Run() {
        try {
            if (!ShotNative.SetProcessDpiAwarenessContext(new IntPtr(-4))) { ShotNative.SetProcessDPIAware(); }
        } catch {
            try { ShotNative.SetProcessDPIAware(); } catch { }
        }
        // 低级鼠标钩子的回调由安装线程的消息循环派发：必须在 UI 线程安装
        holdTimer = new System.Windows.Forms.Timer();
        holdTimer.Tick += HoldTimerTick;
        hookProc = HookCallback;
        hookHandle = SetWindowsHookEx(14, hookProc, GetModuleHandle(null), 0);
        messageForm = new Form();
        messageForm.ShowInTaskbar = false;
        messageForm.StartPosition = FormStartPosition.Manual;
        messageForm.Location = new Point(-32000, -32000);
        messageForm.Size = new Size(1, 1);
        IntPtr unusedHandle = messageForm.Handle;
        Thread reader = new Thread(ReaderLoop);
        reader.IsBackground = true;
        reader.Name = "quicker-helper-in";
        reader.Start();
        WriteLine("READY");
        Application.Run(new ApplicationContext());
        if (hookHandle != IntPtr.Zero) {
            UnhookWindowsHookEx(hookHandle);
            hookHandle = IntPtr.Zero;
        }
    }
}

"@ -ReferencedAssemblies System.Windows.Forms, System.Drawing
[HelperProgram]::Run()
"##;

/// 常驻助手子进程句柄。
struct Worker {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    /// 启动时写出的临时脚本文件，进程结束时删除。
    script_path: PathBuf,
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Err(e) = self.child.kill() {
            log::debug!("结束常驻助手进程失败：{e}");
        }
        if let Err(e) = self.child.wait() {
            log::debug!("等待常驻助手进程退出失败：{e}");
        }
        cleanup_script(&self.script_path);
    }
}

/// 删除临时助手脚本文件（失败只记日志）。
fn cleanup_script(path: &Path) {
    if path.as_os_str().is_empty() {
        return;
    }
    if let Err(e) = std::fs::remove_file(path) {
        if e.kind() != std::io::ErrorKind::NotFound {
            log::debug!("删除临时助手脚本失败（{}）：{e}", path.display());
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

/// 注册「长按右键达到阈值」的回调（物理屏幕坐标）。
///
/// 守卫开启时助手会吞掉右键按下并自行计时，达到阈值后通过 `LONGPRESS` 行通知应用；
/// 回调在助手的输出读取线程上执行，应尽快把事件转交给 UI 线程（发事件 + `request_repaint`）。
/// 只应在 [`prewarm`] 之前调用一次，重复调用会被忽略。
pub fn set_long_press_callback(callback: impl Fn(i32, i32) + Send + Sync + 'static) {
    if LONG_PRESS_CALLBACK.set(Box::new(callback)).is_err() {
        log::debug!("长按右键回调已注册过，忽略重复设置");
    }
}

/// 设置助手是否吞掉「长按后的右键松开」（长按呼出面板期间必须开启）。
///
/// 仅在长按真正会呼出面板的模式（隐藏待命 / 管理面板可见）开启；面板与编辑窗口可见时关闭，
/// 这样面板里的右键菜单、长按右键都不受影响。钩子按「右键按下的那一刻」是否开启来判定：
/// 长按触发后这里马上关掉守卫，但松开那一下仍会被吞掉，从而阻止资源管理器等弹原生右键菜单。
///
/// 助手尚未预热 / 正忙时只记录期望值，助手就绪时会自动同步；不会阻塞调用方。
pub fn set_guard(enabled: bool) {
    GUARD_ENABLED.store(enabled, Ordering::Relaxed);
    let line = format!("GUARD {}\n", u8::from(enabled));
    log::debug!("同步右键松开守卫：enabled={enabled}");
    push_command(&line);
}

/// 设置长按阈值（毫秒），与 `InputWatcher::set_threshold` 保持一致。
///
/// 助手尚未预热 / 正忙时只记录期望值，助手就绪时会自动同步；不会阻塞调用方。
pub fn set_threshold(ms: u64) {
    let ms = ms.max(1);
    THRESHOLD_MS.store(ms, Ordering::Relaxed);
    let line = format!("THRESHOLD {ms}\n");
    push_command(&line);
}

/// 尽力向已就绪的助手发送一条需要 `DONE` 回包的短指令；助手未就绪 / 正忙时直接返回。
fn push_command(line: &str) {
    let Ok(mut guard) = slot().try_lock() else {
        return;
    };
    let Some(worker) = guard.as_mut() else {
        return;
    };
    if let Err(e) = command_done(worker, line) {
        log::debug!("向常驻助手发送指令失败（{}）：{e}", line.trim());
        guard.take();
    } else {
        log::debug!("常驻助手已确认指令：{}", line.trim());
    }
}

/// 向助手写入一行指令并等待 `DONE` 回包（有超时，避免管道错位或卡死）。
fn command_done(worker: &mut Worker, line: &str) -> Result<(), String> {
    worker
        .stdin
        .write_all(line.as_bytes())
        .and_then(|()| worker.stdin.flush())
        .map_err(|e| format!("写入失败：{e}"))?;
    let deadline = Instant::now() + COMMAND_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("等待回包超时".to_owned());
        }
        match worker.lines.recv_timeout(remaining) {
            Ok(reply) => {
                let trimmed = reply.trim();
                if trimmed == "DONE" {
                    return Ok(());
                }
                if trimmed.is_empty() {
                    continue;
                }
                return Err(format!("助手返回异常：{trimmed}"));
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return Err("助手进程已退出".to_owned());
            }
        }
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

/// 尝试读取当前前台窗口鼠标选中的文本（模拟 Ctrl+C，读取后还原原剪贴板）。
///
/// - 返回 `Ok(Some(text))`：成功复制到选中文本（原剪贴板文本已还原）；
/// - 返回 `Ok(None)`：没有选中文本、前台是终端 / 本程序，或等待期间剪贴板没有变化；
/// - 返回 `Err(..)`：助手不可用、超时或回包异常。
///
/// `wait` 是发送 Ctrl+C 后等待剪贴板变化的最长时间（会被限制在 20~2000ms）。
pub(crate) fn copy_selection(wait: Duration) -> Result<Option<String>, ShotError> {
    let wait_ms = wait.as_millis().clamp(20, 2000) as u64;
    let mut guard = lock_slot();
    ensure_worker(&mut guard)?;
    let Some(worker) = guard.as_mut() else {
        return Err(ShotError::Worker("常驻助手不可用".to_owned()));
    };
    let line = format!("COPY {wait_ms}\n");
    let written = worker
        .stdin
        .write_all(line.as_bytes())
        .and_then(|()| worker.stdin.flush());
    if let Err(e) = written {
        guard.take();
        return Err(ShotError::Worker(format!(
            "无法向常驻助手发送复制请求：{e}"
        )));
    }
    let deadline = Instant::now() + Duration::from_millis(wait_ms + 1500);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            // 超时：丢弃助手，避免迟到的回包和下一次请求错位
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
                return parse_selection_reply(trimmed);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                guard.take();
                return Err(ShotError::Worker("常驻助手进程已退出".to_owned()));
            }
        }
    }
}

/// 解析 `COPY` 指令的回包：`TEXT <base64(UTF-8)>` / `NONE` / `ERROR <base64(UTF-8)>`。
fn parse_selection_reply(line: &str) -> Result<Option<String>, ShotError> {
    if line == "NONE" {
        return Ok(None);
    }
    if let Some(rest) = line.strip_prefix("TEXT ") {
        use base64::Engine as _;
        let text = base64::engine::general_purpose::STANDARD
            .decode(rest.trim())
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .ok_or_else(|| ShotError::BadReply(line.to_owned()))?;
        return Ok(Some(text));
    }
    if let Some(rest) = line.strip_prefix("ERROR ") {
        use base64::Engine as _;
        let message = base64::engine::general_purpose::STANDARD
            .decode(rest.trim())
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .unwrap_or_else(|| "常驻助手返回未知错误".to_owned());
        return Err(ShotError::Worker(message));
    }
    Err(ShotError::BadReply(line.to_owned()))
}

/// 确保助手进程已启动并就绪（加载 .NET、编译遮罩窗口、安装鼠标钩子完成），
/// 并把当前的长按阈值与守卫开关同步过去。
fn ensure_worker(slot: &mut Option<Worker>) -> Result<(), ShotError> {
    if slot.is_some() {
        return Ok(());
    }
    let mut worker = spawn_worker()?;
    wait_ready(&worker)?;
    let threshold = THRESHOLD_MS.load(Ordering::Relaxed);
    let guard = GUARD_ENABLED.load(Ordering::Relaxed);
    for line in [
        format!("THRESHOLD {threshold}\n"),
        format!("GUARD {}\n", u8::from(guard)),
    ] {
        command_done(&mut worker, &line).map_err(ShotError::Worker)?;
    }
    *slot = Some(worker);
    Ok(())
}

/// 启动助手进程并接上 stdin / stdout 管道；stdout 由独立线程按行转发到通道。
#[cfg(windows)]
fn spawn_worker() -> Result<Worker, ShotError> {
    use std::os::windows::process::CommandExt as _;

    // GUI 进程直接启动控制台程序（Windows PowerShell）会弹出黑色终端窗口
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    // 脚本较长（C# 遮罩窗体 + 鼠标钩子 + 指令循环），-EncodedCommand 会超过 Windows 命令行
    // 约 32K 字符上限（CreateProcess 报「文件名或扩展名太长」），所以写成带 UTF-8 BOM 的临时
    // .ps1 再用 -File 启动（BOM 让 PS 5.1 正确识别中文），进程结束时删除。
    // 同一进程可能同时存在多个助手（例如测试里并行启动），文件名加自增序号避免互相覆盖 / 误删。
    static SCRIPT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SCRIPT_SEQ.fetch_add(1, Ordering::Relaxed);
    let script_path =
        std::env::temp_dir().join(format!("quicker-helper-{}-{seq}.ps1", std::process::id()));
    let mut bytes = Vec::with_capacity(WORKER_SCRIPT.len() + 3);
    bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    bytes.extend_from_slice(WORKER_SCRIPT.as_bytes());
    if let Err(e) = std::fs::write(&script_path, &bytes) {
        return Err(ShotError::Spawn(format!("写入助手脚本失败：{e}")));
    }
    let mut child = match Command::new("powershell.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "-NoProfile",
            "-Sta",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&script_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            cleanup_script(&script_path);
            return Err(ShotError::Spawn(e.to_string()));
        }
    };

    let Some(stdin) = child.stdin.take() else {
        stop_child(&mut child);
        cleanup_script(&script_path);
        return Err(ShotError::Spawn("无法获取常驻助手的标准输入".to_owned()));
    };
    let Some(stdout) = child.stdout.take() else {
        stop_child(&mut child);
        cleanup_script(&script_path);
        return Err(ShotError::Spawn("无法获取常驻助手的标准输出".to_owned()));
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
                        let line = buf.trim_end_matches(['\r', '\n']);
                        if let Some((x, y)) = parse_long_press(line) {
                            if let Some(callback) = LONG_PRESS_CALLBACK.get() {
                                callback(x, y);
                            }
                            continue;
                        }
                        if tx.send(line.to_owned()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
    if let Err(e) = reader {
        stop_child(&mut child);
        cleanup_script(&script_path);
        return Err(ShotError::Spawn(format!("无法启动助手输出读取线程：{e}")));
    }
    Ok(Worker {
        child,
        stdin,
        lines: rx,
        script_path,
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

/// 解析助手主动发出的长按事件行：`LONGPRESS <x> <y>`（物理屏幕坐标）。
fn parse_long_press(line: &str) -> Option<(i32, i32)> {
    let rest = line.strip_prefix("LONGPRESS ")?;
    let mut parts = rest.split_whitespace();
    let x = parts.next()?.parse::<i32>().ok()?;
    let y = parts.next()?.parse::<i32>().ok()?;
    Some((x, y))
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

    #[test]
    fn parses_long_press_events() {
        assert_eq!(parse_long_press("LONGPRESS 2958 1344"), Some((2958, 1344)));
        assert_eq!(parse_long_press("LONGPRESS -100 20"), Some((-100, 20)));
        assert_eq!(parse_long_press("LONGPRESS 1"), None);
        assert_eq!(parse_long_press("LONGPRESS x y"), None);
        assert_eq!(parse_long_press("OK 1 2"), None);
        assert_eq!(parse_long_press("LONGPRESS"), None);
    }

    #[test]
    fn parses_selection_copy_replies() {
        assert_eq!(parse_selection_reply("NONE").expect("none"), None);
        use base64::Engine as _;
        let encoded = base64::engine::general_purpose::STANDARD.encode("选中的中文文本");
        assert_eq!(
            parse_selection_reply(&format!("TEXT {encoded}")).expect("text"),
            Some("选中的中文文本".to_owned())
        );
        let err = parse_selection_reply(&format!("ERROR {encoded}")).expect_err("错误应透传");
        assert!(
            matches!(&err, ShotError::Worker(msg) if msg == "选中的中文文本"),
            "{err}"
        );
        assert!(matches!(
            parse_selection_reply("TEXT !!!"),
            Err(ShotError::BadReply(_))
        ));
        assert!(matches!(
            parse_selection_reply("WHAT"),
            Err(ShotError::BadReply(_))
        ));
    }

    #[cfg(windows)]
    #[test]
    fn warm_worker_reports_ready() {
        let worker = spawn_worker().expect("应能启动截图助手");
        wait_ready(&worker).expect("截图助手应报告 READY");
        // worker 离开作用域时由 Drop 结束子进程
    }

    #[cfg(windows)]
    #[test]
    fn warm_worker_accepts_guard_and_threshold_commands() {
        let mut worker = spawn_worker().expect("应能启动常驻助手");
        wait_ready(&worker).expect("常驻助手应报告 READY");
        for line in ["THRESHOLD 420\n", "GUARD 1\n", "GUARD 0\n"] {
            command_done(&mut worker, line).expect("应收到 DONE 回包");
        }
    }
}
