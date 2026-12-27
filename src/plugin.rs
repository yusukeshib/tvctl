//! Service plugins.
//!
//! A plugin is a directory `plugins/<name>/` containing a `plugin.toml` manifest
//! and `chrome.js`, the adapter evaluated in the player's Chrome pages.
//!
//! The adapter defines `window.__tvctl.run(action)` returning a status object.
//! Built-in plugins are embedded in the binary; external plugins are read from
//! `$TVCTL_PLUGIN_DIR` or `${XDG_CONFIG_HOME:-~/.config/tvctl/plugins` and override
//! built-ins with the same name.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use include_dir::{Dir, include_dir};
use serde::{Deserialize, Serialize};
use url::Url;

static BUILTIN: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/plugins");

/// The adapter file every plugin provides.
const ADAPTER: &str = "chrome.js";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Hosts handled by this plugin; subdomains match too.
    pub domains: Vec<String>,
    /// Player actions this plugin supports (`status` is always supported).
    pub actions: Vec<String>,
    /// Example URLs (shown in `tvctl --help` and `tvctl plugins`); each must be
    /// handled by this plugin.
    #[serde(default)]
    pub examples: Vec<String>,
    /// The command that opens this plugin's pages (e.g. `tvctl airplay`) when
    /// they are not opened by URL; `tvctl open` refuses its URLs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_by: Option<String>,
    /// Notes for agents and users: limits, accepted values, login hints.
    #[serde(default)]
    pub notes: Vec<String>,
    pub auth: Option<Auth>,
    /// `tvctl search`: the plugin's search page, scraped by its `search.js`.
    pub search: Option<Search>,
    /// The service only plays from this country (a lowercase country code such
    /// as `jp`); its hosts go through that region's proxy (`tvctl proxy set`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// Hosts (and their subdomains) that must go through the region's proxy:
    /// the site, its APIs and its video CDNs. Defaults to `domains`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proxy_domains: Vec<String>,
    /// Hosts below `proxy_domains` that are reached directly: pictures, which
    /// the home shows also while the region's tunnel is stopped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub direct_domains: Vec<String>,
}

/// The file with a plugin's search scraper.
pub const SEARCH_SCRIPT: &str = "search.js";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Search {
    /// Search page URL; `{query}` is replaced by the URL-encoded query.
    pub url: String,
    /// Result kinds the scraper reports (e.g. video, track, artist), shown in
    /// `tvctl plugins`.
    #[serde(default)]
    pub kinds: Vec<String>,
    /// Search pages limited to one kind (`tvctl search --kind`), by kind.
    #[serde(default)]
    pub kind_urls: BTreeMap<String, String>,
    /// Search pages of other sites of the service (`tvctl search --site`, e.g.
    /// a regional store), by the site names of `[auth]`.
    #[serde(default)]
    pub site_urls: BTreeMap<String, String>,
    /// Orders the service's own search offers (`tvctl search --sort`), from
    /// `SORTS`; the default order is the service's relevance. `search.js` gets
    /// the sort and applies it unless `sort_urls` has a page for it.
    #[serde(default)]
    pub sorts: Vec<String>,
    /// Search pages already in one order, by sort.
    #[serde(default)]
    pub sort_urls: BTreeMap<String, String>,
}

/// `--kind`, `--site` or `--sort` of a service.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SearchOption {
    pub name: &'static str,
    /// The value that is the same as none; a kind has no such value.
    pub default: Option<String>,
    pub values: Vec<String>,
}

/// The default order of search results: the service's relevance order.
pub const DEFAULT_SORT: &str = "relevance";

/// The orders a plugin can offer for `tvctl search --sort`, by the same names
/// in every plugin: newest first, most popular first (by the service's own
/// measure), best rated first.
pub const SORTS: &[&str] = &["date", "popular", "rating"];

