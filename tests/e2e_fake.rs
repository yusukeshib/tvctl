//! End-to-end tests with the fake plugin: real server, real player window
//! (Google Chrome), no network. They open windows on the desktop, so they are
//! ignored by default:
//!
//!     cargo test --test e2e_fake -- --ignored --test-threads=1

mod common;

use std::time::Duration;

use common::{Env, eventually, f, is_png};
use serde_json::{Value, json};

fn open(env: &Env, path: &str, extra: &[&str]) -> Value {
    let url = env.url(path);
    let mut args = vec!["open", url.as_str()];
    args.extend_from_slice(extra);
    env.ok(&args)
}

fn player(v: &Value, key: &str) -> Value {
    v["player"][key].clone()
}

/// The (x, y, w, h) outer frame of the window.
fn frame(v: &Value) -> (f64, f64, f64, f64) {
    let w = &v["window"];
    (
        f(&w["position"]["x"]),
        f(&w["position"]["y"]),
        f(&w["outer_size"]["width"]),
        f(&w["outer_size"]["height"]),
    )
}

/// Asserts the window's outer frame equals `expected` (x, y, w, h) within 2 px.
fn assert_frame(v: &Value, expected: (f64, f64, f64, f64), what: &str) {
    let got = frame(v);
    let close = |a: f64, b: f64| (a - b).abs() <= 2.0;
    assert!(
        close(got.0, expected.0)
            && close(got.1, expected.1)
            && close(got.2, expected.2)
            && close(got.3, expected.3),
        "{what}: frame {got:?}, expected {expected:?}"
    );
}

fn work_area(v: &Value) -> (f64, f64, f64, f64) {
    let wa = &v["window"]["work_area"];
    (f(&wa["x"]), f(&wa["y"]), f(&wa["width"]), f(&wa["height"]))
}

/// Entries in the player window's history (1 in a new window).
fn history_length(env: &Env) -> u64 {
    env.ok(&["__eval", "history.length"]).as_u64().unwrap()
}

/// Whether the window shows the home.
fn at_home(env: &Env) -> bool {
    env.run(&["__eval", "location.protocol"])
        .is_ok_and(|v| v == "data:")
}

/// Middle of a control of the bar or the home (`ui`), if it is shown.
fn place(env: &Env, ui: &str, name: &str) -> Option<(f64, f64)> {
    let tree = env.run(&["__cdp", "Page.getFrameTree", "{}"]).ok()?;
    let frame = &tree["frameTree"]["frame"]["id"];
    let params = json!({ "frameId": frame, "worldName": "tvctl" }).to_string();
    let world = env
        .run(&["__cdp", "Page.createIsolatedWorld", &params])
        .ok()?;
    let params = json!({
        "expression": format!("globalThis.{ui} && {ui}.where({})", json!(name)),
        "contextId": world["executionContextId"],
        "returnByValue": true,
    })
    .to_string();
    let r = env.run(&["__cdp", "Runtime.evaluate", &params]).ok()?;
    let v = &r["result"]["value"];
    Some((v[0].as_f64()?, v[1].as_f64()?))
}

fn mouse(env: &Env, ty: &str, x: f64, y: f64) {
    let button = if ty == "mouseMoved" { "none" } else { "left" };
    let params = json!({ "type": ty, "x": x, "y": y, "button": button, "clickCount": 1 });
    // The page may be replaced before the button is released.
    let _ = env.run(&["__cdp", "Input.dispatchMouseEvent", &params.to_string()]);
}

fn no_player(env: &Env) -> bool {
    env.ok(&["server", "status"])["player"].is_null()
}

#[test]
#[ignore = "opens windows; run with --ignored"]
fn server_lifecycle() {
    let env = Env::new();
    assert_eq!(env.ok(&["server", "status"])["running"], false);
    let up = env.ok(&["server", "up"]);
    assert_eq!(up["already_running"], false);
    assert!(up["pid"].as_u64().unwrap() > 0);
    assert!(up["player"].is_null(), "{up}");
    assert_eq!(env.ok(&["server", "up"])["already_running"], true);
    let st = env.ok(&["server", "status"]);
    assert_eq!(st["running"], true);
    assert!(st["player"].is_null());
    open(&env, "/video/1", &[]);
    assert_eq!(
        env.ok(&["server", "status"])["player"],
        json!({ "service": "fake", "title": "Fake video" })
    );
    let down = env.ok(&["server", "down"]);
    assert_eq!(down, json!({ "running": false, "was_running": true }));
    assert_eq!(env.ok(&["server", "down"])["was_running"], false);
    assert!(env.err(&["status"]).contains("not running"));
    // Shutting down closed the player.
    env.up();
    assert!(no_player(&env));
}

/// A server whose Chrome could not use the login keychain would lose tvctl's
/// logins, so `server up` refuses to start one.
#[test]
fn server_up_needs_the_keychain() {
    let env = Env::new();
    let e = env
        .run_with_env(
            &["server", "up"],
            &[("TVCTL_TEST_KEYCHAIN_UNAVAILABLE", "1")],
        )
        .unwrap_err();
    assert!(
        e.contains("login keychain") && e.contains("own screen"),
        "{e}"
    );
    assert!(!running(&env), "a server was started");
}

fn running(env: &Env) -> bool {
    env.ok(&["server", "status"])["running"] == true
}

/// Only `server up` starts the server: without it, commands that need one fail
/// and leave it stopped.
#[test]
fn commands_do_not_start_the_server() {
    let env = Env::new();
    for args in [
        vec!["open", "https://www.youtube.com/watch?v=x"],
        vec!["status"],
        vec!["stop"],
        vec!["auth", "status"],
        vec!["auth", "login", "fake"],
    ] {
        let e = env.err(&args);
        assert!(
            e.contains("not running") && e.contains("server up"),
            "{args:?}: {e}"
        );
        assert!(!running(&env), "{args:?} started the server");
    }
    // Cast settings are saved without starting the server.
    let s = env.ok(&["cast", "on", "--name", "test"]);
    assert_eq!(
        (s["enabled"].clone(), s["server_running"].clone()),
        (json!(true), json!(false))
    );
    assert_eq!(s["in_player"], false);
    assert!(env.err(&["cast", "code"]).contains("not running"));
    assert!(!running(&env), "cast started the server");
    env.ok(&["cast", "off"]);
}

/// Playing and stopping never stops the server, even when the user closes the
/// window.
#[test]
#[ignore = "opens windows; run with --ignored"]
fn server_stays_up_without_a_player() {
    let env = Env::new();
    env.up();
    open(&env, "/video/1", &[]);
    assert_eq!(env.ok(&["stop"]), json!({ "stopped": true }));
    std::thread::sleep(Duration::from_millis(1500));
    assert!(running(&env), "ended after stop");
    // The fake login page closes its own window, as a user closing it would.
    let _ = env.run(&["open", &env.url("/login")]);
    eventually("the window closed", Duration::from_secs(15), || {
        no_player(&env)
    });
    std::thread::sleep(Duration::from_millis(1500));
    assert!(running(&env), "stopped after the user closed the window");
    assert_eq!(env.ok(&["server", "up"])["already_running"], true);
}

