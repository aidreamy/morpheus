# Harnesses, modes and Managers

[Usage](README.md) · [Terminal panes](tui/agents.md) · [Desktop panes](gui/agents.md)

Focus the main chat with `Alt+0`, then run `/harness`. Choose Morpheus, an
installed ACP agent, or an available native server. Finish active turns and
queued prompts before switching. Use `/models` when the selected agent
advertises model options.

Morpheus and ACP can switch the primary harness in the current local
conversation. Native OpenCode and Kilo have their own session histories. In
the terminal, selecting a different native source opens a draft for that
source. On the desktop, Morpheus selects a matching native tab for that
workspace or opens a new one.

## Modes

Press `Tab` in the chat composer to cycle the available modes for the focused
agent. This table describes the behavior of the Morpheus harness.

| Mode | Use it to… |
| --- | --- |
| **Build** | Work with the full tool set. Operations that require permission can prompt for approval. |
| **Ask** | Investigate with the Morpheus read-only tool set. |
| **Yolo** | Run a Build turn with tool permission prompts automatically approved. |
| **Manager** | Assign work to agents and verify their results. Morpheus restricts writing tools and blocks common filesystem-writing shell commands in this mode. |
| **Command** | Run a shell command directly through Morpheus. The transcript shows the command and output, while model context excludes them. |

The primary Morpheus composer cycles Build → Ask → Yolo → Command, with
Manager between Yolo and Command when coordination is available. External
primary harnesses offer Build and Yolo, plus Manager when available.
Command still runs through Morpheus. Select Morpheus for Ask in the primary
chat. Pane mode controls offer Build, Ask and Yolo. External agents use the
modes and permission options exposed by their transport.

## Resume a native session

1. Select OpenCode or Kilo with its **Native** transport in `/harness`.
2. Open session history with `Ctrl+S`. In the terminal, `/sessions` opens the
   same panel. Use `Tab` with focus in history to cycle available sources.
3. Select a session from the provider’s list for that workspace. The sidebar
   keeps the provider’s history separate from the local Morpheus history.

If a previously bound provider session is unavailable when you send a prompt,
Morpheus can open a fresh provider session and ask you to resend.

## Use conversation history

Use a user message’s history actions to revert or fork where supported.
A fork keeps the conversation up to that message and starts with a fresh
pane roster. With native OpenCode or Kilo, the provider creates its own
branch when you send the first prompt in the fork. With ACP, Morpheus sends
the new provider session a summary of the retained conversation. A local
revert or `/undo` also uses a summary when needed to restore that context
to an external harness.

For native OpenCode and Kilo, the message actions can show a provider diff or
ask the provider to restore its snapshot. Review the confirmation before
restoring. Run `/compact` to summarize the bound native session where
supported. For ACP, Morpheus forwards `/compact` when the agent publishes it.
Use the agent’s own controls when it handles compaction separately.

## Coordinate workers with Manager mode

1. Open `/agents` and add workers. Focus the main agent with `Alt+0` and
   select **Manager** if you want the primary chat to coordinate them.
2. To use a pane as the sole Manager, focus it with `Alt+1`–`Alt+9` and run
   `/manager`. Run it again to demote that pane. The primary chat takes over
   when the last Manager pane is demoted.
3. To add a Manager alongside others, run `/manager add` from the pane. Pick
   its workers by name or label. In the terminal, press `Space` to toggle a
   worker and `Enter` to confirm. On the desktop, click the rows or use the
   arrow keys and `Enter` to toggle them, then choose **Apply scope**.
4. Use `/manager edit` to adjust a pane’s assignments. A worker has one
   Manager for direct delegation. Assign a scope to an exclusive pane Manager
   before enabling the primary Manager alongside it. Finish or stop affected
   turns before transferring a running Manager’s role.

External Managers use Morpheus’s MCP tools to discover their workers and
peers, send tasks and retrieve reports by receipt. A peer request creates a
workflow shared by the sender and recipient. Include any other Manager that
should receive follow-up tasks. Participants can post clarifications,
blockers and artifact references without starting a new turn. The session
remembers harness selection, confirmed backend sessions and worker
assignments. A report can be opened by receipt after reopening a session.
Tasks still awaiting a report when the session exits show as interrupted.

## Set agent confidence

Focus an external pane and run `/confidence` to choose its level. To set a
known pane directly, use a command such as `/confidence claude#2 high`.
Supported levels are `low`, `medium`, `high`, `max` and `reset`. Use the pane
ID shown by the selector when several panes share a harness.

Ratings are shared for the same agent and confirmed model. A rating for an
unconfirmed model stays with the pane. Managers use the rating when
delegating. The pane’s mode governs approval prompts.

## Harness compatibility

The picker lists installed harnesses and configured custom ACP agents.
Model selection, resume, tools and permissions depend on the provider and
transport. A Manager scope controls Morpheus delegation. The external harness
controls its own file and shell permissions.

These examples record verified workflows for particular versions.

| Harness and transport | Verified workflow |
| --- | --- |
| Morpheus | Local Command mode, session replay, pane roles and scoped peer requests in regression tests. |
| OpenCode 1.19.5 Native | Primary chat and desktop Manager delegation to ACP workers. |
| OpenCode 1.19.5 ACP | Session setup, MCP discovery and a turn with a local model fixture. The live model prompt timed out. |
| Kilo 7.8.32 Native | Desktop primary chat and Manager delegation with a local model fixture. |
| Kilo 7.8.32 ACP | Desktop primary chat and worker turns delegated from a native OpenCode Manager. |
