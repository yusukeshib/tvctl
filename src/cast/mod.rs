//! `tvctl cast`: a YouTube cast receiver. Phones and computers on the same
//! network see this Mac in the YouTube app's Cast menu (DIAL); what they cast is
//! played in the tvctl player and controlled from the app (YouTube Lounge API).

mod dial;
mod lounge;
mod receiver;

use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, mpsc};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::auth;
use crate::protocol::PlayerAction;

/// Whether `TVCTL_CAST_TRACE` asks for a log of the cast traffic.
fn tracing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TVCTL_CAST_TRACE").is_some())
}

/// Logs a line of cast traffic, with the time, when tracing.
fn trace(line: std::fmt::Arguments) {
    if tracing() {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        eprintln!("cast: [{}.{:03}] {line}", t.as_secs(), t.subsec_millis());
    }
}

/// Name used before names included the computer's name.
const OLD_DEFAULT_NAME: &str = "tvctl";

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
        None => OLD_DEFAULT_NAME.to_string(),
    }
}

/// Default name in the Cast menu: `tvctl (<computer name>)`, so several Macs
/// can be told apart.
pub fn default_name() -> String {
    name_for(computer_name().as_deref())
}

/// The name the receiver uses for `config` (old or missing names get the default).
fn effective_name(config: &Config) -> String {
    if config.name.is_empty() || config.name == OLD_DEFAULT_NAME {
        default_name()
    } else {
        config.name.clone()
    }
}

/// The name for `cast on` without `--name`: the saved one if it was chosen,
/// else the default.
pub fn name_or_saved(name: Option<String>) -> String {
    if let Some(n) = name {
        return n;
    }
    let saved = load().name;
    if saved.is_empty() || saved == OLD_DEFAULT_NAME {
        default_name()
    } else {
        saved
    }
}

/// Saved settings (`cast.json` in the data dir). An empty name means the default.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Config {
    pub enabled: bool,
    /// Name shown in the YouTube app's Cast menu.
    pub name: String,
}

fn config_path(dir: &Path) -> PathBuf {
    dir.join("cast.json")
}

fn load_from(dir: &Path) -> Config {
    std::fs::read_to_string(config_path(dir))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_in(dir: &Path, config: &Config) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = config_path(dir);
    std::fs::write(&path, serde_json::to_string_pretty(config)?)
        .with_context(|| format!("writing {}", path.display()))
}

pub fn load() -> Config {
    load_from(&auth::data_dir())
}

pub fn save(config: &Config) -> Result<()> {
    save_in(&auth::data_dir(), config)
}

/// Ids that identify this receiver to YouTube (`cast-state.json`, written by the
/// server). Keeping them lets phones find the same "TV" again.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Identity {
    uuid: String,
    device_id: String,
    screen_id: String,
    /// Secret of `screen_id`. Empty in state written before YouTube required
    /// it; such a screen id is replaced.
    screen_id_secret: String,
}

fn identity_path(dir: &Path) -> PathBuf {
    dir.join("cast-state.json")
}

fn load_identity(dir: &Path) -> Identity {
    let mut id: Identity = std::fs::read_to_string(identity_path(dir))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if id.uuid.is_empty() {
        id.uuid = lounge::random_uuid();
    }
    if id.device_id.is_empty() {
        id.device_id = lounge::random_uuid();
    }
    id
}

fn save_identity(dir: &Path, id: &Identity) {
    let _ = std::fs::create_dir_all(dir);
    if let Err(e) = std::fs::write(
        identity_path(dir),
        serde_json::to_string_pretty(id).unwrap_or_default(),
    ) {
        eprintln!("cast: saving {}: {e}", identity_path(dir).display());
    }
}

/// Status when no server is running.
pub fn offline_status(config: &Config) -> Value {
    json!({
        "enabled": config.enabled,
        "name": config.name,
        "server_running": false,
        "running": false,
        "senders": [],
        "in_player": false,
        "video_id": null,
    })
}

/// Why the server could not do what the receiver asked.
#[derive(Debug, Clone, PartialEq)]
pub enum HostError {
    /// The player no longer shows the cast video (closed, or something else was
    /// opened in it).
    Gone,
    Failed(String),
}

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HostError::Gone => write!(f, "the player no longer shows the cast video"),
            HostError::Failed(e) => write!(f, "{e}"),
        }
    }
}

/// What the receiver needs from the server: the tvctl player. `open` shows a
/// URL in the player and returns a token for what it shows; `player` and
/// `close` act only while the player still shows that. With `expect`, `open`
/// only replaces content `expect` (else `Gone`); without, it takes the player
/// over whatever it shows. With `fullscreen`, the window goes fullscreen;
/// otherwise it stays as it is.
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

/// Live state for `cast status`.
#[derive(Debug, Default, Clone)]
pub struct Status {
    pub running: bool,
    pub senders: Vec<String>,
    /// Token (see `Host`) of the cast video in the player.
    pub player: Option<u64>,
    pub video_id: Option<String>,
    /// HTTP port of the DIAL server.
    pub dial_port: Option<u16>,
    pub error: Option<String>,
    /// Why phones cannot find the running receiver right now, if they cannot.
    pub discovery_error: Option<String>,
}

struct Inner {
    config: Config,
    changed: bool,
    status: Status,
    lounge: Option<std::sync::Arc<lounge::Lounge>>,
    /// Commands to the running receiver.
    commands: Option<mpsc::Sender<receiver::Event>>,
}

/// Cast state shared by the server's request handlers and the receiver thread.
pub struct Cast {
    inner: Mutex<Inner>,
    wake: Condvar,
}

