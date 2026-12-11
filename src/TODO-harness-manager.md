# Primary harness and Manager selection

This checklist tracks the next part of Phase 1. The shipped TUI preview
(`f2eccc00`) connects one panel to the Manager MCP server for a live split.
This work adds focus-based Manager selection and makes the primary chat a
first-class destination for Morpheus, ACP agents, and native agent servers.

**Status: open.** Review every section of this checklist against the current
diff before a review sign-off or commit. Record evidence for completed work.
When a row combines implemented behavior with a gap, track each separately.
Close a task group after its **Verify** criteria pass. Phase 1 remains open
until all Phase 1 tasks and acceptance checks pass. Use harmless documentation
work for end-to-end tests.

## Verification evidence

- Native MCP registration was verified against isolated local servers for
  OpenCode 1.19.5 and Kilo 7.8.32. In both cases `POST /mcp` registered a
  fixture stdio server and `GET /mcp` reported it connected. This check
  exercised registration and discovery without a model turn.
- Both installations also negotiated ACP v1, opened a session, and listed
  tools from the fixture MCP server through `session/new` in a temporary
  workspace.
- Cargo passed 104 TUI command tests, 26 TUI message action tests, 56
  desktop unit tests, 112 session tests, 56 coworker tests, and 9 MCP
  server tests. The final fork recheck passed 7 library tests. The Manager suite
  passed 49 library and 19 TUI tests, with two library tests ignored.
  Coverage includes the TUI primary ACP fixture, model selection,
  exclusive promotion and fallback, scoped promotion and editing,
  peer-task membership and cycle checks, durable receipt lookup, retries,
  revoked-grant rejection, and a Morpheus-originated peer task with a
  persisted update and report.
- A desktop run on an isolated X11 display passed with an ACP fixture in
  the primary chat and with native OpenCode connected to a local model
  fixture. Both runs synthesized receipts from two ACP workers and
  verified pane promotion and last-Manager fallback in saved session state.
- A separate desktop run used OpenCode 1.19.5 with the live
  `opencode/deepseek-v4.1-flash-free` model as the native primary Manager.
  It accepted two tasks, gathered both ACP fixture worker receipts, and
  quoted both reports in an attributed assistant turn.
- A desktop run with that native primary Manager and two installed Kilo
  7.8.32 ACP workers backed by the live Flint model returned `ATRIUM-17`
  from `README.md` and `BASALT-42` from `GUIDE.md`. The primary assistant
  cited both completed receipts.
- The TUI reopened the native desktop session with the selected OpenCode
  harness and Manager state. Command mode then ran `pwd` through Bash and
  recorded the local result in the same session.
- The desktop reopened the TUI ACP fixture session, restored its harness
  and transcript, and recorded a Command turn under the same session ID.
- On the desktop, Kilo 7.8.32 completed an attributed primary-chat Build turn
  through ACP and through its native server. In both runs, `pwd` produced a
  local Bash result in Command before Build resumed the chosen transport.
- The desktop ACP approval fixture received allow-once, deny, and a
  cancellation while waiting for an approval. The next turn accepted a new
  approval without inheriting the previous request.
- A TUI fixture run synthesized both ACP worker reports and stored their
  durable pane IDs in the receipts. The desktop scope picker assigned a
  Morpheus worker, edited the assignment after returning focus to the pane,
  and kept the primary Manager active.
- The TUI ran `pwd` in Command with the ACP harness selected and then
  received the next answer from the same ACP binding after returning to
  Build.
- A desktop ACP fixture served as a pane Manager and returned two
  pane-owned worker receipts. A local model fixture exercised the Morpheus
  harness as both the primary Manager and a promoted pane in both interfaces.
  Each Morpheus run synthesized the two attributed ACP worker reports.
- A promoted native OpenCode pane using a live model dispatched both ACP
  fixture workers and waited on their receipts. Both completed reports
  were saved under the promoted pane's durable ID.
- OpenCode ACP also coordinated two desktop workers from a promoted pane
  with a local model fixture. The TUI synthesized two worker receipts with
  native OpenCode and the local model fixture.
- Native Kilo also discovered Morpheus MCP and synthesized two worker
  receipts on the desktop with a local model fixture. OpenCode ACP
  completed a standalone turn against that same model fixture.
- Two desktop ACP fixtures exchanged a workflow-scoped request,
  clarification, blocker, artifact reference, and report. After reopening
  that session in a new desktop process, the primary fixture read all
  three updates from the saved receipt with its original Manager scope.
- The TUI repeated the peer workflow and read all three updates after
  restarting. The desktop also exited with a peer task still active and
  reopened the pending receipt as interrupted, with its updates intact.
- The desktop changed tabs during a delayed ACP turn. The delayed reply
  landed in the original tab, while a different ACP harness answered in
  the new tab. Duplicate worker search and mouse confirmation selected the
  second pane's durable ID.
- A configured ACP fixture failed initialization in both frontends. The
  primary chat reported the error and resumed its previous binding when
  that harness was selected again.
- The desktop split header displayed the selected OpenCode logo and moved
  the Manager indicator with promotion. The primary mode cycle respected
  the exclusive pane, ran Bash in Command, and offered Manager again after
  the pane received an explicit scope.
- The scope picker preserved the duplicate label and effective workspace
  in the narrow 900-by-700 desktop layout under the light Sakura theme.
  Mouse confirmation stored the intended worker's durable ID.
- The TUI fork regression reloaded the new branch without the parent
  harness binding, pane bindings, or Manager grant. The original session
  retained its existing primary and pane bindings. The desktop forked an
  external prompt after a local Command turn and opened a distinct ACP
  session when the child received its first prompt.
