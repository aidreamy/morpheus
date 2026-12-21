# Terminal sessions and workspace

[Terminal UI](../tui.md)

Press `Ctrl+S` or run `/sessions` to open the session list. Pick a row to resume
that conversation. Use `/new` for a fresh session and `/rename` to name the
current one.

Morpheus groups its local session history by the directory where the process
started. From that directory, `morpheus -c` resumes the most recently active
session and `morpheus -s <id>` opens a specific session. Native OpenCode and
Kilo have provider histories. See
[Resume a native session](../harnesses.md#resume-a-native-session) for how to
switch sources.

Run `/export` to write a Markdown transcript of the current session to the
project directory. File edits are applied to the working tree during the
turn. `/undo` reverses the last supported conversation revert.

## Open the workspace panels

| Key | Action |
| --- | --- |
| `Ctrl+B` | Toggle the left sidebar. |
| `Ctrl+F` | Open the file explorer. |
| `Ctrl+U` | Open the usage dashboard. |
| `Ctrl+P` | Toggle the right panel, or the main-agent mirror while an Agents split is open. |
| `F1`–`F4` | Maximize the subagent, Bash, TODO or mixed section of the right panel. |

## Browse and manage files

Press `Ctrl+F` to browse the main agent’s checkout. If you pinned the agent to
a worktree, the explorer starts there. Hover over a row to select it and
right-click to open its actions.

| Action | What it does |
| --- | --- |
| **Open in editor** | Open a file in the editor configured under **Environment**. |
| **Copy relative path** / **Copy absolute path** | Copy a path from the project root or the full filesystem path. |
| **Add to .gitignore** | Add the entry to the project’s ignore file. Directory rules end with `/`. |
| **Delete** | Ask for confirmation before deleting the file or directory tree. For a symlink, delete the link itself. |

Choose a menu item with the arrow keys, `j`/`k`, or the mouse. Press `Enter`
to apply it or `Esc` to close the menu.
