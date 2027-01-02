/// Writes a line to the server log (stderr), prefixed with the local time.
macro_rules! log {
    ($($arg:tt)*) => {
        eprintln!("{} {}", $crate::logging::timestamp(), format_args!($($arg)*))
    };
}

mod activate;
mod airplay;
mod auth;
mod cast;
mod cdp;
mod client;
mod duck;
mod input;
mod keychain;
mod layout;
mod loading;
mod logging;
mod player_host;
mod plugin;
mod protocol;
mod proxy;
mod recent;
mod server;
mod shell;
mod timeparse;
mod wireguard;

use anyhow::{Result, anyhow};
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand};
use serde_json::{Value, json};

use crate::layout::Layout;
use crate::protocol::{PlayerAction, Request, Switch, WindowOpts};
use crate::timeparse::Seek;

const ABOUT: &str = "Play videos and music (YouTube, Spotify, Netflix, Prime Video, ...) in a window and control it from the command line.";

const LONG_ABOUT: &str = "\
Play videos and music (YouTube, Spotify, Netflix, Prime Video, ...) in a window and control it from the command line.

Workflow:
  1. `tvctl open <URL>` plays the URL in the player window. There is one player
     window, open as long as the server runs; the URL replaces what it shows.
  2. Control it with `tvctl <command> ...` (no id: commands act on the player).
  3. `tvctl stop` ends playback and shows the home.
  Player and auth commands need the background server: start it once with
  `tvctl server up` and stop it with `tvctl server down`. Nothing else starts
  or stops it; commands that need it fail while it is not running.

Each service is a plugin. `tvctl plugins` shows, per plugin, the URL domains it
handles and its `actions` (supported player commands). Unsupported commands
fail with an error that lists the supported ones.";

