//! Client/server wire protocol: one JSON request line, one JSON response line.

use serde::{Deserialize, Serialize};

use crate::layout::Layout;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Ping,
    Shutdown,
    /// Show `url` in the player window (opened if there is none), replacing what
    /// it showed.
    Open {
        url: String,
        start: Option<f64>,
        subtitles: Option<String>,
    },
    Player {
        action: PlayerAction,
    },
    Window {
        opts: WindowOpts,
    },
    /// Show the home over what plays, or take it away.
    Home {
        on: bool,
    },
    Stop,
    /// What was watched and where it was left, newest first.
    Recent,
    /// Words a voice agent heard, for the home to show.
    Heard {
        text: String,
    },
    /// What a voice agent hears and does, shown over whatever is on.
    Activity {
        lines: Vec<ActivityLine>,
    },
    /// Evaluate JavaScript in the player page (plugin development).
    Eval {
        script: String,
    },
    /// Call a DevTools method on the player page (tests).
    Cdp {
        method: String,
        params: serde_json::Value,
    },
    /// Save a PNG of the player window's content to `path` (absolute).
    Screenshot {
        path: String,
    },
    /// Open the service's login page in the Chrome profile; blocks until closed.
    AuthLogin {
        service: String,
        /// One of the service's login sites (`[auth.sites]`); the main one when None.
        #[serde(default)]
        site: Option<String>,
    },
    /// Check login state (all services with a login when `service` is None).
    AuthStatus {
        service: Option<String>,
    },
    /// Apply ducking settings (already saved by the client); returns the status.
    Duck {
        config: crate::duck::Config,
    },
    DuckStatus,
    /// Processes playing audio now.
    DuckApps,
    /// Apply cast settings (already saved by the client); returns the status.
    Cast {
        config: crate::cast::Config,
    },
    CastStatus,
    /// A code for the YouTube app's "Link with TV code".
    CastCode,
    /// Apply AirPlay settings (already saved by the client); returns the status.
    Airplay {
        config: crate::airplay::Config,
    },
    AirplayStatus,
    /// Apply regional proxy settings (already saved by the client); returns the status.
    Proxy {
        config: crate::proxy::Config,
    },
    ProxyStatus,
    /// Search a service in a hidden tab (the player is not touched).
    Search {
        service: String,
        query: String,
        #[serde(default)]
        kind: Option<String>,
        #[serde(default)]
        site: Option<String>,
        /// A service-side order (`tvctl search --sort`); none: relevance.
        #[serde(default)]
        sort: Option<String>,
        limit: usize,
    },
    /// Forget the last search: the home is as before one.
    SearchClear,
}

