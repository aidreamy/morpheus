use std::path::{Path, PathBuf};

/// What `/wallpaper` asked for after parsing its argument tail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// An empty argument or a request to reset the wallpaper.
    Default,
    /// `off` (or `none` / `clear`): remove the wallpaper.
    Off,
    /// A file path plus an optional offset from the centered position.
    Load {
        path: PathBuf,
        offset: Option<(i32, i32)>,
    },
}

/// Parse the text after `/wallpaper`. Paths with spaces must be quoted:
/// `/wallpaper "my art.png" 4,-2`. A relative path resolves against `base`
/// (the session's working directory); `~/` expands to the home directory.
pub fn parse_request(tail: &str, base: &Path) -> Result<Request, String> {
    let tail = tail.trim();
    if tail.is_empty() || matches!(tail.to_ascii_lowercase().as_str(), "default" | "reset") {
        return Ok(Request::Default);
    }
    if matches!(
        tail.to_ascii_lowercase().as_str(),
        "off" | "none" | "clear" | "rm"
    ) {
        return Ok(Request::Off);
    }
    let (raw_path, rest) = split_path(tail)?;
    if raw_path.is_empty() {
        return Err("missing image path".into());
    }
    let offset = if rest.trim().is_empty() {
        None
    } else {
        Some(parse_offset(rest.trim())?)
    };
    let expanded = expand_location(raw_path);
    let path = if expanded.is_absolute() {
        expanded
    } else {
        base.join(expanded)
    };
    Ok(Request::Load { path, offset })
}

/// Resolve the location forms the prompt's image paste accepts: `~/`, a bare
/// `~`, and `file://` URIs, so `/wallpaper file:///image.png` means what
/// pasting the same location into an ordinary prompt means.
fn expand_location(location: &str) -> PathBuf {
    if let Some(rest) = location.strip_prefix("file://") {
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        let path = if rest.starts_with('/') {
            rest.to_string()
        } else {
            format!("/{rest}")
        };
        return expand_home(&path);
    }
    expand_home(location)
}

/// Split the leading path token (quoted or up to whitespace) from the rest.
fn split_path(tail: &str) -> Result<(&str, &str), String> {
    if let Some(quoted) = tail.strip_prefix('"') {
        let Some(end) = quoted.find('"') else {
            return Err("unterminated quoted path".into());
        };
        return Ok((&quoted[..end], &quoted[end + 1..]));
    }
    match tail.find(char::is_whitespace) {
        Some(index) => Ok((&tail[..index], &tail[index..])),
        None => Ok((tail, "")),
    }
}

fn parse_offset(text: &str) -> Result<(i32, i32), String> {
    let parts: Vec<&str> = text
        .split(|ch: char| ch == ',' || ch.is_whitespace())
        .filter(|part| !part.is_empty())
        .collect();
    if parts.len() != 2 {
        return Err("offset must be `x,y`, e.g. `10,-3`".into());
    }
    let parse = |value: &str| {
        value
            .parse::<i32>()
            .map_err(|_| format!("`{value}` is not a whole number"))
    };
    Ok((parse(parts[0])?, parse(parts[1])?))
}

fn expand_home(path: &str) -> PathBuf {
    if path == "~" {
        return home_dir().unwrap_or_else(|| PathBuf::from(path));
    }
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = home_dir()
    {
        return home.join(rest);
    }
    PathBuf::from(path)
}

fn home_dir() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf())
}
