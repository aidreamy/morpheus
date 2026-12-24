//! Slash-command detection and the WhatsApp command registry.
//!
//! # What counts as a command
//!
//! A message is a slash command only when **all** of these hold:
//!
//! 1. the first non-whitespace character is `/`;
//! 2. the token right after `/` is a bare name (`A-Z`, `a-z`, `0-9`, `-`,
//!    `_`) - no `/`, `\`, `.` or `:`; and
//! 3. the lowercased name is a command this registry publishes.
//!
//! The registry gate is what keeps ordinary messages from being hijacked:
//! Unix paths (`/usr/bin/env`), file paths (`/home/me/report.txt`) and text
//! like `/ano que vem` start with a slash but name no command, so they are
//! sent to the agent as normal prose. This mirrors the conservative
//! detection used by coding agents such as Crush, OpenCode and Claude Code:
//! a slash command is an *explicit, known* command at the start of the
//! message, never a heuristic on the first character alone.
//!
//! Names are matched case-insensitively (`/MODE build` == `/mode build`),
//! and arguments are the trimmed tail after the first whitespace. A message
//! with only a command name is still a command: the handler reports the
//! missing arguments instead of guessing.

use crate::{
    agent_profiles::{CONFIDENCE_USAGE, ConfidenceCommand},
    harness::Mode,
};

use super::mode;

/// One command published to WhatsApp users.
pub struct CommandSpec {
    /// Canonical lowercase name (the only spelling shown in help).
    pub name: &'static str,
    /// One-line summary for `/help`.
    pub summary: &'static str,
    /// Usage line for `/help` and for argument errors.
    pub usage: &'static str,
}

/// The command surface exposed over WhatsApp.
///
/// This is deliberately an allowlist, not a copy of the TUI menu: a command
/// ships here only after its remote behavior exists. TUI-only presentation
/// commands stay out (see [`TUI_ONLY_COMMANDS`]).
pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "skill",
        summary: "List available skills or run one with /skill:<name>",
        usage: "/skill | /skill:<name>",
    },
    CommandSpec {
        name: "help",
        summary: "List the commands available on WhatsApp",
        usage: "/help",
    },
    CommandSpec {
        name: "mode",
        summary: "Switch the harness mode",
        usage: "/mode <build|ask|yolo|command|manager>",
    },
    CommandSpec {
        name: "agent",
        summary: "Add external ACP agents to the current session (also /agents)",
        usage: "/agent [ls|ls all|off|remove <name>|reset <name>|model <name> <model>|<name>[,<name>...]]",
    },
    CommandSpec {
        name: "session",
        summary: "List saved sessions, open one or start a fresh session (also /sessions)",
        usage: "/session [ls|new|-c <id> [--map <name>]|--map <id> <name>]",
    },
    CommandSpec {
        name: "human",
        summary: "Show typing while an agent works",
        usage: "/human [on|off]",
    },
    CommandSpec {
        name: "confidence",
        summary: "Check or set confidence in a selected external agent",
        usage: CONFIDENCE_USAGE,
    },
    CommandSpec {
        name: "stop",
        summary: "Stop work in the active or named session",
        usage: "/stop [<id-or-name>]",
    },
    CommandSpec {
        name: "cwd",
        summary: "Move a selected external agent to another working directory",
        usage: "/cwd [<agent>|all [<path>|reset]]",
    },
];

/// Commands that exist in the TUI but have no meaning in a remote chat:
/// they customize the terminal UI (theme, spinner), which the
/// WhatsApp interface does not render. Kept explicit so the exclusion is a
/// tested contract instead of an accident of the allowlist.
#[cfg(test)]
pub const TUI_ONLY_COMMANDS: &[&str] = &["theme", "themes", "spinner"];

/// A syntactically valid, registered command parsed out of a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingCommand {
    /// Canonical lowercase name.
    pub name: String,
    /// Trimmed argument tail (empty when nothing followed the name).
    pub args: String,
}

