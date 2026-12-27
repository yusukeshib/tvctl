// Tells the controls on screen (input.js) that something about the player changed without a command:
// an ad, the end, the site's own doing. Reads the plugin adapter (`window.__tvctl`), so it also works
// for players without a media element in the page. Installed in the main frame of every player page.
if (window.top === window && !window.__tvctlWatch) window.__tvctlWatch = (() => {
  const POLL_MS = 1000;
  let polling = false;
  let known = null;

  async function look() {
    if (polling || !(window.__tvctl && window.__tvctl.run)) return;
    polling = true;
    try {
      const s = (await window.__tvctl.run({ action: "status" })) || {};
      const now = JSON.stringify([s.state, s.title, s.episode, s.duration, s.volume, s.muted, s.playback_rate, s.subtitles, s.audio, s.quality]);
      if (known !== null && now !== known) document.dispatchEvent(new Event("__tvctl_changed"));
      known = now;
    } catch (_) {
      // Not ready; the next look tells.
    } finally {
      polling = false;
    }
  }
  setInterval(look, POLL_MS);
  return true;
})();
