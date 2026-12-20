//! Commands exposed by an agent pane.
//!
//! This module is the shared vocabulary for external-harness slash commands:
//! blocking, normalization, mapping equivalent spellings onto morpheus'
//! standardized config boxes, and merging an agent's published commands with
//! the frontend's own commands. Frontends (TUI, GUI, WhatsApp) must resolve
//! commands through these helpers so the same spelling behaves the same way
//! everywhere.

use morpheus_agents::events::{AgentCommand, AgentConfigOption};

use super::turn::{ConfigTarget, match_option};

/// Commands NEVER exposed in the `/agents` slash menu, per group -
/// permission controls already represented by the pane's current mode. Applied on top of every
/// agent's list; a per-agent override table follows for the agents whose
/// spellings need adjusting over time.
const BLOCKED_COMMANDS: &[&str] = &[
    "yolo",
    "bypass",
    "bypass_permissions",
    "bypasspermissions",
    "dangerously_skip_permissions",
    "dangerously_skip",
    "auto_approve",
    "autoapprove",
    "auto_accept",
    "autoaccept",
    "permissions",
    "permission",
    "permission_mode",
    "permissionmode",
    // Claude's permission-mode VALUE that switches edits to auto-accept -
    // a permission toggle by any other name (no permission stem in it, so
    // the substring fallback below can never catch it).
    "accept_edits",
    "acceptedits",
    "acceptedit",
    "accept_edits_mode",
];

/// Per-agent blocklist overrides: agent name → additional blocked spellings.
/// Entries land here as we tune per agent from each harness's own docs:
const AGENT_BLOCKED_OVERRIDES: &[(&str, &[&str])] = &[
    // claude-code publishes its own `/agents` through ACP stamped
    // "(removed)" - the harness retired it, and offering it would both run
    // a dead command and collide with morpheus's own `/agents` spelling.
    ("claude", &["agents"]),
];

/// The ONE-LINE description a slash-menu row shows for an agent command.
///
/// Harnesses publish descriptions of wildly different shapes: opencode's
/// `customize-opencode` carries the ENTIRE skill brief (a wrapped paragraph
/// that floods the menu row - the built-in skill's full trigger document,
/// per opencode's own skill registry), and claude's skill commands carry
/// multi-page trigger documentation. The menu shows the agent's exact
/// command NAME verbatim; the description is UNWRAPPED to its first
/// sentence (up to the first sentence terminator followed by a space, or
/// the first line break) and hard-capped, so every row reads on one line
/// without inventing text the harness never wrote. Abbreviations like
/// `.opencode/` never precede a space, so they don't cut the sentence.
#[must_use]
pub fn menu_description(description: &str) -> String {
    let trimmed = description.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut end = trimmed.len();
    for (i, ch) in trimmed.char_indices() {
        if ch == '\n' {
            end = i;
            break;
        }
        if matches!(ch, '.' | '!' | '?') {
            let rest = &trimmed[i + ch.len_utf8()..];
            if rest.is_empty() || rest.starts_with(' ') {
                end = i + ch.len_utf8();
                break;
            }
        }
    }
    let mut line = trimmed[..end].trim().to_string();
    // Hard cap keeps the harnesses whose first "sentence" is itself a
    // paragraph (claude's `/doctor`) readable.
    const MAX_CHARS: usize = 120;
    if line.chars().count() > MAX_CHARS {
        line = line.chars().take(MAX_CHARS).collect();
        line.push('…');
    }
    line
}

/// Normalize one command spelling the way the tables store them.
#[must_use]
pub fn normalize(name: &str) -> String {
    name.trim()
        .trim_start_matches('/')
        .to_lowercase()
        .replace(['-', ' '], "_")
}

