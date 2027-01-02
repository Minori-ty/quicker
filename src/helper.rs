//! 常驻 Windows 助手服务：一个启动时预热的 PS 进程，负责三件对延迟敏感的原生工作。
//!
//! 1. **框选截图**：加载 .NET 并编译一个 C# 遮罩窗口（双缓冲 + 只重绘选区脏区），
//!    每次截图只往 stdin 写一行 `SHOT <base64(路径)>`，遮罩通常一两百毫秒内出现。
//!    不这样做的话：PS 冷启动（约 0.5s）+ 现场编译 C#（约 0.4s）+ WinForms 首次加载，
//!    点下动作要等几秒；而用 PS 脚本事件处理 `Paint` / `MouseMove`，每次移动都要在
//!    脚本层重绘整屏且没有双缓冲，拖动时屏幕一直闪。
//!
//! 2. **目录背景长按右键时关闭原生右键菜单**：不安装任何全局鼠标钩子（避免拖慢整台电脑的鼠标输入，
//!    也避免程序异常退出后残留钩子卡住系统输入）。右键按下瞬间（面板还未弹出、光标下仍是原窗口）输入监听
//!    线程发来 `PRESSBG <x> <y>`，助手用 UI Automation 判断起点是否在资源管理器 / 桌面的空白目录背景
//!    （命中 `List` 项目视图且不在任何文件项 `ListItem` 上）并记下目标窗口；长按触发时再发 `LONGPRESSBG`，
//!    助手在右键松开、资源管理器右键菜单成为前台后补发 Esc 关闭它。
//!    其它位置（浏览器、编辑器、文件项、任务栏、地址栏等）完全不干预，普通短按右键也照常弹出系统菜单。
//!
//! 3. **读取鼠标选中的文本**：`COPY <等待毫秒>` 在独立 STA 线程里记录剪贴板序号、向当前前台窗口
//!    模拟一次 Ctrl+C、等待剪贴板变化并读出新文本，再把原剪贴板文本还原；终端窗口（Ctrl+C 会变成
//!    中断信号）与前台是本程序时直接跳过。这样「读取选中文本」只需一两百毫秒，且不破坏剪贴板。
//!
//! 进程在程序启动时由 [`prewarm`] 后台预热；异常退出时自动丢弃并在下次请求时重启。

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::error::ShotError;

/// 等待框选的最长时间：用户最多可在遮罩上停留 3 分钟。
pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(180);

/// 助手启动（加载 .NET + 编译遮罩窗口）的超时时间。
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

/// 常驻助手脚本：一次性编译 C# 遮罩窗口、UIA 菜单处理与指令循环，然后由 `HelperProgram::Run` 驱动。
///
/// 协议（全部 ASCII，路径用 base64(UTF-8) 传递以避开中文编码问题）：
/// - 就绪后向 stdout 输出 `READY`；
/// - `SHOT <base64(utf8 输出路径)>` → 回包 `OK <宽> <高>` / `CANCELLED` / `ERROR <base64(utf8 原因)>`；
/// - `COPY <等待毫秒>` → 向前台窗口模拟 Ctrl+C 尝试复制选中文本，回包
///   `TEXT <base64(utf8 文本)>`（成功读取并已还原原剪贴板）/ `NONE`（没有选中文本、前台是终端或本程序）/
///   `ERROR <base64(utf8 原因)>`；
/// - `PRESSBG <x> <y>` → 右键按下瞬间（物理屏幕坐标），**单向通知、不回包**；助手判断是否目录背景并记录；
/// - `LONGPRESSBG` → 长按右键触发，**单向通知、不回包**；若刚才按下的位置是资源管理器 / 桌面空白背景，
///   助手在右键松开后关闭系统右键菜单。
const WORKER_SCRIPT: &str = r##"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type -AssemblyName WindowsBase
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

public static class ExplorerMenu {
    [StructLayout(LayoutKind.Sequential)]
    private struct POINT {
        public int X;
        public int Y;
    }