#[test]
#[ignore = "opens windows; run with --ignored"]
fn plugins_listing() {
    let env = Env::new();
    let v = env.ok(&["plugins"]);
    let names: Vec<&str> = v["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"fake") && names.contains(&"youtube"),
        "{names:?}"
    );
    let fake = v["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "fake")
        .unwrap();
    assert!(fake.get("backends").is_none(), "{fake}");
    assert!(fake["source"].as_str().unwrap().ends_with("plugins/fake"));
}

#[test]
#[ignore = "opens windows; run with --ignored"]
fn open_errors() {
    let env = Env::new();
    env.up();
    assert!(
        env.err(&["open", "https://unknown.example/v"])
            .contains("no plugin handles unknown.example")
    );
    assert!(
        env.err(&["open", "ftp://127.0.0.1/v"])
            .contains("not a web URL")
    );
    let url = env.url("/v");
    assert!(
        env.err(&["open", &url, "--start", "later"])
            .contains("invalid time")
    );
    // An open whose adapter fails leads to the home, also when it replaced
    // what the window showed.
    for _ in 0..2 {
        let e = env.err(&["open", &env.url("/v?fail=1")]);
        assert!(e.contains("fake open failure"), "{e}");
        assert!(no_player(&env));
        open(&env, "/video/1", &[]);
    }
    env.ok(&["stop"]);
    for cmd in [vec!["play"], vec!["seek", "10"]] {
        let e = env.err(&cmd);
        assert!(e.contains("nothing is playing"), "{cmd:?}: {e}");
    }
}

/// Every player command.
#[test]
#[ignore = "opens windows; run with --ignored"]
fn playback() {
    let env = Env::new();
    env.up();

    // open with every option
    let v = open(&env, "/video/1", &["--start", "1:30", "--subtitles", "ja"]);
    assert!(v.get("id").is_none() && v.get("backend").is_none(), "{v}");
    assert_eq!(v["service"], "fake");
    assert_eq!(player(&v, "opened")["url"], env.url("/video/1"));
    assert_eq!(player(&v, "opened")["start"], 90.0);
    assert_eq!(player(&v, "state"), "playing");
    let v = env.ok(&["window", "--size", "640x360", "--position", "100,120"]);
    assert_eq!(player(&env.ok(&["pause"]), "state"), "paused");
    assert_eq!(player(&v, "current_time"), 90.0);
    assert_eq!(player(&v, "subtitles"), "ja");
    assert_eq!(f(&v["window"]["size"]["width"]), 640.0);
    assert_eq!(f(&v["window"]["size"]["height"]), 360.0);
    assert_eq!(f(&v["window"]["position"]["x"]), 100.0);
    assert_eq!(f(&v["window"]["position"]["y"]), 120.0);
    assert!(v["window"].get("on_top").is_none(), "{v}");

    // status / play / pause / toggle
    let st = env.ok(&["status"]);
    assert_eq!(player(&st, "title"), "Fake video");
    assert_eq!(player(&env.ok(&["play"]), "state"), "playing");
    assert_eq!(player(&env.ok(&["pause"]), "state"), "paused");
    assert_eq!(player(&env.ok(&["toggle"]), "state"), "playing");
    assert_eq!(player(&env.ok(&["toggle"]), "state"), "paused");

    // next / previous
    assert_eq!(player(&env.ok(&["next"]), "item"), 1);
    assert_eq!(player(&env.ok(&["next"]), "item"), 2);
    assert_eq!(player(&env.ok(&["prev"]), "item"), 1);
    env.ok(&["seek", "90"]);

    // seeking: absolute, relative, clamped, forward/back defaults
    let t = |args: &[&str]| f(&player(&env.ok(args), "current_time"));
    assert_eq!(t(&["seek", "1:00"]), 60.0);
    assert_eq!(t(&["seek", "+10"]), 70.0);
    assert_eq!(t(&["seek", "-1m"]), 10.0);
    assert_eq!(t(&["seek", "-100"]), 0.0);
    assert_eq!(t(&["seek", "9999"]), 600.0);
    assert_eq!(t(&["seek", "1m30s"]), 90.0);
    assert_eq!(t(&["forward"]), 100.0);
    assert_eq!(t(&["forward", "30"]), 130.0);
    assert_eq!(t(&["back"]), 120.0);
    assert_eq!(t(&["back", "1:00"]), 60.0);

    // subtitles
    let list = env.ok(&["subtitles", "list"]);
    assert_eq!(player(&list, "tracks").as_array().unwrap().len(), 2);
    assert_eq!(
        player(&env.ok(&["subtitles", "off"]), "subtitles"),
        Value::Null
    );
    assert_eq!(player(&env.ok(&["subtitles", "on"]), "subtitles"), "en");
    assert_eq!(player(&env.ok(&["subtitles", "ja"]), "subtitles"), "ja");
    assert!(
        env.err(&["subtitles", "xx"])
            .contains("no subtitles for \"xx\"")
    );

    // audio tracks
    assert_eq!(
        player(&env.ok(&["audio", "list"]), "audio_tracks"),
        json!(["en", "ja"])
    );
    assert_eq!(player(&env.ok(&["audio", "ja"]), "audio"), "ja");
    assert!(env.err(&["audio", "fr"]).contains("no audio track"));

    // volume / mute / speed / quality
    assert_eq!(player(&env.ok(&["volume", "30"]), "volume"), 30);
    assert_eq!(player(&env.ok(&["mute"]), "muted"), true);
    assert_eq!(player(&env.ok(&["unmute"]), "muted"), false);
    assert_eq!(player(&env.ok(&["speed", "1.5"]), "playback_rate"), 1.5);
    assert_eq!(player(&env.ok(&["quality", "hd1080"]), "quality"), "hd1080");
    assert!(env.err(&["quality", "hd2160"]).contains("not available"));

    // screenshot
    let shot = env.path("shot.png");
    let s = env.ok(&["screenshot", shot.to_str().unwrap()]);
    assert_eq!(s["path"], shot.to_str().unwrap());
    assert!(is_png(&shot), "screenshot is not a PNG");

    // close
    assert_eq!(env.ok(&["stop"]), json!({ "stopped": true }));
    assert!(env.ok(&["status"])["player"].is_null());
    assert!(no_player(&env));
}

/// Window size, position, every layout preset and fullscreen.
#[test]
#[ignore = "opens windows; run with --ignored"]
fn window() {
    let env = Env::new();
    env.up_windowed();
    let v = open(&env, "/video/1", &[]);
    // Default window: 960x540 video area, centered.
    assert_eq!(f(&v["window"]["size"]["width"]), 960.0);
    assert_eq!(f(&v["window"]["size"]["height"]), 540.0);
    let (x, y, w, h) = work_area(&v);
    let ow = f(&v["window"]["outer_size"]["width"]);
    let oh = f(&v["window"]["outer_size"]["height"]);
    assert_frame(
        &v,
        (x + (w - ow) / 2.0, y + (h - oh) / 2.0, ow, oh),
        "default center",
    );

    // size and position
    let v = env.ok(&["window", "--size", "800x450", "--position", "40,60"]);
    assert_eq!(f(&v["window"]["size"]["width"]), 800.0);
    assert_eq!(f(&v["window"]["size"]["height"]), 450.0);
    assert_eq!(f(&v["window"]["position"]["x"]), 40.0);
    assert_eq!(f(&v["window"]["position"]["y"]), 60.0);

    // every region preset
    let (hw, hh) = (w / 2.0, h / 2.0);
    for (layout, expected) in [
        ("left", (x, y, hw, h)),
        ("right", (x + hw, y, hw, h)),
        ("top", (x, y, w, hh)),
        ("bottom", (x, y + hh, w, hh)),
        ("top-left", (x, y, hw, hh)),
        ("top-right", (x + hw, y, hw, hh)),
        ("bottom-left", (x, y + hh, hw, hh)),
        ("bottom-right", (x + hw, y + hh, hw, hh)),
        ("maximize", (x, y, w, h)),
    ] {
        let v = env.ok(&["window", "--layout", layout]);
        assert_frame(&v, expected, layout);
    }

    // anchored size (picture-in-picture style) and center
    let v = env.ok(&["window", "--layout", "bottom-right", "--size", "480x270"]);
    assert_eq!(f(&v["window"]["size"]["width"]), 480.0);
    assert_eq!(f(&v["window"]["size"]["height"]), 270.0);
    let (ow, oh) = (
        f(&v["window"]["outer_size"]["width"]),
        f(&v["window"]["outer_size"]["height"]),
    );
    assert_frame(&v, (x + w - ow, y + h - oh, ow, oh), "bottom-right 480x270");
    let v = env.ok(&["window", "--layout", "center"]);
    assert_frame(
        &v,
        (x + (w - ow) / 2.0, y + (h - oh) / 2.0, ow, oh),
        "center",
    );

    // fullscreen on / off / toggle, and a layout leaves fullscreen
    let fullscreen = || env.ok(&["status"])["window"]["fullscreen"].clone();
    env.ok(&["fullscreen", "on"]);
    eventually("fullscreen on", Duration::from_secs(5), || {
        fullscreen() == true
    });
    env.ok(&["fullscreen", "off"]);
    eventually("fullscreen off", Duration::from_secs(5), || {
        fullscreen() == false
    });
    std::thread::sleep(Duration::from_secs(1));
    env.ok(&["fullscreen"]);
    eventually("fullscreen toggled on", Duration::from_secs(5), || {
        fullscreen() == true
    });
    std::thread::sleep(Duration::from_secs(1));
    let v = env.ok(&["window", "--layout", "left"]);
    assert_eq!(v["window"]["fullscreen"], false);
    assert_frame(&v, (x, y, hw, h), "left after fullscreen");
    // The WebView backend's always-on-top is gone.
    assert!(env.err(&["window", "--on-top", "on"]).contains("on-top"));

    // `open` leaves the window as it is: in its place, or fullscreen.
    let v = open(&env, "/video/2", &[]);
    assert_frame(&v, (x, y, hw, h), "open keeps the place");
    env.ok(&["fullscreen", "on"]);
    std::thread::sleep(Duration::from_secs(1));
    open(&env, "/video/3", &[]);
    assert_eq!(fullscreen(), true);
    // So does the home, and what plays next.
    env.ok(&["stop"]);
    assert_eq!(fullscreen(), true);
    open(&env, "/video/4", &[]);
    eventually("still fullscreen", Duration::from_secs(5), || {
        fullscreen() == true
    });
    std::thread::sleep(Duration::from_secs(1));
    env.ok(&["fullscreen", "off"]);
    eventually("fullscreen off", Duration::from_secs(5), || {
        fullscreen() == false
    });
    assert_frame(&env.ok(&["status"]), (x, y, hw, h), "left again");
    env.ok(&["stop"]);
}

/// There is one player window: `open` replaces what it shows in place.
#[test]
#[ignore = "opens windows; run with --ignored"]
fn open_replaces_content_in_the_same_window() {
    let env = Env::new();
    env.up_windowed();
    open(&env, "/video/1", &[]);
    let a = env.ok(&["window", "--size", "640x360", "--position", "100,120"]);
    assert_eq!(history_length(&env), 1);
    env.ok(&["seek", "30"]);

    // Same window (one more history entry), same place and size, new content.
    let b = open(&env, "/video/2", &[]);
    assert_eq!(history_length(&env), 2);
    assert_eq!(frame(&b), frame(&a));
    assert_eq!(player(&b, "opened")["url"], env.url("/video/2"));
    assert_eq!(player(&b, "current_time"), 0.0);
    assert_eq!(f(&player(&env.ok(&["status"]), "current_time")), 0.0);

    // The same URL again reloads it (the adapter opens it afresh).
    env.ok(&["seek", "40"]);
    let again = open(&env, "/video/2", &[]);
    assert_eq!(player(&again, "current_time"), 0.0);

    // Another plugin in the same window: its declarations apply.
    let limited = env.url("/v").replace("127.0.0.1", "localhost");
    let c = env.ok(&["open", &limited]);
    assert_eq!(c["service"], "limited");
    assert_eq!(frame(&c), frame(&a));
    assert!(
        env.err(&["pause"])
            .contains("pause is not supported by limited")
    );
    // Its adapter is loaded into new documents of the window (after a reload).
    env.ok(&["__eval", "setTimeout(() => location.reload(), 0), 1"]);
    eventually("the adapter after reload", Duration::from_secs(10), || {
        env.run(&["status"])
            .is_ok_and(|v| v["player"]["title"] == "Fake video")
    });

    // After `stop`, the home is in the same place, and so is what plays next.
    let placed = env.ok(&["window", "--size", "500x300", "--position", "50,70"]);
    env.ok(&["stop"]);
    let d = open(&env, "/video/4", &[]);
    assert_eq!(history_length(&env), 1);
    assert_frame(&d, frame(&placed), "in its place after the home");
}

#[test]
#[ignore = "opens windows; run with --ignored"]
fn undeclared_actions_are_refused() {
    let env = Env::new();
    env.up();
    let url = env.url("/v").replace("127.0.0.1", "localhost");
    assert_eq!(env.ok(&["open", &url])["service"], "limited");
    // Declared actions work; `status` is always available.
    env.ok(&["status"]);
    env.ok(&["play"]);
    // Undeclared ones are refused by the server with the supported list.
    let e = env.err(&["seek", "10"]);
    assert!(
        e.contains("seek is not supported by limited; supported: status, play"),
        "{e}"
    );
    let e = env.err(&["prev"]);
    assert!(e.contains("previous is not supported"), "{e}");
    // `plugins` exposes the declarations.
    let plugins = env.ok(&["plugins"]);
    let limited = plugins["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "limited")
        .unwrap();
    assert_eq!(limited["actions"], json!(["play"]));
    assert!(limited.get("unsupported_actions").is_none(), "{limited}");
}

#[test]
fn duck_settings_are_saved_without_a_server() {
    let env = Env::new();
    let s = env.ok(&["duck", "status"]);
    assert_eq!(s["enabled"], false, "{s}");
    assert_eq!(s["server_running"], false, "{s}");
    let s = env.ok(&["duck", "on", "--level", "20", "--apps", "ChatGPT,zoom.us"]);
    assert_eq!(s["enabled"], true, "{s}");
    let s = env.ok(&["duck", "status"]);
    assert_eq!(s["level"], 20, "{s}");
    assert_eq!(s["apps"], json!(["ChatGPT", "zoom.us"]), "{s}");
    // `off` keeps the other settings for the next `on`.
    let s = env.ok(&["duck", "off"]);
    assert_eq!(s["enabled"], false, "{s}");
    assert_eq!(s["level"], 20, "{s}");
    assert!(env.ok(&["duck", "apps"])["apps"].is_array());
    assert!(env.err(&["duck", "on", "--level", "101"]).contains("101"));
}

/// The ducking hook lowers what a page plays without changing the volume the
/// page sees. (The audio tap itself needs a person to grant a permission, so it
/// is not tested here.)
#[test]
#[ignore = "opens windows; run with --ignored"]
fn duck_hook_scales_media_volume_invisibly() {
    let env = Env::new();
    env.up();
    assert_eq!(env.ok(&["duck", "status"])["server_running"], true);
    open(&env, "/video/1", &[]);
    // Reload so the page starts with the hook installed before its own scripts.
    env.ok(&["__eval", "setTimeout(() => location.reload(), 0), 1"]);
    eventually("the hook after reload", Duration::from_secs(10), || {
        env.run(&["__eval", "typeof window.__tvctlDuck"]) == Ok(json!("object"))
    });
    let script = r#"(() => {
      const a = document.createElement("audio");
      document.body.appendChild(a);
      a.volume = 0.5;
      const d = window.__tvctlDuck;
      const r = [];
      d.set(0.1, 0);
      r.push(a.volume, d.actual(a));
      a.volume = 0.8;
      r.push(a.volume, d.actual(a));
      const b = new Audio();
      b.volume = 0.6;
      r.push(b.volume, d.actual(b));
      d.set(1, 0);
      r.push(a.volume, d.actual(a), d.actual(b));
      let error = null;
      try { a.volume = 2; } catch (e) { error = e.name; }
      r.push(error);
      return r.map((x) => typeof x === "number" ? Math.round(x * 1000) / 1000 : x);
    })()"#;
    assert_eq!(
        env.ok(&["__eval", script]),
        json!([
            0.5,
            0.05,
            0.8,
            0.08,
            0.6,
            0.06,
            0.8,
            0.8,
            0.6,
            "IndexSizeError"
        ])
    );
    // A fade ends at the target.
    let faded = r#"(async () => {
      const a = document.querySelector("audio");
      window.__tvctlDuck.set(0.25, 200);
      await new Promise((r) => setTimeout(r, 500));
      return [a.volume, Math.round(window.__tvctlDuck.actual(a) * 1000) / 1000];
    })()"#;
    assert_eq!(env.ok(&["__eval", faded]), json!([0.8, 0.2]));
}

