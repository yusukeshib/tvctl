//! The macOS login keychain.
//!
//! - Whether this process can use it. Chrome keeps the key it encrypts
//!   cookies with there ("Chrome Safe Storage"); a Chrome that cannot read it
//!   cannot use the saved cookies, and tvctl's logins are lost. Processes
//!   outside the user's login session (for example over SSH) get
//!   `errSecInteractionNotAllowed`.
//! - tvctl's own secrets (WireGuard configs with their private keys), as
//!   generic passwords of the service `tvctl`.

use anyhow::Result;

/// Test hook: pretend the keychain cannot be used.
const UNAVAILABLE_ENV: &str = "TVCTL_TEST_KEYCHAIN_UNAVAILABLE";
/// Test hook: keep secrets as files in this directory instead of the keychain.
const SECRETS_DIR_ENV: &str = "TVCTL_TEST_SECRETS_DIR";
/// The keychain item service of tvctl's secrets.
const SERVICE: &str = "tvctl";

/// Saves (or replaces) the secret `name`.
pub fn set_secret(name: &str, value: &str) -> Result<()> {
    match std::env::var_os(SECRETS_DIR_ENV) {
        Some(dir) => files::set(dir.as_ref(), name, value),
        None => platform::set_secret(name, value),
    }
}

/// The secret `name`, or None when it is not saved.
pub fn secret(name: &str) -> Result<Option<String>> {
    match std::env::var_os(SECRETS_DIR_ENV) {
        Some(dir) => files::get(dir.as_ref(), name),
        None => platform::secret(name),
    }
}

/// Deletes the secret `name` if it is saved.
pub fn delete_secret(name: &str) -> Result<()> {
    match std::env::var_os(SECRETS_DIR_ENV) {
        Some(dir) => files::delete(dir.as_ref(), name),
        None => platform::delete_secret(name),
    }
}

/// Secrets as files with owner-only permissions (tests, and systems without
/// the macOS keychain).
mod files {
    use std::path::Path;

    use anyhow::{Context, Result};

    pub fn set(dir: &Path, name: &str, value: &str) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(name);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut f = options
            .open(&path)
            .with_context(|| format!("writing {}", path.display()))?;
        std::io::Write::write_all(&mut f, value.as_bytes())?;
        Ok(())
    }

    pub fn get(dir: &Path, name: &str) -> Result<Option<String>> {
        match std::fs::read_to_string(dir.join(name)) {
            Ok(s) => Ok(Some(s)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn delete(dir: &Path, name: &str) -> Result<()> {
        match std::fs::remove_file(dir.join(name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}

/// Fails, with the reason, if this process cannot use the login keychain.
pub fn check() -> Result<()> {
    if std::env::var_os(UNAVAILABLE_ENV).is_some() {
        anyhow::bail!(message(&format!("{UNAVAILABLE_ENV} is set")));
    }
    platform::check()
}

fn message(detail: &str) -> String {
    format!(
        "this process cannot use the macOS login keychain ({detail}), so tvctl's Chrome could \
         not use its saved cookies and its logins would be lost. Run tvctl from a terminal on \
         this Mac's own screen"
    )
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::c_void;

    use anyhow::{Context, Result, bail};
    use security_framework::passwords;

    const ERR_ITEM_NOT_FOUND: i32 = -25300;

    pub fn set_secret(name: &str, value: &str) -> Result<()> {
        passwords::set_generic_password(super::SERVICE, name, value.as_bytes())
            .with_context(|| format!("saving {name} in the login keychain"))
    }

    pub fn secret(name: &str) -> Result<Option<String>> {
        match passwords::get_generic_password(super::SERVICE, name) {
            Ok(b) => Ok(Some(
                String::from_utf8(b).with_context(|| format!("{name} in the keychain"))?,
            )),
            Err(e) if e.code() == ERR_ITEM_NOT_FOUND => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {name} from the login keychain")),
        }
    }

    pub fn delete_secret(name: &str) -> Result<()> {
        match passwords::delete_generic_password(super::SERVICE, name) {
            Err(e) if e.code() != ERR_ITEM_NOT_FOUND => {
                Err(e).with_context(|| format!("deleting {name} from the login keychain"))
            }
            _ => Ok(()),
        }
    }

    /// `SecKeychainSettings` (Security framework).
    #[repr(C)]
    struct Settings {
        version: u32,
        lock_on_sleep: u8,
        use_lock_interval: u8,
        lock_interval: u32,
    }

    const SETTINGS_VERS1: u32 = 1;
    const ERR_INTERACTION_NOT_ALLOWED: i32 = -25308;

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SecKeychainCopySettings(keychain: *const c_void, settings: *mut Settings) -> i32;
    }

    /// Reads the default keychain's settings (as `security show-keychain-info`
    /// does), which fails when the keychain cannot be used by this process.
    pub fn check() -> Result<()> {
        let mut settings = Settings {
            version: SETTINGS_VERS1,
            lock_on_sleep: 0,
            use_lock_interval: 0,
            lock_interval: 0,
        };
        // SAFETY: a null keychain means the default keychain; `settings` is a
        // valid, initialized SecKeychainSettings with its version set.
        let status = unsafe { SecKeychainCopySettings(std::ptr::null(), &mut settings) };
        match status {
            0 => Ok(()),
            ERR_INTERACTION_NOT_ALLOWED => bail!(super::message("user interaction is not allowed")),
            s => bail!(super::message(&format!("Security framework error {s}"))),
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use anyhow::Result;

    pub fn check() -> Result<()> {
        Ok(())
    }

    fn dir() -> std::path::PathBuf {
        crate::auth::data_dir().join("secrets")
    }

    pub fn set_secret(name: &str, value: &str) -> Result<()> {
        super::files::set(&dir(), name, value)
    }

    pub fn secret(name: &str) -> Result<Option<String>> {
        super::files::get(&dir(), name)
    }

    pub fn delete_secret(name: &str) -> Result<()> {
        super::files::delete(&dir(), name)
    }
}
