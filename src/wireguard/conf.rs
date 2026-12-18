//! WireGuard configuration files (`wg-quick` format, as VPN providers such as
//! Proton VPN hand out). Only what a single-peer client tunnel needs is read.
//! Errors name the field, never key material.

use std::net::Ipv4Addr;

use anyhow::{Context, Result, bail};
use base64::Engine;

#[derive(Clone)]
pub struct Conf {
    pub private_key: [u8; 32],
    /// The tunnel address (the first IPv4 `Address`).
    pub address: Ipv4Addr,
    /// The DNS server inside the tunnel (the first IPv4 `DNS`).
    pub dns: Ipv4Addr,
    pub mtu: usize,
    pub peer_public_key: [u8; 32],
    pub preshared_key: Option<[u8; 32]>,
    /// `host:port`, resolved when the tunnel starts.
    pub endpoint: String,
    pub keepalive: Option<u16>,
}

impl std::fmt::Debug for Conf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Conf")
            .field("address", &self.address)
            .field("dns", &self.dns)
            .field("mtu", &self.mtu)
            .field("endpoint", &self.endpoint)
            .field("keepalive", &self.keepalive)
            .finish_non_exhaustive()
    }
}

fn key(field: &str, value: &str) -> Result<[u8; 32]> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(value.trim())
        .ok()
        .filter(|b| b.len() == 32)
        .with_context(|| format!("{field} is not a WireGuard key (32 bytes in base64)"))?;
    Ok(bytes.try_into().expect("32 bytes"))
}

/// The first IPv4 address in a comma-separated list (`10.2.0.2/32, fd00::2/128`).
fn first_ipv4(field: &str, value: &str) -> Result<Ipv4Addr> {
    value
        .split(',')
        .filter_map(|a| a.trim().split('/').next()?.parse().ok())
        .next()
        .with_context(|| format!("{field} has no IPv4 address"))
}

impl Conf {
    pub fn parse(text: &str) -> Result<Conf> {
        let mut section = String::new();
        let mut peers = 0;
        let (mut private_key, mut address, mut dns, mut mtu) = (None, None, None, 1420);
        let (mut public_key, mut psk, mut endpoint, mut keepalive) = (None, None, None, None);
        for (n, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = name.trim().to_ascii_lowercase();
                if section == "peer" {
                    peers += 1;
                }
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                bail!("line {} is not `Key = Value` or a [Section]", n + 1);
            };
            let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
            match (section.as_str(), k.as_str()) {
                ("interface", "privatekey") => private_key = Some(key("PrivateKey", v)?),
                ("interface", "address") => address = Some(first_ipv4("Address", v)?),
                ("interface", "dns") => dns = Some(first_ipv4("DNS", v)?),
                ("interface", "mtu") => {
                    mtu = v
                        .parse()
                        .ok()
                        .filter(|m| (576..=9000).contains(m))
                        .context("MTU is not a number from 576 to 9000")?
                }
                ("peer", "publickey") => public_key = Some(key("PublicKey", v)?),
                ("peer", "presharedkey") => psk = Some(key("PresharedKey", v)?),
                ("peer", "endpoint") => endpoint = Some(v.to_string()),
                ("peer", "persistentkeepalive") => {
                    keepalive = Some(
                        v.parse::<u16>()
                            .context("PersistentKeepalive is not a number")?,
                    )
                    .filter(|&s| s > 0)
                }
                _ => {}
            }
        }
        if peers != 1 {
            bail!("the config needs exactly one [Peer], found {peers}");
        }
        let endpoint = endpoint.context("[Peer] has no Endpoint")?;
        if endpoint
            .rsplit_once(':')
            .and_then(|(_, p)| p.parse::<u16>().ok())
            .is_none()
        {
            bail!("Endpoint {endpoint:?} is not host:port");
        }
        Ok(Conf {
            private_key: private_key.context("[Interface] has no PrivateKey")?,
            address: address.context("[Interface] has no Address")?,
            dns: dns.context("[Interface] has no DNS (needed to resolve hosts in the tunnel)")?,
            mtu,
            peer_public_key: public_key.context("[Peer] has no PublicKey")?,
            preshared_key: psk,
            endpoint,
            keepalive,
        })
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn sample(endpoint: &str) -> String {
        let k = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
        format!(
            "[Interface]\n# Key for test\nPrivateKey = {k}\nAddress = 10.2.0.2/32, fd00::2/128\n\
             DNS = 10.2.0.1\n\n[Peer]\n# JP#1\nPublicKey = {k}\nAllowedIPs = 0.0.0.0/0, ::/0\n\
             Endpoint = {endpoint}\nPersistentKeepalive = 25\n"
        )
    }

    #[test]
    fn parses_a_provider_config() {
        let c = Conf::parse(&sample("203.0.113.1:51820")).unwrap();
        assert_eq!(c.address, Ipv4Addr::new(10, 2, 0, 2));
        assert_eq!(c.dns, Ipv4Addr::new(10, 2, 0, 1));
        assert_eq!(c.endpoint, "203.0.113.1:51820");
        assert_eq!(
            (c.mtu, c.keepalive, c.preshared_key),
            (1420, Some(25), None)
        );
        assert_eq!(c.private_key, [7; 32]);
        assert!(
            !format!("{c:?}").contains("BwcH"),
            "Debug must not show keys"
        );
    }

    #[test]
    fn errors_name_the_field_not_the_key() {
        let s = sample("203.0.113.1:51820");
        let cases = [
            (s.replace("DNS = 10.2.0.1\n", ""), "no DNS"),
            (
                s.replace("Endpoint = 203.0.113.1:51820\n", ""),
                "no Endpoint",
            ),
            (s.replace(":51820", ""), "not host:port"),
            (
                s.replace("PrivateKey = ", "PrivateKey = x"),
                "PrivateKey is not",
            ),
            (format!("{s}[Peer]\n"), "exactly one [Peer]"),
            ("garbage".to_string(), "line 1"),
        ];
        for (text, want) in cases {
            let e = format!("{:#}", Conf::parse(&text).unwrap_err());
            assert!(e.contains(want), "{e}");
            assert!(!e.contains("BwcH"), "{e}");
        }
    }
}
