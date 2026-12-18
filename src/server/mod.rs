//! The player server. Accepts requests on a Unix socket and drives the one
//! player window (in tvctl's Chrome), the cast receiver and ducking. Plugins
//! decide how a URL is played.

mod chrome;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::cast::{self, HostError};
use crate::client;
use crate::duck;
use crate::plugin::{Plugin, Registry};
use crate::protocol::{PlayerAction, Request, Response, Switch, WindowOpts};
use crate::proxy;

pub use chrome::Gone;

struct Router {
    registry: Arc<Registry>,
    chrome: chrome::Backend,
    duck: duck::Duck,
    cast: cast::Cast,
    proxy: Mutex<proxy::Config>,
}

fn host_error(e: anyhow::Error) -> HostError {
    match e.downcast_ref::<Gone>() {
        Some(_) => HostError::Gone,
        None => HostError::Failed(err(e)),
    }
}

impl cast::Host for Router {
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
        self.require_proxy(plugin).map_err(HostError::Failed)?;
        let action = json!({
            "action": "open",
            "url": url.as_str(),
            "start": start,
            "paused": false,
            "subtitles": null,
        });
        let window = WindowOpts {
            fullscreen: fullscreen.then_some(Switch::On),
            ..WindowOpts::default()
        };
        self.chrome
            .open(plugin, action, &window, expect)
            .map_err(host_error)
    }

    fn player(&self, token: u64, action: PlayerAction) -> Result<Value, HostError> {
        let action = serde_json::to_value(action).expect("serializable");
        self.chrome.action(Some(token), action).map_err(host_error)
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

fn err(e: anyhow::Error) -> String {
    format!("{e:#}")
}

impl Router {
    fn handle(&self, req: Request) -> Result<Value, String> {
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
                paused,
                subtitles,
                window,
            } => {
                let (plugin, url) = self.registry.for_url(&url).map_err(err)?;
                self.require_proxy(plugin)?;
                let action = json!({
                    "action": "open",
                    "url": url.as_str(),
                    "start": start,
                    "paused": paused,
                    "subtitles": subtitles,
                });
                self.chrome
                    .open(plugin, action, &window, None)
                    .map(|(_, v)| v)
                    .map_err(err)
            }
            Request::Player { action } => self.player(action),
            Request::Window { opts } => self.chrome.window(&opts).map_err(err),
            Request::Close => self.chrome.close(None).map_err(err),
            Request::Screenshot { path } => self.chrome.screenshot(&path).map_err(err),
            Request::Eval { script } => self.chrome.eval(&script).map_err(err),
            Request::AuthLogin { service, site } => {
                let plugin = self.auth_plugin(&service)?;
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
            Request::Proxy { config } => {
                self.set_proxy(config);
                Ok(self.proxy_status())
            }
            Request::ProxyStatus => Ok(self.proxy_status()),
            Request::Search {
                service,
                query,
                kind,
                site,
                limit,
            } => {
                let plugin = self
                    .registry
                    .get(&service)
                    .ok_or_else(|| format!("no plugin named {service:?}"))?;
                self.require_proxy(plugin)?;
                self.chrome
                    .search(plugin, &query, kind.as_deref(), site.as_deref(), limit)
                    .map_err(err)
            }
        }
    }

    /// A player command from the command line. `next`/`prev` on a cast video
    /// move through the cast queue, so the YouTube app follows.
    fn player(&self, action: PlayerAction) -> Result<Value, String> {
        let (generation, plugin) = self.chrome.current().ok_or(Gone::NoPlayer.to_string())?;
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

    fn info(&self) -> Value {
        json!({
            "pid": std::process::id(),
            "socket": client::socket_path(),
            "log": client::log_path(),
            "player": self.chrome.summary(),
        })
    }

    /// Fails unless `plugin`'s region (if any) has a reachable proxy.
    fn require_proxy(&self, plugin: &Plugin) -> Result<(), String> {
        let config = self.proxy.lock().unwrap().clone();
        proxy::require(plugin, &config).map_err(err)
    }

    fn set_proxy(&self, config: proxy::Config) {
        self.chrome
            .set_pac(proxy::pac(self.registry.plugins(), &config));
        *self.proxy.lock().unwrap() = config;
    }

    fn proxy_status(&self) -> Value {
        let config = self.proxy.lock().unwrap().clone();
        let mut v = proxy::status(self.registry.plugins(), &config);
        v["server_running"] = json!(true);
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
/// closing the player never starts or stops it.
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
    let router = Arc::new(Router {
        registry,
        chrome: chrome::Backend::new(),
        duck: duck::Duck::new(duck::load()),
        cast: cast::Cast::new(cast::load()),
        proxy: Mutex::default(),
    });
    router.set_proxy(proxy::load());
    let duck_host = router.clone();
    std::thread::spawn(move || duck::run(&duck_host.duck, &*duck_host));
    let cast_host = router.clone();
    std::thread::spawn(move || cast::run(&cast_host.cast, &*cast_host));
    eprintln!(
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
