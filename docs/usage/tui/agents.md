# Terminal agent panes

[Terminal UI](../tui.md)

1. Run `/agents` to open the agent picker.
2. Select Morpheus or an installed external harness and set the number of
   instances you want. Confirm to open the split.
3. Press `Alt+1` through `Alt+9` to focus a pane, then send a prompt. Use
   `Alt+0` to send the next prompt to the primary chat.

Each pane keeps its own session, mode and model. An attached image goes to
the focused target with the prompt. Use `Tab` while a pane is focused to
cycle its mode.

| Key | Action |
| --- | --- |
| `Alt+1` … `Alt+9` | Focus a pane by picker order. |
| `Alt+0` | Focus the main agent. |
| `Ctrl+O` | Zoom the focused pane or restore the split. |
| `Ctrl+D` | Hide the focused pane when the prompt is blurred. |
| `Ctrl+Z` | Restore the most recently hidden pane. |
| `Esc` | Park the split. Its turns keep running. Run `/agents` again to show it. |

## Set up harnesses and checkouts

Add user-defined ACP harnesses under `/settings` → **Integrations** →
**ACP agents**. Give each harness a name and a launch command with any
arguments. It appears in the picker.

Use `/worktree add <branch>` or `/worktree add <path> <branch>` to give a
pane a separate Git worktree. Use `/cwd <path>` to give it an existing
directory. Relative paths start from the pane’s current directory. Run
`/cwd reset` to clear the override and return to the worktree or inherited
directory. The footer shows `⌂` for a directory override and `⎇` for a
worktree. The directory override takes precedence.

For worker assignments and delegation, see
[Coordinate workers with Manager mode](../harnesses.md#coordinate-workers-with-manager-mode).
Use [Agent confidence](../harnesses.md#set-agent-confidence) to rate an
external pane for its current model.
