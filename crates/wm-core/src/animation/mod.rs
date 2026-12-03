//! Idle-sleeping cubic ease-out geometry & scrolling viewport interpolation engine.
//!
//! Contract: `is_active()` MUST return `false` whenever no transition is running so
//! `main.rs` disarms the calloop frame timer completely (0.0% idle CPU).
//!
//! Ownership: Worker H1 (`crates/wm-core/src/animation/**`).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use wm_ipc::Rect;

/// Minimum delta below which scroll viewport animations are treated as no-ops.
const SCROLL_EPSILON: f64 = 0.01;

/// Monotonic cubic ease-out curve (`t -> 1 - (1 - t)^3`), clamped to `[0.0, 1.0]`.
#[inline]
pub fn cubic_ease_out(t: f64) -> f64 {
    let clamped = t.clamp(0.0, 1.0);
    1.0 - (1.0 - clamped).powi(3)
}

#[inline]
fn lerp_f64(from: f64, to: f64, factor: f64) -> f64 {
    from + (to - from) * factor
}

#[inline]
fn lerp_i32(from: i32, to: i32, factor: f64) -> i32 {
    lerp_f64(from as f64, to as f64, factor).round() as i32
}

#[inline]
fn lerp_rect(from: Rect, to: Rect, factor: f64) -> Rect {
    Rect::new(
        lerp_i32(from.x, to.x, factor),
        lerp_i32(from.y, to.y, factor),
        lerp_i32(from.width, to.width, factor),
        lerp_i32(from.height, to.height, factor),
    )
}

#[derive(Debug, Clone, Copy)]
struct WindowAnimation {
    from: Rect,
    to: Rect,
    current: Rect,
    started_at: Instant,
    duration: Duration,
}

impl WindowAnimation {
    fn sample_at(&self, now: Instant) -> Rect {
        let elapsed = now.saturating_duration_since(self.started_at);
        if elapsed >= self.duration || self.duration.is_zero() {
            return self.to;
        }
        let progress = elapsed.as_secs_f64() / self.duration.as_secs_f64();
        lerp_rect(self.from, self.to, cubic_ease_out(progress))
    }
}

#[derive(Debug, Clone, Copy)]
struct ScrollAnimation {
    from: f64,
    to: f64,
    current: f64,
    started_at: Instant,
    duration: Duration,
}

impl ScrollAnimation {
    fn sample_at(&self, now: Instant) -> f64 {
        let elapsed = now.saturating_duration_since(self.started_at);
        if elapsed >= self.duration || self.duration.is_zero() {
            return self.to;
        }
        let progress = elapsed.as_secs_f64() / self.duration.as_secs_f64();
        lerp_f64(self.from, self.to, cubic_ease_out(progress))
    }
}

/// Manages active window geometry and scrolling-viewport transitions.
///
/// Automatically prunes completed animations inside [`Self::tick`] so [`Self::is_active`]
/// returns `false` immediately at rest, allowing the compositor event loop to sleep
/// indefinitely with zero CPU usage.
pub struct AnimationEngine {
    enabled: bool,
    duration_ms: u32,
    window_anims: HashMap<u64, WindowAnimation>,
    scroll_anims: HashMap<u32, ScrollAnimation>,
}

impl AnimationEngine {
    pub fn new(enabled: bool, duration_ms: u32) -> Self {
        Self {
            enabled,
            duration_ms,
            window_anims: HashMap::new(),
            scroll_anims: HashMap::new(),
        }
    }

    pub fn reconfigure(&mut self, enabled: bool, duration_ms: u32) {
        self.enabled = enabled;
        self.duration_ms = duration_ms;
        if !self.enabled || self.duration_ms == 0 {
            self.window_anims.clear();
            self.scroll_anims.clear();
        }
    }

    /// Returns `true` only while at least one window or scroll transition is in flight.
    pub fn is_active(&self) -> bool {
        !self.window_anims.is_empty() || !self.scroll_anims.is_empty()
    }

    /// Starts or smoothly retargets a window geometry transition.
    pub fn animate_window(&mut self, window_id: u64, from: Rect, to: Rect, now: Instant) {
        if !self.enabled || self.duration_ms == 0 {
            return;
        }

        let start = self
            .window_anims
            .get(&window_id)
            .map(|anim| anim.sample_at(now))
            .unwrap_or(from);

        if start == to {
            self.window_anims.remove(&window_id);
            return;
        }

        let duration = Duration::from_millis(u64::from(self.duration_ms));
        self.window_anims.insert(
            window_id,
            WindowAnimation {
                from: start,
                to,
                current: start,
                started_at: now,
                duration,
            },
        );
    }

