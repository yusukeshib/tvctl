// tvctl search spotify: links on the web player's search page, in page order
// (top result, songs, artists, albums, playlists...).
// Runs as the body of `async (limit, kind, sort) => { ... }` (kind: the --kind page, or null;
// Spotify's search has no sort); returns [{kind, title, url, by?, series?, published?, duration?}]:
// by is the artist or owner, series the show of an episode, published the release date
// (YYYY-MM-DD for episodes, YYYY for albums), duration in seconds (tracks, episodes).
const pattern = /^\/(?:intl-[a-z-]+\/)?(track|album|artist|playlist|episode|show)\/([A-Za-z0-9]+)/;
const links = () =>
  [...document.querySelectorAll("main a[href]")].filter(
    // The page's footer has a playlist link of its own.
    (a) => pattern.test(new URL(a.href, location.href).pathname) && !a.classList.contains("masthead-footer-link"),
  );
const deadline = Date.now() + 15000;
let last = -1;
let shown = 0;
// Wait for results (of the kind asked for: shows and episodes share a page, and one list comes before
// the other), then until the list stops growing. Other results alone are waited on for 5 s.
const wanted = () => links().filter((a) => !kind || new URL(a.href, location.href).pathname.match(pattern)[1] === kind);
while (Date.now() < deadline) {
  const n = wanted().length;
  if (n > 0 && n === last) break;
  if (n === 0 && links().length > 0) {
    shown ||= Date.now();
    if (Date.now() - shown > 5000) break;
  }
  last = n;
  await new Promise((r) => setTimeout(r, n > 0 ? 300 : 150));
}
const p2 = (n) => String(n).padStart(2, "0");
const ymd = (d) => `${d.getFullYear()}-${p2(d.getMonth() + 1)}-${p2(d.getDate())}`;
const MONTHS = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
const DAYS = ["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"];
// An episode's date as shown: "Today", "Yesterday", a weekday (this past week),
// "Dec 12" (this year) or "Dec 12, 2024".
const episodeDate = (s) => {
  const now = new Date();
  const t = s.toLowerCase();
  if (t === "today") return ymd(now);
  if (t === "yesterday") return ymd(new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1));
  const wd = DAYS.indexOf(t);
  if (wd >= 0) return ymd(new Date(now.getFullYear(), now.getMonth(), now.getDate() - ((now.getDay() - wd + 7) % 7 || 7)));
  const m = t.match(/^([a-z]{3})[a-z]*\.? (\d{1,2})(?:, (\d{4}))?$/);
  if (!m || MONTHS.indexOf(m[1]) < 0) return undefined;
  let d = new Date(m[3] ? Number(m[3]) : now.getFullYear(), MONTHS.indexOf(m[1]), Number(m[2]));
  if (!m[3] && d > now) d = new Date(d.getFullYear() - 1, d.getMonth(), d.getDate());
  return ymd(d);
};
// "3:16" (tracks) or "1 hr 52 min" / "45 min" / "30 sec" (episodes) -> seconds.
const seconds = (s) => {
  if (/^\d+(:\d{2}){1,2}$/.test(s)) return s.split(":").reduce((t, n) => t * 60 + Number(n), 0);
  const m = s.match(/^(?:(\d+) hr)?\s*(?:(\d+) min)?\s*(?:(\d+) sec)?$/);
  if (!m || !(m[1] || m[2] || m[3])) return undefined;
  return Number(m[1] || 0) * 3600 + Number(m[2] || 0) * 60 + Number(m[3] || 0);
};
// Release date and duration from the texts of a result's row or card.
const details = (type, row) => {
  const out = {};
  if (!row) return out;
  const lines = (row.innerText || "").split("\n").map((s) => s.trim()).filter(Boolean);
  if (type === "track" || type === "episode") {
    const d = lines.map(seconds).filter((x) => x !== undefined).pop();
    if (d !== undefined) out.duration = d;
  }
  if (type === "episode") {
    const d = lines.map(episodeDate).find((x) => x !== undefined);
    if (d) out.published = d;
    const show = row.querySelector('a[href*="/show/"]');
    if (show && show.textContent.trim()) out.series = show.textContent.trim();
  }
  if (type === "album") {
    const y = (row.innerText || "").match(/(?:^|\s)((?:19|20)\d{2})\s*•/);
    if (y) out.published = y[1];
  }
  return out;
};

const seen = new Set();
const results = [];
for (const a of links()) {
  const [, type, id] = new URL(a.href, location.href).pathname.match(pattern);
  const url = `https://open.spotify.com/${type}/${id}`;
  const title = a.textContent.trim();
  if (seen.has(url) || title === "" || (kind && type !== kind)) continue;
  seen.add(url);
  // The artist/owner links next to a track or album title.
  const row = a.closest(
    '[role="row"], [data-encore-id="card"], [data-testid="top-result-card"], [data-testid*="episode"]',
  );
  // An artist's row can name other artists (a duo's track beside it): they are not its maker.
  const by = row && type !== "artist"
    ? [...row.querySelectorAll('a[href*="/artist/"], a[href*="/user/"]')]
        .filter((b) => b !== a)
        .map((b) => b.textContent.trim())
        .filter((s, i, all) => s && all.indexOf(s) === i)
        .join(", ")
    : "";
  const image = row?.querySelector("img")?.src;
  results.push({ kind: type, title, url, ...(by ? { by } : {}), ...details(type, row), ...(/^https:/.test(image ?? "") ? { image } : {}) });
  if (results.length >= limit) break;
}
if (results.length === 0 && document.querySelector('[data-testid="login-button"]') && !document.querySelector("main"))
  throw new Error("Spotify search needs a login: tvctl auth login spotify");
return results;
