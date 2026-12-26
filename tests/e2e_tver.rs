//! End-to-end tests against the real TVer web player. They need a tvctl data
//! dir whose Chrome profile is signed in to TVer (`tvctl auth login tver`) and
//! whose jp proxy is set and running (`tvctl proxy set jp <url>`):
//!
//!     TVCTL_E2E_PROFILE="$HOME/Library/Application Support/tvctl" \
//!         cargo test --test e2e_tver -- --ignored --test-threads=1
//!
//! TVer episodes expire after about a week, so the tests find a current
//! episode with `search` instead of a fixed URL.

mod common;

use std::time::Duration;

use common::{Env, eventually, f, is_png};
use serde_json::Value;

/// A weekly show that always has a current episode.
const SERIES_QUERY: &str = "水曜日のダウンタウン";

fn p(v: &Value, key: &str) -> Value {
    v["player"][key].clone()
}

fn env() -> Option<Env> {
    if std::env::var_os("TVCTL_E2E_PROFILE").is_none() {
        eprintln!("skipped: set TVCTL_E2E_PROFILE to a logged-in tvctl data dir with a jp proxy");
        return None;
    }
    let env = Env::with_profile();
    env.up();
    Some(env)
}

/// The URL of a current episode (and its series URL), from `search`.
fn episode(env: &Env) -> (String, String) {
    let r = env.ok(&["search", "tver", SERIES_QUERY, "--limit", "10"]);
    let results = r["results"].as_array().unwrap();
    let find = |kind: &str| {
        results
            .iter()
            .find(|x| x["kind"] == kind)
            .unwrap_or_else(|| panic!("no {kind} in {r}"))["url"]
            .as_str()
            .unwrap()
            .to_string()
    };
    // Episodes carry their broadcaster and dates, so a caller can pick the latest one.
    common::assert_search_results(&r["results"]);
    // The show the query names comes first, then its episodes, newest first.
    assert_eq!(results[0]["kind"], "series", "{r}");
    common::assert_search_finds(&r["results"], SERIES_QUERY, 1);
    let dates: Vec<&str> = results
        .iter()
        .filter(|x| x["kind"] == "episode" && x["series"] == results[0]["title"])
        .filter_map(|x| x["published"].as_str())
        .collect();
    assert!(!dates.is_empty(), "no dated episode in {r}");
    assert!(
        dates.is_sorted_by(|a, b| a >= b),
        "not newest first: {dates:?}"
    );
    for e in results.iter().filter(|x| x["kind"] == "episode") {
        // Trailers and extras have no broadcast date.
        if let Some(published) = e["published"].as_str() {
            assert_eq!(published.len(), 10, "published {published}");
        }
        let until = e["available_until"]
            .as_str()
            .unwrap_or_else(|| panic!("no available_until in {e}"));
        assert!(until.ends_with("+09:00"), "available_until {until}");
        assert!(e["by"].is_string(), "no by in {e}");
    }
    (find("episode"), find("series"))
}

