//! The player server. Accepts requests on a Unix socket and drives the one
//! player window (in tvctl's Chrome), the cast receiver and ducking. Plugins
//! decide how a URL is played.

mod chrome;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::airplay;
use crate::cast;
use crate::client;
use crate::duck;
use crate::input;
use crate::player_host::{self, HostError};
use crate::plugin::{Plugin, Registry};
use crate::protocol::{
    ActivityLine, ActivityState, PlayerAction, Request, Response, Switch, WindowOpts,
};
use crate::proxy;
use crate::recent::{self, Recent};

pub use chrome::Gone;

struct Router {
    registry: Arc<Registry>,
    chrome: chrome::Backend,
    duck: duck::Duck,
    cast: cast::Cast,
    airplay: airplay::Airplay,
    proxy: Mutex<proxy::Config>,
    /// WireGuard tunnels of the regions that use them. A tunnel runs only
    /// while its region is used (see `ensure_tunnel` and `reap_tunnels`), so
    /// two machines with the same WireGuard config do not take the VPN
    /// server's session from each other while only one of them watches.
    tunnels: Arc<Mutex<BTreeMap<String, Tunnel>>>,
    /// Requests in progress per region (`open`, `search`, `auth login`), so a
    /// tunnel is not stopped under them.
    region_users: Arc<Mutex<BTreeMap<String, usize>>>,
    /// The search the home shows.
    search: Mutex<Shown>,
    /// The URL last given to `open`, to mark its result.
    opened: Mutex<Option<String>>,
    /// Nothing was seen playing since that `open`.
    fresh: AtomicBool,
    /// What was watched.
    recent: Recent,
    /// Words a voice agent heard, until a search takes them or `HEARD` is over.
    heard: Mutex<Option<(String, Instant)>>,
    /// What a voice agent does, on its way to the screen.
    activity: std::sync::mpsc::Sender<Vec<ActivityLine>>,
}

/// A search, without how many results it wants.
#[derive(Clone, PartialEq, serde::Serialize)]
struct Asked {
    service: String,
    query: String,
    kind: Option<String>,
    site: Option<String>,
    sort: Option<String>,
}

/// The last search and what came of it.
#[derive(Default)]
struct Shown {
    /// Counts searches, so a late one does not replace a newer.
    id: u64,
    asked: Option<Asked>,
    /// As in `status`; null before the first search and after `search --clear`.
    state: Value,
}

/// A region's WireGuard tunnel.
struct Tunnel {
    /// The port and import id it was started for.
    key: (u16, u64),
    /// Which start this is, so a late result of a replaced start is dropped.
    generation: u64,
    state: TunnelState,
    /// Since when nothing has used it.
    idle_since: Option<Instant>,
}

/// How long a request waits for its region's tunnel to start and handshake.
const TUNNEL_WAIT: Duration = Duration::from_secs(15);
/// A tunnel unused for this long (no player of its region, no request, no
/// connection) is stopped.
const TUNNEL_IDLE: Duration = Duration::from_secs(5 * 60);
/// How often unused tunnels are looked for and broken used ones restarted.
const REAP_EVERY: Duration = Duration::from_secs(15);

/// How often the player is looked at for `recent`.
const LOOK_EVERY: Duration = Duration::from_secs(5);
/// How long the home shows heard words that lead to no search.
const HEARD: Duration = Duration::from_secs(30);

/// How long what a voice agent did stays on screen, and at most while it is busy.
const ACTIVITY: Duration = Duration::from_secs(5);
const ACTIVITY_BUSY: Duration = Duration::from_secs(60);

/// How soon a page that replaced another gets it too.
const ACTIVITY_AGAIN: Duration = Duration::from_millis(250);

/// How often logins are looked at for `keep_logins_alive`.
const KEEPALIVE_CHECK: Duration = Duration::from_secs(60 * 60);
/// A logged-in site is visited when its last visit is at least this old.
const KEEPALIVE_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// How long a visited page's scripts may run (they refresh the login's tokens).
const KEEPALIVE_LINGER: Duration = Duration::from_secs(20);

/// Marks a region as used by a request while alive.
struct RegionUse {
    users: Arc<Mutex<BTreeMap<String, usize>>>,
    region: String,
}

impl Drop for RegionUse {
    fn drop(&mut self) {
        let mut users = self.users.lock().unwrap();
        if let Some(n) = users.get_mut(&self.region) {
            *n -= 1;
            if *n == 0 {
                users.remove(&self.region);
            }
        }
    }
}

enum TunnelState {
    Starting,
    Running(crate::wireguard::Tunnel),
    Failed(String),
}

const STARTING: &str = "starting; if macOS asks whether tvctl may use the keychain, allow it \
                        (enter the login password, then Always Allow)";

