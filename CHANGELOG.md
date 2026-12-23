# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Fixed

- Revert, Fork and `/undo` work on the primary chat when `/harness` selects
  an external agent. Fork calls the native OpenCode or Kilo server directly
  and reports failures. Forks over ACP, Revert, and `/undo` start a fresh
  provider session with a summary of the kept history.

### Added

- Run Morpheus sessions on a VPS or another remote machine with
  `morpheus-server`. The TUI and desktop app use `/station` to choose where
  a new session runs and reopen saved sessions on the machine that owns
  them. WhatsApp can route new chats to a configured server. Remote sessions
  use HTTPS with resumable event streaming, and the server also supports
  STDIO for local subprocesses. [Server setup](docs/usage/stations.md)

- Issues delegation adds an **External agent in background** destination that
  runs an external ACP agent or native server directly and writes its output
  to a log file. The terminal `/router` adds a **Fallback Issues** tab with an
  ordered harness chain, and **Issues harness** adds **Auto (Router → Fallback
  Issues)** to use the first compatible installed harness from that chain.

- Native OpenCode chats show the provider history in the left panel, answer
  provider questions with the Morpheus dialog, show a message's file diff,
  list model variants in the model picker, and restore a provider snapshot.

- `/compact` uses the OpenCode HTTP server when the primary chat selects
  native OpenCode. The server summarizes the bound session and the
  Morpheus transcript stays available for browsing.

- `/skill:<name>` starts the agent with the selected skill's prompt in the
  TUI, the desktop app and WhatsApp. Typing `/skill:` lists the installed
  skills with fuzzy name filtering, and choosing a skill sends its prompt
  as a normal user message. `/skill` is a regular entry in the slash-command
  menu; picking it pre-fills `/skill:` and opens the skill list. WhatsApp
  also accepts `/skill` and `/skills` without a name to show an information
  card with the available skills. Skills installed by the Vercel CLI under
  `~/.agents/skills` and `<workspace>/.agents/skills` are discovered in
  addition to the configured sources.

- `/harness` lets the terminal and desktop primary chat use Morpheus, an
  installed ACP agent, or an available native server. The session remembers
  the selected harness and resumes its provider context when available.
  Command mode runs local Bash through Morpheus. A fork opens a separate
  provider context.
  [Harnesses and Managers](docs/usage/harnesses.md)

- `/manager add` and `/manager edit` assign workers to the focused pane from
  a searchable picker. Scoped Managers can request work from one another
  and exchange clarifications, blockers, and artifact references. The
  session stores Manager roles, worker assignments, and task receipts.

- The TUI's `/issues` dashboard summarizes recurring development practices,
  reported regressions, reopened issues and reports that need clarification
  from GitHub issues and pull request feedback. Configure the repository and
  access under Settings → Integrations. The route refreshes in the background
  and keeps monthly history and collection coverage in a local SQLite database.
  Review suggested `AGENTS.md` rules and draft tests, validation checklists or
  follow-up questions from the findings. [Issues dashboard](docs/usage/issues-dashboard.md)

