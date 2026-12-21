# Desktop GUI

Build and run the desktop application from source with the `gui` feature.
The published terminal archives contain the terminal application.

```sh
cargo run --features gui --bin morpheus-gui
```

Use `/providers` to connect a provider and `/models` to select a model. Type a
prompt and press `Enter`. Press `F10` for the application menu,
`Ctrl+Shift+P` for the command picker, or `Ctrl+K` for keyboard shortcuts.

## Workflows

| I want to… | Where to start |
| --- | --- |
| Edit prompts, queue work or respond to approvals | [Chat and composer](gui/chat.md) |
| Use tabs, history, export or the file explorer | [Tabs and workspace](gui/workspace.md) |
| Configure providers, themes, GitHub or voice | [Configuration](gui/settings.md) |
| Open, dock or resize agent panes | [Agent panes](gui/agents.md) |
| Switch the primary harness or delegate through a Manager | [Harnesses and Managers](harnesses.md) |
| Send a GitHub issue to an agent | [Issues walkthrough](issues.md) |
| Look up a slash command | [Command reference](commands.md) |
