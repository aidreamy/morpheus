# Setup reference

This is the complete reference for Morpheus's `setup.json`. It is intentionally
short: use the TUI first, and edit the file directly only when you need a
precise or advanced configuration.

## Start in the TUI

The distributed **slim** Morpheus starts directly in a session. It has no Home
screen. Type these commands in the chat input and press Enter:

| Command | Opens |
|---|---|
| `/settings` | All persistent settings, grouped by section |
| `/models` | Provider, model, and reasoning selection |
| `/router` | Model fallback and prompt-correction chains |
| `/download` | Local text-to-speech, speech-to-text, decision, and embedding models |
| `/providers` | Local provider endpoints |
| `/tools` | Enable or disable internal tools |
| `/themes`, `/background`, `/bell`, `/spinner`, `/toolcall`, `/wallpaper`, `/voice` | Direct toggles / appearance |

Changes made in the TUI are saved to `setup.json`. Navigate with the arrow
keys, press Enter to edit, and Esc to go back.

## Where the file lives

On Unix, the default path is `~/.config/morpheus/setup.json`. On other platforms,
Morpheus uses the operating system's application configuration directory. Set
`MORPHEUS_CONFIG_DIR` to use another directory; Morpheus then reads and writes
`<that-directory>/setup.json`.

The file is JSON. Missing fields use their defaults. A missing or invalid file
also starts with defaults. `MORPHEUS_DATA_DIR` changes the data directory for
sessions and caches; it does not change the location of `setup.json`.

## Quick map

| JSON section | Main TUI location | Purpose |
|---|---|---|
| `appearance` | `/themes`, `/background`, `/bell`, `/spinner`, `/wallpaper` | Theme, spinner and visual behavior |
| `tools` | `/toolcall`, `/tools` | Tool-call format and disabled tools |
| `routing` | `/router`; `/settings` → Automation | Fallback and summarization chains |
| `hooks` | `/settings` → Automation | Commands before/after tool calls |
| `providers` | `/providers` | Local model-server URLs |
| `custom_providers` | `/settings` → Integrations | OpenAI-compatible endpoints registered by URL |
| `acp_agents` | `/settings` → Integrations | Custom ACP sub-agent harnesses |
| `native_transport` | `/settings` → Integrations | Force the generic ACP transport for OpenCode/Kilo (`"acp"`); empty keeps the native server path |
| `agent_confidence` | `/confidence` | Confidence rating per external agent and serving model |
| `effective_context` | `/settings` → Models & caching | Reduced context budget instead of the full window (default `false`) |
| `model` | `/models` | Last selected provider/model |
| `mode` | Session mode cycle | Last selected agent mode |
| `cache` | `/settings` → Models & caching | Prompt-cache retention |
| `skills` | `/settings` → Environment | Skill discovery |
| `model_decision` | `/settings` → Automation, ONNX builds only | Local termination decision model |
| `tts` | `/settings` → TTS, `speak` builds only | Local text-to-speech speaker, language and pace |
| `stt` | `/settings` → STT, `listen` builds only | Local speech-to-text configuration |
| `lsp` | `/settings` → Environment | Language-server integration |
| `mcp` | `/settings` → Integrations | External MCP servers |
| `github` | `/settings` → Integrations | Repository, approval policy and contributor and app allowlist |
| `editor` | `/settings` → Environment | Editor opened by the file explorer |
| `telemetry` | `/settings` → General | Usage telemetry (one-time consent box on first run) |
| `whatsapp` | `/settings` → WhatsApp | Who may use the agent over `morpheus whatsapp` |
| `stations` | `/settings` → Servers; `/stations` | Default station and remote WSS station profiles |

## `appearance`

| Field | Default | What it controls |
|---|---:|---|
| `theme` | `""` | Theme name. Empty uses the registry default. Use `/themes`. |
| `bell_enabled` | `true` | Rings the terminal bell when the agent loop finishes. |
| `spinner` | `bass` | Agent-loop spinner animation. `/spinner` picks another style; it is purely decorative. |
| `transparent_background` | `false` | Uses the terminal's own background color for the TUI base. Panels keep their theme colors. |
| `wallpaper` | `""` | `/wallpaper` choice. Empty/`"default"` uses the embedded artwork; `"off"` removes it; any other value is an image path. |
| `right_panel_width` | `0` | Right panel width in columns after a drag. `0` keeps the built-in width. |