    [DllImport("user32.dll")] private static extern IntPtr WindowFromPoint(POINT pt);
    [DllImport("user32.dll")] private static extern IntPtr GetAncestor(IntPtr hWnd, uint gaFlags);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetClassName(IntPtr hWnd, System.Text.StringBuilder sb, int maxCount);
    [DllImport("user32.dll")] private static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
    [DllImport("user32.dll")] private static extern short GetAsyncKeyState(int vKey);
    [DllImport("user32.dll")] private static extern void keybd_event(byte bVk, byte bScan, uint dwFlags, UIntPtr dwExtraInfo);
    [DllImport("user32.dll")] private static extern bool SetForegroundWindow(IntPtr hWnd);
    [DllImport("user32.dll")] private static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);
    [DllImport("user32.dll")] private static extern bool AttachThreadInput(uint idAttach, uint idAttachTo, bool fAttach);
    [DllImport("kernel32.dll")] private static extern uint GetCurrentThreadId();

    private static string ClassName(IntPtr hWnd) {
        System.Text.StringBuilder sb = new System.Text.StringBuilder(256);
        GetClassName(hWnd, sb, sb.Capacity);
        return sb.ToString();
    }

    /// 判断屏幕物理坐标是否落在资源管理器目录（或桌面）的空白背景上。
    /// 只认自动化树里没有落在文件/文件夹项（ListItem）上、并且命中 List 容器（项目视图）的情况。
    public static bool IsDirectoryBackgroundAt(int x, int y) {
        POINT pt = new POINT();
        pt.X = x;
        pt.Y = y;
        IntPtr h = WindowFromPoint(pt);
        if (h == IntPtr.Zero) return false;
        IntPtr top = GetAncestor(h, 2);
        string topClass = ClassName(top);
        if (topClass != "CabinetWClass" && topClass != "Progman" && topClass != "WorkerW") return false;
        try {
            var el = System.Windows.Automation.AutomationElement.FromPoint(new System.Windows.Point(x, y));
            if (el == null) return false;
            var walker = System.Windows.Automation.TreeWalker.ControlViewWalker;
            var cur = el;
            for (int i = 0; i < 12 && cur != null; i++) {
                var ct = cur.Current.ControlType;
                string tn = ct == null ? "" : ct.ProgrammaticName;
                string cls = cur.Current.ClassName;
                if (tn == "ControlType.ListItem" || tn == "ControlType.TreeItem"
                    || tn == "ControlType.DataItem" || tn == "ControlType.HeaderItem") return false;
                if (tn == "ControlType.List" && (cls == "UIItemsView" || cls == "SysListView32")) return true;
                cur = walker.GetParent(cur);
            }
            return false;
        } catch {
            return false;
        }
    }

    private static bool ForegroundIsExplorer() {
        IntPtr fg = GetForegroundWindow();
        if (fg == IntPtr.Zero) return false;
        uint pid;
        GetWindowThreadProcessId(fg, out pid);
        if (pid == 0) return false;
        try {
            return System.Diagnostics.Process.GetProcessById((int)pid).ProcessName.ToLowerInvariant() == "explorer";
        } catch {
            return false;
        }
    }

    private static void SendEscape() {
        keybd_event(0x1B, 0, 0, UIntPtr.Zero);
        Thread.Sleep(15);
        keybd_event(0x1B, 0, 2, UIntPtr.Zero);
    }

    private static void FocusExplorer(IntPtr hWnd) {
        if (hWnd == IntPtr.Zero) return;
        try {
            IntPtr fg = GetForegroundWindow();
            uint fgPid;
            uint fgThread = GetWindowThreadProcessId(fg, out fgPid);
            uint curThread = GetCurrentThreadId();
            if (fgThread != 0 && fgThread != curThread) AttachThreadInput(curThread, fgThread, true);
            ShowWindow(hWnd, 5);
            SetForegroundWindow(hWnd);
            if (fgThread != 0 && fgThread != curThread) AttachThreadInput(curThread, fgThread, false);
        } catch { }
    }

    private static IntPtr armedRoot = IntPtr.Zero;
    private static int armedTick = 0;

    /// 右键按下瞬间（面板还没弹出）记录光标下的目录背景目标窗口；不弹面板也不做任何输入拦截。
    public static void ArmAt(int x, int y) {
        IntPtr root = IntPtr.Zero;
        try {
            if (IsDirectoryBackgroundAt(x, y)) {
                POINT pt = new POINT();
                pt.X = x;
                pt.Y = y;
                root = GetAncestor(WindowFromPoint(pt), 2);
            }
        } catch {
            root = IntPtr.Zero;
        }
        armedRoot = root;
        armedTick = Environment.TickCount;
    }

    /// 长按触发：仅当本次右键按下起点在目录背景（3 秒内记录）时，安排松开后关闭系统右键菜单。
    public static void ScheduleDismissArmed() {
        IntPtr root = armedRoot;
        int tick = armedTick;
        armedRoot = IntPtr.Zero;
        if (root == IntPtr.Zero) return;
        int age = unchecked(Environment.TickCount - tick);
        if (age < 0 || age > 3000) return;
        ScheduleDismiss(root);
    }

    /// 等右键松开、资源管理器菜单出现并成为前台后，用 Esc 关闭它。
    private static void ScheduleDismiss(IntPtr root) {
        Thread t = new Thread(() => {
            // 长按触发时按键通常还按着：等它松开（最多 8 秒）
            int waited = 0;
            while (waited < 8000 && (GetAsyncKeyState(0x02) & 0x8000) != 0) {
                Thread.Sleep(8);
                waited += 8;
            }
            // 右键菜单在松开后才出现并让资源管理器成为前台；最多等 450ms
            bool sent = false;
            for (int i = 0; i < 45; i++) {
                if (ForegroundIsExplorer()) {
                    Thread.Sleep(25);
                    SendEscape();
                    sent = true;
                    break;
                }
                Thread.Sleep(10);
            }
            if (!sent) {
                // 前台仍停在快捷面板（系统菜单可能弹在面板后面）：把资源管理器切回前台，
                // 系统菜单失活会自动关闭；再补一次 Esc 确保收起。
                FocusExplorer(root);
                Thread.Sleep(80);
                if (ForegroundIsExplorer()) SendEscape();
            } else {
                // XAML 菜单偶尔第一次 Esc 后才真正激活：若前台仍是资源管理器再补一次
                Thread.Sleep(70);
                if (ForegroundIsExplorer()) SendEscape();
            }
        });
        t.IsBackground = true;
        t.Start();
    }
}

