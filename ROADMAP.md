> [!NOTE]
> If you find any translation errors for your language, please open an issue -
> it helps us a lot. Thanks for visiting the project!

# Roadmap

The Morpheus roadmap groups feature ideas into **seasons** with no fixed end
date. Each item tracks progress from implementation through validation and review.

## How the roadmap works

Agents help implement many of these ideas. Review time is limited, so changes
that are hard to validate need particular care. Small changes with concrete
validation steps make reviews easier. An item marked implemented may still
need testing, refinement, or review.

Ideas and changes to the plan are welcome. Maintainers consider proposals
against the project's current direction. Share a proposal early so others can
give feedback before you invest in an implementation.

## Seasons

| # | Season | Status |
| - | ------ | ------ |
| 1 | [Orchestration, harness switching, GUI, WhatsApp, and TUI chat tabs](#season-1-orchestration-harness-switching-gui-whatsapp-and-tui-chat-tabs) | In development |
| 2 | [Persona memory, agent learning, sleep mode, and avatars](#season-2-persona-memory-agent-learning-sleep-mode-and-avatars) | Open |
| 3 | [Study area](#season-3-study-area) | Open |
| 4 | [Automations](#season-4-automations) | Open |
| 5 | [Self-evolution](#season-5-self-evolution) | Open - under evaluation |

### Checkbox legend

| Mark | Meaning |
| ---- | ------- |
| `[ ]` | Not started. |
| `[~]` | In implementation. |
| `[+]` | Implemented, awaiting validation. |
| `[v]` | Functionally validated. |
| `[x]` | Reviewed and considered stable. |

## Season 1. Orchestration, harness switching, GUI, WhatsApp, and TUI chat tabs

### Orchestration

- [+] ACP integration.
- [+] Native OpenCode/Kilo server integration.
- [+] **Confidence** ratings help Managers decide how to delegate. Set a
  rating for an external agent and its model with `/confidence`.
  See [agent confidence](docs/usage/harnesses.md#set-agent-confidence).
- [+] **Agent cards** give the coordinating agent structured information
  about available agents.
- [+] Session persistence restores harness selection and worker assignments
  when a session is reopened. Tasks awaiting a report may show as interrupted.
- [+] Mode switching and mapping for each agent - mapping of mode names (Ask,
  Yolo, Build, etc.) so the user can switch modes of external harnesses from
  within Morpheus.

### Direct use of external harnesses in the main chat

- [+] Integration with tool call blocks and states in the chat, reusing the
  structure used by the Morpheus harness.
- [+] Conversation history actions, including fork and revert where supported,
  plus slash command forwarding where supported by the external harness.
  See [harness history](docs/usage/harnesses.md#use-conversation-history).

### GUI

- [+] GUI built with GPUI. Agents built the initial implementation. Bug fixes
  and performance review are ongoing.

  *The GUI follows the same component organization and structure as the TUI to
  standardize the project and make navigation easier. Anyone who learns how
  the TUI modules are organized can already orient themselves in `src/gui`.*

### WhatsApp as a communication interface with the agent

- [+] `morpheus whatsapp` command: QR-code pairing as a linked device,
  automatic reconnection, and QR re-issuance when the session expires.
- [+] Access allowlist in `setup.json` → `whatsapp` (self-chat, contacts, and
  groups), with per-entry toggles and editing in `/settings`.
- [+] In-chat commands: `/help`, `/mode`, `/agent`, `/confidence`, `/human`,
  `/stop`, and `/cwd`, with per-conversation persistence of mode, agents,
  sessions, and working directories.
- [+] Multi-agent routing: messages without a prefix go to the main agent;
  `@name` addresses an external agent, `@all` reaches every selected instance,
  and slash commands published by agents are routed automatically.
- [+] Image message support and humanized replies (the WhatsApp "typing…"
  state with pacing proportional to the reply length).

### Chat tabs for the TUI

- [ ] Chat tabs for the TUI.

> [!NOTE]
> See the [usage guides](docs/usage/README.md) for current commands and
> configuration, and the Git history for implementation details.

## Season 2. Persona memory, agent learning, sleep mode, and avatars

Explore background context organization with a decision model, a sleep mode
that organizes agent learning during idle time, and avatar creation for the
GUI and TUI.

Ideas are welcome, especially for how users could review what an agent
learned before that information affects future sessions.

## Season 3. Study area

Explore a study area that explains existing implementations and points readers
to reliable references. A decision model could help flag claims that need
verification. Other ideas include visual explanations, spoken questions and
answers through TTS and STT, and integrations with speech providers such as
ElevenLabs.

## Season 4. Automations

Explore n8n-style nodes for automating routines with the harnesses Morpheus
already uses.

## Season 5. Self-evolution

Explore whether an agent could create tools as needed or modify parts of its
own implementation.

> [!WARNING]
> This idea is still under evaluation. Generated tools or code changes can
> conflict with the current version of the project. A prototype would need
> to show that the workflow is useful while keeping token use and review
> effort manageable.

## How to contribute

Check the status legend and any related issues or PRs before picking up an
item. For a new capability, propose an entry in an existing season or add a
phase of your own. See the [contribution guide](CONTRIBUTING.md) for when to
open a roadmap proposal and what to include.
