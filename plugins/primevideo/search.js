// tvctl search primevideo: titles on the Prime Video search page of the site's store.
// Runs as the body of `async (limit, kind, sort) => { ... }` (the service's search has no sort);
// returns [{kind, title, url, published?, description?, availability?}] from the data the page is
// built from: published is the release year, availability what watching takes ("Included with Prime",
// a rental price, a channel subscription).
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
if (/\/ap\/signin/.test(location.pathname)) throw new Error("not signed in to Prime Video (tvctl auth login primevideo)");
const pattern = /\/gp\/video\/detail\/([A-Z0-9]{10,})/;
const links = () => [...document.querySelectorAll("a[href]")].filter((a) => pattern.test(a.getAttribute("href")));
const clean = (s) => (typeof s === "string" ? s.replace(/\s+/g, " ").trim() : "");

// Every title card in the page's data, by title id.
const cards = new Map();
const walk = (node) => {
  if (node === null || typeof node !== "object") return;
  if (node.widgetType === "TitleCard" && node.titleID && !cards.has(node.titleID)) cards.set(node.titleID, node);
  for (const v of Object.values(node)) walk(v);
};
for (const s of document.querySelectorAll('script[type="application/json"], script[type="text/template"]')) {
  if (!s.textContent.includes("TitleCard")) continue;
  try {
    walk(JSON.parse(s.textContent));
  } catch {
    // Not the page data.
  }
}

const deadline = Date.now() + 15000;
let last = -1;
while (Date.now() < deadline) {
  const n = links().length;
  if (n > 0 && n === last) break;
  last = n;
  await sleep(n > 0 ? 400 : 150);
}
const seen = new Set();
const results = [];
for (const a of links()) {
  const id = a.getAttribute("href").match(pattern)[1];
  const card = cards.get(id);
  const title = clean(card?.title) || clean(a.getAttribute("aria-label") || a.textContent || a.querySelector("img")?.alt);
  if (seen.has(id) || !title || /watchlist/i.test(title)) continue;
  seen.add(id);
  const r = { kind: "title", title, url: `${location.origin}/gp/video/detail/${id}` };
  const cues = card?.entitlementCues ?? {};
  const fields = {
    published: String(card?.releaseYear ?? "").match(/\d{4}/)?.[0],
    description: clean(card?.synopsis).slice(0, 200),
    image: card?.images?.cover?.url,
    availability: clean(cues.focusMessage?.message) || clean(cues.glanceMessage?.message),
  };
  for (const [k, v] of Object.entries(fields)) if (v) r[k] = v;
  results.push(r);
  if (results.length >= limit) break;
}
return results;
