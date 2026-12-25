//! The receiver: runs UxPlay's AirPlay server, decodes audio and forwards the
//! media to the player page, and opens or closes the player as devices start
//! and stop mirroring.
//!
//! UxPlay calls the callbacks below on its own threads. They only copy data
//! and send it on: media to the media thread (bounded; frames are dropped
//! rather than stalling the network threads), events to the controller (the
//! thread of `run`), which does everything else, including the calls back
//! into UxPlay.

use std::ffi::{CStr, CString, c_char, c_int, c_uchar, c_ushort, c_void};
use std::path::Path;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::audio::{Codec, Decoder};
use super::ffi;
use super::stream::Stream;
use super::{Airplay, Client, Config, trace};
use crate::player_host::{Host, HostError};
use crate::protocol::PlayerAction;

/// How long the controller waits for events between checks.
const TICK: Duration = Duration::from_millis(500);
/// How often the player is checked for having been taken over.
const PLAYER_CHECK: Duration = Duration::from_secs(2);
/// Senders send feedback every 2 s; this long without it means the
/// connection is lost (UxPlay's default `-reset`).
const FEEDBACK_LIMIT: Duration = Duration::from_secs(15);
/// Media queued for the media thread (about 3 s of video and audio).
const MEDIA_QUEUE: usize = 512;

enum Media {
    Video {
        time_ns: u64,
        data: Vec<u8>,
    },
    Audio {
        ct: u8,
        time_ns: u64,
        data: Vec<u8>,
    },
    /// A break in the audio or (`video`) the video stream.
    Flush {
        video: bool,
    },
    /// The sender's volume in dB (-30..0; -144 mutes).
    Volume(f32),
}

#[derive(Debug)]
enum Event {
    Client(Client),
    ConnectionClosed { open: i32 },
    ConnectionLost(i32),
    Mirroring(bool),
    AudioFormat(u8),
    VideoSize(u32, u32),
}

/// What the callbacks reach through UxPlay's `cls` pointer.
struct Session {
    media: SyncSender<Media>,
    events: Mutex<Sender<Event>>,
    connections: AtomicI32,
    last_feedback: Mutex<Instant>,
}

impl Session {
    fn event(&self, e: Event) {
        let _ = self.events.lock().unwrap().send(e);
    }

    fn media(&self, m: Media) {
        match self.media.try_send(m) {
            Ok(()) | Err(TrySendError::Disconnected(_)) => {}
            Err(TrySendError::Full(_)) => trace(format_args!("media queue full: frame dropped")),
        }
    }
}

/// # Safety
/// `cls` is the `Session` given to `raop_init`, alive until `raop_destroy`.
unsafe fn session<'a>(cls: *mut c_void) -> &'a Session {
    unsafe { &*(cls as *const Session) }
}

fn copy(data: *const c_uchar, len: c_int) -> Vec<u8> {
    if data.is_null() || len <= 0 {
        return Vec::new();
    }
    // SAFETY: UxPlay passes `len` valid bytes at `data` for the call.
    unsafe { std::slice::from_raw_parts(data, len as usize) }.to_vec()
}

fn string(s: *const c_char) -> String {
    if s.is_null() {
        return String::new();
    }
    // SAFETY: UxPlay passes NUL-terminated strings.
    unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
}

unsafe extern "C" fn audio_process(
    cls: *mut c_void,
    _ntp: *mut ffi::RaopNtp,
    d: *mut ffi::AudioDecode,
) {
    let (s, d) = unsafe { (session(cls), &*d) };
    s.media(Media::Audio {
        ct: d.ct,
        time_ns: d.ntp_time_local,
        data: copy(d.data, d.data_len),
    });
}

unsafe extern "C" fn video_process(
    cls: *mut c_void,
    _ntp: *mut ffi::RaopNtp,
    d: *mut ffi::VideoDecode,
) {
    let (s, d) = unsafe { (session(cls), &*d) };
    if d.is_h265 {
        return;
    }
    s.media(Media::Video {
        time_ns: d.ntp_time_local,
        data: copy(d.data, d.data_len),
    });
}

