//! Vsync-paced, demand-driven frames for the Android loops.
//!
//! Both loops — [`jni::run_event_loop`](super::jni::run_event_loop) over
//! `android-activity` and the [`host`](super::host) render thread — used to
//! call [`AndroidWindow::request_frame`](super::window::AndroidWindow::request_frame)
//! on every iteration and pace themselves with a sleep, leaving the frame rate
//! to the swapchain: with `Mailbox` presentation a scrolling window was drawn
//! as fast as the CPU could lay it out, most of those frames were dropped by
//! the compositor, and an idle window still cost a wakeup every 500 µs.
//!
//! Now the loop draws only when GPUI asked for a frame *and* a vsync has
//! passed since:
//!
//! 1. GPUI raises demand through `PlatformWindow::frame_waker` /
//!    `schedule_frame` (both forwarded here by `AndroidPlatformWindow`), a
//!    surface swap or a resume raise it through [`resume`], and software
//!    keyboard input raises it from the UI thread through [`wake`].
//! 2. The first demand since the last frame asks the vsync thread to post
//!    one `AChoreographer` frame callback. When it fires, the vsync thread
//!    marks a frame due and wakes the loop's `ALooper`.
//! 3. The loop takes the due frame with [`take_frame`] and ticks GPUI once.
//!    A frame that left the window dirty (an animation, a fling) re-raises
//!    demand from inside the tick, which posts the next callback.
//!
//! Between frames the loop blocks on the looper for as long as
//! [`poll_timeout`] allows; input and lifecycle commands reach the looper
//! through their own file descriptors and main-thread tasks wake it with
//! `ALooper_wake`, so nothing is missed while it sleeps.
//!
//! The choreographer lives on its own thread rather than the loop's looper
//! because `android-activity` treats every looper source it did not register
//! as an error (`Spurious ALOOPER_POLL_CALLBACK`, logged on each delivery —
//! at 60 Hz that is a logcat flood); a plain `ALooper_wake` is the one signal
//! it accepts silently. The hop costs a few microseconds per frame.
//!
//! The pacing itself lives in the platform-neutral, unit-tested
//! [`FramePacer`]; this module is the thread-local instance plus the vsync
//! thread and `ALooper` glue around it. Without a choreographer (no looper
//! available to the vsync thread) the pacer spaces frames by a 60 Hz clock.
//! With one, the callback timestamps also measure the panel's real rate, so a
//! 90 or 120 Hz display is paced (and its watchdog counted) in its own
//! interval instead of the 60 Hz guess.