impl Search {
    /// The service-side order for `--sort` (`None`: the default order), or an
    /// error naming the orders the service offers.
    pub fn check_sort<'a>(&self, sort: Option<&'a str>) -> Result<Option<&'a str>> {
        match sort {
            None => Ok(None),
            Some(s) if s == DEFAULT_SORT => Ok(None),
            Some(s) if self.sorts.iter().any(|x| x == s) => Ok(Some(s)),
            Some(s) if self.sorts.is_empty() => {
                bail!(
                    "unknown sort {s:?}: this service's search has no sort order besides {DEFAULT_SORT}"
                )
            }
            Some(s) => bail!(
                "unknown sort {s:?} (sorts: {DEFAULT_SORT}, {})",
                self.sorts.join(", ")
            ),
        }
    }

    /// The orders `tvctl search --sort` accepts for this service.
    pub fn sort_names(&self) -> Vec<&str> {
        std::iter::once(DEFAULT_SORT)
            .chain(self.sorts.iter().map(String::as_str))
            .collect()
    }

    /// What a search can be narrowed to or ordered by, as `tvctl search` takes
    /// it and the home shows it.
    fn options(&self, main_site: &str) -> Vec<SearchOption> {
        let mut options = Vec::new();
        let mut add = |name, default: Option<&str>, others: Vec<&String>| {
            if !others.is_empty() {
                let others = others.into_iter().cloned();
                options.push(SearchOption {
                    name,
                    default: default.map(str::to_string),
                    values: default
                        .map(str::to_string)
                        .into_iter()
                        .chain(others)
                        .collect(),
                });
            }
        };
        let kinds = self.kinds.iter();
        add(
            "kind",
            None,
            kinds.filter(|k| self.kind_urls.contains_key(*k)).collect(),
        );
        add("site", Some(main_site), self.site_urls.keys().collect());
        add("sort", Some(DEFAULT_SORT), self.sorts.iter().collect());
        options
    }

    /// The search page for `query`: of one `kind`, of another `site`, or in a
    /// service-side `sort` order when given.
    pub fn page_url(
        &self,
        query: &str,
        kind: Option<&str>,
        site: Option<&str>,
        sort: Option<&str>,
    ) -> Result<String> {
        let encoded: String = url::form_urlencoded::byte_serialize(query.as_bytes()).collect();
        // A path segment needs %20, not +.
        let encoded = encoded.replace('+', "%20");
        if let Some(template) = self.check_sort(sort)?.and_then(|s| self.sort_urls.get(s)) {
            if kind.is_some() || site.is_some() {
                bail!(
                    "--sort {} cannot be combined with --kind or --site",
                    sort.unwrap_or_default()
                );
            }
            return Ok(template.replace("{query}", &encoded));
        }
        let template = match (kind, site) {
            (Some(_), Some(_)) => bail!("--kind and --site cannot be combined"),
            (None, None) => &self.url,
            (None, Some(s)) => self.site_urls.get(s).ok_or_else(|| {
                let known: Vec<&str> = self.site_urls.keys().map(String::as_str).collect();
                if known.is_empty() {
                    anyhow::anyhow!("this service has no --site")
                } else {
                    anyhow::anyhow!("unknown site {s:?} (sites: {})", known.join(", "))
                }
            })?,
            (Some(k), None) => self.kind_urls.get(k).ok_or_else(|| {
                let known: Vec<&str> = self.kind_urls.keys().map(String::as_str).collect();
                if known.is_empty() {
                    anyhow::anyhow!("this service has no --kind")
                } else {
                    anyhow::anyhow!("unknown kind {k:?} (kinds: {})", known.join(", "))
                }
            })?,
        };
        Ok(template.replace("{query}", &encoded))
    }
}

/// Every player action a plugin can declare.
pub const ACTIONS: &[&str] = &[
    "play",
    "pause",
    "toggle",
    "next",
    "previous",
    "seek",
    "subtitles",
    "audio",
    "volume",
    "speed",
    "quality",
];

impl Manifest {
    /// Whether `action` is available for this plugin.
    pub fn supports(&self, action: &str) -> bool {
        action == "status" || self.actions.iter().any(|a| a == action)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Auth {
    /// Playback needs a login (otherwise a login is optional, e.g. for no ads).
    #[serde(default)]
    pub required: bool,
    pub login_url: String,
    pub cookie_url: String,
    pub logged_in_cookies: Vec<String>,
    #[serde(default)]
    pub login_mode: LoginMode,
    /// Name of the site described by the fields above, when `sites` lists more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    /// Further sites with their own logins (e.g. regional stores), by name.
    /// `auth login --site <name>` signs in to one; the service counts as logged
    /// in when any site is.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sites: BTreeMap<String, AuthSite>,
}

/// The login of one site of a service.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthSite {
    pub login_url: String,
    pub cookie_url: String,
    pub logged_in_cookies: Vec<String>,
}

impl Auth {
    /// Name of the main site (the top-level fields).
    pub fn main_site(&self) -> &str {
        self.site.as_deref().unwrap_or("default")
    }

    /// Every site, the main one first.
    pub fn all_sites(&self) -> Vec<(String, AuthSite)> {
        let main = AuthSite {
            login_url: self.login_url.clone(),
            cookie_url: self.cookie_url.clone(),
            logged_in_cookies: self.logged_in_cookies.clone(),
        };
        std::iter::once((self.main_site().to_string(), main))
            .chain(self.sites.iter().map(|(k, v)| (k.clone(), v.clone())))
            .collect()
    }

