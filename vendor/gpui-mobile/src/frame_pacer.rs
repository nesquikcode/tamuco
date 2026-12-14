//! Frame demand gated to a vsync source, for hosts that run their own loop
//! (the Android loops in `android::jni` and `android::host`).
//!
//! [`frame_demand::FrameDemand`](crate::frame_demand::FrameDemand) is the
//! shape for a host whose frame source ticks by itself (a `CADisplayLink`):
//! demand resumes the source, the source ticks until a tick finds no demand.
//! A loop that polls an `ALooper` has no source of its own; it wants to know
//! *when* to draw. `FramePacer` answers that: demand posts one vsync callback
//! (`AChoreographer` on Android), the callback marks a frame as due, and the
//! loop draws exactly one frame per marked vsync. Demand raised while a
//! callback is posted or a frame is already due is folded into it, so a
//! window that is notified fifty times between two vsyncs still draws once.
//!
//! Every frame but the first is served on a vsync. A frame that took longer
//! than an interval still waits for the next vsync instead of drawing at
//! once. Serving it at the vsync makes the swapchain hand out a buffer at the
//! moment it is about to present, instead of at an arbitrary point between
//! two vsyncs where `get_current_texture` blocks until the next one anyway;
//! the cadence then follows the display rather than the GPU. This is the
//! Tamuco policy change: it trades the "draw back-to-back when behind"
//! behaviour (and the slightly lower input latency it gave a fling) for a
//! steady display-locked frame rate. The first frame after an idle period is
//! still served at once: there is no pending callback and waiting a vsync
//! would only delay the window appearing.
//!
//! Without a vsync source (no looper on the thread, tests) the pacer falls
//! back to a wall clock: demand becomes due one frame interval after the
//! previous frame, and [`poll_timeout`](Self::poll_timeout) tells the loop
//! how long it may sleep before then.
//!
//! Main thread only, like everything in GPUI.

use std::{
    cell::Cell,
    time::{Duration, Instant},
};

/// Posts one vsync callback that will call [`FramePacer::on_vsync`].
pub(crate) type PostVsync = Box<dyn Fn()>;

/// The fastest refresh interval a pacer accepts. 240 Hz panels are 4.17 ms
/// apart, so anything shorter than this is a stall or a clock glitch, not a
/// display rate.
pub(crate) const MIN_INTERVAL: Duration = Duration::from_millis(4);

/// The slowest refresh interval a pacer accepts. A callback that arrives later
/// than this after the previous one measured the app idling, not the panel.
pub(crate) const MAX_INTERVAL: Duration = Duration::from_millis(50);

pub(crate) struct FramePacer {
    /// `None` paces by wall clock at `interval`.
    post_vsync: Option<PostVsync>,
    /// The display's refresh interval: the spacing of the fallback clock, and
    /// the unit of the watchdog that presumes a posted callback lost after
    /// two of them. Starts at the host's guess and follows
    /// [`set_interval`](Self::set_interval).
    interval: Cell<Duration>,
    /// A vsync callback is posted and has not fired yet.
    posted: Cell<bool>,
    /// When `posted` was set, for the lost-callback watchdog.
    posted_at: Cell<Option<Instant>>,
    /// A vsync fired (or the fallback clock ran out) and the frame it owes has
    /// not been taken yet.
    due: Cell<bool>,
    /// Fallback only: demand is waiting for this instant.
    fallback_due_at: Cell<Option<Instant>>,
    /// Fallback only: when the previous frame was taken, to space the next.
    last_frame_at: Cell<Option<Instant>>,
}

impl FramePacer {
    /// A pacer driven by a vsync source: `post_vsync` posts one callback that
    /// must end in [`on_vsync`](Self::on_vsync). `interval` is the host's best
    /// guess at the display's refresh interval; the observed rate replaces it
    /// through [`set_interval`](Self::set_interval).
    pub(crate) fn with_vsync(post_vsync: PostVsync, interval: Duration) -> Self {
        Self {
            post_vsync: Some(post_vsync),
            interval: Cell::new(interval),
            posted: Cell::new(false),
            posted_at: Cell::new(None),
            due: Cell::new(false),
            fallback_due_at: Cell::new(None),
            last_frame_at: Cell::new(None),
        }
    }

