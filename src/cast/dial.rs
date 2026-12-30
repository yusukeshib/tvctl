//! DIAL: how YouTube apps find this receiver on the local network (SSDP) and
//! ask it to start the YouTube "app" with a pairing code (HTTP).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

const SSDP_ADDR: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const SSDP_PORT: u16 = 1900;
const DIAL_SERVICE: &str = "urn:dial-multiscreen-org:service:dial:1";
const DIAL_DEVICE: &str = "urn:dial-multiscreen-org:device:dial:1";
const SERVER: &str = "macOS UPnP/1.1 tvctl";
/// Announcements are repeated this often (they are valid for 30 minutes).
const NOTIFY_EVERY: Duration = Duration::from_secs(600);
/// How often the interface addresses are compared with the ones the SSDP
/// socket joined the multicast group on.
const CHECK_INTERFACES_EVERY: Duration = Duration::from_secs(5);
/// How long a check waits for its own multicast search.
const PROBE_WAIT: Duration = Duration::from_secs(2);
/// How often the running receiver checks that its own multicast search still
/// arrives. A long-running process can stop receiving multicast on macOS:
/// unicast still arrives, new sockets in the same process receive nothing
/// either, while a new process on the same network receives the same searches
/// (seen after half an hour, and after a day). So SSDP runs in a process of its
/// own (`tvctl __ssdp`), which the server replaces when it stops receiving.
const PROBE_EVERY: Duration = Duration::from_secs(30);
/// Header that marks a check's own search.
const PROBE_HEADER: &str = "X-TVCTL-PROBE";
/// How often an SSDP process that receives no multicast checks again. It keeps
/// listening and answering meanwhile.
const PROBE_BLOCKED_EVERY: Duration = Duration::from_secs(5);
/// How long an SSDP process may receive no multicast before the server
/// replaces it with a new one.
const REPLACE_BLOCKED_AFTER: Duration = Duration::from_secs(30);
/// How long the server waits before starting another SSDP process after one
/// ended by itself or could not start.
const SSDP_RETRY: Duration = Duration::from_secs(30);

/// Why phones cannot find the receiver when macOS drops its multicast from the
/// start.
pub const LOCAL_NETWORK_BLOCKED: &str = "macOS is blocking tvctl from the local network, so phones cannot find this Mac. In System Settings > Privacy & Security > Local Network, allow the app tvctl was started from (for example Terminal), then start the server again (tvctl server down; tvctl server up)";

/// Why phones cannot find the receiver when multicast stopped arriving while it
/// ran and a new SSDP process does not receive it either.
pub const MULTICAST_LOST: &str = "phones cannot find this Mac: SSDP multicast stopped arriving, also in a new process; tvctl keeps retrying (meanwhile `tvctl cast code` links a device by code)";

/// What the SSDP process reports to the server, one line each on its stdout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SsdpState {
    /// Its own multicast search arrived; it answers searches.
    Ready,
    /// Its own multicast search did not arrive at start. It still answers
    /// searches that do arrive, and reports `Ready` once its own arrives.
    Blocked,
    /// Multicast stopped arriving, also on a new socket, or did not start to
    /// arrive in time; it exits, to be replaced.
    Lost,
}

impl SsdpState {
    fn as_str(self) -> &'static str {
        match self {
            SsdpState::Ready => "ready",
            SsdpState::Blocked => "blocked",
            SsdpState::Lost => "lost",
        }
    }

    fn parse(line: &str) -> Option<SsdpState> {
        [SsdpState::Ready, SsdpState::Blocked, SsdpState::Lost]
            .into_iter()
            .find(|s| s.as_str() == line.trim())
    }
}

/// Handles `POST /apps/YouTube` with the request body.
pub type LaunchFn = Box<dyn Fn(&str) -> Result<()> + Send + Sync>;

/// Handles `DELETE /apps/YouTube/<instance>`: the sender stops the app.
pub type StopFn = Box<dyn Fn() + Send + Sync>;

/// What the DIAL server tells and does.
pub struct Device {
    pub uuid: String,
    pub name: String,
    /// Value of `<link rel="run" href>`, constant per receiver.
    pub pid: String,
    /// Called with the body of `POST /apps/YouTube` (form: pairingCode, theme, ...).
    pub launch: LaunchFn,
    /// Called on `DELETE` of the running app (Chrome's "Stop casting").
    pub stop: StopFn,
}

/// The running DIAL receiver: HTTP server, and the SSDP responder in its own
/// process (replaced when it stops receiving multicast).
pub struct Dial {
    stop: Arc<AtomicBool>,
    port: u16,
    /// Why phones cannot find the receiver right now, if they cannot.
    discovery_error: Arc<Mutex<Option<String>>>,
    /// The SSDP process running now.
    ssdp: Arc<Mutex<Option<Child>>>,
}

