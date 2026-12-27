//! Harness for end-to-end tests: runs the real `tvctl` binary against an
//! isolated server (own socket, data dir, Chrome profile and plugin dir) and a
//! local HTTP site for the fake plugin.
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

pub struct Env {
    pub dir: tempfile::TempDir,
    /// Data dir (Chrome profile); isolated unless overridden.
    pub data: PathBuf,
    /// Base URL of the local site, e.g. `http://127.0.0.1:1234`.
    pub site: String,
}

const FAKE_JS: &str = include_str!("../fixtures/fake/chrome.js");
const FAKE_SEARCH_JS: &str = include_str!("../fixtures/fake/search.js");

impl Env {
    /// Isolated environment with the fake plugin installed.
    pub fn new() -> Env {
        let dir = tempfile::Builder::new().prefix("mc").tempdir().unwrap();
        let site = start_site();
        let plugin = dir.path().join("plugins/fake");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("chrome.js"), FAKE_JS).unwrap();
        std::fs::write(plugin.join("search.js"), FAKE_SEARCH_JS).unwrap();
        std::fs::write(
            plugin.join("plugin.toml"),
            format!(
                r#"name = "fake"
description = "Fake service for tests"
domains = ["127.0.0.1"]
actions = ["play", "pause", "toggle", "next", "previous", "seek", "subtitles", "audio", "volume", "speed", "quality"]

[auth]
login_url = "{site}/login"
cookie_url = "{site}"
logged_in_cookies = ["fake_login"]
# The fake login page closes its own window; a plain Chrome would keep running.
login_mode = "controlled"

[search]
url = "{site}/search?q={{query}}"
kinds = ["video"]
sorts = ["popular"]
"#
            ),
        )
        .unwrap();
        let data = dir.path().join("data");
        // A second plugin that supports only some actions (on the same site via
        // `localhost`), to check that undeclared actions are refused.
        let limited = dir.path().join("plugins/limited");
        std::fs::create_dir_all(&limited).unwrap();
        std::fs::write(limited.join("chrome.js"), FAKE_JS).unwrap();
        std::fs::write(
            limited.join("plugin.toml"),
            "name = \"limited\"\ndomains = [\"localhost\"]\nactions = [\"play\"]\n",
        )
        .unwrap();
        // A service of a region that has no proxy: its opens fail before loading.
        let regional = dir.path().join("plugins/regional");
        std::fs::create_dir_all(&regional).unwrap();
        std::fs::write(regional.join("chrome.js"), FAKE_JS).unwrap();
        std::fs::write(
            regional.join("plugin.toml"),
            "name = \"regional\"\ndomains = [\"regional.example\"]\nactions = [\"play\"]\nregion = \"jp\"\nproxy_domains = [\"regional.example\"]\n",
        )
        .unwrap();
        Env { dir, site, data }
    }

    /// Like `new`, but uses the data dir in `TVCTL_E2E_PROFILE` when set, so
    /// tests can run with a logged-in Chrome profile (e.g. YouTube Premium, no ads).
    pub fn with_profile() -> Env {
        let mut env = Env::new();
        if let Some(dir) = std::env::var_os("TVCTL_E2E_PROFILE") {
            env.data = PathBuf::from(dir);
        }
        env
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    /// Runs `tvctl args...`; Ok(stdout JSON) or Err(stderr).
    pub fn run(&self, args: &[&str]) -> Result<Value, String> {
        self.run_with_env(args, &[])
    }

    /// Like `run`, with extra environment variables (e.g. test hooks).
    pub fn run_with_env(&self, args: &[&str], vars: &[(&str, &str)]) -> Result<Value, String> {
        // A server opens its window at once: never in a plain `cargo test`.
        let harness: Vec<String> = std::env::args().collect();
        let opens =
            args == ["server", "up"] && !vars.contains(&("TVCTL_TEST_KEYCHAIN_UNAVAILABLE", "1"));
        assert!(
            !opens
                || harness
                    .iter()
                    .any(|a| a == "--ignored" || a == "--include-ignored"),
            "a test that starts the server opens a window: mark it #[ignore]"
        );
        let mut child = Command::new(env!("CARGO_BIN_EXE_tvctl"))
            .args(args)
            .envs(vars.iter().copied())
            .env("TVCTL_SOCKET", self.path("s.sock"))
            .env("TVCTL_DATA_DIR", &self.data)
            .env("TVCTL_PLUGIN_DIR", self.path("plugins"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(120);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                let _ = child.kill();
                panic!("tvctl {args:?} timed out");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let out = child.wait_with_output().unwrap();
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout);
            Ok(serde_json::from_str(&s)
                .unwrap_or_else(|e| panic!("tvctl {args:?}: bad JSON {e}: {s}")))
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    }

    /// Runs a command that must succeed.
    pub fn ok(&self, args: &[&str]) -> Value {
        self.run(args)
            .unwrap_or_else(|e| panic!("tvctl {args:?} failed: {e}"))
    }

    /// Runs a command that must fail; returns the error text.
    pub fn err(&self, args: &[&str]) -> String {
        match self.run(args) {
            Ok(v) => panic!("tvctl {args:?} should fail but returned {v}"),
            Err(e) => e,
        }
    }

    pub fn up(&self) {
        self.ok(&["server", "up"]);
    }

    /// `up` with a window that is not fullscreen, as if the user had left it so.
    pub fn up_windowed(&self) {
        std::fs::create_dir_all(&self.data).unwrap();
        let saved = r#"{"fullscreen":false,"frame":null}"#;
        std::fs::write(self.data.join("window.json"), saved).unwrap();
        self.up();
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.site)
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = self.run(&["server", "down"]);
    }
}

