//! Chrome backend: plays in one app window of the user's Google Chrome
//! (dedicated profile, so logins persist and DRM works), driven through the
//! DevTools Protocol. The window is there as long as the server runs: it shows
//! the home (`ui/home.js`) until `open` plays something in it, and again after
//! `close`. When it goes away (the user closed it, Chrome quit), `keep_window`
//! makes it again.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::activate;
use crate::auth;
use crate::blackout;
use crate::cdp::{CLOSED_EVENT, Cdp};
use crate::duck;
use crate::input;
use crate::layout::{self, Rect};
use crate::loading;
use crate::plugin::{AuthSite, LoginMode, Plugin};
use crate::protocol::{Switch, WindowOpts};
use crate::proxy;

const DEFAULT_SIZE: (f64, f64) = (960.0, 540.0);

/// A player command found nothing playing, or the player shows other content than
/// the caller expected (see `Backend::open`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Gone {
    NoPlayer,
    Replaced,
}

impl fmt::Display for Gone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Gone::NoPlayer => write!(
                f,
                "nothing is playing (play something with `tvctl open <URL>`)"
            ),
            Gone::Replaced => write!(f, "the player shows something else now"),
        }
    }
}

impl std::error::Error for Gone {}

/// What the window plays.
struct Content {
    plugin: Arc<Plugin>,
    /// `Page.addScriptToEvaluateOnNewDocument` id of the plugin's adapter.
    adapter_script: String,
    /// Identifies this content: every `open` gets a new generation.
    generation: u64,
    last_status: Value,
    /// Whether the home covers it.
    home: bool,
}

/// The player window (or a hidden tab).
struct ChromePlayer {
    target_id: String,
    session_id: String,
    /// None: the home.
    content: Mutex<Option<Content>>,
    /// Script id of the input control.
    input_script: Mutex<String>,
}

impl ChromePlayer {
    fn plugin(&self) -> Option<Arc<Plugin>> {
        let content = self.content.lock().unwrap();
        content.as_ref().map(|c| c.plugin.clone())
    }

    fn generation(&self) -> Option<u64> {
        self.content.lock().unwrap().as_ref().map(|c| c.generation)
    }
}

type Slot = Arc<Mutex<Option<Arc<ChromePlayer>>>>;

struct Instance {
    cdp: Cdp,
    chrome: PathBuf,
    profile: PathBuf,
    window: Slot,
    /// The proxy PAC script Chrome was started with (`proxy::pac`).
    pac: Option<String>,
}

impl Instance {
    fn window(&self) -> Option<Arc<ChromePlayer>> {
        self.window.lock().unwrap().clone()
    }

    fn playing(&self) -> bool {
        self.window().is_some_and(|w| w.generation().is_some())
    }
}

pub struct Backend {
    instance: Mutex<Option<Arc<Instance>>>,
    /// Why Chrome may not be started or used now, if so.
    refuse: Mutex<Option<&'static str>>,
    /// Serializes `open` and making the window.
    open_lock: Mutex<()>,
    /// Held while a target is created, so that it can be matched to its request.
    target_lock: Mutex<()>,
    /// Counts `stop`s: one during an `open` cancels it.
    stops: AtomicU64,
    /// Why the last `open` failed; the home shows it.
    home_error: Mutex<Option<String>>,
    /// Tells `keep_window` that the window may be gone.
    wake: Sender<()>,
    wakes: Mutex<Option<Receiver<()>>>,
    next_generation: AtomicU64,
    /// Tells the router that the page needs the state, with what a command did.
    changes: Sender<Option<Value>>,
    /// An `open` is in progress; it tells of its end itself.
    opening: AtomicBool,
    /// Size and position of the window when it last reported them (not in
    /// fullscreen); a new window opens there.
    last_frame: Mutex<Option<Frame>>,
    /// Whether a new window is fullscreen: as last set (kept in `window_file`).
    fullscreen: Mutex<bool>,
    /// The PAC script for the current proxy settings; Chrome gets it at launch.
    pac: Mutex<Option<String>>,
    /// Where the user's input in the player window is reported.
    inputs: Arc<Mutex<Option<Sender<input::Request>>>>,
}

/// Video area size and window position.
type Frame = ((f64, f64), (f64, f64));

fn chrome_path() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("TVCTL_CHROME") {
        return Ok(PathBuf::from(p));
    }
    let candidates = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
    ];
    candidates
        .iter()
        .map(PathBuf::from)
        .find(|p| p.exists())
        .ok_or_else(|| anyhow!("Google Chrome not found (set TVCTL_CHROME to its executable)"))
}

/// How the next window opens.
#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct SavedWindow {
    fullscreen: bool,
    frame: Option<Frame>,
}

fn window_file() -> PathBuf {
    auth::data_dir().join("window.json")
}

/// The first window ever is fullscreen.
fn load_window(path: &Path) -> SavedWindow {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(SavedWindow {
            fullscreen: true,
            frame: None,
        })
}

fn profile_dir() -> PathBuf {
    auth::data_dir().join("chrome-profile")
}

/// The PAC script the running Chrome was started with, so a server that
/// reattaches to it knows which proxies it uses.
fn pac_record() -> PathBuf {
    auth::data_dir().join("chrome-pac.js")
}

fn read_pac_record() -> Option<String> {
    std::fs::read_to_string(pac_record()).ok()
}

/// Records `pac` for the Chrome being started and returns its flags.
fn pac_args(pac: Option<&str>) -> Result<Vec<String>> {
    match pac {
        Some(p) => {
            std::fs::write(pac_record(), p).context("recording the proxy PAC")?;
            Ok(vec![proxy::pac_flag(p)])
        }
        None => {
            let _ = std::fs::remove_file(pac_record());
            Ok(Vec::new())
        }
    }
}

/// Pid of the Chrome running on tvctl's profile, from Chrome's `SingletonLock`
/// (a symlink to `<hostname>-<pid>`).
pub fn browser_pid() -> Option<i32> {
    let target = std::fs::read_link(profile_dir().join("SingletonLock")).ok()?;
    parse_singleton_lock(&target.to_string_lossy())
}

fn parse_singleton_lock(target: &str) -> Option<i32> {
    target.rsplit_once('-')?.1.parse().ok().filter(|p| *p > 0)
}

/// Whether the Chrome behind `cdp` runs with `profile` as its user data dir.
fn uses_profile(cdp: &Cdp, profile: &Path) -> bool {
    let Ok(info) = cdp.call(
        "SystemInfo.getProcessInfo",
        json!({}),
        None,
        Duration::from_secs(5),
    ) else {
        return false;
    };
    let Some(pid) = info["processInfo"].as_array().and_then(|ps| {
        ps.iter()
            .find(|p| p["type"] == "browser")
            .and_then(|p| p["id"].as_i64())
    }) else {
        return false;
    };
    let Ok(out) = Command::new("ps")
        .args(["-ww", "-o", "command=", "-p", &pid.to_string()])
        .output()
    else {
        return false;
    };
    command_uses_profile(&String::from_utf8_lossy(&out.stdout), profile)
}

/// Whether a Chrome command line has `--user-data-dir=<profile>` (exactly that
/// directory, not one whose path merely starts with it).
fn command_uses_profile(command: &str, profile: &Path) -> bool {
    let flag = format!("--user-data-dir={}", profile.display());
    command.match_indices(&flag).any(|(i, _)| {
        command[i + flag.len()..]
            .chars()
            .next()
            .is_none_or(|c| c == ' ' || c == '\n')
    })
}

fn read_devtools_port(profile: &Path) -> Option<String> {
    let s = std::fs::read_to_string(profile.join("DevToolsActivePort")).ok()?;
    let mut lines = s.lines();
    let port = lines.next()?.trim();
    let path = lines.next()?.trim();
    Some(format!("ws://127.0.0.1:{port}{path}"))
}

impl Backend {
    /// `changes` hears whenever the page must be given the state (`show_state`).
    pub fn new(changes: Sender<Option<Value>>) -> Backend {
        let saved = load_window(&window_file());
        let (wake, wakes) = std::sync::mpsc::channel();
        Backend {
            instance: Mutex::default(),
            refuse: Mutex::default(),
            open_lock: Mutex::default(),
            target_lock: Mutex::default(),
            stops: AtomicU64::new(0),
            home_error: Mutex::default(),
            wake,
            wakes: Mutex::new(Some(wakes)),
            next_generation: AtomicU64::new(0),
            changes,
            opening: AtomicBool::new(false),
            last_frame: Mutex::new(saved.frame),
            fullscreen: Mutex::new(saved.fullscreen),
            pac: Mutex::new(None),
            inputs: Arc::default(),
        }
    }