impl Dial {
    pub fn start(device: Arc<Device>) -> Result<Dial> {
        let listener = TcpListener::bind("0.0.0.0:0").context("starting the DIAL HTTP server")?;
        let port = listener.local_addr()?.port();
        // Constant for this run, also across SSDP processes, so senders keep
        // the description they fetched.
        let boot_id = boot_id();
        let program = std::env::current_exe()?;
        let (mut child, mut out) = spawn_ssdp(&program, &device.uuid, port, boot_id)?;
        match read_state(&mut out) {
            Some(SsdpState::Ready) => {}
            state => {
                end(&mut child);
                if state == Some(SsdpState::Blocked) {
                    anyhow::bail!(LOCAL_NETWORK_BLOCKED);
                }
                anyhow::bail!(
                    "the SSDP process ended before it was ready (is another program using UDP port 1900 exclusively?); see {}",
                    crate::client::log_path().display()
                );
            }
        }
        let stop = Arc::new(AtomicBool::new(false));
        let discovery_error = Arc::new(Mutex::new(None));
        let ssdp = Arc::new(Mutex::new(Some(child)));
        {
            let device = device.clone();
            let stop = stop.clone();
            std::thread::spawn(move || serve_http(listener, &device, &stop));
        }
        {
            let supervisor = Supervisor {
                program,
                uuid: device.uuid.clone(),
                port,
                boot_id,
                retry: SSDP_RETRY,
                on_blocked: Box::new(|pid| super::diagnose::record(pid, interface_addrs())),
                current: ssdp.clone(),
                stop: stop.clone(),
                discovery_error: discovery_error.clone(),
            };
            std::thread::spawn(move || supervisor.run(out));
        }
        Ok(Dial {
            stop,
            port,
            discovery_error,
            ssdp,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Why phones cannot find the receiver right now (its own multicast
    /// search stopped arriving, also in a new SSDP process), if they cannot.
    pub fn discovery_error(&self) -> Option<String> {
        self.discovery_error.lock().unwrap().clone()
    }
}

impl Drop for Dial {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Its byebye goes out when it sees its stdin close; ending it also
        // ends the supervisor's read.
        if let Some(mut child) = self.ssdp.lock().unwrap().take() {
            drop(child.stdin.take());
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
                std::thread::sleep(Duration::from_millis(50));
            }
            end(&mut child);
        }
        // Unblock accept().
        let _ = TcpStream::connect_timeout(
            &SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)),
            Duration::from_millis(200),
        );
    }
}

// ---------- SSDP process (server side) ----------

