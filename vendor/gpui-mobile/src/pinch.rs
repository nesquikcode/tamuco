//! Two-finger gesture tracking shared by the mobile backends.
//!
//! GPUI's portable touch recognizer follows a single contact, so neither
//! Android nor iOS can produce a [`gpui::PinchEvent`] on their own. This
//! tracker watches the raw contacts a platform delivers and turns a pair of
//! fingers into zoom steps (pinch) and rotation steps (twist).
//!
//! gpui-pre's `PinchEvent` has no rotation field, so a rotation is encoded as
//! a pinch event with the shift bit set and `delta` carrying the angle in
//! quarter turns: `+0.5` is a clockwise 45° twist, `-0.25` the other way.
//! Separating a twisting pair emits a shift pinch with `delta == 0`, which the
//! client treats as "settle on the nearest quarter turn". The client reads the
//! bit back, see `tamuco`'s `media_viewer::transform::pinch_action`. The
//! encoding is a workaround, not a convention; keep both sides in sync.

/// Raw contact actions, matching `AMOTION_EVENT_ACTION_*` after masking.
pub const ACTION_DOWN: u32 = 0;
pub const ACTION_UP: u32 = 1;
pub const ACTION_MOVE: u32 = 2;
pub const ACTION_CANCEL: u32 = 3;

/// One gesture step produced by two fingers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PinchUpdate {
    /// The distance between the fingers changed. `delta` is a fraction of the
    /// previous distance (`0.1` means 10% further apart).
    Zoom { x: f32, y: f32, delta: f32 },
    /// The finger pair twisted. `turns` is the angle change in quarter turns:
    /// `0.5` is 45° clockwise, `-0.25` is 22.5° counter-clockwise. The client
    /// rotates the picture by the same fraction, so the image follows the
    /// fingers instead of jumping between 90° positions.
    Rotate { x: f32, y: f32, turns: f32 },
    /// The finger pair that was twisting separated. The client settles the
    /// picture on the nearest quarter turn.
    RotationEnd { x: f32, y: f32 },
}

/// Finger rotation that produces one quarter turn of the picture. 1:1 with
/// the picture keeps the gesture predictable: twist the fingers 90° clockwise
/// and the photo turns 90° clockwise.
pub const ROTATION_STEP: f32 = std::f32::consts::FRAC_PI_2;

/// Ignore distance changes below this fraction so the small wobble of a pure
/// twist does not also zoom the picture.
const ZOOM_DEAD_ZONE: f32 = 0.004;

/// Ignore angular jitter below this many radians.
const ANGLE_DEAD_ZONE: f32 = 0.01;

#[derive(Clone, Copy, Debug)]
struct Contact {
    id: i32,
    x: f32,
    y: f32,
}

/// Follows up to two contacts and emits pinch/rotation steps.
#[derive(Default)]
pub struct PinchTracker {
    contacts: Vec<Contact>,
    last_distance: Option<f32>,
    last_angle: Option<f32>,
    /// At least one twist sample was emitted since the pair formed, so a
    /// rotation-end must be reported when the pair separates.
    rotated: bool,
}

impl PinchTracker {
    /// Feeds one contact sample and returns the steps it completes. `x`/`y`
    /// are logical window coordinates.
    pub fn touch(&mut self, id: i32, action: u32, x: f32, y: f32) -> Vec<PinchUpdate> {
        match action {
            ACTION_DOWN => {
                let mut updates = Vec::new();
                if self.contacts.len() < 2 && !self.contacts.iter().any(|c| c.id == id) {
                    self.contacts.push(Contact { id, x, y });
                } else {
                    // A third finger (or a duplicate id) makes the pair
                    // ambiguous; drop the gesture until the extra finger lifts.
                    updates = self.finish_rotation();
                    self.contacts.clear();
                }
                self.reset_pair();
                updates
            }
            ACTION_MOVE => {
                let Some(contact) = self.contacts.iter_mut().find(|c| c.id == id) else {
                    return Vec::new();
                };
                contact.x = x;
                contact.y = y;
                self.pair_updates()
            }
            ACTION_UP | ACTION_CANCEL => {
                let updates = self.finish_rotation();
                self.contacts.retain(|c| c.id != id);
                self.reset_pair();
                updates
            }
            _ => Vec::new(),
        }
    }