const AFTER_LONG_HELP: &str = "\
Output:
  Every successful command prints one JSON document to stdout and exits 0,
  except `config <shell>`, which prints shell code for eval.
  Player commands (open, status, play, seek, ...) print:
    {\"service\": \"youtube\", \"player\": {...}, \"window\": {...}}
  While nothing plays, the window shows the home and player commands fail;
  status then has a null player.
  `player` comes from the plugin. Common fields: `state` (\"playing\", \"paused\",
  \"buffering\", \"ended\", \"unstarted\", \"cued\"), `title`, `current_time` and
  `duration` (seconds), `volume` (0-100), `muted`, `playback_rate`, `subtitles`,
  `quality`, `available_qualities`. Fields a plugin cannot report are null or absent.
  `window`: `position` {x, y} and `outer_size` of the window frame, `size` of the
  video area, `fullscreen`, `work_area` (usable screen area). Coordinates are logical
  pixels from the top-left of the main screen.

Errors:
  On failure, a message starting with `error:` is printed to stderr and the exit
  code is 1 (no JSON on stdout).

Examples:
  tvctl open 'https://www.youtube.com/watch?v=iG9CE55wbtY' --subtitles ja
  tvctl window --layout bottom-right --size 480x270   # small, in a corner
  tvctl open 'https://open.spotify.com/album/5Z9iiGl2FcIfa3BMiv6OIw'
  tvctl open 'https://www.netflix.com/watch/81716297' --subtitles ja
  tvctl open 'https://www.amazon.com/gp/video/detail/B0GHXVBQLM' --subtitles ja
  tvctl status                    # read state, time, title, window
  tvctl seek +30                  # relative; `seek 1:30` is absolute
  tvctl subtitles ja              # Japanese subtitles (auto-translated if needed)
  tvctl window --layout left      # snap to the left half of the screen
  tvctl screenshot /tmp/now.png   # see what the window shows
  tvctl duck on --apps ChatGPT    # lower the player while ChatGPT speaks
  tvctl auth login youtube        # one-time login (needed for Spotify, Netflix, Prime Video, Crunchyroll, TVer)
  tvctl proxy import jp proton-jp.conf   # TVer plays only from Japan: a VPN's WireGuard config";

#[derive(Parser)]
#[command(version, about = ABOUT, long_about = LONG_ABOUT, after_long_help = AFTER_LONG_HELP)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Play a URL in the player window; prints the player's status.
    ///
    /// There is one player window, open as long as the server runs; the URL
    /// replaces what it shows. The window stays as it is, fullscreen or not (see
    /// `tvctl fullscreen` and `tvctl window`). The plugin is chosen by the URL's
    /// domain (see `tvctl plugins`). Fails unless the background server is
    /// running (`tvctl server up`).
    Open {
        /// Video or music URL of a supported service, e.g. a YouTube watch/youtu.be/shorts
        /// URL, an open.spotify.com track/album/playlist URL, a netflix.com
        /// /watch or /title URL, or an amazon.com / amazon.co.jp /gp/video/detail
        /// (Prime Video) URL, a crunchyroll.com /watch or /series URL, or a
        /// tver.jp /episodes or /series URL (needs a jp proxy: `tvctl proxy`).
        url: String,
        /// Start position: seconds (90), clock (1:30, 1:02:03) or units (1m30s).
        /// Overrides `t=` in the URL.
        #[arg(long, value_name = "TIME")]
        start: Option<String>,
        /// Turn subtitles on in this language (e.g. ja, en); auto-translated if the
        /// video has no track in that language.
        #[arg(long, value_name = "LANG")]
        subtitles: Option<String>,
    },
    /// Show the player's playback and window status.
    Status,
    /// Start or resume playback.
    Play,
    /// Pause playback.
    Pause,
    /// Toggle between playing and paused.
    Toggle,
    /// Go to the next item (track, album/playlist entry).
    Next,
    /// Go to the previous item.
    Prev,
    /// Seek to an absolute position or by a relative offset.
    Seek {
        /// Absolute: 90, 1:30, 1:02:03, 1m30s. Relative: +10, -30, -1m.
        #[arg(allow_hyphen_values = true)]
        position: String,
    },
    /// Skip forward.
    Forward {
        /// How far: 10, 1:00, 2m.
        #[arg(default_value = "10")]
        duration: String,
    },
    /// Skip back.
    Back {
        /// How far: 10, 1:00, 2m.
        #[arg(default_value = "10")]
        duration: String,
    },
    /// Show, choose or turn off subtitles.
    Subtitles {
        /// `on`, `off`, `list` (adds `tracks` and `translation_languages` to the
        /// output), or a language code such as `ja` (auto-translated if needed).
        mode: String,
    },
    /// List or choose the audio track (e.g. dubbed languages).
    Audio {
        /// `list` (adds `audio_tracks` to the output) or a language code such as `ja`.
        lang: String,
    },
    /// Set the volume.
    Volume {
        /// 0-100.
        #[arg(value_parser = clap::value_parser!(u8).range(0..=100))]
        level: u8,
    },
    /// Mute audio.
    Mute,
    /// Unmute audio.
    Unmute,
    /// Set the playback speed.
    Speed {
        /// Rate, e.g. 0.5, 1, 1.5, 2 (0.0625-16).
        rate: f64,
    },
    /// Request a playback quality.
    Quality {
        /// A value from `available_qualities` in `status`, or `auto`. YouTube:
        /// small (240p), medium (360p), large (480p), hd720, hd1080, hd1440, hd2160.
        level: String,
    },
    /// Move or resize the window, snap it to a screen region, or change fullscreen
    /// and always-on-top.
    Window {
        #[command(flatten)]
        geometry: GeometryArgs,
    },
    /// Turn fullscreen on, off, or toggle it.
    Fullscreen {
        /// on, off or toggle.
        #[arg(value_enum, default_value = "toggle")]
        mode: Switch,
    },
    /// Save a PNG of what the player window shows (works when it is covered).
    Screenshot {
        /// Output file (.png).
        path: std::path::PathBuf,
    },
    /// Show the home over what plays, which goes on, or go back to it.
    Home {
        /// on or off.
        #[arg(value_enum)]
        mode: OnOff,
    },
    /// End playback and show the home.
    Stop,
    /// List what was watched for a minute or more, newest first, with its `url`
    /// and where to go on (`start`, for `tvctl open <URL> --start`).
    Recent,
    /// Show words on the home for 30 seconds: what a voice agent heard. The next
    /// search from the command line shows them with its results.
    Heard {
        /// What the user said.
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
    },
    /// Show what a voice agent hears and does in a card over whatever is on. Each
    /// call gives the whole card, which goes 5 seconds after the last one (a minute
    /// while a line is busy); `[]` takes it away.
    Activity {
        /// JSON: `[{"icon": "mic", "text": "...", "state": "busy"}]`; state is done
        /// (default), busy, failed or faint.
        lines: String,
    },
    /// Search a service (see `tvctl plugins` for which have search) and print
    /// results with URLs for `tvctl open`. Runs in a hidden tab of tvctl's Chrome
    /// (with its logins); the player is not touched.
    Search {
        /// Plugin name, e.g. youtube or spotify.
        #[arg(required_unless_present = "clear")]
        service: Option<String>,
        /// What to search for.
        #[arg(required_unless_present = "clear", num_args = 1..)]
        query: Vec<String>,
        /// Only results of this kind.
        #[arg(long)]
        kind: Option<String>,
        /// The service's site of a country.
        #[arg(long)]
        site: Option<String>,
        /// Order of the service's own search.
        #[arg(long)]
        sort: Option<String>,
        /// Maximum number of results.
        #[arg(long, default_value_t = 10)]
        limit: usize,
        /// Take the last search and its results off the home instead.
        #[arg(long, exclusive = true)]
        clear: bool,
    },
    /// Log in to a service in tvctl's Chrome profile.
    Auth {
        #[command(subcommand)]
        action: AuthCmd,
    },
    /// Lower the player while other audio plays (e.g. a voice assistant
    /// speaking), and restore them when it stops.
    Duck {
        #[command(subcommand)]
        action: DuckCmd,
    },
    /// Let the YouTube app on phones and computers cast to this Mac: it appears
    /// in the app's Cast menu, and what is cast plays in the player window.
    Cast {
        #[command(subcommand)]
        action: CastCmd,
    },
    /// Let iPhones, iPads and Macs mirror their screen to this Mac: it appears in
    /// Screen Mirroring (AirPlay), and the mirrored screen plays in the player window.
    Airplay {
        #[command(subcommand)]
        action: AirplayCmd,
    },
    /// Proxies for services that only play from one country (`region` in
    /// `tvctl plugins`, e.g. TVer in Japan).
    Proxy {
        #[command(subcommand)]
        action: ProxyCmd,
    },
    /// List the supported services (plugins), or show one: URL domains and
    /// examples, supported commands, login, and notes on its limits and values.
    Plugins {
        /// Plugin name, e.g. netflix; all plugins when omitted.
        name: Option<String>,
    },
    /// Start, stop or inspect the background server.
    Server {
        #[command(subcommand)]
        action: ServerCmd,
    },
    /// Output shell integration: eval "$(tvctl config zsh)" (or bash).
    Config {
        /// Shell to configure. In zsh, run compinit before evaluating the output.
        #[arg(value_enum)]
        shell: shell::Shell,
    },
    #[command(name = "__serve", hide = true)]
    Serve,
    /// The cast receiver's SSDP responder, run by the server in its own process.
    #[command(name = "__ssdp", hide = true)]
    Ssdp {
        #[arg(long)]
        uuid: String,
        /// The DIAL HTTP port announced in `LOCATION`.
        #[arg(long)]
        port: u16,
        #[arg(long)]
        boot_id: u32,
    },
    /// Evaluate JavaScript in the player page (plugin development).
    #[command(name = "__eval", hide = true)]
    Eval { script: String },
    /// Call a DevTools method on the player page (tests).
    #[command(name = "__cdp", hide = true)]
    Cdp { method: String, params: String },
}

#[derive(Subcommand)]
enum ServerCmd {
    /// Start the server (needed by `open`, player commands, `auth` and casting).
    ///
    /// It keeps running, with or without a player, until `server down`.
    Up,
    /// Stop the server and close the player.
    Down,
    /// Show whether the server is running, its pid, players and mode.
    Status,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum OnOff {
    On,
    Off,
}

#[derive(Subcommand)]
enum DuckCmd {
    /// Turn ducking on (saved; applies whenever the player is open).
    ///
    /// While other audio plays, the player plays at `--level` percent of its
    /// own volume (`volume` and `status` keep showing the player's own volume).
    /// Other audio is every app except tvctl's player, or only `--apps`.
    /// macOS 14.2+; macOS asks once for permission to record system audio, on
    /// behalf of the app that started tvctl (e.g. the terminal).
    On {
        /// Volume while other audio plays, in percent of the player's volume.
        #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u8).range(0..=100))]
        level: u8,
        /// Only these apps count, comma-separated: app names (ChatGPT), process
        /// names or bundle ids (com.openai.chat). See `tvctl duck apps`.
        #[arg(long, value_delimiter = ',')]
        apps: Option<Vec<String>>,
    },
    /// Turn ducking off and restore the player's volume.
    Off,
    /// Show the settings and whether the player is lowered now (`ducking`), the
    /// level of the monitored audio (`peak_db`) and which apps play (`sources`).
    Status,
    /// List the processes playing audio now, with the names usable in `--apps`.
    Apps,
}

#[derive(Subcommand)]
enum CastCmd {
    /// Turn the cast receiver on (saved; the receiver runs while the server runs,
    /// so start it with `tvctl server up`).
    ///
    /// Devices on the same network then list this Mac in the YouTube app's Cast
    /// menu. A cast video plays in the player window, replacing what it shows;
    /// play, pause, seek, volume and the queue (next/previous) are controlled
    /// from the app, and player commands such as `pause` or `next` from the
    /// command line show in the app. YouTube only (not YouTube Music). Uses YouTube's unpublished TV (Lounge) API.
    On {
        /// Name shown in the Cast menu. Default: the saved name, or
        /// "tvctl (<computer name>)".
        #[arg(long)]
        name: Option<String>,
    },
    /// Turn the cast receiver off.
    Off,
    /// Show whether the receiver runs, connected devices (`senders`) and the
    /// player and video being cast.
    Status,
    /// Get a code for the YouTube app's "Link with TV code" (Settings > Watch on
    /// TV), for devices that do not find this Mac on their own.
    Code,
}

#[derive(Subcommand)]
enum AirplayCmd {
    /// Turn the AirPlay receiver on (saved; the receiver runs while the server
    /// runs, so start it with `tvctl server up`).
    ///
    /// Devices on the same network then list this Mac in Screen Mirroring.
    /// Mirroring plays in the player window, replacing what it shows, and
    /// stopping it on the device leads to the home. Audio AirPlay (music) plays
    /// too. Playback is controlled on the device; `volume`, `mute`, `window`,
    /// `fullscreen`, `screenshot` and `duck` work as for other services.
    On {
        /// Name shown in Screen Mirroring. Default: the saved name, or
        /// "tvctl (<computer name>)".
        #[arg(long)]
        name: Option<String>,
    },
    /// Turn the AirPlay receiver off.
    Off,
    /// Show whether the receiver runs, connected devices (`clients`), whether
    /// a device mirrors and whether the player shows it.
    Status,
}

#[derive(Subcommand)]
enum ProxyCmd {
    /// Use a VPN's WireGuard config as the proxy for a country (saved).
    ///
    /// The tvctl server runs the WireGuard tunnel itself (no VPN app, no
    /// root) and serves a SOCKS5 proxy on a local port; only the services
    /// that need the country go through it. The config, with its private
    /// key, is kept in the login keychain, not in a file; the file can be
    /// deleted afterwards. Get one from the VPN's site, e.g. Proton VPN:
    /// Downloads > WireGuard configuration, a server in that country.
    Import {
        /// Country code, e.g. jp.
        region: String,
        /// The WireGuard config file (wg-quick format, one [Peer]).
        file: std::path::PathBuf,
    },
    /// Use a proxy URL in a country for the services that need it (saved).
    ///
    /// Only those services' hosts go through it (a PAC script in tvctl's
    /// Chrome); everything else connects directly. If the proxy is down they
    /// fail instead of connecting directly. tvctl's Chrome restarts with new
    /// settings the next time such a service is used.
    Set {
        /// Country code, e.g. jp.
        region: String,
        /// socks5://host:port, http://host:port or https://host:port (no
        /// user or password), e.g. socks5://127.0.0.1:25344.
        url: String,
    },
    /// Stop using the proxy of a country.
    Remove {
        /// Country code, e.g. jp.
        region: String,
    },
    /// Show the proxies, whether they are reachable, the services that use
    /// them, and whether tvctl's Chrome runs with the current settings.
    Status,
}

#[derive(Subcommand)]
enum AuthCmd {
    /// Open the service's login page in tvctl's Chrome profile and wait.
    ///
    /// Sign in, then quit that Chrome (Cmd+Q). Prints `{"service", "logged_in"}`
    /// (plus `sites` with each site's state for services with several sites).
    /// Needs a person at the screen. Logged in, YouTube plays in Chrome (no ads with
    /// Premium); Spotify, Netflix, Prime Video, Crunchyroll and TVer require a login.
    Login {
        /// Plugin name, e.g. youtube, spotify, netflix, primevideo, crunchyroll, tver.
        service: String,
        /// For services with several sites (`auth.sites` in `tvctl plugins`), the
        /// site to sign in to, e.g. `jp` for primevideo on amazon.co.jp. Default:
        /// the main site.
        #[arg(long)]
        site: Option<String>,
    },
    /// Show login state for one service or all services that support login.
    Status {
        /// Plugin name; all when omitted.
        service: Option<String>,
    },
}

#[derive(Args)]
struct GeometryArgs {
    /// Size of the video area in logical pixels, e.g. 1280x720.
    #[arg(long, value_parser = parse_pair::<'x'>)]
    size: Option<(f64, f64)>,
    /// Top-left corner of the window on screen, e.g. 100,50.
    #[arg(long, value_parser = parse_pair::<','>)]
    position: Option<(f64, f64)>,
    /// Snap to a screen region (fills it). With --size, the window keeps that size
    /// and is anchored to that side or corner.
    #[arg(long, value_enum)]
    layout: Option<Layout>,
}

fn parse_pair<const SEP: char>(s: &str) -> Result<(f64, f64), String> {
    let (a, b) = s
        .split_once(SEP)
        .ok_or_else(|| format!("expected two numbers separated by '{SEP}'"))?;
    let parse = |v: &str| v.trim().parse::<f64>().map_err(|e| format!("{v:?}: {e}"));
    Ok((parse(a)?, parse(b)?))
}

fn player(action: PlayerAction) -> Request {
    Request::Player { action }
}

fn seek_request(seek: Seek) -> Request {
    let (seconds, relative) = match seek {
        Seek::Absolute(s) => (s, false),
        Seek::Relative(s) => (s, true),
    };
    player(PlayerAction::Seek { seconds, relative })
}

/// What a command does: something local, or one request to the server.
#[derive(Debug)]
enum Plan {
    Config(shell::Shell),
    Serve,
    Ssdp {
        uuid: String,
        port: u16,
        boot_id: u32,
    },
    ServerUp,
    ServerDown,
    ServerStatus,
    Plugins(Option<String>),
    DuckSet(duck::Config),
    DuckStatus,
    DuckApps,
    CastSet(cast::Config),
    CastStatus,
    CastCode,
    AirplaySet(airplay::Config),
    AirplayStatus,
    ProxySet(proxy::Config),
    ProxyImport(String, std::path::PathBuf),
    ProxyStatus,
    Remote(Request),
}

fn plan(cmd: Cmd) -> Result<Plan> {
    let req = match cmd {
        Cmd::Config { shell } => return Ok(Plan::Config(shell)),
        Cmd::Serve => return Ok(Plan::Serve),
        Cmd::Ssdp {
            uuid,
            port,
            boot_id,
        } => {
            return Ok(Plan::Ssdp {
                uuid,
                port,
                boot_id,
            });
        }
        Cmd::Server { action } => {
            return Ok(match action {
                ServerCmd::Up => Plan::ServerUp,
                ServerCmd::Down => Plan::ServerDown,
                ServerCmd::Status => Plan::ServerStatus,
            });
        }
        Cmd::Plugins { name } => return Ok(Plan::Plugins(name)),
        Cmd::Proxy { action } => {
            return Ok(match action {
                ProxyCmd::Set { region, url } => {
                    proxy::check_region(&region)?;
                    proxy::Endpoint::parse(&url)?;
                    let mut config = proxy::load();
                    config
                        .regions
                        .insert(region, proxy::Proxy::Url(url.trim().to_string()));
                    Plan::ProxySet(config)
                }
                ProxyCmd::Import { region, file } => {
                    proxy::check_region(&region)?;
                    Plan::ProxyImport(region, file)
                }
                ProxyCmd::Remove { region } => {
                    let mut config = proxy::load();
                    if config.regions.remove(&region).is_none() {
                        return Err(anyhow!("no proxy is set for {region:?}"));
                    }
                    Plan::ProxySet(config)
                }
                ProxyCmd::Status => Plan::ProxyStatus,
            });
        }
        Cmd::Cast { action } => {
            return Ok(match action {
                CastCmd::On { name } => {
                    let name = cast::name_or_saved(name).trim().to_string();
                    if name.is_empty() {
                        return Err(anyhow!("--name must not be empty"));
                    }
                    Plan::CastSet(cast::Config {
                        enabled: true,
                        name,
                    })
                }
                CastCmd::Off => Plan::CastSet(cast::Config {
                    enabled: false,
                    ..cast::load()
                }),
                CastCmd::Status => Plan::CastStatus,
                CastCmd::Code => Plan::CastCode,
            });
        }
        Cmd::Airplay { action } => {
            return Ok(match action {
                AirplayCmd::On { name } => {
                    let name = airplay::name_or_saved(name).trim().to_string();
                    if name.is_empty() {
                        return Err(anyhow!("--name must not be empty"));
                    }
                    Plan::AirplaySet(airplay::Config {
                        enabled: true,
                        name,
                    })
                }
                AirplayCmd::Off => Plan::AirplaySet(airplay::Config {
                    enabled: false,
                    ..airplay::load()
                }),
                AirplayCmd::Status => Plan::AirplayStatus,
            });
        }
        Cmd::Duck { action } => {
            return Ok(match action {
                DuckCmd::On { level, apps } => {
                    let apps: Option<Vec<String>> = apps.map(|a| {
                        a.into_iter()
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect()
                    });
                    if apps.as_ref().is_some_and(Vec::is_empty) {
                        return Err(anyhow!("--apps needs at least one app"));
                    }
                    Plan::DuckSet(duck::Config {
                        enabled: true,
                        level,
                        apps,
                    })
                }
                DuckCmd::Off => Plan::DuckSet(duck::Config {
                    enabled: false,
                    ..duck::load()
                }),
                DuckCmd::Status => Plan::DuckStatus,
                DuckCmd::Apps => Plan::DuckApps,
            });
        }
        Cmd::Open {
            url,
            start,
            subtitles,
        } => {
            let start = start.map(|s| timeparse::parse_duration(&s)).transpose()?;
            Request::Open {
                url,
                start,
                subtitles,
            }
        }
        Cmd::Search { clear: true, .. } => Request::SearchClear,
        Cmd::Search {
            service,
            query,
            kind,
            site,
            sort,
            limit,
            clear: false,
        } => Request::Search {
            service: service.expect("required by clap"),
            query: query.join(" "),
            kind,
            site,
            sort,
            limit: limit.max(1),
        },
        Cmd::Auth { action } => match action {
            AuthCmd::Login { service, site } => Request::AuthLogin { service, site },
            AuthCmd::Status { service } => Request::AuthStatus { service },
        },
        Cmd::Audio { lang } => player(PlayerAction::Audio { lang }),
        Cmd::Status => player(PlayerAction::Status),
        Cmd::Play => player(PlayerAction::Play),
        Cmd::Pause => player(PlayerAction::Pause),
        Cmd::Toggle => player(PlayerAction::Toggle),
        Cmd::Next => player(PlayerAction::Next),
        Cmd::Prev => player(PlayerAction::Previous),
        Cmd::Eval { script } => Request::Eval { script },
        Cmd::Cdp { method, params } => Request::Cdp {
            method,
            params: serde_json::from_str(&params)?,
        },
        Cmd::Seek { position } => seek_request(timeparse::parse_seek(&position)?),
        Cmd::Forward { duration } => {
            seek_request(Seek::Relative(timeparse::parse_duration(&duration)?))
        }
        Cmd::Back { duration } => {
            seek_request(Seek::Relative(-timeparse::parse_duration(&duration)?))
        }
        Cmd::Subtitles { mode } => player(PlayerAction::Subtitles { lang: mode }),
        Cmd::Volume { level } => player(PlayerAction::Volume {
            level: Some(level),
            muted: None,
        }),
        Cmd::Mute => player(PlayerAction::Volume {
            level: None,
            muted: Some(true),
        }),
        Cmd::Unmute => player(PlayerAction::Volume {
            level: None,
            muted: Some(false),
        }),
        Cmd::Speed { rate } => {
            if !(0.0625..=16.0).contains(&rate) {
                return Err(anyhow!("speed must be between 0.0625 and 16"));
            }
            player(PlayerAction::Speed { rate })
        }
        Cmd::Quality { level } => player(PlayerAction::Quality { level }),
        Cmd::Window { geometry } => Request::Window {
            opts: WindowOpts {
                size: geometry.size,
                position: geometry.position,
                layout: geometry.layout,
                fullscreen: None,
            },
        },
        Cmd::Fullscreen { mode } => Request::Window {
            opts: WindowOpts {
                fullscreen: Some(mode),
                ..Default::default()
            },
        },
        Cmd::Home { mode } => Request::Home {
            on: matches!(mode, OnOff::On),
        },
        Cmd::Stop => Request::Stop,
        Cmd::Recent => Request::Recent,
        Cmd::Heard { text } => Request::Heard {
            text: text.join(" "),
        },
        Cmd::Activity { lines } => Request::Activity {
            lines: serde_json::from_str(&lines)
                .map_err(|e| anyhow::anyhow!("activity lines: {e}"))?,
        },
        Cmd::Screenshot { path } => {
            // The server has a different working directory; send an absolute path.
            let path = std::path::absolute(&path)?;
            Request::Screenshot {
                path: path.to_string_lossy().into_owned(),
            }
        }
    };
    Ok(Plan::Remote(req))
}

fn run(cmd: Cmd) -> Result<Value> {
    match plan(cmd)? {
        Plan::Config(shell) => {
            shell::register(shell, &mut std::io::stdout().lock())?;
            Ok(Value::Null)
        }
        Plan::Serve => {
            server::run()?;
            Ok(Value::Null)
        }
        Plan::Ssdp {
            uuid,
            port,
            boot_id,
        } => {
            cast::dial::ssdp_main(&uuid, port, boot_id)?;
            Ok(Value::Null)
        }
        Plan::ServerUp => client::server_up(),
        Plan::ServerDown => client::server_down(),
        Plan::ServerStatus => client::server_status(),
        Plan::DuckSet(config) => client::duck_set(config),
        Plan::DuckStatus => client::duck_status(),
        Plan::DuckApps => client::duck_apps(),
        Plan::CastSet(config) => client::cast_set(config),
        Plan::CastStatus => client::cast_status(),
        Plan::CastCode => client::cast_code(),
        Plan::AirplaySet(config) => client::airplay_set(config),
        Plan::AirplayStatus => client::airplay_status(),
        Plan::ProxySet(config) => client::proxy_set(config),
        Plan::ProxyImport(region, file) => client::proxy_import(&region, &file),
        Plan::ProxyStatus => client::proxy_status(),
        Plan::Plugins(name) => {
            let registry = plugin::Registry::load()?;
            match name {
                Some(name) => registry.describe(&name),
                None => Ok(json!({
                    "external_dir": plugin::external_dir(),
                    "plugins": registry.plugins().iter().map(plugin::Plugin::summary).collect::<Vec<_>>(),
                })),
            }
        }
        Plan::Remote(req) => {
            if let Request::AuthLogin { service, site } = &req
                && client::is_running()
            {
                let service = match site {
                    Some(s) => format!("{service} ({s})"),
                    None => service.clone(),
                };
                eprintln!(
                    "Sign in to {service} in the Chrome window that opens, then quit that Chrome (Cmd+Q) \
                     (for some services, closing the login window is enough)."
                );
            }
            client::send(&req)
        }
    }
}

/// The command line with the installed services listed in `--help`.
fn command() -> clap::Command {
    let (services, search) = match plugin::Registry::load() {
        Ok(r) => (r.help_section(), r.search_help()),
        Err(e) => {
            let e = format!("Services: could not load plugins: {e:#}");
            (e.clone(), e)
        }
    };
    Cli::command()
        .after_long_help(format!("{AFTER_LONG_HELP}\n\n{services}"))
        .mut_subcommand("search", |c| c.after_help(search))
}

fn main() {
    clap_complete::CompleteEnv::with_factory(shell::command)
        .var("TVCTL_COMPLETE")
        .complete();
    let cli = match Cli::from_arg_matches(&command().get_matches()) {
        Ok(cli) => cli,
        Err(e) => e.exit(),
    };
    let raw_output = matches!(
        cli.command,
        Cmd::Serve | Cmd::Ssdp { .. } | Cmd::Config { .. }
    );
    match run(cli.command) {
        Ok(v) if !raw_output => {
            println!(
                "{}",
                serde_json::to_string_pretty(&v).expect("serializable")
            );
        }
        Ok(_) => {}
        Err(e) => {
            eprintln!("error: {e:#}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parses a command line and returns the request JSON sent to the server.
    fn req(args: &[&str]) -> Value {
        let mut argv = vec!["tvctl"];
        argv.extend_from_slice(args);
        let cli = Cli::try_parse_from(argv).unwrap_or_else(|e| panic!("{args:?}: {e}"));
        match plan(cli.command).unwrap_or_else(|e| panic!("{args:?}: {e}")) {
            Plan::Remote(r) => serde_json::to_value(r).unwrap(),
            other => panic!("{args:?}: expected a remote request, got {other:?}"),
        }
    }

    fn rejects(args: &[&str]) {
        let mut argv = vec!["tvctl"];
        argv.extend_from_slice(args);
        let ok = Cli::try_parse_from(argv)
            .map(|c| plan(c.command).is_ok())
            .unwrap_or(false);
        assert!(!ok, "{args:?} should be rejected");
    }

    fn action(action: Value) -> Value {
        json!({ "cmd": "player", "action": action })
    }

    /// What the controls on screen send (`ui/`) is what a command line sends.
    #[test]
    fn search_is_for_something_or_cleared() {
        for wrong in [
            vec!["search"],
            vec!["search", "youtube"],
            vec!["search", "youtube", "x", "--clear"],
            vec!["search", "--clear", "--limit", "5"],
        ] {
            let args = std::iter::once("tvctl").chain(wrong.iter().copied());
            assert!(Cli::try_parse_from(args).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn controls_on_screen_are_commands() {
        let window =
            json!({ "size": null, "position": null, "layout": null, "fullscreen": "toggle" });
        for (args, sent) in [
            (vec!["status"], action(json!({ "action": "status" }))),
            (vec!["toggle"], action(json!({ "action": "toggle" }))),
            (vec!["next"], action(json!({ "action": "next" }))),
            (vec!["prev"], action(json!({ "action": "previous" }))),
            (
                vec!["seek", "+10"],
                action(json!({ "action": "seek", "seconds": 10.0, "relative": true })),
            ),
            (
                vec!["seek", "300"],
                action(json!({ "action": "seek", "seconds": 300.0, "relative": false })),
            ),
            (
                vec!["volume", "50"],
                action(json!({ "action": "volume", "level": 50, "muted": null })),
            ),
            (
                vec!["mute"],
                action(json!({ "action": "volume", "level": null, "muted": true })),
            ),
            (
                vec!["subtitles", "ja"],
                action(json!({ "action": "subtitles", "lang": "ja" })),
            ),
            (
                vec!["audio", "list"],
                action(json!({ "action": "audio", "lang": "list" })),
            ),
            (
                vec!["speed", "1.5"],
                action(json!({ "action": "speed", "rate": 1.5 })),
            ),
            (
                vec!["quality", "hd720"],
                action(json!({ "action": "quality", "level": "hd720" })),
            ),
            (
                vec!["fullscreen"],
                json!({ "cmd": "window", "opts": window }),
            ),
            (vec!["search", "--clear"], json!({ "cmd": "search_clear" })),
            (
                vec!["search", "tver", "VIVANT", "--limit", "30"],
                json!({ "cmd": "search", "service": "tver", "query": "VIVANT",
                        "kind": null, "site": null, "sort": null, "limit": 30 }),
            ),
            (
                vec![
                    "search", "tver", "VIVANT", "--kind", "episode", "--limit", "30",
                ],
                json!({ "cmd": "search", "service": "tver", "query": "VIVANT",
                        "kind": "episode", "site": null, "sort": null, "limit": 30 }),
            ),
            (
                vec!["open", "https://tver.jp/episodes/ep1"],
                json!({ "cmd": "open", "url": "https://tver.jp/episodes/ep1",
                        "start": null, "subtitles": null }),
            ),
            (
                vec!["open", "https://tver.jp/episodes/ep1", "--start", "555"],
                json!({ "cmd": "open", "url": "https://tver.jp/episodes/ep1",
                        "start": 555.0, "subtitles": null }),
            ),
            (vec!["home", "on"], json!({ "cmd": "home", "on": true })),
            (vec!["home", "off"], json!({ "cmd": "home", "on": false })),
            (vec!["stop"], json!({ "cmd": "stop" })),
        ] {
            assert_eq!(req(&args), sent, "{args:?}");
            assert!(input::parse(&sent.to_string()).is_ok(), "{sent}");
        }
    }

    #[test]
    fn local_commands() {
        for (args, expect) in [
            (vec!["config", "zsh"], "Config(Zsh)"),
            (vec!["config", "bash"], "Config(Bash)"),
            (vec!["server", "up"], "ServerUp"),
            (vec!["server", "down"], "ServerDown"),
            (vec!["server", "status"], "ServerStatus"),
            (vec!["plugins"], "Plugins(None)"),
            (vec!["plugins", "netflix"], "Plugins(Some(\"netflix\"))"),
            (vec!["__serve"], "Serve"),
            (
                vec![
                    "__ssdp",
                    "--uuid",
                    "u-1",
                    "--port",
                    "4000",
                    "--boot-id",
                    "7",
                ],
                "Ssdp { uuid: \"u-1\", port: 4000, boot_id: 7 }",
            ),
        ] {
            let mut argv = vec!["tvctl"];
            argv.extend(args.iter());
            let p = plan(Cli::try_parse_from(argv).unwrap().command).unwrap();
            assert_eq!(format!("{p:?}"), expect);
        }
    }

    fn duck_plan(args: &[&str]) -> Plan {
        let mut argv = vec!["tvctl", "duck"];
        argv.extend_from_slice(args);
        plan(Cli::try_parse_from(argv).unwrap().command).unwrap()
    }

    #[test]
    fn duck_commands() {
        let config = |p: Plan| match p {
            Plan::DuckSet(c) => c,
            other => panic!("expected DuckSet, got {other:?}"),
        };
        assert_eq!(
            config(duck_plan(&["on"])),
            duck::Config {
                enabled: true,
                level: 10,
                apps: None
            }
        );
        assert_eq!(
            config(duck_plan(&[
                "on",
                "--level",
                "25",
                "--apps",
                "ChatGPT, com.zoom.xos"
            ])),
            duck::Config {
                enabled: true,
                level: 25,
                apps: Some(vec!["ChatGPT".into(), "com.zoom.xos".into()])
            }
        );
        assert!(!config(duck_plan(&["off"])).enabled);
        assert!(matches!(duck_plan(&["status"]), Plan::DuckStatus));
        assert!(matches!(duck_plan(&["apps"]), Plan::DuckApps));
        rejects(&["duck", "on", "--level", "101"]);
        rejects(&["duck", "on", "--apps", " , "]);
    }

    #[test]
    fn open() {
        assert_eq!(
            req(&["open", "https://youtu.be/x"]),
            json!({ "cmd": "open", "url": "https://youtu.be/x", "start": null, "subtitles": null })
        );
        assert_eq!(
            req(&["open", "u", "--start", "1:30", "--subtitles", "ja"]),
            json!({ "cmd": "open", "url": "u", "start": 90.0, "subtitles": "ja" })
        );
        // How the window looks has its own commands; `pause` pauses.
        for gone in [
            &["--fullscreen"][..],
            &["--windowed"],
            &["--paused"],
            &["--size", "640x360"],
            &["--position", "10,20"],
            &["--layout", "left"],
        ] {
            rejects(&[&["open", "u"], gone].concat());
        }
        rejects(&["open"]);
        rejects(&["open", "u", "--start", "abc"]);
        rejects(&["window", "--size", "640"]);
        rejects(&["window", "--position", "1x2"]);
        rejects(&["window", "--layout", "middle"]);
        // The WebView backend and its options are gone.
        rejects(&["open", "u", "--backend", "chrome"]);
        rejects(&["open", "u", "--on-top"]);
    }

    #[test]
    fn playback() {
        assert_eq!(req(&["status"]), action(json!({ "action": "status" })));
        assert_eq!(req(&["play"]), action(json!({ "action": "play" })));
        assert_eq!(req(&["pause"]), action(json!({ "action": "pause" })));
        assert_eq!(req(&["toggle"]), action(json!({ "action": "toggle" })));
        assert_eq!(req(&["next"]), action(json!({ "action": "next" })));
        assert_eq!(req(&["prev"]), action(json!({ "action": "previous" })));
        assert_eq!(
            req(&["__eval", "1+1"]),
            json!({ "cmd": "eval", "script": "1+1" })
        );
        rejects(&["play", "1"]);
    }

    #[test]
    fn seeking() {
        let seek =
            |s: f64, r: bool| action(json!({ "action": "seek", "seconds": s, "relative": r }));
        assert_eq!(req(&["seek", "90"]), seek(90.0, false));
        assert_eq!(req(&["seek", "1:02:03"]), seek(3723.0, false));
        assert_eq!(req(&["seek", "+10"]), seek(10.0, true));
        assert_eq!(req(&["seek", "-1m"]), seek(-60.0, true));
        assert_eq!(req(&["forward"]), seek(10.0, true));
        assert_eq!(req(&["forward", "30"]), seek(30.0, true));
        assert_eq!(req(&["back"]), seek(-10.0, true));
        assert_eq!(req(&["back", "1:00"]), seek(-60.0, true));
        rejects(&["seek", "soon"]);
        rejects(&["forward", "-5"]);
    }

    #[test]
    fn tracks_and_audio_settings() {
        assert_eq!(
            req(&["subtitles", "ja"]),
            action(json!({ "action": "subtitles", "lang": "ja" }))
        );
        assert_eq!(
            req(&["subtitles", "off"]),
            action(json!({ "action": "subtitles", "lang": "off" }))
        );
        assert_eq!(
            req(&["audio", "list"]),
            action(json!({ "action": "audio", "lang": "list" }))
        );
        assert_eq!(
            req(&["quality", "hd1080"]),
            action(json!({ "action": "quality", "level": "hd1080" }))
        );
        // Quality values are plugin-specific and validated by the plugin.
        assert_eq!(
            req(&["quality", "very-high"]),
            action(json!({ "action": "quality", "level": "very-high" }))
        );
        assert_eq!(
            req(&["volume", "30"]),
            action(json!({ "action": "volume", "level": 30, "muted": null }))
        );
        rejects(&["volume", "101"]);
        assert_eq!(
            req(&["mute"]),
            action(json!({ "action": "volume", "level": null, "muted": true }))
        );
        assert_eq!(
            req(&["unmute"]),
            action(json!({ "action": "volume", "level": null, "muted": false }))
        );
        assert_eq!(
            req(&["speed", "1.5"]),
            action(json!({ "action": "speed", "rate": 1.5 }))
        );
        rejects(&["speed", "0"]);
        rejects(&["speed", "32"]);
    }

    #[test]
    fn window_commands() {
        let opts = |v: Value| {
            let mut o =
                json!({ "size": null, "position": null, "layout": null, "fullscreen": null });
            for (k, val) in v.as_object().unwrap() {
                o[k] = val.clone();
            }
            o
        };
        assert_eq!(
            req(&["window", "--size", "800x450", "--position", "5,6"]),
            json!({ "cmd": "window", "opts": opts(json!({ "size": [800.0, 450.0], "position": [5.0, 6.0] })) })
        );
        for l in [
            "left",
            "right",
            "top",
            "bottom",
            "top-left",
            "top-right",
            "bottom-left",
            "bottom-right",
            "center",
            "maximize",
        ] {
            assert_eq!(
                req(&["window", "--layout", l]),
                json!({ "cmd": "window", "opts": opts(json!({ "layout": l })) })
            );
        }
        rejects(&["window", "--fullscreen", "off"]);
        assert_eq!(
            req(&["fullscreen"]),
            json!({ "cmd": "window", "opts": opts(json!({ "fullscreen": "toggle" })) })
        );
        assert_eq!(
            req(&["fullscreen", "on"]),
            json!({ "cmd": "window", "opts": opts(json!({ "fullscreen": "on" })) })
        );
        rejects(&["fullscreen", "maybe"]);
    }

    #[test]
    fn management_commands() {
        assert_eq!(req(&["stop"]), json!({ "cmd": "stop" }));
        rejects(&["close"]);
        // Commands take no player id, and `list` is gone.
        rejects(&["stop", "4"]);
        rejects(&["list"]);
        assert_eq!(
            req(&["auth", "login", "youtube"]),
            json!({ "cmd": "auth_login", "service": "youtube", "site": null })
        );
        assert_eq!(
            req(&["auth", "login", "primevideo", "--site", "jp"]),
            json!({ "cmd": "auth_login", "service": "primevideo", "site": "jp" })
        );
        assert_eq!(
            req(&["auth", "status"]),
            json!({ "cmd": "auth_status", "service": null })
        );
        assert_eq!(
            req(&["auth", "status", "netflix"]),
            json!({ "cmd": "auth_status", "service": "netflix" })
        );
        let shot = req(&["screenshot", "shot.png"]);
        let path = shot["path"].as_str().unwrap();
        assert!(
            std::path::Path::new(path).is_absolute() && path.ends_with("shot.png"),
            "{path}"
        );
    }

    /// Agents rely on `--help`: every visible command and argument is described.
    #[test]
    fn help_is_complete() {
        fn check(cmd: &clap::Command, path: &str) {
            for sub in cmd
                .get_subcommands()
                .filter(|c| !c.is_hide_set() && c.get_name() != "help")
            {
                let name = format!("{path} {}", sub.get_name());
                assert!(sub.get_about().is_some(), "{name}: missing about");
                for arg in sub.get_arguments().filter(|a| !a.is_hide_set()) {
                    let id = arg.get_id().as_str();
                    if id == "help" || id == "version" {
                        continue;
                    }
                    assert!(
                        arg.get_help().is_some() || arg.get_long_help().is_some(),
                        "{name}: argument {id} has no help"
                    );
                }
                check(sub, &name);
            }
        }
        let cli = Cli::command();
        cli.clone().debug_assert();
        check(&cli, "tvctl");
        let long = cli.clone().render_long_help().to_string();
        for needle in [
            "Workflow:",
            "Output:",
            "Errors:",
            "Examples:",
            "tvctl plugins",
            "exit",
        ] {
            assert!(long.contains(needle), "long help lacks {needle:?}");
        }
        // The real command lists the installed services, with how to learn more.
        let long = command().render_long_help().to_string();
        for needle in [
            "Services (installed plugins)",
            "tvctl plugins <name>",
            "netflix",
            "primevideo",
            "(login required)",
            "e.g. tvctl open 'https://www.netflix.com/",
        ] {
            assert!(long.contains(needle), "long help lacks {needle:?}");
        }
    }
}