    /// A pacer without a vsync source, spacing frames `interval` apart.
    pub(crate) fn with_clock(interval: Duration) -> Self {
        Self {
            post_vsync: None,
            interval: Cell::new(interval),
            posted: Cell::new(false),
            posted_at: Cell::new(None),
            due: Cell::new(false),
            fallback_due_at: Cell::new(None),
            last_frame_at: Cell::new(None),
        }
    }

    /// Records demand for a frame. The first demand since the last frame
    /// posts a vsync callback; later ones ride on it. The callback serves the
    /// frame on the next vsync even when the previous frame overran the
    /// interval (see the module docs). Only the very first frame after an idle
    /// period is due at once.
    pub(crate) fn schedule(&self, now: Instant) {
        if self.posted.get() || self.due.get() || self.fallback_due_at.get().is_some() {
            return;
        }
        match &self.post_vsync {
            Some(_) if self.last_frame_at.get().is_none() => self.due.set(true),
            Some(post) => {
                self.posted.set(true);
                self.posted_at.set(Some(now));
                post();
            }
            None => {
                let earliest = self
                    .last_frame_at
                    .get()
                    .map_or(now, |last| last + self.interval.get());
                self.fallback_due_at.set(Some(earliest.max(now)));
            }
        }
    }

    /// The posted vsync callback fired: the frame it owes is now due.
    pub(crate) fn on_vsync(&self) {
        self.posted.set(false);
        self.posted_at.set(None);
        self.due.set(true);
    }

    /// Takes the due frame, if any. The loop draws when this returns `true`
    /// and only then; a frame left untaken (window inactive) stays due.
    pub(crate) fn take_frame(&self, now: Instant) -> bool {
        if self.due.replace(false) {
            self.last_frame_at.set(Some(now));
            return true;
        }
        match self.fallback_due_at.get() {
            Some(due_at) if due_at <= now => {
                self.fallback_due_at.set(None);
                self.last_frame_at.set(Some(now));
                true
            }
            _ => false,
        }
    }

    /// Whether a frame is wanted: posted, due, or waiting on the fallback
    /// clock.
    #[cfg(test)]
    fn has_demand(&self) -> bool {
        self.posted.get() || self.due.get() || self.fallback_due_at.get().is_some()
    }

    /// Forgets a posted callback (the vsync source may have been paused
    /// while the app was in the background) and posts afresh so demand that
    /// piled up meanwhile is served. A stale callback that fires later marks
    /// one extra frame due, which GPUI answers with a no-op when nothing is
    /// dirty.
    pub(crate) fn resume(&self, now: Instant) {
        self.posted.set(false);
        self.posted_at.set(None);
        self.schedule(now);
    }

    /// The display's refresh interval as the pacer currently believes it.
    pub(crate) fn interval(&self) -> Duration {
        self.interval.get()
    }

    /// Adopts the display's refresh interval. Returns whether it changed.
    ///
    /// The interval is the unit of two timers: the clock fallback's spacing and
    /// the watchdog that presumes a posted callback lost after two of them. A
    /// guessed 60 Hz is fine for both while it lasts, but on a 120 Hz panel the
    /// watchdog then waits four vsyncs before recovering a dropped callback,
    /// and the fallback would cap the loop at 60. Samples outside
    /// [`MIN_INTERVAL`]..=[`MAX_INTERVAL`] are ignored: a longer gap between
    /// callbacks is the app idling or a rate the fallback clock cannot follow,
    /// not a display rate.
    pub(crate) fn set_interval(&self, interval: Duration) -> bool {
        if !(MIN_INTERVAL..=MAX_INTERVAL).contains(&interval) {
            return false;
        }
        if self.interval.get() == interval {
            return false;
        }
        self.interval.set(interval);
        true
    }

