---
name: tvctl
description: Play and control videos and music from streaming services (YouTube, Netflix, Spotify and more; `tvctl --help` lists them) in windows on the user's Mac with the tvctl CLI (open a URL, play/pause, seek, skip, next episode, subtitles incl. Japanese, audio track, volume, speed, quality, window size/position/layout/fullscreen, screenshots, lowering players while other audio such as a voice assistant plays). Use when the user asks to play, watch, listen to, or control a video, show, movie or song on their screen.
---

# tvctl

`tvctl` plays videos and music in windows on this computer and controls them from
the command line. It needs a local macOS machine with a screen; it does not work
in remote sandboxes. Every command prints JSON to stdout; on failure it prints
`error: ...` to stderr and exits 1.

## 1. Install or update first (every time)

Before using tvctl in a session, make sure the latest version is installed:

```sh
cargo install tvctl
```

- This installs tvctl, or upgrades it when crates.io has a newer version (it is a
  no-op when already up to date). Do this at the start of every session that uses
  tvctl, and tell the user if it upgraded.
- Needs Rust (`cargo`). If `cargo` is missing, ask the user before installing
  Rust (https://rustup.rs).
- Requirements: macOS; Google Chrome for services that need a login or DRM.

## 2. Learn the services from tvctl itself

The supported services change between versions, so do not rely on memory:

```sh
tvctl --help                # workflow, output format, and the installed services
tvctl plugins <name>        # one service: URL domains and examples, supported
                            # commands, login, and notes on its limits and values
```

Before using a service in a session, read its `tvctl plugins <name>` output,
especially `notes` (e.g. how to find a title's URL, accepted speed/quality values,
ads, regional accounts) and `login` (whether a login is required and the exact
`tvctl auth login ...` commands). A URL is handled by the service whose `domains`
match its host. Commands a service does not support fail with an error listing
the supported ones.

## 3. Basic use

```sh
tvctl open '<URL>'          # plays it fullscreen; prints {"service", "player", "window"}
tvctl status                # state, title, current_time/duration (seconds), window
tvctl home on               # shows the home over what plays, which goes on; `home off` goes back
tvctl stop                  # ends playback, shows the home
tvctl search --clear        # takes the last search and its results off the home
tvctl recent                # what was watched, newest first; go on with `open <url> --start <start>`
```

There is one player window, open as long as the server runs; it shows the home while nothing plays. The URL
replaces what it shows. `open` leaves the window as it is, fullscreen or not; change
that with `tvctl fullscreen` or `tvctl window`. Player commands take no id; they act on that window.
`search` shows its results on the home, over what plays (`home off` goes back); `status`
has them in `search`. To find something to play, use `tvctl search` where the service has it (not a
browser); it does not touch the player. Search for the title alone,
without words such as "latest" or a date. Results are in the service's own order
(relevance), not by date: for "the latest" episode, compare `published`
(`YYYY-MM-DD`, or `YYYY-MM`/`YYYY`) instead of taking the first result. Only a
TVer show's episodes and a YouTube channel's videos marked `latest` come newest
first; `--sort popular` does not find new videos. Fields
are the same in every service and left out where it does not show them: `by`,
`series`, `season`, `episode`, `episodes` (count), `published`, `duration`
(seconds), `views`, `live`, `latest`, `description`, `type`, `genre`,
`other_title`, `availability`, `available_until`.
`--sort` asks for an order of the service's own search (only YouTube has one,
`popular`; `tvctl search --help` lists the options of every service). `open`, player, `search`,
`auth` and `cast code` commands need the background server; nothing starts it
implicitly. If one fails with `server is not running`, run `tvctl server up` and
retry. It keeps running, with or without a player, until `tvctl server down`.
Quote URLs (`'...'`): `?` and `&` break in shells such as zsh.