    /// Sends the user's input in the player window to `tx`.
    pub fn report_input(&self, tx: Sender<input::Request>) {
        *self.inputs.lock().unwrap() = Some(tx);
    }

    /// Hands the page the answer to its request; it may have gone by now.
    pub fn answer_input(&self, context: &Value, answer: &Value) {
        if let Some((inst, player)) = self.shown() {
            let _ = inst.cdp.call(
                "Runtime.evaluate",
                json!({ "expression": input::answer_script(answer), "contextId": context }),
                Some(&player.session_id),
                Duration::from_secs(5),
            );
        }
    }

    /// Has the page given the state soon; `feedback` is what a command did.
    pub fn changed(&self, feedback: Option<Value>) {
        let _ = self.changes.send(feedback);
    }

    pub fn opening(&self) -> bool {
        self.opening.load(Ordering::SeqCst)
    }

    /// What `tvctl status` answers.
    pub fn status(&self) -> Result<Value> {
        let (inst, player) = self.shown().context("no window")?;
        let status = match player.plugin() {
            Some(_) => run_adapter(
                &inst,
                &player,
                &json!({ "action": "status" }),
                Duration::from_secs(10),
            )?,
            None => Value::Null,
        };
        self.respond(&inst, &player, status)
    }

    /// Gives the page the state to draw.
    pub fn show_state(&self, state: &Value) -> Result<()> {
        let (inst, player) = self.shown().context("no window")?;
        let call = |method: &str, params: Value| {
            inst.cdp.call(
                method,
                params,
                Some(&player.session_id),
                Duration::from_secs(5),
            )
        };
        let tree = call("Page.getFrameTree", json!({}))?;
        // Returns the world the page script runs in.
        let world = call(
            "Page.createIsolatedWorld",
            json!({ "frameId": tree["frameTree"]["frame"]["id"], "worldName": input::WORLD }),
        )?;
        call(
            "Runtime.evaluate",
            json!({
                "expression": input::state_script(state),
                "contextId": world["executionContextId"],
            }),
        )?;
        Ok(())
    }

    /// The home no longer tells why the last `open` failed.
    pub fn forget_open_error(&self) {
        *self.home_error.lock().unwrap() = None;
    }

    /// Shows the home over what plays, or takes it away. While nothing plays the
    /// home is there anyway.
    pub fn home(&self, on: bool) -> Result<Value> {
        match self.player(None) {
            Ok((inst, player)) => {
                if let Some(c) = &mut *player.content.lock().unwrap() {
                    c.home = on;
                }
                let _ = evaluate(
                    &inst,
                    &player,
                    blackout::WAKE_SCRIPT,
                    Duration::from_secs(2),
                );
            }
            Err(gone) if !on => return Err(gone.into()),
            Err(_) => {}
        }
        self.changed(None);
        self.window(&WindowOpts::default())
    }

    /// Lets input through to the site for a while, or stops that.
    pub fn unlock(&self, on: bool) -> Result<Value> {
        let (inst, player) = self.player(None)?;
        let until = if on {
            input::deadline(input::UNLOCK)
        } else {
            0
        };
        set_input(&inst, &player, until)?;
        Ok(json!({
            "unlocked": on,
            "seconds": if on { input::UNLOCK.as_secs() } else { 0 },
        }))
    }

    /// Calls a DevTools method on the window's page (tests).
    pub fn cdp(&self, method: &str, params: Value) -> Result<Value> {
        let (inst, player) = self.window_now()?;
        inst.cdp.call(
            method,
            params,
            Some(&player.session_id),
            Duration::from_secs(10),
        )
    }

    /// Sets the PAC script for the proxy settings. A running Chrome keeps the
    /// one it started with until `ensure_pac` restarts it.
    pub fn set_pac(&self, pac: Option<String>) {
        *self.pac.lock().unwrap() = pac;
    }

    /// Whether the running Chrome uses the current proxy settings (None when
    /// tvctl's Chrome is not running).
    pub fn pac_current(&self) -> Option<bool> {
        let want = self.pac.lock().unwrap().clone();
        let guard = self.instance.lock().unwrap();
        guard
            .as_ref()
            .filter(|i| !i.cdp.is_closed())
            .map(|i| i.pac == want)
    }

    /// Makes sure Chrome runs with the current proxy settings, restarting it
    /// if it started with others. What plays is stopped for that only with
    /// `stop_player` (an `open` replaces it anyway); otherwise the restart is
    /// refused while something plays.
    fn ensure_pac(&self, stop_player: bool) -> Result<()> {
        let inst = self.instance()?;
        let want = self.pac.lock().unwrap().clone();
        if inst.pac == want {
            return Ok(());
        }
        if inst.playing() && !stop_player {
            bail!(
                "the proxy settings changed since tvctl's Chrome started; stop the player \
                 (`tvctl stop`) so Chrome restarts with them"
            );
        }
        self.restart(&inst)?;
        Ok(())
    }

    /// Quits `inst` (forgetting its window) and starts Chrome anew. A Chrome
    /// that does not quit on `Browser.close` is killed.
    fn restart(&self, inst: &Arc<Instance>) -> Result<Arc<Instance>> {
        let mut guard = self.instance.lock().unwrap();
        if guard.as_ref().is_some_and(|i| Arc::ptr_eq(i, inst)) {
            *guard = None;
        }
        *inst.window.lock().unwrap() = None;
        let _ = inst
            .cdp
            .call("Browser.close", json!({}), None, Duration::from_secs(5));
        // Keep the instance lock until Chrome is gone: a Chrome started on the
        // profile meanwhile would hand its window to the exiting one.
        end_chrome(&inst.profile)?;
        drop(guard);
        self.instance()
    }

    /// Returns the running Chrome, launching (or reattaching to) it if needed.
    fn instance(&self) -> Result<Arc<Instance>> {
        let mut guard = self.instance.lock().unwrap();
        if let Some(why) = *self.refuse.lock().unwrap() {
            bail!("{why}");
        }
        if let Some(inst) = guard.as_ref().filter(|i| !i.cdp.is_closed()) {
            return Ok(inst.clone());
        }
        let inst = Arc::new(self.launch()?);
        self.watch_events(&inst);
        *guard = Some(inst.clone());
        Ok(inst)
    }

    fn launch(&self) -> Result<Instance> {
        let chrome = chrome_path()?;
        let profile = profile_dir();
        std::fs::create_dir_all(&profile).context("creating Chrome profile directory")?;

        // Reuse a Chrome left running with this profile (e.g. after a server restart).
        // The port file alone does not prove that: in a copied profile it names
        // the original's Chrome, which this server must not drive or close.
        let (cdp, pac, reused) = match read_devtools_port(&profile)
            .and_then(|url| Cdp::connect(&url).ok())
            .filter(|cdp| {
                let ours = uses_profile(cdp, &profile);
                if !ours {
                    log!("chrome: the DevTools port in {} belongs to another Chrome; starting a new one", profile.display());
                }
                ours
            }) {
            Some(cdp) => (cdp, read_pac_record(), true),
            None => {
                // One that is still quitting would take the new one's place.
                if browser_pid().is_some_and(pid_alive) {
                    wait_profile_unlocked(&profile)?;
                }
                let _ = std::fs::remove_file(profile.join("DevToolsActivePort"));
                let pac = self.pac.lock().unwrap().clone();
                let pac_flags = pac_args(pac.as_deref())?;
                let mut args: Vec<&str> = pac_flags.iter().map(String::as_str).collect();
                args.extend([
                    "--remote-debugging-port=0",
                    // The debugging port sets navigator.webdriver, and YouTube
                    // then serves empty captions (clearing it from the page is
                    // not enough). --test-type keeps Chrome from warning about
                    // the flag (it is also passed when opening a window; see
                    // `try_new_window`).
                    "--disable-blink-features=AutomationControlled",
                    "--test-type",
                    "--no-startup-window",
                    "--no-first-run",
                    "--no-default-browser-check",
                    "--autoplay-policy=no-user-gesture-required",
                ]);
                spawn_chrome(&chrome, &profile, &args).map(reap)?;
                let deadline = Instant::now() + Duration::from_secs(20);
                let cdp = loop {
                    if let Some(url) = read_devtools_port(&profile)
                        && let Ok(cdp) = Cdp::connect(&url)
                    {
                        break cdp;
                    }
                    if Instant::now() > deadline {
                        bail!(
                            "Chrome did not open a DevTools port (is another Chrome using {}?)",
                            profile.display()
                        );
                    }
                    std::thread::sleep(Duration::from_millis(100));
                };
                (cdp, pac, false)
            }
        };
        cdp.call(
            "Target.setDiscoverTargets",
            json!({ "discover": true }),
            None,
            Duration::from_secs(5),
        )?;
        if reused {
            // Windows of the server before this one; this one makes its own.
            let targets = cdp.call("Target.getTargets", json!({}), None, Duration::from_secs(5))?;
            for t in targets["targetInfos"].as_array().into_iter().flatten() {
                if t["type"] == "page" {
                    let _ = cdp.call(
                        "Target.closeTarget",
                        json!({ "targetId": t["targetId"] }),
                        None,
                        Duration::from_secs(5),
                    );
                }
            }
        }
        Ok(Instance {
            cdp,
            chrome,
            profile,
            window: Arc::default(),
            pac,
        })
    }

