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
    Window(WindowOpts),
}

/// The meaning of an input reported by the page.
pub fn parse(name: &str) -> Option<Input> {
    Some(match name {
        "toggle" => Input::Player(PlayerAction::Toggle),
        "fullscreen" => Input::Window(WindowOpts {
            fullscreen: Some(Switch::Toggle),
            ..Default::default()
        }),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reported_input_has_a_meaning() {
        let js = include_str!("input.js");
        let names: Vec<&str> = js
            .split("send(\"")
            .skip(1)
            .map(|s| s.split('"').next().unwrap())
            .collect();
        assert_eq!(names, ["fullscreen", "toggle"]);
        for name in names {
            assert!(parse(name).is_some(), "{name}");
        }
        assert_eq!(parse("quit"), None);
    }

    #[test]
    fn script_has_the_deadline() {
        assert!(page_script(12).contains("unlockedUntil = 12;"));
    }
}
