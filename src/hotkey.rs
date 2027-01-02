//! 全局「长按右键」检测。
//!
//! 实现分为两层：
//!
//! - [`HoldDetector`]：纯状态机，输入是「当前右键是否按下」与时间戳，输出是「本次长按是否刚触发」。
//!   不依赖系统接口，可完整单元测试。
//! - [`InputWatcher`]：后台线程每 12ms 轮询一次全局鼠标状态（`device_query`），把按下状态喂给
//!   状态机；触发时回调光标物理坐标。不注册任何全局鼠标钩子、不阻塞任何输入，也不需要 `unsafe`。
//!
//! 说明：轮询方案无法在系统层面拦截右键消息。面板会在触发瞬间出现在光标下方并抢占焦点，
//! 大多数情况下右键松开落在面板上、下层程序收不到完整右键；资源管理器目录背景与桌面背景
//! 会强制捕获鼠标并在松开时弹出系统右键菜单，所以触发时额外通知常驻助手（[`crate::helper`]）
//! 只对这一种场景在松开后关闭系统菜单，其它位置完全不做拦截、正常处理。

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use device_query::{DeviceQuery, DeviceState};

/// 轮询间隔（毫秒）。
pub const POLL_INTERVAL_MS: u64 = 12;

/// `device_query` 中按键的索引（1 起始：1 左键、2 右键）。
const LEFT_BUTTON_INDEX: usize = 1;
const RIGHT_BUTTON_INDEX: usize = 2;

/// 输入监听线程发出的事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatcherEvent {
    /// 长按右键达成，携带光标物理像素坐标。
    LongPress {
        /// 物理像素 x。
        x: i32,
        /// 物理像素 y。
        y: i32,
    },
    /// 面板可见期间，光标在面板窗口矩形之外按下了鼠标左键（用于「点击面板外关闭」）。
    OutsideLeftClick {
        /// 点击位置物理像素 x。
        x: i32,
        /// 点击位置物理像素 y。
        y: i32,
    },
}

/// 判断光标是否位于给定矩形之外（矩形为 `[left, top, right, bottom)`，物理像素）。
#[must_use]
pub fn is_outside_rect(x: i32, y: i32, rect: (i32, i32, i32, i32)) -> bool {
    x < rect.0 || x >= rect.2 || y < rect.1 || y >= rect.3
}

/// 长按判定状态机。
///
/// # Examples
///
/// ```
/// use quicker_panel::hotkey::HoldDetector;
///
/// let mut detector = HoldDetector::new(400);
/// assert!(!detector.update(true, 0));      // 刚按下
/// assert!(!detector.update(true, 399));    // 还没到阈值
/// assert!(detector.update(true, 400));     // 到达阈值：触发一次
/// assert!(!detector.update(true, 450));    // 持续按住不会重复触发
/// assert!(!detector.update(false, 460));   // 松开
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoldDetector {
    threshold_ms: u64,
    held_since: Option<u64>,
    fired: bool,
}

impl HoldDetector {
    /// 创建状态机；阈值最小按 1ms 处理。
    #[must_use]
    pub fn new(threshold_ms: u64) -> Self {
        Self {
            threshold_ms: threshold_ms.max(1),
            held_since: None,
            fired: false,
        }
    }

    /// 调整触发阈值（运行中允许用户改设置）。
    pub fn set_threshold(&mut self, threshold_ms: u64) {
        self.threshold_ms = threshold_ms.max(1);
    }

    /// 当前阈值（毫秒）。
    #[must_use]
    pub fn threshold_ms(&self) -> u64 {
        self.threshold_ms
    }

    /// 是否正处于一次已触发但尚未松开的按住中。
    #[must_use]
    pub fn is_fired(&self) -> bool {
        self.fired
    }

    /// 喂入一次采样。返回 `true` 表示「长按刚刚达成」，每次按住最多返回一次 `true`。
    pub fn update(&mut self, pressed: bool, now_ms: u64) -> bool {
        if !pressed {
            self.held_since = None;
            self.fired = false;
            return false;
        }
        match self.held_since {
            None => {
                self.held_since = Some(now_ms);
                false
            }
            Some(since) => {
                if !self.fired && now_ms.saturating_sub(since) >= self.threshold_ms {
                    self.fired = true;
                    true
                } else {
                    false
                }
            }
        }
    }
}

/// 后台输入监听句柄；丢弃或调用 [`InputWatcher::stop`] 会结束监听线程。
pub struct InputWatcher {
    stop: Arc<AtomicBool>,
    suppress: Arc<AtomicBool>,
    threshold: Arc<AtomicU64>,
    outside_armed: Arc<AtomicBool>,
    outside_rect: Arc<[AtomicI32; 4]>,
    handle: Option<JoinHandle<()>>,
}