    /// Forgets the window when it is closed or Chrome exits, and has it made again.
    fn watch_events(&self, inst: &Arc<Instance>) {
        let events = inst.cdp.subscribe();
        let slot = inst.window.clone();
        let wake = self.wake.clone();
        let inputs = self.inputs.clone();
        std::thread::spawn(move || {
            for ev in events {
                match ev["method"].as_str() {
                    Some("Runtime.bindingCalled") if ev["params"]["name"] == input::BINDING => {
                        let ours = slot
                            .lock()
                            .unwrap()
                            .as_ref()
                            .is_some_and(|p| ev["sessionId"] == p.session_id.as_str());
                        if ours
                            && let Some(payload) = ev["params"]["payload"].as_str()
                            && let Some(tx) = &*inputs.lock().unwrap()
                        {
                            let _ = tx.send(input::Request {
                                payload: payload.to_string(),
                                context: ev["params"]["executionContextId"].clone(),
                            });
                        }
                    }
                    Some("Target.targetDestroyed") => {
                        let target = ev["params"]["targetId"].as_str().unwrap_or_default();
                        let mut guard = slot.lock().unwrap();
                        let closed = guard.as_ref().is_some_and(|p| p.target_id == target);
                        if closed {
                            *guard = None;
                        }
                        drop(guard);
                        if closed {
                            let _ = wake.send(());
                        }
                    }
                    Some(CLOSED_EVENT) => {
                        *slot.lock().unwrap() = None;
                        let _ = wake.send(());
                        break;
                    }
                    _ => {}
                }
            }
        });
    }

    /// The window, if there is one now.
    fn shown(&self) -> Option<(Arc<Instance>, Arc<ChromePlayer>)> {
        let inst = self.instance.lock().unwrap().clone()?;
        let window = inst.window()?;
        Some((inst, window))
    }

