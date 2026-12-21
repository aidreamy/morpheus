# Desktop chat and composer

[Desktop GUI](../gui.md)

Type in the composer and press `Enter` to send. While an agent is working,
choose the offered queue option to deliver a prompt during a later model
request or after the current turn. The queue keeps the message’s position
while you edit it. A request leaves the queue when its delivery is confirmed.

## Edit and send a prompt

| Key | Action |
| --- | --- |
| `Shift+Enter` / `Ctrl+J` | Insert a newline. |
| `Ctrl+Z` / `Ctrl+Y` | Undo or redo a prompt edit. `Ctrl+Shift+Z` also redoes an edit. |
| `↑` / `↓` at the draft edge, or `Ctrl+↑` / `Ctrl+↓` | Browse previous prompts. |
| `Ctrl+W` / `Ctrl+Backspace` | Delete the word before the caret. |
| `Ctrl+←` / `Ctrl+→` | Move the caret by a word. |
| `Ctrl+C` | Copy the selection. With an empty selection, clear the draft. |
| `Ctrl+V` | Paste text or attach a copied image or image path. |
| `Tab` | Cycle the focused agent’s available modes. |

Attached images appear as removable thumbnails and go to the focused chat
or pane with the prompt. Hover above the composer for **models** and
**correct**. The first opens the model picker for the focused agent. The
second applies the configured prompt corrector to the draft. The prompt tab
shows the provider, model and reasoning effort.

## Read and respond during a turn

- Read output and diffs in the tool cards. Generic calls keep their output
  in the transcript as well.
- Click a reasoning block’s disclosure button to expand it or press
  `Ctrl+T` to toggle reasoning blocks across the conversation.
- Answer questions inline. A permission request offers the actions supplied
  by the harness, such as approval for this call or denial.
- Use the pending indicator or `Ctrl+Shift+A` to jump to a question or
  approval in another tab or pane.
- Press `Esc` or `Ctrl+X` to interrupt the focused agent. With an idle agent
  and the prompt focused, `Ctrl+X` cuts the selection.

Transcripts keep streamed reasoning and attached images in saved history
where replay supplies them. Reverting a user message can restore its PNG
attachments to an empty draft. Each tab and pane keeps its own prompt and
session state.