#[test]
#[ignore = "needs a TVer login, a jp proxy, network and windows; run with --ignored"]
fn tver_controls() {
    let Some(env) = env() else { return };
    let (ep, series) = episode(&env);
    let v = env.ok(&["open", &ep, "--start", "5:00", "--layout", "right"]);
    assert_eq!(v["service"], "tver");
    assert!(p(&v, "title").is_string(), "{v}");
    assert!(p(&v, "series").is_string(), "{v}");
    assert!(ep.ends_with(p(&v, "episode_id").as_str().unwrap()), "{v}");
    // After an ad, the start is applied later (`pending`).
    eventually("the start position", Duration::from_secs(120), || {
        let s = env.ok(&["status"]);
        p(&s, "ad_showing") == false && (295.0..360.0).contains(&f(&p(&s, "current_time")))
    });

    assert_eq!(p(&env.ok(&["pause"]), "state"), "paused");
    assert_eq!(p(&env.ok(&["play"]), "state"), "playing");
    assert_eq!(p(&env.ok(&["toggle"]), "state"), "paused");
    assert_eq!(p(&env.ok(&["toggle"]), "state"), "playing");

    let t = |args: &[&str]| f(&p(&env.ok(args), "current_time"));
    assert!((t(&["seek", "10:00"]) - 600.0).abs() <= 1.0);
    assert!((t(&["back"]) - 590.0).abs() <= 2.0);
    assert!((t(&["forward", "30"]) - 620.0).abs() <= 2.0);

    assert_eq!(p(&env.ok(&["volume", "40"]), "volume"), 40);
    assert_eq!(p(&env.ok(&["mute"]), "muted"), true);
    let u = env.ok(&["unmute"]);
    assert_eq!(
        (p(&u, "muted"), p(&u, "volume")),
        (Value::Bool(false), Value::from(40))
    );
    env.ok(&["volume", "100"]);

    assert_eq!(p(&env.ok(&["speed", "1.5"]), "playback_rate"), 1.5);
    assert!(env.err(&["speed", "3"]).contains("not available"));
    assert_eq!(p(&env.ok(&["speed", "1"]), "playback_rate"), 1.0);

    let e = env.err(&["next"]);
    assert!(e.contains("is not supported by tver"), "{e}");

    let shot = env.path("tver.png");
    env.ok(&["screenshot", shot.to_str().unwrap()]);
    assert!(is_png(&shot));

    // A series page plays one of its episodes.
    let v = env.ok(&["open", &series, "--paused"]);
    assert_eq!(p(&v, "state"), "paused");
    assert!(p(&v, "url").as_str().unwrap().contains("/episodes/"), "{v}");
    env.ok(&["close"]);

    // Other TVer pages are refused, and the failed open closes its window.
    let e = env.err(&["open", "https://tver.jp/ranking"]);
    assert!(e.contains("not a TVer episode or series URL"), "{e}");
    assert_eq!(env.ok(&["server", "status"])["player"], Value::Null);
    assert_eq!(
        env.ok(&["auth", "status", "tver"])["services"][0]["logged_in"],
        true
    );
}

