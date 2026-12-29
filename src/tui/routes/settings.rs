//! Settings router - a selectable list of configuration categories.
//!
//! Unlike the other flat-list routers (`tools`, `add_provider`), each option
//! carries an explanatory description rendered directly above it, telling
//! the user what the setting controls.
//!
//! Narrow terminals wrap those descriptions word-wise onto following rows
//! instead of clipping them at the right edge.
//!
//! The hook entries own sub-lists: while hooks are enabled every configured
//! hook plus an "Add hook" action appears below its category; disabling
//! hooks hides the sub-lists entirely. Activating a hook opens the shared
//! [`crate::ui::dialogs::DialogType::HookInput`] registration box.

use std::borrow::Cow;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use unicode_width::UnicodeWidthStr;

use morpheus_tui::core::types::MouseEvent;

use crate::theme::{Theme, rgba_color};
use crate::ui::dialogs::Allowlist;
use crate::util::draw::{
    SECTION_ITEM_INDENT, SECTION_PAD, TRASH_W, draw_section_bottom, draw_section_top,
    draw_section_walls, draw_trash, setting_switch, trash_hit, truncate, wrap_words,
};
use crate::util::list_selection::ListSelection;
use morpheus::setup::{HookEntry, Setup, WhatsAppEntry};

use morpheus::setup::speech::SpeechSetting;
#[cfg(feature = "listen")]
use morpheus::setup::stt::SttSetting;

pub(crate) use morpheus::setup::settings::{
    POST_TOOL_USE_EVENT, PRE_TOOL_USE_EVENT, hook_entries, validate_acp_agent,
    validate_custom_provider, validate_hook,
};

/// Maximum characters of a hook command shown in list rows.
const COMMAND_PREVIEW_LEN: usize = 34;

const BOX_PAD: usize = SECTION_PAD as usize;

/// Reorder/remove controls drawn on summarizer-model rows. Render and the
/// mouse hit zones must agree on this width.
const SUMMARIZER_CONTROLS: &str = "[ ↑ ] [ ↓ ] [ × ]";
// Catalog

/// One top-level entry of the Settings list. `id` keys dialogs and tests;
/// `label` is the option name; `description` explains what the setting
/// controls; `kind` drives BOTH rendering and activation.
struct SettingsItem {
    id: &'static str,
    label: &'static str,
    description: &'static str,
    kind: SettingKind,
}

/// What an item renders as and does on activation. Keeping the behaviour in
/// the catalog means adding a setting is ONE struct literal - never edits
/// scattered across render, enable-check and activation dispatch.
#[derive(PartialEq, Eq)]
enum SettingKind {
    /// Hook category: a toggle plus (while enabled) the event's hook list.
    HookList(&'static str),
    /// Fallback-model list with its Add/edit sub-rows.
    ModelList,
    /// Registered MCP servers with their Add action.
    ServerList,
    /// User-registered ACP harnesses with their Add action.
    AcpAgentList,
    /// User-registered custom LLM providers (endpoint URL + API family)
    /// with their Add action.
    ProviderList,
    /// Configured remote stations with their Add action.
    StationList,
    /// Boolean switch flipped in place on activation.
    Switch(SwitchAction),
    /// Opens a dialog. Most rows display the current value.
    Choice(ChoiceInput),
}

#[derive(PartialEq, Eq)]
enum SwitchAction {
    GitHubAlwaysAsk,
    /// Flip `setup.lsp`; the caller resyncs the harness's process-wide flag.
    Lsp,
    /// Flip telemetry consent; effective on the next launch.
    Telemetry,
    /// Flip the item's own persisted field and report
    /// [`SettingsAction::ToggleSaved`].
    Persist,
    /// Flip `setup.effective_context` (full window vs reduced budget).
    EffectiveContext,
    /// Flip `setup.whatsapp.self_chat`, the default-on origin of the
    /// WhatsApp allowlist.
    WhatsAppSelfChat,
    /// Flip `setup.whatsapp.humanize`, the simulated-typing default for
    /// chats that have not chosen with `/human`.
    WhatsAppHumanize,
    /// Flip `setup.tts.auto_generate` (automatic generation at the end of
    /// a turn); the caller also syncs the app's `SpeechState`.
    VoiceAuto,
    #[cfg(feature = "listen")]
    CorrectDictation,
    #[cfg(feature = "listen")]
    NoiseFilter,
    /// Flip `setup.native_transport.opencode` between native (empty) and
    /// forced ACP (`"acp"`). Effective on the next launch.
    OpenCodeNativeTransport,
    /// Flip `setup.native_transport.kilo` between native (empty) and
    /// forced ACP (`"acp"`). Effective on the next launch.
    KiloNativeTransport,
}

#[derive(PartialEq, Eq)]
enum ChoiceInput {
    /// Global station used when a new session starts.
    DefaultStation,
    Issues(morpheus::github::issues::routing::Setting),
    /// Cache-duration input keyed by the Settings-item id
    /// ("anthropic_cache_ttl" / "openai_cache_retention").
    Cache(&'static str),
    /// Editor-command input (the file explorer launches it).
    Editor,
    GitHubRepository,
    GitHubAccount,
    /// Skill-directories input (`setup.skills.dirs`).
    Skills,
    /// Comma-separated WhatsApp allowlist (`setup.whatsapp.contacts` /
    /// `setup.whatsapp.groups`).
    Allowlist(Allowlist),
    /// Searchable voice picker: language + model + speaker in one list
    /// (`setup.tts.speaker` and `setup.tts.language` are applied
    /// together).
    VoicePicker,
    /// Editable speech engine setting.
    Speech(SpeechSetting),
    /// Decision checkpoint picker for the termination checkup.
    #[cfg(feature = "onnx")]
    CheckupModel,
    /// Checkup min-confidence input (`setup.decision.termination
    /// .min_confidence`), a 0–1 float.
    #[cfg(feature = "onnx")]
    CheckupMinConfidence,
}

/// A bordered group of related settings. Sections order from most-touched
/// (per-session knobs) to rarely-changed infrastructure.
struct SettingsSection {
    title: &'static str,
    items: &'static [SettingsItem],
}

const AUTOMATION: SettingsSection = SettingsSection {
    title: "Automation",
    items: &[
        SettingsItem {
            id: "summarization_models",
            label: "Summarization models",
            description: "Fallback models used for context summarization",
            kind: SettingKind::ModelList,
        },
        SettingsItem {
            id: "hooks",
            label: "PreToolUse hooks",
            description: "Shell commands run before every tool call",
            kind: SettingKind::HookList(PRE_TOOL_USE_EVENT),
        },
        SettingsItem {
            id: "post_tool_use_hooks",
            label: "PostToolUse hooks",
            description: "Shell commands run after every successful tool call",
            kind: SettingKind::HookList(POST_TOOL_USE_EVENT),
        },
        // The termination checkup only exists in binaries with the ONNX
        // runtime: no runtime in the build, no item in the TUI - the same
        // pattern the `embed` feature uses.
        #[cfg(feature = "onnx")]
        SettingsItem {
            id: "checkup_termination",
            label: "Termination checkup",
            description: "A local model reviews ambiguous loop stops and may resume the agent (local inference per turn)",
            kind: SettingKind::Switch(SwitchAction::Persist),
        },
        // The audit's resident model: which checkpoint the loader picks at
        // harness assembly. Custom checkpoints stay in setup.json.
        #[cfg(feature = "onnx")]
        SettingsItem {
            id: "checkup_model",
            label: "Decision model",
            description: "Decision checkpoint used for the termination checkup",
            kind: SettingKind::Choice(ChoiceInput::CheckupModel),
        },
        // The confidence floor: how sure a "not finished" verdict must be
        // before it can veto the loop's end.
        #[cfg(feature = "onnx")]
        SettingsItem {
            id: "checkup_min_confidence",
            label: "Checkup min confidence",
            description: "Confidence floor for a veto: 0 always continues, 1 never does (default 75%)",
            kind: SettingKind::Choice(ChoiceInput::CheckupMinConfidence),
        },
    ],
};

// Text-to-speech (`setup.json` → `tts`). Gated like the ONNX checkup items:
// without the `speak` feature there is no engine behind these values, so the
// rows do not exist in that build.
#[cfg(feature = "speak")]
const TTS: SettingsSection = SettingsSection {
    title: "TTS",
    items: &[
        SettingsItem {
            id: "tts_auto_generate",
            label: "Auto-generate",
            description: "Generate audio for every final answer automatically (off: only on demand)",
            kind: SettingKind::Switch(SwitchAction::VoiceAuto),
        },
        SettingsItem {
            id: "tts_speaker",
            label: "Speaker",
            description: "Search by language, model or voice name; selects the speaker too",
            kind: SettingKind::Choice(ChoiceInput::VoicePicker),
        },
        speech_item(SpeechSetting::TtsPace),
        speech_item(SpeechSetting::TtsThreads),
        speech_item(SpeechSetting::TtsIdleTimeout),
    ],
};

#[cfg(feature = "listen")]
const STT: SettingsSection = SettingsSection {
    title: "STT",
    items: &[
        SettingsItem {
            id: "stt_correct_transcript",
            label: "Correct dictation",
            description: "Use the prompt corrector for recognized speech. Keep the original on failure.",
            kind: SettingKind::Switch(SwitchAction::CorrectDictation),
        },
        SettingsItem {
            id: "stt_noise_filter",
            label: "Noise filter",
            description: morpheus::setup::stt::NOISE_FILTER_HINT,
            kind: SettingKind::Switch(SwitchAction::NoiseFilter),
        },
        stt_item(SttSetting::ModelDir),
        stt_item(SttSetting::Language),
        stt_item(SttSetting::Precision),
        stt_item(SttSetting::VadModel),
        stt_item(SttSetting::NumThreads),
        stt_item(SttSetting::IdleTimeout),
    ],
};

#[cfg(feature = "listen")]
const fn stt_item(setting: SttSetting) -> SettingsItem {
    speech_item(SpeechSetting::Stt(setting))
}

#[cfg(any(feature = "speak", feature = "listen"))]
const fn speech_item(setting: SpeechSetting) -> SettingsItem {
    SettingsItem {
        id: setting.key(),
        label: setting.label(),
        description: setting.hint(),
        kind: SettingKind::Choice(ChoiceInput::Speech(setting)),
    }
}

const MODELS_AND_CACHING: SettingsSection = SettingsSection {
    title: "Models & caching",
    items: &[
        SettingsItem {
            id: "anthropic_cache_ttl",
            label: "Anthropic cache TTL",
            description: "Prompt-cache lifetime for Anthropic (1h writes cost 2×)",
            kind: SettingKind::Choice(ChoiceInput::Cache("anthropic_cache_ttl")),
        },
        SettingsItem {
            id: "openai_cache_retention",
            label: "OpenAI cache retention",
            description: "How long OpenAI may keep your prompt cache",
            kind: SettingKind::Choice(ChoiceInput::Cache("openai_cache_retention")),
        },
        SettingsItem {
            id: "effective_context",
            label: "Effective context",
            description: "Use the reduced sweet-spot budget instead of the full model window",
            kind: SettingKind::Switch(SwitchAction::EffectiveContext),
        },
    ],
};

const ENVIRONMENT: SettingsSection = SettingsSection {
    title: "Environment",
    items: &[
        SettingsItem {
            id: "editor",
            label: "Editor",
            description: "Terminal editor opened by the file explorer (Ctrl+F)",
            kind: SettingKind::Choice(ChoiceInput::Editor),
        },
        SettingsItem {
            id: "skill_dirs",
            label: "Skill directories",
            description: "Where the skills_* tools look for SKILL.md packs",
            kind: SettingKind::Choice(ChoiceInput::Skills),
        },
        SettingsItem {
            id: "lsp",
            label: "Language servers",
            description: "Language servers powering diagnostics, hover and symbols",
            kind: SettingKind::Switch(SwitchAction::Lsp),
        },
    ],
};

// External capability sources (stdio/HTTP tool servers and ACP agent
// harnesses today; plugins and similar integrations would land here).
// Kept semantically separate from Environment (local workspace tooling) so
// future items have a home.
const INTEGRATIONS: SettingsSection = SettingsSection {
    title: "Integrations",
    items: &[
        SettingsItem {
            id: "github_repository",
            label: "GitHub repository",
            description: "Repository for /issues. Leave blank to use this project's GitHub origin",
            kind: SettingKind::Choice(ChoiceInput::GitHubRepository),
        },
        SettingsItem {
            id: "github_account",
            label: "GitHub account",
            description: "GitHub credentials for /issues. Stored in the OS keyring",
            kind: SettingKind::Choice(ChoiceInput::GitHubAccount),
        },
        SettingsItem {
            id: "github_approval",
            label: "Always ask for GitHub approval",
            description: "Require approval for every GitHub report. Turn off to use the allowlist",
            kind: SettingKind::Switch(SwitchAction::GitHubAlwaysAsk),
        },
        SettingsItem {
            id: "issues_destination",
            label: "Issues destination",
            description: "Where to send reports from /issues",
            kind: SettingKind::Choice(ChoiceInput::Issues(
                morpheus::github::issues::routing::Setting::Destination,
            )),
        },
        SettingsItem {
            id: "issues_harness",
            label: "Issues harness",
            description: "Choose the harness for new sessions, agent panes or background agents",
            kind: SettingKind::Choice(ChoiceInput::Issues(
                morpheus::github::issues::routing::Setting::Harness,
            )),
        },
        SettingsItem {
            id: "issues_mode",
            label: "Issues mode",
            description: "Permission mode for new issue sessions, panes and background agents",
            kind: SettingKind::Choice(ChoiceInput::Issues(
                morpheus::github::issues::routing::Setting::Mode,
            )),
        },
        SettingsItem {
            id: "mcp",
            label: "MCP servers",
            description: "External tool servers connected over stdio or HTTP",
            kind: SettingKind::ServerList,
        },
        SettingsItem {
            id: "acp_agents",
            label: "ACP agents",
            description: "Custom sub-agent harnesses launched over the Agent Client Protocol",
            kind: SettingKind::AcpAgentList,
        },
        SettingsItem {
            id: "custom_providers",
            label: "Custom providers",
            description: "OpenAI-compatible LLM endpoints registered by URL and API family",
            kind: SettingKind::ProviderList,
        },
        SettingsItem {
            id: "opencode_native_transport",
            label: "OpenCode native transport",
            description: "Use OpenCode's native server instead of the ACP transport (restart required)",
            kind: SettingKind::Switch(SwitchAction::OpenCodeNativeTransport),
        },
        SettingsItem {
            id: "kilo_native_transport",
            label: "Kilo native transport",
            description: "Use Kilo's native server instead of the ACP transport (restart required)",
            kind: SettingKind::Switch(SwitchAction::KiloNativeTransport),
        },
    ],
};

// The `morpheus whatsapp` channel's knobs, in one box because they all live
// under `setup.json` → `whatsapp`: who may reach the agent (the self-chat
// switch plus the two allowlists) and how replies are paced (the simulated
// typing default, which a chat's `/human` overrides).
const WHATSAPP: SettingsSection = SettingsSection {
    title: "WhatsApp",
    items: &[
        SettingsItem {
            id: "whatsapp_self_chat",
            label: "Self-chat",
            description: "Answer messages the account sends to its own chat; independent of the lists below (on by default)",
            kind: SettingKind::Switch(SwitchAction::WhatsAppSelfChat),
        },
        SettingsItem {
            id: "whatsapp_contacts",
            label: "Allowed contacts",
            description: "One-to-one contacts that may use the agent (comma-separated)",
            kind: SettingKind::Choice(ChoiceInput::Allowlist(Allowlist::WhatsAppContacts)),
        },
        SettingsItem {
            id: "whatsapp_groups",
            label: "Allowed groups",
            description: "Groups that may use the agent (comma-separated ids)",
            kind: SettingKind::Choice(ChoiceInput::Allowlist(Allowlist::WhatsAppGroups)),
        },
        // A fresh chat inherits this typing-indicator setting until it uses /human.
        SettingsItem {
            id: "whatsapp_humanize",
            label: "Humanized replies",
            description: "Show “typing…” while an agent works (/human overrides per chat)",
            kind: SettingKind::Switch(SwitchAction::WhatsAppHumanize),
        },
    ],
};

const SERVERS: SettingsSection = SettingsSection {
    title: "Servers",
    items: &[
        SettingsItem {
            id: "default_station",
            label: "Default station",
            description: "Server used when a new session starts (local or a configured remote station)",
            kind: SettingKind::Choice(ChoiceInput::DefaultStation),
        },
        SettingsItem {
            id: "remote_stations",
            label: "Remote stations",
            description: "Remote servers reachable over WSS; tokens stay in the OS keyring",
            kind: SettingKind::StationList,
        },
    ],
};

const GENERAL: SettingsSection = SettingsSection {
    title: "General",
    items: &[SettingsItem {
        id: "telemetry",
        label: "Telemetry",
        description: "Anonymous usage aggregates; disable here or with MORPHEUS_TELEMETRY=off. Applies next launch",
        kind: SettingKind::Switch(SwitchAction::Telemetry),
    }],
};

fn sections() -> &'static [SettingsSection] {
    &[
        AUTOMATION,
        #[cfg(feature = "speak")]
        TTS,
        #[cfg(feature = "listen")]
        STT,
        MODELS_AND_CACHING,
        SERVERS,
        ENVIRONMENT,
        INTEGRATIONS,
        WHATSAPP,
        GENERAL,
    ]
}

/// Flat catalog in display order: (global index, item). Row indices in
/// [`SettingsRow::Category`] and activation dispatch are these indexes.
fn all_items() -> impl Iterator<Item = (usize, &'static SettingsItem)> {
    sections()
        .iter()
        .flat_map(|section| section.items.iter())
        .enumerate()
}

/// Catalog item by flat display index (the `Category(row)` index).
fn item_at(index: usize) -> &'static SettingsItem {
    all_items()
        .find(|(i, _)| *i == index)
        .map(|(_, item)| item)
        .expect("category index within the catalog")
}

