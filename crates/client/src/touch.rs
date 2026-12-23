//! Fingers to gestures. One finger works the tool, as the mouse's primary
//! button does. Two fingers act as a right-drag (pan a flat pane, orbit the
//! 3D one) and pinch to zoom; three act as a middle-drag (pan any pane).
//!
//! The first finger's press is held back until it moves or lifts, so a
//! second finger that lands a moment later has nothing to undo. Points are
//! CSS pixels and times are ms, both from the pointer event.

use crate::interaction::Button;

/// What the shell runs, in order.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Gesture {
    Press(Button, [f64; 2]),
    Move([f64; 2]),
    Release([f64; 2]),
    /// Scale the view's distance by `factor` about `at`.
    Zoom {
        at: [f64; 2],
        factor: f64,
    },
    DoubleTap([f64; 2]),
    /// Drop the gesture in progress and what it wrote.
    Cancel,
}

#[derive(Copy, Clone, Debug, Default, PartialEq)]
enum Phase {
    /// Nothing pressed. Fingers may still be down after a pinch: the last
    /// one to lift must not start drawing.
    #[default]
    Idle,
    /// One finger down, not yet sent.
    Held,
    /// One finger works the tool.
    One,
    /// Two or more fingers move the camera. `spread` is their mean distance
    /// from their middle.
    Many { spread: f64 },
}

#[derive(Clone, Debug, Default)]
pub struct Touches {
    fingers: Vec<(i32, [f64; 2])>,
    phase: Phase,
    /// Where and when the last tap ended.
    tap: Option<([f64; 2], f64)>,
}

/// A finger that moves less than this is tapping.
const SLOP_PX: f64 = 8.0;
const DOUBLE_TAP_MS: f64 = 350.0;
const DOUBLE_TAP_PX: f64 = 30.0;

