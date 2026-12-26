// tvctl search tver: series and episodes from the API the TVer site itself uses.
// Runs as the body of `async (limit, kind, sort) => { ... }`; returns
// [{kind, title, url, by?, series?, published?, duration?, description?, available_until?}].
// A series whose name matches the query comes first, followed by all its episodes, newest first
// (undated trailers and extras last; TVer's keyword search neither lists series nor sorts by date);
// then the other matches.
const PLATFORM = "https://platform-api.tver.jp";
const SERVICE = "https://service-api.tver.jp";
const headers = { "x-tver-platform-type": "web" };
const getJson = async (url, init = {}) => {
  const res = await fetch(url, { ...init, signal: AbortSignal.timeout(15000) });
  if (!res.ok) throw new Error(`TVer answered ${res.status} for ${new URL(url).pathname}`);
  return res.json();
};
const contents = (r) => r?.result?.contents ?? [];

const user = (
  await getJson(`${PLATFORM}/v2/api/platform_users/browser/create`, {
    method: "POST",
    headers: { "Content-Type": "application/x-www-form-urlencoded" },
    body: "device_type=pc",
  })
).result;
const auth = new URLSearchParams({ platform_uid: user.platform_uid, platform_token: user.platform_token });
const keywordSearch = async (words) =>
  contents(
    await getJson(`${PLATFORM}/service/api/v1/callKeywordSearch?${auth}&keyword=${encodeURIComponent(words)}`, { headers }),
  ).filter((x) => x.type === "episode");

// TVer matches every word. "番組名 最新 2026" finds nothing, so words are dropped from the end
// until something matches.
const query = decodeURIComponent(location.pathname.replace(/^\/search\//, "")).trim();
let words = query.split(/\s+/);
let found = await keywordSearch(words.join(" "));
while (found.length === 0 && words.length > 1) {
  words = words.slice(0, -1);
  found = await keywordSearch(words.join(" "));
}

// Names are compared without spaces, punctuation, width or case.
const plain = (s) => (s || "").normalize("NFKC").toLowerCase().replace(/[^\p{L}\p{N}]/gu, "");
const wanted = plain(words.join(""));
const dropped = query.split(/\s+/).slice(words.length).map(plain).filter(Boolean);
const bySeries = new Map();
for (const { content: c } of found) {
  if (c.seriesID && !bySeries.has(c.seriesID)) bySeries.set(c.seriesID, c);
}
// 0: the same name; otherwise how much longer the name is than the query.
const matching = [...bySeries.values()]
  .filter((c) => wanted && plain(c.seriesTitle).includes(wanted))
  .sort((a, b) => plain(a.seriesTitle).length - plain(b.seriesTitle).length)
  .slice(0, 3);

const jst = (sec) => {
  const d = new Date(sec * 1000 + 9 * 3600 * 1000);
  return { year: d.getUTCFullYear(), month: d.getUTCMonth() + 1, iso: d.toISOString().slice(0, 19) + "+09:00" };
};
const drop = (r) => Object.fromEntries(Object.entries(r).filter(([, v]) => v !== undefined && v !== null && v !== ""));

// An episode with its metadata (description, and when streaming started: broadcast labels have no year).
const episode = async (c) => {
  let meta = {};
  try {
    meta = await getJson(`https://statics.tver.jp/content/episode/${c.id}.json`);
  } catch {
    // Best effort: the result stays usable without it.
  }
  const start = meta.viewStatus?.startAt;
  const md = (c.broadcastDateLabel || "").match(/(\d{1,2})月(\d{1,2})日/);
  let published;
  if (md && start) {
    // Aired in December and put up in January: the year before.
    const s = jst(start);
    const year = Number(md[1]) > s.month ? s.year - 1 : s.year;
    published = `${year}-${md[1].padStart(2, "0")}-${md[2].padStart(2, "0")}`;
  }
  return {
    order: published ?? (start ? jst(start).iso.slice(0, 10) : ""),
    result: drop({
      kind: "episode",
      title: c.title,
      url: `https://tver.jp/episodes/${c.id}`,
      by: c.broadcasterName,
      series: c.seriesTitle,
      published,
      duration: c.duration || undefined,
      description: (meta.description || "").replace(/\s+/g, " ").trim().slice(0, 200),
      available_until: c.endAt ? jst(c.endAt).iso : undefined,
    }),
  };
};

const listOf = async (series) => {
  const seasons = contents(await getJson(`${SERVICE}/api/v1/callSeriesSeasons/${series.seriesID}`, { headers }));
  const lists = await Promise.all(
    seasons.map(async (s) =>
      contents(await getJson(`${PLATFORM}/service/api/v1/callSeasonEpisodes/${s.content.id}?${auth}`, { headers })),
    ),
  );
  const seen = new Set();
  const all = lists.flat().filter((x) => x.type === "episode" && !seen.has(x.content.id) && seen.add(x.content.id));
  const episodes = await Promise.all(all.map((x) => episode(x.content)));
  // Episodes that have a word TVer's search did not match ("全編") come first, then broadcast episodes
  // before undated extras (trailers, interviews), newest first; the sort is stable, so TVer's order
  // stays within a day.
  const rank = (e) => dropped.filter((w) => plain(e.result.title).includes(w)).length * 2 + (e.result.published ? 1 : 0);
  return episodes
    .sort((a, b) => rank(b) - rank(a) || (a.order < b.order ? 1 : a.order > b.order ? -1 : 0))
    .map((e) => e.result);
};

const results = [];
const urls = new Set();
const push = (r) => {
  if (results.length >= limit || urls.has(r.url) || (kind && r.kind !== kind)) return;
  urls.add(r.url);
  results.push(r);
};
const lists = await Promise.all(matching.map(listOf));
matching.forEach((s, i) => {
  push(
    drop({
      kind: "series",
      title: s.seriesTitle,
      url: `https://tver.jp/series/${s.seriesID}`,
      by: s.broadcasterName,
      published: lists[i].find((e) => e.published)?.published,
      episodes: lists[i].length,
    }),
  );
  lists[i].forEach(push);
});
if (results.length < limit && kind !== "series") {
  const rest = found.filter((x) => !urls.has(`https://tver.jp/episodes/${x.content.id}`)).slice(0, limit);
  for (const e of await Promise.all(rest.map((x) => episode(x.content)))) push(e.result);
}
return results;
