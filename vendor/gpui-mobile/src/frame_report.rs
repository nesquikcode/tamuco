//! Rolling per-frame timing for the host's event loop.
//!
//! The renderer reports what it can see: `acquire` (waiting for a buffer), the
//! encode (`render`) and `present`, and it subtracts those from the interval
//! between two draws to get `other` — everything else the host did. From the
//! renderer that `other` is opaque, because the frame starts before
//! `WgpuRenderer::draw` is called: it mixes GPUI laying out, prepainting and
//! painting, the loop's own work (`poll_events`, main-thread tasks, input) and
//! the pacer waiting for the next vsync.
//!
//! [`FrameReport`] measures the missing half from the loop that calls
//! `request_frame()`:
//!
//! - the **tick** is the time inside that call — layout, prepaint, paint, the
//!   renderer's acquire/encode/present, and the callbacks the draw raises;
//! - the **gap** is the time from the end of one tick to the start of the next
//!   — the vsync wait, `poll_events`, main-thread tasks and input handling;
//! - the **wait** is the part of the gap the loop spent blocked in
//!   `poll_events`; whatever is left of the gap (**work**) is the loop's own
//!   bookkeeping and input handling between two ticks;
//! - the **cadence** classifies each frame's `tick + gap` against the display
//!   interval: on time (one vsync), late (one skipped), or idle (the app was
//!   not drawing every frame, so the window's `frames` understates its rate).
//!
//! `tick + gap` is the frame interval, so with the renderer's own numbers for
//! the same window
//!
//! ```text
//! layout + prepaint + paint = tick - (acquire + render + present)
//! ```
//!
//! and the rest of `other` is the loop, not the client. Main thread only, like
//! the rest of the frame plumbing.

use std::{
    cell::Cell,
    fmt,
    time::{Duration, Instant},
};

/// Length of one summary window. The renderer's frame summary uses two
/// seconds as well, so the two log lines describe the same stretch of time.
const WINDOW: Duration = Duration::from_secs(2);

/// Per-frame timing for the loop that calls `request_frame()`.
///
/// The gaps are measured from tick *ends* to tick *starts*, so the time the
/// draw itself takes never lands in a gap: a slow frame shows up in `tick`,
/// a frame that missed its vsync shows up in `gap`.
#[derive(Default)]
pub(crate) struct FrameReport {
    window_start: Option<Instant>,
    last_end: Option<Instant>,
    /// Time the loop spent blocked in `poll_events` since the last frame.
    waiting: Duration,
    frames: u32,
    gaps: u32,
    on_time: u32,
    late: u32,
    idle: u32,
    tick: Duration,
    tick_max: Duration,
    gap: Duration,
    gap_max: Duration,
    wait: Duration,
    wait_max: Duration,
    work: Duration,
    work_max: Duration,
}

/// One closed window, ready to log. Averaged over the frames it covers.
pub(crate) struct Report {
    frames: u32,
    gaps: u32,
    on_time: u32,
    late: u32,
    idle: u32,
    tick: Duration,
    tick_max: Duration,
    gap: Duration,
    gap_max: Duration,
    wait: Duration,
    wait_max: Duration,
    work: Duration,
    work_max: Duration,
}

impl FrameReport {
    /// Records one frame whose tick took `tick`, measured against a display
    /// interval of `interval`. Returns the summary when the two-second window
    /// has closed.
    pub(crate) fn record(&mut self, tick: Duration, interval: Duration) -> Option<Report> {
        self.record_at(Instant::now(), tick, interval)
    }

    /// Records one blocking wait of the event loop, from `poll_events`.
    ///
    /// The loop iterates several times per frame, so the waits accumulate and
    /// are charged to the gap of the next frame that is drawn. A wait before
    /// the first frame has no gap to belong to and is dropped there.
    pub(crate) fn record_wait(&mut self, wait: Duration) {
        self.waiting += wait;
    }

