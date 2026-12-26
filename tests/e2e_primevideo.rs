//! End-to-end tests against the real Prime Video web player on amazon.com (US)
//! and amazon.co.jp (Japan). They need a tvctl data dir whose Chrome profile is
//! signed in to both Amazon accounts with Prime Video
//! (`tvctl auth login primevideo` and `tvctl auth login primevideo --site jp`):
//!
//!     TVCTL_E2E_PROFILE="$HOME/Library/Application Support/tvctl" \
//!         cargo test --test e2e_primevideo -- --ignored --test-threads=1
//!
//! The tests play titles on that account (they appear in "Continue watching")
//! and restore the player settings they change (subtitles, audio, volume,
//! speed, quality). Titles with ads may play ads; the tests wait for them.

mod common;

use std::time::Duration;

use common::{Env, eventually, f, is_png};
use serde_json::Value;

/// "Project Hail Mary" (movie; many subtitle and audio languages; ad breaks
/// from 30:34, so the tests stay before that).
const MOVIE: &str = "https://www.amazon.com/gp/video/detail/B0GHXVBQLM";
/// "Reacher" (series; the detail page plays an episode that has a next one).
const SERIES: &str = "https://www.amazon.com/gp/video/detail/B09ML1GHXS";

fn p(v: &Value, key: &str) -> Value {
    v["player"][key].clone()
}

fn env() -> Option<Env> {
    if std::env::var_os("TVCTL_E2E_PROFILE").is_none() {
        eprintln!("skipped: set TVCTL_E2E_PROFILE to a logged-in tvctl data dir");
        return None;
    }
    let env = Env::with_profile();
    env.up();
    Some(env)
}

/// `open` that waits out Amazon's simultaneous-stream limit, which several
/// quick opens on one account can hit while closed streams are released.
fn open(env: &Env, args: &[&str]) -> Value {
    let mut all = vec!["open"];
    all.extend_from_slice(args);
    for _ in 0..12 {
        match env.run(&all) {
            Ok(v) => return v,
            Err(e) if e.contains("concurrency_limit") => {
                std::thread::sleep(Duration::from_secs(30))
            }
            Err(e) => panic!("tvctl {all:?} failed: {e}"),
        }
    }
    panic!("tvctl {all:?}: stream limit did not clear");
}

/// Waits until no ad plays (pre-roll ads can be a couple of minutes long).
fn no_ad(env: &Env) {
    eventually("the ad to end", Duration::from_secs(240), || {
        let s = env.ok(&["status"]);
        p(&s, "ad_showing") == false && p(&s, "pending").is_null()
    });
}

#[test]
#[ignore = "needs a Prime Video login, network and windows; run with --ignored"]
fn primevideo_movie_controls() {
    let Some(env) = env() else { return };
    let v = open(
        &env,
        &[
            "https://www.amazon.com/gp/video/detail/B0GHXVBQLM?ref_=atv_dp_amz_c_pZqpc5_1_2",
            "--start",
            "5:00",
            "--subtitles",
            "ja",
            "--layout",
            "right",
        ],
    );
    assert_eq!(v["service"], "primevideo");
    assert_eq!(p(&v, "title"), "Project Hail Mary");
    assert_eq!(p(&v, "state"), "playing");
    assert!(f(&p(&v, "duration")) > 9000.0, "{v}");
    // A pre-roll ad defers --start and --subtitles until it ends.
    no_ad(&env);
    let s = env.ok(&["status"]);
    assert!((300.0..330.0).contains(&f(&p(&s, "current_time"))), "{s}");
    assert_eq!(p(&s, "subtitles")["language"], "ja-jp", "{s}");

    // play / pause / toggle
    assert_eq!(p(&env.ok(&["pause"]), "state"), "paused");
    assert_eq!(p(&env.ok(&["play"]), "state"), "playing");
    assert_eq!(p(&env.ok(&["toggle"]), "state"), "paused");
    assert_eq!(p(&env.ok(&["toggle"]), "state"), "playing");

    // seeking (before the first ad break)
    let t = |args: &[&str]| f(&p(&env.ok(args), "current_time"));
    assert!((t(&["seek", "10:00"]) - 600.0).abs() <= 1.0);
    assert!((t(&["back"]) - 590.0).abs() <= 2.0);
    assert!((t(&["forward", "30"]) - 620.0).abs() <= 2.0);
    eventually("position to advance", Duration::from_secs(15), || {
        f(&p(&env.ok(&["status"]), "current_time")) > 621.0
    });

    // subtitles
    let list = env.ok(&["subtitles", "list"]);
    let langs: Vec<_> = p(&list, "tracks")
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["language"].as_str().unwrap().to_string())
        .collect();
    assert!(langs.contains(&"ja-jp".to_string()) && langs.contains(&"en-us".to_string()));
    assert!(p(&env.ok(&["subtitles", "off"]), "subtitles").is_null());
    assert_eq!(
        p(&env.ok(&["subtitles", "en"]), "subtitles")["language"],
        "en-us"
    );
    assert!(env.err(&["subtitles", "xx"]).contains("no subtitles for"));
    env.ok(&["subtitles", "off"]);

    // audio tracks
    let list = env.ok(&["audio", "list"]);
    assert!(p(&list, "audio_tracks").as_array().unwrap().len() > 1);
    assert_eq!(p(&env.ok(&["audio", "ja"]), "audio")["language"], "ja-jp");
    assert_eq!(
        p(&env.ok(&["audio", "en"]), "audio")["id"],
        "en-us_dialog_0"
    );

    // volume and mute
    assert_eq!(p(&env.ok(&["volume", "40"]), "volume"), 40);
    assert_eq!(p(&env.ok(&["mute"]), "muted"), true);
    let u = env.ok(&["unmute"]);
    assert_eq!(
        (p(&u, "muted"), p(&u, "volume")),
        (Value::Bool(false), Value::from(40))
    );
    env.ok(&["volume", "100"]);

    // speed (the player offers fixed rates)
    assert_eq!(p(&env.ok(&["speed", "1.5"]), "playback_rate"), 1.5);
    assert!(env.err(&["speed", "1.1"]).contains("not available"));
    assert_eq!(p(&env.ok(&["speed", "1"]), "playback_rate"), 1.0);

    // quality (data usage caps)
    let q = env.ok(&["quality", "good"]);
    assert_eq!(p(&q, "quality"), "good");
    assert_eq!(
        p(&q, "available_qualities"),
        serde_json::json!(["good", "better", "best"])
    );
    assert!(env.err(&["quality", "hd720"]).contains("not available"));
    assert_eq!(p(&env.ok(&["quality", "best"]), "quality"), "best");

    // a movie has no next episode; previous is not supported at all
    assert!(env.err(&["next"]).contains("no next episode"));
    let e = env.err(&["prev"]);
    assert!(e.contains("previous is not supported by primevideo"), "{e}");

    let shot = env.path("primevideo.png");
    env.ok(&["screenshot", shot.to_str().unwrap()]);
    assert!(is_png(&shot));
    env.ok(&["pause"]);
    env.ok(&["close"]);
}