impl InputWatcher {
    /// 启动后台监听线程。
    ///
    /// 检测到长按右键时回调 [`WatcherEvent::LongPress`]（携带触发瞬间的光标物理像素坐标）；
    /// 通过 [`Self::set_outside_close`] 登记窗口矩形后，若左键在矩形外按下则回调
    /// [`WatcherEvent::OutsideLeftClick`]。线程创建失败或系统查询不可用时只记录日志，不 panic。
    #[must_use]
    pub fn spawn(
        initial_threshold_ms: u64,
        on_event: impl Fn(WatcherEvent) + Send + 'static,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let suppress = Arc::new(AtomicBool::new(false));
        let threshold = Arc::new(AtomicU64::new(initial_threshold_ms.max(1)));
        let outside_armed = Arc::new(AtomicBool::new(false));
        let outside_rect = Arc::new([
            AtomicI32::new(0),
            AtomicI32::new(0),
            AtomicI32::new(0),
            AtomicI32::new(0),
        ]);

        let stop_bg = stop.clone();
        let suppress_bg = suppress.clone();
        let threshold_bg = threshold.clone();
        let armed_bg = outside_armed.clone();
        let rect_bg = outside_rect.clone();

        let thread_result = thread::Builder::new()
            .name("quicker-input-watcher".to_owned())
            .spawn(move || {
                let Some(device) = DeviceState::checked_new() else {
                    log::error!("当前系统不支持全局鼠标查询，长按右键呼出面板不可用");
                    return;
                };
                let start = Instant::now();
                let mut detector = HoldDetector::new(threshold_bg.load(Ordering::Relaxed));
                let mut prev_left_down = false;
                let mut prev_right_down = false;
                while !stop_bg.load(Ordering::Relaxed) {
                    let wanted = threshold_bg.load(Ordering::Relaxed);
                    if wanted != detector.threshold_ms() {
                        detector.set_threshold(wanted);
                    }
                    let mouse = device.get_mouse();
                    let right_down = mouse
                        .button_pressed
                        .get(RIGHT_BUTTON_INDEX)
                        .copied()
                        .unwrap_or(false);
                    let suppressed = suppress_bg.load(Ordering::Relaxed);
                    if right_down && !prev_right_down && !suppressed {
                        // 右键按下瞬间（面板尚未弹出、光标下仍是原窗口）让助手判断是否目录背景。
                        crate::helper::note_right_press(mouse.coords.0, mouse.coords.1);
                    }
                    prev_right_down = right_down;
                    let pressed = right_down && !suppressed;
                    let now_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
                    if detector.update(pressed, now_ms) {
                        // 只有刚才按下位置是资源管理器 / 桌面空白背景时，助手才会在右键松开后关闭系统右键菜单；
                        // 其它位置（浏览器、编辑器、文件项、任务栏等）完全不干预。
                        crate::helper::dismiss_explorer_menu_on_release();
                        on_event(WatcherEvent::LongPress {
                            x: mouse.coords.0,
                            y: mouse.coords.1,
                        });
                    }

                    // 左键「按下沿」：面板可见时点在面板窗口之外 → 通知 UI 关闭面板
                    let left_down = mouse
                        .button_pressed
                        .get(LEFT_BUTTON_INDEX)
                        .copied()
                        .unwrap_or(false);
                    if left_down && !prev_left_down && armed_bg.load(Ordering::Relaxed) {
                        let rect = (
                            rect_bg[0].load(Ordering::Relaxed),
                            rect_bg[1].load(Ordering::Relaxed),
                            rect_bg[2].load(Ordering::Relaxed),
                            rect_bg[3].load(Ordering::Relaxed),
                        );
                        if is_outside_rect(mouse.coords.0, mouse.coords.1, rect) {
                            on_event(WatcherEvent::OutsideLeftClick {
                                x: mouse.coords.0,
                                y: mouse.coords.1,
                            });
                        }
                    }
                    prev_left_down = left_down;

                    thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
                }
            });

        let handle = match thread_result {
            Ok(handle) => Some(handle),
            Err(e) => {
                log::error!("启动输入监听线程失败：{e}");
                None
            }
        };

        Self {
            stop,
            suppress,
            threshold,
            outside_armed,
            outside_rect,
            handle,
        }
    }