unsafe extern "C" fn conn_init(cls: *mut c_void) {
    let s = unsafe { session(cls) };
    s.connections.fetch_add(1, Ordering::SeqCst);
    *s.last_feedback.lock().unwrap() = Instant::now();
}

unsafe extern "C" fn conn_destroy(cls: *mut c_void) {
    let s = unsafe { session(cls) };
    let open = s.connections.fetch_sub(1, Ordering::SeqCst) - 1;
    s.event(Event::ConnectionClosed { open });
}

unsafe extern "C" fn conn_reset(cls: *mut c_void, reason: c_int) {
    unsafe { session(cls) }.event(Event::ConnectionLost(reason));
}

unsafe extern "C" fn conn_feedback(cls: *mut c_void) {
    *unsafe { session(cls) }.last_feedback.lock().unwrap() = Instant::now();
}

unsafe extern "C" fn video_flush(cls: *mut c_void) {
    unsafe { session(cls) }.media(Media::Flush { video: true });
}

unsafe extern "C" fn video_reset(cls: *mut c_void, _kind: c_int) {
    unsafe { session(cls) }.media(Media::Flush { video: true });
}

unsafe extern "C" fn audio_flush(cls: *mut c_void) {
    unsafe { session(cls) }.media(Media::Flush { video: false });
}

unsafe extern "C" fn audio_set_client_volume(_cls: *mut c_void) -> f64 {
    0.0
}

unsafe extern "C" fn audio_set_volume(cls: *mut c_void, volume: f32) {
    unsafe { session(cls) }.media(Media::Volume(volume));
}

unsafe extern "C" fn audio_get_format(
    cls: *mut c_void,
    ct: *mut c_uchar,
    _spf: *mut c_ushort,
    _using_screen: *mut bool,
    _is_media: *mut bool,
    _format: *mut u64,
) {
    let s = unsafe { session(cls) };
    if !ct.is_null() {
        s.event(Event::AudioFormat(unsafe { *ct }));
    }
}

unsafe extern "C" fn video_report_size(
    cls: *mut c_void,
    width_source: *mut f32,
    height_source: *mut f32,
    _width: *mut f32,
    _height: *mut f32,
) {
    if width_source.is_null() || height_source.is_null() {
        return;
    }
    let (w, h) = unsafe { (*width_source, *height_source) };
    unsafe { session(cls) }.event(Event::VideoSize(w as u32, h as u32));
}

unsafe extern "C" fn mirror_video_running(cls: *mut c_void, running: bool) {
    unsafe { session(cls) }.event(Event::Mirroring(running));
}

unsafe extern "C" fn report_client_request(
    cls: *mut c_void,
    _device_id: *mut c_char,
    model: *mut c_char,
    name: *mut c_char,
    admit: *mut bool,
) {
    if !admit.is_null() {
        unsafe { *admit = true };
    }
    unsafe { session(cls) }.event(Event::Client(Client {
        name: string(name),
        model: string(model),
    }));
}

unsafe extern "C" fn check_register(_cls: *mut c_void, _pk: *const c_char) -> bool {
    true
}

unsafe extern "C" fn passwd(_cls: *mut c_void, len: *mut c_int) -> *const c_char {
    if !len.is_null() {
        unsafe { *len = 0 };
    }
    std::ptr::null()
}

unsafe extern "C" fn video_set_codec(_cls: *mut c_void, codec: c_int) -> c_int {
    if codec == ffi::VIDEO_CODEC_H264 {
        0
    } else {
        -1
    }
}

unsafe extern "C" fn ignore(_cls: *mut c_void) {}
unsafe extern "C" fn ignore_buffer(_cls: *mut c_void, _b: *const c_void, _n: c_int) {}
unsafe extern "C" fn ignore_strings(_cls: *mut c_void, _a: *const c_char, _b: *const c_char) {}
unsafe extern "C" fn ignore_string(_cls: *mut c_void, _a: *mut c_char) {}
unsafe extern "C" fn ignore_register(
    _c: *mut c_void,
    _a: *const c_char,
    _b: *const c_char,
    _d: *const c_char,
) {
}
unsafe extern "C" fn ignore_progress(_c: *mut c_void, _a: *mut u32, _b: *mut u32, _d: *mut u32) {}
unsafe extern "C" fn ignore_play(_cls: *mut c_void, _url: *const c_char, _start: f32) {}
unsafe extern "C" fn ignore_float(_cls: *mut c_void, _x: f32) {}
unsafe extern "C" fn ignore_playback_info(_cls: *mut c_void, _info: *mut ffi::PlaybackInfo) {}
unsafe extern "C" fn playlist_remove(_cls: *mut c_void) -> f32 {
    0.0
}