/// Starts `<program> __ssdp` (`program` is tvctl). Its stdin stays open while
/// the server wants it (it exits when that closes, also when the server dies);
/// its stdout carries `SsdpState` lines; its stderr goes to the server log.
fn spawn_ssdp(
    program: &Path,
    uuid: &str,
    port: u16,
    boot_id: u32,
) -> Result<(Child, BufReader<ChildStdout>)> {
    let mut child = Command::new(program)
        .args(["__ssdp", "--uuid", uuid])
        .args([
            "--port",
            &port.to_string(),
            "--boot-id",
            &boot_id.to_string(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .context("starting the SSDP process")?;
    let out = BufReader::new(child.stdout.take().expect("piped stdout"));
    Ok((child, out))
}

/// The next state the SSDP process reports, or None once it has ended.
fn read_state(out: &mut BufReader<ChildStdout>) -> Option<SsdpState> {
    let mut line = String::new();
    loop {
        line.clear();
        match out.read_line(&mut line) {
            Ok(0) | Err(_) => return None,
            Ok(_) => {
                if let Some(state) = SsdpState::parse(&line) {
                    return Some(state);
                }
            }
        }
    }
}

fn end(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Keeps an SSDP process running that receives multicast.
struct Supervisor {
    program: PathBuf,
    uuid: String,
    port: u16,
    boot_id: u32,
    /// Wait before another try after a process ended by itself.
    retry: Duration,
    /// Called once per outage with the pid of the first new process that
    /// receives no multicast either.
    on_blocked: Box<dyn Fn(u32) + Send>,
    current: Arc<Mutex<Option<Child>>>,
    stop: Arc<AtomicBool>,
    discovery_error: Arc<Mutex<Option<String>>>,
}

impl Supervisor {
    /// `out` is the stdout of the running process, which reported `Ready`.
    fn run(&self, mut out: BufReader<ChildStdout>) {
        loop {
            let pid = self.pid();
            let why = loop {
                match read_state(&mut out) {
                    Some(SsdpState::Lost) => break "stopped receiving multicast",
                    None => break "ended",
                    Some(_) => {}
                }
            };
            if self.stopped() {
                return;
            }
            self.end_current();
            log!("cast: the SSDP process (pid {pid}) {why}; starting a new one");
            match self.replace() {
                Some(next) => out = next,
                None => return,
            }
        }
    }

    /// Starts SSDP processes until one receives multicast (its stdout), or
    /// None once the receiver stops. One that receives none stays, listening,
    /// until it reports `Lost`; the next one then starts right away.
    fn replace(&self) -> Option<BufReader<ChildStdout>> {
        let mut blocked = false;
        loop {
            match spawn_ssdp(&self.program, &self.uuid, self.port, self.boot_id) {
                Ok((child, mut out)) => {
                    let pid = child.id();
                    *self.current.lock().unwrap() = Some(child);
                    // Dial::drop sets `stop` before it takes the child: either it
                    // ends this one, or this sees `stop`.
                    if self.stopped() {
                        self.end_current();
                        return None;
                    }
                    let lost = loop {
                        match read_state(&mut out) {
                            Some(SsdpState::Ready) => {
                                if self.discovery_error.lock().unwrap().take().is_some() {
                                    log!("cast: SSDP receives multicast again (pid {pid})");
                                } else {
                                    log!(
                                        "cast: the new SSDP process (pid {pid}) receives multicast"
                                    );
                                }
                                return Some(out);
                            }
                            Some(SsdpState::Blocked) => {
                                self.set_error();
                                if !blocked {
                                    blocked = true;
                                    log!(
                                        "cast: the new SSDP process (pid {pid}) receives no multicast either; it keeps listening, and new ones replace it until one does"
                                    );
                                    (self.on_blocked)(pid);
                                }
                            }
                            Some(SsdpState::Lost) => break true,
                            None => break false,
                        }
                    };
                    self.end_current();
                    if self.stopped() {
                        return None;
                    }
                    if lost {
                        continue;
                    }
                    log!(
                        "cast: the new SSDP process (pid {pid}) ended; trying again in {:?}",
                        self.retry
                    );
                }
                Err(e) => log!("cast: {e:#}; trying again in {:?}", self.retry),
            }
            self.set_error();
            let until = Instant::now() + self.retry;
            while Instant::now() < until {
                if self.stopped() {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    }

    fn set_error(&self) {
        *self.discovery_error.lock().unwrap() = Some(MULTICAST_LOST.to_string());
    }

    fn end_current(&self) {
        if let Some(mut child) = self.current.lock().unwrap().take() {
            end(&mut child);
        }
    }

    fn pid(&self) -> u32 {
        self.current.lock().unwrap().as_ref().map_or(0, Child::id)
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}

// ---------- SSDP process ----------

/// `tvctl __ssdp`: answers SSDP searches for the DIAL server on `port` until
/// its stdin closes, or until it stops receiving multicast (it reports
/// `SsdpState`s on stdout).
pub fn ssdp_main(uuid: &str, port: u16, boot_id: u32) -> Result<()> {
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
            stop.store(true, Ordering::SeqCst);
        });
    }
    let addrs = interface_addrs();
    let socket = ssdp_socket(&addrs).context(
        "listening for SSDP on UDP port 1900 (is another program using it exclusively?)",
    )?;
    let receives = addrs.is_empty() || receives_own_multicast(&socket, &addrs)?;
    report(if receives {
        SsdpState::Ready
    } else {
        SsdpState::Blocked
    });
    serve_ssdp(socket, addrs, uuid, port, boot_id, receives, &stop);
    Ok(())
}

fn report(state: SsdpState) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", state.as_str());
    let _ = out.flush();
}

// ---------- SSDP ----------

/// Whether `socket` receives a search this process multicasts on `addrs`.
/// macOS's Local Network privacy silently drops multicast (in both
/// directions) for a process whose responsible app is not allowed; the socket
/// then looks fine but never hears a phone.
fn receives_own_multicast(socket: &UdpSocket, addrs: &[Ipv4Addr]) -> Result<bool> {
    let nonce = send_probe(addrs)?;
    let deadline = Instant::now() + PROBE_WAIT;
    let mut buf = [0u8; 2048];
    while Instant::now() < deadline {
        if let Ok((n, _)) = socket.recv_from(&mut buf)
            && probe_nonce(&String::from_utf8_lossy(&buf[..n])).as_deref() == Some(nonce.as_str())
        {
            return Ok(true);
        }
    }
    super::trace(format_args!("SSDP: own multicast search did not arrive"));
    Ok(false)
}

/// Multicasts a check search on each of `addrs`; returns its nonce.
fn send_probe(addrs: &[Ipv4Addr]) -> Result<String> {
    let nonce = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    let msg = probe_message(&nonce);
    let sender = UdpSocket::bind("0.0.0.0:0")?;
    for ip in addrs {
        let _ = socket2::SockRef::from(&sender).set_multicast_if_v4(ip);
        let _ = sender.send_to(msg.as_bytes(), (SSDP_ADDR, SSDP_PORT));
    }
    Ok(nonce)
}

fn probe_message(nonce: &str) -> String {
    format!(
        "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\nST: tvctl:probe\r\n{PROBE_HEADER}: {nonce}\r\n\r\n"
    )
}

/// The nonce of a start-up check's search, if `msg` is one.
fn probe_nonce(msg: &str) -> Option<String> {
    let (_, headers) = parse_ssdp(msg)?;
    headers
        .into_iter()
        .find(|(k, _)| k == PROBE_HEADER)
        .map(|(_, v)| v)
}

/// A socket bound to the SSDP port that joined the multicast group on each of
/// `addrs` (or on the default interface when there are none).
fn ssdp_socket(addrs: &[Ipv4Addr]) -> Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    s.set_reuse_port(true)?;
    s.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, SSDP_PORT).into())?;
    let mut joined = false;
    for ip in addrs {
        if s.join_multicast_v4(&SSDP_ADDR, ip).is_ok() {
            joined = true;
        }
    }
    if !joined {
        s.join_multicast_v4(&SSDP_ADDR, &Ipv4Addr::UNSPECIFIED)?;
    }
    s.set_read_timeout(Some(Duration::from_millis(500)))?;
    Ok(s.into())
}

/// IPv4 addresses of the up, multicast-capable LAN interfaces (not loopback,
/// not point-to-point VPN tunnels such as Tailscale's utun), sorted.
#[cfg(target_os = "macos")]
fn interface_addrs() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    // SAFETY: getifaddrs/freeifaddrs per their contract; the list is only read
    // before it is freed.
    unsafe {
        let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut list) != 0 {
            return out;
        }
        let mut cur = list;
        while !cur.is_null() {
            let ifa = &*cur;
            let has = |flag: libc::c_int| ifa.ifa_flags & (flag as u32) != 0;
            if has(libc::IFF_UP)
                && has(libc::IFF_RUNNING)
                && has(libc::IFF_MULTICAST)
                && !has(libc::IFF_LOOPBACK)
                && !has(libc::IFF_POINTOPOINT)
                && !ifa.ifa_addr.is_null()
                && i32::from((*ifa.ifa_addr).sa_family) == libc::AF_INET
            {
                let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                if !out.contains(&ip) {
                    out.push(ip);
                }
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(list);
    }
    out.sort();
    out
}

#[cfg(not(target_os = "macos"))]
fn interface_addrs() -> Vec<Ipv4Addr> {
    Vec::new()
}

/// The local address used to reach `peer` (the interface a reply goes out on).
fn local_ip_toward(peer: SocketAddr) -> Option<Ipv4Addr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect(peer).ok()?;
    match s.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

/// Parses an SSDP request: method and upper-cased headers.
fn parse_ssdp(msg: &str) -> Option<(String, Vec<(String, String)>)> {
    let mut lines = msg.split("\r\n");
    let method = lines.next()?.split_whitespace().next()?.to_string();
    let headers = lines
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            Some((k.trim().to_ascii_uppercase(), v.trim().to_string()))
        })
        .collect();
    Some((method, headers))
}

