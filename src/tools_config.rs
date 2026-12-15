//! Persistence and catalog for tool controls shared by the TUI and GUI.

use std::{collections::HashSet, io, path::Path};

use aiface::connector::ToolCallMode;

use crate::setup::Setup;

const PROJECT_FILE: &str = ".morpheus-tools.json";

#[derive(serde::Deserialize, serde::Serialize)]
struct ProjectTools {
    #[serde(default)]
    disabled: Vec<String>,
}

#[must_use]
pub fn load_tool_call_mode(setup: &Setup) -> ToolCallMode {
    match setup.tools.tool_call_mode.as_str() {
        "inline" => ToolCallMode::Inline,
        _ => ToolCallMode::Native,
    }
}

pub fn save_tool_call_mode(setup: &mut Setup, mode: ToolCallMode) -> bool {
    setup.tools.tool_call_mode = match mode {
        ToolCallMode::Native => "native",
        ToolCallMode::Inline => "inline",
    }
    .into();
    setup.save()
}

pub fn load_disabled_tools(setup: &Setup, cwd: &str, global: bool) -> HashSet<String> {
    try_load_disabled_tools(setup, cwd, global).unwrap_or_default()
}

/// Fallible variant of [`load_disabled_tools`].
///
/// A missing project file still falls back to the global blocklist (the
/// migration contract). Any OTHER read failure is reported so callers that
/// are about to WRITE the set can abort instead of clobbering a file they
/// could not read (permissions, a directory in place of the file, I/O
/// errors).
pub fn try_load_disabled_tools(
    setup: &Setup,
    cwd: &str,
    global: bool,
) -> io::Result<HashSet<String>> {
    if global {
        return Ok(setup.tools.disabled.iter().cloned().collect());
    }
    match try_load_project_tools(cwd)? {
        Some(disabled) => Ok(disabled),
        None => Ok(setup.tools.disabled.iter().cloned().collect()),
    }
}