    /// How long the loop may block before it has something to do: zero while
    /// a frame is due, two display intervals while a vsync callback is posted
    /// (the callback normally wakes the loop sooner; the timeout is the
    /// backstop for a delivery that was lost), the time until the fallback
    /// frame otherwise, and `None` when nothing at all is pending.
    ///
    /// Tamuco: this used to return `None` while a callback was posted, leaving
    /// the caller's 1 s idle cap as the only backstop — a lost wake froze the
    /// animation for a second.
    pub(crate) fn poll_timeout(&self, now: Instant) -> Option<Duration> {
        if self.due.get() {
            return Some(Duration::ZERO);
        }
        if self.posted.get() {
            return Some(self.interval.get() * 2);
        }
        self.fallback_due_at
            .get()
            .map(|due_at| due_at.saturating_duration_since(now))
    }

    /// Watchdog for a callback that never fires (a surface swap, backgrounding
    /// or a paused choreographer can drop it): once `posted` has survived two
    /// display intervals, forget it and post a fresh callback. Returns `true`
    /// when it re-posted, so the caller can log the one-time warning.
    pub(crate) fn repost_lost_callback(&self, now: Instant) -> bool {
        if !self.posted.get() || self.due.get() {
            return false;
        }
        let Some(posted_at) = self.posted_at.get() else {
            return false;
        };
        if now.duration_since(posted_at) < self.interval.get() * 2 {
            return false;
        }
        self.posted.set(false);
        self.posted_at.set(None);
        self.schedule(now);
        self.posted.get()
    }
}

/// How many callback deltas the refresh estimate looks at.
const REFRESH_SAMPLES: usize = 8;

/// The display's refresh interval, sampled from the vsync callback's frame
/// times.
///
/// The obvious estimate is the average of the deltas, and a device log showed
/// why that is wrong: at 120 Hz it printed 30.2, 39.9, 60.0 and 119.6 Hz inside
/// two seconds. Our own posts are what move the choreographer's clock, and a
/// post always lands on a frame boundary, so consecutive callbacks are a whole
/// number of vsyncs apart: 8.3, 16.7, 25.0, 33.3 ms on this panel. An average
/// of those is a statement about how fast the app happened to be drawing, not
/// about the panel.
///
/// The one sample that is always one vsync is the smallest, so the estimate is
/// the minimum of the recent deltas. The window has to be long enough for a
/// real rate change to rotate the old minimum out — eight callbacks, 66 ms at
/// 120 Hz — and short enough that the pacer follows a display switch promptly.
pub(crate) struct RefreshSamples {
    /// The previous frame time in nanoseconds, `None` before the first.
    last: Option<u64>,
    /// The last [`REFRESH_SAMPLES`] plausible deltas, `0` for an empty slot.
    recent: [u64; REFRESH_SAMPLES],
    /// The slot the next delta goes to.
    next: usize,
}

impl RefreshSamples {
    pub(crate) const fn new() -> Self {
        Self {
            last: None,
            recent: [0; REFRESH_SAMPLES],
            next: 0,
        }
    }

    /// Feeds one choreographer frame time (nanoseconds since boot) and returns
    /// the estimate after the sample, if there is a plausible delta yet.
    ///
    /// A delta outside [`MIN_INTERVAL`]..=[`MAX_INTERVAL`] is not a display
    /// rate: the app idled between two animations, or the panel is switching
    /// to a rate the clock fallback could not follow. The window then starts
    /// over, because the deltas on either side of the gap describe different
    /// clocks.
    pub(crate) fn record(&mut self, nanos: u64) -> Option<Duration> {
        let previous = self.last.replace(nanos)?;
        let delta = nanos.saturating_sub(previous);
        if !(MIN_INTERVAL.as_nanos() as u64..=MAX_INTERVAL.as_nanos() as u64).contains(&delta) {
            self.recent = [0; REFRESH_SAMPLES];
            return None;
        }
        self.recent[self.next] = delta;
        self.next = (self.next + 1) % REFRESH_SAMPLES;
        self.estimate()
    }

