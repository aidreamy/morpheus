# WhatsApp

`morpheus whatsapp` links this machine to a personal WhatsApp account as a
companion device and answers the allowed chats with the agent. No TUI is opened:
the pairing QR code is printed, and after pairing the terminal only reports
connection events while messages are handled in the background. Keep the process
running - it is the connection.

```sh
morpheus whatsapp
```

Scan the QR code with WhatsApp on the phone (Linked devices → Link a device).
The pairing lives in a device store under the Morpheus data directory - the
startup line `Device store: …` prints its path - so later runs reconnect without
a new code. If the stored session goes dead (unlinked from the phone), the
process clears it and prints a fresh QR code instead of exiting.

## Who may use the agent

Access is an allowlist in `setup.json` → `whatsapp`, with the most restrictive
default: only the account's own **self-chat** ("Message yourself") reaches the
agent. No contact and no group is answered until it is listed.

| Field | Default | Meaning |
| --- | --- | --- |
| `self_chat` | `true` | Answer messages the account sends to its own chat. |
| `humanize` | `false` | Default simulated typing for chats with no `/human` choice. |
| `contacts` | `[]` | One-to-one contacts allowed to use the agent. |
| `groups` | `[]` | Groups allowed to use the agent. |

`self_chat` is independent of both lists: adding or removing a contact or a
group never changes it, so allowing someone new cannot lock the account out of
its own chat.

Each entry is `{ "id": …, "enabled": … }`. Disabling keeps the entry in the file
but grants nothing; removing deletes it. The same knobs are editable in
`/settings` → WhatsApp: `self_chat` and `humanize` are switches flipped in
place, and each list shows toggle rows - Enter flips an entry, the 🗑 glyph
removes it, and the **+ Add** row appends comma-separated entries.

The self-chat is never paced: a typing state in a chat with yourself has
nothing to simulate, so `humanize` and `/human` apply only to replies in other
chats, and `/human` in the self-chat says so instead of saving a choice.

A contact id is a phone number in international format or an account id
(`@lid` included); `+`, spaces, punctuation and the `@server` suffix are
ignored, so `+55 (11) 91234-5678` and `5511912345678` are the same contact.
A group id is the group id (`120363…@g.us`) or just its digits. An empty list -
or one whose entries are all disabled - denies that origin kind entirely.

A message from an origin that is not allowed is logged and never answered: the
sender gets no reply and no turn starts for that chat.

## Commands in a chat

Send these as messages; they are case-insensitive and must name a registered
command, so a path such as `/usr/bin` stays normal text.

| Command | Effect |
| --- | --- |
| `/help` | List the commands available over WhatsApp. |
| `/mode <mode>` | Switch between `build`, `ask`, `yolo`, `command` and `manager`. |
| `/session [ls \| new \| -c <id> [--map <name>] \| --map <id> <name>]` | List, open, name, or start a session. `/sessions` lists them. `-m` is short for `--map` when opening a session. |
| `/agent [ls \| ls all \| off \| remove <name> \| reset <name> \| model <name> [<model>] \| <name>[,<name>…]]` | Add external ACP agents to the open session (existing ones stay selected), remove an agent and its instances, reset one agent session, read or set a model. `/agents` is a synonym. A session selects at most 4 instances. |
| `/confidence [<agent> [low\|medium\|high\|max\|reset]]` | List selected external agents with their ratings, or set one agent's confidence for its current model. |
| `/human [on \| off]` | Turn simulated typing on or off for this chat (off by default; not used in the self-chat). |
| `/stop [<id-or-name>]` | Cancel pending turns and stop active agents in the addressed session. Plain `/stop` targets the active session. |
| `/cwd [<agent>\|all [<path>\|reset]]` | Move one selected external agent (or every selected one) to another working directory; bare `/cwd` lists them and `reset` returns one to the workspace. |