/// The configured speaker as the picker names it (`pf_dora · Portuguese
/// (Brazil) · Kokoro v1.0`); the raw id when the bundle is not one of the
/// published catalogs.
#[cfg(feature = "speak")]
fn voice_summary(voice: &morpheus::setup::TtsConfig) -> String {
    let dir = morpheus::setup::voice::model_dir_path(&voice.model_dir);
    morpheus::speak::voice_entry(&dir, voice.speaker)
        .map(|entry| {
            format!(
                "{} · {} · {}",
                entry.name, entry.language_label, entry.bundle_label
            )
        })
        .unwrap_or_else(|| format!("speaker {}", voice.speaker))
}

/// The current value of a CHOICE setting (rendered in place of the ✔/✗
/// switch symbol), or `None` for plain switches.
fn choice_value(item: &SettingsItem, setup: &Setup) -> Option<String> {
    if let SettingKind::Choice(ChoiceInput::Speech(setting)) = item.kind {
        return Some(truncate(&setting.summary(setup), COMMAND_PREVIEW_LEN));
    }
    if matches!(item.kind, SettingKind::Choice(ChoiceInput::DefaultStation)) {
        return Some(
            setup
                .stations
                .rows()
                .find(|row| row.id == setup.stations.default)
                .map_or_else(|| setup.stations.default.clone(), |row| row.label),
        );
    }
    cache_choice_value(item.id, setup)
}

fn cache_choice_value(id: &str, setup: &Setup) -> Option<String> {
    match id {
        "summarization_models" => Some(if setup.routing.summarization_models.is_empty() {
            "same as agent".into()
        } else {
            format!("{} configured", setup.routing.summarization_models.len())
        }),
        "anthropic_cache_ttl" => Some(morpheus::setup::format_cache_duration(
            setup.cache.anthropic_ttl_min,
        )),
        "openai_cache_retention" => Some(morpheus::setup::format_cache_duration(
            setup.cache.openai_retention_min,
        )),
        "issues_destination" => Some(setup.github.delegation.destination.label().into()),
        "issues_harness" => Some(setup.github.delegation.harness_value()),
        "issues_mode" => Some(
            morpheus::github::issues::routing::Setting::Mode
                .current(&setup.github.delegation)
                .label(),
        ),
        "github_repository" => Some(if setup.github.repository.is_empty() {
            "Project origin".into()
        } else {
            setup.github.repository.clone()
        }),
        "github_account" => Some(if morpheus::github::oauth::sign_in_available() {
            "Login or token".into()
        } else {
            "Access token".into()
        }),
        "editor" => Some(if setup.editor.trim().is_empty() {
            "auto (nvim › vim › nano)".into()
        } else {
            truncate(setup.editor.trim(), COMMAND_PREVIEW_LEN)
        }),
        "skill_dirs" => Some(if setup.skills.dirs.is_empty() {
            "~/.skills".into()
        } else {
            truncate(&setup.skills.dirs.join(":"), COMMAND_PREVIEW_LEN * 2)
        }),
        // The allowlists can grow long, so the row carries the count of
        // allowed origins instead of a truncated list.
        "whatsapp_contacts" => Some(allowlist_summary(&setup.whatsapp.contacts)),
        "whatsapp_groups" => Some(allowlist_summary(&setup.whatsapp.groups)),
        #[cfg(feature = "onnx")]
        // The row renders "label: value" instead of the ✔/✗ switch, so the
        // value carries BOTH the audit state and the checkpoint identity.
        "checkup_termination" => Some(if !setup.decision.termination.enabled {
            "off".into()
        } else {
            format!(
                "on · {}",
                truncate(setup.decision.model.kind_name(), COMMAND_PREVIEW_LEN)
            )
        }),
        #[cfg(feature = "onnx")]
        "checkup_model" => Some(setup.decision.model.kind_name().to_string()),
        #[cfg(feature = "onnx")]
        "checkup_min_confidence" => Some(format!(
            "{:.0}%",
            setup.decision.termination.min_confidence * 100.0
        )),
        #[cfg(feature = "speak")]
        "tts_speaker" => Some(voice_summary(&setup.tts)),
        _ => None,
    }
}

/// Each hook category owns its own switch, so toggling one never leaks
/// into the other event.
fn is_enabled(item: &SettingsItem, setup: &Setup) -> bool {
    match item.kind {
        SettingKind::Switch(SwitchAction::GitHubAlwaysAsk) => {
            setup.github.approval_mode == morpheus::setup::GitHubApprovalMode::AlwaysAsk
        }
        SettingKind::HookList(event) => setup.hooks.is_event_enabled(event),
        SettingKind::Switch(SwitchAction::Lsp) => setup.lsp,
        SettingKind::Switch(SwitchAction::Telemetry) => setup.telemetry,
        #[cfg(feature = "onnx")]
        // The checkup renders as a choice ("off" / "on · checkpoint") but
        // its ON/OFF state is the switch itself.
        SettingKind::Switch(SwitchAction::Persist) => setup.decision.termination.enabled,
        SettingKind::Switch(SwitchAction::EffectiveContext) => setup.effective_context,
        SettingKind::Switch(SwitchAction::WhatsAppSelfChat) => setup.whatsapp.self_chat,
        SettingKind::Switch(SwitchAction::WhatsAppHumanize) => setup.whatsapp.humanize,
        SettingKind::Switch(SwitchAction::VoiceAuto) => setup.tts.auto_generate,
        #[cfg(feature = "listen")]
        SettingKind::Switch(SwitchAction::CorrectDictation) => setup.stt.correct_transcript,
        #[cfg(feature = "listen")]
        SettingKind::Switch(SwitchAction::NoiseFilter) => setup.stt.noise_filter,
        SettingKind::Switch(SwitchAction::OpenCodeNativeTransport) => {
            !setup.native_transport.overrides().opencode_acp
        }
        SettingKind::Switch(SwitchAction::KiloNativeTransport) => {
            !setup.native_transport.overrides().kilo_acp
        }
        _ => false,
    }
}

/// Entries of a `setup.json` → `whatsapp` allowlist.
fn whatsapp_entries(setup: &Setup, list: Allowlist) -> &[WhatsAppEntry] {
    match list {
        Allowlist::WhatsAppContacts => &setup.whatsapp.contacts,
        Allowlist::WhatsAppGroups => &setup.whatsapp.groups,
        Allowlist::GitHub => unreachable!(),
    }
}

fn allowlist_len(setup: &Setup, list: Allowlist) -> usize {
    match list {
        Allowlist::GitHub => setup.github.allowlist.len(),
        _ => whatsapp_entries(setup, list).len(),
    }
}

fn allowlist_entry(
    setup: &Setup,
    list: Allowlist,
    index: usize,
) -> Option<(Cow<'_, str>, Option<bool>)> {
    match list {
        Allowlist::GitHub => Some((setup.github.allowlist.get(index)?.to_string().into(), None)),
        _ => {
            let entry = whatsapp_entries(setup, list).get(index)?;
            Some((entry.id.as_str().into(), Some(entry.enabled)))
        }
    }
}

fn add_allowlist_label(list: Allowlist) -> &'static str {
    match list {
        Allowlist::GitHub => "+ Add GitHub identity",
        Allowlist::WhatsAppContacts => "+ Add contact",
        Allowlist::WhatsAppGroups => "+ Add group",
    }
}

/// Value row text for a `setup.json` → `whatsapp` allowlist: "allowed"
/// counts only the entries that actually grant access, with the disabled
/// ones called out so a toggled-off item is never mistaken for a removal.
fn allowlist_summary(entries: &[WhatsAppEntry]) -> String {
    let allowed = entries.iter().filter(|entry| entry.enabled).count();
    let disabled = entries.len() - allowed;
    match (allowed, disabled) {
        (0, 0) => "none".into(),
        (1, 0) => "1 allowed".into(),
        (allowed, 0) => format!("{allowed} allowed"),
        (1, 1) => "1 allowed, 1 disabled".into(),
        (allowed, 1) => format!("{allowed} allowed, 1 disabled"),
        (1, disabled) => format!("1 allowed, {disabled} disabled"),
        (allowed, disabled) => format!("{allowed} allowed, {disabled} disabled"),
    }
}

/// List label for a hook: friendly name, falling back to the command like the
/// engine's own `display_name`.
fn hook_display_name(entry: &HookEntry) -> String {
    if entry.name.is_empty() {
        truncate(&entry.command, COMMAND_PREVIEW_LEN)
    } else {
        entry.name.clone()
    }
}

// Screen model

/// A selectable row of the Settings screen. Sub-rows exist only while their
/// category is enabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsRow {
    SummarizationModel(usize),
    AddSummarizationModel,
    /// Top-level setting (index into the flat catalog `all_items()`).
    Category(usize),
    /// Configured hook of one event.
    Hook {
        event: &'static str,
        index: usize,
    },
    /// Create a new hook for one event.
    AddHook {
        event: &'static str,
    },
    /// Registered MCP server (index into `setup.mcp.servers`).
    McpServer(usize),
    /// Register a new MCP server.
    AddMcpServer,
    /// User-registered ACP harness (index into `setup.acp_agents`).
    AcpAgent(usize),
    /// Register a new ACP harness.
    AddAcpAgent,
    /// User-registered custom LLM provider (index into
    /// `setup.custom_providers`).
    Provider(usize),
    /// Register a new custom provider.
    AddProvider,
    /// Remote station profile (index into `setup.stations.remote`).
    Station(usize),
    /// Register a new remote station.
    AddStation,
    /// One entry in a Settings allowlist.
    AllowlistEntry {
        list: Allowlist,
        index: usize,
    },
    /// Open the add-entry dialog for the list.
    AddAllowlistEntry {
        list: Allowlist,
    },
}

/// Every rendered line with its vertical offset from the content top.
/// Render and mouse hit-testing both consume this, so they cannot drift.
struct LayoutLine {
    y: u16,
    line: Line,
}

enum Line {
    SummarizationModel(usize),
    AddSummarizationModel,
    Title,
    /// Section contour: the opening `╭─ Title ───…` row or the closing
    /// `╰────…` row of one [`SettingsSection`]. Never selectable.
    SectionBorder {
        title: &'static str,
        /// `true` = opening border (carries the title), `false` = closing.
        top: bool,
    },
    Blank,
    /// One wrapped row of a section description; consecutive rows form a
    /// single logical description block.
    Description(String),
    Category {
        item: usize,
    },
    Hook {
        event: &'static str,
        hook: usize,
    },
    AddHook {
        event: &'static str,
    },
    McpServer {
        index: usize,
    },
    AddMcpServer,
    AcpAgent {
        index: usize,
    },
    AddAcpAgent,
    Provider {
        index: usize,
    },
    AddProvider,
    Station {
        index: usize,
    },
    AddStation,
    AllowlistEntry {
        list: Allowlist,
        index: usize,
    },
    AddAllowlistEntry {
        list: Allowlist,
    },
}

impl Line {
    /// Selectable rows in top-to-bottom order.
    fn row(&self) -> Option<SettingsRow> {
        match self {
            Line::SummarizationModel(index) => Some(SettingsRow::SummarizationModel(*index)),
            Line::AddSummarizationModel => Some(SettingsRow::AddSummarizationModel),
            Line::Category { item } => Some(SettingsRow::Category(*item)),
            Line::Hook { event, hook } => Some(SettingsRow::Hook {
                event,
                index: *hook,
            }),
            Line::AddHook { event } => Some(SettingsRow::AddHook { event }),
            Line::McpServer { index } => Some(SettingsRow::McpServer(*index)),
            Line::AddMcpServer => Some(SettingsRow::AddMcpServer),
            Line::AcpAgent { index } => Some(SettingsRow::AcpAgent(*index)),
            Line::AddAcpAgent => Some(SettingsRow::AddAcpAgent),
            Line::Provider { index } => Some(SettingsRow::Provider(*index)),
            Line::AddProvider => Some(SettingsRow::AddProvider),
            Line::Station { index } => Some(SettingsRow::Station(*index)),
            Line::AddStation => Some(SettingsRow::AddStation),
            Line::AllowlistEntry { list, index } => Some(SettingsRow::AllowlistEntry {
                list: *list,
                index: *index,
            }),
            Line::AddAllowlistEntry { list } => {
                Some(SettingsRow::AddAllowlistEntry { list: *list })
            }
            Line::Title | Line::SectionBorder { .. } | Line::Blank | Line::Description(_) => None,
        }
    }
}

/// Builds the vertical layout for a `width`-column terminal. Description
/// lines wrap (word-aligned) into consecutive rows at that width, so content
/// height, scroll offset and mouse hit-testing all see the same multi-row
/// blocks. Callers that only need the selection order pass `u16::MAX`, which
/// keeps every description on a single row.
fn build_layout(setup: &Setup, width: u16) -> Vec<LayoutLine> {
    // Descriptions wrap inside the box's inner width, leaving room for the
    // contour padding on both sides (the `u16::MAX` selection-order call
    // keeps single rows either way).
    let inner_width = width.saturating_sub(2 * BOX_PAD as u16) as usize;
    let mut lines = Vec::new();
    let mut y = 0u16;
    lines.push(LayoutLine {
        y,
        line: Line::Title,
    });
    y += 1;
    // `SettingsRow::Category` indices are the item's position in the flat
    // display order - the same enumeration `all_items()` produces.
    let mut item_index = 0usize;
    let section_count = sections().len();
    for (section_index, section) in sections().iter().enumerate() {
        lines.push(LayoutLine {
            y,
            line: Line::SectionBorder {
                title: section.title,
                top: true,
            },
        });
        y += 1;
        for (item_pos, item) in section.items.iter().enumerate() {
            let index = item_index;
            item_index += 1;
            // Breathing room between siblings inside the box (not before
            // the first, which sits right under the opening border).
            if item_pos > 0 {
                lines.push(LayoutLine {
                    y,
                    line: Line::Blank,
                });
                y += 1;
            }
            for text in wrap_words(item.description, inner_width) {
                lines.push(LayoutLine {
                    y,
                    line: Line::Description(text),
                });
                y += 1;
            }
            lines.push(LayoutLine {
                y,
                line: Line::Category { item: index },
            });
            y += 1;
            match item.kind {
                SettingKind::ModelList => {
                    for index in 0..setup.routing.summarization_models.len() {
                        lines.push(LayoutLine {
                            y,
                            line: Line::SummarizationModel(index),
                        });
                        y += 1;
                    }
                    lines.push(LayoutLine {
                        y,
                        line: Line::AddSummarizationModel,
                    });
                    y += 1;
                }
                SettingKind::HookList(event) if is_enabled(item, setup) => {
                    // The hook sub-list exists only while its category is
                    // enabled.
                    lines.push(LayoutLine {
                        y,
                        line: Line::Blank,
                    }); // breathing room
                    y += 1;
                    for hook in 0..hook_entries(setup, event).len() {
                        lines.push(LayoutLine {
                            y,
                            line: Line::Hook { event, hook },
                        });
                        y += 1;
                    }
                    // The add action reads as the last entry of the hook list.
                    lines.push(LayoutLine {
                        y,
                        line: Line::AddHook { event },
                    });
                    y += 1;
                }
                SettingKind::HookList(_) => {}
                // Always visible, like an enabled hook list: one toggle row
                // per registered server plus the Add action.
                SettingKind::ServerList => {
                    for index in 0..setup.mcp.servers.len() {
                        lines.push(LayoutLine {
                            y,
                            line: Line::McpServer { index },
                        });
                        y += 1;
                    }
                    lines.push(LayoutLine {
                        y,
                        line: Line::AddMcpServer,
                    });
                    y += 1;
                }
                // Same always-visible shape: one row per user-registered
                // ACP harness plus the Add action.
                SettingKind::AcpAgentList => {
                    for index in 0..setup.acp_agents.len() {
                        lines.push(LayoutLine {
                            y,
                            line: Line::AcpAgent { index },
                        });
                        y += 1;
                    }
                    lines.push(LayoutLine {
                        y,
                        line: Line::AddAcpAgent,
                    });
                    y += 1;
                }
                // Same always-visible shape: one row per user-registered
                // custom provider plus the Add action.
                SettingKind::ProviderList => {
                    for index in 0..setup.custom_providers.len() {
                        lines.push(LayoutLine {
                            y,
                            line: Line::Provider { index },
                        });
                        y += 1;
                    }
                    lines.push(LayoutLine {
                        y,
                        line: Line::AddProvider,
                    });
                    y += 1;
                }
                SettingKind::StationList => {
                    for index in 0..setup.stations.remote.len() {
                        lines.push(LayoutLine {
                            y,
                            line: Line::Station { index },
                        });
                        y += 1;
                    }
                    lines.push(LayoutLine {
                        y,
                        line: Line::AddStation,
                    });
                    y += 1;
                }
                _ => {}
            }
            let allowlist = match item.kind {
                SettingKind::Choice(ChoiceInput::Allowlist(list)) => Some(list),
                SettingKind::Switch(SwitchAction::GitHubAlwaysAsk) if !is_enabled(item, setup) => {
                    Some(Allowlist::GitHub)
                }
                _ => None,
            };
            if let Some(list) = allowlist {
                for index in 0..allowlist_len(setup, list) {
                    lines.push(LayoutLine {
                        y,
                        line: Line::AllowlistEntry { list, index },
                    });
                    y += 1;
                }
                lines.push(LayoutLine {
                    y,
                    line: Line::AddAllowlistEntry { list },
                });
                y += 1;
            }
        }
        lines.push(LayoutLine {
            y,
            line: Line::SectionBorder {
                title: section.title,
                top: false,
            },
        });
        y += 1;
        // One blank between boxes; none after the last (it would only
        // inflate content_height and skew the vertical centering).
        if section_index + 1 < section_count {
            lines.push(LayoutLine {
                y,
                line: Line::Blank,
            });
            y += 1;
        }
    }
    lines
}

