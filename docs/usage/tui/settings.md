# Configure the terminal

[Terminal UI](../tui.md)

Run `/settings`, select a row with the arrow keys, and press `Enter` to edit.
Use `Esc` to return to the chat. See the [setup reference](../setup.md) for
the keys stored in `setup.json`.

## Connect a provider and choose a model

1. Open `/providers`, select your provider and enter its key. Morpheus uses
   the OS keyring and supports provider-specific environment variables.
2. For a provider outside the list, open **Integrations** → **Custom
   providers** and add its name, base URL and `openai-compatible` family.
3. Open `/models` and pick a provider, model and supported reasoning effort.
   Use `Ctrl+R` to cycle the reasoning effort from the prompt.

Run `morpheus --check-keyring` to check credential storage. API keys can be
re-entered from `/providers`. If you are using an external harness, its API
access and model choices come from that harness.

## Configure fallbacks

Open `/router` and use the tab for the task you want to configure.

| Tab | What it controls |
| --- | --- |
| **Fallback Auto** | The order of models used for automatic model selection and fallback. |
| **Fallback Prompt Corrector** | Models or ACP agents that correct the draft from the prompt controls. |
| **Fallback Issues** | Harness priority when issue delegation uses **Auto**. See [Set the Issues fallback chain](../issues.md#choose-a-fallback-chain-with-auto). |

## Find a setting

| Section | Contains |
| --- | --- |
| Automation | Summarization models, tool hooks and termination checks. ONNX builds add decision-model settings. |
| Models & caching | OpenAI and Anthropic cache retention and the effective context budget. |
| Environment | External editor, skill directories and language servers. |
| Integrations | GitHub and Issues delegation, MCP servers, ACP agents, custom providers, and OpenCode and Kilo transport switches. |
| General | Telemetry controls. |
| WhatsApp | Self-chat, allowlists and reply pacing. |
| TTS | Automatic generation, speaker and pace in builds with `speak`. |
| STT | Whisper, Silero VAD and dictation correction in builds with `listen`. |

## Change appearance, download models or use voice

Use `/themes`, `/background`, `/wallpaper`, `/spinner` or `/bell` to change
the saved appearance and feedback settings. `Ctrl+C` toggles conceal mode for
the current run.

Open `/download` to install local bundles supported by your build:
text-to-speech with `speak`, speech-to-text with `listen`, decision models
with `onnx`, and embeddings with `embed`.

- **Speak responses.** With `speak`, use `/voice` to toggle automatic speech
  or **Speak** on a finished answer for playback on demand. Set the speaker
  and pace under **TTS**. See the [voice guide](../../voice/README.md).
- **Dictate a prompt.** With `listen`, install a speech-to-text bundle in
  `/download`. Press `Alt+V` or click the microphone to start or stop
  transcription. Edit the transcribed draft and submit it when ready.
  Open **STT** in Settings to configure the [recognizer](../setup.md#stt-listen-builds-only).

If you build Morpheus from source, see
[Speech features in source builds](../install.md#speech-features-in-source-builds)
for the required daemon binaries.
