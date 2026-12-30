//! Animated wheel scrolling, as Firefox does it (ScrollAnimationBezierPhysics):
//! a glide lasts twice the average gap between the last notches, and a notch
//! during a glide moves the target and keeps part of the current speed.
//! Trackpad pixel deltas are applied directly.

use std::time::Instant;

use gpui::{ScrollDelta, ScrollWheelEvent};

/// GPUI reports a notch as 3 lines on Linux (a high-resolution wheel's
/// fraction of a notch as that fraction of 3).
pub const PX_PER_LINE: f32 = if cfg!(target_os = "linux") {
    54.0
} else {
    100.0 / 3.0
};

const MAX_WHEEL_LINES: f32 = 100.0;

const PAGE_LINES: f32 = 24.0;

const WHEEL_GLIDE_MIN_MS: f32 = 50.0;
const WHEEL_GLIDE_MAX_MS: f32 = 200.0;
const GLIDE_PER_GAP: f32 = 2.0;
const SPEED_WEIGHT: f32 = 0.25;
const STOP_WEIGHT: f32 = 0.4;

/// Whether wheel scrolling animates on software rendering (`HYDRA_SMOOTH_SCROLL=0`, measuring,
/// makes a notch jump there).
fn smooth_on_software() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("HYDRA_SMOOTH_SCROLL").is_none_or(|v| v != "0"))
}

fn whole_pixels(offset: f32, scale: f32) -> f32 {
    let scale = scale.max(0.01);
    (offset * scale).round() / scale
}

fn bezier(a: f32, b: f32, s: f32) -> f32 {
    let r = 1.0 - s;
    3.0 * a * s * r * r + 3.0 * b * s * s * r + s * s * s
}

fn bezier_slope(a: f32, b: f32, s: f32) -> f32 {
    let r = 1.0 - s;
    3.0 * a * r * r + 6.0 * (b - a) * s * r + 3.0 * (1.0 - b) * s * s
}

/// A cubic Bezier easing from (0, 0) to (1, 1) that ends at rest.
#[derive(Clone, Copy, Debug)]
struct Curve {
    x1: f32,
    y1: f32,
    x2: f32,
}

impl Curve {
    const EASE_IN_OUT: Self = Self {
        x1: 1.0 / 3.0,
        y1: 0.0,
        x2: 2.0 / 3.0,
    };
    const EASE_OUT: Self = Self {
        x1: 1.0 / 3.0,
        y1: 1.0,
        x2: 2.0 / 3.0,
    };

    /// `slope` is the starting speed as a multiple of the average speed.
    fn wheel(slope: f32) -> Self {
        let length = slope.hypot(1.0);
        Self {
            x1: SPEED_WEIGHT / length,
            y1: SPEED_WEIGHT * slope / length,
            x2: 1.0 - STOP_WEIGHT,
        }
    }

    fn at(&self, x: f32) -> f32 {
        let (mut low, mut high) = (0.0, 1.0);
        for _ in 0..20 {
            let mid = (low + high) / 2.0;
            if bezier(self.x1, self.x2, mid) < x {
                low = mid;
            } else {
                high = mid;
            }
        }
        (low + high) / 2.0
    }

    fn value(&self, x: f32) -> f32 {
        bezier(self.y1, 1.0, self.at(x))
    }

    fn slope(&self, x: f32) -> f32 {
        let s = self.at(x);
        bezier_slope(self.y1, 1.0, s) / bezier_slope(self.x1, self.x2, s).max(1e-4)
    }
}

#[derive(Clone, Copy, Debug)]
struct Tween {
    from: f32,
    to: f32,
    max: f32,
    curve: Curve,
    start: Instant,
    span_ms: f32,
}

impl Tween {
    fn progress(&self, now: Instant) -> f32 {
        if self.span_ms <= 0.0 {
            return 1.0;
        }
        (millis_between(self.start, now) / self.span_ms).clamp(0.0, 1.0)
    }

    fn value(&self, now: Instant) -> f32 {
        let eased = self.curve.value(self.progress(now));
        (self.from + (self.to - self.from) * eased).clamp(0.0, self.max)
    }

    /// px per ms
    fn speed(&self, now: Instant) -> f32 {
        if !self.running(now) {
            return 0.0;
        }
        (self.to - self.from) * self.curve.slope(self.progress(now)) / self.span_ms
    }

    fn running(&self, now: Instant) -> bool {
        self.progress(now) < 1.0
    }
}

fn millis_between(from: Instant, to: Instant) -> f32 {
    to.saturating_duration_since(from).as_secs_f32() * 1000.0
}

#[derive(Default, Debug)]
pub struct SmoothScroll {
    /// Where the scroller ends up (the shown offset trails it during a tween).
    target: f32,
    tween: Option<Tween>,
    /// ms between the last notches of one series, newest first
    gaps: [f32; 2],
    last_notch: Option<Instant>,
}

