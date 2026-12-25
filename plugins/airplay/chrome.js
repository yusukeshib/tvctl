// AirPlay adapter (Chrome backend). The page, served by the tvctl server while
// `tvctl airplay` runs, plays the mirrored screen itself (`window.__airplay`);
// this adapter reports its state and sets the volume.
window.__tvctl = (() => {
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

  async function page(ms) {
    const end = Date.now() + ms;
    while (!window.__airplay && Date.now() < end) await sleep(100);
    if (!window.__airplay) throw new Error("not the tvctl AirPlay page (it is opened by `tvctl airplay`)");
    return window.__airplay;
  }

  async function run(a) {
    const p = await page(10000);
    switch (a.action) {
      case "open":
      case "status":
        return p.status();
      case "volume":
        p.setVolume(a.level, a.muted);
        return p.status();
      default:
        throw new Error(`${a.action} is not supported by the airplay plugin (the device controls playback)`);
    }
  }

  return { run };
})();
