//! Talking to the server over its Unix socket, and starting/stopping it.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::protocol::{Request, Response};

/// Socket path; override with `TVCTL_SOCKET`.
pub fn socket_path() -> PathBuf {
    std::env::var_os("TVCTL_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("tvctl.sock"))
}

/// Server log path (next to the socket).
pub fn log_path() -> PathBuf {
    socket_path().with_extension("log")
}

fn connect() -> std::io::Result<UnixStream> {
    UnixStream::connect(socket_path())
}

pub fn is_running() -> bool {
    connect().is_ok()
}

/// Sends a request and returns the result value, turning server errors into `Err`.
pub fn send(req: &Request) -> Result<Value> {
    send_to(&socket_path(), req)
}

fn send_to(socket: &Path, req: &Request) -> Result<Value> {
    let stream = UnixStream::connect(socket)
        .map_err(|_| anyhow!("tvctl server is not running (start it with `tvctl server up`)"))?;
    exchange(stream, req)
}

fn exchange(stream: UnixStream, req: &Request) -> Result<Value> {
    let mut writer = stream.try_clone()?;
    serde_json::to_writer(&mut writer, req)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .context("reading server response")?;
    if line.is_empty() {
        bail!("server closed the connection without a response");
    }
    let resp: Response = serde_json::from_str(&line).context("parsing server response")?;
    if resp.ok {
        Ok(resp.result.unwrap_or(Value::Null))
    } else {
        Err(anyhow!(
            resp.error.unwrap_or_else(|| "unknown error".into())
        ))
    }
}

/// `server up`: starts the server unless it is running. Only `server up` and
/// `server down` start and stop it; other commands fail without a server.
/// It refuses to start one that cannot use the login keychain (its Chrome would
/// lose tvctl's logins). With casting on, it waits for the cast receiver; if the
/// receiver cannot start, the server keeps running without it (it retries in
/// the background), and the result carries `cast_error` and a warning goes to
/// stderr, so a casting problem never takes the player down with it.
pub fn server_up() -> Result<Value> {
    let already_running = is_running();
    if !already_running {
        // The server inherits this process's session, so it would fail the same way.
        crate::keychain::check()?;
        start()?;
    }
    let cast = wait_for_cast();
    let mut info = send(&Request::Ping)?;
    info["already_running"] = json!(already_running);
    if let Err(e) = cast {
        let msg = format!("{e:#}");
        eprintln!("warning: {msg}; the server runs without casting and keeps retrying");
        info["cast_error"] = json!(msg);
    }
    Ok(info)
}

/// Starts the server in the background and waits until it accepts connections.
fn start() -> Result<()> {
    let _ = std::fs::remove_file(socket_path());
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path())
        .context("opening server log")?;
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg("__serve");
    // The server outlives the directory it was started from (often a
    // workspace that is deleted later). Chrome, which it starts, fails to
    // hand a URL to its running instance from a deleted directory (exit 21),
    // so the server runs from `/`; relative paths in its environment are
    // resolved here, against the directory they were meant for.
    let cwd = std::env::current_dir().context("reading the current directory")?;
    cmd.current_dir("/")
        .envs(absolute_path_env(&cwd, |name| std::env::var_os(name)));
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .process_group(0)
        .spawn()
        .context("spawning server")?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if is_running() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("server did not start; see {}", log_path().display())
}

/// Environment variables holding paths that the server reads.
const PATH_ENV: &[&str] = &[
    "TVCTL_SOCKET",
    "TVCTL_DATA_DIR",
    "TVCTL_PLUGIN_DIR",
    "TVCTL_CHROME",
    "TVCTL_TEST_SECRETS_DIR",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "HOME",
];

