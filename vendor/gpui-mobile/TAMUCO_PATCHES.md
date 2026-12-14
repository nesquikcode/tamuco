# Tamuco patches to `gpui-mobile`

This directory is a vendored copy of the `gpui-mobile` git dependency
(`https://github.com/itsbalamurali/gpui-mobile`, branch `main`, checkout
`5f6afdb`, package version `0.1.0`), wired in through

```toml
[patch."https://github.com/itsbalamurali/gpui-mobile"]
gpui-mobile = { path = "vendor/gpui-mobile" }
```

in the workspace `Cargo.toml`. The dependency line itself is unchanged, so the
patch applies to the same git source on desktop and Android.

The upstream `example/` app (demos, sample Android/iOS projects) and build
artifacts are not vendored: nothing in the library references them.

Upstream is unchanged except for the frame pacing, Back/IME, volume
pass-through, two-finger gesture and clipboard work below. Everything else
still tracks the git branch, so re-applying these edits when the crate is
updated is a small, well-contained diff.

## Why: animations ran at 28 fps on a 60 Hz phone

Measured on a realme 8i (60 Hz, Mali-G57 MC2, Vulkan, FIFO, 1080x2292). Every
animation settled at ~28 fps; a two-second frame summary read
`interval=35 ms`, `acquire=20 ms`, `render=1.1 ms`, `present=1.1 ms`,
`other=13 ms`. `probe_gpu`, measured after draining the queue, showed the GPU
needs only 14 ms for that frame, so the window was not GPU-bound. Two platform
bugs combined to make the swapchain, not the display, set the cadence:

1. `frame_pacer.rs` (`schedule`): once `now - last_frame_at >= interval` the
   pacer marked the frame due immediately and posted no `AChoreographer`
   callback. At a 35 ms interval that branch is taken every frame, so the
   pacer never waits for a vsync; the loop then called
   `get_current_texture()` ~7 ms after a vsync, blocking ~20 ms for the next
   one (the `acquire=20 ms` above).
2. `android/frame_source.rs` (`poll_timeout`): while a callback was posted and
   nothing else was due, the pacer returned `None`, so the loop slept up to
   `IDLE_POLL_CAP` = 1 s. Every lost wake cost a full-second gap (visible as
   the `max_interval` outliers).

## Changes

### `src/frame_pacer.rs`

- `schedule` (:95-114): the `interval_elapsed` branch no longer serves the
  frame at once. Every demand after the first frame posts a vsync callback and
  the frame is served by `on_vsync`, even when the previous frame overran the
  interval. Only the very first frame after an idle period (`last_frame_at` is
  `None`) is still due immediately: there is no pending callback and waiting
  would only delay the window appearing. This is the actual Tamuco fix: the
  swapchain cadence now follows the display instead of the GPU, and the frame
  reaches `get_current_texture` at the vsync that releases the buffer rather
  than ~7 ms after it. `take_frame` / `on_vsync` semantics are unchanged.
- `posted_at` field + `on_vsync` / `resume` / `schedule` bookkeeping: records
  when the callback was posted for the watchdog.
- `poll_timeout` (:167-177): while a callback is posted it returns
  `Some(2 * interval)` instead of `None` (see `frame_source.rs` below).
- `repost_lost_callback` (:183-197): new watchdog. A posted callback that has
  not fired within two display intervals is presumed dropped: `posted` is
  cleared and a fresh callback is posted. Returns `true` when it re-posted so
  the loop can log once.
- Module docs (:14-24) describe the new policy instead of the old
  "overrunning frames are served at once" rationale.
- Tests: `a_frame_that_overran_the_interval_is_served_at_once` is renamed to
  `a_frame_that_overran_the_interval_waits_for_the_next_vsync` and now asserts
  the callback is posted and the frame waits for `on_vsync`. This is a direct
  consequence of the policy change: at the measured 35 ms cadence the old
  assertion was exactly the bug (no callback, no vsync wait), so it cannot
  stay. `demand_posts_one_callback_until_it_fires` now expects
  `Some(INTERVAL * 2)` from `poll_timeout` instead of `None`, per the new
  1 s -> 34 ms backstop. Added `a_lost_callback_is_reposted_after_two_intervals`
  for the watchdog.

### `src/android/frame_source.rs`