/// `proxy import` keeps the config as a secret (files here instead of the
/// keychain), the server runs a tunnel on the saved port, and `remove`
/// deletes the secret. The server does not answer, so there is no handshake.
#[test]
fn wireguard_import() {
    let env = Env::new();
    let secrets = env.path("secrets");
    let vars = [("TVCTL_TEST_SECRETS_DIR", secrets.to_str().unwrap())];
    let run = |args: &[&str]| {
        env.run_with_env(args, &vars)
            .unwrap_or_else(|e| panic!("tvctl {args:?} failed: {e}"))
    };
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let key = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=";
    let conf = format!(
        "[Interface]\nPrivateKey = {key}\nAddress = 10.2.0.2/32\nDNS = 10.2.0.1\n\n\
         [Peer]\nPublicKey = {key}\nAllowedIPs = 0.0.0.0/0\nEndpoint = {}\n",
        silent.local_addr().unwrap()
    );
    let file = env.path("jp.conf");
    std::fs::write(&file, conf.replace("DNS = 10.2.0.1\n", "")).unwrap();
    let e = env
        .run_with_env(&["proxy", "import", "jp", file.to_str().unwrap()], &vars)
        .unwrap_err();
    assert!(e.contains("no DNS") && !e.contains(key), "{e}");
    std::fs::write(&file, &conf).unwrap();

    // Without a server: saved, and status says where the tunnel runs.
    let s = run(&["proxy", "import", "jp", file.to_str().unwrap()]);
    let jp = &s["regions"]["jp"];
    assert_eq!(jp["type"], "wireguard", "{s}");
    assert!(jp["error"].as_str().unwrap().contains("server up"), "{s}");
    let url = jp["proxy"].as_str().unwrap().to_string();
    assert!(url.starts_with("socks5://127.0.0.1:"), "{url}");
    assert_eq!(
        std::fs::read_to_string(secrets.join("wireguard-jp")).unwrap(),
        conf
    );
    let saved = std::fs::read_to_string(env.data.join("proxy.json")).unwrap();
    assert!(!saved.contains(key), "{saved}");

    // With a server: the tunnel does not run until it is used (here, by a
    // new import); then it listens on the saved port, and importing again
    // keeps the port.
    run(&["server", "up"]);
    let s = run(&["proxy", "status"]);
    let jp = &s["regions"]["jp"];
    assert_eq!(jp["tunnel"]["state"], "stopped", "{s}");
    assert!(
        jp["error"].is_null(),
        "a stopped tunnel is not an error: {s}"
    );
    run(&["proxy", "import", "jp", file.to_str().unwrap()]);
    // The tunnel starts in the background (the keychain may ask first).
    let running = || {
        let mut s = Value::Null;
        eventually("the tunnel", Duration::from_secs(10), || {
            s = run(&["proxy", "status"]);
            s["regions"]["jp"]["tunnel"]["listen"].is_string()
        });
        s
    };
    let s = running();
    let jp = &s["regions"]["jp"];
    assert_eq!(jp["reachable"], true, "{s}");
    assert_eq!(jp["tunnel"]["state"], "running", "{s}");
    assert_eq!(jp["tunnel"]["handshake"], false, "{s}");
    assert_eq!(
        format!("socks5://{}", jp["tunnel"]["listen"].as_str().unwrap()),
        url
    );
    let s = run(&["proxy", "import", "jp", file.to_str().unwrap()]);
    assert_eq!(s["regions"]["jp"]["proxy"], url.as_str(), "{s}");
    assert!(
        s["regions"]["jp"]["tunnel"]["error"]
            .as_str()
            .is_some_and(|e| e.contains("starting")),
        "a new import restarts the tunnel: {s}"
    );
    let s = running();
    assert_eq!(s["regions"]["jp"]["reachable"], true, "{s}");

    // A URL replaces it and the secret goes.
    run(&["proxy", "set", "jp", "socks5://127.0.0.1:9"]);
    assert!(!secrets.join("wireguard-jp").exists());
    run(&["proxy", "import", "jp", file.to_str().unwrap()]);
    run(&["proxy", "remove", "jp"]);
    assert!(!secrets.join("wireguard-jp").exists());
    run(&["server", "down"]);
}

/// Without a jp proxy, TVer is refused before anything loads; proxy settings
/// are validated and saved.
#[test]
#[ignore = "needs windows; run with --ignored"]
fn tver_needs_a_proxy() {
    let env = Env::new();
    env.up();
    let e = env.err(&["open", "https://tver.jp/episodes/ep83er3x1k"]);
    assert!(e.contains("tvctl proxy set jp"), "{e}");
    let e = env.err(&["search", "tver", "news"]);
    assert!(e.contains("tvctl proxy set jp"), "{e}");
    assert!(
        env.err(&["proxy", "set", "jp", "socks4://127.0.0.1:1"])
            .contains("unsupported proxy scheme")
    );
    assert!(
        env.err(&["proxy", "set", "JP", "socks5://127.0.0.1:1"])
            .contains("invalid region")
    );
    let s = env.ok(&["proxy", "set", "jp", "socks5://127.0.0.1:9"]);
    assert_eq!(s["regions"]["jp"]["proxy"], "socks5://127.0.0.1:9");
    assert_eq!(s["regions"]["jp"]["reachable"], false);
    assert_eq!(s["regions"]["jp"]["plugins"], serde_json::json!(["tver"]));
    let e = env.err(&["open", "https://tver.jp/episodes/ep83er3x1k"]);
    assert!(e.contains("is not reachable"), "{e}");
    let s = env.ok(&["proxy", "remove", "jp"]);
    assert_eq!(s["regions"]["jp"]["proxy"], Value::Null);
    assert!(
        env.err(&["proxy", "remove", "jp"])
            .contains("no proxy is set")
    );
    env.ok(&["server", "down"]);
}
