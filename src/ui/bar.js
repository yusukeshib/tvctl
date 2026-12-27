// Control bar: shown over the player while the mouse moves, the same for every service. It lives in
// the isolated world of input.js, which hands it the mouse events (the site never sees them), and it
// only sends requests to the server, the ones the CLI sends. Built without innerHTML and style
// elements, which a site's security policy may refuse.
if (!globalThis.__tvctlBar) globalThis.__tvctlBar = (() => {
  const ICONS = __TVCTL_ICONS__;
  const CSS = __TVCTL_CSS__;
  const HIDE_MS = 3000;
  const POLL_MS = 1000;
  const ja = (navigator.language || "").toLowerCase().startsWith("ja");
  const T = (en, jp) => (ja ? jp : en);
  const SERVICES = { youtube: "YouTube", tver: "TVer", netflix: "Netflix", primevideo: "Prime Video", crunchyroll: "Crunchyroll", spotify: "Spotify", airplay: "AirPlay" };
  const QUALITIES = { highres: "4320p", hd2160: "2160p", hd1440: "1440p", hd1080: "1080p", hd720: "720p", large: "480p", medium: "360p", small: "240p", tiny: "144p", auto: T("Auto", "自動") };
  const SPEEDS = [0.5, 0.75, 1, 1.25, 1.5, 2];

  let host = null;
  let shadow = null;
  const el = {};
  let data = null; // the last answer: { service, player, window, actions }
  let at = 0; // when it came
  let waiting = false;
  let timer = null;
  let lastMove = 0;
  let pointer = null;
  let over = null;
  let drag = null; // { slider, to }
  let menu = null; // the action whose menu is open
  let error = null;

  const send = (request) => {
    waiting = true;
    globalThis.__tvctlInputSend(JSON.stringify(request));
  };
  const act = (action) => send({ do: "player", action });

  function make(tag, cls, children = [], act) {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (act) e.dataset.act = act;
    e.append(...children);
    return e;
  }
  function icon(name) {
    const NS = "http://www.w3.org/2000/svg";
    const svg = document.createElementNS(NS, "svg");
    svg.setAttribute("viewBox", "0 0 24 24");
    for (const [tag, attrs] of ICONS[name]) {
      const part = document.createElementNS(NS, tag);
      for (const [k, v] of Object.entries(attrs)) part.setAttribute(k, v);
      svg.append(part);
    }
    return svg;
  }
  const button = (name, act, label, cls = "") => {
    const b = make("div", `button ${cls}`, [icon(name)], act);
    b.setAttribute("role", "button");
    b.setAttribute("aria-label", label);
    el[act] = b;
    return b;
  };
  function face(b, name, label) {
    if (b.dataset.icon !== name) b.replaceChildren(icon(name));
    b.dataset.icon = name;
    b.setAttribute("aria-label", label);
  }
  const slider = (act) => (el[act] = make("div", "slider", [make("i"), make("u")], act));

  function build() {
    host = document.createElement("div");
    host.id = "__tvctl_bar";
    if ("popover" in host) host.popover = "manual";
    host.style.cssText = ["position:fixed", "inset:0", "width:100vw", "height:100vh", "max-width:none", "max-height:none", "margin:0", "padding:0", "border:0", "background:transparent", "overflow:hidden", "pointer-events:none", "display:block", "z-index:2147483646"].map((d) => d + " !important").join(";");
    shadow = host.attachShadow({ mode: "closed" });
    const sheet = new CSSStyleSheet();
    sheet.replaceSync(CSS);
    shadow.adoptedStyleSheets = [sheet];
    el.title = make("div", "title");
    el.sub = make("div", "sub");
    el.now = make("span", "time");
    el.end = make("span", "time");
    el.line = make("div", "seek", [el.now, slider("position"), el.end]);
    el.volumes = make("div", "volume", [button("volume-2", "mute", ""), slider("volume")]);
    const row = make("div", "row", [
      make("div", "group", [button("square", "stop", T("Stop", "停止"))]),
      make("div", "group mid", [
        button("skip-back", "previous", T("Previous", "前へ")),
        button("rotate-ccw", "back", T("Back 10 s", "10秒戻す")),
        button("pause", "toggle", "", "big"),
        button("rotate-cw", "forward", T("Forward 10 s", "10秒進める")),
        button("skip-forward", "next", T("Next", "次へ")),
      ]),
      make("div", "group end", [
        el.volumes,
        button("captions", "subtitles", T("Subtitles", "字幕")),
        button("audio-lines", "audio", T("Audio", "音声")),
        button("gauge", "speed", T("Speed", "速度")),
        button("settings-2", "quality", T("Quality", "画質")),
        button("maximize", "fullscreen", "", "last"),
      ]),
    ]);
    el.menu = make("div", "menu");
    el.menu.hidden = true;
    el.ui = make("div", "ui", [make("div", "bar", [make("div", "", [el.title, el.sub]), el.line, row]), el.menu]);
    shadow.append(el.ui);
  }

  const clock = (s) => {
    s = Math.max(0, Math.floor(s));
    const two = (n) => String(n).padStart(2, "0");
    const h = Math.floor(s / 3600);
    return (h ? `${h}:${two(Math.floor(s / 60) % 60)}` : `${Math.floor(s / 60)}`) + `:${two(s % 60)}`;
  };
  const text = (v) => (v && typeof v === "object" ? v.title || v.name : v) || "";
  const fill = (s, share) => s.style.setProperty("--at", String(Math.min(1, Math.max(0, share || 0))));

  function draw() {
    if (!host || !data) return;
    const p = data.player || {};
    const can = (a) => data.actions.includes(a);
    const episode = text(p.episode);
    el.title.textContent = episode || text(p.title);
    el.sub.textContent = error || [episode ? text(p.title) : text(p.series) || text(p.artist) || text(p.author), SERVICES[data.service] || data.service].filter(Boolean).join(" ・ ");
    el.sub.classList.toggle("error", !!error);
    const playing = p.state === "playing" || p.state === "buffering";
    face(el.toggle, playing ? "pause" : "play", playing ? T("Pause", "一時停止") : T("Play", "再生"));
    const full = !!(data.window && data.window.fullscreen);
    face(el.fullscreen, full ? "minimize" : "maximize", full ? T("Leave fullscreen", "全画面を終了") : T("Fullscreen", "全画面"));
    const muted = !!p.muted || p.volume === 0;
    face(el.mute, muted ? "volume-x" : "volume-2", p.muted ? T("Unmute", "ミュート解除") : T("Mute", "ミュート"));
    el.toggle.hidden = !can("toggle");
    el.previous.hidden = !can("previous");
    el.next.hidden = !can("next");
    const known = Number.isFinite(p.duration) && p.duration > 0;
    el.back.hidden = el.forward.hidden = !can("seek");
    el.line.hidden = !can("seek") || !known;
    el.volumes.hidden = !can("volume");
    el.subtitles.hidden = !can("subtitles");
    el.audio.hidden = !can("audio");
    el.speed.hidden = !can("speed");
    el.quality.hidden = !can("quality") || !(p.available_qualities || []).length;
    el.subtitles.classList.toggle("active", !!(p.subtitles && p.subtitles !== "off"));
    if (known) {
      const passed = p.state === "playing" ? ((Date.now() - at) / 1000) * (p.playback_rate || 1) : 0;
      const now = drag && drag.slider === "position" ? drag.to * p.duration : Math.min(p.duration, (p.current_time || 0) + passed);
      el.now.textContent = clock(now);
      el.end.textContent = clock(p.duration);
      fill(el.position, now / p.duration);
    }
    fill(el.volume, drag && drag.slider === "volume" ? drag.to : p.muted ? 0 : (p.volume || 0) / 100);
  }

  // --- menus

  const names = (() => {
    try { return new Intl.DisplayNames([ja ? "ja" : "en"], { type: "language" }); } catch (_) { return null; }
  })();
  const language = (code, name) => {
    try { return (names && names.of(code)) || name || code; } catch (_) { return name || code; }
  };
  const code = (v) => (v && typeof v === "object" ? v.language : v) || null;
  function languages(tracks) {
    const seen = new Set();
    const list = (tracks || []).map((t) => (typeof t === "string" ? { language: t } : t)).filter((t) => code(t) && !seen.has(code(t)) && seen.add(code(t)));
    // Some videos have dozens: Japanese and English first.
    const rank = (t) => (/^ja\b/i.test(code(t)) ? 0 : /^en\b/i.test(code(t)) ? 1 : 2);
    return list.sort((a, b) => rank(a) - rank(b)).map((t) => [language(code(t), t.name), code(t)]);
  }
  function open(kind, answer) {
    const p = answer.player;
    let items = [];
    let now;
    if (kind === "subtitles") {
      items = [[T("Off", "オフ"), "off"], ...languages(p.tracks)];
      if ((p.translation_languages || []).includes("ja") && !items.some(([, v]) => v === "ja" || v.startsWith("ja-"))) items.splice(1, 0, [T("Japanese (translated)", "日本語（自動翻訳）"), "ja"]);
      now = code(p.subtitles) || "off";
    } else if (kind === "audio") {
      items = languages(p.audio_tracks);
      now = code(p.audio);
    } else if (kind === "speed") {
      items = SPEEDS.map((s) => [s === 1 ? T("Normal", "標準") : `${s}x`, s]);
      now = p.playback_rate;
    } else {
      items = p.available_qualities.map((q) => [QUALITIES[q] || q, q]);
      now = p.quality;
    }
    menu = kind;
    const title = make("h4", "", [el[kind].getAttribute("aria-label")]);
    el.menu.replaceChildren(title, ...items.map(([label, value]) => {
      const item = make("div", `item ${value === now ? "now" : ""}`, [icon("check"), label], "item");
      item.dataset.value = JSON.stringify(value);
      return item;
    }));
    el.menu.hidden = false;
  }
  function close() {
    menu = null;
    if (el.menu) el.menu.hidden = true;
  }

  // --- input

  const share = (s, e) => {
    const r = el[s].getBoundingClientRect();
    return Math.min(1, Math.max(0, (e.clientX - r.left) / r.width));
  };
  function pick(kind, value) {
    close();
    if (kind === "speed") act({ action: "speed", rate: value });
    else if (kind === "quality") act({ action: "quality", level: value });
    else act({ action: kind, lang: value });
  }
  function press(name, e, target) {
    const p = (data && data.player) || {};
    if (name !== "item" && name !== menu) close();
    switch (name) {
      case "position":
      case "volume": drag = { slider: name, to: share(name, e) }; break;
      case "item": pick(menu, JSON.parse(target.dataset.value)); break;
      case "subtitles":
      case "audio": if (menu === name) close(); else act({ action: name, lang: "list" }); break;
      case "speed":
      case "quality": if (menu === name) close(); else open(name, data); break;
      case "back": act({ action: "seek", seconds: -10, relative: true }); break;
      case "forward": act({ action: "seek", seconds: 10, relative: true }); break;
      case "mute": act({ action: "volume", level: null, muted: !p.muted }); break;
      case "fullscreen":
      case "stop": send({ do: name }); break;
      default: act({ action: name });
    }
    draw();
  }
  function drop() {
    const p = data.player;
    const { slider: s, to } = drag;
    drag = null;
    // Shown right away; the next answer confirms it.
    if (s === "position") {
      p.current_time = to * p.duration;
      at = Date.now();
      act({ action: "seek", seconds: p.current_time, relative: false });
    } else {
      p.volume = Math.round(to * 100);
      p.muted = false;
      act({ action: "volume", level: p.volume, muted: false });
    }
  }
  function hit(e) {
    if (!shown() || e.target !== host) return null;
    const found = shadow.elementFromPoint(e.clientX, e.clientY);
    return found && found.closest("[data-act]");
  }

  /// Takes a mouse event; whether it belongs to the bar.
  function handle(e) {
    if (e.type === "pointermove") {
      // Not the moves a still mouse gets when something changes under it.
      const next = [e.screenX, e.screenY];
      if (!pointer || next[0] !== pointer[0] || next[1] !== pointer[1]) show();
      pointer = next;
      if (drag) drag.to = share(drag.slider, e);
      const target = hit(e);
      if (target !== over) {
        if (over) over.classList.remove("over");
        if (target) target.classList.add("over");
        over = target;
      }
      if (drag) draw();
    } else if (e.type === "pointerdown" && e.button === 0 && e.target === host && data) {
      const target = hit(e);
      if (target) press(target.dataset.act, e, target);
      else close();
    } else if (e.type === "pointerup" && drag) {
      drop();
      draw();
      return true;
    } else if (e.type === "wheel" && menu && e.target === host) el.menu.scrollTop += e.deltaY;
    return drag !== null || (host !== null && e.target === host);
  }

  // --- showing

  const shown = () => timer !== null;
  function show() {
    if (window.top !== window || document.getElementById("__tvctl_loading")) return;
    lastMove = Date.now();
    if (shown()) return;
    if (!host) build();
    if (!host.isConnected) document.documentElement.appendChild(host);
    // Again on top of what came to the top layer since.
    if (host.showPopover) {
      try { if (host.matches(":popover-open")) host.hidePopover(); host.showPopover(); } catch (_) {}
    }
    timer = setInterval(tick, 250);
    send({ do: "status" });
  }
  function hide() {
    clearInterval(timer);
    timer = null;
    error = null;
    close();
    el.ui.classList.remove("on");
  }
  function tick() {
    const idle = Date.now() - lastMove;
    if (!drag && !menu && idle > HIDE_MS && !over) return hide();
    // Left alone on a button or with an open menu, it still goes.
    if (!drag && idle > HIDE_MS * 5) return hide();
    if (!waiting && Date.now() - at > POLL_MS) send({ do: "status" });
    draw();
  }
  /// The server's answer to a request.
  function answer(r) {
    waiting = false;
    if (!host) return;
    if (r.error) {
      error = r.error;
      setTimeout(() => { error = null; }, 5000);
    } else {
      data = r;
      at = Date.now();
      const p = r.player || {};
      if (p.tracks) open("subtitles", r);
      else if (p.audio_tracks) open("audio", r);
    }
    if (data && shown()) el.ui.classList.add("on");
    draw();
  }
  /// Middle of a control, for the tests.
  function where(name) {
    const e = name.startsWith("item:") ? [...el.menu.querySelectorAll(".item")].find((i) => i.dataset.value === name.slice(5)) : el[name];
    if (!e || e.hidden || !el.ui.classList.contains("on")) return null;
    const r = e.getBoundingClientRect();
    return r.width ? [r.left + r.width / 2, r.top + r.height / 2] : null;
  }
  return { handle, show, answer, where };
})();
