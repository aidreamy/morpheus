use std::path::Path;

use serde_json::Value;

use super::core::{Mode, is_manager_blocked_bash, is_manager_restricted};

/// Action the user can take in response to a permission request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionAction {
    Allow,
    Deny,
    AllowOnce,
}

/// Information about a tool call that needs user permission.
#[derive(Debug, Clone)]
pub struct PermissionRequest {
    pub tool: String,
    pub description: String,
    pub args: String,
}

/// Result of a pre-dispatch guardrail check.
#[derive(Debug)]
pub enum PermissionCheck {
    /// Tool is allowed to proceed without user interaction.
    Allowed,
    /// Tool needs user approval before execution.
    NeedsApproval(PermissionRequest),
    /// Tool is explicitly denied by mode restrictions.
    Denied(String),
}

/// Extract all paths from tool arguments for permission checking.
///
/// Supports the following argument shapes:
/// - `{ "path": "..." }` - the advertised flat single-file form (fs_read,
///   fs_write, fs_edit, fs_edit_lines, fs_ast_edit, fs_rollback)
/// - `{ "targets": [{ "path": "..." }, ...] }` - the legacy batch form, kept
///   for single-element compatibility (fs_read, fs_write, fs_edit,
///   fs_edit_lines, fs_ast_edit)
/// - `{ "path": "..." }` / `{ "paths": [...] }` (find_glob, find_grep)
/// - `{ "save_path": "..." }` (computer_screenshot) - the optional file
///   write destination, which must go through the same outside-cwd
///   approval as any other file write
pub(crate) fn extract_paths_from_args(tool_name: &str, args: &Value) -> Vec<String> {
    match tool_name {
        "fs_read" | "fs_write" | "fs_edit" | "fs_edit_lines" | "fs_ast_edit" => {
            if let Some(targets) = args.get("targets").and_then(|v| v.as_array()) {
                targets
                    .iter()
                    .filter_map(|t| t.get("path").and_then(|p| p.as_str()))
                    .map(String::from)
                    .collect()
            } else {
                // The advertised flat single-file form: a flat {path, ...}.
                args.get("path")
                    .and_then(|p| p.as_str())
                    .map(String::from)
                    .into_iter()
                    .collect()
            }
        }
        // find_glob / find_grep: the single `path` plus every entry of the
        // optional `paths` array - each target is a real path the tool opens,
        // so the approval check must see all of them.
        "find_glob" | "find_grep" => {
            let mut out: Vec<String> = args
                .get("path")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .into_iter()
                .collect();
            if let Some(list) = args.get("paths").and_then(|v| v.as_array()) {
                out.extend(list.iter().filter_map(|p| p.as_str().map(String::from)));
            }
            out
        }
        "computer_screenshot" => args
            .get("save_path")
            .and_then(|v| v.as_str())
            .map(String::from)
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

/// True when `path` lives under the harness scratch directory
/// (`<OS temp>/morpheus`), where truncated tool-output logs are written.
///
/// Scratch logs are ephemeral by definition - reading them back is part of
/// the truncation contract (the model is told to inspect them), so they must
/// never trigger the approval dialog. The PathGuard applies the same
/// exemption, keeping both layers consistent.
fn is_scratch_log_path(path: &Path) -> bool {
    let Ok(scratch) = std::env::temp_dir()
        .join(morpheus_tools::util::path_guard::HARNESS_SCRATCH_DIR)
        .canonicalize()
    else {
        return false;
    };
    path.canonicalize()
        .ok()
        .is_some_and(|canon| canon.starts_with(&scratch))
}

/// Check whether any path in the list is absolute and outside the project root.
///
/// If an absolute path is detected **and** it does not start with the project
/// root (and is not under the harness scratch dir), the tool needs user
/// approval.
fn needs_path_approval(paths: &[String], project_root: Option<&Path>) -> Option<(String, String)> {
    if !paths.iter().any(|path| Path::new(path).is_absolute()) {
        return None;
    }
    let root_canon = project_root.and_then(|root| root.canonicalize().ok());
    for p in paths {
        let path = Path::new(p);
        if path.is_absolute() {
            // Ephemeral scratch logs are never approval-worthy.
            if is_scratch_log_path(path) {
                continue;
            }
            let inside_root = match root_canon.as_deref() {
                None => false,
                Some(root) => match path.canonicalize() {
                    Ok(p) => p.starts_with(root),
                    // The target may NOT EXIST YET - a write destination
                    // such as a `computer_screenshot` save_path - and
                    // canonicalize fails on non-existent paths. A raw
                    // spelling that sits textually under the canonical
                    // root counts as inside: a not-created-yet file must
                    // not cause a spurious approval (the tool itself will
                    // fail loudly if the write is impossible).
                    Err(_) => textually_inside(path, root),
                },
            };

            if !inside_root {
                return Some((format!("access file: {p}"), format!("path: {p}")));
            }
        }
    }
    None
}

/// Textual containment of a RAW (possibly non-existent) path under a
/// canonical root: normalizes separators and the Windows verbatim
/// prefix (`\\?\…`), and compares case-insensitively on Windows where
/// path spelling is case-preserving, not canonical. The separator after
/// the root is checked explicitly so a SIBLING directory (`root\foo`
/// vs `rootbar\file`) is never swallowed by prefix matching.
fn textually_inside(path: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    let normalize = |s: &Path| {
        let s = s.to_string_lossy().replace('/', "\\");
        let s = s.trim_end_matches('\\');
        s.strip_prefix(r"\\?\").unwrap_or(s).to_ascii_lowercase()
    };
    #[cfg(not(windows))]
    let normalize = |s: &Path| {
        let s = s.to_string_lossy();
        let s = s.trim_end_matches('/');
        s.to_string()
    };
    let (file, root) = (normalize(path), normalize(root));
    if !file.starts_with(&root) {
        return false;
    }
    // Exact match (the target IS the root) or the character right after
    // the root is a path separator - a component boundary, so a SIBLING
    // directory (`root\foo` vs `rootbar\file`) never matches a prefix
    // by accident.
    if file.len() == root.len() {
        return true;
    }
    file[root.len()..].starts_with(['\\', '/'])
}

/// Check whether a tool call needs user permission before dispatch.
///
/// The harness acts as a guardrail - it checks **mode** (Ask/Build/Yolo)
/// and asks the user for approval on certain tool operations.
///
/// Tools that always need user approval (regardless of path):
/// - `bash_run`, `subagent_call` (execute external commands/code)
/// - `fs_edit`, `fs_edit_lines`, `fs_ast_edit`, `fs_rollback` (write/restore file
///   operations)
/// - `computer_act`, `computer_control` (synthetic input acts on the
///   whole desktop - outside any project-root sandbox)
///
/// Tree-grounded computer tools with a coordinate form (`computer_screenshot`,
/// `computer_control`):
/// the COORDINATE form is outright DENIED in Build mode - the Build approval
/// dialog hands focus to the TUI and the user may move the pointer while
/// answering, so any coordinate measured before the dialog can be stale.
/// The tree-grounded form of each (annotate=true capture; app/pid + selector
/// pointer targets) is allowed - it resolves from the a11y tree at dispatch
/// time, so no coordinate can go stale. Coordinate forms are fully available
/// in Yolo/Command mode, where dispatches run without an interactive dialog.
///
/// `computer_windows` is gated PER CALL: listing windows (no `action`) is
/// read-only and allowed in every mode, including Ask; an `action` call
/// (minimize/maximize/close/move/resize) changes desktop state - it asks in
/// Build mode and is denied in Ask mode, like the synthetic-input tools. A
/// `computer_screenshot` call with `save_path` is a file write like any
/// other: the path check below asks for approval when the destination is
/// outside the project root.
///
/// Tools that need approval when targeting paths outside the project root:
/// - `fs_read` (read outside cwd)
/// - `find_glob`, `find_grep` (search outside cwd)
///   These also ask for approval in Ask mode (same as Build).
///
/// Path validation for all tools is delegated to
/// [`PathGuard`](morpheus_tools::util::path_guard::PathGuard) via
/// [`resolve()`](morpheus_tools::util::path_guard::PathGuard::resolve).
///
/// `project_root` is optional - when `None`, all absolute paths trigger
/// the permission dialog (defensive default).
#[must_use]
pub fn check_tool_permission(
    tool_name: &str,
    args: &Value,
    mode: Mode,
    project_root: Option<&Path>,
) -> PermissionCheck {
    // Yolo mode: everything is allowed without checks
    if mode == Mode::Yolo {
        return PermissionCheck::Allowed;
    }

    // Command mode: the USER typed the command directly - the TUI is a plain
    // terminal and every dispatch is user-initiated. No dialog can be shown
    // (there is no agent loop asking); treat everything as pre-approved,
    // exactly like Yolo.
    if mode == Mode::Command {
        return PermissionCheck::Allowed;
    }

    // Ask mode should only expose read-only tools.
    if mode == Mode::Ask && is_restricted_in_ask_mode(tool_name) {
        return PermissionCheck::Denied(format!("`{tool_name}` is not available in Ask mode"));
    }

    // Manager mode: the write/edit tools are denied outright (the tool
    // registration already hides them; this is the defense-in-depth net
    // for a stale registration) and `bash_run` is fenced per-command by
    // the mode's bash blocklist - reading stays, mutating does not.
    // Everything ELSE is permissive like Yolo (no approval dialog): the
    // manager coordinates agents that already run unattended, so a dialog
    // would stall the orchestration with a question no one needs to answer.
    if mode == Mode::Manager {
        if is_manager_restricted(tool_name) {
            return PermissionCheck::Denied(format!(
                "`{tool_name}` is not available in Manager mode - delegate the file work \
                 to a sub-agent or coworker pane"
            ));
        }
        if tool_name == "bash_run" {
            let command = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
            if is_manager_blocked_bash(command) {
                return PermissionCheck::Denied(format!(
                    "this command writes to the filesystem and is not available in Manager \
                     mode - use it read-only (or delegate the change), got: {command}"
                ));
            }
        }
        return PermissionCheck::Allowed;
    }

    // computer_windows (per call, not per tool): listing windows is pure
    // read-only observation, but an `action` call changes window state
    // (minimize/maximize/close/move/resize) - NOT read-only, so Ask mode
    // denies it outright rather than routing it to the approval dialog
    // Ask mode does not have.
    if mode == Mode::Ask && tool_name == "computer_windows" && args.get("action").is_some() {
        return PermissionCheck::Denied(
            "`computer_windows` with `action` is not available in Ask mode \
             (it changes window state) - list the windows instead, or switch to Build mode"
                .to_string(),
        );
    }

    // Position-dependent tools are hidden from the model in Build mode
    // (defense in depth): the Build approval dialog hands focus to the TUI
    // and the user may move the pointer while answering, so any coordinate
    // measured before the dialog can be stale by the time the action runs.
    // Deny outright instead of asking - an approval would re-create the
    // exact pointer-drift problem this guardrail exists to prevent.
    //
    // computer_screenshot is the exception: with `annotate: true` it is
    // selector-grounded (the model acts via computer_act with the legend's
    // selectors, never via pixels), so no coordinate can go stale - Build
    // allows exactly that form and denies the plain capture, which hands
    // the model pixel coordinates.
    if mode == Mode::Build {
        if tool_name == "computer_routine" {
            if let Err(error) =
                serde_json::from_value::<morpheus_tools::computer::ComputerRoutine>(args.clone())
            {
                return PermissionCheck::Denied(format!("invalid computer routine call: {error}"));
            }
            return PermissionCheck::NeedsApproval(PermissionRequest {
                tool: tool_name.into(),
                description: "run the resolved desktop routine and its reversible navigation"
                    .into(),
                args: args.to_string(),
            });
        }

        if tool_name == "computer_sequence" {
            let valid =
                serde_json::from_value::<morpheus_tools::computer::ComputerSequence>(args.clone())
                    .map_err(|error| error.to_string())
                    .and_then(|input| morpheus_tools::computer::sequence::validate(&input));
            if let Err(error) = valid {
                return PermissionCheck::Denied(format!("invalid computer sequence: {error}"));
            }
            return PermissionCheck::NeedsApproval(PermissionRequest {
                tool: tool_name.into(),
                description:
                    "run a window-scoped desktop sequence, including any specified reopen actions"
                        .into(),
                args: args.to_string(),
            });
        }

        // Pointer: the element form (`app`/`pid` + `selector`) resolves the
        // point from the a11y tree at dispatch time - no coordinate can go
        // stale while the approval dialog is open, so it may ASK like any
        // other synthetic-input tool. The coordinate form (`x`/`y`, incl.
        // coordinate drag endpoints) is position-dependent: deny outright -
        // an approval would re-create the exact pointer-drift problem this
        // guardrail exists to prevent.
        // computer_control: the chain is checked AS A WHOLE before any
        // decision. A coordinate step ANYWHERE in it is position-dependent:
        // deny outright - an approval would re-create the exact
        // pointer-drift problem this guardrail exists to prevent. A chain
        // containing an element step may ask like any synthetic-input tool:
        // its real click moves OS keyboard focus AFTER the user answers the
        // dialog, which is exactly what makes the chained typing land on
        // the target. A chain that types (key/text) but never clicks an
        // element would send the text into whatever holds focus after the
        // dialog - the TUI input box (observed in the field) - so it is
        // denied with guidance toward the click-first pattern.
        if tool_name == "computer_control" {
            let mut step = Some(args);
            let mut index = 1usize;
            let mut element_seen = false;
            while let Some(s) = step {
                let is_keyboard = s.get("key").is_some() || s.get("text").is_some();
                let observed = s.get("observed");
                if observed.is_some_and(|target| {
                    target.get("image_x").is_some() || target.get("image_y").is_some()
                }) || (!is_keyboard
                    && (s.get("x").is_some()
                        || s.get("y").is_some()
                        || s.get("x2").is_some()
                        || s.get("y2").is_some()))
                {
                    return PermissionCheck::Denied(format!(
                        "`computer_control` step {index} uses pixel coordinates: coordinates go \
                         stale when the Build approval dialog moves the pointer - target the \
                         element instead (`app`/`pid`/`surface` + `selector`), or switch to \
                         Yolo/Command mode"
                    ));
                }
                // ORDER-SENSITIVE (review finding): a keyboard step only
                // lands on the target when an EARLIER step's element click
                // has already moved OS keyboard focus. Typing before any
                // element step would reach whatever holds focus when
                // dispatch starts - the TUI input box after the approval
                // dialog (observed in the field) - so it is denied wherever
                // in the chain it appears.
                if is_keyboard && !element_seen {
                    return PermissionCheck::Denied(
                        "`computer_control` types into whatever element holds keyboard focus, \
                         and no earlier step in the chain clicks an element to set focus - \
                         the text would land in the morpheus input box. Start with a click on \
                         the target element (`app`/`pid`/`surface` + `selector`) and chain \
                         the typing via `then`, or switch to Yolo/Command mode"
                            .to_string(),
                    );
                }
                element_seen |= s.get("selector").is_some()
                    || observed.is_some_and(|target| target.get("element_id").is_some())
                        && matches!(
                            s.get("action").and_then(Value::as_str),
                            None | Some("click" | "double_click")
                        )
                        && matches!(s.get("button").and_then(Value::as_str), None | Some("left"));
                step = s.get("then");
                index += 1;
            }
            if element_seen {
                let app = args
                    .get("app")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| {
                        args.get("pid")
                            .and_then(Value::as_u64)
                            .map(|p| p.to_string())
                    })
                    .or_else(|| {
                        args.get("surface")
                            .and_then(Value::as_str)
                            .map(|s| format!("surface {s}"))
                    })
                    .unwrap_or_else(|| "?".to_string());
                return PermissionCheck::NeedsApproval(PermissionRequest {
                    tool: "computer_control".to_string(),
                    description: format!(
                        "pointer/keyboard pipeline on a desktop UI element ({app})"
                    ),
                    args: args
                        .get("selector")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| args.get("observed").map(Value::to_string))
                        .unwrap_or_else(|| "?".to_string()),
                });
            }
            // Targetless pointer steps only (e.g. a lone `up`): still
            // synthetic desktop input - ask like any other.
            return PermissionCheck::NeedsApproval(PermissionRequest {
                tool: "computer_control".to_string(),
                description: "synthetic pointer/keyboard input on the desktop".to_string(),
                args: String::new(),
            });
        }
        // computer_act: the chain is checked AS A WHOLE, same policy shape
        // as computer_control. A chain whose keyboard steps all come AFTER
        // an element (semantic) step may ask like any synthetic-input tool
        // - the element action moves OS keyboard focus BEFORE the typing
        // runs, which is what makes the chained typing land on the target.
        // A keyboard step with NO earlier element step (regardless of what
        // comes later) would send the text into whatever holds focus after
        // the dialog - the TUI input box (observed in the field) - so it
        // is denied with guidance toward the element-first pattern (a
        // semantic press is NOT a reliable focus mover on every toolkit;
        // only a real click is).
        if tool_name == "computer_act" {
            let mut step = Some(args);
            let mut element_seen = false;
            let mut recovery_steps = Vec::new();
            let mut index = 1;
            while let Some(s) = step {
                let is_keyboard = s.get("key").is_some() || s.get("text").is_some();
                if is_keyboard && !element_seen {
                    return PermissionCheck::Denied(
                        "`computer_act` types into whatever element holds keyboard focus, \
                         and no earlier step in the chain acts on an element to set focus - \
                         the text would land in the morpheus input box. Start with an element \
                         step (`name`/`pid`/`surface` + `selector`) and chain the typing \
                         via `then`; if the typing still misses the field, click it with \
                         computer_control first (a real click is the one reliable focus \
                         mover), or switch to Yolo/Command mode"
                            .to_string(),
                    );
                }
                element_seen |= s.get("selector").is_some()
                    || s.get("observed")
                        .is_some_and(|target| target.get("element_id").is_some());
                if let Some(reopen) = s.get("guard").and_then(|guard| guard.get("reopen")) {
                    recovery_steps.push(format!("step {index} may reopen via {reopen}"));
                }
                step = s.get("then");
                index += 1;
            }
            if element_seen {
                let app = args
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| {
                        args.get("pid")
                            .and_then(Value::as_u64)
                            .map(|p| p.to_string())
                    })
                    .or_else(|| {
                        args.get("surface")
                            .and_then(Value::as_str)
                            .map(|s| format!("surface {s}"))
                    })
                    .unwrap_or_else(|| "?".to_string());
                let mut description =
                    format!("semantic/keyboard pipeline on a desktop UI element ({app})");
                if !recovery_steps.is_empty() {
                    description.push_str(&format!(" ({})", recovery_steps.join(", ")));
                }
                return PermissionCheck::NeedsApproval(PermissionRequest {
                    tool: "computer_act".to_string(),
                    description,
                    args: args
                        .get("selector")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| args.get("observed").map(Value::to_string))
                        .unwrap_or_else(|| "?".to_string()),
                });
            }
            // Wait-only (or otherwise targetless) chain: still synthetic
            // desktop input - ask like any other.
            return PermissionCheck::NeedsApproval(PermissionRequest {
                tool: "computer_act".to_string(),
                description: "synthetic input on the desktop (wait-only chain)".to_string(),
                args: String::new(),
            });
        }
        if tool_name == "computer_screenshot"
            && !args
                .get("annotate")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        {
            return PermissionCheck::Denied(
                "`computer_screenshot` as a plain capture hands the model pixel \
                 coordinates that go stale when the Build approval dialog moves the \
                 pointer - use annotate=true for a selector-grounded capture (boxes + \
                 legend of selectors), or switch to Yolo/Command mode"
                    .to_string(),
            );
        }
        // computer_windows (per call): listing is read-only and falls
        // through; an `action` call changes window state - ask like any
        // other synthetic desktop interaction. (A `save_path` capture, on
        // the other hand, only writes a file: the path check below covers
        // the outside-cwd case, no window policy involved.)
        if tool_name == "computer_windows" && args.get("action").is_some() {
            let app = args
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    args.get("pid")
                        .and_then(Value::as_u64)
                        .map(|p| p.to_string())
                })
                .unwrap_or_else(|| "?".to_string());
            let action = args.get("action").and_then(Value::as_str).unwrap_or("?");
            return PermissionCheck::NeedsApproval(PermissionRequest {
                tool: "computer_windows".to_string(),
                description: format!("window `{action}` on a desktop application ({app})"),
                args: args
                    .get("selector")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
                    .to_string(),
            });
        }
    }

    // ── Tools that always need user approval ──────────────────────
    // Checked BEFORE the path-based check so they never fall through
    // to Allowed for relative/inside-root paths.
    match tool_name {
        "bash_run" => {
            let command = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
            return PermissionCheck::NeedsApproval(PermissionRequest {
                tool: "bash_run".to_string(),
                description: "execute a bash command".to_string(),
                args: command.to_string(),
            });
        }
        "fs_edit" | "fs_edit_lines" | "fs_ast_edit" | "fs_write" => {
            let paths = extract_paths_from_args(tool_name, args);
            let args_str = if paths.is_empty() {
                String::new()
            } else {
                paths.join(", ")
            };
            return PermissionCheck::NeedsApproval(PermissionRequest {
                tool: tool_name.to_string(),
                description: format!("write file(s): {args_str}"),
                args: args_str,
            });
        }
        "fs_rollback" => {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("?")
                .to_string();
            return PermissionCheck::NeedsApproval(PermissionRequest {
                tool: "fs_rollback".to_string(),
                description: format!("restore file: {path}"),
                args: path,
            });
        }
        "subagent_call" => {
            // The merged tool routes to an INTERNAL agent when `agent` is
            // omitted/empty; show that in the dialog instead of "unknown".
            let agent = args
                .get("agent")
                .and_then(|v| v.as_str())
                .filter(|a| !a.trim().is_empty())
                .unwrap_or("internal");
            return PermissionCheck::NeedsApproval(PermissionRequest {
                tool: "subagent_call".to_string(),
                description: "call a sub-agent (external CLI or internal agent)".to_string(),
                args: format!("agent: {agent}"),
            });
        }
        // Synthetic desktop input: acts on whatever the OS currently has
        // focused/under the cursor - there is no project-root sandbox to
        // fall back on, so every call asks (like bash_run). In Build mode
        // the chain-walk above has already returned; this arm serves
        // Yolo/Command mode.
        "computer_act" => {
            let target = args.get("selector").and_then(|v| v.as_str()).unwrap_or("?");
            let app = if let Some(name) = args.get("name").and_then(|v| v.as_str()) {
                name.to_string()
            } else {
                args.get("pid")
                    .and_then(|v| v.as_u64())
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "?".to_string())
            };
            return PermissionCheck::NeedsApproval(PermissionRequest {
                tool: "computer_act".to_string(),
                description: format!("perform an action on a desktop UI element ({app})"),
                args: target.to_string(),
            });
        }
        _ => {}
    }

    // ── Path-based check: tools that need approval only outside cwd ──
    // fs_read, find_glob, find_grep: ask for confirmation when the
    // requested path is absolute and outside the project root.
    // When inside cwd (relative or absolute within root), let them
    // pass through - PathGuard handles the actual validation.
    let paths = extract_paths_from_args(tool_name, args);
    if !paths.is_empty() {
        if let Some((description, args_str)) = needs_path_approval(&paths, project_root) {
            return PermissionCheck::NeedsApproval(PermissionRequest {
                tool: tool_name.to_string(),
                description,
                args: args_str,
            });
        }
        // All paths are relative or inside root - allow and let PathGuard
        // handle validation.
        return PermissionCheck::Allowed;
    }

    // Everything else passes through - path validation is handled by
    // PathGuard::resolve() inside the tool itself.
    PermissionCheck::Allowed
}

