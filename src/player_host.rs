//! What receivers (`cast`, `airplay`) share: the tvctl player they need from
//! the server, and their default name.

use serde_json::Value;

use crate::protocol::PlayerAction;

/// Why the server could not do what a receiver asked.
#[derive(Debug, Clone, PartialEq)]
pub enum HostError {
    /// The player no longer shows what the receiver opened (closed, or
    /// something else was opened in it).
    Gone,
    Failed(String),
}

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HostError::Gone => write!(f, "the player no longer shows what the receiver opened"),
            HostError::Failed(e) => write!(f, "{e}"),
        }
    }
}

/// The tvctl player as a receiver sees it. `open` shows a URL in the player
/// and returns a token for what it shows; `player` and `close` act only while
/// the player still shows that. With `expect`, `open` only replaces content
/// `expect` (else `Gone`); without, it takes the player over whatever it
/// shows. With `fullscreen`, the window goes fullscreen; otherwise it stays as
/// it is.
pub trait Host: Sync {
    fn open(
        &self,
        url: &str,
        start: f64,
        expect: Option<u64>,
        fullscreen: bool,
    ) -> Result<(u64, Value), HostError>;
    fn player(&self, token: u64, action: PlayerAction) -> Result<Value, HostError>;
    fn close(&self, token: u64) -> Result<(), HostError>;
}

/// The computer's name (System Settings > General > Sharing), if known.
fn computer_name() -> Option<String> {
    let out = std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()?;
    let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !name.is_empty()).then_some(name)
}

fn name_for(computer: Option<&str>) -> String {
    match computer {
        Some(c) => format!("tvctl ({c})"),
        None => "tvctl".to_string(),
    }
}

/// Default name of a receiver on phones (Cast menu, Screen Mirroring):
/// `tvctl (<computer name>)`, so several Macs can be told apart.
pub fn default_name() -> String {
    name_for(computer_name().as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_names() {
        assert_eq!(name_for(Some("Studio")), "tvctl (Studio)");
        assert_eq!(name_for(None), "tvctl");
        assert!(default_name().starts_with("tvctl"));
    }
}