/// Reads `region`'s WireGuard config from the keychain and starts its tunnel.
fn start_tunnel(region: &str, port: u16) -> Result<crate::wireguard::Tunnel, String> {
    let conf = crate::keychain::secret(&proxy::secret_name(region))
        .map_err(|e| format!("{e:#}"))?
        .ok_or_else(|| {
            format!(
                "its config is not in the keychain; run `tvctl proxy import {region} <file>` again"
            )
        })?;
    let listen = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    crate::wireguard::Conf::parse(&conf)
        .and_then(|c| crate::wireguard::Tunnel::start(c, listen))
        .map_err(|e| format!("{e:#}"))
}

fn host_error(e: anyhow::Error) -> HostError {
    match e.downcast_ref::<Gone>() {
        Some(_) => HostError::Gone,
        None => HostError::Failed(err(e)),
    }
}

impl player_host::Host for Router {
    fn open(
        &self,
        url: &str,
        start: f64,
        expect: Option<u64>,
        fullscreen: bool,
    ) -> Result<(u64, Value), HostError> {
        let (plugin, url) = self
            .registry
            .for_url(url)
            .map_err(|e| HostError::Failed(err(e)))?;
        let _use = self.use_region(plugin);
        let action = json!({
            "action": "open",
            "url": url.as_str(),
            "start": start,
            "subtitles": null,
        });
        let window = WindowOpts {
            fullscreen: fullscreen.then_some(Switch::On),
            ..WindowOpts::default()
        };
        *self.opened.lock().unwrap() = None;
        self.fresh.store(true, Ordering::SeqCst);
        self.chrome
            .open(plugin, action, &window, expect, || self.prepare(plugin))
            .map_err(host_error)
    }

    fn player(&self, token: u64, action: PlayerAction) -> Result<Value, HostError> {
        let feedback = input::feedback(&Request::Player {
            action: action.clone(),
        });
        let action = serde_json::to_value(action).expect("serializable");
        let result = self
            .chrome
            .action(Some(token), action)
            .map_err(host_error)?;
        if feedback.is_some() {
            self.chrome.changed(feedback);
        }
        Ok(result)
    }

    fn close(&self, token: u64) -> Result<(), HostError> {
        self.chrome
            .close(Some(token))
            .map(|_| ())
            .map_err(host_error)
    }
}

impl duck::Host for Router {
    fn has_player(&self) -> bool {
        self.chrome.has_player()
    }

    fn run_in_player(&self, script: &str) {
        self.chrome.run_in_player(script);
    }

    fn chrome_pid(&self) -> Option<i32> {
        chrome::browser_pid()
    }
}

/// How long these lines stay on screen; None when there are none.
fn activity_time(lines: &[ActivityLine]) -> Option<Duration> {
    let busy = lines.iter().any(|l| l.state == ActivityState::Busy);
    (!lines.is_empty()).then_some(if busy { ACTIVITY_BUSY } else { ACTIVITY })
}

fn err(e: anyhow::Error) -> String {
    format!("{e:#}")
}

impl Router {
    /// Runs a command, wherever it came from (the command line or the controls
    /// on screen), and has the page show what it did.
    fn handle(&self, req: Request) -> Result<Value, String> {
        let feedback = input::feedback(&req);
        let window = matches!(
            req,
            Request::Window { .. } | Request::Heard { .. } | Request::SearchClear
        );
        let open = matches!(req, Request::Open { .. });
        let result = self.run_command(req);
        match (&result, feedback) {
            (Ok(_), Some(did)) => self.chrome.changed(Some(did)),
            (Ok(_), None) if window => self.chrome.changed(None),
            (Err(e), did) if did.is_some() || window || (open && self.chrome.has_player()) => {
                self.chrome.changed(Some(json!({ "error": e })));
            }
            // The home tells of a failed `open`; `open`, `home` and `stop` tell the page themselves.
            _ => {}
        }
        result
    }