    /// The named site, or the main one when `name` is None.
    pub fn site(&self, name: Option<&str>) -> Result<AuthSite> {
        let all = self.all_sites();
        let want = name.unwrap_or(self.main_site());
        match all.iter().find(|(k, _)| k == want) {
            Some((_, s)) => Ok(s.clone()),
            None => bail!(
                "unknown site {want:?} (sites: {})",
                all.iter()
                    .map(|(k, _)| k.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

/// How `auth login` opens the login page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginMode {
    /// A plain Chrome (no DevTools connection) on the profile; finishes when the
    /// user quits Chrome. Needed for sites such as Google that refuse sign-in in
    /// automated browsers.
    #[default]
    Plain,
    /// A window of the controlled Chrome; finishes when that window closes.
    Controlled,
}

#[derive(Debug, Clone, Serialize)]
pub struct Plugin {
    #[serde(flatten)]
    pub manifest: Manifest,
    /// `builtin` or the directory it was loaded from.
    pub source: String,
    #[serde(skip)]
    files: BTreeMap<String, String>,
}

impl Plugin {
    pub fn name(&self) -> &str {
        &self.manifest.name
    }

    /// What `tvctl plugins` shows: what an agent needs to use the service,
    /// without internals such as login cookies.
    pub fn summary(&self) -> serde_json::Value {
        let m = &self.manifest;
        let login = m.auth.as_ref().map(|a| {
            let sites: Vec<String> = a.all_sites().into_iter().map(|(k, _)| k).collect();
            let commands: Vec<String> = if sites.len() > 1 {
                std::iter::once(format!("tvctl auth login {}", m.name))
                    .chain(
                        a.sites
                            .keys()
                            .map(|s| format!("tvctl auth login {} --site {s}", m.name)),
                    )
                    .collect()
            } else {
                vec![format!("tvctl auth login {}", m.name)]
            };
            let mut v = serde_json::json!({
                "required": a.required,
                "commands": commands,
            });
            if sites.len() > 1 {
                v["sites"] = serde_json::json!(sites);
            }
            v
        });
        let options = self.search_options();
        let values = |name| {
            let option = options.iter().find(|o| o.name == name);
            option.map_or(&[][..], |o| &o.values)
        };
        serde_json::json!({
            "name": m.name,
            "description": m.description,
            "domains": m.domains,
            "examples": m.examples,
            "opened_by": m.opened_by,
            "actions": m.actions,
            "login": login,
            "region": m.region.as_ref().map(|r| serde_json::json!({
                "country": r,
                "proxy_command": format!("tvctl proxy set {r} <url>"),
            })),
            "search": m.search.as_ref().map(|s| serde_json::json!({
                "command": format!("tvctl search {} <query>", m.name),
                "kinds": s.kinds,
                "kind_filter": values("kind"),
                "sites": values("site"),
                "sorts": s.sort_names(),
            })),
            "notes": m.notes,
            "source": self.source,
        })
    }

    /// See `Search::options`.
    pub fn search_options(&self) -> Vec<SearchOption> {
        let main = self
            .manifest
            .auth
            .as_ref()
            .map_or("main", |a| a.main_site());
        let search = self.manifest.search.as_ref();
        search.map(|s| s.options(main)).unwrap_or_default()
    }

    /// Hosts sent to the region's proxy (with subdomains); empty without a region.
    pub fn proxy_domains(&self) -> &[String] {
        let m = &self.manifest;
        match (&m.region, m.proxy_domains.is_empty()) {
            (None, _) => &[],
            (Some(_), true) => &m.domains,
            (Some(_), false) => &m.proxy_domains,
        }
    }

    pub fn file(&self, name: &str) -> Option<&str> {
        self.files.get(name).map(String::as_str)
    }

    fn handles_host(&self, host: &str) -> bool {
        self.manifest
            .domains
            .iter()
            .any(|d| host == d || host.ends_with(&format!(".{d}")))
    }

    pub(crate) fn from_files(files: BTreeMap<String, String>, source: String) -> Result<Plugin> {
        let manifest_src = files.get("plugin.toml").context("missing plugin.toml")?;
        let manifest: Manifest = toml::from_str(manifest_src).context("parsing plugin.toml")?;
        if manifest.domains.is_empty() {
            bail!("plugin {}: `domains` is empty", manifest.name);
        }
        match &manifest.region {
            Some(r) => crate::proxy::check_region(r)
                .with_context(|| format!("plugin {}", manifest.name))?,
            None if !(manifest.proxy_domains.is_empty() && manifest.direct_domains.is_empty()) => {
                bail!(
                    "plugin {}: `proxy_domains` and `direct_domains` need `region`",
                    manifest.name
                )
            }
            None => {}
        }
        for a in &manifest.actions {
            if !ACTIONS.contains(&a.as_str()) {
                bail!(
                    "plugin {}: unknown action {a:?} (known: {})",
                    manifest.name,
                    ACTIONS.join(", ")
                );
            }
        }
        for e in &manifest.examples {
            let host = parse_url(e)
                .ok()
                .and_then(|u| u.host_str().map(str::to_string))
                .unwrap_or_default();
            let handled = manifest
                .domains
                .iter()
                .any(|d| host == *d || host.ends_with(&format!(".{d}")));
            if !handled {
                bail!(
                    "plugin {}: example {e:?} is not on one of its domains",
                    manifest.name
                );
            }
        }
        if let Some(a) = &manifest.auth
            && a.sites.contains_key(a.main_site())
        {
            bail!(
                "plugin {}: site {:?} is both the main site and in `sites`",
                manifest.name,
                a.main_site()
            );
        }
        if let Some(s) = &manifest.search {
            if std::iter::once(&s.url)
                .chain(s.kind_urls.values())
                .chain(s.site_urls.values())
                .chain(s.sort_urls.values())
                .any(|u| !u.contains("{query}"))
            {
                bail!("plugin {}: a search url has no {{query}}", manifest.name);
            }
            if let Some(x) = s.sorts.iter().find(|x| !SORTS.contains(&x.as_str())) {
                bail!(
                    "plugin {}: unknown sort {x:?} (sorts: {})",
                    manifest.name,
                    SORTS.join(", ")
                );
            }
            if let Some(x) = s.sort_urls.keys().find(|x| !s.sorts.contains(x)) {
                bail!(
                    "plugin {}: sort_urls has {x:?}, which is not in sorts",
                    manifest.name
                );
            }
            if !files.contains_key(SEARCH_SCRIPT) {
                bail!(
                    "plugin {}: has [search] but no {SEARCH_SCRIPT}",
                    manifest.name
                );
            }
        }
        if !files.contains_key(ADAPTER) {
            bail!("plugin {}: missing {ADAPTER}", manifest.name);
        }
        Ok(Plugin {
            manifest,
            source,
            files,
        })
    }
}

#[derive(Debug, Default)]
pub struct Registry {
    plugins: Vec<Plugin>,
}

impl Registry {
    /// Loads built-in plugins, then external ones (which override by name).
    pub fn load() -> Result<Registry> {
        Registry::load_with(external_dir())
    }

    fn load_with(external: Option<PathBuf>) -> Result<Registry> {
        let mut registry = Registry::default();
        for dir in BUILTIN.dirs() {
            let files = dir
                .files()
                .filter_map(|f| {
                    let name = f.path().file_name()?.to_str()?.to_string();
                    Some((name, f.contents_utf8()?.to_string()))
                })
                .collect();
            let plugin = Plugin::from_files(files, "builtin".into())
                .with_context(|| format!("built-in plugin {}", dir.path().display()))?;
            registry.insert(plugin);
        }
        if let Some(root) = external.filter(|d| d.is_dir()) {
            for entry in std::fs::read_dir(&root)? {
                let path = entry?.path();
                if path.join("plugin.toml").is_file() {
                    let plugin =
                        load_dir(&path).with_context(|| format!("plugin {}", path.display()))?;
                    registry.insert(plugin);
                }
            }
        }
        Ok(registry)
    }

    fn insert(&mut self, plugin: Plugin) {
        self.plugins.retain(|p| p.name() != plugin.name());
        self.plugins.push(plugin);
        self.plugins.sort_by(|a, b| a.name().cmp(b.name()));
    }

    pub fn plugins(&self) -> &[Plugin] {
        &self.plugins
    }

    pub fn get(&self, name: &str) -> Option<&Plugin> {
        self.plugins.iter().find(|p| p.name() == name)
    }

    /// Finds the plugin for a URL. Returns the normalized URL too.
    pub fn for_url(&self, input: &str) -> Result<(&Plugin, Url)> {
        let url = parse_url(input)?;
        let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
        let plugin = self.plugins.iter().find(|p| p.handles_host(&host));
        match plugin {
            Some(p) => Ok((p, url)),
            None => {
                let names: Vec<&str> = self.plugins.iter().map(|p| p.name()).collect();
                bail!(
                    "no plugin handles {host} (installed plugins: {})",
                    names.join(", ")
                )
            }
        }
    }

    /// `tvctl plugins NAME`: one plugin's summary.
    pub fn describe(&self, name: &str) -> Result<serde_json::Value> {
        match self.get(name) {
            Some(p) => Ok(p.summary()),
            None => {
                let names: Vec<&str> = self.plugins.iter().map(|p| p.name()).collect();
                bail!("no plugin named {name:?} (plugins: {})", names.join(", "))
            }
        }
    }

    /// The "Services" section of `tvctl --help`.
    pub fn help_section(&self) -> String {
        let mut s = String::from(
            "Services (installed plugins). `tvctl plugins <name>` shows a service's URLs,\n\
             supported commands, login and notes; read it before using a service:\n",
        );
        for p in &self.plugins {
            let m = &p.manifest;
            let login = match &m.auth {
                Some(a) if a.required => "login required",
                Some(_) => "login optional",
                None => "no login",
            };
            let region = match &m.region {
                Some(r) => format!(", needs a {} proxy", r.to_ascii_uppercase()),
                None => String::new(),
            };
            s.push_str(&format!(
                "  {:<12} {} ({login}{region})\n",
                m.name, m.description
            ));
            if let Some(cmd) = &m.opened_by {
                s.push_str(&format!("  {:<12} opened by `{cmd}`\n", ""));
            } else if let Some(e) = m.examples.first() {
                s.push_str(&format!("  {:<12} e.g. tvctl open '{e}'\n", ""));
            }
        }
        s.trim_end().to_string()
    }

    /// The services with search and their options, for `tvctl search --help`.
    pub fn search_help(&self) -> String {
        let mut s = String::from("Services and their options (one of them at a time):\n");
        for p in self.plugins.iter().filter(|p| p.manifest.search.is_some()) {
            let options: Vec<String> = p
                .search_options()
                .iter()
                .map(|o| {
                    let default = o.default.as_deref().unwrap_or("all kinds");
                    format!("--{} {} (default: {default})", o.name, o.values.join("|"))
                })
                .collect();
            let options = if options.is_empty() {
                "(none)".to_string()
            } else {
                options.join("  ")
            };
            s.push_str(&format!("  {:<12} {options}\n", p.name()));
        }
        s.trim_end().to_string()
    }
}

fn parse_url(input: &str) -> Result<Url> {
    let input = input.trim();
    let with_scheme = if input.contains("://") {
        input.to_string()
    } else {
        format!("https://{input}")
    };
    let url = Url::parse(&with_scheme).with_context(|| format!("invalid URL {input:?}"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        bail!("not a web URL: {input}");
    }
    Ok(url)
}

pub fn external_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("TVCTL_PLUGIN_DIR") {
        return Some(PathBuf::from(dir));
    }
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(config.join("tvctl").join("plugins"))
}

fn load_dir(dir: &Path) -> Result<Plugin> {
    let mut files = BTreeMap::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_file()
            && let (Some(name), Ok(content)) = (
                path.file_name().and_then(|n| n.to_str()),
                std::fs::read_to_string(&path),
            )
        {
            files.insert(name.to_string(), content);
        }
    }
    Plugin::from_files(files, dir.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_urls() {
        let r = Registry::load().unwrap();
        let spotify = r.get("spotify").unwrap().manifest.search.as_ref().unwrap();
        assert_eq!(
            spotify.page_url("First Love", None, None, None).unwrap(),
            "https://open.spotify.com/search/First%20Love"
        );
        assert_eq!(
            spotify.page_url("a&b", Some("track"), None, None).unwrap(),
            "https://open.spotify.com/search/a%26b/tracks"
        );
        assert!(spotify.page_url("x", Some("podcast"), None, None).is_err());
        let e = spotify.page_url("x", None, None, Some("date")).unwrap_err();
        assert!(format!("{e}").contains("no sort order"), "{e}");
        let prime = r
            .get("primevideo")
            .unwrap()
            .manifest
            .search
            .as_ref()
            .unwrap();
        assert!(
            prime
                .page_url("x", None, Some("jp"), Some("relevance"))
                .unwrap()
                .starts_with("https://www.amazon.co.jp/s?k=x")
        );
        assert!(prime.page_url("x", None, Some("uk"), None).is_err());
        for p in ["netflix", "crunchyroll", "primevideo"] {
            assert!(r.get(p).unwrap().file(SEARCH_SCRIPT).is_some(), "{p}");
        }
        let yt = r.get("youtube").unwrap();
        assert!(yt.file(SEARCH_SCRIPT).is_some());
        assert_eq!(
            yt.manifest
                .search
                .as_ref()
                .unwrap()
                .page_url("日本", None, None, None)
                .unwrap(),
            "https://www.youtube.com/results?search_query=%E6%97%A5%E6%9C%AC"
        );
        let yts = yt.manifest.search.as_ref().unwrap();
        assert!(yts.page_url("x", Some("video"), None, None).is_err());
        // YouTube's "Sort by: Popularity" is a page of its own.
        assert_eq!(
            yts.page_url("a b", None, None, Some("popular")).unwrap(),
            "https://www.youtube.com/results?search_query=a%20b&sp=CAM%3D"
        );
        assert_eq!(yts.check_sort(Some("popular")).unwrap(), Some("popular"));
        assert_eq!(yts.check_sort(Some("relevance")).unwrap(), None);
        let e = yts.check_sort(Some("date")).unwrap_err();
        assert!(
            format!("{e}").contains("(sorts: relevance, popular)"),
            "{e}"
        );
    }

    #[test]
    fn every_search_option_works_and_has_a_name_on_screen() {
        let registry = Registry::load_with(None).unwrap();
        let ui = include_str!("ui/parts.js");
        let mut seen = Vec::new();
        for p in registry.plugins() {
            let Some(search) = &p.manifest.search else {
                continue;
            };
            for o in p.search_options() {
                assert!(registry.search_help().contains(&o.values.join("|")));
                for v in &o.values {
                    let v = (Some(v) != o.default.as_ref()).then_some(v.as_str());
                    let of = |name| v.filter(|_| o.name == name);
                    let url = search.page_url("x", of("kind"), of("site"), of("sort"));
                    assert!(url.is_ok(), "{} {o:?}: {url:?}", p.name());
                }
                for v in &o.values {
                    assert!(ui.contains(&format!(" {v}: T(")), "no name for {v}");
                }
                seen.push(format!("{} {} {}", p.name(), o.name, o.values.join("|")));
            }
        }
        assert_eq!(
            seen,
            [
                "primevideo site us|jp",
                "spotify kind track|album|artist|playlist|show|episode",
                "tver kind series|episode",
                "youtube sort relevance|popular",
            ]
        );
    }

    #[test]
    fn search_sorts_are_checked() {
        let toml = |extra: &str| {
            BTreeMap::from([
                (
                    "plugin.toml".to_string(),
                    format!(
                        "name = \"x\"\ndomains = [\"x.com\"]\nactions = []\n[search]\nurl = \"https://x.com/s?q={{query}}\"\n{extra}"
                    ),
                ),
                ("chrome.js".to_string(), String::new()),
                ("search.js".to_string(), String::new()),
            ])
        };
        assert!(Plugin::from_files(toml("sorts = [\"date\"]\n"), "t".into()).is_ok());
        let e = Plugin::from_files(toml("sorts = [\"newest\"]\n"), "t".into()).unwrap_err();
        assert!(format!("{e}").contains("unknown sort"), "{e}");
        let e = Plugin::from_files(
            toml("[search.sort_urls]\ndate = \"https://x.com/s?q={query}&o=new\"\n"),
            "t".into(),
        )
        .unwrap_err();
        assert!(format!("{e}").contains("not in sorts"), "{e}");
        let p = Plugin::from_files(
            toml("sorts = [\"date\"]\n[search.kind_urls]\nv = \"https://x.com/v?q={query}\"\n[search.sort_urls]\ndate = \"https://x.com/s?q={query}&o=new\"\n"),
            "t".into(),
        )
        .unwrap();
        let s = p.manifest.search.as_ref().unwrap();
        assert_eq!(
            s.page_url("q", None, None, Some("date")).unwrap(),
            "https://x.com/s?q=q&o=new"
        );
        assert!(s.page_url("q", Some("v"), None, Some("date")).is_err());
    }

    #[test]
    fn search_needs_its_script() {
        let files = BTreeMap::from([
            (
                "plugin.toml".to_string(),
                "name = \"x\"\ndomains = [\"x.com\"]\nactions = []\n[search]\nurl = \"https://x.com/s?q={query}\"\n".to_string(),
            ),
            ("chrome.js".to_string(), String::new()),
        ]);
        let e = Plugin::from_files(files, "test".into()).unwrap_err();
        assert!(format!("{e}").contains("search.js"), "{e}");
    }

    #[test]
    fn builtins_load_and_route() {
        let r = Registry::load().unwrap();
        let yt = r.get("youtube").expect("youtube plugin");
        assert!(yt.file("chrome.js").is_some());
        for u in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "youtu.be/dQw4w9WgXcQ",
            "https://m.youtube.com/shorts/dQw4w9WgXcQ",
            "https://music.youtube.com/watch?v=dQw4w9WgXcQ",
        ] {
            assert_eq!(r.for_url(u).unwrap().0.name(), "youtube", "{u}");
        }
        for u in [
            "https://www.amazon.com/gp/video/detail/B0GHXVBQLM",
            "amazon.com/dp/B0GHXVBQLM",
            "https://www.amazon.co.jp/-/en/gp/video/detail/B09R26WLZ5",
            "https://www.primevideo.com/detail/0HO80FV4Z40LP5NE2D9K7AQ0KD",
        ] {
            assert_eq!(r.for_url(u).unwrap().0.name(), "primevideo", "{u}");
        }
        for u in [
            "https://www.netflix.com/watch/81716297?trackId=264090261",
            "netflix.com/title/70264888",
        ] {
            assert_eq!(r.for_url(u).unwrap().0.name(), "netflix", "{u}");
        }
        for u in [
            "https://www.crunchyroll.com/watch/G0DUND0K2/the-journeys-end",
            "crunchyroll.com/ja/series/GG5H5XQX4",
        ] {
            assert_eq!(r.for_url(u).unwrap().0.name(), "crunchyroll", "{u}");
        }
        assert!(r.for_url("https://example.com/").is_err());
        assert!(r.for_url("https://notyoutube.com/").is_err());
        assert!(r.for_url("file:///etc/passwd").is_err());
    }

    fn write_plugin(root: &Path, name: &str, manifest: &str, files: &[&str]) {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
        for f in files {
            std::fs::write(dir.join(f), "// test").unwrap();
        }
    }

    #[test]
    fn regions_and_proxy_domains() {
        let load = |extra: &str| {
            let files: BTreeMap<String, String> = [
                (
                    "plugin.toml".to_string(),
                    format!("name = \"x\"\ndomains = [\"x.jp\"]\nactions = []\n{extra}"),
                ),
                (ADAPTER.to_string(), String::new()),
            ]
            .into();
            Plugin::from_files(files, "test".into())
        };
        assert!(load("").unwrap().proxy_domains().is_empty());
        assert_eq!(load("region = \"jp\"").unwrap().proxy_domains(), ["x.jp"]);
        let p = load("region = \"jp\"\nproxy_domains = [\"x.jp\", \"cdn.jp\"]").unwrap();
        assert_eq!(p.proxy_domains(), ["x.jp", "cdn.jp"]);
        assert_eq!(
            p.summary()["region"]["proxy_command"],
            "tvctl proxy set jp <url>"
        );
        assert!(load("region = \"JP\"").is_err());
        assert!(load("proxy_domains = [\"x.jp\"]").is_err());
        assert!(load("direct_domains = [\"x.jp\"]").is_err());
        let r = Registry::load_with(None).unwrap();
        assert_eq!(
            r.get("tver").unwrap().manifest.region.as_deref(),
            Some("jp")
        );
        assert!(r.help_section().contains("needs a JP proxy"));
    }

    #[test]
    fn every_builtin_is_valid() {
        let r = Registry::load_with(None).unwrap();
        assert!(!r.plugins().is_empty());
        for p in r.plugins() {
            assert_eq!(p.source, "builtin");
            assert!(p.file(ADAPTER).is_some(), "{} lacks {ADAPTER}", p.name());
            // Agents learn services from `tvctl --help` / `tvctl plugins`.
            assert!(
                !p.manifest.examples.is_empty() || p.manifest.opened_by.is_some(),
                "{} has no examples",
                p.name()
            );
            assert!(!p.manifest.notes.is_empty(), "{} has no notes", p.name());
            for e in &p.manifest.examples {
                assert_eq!(r.for_url(e).unwrap().0.name(), p.name(), "{e}");
            }
            if let Some(a) = &p.manifest.auth {
                for (site, s) in a.all_sites() {
                    Url::parse(&s.login_url).unwrap();
                    Url::parse(&s.cookie_url).unwrap();
                    assert!(!s.logged_in_cookies.is_empty(), "{} {site}", p.name());
                }
            }
        }
    }

    #[test]
    fn external_plugins_add_and_override() {
        let dir = tempfile::tempdir().unwrap();
        write_plugin(
            dir.path(),
            "youtube",
            "name = \"youtube\"\ndomains = [\"youtube.com\"]\nactions = [\"play\"]\n",
            &["chrome.js"],
        );
        write_plugin(
            dir.path(),
            "example",
            "name = \"example\"\ndomains = [\"example.com\"]\nactions = [\"play\"]\n",
            &["chrome.js"],
        );
        std::fs::create_dir_all(dir.path().join("not-a-plugin")).unwrap();
        let r = Registry::load_with(Some(dir.path().to_path_buf())).unwrap();
        let yt = r.get("youtube").unwrap();
        assert_eq!(yt.manifest.actions, ["play"]);
        assert_eq!(yt.source, dir.path().join("youtube").display().to_string());
        assert_eq!(
            r.plugins().iter().filter(|p| p.name() == "youtube").count(),
            1
        );
        assert_eq!(
            r.for_url("https://sub.example.com/v").unwrap().0.name(),
            "example"
        );
        assert!(r.get("not-a-plugin").is_none());
    }

    #[test]
    fn broken_external_plugin_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        write_plugin(dir.path(), "bad", "name = \"bad\"\n", &[]);
        let e = Registry::load_with(Some(dir.path().to_path_buf())).unwrap_err();
        assert!(format!("{e:#}").contains("bad"), "{e:#}");
    }

    #[test]
    fn missing_external_dir_is_fine() {
        let r = Registry::load_with(Some(PathBuf::from("/nonexistent/tvctl-plugins"))).unwrap();
        assert!(r.get("youtube").is_some());
    }

    #[test]
    fn url_normalization() {
        assert_eq!(
            parse_url("youtu.be/x").unwrap().as_str(),
            "https://youtu.be/x"
        );
        assert_eq!(
            parse_url(" http://a.com/b ").unwrap().as_str(),
            "http://a.com/b"
        );
        assert!(parse_url("ftp://a.com/").is_err());
        assert!(parse_url("").is_err());
    }

    #[test]
    fn manifest_validation() {
        let parse = |toml: &str, files: &[&str]| {
            let mut m: BTreeMap<String, String> = files
                .iter()
                .map(|f| (f.to_string(), String::new()))
                .collect();
            m.insert("plugin.toml".into(), toml.into());
            Plugin::from_files(m, "t".into())
        };
        assert!(
            parse(
                "name = \"x\"\ndomains = []\nactions = [\"play\"]",
                &["chrome.js"]
            )
            .is_err()
        );
        assert!(
            parse(
                "name = \"x\"\ndomains = [\"x.com\"]\nactions = [\"play\"]\ncolor = 1",
                &["chrome.js"]
            )
            .is_err()
        );
        // Manifests from before the WebView backend was removed.
        let e = parse(
            "name = \"x\"\ndomains = [\"x.com\"]\nbackends = [\"chrome\"]\nactions = [\"play\"]",
            &["chrome.js"],
        )
        .unwrap_err();
        assert!(format!("{e:#}").contains("backends"), "{e:#}");
        let auth = "name = \"x\"\ndomains = [\"x.com\"]\nactions = [\"play\"]\n[auth]\nlogin_url = \"https://x.com/login\"\ncookie_url = \"https://x.com\"\nlogged_in_cookies = [\"sid\"]\n";
        let p = parse(auth, &["chrome.js"]).unwrap();
        assert_eq!(p.manifest.auth.unwrap().logged_in_cookies, ["sid"]);
    }

    #[test]
    fn actions_are_validated_and_queried() {
        let parse = |toml: &str| {
            let mut m = BTreeMap::new();
            m.insert("plugin.toml".to_string(), toml.to_string());
            m.insert("chrome.js".to_string(), String::new());
            Plugin::from_files(m, "t".into())
        };
        let base = "name = \"x\"\ndomains = [\"x.com\"]\n";
        let e = parse(&format!("{base}actions = [\"fly\"]")).unwrap_err();
        assert!(format!("{e:#}").contains("unknown action"), "{e:#}");
        assert!(parse(base).is_err(), "actions is required");
        let p = parse(&format!("{base}actions = [\"play\", \"audio\"]")).unwrap();
        let m = &p.manifest;
        assert!(m.supports("status"));
        assert!(m.supports("play"));
        assert!(m.supports("audio"));
        assert!(!m.supports("seek"));
    }

    #[test]
    fn builtin_actions() {
        let r = Registry::load_with(None).unwrap();
        let yt = &r.get("youtube").unwrap().manifest;
        for a in ACTIONS {
            assert!(yt.supports(a), "youtube {a}");
        }
        let sp = &r.get("spotify").unwrap().manifest;
        for a in [
            "play", "pause", "toggle", "next", "previous", "seek", "volume",
        ] {
            assert!(sp.supports(a), "spotify {a}");
        }
        for a in ["subtitles", "audio", "speed", "quality"] {
            assert!(!sp.supports(a), "spotify {a}");
        }
        let pv = &r.get("primevideo").unwrap().manifest;
        for a in ACTIONS {
            assert_eq!(pv.supports(a), *a != "previous", "primevideo {a}");
        }
        let nf = &r.get("netflix").unwrap().manifest;
        for a in ACTIONS {
            let want = !matches!(*a, "previous" | "quality");
            assert_eq!(nf.supports(a), want, "netflix {a}");
        }
        let cr = &r.get("crunchyroll").unwrap().manifest;
        for a in ACTIONS {
            assert_eq!(cr.supports(a), *a != "previous", "crunchyroll {a}");
        }
    }

    #[test]
    fn summaries_and_help() {
        let r = Registry::load_with(None).unwrap();
        let pv = r.describe("primevideo").unwrap();
        assert_eq!(pv["login"]["required"], true);
        assert_eq!(
            pv["login"]["commands"],
            serde_json::json!([
                "tvctl auth login primevideo",
                "tvctl auth login primevideo --site jp"
            ])
        );
        assert_eq!(pv["login"]["sites"], serde_json::json!(["us", "jp"]));
        // Login internals are not part of the summary.
        assert!(!pv.to_string().contains("logged_in_cookies"));
        assert!(pv["notes"].as_array().unwrap().len() > 1);
        let yt = r.describe("youtube").unwrap();
        assert_eq!(yt["login"]["required"], false);
        assert!(yt["login"].get("sites").is_none());
        let e = r.describe("hulu").unwrap_err().to_string();
        assert!(
            e.contains("no plugin named \"hulu\" (plugins: airplay, crunchyroll, netflix, primevideo, spotify, tver, youtube)"),
            "{e}"
        );
        let help = r.help_section();
        assert!(
            help.contains("youtube") && help.contains("(login optional)"),
            "{help}"
        );
        assert!(
            help.contains("spotify") && help.contains("(login required)"),
            "{help}"
        );
        // An example must be on one of the plugin's domains.
        let mut files = BTreeMap::new();
        files.insert("chrome.js".to_string(), String::new());
        files.insert(
            "plugin.toml".to_string(),
            "name = \"x\"\ndomains = [\"x.com\"]\nactions = []\n\
             examples = [\"https://y.com/v\"]\n"
                .to_string(),
        );
        let e = Plugin::from_files(files, "t".into())
            .unwrap_err()
            .to_string();
        assert!(e.contains("not on one of its domains"), "{e}");
    }

    #[test]
    fn auth_sites() {
        let r = Registry::load_with(None).unwrap();
        let a = r.get("primevideo").unwrap().manifest.auth.as_ref().unwrap();
        let names: Vec<String> = a.all_sites().into_iter().map(|(k, _)| k).collect();
        assert_eq!(names, ["us", "jp"]);
        assert_eq!(a.site(None).unwrap().cookie_url, "https://www.amazon.com");
        assert_eq!(
            a.site(Some("jp")).unwrap().cookie_url,
            "https://www.amazon.co.jp"
        );
        let e = a.site(Some("uk")).unwrap_err().to_string();
        assert!(e.contains("unknown site \"uk\" (sites: us, jp)"), "{e}");
        // A single-site plugin has just the main site.
        let yt = r.get("youtube").unwrap().manifest.auth.as_ref().unwrap();
        assert_eq!(yt.all_sites().len(), 1);
        assert!(yt.site(None).is_ok());
        // The main site's name may not repeat in `sites`.
        let mut files = BTreeMap::new();
        files.insert("chrome.js".to_string(), String::new());
        files.insert(
            "plugin.toml".to_string(),
            "name = \"x\"\ndomains = [\"x.com\"]\nactions = []\n\
             [auth]\nsite = \"a\"\nlogin_url = \"https://x.com/l\"\ncookie_url = \"https://x.com\"\n\
             logged_in_cookies = [\"c\"]\n[auth.sites.a]\nlogin_url = \"https://x.com/l\"\n\
             cookie_url = \"https://x.com\"\nlogged_in_cookies = [\"c\"]\n"
                .to_string(),
        );
        let e = Plugin::from_files(files, "t".into())
            .unwrap_err()
            .to_string();
        assert!(e.contains("both the main site and in `sites`"), "{e}");
    }

    #[test]
    fn manifest_validation_minimal() {
        let mut files = BTreeMap::new();
        files.insert(
            "plugin.toml".to_string(),
            "name = \"x\"\ndomains = [\"x.com\"]\nactions = [\"play\"]\n".to_string(),
        );
        assert!(Plugin::from_files(files.clone(), "t".into()).is_err());
        files.insert("chrome.js".to_string(), String::new());
        assert!(Plugin::from_files(files, "t".into()).is_ok());
    }
}
