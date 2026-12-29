use morpheus::{
    mcp::{McpTransport, auth},
    providers::provider_env_var_name,
    setup::{Setup, WhatsAppEntry, settings::hook_entries},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Collection {
    Models,
    Stations,
    Hooks(&'static str),
    Mcp,
    Agents,
    Providers,
    Contacts,
    Groups,
    GitHubAllowlist,
}

pub(super) struct Entry {
    pub(super) title: String,
    pub(super) description: String,
    pub(super) enabled: Option<bool>,
}

impl Entry {
    fn new(title: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            description: description.into(),
            enabled: None,
        }
    }

    fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = Some(enabled);
        self
    }
}

impl Collection {
    pub(super) fn noun(self) -> &'static str {
        match self {
            Self::Models => "model",
            Self::Stations => "station",
            Self::Hooks(_) => "hook",
            Self::Mcp => "server",
            Self::Agents => "agent",
            Self::Providers => "provider",
            Self::Contacts => "contact",
            Self::Groups => "group",
            Self::GitHubAllowlist => "GitHub identity",
        }
    }

    pub(super) fn empty_text(self) -> Option<&'static str> {
        match self {
            Self::Models => None,
            Self::Stations => Some("No remote stations configured."),
            Self::Hooks(_) => Some("No hooks configured."),
            Self::Mcp => Some("No servers registered."),
            Self::Agents => Some("No custom agents registered."),
            Self::Providers => Some("No custom providers registered."),
            Self::Contacts => Some("No contacts added."),
            Self::Groups => Some("No groups added."),
            Self::GitHubAllowlist => Some("No GitHub identities added."),
        }
    }

    pub(super) fn can_edit(self) -> bool {
        matches!(
            self,
            Self::Models | Self::Stations | Self::Hooks(_) | Self::Agents | Self::Providers
        )
    }

    pub(super) fn entries(self, setup: &Setup) -> Vec<Entry> {
        match self {
            Self::Models => setup
                .routing
                .summarization_models
                .iter()
                .enumerate()
                .map(|(index, entry)| {
                    Entry::new(format!("{}. {}", index + 1, entry.model), &entry.provider)
                })
                .collect(),
            Self::Stations => setup
                .stations
                .remote
                .iter()
                .map(|entry| Entry::new(&entry.label, format!("{} · {}", entry.id, entry.endpoint)))
                .collect(),
            Self::Hooks(event) => hook_entries(setup, event)
                .iter()
                .map(|entry| {
                    if entry.name.is_empty() {
                        Entry::new(&entry.command, &entry.matcher)
                    } else {
                        Entry::new(&entry.name, &entry.command)
                    }
                })
                .collect(),
            Self::Mcp => setup
                .mcp
                .servers
                .iter()
                .map(|entry| {
                    let endpoint = match &entry.transport {
                        McpTransport::Http(http) => http.url.clone(),
                        McpTransport::Stdio(stdio) => std::iter::once(stdio.command.as_str())
                            .chain(stdio.args.iter().map(String::as_str))
                            .collect::<Vec<_>>()
                            .join(" "),
                    };
                    Entry::new(&entry.name, endpoint).enabled(entry.enabled)
                })
                .collect(),
            Self::Agents => setup
                .acp_agents
                .iter()
                .map(|entry| Entry::new(&entry.name, &entry.command))
                .collect(),
            Self::Providers => setup
                .custom_providers
                .iter()
                .map(|entry| Entry::new(&entry.name, &entry.base_url))
                .collect(),
            Self::GitHubAllowlist => setup
                .github
                .allowlist
                .iter()
                .map(|identity| Entry::new(identity.to_string(), ""))
                .collect(),
            Self::Contacts | Self::Groups => {
                let entries = match self {
                    Self::Contacts => &setup.whatsapp.contacts,
                    _ => &setup.whatsapp.groups,
                };
                entries
                    .iter()
                    .map(|entry| Entry::new(&entry.id, "").enabled(entry.enabled))
                    .collect()
            }
        }
    }

    pub(super) fn matches_disk(self, previous: &Setup, latest: &Setup) -> Result<(), String> {
        if self.snapshot(previous) == self.snapshot(latest) {
            Ok(())
        } else {
            Err("This list changed in another view. Close the editor and try again.".into())
        }
    }

    fn snapshot(self, setup: &Setup) -> serde_json::Value {
        match self {
            Self::Models => serde_json::to_value(&setup.routing.summarization_models),
            Self::Stations => serde_json::to_value(&setup.stations.remote),
            Self::Hooks(event) => serde_json::to_value(hook_entries(setup, event)),
            Self::Mcp => serde_json::to_value(&setup.mcp.servers),
            Self::Agents => serde_json::to_value(&setup.acp_agents),
            Self::Providers => serde_json::to_value(&setup.custom_providers),
            Self::Contacts => serde_json::to_value(&setup.whatsapp.contacts),
            Self::Groups => serde_json::to_value(&setup.whatsapp.groups),
            Self::GitHubAllowlist => serde_json::to_value(&setup.github.allowlist),
        }
        .expect("settings collections serialize")
    }

    pub(super) fn set_enabled(self, setup: &mut Setup, index: usize, enabled: bool) {
        match self {
            Self::Mcp => setup.mcp.servers[index].enabled = enabled,
            Self::Contacts | Self::Groups => self.allowlist_mut(setup)[index].enabled = enabled,
            _ => unreachable!("only MCP and WhatsApp entries have toggles"),
        }
    }

    pub(super) fn allowlist_mut(self, setup: &mut Setup) -> &mut Vec<WhatsAppEntry> {
        match self {
            Self::Contacts => &mut setup.whatsapp.contacts,
            Self::Groups => &mut setup.whatsapp.groups,
            _ => unreachable!("expected a WhatsApp allowlist"),
        }
    }

    pub(super) fn remove(self, setup: &mut Setup, index: usize) -> Cleanup {
        match self {
            Self::Models => {
                setup.routing.summarization_models.remove(index);
            }
            Self::Stations => {
                let removed = setup.stations.remote.remove(index);
                if setup.stations.default == removed.id {
                    setup.stations.default = morpheus::setup::stations::LOCAL_STATION.into();
                }
                return Cleanup::Station(removed.credential_ref);
            }
            Self::Hooks(event) => {
                setup
                    .hooks
                    .events
                    .entry(event.into())
                    .or_default()
                    .remove(index);
            }
            Self::Mcp => return Cleanup::Mcp(setup.mcp.servers.remove(index).name),
            Self::Agents => {
                setup.acp_agents.remove(index);
                return Cleanup::Agents;
            }
            Self::Providers => return Cleanup::Provider(setup.custom_providers.remove(index).name),
            Self::GitHubAllowlist => {
                setup.github.allowlist.remove(index);
            }
            Self::Contacts | Self::Groups => {
                self.allowlist_mut(setup).remove(index);
            }
        }
        Cleanup::None
    }
}

