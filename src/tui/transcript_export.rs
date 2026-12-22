//! Export of the session's model-facing transcript to Markdown.
//!
//! The export transpiles exactly the view the agent sees at this moment: the
//! persisted context records replayed through
//! [`morpheus::harness::context::ContextManager::export_markdown`], whose
//! projection mirrors `build_messages` (the `visible_from` boundary, the
//! `hidden` set, checkpoint coverage and masked tool results all apply).
//! Nothing else reaches the file: no JSONL envelope, no event ids, no
//! display-only bookkeeping - each context item becomes one Markdown section
//! separated by a blank line.
//!
//! The file is written to the user's current working directory as
//! `{session-name}-{uuid}.md`, where the name is the session title sanitized
//! into a slug and the uuid is a fresh v4 identifier (OS entropy, the same
//! generator the telemetry pipeline uses).

use std::path::{Path, PathBuf};

use crate::session::store::SessionStore;
use crate::types::Session;

/// Export the CURRENT agent-visible transcript of `session` as Markdown into
/// `cwd`, returning the path of the written file.
///
/// The agent's view normally lives in the persisted context records, not in
/// the display messages. External harnesses (ACP or a native server) do not
/// record Morpheus context, so when the store has no embedded context the
/// export falls back to the session's persisted display messages.
pub fn export_session_transcript(
    store: &SessionStore,
    session: &Session,
    cwd: &Path,
) -> std::io::Result<PathBuf> {
    if let Some(state) = store.load_context(&session.id) {
        return morpheus::session::export::write_transcript(&state, &session.title, cwd);
    }
    morpheus::session::export::write_display_transcript(&session.messages, &session.title, cwd)
}

#[cfg(test)]
use morpheus::session::export::slugify;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Message, MessageRole, Part, TextPart};
    use morpheus::harness::context::{ContextItem, ContextManagerState};
    use std::collections::{HashMap, HashSet, VecDeque};

    fn session(id: &str, title: &str) -> Session {
        Session {
            id: id.into(),
            title: title.into(),
            created_at: 0,
            messages: vec![Message {
                id: "msg-0".into(),
                role: MessageRole::User,
                parts: vec![Part::Text(TextPart {
                    text: "hello".into(),
                    synthetic: false,
                })],
                created_at: 0,
                agent: None,
                model: None,
            }],
            title_generated: false,
            provider: None,
            model: None,
            reasoning: None,
            agents_panes: None,
            agents_mode_open: false,
            agents_hidden: Vec::new(),
            input_history: Vec::new(),
            ctx_ids: HashMap::new(),
            main_agent_worktree: None,
            execution: Default::default(),
        }
    }

    fn state(items: Vec<ContextItem>) -> ContextManagerState {
        ContextManagerState {
            items: items.into_iter().collect::<VecDeque<_>>(),
            next_id: 42,
            max_tokens: 100_000,
            overflow_model: None,
            split: None,
            map_reduce: None,
            visible_from: None,
            hidden: HashSet::new(),
            masked: HashSet::new(),
            todo: None,
            last_tool_set: None,
        }
    }

    #[test]
    fn slugify_produces_file_name_safe_slugs() {
        assert_eq!(slugify("Fix the Build!"), "fix-the-build");
        assert_eq!(slugify("  spaces  everywhere "), "spaces-everywhere");
        assert_eq!(slugify("açores não-ASCII"), "a-ores-n-o-ascii");
        assert_eq!(slugify("---"), "session");
        assert_eq!(slugify(""), "session");
        assert!(slugify(&"long ".repeat(40)).len() <= 60);
    }

    #[test]
    fn export_writes_the_agent_view_and_hides_invisible_items() {
        let dir = tempfile::tempdir().unwrap();
        let sessions_dir = dir.path().join("hash");
        std::fs::create_dir_all(&sessions_dir).unwrap();
        let store = SessionStore::with_dir(sessions_dir, "hash".into());
        let session = session("export-1", "Export Me");
        let mut hidden = HashSet::new();
        hidden.insert(2);
        let context = ContextManagerState {
            hidden,
            ..state(vec![
                ContextItem::User {
                    id: 1,
                    original: "the prompt".into(),
                    synthetic: false,
                },
                ContextItem::Assistant {
                    id: 2,
                    original: "hidden answer".into(),
                    closable: true,
                    reasoning: None,
                },
                ContextItem::Assistant {
                    id: 3,
                    original: "visible answer".into(),
                    closable: true,
                    reasoning: None,
                },
            ])
        };
        store.save_session_with_context(&session, &context);

        let path = export_session_transcript(&store, &session, dir.path()).unwrap();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        assert!(name.starts_with("export-me-"), "slug prefix, got {name}");
        assert!(name.ends_with(".md"));
        // `session id` length + uuid shape: "export-me-" + 36 chars + ".md".
        assert_eq!(name.len(), "export-me-".len() + 36 + 3);

        let transcript = std::fs::read_to_string(&path).unwrap();
        assert!(transcript.contains("## User\n\nthe prompt"));
        assert!(transcript.contains("## Assistant\n\nvisible answer"));
        assert!(
            !transcript.contains("hidden answer"),
            "hidden items are outside the agent's view"
        );
    }

    #[test]
    fn export_falls_back_to_display_messages_without_context() {
        let dir = tempfile::tempdir().unwrap();
        let sessions_dir = dir.path().join("hash");
        std::fs::create_dir_all(&sessions_dir).unwrap();
        let store = SessionStore::with_dir(sessions_dir, "hash".into());
        let session = session("export-2", "Display Only");
        // An external-harness save: display messages only, no context records.
        store.save_session(&session);

        let path = export_session_transcript(&store, &session, dir.path()).unwrap();
        let transcript = std::fs::read_to_string(&path).unwrap();
        assert!(transcript.contains("## User\n\nhello"));
    }
}
