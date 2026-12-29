use morpheus::{
    ModelEntry,
    github::{
        issues::{self, routing},
        oauth,
    },
    mcp::build_mcp_entry,
    providers::provider_env_var_name,
    setup::{
        CustomProviderFamily, FallbackEntry, Setup, SkillsConfig, WhatsAppEntry,
        format_cache_duration, parse_cache_duration,
        settings::{hook_entries, validate_acp_agent, validate_custom_provider, validate_hook},
        stations::{StationFields, StationRow, validate_token},
    },
};

#[cfg(any(feature = "speak", feature = "listen"))]
use morpheus::setup::speech::SpeechSetting;

use super::super::ProviderChange;
use super::{
    Collection,
    collection::{provider_account_used, publish_providers},
    credential::{Account, Update},
};

#[derive(Clone, Copy)]
pub(super) enum Editor {
    DefaultStation,
    AnthropicCache,
    OpenAiCache,
    EditorCommand,
    SkillDirs,
    GitHubRepository,
    GitHubAccount,
    Issues(routing::Setting),
    #[cfg(feature = "onnx")]
    DecisionModel,
    #[cfg(feature = "onnx")]
    Confidence,
    #[cfg(feature = "speak")]
    Speaker,
    #[cfg(any(feature = "speak", feature = "listen"))]
    Speech(SpeechSetting),
    Record(Collection, Option<usize>),
    Remove(Collection, usize),
}

pub(super) struct Field {
    pub(super) label: &'static str,
    pub(super) hint: &'static str,
    pub(super) value: String,
    pub(super) secret: bool,
}

impl Field {
    fn new(label: &'static str, hint: &'static str, value: impl Into<String>) -> Self {
        Self {
            label,
            hint,
            value: value.into(),
            secret: false,
        }
    }

    fn secret(hint: &'static str) -> Self {
        Self {
            secret: true,
            ..Self::new("API key", hint, "")
        }
    }
}

#[derive(Clone)]
pub(super) enum Choice {
    Model(ModelEntry),
    Station(StationRow),
    Issues(routing::Choice, String),
    #[cfg(feature = "onnx")]
    Decision(morpheus::setup::DecisionModel),
    #[cfg(feature = "speak")]
    Voice(morpheus::setup::voice::VoiceChoice),
}

impl Choice {
    pub(super) fn label(&self) -> &str {
        match self {
            Self::Model(entry) => &entry.model,
            Self::Station(row) => &row.label,
            Self::Issues(_, label) => label,
            #[cfg(feature = "onnx")]
            Self::Decision(model) => model.display_name(),
            #[cfg(feature = "speak")]
            Self::Voice(voice) => &voice.name,
        }
    }

    pub(super) fn detail(&self) -> String {
        match self {
            Self::Model(entry) => entry.provider.clone(),
            Self::Station(row) => format!("{} · {}", row.id, row.detail),
            Self::Issues(choice, _) => choice.description().into(),
            #[cfg(feature = "onnx")]
            Self::Decision(model) => model.kind_name().to_owned(),
            #[cfg(feature = "speak")]
            Self::Voice(voice) => format!(
                "{} · {} · {}",
                voice.language_label, voice.model, voice.gender
            ),
        }
    }

    pub(super) fn available(&self) -> bool {
        match self {
            #[cfg(feature = "speak")]
            Self::Voice(voice) => !voice.needs_phonemize || cfg!(feature = "speak-phonemize"),
            _ => true,
        }
    }

    pub(super) fn matches(&self, query: &str) -> bool {
        let text = format!("{} {}", self.label(), self.detail()).to_lowercase();
        query.split_whitespace().all(|word| text.contains(word))
    }
}

pub(super) enum EditBody {
    Fields(Vec<Field>),
    Picker {
        placeholder: &'static str,
        choices: Vec<Choice>,
    },
    Confirm(String),
    GitHubAccount,
}

#[derive(Default)]
pub(super) struct Effects {
    pub(super) model: Option<ModelEntry>,
    pub(super) provider_change: Option<ProviderChange>,
    pub(super) registry: Option<Collection>,
    pub(super) credential: Option<Update>,
    pub(super) cleanup: Option<super::collection::Cleanup>,
    #[cfg(feature = "speak")]
    pub(super) restart_tts: bool,
    #[cfg(feature = "listen")]
    pub(super) restart_stt: bool,
}

