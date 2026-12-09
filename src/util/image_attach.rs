//! Shared loader for image locations pasted into a prompt.
//!
//! A pasted text that is a local file path or an http(s) URL pointing to an
//! image is attached to the draft instead of being inserted as text. Both the
//! TUI prompt and the desktop (GPUI) prompt use this so the accepted location
//! forms stay identical.

/// Try to read image bytes from a pasted text that is either a local file
/// path or an http(s) URL. Returns `None` when the text is not an image
/// location or cannot be decoded. Caps the payload at ~5 MB.
pub fn try_load_image(text: &str) -> Option<(Vec<u8>, String)> {
    const MAX_BYTES: usize = 5 * 1024 * 1024;
    let t = text.trim().trim_matches('"').trim_matches('\'').trim();
    if t.is_empty() || t.contains('\n') {
        return None;
    }
    // Normalize a few common location forms into a filesystem path:
    // `file://` URLs, `~/` (and a bare `~`), and bare relative paths.
    let mut loc = t.to_string();
    if let Some(rest) = loc.strip_prefix("file://") {
        // `file:///abs/path` -> `/abs/path`; `file://host/path` -> `/path`.
        let rest = rest.trim_start_matches('/');
        if let Some(stripped) = rest.strip_prefix("localhost/") {
            loc = format!("/{stripped}");
        } else {
            // Re-add the leading slash for absolute paths.
            loc = format!("/{rest}");
        }
    }
    if loc == "~" {
        if let Ok(home) = std::env::var("HOME") {
            loc = home;
        }
    } else if let Some(rest) = loc.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        loc = format!("{home}/{rest}");
    }
    // Local file path.
    let path = std::path::Path::new(&loc);
    let path = if path.is_file() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        let joined = cwd.join(&loc);
        if joined.is_file() {
            joined
        } else {
            path.to_path_buf()
        }
    } else {
        path.to_path_buf()
    };
    if path.is_file() {
        let bytes = std::fs::read(&path).ok()?;
        if bytes.len() > MAX_BYTES || image::load_from_memory(&bytes).is_err() {
            return None;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("image")
            .to_string();
        return Some((bytes, name));
    }
    // Remote URL.
    if t.starts_with("http://") || t.starts_with("https://") {
        let resp = reqwest::blocking::get(t).ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let bytes = resp.bytes().ok()?.to_vec();
        if bytes.len() > MAX_BYTES || image::load_from_memory(&bytes).is_err() {
            return None;
        }
        // Derive a display name from the URL tail.
        let name = t
            .rsplit('/')
            .next()
            .unwrap_or("image")
            .split('?')
            .next()
            .unwrap_or("image")
            .to_string();
        let name = if name.is_empty() {
            "image".to_string()
        } else {
            name
        };
        return Some((bytes, name));
    }
    None
}