/// Serves the fake site: `/login` sets the login cookie and closes its window;
/// every other path is a plain page.
fn start_site() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            // Chrome also opens connections it does not use yet; they must not block the others.
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]);
                let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
                let (extra, body) = if path.starts_with("/login") {
                    (
                        "Set-Cookie: fake_login=1; Path=/; Max-Age=3600\r\n",
                        "<html><body>logged in<script>setTimeout(() => window.close(), 300)</script></body></html>",
                    )
                } else if path.ends_with(".svg") {
                    (
                        "",
                        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 16 9\"><rect width=\"16\" height=\"9\" fill=\"#357\"/><circle cx=\"8\" cy=\"5\" r=\"3\" fill=\"#fc6\"/></svg>",
                    )
                } else {
                    (
                        "",
                        "<html><body style=\"background:#a27\"><h1>fake site</h1></body></html>",
                    )
                };
                let kind = if path.ends_with(".svg") {
                    "image/svg+xml"
                } else {
                    "text/html"
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            });
        }
    });
    format!("http://{addr}")
}

pub fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}

/// Polls `check` until it returns true (for asynchronous window changes).
pub fn eventually(what: &str, timeout: Duration, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if check() {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    panic!("timed out waiting for {what}");
}

/// Checks that `tvctl search` results use only the fields every service shares,
/// each in its format (see the README's search section).
#[allow(dead_code)]
pub fn assert_search_results(results: &Value) {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let is_date = |s: &str| {
        let parts: Vec<&str> = s.split('-').collect();
        parts[0].len() == 4
            && parts.len() <= 3
            && parts.iter().all(|p| digits(p))
            && parts[1..].iter().all(|p| p.len() == 2)
    };
    let list = results
        .as_array()
        .unwrap_or_else(|| panic!("not a list: {results}"));
    assert!(!list.is_empty(), "no results");
    for r in list {
        for (key, v) in r.as_object().unwrap() {
            let ok = match key.as_str() {
                "kind" | "title" | "url" | "by" | "series" | "season" | "episode"
                | "description" | "genre" | "type" | "other_title" | "availability" | "image" => {
                    v.as_str().is_some_and(|s| !s.is_empty())
                }
                "published" => v.as_str().is_some_and(is_date),
                "duration" | "views" | "episodes" => v.is_u64(),
                "live" | "latest" => v == &Value::Bool(true),
                "available_until" => v.as_str().is_some_and(|s| {
                    s.len() >= 20 && is_date(&s[..10]) && s.as_bytes()[10] == b'T'
                }),
                _ => false,
            };
            assert!(ok, "field {key} = {v} in {r}");
        }
        for key in ["kind", "title", "url"] {
            assert!(r[key].is_string(), "no {key} in {r}");
        }
    }
}

/// Some result among the first `within` is named like `name` (in `title`, `other_title`, `series` or
/// `by`): the results belong to the query, not to whatever else the page shows.
pub fn assert_search_finds(results: &Value, name: &str, within: usize) {
    let name = name.to_lowercase();
    let found = results.as_array().unwrap().iter().take(within).any(|r| {
        ["title", "other_title", "series", "by"].iter().any(|k| {
            r[*k]
                .as_str()
                .is_some_and(|s| s.to_lowercase().contains(&name))
        })
    });
    assert!(found, "no {name:?} in the first {within} of {results}");
}

pub fn is_png(path: &Path) -> bool {
    std::fs::read(path)
        .map(|b| b.starts_with(b"\x89PNG\r\n\x1a\n") && b.len() > 1000)
        .unwrap_or(false)
}
