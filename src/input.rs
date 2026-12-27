//! Input control: the site in the player window gets no mouse or keyboard
//! input; `input.js` and the control bar (`ui/bar.js`) take it and send the
//! requests below, which the server runs like the commands of the CLI. `tvctl unlock` lets input through for a
//! while, for pages that only the user can get past.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::Value;

use crate::protocol::PlayerAction;

/// Isolated world of the script, and the function it reports through.
pub const WORLD: &str = "tvctl";
pub const BINDING: &str = "__tvctlInputSend";

/// How long `tvctl unlock` lasts.
pub const UNLOCK: Duration = Duration::from_secs(5 * 60);

/// The page script, letting input through until `until` (Unix milliseconds).
pub fn page_script(until: u64) -> String {
    let bar = include_str!("ui/bar.js")
        .replace("__TVCTL_ICONS__", include_str!("ui/icons.json").trim())
        .replace(
            "__TVCTL_CSS__",
            &Value::from(include_str!("ui/bar.css")).to_string(),
        );
    let input = include_str!("input.js").replace("__TVCTL_UNLOCKED_UNTIL__", &until.to_string());
    format!("{bar}\n{input}")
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

/// What the page asks for.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Input {
    Status,
    Player { action: PlayerAction },
    Fullscreen,
    Stop,
}

/// A request with the JavaScript context that gets the answer.
pub struct Request {
    pub payload: String,
    pub context: Value,
}

/// Hands the page the answer to its request.
pub fn answer_script(answer: &Value) -> String {
    format!("globalThis.__tvctlInput && globalThis.__tvctlInput.answer({answer})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_of_the_page() {
        let parse = |s: &str| serde_json::from_str::<Input>(s).ok();
        assert_eq!(parse(r#"{"do":"stop"}"#), Some(Input::Stop));
        assert_eq!(
            parse(r#"{"do":"player","action":{"action":"volume","level":null,"muted":true}}"#),
            Some(Input::Player {
                action: PlayerAction::Volume {
                    level: None,
                    muted: Some(true)
                }
            })
        );
        assert_eq!(parse(r#"{"do":"shutdown"}"#), None);
    }

    #[test]
    fn script_is_complete() {
        let script = page_script(0);
        assert!(!script.contains("__TVCTL_"), "a placeholder is left");
        // Every icon the bar uses is there.
        let icons: Value = serde_json::from_str(include_str!("ui/icons.json")).unwrap();
        for part in include_str!("ui/bar.js").split("button(\"").skip(1) {
            let name = part.split('"').next().unwrap();
            assert!(icons[name].is_array(), "{name}");
        }
    }

    #[test]
    fn script_has_the_deadline() {
        assert!(page_script(12).contains("unlockedUntil = 12;"));
    }
}
