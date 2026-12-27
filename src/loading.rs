//! Loading cover: a spinner in the player window from the moment something is
//! opened until it plays, including the wait for a region's VPN tunnel, when
//! there is no page to show yet.

/// Installed in every player page; shows the cover as the page starts.
pub const PAGE_SCRIPT: &str = include_str!("loading.js");
/// Removes the cover.
pub const HIDE_SCRIPT: &str = "if (window.__tvctlLoading) window.__tvctlLoading.hide();";

/// What the wait is for.
#[derive(Clone, Copy)]
pub enum Wait {
    Vpn,
    Page,
}

/// Shows the cover over what the page has now.
pub fn show_script(wait: Wait) -> String {
    let kind = match wait {
        Wait::Vpn => "connecting",
        Wait::Page => "loading",
    };
    format!("{PAGE_SCRIPT}\nwindow.__tvctlLoading.show({kind:?}, false);")
}

/// A page with only the cover, for a window that has nothing to load yet.
pub fn page_url() -> String {
    use base64::Engine;
    let html = "<!doctype html><meta charset=utf-8><title>tvctl</title>\
                <style>html{background:#000}</style>";
    format!(
        "data:text/html;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(html)
    )
}