unsafe extern "C" fn log_callback(_cls: *mut c_void, level: c_int, msg: *const c_char) {
    let msg = string(msg);
    let msg = msg.trim_end();
    if level <= ffi::LOGGER_WARNING {
        log!("airplay: {msg}");
    } else {
        trace(format_args!("{msg}"));
    }
}

fn callbacks(cls: *mut c_void) -> ffi::Callbacks {
    ffi::Callbacks {
        cls,
        audio_process: Some(audio_process),
        video_process: Some(video_process),
        video_pause: Some(ignore),
        video_resume: Some(ignore),
        conn_feedback: Some(conn_feedback),
        conn_reset: Some(conn_reset),
        video_reset: Some(video_reset),
        conn_init: Some(conn_init),
        conn_destroy: Some(conn_destroy),
        audio_flush: Some(audio_flush),
        video_flush: Some(video_flush),
        audio_set_client_volume: Some(audio_set_client_volume),
        audio_set_volume: Some(audio_set_volume),
        audio_set_metadata: Some(ignore_buffer),
        audio_set_coverart: Some(ignore_buffer),
        audio_stop_coverart_rendering: Some(ignore),
        audio_remote_control_id: Some(ignore_strings),
        audio_set_progress: Some(ignore_progress),
        audio_get_format: Some(audio_get_format),
        video_report_size: Some(video_report_size),
        mirror_video_running: Some(mirror_video_running),
        report_client_request: Some(report_client_request),
        display_pin: Some(ignore_string),
        register_client: Some(ignore_register),
        check_register: Some(check_register),
        passwd: Some(passwd),
        export_dacp: Some(ignore_strings),
        video_set_codec: Some(video_set_codec),
        on_video_play: Some(ignore_play),
        on_video_scrub: Some(ignore_float),
        on_video_rate: Some(ignore_float),
        on_video_stop: Some(ignore),
        on_video_acquire_playback_info: Some(ignore_playback_info),
        on_video_playlist_remove: Some(playlist_remove),
    }
}

/// Ids that identify this receiver to devices (`airplay-state.json`). Keeping
/// them (with the pairing key in `airplay-key.pem`) lets devices recognize the
/// same receiver again.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Identity {
    /// Hardware address advertised as the device id: random, locally
    /// administered, so it never collides with macOS's own AirPlay receiver.
    hw_addr: String,
}

fn random_hw_addr() -> [u8; 6] {
    let mut b = [0u8; 6];
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        ^ (std::process::id() as u128) << 64;
    let mut x = seed as u64 ^ (seed >> 64) as u64;
    for v in b.iter_mut() {
        // xorshift
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *v = x as u8;
    }
    b[0] = (b[0] | 0x02) & 0xfe;
    b
}

