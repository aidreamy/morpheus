use std::{fs, io::Write, path::Path};

use morpheus::server::{ClientError, DeleteSummary, LocalClient, LocalEditor};
use morpheus::session::store::SessionStore;
use morpheus::types::{Message, MessageRole, Session};
use serde_json::json;
use tokio::process::Command;

#[tokio::test]
async fn app_server_cli_serves_local_history_as_a_child() {
    let sandbox = tempfile::tempdir().unwrap();
    let workspace = sandbox.path().join("workspace");
    let data = sandbox.path().join("data");
    fs::create_dir(&workspace).unwrap();

    let mut command = Command::new(env!("CARGO_BIN_EXE_morpheus"));
    command
        .current_dir(&workspace)
        .env("MORPHEUS_CONFIG_DIR", sandbox.path().join("config"))
        .env("MORPHEUS_DATA_DIR", &data);
    let client = LocalClient::new(command);
    assert!(!data.exists(), "constructing a client started its process");

    let catalog = client.list_page(None).await.unwrap();
    assert!(catalog.rows.is_empty());
    assert_eq!(catalog.unreadable_files, 0);
    assert!(client.latest_session().await.unwrap().is_none());

    let history_dir = only_child(&data.join("sessions"));
    let empty_file = history_dir.join("session-empty-tail.jsonl");
    fs::write(&empty_file, "\n").unwrap();
    assert_rpc_error(client.read_page("empty-tail", None).await, -32004);
    fs::OpenOptions::new()
        .append(true)
        .open(&empty_file)
        .unwrap()
        .write_all(b"{broken json}\n")
        .unwrap();
    assert_rpc_error(client.read_page("empty-tail", None).await, -32005);
    fs::remove_file(empty_file).unwrap();

    let store = SessionStore::with_dir(history_dir.clone(), "app-server-test".into());
    let mut session: Session = serde_json::from_value(json!({
        "id": "12345",
        "title": "Saved session",
        "messages": [],
        "created_at": 12345,
        "title_generated": true
    }))
    .unwrap();
    session.messages = (0..66)
        .map(|index| Message {
            id: format!("message-{index}"),
            role: if index == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            },
            parts: Vec::new(),
            created_at: 12345 + index,
            agent: None,
            model: None,
        })
        .collect();
    store.save_session(&session);

    let (catalog, latest) = tokio::join!(client.list_page(None), client.latest_session());
    assert_eq!(catalog.unwrap().rows[0].session_id, session.id);
    assert_eq!(latest.unwrap().unwrap().session_id, session.id);

    let first = client.read_page(&session.id, None).await.unwrap();
    assert_eq!(first.messages.len(), 64);
    let cursor = first.next.unwrap();
    let last = client.read_page(&session.id, Some(&cursor)).await.unwrap();
    assert_eq!(last.messages[0].id, "message-64");
    assert_eq!(last.messages.len(), 2);
    assert!(last.next.is_none());
    assert_rpc_error(client.read_page("missing", None).await, -32004);

    store.update_title(&session.id, "Queued rename");
    SessionStore::writer_barrier().await.unwrap();
    assert_eq!(
        client.list_page(None).await.unwrap().rows[0].title,
        "Queued rename"
    );
    assert_rpc_error(client.read_page(&session.id, Some(&cursor)).await, -32007);

    fs::write(history_dir.join("session-damaged.jsonl"), "{bad json}\n").unwrap();
    let catalog = client.list_page(None).await.unwrap();
    assert_eq!(catalog.rows.len(), 1);
    assert_eq!(catalog.unreadable_files, 1);
    assert_rpc_error(client.read_page("damaged", None).await, -32005);

    fs::rename(&history_dir, sandbox.path().join("history-moved")).unwrap();
    assert_rpc_error(client.list_page(None).await, -32006);
    client.shutdown().await.unwrap();

    // Reopening starts a new process, which initializes a fresh catalog at
    // the same workspace path. The closed client has no cached rows to leak.
    assert!(client.list_page(None).await.unwrap().rows.is_empty());

    // Pre-feature histories are offered through the same paged API.
    let header = json!({
        "title": "Legacy session",
        "title_generated": false,
        "created_at": 1,
        "cwd": workspace,
    });
    let line = json!({"Message": {
        "id": "legacy-message",
        "role": "user",
        "created_at": 1,
        "parts": [],
    }});
    let contents = format!("{header}\n{line}\n");
    for id in 1000..1066 {
        fs::write(history_dir.join(format!("session-{id}.jsonl")), &contents).unwrap();
    }
    let first = client.list_page(None).await.unwrap();
    assert_eq!(first.rows.len(), 64);
    assert_eq!(first.rows[0].session_id, "1065");
    fs::remove_file(history_dir.join("session-1001.jsonl")).unwrap();
    let last = client.list_page(first.next.as_deref()).await.unwrap();
    assert_eq!(last.rows.len(), 2);
    assert_eq!(last.rows[0].session_id, "1001");
    assert!(last.next.is_none());
    let refreshed = client.list_page(None).await.unwrap();
    let last = client.list_page(refreshed.next.as_deref()).await.unwrap();
    assert_eq!(last.rows.len(), 1);
    assert_eq!(last.rows[0].session_id, "1000");
    let (one, two) = tokio::join!(client.poll_catalog(None), client.poll_catalog(None));
    let snapshot = one.unwrap().unwrap();
    let other = two.unwrap().unwrap();
    assert_eq!(snapshot.rows.len(), 65);
    assert_eq!(snapshot.rows, other.rows);
    assert_eq!(snapshot.revision, other.revision);
    assert!(
        client
            .poll_catalog(Some(snapshot.revision))
            .await
            .unwrap()
            .is_none()
    );

    let oversized_metadata_path = history_dir.join("session-large-metadata.jsonl");
    let mut oversized_metadata = header.clone();
    oversized_metadata["model"] = json!("x".repeat(5 * 1024 * 1024));
    fs::write(&oversized_metadata_path, format!("{oversized_metadata}\n")).unwrap();
    let partial = client
        .poll_catalog(Some(snapshot.revision))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(partial.rows, snapshot.rows);
    assert_eq!(partial.unreadable_files, 1);
    fs::remove_file(oversized_metadata_path).unwrap();
    let repaired = client
        .poll_catalog(Some(partial.revision))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(repaired.revision, snapshot.revision);
    assert_eq!(repaired.unreadable_files, 0);
    let legacy = client.read_page("1000", None).await.unwrap();
    assert_eq!(legacy.messages[0].id, "legacy-message");

    let first_file = history_dir.join("session-legacy-first.jsonl");
    let second_file = history_dir.join("session-legacy-second.jsonl");
    let long_transcript = format!("{header}\n{}", format!("{line}\n").repeat(65));
    fs::write(&first_file, &long_transcript).unwrap();
    fs::write(&second_file, &long_transcript).unwrap();
    let first_page = client.read_page("legacy-first", None).await.unwrap();
    let cursor = first_page.next.as_ref().unwrap();
    assert_rpc_error(
        client.read_page("legacy-second", Some(cursor)).await,
        -32602,
    );
    fs::rename(&first_file, sandbox.path().join("legacy-original")).unwrap();
    fs::write(&first_file, &long_transcript).unwrap();
    assert_rpc_error(client.read_page("legacy-first", Some(cursor)).await, -32007);

    fs::write(
        history_dir.join("session-no-header.jsonl"),
        format!("{line}\n"),
    )
    .unwrap();
    assert_rpc_error(client.read_page("no-header", None).await, -32005);

    let large_title = json!({
        "title": "😀".repeat(2300000), "title_generated": true, "created_at": 2, "cwd": workspace,
    });
    fs::write(
        history_dir.join("session-zz-large-title.jsonl"),
        format!("{large_title}\n{line}\n"),
    )
    .unwrap();
    let rows = client.list_page(None).await.unwrap().rows;
    assert_eq!(rows[0].session_id, "zz-large-title");
    assert!(rows[0].title.len() <= 4096 && rows[0].title.ends_with('…'));
    assert_eq!(
        client.latest_session_id().await.unwrap().as_deref(),
        Some("zz-large-title")
    );

    let oversized = json!({"Message": {
        "id": "large-message",
        "role": "user",
        "created_at": 1,
        "parts": [{"type": "Text", "text": "x".repeat(4 * 1024 * 1024), "synthetic": false}],
    }});
    fs::write(
        history_dir.join("session-large.jsonl"),
        format!("{header}\n{oversized}\n"),
    )
    .unwrap();
    assert_rpc_error(client.read_page("large", None).await, -32008);
    client.shutdown().await.unwrap();
}