fn dist(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

impl Touches {
    pub fn down(&mut self, id: i32, at: [f64; 2]) -> Vec<Gesture> {
        self.fingers.retain(|f| f.0 != id);
        if self.fingers.is_empty() {
            self.fingers.push((id, at));
            self.phase = Phase::Held;
            return Vec::new();
        }
        self.tap = None;
        // Before the new finger counts, so the release is where the last
        // move was.
        let mut out = self.stop();
        self.fingers.push((id, at));
        out.extend(self.start_many());
        out
    }

    pub fn moved(&mut self, id: i32, at: [f64; 2]) -> Vec<Gesture> {
        let Some(f) = self.fingers.iter_mut().find(|f| f.0 == id) else {
            return Vec::new();
        };
        match self.phase {
            Phase::Idle => {
                f.1 = at;
                Vec::new()
            }
            Phase::Held if dist(f.1, at) < SLOP_PX => Vec::new(),
            Phase::Held => {
                let from = std::mem::replace(&mut f.1, at);
                self.phase = Phase::One;
                vec![Gesture::Press(Button::Primary, from), Gesture::Move(at)]
            }
            Phase::One => {
                f.1 = at;
                vec![Gesture::Move(at)]
            }
            Phase::Many { spread: before } => {
                f.1 = at;
                let (at, spread) = self.middle();
                self.phase = Phase::Many { spread };
                let mut out = vec![Gesture::Move(at)];
                if before > 1.0 && spread > 1.0 && before != spread {
                    out.push(Gesture::Zoom {
                        at,
                        factor: before / spread,
                    });
                }
                out
            }
        }
    }

    pub fn up(&mut self, id: i32, at: [f64; 2], now: f64) -> Vec<Gesture> {
        if !self.fingers.iter().any(|f| f.0 == id) {
            return Vec::new();
        }
        match self.phase {
            Phase::Idle => {
                self.fingers.retain(|f| f.0 != id);
                Vec::new()
            }
            Phase::Held => {
                let at = self.fingers[0].1;
                self.fingers.clear();
                self.phase = Phase::Idle;
                let mut out = vec![Gesture::Press(Button::Primary, at), Gesture::Release(at)];
                match self.tap.take() {
                    Some((p, t)) if now - t < DOUBLE_TAP_MS && dist(p, at) < DOUBLE_TAP_PX => {
                        out.push(Gesture::DoubleTap(at));
                    }
                    _ => self.tap = Some((at, now)),
                }
                out
            }
            Phase::One => {
                self.fingers.clear();
                self.phase = Phase::Idle;
                self.tap = None;
                vec![Gesture::Release(at)]
            }
            Phase::Many { .. } => {
                let mut out = self.stop();
                self.fingers.retain(|f| f.0 != id);
                if self.fingers.len() >= 2 {
                    out.extend(self.start_many());
                }
                out
            }
        }
    }

    /// The browser took a finger away, as for a system gesture.
    pub fn cancelled(&mut self, id: i32) -> Vec<Gesture> {
        let out = match self.phase {
            Phase::Idle | Phase::Held => Vec::new(),
            Phase::One | Phase::Many { .. } => vec![Gesture::Cancel],
        };
        self.fingers.retain(|f| f.0 != id);
        self.phase = Phase::Idle;
        self.tap = None;
        out
    }

    /// Ends the gesture in progress because the number of fingers changed.
    fn stop(&mut self) -> Vec<Gesture> {
        match std::mem::take(&mut self.phase) {
            Phase::Idle | Phase::Held => Vec::new(),
            Phase::One => vec![Gesture::Cancel],
            Phase::Many { .. } => vec![Gesture::Release(self.middle().0)],
        }
    }

    fn start_many(&mut self) -> Option<Gesture> {
        let (at, spread) = self.middle();
        self.phase = Phase::Many { spread };
        let button = match self.fingers.len() {
            2 => Button::Secondary,
            _ => Button::Middle,
        };
        Some(Gesture::Press(button, at))
    }

    /// The fingers' middle, and their mean distance from it.
    fn middle(&self) -> ([f64; 2], f64) {
        let n = self.fingers.len().max(1) as f64;
        let sum = self
            .fingers
            .iter()
            .fold([0.0; 2], |s, (_, p)| [s[0] + p[0], s[1] + p[1]]);
        let at = [sum[0] / n, sum[1] / n];
        let spread = self.fingers.iter().map(|(_, p)| dist(*p, at)).sum::<f64>() / n;
        (at, spread)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Gesture::*;

    #[test]
    fn one_finger_works_the_tool_from_where_it_landed() {
        let mut t = Touches::default();
        assert_eq!(t.down(1, [10.0, 10.0]), []);
        assert_eq!(t.moved(1, [13.0, 10.0]), [], "within the slop");
        assert_eq!(
            t.moved(1, [30.0, 10.0]),
            [Press(Button::Primary, [10.0, 10.0]), Move([30.0, 10.0])]
        );
        assert_eq!(t.moved(1, [40.0, 10.0]), [Move([40.0, 10.0])]);
        assert_eq!(t.up(1, [40.0, 10.0], 0.0), [Release([40.0, 10.0])]);
    }

    #[test]
    fn a_second_finger_before_the_first_moves_never_presses_the_tool() {
        let mut t = Touches::default();
        let mut all = t.down(1, [0.0, 0.0]);
        all.extend(t.down(2, [100.0, 0.0]));
        assert_eq!(all, [Press(Button::Secondary, [50.0, 0.0])]);
        assert_eq!(t.up(1, [0.0, 0.0], 0.0), [Release([50.0, 0.0])]);
        assert_eq!(t.moved(2, [300.0, 0.0]), [], "the finger left does nothing");
        assert_eq!(t.up(2, [300.0, 0.0], 0.0), []);
    }

    #[test]
    fn a_second_finger_mid_drag_cancels_the_drag() {
        let mut t = Touches::default();
        t.down(1, [0.0, 0.0]);
        t.moved(1, [20.0, 0.0]);
        assert_eq!(
            t.down(2, [120.0, 0.0]),
            [Cancel, Press(Button::Secondary, [70.0, 0.0])]
        );
    }

    #[test]
    fn spreading_two_fingers_zooms_in_about_their_middle() {
        let mut t = Touches::default();
        t.down(1, [0.0, 0.0]);
        t.down(2, [100.0, 0.0]);
        assert_eq!(
            t.moved(2, [200.0, 0.0]),
            [
                Move([100.0, 0.0]),
                Zoom {
                    at: [100.0, 0.0],
                    factor: 0.5
                }
            ]
        );
    }

    #[test]
    fn two_fingers_moving_together_do_not_drift_the_zoom() {
        let mut t = Touches::default();
        t.down(1, [0.0, 0.0]);
        t.down(2, [100.0, 0.0]);
        let mut factor = 1.0;
        for i in 1..=20 {
            let y = f64::from(i) * 5.0;
            for (id, x) in [(1, 0.0), (2, 100.0)] {
                for g in t.moved(id, [x, y]) {
                    if let Zoom { factor: f, .. } = g {
                        factor *= f;
                    }
                }
            }
        }
        assert!((factor - 1.0_f64).abs() < 1e-9, "{factor}");
    }

    #[test]
    fn a_third_finger_pans_and_lifting_it_goes_back_to_two() {
        let mut t = Touches::default();
        t.down(1, [0.0, 0.0]);
        t.down(2, [90.0, 0.0]);
        assert_eq!(
            t.down(3, [0.0, 90.0]),
            [Release([45.0, 0.0]), Press(Button::Middle, [30.0, 30.0])]
        );
        assert_eq!(
            t.up(3, [0.0, 90.0], 0.0),
            [Release([30.0, 30.0]), Press(Button::Secondary, [45.0, 0.0])]
        );
    }

    #[test]
    fn two_quick_taps_in_one_place_are_a_double_tap() {
        let tap = |t: &mut Touches, x: f64, at: f64| {
            t.down(1, [x, 0.0]);
            t.up(1, [x, 0.0], at)
        };
        let double = |g: &[Gesture]| g.iter().any(|g| matches!(g, DoubleTap(_)));
        let mut t = Touches::default();
        assert!(!double(&tap(&mut t, 0.0, 0.0)));
        assert!(double(&tap(&mut t, 5.0, 200.0)));
        assert!(!double(&tap(&mut t, 5.0, 300.0)), "a third tap starts over");
        assert!(!double(&tap(&mut t, 5.0, 900.0)), "too slow");
        assert!(!double(&tap(&mut t, 90.0, 1000.0)), "too far");
    }

    #[test]
    fn a_cancelled_finger_drops_its_gesture() {
        let mut t = Touches::default();
        t.down(1, [0.0, 0.0]);
        assert_eq!(t.cancelled(1), [], "nothing was sent yet");
        t.down(1, [0.0, 0.0]);
        t.moved(1, [50.0, 0.0]);
        assert_eq!(t.cancelled(1), [Cancel]);
        assert_eq!(t.moved(1, [60.0, 0.0]), []);
    }
}
