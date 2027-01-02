// What a voice agent hears and does (`tvctl activity`): a card in the corner over whatever is on. The server says
// when it goes, and gives it again to a new page.
if (!globalThis.__tvctlActivity && window.top === window) globalThis.__tvctlActivity = (() => {
  const { ICONS, make, icon, layer, middle } = globalThis.__tvctlUi;
  let host = null;
  let card = null;
  let drawn = "";
  let under = null; // what was on top when the card was put over it

  const line = ({ icon: name, text, state }) =>
    make("div", `did ${state || ""}`, [ICONS[name] ? icon(name) : make("s", ""), make("span", "", [text])]);

  function show(lines) {
    if (lines.length === 0) {
      if (host) host.remove();
      host = card = null;
      drawn = "";
      return;
    }
    if (!host) {
      card = make("div", "activity");
      host = layer("__tvctl_activity", card).host;
    }
    const now = JSON.stringify(lines);
    if (now !== drawn) card.replaceChildren(...lines.map(line));
    drawn = now;
    // The home and a fullscreen element that came later lie over it.
    const top = `${globalThis.__tvctlHome.on} ${!!document.fullscreenElement}`;
    if (host.isConnected && top === under) return;
    under = top;
    if (!host.isConnected) document.documentElement.append(host);
    try { if (host.matches(":popover-open")) host.hidePopover(); host.showPopover(); } catch (_) {}
  }
  /// For the tests: the middle of the line with this text.
  const where = (text) => middle(card && [...card.children].find((l) => l.textContent === text));
  return { show, where };
})();