#[test]
#[ignore = "opens an isolated Chrome window"]
fn fullscreen_cursor_idle() {
    let env = Env::new();
    env.up_windowed();
    open(&env, "/video/1", &[]);
    let hidden = || {
        env.ok(&[
            "__eval",
            "getComputedStyle(document.body).cursor === 'none'",
        ]) == true
    };
    std::thread::sleep(Duration::from_secs(11));
    assert!(!hidden(), "windowed cursor must stay visible");
    env.ok(&["fullscreen", "on"]);
    eventually(
        "native fullscreen media query",
        Duration::from_secs(5),
        || env.ok(&["__eval", "matchMedia('(display-mode: fullscreen)').matches"]) == true,
    );
    // Let the native fullscreen animation (and its mouse events) finish.
    std::thread::sleep(Duration::from_secs(2));
    // Use a known position so synthetic stationary moves cannot reset the timer.
    env.ok(&[
        "__eval",
        "window.dispatchEvent(new MouseEvent('mousemove', {screenX: 100, screenY: 100}))",
    ]);
    std::thread::sleep(Duration::from_secs(9));
    assert!(!hidden(), "cursor must not hide before ten seconds");
    eventually(
        "idle fullscreen cursor hidden",
        Duration::from_secs(4),
        hidden,
    );
    env.ok(&[
        "__eval",
        "window.dispatchEvent(new MouseEvent('mousemove', {screenX: 101, screenY: 100}))",
    ]);
    assert!(!hidden(), "movement must restore the cursor immediately");
    eventually("cursor hides again", Duration::from_secs(12), hidden);
    env.ok(&["fullscreen", "off"]);
    eventually("native fullscreen exited", Duration::from_secs(15), || {
        env.ok(&["status"])["window"]["fullscreen"] == false
    });
    eventually("windowed cursor restored", Duration::from_secs(15), || {
        !hidden()
    });
    env.ok(&["stop"]);
}

