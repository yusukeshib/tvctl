//! A WireGuard client tunnel in user space that serves a local SOCKS5 proxy, so
//! a regional proxy needs no VPN app, root or system network change: only
//! connections made through the proxy leave through the VPN's server.
//!
//! One thread per tunnel runs a `mio` event loop over the UDP socket to the
//! WireGuard server, the SOCKS5 listener and its clients. `boringtun` does the
//! WireGuard protocol and `smoltcp` the TCP/IP stack inside the tunnel. Host
//! names from SOCKS5 clients are resolved by the tunnel's DNS server.

pub mod conf;
mod dns;

use std::collections::{HashMap, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use boringtun::noise::{Tunn, TunnResult};
use boringtun::x25519;
use mio::net::{TcpListener, TcpStream, UdpSocket};
use mio::{Events, Interest, Poll, Token, Waker};
use serde_json::{Value, json};
use smoltcp::iface::{Config as IfaceConfig, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium};
use smoltcp::socket::{tcp, udp};
use smoltcp::time::Instant as SInstant;
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr, IpEndpoint};

pub use conf::Conf;

const UDP: Token = Token(0);
const LISTENER: Token = Token(1);
const WAKER: Token = Token(2);
const FIRST_CONN: usize = 3;

/// TCP buffers per proxied connection, each way. Large enough for video
/// segments over a long round trip (the window scales with it).
const TCP_BUFFER: usize = 1 << 20;
/// Bytes moved between a client and the tunnel per step.
const CHUNK: usize = 64 * 1024;
/// How often WireGuard timers (handshakes, keepalives) are run.
const TIMER_TICK: Duration = Duration::from_millis(100);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const DNS_PORT: u16 = 53;
const DNS_RETRY: Duration = Duration::from_secs(2);
const DNS_TRIES: u8 = 3;
/// After this long without a handshake, status reports an error.
const HANDSHAKE_GRACE: Duration = Duration::from_secs(10);

/// A running tunnel; dropping it stops it.
pub struct Tunnel {
    stop: Arc<AtomicBool>,
    waker: Arc<Waker>,
    status: Arc<Mutex<Value>>,
    thread: Option<JoinHandle<()>>,
}

impl Tunnel {
    /// Starts a tunnel to `conf`'s server, with its SOCKS5 proxy on `listen`.
    /// Fails at once if `listen` cannot be bound or the server's address
    /// cannot be resolved; handshake problems show in `status`.
    pub fn start(conf: Conf, listen: SocketAddr) -> Result<Tunnel> {
        let server = conf
            .endpoint
            .to_socket_addrs()
            .with_context(|| format!("resolving the WireGuard server {}", conf.endpoint))?
            .min_by_key(|a| a.is_ipv6())
            .with_context(|| format!("the WireGuard server {} has no address", conf.endpoint))?;
        let listener = std::net::TcpListener::bind(listen)
            .with_context(|| format!("listening on {listen} for the WireGuard proxy"))?;
        listener.set_nonblocking(true)?;
        let local: SocketAddr = if server.is_ipv4() {
            "0.0.0.0:0".parse()?
        } else {
            "[::]:0".parse()?
        };
        let udp = std::net::UdpSocket::bind(local)?;
        udp.connect(server)?;
        udp.set_nonblocking(true)?;

        let poll = Poll::new()?;
        let waker = Arc::new(Waker::new(poll.registry(), WAKER)?);
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(json!({
            "listen": listen.to_string(),
            "server": server.to_string(),
            "handshake": false,
        })));
        let mut engine = Engine::new(
            conf,
            poll,
            UdpSocket::from_std(udp),
            TcpListener::from_std(listener),
            stop.clone(),
            status.clone(),
        )?;
        let thread = std::thread::Builder::new()
            .name("wireguard".into())
            .spawn(move || {
                if let Err(e) = engine.run() {
                    engine.set_error(format!("the tunnel stopped: {e:#}"));
                }
            })?;
        Ok(Tunnel {
            stop,
            waker,
            status,
            thread: Some(thread),
        })
    }

    /// The tunnel's state: `listen`, `server`, `handshake` (whether a
    /// WireGuard session is up), `handshake_age_secs`, byte counts, open
    /// `connections` and `error` when something is wrong.
    pub fn status(&self) -> Value {
        self.status.lock().unwrap().clone()
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.waker.wake();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The IP side of the tunnel as a smoltcp device: packets in from WireGuard
/// (`rx`) and out to it (`tx`).
struct Queues {
    rx: VecDeque<Vec<u8>>,
    tx: VecDeque<Vec<u8>>,
    mtu: usize,
}

struct Rx(Vec<u8>);
struct Tx<'a>(&'a mut VecDeque<Vec<u8>>);