    /// 登记（或清除）「点击窗口外关闭」的窗口矩形（物理像素，`[left, top, right, bottom)`）。
    ///
    /// 传入 `Some(rect)` 后，左键在矩形外按下会触发 [`WatcherEvent::OutsideLeftClick`]；
    /// 传入 `None` 关闭该行为（管理窗口、隐藏状态或系统对话框打开时）。
    pub fn set_outside_close(&self, rect: Option<(i32, i32, i32, i32)>) {
        match rect {
            Some((left, top, right, bottom)) => {
                self.outside_rect[0].store(left, Ordering::Relaxed);
                self.outside_rect[1].store(top, Ordering::Relaxed);
                self.outside_rect[2].store(right, Ordering::Relaxed);
                self.outside_rect[3].store(bottom, Ordering::Relaxed);
                self.outside_armed.store(true, Ordering::Relaxed);
            }
            None => self.outside_armed.store(false, Ordering::Relaxed),
        }
    }

    /// 更新长按触发阈值（毫秒），下一轮轮询即生效。
    pub fn set_threshold(&self, ms: u64) {
        self.threshold.store(ms.max(1), Ordering::Relaxed);
    }

    /// 设置是否暂停检测（窗口可见时暂停，避免在面板上右键长按再次触发）。
    pub fn set_suppressed(&self, suppressed: bool) {
        self.suppress.store(suppressed, Ordering::Relaxed);
    }

    /// 停止并等待监听线程退出；可重复调用。
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            if handle.join().is_err() {
                log::warn!("输入监听线程异常结束");
            }
        }
    }
}

impl Drop for InputWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fires_once_after_threshold() {
        let mut d = HoldDetector::new(300);
        assert!(!d.update(true, 1_000));
        assert!(!d.update(true, 1_299));
        assert!(d.update(true, 1_300));
        assert!(d.is_fired());
        for t in [1_350, 1_400, 2_000] {
            assert!(!d.update(true, t), "按住期间不应重复触发");
        }
    }

    #[test]
    fn quick_click_never_fires() {
        let mut d = HoldDetector::new(300);
        assert!(!d.update(true, 0));
        assert!(!d.update(true, 80));
        assert!(!d.update(false, 90));
        assert!(!d.is_fired());
    }

    #[test]
    fn release_resets_and_second_hold_fires_again() {
        let mut d = HoldDetector::new(200);
        assert!(!d.update(true, 0));
        assert!(d.update(true, 200));
        assert!(!d.update(false, 210));
        assert!(!d.update(true, 300));
        assert!(!d.update(true, 450));
        assert!(d.update(true, 500));
        assert!(!d.update(true, 520));
    }

    #[test]
    fn threshold_change_applies_live() {
        let mut d = HoldDetector::new(500);
        assert!(!d.update(true, 0));
        d.set_threshold(100);
        assert_eq!(d.threshold_ms(), 100);
        assert!(d.update(true, 120));
        d.set_threshold(0);
        assert_eq!(d.threshold_ms(), 1, "阈值下限为 1ms");
    }

    #[test]
    fn time_going_backwards_does_not_trigger() {
        let mut d = HoldDetector::new(100);
        assert!(!d.update(true, 500));
        assert!(
            !d.update(true, 100),
            "时间回退时 saturating_sub 归零，不应触发"
        );
    }

    #[test]
    fn watcher_starts_and_stops_cleanly() {
        let mut watcher = InputWatcher::spawn(300, |_ev| {});
        watcher.set_threshold(250);
        watcher.set_suppressed(true);
        watcher.set_suppressed(false);
        watcher.set_outside_close(Some((0, 0, 100, 100)));
        watcher.set_outside_close(None);
        watcher.stop();
        watcher.stop(); // 重复停止无副作用
    }

    #[test]
    fn outside_rect_detection_covers_edges() {
        let rect = (100, 200, 700, 800);
        assert!(!is_outside_rect(100, 200, rect), "左上角属于窗口内");
        assert!(!is_outside_rect(699, 799, rect));
        assert!(is_outside_rect(99, 200, rect));
        assert!(is_outside_rect(100, 199, rect));
        assert!(is_outside_rect(700, 799, rect), "右边界不含");
        assert!(is_outside_rect(500, 800, rect), "下边界不含");
        assert!(is_outside_rect(-10, 300, rect));
    }

    #[test]
    fn watcher_event_variants_are_copyable() {
        let ev = WatcherEvent::LongPress { x: 1, y: 2 };
        let copied = ev;
        assert_eq!(ev, copied);
        assert_ne!(ev, WatcherEvent::OutsideLeftClick { x: 1, y: 2 });
        assert_eq!(
            WatcherEvent::OutsideLeftClick { x: 3, y: 4 },
            WatcherEvent::OutsideLeftClick { x: 3, y: 4 }
        );
    }
}