impl SmoothScroll {
    /// Where the scroller is at `now`, before any rounding.
    fn position(&self, now: Instant) -> f32 {
        match &self.tween {
            Some(t) if t.running(now) => t.value(now),
            _ => self.target,
        }
    }

    /// The offset shown at `now`.
    pub fn offset(&self, now: Instant) -> f32 {
        let offset = self.position(now);
        whole_pixels(offset, crate::app::scale())
    }

    pub fn animating(&self, now: Instant) -> bool {
        self.tween.as_ref().is_some_and(|t| t.running(now))
    }

    /// A list change or a scrollbar drag: jump, ending any tween.
    pub fn set(&mut self, offset: f32) {
        self.target = offset;
        self.tween = None;
    }

    pub fn shift(&mut self, delta: f32, max: f32) {
        let upper = max.max(0.0);
        self.target = (self.target + delta).clamp(0.0, upper);
        if let Some(tween) = self.tween.as_mut() {
            tween.from += delta;
            tween.to = (tween.to + delta).clamp(0.0, upper);
            tween.max = upper;
        }
    }

    pub fn clamp(&mut self, max: f32) {
        if self.target > max {
            self.set(max.max(0.0));
        }
    }

    /// Apply a wheel event. Returns true when the offset changed.
    pub fn wheel(&mut self, event: &ScrollWheelEvent, max: f32, now: Instant) -> bool {
        match event.delta {
            ScrollDelta::Lines(lines) => {
                let y = if lines.y.abs() > MAX_WHEEL_LINES {
                    PAGE_LINES.copysign(lines.y)
                } else {
                    lines.y
                };
                let delta = -y * PX_PER_LINE;
                self.towards(delta, max, now)
            }
            ScrollDelta::Pixels(px) => {
                // from the unrounded position: on software rendering the
                // shown offset is whole pixels, and small deltas add up
                let here = self.position(now);
                self.set((here - f32::from(px.y)).clamp(0.0, max.max(0.0)));
                here != self.target
            }
        }
    }

    /// A new tween after a wheel delta: from where the scroller is now to the
    /// previous target moved by `delta`, kept within [0, max].
    pub fn towards(&mut self, delta: f32, max: f32, now: Instant) -> bool {
        let max = max.max(0.0);
        let moving = self.tween.filter(|t| t.running(now));
        let here = moving.map_or(self.target, |t| t.value(now));
        let target = (self.target + delta).clamp(0.0, max);
        let distance = target - here;
        if distance.abs() < 0.01 && moving.is_none() {
            return false;
        }
        // Software rendering animates too: a frame there now redraws only the strip that
        // scrolled in (the rest moves), so the tween's frames cost little, and a notch that
        // jumped felt sluggish. `HYDRA_SMOOTH_SCROLL=0` (measuring) makes a notch jump there.
        if crate::theme::software_rendering() && !smooth_on_software() {
            self.set(target);
            return true;
        }
        let span_ms = self.wheel_span(moving.is_some(), now);
        if let Some(tween) = moving
            && target == self.target
            && span_ms > tween.span_ms - millis_between(tween.start, now)
        {
            return true;
        }
        let slope = match moving {
            Some(tween) if distance.abs() >= 0.01 => tween.speed(now) * span_ms / distance,
            _ => 0.0,
        };
        self.target = target;
        self.tween = Some(Tween {
            from: here,
            to: target,
            max,
            curve: Curve::wheel(slope),
            start: now,
            span_ms,
        });
        true
    }

    fn wheel_span(&mut self, moving: bool, now: Instant) -> f32 {
        const LONGEST_GAP: f32 = WHEEL_GLIDE_MAX_MS / GLIDE_PER_GAP;
        let gap = match self.last_notch {
            Some(last) if moving => millis_between(last, now),
            _ => {
                self.gaps = [LONGEST_GAP; 2];
                LONGEST_GAP
            }
        };
        let average = (gap + self.gaps[0] + self.gaps[1]) / 3.0;
        self.gaps = [gap, self.gaps[0]];
        self.last_notch = Some(now);
        (average * GLIDE_PER_GAP).clamp(WHEEL_GLIDE_MIN_MS, WHEEL_GLIDE_MAX_MS)
    }

    pub fn target(&self) -> f32 {
        self.target
    }

    /// A keyboard scroll: from where the scroller is now to `target` over
    /// `span_ms`, easing out like a cubic.
    pub fn glide_out(&mut self, target: f32, max: f32, now: Instant, span_ms: f32) {
        let here = self.offset(now);
        let target = target.clamp(0.0, max.max(0.0));
        // software rendering: jump (see `towards`)
        if crate::theme::software_rendering() {
            self.set(target);
            return;
        }
        self.target = target;
        self.tween = Some(Tween {
            from: here,
            to: target,
            max: max.max(0.0),
            curve: Curve::EASE_OUT,
            start: now,
            span_ms,
        });
    }

