# Undocumented changes since v1.0.3

Scope: every commit in `v1.0.3..HEAD` (the last published release), checked
against `CHANGELOG.md`, `docs/usage/*`, `docs/voice/README.md` and
`docs/tools/computer/*`. Items below are **not** in the changelog and have no
user-facing documentation. Ordered from most to least relevant.

---

## High impact

### 1. Desktop (GUI): GitHub Issues dashboard and its Settings

`03ce35d8` (plus `4a4be563`, `816ac2b2` for the shared logic).

The desktop binary exposes `/issues` through the command picker and the
application menu: repository activity, monthly history, evidence and drafts,
`AGENTS.md` rule previews and patches. It also adds GitHub repository, account
and approval policy to desktop Settings, with OAuth Device Flow, manual tokens
in the OS keyring and a typed allowlist. Two commits for the shared Issues
stack document the TUI side only; `docs/usage/gui.md` never mentions Issues or
the desktop GitHub settings.

### 2. Desktop settings interface

`3eef8d78`, extended by `03ce35d8`.

Searchable settings categories with inline controls and focused editors, shared
validation with the terminal, voice and decision settings when the features are
enabled, and provider registration/credential updates. There is no desktop
section in the usage guide or setup reference.

### 3. Desktop project sidebar and right panel

`c89af258`, `38b64d5b`, `c4d7c377`, `f4841bd2`.

A resizable sidebar with session history, a project tree (icons, indentation
guides, git/LSP markers on the right edge) and usage summaries, all persisted
through the shared session store and usage ledger. The right panel adds agent
panes, subagent activity, Bash history and TODO snapshots, plus an application
menu and working-directory/branch header. `docs/usage/gui.md` only mentions
that restored panes "appear in the sidebar"; none of this is documented.

### 4. Desktop multi-pane drag-and-drop layout

`4af5ffa1`, `23895027`, `2200645c`, `bbd8649b`, `572014c4`.

Drag internal/external agents from the sidebar into the chat to split panes
(keeping their sessions), drag a pane's logo back to the sidebar to dock it,
drag pane headers to swap two panes, drag dividers to resize adjacent panes,
double-click a delegated pane to expand it to the full chat area (and again to
restore the split), and render expanded panes with the main chat transcript and
mode-aware prompt.

### 5. Desktop composer operations and image attachments

`6debf50b`.

The desktop composer gained undo/redo, sent-message history browsing at the
draft edges, word-wise caret movement/deletion, `Ctrl+J` newline, `Ctrl+C` to
clear the prompt, and `Ctrl+V`/native paste image attachments shown as removable
thumbnails and sent as user images on the next turn. The TUI prompt operations
are documented; the desktop equivalents are not.

### 6. Images sent to agent panes (TUI, GUI and WhatsApp)

`b028a7af`.

Agent panes now accept images like the main agent: `morpheus-agents` carries
bytes through ACP (image content blocks) and native OpenCode (file parts). The
GUI composer forwards attachments to panes, the TUI dispatches image bytes and
records a transcript placeholder, and WhatsApp downloads inbound image media and
forwards it, allowing image-only messages to reach a pane. The changelog only
covers images pasted into the main prompt (v1.0.3); pane images are absent.

### 7. Computer tool: sequences, routines, observation binding and recovery

`578c7222`, `e440d005`, `5689767c`, `fac86707`, `58e0fd6d`, `4f21c88f`.

New `computer_sequence`, `computer_routine` and `computer_routine_list` tools:
run mixed desktop actions/conditions in one window-scoped call, preserve
dispatch receipts, verify focus and modal transitions, learn/discover versioned
routines with typed parameters, and repair interrupted steps. Desktop actions
are bound to accessibility snapshots/screenshots, revalidated against the live
window, protected from drift, and recoverable through a known opener. Also
records model/approval/dispatch timings for desktop turns. `docs/tools/computer`
still documents only the original `apps`/`snapshot`/`screenshot`/`windows`/
`wait`/`act`/`control`/`surface` operations.