    /// The smallest recent delta: the panel's interval, since every callback
    /// arrives a whole number of intervals after the previous one.
    pub(crate) fn estimate(&self) -> Option<Duration> {
        self.recent
            .iter()
            .copied()
            .filter(|&delta| delta > 0)
            .min()
            .map(Duration::from_nanos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    const INTERVAL: Duration = Duration::from_millis(16);

    /// One 120 Hz vsync interval in nanoseconds, the test device's panel.
    const VSYNC_120: u64 = 8_333_000;

    fn feed(samples: &mut RefreshSamples, deltas: &[u64]) -> Option<Duration> {
        let mut time = 1_000_000;
        let mut estimated = samples.record(time);
        for &delta in deltas {
            time += delta;
            estimated = samples.record(time);
        }
        estimated
    }

    /// A vsync pacer that has just drawn a frame at `now`, so the next
    /// demand is inside the interval and waits for a vsync.
    fn vsync_pacer_after_frame(now: Instant) -> (FramePacer, Rc<Cell<u32>>) {
        let posts = Rc::new(Cell::new(0));
        let counter = Rc::clone(&posts);
        let pacer =
            FramePacer::with_vsync(Box::new(move || counter.set(counter.get() + 1)), INTERVAL);
        pacer.schedule(now);
        assert!(pacer.take_frame(now), "the first frame is served at once");
        (pacer, posts)
    }

    #[test]
    fn first_frame_does_not_wait_for_a_vsync() {
        let posts = Rc::new(Cell::new(0));
        let counter = Rc::clone(&posts);
        let pacer =
            FramePacer::with_vsync(Box::new(move || counter.set(counter.get() + 1)), INTERVAL);
        let now = Instant::now();

        pacer.schedule(now);

        assert_eq!(posts.get(), 0);
        assert_eq!(pacer.poll_timeout(now), Some(Duration::ZERO));
        assert!(pacer.take_frame(now));
    }

    #[test]
    fn demand_posts_one_callback_until_it_fires() {
        let now = Instant::now();
        let (pacer, posts) = vsync_pacer_after_frame(now);
        let now = now + Duration::from_millis(1);

        pacer.schedule(now);
        pacer.schedule(now);
        pacer.schedule(now);

        assert_eq!(posts.get(), 1);
        assert!(pacer.has_demand());
        assert!(!pacer.take_frame(now), "nothing is due before the vsync");
        assert_eq!(
            pacer.poll_timeout(now),
            Some(INTERVAL * 2),
            "the loop wakes after two intervals even if the callback is lost"
        );
    }

    #[test]
    fn vsync_makes_one_frame_due_and_the_next_demand_posts_again() {
        let now = Instant::now();
        let (pacer, posts) = vsync_pacer_after_frame(now);
        let now = now + Duration::from_millis(1);

        pacer.schedule(now);
        pacer.on_vsync();
        assert_eq!(pacer.poll_timeout(now), Some(Duration::ZERO));
        assert!(pacer.take_frame(now));
        assert!(!pacer.take_frame(now), "a vsync owes exactly one frame");
        assert!(!pacer.has_demand());

        pacer.schedule(now + Duration::from_millis(1));
        assert_eq!(posts.get(), 2);
    }

    #[test]
    fn demand_while_a_frame_is_due_does_not_post() {
        let now = Instant::now();
        let (pacer, posts) = vsync_pacer_after_frame(now);
        let now = now + Duration::from_millis(1);

        pacer.schedule(now);
        pacer.on_vsync();
        pacer.schedule(now);

        assert_eq!(posts.get(), 1);
        assert!(pacer.take_frame(now));
        assert!(!pacer.take_frame(now));
    }

    // Tamuco: upstream served an overrunning frame at once. That let the
    // swapchain set the cadence (the pacer never waited for a vsync at a
    // 35 ms frame interval) and made `get_current_texture` block until the
    // next vsync. The frame now waits for the next vsync instead.
    #[test]
    fn a_frame_that_overran_the_interval_waits_for_the_next_vsync() {
        let now = Instant::now();
        let (pacer, posts) = vsync_pacer_after_frame(now);

        // The frame taken at `now` took 40 ms; the demand it re-raised still
        // posts a callback and is served on the next vsync.
        let later = now + Duration::from_millis(40);
        pacer.schedule(later);

        assert_eq!(posts.get(), 1);
        assert_eq!(pacer.poll_timeout(later), Some(INTERVAL * 2));
        assert!(!pacer.take_frame(later), "the vsync has not fired yet");
        pacer.on_vsync();
        assert!(pacer.take_frame(later));

        // The next frame posts again, after it is drawn.
        pacer.schedule(later + Duration::from_millis(5));
        assert_eq!(posts.get(), 2);
    }

    #[test]
    fn a_lost_callback_is_reposted_after_two_intervals() {
        let now = Instant::now();
        let (pacer, posts) = vsync_pacer_after_frame(now);
        let posted = now + Duration::from_millis(1);

        pacer.schedule(posted);
        assert_eq!(posts.get(), 1);

        // One interval later it is only late, not lost.
        assert!(!pacer.repost_lost_callback(posted + INTERVAL));
        assert_eq!(posts.get(), 1);

        // Two intervals later the callback is presumed lost and posted again.
        assert!(pacer.repost_lost_callback(posted + INTERVAL * 2));
        assert_eq!(posts.get(), 2);

        // The fresh callback still owes exactly one frame.
        pacer.on_vsync();
        assert!(pacer.take_frame(posted + INTERVAL * 2));
        assert!(!pacer.take_frame(posted + INTERVAL * 2));
    }

    #[test]
    fn untaken_frame_stays_due_for_an_inactive_window() {
        let now = Instant::now();
        let (pacer, _posts) = vsync_pacer_after_frame(now);
        let now = now + Duration::from_millis(1);

        pacer.schedule(now);
        pacer.on_vsync();
        // The loop skips drawing while inactive …
        assert!(pacer.has_demand());
        // … and draws the owed frame once it is active again.
        assert!(pacer.take_frame(now + Duration::from_secs(5)));
    }

    #[test]
    fn resume_reposts_a_callback_that_may_never_fire() {
        let now = Instant::now();
        let (pacer, posts) = vsync_pacer_after_frame(now);
        let now = now + Duration::from_millis(1);

        pacer.schedule(now);
        assert_eq!(posts.get(), 1);

        pacer.resume(now);
        assert_eq!(posts.get(), 2);

        // The stale callback and the fresh one both fire: still one frame.
        pacer.on_vsync();
        pacer.on_vsync();
        assert!(pacer.take_frame(now));
        assert!(!pacer.take_frame(now));
    }

    #[test]
    fn clock_fallback_spaces_frames_by_the_interval() {
        let pacer = FramePacer::with_clock(INTERVAL);
        let t0 = Instant::now();

        pacer.schedule(t0);
        assert_eq!(pacer.poll_timeout(t0), Some(Duration::ZERO));
        assert!(pacer.take_frame(t0), "the first frame is due at once");

        pacer.schedule(t0 + Duration::from_millis(1));
        assert_eq!(
            pacer.poll_timeout(t0 + Duration::from_millis(1)),
            Some(Duration::from_millis(15))
        );
        assert!(!pacer.take_frame(t0 + Duration::from_millis(10)));
        assert!(pacer.take_frame(t0 + INTERVAL));
        assert!(!pacer.has_demand());
    }

    #[test]
    fn clock_fallback_folds_demand_into_the_pending_frame() {
        let pacer = FramePacer::with_clock(INTERVAL);
        let t0 = Instant::now();

        pacer.schedule(t0);
        pacer.schedule(t0 + Duration::from_millis(5));
        assert!(pacer.take_frame(t0 + Duration::from_millis(5)));
        assert!(!pacer.take_frame(t0 + Duration::from_millis(5)));
    }

    #[test]
    fn a_faster_panel_tightens_the_backstop_and_the_watchdog() {
        let now = Instant::now();
        let (pacer, posts) = vsync_pacer_after_frame(now);
        let posted = now + Duration::from_millis(1);

        pacer.schedule(posted);
        assert_eq!(posts.get(), 1);
        assert_eq!(pacer.interval(), INTERVAL);

        // The host observed a 120 Hz panel.
        assert!(pacer.set_interval(Duration::from_micros(8_333)));
        assert_eq!(pacer.interval(), Duration::from_micros(8_333));
        assert_eq!(
            pacer.poll_timeout(posted),
            Some(Duration::from_micros(16_666)),
            "the loop's backstop follows the new interval"
        );

        // Two 120 Hz intervals are 16.7 ms, not the 32 ms the 60 Hz guess
        // would have waited before recovering a dropped callback.
        assert!(!pacer.repost_lost_callback(posted + Duration::from_millis(10)));
        assert!(pacer.repost_lost_callback(posted + Duration::from_micros(16_700)));
        assert_eq!(posts.get(), 2);
    }

    #[test]
    fn an_implausible_interval_is_ignored() {
        let now = Instant::now();
        let (pacer, _posts) = vsync_pacer_after_frame(now);

        assert!(
            !pacer.set_interval(Duration::from_millis(1)),
            "faster than 240 Hz is a stall, not a display"
        );
        assert!(
            !pacer.set_interval(Duration::from_millis(80)),
            "slower than 20 Hz is an idle gap, not a display"
        );
        assert!(!pacer.set_interval(Duration::ZERO));
        assert_eq!(pacer.interval(), INTERVAL);

        assert!(
            !pacer.set_interval(INTERVAL),
            "the same interval is not a change"
        );
    }

    #[test]
    fn the_clock_fallback_uses_the_adopted_interval() {
        let pacer = FramePacer::with_clock(INTERVAL);
        let t0 = Instant::now();

        pacer.schedule(t0);
        assert!(pacer.take_frame(t0));
        assert!(pacer.set_interval(Duration::from_micros(8_333)));

        pacer.schedule(t0 + Duration::from_millis(1));
        assert_eq!(
            pacer.poll_timeout(t0 + Duration::from_millis(1)),
            Some(Duration::from_micros(7_333)),
            "the fallback now waits 8.3 ms, not 16 ms, after the last frame"
        );
    }

    #[test]
    fn a_skipped_vsync_does_not_slow_the_estimate() {
        let mut samples = RefreshSamples::new();

        // 1, then 2, then 3 vsyncs apart — the loop was drawing every second
        // and third frame. Only the delta of one vsync says what the panel is.
        let estimate = feed(&mut samples, &[VSYNC_120, 2 * VSYNC_120, 3 * VSYNC_120]);
        assert_eq!(estimate, Some(Duration::from_nanos(VSYNC_120)));
        assert_eq!(samples.estimate(), Some(Duration::from_nanos(VSYNC_120)));
    }

    #[test]
    fn a_slower_panel_rotates_the_old_minimum_out() {
        let mut samples = RefreshSamples::new();
        feed(&mut samples, &[VSYNC_120]);
        assert_eq!(samples.estimate(), Some(Duration::from_nanos(VSYNC_120)));

        // The display switched to 60 Hz: every delta is now two of the old
        // intervals. Once the window holds only those, the estimate follows.
        let mut estimate = samples.estimate();
        for _ in 0..REFRESH_SAMPLES {
            estimate = feed(&mut samples, &[2 * VSYNC_120]);
        }
        assert_eq!(estimate, Some(Duration::from_nanos(2 * VSYNC_120)));
    }

    #[test]
    fn an_idle_gap_forgets_the_samples() {
        let mut samples = RefreshSamples::new();
        feed(&mut samples, &[VSYNC_120]);

        // 300 ms between callbacks is the app idling, not a 3.3 Hz display.
        let time = 300_000_000;
        assert_eq!(samples.record(time), None);
        assert_eq!(samples.estimate(), None);
    }

    #[test]
    fn an_implausible_delta_is_forgotten() {
        let mut samples = RefreshSamples::new();
        feed(&mut samples, &[VSYNC_120, VSYNC_120]);

        // Faster than 240 Hz, then slower than 20 Hz: neither is a panel.
        let mut time = 400_000_000;
        assert_eq!(samples.record(time), None);
        assert_eq!(samples.estimate(), None);
        time += 1_000_000;
        assert_eq!(samples.record(time), None, "1 ms is not a frame rate");
    }
}
