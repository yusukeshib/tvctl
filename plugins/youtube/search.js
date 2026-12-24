// tvctl search youtube: videos from the search page's initial data.
// Runs as the body of `async (limit, kind, sort) => { ... }`; returns
// [{kind, title, url, by?, published?, duration?, views?, live?}] in YouTube's order.
// The one sort, popular, is a page of its own (plugin.toml).
const deadline = Date.now() + 15000;
while (!window.ytInitialData && Date.now() < deadline) await new Promise((r) => setTimeout(r, 100));
const data = window.ytInitialData;
if (!data) throw new Error("YouTube search page did not load");
const text = (t) => t?.simpleText ?? t?.runs?.map((r) => r.text).join("") ?? null;

// Walks `node` and calls `found` on every object that has `key`.
const each = (node, key, found) => {
  if (node === null || typeof node !== "object") return;
  if (node[key]) found(node[key]);
  for (const value of Array.isArray(node) ? node : Object.values(node)) each(value, key, found);
};

// "6,603 views" -> 6603 (the exact count; live streams show "N watching" instead).
const views = (t) => {
  if (!t) return undefined;
  if (/^no views$/i.test(t.trim())) return 0;
  const m = t.match(/^([\d,.\s]+)\s*views?$/i);
  return m ? Number(m[1].replace(/[^\d]/g, "")) : undefined;
};
// "1:02:03" -> 3723.
const seconds = (t) => {
  if (!t || !/^\d+(:\d{1,2}){1,2}$/.test(t.trim())) return undefined;
  return t.trim().split(":").reduce((s, n) => s * 60 + Number(n), 0);
};
// "12h ago", "6 days ago", "Streamed 3 weeks ago" -> ISO 8601 date, as precise as the text:
// days for hours to weeks, the month for months, the year for years.
const published = (t) => {
  const m = (t || "").match(/(\d+)\s*([a-z]+)\s+ago/i);
  if (!m) return undefined;
  const n = Number(m[1]);
  const unit = m[2].toLowerCase();
  const d = new Date();
  const p = (x) => String(x).padStart(2, "0");
  const day = () => `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
  if (/^(s|sec|secs|second|seconds)$/.test(unit)) d.setSeconds(d.getSeconds() - n);
  else if (/^(m|min|mins|minute|minutes)$/.test(unit)) d.setMinutes(d.getMinutes() - n);
  else if (/^(h|hr|hrs|hour|hours)$/.test(unit)) d.setHours(d.getHours() - n);
  else if (/^(d|day|days)$/.test(unit)) d.setDate(d.getDate() - n);
  else if (/^(w|wk|wks|week|weeks)$/.test(unit)) d.setDate(d.getDate() - 7 * n);
  else if (/^(mo|mos|month|months)$/.test(unit)) {
    d.setDate(1);
    d.setMonth(d.getMonth() - n);
    return `${d.getFullYear()}-${p(d.getMonth() + 1)}`;
  } else if (/^(y|yr|yrs|year|years)$/.test(unit)) return String(d.getFullYear() - n);
  else return undefined;
  return day();
};

const results = [];
each(data.contents, "videoRenderer", (v) => {
  if (results.length >= limit) return;
  const live = (v.badges ?? []).some((b) => b.metadataBadgeRenderer?.style === "BADGE_STYLE_TYPE_LIVE_NOW");
  const r = { kind: "video", title: text(v.title), url: `https://www.youtube.com/watch?v=${v.videoId}` };
  const fields = {
    by: text(v.ownerText) ?? undefined,
    published: published(text(v.publishedTimeText)),
    duration: seconds(text(v.lengthText)),
    views: views(text(v.viewCountText)),
    live: live || undefined,
  };
  for (const [k, value] of Object.entries(fields)) if (value !== undefined) r[k] = value;
  results.push(r);
});
return results;
