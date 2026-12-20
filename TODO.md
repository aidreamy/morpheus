# Native integration with OpenCode and Kilo

## Phase 1 — Sessions and diagnostics

- [x] List server sessions in the correct workspace and load history by provider ID.
- [x] Open native sessions with their own identity and keep Morpheus sessions in their own history.
- [x] Show the selected history in the left panel of the TUI and GUI, with the agent name or logo.
- [x] Switch the history with Tab only when the sessions panel has focus.
- [x] Show list states and MCP, LSP, and formatter diagnostics. Confirm the selection with the TUI and GUI test builds and with the local server listing.
- [x] Review the phase with a subagent and fix the findings.

## Phase 2 — Interactive questions

- [x] Receive native questions during the turn and use the existing Morpheus dialog.
- [x] Send answers and rejections to the correct request, including when the turn is interrupted.
- [x] Validate the flow and review the phase with a subagent.

## Phase 3 — Per-message diff

- [x] Map a local message to the matching server message.
- [x] Fetch the native diff and show it in the message actions.
- [ ] Validate the flow and review the phase with a subagent.

## Phase 4 — Model variants and snapshots

- [x] Show the variants the model advertises and send the picked variant on the next turn.
- [x] Expose snapshot restore as an explicit server action, with confirmation for file changes.
- [ ] Validate the flows and review the phase with a subagent.
