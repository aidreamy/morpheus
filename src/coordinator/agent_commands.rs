//! Commands exposed by an agent pane.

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
