//! `tvctl airplay`: an AirPlay receiver. iPhones, iPads and Macs on the same
//! network list this Mac in Screen Mirroring; the mirrored screen (or AirPlay
//! audio) plays in the tvctl player. Discovery, pairing, FairPlay and the
//! streams come from UxPlay's receiver library (vendor/uxplay); audio is
//! decoded with AudioToolbox and video in the player page with WebCodecs.

mod audio;
mod ffi;
mod receiver;
mod stream;

use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::auth;
use crate::player_host::{Host, default_name};

/// Whether `TVCTL_AIRPLAY_TRACE` asks for a log of the receiver's work.
fn tracing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TVCTL_AIRPLAY_TRACE").is_some())
}

/// Logs a line when tracing.
fn trace(line: std::fmt::Arguments) {
    if tracing() {
        log!("airplay: {line}");
    }
}

/// Saved settings (`airplay.json` in the data dir). An empty name means the
/// default.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Config {
    pub enabled: bool,
    /// Name shown in Screen Mirroring.
    pub name: String,
}

fn config_path(dir: &Path) -> PathBuf {
    dir.join("airplay.json")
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

/// The name for `airplay on` without `--name`: the saved one, else the default.
pub fn name_or_saved(name: Option<String>) -> String {
    name.unwrap_or_else(|| effective_name(&load()))
}

fn effective_name(config: &Config) -> String {
    if config.name.trim().is_empty() {
        default_name()
    } else {
        config.name.clone()
    }
}

/// Status when no server is running.
pub fn offline_status(config: &Config) -> Value {
    json!({
        "enabled": config.enabled,
        "name": config.name,
        "server_running": false,
        "running": false,
        "clients": [],
        "mirroring": false,
        "in_player": false,
        "video": null,
    })
}

/// A device connected to the receiver.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Client {
    pub name: String,
    pub model: String,
}

/// Live state for `airplay status`.
#[derive(Debug, Default, Clone)]
pub struct Status {
    pub running: bool,
    pub clients: Vec<Client>,
    pub mirroring: bool,
    /// Token (see `Host`) of the AirPlay page in the player.
    pub player: Option<u64>,
    /// Size of the mirrored screen.
    pub video: Option<(u32, u32)>,
    /// AirPlay (RTSP) port.
    pub port: Option<u16>,
    pub error: Option<String>,
}

struct Inner {
    config: Config,
    changed: bool,
    status: Status,
}

/// AirPlay state shared by the server's request handlers and the receiver thread.
pub struct Airplay {
    inner: Mutex<Inner>,
    wake: Condvar,
}

impl Airplay {
    pub fn new(config: Config) -> Airplay {
        Airplay {
            inner: Mutex::new(Inner {
                config,
                changed: true,
                status: Status::default(),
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
            "clients": s.clients,
            "mirroring": s.mirroring,
            "in_player": s.player.is_some(),
            "video": s.video.map(|(w, h)| json!({ "width": w, "height": h })),
            "port": s.port,
        });
        if let Some(e) = &s.error {
            v["error"] = json!(e);
        }
        v
    }

    fn update(&self, f: impl FnOnce(&mut Status)) {
        f(&mut self.inner.lock().unwrap().status);
    }
}

/// The receiver thread (runs for the server's lifetime): runs the receiver
/// while AirPlay is enabled.
pub fn run(airplay: &Airplay, host: &dyn Host) {
    let dir = auth::data_dir();
    loop {
        let config = {
            let mut inner = airplay.inner.lock().unwrap();
            while !inner.config.enabled {
                inner.changed = false;
                inner.status = Status::default();
                inner = airplay.wake.wait(inner).unwrap();
            }
            inner.changed = false;
            let mut c = inner.config.clone();
            c.name = effective_name(&c);
            inner.config.name = c.name.clone();
            c
        };
        let stop = || airplay.inner.lock().unwrap().changed;
        let result = receiver::run(&config, &dir, airplay, host, &stop);
        airplay.update(|s| *s = Status::default());
        if let Err(e) = result {
            let msg = format!("{e:#}");
            log!("airplay: {msg}");
            airplay.update(|s| s.error = Some(msg));
            // Retry later, or as soon as the settings change.
            let inner = airplay.inner.lock().unwrap();
            if !inner.changed {
                let _ = airplay.wake.wait_timeout(inner, Duration::from_secs(30));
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
    fn empty_names_get_the_default() {
        let c = Config {
            enabled: true,
            name: " ".into(),
        };
        assert!(effective_name(&c).starts_with("tvctl"));
        let c = Config {
            name: "Den".into(),
            ..c
        };
        assert_eq!(effective_name(&c), "Den");
    }
}
