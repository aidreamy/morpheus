//! Git + LSP status for the file explorer tree (Ctrl+F).
//!
//! A single "status index" the explorer's render loop consults, built from
//! two inputs that already exist in the project - no parallel tracking is
//! introduced:
//!
//! * **LSP diagnostics** - the process-wide singleton engine
//!   ([`crate::harness::lsp::global_lsp`], the same store the `lsp_*` tools and
//!   the passive tool findings read). Peeked read-only via
//!   [`crate::harness::lsp::peek_global_lsp`]: the explorer never starts a
//!   server, it only shows what servers have already published.
//! * **Git status** - one `git status --porcelain=v1 -z` call per second in a
//!   background thread. The project's git utilities read branch state
//!   directly from `.git` (see [`morpheus::git::branch`]), but porcelain status
//!   cannot be reproduced that way without reimplementing git; shelling out
//!   is what VS Code and Zed do. Missing `git` binary / non-repo simply means
//!   no git colors - never an error surface.
//!
//! Files map to their own state; every directory aggregates the states of
//! everything below it, so a collapsed directory lights up before it is
//! expanded (VS Code/Zed-style decorations):
//!
//! * file name colored by git state - modified `warning`, added/untracked
//!   `diff_added`, deleted `diff_removed` (the diff palette the transcript
//!   already uses);
//! * a trailing `✗`/`⚠` marker in the theme's `error`/`warning` color for
//!   LSP diagnostics - the same glyphs the passive LSP notes render with;
//! * directories keep the `primary` name color and carry a trailing marker
//!   for the strongest state below them.
//!
//! The index is rebuilt only when a source actually changed, detected via
//! two cheap tokens: the diagnostics engine's global version (bumped on every
//! ingest) and the watcher's snapshot revision. [`StatusIndex::refresh`]
//! returns immediately while both are unchanged, so idling costs one integer
//! compare per frame.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use morpheus_sdk::lsp::lsp_types::DiagnosticSeverity;

/// Git state of one file, as the explorer renders it. Variant order is the
/// display priority for directory aggregation (modified beats deleted beats
/// added).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum GitFileStatus {
    Added,
    Deleted,
    Modified,
}

/// LSP severity bucket for one file, in display priority order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum LspFileStatus {
    Warning,
    Error,
}

/// Combined status of one tree entry. Files carry their own state;
/// directories carry the strongest state of anything below them, per axis.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct EntryStatus {
    /// Uncommitted git state (name color for files, marker for directories).
    pub git: Option<GitFileStatus>,
    /// LSP diagnostics state (trailing marker for files and directories).
    pub lsp: Option<LspFileStatus>,
}

/// Interval between background `git status` polls. One cheap call per second
/// (the order of cadence the footer's branch tracker uses) is plenty for a
/// human-scale signal.
const GIT_POLL_INTERVAL: Duration = Duration::from_millis(1000);

/// Result of one `git status` run: repo root plus per-path states.
#[derive(Default, Clone, PartialEq)]
struct GitSnapshot {
    /// Absolute repo root; `None` when not a repo / git unavailable.
    root: Option<PathBuf>,
    /// States by absolute path (porcelain paths are root-relative).
    entries: HashMap<PathBuf, GitFileStatus>,
}

/// Parse `git status --porcelain=v1 -z --untracked-files=all` output into
/// per-path states under `root` (absolute). Each record is `XY PATH\0`; a
/// rename/copy record is followed by an extra `\0`-separated origin path,
/// which is consumed and ignored - the destination is what the tree shows.
fn parse_porcelain(stdout: &str, root: &Path) -> HashMap<PathBuf, GitFileStatus> {
    let mut entries = HashMap::new();
    let mut records = stdout.split('\0');
    while let Some(record) = records.next() {
        // Short records (or a trailing empty field after the final NUL) are
        // not status lines.
        if record.len() < 4 {
            continue;
        }
        let xy = &record[..2];
        let path = &record[3..];
        let state = if xy == "??" {
            GitFileStatus::Added
        } else if xy.contains('D') {
            GitFileStatus::Deleted
        } else if xy.starts_with('A') {
            GitFileStatus::Added
        } else {
            // Everything else (M, conflicts, typechanges) reads as a
            // modification - the state a user thinks of as "not committed".
            GitFileStatus::Modified
        };
        entries.insert(root.join(path), state);
        // Rename/copy records carry the origin path as the next NUL field.
        if xy.starts_with('R') || xy.starts_with('C') {
            records.next();
        }
    }
    entries
}

