# Desktop tabs and workspace

[Desktop GUI](../gui.md)

Click **+** or enter `/new` to open a fresh chat. Use `Ctrl+Tab` and
`Ctrl+Shift+Tab` to switch tabs. Click a tab’s close button to close it.
Each tab has its own draft, conversation, agent panes and panel state.

## Find or export a conversation

- Press `Ctrl+S` to open session history. Select a conversation to reopen it.
- Run `/rename` to name the current conversation or `/export` to write its
  transcript to Markdown in the project directory.
- Use the history menu on a user message to revert or fork at that message.
  A fork opens in another tab. Use `/undo` to reverse the last supported
  revert. See [Use conversation history](../harnesses.md#use-conversation-history)
  for native and ACP behavior.

Native OpenCode and Kilo list their own provider sessions. To switch sources,
see [Resume a native session](../harnesses.md#resume-a-native-session).

## Open the panels

| Key | View |
| --- | --- |
| `Ctrl+B` | Toggle the left sidebar. |
| `Ctrl+S` | Session history. |
| `Ctrl+F` | Project file explorer. |
| `Ctrl+U` | Usage dashboard. |
| `Ctrl+P` | Toggle the right panel. |
| `F1` / `F2` / `F3` / `F4` | Subagents, Bash, TODOs, or the overview in the right panel. |
| `←` / `→` | Step through history in the focused panel section. |
| `Shift+B` / `Shift+N` | Cycle the subagent queue. |
| `Ctrl+Alt+L` | Focus the subagent list. |

Drag either divider to resize its panel. The header shows the working
directory and branch. Use `F10` for the application menu and `Ctrl+K`
for the full shortcut guide.

## Work with files

Open the explorer with `Ctrl+F` and right-click a row. The menu offers
**Open in editor** for files, **Copy relative path**, **Copy absolute path**,
**Add to .gitignore**, and **Delete**. Navigate with the mouse, arrow keys,
or `j`/`k`. Press `Enter` to run the action or `Esc` to close the menu.
Deletion asks for confirmation. Deleting a symlink removes the link itself.
