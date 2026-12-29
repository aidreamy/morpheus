use morpheus::setup::{
    Setup,
    settings::{POST_TOOL_USE_EVENT, PRE_TOOL_USE_EVENT},
};

use super::{Collection, Editor};

#[cfg(any(feature = "speak", feature = "listen"))]
use morpheus::setup::speech::SpeechSetting;
#[cfg(feature = "listen")]
use morpheus::setup::stt::SttSetting;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Category {
    General,
    Automation,
    Models,
    Servers,
    Environment,
    Integrations,
    WhatsApp,
    #[cfg(feature = "speak")]
    Tts,
    #[cfg(feature = "listen")]
    Stt,
}

pub(super) const CATEGORIES: &[Category] = &[
    Category::General,
    Category::Automation,
    Category::Models,
    Category::Servers,
    Category::Environment,
    Category::Integrations,
    Category::WhatsApp,
    #[cfg(feature = "speak")]
    Category::Tts,
    #[cfg(feature = "listen")]
    Category::Stt,
];

pub(super) struct Setting {
    pub(super) title: &'static str,
    pub(super) description: &'static str,
    pub(super) control: Control,
}

#[derive(Clone, Copy)]
pub(super) enum Control {
    Toggle {
        value: fn(&Setup) -> bool,
        set: fn(&mut Setup, bool),
    },
    Edit(Editor),
    List(Collection),
    GitHubApproval,
    Hooks {
        collection: Collection,
        set: fn(&mut Setup, bool),
    },
}