fn search_targets(uuid: &str) -> [String; 5] {
    [
        DIAL_SERVICE.to_string(),
        DIAL_DEVICE.to_string(),
        "upnp:rootdevice".to_string(),
        "ssdp:all".to_string(),
        format!("uuid:{uuid}"),
    ]
}

/// The reply to an M-SEARCH for `st`, or None if this device does not match.
fn search_reply(msg: &str, uuid: &str, location: &str, ids: &str) -> Option<String> {
    let (method, headers) = parse_ssdp(msg)?;
    if method != "M-SEARCH" {
        return None;
    }
    let st = headers.iter().find(|(k, _)| k == "ST")?.1.clone();
    if !search_targets(uuid).contains(&st) {
        return None;
    }
    Some(format!(
        "HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age=1800\r\nEXT:\r\nLOCATION: {location}\r\nSERVER: {SERVER}\r\nST: {st}\r\nUSN: uuid:{uuid}::{st}\r\n{ids}\r\n"
    ))
}

/// `BOOTID.UPNP.ORG` and `CONFIGID.UPNP.ORG` headers. Both change whenever the
/// receiver restarts, so senders drop a cached description of the previous run:
/// its HTTP port is new each run, and Chrome otherwise keeps using the old app
/// URL (casting from the web failed after a restart until its cache expired).
fn upnp_ids(boot_id: u32, port: u16) -> String {
    format!("BOOTID.UPNP.ORG: {boot_id}\r\nCONFIGID.UPNP.ORG: {port}\r\n")
}

/// Boot id of this run: seconds since the epoch (UPnP allows up to 2^31 - 1).
fn boot_id() -> u32 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| d.as_secs());
    (secs % (1 << 31)) as u32
}