    fn run_command(&self, req: Request) -> Result<Value, String> {
        match req {
            Request::Ping => Ok(self.info()),
            Request::Shutdown => {
                self.chrome.shutdown();
                // The reply is sent before the process exits.
                std::thread::spawn(|| {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    let _ = std::fs::remove_file(client::socket_path());
                    std::process::exit(0);
                });
                Ok(json!({ "stopped": true }))
            }
            Request::Open {
                url,
                start,
                subtitles,
            } => {
                let asked = url;
                let (plugin, url) = self.registry.for_url(&asked).map_err(err)?;
                if let Some(cmd) = &plugin.manifest.opened_by {
                    return Err(format!(
                        "{} pages are not opened by URL; they open through `{cmd}`",
                        plugin.name()
                    ));
                }
                let _use = self.use_region(plugin);
                let action = json!({
                    "action": "open",
                    "url": url.as_str(),
                    "start": start,
                    "subtitles": subtitles,
                });
                *self.opened.lock().unwrap() = Some(asked);
                self.fresh.store(true, Ordering::SeqCst);
                self.chrome
                    .open(plugin, action, &WindowOpts::default(), None, || {
                        self.prepare(plugin)
                    })
                    .map(|(_, v)| v)
                    .map_err(err)
            }
            Request::Player { action } => {
                let status = matches!(action, PlayerAction::Status);
                let mut v = self.player(action)?;
                if status {
                    v["search"] = self.search.lock().unwrap().state.clone();
                    v["heard"] = json!(self.heard());
                }
                Ok(v)
            }
            Request::Window { opts } => self.chrome.window(&opts).map_err(err),
            Request::Home { on } => self.chrome.home(on).map_err(err),
            Request::Stop => self.chrome.close(None).map_err(err),
            Request::Recent => Ok(json!({ "recent": self.recent.list() })),
            Request::Heard { text } => {
                let text: String = text.trim().chars().take(200).collect();
                if text.is_empty() {
                    return Err("no words".to_string());
                }
                *self.heard.lock().unwrap() = Some((text.clone(), Instant::now()));
                Ok(json!({ "heard": text }))
            }
            Request::Activity { mut lines } => {
                lines.truncate(8);
                for line in &mut lines {
                    line.text = line.text.trim().chars().take(200).collect();
                }
                let _ = self.activity.send(lines);
                Ok(json!({}))
            }
            Request::Screenshot { path } => self.chrome.screenshot(&path).map_err(err),
            Request::Cdp { method, params } => self.chrome.cdp(&method, params).map_err(err),
            Request::Eval { script } => self.chrome.eval(&script).map_err(err),
            Request::AuthLogin { service, site } => {
                let plugin = self.auth_plugin(&service)?;
                // Held until the user is done logging in.
                let _use = self.use_region(plugin);
                self.require_proxy(plugin)?;
                self.chrome.login(plugin, site.as_deref()).map_err(err)
            }
            Request::AuthStatus { service } => {
                let plugins: Vec<&Plugin> = match service {
                    Some(s) => vec![self.auth_plugin(&s)?],
                    None => self
                        .registry
                        .plugins()
                        .iter()
                        .filter(|p| p.manifest.auth.is_some())
                        .collect(),
                };
                let statuses: Result<Vec<Value>, String> = plugins
                    .into_iter()
                    .map(|p| self.chrome.login_status(p).map_err(err))
                    .collect();
                Ok(json!({ "services": statuses? }))
            }
            Request::Duck { config } => Ok(self.duck.set_config(config)),
            Request::DuckStatus => Ok(self.duck.status()),
            Request::DuckApps => Ok(duck::apps(Some(self))),
            Request::Cast { config } => Ok(self.cast.set_config(config)),
            Request::CastStatus => Ok(self.cast.status()),
            Request::CastCode => self.cast.tv_code(),
            Request::Airplay { config } => Ok(self.airplay.set_config(config)),
            Request::AirplayStatus => Ok(self.airplay.status()),
            Request::Proxy { config } => {
                // Start a newly imported tunnel now, so `proxy import` shows
                // whether it works (and macOS asks for the keychain now);
                // unused, it stops after TUNNEL_IDLE.
                self.set_proxy(config, true);
                Ok(self.proxy_status())
            }
            Request::ProxyStatus => Ok(self.proxy_status()),
            Request::SearchClear => {
                let mut shown = self.search.lock().unwrap();
                // One still running comes too late.
                *shown = Shown {
                    id: shown.id + 1,
                    ..Shown::default()
                };
                Ok(json!({ "search": null }))
            }
            Request::Search {
                service,
                query,
                kind,
                site,
                sort,
                limit,
            } => {
                let mut asked = Asked {
                    service,
                    query,
                    kind,
                    site,
                    sort,
                };
                // The default by its name is the same search as without.
                let plugin = self.registry.get(&asked.service);
                for o in plugin.map(Plugin::search_options).unwrap_or_default() {
                    match o.name {
                        "site" => drop(asked.site.take_if(|v| Some(&*v) == o.default.as_ref())),
                        "sort" => drop(asked.sort.take_if(|v| Some(&*v) == o.default.as_ref())),
                        _ => {}
                    }
                }
                self.search(&asked, limit)
            }
        }
    }