use std::{
    cell::RefCell,
    ptr,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicI64, AtomicPtr, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use crate::frame_pacer::{FramePacer, MAX_INTERVAL, MIN_INTERVAL};

/// Longest the loop blocks with nothing due; a missed wakeup costs at most
/// this much latency instead of a frozen app.
const IDLE_POLL_CAP: Duration = Duration::from_secs(1);

/// The refresh interval the pacer starts with, before the choreographer has
/// reported the panel's real rate: 60 Hz, the common case. The clock fallback
/// spaces frames by it and the watchdog counts in it, so a faster panel only
/// makes both a little cautious until the first samples arrive.
const DEFAULT_REFRESH_INTERVAL: Duration = Duration::from_micros(16_667);

/// Spacing between vsync callbacks, as an exponentially weighted average in
/// nanoseconds, or `0` before the first sample. Written by the vsync thread,
/// read by the loop thread, adopted by the pacer when a frame is due.
static VSYNC_INTERVAL_NANOS: AtomicI64 = AtomicI64::new(0);

/// The previous callback's frame time in nanoseconds, or `-1`. The difference
/// to the next one is the sample above.
static LAST_VSYNC_NANOS: AtomicI64 = AtomicI64::new(-1);

/// Weight of one sample in [`VSYNC_INTERVAL_NANOS`]: 1/8, so the average
/// settles in about eight vsyncs (66 ms at 120 Hz, 133 ms at 60 Hz).
const VSYNC_SAMPLE_WEIGHT: i64 = 8;

thread_local! {
    /// The loop thread's pacer, installed by [`install`].
    static PACER: RefCell<Option<FramePacer>> = const { RefCell::new(None) };
}

/// The loop thread's `ALooper`, for [`wake`] from other threads.
static MAIN_LOOPER: AtomicPtr<ndk_sys::ALooper> = AtomicPtr::new(ptr::null_mut());

/// The vsync thread's `ALooper`; null while it has no choreographer.
static VSYNC_LOOPER: AtomicPtr<ndk_sys::ALooper> = AtomicPtr::new(ptr::null_mut());

/// The vsync thread, spawned once per process; `true` if it found a
/// choreographer.
static VSYNC_THREAD: OnceLock<bool> = OnceLock::new();

/// The loop asked the vsync thread to post a frame callback.
static POST_REQUESTED: AtomicBool = AtomicBool::new(false);

/// A frame callback fired and its frame has not been handed to the pacer yet.
static FRAME_DUE: AtomicBool = AtomicBool::new(false);

/// Demand raised from a thread that is not the loop thread; the loop turns it
/// into [`schedule_frame`] on its next iteration.
static OFF_THREAD_DEMAND: AtomicBool = AtomicBool::new(false);

/// Installs the pacer on the calling thread, which must own an `ALooper`
/// (`android-activity`'s native thread, or the host render thread after
/// `ALooper_prepare`). Idempotent; spawns the vsync thread on first use.
pub(crate) fn install() {
    // SAFETY: plain query of the calling thread's looper.
    let looper = unsafe { ndk_sys::ALooper_forThread() };
    if looper.is_null() {
        // Tamuco: this used to fail silently, leaving `wake_looper` a no-op so
        // frames only started on unrelated looper events.
        log::error!(
            "frame_source: install() found no ALooper on this thread; vsync wakeups will be dropped"
        );
    }
    MAIN_LOOPER.store(looper, Ordering::Release);

    let has_choreographer = *VSYNC_THREAD.get_or_init(spawn_vsync_thread);
    PACER.with(|slot| {
        if slot.borrow().is_some() {
            return;
        }
        let pacer = if has_choreographer {
            FramePacer::with_vsync(
                Box::new(|| {
                    POST_REQUESTED.store(true, Ordering::Release);
                    wake_looper(&VSYNC_LOOPER);
                }),
                DEFAULT_REFRESH_INTERVAL,
            )
        } else {
            log::warn!("frame_source: no AChoreographer available; pacing by clock");
            FramePacer::with_clock(DEFAULT_REFRESH_INTERVAL)
        };
        *slot.borrow_mut() = Some(pacer);
    });
}

/// Starts the vsync thread and waits until it reports whether it has a
/// choreographer, so the caller can pick the pacer to match.
fn spawn_vsync_thread() -> bool {
    let (ready_tx, ready_rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("gpui-vsync".into())
        .spawn(move || vsync_thread(ready_tx));
    match spawned {
        Ok(_) => ready_rx.recv().unwrap_or(false),
        Err(err) => {
            log::warn!("frame_source: could not spawn the vsync thread: {err}");
            false
        }
    }
}

fn vsync_thread(ready: mpsc::Sender<bool>) {
    // SAFETY: called once on this fresh thread; `AChoreographer_getInstance`
    // needs the looper to exist first and returns null otherwise.
    let (looper, choreographer) = unsafe {
        let looper = ndk_sys::ALooper_prepare(0);
        let choreographer = if looper.is_null() {
            ptr::null_mut()
        } else {
            ndk_sys::AChoreographer_getInstance()
        };
        (looper, choreographer)
    };
    if choreographer.is_null() {
        let _ = ready.send(false);
        return;
    }
    VSYNC_LOOPER.store(looper, Ordering::Release);
    let _ = ready.send(true);

    loop {
        if POST_REQUESTED.swap(false, Ordering::AcqRel) {
            // SAFETY: the choreographer belongs to this thread and lives as
            // long as it; the callback takes no data pointer.
            unsafe {
                ndk_sys::AChoreographer_postFrameCallback(
                    choreographer,
                    Some(on_vsync),
                    ptr::null_mut(),
                )
            };
        }
        // Returns on the frame callback (delivered through this looper) and on
        // a wake from `POST_REQUESTED`.
        // SAFETY: called only from the thread that owns this looper.
        unsafe { ndk_sys::ALooper_pollOnce(-1, ptr::null_mut(), ptr::null_mut(), ptr::null_mut()) };
    }
}

unsafe extern "C" fn on_vsync(
    frame_time_nanos: std::os::raw::c_long,
    _data: *mut std::ffi::c_void,
) {
    record_vsync(frame_time_nanos as i64);
    FRAME_DUE.store(true, Ordering::Release);
    wake_looper(&MAIN_LOOPER);
}

/// Feeds one choreographer timestamp into the refresh-interval average.
///
/// A gap outside [`MIN_INTERVAL`]..=[`MAX_INTERVAL`] is not a slower panel: it
/// is the app idling between animations, or the display switching rate. The
/// average then restarts, so the next pair of consecutive callbacks seeds the
/// new rate instead of being smoothed against the old one.
fn record_vsync(nanos: i64) {
    if nanos <= 0 {
        return;
    }
    let last = LAST_VSYNC_NANOS.swap(nanos, Ordering::AcqRel);
    if last <= 0 {
        return;
    }
    let delta = nanos - last;
    if !(MIN_INTERVAL.as_nanos() as i64..=MAX_INTERVAL.as_nanos() as i64).contains(&delta) {
        VSYNC_INTERVAL_NANOS.store(0, Ordering::Release);
        return;
    }
    let previous = VSYNC_INTERVAL_NANOS.load(Ordering::Acquire);
    let next = if previous <= 0 {
        delta
    } else {
        previous + (delta - previous) / VSYNC_SAMPLE_WEIGHT
    };
    VSYNC_INTERVAL_NANOS.store(next, Ordering::Release);
}

/// Moves the pacer onto the panel's observed rate once a callback has fired.
///
/// The average keeps moving by a few microseconds after it has settled, so a
/// rate change is logged (once, and only when it moves by a tenth) and the
/// drift is not.
fn adopt_vsync_interval(pacer: &FramePacer) {
    let nanos = VSYNC_INTERVAL_NANOS.load(Ordering::Acquire);
    if nanos <= 0 {
        return;
    }
    let interval = Duration::from_nanos(nanos as u64);
    let previous = pacer.interval();
    if !pacer.set_interval(interval) {
        return;
    }
    const REPORTED_SHIFT: f64 = 0.1;
    let shift = (interval.as_secs_f64() - previous.as_secs_f64()).abs() / previous.as_secs_f64();
    if shift >= REPORTED_SHIFT {
        log::info!(
            "frame_source: display refresh {:.2} ms ({:.1} Hz)",
            interval.as_secs_f64() * 1000.0,
            1.0 / interval.as_secs_f64(),
        );
    }
}

fn wake_looper(looper: &AtomicPtr<ndk_sys::ALooper>) {
    let looper = looper.load(Ordering::Acquire);
    if looper.is_null() {
        // Log once: this is called per frame, and a null looper used to make
        // the whole frame source a silent no-op.
        static WARNED: AtomicBool = AtomicBool::new(false);
        if !WARNED.swap(true, Ordering::Relaxed) {
            log::warn!(
                "frame_source: wake_looper called with a null looper; the loop will not be woken for frames"
            );
        }
        return;
    }
    // SAFETY: `ALooper_wake` is documented as safe to call from any thread.
    unsafe { ndk_sys::ALooper_wake(looper) };
}

/// Runs `f` on the loop thread's pacer after handing it any vsync the vsync
/// thread reported since the last call, and the refresh rate that came with it.
fn with_pacer<R>(f: impl FnOnce(&FramePacer) -> R) -> Option<R> {
    PACER.with(|slot| {
        let slot = slot.borrow();
        let pacer = slot.as_ref()?;
        if FRAME_DUE.swap(false, Ordering::AcqRel) {
            pacer.on_vsync();
            adopt_vsync_interval(pacer);
        }
        Some(f(pacer))
    })
}

/// Asks for a frame at the next vsync. On the loop thread this posts the
/// callback (once); from any other thread it records the demand and wakes the
/// loop so it can post.
pub(crate) fn schedule_frame() {
    if with_pacer(|pacer| pacer.schedule(Instant::now())).is_none() {
        OFF_THREAD_DEMAND.store(true, Ordering::Release);
        wake();
    }
}

/// Re-posts the vsync callback after a surface swap or a resume: a callback
/// posted before the app went to the background may never fire.
pub(crate) fn resume() {
    if with_pacer(|pacer| pacer.resume(Instant::now())).is_none() {
        schedule_frame();
    }
}

/// Whether the loop should tick GPUI now. Call once per loop iteration,
/// only while the window can draw; a frame left untaken stays due.
pub(crate) fn take_frame() -> bool {
    if OFF_THREAD_DEMAND.swap(false, Ordering::AcqRel) {
        schedule_frame();
    }
    with_pacer(|pacer| pacer.take_frame(Instant::now())).unwrap_or(false)
}

/// How long the loop may block on its looper: zero with a frame due, up to
/// two display intervals while a vsync callback is posted (a backstop for a
/// delivery that was lost), up to the next delayed dispatcher task or the
/// fallback frame otherwise, and never more than [`IDLE_POLL_CAP`]. `can_draw`
/// is whether the loop would take a frame right now; while the window is
/// inactive a due frame stays owed but must not keep the loop awake.
pub(crate) fn poll_timeout(next_delayed_task: Option<Instant>, can_draw: bool) -> Duration {
    let now = Instant::now();
    let mut timeout = IDLE_POLL_CAP;
    if let Some(due) = next_delayed_task {
        timeout = timeout.min(due.saturating_duration_since(now));
    }
    if can_draw {
        let pacer_timeout = with_pacer(|pacer| {
            // Tamuco: a callback that never fires (surface swap, background,
            // paused choreographer) used to leave `posted` set forever, so no
            // callback was ever posted again. Two intervals without a frame or
            // a due frame means it was dropped.
            if pacer.repost_lost_callback(now) {
                static WARNED: AtomicBool = AtomicBool::new(false);
                if !WARNED.swap(true, Ordering::Relaxed) {
                    log::warn!(
                        "frame_source: vsync callback did not fire within two intervals; re-posting"
                    );
                }
            }
            pacer.poll_timeout(now)
        });
        if let Some(Some(frame)) = pacer_timeout {
            timeout = timeout.min(frame);
        }
    }
    // The loops hand this to `ALooper_pollOnce` in whole milliseconds; round
    // up so a sub-millisecond remainder does not become a zero-timeout spin.
    Duration::from_millis(timeout.as_micros().div_ceil(1000) as u64)
}

/// Wakes the loop from any thread so it notices work that arrived outside
/// the looper's file descriptors (`TEXT_INPUT_DIRTY`, [`schedule_frame`]
/// from another thread). A no-op before [`install`].
pub(crate) fn wake() {
    wake_looper(&MAIN_LOOPER);
}