fn notify(socket: &UdpSocket, uuid: &str, port: u16, ids: &str, nts: &str) {
    for ip in interface_addrs() {
        let location = format!("http://{ip}:{port}/ssdp/device-desc.xml");
        for nt in &search_targets(uuid)[..3] {
            let msg = format!(
                "NOTIFY * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nCACHE-CONTROL: max-age=1800\r\nLOCATION: {location}\r\nNT: {nt}\r\nNTS: {nts}\r\nSERVER: {SERVER}\r\nUSN: uuid:{uuid}::{nt}\r\n{ids}\r\n"
            );
            let _ = socket2::SockRef::from(socket).set_multicast_if_v4(&ip);
            let _ = socket.send_to(msg.as_bytes(), (SSDP_ADDR, SSDP_PORT));
        }
    }
}

/// Answers searches and announces the receiver until `stop`, or until its own
/// multicast search stops arriving also on a new socket (it reports `Lost`).
/// Answers searches until `stop`, or until multicast is lost. `receives`:
/// whether the check at start arrived; if not, this reports `Ready` when a
/// later one does.
fn serve_ssdp(
    mut socket: UdpSocket,
    mut addrs: Vec<Ipv4Addr>,
    uuid: &str,
    port: u16,
    boot_id: u32,
    receives: bool,
    stop: &AtomicBool,
) {
    let pid = std::process::id();
    let ids = upnp_ids(boot_id, port);
    let mut last_notify: Option<Instant> = None;
    let mut last_check = Instant::now();
    let mut last_probe = Instant::now();
    // The check in flight: its nonce and when it was sent.
    let mut probe: Option<(String, Instant)> = None;
    // Failed checks in a row (the first recreates the socket).
    let mut failures = 0u32;
    // Since when this process has received none, when it did not at start.
    let mut blocked = (!receives).then(Instant::now);
    let mut heard_while_blocked = false;
    let mut buf = [0u8; 2048];
    while !stop.load(Ordering::SeqCst) {
        if let Some((_, sent)) = &probe
            && sent.elapsed() >= PROBE_WAIT
        {
            probe = None;
            if let Some(since) = blocked {
                if since.elapsed() >= REPLACE_BLOCKED_AFTER {
                    report(SsdpState::Lost);
                    return;
                }
            } else {
                failures += 1;
                if failures > 1 {
                    log!(
                        "cast: SSDP (pid {pid}) still receives no multicast after recreating its socket"
                    );
                    report(SsdpState::Lost);
                    return;
                }
                log!("cast: SSDP (pid {pid}) stopped receiving multicast; recreating its socket");
                match ssdp_socket(&addrs) {
                    Ok(fresh) => socket = fresh,
                    Err(e) => log!("cast: recreating the SSDP socket failed: {e:#}"),
                }
                // Check the new socket right away.
                last_probe = Instant::now() - PROBE_EVERY;
            }
        }
        let probe_every = if blocked.is_some() {
            PROBE_BLOCKED_EVERY
        } else {
            PROBE_EVERY
        };
        if probe.is_none() && !addrs.is_empty() && last_probe.elapsed() >= probe_every {
            last_probe = Instant::now();
            match send_probe(&addrs) {
                Ok(nonce) => probe = Some((nonce, Instant::now())),
                Err(e) => super::trace(format_args!("SSDP check not sent: {e:#}")),
            }
        }
        if last_check.elapsed() >= CHECK_INTERFACES_EVERY {
            last_check = Instant::now();
            let now = interface_addrs();
            if now != addrs {
                match ssdp_socket(&now) {
                    Ok(fresh) => {
                        socket = fresh;
                        log!("cast: network addresses changed to {now:?}; SSDP rejoined");
                        // Announce on the new addresses right away.
                        last_notify = None;
                        addrs = now;
                    }
                    Err(e) => log!("cast: recreating the SSDP socket failed: {e:#}"),
                }
            }
        }
        if last_notify.is_none_or(|t| t.elapsed() >= NOTIFY_EVERY) {
            notify(&socket, uuid, port, &ids, "ssdp:alive");
            last_notify = Some(Instant::now());
        }
        let Ok((n, peer)) = socket.recv_from(&mut buf) else {
            continue;
        };
        let msg = String::from_utf8_lossy(&buf[..n]);
        if let Some(nonce) = probe_nonce(&msg) {
            if probe.as_ref().is_some_and(|(want, _)| *want == nonce) {
                probe = None;
                if failures > 0 {
                    log!("cast: SSDP (pid {pid}) receives multicast again");
                }
                failures = 0;
                if blocked.take().is_some() {
                    report(SsdpState::Ready);
                }
            }
            continue;
        }
        if blocked.is_some() && !heard_while_blocked && msg.starts_with("M-SEARCH") {
            heard_while_blocked = true;
            log!(
                "cast: SSDP (pid {pid}) received a search from {peer} although its own does not arrive"
            );
        }
        let Some(ip) = local_ip_toward(peer) else {
            continue;
        };
        let location = format!("http://{ip}:{port}/ssdp/device-desc.xml");
        if let Some(reply) = search_reply(&msg, uuid, &location, &ids) {
            match socket.send_to(reply.as_bytes(), peer) {
                Ok(_) => super::trace(format_args!("SSDP search from {peer}, answered")),
                Err(e) => super::trace(format_args!("SSDP search from {peer}, reply failed: {e}")),
            }
        }
    }
    notify(&socket, uuid, port, &ids, "ssdp:byebye");
}

