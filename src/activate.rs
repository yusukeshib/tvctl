//! Making an app the active (frontmost) one. macOS shows the mouse cursor an
//! app sets only while that app is active, so the player's Chrome must be
//! active for its fullscreen cursor hiding to work.
//!
//! `NSRunningApplication.activate` and Chrome's own activation (CDP
//! `Page.bringToFront`) are refused since macOS 14 unless the calling app is
//! active, which the server never is. `SetFrontProcessWithOptions` still
//! activates the process.

use anyhow::Result;

/// Activates the app of process `pid`, bringing its front window forward.
pub fn activate(pid: i32) -> Result<()> {
    platform::activate(pid)
}

#[cfg(target_os = "macos")]
mod platform {
    use anyhow::{Result, bail};

    /// `ProcessSerialNumber` (HIServices).
    #[repr(C)]
    struct ProcessSerialNumber {
        high: u32,
        low: u32,
    }

    /// `kSetFrontProcessFrontWindowOnly`: raise only the front window.
    const FRONT_WINDOW_ONLY: u32 = 1;

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn GetProcessForPID(pid: libc::pid_t, psn: *mut ProcessSerialNumber) -> i32;
        fn SetFrontProcessWithOptions(psn: *const ProcessSerialNumber, options: u32) -> i32;
    }

    pub fn activate(pid: i32) -> Result<()> {
        let mut psn = ProcessSerialNumber { high: 0, low: 0 };
        // SAFETY: `psn` is a valid, writable ProcessSerialNumber.
        let status = unsafe { GetProcessForPID(pid, &mut psn) };
        if status != 0 {
            bail!("no app for process {pid} (error {status})");
        }
        // SAFETY: `psn` was filled in by GetProcessForPID.
        let status = unsafe { SetFrontProcessWithOptions(&psn, FRONT_WINDOW_ONLY) };
        if status != 0 {
            bail!("activating process {pid} failed (error {status})");
        }
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    /// Elsewhere, raising the window (`Page.bringToFront`) is all tvctl does.
    pub fn activate(_pid: i32) -> anyhow::Result<()> {
        Ok(())
    }
}