- `REFRESH_INTERVAL` doc (:57-61): describes the watchdog/backstop roles
  instead of the removed "stop waiting for vsyncs" behaviour.
- `install` (:91-101): `error!` when `ALooper_forThread()` is null. Before,
  `wake_looper` silently no-opped and frames only started on unrelated events.
- `wake_looper` (:186-201): a null looper logs one `warn!` (guarded by a
  static `AtomicBool`), not one per frame.
- `poll_timeout` (:249-278): the watchdog is checked before sleeping, so a
  callback that survives two intervals is re-posted and logged once at `warn`.
  With the pacer change above the loop now sleeps at most ~34 ms instead of
  1 s while a frame is posted.
- `poll_timeout` doc (:243-248) updated to match.

## Why: Back with the keyboard open also closed the dialog

Reported on a realme 8i (Android 16, 3-button navigation) and reproduced on
Android 11. With the IME shown, pressing Back (the system draws it rotated,
i.e. "dismiss the keyboard") hid the keyboard *and* closed the open dialog.
With gesture navigation only the keyboard went away, because the system hides
the IME before delivering the gesture and the app never sees that press.

`GpuiActivity` is a `NativeActivity`, which calls `Window.takeInputQueue`: all
key events go to the native looper, and the Java view hierarchy
(`dispatchKeyEvent`, `onBackPressed`, the `EditText` proxy's `onKeyPreIme`)
never sees them. android-activity maps `AKEYCODE_BACK` to the `"escape"`
keystroke (`keyboard.rs`), so GPUI's Escape handler ran and did what Escape
does: dismiss the dialog. Android's own "Back hides the IME" branch lives in
`ViewRootImpl`/`PhoneWindow`, which NativeActivity bypasses, so it never ran.

The fix reproduces that platform rule in the layer that does see the key: a
Back press while the IME is visible hides the IME and is consumed; with the
IME already hidden, Back keeps its old Escape/fall-through behaviour.

## Changes: Back and the IME

### `src/android/jni.rs`

- `IME_VISIBLE` + `nativeImeVisible` (JNI) + `ime_visible()`: the Activity
  measures `WindowInsets.Type.ime()` visibility on every layout pass and
  pushes it over JNI. Cached in an `AtomicBool` so the input callback never
  calls into Java while a key is in flight. Initialised to `false`, so a
  Back press before the first layout pass behaves as it always did.
- `back_press_hides_ime()` + `BACK_DOWN_HID_IME`: a Back key-down while
  `IME_VISIBLE` is set calls `hide_keyboard_android()` and returns
  `InputStatus::Handled` without dispatching to GPUI; the matching key-up is
  swallowed too, as are repeats of a held key-down, because a key-up arriving
  at the Activity without its key-down is not a press. The flag is cleared on
  the key-up, so the next press takes the old path.
- `key_falls_through_to_activity` is untouched: with the IME hidden, Back
  still becomes Escape, and if GPUI does not consume it the Activity still
  leaves the app. A dialog that closes on Escape therefore closes on the
  second press.
- Input branch (`process_input_events`, `InputEvent::KeyEvent`): the check
  runs before GPUI dispatch, so no Escape reaches the dialog. One log line
  per press under the existing `gpui-android` logcat tag:
  `back ime_visible=true -> hide ime` or `back ime_visible=false -> forward`.
- Tests: `back_with_ime_visible_hides_the_ime_and_eats_its_key_up` covers
  both halves of the press, a held-key repeat, the flag reset, the IME-hidden
  path and unrelated keys.

### App-side counterpart (outside the vendored crate)

- `android/app/src/main/java/dev/gpui/mobile/GpuiInputActivity.java` pushes
  the visibility via `nativeImeVisible`, from `WindowInsets.Type.ime()`
  (API 30+) or the visible-frame measurement (API 26-29 fallback), and clears
  it as soon as the app itself hides the IME. Its `InputProxy.onKeyPreIme`
  now hides the IME instead of feeding Back back into GPUI as Escape; that
  hook is unreachable under NativeActivity, but kept correct for hosts that
  route keys through the view hierarchy.
- `android/app/src/main/AndroidManifest.xml` sets
  `android:enableOnBackInvokedCallback="false"`. The app registers no
  `OnBackInvokedCallback`; on every version Back arrives as `KEYCODE_BACK`
  on the input queue, and on 13+ opting out keeps that single path instead of
  a predictive-back round-trip. It also preserves the legacy `onBackPressed`
  used by the picker/permission helper activities.

## Why: two-finger pinch and twist never reached GPUI

`gpui-pre`'s portable touch recognizer follows a single contact and states
"Pinch recognition is not implemented yet", so `PinchEvent` listeners in the
viewer never fired on Android. Android does deliver every pointer sample to
`AndroidWindow::on_input`, though, so the vendor layer now synthesizes the
missing gesture from the raw pair of contacts.

## Changes: pinch and twist

### `src/pinch.rs` (new)

- `PinchTracker` follows up to two contacts. Distance changes become
  `PinchUpdate::Zoom` steps; accumulated angular change becomes
  `PinchUpdate::Rotate` steps of ±90°. Dead zones keep a pure twist from
  zooming and hand jitter from rotating.
- `PinchEvent` has no rotation field, so a rotation step is encoded as a pinch
  with `Modifiers::shift` set and `delta` holding whole quarter turns (+1
  clockwise, −1 counter-clockwise). The client decodes this in
  `media_viewer::transform::pinch_action`; both sides must change together.
- Tests cover spreading, a wobble that must not zoom, a quarter turn in each
  direction, a third finger cancelling the pair, and lifting one finger.

### `src/android/window.rs`

- The touch callback owns a `PinchTracker` and feeds it the same scaled
  coordinates it sends as `TouchEvent`s. Each completed step is dispatched as
  `PlatformInput::Pinch` with the pinch centre as its position. Ordinary
  `TouchEvent` delivery is unchanged, so taps, long presses, drags and the
  fling guard behave exactly as before.

## Why: the volume rocker did nothing

`NativeActivity` takes the window input queue (`Window.takeInputQueue`), so
`ViewRootImpl` and the Activity's `dispatchKeyEvent` never see key events:
everything arrives in `process_input_events` and, unless reported as
`InputStatus::Unhandled`, is consumed by the app. The generic key path
reported `Handled` for every key it did not recognise, volume included, so
the platform policy never got the chance to adjust the stream — the rocker
was dead in both directions.

## Changes: volume pass-through

- `key_belongs_to_system` covers `KEYCODE_VOLUME_UP`, `KEYCODE_VOLUME_DOWN`
  and `KEYCODE_VOLUME_MUTE`. The key-event branch checks it before GPUI
  dispatch and returns `android_activity::InputStatus::Unhandled`, which
  calls `AInputQueue_finishEvent(handled = false)`; the input dispatcher then
  falls back to the policy, which adjusts the music stream and shows the
  system volume panel. Repeats while the rocker is held take the same path.
- `GpuiActivity.dispatchKeyEvent` and its manual `adjustStreamVolume` call
  were removed: they were dead code on the NativeActivity path and would have
  double-adjusted the volume on a host that did dispatch keys through Java.
  `setVolumeControlStream(STREAM_MUSIC)` stays so a platform adjustment moves
  the media stream rather than the ringer.
- Test: `volume_keys_are_handed_back_to_the_system` pins the three volume
  codes and checks that Back and ordinary keys still go to GPUI.

## Why: copying a message put nothing on the clipboard

`cx.write_to_clipboard` reached `AndroidPlatform::write_to_clipboard`, but
`AndroidClipboard` in `src/android/platform.rs` was an in-memory
`Option<String>` stub: nothing ever called `ClipboardManager`. A "copy" looked
like it worked inside the app and pasting anywhere (or reading the clipboard
from another app) still showed the previous contents.

## Changes: system clipboard over JNI

### `src/android/platform.rs`

- `AndroidClipboard` is now a real `android.content.ClipboardManager` client
  reached through the existing `android::jni` helpers (`with_env`, `activity`,
  `JniExt`, `get_string`), the same path `open_url` uses.
  `Context.getSystemService("clipboard")` resolves the manager.
- Write: `ClipData.newPlainText("Tamuco", text)` then
  `ClipboardManager.setPrimaryClip(clip)`.
- Read: `getPrimaryClip()` → `getItemCount()` (bail on 0) → `getItemAt(0)` →
  `getText()` → `toString()`. `getText()` returns a `CharSequence`, not
  necessarily a `java.lang.String`, so the extra `toString()` keeps
  `GetStringUTFChars` on a real String. Null clip, null item, null text and Java
  exceptions all end as `None` or the fallback; failures are logged with
  `log::warn!`, never panicked.
- Exact JNI signatures:
  `getSystemService(Ljava/lang/String;)Ljava/lang/Object;`,
  `setPrimaryClip(Landroid/content/ClipData;)V`,
  `getPrimaryClip()Landroid/content/ClipData;`,
  `getItemCount()I`,
  `getItemAt(I)Landroid/content/ClipData$Item;`,
  `getText()Ljava/lang/CharSequence;`,
  `toString()Ljava/lang/String;`, and the static
  `newPlainText(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Landroid/content/ClipData;`.
- Fallback: the last written string stays in an in-process
  `Mutex<Option<String>>`. A write always mirrors into it; a read uses it only
  when no JVM exists or the JNI read fails, so text copied in another app wins
  over a stale mirror. This keeps the headless round-trip tests and any
  host-driven path working without a JVM or Activity.
- Locking: the platform state now stores `Arc<AndroidClipboard>` and
  `write_to_clipboard` / `read_from_clipboard` clone the handle before the JNI
  call, so `Mutex<AndroidPlatformState>` is never held across JNI. The call can
  run Java code that re-enters the platform (clip listeners, dispatched tasks)
  and that `parking_lot::Mutex` is not re-entrant.
- Tests: `clipboard_round_trip` and `clipboard_overwrite` are unchanged. They
  run through the fallback on a JVM-less build; on a device they exercise the
  real clipboard, where `clipboard_round_trip`'s initial `is_none()` assumes an
  empty system clipboard.

### Re-applying after an upstream update

Replace the whole `// ── clipboard ──` block (`CLIPBOARD_LABEL` through
`clipboard_manager`) and the three call sites:
`AndroidPlatformState.clipboard`, the inherent
`read_from_clipboard`/`write_to_clipboard`, and the `Platform` impl pair. No
Java-side helper is needed: unlike `packages/clipboard`, this path calls the
framework classes directly.

## Why: `other` was 7-14 ms and nobody knew whose

The renderer's summary subtracts what it measures (`acquire`, `render`,
`present`) from the interval and reports the rest as `other`. On the 120 Hz
panel of the test device `other` is 7.3-14.4 ms per frame — bigger than all
three measured terms — and it contains three different owners: GPUI laying out,
prepainting and painting; the loop's own work between frames; and the pacer
waiting for the next vsync. The renderer cannot split it, because the frame
starts before `WgpuRenderer::draw` is handed a scene.