    /// Reports the end of a twist while the pair is still known, so the client
    /// can ease the picture onto the nearest quarter turn.
    fn finish_rotation(&self) -> Vec<PinchUpdate> {
        if !self.rotated || self.contacts.len() != 2 {
            return Vec::new();
        }
        let (a, b) = (self.contacts[0], self.contacts[1]);
        vec![PinchUpdate::RotationEnd {
            x: (a.x + b.x) * 0.5,
            y: (a.y + b.y) * 0.5,
        }]
    }

    fn reset_pair(&mut self) {
        if self.contacts.len() == 2 {
            let (a, b) = (self.contacts[0], self.contacts[1]);
            self.last_distance = Some(distance(a, b));
            self.last_angle = Some(angle(a, b));
        } else {
            self.last_distance = None;
            self.last_angle = None;
        }
        self.rotated = false;
    }

    fn pair_updates(&mut self) -> Vec<PinchUpdate> {
        if self.contacts.len() != 2 {
            return Vec::new();
        }
        let (a, b) = (self.contacts[0], self.contacts[1]);
        let x = (a.x + b.x) * 0.5;
        let y = (a.y + b.y) * 0.5;
        let distance = distance(a, b);
        let angle = angle(a, b);
        let mut updates = Vec::new();

        let mut zoom = 0.0;
        if let Some(last) = self.last_distance {
            // A zero baseline would turn the first distance into an infinite
            // ratio; a real pair is never coincident, but the guard is cheap.
            if last > f32::EPSILON {
                let delta = distance / last - 1.0;
                if delta.abs() >= ZOOM_DEAD_ZONE {
                    zoom = delta;
                }
            }
        }
        // Always move the baseline forward: a slow pinch is a series of small
        // steps and they must accumulate, not be swallowed by the dead zone.
        self.last_distance = Some(distance);
        if zoom != 0.0 {
            updates.push(PinchUpdate::Zoom { x, y, delta: zoom });
        }

        if let Some(last) = self.last_angle {
            let turn = wrap_angle(angle - last);
            if turn.abs() >= ANGLE_DEAD_ZONE {
                self.rotated = true;
                updates.push(PinchUpdate::Rotate {
                    x,
                    y,
                    turns: turn / ROTATION_STEP,
                });
            }
        }
        self.last_angle = Some(angle);
        updates
    }
}

fn distance(a: Contact, b: Contact) -> f32 {
    ((b.x - a.x).powi(2) + (b.y - a.y).powi(2)).sqrt()
}

/// Screen coordinates have y pointing down, so a clockwise twist increases
/// the angle.
fn angle(a: Contact, b: Contact) -> f32 {
    (b.y - a.y).atan2(b.x - a.x)
}