The TUI commands `/background` and `/bell` edit the corresponding boolean
fields, and `/spinner` writes `spinner`. `/wallpaper` accepts `default`
(embedded art), `rm`/`off` (remove it), or an image path with an optional `x,y`
cell offset, and persists the choice to `wallpaper`.

## `tools`

| Field | Default | What it controls |
|---|---:|---|
| `tool_call_mode` | `"native"` | `native` sends structured tool calls; `inline` sends JSON text that Morpheus parses. Change with `/toolcall`. |
| `disabled` | `[]` | Tool names hidden from the model. Manage them with `/tools` → Internal Tools. |
| `scope` | `"project"` | Where `disabled` is stored: `project` keeps it in `.morpheus-tools.json` in the working directory, `global` shares one list across every project. |

## `routing`

All chains are ordered: Morpheus tries the first entry, then the next one.

| Field | Default | What it controls |
|---|---:|---|
| `fallbacks` | `[]` | Provider/model fallback when the active model cannot answer. Edit in `/router`. |
| `fallback_prompt_corrector` | `[]` | Ordered models or ACP agents used to correct a prompt. Edit in `/router` → Fallback Prompt Corrector. |
| `summarization_models` | `[]` | Provider/model chain for context summarization. Empty uses the active agent model. Edit in `/settings` → Automation → Summarization models. |

Morpheus ships no built-in fallback chain. When `fallbacks` is empty or
missing, `/auto` has no fallback entries; only the entries you add in
`/router` are used.

A model fallback entry is:

```json
{ "provider": "openrouter", "model": "deepseek/deepseek-v4-pro" }
```

Prompt-corrector entries are tagged objects:

```json
[
  { "kind": "model", "provider": "openrouter", "model": "..." },
  { "kind": "acp", "agent": "my-agent" }
]
```

## `hooks`

Use `/settings` → Automation → **PreToolUse hooks** or **PostToolUse hooks**.
The detailed lifecycle and exit-code behavior is documented in
[hooks.md](hooks.md).

| Field | Default | What it controls |
|---|---:|---|
| `pre_tool_use_enabled` | `true` | Enables hooks before a tool call. |
| `post_tool_use_enabled` | `true` | Enables hooks after a successful tool call. |
| `PreToolUse` | `[]` | Hook entries for the pre-call event. |
| `PostToolUse` | `[]` | Hook entries for the post-call event. |

Each event array contains objects with:

| Field | Default | What it controls |
|---|---:|---|
| `name` | `""` | Display name; an empty name displays the command. |
| `matcher` | `""` | Regex matched against the tool name; empty matches every tool. |
| `command` | required | Shell command to run. |
| `timeout` | `30` seconds | Maximum runtime. |

Example:

```json
{
  "hooks": {
    "pre_tool_use_enabled": true,
    "post_tool_use_enabled": true,
    "PreToolUse": [
      { "name": "protect files", "matcher": "^write_file$", "command": "./check-write.sh", "timeout": 10 }
    ],
    "PostToolUse": []
  }
}
```

## `providers`

`providers.local` maps a local provider name to its endpoint. Add it with
`/providers` → **ADD Provider**.

```json
{
  "providers": {
    "local": {
      "ollama": { "base_url": "http://localhost:11434" }
    }
  }
}
```

API keys for regular providers are not `setup.json` settings: Morpheus obtains
them from the OS keyring and/or provider-specific environment variables.

`custom_providers` registers endpoints that are not in the built-in list
(`/settings` → Integrations → Custom providers). Each entry is a name, the base
URL and the wire family; only `openai-compatible` is accepted today:

```json
{
  "custom_providers": [
    {
      "name": "company",
      "base_url": "https://api.company.com/v1",
      "family": "openai-compatible"
    }
  ]
}
```

`acp_agents` registers external sub-agent harnesses that speak the Agent Client
Protocol, which then appear in `/agents`. Each entry is a single-word name and
the launch command with its arguments:

```json
{
  "acp_agents": [
    { "name": "my-agent", "command": "my-agent --acp" }
  ]
}
```

