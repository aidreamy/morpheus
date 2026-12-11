# Desktop GUI

## Primary harness and Managers

Use **Alt+0** to focus the primary chat and enter `/harness`. Search for
Morpheus, an installed ACP agent, or a native server, then select a row.
The chosen harness runs the primary chat and its logo appears above the
conversation. Press **Tab** or click the mode preview to cycle through the
available modes. Manager can delegate to this tab's workers. Command runs
local Bash through Morpheus and leaving it returns to the chosen harness.
External harnesses control their own tools and publish the approvals their
transport supports. Manager grants apply to Morpheus delegation.

Focus an agent pane with **Alt+1** through **Alt+9** and enter `/manager`
to make it the sole Manager. Run it again to demote that pane.
The main chat returns to Manager when no other Managers remain.
To keep other Managers active, use `/manager add`
and search by agent name or pane label. Click the worker rows or use the
arrow keys and **Enter** to toggle them. Choose **Apply scope** to confirm.
`/manager edit` opens the same picker with current assignments selected.
Assign a scope to an exclusive pane Manager before activating the primary
Manager alongside it.

Managers can request a task from another Manager and read its report while
each coordinates its own workers. Participants can post clarifications,
blockers, and artifact references on a peer task. The session remembers
the harness and assignments when reopened. An external Manager can look
up saved reports by receipt.
Use `/models` once the external harness advertises model choices. Use the
harness's own controls for its compaction and rewind operations.

When a saved provider session is unavailable, the chat opens a fresh context
and asks you to resend the prompt. Finish active turns and queued prompts
before switching harnesses. See [harness compatibility](tui.md#harness-compatibility)
for the verified transport and permission behavior.

## Agent confidence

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
| Run a shell command directly | Focus the main chat and cycle to Command. The GUI and TUI share the execution path and keep shell input and output out of model context. |
| Revert or fork a main conversation | Open a user message's history menu. Fork opens the conversation prefix in a new tab with its own harness context. Revert and `/undo` manage Morpheus checkpoints. |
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