#[test]
#[ignore = "needs a Prime Video login, network and windows; run with --ignored"]
fn primevideo_series_next_episode() {
    let Some(env) = env() else { return };
    let v = open(&env, &[SERIES]);
    assert_eq!(p(&v, "type"), "TV Show");
    let next = p(&v, "next_episode");
    assert!(next["title_id"].is_string(), "{v}");
    let n = env.ok(&["next"]);
    assert_eq!(p(&n, "title_id"), next["title_id"]);
    assert_eq!(p(&n, "title"), next["title"]);
    assert_eq!(p(&n, "state"), "playing");
    env.ok(&["pause"]);
    env.ok(&["close"]);
}

#[test]
#[ignore = "needs a Prime Video login, network and windows; run with --ignored"]
fn primevideo_japan() {
    let Some(env) = env() else { return };
    let auth = env.ok(&["auth", "status", "primevideo"]);
    let sites = &auth["services"][0]["sites"];
    assert_eq!(
        (sites["us"].clone(), sites["jp"].clone()),
        (Value::Bool(true), Value::Bool(true)),
        "{auth}"
    );
    // Reacher on amazon.co.jp (the path has a display-language prefix).
    let v = open(
        &env,
        &[
            "https://www.amazon.co.jp/-/en/gp/video/detail/B09R26WLZ5",
            "--start",
            "5:00",
            "--subtitles",
            "ja",
        ],
    );
    assert!(
        p(&v, "url")
            .as_str()
            .unwrap()
            .starts_with("https://www.amazon.co.jp/"),
        "{v}"
    );
    assert_eq!(p(&v, "type"), "TV Show");
    no_ad(&env);
    let s = env.ok(&["status"]);
    assert!((300.0..330.0).contains(&f(&p(&s, "current_time"))), "{s}");
    assert_eq!(p(&s, "subtitles")["language"], "ja-jp", "{s}");
    assert_eq!(p(&env.ok(&["pause"]), "state"), "paused");
    assert!((f(&p(&env.ok(&["seek", "10:00"]), "current_time")) - 600.0).abs() <= 1.0);
    assert!(p(&env.ok(&["subtitles", "off"]), "subtitles").is_null());
    env.ok(&["close"]);
}

#[test]
#[ignore = "needs a Prime Video login, network and windows; run with --ignored"]
fn primevideo_urls() {
    let Some(env) = env() else { return };
    // Non-title Amazon pages are refused.
    let e = env.err(&["open", "https://www.amazon.com/s?k=usb+cable"]);
    assert!(e.contains("not a Prime Video title URL"), "{e}");
    // The failed open closed its window.
    assert_eq!(
        env.ok(&["server", "status"])["player"],
        serde_json::Value::Null
    );
    // primevideo.com and /dp/ links open the amazon.com detail page; --paused works.
    let v = open(
        &env,
        &[
            "https://www.primevideo.com/detail/0HO80FV4Z40LP5NE2D9K7AQ0KD/ref=atv_sr_def_c_unkc__1_1_1",
            "--paused",
        ],
    );
    assert_eq!(p(&v, "title"), "Project Hail Mary");
    assert_eq!(p(&v, "state"), "paused");
    assert!(
        p(&v, "url")
            .as_str()
            .unwrap()
            .starts_with("https://www.amazon.com/gp/video/detail/0HO80FV4Z40LP5NE2D9K7AQ0KD"),
        "{v}"
    );
    env.ok(&["close"]);
    let v = open(
        &env,
        &[&MOVIE.replace("/gp/video/detail/", "/dp/"), "--paused"],
    );
    assert_eq!(p(&v, "title"), "Project Hail Mary");
    env.ok(&["close"]);
}

/// Results belong to the query: two different queries each find their own title.
#[test]
#[ignore]
fn search_matches_the_query() {
    if std::env::var_os("TVCTL_E2E_PROFILE").is_none() {
        eprintln!("skipped: set TVCTL_E2E_PROFILE to a logged-in tvctl data dir");
        return;
    }
    let env = Env::with_profile();
    env.up();
    for (query, name) in [("The Boys", "The Boys"), ("Fallout", "Fallout")] {
        let r = env.ok(&["search", "primevideo", query, "--limit", "5"]);
        common::assert_search_results(&r["results"]);
        common::assert_search_finds(&r["results"], name, 3);
    }
}