impl smoltcp::phy::RxToken for Rx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

impl smoltcp::phy::TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut b = vec![0; len];
        let r = f(&mut b);
        self.0.push_back(b);
        r
    }
}

impl Device for Queues {
    type RxToken<'a> = Rx;
    type TxToken<'a> = Tx<'a>;

    fn receive(&mut self, _: SInstant) -> Option<(Rx, Tx<'_>)> {
        let p = self.rx.pop_front()?;
        Some((Rx(p), Tx(&mut self.tx)))
    }

    fn transmit(&mut self, _: SInstant) -> Option<Tx<'_>> {
        Some(Tx(&mut self.tx))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut c = DeviceCapabilities::default();
        c.medium = Medium::Ip;
        c.max_transmission_unit = self.mtu;
        c
    }
}

enum Phase {
    /// Waiting for the SOCKS5 greeting.
    Greeting,
    /// Waiting for the CONNECT request.
    Request,
    Resolving {
        name: String,
        port: u16,
    },
    Connecting,
    Relay,
}

/// One SOCKS5 client.
struct Conn {
    stream: TcpStream,
    phase: Phase,
    /// Unparsed SOCKS5 bytes from the client.
    inbuf: Vec<u8>,
    /// Client bytes not yet taken by the tunnel's TCP socket.
    up: Vec<u8>,
    up_off: usize,
    /// Bytes for the client (SOCKS5 replies, then data from the tunnel).
    down: Vec<u8>,
    down_off: usize,
    readable: bool,
    writable: bool,
    client_eof: bool,
    fin_sent: bool,
    client_shut: bool,
    /// Close once `down` is written (after a failure reply).
    close_after_flush: bool,
    handle: Option<SocketHandle>,
    since: Instant,
}

/// How a connection ended.
enum End {
    /// Both sides finished; the tunnel socket finishes its close.
    Graceful,
    /// An error or a failed request; reset the tunnel socket if any.
    Abort,
}

struct Lookup {
    id: u16,
    sent: Instant,
    tries: u8,
}

struct Engine {
    poll: Poll,
    udp: UdpSocket,
    listener: TcpListener,
    tunn: Tunn,
    iface: Interface,
    dev: Queues,
    sockets: SocketSet<'static>,
    dns_socket: SocketHandle,
    dns_server: Ipv4Addr,
    dns_cache: HashMap<String, (Vec<Ipv4Addr>, Instant)>,
    dns_pending: HashMap<String, Lookup>,
    next_dns_id: u16,
    conns: HashMap<Token, Conn>,
    next_token: usize,
    next_port: u16,
    /// Closed connections' sockets, kept until their close completes.
    lingering: Vec<(SocketHandle, Instant)>,
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<Value>>,
    started: Instant,
    last_timers: Instant,
    send_error: Option<String>,
    /// Scratch buffers for WireGuard packets.
    wg_in: Vec<u8>,
    wg_out: Vec<u8>,
}

fn smoltcp_now() -> SInstant {
    SInstant::now()
}

fn seed() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1)
}

