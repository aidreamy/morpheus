# Slash command reference

[Terminal UI](tui.md) · [Desktop GUI](gui.md)

Type `/` in the composer and keep typing to filter the menu. On the desktop,
`Ctrl+Shift+P` also opens the command picker. Commands act on the focused chat
or pane when applicable. `Alt+0` focuses the primary chat.

## Sessions and agents

| Command | Action |
| --- | --- |
| `/new` | Start a new session. On the desktop this opens a tab. |
| `/sessions` | Open terminal session history. Use `Ctrl+S` on the desktop. |
| `/rename` | Rename the current session. |
| `/export` | Write the session transcript to Markdown in the project. |
| `/undo` | Undo the last supported conversation revert. |
| `/harness` | Select the primary chat’s harness. |
| `/agents` | Open the agent picker. In the terminal, it restores a parked split first. |
| `/manager` | Toggle the focused pane’s coordination role. Use `add` for a scoped Manager and `edit` to change its worker assignments. |
| `/confidence` | Pick an external agent and confidence level, or pass its ID and a level such as `/confidence claude#2 high`. |
| `/worktree` | Bind a Git worktree. Use `add <branch>`, `add <path> <branch>`, `list` or `exit`. |
| `/cwd` | Pane only. Report its directory, set an override with a path, or clear it with `reset`. |
| `/compact` | Summarize current context when supported by the harness. |
| `/skill` | Open skill selection. Use `/skill:<name>` to select a named skill. |
| `/issues` | Open the [GitHub Issues dashboard](issues.md). |

## Providers, tools and appearance

| Command | Action |
| --- | --- |
| `/providers` | Add a provider or update its key. |
| `/models` | Choose the model and supported reasoning options for the focused agent. |
| `/router` | Configure model fallback chains. The terminal also provides prompt correction and **Fallback Issues** tabs. |
| `/settings` | Open persistent settings. |
| `/tools` | Enable or disable internal tools. |
| `/toolcall` | Choose native structured tool calls or inline JSON tool calls. |
| `/download` | Install models supported by the build. The desktop route covers speech bundles. Terminal builds can also offer ONNX decision and embedding bundles. |
| `/themes` | Choose a theme. |
| `/voice` | Toggle automatic spoken output in builds with `speak`. |
| `/background` | Terminal only. Toggle use of the terminal’s own background. |
| `/wallpaper` | Terminal only. Set ASCII art using `default`, an image path with optional `x,y` offset, or `off`. |
| `/spinner` | Terminal only. Choose the agent-loop spinner. |
| `/bell` | Terminal only. Toggle the completion bell. |

## External harness commands

The command picker combines Morpheus commands with those advertised by the
focused external agent. It displays provider commands with their published
spelling and forwards their arguments. Model aliases such as `/model` or
`/llm` open the agent’s model options if available. Local commands keep
their Morpheus behavior, and the picker hides provider permission toggles.
See [Harnesses and Managers](harnesses.md) for mode and history behavior.
