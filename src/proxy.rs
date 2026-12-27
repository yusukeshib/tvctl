//! Regional proxies: services that only play from one country (plugins with
//! `region`) reach their hosts through a proxy in that country, set per region
//! with `tvctl proxy set`. tvctl's Chrome gets a PAC script that sends only those
//! hosts to the proxy; everything else connects directly.
//!
//! A region's proxy is either a URL or a WireGuard config imported with
//! `tvctl proxy import`: then the tvctl server runs the tunnel and serves its
//! SOCKS5 proxy on a local port, and the config (with its private key) stays in
//! the login keychain.

use std::collections::BTreeMap;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::auth;
use crate::plugin::Plugin;

/// Saved proxies (`proxy.json` in the data dir): region → proxy.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Config {
    pub regions: BTreeMap<String, Proxy>,
}

/// One region's proxy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Proxy {
    /// A proxy URL (`tvctl proxy set`).
    Url(String),
    /// A WireGuard tunnel run by the server (`tvctl proxy import`).
    WireGuard { wireguard: WireGuard },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireGuard {
    /// The local port of the tunnel's SOCKS5 proxy, fixed at import so
    /// Chrome's proxy settings stay the same across server restarts.
    pub port: u16,
    /// Changes on each import, so the server restarts the tunnel with the
    /// new config without reading the keychain to compare.
    #[serde(default)]
    pub id: u64,
}

impl Proxy {
    /// The URL Chrome uses.
    pub fn url(&self) -> String {
        match self {
            Proxy::Url(u) => u.clone(),
            Proxy::WireGuard { wireguard } => format!("socks5://127.0.0.1:{}", wireguard.port),
        }
    }

    pub fn wireguard(&self) -> Option<&WireGuard> {
        match self {
            Proxy::WireGuard { wireguard } => Some(wireguard),
            Proxy::Url(_) => None,
        }
    }
}

/// The keychain secret holding `region`'s WireGuard config.
pub fn secret_name(region: &str) -> String {
    format!("wireguard-{region}")
}

impl Config {
    /// `region`'s proxy URL.
    pub fn get(&self, region: &str) -> Option<String> {
        self.regions.get(region).map(Proxy::url)
    }
}

fn config_path(dir: &Path) -> PathBuf {
    dir.join("proxy.json")
}

fn load_from(dir: &Path) -> Config {
    std::fs::read_to_string(config_path(dir))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_in(dir: &Path, config: &Config) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = config_path(dir);
    std::fs::write(&path, serde_json::to_string_pretty(config)?)
        .with_context(|| format!("writing {}", path.display()))
}

pub fn load() -> Config {
    load_from(&auth::data_dir())
}

pub fn save(config: &Config) -> Result<()> {
    save_in(&auth::data_dir(), config)
}

/// A region name: a lowercase country code such as `jp`.
pub fn check_region(region: &str) -> Result<()> {
    if region.len() < 2 || !region.bytes().all(|b| b.is_ascii_lowercase()) {
        bail!("invalid region {region:?} (expected a lowercase country code such as jp)");
    }
    Ok(())
}

/// A parsed proxy URL.
#[derive(Debug, Clone, PartialEq)]
pub struct Endpoint {
    scheme: String,
    host: String,
    port: u16,
}

impl Endpoint {
    /// `socks5://host:port`, `http://host:port` or `https://host:port`.
    /// Chrome cannot send proxy credentials from a PAC script, so URLs with a
    /// user or password are refused.
    pub fn parse(raw: &str) -> Result<Endpoint> {
        let url =
            url::Url::parse(raw.trim()).with_context(|| format!("invalid proxy URL {raw:?}"))?;
        let scheme = url.scheme().to_string();
        if !matches!(scheme.as_str(), "socks5" | "http" | "https") {
            bail!(
                "unsupported proxy scheme {scheme:?} in {raw:?} (use socks5://, http:// or https://)"
            );
        }
        if !url.username().is_empty() || url.password().is_some() {
            bail!("proxy URLs with a user or password are not supported (Chrome cannot use them)");
        }
        if url.path() != "/" && !url.path().is_empty() || url.query().is_some() {
            bail!("a proxy URL is only scheme://host:port, got {raw:?}");
        }
        let host = url
            .host_str()
            .filter(|h| !h.is_empty())
            .with_context(|| format!("proxy URL {raw:?} has no host"))?
            .to_string();
        let port = url
            .port_or_known_default()
            .with_context(|| format!("proxy URL {raw:?} has no port"))?;
        Ok(Endpoint { scheme, host, port })
    }