/// One-line target preview for an MCP server row: `command args...` for
/// stdio, the URL for HTTP.
fn mcp_server_preview(entry: &morpheus::mcp::McpServerEntry) -> String {
    use morpheus::mcp::McpTransport;
    let target = match &entry.transport {
        McpTransport::Stdio(stdio) => {
            let mut parts = vec![stdio.command.clone()];
            parts.extend(stdio.args.iter().cloned());
            parts.join(" ")
        }
        McpTransport::Http(http) => http.url.clone(),
    };
    truncate(&target, COMMAND_PREVIEW_LEN)
}

/// One-line launch preview for an ACP agent row: the registered command.
fn acp_agent_preview(entry: &morpheus::setup::AcpAgentEntry) -> String {
    truncate(&entry.command, COMMAND_PREVIEW_LEN)
}

/// One-line target preview for a custom provider row: the endpoint's base
/// URL (the family lives in the form, not the list).
fn provider_preview(entry: &morpheus::setup::CustomProviderEntry) -> String {
    truncate(&entry.base_url, COMMAND_PREVIEW_LEN)
}

/// One-line endpoint preview for a remote station row.
fn station_preview(entry: &morpheus::setup::stations::RemoteStation) -> String {
    truncate(&entry.endpoint, COMMAND_PREVIEW_LEN)
}

pub(crate) fn selectable_rows(setup: &Setup) -> Vec<SettingsRow> {
    // Width-independent: only non-selectable description rows wrap, so the
    // selectable order (and every saved selection index) never changes with
    // the terminal width.
    build_layout(setup, u16::MAX)
        .iter()
        .filter_map(|l| l.line.row())
        .collect()
}

fn content_height(setup: &Setup, width: u16) -> u16 {
    build_layout(setup, width).len() as u16
}

/// What happened after the user activated a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsAction {
    OpenSummarizationModel {
        index: Option<usize>,
    },
    /// Persisted state changed; caller must `setup.save()`.
    ToggleSaved,
    /// The LSP switch flipped; caller must `setup.save()`, flip the harness's
    /// process-wide LSP flag, and resync the app's `lsp_available` state.
    LspToggled,
    /// Telemetry consent flipped; caller must `setup.save()`. The new consent
    /// takes effect when the facade is next resolved (app restart).
    TelemetryToggled,
    /// The auto-generation switch flipped; caller must `setup.save()` AND
    /// sync the app's `SpeechState` (the other persisted switches have no
    /// in-memory mirror).
    VoiceAutoToggled,
    /// Persist the STT change, then ask the daemon to reload on next activation.
    #[cfg(feature = "listen")]
    SttConfigChanged,
    /// Open the searchable voice picker (Settings → TTS).
    OpenVoicePicker,
    OpenSpeechInput(SpeechSetting),
    /// Open the registration box: blank when `index` is `None`.
    OpenHookForm {
        event: &'static str,
        index: Option<usize>,
    },
    /// The 🗑 glyph was clicked on an MCP server or ACP agent row; the
    /// caller removes the selected row's entry (keyring purge / registry
    /// re-publish included) and saves.
    RemoveSelected,
    /// An MCP server was enabled/disabled; caller must `setup.save()`.
    /// Takes effect on the next agent loop (the manager connects at boot).
    McpToggled,
    /// Open the MCP registration wizard (name → endpoint → timeout).
    OpenMcpForm,
    /// Open the ACP registration form: blank when `index` is `None`,
    /// prefilled with the entry for editing when `Some`.
    OpenAcpFormFor {
        index: Option<usize>,
    },
    /// Open the custom provider registration form: blank when `index` is
    /// `None`, prefilled with the entry for editing when `Some`.
    OpenProviderFormFor {
        index: Option<usize>,
    },
    /// Open the default-station picker (Settings → Servers).
    OpenDefaultStationPicker,
    /// Open the remote-station registration form: blank when `index` is
    /// `None`, prefilled with the entry for editing when `Some`.
    OpenStationFormFor {
        index: Option<usize>,
    },
    /// Open the cache-duration input box for `setting` (a Settings-item id:
    /// "anthropic_cache_ttl" / "openai_cache_retention").
    OpenCacheInput {
        setting: &'static str,
    },
    /// Open the editor-command input box (Settings → Editor; used by the
    /// Ctrl+F file explorer). Blank = auto-detect (nvim → vim → nano).
    OpenEditorInput,
    OpenGitHubRepositoryInput,
    OpenGitHubAccount,
    ToggleGitHubApproval,
    OpenIssuesSetting(morpheus::github::issues::routing::Setting),
    /// Open the skill-directories input box (Settings → Skill directories;
    /// setup.json `skills.dirs`). Blank = the `~/.skills` default.
    OpenSkillsInput,
    /// Open the empty add-entry dialog for the list.
    OpenAllowlistInput {
        list: Allowlist,
    },
    /// Open the checkup-model picker (`english` / `multilingual` /
    /// `typed-decisions`). Custom checkpoints stay setup.json-only.
    #[cfg(feature = "onnx")]
    OpenCheckupModelDialog,
    /// Open the checkup min-confidence input (a 0–1 float; the persisted
    /// value is clamped to that range).
    #[cfg(feature = "onnx")]
    OpenCheckupMinConfidenceInput,
}

/// Last-typed content of the MCP registration box
/// (`DialogType::McpForm`). Held by the `App` while no dialog is open so
/// an accidental close (Esc, click outside, any dismiss) never loses
/// what was already typed: reopening the form prefills from here. The
/// draft is cleared only when a save succeeds (Enter) - or when the user
/// erases the fields themselves, which simply re-syncs blanks into it.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct McpFormDraft {
    pub name: String,
    pub endpoint: String,
    pub timeout: String,
    /// The raw typed key (never persisted anywhere but the draft); masked
    /// in [`Debug`] like every other credential preview.
    pub api_key: String,
    /// Active field: 0 name · 1 endpoint · 2 timeout · 3 api key.
    pub field: usize,
    pub cursor_pos: usize,
}

impl std::fmt::Debug for McpFormDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpFormDraft")
            .field("name", &self.name)
            .field("endpoint", &self.endpoint)
            .field("timeout", &self.timeout)
            .field("api_key", &if self.api_key.is_empty() { "" } else { "…" })
            .field("field", &self.field)
            .field("cursor_pos", &self.cursor_pos)
            .finish()
    }
}

// View

pub struct SettingsView {
    pub selection: ListSelection,
}

impl SettingsView {
    pub(crate) fn select_issues_destination(&mut self, setup: &Setup) {
        if let Some(index) = selectable_rows(setup).iter().position(|row| {
            matches!(row, SettingsRow::Category(index) if item_at(*index).id == "issues_destination")
        }) {
            self.selection.selected_index = index;
        }
    }

    /// Shared by keyboard shortcuts and the inline mouse controls.
    pub fn change_summarizer(&mut self, setup: &mut Setup, operation: &str) -> bool {
        let rows = selectable_rows(setup);
        let Some(SettingsRow::SummarizationModel(index)) = rows.get(self.selection.selected_index)
        else {
            return false;
        };
        let index = *index;
        let list = &mut setup.routing.summarization_models;
        let next = match operation {
            "remove" => {
                list.remove(index);
                index.min(list.len().saturating_sub(1))
            }
            "up" if index > 0 => {
                list.swap(index, index - 1);
                index - 1
            }
            "down" if index + 1 < list.len() => {
                list.swap(index, index + 1);
                index + 1
            }
            _ => return false,
        };
        let rows = selectable_rows(setup);
        self.selection.selected_index = rows
            .iter()
            .position(|row| *row == SettingsRow::SummarizationModel(next))
            .or_else(|| {
                rows.iter()
                    .position(|row| *row == SettingsRow::AddSummarizationModel)
            })
            .unwrap_or(0);
        self.selection.clamp(rows.len());
        true
    }

    /// Scroll offset keeping the selected row visible while framing whole
    /// section blocks: the viewport pins the selected block's closing
    /// border (`╰…╯`) at the bottom edge, so scrolling slides the entire
    /// box up instead of cutting it in half. A block taller than the
    /// viewport falls back to pinning the selected row itself - the only
    /// way to keep it on screen.
    fn viewport_offset(&self, area: Rect, setup: &Setup) -> u16 {
        let layout = build_layout(setup, area.width);
        let selected = selectable_rows(setup)
            .get(self.selection.selected_index)
            .copied();
        let Some(sel_line) = layout
            .iter()
            .find(|line| line.line.row() == selected && selected.is_some())
        else {
            return 0;
        };
        // Rows the render can actually draw: content starts at `start_y`
        // (vertical centering when everything fits) and runs to the bottom.
        let start_y = content_start_y(area, setup);
        let window = area.bottom().saturating_sub(start_y).max(1);
        // The selected row's enclosing block: the last opening border at or
        // above it and the first closing border at or below it (the layout
        // always closes every box it opens).
        let mut top_y = 0u16;
        for line in &layout {
            if line.y > sel_line.y {
                break;
            }
            if let Line::SectionBorder { top: true, .. } = line.line {
                top_y = line.y;
            }
        }
        let bottom_y = layout
            .iter()
            .skip_while(|line| line.y < sel_line.y)
            .find(|line| matches!(line.line, Line::SectionBorder { top: false, .. }))
            .map_or(sel_line.y, |line| line.y);
        if bottom_y.saturating_sub(top_y) < window {
            // Whole block fits: pin its closing border to the last visible
            // row (0 while the content still fits without scrolling).
            bottom_y.saturating_sub(window - 1)
        } else {
            sel_line.y.saturating_sub(window - 1)
        }
    }

    pub fn activate_mouse(
        &mut self,
        mouse: &MouseEvent,
        area: Rect,
        setup: &mut Setup,
    ) -> Option<SettingsAction> {
        // The caller has already moved the selection onto the clicked row,
        // so the sub-row 🗑 glyph test runs against the selected row - the
        // same "selection first, then hit zone" contract the summarizer
        // controls below use.
        if matches!(
            selectable_rows(setup).get(self.selection.selected_index),
            Some(SettingsRow::McpServer(_))
                | Some(SettingsRow::AcpAgent(_))
                | Some(SettingsRow::Provider(_))
                | Some(SettingsRow::Station(_))
                | Some(SettingsRow::AllowlistEntry { .. })
        ) {
            let max_row_w = max_row_width(setup, area.width) as u16;
            let box_x = area.x + (area.width.saturating_sub(max_row_w)) / 2;
            let row_x = box_x + BOX_PAD as u16;
            if trash_hit(mouse.x, trash_x_for_row(box_x, max_row_w, row_x)) {
                return Some(SettingsAction::RemoveSelected);
            }
        }
        if matches!(
            selectable_rows(setup).get(self.selection.selected_index),
            Some(SettingsRow::SummarizationModel(_))
        ) {
            // Same geometry the render uses: controls hug the box's right
            // inner edge, so the hit zones stay under the drawn buttons.
            let max_row_w = max_row_width(setup, area.width) as u16;
            let row_x = area.x + (area.width.saturating_sub(max_row_w)) / 2 + BOX_PAD as u16;
            let controls = (row_x + max_row_w)
                .saturating_sub(2 * BOX_PAD as u16 + SUMMARIZER_CONTROLS.width() as u16)
                .max(row_x);
            if mouse.x >= controls {
                let operation = match mouse.x - controls {
                    0..=5 => "up",
                    6..=11 => "down",
                    _ => "remove",
                };
                return self
                    .change_summarizer(setup, operation)
                    .then_some(SettingsAction::ToggleSaved);
            }
        }
        self.activate_selected(setup)
    }
    pub const fn new() -> Self {
        Self {
            selection: ListSelection::new(),
        }
    }

    pub fn select_next(&mut self, visible_count: usize, setup: &Setup) {
        self.selection.set_visible_count(visible_count);
        self.selection.select_next(selectable_rows(setup).len());
    }

    pub fn select_prev(&mut self, visible_count: usize, setup: &Setup) {
        self.selection.set_visible_count(visible_count);
        self.selection.select_prev(selectable_rows(setup).len());
    }