Separately, the pacer's idea of the refresh interval was the 60 Hz constant
`REFRESH_INTERVAL`. That constant is also the unit of the lost-callback
watchdog (two intervals) and of the loop's backstop sleep, so on a 120 Hz panel
both were four vsyncs long, and the clock fallback would have capped the loop
at 60.

The first device log of the new instrumentation also showed that an averaged
estimate of the panel's interval cannot work (30, 40, 60 and 120 Hz inside a
second): see the `frame_source` section below.

## Changes: the loop's own numbers and the real refresh rate

### `src/frame_report.rs` (new)

- `FrameReport` keeps `tick` (the wall time inside `request_frame()`), `gap`
  (from the end of the previous tick to the start of this one), the `wait`/`work`
  split of that gap, their maxima, the frame count and a cadence split, and
  closes a two-second window like the renderer's summary does. `Display` prints
  one line:
  `gpui-mobile frame loop frames=... tick=... tick_max=... gap=... gap_max=... wait=... wait_max=... work=... work_max=... cadence=on/late/idle`.
- Cadence classifies each frame's `tick + gap` against the pacer's interval:
  one interval is on time, up to 2.5 is one skipped vsync, more is a frame the
  app did not request. Without it a mean gap of 5 ms cannot be told apart from
  "every third frame late", and an idle window reads as a missed deadline.