/// The path variables of [`PATH_ENV`] that are relative, made absolute
/// against `cwd`. A bare `TVCTL_CHROME` (no `/`) is a command looked up in
/// `PATH` and stays as it is.
fn absolute_path_env(
    cwd: &Path,
    get: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Vec<(&'static str, PathBuf)> {
    PATH_ENV
        .iter()
        .filter_map(|&name| {
            let value = PathBuf::from(get(name)?);
            if value.as_os_str().is_empty() || value.is_absolute() {
                return None;
            }
            if name == "TVCTL_CHROME" && value.components().count() == 1 {
                return None;
            }
            Some((name, cwd.join(value)))
        })
        .collect()
}

/// How long `server up` waits for the cast receiver (it signs in to YouTube first).
const CAST_START_TIMEOUT: Duration = Duration::from_secs(30);

/// Waits until the running server's cast receiver runs, if casting is on. Fails
/// if the receiver reports an error or does not start in time.
fn wait_for_cast() -> Result<()> {
    let deadline = Instant::now() + CAST_START_TIMEOUT;
    loop {
        let status = send(&Request::CastStatus)?;
        if status["enabled"] != json!(true) {
            return Ok(());
        }
        cast_error(&status)?;
        if status["running"] == json!(true) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!(
                "the cast receiver did not start within {} seconds; see {}",
                CAST_START_TIMEOUT.as_secs(),
                log_path().display()
            );
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Fails with the error a cast status reports, if any.
fn cast_error(status: &Value) -> Result<()> {
    match status["error"].as_str() {
        Some(e) => bail!("the cast receiver could not start: {e}"),
        None => Ok(()),
    }
}

pub fn server_down() -> Result<Value> {
    if !is_running() {
        return Ok(json!({ "running": false, "was_running": false }));
    }
    send(&Request::Shutdown)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && is_running() {
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(json!({ "running": is_running(), "was_running": true }))
}

/// `duck on/off`: saves the settings and applies them to a running server.
pub fn duck_set(config: crate::duck::Config) -> Result<Value> {
    crate::duck::save(&config)?;
    if is_running() {
        send(&Request::Duck { config })
    } else {
        Ok(crate::duck::offline_status(&config))
    }
}

pub fn duck_status() -> Result<Value> {
    if is_running() {
        send(&Request::DuckStatus)
    } else {
        Ok(crate::duck::offline_status(&crate::duck::load()))
    }
}

pub fn duck_apps() -> Result<Value> {
    if is_running() {
        send(&Request::DuckApps)
    } else {
        Ok(crate::duck::apps(None))
    }
}

/// `cast on/off`: saves the settings and applies them to a running server (a
/// server started later reads them).
pub fn cast_set(config: crate::cast::Config) -> Result<Value> {
    crate::cast::save(&config)?;
    if is_running() {
        let status = send(&Request::Cast { config })?;
        cast_error(&status)?;
        Ok(status)
    } else {
        Ok(crate::cast::offline_status(&config))
    }
}

pub fn cast_status() -> Result<Value> {
    if is_running() {
        send(&Request::CastStatus)
    } else {
        Ok(crate::cast::offline_status(&crate::cast::load()))
    }
}

pub fn cast_code() -> Result<Value> {
    if !crate::cast::load().enabled {
        bail!("casting is off; run `tvctl cast on` first");
    }
    send(&Request::CastCode)
}

/// `airplay on/off`: saves the settings and applies them to a running server
/// (a server started later reads them).
pub fn airplay_set(config: crate::airplay::Config) -> Result<Value> {
    crate::airplay::save(&config)?;
    if is_running() {
        let status = send(&Request::Airplay { config })?;
        if let Some(e) = status["error"].as_str() {
            bail!("the AirPlay receiver could not start: {e}");
        }
        Ok(status)
    } else {
        Ok(crate::airplay::offline_status(&config))
    }
}

pub fn airplay_status() -> Result<Value> {
    if is_running() {
        send(&Request::AirplayStatus)
    } else {
        Ok(crate::airplay::offline_status(&crate::airplay::load()))
    }
}

/// `proxy set/remove`: saves the settings and applies them to a running server.
/// WireGuard configs of regions that no longer use them leave the keychain.
pub fn proxy_set(config: crate::proxy::Config) -> Result<Value> {
    let old = crate::proxy::load();
    crate::proxy::save(&config)?;
    for (region, p) in &old.regions {
        if p.wireguard().is_some()
            && config
                .regions
                .get(region)
                .and_then(|p| p.wireguard())
                .is_none()
        {
            crate::keychain::delete_secret(&crate::proxy::secret_name(region))?;
        }
    }
    if is_running() {
        send(&Request::Proxy { config })
    } else {
        proxy_offline_status(&config)
    }
}

/// `proxy import`: checks the WireGuard config, keeps it in the keychain and
/// makes it the region's proxy, on the region's previous port if it had one.
pub fn proxy_import(region: &str, file: &std::path::Path) -> Result<Value> {
    use crate::proxy::{Proxy, WireGuard};
    let text =
        std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    crate::wireguard::Conf::parse(&text)
        .with_context(|| format!("{} is not a usable WireGuard config", file.display()))?;
    let mut config = crate::proxy::load();
    let port = match config.regions.get(region).and_then(Proxy::wireguard) {
        Some(w) => w.port,
        None => std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port(),
    };
    crate::keychain::set_secret(&crate::proxy::secret_name(region), &text)?;
    config.regions.insert(
        region.to_string(),
        Proxy::WireGuard {
            wireguard: WireGuard {
                port,
                id: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(1),
            },
        },
    );
    proxy_set(config)
}

pub fn proxy_status() -> Result<Value> {
    if is_running() {
        send(&Request::ProxyStatus)
    } else {
        proxy_offline_status(&crate::proxy::load())
    }
}

fn proxy_offline_status(config: &crate::proxy::Config) -> Result<Value> {
    let registry = crate::plugin::Registry::load()?;
    let mut v = crate::proxy::status(registry.plugins(), config);
    v["server_running"] = json!(false);
    for (region, p) in &config.regions {
        if p.wireguard().is_some() {
            let r = &mut v["regions"][region];
            r["reachable"] = json!(false);
            r["error"] = json!("the WireGuard tunnel runs in the tvctl server: `tvctl server up`");
        }
    }
    Ok(v)
}

pub fn server_status() -> Result<Value> {
    if is_running() {
        let mut info = send(&Request::Ping)?;
        info["running"] = json!(true);
        Ok(info)
    } else {
        Ok(json!({ "running": false, "socket": socket_path() }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    /// One-shot fake server: checks the request line and answers with `reply`.
    fn serve_once(
        reply: &'static str,
    ) -> (tempfile::TempDir, PathBuf, std::thread::JoinHandle<String>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let mut stream = stream;
            stream.write_all(reply.as_bytes()).unwrap();
            line
        });
        (dir, path, handle)
    }

    #[test]
    fn ok_response() {
        let (_d, path, h) = serve_once("{\"ok\":true,\"result\":{\"x\":1}}\n");
        let v = send_to(&path, &Request::Close).unwrap();
        assert_eq!(v["x"], 1);
        assert_eq!(h.join().unwrap().trim(), "{\"cmd\":\"close\"}");
    }

    #[test]
    fn error_response() {
        let (_d, path, _h) = serve_once("{\"ok\":false,\"error\":\"nope\"}\n");
        assert_eq!(
            send_to(&path, &Request::Ping).unwrap_err().to_string(),
            "nope"
        );
    }

    #[test]
    fn empty_and_garbage_responses() {
        let (_d, path, _h) = serve_once("");
        assert!(
            send_to(&path, &Request::Ping)
                .unwrap_err()
                .to_string()
                .contains("without a response")
        );
        let (_d, path, _h) = serve_once("garbage\n");
        assert!(
            send_to(&path, &Request::Ping)
                .unwrap_err()
                .to_string()
                .contains("parsing")
        );
    }

    #[test]
    fn relative_path_env_is_made_absolute() {
        let env = |name: &str| {
            match name {
                "TVCTL_SOCKET" => Some("run/t.sock"),
                "TVCTL_DATA_DIR" => Some("/abs/data"),
                "TVCTL_CHROME" => Some("chromium"),
                "XDG_CONFIG_HOME" => Some(""),
                "HOME" => Some("/Users/me"),
                _ => None,
            }
            .map(Into::into)
        };
        assert_eq!(
            absolute_path_env(Path::new("/work"), env),
            vec![("TVCTL_SOCKET", PathBuf::from("/work/run/t.sock"))]
        );
        let chrome = |name: &str| (name == "TVCTL_CHROME").then(|| "bin/chrome".into());
        assert_eq!(
            absolute_path_env(Path::new("/work"), chrome),
            vec![("TVCTL_CHROME", PathBuf::from("/work/bin/chrome"))]
        );
    }

    #[test]
    fn no_server() {
        let e = send_to(Path::new("/nonexistent/tvctl.sock"), &Request::Ping).unwrap_err();
        assert!(e.to_string().contains("server up"), "{e}");
    }
}
