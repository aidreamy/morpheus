//! Shared `/skill:<name>` slash-command helpers.
//!
//! All interfaces (TUI, GUI, WhatsApp) list and resolve skills through this
//! module so the prefix grammar, name matching, and prompt rendering stay in
//! one place.

use crate::setup::SkillsConfig;
use morpheus_tools::skills::{SkillContent, SkillInfo, SkillOutput, Skills};

/// Prefix that turns a slash entry into a skill entry.
pub const PREFIX: &str = "skill:";

/// One skill as a slash-menu entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
}

impl SkillEntry {
    /// The slash spelling of this skill (`skill:<name>`).
    #[must_use]
    pub fn command_name(&self) -> String {
        format!("{PREFIX}{}", self.name)
    }
}

/// The skill-name query when `input` is in skill-menu mode.
///
/// Only the `/skill:` spelling enters skill mode - a trailing colon is
/// required. `/skill` and anything with whitespace stay in normal slash-menu
/// handling.
#[must_use]
pub fn menu_query(input: &str) -> Option<&str> {
    let rest = input.strip_prefix('/')?;
    let prefix = rest.get(..PREFIX.len())?;
    if !prefix.eq_ignore_ascii_case(PREFIX) {
        return None;
    }
    let query = &rest[PREFIX.len()..];
    if query.chars().any(char::is_whitespace) {
        return None;
    }
    Some(query)
}

/// The skill name carried by a slash-command name (`skill:<name>`).
#[must_use]
pub fn name_from_command(command: &str) -> Option<&str> {
    let prefix = command.get(..PREFIX.len())?;
    if !prefix.eq_ignore_ascii_case(PREFIX) {
        return None;
    }
    let name = &command[PREFIX.len()..];
    (!name.is_empty()).then_some(name)
}

/// Case-insensitive substring match, the same filtering the slash menu uses
/// for command names.
#[must_use]
pub fn matches_name(name: &str, query: &str) -> bool {
    query.is_empty()
        || name.to_ascii_lowercase().contains(&query.to_ascii_lowercase())
}

/// Discover the available skills, sorted by name for a stable menu.
#[must_use]
pub fn entries(config: &SkillsConfig, cwd: &str) -> Vec<SkillEntry> {
    list_entries(&config.to_skills_in(cwd))
}

fn list_entries(skills: &Skills) -> Vec<SkillEntry> {
    let mut entries: Vec<SkillEntry> = match skills.list() {
        Ok(SkillOutput::List { skills }) => skills
            .into_iter()
            .map(|SkillInfo { name, description }| SkillEntry { name, description })
            .collect(),
        Ok(_) => Vec::new(),
        Err(error) => {
            log::warn!("skill discovery failed: {error}");
            Vec::new()
        }
    };
    entries.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
    });
    entries
}

/// Resolve a skill name (case-insensitive) to the prompt the agent runs with.
///
/// # Errors
/// Returns a user-facing message when the skill does not exist or cannot be
/// read.
pub fn resolve_prompt(config: &SkillsConfig, cwd: &str, name: &str) -> Result<String, String> {
    let skills = config.to_skills_in(cwd);
    if let Ok(SkillOutput::Read { skill }) = skills.read(name) {
        return Ok(prompt(&skill));
    }
    let Some(matched) = list_entries(&skills)
        .into_iter()
        .find(|entry| entry.name.eq_ignore_ascii_case(name))
    else {
        return Err(format!(
            "Skill `{name}` is not available. Send `/skill:` to see the available skills."
        ));
    };
    match skills.read(matched.name) {
        Ok(SkillOutput::Read { skill }) => Ok(prompt(&skill)),
        Ok(_) => Err(format!("Skill `{name}` could not be read.")),
        Err(error) => Err(format!("Skill `{name}` could not be read: {error}")),
    }
}

/// The prompt submitted for an invoked skill: the skill body itself.
#[must_use]
pub fn prompt(skill: &SkillContent) -> String {
    let body = skill.body.trim();
    if body.is_empty() {
        format!("Use the skill `{}`.", skill.info.name)
    } else {
        body.to_string()
    }
}

/// The WhatsApp `/skill` / `/skills` information card.
#[must_use]
pub fn info_card(entries: &[SkillEntry]) -> String {
    let mut text = String::from("*Skills*\n\n");
    if entries.is_empty() {
        text.push_str(
            "No skills are installed yet. Add a folder containing `SKILL.md` under \
             `~/.skills`, `~/.agents/skills`, or `.agents/skills` in this workspace.\n",
        );
    } else {
        text.push_str("Available skills:\n");
        for entry in entries {
            if entry.description.is_empty() {
                text.push_str(&format!("• {}\n", entry.command_name()));
            } else {
                text.push_str(&format!(
                    "• {} - {}\n",
                    entry.command_name(),
                    entry.description
                ));
            }
        }
    }
    let example = entries
        .first()
        .map_or("my-skill", |entry| entry.name.as_str());
    text.push_str(&format!(
        "\nSend `/skill:<name>` to start the agent with that skill's prompt, for example \
         `/skill:{example}`.\n\
         Send `/skill` or `/skills` at any time to list the available skills.\n\
         Skill names ignore case. The skill prompt is sent to the main agent as your message."
    ));
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_colon_enters_skill_menu_mode() {
        assert_eq!(menu_query("/skill:"), Some(""));
        assert_eq!(menu_query("/skill:my-skill"), Some("my-skill"));
        assert_eq!(menu_query("/SKILL:Foo"), Some("Foo"));
        assert_eq!(menu_query("/skill"), None);
        assert_eq!(menu_query("/skills"), None);
        assert_eq!(menu_query("/skill: with space"), None);
        assert_eq!(menu_query("hello"), None);
    }

    #[test]
    fn command_names_round_trip_through_the_prefix() {
        assert_eq!(name_from_command("skill:my-skill"), Some("my-skill"));
        assert_eq!(name_from_command("skill:"), None);
        assert_eq!(name_from_command("models"), None);
        assert_eq!(name_from_command("skill:é"), Some("é"));
    }

    #[test]
    fn matching_is_case_insensitive_substring() {
        assert!(matches_name("My-Skill", ""));
        assert!(matches_name("My-Skill", "skill"));
        assert!(matches_name("My-Skill", "MY"));
        assert!(!matches_name("My-Skill", "other"));
    }

    #[test]
    fn entries_resolve_and_info_card_cover_skills_and_vercel_directory() {
        let root = tempfile::tempdir().unwrap();
        let skill_dir = root.path().join(".agents/skills/demo-skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: demo-skill\ndescription: Demo skill\n---\nFollow these steps.\n",
        )
        .unwrap();
        let config = SkillsConfig {
            dirs: vec![root.path().to_string_lossy().into_owned()],
            recursive: false,
            ignore: Vec::new(),
            include: Vec::new(),
        };
        let listing = entries(&config, &root.path().to_string_lossy());
        assert!(
            listing.iter().any(|entry| entry.name == "demo-skill"),
            "skills installed under .agents/skills must be listed: {listing:?}"
        );
        let prompt = resolve_prompt(&config, &root.path().to_string_lossy(), "DEMO-SKILL")
            .expect("case-insensitive skill lookup");
        assert_eq!(prompt, "Follow these steps.");
        let card = info_card(&listing);
        assert!(card.contains("/skill:demo-skill"), "{card}");
        assert!(card.contains("/skill:<name>"), "{card}");
    }
}
