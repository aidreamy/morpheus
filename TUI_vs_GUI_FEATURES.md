# TUI vs GUI: Features Exclusive to the TUI

This document catalogs **substantial functional differences** — features in the Morpheus TUI (`src/tui/`) that are **absent** from the GUI (`src/gui/`). Cosmetic/visual-only features (ASCII wallpaper, animations, sparkle) are omitted. Only items verified by code inspection are listed.

---

## 1. Agent `/agents` Split-Pane Mode (Advanced Multi-Agent Orchestration)

### 1.1 Parked Agents Split
- **Files**: `src/tui/app/commands.rs:105-145`, `mod.rs:326`
- **Capability**: `park_agents_split()` moves the live split (with **running turns, stop signals, bound sessions**) to `parked_agents_split` slot; keeps receiving events; prompt returns to normal session view. `attach_parked_agents_split()` re-attaches **same pane objects** — running turns surface mid-stream, timelines and bound sessions exactly where left.
- **GUI status**: `AgentsSplit` exists (`src/gui/routes/session/agents_split.rs`) but **no park/attach, no hidden stack, no epoch gating**.

### 1.2 Hide / Restore Individual Panes (LIFO Stack)
- **Files**: `src/tui/app/commands.rs:605-756`
- **Capability**: `hide_focused_agents_pane()` (Ctrl+D) moves focused pane to `agents_hidden` LIFO stack **without deleting**; running turn stopped, bound session stays on disk. `restore_last_hidden_agents_pane()` (Ctrl+Z) pops stack, re-inserts at old position, rehydrates transcript from agent's own replay.
- **GUI status**: Present — `Ctrl+D` pushes the focused pane onto `session.agents_hidden`; `Ctrl+Z` outside the prompt restores it at the saved index.

### 1.3 Agent Pane Epoch (Stale-Event Guard)
- **Files**: `src/tui/app/mod.rs:309-319`, `commands.rs:477-483`
- **Capability**: Monotonic `agents_pane_epoch` bumped on **every** split replacement/teardown. Events carry epoch; handler drops events from stale epoch so a stopped pane can never bind its old session into a new pane sharing the index.
- **GUI status**: Absent.

### 1.4 Agent Pane Registry Sync (Harness-Side)
- **Files**: `src/tui/app/commands.rs:232-333`
- **Capability**: Mirrors pane set into `harness::agent_coworkers::set_coworkers()` on **every** lifecycle change (open, replace, park, re-attach, close). Registry descriptors carry pane identity (`coworker_id`), bound state, worktree name, effective CWD, model (from ACP `session_info` or committed `/models` pick). Manager pane (morpheus) uses global config.
- **GUI status**: Partial — `CoworkerRegistry` exists but not synced from a live/parked split with epoch gating.

### 1.5 Agent Pane Mirrors in Right Panel
- **Files**: `src/tui/app/commands.rs:335-380`, `routes/session/right_panel/agents.rs`
- **Capability**: Every pane (live or parked) owns a stable right-panel window opened on demand (pane-index routed). Mirror shows worktree pin (`⎇ name`) in description. Prunes mirrors of panes no longer in set.
- **GUI status**: Right panel has subagent windows but **no pane-index-routed mirrors for `/agents` panes**.

### 1.6 Slash Menu Source Sync
- **Files**: `src/tui/app/commands.rs:565-568`, `agents_dispatch.rs`
- **Capability**: Slash menu's command source follows pane set on **every** change (open, replace, close). Fresh confirm → pane 0 focused; teardown → morpheus set restored.
- **GUI status**: Absent.

### 1.7 Agents Picker with Instance Count
- **Files**: `src/tui/ui/agents_picker.rs` (referenced in `commands.rs:34-103`)
- **Capability**: Multi-select dialog; each pick carries `instances` count → that many independent panes (and sessions) for the same CLI. Binding reuse: k-th occurrence inherits persisted k-th occurrence's bound session.
- **GUI status**: Absent; GUI picker is single-instance per agent.

---

## 2. Prompt & Input Features

