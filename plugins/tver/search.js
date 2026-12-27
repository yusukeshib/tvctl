// tvctl search tver: series and episodes from the API the TVer site itself uses.
// Runs as the body of `async (limit, kind, sort) => { ... }`; returns
// {total, results: [{kind, title, url, by?, series?, season?, published?, duration?, description?, available_until?}]}.
// A series the query names comes first, followed by all its episodes: those the rest of the query asks
// for (an episode number, a year, a word of the title), then the others, newest first (undated trailers
// and extras last; TVer's keyword search neither lists series nor sorts by date); then the other matches.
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

// Compared without spaces, punctuation, width or case, and with episode numbers in digits (第十一話 = 第11話).
const DIGITS = "〇一二三四五六七八九";
const digits = (k) => {
  if (!k.includes("十")) return [...k].map((c) => DIGITS.indexOf(c)).join("");
  const [tens, ones] = k.split("十");
  return String((tens ? DIGITS.indexOf(tens) : 1) * 10 + (ones ? DIGITS.indexOf(ones) : 0));
};
const norm = (s) =>
  (s || "")
    .normalize("NFKC")
    .toLowerCase()
    .replace(/第([〇一二三四五六七八九十]+)(?=話|回|夜|シーズン|期)/g, (_, k) => `第${digits(k)}`);