    /// Activate the row under the selection.
    pub fn activate_selected(&mut self, setup: &mut Setup) -> Option<SettingsAction> {
        let rows = selectable_rows(setup);
        let idx = self
            .selection
            .selected_index
            .min(rows.len().saturating_sub(1));
        match rows.get(idx)? {
            SettingsRow::SummarizationModel(index) => {
                Some(SettingsAction::OpenSummarizationModel {
                    index: Some(*index),
                })
            }
            SettingsRow::AddSummarizationModel => {
                Some(SettingsAction::OpenSummarizationModel { index: None })
            }
            SettingsRow::Category(i) => {
                let item = all_items()
                    .find(|(index, _)| index == i)
                    .map(|(_, item)| item)
                    .expect("category index within the catalog");
                match &item.kind {
                    SettingKind::ModelList => {
                        return Some(SettingsAction::OpenSummarizationModel { index: None });
                    }
                    // Value rows open their own input box instead of
                    // toggling a switch - the value is a free-form user
                    // choice, not a hardcoded cycle.
                    SettingKind::Choice(ChoiceInput::Cache(setting)) => {
                        return Some(SettingsAction::OpenCacheInput { setting });
                    }
                    SettingKind::Choice(ChoiceInput::DefaultStation) => {
                        return Some(SettingsAction::OpenDefaultStationPicker);
                    }
                    SettingKind::Choice(ChoiceInput::Editor) => {
                        return Some(SettingsAction::OpenEditorInput);
                    }
                    SettingKind::Choice(ChoiceInput::Issues(setting)) => {
                        return Some(SettingsAction::OpenIssuesSetting(*setting));
                    }
                    SettingKind::Choice(ChoiceInput::GitHubRepository) => {
                        return Some(SettingsAction::OpenGitHubRepositoryInput);
                    }
                    SettingKind::Choice(ChoiceInput::GitHubAccount) => {
                        return Some(SettingsAction::OpenGitHubAccount);
                    }
                    SettingKind::Switch(SwitchAction::GitHubAlwaysAsk) => {
                        return Some(SettingsAction::ToggleGitHubApproval);
                    }
                    SettingKind::Choice(ChoiceInput::Skills) => {
                        return Some(SettingsAction::OpenSkillsInput);
                    }
                    SettingKind::Choice(ChoiceInput::Allowlist(list)) => {
                        return Some(SettingsAction::OpenAllowlistInput { list: *list });
                    }
                    SettingKind::Choice(ChoiceInput::VoicePicker) => {
                        return Some(SettingsAction::OpenVoicePicker);
                    }
                    SettingKind::Choice(ChoiceInput::Speech(setting)) => {
                        return Some(SettingsAction::OpenSpeechInput(*setting));
                    }
                    #[cfg(feature = "onnx")]
                    SettingKind::Choice(ChoiceInput::CheckupModel) => {
                        return Some(SettingsAction::OpenCheckupModelDialog);
                    }
                    #[cfg(feature = "onnx")]
                    SettingKind::Choice(ChoiceInput::CheckupMinConfidence) => {
                        return Some(SettingsAction::OpenCheckupMinConfidenceInput);
                    }
                    SettingKind::Switch(SwitchAction::Lsp) => {
                        setup.lsp = !setup.lsp;
                        self.selection.clamp(selectable_rows(setup).len());
                        return Some(SettingsAction::LspToggled);
                    }
                    // Telemetry consent: default-ON switch (opt-out,
                    // industry standard). The caller persists; the change
                    // takes effect on the next launch.
                    SettingKind::Switch(SwitchAction::Telemetry) => {
                        setup.telemetry = !setup.telemetry;
                        self.selection.clamp(selectable_rows(setup).len());
                        return Some(SettingsAction::TelemetryToggled);
                    }
                    SettingKind::Switch(SwitchAction::Persist) => {
                        setup.decision.termination.enabled = !setup.decision.termination.enabled;
                        self.selection.clamp(selectable_rows(setup).len());
                        return Some(SettingsAction::ToggleSaved);
                    }
                    SettingKind::Switch(SwitchAction::EffectiveContext) => {
                        setup.effective_context = !setup.effective_context;
                        self.selection.clamp(selectable_rows(setup).len());
                        return Some(SettingsAction::ToggleSaved);
                    }
                    SettingKind::Switch(SwitchAction::WhatsAppSelfChat) => {
                        setup.whatsapp.self_chat = !setup.whatsapp.self_chat;
                        self.selection.clamp(selectable_rows(setup).len());
                        return Some(SettingsAction::ToggleSaved);
                    }
                    SettingKind::Switch(SwitchAction::WhatsAppHumanize) => {
                        setup.whatsapp.humanize = !setup.whatsapp.humanize;
                        self.selection.clamp(selectable_rows(setup).len());
                        return Some(SettingsAction::ToggleSaved);
                    }
                    #[cfg(feature = "listen")]
                    SettingKind::Switch(SwitchAction::CorrectDictation) => {
                        setup.stt.correct_transcript = !setup.stt.correct_transcript;
                        return Some(SettingsAction::ToggleSaved);
                    }
                    #[cfg(feature = "listen")]
                    SettingKind::Switch(SwitchAction::NoiseFilter) => {
                        setup.stt.noise_filter = !setup.stt.noise_filter;
                        return Some(SettingsAction::SttConfigChanged);
                    }
                    SettingKind::Switch(SwitchAction::VoiceAuto) => {
                        setup.tts.toggle_auto_generate();
                        self.selection.clamp(selectable_rows(setup).len());
                        return Some(SettingsAction::VoiceAutoToggled);
                    }
                    SettingKind::Switch(SwitchAction::OpenCodeNativeTransport) => {
                        if setup.native_transport.overrides().opencode_acp {
                            setup.native_transport.opencode.clear();
                        } else {
                            setup.native_transport.opencode = "acp".to_string();
                        }
                        self.selection.clamp(selectable_rows(setup).len());
                        return Some(SettingsAction::ToggleSaved);
                    }
                    SettingKind::Switch(SwitchAction::KiloNativeTransport) => {
                        if setup.native_transport.overrides().kilo_acp {
                            setup.native_transport.kilo.clear();
                        } else {
                            setup.native_transport.kilo = "acp".to_string();
                        }
                        self.selection.clamp(selectable_rows(setup).len());
                        return Some(SettingsAction::ToggleSaved);
                    }
                    // Each hook category flips only its own event's switch.
                    SettingKind::HookList(event) => match *event {
                        PRE_TOOL_USE_EVENT => {
                            setup.hooks.pre_tool_use_enabled = !setup.hooks.pre_tool_use_enabled;
                        }
                        POST_TOOL_USE_EVENT => {
                            setup.hooks.post_tool_use_enabled = !setup.hooks.post_tool_use_enabled;
                        }
                        _ => {}
                    },
                    // The MCP category row itself just opens the wizard;
                    // toggling belongs to the individual server rows.
                    SettingKind::ServerList => {
                        return Some(SettingsAction::OpenMcpForm);
                    }
                    // Same contract as MCP: the category row opens the
                    // registration form; the sub-rows open their own edit.
                    SettingKind::AcpAgentList => {
                        return Some(SettingsAction::OpenAcpFormFor { index: None });
                    }
                    SettingKind::ProviderList => {
                        return Some(SettingsAction::OpenProviderFormFor { index: None });
                    }
                    SettingKind::StationList => {
                        return Some(SettingsAction::OpenStationFormFor { index: None });
                    }
                }
                self.selection.clamp(selectable_rows(setup).len());
                Some(SettingsAction::ToggleSaved)
            }
            SettingsRow::Hook { event, index } => Some(SettingsAction::OpenHookForm {
                event,
                index: Some(*index),
            }),
            SettingsRow::AddHook { event } => {
                Some(SettingsAction::OpenHookForm { event, index: None })
            }
            SettingsRow::McpServer(index) => {
                if let Some(server) = setup.mcp.servers.get_mut(*index) {
                    server.enabled = !server.enabled;
                }
                self.selection.clamp(selectable_rows(setup).len());
                Some(SettingsAction::McpToggled)
            }
            SettingsRow::AddMcpServer => Some(SettingsAction::OpenMcpForm),
            // An ACP sub-row opens the form prefilled for editing; the
            // category and Add rows open it blank.
            SettingsRow::AcpAgent(index) => Some(SettingsAction::OpenAcpFormFor {
                index: Some(*index),
            }),
            SettingsRow::AddAcpAgent => Some(SettingsAction::OpenAcpFormFor { index: None }),
            // A provider sub-row opens the form prefilled for editing; the
            // category and Add rows open it blank.
            SettingsRow::Provider(index) => Some(SettingsAction::OpenProviderFormFor {
                index: Some(*index),
            }),
            SettingsRow::AddProvider => Some(SettingsAction::OpenProviderFormFor { index: None }),
            SettingsRow::Station(index) => Some(SettingsAction::OpenStationFormFor {
                index: Some(*index),
            }),
            SettingsRow::AddStation => Some(SettingsAction::OpenStationFormFor { index: None }),
            SettingsRow::AddAllowlistEntry { list } => {
                Some(SettingsAction::OpenAllowlistInput { list: *list })
            }
            SettingsRow::AllowlistEntry { list, index } => {
                let entries = match list {
                    Allowlist::GitHub => return None,
                    Allowlist::WhatsAppContacts => &mut setup.whatsapp.contacts,
                    Allowlist::WhatsAppGroups => &mut setup.whatsapp.groups,
                };
                if let Some(entry) = entries.get_mut(*index) {
                    entry.enabled = !entry.enabled;
                }
                Some(SettingsAction::ToggleSaved)
            }
        }
    }

    /// Remove the MCP server selected in the settings list, if any. Returns
    /// the removed entry's name so the caller can purge its keyring
    /// credential (an orphaned `mcp:<name>` entry would otherwise outlive
    /// the registration and keep a live secret for a server that no longer
    /// exists).
    pub fn remove_selected_mcp_server(&mut self, setup: &mut Setup) -> Option<String> {
        let rows = selectable_rows(setup);
        let index = match rows.get(self.selection.selected_index) {
            Some(SettingsRow::McpServer(index)) => *index,
            _ => return None,
        };
        if index >= setup.mcp.servers.len() {
            return None;
        }
        let removed = setup.mcp.servers.remove(index);
        let rows = selectable_rows(setup);
        self.selection.clamp(rows.len());
        Some(removed.name)
    }

    /// Remove the user-registered ACP harness selected in the settings list,
    /// if any. Returns the removed entry's name for the caller's toast.
    pub fn remove_selected_acp_agent(&mut self, setup: &mut Setup) -> Option<String> {
        let rows = selectable_rows(setup);
        let index = match rows.get(self.selection.selected_index) {
            Some(SettingsRow::AcpAgent(index)) => *index,
            _ => return None,
        };
        if index >= setup.acp_agents.len() {
            return None;
        }
        let removed = setup.acp_agents.remove(index);
        let rows = selectable_rows(setup);
        self.selection.clamp(rows.len());
        Some(removed.name)
    }

    /// Remove the custom provider selected in the settings list, if any.
    /// Returns the removed entry's name so the caller can purge its
    /// keyring credential (an orphaned `<NAME>_API_KEY` entry would
    /// otherwise outlive the registration and keep a live secret for an
    /// endpoint that no longer exists).
    pub fn remove_selected_custom_provider(&mut self, setup: &mut Setup) -> Option<String> {
        let rows = selectable_rows(setup);
        let index = match rows.get(self.selection.selected_index) {
            Some(SettingsRow::Provider(index)) => *index,
            _ => return None,
        };
        if index >= setup.custom_providers.len() {
            return None;
        }
        let removed = setup.custom_providers.remove(index);
        let rows = selectable_rows(setup);
        self.selection.clamp(rows.len());
        Some(removed.name)
    }

    /// Remove the remote station selected in the settings list, if any.
    /// Returns the removed entry's credential reference so the caller can
    /// purge its keyring token.
    pub fn remove_selected_station(&mut self, setup: &mut Setup) -> Option<String> {
        let rows = selectable_rows(setup);
        let index = match rows.get(self.selection.selected_index) {
            Some(SettingsRow::Station(index)) => *index,
            _ => return None,
        };
        if index >= setup.stations.remote.len() {
            return None;
        }
        let removed = setup.stations.remote.remove(index);
        if setup.stations.default == removed.id {
            setup.stations.default = morpheus::setup::stations::LOCAL_STATION.into();
        }
        let rows = selectable_rows(setup);
        self.selection.clamp(rows.len());
        Some(removed.credential_ref)
    }

    pub fn remove_selected_allowlist_entry(
        &mut self,
        setup: &mut Setup,
        area: Rect,
    ) -> Option<Allowlist> {
        let rows = selectable_rows(setup);
        let SettingsRow::AllowlistEntry { list, index } =
            *rows.get(self.selection.selected_index)?
        else {
            return None;
        };
        match list {
            Allowlist::GitHub => {
                let width = max_row_width(setup, area.width) as u16;
                let identity = setup.github.allowlist.get(index)?;
                if visible_rows(area) == 0
                    || identity.to_string().len() > allowlist_name_width(width, area.width)
                {
                    return None;
                }
                setup.github.allowlist.remove(index);
            }
            Allowlist::WhatsAppContacts => {
                setup.whatsapp.contacts.remove(index);
            }
            Allowlist::WhatsAppGroups => {
                setup.whatsapp.groups.remove(index);
            }
        }
        self.selection.clamp(selectable_rows(setup).len());
        Some(list)
    }

    pub fn handle_mouse(&self, mouse: &MouseEvent, area: Rect, setup: &Setup) -> Option<usize> {
        self.find_row_for_mouse(mouse, area, setup)
    }

    fn find_row_for_mouse(&self, mouse: &MouseEvent, area: Rect, setup: &Setup) -> Option<usize> {
        let max_row_w = max_row_width(setup, area.width);
        if max_row_w == 0 {
            return None;
        }
        // Same geometry the render uses: content rows start BOX_PAD columns
        // inside the contour's left edge.
        let box_x = area.x + (area.width.saturating_sub(max_row_w as u16)) / 2;
        let row_x = box_x + BOX_PAD as u16;
        // Only option/sub rows are clickable - never titles or descriptions.
        let hit_x = mouse.x >= row_x
            && mouse.x < box_x + max_row_w as u16
            && mouse.y >= area.y
            && mouse.y < area.bottom();
        if !hit_x {
            return None;
        }
        let start_y = content_start_y(area, setup);
        let offset = self.viewport_offset(area, setup);
        build_layout(setup, area.width)
            .iter()
            .find(|l| l.y as u32 + start_y as u32 == mouse.y as u32 + offset as u32)
            .and_then(|l| l.line.row())
            .and_then(|row| selectable_rows(setup).iter().position(|r| r == &row))
    }