    /// Starts or smoothly retargets a scrolling-layout viewport offset transition.
    pub fn animate_scroll(&mut self, workspace_id: u32, from: f64, to: f64, now: Instant) {
        if !self.enabled || self.duration_ms == 0 {
            return;
        }

        let start = self
            .scroll_anims
            .get(&workspace_id)
            .map(|anim| anim.sample_at(now))
            .unwrap_or(from);

        if (start - to).abs() < SCROLL_EPSILON {
            self.scroll_anims.remove(&workspace_id);
            return;
        }

        let duration = Duration::from_millis(u64::from(self.duration_ms));
        self.scroll_anims.insert(
            workspace_id,
            ScrollAnimation {
                from: start,
                to,
                current: start,
                started_at: now,
                duration,
            },
        );
    }

    pub fn remove_window(&mut self, window_id: u64) {
        self.window_anims.remove(&window_id);
    }

    /// Advances all in-flight animations to `now` and prunes completed transitions.
    ///
    /// Returns `true` if any animation existed/updated during this tick (including the
    /// final tick that prunes the last transition so the caller can snap final positions).
    pub fn tick(&mut self, now: Instant) -> bool {
        if !self.is_active() {
            return false;
        }

        self.window_anims.retain(|_, anim| {
            let elapsed = now.saturating_duration_since(anim.started_at);
            if elapsed >= anim.duration || anim.duration.is_zero() {
                false
            } else {
                anim.current = anim.sample_at(now);
                true
            }
        });

        self.scroll_anims.retain(|_, anim| {
            let elapsed = now.saturating_duration_since(anim.started_at);
            if elapsed >= anim.duration || anim.duration.is_zero() {
                false
            } else {
                anim.current = anim.sample_at(now);
                true
            }
        });

        true
    }

    pub fn current_window_rect(&self, window_id: u64) -> Option<Rect> {
        self.window_anims.get(&window_id).map(|anim| anim.current)
    }

