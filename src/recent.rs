//! What was watched, and where each item was left: kept across restarts in
//! `recent.json`, listed by `tvctl recent` and shown on the home.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// How many items are kept.
const KEPT: usize = 100;
/// Seconds something plays before it counts as watched, not passed through.
const WATCHED: f64 = 60.0;
/// Two looks further apart than this say nothing about the time between them.
const GAP: f64 = 20.0;
/// Progress in seconds worth writing to the file.
const STEP: f64 = 15.0;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Item {
    url: String,
    service: String,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    position: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration: Option<f64>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    live: bool,
    /// Unix seconds: when it came on last, and when it was last seen on.
    started: f64,
    until: f64,
    /// Seconds it really played.
    watched: f64,
}

impl Item {
    /// The item a player's status shows, if any.
    fn of(status: &Value, now: f64) -> Option<Item> {
        let player = &status["player"];
        let text = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_string);
        // During an ad the times are the ad's.
        if player["loaded"] == false || player["ad_showing"] == true {
            return None;
        }
        Some(Item {
            url: text(&player["url"])?,
            service: text(&status["service"])?,
            title: text(&player["title"])?,
            by: text(&player["series"])
                .or_else(|| text(&player["author"]))
                .or_else(|| text(&player["episode"]["title"])),
            position: player["current_time"].as_f64().map(f64::floor),
            duration: player["duration"]
                .as_f64()
                .filter(|d| *d > 0.0)
                .map(f64::floor),
            live: player["live"] == true,
            started: now,
            until: now,
            ..Item::default()
        })
    }

    /// Whether its position is one in what its URL opens: not in a live stream,
    /// nor on Spotify, whose URL is the album or playlist and the time the track's.
    fn resumable(&self) -> bool {
        !self.live && self.service != "spotify"
    }

    fn finished(&self) -> bool {
        let (Some(position), Some(duration)) = (self.position, self.duration) else {
            return false;
        };
        // The credits may be left out.
        self.resumable() && duration - position <= (duration * 0.05).max(30.0)
    }

    /// Where to go on.
    fn start(&self) -> Option<f64> {
        self.position
            .filter(|p| *p >= 10.0 && self.resumable() && !self.finished())
    }

    fn listed(&self) -> Value {
        let mut v = json!(self);
        v["finished"] = json!(self.finished());
        if let Some(start) = self.start() {
            v["start"] = json!(start);
        }
        v
    }
}

#[derive(Default)]
struct Kept {
    /// Newest first, one per URL.
    items: Vec<Item>,
    /// The item seen at the last look, with whether it played.
    last: Option<(String, bool)>,
    /// Position of the newest item in the file.
    written: Option<f64>,
}

pub struct Recent {
    path: PathBuf,
    kept: Mutex<Kept>,
}

/// What a search told about the opened URL.
#[derive(Default)]
pub struct Found {
    pub image: Option<String>,
    pub live: bool,
}