/// Scope the watcher's repo-wide git entries down to the tree shown by the
/// explorer: paths outside the root are dropped so they can never pollute
/// the directory aggregation (which would otherwise climb ancestors past
/// the root all the way to `/`).
///
/// Paths inside the root are re-rooted as *root-relative then re-joined*
/// only when the prefix matches, so textual path-spelling mismatches
/// degrade to "no git status" rather than wrong entries.
fn scope_git_entries(
    entries: HashMap<PathBuf, GitFileStatus>,
    explorer_root: &Path,
) -> HashMap<PathBuf, EntryStatus> {
    let mut scoped = HashMap::new();
    for (path, state) in entries {
        if path.starts_with(explorer_root) {
            scoped.insert(
                path,
                EntryStatus {
                    git: Some(state),
                    lsp: None,
                },
            );
        }
    }
    scoped
}

/// Run `git status` for the repository governing `dir`. Soft-fails to an
/// empty snapshot (no git, no repo, error) - git color is simply absent.
fn git_status(dir: &Path) -> GitSnapshot {
    let run = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
    };

    // Repo root is needed because porcelain paths are root-relative while
    // the tree is rooted at the working directory.
    let Some(root) = run(&["rev-parse", "--show-toplevel"]) else {
        return GitSnapshot::default();
    };
    let Ok(root) = String::from_utf8(root.stdout) else {
        return GitSnapshot::default();
    };
    let root = PathBuf::from(root.trim());
    if !root.is_absolute() {
        return GitSnapshot::default();
    }

    let Some(out) = run(&["status", "--porcelain=v1", "-z", "--untracked-files=all"]) else {
        return GitSnapshot::default();
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    let entries = parse_porcelain(&stdout, &root);
    GitSnapshot {
        root: Some(root),
        entries,
    }
}

/// Background poller: refreshes `git status` every [`GIT_POLL_INTERVAL`] on
/// its own thread and publishes a new snapshot revision only when the status
/// actually changed. Started when the file explorer is first opened; one
/// cheap call per second keeps the index warm for the session.
#[derive(Clone)]
pub struct GitWatcher {
    inner: Arc<GitWatcherInner>,
}

struct GitWatcherInner {
    /// Monotonic snapshot revision; changed ⇒ a new snapshot is published.
    revision: AtomicU64,
    snapshot: Mutex<GitSnapshot>,
}

impl GitWatcher {
    /// Start polling the repository that governs `root`.
    ///
    /// A spawn failure (resource exhaustion) is soft: the watcher stays at
    /// revision 0 and the explorer renders without git colors.
    pub fn start(root: PathBuf) -> Self {
        let watcher = Self {
            inner: Arc::new(GitWatcherInner {
                revision: AtomicU64::new(0),
                snapshot: Mutex::new(GitSnapshot::default()),
            }),
        };
        let inner = Arc::downgrade(&watcher.inner);
        let spawned = std::thread::Builder::new()
            .name("morpheus-explorer-git".into())
            .spawn(move || {
                let mut last = GitSnapshot::default();
                while let Some(state) = inner.upgrade() {
                    let snapshot = git_status(&root);
                    if snapshot != last {
                        last = snapshot.clone();
                        *state.snapshot.lock().expect("git watcher lock") = snapshot;
                        state.revision.fetch_add(1, Ordering::Release);
                    }
                    drop(state);
                    std::thread::sleep(GIT_POLL_INTERVAL);
                }
            });
        if spawned.is_err() {
            log::warn!("file explorer: git status watcher thread failed to start");
        }
        watcher
    }

    fn revision(&self) -> u64 {
        self.inner.revision.load(Ordering::Acquire)
    }

    fn snapshot(&self) -> GitSnapshot {
        self.inner
            .snapshot
            .lock()
            .expect("git watcher lock")
            .clone()
    }
}

/// Aggregated status for every path the explorer shows: files map to their
/// own state, directories to the strongest state of anything below them.
/// Rebuilt (only) when the LSP diagnostics version or the git snapshot
/// revision moves.
#[derive(Default, Clone)]
pub struct StatusIndex {
    files: Arc<HashMap<PathBuf, EntryStatus>>,
    dirs: Arc<HashMap<PathBuf, EntryStatus>>,
    /// The root the index was built for (directory aggregation stops
    /// below it; the root itself is not an explorer row).
    explorer_root: PathBuf,
    /// Git axis cache, keyed by the root it was scoped to - re-read only
    /// when the git snapshot revision or the root moves, so an LSP-only
    /// change never pays for another pass over the git state.
    git_files: Arc<HashMap<PathBuf, EntryStatus>>,
    git_root: PathBuf,
    lsp_version: u64,
    git_revision: u64,
}

