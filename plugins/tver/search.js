// tvctl search tver: series and episodes on the search page.
// Runs as the body of `async (limit, kind, sort) => { ... }`; returns
// [{kind, title, url, by?, series?, published?, available_until?}] in page order (not by date).
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const pattern = /^\/(series|episodes)\/([a-z0-9]+)\/?$/i;
const links = () =>
  [...document.querySelectorAll("a[href]")].filter((a) => pattern.test(new URL(a.href, location.href).pathname));
const deadline = Date.now() + 15000;
let last = -1;
while (Date.now() < deadline) {
  const n = links().length;
  if (n > 0 && n === last) break;
  if (n === 0 && /見つかりません|該当する/.test(document.body ? document.body.innerText : "")) break;
  last = n;
  await sleep(n > 0 ? 500 : 200);
}
const clean = (s) => (s || "").trim().replace(/\s+/g, " ");
const seen = new Set();
const results = [];
for (const a of links()) {
  const [, type, id] = new URL(a.href, location.href).pathname.match(pattern);
  const k = type === "series" ? "series" : "episode";
  const url = `https://tver.jp/${type}/${id}`;
  if (seen.has(url)) continue;
  const title = clean((a.querySelector("[class^='Title_root'], [class*=' Title_root']") || {}).textContent) ||
    clean(a.getAttribute("aria-label")) || clean(a.innerText).slice(0, 120);
  if (!title) continue;
  seen.add(url);
  const r = { kind: k, title, url };
  const sub = clean((a.querySelector("[class*='SubTitle_root']") || {}).textContent);
  if (sub && sub !== title) r.series = sub;
  results.push(r);
  if (results.length >= limit) break;
}

// Broadcaster and dates, from the metadata the TVer site itself loads.
// by: broadcaster; published: broadcast date of an episode (YYYY-MM-DD, Japan);
// available_until: end of streaming of an episode (ISO 8601, +09:00).
const jst = (sec) => {
  const d = new Date(sec * 1000 + 9 * 3600 * 1000);
  const p = (n) => String(n).padStart(2, "0");
  return {
    year: d.getUTCFullYear(),
    month: d.getUTCMonth() + 1,
    date: `${d.getUTCFullYear()}-${p(d.getUTCMonth() + 1)}-${p(d.getUTCDate())}`,
    iso: `${d.getUTCFullYear()}-${p(d.getUTCMonth() + 1)}-${p(d.getUTCDate())}T${p(d.getUTCHours())}:${p(d.getUTCMinutes())}:${p(d.getUTCSeconds())}+09:00`,
  };
};
await Promise.all(
  results.map(async (r) => {
    try {
      const id = r.url.split("/").pop();
      const res = await fetch(`https://statics.tver.jp/content/${r.kind}/${id}.json`);
      if (!res.ok) return;
      const m = await res.json();
      const by = m.broadcastProviderLabel || m.broadcastProvider?.name;
      if (by) r.by = by;
      if (r.kind !== "episode") return;
      const start = m.viewStatus?.startAt;
      const end = m.viewStatus?.endAt;
      // "12月23日(水)放送分" has no year: take the year streaming started, minus one when
      // the broadcast month is after that month (aired in December, put up in January).
      const md = (m.broadcastDateLabel || "").match(/(\d{1,2})月(\d{1,2})日/);
      if (md && start) {
        const s = jst(start);
        const month = Number(md[1]);
        const year = month > s.month ? s.year - 1 : s.year;
        r.published = `${year}-${md[1].padStart(2, "0")}-${md[2].padStart(2, "0")}`;
      }
      if (end) r.available_until = jst(end).iso;
    } catch {
      // Metadata is best effort; the result stays usable without it.
    }
  }),
);
return results;