    /// The window; waits for it while it is being made, but not for the rest of
    /// an `open` that makes it.
    fn window_now(&self) -> Result<(Arc<Instance>, Arc<ChromePlayer>)> {
        loop {
            if let Some(shown) = self.shown() {
                return Ok(shown);
            }
            if let Ok(_open) = self.open_lock.try_lock() {
                return self.ensure_window();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The window, if it plays content `expect` (any content when None).
    fn player(&self, expect: Option<u64>) -> Result<(Arc<Instance>, Arc<ChromePlayer>), Gone> {
        let (inst, p) = self.shown().ok_or(Gone::NoPlayer)?;
        let generation = p.generation().ok_or(Gone::NoPlayer)?;
        if expect.is_some_and(|g| g != generation) {
            return Err(Gone::Replaced);
        }
        Ok((inst, p))
    }

    /// Makes the window, and makes it again whenever it is gone. Never returns.
    pub fn keep_window(&self) {
        let Some(wakes) = self.wakes.lock().unwrap().take() else {
            return;
        };
        let mut wait = Duration::from_secs(1);
        loop {
            // Refused: the one who refuses wakes this up afterwards.
            if self.refuse.lock().unwrap().is_none()
                && let Err(e) = self.window_now()
            {
                log!("chrome: opening the window: {e:#}");
                std::thread::sleep(wait);
                wait = (wait * 2).min(Duration::from_secs(60));
                continue;
            }
            wait = Duration::from_secs(1);
            if wakes.recv().is_err() {
                return;
            }
            // A quitting Chrome closes its windows first; let it finish.
            std::thread::sleep(Duration::from_millis(300));
        }
    }

    /// The content generation and plugin name of the player, if any.
    pub fn current(&self) -> Option<(u64, String)> {
        let (_, p) = self.player(None).ok()?;
        let content = p.content.lock().unwrap();
        let c = content.as_ref()?;
        Some((c.generation, c.plugin.name().to_string()))
    }

    pub fn has_player(&self) -> bool {
        self.player(None).is_ok()
    }

    /// Opens a new Chrome window for `url` and returns the Chrome it opened in
    /// with its page target id.
    ///
    /// The window is opened by starting Chrome again on the profile, which
    /// hands the URL to the running Chrome. A running Chrome has been seen to
    /// take the URL and open nothing (until restarted), so when no window
    /// appears, the state is logged and, unless something plays, Chrome
    /// is restarted and the window opened once more.
    fn new_window(
        &self,
        inst: Arc<Instance>,
        url: &str,
        app: bool,
    ) -> Result<(Arc<Instance>, String)> {
        match self.try_new_window(&inst, url, app) {
            Ok(target) => Ok((inst, target)),
            Err(e) if !inst.playing() && !inst.cdp.is_closed() => {
                log!("chrome: {e:#}; restarting Chrome and trying again");
                let inst = self.restart(&inst)?;
                let target = self.try_new_window(&inst, url, app)?;
                Ok((inst, target))
            }
            Err(e) => Err(e),
        }
    }

    fn try_new_window(&self, inst: &Instance, url: &str, app: bool) -> Result<String> {
        let _target = self.target_lock.lock().unwrap();
        // Starting Chrome for the window would start another one now.
        if let Some(why) = *self.refuse.lock().unwrap() {
            bail!("{why}");
        }
        let events = inst.cdp.subscribe();
        let window_arg = if app {
            format!("--app={url}")
        } else {
            "--new-window".to_string()
        };
        // The running Chrome decides whether to show its startup infobars from
        // this command line, not its own: without --test-type here, the first
        // window after Chrome starts shows the warning about
        // --disable-blink-features.
        let mut args = vec![window_arg.as_str(), "--test-type"];
        if !app {
            args.push(url);
        }
        let mut relay = spawn_chrome(&inst.chrome, &inst.profile, &args)?;
        let created = wait_event(&events, Duration::from_secs(15), |ev| {
            (ev["method"] == "Target.targetCreated" && ev["params"]["targetInfo"]["type"] == "page")
                .then(|| {
                    ev["params"]["targetInfo"]["targetId"]
                        .as_str()
                        .map(String::from)
                })
                .flatten()
        });
        if created.is_err() {
            log_no_window(inst, &mut relay);
            // With the running Chrome gone, the relay became the profile's Chrome
            // itself, one that tvctl cannot drive.
            if matches!(relay.try_wait(), Ok(None)) {
                let pid = relay.id();
                let _ = Command::new("kill").arg(pid.to_string()).status();
                if browser_pid() == i32::try_from(pid).ok() {
                    reap(relay);
                    end_chrome(&inst.profile)?;
                    return created.context("Chrome did not open a window");
                }
            }
        }
        reap(relay);
        created.context("Chrome did not open a window")
    }

    /// Plays `action.url` in the window, replacing what it showed, and runs the
    /// adapter's `open`. Returns the new content's generation with the response;
    /// player commands given that generation fail with `Gone::Replaced` once
    /// something else is opened. With `expect`, it only replaces content
    /// `expect` (checked under the open lock, so a concurrent `open` cannot be
    /// overwritten).
    ///
    /// `prepare` is what the content needs first and can take long (a VPN
    /// tunnel). It runs with the loading cover on screen; when it fails, what
    /// played goes on. Any other failure leads to the home, which shows it.
    pub fn open(
        &self,
        plugin: &Plugin,
        action: Value,
        opts: &WindowOpts,
        expect: Option<u64>,
        prepare: impl FnOnce() -> Result<()>,
    ) -> Result<(u64, Value)> {
        let stops = self.stops.load(Ordering::SeqCst);
        let _open = self.open_lock.lock().unwrap();
        if expect.is_some() {
            self.player(expect)?;
        }
        let generation = self.next_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let stopped = || self.stops.load(Ordering::SeqCst) != stops;
        self.opening.store(true, Ordering::SeqCst);
        let result = self
            .open_inner(generation, plugin, action, opts, prepare, &stopped)
            .map_err(|e| {
                if stopped() {
                    anyhow!("stopped while opening")
                } else {
                    e
                }
            });
        *self.home_error.lock().unwrap() = result
            .as_ref()
            .err()
            // Closing the window is no failure to tell about.
            .filter(|_| !stopped() && self.shown().is_some())
            .map(|e| format!("{e:#}"));
        if result.is_err()
            && let Some((inst, window)) = self.shown()
            && window.generation().is_none_or(|g| g == generation)
        {
            self.show_home(&inst, &window);
        }
        self.opening.store(false, Ordering::SeqCst);
        self.changed(None);
        result.map(|v| (generation, v))
    }

    fn open_inner(
        &self,
        generation: u64,
        plugin: &Plugin,
        action: Value,
        opts: &WindowOpts,
        prepare: impl FnOnce() -> Result<()>,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Value> {
        let regional = plugin.manifest.region.is_some();
        let url = action["url"].as_str().unwrap_or_default().to_string();
        let plugin = Arc::new(plugin.clone());
        let (inst, window) = self.ensure_window()?;
        let wait = if regional {
            loading::Wait::Vpn
        } else {
            loading::Wait::Page
        };
        show_loading(&inst, &window, wait);
        // It comes to the front at once, with the cover.
        focus(&inst, &window);
        if let Err(e) = prepare() {
            let _ = evaluate(&inst, &window, loading::HIDE_SCRIPT, Duration::from_secs(2));
            return Err(e);
        }
        if regional {
            // May restart Chrome, which closes the window.
            self.ensure_pac(true)?;
        }
        let (inst, window) = self.ensure_window()?;
        if stopped() {
            bail!("stopped");
        }
        let adapter_script = add_adapter(&inst, &window.session_id, &plugin)?;
        let old = window.content.lock().unwrap().replace(Content {
            plugin,
            adapter_script,
            generation,
            last_status: Value::Null,
            home: false,
        });
        let from_home = old.is_none();
        if let Some(old) = old {
            remove_script(&inst, &window, &old.adapter_script);
        }
        set_input(&inst, &window, 0)?;
        show_loading(&inst, &window, loading::Wait::Page);
        navigate(&inst, &window, &url)?;
        apply_window_opts(&inst, &window, opts)?;
        focus(&inst, &window);

        // Plugins may ask to be navigated elsewhere first (e.g. to a canonical URL).
        let mut result = Value::Null;
        for _ in 0..3 {
            wait_loaded(&inst, &window)?;
            result = run_adapter(&inst, &window, &action, Duration::from_secs(40))?;
            match result.get("navigate").and_then(Value::as_str) {
                Some(next) if !stopped() => navigate(&inst, &window, next)?,
                _ => break,
            }
        }
        if stopped() {
            bail!("stopped");
        }
        if from_home {
            // Going back must not lead to the empty page of the home.
            forget_history(&inst, &window);
        }
        let _ = evaluate(&inst, &window, loading::HIDE_SCRIPT, Duration::from_secs(5));
        self.respond(&inst, &window, result)
    }

    /// The window, made with the home if there is none. Callers hold `open_lock`.
    fn ensure_window(&self) -> Result<(Arc<Instance>, Arc<ChromePlayer>)> {
        let inst = self.instance()?;
        if let Some(window) = inst.window() {
            return Ok((inst, window));
        }
        // Chrome may have been restarted to open it.
        let (inst, window) = self.create_window(inst)?;
        // Where the last window was.
        let last = *self.last_frame.lock().unwrap();
        let fullscreen = *self.fullscreen.lock().unwrap();
        let (size, position) = last.unzip();
        let opts = WindowOpts {
            size: size.or(Some(DEFAULT_SIZE)),
            position,
            layout: position.is_none().then_some(layout::Layout::Center),
            fullscreen: fullscreen.then_some(Switch::On),
        };
        apply_window_opts(&inst, &window, &opts)?;
        focus(&inst, &window);
        if fullscreen {
            keep_fullscreen(&inst, &window)?;
        }
        *inst.window.lock().unwrap() = Some(window.clone());
        self.show_home(&inst, &window);
        // Closed before anyone watched for it.
        inst.window()
            .map(|w| (inst, w))
            .context("the window was closed")
    }

    /// Shows the home. A window that cannot is closed; `keep_window` makes
    /// another one.
    fn show_home(&self, inst: &Instance, window: &ChromePlayer) {
        let old = window.content.lock().unwrap().take();
        if let Some(old) = old {
            remove_script(inst, window, &old.adapter_script);
        }
        let shown =
            set_input(inst, window, 0).and_then(|()| navigate(inst, window, &input::home_url()));
        match shown {
            Ok(()) => {
                forget_history(inst, window);
                self.changed(None);
            }
            Err(e) => {
                log!("chrome: showing the home: {e:#}");
                close_tab(inst, window);
                let mut slot = inst.window.lock().unwrap();
                if slot
                    .as_ref()
                    .is_some_and(|w| w.target_id == window.target_id)
                {
                    *slot = None;
                }
                drop(slot);
                let _ = self.wake.send(());
            }
        }
    }

    /// Opens the window. Returns the Chrome it opened in (see `new_window`) with
    /// it; it does not show the home yet.
    fn create_window(&self, inst: Arc<Instance>) -> Result<(Arc<Instance>, Arc<ChromePlayer>)> {
        let (inst_arc, target_id) = self.new_window(inst, &input::home_url(), true)?;
        let inst = &*inst_arc;
        let attached = inst.cdp.call(
            "Target.attachToTarget",
            json!({ "targetId": target_id, "flatten": true }),
            None,
            Duration::from_secs(10),
        )?;
        let session_id = attached["sessionId"]
            .as_str()
            .context("no session id")?
            .to_string();
        // Scripts to evaluate on new documents only run while the Page domain is
        // enabled.
        inst.cdp.call(
            "Page.enable",
            json!({}),
            Some(&session_id),
            Duration::from_secs(5),
        )?;
        // The ducking hook, in every frame (`tvctl duck`).
        inst.cdp.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": duck::PAGE_SCRIPT }),
            Some(&session_id),
            Duration::from_secs(5),
        )?;
        // Hide an idle mouse cursor only in fullscreen (including embedded players).
        inst.cdp.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": include_str!("../cursor.js") }),
            Some(&session_id),
            Duration::from_secs(5),
        )?;
        // Black after a while paused or ended (main frame only; the script checks).
        inst.cdp.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": blackout::page_script() }),
            Some(&session_id),
            Duration::from_secs(5),
        )?;
        // The loading cover, until the page plays.
        inst.cdp.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": loading::PAGE_SCRIPT }),
            Some(&session_id),
            Duration::from_secs(5),
        )?;
        // Last, so that the scripts above see mouse movement before it is taken.
        // Bindings reach the script's world only with the Runtime domain on.
        inst.cdp.call(
            "Runtime.enable",
            json!({}),
            Some(&session_id),
            Duration::from_secs(5),
        )?;
        inst.cdp.call(
            "Runtime.addBinding",
            json!({ "name": input::BINDING, "executionContextName": input::WORLD }),
            Some(&session_id),
            Duration::from_secs(5),
        )?;
        let input_script = add_input(inst, &session_id, 0)?;
        let player = Arc::new(ChromePlayer {
            target_id,
            session_id,
            input_script: Mutex::new(input_script),
            content: Mutex::default(),
        });
        Ok((inst_arc, player))
    }

