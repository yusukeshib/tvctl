// TVer adapter (Chrome backend). Runs on tver.jp/episodes/<id> pages and
// drives the page's STREAKS player (video.js based; the `.video-js` element's
// `player`). Ads are the player's own ad mode (`isInAdMode`); they are not
// skipped. Not a public API; the E2E tests detect breakage.
window.__tvctl = (() => {
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

  async function waitFor(pred, ms) {
    const end = Date.now() + ms;
    while (Date.now() < end) {
      try { if (pred()) return true; } catch (_) {}
      await sleep(150);
    }
    try { return !!pred(); } catch (_) { return false; }
  }

  // The player fills the window; the rest of the episode page is hidden
  // behind it.
  function fillWindow() {
    if (!document.documentElement) {
      document.addEventListener("DOMContentLoaded", fillWindow, { once: true });
      return;
    }
    if (document.getElementById("tvctl-tver-style")) return;
    const s = document.createElement("style");
    s.id = "tvctl-tver-style";
    s.textContent = `
      html, body { overflow: hidden !important; }
      [class*="AppLayout_header"] { display: none !important; }
      [class*="PlayerLayout_host"] { z-index: auto !important; }
      /* The player's wrapper clips (overflow) and isolates its stacking at some
         window sizes, which hid the fixed video under the page: make it the
         full-window layer itself. */
      [class*="PlayerLayout_jail"] { position: fixed !important; inset: 0 !important;
        width: 100vw !important; height: 100vh !important; overflow: visible !important;
        isolation: auto !important; z-index: 2147483000 !important; transform: none !important; }
      [class*="EpisodePlayer_videoContainer"] { position: fixed !important; inset: 0 !important;
        z-index: 2147483000 !important; width: 100vw !important; height: 100vh !important;
        max-width: none !important; max-height: none !important; margin: 0 !important;
        padding: 0 !important; background: #000 !important; transform: none !important; }
      [class*="EpisodePlayer_videoContainer"] [class*="EpisodePlayer_video"],
      [class*="EpisodePlayer_videoContainer"] .video-js {
        width: 100% !important; height: 100% !important; max-width: none !important;
        max-height: none !important; padding: 0 !important; aspect-ratio: auto !important; }
      [class*="EpisodePlayer_videoContainer"] video { width: 100% !important; height: 100% !important;
        object-fit: contain !important; }
    `;
    (document.head || document.documentElement).appendChild(s);
  }
  fillWindow();

  // `/episodes/<id>` or `/series/<id>`.
  function parsePath(pathname) {
    const m = /^\/(episodes|series)\/([a-z0-9]+)\/?$/i.exec(pathname);
    return m ? { kind: m[1] === "episodes" ? "episode" : "series", id: m[2] } : null;
  }

  function parseUrl(raw) {
    const p = parsePath(new URL(raw).pathname);
    if (!p) throw new Error("not a TVer episode or series URL (expected https://tver.jp/episodes/<id> or /series/<id>)");
    return p;
  }

  function player() {
    const el = document.querySelector(".video-js");
    return (el && el.player) || null;
  }

  const contentVideo = () => document.querySelector("video.vjs-tech");
  const adShowing = (p) => { try { return !!p.isInAdMode(); } catch (_) { return false; } };
  // During an ad the content player stays paused at its position; the ad
  // plays in its own video element in the ad module (`.strp-ad-player`).
  const adVideo = () => {
    const vs = [...document.querySelectorAll(".strp-ad-player video")].filter((v) => v.duration > 0);
    return vs.find((v) => !v.paused) || vs[0] || null;
  };
  const isLoaded = (p) => !!p && (adShowing(p) || (p.duration() > 0 && (contentVideo() || {}).readyState >= 1));

  function requirePlayer() {
    const p = player();
    if (!isLoaded(p)) throw new Error("the TVer player is not loaded");
    return p;
  }

  function stateOf(p) {
    if (adShowing(p)) {
      const a = adVideo();
      if (!a) return "buffering";
      return a.paused ? "paused" : a.readyState < 3 ? "buffering" : "playing";
    }
    if (p.ended()) return "ended";
    if (p.paused()) return p.hasStarted() ? "paused" : "unstarted";
    const v = contentVideo();
    if (!adShowing(p) && v && v.readyState < 3) return "buffering";
    return "playing";
  }

  function episodeInfo() {
    const text = (sel) => {
      const e = document.querySelector(sel);
      return e ? e.textContent.trim().replace(/\s+/g, " ") : null;
    };
    const here = parsePath(location.pathname);
    return {
      title: text("[class*='EpisodeSummary_title']") || document.title,
      series: text("[class*='EpisodeSummary_seriesTitle']"),
      episode_id: here && here.kind === "episode" ? here.id : null,
    };
  }

  // TVer's own messages over the player (not available in this region,
  // ended streams, player errors).
  function pageError() {
    const p = player();
    const err = p && p.error && p.error();
    if (err) return `player error ${err.code || ""} ${err.message || ""}`.trim();
    const t = document.body ? document.body.innerText : "";
    for (const pat of [/日本国内でのみ[^\n]*/, /この(番組|エピソード)は[^\n]*(配信|終了)[^\n]*/, /ページが見つかりません[^\n]*/, /エラーが発生しました[^\n]*/]) {
      const m = pat.exec(t);
      if (m) return m[0].trim();
    }
    return null;
  }

  // A login prompt shown instead of the player.
  const loginPrompt = () =>
    !player() && !!document.querySelector("a[href*='id.tver.jp'], button[class*='Login'], [class*='LoginModal']");

  function status() {
    const p = player();
    if (!isLoaded(p)) {
      const err = pageError();
      return { loaded: false, url: location.href, title: document.title, ...(err ? { error: err } : {}) };
    }
    const ad = adShowing(p);
    const av = ad ? adVideo() : null;
    const out = {
      loaded: true,
      url: location.href,
      ...episodeInfo(),
      state: stateOf(p),
      // The content position (where it resumes after the ad).
      current_time: p.currentTime(),
      duration: p.duration() > 0 ? p.duration() : null,
      volume: Math.round(p.volume() * 100),
      muted: !!p.muted(),
      playback_rate: p.playbackRate(),
      ad_showing: ad,
    };
    if (av) out.ad_remaining = Math.max(0, Math.round(av.duration - av.currentTime));
    const err = pageError();
    if (err) out.error = err;
    if (pending) out.pending = pending;
    if (lastError) { out.warning = lastError; lastError = null; }
    return out;
  }

  // A start position requested while an ad plays, applied when the content resumes.
  let pending = null;
  let pendingTimer = null;
  let lastError = null;
  function defer(what) {
    pending = { ...(pending || {}), ...what };
    if (pendingTimer) return;
    pendingTimer = setInterval(async () => {
      const p = player();
      if (!isLoaded(p) || adShowing(p) || !pending) return;
      const want = pending;
      pending = null;
      clearInterval(pendingTimer);
      pendingTimer = null;
      try {
        if (want.seconds != null) await seekTo(p, want.seconds);
      } catch (e) {
        lastError = String(e.message || e);
      }
    }, 500);
  }

  function refuseDuringAd(p, what) {
    if (adShowing(p)) throw new Error(`${what} is not available while an ad plays; try again after it`);
  }

  // The first main episode of a series page.
  function firstEpisodeHref() {
    const a = document.querySelector("a[href^='/episodes/']");
    return a ? new URL(a.getAttribute("href"), location.href).href : null;
  }

  async function open(a) {
    const want = parseUrl(a.url);
    const here = parsePath(location.pathname);
    if (!here || here.kind !== "episode") {
      let href = null;
      await waitFor(() => pageError() || (href = firstEpisodeHref()), 15000);
      if (want.kind === "series" && href) return { navigate: href };
      const err = pageError();
      if (err) throw new Error("TVer: " + err);
      throw new Error(`TVer showed ${location.href} instead of an episode`);
    }
    const ready = await waitFor(() => pageError() || loginPrompt() || isLoaded(player()), 30000);
    if (pageError()) throw new Error("TVer: " + pageError());
    if (!ready || !isLoaded(player())) {
      if (loginPrompt()) throw new Error("not signed in to TVer in tvctl's Chrome profile (run `tvctl auth login tver`)");
      throw new Error("the TVer player did not load (is the episode still available? signed in? `tvctl auth login tver`)");
    }
    let p = player();
    // Wait for real playback (time moving, or an ad playing).
    if (p.paused()) { try { await p.play(); } catch (_) {} }
    const t0 = p.currentTime();
    await waitFor(() => pageError() || adShowing(player()) || player().currentTime() > t0 + 0.3, 15000);
    if (pageError()) throw new Error("TVer: " + pageError());
    p = player();
    // An ad that starts paused (autoplay held back) is started like content.
    if (!a.paused && adShowing(p)) {
      await waitFor(() => adVideo(), 5000);
      const av = adVideo();
      if (av && av.paused) { try { await av.play(); } catch (_) {} }
    }
    if (a.start != null) {
      if (adShowing(p)) defer({ seconds: a.start });
      else await seekTo(p, a.start);
    }
    if (a.paused) {
      p.pause();
      await waitFor(() => player().paused(), 5000);
    }
    const st = status();
    return a.subtitles ? { ...st, warning: "subtitles: TVer has no subtitle control in tvctl" } : st;
  }

  async function seekTo(p, seconds) {
    const dur = p.duration();
    let t = Math.max(0, seconds);
    if (dur > 0) t = Math.min(t, dur - 1);
    p.currentTime(t);
    await waitFor(() => Math.abs(player().currentTime() - t) < 3, 8000);
    return t;
  }

  async function settle(want) {
    if (want) await waitFor(() => stateOf(player()) === want, 5000);
    else await sleep(300);
    return status();
  }

  const RATES = [0.5, 0.75, 1, 1.25, 1.5, 1.75, 2];

  async function run(a) {
    fillWindow();
    if (a.action === "open") return open(a);
    if (a.action === "status") return status();
    const p = requirePlayer();
    // Play and pause go to the ad's own video while an ad plays.
    const playing = () => (adShowing(p) ? !!adVideo() && !adVideo().paused : !p.paused() && !p.ended());
    const play = async () => {
      const av = adShowing(p) && adVideo();
      try { await (av ? av.play() : p.play()); } catch (_) {}
      return settle("playing");
    };
    const pause = () => {
      const av = adShowing(p) && adVideo();
      if (av) av.pause(); else p.pause();
      return settle("paused");
    };
    switch (a.action) {
      case "play": return play();
      case "pause": return pause();
      case "toggle": return playing() ? pause() : play();
      case "seek": {
        refuseDuringAd(p, "seeking");
        const t = await seekTo(p, a.relative ? p.currentTime() + a.seconds : a.seconds);
        return { ...status(), current_time: t };
      }
      case "volume":
        if (a.level != null) p.volume(Math.max(0, Math.min(100, a.level)) / 100);
        if (a.muted != null) p.muted(a.muted);
        else if (a.level != null && a.level > 0) p.muted(false);
        return settle(null);
      case "speed": {
        refuseDuringAd(p, "speed");
        if (!RATES.includes(a.rate)) throw new Error(`speed ${a.rate} not available (available: ${RATES.join(", ")})`);
        p.playbackRate(a.rate);
        await waitFor(() => player().playbackRate() === a.rate, 3000);
        return status();
      }
      default:
        throw new Error(`${a.action} is not supported by the tver plugin`);
    }
  }

  return { run };
})();
