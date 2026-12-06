# Glossary

The domain language of morpheus. Architecture reviews and refactors name
modules after these terms; add a term here before naming a module after it.

- **Session** — one conversation: the `Session` record in `src/types.rs`, its
  messages plus identity (id, title, provider/model, agent panes). Persisted as
  JSONL by `src/session/store.rs`. A session is one of several the app keeps in
  its session cache.

- **Transcript** — the messages of a session as displayed and persisted
  (`Session::messages`). Distinct from the model-facing context records
  (`ContextManagerState`); the display transcript is never parsed back into the
  context.

- **Turn** — one user request and the agent's answer to it: what `run_turn`
  (desktop) or `start_agent_loop` (TUI) dispatches and `finish_turn` seals. A
  turn is one or more attempts.

- **Loop owner** (`reply_owner`) — the session a running main loop's events
  belong to: `active_loop_session_id`, falling back to the viewed session when
  no owner is recorded. Harness events carry no session id, so every handler
  that writes the transcript or the reply attempt resolves through it — using
  the viewed session instead is how a background turn's deltas, tool cards and
  errors leaked into whichever chat the user had switched to.

- **Attempt** — one streaming try inside a turn. `BeginAssistant` starts one;
  `ClearAssistant` retries one after a mid-stream failure. A retried attempt
  replaces its partial answer in place — same message, same position — so the
  bubble never blinks. An attempt ends at a tool call or at the turn's end; a
  partial that is never re-streamed is discarded at that boundary, not kept on
  screen for the rest of the turn.

- **Reply attempt** (`ReplyAttempt`) — the state machine that binds the current
  attempt to its transcript message and stages text/reasoning deltas until the
  first visible one. Session-agnostic and pure: it mutates the transcript it is
  given and never performs telemetry, persistence, speech or rendering.

- **Reply effect** (`ReplyEffect`) — what one reply reduction did:
  `Unchanged` (nothing visible moved), `Changed` (repaint), or `Opened` (a new
  assistant message opened, so the surface records telemetry).

- **Sub-agent activity** (`SubagentActivity`) — the display-only reducer of
  one sub-agent session's typed event stream (`SubagentEvent`): the
  chronological mini-chat transcript it grows live and the transcript it
  seals at turn end. Lives in `morpheus-agents` (`activity`); surfaces
  render it but never re-derive its semantics.

- **Turn end** (`AgentCoworkerTurnEnd`) — how one sub-agent turn ended
  (`end_turn`, `partial`, `incomplete`, `error`, `cancelled`). Owned by
  `morpheus-agents` (`turn_end`) because the activity reducer's
  `close_turn` consumes it; the harness re-exports it.
