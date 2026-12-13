//! Small, time-based animations. A [`Tween`] eases a number from one value to another; the
//! view reads it at the current frame time. While anything moves, the app asks iced for
//! frames (`window::frames()`), and stops asking once everything has settled.
//!
//! `HITCH_NO_ANIMATIONS=1` (and the screenshot mode) makes every tween finish instantly.

use iced::Color;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub const MEDIUM: Duration = Duration::from_millis(280);
pub const SLOW: Duration = Duration::from_millis(520);

fn disabled() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    *OFF.get_or_init(|| {
        std::env::var("HITCH_NO_ANIMATIONS").is_ok_and(|v| v == "1")
            || std::env::var_os("HITCH_SHOTS").is_some()
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ease {
    /// Quick start, gentle landing: most transitions.
    OutCubic,
    /// A little overshoot: things that "pop" in (check marks, ticks).
    OutBack,
    InOutSine,
}

impl Ease {
    pub fn apply(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Ease::OutCubic => 1.0 - (1.0 - t).powi(3),
            Ease::OutBack => {
                let c1 = 1.70158;
                let c3 = c1 + 1.0;
                1.0 + c3 * (t - 1.0).powi(3) + c1 * (t - 1.0).powi(2)
            }
            Ease::InOutSine => -((std::f32::consts::PI * t).cos() - 1.0) / 2.0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Tween {
    from: f32,
    to: f32,
    start: Instant,
    duration: Duration,
    ease: Ease,
}

impl Tween {
    /// A tween resting at `v`.
    pub fn at(v: f32) -> Self {
        Tween {
            from: v,
            to: v,
            start: Instant::now(),
            duration: Duration::ZERO,
            ease: Ease::OutCubic,
        }
    }

    /// From `from` to `to`, starting at `start` (which may be in the future, for staggering).
    pub fn new(from: f32, to: f32, start: Instant, duration: Duration, ease: Ease) -> Self {
        Tween {
            from,
            to,
            start,
            duration: if disabled() { Duration::ZERO } else { duration },
            ease,
        }
    }

    /// Head for `to` from wherever the tween is now, so interrupted moves stay smooth.
    pub fn go(&mut self, to: f32, now: Instant, duration: Duration, ease: Ease) {
        if (self.to - to).abs() < f32::EPSILON {
            return;
        }
        *self = Tween::new(self.value(now), to, now, duration, ease);
    }

    pub fn value(&self, now: Instant) -> f32 {
        if self.duration.is_zero() || now >= self.start + self.duration {
            return self.to;
        }
        if now <= self.start {
            return self.from;
        }
        let t = (now - self.start).as_secs_f32() / self.duration.as_secs_f32();
        self.from + (self.to - self.from) * self.ease.apply(t)
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    pub fn active(&self, now: Instant) -> bool {
        !self.duration.is_zero() && now < self.start + self.duration
    }
}

pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

pub fn mix(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    Color {
        r: lerp(a.r, b.r, t),
        g: lerp(a.g, b.g, t),
        b: lerp(a.b, b.b, t),
        a: lerp(a.a, b.a, t),
    }
}

pub fn alpha(c: Color, a: f32) -> Color {
    Color {
        a: c.a * a.clamp(0.0, 1.0),
        ..c
    }
}

/// A value that follows a moving target smoothly (the overall progress bar): every frame it
/// closes a share of the gap, so jumps in the real progress become glides.
#[derive(Debug, Clone, Copy, Default)]
pub struct Follow {
    pub value: f32,
    last: Option<Instant>,
}

impl Follow {
    /// Step towards `target`; returns whether it is still moving.
    pub fn step(&mut self, target: f32, now: Instant) -> bool {
        let dt = self
            .last
            .map(|l| now.saturating_duration_since(l).as_secs_f32())
            .unwrap_or(0.0)
            .min(0.1);
        self.last = Some(now);
        if disabled() || target < self.value {
            self.value = target; // never animate backwards (a new job)
            return false;
        }
        // Closes ~95% of the gap in half a second.
        let k = 1.0 - (-6.0 * dt).exp();
        self.value += (target - self.value) * k;
        if (target - self.value).abs() < 0.0005 {
            self.value = target;
        }
        self.value != target
    }
}

/// A repeating 0..1 phase, e.g. for the shimmer on a bar while a build step runs.
pub fn phase(since: Instant, now: Instant, period: Duration) -> f32 {
    let t = now.saturating_duration_since(since).as_secs_f32();
    (t / period.as_secs_f32()).fract()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tweens_ease_and_settle() {
        let t0 = Instant::now();
        let tw = Tween {
            from: 0.0,
            to: 1.0,
            start: t0,
            duration: Duration::from_millis(100),
            ease: Ease::OutCubic,
        };
        assert_eq!(tw.value(t0), 0.0);
        let mid = tw.value(t0 + Duration::from_millis(50));
        assert!(
            mid > 0.5 && mid < 1.0,
            "ease-out is past half way at half time: {mid}"
        );
        assert_eq!(tw.value(t0 + Duration::from_millis(100)), 1.0);
        assert!(tw.active(t0 + Duration::from_millis(99)));
        assert!(!tw.active(t0 + Duration::from_millis(100)));
    }

    #[test]
    fn delayed_tweens_wait_at_the_start() {
        let t0 = Instant::now();
        let tw = Tween {
            from: 0.0,
            to: 1.0,
            start: t0 + Duration::from_millis(50),
            duration: Duration::from_millis(100),
            ease: Ease::OutCubic,
        };
        assert_eq!(tw.value(t0), 0.0);
        assert!(tw.active(t0));
    }

    #[test]
    fn redirecting_starts_from_the_current_value() {
        let t0 = Instant::now();
        let mut tw = Tween {
            from: 0.0,
            to: 1.0,
            start: t0,
            duration: Duration::from_millis(100),
            ease: Ease::OutCubic,
        };
        let now = t0 + Duration::from_millis(30);
        let v = tw.value(now);
        tw.go(0.0, now, Duration::from_millis(100), Ease::OutCubic);
        assert!((tw.value(now) - v).abs() < 1e-6);
        assert_eq!(tw.target(), 0.0);
    }

    #[test]
    fn eases_start_at_zero_and_end_at_one() {
        for e in [Ease::OutCubic, Ease::OutBack, Ease::InOutSine] {
            assert!(e.apply(0.0).abs() < 1e-6, "{e:?}");
            assert!((e.apply(1.0) - 1.0).abs() < 1e-6, "{e:?}");
        }
        assert!(Ease::OutBack.apply(0.7) > 1.0, "overshoots");
    }

    #[test]
    fn follow_glides_up_and_snaps_down() {
        let t0 = Instant::now();
        let mut f = Follow::default();
        f.step(0.0, t0);
        assert!(f.step(1.0, t0 + Duration::from_millis(16)));
        assert!(f.value > 0.0 && f.value < 0.2);
        let mut now = t0;
        for _ in 0..200 {
            now += Duration::from_millis(16);
            f.step(1.0, now);
        }
        assert_eq!(f.value, 1.0);
        f.step(0.2, now);
        assert_eq!(f.value, 0.2);
    }

    #[test]
    fn colours_mix() {
        let c = mix(Color::BLACK, Color::WHITE, 0.5);
        assert!((c.r - 0.5).abs() < 1e-6);
        assert_eq!(alpha(Color::WHITE, 0.25).a, 0.25);
        let p = phase(t(0), t(1500), Duration::from_secs(1));
        assert!((p - 0.5).abs() < 1e-3);
    }

    fn t(ms: u64) -> Instant {
        static BASE: OnceLock<Instant> = OnceLock::new();
        *BASE.get_or_init(Instant::now) + Duration::from_millis(ms)
    }
}
