# 3. App server and stations

- Status — accepted direction with local STDIO and authenticated WSS profiles
- Date — 2026-12-25

## Transports

Use JSON-RPC 2.0 with the `jsonrpc: "2.0"` field, named parameters, and
request IDs correlated per connection. Use STDIO with one UTF-8 JSON
object per line for the local process. Use WSS with one JSON object per
text message as the first remote transport. Both use the same dispatcher
and methods. The existing daemon IPC is the internal reference for errors
and the handshake. Its local sockets carry length-prefixed messages and
serve synchronous calls sequentially.
[JSON-RPC 2.0](https://www.jsonrpc.org/specification) ·
[Morpheus daemon IPC](../../src/daemon/ipc.rs)

| Criterion | HTTPS + SSE | WSS |
| --- | --- | --- |
| First remote chat | POST carries input and GET supplies events. POST responses have their own HTTP status codes. The flow resembles the existing native OpenCode/Kilo adapter. | An authenticated upgrade establishes the connection. Requests, responses, and events share it. Deployment requires a WebSocket implementation and a proxy that supports upgrade. |
| Frequent input and server-initiated interaction | Each client reply is another POST. Permissions, cancellation, and multiple conversations require correlating HTTP requests with the stream, session, and recipient. | Approvals, cancellation, and asynchronous replies use the same channel. The application correlates IDs and orders events per session. |
| Reconnection and operation | EventSource provides reconnection and `Last-Event-ID`. The server supplies replay or a snapshot. Native Rust clients implement their own reconnect policy. Proxies need to stream without buffering. | The client reconnects and renews subscriptions. It distinguishes a clean close from connection loss and handles idle and interrupted sockets. |
| Scale | POST handling can be distributed separately from the stream when requests can reach the session owner. Streams still hold connections open. | Each connection holds server state and can multiplex multiple sessions on one station. Cost depends on queues, fan-out, and active work. |

[WebSocket RFC 6455](https://www.rfc-editor.org/rfc/rfc6455) ·
[WHATWG Server-Sent Events](https://html.spec.whatwg.org/multipage/server-sent-events.html) ·
[JSON-RPC over HTTP with SSE](https://modelcontextprotocol.org/specification/2025-11-25/basic/transports)

HTTPS + SSE has a short implementation path for a prompt followed by a
stream. WSS requires fewer application-level conventions when both sides
send independent messages. That property fits Morpheus's native clients
and future collaboration. Capacity depends on simultaneous turns,
connections, and event delivery. Start with execution and fan-out in
one process per station, with bounded client queues. Measure active
connections, concurrent turns, event delivery latency, and reconnections
through the deployment proxy. If the target environment blocks upgrades,
the same contract can gain an HTTP + SSE adapter. Implement one remote
transport at a time.

Codex is a reference for the harness boundary, initialization, and
conversation/turn distinction. It offers newline-delimited JSON over
STDIO and documents TCP WebSocket support as experimental. Morpheus
retains the JSON-RPC version field on the wire and defines its own
deployment policy.
[Codex App Server](https://learn.chatgpt.com/docs/app-server)

## Station identity and history

A station is the environment where session effects occur. The client
reserves `local` for the STDIO child. Remote endpoints have a stable
configuration ID, editable label, WSS URL, expected installation and
workspace identity, and an optional CA certificate path for private trust.
The bearer token is stored in the OS keyring under the station credential
reference, never in `setup.json`. The remote handshake reports a
persistent installation identity, and the client verifies it when
reopening a saved binding, including after a URL change. A station can
host several sessions, and a client can connect to multiple stations.
Start the local child on demand.

Client history keeps the station configuration ID, expected server
identity, station workspace identifier, and logical session ID. A cached
title and timestamp let the client render an offline row. A working
directory can serve as a display label. The server resolves the logical
branch through its catalog and `SessionStore`. One JSONL file can hold
several branches. The reference names a session inside a workspace
and the station resolves its storage internally. Existing history
remains local. Available catalogs refresh known rows. Disconnection
retains the references. Removal requires an authoritative response or
user action. [SessionStore](../../src/session/store.rs)

### OpenCode and Kilo

Run `native_history::list` and `open` on the station with the workspace
and the agent. The current adapter lists with `GET /session`, resolves
the provider session by ID, and fetches messages through
`/session/{id}/message`. It filters by workspace and reuses an existing
Morpheus projection. Key the external reference by station, workspace,
backend, and provider session ID. Link a projected Morpheus session
by its logical ID and deduplicate against the provider reference. The
provider server stays internal to the station and uses the host
operator's environment and credentials.
[Native history](../../src/session/native_history.rs) ·
[Native adapters](../../crates/morpheus-agents/README.md) ·
[OpenCode API](https://opencode.ai/docs/build/api)

ACP can list when the installed backend advertises
`agentCapabilities.sessionCapabilities.list`. OpenCode documents
pagination and filtering by `cwd`. Opening requires `session/load` and
replay notifications. Morpheus already has ACP replay by ID. The current
Kilo implementation advertises list and load and implements both through
its SDK. Check capabilities at initialization for the installed build.
The native path retrieves metadata and messages directly and supports
catalog diagnostics. The Kilo CLI's JSON listing also returns metadata
and would require a separate way to open the transcript. If ACP listing
is unavailable, use supported known-ID replay and surface the catalog
limitation. A provider failure affects its own catalog on that station.
[ACP Session List](https://agentclientprotocol.com/protocol/v1/session-list) ·
[ACP Session Setup](https://agentclientprotocol.com/protocol/v1/session-setup) ·
[OpenCode ACP](https://opencode.ai/docs/cli/acp) ·
[Kilo ACP implementation](https://github.com/Kilo-Org/kilocode/blob/main/packages/opencode/src/acp/service.ts#L88) ·
[Kilo CLI reference](https://github.com/Kilo-Org/kilocode/blob/main/packages/kilo-docs/pages/code-with-ai/platforms/cli-reference.md)

## Implemented baseline

`morpheus server --stdio` exposes Morpheus history in the process's
startup working directory through the existing store. The protocol uses
one JSON message per line, LF framing, a flush per response, and a
64 KiB request limit including the delimiter. The server exits on EOF.
An oversized line ends the connection with an I/O error. The initial
profile rejects batches and ignores client notifications.

| Method | Parameters | Result |
| --- | --- | --- |
| `initialize` | `{"protocol_version":1}` | Protocol and binary versions |
| `session/list` | Omitted or `{}` | Store-ordered `SessionSummary` entries for the startup working directory |
| `session/get` | `{"session_id":"…"}` | Persisted `Session` with the display transcript |
| `session/latest` | Omitted or `{}` | Most recently active resumable Morpheus session summary, or `null` |
| `session/latest_id` | Omitted or `{}` | ID of the most recently active resumable Morpheus session, or `null` |
| `session/list_page` | Optional `before` cursor | Descending catalog rows, next cursor, and unreadable file count |
| `session/poll_catalog` | Optional `known_revision` | Current catalog revision and first page, or `null` if unchanged |
| `session/read_page` | `session_id` and optional `cursor` | Transcript messages and next cursor |

The local editing methods are additive.

| Method | Parameters | Result |
| --- | --- | --- |
| `session/delete_catalog` | Up to 64 selected `session_ids` | Deleted, kept, and indeterminate counts and linked IDs eligible for another pass |
| `session/edit_create` | Omitted or `{}` | Fresh session ID and timestamp, claimed on the connection |
| `session/edit_open` | `session_id` | A connection-owned claim on the current history revision |
| `session/edit_read_page` | `session_id` and optional `cursor` | Transcript page for the claimed revision |
| `session/edit_rename` | `session_id` and `title` | Acknowledgment after the title write is committed |
| `session/edit_close` | `session_id` | Releases the editable claim |

A dedicated client connection owns editor claims. Drafts remain in memory
until a supported operation writes a durable history. A fresh connection
requires an explicit open. Modification of the underlying history after
an open can require a close and reopen, including an edit to a sibling
branch in the same physical file. Closing or losing the process releases
the claims. A lost rename reply leaves the outcome unknown until the
client refreshes the history.

A durable mutation (`session/delete_catalog` or `session/edit_rename`) may
carry an optional `operation_id` of 1 to 128 non-space printable ASCII
bytes; a null value is treated as absent. The server stores the method,
parameters without the operation ID, and result of the last 64 accepted
durable mutations of a connection and returns the first result when the
same ID, method, and parameters repeat. An ID reused for a different
method or different parameters is invalid params. Reads and
connection-scoped edit methods (`session/edit_create`, `session/edit_open`,
and `session/edit_close`) reject the field because their effects belong
to the connection state and cannot be replayed safely from a stale cache.
Without an ID, each call runs again.

Session identifiers are non-empty, contain no `/`, `\`, or control
characters, and are at most 241 UTF-8 bytes. Whole-object, paged, edit,
and deletion methods share this rule; native projections remain excluded
from Morpheus history methods.

The WSS listener is a single-workspace, authenticated transport. It
requires a bearer token during upgrade and TLS unless bound to loopback
for a TLS-terminating reverse proxy. It rejects browser-origin upgrades
and accepts only `/rpc`. It bounds connections, handshake and write
timeouts, text frames, and reassembled messages.
Initialization returns persisted installation and workspace IDs and
advertises `history.read`, `history.write`, and `session.execute`. The
dispatcher enforces those capabilities on every remote request: methods
for history reads, history mutations, and turns are reachable only
through the advertised set, while native provider history methods remain
STDIO-only until a remote native capability is added. Unknown methods
still return `-32601`. [WebSocket security guidance](https://cheatsheetseries.owasp.org/cheatsheets/WebSocket_Security_Cheat_Sheet.html)

On Ctrl-C, the WSS listener stops accepting work and signals active turns
to cancel. Peer shutdown, in-flight filesystem requests, and final turn
saves share a 10-second drain window. The listener logs unfinished work
at the deadline. The CLI then exits, so a save that outlasts this window
may be incomplete.

Application errors are `-32001` for an uninitialized connection,
`-32002` for duplicate initialization, `-32003` for an unsupported
version, and `-32004` for an unavailable session. The last case reflects
the current optional store lookup, including missing, removed, or
unreadable sessions in the original whole-object profile. The paged
profile reports unreadable history as `-32005`, an unavailable catalog
as `-32006`, a changed transcript as `-32007`, and an individually
oversized item as `-32008`. Editable profiles add `-32010` for a session
in use, `-32011` for an edit that was not opened, `-32012` for an edit
that could not be committed, and `-32013` for the per-connection open
session limit. `-32014` reports a known method outside the connection's
advertised capabilities. Each page contains at most 64 items, with a
4 MiB serialized item budget. Paged catalog titles have a 4 KiB UTF-8
display limit. Transcript cursors identify the session and observed history
file revision. The server retains one catalog scan per connection until its
last page. Continuing with the expected exclusive ID uses that scan. A new
first page, or an unrelated cursor, starts a fresh scan.
The conditional catalog endpoint also returns a revision for continuation.
`session/list_page` rejects a stale continuation that supplies a revision
with `-32009`. The server uses file revisions to reuse unchanged summaries
and only transmits changed catalogs during conditional polling. A file with
an oversized catalog row contributes to the incomplete-file count while
rows that fit remain available.

`session/read_page` verifies the logical ID against the current catalog on
both STDIO and WSS before resolving the transcript, so an absent ID in an
incomplete catalog returns `-32005` instead of guessing from another
readable file. Healthy catalog rows remain readable while unrelated files
are incomplete. `session/latest` applies the display title cap and the
4 MiB item budget to its summary and returns `-32008` when another field
exceeds the budget; `session/latest_id` continues to return the ID alone.

The shared local client holds the connection for the complete conditional
catalog traversal. The TUI
uses `session/latest_id` to resolve `--continue` before opening the session.
The TUI saved-session panel reads the paged catalog after prior queued
local writes, and retries a failed refresh when the user reopens the panel
or invokes the history command again. The GUI runs the same STDIO entry
point in its own child executable. Its visible local sidebar keeps the
existing poll cadence, using revision checks, a five-second retry delay
after failures, and an explicit retry action.

```sh
morpheus server --stdio <<'JSONL'
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocol_version":1}}
{"jsonrpc":"2.0","id":2,"method":"session/list"}
JSONL
```

## Migration decisions

- The shared local client serves both catalogs over STDIO. When an
  editable flow migrates, move lock and write ownership with it.
- The app server owns transport adaptation, active session lifecycle,
  and shared policies. It delegates to the existing assembly, harness,
  daemons, and history code. Expose the main turn lifecycle first.
  Keep device-local speech input and output with the device as
  appropriate and send audio data through the API when required.
- The initial WSS deployment supports one operator. Authenticate the
  upgrade, authorize access to configured workspaces, and use an
  installation identity. Use session snapshots and event sequences for
  recovery, with operation IDs for safe durable mutation retries.
- The server owns TUI/GUI history, editing, and primary turns. CLI
  workflows, MCP coordination, and WhatsApp remain direct callers of the
  shared domain modules until explicitly migrated as station operations;
  speech stays device-local. Exposing those operations later reuses the
  same domain entry points rather than introducing a second model.
- Keep station configuration in a top-level `stations` section. The Settings
  route owns the global default station and the advanced server/station
  profile editor on both clients. `/stations` chooses the destination of the
  current session or draft only and never changes the global default. The
  router stays limited to model fallback chains. Both pickers reuse the
  model-list components. A persisted session keeps its original binding;
  choosing a different station then opens a new draft.
- Show pending recovery with the shared spinner. Present persistent
  errors in the chat, include an HTTP upgrade status or RPC code when
  available, and clear the error when chat recovery succeeds.
- The first remote release supports local-only, remote-only, and mixed
  use with recovery after a drop. Collaboration subsequently adds
  operator identities, per-workspace authorization, permission routing,
  and controlled concurrent input with one active turn per session.