// ---------- HTTP ----------

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn device_desc(device: &Device, base: &str) -> String {
    format!(
        r#"<?xml version="1.0"?>
<root xmlns="urn:schemas-upnp-org:device-1-0">
  <specVersion><major>1</major><minor>0</minor></specVersion>
  <URLBase>{base}</URLBase>
  <device>
    <deviceType>{DIAL_DEVICE}</deviceType>
    <friendlyName>{}</friendlyName>
    <manufacturer>tvctl</manufacturer>
    <modelName>tvctl</modelName>
    <UDN>uuid:{}</UDN>
    <serviceList>
      <service>
        <serviceType>{DIAL_SERVICE}</serviceType>
        <serviceId>urn:dial-multiscreen-org:serviceId:dial</serviceId>
        <controlURL>/ssdp/notfound</controlURL>
        <eventSubURL>/ssdp/notfound</eventSubURL>
        <SCPDURL>/ssdp/notfound</SCPDURL>
      </service>
    </serviceList>
  </device>
</root>
"#,
        xml_escape(&device.name),
        xml_escape(&device.uuid)
    )
}

fn app_desc(device: &Device) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<service xmlns="urn:dial-multiscreen-org:schemas:dial" dialVer="1.7">
  <name>YouTube</name>
  <options allowStop="true"/>
  <state>running</state>
  <link rel="run" href="{}"/>
</service>
"#,
        xml_escape(&device.pid)
    )
}

struct HttpRequest {
    method: String,
    path: String,
    body: String,
}

fn read_request(stream: &TcpStream) -> Option<HttpRequest> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.split('?').next()?.to_string();
    let mut length = 0usize;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).ok()? == 0 || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            length = v.trim().parse().unwrap_or(0).min(64 * 1024);
        }
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).ok()?;
    Some(HttpRequest {
        method,
        path,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

/// Status line, extra headers and body of the response to `req`.
fn respond(device: &Device, req: &HttpRequest, base: &str) -> (&'static str, Vec<String>, String) {
    let xml = "Content-Type: application/xml; charset=utf-8".to_string();
    match (req.method.as_str(), req.path.trim_end_matches('/')) {
        ("GET", "/ssdp/device-desc.xml") => (
            "200 OK",
            vec![xml, format!("Application-URL: {base}/apps")],
            device_desc(device, base),
        ),
        ("GET", "/apps/YouTube") => ("200 OK", vec![xml], app_desc(device)),
        ("POST", "/apps/YouTube") => match (device.launch)(&req.body) {
            Ok(()) => (
                "201 Created",
                vec![format!("Location: {base}/apps/YouTube/{}", device.pid)],
                String::new(),
            ),
            Err(e) => {
                log!("cast: launch failed: {e:#}");
                ("503 Service Unavailable", Vec::new(), String::new())
            }
        },
        // The instance named by `Location` or `<link rel="run">`; Chrome uses `run`.
        ("DELETE", p) if p.starts_with("/apps/YouTube/") => {
            (device.stop)();
            ("200 OK", Vec::new(), String::new())
        }
        ("DELETE", "/apps/YouTube") => ("405 Method Not Allowed", Vec::new(), String::new()),
        ("GET", "/apps") => ("204 No Content", Vec::new(), String::new()),
        _ => ("404 Not Found", Vec::new(), String::new()),
    }
}

fn serve_http(listener: TcpListener, device: &Arc<Device>, stop: &AtomicBool) {
    for stream in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let Ok(mut stream) = stream else { continue };
        let device = device.clone();
        std::thread::spawn(move || {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
            let Some(req) = read_request(&stream) else {
                return;
            };
            let base = match stream.local_addr() {
                Ok(a) => format!("http://{a}"),
                Err(_) => return,
            };
            let (status, headers, body) = respond(&device, &req, &base);
            let peer = stream
                .peer_addr()
                .map(|a| a.to_string())
                .unwrap_or_default();
            super::trace(format_args!(
                "DIAL {} {} from {peer} -> {status}",
                req.method, req.path
            ));
            let mut out = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
                body.len()
            );
            for h in headers {
                out.push_str(&h);
                out.push_str("\r\n");
            }
            out.push_str("\r\n");
            out.push_str(&body);
            let _ = stream.write_all(out.as_bytes());
        });
    }
}