- The TUI primary ACP fixture negotiated its model choices and rejected a
  prompt aimed at an expired binding before dispatch. After Morpheus saved
  the replacement binding, resending the prompt used the chosen model.
- A live TUI run with native OpenCode and two Kilo ACP workers accepted
  both tasks and persisted one report. The other report remained pending
  past the test window, so this run did not verify a two-report synthesis.
- Standalone ACP checks exercised two installed harnesses. Kilo 7.8.32
  initialized and completed a model turn. OpenCode 1.19.5 initialized and
  opened the session, but did not return from the test prompt within
  50 seconds. Both tests were independent of the Morpheus UI.

## Review before commit

- [x] Revoke the primary Manager's MCP grant when it leaves Manager mode.
  Re-entering Manager mode requires a new grant and transport connection.
- [x] Keep local compaction and rewind controls from editing the Morpheus
  context while the primary chat uses an external harness.
- [x] Keep the desktop scope confirmation visible during search and reserve
  `/harness` and `/manager` from conflicting backend menu entries.
- [x] Verify focused Morpheus promotion and selection as a scoped worker
  through both frontends.
- [x] Verify primary plan, usage, model selection, and published commands
  in the TUI ACP fixture.
  [Primary ACP regression](tui/app/tests/commands.rs)
- [ ] Verify the same primary metadata paths through native transports
  and the desktop GUI.
- [x] Exercise workflow-scoped peer requests, typed updates, and persisted
  receipt lookup end to end across a desktop restart.
- [x] Repeat the persisted peer lookup through the TUI.
- [ ] Exercise the same receipt lookup after restarting the Morpheus host.
- [x] Move durable receipt writes outside the coworker registry lock.
  Revalidate the scope before publishing. The MCP suite tested that prepared
  work stays invisible and a changed scope prevents publication.
  [Delegation regression](mcp-server/tests.rs)
- [x] Complete the desktop multi-worker run with a live native Manager and
  two live ACP workers. Verify scoped addition, editing, and fallback with
  desktop fixtures.
- [ ] Complete the remaining transport, cancellation, and restart
  acceptance checks before committing Phase 1 as complete.

Clippy passed for the changed packages with `--no-deps`, with zero
diagnostics on added or modified lines. The dependency-inclusive run is
blocked by six pre-existing `large_enum_variant` and `result_large_err`
errors in `morpheus-tools` computer automation.

## Interaction contract

| Prompt focus | Command or action | Expected behavior |
| --- | --- | --- |
| Agent panel (`Alt+1`–`Alt+9`) | `/manager` | On a worker, promote the focused panel as the sole Manager and revoke all other Manager grants, including the primary chat's grant. On a Manager, demote the focused panel, keep any remaining Managers, and restore the primary chat as sole Manager if none remain. |
| Agent panel | `/manager add` | Open the searchable `/models`-style picker to assign an initial orchestration scope to the focused panel. Confirming makes it an additional Manager and keeps the existing Managers active. |
| Manager panel | `/manager edit` | Open the same picker with that Manager's scope preselected. Confirm to change its worker assignments while retaining its role and the other Managers. |
| Primary chat (`Alt+0`) | `/harness` | Open a searchable, single-select list with Morpheus and the installed or configured ACP and native agent backends available to the session. Confirm to change the primary chat backend in place. |
| Primary chat | Select the Manager mode | Use the chosen primary harness to coordinate when its transport supports delegation. |
| Primary chat | Select Build or Yolo | Use the selected primary harness and its permission capabilities. Ask is available with Morpheus. |
| Primary chat | Select the Command mode | Route shell input through Morpheus' existing Command path. Leaving Command restores the selected harness. |

`/manager` belongs to pane focus and `/harness` belongs to primary focus.
Command availability applies equally to the slash menu, typed input, and
mouse or keyboard activation. Both pickers resolve stable IDs internally.
The header uses the project's brand styling in the TUI and the existing
agent logo in the GUI. Each surface shows where delegation is active.

### Scoped orchestration

The picker shows the candidate worker panels and their existing assignments.
Search by agent name or by the labels already used by `/agents`, including
duplicate labels such as `opencode#1` and `opencode#2`. A session-wide Manager
can coordinate the unassigned panels. Under the proposed initial policy, an
explicitly assigned worker has one Manager for direct dispatch. A second
Manager can request work through the owner. Scope edits show any reassignment
before confirmation. Each task has one owner for its result and one explicit
synthesis owner when several scopes contribute to a workflow. Selecting
Manager mode in the primary chat can restore its session-wide role alongside
already scoped panels. While a pane holds the exclusive role, the primary
mode cycle omits Manager until that pane is demoted or receives a scope.

A peer request starts a workflow for its sender and recipient. The sender
can explicitly include other active Managers for follow-up tasks.
A follow-up inherits the workflow membership and cannot enlarge it. Both
parties to an active task can use `agents_peer_update` to exchange
clarifications, blockers, and artifact references. A reference communicates
where to find an artifact under the recipient's existing workspace access.
Updates stay in the task inbox and do not start another turn.

A peer request carries an objective, constraints, expected result, and any
references in its input. Its receipt ID correlates the final reply and
updates. The sender owns the receipt, and the root task's sender owns the
workflow synthesis. An idle external Manager reads later results by receipt
on its next turn. A retired grant can no longer query the task.

Example: with the primary chat in Manager mode, focus OpenCode and run
`/manager add`. Select two documentation workers. OpenCode coordinates those
workers, and the primary Manager can request a documentation result from
OpenCode while coordinating any unassigned workers itself. `/manager edit`
changes OpenCode's assignments. Bare `/manager` on OpenCode demotes it and
keeps the primary Manager active.