`native_transport` forces the generic ACP transport for the two agents that
ship a native server (OpenCode and Kilo). Empty (the default) keeps the native
server path. Set a field to `"acp"` to use ACP. A non-empty
`MORPHEUS_OPENCODE_TRANSPORT` or `MORPHEUS_KILO_TRANSPORT` environment variable
takes precedence over the corresponding field.

```json
{
  "native_transport": {
    "opencode": "acp",
    "kilo": ""
  }
}
```

## `model` and `mode`

These sections persist the last choice for **new sessions**; they do not
rewrite existing session history.

| Field | Default | What it controls |
|---|---:|---|
| `model.provider` | `""` | Provider of the last selected model. |
| `model.model` | `""` | Model ID of the last selected model. |
| `model.reasoning` | `null` | Model-specific reasoning effort; `null` uses the model default. |
| `mode.mode` | `""` | Last agent mode: `build`, `ask`, `yolo`, `command`, or `manager`. Empty/unknown uses `build`. |

Use `/models` for `model.*`. Cycle the agent mode with the session's mode
shortcut (Tab); the selected mode is saved automatically.

## `cache`

Configure these in `/settings` → Models & caching. The input accepts blank,
minutes, `45m`, `1h`, or `1h30m`, up to 24 hours. The stored values are wishes
in minutes; Morpheus maps them to the API values that each provider supports.

| Field | Default | What it controls |
|---|---:|---|
| `anthropic_ttl_min` | `0` | `0` uses Anthropic's 5-minute behavior; a value above 5 selects the 1-hour cache (higher write cost). |
| `openai_retention_min` | `0` | `0` uses the model/provider default; a value above 0 selects 24-hour retention. |

## `skills`

Configure the source list in `/settings` → Environment → Skill directories.
Enter multiple directories separated by `:`. An empty list uses `~/.skills`.
Each source contains one directory per skill, with a `SKILL.md` inside; the
first source wins when names collide. A path beginning with `~` is expanded.

| Field | Default | What it controls |
|---|---:|---|
| `dirs` | `[]` | Skill directories in priority order. The TUI edits this field. |
| `recursive` | `false` | Scans for skills at any depth instead of only direct children. |
| `ignore` | `[]` | Glob-style skill-name exclusions, such as `deprecated-*`. File only. |
| `include` | `[]` | Exact skill-name allowlist. Empty allows all. File only. |

The **recursive** toggle is also available in `/settings` → Environment in the
GUI. The terminal UI has no control for it. `ignore` and `include` have no UI
control; edit them directly in `setup.json` when needed.

## `model_decision` (ONNX builds only)

The distributed slim binary has no Home screen and is built without the ONNX
feature, so these settings are not shown in its TUI and no local decision
model runs there. They remain part of the file schema for binaries built with
`--features onnx`. In those builds, use `/settings` → Automation.

| Field | Default | What it controls |
|---|---:|---|
| `termination.enabled` | `true` | Enables the local model's termination review. |
| `termination.min_confidence` | `0.75` | Confidence floor for a “not finished” verdict to continue the loop. Range `0..=1`. Measured optimum edge of the confidence-floor sweep over the loop-termination corpus: no legitimate ending is vetoed, the single corpus error is one missed stop. |
| `model` | `english` | Checkpoint kind: `english`, `multilingual`, or `typed_decisions`; the TUI displays the last one as `typed-decisions`. |
| `hub.repo` | `Zaluski/laya-onnx` | Model-weight mirror repository. |
| `hub.pinned_repo` | `""` | Repository to which the recorded revision belongs. |
| `hub.pinned_revision` | `""` | Revision pin. Empty resolves and records the first installed revision. |

Use **Decision model** to select the checkpoint used for the termination
checkup. Configure a custom checkpoint in `setup.json`.

```json
{
  "model_decision": {
    "model": { "kind": "custom", "repo": "/path/to/checkpoint", "subfolder": null }
  }
}
```

`MORPHEUS_ONNX_HUB_REPO` overrides `model_decision.hub.repo`. The legacy top-level
name `checkup` is still accepted when reading, but Morpheus writes
`model_decision`. The checkpoint itself is installed from `/download` →
**Models** → **Decision**. An uncached checkpoint disables the audit until it
is installed.

