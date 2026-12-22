# Desktop agent panes

[Desktop GUI](../gui.md)

1. Run `/agents` to open the picker and choose an agent. The left sidebar
   lists agents and their individual inputs.
2. Drag an agent from the sidebar into the chat to open its pane. Focus it
   to send through the shared composer.
3. Press `Alt+0` to return focus to the main chat, or use `Alt+1` through
   `Alt+9` to focus an agent by roster number.

When the chat is split, the main chat is a pane like any other. Drag its
logo into the right panel, or press **Dock** in the Agents roster, to move
it there and free the chat area for the other panes. Drag it back into the
chat, or press **Show**, to return it to the split.

## Arrange, hide and restore panes

| To… | Do this |
| --- | --- |
| Dock a pane | Drag its agent logo into the right panel. Its session and draft follow it. This works for the main chat too. |
| Swap or resize panes | Drag one pane header onto another to swap them, or drag a divider to resize. |
| Enlarge a delegated pane | Double-click it to fill the chat area. Double-click again to restore the split. Other panes continue running while hidden by the expansion. |
| Expand or restore an agent in the sidebar | Focus the agent and press `Ctrl+O`. |
| Hide or restore a pane | Press `Ctrl+D` to hide the focused pane. Press `Ctrl+Z` outside the composer to restore the most recently hidden pane. Inside the composer, `Ctrl+Z` undoes the edit. |
| Scroll a wide split horizontally | Drag the scrollbar beneath the panes. When that scrollbar is focused, the wheel scrolls horizontally. Click a pane to scroll its transcript vertically. |

Use `/worktree` from the pane to bind a separate Git checkout. Use
`/cwd <path>` to work in an existing directory. A directory override takes
precedence over a worktree until you clear it with `/cwd reset`.

## Delegate or rate workers

Use [Manager mode](../harnesses.md#coordinate-workers-with-manager-mode) to
assign workers and receive their reports. Each desktop tab has its own
worker roster. Follow requests in the right panel or press `Ctrl+Shift+A`
to reveal a pending question or approval.

Focus an external pane and open `/confidence` to rate its current model.
See [Agent confidence](../harnesses.md#set-agent-confidence) for the direct
command syntax and how ratings are stored.
