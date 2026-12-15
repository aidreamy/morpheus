# The `subagent` crate: calling sub-agents

`subagent` lets the agent delegate a task to another agent - either an
**external ACP agent harness** (gemini, goose, opencode, kilo, claude, codex,
…) driven through the [Agent Client Protocol](https://agentclientprotocol.com/),
or the **internal sub-agent** (a nested harness that runs the task with a
fresh, empty context). Both are reached through a *single* visible tool,
`subagent_call`; the model never sees two tools.

| Tool | What it does |
|---|---|
| [`subagent_call`](acp.md) | Spawn a sub-agent task in the background. `agent` names the ACP harness to run; omitting it routes to the internal agent. Returns a task receipt immediately. |
| `subagent_status` | Check one background task by `task_id`, or list this loop's tasks and their statuses. |

The crate has three pieces:

- [`SubAgent`](#the-subagent-wrapper) - the wrapper. Owns the tool
  description (tailored to the harnesses actually installed) and the
  last-input storage.
- [`acp`](acp.md) - the external-harness engine: the ACP registry, PATH
  detection, and the full ACP client turn (initialize → session/new →
  session/prompt).
- [`types`](types.md) - the input and output structs.

OpenCode is the one agent with a richer transport: it is driven through its
own `opencode serve` HTTP/SSE server instead of ACP (see
[opencode.md](opencode.md)), and the routing is invisible to every caller.

---

## The `SubAgent` wrapper

```rust,ignore
use morpheus_agents::SubAgent;

let sub = SubAgent::new();
sub.resolve_input(Some("review this PR".into()))?;   // stores + returns
sub.resolve_input(None)?;                            // reuses the stored message
```

`SubAgent::new()` builds a `description_call` - the ready-to-serve MCP tool
description for `subagent_call` - and an empty last-input store.
`SubAgent::default()` is `SubAgent::new()`.

The wrapper's public surface:

| Member | Purpose |
|---|---|
| `description_call` | The `subagent_call` tool description (name, prose, schema). |
| `set_note(text)` | Rebuild the description with `text` interpolated into the prose flow (used by the harness to teach the internal-agent path). An empty note keeps the original description byte-for-byte. |
| `resolve_input(input)` | Resolve the effective input message, storing/reusing it (below). |

### Input reuse: retries without re-typing

`resolve_input` implements the "last message" convention:

- `Some(text)` with non-empty text → the text is stored as the last message
  and returned.
- `Some("")` or `None` → the **stored** message is returned, so a failed call
  can be retried without re-writing the whole prompt.
- Nothing stored yet → an `Err` explaining that no sub-agent message exists
  yet and asking for an `input` argument.

The store is per-instance, and the harness creates one `SubAgent` per agent
loop - so stored input never leaks across sessions, and no `clean()` is
needed.

### The tool schema

`description_call`'s `inputSchema` is deliberately permissive - **neither
argument is required**:

- `agent` - optional string, restricted to an `enum` of the agent names.
  When omitted (or empty), the call routes to the internal agent.
- `input` - optional string; falls back to the stored last message.

The `enum` is computed from [`detect_installed()`](acp.md#detect_installed):
only harnesses found in `PATH` are listed. If none are installed, the enum
keeps the full agent list anyway (so the model can still attempt a call) and
the description says to install one.

---

## Two implementations, one tool

### External ACP harness (when `agent` is provided)

The named harness is spawned in ACP server mode and driven through a full
[Agent Client Protocol](https://agentclientprotocol.com/) turn as a client:
`initialize` (advertising the `fs` capability) → `session/new` (or a
`session/resume` of the stored id, rooted at the workspace directory) →
`session/prompt` with the task as the user message, authenticating lazily if
the open or the prompt is rejected with `auth_required`. Agent message chunks
stream back in real time; the turn ends when the prompt response arrives with
a stop reason. The `/agents` panes keep that session alive between turns
instead of re-spawning it. The engine is documented on the
[acp page](acp.md). Only agents with **ACP support** are registered - the
protocol contract replaces the fragile per-CLI flag scraping of the old
one-shot integration, so any harness in the official ACP registry works.

### Internal agent (when `agent` is omitted or empty)

The harness intercepts the call and runs a **nested harness** instead:

- starts with an **empty context** (no conversation history, no parent
  state);
- runs in **auto-approve (Yolo) mode** - no permission dialogs;
- **persists nothing** - the sub-agent's session state does not survive;
- **returns only its final report**; its streaming text is forwarded live to
  the TUI;
- cannot ask the user questions or stop the loop: `ask_questions` and
  `stop_agent_loop` are removed from its tool set so it never even sees
  them (it must end with a written answer);
- can call `subagent_call` itself: its children run under the worker's own
  task identity and report to that worker, not to the main chat.

The internal sub-agent uses its own prompt, so it never inherits the main
agent's review-loop mandate (it would otherwise nest review sub-agents
indefinitely).

---

## Background tasks and reports

`subagent_call` no longer waits for the sub-agent to finish. It registers the
claim and returns a JSON receipt immediately:

```json
{
  "output": "Background sub-agent 'internal' spawned (task_id: bg-1). Its final report will arrive as an [automated notification]. Use subagent_status to check progress.",
  "stop_reason": "spawned",
  "task_id": "bg-1"
}
```

How the report returns:

- **Main chat**: the completion arrives later as an `[automated notification]`
  injected into the conversation, with the final report (or the last partial
  output on failure). The chat can finish its turn while a task runs and
  receive the report on a later turn.
- **Internal workers and Morpheus panes**: they wait for their children before
  publishing their own final report, then pass each child's report up to the
  immediate parent.
- **Scope**: reports stay with the task's owner. A session owns its top-level
  calls; each internal worker owns its children. Canceling a parent cancels
  its task tree.
- **Where it shows**: the report surfaces in the pane that owns the task. Two
  parallel spawns of the same agent keep separate call identities.
- **Polling**: `subagent_status` returns a task's status (`running`,
  `completed`, `failed`) and report without consuming the notification. The
  push and the poll see the same report text.
- **Duplicate guard**: an external call with `continue_session: true` is
  rejected while that agent already has a running task for the same owner.
  Wait for the first task or set `continue_session: false`.

The registry keeps up to 100 tasks; finished, delivered tasks are pruned
first. A stored report keeps its last 8 192 characters; the task also keeps
the first 160 characters of the prompt for context.

## The harness and permission model

The harness wires the crate together:

- It calls `set_note(SUBAGENT_INTERNAL_NOTE)` at startup so the description
  naturally explains the internal-agent routing.
- `subagent_call` is gated by the permission system: **not available in Ask
  mode**, **always needs approval in Build mode** (regardless of which
  agent), and only Yolo mode runs it without asking. `subagent_status` is a
  read-only poll and is allowed in every mode.

---

## Summary

- One tool, two targets: an external ACP harness (`agent` set) or the
  internal sub-agent (agent omitted/empty).
- Calls run in the background by default: `subagent_call` returns a task
  receipt, and the final report arrives as an automated notification.
- `agent` and `input` are both optional; `input` falls back to the last
  message sent in this session.
- The tool description adapts to what is installed on `PATH`.
- The internal sub-agent is a clean-room nested harness: empty context,
  auto-approve, no persistence, final report only. It can delegate nested
  children, and workers and panes wait for their children before reporting.

Next: the [data types](types.md), then the [acp engine](acp.md) - the agent
registry and the ACP client turn.