pub(super) enum Cleanup {
    None,
    Station(String),
    Mcp(String),
    Agents,
    Provider(String),
}

pub(super) fn provider_account_used(setup: &Setup, account: &str, editing: Option<usize>) -> bool {
    aiface::connector::known_providers_with_env().any(|(_, env)| env == account)
        || setup
            .custom_providers
            .iter()
            .enumerate()
            .any(|(index, entry)| {
                Some(index) != editing && provider_env_var_name(&entry.name) == account
            })
}

pub(super) fn publish_providers(setup: &Setup) -> Result<(), String> {
    aiface::connector::register_custom_providers(
        setup
            .custom_providers
            .iter()
            .map(|entry| {
                (
                    entry.name.clone(),
                    entry.base_url.clone(),
                    entry.family.sdk_family(),
                )
            })
            .collect(),
    )
}

impl Cleanup {
    pub(super) fn run(self, setup: &Setup) -> Result<(), String> {
        match self {
            Self::None => Ok(()),
            Self::Station(credential_ref) => {
                morpheus::setup::stations::forget_credential(&credential_ref)
                    .map_err(|error| format!("Station removed. {error}"))
            }
            Self::Mcp(name) => auth::forget_key(&name)
                .map_err(|err| format!("Server removed. Could not delete its stored key ({err}).")),
            Self::Agents => {
                for error in
                    morpheus_agents::acp::register_custom_agents_lossy(&setup.acp_agent_pairs())
                {
                    log::warn!("Custom ACP agent skipped: {error}");
                }
                Ok(())
            }
            Self::Provider(name) => {
                let published = publish_providers(setup);
                let account = provider_env_var_name(&name);
                let forgotten = if provider_account_used(setup, &account, None) {
                    Ok(())
                } else {
                    aiface::connector::forget_provider_key(&name, morpheus::KEYRING_SERVICE)
                };
                published.map_err(|error| {
                    format!("Provider removed. Could not refresh the provider registry ({error}).")
                })?;
                forgotten.map_err(|error| {
                    format!("Provider removed. Could not delete its stored key ({error}).")
                })
            }
        }
    }
}
