//! Shared animation primitives.
//!
//! Views own their animation state and advance it from `Render::render`; this
//! module only provides timing, easing and a small numeric tween. Call
//! [`crate::client::animation::Tween::is_animating`] after rendering to decide
//! whether the window needs another frame.

use std::time::{Duration, Instant};

/// Shape of an animation's progress curve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Easing {
    Linear,
    #[default]
    EaseOutCubic,
    EaseInOutCubic,
    EaseOutQuint,
}

impl Easing {
    /// Maps normalized time (`0..=1`) to normalized progress.
    pub fn apply(self, progress: f32) -> f32 {
        let progress = progress.clamp(0.0, 1.0);
        match self {
            Self::Linear => progress,
            Self::EaseOutCubic => 1.0 - (1.0 - progress).powi(3),
            Self::EaseInOutCubic => {
                if progress < 0.5 {
                    4.0 * progress.powi(3)
                } else {
                    1.0 - (-2.0 * progress + 2.0).powi(3) / 2.0
                }
            }
            Self::EaseOutQuint => 1.0 - (1.0 - progress).powi(5),
        }
    }
}

/// Duration and curve for one animation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnimationSpec {
    pub duration: Duration,
    pub easing: Easing,
}

impl AnimationSpec {
    pub const fn new(duration: Duration, easing: Easing) -> Self {
        Self { duration, easing }
    }
}

impl Default for AnimationSpec {
    fn default() -> Self {
        Self {
            duration: Duration::from_millis(220),
            easing: Easing::EaseOutCubic,
        }
    }
}

/// A numeric value that can animate towards a new target. Retargeting starts
/// from the value currently on screen, so frequent updates do not jump.
#[derive(Debug, Clone)]
pub struct Tween {
    from: f32,
    to: f32,
    started_at: Instant,
    spec: AnimationSpec,
}

impl Tween {
    /// A settled value with no running animation.
    pub fn new(value: f32) -> Self {
        Self {
            from: value,
            to: value,
            started_at: Instant::now(),
            spec: AnimationSpec {
                duration: Duration::ZERO,
                easing: Easing::Linear,
            },
        }
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    /// Animates to `target` using [`AnimationSpec::default`].
    pub fn animate_to(&mut self, target: f32, now: Instant) {
        self.animate_to_with(target, now, AnimationSpec::default());
    }

    /// Animates to `target` using the supplied duration and easing. Retargeting
    /// while an animation is running keeps the current on-screen value as the
    /// new starting point.
    pub fn animate_to_with(&mut self, target: f32, now: Instant, spec: AnimationSpec) {
        if (target - self.to).abs() <= f32::EPSILON {
            return;
        }

        self.from = self.value(now);
        self.to = target;
        self.started_at = now;
        self.spec = spec;
    }

    /// Jumps to `value` without animating.
    pub fn set(&mut self, value: f32) {
        self.from = value;
        self.to = value;
        self.started_at = Instant::now();
        self.spec.duration = Duration::ZERO;
    }

    pub fn value(&self, now: Instant) -> f32 {
        if self.spec.duration.is_zero() {
            return self.to;
        }

        let elapsed = now.saturating_duration_since(self.started_at);
        let progress = elapsed.as_secs_f32() / self.spec.duration.as_secs_f32();
        if progress >= 1.0 {
            return self.to;
        }

        let eased = self.spec.easing.apply(progress);
        self.from + (self.to - self.from) * eased
    }

    pub fn is_animating(&self, now: Instant) -> bool {
        !self.spec.duration.is_zero()
            && now.saturating_duration_since(self.started_at) < self.spec.duration
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tween_clamps_progress_and_ends_at_target() {
        let now = Instant::now();
        let mut tween = Tween::new(0.0);
        tween.animate_to_with(
            1.0,
            now,
            AnimationSpec::new(Duration::from_millis(100), Easing::Linear),
        );

        assert!((tween.value(now) - 0.0).abs() < f32::EPSILON);
        assert!((tween.value(now + Duration::from_millis(50)) - 0.5).abs() < 0.01);
        assert!((tween.value(now + Duration::from_millis(200)) - 1.0).abs() < f32::EPSILON);
        assert!(!tween.is_animating(now + Duration::from_millis(200)));
    }

    #[test]
    fn retargeting_starts_from_the_current_value() {
        let now = Instant::now();
        let mut tween = Tween::new(0.0);
        tween.animate_to_with(
            1.0,
            now,
            AnimationSpec::new(Duration::from_millis(100), Easing::Linear),
        );

        let halfway = now + Duration::from_millis(50);
        tween.animate_to_with(
            0.0,
            halfway,
            AnimationSpec::new(Duration::from_millis(100), Easing::Linear),
        );

        assert!((tween.value(halfway) - 0.5).abs() < 0.01);
        assert!((tween.value(halfway + Duration::from_millis(50)) - 0.25).abs() < 0.01);
    }

    #[test]
    fn zero_duration_animation_jumps_to_target() {
        let now = Instant::now();
        let mut tween = Tween::new(0.0);
        tween.animate_to_with(1.0, now, AnimationSpec::new(Duration::ZERO, Easing::Linear));

        assert_eq!(tween.value(now), 1.0);
        assert!(!tween.is_animating(now));
    }
}