- Settings → Integrations routes GitHub reports to a new background session,
  a new visible session tab in the GUI, or a fresh agent pane in either interface.
  Choose a harness and mode for new work. Reports always create new work and
  never reuse an existing chat, pane, or session. Review shows the destination
  and supports Yolo.
  [Sending a report to the agent](docs/usage/issues.md#send-your-first-report)

- Configure recurring practices in `.morpheus/practice-catalog.toml`. Rule
  preview text is optional.
  [Recurring practices](docs/usage/issue-practices.md)

- `/issues` can sign in through a GitHub App using Device Flow. Open
  **GitHub account** in Settings → Integrations to paste an access token or
  use the same **Login** button as the providers.
  Morpheus stores and renews the session through the OS keyring.
  Official releases include the public Client ID for sign-in.
  [GitHub setup](docs/usage/setup.md#github)

- Debug builds accept `--mock-issues` to open the interactive dashboard with
  offline fixtures for the charts, findings and history. Rule previews can be
  applied to a temporary `AGENTS.md`. [Development mock](docs/usage/issues-dashboard.md#development-mock)

- `/agents` panes now keep ONE git worktree per agent instead of a new one per
  task. `agents_worktree assign` reuses what already exists - the pane's own
  worktree, an existing worktree on that branch (so a second agent continues
  that checkout, files included), or its own directory switched to the branch -
  and only creates a checkout when none of those do. Two new actions keep a
  bound pane aligned with the session's current branch: `sync` merges it into
  the pane's branch (aborting cleanly on conflicts and keeping the pane's own
  commits), and `reset` moves the branch onto it, dropping the commits that
  were only on it after the user approves. The manager instructions now say to
  assign once per agent and sync after a merge, instead of leaving the rule
  ambiguous.

- WhatsApp replies can be humanized with `/human on`: the chat shows a
  simulated “typing…” state for about 1–2.5 seconds before each answer. It is
  per chat, off by default, and commands stay immediate. The default for chats
  that have not chosen is the **Humanized replies** switch in `/settings` →
  WhatsApp (`whatsapp.humanize`). The self-chat is never paced.

- `/agent model <name>` now reports the model picked for that agent, and
  `/agent ls` shows each selected instance's model and ACP session state.

- OpenCode is now driven through its own `opencode serve` server instead of
  the generic ACP transport. Turns use the server's HTTP + SSE API, so the
  agent panel gets real tool names and per-call status, file-edit diffs from
  the tool metadata, the session todo list as its plan, token usage against
  the model's context window, provider retries as a note, and the session
  title. Pane slash commands go to the server's command endpoint instead of
  being sent as literal text, and `session_snapshot` now reports the mode
  and model the session actually runs with. Abort, permissions and session
  resume go through documented endpoints. Callers keep the same API
  (`acp::call`, `open_session`, `session_snapshot`, `replay`);
  `MORPHEUS_OPENCODE_TRANSPORT=acp` restores the old transport.

- Kilo now reuses the same native server path as OpenCode (it is a fork and
  keeps the same protocol), parameterized through the existing `opencode`
  module instead of a separate backend. `MORPHEUS_KILO_TRANSPORT=acp`
  restores the generic transport.

- Native transport can be forced per agent from `setup.json`
  (`native_transport.opencode` / `native_transport.kilo`, set to `"acp"`) or
  from the Integrations switches in Settings; an environment variable always
  takes precedence. Changes take effect on the next launch.

- `/agents` panes now show a per-pane mode badge in the footer (B=Build,
  A=Ask, Y=Yolo) painted with the mode color, and the prompt reflects the
  focused pane's mode.

- The right panel can be resized by dragging its left edge; the chosen width
  is persisted in `setup.json` (`appearance.right_panel_width`).
- `morpheus workflow` runs local task plans with dependencies and saves
  attempts and reports to disk. After a restart, `morpheus workflow recover`
  makes interrupted tasks available again and preserves completed results.
  Reports remain pending until acknowledged, and late replies cannot
  complete a newer attempt.

- `morpheus workflow verify` combines Git commits in a temporary worktree
  and runs the check defined in the task plan. A successful verification
  records the exact tested commit under `refs/morpheus/verified/` and
  unblocks dependent tasks. If the base branch advances during the check,
  the candidate must be verified again.

- The coordinator receives a compact card for each distinct external-agent
  configuration. Cards show instance IDs, model, observed tools, advertised
  capabilities and skills, and published Terminal-Bench or DeepSWE results
  when the model matches. Native servers are queried without sending a turn.

- `/confidence` sets confidence per external agent and model. The TUI opens
  a picker, and WhatsApp accepts `/confidence <agent> <low|medium|high|max>`
  and saves it per chat. The coordinator uses this preference when choosing
  an agent, with each task's permissions and approvals applied as usual.

### Changed

- The focused pane's `/manager` command replaces the `/agents manager`
  preview. It promotes the pane as the sole Manager or demotes it. The
  primary chat resumes coordination when the last pane Manager steps down.

- The sub-agent implementation moved out of `morpheus-tools` into its own
  `morpheus-agents` crate, which now owns the ACP client harnesses, the ACP
  session state, the typed event stream and the persisted per-agent model
  picks. Paths change from `morpheus_tools::subagent` to `morpheus_agents`.

### Fixed

- Build mode in `/agents` panes now raises an explicit permission request
  through the permission component instead of behaving like Yolo. Ask refuses
  and Yolo auto-approves. Devin (ACP) is forced to ask via a morpheus-owned
  config; OpenCode (native) maps Build to `build` with `edit`/`bash` set to
  ask. Mode labels that auto-approve are no longer matched by Build.

## [1.0.3] - 2026-11-25

### Added

- WhatsApp messages can now reach external ACP agents. `/agent claude,codex`
  selects up to four installed agents (`claude,claude` creates two
  instances), `@claude` and `@claude#2` address one instance, `@all` reaches
  every selected instance, and a message without a prefix still goes to the
  main agent. Unknown names stay ordinary text, and every external reply is
  labeled.

- `/agent off`, `/agent reset <name>` and `/agent model <name> <model>`
  manage the selected roster, its ACP sessions and per-agent models, while
  `/stop` cancels the turns running in the chat. Commands are answered
  immediately, without waiting for the turn queue, and rosters, sessions and
  the main context survive restarts per chat. Outside `yolo`, permission
  requests are denied and the reply names the blocked tools.

- Ctrl+V now attaches an image from the clipboard as `clipboard.png` when the
  clipboard holds pixels instead of text.

- The TUI asks for telemetry consent on first run, explaining what is
  collected and linking the implementation and policy. The answer is saved in
  `setup.json` and can be changed later in Settings; dismissing the prompt
  counts as declining.

### Fixed

- Opening the main-agent mirror with Ctrl+P from `/agents` now shows the right
  panel even when it had been hidden earlier in normal chat.

### Documentation

- New usage guide covering installation, the CLI, the TUI and the WhatsApp
  bridge, with its pairing, allowlist, commands and permission limits.

## [1.0.2] - 2026-11-23

### Fixed

- Scrolling the transcript no longer leaves a frozen copy of the wallpaper
  under background-only blocks. When the cell cache missed, assistant
  messages were rendered straight into the frame, so the art glyphs under a
  box (such as a bash tool) were cached with it and replayed as the message
  scrolled up. Cache misses now render into a transparent scratch and the
  composite keeps the current frame's glyph under transparent cells, so the
  wallpaper stays live while the cache remains free of it; streaming
  messages that cannot be cached still render directly, with no added work.


## [1.0.1] - 2026-11-23

### Added

- `/wallpaper` in the TUI: a background ASCII layer behind the chat, from an
  embedded default artwork or any image file, with an optional `[x,y]` cell
  offset. The default art is anchored at the bottom-left; custom images are
  centered. `/wallpaper default` (or no argument) restores the embedded art,
  and `off`/`none`/`clear` removes it. The wallpaper writes only glyphs and
  foreground so panes, dialogs and the transcript keep their own fill; the
  old session logo is gone and the empty-session prompt is centered
  vertically.

- `/agents` panes now keep one live ACP session across turns instead of
  reopening it on every dispatch; picks and mode are applied only when they
  change and the handle is shut down on rebuild, removal, session switch,
  rewind and exit.

### Fixed

- A permission request arriving after an ACP turn ended was auto-approved
  instead of cancelled, because the turn end cleared the pane's interactive
  flag. The flag now describes the pane (which starts interactive), so a
  request in the session-open window is cancelled too.

- A failed ACP handshake or an unpinnable workspace reached the user as
  "the ACP session closed before answering the turn"; the supervisor now
  records the first real reason and answers every queued turn with it,
  including one that arrived after the connection failed.

## [1.0.0] - 2026-11-18

### Changed

- **Breaking:** the project was renamed to Morpheus. The application
  binaries (`morpheus`, `morpheus-uninstall`, `morpheus-decisiond`), release
  assets (`morpheus-v<version>-…`), installers, self-update pipeline, help
  pages, environment variables (`MORPHEUS_*`), project-local files and the
  session store all use the new name.

- The library crates use the `morpheus-*` names (`morpheus-onnx`,
  `morpheus-recall`, `morpheus-sdk`, `morpheus-tools`, `morpheus-tui`,
  `morpheus-whatsapp`). Code that depended on the old crate names or on
  their crate paths must switch to `morpheus-*` / `morpheus_*`.

## [0.3.0]

### Added

- `morpheus whatsapp`: a WhatsApp interface for the agent. It links a personal
  account as a companion device (the pairing QR code is printed to the
  terminal; no TUI is opened) and answers the linked chats through the same
  harness assembly as the TUI, with per-chat context, configurable harness
  modes (`/mode build|ask|yolo|command|manager`) and an extensible,
  case-insensitive slash-command registry. Detection requires a registered
  command name, so paths and ordinary prose are never mistaken for commands;
  TUI-only commands (`anim`, `theme`, `spinner`) are not exposed. Without an
  approval dialog, tools that need permission are denied and the reply says
  so. The feature is still experimental and is not recommended for use yet.

- New `morpheus-whatsapp` crate: links a personal WhatsApp account as a
  companion device (QR code or pairing code) over the WhatsApp Web
  multi-device protocol and exposes it to agents as typed events, typed
  inbound messages and text sends, with persisted sessions, automatic
  reconnection and a batteries-included `Agent`/`serve` loop.

- A shared task board for `/agents` sessions: the coordinator creates tasks
  with optional descriptions and dependencies, and panes claim them. A task
  whose dependencies are not completed stays `blocked` and cannot be claimed;
  panes can update the status and artifacts of tasks they own, while only the
  coordinator can reassign owners or list the board. The coordinator's
  context shows the five most relevant tasks, and the claim/update tools are
  exposed to panes.

- Images pasted into the prompt (an absolute or relative path, `~/`,
  `file://`, or an `http(s)` link) now attach to that turn. The prompt
  shows a thumbnail band that can be pruned before sending, and the model
  receives the image next to the text. The payload is transport-only -
  never persisted or compacted - and a provider that rejects it makes the
  turn retry once with the original locations as plain text.

- A real command line in front of the TUI: `-c/--continue` reopens the
  session most recently worked in for this directory, `-s/--session <id>`
  opens a chosen one, `-v/--version` prints the version and `-h/--help`
  (also `morpheus help [command]`) prints a themed help page per command,
  with the logo's "O" mark and the running version in its top-right
  corner.
  `morpheus paths` prints the data, config, log, session and binary paths for
  other tools. Usage errors exit with status 2.

- Revert, Copy and Fork now answer for `/agents` pane messages, routed by
  what backs the pane. A morpheus pane runs the store's branch machinery over
  its own session, so a revert really truncates what the next turn sends
  and the transcript is rebuilt from the kept context. An ACP pane runs
  them over its own transcript: Revert drops the clicked prompt and
  everything after it, hands the prompt back for editing and opens a
  fresh agent session primed with the kept prefix (the protocol cannot
  truncate an agent's history); Fork branches a new morpheus session from
  that prefix. Copy now also works on an agent's replies.

- `/undo` on a focused ACP pane lists that pane's checkpoints - one per
  user prompt, newest selected - and rewinds to the picked one. The
  native, store-backed list is unchanged and still answers for the morpheus
  pane, whose conversation is a real session.

- Input history (Ctrl+↑/↓) is now shared linearly between the main agent
  and `/agents` panes: messages sent to a pane appear in the main
  session's recoverable input history, without affecting the main agent's
  flow or transcript. The list belongs to the session, so it survives a
  restart and a session switch.

- Each `/agents` pane now has its own user queue, with the same "next
  request" and "next loop" choices as the main agent. The pane serves the
  human queue before the agents' RPC queue; a morpheus pane drains its steering
  handle before the next request, while an ACP pane consumes the message as
  soon as its current prompt completes. The pending strip is shared with the
  chat, and the queue dialog offers both choices whenever the pane has a live
  loop.

### Changed

- A morpheus pane now runs the user's own mode with its write tools restored, so
  a worker pinned to a worktree can edit files instead of only reading them.
  The manager-only write restriction stays at harness depth; a pane still
  cannot ask the user, drive the computer or stop its own loop.

- Updates use one command everywhere: `morpheus update [version] [--yes]`
  installs a release through the official installer for this OS and
  variant, and the in-app update button and the copied manual command now
  point at it instead of the raw `curl … | bash` one-liners.

- `morpheus update` no longer relaunches morpheus when it finishes: it starts
  the installer and exits, so the running `morpheus.exe` is not locked while the
  installer replaces it (that used to fail on Windows with "access denied").
  The user reopens morpheus once the install completes, and the command's exit
  status now means "installer started".

### Fixed

- Inputs sent to `/agents` panes no longer vanish when morpheus exits. They
  never enter the session transcript (the conversation belongs to another
  agent), so they are now recorded on the session and persisted as an
  append-only metadata delta the moment they are sent - Ctrl+↑ finds them
  in the next process instead of only in the one that typed them.

- Revert and Fork on the `/agents` morpheus pane no longer fail with "Could
  not record the revert" / "Could not create the branch". The pane's
  persisted display carried only prompts and replies, so any turn that
  used a tool broke the message-context group count the store requires
  and left the mapping empty. The projection now emits one message per
  context group - tool calls absorbing their results, a trailing call
  whose result never arrived shown as running - which also brings the
  tool rows back when a manager session is reopened as a chat.

- A rewound `/agents` pane no longer keeps the post-rewind fence forever.
  A real session binding lifts it, so the pane speaks again on the first
  turn after the rebind instead of staying silent for the rest of the
  session.

- A pane rewound by Revert or `/undo` keeps its worktree pin across a
  restart. The persisted reference only knew "agent name" and "agent
  name + session", so a sessionless pane wrote a bare name and came back
  in the session's directory; a pin without a session is now carried as
  its own reference, with the pin required so a malformed name-only
  object still fails to parse.

- A morpheus pane whose stored session cannot be read is refused ("Could not
  load this pane's session.") instead of being treated as an ACP pane,
  which silently dropped the binding and rewrote the pane as unbound.

- The manager loop is no longer stopped when Esc is pressed in overlay
  routers; gating the stop-signal branches to `AppMode::Session` keeps
  the loop running while overlay routers are active.

- A late `Done` from a stopped `/agents` pane turn no longer closes the next
  turn. Pane events carry the turn generation and stale ones are discarded,
  including late stream chunks; force-closing a pane returns the dying turn's
  steering message to the next-request queue.

- Assistant, closure and tool-call context items now replay their captured
  `reasoning_content` to OpenAI-compatible providers. DeepSeek and similar
  models that require the field on every historical assistant message no
  longer reject a resumed turn with HTTP 400; empty reasoning is omitted and
  the token budget is unchanged.

- Custom providers added through the Provider form are saved to `setup.json`
  and survive a restart. Their API key env var is now derived as
  `<NAME>_API_KEY` (uppercased, hyphens replaced by underscores), matching
  aiface, so keys entered in the dialog resolve instead of being stored under
  an empty name.

- Closing permission and question dialogs, resolving a worktree, finishing
  the free-gateway flow or leaving RAG mode now restores prompt focus, so
  Ctrl+C keeps clearing the draft instead of being ignored.

## [0.2.2]

### Changed

- The `/agents` manager coworker - planning, delegating and verifying while
  the file work belongs to the agents it drives - has existed since 0.2.0
  as a pane; this release makes it reachable as a session mode as well.
  Tab in the mode cycle lands on Manager whenever the session has
  `/agents` panes (split screen open OR parked), and the selection
  persists through `setup.json` (`"manager"`). The no-write discipline the
  pane already carried is enforced at harness depth for the mode too: the
  write/edit tools (`fs_write`, `fs_edit`, `fs_edit_lines`, `fs_ast_edit`)
  leave the tool registration AND are denied at the guardrail (defense in
  depth), `bash_run` stays exposed under the mode-level write blocklist
  (file redirections `2>&1`/`/dev/null` excepted; `sed -i`, interpreters
  with inline code, git's state-changing subcommands, `gh` reduced to read
  paths, package managers to build/verify verbs), the management tools
  stay (TODO, sub-agents, `/agents` coworkers, search, skills, LSP,
  computer) alongside `fs_rollback` (it only restores a previously
  recorded version), the operating contract gains a dedicated system
  prompt, and permissions behave like Yolo beyond the deny lists: bash
  reads, `subagent_call`, `computer_act` and `fs_rollback` auto-allow
  instead of popping an approval dialog like Build.

- The multi-provider LLM connector (client, callers, OAuth device flow,
  cost, discovery, retry and usage) left `morpheus-sdk` as the standalone
  `aiface` crate, published and consumed as an external dependency.
  `morpheussdk` keeps only the text-processing halves (ast, extract_action,
  find, hashline) and drops its transport dependencies (reqwest, base64);
  every consumer - the harness, the TUI, mcp, morpheus-tools and morpheus-recall's
  cloud embeddings - imports connector types from `aiface::connector`.

  The same change teaches the agent system prompt that an `fs_write` result
  carries the updated paragraph tag header the same way an edit tool does,
  so the agent never re-reads a file just to obtain a tag the previous
  tool result already provided.

### Fixed

- The Internal Tools screen's disabled list no longer leaks between projects.
  The blocklist was always persisted to the global `setup.json`, so one
  project's tool choices applied to every other environment. A Global toggle
  now sits as the screen's first row - OFF by default, with the same
  check/cross contract as the disable toggles: with it off, the disabled set
  persists to `.morpheus-tools.json` in the directory morpheus was started from, so
  each project keeps its own tool set; with it on, the old global behavior
  applies. The scope choice itself persists to `setup.json` (`tools.scope`),
  so it survives a restart. While a project has no blocklist file yet, a
  pre-existing global blocklist keeps applying (migration), and the first
  project-scope save takes over from there.

- ACP: a rebooted `/agents` pane resumes its goose session again.
  Rehydration failed with `ACP session/load failed: Invalid params:
  "invalid directory path"` - the goose ACP server validates the session
  cwd with `validate_absolute_cwd` before any replay, rejecting a
  relative path ("cwd must be an absolute path") and a directory that no
  longer exists ("invalid directory path"). The panes carried exactly the
  fragile spelling: worktrees default under the OS temp root
  (`<temp>/morpheus-worktrees`), which a reboot's temp cleaner deletes, and
  the TUI stores the working directory as the user typed it, which can be
  relative.

  A `prepare_session_cwd` resolver now sits at the protocol boundary for
  all three entry points (call, replay, session_snapshot), so every ACP
  harness benefits, not only goose: an existing directory is
  canonicalized and the harness receives the resolved absolute spelling.
  A vanished directory splits by a `CwdStrictness` the caller picks. The
  read-only passes (replay, session_snapshot) substitute the
  canonicalized home directory, following the same recovery direction
  goose itself adopted for loads whose stored cwd is gone, so the
  session/load is judged on the session id and the transcript replays;
  each substitution logs a warning. The live turn (call) passes the
  missing path through untouched and fails loudly at the harness or the
  sandbox pin instead - silently relocating a turn into the home sandbox
  would run the agent in `~` without the user ever learning the workspace
  is gone.

- The Internal Tools screen lists every dispatchable tool. Agent tools
  (`subagent_status`, `agents_call`, `agents_worktree`, `agents_compact`)
  were dispatchable and disableable but absent from the list, and a tool
  the screen does not show is one the user can neither see nor toggle.

- A `/agents` pane stopped with Ctrl+X never resumes in the same frame.
  Two paths renewed the work under a completed stop: `force_close_pane`
  ran the queue service right after the cancellation, dispatching the
  NEXT queued request to the freed pane, and the wake promise drained the
  cancellation itself as a delivery, starting a synthetic main-agent turn
  that overrode the interrupt with the report of a turn the user had just
  killed. `cancel_serving` now drops the freed pane's queued requests (each
  waiter unblocks with the stop reason) so none is re-dispatched from the
  queue service, and the wake filters `Cancelled` deliveries out -
  consumed and discarded, never parked for a later wake. Real reports wake
  as before; a cancelled one is the user's stop and nothing else.

- The pending-todos steering is a conditional, system-injected steer
  instead of an unconditional order, and it never reaches the transcript.
  The wake and the natural-stop gate shared one message whose wording
  ordered the agent to continue no matter what: an open item can simply
  be bookkeeping a finished turn left behind, or the user may have taken
  the work over - an agent told "I'll adjust it manually" still resumed.
  The text is now short and conditional: continuing is reserved for real
  remaining work; finished work or a user taking over means reconcile the
  list with `plan_todo_write` and end the turn. The report obligation of
  a pane turn stays intact through a cause-specific suffix appended by
  `resume_pane_turn`. Because the steering went out as a visible user
  message, a system-injected turn read as a prompt the user never sent -
  the wake is now skipped from both the transcript push and the mirror
  input echo, clearing the previous turn's echo so the wake's output
  never renders under a stale prompt rail, and a wake firing on a keyless
  install bails while the free-gateway offer is pending.

- The idle main agent wakes on a stale open todo. The improper-stop fix
  resumed a report-owing pane whose todo list showed open work but left
  the main agent out: an agent coordinating `/agents` panes parks its
  turn to be woken later, so a todo that survived a completed main-agent
  turn was nobody's improper stop - the turn ended, the todo stayed open,
  and nothing ever revisited it. After a main-agent turn ends, if the
  persisted todo still has open items and no agent is running anywhere
  (no main loop, no pane turn, live and parked panes included), the agent
  starts a fresh turn carrying the same message the harness's
  natural-stop gate resumes a report-owing turn with; the steering and
  its open-items listing now live in shared helpers
  (`todo_rerun_message`/`todo_rerun_open_items`) so the two surfaces
  cannot drift apart. The wake is bounded and guarded: Command mode must
  be off (the steering text with free-text item descriptions must never
  become shell commands), the Queue Actions hold off, the open listing
  must have changed since the previous wake and a dedicated budget caps
  the synthetic turns; any non-wake loop start - a user prompt, a queued
  message or a wake promise - resets the budget and the dedup.

## [0.2.1]

### Fixed

- ACP: a goose pane no longer mixes old turns into a live one. Harnesses
  that advertise `loadSession` without `sessionCapabilities.resume` (goose)
  replay the retained conversation as ordinary `session/update` events
  before every pane turn, and those chunks were mapped like live traffic,
  polluting the pane's timeline and the turn's report. Replayed content is
  now dropped inside the session-open window, while pane chrome still
  passes and the rehydrate path keeps its unfiltered handler.

- Harness: report-owing turns recover from improper stops instead of
  ending with `incomplete`. The tool-loop detector's first firing grants
  one steering recovery, a natural stop with open todos resumes to
  reconcile the list first, and the checkup's natural-stop veto answers to
  a dedicated budget of three re-sends instead of `MAX_ITERATIONS`. Every
  accelerator re-checks the user's stop signal and is pane-scoped.

- The `/agents` context block shows each coworker's model, filled from the
  harness's last session report with the pane's committed `/models` pick
  as fallback, so the listing never guesses.

- Dialogs follow the mouse wheel: inside a dialog box it walks the scroll
  list a row at a time, and outside it both the scroll and the frame are
  left untouched.

## [0.2.0]

### Added

- Multi-agent orchestration under the morpheus TUI: external ACP agents and
  nested morpheus agents working side by side with the main chat, addressed and
  coordinated as one workspace.

  - The `/agents` split. A multi-select picker over the ACP harness
    registry (plus a synthetic morpheus manager entry) divides the chat area
    into one pane per chosen agent, and a single shared prompt fans out to
    all of them at once. Every pane carries the session's interaction
    contract - per-pane scroll with sticky-bottom semantics, selection
    copy, focused dispatch, the chat's message actions, a mirrored
    sent-prompt box and the shared scroll-to-bottom pill - and the mode
    adds its own controls: a pane maximizes to take the whole area while
    the others keep running, hides with Ctrl+D and restores with
    Ctrl+Z, and focusing a pane probes the agent's harness live to bring
    its own slash commands and session configuration boxes (model,
    provider, reasoning, mode) into the pane. The main agent mirrors
    itself in the Right Panel while the split is up, and adding or
    removing panes no longer kills the turns already running.

  - Persistent pane sessions and lifecycle. Each pane binds to its own
    resumable ACP session at the end of its first turn and rehydrates from
    the agent's session/load replay across app restarts (chat, reasoning
    and model pick included). The user's Build/Ask mode choice is mapped
    onto the closest advertised session mode at the start of every turn,
    each pane's ACP budget shows in its header, the focused pane's serving
    triple (provider, model, reasoning) shows on the prompt badge, and
    model selection is per pane - `/models` on a focused pane commits to
    that pane only, survives
    restarts through the session's own markers, and the last model picked
    for each agent is remembered across pane sessions, so a fresh pane no
    longer lands on the harness default (often a paid-tier model).

  - Coordination through the main agent. The main agent reaches the panes
    with the `agents_call` tool - blocking on the pane's report or parking
    it in the background with a requester-tagged receipt - and the
    `agents_compact` tool asks for one pane's context to be compacted
    ahead of the harness's 80% trigger. Every pane is told who it shares
    the workspace with through a peer preamble refreshed when the pane set
    changes; panes never coordinate themselves - coordination tooling is
    stripped from their loops and they only report.

  - Opt-in worktree isolation. Any pane - and the main agent itself - can
    work in its own git worktree instead of the shared checkout. morpheus
    adopts existing worktrees and lists them, resolves explicit paths,
    refuses to run two agents in one checkout, quotes paths with spaces,
    and the main agent's isolation carries an exit path back to the shared
    checkout.

- Automatic hang detection for the bash tool (`bash_run`). A liveness
  watchdog samples the executed command's whole process tree - bash spawns
  descendants, so the tree, not just the shell, is watched - for three
  progress signals: new output, growing accumulated CPU time, and growing
  I/O counters (disk, and network on Windows). A command that shows none of
  the three for 120 seconds is presumed hung (waiting on a prompt, a lock or
  a dead connection) and killed, with a `liveness watchdog: ...` diagnostic
  on stderr. Any single progress signal resets the counter, so long-running
  but active commands - builds, downloads, imports - are never cut, no
  matter how long they run. An immediate escape complements the counter: a
  command that has already exited but whose orphaned descendants keep the
  output pipes/PTY open is detached at once and its own exit status is
  returned. This also catches hangs the raw-mode PTY watchdog never saw:
  canonical-mode prompts (`python input()`, `read -p`, password prompts).

- Process-tree kill on unix: every kill path (liveness watchdog, input-wait
  watchdog, hard runtime cap, zero timeout) now signals the child's whole
  process group with SIGKILL - the piped path spawns bash in its own
  process group and the PTY path already makes it a session leader -
  instead of killing only the shell. The old behavior leaked CPU-burning
  grandchildren that never touch the output pipes again (a leaked
  `yes >/dev/null` spins a core forever). On Windows the whole tree dies
  too: the killer walks fresh process snapshots from the root down and
  ends every descendant with a batched `taskkill` call (Windows has no
  process groups).

- An effective-context toggle that keeps the full model window. Discovered
  model windows are no longer always shrunk to the reduced sweet-spot
  budget: the new `effective_context` switch in Settings under Models and
  caching decides whether a discovered window is resized or used as-is, so
  a 1M model stays 1M unless the user opts into the reduction.

- Dynamic ACP and LLM provider registration. The built-in ACP harness
  registry gains GitHub Copilot CLI and Qwen Code, and users can register
  their own ACP agents (single-word name, launch line) and custom LLM
  providers (endpoint URL plus API family; OpenAI-compatible today) in
  `setup.json` through a registration form in Settings > Integrations.
  Registration is validated all-or-nothing, and a rotted entry cannot
  disable the working harnesses at startup.

- The subagent right-panel view reworked around per-call windows. Parallel
  calls of the same agent CLI no longer cross-pair: every subagent-bearing
  event carries a per-call routing identity, so each call's prompt echo,
  stream, report and failure land in its own window, and a straggler event
  for a completed window is dropped instead of spilling into a sibling.
  Windows read as chats now - the main agent's prompt echoes verbatim, the
  finished window seals its full transcript (reasoning, tool rows,
  narration) instead of being wiped, and edit diffs and tool names render
  for real. `subagent_call` takes a `description` shown in the list entry,
  and `Ctrl+Alt+L` toggles the list from anywhere.

- The computer toolset's last major surface: window management. The new
  `ComputerWindows` tool lists an app's windows (title, class, bounds,
  state) or performs one native verb - activate, minimize, maximize,
  fullscreen, restore, close, move or resize - through the OS window
  manager. Key holds land as standalone `hold`/`release` steps in the act
  and control pipelines, and waits gain `value`/`value_contains` (block
  until an element's value matches) and app-scoped event waits
  (window_opened, menu_closed, announcement…), replacing poll loops.

- Termination tuning: the decision checkup's confidence floor moves from
  0.6 to 0.75 - the measured optimum of a sweep over the termination corpus
  (23/24 correct, zero false continues) - and the harness now instructs the
  agent to open its final response with an explicit completion phrase, with
  a stop veto injecting a bare "continue" instead of coaching the model to
  finish remaining work (coaching confirmed a state the model could never
  disprove and looped forever).

- A `/spinner` picker: five styles for the agent-loop spinner - Bass
  (equalizer with a kick beat, the default), Runes, Opencode (direct port
  of the Knight-Rider scanner, 40 ms), Crush (direct port of crush's anim
  package, HCL gradient, 20 fps) and the classic braille wheel - persisted
  as `appearance.spinner` in `setup.json`. AnySpinner dispatches the shared
  surface, so the agent loop never learns the chosen style.

### Removed

- The model-facing `timeout_ms` argument of `bash_run`. Hangs are now
  detected automatically by the liveness watchdog, so the model no longer
  predicts and extends timeouts; the per-call override and its raise-only
  validation are gone from the schema and the tool description. A hard
  runtime cap remains as wrapper configuration (`Bash::timeout`, default
  raised from 10 to 30 minutes) as the last line of defense against
  commands that keep making progress forever (a CPU-burning busy loop is
  indistinguishable from real work); it emits a `runtime cap: ...`
  diagnostic when it fires.

## [0.1.4] - 2026-10-05

### Added

- Amazon Bedrock as a provider. The `bedrock` entry joins the connector's
  OpenAI-compatible family through Amazon Bedrock's official OpenAI-compatible
  endpoint on `bedrock-runtime`: streaming, native tool calling, reasoning
  effort, and image input all work through the shared family path with no new
  dependencies. Auth rides the standard bearer path with the Bedrock API key
  (`AWS_BEARER_TOKEN_BEDROCK`); the endpoint is region-scoped, so the base URL
  follows the ambient `AWS_REGION` / `AWS_DEFAULT_REGION` automatically (with
  an explicit `with_base_url` always winning), and the region value is
  validated against the AWS region grammar before it ever touches the endpoint
  host - a malformed or hostile `AWS_REGION` falls back to the default region
  instead of silently re-pointing the bearer token elsewhere. AWS error bodies
  (`{"__type": "ThrottlingException", …}`, flat or wrapped) now classify
  through the shared error path, with throttling/service-outage kinds marked
  retryable so the existing backoff middleware paces them. The two surfaces
  the OpenAI-compatible endpoint genuinely lacks - model listing (`GET
  /models` exists only on `bedrock-mantle`) and embeddings (Titan/Cohere are
  Invoke-only) - fail up front with errors that explain the workaround
  (point `with_base_url` at the Mantle catalog, or use a proxy). Sixteen new
  tests cover the registry wiring, auth, streaming, tool calls, error
  classification, the gates, and the region resolution.

- The decision to NOT take on the full `aws-sdk-bedrockruntime`: the
  OpenAI-compatible endpoint covers everything morpheus needs today, and the SDK
  would pull dozens of crates into the slim build. Users who later need the
  native Bedrock surface (Converse, Guardrails, Titan embeddings) will get an
  opt-in `bedrock-sdk` feature gate wrapping the SDK - the integration stays
  basic and light by default.

- Kimi (Moonshot AI) as a provider, through the connector's
  OpenAI-compatible family at `https://api.moonshot.ai/v1` with the
  `MOONSHOT_API_KEY`. The default model is `kimi-k3` (1M context,
  always-thinking with top-level `reasoning_effort`). Two Kimi quirks are
  handled in the shared path: streams that historically carry `usage` only
  inside each choice (top-level `usage` is tried first, the per-choice copy
  as a fallback), and cost reporting - Kimi's responses carry no per-request
  cost, so the session figure stays the reported sum while the account
  balance comes from the documented `GET /users/me/balance` endpoint, read
  defensively (a missing `data` reports the cost as unavailable instead of a
  silently wrong 0.0).

- Mouse-hover selection in the ADD Provider list and the /tools list,
  matching the model picker's behavior: moving the pointer over a row moves
  the highlight, and only the left-button release executes the action -
  hovering never toggles a tool or opens a provider credential dialog.

- Theme color swatches next to each theme name in the theme picker: a strip
  of the theme's identity colors (near-duplicates filtered out), so themes
  are told apart at a glance.

### Fixed

- Fixed the chat prompt's mouse copy selection dying when the drag left
  the prompt box. Drag ownership was re-derived per drag event from the
  current pointer row, so a drag anchored at the prompt's tail - the only
  direction that extends a selection from the end of the text - handed the
  gesture to the chat's drag extraction the moment the pointer dropped
  below the box; the release then copied the chat region and the prompt
  kept a zero-length anchor, making the tail impossible to copy without
  re-anchoring at the head or mid-text. A prompt-anchored press now owns
  its whole gesture: the drag keeps extending while the pointer is over
  the prompt rows, rows outside the visible text window clamp to the
  nearest text edge (standard editor drag semantics), and the release is
  consumed by the prompt's copy path even when it lands outside the box.
  The same anchor-ownership contract covers the right-button correction
  drag. Covered by gesture regression tests driven through the real mouse
  pipeline in `tui::app::tests::prompt_selection_mouse`.

- The `[Pasted ~N lines]` placeholder color no longer leaks into the
  text around it. The paste color was decided per wrapped line, so any
  line that merely overlapped the placeholder - ordinary text typed after
  it on the same line, or the line's wrapped continuation - was painted
  entirely in the placeholder color. The paint decision is now per glyph,
  driven by the exact byte ranges the placeholders occupy in the draft,
  and every occurrence of a duplicated placeholder gets its own range.
  Covered by cell-level regression tests in the prompt component.
- Fixed a panic (index out of range) that froze the TUI when pressing
  Ctrl+Up right after switching to a session with fewer messages: the
  prompt's history-navigation index survived the switch and indexed past
  the end of the shorter history. Both history navigation directions now
  clamp the carried index into range. Covered by regression tests in
  `tui::app::tests::history_panic_probe`.

- Setup settings no longer vanish during sessions. `setup.json` saves were
  a plain whole-file rewrite with no locking: two morpheus processes running
  side by side performed a lost update (the last save silently discarded
  the other's changes to providers, mode selection and everything else), a
  crash or concurrent write mid-serialization could truncate the file, and
  any unparsable file was treated as missing - resetting the user to
  defaults without a trace. Saving is now a locked read-modify-write: an
  flock on `setup.json.lock` guards the section, what is currently on disk
  is read and merged under the in-memory settings (a section is kept from
  memory only when it differs from the save's own baseline snapshot, so
  sections this process never touched survive a concurrent writer), and
  the merged document is written to a temp file, fsynced and renamed into
  place so readers never observe a partial file. A corrupt `setup.json` is
  quarantined to `setup.json.corrupt-<timestamp>-<pid>` instead of silently
  reset, preserving the evidence for recovery, and the test suite no longer
  overwrites the developer's real config (an isolated config-dir guard
  covers the setup and uninstall tests).

- Sessions no longer vanish from the sidebar while another morpheus process is
  still using them. The per-session flock was only claimed when switching
  to a session - every path that CREATED one assigned it directly, so a
  second process could adopt a brand-new session and both went on writing
  history to it concurrently. Session creation now goes through a single
  claim funnel that mints the id, takes the lock at creation time and only
  then hands the session over (/new, both agent-loop bootstraps and the
  fork action); a released claim is never re-minted by the original issuer,
  so two /new landing in the same millisecond cannot collide, and the lock
  follows the session through its lifecycle instead of being held until
  process death. Pressing Esc toward the Home screen is gated on the agent
  being Idle, so the hand-off can never persist a half-written session
  behind the running loop's back.

- Deleting or editing a queued message while the agent loop runs now
  actually reaches the loop. The old queued-input path was fire-and-forget:
  once the pump had pushed the head message the harness owned it, so a
  deleted message still reached the model on the next request, and editing
  the message the chain would send next paused nothing. The queue now
  lives in a shared retractable deque both sides hold by reference - the
  harness pops an entry only at the moment it injects it into the model
  context, a Delete retracts the pumped copy outright, an Edit retracts the
  stale text so the edited version is what gets injected, and editing the
  head of the next-agent-loop queue pauses the chain until the edit is
  submitted. All teardown paths (Esc stop, ClearQueue, session deletion,
  loop-end cleanup) clear the shared queue, so nothing parked can reach a
  dying loop and the next loop always starts fresh.

- Long lines in the session tool boxes are now wrapped instead of clipped:
  the bash output box, the glob file list, the write and read code panels,
  the todo list and the edit diff box all cut every source line at the box
  edge, and the height estimator counted raw source lines, so clipped boxes
  were also sized too short. One set of shared wrap/width helpers now sizes
  and paints every box, the code panels wrap without losing syntax
  highlighting (a token folded across two rows keeps a single color) and
  the estimated height always matches the painted rows.

- Direct answers no longer trigger a spurious continuation. The termination
  checkup audited every natural stop by sending the assistant's final text
  to the decision model alone, so a plain answer with no task wording ("2+2
  é 4") was judged as mid-task and the loop kept going after the work was
  already done. The agent loop now tracks whether any tool ran during the
  turn and only consults the checkup when it did: a cycle with no tool
  dispatch is a pure text exchange, answerable directly, with nothing to
  audit. A failed tool call still counts as agentic work, while a cycle
  whose tool calls were refused by the user lands unaudited - explicit user
  intent is never reviewed by the model. Enriching the decision state with
  the user's request was measured against the cached checkpoints and made
  things worse (every closing summary flipped to "running"); the negative
  result is recorded in the checkup module docs and kept as a standing
  evaluation probe.

- The footer's update button works again on Windows. The update pipeline
  built its cmd.exe one-liner (curl download, PowerShell installer,
  delayed-expansion exit code, relaunch) and dispatched it through
  `Command::args`: the standard library quotes arguments with the MSVCRT
  rules, but cmd.exe parses its command line with its own rules, where a
  backslash is literal - the backslash-escaped quotes therefore survived as
  literal quote characters, curl received an invalid quoted output path, the
  download failed and the `&&` chain short-circuited before the installer
  ever ran, all invisible under `CREATE_NO_WINDOW`, so the app closed and
  relaunched still on the old version. The one-liner is now passed with
  `raw_arg`, verbatim on the command line, and the installer's exit code is
  recorded with the `set "VAR=..."` idiom so the cleanup no longer appends a
  trailing space to the value. (The manual command copied from the update
  toast never went through this quoting layer, which is why it always
  worked.)

## [0.1.3] - 2026-10-04

### Added

- OAuth 2.0 device sign-in for the GitHub Copilot and Charm providers: sign
  in from within the interface and the token lands in the OS keyring, ready
  to use.

## [0.1.2] - 2026-10-03

### Added

- Free gateway with OAuth 2.0 sign-in. When a message fails for missing
  credentials - or a provider key is broken, revoked or out of quota - morpheus
  offers its free gateway once, right in the session. Opting in runs the
  Charm device sign-in entirely in the interface: the recommendation dialog
  becomes the sign-in screen with the verification URL and a drag-copyable
  device code, Esc dismisses the box in any phase without cancelling the
  flow (it finishes on its own with a toast), and the parked message replays
  only after the user picks a model - never under the picker with a default.
  Under the hood, a hardened in-house OAuth 2.0 client (Authorization Code +
  PKCE S256, loopback redirect, device grant, issuer validation, zeroized
  secrets, single-flight token renewal) joins `morpheus-sdk`'s connector, ready
  to back other providers.
- In-app update announcement. When a newer release is detected, the session
  footer shows a `current → new` version hint whose version button updates
  morpheus in place - the same install pipeline as the Home banner's button -
  and the announcement toast carries a copy button with the manual install
  command, so updating never requires retyping a curl one-liner.

### Fixed

- Tool output no longer leaks into the TUI's right panel through an orphaned
  schema update: with a background subagent turn running, a main-agent
  tool's live chunks, results and failures were grafted into the running
  subagent window (and the subagent's own completion could then be dropped).
  The panel's update/complete/fail paths are now scoped to the tool's own
  window, and the leak family is covered by regression tests.

## [0.1.1] - 2026-10-02

### Added

- Subagents can now run in the background, allowing the main agent flow to
  continue while the task remains available for progress tracking.

### Fixed

- Adjusted the Spark animation frame pacing so the sparkle starfield no longer
  appears stuck while the TUI continues to perform smoothly.
- Fixed a panic (`range start index … out of range for slice of length …` in
  the session view render) that froze the TUI whenever a message's cached
  height underestimated its real render: the render-cache fill loop indexed
  past the end of the terminal buffer. The loop is now clamped to the rows
  that actually fit, and clipped renders are no longer written to the cache
  (guarding against layout jitter on later frames). Covered by regression
  tests in `tui::routes::session::tests`.

## [0.1.0] - 2026-10-01

Initial release of **morpheus** - a coding agent for the terminal.

### Agent core

- General-purpose coding agent with a streaming TUI session: live transcript,
  tool-call rendering, markdown with syntax highlighting and diff previews.
- Providers, models and operating modes are configured from within the
  interface - almost zero manual setup.
- Multi-provider LLM support through a unified connector (Claude, OpenAI and
  Gemini via native adapters, plus OpenAI-compatible endpoints), with
  mid-stream retry and context-window awareness.

### Tools

- File editing anchored on content-hash tags (`hashline` patch format) with
  all-or-nothing preflight, stale-tag recovery and per-target error warnings.

- AST-aware structural editing (`ast-grep` + `tree-sitter`) with
  metavariable pattern rewrites.

- Session rollback: every write records a file version; restore by hash,
  step back, or undo a restore.

- Sandboxed path guarding: all paths are denied until the project root is
  set, with write and read-only allow/blocklists.

- Streaming bash execution (PTY mode, timeouts, chunked stdout/stderr) with
  pre-spawn security validation.

- Search (glob/grep), LSP integration (definitions, references, renames,
  hover, call hierarchy, passive diagnostics feedback), web fetch/search,
  planning, skills and structured user questions.

- Computer tools: observe and drive native desktop applications through the
  OS accessibility tree (X11 and Wayland), with screenshots as fallback -
  fewer images processed, fewer tokens consumed.

- Subagents via the Agent Client Protocol, dispatching to external harnesses
  (Gemini, Claude, Codex, Cline, Devin, Goose, OpenCode, Kilo) or an
  internal nested harness.

### Crates

The agent's building blocks are published as reusable libraries:

- `morpheus-sdk` - LLM connector, tolerant tool-call extraction, hashline patch
  engine, file rollback, embedded LSP client stack (26-server catalog) and
  tree-sitter/ast-grep code intelligence.
- `morpheus-tools` - every tool exposed to the agent, usable standalone.
- `morpheus-tui` - Ratatui widget/renderable toolkit (markdown, diff, layout,
  colors) with a SolidJS-style reactive layer.
- `morpheus-recall` - optional RAG layer (behind the `embed` feature): local
  embeddings via fastembed or cloud providers, stored in LanceDB.
- `morpheus-onnx` - ONNX decision engine (behind the `onnx` feature, not
  published to crates.io), including the `morpheus-decisiond` daemon that shares
  one resident model across running instances.

### Distribution

- One-line installer for Linux, macOS and Windows (Git Bash/WSL) via
  `download.sh` / `download.ps1`, with prebuilt binaries for
  x64 and arm64.
- Two release variants: `slim` (default, no RAG) and `slim-embed` (local RAG
  via fastembed). Both boot straight into a session.
- Library crates are published to crates.io on tag push
  (`morpheus-sdk` → `morpheus-recall` → `morpheus-tools` → `morpheus-tui`).

### Platform support

- Linux and Windows are tested. macOS builds are published but untested -
  report any issues with details.

[1.0.0]: https://github.com/aidreamy/morpheus/compare/v0.3.0...v1.0.0
[0.3.0]: https://github.com/aidreamy/morpheus/compare/v0.2.2...v0.3.0
[0.2.2]: https://github.com/aidreamy/morpheus/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/aidreamy/morpheus/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/aidreamy/morpheus/compare/v0.1.4...v0.2.0
[0.1.4]: https://github.com/aidreamy/morpheus/compare/v0.1.3...v0.1.4
[0.1.3]: https://github.com/aidreamy/morpheus/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/aidreamy/morpheus/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/aidreamy/morpheus/releases/tag/v0.1.1
[0.1.0]: https://github.com/aidreamy/morpheus/releases/tag/v0.1.0