    /// Holds the open lock for operations on content `expect`, so the check and
    /// the operation cannot interleave with an `open` that replaces it.
    fn guard_for(&self, expect: Option<u64>) -> Option<std::sync::MutexGuard<'_, ()>> {
        expect.map(|_| self.open_lock.lock().unwrap())
    }

    /// Runs a player action on content `expect` (any content when None).
    pub fn action(&self, expect: Option<u64>, action: Value) -> Result<Value> {
        let _guard = self.guard_for(expect);
        let (inst, player) = self.player(expect)?;
        let result = run_adapter(&inst, &player, &action, Duration::from_secs(20))?;
        self.respond(&inst, &player, result)
    }

    pub fn window(&self, opts: &WindowOpts) -> Result<Value> {
        let (inst, player) = self.window_now()?;
        let mut applied = opts.clone();
        let last = *self.last_frame.lock().unwrap();
        if let (Some(sw), Some((size, position))) = (opts.fullscreen, last)
            && !opts.changes_geometry()
            && geometry(&inst, &player)?.bounds["windowState"] == "fullscreen"
            && !sw.resolve(true)
        {
            // Chrome may leave fullscreen to another place than the window had.
            applied = WindowOpts {
                size: Some(size),
                position: Some(position),
                ..WindowOpts::default()
            };
        }
        if let Some(on) = apply_window_opts(&inst, &player, &applied)? {
            self.save_window(|w| w.fullscreen = on);
        }
        // Entering fullscreen means watching, and the idle cursor hides only
        // while Chrome is active.
        if opts.fullscreen.is_some() {
            focus(&inst, &player);
        }
        self.status()
    }

    /// Changes how the next window opens, now and after a restart.
    fn save_window(&self, change: impl FnOnce(&mut SavedWindow)) {
        let mut frame = self.last_frame.lock().unwrap();
        let mut fullscreen = self.fullscreen.lock().unwrap();
        let mut saved = SavedWindow {
            fullscreen: *fullscreen,
            frame: *frame,
        };
        change(&mut saved);
        (*fullscreen, *frame) = (saved.fullscreen, saved.frame);
        let json = serde_json::to_string(&saved).expect("serializable");
        if let Err(e) = std::fs::write(window_file(), json) {
            log!("chrome: saving the window state: {e}");
        }
    }

    /// Ends playback of content `expect` (whatever plays or opens when None) and
    /// shows the home.
    pub fn close(&self, expect: Option<u64>) -> Result<Value> {
        let _guard = self.guard_for(expect);
        if expect.is_none() {
            self.stops.fetch_add(1, Ordering::SeqCst);
        }
        match self.player(expect) {
            Ok((inst, window)) => {
                *self.home_error.lock().unwrap() = None;
                self.show_home(&inst, &window);
            }
            // Nothing to end.
            Err(Gone::NoPlayer) if expect.is_none() => {}
            Err(gone) => return Err(gone.into()),
        }
        Ok(json!({ "stopped": true }))
    }

    /// Runs a script in the player page, ignoring failures (e.g. a page that is
    /// navigating).
    pub fn run_in_player(&self, script: &str) {
        let Ok((inst, player)) = self.player(None) else {
            return;
        };
        if let Err(e) = evaluate(&inst, &player, script, Duration::from_secs(2)) {
            log!("chrome player script failed: {e:#}");
        }
    }

    /// Evaluates a script in the window's page and returns its (awaited) value.
    pub fn eval(&self, script: &str) -> Result<Value> {
        let (inst, player) = self.window_now()?;
        evaluate(&inst, &player, script, Duration::from_secs(30))
    }

    /// Captures the page (works even when the window is covered).
    pub fn screenshot(&self, path: &str) -> Result<Value> {
        use base64::Engine;
        let (inst, player) = self.window_now()?;
        let shot = inst.cdp.call(
            "Page.captureScreenshot",
            json!({ "format": "png" }),
            Some(&player.session_id),
            Duration::from_secs(10),
        )?;
        let png = base64::engine::general_purpose::STANDARD
            .decode(shot["data"].as_str().unwrap_or_default())
            .context("decoding screenshot")?;
        std::fs::write(path, &png).with_context(|| format!("writing {path}"))?;
        Ok(json!({ "path": path, "bytes": png.len() }))
    }

    /// Service and title of the player (from its last response), if any.
    pub fn summary(&self) -> Value {
        let Ok((_, p)) = self.player(None) else {
            return Value::Null;
        };
        let content = p.content.lock().unwrap();
        let Some(c) = &*content else {
            return Value::Null;
        };
        json!({ "service": c.plugin.name(), "title": c.last_status.get("title") })
    }

    /// Closes Chrome for good.
    pub fn shutdown(&self) {
        *self.refuse.lock().unwrap() = Some("the server is stopping");
        // Not while a window is being opened: that would start Chrome again.
        let _target = self.target_lock.lock().unwrap();
        if let Some(inst) = self.instance.lock().unwrap().take() {
            let _ = inst
                .cdp
                .call("Browser.close", json!({}), None, Duration::from_secs(5));
        }
    }

    /// Opens the plugin's login page in a normal Chrome window and blocks until the
    /// user closes that window; then checks the login state.
    pub fn login(&self, plugin: &Plugin, site: Option<&str>) -> Result<Value> {
        let auth_cfg = plugin
            .manifest
            .auth
            .as_ref()
            .ok_or_else(|| anyhow!("{} has no login", plugin.name()))?;
        let login_url = auth_cfg
            .site(site)
            .with_context(|| format!("{} login", plugin.name()))?
            .login_url;
        if auth_cfg.login_mode == LoginMode::Plain {
            self.plain_login(&login_url)?;
            return self.login_status(plugin);
        }
        if plugin.manifest.region.is_some() {
            self.ensure_pac(false)?;
        }
        let inst = self.instance()?;
        let (inst, target) = self.new_window(inst, &login_url, false)?;
        // The user closes the window much later than this subscription.
        let events = inst.cdp.subscribe();
        let _ = wait_event(&events, Duration::from_secs(30 * 60), |ev| {
            let closed = ev["method"] == CLOSED_EVENT
                || (ev["method"] == "Target.targetDestroyed"
                    && ev["params"]["targetId"] == target.as_str());
            closed.then_some(())
        });
        self.login_status(plugin)
    }

    /// Runs Chrome on the profile without a DevTools connection until the user
    /// quits it. The controlled Chrome has to stop first (one Chrome per profile).
    fn plain_login(&self, url: &str) -> Result<()> {
        {
            // Not while a window is being opened: that would start Chrome again.
            let _target = self.target_lock.lock().unwrap();
            let mut guard = self.instance.lock().unwrap();
            let mut refuse = self.refuse.lock().unwrap();
            if let Some(why) = *refuse {
                bail!("{why}");
            }
            if guard.as_ref().is_some_and(|i| i.playing()) {
                bail!("stop the player first (`tvctl stop`; login needs to restart Chrome)");
            }
            *refuse = Some("a login window is open; quit that Chrome (Cmd+Q) when done");
            if let Some(inst) = guard.take() {
                let _ = inst
                    .cdp
                    .call("Browser.close", json!({}), None, Duration::from_secs(5));
            }
        }
        let result = self.run_plain_login(url);
        *self.refuse.lock().unwrap() = None;
        let _ = self.wake.send(());
        result
    }

    fn run_plain_login(&self, url: &str) -> Result<()> {
        let chrome = chrome_path()?;
        let profile = profile_dir();
        std::fs::create_dir_all(&profile)?;
        wait_profile_unlocked(&profile)?;
        let _ = std::fs::remove_file(profile.join("DevToolsActivePort"));
        // With the proxies, so regional services can be signed in to.
        let pac = self.pac.lock().unwrap().clone();
        let pac_flags = pac_args(pac.as_deref())?;
        let mut args: Vec<&str> = pac_flags.iter().map(String::as_str).collect();
        args.extend([
            "--no-first-run",
            "--no-default-browser-check",
            "--new-window",
            url,
        ]);
        let mut child = spawn_chrome(&chrome, &profile, &args)?;
        log!("login: waiting for the user to quit Chrome");
        child.wait().context("waiting for Chrome")?;
        wait_profile_unlocked(&profile)
    }

    /// Checks the login cookies of a plugin in the Chrome profile.
    pub fn login_status(&self, plugin: &Plugin) -> Result<Value> {
        let auth_cfg = plugin
            .manifest
            .auth
            .as_ref()
            .ok_or_else(|| anyhow!("{} has no login", plugin.name()))?;
        let inst = self.instance()?;
        let cookies = inst.cdp.call(
            "Storage.getCookies",
            json!({}),
            None,
            Duration::from_secs(10),
        )?;
        let list = cookies["cookies"].as_array().cloned().unwrap_or_default();
        let mut sites = serde_json::Map::new();
        for (name, site) in auth_cfg.all_sites() {
            sites.insert(name, Value::Bool(has_login_cookie(&list, &site)?));
        }
        // A service with several sites counts as logged in when any site is.
        let logged_in = sites.values().any(|v| v == &Value::Bool(true));
        let mut out = json!({ "service": plugin.name(), "logged_in": logged_in });
        if sites.len() > 1 {
            out["sites"] = Value::Object(sites);
        }
        Ok(out)
    }

    /// Searches a service: loads its search page in a hidden tab (no window, the
    /// player is untouched), runs the plugin's `search.js`, and closes the tab.
    pub fn search(
        &self,
        plugin: &Plugin,
        query: &str,
        kind: Option<&str>,
        site: Option<&str>,
        sort: Option<&str>,
        limit: usize,
    ) -> Result<Value> {
        let search = plugin
            .manifest
            .search
            .as_ref()
            .ok_or_else(|| anyhow!("{} has no search", plugin.name()))?;
        let script = plugin
            .file(crate::plugin::SEARCH_SCRIPT)
            .context("plugin has no search.js")?;
        let sort = search.check_sort(sort)?;
        let url = search.page_url(query, kind, site, sort)?;
        if plugin.manifest.region.is_some() {
            self.ensure_pac(false)?;
        }
        let inst = self.instance()?;
        let tab = self.hidden_tab(&inst)?;
        let result = (|| {
            let expr = format!(
                "(async (limit, kind, sort) => {{\n{script}\n}})({limit}, {}, {})",
                json!(kind),
                json!(sort)
            );
            // A script may ask to load another page and run again (e.g. after
            // picking a profile), like the adapter's `open`.
            let mut next = url.clone();
            for _ in 0..3 {
                navigate(&inst, &tab, &next)?;
                wait_loaded(&inst, &tab)?;
                let result = evaluate(&inst, &tab, &expr, Duration::from_secs(45))?;
                match result.get("navigate").and_then(Value::as_str) {
                    Some(u) => next = u.to_string(),
                    None => return Ok(result),
                }
            }
            bail!("search page kept redirecting")
        })();
        close_tab(&inst, &tab);
        Ok(search_output(plugin.name(), query, result?))
    }

    /// The sites of `plugin` whose login cookies are in the profile.
    pub fn logged_in_sites(&self, plugin: &Plugin) -> Result<Vec<(String, AuthSite)>> {
        let Some(auth_cfg) = plugin.manifest.auth.as_ref() else {
            return Ok(Vec::new());
        };
        let inst = self.instance()?;
        let cookies = inst.cdp.call(
            "Storage.getCookies",
            json!({}),
            None,
            Duration::from_secs(10),
        )?;
        let list = cookies["cookies"].as_array().cloned().unwrap_or_default();
        let mut out = Vec::new();
        for (name, site) in auth_cfg.all_sites() {
            if has_login_cookie(&list, &site)? {
                out.push((name, site));
            }
        }
        Ok(out)
    }

    /// Loads `url` in a hidden tab and lets its scripts run for `linger`, so the
    /// service sees the login in use (its web app refreshes its tokens), then
    /// closes the tab. The player is untouched.
    pub fn visit(&self, plugin: &Plugin, url: &str, linger: Duration) -> Result<()> {
        if plugin.manifest.region.is_some() {
            self.ensure_pac(false)?;
        }
        let inst = self.instance()?;
        let tab = self.hidden_tab(&inst)?;
        let result = (|| {
            navigate(&inst, &tab, url)?;
            wait_loaded(&inst, &tab)?;
            std::thread::sleep(linger);
            Ok(())
        })();
        close_tab(&inst, &tab);
        result
    }

    /// Opens an invisible tab (no window; the player is untouched).
    fn hidden_tab(&self, inst: &Instance) -> Result<ChromePlayer> {
        let _target = self.target_lock.lock().unwrap();
        // A hidden target has no UI at all; Chrome allows it only in some debugging
        // setups, so fall back to a minimized background window.
        let created = inst
            .cdp
            .call(
                "Target.createTarget",
                json!({ "url": "about:blank", "hidden": true }),
                None,
                Duration::from_secs(10),
            )
            .or_else(|_| {
                inst.cdp.call(
                    "Target.createTarget",
                    json!({
                        "url": "about:blank",
                        "newWindow": true,
                        "background": true,
                        "windowState": "minimized",
                    }),
                    None,
                    Duration::from_secs(10),
                )
            })?;
        let target_id = created["targetId"]
            .as_str()
            .context("no target id")?
            .to_string();
        let tab = (|| -> Result<ChromePlayer> {
            let attached = inst.cdp.call(
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
                None,
                Duration::from_secs(10),
            )?;
            let tab = ChromePlayer {
                input_script: Mutex::default(),
                target_id: target_id.clone(),
                session_id: attached["sessionId"]
                    .as_str()
                    .context("no session id")?
                    .to_string(),
                content: Mutex::default(),
            };
            // A hidden tab is never visible: keep timers and rendering running.
            let _ = inst.cdp.call(
                "Emulation.setFocusEmulationEnabled",
                json!({ "enabled": true }),
                Some(&tab.session_id),
                Duration::from_secs(5),
            );
            Ok(tab)
        })();
        if tab.is_err() {
            let _ = inst.cdp.call(
                "Target.closeTarget",
                json!({ "targetId": target_id }),
                None,
                Duration::from_secs(5),
            );
        }
        tab
    }

    /// The answer to a command: what plays (nulls at the home) and the window.
    fn respond(&self, inst: &Instance, player: &ChromePlayer, result: Value) -> Result<Value> {
        let mut home = true;
        let service = player.content.lock().unwrap().as_mut().map(|c| {
            home = c.home;
            if result.is_object() {
                c.last_status = result.clone();
            }
            c.plugin.name().to_string()
        });
        let window = window_info(inst, player)?;
        // On its way into fullscreen the window has sizes that are not its own.
        if window["fullscreen"] == false
            && !*self.fullscreen.lock().unwrap()
            && let (Some(w), Some(h), Some(x), Some(y)) = (
                window["size"]["width"].as_f64(),
                window["size"]["height"].as_f64(),
                window["position"]["x"].as_f64(),
                window["position"]["y"].as_f64(),
            )
        {
            let frame = Some(((w, h), (x, y)));
            if *self.last_frame.lock().unwrap() != frame {
                self.save_window(|w| w.frame = frame);
            }
        }
        let mut answer = json!({
            "home": home,
            "service": service,
            "player": result,
            "window": window,
        });
        if home && let Some(e) = &*self.home_error.lock().unwrap() {
            answer["open_error"] = json!(e);
        }
        Ok(answer)
    }
}

