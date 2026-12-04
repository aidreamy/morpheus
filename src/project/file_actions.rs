//! Filesystem actions shared by the explorers (terminal and desktop).
//!
//! The TUI's right-click menu is only a presentation layer: the operations it
//! exposes - resolving a path relative to the project, registering a path in
//! `.gitignore`, deleting an entry - live here so a second frontend (or a
//! future tool) reuses the same behavior instead of re-implementing it.
//!
//! The functions never touch UI state and never panic on filesystem errors:
//! they return `io::Result` so the caller decides how to surface a failure.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// `path` relative to `root` when it lives below it, otherwise `path` itself.
///
/// The fallback matters because the explorer root can change while a menu is
/// open (`/worktree`): a path outside the current root is still copied, just
/// not shortened.
#[must_use]
pub fn relative_path(root: &Path, path: &Path) -> PathBuf {
    path.strip_prefix(root)
        .map_or_else(|_| path.to_path_buf(), Path::to_path_buf)
}

/// One path as the user would paste it (lossy - paths are not guaranteed to
/// be UTF-8, and a clipboard string must be).
#[must_use]
pub fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Outcome of [`add_to_gitignore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitignoreOutcome {
    /// The entry was appended to the project's `.gitignore`.
    Added,
    /// The exact entry was already present; the file was left untouched.
    AlreadyPresent,
}

/// Append `path` (relative to `project_root`) to the project's `.gitignore`,
/// creating the file when missing.
///
/// Directories are registered with a trailing `/` (git's directory-only
/// syntax), and the path is escaped for gitignore pattern syntax so names
/// containing `#`, `!`, `*`, `?`, `[`, `]` or `\` match literally instead of
/// being read as pattern operators. Entries are compared verbatim (ignoring
/// line endings), so repeated invocations never duplicate a line.
pub fn add_to_gitignore(project_root: &Path, path: &Path) -> io::Result<GitignoreOutcome> {
    let gitignore = project_root.join(".gitignore");
    let entry = gitignore_entry(project_root, path);
    let existing = match fs::read_to_string(&gitignore) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err),
    };
    if existing.lines().any(|line| line.trim_end() == entry) {
        return Ok(GitignoreOutcome::AlreadyPresent);
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(&entry);
    updated.push('\n');
    fs::write(&gitignore, updated)?;
    Ok(GitignoreOutcome::Added)
}

/// The gitignore line for `path`: relative to `project_root`, `/`-separated,
/// escaped and (for directories) suffixed with `/`.
fn gitignore_entry(project_root: &Path, path: &Path) -> String {
    let relative = relative_path(project_root, path);
    let mut entry = relative.to_string_lossy().replace('\\', "/");
    if entry.is_empty() {
        entry.push('/');
    }
    let mut escaped = String::with_capacity(entry.len() + 1);
    for (index, ch) in entry.chars().enumerate() {
        // A leading `#` or `!` would turn the whole line into a comment or a
        // negation, so it must be escaped even though the character is
        // harmless elsewhere.
        let syntax = matches!(ch, '*' | '?' | '[' | ']' | '\\');
        if syntax || (index == 0 && matches!(ch, '#' | '!')) {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    if path.is_dir() && !escaped.ends_with('/') {
        escaped.push('/');
    }
    escaped
}

/// Delete a file, symlink, or directory tree.
///
/// `symlink_metadata` keeps a symlink a LINK: a symlink to a directory is
/// removed with `remove_file`, never followed into its target.
pub fn delete_path(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

#[cfg(test)]
#[path = "file_actions_test.rs"]
mod tests;