impl StatusIndex {
    /// Status for one tree row (`is_dir` selects the aggregated map). Clean
    /// entries come back as the default (all-`None`) status.
    pub fn entry_status(&self, path: &Path, is_dir: bool) -> EntryStatus {
        let entry = if is_dir {
            self.dirs.get(path)
        } else {
            self.files.get(path)
        };
        entry.copied().unwrap_or_default()
    }

    /// Rebuild the index if either source changed. `explorer_root` both
    /// scopes the (global) diagnostics snapshot to the tree's root and keys
    /// the LSP singleton lookup. Returns whether a rebuild happened.
    ///
    /// The LSP side is a pure peek: only an already-running engine bound to
    /// this root is read - the explorer never starts a server. No engine
    /// yet means the LSP axis is simply absent (version 0).
    pub fn refresh(&mut self, explorer_root: &Path, watcher: &GitWatcher) -> bool {
        // One peek per refresh: the engine is resolved once and used both
        // for its version (change detection) and its snapshot below.
        let lsp = crate::harness::lsp::peek_global_lsp(&explorer_root.to_string_lossy());
        let lsp_version = lsp
            .as_ref()
            .map(|lsp| lsp.diagnostics_engine().version())
            .unwrap_or(0);
        let git_revision = watcher.revision();
        if explorer_root == self.explorer_root
            && lsp_version == self.lsp_version
            && git_revision == self.git_revision
        {
            return false;
        }

        // Git axis: re-read (and scope to the tree's root) only when the
        // snapshot revision or the root moved - an LSP-only change reuses
        // the cached entries.
        if git_revision != self.git_revision || self.git_root != explorer_root {
            let git = watcher.snapshot();
            self.git_files = Arc::new(scope_git_entries(git.entries, explorer_root));
            self.git_root = explorer_root.to_path_buf();
        }

        let mut files: HashMap<PathBuf, EntryStatus> = HashMap::with_capacity(self.git_files.len());
        for (path, status) in self.git_files.iter() {
            files.insert(path.clone(), *status);
        }

        // LSP: only what the (already running) engine has published - a pure
        // peek, never creating the engine or starting a server.
        if let Some(lsp) = lsp {
            let engine = lsp.diagnostics_engine();
            for (path, diags) in engine.snapshot_all(Some(explorer_root)) {
                let severity = diags
                    .iter()
                    .map(|d| d.severity.unwrap_or(DiagnosticSeverity::ERROR))
                    .map(|s| {
                        if s == DiagnosticSeverity::ERROR {
                            LspFileStatus::Error
                        } else {
                            LspFileStatus::Warning
                        }
                    })
                    .max();
                if let Some(lsp_status) = severity {
                    // Fresh file: default + lsp. Git-tracked file: the two
                    // axes merge - the map entry keeps its git state.
                    files.entry(path).or_default().lsp = Some(lsp_status);
                }
            }
        }

        self.set_entries(explorer_root, files);
        self.lsp_version = lsp_version;
        self.git_revision = git_revision;
        true
    }

    /// Build an index from an existing snapshot of file statuses.
    pub fn from_entries(root: &Path, files: HashMap<PathBuf, EntryStatus>) -> Self {
        let mut index = Self::default();
        index.set_entries(root, files);
        index
    }

    fn set_entries(&mut self, root: &Path, files: HashMap<PathBuf, EntryStatus>) {
        self.explorer_root = root.to_path_buf();
        self.files = Arc::new(files);
        self.aggregate();
    }

    /// Roll directory states up from file states: every non-clean file
    /// contributes its (per-axis) strongest state to each ancestor below
    /// (and excluding) the explorer root. Ancestors with no interesting
    /// descendants are absent from the map.
    fn aggregate(&mut self) {
        let mut dirs: HashMap<PathBuf, EntryStatus> = HashMap::new();
        for (path, status) in self.files.iter() {
            if status.git.is_none() && status.lsp.is_none() {
                continue;
            }
            let mut ancestor = path.parent();
            while let Some(dir) = ancestor
                && dir != self.explorer_root
                && dir.starts_with(&self.explorer_root)
            {
                let cur = dirs.entry(dir.to_path_buf()).or_default();
                cur.git = cur.git.max(status.git);
                cur.lsp = cur.lsp.max(status.lsp);
                ancestor = dir.parent();
            }
        }
        self.dirs = Arc::new(dirs);
    }
}

#[cfg(test)]
#[path = "explorer_status_test.rs"]
mod tests;
