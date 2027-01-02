// Parts shared by the control bar, the home and the flash. They live in the isolated world of input.js, so the
// site can neither see nor call them. Built without innerHTML and style elements, which a site's
// security policy may refuse.
if (!globalThis.__tvctlUi) globalThis.__tvctlUi = (() => {
  const ICONS = __TVCTL_ICONS__;
  const CSS = __TVCTL_CSS__;
  const ja = (navigator.language || "").toLowerCase().startsWith("ja");
  const T = (en, jp) => (ja ? jp : en);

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
  function button(name, act, label, cls = "") {
    const b = make("div", `button ${cls}`, [icon(name)], act);
    b.setAttribute("role", "button");
    b.setAttribute("aria-label", label);
    return b;
  }
  function face(b, name, label) {
    if (b.dataset.icon !== name) b.replaceChildren(icon(name));
    b.dataset.icon = name;
    b.setAttribute("aria-label", label);
  }
  const fullscreenFace = (b, on) =>
    face(b, on ? "minimize" : "maximize", on ? T("Leave fullscreen", "全画面を終了") : T("Fullscreen", "全画面"));

  // A layer over the whole window; `hover` gives the control under the mouse and lights it.
  function layer(id, content) {
    const host = document.createElement("div");
    host.id = id;
    if ("popover" in host) host.popover = "manual";
    host.style.cssText = ["position:fixed", "inset:0", "width:100vw", "height:100vh", "max-width:none", "max-height:none", "margin:0", "padding:0", "border:0", "background:transparent", "overflow:hidden", "pointer-events:none", "display:block", "z-index:2147483646"].map((d) => d + " !important").join(";");
    const shadow = host.attachShadow({ mode: "closed" });
    const sheet = new CSSStyleSheet();
    sheet.replaceSync(CSS);
    shadow.adoptedStyleSheets = [sheet];
    shadow.append(content);
    let over = null;
    const hit = (e) => {
      if (e.target !== host) return null;
      const found = shadow.elementFromPoint(e.clientX, e.clientY);
      return found && found.closest("[data-act]");
    };
    return {
      host,
      hit,
      get over() { return over; },
      hover(e) {
        const target = hit(e);
        if (target === over) return;
        if (over) over.classList.remove("over");
        if (target) target.classList.add("over");
        over = target;
      },
    };
  }
  /// Middle of a visible element, for the tests.
  function middle(e) {
    if (!e || e.hidden) return null;
    const r = e.getBoundingClientRect();
    return r.width ? [r.left + r.width / 2, r.top + r.height / 2] : null;
  }
  // --- words for the player's state
  const SERVICES = { youtube: "YouTube", tver: "TVer", netflix: "Netflix", primevideo: "Prime Video", crunchyroll: "Crunchyroll", spotify: "Spotify", airplay: "AirPlay" };
  // What a search can be narrowed to (`--kind`, `--site`) or ordered by (`--sort`).
  const OPTIONS = {
    track: T("Songs", "曲"), album: T("Albums", "アルバム"), artist: T("Artists", "アーティスト"), playlist: T("Playlists", "プレイリスト"), show: T("Shows", "番組"),
    series: T("Series", "シリーズ"), episode: T("Episodes", "エピソード"), video: T("Videos", "動画"),
    us: T("US", "米国"), jp: T("Japan", "日本"),
    relevance: T("Relevance", "関連順"), popular: T("Popular", "人気順"), date: T("Newest", "新しい順"), rating: T("Rating", "評価順"),
  };
  const QUALITIES = { highres: "4320p", hd2160: "2160p", hd1440: "1440p", hd1080: "1080p", hd720: "720p", large: "480p", medium: "360p", small: "240p", tiny: "144p", auto: T("Auto", "自動") };
  const clock = (s) => {
    s = Math.max(0, Math.floor(s));
    const two = (n) => String(n).padStart(2, "0");
    const h = Math.floor(s / 3600);
    return (h ? `${h}:${two(Math.floor(s / 60) % 60)}` : `${Math.floor(s / 60)}`) + `:${two(s % 60)}`;
  };
  const text = (v) => (v && typeof v === "object" ? v.title || v.name : v) || "";
  const names = (() => {
    try { return new Intl.DisplayNames([ja ? "ja" : "en"], { type: "language" }); } catch (_) { return null; }
  })();
  const language = (code, name) => {
    try { return (names && names.of(code)) || name || code; } catch (_) { return name || code; }
  };
  const code = (v) => (v && typeof v === "object" ? v.language : v) || null;
  const playing = (p) => p.state === "playing" || p.state === "buffering";
  const heading = (p) => text(p.episode) || text(p.title);

  const send = (request) => globalThis.__tvctlInputSend(JSON.stringify(request));
  return { ICONS, T, SERVICES, OPTIONS, QUALITIES, make, icon, button, face, fullscreenFace, layer, middle, clock, text, language, code, playing, heading, send };
})();
