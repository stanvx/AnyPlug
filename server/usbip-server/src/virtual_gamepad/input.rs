//! State of the controls, and which report the host has to see next.

use std::collections::VecDeque;
use std::ops::{BitOr, BitOrAssign};
use std::time::{Duration, Instant};

/// Older presses are not worth showing any more. A host only stops asking for
/// this long if nobody has the gamepad open, or if the network stalls.
const MAX_AGE: Duration = Duration::from_secs(1);
const MAX_STEPS: usize = 64;

/// Largest value of a trigger.
pub const TRIGGER_MAX: u16 = 1023;
const TRIGGER_PRESSED: u16 = TRIGGER_MAX / 2;

/// A set of buttons, the directional pad included.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Buttons(pub u16);

impl Buttons {
    /// Lower face button.
    pub const A: Self = Self(1 << 0);
    /// Right face button.
    pub const B: Self = Self(1 << 1);
    /// Left face button.
    pub const X: Self = Self(1 << 2);
    /// Upper face button.
    pub const Y: Self = Self(1 << 3);
    pub const LEFT_SHOULDER: Self = Self(1 << 4);
    pub const RIGHT_SHOULDER: Self = Self(1 << 5);
    pub const SELECT: Self = Self(1 << 6);
    pub const START: Self = Self(1 << 7);
    pub const HOME: Self = Self(1 << 8);
    pub const LEFT_STICK: Self = Self(1 << 9);
    pub const RIGHT_STICK: Self = Self(1 << 10);
    pub const UP: Self = Self(1 << 11);
    pub const DOWN: Self = Self(1 << 12);
    pub const LEFT: Self = Self(1 << 13);
    pub const RIGHT: Self = Self(1 << 14);

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl BitOr for Buttons {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOrAssign for Buttons {
    fn bitor_assign(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

/// Position of every control. Axes are as in USB: right and down are positive.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GamepadState {
    pub buttons: Buttons,
    pub left_x: i16,
    pub left_y: i16,
    pub right_x: i16,
    pub right_y: i16,
    /// 0 to [`TRIGGER_MAX`].
    pub left_trigger: u16,
    pub right_trigger: u16,
}

impl GamepadState {
    /// Everything that is either pressed or not, as bits. Pulling a trigger
    /// half way counts, so that a short pull is not lost either.
    fn pressed(&self) -> u32 {
        u32::from(self.buttons.0)
            | u32::from(self.left_trigger > TRIGGER_PRESSED) << 16
            | u32::from(self.right_trigger > TRIGGER_PRESSED) << 17
    }
}

/// A moment at which something was pressed or released.
#[derive(Debug, Clone, Copy)]
struct Step {
    state: GamepadState,
    at: Instant,
}

/// Decides what to report.
///
/// Sticks are always reported where they are now. Presses and releases that
/// the host has not seen are kept in order, and as many as possible go into one
/// report: only a control that changed twice needs a second one. So a press
/// between two polls is never lost, and there is no backlog of old positions.
#[derive(Debug, Default)]
pub(super) struct Input {
    current: GamepadState,
    /// What the host knows to be pressed.
    reported: u32,
    /// Changes since then. The last one has the same presses as `current`.
    steps: VecDeque<Step>,
    changed: bool,
}

impl Input {
    /// Forget the past, and report the present once.
    pub fn restart(&mut self) {
        self.steps.clear();
        self.reported = self.current.pressed();
        self.changed = true;
    }

    /// Report the present again even if nothing happens.
    pub fn repeat(&mut self) {
        self.changed = true;
    }

    pub fn current(&self) -> GamepadState {
        self.current
    }

    pub fn set(&mut self, state: GamepadState, now: Instant) {
        if state == self.current {
            return;
        }
        if state.pressed() != self.current.pressed() {
            if self.steps.len() == MAX_STEPS {
                self.steps.pop_front();
            }
            self.steps.push_back(Step { state, at: now });
        } else if let Some(last) = self.steps.back_mut() {
            // How far the triggers were pulled, in case they are released
            // before this is reported.
            last.state.left_trigger = last.state.left_trigger.max(state.left_trigger);
            last.state.right_trigger = last.state.right_trigger.max(state.right_trigger);
        }
        self.current = state;
        self.changed = true;
    }

    /// The next report, unless the host is up to date.
    pub fn next(&mut self, now: Instant) -> Option<GamepadState> {
        while self.steps.len() > 1 && now.duration_since(self.steps[0].at) > MAX_AGE {
            self.steps.pop_front();
        }
        let mut toggled = 0;
        let mut shown = None;
        while let Some(step) = self.steps.front() {
            let change = self.reported ^ step.state.pressed();
            if change & toggled != 0 {
                break;
            }
            toggled |= change;
            self.reported = step.state.pressed();
            shown = self.steps.pop_front();
        }
        if !std::mem::take(&mut self.changed) && shown.is_none() {
            return None;
        }
        let mut report = self.current;
        if let Some(step) = shown.filter(|_| !self.steps.is_empty()) {
            report.buttons = step.state.buttons;
            let differs = self.reported ^ self.current.pressed();
            if differs & 1 << 16 != 0 {
                report.left_trigger = step.state.left_trigger;
            }
            if differs & 1 << 17 != 0 {
                report.right_trigger = step.state.right_trigger;
            }
        }
        Some(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pressed(buttons: Buttons) -> GamepadState {
        GamepadState { buttons, ..GamepadState::default() }
    }

    fn all(input: &mut Input) -> Vec<GamepadState> {
        std::iter::from_fn(|| input.next(Instant::now())).collect()
    }

    fn feed(states: &[GamepadState]) -> Input {
        let mut input = Input::default();
        states.iter().for_each(|s| input.set(*s, Instant::now()));
        input
    }

    #[test]
    fn nothing_is_reported_without_a_change() {
        let mut input = feed(&[pressed(Buttons::A), pressed(Buttons::A)]);
        assert_eq!(all(&mut input), [pressed(Buttons::A)]);
        input.set(pressed(Buttons::A), Instant::now());
        assert_eq!(input.next(Instant::now()), None);
        input.repeat();
        assert_eq!(all(&mut input), [pressed(Buttons::A)]);
    }

    #[test]
    fn a_press_between_two_polls_is_reported() {
        let idle = GamepadState::default();
        let mut input = feed(&[pressed(Buttons::A), idle]);
        assert_eq!(all(&mut input), [pressed(Buttons::A), idle]);
        let mut twice = feed(&[pressed(Buttons::A), idle, pressed(Buttons::A), idle]);
        assert_eq!(all(&mut twice), [pressed(Buttons::A), idle, pressed(Buttons::A), idle]);
    }

    #[test]
    fn a_short_release_is_reported() {
        let mut input = feed(&[pressed(Buttons::A)]);
        all(&mut input);
        input.set(GamepadState::default(), Instant::now());
        input.set(pressed(Buttons::A), Instant::now());
        assert_eq!(all(&mut input), [GamepadState::default(), pressed(Buttons::A)]);
    }

    #[test]
    fn different_buttons_share_a_report_and_keep_their_order() {
        let (a, b) = (Buttons::A, Buttons::B);
        assert_eq!(all(&mut feed(&[pressed(a), pressed(a | b)])), [pressed(a | b)]);
        let mut input = feed(&[pressed(a), pressed(b)]);
        assert_eq!(all(&mut input), [pressed(a), pressed(b)]);
    }

    #[test]
    fn sticks_skip_to_the_newest_position() {
        let at = |left_x| GamepadState { left_x, ..GamepadState::default() };
        assert_eq!(all(&mut feed(&[at(1), at(2), at(3)])), [at(3)]);

        let press = GamepadState { buttons: Buttons::A, ..at(1) };
        assert_eq!(
            all(&mut feed(&[press, at(2), at(9)])),
            [GamepadState { buttons: Buttons::A, ..at(9) }, at(9)]
        );
    }

    #[test]
    fn a_short_pull_of_a_trigger_is_reported_with_its_peak() {
        let pull = |left_trigger| GamepadState { left_trigger, ..GamepadState::default() };
        let mut input = feed(&[pull(300), pull(700), pull(1000), pull(800), pull(20), pull(0)]);
        assert_eq!(all(&mut input), [pull(1000), pull(0)]);
    }

    #[test]
    fn stale_presses_are_dropped_and_the_backlog_is_limited() {
        let mut input = feed(&[pressed(Buttons::A), GamepadState::default()]);
        let later = Instant::now() + MAX_AGE * 2;
        assert_eq!(input.next(later), Some(GamepadState::default()));
        assert_eq!(input.next(later), None);

        let mut input = Input::default();
        for i in 0..1001 {
            input.set(pressed(Buttons(i % 2)), Instant::now());
        }
        input.set(pressed(Buttons::B), Instant::now());
        let reports = all(&mut input);
        assert!(reports.len() <= MAX_STEPS);
        assert_eq!(reports.last(), Some(&pressed(Buttons::B)));
    }
}
