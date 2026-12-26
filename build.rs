use std::path::{Path, PathBuf};

fn main() {
    watch_plugins();
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        build_uxplay();
    }
}

// Rebuild when built-in plugin files change (they are embedded with include_dir!,
// which cargo does not track on its own).
fn watch_plugins() {
    println!("cargo:rerun-if-changed=plugins");
    if let Ok(entries) = std::fs::read_dir("plugins") {
        for entry in entries.flatten() {
            println!("cargo:rerun-if-changed={}", entry.path().display());
            if let Ok(files) = std::fs::read_dir(entry.path()) {
                for f in files.flatten() {
                    println!("cargo:rerun-if-changed={}", f.path().display());
                }
            }
        }
    }
}

/// Homebrew prefix of a formula (`brew --prefix <formula>`), or `None`.
fn brew_prefix(formula: &str) -> Option<PathBuf> {
    let out = std::process::Command::new("brew")
        .args(["--prefix", formula])
        .output()
        .ok()?;
    let p = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    (out.status.success() && p.exists()).then_some(p)
}

/// A dependency's prefix: `$<env>` if set, else its Homebrew prefix.
fn prefix(env: &str, formula: &str) -> PathBuf {
    println!("cargo:rerun-if-env-changed={env}");
    if let Some(p) = std::env::var_os(env) {
        return PathBuf::from(p);
    }
    brew_prefix(formula).unwrap_or_else(|| {
        panic!("{formula} not found: `brew install {formula}` or set {env} to its prefix")
    })
}

fn c_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("reading {}: {e}", dir.display()))
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "c"))
        .collect();
    files.sort();
    files
}

/// The AirPlay receiver library of UxPlay (vendor/uxplay, see its README),
/// linked statically with libplist and OpenSSL's libcrypto like UxPlay's own
/// macOS build, so tvctl does not break when Homebrew upgrades them.
fn build_uxplay() {
    let lib = Path::new("vendor/uxplay/lib");
    println!("cargo:rerun-if-changed=vendor/uxplay");
    let plist = prefix("TVCTL_LIBPLIST_DIR", "libplist");
    let openssl = prefix("TVCTL_OPENSSL_DIR", "openssl@3");

    let mut build = cc::Build::new();
    build
        .include(lib)
        .include(lib.join("playfair"))
        .include(lib.join("llhttp"))
        .include(plist.join("include"))
        .include(openssl.join("include"))
        // Drop an existing connection when a new client connects.
        .define("NOHOLD", None)
        .define("PLIST_210", None)
        .define("PLIST_230", None)
        .opt_level(2)
        .warnings(false);
    for dir in [lib.to_path_buf(), lib.join("playfair"), lib.join("llhttp")] {
        build.files(c_files(&dir));
    }
    build.compile("uxplay");

    // Only the archives go into a directory of their own: next to the dylibs
    // in Homebrew's lib dirs the linker picks the dylibs.
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("static-libs");
    std::fs::create_dir_all(&out).expect("creating OUT_DIR/static-libs");
    for (dir, name) in [
        (plist.join("lib"), "plist-2.0"),
        (openssl.join("lib"), "crypto"),
    ] {
        let file = format!("lib{name}.a");
        let src = dir.join(&file);
        if !src.exists() {
            panic!("{} not found", src.display());
        }
        // Homebrew's archives are read-only and the copy keeps that mode, so a
        // rebuild cannot overwrite the last copy: remove it first.
        let dst = out.join(&file);
        if dst.exists() {
            std::fs::remove_file(&dst)
                .unwrap_or_else(|e| panic!("removing {}: {e}", dst.display()));
        }
        std::fs::copy(&src, &dst).unwrap_or_else(|e| panic!("copying {}: {e}", src.display()));
        println!("cargo:rustc-link-lib=static={name}");
    }
    println!("cargo:rustc-link-search=native={}", out.display());
    // libplist is C++ inside; dns_sd is in libSystem.
    println!("cargo:rustc-link-lib=c++");
}