### 2.1 Prompt Correction (AI-Powered)
- **Files**: `src/tui/app/prompt_correction.rs`, `src/gui/routes/session/prompt_correction.rs`, runner in `src/prompt_correction.rs`
- **Capability**: One-off correction task spawned on shortcut; draft **never mutated**; spinner shown in shared row above prompt (yields to agent spinner); cancellable via Esc (cooperative cancel flag shared with nested blocking runtime); original draft remains editable while active.
- **GUI status**: Present via the composer band's `correct` control, through the same shared runner (`morpheus::prompt_correction`). No shortcut and no cancel path, and a failure only toasts.

### 2.2 Paste Burst Coalescer (Windows)
- **Files**: `src/tui/app/paste_burst.rs` + `mod.rs:460-464`
- **Capability**: Tracks cadence of plain character keys; `Enter` arriving mid-burst classified as paste artifact (newline) instead of user submit.
- **GUI status**: Absent.

### 2.3 Mouse Drag Selection with Auto-Scroll
- **Files**: `src/tui/app/mouse.rs` (extensive), `mod.rs:596-636`
- **Capability**: Drag selection across transcript; `drag_selection` anchor+focus stored unnormalized for flow-based highlighting (top line from `start_x` to end, bottom line from start to `end_x`, middle lines fully highlighted). Auto-scroll on drag near edges.
- **GUI status**: Absent; GPUI has drag but not terminal-style text selection.

---

## 3. Session & Persistence

### 3.1 Session Lock (File-Based Concurrency Control)
- **Files**: `src/session/store.rs` + `app/mod.rs:971-989`
- **Capability**: `switch_to_session()` acquires lock; refuses switch if another `morpheus` process holds it (toast warning). Lock released via `persist_and_release_current_session()` on switch/`/new`.
- **GUI status**: Absent.

### 3.2 Session Persistence with Async Diff Pipeline
- **Files**: `src/session/store.rs` + `app/mod.rs:583-603`, `945-943`
- **Capability**: JSONL files on disk; `diff_session` emits `MetadataDelta::Agents` only when pane set / hidden stack / mode actually changed. **Synchronous save** on open/close/park/attach (async writer has no flush on quit path). `save_current_agents_metadata()` used by hide/restore paths.
- **GUI status**: `SessionStore` exists but no diff pipeline, no synchronous metadata save on quit.

### 3.3 Title Generation (Async)
- **Files**: `src/tui/app/mod.rs:575-584`, `commands.rs`
- **Capability**: Async title generation task spawned after first real agent turn; `title_generated` flag prevents duplicate; `command_mode_turn` skips title generation for Command-mode turns.
- **GUI status**: Absent.

---

## 4. CLI Commands (Non-Interactive Surface)

### 4.1 Full CLI Grammar
- **File**: `src/cli/mod.rs` (395 lines)
- **Commands**:
  - `morpheus` — start TUI
  - `morpheus -c | --continue` — resume most recent session in CWD
  - `morpheus -s <id> | --session <id>` — resume specific session
  - `morpheus update [version] [-y]` — install latest/pinned release
  - `morpheus paths` — print storage directories
  - `morpheus whatsapp` — answer WhatsApp messages with agent (no TUI)
  - `morpheus workflow <action>` — run local workflow operation
  - `morpheus --check-keyring` — OS credential store diagnostic
  - `morpheus -h | --help [command]` — themed help (uses TUI theme registry)
  - `morpheus -v | --version` — print version
- **GUI status**: GUI is a separate binary (`morpheus-gui`); no CLI surface.

### 4.2 Keyring Diagnostic (`--check-keyring`)
- **File**: `src/tui/main.rs:146-224`
- **Capability**: Reports per-provider env/keyring availability; write/read/delete roundtrip via native OS store to prove end-to-end connectivity; exits non-zero on failures.
- **GUI status**: Absent.

### 4.3 WhatsApp Interface
- **Files**: `src/tui/main.rs:57-59`, `src/whatsapp/mod.rs`
- **Capability**: Standalone WhatsApp message answering without TUI.
- **GUI status**: Absent.

### 4.4 Workflow CLI
- **File**: `src/cli/workflow.rs`
- **Capability**: Durable local workflow operations.
- **GUI status**: Absent.

---

## 5. Download Route (Local Model Installer)

### 5.1 Searchable Model Picker with Categories
- **Files**: `src/tui/routes/download.rs` (624 lines), `app/mod.rs:254-255`, `render.rs:702-705`
- **Categories**:
  - **Text-to-Speech**: Piper voice bundles (downloaded from GitHub releases)
  - **Decision**: ONNX models for decision daemon
  - **Embedding**: ONNX embedding models