    /// Searches, and shows the search and its results on the home, over what
    /// plays. They stay there until the next search or `search --clear`.
    fn search(&self, asked: &Asked, limit: usize) -> Result<Value, String> {
        let plugin = self
            .registry
            .get(&asked.service)
            .ok_or_else(|| format!("no plugin named {:?}", asked.service))?;
        if plugin.manifest.search.is_none() {
            return Err(format!("{} has no search", plugin.name()));
        }
        let id = {
            let mut shown = self.search.lock().unwrap();
            let mut state = json!(asked);
            state["limit"] = json!(limit);
            state["searching"] = json!(true);
            // More of the same: what is there stays.
            let more = shown.asked.as_ref() == Some(asked);
            state["results"] = match shown.state.get_mut("results") {
                Some(results) if more => results.take(),
                _ => json!([]),
            };
            state["heard"] = match self.heard.lock().unwrap().take() {
                Some((words, _)) => json!(words),
                None if more => shown.state["heard"].take(),
                None => Value::Null,
            };
            shown.id += 1;
            shown.asked = Some(asked.clone());
            shown.state = state;
            shown.id
        };
        self.chrome.forget_open_error();
        if let Err(e) = self.chrome.home(true) {
            log!("showing the search: {e:#}");
        }
        let _use = self.use_region(plugin);
        let result = self.require_proxy(plugin).and_then(|()| {
            self.chrome
                .search(
                    plugin,
                    &asked.query,
                    asked.kind.as_deref(),
                    asked.site.as_deref(),
                    asked.sort.as_deref(),
                    limit,
                )
                .map_err(err)
        });
        {
            let mut shown = self.search.lock().unwrap();
            if shown.id == id {
                shown.state["searching"] = json!(false);
                match &result {
                    Ok(found) => {
                        shown.state["results"] = found["results"].clone();
                        if let Some(total) = found.get("total") {
                            shown.state["total"] = total.clone();
                        }
                    }
                    Err(e) => shown.state["error"] = json!(e),
                }
            }
        }
        self.chrome.changed(None);
        result
    }

    /// A player command from the command line. `next`/`prev` on a cast video
    /// move through the cast queue, so the YouTube app follows.
    fn player(&self, action: PlayerAction) -> Result<Value, String> {
        let Some((generation, plugin)) = self.chrome.current() else {
            return match action {
                // The window alone.
                PlayerAction::Status => self.chrome.window(&WindowOpts::default()).map_err(err),
                _ => Err(Gone::NoPlayer.to_string()),
            };
        };
        let value = serde_json::to_value(&action).expect("serializable");
        let name = value["action"].as_str().unwrap_or_default();
        if let Some(m) = self.registry.get(&plugin).map(|p| &p.manifest)
            && !m.supports(name)
        {
            let supported: Vec<&str> = std::iter::once("status")
                .chain(m.actions.iter().map(String::as_str))
                .collect();
            return Err(format!(
                "{name} is not supported by {plugin}; supported: {}",
                supported.join(", ")
            ));
        }
        let step = match action {
            PlayerAction::Next => Some(1),
            PlayerAction::Previous => Some(-1),
            _ => None,
        };
        if let Some(step) = step
            && self.cast.owns(generation)
            && let Some(result) = self.cast.step(step)
        {
            return result;
        }
        self.chrome.action(None, value).map_err(err)
    }

    /// Runs what the user did with the mouse in the player window. The page
    /// hears of it like of any other command; only lists are answered to it.
    fn input(self: &Arc<Self>, request: &input::Request) {
        if request.payload == input::CURSOR {
            return self.chrome.touch_cursor();
        }
        let command = match input::parse(&request.payload) {
            Ok(Request::Player {
                action: PlayerAction::Status,
            }) => return self.chrome.changed(None),
            // These take a while; what is pressed meanwhile does not wait for them.
            Ok(command @ (Request::Search { .. } | Request::Open { .. })) => {
                // The user went on with the mouse.
                *self.heard.lock().unwrap() = None;
                let (router, payload) = (self.clone(), request.payload.clone());
                std::thread::spawn(move || {
                    if let Err(e) = router.handle(command) {
                        log!("input: {payload}: {e}");
                    }
                });
                return;
            }
            Ok(command) => command,
            Err(e) => return log!("input: {}: {e}", request.payload),
        };
        let list = matches!(command, Request::Player { .. }) && input::feedback(&command).is_none();
        match self.handle(command) {
            Ok(v) if list => self.chrome.answer_input(&request.context, &v),
            Ok(_) => {}
            Err(e) => {
                log!("input: {}: {e}", request.payload);
                if list {
                    self.chrome.changed(Some(json!({ "error": e })));
                }
            }
        }
    }

    /// The words heard last, while they are new.
    fn heard(&self) -> Option<String> {
        let heard = self.heard.lock().unwrap();
        let (words, at) = heard.as_ref()?;
        (at.elapsed() < HEARD).then(|| words.clone())
    }

    /// Looks at the player every few seconds, to know what was watched and how
    /// far. Never returns.
    fn watch_player(&self) {
        loop {
            std::thread::sleep(LOOK_EVERY);
            let over = {
                let mut heard = self.heard.lock().unwrap();
                heard.take_if(|(_, at)| at.elapsed() >= HEARD).is_some()
            };
            if self.look() || over {
                self.chrome.changed(None);
            }
        }
    }