    /// A glide to `target` over `span_ms` from where the scroller is now.
    pub fn glide(&mut self, target: f32, max: f32, now: Instant, span_ms: f32) {
        let here = self.offset(now);
        let target = target.clamp(0.0, max.max(0.0));
        self.target = target;
        self.tween = Some(Tween {
            from: here,
            to: target,
            max: max.max(0.0),
            curve: Curve::EASE_IN_OUT,
            start: now,
            span_ms,
        });
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use proptest::prelude::*;

    use super::*;

    const MAX: f32 = 5000.0;
    const STEP_MS: u64 = 5;

    fn after(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    proptest! {
        #[test]
        fn notches_one_way_never_step_back_or_pass_the_end(
            gaps in prop::collection::vec(5u64..300, 1..20),
        ) {
            let mut scroll = SmoothScroll::default();
            let start = Instant::now();
            let (mut time, mut last) = (0, 0.0);
            for gap in gaps {
                scroll.towards(3.0 * PX_PER_LINE, MAX, after(start, time));
                let until = time + gap;
                while time < until {
                    time += STEP_MS.min(until - time);
                    let here = scroll.position(after(start, time));
                    prop_assert!(here >= last - 0.01 && here <= scroll.target() + 0.01);
                    last = here;
                }
            }
            let end = after(start, time + WHEEL_GLIDE_MAX_MS as u64);
            prop_assert_eq!(scroll.position(end), scroll.target());
        }

        #[test]
        fn a_glide_lasts_twice_the_gap_between_notches(gap in 5u64..200) {
            let mut scroll = SmoothScroll::default();
            let start = Instant::now();
            for i in 0..6 {
                scroll.towards(3.0 * PX_PER_LINE, MAX, after(start, i * gap));
            }
            let expected = (2.0 * gap as f32).clamp(50.0, 200.0);
            prop_assert!((scroll.tween.unwrap().span_ms - expected).abs() < 0.1);
        }

        #[test]
        fn turning_back_stays_inside_the_page(
            notches in prop::collection::vec((5u64..150, any::<bool>()), 1..30),
            max in 0f32..600.0,
        ) {
            let mut scroll = SmoothScroll::default();
            let start = Instant::now();
            let mut time = 0;
            for (gap, down) in notches {
                let delta = if down { 162.0 } else { -162.0 };
                scroll.towards(delta, max, after(start, time));
                for _ in 0..gap {
                    time += 1;
                    let here = scroll.position(after(start, time));
                    prop_assert!((0.0..=max).contains(&here));
                }
            }
        }

        #[test]
        fn a_page_moves_by_whole_pixels(offset in 0f32..5000.0, scale in 1f32..3.0) {
            let shown = whole_pixels(offset, scale) * scale;
            prop_assert!((shown - shown.round()).abs() < 0.01);
            prop_assert!((shown - offset * scale).abs() <= 0.51);
        }
    }

    /// (ms, px) from a 180 Hz recording of Floorp 12.21.6 on a GitHub page.
    fn matches_recording(gap: u64, count: u64, recording: &[(u64, i32)]) {
        let mut scroll = SmoothScroll::default();
        let start = Instant::now();
        let mut sent = 0;
        for &(ms, px) in recording {
            while sent < count && sent * gap <= ms {
                scroll.towards(3.0 * PX_PER_LINE, MAX, after(start, sent * gap));
                sent += 1;
            }
            let here = scroll.position(after(start, ms));
            assert!((here - px as f32).abs() < 9.0, "{ms} ms: {here}, not {px}");
        }
    }

    #[test]
    fn one_notch_scrolls_like_floorp() {
        matches_recording(
            1,
            1,
            &[
                (5, 1),
                (27, 13),
                (33, 18),
                (38, 23),
                (60, 47),
                (66, 54),
                (72, 61),
                (94, 88),
                (99, 94),
                (105, 101),
                (127, 124),
                (133, 129),
                (138, 134),
                (160, 150),
                (166, 153),
                (172, 156),
                (194, 162),
            ],
        );
    }

    #[test]
    fn slow_notches_scroll_like_floorp() {
        matches_recording(
            100,
            5,
            &[
                (5, 1),
                (39, 23),
                (72, 61),
                (105, 102),
                (139, 154),
                (172, 208),
                (205, 256),
                (239, 312),
                (272, 368),
                (305, 417),
                (339, 474),
                (372, 530),
                (405, 579),
                (439, 636),
                (472, 691),
                (505, 740),
                (539, 778),
                (572, 803),
            ],
        );
    }

    #[test]
    fn fast_notches_scroll_like_floorp() {
        matches_recording(
            40,
            10,
            &[
                (5, 1),
                (38, 23),
                (72, 91),
                (105, 214),
                (138, 394),
                (172, 591),
                (205, 746),
                (238, 888),
                (272, 1027),
                (305, 1163),
                (338, 1297),
                (372, 1430),
                (405, 1559),
                (439, 1620),
                (472, 1620),
                (505, 1620),
                (539, 1620),
            ],
        );
    }
}
