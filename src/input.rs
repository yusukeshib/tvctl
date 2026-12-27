//! Input control: the site in the player window gets no mouse or keyboard
//! input; `input.js` takes it and reports the actions below, which the server
//! runs like the commands of the CLI. `tvctl unlock` lets input through for a
//! while, for pages that only the user can get past.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::protocol::{PlayerAction, Switch, WindowOpts};

/// Isolated world of the script, and the function it reports through.
pub const WORLD: &str = "tvctl";
pub const BINDING: &str = "__tvctlInputSend";

/// How long `tvctl unlock` lasts.
pub const UNLOCK: Duration = Duration::from_secs(5 * 60);

const SEEK_SECS: f64 = 10.0;
const VOLUME_STEP: f64 = 5.0;

/// The page script, letting input through until `until` (Unix milliseconds).
pub fn page_script(until: u64) -> String {
    include_str!("input.js").replace("__TVCTL_UNLOCKED_UNTIL__", &until.to_string())
}

/// Changes `until` in a page that has the script.
pub fn unlock_script(until: u64) -> String {
    format!("globalThis.__tvctlInput && globalThis.__tvctlInput.unlock({until})")
}

/// Unix milliseconds `after` from now.
pub fn deadline(after: Duration) -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    (now + after).as_millis() as u64
}

#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    Player(PlayerAction),
    /// Change the volume by this many percent.
    Volume(f64),
    Window(WindowOpts),
}

/// The meaning of an input reported by the page.
pub fn parse(name: &str) -> Option<Input> {
    let seek = |seconds| {
        Input::Player(PlayerAction::Seek {
            seconds,
            relative: true,
        })
    };
    Some(match name {
        "toggle" => Input::Player(PlayerAction::Toggle),
        "back" => seek(-SEEK_SECS),
        "forward" => seek(SEEK_SECS),
        "volume_up" => Input::Volume(VOLUME_STEP),
        "volume_down" => Input::Volume(-VOLUME_STEP),
        "fullscreen" => Input::Window(WindowOpts {
            fullscreen: Some(Switch::Toggle),
            ..Default::default()
        }),
        _ => return None,
    })
}

/// Volume `current` changed by `step`, within 0 to 100.
pub fn volume(current: f64, step: f64) -> u8 {
    (current + step).round().clamp(0.0, 100.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reported_input_has_a_meaning() {
        let js = include_str!("input.js");
        let keys = js.split("const KEYS = {").nth(1).unwrap();
        let keys = keys.split('}').next().unwrap();
        let names: Vec<&str> = keys.split('"').skip(1).step_by(2).collect();
        assert_eq!(names.len(), 6);
        for name in names {
            assert!(parse(name).is_some(), "{name}");
        }
        assert_eq!(parse("quit"), None);
    }

    #[test]
    fn script_has_the_deadline() {
        assert!(page_script(12).contains("unlockedUntil = 12;"));
    }

    #[test]
    fn volume_stays_in_range() {
        assert_eq!(volume(50.0, 5.0), 55);
        assert_eq!(volume(98.0, 5.0), 100);
        assert_eq!(volume(3.0, -5.0), 0);
    }
}
