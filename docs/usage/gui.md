# Desktop GUI

## Launch and basic layout

The desktop application is the `morpheus-gui` binary. It is not part of the
published terminal archives. Build it from source with the `gui` Cargo feature:

```sh
cargo run --features gui --bin morpheus-gui
```

Each tab owns its own chat and draft. Open, switch and close tabs with the
mouse or with the shortcuts below. A tab keeps its own harness context,
streaming output, cancellation and approvals, and its own panel state.

| Action | Shortcut |
| --- | --- |
| New chat tab | **+** button or `/new` |
| Close current tab | Close button on the tab |
| Next / previous tab | `Ctrl+Tab` / `Ctrl+Shift+Tab` |
| Toggle slash command palette | `Ctrl+Shift+P` |
| Toggle keyboard shortcut guide | `Ctrl+K` |
| Show help for the focused Issues metric card | `Ctrl+H` |
| Toggle application menu | `F10` |

Type in the composer and press **Enter** to send or queue the prompt. Sent
prompts render as a scrollable transcript with Markdown, tool cards and
images. The reader keeps its scroll position through streaming and completion.
A retry replaces the previous partial reply; an unreplaced attempt is discarded
when the turn ends. The layout fits narrow windows: the composer, command
menus, model picker and approval controls stay inside the window, and a long
draft scrolls inside the prompt. The model picker opens above the composer so
the draft stays visible and is restored when the picker closes.

New desktop chats start in the last mode saved in `setup.json`; the terminal
shares that saved mode. On X11, the input layer decodes Latin-1 compound
text so accented characters can be composed and committed in the prompt.

## Sidebar and right panel

The sidebar is resizable and starts closed. Toggle it with `Ctrl+B`. It
contains three views:

| View | Shortcut | Contents |
| --- | --- | --- |
| Session history | `Ctrl+S` | Saved desktop conversations from the shared session store. |
| File explorer | `Ctrl+F` | Project tree with file/folder icons, indentation guides, and git and diagnostic markers on the right edge. |
| Usage dashboard | `Ctrl+U` | Usage summaries recorded in the shared usage ledger. |

The right panel starts closed and keeps its state per chat. Toggle it with
`Ctrl+P`. It shows agent panes, subagent activity, Bash history and TODO
snapshots. Bash and TODO blocks also appear in the transcript, and each
subagent's activity and final report land in its own card.

| Key | Action |
| --- | --- |
| `F1` | Show subagents. |
| `F2` | Show Bash. |
| `F3` | Show TODOs. |
| `F4` | Return to the overview. |
| `←` / `→` | Step history in the focused section. |
| `Shift+B` / `Shift+N` | Cycle the subagent queue. |
| `Ctrl+Alt+L` | Return to the focused subagent list. |

Drag the dividers to resize the side panels. The header shows the working
directory and branch. `F10` opens the application menu: **Tools**,
**Providers**, **Issues**, **Download** and **Settings**. An item that is not
available in this build is marked **Terminal only**.

## Desktop settings

Open `/settings` from the composer or **Settings** in the application menu.
Settings are grouped into searchable categories with a **Search settings**
field:

- General
- Automation
- Models & caching
- Environment
- Integrations
- WhatsApp
- Voice (in builds with voice support)

Each category uses inline controls and focused editors. Configuration and
validation are shared with the terminal. Changes apply to subsequent turns.
Editing or removing a provider updates its registration and credential
records consistently.

### GitHub settings

Scroll below the Issues dashboard and choose **Open Issues settings** to open
the **Integrations** category. The GitHub fields used by `/issues` appear there.

- **GitHub repository** - repository for the Issues dashboard. Leave blank to
  use the chat's GitHub origin.
- **GitHub account** - opens the account dialog. Connect with OAuth Device
  Flow, or save a manual access token in the OS keyring. The connected GitHub
  account takes precedence over a manual token. You can disconnect the account
  or clear the saved token.
- **Always ask for GitHub approval** - require confirmation before sending a
  GitHub report to the agent. Turn it off to use the allowlist.
- **GitHub identities** - typed allowlist of trusted GitHub accounts. Each
  name is validated before it is saved.
