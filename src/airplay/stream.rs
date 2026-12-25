//! The local web server the player page comes from: `GET /` serves the page
//! (`player.html`), `/stream` is a WebSocket with the mirrored media.
//!
//! Binary messages: `kind: u8`, `time: f64 LE` (presentation time, ms since
//! 1970 on this Mac's clock), then the payload. Kind 1 is video: `key: u8`
//! and one H.264 access unit (Annex-B). Kind 2 is audio: interleaved stereo
//! f32 LE samples at 44.1 kHz. Text messages are JSON events with a `type`:
//! `state` (who is connected), `volume` (the sender's volume) and `flush`.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;
use tungstenite::{Message, WebSocket};

const PAGE: &str = include_str!("player.html");
/// Host name of the page; Chrome resolves `*.localhost` to this Mac and
/// treats it as a secure context (needed for WebCodecs and AudioWorklet).
pub const HOST: &str = "airplay.localhost";
/// Frames kept since the last key frame, for a page that connects mid-stream.
const MAX_GOP_FRAMES: usize = 900;

pub const KIND_VIDEO: u8 = 1;
pub const KIND_AUDIO: u8 = 2;

struct Shared {
    client: Option<WebSocket<TcpStream>>,
    /// The last key frame and the frames after it (encoded messages).
    gop: Vec<Vec<u8>>,
    /// The last event of each kept type, sent first to a new page.
    kept: BTreeMap<String, String>,
}

/// Events that describe the current state (rather than a moment).
const KEPT_EVENTS: [&str; 2] = ["state", "volume"];

pub struct Stream {
    port: u16,
    shared: Arc<Mutex<Shared>>,
}

fn encode(kind: u8, time_ms: f64, prefix: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(9 + prefix.len() + payload.len());
    m.push(kind);
    m.extend_from_slice(&time_ms.to_le_bytes());
    m.extend_from_slice(prefix);
    m.extend_from_slice(payload);
    m
}

impl Stream {
    /// Starts serving on a free port of 127.0.0.1.
    pub fn start() -> Result<Stream> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).context("binding the player page")?;
        let port = listener.local_addr()?.port();
        let shared = Arc::new(Mutex::new(Shared {
            client: None,
            gop: Vec::new(),
            kept: BTreeMap::new(),
        }));
        let accept_shared = shared.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let shared = accept_shared.clone();
                std::thread::spawn(move || {
                    if let Err(e) = serve(conn, &shared) {
                        super::trace(format_args!("page connection: {e:#}"));
                    }
                });
            }
        });
        Ok(Stream { port, shared })
    }

    pub fn url(&self) -> String {
        format!("http://{HOST}:{}/", self.port)
    }

    #[cfg(test)]
    pub fn port(&self) -> u16 {
        self.port
    }

    fn send(shared: &mut Shared, msg: Message) {
        if let Some(ws) = shared.client.as_mut()
            && ws.send(msg).is_err()
        {
            shared.client = None;
        }
    }

    pub fn video(&self, time_ms: f64, key: bool, data: &[u8]) {
        let m = encode(KIND_VIDEO, time_ms, &[key as u8], data);
        let mut s = self.shared.lock().unwrap();
        if key || s.gop.len() >= MAX_GOP_FRAMES {
            s.gop.clear();
        }
        if key || !s.gop.is_empty() {
            s.gop.push(m.clone());
        }
        Self::send(&mut s, Message::binary(m));
    }

    pub fn audio(&self, time_ms: f64, samples: &[f32]) {
        let mut bytes = Vec::with_capacity(samples.len() * 4);
        for x in samples {
            bytes.extend_from_slice(&x.to_le_bytes());
        }
        let m = encode(KIND_AUDIO, time_ms, &[], &bytes);
        Self::send(&mut self.shared.lock().unwrap(), Message::binary(m));
    }

    /// Sends an event; `state` and `volume` events are also kept for pages
    /// that connect later.
    pub fn event(&self, event: &Value) {
        let text = event.to_string();
        let mut s = self.shared.lock().unwrap();
        if let Some(kind) = event["type"].as_str()
            && KEPT_EVENTS.contains(&kind)
        {
            s.kept.insert(kind.to_string(), text.clone());
        }
        Self::send(&mut s, Message::text(text));
    }

    /// Forgets the kept frames and events (the session ended).
    pub fn clear(&self) {
        let mut s = self.shared.lock().unwrap();
        s.gop.clear();
        s.kept.clear();
    }
}

fn serve(mut conn: TcpStream, shared: &Mutex<Shared>) -> Result<()> {
    conn.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut head = [0u8; 4096];
    let n = conn.peek(&mut head)?;
    let request = String::from_utf8_lossy(&head[..n]).to_ascii_lowercase();
    if request.starts_with("get /stream") && request.contains("upgrade: websocket") {
        conn.set_read_timeout(None)?;
        conn.set_nodelay(true)?;
        // A page that stops reading is dropped instead of stalling the stream.
        conn.set_write_timeout(Some(Duration::from_secs(2)))?;
        let mut ws = tungstenite::accept(conn).context("WebSocket handshake")?;
        let mut s = shared.lock().unwrap();
        // The newest page gets the stream: replay the state and the frames
        // since the last key frame so it can start decoding at once.
        for text in s.kept.values().cloned().collect::<Vec<_>>() {
            ws.send(Message::text(text))?;
        }
        for m in s.gop.clone() {
            ws.send(Message::binary(m))?;
        }
        if let Some(mut old) = s.client.replace(ws) {
            let _ = old.close(None);
        }
        return Ok(());
    }
    // Plain HTTP: read the request, answer with the page (or 404).
    let mut buf = vec![0u8; n];
    conn.read_exact(&mut buf)?;
    let (status, body, kind) = if request.starts_with("get / ") || request.starts_with("get /?") {
        ("200 OK", PAGE, "text/html; charset=utf-8")
    } else {
        ("404 Not Found", "not found", "text/plain")
    };
    write!(
        conn,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_carry_kind_time_and_payload() {
        let m = encode(KIND_VIDEO, 1.5, &[1], &[9, 8]);
        assert_eq!(m[0], KIND_VIDEO);
        assert_eq!(f64::from_le_bytes(m[1..9].try_into().unwrap()), 1.5);
        assert_eq!(&m[9..], &[1, 9, 8]);
    }

    #[test]
    fn serves_the_page() {
        let stream = Stream::start().unwrap();
        let mut c = TcpStream::connect(("127.0.0.1", stream.port())).unwrap();
        c.write_all(b"GET / HTTP/1.1\r\nHost: airplay.localhost\r\n\r\n")
            .unwrap();
        let mut out = String::new();
        c.read_to_string(&mut out).unwrap();
        assert!(out.starts_with("HTTP/1.1 200 OK"), "{out}");
        assert!(out.contains("<canvas"));
    }
}
