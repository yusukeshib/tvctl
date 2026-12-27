// Input control: mouse and keyboard input in the player window never reaches the site. It is taken
// here first: the control bar (ui/bar.js) or the home (ui/home.js) gets the mouse, a click beside the
// bar is play / pause, and keys only type into the home's search field. The other way, the server's state comes in here after
// every command and is handed to them. Runs in every frame before the site's scripts, in an isolated
// world, so the site can neither see nor call it.
if (!globalThis.__tvctlInput) globalThis.__tvctlInput = (() => {
  // Close, quit, minimize, hide and switch windows stay with Chrome and macOS.
  const SYSTEM_KEYS = ["KeyW", "KeyQ", "KeyM", "KeyH", "Backquote"];
  const TYPES = [
    "keydown", "keypress", "keyup", "beforeinput",
    "pointerdown", "pointerup", "pointermove", "pointerover", "pointerout", "pointerenter", "pointerleave", "pointerrawupdate",
    "mousedown", "mouseup", "mousemove", "mouseover", "mouseout", "mouseenter", "mouseleave",
    "click", "auxclick", "dblclick", "contextmenu", "wheel",
    "touchstart", "touchmove", "touchend", "dragstart", "dragenter", "dragover", "drop",
  ];
  // Only the user can skip an ad: sites refuse scripted clicks.
  const SKIP_AD = "[class*='skip-ad'], [class*='ad-skip']";
  // The site's `:hover` styles: nothing of it is under the mouse. Frames take this in themselves,
  // as an ad's skip button may be in one.
  const style = document.createElement("style");
  style.textContent = `
    body, body * { pointer-events: none !important; }
    body iframe, body :is(${SKIP_AD}), body :is(${SKIP_AD}) * { pointer-events: auto !important; }
  `;
  // From the first element on, and again when the site drops it.
  const keep = new MutationObserver(addStyle);
  function addStyle() {
    const root = document.documentElement;
    if (!root) return;
    keep.observe(root, { childList: true });
    if (style.parentNode !== root) root.append(style);
  }
  keep.observe(document, { childList: true });
  addStyle();

  let pressed = false;
  const bar = globalThis.__tvctlBar;
  const home = globalThis.__tvctlHome;
  const ui = () => (home && home.on ? home : bar);

  // --- state

  function state(s) {
    if (s.window) {
      home.state(s);
      bar.state(s);
      if (home.on) bar.hide();
    }
    if (s.feedback) globalThis.__tvctlFlash.show(s.feedback, s.player);
  }
  const ask = () => globalThis.__tvctlUi.send({ cmd: "player", action: { action: "status" } });
  // What changes without a command: an ad, the end, the site's own doing, macOS's fullscreen button.
  let asking = null;
  function changed() {
    if (!home.on && !bar.shown) return;
    clearTimeout(asking);
    asking = setTimeout(ask, 150);
  }
  if (window.top === window) {
    const MEDIA = ["play", "playing", "pause", "waiting", "ended", "seeked", "ratechange", "volumechange", "durationchange", "loadedmetadata"];
    for (const type of MEDIA) window.addEventListener(type, changed, true);
    // From watch.js, which reads the adapter: also for players without an element in the page.
    document.addEventListener("__tvctl_changed", changed);
    window.addEventListener("resize", changed);
    // The page may have been loaded anew by the site, under the home.
    window.addEventListener("load", ask);
  }

  // --- input

  function click(e) {
    // A press on the controls that ends beside them is no click on the player.
    if (!pressed) return;
    pressed = false;
    // Nothing to control yet.
    if (document.getElementById("__tvctl_loading")) return;
    // A double click is one click.
    if (e.detail !== 1) return;
    globalThis.__tvctlUi.send({ cmd: "player", action: { action: "toggle" } });
    bar.show();
  }

  function take(e) {
    // Scripted events come from the plugins' adapters (and the site itself).
    if (!e.isTrusted) return;
    if (e.target instanceof Element && e.target.closest(SKIP_AD)) return;
    e.stopImmediatePropagation();
    if (home && home.typing(e)) return;
    if (!(e.type.startsWith("key") && e.metaKey && SYSTEM_KEYS.includes(e.code))) e.preventDefault();
    if (globalThis.__tvctlCursor.virtual(e)) return;
    if (ui().handle(e)) {
      if (e.type === "pointerdown") pressed = false;
    } else if (e.type === "pointerdown") pressed = e.button === 0;
    else if (e.type === "click") click(e);
  }
  // What is typed into the search field is not the site's to read either.
  for (const type of ["input", "compositionstart", "compositionupdate", "compositionend", "paste", "copy", "cut"]) {
    window.addEventListener(type, (e) => {
      if (home && home.host && e.target === home.host) e.stopImmediatePropagation();
    }, true);
  }
  for (const type of TYPES) window.addEventListener(type, take, { capture: true, passive: false });
  return { state, answer: bar.answer };
})();