/// Whether an agent's command must be hidden from the `/agents` slash menu.
/// `agent` selects the per-agent override blocklist
/// ([`AGENT_BLOCKED_OVERRIDES`]).
///
/// On top of the exact-match table a SUBSTRING fallback guards the
/// permission/privacy family: harness spellings drift (`permissions_mode`
/// vs `permission_mode`, `accept_edits`, `--yolo`), and a missed spelling
/// here would expose a toggle independently of the pane's current mode.
/// Only these three stems qualify - no generic substring pass (an innocent
/// `compact` shares no stem with them).
#[must_use]
pub fn is_blocked(agent: &str, name: &str) -> bool {
    let normalized = normalize(name);
    if BLOCKED_COMMANDS.contains(&normalized.as_str()) {
        return true;
    }
    if ["permission", "yolo", "bypass"]
        .iter()
        .any(|stem| normalized.contains(stem))
    {
        return true;
    }
    AGENT_BLOCKED_OVERRIDES
        .iter()
        .any(|(owner, blocked)| *owner == agent && blocked.contains(&normalized.as_str()))
}

/// One mapped command group: every harness spelling that means the same
/// thing, plus the standardized box it opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandGroup {
    /// Stable group id (logs/tests).
    pub id: &'static str,
    /// Human one-liner for a synthesized menu entry.
    pub desc: &'static str,
    /// Equivalent command spellings across harnesses, normalized
    /// (lowercase, `-`/space folded to `_`, no leading slash).
    pub names: &'static [&'static str],
    /// The config option the standardized box binds to.
    pub target: ConfigTarget,
}

/// The mapped groups. A group is found by normalizing the agent's command
/// name and looking it up in every group's `names`.
pub const COMMAND_GROUPS: &[CommandGroup] = &[
    CommandGroup {
        id: "models",
        desc: "Switch the agent's model",
        names: &["models", "model", "llm"],
        target: ConfigTarget::ByCategory("model"),
    },
    CommandGroup {
        id: "provider",
        desc: "Switch the agent's provider",
        names: &["provider", "providers"],
        target: ConfigTarget::ById("provider"),
    },
    CommandGroup {
        id: "mode",
        desc: "Switch the session mode",
        names: &["mode", "modes"],
        target: ConfigTarget::ByCategory("mode"),
    },
];

/// The group a command name belongs to, `None` for the group-less base
/// (direct passthrough to the agent).
#[must_use]
pub fn resolve(name: &str) -> Option<&'static CommandGroup> {
    let normalized = normalize(name);
    COMMAND_GROUPS
        .iter()
        .find(|group| group.names.contains(&normalized.as_str()))
}

/// The config option backing a group for this agent, if the agent actually
/// exposes a usable option for it.
#[must_use]
pub fn option_for_group<'a>(
    group: &CommandGroup,
    options: &'a [AgentConfigOption],
) -> Option<&'a AgentConfigOption> {
    match_option(options, group.target).filter(|option| !option.values.is_empty())
}

/// What an external agent command resolves to on a frontend that supports
/// morpheus' standardized config boxes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalAction<'a> {
    /// Open the standardized box for this config target.
    Config(ConfigTarget),
    /// Dispatch the agent's own published command with this exact spelling.
    Command(&'a AgentCommand),
}

/// Match the published spelling first, then try normalization and mapped aliases.
#[must_use]
pub fn published_command<'a>(commands: &'a [AgentCommand], name: &str) -> Option<&'a AgentCommand> {
    let name = name.trim().trim_start_matches('/');
    if let Some(command) = commands.iter().find(|command| {
        command
            .name
            .trim()
            .trim_start_matches('/')
            .eq_ignore_ascii_case(name)
    }) {
        return Some(command);
    }
    let normalized = normalize(name);
    if let Some(command) = commands
        .iter()
        .find(|command| normalize(&command.name) == normalized)
    {
        return Some(command);
    }
    let group = resolve(name)?;
    commands
        .iter()
        .find(|command| group.names.contains(&normalize(&command.name).as_str()))
}

/// Resolve a user-typed command against an external agent: prefer the
/// standardized config box when the agent exposes the matching option,
/// otherwise fall back to the agent's exact published spelling.
#[must_use]
pub fn resolve_external<'a>(
    name: &str,
    options: &[AgentConfigOption],
    commands: &'a [AgentCommand],
) -> Option<ExternalAction<'a>> {
    if let Some(group) = resolve(name)
        && option_for_group(group, options).is_some()
    {
        return Some(ExternalAction::Config(group.target));
    }
    published_command(commands, name).map(ExternalAction::Command)
}