fn blackout(env: &Env) -> bool {
    env.ok(&["status"])["window"]["blackout"]
        .as_bool()
        .expect("window.blackout")
}

/// A paused player turns black after `TVCTL_BLACKOUT_SECS`; playing again or a
/// player command removes it, and the wait starts again.
#[test]
#[ignore = "opens windows; run with --ignored"]
fn blackout_while_paused() {
    let env = Env::new();
    env.run_with_env(&["server", "up"], &[("TVCTL_BLACKOUT_SECS", "1")])
        .unwrap();
    open(&env, "/video/1", &[]);
    let v = env.ok(&["pause"]);
    assert_eq!(v["window"]["blackout"], false);
    let wait = Duration::from_secs(10);
    eventually("blackout while paused", wait, || blackout(&env));

    // Playing removes it and keeps it off.
    env.ok(&["play"]);
    eventually("no blackout after play", wait, || !blackout(&env));
    std::thread::sleep(Duration::from_millis(2500));
    assert!(!blackout(&env), "black while playing");

    // Any player command removes it; still paused, it comes back.
    env.ok(&["pause"]);
    eventually("blackout after pause", wait, || blackout(&env));
    env.ok(&["seek", "+5"]);
    eventually("no blackout after a command", wait, || !blackout(&env));
    eventually("blackout again", wait, || blackout(&env));

    // Mouse input on the overlay removes it; synthetic moves of a resting
    // pointer (same position) do not.
    let fire = |ty: &str, x: i32| {
        let script = format!(
            "document.getElementById('__tvctl_blackout').dispatchEvent(new MouseEvent('{ty}', \
             {{bubbles: true, cancelable: true, screenX: {x}, screenY: 100}})), \
             window.__tvctlBlackout.shown"
        );
        env.ok(&["__eval", &script])
    };
    assert_eq!(fire("mousemove", 100), json!(true));
    assert_eq!(fire("mousemove", 101), json!(true));
    assert_eq!(fire("mousemove", 120), json!(false));
    eventually("blackout after the mouse", wait, || blackout(&env));
    assert_eq!(fire("mousedown", 120), json!(false));

    // A new open in the same window starts without blackout and still gets it.
    open(&env, "/video/2", &[]);
    let v = env.ok(&["pause"]);
    assert_eq!(v["window"]["blackout"], false);
    eventually("blackout in the replaced page", wait, || blackout(&env));
}