#[tokio::test]
async fn the_server_deletes_only_confirmed_unclaimed_catalog_histories() {
    let sandbox = tempfile::tempdir().unwrap();
    let workspace = sandbox.path().join("workspace");
    let data = sandbox.path().join("data");
    fs::create_dir(&workspace).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_morpheus"));
    command
        .current_dir(&workspace)
        .env("MORPHEUS_CONFIG_DIR", sandbox.path().join("config"))
        .env("MORPHEUS_DATA_DIR", &data);
    let client = LocalClient::new(command);
    assert!(client.list_page(None).await.unwrap().rows.is_empty());

    let history_dir = only_child(&data.join("sessions"));
    let store = SessionStore::with_dir(history_dir.clone(), "app-server-test".into());
    let mut session: Session = serde_json::from_value(json!({
        "id": "pane",
        "title": "History",
        "messages": [],
        "created_at": 0,
        "title_generated": false
    }))
    .unwrap();
    for id in ["pane", "busy", "native-kilo-1", "unselected"] {
        session.id = id.into();
        store.save_session(&session);
    }
    session.id = "parent".into();
    session.agents_panes = Some(vec![morpheus::types::AgentPaneRef::Bound {
        agent: "kilo".into(),
        session_id: "pane".into(),
        worktree: None,
    }]);
    store.save_session(&session);
    assert!(store.try_lock_session("busy"));

    let legacy = "previous session.é";
    fs::write(
        history_dir.join(format!("session-{legacy}.jsonl")),
        r#"{"title":"Legacy","title_generated":false,"created_at":0,"cwd":"."}"#,
    )
    .unwrap();
    let mut selection = vec!["pane".to_owned()];
    selection.extend((0..63).map(|i| format!("missing-{i}")));
    selection.extend(["parent", "busy", "native-kilo-1", legacy].map(str::to_owned));
    assert_eq!(
        client.delete_catalog_sessions(selection).await.unwrap(),
        DeleteSummary {
            kept: 1,
            indeterminate: 64,
        }
    );
    for id in ["pane", "parent", legacy] {
        assert!(!store.has_session(id));
        assert!(store.try_lock_session(id));
    }
    for id in ["busy", "native-kilo-1", "unselected"] {
        assert!(store.has_session(id));
    }

    store.release_session_lock("busy");
    assert_eq!(
        client
            .delete_catalog_sessions(vec!["busy".into()])
            .await
            .unwrap(),
        DeleteSummary {
            kept: 0,
            indeterminate: 0,
        }
    );
    assert!(!store.has_session("busy"));
    client.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_dedicated_editor_holds_the_claim_until_close_or_disconnect() {
    let sandbox = tempfile::tempdir().unwrap();
    let workspace = sandbox.path().join("workspace");
    let data = sandbox.path().join("data");
    fs::create_dir(&workspace).unwrap();
    let command = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_morpheus"));
        command
            .current_dir(&workspace)
            .env("MORPHEUS_CONFIG_DIR", sandbox.path().join("config"))
            .env("MORPHEUS_DATA_DIR", &data);
        command
    };
    let client = LocalClient::new(command());
    assert!(client.list_page(None).await.unwrap().rows.is_empty());
    let history_dir = only_child(&data.join("sessions"));
    let id = "legacy.é";
    fs::write(
        history_dir.join(format!("session-{id}.jsonl")),
        r#"{"title":"Before","title_generated":false,"created_at":0,"cwd":"."}"#,
    )
    .unwrap();

    let mut first = LocalEditor::connect(command()).await.unwrap();
    let mut second = LocalEditor::connect(command()).await.unwrap();
    first.open(id).await.unwrap();
    assert_rpc_error(second.open(id).await, -32010);
    assert_rpc_error(second.rename(id, "Other editor").await, -32011);
    assert_eq!(
        client
            .delete_catalog_sessions(vec![id.into()])
            .await
            .unwrap(),
        DeleteSummary {
            kept: 1,
            indeterminate: 0,
        }
    );
    assert!(first.read_page(id, None).await.unwrap().messages.is_empty());

    assert!(matches!(
        first.rename(id, &"x".repeat(64 * 1024)).await,
        Err(ClientError::RequestTooLarge)
    ));
    assert_rpc_error(second.open(id).await, -32010);
    first.rename(id, "After").await.unwrap();
    assert!(first.read_page(id, None).await.unwrap().messages.is_empty());
    assert_eq!(client.list_page(None).await.unwrap().rows[0].title, "After");
    first.close(id).await.unwrap();
    second.open(id).await.unwrap();
    assert_rpc_error(first.open(id).await, -32010);
    second.shutdown().await.unwrap();
    first.open(id).await.unwrap();
    first.shutdown().await.unwrap();
    client.shutdown().await.unwrap();
}