/// What a parsed command asks the session to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Render the command list.
    Help,
    /// List the available skills and how to invoke them.
    SkillsList,
    /// Run a skill as a prompt.
    Skill(String),
    /// Switch the harness mode.
    SetMode(Mode),
    /// Inspect or change the external-agent roster.
    Agent(AgentCommand),
    /// List, open or start a session.
    Session(SessionCommand),
    Confidence(ConfidenceCommand),
    /// Inspect (`None`) or change the simulated-typing setting.
    Humanize(Option<bool>),
    /// Cancel turns in the selected session, or the active one by default.
    Stop(Option<String>),
    /// Inspect or move an external agent instance's working directory.
    Cwd(CwdCommand),
    /// The arguments were missing or malformed: send this usage message
    /// back to the user instead of executing anything.
    Usage(String),
}

/// What `/cwd` asks the chat controller to do. Every arm targets ONE selected
/// external agent instance (or all of them): the main agent is not a pane, so
/// it has no `/cwd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CwdCommand {
    /// `/cwd`: one line per selected instance with its directory.
    List,
    /// `/cwd <agent>[#n]`: report that instance's directory.
    Status(String),
    /// `/cwd <agent>[#n] <path>` (also `all <path>`): move there.
    Set { target: String, path: String },
    /// `/cwd <agent>[#n] reset` (also `all reset`): back to the workspace.
    Reset(String),
    /// A malformed spelling: answer with this text instead of acting.
    Usage(String),
}

/// What `/session` asks the chat controller to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionCommand {
    /// `/session`, `/sessions` or `/session ls`: list saved sessions.
    List,
    /// `/session new`: start a fresh session.
    New,
    /// `/session -c <id>`: open a saved session.
    Continue { id: String, name: Option<String> },
    /// `/session --map <id> <name>`: name a session without opening it.
    Map { id: String, name: String },
    /// A malformed spelling: answer with this text instead of acting.
    Usage(String),
}

/// What `/agent` asks the chat controller to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentCommand {
    /// `/agent` or `/agent ls`: the main agent, roster and installed agents.
    List,
    /// `/agent ls all`: also show registered but not-installed agents.
    ListAll,
    /// `/agent off`: clear the roster and end external sessions.
    Off,
    /// `/agent remove <name>[,<name>...]`: drop those agents from the roster.
    Remove(String),
    /// `/agent reset <name>`: drop one agent's (or instance's) session.
    Reset(String),
    /// `/agent model <name> <model>`: persist the model for one agent.
    Model { name: String, model: String },
    /// `/agent model <name>`: report the model currently picked for one
    /// agent, without changing anything.
    ModelStatus(String),
    /// `/agent a,b`: add the (still unvalidated) comma-separated expression
    /// to the roster, keeping the agents already selected.
    Set(String),
    /// A malformed `/agent` spelling: send this usage message back.
    Usage(String),
}

/// Look up a command by its canonical lowercase name.
#[must_use]
pub fn lookup(name: &str) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|command| command.name == name)
}

/// Detect and parse a slash command. `None` means "ordinary message".
#[must_use]
pub fn parse(text: &str) -> Option<IncomingCommand> {
    let (raw_name, args) = slash_parts(text)?;

    // `/skill` and `/skills` show the skills card; `/skill:<name>` runs one
    // skill. The trailing colon is what selects a named skill (a bare
    // `/skill` never guesses).
    let lower = raw_name.to_ascii_lowercase();
    if lower == "skill" || lower == "skills" {
        return Some(IncomingCommand {
            name: "skill".to_string(),
            args: args.to_string(),
        });
    }
    if let Some(skill) = lower.strip_prefix("skill:") {
        if skill.is_empty() {
            return Some(IncomingCommand {
                name: "skill".to_string(),
                args: String::new(),
            });
        }
        if !skill
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return None;
        }
        return Some(IncomingCommand {
            name: format!("skill:{skill}"),
            args: args.to_string(),
        });
    }

    // `/agents` is a friendlier alias for `/agent`; both accept the same
    // subcommands and comma-separated roster expressions.
    if lower == "agents" {
        return Some(IncomingCommand {
            name: "agent".to_string(),
            args: args.to_string(),
        });
    }

    // `/sessions` is the list form of `/session`.
    if lower == "sessions" {
        let args = if args.is_empty() {
            "ls".to_string()
        } else {
            format!("ls {args}")
        };
        return Some(IncomingCommand {
            name: "session".to_string(),
            args,
        });
    }

    lookup(&lower)?;
    Some(IncomingCommand {
        name: lower,
        args: args.to_string(),
    })
}