    pub fn render(&mut self, buf: &mut Buffer, area: Rect, theme: &Theme, setup: &Setup) {
        let fg = rgba_color(theme.text);
        let muted = rgba_color(theme.text_muted);
        let primary = rgba_color(theme.primary);

        let start_y = content_start_y(area, setup);
        let layout = build_layout(setup, area.width);

        let max_w = max_row_width(setup, area.width);
        if max_w == 0 || area.width == 0 || area.height == 0 {
            return;
        }
        // `box_x` is the contour's left edge; every content row starts
        // `BOX_PAD` columns in, so nothing touches the drawn margins.
        let box_x = area.x + (area.width.saturating_sub(max_w as u16)) / 2;
        let row_x = box_x + BOX_PAD as u16;

        // Clamp selection and scroll before rendering.
        let rows = selectable_rows(setup);
        let visible = visible_rows(area).min(rows.len());
        self.selection.set_visible_count(visible);
        self.selection.clamp(rows.len());
        let selected_idx = self.selection.selected_index;
        let offset = self.viewport_offset(area, setup);
        // Column alignment for the MCP/ACP sub-lists: the target/launch
        // preview starts at ONE shared column - after the list's longest
        // name plus a two-column gap - instead of a dash-separated run-on
        // after each name.
        let mcp_name_w = setup
            .mcp
            .servers
            .iter()
            .map(|e| e.name.chars().count())
            .max()
            .unwrap_or(0) as u16;
        let acp_name_w = setup
            .acp_agents
            .iter()
            .map(|e| e.name.chars().count())
            .max()
            .unwrap_or(0) as u16;
        let provider_name_w = setup
            .custom_providers
            .iter()
            .map(|e| e.name.chars().count())
            .max()
            .unwrap_or(0) as u16;
        let station_name_w = setup
            .stations
            .remote
            .iter()
            .map(|e| e.label.chars().count())
            .max()
            .unwrap_or(0) as u16;

        let mut inside_box = false;
        let box_width = (max_w as u16).min(area.width);
        for line in &layout {
            // Update before clipping so scrolled sections keep their walls.
            if let Line::SectionBorder { top, .. } = &line.line {
                inside_box = *top;
            }
            let Some(y) = (start_y + line.y).checked_sub(offset) else {
                continue;
            };
            if y < area.y {
                continue;
            }
            if y >= area.bottom() {
                break;
            }
            if inside_box && !matches!(line.line, Line::SectionBorder { .. }) {
                draw_section_walls(buf, box_x, y, box_width, Style::default().fg(muted));
            }
            match &line.line {
                Line::SummarizationModel(index) => {
                    let selected =
                        rows.get(selected_idx) == Some(&SettingsRow::SummarizationModel(*index));
                    let entry = &setup.routing.summarization_models[*index];
                    // Controls hug the box's right inner edge, inside the
                    // contour - never outside it.
                    let controls = (box_x + max_w as u16)
                        .saturating_sub(SUMMARIZER_CONTROLS.width() as u16 + BOX_PAD as u16)
                        .max(row_x);
                    let text = truncate(
                        &format!("  {}. {}/{}", index + 1, entry.provider, entry.model),
                        controls.saturating_sub(row_x) as usize,
                    );
                    let style = Style::default().fg(if selected { primary } else { fg });
                    draw_text(buf, &text, row_x, y, area, style);
                    draw_text(buf, SUMMARIZER_CONTROLS, controls, y, area, style);
                }
                Line::AddSummarizationModel => {
                    let selected =
                        rows.get(selected_idx) == Some(&SettingsRow::AddSummarizationModel);
                    draw_text(
                        buf,
                        "+ Add summarization model",
                        row_x + 2,
                        y,
                        area,
                        Style::default().fg(if selected { primary } else { muted }),
                    );
                }
                Line::Title => {
                    draw_text(buf, "Settings", row_x, y, area, Style::default().fg(muted));
                }
                Line::Blank => {}
                Line::Description(text) => {
                    draw_text(buf, text, row_x, y, area, Style::default().fg(muted));
                }
                Line::SectionBorder { title, top } => {
                    let border = Style::default().fg(muted);
                    if *top {
                        draw_section_top(
                            buf,
                            box_x,
                            y,
                            box_width,
                            title,
                            Style::default().fg(fg),
                            border,
                        );
                    } else {
                        draw_section_bottom(buf, box_x, y, box_width, border);
                    }
                }
                Line::Category { item } => {
                    let idx = rows
                        .iter()
                        .position(|r| matches!(r, SettingsRow::Category(ci) if ci == item));
                    let is_selected = idx == Some(selected_idx);
                    let item = item_at(*item);
                    let label_x = row_x + SECTION_ITEM_INDENT;

                    // Choice rows render "label: value" instead of the
                    // ✔/✗ switch symbol.
                    if let Some(value) = choice_value(item, setup) {
                        let label = format!("{}: {}", item.label, value);
                        draw_text(
                            buf,
                            &label,
                            label_x,
                            y,
                            area,
                            Style::default().fg(if is_selected { primary } else { fg }),
                        );
                        continue;
                    }

                    // Dialog launchers and list headers have no toggle of their own.
                    if matches!(
                        item.kind,
                        SettingKind::ServerList
                            | SettingKind::AcpAgentList
                            | SettingKind::ProviderList
                            | SettingKind::StationList
                            | SettingKind::Choice(_)
                    ) {
                        draw_text(
                            buf,
                            item.label,
                            label_x,
                            y,
                            area,
                            Style::default().fg(if is_selected { primary } else { fg }),
                        );
                        continue;
                    }
                    let (symbol, style) = setting_switch(is_enabled(item, setup), theme);
                    draw_text(buf, symbol, row_x, y, area, style);
                    draw_text(
                        buf,
                        item.label,
                        label_x,
                        y,
                        area,
                        Style::default().fg(if is_selected { primary } else { fg }),
                    );
                }
                Line::Hook { event, hook } => {
                    let idx = rows.iter().position(
                        |r| matches!(r, SettingsRow::Hook { event: e, index: hi } if *e == *event && hi == hook),
                    );
                    let is_selected = idx == Some(selected_idx);
                    let entry = &hook_entries(setup, event)[*hook];
                    let name_line = format!("• {}", hook_display_name(entry));
                    draw_text(
                        buf,
                        &name_line,
                        row_x + 4,
                        y,
                        area,
                        Style::default().fg(if is_selected { primary } else { fg }),
                    );
                    if !entry.name.is_empty() && !entry.command.is_empty() {
                        let preview =
                            format!(" - {}", truncate(&entry.command, COMMAND_PREVIEW_LEN));
                        let cmd_x = (row_x + 4).saturating_add(name_line.chars().count() as u16);
                        draw_text(buf, &preview, cmd_x, y, area, Style::default().fg(muted));
                    }
                }
                Line::AddHook { event } => {
                    let idx = rows.iter().position(
                        |r| matches!(r, SettingsRow::AddHook { event: e } if *e == *event),
                    );
                    let is_selected = idx == Some(selected_idx);
                    draw_text(
                        buf,
                        "+ Add hook",
                        row_x + 4,
                        y,
                        area,
                        Style::default().fg(if is_selected { primary } else { muted }),
                    );
                }
                Line::McpServer { index } => {
                    let idx = rows
                        .iter()
                        .position(|r| matches!(r, SettingsRow::McpServer(i) if i == index));
                    let is_selected = idx == Some(selected_idx);
                    if !in_window(idx, visible, self.selection.scroll_offset) {
                        continue;
                    }
                    let Some(entry) = setup.mcp.servers.get(*index) else {
                        continue;
                    };
                    // 🗑 remove glyph hugs the box's right inner edge (the
                    // summarizer rows' controls slot); name and preview are
                    // truncated so neither can run under the glyph.
                    let trash_x = trash_x_for_row(box_x, max_w as u16, row_x);
                    // The name is capped at the SHARED column width, so a
                    // long name cannot spill into the preview column and
                    // break the alignment the list is built around.
                    let name_room = mcp_name_w as usize;
                    let name = truncate(&entry.name, name_room);
                    let symbol = if entry.enabled { "✔" } else { "✗" };
                    let sym_color = if entry.enabled {
                        Color::Green
                    } else {
                        Color::Red
                    };
                    draw_text(
                        buf,
                        symbol,
                        row_x + 2,
                        y,
                        area,
                        Style::default().fg(sym_color),
                    );
                    draw_text(
                        buf,
                        &name,
                        row_x + 4,
                        y,
                        area,
                        Style::default().fg(if is_selected { primary } else { fg }),
                    );
                    // The target preview starts at the SHARED column (the
                    // longest name in the list + gap), never after a dash.
                    let col_x = (row_x + 4 + mcp_name_w + 2).min(trash_x.saturating_sub(1));
                    let preview = truncate(
                        &mcp_server_preview(entry),
                        (trash_x.saturating_sub(col_x).saturating_sub(1)) as usize,
                    );
                    draw_text(buf, &preview, col_x, y, area, Style::default().fg(muted));
                    draw_trash(buf, trash_x, y, area, muted);
                }
                Line::AddMcpServer => {
                    let idx = rows
                        .iter()
                        .position(|r| matches!(r, SettingsRow::AddMcpServer));
                    let is_selected = idx == Some(selected_idx);
                    if !in_window(idx, visible, self.selection.scroll_offset) {
                        continue;
                    }
                    draw_text(
                        buf,
                        "+ Add server",
                        row_x + 4,
                        y,
                        area,
                        Style::default().fg(if is_selected { primary } else { muted }),
                    );
                }
                Line::AcpAgent { index } => {
                    let idx = rows
                        .iter()
                        .position(|r| matches!(r, SettingsRow::AcpAgent(i) if i == index));
                    let is_selected = idx == Some(selected_idx);
                    if !in_window(idx, visible, self.selection.scroll_offset) {
                        continue;
                    }
                    let Some(entry) = setup.acp_agents.get(*index) else {
                        continue;
                    };
                    // Availability is a PATH fact, not a toggle: instead of
                    // a switch glyph, an installed agent renders in the
                    // normal text color and a MISSING one in muted - the
                    // same "present vs. unavailable" treatment the tool
                    // description uses, and visually distinct from the
                    // ✔/✗ toggles above. The name keeps the sub-row indent
                    // (+4) shared with the other lists and "+ Add agent".
                    let installed = morpheus_agents::acp::custom_agent_installed(&entry.name);
                    let name_color = if installed { fg } else { muted };
                    // 🗑 remove glyph hugs the box's right inner edge (the
                    // summarizer rows' controls slot); name and preview are
                    // truncated so neither can run under the glyph.
                    let trash_x = trash_x_for_row(box_x, max_w as u16, row_x);
                    // The name is capped at the SHARED column width, so a
                    // long name cannot spill into the preview column and
                    // break the alignment the list is built around.
                    let name_room = acp_name_w as usize;
                    let name = truncate(&entry.name, name_room);
                    draw_text(
                        buf,
                        &name,
                        row_x + 4,
                        y,
                        area,
                        Style::default().fg(if is_selected { primary } else { name_color }),
                    );
                    // The launch preview starts at the SHARED column (the
                    // longest name in the list + gap), never after a dash.
                    let col_x = (row_x + 4 + acp_name_w + 2).min(trash_x.saturating_sub(1));
                    let preview = truncate(
                        &acp_agent_preview(entry),
                        (trash_x.saturating_sub(col_x).saturating_sub(1)) as usize,
                    );
                    draw_text(buf, &preview, col_x, y, area, Style::default().fg(muted));
                    draw_trash(buf, trash_x, y, area, muted);
                }
                Line::AddAcpAgent => {
                    let idx = rows
                        .iter()
                        .position(|r| matches!(r, SettingsRow::AddAcpAgent));
                    let is_selected = idx == Some(selected_idx);
                    if !in_window(idx, visible, self.selection.scroll_offset) {
                        continue;
                    }
                    draw_text(
                        buf,
                        "+ Add agent",
                        row_x + 4,
                        y,
                        area,
                        Style::default().fg(if is_selected { primary } else { muted }),
                    );
                }
                Line::Provider { index } => {
                    let idx = rows
                        .iter()
                        .position(|r| matches!(r, SettingsRow::Provider(i) if i == index));
                    let is_selected = idx == Some(selected_idx);
                    if !in_window(idx, visible, self.selection.scroll_offset) {
                        continue;
                    }
                    let Some(entry) = setup.custom_providers.get(*index) else {
                        continue;
                    };
                    // Reachability is a key fact, not a toggle: like the
                    // ACP list, an endpoint with a resolvable credential
                    // renders in the normal text color and one without in
                    // muted - no ✔/✗ glyph. The name keeps the sub-row
                    // indent (+4) shared with the other lists.
                    let keyring_ready = aiface::connector::has_api_key(
                        &entry.name,
                        Some(morpheus::KEYRING_SERVICE),
                    );
                    let name_color = if keyring_ready { fg } else { muted };
                    // 🗑 remove glyph hugs the box's right inner edge; name
                    // and preview are truncated so neither can run under it.
                    let trash_x = trash_x_for_row(box_x, max_w as u16, row_x);
                    // Shared column width across the list (longest name +
                    // gap), so no name can spill into the preview column.
                    let name_room = provider_name_w as usize;
                    let name = truncate(&entry.name, name_room);
                    draw_text(
                        buf,
                        &name,
                        row_x + 4,
                        y,
                        area,
                        Style::default().fg(if is_selected { primary } else { name_color }),
                    );
                    let col_x = (row_x + 4 + provider_name_w + 2).min(trash_x.saturating_sub(1));
                    let preview = truncate(
                        &provider_preview(entry),
                        (trash_x.saturating_sub(col_x).saturating_sub(1)) as usize,
                    );
                    draw_text(buf, &preview, col_x, y, area, Style::default().fg(muted));
                    draw_trash(buf, trash_x, y, area, muted);
                }
                Line::AllowlistEntry { list, index } => {
                    let idx = rows.iter().position(|r| {
                        matches!(
                            r,
                            SettingsRow::AllowlistEntry { list: l, index: i }
                                if l == list && i == index
                        )
                    });
                    let is_selected = idx == Some(selected_idx);
                    if !in_window(idx, visible, self.selection.scroll_offset) {
                        continue;
                    }
                    let Some((name, enabled)) = allowlist_entry(setup, *list, *index) else {
                        continue;
                    };
                    let trash_x = trash_x_for_row(box_x, max_w as u16, row_x);
                    if let Some(enabled) = enabled {
                        let (glyph, style) = setting_switch(enabled, theme);
                        draw_text(buf, glyph, row_x + 2, y, area, style);
                    }
                    let name_width = allowlist_name_width(max_w as u16, area.width);
                    draw_text(
                        buf,
                        &truncate(&name, name_width),
                        row_x + 4,
                        y,
                        area,
                        Style::default().fg(if is_selected { primary } else { fg }),
                    );
                    if *list != Allowlist::GitHub || name.len() <= name_width {
                        draw_trash(buf, trash_x, y, area, muted);
                    }
                }
                Line::AddAllowlistEntry { list } => {
                    let idx = rows.iter().position(
                        |r| matches!(r, SettingsRow::AddAllowlistEntry { list: l } if l == list),
                    );
                    let is_selected = idx == Some(selected_idx);
                    if !in_window(idx, visible, self.selection.scroll_offset) {
                        continue;
                    }
                    let label = add_allowlist_label(*list);
                    draw_text(
                        buf,
                        label,
                        row_x + 4,
                        y,
                        area,
                        Style::default().fg(if is_selected { primary } else { muted }),
                    );
                }
                Line::AddProvider => {
                    let idx = rows
                        .iter()
                        .position(|r| matches!(r, SettingsRow::AddProvider));
                    let is_selected = idx == Some(selected_idx);
                    if !in_window(idx, visible, self.selection.scroll_offset) {
                        continue;
                    }
                    draw_text(
                        buf,
                        "+ Add provider",
                        row_x + 4,
                        y,
                        area,
                        Style::default().fg(if is_selected { primary } else { muted }),
                    );
                }
                Line::Station { index } => {
                    let idx = rows
                        .iter()
                        .position(|r| matches!(r, SettingsRow::Station(i) if i == index));
                    let is_selected = idx == Some(selected_idx);
                    if !in_window(idx, visible, self.selection.scroll_offset) {
                        continue;
                    }
                    let Some(entry) = setup.stations.remote.get(*index) else {
                        continue;
                    };
                    let trash_x = trash_x_for_row(box_x, max_w as u16, row_x);
                    let name_room = station_name_w as usize;
                    let name = truncate(&entry.label, name_room);
                    draw_text(
                        buf,
                        &name,
                        row_x + 4,
                        y,
                        area,
                        Style::default().fg(if is_selected { primary } else { fg }),
                    );
                    let col_x = (row_x + 4 + station_name_w + 2).min(trash_x.saturating_sub(1));
                    let preview = truncate(
                        &station_preview(entry),
                        (trash_x.saturating_sub(col_x).saturating_sub(1)) as usize,
                    );
                    draw_text(buf, &preview, col_x, y, area, Style::default().fg(muted));
                    draw_trash(buf, trash_x, y, area, muted);
                }
                Line::AddStation => {
                    let idx = rows
                        .iter()
                        .position(|r| matches!(r, SettingsRow::AddStation));
                    let is_selected = idx == Some(selected_idx);
                    if !in_window(idx, visible, self.selection.scroll_offset) {
                        continue;
                    }
                    draw_text(
                        buf,
                        "+ Add station",
                        row_x + 4,
                        y,
                        area,
                        Style::default().fg(if is_selected { primary } else { muted }),
                    );
                }
            }
        }
    }
}

fn in_window(idx: Option<usize>, visible: usize, scroll: usize) -> bool {
    match idx {
        Some(i) => i >= scroll && i < scroll + visible,
        None => false,
    }
}

fn content_start_y(area: Rect, setup: &Setup) -> u16 {
    area.y
        + (area
            .height
            .saturating_sub(content_height(setup, area.width)))
            / 2
}

fn max_row_width(setup: &Setup, width: u16) -> usize {
    // Descriptions wrap to the box's inner width, so their widest rendered
    // row never exceeds it.
    let width_cap = width.saturating_sub(2 * BOX_PAD as u16) as usize;
    let mut width = all_items()
        .map(|(_, item)| {
            // Display width, not byte length: values can carry
            // multi-byte glyphs (×, ›) that skew centering otherwise.
            let mut len = item.description.width().max(2 + item.label.width()); // "✔ PreToolUse hooks"
            // Choice rows render "label: value" at the same indent.
            if let Some(v) = choice_value(item, setup) {
                len = len.max(2 + item.label.width() + 2 + v.width());
            }
            len.min(width_cap)
        })
        .max()
        .unwrap_or(0);
    for (_, item) in all_items() {
        if let SettingKind::HookList(event) = item.kind {
            if !setup.hooks.is_event_enabled(event) {
                continue;
            }
            for entry in hook_entries(setup, event) {
                // Full drawn line: indent + "• " + name [+ " - command…"].
                // Capped like the descriptions, so a very long hook name
                // cannot push the contour past a tiny terminal.
                let name = hook_display_name(entry);
                let mut len = 4 + 2 + name.chars().count();
                if !entry.name.is_empty() && !entry.command.is_empty() {
                    len += 3 + truncate(&entry.command, COMMAND_PREVIEW_LEN)
                        .chars()
                        .count();
                }
                width = width.max(len.min(width_cap));
            }
            width = width.max(4 + "+ Add hook".len());
        }
    }
    // MCP server rows (indented like hook sub-rows). The preview column
    // starts after the list's longest name + gap (the render's shared
    // column), and runs to the 🗑 slot at the box's right inner edge -
    // mirror the drawn widths exactly or the contour can clip a row.
    let mcp_name_w = setup
        .mcp
        .servers
        .iter()
        .map(|e| e.name.chars().count())
        .max()
        .unwrap_or(0);
    for entry in &setup.mcp.servers {
        let len = 4
            + mcp_name_w
            + 2
            + truncate(&mcp_server_preview(entry), COMMAND_PREVIEW_LEN)
                .chars()
                .count()
            + TRASH_W as usize;
        width = width.max(len.min(width_cap));
    }
    width = width.max(4 + "+ Add server".len());
    // ACP agent rows (same indent, same shared preview column).
    let acp_name_w = setup
        .acp_agents
        .iter()
        .map(|e| e.name.chars().count())
        .max()
        .unwrap_or(0);
    for entry in &setup.acp_agents {
        let len = 4
            + acp_name_w
            + 2
            + truncate(&acp_agent_preview(entry), COMMAND_PREVIEW_LEN)
                .chars()
                .count()
            + TRASH_W as usize;
        width = width.max(len.min(width_cap));
    }
    width = width.max(4 + "+ Add agent".len());
    // Custom provider rows (same indent, same shared preview column).
    let provider_name_w = setup
        .custom_providers
        .iter()
        .map(|e| e.name.chars().count())
        .max()
        .unwrap_or(0);
    for entry in &setup.custom_providers {
        let len = 4
            + provider_name_w
            + 2
            + truncate(&provider_preview(entry), COMMAND_PREVIEW_LEN)
                .chars()
                .count()
            + TRASH_W as usize;
        width = width.max(len.min(width_cap));
    }
    width = width.max(4 + "+ Add provider".len());
    // Remote station rows (same indent and shared preview column).
    let station_name_w = setup
        .stations
        .remote
        .iter()
        .map(|e| e.label.chars().count())
        .max()
        .unwrap_or(0);
    for entry in &setup.stations.remote {
        let len = 4
            + station_name_w
            + 2
            + truncate(&station_preview(entry), COMMAND_PREVIEW_LEN)
                .chars()
                .count()
            + TRASH_W as usize;
        width = width.max(len.min(width_cap));
    }
    width = width.max(4 + "+ Add station".len());
    for list in [
        Allowlist::GitHub,
        Allowlist::WhatsAppContacts,
        Allowlist::WhatsAppGroups,
    ] {
        if list == Allowlist::GitHub
            && setup.github.approval_mode == morpheus::setup::GitHubApprovalMode::AlwaysAsk
        {
            continue;
        }
        for index in 0..allowlist_len(setup, list) {
            if let Some((name, _)) = allowlist_entry(setup, list, index) {
                let len = 4 + name.chars().count() + usize::from(TRASH_W) + 1;
                width = width.max(len.min(width_cap));
            }
        }
        width = width.max(4 + add_allowlist_label(list).len());
    }
    // The contour must enclose the padded content: plus the breathing room
    // on each side, so `╭…╮` extends past the widest drawn row.
    width + 2 * BOX_PAD
}

fn visible_rows(area: Rect) -> usize {
    area.height.saturating_sub(3) as usize
}

/// Where the 🗑 slot sits on a sub-row: hugging the box's right inner
/// edge (the summarizer rows' controls slot), the slot's width before the
/// contour's wall.
fn trash_x_for_row(box_x: u16, max_w: u16, row_x: u16) -> u16 {
    (box_x + max_w)
        .saturating_sub(TRASH_W + BOX_PAD as u16)
        .max(row_x)
}

fn allowlist_name_width(box_width: u16, viewport_width: u16) -> usize {
    let box_x = viewport_width.saturating_sub(box_width) / 2;
    let row_x = box_x + SECTION_PAD;
    let text_end = trash_x_for_row(box_x, box_width, row_x).min(viewport_width);
    usize::from(text_end.saturating_sub(row_x + 5))
}

