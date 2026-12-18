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