- `record_wait` accumulates the time the loop blocks in `poll_events` between
  frames; the next frame's gap splits into that wait and the loop's own work
  (`work = gap - wait`, the wait clamped at the gap). A wait before the first
  frame has no gap to belong to and is dropped.
- The gap is measured to the tick's *start* (`now - tick`), so the time a draw
  takes never lands in a gap: a slow frame shows up in `tick`, a frame that
  missed its vsync shows up as a `gap` one interval too long.
- Eight tests: the first frame has no gap, a long tick shortens the gap instead
  of making it negative, the wait is split out and clamped at the gap, a wait
  before the first frame is dropped, a 1.6-interval frame is `late`, a
  2.5-interval frame is `idle`, the window closes at two seconds, the totals
  reset, and the printed line. `rustc --edition 2024 --test src/frame_report.rs`.

### `src/android/jni.rs`

- The render branch wraps `win.request_frame()` in `Instant::now()` and feeds
  the elapsed time and the pacer's interval to `frame_report::record`,
  logging the summary when the window closes. The blocking `poll_events` at the
  top of each loop iteration is timed and fed to `frame_report::record_wait`, so
  the gap can be split into the vsync wait and the loop's own work. No behaviour
  change, one line every two seconds.

### `src/frame_pacer.rs`

- `interval` is a `Cell<Duration>` with `set_interval` (clamped to
  4-50 ms through `MIN_INTERVAL`/`MAX_INTERVAL`) and an `interval()` getter.
  The fallback spacing, the backstop (`poll_timeout`) and the watchdog
  (`repost_lost_callback`) read the current value instead of a constant.
