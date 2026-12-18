//! Unit tests for SOCKS5 parsing, and a tunnel test against a second
//! WireGuard peer in the same process: it runs its own smoltcp stack with a
//! DNS responder, a TCP echo server, a bulk sender and a closed port.

use super::*;
use std::net::{TcpStream as StdStream, UdpSocket as StdUdp};

#[test]
fn socks_messages() {
    assert_eq!(parse_greeting(&[5]), Socks::Incomplete);
    assert_eq!(parse_greeting(&[5, 2, 0]), Socks::Incomplete);
    assert_eq!(parse_greeting(&[5, 2, 2, 0]), Socks::Greeting(4, true));
    assert_eq!(parse_greeting(&[5, 1, 2]), Socks::Greeting(3, false));
    assert_eq!(parse_greeting(&[4, 1, 0]), Socks::Invalid);
    let mut r = vec![5, 1, 0, 3, 7];
    r.extend_from_slice(b"tver.jp");
    assert_eq!(parse_request(&r), Socks::Incomplete);
    r.extend_from_slice(&443u16.to_be_bytes());
    assert_eq!(parse_request(&r), Socks::Connect(14, "tver.jp".into(), 443));
    assert_eq!(
        parse_request(&[5, 1, 0, 1, 10, 0, 0, 1, 0, 80]),
        Socks::Connect(10, "10.0.0.1".into(), 80)
    );
    let mut v6 = vec![5, 1, 0, 4];
    v6.extend_from_slice(&[0; 18]);
    assert_eq!(parse_request(&v6), Socks::Unsupported(22, 0x08));
    assert_eq!(
        parse_request(&[5, 2, 0, 1, 10, 0, 0, 1, 0, 80]),
        Socks::Unsupported(10, 0x07)
    );
}

const SERVER_IP: Ipv4Addr = Ipv4Addr::new(10, 2, 0, 1);
const BULK: usize = 8 << 20;