/// Normalizes an angle difference to `(-PI, PI]` so crossing the -PI/PI seam
/// does not look like a full turn.
fn wrap_angle(angle: f32) -> f32 {
    let two_pi = std::f32::consts::TAU;
    let mut wrapped = angle % two_pi;
    if wrapped <= -std::f32::consts::PI {
        wrapped += two_pi;
    } else if wrapped > std::f32::consts::PI {
        wrapped -= two_pi;
    }
    wrapped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spreading_fingers_zoom_in() {
        let mut tracker = PinchTracker::default();
        tracker.touch(1, ACTION_DOWN, 100.0, 100.0);
        tracker.touch(2, ACTION_DOWN, 200.0, 100.0);
        let updates = tracker.touch(2, ACTION_MOVE, 250.0, 100.0);
        let Some(PinchUpdate::Zoom { delta, .. }) = updates.first() else {
            panic!("expected a zoom update, got {updates:?}");
        };
        assert!((*delta - 0.5).abs() < 0.001, "delta was {delta}");
    }

    #[test]
    fn tiny_distance_wobble_is_ignored() {
        let mut tracker = PinchTracker::default();
        tracker.touch(1, ACTION_DOWN, 0.0, 0.0);
        tracker.touch(2, ACTION_DOWN, 100.0, 0.0);
        let updates = tracker.touch(2, ACTION_MOVE, 100.1, 0.0);
        assert!(
            !updates
                .iter()
                .any(|u| matches!(u, PinchUpdate::Zoom { .. }))
        );
    }

    #[test]
    fn a_quarter_twist_rotates_clockwise() {
        let mut tracker = PinchTracker::default();
        tracker.touch(1, ACTION_DOWN, 0.0, 50.0);
        tracker.touch(2, ACTION_DOWN, 100.0, 50.0);
        let mut turns = 0.0;
        // Rotate the pair around its centre in small steps so no single
        // sample jumps more than the dead zone.
        for tick in 1..=9 {
            let angle = std::f32::consts::FRAC_PI_2 * (tick as f32 / 9.0);
            let (sin, cos) = angle.sin_cos();
            let (ax, ay) = (50.0 - 50.0 * cos, 50.0 - 50.0 * sin);
            let (bx, by) = (50.0 + 50.0 * cos, 50.0 + 50.0 * sin);
            tracker.touch(1, ACTION_MOVE, ax, ay);
            for update in tracker.touch(2, ACTION_MOVE, bx, by) {
                if let PinchUpdate::Rotate { turns: step, .. } = update {
                    turns += step;
                }
            }
        }
        assert!((turns - 1.0).abs() < 0.001, "turns were {turns}");
    }

    #[test]
    fn a_twist_ends_with_a_rotation_end() {
        let mut tracker = PinchTracker::default();
        tracker.touch(1, ACTION_DOWN, 0.0, 50.0);
        tracker.touch(2, ACTION_DOWN, 100.0, 50.0);
        tracker.touch(2, ACTION_MOVE, 100.0, 60.0);
        let updates = tracker.touch(2, ACTION_UP, 100.0, 60.0);
        assert!(
            updates
                .iter()
                .any(|update| matches!(update, PinchUpdate::RotationEnd { .. })),
            "expected a rotation end, got {updates:?}"
        );
    }

    #[test]
    fn a_plain_pinch_does_not_end_a_rotation() {
        let mut tracker = PinchTracker::default();
        tracker.touch(1, ACTION_DOWN, 0.0, 50.0);
        tracker.touch(2, ACTION_DOWN, 100.0, 50.0);
        tracker.touch(2, ACTION_MOVE, 120.0, 50.0);
        let updates = tracker.touch(2, ACTION_UP, 120.0, 50.0);
        assert!(updates.is_empty(), "unexpected updates: {updates:?}");
    }

    #[test]
    fn counter_clockwise_turns_negative() {
        let mut tracker = PinchTracker::default();
        tracker.touch(1, ACTION_DOWN, 0.0, 50.0);
        tracker.touch(2, ACTION_DOWN, 100.0, 50.0);
        let mut turns = 0.0;
        for tick in 1..=9 {
            let angle = -std::f32::consts::FRAC_PI_2 * (tick as f32 / 9.0);
            let (sin, cos) = angle.sin_cos();
            let (ax, ay) = (50.0 - 50.0 * cos, 50.0 - 50.0 * sin);
            let (bx, by) = (50.0 + 50.0 * cos, 50.0 + 50.0 * sin);
            tracker.touch(1, ACTION_MOVE, ax, ay);
            for update in tracker.touch(2, ACTION_MOVE, bx, by) {
                if let PinchUpdate::Rotate { turns: step, .. } = update {
                    turns += step;
                }
            }
        }
        assert!((turns + 1.0).abs() < 0.001, "turns were {turns}");
    }

    #[test]
    fn a_third_finger_cancels_the_gesture() {
        let mut tracker = PinchTracker::default();
        tracker.touch(1, ACTION_DOWN, 0.0, 0.0);
        tracker.touch(2, ACTION_DOWN, 100.0, 0.0);
        tracker.touch(3, ACTION_DOWN, 50.0, 50.0);
        let updates = tracker.touch(2, ACTION_MOVE, 200.0, 0.0);
        assert!(updates.is_empty());
    }

    #[test]
    fn lifting_one_finger_stops_updates() {
        let mut tracker = PinchTracker::default();
        tracker.touch(1, ACTION_DOWN, 0.0, 0.0);
        tracker.touch(2, ACTION_DOWN, 100.0, 0.0);
        tracker.touch(1, ACTION_UP, 0.0, 0.0);
        let updates = tracker.touch(2, ACTION_MOVE, 300.0, 0.0);
        assert!(updates.is_empty());
    }
}