    pub fn current_scroll_offset(&self, workspace_id: u32) -> Option<f64> {
        self.scroll_anims
            .get(&workspace_id)
            .map(|anim| anim.current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cubic_ease_out_is_monotonic_and_concave() {
        assert!((cubic_ease_out(0.0) - 0.0).abs() < 1e-12);
        assert!((cubic_ease_out(0.5) - 0.875).abs() < 1e-12);
        assert!((cubic_ease_out(1.0) - 1.0).abs() < 1e-12);
        assert!((cubic_ease_out(-0.5) - 0.0).abs() < 1e-12);
        assert!((cubic_ease_out(1.5) - 1.0).abs() < 1e-12);

        let mut prev = -1.0;
        for step in 0..=100 {
            let t = step as f64 / 100.0;
            let val = cubic_ease_out(t);
            assert!(val >= prev, "cubic_ease_out regressed at t={t}: {val} < {prev}");
            prev = val;
        }
    }

    #[test]
    fn window_animation_interpolates_monotonically_and_disarms_at_rest() {
        let mut engine = AnimationEngine::new(true, 160);
        assert!(!engine.is_active());

        let t0 = Instant::now();
        let from = Rect::new(0, 0, 400, 300);
        let to = Rect::new(200, 100, 800, 600);
        engine.animate_window(1, from, to, t0);

        assert!(engine.is_active());
        assert_eq!(engine.current_window_rect(1), Some(from));

        let mut prev = from;
        for ms in [20u64, 40, 80, 120, 150] {
            let now = t0 + Duration::from_millis(ms);
            assert!(engine.tick(now));
            assert!(engine.is_active());
            let cur = engine.current_window_rect(1).expect("animation should remain active");
            assert!(cur.x >= prev.x && cur.x <= to.x);
            assert!(cur.y >= prev.y && cur.y <= to.y);
            assert!(cur.width >= prev.width && cur.width <= to.width);
            assert!(cur.height >= prev.height && cur.height <= to.height);
            prev = cur;
        }

        // At 50% duration (80ms), cubic ease-out is 0.875 of the way to target.
        let mid_engine_t = t0 + Duration::from_millis(80);
        let mut check_mid = AnimationEngine::new(true, 160);
        check_mid.animate_window(1, from, to, t0);
        assert!(check_mid.tick(mid_engine_t));
        assert_eq!(
            check_mid.current_window_rect(1),
            Some(Rect::new(175, 88, 750, 563))
        );

        // Final tick at duration completes and prunes the animation.
        assert!(engine.tick(t0 + Duration::from_millis(160)));
        assert!(!engine.is_active());
        assert_eq!(engine.current_window_rect(1), None);

        // Subsequent ticks while idle return false and stay inactive.
        assert!(!engine.tick(t0 + Duration::from_millis(176)));
        assert!(!engine.is_active());
    }

    #[test]
    fn disabled_or_zero_duration_skips_and_clears_animations() {
        let t0 = Instant::now();
        let a = Rect::new(0, 0, 100, 100);
        let b = Rect::new(200, 200, 300, 300);

        let mut disabled = AnimationEngine::new(false, 160);
        disabled.animate_window(1, a, b, t0);
        disabled.animate_scroll(1, 0.0, 400.0, t0);
        assert!(!disabled.is_active());
        assert!(!disabled.tick(t0 + Duration::from_millis(16)));

        let mut zero_dur = AnimationEngine::new(true, 0);
        zero_dur.animate_window(1, a, b, t0);
        zero_dur.animate_scroll(1, 0.0, 400.0, t0);
        assert!(!zero_dur.is_active());

        let mut active = AnimationEngine::new(true, 200);
        active.animate_window(1, a, b, t0);
        active.animate_scroll(2, 0.0, 500.0, t0);
        assert!(active.is_active());

        active.reconfigure(false, 200);
        assert!(!active.is_active());
        assert_eq!(active.current_window_rect(1), None);
        assert_eq!(active.current_scroll_offset(2), None);

        active.reconfigure(true, 200);
        active.animate_window(1, a, b, t0);
        assert!(active.is_active());
        active.reconfigure(true, 0);
        assert!(!active.is_active());
    }

    #[test]
    fn noop_animations_are_ignored() {
        let mut engine = AnimationEngine::new(true, 160);
        let t0 = Instant::now();
        let rect = Rect::new(10, 20, 640, 480);

        engine.animate_window(1, rect, rect, t0);
        engine.animate_scroll(1, 120.0, 120.005, t0);

        assert!(!engine.is_active());
        assert_eq!(engine.current_window_rect(1), None);
        assert_eq!(engine.current_scroll_offset(1), None);
    }

    #[test]
    fn mid_flight_retargeting_starts_from_current_interpolated_rect() {
        let mut engine = AnimationEngine::new(true, 200);
        let t0 = Instant::now();
        let start = Rect::new(0, 0, 200, 200);
        let first_target = Rect::new(400, 0, 200, 200);
        let second_target = Rect::new(100, 300, 600, 400);

        engine.animate_window(7, start, first_target, t0);

        // Advance to 50% (100ms): x = 400 * 0.875 = 350.
        let t_mid = t0 + Duration::from_millis(100);
        assert!(engine.tick(t_mid));
        let mid_rect = engine.current_window_rect(7).unwrap();
        assert_eq!(mid_rect, Rect::new(350, 0, 200, 200));

        // Retarget mid-flight: even if caller passes `first_target` as `from`,
        // the animation must start smoothly from `mid_rect` with zero visual jump.
        engine.animate_window(7, first_target, second_target, t_mid);
        assert_eq!(engine.current_window_rect(7), Some(mid_rect));

        // Advance halfway through the retargeted animation (t_mid + 100ms).
        assert!(engine.tick(t_mid + Duration::from_millis(100)));
        let after = engine.current_window_rect(7).unwrap();
        assert!(after.x < mid_rect.x && after.x > second_target.x);
        assert!(after.y > mid_rect.y && after.y < second_target.y);
        assert!(after.width > mid_rect.width && after.width < second_target.width);

        // Complete at t_mid + 200ms.
        assert!(engine.tick(t_mid + Duration::from_millis(200)));
        assert!(!engine.is_active());
    }

    #[test]
    fn remove_window_drops_only_targeted_animation() {
        let mut engine = AnimationEngine::new(true, 160);
        let t0 = Instant::now();
        let a = Rect::new(0, 0, 100, 100);
        let b = Rect::new(100, 100, 200, 200);

        engine.animate_window(1, a, b, t0);
        engine.animate_window(2, a, b, t0);
        assert!(engine.is_active());

        engine.remove_window(1);
        assert_eq!(engine.current_window_rect(1), None);
        assert!(engine.current_window_rect(2).is_some());
        assert!(engine.is_active());

        engine.remove_window(2);
        assert!(!engine.is_active());
    }

    #[test]
    fn scroll_animation_interpolates_retargets_and_completes() {
        let mut engine = AnimationEngine::new(true, 200);
        let t0 = Instant::now();

        engine.animate_scroll(1, 0.0, 400.0, t0);
        assert!(engine.is_active());
        assert_eq!(engine.current_scroll_offset(1), Some(0.0));

        // At 50% (100ms), cubic ease-out is 0.875 * 400 = 350.0.
        let t_mid = t0 + Duration::from_millis(100);
        assert!(engine.tick(t_mid));
        let mid_offset = engine.current_scroll_offset(1).unwrap();
        assert!((mid_offset - 350.0).abs() < 1e-6);

        // Retarget from current interpolated offset (350.0) to 750.0.
        engine.animate_scroll(1, 400.0, 750.0, t_mid);
        assert!((engine.current_scroll_offset(1).unwrap() - 350.0).abs() < 1e-6);

        // Halfway through retarget: 350.0 + 0.875 * 400.0 = 700.0.
        assert!(engine.tick(t_mid + Duration::from_millis(100)));
        assert!((engine.current_scroll_offset(1).unwrap() - 700.0).abs() < 1e-6);

        // Complete at t_mid + 200ms and disarm.
        assert!(engine.tick(t_mid + Duration::from_millis(200)));
        assert!(!engine.is_active());
        assert_eq!(engine.current_scroll_offset(1), None);
    }
}