fn add_input(inst: &Instance, session_id: &str, until: u64) -> Result<String> {
    let added = inst.cdp.call(
        "Page.addScriptToEvaluateOnNewDocument",
        json!({
            "source": input::page_script(until),
            "worldName": input::WORLD,
            "runImmediately": true,
        }),
        Some(session_id),
        Duration::from_secs(5),
    )?;
    Ok(added["identifier"]
        .as_str()
        .context("no script identifier")?
        .to_string())
}

/// Lets input through to the site until `until` (0: not at all), in the frames
/// there are and in those to come.
fn set_input(inst: &Instance, player: &ChromePlayer, until: u64) -> Result<()> {
    let call = |method: &str, params: Value| {
        inst.cdp.call(
            method,
            params,
            Some(&player.session_id),
            Duration::from_secs(5),
        )
    };
    let mut script = player.input_script.lock().unwrap();
    call(
        "Page.removeScriptToEvaluateOnNewDocument",
        json!({ "identifier": *script }),
    )?;
    *script = add_input(inst, &player.session_id, until)?;
    let tree = call("Page.getFrameTree", json!({}))?;
    let mut trees = vec![&tree["frameTree"]];
    while let Some(tree) = trees.pop() {
        trees.extend(tree["childFrames"].as_array().into_iter().flatten());
        // Returns the world the script runs in; a frame may be gone by now.
        let Ok(world) = call(
            "Page.createIsolatedWorld",
            json!({ "frameId": tree["frame"]["id"], "worldName": input::WORLD }),
        ) else {
            continue;
        };
        let _ = call(
            "Runtime.evaluate",
            json!({
                "expression": input::unlock_script(until),
                "contextId": world["executionContextId"],
            }),
        );
    }
    Ok(())
}

/// Takes a script added with `Page.addScriptToEvaluateOnNewDocument` away.
fn remove_script(inst: &Instance, window: &ChromePlayer, script: &str) {
    let _ = inst.cdp.call(
        "Page.removeScriptToEvaluateOnNewDocument",
        json!({ "identifier": script }),
        Some(&window.session_id),
        Duration::from_secs(5),
    );
}

/// Forgets the pages before the current one.
fn forget_history(inst: &Instance, window: &ChromePlayer) {
    let _ = inst.cdp.call(
        "Page.resetNavigationHistory",
        json!({}),
        Some(&window.session_id),
        Duration::from_secs(5),
    );
}

fn close_tab(inst: &Instance, tab: &ChromePlayer) {
    let _ = inst.cdp.call(
        "Target.closeTarget",
        json!({ "targetId": tab.target_id }),
        None,
        Duration::from_secs(5),
    );
}