impl Category {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Automation => "Automation",
            Self::Models => "Models & caching",
            Self::Servers => "Servers",
            Self::Environment => "Environment",
            Self::Integrations => "Integrations",
            Self::WhatsApp => "WhatsApp",
            #[cfg(feature = "speak")]
            Self::Tts => "TTS",
            #[cfg(feature = "listen")]
            Self::Stt => "STT",
        }
    }

    pub(super) fn description(self) -> &'static str {
        match self {
            Self::General => "Privacy and data sharing preferences.",
            Self::Automation => "Configure summarization and actions that run around tool calls.",
            Self::Models => "Manage the context window and provider prompt caches.",
            Self::Servers => "Choose the default station and manage remote stations.",
            Self::Environment => "Configure the editor, skills and language servers.",
            Self::Integrations => {
                "Connect GitHub, tool servers, agent harnesses and model providers."
            }
            Self::WhatsApp => "Control who can reach the agent and how it replies.",
            #[cfg(feature = "speak")]
            Self::Tts => "Choose how Morpheus generates speech.",
            #[cfg(feature = "listen")]
            Self::Stt => "Configure local speech recognition for prompt input.",
        }
    }

    pub(super) fn settings(self) -> &'static [Setting] {
        use Control::{Edit, Hooks, List};
        match self {
            Self::General => {
                const {
                    &[Setting::toggle(
                        "Telemetry",
                        "Share anonymous terminal usage aggregates. Applies on next launch. MORPHEUS_TELEMETRY can override this preference.",
                        |setup| setup.telemetry,
                        |setup, enabled| setup.telemetry = enabled,
                    )]
                }
            }
            Self::Automation => {
                const {
                    &[
                        Setting::new(
                            "Summarization models",
                            "Models are tried in order when compacting context. An empty list uses the active agent model.",
                            List(Collection::Models),
                        ),
                        Setting::new(
                            "PreToolUse hooks",
                            "Run shell commands before tool calls.",
                            Hooks {
                                collection: Collection::Hooks(PRE_TOOL_USE_EVENT),
                                set: |setup, enabled| setup.hooks.pre_tool_use_enabled = enabled,
                            },
                        ),
                        Setting::new(
                            "PostToolUse hooks",
                            "Run shell commands after successful tool calls.",
                            Hooks {
                                collection: Collection::Hooks(POST_TOOL_USE_EVENT),
                                set: |setup, enabled| setup.hooks.post_tool_use_enabled = enabled,
                            },
                        ),
                        #[cfg(feature = "onnx")]
                        Setting::toggle(
                            "Termination checkup",
                            "Use a local decision model to review ambiguous stops before the agent ends its turn.",
                            |setup| setup.decision.termination.enabled,
                            |setup, enabled| setup.decision.termination.enabled = enabled,
                        ),
                        #[cfg(feature = "onnx")]
                        Setting::new(
                            "Decision model",
                            "Checkpoint used by the termination checkup.",
                            Edit(Editor::DecisionModel),
                        ),
                        #[cfg(feature = "onnx")]
                        Setting::new(
                            "Checkup minimum confidence",
                            "Minimum confidence that a turn is unfinished before the checkup resumes it.",
                            Edit(Editor::Confidence),
                        ),
                    ]
                }
            }
            Self::Models => {
                const {
                    &[
                        Setting::new(
                            "Anthropic cache TTL",
                            "Prompt-cache lifetime. Writes for a one-hour cache cost twice the base input price.",
                            Edit(Editor::AnthropicCache),
                        ),
                        Setting::new(
                            "OpenAI cache retention",
                            "Use the provider default or request 24-hour prompt-cache retention.",
                            Edit(Editor::OpenAiCache),
                        ),
                        Setting::toggle(
                            "Effective context",
                            "Use the model’s recommended context budget before reaching its full window.",
                            |setup| setup.effective_context,
                            |setup, enabled| setup.effective_context = enabled,
                        ),
                    ]
                }
            }
            Self::Servers => {
                const {
                    &[
                        Setting::new(
                            "Default station",
                            "Server used when a new session starts.",
                            Edit(Editor::DefaultStation),
                        ),
                        Setting::new(
                            "Remote stations",
                            "Remote servers reachable over WSS. Tokens are stored in the OS keyring.",
                            List(Collection::Stations),
                        ),
                    ]
                }
            }
            Self::Environment => {
                const {
                    &[
                        Setting::new(
                            "Editor",
                            "Command the terminal file explorer uses to open files.",
                            Edit(Editor::EditorCommand),
                        ),
                        Setting::new(
                            "Skill directories",
                            "Directories where the skills tools discover SKILL.md files.",
                            Edit(Editor::SkillDirs),
                        ),
                        Setting::toggle(
                            "Search skill directories recursively",
                            "Discover skills in nested directories.",
                            |setup| setup.skills.recursive,
                            |setup, enabled| setup.skills.recursive = enabled,
                        ),
                        Setting::toggle(
                            "Language servers",
                            "Enable language servers (LSP) for diagnostics, hover information and symbols.",
                            |setup| setup.lsp,
                            |setup, enabled| setup.lsp = enabled,
                        ),
                    ]
                }
            }
            Self::Integrations => {
                const {
                    &[
                        Setting::new(
                            "MCP servers",
                            "External tool servers connected over stdio or HTTP.",
                            List(Collection::Mcp),
                        ),
                        Setting::new(
                            "ACP agents",
                            "Custom subagent harnesses launched through the Agent Client Protocol.",
                            List(Collection::Agents),
                        ),
                        Setting::new(
                            "Custom providers",
                            "OpenAI-compatible model endpoints registered by URL.",
                            List(Collection::Providers),
                        ),
                        Setting::new(
                            "GitHub repository",
                            "Repository for /issues. Leave blank to use the chat’s GitHub origin.",
                            Edit(Editor::GitHubRepository),
                        ),
                        Setting::new(
                            "GitHub account",
                            "Connect an account or manage the access token for /issues in the OS keyring.",
                            Edit(Editor::GitHubAccount),
                        ),
                        Setting::new(
                            "Always ask for GitHub approval",
                            "Require approval for every GitHub report. Turn off to use the allowlist.",
                            Control::GitHubApproval,
                        ),
                        Setting::new(
                            "Issues destination",
                            "Where to send reports from /issues.",
                            Edit(Editor::Issues(
                                morpheus::github::issues::routing::Setting::Destination,
                            )),
                        ),
                        Setting::new(
                            "Issues harness",
                            "Morpheus is the default. Manage the Auto fallback chain in the terminal’s /router → Fallback Issues.",
                            Edit(Editor::Issues(
                                morpheus::github::issues::routing::Setting::Harness,
                            )),
                        ),
                        Setting::new(
                            "Issues mode",
                            "Direct external background runs support Build and Yolo. In Build, requests that need approval are declined.",
                            Edit(Editor::Issues(
                                morpheus::github::issues::routing::Setting::Mode,
                            )),
                        ),
                        Setting::toggle(
                            "OpenCode native transport",
                            "Use OpenCode’s native server. Turn off to use ACP. Applies on next launch.",
                            |setup| !setup.native_transport.overrides().opencode_acp,
                            |setup, enabled| setup.native_transport.opencode = transport(enabled),
                        ),
                        Setting::toggle(
                            "Kilo native transport",
                            "Use Kilo’s native server. Turn off to use ACP. Applies on next launch.",
                            |setup| !setup.native_transport.overrides().kilo_acp,
                            |setup, enabled| setup.native_transport.kilo = transport(enabled),
                        ),
                    ]
                }
            }
            Self::WhatsApp => {
                const {
                    &[
                        Setting::toggle(
                            "Self-chat",
                            "Answer messages the account sends to its own chat.",
                            |setup| setup.whatsapp.self_chat,
                            |setup, enabled| setup.whatsapp.self_chat = enabled,
                        ),
                        Setting::new(
                            "Allowed contacts",
                            "Contacts who can use the agent in one-to-one chats.",
                            List(Collection::Contacts),
                        ),
                        Setting::new(
                            "Allowed groups",
                            "Groups that can use the agent.",
                            List(Collection::Groups),
                        ),
                        Setting::toggle(
                            "Humanized replies",
                            "Show a typing indicator while an agent works. The /human command overrides this per chat.",
                            |setup| setup.whatsapp.humanize,
                            |setup, enabled| setup.whatsapp.humanize = enabled,
                        ),
                    ]
                }
            }
            #[cfg(feature = "listen")]
            Self::Stt => {
                const {
                    &[
                        Setting::toggle(
                            "Correct dictation",
                            "Use the prompt corrector for recognized speech. Keep the original on failure.",
                            |setup| setup.stt.correct_transcript,
                            |setup, enabled| setup.stt.correct_transcript = enabled,
                        ),
                        Setting::toggle(
                            "Noise filter",
                            morpheus::setup::stt::NOISE_FILTER_HINT,
                            |setup| setup.stt.noise_filter,
                            |setup, enabled| setup.stt.noise_filter = enabled,
                        ),
                        Setting::stt(SttSetting::ModelDir),
                        Setting::stt(SttSetting::Language),
                        Setting::stt(SttSetting::Precision),
                        Setting::stt(SttSetting::VadModel),
                        Setting::stt(SttSetting::NumThreads),
                        Setting::stt(SttSetting::IdleTimeout),
                    ]
                }
            }
            #[cfg(feature = "speak")]
            Self::Tts => {
                const {
                    &[
                        Setting::toggle(
                            "Auto-generate",
                            "Generate an audio version of each final answer.",
                            |setup| setup.tts.auto_generate,
                            |setup, enabled| setup.tts.auto_generate = enabled,
                        ),
                        Setting::new(
                            "Speaker",
                            "Choose a voice by name, language or model bundle.",
                            Edit(Editor::Speaker),
                        ),
                        Setting::speech(SpeechSetting::TtsPace),
                        Setting::speech(SpeechSetting::TtsThreads),
                        Setting::speech(SpeechSetting::TtsIdleTimeout),
                    ]
                }
            }
        }
    }
}