- **Features**: Progress streaming (bytes + %), unknown-total handling, searchable list, category status summary, enters via `/download` slash command.
- **GUI status**: Only mentioned in menu (`src/gui/app/menu.rs:14`) with tooltip "The local model installer is available in the terminal." (`src/gui/app/commands.rs:42`); **no route, no picker, no downloader**.

---

## 6. Voice / Speech (Advanced TUI Features)

### 6.1 Bass-Driven Equalizer (Real Audio Analysis)
- **Files**: `src/tui/speech.rs` (964 lines), `component/agent_spinner_bass.rs`
- **Capability**: Daemon synthesizes WAV + measures bass envelope (8 bars @ 30 fps). While playing, **real bass levels replace the Speak button**; each bar height = measured level for that band. Clicking bars replays.
- **GUI status**: GUI has speech (`src/gui/routes/session/speech.rs`) but **no bass envelope, no equalizer, no real-audio-driven bars**.

### 6.2 Inline Controls After Final Word
- **Files**: `src/tui/speech.rs:449-553`
- **Capability**: Controls painted on the **row holding the final word** of each answer, right after it — never on a row of their own. Older answers keep controls; audio stays replayable after new turns.
- **GUI status**: GUI renders controls but not inline-anchored to final glyph.

### 6.3 Auto-Generation + Background Synthesis
- **Files**: `src/tui/speech.rs:274-291`, `293-331`
- **Capability**: End-of-turn background generation (WAV left ready, linked into context); user starts playback via Speak button / Ctrl+Y. Prepared clip kept for instant first press with measured bass.
- **GUI status**: Partial — GUI has generation but not the prepared-clip + bass pipeline.

---

## 7. Advanced State Management (TUI App)

### 7.1 Update Check with Clickable Footer Button
- **Files**: `src/tui/app/commands.rs:860-911`, `render.rs:684-687`
- **Capability**: Boot-time GitHub release check; banner + toast with copyable install command; **session footer shows `v0.1.1 → v0.1.2` clickable button** that spawns `morpheus update` with raw tag and quits TUI.
- **GUI status**: Absent.

### 7.2 Telemetry with Session Summary
- **Files**: `src/tui/app/mod.rs:526-533`, `morpheus::telemetry`
- **Capability**: Consent-resolved (setup.json + env + CI hard-off); persistent install ID (UUID); per-session aggregate accumulator (`session_summary` at exit); feature deduplication per frame (`telemetry_last_feature`).
- **GUI status**: Absent.

### 7.3 Usage Dashboard (Token/Cost Tracking)
- **Files**: `src/tui/app/mod.rs:487-499`, `src/usage/`
- **Capability**: Per-request usage records loaded once, kept in RAM, refreshed on new events; period/provider aggregation; session cost in header (USD for USD-billed, **Hypercredit balance for Charm** — decreases as user spends, ◆ glyph in pink); thousands separators for large token counts.
- **GUI status**: Absent.

### 7.4 Left Panel Git Watcher + LSP Status Index
- **Files**: `src/tui/left_panel/explorer_status.rs` + `app/mod.rs:237-240`
- **Capability**: Background `git status` poller started on first Ctrl+F; LSP diagnostics version feeding explorer row colors; refreshed only while explorer visible and sources moved.
- **GUI status**: Absent.

### 7.5 Explorer Menu (Right-Click Context Menu)
- **Files**: `src/tui/left_panel/explorer_menu.rs` + `app/mod.rs:231-233`
- **Capability**: Floats above left panel, below modal dialog stack; appears on right-click over explorer row.
- **GUI status**: Absent.

---

## 8. Queue & Message Management

### 8.1 Queue Actions Grace Period
- **Files**: `src/tui/app/mod.rs:411-415`, `430-432`
- **Capability**: `queue_actions_grace_until` set to `now + QUEUE_ACTIONS_GRACE` when Queue Actions box opened; loop must wait for edit to submit before consuming head.

### 8.2 Edit Hold Queue
- **Files**: `src/tui/app/mod.rs:416-427`
- **Capability**: `edit_hold_queue` = `Some(NextRequest)` or `Some(NextLoop)`; pump waits for edit to land; cleared by `enqueue_pending_message`, ESC stop, queue-clear.

