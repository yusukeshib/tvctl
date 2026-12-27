// tvctl search youtube: videos from the search page's initial data.
// Runs as the body of `async (limit, kind, sort) => { ... }`; returns
// [{kind, title, url, by?, published?, duration?, views?, live?, description?, latest?}] in YouTube's
// order. When YouTube answers with a channel (the query names one), the channel's newest videos come
// first, newest first, marked `latest`: the search itself does not sort by date.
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

// "45 thousand views", "1.2 million views" -> a number (rounded by YouTube).
const roundedViews = (t) => {
  const m = (t || "").match(/^([\d.,]+)\s*(thousand|million|billion)?\s*views?$/i);
  if (!m) return undefined;
  const unit = { thousand: 1e3, million: 1e6, billion: 1e9 }[(m[2] || "").toLowerCase()] ?? 1;
  return Math.round(Number(m[1].replace(/,/g, "")) * unit);
};
// The newest videos of a channel, from its Videos page.
const newest = async (channel, count) => {
  const res = await fetch(`/channel/${channel.channelId}/videos`, { signal: AbortSignal.timeout(8000) });
  const json = (await res.text()).match(/var ytInitialData = (\{.*?\});<\/script>/s);
  if (!json) return [];
  const videos = [];
  each(JSON.parse(json[1]).contents, "richItemRenderer", (item) => {
    const v = item.content?.lockupViewModel;
    if (videos.length >= count || v?.contentType !== "LOCKUP_CONTENT_TYPE_VIDEO") return;
    const meta = v.metadata?.lockupMetadataViewModel;
    const labels = [];
    each(meta?.metadata, "metadataParts", (parts) => {
      for (const p of parts) labels.push(p.accessibilityLabel ?? p.text?.content ?? "");
    });
    let length;
    each(v.contentImage, "thumbnailBadgeViewModel", (b) => (length ??= seconds(b.text)));
    videos.push({
      kind: "video",
      title: meta?.title?.content,
      url: `https://www.youtube.com/watch?v=${v.contentId}`,
      by: text(channel.title),
      published: labels.map(published).find(Boolean),
      duration: length,
      views: labels.map(roundedViews).find((n) => n !== undefined),
      latest: true,
    });
  });
  return videos.filter((v) => v.title).map((v) => Object.fromEntries(Object.entries(v).filter(([, x]) => x !== undefined)));
};

const results = [];
const seen = new Set();
// YouTube puts a channel before the first video when it takes the query for the channel's name.
let channel;
let videoFirst = false;
const lead = (node) => {
  if (node === null || typeof node !== "object" || channel || videoFirst) return;
  if (node.channelRenderer) channel = node.channelRenderer;
  else if (node.videoRenderer) videoFirst = true;
  else for (const value of Object.values(node)) lead(value);
};
lead(data.contents);
if (channel && !sort) {
  // Half of the results at most: the query may mean something else.
  const videos = await newest(channel, Math.max(1, Math.floor(limit / 2))).catch(() => []);
  for (const v of videos) {
    seen.add(v.url);
    results.push(v);
  }
}
each(data.contents, "videoRenderer", (v) => {
  if (results.length >= limit || seen.has(`https://www.youtube.com/watch?v=${v.videoId}`)) return;
  const live = (v.badges ?? []).some((b) => b.metadataBadgeRenderer?.style === "BADGE_STYLE_TYPE_LIVE_NOW");
  const r = { kind: "video", title: text(v.title), url: `https://www.youtube.com/watch?v=${v.videoId}` };
  const fields = {
    by: text(v.ownerText) ?? undefined,
    published: published(text(v.publishedTimeText)),
    duration: seconds(text(v.lengthText)),
    views: views(text(v.viewCountText)),
    live: live || undefined,
    description:
      v.detailedMetadataSnippets?.map((s) => text(s.snippetText)).join(" ").replace(/\s+/g, " ").trim().slice(0, 200) || undefined,
  };
  for (const [k, value] of Object.entries(fields)) if (value !== undefined) r[k] = value;
  results.push(r);
});
for (const r of results) r.image = `https://i.ytimg.com/vi/${new URL(r.url).searchParams.get("v")}/mqdefault.jpg`;
return results;