impl Setting {
    const fn new(title: &'static str, description: &'static str, control: Control) -> Self {
        Self {
            title,
            description,
            control,
        }
    }

    #[cfg(feature = "listen")]
    const fn stt(setting: SttSetting) -> Self {
        Self::speech(SpeechSetting::Stt(setting))
    }

    #[cfg(any(feature = "speak", feature = "listen"))]
    const fn speech(setting: SpeechSetting) -> Self {
        Self::new(
            setting.label(),
            setting.hint(),
            Control::Edit(Editor::Speech(setting)),
        )
    }

    const fn toggle(
        title: &'static str,
        description: &'static str,
        value: fn(&Setup) -> bool,
        set: fn(&mut Setup, bool),
    ) -> Self {
        Self::new(title, description, Control::Toggle { value, set })
    }

    pub(super) fn matches(&self, category: Category, query: &str) -> bool {
        let text =
            format!("{} {} {}", category.title(), self.title, self.description).to_lowercase();
        query.split_whitespace().all(|word| text.contains(word))
    }
}

fn transport(native: bool) -> String {
    if native { String::new() } else { "acp".into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_respects_compiled_features() {
        let matching = |query| {
            CATEGORIES
                .iter()
                .copied()
                .flat_map(|category| {
                    category
                        .settings()
                        .iter()
                        .map(move |setting| (category, setting))
                })
                .filter(|(category, setting)| setting.matches(*category, query))
                .count()
        };

        assert_ne!(matching("lsp"), 0);
        assert_eq!(matching("termination checkup") != 0, cfg!(feature = "onnx"));
        assert_eq!(matching("speech pace") != 0, cfg!(feature = "speak"));
    }
}