/// The far end of the tunnel, as a VPN server would be.
fn run_peer(
    udp: StdUdp,
    client_public: x25519::PublicKey,
    secret: [u8; 32],
    stop: Arc<AtomicBool>,
) {
    udp.set_read_timeout(Some(Duration::from_millis(2)))
        .unwrap();
    let mut tunn = Tunn::new(
        x25519::StaticSecret::from(secret),
        client_public,
        None,
        None,
        7,
        None,
    );
    let mut dev = Queues {
        rx: VecDeque::new(),
        tx: VecDeque::new(),
        mtu: 1420,
    };
    let mut iface = Interface::new(
        IfaceConfig::new(HardwareAddress::Ip),
        &mut dev,
        smoltcp_now(),
    );
    iface.update_ip_addrs(|a| {
        a.push(IpCidr::new(IpAddress::Ipv4(SERVER_IP), 24)).unwrap();
    });
    let mut sockets = SocketSet::new(Vec::new());
    let mut dns = udp::Socket::new(
        udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 8], vec![0; 4096]),
        udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 8], vec![0; 4096]),
    );
    dns.bind(53).unwrap();
    let dns = sockets.add(dns);
    let new_listener = |sockets: &mut SocketSet<'static>, port: u16| {
        let mut s = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0; 256 * 1024]),
            tcp::SocketBuffer::new(vec![0; 256 * 1024]),
        );
        s.listen(port).unwrap();
        sockets.add(s)
    };
    // (handle, port, bytes sent by the bulk server)
    let mut tcp_sockets: Vec<(SocketHandle, u16, usize)> = vec![
        (new_listener(&mut sockets, 7), 7, 0),
        (new_listener(&mut sockets, 9), 9, 0),
    ];
    let mut peer: Option<SocketAddr> = None;
    let (mut inb, mut out) = (vec![0u8; 65536], vec![0u8; 65536 + 32]);
    let mut last_timer = Instant::now();
    let pattern: Vec<u8> = (0..BULK).map(|i| (i % 251) as u8).collect();
    while !stop.load(Ordering::SeqCst) {
        if let Ok((n, from)) = udp.recv_from(&mut inb) {
            peer = Some(from);
            let datagram = inb[..n].to_vec();
            let mut first = true;
            loop {
                let input: &[u8] = if first { &datagram } else { &[] };
                first = false;
                match tunn.decapsulate(Some(from.ip()), input, &mut out) {
                    TunnResult::WriteToNetwork(p) => {
                        udp.send_to(p, from).unwrap();
                        continue;
                    }
                    TunnResult::WriteToTunnelV4(p, _) => dev.rx.push_back(p.to_vec()),
                    _ => {}
                }
                break;
            }
        }
        if last_timer.elapsed() > TIMER_TICK {
            last_timer = Instant::now();
            if let (TunnResult::WriteToNetwork(p), Some(to)) = (tunn.update_timers(&mut out), peer)
            {
                udp.send_to(p, to).unwrap();
            }
        }
        for _ in 0..16 {
            iface.poll(smoltcp_now(), &mut dev, &mut sockets);
            let s = sockets.get_mut::<udp::Socket>(dns);
            let mut q = [0u8; 512];
            while let Ok((n, meta)) = s.recv_slice(&mut q) {
                let name = dns::query_name(&q[..n]);
                let addr = (name == "echo.test").then_some(SERVER_IP);
                s.send_slice(&dns::answer(&q[..n], addr), meta.endpoint)
                    .unwrap();
            }
            let mut add = Vec::new();
            // Port 1 has no listener: connections there are reset.
            for (h, port, sent) in tcp_sockets.iter_mut() {
                let s = sockets.get_mut::<tcp::Socket>(*h);
                if *port == 7 {
                    let mut buf = [0u8; 4096];
                    while s.can_recv() && s.send_capacity() - s.send_queue() >= buf.len() {
                        let n = s.recv_slice(&mut buf).unwrap();
                        if n == 0 {
                            break;
                        }
                        s.send_slice(&buf[..n]).unwrap();
                    }
                    if !s.may_recv() && s.state() == tcp::State::CloseWait {
                        s.close();
                    }
                } else if s.may_send() {
                    if *sent < BULK {
                        *sent += s.send_slice(&pattern[*sent..]).unwrap();
                    }
                    if *sent >= BULK {
                        s.close();
                    }
                }
            }
            // Accepting turns a listener into the connection: keep one
            // socket listening per port.
            for port in [7u16, 9] {
                let listening = tcp_sockets.iter().any(|(h, p, _)| {
                    *p == port && sockets.get::<tcp::Socket>(*h).state() == tcp::State::Listen
                });
                if !listening {
                    add.push(port);
                }
            }
            for port in add {
                tcp_sockets.push((new_listener(&mut sockets, port), port, 0));
            }
            if dev.tx.is_empty() {
                break;
            }
            while let Some(p) = dev.tx.pop_front() {
                if let (TunnResult::WriteToNetwork(w), Some(to)) =
                    (tunn.encapsulate(&p, &mut out), peer)
                {
                    udp.send_to(w, to).unwrap();
                }
            }
        }
    }
}

struct Peer {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.thread.take().unwrap().join().unwrap();
    }
}

fn setup() -> (Peer, Tunnel, SocketAddr) {
    let client_secret = [1u8; 32];
    let server_secret = [2u8; 32];
    let client_public = x25519::PublicKey::from(&x25519::StaticSecret::from(client_secret));
    let server_public = x25519::PublicKey::from(&x25519::StaticSecret::from(server_secret));
    let udp = StdUdp::bind("127.0.0.1:0").unwrap();
    let endpoint = udp.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    let thread = std::thread::spawn(move || run_peer(udp, client_public, server_secret, s));
    let conf = Conf {
        private_key: client_secret,
        address: Ipv4Addr::new(10, 2, 0, 2),
        dns: SERVER_IP,
        mtu: 1420,
        peer_public_key: *server_public.as_bytes(),
        preshared_key: None,
        endpoint: endpoint.to_string(),
        keepalive: Some(25),
    };
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let listen: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let tunnel = Tunnel::start(conf, listen).unwrap();
    (
        Peer {
            stop,
            thread: Some(thread),
        },
        tunnel,
        listen,
    )
}

