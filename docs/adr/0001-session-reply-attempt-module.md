# 1. Session reply reduction lives in one module

- Status: Accepted
- Date: 2026-12-05

## Context

The desktop and the TUI each reduce the harness event stream into the shared
`Session` transcript. Desktop did it in `ReplyStream`
(`src/gui/routes/session/agent_loop.rs`); the TUI inlined the same attempt
state machine in `poll_events` as `stream_msg_id` plus `cleared_stream_msg`
(`src/tui/app/events.rs`). The two agreed on the semantics — a mid-stream
retry replaces the failed partial in place, and a partial that never
re-streams is pruned at turn end — but implemented them separately, so the
same fixes landed twice ("pair interrupted questions in model history",
"record rejected question calls in model history").

## Decision

Extract one `session::reply` module owning the attempt machine
(`ReplyAttempt`) and a pure `ReplyEffect` (`Unchanged`, `Changed`, `Opened`).

- It is **session-agnostic**: the caller resolves and guards the session and
  passes `&mut Session`; the TUI keys its attempts by session id next to the
  session it belongs to.
- It is **pure**: it never performs telemetry, persistence, speech or
  rendering; the surface acts on the returned effect.
- It is scoped to the **attempt machine only**: the reply stream's staging,
  in-place replacement and terminal discard. Tool-part record/complete, the
  Done/Stopped/Error cleanup and the assemble/transport shell stay
  surface-side for now — they are the next candidates, not this one.

## Consequences

- The two surfaces are now two adapters over one interface, which is what
  justifies the seam (one adapter would be hypothetical).
- Descoping the tool/done/transport work is deliberate and can be revisited;
  widening this module needs a superseding ADR rather than a diff.
