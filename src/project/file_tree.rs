use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
};

const MAX_ROWS: usize = 100_000;

/// One flattened, visible row of the explorer tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExplorerEntry {
    pub path: PathBuf,
    pub is_dir: bool,
    /// Whether the directory is currently expanded (files: `false`).
    pub expanded: bool,
    /// Nesting level (0 = direct child of the root).
    pub depth: usize,
}

/// Read a project tree without visiting collapsed directories.
pub fn read_tree(root: &Path, expanded: &HashSet<PathBuf>) -> io::Result<Vec<ExplorerEntry>> {
    let mut entries = Vec::new();
    walk(root, 0, expanded, &mut entries)?;
    Ok(entries)
}

/// Depth-first walk of expanded directories. Directories sort before
/// files, each group case-insensitively by name - the convention every
/// file explorer user already knows.
fn walk(
    dir: &Path,
    depth: usize,
    expanded: &HashSet<PathBuf>,
    entries: &mut Vec<ExplorerEntry>,
) -> io::Result<()> {
    let read = std::fs::read_dir(dir)?;
    let mut children: Vec<_> = read
        .filter_map(Result::ok)
        .filter_map(|e| {
            // Only directories and regular files are shown: opening a
            // FIFO/socket/device could block the editor indefinitely.
            let Ok(kind) = e.file_type() else {
                return None;
            };
            let is_dir = kind.is_dir();
            if !is_dir && !kind.is_file() {
                return None;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            let lowercase = name.to_lowercase();
            Some((e.path(), name, is_dir, lowercase))
        })
        .collect();
    children.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then_with(|| a.3.cmp(&b.3))
            .then_with(|| a.1.cmp(&b.1))
    });
    for (path, _, is_dir, _) in children {
        if entries.len() >= MAX_ROWS {
            break;
        }
        let is_expanded = is_dir && expanded.contains(&path);
        entries.push(ExplorerEntry {
            path: path.clone(),
            is_dir,
            expanded: is_expanded,
            depth,
        });
        if is_expanded && entries.len() < MAX_ROWS {
            let _ = walk(&path, depth + 1, expanded, entries);
        }
    }
    Ok(())
}