impl Editor {
    pub(super) fn action_label(self, setup: &Setup, github_account: Option<bool>) -> &'static str {
        match self {
            Self::DefaultStation => "Change",
            Self::AnthropicCache if setup.cache.anthropic_ttl_min == 0 => "Add",
            Self::OpenAiCache if setup.cache.openai_retention_min == 0 => "Add",
            Self::EditorCommand if setup.editor.is_empty() => "Add",
            Self::GitHubRepository if setup.github.repository.is_empty() => "Add",
            Self::SkillDirs if setup.skills.dirs.is_empty() => "Add",
            Self::Issues(_) => "Change",
            Self::GitHubAccount => match github_account {
                Some(true) => "Edit",
                Some(false) => "Add",
                None => "Manage",
            },
            _ => "Edit",
        }
    }

    pub(super) fn value(self, setup: &Setup) -> String {
        match self {
            Self::DefaultStation => setup
                .stations
                .rows()
                .find(|row| row.id == setup.stations.default)
                .map_or_else(|| setup.stations.default.clone(), |row| row.label),
            Self::AnthropicCache => format_cache_duration(setup.cache.anthropic_ttl_min),
            Self::OpenAiCache => format_cache_duration(setup.cache.openai_retention_min),
            Self::EditorCommand if setup.editor.is_empty() => "Auto".into(),
            Self::EditorCommand => setup.editor.clone(),
            Self::GitHubRepository if setup.github.repository.is_empty() => "Project origin".into(),
            Self::GitHubRepository => setup.github.repository.clone(),
            Self::Issues(routing::Setting::Harness) => setup.github.delegation.harness_value(),
            Self::Issues(setting) => setting.current(&setup.github.delegation).label(),
            Self::GitHubAccount if oauth::sign_in_available() => {
                "GitHub sign-in or access token".into()
            }
            Self::GitHubAccount => "Access token".into(),
            Self::SkillDirs if setup.skills.dirs.is_empty() => SkillsConfig::default_dir(),
            Self::SkillDirs => setup.skills.dirs.join(":"),
            #[cfg(feature = "onnx")]
            Self::DecisionModel => setup.decision.model.display_name().into(),
            #[cfg(feature = "onnx")]
            Self::Confidence => {
                format!("{:.0}%", setup.decision.termination.min_confidence * 100.0)
            }
            #[cfg(feature = "speak")]
            Self::Speaker => voice_summary(&setup.tts),
            #[cfg(any(feature = "speak", feature = "listen"))]
            Self::Speech(setting) => setting.summary(setup),
            Self::Record(..) | Self::Remove(..) => unreachable!("lists render their own controls"),
        }
    }

    pub(super) fn title(self) -> String {
        match self {
            Self::DefaultStation => "Default station".into(),
            Self::AnthropicCache => "Anthropic cache TTL".into(),
            Self::OpenAiCache => "OpenAI cache retention".into(),
            Self::EditorCommand => "Editor command".into(),
            Self::SkillDirs => "Skill directories".into(),
            Self::GitHubRepository => "GitHub repository".into(),
            Self::GitHubAccount => "GitHub account".into(),
            Self::Issues(setting) => setting.title().into(),
            #[cfg(feature = "onnx")]
            Self::DecisionModel => "Decision model".into(),
            #[cfg(feature = "onnx")]
            Self::Confidence => "Checkup minimum confidence".into(),
            #[cfg(feature = "speak")]
            Self::Speaker => "Choose a speaker".into(),
            #[cfg(any(feature = "speak", feature = "listen"))]
            Self::Speech(setting) => setting.label().into(),
            Self::Record(Collection::Models, _) => "Choose a summarization model".into(),
            Self::Record(collection, index) => {
                format!(
                    "{} {}",
                    if index.is_some() { "Edit" } else { "Add" },
                    collection.noun()
                )
            }
            Self::Remove(collection, _) => format!("Remove {}", collection.noun()),
        }
    }

    pub(super) fn is_current(self, choice: &Choice, setup: &Setup) -> bool {
        match (self, choice) {
            (Self::DefaultStation, Choice::Station(row)) => setup.stations.default == row.id,
            (Self::Issues(setting), Choice::Issues(choice, _)) => {
                setting.current(&setup.github.delegation) == *choice
            }
            (Self::Record(Collection::Models, Some(index)), Choice::Model(entry)) => setup
                .routing
                .summarization_models
                .get(index)
                .is_some_and(|current| {
                    current.provider == entry.provider && current.model == entry.model
                }),
            #[cfg(feature = "onnx")]
            (Self::DecisionModel, Choice::Decision(model)) => {
                !matches!(
                    setup.decision.model,
                    morpheus::setup::DecisionModel::Custom { .. }
                ) && setup.decision.model.kind_name() == model.kind_name()
            }
            #[cfg(feature = "speak")]
            (Self::Speaker, Choice::Voice(voice)) => {
                voice.model_dir.is_none() && voice.speaker == setup.tts.speaker
            }
            _ => false,
        }
    }

    pub(super) fn body(self, setup: &Setup) -> EditBody {
        let fields = match self {
            Self::DefaultStation => {
                return EditBody::Picker {
                    placeholder: "Search stations",
                    choices: setup.stations.rows().map(Choice::Station).collect(),
                };
            }
            Self::AnthropicCache => vec![Field::new(
                "Duration",
                "Default, 5m, or 1h",
                self.value(setup),
            )],
            Self::OpenAiCache => vec![Field::new("Duration", "Default or 24h", self.value(setup))],
            Self::EditorCommand => vec![Field::new(
                "Command",
                "Auto (nvim, vim, nano)",
                &setup.editor,
            )],
            Self::GitHubRepository => vec![Field::new(
                "Repository",
                "owner/repository (blank for origin)",
                &setup.github.repository,
            )],
            Self::GitHubAccount => return EditBody::GitHubAccount,
            Self::Issues(setting) => {
                return EditBody::Picker {
                    placeholder: "Search choices",
                    choices: setting
                        .choices(&setup.github.delegation)
                        .into_iter()
                        .map(|choice| {
                            let label = choice.label();
                            Choice::Issues(choice, label)
                        })
                        .collect(),
                };
            }
            Self::SkillDirs => vec![Field::new(
                "Paths separated by colons",
                "~/.skills",
                setup.skills.dirs.join(":"),
            )],
            #[cfg(feature = "onnx")]
            Self::DecisionModel => {
                use morpheus::setup::DecisionModel::*;
                return EditBody::Picker {
                    placeholder: "Search checkpoints",
                    choices: [English, Multilingual, TypedDecisions]
                        .into_iter()
                        .map(Choice::Decision)
                        .collect(),
                };
            }
            #[cfg(feature = "onnx")]
            Self::Confidence => vec![Field::new(
                "Confidence from 0 to 1",
                "Default (0.75)",
                setup.decision.termination.min_confidence.to_string(),
            )],
            #[cfg(feature = "speak")]
            Self::Speaker => {
                return EditBody::Picker {
                    placeholder: "Search voices or languages",
                    choices: morpheus::setup::voice::voice_choices(&setup.tts.model_dir)
                        .into_iter()
                        .map(Choice::Voice)
                        .collect(),
                };
            }
            #[cfg(any(feature = "speak", feature = "listen"))]
            Self::Speech(setting) => vec![Field::new(
                setting.label(),
                setting.hint(),
                setting.input(setup),
            )],
            Self::Record(Collection::GitHubAllowlist, _) => vec![Field::new(
                "GitHub identities",
                "user:123, bot:456, app:789",
                "",
            )],
            Self::Record(Collection::Models, _) => {
                return EditBody::Picker {
                    placeholder: "Search models or providers",
                    choices: Vec::new(),
                };
            }
            Self::Record(Collection::Hooks(event), index) => {
                let entry = index.and_then(|index| hook_entries(setup, event).get(index));
                vec![
                    Field::new("Name", "Optional", entry.map_or("", |entry| &entry.name)),
                    Field::new(
                        "Tool matcher",
                        "Optional regular expression",
                        entry.map_or("", |entry| &entry.matcher),
                    ),
                    Field::new(
                        "Shell command",
                        "Command to run",
                        entry.map_or("", |entry| &entry.command),
                    ),
                    Field::new(
                        "Timeout in seconds",
                        "Default (30)",
                        entry
                            .and_then(|entry| entry.timeout)
                            .map_or_else(String::new, |secs| secs.to_string()),
                    ),
                ]
            }
            Self::Record(Collection::Mcp, _) => vec![
                Field::new("Server name", "Name", ""),
                Field::new("Endpoint", "HTTP URL or stdio command", ""),
                Field::new("HTTP timeout in seconds", "Default (30)", ""),
                Field::secret("Optional key or $ENV_VAR for HTTP"),
            ],
            Self::Record(Collection::Agents, index) => {
                let entry = index.and_then(|index| setup.acp_agents.get(index));
                vec![
                    Field::new(
                        "Agent name",
                        "Single word",
                        entry.map_or("", |entry| &entry.name),
                    ),
                    Field::new(
                        "Launch command",
                        "Executable and arguments",
                        entry.map_or("", |entry| &entry.command),
                    ),
                ]
            }
            Self::Record(Collection::Stations, index) => {
                let entry = index.and_then(|index| setup.stations.remote.get(index));
                vec![
                    Field::new(
                        "Label",
                        "Name shown in the station picker",
                        entry.map_or("", |entry| &entry.label),
                    ),
                    Field::new(
                        "ID",
                        "Lowercase letters, digits, - or _",
                        entry.map_or("", |entry| &entry.id),
                    ),
                    Field::new(
                        "WSS endpoint",
                        "wss://host/rpc",
                        entry.map_or("", |entry| &entry.endpoint),
                    ),
                    Field::new(
                        "Installation ID",
                        "32 hex characters from server startup",
                        entry.map_or("", |entry| &entry.identity.installation_id),
                    ),
                    Field::new(
                        "Workspace ID",
                        "32 hex characters from server startup",
                        entry.map_or("", |entry| &entry.identity.workspace_id),
                    ),
                    Field::new(
                        "CA certificate",
                        "Optional PEM file; blank uses system roots",
                        entry.map_or("", |entry| &entry.ca_certificate),
                    ),
                    Field::secret("Required for a new station; blank keeps the stored token"),
                ]
            }
            Self::Record(Collection::Providers, index) => {
                let entry = index.and_then(|index| setup.custom_providers.get(index));
                let model = entry
                    .filter(|entry| setup.model.provider == entry.name)
                    .map_or("", |_| &setup.model.model);
                vec![
                    Field::new(
                        "Provider name",
                        "Single word",
                        entry.map_or("", |entry| &entry.name),
                    ),
                    Field::new(
                        "OpenAI-compatible base URL",
                        "https://example.com/v1",
                        entry.map_or("", |entry| &entry.base_url),
                    ),
                    Field::new("Model ID to select", "Optional", model),
                    Field::secret("Optional · stored in the OS keyring"),
                ]
            }
            Self::Record(collection @ (Collection::Contacts | Collection::Groups), _) => {
                let caption = if collection == Collection::Contacts {
                    "Contact IDs"
                } else {
                    "Group IDs"
                };
                vec![Field::new(
                    caption,
                    "Separate multiple entries with commas",
                    "",
                )]
            }
            Self::Remove(collection, index) => {
                let entry = &collection.entries(setup)[index];
                let suffix = if matches!(
                    collection,
                    Collection::Providers | Collection::Mcp | Collection::Stations
                ) {
                    " Its saved API key will also be removed."
                } else {
                    ""
                };
                return EditBody::Confirm(format!(
                    "Remove “{}” from Settings?{suffix}",
                    entry.title
                ));
            }
        };
        EditBody::Fields(fields)
    }

    pub(super) fn apply(
        self,
        previous: &Setup,
        setup: &mut Setup,
        values: &[String],
        choice: Option<Choice>,
    ) -> Result<Effects, String> {
        let mut effects = Effects::default();
        let value = || values[0].trim();
        match self {
            Self::DefaultStation => {
                let Some(Choice::Station(row)) = choice else {
                    return Err("Choose a default station.".into());
                };
                setup.stations.default = row.id;
                setup.stations.validate()?;
            }
            Self::AnthropicCache => {
                setup.cache.anthropic_ttl_min = parse_cache_duration(value())?.unwrap_or_default()
            }
            Self::OpenAiCache => {
                setup.cache.openai_retention_min =
                    parse_cache_duration(value())?.unwrap_or_default()
            }
            Self::EditorCommand => setup.editor = value().into(),
            Self::GitHubRepository => {
                if setup.github.repository != previous.github.repository {
                    return Err("The repository changed in another view. Reopen the editor.".into());
                }
                setup.github.repository = issues::repository_override(value())?;
            }
            Self::Issues(setting) => {
                let Some(Choice::Issues(choice, _)) = choice else {
                    return Err("Choose an Issues setting.".into());
                };
                if setting.current(&setup.github.delegation)
                    != setting.current(&previous.github.delegation)
                {
                    return Err("Issues settings changed. Reopen the chooser.".into());
                }
                choice.apply(&mut setup.github.delegation);
            }
            Self::GitHubAccount => unreachable!("the GitHub account editor uses the OS keyring"),
            Self::Record(Collection::GitHubAllowlist, _) => {
                let added = issues::parse_allowlist(value())?;
                if added.is_empty() {
                    return Err("Enter at least one GitHub identity.".into());
                }
                issues::extend_allowlist(&mut setup.github.allowlist, added);
            }
            Self::SkillDirs => {
                setup.skills.dirs = value()
                    .split(':')
                    .map(str::trim)
                    .filter(|path| !path.is_empty())
                    .map(str::to_owned)
                    .collect()
            }
            #[cfg(feature = "onnx")]
            Self::Confidence => {
                setup.decision.termination.min_confidence =
                    if value().is_empty() || value().eq_ignore_ascii_case("default") {
                        morpheus::setup::TerminationDecision::default().min_confidence
                    } else {
                        let confidence = value()
                            .parse::<f64>()
                            .ok()
                            .filter(|value| value.is_finite())
                            .ok_or("Enter a number between 0 and 1.")?;
                        confidence.clamp(0.0, 1.0)
                    };
            }
            #[cfg(feature = "onnx")]
            Self::DecisionModel => {
                let Some(Choice::Decision(model)) = choice else {
                    return Err("Choose a decision model.".into());
                };
                setup.decision.model = model;
            }
            #[cfg(feature = "speak")]
            Self::Speaker => {
                let Some(Choice::Voice(voice)) = choice else {
                    return Err("Choose a speaker.".into());
                };
                voice.apply(&mut setup.tts);
                effects.restart_tts = true;
            }
            #[cfg(any(feature = "speak", feature = "listen"))]
            Self::Speech(setting) => {
                let before = setting.input(setup);
                setting.apply(setup, value())?;
                let changed = before != setting.input(setup);
                #[cfg(feature = "speak")]
                {
                    effects.restart_tts = changed && setting.is_tts();
                }
                #[cfg(feature = "listen")]
                {
                    effects.restart_stt = changed && !setting.is_tts();
                }
            }
            Self::Record(collection, index) => {
                if index.is_some() {
                    collection.matches_disk(previous, setup)?;
                }
                effects = save_record(collection, index, setup, values, choice)?;
            }
            Self::Remove(collection, index) => {
                collection.matches_disk(previous, setup)?;
                if collection == Collection::Providers {
                    let previous = setup.custom_providers[index].name.clone();
                    if setup.model.provider == previous {
                        setup.model = morpheus::setup::Model::default();
                    }
                    effects.provider_change = Some(ProviderChange {
                        previous,
                        replacement: None,
                    });
                }
                effects.cleanup = Some(collection.remove(setup, index));
            }
        }
        Ok(effects)
    }
}