ONNX builds spawn the resident `morpheus-decisiond` daemon on demand. One
daemon serves every Morpheus process on the machine and exits after an idle
timeout (default 300 seconds; set `MORPHEUS_DECISIOND_IDLE_SECS`).

## `tts` (speak builds only)

Only binaries built with the `speak` feature use this section; the shipped
`slim-speak` variant is the one that has it. The keys are kept in the file even
in builds without it, so switching builds never loses the choice.

Speaks the agent's final answer with a local Kokoro model. `/download` →
**Models** → **Text-to-speech** lists the downloadable bundles. The full speaker
and language reference is in [`docs/voice/README.md`](../voice/README.md).

```json
{
  "tts": {
    "auto_generate": true,
    "speaker": 42,
    "speed": 1.0,
    "num_threads": 2,
    "language": "pt-br",
    "model_dir": "/home/me/.cache/morpheus/models/kokoro-multi-lang-v1_0"
  }
}
```

| Field | Default | What it controls |
|---|---:|---|
| `auto_generate` | `true` | Generates the final answer's audio at the end of every turn. It is never played automatically. `false` generates on demand (Speak / `Ctrl+Y`). Legacy alias: `enabled`. |
| `speaker` | `0` | Speaker id of the loaded bundle. Ids belong to one bundle: `42` is `pf_dora` (Portuguese) in v1.0 and `zf_075` (Chinese) in v1.1. Legacy alias: `voice`. |
| `speed` | `1.0` | Pace: `1.0` natural, larger faster, smaller slower. Invalid values fall back to `1.0`. |
| `language` | `""` | Voice language (`pt-br`, `es`, `ja`, …). Empty derives it from `speaker`; English and Chinese voices then use the bundle lexicon. A non-empty value wins, except when it is the voice's own language and the bundle has a lexicon for it (`en-us`, `en-gb`, `zh`): those always keep the lexicon. Non-lexicon languages are phonemized outside the engine: `ja` by the built-in Japanese frontend, the rest by espeak-ng. |
| `model_dir` | `""` | Kokoro bundle. Empty uses `MORPHEUS_KOKORO_MODEL_DIR` or the cache default, and falls back to another installed bundle. `~` is not expanded. |
| `num_threads` | `2` | ONNX Runtime inference threads for the Kokoro model. |
| `idle_timeout_secs` | `null` | Seconds before the TTS daemon exits while idle. Empty uses `MORPHEUS_TTSD_IDLE_SECS` and then the 300-second default. |

Open **TTS** in Settings on the TUI or GUI to set **Inference threads** and
**Daemon idle timeout**. Leave either field blank to restore its default.
After saving a change, the running daemon finishes its current requests and
exits. The next synthesis starts it with the saved settings.

English and Chinese voices need only the `speak` feature. Portuguese, Spanish,
French, Hindi, Italian and Japanese need `speak-phonemize` (espeak-ng) and the
v1.0 bundle, the only release that contains those voices. The daemon reads
this section at startup; after a manual edit, stop `morpheus-ttsd` so the next
synthesis reloads it.

Existing files with a `voice` section are loaded automatically and saved as
`tts` on the next settings write. The old `voice.noise_filter` value moves to
`stt.noise_filter`. Explicit `tts` and `stt.noise_filter` values take precedence.

## `stt` (listen builds only)

Open **STT** in Settings on the TUI or GUI. Settings that affect the recognizer
ask the running speech-to-text daemon to exit after its current requests. The
next daemon starts with the saved settings. Live dictation reads its settings
at the start of each recording.

| Field | Default | Environment fallback |
|---|---|---|
| `correct_transcript` | `false`, keep the recognized text | |
| `noise_filter` | `true`, gate the audio sent for recognition | |
| `model_dir` | `""`, select an installed Whisper bundle from the cache | `MORPHEUS_WHISPER_MODEL_DIR` |
| `language` | `""`, auto-detect | `MORPHEUS_WHISPER_LANGUAGE` |
| `precision` | `null`, prefer INT8 | `MORPHEUS_WHISPER_PRECISION` |
| `vad_model` | `""`, use `silero_vad.onnx` from the shared model cache | `MORPHEUS_VAD_MODEL` |
| `num_threads` | `2` inference threads | |
| `idle_timeout_secs` | `null`, exit after 300 idle seconds | `MORPHEUS_STTD_IDLE_SECS` |

