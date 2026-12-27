// Input control: mouse and keyboard input in the player window never reaches the site. It is taken
// here first: the control bar (ui/bar.js) or the home (ui/home.js) gets the mouse, a click beside the
// bar is play / pause, and keys do nothing. Runs in every frame before the site's scripts, in an isolated world, so the site can neither see nor call it.
if (!globalThis.__tvctlInput) globalThis.__tvctlInput = (() => {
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
  const ui = globalThis.__tvctlHome || globalThis.__tvctlBar;

  function click(e) {
    // A press that only removed the blackout is no click on the player.
    if (!pressed) return;
    pressed = false;
    // Nothing to control yet.
    if (document.getElementById("__tvctl_loading")) return;
    // A double click is one click.
    if (e.detail !== 1) return;
    globalThis.__tvctlInputSend(JSON.stringify({ cmd: "player", action: { action: "toggle" } }));
    globalThis.__tvctlBar.show();
  }

  function take(e) {
    // Scripted events come from the plugins' adapters (and the site itself).
    if (!e.isTrusted || Date.now() < unlockedUntil) return;
    if (e.target instanceof Element && e.target.closest(SKIP_AD)) return;
    e.stopImmediatePropagation();
    if (!(e.type.startsWith("key") && e.metaKey && SYSTEM_KEYS.includes(e.code))) e.preventDefault();
    if (ui.handle(e)) {
      if (e.type === "pointerdown") pressed = false;
    } else if (e.type === "pointerdown") pressed = e.button === 0;
    else if (e.type === "click") click(e);
  }
  for (const type of TYPES) window.addEventListener(type, take, { capture: true, passive: false });
  return { answer: ui.answer, unlock(until) { unlockedUntil = until; } };
})();