/// Split a command using the same name syntax as the external inventory.
#[must_use]
pub fn split_slash(text: &str) -> Option<(String, String)> {
    let (name, args) = slash_parts(text)?;
    morpheus_agents::inventory::identifier(name)
        .then(|| (name.to_ascii_lowercase(), args.to_string()))
}

fn slash_parts(text: &str) -> Option<(&str, &str)> {
    let rest = text.trim_start().strip_prefix('/')?;
    let mut parts = rest.splitn(2, char::is_whitespace);
    let name = parts.next().filter(|name| !name.is_empty())?;
    Some((name, parts.next().unwrap_or_default().trim()))
}

impl IncomingCommand {
    /// Resolve `/agent`'s arguments.
    ///
    /// The roster expression is kept raw here: validating names needs the
    /// installed set, which is runtime state, not grammar. Only the fixed
    /// subcommands are resolved at parse time so a misspelled one (`/agent ls
    /// foo`) gets a usage message instead of an "unknown agent" error.
    fn agent_command(&self) -> AgentCommand {
        let words: Vec<String> = self
            .args
            .split_whitespace()
            .map(str::to_ascii_lowercase)
            .collect();
        match words.as_slice() {
            [] => AgentCommand::List,
            [word] if word == "ls" => AgentCommand::List,
            [ls, all] if ls == "ls" && all == "all" => AgentCommand::ListAll,
            [off] if off == "off" => AgentCommand::Off,
            [remove, rest @ ..] if remove == "remove" => {
                if rest.is_empty() {
                    AgentCommand::Usage(
                        "`/agent remove <name>` removes every instance of that agent (e.g. \
                         `/agent remove claude`)."
                            .to_string(),
                    )
                } else {
                    AgentCommand::Remove(rest.join(" "))
                }
            }
            [reset, name] if reset == "reset" => AgentCommand::Reset(name.clone()),
            [model, name, model_id] if model == "model" => AgentCommand::Model {
                name: name.clone(),
                model: model_id.clone(),
            },
            [model, name] if model == "model" => AgentCommand::ModelStatus(name.clone()),
            [ls, ..] if ls == "ls" => AgentCommand::Usage(
                "`/agent ls` lists the agents; `/agent ls all` also shows the ones that are not \
                 installed.\n  try: `/agent ls` or `/agent ls all`"
                    .to_string(),
            ),
            [off, ..] if off == "off" => AgentCommand::Usage(
                "`/agent off` takes no arguments.\n  try: `/agent off`\n  note: to drop one \
                 agent use `/agent remove <name>`."
                    .to_string(),
            ),
            [reset, ..] if reset == "reset" => AgentCommand::Usage(
                "`/agent reset <name>` drops one agent's session and takes exactly one name.\n  \
                 try: `/agent reset claude` or `/agent reset claude#2`"
                    .to_string(),
            ),
            [model, ..] if model == "model" => AgentCommand::Usage(
                "`/agent model <name>` shows the model for one agent; `/agent model <name> \
                 <model>` sets it.\n  try: `/agent model claude` or `/agent model claude \
                 sonnet-4`"
                    .to_string(),
            ),
            _ => AgentCommand::Set(self.args.clone()),
        }
    }

    /// Resolve `/session`'s arguments.
    fn session_command(&self) -> SessionCommand {
        let words: Vec<&str> = self.args.split_whitespace().collect();
        match words.as_slice() {
            [] => SessionCommand::List,
            [word] if word.eq_ignore_ascii_case("ls") => SessionCommand::List,
            [word] if word.eq_ignore_ascii_case("new") => SessionCommand::New,
            [flag, id] if flag.eq_ignore_ascii_case("-c") => {
                SessionCommand::Continue { id: (*id).into(), name: None }
            }
            [flag, id, map, name] if flag.eq_ignore_ascii_case("-c")
                && (map.eq_ignore_ascii_case("--map") || map.eq_ignore_ascii_case("-m")) =>
            {
                SessionCommand::Continue { id: (*id).into(), name: Some((*name).into()) }
            }
            [flag, id, name] if flag.eq_ignore_ascii_case("--map") => {
                SessionCommand::Map { id: (*id).into(), name: (*name).into() }
            }
            _ => SessionCommand::Usage(
                "Use `/sessions` to list sessions, `/session -c <id>` to open one, \
                 `/session -c <id> --map <name>` to name and open it, \
                 `/session --map <id> <name>` to name it in place, or `/session new` to start fresh."
                    .to_string(),
            ),
        }
    }