If bare `/manager` instead promoted OpenCode as the sole Manager, running it
again on OpenCode returns coordination to the harness selected in the primary
chat. If another pane is still a Manager, that pane keeps its role and the
primary chat retains its current role.

## Design boundaries

- **A destination has a backend, a mode, and a coordination role.** Selection
  of a transport, control of tool permissions, and permission to delegate
  change for different reasons. Explicit transitions let both surfaces
  enforce the same policy, including the existing internal Manager path.
- **The primary chat stays the primary chat.** Preserve its session ID,
  prompt, transcript, and focus. Route turns through a shared adapter that
  reuses the transport lifecycle already available through `SessionHandle`.
  Let the local transcript retain provenance across switches. Resume the
  external backend's own context through its confirmed session binding.
- **Morpheus owns delegation.** Reuse `CoworkerRegistry`, the worker queue,
  and the existing `rmcp` server. Scope grants and receipts by session and
  participant. Route Manager-to-Manager coordination through the same host
  policy, with task references and explicit access to shared results.
- **The session log owns durable state.** Store selected backends,
  transport-scoped bindings, participant IDs, and role changes through the
  JSONL history projection. Restore connections and credentials in memory.
  Represent interrupted work explicitly so reopening a session cannot
  repeat an operation with side effects.

## Review order

1. Land the shared state and persistence with legacy-session tests (1–2).
2. Wire focus-based single-Manager selection into the existing panel flow.
   Review the permission transition before enabling multiple Managers (5, 7–8).
3. Wire the primary adapter to a first ACP harness, then the native chat
   adapter and transport discovery. Review switch, resume, and Command mode
   in isolation from primary delegation (3–4, 7–8).
4. Enable primary coordination, scoped Managers, and Manager-to-Manager
   communication after their end-to-end checks pass. Update both usage
   guides (5–9).

## 1. Confirm the state model and transition rules

**Why**. The primary mode, pane focus, and backend connection already change
independently. A common transition model keeps selection, permission, and
rendering consistent across both interfaces.

- [x] Locate the shared slash command metadata and the TUI and GUI dispatchers.
- [x] Locate the `/models` picker paths and available brand components.
- [x] Locate the shared external session handle, pane bindings, JSONL session
  projection, and current MCP Manager endpoint.
- [x] Model the primary chat as a stable destination within each session.
- [x] Reuse `AgentPaneRef::instance_id` for stable panel identity; define
  assignment and persistence for legacy or fresh panes without a binding.
- [x] Define the key for a harness binding, including its agent, transport,
  and workspace identity. Keep pane IDs and provider session IDs distinct.
- [x] Define the requested primary modes in the interaction contract and
  preserve the selected harness when running local Command turns.
- [ ] Verify the effective backend mode and approval behavior across a
  mode cycle, including legacy pane mode inheritance.
- [x] Define exclusive promotion, focused demotion, scoped addition, and
  scope editing in the shared execution state. The TUI command tests
  exercise the bare toggle, scoped addition, and editing.
  [Execution transitions](session/execution.rs) · [TUI tests](tui/app/tests/commands.rs)
- [ ] Verify the same transitions with an active desktop turn and during
  Command mode in both frontends.
- [x] On demotion of the last active pane Manager, restore the primary role
  when no Managers remain. Record the role and mode change with the demotion.
- [ ] Define the primary restore path during an active turn or unavailable
  backend. Apply the change at a safe turn boundary and expose a pending or
  failed activation while retaining the selected harness.
- [x] Give an explicitly assigned worker one direct dispatch owner and limit
  the session-wide Manager to unassigned workers.
  [`each_worker_has_one_dispatch_owner`](session/execution.rs)
- [x] Define scope behavior after worker removal. A scoped pane with no
  workers retains its peer role and can accept new assignments through edit.
- [ ] Verify scope edits during queued work and pending approvals.
- [x] Define active-turn transitions. Harness selection waits for the active
  turn and queue to finish. A role change that affects a running participant
  asks the user to finish or stop that turn. An unchanged harness keeps its
  connection. A failed open retains the user's selected harness.
- [ ] Define the status of a selected harness whose executable, workspace,
  authentication, or coordination capability becomes unavailable.
- [x] Clear external primary bindings, panel Manager grants, and receipts
  from the execution state when forking. Reopen the projected child before
  starting turns and leave the original bindings in the parent.
  [Fork reset](session/history.rs) · [TUI regression](tui/app/tests/dialogs/message_actions.rs)
- [x] Verify the fork boundary in both frontends. The TUI checked
  persisted bindings and grants. The desktop opened a fresh writable ACP
  context from a mixed Command and ACP history.
- [ ] Verify `/undo` and new-session behavior after switching back to the
  Morpheus harness in both frontends.

**Verify**. Review a transition table for main focus, pane focus, no split,
closed or parked split, hidden and restored panels, active work, and legacy
sessions. Every transition has one authority and an observable result.

## 2. Persist the session and participant state

**Depends on** 1. **Why**. The choices belong to a conversation and must
survive restart and reopening from either interface.

- [x] Extend the [Session model](types.rs) with the selected primary backend
  and the information needed to restore each supported binding.
- [x] Record the primary mode and Manager membership in the session model
  using stable participant IDs and compatible defaults.
- [x] Persist scope assignments by stable worker IDs and round-trip them in
  a session with no messages.
  [`manager_and_primary_harness_choices_round_trip_without_a_conversation_turn`](session/store.rs)
- [ ] Verify scope restoration in both frontends before supplying delegation
  tools or accepting Manager messages.