### 8.3 Queue Actions Deferred Start
- **Files**: `src/tui/app/mod.rs:428-432`
- **Capability**: `queue_actions_deferred_start` set when loop ended cleanly with next-loop message waiting but start deferred by queue-actions hold; consumed by `pump_queued_messages` once hold expires.

### 8.4 Next Request In-Flight Tracking
- **Files**: `src/tui/app/mod.rs:433-438`
- **Capability**: `next_request_in_flight` = true while head of `next_request` handed to loop channel but not yet acknowledged via `UserMessageInjected`; entry retired only on acknowledgment so message never lost if loop ends before injection.

### 8.5 Edit Requeue Hint
- **Files**: `src/tui/app/mod.rs:439-443`
- **Capability**: `edit_requeue_hint` = owning session, queue, original position; re-submitting into same queue re-inserts at tracked position; other queue appends at end and drops hint.

### 8.6 Active Queue Actions Session Guard
- **Files**: `src/tui/app/mod.rs:444-446`
- **Capability**: `active_queue_actions_session` = session that owned queue when box opened; actions from box left open across session switch rejected.
- **GUI status (all above)**: Absent.

---

## 9. Todo Wake System

### 9.1 Auto-Wake with Budget & Deduplication
- **Files**: `src/tui/app/mod.rs:378-394`, `agent_loop.rs`
- **Capability**:
  - `todo_wake_last_items` = open-items listing last wake fired with; fires again only when list **changed**.
  - `todo_wakes_left` = remaining auto-wakes for current interaction (budget caps synthetic turns).
  - `todo_wake_in_flight` = set before `start_agent_loop` so reset can distinguish wake's own start from others.
- **GUI status**: Absent.

---

## 10. Image Handling

### 10.1 Image Retry Logic (Text-Only Fallback)
- **Files**: `src/tui/app/mod.rs:545-554`
- **Capability**: `last_image_sources` = original pasted locations for retry; `turn_had_images`, `image_retry_done` flags; on provider rejection, retries as text-only.
- **GUI status**: Absent.

---

## 11. Gateway / Authentication

### 11.1 Gateway Device Sign-In Flow
- **Files**: `src/tui/app/gateway_recommendation.rs` + `mod.rs:555-574`
- **Capability**: Provider-neutral (Charm, GitHub Copilot, any offered gateway); `gateway_signing_in` blocks new recommendations; `gateway_declined` = user declined this run; `gateway_model_pick` = model picker opened by `Authorized` event with parked message.
- **GUI status**: Absent.

### 11.2 Free Gateway Recommendation Dialog
- **Files**: `src/tui/routes/session/free_gateway_recommendation.rs` + `render.rs:93-96`
- **Capability**: Fake-streaming text advances per rendered frame (wall-clock-compensated).
- **GUI status**: Absent.

---

## 12. Agent Activity & Spinner

### 12.1 Agent Activity Tracking
- **Files**: `src/tui/app/mod.rs:478-484`
- **Capability**: `agent_activity` = what running loop is doing (drives spinner label); set at loop start, narrowed by events, re-derived at next loop start; last event wins (parallel tool calls not refcounted).
- **GUI status**: Absent.

### 12.2 Shared Agent Spinner with Bass
- **Files**: `src/tui/component/any_spinner.rs`, `agent_spinner_bass.rs`
- **Capability**: Single spinner row shared by agent loop, prompt correction, `/agents` panes; bass-driven equalizer mode for voice playback.
- **GUI status**: GUI has spinners but not shared row with bass mode.

---

## 13. Right Panel Resizing

### 13.1 User-Dragged Right Panel Width
- **Files**: `src/tui/app/mod.rs:617-619`, `mouse.rs`
- **Capability**: `right_panel_width` (0 = built-in default); `right_panel_resizing` drag state on left edge.
- **GUI status**: Absent.

---

## 14. Test Infrastructure (Summary)

| Aspect | TUI | GUI |
|--------|-----|-----|
| Test modules | 18 (`src/tui/app/tests/`) | Minimal |
| Coverage | Render, keys, commands, dialogs, mouse, sessions, agent loop, telemetry, gateway, speech, etc. | Basic only |
| Benchmarks | 4 suites (`src/tui/bench/`) | None |