#[tokio::test]
async fn named_startup_refuses_missing_and_claimed_sessions_before_entering_the_tui() {
    let sandbox = tempfile::tempdir().unwrap();
    let workspace = sandbox.path().join("workspace");
    let data = sandbox.path().join("data");
    let config = sandbox.path().join("config");
    fs::create_dir(&workspace).unwrap();
    let command = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_morpheus"));
        command
            .current_dir(&workspace)
            .env("MORPHEUS_CONFIG_DIR", &config)
            .env("MORPHEUS_DATA_DIR", &data);
        command
    };
    let client = LocalClient::new(command());
    assert!(client.list_page(None).await.unwrap().rows.is_empty());
    let history_dir = only_child(&data.join("sessions"));
    let store = SessionStore::with_dir(history_dir, "app-server-test".into());
    let session: Session = serde_json::from_value(json!({
        "id": "busy", "title": "History", "messages": [], "created_at": 0, "title_generated": false
    }))
    .unwrap();
    store.save_session(&session);
    assert!(store.try_lock_session("busy"));

    for (id, message) in [("busy", "already open"), ("missing", "no longer available")] {
        let output = command().args(["-s", id]).output().await.unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(message), "{stderr}");
    }
    assert_eq!(store.list_sessions().len(), 1);
    client.shutdown().await.unwrap();
}

