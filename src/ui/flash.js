// What a command did, shown for a moment over the player: the same whether it came from the mouse,
// the command line or the voice agent. The server says so once the command took effect.
if (!globalThis.__tvctlFlash) globalThis.__tvctlFlash = (() => {
  const { T, QUALITIES, make, icon, layer, clock, language, code, playing, heading } = globalThis.__tvctlUi;
  const SHOW_MS = 800;
  const ERROR_MS = 3000;
  let host = null;
  let timer = null;
  let last = null;

  /// Icon, text and place (share of the width) for an action and the state after it.
  function look(f, p) {
    switch (f.action) {
      case "play":
      case "pause": return [f.action, ""];
      case "toggle": return [playing(p) ? "play" : "pause", ""];
      case "next": return ["skip-forward", heading(p)];
      case "previous": return ["skip-back", heading(p)];
      case "seek": {
        if (!f.relative) return [null, clock(f.seconds)];
        const s = Math.round(Math.abs(f.seconds));
        const text = s < 60 ? T(`${s} s`, `${s}秒`) : clock(s);
        return f.seconds < 0 ? ["rotate-ccw", text, 0.22] : ["rotate-cw", text, 0.78];
      }
      case "volume": {
        const level = Math.round(f.level ?? p.volume ?? 0);
        return p.muted ? ["volume-x", T("Muted", "ミュート")] : ["volume-2", `${level}%`];
      }
      case "subtitles": {
        const now = code(p.subtitles);
        return ["captions", !now || now === "off" ? T("Off", "オフ") : language(now)];
      }
      case "audio": return ["audio-lines", language(code(p.audio) || f.lang)];
      case "speed": return ["gauge", `${p.playback_rate || f.rate}x`];
      case "quality": return ["settings-2", QUALITIES[f.level] || f.level];
      default: return null;
    }
  }
  function show(f, player) {
    if (document.getElementById("__tvctl_loading")) return;
    const shape = f.error ? [null, f.error] : look(f, player || {});
    if (!shape) return;
    const [name, text, at = 0.5] = shape;
    last = f.error ? "error" : name || f.action;
    clearTimeout(timer);
    if (host) host.remove();
    const content = make("div", `flash ${f.error ? "error" : ""} ${["play", "pause", "skip-forward", "skip-back"].includes(name) ? "fill" : ""}`);
    if (name) content.append(make("div", "", [icon(name)]));
    if (text) content.append(make("b", "", [text]));
    content.style.setProperty("left", `${at * 100}%`);
    host = layer("__tvctl_flash", content).host;
    document.documentElement.append(host);
    try { host.showPopover(); } catch (_) {}
    timer = setTimeout(() => { host.remove(); host = null; }, f.error ? ERROR_MS : SHOW_MS);
  }
  /// For the tests: whether `name` was the last thing shown.
  return { show, where: (name) => (last === name ? [1, 1] : null) };
})();