- Tests: `a_faster_panel_tightens_the_backstop_and_the_watchdog` (an 8.3 ms
  interval makes both timers 16.7 ms instead of 32),
  `an_implausible_interval_is_ignored` and
  `the_clock_fallback_uses_the_adopted_interval`. 17 tests in the file.

### `src/android/frame_source.rs`

- `REFRESH_INTERVAL` → `DEFAULT_REFRESH_INTERVAL`: the value the pacer starts
  with, not the value it keeps.
- `on_vsync` now reads the choreographer's frame time and feeds it to a
  `Mutex<RefreshSamples>` (`frame_pacer.rs`): the last eight plausible deltas,
  estimate = the smallest. Averaging them was the first version and the first
  device log refuted it — 30.2, 39.9, 60.0 and 119.6 Hz within two seconds —
  because our posts land on frame boundaries, so a skipped vsync shows up as a
  second-interval delta. The minimum is the only one that is one vsync.
- `with_pacer` adopts the estimate with `pacer.set_interval` when a frame is
  due, and logs a change of a tenth or more, so the device log says which rate
  the pacer believes in:
  `frame_source: display refresh 8.36 ms (119.6 Hz)`.
- `interval()` exposes the pacer's current interval without consuming
  `FRAME_DUE` (`with_pacer` would mark a frame due outside `take_frame`) for
  the loop's cadence report.

## What is not verifiable here

No device, emulator, adb or GUI is used. The pacing numbers above come from
the existing on-device telemetry; the patch's effect (28 fps -> 60 fps and the
`acquire` wait disappearing) still has to be measured on the realme 8i. Unit
tests cover the pacer state machine, the frame report, the Back/IME decision
function and the pinch tracker (`rustc --edition 2024 --test
src/frame_pacer.rs`, `src/frame_report.rs` and `src/pinch.rs` keep those tests
runnable without an Android toolchain); the refresh-rate line has been read on
the device — it is what showed that the first, averaged estimate was measuring
how fast the app drew rather than the panel — while the tick/gap/cadence split
still needs a read on the two hot screens to prove that `request_frame()`
really brackets what the comments claim. The IME
visibility signal itself
(`WindowInsets.Type.ime()`, and the API 26-29 visible-frame fallback), the
synthesized pinch on a real pair of fingers (including that a pure twist does
not also zoom) and the hit-testing of the synthesized event against the photo
rectangle only prove themselves on a device. The volume pass-through needs the
same manual check: with the app in front, the rocker must move the media
stream and show the system volume panel without the app swallowing the press.
Watch `adb logcat -s gpui-android` and check for
`back ime_visible=true -> hide ime`
on the first Back press with the keyboard open and
`back ime_visible=false -> forward` on the next one. The clipboard path is in
the same category: `cargo check` proves the JNI calls type-check, not that
`ClipboardManager` accepts them. On the device, copy a message, switch to
another app and paste; then copy there and read the clipboard back in Tamuco.
A `clipboard ... via JNI failed` warning under the same tag means the framework
call was rejected and the app fell back to the in-process value.