impl Recent {
    pub fn load(path: &Path) -> Recent {
        let items = match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                log!("recent: {}: {e}", path.display());
                Vec::new()
            }),
            Err(_) => Vec::new(),
        };
        Recent {
            path: path.to_path_buf(),
            kept: Mutex::new(Kept {
                items,
                ..Kept::default()
            }),
        }
    }

    /// Notes what the player shows now. `found` is asked once an item comes on,
    /// and again while it has no picture. Returns whether the list changed.
    pub fn observe(&self, status: &Value, found: impl FnOnce(bool) -> Found) -> bool {
        self.observe_at(status, unix_now(), found)
    }

    fn observe_at(&self, status: &Value, now: f64, found: impl FnOnce(bool) -> Found) -> bool {
        let Some(mut seen) = Item::of(status, now) else {
            self.kept.lock().unwrap().last = None;
            return false;
        };
        let state = &status["player"]["state"];
        let playing = state == "playing";
        let mut kept = self.kept.lock().unwrap();
        let known = kept
            .items
            .iter()
            .position(|i| i.url == seen.url)
            .map(|i| kept.items.remove(i));
        let same = kept.last.as_ref().is_some_and(|(url, _)| *url == seen.url);
        let played = kept.last.as_ref().is_some_and(|(_, playing)| *playing);
        let old = known.clone().unwrap_or_default();
        seen.watched = old.watched;
        seen.image = old.image;
        seen.live |= old.live;
        if same {
            seen.started = old.started;
            let since = now - old.until;
            if played && since > 0.0 && since < GAP {
                seen.watched += since;
            }
        }
        if !same || (seen.image.is_none() && seen.watched < WATCHED) {
            // The page is asked; nothing else needs the list meanwhile.
            let found = found(!same);
            seen.live |= found.live;
            seen.image = found.image.or(seen.image);
        }
        let came = old.watched < WATCHED && seen.watched >= WATCHED;
        let moved = match (kept.written, seen.position) {
            (Some(a), Some(b)) => (a - b).abs() >= STEP,
            (a, b) => a != b,
        };
        let write = !same || came || moved || played != playing;
        kept.last = Some((seen.url.clone(), playing));
        let position = seen.position;
        kept.items.insert(0, seen);
        kept.items.truncate(KEPT);
        if write {
            kept.written = position;
            self.write(&kept.items);
        }
        !same || came
    }

    fn write(&self, items: &[Item]) {
        let new = self.path.with_extension("json.new");
        let json = serde_json::to_vec_pretty(items).expect("serializable");
        if let Err(e) = std::fs::write(&new, json).and_then(|()| std::fs::rename(&new, &self.path))
        {
            log!("recent: {}: {e}", self.path.display());
        }
    }

    /// The watched items, newest first, with `start` (where to go on, if
    /// anywhere) and `finished`.
    pub fn list(&self) -> Vec<Value> {
        let kept = self.kept.lock().unwrap();
        let watched = kept.items.iter().filter(|i| i.watched >= WATCHED);
        watched.map(Item::listed).collect()
    }
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
        .floor()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(url: &str, position: f64) -> Value {
        json!({ "service": "tver", "player": { "url": url, "title": url, "state": "playing",
                "current_time": position, "duration": 2600 } })
    }

    fn watch(recent: &Recent, url: &str, from: f64, seconds: u32) {
        for s in (0..=seconds).step_by(5) {
            let s = f64::from(s);
            recent.observe_at(&status(url, s), from + s, |_| Found::default());
        }
    }

    #[test]
    fn lists_what_was_watched_with_where_it_was_left() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recent.json");
        let recent = Recent::load(&path);
        watch(&recent, "a", 0.0, 555);
        watch(&recent, "short", 600.0, 30);
        watch(&recent, "b", 700.0, 60);
        let urls = |r: &Recent| -> Vec<String> {
            let urls = r
                .list()
                .into_iter()
                .map(|i| i["url"].as_str().unwrap().into());
            urls.collect()
        };
        assert_eq!(urls(&recent), ["b", "a"]);
        assert_eq!(recent.list()[1]["start"], 555.0);
        // Again: once in the list, in front.
        watch(&recent, "a", 1000.0, 5);
        assert_eq!(urls(&recent), ["a", "b"]);
        assert!(recent.list()[0].get("start").is_none(), "hardly begun");
        assert_eq!(urls(&Recent::load(&path)), ["a", "b"], "from the file");
        std::fs::write(&path, "[{").unwrap();
        assert!(Recent::load(&path).list().is_empty());
    }

    #[test]
    fn pauses_ads_and_gaps_are_not_watched() {
        let dir = tempfile::tempdir().unwrap();
        let recent = Recent::load(&dir.path().join("recent.json"));
        let mut paused = status("a", 5.0);
        paused["player"]["state"] = json!("paused");
        for t in 0..30 {
            recent.observe_at(&paused, f64::from(t) * 5.0, |_| Found::default());
        }
        recent.observe_at(&status("a", 5.0), 200.0, |_| Found::default());
        recent.observe_at(&status("a", 5.0), 900.0, |_| Found::default());
        assert!(recent.list().is_empty());
        let mut ad = status("a", 1.0);
        ad["player"]["ad_showing"] = json!(true);
        assert!(!recent.observe_at(&ad, 905.0, |_| Found::default()));
        assert!(
            !recent.observe_at(&json!({ "service": null, "player": null }), 910.0, |_| {
                Found::default()
            })
        );
        assert_eq!(recent.kept.lock().unwrap().items[0].position, Some(5.0));
    }

    #[test]
    fn where_to_go_on() {
        let item = |service: &str, position: f64, live: bool| Item {
            service: service.into(),
            position: Some(position),
            duration: Some(1000.0),
            live,
            ..Item::default()
        };
        assert_eq!(item("tver", 300.0, false).start(), Some(300.0));
        assert_eq!(item("tver", 5.0, false).start(), None);
        let end = item("tver", 960.0, false);
        assert!(end.finished() && end.start().is_none());
        for other in [item("spotify", 300.0, false), item("youtube", 990.0, true)] {
            assert!(other.start().is_none() && !other.finished());
        }
    }

    #[test]
    fn the_picture_is_asked_for_until_there_is_one() {
        let dir = tempfile::tempdir().unwrap();
        let recent = Recent::load(&dir.path().join("recent.json"));
        let mut asked = Vec::new();
        for (t, image) in [(0, None), (5, Some("https://x/a.jpg")), (10, None)] {
            recent.observe_at(&status("a", 0.0), f64::from(t), |new| {
                asked.push(new);
                Found {
                    image: image.map(str::to_string),
                    live: false,
                }
            });
        }
        assert_eq!(asked, [true, false]);
        let kept = recent.kept.lock().unwrap();
        assert_eq!(kept.items[0].image.as_deref(), Some("https://x/a.jpg"));
    }
}