---

## Summary Table (Functional Only)

| Feature Category | TUI | GUI | Notes |
|------------------|-----|-----|-------|
| **Parked Agents Split** | ✅ Full | ❌ | Persists running turns, re-attaches mid-stream |
| **Hide/Restore Panes** | ✅ Ctrl+D/Z | ✅ | LIFO stack, rehydrate from agent replay |
| **Agent Pane Epoch** | ✅ | ❌ | Stale-event guard on split lifecycle |
| **Registry Sync** | ✅ Full | Partial | Harness-side, epoch-gated |
| **Pane Mirrors** | ✅ Index-routed | ❌ | Worktree pins, brand logos |
| **Slash Menu Sync** | ✅ | ❌ | Follows pane set on every change |
| **Agents Picker Instances** | ✅ Multi-instance | ❌ | Binding reuse across occurrences |
| **Prompt Correction** | ✅ AI + spinner | ❌ | Cancellable, draft preserved |
| **Paste Burst Coalescer** | ✅ Windows | ❌ | Enter→newline in burst |
| **Mouse Drag Selection** | ✅ Flow-based | ❌ | Auto-scroll on drag |
| **Session Lock** | ✅ File-based | ❌ | Concurrency control |
| **Async Diff Persistence** | ✅ Sync on quit | ❌ | MetadataDelta::Agents |
| **Title Generation** | ✅ Async | ❌ | Skips Command mode |
| **CLI Commands** | ✅ 9 commands | ❌ | Separate binary |
| **Keyring Diagnostic** | ✅ Roundtrip | ❌ | `--check-keyring` |
| **WhatsApp Interface** | ✅ Standalone | ❌ | No TUI |
| **Workflow CLI** | ✅ | ❌ | Local operations |
| **Download Route** | ✅ 3 categories | ❌ Menu only | TTS, Decision, Embedding |
| **Bass Equalizer** | ✅ Real audio | ❌ | 8 bars @ 30 fps |
| **Inline Voice Controls** | ✅ After final glyph | Partial | Not glyph-anchored |
| **Auto-Gen + Prepared** | ✅ | Partial | Background + instant play |
| **Update Footer Button** | ✅ Clickable | ❌ | Spawns update pipeline |
| **Telemetry** | ✅ Session summary | ❌ | Install ID, feature dedup |
| **Usage Dashboard** | ✅ Hypercredits | ❌ | ◆ pink, decreasing |
| **Git Watcher + LSP** | ✅ Background | ❌ | Explorer row colors |
| **Explorer Menu** | ✅ Right-click | ❌ | Floats above panel |
| **Queue Grace/Hold** | ✅ 3 mechanisms | ❌ | Edit hold, defer, grace |
| **Todo Wake Budget** | ✅ Dedup + cap | ❌ | Changed-list + budget |
| **Image Retry** | ✅ Text fallback | ❌ | Original sources tracked |
| **Gateway Sign-In** | ✅ Provider-neutral | ❌ | Charm/Copilot/any |
| **Free Gateway Dialog** | ✅ Fake streaming | ❌ | Wall-clock compensated |
| **Agent Activity** | ✅ Drives spinner | ❌ | Last-event-wins |
| **Shared Spinner + Bass** | ✅ | ❌ | Single row, bass mode |
| **Right Panel Resize** | ✅ Drag edge | ❌ | User-dragged width |
| **Test Suite** | ✅ 18 modules | Minimal | Render, keys, mouse, dialogs |

---

## Conclusion

The TUI implements **substantial multi-agent orchestration state machines** (parked splits, epoch gating, hide/restore, registry sync) that have no equivalent in the GUI. It also provides a **full non-interactive CLI surface** (update, paths, whatsapp, workflow, keyring diagnostic) and **terminal-native integrations** (paste burst coalescing, mouse drag selection, git watcher, right-click explorer menu) that are architecturally incompatible with GPUI's retained-mode model.

The GUI shares the core agent harness, session model, issues route, compaction, basic speech, and a simpler agents split — but lacks the advanced orchestration layer, queue management, todo wake system, gateway flows, download installer, and test/bench infrastructure that the TUI builds on top of the shared foundation.