fn only_child(path: &Path) -> std::path::PathBuf {
    let mut children = fs::read_dir(path).unwrap();
    let child = children.next().unwrap().unwrap().path();
    assert!(children.next().is_none());
    child
}

fn assert_rpc_error<T: std::fmt::Debug>(result: Result<T, ClientError>, expected: i32) {
    assert!(
        matches!(&result, Err(ClientError::Rpc { code, .. }) if *code == expected),
        "expected RPC error {expected}, got {result:?}",
    );
}

#[cfg(unix)]
#[tokio::test]
async fn disconnected_child_is_discarded_before_the_next_request() {
    let mut command = Command::new("sh");
    command.args([
        "-c",
        r#"
            IFS= read -r initialize || exit 1
            printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocol_version":1}}'
            IFS= read -r request
        "#,
    ]);
    let client = LocalClient::new(command);
    for _ in 0..2 {
        // The child exits after reading the catalog request. Every call has
        // to launch and initialize a replacement to reach that point again.
        assert!(matches!(
            client.list_page(None).await,
            Err(ClientError::Disconnected)
        ));
    }
}

#[cfg(feature = "gui")]
#[tokio::test]
async fn gui_executable_serves_its_catalog_without_a_display() {
    let sandbox = tempfile::tempdir().unwrap();
    let data = sandbox.path().join("data");
    let mut command = Command::new(env!("CARGO_BIN_EXE_morpheus-gui"));
    command
        .current_dir(sandbox.path())
        .env("MORPHEUS_CONFIG_DIR", sandbox.path().join("config"))
        .env("MORPHEUS_DATA_DIR", &data)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY");
    let client = LocalClient::new(command);
    let initial = client.poll_catalog(None).await.unwrap().unwrap();
    assert!(initial.rows.is_empty());

    let history = only_child(&data.join("sessions")).join("session-desktop.jsonl");
    let contents = r#"{"title":"Desktop session","title_generated":true,"created_at":1,"cwd":"."}"#;
    fs::write(&history, contents).unwrap();
    let changed = client
        .poll_catalog(Some(initial.revision))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(changed.rows[0].title, "Desktop session");
    assert!(
        client
            .poll_catalog(Some(changed.revision))
            .await
            .unwrap()
            .is_none()
    );
    client.shutdown().await.unwrap();
}
