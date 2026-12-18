//! Minimal DNS over UDP: A queries for names that SOCKS5 clients send, sent to
//! the tunnel's DNS server so lookups happen at the exit (no local leak).

use std::net::Ipv4Addr;

/// A query for `name`'s A records with id `id`.
pub fn query(id: u16, name: &str) -> Option<Vec<u8>> {
    let mut q = Vec::with_capacity(18 + name.len());
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]); // RD, 1 question
    for label in name.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0);
    q.extend_from_slice(&[0, 1, 0, 1]); // A, IN
    (q.len() <= 512).then_some(q)
}

/// The answer to a query: its id, then the A records and the smallest TTL
/// (empty for NXDOMAIN or no records).
pub fn parse(msg: &[u8]) -> Option<(u16, Vec<Ipv4Addr>, u32)> {
    let u16_at = |i: usize| Some(u16::from_be_bytes([*msg.get(i)?, *msg.get(i + 1)?]));
    let id = u16_at(0)?;
    if msg.get(2)? & 0x80 == 0 {
        return None; // not a response
    }
    let (qd, an) = (u16_at(4)?, u16_at(6)?);
    let mut i = 12;
    let skip_name = |mut i: usize| -> Option<usize> {
        loop {
            let len = *msg.get(i)? as usize;
            if len == 0 {
                return Some(i + 1);
            }
            if len & 0xC0 == 0xC0 {
                return Some(i + 2);
            }
            i += 1 + len;
        }
    };
    for _ in 0..qd {
        i = skip_name(i)? + 4;
    }
    let (mut addrs, mut ttl) = (Vec::new(), u32::MAX);
    for _ in 0..an {
        i = skip_name(i)?;
        let (kind, class) = (u16_at(i)?, u16_at(i + 2)?);
        let t = u32::from_be_bytes(msg.get(i + 4..i + 8)?.try_into().ok()?);
        let len = u16_at(i + 8)? as usize;
        let data = msg.get(i + 10..i + 10 + len)?;
        if kind == 1 && class == 1 && len == 4 {
            addrs.push(Ipv4Addr::new(data[0], data[1], data[2], data[3]));
            ttl = ttl.min(t);
        }
        i += 10 + len;
    }
    Some((id, addrs, ttl))
}

/// Test helper: the answer a DNS server gives to `query` with `addr`.
#[cfg(test)]
pub fn answer(query: &[u8], addr: Option<Ipv4Addr>) -> Vec<u8> {
    let mut r = query.to_vec();
    r[2] = 0x81;
    r[3] = if addr.is_some() { 0x80 } else { 0x83 };
    if let Some(a) = addr {
        r[7] = 1;
        r.extend_from_slice(&[0xC0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
        r.extend_from_slice(&a.octets());
    }
    r
}

/// Test helper: the name a query asks for.
#[cfg(test)]
pub fn query_name(query: &[u8]) -> String {
    let (mut i, mut labels) = (12, Vec::new());
    while query[i] != 0 {
        let len = query[i] as usize;
        labels.push(String::from_utf8_lossy(&query[i + 1..i + 1 + len]).into_owned());
        i += 1 + len;
    }
    labels.join(".")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let q = query(0x1234, "tver.jp").unwrap();
        assert_eq!(query_name(&q), "tver.jp");
        let a = Ipv4Addr::new(192, 0, 2, 7);
        assert_eq!(parse(&answer(&q, Some(a))), Some((0x1234, vec![a], 60)));
        assert_eq!(parse(&answer(&q, None)), Some((0x1234, vec![], u32::MAX)));
        assert_eq!(parse(&q), None);
        assert!(query(1, "a..b").is_none());
        assert!(query(1, &"x".repeat(64)).is_none());
    }
}