/// Actions executed by the plugin adapter (forwarded to JavaScript as-is).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PlayerAction {
    Status,
    Play,
    Pause,
    Toggle,
    /// Next item (track, playlist entry).
    Next,
    /// Previous item.
    Previous,
    Seek {
        seconds: f64,
        relative: bool,
    },
    /// `on`, `off`, `list`, or a language code such as `ja`.
    Subtitles {
        lang: String,
    },
    /// Audio track: `list` or a language code such as `ja`.
    Audio {
        lang: String,
    },
    Volume {
        level: Option<u8>,
        muted: Option<bool>,
    },
    Speed {
        rate: f64,
    },
    /// Quality level such as `auto`, `hd720`, `hd1080` (plugin-specific).
    Quality {
        level: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Switch {
    On,
    Off,
    Toggle,
}

impl Switch {
    pub fn resolve(self, current: bool) -> bool {
        match self {
            Switch::On => true,
            Switch::Off => false,
            Switch::Toggle => !current,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowOpts {
    /// Video area size (logical pixels).
    pub size: Option<(f64, f64)>,
    /// Outer window top-left position (logical pixels).
    pub position: Option<(f64, f64)>,
    pub layout: Option<Layout>,
    pub fullscreen: Option<Switch>,
}

impl WindowOpts {
    pub fn changes_geometry(&self) -> bool {
        self.size.is_some() || self.position.is_some() || self.layout.is_some()
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl From<Result<serde_json::Value, String>> for Response {
    fn from(r: Result<serde_json::Value, String>) -> Self {
        match r {
            Ok(v) => Response {
                ok: true,
                result: Some(v),
                error: None,
            },
            Err(e) => Response {
                ok: false,
                result: None,
                error: Some(e),
            },
        }
    }
}

/// One line of `tvctl activity`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActivityLine {
    /// A name in `ui/icons.json`; others show none.
    #[serde(default)]
    pub icon: Option<String>,
    pub text: String,
    #[serde(default)]
    pub state: ActivityState,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActivityState {
    #[default]
    Done,
    /// Going on: the card stays.
    Busy,
    Failed,
    /// Of little interest.
    Faint,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Plugin adapters receive these objects verbatim; their shape is the contract.
    #[test]
    fn player_actions_match_the_plugin_contract() {
        let cases = [
            (PlayerAction::Status, json!({ "action": "status" })),
            (PlayerAction::Play, json!({ "action": "play" })),
            (PlayerAction::Pause, json!({ "action": "pause" })),
            (PlayerAction::Toggle, json!({ "action": "toggle" })),
            (PlayerAction::Next, json!({ "action": "next" })),
            (PlayerAction::Previous, json!({ "action": "previous" })),
            (
                PlayerAction::Seek {
                    seconds: -5.0,
                    relative: true,
                },
                json!({ "action": "seek", "seconds": -5.0, "relative": true }),
            ),
            (
                PlayerAction::Subtitles { lang: "ja".into() },
                json!({ "action": "subtitles", "lang": "ja" }),
            ),
            (
                PlayerAction::Audio {
                    lang: "list".into(),
                },
                json!({ "action": "audio", "lang": "list" }),
            ),
            (
                PlayerAction::Volume {
                    level: Some(5),
                    muted: None,
                },
                json!({ "action": "volume", "level": 5, "muted": null }),
            ),
            (
                PlayerAction::Speed { rate: 2.0 },
                json!({ "action": "speed", "rate": 2.0 }),
            ),
            (
                PlayerAction::Quality {
                    level: "hd720".into(),
                },
                json!({ "action": "quality", "level": "hd720" }),
            ),
        ];
        for (action, expected) in cases {
            let v = serde_json::to_value(&action).unwrap();
            assert_eq!(v, expected);
            let back: PlayerAction = serde_json::from_value(v.clone()).unwrap();
            assert_eq!(serde_json::to_value(back).unwrap(), v);
        }
    }

    #[test]
    fn requests_round_trip() {
        let reqs = [
            Request::Ping,
            Request::Shutdown,
            Request::Stop,
            Request::Player {
                action: PlayerAction::Pause,
            },
            Request::Screenshot {
                path: "/tmp/x.png".into(),
            },
            Request::AuthLogin {
                service: "youtube".into(),
                site: None,
            },
            Request::AuthLogin {
                service: "primevideo".into(),
                site: Some("jp".into()),
            },
            Request::AuthStatus { service: None },
            Request::Duck {
                config: crate::duck::Config {
                    enabled: true,
                    level: 10,
                    apps: Some(vec!["ChatGPT".into()]),
                },
            },
            Request::DuckStatus,
            Request::DuckApps,
            Request::Cast {
                config: crate::cast::Config {
                    enabled: true,
                    name: "tv".into(),
                },
            },
            Request::CastStatus,
            Request::CastCode,
            Request::Airplay {
                config: crate::airplay::Config {
                    enabled: true,
                    name: "tv".into(),
                },
            },
            Request::AirplayStatus,
            Request::Proxy {
                config: crate::proxy::Config {
                    regions: [(
                        "jp".to_string(),
                        crate::proxy::Proxy::Url("socks5://127.0.0.1:1080".to_string()),
                    )]
                    .into(),
                },
            },
            Request::ProxyStatus,
            Request::Window {
                opts: WindowOpts {
                    layout: Some(Layout::TopRight),
                    ..Default::default()
                },
            },
        ];
        for r in reqs {
            let v = serde_json::to_value(&r).unwrap();
            let back: Request = serde_json::from_value(v.clone()).unwrap();
            assert_eq!(serde_json::to_value(back).unwrap(), v);
        }
        assert!(serde_json::from_str::<Request>("{\"cmd\":\"explode\"}").is_err());
    }

    #[test]
    fn responses() {
        let ok = serde_json::to_value(Response::from(Ok(json!(1)))).unwrap();
        assert_eq!(ok, json!({ "ok": true, "result": 1 }));
        let err = serde_json::to_value(Response::from(Err("bad".to_string()))).unwrap();
        assert_eq!(err, json!({ "ok": false, "error": "bad" }));
    }

    #[test]
    fn switches_and_geometry_flags() {
        assert!(Switch::On.resolve(false));
        assert!(!Switch::Off.resolve(true));
        assert!(Switch::Toggle.resolve(false));
        assert!(!Switch::Toggle.resolve(true));
        assert!(!WindowOpts::default().changes_geometry());
        assert!(
            !WindowOpts {
                fullscreen: Some(Switch::On),
                ..Default::default()
            }
            .changes_geometry()
        );
        assert!(
            WindowOpts {
                size: Some((1.0, 1.0)),
                ..Default::default()
            }
            .changes_geometry()
        );
        assert!(
            WindowOpts {
                position: Some((1.0, 1.0)),
                ..Default::default()
            }
            .changes_geometry()
        );
        assert!(
            WindowOpts {
                layout: Some(Layout::Left),
                ..Default::default()
            }
            .changes_geometry()
        );
    }
}
