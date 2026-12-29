# Command line

```text
morpheus                             start the TUI
morpheus -c | --continue             start in the most recently active session here
morpheus -s <id> | --session <id>    start in one specific session here
morpheus update [version] [-y]       install the latest (or a pinned) release
morpheus paths                       print the storage directories
morpheus whatsapp                    answer WhatsApp messages with the agent
morpheus workflow <action> ...       run a durable local workflow and verify Git patches
morpheus server --stdio              serve local session history over JSON-RPC
morpheus -h | --help [command]       show help, or one command's page
morpheus -v | --version              print the version
morpheus --check-keyring             report API-key storage status
```

`morpheus help <command>` prints the same page as `morpheus <command> --help`,
in the theme of the current configuration.

## Starting a session

| Flag | Meaning |
| --- | --- |
| `-c`, `--continue` | Resume the most recently active session of the current directory. |
| `-s <id>`, `--session <id>` | Resume that specific session. `--session=<id>` is accepted too. |

The two are mutually exclusive. Sessions are stored per directory, so `-c` and
`-s` only see sessions started in the directory you run the command from. The
session store itself lives in the `sessions` entry printed by
`morpheus paths`.

Running `morpheus` without flags starts a new session.

## Commands

### `morpheus update [version] [--yes]`

Installs a release through the official installer for the current OS and
variant, replacing the binaries next to the running `morpheus`. With no version
it targets the latest GitHub release; `version` accepts `v0.2.3` or `0.2.3`.

`--yes` / `-y` skips the confirmation prompt and is required when there is no
terminal, as in scripts and containers. Start Morpheus again after the update
finishes. `MORPHEUS_BIN_DIR` installs into a different directory.

```sh
morpheus update
morpheus update v0.2.3
morpheus update --yes
```

### `morpheus paths`

Prints the directories Morpheus reads and writes, one per line, so other tools
can consume them: `data`, `config`, `logs`, `sessions` and `binary`. See
[Installation](install.md#where-the-files-live).

### `morpheus whatsapp`

Links this machine to a personal WhatsApp account as a companion device and
answers the allowed chats with the agent. No TUI is opened: the pairing QR code
is printed, then the terminal only reports connection events while messages are
handled in the background. See [WhatsApp](whatsapp.md).

### `morpheus workflow <action> ...`

Runs a durable local workflow over a state file and a JSON task plan. The state
file is read and written atomically by every action, so separate invocations
share the same progress.

```text
morpheus workflow init <state.json> <plan.json>
morpheus workflow status <state.json>
morpheus workflow claim <state.json> <task>
morpheus workflow complete|fail <state.json> <task> <attempt> <report-file>
morpheus workflow ack <state.json> <task> <attempt>
morpheus workflow recover <state.json>
morpheus workflow retry <state.json> <task>
morpheus workflow verify <state.json> <task> <attempt> <commit>...
```

The plan is a JSON array of tasks with `id` and optional `input`, `dependencies`
(task IDs) and `verification`. `claim` prints the attempt, the task and its
dependency results as JSON. `complete` and `fail` record a report; `ack` clears
a reported result from `status` while keeping it in history; `recover` releases
running attempts left by stopped workers, and `retry` releases a failed task.

A task that declares `verification` (for example
`{ "base_ref": "refs/heads/main", "command": ["cargo", "test"] }`) needs a
verified commit before it unblocks dependents. `verify` runs the plan's command
in a temporary integration worktree of the current repository. On success it
records the tested commit and pins it under `refs/morpheus/verified/` for
review.

### `morpheus server --stdio`

Starts the local app server for the current working directory. It accepts
one JSON-RPC 2.0 request per line on stdin and sends responses on stdout.
The local protocol supports paginated history, closed-history deletion,
and connection-owned editing of session titles. See the [app server protocol](../adr/0003-app-server-and-stations.md#implemented-baseline)
for the initialization request and supported methods.

### `morpheus server --wss <address:port> [--tls-cert <file> --tls-key <file>]`

Serves the startup workspace over WSS at `/rpc`.
With `--tls-cert` and `--tls-key`, use a PEM certificate chain and private
key. Without them, the listener accepts only a loopback address and serves
cleartext for a TLS-terminating reverse proxy; non-loopback addresses
require both TLS flags. The server prints its installation and workspace
IDs at startup for client provisioning. Set a random bearer token with at
least 32 non-space ASCII characters in `MORPHEUS_STATION_TOKEN` and send it
in the HTTP `Authorization` header when upgrading. The certificate must be
trusted by the connecting client. Use the station service's own data
directory to scope the stored histories it can expose.

Call `initialize` with protocol revision 1. Its response includes the
persistent installation and workspace IDs and advertises the
`history.read`, `history.write`, and `session.execute` capabilities. The
remote profile serves catalog and transcript reads, closed-history
deletion, connection-owned editing, and primary turns. Known methods
outside those capabilities fail with `-32014`. Native provider history
methods remain available on the local STDIO profile only until a remote
native capability is added.

On Ctrl-C, the WSS server allows up to 10 seconds for connections and
in-flight writes to finish after cancelling active turns. Writes still
pending at the deadline may be incomplete when the CLI exits.

### `morpheus help [command]`

Prints the top-level help, or the page of the named command (`update`, `paths`,
`whatsapp`, `workflow`, `server`, `help`).

## Other flags

| Flag | Meaning |
| --- | --- |
| `-h`, `--help` | Show help. `morpheus --help update` shows the update page. |
| `-v`, `--version` | Print the version and exit. |
| `--check-keyring` | Report whether API-key storage in the OS keyring is working. |
| `--mock-issues` | Open `/issues` with offline fixtures in a debug build. See [Development mock](issues-dashboard.md#development-mock). |

## Examples

```sh
morpheus                      # new session in this directory
morpheus -c                   # continue where you left off
morpheus -s 1788063765396     # reopen a specific session
morpheus update               # install the latest release
morpheus whatsapp             # chat with the agent from WhatsApp
morpheus workflow status run.json  # inspect a local workflow state
```