impl Cast {
    pub fn new(config: Config) -> Cast {
        Cast {
            inner: Mutex::new(Inner {
                config,
                changed: true,
                status: Status::default(),
                lounge: None,
                commands: None,
            }),
            wake: Condvar::new(),
        }
    }

    pub fn set_config(&self, config: Config) -> Value {
        let mut inner = self.inner.lock().unwrap();
        if inner.config != config {
            inner.config = config;
            inner.changed = true;
            self.wake.notify_all();
        }
        drop(inner);
        // Give the receiver a moment to start, so the status shows the result.
        for _ in 0..40 {
            let inner = self.inner.lock().unwrap();
            if !inner.changed
                && (!inner.config.enabled || inner.status.running || inner.status.error.is_some())
            {
                break;
            }
            drop(inner);
            std::thread::sleep(Duration::from_millis(250));
        }
        self.status()
    }

    pub fn status(&self) -> Value {
        let inner = self.inner.lock().unwrap();
        let s = &inner.status;
        let mut v = json!({
            "enabled": inner.config.enabled,
            "name": inner.config.name,
            "server_running": true,
            "running": s.running,
            "senders": s.senders,
            "in_player": s.player.is_some(),
            "video_id": s.video_id,
            "dial_port": s.dial_port,
        });
        if let Some(e) = &s.error {
            v["error"] = json!(e);
        }
        if let Some(e) = &s.discovery_error {
            v["discovery_error"] = json!(e);
        }
        v
    }

    /// A code for the YouTube app's "Link with TV code".
    pub fn tv_code(&self) -> Result<Value, String> {
        let lounge = self
            .inner
            .lock()
            .unwrap()
            .lounge
            .clone()
            .ok_or("the cast receiver is not running (`tvctl cast on`)")?;
        let code = lounge.pairing_code().map_err(|e| format!("{e:#}"))?;
        Ok(json!({ "code": code }))
    }

    /// Whether the player shows the cast video with token `token`.
    pub fn owns(&self, token: u64) -> bool {
        self.inner.lock().unwrap().status.player == Some(token)
    }

    /// Plays the cast queue's next (`1`) or previous (`-1`) video, as the app's
    /// buttons do. None if the receiver is not running.
    pub fn step(&self, step: isize) -> Option<Result<Value, String>> {
        let commands = self.inner.lock().unwrap().commands.clone()?;
        let (tx, rx) = mpsc::channel();
        commands.send(receiver::Event::Step(step, tx)).ok()?;
        Some(
            rx.recv_timeout(Duration::from_secs(90))
                .unwrap_or_else(|_| Err("the cast receiver did not answer".into())),
        )
    }

    fn update(&self, f: impl FnOnce(&mut Status)) {
        f(&mut self.inner.lock().unwrap().status);
    }
}

/// The receiver thread (runs for the server's lifetime): runs the receiver
/// while casting is enabled.
pub fn run(cast: &Cast, host: &dyn Host) {
    let dir = auth::data_dir();
    loop {
        let config = {
            let mut inner = cast.inner.lock().unwrap();
            while !inner.config.enabled {
                inner.changed = false;
                inner.status = Status::default();
                inner.lounge = None;
                inner.commands = None;
                inner = cast.wake.wait(inner).unwrap();
            }
            inner.changed = false;
            let mut c = inner.config.clone();
            c.name = effective_name(&c);
            inner.config.name = c.name.clone();
            c
        };
        let stop = || cast.inner.lock().unwrap().changed;
        if let Err(e) = receiver::run(&config, &dir, cast, host, &stop) {
            let msg = format!("{e:#}");
            eprintln!("cast: {msg}");
            cast.update(|s| {
                *s = Status {
                    error: Some(msg),
                    ..Status::default()
                }
            });
            {
                let mut inner = cast.inner.lock().unwrap();
                inner.lounge = None;
                inner.commands = None;
            }
            // Retry later, or as soon as the settings change.
            let inner = cast.inner.lock().unwrap();
            if !inner.changed {
                let _ = cast.wake.wait_timeout(inner, Duration::from_secs(30));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trip_and_default() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_from(dir.path()), Config::default());
        let c = Config {
            enabled: true,
            name: "Living room".into(),
        };
        save_in(dir.path(), &c).unwrap();
        assert_eq!(load_from(dir.path()), c);
    }

    #[test]
    fn default_names() {
        assert_eq!(name_for(Some("Studio")), "tvctl (Studio)");
        assert_eq!(name_for(None), "tvctl");
        assert!(default_name().starts_with("tvctl"));
    }

    #[test]
    fn identity_is_created_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let a = load_identity(dir.path());
        assert!(!a.uuid.is_empty() && !a.device_id.is_empty() && a.screen_id.is_empty());
        save_identity(
            dir.path(),
            &Identity {
                screen_id: "s".into(),
                ..a.clone()
            },
        );
        let b = load_identity(dir.path());
        assert_eq!(
            (b.uuid, b.device_id, b.screen_id),
            (a.uuid, a.device_id, "s".into())
        );
    }

    #[test]
    fn identity_without_a_secret_keeps_its_ids() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            identity_path(dir.path()),
            r#"{"uuid":"u","device_id":"d","screen_id":"s"}"#,
        )
        .unwrap();
        let id = load_identity(dir.path());
        assert_eq!(
            (
                id.uuid.as_str(),
                id.device_id.as_str(),
                id.screen_id.as_str()
            ),
            ("u", "d", "s")
        );
        assert!(id.screen_id_secret.is_empty());
    }
}
