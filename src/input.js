// Input control: mouse and keyboard input in the player window never reaches the site. It is taken
// here first and a few inputs become tvctl actions, the same ones for every service. Runs in every
// frame before the site's scripts, in an isolated world, so the site can neither see nor call it.
if (!globalThis.__tvctlInput) globalThis.__tvctlInput = (() => {
  const DOUBLE_CLICK_MS = 300;
  const REPEAT_MS = 200;
  const KEYS = {
    Space: "toggle",
    ArrowLeft: "back",
    ArrowRight: "forward",
    ArrowUp: "volume_up",
    ArrowDown: "volume_down",
    KeyF: "fullscreen",
  };
  const REPEATS = ["back", "forward", "volume_up", "volume_down"];
  // Close, quit, minimize, hide and switch windows stay with Chrome and macOS.
  const SYSTEM_KEYS = ["KeyW", "KeyQ", "KeyM", "KeyH", "Backquote"];
  const TYPES = [
    "keydown", "keypress", "keyup", "beforeinput",
    "pointerdown", "pointerup", "pointermove", "pointerover", "pointerout", "pointerrawupdate",
    "mousedown", "mouseup", "mousemove", "mouseover", "mouseout",
    "click", "auxclick", "dblclick", "contextmenu", "wheel",
    "touchstart", "touchmove", "touchend", "dragstart", "dragenter", "dragover", "drop",
  ];
  // Only the user can skip an ad: sites refuse scripted clicks.
  const SKIP_AD = "[class*='skip-ad'], [class*='ad-skip']";
  let unlockedUntil = __TVCTL_UNLOCKED_UNTIL__;
  let pressed = false;
  let clickTimer = null;
  let lastRepeat = 0;

  const send = (name) => {
    // Nothing to control yet.
    if (!document.getElementById("__tvctl_loading")) globalThis.__tvctlInputSend(name);
  };

  function key(e) {
    if (e.metaKey || e.ctrlKey || e.altKey) return;
    const name = KEYS[e.code];
    if (!name) return;
    if (e.repeat) {
      if (!REPEATS.includes(name) || Date.now() - lastRepeat < REPEAT_MS) return;
    }
    lastRepeat = Date.now();
    send(name);
  }

  function click(e) {
    // A press that only removed the blackout is no click on the player.
    if (!pressed) return;
    pressed = false;
    clearTimeout(clickTimer);
    if (e.detail === 2) send("fullscreen");
    else if (e.detail === 1) clickTimer = setTimeout(() => send("toggle"), DOUBLE_CLICK_MS);
  }

  function take(e) {
    // Scripted events come from the plugins' adapters (and the site itself).
    if (!e.isTrusted || Date.now() < unlockedUntil) return;
    if (e.target instanceof Element && e.target.closest(SKIP_AD)) return;
    e.stopImmediatePropagation();
    if (!(e.type.startsWith("key") && e.metaKey && SYSTEM_KEYS.includes(e.code))) e.preventDefault();
    if (e.type === "keydown") key(e);
    else if (e.type === "pointerdown") pressed = e.button === 0;
    else if (e.type === "click") click(e);
  }
  for (const type of TYPES) window.addEventListener(type, take, { capture: true, passive: false });
  return { unlock(until) { unlockedUntil = until; } };
})();
