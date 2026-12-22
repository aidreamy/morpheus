# Configure the desktop

[Desktop GUI](../gui.md)

Open `/settings` or choose **Settings** from the `F10` menu. Use **Search
settings** to find a control by name. The TUI and GUI share the stored
configuration. See the [setup reference](../setup.md) for the fields in
`setup.json`.

## Connect a provider and select a model

1. Open `/providers`, select a provider and enter its key.
2. For a provider outside the built-in list, add it in **Integrations** →
   **Custom providers** with a name, base URL and `openai-compatible`
   family. Credentials are stored through the provider’s keyring setup.
3. Run `/models` from the chat or focused pane. The picker shows the model
   choices for that harness. The desktop `/router` manages model chains.
   Set the Issues harness fallback chain in the terminal
   [Fallback Issues tab](../issues.md#choose-a-fallback-chain-with-auto).

## Set up Issues

Open `/issues` from the prompt or the application menu. Scroll below the
dashboard and choose **Open Issues settings** to go to **Integrations**.
Configure the repository, GitHub account, approval policy, destination,
harness and mode there. The [Issues walkthrough](../issues.md) shows the
complete flow, including the desktop-only visible session destination.

## Choose a theme

Run `/themes`, type to filter, and select a theme. The choice is saved.
Click the mode avatar or press `Tab` to cycle the prompt mode. Search is
also available in the harness picker, in agent and Manager pickers, and in
external model pickers that list available choices.

## Download speech models and use voice

Open `/download` or choose **Download** in the application menu. A build with
`speak` lists text-to-speech models, and a build with `listen` lists
speech-to-text models. Select a bundle to install it. The download screen
shows progress and marks installed bundles.

- **Speak responses.** In a `speak` build, use `/voice` to toggle automatic
  speech or `Ctrl+Shift+Y` to play the latest answer. Playback controls live
  in the transcript. Set the speaker and speed in **Voice**. See the
  [voice guide](../../voice/README.md).
- **Dictate a prompt.** In a `listen` build, install a speech-to-text bundle
  and click the microphone beside Send to start or stop recording. The
  transcription appears in the draft. Submit it when ready.
  Open **Dictation** in Settings to configure the [recognizer](../setup.md#stt-listen-builds-only).

Build the [speech daemons](../install.md#speech-features-in-source-builds)
with the same Cargo profile as the desktop app.