/// Loads the plugin's adapter into every new document of the window, so it
/// survives reloads and navigations (plugins can restore their page state on
/// load). Returns the script's identifier.
fn add_adapter(inst: &Instance, session_id: &str, plugin: &Plugin) -> Result<String> {
    let adapter = plugin
        .file("chrome.js")
        .context("plugin has no chrome.js")?;
    let r = inst.cdp.call(
        "Page.addScriptToEvaluateOnNewDocument",
        json!({ "source": format!("if (!window.__tvctl) {{\n{adapter}\n}}") }),
        Some(session_id),
        Duration::from_secs(5),
    )?;
    Ok(r["identifier"].as_str().unwrap_or_default().to_string())
}

/// Covers the player with the loading spinner. Never fails an `open`.
fn show_loading(inst: &Instance, player: &ChromePlayer, wait: loading::Wait) {
    let script = loading::show_script(wait);
    if let Err(e) = evaluate(inst, player, &script, Duration::from_secs(2)) {
        log!("chrome: loading cover: {e:#}");
    }
}

/// Marks a document as replaced; `wait_loaded` waits for one without the mark.
const STALE_MARK: &str = "window.__tvctl_stale = true";

/// Loads `url` in the player window as a new document.
fn navigate(inst: &Instance, player: &ChromePlayer, url: &str) -> Result<()> {
    let _ = evaluate(inst, player, STALE_MARK, Duration::from_secs(5));
    let r = inst.cdp.call(
        "Page.navigate",
        json!({ "url": url }),
        Some(&player.session_id),
        Duration::from_secs(10),
    )?;
    if let Some(e) = r["errorText"].as_str().filter(|e| !e.is_empty()) {
        bail!("loading {url}: {e}");
    }
    // Only a cross-document navigation has a loader; reload a same-document one
    // (e.g. the same URL with another #fragment) so the page starts fresh.
    if r["loaderId"].as_str().is_none_or(str::is_empty) {
        inst.cdp.call(
            "Page.reload",
            json!({}),
            Some(&player.session_id),
            Duration::from_secs(10),
        )?;
    }
    Ok(())
}

/// Whether `cookies` (from `Storage.getCookies`) hold a login cookie of `site`.
fn has_login_cookie(cookies: &[Value], site: &crate::plugin::AuthSite) -> Result<bool> {
    let host = url::Url::parse(&site.cookie_url)?
        .host_str()
        .unwrap_or_default()
        .to_string();
    Ok(cookies.iter().any(|c| {
        let domain = c["domain"]
            .as_str()
            .unwrap_or_default()
            .trim_start_matches('.');
        let name = c["name"].as_str().unwrap_or_default();
        (host == domain || host.ends_with(&format!(".{domain}")))
            && site.logged_in_cookies.iter().any(|n| n == name)
    }))
}

fn spawn_chrome(chrome: &Path, profile: &Path, args: &[&str]) -> Result<std::process::Child> {
    use std::os::unix::process::CommandExt;
    Command::new(chrome)
        .arg(format!("--user-data-dir={}", profile.display()))
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .context("starting Chrome")
}