/// The disabled set stored in `<cwd>/.morpheus-tools.json`, or `None` when
/// the file does not exist. Other read failures are returned so a caller
/// about to write the set can abort instead of clobbering it.
pub fn try_load_project_tools(cwd: &str) -> io::Result<Option<HashSet<String>>> {
    match std::fs::read_to_string(Path::new(cwd).join(PROJECT_FILE)) {
        Ok(text) => Ok(Some(parse_project_tools(&text))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn save_disabled_tools(
    setup: &mut Setup,
    disabled: &HashSet<String>,
    cwd: &str,
    global: bool,
) -> io::Result<()> {
    let mut names: Vec<_> = disabled.iter().cloned().collect();
    names.sort_unstable();
    if global {
        setup.tools.disabled = names;
        return setup
            .save()
            .then_some(())
            .ok_or_else(|| io::Error::other("could not save setup.json"));
    }
    let cwd = Path::new(cwd);
    let target = cwd.join(PROJECT_FILE);
    let file = tempfile::NamedTempFile::new_in(cwd)?;
    serde_json::to_writer_pretty(file.as_file(), &ProjectTools { disabled: names })?;
    // Replacing the file must not silently reset its permissions: keep the
    // access mode the user set on the existing project file. A new file
    // keeps the tempfile's restrictive default (0600).
    #[cfg(unix)]
    if let Ok(metadata) = std::fs::metadata(&target) {
        use std::os::unix::fs::PermissionsExt;
        let mode = metadata.permissions().mode() & 0o777;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    file.persist(target)?;
    Ok(())
}

fn parse_project_tools(text: &str) -> HashSet<String> {
    serde_json::from_str::<ProjectTools>(text)
        .map(|project| project.disabled.into_iter().collect())
        .unwrap_or_default()
}

pub fn internal_tools() -> &'static [(&'static str, &'static str)] {
    &[
        ("bash_run", "Execute shell commands"),
        ("fs_read", "Read file contents"),
        ("fs_write", "Write file contents"),
        ("fs_edit", "Edit file contents (exact string replacement)"),
        ("fs_edit_lines", "Edit file lines (line/block operations)"),
        ("fs_ast_edit", "Edit file contents (structural AST rewrite)"),
        ("fs_rollback", "Rollback file changes"),
        ("find_glob", "Find files by glob pattern"),
        ("find_grep", "Search file contents"),
        ("web_fetch", "Fetch web page content"),
        ("web_search", "Search the web"),
        ("plan_todo_write", "Write todo items"),
        ("ask_questions", "Ask the user questions"),
        #[cfg(feature = "embed")]
        (
            "recall_search",
            "Search knowledge bases for semantically similar entries",
        ),
        ("skills_list", "List available skills"),
        ("skills_read", "Read a skill"),
        ("skills_read_asset", "Read a skill asset"),
        ("skills_match_skills", "Match skills to task"),
        ("subagent_call", "Run a sub-agent for a delegated task"),
        (
            "subagent_status",
            "Check background sub-agent task status (read-only)",
        ),
        (
            "agents_call",
            "Send a message to a /agents coworker pane (block or background)",
        ),
        (
            "agents_worktree",
            "Move a /agents coworker into/out of a git worktree (User-bound: needs approval)",
        ),
        (
            "agents_stop",
            "Request cancellation of the active turn in a /agents pane",
        ),
        (
            "agents_compact",
            "Compact a /agents coworker's context ahead of the automatic trigger",
        ),
        (
            "computer_apps",
            "List desktop apps with PIDs (accessibility tree)",
        ),
        ("computer_snapshot", "Capture an app's accessibility tree"),
        (
            "computer_wait",
            "Block until an element reaches a state (visible/enabled/detached/...); read-only",
        ),
        (
            "computer_screenshot",
            "Capture screen as an image; annotate=true for boxes + selector legend (Build-safe)",
        ),
        (
            "computer_windows",
            "List one app's open windows, or minimize/maximize/close/move/resize one (action = needs approval)",
        ),
        (
            "computer_act",
            "Act AND type as one pipeline: semantic action on an element, then keyboard/wait via `then`",
        ),
        (
            "computer_control",
            "Pointer AND keyboard as one pipeline: click an element, then type/press via `then`",
        ),
        (
            "lsp",
            "Language server tools (diagnostics, definitions, references, rename, ...)",
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_tool_files_are_parsed_and_corruption_fails_open() {
        assert_eq!(
            parse_project_tools(r#"{"disabled":["bash_run","fs_write"]}"#),
            HashSet::from(["bash_run".to_string(), "fs_write".to_string()])
        );
        assert!(parse_project_tools("not json").is_empty());
        assert!(parse_project_tools("{}").is_empty());
    }

    #[test]
    fn missing_project_file_falls_back_but_other_read_errors_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_string_lossy().to_string();
        let mut setup = Setup::default();
        setup.tools.disabled = vec!["web_fetch".to_string()];

        // Missing file: the migration fallback still applies, no error.
        assert_eq!(
            try_load_disabled_tools(&setup, &cwd, false).unwrap(),
            HashSet::from(["web_fetch".to_string()])
        );

        // A directory where the file belongs is a read failure that is NOT
        // `NotFound`: the caller must see it instead of an empty set.
        std::fs::create_dir(dir.path().join(PROJECT_FILE)).unwrap();
        assert!(try_load_disabled_tools(&setup, &cwd, false).is_err());
        // The infallible wrapper keeps its historical fail-open shape.
        assert!(load_disabled_tools(&setup, &cwd, false).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn rewriting_the_project_file_preserves_its_access_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_string_lossy().to_string();
        let path = dir.path().join(PROJECT_FILE);
        let mut setup = Setup::default();

        save_disabled_tools(
            &mut setup,
            &HashSet::from(["bash_run".to_string()]),
            &cwd,
            false,
        )
        .unwrap();
        // A brand-new file keeps the restrictive default.
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        save_disabled_tools(
            &mut setup,
            &HashSet::from(["fs_write".to_string()]),
            &cwd,
            false,
        )
        .unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o640,
            "replacing the project file must preserve its access mode"
        );
    }
}
