// 70 results named after the query; "fail" fails and "slow ..." takes a while.
const query = new URLSearchParams(location.search).get("q");
if (query === "fail") throw new Error("fake search failure");
if (query.startsWith("slow")) await new Promise((r) => setTimeout(r, 1500));
const all = Array.from({ length: 70 }, (_, i) => ({
  kind: "video",
  title: `${query} ${sort || ""}${i + 1}`,
  url: `${location.origin}/video/${i + 1}`,
  by: "Fake",
  published: i % 2 ? "2023" : `${new Date().getFullYear()}-01-05`,
  duration: 60 * (i + 1),
  // Every third has none.
  ...(i % 3 === 2 ? {} : { image: `${location.origin}/picture-${i % 3}.svg` }),
}));
return { total: all.length, results: all.slice(0, limit) };