### 8. Desktop voice, session and queue parity

`a128e7cd`.

Desktop audio generation and playback through the shared speech daemon, a
desktop voice-model picker, session locks held while turns/writes finish, live
context associations for the async history writer, background session titles,
and prompt queues for the next request or turn in chats and agent panes
(preserving a message's place while editing, deferring during the grace window,
retiring on acknowledgment). `docs/usage/gui.md` only mentions the `/voice`
toggle.

---

## Medium impact

### 9. Desktop toast notifications

`d8b1121d`. A GUI toast stack/overlay fed by harness toast events, themed info/
success/warning/error states, and conversion of explorer, worktree, session,
compact/export, command-validation and agent-loop feedback from the prompt
notice row into toasts.

### 10. Desktop file-explorer context menu and shortcut help

`5de9dab3`, `21cd25dd`. Right-click context menu on the desktop explorer with
keyboard navigation and delete confirmation; `Ctrl+K` shortcut guide;
`Ctrl+Shift+P` slash palette; `Esc`/`Ctrl+X` routed to the focused agent
(including cut when no turn runs).

### 11. Pending-request indicators across desktop tabs

`5359a8c5`. Tabs and panes show when they are waiting for an answer or a
permission, with an explicit shortcut and a clickable indicator to reveal the
request without changing normal tab navigation.

### 12. Desktop agent-interaction parity

`971cac5d`, `23b2cd7f`, `a2262b23`, `71fd4255`. Answering question-tool prompts
(inline choices, custom responses, required fields, cancellation), collapsible
streamed reasoning blocks, generic tool-call cards with retained results, and
remembered/one-time/denied permission approvals.

### 13. Desktop themes and mode-avatar previews

`92d9e73e`, `af8110f4`, `d212a360`. Theme registry shared with the terminal and
a persistent desktop `/themes` picker, a dedicated Morpheus desktop palette
(themed Markdown, menus, dialogs, settings), animated halftone mode avatars,
and contrast fixes across desktop themes.

### 14. TUI file-explorer context menu

`b9054701`. Right-click menu on the TUI explorer (flipped to stay on screen,
arrow/`j`/`k`/Enter navigation, click-outside/Esc dismissal, delete
confirmation defaulting to "No"), with hover-select that never expands or opens.

### 15. Model fallback chain no longer ships a built-in default

`54ffed44`. The implicit provider/model chain used by `/auto` when
`routing.fallbacks` was empty has been removed, so the chain starts empty and
only user entries exist. The setup reference still documents the default as
"built-in chain".

### 16. Windows voice controls and local RPC daemons

`3e9b76a1`, `3c655f88`. The `speak` UI (volume controls, voice picker, Settings
rows, pause/resume) now builds and runs on Windows, and the local RPC daemons
use `AF_UNIX` through `uds_windows` with `LockFileEx`/`CREATE_NO_WINDOW` process
handling. The install guide still says "Voice output is not available on
Windows" and lists `slim-speak` as Linux/macOS only.

---

## Low impact

### 17. Animated prompt eye

`80b771d6`, `67d6c0df`, `e7a8fca8`. The prompt sprite was replaced by a shared
stippled eye that animates gaze/height per harness mode, follows the pointer in
both composers, cycles modes on click like `Tab`, and closes its lids in Command
mode.

### 18. Provider/model details in the desktop prompt tab

`4da68ff6`. The provider and model moved into the raised prompt tab (reasoning
level stays in the footer), updating as focus moves between agents.

### 19. Desktop slash-command routes for core settings

`95913c96`, `750da90b`. Desktop routes for `/providers`, `/router`,
`/settings`, `/tools`, `/rename`, `/export` and `/compact`, including
provider-credential editing, tool-scope persistence, trust/rename overlays and
a shared transcript export. `docs/usage/gui.md` covers only pane commands
(including `/models`, `/compact`, `/export`), `/worktree`, `/cwd`, Command mode,
revert/fork and `/voice`; these core routes are not documented.
