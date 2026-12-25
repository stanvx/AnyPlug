//! Scripted input, for tests and for trying the gamepad without a phone.
//!
//! Every line sets all controls at once; what it does not name is released or
//! centered. `|` separates states that follow each other without any pause, and
//! `wait MILLISECONDS` pauses.
//!
//! ```text
//! a lx=-32768 rt=1023
//! wait 500
//! up left | b |
//! ```

use std::io::BufRead;
use std::time::Duration;

use super::{Buttons, Gamepad, GamepadState};

const NAMES: [(&str, Buttons); 15] = [
    ("a", Buttons::A),
    ("b", Buttons::B),
    ("x", Buttons::X),
    ("y", Buttons::Y),
    ("lb", Buttons::LEFT_SHOULDER),
    ("rb", Buttons::RIGHT_SHOULDER),
    ("select", Buttons::SELECT),
    ("start", Buttons::START),
    ("home", Buttons::HOME),
    ("ls", Buttons::LEFT_STICK),
    ("rs", Buttons::RIGHT_STICK),
    ("up", Buttons::UP),
    ("down", Buttons::DOWN),
    ("left", Buttons::LEFT),
    ("right", Buttons::RIGHT),
];

fn parse_state(text: &str) -> Result<GamepadState, String> {
    let mut state = GamepadState::default();
    for word in text.split_whitespace() {
        let unknown = || format!("cannot read \"{word}\"");
        if let Some((_, button)) = NAMES.iter().find(|(name, _)| *name == word) {
            state.buttons |= *button;
            continue;
        }
        let (axis, value) = word.split_once('=').ok_or_else(unknown)?;
        let stick = || value.parse::<i16>().map_err(|_| unknown());
        let trigger = || value.parse::<u16>().map_err(|_| unknown());
        match axis {
            "lx" => state.left_x = stick()?,
            "ly" => state.left_y = stick()?,
            "rx" => state.right_x = stick()?,
            "ry" => state.right_y = stick()?,
            "lt" => state.left_trigger = trigger()?,
            "rt" => state.right_trigger = trigger()?,
            _ => return Err(unknown()),
        }
    }
    Ok(state)
}

/// Play a script until it ends. A pipe can be used to control it live.
pub fn run_script(gamepad: &Gamepad, script: impl BufRead) -> Result<(), String> {
    for line in script.lines() {
        let line = line.map_err(|e| e.to_string())?;
        if let Some(pause) = line.trim().strip_prefix("wait ") {
            let pause = pause.trim().parse().map_err(|_| format!("bad pause: {line}"))?;
            std::thread::sleep(Duration::from_millis(pause));
            continue;
        }
        let states: Vec<_> = line.split('|').map(parse_state).collect::<Result<_, _>>()?;
        states.into_iter().for_each(|state| gamepad.set_state(state));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_are_parsed() {
        let state = parse_state(" a up lx=-5 rt=1023 ").unwrap();
        assert_eq!(state.buttons, Buttons::A | Buttons::UP);
        assert_eq!((state.left_x, state.right_trigger), (-5, 1023));
        assert_eq!(parse_state("").unwrap(), GamepadState::default());
        assert!(parse_state("lx=40000").is_err() && parse_state("jump").is_err());
    }
}