/// Logs what Chrome shows when a window it was asked for did not appear, to
/// find out why next time: the targets it has, and how the process that
/// handed it the URL ended.
fn log_no_window(inst: &Instance, relay: &mut std::process::Child) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let relay = match relay.try_wait() {
        Ok(Some(status)) => status.to_string(),
        Ok(None) => "still running".to_string(),
        Err(e) => format!("unknown ({e})"),
    };
    let targets = match inst
        .cdp
        .call("Target.getTargets", json!({}), None, Duration::from_secs(5))
    {
        Ok(v) => v["targetInfos"]
            .as_array()
            .map(|ts| {
                ts.iter()
                    .map(|t| {
                        format!(
                            "{}:{}",
                            t["type"].as_str().unwrap_or("?"),
                            t["url"].as_str().unwrap_or("")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default(),
        Err(e) => format!("unavailable ({e:#})"),
    };
    log!(
        "chrome: no window appeared (unix time {secs}, Chrome pid {:?}); \
         the relaying Chrome: {relay}; targets: [{targets}]",
        browser_pid()
    );
}

/// Whether a process with `pid` exists.
fn pid_alive(pid: i32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Collects a Chrome process's exit status in the background (no zombies).
fn reap(mut child: std::process::Child) {
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}

/// Waits until no Chrome holds the profile (Chrome removes `SingletonLock` on exit).
fn wait_profile_unlocked(profile: &Path) -> Result<()> {
    let lock = profile.join("SingletonLock");
    let deadline = Instant::now() + Duration::from_secs(15);
    while lock.symlink_metadata().is_ok() {
        if Instant::now() > deadline {
            bail!("another Chrome is still using {}", profile.display());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

/// Waits until the quitting Chrome on `profile` is gone, and kills it if it does
/// not quit.
fn end_chrome(profile: &Path) -> Result<()> {
    if wait_profile_unlocked(profile).is_ok() {
        return Ok(());
    }
    if let Some(pid) = browser_pid() {
        log!("chrome: Chrome (pid {pid}) did not quit; killing it");
        let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
    }
    // A killed Chrome leaves its lock behind; it is stale once the pid is gone.
    let deadline = Instant::now() + Duration::from_secs(5);
    while browser_pid().is_some_and(pid_alive) {
        if Instant::now() > deadline {
            bail!("Chrome on {} does not quit", profile.display());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    for f in ["SingletonLock", "SingletonSocket", "SingletonCookie"] {
        let _ = std::fs::remove_file(profile.join(f));
    }
    Ok(())
}

fn wait_event<T>(
    events: &Receiver<Value>,
    timeout: Duration,
    mut pick: impl FnMut(&Value) -> Option<T>,
) -> Result<T> {
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let ev = events
            .recv_timeout(left)
            .map_err(|_| anyhow!("timed out"))?;
        if let Some(v) = pick(&ev) {
            return Ok(v);
        }
        if ev["method"] == CLOSED_EVENT {
            bail!("Chrome exited");
        }
    }
}

fn evaluate(
    inst: &Instance,
    player: &ChromePlayer,
    expr: &str,
    timeout: Duration,
) -> Result<Value> {
    let r = inst.cdp.call(
        "Runtime.evaluate",
        json!({ "expression": expr, "awaitPromise": true, "returnByValue": true, "userGesture": true }),
        Some(&player.session_id),
        timeout,
    )?;
    if let Some(ex) = r.get("exceptionDetails") {
        let msg = ex["exception"]["description"]
            .as_str()
            .or_else(|| ex["text"].as_str())
            .unwrap_or("script error");
        // Keep only the first line ("Error: message"), dropping the stack.
        let msg = msg.lines().next().unwrap_or(msg);
        bail!("{}", msg.strip_prefix("Error: ").unwrap_or(msg));
    }
    Ok(r["result"]["value"].clone())
}

/// Waits until the page has navigated away from about:blank (or a document
/// replaced by `navigate`) and parsed its DOM.
fn wait_loaded(inst: &Instance, player: &ChromePlayer) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let state = evaluate(
            inst,
            player,
            "!window.__tvctl_stale && location.protocol.startsWith('http') && document.readyState !== 'loading'",
            Duration::from_secs(5),
        );
        if matches!(state, Ok(Value::Bool(true))) {
            return Ok(());
        }
        if Instant::now() > deadline {
            bail!("page did not load");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn run_adapter(
    inst: &Instance,
    player: &ChromePlayer,
    action: &Value,
    timeout: Duration,
) -> Result<Value> {
    let plugin = player.plugin().ok_or(Gone::NoPlayer)?;
    let adapter = plugin
        .file("chrome.js")
        .context("plugin has no chrome.js")?;
    // The blackout script is installed here too: `Page.addScriptToEvaluateOnNewDocument`
    // misses the document that was loading when the window opened. A player
    // command is activity, which removes the blackout.
    let blackout = blackout::page_script();
    let cursor = include_str!("../cursor.js");
    let wake = if action["action"] == "status" {
        ""
    } else {
        blackout::WAKE_SCRIPT
    };
    let expr = format!(
        "(async () => {{\nif (!window.__tvctl) {{\n{adapter}\n}}\n{blackout}\n{cursor}\n{wake}\nreturn await window.__tvctl.run({action});\n}})()"
    );
    evaluate(inst, player, &expr, timeout)
}

struct Geometry {
    window_id: i64,
    bounds: Value,
    work_area: Rect,
    inner: (f64, f64),
    deco: (f64, f64),
    /// The page is black (see `blackout`).
    blackout: bool,
}

fn geometry(inst: &Instance, player: &ChromePlayer) -> Result<Geometry> {
    let w = inst.cdp.call(
        "Browser.getWindowForTarget",
        json!({ "targetId": player.target_id }),
        None,
        Duration::from_secs(5),
    )?;
    let m = evaluate(
        inst,
        player,
        &format!(
            "({{ax: screen.availLeft, ay: screen.availTop, aw: screen.availWidth, ah: screen.availHeight, iw: innerWidth, ih: innerHeight, ow: outerWidth, oh: outerHeight, blackout: {}}})",
            blackout::SHOWN_EXPR
        ),
        Duration::from_secs(5),
    )?;
    let f = |k: &str| m[k].as_f64().unwrap_or(0.0);
    Ok(Geometry {
        window_id: w["windowId"].as_i64().context("no window id")?,
        bounds: w["bounds"].clone(),
        work_area: Rect {
            x: f("ax"),
            y: f("ay"),
            width: f("aw"),
            height: f("ah"),
        },
        inner: (f("iw"), f("ih")),
        deco: ((f("ow") - f("iw")).max(0.0), (f("oh") - f("ih")).max(0.0)),
        blackout: m["blackout"].as_bool().unwrap_or(false),
    })
}

fn set_bounds(inst: &Instance, window_id: i64, bounds: Value) -> Result<()> {
    inst.cdp.call(
        "Browser.setWindowBounds",
        json!({ "windowId": window_id, "bounds": bounds }),
        None,
        Duration::from_secs(5),
    )?;
    Ok(())
}

/// Asks again when a new window did not go fullscreen: macOS drops the request
/// while the last fullscreen window is still closing.
fn keep_fullscreen(inst: &Instance, player: &ChromePlayer) -> Result<()> {
    for _ in 0..5 {
        let g = geometry(inst, player)?;
        if g.bounds["windowState"] == "fullscreen" {
            return Ok(());
        }
        set_bounds(inst, g.window_id, json!({ "windowState": "fullscreen" }))?;
        std::thread::sleep(Duration::from_millis(700));
    }
    log!("chrome: the new window did not go fullscreen");
    Ok(())
}

/// Returns whether the window is fullscreen now, if `opts` decide that.
fn apply_window_opts(
    inst: &Instance,
    player: &ChromePlayer,
    opts: &WindowOpts,
) -> Result<Option<bool>> {
    let mut g = geometry(inst, player)?;
    let state = g.bounds["windowState"]
        .as_str()
        .unwrap_or("normal")
        .to_string();
    if opts.changes_geometry() && state != "normal" {
        set_bounds(inst, g.window_id, json!({ "windowState": "normal" }))?;
        std::thread::sleep(Duration::from_millis(900));
        g = geometry(inst, player)?;
    }
    let outer = (
        g.bounds["width"].as_f64().unwrap_or(0.0),
        g.bounds["height"].as_f64().unwrap_or(0.0),
    );
    if let Some(l) = opts.layout {
        let r = layout::compute(l, g.work_area, opts.size, outer, g.deco);
        set_bounds(
            inst,
            g.window_id,
            json!({ "left": r.x.round(), "top": r.y.round(), "width": r.width.round(), "height": r.height.round() }),
        )?;
    } else {
        let mut b = json!({});
        if let Some((w, h)) = opts.size {
            b["width"] = json!((w + g.deco.0).round());
            b["height"] = json!((h + g.deco.1).round());
        }
        if let Some((x, y)) = opts.position {
            b["left"] = json!(x.round());
            b["top"] = json!(y.round());
        }
        if b.as_object().is_some_and(|o| !o.is_empty()) {
            set_bounds(inst, g.window_id, b)?;
        }
    }
    let mut mode = opts.changes_geometry().then_some(false);
    if let Some(sw) = opts.fullscreen {
        let on = sw.resolve(state == "fullscreen");
        mode = Some(on);
        set_bounds(
            inst,
            g.window_id,
            json!({ "windowState": if on { "fullscreen" } else { "normal" } }),
        )?;
    }
    Ok(mode)
}

/// Raises the player window and makes Chrome the active app, so that it gets
/// the keyboard and the mouse cursor (hidden when idle in fullscreen).
fn focus(inst: &Instance, player: &ChromePlayer) {
    let _ = inst.cdp.call(
        "Page.bringToFront",
        json!({}),
        Some(&player.session_id),
        Duration::from_secs(5),
    );
    if let Some(pid) = browser_pid()
        && let Err(e) = activate::activate(pid)
    {
        log!("chrome: activating Chrome: {e:#}");
    }
}

fn window_info(inst: &Instance, player: &ChromePlayer) -> Result<Value> {
    let g = geometry(inst, player)?;
    let b = &g.bounds;
    Ok(json!({
        "position": { "x": b["left"], "y": b["top"] },
        "size": { "width": g.inner.0, "height": g.inner.1 },
        "outer_size": { "width": b["width"], "height": b["height"] },
        "fullscreen": b["windowState"] == "fullscreen",
        "blackout": g.blackout,
        "work_area": g.work_area,
    }))
}

/// A search's answer. `search.js` returns the results, or `{results, total}` when it
/// knows how many there are without the limit.
fn search_output(service: &str, query: &str, result: Value) -> Value {
    let mut out = json!({ "service": service, "query": query });
    match result {
        Value::Object(mut o) if o.contains_key("results") => {
            out["results"] = o["results"].take();
            if let Some(total) = o.remove("total") {
                out["total"] = total;
            }
        }
        results => out["results"] = results,
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_window() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("window.json");
        assert!(load_window(&path).fullscreen, "the first window");
        let saved = SavedWindow {
            fullscreen: false,
            frame: Some(((640.0, 360.0), (1.0, 2.0))),
        };
        std::fs::write(&path, serde_json::to_string(&saved).unwrap()).unwrap();
        assert_eq!(load_window(&path), saved);
    }

    #[test]
    fn search_output_with_and_without_total() {
        let r = json!([{ "title": "a" }]);
        assert_eq!(
            search_output("s", "q", r.clone()),
            json!({ "service": "s", "query": "q", "results": r })
        );
        assert_eq!(
            search_output("s", "q", json!({ "results": r, "total": 36 })),
            json!({ "service": "s", "query": "q", "results": r, "total": 36 })
        );
    }

    #[test]
    fn chrome_profile_of_a_command_line() {
        let ours = Path::new("/Users/a/Library/Application Support/tvctl/chrome-profile");
        let cmd = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome --user-data-dir=/Users/a/Library/Application Support/tvctl/chrome-profile --remote-debugging-port=0\n";
        assert!(command_uses_profile(cmd, ours));
        assert!(command_uses_profile(
            "chrome --user-data-dir=/Users/a/Library/Application Support/tvctl/chrome-profile",
            ours
        ));
        // A copy of the profile elsewhere, or a longer path, is another Chrome.
        assert!(!command_uses_profile(
            cmd,
            Path::new("/tmp/data/chrome-profile")
        ));
        assert!(!command_uses_profile(
            "chrome --user-data-dir=/Users/a/Library/Application Support/tvctl/chrome-profile2",
            ours
        ));
        assert!(!command_uses_profile("", ours));
    }

    #[test]
    fn devtools_port_file() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_devtools_port(dir.path()), None);
        std::fs::write(
            dir.path().join("DevToolsActivePort"),
            "9222\n/devtools/browser/abc\n",
        )
        .unwrap();
        assert_eq!(
            read_devtools_port(dir.path()).as_deref(),
            Some("ws://127.0.0.1:9222/devtools/browser/abc")
        );
        std::fs::write(dir.path().join("DevToolsActivePort"), "9222\n").unwrap();
        assert_eq!(read_devtools_port(dir.path()), None);
    }

    #[test]
    fn singleton_lock_pid() {
        assert_eq!(parse_singleton_lock("my-mac.local-11661"), Some(11661));
        assert_eq!(parse_singleton_lock("host-0"), None);
        assert_eq!(parse_singleton_lock("nonsense"), None);
    }

    #[test]
    fn login_cookies_per_site() {
        let site = |url: &str, name: &str| crate::plugin::AuthSite {
            login_url: format!("{url}/login"),
            cookie_url: url.into(),
            logged_in_cookies: vec![name.into()],
        };
        let us = site("https://www.amazon.com", "at-main");
        let jp = site("https://www.amazon.co.jp", "at-acbjp");
        let cookies = vec![
            json!({ "domain": ".amazon.co.jp", "name": "at-acbjp" }),
            // The right name on another site does not count.
            json!({ "domain": ".example.com", "name": "at-main" }),
        ];
        assert!(!has_login_cookie(&cookies, &us).unwrap());
        assert!(has_login_cookie(&cookies, &jp).unwrap());
    }
}
