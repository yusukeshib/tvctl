// The home: search and its results, what was watched and what the voice agent heard, on a dark layer over the player, which plays on behind it, or
// over tvctl's own empty page (a data: URL, see input::home_url) while nothing plays. Lives in the
// isolated world of input.js, which hands it the input events and the server's state.
if (!globalThis.__tvctlHome && window.top === window) globalThis.__tvctlHome = (() => {
  const { T, SERVICES, OPTIONS, make, icon, button, fullscreenFace, layer, middle, clock, send } = globalThis.__tvctlUi;
  const empty = location.protocol === "data:";
  // Results asked for at once; scrolling to the end asks for as many more.
  const PAGE = 30;
  const MOST = 200;
  // Cmd with these edits the text; with others it is a command of Chrome's.
  const EDIT_KEYS = ["KeyA", "KeyC", "KeyV", "KeyX", "KeyZ", "ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", "Backspace"];
  const el = {};
  let root = null;
  let on = false;
  let search = null; // the server's: { service, query, kind, site, sort, limit, results, total?, searching, error? }
  let asked = ""; // which search is on screen
  let recent = []; // watched items, newest first: { url, service, title, image?, position?, duration?, start?, finished }
  let deep = false; // scrolled into the results: they have the whole page
  let services = []; // { name, options: [{ name, default, values }] }
  let service = null; // the name of the marked one
  let picked = {}; // its options: { kind?, site?, sort? }, one of them at a time; none is the default
  let focusing = false; // this press put the cursor in the field

  function build() {
    el.input = make("input", "");
    el.input.setAttribute("aria-label", T("Search", "検索"));
    el.input.spellcheck = false;
    el.input.autocomplete = "off";
    el.field = make("div", "field", [icon("search"), el.input], "field");
    el.picks = make("div", "picks");
    el.line = make("div", "line");
    el.heading = make("h3", "", [T("Results", "検索結果")]);
    el.cards = make("div", "cards");
    el.watched = make("h3", "", [T("Recently watched", "最近見たもの")]);
    el.recent = make("div", "cards");
    el.title = make("div", "title", [T("Nothing is playing", "再生中のものはありません")]);
    el.error = make("div", "sub error");
    el.empty = make("div", "middle", [el.title, el.error]);
    el.services = make("div", "chips");
    el.back = button("arrow-left", "back", T("Back to the video", "動画に戻る"));
    el.stop = button("square", "stop", T("End playback", "再生を終える"));
    el.fullscreen = button("maximize", "fullscreen", T("Fullscreen", "全画面"), "last");
    el.back.hidden = el.stop.hidden = empty;
    root = layer("__tvctl_home", make("div", "ui on home", [
      el.empty,
      make("div", "find", [make("div", "top", [el.field, el.picks]), el.line, el.heading, el.cards, el.watched, el.recent]),
      el.services,
      make("div", "corner", [el.back, el.stop, el.fullscreen]),
    ]));
  }
  function show() {
    on = true;
    if (!root) build();
    if (root.host.isConnected) return;
    document.documentElement.append(root.host);
    try { root.host.showPopover(); } catch (_) {}
  }
  function hide() {
    on = false;
    if (root) root.host.remove();
  }

  // --- drawing

  const label = (name) => SERVICES[name] || name;
  /// "2026-07-26" -> "Jul 26" this year, "2025" before; months and years stay as precise as they are.
  function day(published) {
    const [y, m, d] = String(published || "").split("-").map(Number);
    if (!y) return "";
    if (!m || y !== new Date().getFullYear()) return T(String(y), `${y}年`);
    const format = d ? { month: "short", day: "numeric" } : { month: "long" };
    return new Intl.DateTimeFormat(T("en", "ja"), format).format(new Date(y, m - 1, d || 1));
  }
  function card(act, i, r, about, over) {
    const picture = make("div", "picture", over);
    if (r.image) {
      const img = make("img", "");
      img.referrerPolicy = "no-referrer";
      img.alt = "";
      // Without it the card is a plain box.
      img.addEventListener("error", () => img.remove());
      img.src = r.image;
      picture.prepend(img);
    }
    const c = make("div", "card", [picture, make("b", "", [r.title || r.url]), make("span", "", [about.filter(Boolean).join(" ・ ")])], act);
    c.dataset.i = i;
    return c;
  }
  function result(r, i) {
    const about = [r.series || r.by, r.live ? T("Live", "ライブ") : day(r.published), r.duration ? clock(r.duration) : ""];
    return card("card", i, r, about, [make("em", "", [String(i + 1)])]);
  }
  function watched(r, i) {
    const about = [label(r.service)];
    const over = [];
    if (r.finished) about.push(T("Watched", "見終わった"));
    else if (r.start && r.duration) {
      const left = Math.ceil((r.duration - r.start) / 60);
      about.push(T(`${left} min left`, `残り${left}分`));
    }
    if (r.finished || (r.start && r.duration)) {
      const bar = make("i", "");
      bar.style.width = r.finished ? "100%" : `${(100 * r.start) / r.duration}%`;
      over.push(bar);
    }
    return card("recent", i, r, about, over);
  }
  function drawServices() {
    el.services.replaceChildren(...services.map(({ name }) => {
      const chip = make("div", `chip ${name === service ? "now" : ""}`, [label(name)], "service");
      chip.dataset.name = name;
      return chip;
    }));
    const { options } = services.find((s) => s.name === service) || { options: [] };
    el.picks.replaceChildren(...options.map((o) => make("div", "pick", [...(o.default ? [] : [null]), ...o.values].map((v) => {
      const on = v === (picked[o.name] || o.default);
      const pick = make("div", on ? "now" : "", [v ? OPTIONS[v] || v : T("All", "すべて")], "pick");
      pick.dataset.option = o.name;
      pick.dataset.value = v || "";
      return pick;
    }))));
  }
  /// What was heard, what was searched for it and what was chosen, as far as it got: [class, parts].
  function line(s) {
    const words = s.heard || (search && search.heard);
    const parts = words ? [make("span", "words", [icon("audio-lines"), T(`“${words}”`, `「${words}」`)])] : [];
    // New words: what they lead to is not known yet.
    if (s.heard) return ["", parts];
    const error = s.open_error || (search && search.error);
    if (error) return ["error", [...parts, make("span", "", [error])]];
    if (!search) return ["", parts];
    const name = label(search.service);
    if (search.searching) return ["busy", [...parts, make("span", "doing", [T(`Searching ${name}`, `${name}で検索しています`)])]];
    const n = search.total ?? search.results.length;
    parts.push(make("span", "", [T(`${name}, ${n} results`, `${name}で検索、${n}件`)]));
    const chosen = s.service ? search.results.findIndex((r) => r.url === s.opened) + 1 : 0;
    if (chosen) parts.push(make("b", "", [T(`Playing ${chosen}`, `${chosen}番を再生中`)]));
    return ["", parts];
  }
  /// The results and what was watched share the page: one row of the latter below the former, until
  /// the results are scrolled.
  function arrange() {
    const results = !!search && search.results.length > 0;
    el.heading.hidden = !results;
    el.cards.hidden = !search;
    el.watched.hidden = el.recent.hidden = recent.length === 0 || (!!search && deep);
    el.recent.classList.toggle("single", !!search);
  }
  /// Fills `list` with cards unless they are there already.
  function fill(list, items, make) {
    const which = JSON.stringify(items);
    if (list.dataset.drawn === which) return;
    list.dataset.drawn = which;
    const at = list.scrollTop;
    list.replaceChildren(...items.map(make));
    list.scrollTop = at;
  }
  /// The server's state.
  function state(s) {
    if (!s.home && !empty) return hide();
    show();
    fullscreenFace(el.fullscreen, s.window.fullscreen);
    search = s.search;
    recent = s.recent || [];
    const known = Object.keys(SERVICES);
    const place = (name) => (known.includes(name) ? known.indexOf(name) : known.length);
    services = [...s.services].sort((a, b) => place(a.name) - place(b.name));
    const now = search ? JSON.stringify([search.service, search.query, search.kind, search.site, search.sort]) : "";
    // What the user is typing stays, unless something else was searched meanwhile.
    if (now !== asked) {
      asked = now;
      service = search.service;
      picked = { kind: search.kind, site: search.site, sort: search.sort };
      el.input.value = search.query;
      el.cards.scrollTop = 0;
      deep = false;
    }
    if (!services.some((s) => s.name === service)) {
      service = services[0] ? services[0].name : null;
      picked = {};
    }
    drawServices();
    // Told in the middle when nothing else is there.
    el.empty.hidden = !!search || recent.length > 0;
    el.title.hidden = !empty;
    el.error.textContent = s.open_error || "";
    const [cls, parts] = line(el.empty.hidden ? s : { ...s, open_error: null });
    el.line.className = `line ${cls}`;
    el.line.replaceChildren(...parts.flatMap((p, i) => (i ? [icon("chevron-right"), p] : [p])));
    arrange();
    fill(el.recent, recent, watched);
    const results = search ? search.results : [];
    fill(el.cards, results, result);
    results.forEach((r, i) => el.cards.children[i].classList.toggle("now", !!s.service && r.url === s.opened));
  }

  // --- input

  const find = (request) => send({ cmd: "search", kind: null, site: null, sort: null, limit: PAGE, ...request });
  function findTyped() {
    const query = el.input.value.trim();
    if (query && service) find({ service, query, ...picked });
  }
  /// The end of the results is near: asks for more of the same.
  function more() {
    if (!search || search.searching || search.error || search.limit >= MOST) return;
    if (search.results.length < search.limit || search.results.length === search.total) return;
    if (el.cards.scrollTop + 1.5 * el.cards.clientHeight < el.cards.scrollHeight) return;
    const { service, query, kind, site, sort, limit } = search;
    search.searching = true;
    find({ service, query, kind, site, sort, limit: Math.min(limit + PAGE, MOST) });
  }
  function press(target) {
    switch (target.dataset.act) {
      case "back": send({ cmd: "home", on: false }); break;
      case "stop": send({ cmd: "stop" }); break;
      case "fullscreen": send({ cmd: "window", opts: { fullscreen: "toggle" } }); break;
      case "card": send({ cmd: "open", url: search.results[target.dataset.i].url, start: null, subtitles: null }); break;
      case "recent": {
        const { url, start = null } = recent[target.dataset.i];
        send({ cmd: "open", url, start, subtitles: null });
        break;
      }
      case "pick":
        picked = { [target.dataset.option]: target.dataset.value || null };
        drawServices();
        findTyped();
        break;
      case "service":
        if (service !== target.dataset.name) picked = {};
        service = target.dataset.name;
        drawServices();
        findTyped();
        break;
    }
  }
  const loading = () => document.getElementById("__tvctl_loading");
  const focused = () => !!root && document.activeElement === root.host;
  /// Whether an event is the search field's own business, which the browser then does: typing (also
  /// with an input method), moving the cursor and selecting. The site never hears of it.
  function typing(e) {
    if (!on || loading()) return false;
    if (e.type.startsWith("key") || e.type === "beforeinput") {
      if (!focused()) return false;
      if (e.type !== "keydown" || e.isComposing || e.keyCode === 229) return true;
      if (e.key === "Enter") findTyped();
      if (e.key === "Escape") el.input.blur();
      if (["Enter", "Escape", "Tab"].includes(e.key) || /^F\d/.test(e.key)) return false;
      return !e.metaKey || EDIT_KEYS.includes(e.code);
    }
    if (!/^(pointer|mouse)(down|up|move)$|^(dbl)?click$/.test(e.type)) return false;
    const target = root.hit(e);
    const inside = !!target && target.dataset.act === "field";
    if (e.type === "pointermove") root.hover(e);
    if (e.type === "pointerdown") {
      focusing = inside && !focused();
      if (focusing) {
        el.input.focus();
        el.input.select();
      } else if (!inside && focused()) el.input.blur();
    }
    // The press that puts the cursor there keeps everything selected.
    return inside && !(focusing && e.type === "mousedown");
  }
  /// Takes any other event; all of them belong to the home.
  function handle(e) {
    if (e.type === "pointermove") root.hover(e);
    else if (e.type === "wheel") {
      const list = search ? el.cards : el.recent;
      if (search && !deep && e.deltaY > 0 && list.scrollHeight > list.clientHeight) deep = true;
      if (deep && e.deltaY < 0 && list.scrollTop === 0) deep = false;
      arrange();
      const unit = [1, 40, list.clientHeight][e.deltaMode] || 1;
      list.scrollTop += e.deltaY * unit;
      root.hover(e);
      more();
    } else if (e.type === "pointerdown" && e.button === 0 && !loading()) {
      const target = root.hit(e);
      if (target) press(target);
    }
    return true;
  }
  if (empty) {
    if (document.documentElement) show();
    else new MutationObserver((_, o) => {
      if (!document.documentElement) return;
      o.disconnect();
      show();
    }).observe(document, { childList: true });
  }
  /// Middle of a control, for the tests: a name of `el`, "card 2", "recent 1", "service youtube", "pick popular", or
  /// "picked popular" for a marked one.
  function where(name) {
    if (!on) return null;
    const [what, which] = name.split(" ");
    if (what === "card") return middle(el.cards.children[which - 1]);
    if (what === "recent" && which) return middle(el.recent.children[which - 1]);
    if (what === "pick" || what === "picked") {
      const picks = [...el.picks.querySelectorAll("[data-value]")];
      return middle(picks.find((c) => c.dataset.value === (which || "") && (what === "pick" || c.classList.contains("now"))));
    }
    if (what === "service") return middle([...el.services.children].find((c) => c.dataset.name === which));
    return el[name].childNodes.length ? middle(el[name]) : null;
  }
  return { get on() { return on; }, get host() { return root && root.host; }, typing, handle, state, where };
})();