    /// Resolve `/cwd`'s arguments.
    ///
    /// The grammar needs a TARGET:
    ///
    /// - no arguments - list the selected instances and their directories;
    /// - `<agent>[#n]` - report that instance;
    /// - `<agent>[#n] <path>` - move that instance;
    /// - `<agent>[#n] reset|off|exit` - drop its override.
    ///
    /// `all` stands in for the target on the mutating forms. Names are not
    /// validated here (that needs the live roster); the handler refuses
    /// unknown and unselected ones. `morpheus` is rejected at once: the main
    /// agent is not a pane and never moves.
    fn cwd_command(&self) -> CwdCommand {
        let mut words = self.args.split_whitespace();
        let Some(first) = words.next() else {
            return CwdCommand::List;
        };
        let rest: Vec<&str> = words.collect();
        let target = first.to_ascii_lowercase();
        if target == "morpheus" || target.starts_with("morpheus#") {
            return CwdCommand::Usage(
                "`morpheus` is the main agent: it has no pane working directory. Pick a selected \
                 external agent (send `/cwd` to list them)."
                    .to_string(),
            );
        }
        let path = rest.join(" ");
        if path.is_empty() {
            return CwdCommand::Status(target);
        }
        if matches!(path.to_ascii_lowercase().as_str(), "reset" | "off" | "exit") {
            return CwdCommand::Reset(target);
        }
        CwdCommand::Set { target, path }
    }

    /// Validate the arguments and resolve what to run.
    #[must_use]
    pub fn action(&self) -> Action {
        if self.name == "skill" {
            return Action::SkillsList;
        }
        if let Some(skill) = self.name.strip_prefix("skill:") {
            return if skill.is_empty() {
                Action::SkillsList
            } else {
                Action::Skill(skill.to_string())
            };
        }
        match self.name.as_str() {
            "help" => {
                if self.args.is_empty() {
                    Action::Help
                } else {
                    Action::Usage("`/help` takes no arguments.".to_string())
                }
            }
            "agent" => Action::Agent(self.agent_command()),
            "session" => Action::Session(self.session_command()),
            "confidence" => match ConfidenceCommand::parse(&self.args) {
                Ok(command) => Action::Confidence(command),
                Err(usage) => Action::Usage(format!("Use `{usage}`.")),
            },
            "human" => {
                let mut words = self.args.split_whitespace();
                match (words.next(), words.next()) {
                    (None, _) => Action::Humanize(None),
                    (Some(word), None) => match word.to_ascii_lowercase().as_str() {
                        "on" => Action::Humanize(Some(true)),
                        "off" => Action::Humanize(Some(false)),
                        _ => Action::Usage(
                            "`/human` takes `on` or `off` (e.g. `/human on`).".to_string(),
                        ),
                    },
                    (Some(_), Some(_)) => {
                        Action::Usage("`/human` takes one argument: `on` or `off`.".to_string())
                    }
                }
            }
            "stop" => {
                let mut words = self.args.split_whitespace();
                match (words.next(), words.next()) {
                    (None, _) => Action::Stop(None),
                    (Some(target), None) => Action::Stop(Some(target.into())),
                    _ => Action::Usage("Use `/stop [<id-or-name>]`.".to_string()),
                }
            }
            "cwd" => Action::Cwd(self.cwd_command()),
            "mode" => {
                let mut words = self.args.split_whitespace();
                match (words.next(), words.next()) {
                    (Some(word), None) => match mode::parse(word) {
                        Some(mode) => Action::SetMode(mode),
                        None => Action::Usage(format!(
                            "Unknown mode `{word}`. Available modes: {}.",
                            mode::options()
                        )),
                    },
                    (None, _) => Action::Usage(format!(
                        "Name the mode: {}. Expected `/mode <mode>`.",
                        mode::options()
                    )),
                    (Some(_), Some(_)) => Action::Usage(
                        "`/mode` takes exactly one mode name (e.g. `/mode build`).".to_string(),
                    ),
                }
            }
            // `parse` only returns registered names, so this is unreachable
            // in practice; answering with the usage line beats a silent
            // no-op if the registry and this match ever drift.
            other => Action::Usage(format!(
                "`/{other}` has no handler. Send `/help` for the command list."
            )),
        }
    }
}

