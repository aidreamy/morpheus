//! Working-directory overrides for agent PANES (the `/cwd` command).
//!
//! A pane's working directory normally resolves from its `/worktree` pin or,
//! without one, from the session's startup directory. `/cwd` adds a third,
//! more direct binding: any existing directory on the machine, with no git
//! checkout involved. It is deliberately pane-scoped - the main agent has no
//! such command - so `agents_call`-style cooperation keeps its own rules and
//! a pane can work in a completely unrelated tree.
//!
//! This module only owns the GRAMMAR and the filesystem checks; each
//! interface stores the resulting path in the place its panes already
//! persist pin state (the TUI on the pane ref, the desktop on the pane
//! entity, WhatsApp on the chat's state file).

use std::path::{Path, PathBuf};

/// The usage line shared by every surface (help screens, refusals).
pub const USAGE: &str = "Usage: /cwd <path> - or `/cwd reset`, `/cwd`";

/// What a `/cwd` argument tail asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CwdCommand {
    /// No arguments: report the pane's current working directory.
    Show,
    /// `reset` (also `off`/`exit`): drop the override and fall back to the
    /// pane's worktree or the session directory.
    Reset,
    /// A path, kept as typed (quotes included) until [`resolve`] runs.
    Set(String),
}

/// Parse the argument tail of `/cwd`. An empty tail is a report, never a
/// guess at a path.
#[must_use]
pub fn parse_command(tail: Option<&str>) -> CwdCommand {
    let Some(tail) = tail.map(str::trim).filter(|tail| !tail.is_empty()) else {
        return CwdCommand::Show;
    };
    if matches!(
        tail.to_ascii_lowercase().as_str(),
        "reset" | "off" | "exit"
    ) {
        return CwdCommand::Reset;
    }
    CwdCommand::Set(tail.to_string())
}

/// Resolve a typed path against the pane's current working directory.
///
/// Supports `~`/`~/...` and paths wrapped in single or double quotes (so a
/// directory with spaces is one argument). A relative path is joined onto
/// `base` - the directory the pane works in right now - which is what a user
/// reading the pane footer expects. The result must be an existing
/// directory; it is canonicalized so equal directories compare equal.
///
/// # Errors
///
/// Returns a user-facing message when the path cannot be expanded, does not
/// exist, or is not a directory.
pub fn resolve(raw: &str, base: &Path) -> Result<PathBuf, String> {
    let raw = raw.trim().trim_matches(|c| c == '"' || c == '\'');
    if raw.is_empty() {
        return Err(USAGE.to_string());
    }
    let expanded = expand_home(raw)?;
    let candidate = if expanded.is_absolute() {
        expanded
    } else {
        base.join(expanded)
    };
    let canonical = std::fs::canonicalize(&candidate).map_err(|error| {
        format!(
            "`{}` is not reachable: {error}",
            candidate.display()
        )
    })?;
    if !canonical.is_dir() {
        return Err(format!("{} is not a directory.", canonical.display()));
    }
    Ok(canonical)
}

/// `~` and `~/x` expand to the user's home directory. Anything else
/// (`~other/x`) is left untouched - a literal path that `canonicalize` will
/// refuse if it does not exist.
fn expand_home(raw: &str) -> Result<PathBuf, String> {
    let Some(rest) = raw.strip_prefix('~') else {
        return Ok(PathBuf::from(raw));
    };
    if !rest.is_empty() && !rest.starts_with('/') && !rest.starts_with('\\') {
        return Ok(PathBuf::from(raw));
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .ok_or_else(|| "Cannot resolve `~`: the home directory is unknown.".to_string())?;
    let rest = rest.trim_start_matches(['/', '\\']);
    Ok(PathBuf::from(home).join(rest))
}

/// A short, human-readable form of `path`: `~/...` under the home directory,
/// the full path otherwise. Used by the footer badges and toasts.
#[must_use]
pub fn display(path: &Path) -> String {
    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        && let Ok(rest) = path.strip_prefix(&home)
    {
        if rest.as_os_str().is_empty() {
            return "~".to_string();
        }
        return format!("~/{}", rest.display());
    }
    path.display().to_string()
}

/// The last component of `path`, for compact badges where the full path does
/// not fit (`repo/` renders as `repo`).
#[must_use]
pub fn label(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_tail_reports_and_reset_spellings_clear() {
        assert_eq!(parse_command(None), CwdCommand::Show);
        assert_eq!(parse_command(Some("   ")), CwdCommand::Show);
        for spelling in ["reset", "RESET", "off", "exit"] {
            assert_eq!(
                parse_command(Some(spelling)),
                CwdCommand::Reset,
                "{spelling}"
            );
        }
    }

    #[test]
    fn a_path_is_kept_until_resolved() {
        assert_eq!(
            parse_command(Some(" /tmp/../tmp ")),
            CwdCommand::Set("/tmp/../tmp".to_string())
        );
    }

    #[test]
    fn relative_paths_join_the_base_and_are_canonicalized() {
        let dir = tempfile::tempdir().unwrap();
        let child = dir.path().join("nested");
        std::fs::create_dir(&child).unwrap();

        let resolved = resolve("nested", dir.path()).unwrap();
        assert_eq!(resolved, std::fs::canonicalize(&child).unwrap());
    }

    #[test]
    fn quotes_allow_directories_with_spaces() {
        let dir = tempfile::tempdir().unwrap();
        let spaced = dir.path().join("my project");
        std::fs::create_dir(&spaced).unwrap();

        let quoted = format!("\"{}\"", spaced.display());
        assert_eq!(resolve(&quoted, dir.path()).unwrap(), resolve(&spaced.to_string_lossy(), dir.path()).unwrap());
    }

    #[test]
    fn a_missing_path_and_a_file_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let message = resolve("does-not-exist", dir.path()).unwrap_err();
        assert!(message.contains("not reachable"), "{message}");

        let file = dir.path().join("file.txt");
        std::fs::write(&file, b"x").unwrap();
        let message = resolve(&file.to_string_lossy(), dir.path()).unwrap_err();
        assert!(message.contains("not a directory"), "{message}");
    }

    #[test]
    fn home_is_expanded() {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
        let Some(home) = home else {
            return;
        };
        let home = PathBuf::from(home);
        assert_eq!(
            expand_home("~").unwrap(),
            home,
            "a bare tilde is the home directory"
        );
        assert_eq!(expand_home("~/x").unwrap(), home.join("x"));
        assert_eq!(
            expand_home("~other/x").unwrap(),
            PathBuf::from("~other/x"),
            "another user's home is not guessed"
        );
    }

    #[test]
    fn labels_fall_back_to_the_whole_path() {
        assert_eq!(label(Path::new("/tmp/project")), "project");
        assert_eq!(label(Path::new("/")), "/");
    }
}
