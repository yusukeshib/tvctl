//! Input control: the site in the player window gets no mouse or keyboard
//! input; `input.js`, the control bar (`ui/bar.js`) and the home (`ui/home.js`) take it and send the
//! requests below, which the server runs like the commands of the CLI. `tvctl unlock` lets input through for a
//! while, for pages that only the user can get past.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::protocol::Request as Command;

/// Isolated world of the script, and the function it reports through.
pub const WORLD: &str = "tvctl";
pub const BINDING: &str = "__tvctlInputSend";

/// How long `tvctl unlock` lasts.
pub const UNLOCK: Duration = Duration::from_secs(5 * 60);

/// The page script, letting input through until `until` (Unix milliseconds).
pub fn page_script(until: u64) -> String {
    let parts = include_str!("ui/parts.js")
        .replace("__TVCTL_ICONS__", include_str!("ui/icons.json").trim())
        .replace(
            "__TVCTL_CSS__",
            &Value::from(include_str!("ui/ui.css")).to_string(),
        );
    let bar = include_str!("ui/bar.js");
    let home = include_str!("ui/home.js");
    let input = include_str!("input.js").replace("__TVCTL_UNLOCKED_UNTIL__", &until.to_string());
    let flash = include_str!("ui/flash.js");
    format!("{parts}\n{flash}\n{bar}\n{home}\n{input}")
}

/// The empty page of the home, which `ui/home.js` draws.
pub fn home_url() -> String {
    use base64::Engine;
    let html = "<!doctype html><meta charset=utf-8><title>tvctl</title>\
                <style>html{background:#000}</style>";
    format!(
        "data:text/html;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(html)
    )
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

/// The command a page asks for: one of the CLI's own, of those the controls on
/// screen use.
pub fn parse(payload: &str) -> Result<Command, String> {
    match serde_json::from_str(payload) {
        Ok(
            c @ (Command::Player { .. }
            | Command::Window { .. }
            | Command::Home { .. }
            | Command::Search { .. }
            | Command::Open { .. }
            | Command::Stop),
        ) => Ok(c),
        Ok(_) => Err("not a command of the window".to_string()),
        Err(e) => Err(format!("bad request: {e}")),
    }
}

/// What a player command shows on screen once it took effect: the command itself.
/// None for those that only read.
pub fn feedback(command: &Command) -> Option<Value> {
    let Command::Player { action } = command else {
        return None;
    };
    let action = serde_json::to_value(action).expect("serializable");
    (action["action"] != "status" && action["lang"] != "list").then_some(action)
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

/// Hands the page the state to draw.
pub fn state_script(state: &Value) -> String {
    format!("globalThis.__tvctlInput && globalThis.__tvctlInput.state({state})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_commands_of_the_window() {
        assert!(parse(r#"{"cmd":"stop"}"#).is_ok());
        for refused in [
            r#"{"cmd":"shutdown"}"#,
            r#"{"cmd":"eval","script":"1"}"#,
            "{}",
        ] {
            assert!(parse(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn feedback_only_for_what_changes_something() {
        let of = |payload: &str| feedback(&serde_json::from_str(payload).unwrap());
        assert!(of(r#"{"cmd":"player","action":{"action":"pause"}}"#).is_some());
        for quiet in [
            r#"{"cmd":"player","action":{"action":"status"}}"#,
            r#"{"cmd":"player","action":{"action":"audio","lang":"list"}}"#,
            r#"{"cmd":"stop"}"#,
        ] {
            assert!(of(quiet).is_none(), "{quiet}");
        }
    }

    #[test]
    fn script_is_complete() {
        let script = page_script(0);
        assert!(!script.contains("__TVCTL_"), "a placeholder is left");
        // Every icon the bar uses is there.
        let icons: Value = serde_json::from_str(include_str!("ui/icons.json")).unwrap();
        let ui = concat!(include_str!("ui/bar.js"), include_str!("ui/home.js"));
        for part in ui.split("button(\"").skip(1) {
            let name = part.split('"').next().unwrap();
            assert!(icons[name].is_array(), "{name}");
        }
    }

    #[test]
    fn script_has_the_deadline() {
        assert!(page_script(12).contains("unlockedUntil = 12;"));
    }
}