Empty strings and `null` use the environment fallback, then the built-in
default. Set `"language": "pt"` for Portuguese or `"language": "auto"`
to explicitly use language detection. Set `"precision": "fp32"` to prefer
full-precision checkpoints when the selected bundle provides them.
FP32 uses more memory. The two path settings accept a leading `~/`.

**Noise filter** uses Silero VAD to detect speech for live dictation and filter
audio before recognition. When Silero is unavailable, the filter uses audio
energy. Turning the filter off sends raw recorded audio to the recognizer
and uses audio energy to detect pauses during live dictation.

`/download` attempts to install Silero VAD alongside Whisper. If the Silero
download fails, Whisper is still available and you can retry **Silero VAD**
from the same screen.

Turn on **Correct dictation** to run recognized speech through the prompt
corrector configured in Router Settings. Only finalized utterances are
corrected. The raw transcript stays available during correction and is kept
if the corrector fails or returns empty text. The change applies to the next
recording session.


```json
{ "stt": { "language": "pt", "precision": "fp32" } }
```


## `lsp`, `editor`, and `telemetry`

| Setting | Default | TUI / behavior |
|---|---:|---|
| `lsp` | `true` | `/settings` → Environment → Language servers. `MORPHEUS_LSP=off`, `0`, or `false` disables it for the process. |
| `editor` | `""` | `/settings` → Environment → Editor. Empty auto-detects `nvim`, then `vim`, then `nano`; otherwise use a command such as `nvim -u NONE` or `code -w`. |
| `telemetry` | `true` | `/settings` → General → Telemetry. This is opt-out and applies on the next launch; `MORPHEUS_TELEMETRY=off` disables it. CI is always off. |
| `telemetry_prompted` | `false` | Records that the one-time first-run telemetry consent box was answered. The box asks once; the answer is stored in `telemetry`. |

## `github`

`github` stores the settings for the Issues dashboard and report delegation.
Configure it in `/settings` → **Integrations**. See the
[Issues walkthrough](issues.md) for the steps across the three screens.

| Field | Default | What it controls |
|---|---:|
| `repository` | `""` | `owner/repository` for `/issues`; empty uses the chat checkout's GitHub origin. |
| `approval_mode` | `"always_ask"` | `"always_ask"` requires confirmation for every report; `"ask_unless_allowlisted"` can skip confirmation after a clean assessment when every source identity is approved. |
| `allowlist` | `[]` | Approved GitHub identities (`app:ID`, `user:ID`, `bot:ID`). |
| `delegation.destination` | `"background_session"` | `"background_session"` (writes output to a log file under `issues/logs/` in the data directory), `"visible_session"` (new tab in the desktop app), `"new_pane"` (fresh agent pane in the current session), or `"background_agent"` (direct external ACP/native agent run in the background with a log file). Older `"current_session"` loads as `"visible_session"`; `"available_pane"` loads as `"new_pane"`. |
| `delegation.harness` | `null` | Morpheus, the default for new sessions and agent panes. Direct background external agents require an installed external harness. |
| `delegation.harness_auto` | `false` | Use the first compatible installed harness from `delegation.fallback_harness` instead of `delegation.harness`. Select **Auto (Router → Fallback Issues)** in Issues harness. |
| `delegation.fallback_harness` | `[]` | Ordered harnesses for Issues **Auto**. Edit in `/router` → **Fallback Issues**. |
| `delegation.mode` | `"build"` | Mode for a new session, pane or background agent. Choose `"ask"`, `"build"`, or `"yolo"` as supported by the harness. |

### GitHub

Use `/settings` → **Integrations** → **GitHub repository** to set
`github.repository` to `owner/repository`. An empty value uses the GitHub
origin of the main agent's checkout.

Open **GitHub account** under **Integrations**. Paste an access token with
read access to Issues and Pull requests and press **Enter**, or select
**Login** to sign in through the browser. Copy the code shown in the TUI
and enter it on GitHub. Morpheus saves the session in the OS keyring and
renews it when needed.