    /// The PAC result for this proxy.
    fn pac_entry(&self) -> String {
        let kind = match self.scheme.as_str() {
            "socks5" => "SOCKS5",
            "https" => "HTTPS",
            _ => "PROXY",
        };
        format!("{kind} {}:{}", self.host, self.port)
    }

    /// Whether the proxy accepts TCP connections now.
    pub fn check_reachable(&self) -> Result<()> {
        let host = self.host.trim_start_matches('[').trim_end_matches(']');
        let addrs: Vec<_> = (host, self.port)
            .to_socket_addrs()
            .with_context(|| format!("resolving {host}"))?
            .collect();
        let mut last = None;
        for addr in addrs {
            match TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
                Ok(_) => return Ok(()),
                Err(e) => last = Some(e),
            }
        }
        match last {
            Some(e) => Err(e).with_context(|| format!("connecting to {}:{}", self.host, self.port)),
            None => bail!("{host} has no address"),
        }
    }
}

/// The PAC script for `plugins` and `config`: each region plugin's
/// `proxy_domains` (and their subdomains) go to that region's proxy, with no
/// DIRECT fallback (a dead proxy fails instead of revealing the real location);
/// its `direct_domains` and everything else are DIRECT. None when no region plugin has a proxy, so Chrome
/// runs without a PAC.
pub fn pac<'a>(plugins: impl IntoIterator<Item = &'a Plugin>, config: &Config) -> Option<String> {
    let mut rules: BTreeMap<String, String> = BTreeMap::new();
    let mut direct: Vec<String> = Vec::new();
    for p in plugins {
        let Some(region) = p.manifest.region.as_deref() else {
            continue;
        };
        let Some(endpoint) = config.get(region).and_then(|u| Endpoint::parse(&u).ok()) else {
            continue;
        };
        for d in p.proxy_domains() {
            rules.insert(d.to_ascii_lowercase(), endpoint.pac_entry());
        }
        let domains = p.manifest.direct_domains.iter();
        direct.extend(domains.map(|d| d.to_ascii_lowercase()));
    }
    if rules.is_empty() {
        return None;
    }
    let mut s =
        String::from("function FindProxyForURL(url, host) {\n  host = host.toLowerCase();\n");
    // First, as they are below the proxied ones.
    let direct = direct.iter().map(|d| (d, "DIRECT"));
    for (domain, entry) in direct.chain(rules.iter().map(|(d, e)| (d, e.as_str()))) {
        let d = serde_json::to_string(domain).expect("string");
        let dot = serde_json::to_string(&format!(".{domain}")).expect("string");
        let e = serde_json::to_string(entry).expect("string");
        s.push_str(&format!(
            "  if (host === {d} || dnsDomainIs(host, {dot})) return {e};\n"
        ));
    }
    s.push_str("  return \"DIRECT\";\n}\n");
    Some(s)
}

/// The Chrome flag that applies `pac`.
pub fn pac_flag(pac: &str) -> String {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(pac);
    format!("--proxy-pac-url=data:application/x-ns-proxy-autoconfig;base64,{b64}")
}

/// Checks that `plugin` can be used now: a plugin with a region needs that
/// region's proxy set and reachable.
pub fn require(plugin: &Plugin, config: &Config) -> Result<()> {
    let Some(region) = plugin.manifest.region.as_deref() else {
        return Ok(());
    };
    let Some(url) = config.get(region) else {
        bail!(
            "{} only plays from {} and needs a proxy there: run `tvctl proxy import {region} \
             <wireguard.conf>` with a VPN's WireGuard config for a server there, or \
             `tvctl proxy set {region} <url>`",
            plugin.name(),
            region.to_ascii_uppercase()
        );
    };
    Endpoint::parse(&url)?
        .check_reachable()
        .with_context(|| format!("the {region} proxy {url} is not reachable (is it running?)"))
}