#[test]
#[ignore = "opens windows; run with --ignored"]
fn eval() {
    let env = Env::new();
    env.up();
    open(&env, "/video/1", &[]);
    assert_eq!(env.ok(&["__eval", "Promise.resolve(6 * 7)"]), json!(42));
    assert_eq!(env.ok(&["__eval", "document.title"]), json!(""));
    assert!(
        env.err(&["__eval", "throw new Error('nope')"])
            .contains("nope")
    );
}

#[test]
#[ignore = "opens windows; run with --ignored"]
fn plugin_can_request_navigation() {
    let env = Env::new();
    env.up();
    // In a new window, and in the existing one.
    for _ in 0..2 {
        let v = open(&env, "/video/2?redirect=1", &[]);
        let at = player(&v, "url");
        let at = at.as_str().unwrap();
        assert!(at.contains("landed=1") && !at.contains("redirect"), "{at}");
    }
}

#[test]
#[ignore = "opens windows; run with --ignored"]
fn login() {
    let env = Env::new();
    env.up();
    let st = env.ok(&["auth", "status"]);
    assert!(
        st["services"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["service"] == "fake" && s["logged_in"] == false),
        "{st}"
    );
    // The fake login page sets the cookie and closes its window, which ends `auth login`.
    assert_eq!(
        env.ok(&["auth", "login", "fake"]),
        json!({ "service": "fake", "logged_in": true })
    );
    assert_eq!(
        env.ok(&["auth", "status", "fake"])["services"][0]["logged_in"],
        true
    );
    assert!(
        env.err(&["auth", "login", "nosuch"])
            .contains("no plugin named")
    );
}

#[test]
#[ignore = "opens windows; run with --ignored"]
fn window_closed_by_the_user_comes_back() {
    let env = Env::new();
    env.up_windowed();
    let placed = env.ok(&["window", "--size", "640x360", "--position", "100,120"]);
    // The fake login page closes its own window, as a user closing it would.
    // The page may close before `open` finishes, so its result is not checked.
    let _ = env.run(&["open", &env.url("/login")]);
    eventually(
        "the window to close itself",
        Duration::from_secs(10),
        || no_player(&env),
    );
    assert!(env.ok(&["status"])["player"].is_null());
    // The home, in the same place.
    eventually("the home", Duration::from_secs(10), || at_home(&env));
    assert_frame(&env.ok(&["status"]), frame(&placed), "the new window");
    // Also when Chrome quits.
    let _ = env.run(&["__cdp", "Browser.close", "{}"]);
    std::thread::sleep(Duration::from_secs(2));
    eventually(
        "the home after Chrome quit",
        Duration::from_secs(20),
        || at_home(&env),
    );
    let v = open(&env, "/video/1", &[]);
    assert_eq!(player(&v, "loaded"), true);
    assert_eq!(history_length(&env), 1);
}

fn cover(env: &Env) -> bool {
    env.run(&[
        "__eval",
        "!!(window.__tvctlLoading && window.__tvctlLoading.shown)",
    ])
    .is_ok_and(|v| v.to_string().contains("true"))
}

/// A spinner covers the player from `open` until it is done.
#[test]
#[ignore = "opens windows; run with --ignored"]
fn loading_cover() {
    let env = Env::new();
    env.up();
    // In a new window, and in the existing one.
    for _ in 0..2 {
        std::thread::scope(|s| {
            let open = s.spawn(|| open(&env, "/video/1?slow=1", &[]));
            eventually("cover while loading", Duration::from_secs(20), || {
                cover(&env)
            });
            if let Some(dir) = std::env::var_os("TVCTL_E2E_SHOTS") {
                let shot = std::path::Path::new(&dir).join("loading.png");
                // Refused while the page changes.
                eventually("screenshot", Duration::from_secs(3), || {
                    env.run(&["screenshot", shot.to_str().unwrap()]).is_ok()
                });
            }
            open.join().unwrap();
        });
        assert!(!cover(&env), "covered after open");
    }
    // What an open needs first fails: the player goes on, uncovered.
    let e = env.err(&["open", "https://regional.example/v"]);
    assert!(e.contains("jp"), "{e}");
    assert_eq!(player(&env.ok(&["status"]), "state"), "playing");
    assert!(!cover(&env), "covered after a failed open");
}

/// Trusted input, as from the user's hands.
fn key(env: &Env, code: &str, key: &str) {
    for ty in ["rawKeyDown", "keyUp"] {
        let params = json!({ "type": ty, "code": code, "key": key });
        env.ok(&["__cdp", "Input.dispatchKeyEvent", &params.to_string()]);
    }
}

fn click(env: &Env, count: u32) {
    for n in 1..=count {
        for ty in ["mousePressed", "mouseReleased"] {
            let params =
                json!({ "type": ty, "x": 200, "y": 200, "button": "left", "clickCount": n });
            env.ok(&["__cdp", "Input.dispatchMouseEvent", &params.to_string()]);
        }
    }
}