| Goal | Command |
|---|---|
| Find a URL | `tvctl search youtube <query>`, `tvctl search spotify <query> --kind track`, `tvctl search netflix <query>`, `tvctl search primevideo <query> --site jp`, `tvctl search crunchyroll <query>`, `tvctl search tver <query>` (results with `url`s; kinds and sites: `tvctl plugins`) |
| Play / pause / toggle | `tvctl play`, `tvctl pause`, `tvctl toggle` |
| Next / previous item | `tvctl next`, `tvctl prev` |
| Seek | `tvctl seek 1:30` (absolute), `tvctl seek +30` / `-10` (relative) |
| Skip | `tvctl forward 5m`, `tvctl back` (default 10 s) |
| Subtitles | `tvctl subtitles ja`, `on`, `off`, `list` |
| Audio track | `tvctl audio list`, `tvctl audio ja` |
| Volume | `tvctl volume 40`, `tvctl mute`, `tvctl unmute` |
| Let phones cast YouTube to this Mac | `tvctl cast on` (shows up as `tvctl (<computer name>)` in the YouTube app's Cast menu; `--name` to change), `tvctl cast status`, `tvctl cast code` (for "Link with TV code"), `tvctl cast off` |
| Let iPhones, iPads and Macs mirror their screen to this Mac | `tvctl airplay on` (shows up as `tvctl (<computer name>)` in Screen Mirroring; `--name` to change), `tvctl airplay status`, `tvctl airplay off` |
| Use a service that only plays from one country (`region` in `tvctl plugins`, e.g. TVer: Japan) | `tvctl proxy status`; if its region has no reachable proxy, ask the user for a VPN's WireGuard config file for a server there (e.g. Proton VPN) and run `tvctl proxy import jp <file>`, or for a proxy URL and run `tvctl proxy set jp <url>` |
| Lower the player while other audio plays | `tvctl duck on` (all other apps) or `tvctl duck on --apps ChatGPT --level 20`; `tvctl duck off`, `tvctl duck status`, `tvctl duck apps` (what plays now) |
| Speed | `tvctl speed 1.5` |
| Quality | `tvctl quality <value>` (values: `available_qualities` in status) |
| Window | `tvctl window --size 1280x720 --position 100,50` |
| Layout | `tvctl window --layout left` (left, right, top, bottom, top-left, top-right, bottom-left, bottom-right, center, maximize) |
| Small corner window | `tvctl window --layout bottom-right --size 480x270` |
| Fullscreen | `tvctl fullscreen` (toggle) or `on` / `off` |
| See the window | `tvctl screenshot /tmp/shot.png`, then view the PNG |

`open` takes only `--start 1:00` and `--subtitles ja`; to load without playing, `pause` after it.
`--size` is the video area in logical pixels; a layout without `--size` fills
that screen region. `tvctl <command> --help` describes every argument.

## 4. Reading results

- Read the JSON after every command; `player` holds the service's state.
- A `warning` field (top level or in `player`) explains something to act on or
  tell the user. A `pending` field lists settings applied later (e.g. after an ad).
- After seeking, `state` may briefly be `buffering`; check `status` again.
- To verify what is on screen, take a screenshot rather than assuming.
  Protected (DRM) video can look black or white in screenshots and through screen
  sharing while it plays normally on the Mac's own display.
- After 60 seconds paused or ended, the window turns black (`window.blackout`
  is true; screenshots are black). Playing, any player command except `status`, or the user
  moving the mouse over the window brings the picture back.
- The site gets no mouse or keyboard input (tvctl shows
  its own control bar when the mouse moves; keys do nothing). When Netflix or YouTube
  asks "Are you still watching?", it is paused: `tvctl play` goes on.
- While nothing plays, `player` in `tvctl status` is null and player commands fail
  with `nothing is playing`. A window the user closes comes back with the home.
- A video cast from the YouTube app plays in the same window; `pause`, `seek`,
  `next`/`prev` etc. from the command line show in the app, and `open` replaces it.
- A screen mirrored with AirPlay plays in the same window (`service` is
  `airplay`); the device controls playback, so only `volume`/`mute`, window
  commands and `screenshot` apply. `open` replaces it.

## 5. Logins (needs the user)

```sh
tvctl auth status           # login state per service (and per site)
```

If a service needs a login (`login.required` in `tvctl plugins <name>`, or an
error saying it is not signed in), ask the user to run the exact command from
`login.commands`. `auth login` opens Chrome; the user signs in and then quits that
Chrome with Cmd+Q. Never handle their credentials. Logins belong to tvctl's own
Chrome profile, not the user's everyday browser.

## 6. Troubleshooting

- Follow the error message: tvctl errors say what to do (e.g. which login to run).
- `error: ... server is not running`: run `tvctl server up`, then retry (for a
  player command, the player is gone; open it again).
- `server up` fails because it cannot use the macOS login keychain (for
  example over SSH): Chrome would lose tvctl's logins there. Ask the user to
  run `tvctl server up` from a terminal on the Mac's own screen.
- The cast receiver could not start: `cast on` fails, and `server up` still
  starts the server but warns and reports `cast_error` (the receiver retries
  every 30 seconds). Follow the error, or turn casting off with `tvctl cast off`.
- `tvctl duck status` shows `"monitoring": true` but players are never lowered
  (`peak_db` stays null while other audio plays): macOS has not granted system
  audio recording. Ask the user to allow the app that runs tvctl (e.g. the
  terminal) under System Settings > Privacy & Security > Screen & System Audio
  Recording.
- Unexpected behavior: run `cargo install tvctl` to update, then retry.
- Server log: `$TMPDIR/tvctl.log`.
