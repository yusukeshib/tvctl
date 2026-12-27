// Hides the mouse cursor in fullscreen while the mouse rests, together with the control bar. Chrome's
// display-mode media query covers native window fullscreen as well as the Fullscreen API. Runs in every
// frame, so embedded players work too, before input.js takes the mouse events.
if (!globalThis.__tvctlCursor) globalThis.__tvctlCursor = (() => {
  const DELAY_MS = 3000;
  const fullscreen = matchMedia("(display-mode: fullscreen)");
  let timer = null;
  let style = null;
  let pointer = null;

  function restore() {
    if (timer !== null) clearTimeout(timer);
    timer = null;
    if (style) style.remove();
  }

  function active() {
    return fullscreen.matches || !!document.fullscreenElement;
  }

  function wake() {
    restore();
    if (!active()) return;
    timer = setTimeout(() => {
      timer = null;
      if (!active()) return;
      if (!style) {
        style = document.createElement("style");
        // The variable is for tvctl's own controls: their shadow roots do not see the rule.
        style.textContent = ":root { --tvctl-cursor: none; } *, *::before, *::after { cursor: none !important; }";
      }
      document.documentElement.appendChild(style);
      // Chrome gives macOS a page's cursor only once the mouse was over the page. A mouse that is never
      // touched (voice, remote use) would stay an arrow: the server moves a virtual one.
      if (!pointer && window.top === window && globalThis.__tvctlInputSend) globalThis.__tvctlInputSend("cursor");
    }, DELAY_MS);
  }

  /// The server's virtual move (`Backend::touch_cursor`), which is nobody's: always in the corner.
  const virtual = (e) => e.clientX === 0 && e.clientY === 0 && !e.buttons && /^(pointer|mouse)(move|rawupdate|over|out|enter|leave)$/.test(e.type);

  window.addEventListener("mousemove", (e) => {
    if (virtual(e)) return;
    // Ignore synthetic moves caused by controls appearing under a still mouse.
    const next = [e.screenX, e.screenY];
    if (pointer && next[0] === pointer[0] && next[1] === pointer[1]) return;
    pointer = next;
    wake();
  }, true);
  fullscreen.addEventListener("change", wake);
  document.addEventListener("fullscreenchange", wake);
  wake();

  return { wake, virtual };
})();