impl Engine {
    fn new(
        conf: Conf,
        poll: Poll,
        mut udp: UdpSocket,
        mut listener: TcpListener,
        stop: Arc<AtomicBool>,
        status: Arc<Mutex<Value>>,
    ) -> Result<Engine> {
        poll.registry()
            .register(&mut udp, UDP, Interest::READABLE)?;
        poll.registry()
            .register(&mut listener, LISTENER, Interest::READABLE)?;
        let tunn = Tunn::new(
            x25519::StaticSecret::from(conf.private_key),
            x25519::PublicKey::from(conf.peer_public_key),
            conf.preshared_key,
            conf.keepalive,
            (seed() & 0xFF_FFFF) as u32,
            None,
        );
        let mut dev = Queues {
            rx: VecDeque::new(),
            tx: VecDeque::new(),
            mtu: conf.mtu,
        };
        let mut config = IfaceConfig::new(HardwareAddress::Ip);
        config.random_seed = seed();
        let mut iface = Interface::new(config, &mut dev, smoltcp_now());
        iface.update_ip_addrs(|a| {
            a.push(IpCidr::new(IpAddress::Ipv4(conf.address), 32))
                .expect("one address fits");
        });
        iface
            .routes_mut()
            .add_default_ipv4_route(conf.dns)
            .expect("one route fits");
        let mut sockets = SocketSet::new(Vec::new());
        let mut dns = udp::Socket::new(
            udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 32], vec![0; 32 * 1024]),
            udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 32], vec![0; 16 * 1024]),
        );
        dns.bind(40000 + (seed() % 9000) as u16)
            .map_err(|e| anyhow::anyhow!("binding the DNS socket: {e}"))?;
        let dns_socket = sockets.add(dns);
        let now = Instant::now();
        Ok(Engine {
            poll,
            udp,
            listener,
            tunn,
            iface,
            dev,
            sockets,
            dns_socket,
            dns_server: conf.dns,
            dns_cache: HashMap::new(),
            dns_pending: HashMap::new(),
            next_dns_id: seed() as u16,
            conns: HashMap::new(),
            next_token: FIRST_CONN,
            next_port: 49152 + (seed() % 16000) as u16,
            lingering: Vec::new(),
            stop,
            status,
            started: now,
            last_timers: now - TIMER_TICK,
            send_error: None,
            wg_in: vec![0; 65536],
            wg_out: vec![0; 65536 + 32],
        })
    }

    fn run(&mut self) -> Result<()> {
        let mut events = Events::with_capacity(256);
        // Start the handshake now so status shows problems early.
        if let TunnResult::WriteToNetwork(p) = self
            .tunn
            .format_handshake_initiation(&mut self.wg_out, false)
        {
            let p = p.to_vec();
            self.send_udp(&p);
        }
        while !self.stop.load(Ordering::SeqCst) {
            let now = smoltcp_now();
            let delay = self
                .iface
                .poll_delay(now, &self.sockets)
                .map(|d| Duration::from_micros(d.total_micros()))
                .unwrap_or(TIMER_TICK)
                .min(TIMER_TICK.saturating_sub(self.last_timers.elapsed()));
            match self.poll.poll(&mut events, Some(delay)) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            }
            for ev in events.iter() {
                match ev.token() {
                    UDP => self.receive_udp(),
                    LISTENER => self.accept(),
                    WAKER => {}
                    t => {
                        if let Some(c) = self.conns.get_mut(&t) {
                            if ev.is_readable() || ev.is_read_closed() || ev.is_error() {
                                c.readable = true;
                            }
                            if ev.is_writable() || ev.is_write_closed() || ev.is_error() {
                                c.writable = true;
                            }
                        }
                    }
                }
            }
            if self.last_timers.elapsed() >= TIMER_TICK {
                self.last_timers = Instant::now();
                self.run_timers();
            }
            self.pump();
            self.update_status();
        }
        Ok(())
    }

    fn send_udp(&mut self, packet: &[u8]) {
        match self.udp.send(packet) {
            Ok(_) => self.send_error = None,
            // A full send buffer drops the packet; TCP in the tunnel resends.
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            Err(e) => self.send_error = Some(format!("sending to the WireGuard server: {e}")),
        }
    }

    fn receive_udp(&mut self) {
        loop {
            let n = match self.udp.recv(&mut self.wg_in) {
                Ok(n) => n,
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                // e.g. ICMP port unreachable from the server; the handshake retries.
                Err(_) => return,
            };
            let datagram = self.wg_in[..n].to_vec();
            let mut first = true;
            loop {
                let input: &[u8] = if first { &datagram } else { &[] };
                first = false;
                match self.tunn.decapsulate(None, input, &mut self.wg_out) {
                    TunnResult::WriteToNetwork(p) => {
                        let p = p.to_vec();
                        self.send_udp(&p);
                        // Queued packets after a handshake: repeat until Done.
                        continue;
                    }
                    TunnResult::WriteToTunnelV4(p, _) => self.dev.rx.push_back(p.to_vec()),
                    TunnResult::WriteToTunnelV6(..) | TunnResult::Done | TunnResult::Err(_) => {}
                }
                break;
            }
        }
    }

    fn run_timers(&mut self) {
        if let TunnResult::WriteToNetwork(p) = self.tunn.update_timers(&mut self.wg_out) {
            let p = p.to_vec();
            self.send_udp(&p);
        }
    }

    fn flush_tunnel(&mut self) {
        while let Some(packet) = self.dev.tx.pop_front() {
            if let TunnResult::WriteToNetwork(p) = self.tunn.encapsulate(&packet, &mut self.wg_out)
            {
                let p = p.to_vec();
                self.send_udp(&p);
            }
        }
    }

    fn accept(&mut self) {
        loop {
            match self.listener.accept() {
                Ok((mut stream, _)) => {
                    let token = Token(self.next_token);
                    self.next_token += 1;
                    let _ = stream.set_nodelay(true);
                    if self
                        .poll
                        .registry()
                        .register(&mut stream, token, Interest::READABLE | Interest::WRITABLE)
                        .is_err()
                    {
                        continue;
                    }
                    self.conns.insert(
                        token,
                        Conn {
                            stream,
                            phase: Phase::Greeting,
                            inbuf: Vec::new(),
                            up: Vec::new(),
                            up_off: 0,
                            down: Vec::new(),
                            down_off: 0,
                            readable: false,
                            writable: false,
                            client_eof: false,
                            fin_sent: false,
                            client_shut: false,
                            close_after_flush: false,
                            handle: None,
                            since: Instant::now(),
                        },
                    );
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return,
            }
        }
    }

    /// Moves data between the clients, smoltcp and WireGuard until nothing
    /// changes (bounded, so timers and new events still run).
    fn pump(&mut self) {
        for _ in 0..64 {
            self.iface
                .poll(smoltcp_now(), &mut self.dev, &mut self.sockets);
            self.flush_tunnel();
            let mut progress = self.service_dns();
            let tokens: Vec<Token> = self.conns.keys().copied().collect();
            for t in tokens {
                let mut c = self.conns.remove(&t).expect("listed");
                match self.service(&mut c) {
                    Ok(p) => {
                        progress |= p;
                        self.conns.insert(t, c);
                    }
                    Err(end) => {
                        progress = true;
                        self.finish(c, end);
                    }
                }
            }
            self.reap_lingering();
            if !progress && self.dev.rx.is_empty() {
                break;
            }
        }
        self.iface
            .poll(smoltcp_now(), &mut self.dev, &mut self.sockets);
        self.flush_tunnel();
    }

    fn finish(&mut self, mut c: Conn, end: End) {
        let _ = self.poll.registry().deregister(&mut c.stream);
        if let Some(h) = c.handle {
            if let End::Abort = end {
                self.sockets.get_mut::<tcp::Socket>(h).abort();
            }
            self.lingering.push((h, Instant::now()));
        }
    }

    fn reap_lingering(&mut self) {
        let sockets = &mut self.sockets;
        self.lingering.retain(|&(h, since)| {
            let s = sockets.get_mut::<tcp::Socket>(h);
            let done = matches!(s.state(), tcp::State::Closed | tcp::State::TimeWait);
            if done || since.elapsed() > Duration::from_secs(60) {
                if !done {
                    s.abort();
                }
                sockets.remove(h);
                false
            } else {
                true
            }
        });
    }

    /// Sends DNS queries that are due and reads answers into the cache.
    fn service_dns(&mut self) -> bool {
        let mut progress = false;
        let mut buf = [0u8; 1500];
        let socket = self.sockets.get_mut::<udp::Socket>(self.dns_socket);
        while let Ok((n, _)) = socket.recv_slice(&mut buf) {
            let Some((id, addrs, ttl)) = dns::parse(&buf[..n]) else {
                continue;
            };
            let Some(name) = self
                .dns_pending
                .iter()
                .find(|(_, l)| l.id == id)
                .map(|(n, _)| n.clone())
            else {
                continue;
            };
            self.dns_pending.remove(&name);
            let ttl = if addrs.is_empty() {
                10
            } else {
                ttl.clamp(5, 300)
            };
            self.dns_cache.insert(
                name,
                (addrs, Instant::now() + Duration::from_secs(ttl as u64)),
            );
            progress = true;
        }
        let server = IpEndpoint::new(IpAddress::Ipv4(self.dns_server), DNS_PORT);
        let mut failed = Vec::new();
        for (name, l) in self.dns_pending.iter_mut() {
            if l.tries > 0 && l.sent.elapsed() < DNS_RETRY {
                continue;
            }
            if l.tries >= DNS_TRIES {
                failed.push(name.clone());
                continue;
            }
            if let Some(q) = dns::query(l.id, name)
                && socket.send_slice(&q, server).is_ok()
            {
                l.tries += 1;
                l.sent = Instant::now();
            }
        }
        for name in failed {
            self.dns_pending.remove(&name);
            self.dns_cache
                .insert(name, (Vec::new(), Instant::now() + Duration::from_secs(10)));
            progress = true;
        }
        progress
    }

    /// The address for `name`: Some(None) when it does not resolve, None
    /// while the lookup runs.
    fn resolve(&mut self, name: &str) -> Option<Option<Ipv4Addr>> {
        if let Ok(ip) = name.parse::<Ipv4Addr>() {
            return Some(Some(ip));
        }
        let key = name.trim_end_matches('.').to_ascii_lowercase();
        if let Some((addrs, until)) = self.dns_cache.get(&key) {
            if *until > Instant::now() {
                return Some(addrs.first().copied());
            }
            self.dns_cache.remove(&key);
        }
        if dns::query(0, &key).is_none() {
            return Some(None);
        }
        if !self.dns_pending.contains_key(&key) {
            self.next_dns_id = self.next_dns_id.wrapping_add(1);
            self.dns_pending.insert(
                key,
                Lookup {
                    id: self.next_dns_id,
                    sent: Instant::now(),
                    tries: 0,
                },
            );
        }
        None
    }

    fn connect(&mut self, ip: Ipv4Addr, port: u16) -> Option<SocketHandle> {
        let mut s = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0; TCP_BUFFER]),
            tcp::SocketBuffer::new(vec![0; TCP_BUFFER]),
        );
        s.set_nagle_enabled(false);
        s.set_keep_alive(Some(smoltcp::time::Duration::from_secs(30)));
        s.set_timeout(Some(smoltcp::time::Duration::from_secs(120)));
        self.next_port = self.next_port.checked_add(1).unwrap_or(49152);
        s.connect(
            self.iface.context(),
            (IpAddress::Ipv4(ip), port),
            self.next_port,
        )
        .ok()?;
        Some(self.sockets.add(s))
    }

    /// One step of a client: SOCKS5 negotiation, then relaying. Ok(progress),
    /// or Err when the connection is over.
    fn service(&mut self, c: &mut Conn) -> Result<bool, End> {
        let mut progress = self.write_client(c)?;
        if c.close_after_flush {
            return if c.down_off >= c.down.len() {
                Err(End::Abort)
            } else {
                Ok(progress)
            };
        }
        match &c.phase {
            Phase::Greeting | Phase::Request => {
                progress |= read_handshake(c)?;
                progress |= parse_socks(c);
            }
            Phase::Resolving { name, port } => {
                let (name, port) = (name.clone(), *port);
                match self.resolve(&name) {
                    None => {}
                    Some(None) => {
                        reply(c, 0x04); // host unreachable
                        progress = true;
                    }
                    Some(Some(ip)) => {
                        progress = true;
                        match self.connect(ip, port) {
                            Some(h) => {
                                c.handle = Some(h);
                                c.phase = Phase::Connecting;
                                c.since = Instant::now();
                            }
                            None => reply(c, 0x01),
                        }
                    }
                }
            }
            Phase::Connecting => {
                let h = c.handle.expect("connecting has a socket");
                let state = self.sockets.get_mut::<tcp::Socket>(h).state();
                match state {
                    tcp::State::Established => {
                        reply(c, 0x00);
                        c.phase = Phase::Relay;
                        progress = true;
                    }
                    tcp::State::Closed => {
                        reply(c, 0x05); // refused
                        progress = true;
                    }
                    _ if c.since.elapsed() > CONNECT_TIMEOUT => {
                        reply(c, 0x04);
                        progress = true;
                    }
                    _ => {}
                }
            }
            Phase::Relay => progress |= self.relay(c)?,
        }
        progress |= self.write_client(c)?;
        Ok(progress)
    }

    /// Writes pending bytes to the client, refilling from the tunnel socket
    /// while relaying.
    fn write_client(&mut self, c: &mut Conn) -> Result<bool, End> {
        let mut progress = false;
        loop {
            if c.down_off < c.down.len() {
                if !c.writable {
                    break;
                }
                match c.stream.write(&c.down[c.down_off..]) {
                    Ok(0) => return Err(End::Abort),
                    Ok(n) => {
                        c.down_off += n;
                        progress = true;
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        c.writable = false;
                        break;
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(_) => return Err(End::Abort),
                }
                continue;
            }
            c.down.clear();
            c.down_off = 0;
            let (Phase::Relay, Some(h)) = (&c.phase, c.handle) else {
                break;
            };
            let s = self.sockets.get_mut::<tcp::Socket>(h);
            if !s.can_recv() {
                break;
            }
            c.down.resize(CHUNK, 0);
            let n = s.recv_slice(&mut c.down).unwrap_or(0);
            c.down.truncate(n);
            if n == 0 {
                break;
            }
            progress = true;
        }
        Ok(progress)
    }

    fn relay(&mut self, c: &mut Conn) -> Result<bool, End> {
        let h = c.handle.expect("relaying has a socket");
        let s = self.sockets.get_mut::<tcp::Socket>(h);
        let mut progress = false;
        loop {
            if c.up_off < c.up.len() {
                match s.send_slice(&c.up[c.up_off..]) {
                    Ok(0) => break,
                    Ok(n) => {
                        c.up_off += n;
                        progress = true;
                        continue;
                    }
                    Err(_) => return Err(End::Abort),
                }
            }
            c.up.clear();
            c.up_off = 0;
            if !c.readable || c.client_eof || !s.can_send() {
                break;
            }
            let room = (s.send_capacity() - s.send_queue()).min(CHUNK);
            c.up.resize(room, 0);
            match c.stream.read(&mut c.up) {
                Ok(0) => {
                    c.up.clear();
                    c.client_eof = true;
                    progress = true;
                }
                Ok(n) => {
                    c.up.truncate(n);
                    progress = true;
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    c.up.clear();
                    c.readable = false;
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => c.up.clear(),
                Err(_) => return Err(End::Abort),
            }
        }
        if c.client_eof && c.up_off >= c.up.len() && !c.fin_sent {
            s.close();
            c.fin_sent = true;
            progress = true;
        }
        let drained = c.down_off >= c.down.len();
        if s.state() == tcp::State::Closed && drained && !s.can_recv() {
            // Reset by the server, or both sides done.
            return Err(if c.fin_sent && c.client_shut {
                End::Graceful
            } else {
                End::Abort
            });
        }
        if !s.may_recv() && !s.can_recv() && drained && !c.client_shut {
            let _ = c.stream.shutdown(Shutdown::Write);
            c.client_shut = true;
            progress = true;
        }
        if c.fin_sent && c.client_shut {
            return Err(End::Graceful);
        }
        Ok(progress)
    }

    fn update_status(&mut self) {
        let (since, tx, rx, _, _) = self.tunn.stats();
        let up = since.is_some_and(|d| d < Duration::from_secs(180));
        let error = self.send_error.clone().or_else(|| {
            (!up && self.started.elapsed() > HANDSHAKE_GRACE).then(|| {
                "no WireGuard handshake with the server (is the config current, and the \
                 server up?)"
                    .to_string()
            })
        });
        let mut s = self.status.lock().unwrap();
        s["handshake"] = json!(up);
        s["handshake_age_secs"] = json!(since.map(|d| d.as_secs()));
        s["tx_bytes"] = json!(tx);
        s["rx_bytes"] = json!(rx);
        s["connections"] = json!(self.conns.len());
        s["error"] = json!(error);
    }

    fn set_error(&self, error: String) {
        let mut s = self.status.lock().unwrap();
        s["error"] = json!(error);
        s["handshake"] = json!(false);
    }
}

/// Reads SOCKS5 negotiation bytes from the client.
fn read_handshake(c: &mut Conn) -> Result<bool, End> {
    let mut progress = false;
    let mut buf = [0u8; 512];
    while c.readable && c.inbuf.len() < 1024 {
        match c.stream.read(&mut buf) {
            Ok(0) => return Err(End::Abort),
            Ok(n) => {
                c.inbuf.extend_from_slice(&buf[..n]);
                progress = true;
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => c.readable = false,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return Err(End::Abort),
        }
    }
    Ok(progress)
}

fn reply(c: &mut Conn, code: u8) {
    c.down.extend_from_slice(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0]);
    if code != 0 {
        c.close_after_flush = true;
    }
}

/// What a SOCKS5 message at the start of a buffer is.
#[derive(Debug, PartialEq)]
enum Socks {
    Incomplete,
    Invalid,
    /// A greeting of this length; whether it offers "no authentication".
    Greeting(usize, bool),
    /// A CONNECT request of this length to a host and port.
    Connect(usize, String, u16),
    /// A request that is not supported, with the reply code.
    Unsupported(usize, u8),
}

fn parse_greeting(b: &[u8]) -> Socks {
    match b {
        [] | [_] => Socks::Incomplete,
        [5, n, rest @ ..] if rest.len() >= *n as usize => {
            Socks::Greeting(2 + *n as usize, rest[..*n as usize].contains(&0))
        }
        [5, ..] => Socks::Incomplete,
        _ => Socks::Invalid,
    }
}

fn parse_request(b: &[u8]) -> Socks {
    if b.len() < 5 {
        return Socks::Incomplete;
    }
    if b[0] != 5 {
        return Socks::Invalid;
    }
    let (addr_len, host_at) = match b[3] {
        1 => (4, 4),
        3 => (b[4] as usize, 5),
        4 => (16, 4),
        _ => return Socks::Invalid,
    };
    let len = host_at + addr_len + 2;
    if b.len() < len {
        return Socks::Incomplete;
    }
    if b[1] != 1 {
        return Socks::Unsupported(len, 0x07); // command not supported
    }
    let port = u16::from_be_bytes([b[len - 2], b[len - 1]]);
    let host = match b[3] {
        1 => Ipv4Addr::new(b[4], b[5], b[6], b[7]).to_string(),
        3 => match std::str::from_utf8(&b[5..5 + addr_len]) {
            Ok(h) if !h.is_empty() => h.to_string(),
            _ => return Socks::Invalid,
        },
        _ => return Socks::Unsupported(len, 0x08), // IPv6: address type not supported
    };
    Socks::Connect(len, host, port)
}

/// Advances the SOCKS5 negotiation with the bytes read so far.
fn parse_socks(c: &mut Conn) -> bool {
    let mut progress = false;
    loop {
        let parsed = match c.phase {
            Phase::Greeting => parse_greeting(&c.inbuf),
            Phase::Request => parse_request(&c.inbuf),
            _ => return progress,
        };
        match parsed {
            Socks::Incomplete => return progress,
            Socks::Invalid => {
                c.close_after_flush = true;
                return true;
            }
            Socks::Greeting(len, ok) => {
                c.inbuf.drain(..len);
                if ok {
                    c.down.extend_from_slice(&[5, 0]);
                    c.phase = Phase::Request;
                } else {
                    c.down.extend_from_slice(&[5, 0xFF]);
                    c.close_after_flush = true;
                    return true;
                }
            }
            Socks::Unsupported(_, code) => {
                reply(c, code);
                return true;
            }
            Socks::Connect(len, name, port) => {
                c.inbuf.drain(..len);
                // Data sent before the reply goes to the server.
                c.up = std::mem::take(&mut c.inbuf);
                c.up_off = 0;
                c.phase = Phase::Resolving { name, port };
                return true;
            }
        }
        progress = true;
    }
}

#[cfg(test)]
mod tests;