    /// Whether the list of watched items changed.
    fn look(&self) -> bool {
        if self.chrome.opening() || !self.chrome.has_player() {
            return false;
        }
        let Ok(status) = self.chrome.status() else {
            return false;
        };
        // Such pages do not open by their URL (AirPlay).
        let service = status["service"]
            .as_str()
            .and_then(|s| self.registry.get(s));
        if self.chrome.opening() || service.is_none_or(|p| p.manifest.opened_by.is_some()) {
            return false;
        }
        self.recent.observe(&status, |new| self.found(new))
    }

    /// Picture of what plays: the one of the result it was opened from, else the page's.
    fn found(&self, new: bool) -> recent::Found {
        let mut found = recent::Found::default();
        // Later items of the same page are not what was opened, and the page may
        // still describe the first.
        let first = new && self.fresh.swap(false, Ordering::SeqCst);
        if first && let Some(opened) = &*self.opened.lock().unwrap() {
            let shown = self.search.lock().unwrap();
            let mut results = shown.state["results"].as_array().into_iter().flatten();
            if let Some(result) = results.find(|r| r["url"] == *opened) {
                found.image = result["image"].as_str().map(str::to_string);
                found.live = result["live"] == true;
            }
        }
        if found.image.is_none() {
            let script = format!(
                "(() => {{
                    const art = (navigator.mediaSession.metadata || {{}}).artwork || [];
                    const meta = {first} && document.querySelector('meta[property=\"og:image\"]');
                    return (art.length ? art[art.length - 1].src : meta && meta.content) || null;
                }})()"
            );
            let picture = self.chrome.eval(&script).ok();
            found.image = picture.and_then(|p| p.as_str().map(str::to_string));
        }
        found.image = found.image.filter(|url| url.starts_with("http"));
        found
    }

    /// Gives the page the state after each change, in order. Never returns.
    fn show_changes(&self, changes: &std::sync::mpsc::Receiver<Option<Value>>) {
        while let Ok(mut feedback) = changes.recv() {
            while let Ok(next) = changes.try_recv() {
                feedback = next.or(feedback);
            }
            // The page is on its way out.
            if self.chrome.opening() {
                continue;
            }
            let mut state = match self.chrome.status() {
                Ok(state) => state,
                // Its error is still told.
                Err(e) => {
                    log!("state for the page: {e:#}");
                    json!({})
                }
            };
            state["actions"] = state["service"]
                .as_str()
                .and_then(|s| self.registry.get(s))
                .map_or_else(|| json!([]), |p| json!(p.manifest.actions));
            if state["home"] == true {
                state["search"] = self.search.lock().unwrap().state.clone();
                state["opened"] = json!(*self.opened.lock().unwrap());
                state["heard"] = json!(self.heard());
                // What plays is on already.
                let mut recent = self.recent.list();
                recent.retain(|i| i["url"] != state["player"]["url"]);
                state["recent"] = json!(recent);
                let services = self.registry.plugins().iter();
                state["services"] = services
                    .filter(|p| p.manifest.search.is_some())
                    .map(|p| json!({ "name": p.name(), "options": p.search_options() }))
                    .collect();
            }
            state["feedback"] = json!(feedback);
            if let Err(e) = self.chrome.show_state(&state) {
                log!("showing the state: {e:#}");
            }
        }
    }

    /// Shows what a voice agent does as soon as it is told, and takes it away when it
    /// is over. Apart from `show_changes`, which first asks the player. Never returns.
    fn show_activity(&self, told: &std::sync::mpsc::Receiver<Vec<ActivityLine>>) {
        use std::sync::mpsc::RecvTimeoutError::{Disconnected, Timeout};
        let mut until = None;
        let mut lines = Vec::new();
        loop {
            let next = match until {
                Some(_) => told.recv_timeout(ACTIVITY_AGAIN),
                None => told.recv().map_err(|_| Disconnected),
            };
            match next {
                Ok(new) => {
                    lines = told.try_iter().last().unwrap_or(new);
                    until = activity_time(&lines).map(|time| Instant::now() + time);
                }
                Err(Timeout) if until.is_some_and(|until| Instant::now() >= until) => {
                    lines.clear();
                    until = None;
                }
                Err(Timeout) => {}
                Err(Disconnected) => return,
            }
            // A page on its way out does not take it; the next one does.
            let _ = self.chrome.show_activity(&lines);
        }
    }

    fn info(&self) -> Value {
        json!({
            "pid": std::process::id(),
            "socket": client::socket_path(),
            "log": client::log_path(),
            "player": self.chrome.summary(),
        })
    }

    /// Visits each logged-in site once a day in a hidden tab. Services end a
    /// login whose session is not used for some weeks (Amazon and Crunchyroll
    /// did, after 22 to 45 unused days, while services used meanwhile stayed
    /// logged in); a visit lets the site use the login and renew the session.
    /// Last visits are kept in `keepalive.json` across restarts. Skipped while
    /// a player is open, so playback is never disturbed.
    fn keep_logins_alive(&self) {
        if self.chrome.has_player() {
            return;
        }
        let path = crate::auth::data_dir().join("keepalive.json");
        let mut visited: BTreeMap<String, u64> = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        for plugin in self.registry.plugins() {
            if plugin.manifest.auth.is_none() {
                continue;
            }
            let sites = match self.chrome.logged_in_sites(plugin) {
                Ok(s) => s,
                Err(e) => {
                    log!("keepalive: {}: {e:#}", plugin.name());
                    continue;
                }
            };
            for (site, auth) in sites {
                let key = format!("{}/{site}", plugin.name());
                if visited
                    .get(&key)
                    .is_some_and(|t| now.saturating_sub(*t) < KEEPALIVE_EVERY.as_secs())
                {
                    continue;
                }
                if self.chrome.has_player() {
                    return;
                }
                let _use = self.use_region(plugin);
                let result = self.require_proxy(plugin).and_then(|()| {
                    self.chrome
                        .visit(plugin, &auth.cookie_url, KEEPALIVE_LINGER)
                        .map_err(err)
                });
                match result {
                    Ok(()) => {
                        log!("keepalive: visited {key} ({})", auth.cookie_url);
                        visited.insert(key, now);
                        if let Err(e) = std::fs::write(
                            &path,
                            serde_json::to_vec_pretty(&visited).expect("serializable"),
                        ) {
                            log!("keepalive: writing {}: {e}", path.display());
                        }
                    }
                    Err(e) => log!("keepalive: {key}: {e}"),
                }
            }
        }
    }

    /// Marks `plugin`'s region (if any) as used until the result is dropped.
    fn use_region(&self, plugin: &Plugin) -> Option<RegionUse> {
        let region = plugin.manifest.region.clone()?;
        *self
            .region_users
            .lock()
            .unwrap()
            .entry(region.clone())
            .or_default() += 1;
        Some(RegionUse {
            users: self.region_users.clone(),
            region,
        })
    }

    /// Fails unless `plugin`'s region (if any) has a reachable proxy. A
    /// WireGuard region's tunnel is started (or restarted when broken, e.g.
    /// after the Mac slept) and waited for until its handshake is done.
    fn require_proxy(&self, plugin: &Plugin) -> Result<(), String> {
        let config = self.proxy.lock().unwrap().clone();
        if let Some(region) = plugin.manifest.region.as_deref()
            && let Some(wg) = config.regions.get(region).and_then(|p| p.wireguard())
        {
            self.ensure_tunnel(region, (wg.port, wg.id))?;
        }
        proxy::require(plugin, &config).map_err(err)
    }

    /// What `plugin` needs before its pages load, for `Backend::open`.
    fn prepare(&self, plugin: &Plugin) -> anyhow::Result<()> {
        self.require_proxy(plugin).map_err(anyhow::Error::msg)
    }

    /// Starts `region`'s tunnel unless it runs without errors, and waits up
    /// to TUNNEL_WAIT for its handshake.
    fn ensure_tunnel(&self, region: &str, key: (u16, u64)) -> Result<(), String> {
        {
            let mut tunnels = self.tunnels.lock().unwrap();
            let healthy = tunnels.get(region).is_some_and(|t| {
                t.key == key
                    && match &t.state {
                        TunnelState::Starting => true,
                        TunnelState::Running(t) => t.status()["error"].is_null(),
                        TunnelState::Failed(_) => false,
                    }
            });
            if !healthy {
                self.start_tunnel_locked(&mut tunnels, region, key);
            }
        }
        let deadline = Instant::now() + TUNNEL_WAIT;
        loop {
            let last = {
                let tunnels = self.tunnels.lock().unwrap();
                match tunnels.get(region).map(|t| &t.state) {
                    Some(TunnelState::Running(t)) => {
                        let s = t.status();
                        if s["handshake"] == json!(true) && s["error"].is_null() {
                            return Ok(());
                        }
                        s["error"]
                            .as_str()
                            .unwrap_or("no WireGuard handshake with the server yet")
                            .to_string()
                    }
                    Some(TunnelState::Starting) => STARTING.to_string(),
                    Some(TunnelState::Failed(e)) => {
                        return Err(format!("the {region} WireGuard tunnel: {e}"));
                    }
                    None => "it was stopped".to_string(),
                }
            };
            if Instant::now() >= deadline {
                return Err(format!("the {region} WireGuard tunnel: {last}"));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Starts (or restarts) `region`'s tunnel. It starts on its own thread:
    /// reading the config from the keychain can wait for the user to allow it
    /// (macOS asks again after tvctl is rebuilt or updated), and the lock may
    /// not be held for that.
    fn start_tunnel_locked(
        &self,
        tunnels: &mut BTreeMap<String, Tunnel>,
        region: &str,
        key: (u16, u64),
    ) {
        static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        // Stop the old tunnel first: the new one takes its port.
        tunnels.remove(region);
        let generation = GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        tunnels.insert(
            region.to_string(),
            Tunnel {
                key,
                generation,
                state: TunnelState::Starting,
                idle_since: None,
            },
        );
        let (all, region, port) = (self.tunnels.clone(), region.to_string(), key.0);
        std::thread::spawn(move || {
            let state = match start_tunnel(&region, port) {
                Ok(t) => TunnelState::Running(t),
                Err(e) => {
                    log!("the {region} WireGuard tunnel did not start: {e}");
                    TunnelState::Failed(e)
                }
            };
            let mut all = all.lock().unwrap();
            if let Some(t) = all.get_mut(&region)
                && t.generation == generation
            {
                t.state = state;
            }
        });
    }

    /// Applies `config`: stops tunnels of regions that no longer use WireGuard
    /// or whose import or port changed. With `start`, starts the tunnels of
    /// WireGuard regions that have none (a new import); otherwise tunnels
    /// start when their region is used.
    fn set_proxy(&self, config: proxy::Config, start: bool) {
        {
            let mut tunnels = self.tunnels.lock().unwrap();
            let wanted: BTreeMap<&String, (u16, u64)> = config
                .regions
                .iter()
                .filter_map(|(r, p)| p.wireguard().map(|wg| (r, (wg.port, wg.id))))
                .collect();
            tunnels.retain(|r, t| wanted.get(r) == Some(&t.key));
            if start {
                for (region, key) in wanted {
                    if !tunnels.contains_key(region) {
                        self.start_tunnel_locked(&mut tunnels, region, key);
                    }
                }
            }
        }
        self.chrome
            .set_pac(proxy::pac(self.registry.plugins(), &config));
        *self.proxy.lock().unwrap() = config;
    }

    /// Stops tunnels unused for TUNNEL_IDLE, and restarts a broken tunnel
    /// while its region is used (e.g. the handshake was lost while the Mac
    /// slept with a player open).
    fn reap_tunnels(&self) {
        let player_region = self
            .chrome
            .current()
            .and_then(|(_, p)| self.registry.get(&p)?.manifest.region.clone());
        let users = self.region_users.lock().unwrap().clone();
        let mut tunnels = self.tunnels.lock().unwrap();
        let mut restart = Vec::new();
        tunnels.retain(|region, t| {
            let used =
                player_region.as_deref() == Some(region.as_str()) || users.contains_key(region);
            let (busy, broken) = match &t.state {
                TunnelState::Starting => (true, false),
                TunnelState::Running(tunnel) => {
                    let s = tunnel.status();
                    let connections = s["connections"].as_u64().unwrap_or(0);
                    (used || connections > 0, used && !s["error"].is_null())
                }
                TunnelState::Failed(_) => (used, used),
            };
            if broken {
                restart.push((region.clone(), t.key));
            }
            if busy {
                t.idle_since = None;
                return true;
            }
            let since = *t.idle_since.get_or_insert_with(Instant::now);
            if since.elapsed() < TUNNEL_IDLE {
                return true;
            }
            log!("the {region} WireGuard tunnel stopped: unused");
            false
        });
        for (region, key) in restart {
            log!("the {region} WireGuard tunnel is broken while in use; restarting it");
            self.start_tunnel_locked(&mut tunnels, &region, key);
        }
    }

    fn proxy_status(&self) -> Value {
        let config = self.proxy.lock().unwrap().clone();
        // Before the proxies are tried: a tunnel that comes up in between is
        // told as starting, not as running and refusing connections.
        let mut tunnels: BTreeMap<String, Value> = BTreeMap::new();
        for (region, t) in &*self.tunnels.lock().unwrap() {
            let (state, mut tunnel) = match &t.state {
                TunnelState::Running(t) => ("running", t.status()),
                TunnelState::Starting => ("starting", json!({ "error": STARTING })),
                TunnelState::Failed(e) => ("failed", json!({ "error": e })),
            };
            tunnel["state"] = json!(state);
            tunnels.insert(region.clone(), tunnel);
        }
        let mut v = proxy::status(self.registry.plugins(), &config);
        v["server_running"] = json!(true);
        for (region, p) in &config.regions {
            if p.wireguard().is_none() {
                continue;
            }
            let r = &mut v["regions"][region];
            let Some(tunnel) = tunnels.remove(region) else {
                // Not an error: it starts when a service that needs it is used.
                if let Some(o) = r.as_object_mut() {
                    o.remove("error");
                }
                r["reachable"] = json!(false);
                r["tunnel"] = json!({
                    "state": "stopped",
                    "note": "starts when a service that needs it is used, and stops after 5 minutes unused",
                });
                continue;
            };
            if let Some(e) = tunnel["error"].as_str() {
                r["reachable"] = json!(false);
                r["error"] = json!(e);
            }
            r["tunnel"] = tunnel;
        }
        // false: Chrome still runs with older settings; it restarts with the
        // current ones on the next `open` of a regional service, or its
        // `search`/`auth login` with no player open.
        v["chrome_uses_current"] = json!(self.chrome.pac_current());
        v
    }

    fn auth_plugin(&self, name: &str) -> Result<&Plugin, String> {
        let plugin = self
            .registry
            .get(name)
            .ok_or_else(|| format!("no plugin named {name:?}"))?;
        if plugin.manifest.auth.is_none() {
            return Err(format!("{name} does not support login"));
        }
        Ok(plugin)
    }
}

/// Runs the server until a `Shutdown` request (`tvctl server down`). Opening or
/// stopping something never starts or stops it.
pub fn run() -> Result<()> {
    let socket = client::socket_path();
    if client::is_running() {
        bail!("server already running at {}", socket.display());
    }
    // Chrome started without the keychain loses tvctl's logins.
    crate::keychain::check()?;
    let registry = Arc::new(Registry::load().context("loading plugins")?);
    let _ = std::fs::remove_file(&socket);
    let listener =
        UnixListener::bind(&socket).with_context(|| format!("binding {}", socket.display()))?;
    let (changed, changes) = std::sync::mpsc::channel();
    let (activity, told) = std::sync::mpsc::channel();
    let router = Arc::new(Router {
        registry,
        chrome: chrome::Backend::new(changed),
        duck: duck::Duck::new(duck::load()),
        cast: cast::Cast::new(cast::load()),
        airplay: airplay::Airplay::new(airplay::load()),
        proxy: Mutex::default(),
        tunnels: Arc::default(),
        region_users: Arc::default(),
        search: Mutex::default(),
        opened: Mutex::default(),
        fresh: AtomicBool::new(false),
        recent: Recent::load(&crate::auth::data_dir().join("recent.json")),
        heard: Mutex::default(),
        activity,
    });
    // Tunnels start when their region is first used.
    router.set_proxy(proxy::load(), false);
    let reaper = router.clone();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(REAP_EVERY);
            reaper.reap_tunnels();
        }
    });
    let keeper = router.clone();
    std::thread::spawn(move || {
        // A first look soon after the start catches up on missed days.
        std::thread::sleep(Duration::from_secs(2 * 60));
        loop {
            keeper.keep_logins_alive();
            std::thread::sleep(KEEPALIVE_CHECK);
        }
    });
    let (tx, inputs) = std::sync::mpsc::channel();
    router.chrome.report_input(tx);
    let input_host = router.clone();
    std::thread::spawn(move || {
        for request in inputs {
            input_host.input(&request);
        }
    });
    let state_host = router.clone();
    std::thread::spawn(move || state_host.show_changes(&changes));
    let activity_host = router.clone();
    std::thread::spawn(move || activity_host.show_activity(&told));
    let watcher = router.clone();
    std::thread::spawn(move || watcher.watch_player());
    let window_host = router.clone();
    std::thread::spawn(move || window_host.chrome.keep_window());
    let duck_host = router.clone();
    std::thread::spawn(move || duck::run(&duck_host.duck, &*duck_host));
    let cast_host = router.clone();
    std::thread::spawn(move || cast::run(&cast_host.cast, &*cast_host));
    let airplay_host = router.clone();
    std::thread::spawn(move || airplay::run(&airplay_host.airplay, &*airplay_host));
    log!(
        "tvctl server listening on {} (pid {})",
        socket.display(),
        std::process::id()
    );
    for stream in listener.incoming().flatten() {
        let router = router.clone();
        std::thread::spawn(move || handle_connection(stream, &router));
    }
    Ok(())
}

fn handle_connection(stream: UnixStream, router: &Router) {
    let mut line = String::new();
    let Ok(read) = stream.try_clone() else { return };
    if BufReader::new(read).read_line(&mut line).is_err() {
        return;
    }
    let result = match serde_json::from_str::<Request>(&line) {
        Ok(req) => router.handle(req),
        Err(e) => Err(format!("bad request: {e}")),
    };
    let mut stream = stream;
    let mut out = serde_json::to_string(&Response::from(result)).expect("serializable");
    out.push('\n');
    let _ = stream.write_all(out.as_bytes());
}