    fn record_at(&mut self, now: Instant, tick: Duration, interval: Duration) -> Option<Report> {
        // The tick began `tick` before it ended; the gap runs from the end of
        // the previous tick to that start. `checked_sub` only fails in the
        // first few milliseconds after process start, where there is no
        // previous frame to measure against anyway.
        let start = now.checked_sub(tick).unwrap_or(now);
        if let Some(last_end) = self.last_end.replace(now) {
            let gap = start.saturating_duration_since(last_end);
            self.gap += gap;
            self.gap_max = self.gap_max.max(gap);
            self.gaps += 1;
            // `poll_events` is inside the gap, so the wait is a part of it;
            // whatever gap is left is the loop's own work (tasks, input,
            // deferred lifecycle checks).
            let wait = self.waiting.min(gap);
            let work = gap - wait;
            self.wait += wait;
            self.wait_max = self.wait_max.max(wait);
            self.work += work;
            self.work_max = self.work_max.max(work);
            // One display interval per frame is the cadence; a whole extra
            // interval means this frame was served one vsync late, and more
            // than that is a frame the app did not ask for (or asked for much
            // later) rather than a missed deadline.
            let period = tick + gap;
            let half = interval / 2;
            if period <= interval + half {
                self.on_time += 1;
            } else if period <= interval * 2 + half {
                self.late += 1;
            } else {
                self.idle += 1;
            }
        }
        self.waiting = Duration::ZERO;
        self.frames += 1;
        self.tick += tick;
        self.tick_max = self.tick_max.max(tick);

        let window_start = *self.window_start.get_or_insert(now);
        if now.duration_since(window_start) < WINDOW {
            return None;
        }

        let report = Report {
            frames: self.frames,
            gaps: self.gaps,
            on_time: self.on_time,
            late: self.late,
            idle: self.idle,
            tick: self.tick,
            tick_max: self.tick_max,
            gap: self.gap,
            gap_max: self.gap_max,
            wait: self.wait,
            wait_max: self.wait_max,
            work: self.work,
            work_max: self.work_max,
        };
        // Keep `last_end`: the next window's first gap is measured from this
        // frame, so the first gap after a window is not the whole window.
        self.window_start = Some(now);
        self.frames = 0;
        self.gaps = 0;
        self.on_time = 0;
        self.late = 0;
        self.idle = 0;
        self.tick = Duration::ZERO;
        self.tick_max = Duration::ZERO;
        self.gap = Duration::ZERO;
        self.gap_max = Duration::ZERO;
        self.wait = Duration::ZERO;
        self.wait_max = Duration::ZERO;
        self.work = Duration::ZERO;
        self.work_max = Duration::ZERO;
        Some(report)
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let frames = self.frames.max(1) as f64;
        let gaps = self.gaps.max(1) as f64;
        write!(
            f,
            "gpui-mobile frame loop frames={} tick={:.2}ms tick_max={:.2}ms gap={:.2}ms gap_max={:.2}ms wait={:.2}ms wait_max={:.2}ms work={:.2}ms work_max={:.2}ms cadence={}/{}/{}",
            self.frames,
            self.tick.as_secs_f64() * 1000.0 / frames,
            self.tick_max.as_secs_f64() * 1000.0,
            self.gap.as_secs_f64() * 1000.0 / gaps,
            self.gap_max.as_secs_f64() * 1000.0,
            self.wait.as_secs_f64() * 1000.0 / gaps,
            self.wait_max.as_secs_f64() * 1000.0,
            self.work.as_secs_f64() * 1000.0 / gaps,
            self.work_max.as_secs_f64() * 1000.0,
            self.on_time,
            self.late,
            self.idle,
        )
    }
}

// Where the loop keeps its [`FrameReport`]: one per loop thread, next to the
// pacer, so the log line and the frames it describes live on the same thread.
thread_local! {
    static LOOP_REPORT: Cell<FrameReport> = Cell::new(FrameReport::default());
}

/// Records one loop frame from any thread after the tick completed. Returns
/// the summary when a window closed, so the caller only has to log it.
pub(crate) fn record(tick: Duration, interval: Duration) -> Option<Report> {
    LOOP_REPORT.with(|report| {
        let mut current = report.take();
        let closed = current.record(tick, interval);
        report.set(current);
        closed
    })
}

