// The home: what the window shows while nothing plays. Drawn on tvctl's own empty page (a data: URL,
// see input::home_url), in the isolated world of input.js, which hands it the mouse events.
if (!globalThis.__tvctlHome && window.top === window && location.protocol === "data:") globalThis.__tvctlHome = (() => {
  const { T, make, button, fullscreenFace, layer, middle, send } = globalThis.__tvctlUi;
  const el = {};
  el.error = make("div", "sub error");
  el.fullscreen = button("maximize", "fullscreen", T("Fullscreen", "全画面"), "last");
  const ui = make("div", "ui on home", [
    make("div", "middle", [make("div", "title", [T("Nothing is playing", "再生中のものはありません")]), el.error]),
    make("div", "corner", [el.fullscreen]),
  ]);
  const root = layer("__tvctl_home", ui);

  let known = false;
  let timer = null;
  // Until the server answers: it may not know this page yet.
  function ask() {
    clearTimeout(timer);
    send({ cmd: "player", action: { action: "status" } });
    timer = setTimeout(() => { if (!known) ask(); }, 1000);
  }
  function answer(r) {
    if (r.error) el.error.textContent = r.error;
    else if (r.home) {
      known = true;
      el.error.textContent = r.open_error || "";
      fullscreenFace(el.fullscreen, r.window.fullscreen);
    }
  }
  /// Takes a mouse event; all of them belong to the home.
  function handle(e) {
    const covered = document.getElementById("__tvctl_loading");
    if (e.type === "pointermove") root.hover(e);
    else if (e.type === "pointerdown" && e.button === 0 && !covered) {
      const target = root.hit(e);
      if (target) send({ cmd: "window", opts: { fullscreen: "toggle" } });
    }
    return true;
  }
  function start() {
    document.documentElement.append(root.host);
    ask();
  }
  if (document.documentElement) start();
  else new MutationObserver((_, o) => {
    if (!document.documentElement) return;
    o.disconnect();
    start();
  }).observe(document, { childList: true });
  // Also entered and left with macOS's own button.
  window.addEventListener("resize", () => { known = false; clearTimeout(timer); timer = setTimeout(ask, 300); });
  return { handle, answer, where: (name) => (el[name].childNodes.length ? middle(el[name]) : null) };
})();
