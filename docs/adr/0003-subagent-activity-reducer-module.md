# 3. The sub-agent activity reducer lives in `morpheus-agents`

- Status: Accepted
- Date: 2026-12-06

## Context

The right panel reduced the typed sub-agent event stream (`SubagentEvent`)
into `SubagentActivity` — the chronological mini-chat transcript one
sub-agent session shows while its turn runs, and the transcript its turn
seals — inside `src/tui/routes/session/right_panel/types.rs`. The reducer was
pure display state (no terminal, no protocol client, no session handle), but
it lived beside the TUI's PTY windows, spill files, scroll state and
renderers. `morpheus-agents` already owns the stream that feeds it
(`events`), the final-message accumulator (`closure`) and the review
severity DSL (`severity`), so the stream's semantics had two homes: the
crate that produces events and the surface that consumes them.

The reducer's turn-closing interface also consumed `AgentCoworkerTurnEnd`,
the harness's turn-end vocabulary (`morpheus::harness::agent_coworkers`),
which put the display-only reducer on the wrong side of the dependency.

## Decision

Move the reducer into `morpheus-agents`:

- `activity::SubagentActivity` — with `SubagentTimelineEntry`,
  `SubagentToolCall` and its archival bounds — owns the stream-to-transcript
  reduction: `apply`, `seal`/`seal_completed`/`seal_failed`,
  `open_turn_input` and `close_turn`.
- `turn_end::AgentCoworkerTurnEnd` moves with it. Every reader of the enum
  is a sub-agent consumer (the report block a requester reads, the
  `agents_call` registry and `close_turn`), and `close_turn` cannot consume
  a harness type without a cycle. The harness re-exports it, so every
  `morpheus::harness::agent_coworkers` path is unchanged.
- The reducer stays **pure and surface-agnostic**: no rendering, no scroll
  state, no PTY windows. The TUI keeps `SubagentActivityLine`,
  `activity_lines`, the height math, the diff renderables and the pane
  mirror; they consume the reducer through the crate interface.

## Consequences

- The right panel and any future surface (a persisted transcript, a web
  view) become adapters over one reducer, and the event stream and its
  reducer can evolve together instead of a surface re-deriving the stream's
  semantics.
- The module tests that exercised the reducer's semantics directly moved
  with it; the surface's integration tests (routing, sealing through a PTY
  window) stayed in the TUI.
- Descoping the renderers and the pane/window state is deliberate; moving
  rendering into the crate needs a superseding ADR rather than a diff.