public static class HelperProgram {
    private static Form messageForm;
    private static readonly object writeLock = new object();

    private static void WriteLine(string text) {
        lock (writeLock) {
            Console.Out.WriteLine(text);
            Console.Out.Flush();
        }
    }

    private static string Error(string message) {
        return "ERROR " + Convert.ToBase64String(System.Text.Encoding.UTF8.GetBytes(message));
    }

    private static void HandleLine(string line) {
        if (line == null) {
            try { messageForm.BeginInvoke((Action)(() => Application.ExitThread())); } catch { }
            return;
        }
        line = line.Trim();
        if (line.Length == 0) return;
        if (line.StartsWith("TARGET ")) {
            // 调试 / 测试用：查询物理坐标是否落在资源管理器目录背景上，回包 BG 或 NO。
            string[] parts = line.Substring(7).Split(' ');
            int tx, ty;
            if (parts.Length >= 2 && int.TryParse(parts[0], out tx) && int.TryParse(parts[1], out ty)) {
                try {
                    messageForm.BeginInvoke((Action)(() => {
                        bool bg = false;
                        try { bg = ExplorerMenu.IsDirectoryBackgroundAt(tx, ty); } catch { }
                        WriteLine(bg ? "BG" : "NO");
                    }));
                } catch (Exception ex) {
                    WriteLine(Error(ex.Message));
                }
            } else {
                WriteLine(Error("非法的坐标"));
            }
            return;
        }
        if (line.StartsWith("PRESSBG ")) {
            // 右键按下瞬间：记录光标下是否是资源管理器目录背景（此时快捷面板还没弹出，光标下仍是原窗口）。
            // 单向通知，不回复任何内容。
            string[] parts = line.Substring(8).Split(' ');
            int px, py;
            if (parts.Length >= 2 && int.TryParse(parts[0], out px) && int.TryParse(parts[1], out py)) {
                try {
                    messageForm.BeginInvoke((Action)(() => {
                        try { ExplorerMenu.ArmAt(px, py); } catch { }
                    }));
                } catch { }
            }
            return;
        }
        if (line == "LONGPRESSBG") {
            // 长按触发：若刚才按下的起点在目录背景，安排在右键松开后关闭系统右键菜单。
            // 单向通知，不回复任何内容。
            try {
                messageForm.BeginInvoke((Action)(() => {
                    try { ExplorerMenu.ScheduleDismissArmed(); } catch { }
                }));
            } catch { }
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
    }
}

"@ -ReferencedAssemblies System.Windows.Forms, System.Drawing, UIAutomationClient, UIAutomationTypes, WindowsBase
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

/// 构造 `PRESSBG` 单向通知行（物理屏幕坐标，允许负数以支持多屏虚拟桌面）。
fn press_guard_line(x: i32, y: i32) -> String {
    format!("PRESSBG {x} {y}\n")
}

/// 尽力向已就绪的常驻助手写入一行单向通知；未就绪 / 正忙 / 已退出时直接忽略，绝不阻塞调用方。
fn send_async_line(line: &str) {
    let Ok(mut guard) = slot().try_lock() else {
        return;
    };
    let Some(worker) = guard.as_mut() else {
        return;
    };
    if let Err(e) = worker
        .stdin
        .write_all(line.as_bytes())
        .and_then(|()| worker.stdin.flush())
    {
        log::debug!("向常驻助手发送通知失败（{}）：{e}", line.trim());
        guard.take();
    }
}

/// 右键按下瞬间通知常驻助手记录起点：若光标下是资源管理器 / 桌面的空白目录背景，
/// 之后长按触发时助手会在右键松开后关闭系统右键菜单；其它位置不干预。
pub(crate) fn note_right_press(x: i32, y: i32) {
    send_async_line(&press_guard_line(x, y));
}

/// 长按右键触发时通知常驻助手：若刚才按下的起点是目录空白背景，则在右键松开后关闭系统右键菜单。
pub(crate) fn dismiss_explorer_menu_on_release() {
    send_async_line("LONGPRESSBG\n");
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

/// 确保助手进程已启动并就绪（加载 .NET、编译遮罩窗口与 UIA 菜单处理完成）。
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

    // 脚本较长（C# 遮罩窗体 + UIA 菜单处理 + 指令循环），-EncodedCommand 会超过 Windows 命令行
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
    fn press_guard_line_carries_physical_coordinates() {
        assert_eq!(press_guard_line(2958, 1344), "PRESSBG 2958 1344\n");
        assert_eq!(press_guard_line(-100, 20), "PRESSBG -100 20\n");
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
    fn warm_worker_answers_target_query() {
        let mut worker = spawn_worker().expect("应能启动常驻助手");
        wait_ready(&worker).expect("常驻助手应报告 READY");
        worker
            .stdin
            .write_all(b"TARGET 5 5\n")
            .and_then(|()| worker.stdin.flush())
            .expect("应能写入 TARGET 指令");
        let reply = worker
            .lines
            .recv_timeout(Duration::from_secs(5))
            .expect("应收到 TARGET 回包");
        assert!(
            reply == "BG" || reply == "NO",
            "TARGET 回包应为 BG 或 NO，实际：{reply}"
        );
    }
}
