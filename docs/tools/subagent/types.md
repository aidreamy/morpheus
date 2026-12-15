# `subagent` data types

The crate defines the call's input and output types. Both derive `Serialize`
+ `Deserialize`, so they round-trip through the tool-call JSON directly. In the
live harness, `subagent_call` returns a task receipt instead of waiting for the
output (see [background tasks](subagent.md#background-tasks-and-reports)).

---

## `SubAgentCallInput` - the `subagent_call` arguments

```rust
pub struct SubAgentCallInput {
    /// The agent harness to call (e.g. "gemini"). Must be one of the
    /// supported agents listed in the tool description.
    ///
    /// Optional: if omitted (or empty), an internal agent runs the task
    /// instead - a fresh nested harness with an empty context, in
    /// auto-approve mode, that persists nothing and returns only its final
    /// report.
    pub agent: Option<String>,

    /// The message to send to the sub-agent.
    ///
    /// Optional: if omitted (or empty), the last message sent to a
    /// sub-agent in this session is reused automatically. If no sub-agent
    /// has been called yet, an error is returned telling the caller to
    /// provide one.
    pub input: Option<String>,

    /// Mark the task as a code review. The harness appends a severity
    /// header contract to the prompt and enforces the header on the report.
    pub code_review: bool,

    /// Resume the external agent's most recent session (default `true`).
    /// Set `false` to start a fresh session. Ignored for the internal agent.
    pub continue_session: bool,

    /// Short task description for the sub-agent list entry. Required for
    /// non-review tasks; inferred for code reviews.
    pub description: Option<String>,
}
```

Both fields are optional - deliberately. The combination of what is present
and what is missing selects the behavior:

| `agent` | `input` | Behavior |
|---|---|---|
| `"gemini"` | `"…"` | External ACP harness `gemini`, with the message. |
| `"gemini"` | omitted / `""` | External ACP harness `gemini`, reusing the last message. |
| omitted / `""` | `"…"` | **Internal** agent, with the message. |
| omitted / `""` | omitted / `""` | **Internal** agent, reusing the last message. |

The `agent` value must be one of the names in the
[agent registry](acp.md#the-agent-registry) (`ACP_AGENTS`); anything else is
rejected by [`validate_agent`](acp.md#validate_agent) with a
`"Unsupported agent …"` error.

---

## Task receipt (what `subagent_call` returns now)

The tool returns a JSON receipt, not the final report:

```json
{
  "output": "Background sub-agent '<agent>' spawned (task_id: bg-1). Its final report will arrive as an [automated notification]. Use subagent_status to check progress.",
  "stop_reason": "spawned",
  "task_id": "bg-1"
}
```

`stop_reason` is `spawned`; the real outcome arrives later as an automated
notification or through `subagent_status`.

## `SubAgentCallOutput` - the agent turn result

```rust
pub struct SubAgentCallOutput {
    /// The sub-agent's report: its FINAL message - the text written after
    /// its last tool call (see `subagent::closure::TurnClosure`), not the
    /// concatenation of every message of the turn.
    pub output: String,
    /// Why the prompt turn ended: a snake_case ACP stop reason (e.g.
    /// `end_turn`, `cancelled` - the spec-mandated answer to a
    /// `session/cancel`), or the client-side terminal marker `error` when
    /// the harness failed mid-turn. There is no timeout: the turn runs
    /// until the agent ends it or the user stops it.
    pub stop_reason: String,
}
```

The ACP turn produces this value; the harness records it on the background
task, and the background report carries `output`. The two fields
tell the caller everything needed to judge the outcome:

- `output` - the external ACP harness's FINAL message (the last message of
  the turn, with a fallback to the last completed message when the turn
  ends right after a tool call), or the internal agent's final report.
- `stop_reason` - the snake_case ACP stop reason of the completed turn (e.g.
  `end_turn`, `cancelled` when the user stopped it via `session/cancel`,
  `refusal`); or `"error"` when the ACP turn failed mid-flight with partial
  output already produced.

For the external path, a **hard failure** (validation error, or a turn
failure with no output at all) is returned as an `Err` string instead
of an output struct - see the [acp page](acp.md#errors) for the exact cases.
