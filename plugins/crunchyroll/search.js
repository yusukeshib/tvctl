// tvctl search crunchyroll: series, movies, episodes and music from the search API the site itself uses.
// Runs as the body of `async (limit, kind, sort) => { ... }` (the service's search has no sort); returns
// [{kind, title, url, by?, series?, season?, episode?, published?, duration?, description?}]
// in Crunchyroll's order: its top results, then series and movies, music, episodes.
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const t0 = Date.now();
// Cloudflare's automatic check passes within seconds; past that it wants a human (same as `open`).
while (/Just a moment/.test(document.title) && Date.now() - t0 < 12000) await sleep(300);
if (/Just a moment/.test(document.title))
  throw new Error(
    "Crunchyroll's Cloudflare check (\"Verify you are human\") blocks tvctl's Chrome: run `tvctl auth login crunchyroll`, open any Crunchyroll episode in that window, pass the check, quit that Chrome (Cmd+Q) and try again",
  );
while (!window.__APP_CONFIG__?.cxApiParams && Date.now() - t0 < 15000) await sleep(100);
const client = window.__APP_CONFIG__?.cxApiParams?.anonClientId;
if (!client) throw new Error("Crunchyroll search page did not load");

const getJson = async (url, init) => {
  const res = await fetch(url, { ...init, signal: AbortSignal.timeout(15000) });
  if (!res.ok) throw new Error(`Crunchyroll answered ${res.status} for ${url.split("?")[0]}`);
  return res.json();
};
// The visitor's token the site uses before a login: enough to search.
const { access_token } = await getJson("/auth/v1/token", {
  method: "POST",
  headers: { Authorization: `Basic ${btoa(`${client}:`)}`, "Content-Type": "application/x-www-form-urlencoded" },
  body: "grant_type=client_id",
});
const params = new URLSearchParams({
  q: new URLSearchParams(location.search).get("q") ?? "",
  n: String(Math.min(limit, 50)),
  type: "top_results,series,movie_listing,music,episode",
  locale: "en-US",
});
const { data = [] } = await getJson(`/content/v3/discover/search?${params}`, {
  headers: { Authorization: `Bearer ${access_token}` },
});

const day = (s) => (/^\d{4}-\d{2}-\d{2}/.test(s || "") ? s.slice(0, 10) : undefined);
const seconds = (ms) => (ms ? Math.round(ms / 1000) : undefined);
const convert = (x) => {
  switch (x.type) {
    case "series":
      return {
        kind: "series",
        url: `/series/${x.id}`,
        published: x.series_metadata?.series_launch_year && String(x.series_metadata.series_launch_year),
      };
    case "movie_listing":
      return {
        kind: "video",
        url: `/watch/${x.movie_listing_metadata?.first_movie_id || x.id}`,
        published: x.movie_listing_metadata?.movie_release_year && String(x.movie_listing_metadata.movie_release_year),
        duration: seconds(x.movie_listing_metadata?.duration_ms),
      };
    case "episode": {
      const m = x.episode_metadata ?? {};
      return {
        kind: "video",
        url: `/watch/${x.id}`,
        series: m.series_title,
        season: m.season_title,
        episode: m.episode || undefined,
        published: day(m.episode_air_date),
        duration: seconds(m.duration_ms),
      };
    }
    case "musicVideo":
    case "musicConcert":
      return {
        kind: "video",
        url: x.type === "musicVideo" ? `/watch/musicvideo/${x.id}` : `/watch/concert/${x.id}`,
        by: x.displayArtistName || x.artist?.name,
        published: day(x.originalRelease),
        duration: seconds(x.durationMs),
      };
    default:
      return null;
  }
};
// The picture in the size nearest to a card's on a TV.
const picture = (x) => {
  const sizes = (x.images?.thumbnail ?? x.images?.poster_wide)?.flat() ?? [];
  const by = (i) => Math.abs((i.width ?? 0) - 640);
  return sizes.sort((a, b) => by(a) - by(b))[0]?.source;
};
const seen = new Set();
const results = [];
for (const type of ["top_results", "series", "movie_listing", "music", "episode"]) {
  for (const x of data.find((g) => g.type === type)?.items ?? []) {
    const c = convert(x);
    if (!c || !x.title || seen.has(c.url) || results.length >= limit) continue;
    seen.add(c.url);
    const { kind: k, url, ...rest } = c;
    const r = { kind: k, title: x.title, url: `https://www.crunchyroll.com${url}` };
    const description = (x.description || "").replace(/\s+/g, " ").trim().slice(0, 200);
    for (const [key, v] of Object.entries({ ...rest, description, image: picture(x) })) if (v) r[key] = v;
    results.push(r);
  }
}
return results;