/// The site sees no input; tvctl turns it into its own actions.
#[test]
#[ignore = "opens windows; run with --ignored"]
fn input_control() {
    let env = Env::new();
    env.run_with_env(&["server", "up"], &[("TVCTL_BLACKOUT_SECS", "3")])
        .unwrap();
    env.ok(&["fullscreen", "off"]);
    open(&env, "/video/1", &[]);
    env.ok(&[
        "__eval",
        "window.seen = []; for (const t of ['keydown', 'keyup', 'pointerdown', 'mousedown', 'mousemove', 'click', 'dblclick', 'wheel', 'contextmenu']) window.addEventListener(t, (e) => window.seen.push(t), true); 1",
    ]);
    let seen = || env.ok(&["__eval", "window.seen"]);
    let status = |k: &str| player(&env.ok(&["status"]), k);
    let wait = Duration::from_secs(5);
    let becomes = |k: &str, v: Value| eventually(&format!("{k} {v}"), wait, || status(k) == v);

    click(&env, 1);
    becomes("state", json!("paused"));
    click(&env, 1);
    becomes("state", json!("playing"));
    key(&env, "Space", " ");
    key(&env, "KeyK", "k");
    let wheel = json!({ "type": "mouseWheel", "x": 200, "y": 200, "deltaX": 0, "deltaY": 50 });
    env.ok(&["__cdp", "Input.dispatchMouseEvent", &wheel.to_string()]);
    let fullscreen = || env.ok(&["status"])["window"]["fullscreen"] == true;
    env.ok(&["fullscreen", "on"]);
    eventually("fullscreen", Duration::from_secs(10), fullscreen);
    std::thread::sleep(Duration::from_secs(1));
    click(&env, 2);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(status("state"), "paused", "a double click is one click");
    env.ok(&["play"]);
    env.ok(&["fullscreen", "off"]);
    eventually("windowed", Duration::from_secs(10), || !fullscreen());
    assert_eq!(seen(), json!([]));

    // A click on the black screen only brings the picture back.
    env.ok(&["pause"]);
    eventually("blackout", Duration::from_secs(10), || blackout(&env));
    click(&env, 1);
    assert!(!blackout(&env));
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(status("state"), "paused");
    assert_eq!(seen(), json!([]));

    // Also after a reload.
    env.ok(&["__eval", "location.reload()"]);
    eventually("the reloaded page", Duration::from_secs(10), || {
        env.ok(&[
            "__eval",
            "!window.seen && document.readyState === 'complete'",
        ]) == true
    });
    env.ok(&[
        "__eval",
        "window.seen = []; for (const t of ['keydown', 'click']) window.addEventListener(t, (e) => window.seen.push(t), true); 1",
    ]);
    key(&env, "Space", " ");
    click(&env, 1);
    assert_eq!(seen(), json!([]));
}

/// The site does not notice the mouse over it, except over an ad's skip button.
#[test]
#[ignore = "opens windows; run with --ignored"]
fn hover_does_not_reach_the_site() {
    let env = Env::new();
    env.ok(&["server", "up"]);
    env.ok(&["fullscreen", "off"]);
    open(&env, "/video/1", &[]);
    env.ok(&[
        "__eval",
        "window.seen = []; for (const [cls, left] of [['logo', 100], ['x-skip-ad-button', 300]]) {
            const b = document.createElement('button');
            b.className = cls;
            b.style.cssText = `position:fixed;top:100px;left:${left}px;width:100px;height:100px;z-index:99999;pointer-events:auto`;
            for (const t of ['pointerenter', 'mouseenter', 'mouseleave', 'click']) b.addEventListener(t, () => window.seen.push(cls + ' ' + t));
            document.body.append(b);
        } 1",
    ]);
    // What `:hover` goes by; it is never set by the mouse of DevTools.
    let under = |x: u32| {
        let script = format!("document.elementFromPoint({x}, 150).className");
        env.ok(&["__eval", &script])
    };
    let seen = || env.ok(&["__eval", "window.seen"]);
    mouse(&env, "mouseMoved", 140.0, 140.0);
    mouse(&env, "mouseMoved", 150.0, 150.0);
    assert_eq!(under(150), "");
    mouse(&env, "mouseMoved", 250.0, 150.0);
    assert_eq!(seen(), json!([]));
    mouse(&env, "mouseMoved", 350.0, 150.0);
    assert_eq!(under(350), "x-skip-ad-button");
    mouse(&env, "mousePressed", 350.0, 150.0);
    mouse(&env, "mouseReleased", 350.0, 150.0);
    let seen = seen();
    let seen = seen.as_array().unwrap();
    assert!(seen.contains(&json!("x-skip-ad-button mouseenter")));
    assert!(seen.contains(&json!("x-skip-ad-button click")), "{seen:?}");

    // The site cannot drop it for good.
    env.ok(&[
        "__eval",
        "for (const s of document.querySelectorAll('html > style')) s.remove(); 1",
    ]);
    mouse(&env, "mouseMoved", 150.0, 150.0);
    assert_eq!(under(150), "");
}

/// The control bar: shown by the mouse, runs every kind of action.
#[test]
#[ignore = "opens windows; run with --ignored"]
fn control_bar() {
    let env = Env::new();
    env.up_windowed();
    open(&env, "/video/1", &[]);
    let mouse = |ty: &str, x: f64, y: f64| mouse(&env, ty, x, y);
    let place = |name: &str| place(&env, "__tvctlBar", name);
    let wait = Duration::from_secs(5);
    let press = |name: &str| {
        mouse("mouseMoved", 300.0, 200.0);
        mouse("mouseMoved", 310.0, 200.0);
        eventually(name, wait, || place(name).is_some());
        let (x, y) = place(name).unwrap();
        for ty in ["mouseMoved", "mousePressed", "mouseReleased"] {
            mouse(ty, x, y);
        }
    };
    let status = |k: &str| player(&env.ok(&["status"]), k);
    let becomes = |k: &str, v: Value| eventually(&format!("{k} {v}"), wait, || status(k) == v);

    assert!(place("toggle").is_none(), "hidden until the mouse moves");
    press("toggle");
    becomes("state", json!("paused"));
    press("forward");
    becomes("current_time", json!(10));
    press("next");
    becomes("item", json!(1));
    // The middle of the sliders.
    press("position");
    eventually("half", wait, || {
        (f(&status("current_time")) - 300.0).abs() < 5.0
    });
    press("volume");
    eventually("volume", wait, || {
        (f(&status("volume")) - 50.0).abs() <= 2.0
    });
    press("mute");
    becomes("muted", json!(true));
    press("subtitles");
    if let Some(dir) = std::env::var_os("TVCTL_E2E_SHOTS") {
        eventually("menu", wait, || place("item:\"ja\"").is_some());
        let shot = std::path::Path::new(&dir).join("bar.png");
        env.ok(&["screenshot", shot.to_str().unwrap()]);
    }
    press("item:\"ja\"");
    becomes("subtitles", json!("ja"));
    press("audio");
    press("item:\"ja\"");
    becomes("audio", json!("ja"));
    press("speed");
    press("item:1.5");
    becomes("playback_rate", json!(1.5));
    press("quality");
    press("item:\"hd1080\"");
    becomes("quality", json!("hd1080"));
    let fullscreen = || env.ok(&["status"])["window"]["fullscreen"] == true;
    press("fullscreen");
    eventually("fullscreen", Duration::from_secs(10), fullscreen);
    std::thread::sleep(Duration::from_secs(1));
    press("fullscreen");
    eventually("windowed", Duration::from_secs(10), || !fullscreen());
    // It goes when the mouse rests beside it.
    mouse("mouseMoved", 300.0, 150.0);
    eventually("bar hidden", wait, || place("toggle").is_none());
    // A service without an action has no button for it.
    open(&env, "/v", &[]);
    // The home comes over the player, which goes on.
    let home = || env.ok(&["status"])["home"] == true;
    let on_home = |name: &str| {
        eventually(name, wait, || {
            self::place(&env, "__tvctlHome", name).is_some()
        });
        let (x, y) = self::place(&env, "__tvctlHome", name).unwrap();
        for ty in ["mouseMoved", "mousePressed", "mouseReleased"] {
            mouse(ty, x, y);
        }
    };
    press("home");
    eventually("the home", wait, home);
    assert_eq!(status("state"), "playing");
    on_home("back");
    eventually("the video", wait, || !home());
    // The same from the command line.
    assert_eq!(env.ok(&["home", "on"])["home"], true);
    eventually("the home on screen", wait, || {
        self::place(&env, "__tvctlHome", "back").is_some()
    });
    if let Some(dir) = std::env::var_os("TVCTL_E2E_SHOTS") {
        let shot = std::path::Path::new(&dir).join("home-over-video.png");
        env.ok(&["screenshot", shot.to_str().unwrap()]);
    }
    assert_eq!(env.ok(&["home", "off"])["home"], false);
    eventually("the home gone", wait, || {
        self::place(&env, "__tvctlHome", "back").is_none()
    });
    // `open` takes it away too.
    env.ok(&["home", "on"]);
    assert_eq!(open(&env, "/video/2", &[])["home"], false);
    env.ok(&["home", "on"]);
    on_home("stop");
    eventually("the empty home", wait, || no_player(&env) && at_home(&env));
    assert!(env.err(&["home", "off"]).contains("nothing is playing"));
    assert_eq!(env.ok(&["home", "on"])["home"], true);
}

