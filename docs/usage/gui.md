# Desktop GUI

Use **Alt+0** to focus the main chat. Press **Tab** or click the mode preview
to select Manager. Manager can delegate to the current tab's panes and read
their results. A pane's own mode cycles through Build, Ask and Yolo.

Focus an external agent with **Alt+1** through **Alt+9**, then enter
`/confidence` to choose a level. You can also enter
`/confidence claude#2 high` or `/confidence claude#2 reset` from the main
composer. Use the ID shown by the selector when several panes run the same
agent. Ratings are shared by agent and model. If the model is still
unconfirmed, the rating stays with that pane. The coordinator uses the rating
when delegating, and approval prompts follow the pane's selected mode.

## Terminal parity audit

| Workflow | Desktop support |
| --- | --- |
| Coordinate panes from the main chat | Manager delegates through `agents_call`. Each tab owns its coworker registry and request queue. Shared tasks appear in the right panel. |
| Rate the agent serving a pane | The pane's slash menu opens `/confidence`. The same command accepts an agent ID, level and reset. Both interfaces use the same settings and model profile. |
| Select a pane's mode and use its commands | Build, Ask and Yolo are available in both pane layouts. The menu lists the commands published by the focused ACP agent and opens `/models` when it advertises model choices. Morpheus panes have their own `/models`, `/compact` and `/export` commands. |
| Bind or resume a pane | `/worktree` acts on the originating pane. `/cwd` takes precedence over the worktree path. Session history restores the roster, modes, directory bindings and available conversation history. Restored panes appear in the sidebar. |
| Run a shell command directly | With zero panes open, the main chat's mode cycle includes Command. The GUI and TUI share the execution path and keep shell input and output out of model context. |
| Revert or fork a main conversation | Open the message menu on a user message. You can revert to the point before that prompt or fork the history into a new tab. `/undo` restores a revert checkpoint. |
| Toggle automatic speech | `/voice` is available in builds with the `speak` feature. |

## Remaining differences

- The terminal has a model and voice bundle installer and a recall database
  management view. Those workflows still use the TUI.
- The TUI supports prompt steering for running turns, hiding and restoring
  individual panes, and reverting or forking a pane's own conversation.
- The TUI also builds ACP provider and reasoning controls. The GUI uses the
  model picker and any additional controls the agent exposes as commands.
- Programmatic coworker worktree changes and context compaction still use the
  TUI dispatcher. The GUI exposes manual worktree bindings and Morpheus
  compaction through its slash menu.
- The TUI's prompt-correction controls and terminal presentation settings
  (wallpaper, background, spinner, bell and conceal mode) are still
  terminal workflows.
