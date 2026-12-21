# Terminal chat and shortcuts

[Terminal UI](../tui.md)

Type in the prompt and press `Enter` to send. Use `Shift+Enter`, `Ctrl+Enter`
or `Alt+Enter` to insert a newline when your terminal reports that key
combination. Press `Tab` to change the mode for the focused agent or
`Ctrl+K` to see the shortcut guide.

## Use the prompt controls

Hover above the prompt to reveal the control band. Choose **models** to
open the model picker, **correct** to run prompt correction on the draft,
or **shortcuts** to open the shortcut guide. You can also right-drag across
the entire draft and release to correct it. Click the prompt eye to cycle
[modes](../harnesses.md#modes).

## Read the transcript

| Key | Action |
| --- | --- |
| `PageUp` / `PageDown` | Scroll the transcript. |
| `Esc` | Interrupt a running turn. In an Agents split, park the split first. |
| `Ctrl+Up` / `Ctrl+Down` | Browse sent prompts. |
| `Ctrl+R` | Cycle the model’s reasoning effort when supported. |
| `Ctrl+T` | Show or hide reasoning blocks. They start collapsed. |
| `Ctrl+D` | Toggle tool details when the prompt or main chat is focused. It hides a focused agent pane when the prompt is blurred. |
| `Ctrl+E` | Toggle diagnostics blocks. |
| `Ctrl+G` | Toggle raw output for generic tools. |
| `Ctrl+C` | Toggle conceal mode for the current run. |

Independent read and search calls can run concurrently. Calls that write
files or require approvals or matching hooks stay in sequence. The transcript
displays calls and results in call order.

## Manage context

Run `/compact` to summarize the current conversation when supported by the
active harness. The Morpheus harness also compacts long conversations
automatically. Choose its fallback chain under `/settings` → **Automation**
→ **Summarization models**. With an empty chain, Morpheus uses the active
model. **Models & caching** controls the effective context budget and
retention for Anthropic and OpenAI prompt caches.

See [context compaction](../../context-compaction.md) for how summaries,
budgets, and model fallback work.
