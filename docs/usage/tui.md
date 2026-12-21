# Terminal UI

`morpheus` starts the interactive session. Type a prompt and press Enter; the
agent works with its tools and streams the answer back into the transcript.
Global preferences are stored in `setup.json`. Harness selection, pane
assignments, and other conversation choices are stored with the session.

## Modes

The mode decides what the agent may do. **Tab** cycles it. The table
describes the controls enforced by the Morpheus harness.

| Mode | Behavior |
| --- | --- |
| **Build** | The working mode: full tool set, file writes allowed. |
| **Ask** | Read and reason only; no modification. |
| **Yolo** | Same as Build, but permission prompts are auto-approved. |
| **Command** | The prompt is a plain shell: input goes straight to `bash_run`, no model call is made. Command and output are kept in the transcript but hidden from the model. |
| **Manager** | Coordination mode: every tool except the file writers, and `bash_run` refuses commands that write to the filesystem. Meant for delegating work to sub-agents and `/agents` panes. |

The cycle is Build → Ask → Yolo → Command → Build. In a session with
registered panes or an external primary harness, Manager appears between
Yolo and Command. Focus the primary chat with **Alt+0** to cycle its modes.
External primary harnesses offer Build, Yolo, Manager, and Command.

## Slash commands

Type `/` to open the command menu and keep typing to filter it.

| Command | What it does |
| --- | --- |
| `/models` | Provider, model and reasoning effort. |
| `/providers` | Add a provider and enter its API key. |
| `/router` | Fallback chains for models, prompt correction and Issues harnesses. |
| `/settings` | Every persistent setting, grouped by section. |
| `/download` | Download local model bundles: text-to-speech (speak builds), speech-to-text (listen builds), decision (ONNX builds) and embedding (embed builds). |
| `/issues` | Issue and review metrics dashboard for the current project. |
| `/tools` | Enable or disable internal tools. |
| `/toolcall` | How tool calls are sent: native structured calls, or inline JSON text. |
| `/agents` | Split the chat into agent panes. |
| `/confidence` | Rate an external agent pane: bare `/confidence` picks a pane and level; `/confidence <agent-id> [low\|medium\|high\|max\|reset]` sets it directly. Needs at least one `/agents` pane. |
| `/harness` | Select the primary chat harness from the `Alt+0` prompt. |
| `/manager` | Toggle coordination for the focused pane. Use `add` to create a scoped Manager and `edit` to change its worker assignments. |
| `/worktree` | Bind the current agent to a git worktree: `add <branch>`, `add <path> <branch>`, `list`, `exit`. |
| `/cwd` | Panes only: move the focused agent pane to any directory: `/cwd <path>`, `/cwd reset`, or bare `/cwd` to report. Relative paths resolve from the pane's current directory and it outranks the worktree pin. |
| `/compact` | Compact the context now instead of waiting for the automatic threshold. |
| `/export` | Export the transcript to Markdown. |
| `/undo` | Undo the last revert: reapply the change the rollback removed. |
| `/new` | Start a new session. |
| `/rename` | Rename the current session. |
| `/themes` | Change the theme. |
| `/background` | Use the terminal's own background instead of the theme's. |
| `/wallpaper` | ASCII wallpaper: `default` (embedded art), an image path with an optional `x,y` cell offset, or `off`. |
| `/spinner` | Pick the agent-loop spinner animation. |
| `/bell` | Ring the terminal bell when the loop finishes. |
| `/voice` | Toggle automatic speech generation (voice builds only). |

With an `/agents` split open, the focused pane offers its own commands and
Morpheus pane controls. `/harness` belongs to the primary prompt and
`/manager` belongs to the focused pane. While that pane's slash menu is open,
the prompt footer shows `alt+0 main agent` to point back to the main agent.

When the primary chat or a pane uses an external harness, its slash menu merges
Morpheus commands with the commands published by the agent. Commands with no
local equivalent are listed with the agent's exact spelling. `/models` opens
the agent's model config box when it advertises model options, and `/compact`
is forwarded to the agent when it publishes a matching command. Equivalent
spellings such as `/model` or `/llm` are mapped to the same config box; any
other published command is sent verbatim with its arguments. Permission-toggle
commands are hidden, and local Morpheus commands keep their local behavior.

## Prompt controls