/// The `/help` body.
#[must_use]
pub fn help_text() -> String {
    let mut text = String::from("*Morpheus on WhatsApp*\n\nCommands (case-insensitive):\n");
    for command in COMMANDS {
        text.push_str(&format!("• {} - {}\n", command.usage, command.summary));
    }
    text.push_str("\nSkills:\n• `/skill` or `/skills` lists the available skills.\n• `/skill:<name>` starts the agent with that skill's prompt.\n\nSessions:\n• Each chat keeps saved sessions; a new session starts fresh and agents are never resumed automatically.\n• `/sessions` lists saved sessions with a copyable `/session -c <id>` line.\n• `/session -c <id>` opens a saved session when the current one is idle.\n• `/session -c <id> --map <name>` (or `-m`) opens it while work in the previous session continues.\n• `/session --map <id> <name>` assigns a name without switching.\n• `@<id-or-name> message` reaches that session's main agent. Use `@<id-or-name>:<agent> message` for a linked agent.\n• `/session new` starts a fresh session; link agents with `/agent <name>`.\n\nAgent commands:\n• `/agent` and `/agents` are synonyms.\n• `/agent <name>` adds an agent and keeps the ones already selected.\n• `/agent <name1>,<name2>` adds several at once.\n• `/agent claude,claude` keeps at least two Claude instances.\n• `/agent remove <name>` removes every instance of that agent; `/agent off` clears all.\n\nWorking directories:\n");
    if let Some(cwd) = lookup("cwd") {
        text.push_str(&format!("• {} - {}\n", cwd.usage, cwd.summary));
    }
    text.push_str(
        "• External agents start in this chat's workspace. `/cwd <agent> <path>` moves one \
         (or `/cwd all <path>`); `/cwd` lists them and `/cwd <agent> reset` returns it.\n\n\
         Modes:\n",
    );
    for (name, description) in mode::ALL {
        text.push_str(&format!("• {name} - {description}\n"));
    }
    text.push_str(
        "\nExternal agents:\n• Select ACP agents with `/agent claude,codex` (up to 4).\n\
         • Address one explicitly: `@claude fix the build`; add `#2` for an instance.\n\
         • `@all` reaches every selected instance.\n\
         • No prefix means the main agent (`morpheus`), always.\n\
         • External replies are labeled; an unlabeled reply is the main agent's.\n\n\
         Humanized replies:\n\
         • `/human on` shows “typing…” while an agent is working. Replies go out \
         when ready. It is off by default and does not apply to the self-chat or local commands.\n\n\
         Send any other message to talk to the agent. A message that only \
         looks like a path (e.g. /usr/bin/env) is treated as normal text.",
    );
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(name: &str, args: &str) -> IncomingCommand {
        IncomingCommand {
            name: name.to_string(),
            args: args.to_string(),
        }
    }

    #[test]
    fn registered_commands_are_detected() {
        assert_eq!(
            parse("/help"),
            Some(cmd("help", "")),
            "a bare command is still a command"
        );
        assert_eq!(parse("/mode build"), Some(cmd("mode", "build")));
        assert_eq!(parse("/agent"), Some(cmd("agent", "")));
        assert_eq!(
            parse("/agent claude, codex"),
            Some(cmd("agent", "claude, codex"))
        );
        assert_eq!(
            parse("   /mode   yolo   "),
            Some(cmd("mode", "yolo")),
            "leading whitespace and the argument tail are trimmed"
        );
    }

    #[test]
    fn commands_are_case_insensitive() {
        for spelling in ["/help", "/HELP", "/Help", "/hElP"] {
            assert_eq!(parse(spelling), Some(cmd("help", "")), "{spelling}");
        }
        // The command name is normalized; the argument tail is preserved as
        // typed (mode parsing is itself case-insensitive).
        for (spelling, args) in [
            ("/mode BUILD", "BUILD"),
            ("/MODE Build", "Build"),
            ("/Mode bUiLd", "bUiLd"),
        ] {
            assert_eq!(parse(spelling), Some(cmd("mode", args)), "{spelling}");
        }
    }

    #[test]
    fn paths_and_prose_are_not_commands() {
        // The false positives this grammar exists to avoid: a leading slash
        // is not enough, and the name must be a registered command.
        for text in [
            "/usr/bin/env",
            "/home/me/report.txt is broken",
            "/etc",
            "/ano que vem",
            "and/or",
            "https://example.com/mode",
            "/",
            "/ help",
            "/mode:build",
            "/mod build",
            "/mode.build",
            "/agentx",
            "/agent.foo",
            "/agent:build",
        ] {
            assert_eq!(parse(text), None, "{text:?} must stay a normal message");
        }
    }

    #[test]
    fn skill_and_skills_show_the_skills_card_and_named_skill_runs_one() {
        assert_eq!(parse("/skill"), Some(cmd("skill", "")));
        assert_eq!(parse("/SKILLS"), Some(cmd("skill", "")));
        assert_eq!(parse("/Skill:"), Some(cmd("skill", "")));
        assert_eq!(parse("/skill:deploy"), Some(cmd("skill:deploy", "")));
        assert_eq!(parse("/SKILL:My-Skill"), Some(cmd("skill:my-skill", "")));
        assert_eq!(parse("/skill").unwrap().action(), Action::SkillsList);
        assert_eq!(
            parse("/skill:deploy").unwrap().action(),
            Action::Skill("deploy".to_string())
        );
        // Colon form with an invalid skill name stays ordinary text.
        assert_eq!(parse("/skill:a/b"), None);
    }

    #[test]
    fn agent_and_agents_are_synonyms_for_every_form() {
        for (singular, plural) in [
            ("/agent", "/agents"),
            ("/agent ls", "/agents ls"),
            ("/agent ls all", "/agents ls all"),
            ("/agent off", "/agents off"),
            ("/agent remove claude,codex", "/agents remove claude,codex"),
            ("/agent reset claude", "/agents reset claude"),
            (
                "/agent model claude sonnet-4",
                "/agents model claude sonnet-4",
            ),
            ("/agent claude,codex", "/agents claude,codex"),
        ] {
            let a = parse(singular).unwrap_or_else(|| panic!("{singular} must parse"));
            let b = parse(plural).unwrap_or_else(|| panic!("{plural} must parse"));
            assert_eq!(a, b, "{singular} and {plural} must resolve the same way");
        }
        assert_eq!(
            parse("/AGENTS Claude, codex"),
            parse("/agent Claude, codex")
        );
        assert!(matches!(
            parse("/agents claude,codex").unwrap().action(),
            Action::Agent(AgentCommand::Set(_))
        ));
    }

    #[test]
    fn session_lists_opens_and_starts_fresh_sessions() {
        assert_eq!(parse("/sessions"), Some(cmd("session", "ls")));
        assert_eq!(parse("/SESSION"), Some(cmd("session", "")));
        assert_eq!(parse("/SESSIONS"), Some(cmd("session", "ls")));
        assert_eq!(parse("/session"), Some(cmd("session", "")));
        assert_eq!(parse("/session ls"), Some(cmd("session", "ls")));
        assert_eq!(parse("/session new"), Some(cmd("session", "new")));
        assert_eq!(
            parse("/session -c 1766000000000"),
            Some(cmd("session", "-c 1766000000000"))
        );
        assert_eq!(
            cmd("session", "").action(),
            Action::Session(SessionCommand::List)
        );
        assert_eq!(
            cmd("session", "ls").action(),
            Action::Session(SessionCommand::List)
        );
        assert_eq!(
            cmd("session", "new").action(),
            Action::Session(SessionCommand::New)
        );
        assert_eq!(
            cmd("session", "-c 42").action(),
            Action::Session(SessionCommand::Continue {
                id: "42".into(),
                name: None
            })
        );
        for flag in ["--map", "-m"] {
            assert_eq!(
                cmd("session", &format!("-c 42 {flag} Checkout")).action(),
                Action::Session(SessionCommand::Continue {
                    id: "42".into(),
                    name: Some("Checkout".into())
                })
            );
        }
        assert_eq!(
            cmd("session", "--map 42 Checkout").action(),
            Action::Session(SessionCommand::Map {
                id: "42".into(),
                name: "Checkout".into()
            })
        );
        for args in ["-c", "-c a b", "open 42"] {
            match cmd("session", args).action() {
                Action::Session(SessionCommand::Usage(message)) => {
                    assert!(message.contains("/session -c <id>"), "{args}: {message}");
                }
                other => panic!("{args}: expected usage, got {other:?}"),
            }
        }
    }

    #[test]
    fn help_explains_sessions_and_copyable_commands() {
        let help = help_text();
        assert!(help.contains("/sessions"), "{help}");
        assert!(help.contains("/session -c <id>"), "{help}");
        assert!(help.contains("/session new"), "{help}");
        assert!(help.contains("never resumed automatically"), "{help}");
    }

    #[test]
    fn a_slash_inside_the_argument_is_allowed() {
        // Only the NAME is restricted; arguments can be anything the
        // command accepts (today `/mode build`, but the grammar must not
        // bake that in).
        assert_eq!(parse("/mode build/extra"), Some(cmd("mode", "build/extra")));
    }

    #[test]
    fn mode_arguments_are_validated_explicitly() {
        assert_eq!(cmd("mode", "build").action(), Action::SetMode(Mode::Build));
        assert_eq!(cmd("mode", "YOLO").action(), Action::SetMode(Mode::Yolo));

        match cmd("mode", "").action() {
            Action::Usage(message) => assert!(message.contains("Name the mode"), "{message}"),
            other => panic!("expected usage, got {other:?}"),
        }
        match cmd("mode", "turbo").action() {
            Action::Usage(message) => assert!(message.contains("Unknown mode"), "{message}"),
            other => panic!("expected usage, got {other:?}"),
        }
        match cmd("mode", "build extra").action() {
            Action::Usage(message) => assert!(message.contains("exactly one"), "{message}"),
            other => panic!("expected usage, got {other:?}"),
        }
    }

    #[test]
    fn stop_accepts_at_most_one_session_reference() {
        assert_eq!(cmd("stop", "").action(), Action::Stop(None));
        assert_eq!(
            cmd("stop", "checkout").action(),
            Action::Stop(Some("checkout".into()))
        );
        assert!(matches!(cmd("stop", "too many").action(), Action::Usage(_)));
        assert_eq!(parse("/STOP"), Some(cmd("stop", "")));
    }

    #[test]
    fn agent_reset_and_model_are_resolved_at_parse_time() {
        assert_eq!(
            cmd("agent", "reset claude#2").action(),
            Action::Agent(AgentCommand::Reset("claude#2".to_string()))
        );
        assert_eq!(
            cmd("agent", "model claude sonnet-4").action(),
            Action::Agent(AgentCommand::Model {
                name: "claude".to_string(),
                model: "sonnet-4".to_string()
            })
        );
    }

    #[test]
    fn agent_lists_and_off_are_resolved_at_parse_time() {
        assert_eq!(cmd("agent", "").action(), Action::Agent(AgentCommand::List));
        assert_eq!(
            cmd("agent", "LS").action(),
            Action::Agent(AgentCommand::List),
            "subcommands are case-insensitive"
        );
        assert_eq!(
            cmd("agent", "ls all").action(),
            Action::Agent(AgentCommand::ListAll)
        );
        assert_eq!(
            cmd("agent", "off").action(),
            Action::Agent(AgentCommand::Off)
        );
    }

    #[test]
    fn agent_keeps_the_roster_expression_raw_for_runtime_validation() {
        assert_eq!(
            cmd("agent", " Claude , codex ").action(),
            Action::Agent(AgentCommand::Set(" Claude , codex ".to_string())),
            "canonicalization and installation are runtime checks"
        );
    }

    #[test]
    fn malformed_agent_spellings_get_usage_not_a_roster_change() {
        for args in ["ls foo", "ls all extra", "off extra", "reset", "reset a b"] {
            match cmd("agent", args).action() {
                Action::Agent(AgentCommand::Usage(message)) => {
                    assert!(message.contains("/agent"), "{args}: {message}");
                }
                other => panic!("{args}: expected usage, got {other:?}"),
            }
        }
    }

    #[test]
    fn agent_model_without_a_model_reports_the_current_pick() {
        assert_eq!(
            cmd("agent", "model claude").action(),
            Action::Agent(AgentCommand::ModelStatus("claude".to_string()))
        );
        assert_eq!(
            cmd("agent", "MODEL Claude").action(),
            Action::Agent(AgentCommand::ModelStatus("claude".to_string()))
        );
    }

    #[test]
    fn human_toggles_and_reports() {
        assert_eq!(cmd("human", "").action(), Action::Humanize(None));
        assert_eq!(cmd("human", "on").action(), Action::Humanize(Some(true)));
        assert_eq!(cmd("human", "OFF").action(), Action::Humanize(Some(false)));
        assert_eq!(parse("/HUMAN On"), Some(cmd("human", "On")));

        for args in ["maybe", "on off", "on extra"] {
            match cmd("human", args).action() {
                Action::Usage(message) => assert!(message.contains("/human"), "{args}: {message}"),
                other => panic!("{args}: expected usage, got {other:?}"),
            }
        }
    }

    #[test]
    fn help_mentions_the_simulated_typing_setting() {
        let help = help_text();
        assert!(help.contains("/human on"), "{help}");
        assert!(help.contains("off by default"), "{help}");
        assert!(help.contains("while an agent is working"), "{help}");
        assert!(help.contains("does not apply to the self-chat"), "{help}");
    }

    #[test]
    fn help_mentions_external_agents_and_the_no_prefix_rule() {
        let help = help_text();
        assert!(help.contains("/agent"), "{help}");
        assert!(help.contains("No prefix means the main agent"), "{help}");
        assert!(help.contains("@all"), "{help}");
        assert!(help.contains("#2"), "{help}");
        assert!(help.contains("labeled"), "{help}");
    }

    #[test]
    fn help_takes_no_arguments() {
        assert_eq!(cmd("help", "").action(), Action::Help);
        assert!(matches!(cmd("help", "mode").action(), Action::Usage(_)));
    }

    #[test]
    fn tui_only_commands_are_not_published() {
        for name in TUI_ONLY_COMMANDS {
            assert!(
                lookup(name).is_none(),
                "TUI-only command `/{name}` must not be exposed on WhatsApp"
            );
            assert_eq!(parse(&format!("/{name}")), None);
            assert!(!help_text().contains(&format!("/{name}")));
        }
    }

    #[test]
    fn cwd_needs_an_agent_target_and_never_reaches_the_main_agent() {
        assert_eq!(cmd("cwd", "").action(), Action::Cwd(CwdCommand::List));
        assert_eq!(
            cmd("cwd", "claude").action(),
            Action::Cwd(CwdCommand::Status("claude".into()))
        );
        assert_eq!(
            cmd("cwd", "claude#2 /tmp/other project").action(),
            Action::Cwd(CwdCommand::Set {
                target: "claude#2".into(),
                path: "/tmp/other project".into(),
            }),
            "a path with spaces is one argument"
        );
        assert_eq!(
            cmd("cwd", "all reset").action(),
            Action::Cwd(CwdCommand::Reset("all".into()))
        );
        match cmd("cwd", "morpheus /tmp").action() {
            Action::Cwd(CwdCommand::Usage(message)) => {
                assert!(message.contains("main agent"), "{message}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(parse("/CWD claude"), Some(cmd("cwd", "claude")));
    }

    #[test]
    fn help_lists_every_published_command_and_mode() {
        let help = help_text();
        for command in COMMANDS {
            assert!(
                help.contains(command.usage),
                "help is missing {}",
                command.usage
            );
        }
        for (name, _) in mode::ALL {
            assert!(help.contains(name), "help is missing mode {name}");
        }
    }
}