fn save_record(
    collection: Collection,
    index: Option<usize>,
    setup: &mut Setup,
    values: &[String],
    choice: Option<Choice>,
) -> Result<Effects, String> {
    let mut effects = Effects::default();
    match collection {
        Collection::GitHubAllowlist => {
            unreachable!("GitHub identities are handled by Editor::apply")
        }
        Collection::Models => {
            let Some(Choice::Model(entry)) = choice else {
                return Err("Choose a model.".into());
            };
            upsert(
                &mut setup.routing.summarization_models,
                index,
                FallbackEntry {
                    provider: entry.provider,
                    model: entry.model,
                },
            );
        }
        Collection::Stations => {
            let station = setup.stations.validate_station_fields(
                StationFields {
                    label: &values[0],
                    id: &values[1],
                    endpoint: &values[2],
                    installation_id: &values[3],
                    workspace_id: &values[4],
                    ca_certificate: &values[5],
                },
                index,
            )?;
            let token = values[6].trim();
            if index.is_none() && token.is_empty() {
                return Err("An auth token is required for a new station.".into());
            }
            if !token.is_empty() {
                validate_token(token)?;
            }
            if let Some(index) = index
                && setup.stations.default == setup.stations.remote[index].id
            {
                setup.stations.default = station.id.clone();
            }
            let credential_ref = station.credential_ref.clone();
            upsert(&mut setup.stations.remote, index, station);
            setup.stations.validate()?;
            if !token.is_empty() {
                effects.credential = Some(Update {
                    account: Account::Station(credential_ref),
                    secret: Some(token.to_owned()),
                    previous_account: None,
                });
            }
        }
        Collection::Hooks(event) => {
            if !setup.hooks.is_event_enabled(event) {
                return Err("Enable these hooks before editing the list.".into());
            }
            let entry = validate_hook(&values[0], &values[1], &values[2], &values[3])?;
            upsert(
                setup.hooks.events.entry(event.into()).or_default(),
                index,
                entry,
            );
        }
        Collection::Mcp => {
            let draft = build_mcp_entry(&values[0], &values[1], &values[2], &values[3])?;
            if setup
                .mcp
                .servers
                .iter()
                .any(|server| server.name == draft.entry.name)
            {
                return Err("A server with this name is already registered.".into());
            }
            effects.credential = draft.secret.map(|key| Update {
                account: Account::Mcp(draft.entry.name.clone()),
                secret: Some(key),
                previous_account: None,
            });
            setup.mcp.servers.push(draft.entry);
        }
        Collection::Agents => {
            let entry = validate_acp_agent(&values[0], &values[1], &setup.acp_agents, index)?;
            upsert(&mut setup.acp_agents, index, entry);
            morpheus_agents::acp::register_custom_agents(&setup.acp_agent_pairs())?;
            effects.registry = Some(collection);
        }
        Collection::Providers => {
            let entry = validate_custom_provider(
                &values[0],
                &values[1],
                CustomProviderFamily::default().label(),
                &setup.custom_providers,
                index,
            )?;
            let provider = entry.name.clone();
            let old_name = index.map(|index| setup.custom_providers[index].name.clone());
            let previous_env = old_name.as_deref().map(provider_env_var_name);
            if let Some(previous) = old_name.as_ref().filter(|previous| **previous != provider) {
                effects.provider_change = Some(ProviderChange {
                    previous: previous.clone(),
                    replacement: Some(provider.clone()),
                });
            }
            let env_var = provider_env_var_name(&provider);
            let api_key = values[3].trim();
            if (old_name.as_deref() != Some(provider.as_str()) || !api_key.is_empty())
                && provider_account_used(setup, &env_var, index)
            {
                return Err(format!(
                    "Another provider already uses the credential account {env_var}."
                ));
            }
            let previous_account = previous_env
                .filter(|old| *old != env_var && !provider_account_used(setup, old, index));
            upsert(&mut setup.custom_providers, index, entry);
            publish_providers(setup)?;
            if !api_key.is_empty() || previous_account.is_some() {
                effects.credential = Some(Update {
                    account: Account::Provider(env_var),
                    secret: (!api_key.is_empty()).then(|| api_key.to_owned()),
                    previous_account,
                });
            }
            effects.registry = Some(collection);

            let model = values[2].trim();
            if !model.is_empty() && (setup.model.provider != provider || setup.model.model != model)
            {
                setup.model.provider = provider.clone();
                setup.model.model = model.into();
                setup.model.reasoning = None;
                effects.model = Some(ModelEntry {
                    provider,
                    model: model.into(),
                });
            } else if old_name.as_ref() == Some(&setup.model.provider) {
                setup.model.provider = provider;
            }
        }
        Collection::Contacts | Collection::Groups => {
            let entries = collection.allowlist_mut(setup);
            let ids = values[0]
                .split(',')
                .map(str::trim)
                .filter(|id| !id.is_empty());
            for id in ids {
                if !entries.iter().any(|entry| entry.id == id) {
                    entries.push(WhatsAppEntry::new(id));
                }
            }
        }
    }
    Ok(effects)
}