Modes mean the same as in the TUI (see [Modes](harnesses.md#modes)). There is no
approval dialog on WhatsApp, so in `build` and `ask` mode a tool that needs
permission is denied. Use `/mode yolo` to let those tools run.

## Sessions

Each chat keeps saved sessions. A new session starts fresh; no agent session
is resumed automatically when the process restarts or a message arrives.
`/sessions` lists the chat's sessions with their title, date and linked agents,
and shows a complete copyable command for each item:

```
• *Fix the build* — Dec 23 14:05
  agents: *claude*, *codex*
  /session -c 1766000000000
```

Send `/session -c <id>` to open a saved session and reuse its main context and
linked agents. `/session new` starts a fresh session. Pending or active work
in the current session blocks an ordinary switch. Use `/stop` and retry once
it finishes, or opt in to parallel sessions:

```text
/session -c 1766000000000 --map checkout
/session -c 1766000000000 -m checkout
```

Either form maps the name and makes that session the destination for new
unaddressed messages. Work in the previous session continues with its
original context, agents and mode. Reply headers show the mapped name and
session ID, or just the ID for unnamed sessions. `/sessions` shows usable
addresses and marks active and working sessions.

To assign or change a name without switching, use:

```text
/session --map 1766000000000 checkout
```

Names are unique in a chat and are matched without regard to case. Use one
word of up to 32 letters, numbers, hyphens or underscores, starting with a
letter. Registered agent names, `all` and `morpheus` stay reserved. The
mapping survives restarts. `/stop checkout` or `/stop 1766000000000` stops
that session's work without changing the active one. A shell command that
has already started keeps its slot until it exits.

## Talking to agents

Outside command mode, a message without a prefix goes to the main agent.
Address an external agent with `@name`, or `@name#2` for its second instance.
`@all` reaches every selected instance. External replies are labeled with the agent's
name, so an unlabeled reply is always the main agent's. An unknown `@name` is
kept as ordinary text.

To send a message to another saved session while keeping the current one
active, address its ID or mapped name:

```text
@1766000000000 summarize this change
@checkout summarize this change
@checkout:opencode investigate the failing test
```

A session address alone reaches its main agent. The combined form uses the
specified agent from that session's roster. Instance selectors such as
`@checkout:opencode#2` also work. Each session has its own turn order,
context, linked agents and working-directory overrides. Sessions may still
share a workspace, so use separate worktrees when parallel tasks need to
edit the same project independently.

`/agent <name>` is additive: selecting a new agent keeps the agents already
selected in the open session and their ACP sessions. `/agent claude,codex` adds
several at once. Repeat a name to request that many instances. For example,
`/agent claude,claude` brings the total to at least two and preserves any
existing instances. `/agent remove <name>` removes every instance of that
agent. `/agent off` clears the list, and `/agents` is an alias for `/agent`.

Different agents can run in parallel. Turns for the same instance run one
at a time. The main agent and shell commands also share a single execution
slot per chat. Each agent publishes its final reply as soon as it is ready,
including when addressed with `@all`. Replies quote the original message,
so even results from different requests can alternate in the chat. External
replies show the responding agent and instance. Each target accepts one
waiting message beyond its current request. If a target is busy, wait for its
reply before retrying. Local commands such
as `/stop` have separate admission slots.

`/agent ls` shows each selected instance with its model (`model <name>` or
`default model`) and whether it already has an ACP session (`session saved`) or
will start a new one (`new session`). `/agent model <name>` reports the same
pick without changing it.

Selected external agents can also publish their own slash commands. `/help`
lists the commands advertised by each selected agent (permission toggles are
hidden). An unaddressed slash command that matches a local command runs
locally; otherwise it is routed to the selected agent that advertises it (or an
equivalent mapped spelling such as `/models` -> `/model`). When several
instances advertise the same spelling, each of those instances receives the
command. If the spellings differ, address one explicitly. Addressed commands are
also mapped, so `@claude /models fast` reaches the agent as `/model fast` when
that is the spelling it advertised.

`/cwd` is the pane-style directory move for this surface: an external agent
starts in the chat's workspace, and `/cwd claude /some/project` points it at
any existing directory. The main agent never moves - `/cwd morpheus` is
refused. A move closes that instance's live session; its next message opens a
new one in the new directory, resuming the same conversation.

Inbound image messages are downloaded and forwarded to the agent they address
(the main agent, an `@name` agent, or every agent for `@all`). An image
without text still reaches the agent. If its download fails, WhatsApp asks
the sender to resend it. In command mode, only plain text sent without an
agent address goes to the shell.

Each saved session keeps its own selected agents, their ACP sessions and working
directories, and the main agent's context. The `/human` setting is per chat.
After a process restart, send `/sessions` to see the saved sessions and use
`/session -c <id>` to reopen one. A temporary network disconnection keeps
the current session open while the process continues running.

## Humanized replies

`/human on` shows WhatsApp’s “typing…” indicator while an agent is working.
A reply goes out as soon as it is ready. Local commands and the self-chat
skip the indicator. The setting is per chat. The **Humanized replies**
switch in `/settings` → WhatsApp is the default (off) until a chat chooses.

Some clients hide typing indicators in groups. Replies are still delivered.

## Notes

- TUI-only commands (themes, spinner, layout) are not available over WhatsApp.
- The agent works in the directory where `morpheus whatsapp` was started, the
  same way the TUI does.
- To revoke access, remove the linked device on the phone, or stop the process;
  to revoke a single chat, remove it from the allowlist.