Select **Login** again to sign in with another account or disconnect.
Disconnect the browser session to switch to a saved access token. Submit
an empty token field to clear that token. To revoke the app's authorization
on GitHub, remove it from GitHub's authorized apps settings.

Install the GitHub App on the repositories you want Morpheus to access.
The official release includes the app's public Client ID, so you can open
**GitHub account** and sign in directly.

When building your own distribution, register a GitHub App with Device Flow
enabled and read access to Issues and Pull requests. Set
`MORPHEUS_GITHUB_CLIENT_ID` to its public Client ID at build time. The release
workflow reads it from a repository variable. [GitHub App setup](https://docs.github.com/en/apps/creating-github-apps/writing-code-for-a-github-app/building-a-cli-with-a-github-app)

Morpheus tries the connected account, `MORPHEUS_GITHUB_TOKEN`, the saved
access token, `GH_TOKEN`, and `GITHUB_TOKEN`, in that order. Public repositories can use
anonymous access when no credential is configured.

In **Integrations**, **Always ask for GitHub approval** is on by default.
Turn it off to display the allowlist directly below the switch.
A clean report can skip confirmation only when every identity in its source
chain is approved. Morpheus checks the publisher first, then the upstream
authors. The personal account verified by the GitHub token is approved for
its own contributions automatically. For feedback on your own PR, add the
app or bot shown as the publisher. An unverified source requires confirmation.

Select **+ Add GitHub identity** to open the empty add-entry dialog.
Paste IDs from **Copy source IDs** in a report review, or enter them as
`app:101, user:42`. Use `bot:ID` for a bot account. **Enter** adds the IDs
and returns to the list. **Esc** or a click outside discards the input.
Use the trash icon or **Delete** on a selected row to remove an ID immediately.
Turning the switch back on hides the list and preserves the saved IDs.

See [Understand approval](issues.md#understand-approval) for the
confirmation flow. These approval settings govern delegation to the agent.
For the collection limits of the **Recurring practices** card, see the
[known spam limitation](issue-practices.md#known-spam-limitation).

## `agent_confidence`

`agent_confidence` maps an external agent name to a map of model keys and
confidence levels (`low`, `medium`, `high` or `max`). Edit it with `/confidence`
or in the pane's slash menu. A rating for a pane whose model is not confirmed
yet stays under that pane's own key until the model is revealed.

## `mcp`

Manage servers in `/settings` → Integrations → MCP servers. A server is
enabled by default; disabling it skips it at startup.

| Field | What it controls |
|---|---|
| `name` | Unique name shown in the TUI and used for runtime state. |
| `enabled` | Whether Morpheus connects to the server at startup. |
| `transport.type` | `stdio` for a local process or `http` for a remote server. |
| `stdio.command`, `args` | Executable and arguments for the local process. |
| `stdio.env`, `cwd` | Environment variables and optional working directory for that process. |
| `http.url` | Remote `http://` or `https://` endpoint. |
| `http.headers` | Static extra request headers; do not put secrets here. |
| `http.api_key_env` | Environment-variable name used for the HTTP API key. |
| `http.timeout_ms` | Per-request timeout in milliseconds; default `30000`. |

```json
{
  "mcp": {
    "servers": [
      {
        "name": "local-tools",
        "enabled": true,
        "transport": {
          "type": "stdio",
          "command": "my-mcp-server",
          "args": ["--stdio"],
          "env": {},
          "cwd": null
        }
      },
      {
        "name": "remote-tools",
        "transport": {
          "type": "http",
          "url": "https://example.com/mcp",
          "headers": {},
          "api_key_env": "MCP_API_KEY",
          "timeout_ms": 30000
        },
        "enabled": true
      }
    ]
  }
}
```

In the TUI, enter a command and arguments for stdio, or an `http(s)://` URL
for HTTP. Timeout is entered in seconds; the file stores milliseconds and
defaults to `30000` (30 seconds). HTTP credentials entered as a literal key
are stored in the OS keyring, not in `setup.json`; entering `$VAR` stores the
environment-variable name in `api_key_env`. Stdio credentials belong in that
server's `transport.env`.

## `whatsapp`

Access control for `morpheus whatsapp`. The default is the most restrictive
policy: only the account's own **self-chat** ("Message yourself") reaches the
agent. No contact and no group is answered until it is listed here.

| Field | Default | What it controls |
|---|---:|---|
| `self_chat` | `true` | Answer messages the account sends to its own chat. |
| `humanize` | `false` | Simulated typing default for chats with no `/human` choice; the self-chat is never paced. |
| `contacts` | `[]` | One-to-one contacts allowed to use the agent. |
| `groups` | `[]` | Groups allowed to use the agent. |

```json
{
  "whatsapp": {
    "self_chat": true,
    "humanize": false,
    "contacts": [{ "id": "5511912345678", "enabled": true }],
    "groups": [
      { "id": "120363012345678901@g.us", "enabled": true },
      { "id": "120363099999999999@g.us", "enabled": false }
    ]
  }
}
```

`self_chat` is independent of both lists: adding or removing a contact or a
group never changes it, so allowing someone new cannot lock the account out of
its own chat.

Each entry is `{ "id": …, "enabled": … }`. An entry with `enabled: false`
stays in the file but grants nothing - disabling is separate from removing.
Older files that list bare strings (the pre-toggle shape) still load, with
every string treated as enabled.

The same knobs are editable from `/settings` → WhatsApp: `self_chat` and
`humanize` are switches flipped in place, and each list shows its configured
entries as toggle rows: Enter flips the entry on or
off, the 🗑 glyph removes it, and the "+ Add" row opens an empty box where
comma-separated entries are appended as enabled items. The box is cleared
after each confirmation, so the list is the only view of what is configured
and a confirm never overwrites it.

`humanize` applies only to replies in other chats: the self-chat is never
paced, and `/human` there says so instead of saving a choice.

Each `contacts` id is a phone number in international format or an account
id (`@lid` included); the `+`, spaces, punctuation and `@server` suffix are
ignored, so `+55 (11) 91234-5678` and `5511912345678` are the same contact.
WhatsApp routes some direct chats by LID instead of phone number; those are
matched against the phone number WhatsApp reports for the chat, so an entry
written as a number still authorizes its LID-routed conversation.
Each `groups` id is the group id (`120363…@g.us`) or just its digits. An
empty list (or one whose entries are all disabled) denies that origin kind
entirely.

A message from an origin that is not allowed is logged and never answered:
the sender gets no reply, and the agent never starts a turn for that chat.

## `stations`

The `stations` section selects the station for new sessions and stores
remote station profiles. The default is `"local"`. Remote entries carry
`id`, `label`, `endpoint` (the `wss://` URL), `identity`
(`installation_id` and `workspace_id`), `credential_ref`, and an optional
`ca_certificate` PEM path. An empty CA path uses the operating system trust
store. The auth token is kept in the OS keyring under `credential_ref`
(`station:<id>`), never in `setup.json`. Configure entries in
`/settings` → Servers on the TUI or GUI, and pick a station for the current
session or draft with `/stations`.

## Environment values that affect setup

These are convenience inputs, not additional JSON fields:

| Variable | Affects |
|---|---|
| `MORPHEUS_CONFIG_DIR` | Directory containing `setup.json`. |
| `MORPHEUS_DATA_DIR` | Session and data storage directory. |
| `MORPHEUS_PROVIDER`, `MORPHEUS_MODEL`, `MORPHEUS_REASONING` | Initial model defaults before a persisted `/models` choice. |
| `MORPHEUS_TOOL_CALL_MODE` | Initial tool-call mode before the persisted setting is applied. |
| `MORPHEUS_LSP` | Runtime LSP override. |
| `MORPHEUS_TELEMETRY` | Runtime telemetry override. |
| `MORPHEUS_ONNX_HUB_REPO` | ONNX mirror override in ONNX builds. |
| `MORPHEUS_KOKORO_MODEL_DIR` | Kokoro bundle used when `tts.model_dir` is empty. |
| `MORPHEUS_TTSD_IDLE_SECS` | Idle seconds before the TTS daemon exits when `tts.idle_timeout_secs` is unset (default `300`). |
| `MORPHEUS_DECISIOND_IDLE_SECS` | Idle seconds before the decision daemon exits in ONNX builds (default `300`). |

For normal use, configure through the TUI and let Morpheus write the file. Edit
`setup.json` directly for `skills` filters, custom decision checkpoints,
advanced routing, or automation that must be reproducible.