/// Records one blocking wait of the loop. The loop iterates several times per
/// frame, so `poll_events` runs more often than a frame is drawn; the waits
/// accumulate on the current thread and are charged to the next frame's gap.
pub(crate) fn record_wait(wait: Duration) {
    LOOP_REPORT.with(|report| {
        let mut current = report.take();
        current.record_wait(wait);
        report.set(current);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    /// The test device's 120 Hz interval.
    fn vsync() -> Duration {
        Duration::from_micros(8_333)
    }

    #[test]
    fn the_gap_is_the_idle_time_between_two_ticks() {
        let base = Instant::now();
        let mut report = FrameReport::default();

        // The very first frame has nothing to measure a gap against.
        assert!(report.record_at(base, ms(4), vsync()).is_none());
        // The second tick starts at 10 ms, so it waited 6 ms after the first
        // tick ended at 4 ms.
        assert!(report.record_at(base + ms(10), ms(4), vsync()).is_none());
        // The third tick starts at 1000 ms; the window closes with it.
        let summary = report
            .record_at(base + ms(2_000), ms(2), vsync())
            .expect("the window closes after two seconds");

        assert_eq!(summary.frames, 3);
        assert_eq!(summary.gaps, 2, "the first frame contributes no gap");
        assert_eq!(summary.tick, ms(10));
        assert_eq!(summary.tick_max, ms(4));
        // 6 ms before the second tick, 1988 ms before the third (which starts
        // at 1998 ms and takes 2 ms).
        assert_eq!(summary.gap, ms(1_994));
        assert_eq!(summary.gap_max, ms(1_988));
        // The second frame started within an interval of the first: on time.
        // The third is a second later, so it was not requested per frame.
        assert_eq!((summary.on_time, summary.late, summary.idle), (1, 0, 1));
    }

    #[test]
    fn a_frame_that_skipped_one_vsync_is_late() {
        let base = Instant::now();
        let mut report = FrameReport::default();

        // A 13 ms start-to-start period is 1.6 intervals at 120 Hz: the frame
        // was served one vsync late, but not idled over.
        assert!(report.record_at(base, ms(2), vsync()).is_none());
        assert!(report.record_at(base + ms(13), ms(2), vsync()).is_none());
        // Two seconds later the window closes; that frame was not requested
        // per interval at all.
        let summary = report
            .record_at(base + ms(2_000), ms(2), vsync())
            .expect("the window closes after two seconds");

        assert_eq!((summary.on_time, summary.late, summary.idle), (0, 1, 1));
    }

    #[test]
    fn a_long_tick_shortens_the_gap_instead_of_going_negative() {
        let base = Instant::now();
        let mut report = FrameReport::default();

        // The second frame lands at 2000 ms and its tick took 1996 ms, so the
        // tick started 4 ms in: the gap is the 4 ms the loop idled after the
        // first tick ended, and `tick + gap` is the whole interval.
        assert!(report.record_at(base, ms(4), vsync()).is_none());
        let summary = report
            .record_at(base + ms(2_000), ms(1_996), vsync())
            .expect("the window closes after two seconds");

        assert_eq!(summary.gaps, 1);
        assert_eq!(summary.gap, ms(4));
        assert_eq!(summary.gap_max, ms(4));
        assert_eq!((summary.on_time, summary.late, summary.idle), (0, 0, 1));
    }

    #[test]
    fn a_window_closes_after_two_seconds() {
        let base = Instant::now();
        let mut report = FrameReport::default();

        assert!(report.record_at(base, ms(1), vsync()).is_none());
        assert!(report.record_at(base + ms(1_999), ms(1), vsync()).is_none());
        assert!(
            report.record_at(base + ms(2_000), ms(1), vsync()).is_some(),
            "the window is two seconds long"
        );
    }

    #[test]
    fn the_next_window_starts_with_its_own_totals() {
        let base = Instant::now();
        let mut report = FrameReport::default();

        assert!(report.record_at(base, ms(4), vsync()).is_none());
        assert!(report.record_at(base + ms(2_000), ms(4), vsync()).is_some());

        let summary = report
            .record_at(base + ms(4_000), ms(4), vsync())
            .expect("the second window also closes");
        assert_eq!(summary.frames, 1, "the first window's frames are gone");
        assert_eq!(summary.gaps, 1, "including the gap from the last window");
    }

    #[test]
    fn the_report_prints_the_averages_and_the_worst_case() {
        let base = Instant::now();
        let mut report = FrameReport::default();

        assert!(report.record_at(base, ms(2), vsync()).is_none());
        assert!(report.record_at(base + ms(12), ms(4), vsync()).is_none());
        let summary = report
            .record_at(base + ms(2_000), ms(1_000), vsync())
            .expect("the window closes");

        assert_eq!(
            summary.to_string(),
            "gpui-mobile frame loop frames=3 tick=335.33ms tick_max=1000.00ms gap=498.00ms gap_max=988.00ms wait=0.00ms wait_max=0.00ms work=498.00ms work_max=988.00ms cadence=1/0/1"
        );
    }

    #[test]
    fn the_wait_is_split_out_of_the_gap() {
        let base = Instant::now();
        let mut report = FrameReport::default();

        assert!(report.record_at(base, ms(2), vsync()).is_none());
        // The loop blocked in `poll_events` for 5 ms of the 8 ms gap; the
        // remaining 3 ms is its own work between the two ticks.
        report.record_wait(ms(5));
        assert!(report.record_at(base + ms(10), ms(2), vsync()).is_none());
        // A wait longer than the gap cannot swallow the next tick's work: the
        // split clamps the wait at the gap and leaves work at zero.
        report.record_wait(ms(5_000));
        let summary = report
            .record_at(base + ms(2_000), ms(2), vsync())
            .expect("the window closes");

        assert_eq!(summary.gap, ms(1_996));
        assert_eq!(summary.wait, ms(1_993));
        assert_eq!(summary.work, ms(3));
        assert_eq!(summary.wait_max, ms(1_988));
        assert_eq!(summary.work_max, ms(3));
    }

    #[test]
    fn a_wait_before_the_first_frame_has_no_gap_to_belong_to() {
        let base = Instant::now();
        let mut report = FrameReport::default();

        // `poll_events` runs before there is a previous frame to charge; that
        // wait is dropped instead of being credited to the first gap.
        report.record_wait(ms(5));
        assert!(report.record_at(base, ms(2), vsync()).is_none());
        let summary = report
            .record_at(base + ms(2_000), ms(2), vsync())
            .expect("the window closes");

        assert_eq!(summary.wait, Duration::ZERO);
        assert_eq!(summary.work, summary.gap);
    }
}
