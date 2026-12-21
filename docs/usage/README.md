# Morpheus usage

## Quick start

Linux, macOS and Windows via Git Bash or WSL:

```sh
curl -fsSL https://raw.githubusercontent.com/aidreamy/morpheus/main/download.sh | bash
```

Windows PowerShell:

```powershell
irm https://raw.githubusercontent.com/aidreamy/morpheus/main/download.ps1 | iex
```

1. Run `morpheus` from the directory you want to work in.
2. Open `/providers` to add your API key. For a provider outside the list,
   use `/settings` → **Integrations** → **Custom providers**.
3. Pick a model with `/models`, type a prompt, and press `Enter`.

For the desktop app, follow the [GUI quick start](gui.md).

## Ways to use Morpheus

| Surface | Start it | What it is for |
| --- | --- | --- |
| Desktop GUI | `morpheus-gui` | Desktop chat, tabs, agent panes and project settings. Enable the `gui` Cargo feature to build it. |
| Terminal UI | `morpheus` | The main experience: chat, tools, sessions, `/agents` split panes, settings. |
| WhatsApp | `morpheus whatsapp` | Talk to the agent from a phone. The terminal only links the device and reports events; messages are answered in the background. |
| Command line | `morpheus <command>` | Start or resume a session, update, print storage paths, run local workflows, show help. |
| Hooks | `setup.json` → `hooks` | Shell commands around every tool call, to block, allow, rewrite or annotate. |

See the [setup reference](setup.md) for environment variables and settings
you can use in scripts.

## Guides

- [Installation](install.md): installs, build variants, updates, removal, and
  where Morpheus keeps its files.
- [Command line](cli.md): every flag and command, with examples.
- [Desktop GUI](gui.md): launch the app, open a chat, and find guides for
  tabs, the composer, agents and settings.
- [Terminal UI](tui.md): start a chat and find guides for prompts, session
  history, agent panes and configuration.
- [Slash command reference](commands.md): look up commands by task.
- [Harnesses, modes and Managers](harnesses.md): switch providers, resume
  native history, and assign work to agent panes.
- [Triage and delegate GitHub reports](issues.md): send a report and set up
  the harness fallback chain.
- [Read the Issues dashboard](issues-dashboard.md): understand the inbox,
  metrics and history. See [Recurring practices](issue-practices.md) to
  configure patterns and preview rules for `AGENTS.md`.
- [WhatsApp](whatsapp.md): pairing, who may talk to the agent, and the commands
  available from a chat.
- [Lifecycle hooks](hooks.md): run shell commands before and after tool calls.
- [Setup reference](setup.md): every `setup.json` section and field.
