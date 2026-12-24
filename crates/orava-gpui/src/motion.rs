//! 统一 GPUI 动效原语模块（严格对齐 `docs/ui-design.md` §9.1 & §9.2）：
//! - 规范时长与精确三次贝塞尔缓动纯函数
//! - 支持中断重定位的轻量 `Tween` 与暖灰保真色值线性插值 `lerp_rgba`
//! - 帧率无关指数阻尼 `SmoothScroller`（残差 < 0.5px 自动收停，零空转）
//! - 结合 GPUI `cx.reduce_motion()` 与 Windows `SPI_GETCLIENTAREAANIMATION` 的减少动态效果判断

use gpui::Rgba;
use std::time::Instant;

/// 悬停颜色变化、操作按钮淡入（80 ms）
pub const DURATION_INSTANT_MS: f32 = 80.0;
/// 面板退出、按下反馈（120 ms）
pub const DURATION_FAST_MS: f32 = 120.0;
/// 面板呼出、选中胶囊滑行、开关滑块、红松鼠悬停探出（180 ms）
pub const DURATION_BASE_MS: f32 = 180.0;
/// 面板宽度伸缩（220 ms）
pub const DURATION_PANEL_WIDTH_MS: f32 = 220.0;

/// 阻尼滚动自动收停阈值（逻辑 px）
pub const SMOOTH_SCROLL_EPSILON: f32 = 0.5;
/// 阻尼滚动默认衰减速率（1/s，约 160–200ms 自然停稳）
pub const SMOOTH_SCROLL_STIFFNESS: f32 = 18.0;

#[inline]
fn sample_cubic(a: f32, b: f32, t: f32) -> f32 {
    let inv = 1.0 - t;
    3.0 * inv * inv * t * a + 3.0 * inv * t * t * b + t * t * t
}

#[inline]
fn sample_cubic_derivative(a: f32, b: f32, t: f32) -> f32 {
    let inv = 1.0 - t;
    3.0 * inv * inv * a + 6.0 * inv * t * (b - a) + 3.0 * t * t * (1.0 - b)
}