/// Resolve permissions that may canonicalize an absolute path on the blocking
/// pool. Relative paths still use the regular tool guard at execution time.
pub(super) async fn check_tool_permission_async(
    tool_name: &str,
    args: &Value,
    mode: Mode,
    project_root: Option<&Path>,
) -> PermissionCheck {
    if !permission_needs_io(tool_name, args, mode) {
        return check_tool_permission(tool_name, args, mode, project_root);
    }
    let tool = tool_name.to_owned();
    let args = args.clone();
    let root = project_root.map(Path::to_path_buf);
    tokio_util::task::AbortOnDropHandle::new(tokio::task::spawn_blocking(move || {
        check_tool_permission(&tool, &args, mode, root.as_deref())
    }))
    .await
    .unwrap_or_else(|error| PermissionCheck::Denied(format!("Permission check failed: {error}")))
}

/// Whether approval may require canonicalizing an absolute path.
pub(super) fn permission_needs_io(tool_name: &str, args: &Value, mode: Mode) -> bool {
    !matches!(mode, Mode::Yolo | Mode::Command | Mode::Manager)
        && extract_paths_from_args(tool_name, args)
            .iter()
            .any(|path| Path::new(path).is_absolute())
}

/// Returns `true` for tools that are restricted in Ask mode (write/execute/external).
/// The synthetic-input computer tools are included: even though their schemas are
/// hidden in Ask mode, a call supplied despite that (stale handoff, hallucination)
/// must be outright DENIED - Ask mode is read-only, and an approval dialog would
/// defeat the mode's contract.
fn is_restricted_in_ask_mode(name: &str) -> bool {
    matches!(
        name,
        "fs_write"
            | "fs_edit"
            | "fs_edit_lines"
            | "fs_ast_edit"
            | "fs_rollback"
            | "bash_run"
            | "plan_todo_write"
            | "subagent_call"
            | "computer_act"
            | "computer_control"
            | "computer_sequence"
            | "computer_routine"
    )
}