/// The agent commands to APPEND to a frontend's own menu.
///
/// * blocked commands are removed;
/// * spellings equivalent to a frontend-owned command (`local_names`) are
///   removed because the local entry already owns the action (and resolves
///   back to the agent when needed);
/// * spellings belonging to an available config-box group are removed because
///   the frontend synthesizes the canonical group entry for that box;
/// * everything else is preserved verbatim with the agent's exact spelling.
#[must_use]
pub fn external_extras(
    commands: &[AgentCommand],
    agent: &str,
    options: &[AgentConfigOption],
    local_names: &[String],
) -> Vec<AgentCommand> {
    let local: Vec<String> = local_names.iter().map(|name| normalize(name)).collect();
    let mut seen = std::collections::HashSet::new();
    let mut extras = Vec::new();
    for command in commands {
        if is_blocked(agent, &command.name) {
            continue;
        }
        let normalized = normalize(&command.name);
        if !seen.insert(normalized.clone()) {
            continue;
        }
        if local.contains(&normalized) {
            continue;
        }
        if let Some(group) = resolve(&normalized)
            && (local.contains(&normalize(group.id)) || option_for_group(group, options).is_some())
        {
            continue;
        }
        extras.push(command.clone());
    }
    extras
}

#[cfg(test)]
mod tests {
    use super::*;
    use morpheus_agents::events::{AgentCommand, AgentConfigOption, AgentConfigValue};

    fn option(id: &str, category: Option<&str>) -> AgentConfigOption {
        AgentConfigOption {
            id: id.to_string(),
            name: id.to_string(),
            description: None,
            category: category.map(str::to_string),
            values: vec![AgentConfigValue {
                value: "one".to_string(),
                name: "One".to_string(),
            }],
            current: "one".to_string(),
            boolean: None,
        }
    }

    fn command(name: &str) -> AgentCommand {
        AgentCommand {
            name: name.to_string(),
            description: String::new(),
            input_hint: None,
        }
    }

    #[test]
    fn resolve_external_prefers_config_box_then_published_spelling() {
        let options = vec![option("model", Some("model"))];
        let commands = vec![command("model"), command("review")];
        assert_eq!(
            resolve_external("models", &options, &commands),
            Some(ExternalAction::Config(ConfigTarget::ByCategory("model")))
        );
        assert_eq!(
            resolve_external("review", &options, &commands),
            Some(ExternalAction::Command(&commands[1]))
        );
        assert_eq!(resolve_external("unknown", &options, &commands), None);

        // No matching option: map the local alias onto the agent's spelling.
        assert_eq!(
            resolve_external("models", &[], &commands),
            Some(ExternalAction::Command(&commands[0]))
        );
    }

    #[test]
    fn published_spelling_wins_over_normalized_match() {
        let commands = [command("review-pr"), command("review_pr")];
        assert_eq!(
            published_command(&commands, "/REVIEW_PR"),
            Some(&commands[1])
        );
    }

    #[test]
    fn external_extras_filters_blocked_duplicates_local_and_available_groups() {
        let options = vec![option("model", Some("model"))];
        let commands = vec![
            command("model"),
            command("review"),
            command("/review"),
            command("bypass"),
            command("manager"),
            command("provider"),
        ];
        let extras = external_extras(
            &commands,
            "claude",
            &options,
            &["models".into(), "manager".into(), "harness".into()],
        );
        let names: Vec<&str> = extras.iter().map(|command| command.name.as_str()).collect();
        assert_eq!(names, vec!["review", "provider"]);

        // Without a provider option the provider command is preserved, even
        // though its alias group exists.
        let extras = external_extras(&[command("provider")], "claude", &[], &[]);
        assert_eq!(extras.len(), 1);
        assert_eq!(extras[0].name, "provider");
    }
}