/// A command shows on screen what it did, also when it came from the command line.
#[test]
#[ignore = "opens windows; run with --ignored"]
fn feedback() {
    let env = Env::new();
    env.up_windowed();
    open(&env, "/video/1", &[]);
    let shown = |name: &str| {
        eventually(name, Duration::from_secs(5), || {
            place(&env, "__tvctlFlash", name).is_some()
        });
    };
    env.ok(&["pause"]);
    shown("pause");
    if let Some(dir) = std::env::var_os("TVCTL_E2E_SHOTS") {
        let shot = std::path::Path::new(&dir).join("flash.png");
        env.ok(&["pause"]);
        env.ok(&["screenshot", shot.to_str().unwrap()]);
    }
    env.ok(&["toggle"]);
    shown("play");
    env.ok(&["seek", "+10"]);
    shown("rotate-cw");
    env.ok(&["volume", "40"]);
    shown("volume-2");
    env.ok(&["mute"]);
    shown("volume-x");
    // Reading shows nothing.
    env.ok(&["subtitles", "list"]);
    std::thread::sleep(Duration::from_secs(1));
    shown("volume-x");
}

/// The window is there from `server up` on and shows the home while nothing plays.
#[test]
#[ignore = "opens windows; run with --ignored"]
fn home() {
    let env = Env::new();
    env.up_windowed();
    let v = env.ok(&["status"]);
    assert!(v["service"].is_null() && v["player"].is_null(), "{v}");
    assert_eq!(v["home"], true);
    assert!(at_home(&env));
    // Nothing to stop is fine.
    assert_eq!(env.ok(&["stop"]), json!({ "stopped": true }));

    // Its fullscreen button.
    let wait = Duration::from_secs(10);
    let fullscreen = || env.ok(&["status"])["window"]["fullscreen"] == true;
    let press = |name: &str| {
        eventually(name, wait, || place(&env, "__tvctlHome", name).is_some());
        let (x, y) = place(&env, "__tvctlHome", name).unwrap();
        for ty in ["mouseMoved", "mousePressed", "mouseReleased"] {
            mouse(&env, ty, x, y);
        }
    };
    eventually("windowed", wait, || !fullscreen());
    std::thread::sleep(Duration::from_secs(1));
    press("fullscreen");
    eventually("fullscreen", wait, fullscreen);
    std::thread::sleep(Duration::from_secs(1));
    press("fullscreen");
    eventually("windowed", wait, || !fullscreen());

    // What fails to open is told there.
    assert!(env.err(&["open", &env.url("/v?fail=1")]).contains("fake"));
    assert!(at_home(&env));
    eventually("the error", wait, || {
        place(&env, "__tvctlHome", "error").is_some()
    });
    if let Some(dir) = std::env::var_os("TVCTL_E2E_SHOTS") {
        let shot = std::path::Path::new(&dir).join("home.png");
        env.ok(&["screenshot", shot.to_str().unwrap()]);
    }

    // `stop` while something opens cancels it.
    std::thread::scope(|s| {
        let open = s.spawn(|| env.run(&["open", &env.url("/video/1?slow=1")]));
        eventually("opening", wait, || !no_player(&env));
        env.ok(&["stop"]);
        let e = open.join().unwrap().unwrap_err();
        assert!(e.contains("stopped while opening"), "{e}");
    });
    assert!(no_player(&env) && at_home(&env));
}

