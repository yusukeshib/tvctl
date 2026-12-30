//! Records what the Mac looks like while tvctl receives no multicast, to find
//! out why macOS stops delivering it. One file per outage, next to the server
//! log.

use std::fs::File;
use std::io::Write;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::Result;

/// Records kept; older ones are deleted.
const KEEP: usize = 10;
const PREFIX: &str = "tvctl-ssdp-";
/// A command that takes longer is ended.
const COMMAND_LIMIT: Duration = Duration::from_secs(60);

/// Whether a program other than tvctl receives multicast at the same time: it
/// joins the SSDP group on the address in its argument, sends one packet
/// itself and lists who it received from. Perl comes with macOS.
const OTHER_PROGRAM: &str = r#"
use strict; use Socket;
my $if = inet_aton($ARGV[0]); my $group = inet_aton("239.255.255.250");
socket(my $r, PF_INET, SOCK_DGRAM, 17) or die "socket: $!";
setsockopt($r, SOL_SOCKET, SO_REUSEADDR, 1); setsockopt($r, SOL_SOCKET, 0x200, 1);
bind($r, sockaddr_in(1900, INADDR_ANY)) or die "bind: $!";
setsockopt($r, 0, 12, $group . $if) or die "join: $!";
socket(my $s, PF_INET, SOCK_DGRAM, 17) or die "socket: $!";
setsockopt($s, 0, 9, $if) or die "multicast interface: $!";
defined(send($s, "tvctl-diagnose $$", 0, sockaddr_in(1900, $group))) or print "send: $!\n";
my ($own, %from) = (0); my $end = time + 5;
while (time < $end) {
  my $in = ""; vec($in, fileno($r), 1) = 1;
  next unless select($in, undef, undef, 0.5) > 0;
  my $peer = recv($r, my $msg, 2048, 0) or next;
  if ($msg eq "tvctl-diagnose $$") { $own = 1; next; }
  my ($port, $ip) = sockaddr_in($peer); $from{inet_ntoa($ip)}++;
}
print "own packet received: ", ($own ? "yes" : "no"), "\n";
print "received from $_: $from{$_}\n" for sort keys %from;
"#;

const LOG_PREDICATE: &str = "eventMessage CONTAINS[c] \"tvctl\" \
    OR process == \"nehelper\" OR subsystem == \"com.apple.networkextension\" \
    OR (process == \"kernel\" AND (eventMessage CONTAINS[c] \"necp\" \
    OR eventMessage CONTAINS[c] \"igmp\" OR eventMessage CONTAINS[c] \"multicast\"))";

/// Writes a record in the background; `pid` is the process that receives none.
pub fn record(pid: u32, addrs: Vec<Ipv4Addr>) {
    std::thread::spawn(move || {
        let log = crate::client::log_path();
        let Some(dir) = log.parent() else { return };
        match write_record(dir, pid, &addrs) {
            Ok(path) => log!("cast: recorded the multicast outage in {}", path.display()),
            Err(e) => log!("cast: recording the multicast outage failed: {e:#}"),
        }
        prune(dir);
    });
}

fn write_record(dir: &Path, pid: u32, addrs: &[Ipv4Addr]) -> Result<PathBuf> {
    let now = crate::logging::timestamp().to_string();
    let name: String = now
        .chars()
        .map(|c| if c.is_ascii_digit() { c } else { '-' })
        .collect();
    let path = dir.join(format!("{PREFIX}{name}.txt"));
    let mut file = File::create(&path)?;
    writeln!(
        file,
        "{now} SSDP process {pid} receives no multicast on {addrs:?}"
    )?;
    // First, while the outage lasts.
    for ip in addrs {
        run(
            &mut file,
            "/usr/bin/perl",
            &["-e", OTHER_PROGRAM, &ip.to_string()],
        )?;
    }
    run(&mut file, "/usr/sbin/netstat", &["-gn"])?;
    run(&mut file, "/usr/sbin/netstat", &["-rn", "-f", "inet"])?;
    run(&mut file, "/sbin/ifconfig", &[])?;
    run(
        &mut file,
        "/usr/bin/log",
        &[
            "show",
            "--last",
            "3m",
            "--style",
            "compact",
            "--predicate",
            LOG_PREDICATE,
        ],
    )?;
    Ok(path)
}

/// Appends the command's output to `file`. A command that fails is noted.
fn run(file: &mut File, program: &str, args: &[&str]) -> Result<()> {
    let shown: Vec<&str> = args.iter().copied().filter(|a| !a.contains('\n')).collect();
    writeln!(file, "\n== {program} {}", shown.join(" "))?;
    let child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(file.try_clone()?)
        .stderr(file.try_clone()?)
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) => {
            writeln!(file, "not started: {e}")?;
            return Ok(());
        }
    };
    let deadline = Instant::now() + COMMAND_LIMIT;
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                writeln!(file, "{status}")?;
            }
            return Ok(());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            writeln!(file, "ended after {COMMAND_LIMIT:?}")?;
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Deletes all but the newest `KEEP` records (their names sort by time).
fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut records: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.starts_with(PREFIX) && name.ends_with(".txt")
        })
        .map(|e| e.path())
        .collect();
    records.sort();
    let old = records.len().saturating_sub(KEEP);
    for path in &records[..old] {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_keeps_the_newest_records() {
        let dir = std::env::temp_dir().join(format!("tvctl-prune-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..KEEP + 2 {
            std::fs::write(dir.join(format!("{PREFIX}{i:03}.txt")), "").unwrap();
        }
        std::fs::write(dir.join("tvctl.log"), "").unwrap();
        prune(&dir);
        assert!(!dir.join(format!("{PREFIX}001.txt")).exists());
        assert!(dir.join(format!("{PREFIX}002.txt")).exists());
        assert!(dir.join("tvctl.log").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn commands_are_recorded_also_when_they_fail() {
        let path = std::env::temp_dir().join(format!("tvctl-run-test-{}", std::process::id()));
        let mut file = File::create(&path).unwrap();
        run(
            &mut file,
            "/bin/sh",
            &["-c", "echo out; echo err >&2; exit 3"],
        )
        .unwrap();
        run(&mut file, "/nonexistent", &[]).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        for want in ["out\n", "err\n", "exit status: 3", "not started"] {
            assert!(text.contains(want), "{want:?} in {text}");
        }
        let _ = std::fs::remove_file(&path);
    }
}