/// Opens a SOCKS5 connection to `host:port`; returns the stream and the reply code.
fn socks(proxy: SocketAddr, host: &str, port: u16) -> (StdStream, u8) {
    let mut s = StdStream::connect(proxy).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    s.write_all(&[5, 1, 0]).unwrap();
    let mut g = [0u8; 2];
    s.read_exact(&mut g).unwrap();
    assert_eq!(g, [5, 0]);
    let mut req = vec![5, 1, 0];
    match host.parse::<Ipv4Addr>() {
        Ok(ip) => {
            req.push(1);
            req.extend_from_slice(&ip.octets());
        }
        Err(_) => {
            req.extend_from_slice(&[3, host.len() as u8]);
            req.extend_from_slice(host.as_bytes());
        }
    }
    req.extend_from_slice(&port.to_be_bytes());
    s.write_all(&req).unwrap();
    let mut r = [0u8; 10];
    s.read_exact(&mut r).unwrap();
    (s, r[1])
}

#[test]
fn tunnel_proxies_tcp_through_wireguard() {
    let (_peer, tunnel, proxy) = setup();

    // By name (DNS in the tunnel), echoed both ways.
    let (mut s, code) = socks(proxy, "echo.test", 7);
    assert_eq!(code, 0, "{}", tunnel.status());
    let msg: Vec<u8> = (0..300_000).map(|i| (i % 253) as u8).collect();
    let mut w = s.try_clone().unwrap();
    let m = msg.clone();
    let writer = std::thread::spawn(move || w.write_all(&m).unwrap());
    let mut got = vec![0u8; msg.len()];
    s.read_exact(&mut got).unwrap();
    writer.join().unwrap();
    assert!(got == msg, "echo mismatch");
    drop(s);

    // By IPv4, a bulk download that the server closes.
    let started = Instant::now();
    let (mut s, code) = socks(proxy, &SERVER_IP.to_string(), 9);
    assert_eq!(code, 0);
    let mut all = Vec::new();
    s.read_to_end(&mut all).unwrap();
    assert_eq!(all.len(), BULK);
    assert!(all.iter().enumerate().all(|(i, &b)| b == (i % 251) as u8));
    eprintln!(
        "bulk: {:.1} MB/s",
        BULK as f64 / started.elapsed().as_secs_f64() / 1e6
    );

    // Unknown names and closed ports fail with SOCKS5 errors.
    assert_eq!(socks(proxy, "nx.test", 7).1, 0x04);
    assert_eq!(socks(proxy, &SERVER_IP.to_string(), 1).1, 0x05);

    let st = tunnel.status();
    assert_eq!(st["handshake"], true, "{st}");
    assert_eq!(st["error"], Value::Null, "{st}");
    assert!(st["rx_bytes"].as_u64().unwrap() >= BULK as u64, "{st}");
}

#[test]
fn status_reports_a_server_that_does_not_answer() {
    let silent = StdUdp::bind("127.0.0.1:0").unwrap();
    let conf = Conf::parse(&conf::tests::sample(
        &silent.local_addr().unwrap().to_string(),
    ))
    .unwrap();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let e = Tunnel::start(conf.clone(), taken.local_addr().unwrap())
        .err()
        .expect("a taken port fails");
    assert!(format!("{e:#}").contains("listening on"), "{e:#}");
    let tunnel = Tunnel::start(conf, "127.0.0.1:0".parse().unwrap()).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let st = tunnel.status();
    assert_eq!(st["handshake"], false, "{st}");
    assert_eq!(
        st["error"],
        Value::Null,
        "no error within the grace period: {st}"
    );
}