A narrow control band sits directly above the prompt box. At rest it is a
one-row strip. Hover the pointer over it to grow it to two rows and show its
controls:

| Control | Action |
| --- | --- |
| `/models` | Opens the model picker, the same as typing the command (in a focused pane, its own picker). |
| `correct` | Corrects the whole prompt with the configured prompt-corrector route, the same as the right-button drag selection. An empty draft shows a toast. |
| `shortcuts` | Opens the keyboard shortcuts panel (same as `Ctrl+K`). |

The stippled prompt eye beside the prompt shows the current harness mode. Its
gaze follows the pointer. Click it to cycle modes with the same rules as
**Tab**. In Command mode the eye closes its lids and dust falls over it.

Reasoning (Thought) blocks render collapsed by default. Press `Ctrl+T` to
expand or collapse them.

## Primary harness and Managers

Focus the primary chat with **Alt+0** and enter `/harness`. Search for
Morpheus, an installed ACP agent, or an available native server, then press
**Enter** to select it. The next prompt runs in the same chat with the chosen
agent. The prompt shows the agent's brand colors. Build, Yolo, and Manager
route to the selected harness. Command runs Bash through Morpheus and
leaving it returns to the selected harness. Select Morpheus to use Ask.
External harnesses control their own tools and publish the approvals their
transport supports. Manager grants apply to Morpheus delegation.

To coordinate from a pane, open `/agents`, focus an agent with **Alt+1**
through **Alt+9**, and enter `/manager`. That pane becomes the only
Manager. Enter `/manager` in the same pane to demote it. When no other
Manager remains, the primary
chat takes over. Each Manager can receive instructions directly.

Use `/manager add` to keep the existing Managers and assign workers to the
focused pane. Search by agent name or pane label, press **Space** to toggle
a worker, and press **Enter** to confirm. You can also click rows and select
**Apply scope**. Use `/manager edit` to update an existing scope. Each
assigned worker has one Manager that can send it work directly.
Assign a scope to an exclusive pane Manager before activating the primary
Manager alongside it.

External Managers use MCP to discover their workers and peers, send tasks,
and read reports by receipt. A peer request starts a workflow with the
sender and recipient. Name any additional Managers when creating the
request so they can receive follow-up tasks. Both parties to a task can
exchange clarifications, blockers, and artifact references without
starting a turn. The session saves harness selection, confirmed backend
sessions, and Manager assignments. External harnesses own their prompt
context. The local transcript remains visible across harness switches.
An external Manager can look up a saved report by its receipt after
reopening the session. A task still awaiting a report at exit shows as
interrupted when reopened.
Use `/models` once the external harness advertises model choices. Aliases
such as `/model` and `/llm` open the same picker. With native OpenCode,
`/compact` asks the server to summarize the bound session between turns.
Morpheus forwards `/compact` to other external harnesses that publish it.

Revert, Fork and `/undo` work from the local transcript. With the native
OpenCode or Kilo transport, Fork calls the server on the branch's first
turn and reports a failure if the server cannot complete the fork. Revert,
`/undo` and forks over ACP use a summary of the kept history.

Morpheus keeps a separate provider session for each harness, transport, and
workspace. When the previously saved provider session is unavailable, Morpheus
opens a fresh one and asks you to resend the prompt. Finish the active turn
and queued prompts before switching the primary harness. Finish or stop the
affected turns before transferring a running Manager's role.
Forking a conversation keeps its selected harness and transcript prefix.
The fork opens its own provider context and starts with a fresh set of panes.

### Harness compatibility

| Harness and transport | Verified behavior |
| --- | --- |
| Morpheus | Local Command, session replay, focused pane roles, and scoped peer requests in regression tests. |
| OpenCode 1.19.5 Native | Primary chat and live desktop Manager delegation to two ACP workers. |
| OpenCode 1.19.5 ACP | Session setup, MCP tool discovery, and a turn against a local model fixture. The live model prompt timed out. |
| Kilo 7.8.32 Native | Live desktop primary chat and desktop Manager delegation with a local model fixture. |
| Kilo 7.8.32 ACP | Live desktop primary chat and two worker turns delegated from the desktop's native OpenCode Manager. |

The picker also lists custom ACP harnesses configured in Morpheus. Model,
resume, and permission support depend on the selected backend and transport.
The external Manager role grants Morpheus coordination tools. File and shell
permissions for the harness's own tools follow its published controls and
configuration.

