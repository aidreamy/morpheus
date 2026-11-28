//! Shared setting values and registration form validation.

use super::{HookEntry, Setup};

/// Event section keys inside `setup.json` (`hooks.events`).
pub const PRE_TOOL_USE_EVENT: &str = "PreToolUse";
pub const POST_TOOL_USE_EVENT: &str = "PostToolUse";

pub fn hook_entries<'a>(setup: &'a Setup, event: &str) -> &'a [HookEntry] {
    setup
        .hooks
        .events
        .get(event)
        .map(|v| v.as_slice())
        .unwrap_or(&[])
}

/// Convert enabled hook entries to the harness's lifecycle configuration.
pub fn enabled_hooks(hooks: &super::Hooks, event: &str) -> Vec<crate::harness::HookConfig> {
    if !hooks.is_event_enabled(event) {
        return Vec::new();
    }
    hooks
        .events
        .get(event)
        .into_iter()
        .flatten()
        .map(|entry| crate::harness::HookConfig {
            name: entry.name.clone(),
            matcher: entry.matcher.clone(),
            command: entry.command.clone(),
            timeout: entry.timeout,
        })
        .collect()
}

/// Validate one hook form submission and build its persisted entry.
///
/// Errors mirror the engine's own rules so a saved hook always runs exactly
/// as the user expects: invalid matcher regexes are silently skipped by the
/// runner, which is why they are rejected here instead.
pub fn validate_hook(
    name: &str,
    matcher: &str,
    command: &str,
    timeout: &str,
) -> Result<HookEntry, String> {
    let command = command.trim().to_string();
    if command.is_empty() {
        return Err("Command is required.".into());
    }
    let matcher = matcher.trim().to_string();
    if !matcher.is_empty() {
        regex::Regex::new(&matcher)
            .map_err(|err| format!("Matcher is not a valid regex ({err})."))?;
    }
    let raw_timeout = timeout.trim().to_string();
    let timeout = match raw_timeout.parse::<u64>() {
        Ok(secs) => Some(secs),
        Err(_) if raw_timeout.is_empty() => None,
        Err(_) => return Err("Timeout must be a number of seconds.".into()),
    };
    Ok(HookEntry {
        name: name.trim().to_string(),
        matcher,
        command,
        timeout,
    })
}

/// Validate one ACP harness form submission and build its persisted entry.
///
/// Rules mirror the registry's own constraints: the name is a single word
/// (it keys the `subagent_call` tool's agent enum) and must not shadow a
/// built-in agent or another registered entry; the command must be a
/// non-empty launch line (`command args…`). `editing` is the index being
/// edited - that entry is exempt from the duplicate-name check so an edit
/// can keep its own name.
///
/// # Errors
///
/// Returns a human-readable reason when the form cannot be saved.
pub fn validate_acp_agent(
    name: &str,
    command: &str,
    existing: &[super::AcpAgentEntry],
    editing: Option<usize>,
) -> Result<super::AcpAgentEntry, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Name is required.".into());
    }
    if name.split_whitespace().count() != 1 {
        return Err("Name must be a single word (it is the agent id the model calls).".into());
    }
    if morpheus_agents::acp::ACP_AGENTS
        .iter()
        .any(|agent| agent.name.eq_ignore_ascii_case(name))
    {
        return Err(format!(
            "“{name}” is a built-in agent; pick a different name."
        ));
    }
    if existing
        .iter()
        .enumerate()
        .any(|(i, entry)| entry.name == name && Some(i) != editing)
    {
        return Err(format!("An agent named “{name}” is already registered."));
    }
    let command = command.trim();
    if command.is_empty() {
        return Err("Command is required.".into());
    }
    Ok(super::AcpAgentEntry {
        name: name.to_string(),
        command: command.to_string(),
    })
}

/// Validate one custom provider registration (name, base URL, family).
/// The family is free text on the form and normalized here; only
/// `openai-compatible` is accepted today - the error names the supported
/// families so a future variant is discoverable from the form itself.
/// Mirrors [`validate_acp_agent`]: single-word name, no duplicate among the
/// user's entries; built-in collisions and URL shape are the SDK
/// registry's authority (checked on save before anything persists).
pub fn validate_custom_provider(
    name: &str,
    base_url: &str,
    family: &str,
    existing: &[super::CustomProviderEntry],
    editing: Option<usize>,
) -> Result<super::CustomProviderEntry, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Name is required.".into());
    }
    if name.split_whitespace().count() != 1 {
        return Err("Name must be a single word (it is the id the model picker uses).".into());
    }
    if existing
        .iter()
        .enumerate()
        .any(|(i, entry)| entry.name.eq_ignore_ascii_case(name) && Some(i) != editing)
    {
        return Err(format!("A provider named “{name}” is already registered."));
    }
    if base_url.trim().is_empty() {
        return Err("Base URL is required.".into());
    }
    let family = match family.trim().to_ascii_lowercase().as_str() {
        "openai-compatible" | "openai" | "openai_compatible" => {
            super::CustomProviderFamily::OpenAiCompatible
        }
        other => {
            return Err(format!(
                "Family “{other}” is not supported yet. Supported: openai-compatible."
            ));
        }
    };
    Ok(super::CustomProviderEntry {
        name: name.to_string(),
        base_url: base_url.trim().to_string(),
        family,
    })
}
