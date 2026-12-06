# 2. The reply attempt owns the tool-call boundary

- Status: Accepted
- Date: 2026-12-06
- Supersedes: [1. Session reply reduction lives in one module](0001-session-reply-attempt-module.md),
  for the tool-call boundary only

## Context

ADR 1 kept the module to the reply stream's staging, in-place replacement
and terminal discard, and listed "tool-part record/complete" among the next
candidates. Reading the two adapters side by side, the tool-call event itself
is an attempt boundary, not a tool-part concern: the provider has moved from
text to a tool call, so the attempt's answer is complete.

The two adapters disagreed on that boundary. The desktop closed the attempt
and discarded an unreplaced mid-stream retry (`discard_retry` then `begin`); the
TUI only reset the attempt (`begin`). So a failed partial whose replacement
arrived as a tool call stayed on screen for the rest of the turn in the TUI
while the desktop dropped it at the call. The same seeding fix landing twice
is what ADR 1 exists to prevent.

## Decision

Move the tool-call attempt boundary into `ReplyAttempt` as
`tool_call(&mut self, session)`: discard a retry that will never re-stream,
then reset the attempt. Both adapters call it, so the divergence is gone.

The rest stays surface-side, unchanged: the tool-part record/complete (the
desktop keeps one message per call, the TUI appends the part to the assistant
message - different transcript layouts, not one seam), the Done/Stopped/Error
map sealing and the assemble/transport shell.

## Consequences

- One boundary, one interface: the attempt ends at a tool call the same way on
  both surfaces.
- The tool-part placement stays two implementations on purpose; a future module
  there would have to unify the layouts first (a superseding ADR).