/// Parses `application/x-www-form-urlencoded` text.
pub fn parse_form(body: &str) -> Vec<(String, String)> {
    url::form_urlencoded::parse(body.trim().as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn device(launched: Arc<Mutex<Vec<String>>>) -> Device {
        let stopped = launched.clone();
        Device {
            uuid: "u-1".into(),
            name: "My <TV>".into(),
            pid: "pid-1".into(),
            launch: Box::new(move |body| {
                launched.lock().unwrap().push(body.to_string());
                if body.contains("fail") {
                    anyhow::bail!("no");
                }
                Ok(())
            }),
            stop: Box::new(move || stopped.lock().unwrap().push("stop".into())),
        }
    }

    fn req(method: &str, path: &str, body: &str) -> HttpRequest {
        HttpRequest {
            method: method.into(),
            path: path.into(),
            body: body.into(),
        }
    }

    #[test]
    fn http_routes() {
        let launched = Arc::new(Mutex::new(Vec::new()));
        let d = device(launched.clone());
        let base = "http://10.0.0.2:4000";
        let (s, h, b) = respond(&d, &req("GET", "/ssdp/device-desc.xml", ""), base);
        assert_eq!(s, "200 OK");
        assert!(h.contains(&"Application-URL: http://10.0.0.2:4000/apps".to_string()));
        assert!(b.contains("<friendlyName>My &lt;TV&gt;</friendlyName>"));
        assert!(b.contains("<UDN>uuid:u-1</UDN>"));
        let (s, _, b) = respond(&d, &req("GET", "/apps/YouTube", ""), base);
        assert_eq!(s, "200 OK");
        assert!(b.contains("<state>running</state>") && b.contains("href=\"pid-1\""));
        let (s, h, _) = respond(
            &d,
            &req("POST", "/apps/YouTube", "pairingCode=1&theme=cl"),
            base,
        );
        assert_eq!(s, "201 Created");
        assert_eq!(
            h,
            vec!["Location: http://10.0.0.2:4000/apps/YouTube/pid-1".to_string()]
        );
        assert_eq!(
            launched.lock().unwrap().as_slice(),
            ["pairingCode=1&theme=cl"]
        );
        let (s, _, _) = respond(&d, &req("POST", "/apps/YouTube", "fail"), base);
        assert_eq!(s, "503 Service Unavailable");
        // Chrome's "Stop casting" deletes `run`.
        assert_eq!(
            respond(&d, &req("DELETE", "/apps/YouTube/run", ""), base).0,
            "200 OK"
        );
        assert_eq!(launched.lock().unwrap().last().unwrap(), "stop");
        assert_eq!(
            respond(&d, &req("DELETE", "/apps/YouTube", ""), base).0,
            "405 Method Not Allowed"
        );
        assert_eq!(
            respond(&d, &req("GET", "/apps/Netflix", ""), base).0,
            "404 Not Found"
        );
    }

    #[test]
    fn ssdp_search_replies() {
        let search = |st: &str| {
            format!(
                "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\nST: {st}\r\n\r\n"
            )
        };
        let loc = "http://10.0.0.2:4000/ssdp/device-desc.xml";
        let ids = upnp_ids(7, 4000);
        let r = search_reply(&search(DIAL_SERVICE), "u-1", loc, &ids).unwrap();
        assert!(r.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(r.contains(&format!("LOCATION: {loc}\r\n")));
        assert!(r.contains(&format!("ST: {DIAL_SERVICE}\r\n")));
        assert!(r.contains(&format!("USN: uuid:u-1::{DIAL_SERVICE}\r\n")));
        assert!(r.contains("BOOTID.UPNP.ORG: 7\r\nCONFIGID.UPNP.ORG: 4000\r\n\r\n"));
        assert!(search_reply(&search("ssdp:all"), "u-1", loc, &ids).is_some());
        assert!(search_reply(&search("uuid:u-1"), "u-1", loc, &ids).is_some());
        assert!(
            search_reply(
                &search("urn:schemas-upnp-org:device:MediaRenderer:1"),
                "u-1",
                loc,
                &ids
            )
            .is_none()
        );
        assert!(search_reply("NOTIFY * HTTP/1.1\r\nNT: x\r\n\r\n", "u-1", loc, &ids).is_none());
    }

    #[test]
    fn probe_is_recognized_and_not_answered() {
        let msg = probe_message("42-7");
        assert_eq!(probe_nonce(&msg).as_deref(), Some("42-7"));
        assert!(search_reply(&msg, "u-1", "http://x/", "").is_none());
        let other = "M-SEARCH * HTTP/1.1\r\nST: ssdp:all\r\n\r\n";
        assert_eq!(probe_nonce(other), None);
    }

    /// A fake `tvctl` for `__ssdp`: run `n` (counted in `dir/count`) prints
    /// the states in `plan[n]` (one per line), then waits for stdin to close;
    /// with no states it exits at once.
    fn fake_ssdp(dir: &Path, plan: &[&str]) -> PathBuf {
        let mut script = String::from("#!/bin/sh\nd=$(dirname \"$0\")\n");
        script.push_str("n=$(cat \"$d/count\" 2>/dev/null || echo 0)\n");
        script.push_str("echo $((n + 1)) > \"$d/count\"\ncase $n in\n");
        for (i, states) in plan.iter().enumerate() {
            if states.is_empty() {
                script.push_str(&format!("{i}) exit 1 ;;\n"));
            } else {
                script.push_str(&format!(
                    "{i}) printf '{}' ;;\n",
                    states.replace(' ', "\\n")
                ));
            }
        }
        script.push_str("esac\ncat > /dev/null\n");
        let path = dir.join("tvctl");
        std::fs::write(&path, script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn wait_until(what: &str, f: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !f() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// When the SSDP process loses multicast, a new one replaces it; while new
    /// ones receive none, `discovery_error` says so and tries continue; it
    /// clears once one receives again. Ending the receiver ends the process.
    #[test]
    fn supervisor_replaces_ssdp_process() {
        let dir = std::env::temp_dir().join(format!("tvctl-ssdp-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Run 0: ready, then lost. Run 1: blocked, then lost. Run 2: exits
        // early. Run 3: blocked, then receives.
        let program = fake_ssdp(
            &dir,
            &["ready lost ", "blocked lost ", "", "blocked ready "],
        );
        let (child, mut out) = spawn_ssdp(&program, "u-1", 4000, 7).unwrap();
        assert_eq!(read_state(&mut out), Some(SsdpState::Ready));
        let current = Arc::new(Mutex::new(Some(child)));
        let stop = Arc::new(AtomicBool::new(false));
        let error = Arc::new(Mutex::new(None));
        let errors_seen = Arc::new(Mutex::new(Vec::new()));
        let outages = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let supervisor = Supervisor {
            program,
            uuid: "u-1".into(),
            port: 4000,
            boot_id: 7,
            retry: Duration::from_millis(300),
            on_blocked: {
                let outages = outages.clone();
                Box::new(move |_| {
                    outages.fetch_add(1, Ordering::SeqCst);
                })
            },
            current: current.clone(),
            stop: stop.clone(),
            discovery_error: error.clone(),
        };
        let done = std::thread::spawn(move || supervisor.run(out));
        {
            let (error, seen) = (error.clone(), errors_seen.clone());
            wait_until("the error to be reported", move || {
                if let Some(e) = error.lock().unwrap().clone() {
                    seen.lock().unwrap().push(e);
                }
                !seen.lock().unwrap().is_empty()
            });
        }
        assert_eq!(errors_seen.lock().unwrap()[0], MULTICAST_LOST);
        let count = || {
            std::fs::read_to_string(dir.join("count"))
                .unwrap_or_default()
                .trim()
                .parse::<u32>()
                .unwrap_or(0)
        };
        {
            let error = error.clone();
            wait_until("a process that receives again", move || {
                count() == 4 && error.lock().unwrap().is_none()
            });
        }
        let pid = current.lock().unwrap().as_ref().map(Child::id).unwrap();
        // Like Dial::drop.
        stop.store(true, Ordering::SeqCst);
        let mut child = current.lock().unwrap().take().unwrap();
        drop(child.stdin.take());
        assert!(
            child.wait().unwrap().success(),
            "pid {pid} should exit when stdin closes"
        );
        done.join().unwrap();
        assert_eq!(count(), 4, "no process started after the stop");
        assert_eq!(outages.load(Ordering::SeqCst), 1, "one record per outage");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ssdp_states_round_trip() {
        for s in [SsdpState::Ready, SsdpState::Blocked, SsdpState::Lost] {
            assert_eq!(SsdpState::parse(&format!("{}\n", s.as_str())), Some(s));
        }
        assert_eq!(SsdpState::parse("other"), None);
    }

    #[test]
    fn forms() {
        assert_eq!(
            parse_form("pairingCode=ab%2Fc&theme=cl\n"),
            vec![
                ("pairingCode".to_string(), "ab/c".to_string()),
                ("theme".to_string(), "cl".to_string())
            ]
        );
    }

    #[test]
    fn real_http_round_trip() {
        let launched = Arc::new(Mutex::new(Vec::new()));
        let d = Arc::new(device(launched));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        {
            let stop = stop.clone();
            std::thread::spawn(move || serve_http(listener, &d, &stop));
        }
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(
            b"POST /apps/YouTube HTTP/1.1\r\nHost: x\r\nContent-Length: 13\r\n\r\npairingCode=1",
        )
        .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        assert!(out.starts_with("HTTP/1.1 201 Created\r\n"), "{out}");
        assert!(out.contains(&format!(
            "Location: http://127.0.0.1:{port}/apps/YouTube/pid-1"
        )));
    }
}