fn draw_text(buf: &mut Buffer, text: &str, x: u16, y: u16, area: Rect, style: Style) {
    for (j, ch) in text.chars().enumerate() {
        let cx = x + j as u16;
        if cx >= area.right() {
            break;
        }
        if let Some(cell) = buf.cell_mut((cx, y)) {
            cell.set_char(ch);
            cell.set_style(style);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn summarizer_list_reorders_edits_removes_to_default_and_scrolls_with_mouse_alignment() {
        let mut setup = Setup::default();
        setup.routing.summarization_models = (0..30)
            .map(|index| morpheus::setup::FallbackEntry {
                provider: "local".into(),
                model: format!("model-{index}"),
            })
            .collect();
        let mut view = SettingsView::new();
        view.selection.selected_index = selectable_rows(&setup)
            .iter()
            .position(|row| *row == SettingsRow::SummarizationModel(29))
            .unwrap();
        let area = Rect::new(3, 2, 90, 12);
        let mut buffer = Buffer::empty(area);
        view.render(&mut buffer, area, &test_theme(), &setup);
        let last_y = area.bottom() - 1;
        assert!(line_text(&buffer, area, last_y).contains("model-29"));
        let mouse = mouse_at(area.x + 5, last_y);
        assert_eq!(
            view.handle_mouse(&mouse, area, &setup),
            Some(view.selection.selected_index)
        );
        assert_eq!(
            view.activate_mouse(&mouse, area, &mut setup),
            Some(SettingsAction::OpenSummarizationModel { index: Some(29) })
        );
        assert!(view.change_summarizer(&mut setup, "up"));
        assert_eq!(setup.routing.summarization_models[28].model, "model-29");
        assert!(view.change_summarizer(&mut setup, "down"));
        assert_eq!(setup.routing.summarization_models[29].model, "model-29");
        let remove = mouse_at(area.right() - 3, last_y);
        assert_eq!(
            view.activate_mouse(&remove, area, &mut setup),
            Some(SettingsAction::ToggleSaved)
        );
        while !setup.routing.summarization_models.is_empty() {
            assert!(view.change_summarizer(&mut setup, "remove"));
        }
        assert_eq!(
            cache_choice_value("summarization_models", &setup).as_deref(),
            Some("same as agent")
        );
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::OpenSummarizationModel { index: None })
        );
    }
    use crate::theme::ThemeRegistry;
    use morpheus_tui::core::types::{MouseButton, MouseEventType, MouseModifiers};

    fn test_theme() -> Theme {
        ThemeRegistry::new().default_theme().clone()
    }

    fn mouse_at(x: u16, y: u16) -> MouseEvent {
        MouseEvent::new(
            MouseEventType::Move,
            MouseButton::Left,
            x,
            y,
            MouseModifiers::none(),
        )
    }

    /// Flat catalog index of a setting id. Tests must not hardcode row
    /// indices: the `onnx` feature adds the checkup mid-list and any
    /// reordering would silently retarget the assertions.
    fn catalog_index(id: &str) -> usize {
        all_items()
            .find(|(_, item)| item.id == id)
            .map(|(index, _)| index)
            .unwrap_or_else(|| panic!("setting {id} exists in the catalog"))
    }

    fn setup_with_hooks(enabled: bool, pre: &[(&str, &str)]) -> Setup {
        let mut setup = Setup::default();
        setup.hooks.pre_tool_use_enabled = enabled;
        setup.hooks.post_tool_use_enabled = enabled;
        for (name, command) in pre {
            setup
                .hooks
                .events
                .entry(PRE_TOOL_USE_EVENT.to_string())
                .or_default()
                .push(HookEntry {
                    name: name.to_string(),
                    matcher: String::new(),
                    command: command.to_string(),
                    timeout: None,
                });
        }
        setup
    }

    /// Scroll frames whole section blocks: when the selection sits in a
    /// section that requires scrolling, the viewport pins that block's
    /// closing border on the last visible row, so the box is never cut in
    /// half at the bottom (the old behavior pinned the selected row and
    /// clipped the block below it). A block taller than the viewport falls
    /// back to pinning the selected row itself.
    #[test]
    fn scroll_frames_whole_section_blocks() {
        let setup = Setup::default();
        let area = Rect::new(3, 2, 90, 12);

        // Selection in the LAST section (General): scrolling must be
        // required and the whole General block must fit in the window.
        let mut view = SettingsView::new();
        let telemetry_row = selectable_rows(&setup)
            .into_iter()
            .find(|row| matches!(row, SettingsRow::Category(index) if item_at(*index).id == "telemetry"))
            .unwrap();
        view.selection.selected_index = selectable_rows(&setup)
            .iter()
            .position(|row| *row == telemetry_row)
            .unwrap();
        let mut buf = Buffer::empty(area);
        view.render(&mut buf, area, &test_theme(), &setup);

        let layout = build_layout(&setup, area.width);
        let start_y = content_start_y(area, &setup);
        let offset = view.viewport_offset(area, &setup);
        // The selected row's block bounds in layout coordinates.
        let sel_y = layout
            .iter()
            .find(|l| l.line.row() == Some(telemetry_row))
            .unwrap()
            .y;
        let block_top = layout
            .iter()
            .take_while(|l| l.y <= sel_y)
            .filter_map(|l| match l.line {
                Line::SectionBorder { top: true, .. } => Some(l.y),
                _ => None,
            })
            .last()
            .unwrap();
        let block_bottom = layout
            .iter()
            .filter(|l| l.y >= sel_y)
            .find_map(|l| match l.line {
                Line::SectionBorder { top: false, .. } => Some(l.y),
                _ => None,
            })
            .unwrap();
        // The block's closing border sits on the last visible row...
        assert!(
            line_text(&buf, area, area.bottom() - 1).starts_with('╰'),
            "closing border must be pinned at the viewport bottom, got {:?}",
            line_text(&buf, area, area.bottom() - 1)
        );
        // ...and the opening border is inside the window: the whole block
        // is framed, nothing cut at the bottom edge.
        let top_screen_y = (start_y + block_top).saturating_sub(offset);
        assert!(
            top_screen_y >= area.y && top_screen_y < area.bottom(),
            "opening border must stay visible (top_screen_y = {top_screen_y})"
        );
        assert!(block_bottom >= sel_y, "layout closes every box");

        // Fallback: a block taller than the viewport (30 summarization
        // models inside the Automation box) pins the selected row instead -
        // the row stays visible even though the block cannot be framed.
        let mut setup = Setup::default();
        setup.routing.summarization_models = (0..30)
            .map(|index| morpheus::setup::FallbackEntry {
                provider: "local".into(),
                model: format!("model-{index}"),
            })
            .collect();
        let mut view = SettingsView::new();
        view.selection.selected_index = selectable_rows(&setup)
            .iter()
            .position(|row| *row == SettingsRow::SummarizationModel(29))
            .unwrap();
        let mut buf = Buffer::empty(area);
        view.render(&mut buf, area, &test_theme(), &setup);
        assert!(
            line_text(&buf, area, area.bottom() - 1).contains("model-29"),
            "oversized block falls back to pinning the selected row"
        );
    }

    fn line_text(buf: &Buffer, area: Rect, y: u16) -> String {
        (area.x..area.right())
            .map(|x| {
                buf.cell((x, y))
                    .map(|c| c.symbol().to_string())
                    .unwrap_or_default()
            })
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    /// Absolute Y of a layout line matching `pred`.
    fn abs_y(setup: &Setup, area: Rect, pred: impl Fn(&Line) -> bool) -> u16 {
        let layout = build_layout(setup, area.width);
        let start_y = content_start_y(area, setup);
        start_y
            + layout
                .iter()
                .find(|l| pred(&l.line))
                .expect("line exists")
                .y
    }

    #[test]
    fn sub_lists_follow_enabled_state_per_event() {
        // Expected rows are built from the catalog by id (never hardcoded
        // indices): the `onnx` feature inserts the checkup item mid-list.
        let cat = |id: &str| SettingsRow::Category(catalog_index(id));
        // The `mut` is only exercised under the `onnx` feature (the cfg'd
        // block inserts the checkup rows); the attribute keeps the
        // non-onnx build warning-free.
        #[cfg_attr(not(feature = "onnx"), allow(unused_mut))]
        let cfg_rows = |mut rows: Vec<SettingsRow>| {
            #[cfg(feature = "onnx")]
            // The checkup trio sits right after the PostToolUse item's
            // whole sub-list (catalog order: summarization, pre, post,
            // termination, model, min-confidence). With hooks enabled the
            // AddHook sub-row follows the toggle, so anchor on it;
            // otherwise anchor on the toggle itself. The position is
            // looked up, never hardcoded.
            {
                let after_post = rows
                    .iter()
                    .position(|r| matches!(r, SettingsRow::AddHook { event: POST_TOOL_USE_EVENT }))
                    .or_else(|| {
                        rows.iter().position(
                            |r| matches!(r, SettingsRow::Category(x) if *x == catalog_index("post_tool_use_hooks")),
                        )
                    })
                    .expect("post-tool row exists")
                    + 1;
                rows.insert(after_post, cat("checkup_min_confidence"));
                rows.insert(after_post, cat("checkup_model"));
                rows.insert(after_post, cat("checkup_termination"));
            }
            // The TTS box sits between Automation and Models & caching;
            // without the `speak` feature it does not exist. Insert its
            // rows right before the first Models item so the expected list
            // stays independent of the onnx/hook combinations above.
            #[cfg(feature = "speak")]
            {
                let at = rows
                    .iter()
                    .position(|r| {
                        matches!(r, SettingsRow::Category(x) if *x == catalog_index("anthropic_cache_ttl"))
                    })
                    .expect("models section follows TTS");
                for (offset, item) in TTS.items.iter().enumerate() {
                    rows.insert(at + offset, cat(item.id));
                }
            }
            #[cfg(feature = "listen")]
            {
                let at = rows
                    .iter()
                    .position(|r| {
                        matches!(r, SettingsRow::Category(x) if *x == catalog_index("anthropic_cache_ttl"))
                    })
                    .expect("models section follows STT");
                for (offset, item) in STT.items.iter().enumerate() {
                    rows.insert(at + offset, cat(item.id));
                }
            }
            rows
        };

        // Flat catalog order: summarization (+ Add action), hooks, then the
        // cache/environment/integrations/general items. MCP's Add action
        // sits inside its Integrations box, BEFORE the General items; the
        // ACP list follows it (always visible like the MCP Add row, even
        // with nothing registered yet).
        let disabled = setup_with_hooks(false, &[("a", "cmd a")]);
        assert_eq!(
            selectable_rows(&disabled),
            cfg_rows(vec![
                cat("summarization_models"),
                SettingsRow::AddSummarizationModel,
                cat("hooks"),
                cat("post_tool_use_hooks"),
                cat("anthropic_cache_ttl"),
                cat("openai_cache_retention"),
                cat("effective_context"),
                cat("default_station"),
                cat("remote_stations"),
                SettingsRow::AddStation,
                cat("editor"),
                cat("skill_dirs"),
                cat("lsp"),
                cat("github_repository"),
                cat("github_account"),
                cat("github_approval"),
                cat("issues_destination"),
                cat("issues_harness"),
                cat("issues_mode"),
                cat("mcp"),
                SettingsRow::AddMcpServer,
                cat("acp_agents"),
                SettingsRow::AddAcpAgent,
                cat("custom_providers"),
                SettingsRow::AddProvider,
                cat("opencode_native_transport"),
                cat("kilo_native_transport"),
                cat("whatsapp_self_chat"),
                cat("whatsapp_contacts"),
                SettingsRow::AddAllowlistEntry {
                    list: Allowlist::WhatsAppContacts
                },
                cat("whatsapp_groups"),
                SettingsRow::AddAllowlistEntry {
                    list: Allowlist::WhatsAppGroups
                },
                cat("whatsapp_humanize"),
                cat("telemetry"),
            ])
        );

        let enabled = setup_with_hooks(true, &[("a", "cmd a"), ("b", "cmd b")]);
        assert_eq!(
            selectable_rows(&enabled),
            cfg_rows(vec![
                cat("summarization_models"),
                SettingsRow::AddSummarizationModel,
                cat("hooks"),
                SettingsRow::Hook {
                    event: PRE_TOOL_USE_EVENT,
                    index: 0
                },
                SettingsRow::Hook {
                    event: PRE_TOOL_USE_EVENT,
                    index: 1
                },
                SettingsRow::AddHook {
                    event: PRE_TOOL_USE_EVENT
                },
                cat("post_tool_use_hooks"),
                SettingsRow::AddHook {
                    event: POST_TOOL_USE_EVENT
                },
                cat("anthropic_cache_ttl"),
                cat("openai_cache_retention"),
                cat("effective_context"),
                cat("default_station"),
                cat("remote_stations"),
                SettingsRow::AddStation,
                cat("editor"),
                cat("skill_dirs"),
                cat("lsp"),
                cat("github_repository"),
                cat("github_account"),
                cat("github_approval"),
                cat("issues_destination"),
                cat("issues_harness"),
                cat("issues_mode"),
                cat("mcp"),
                SettingsRow::AddMcpServer,
                cat("acp_agents"),
                SettingsRow::AddAcpAgent,
                cat("custom_providers"),
                SettingsRow::AddProvider,
                cat("opencode_native_transport"),
                cat("kilo_native_transport"),
                cat("whatsapp_self_chat"),
                cat("whatsapp_contacts"),
                SettingsRow::AddAllowlistEntry {
                    list: Allowlist::WhatsAppContacts
                },
                cat("whatsapp_groups"),
                SettingsRow::AddAllowlistEntry {
                    list: Allowlist::WhatsAppGroups
                },
                cat("whatsapp_humanize"),
                cat("telemetry"),
            ])
        );
    }

    fn setup_with_mcp_server(name: &str, enabled: bool) -> Setup {
        let mut setup = Setup::default();
        setup.mcp.servers.push(morpheus::mcp::McpServerEntry {
            name: name.to_string(),
            transport: morpheus::mcp::McpTransport::Stdio(morpheus::mcp::StdioTransport {
                command: "srv".to_string(),
                args: vec![],
                env: Default::default(),
                cwd: None,
            }),
            enabled,
        });
        setup
    }

    /// The MCP section appends server toggles plus the Add action inside
    /// its Integrations box; toggling flips only the server's own switch.
    #[test]
    fn mcp_rows_toggle_and_open_the_wizard() {
        let setup = setup_with_mcp_server("docs", true);
        assert!(selectable_rows(&setup).contains(&SettingsRow::McpServer(0)));
        // The category row opens the wizard; the Add action is the last
        // selectable row of the Integrations box.
        assert!(selectable_rows(&setup).contains(&SettingsRow::AddMcpServer));

        let mut setup = setup;
        let mut view = SettingsView::new();
        view.selection.selected_index = selectable_rows(&setup)
            .iter()
            .position(|r| matches!(r, SettingsRow::McpServer(0)))
            .unwrap();
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::McpToggled)
        );
        assert!(!setup.mcp.servers[0].enabled);

        view.selection.selected_index = selectable_rows(&setup)
            .iter()
            .position(|r| matches!(r, SettingsRow::AddMcpServer))
            .unwrap();
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::OpenMcpForm)
        );
    }

    /// The cache TTL/retention rows are CHOICE settings: activation opens
    /// the duration input box (no value changes in place), and the rendered
    /// label carries the currently configured duration.
    #[test]
    fn cache_choices_open_the_duration_input() {
        let mut setup = Setup::default();
        assert_eq!(
            cache_choice_value("anthropic_cache_ttl", &setup),
            Some("default".to_string())
        );

        let mut view = SettingsView::new();
        view.selection.selected_index = selectable_rows(&setup)
            .iter()
            .position(|r| matches!(r, SettingsRow::Category(x) if *x == catalog_index("anthropic_cache_ttl")))
            .unwrap();
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::OpenCacheInput {
                setting: "anthropic_cache_ttl"
            })
        );
        // Activation NEVER mutates the persisted value by itself.
        assert_eq!(setup.cache.anthropic_ttl_min, 0);

        view.selection.selected_index = selectable_rows(&setup)
            .iter()
            .position(|r| matches!(r, SettingsRow::Category(x) if *x == catalog_index("openai_cache_retention")))
            .unwrap();
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::OpenCacheInput {
                setting: "openai_cache_retention"
            })
        );
        assert_eq!(setup.cache.openai_retention_min, 0);

        // The rendered row carries the configured value ("label: value").
        setup.cache.anthropic_ttl_min = 90;
        setup.cache.openai_retention_min = 1440;
        let theme = test_theme();
        let area = Rect::new(0, 0, 100, 30);
        let mut buf = Buffer::empty(area);
        view.render(&mut buf, area, &theme, &setup);
        let all: String = (area.y..area.bottom())
            .map(|y| {
                (area.x..area.right())
                    .map(|x| {
                        buf.cell((x, y))
                            .map(|c| c.symbol().to_string())
                            .unwrap_or_default()
                    })
                    .collect::<String>()
            })
            .collect::<String>();
        assert!(all.contains("Anthropic cache TTL: 1h30m"));
        assert!(all.contains("OpenAI cache retention: 24h"));
        assert!(!all.contains("✗ Anthropic cache TTL"));
    }

    #[test]
    fn github_account_keeps_manual_credentials_available_in_every_build() {
        let mut setup = Setup::default();
        let row = SettingsRow::Category(catalog_index("github_account"));
        let mut view = SettingsView::new();
        view.selection.selected_index = selectable_rows(&setup)
            .iter()
            .position(|candidate| *candidate == row)
            .unwrap();

        let value = cache_choice_value("github_account", &setup);
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::OpenGitHubAccount)
        );
        if morpheus::github::oauth::sign_in_available() {
            assert_eq!(value.as_deref(), Some("Login or token"));
        } else {
            assert_eq!(value.as_deref(), Some("Access token"));
        }
    }

    #[test]
    fn github_approval_shows_its_allowlist_below_an_in_place_switch() {
        use morpheus::setup::GitHubApprovalMode;

        let mut setup = Setup::default();
        setup.github.allowlist = vec!["app:101".parse().unwrap(), "user:42".parse().unwrap()];
        let row = SettingsRow::Category(catalog_index("github_approval"));
        let add = SettingsRow::AddAllowlistEntry {
            list: Allowlist::GitHub,
        };
        let mut view = SettingsView::new();
        let rows = selectable_rows(&setup);
        let index = rows.iter().position(|r| *r == row).unwrap();
        assert!(!rows.contains(&add));
        view.selection.selected_index = index;
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::ToggleGitHubApproval)
        );

        setup.github.approval_mode = GitHubApprovalMode::AskUnlessAllowlisted;
        let rows = selectable_rows(&setup);
        assert_eq!(
            rows[index + 1..index + 4],
            [
                SettingsRow::AllowlistEntry {
                    list: Allowlist::GitHub,
                    index: 0
                },
                SettingsRow::AllowlistEntry {
                    list: Allowlist::GitHub,
                    index: 1
                },
                add,
            ]
        );

        let area = Rect::new(0, 0, 100, 80);
        let mut buf = Buffer::empty(area);
        view.render(&mut buf, area, &test_theme(), &setup);
        let screen: String = buf.content.iter().map(|cell| cell.symbol()).collect();
        let policy = screen.find("Always ask for GitHub approval").unwrap();
        let first_id = screen.find("app:101").unwrap();
        let add = screen.find("+ Add GitHub identity").unwrap();
        assert!(policy < first_id && first_id < add);

        setup.github.allowlist[0] = "user:12345678901".parse().unwrap();
        view.selection.selected_index = index + 1;
        assert!(
            view.remove_selected_allowlist_entry(&mut setup, Rect::new(0, 0, 19, 35))
                .is_none()
        );
        assert!(
            view.remove_selected_allowlist_entry(&mut setup, Rect::new(0, 0, 100, 3))
                .is_none()
        );
        assert_eq!(setup.github.allowlist.len(), 2);
    }

    /// The LSP row is a standalone switch: activating it flips
    /// `setup.lsp` and reports the dedicated action so callers resync
    /// the harness's process-wide LSP flag.
    #[test]
    fn lsp_toggle_round_trip() {
        let mut setup = Setup::default();
        assert!(setup.lsp);
        let mut view = SettingsView::new();

        let lsp_row = |setup: &Setup| {
            selectable_rows(setup)
                .iter()
                .position(|r| matches!(r, SettingsRow::Category(x) if *x == catalog_index("lsp")))
                .expect("lsp category row exists")
        };

        view.selection.selected_index = lsp_row(&setup);
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::LspToggled)
        );
        assert!(!setup.lsp);
        assert!(!is_enabled(item_at(catalog_index("lsp")), &setup));

        view.selection.selected_index = lsp_row(&setup);
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::LspToggled)
        );
        assert!(setup.lsp);
        assert!(is_enabled(item_at(catalog_index("lsp")), &setup));
    }

    /// The effective-context row is a standalone switch: activating it
    /// flips `setup.effective_context` and reports `ToggleSaved` so the
    /// caller persists it. Default off (full window).
    #[test]
    fn effective_context_toggle_round_trip() {
        let mut setup = Setup::default();
        assert!(!setup.effective_context);
        let mut view = SettingsView::new();

        let row = |setup: &Setup| {
            selectable_rows(setup)
                .iter()
                .position(|r| {
                    matches!(r, SettingsRow::Category(x) if *x == catalog_index("effective_context"))
                })
                .expect("effective_context category row exists")
        };

        view.selection.selected_index = row(&setup);
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::ToggleSaved)
        );
        assert!(setup.effective_context);
        assert!(is_enabled(
            item_at(catalog_index("effective_context")),
            &setup
        ));

        view.selection.selected_index = row(&setup);
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::ToggleSaved)
        );
        assert!(!setup.effective_context);
        assert!(!is_enabled(
            item_at(catalog_index("effective_context")),
            &setup
        ));
    }

    #[test]
    fn toggling_off_clamps_selection() {
        let mut setup = setup_with_hooks(true, &[("a", "cmd a")]);
        let mut view = SettingsView::new();
        // Start on the pre-tool Add-hook row and walk up to the hook
        // toggle (row identity, not a fixed step count - the layout above
        // the Automation items may change without retargeting this test).
        view.selection.selected_index = selectable_rows(&setup)
            .iter()
            .position(|r| {
                matches!(
                    r,
                    SettingsRow::AddHook {
                        event: PRE_TOOL_USE_EVENT
                    }
                )
            })
            .expect("pre-tool Add-hook row exists");
        let hook_toggle = SettingsRow::Category(catalog_index("hooks"));
        for _ in 0..10 {
            if selectable_rows(&setup).get(view.selection.selected_index) == Some(&hook_toggle) {
                break;
            }
            view.select_prev(20, &setup);
        }
        assert_eq!(
            selectable_rows(&setup).get(view.selection.selected_index),
            Some(&hook_toggle),
            "navigation must land on the hook toggle"
        );

        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::ToggleSaved)
        );
        assert!(!setup.hooks.pre_tool_use_enabled);
        assert!(view.selection.selected_index < selectable_rows(&setup).len());
    }

    /// The Editor row is a free-form command setting: activating it opens
    /// the editor-command input (never a switch flip), the row renders the
    /// configured command (or the auto-detect hint), and the typed value
    /// round-trips into `setup.editor`.
    #[test]
    fn editor_setting_opens_input_and_round_trips() {
        let mut setup = Setup::default();
        let mut view = SettingsView::new();

        // Blank configured command: the row shows the fallback hint.
        view.selection.selected_index = selectable_rows(&setup)
            .iter()
            .position(|r| matches!(r, SettingsRow::Category(x) if *x == catalog_index("editor")))
            .expect("editor category row exists");
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::OpenEditorInput)
        );
        assert_eq!(setup.editor, "", "activation never mutates the setting");

        // The rendered row carries the auto-detect hint.
        let theme = test_theme();
        let area = Rect::new(0, 0, 100, 30);
        let mut buf = Buffer::empty(area);
        view.render(&mut buf, area, &theme, &setup);
        let all: String = (area.y..area.bottom())
            .map(|y| {
                (area.x..area.right())
                    .map(|x| {
                        buf.cell((x, y))
                            .map(|c| c.symbol().to_string())
                            .unwrap_or_default()
                    })
                    .collect::<String>()
            })
            .collect::<String>();
        assert!(all.contains("Editor: auto (nvim › vim › nano)"));

        // The choice display for a configured command shows the command.
        setup.editor = "vim -u NONE".into();
        assert_eq!(
            cache_choice_value("editor", &setup),
            Some("vim -u NONE".to_string())
        );
    }

    /// The two checkup config rows exposed alongside the termination
    /// switch: the model row opens the kind picker (never mutates), the
    /// min-confidence row opens the floor input, and both rows render
    /// their current value (`kind_name` / percentage).
    #[cfg(feature = "onnx")]
    #[test]
    fn checkup_config_rows_open_their_pickers_and_render_values() {
        let mut setup = Setup::default();
        let mut view = SettingsView::new();

        let row = |id: &str, view: &mut SettingsView, setup: &Setup| {
            view.selection.selected_index = selectable_rows(setup)
                .iter()
                .position(|r| matches!(r, SettingsRow::Category(x) if *x == catalog_index(id)))
                .unwrap_or_else(|| panic!("{id} category row exists"));
        };

        // Model row: activation opens the picker, never the switch flip.
        row("checkup_model", &mut view, &setup);
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::OpenCheckupModelDialog)
        );
        assert!(
            matches!(
                setup.decision.model,
                morpheus::setup::DecisionModel::English
            ),
            "activation never mutates the setting"
        );
        assert_eq!(
            cache_choice_value("checkup_model", &setup),
            Some("english".to_string())
        );

        // Min-confidence row: activation opens the floor input.
        row("checkup_min_confidence", &mut view, &setup);
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::OpenCheckupMinConfidenceInput)
        );
        assert_eq!(
            cache_choice_value("checkup_min_confidence", &setup),
            Some("60%".to_string())
        );

        // The values track the persisted config.
        setup.decision.model = morpheus::setup::DecisionModel::Multilingual;
        setup.decision.termination.min_confidence = 0.75;
        assert_eq!(
            cache_choice_value("checkup_model", &setup),
            Some("multilingual".to_string())
        );
        assert_eq!(
            cache_choice_value("checkup_min_confidence", &setup),
            Some("75%".to_string())
        );
    }

    /// The Skill-directories row is a free-form path setting: activating it
    /// opens the skills input (never a switch flip), the row renders the
    /// configured list (or the ~/.skills default hint), and the typed value
    /// round-trips into `setup.skills.dirs`.
    #[test]
    fn skill_dirs_setting_opens_input_and_round_trips() {
        let mut setup = Setup::default();
        let mut view = SettingsView::new();

        view.selection.selected_index = selectable_rows(&setup)
            .iter()
            .position(
                |r| matches!(r, SettingsRow::Category(x) if *x == catalog_index("skill_dirs")),
            )
            .expect("skill_dirs category row exists");
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::OpenSkillsInput)
        );
        assert!(
            setup.skills.dirs.is_empty(),
            "activation never mutates the setting"
        );

        // The rendered row carries the default hint.
        let theme = test_theme();
        let area = Rect::new(0, 0, 120, 40);
        let mut buf = Buffer::empty(area);
        view.render(&mut buf, area, &theme, &setup);
        let all: String = (area.y..area.bottom())
            .map(|y| {
                (area.x..area.right())
                    .map(|x| {
                        buf.cell((x, y))
                            .map(|c| c.symbol().to_string())
                            .unwrap_or_default()
                    })
                    .collect::<String>()
            })
            .collect::<String>();
        assert!(all.contains("Skill directories: ~/.skills"));

        // The choice display for a configured list joins the paths.
        setup.skills.dirs = vec!["~/a".into(), "/opt/b".into()];
        assert_eq!(
            cache_choice_value("skill_dirs", &setup),
            Some("~/a:/opt/b".to_string())
        );
    }

    /// The WhatsApp section mirrors `setup.json` → `whatsapp`: the
    /// self-chat switch flips in place, and each allowlist row opens the
    /// comma-separated input instead of mutating anything on activation.
    #[test]
    fn whatsapp_section_toggles_and_opens_the_allowlists() {
        let mut setup = Setup::default();
        let mut view = SettingsView::new();
        let row = |setup: &Setup, id: &str| {
            selectable_rows(setup)
                .iter()
                .position(|r| matches!(r, SettingsRow::Category(x) if *x == catalog_index(id)))
                .unwrap_or_else(|| panic!("{id} category row exists"))
        };

        // Self-chat is the safe default and toggles in place.
        assert!(is_enabled(
            item_at(catalog_index("whatsapp_self_chat")),
            &setup
        ));
        view.selection.selected_index = row(&setup, "whatsapp_self_chat");
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::ToggleSaved)
        );
        assert!(!setup.whatsapp.self_chat);
        assert!(!is_enabled(
            item_at(catalog_index("whatsapp_self_chat")),
            &setup
        ));

        // Simulated typing is the off-by-default pacing switch, and it
        // persists through the same `ToggleSaved` contract.
        assert!(!is_enabled(
            item_at(catalog_index("whatsapp_humanize")),
            &setup
        ));
        view.selection.selected_index = row(&setup, "whatsapp_humanize");
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::ToggleSaved)
        );
        assert!(setup.whatsapp.humanize);
        assert!(is_enabled(
            item_at(catalog_index("whatsapp_humanize")),
            &setup
        ));

        // Both allowlists open the input; activation never mutates them.
        view.selection.selected_index = row(&setup, "whatsapp_contacts");
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::OpenAllowlistInput {
                list: Allowlist::WhatsAppContacts
            })
        );
        view.selection.selected_index = row(&setup, "whatsapp_groups");
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::OpenAllowlistInput {
                list: Allowlist::WhatsAppGroups
            })
        );
        assert!(setup.whatsapp.contacts.is_empty());
        assert!(setup.whatsapp.groups.is_empty());

        // The rows render "label: count" at the switch rows' indent.
        setup.whatsapp.contacts = vec![WhatsAppEntry::new("5511912345678")];
        setup.whatsapp.groups = vec![
            WhatsAppEntry::new("120363012345678901@g.us"),
            WhatsAppEntry::new("120363099999999999@g.us"),
        ];
        assert_eq!(
            cache_choice_value("whatsapp_contacts", &setup),
            Some("1 allowed".to_string())
        );
        assert_eq!(
            cache_choice_value("whatsapp_groups", &setup),
            Some("2 allowed".to_string())
        );
        let theme = test_theme();
        let area = Rect::new(0, 0, 120, 40);
        let mut buf = Buffer::empty(area);
        view.render(&mut buf, area, &theme, &setup);
        let all: String = (area.y..area.bottom())
            .map(|y| {
                (area.x..area.right())
                    .map(|x| {
                        buf.cell((x, y))
                            .map(|c| c.symbol().to_string())
                            .unwrap_or_default()
                    })
                    .collect::<String>()
            })
            .collect::<String>();
        assert!(all.contains("Allowed contacts: 1 allowed"));
        assert!(all.contains("Allowed groups: 2 allowed"));
        assert!(!all.contains("✗ Allowed contacts"));
    }

    /// Each configured allowlist origin is its own sub-row shaped like an
    /// MCP server: activation flips its ✔/✗ switch (keeping it saved), the
    /// 🗑 glyph removes it, and the Add row opens the empty box that appends
    /// new origins.
    #[test]
    fn whatsapp_allowlist_entries_toggle_and_remove() {
        let area = Rect::new(0, 0, 120, 120);
        let mut setup = Setup::default();
        setup.whatsapp.contacts = vec![WhatsAppEntry::new("5511912345678")];
        setup.whatsapp.groups = vec![
            WhatsAppEntry::new("120363012345678901@g.us"),
            WhatsAppEntry::new("120363099999999999@g.us"),
        ];
        let mut view = SettingsView::new();
        let rows = selectable_rows(&setup);
        let contact_row = rows
            .iter()
            .position(|r| {
                matches!(
                    r,
                    SettingsRow::AllowlistEntry {
                        list: Allowlist::WhatsAppContacts,
                        index: 0
                    }
                )
            })
            .expect("contact entry row exists");
        // Activation flips the entry's own switch, like an MCP server; the
        // entry stays saved (disabling and removing are distinct actions).
        view.selection.selected_index = contact_row;
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::ToggleSaved)
        );
        assert!(!setup.whatsapp.contacts[0].enabled);
        assert_eq!(setup.whatsapp.contacts.len(), 1);
        assert_eq!(
            cache_choice_value("whatsapp_contacts", &setup),
            Some("0 allowed, 1 disabled".to_string())
        );

        // The Add row (like the category row) opens the empty box that
        // appends entries; it never removes anything.
        let add_row = selectable_rows(&setup)
            .iter()
            .position(|r| {
                matches!(
                    r,
                    SettingsRow::AddAllowlistEntry {
                        list: Allowlist::WhatsAppContacts
                    }
                )
            })
            .expect("add-contact row exists");
        view.selection.selected_index = add_row;
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::OpenAllowlistInput {
                list: Allowlist::WhatsAppContacts
            })
        );
        assert_eq!(setup.whatsapp.contacts.len(), 1);

        // Removal drops exactly the selected entry and persists via the
        // caller (never another list).
        view.selection.selected_index = contact_row;
        assert!(
            view.remove_selected_allowlist_entry(&mut setup, area)
                .is_some()
        );
        assert!(setup.whatsapp.contacts.is_empty());
        assert_eq!(setup.whatsapp.groups.len(), 2);

        let group_rows = selectable_rows(&setup);
        let last_group = group_rows
            .iter()
            .position(|r| {
                matches!(
                    r,
                    SettingsRow::AllowlistEntry {
                        list: Allowlist::WhatsAppGroups,
                        index: 1
                    }
                )
            })
            .expect("second group row exists");
        view.selection.selected_index = last_group;
        assert!(
            view.remove_selected_allowlist_entry(&mut setup, area)
                .is_some()
        );
        assert_eq!(
            setup.whatsapp.groups,
            vec![WhatsAppEntry::new("120363012345678901@g.us")]
        );

        // The remaining entry renders as an enabled switch row with the
        // shared 🗑 glyph; the groups count shrinks in the summary.
        let theme = test_theme();
        let mut buf = Buffer::empty(area);
        view.render(&mut buf, area, &theme, &setup);
        let all: String = (area.y..area.bottom())
            .map(|y| {
                (area.x..area.right())
                    .map(|x| {
                        buf.cell((x, y))
                            .map(|c| c.symbol().to_string())
                            .unwrap_or_default()
                    })
                    .collect::<String>()
            })
            .collect::<String>();
        assert!(all.contains("120363012345678901@g.us"));
        assert!(all.contains("✔"));
        assert!(all.contains("🗑"));
        assert!(all.contains("Allowed groups: 1 allowed"));
    }

    #[test]
    fn activating_hook_rows_requests_the_registration_box() {
        let mut setup = setup_with_hooks(true, &[("block rm", "exit 2")]);
        let mut view = SettingsView::new();
        let rows = |setup: &Setup| selectable_rows(setup);

        view.selection.selected_index = rows(&setup)
            .iter()
            .position(|r| {
                matches!(
                    r,
                    SettingsRow::Hook {
                        event: PRE_TOOL_USE_EVENT,
                        index: 0
                    }
                )
            })
            .expect("pre-tool hook row exists"); // Pre-tool hook
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::OpenHookForm {
                event: PRE_TOOL_USE_EVENT,
                index: Some(0)
            })
        );

        view.selection.selected_index = rows(&setup)
            .iter()
            .position(|r| {
                matches!(
                    r,
                    SettingsRow::AddHook {
                        event: PRE_TOOL_USE_EVENT
                    }
                )
            })
            .expect("pre-tool Add-hook row exists"); // Add hook (pre)
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::OpenHookForm {
                event: PRE_TOOL_USE_EVENT,
                index: None
            })
        );
    }

    #[test]
    fn validate_hook_rejects_invalid_fields() {
        assert_eq!(
            validate_hook("n", "", "", "").unwrap_err(),
            "Command is required."
        );
        assert!(
            validate_hook("n", "((", "exit 2", "")
                .unwrap_err()
                .starts_with("Matcher is not a valid regex"),
            "invalid matcher regex must be rejected"
        );
        assert_eq!(
            validate_hook("n", "", "exit 2", "abc").unwrap_err(),
            "Timeout must be a number of seconds."
        );
    }

    #[test]
    fn validate_hook_builds_persisted_entry() {
        let entry = validate_hook(" block rm ", "", " exit 2 ", "5").expect("valid");
        assert_eq!(entry.name, "block rm");
        assert_eq!(entry.command, "exit 2");
        assert_eq!(entry.timeout, Some(5));

        let entry = validate_hook("", "^fs_read$", "true", "").expect("valid");
        assert_eq!(entry.matcher, "^fs_read$");
        assert_eq!(entry.timeout, None);
    }

    /// VERIFICATION + REGRESSION: every section must end with one blank line
    /// before the next section's description. Standalone switches (no hook
    /// sub-list) used to be glued together because the gap only existed
    /// inside the enabled-hook branch. Also asserts the layout's `y` values
    /// are strictly sequential - a dropped `y += 1` elsewhere (e.g. after
    /// the AddHook row) would make two lines share a row and silently eat a
    /// gap while every successor check still passed.
    #[test]
    fn sections_are_separated_by_a_blank_line() {
        // Both a no-hook layout and one with populated hook sub-lists so
        // hook sections exercise their full Category→Blank→Hook→AddHook→Blank
        // sequence.
        let setups = [
            Setup::default(),
            setup_with_hooks(true, &[("block rm", "exit 2"), ("b", "cmd b")]),
            setup_with_mcp_server("docs", true),
        ];
        for setup in &setups {
            let layout = build_layout(setup, u16::MAX);

            // Strictly sequential y: no duplicate rows, no skipped rows.
            for (i, line) in layout.iter().enumerate() {
                assert_eq!(
                    line.y, i as u16,
                    "layout y must be strictly sequential at index {i}"
                );
            }

            // Every item's description is either the FIRST content of its
            // box (preceded by the opening border) or a later sibling
            // (preceded by exactly one blank line). This holds regardless
            // of whether the previous item ended in a toggle, a hook row
            // or an "+ Add hook" entry.
            let mut saw_a_description = false;
            for line in &layout {
                if matches!(line.line, Line::Description(_)) {
                    saw_a_description = true;
                    // Predecessor check via the sequential-y invariant:
                    // layout[line.y - 1] is the row right above this one.
                    let preceded_by = if line.y >= 1 {
                        Some(&layout[(line.y - 1) as usize].line)
                    } else {
                        None
                    };
                    assert!(
                        matches!(
                            preceded_by,
                            Some(Line::Blank) | Some(Line::SectionBorder { top: true, .. })
                        ),
                        "description at y={} must follow a blank line or an opening border",
                        line.y
                    );
                } else if matches!(
                    line.line,
                    Line::SectionBorder {
                        top: true,
                        title: _
                    }
                ) {
                    saw_a_description = false;
                }
            }
            assert!(saw_a_description, "layout has descriptions to check");
        }
    }

    #[test]
    fn render_shows_sublists_only_when_enabled() {
        let theme = test_theme();
        let area = Rect::new(0, 0, 100, 30);

        // Disabled: only toggles, no sub rows.
        let setup = setup_with_hooks(false, &[("hidden", "gone")]);
        let mut view = SettingsView::new();
        let mut buf = Buffer::empty(area);
        view.render(&mut buf, area, &theme, &setup);
        let all: String = (area.y..area.bottom())
            .map(|y| format!("{}\n", line_text(&buf, area, y)))
            .collect();
        assert!(all.contains("✗ PreToolUse hooks"));
        assert!(all.contains("✗ PostToolUse hooks"));
        assert!(!all.contains("• hidden"));
        assert!(!all.contains("+ Add hook"));

        // Enabled: hooks and the add action appear under each toggle.
        let setup = setup_with_hooks(true, &[("block rm", "exit 2")]);
        let mut view = SettingsView::new();
        let mut buf = Buffer::empty(area);
        view.render(&mut buf, area, &theme, &setup);
        let all: String = (area.y..area.bottom())
            .map(|y| format!("{}\n", line_text(&buf, area, y)))
            .collect();
        assert!(all.contains("✔ PreToolUse hooks"));
        assert!(all.contains("• block rm - exit 2"));
        assert!(all.contains("+ Add hook"));
        assert!(all.contains("PostToolUse hooks"));
    }

    #[test]
    fn mouse_hits_pre_hook_row_only_on_its_line() {
        let theme = test_theme();
        let area = Rect::new(0, 0, 100, 40);
        let setup = setup_with_hooks(true, &[("block rm", "exit 2")]);
        let mut view = SettingsView::new();
        let mut buf = Buffer::empty(area);
        view.render(&mut buf, area, &theme, &setup);

        let hook_y = abs_y(&setup, area, |l| {
            matches!(
                l,
                Line::Hook {
                    event: PRE_TOOL_USE_EVENT,
                    hook: 0
                }
            )
        });
        let desc_y = abs_y(&setup, area, |l| matches!(l, Line::Description(_)));
        // row_x mirrors find_row_for_mouse's centering.
        let row_x = area.x
            + (area
                .width
                .saturating_sub(max_row_width(&setup, area.width) as u16))
                / 2;

        let hook_row = selectable_rows(&setup)
            .iter()
            .position(|r| {
                matches!(
                    r,
                    SettingsRow::Hook {
                        event: PRE_TOOL_USE_EVENT,
                        index: 0
                    }
                )
            })
            .expect("pre-tool hook row exists");
        assert_eq!(
            view.handle_mouse(&mouse_at(row_x + 6, hook_y), area, &setup),
            Some(hook_row)
        );
        // Description line is never clickable.
        assert_eq!(
            view.handle_mouse(&mouse_at(row_x + 6, desc_y), area, &setup),
            None
        );

        // Disabled: the list re-centers; whatever sits under the old hook Y
        // must be a category row - never a phantom hook/add entry.
        let disabled = setup_with_hooks(false, &[("block rm", "exit 2")]);
        let res = view.handle_mouse(&mouse_at(row_x + 6, hook_y), area, &disabled);
        assert!(
            res.is_none()
                || matches!(res, Some(i) if matches!(
                    selectable_rows(&disabled)[i],
                    SettingsRow::Category(_)
                )),
            "disabled layout must not expose hook/add rows, got {res:?}"
        );
        let toggle_y = abs_y(&disabled, area, |l| matches!(l, Line::Category { item: 0 }));
        assert_eq!(
            view.handle_mouse(&mouse_at(row_x + 6, toggle_y), area, &disabled),
            Some(0)
        );
    }

    #[test]
    fn wrap_words_breaks_on_spaces_within_the_width() {
        // Short text stays on one row.
        assert_eq!(wrap_words("one two three", 20), vec!["one two three"]);
        // Breaks happen at spaces; the space is consumed by the break.
        assert_eq!(wrap_words("aaa bb cccc", 7), vec!["aaa bb", "cccc"]);
        // Continuation rows keep words whole, never splitting mid-word.
        assert_eq!(
            wrap_words("alpha beta gamma", 9),
            vec!["alpha", "beta", "gamma"]
        );
        // No trailing space leaks onto the next row.
        assert_eq!(wrap_words("aa bb", 2), vec!["aa", "bb"]);
    }

    #[test]
    fn wrap_words_hard_truncates_only_unbreakable_words() {
        // A single word longer than the limit is cut at the boundary.
        assert_eq!(wrap_words("abcdefgh", 3), vec!["abc", "def", "gh"]);
        // Pending content flushes before the oversized word starts.
        assert_eq!(
            wrap_words("hi abcdefghij", 4),
            vec!["hi", "abcd", "efgh", "ij"]
        );
        // Zero width degrades to a single empty row instead of looping.
        assert_eq!(wrap_words("anything", 0), vec![""]);
        // Multi-column characters count display width, not bytes or chars.
        assert_eq!(
            wrap_words("日本語 テスト", 4),
            vec!["日本", "語", "テス", "ト"]
        );
    }

    /// Narrow terminal: descriptions wrap word-wise onto following rows
    /// instead of being clipped at the right edge, every drawn row stays
    /// inside the width, and mouse hit-testing keeps matching the rendered
    /// (wrapped) layout.
    #[test]
    fn narrow_width_wraps_descriptions_instead_of_clipping() {
        let theme = test_theme();
        // Tall enough that even the last section (General) is on screen:
        // the viewport is sized from the layout itself, so adding a section
        // never clips the bottom box.
        let setup = Setup::default();
        let area = Rect::new(0, 0, 60, content_height(&setup, 60) + 2);
        let mut view = SettingsView::new();
        let mut buf = Buffer::empty(area);
        view.render(&mut buf, area, &theme, &setup);

        // The telemetry description exceeds 60 columns; without wrapping its
        // tail would be cut off at the right edge.
        let all: String = (area.y..area.bottom())
            .map(|y| format!("{}\n", line_text(&buf, area, y)))
            .collect();
        assert!(all.contains("MORPHEUS_TELEMETRY=off"));
        assert!(all.contains("Applies next launch"));
        // No drawn row overflows the terminal width.
        for y in area.y..area.bottom() {
            assert!(
                line_text(&buf, area, y).width() <= area.width as usize,
                "row {y} overflows the {w}-column terminal",
                w = area.width
            );
        }

        // Clicking the Language-servers toggle row (below its wrapped
        // description) still selects it: offset and start_y derive from the
        // same wrapped layout the render used.
        let lsp_catalog = catalog_index("lsp");
        let lsp_index = selectable_rows(&setup)
            .iter()
            .position(|r| matches!(r, SettingsRow::Category(x) if *x == lsp_catalog))
            .expect("lsp category row exists");
        view.selection.selected_index = lsp_index;
        let layout = build_layout(&setup, area.width);
        let row_y = content_start_y(area, &setup)
            + layout
                .iter()
                .find(|l| matches!(l.line, Line::Category { item } if item == lsp_catalog))
                .expect("lsp layout row")
                .y;
        let row_x = area.x
            + (area
                .width
                .saturating_sub(max_row_width(&setup, area.width) as u16))
                / 2;
        assert_eq!(
            view.handle_mouse(&mouse_at(row_x + 4, row_y), area, &setup),
            Some(lsp_index)
        );
    }

    /// The contour must be fully closed: every box's top border starts
    /// with `╭` and ends with `╮`, the bottom border with `╰`/`╯`, and
    /// every row between them carries `│` pillars on both frame columns
    /// (walls exist even on blank and early-`continue` content rows).
    #[test]
    fn section_contours_are_fully_closed() {
        let theme = test_theme();
        let setup = setup_with_hooks(true, &[("block rm", "exit 2")]);
        let area = Rect::new(0, 0, 80, content_height(&setup, 80) + 2);
        let mut view = SettingsView::new();
        let mut buf = Buffer::empty(area);
        view.render(&mut buf, area, &theme, &setup);

        let max_w = max_row_width(&setup, area.width);
        let box_x = area.x + (area.width - max_w as u16) / 2;
        let left = box_x;
        let right = box_x + max_w as u16 - 1;
        let start_y = content_start_y(area, &setup);
        // Corners are read per-cell, not from the trimmed row text: the box
        // is centered, so leading blanks are legitimate and a starts_with
        // would misfire.
        let cell = |x: u16, y: u16| {
            buf.cell((x, y))
                .map(|c| c.symbol().to_string())
                .unwrap_or_default()
        };

        let mut inside = false;
        let mut boxes_seen = 0usize;
        for line in build_layout(&setup, area.width) {
            let y = start_y + line.y;
            match line.line {
                Line::SectionBorder { top: true, .. } => {
                    assert_eq!(cell(left, y), "╭", "open corner missing at y={y}");
                    assert_eq!(cell(right, y), "╮", "open corner missing at y={y}");
                    inside = true;
                    boxes_seen += 1;
                }
                Line::SectionBorder { top: false, .. } => {
                    assert_eq!(cell(left, y), "╰", "close corner missing at y={y}");
                    assert_eq!(cell(right, y), "╯", "close corner missing at y={y}");
                    inside = false;
                }
                _ if inside => {
                    assert_eq!(cell(left, y), "│", "left wall missing at y={y}");
                    assert_eq!(cell(right, y), "│", "right wall missing at y={y}");
                }
                _ => {}
            }
        }
        // Every catalog section must have produced a closed box.
        assert_eq!(boxes_seen, sections().len());
    }

    #[cfg(feature = "listen")]
    #[test]
    fn dictation_rows_open_their_matching_setting() {
        let mut setup = Setup::default();
        let mut view = SettingsView::new();
        for item in STT.items {
            let expected = match item.kind {
                SettingKind::Choice(ChoiceInput::Speech(setting)) => {
                    SettingsAction::OpenSpeechInput(setting)
                }
                SettingKind::Switch(SwitchAction::CorrectDictation) => SettingsAction::ToggleSaved,
                SettingKind::Switch(SwitchAction::NoiseFilter) => SettingsAction::SttConfigChanged,
                _ => panic!("expected dictation setting"),
            };
            view.selection.selected_index = selectable_rows(&setup)
                .iter()
                .position(|r| matches!(r, SettingsRow::Category(x) if *x == catalog_index(item.id)))
                .unwrap();
            assert_eq!(view.activate_selected(&mut setup), Some(expected));
        }
        assert!(setup.stt.correct_transcript);
        assert!(!setup.stt.noise_filter);
    }

    /// Settings → TTS: the switch flips only `auto_generate` (on-demand
    /// speech stays available) and reports the dedicated action so the app
    /// can sync its in-memory `SpeechState`. The voice rows are a single
    /// searchable picker (language + model + speaker) plus the pace, and the
    /// picker row names the configured voice instead of showing a bare id.
    #[cfg(feature = "speak")]
    #[test]
    fn voice_section_toggles_auto_and_opens_picker_and_pace() {
        let mut setup = Setup::default();
        setup.tts.model_dir = "/models/kokoro-multi-lang-v1_0".into();
        setup.tts.speaker = 42;
        setup.tts.language = "pt-br".into();
        assert!(setup.tts.auto_generate);
        assert_eq!(
            cache_choice_value("tts_speaker", &setup).as_deref(),
            Some("pf_dora · Portuguese (Brazil) · Kokoro v1.0")
        );
        assert_eq!(
            choice_value(item_at(catalog_index("tts_speed")), &setup).as_deref(),
            Some("1.00×")
        );
        // The old per-field rows are gone: speaker/language/model dir are
        // edited through the picker, which applies them as one choice.
        assert_eq!(cache_choice_value("voice_speaker", &setup), None);
        assert_eq!(cache_choice_value("voice_language", &setup), None);
        assert_eq!(cache_choice_value("voice_model_dir", &setup), None);

        let mut view = SettingsView::new();
        view.selection.selected_index = selectable_rows(&setup)
            .iter()
            .position(
                |r| matches!(r, SettingsRow::Category(x) if *x == catalog_index("tts_auto_generate")),
            )
            .unwrap();
        assert_eq!(
            view.activate_selected(&mut setup),
            Some(SettingsAction::VoiceAutoToggled)
        );
        assert!(!setup.tts.auto_generate);
        // The activation only flips the persisted flag; persistence and the
        // SpeechState mirror are the caller's job.

        for (id, action) in [
            ("tts_speaker", SettingsAction::OpenVoicePicker),
            (
                "tts_speed",
                SettingsAction::OpenSpeechInput(SpeechSetting::TtsPace),
            ),
            (
                "tts_num_threads",
                SettingsAction::OpenSpeechInput(SpeechSetting::TtsThreads),
            ),
            (
                "tts_idle_timeout_secs",
                SettingsAction::OpenSpeechInput(SpeechSetting::TtsIdleTimeout),
            ),
        ] {
            view.selection.selected_index = selectable_rows(&setup)
                .iter()
                .position(|r| matches!(r, SettingsRow::Category(x) if *x == catalog_index(id)))
                .unwrap();
            assert_eq!(view.activate_selected(&mut setup), Some(action));
        }

        setup.tts.speed = 1.25;
        assert_eq!(
            choice_value(item_at(catalog_index("tts_speed")), &setup).as_deref(),
            Some("1.25×")
        );

        // A bundle outside the published catalogs still names the id rather
        // than pretending a voice it cannot resolve.
        setup.tts.model_dir = "/models/renamed-bundle".into();
        setup.tts.speaker = 7;
        assert_eq!(
            cache_choice_value("tts_speaker", &setup).as_deref(),
            Some("speaker 7")
        );
    }

    /// Visual dump of the rendered screen (run with --nocapture). Ignored
    /// harness for eyeballing the section contours and padding - keep it
    /// when tweaking BOX_PAD or the border geometry.
    #[test]
    #[ignore]
    fn preview_screen() {
        let theme = test_theme();
        let mut setup = setup_with_hooks(true, &[("block rm", "exit 2"), ("b", "cmd b")]);
        setup.routing.summarization_models = vec![morpheus::setup::FallbackEntry {
            provider: "local".into(),
            model: "qwen2.5-coder:7b".into(),
        }];
        let mut view = SettingsView::new();
        let area = Rect::new(0, 0, 80, 46);
        let mut buf = Buffer::empty(area);
        view.render(&mut buf, area, &theme, &setup);
        for y in area.y..area.bottom() {
            println!("{:3}│{}│", y, line_text(&buf, area, y));
        }
    }
}