- **Issues destination** - start a new background session, open a new visible
  session tab, open a new agent pane in this chat, or run an external agent
  directly in the background with a log file.
- **Issues harness** and **Issues mode** - choose the harness and mode for new
  work. **Morpheus** is the default for new sessions and agent panes.
  **Auto (Router → Fallback Issues)** follows the harness chain from the
  terminal `/router` fallback tab. **External agent in background** requires
  an installed external harness. It supports **Build** and **Yolo**. Build
  declines requests that need approval. Use an agent pane for interactive
  approval or **Ask**.

Optional fields show **Add** or **Edit** according to whether a value is
already saved.

## Issues dashboard

`/issues` opens the GitHub Issues dashboard in the desktop app. It is
available from the slash command picker and the application menu. The
dashboard shows repository activity, monthly history, evidence and drafts, and
it previews rules for `AGENTS.md` with a patch when the file already exists.
Use **Open reports** to read an issue or PR review and **Show more reports** to
expand the list. **Edit draft** opens a local editor. **Save draft** returns to
the report for **Review & send**.
Use the **!** in each metric card or focus the card and press `Ctrl+H` to see
its chart and action guide.

Define the patterns tracked by **Recurring practices** in a project or global
catalog. Keep the card disabled for public repositories and repositories that
accept reports from untrusted contributors. Spam can distort findings and history
in this temporary implementation. The [Recurring practices guide](issue-practices.md)
covers the file format and rule previews. Its [known spam limitation](issue-practices.md#known-spam-limitation)
explains how to keep the card disabled.

Collection, credentials, history and checkout validation are shared with the
terminal dashboard; see [Issues dashboard](tui.md#issues-dashboard) for the
cards and counts.

The report shows the configured destination before sending. Review shows the
resolved destination and applies the GitHub approval policy. A new background
session appears as a tab while the current tab stays selected and writes its
turn output to a log file under `issues/logs/` in the data directory. A new
visible session appears as a tab and becomes the selected tab. A new agent
pane always opens a fresh pane with the selected external harness so you can
see the turn and respond to its requests. Reports never reuse an existing
chat, pane, or session. The report keeps the mode shown at review and is
verified when its turn starts.

## Agent panes and drag-and-drop layout

The sidebar lists internal and external agents and keeps each agent's
individual input. Drag an agent from the sidebar into the chat to split the
chat into panes. The agent keeps its session. The shared composer routes to
the focused pane and shows the focused agent; its serving details appear in
the footer.

- **Dock a pane** - drag the agent logo from its pane back to the sidebar.
  The sidebar reveals during the drag when closed, and the agent keeps its
  session and input when it returns.
- **Swap panes** - drag a pane header onto another pane. The divider positions
  stay in place and the dragged agent gets focus.
- **Resize panes** - drag the divider between two panes. The shared composer
  stays in place.
- **Expand a delegated pane** - double-click it to fill the whole chat area.
  The other panes keep running but are hidden. Double-click again to restore
  the split. Adding or removing a pane clears the expansion. An expanded pane
  uses the main chat transcript and mode-aware prompt, so you can switch modes
  while working with it; the compact side panel keeps its draft and mode.
- **Focus panes** - `Alt+0` focuses the main agent, `Alt+1`–`Alt+9` focus an
  agent by its roster number, and `Ctrl+O` expands or restores the agent in
  the sidebar.
- **Hide and restore panes** - `Ctrl+D` hides the focused pane without
  deleting its bound session. `Ctrl+Z` outside the prompt restores the most
  recently hidden pane at its old position; inside the prompt, `Ctrl+Z`
  remains the edit undo.
- **Horizontal scroll** - when the panes are wider than the chat area, a
  horizontal scrollbar appears below them. Drag its thumb with the mouse.
  Click or focus the scrollbar to scroll horizontally with the mouse wheel;
  clicking a pane moves focus out of the scrollbar, so the wheel scrolls the
  pane vertically again.

Tabs and panes show when they are waiting for an answer or a permission. A
clickable indicator, or `Ctrl+Shift+A`, reveals the pending request without
changing normal tab navigation.

## Composer

| Key | Action |
| --- | --- |
| `Enter` | Send or queue the prompt. |
| `Shift+Enter` / `Ctrl+J` | Insert a new line. |
| `Ctrl+Z` | Undo the prompt edit. |
| `Ctrl+Y` / `Ctrl+Shift+Z` | Redo the prompt edit. |
| `↑` / `↓` at the draft edge, `Ctrl+↑`/`↓` | Browse sent messages in every prompt. |
| `Ctrl+T` | Expand or collapse the reasoning blocks of the current conversation. |
| `Ctrl+W` / `Ctrl+Backspace` | Delete the word before the caret. |
| `Ctrl+←` / `Ctrl+→` | Move the caret by word. |
| `Ctrl+C` | Copy the selection, or clear the prompt when nothing is selected. |
| `Ctrl+V` | Paste text, or attach a copied image or an image path. |
| `Tab` | Cycle the composer mode. |

Attached images appear as removable thumbnails and are sent as user images on
the next turn. The composer also permits images for agent prompts and forwards
the attached bytes when submitting to a pane.

A control band sits above the composer. On hover it shows `/models` and
`correct` as plain labels that brighten under the pointer; the model label
moves to the right of the band. `/models` opens the model list exactly where
typing the command would. `correct` runs the shared prompt correction on the
whole prompt; an empty draft or a failure shows a toast. The GUI has no
shortcut or cancel path for prompt correction.

The raised prompt tab shows the provider, model, and reasoning level, with the
reasoning level right after the model. The tab updates as focus moves between
agents.

Prompts can be queued for the next request or the next turn in chats and
agent panes. A queued message keeps its place while it is edited, delivery is
deferred during the grace window, and a running request is retired when its
acknowledgment arrives.

## Transcript and agent interaction

- **Tool cards** - themed cards render Markdown, file output and diffs.
  Running calls animate, pause while waiting for user input, and show search
  progress as matches arrive. Both the textual output and a diff are kept when
  the primary ACP harness sends them in the same update.
- **Generic tool calls** - calls without a dedicated card render as a generic
  card and keep their results in the session transcript.
- **Reasoning** - streamed reasoning blocks are collapsible, with a graphical
  disclosure button that works with mouse and keyboard. `Ctrl+T` toggles every
  block in the current conversation. Reasoning is preserved in live and
  restored transcripts.
- **Questions** - the question tool opens in the chat with inline choices,
  custom responses, required fields and cancellation.
- **Permission approvals** - requests offer a one-time approval, a remembered
  allow action, and denial.
- **Agent activity** - an animated Aidreamy logo shows at the end of native
  and ACP transcripts while a turn is active, and follows the stream cursor.
  The activity state appears directly above the active prompt, aligned with
  the editor text.
- **Agent cards and logos** - built-in agents show bundled logos in panes, the
  picker and subagent activity. Morpheus and user-defined agents are
  identified by name, with branded names in tooltips. The Morpheus pane shows
  a card with its mode, model and tools.
- **Images in history** - images are persisted in desktop chat messages and
  shown inline in the transcript. They also appear in delegated panes and are
  recovered when replaying ACP and OpenCode sessions. Reverting a message
  restores its PNG attachments to the composer when the draft is empty.

## Explorer, shortcuts and feedback

Right-click a file or directory in the desktop explorer to open its context
menu. It contains the same items as the terminal explorer: **Open in editor**
(files only), **Copy relative path**, **Copy absolute path**, **Add to
.gitignore**, and **Delete**. Navigate with the arrow keys, `j`/`k` or the
mouse, and confirm with `Enter` or a click. `Esc` or a click outside dismisses
the menu. The menu flips left or up near the window edge, closes when the tab,
sidebar view, route or dialog changes, and returns focus to where it came
from. Deleting asks for confirmation with **No** selected by default; deleting
a symlink removes the link, not its target.

`Ctrl+K` opens the keyboard shortcut guide. It lists the desktop shortcuts
grouped as **General**, **Chat and agents**, **Left panel** and **Right
panel**, and restores the previous focus when it closes. `Ctrl+Shift+P` toggles
the slash command palette.

`Esc` and `Ctrl+X` interrupt the focused agent. When no turn is active,
`Ctrl+X` reaches the editor for a cut operation.

Transient feedback appears in a toast stack/overlay instead of the prompt
notice row. Toasts use the theme signal colors for info, success, warning and
error. Harness toast events render as real toasts, while terminal turn errors
stay in the transcript. Explorer actions, worktree commands, session switching
and deletion, compact/export, command validation and agent-loop interruptions
report through toasts.

## Themes and avatars

`/themes` opens a persistent theme picker backed by the same theme registry
as the terminal. The desktop ships a dedicated Morpheus palette with black
surfaces, subtle borders and neutral interaction states. The palette themes
the chat, Markdown, menus, dialogs and settings, and semantic colors adapt so
text, code, controls, explorer entries and agent logos stay legible in every
theme.

Mode avatars are animated halftone versions of the shared mode shapes. Cycle
them with `Tab` or a click. The selected avatar's color drives the prompt
borders, and both prompt layers share a translucent black fill.

## Picker search

The desktop `/themes`, external agent model list, `/harness`, `/manager` and
agent pickers share a search field. It focuses when the picker opens, filters
the rows, resets the selection on each real edit, keeps the highlight inside
the visible rows, and clears on every open. When no agent matches, the picker
says so.

## Voice and sessions

In builds with the `speak` feature, `/voice` toggles automatic speech and
`Ctrl+Shift+Y` speaks the latest answer. Audio is generated on demand or in
the background through the shared speech daemon. Playback controls live
in the transcript, and generated clips are linked to their saved answers. The
desktop download route opens from `/download` or **Download** in the
application menu. It groups text-to-speech (speak builds) and speech-to-text
(listen builds) bundles, keeps the running download's spinner and progress in
the route, and marks installed bundles in place. The voice bundle reference is
in [Voice](../voice/README.md).

Session locks stay alive while turns and writes finish. Existing pane bindings
are preserved during lock contention, live context associations are recorded
for the asynchronous history writer, and session titles are generated in the
background.

## Slash commands

The desktop composer offers the shared command catalog. Commands that take
arguments are handled before a chat message is submitted. Unsupported
terminal-only commands (`/background`, `/wallpaper`, `/spinner`, `/bell`) show
a toast saying they control the terminal interface. `/compact` works with
Morpheus and native OpenCode. For native OpenCode, the server summarizes the
bound session between turns. For other external primary harnesses, Morpheus
forwards `/compact` when the harness publishes it and shows a warning when
compaction must be started from the harness's own controls.

Desktop routes include `/providers`, `/router`, `/settings`, `/tools`,
`/toolcall`, `/issues`, `/themes`, `/models`, `/harness`, `/manager`,
`/agents`, `/worktree`, `/cwd`, `/confidence`, `/rename`, `/export`,
`/compact`, `/undo`, `/new` and `/voice`. Rename, tool-call mode and reasoning
effort open in overlays that keep the chat draft and mark the active choice.
Git worktrees can be listed, attached and left from a desktop chat, and the
worktree directory applies to later turns in the same tab.

With an external primary harness or external agent pane, the slash menu merges
Morpheus commands with the commands published by the agent. Commands without a
local equivalent keep the agent's exact spelling. `/models` opens the agent's
model config box when model choices are advertised, and equivalent spellings
such as `/model` or `/llm` map to the same box. Other published commands are
dispatched verbatim with their arguments; permission toggles are hidden and
local Morpheus commands keep their local behavior.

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
Use `/models` once the external harness advertises model choices. Revert,
Fork and `/undo` work from the
local transcript. With the native OpenCode or Kilo transport, Fork calls
the server on the branch's first turn and reports a failure if the server
cannot complete the fork. Forks over ACP use a summary of the kept history
for every agent. Revert and `/undo` also use the summary handoff.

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
- The TUI supports prompt steering for running turns and reverting or
  forking a pane's own conversation.
- The TUI also builds ACP provider and reasoning controls. The GUI uses the
  model picker and any additional controls the agent exposes as commands.
- Programmatic coworker worktree changes and context compaction still use the
  TUI dispatcher. The GUI exposes manual worktree bindings and Morpheus
  compaction through its slash menu.
- Terminal presentation settings (wallpaper, background, spinner, bell and
  conceal mode) remain terminal workflows. Prompt correction is available in
  both interfaces through their prompt controls, but the TUI's right-drag
  selection gesture and cancel path remain TUI-only.