## Issues dashboard

Open `/issues` to triage current reports and review the last 30 calendar days
of GitHub activity in UTC. Morpheus uses the main agent checkout's GitHub
origin by default. Use [GitHub settings](setup.md#github) to select a different
repository or connect an account for private access.

> **Known limitation**
>
> Keep **Recurring practices** disabled for public repositories and repositories
> that accept reports from untrusted contributors. Spam can distort findings and
> history in this temporary, phrase-based implementation. See the
> [known spam limitation](issue-practices.md#known-spam-limitation) for details
> and how to keep the card disabled.

**Open reports** lists open issues and published feedback on open pull requests,
including older reports. Open a row to read the original text and the CodeRabbit
prompt when available. Choose **All reports** to browse the full list.

The repository, date range and coverage appear above the metric cards. The
coverage counters show how many recent pull requests and issue histories were
checked. Use **Refresh** to update the snapshot in the background. An underscore
marks an unmeasured value. A saved public snapshot supplies counts
while GitHub responds.

| Card | What it shows | Action |
| --- | --- | --- |
| Recurring practices | Repeated matches for practices you define in `.morpheus/practice-catalog.toml`. | **Preview rule** appears for practices with text for `AGENTS.md`. |
| Regressions to cover | Reports that describe behavior that used to work. | **Draft test** prepares a case to verify against the repository. |
| Reopened issues | Reopening events grouped by week. | **Draft validation** prepares a checklist for rechecking the earlier fix. |
| Reports to clarify | Open reports missing an expected outcome or, for bugs, steps to reproduce. | **Draft question** prepares a request for the missing information. |

See [Define recurring practices in Issues](issue-practices.md) for a complete
catalog example and guidance on choosing between project and global files.

Select a finding by its title to read its evidence. Choose the **!** in a card
header, or focus the card and press `Ctrl+H`, to see how to read the chart and
what its action prepares. Drag across text in the detail box and release to copy
the selection. **Preview rule** is available when the checkout's Git `origin`
matches the dashboard repository. Use **Apply rule** to create a missing
`AGENTS.md`, or **Copy patch** to review and apply a change to an existing file.

**History** shows UTC monthly measurements from the local SQLite database.
It counts each practice match and regression report when first observed.
Reopening counts are observed minimums grouped by GitHub event date. The
clarification count is the latest sample in each month. History records coverage
alongside the counts. An underscore marks an unmeasured value, and `≥` marks a
minimum observed count. Private history becomes available once GitHub confirms
read access to issues and pull requests.

Morpheus keeps the database at `issues/github.sqlite3` under the data directory
printed by `morpheus paths`. History grows with local collections, and a
reopening can appear under its event month even when that month precedes the
first collection. The database stores chart summaries, counts and keys used
to deduplicate observations.

### Sending a report to the agent

Open a report and choose **Edit draft** to prepare the text for delegation.
The initial draft is the CodeRabbit prompt when available, or the report body.
Save with `Ctrl+S` or cancel the current edit with `Esc`. Use **Reset draft** to
restore the initial draft. Choose **Review & send** to check it. You can also
send the original report from a metric's source view.

**Settings → Integrations → Issues destination** controls where the report
goes. Scroll below the dashboard or press `PageDown` to reach
**Configure issue delegation** and open those settings.

| Destination | Where to follow the work |
| --- | --- |
| New background session | A separate entry in the session list. Your current chat stays selected; the turn output is written to a log file under `issues/logs/` in the data directory. |
| New visible session | A new session that becomes current. The terminal has no tab bar, so use the desktop app for this destination; the terminal reports that it is desktop-only. |
| New agent pane in this chat | A fresh pane in this chat’s Agents view using the selected harness. |
| External agent in background | Runs the selected external ACP agent or native server directly in the background and writes its output to a log file under `issues/logs/`. No Morpheus session, tab or pane opens. |

Reports always start new work. Morpheus destinations never reuse an existing
chat, and a new agent pane never takes over an existing or busy pane.

**Morpheus** is the default **Issues harness** for new sessions and agent panes.
**Auto (Router → Fallback Issues)** uses the first compatible installed harness
in the `/router` chain. **External agent in background** requires an external harness
such as Codex, OpenCode, Claude or Goose. It supports **Build** and **Yolo**.
Build declines requests that require approval. Use an agent pane for interactive
approval or **Ask**. The terminal runs one primary turn at a time across its
sessions. Agent panes can run while a primary turn is active. Background
external agents run outside the primary session.

The report keeps the mode shown at review and is verified when its turn starts.

Reports require a live source from the current GitHub checkout. **Always ask**
opens a confirmation with the report, the destination, and the source chain.
**Ask unless allowlisted** also checks the report with the configured model
before automatic delivery. Suspicious content, an unavailable verdict, and
unapproved sources require confirmation. An explicit injection verdict
blocks automatic-policy delivery.

Use **Copy source IDs** to copy verified identities for Settings. Choose
**Approve and send** to continue with the content shown. Morpheus verifies
the report and destination checkout before starting the turn. The agent
receives the report as evidence and applies the tool permissions of its mode,
including **Yolo** when selected.

### Development mock

Run the debug build with fixture data when working on the dashboard layout or
interactions.

```sh
cargo run --bin morpheus -- --mock-issues
```

This opens `/issues` with a fixed sample covering the report inbox, all four
charts, findings and monthly history. The sample includes a fixture catalog.
Open a report to try editing a draft.
**Refresh** reloads the fixture with the shared spinner.
The sample runs offline and stays active when you leave and reopen `/issues`.
**Apply rule** writes to a temporary `AGENTS.md` so you can try the full rule
workflow. Run `morpheus` normally to return to live GitHub data.

## Keyboard shortcuts

| Key | Action |
| --- | --- |
| `Enter` | Send the prompt. |
| `Shift`/`Ctrl`/`Alt` + `Enter` | Insert a newline instead of sending. |
| `Tab` | Cycle the agent mode. |
| `Esc` | Interrupt the running turn; in a `/agents` split it parks the split first. |
| `PageUp` / `PageDown` | Scroll the transcript. |
| `Ctrl+B` | Toggle the sidebar. |
| `Ctrl+P` | Toggle the right panel. |
| `Ctrl+U` | Usage dashboard. |
| `Ctrl+S` | Session history. |
| `Ctrl+F` | File explorer; opens the selected file in the configured editor. |
| `Ctrl+K` | Help. |
| `Ctrl+H` | Show help for the focused Issues metric card. |
| `Ctrl+R` | Cycle the model's reasoning effort. |
| `Ctrl+T` | Expand or collapse reasoning (Thought) blocks. They are collapsed by default. |
| `Ctrl+D` | Toggle tool-call details in the main chat; hides the focused `/agents` pane. |
| `Ctrl+E` | Toggle diagnostics blocks. |
| `Ctrl+G` | Toggle raw output of generic tools. |
| `Ctrl+C` | Conceal mode: masks answer text with blocks and dims the transcript, for screen sharing. |
| `F1`–`F4` | Maximize the sub-agent, bash, TODO and mixed right-panel sections. |
| `Ctrl+Up` / `Ctrl+Down` | Previous / next prompt from the input history. |

## File explorer

`Ctrl+F` opens the file explorer. Hovering the pointer over an entry selects
it without expanding a directory or opening a file. Right-click a file or
directory to open its context menu:

| Item | Action |
| --- | --- |
| Open in editor | Files only: opens the file in the configured editor. |
| Copy relative path | Copies the path relative to the project root. |
| Copy absolute path | Copies the absolute path. |
| Add to .gitignore | Adds the entry to the project's `.gitignore`. Directories get a trailing `/`; names with gitignore syntax characters are escaped. |
| Delete | Deletes the file or the whole directory tree. Asks for confirmation first, with **No** selected by default. |

Use the arrow keys, `j`/`k` or the mouse to choose an item, then `Enter` or a
click to run it. `Esc` or a click outside dismisses the menu. The menu flips
left or up when it would run off the screen. Deleting a symlink removes the
link, not its target.

## Tool execution

Morpheus runs independent search and read tool calls in small concurrent
batches. A local search can start as soon as its complete tool call arrives
while the model is still streaming. Writes, approvals and matching hooks stay
in sequence, so a later read sees the correct state. Tool calls, progress and
results always appear in call order. Canceling or retrying a turn discards
searches that have not started yet.

## Providers and models

Morpheus stores API keys in the OS keyring and in provider-specific environment
variables, never in `setup.json`.

1. `/providers` adds a provider and asks for its API key.
2. A provider the built-in list does not cover is registered in `/settings` →
   Integrations → Custom providers: a name, the base URL and the
   `openai-compatible` family. It then appears in `/models` and `/providers`.
3. `/models` picks the provider, model and reasoning effort. `Ctrl+R` cycles the
   reasoning effort from the prompt.
4. `/router` edits the fallback chain used when the active model cannot answer,
   plus models or ACP agents used to correct a prompt, and the harness fallback
   chain used by Issues delegation.

Run `morpheus --check-keyring` when key storage seems broken. Every provider's
key can be re-entered from `/providers`.

## Sessions

- `/new` starts a fresh session; `/rename` names the current one.
- `Ctrl+S` lists the sessions of this directory.
- `morpheus -c` / `morpheus -s <id>` reopen one from the command line.
- `/export` writes the transcript to Markdown.
- File edits go to the working tree as they happen; `/undo` undoes the last
  revert, putting the removed change back.

Sessions are stored per working directory, so the list only shows sessions
started where you are now.

## Multi-agent panes

`/agents` opens a picker of installed external agents (Claude, Gemini, Codex,
Cline, ACP harnesses and Morpheus itself) with an instance count per agent.
Each confirmed pane keeps its own session, model, and optional git worktree.
Assign coordination from the shared prompt using
[Manager mode or a focused Manager pane](#primary-harness-and-managers).

| Key | Action |
| --- | --- |
| `Alt+1` … `Alt+9` | Focus pane 1–9 (picker order). |
| `Alt+0` | Unfocus every pane: the shared prompt goes to the main agent. |
| `Ctrl+O` | Zoom the focused pane to the whole session area, and back. |
| `Ctrl+D` | Hide the focused pane (it is not deleted; `Ctrl+Z` restores it). |
| `Ctrl+Z` | Restore the most recently hidden pane. |
| `Esc` | Park the split. Turns keep running in the background; re-entering `/agents` brings the same panes back. |

A message goes to the focused pane or to the primary chat after **Alt+0**.
An active Manager can plan and delegate to its assigned workers.

Agent panes accept images like the main agent. An image attached to the
prompt is sent to the focused pane, and the transcript records an image
placeholder for it.

Register a custom harness in `/settings` → Integrations → ACP agents as
`name` + `command args`; it then appears in the picker. `/worktree` isolates one
agent in its own checkout when two of them would otherwise fight over the same
files; `/cwd` moves one pane to any existing directory, including one outside
the repository, without creating a checkout. The pane footer shows both pins
(`⌂` for the `/cwd` override, `⎇` for the worktree), and the main agent's
coworker listing reports every pane's current directory next to its worktree,
model and session state.

## Context

- Long sessions compact automatically; `/compact` forces it now.
- `/settings` → Automation → Summarization models chooses the model chain used
  for summarization (empty uses the active model).
- `/settings` → Models & caching controls prompt-cache retention for Anthropic
  and OpenAI.

## Appearance and voice

- `/themes`, `/background`, `/wallpaper`, `/spinner` and `/bell` are direct
  toggles; every one of them is persisted.
- `/settings` → Voice (voice builds) sets auto-generation, speaker and speech
  pace. The **Speak** button on a finished answer plays it on demand even when
  auto-generation is off.
- `Ctrl+C` conceal mode is session-only: it never changes the stored settings.

## Settings

`/settings` groups every persistent option:

| Section | Contains |
| --- | --- |
| Automation | Summarization models, PreToolUse and PostToolUse hooks, termination checkup, decision model and checkup confidence (ONNX builds). |
| Voice | Auto-generation, speaker, speech pace (voice builds). |
| Models & caching | Anthropic and OpenAI cache retention, effective context budget. |
| Environment | Editor, skill directories, language servers. |
| Integrations | GitHub repository, account, approval switch and identity allowlist; MCP servers; ACP agents; custom providers; OpenCode and Kilo native transport switches. |
| WhatsApp | Self-chat, allowed contacts, allowed groups, humanized replies. |
| General | Telemetry. |

Navigate with the arrow keys, press Enter to edit and Esc to go back. Every
change is written to `setup.json`; the full file reference is in
[Setup reference](setup.md).