/// Searches from anywhere show on the home, and the home searches and opens too.
#[test]
#[ignore = "opens windows; run with --ignored"]
fn search_on_the_home() {
    let env = Env::new();
    env.up_windowed();
    let wait = Duration::from_secs(10);
    let shot = |name: &str| {
        if let Some(dir) = std::env::var_os("TVCTL_E2E_SHOTS") {
            // The pictures of the results.
            std::thread::sleep(Duration::from_secs(1));
            let shot = std::path::Path::new(&dir).join(name);
            env.ok(&["screenshot", shot.to_str().unwrap()]);
        }
    };
    let press = |name: &str| {
        eventually(name, wait, || place(&env, "__tvctlHome", name).is_some());
        let (x, y) = place(&env, "__tvctlHome", name).unwrap();
        for ty in ["mouseMoved", "mousePressed", "mouseReleased"] {
            mouse(&env, ty, x, y);
        }
    };
    let status = || env.ok(&["status"]);
    let found = |query: &str| {
        eventually(query, wait, || {
            let s = &status()["search"];
            s["query"] == query && s["searching"] == false
        });
        status()["search"].clone()
    };
    assert!(status()["search"].is_null());

    // From the command line, over what plays.
    open(&env, "/video/2", &[]);
    let r = env.ok(&["search", "fake", "first", "search"]);
    assert_eq!(r["results"].as_array().unwrap().len(), 10);
    let v = status();
    assert_eq!(v["home"], true);
    assert_eq!(v["player"]["state"], "playing");
    assert_eq!(v["search"]["results"], r["results"]);
    eventually("the results", wait, || {
        place(&env, "__tvctlHome", "card 10").is_some()
    });
    shot("search-over-video.png");
    env.ok(&["stop"]);
    eventually("the results on the empty home", wait, || {
        at_home(&env) && place(&env, "__tvctlHome", "card 10").is_some()
    });

    // Typed; the press on the field selects what is there.
    press("field");
    let text = json!({ "text": "日本語 typed" }).to_string();
    env.ok(&["__cdp", "Input.insertText", &text]);
    key(&env, "Enter", "Enter");
    let s = found("日本語 typed");
    assert_eq!(s["service"], "fake");
    assert_eq!(s["results"].as_array().unwrap().len(), 30);
    eventually("30 results", wait, || {
        place(&env, "__tvctlHome", "card 30").is_some()
    });
    shot("search.png");

    // Scrolling to the end brings more.
    let (x, y) = place(&env, "__tvctlHome", "card 1").unwrap();
    let wheel = json!({ "type": "mouseWheel", "x": x, "y": y, "deltaX": 0, "deltaY": 5000 });
    env.ok(&["__cdp", "Input.dispatchMouseEvent", &wheel.to_string()]);
    eventually("more results", wait, || {
        status()["search"]["results"].as_array().unwrap().len() == 60
    });

    // A result opens, and takes the home away.
    env.ok(&["search", "fake", "again"]);
    press("card 3");
    eventually("the result", Duration::from_secs(20), || {
        let v = status();
        v["home"] == false && v["player"]["state"] == "playing"
    });
    let url = env.ok(&["__eval", "location.pathname"]);
    assert!(url.to_string().contains("/video/3"), "{url}");

    // A failure is told there, and the next search takes its place.
    assert!(
        env.err(&["search", "fake", "fail"])
            .contains("fake search failure")
    );
    let v = status();
    assert_eq!(v["home"], true);
    assert!(
        v["search"]["error"]
            .as_str()
            .unwrap()
            .contains("fake search failure")
    );
    env.ok(&["search", "fake", "fine"]);
    assert!(status()["search"]["error"].is_null());
    // Pressing a service searches it for what the field has.
    eventually("the field", wait, || {
        place(&env, "__tvctlHome", "card 1").is_some()
    });
    press("service fake");
    eventually("30 of them", wait, || {
        status()["search"]["results"].as_array().unwrap().len() == 30
    });
    // An option of the service searches again; the command line moves the mark too.
    eventually("the default", wait, || {
        place(&env, "__tvctlHome", "picked relevance").is_some()
    });
    press("pick popular");
    eventually("the other order", wait, || {
        let s = &status()["search"];
        s["sort"] == "popular" && s["results"][0]["title"] == "fine popular1"
    });
    eventually("its mark", wait, || {
        place(&env, "__tvctlHome", "picked popular").is_some()
    });
    shot("options.png");
    env.ok(&["search", "fake", "fine", "--sort", "relevance"]);
    assert!(status()["search"]["sort"].is_null());
    eventually("the mark back", wait, || {
        place(&env, "__tvctlHome", "picked relevance").is_some()
    });
    // Enter in the emptied field takes the search away; so does the command line.
    press("field");
    let delete = json!({ "type": "keyDown", "code": "Backspace", "key": "Backspace",
                         "windowsVirtualKeyCode": 8, "commands": ["deleteBackward"] });
    env.ok(&["__cdp", "Input.dispatchKeyEvent", &delete.to_string()]);
    assert!(!status()["search"].is_null(), "only Enter does it");
    key(&env, "Enter", "Enter");
    eventually("no search", wait, || status()["search"].is_null());
    eventually("no results", wait, || {
        place(&env, "__tvctlHome", "card 1").is_none()
    });
    assert_eq!(status()["home"], true);
    env.ok(&["search", "fake", "again"]);
    eventually("results again", wait, || {
        place(&env, "__tvctlHome", "card 1").is_some()
    });
    env.ok(&["search", "--clear"]);
    assert!(status()["search"].is_null());
    eventually("no results again", wait, || {
        place(&env, "__tvctlHome", "card 1").is_none()
    });
    // What has no search changes nothing on screen.
    env.ok(&["home", "off"]);
    assert!(
        env.err(&["search", "limited", "x"])
            .contains("has no search")
    );
    assert_eq!(status()["home"], false);
}

#[test]
#[ignore = "launches Google Chrome"]
fn recently_watched_and_heard() {
    let env = Env::new();
    let item = |n: u32, position: u32, watched: u32| {
        json!({ "url": env.url(&format!("/video/{n}")), "service": "fake",
                "title": format!("Watched {n}"), "image": env.url("/picture-0.svg"),
                "position": position, "duration": 600, "started": 1000 - n, "until": 1100 - n,
                "watched": watched })
    };
    let kept: Vec<_> = (1..=12)
        .map(|n| {
            item(
                n,
                if n == 2 { 590 } else { 300 },
                if n == 3 { 55 } else { 90 },
            )
        })
        .collect();
    std::fs::create_dir_all(&env.data).unwrap();
    std::fs::write(env.data.join("recent.json"), json!(kept).to_string()).unwrap();
    env.up_windowed();
    let wait = Duration::from_secs(20);
    let shot = |name: &str| {
        if let Some(dir) = std::env::var_os("TVCTL_E2E_SHOTS") {
            std::thread::sleep(Duration::from_secs(1));
            let shot = std::path::Path::new(&dir).join(name);
            env.ok(&["screenshot", shot.to_str().unwrap()]);
        }
    };
    let seen = |name: &str| place(&env, "__tvctlHome", name).is_some();
    let press = |name: &str| {
        eventually(name, wait, || seen(name));
        let (x, y) = place(&env, "__tvctlHome", name).unwrap();
        for ty in ["mouseMoved", "mousePressed", "mouseReleased"] {
            mouse(&env, ty, x, y);
        }
    };
    let recent = || env.ok(&["recent"])["recent"].as_array().unwrap().clone();

    // Number 3 was on for less than a minute.
    let list = recent();
    assert_eq!(list.len(), 11);
    assert_eq!(list[0]["start"], 300.0);
    assert_eq!(list[1]["finished"], true);
    assert!(list[1].get("start").is_none());
    eventually("one row of the watched items", wait, || {
        seen("recent 5") && !seen("recent 6")
    });
    shot("recent.png");
    // It goes on where it was left.
    press("recent 1");
    eventually("the item", wait, || {
        let v = env.ok(&["status"]);
        v["home"] == false && v["player"]["state"] == "playing"
    });
    let v = env.ok(&["status"]);
    assert_eq!(v["player"]["opened"]["start"], 300.0);
    env.ok(&["stop"]);

    // What was heard is told until a search takes it.
    assert!(env.ok(&["status"])["heard"].is_null());
    env.ok(&["heard", "ニュース", "流して"]);
    assert_eq!(env.ok(&["status"])["heard"], "ニュース 流して");
    env.ok(&["search", "fake", "news"]);
    let v = env.ok(&["status"]);
    assert!(v["heard"].is_null());
    assert_eq!(v["search"]["heard"], "ニュース 流して");
    eventually("the results alone", wait, || {
        seen("card 10") && !seen("recent 1")
    });
    shot("heard.png");
    env.ok(&["search", "--clear"]);
    eventually("the watched items again", wait, || {
        seen("recent 1") && !seen("card 1")
    });

    // Watched for the rest of its minute, it comes first.
    let url = env.url("/video/3");
    open(&env, "/video/3", &[]);
    eventually("the new item", Duration::from_secs(40), || {
        recent()[0]["url"] == url.as_str()
    });
}