fn upsert<T>(entries: &mut Vec<T>, index: Option<usize>, entry: T) {
    if let Some(index) = index {
        entries[index] = entry;
    } else {
        entries.push(entry);
    }
}

#[cfg(feature = "speak")]
fn voice_summary(voice: &morpheus::setup::TtsConfig) -> String {
    let dir = morpheus::setup::voice::model_dir_path(&voice.model_dir);
    morpheus::speak::voice_entry(&dir, voice.speaker).map_or_else(
        || format!("Speaker {}", voice.speaker),
        |entry| format!("{} · {}", entry.name, entry.language_label),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "listen")]
    #[test]
    fn dictation_editor_applies_valid_values_and_requests_a_restart() {
        let initial = Setup::default();
        let mut setup = initial.clone();
        let editor = Editor::Speech(SpeechSetting::Stt(
            morpheus::setup::stt::SttSetting::Precision,
        ));
        assert!(
            editor
                .apply(&initial, &mut setup, &["fp16".into()], None)
                .is_err()
        );
        assert_eq!(setup.stt, initial.stt);

        let effects = editor
            .apply(&initial, &mut setup, &["fp32".into()], None)
            .unwrap();
        assert!(effects.restart_stt);
        assert_eq!(editor.value(&setup), "fp32");

        let unchanged = editor
            .apply(&initial, &mut setup, &["fp32".into()], None)
            .unwrap();
        assert!(!unchanged.restart_stt);
    }

    #[cfg(feature = "speak")]
    #[test]
    fn tts_threads_editor_requests_a_restart_for_a_valid_change() {
        let initial = Setup::default();
        let mut setup = initial.clone();
        let editor = Editor::Speech(SpeechSetting::TtsThreads);
        assert!(
            editor
                .apply(&initial, &mut setup, &["0".into()], None)
                .is_err()
        );
        assert_eq!(setup.tts.num_threads, initial.tts.num_threads);
        let effects = editor
            .apply(&initial, &mut setup, &["4".into()], None)
            .unwrap();
        assert!(effects.restart_tts);
        #[cfg(feature = "listen")]
        assert!(!effects.restart_stt);
        assert_eq!(editor.value(&setup), "4");
        let unchanged = editor
            .apply(&initial, &mut setup, &["4".into()], None)
            .unwrap();
        assert!(!unchanged.restart_tts);
    }

    #[test]
    fn issue_destination_picker_reflects_selection_and_preserves_other_issue_settings() {
        use routing::{Destination, NewWorkMode, Setting};

        let initial = Setup::default();
        let mut setup = initial.clone();
        setup.github.delegation.mode = NewWorkMode::Yolo;
        let editor = Editor::Issues(Setting::Destination);
        let EditBody::Picker { choices, .. } = editor.body(&initial) else {
            panic!("Expected a destination picker");
        };
        let choice = choices
            .into_iter()
            .find(|choice| {
                matches!(
                    choice,
                    Choice::Issues(routing::Choice::Destination(Destination::NewPane), _)
                )
            })
            .unwrap();

        assert!(!editor.is_current(&choice, &setup));
        assert!(
            editor
                .apply(&initial, &mut setup, &[], Some(choice.clone()))
                .is_ok()
        );
        assert!(editor.is_current(&choice, &setup));
        assert_eq!(editor.value(&setup), Destination::NewPane.label());
        assert_eq!(setup.github.delegation.mode, NewWorkMode::Yolo);
    }

    #[test]
    fn optional_settings_offer_add_until_configured() {
        let mut setup = Setup::default();
        let optional = [
            Editor::EditorCommand,
            Editor::SkillDirs,
            Editor::AnthropicCache,
            Editor::OpenAiCache,
            Editor::GitHubRepository,
        ];
        for editor in optional {
            assert_eq!(editor.action_label(&setup, None), "Add");
        }

        setup.editor = "vim".into();
        setup.skills.dirs.push("skills".into());
        setup.cache.anthropic_ttl_min = 5;
        setup.cache.openai_retention_min = 1440;
        setup.github.repository = "owner/repo".into();
        for editor in optional {
            assert_eq!(editor.action_label(&setup, None), "Edit");
        }
        assert_eq!(
            Editor::GitHubAccount.action_label(&setup, Some(false)),
            "Add"
        );
        assert_eq!(
            Editor::GitHubAccount.action_label(&setup, Some(true)),
            "Edit"
        );
    }

    #[test]
    fn editing_a_stale_list_does_not_remove_a_different_entry() {
        let mut previous = Setup::default();
        previous.whatsapp.groups.push(WhatsAppEntry::new("first"));
        let mut current = previous.clone();
        current
            .whatsapp
            .groups
            .insert(0, WhatsAppEntry::new("other"));

        let result =
            Editor::Remove(Collection::Groups, 0).apply(&previous, &mut current, &[], None);

        assert!(result.is_err());
        assert_eq!(current.whatsapp.groups[0].id, "other");
        assert_eq!(current.whatsapp.groups[1].id, "first");
    }

    #[test]
    fn provider_ids_cannot_share_a_keyring_account() {
        let mut previous = Setup::default();
        previous
            .custom_providers
            .push(morpheus::setup::CustomProviderEntry {
                name: "team-api".into(),
                base_url: "https://example.com/v1".into(),
                family: CustomProviderFamily::default(),
            });
        let mut current = previous.clone();

        let result = Editor::Record(Collection::Providers, None).apply(
            &previous,
            &mut current,
            &[
                "team_api".into(),
                "https://example.org/v1".into(),
                String::new(),
                String::new(),
            ],
            None,
        );

        assert!(matches!(result, Err(message) if message.contains("credential account")));
        assert_eq!(current.custom_providers, previous.custom_providers);
    }

    #[test]
    fn github_repository_uses_origin_when_cleared_and_preserves_the_policy() {
        let mut setup = Setup::default();
        setup.github.repository = "owner/existing".into();
        setup.github.allowlist = vec!["app:71".parse().unwrap()];
        let previous = setup.clone();
        let editor = Editor::GitHubRepository;
        assert!(
            editor
                .apply(
                    &previous,
                    &mut setup,
                    &["https://github.com/owner/repo".into()],
                    None
                )
                .is_err()
        );
        assert_eq!(setup.github, previous.github);
        assert!(
            editor
                .apply(&previous, &mut setup, &[String::new()], None)
                .is_ok()
        );
        assert!(setup.github.repository.is_empty());
        assert_eq!(setup.github.allowlist, previous.github.allowlist);
    }

    #[test]
    fn github_identities_are_added_atomically_and_remove_rejects_a_stale_row() {
        let mut setup = Setup::default();
        setup.github.allowlist = vec!["user:42".parse().unwrap()];
        let previous = setup.clone();
        let add = Editor::Record(Collection::GitHubAllowlist, None);
        assert!(
            add.apply(&previous, &mut setup, &["app:71 nope".into()], None)
                .is_err()
        );
        assert_eq!(setup.github.allowlist, previous.github.allowlist);
        assert!(
            add.apply(
                &previous,
                &mut setup,
                &["app:71, bot:53 app:71 user:42".into()],
                None
            )
            .is_ok()
        );
        assert_eq!(
            setup.github.allowlist,
            ["user:42", "app:71", "bot:53"].map(|value| value.parse().unwrap())
        );
        let remove = Editor::Remove(Collection::GitHubAllowlist, 0);
        assert!(remove.apply(&previous, &mut setup, &[], None).is_err());
        let previous = setup.clone();
        assert!(remove.apply(&previous, &mut setup, &[], None).is_ok());
        assert_eq!(setup.github.allowlist, previous.github.allowlist[1..]);
    }

    #[test]
    fn adding_whatsapp_contacts_keeps_disabled_entries_and_skips_duplicates() {
        let mut previous = Setup::default();
        previous.whatsapp.contacts.push(WhatsAppEntry {
            id: "first".into(),
            enabled: false,
        });
        let mut current = previous.clone();

        assert!(
            Editor::Record(Collection::Contacts, None)
                .apply(
                    &previous,
                    &mut current,
                    &["first, second, second".into()],
                    None
                )
                .is_ok()
        );
        assert_eq!(
            current.whatsapp.contacts,
            [
                previous.whatsapp.contacts[0].clone(),
                WhatsAppEntry::new("second")
            ],
        );
    }
}