- [x] Store resumable bindings under backend, transport, and workspace
  identity. Retain the prior binding for switching back when compatible.
- [x] Extend [history replay](session/history.rs) and the
  [store's metadata diff](session/store.rs) for backend, mode, and role state.
- [x] Persist a confirmed change even when the session has no new message.
- [ ] Coordinate ownership changes through the existing session writer and
  lock path. Keep stale async saves from restoring an older selection.
- [ ] Preserve pane identity across label renumbering, parking, and hiding.
- [ ] Restore durable selections before accepting traffic. Apply the
  approved role policy when a panel is restored, removed, or unavailable.
- [x] Wire both interfaces into the same history writer and restore path.
  Reopen a TUI session on the desktop and a desktop session in the TUI.
- [x] Verify that active ACP turns finish in their original desktop tab
  after the new tab selects and prompts another harness.
- [ ] Verify panel state and active approvals during rapid session changes.
- [ ] Persist transcript attribution to the actual agent, including turns
  produced before and after a backend switch.
- [x] Keep MCP credentials, live handles, event channels, and pending
  answers in memory. Persist only harness bindings, modes, scopes, and
  receipt data in the execution projection.
  [Execution projection](session/execution.rs) · [MCP grant](mcp-server/transport.rs)
- [x] Exercise legacy names, bound pane objects, context snapshots, and JSONL
  branch replay. Verify the default Morpheus path on unmodified histories.

**Verify**. Switch primary harness and Manager roles, exit the process,
and reopen the session in the other interface. Selection, pane identity,
mode, and transcript attribution survive. Old JSONL replays. Forks keep
history without inheriting live access or mutable backend sessions.

## 3. Build the shared primary turn adapter

**Depends on** 1–2. **Why**. ACP and native servers already drive external
panels. The primary chat needs their lifecycle and events integrated with
its existing transcript, prompt, and session controls.

- [x] Trace primary submit, queue drain, stop, permission, and session save
  in [TUI](tui/app/agent_loop.rs) and [GUI](gui/routes/session/agent_loop.rs).
- [x] Define shared prompt and connection inputs for primary external turns.
  Both frontends pass text, attached images, mode, and saved config picks to
  the shared adapter. Connections are scoped to the selected workspace.
  [External adapter](session/external.rs)
- [x] Map the shared `SubagentEvent` variants and `TurnOutcome` to reusable
  turn updates. Keep transport decoding in `morpheus-agents` and presentation
  in each frontend. Record input and title through the local session writer.
  [External adapter](session/external.rs)
- [x] Reuse `SessionHandle` for start, prompt, stop, and shutdown. Route
  Morpheus turns through the existing internal runner.
- [x] Translate assistant and reasoning chunks into the shared harness
  event stream. Verify that streamed assistant text reaches the TUI
  primary transcript with the fixture's agent identity.
  [Event translation](session/external.rs) · [ACP fixture](tui/app/tests/commands.rs)
- [ ] Verify reasoning display, transcript persistence, and attribution to
  the actual backend and model, including resumed sessions and the desktop
  composer.
- [ ] Translate tool call IDs, status, output, and errors into transcript
  tool events without duplicating streaming and final output.
- [ ] Verify published plans, usage, models, and native commands through
  both frontends. The adapter translates plans into the existing plan
  renderer, keeps backend metadata per connection, and limits model
  selection to the native or ACP model choices that were advertised.
- [ ] Route supported images and attachments through the existing prompt
  representation. Surface unsupported content before dispatch.
- [ ] Bridge permission and question requests to the originating destination
  and turn. Settle pending requests on cancellation and close.
- [ ] Translate final, failed, refused, interrupted, and cancelled outcomes
  into the correct display and queue state exactly once.
- [ ] Scope asynchronous updates by session, destination, transport
  generation, and turn. Discard updates from replaced or closed handles.
- [ ] Keep queued input attached to its destination and block accidental
  delivery to a different harness when a switch is pending.
- [x] Reuse compatible external bindings on reconnect. If resume is
  unsupported or fails, expose the fresh external context before retry.
  [Context guard](session/external.rs) · [ACP regression](tui/app/tests/commands.rs)
- [x] Keep one visible local transcript across switches. Report when a
  missing provider binding requires the user to resend their prompt.
- [ ] Review an explicit context handoff for a fresh backend. Include only
  content the user approves for the transfer.
- [x] Guard local-only model, compaction, and rewind operations while the
  primary chat uses an external harness.
- [ ] Audit export, worktree, history, and message editing. Route supported
  operations to their owner and explain unavailable operations in context.
- [x] Keep Command on the local Bash path before external dispatch in both
  frontends while retaining the selected harness.
  [TUI dispatch](tui/app/agent_loop.rs) · [GUI dispatch](gui/routes/session/agent_loop.rs)
- [x] Verify Command history and the first external turn after leaving
  Command on the desktop with Kilo ACP and Kilo Native.
- [x] Verify the first external turn after leaving Command in the TUI.
  The ACP fixture received the next Build turn on the same binding.

**Verify**. Drive both primary chat entry points against deterministic ACP
and native fixtures. Cover two turns, attachment handling, permissions,
cancellation, stream ordering, retry, workspace changes, and switch-back.
Check that Command sends no provider request and that Morpheus continues
to use its existing context and model settings.

## 4. Discover backends and negotiate capabilities

**Depends on** 1 and the adapter contract from 3. **Why**. An agent can
offer different chat, resume, permission, and coordination behavior over
ACP and its native server. Selection must reflect the actual transport.

- [x] Share the installed-agent catalog between frontends. Include Morpheus
  and label separate ACP and native options for OpenCode and Kilo.
  [Catalog](session/external.rs)
- [ ] Verify discovery for custom agents and configured native transport
  overrides. Check the effective transport shown in picker rows.
- [x] Distinguish the persistent agent transport, which owns conversation
  context, from the per-participant Manager MCP server, which supplies tools.
  [Primary transport](session/external.rs) · [Manager endpoint](mcp-server/transport.rs)
- [x] Reuse the native server's capability probe and cache its catalog on
  the live connection. Discard the catalog when the connection is replaced.
  [Native session](../crates/morpheus-agents/src/opencode/session.rs)
- [ ] Use ACP initialization and session capabilities for model, content,
  mode, setup, and resume. Use established native APIs on native backends.
- [ ] Reuse [mode mapping](harness/agent_mode.rs). Verify the permission
  behavior for Build, Ask, and Yolo and display unsupported guarantees.
- [x] Track tool discovery for the current Manager MCP grant independently
  of a successful turn. Warn when a primary Manager completes a turn
  without discovering the tools.
  [MCP discovery](mcp-server/tests.rs) · [TUI](tui/app/events.rs) · [GUI](gui/routes/session/agent_loop.rs)
- [ ] Verify the discovery and failure indication on an external panel
  and each installed primary transport.
- [ ] Define how the user can resume a compatible chat binding after a
  coordination open fails, with the original prompt and draft intact.
- [x] Determine native coordination registration and cleanup per adapter.
  Verify whether registration is isolated to the intended participant and
  session before enabling it. Preserve the user's native configuration.
- [x] Preserve the selected ACP or native transport when enabling Manager.
  The primary picker exposes separate entries, and the supported native
  servers register the Manager endpoint without switching transports.
- [ ] Verify recovery when the selected transport rejects MCP registration.
- [ ] Add a compatibility matrix entry per verified agent and transport,
  including lifecycle, modes, permission enforcement, and coordination.

**Verify**. An installed ACP agent, a configured custom agent, native
OpenCode, and Morpheus resolve without duplicate ambiguous entries. Missing
or unsupported capabilities produce a targeted diagnostic. The selected
native transport never changes silently when enabling Manager.

## 5. Share coordination and support multiple Managers

**Depends on** 1–2 and capability contracts from 4. **Why**. Both interfaces
must grant and revoke the same delegation rights. Concurrent Managers need
independent receipts and a deterministic worker queue.

- [x] Generalize `ManagerEndpoint` ownership from one TUI pane to a
  session-scoped participant, including the primary chat.
- [x] Use the appropriate `CoworkerRegistry` for each session or GUI tab.
  Resolve participant and worker identities within that registry.
- [ ] Verify built-in and external grants against the same live scope when
  a participant leaves the active set during a queued or running turn.
- [x] Verify delegation and per-participant report delivery for promoted
  Morpheus panes in both interfaces. The native harness checks the live
  pane grant before exposing and invoking coordination tools. Both panes
  synthesized two worker reports against a local model fixture.
- [x] Transfer authority to the primary chat on the last Manager's demotion.
  Keep existing grants when any Manager remains and prevent stale requests
  from the demoted participant.
- [x] Scope `agents_list`, `agents_call`, and `agents_status` to authorized
  callers. Check the worker's current assignment before enqueueing and
  again before dispatch. Preserve direct user prompts and reject self-targets.
- [x] Rotate MCP credentials on reconnect and revoke the primary grant
  when leaving Manager mode.
  [Reconnect and revocation tests](mcp-server/tests.rs)
- [ ] Verify that every backend switch, panel removal, or session close
  revokes the correct grant, including an in-flight request.
- [x] Keep MCP `agents_call` asynchronous and scope every receipt to its
  session, Manager, worker, and request. Verify concurrent status reads.
  [MCP regression tests](mcp-server/tests.rs)
- [x] Serialize work for each worker using the existing FIFO queue. Validate
  the resolved worker and current authority again before dispatch.
- [x] Define demotion behavior for queued and running work. Revocation
  withdraws undispatched external requests. Running work keeps its original
  receipt and attribution. Verify concurrent scope edits separately.
- [ ] Persist task and report records using the session history and the
  [existing workflow store](coordinator/workflow.rs) where it owns the task.
  Use stable receipt references and one authoritative task status.
- [x] Persist external Manager receipts and reports in the session log.
  Restore terminal results for their owner and identify interrupted receipts.
- [x] Accept the same external retry key for the same durable request
  without re-enqueueing it. Reject a conflicting request with that key.
  [Durable receipts](mcp-server/mod.rs) · [Retry regression](mcp-server/tests.rs)
- [x] Define receipt lookup for late reports. A Manager reads saved results
  by receipt. Morpheus also uses its existing background report delivery.
- [ ] Verify late results, attribution, and deduplication after an external
  Manager becomes idle and resumes later.
- [ ] Verify worktree binding and permission routing. Label native tool
  permissions according to the backend's verified controls.

**Verify**. Two Managers work in parallel in their scopes. A direct request
to another Manager's worker is denied. Concurrent scope edits cannot grant
two owners or cause duplicate work. Reports remain attributable and a peer
can see only results shared with it. Verify promotion, revocation, restart,
and stale-client refusal through MCP and the Morpheus delegation path.

## 6. Connect Managers through scoped tasks

**Depends on** 5. **Why**. A Manager can ask another Manager for work within
its scope without rerouting the conversation or acquiring that Manager's
worker permissions. The user can see who owns the result and how it was
produced.

- [x] Review centralized delegation and ownership transfer in the
  [OpenAI Agents SDK](https://developers.openai.com/api/docs/guides/agents/orchestration)
  and parallel research with synthesis in
  [Anthropic Research](https://www.anthropic.com/research/multi-agent-research-system).
- [x] Review the shared task list and direct mailbox in
  [Claude Code Agent Teams](https://code.claude.com/docs/en/agent-teams#architecture),
  the distinction between queued messages and turn-starting follow-ups in
  [OpenAI multi-agent](https://developers.openai.com/api/docs/guides/responses-multi-agent#how-multi-agent-works),
  and task correlation in the
  [A2A specification](https://a2a-protocol.org/latest/specification/).
- [x] Define membership for peer work. A root task names its members, and
  follow-up tasks can target members who retain Manager grants. Direct
  worker dispatch remains under the worker's assigned Manager.
  [Workflow authorization](harness/agent_coworkers.rs)
- [x] Define the shared request and reply contract in Scoped orchestration.
  The task receipt identifies its owner, recipient, workflow membership,
  parent task when applicable, and final reply. The root sender owns synthesis.
- [x] Define the context shared in a peer request. It carries the task
  description and explicit references the sender includes. The report
  owner keeps receipt access. Task updates are visible to the two parties.
  [Peer request route](harness/agent_coworkers.rs)
- [ ] Verify that artifact references resolve under the recipient's existing
  workspace permissions across separate worktrees.
- [x] Deliver Manager-to-Manager task requests through the coworker queue
  and return the result through the request receipt.
  [Peer task and scope test](mcp-server/tests.rs)
- [x] Verify typed clarification, blocked-status, and artifact-ready messages
  through external desktop Managers and read them after a restart.
- [ ] Verify all three types through the Morpheus host and restart during
  an active peer task.
- [x] Expose peer coordination through the same host contract for Morpheus
  and external MCP clients. Resolve recipients before enqueueing and before
  delivery when the Manager set or scope changes.
- [x] Acknowledge accepted requests without blocking the sender's model turn.
  Distinguish recording a message from scheduling follow-up work. Coalesce
  task updates and avoid a new turn for every status change.
- [x] Reject a request that re-enters its parent Manager task chain.
  [Peer cycle test](mcp-server/tests.rs)
- [ ] Verify parallel peer cycle checks, retries with a durable key, and
  the behavior of follow-up requests during scope changes and after restart.
- [x] Persist task membership, typed updates, and reports for external
  and Morpheus-originated peer tasks in session history.
  [Persisted peer task test](mcp-server/tests.rs)
- [x] Reopen a completed peer task and read its three typed updates in
  both frontends. Verify an interrupted receipt after desktop restart.
- [ ] Verify cancellation and demotion of an active peer recipient in
  both frontends while another authorized Manager remains active.
- [ ] Show message attribution and task dependencies in the existing
  activity and task views. Keep duplicate display labels distinguishable.
- [ ] Compare a single Manager and scoped Managers on the same multi-team
  task. Record elapsed time, model turns, repeated work, and coverage of the
  requested results before enabling automatic peer follow-ups by default.

**Verify**. The primary Manager requests documentation from a panel
Manager, receives a clarification and an artifact, and cites the result
in its synthesis while both Managers keep their own turns and scopes. Two
scoped panel Managers can exchange updates when a workflow authorizes both.
Cover an unrelated scope, duplicate delivery, scope change mid-request,
and a dependency cycle. An ordinary update can arrive without starting an
extra model turn.

### Follow-up proposal for coworker communication

A lead-and-workers model is an established option for independent tasks.
When workers need each other's output or must resolve a blocker, shared
tasks and direct task messages can remove a Manager relay. Claude Code
Agent Teams is an experimental example of combining those mechanisms and
documents the added coordination and token cost. Track these experiments
in Phase 2, using the Manager flow as the baseline.
[Anthropic Research](https://www.anthropic.com/research/multi-agent-research-system) ·
[Claude Code Agent Teams](https://code.claude.com/docs/en/agent-teams#when-to-use-agent-teams)

- [ ] Propose `blocked`, clarification, and artifact-ready messages between
  coworkers explicitly linked by a task dependency. Keep task assignment
  and final synthesis with their recorded owners.
- [ ] Evaluate manager-mediated delivery versus dependency-scoped delivery
  on the same tasks. Compare relay turns, token use, elapsed time,
  duplication, and isolation across scopes. Bring the result to Phase 2
  review before extending worker permissions.

## 7. Reuse the searchable picker and scope the commands

**Depends on** 1 and the catalog and role contracts from 4–5. **Why**. The
focused panel already identifies the intended agent. A picker makes the
multi-Manager and backend choices discoverable without memorizing labels.

- [x] Extend [shared command metadata](commands.rs) to express primary-only
  and pane-only availability, or derive both from a shared focus predicate.
- [ ] Use that predicate for menu display, autocomplete, and execution.
- [x] Route reserved Morpheus commands before backend commands, including
  typing an unavailable reserved command or a backend name collision.
- [x] Implement bare `/manager` against the focused external panel's stable identity.
- [x] Wire `/manager add` and `/manager edit` to the scope picker for a
  focused external panel in both frontends. Apply scope changes through the
  shared role state without demoting the other Managers.
  [TUI](tui/app/commands.rs) · [GUI](gui/app/commands.rs) · [Scope state](session/execution.rs)
- [x] Exercise scoped promotion and editing while retaining the primary
  Manager. The TUI used multiple Morpheus panes; the desktop assigned and
  replaced a Morpheus worker through its picker.
- [x] Verify duplicate worker labels through desktop search and mouse
  selection. Selecting `review-worker#2` saved the second pane's durable ID.
- [ ] Repeat duplicate-label selection with several active pane Managers.
- [x] Preselect current assignments on edit. Show which workers would change
  owners and apply the new assignments in one confirmed transition.
- [x] Give a focused external worker helpful usage for `/manager edit`
  and an active external Manager helpful usage for `/manager add`.
- [x] Implement bare `/harness` as a searchable single-select picker for
  the primary chat in both frontends.
  [TUI picker](tui/app/dialogs/agent_config.rs) · [GUI picker](gui/ui/command_dialog.rs)
- [x] Give invalid `/harness` arguments a short usage response in both
  frontends.
  [TUI command](tui/app/commands.rs) · [GUI command](gui/app/commands.rs)
- [x] Reuse TUI [`list_dialog`](tui/component/list_dialog.rs) navigation,
  filtering, row rendering, and input handling from `/models`.
- [x] Reuse the desktop option rows and selection handling already used by
  the external `/models` picker. Enable search for harness choices and
  scope changes.
  [Desktop choice dialog](gui/ui/command_dialog.rs)
- [x] Include the brand name, panel label, and effective workspace in
  Manager picker rows. Search visible labels and registered names case-insensitively.
- [x] Keep checkmarks keyed to pane identity across filtering and reordering.
- [x] Preselect the current harness and show the transport on the
  installed or configured backend rows.
  [TUI picker](tui/app/dialogs/agent_config.rs) · [GUI picker](gui/ui/command_dialog.rs)
- [x] Verify recovery in both frontends when a selected ACP harness fails
  initialization. Switching back continues in the same local session.
- [ ] Support keyboard and mouse confirmation and cancellation. Prevent a
  stale or removed row from committing a choice.
- [ ] Return focus to the invoking prompt and preserve the draft after cancel,
  empty results, invalid selection, or recoverable failure.
- [x] Retire the preview's `/agents manager <pane>` syntax. Explicit legacy
  input shows a migration message directing the user to focus the pane.
  [TUI command](tui/app/commands.rs) · [GUI command](gui/app/commands.rs)

**Verify**. `Alt+0` exposes `/harness`, a focused pane exposes `/manager`,
and the reverse combinations are unavailable from both menus and typing.
`/manager` needs one command and no label. Searching `OpenCode` and `#2`
finds the correct duplicate, and cancelling either picker leaves the
committed choice intact. Adding a scoped Manager keeps the primary Manager
active, and editing that scope preserves other Managers' assignments.
Demoting the sole pane Manager restores primary Manager mode. Demoting one
of several Managers keeps the remaining Managers and their assignments.

## 8. Integrate status and execution in both frontends

**Depends on** 2–7. **Why**. The selected agent must occupy the main chat and
the current delegation role must remain legible after the picker closes.

- [x] TUI: route the primary prompt through the selected adapter and verify
  an ACP fixture turn lands in the primary transcript.
  [TUI dispatch](tui/app/agent_loop.rs) · [ACP fixture](tui/app/tests/commands.rs)
- [ ] TUI: verify `Alt+0` and the existing pane shortcuts before and after
  changing the harness with an active split.
- [x] TUI: use the existing brand-name styling and active theme contrast in
  the primary header. Reuse the name treatment used by pane headers.
  [TUI header](tui/app/render.rs)
- [x] TUI: render resilient primary and pane Manager labels in the existing
  mode and header treatments. The terminal fixture printed the Manager mode
  and agent name together during delegation.
- [x] GUI: wire the main composer to the shared external adapter.
  [GUI dispatch](gui/routes/session/agent_loop.rs)
- [ ] GUI: verify external turns with tab, split, expansion, cancellation,
  and permission interactions.
- [x] GUI: put the existing [`agent_logo`](gui/component/agent_logo.rs) in
  the primary header, with its display name and existing fallback treatment.
- [x] GUI: show Manager status on the primary chat, split pane headers, and
  right panel detail headers. Use the selected harness logo in the main pane.
- [x] Show the effective runner in Command mode while retaining the chosen
  external harness for subsequent chat turns.
- [ ] Distinguish requested Manager membership from an unavailable backend
  or failed coordination bridge in both interfaces.
- [ ] Show the focused Manager's assigned scope in the scope picker and
  expose the current scope in each frontend's existing status detail.
- [ ] Verify focus, rendering, and approvals during tab changes, narrow
  layouts, zoom, dark and light themes, and fast pane switches.

**Verify**. Select an external harness from `Alt+0` without opening a split.
Its next turn appears in the main chat. The TUI header uses its brand palette
and the GUI shows its logo. Opening and closing panes preserves that
conversation. Manager status stays visible and moves with effective authority.

## 9. Close the release and documentation checks

**Depends on** 2–8. **Why**. Fixtures establish deterministic coverage.
Real runs verify that installed harnesses actually discover and use the tools.

- [x] Extend and run scoped session replay, Manager MCP, and TUI primary
  ACP tests and run the desktop unit suite. See Verification evidence.
- [ ] Add deterministic native primary lifecycle and GUI command routing
  coverage. Run Cargo checks sequentially using the repository's config.
- [x] Run Morpheus as primary and as a promoted coordinating pane in each
  frontend using a model fixture and two ACP workers.
- [ ] Verify each internal mode and additional existing pane commands in the
  full manual regression pass.
- [x] Run Kilo 7.8.32 ACP in the desktop primary chat and record the first
  attributed Build turn after Command.
- [x] Run OpenCode 1.19.5 ACP as a pane Manager and verify two delegated
  worker receipts against a local model fixture.
- [x] Verify an OpenCode 1.19.5 ACP model turn against a local model fixture
  in addition to Kilo's live model turn. Track live-provider coverage separately.
- [ ] Complete OpenCode ACP runs with a live model route in both interfaces.
- [x] Run native OpenCode and native Kilo in the desktop primary chat.
- [x] Verify native Kilo Manager delegation with a local model fixture.
- [x] Verify live native Kilo Manager dispatch and both stored receipts.
- [ ] Verify native Kilo's live-model synthesis of both reports. The two
  workers finished, and the model was still working at the test deadline.
- [ ] For each available agent, demonstrate primary Build, Yolo, and Manager
  through its verified transports. Record a gap if a mode or coordination
  path is unavailable. Verify explicitly selected transport changes where
  the user needs a different transport for Manager.
- [x] Run the two-worker scenario with a live native Manager occupying
  the desktop primary chat and two live Kilo ACP workers. The synthesis
  cites both actual reports.
- [ ] Repeat the live two-worker scenario with a pane Manager and with a
  Morpheus Manager. Verify both frontends.
- [ ] Run approval, refusal, cancellation, and restart during work. Check
  report attribution and ensure stale responses cannot affect another chat.
- [ ] Inspect TUI and GUI usage with keyboard and mouse using duplicate pane
  names, mixed transports, multiple tabs, and legacy sessions.
- [ ] Demonstrate the entire Manager flow in both interfaces. Run bare
  promotion and demotion, add a scoped Manager alongside the primary,
  edit its scope, exchange a peer result, and reopen the session.
- [ ] Verify last-Manager fallback with Morpheus and an external primary
  harness. Verify demotion with other active managers and a primary
  activation deferred by a running turn.
- [x] Update [TUI usage](../docs/usage/tui.md) and
  [GUI usage](../docs/usage/gui.md) with focus, both pickers, Manager scope
  and status, peer coordination, session restore, backend context, and
  Command routing.
- [x] Record primary harness selection and Manager scope changes in the
  [Unreleased changelog](../CHANGELOG.md#unreleased).
- [x] Document verified harness and transport combinations, mode and
  permission behavior, and provider context recovery in the usage guides.
  [Harness compatibility](../docs/usage/tui.md#harness-compatibility)
- [x] Replace the preview usage with the focus-based commands.
- [x] Record checked evidence and sync the Phase 1 summary in the root TODO.

**Verify**. A user can follow the usage guide to select an ACP or native
primary harness, delegate from a focused pane without typing an ID, manage
multiple Managers through search, and restore the session in the other
interface. Record separately any harness verification blocked by an
unavailable installation or credential.

### Acceptance scenarios with installed harnesses

Build the two entry points with
`cargo build -p morpheus --features gui --bin morpheus --bin morpheus-gui`.
Launch each binary from a disposable workspace with two short Markdown
files. Use an installed harness with a working model route. Record the
harness version, selected transport, and session ID with each result.

1. In the primary chat, open `/harness` with **Alt+0** and select an ACP
   entry. Request a one-line summary of a Markdown file. Check the header
   branding, transcript attribution, and any advertised model or usage
   data. Switch to Command and run `pwd`. Leave Command and request a
   follow-up through the selected harness. Repeat with native OpenCode
   and Kilo when available.
2. Create two worker panes. Set the primary chat to Manager and ask it to
   delegate one independent Markdown review to each worker, wait for
   both receipts, and synthesize the two findings. Check that the timeline
   attributes each tool call and that the synthesis cites both actual
   reports. Repeat with an external Manager pane and a Morpheus Manager
   pane. Compare the ACP and native routes on the same task.
3. With the primary Manager active, focus a pane and run `/manager add`.
   Search duplicate pane labels, pick workers using keyboard and mouse,
   and confirm the scope. Use `/manager edit` to transfer a worker. Verify
   that the previous owner cannot dispatch to it, that a peer request
   can obtain a result from the new owner, and that an unrelated Manager
   cannot read the task's updates. Demote one pane and then the last pane,
   checking which Managers retain authority after each step.
4. While a worker is running, exercise an approval, a refusal, and user
   cancellation on separate turns. Save the task's receipt ID. Exit before
   a subsequent worker reports. Open the session in the other frontend
   using the desktop History list or `morpheus --session <session-id>`.
   Poll the saved receipt and check for an interrupted or terminal result.
   Verify that a revoked Manager cannot read it and no worker repeats the
   task on reopen. Fork and confirm that the fork opens a separate provider
   context before any writable prompt.
5. Repeat the focus and picker cases with a narrow layout and light and
   dark themes. Check that cancelling preserves the draft and selection,
   that changing tabs during a turn keeps the response in the original
   tab, and that Agent and Manager indicators remain legible.

## Code and protocol references

- [TUI Manager commands](tui/app/commands.rs) and
  [pane dispatch](tui/app/agents_dispatch.rs).
- [GUI pane lifecycle](gui/routes/session/agents_split.rs) and
  [GUI coworker integration](gui/routes/session/coworkers.rs).
- [ACP and native session handle](../crates/morpheus-agents/src/acp.rs),
  [shared external events](../crates/morpheus-agents/src/events.rs), and
  [OpenCode and Kilo native transport](../crates/morpheus-agents/src/opencode/mod.rs).
- [Manager MCP endpoint](mcp-server/mod.rs) and
  [coworker registry and queue](harness/agent_coworkers.rs).
- [ACP v1 session setup](https://agentclientprotocol.com/protocol/v1/session-setup),
  [prompt turn and cancellation](https://agentclientprotocol.com/protocol/v1/prompt-turn),
  [configuration options](https://agentclientprotocol.com/protocol/v1/session-config-options),
  and [client security](https://agentclientprotocol.com/protocol/v1/security).
- [MCP lifecycle and capability negotiation](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle)
  and [OpenCode MCP configuration](https://opencode.ai/docs/mcp-servers/).