const plain = (s) => norm(s).replace(/[^\p{L}\p{N}]/gu, "");
const episodeNumber = (s) => {
  const m = norm(s).match(/第\s*(\d+)\s*[話回夜]|#\s*(\d+)|(?:^|\s)(\d+)\s*話|エピソード\s*(\d+)/);
  return m ? Number(m[1] ?? m[2] ?? m[3] ?? m[4]) : undefined;
};

// TVer matches every word. "番組名 最新 2026" finds nothing, so words are dropped from the end
// until something matches.
const query = decodeURIComponent(location.pathname.replace(/^\/search\//, "")).trim();
let kept = query.split(/\s+/);
let found = await keywordSearch(kept.join(" "));
while (found.length === 0 && kept.length > 1) {
  kept = kept.slice(0, -1);
  found = await keywordSearch(kept.join(" "));
}

// Words that say which episode, not which show. The others may name the show.
const SELECTOR = /^(第\d+(話|回|夜|シーズン|期)|\d+話|エピソード\d+|#\d+|(19|20)\d\d年?|(シーズン|season)\d+|最新[話回]?|最終[話回]|本編|放送分)$/;
const words = norm(query)
  .replace(/第\d+(話|回|夜|シーズン|期)|シーズン\s*\d+|エピソード\s*\d+|#\d+/g, (m) => ` ${m.replace(/\s/g, "")} `)
  .trim()
  .split(/\s+/);
const names = words.filter((w) => !SELECTOR.test(w) && plain(w));
// "VIVANT 第十一話" also matches specials that mention both, which hides the show itself: look for the
// show by each name word too.
const perWord = words.length > 1 ? await Promise.all(names.slice(0, 4).map(keywordSearch)) : [];
const bySeries = new Map();
for (const { content: c } of [...found, ...perWord.flat()]) {
  if (c.seriesID && !bySeries.has(c.seriesID)) bySeries.set(c.seriesID, c);
}
const wanted = names.length > 0 ? names : words;
const named = (title) => wanted.filter((w) => plain(title).includes(plain(w)));
const score = (title) => named(title).reduce((n, w) => n + plain(w).length, 0);
const best = Math.max(0, ...[...bySeries.values()].map((c) => score(c.seriesTitle)));
// The series that carry most of the query in their name, the closest name first.
const matching = [...bySeries.values()]
  .filter((c) => best > 0 && score(c.seriesTitle) === best)
  .sort((a, b) => plain(a.seriesTitle).length - plain(b.seriesTitle).length)
  .slice(0, 3);

const jst = (sec) => {
  const d = new Date(sec * 1000 + 9 * 3600 * 1000);
  return { year: d.getUTCFullYear(), month: d.getUTCMonth() + 1, iso: d.toISOString().slice(0, 19) + "+09:00" };
};
const drop = (r) => Object.fromEntries(Object.entries(r).filter(([, v]) => v !== undefined && v !== null && v !== ""));

// An episode with its metadata (description, and when streaming started: broadcast labels have no year).
const episode = async (c, season) => {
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
  } else {
    // Older broadcasts have only the year ("2023年放送").
    published = (c.broadcastDateLabel || "").match(/((?:19|20)\d\d)年/)?.[1];
  }
  return {
    order: published ?? (start ? jst(start).iso.slice(0, 10) : ""),
    result: drop({
      kind: "episode",
      title: c.title,
      url: `https://tver.jp/episodes/${c.id}`,
      by: c.broadcasterName,
      series: c.seriesTitle,
      season,
      published,
      duration: c.duration || undefined,
      description: (meta.description || "").replace(/\s+/g, " ").trim().slice(0, 200),
      image: `https://statics.tver.jp/images/content/thumbnail/episode/small/${c.id}.jpg`,
      available_until: c.endAt ? jst(c.endAt).iso : undefined,
    }),
  };
};

const isAsked = (word, e) => {
  const number = episodeNumber(word);
  if (number !== undefined) return episodeNumber(e.title) === number;
  const year = word.match(/^((?:19|20)\d\d)年?$/)?.[1];
  if (year) return (e.published ?? "").startsWith(year) || (e.season ?? "").includes(year);
  return plain(`${e.title} ${e.season ?? ""}`).includes(plain(word));
};

const listOf = async (series) => {
  const seasons = contents(await getJson(`${SERVICE}/api/v1/callSeriesSeasons/${series.seriesID}`, { headers }));
  const lists = await Promise.all(
    seasons.map(async (s) =>
      contents(await getJson(`${PLATFORM}/service/api/v1/callSeasonEpisodes/${s.content.id}?${auth}`, { headers })).map((x) => ({
        ...x,
        season: s.content.title,
      })),
    ),
  );
  const seen = new Set();
  const all = lists.flat().filter((x) => x.type === "episode" && !seen.has(x.content.id) && seen.add(x.content.id));
  const episodes = await Promise.all(all.map((x) => episode(x.content, x.season)));
  // Episodes the rest of the query asks for come first, then broadcast episodes before undated extras
  // (trailers, interviews), newest first; the sort is stable, so TVer's order stays within a day.
  const rest = words.filter((w) => plain(w) && !named(series.seriesTitle).includes(w));
  const asked = (e) => rest.filter((w) => isAsked(w, e.result)).length;
  const rank = (e) => asked(e) * 2 + (e.result.published ? 1 : 0);
  const hit = episodes.some((e) => asked(e) > 0);
  const sorted = episodes
    .sort((a, b) => rank(b) - rank(a) || (a.order < b.order ? 1 : a.order > b.order ? -1 : 0))
    .map((e) => e.result);
  // A name word that is neither in the series' name nor in its episodes: another series may be meant.
  const unsure = rest.some((w) => !SELECTOR.test(w)) && !hit && plain(series.seriesTitle) !== plain(names[0] ?? "");
  return { episodes: sorted, unsure };
};

const all = [];
const urls = new Set();
const push = (r) => {
  if (urls.has(r.url) || (kind && r.kind !== kind)) return;
  urls.add(r.url);
  all.push(r);
};
const pushSeries = (s, list) => {
  push(
    drop({
      kind: "series",
      title: s.seriesTitle,
      url: `https://tver.jp/series/${s.seriesID}`,
      by: s.broadcasterName,
      published: list.episodes.find((e) => e.published)?.published,
      episodes: list.episodes.length,
      image: `https://statics.tver.jp/images/content/thumbnail/series/small/${s.seriesID}.jpg`,
    }),
  );
  list.episodes.forEach(push);
};
const pushFound = async () => {
  if (kind === "series") return;
  const rest = found.filter((x) => !urls.has(`https://tver.jp/episodes/${x.content.id}`)).slice(0, limit);
  for (const e of await Promise.all(rest.map((x) => episode(x.content)))) push(e.result);
};
const lists = await Promise.all(matching.map(listOf));
const unsure = lists.length > 0 && lists.every((l) => l.unsure);
if (unsure) await pushFound();
matching.forEach((s, i) => pushSeries(s, lists[i]));
if (!unsure) await pushFound();
return { total: all.length, results: all.slice(0, limit) };