fn format_hw_addr(b: &[u8; 6]) -> String {
    b.iter()
        .map(|x| format!("{x:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

fn parse_hw_addr(s: &str) -> Option<[u8; 6]> {
    let parts: Vec<u8> = s
        .split(':')
        .map(|p| u8::from_str_radix(p, 16))
        .collect::<Result<_, _>>()
        .ok()?;
    parts.try_into().ok()
}

fn load_hw_addr(dir: &Path) -> [u8; 6] {
    let path = dir.join("airplay-state.json");
    let saved: Identity = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if let Some(b) = parse_hw_addr(&saved.hw_addr) {
        return b;
    }
    let b = random_hw_addr();
    let id = Identity {
        hw_addr: format_hw_addr(&b),
    };
    let _ = std::fs::create_dir_all(dir);
    if let Err(e) = std::fs::write(&path, serde_json::to_string_pretty(&id).unwrap_or_default()) {
        log!("airplay: saving {}: {e}", path.display());
    }
    b
}

/// UxPlay's server and its Bonjour registration; torn down on drop.
struct Server {
    raop: *mut ffi::Raop,
    dnssd: *mut ffi::Dnssd,
    port: u16,
}

impl Server {
    fn start(name: &str, hw: &[u8; 6], keyfile: &Path, session: &Session) -> Result<Server> {
        let cname = CString::new(name).context("name contains NUL")?;
        let mut err: c_int = 0;
        // SAFETY: valid strings and buffers for the calls; pointers are checked.
        unsafe {
            let dnssd = ffi::dnssd_init(
                cname.as_ptr(),
                name.len() as c_int,
                hw.as_ptr() as *const c_char,
                hw.len() as c_int,
                &mut err,
                0,
            );
            if dnssd.is_null() || err != 0 {
                bail!("starting Bonjour failed (dns_sd error {err})");
            }
            for (bit, val) in ffi::FEATURES {
                ffi::dnssd_set_airplay_features(dnssd, bit, val);
            }
            let mut server = Server {
                raop: std::ptr::null_mut(),
                dnssd,
                port: 0,
            };
            let mut cbs = callbacks(session as *const Session as *mut c_void);
            let raop = ffi::raop_init(&mut cbs);
            if raop.is_null() {
                bail!("initializing the AirPlay server failed");
            }
            server.raop = raop;
            ffi::raop_set_log_callback(raop, log_callback, std::ptr::null_mut());
            ffi::raop_set_log_level(
                raop,
                if super::tracing() {
                    ffi::LOGGER_DEBUG
                } else {
                    ffi::LOGGER_INFO
                },
            );
            let device_id = CString::new(format_hw_addr(hw)).expect("no NUL");
            let keyfile = CString::new(keyfile.to_string_lossy().as_bytes()).context("key path")?;
            // nohold = 1: a new device takes over from the connected one.
            if ffi::raop_init2(raop, 1, device_id.as_ptr(), keyfile.as_ptr()) != 0 {
                bail!("initializing the AirPlay server failed (pairing key)");
            }
            for (item, value) in [("refreshRate", 60), ("maxFPS", 60)] {
                let item = CString::new(item).expect("no NUL");
                ffi::raop_set_plist(raop, item.as_ptr(), value);
            }
            let mut tcp = [0u16; 3];
            let mut udp = [0u16; 3];
            ffi::raop_set_tcp_ports(raop, tcp.as_mut_ptr());
            ffi::raop_set_udp_ports(raop, udp.as_mut_ptr());
            let mut port = ffi::raop_get_port(raop);
            if ffi::raop_start_httpd(raop, &mut port) < 0 {
                bail!("starting the AirPlay server failed");
            }
            ffi::raop_set_port(raop, port);
            ffi::raop_set_dnssd(raop, dnssd);
            server.port = port;
            let e = ffi::dnssd_register_raop(dnssd, port);
            if e != 0 {
                bail!("registering the AirTunes service with Bonjour failed (dns_sd error {e})");
            }
            let e = ffi::dnssd_register_airplay(dnssd, port);
            if e != 0 {
                bail!("registering the AirPlay service with Bonjour failed (dns_sd error {e})");
            }
            Ok(server)
        }
    }

    /// Drops all connections and restarts the HTTP server (after a lost
    /// connection), as UxPlay does.
    fn reset(&mut self) {
        // SAFETY: the server is running.
        unsafe {
            ffi::raop_stop_httpd(self.raop);
            ffi::raop_remove_known_connections(self.raop);
            let mut port = ffi::raop_get_port(self.raop);
            if ffi::raop_start_httpd(self.raop, &mut port) >= 0 {
                ffi::raop_set_port(self.raop, port);
                self.port = port;
            } else {
                log!("airplay: restarting the AirPlay server failed");
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // SAFETY: pointers are from start() and not used afterwards.
        unsafe {
            if !self.dnssd.is_null() {
                ffi::dnssd_unregister_raop(self.dnssd);
                ffi::dnssd_unregister_airplay(self.dnssd);
            }
            if !self.raop.is_null() {
                ffi::raop_destroy(self.raop);
            }
            if !self.dnssd.is_null() {
                ffi::dnssd_destroy(self.dnssd);
            }
        }
    }
}

/// Whether an H.264 access unit (Annex-B) holds a key frame (IDR or SPS).
fn is_key_frame(data: &[u8]) -> bool {
    let mut i = 0;
    while i + 3 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            let kind = data[i + 3] & 0x1f;
            if kind == 5 || kind == 7 {
                return true;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    false
}

fn ns_to_ms(ns: u64) -> f64 {
    ns as f64 / 1e6
}

/// The media thread: decodes audio and sends everything to the page.
fn forward_media(rx: Receiver<Media>, stream: Arc<Stream>) {
    let mut decoder: Option<Decoder> = None;
    let mut failed: Option<u8> = None;
    for m in rx {
        match m {
            Media::Video { time_ns, data } => {
                stream.video(ns_to_ms(time_ns), is_key_frame(&data), &data);
            }
            Media::Audio { ct, time_ns, data } => {
                let Some(codec) = Codec::from_ct(ct) else {
                    if failed != Some(ct) {
                        log!("airplay: unsupported audio format (ct={ct})");
                        failed = Some(ct);
                    }
                    continue;
                };
                if decoder.as_ref().map(Decoder::codec) != Some(codec) {
                    decoder = match Decoder::new(codec) {
                        Ok(d) => Some(d),
                        Err(e) => {
                            if failed != Some(ct) {
                                log!("airplay: {e:#}");
                                failed = Some(ct);
                            }
                            continue;
                        }
                    };
                }
                let d = decoder.as_mut().expect("decoder");
                match d.decode(&data) {
                    Ok(samples) if !samples.is_empty() => {
                        stream.audio(ns_to_ms(time_ns), &samples);
                    }
                    Ok(_) => {}
                    Err(e) => {
                        trace(format_args!("{e:#}"));
                        d.reset();
                    }
                }
            }
            Media::Flush { video } => {
                if !video && let Some(d) = decoder.as_mut() {
                    d.reset();
                }
                stream.event(&json!({ "type": "flush", "video": video }));
            }
            Media::Volume(db) => {
                stream.event(&json!({ "type": "volume", "db": db }));
            }
        }
    }
}

/// The player while a device plays to this Mac.
struct Controller<'a> {
    host: &'a dyn Host,
    airplay: &'a Airplay,
    stream: &'a Stream,
    /// Token of the page in the player, while it shows it.
    player: Option<u64>,
    /// The page was opened for the current session (not again after
    /// something else took the player over).
    opened: bool,
    last_check: Instant,
}

impl Controller<'_> {
    fn open(&mut self) {
        if self.opened {
            return;
        }
        self.opened = true;
        match self.host.open(&self.stream.url(), 0.0, None, false) {
            Ok((token, _)) => {
                self.player = Some(token);
                self.airplay.update(|s| s.player = Some(token));
            }
            Err(e) => log!("airplay: opening the player: {e}"),
        }
    }

    /// The session ended: close the page if the player still shows it.
    fn end(&mut self) {
        self.opened = false;
        self.stream.clear();
        if let Some(token) = self.player.take() {
            match self.host.close(token) {
                Ok(()) | Err(HostError::Gone) => {}
                Err(e) => log!("airplay: closing the player: {e}"),
            }
        }
        self.airplay.update(|s| {
            s.player = None;
            s.mirroring = false;
            s.video = None;
        });
    }

    fn send_state(&self) {
        let (clients, mirroring) = {
            let inner = self.airplay.inner.lock().unwrap();
            (inner.status.clients.clone(), inner.status.mirroring)
        };
        self.stream.event(&json!({
            "type": "state",
            "client": clients.last(),
            "mirroring": mirroring,
        }));
    }

    /// Notices the player showing something else (`tvctl open`, or closed).
    fn check_player(&mut self) {
        if self.last_check.elapsed() < PLAYER_CHECK {
            return;
        }
        self.last_check = Instant::now();
        if let Some(token) = self.player
            && let Err(HostError::Gone) = self.host.player(token, PlayerAction::Status)
        {
            self.player = None;
            self.airplay.update(|s| s.player = None);
        }
    }
}

pub(super) fn run(
    config: &Config,
    dir: &Path,
    airplay: &Airplay,
    host: &dyn Host,
    stop: &dyn Fn() -> bool,
) -> Result<()> {
    let stream = Arc::new(Stream::start()?);
    let (media_tx, media_rx) = mpsc::sync_channel(MEDIA_QUEUE);
    let (events_tx, events_rx) = mpsc::channel();
    let session = Box::new(Session {
        media: media_tx,
        events: Mutex::new(events_tx),
        connections: AtomicI32::new(0),
        last_feedback: Mutex::new(Instant::now()),
    });
    let media_stream = stream.clone();
    let media = std::thread::spawn(move || forward_media(media_rx, media_stream));

    let hw = load_hw_addr(dir);
    let keyfile = dir.join("airplay-key.pem");
    let mut server = Server::start(&config.name, &hw, &keyfile, &session)?;
    log!(
        "airplay: receiver {:?} on port {}",
        config.name,
        server.port
    );
    airplay.update(|s| {
        *s = super::Status {
            running: true,
            port: Some(server.port),
            ..super::Status::default()
        }
    });

    let mut c = Controller {
        host,
        airplay,
        stream: &stream,
        player: None,
        opened: false,
        last_check: Instant::now(),
    };
    while !stop() {
        match events_rx.recv_timeout(TICK) {
            Ok(event) => {
                trace(format_args!("{event:?}"));
                match event {
                    Event::Client(client) => {
                        log!(
                            "airplay: connection from {} ({})",
                            client.name,
                            client.model
                        );
                        airplay.update(|s| {
                            s.clients.retain(|c| c != &client);
                            s.clients.push(client);
                        });
                        c.send_state();
                    }
                    Event::Mirroring(true) => {
                        airplay.update(|s| s.mirroring = true);
                        c.send_state();
                        c.open();
                    }
                    Event::Mirroring(false) => c.end(),
                    // Audio without mirroring (music): show the player too.
                    Event::AudioFormat(ct) if ct != 8 => {
                        c.send_state();
                        c.open();
                    }
                    Event::AudioFormat(_) => {}
                    Event::VideoSize(w, h) => airplay.update(|s| s.video = Some((w, h))),
                    Event::ConnectionClosed { open } => {
                        if open <= 0 {
                            c.end();
                            airplay.update(|s| s.clients.clear());
                        }
                    }
                    Event::ConnectionLost(reason) => {
                        log!("airplay: connection lost (reason {reason}); restarting");
                        c.end();
                        airplay.update(|s| s.clients.clear());
                        server.reset();
                        session.connections.store(0, Ordering::SeqCst);
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => bail!("the AirPlay server stopped"),
        }
        if session.connections.load(Ordering::SeqCst) > 0
            && session.last_feedback.lock().unwrap().elapsed() > FEEDBACK_LIMIT
        {
            log!("airplay: no feedback from the device; dropping the connection");
            c.end();
            airplay.update(|s| s.clients.clear());
            server.reset();
            session.connections.store(0, Ordering::SeqCst);
            *session.last_feedback.lock().unwrap() = Instant::now();
        }
        c.check_player();
    }
    c.end();
    // Stops UxPlay's threads; callbacks may run until it returns, so the
    // session outlives it. Dropping the session then ends the media thread.
    drop(server);
    drop(session);
    let _ = media.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_frames_are_found() {
        assert!(is_key_frame(&[0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3]));
        assert!(is_key_frame(&[0, 0, 1, 0x65, 9]));
        assert!(!is_key_frame(&[0, 0, 0, 1, 0x41, 9, 9]));
        assert!(!is_key_frame(&[]));
    }

    #[test]
    fn hw_addresses_are_local_unicast_and_round_trip() {
        let b = random_hw_addr();
        assert_eq!(b[0] & 0x03, 0x02);
        assert_eq!(parse_hw_addr(&format_hw_addr(&b)), Some(b));
        assert_eq!(parse_hw_addr("zz"), None);
    }

    #[test]
    fn hw_address_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let a = load_hw_addr(dir.path());
        assert_eq!(load_hw_addr(dir.path()), a);
    }
}
