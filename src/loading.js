// Loading cover: black with a spinner and a line of text, from the moment something is opened until
// it plays. Installed in the main frame of every player page, where it shows at once; the server
// removes it when `open` is done, and it goes by itself when a video moves (or after MAX_MS, so it can
// never hide a page for good). Input goes through to the page.
if (window.top === window && !window.__tvctlLoading) window.__tvctlLoading = (() => {
  const MAX_MS = 60000;
  const ja = (navigator.language || "").toLowerCase().startsWith("ja");
  const TEXT = {
    connecting: ja ? "VPNに接続中…" : "Connecting to the VPN…",
    loading: ja ? "読み込み中…" : "Loading…",
  };
  let host = null;
  let label = null;
  let timer = null;
  let shown = false;
  let wanted = "loading";

  function build() {
    host = document.createElement("div");
    host.id = "__tvctl_loading";
    // A popover sits in the top layer, above everything the page draws.
    if ("popover" in host) host.popover = "manual";
    host.style.cssText = [
      "position:fixed", "inset:0", "width:100vw", "height:100vh", "max-width:none", "max-height:none",
      "margin:0", "padding:0", "border:0", "background:#000", "pointer-events:none",
      "z-index:2147483647", "display:flex", "flex-direction:column", "align-items:center",
      "justify-content:center", "gap:3vh",
    ].map((d) => d + " !important").join(";");
    const spinner = document.createElement("div");
    spinner.style.cssText = "width:9vh;height:9vh;box-sizing:border-box;border-radius:50%;border:0.8vh solid #444;border-top-color:#fff";
    // Not a CSS animation: a page's security policy may refuse a style element.
    spinner.animate([{ transform: "rotate(0deg)" }, { transform: "rotate(360deg)" }], { duration: 1000, iterations: Infinity });
    label = document.createElement("div");
    label.style.cssText = "color:#ccc;font:3vh -apple-system,system-ui,sans-serif";
    host.append(spinner, label);
  }

  const moving = () => [...document.querySelectorAll("video")].some((v) => !v.paused && v.readyState >= 3 && v.currentTime > 0);

  function attach() {
    if (!shown) return;
    if (!document.documentElement) return;
    if (!host) build();
    label.textContent = TEXT[wanted] || TEXT.loading;
    // Pages may replace their document's content while loading.
    if (!host.isConnected) document.documentElement.appendChild(host);
    if (host.showPopover) {
      try { if (!host.matches(":popover-open")) host.showPopover(); } catch (_) {}
    }
  }

  function hide() {
    shown = false;
    clearInterval(timer);
    timer = null;
    if (host) host.remove();
  }

  // `watch`: go away when a video moves (not over a page that still plays the previous thing).
  function show(kind, watch) {
    wanted = kind;
    shown = true;
    clearInterval(timer);
    const end = Date.now() + MAX_MS;
    timer = setInterval(() => {
      if (Date.now() > end || (watch && moving())) hide();
      else attach();
    }, 100);
    attach();
  }

  // Not on tvctl's own empty page (the home), where the server shows it when something is opened.
  if (location.protocol !== "data:") show("loading", true);
  return { get shown() { return shown; }, show, hide };
})();