/// 精确求解标准 CSS `cubic-bezier(x1, y1, x2, y2)`：牛顿迭代优先，必要时退回二分，精度 < 1e-6。
pub fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let mut t = x;
    for _ in 0..8 {
        let err = sample_cubic(x1, x2, t) - x;
        if err.abs() < 1e-6 {
            return sample_cubic(y1, y2, t);
        }
        let d = sample_cubic_derivative(x1, x2, t);
        if d.abs() < 1e-6 {
            break;
        }
        let next = t - err / d;
        if !(0.0..=1.0).contains(&next) {
            break;
        }
        t = next;
    }
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    for _ in 0..22 {
        let mid = 0.5 * (lo + hi);
        if sample_cubic(x1, x2, mid) < x {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    sample_cubic(y1, y2, 0.5 * (lo + hi))
}

/// `--ease-standard`: `cubic-bezier(0.2, 0, 0, 1)`（进入与状态变化）
pub fn ease_standard(t: f32) -> f32 {
    cubic_bezier(0.2, 0.0, 0.0, 1.0, t)
}

/// `--ease-exit`: `cubic-bezier(0.3, 0, 1, 1)`（面板收起退出）
pub fn ease_exit(t: f32) -> f32 {
    cubic_bezier(0.3, 0.0, 1.0, 1.0, t)
}

/// 面板宽度伸缩缓动：`cubic-bezier(0.22, 1, 0.36, 1)`
pub fn ease_panel_width(t: f32) -> f32 {
    cubic_bezier(0.22, 1.0, 0.36, 1.0, t)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Easing {
    Standard,
    Exit,
    PanelWidth,
    #[allow(dead_code)]
    Linear,
}

impl Easing {
    pub fn apply(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::Standard => ease_standard(t),
            Self::Exit => ease_exit(t),
            Self::PanelWidth => ease_panel_width(t),
            Self::Linear => t,
        }
    }
}

/// 轻量标量插值状态机：支持中断重定位（`retarget` 从实时插值位置平滑转向，连点不跳帧），到点自动停帧。
#[derive(Clone, Copy, Debug)]
pub struct Tween {
    from: f32,
    to: f32,
    started_at: Instant,
    duration_ms: f32,
    easing: Easing,
    active: bool,
}

impl Tween {
    pub fn settled(value: f32) -> Self {
        Self {
            from: value,
            to: value,
            started_at: Instant::now(),
            duration_ms: 0.0,
            easing: Easing::Standard,
            active: false,
        }
    }

    pub fn new(from: f32, to: f32, now: Instant, duration_ms: f32, easing: Easing) -> Self {
        if (to - from).abs() < 1e-4 || duration_ms <= 0.0 {
            return Self {
                from: to,
                to,
                started_at: now,
                duration_ms: 0.0,
                easing,
                active: false,
            };
        }
        Self {
            from,
            to,
            started_at: now,
            duration_ms,
            easing,
            active: true,
        }
    }

    /// 立即落位到指定值并停止动画。
    pub fn snap(&mut self, value: f32) {
        self.from = value;
        self.to = value;
        self.duration_ms = 0.0;
        self.active = false;
    }

    /// 中断重定位：从当前时刻的实时插值位置无缝平滑转向 `next`。
    pub fn retarget(&mut self, next: f32, now: Instant, duration_ms: f32, easing: Easing) {
        if self.active && (self.to - next).abs() < 1e-4 && self.easing == easing {
            return;
        }
        let current = self.value(now);
        if (next - current).abs() < 1e-4 || duration_ms <= 0.0 {
            self.from = next;
            self.to = next;
            self.started_at = now;
            self.duration_ms = 0.0;
            self.easing = easing;
            self.active = false;
            return;
        }
        self.from = current;
        self.to = next;
        self.started_at = now;
        self.duration_ms = duration_ms;
        self.easing = easing;
        self.active = true;
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    pub fn value(&self, now: Instant) -> f32 {
        if !self.active || self.duration_ms <= 0.0 {
            return self.to;
        }
        let elapsed_ms = now.saturating_duration_since(self.started_at).as_secs_f32() * 1000.0;
        if elapsed_ms >= self.duration_ms {
            return self.to;
        }
        let raw_t = (elapsed_ms / self.duration_ms).clamp(0.0, 1.0);
        self.from + (self.to - self.from) * self.easing.apply(raw_t)
    }

    pub fn is_active(&self, now: Instant) -> bool {
        if !self.active || self.duration_ms <= 0.0 {
            return false;
        }
        let elapsed_ms = now.saturating_duration_since(self.started_at).as_secs_f32() * 1000.0;
        elapsed_ms < self.duration_ms
    }

    /// 采样当前值并在动画完成时自动归位停帧，返回 `(当前值, 是否仍需继续请求下一帧)`。
    pub fn sample(&mut self, now: Instant) -> (f32, bool) {
        if !self.active || self.duration_ms <= 0.0 {
            self.active = false;
            return (self.to, false);
        }
        let elapsed_ms = now.saturating_duration_since(self.started_at).as_secs_f32() * 1000.0;
        if elapsed_ms >= self.duration_ms {
            self.from = self.to;
            self.active = false;
            return (self.to, false);
        }
        let raw_t = (elapsed_ms / self.duration_ms).clamp(0.0, 1.0);
        let value = self.from + (self.to - self.from) * self.easing.apply(raw_t);
        (value, true)
    }
}

/// 线性色值插值：当端点均为暖灰（`R >= B`）时，插值过程严格保持暖灰不发蓝。
pub fn lerp_rgba(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    Rgba {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

/// 帧率无关指数阻尼滚动状态机：每帧按实际 `dt` 收敛 `1 - exp(-k * dt)`，残差 `< 0.5px` 自动 snap 并停帧。
#[derive(Clone, Copy, Debug)]
pub struct SmoothScroller {
    current: f32,
    target: f32,
    last_frame: Option<Instant>,
    stiffness: f32,
}

impl Default for SmoothScroller {
    fn default() -> Self {
        Self::new()
    }
}

impl SmoothScroller {
    pub fn new() -> Self {
        Self {
            current: 0.0,
            target: 0.0,
            last_frame: None,
            stiffness: SMOOTH_SCROLL_STIFFNESS,
        }
    }

    pub fn current(&self) -> f32 {
        self.current
    }

    pub fn target(&self) -> f32 {
        self.target
    }

    /// 1:1 跟手拖动或视图重置时立即同步并停止阻尼刷新。
    pub fn snap(&mut self, pos: f32) {
        self.current = pos;
        self.target = pos;
        self.last_frame = None;
    }

    pub fn clamp_bounds(&mut self, min_val: f32, max_val: f32) {
        let lo = min_val.min(max_val);
        let hi = min_val.max(max_val);
        self.current = self.current.clamp(lo, hi);
        self.target = self.target.clamp(lo, hi);
        if (self.target - self.current).abs() < SMOOTH_SCROLL_EPSILON {
            self.current = self.target;
            self.last_frame = None;
        }
    }

    pub fn set_target(&mut self, target: f32, now: Instant, reduce_motion: bool) {
        if reduce_motion || (target - self.current).abs() < SMOOTH_SCROLL_EPSILON {
            self.snap(target);
            return;
        }
        self.target = target;
        if self.last_frame.is_none() {
            self.last_frame = Some(now);
        }
    }

    pub fn add_delta(
        &mut self,
        delta: f32,
        min_val: f32,
        max_val: f32,
        now: Instant,
        reduce_motion: bool,
    ) {
        let lo = min_val.min(max_val);
        let hi = min_val.max(max_val);
        let next = (self.target + delta).clamp(lo, hi);
        self.set_target(next, now, reduce_motion);
    }

    pub fn is_active(&self) -> bool {
        self.last_frame.is_some() && (self.target - self.current).abs() >= SMOOTH_SCROLL_EPSILON
    }

    /// 推进一帧阻尼收敛，返回 `(当前滚动位置, 是否仍需继续请求下一帧)`。
    pub fn step(&mut self, now: Instant) -> (f32, bool) {
        if (self.target - self.current).abs() < SMOOTH_SCROLL_EPSILON {
            self.current = self.target;
            self.last_frame = None;
            return (self.current, false);
        }
        let dt = self
            .last_frame
            .map_or(1.0 / 120.0, |prev| {
                now.saturating_duration_since(prev).as_secs_f32()
            })
            .clamp(0.0, 0.05);
        self.last_frame = Some(now);
        let factor = 1.0 - (-self.stiffness * dt).exp();
        self.current += (self.target - self.current) * factor;
        if (self.target - self.current).abs() < SMOOTH_SCROLL_EPSILON {
            self.current = self.target;
            self.last_frame = None;
            return (self.current, false);
        }
        (self.current, true)
    }
}

/// 统一判定是否应启用「减少动态效果」：结合 GPUI 偏好与 Windows 系统设置。
pub fn should_reduce_motion(cx: &gpui::App) -> bool {
    cx.reduce_motion() || crate::native::prefers_reduced_motion()
}

#[cfg(test)]
mod tests {
    use super::{
        DURATION_BASE_MS, Easing, SMOOTH_SCROLL_EPSILON, SmoothScroller, Tween, ease_exit,
        ease_panel_width, ease_standard, lerp_rgba,
    };
    use crate::theme::Palette;
    use std::time::{Duration, Instant};

    #[test]
    fn bezier_easings_hit_exact_endpoints_and_are_monotonically_increasing() {
        for (name, f) in [
            ("standard", ease_standard as fn(f32) -> f32),
            ("exit", ease_exit as fn(f32) -> f32),
            ("panel_width", ease_panel_width as fn(f32) -> f32),
        ] {
            assert_eq!(f(0.0), 0.0, "{name}(0) must be 0");
            assert_eq!(f(1.0), 1.0, "{name}(1) must be 1");
            assert_eq!(f(-0.2), 0.0, "{name}(-0.2) must clamp to 0");
            assert_eq!(f(1.5), 1.0, "{name}(1.5) must clamp to 1");

            let mut prev = 0.0_f32;
            for step in 1..=100 {
                let x = step as f32 / 100.0;
                let y = f(x);
                assert!(
                    y >= prev - 1e-5 && y <= 1.0 + 1e-5,
                    "{name} not monotonic at x={x}: prev={prev}, y={y}"
                );
                prev = y;
            }
        }
        // ease_standard 快速起步（前 25% 时间走过超过半程）
        assert!(ease_standard(0.25) > 0.5);
        // ease_exit 慢起步快收尾（前 50% 时间走过不到半程）
        assert!(ease_exit(0.5) < 0.5);
    }

    #[test]
    fn tween_retarget_continues_smoothly_from_current_position_without_jumping() {
        let t0 = Instant::now();
        let mut tw = Tween::settled(0.0);
        assert!(!tw.is_active(t0));

        tw.retarget(100.0, t0, DURATION_BASE_MS, Easing::Standard);
        assert!(tw.is_active(t0));

        let mid_t = t0 + Duration::from_millis(60);
        let mid_val = tw.value(mid_t);
        assert!(mid_val > 10.0 && mid_val < 95.0, "unexpected mid={mid_val}");

        // 中途折返目标 20.0：起点必须是当前 mid_val，绝不跳回 0 或 100
        tw.retarget(20.0, mid_t, DURATION_BASE_MS, Easing::Standard);
        assert!((tw.value(mid_t) - mid_val).abs() < 1e-3);

        let after_mid = mid_t + Duration::from_millis(60);
        let returning_val = tw.value(after_mid);
        assert!(returning_val < mid_val && returning_val > 20.0);

        // 到达时长终点后自动停帧
        let done_t = mid_t + Duration::from_millis(200);
        let (final_val, active) = tw.sample(done_t);
        assert_eq!(final_val, 20.0);
        assert!(!active);
        assert!(!tw.is_active(done_t));
    }

    #[test]
    fn lerp_rgba_preserves_warm_neutral_surfaces_without_blue_cast() {
        let dark = Palette::new(true);
        for (a, b) in [
            (dark.line, dark.muted),
            (dark.card, dark.hover),
            (dark.track, dark.brand),
        ] {
            for step in 0..=20 {
                let t = step as f32 / 20.0;
                let c = lerp_rgba(a, b, t);
                assert!(
                    c.r >= c.b - 1e-5,
                    "lerp_rgba at t={t} introduced blue cast: r={}, g={}, b={}",
                    c.r,
                    c.g,
                    c.b
                );
            }
        }
    }

    #[test]
    fn smooth_scroller_converges_frame_rate_independently_and_auto_stops() {
        let mut scroller = SmoothScroller::new();
        let t0 = Instant::now();
        scroller.add_delta(-240.0, -1000.0, 0.0, t0, false);
        assert!(scroller.is_active());

        let mut now = t0;
        let mut frames = 0;
        let mut still_active = true;
        while still_active && frames < 120 {
            now += Duration::from_millis(8); // ~120fps
            let (_, active) = scroller.step(now);
            still_active = active;
            frames += 1;
        }
        assert!(
            !still_active,
            "scroller must converge and stop within 1s, residual={}",
            (scroller.target() - scroller.current()).abs()
        );
        assert!((scroller.current() - -240.0).abs() < SMOOTH_SCROLL_EPSILON);
        assert!(!scroller.is_active());

        // 减少动态效果时立即定位且不激活帧循环
        scroller.add_delta(-100.0, -1000.0, 0.0, now, true);
        assert_eq!(scroller.current(), -340.0);
        assert!(!scroller.is_active());
    }
}
