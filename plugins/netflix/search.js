// tvctl search netflix: titles on the search page.
// Runs as the body of `async (limit, kind, sort) => { ... }` (the service's search has no sort);
// returns [{kind, title, url, other_title?, type?, published?, genre?, description?}]. The cards only have
// titles; the rest is from each title's public page (other_title: its name there, published: Netflix's date).
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const searchUrl = location.href;
const deadline = Date.now() + 15000;
// Result cards open the title over the search page (`/search?q=...&jbv=<id>`). Other title links are
// not results: the notifications menu has some, and they are there before the results.
const cards = () => [...document.querySelectorAll('a[href*="jbv="]')];
const profileSelector = '[data-uia^="profile-selector+tile"], [data-uia="profile-link"]';
const gate = () => document.querySelector(`[data-uia="profile-gate-screen"], ${profileSelector}`);
while (Date.now() < deadline && cards().length === 0 && !gate()) await sleep(150);
if (cards().length === 0 && gate()) {
  // "Who's watching?": pick the first profile that is not a Kids profile, then search again.
  await sleep(500);
  const profiles = [...document.querySelectorAll(profileSelector)];
  const pick = profiles.find((p) => !/kids|キッズ/i.test(p.textContent)) ?? profiles[0];
  if (!pick) throw new Error("Netflix asks to pick a profile");
  pick.click();
  await sleep(2500);
  return { navigate: searchUrl };
}
if (/login/.test(location.pathname)) throw new Error("not signed in to Netflix (tvctl auth login netflix)");
// Results stream in; wait until the list stops growing.
let last = -1;
while (Date.now() < deadline) {
  const n = cards().length;
  if (n > 0 && n === last) break;
  last = n;
  await sleep(400);
}
const seen = new Set();
const results = [];
for (const a of cards()) {
  const href = new URL(a.href, location.href);
  const id = href.searchParams.get("jbv") ?? href.pathname.match(/\/(?:watch|title)\/(\d+)/)?.[1];
  if (!id || seen.has(id)) continue;
  seen.add(id);
  const title = (a.getAttribute("aria-label") || a.querySelector("img")?.alt || a.textContent || "").trim();
  if (!title) continue;
  const image = a.querySelector("img")?.src;
  results.push({ kind: "title", title, url: `https://www.netflix.com/title/${id}`, ...(/^https:/.test(image ?? "") ? { image } : {}) });
  if (results.length >= limit) break;
}
// The signed-in page has no metadata, the public one does (schema.org JSON).
const p2 = (s) => s.padStart(2, "0");
await Promise.all(
  results.map(async (r) => {
    try {
      const res = await fetch(new URL(r.url).pathname, { credentials: "omit", signal: AbortSignal.timeout(6000) });
      if (!res.ok) return;
      const page = new DOMParser().parseFromString(await res.text(), "text/html");
      const m = JSON.parse(page.querySelector('script[type="application/ld+json"]').textContent);
      const date = (m.dateCreated || "").match(/^(\d{4})-(\d{1,2})-(\d{1,2})/);
      const fields = {
        other_title: m.name !== r.title ? m.name : undefined,
        type: { TVSeries: "series", Movie: "movie" }[m["@type"]],
        published: date ? `${date[1]}-${p2(date[2])}-${p2(date[3])}` : undefined,
        genre: m.genre,
        image: r.image || m.image,
        description: m.description?.slice(0, 200),
      };
      for (const [k, v] of Object.entries(fields)) if (v) r[k] = v;
    } catch {
      // Best effort: the result stays usable without it.
    }
  }),
);
return results;
