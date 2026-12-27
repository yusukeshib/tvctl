// The home: a dark layer over the player, which plays on behind it, or over tvctl's own empty page
// (a data: URL, see input::home_url) while nothing plays. Lives in the isolated world of input.js,
// which hands it the mouse events and the server's state.
if (!globalThis.__tvctlHome && window.top === window) globalThis.__tvctlHome = (() => {
  const { T, make, button, fullscreenFace, layer, middle, send } = globalThis.__tvctlUi;
  const empty = location.protocol === "data:";
  const el = {};
  let root = null;
  let on = false;

  function build() {
    el.title = make("div", "title", [T("Nothing is playing", "再生中のものはありません")]);
    el.error = make("div", "sub error");
    el.back = button("arrow-left", "back", T("Back to the video", "動画に戻る"));
    el.stop = button("square", "stop", T("End playback", "再生を終える"));
    el.fullscreen = button("maximize", "fullscreen", T("Fullscreen", "全画面"), "last");
    el.title.hidden = !empty;
    el.back.hidden = el.stop.hidden = empty;
    root = layer("__tvctl_home", make("div", "ui on home", [
      make("div", "middle", [el.title, el.error]),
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
  /// The server's state.
  function state(s) {
    if (!s.home && !empty) return hide();
    show();
    el.error.textContent = s.open_error || "";
    fullscreenFace(el.fullscreen, s.window.fullscreen);
  }
  function press(name) {
    switch (name) {
      case "back": send({ cmd: "home", on: false }); break;
      case "stop": send({ cmd: "stop" }); break;
      case "fullscreen": send({ cmd: "window", opts: { fullscreen: "toggle" } }); break;
    }
  }
  /// Takes a mouse event; all of them belong to the home.
  function handle(e) {
    if (e.type === "pointermove") root.hover(e);
    else if (e.type === "pointerdown" && e.button === 0 && !document.getElementById("__tvctl_loading")) {
      const target = root.hit(e);
      if (target) press(target.dataset.act);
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
  return {
    get on() { return on; },
    handle,
    state,
    where: (name) => (on && el[name].childNodes.length ? middle(el[name]) : null),
  };
})();