/// `proxy status` without the server's view: each set region with its URL,
/// whether it is reachable, and the plugins that use it.
pub fn status<'a>(plugins: impl IntoIterator<Item = &'a Plugin> + Clone, config: &Config) -> Value {
    let mut regions = serde_json::Map::new();
    let mut wanted: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for p in plugins {
        if let Some(r) = &p.manifest.region {
            wanted
                .entry(r.clone())
                .or_default()
                .push(p.name().to_string());
        }
    }
    let names: std::collections::BTreeSet<&String> =
        config.regions.keys().chain(wanted.keys()).collect();
    for region in names {
        let url = config.get(region);
        let reachable =
            url.as_ref().map(
                |u| match Endpoint::parse(u).and_then(|e| e.check_reachable()) {
                    Ok(()) => json!(true),
                    Err(e) => json!(format!("{e:#}")),
                },
            );
        let mut v = json!({
            "proxy": url,
            "plugins": wanted.get(region).cloned().unwrap_or_default(),
        });
        if let Some(p) = config.regions.get(region) {
            v["type"] = json!(if p.wireguard().is_some() {
                "wireguard"
            } else {
                "url"
            });
        }
        match reachable {
            Some(Value::Bool(true)) => v["reachable"] = json!(true),
            Some(err) => {
                v["reachable"] = json!(false);
                v["error"] = err;
            }
            None => {}
        }
        regions.insert(region.clone(), v);
    }
    json!({ "regions": regions })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap as Map;

    fn plugin(toml: &str) -> Plugin {
        let files: Map<String, String> = [
            ("plugin.toml".to_string(), toml.to_string()),
            ("chrome.js".to_string(), String::new()),
        ]
        .into();
        Plugin::from_files(files, "test".into()).unwrap()
    }

    fn tver() -> Plugin {
        plugin(
            "name = \"tver\"\ndomains = [\"tver.jp\"]\nactions = []\nregion = \"jp\"\n\
             proxy_domains = [\"tver.jp\", \"streaks.jp\"]\n",
        )
    }

    fn youtube() -> Plugin {
        plugin("name = \"youtube\"\ndomains = [\"youtube.com\"]\nactions = []\n")
    }

    fn config(pairs: &[(&str, &str)]) -> Config {
        Config {
            regions: pairs
                .iter()
                .map(|(k, v)| (k.to_string(), Proxy::Url(v.to_string())))
                .collect(),
        }
    }

    #[test]
    fn wireguard_entries() {
        let mut c = config(&[("us", "http://h:1")]);
        c.regions.insert(
            "jp".into(),
            Proxy::WireGuard {
                wireguard: WireGuard { port: 40123, id: 5 },
            },
        );
        let raw = serde_json::to_string(&c).unwrap();
        assert_eq!(
            raw,
            r#"{"jp":{"wireguard":{"port":40123,"id":5}},"us":"http://h:1"}"#
        );
        let old: Config = serde_json::from_str(r#"{"jp":{"wireguard":{"port":40123}}}"#).unwrap();
        assert_eq!(old.regions["jp"].wireguard().unwrap().id, 0);
        assert_eq!(serde_json::from_str::<Config>(&raw).unwrap(), c);
        assert_eq!(c.get("jp").unwrap(), "socks5://127.0.0.1:40123");
        let s = pac(&[tver()], &c).unwrap();
        assert!(s.contains("SOCKS5 127.0.0.1:40123"), "{s}");
        let st = status(&[tver()], &c);
        assert_eq!(st["regions"]["jp"]["type"], "wireguard");
        assert_eq!(st["regions"]["us"]["type"], "url");
        assert_eq!(secret_name("jp"), "wireguard-jp");
    }

    #[test]
    fn endpoints() {
        let e = Endpoint::parse("socks5://127.0.0.1:25344").unwrap();
        assert_eq!(e.pac_entry(), "SOCKS5 127.0.0.1:25344");
        assert_eq!(
            Endpoint::parse("http://p.example:8080")
                .unwrap()
                .pac_entry(),
            "PROXY p.example:8080"
        );
        assert_eq!(
            Endpoint::parse("https://p.example:443")
                .unwrap()
                .pac_entry(),
            "HTTPS p.example:443"
        );
        assert_eq!(
            Endpoint::parse("http://p.example").unwrap().pac_entry(),
            "PROXY p.example:80"
        );
        for bad in [
            "socks4://h:1",
            "socks5://h",
            "socks5://u:p@h:1",
            "socks5://h:1/path",
            "not a url",
        ] {
            assert!(Endpoint::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn regions() {
        assert!(check_region("jp").is_ok());
        for bad in ["", "j", "JP", "j1", "jp-x"] {
            assert!(check_region(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn pac_routes_only_region_hosts() {
        let plugins = [tver(), youtube()];
        assert_eq!(pac(&plugins, &Config::default()), None);
        assert_eq!(pac(&plugins, &config(&[("us", "socks5://h:1")])), None);
        let s = pac(&plugins, &config(&[("jp", "socks5://127.0.0.1:25344")])).unwrap();
        assert!(s.contains(
            "if (host === \"tver.jp\" || dnsDomainIs(host, \".tver.jp\")) return \"SOCKS5 127.0.0.1:25344\";"
        ));
        assert!(s.contains("\"streaks.jp\""));
        assert!(!s.contains("youtube"));
        assert!(!s.contains("SOCKS5 127.0.0.1:25344; DIRECT"));
        assert!(s.trim_end().ends_with("return \"DIRECT\";\n}"));
        assert!(
            pac_flag(&s)
                .starts_with("--proxy-pac-url=data:application/x-ns-proxy-autoconfig;base64,")
        );
    }

    #[test]
    fn require_needs_a_reachable_proxy() {
        let yt = youtube();
        assert!(require(&yt, &Config::default()).is_ok());
        let t = tver();
        let e = require(&t, &Config::default()).unwrap_err().to_string();
        assert!(e.contains("tvctl proxy set jp"), "{e}");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(
            require(
                &t,
                &config(&[("jp", &format!("socks5://127.0.0.1:{port}"))])
            )
            .is_ok()
        );
        drop(listener);
        let e = require(
            &t,
            &config(&[("jp", &format!("socks5://127.0.0.1:{port}"))]),
        )
        .unwrap_err();
        assert!(format!("{e:#}").contains("not reachable"), "{e:#}");
    }

    #[test]
    fn save_and_load() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_from(dir.path()), Config::default());
        let c = config(&[("jp", "socks5://127.0.0.1:25344")]);
        save_in(dir.path(), &c).unwrap();
        assert_eq!(load_from(dir.path()), c);
        let raw = std::fs::read_to_string(config_path(dir.path())).unwrap();
        assert!(
            raw.contains("\"jp\": \"socks5://127.0.0.1:25344\""),
            "{raw}"
        );
    }

    #[test]
    fn status_lists_set_and_wanted_regions() {
        let plugins = [tver(), youtube()];
        let s = status(&plugins, &Config::default());
        assert_eq!(s["regions"]["jp"]["proxy"], Value::Null);
        assert_eq!(s["regions"]["jp"]["plugins"], json!(["tver"]));
        let s = status(&plugins, &config(&[("jp", "socks5://127.0.0.1:1")]));
        assert_eq!(s["regions"]["jp"]["reachable"], json!(false));
    }

    #[test]
    fn direct_domains_come_before_the_proxied_ones() {
        let tver = plugin(
            "name = \"tver\"\ndomains = [\"tver.jp\"]\nactions = []\nregion = \"jp\"\n\
             direct_domains = [\"statics.tver.jp\"]\n",
        );
        let config = config(&[("jp", "socks5://127.0.0.1:1080")]);
        let script = pac([&tver], &config).unwrap();
        let direct = script.find("statics.tver.jp").unwrap();
        assert!(script[direct..].contains("return \"DIRECT\""), "{script}");
        assert!(direct < script.find("\"tver.jp\"").unwrap(), "{script}");
    }
}
