use serde_json::{Value, json};

use super::*;

#[test]
fn stdio_lists_and_recovers_a_persisted_session() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(dir.path().to_owned(), "test-workspace".into());
    let session: crate::types::Session = serde_json::from_value(json!({
        "id": "12345",
        "title": "Persisted title",
        "created_at": 12345,
        "title_generated": true,
        "execution": { "issue_origin": true },
        "messages": [
            {"id": "u", "role": "User", "parts": [], "created_at": 12345},
            {"id": "a", "role": "Assistant", "parts": [], "created_at": 12346}
        ]
    }))
    .unwrap();
    store.save_session(&session);
    let mut native_projection = session;
    native_projection.id = "native-kilo-12345".into();
    store.save_session(&native_projection);
    assert!(store.load_session(&native_projection.id).is_some());

    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"method\":\"initialize\",\"params\":{\"protocol_version\":1}}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"session/list\",\"id\":0}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"initialize\",\"params\":{\"protocol_version\":1},\"id\":\"init\"}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"session/list\",\"id\":1}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"session/get\",\"params\":{\"session_id\":\"12345\"},\"id\":2}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"session/get\",\"params\":{\"session_id\":\"12346\"},\"id\":3}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"session/get\",\"params\":{\"session_id\":\"../12345\"},\"id\":4}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"session/get\",\"params\":{\"session_id\":\"native-kilo-12345\"},\"id\":5}\n",
    );
    let mut output = Vec::new();
    serve(input.as_bytes(), &mut output, &store).unwrap();
    let output = String::from_utf8(output).unwrap();
    let replies: Vec<Value> = output
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();

    assert_eq!(replies.len(), 7);
    assert_eq!(replies[0]["error"]["code"], -32001);
    assert_eq!(replies[1]["id"], "init");
    assert_eq!(replies[1]["result"]["protocol_version"], 1);
    assert_eq!(replies[2]["result"].as_array().unwrap().len(), 1);
    assert_eq!(replies[2]["result"][0]["session_id"], "12345");
    assert_eq!(replies[3]["result"]["title"], "Persisted title");
    assert_eq!(replies[4]["error"]["code"], -32004);
    assert_eq!(replies[5]["error"]["code"], -32602);
    assert_eq!(replies[6]["error"]["code"], -32004);
}

#[test]
fn legacy_safe_session_ids_share_one_validator() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(dir.path().to_owned(), "test-workspace".into());
    let session: crate::types::Session = serde_json::from_value(json!({
        "id": "legacy.é",
        "title": "Legacy identifier",
        "created_at": 1,
        "title_generated": true,
        "execution": { "issue_origin": true },
        "messages": [
            {"id": "u", "role": "User", "parts": [], "created_at": 1},
            {"id": "a", "role": "Assistant", "parts": [], "created_at": 2}
        ]
    }))
    .unwrap();
    store.save_session(&session);
    let mut connection = protocol::Connection::new(&store);
    let mut request = |method: &str, params: Value| {
        let frame = serde_json::to_vec(&json!({
            "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
        }))
        .unwrap();
        connection.receive(&frame).unwrap()
    };
    request("initialize", json!({"protocol_version": 1}));
    let id = json!({"session_id": "legacy.é"});
    assert_eq!(
        request("session/get", id.clone())["result"]["title"],
        "Legacy identifier"
    );
    assert!(request("session/read_page", id.clone())["result"]["messages"].is_array());
    assert_eq!(request("session/edit_open", id.clone())["result"], Value::Null);
    assert_eq!(request("session/edit_close", id)["result"], Value::Null);

    let over_limit = "a".repeat(super::edit::MAX_SESSION_ID_BYTES + 1);
    assert_eq!(
        request("session/get", json!({"session_id": over_limit}))["error"]["code"],
        -32602
    );
    assert_eq!(
        request("session/read_page", json!({"session_id": over_limit}))["error"]["code"],
        -32602
    );
    assert_eq!(
        request("session/edit_open", json!({"session_id": over_limit}))["error"]["code"],
        -32602
    );
    assert_eq!(
        request(
            "session/delete_catalog",
            json!({"session_ids": [over_limit]})
        )["error"]["code"],
        -32602
    );

    let at_limit = "a".repeat(super::edit::MAX_SESSION_ID_BYTES);
    assert_eq!(
        request("session/get", json!({"session_id": at_limit}))["error"]["code"],
        -32004
    );
    assert_eq!(
        request("session/edit_open", json!({"session_id": at_limit}))["error"]["code"],
        -32004
    );
}

#[test]
fn transcript_reads_verify_the_catalog_before_resolving() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(dir.path().to_owned(), "test-workspace".into());
    let session: crate::types::Session = serde_json::from_value(json!({
        "id": "one",
        "title": "Readable",
        "created_at": 1,
        "title_generated": true,
        "execution": { "issue_origin": true },
        "messages": [
            {"id": "u", "role": "User", "parts": [], "created_at": 1},
            {"id": "a", "role": "Assistant", "parts": [], "created_at": 2}
        ]
    }))
    .unwrap();
    store.save_session(&session);
    let mut connection = protocol::Connection::new(&store);
    let mut request = |method: &str, params: Value| {
        let frame = serde_json::to_vec(&json!({
            "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
        }))
        .unwrap();
        connection.receive(&frame).unwrap()
    };
    request("initialize", json!({"protocol_version": 1}));
    assert_eq!(
        request("session/read_page", json!({"session_id": "one"}))["result"]["messages"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        request("session/read_page", json!({"session_id": "missing"}))["error"]["code"],
        -32004
    );
    let damaged = dir.path().join("session-damaged.jsonl");
    std::fs::write(&damaged, "{broken json}\n").unwrap();
    assert_eq!(
        request("session/read_page", json!({"session_id": "one"}))["result"]["messages"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        request("session/read_page", json!({"session_id": "missing"}))["error"]["code"],
        -32005
    );
    assert_eq!(
        request("session/read_page", json!({"session_id": "damaged"}))["error"]["code"],
        -32005
    );
    std::fs::remove_file(damaged).unwrap();
    assert_eq!(
        request("session/read_page", json!({"session_id": "missing"}))["error"]["code"],
        -32004
    );
}

#[test]
fn latest_summary_is_bounded_by_the_page_budget() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(dir.path().to_owned(), "test-workspace".into());
    let session: crate::types::Session = serde_json::from_value(json!({
        "id": "oversized",
        "title": "Large metadata",
        "provider": "test-provider",
        "model": "x".repeat(history::PAGE_BYTES),
        "created_at": 1,
        "title_generated": true,
        "execution": { "issue_origin": true },
        "messages": [
            {"id": "u", "role": "User", "parts": [], "created_at": 1},
            {"id": "a", "role": "Assistant", "parts": [], "created_at": 2}
        ]
    }))
    .unwrap();
    store.save_session(&session);
    let mut connection = protocol::Connection::new(&store);
    let mut request = |method: &str, params: Value| {
        let frame = serde_json::to_vec(&json!({
            "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
        }))
        .unwrap();
        connection.receive(&frame).unwrap()
    };
    request("initialize", json!({"protocol_version": 1}));
    assert_eq!(
        request("session/latest", json!({}))["error"]["code"],
        -32008
    );
    assert_eq!(
        request("session/latest_id", json!({}))["result"],
        "oversized"
    );
}

#[test]
fn stdio_rejects_an_oversized_request() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(dir.path().to_owned(), "test-workspace".into());
    let input = vec![b' '; MAX_REQUEST_BYTES as usize + 1];
    let mut output = Vec::new();

    let error = serve(input.as_slice(), &mut output, &store).unwrap_err();

    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(output.is_empty());
}

#[test]
fn editor_claims_are_independent_even_with_a_shared_workspace_store() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(dir.path().to_owned(), "test-workspace".into());
    std::fs::write(
        dir.path().join("session-one.jsonl"),
        r#"{"title":"Before","title_generated":false,"created_at":0,"cwd":"."}"#,
    )
    .unwrap();
    let mut first = protocol::Connection::new(&store);
    let mut second = protocol::Connection::new(&store);
    let request = |connection: &mut protocol::Connection, method: &str, params: Value| {
        let frame = serde_json::to_vec(&json!({
            "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
        }))
        .unwrap();
        connection.receive(&frame).unwrap()
    };
    for editor in [&mut first, &mut second] {
        request(editor, "initialize", json!({"protocol_version":1}));
    }
    let id = json!({"session_id":"one"});
    assert_eq!(
        request(&mut first, "session/edit_open", id.clone())["result"],
        Value::Null
    );
    assert_eq!(
        request(&mut second, "session/edit_open", id.clone())["error"]["code"],
        -32010
    );
    let delete = request(
        &mut second,
        "session/delete_catalog",
        json!({"session_ids":["one"]}),
    );
    assert_eq!(delete["result"]["kept"], 1);
    let rename = json!({"session_id":"one", "title":"After"});
    assert_eq!(
        request(&mut second, "session/edit_rename", rename.clone())["error"]["code"],
        -32011
    );
    assert_eq!(
        request(&mut first, "session/edit_rename", rename)["result"],
        Value::Null
    );
    assert_eq!(store.load_session("one").unwrap().title, "After");
    drop(first);
    assert_eq!(
        request(&mut second, "session/edit_open", id)["result"],
        Value::Null
    );
}

#[test]
fn server_draft_is_claimed_without_creating_a_history_file() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(dir.path().to_owned(), "test-workspace".into());
    let mut connection = protocol::Connection::new(&store);
    let mut request = |method: &str, params: Value| {
        let frame = serde_json::to_vec(&json!({
            "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
        }))
        .unwrap();
        connection.receive(&frame).unwrap()
    };
    request("initialize", json!({"protocol_version": 1}));
    let first = request("session/edit_create", json!({}));
    let first = first["result"]["session_id"].as_str().unwrap();
    let second = request("session/edit_create", json!({}));
    assert_ne!(second["result"]["session_id"], first);
    assert!(!store.try_lock_session(first));
    assert!(!store.has_session(first));
    let page = request("session/edit_read_page", json!({"session_id": first}));
    assert_eq!(page["result"]["messages"], json!([]));
    request("session/edit_close", json!({"session_id": first}));
    assert!(store.try_lock_session(first));
    assert!(!store.has_session(first));
}

#[test]
fn editor_reads_and_writes_do_not_follow_replaced_files() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(dir.path().to_owned(), "test-workspace".into());
    let history = dir.path().join("session-one.jsonl");
    std::fs::write(
        &history,
        r#"{"title":"Original","title_generated":false,"created_at":0,"cwd":"."}"#,
    )
    .unwrap();
    let mut connection = protocol::Connection::new(&store);
    let mut request = |method: &str, params: Value| {
        let frame = serde_json::to_vec(&json!({
            "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
        }))
        .unwrap();
        connection.receive(&frame).unwrap()
    };
    request("initialize", json!({"protocol_version":1}));
    let id = json!({"session_id":"one"});
    assert_eq!(
        request("session/edit_open", id.clone())["result"],
        Value::Null
    );
    std::fs::remove_file(&history).unwrap();
    std::fs::write(
        &history,
        r#"{"title":"Restored replacement","title_generated":false,"created_at":1,"cwd":"."}"#,
    )
    .unwrap();
    assert_eq!(
        request("session/edit_read_page", id.clone())["error"]["code"],
        -32007
    );
    let rename = json!({"session_id":"one", "title":"Rename"});
    assert_eq!(
        request("session/edit_rename", rename.clone())["error"]["code"],
        -32012
    );
    assert_eq!(
        store.load_session("one").unwrap().title,
        "Restored replacement"
    );
    assert_eq!(
        request("session/edit_close", id.clone())["result"],
        Value::Null
    );
    assert_eq!(request("session/edit_open", id)["result"], Value::Null);
    assert_eq!(
        request("session/edit_rename", rename)["result"],
        Value::Null
    );
}

#[test]
fn editor_errors_distinguish_unreadable_history_from_missing_and_changed() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(dir.path().to_owned(), "test-workspace".into());
    let history = dir.path().join("session-one.jsonl");
    std::fs::write(
        &history,
        r#"{"title":"Before","title_generated":false,"created_at":0,"cwd":"."}"#,
    )
    .unwrap();
    let mut connection = protocol::Connection::new(&store);
    let mut request = |method: &str, params: Value| {
        let frame = serde_json::to_vec(&json!({
            "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
        }))
        .unwrap();
        connection.receive(&frame).unwrap()
    };
    request("initialize", json!({"protocol_version": 1}));
    assert_eq!(
        request("session/edit_open", json!({"session_id": "missing"}))["error"]["code"],
        -32004
    );
    assert_eq!(
        request("session/edit_open", json!({"session_id": "one"}))["result"],
        Value::Null
    );
    std::fs::write(&history, "{broken json}\n").unwrap();
    assert_eq!(
        request(
            "session/edit_rename",
            json!({"session_id": "one", "title": "After"})
        )["error"]["code"],
        -32005
    );
    assert_eq!(
        request("session/edit_close", json!({"session_id": "one"}))["result"],
        Value::Null
    );
    assert_eq!(
        request("session/edit_open", json!({"session_id": "missing"}))["error"]["code"],
        -32005
    );
    assert_eq!(
        request("session/edit_open", json!({"session_id": "one"}))["error"]["code"],
        -32005
    );
    std::fs::remove_file(&history).unwrap();
    assert_eq!(
        request("session/edit_open", json!({"session_id": "missing"}))["error"]["code"],
        -32004
    );
}

#[test]
fn catalog_deletion_validates_the_entire_batch_before_mutating() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(dir.path().to_owned(), "test-workspace".into());
    std::fs::write(
        dir.path().join("session-valid.jsonl"),
        r#"{"title":"Kept","title_generated":false,"created_at":0,"cwd":"."}"#,
    )
    .unwrap();
    let mut connection = protocol::Connection::new(&store);
    let mut request = |method, params| {
        let frame = serde_json::to_vec(&json!({
            "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
        }))
        .unwrap();
        connection.receive(&frame).unwrap()
    };
    request("initialize", json!({"protocol_version": 1}));
    for invalid in ["../foreign", "valid"] {
        let result = request(
            "session/delete_catalog",
            json!({"session_ids": ["valid", invalid]}),
        );
        assert_eq!(result["error"]["code"], -32602);
        assert!(store.has_session("valid"));
    }
}

#[test]
fn catalog_pagination_omits_conflicting_ids_and_keeps_other_rows() {
    let directory = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(directory.path().to_owned(), "test-workspace".into());
    let legacy = r#"{"title":"Session","title_generated":false,"created_at":0,"cwd":"."}"#;
    for id in (1000..1066).filter(|id| *id != 1003) {
        std::fs::write(directory.path().join(format!("session-{id}.jsonl")), legacy).unwrap();
    }
    let session = serde_json::from_value(json!({
        "id": "1003",
        "title": "Modern history",
        "title_generated": false,
        "created_at": 0,
        "messages": [
            {"id": "u", "role": "User", "parts": [], "created_at": 1},
            {"id": "a", "role": "Assistant", "parts": [], "created_at": 2}
        ],
    }))
    .unwrap();
    store.save_session(&session);
    let original = directory.path().join("session-1003.jsonl");
    let copy = directory.path().join("session-copy.jsonl");
    std::fs::copy(&original, &copy).unwrap();

    let mut index = history::CatalogIndex::default();
    let catalog = index.refresh(&store).unwrap();
    let first = catalog.page(None).unwrap();
    assert_eq!(first.unreadable_files, 2);
    assert_eq!(first.rows.len(), 64);
    assert_eq!(first.next.as_deref(), Some("1001"));
    assert!(first.rows.iter().all(|row| row.session_id != "1003"));
    let last = catalog.page(first.next.as_deref()).unwrap();
    assert_eq!(last.unreadable_files, 2);
    assert_eq!(last.rows.len(), 1);
    assert_eq!(last.rows[0].session_id, "1000");
    assert!(last.next.is_none());

    let mut fork = session;
    fork.id = "1003-fork".into();
    assert!(store.fork_session("1003", "a", &fork));
    assert!(store.delete_session("1003"));
    assert!(
        original.is_file(),
        "the live fork keeps the tombstone on disk"
    );
    let with_tombstone = index.refresh(&store).unwrap();
    let first = with_tombstone.page(None).unwrap();
    assert_eq!(first.unreadable_files, 2);
    assert!(first.rows.iter().all(|row| row.session_id != "1003"));
    assert!(first.rows.iter().any(|row| row.session_id == "1003-fork"));

    std::fs::remove_file(copy).unwrap();
    let recovered = index.refresh(&store).unwrap();
    assert_ne!(recovered.revision, catalog.revision);
    assert_eq!(recovered.page(None).unwrap().unreadable_files, 0);
}

#[test]
fn salvaged_history_marks_the_catalog_incomplete_and_reports_indeterminate_deletion() {
    let directory = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(directory.path().to_owned(), "test-workspace".into());
    let legacy = r#"{"title":"Session","title_generated":false,"created_at":0,"cwd":"."}"#;
    std::fs::write(
        directory.path().join("session-1500.jsonl"),
        format!("{legacy}\n{{\"broken\":\n"),
    )
    .unwrap();
    std::fs::write(directory.path().join("session-1501.jsonl"), legacy).unwrap();

    let mut index = history::CatalogIndex::default();
    let catalog = index.refresh(&store).unwrap();
    let page = catalog.page(None).unwrap();
    assert_eq!(page.rows.len(), 2);
    assert_eq!(page.unreadable_files, 1);

    let mut connection = protocol::Connection::new(&store);
    let mut request = |method: &str, params: Value| {
        let frame = serde_json::to_vec(&json!({
            "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
        }))
        .unwrap();
        connection.receive(&frame).unwrap()
    };
    request("initialize", json!({"protocol_version": 1}));
    let delete = request(
        "session/delete_catalog",
        json!({"session_ids": ["1501", "missing"]}),
    );
    assert_eq!(delete["result"]["deleted"], 0);
    assert_eq!(delete["result"]["kept"], 1);
    assert_eq!(delete["result"]["indeterminate"], 1);
}

#[test]
fn a_superseded_catalog_revision_cannot_continue_at_the_same_boundary() {
    let directory = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(directory.path().to_owned(), "test-workspace".into());
    let legacy = r#"{"title":"Session","title_generated":false,"created_at":0,"cwd":"."}"#;
    for id in 1000..1066 {
        std::fs::write(directory.path().join(format!("session-{id}.jsonl")), legacy).unwrap();
    }
    let mut connection = protocol::Connection::new(&store);
    let mut request = |method: &str, params: Value| {
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        connection
            .receive(&serde_json::to_vec(&request).unwrap())
            .unwrap()
    };

    request("initialize", json!({ "protocol_version": 1 }));
    let first = request("session/poll_catalog", json!({}));
    let old = &first["result"];
    std::fs::remove_file(directory.path().join("session-1001.jsonl")).unwrap();
    let second = request(
        "session/poll_catalog",
        json!({ "known_revision": old["revision"] }),
    );
    let new = &second["result"];
    assert_eq!(old["first"]["next"], new["first"]["next"]);
    assert_ne!(old["revision"], new["revision"]);

    let rejected = request(
        "session/list_page",
        json!({
            "before": old["first"]["next"],
            "revision": old["revision"]
        }),
    );
    assert_eq!(rejected["error"]["code"], -32009);

    let next = request(
        "session/list_page",
        json!({
            "before": new["first"]["next"],
            "revision": new["revision"]
        }),
    );
    assert_eq!(next["result"]["rows"][0]["session_id"], "1000");
    assert!(next["result"]["next"].is_null());
}

#[test]
fn a_repeated_operation_id_returns_the_first_result_without_a_second_effect() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(dir.path().to_owned(), "test-workspace".into());
    for id in ["one", "two"] {
        std::fs::write(
            dir.path().join(format!("session-{id}.jsonl")),
            r#"{"title":"Session","title_generated":false,"created_at":0,"cwd":"."}"#,
        )
        .unwrap();
    }
    let mut connection = protocol::Connection::new(&store);
    let request = |connection: &mut protocol::Connection, method: &str, params: Value| {
        let frame = serde_json::to_vec(&json!({
            "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
        }))
        .unwrap();
        connection.receive(&frame).unwrap()
    };
    request(&mut connection, "initialize", json!({"protocol_version": 1}));

    let delete = json!({"session_ids": ["one"], "operation_id": "delete-1"});
    let first = request(&mut connection, "session/delete_catalog", delete.clone());
    assert_eq!(first["result"]["deleted"], 1);
    assert_eq!(first["result"]["kept"], 0);
    let retry = request(&mut connection, "session/delete_catalog", delete);
    assert_eq!(first["result"], retry["result"]);
    assert!(store.has_session("two"));

    let other = request(
        &mut connection,
        "session/delete_catalog",
        json!({"session_ids": ["two"], "operation_id": "delete-1"}),
    );
    assert_eq!(other["error"]["code"], -32602);
    assert!(store.has_session("two"));

    let open = request(
        &mut connection,
        "session/edit_open",
        json!({"session_id": "two"}),
    );
    assert_eq!(open["result"], Value::Null);
    let cross_method = request(
        &mut connection,
        "session/edit_rename",
        json!({"session_id": "two", "title": "Other", "operation_id": "delete-1"}),
    );
    assert_eq!(cross_method["error"]["code"], -32602);
    let rename = json!({"session_id": "two", "title": "After", "operation_id": "rename-1"});
    assert_eq!(
        request(&mut connection, "session/edit_rename", rename.clone())["result"],
        Value::Null
    );
    assert_eq!(
        request(&mut connection, "session/edit_rename", rename)["result"],
        Value::Null
    );
    assert_eq!(store.load_session("two").unwrap().title, "After");

    let stateful = request(
        &mut connection,
        "session/edit_create",
        json!({"operation_id": "draft-1"}),
    );
    assert_eq!(stateful["error"]["code"], -32602);
    assert!(
        request(
            &mut connection,
            "session/edit_create",
            json!({"operation_id": null})
        )["result"]["session_id"]
            .is_string()
    );
    assert!(
        request(
            &mut connection,
            "session/list",
            json!({"operation_id": null})
        )["result"]
            .is_array()
    );
    for (method, params) in [
        ("session/edit_open", json!({"session_id": "two", "operation_id": "open-1"})),
        ("session/edit_close", json!({"session_id": "two", "operation_id": "close-1"})),
        ("session/list", json!({"operation_id": "read"})),
    ] {
        assert_eq!(
            request(&mut connection, method, params)["error"]["code"],
            -32602
        );
    }
    let invalid = request(
        &mut connection,
        "session/delete_catalog",
        json!({"session_ids": ["two"], "operation_id": "two words"}),
    );
    assert_eq!(invalid["error"]["code"], -32602);
    let unknown = request(
        &mut connection,
        "session/unknown",
        json!({"operation_id": "unknown-1"}),
    );
    assert_eq!(unknown["error"]["code"], -32601);
}

#[test]
fn an_unkeyed_mutation_runs_each_time() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(dir.path().to_owned(), "test-workspace".into());
    let mut connection = protocol::Connection::new(&store);
    let request = |connection: &mut protocol::Connection, method: &str, params: Value| {
        let frame = serde_json::to_vec(&json!({
            "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
        }))
        .unwrap();
        connection.receive(&frame).unwrap()
    };
    request(&mut connection, "initialize", json!({"protocol_version":1}));
    let first = request(&mut connection, "session/edit_create", json!({}));
    let second = request(&mut connection, "session/edit_create", json!({}));
    assert_ne!(first["result"]["session_id"], second["result"]["session_id"]);
}

fn protocol_connection(store: &SessionStore, workspace: std::path::PathBuf) -> protocol::Connection {
    protocol::Connection::with_workspace(store, workspace)
}

fn rpc(connection: &mut protocol::Connection, method: &str, params: Value) -> Value {
    let frame = serde_json::to_vec(&json!({
        "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
    }))
    .unwrap();
    connection.receive(&frame).unwrap()
}

fn collect_turn_events(
    connection: &mut protocol::Connection,
    turn_id: &str,
    deadline: std::time::Duration,
) -> Vec<Value> {
    let mut events = Vec::new();
    let mut after = None;
    let start = std::time::Instant::now();
    loop {
        let reply = rpc(
            connection,
            "session/turn_events",
            json!({"turn_id": turn_id, "after": after}),
        );
        let result = &reply["result"];
        for event in result["events"].as_array().unwrap() {
            events.push(event["event"].clone());
        }
        after = result["next"].as_u64();
        if result["done"].as_bool() == Some(true) {
            return events;
        }
        assert!(start.elapsed() < deadline, "turn did not finish; events: {events:?}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn command_turn_runs_and_persists_a_claimed_session() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(dir.path().to_owned(), "test-workspace".into());
    let mut connection = protocol_connection(&store, dir.path().to_path_buf());
    let initialized = rpc(&mut connection, "initialize", json!({"protocol_version": 1}));
    assert_eq!(initialized["result"]["protocol_version"], 1);

    let draft = rpc(&mut connection, "session/edit_create", json!({}));
    let session_id = draft["result"]["session_id"].as_str().unwrap().to_owned();
    let started = rpc(
        &mut connection,
        "session/turn_start",
        json!({"session_id": session_id, "prompt": "printf hello", "mode": "command"}),
    );
    let turn_id = started["result"]["turn_id"].as_str().unwrap().to_owned();

    // A second turn on the same session is refused while the first is active.
    let busy = rpc(
        &mut connection,
        "session/turn_start",
        json!({"session_id": session_id, "prompt": "printf again", "mode": "command"}),
    );
    assert_eq!(busy["error"]["code"], -32020);

    let events = collect_turn_events(
        &mut connection,
        &turn_id,
        std::time::Duration::from_secs(15),
    );
    assert!(
        events.iter().any(|event| event["type"] == "tool_call"
            && event["tool"] == "bash_run"),
        "{events:?}"
    );
    assert!(
        events.iter().any(|event| event["type"] == "tool_result"
            && event["output"] == "hello"),
        "{events:?}"
    );
    assert!(events.iter().any(|event| event["type"] == "done"));

    // The saved session is visible in history and still editable after the turn.
    let loaded = rpc(
        &mut connection,
        "session/get",
        json!({"session_id": session_id}),
    );
    let messages = loaded["result"]["messages"].as_array().unwrap();
    assert!(messages.iter().any(|message| message["role"] == "User"));
    assert!(messages.iter().any(|message| message["role"] == "Assistant"));
    let renamed = rpc(
        &mut connection,
        "session/edit_rename",
        json!({"session_id": session_id, "title": "After turn"}),
    );
    assert_eq!(renamed["result"], Value::Null);
    let closed = rpc(
        &mut connection,
        "session/edit_close",
        json!({"session_id": session_id}),
    );
    assert_eq!(closed["result"], Value::Null);
}

#[test]
fn turn_requires_an_open_session_and_can_be_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(dir.path().to_owned(), "test-workspace".into());
    let mut connection = protocol_connection(&store, dir.path().to_path_buf());
    rpc(&mut connection, "initialize", json!({"protocol_version": 1}));

    let unopened = rpc(
        &mut connection,
        "session/turn_start",
        json!({"session_id": "missing", "prompt": "x", "mode": "command"}),
    );
    assert_eq!(unopened["error"]["code"], -32011);

    let draft = rpc(&mut connection, "session/edit_create", json!({}));
    let session_id = draft["result"]["session_id"].as_str().unwrap().to_owned();
    let started = rpc(
        &mut connection,
        "session/turn_start",
        json!({"session_id": session_id, "prompt": "sleep 5", "mode": "command"}),
    );
    let turn_id = started["result"]["turn_id"].as_str().unwrap().to_owned();
    // Closing or renaming during an active turn is refused so the turn keeps ownership.
    let close = rpc(
        &mut connection,
        "session/edit_close",
        json!({"session_id": session_id}),
    );
    assert_eq!(close["error"]["code"], -32020);
    let cancel = rpc(
        &mut connection,
        "session/turn_cancel",
        json!({"turn_id": turn_id}),
    );
    assert_eq!(cancel["result"], Value::Null);
    let events = collect_turn_events(
        &mut connection,
        &turn_id,
        std::time::Duration::from_secs(10),
    );
    assert!(
        events.iter().any(|event| event["type"] == "tool_error"),
        "{events:?}"
    );
    assert!(events.iter().any(|event| event["type"] == "done"));
}

#[tokio::test]
async fn shutdown_waits_for_in_flight_dispatch_and_active_turn_persistence() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(dir.path().to_owned(), "test-workspace".into());
    let verify_store = store.clone();
    let mut connection = protocol_connection(&store, dir.path().to_path_buf());
    rpc(&mut connection, "initialize", json!({"protocol_version": 1}));
    let draft = rpc(&mut connection, "session/edit_create", json!({}));
    let session_id = draft["result"]["session_id"].as_str().unwrap().to_owned();
    let started = rpc(
        &mut connection,
        "session/turn_start",
        json!({"session_id": session_id, "prompt": "sleep 10", "mode": "command"}),
    );
    assert!(started["result"]["turn_id"].is_string());

    let lifecycle = connection.lifecycle();
    let dispatch = lifecycle
        .begin_dispatch()
        .expect("dispatch before shutdown is admitted");
    let (release, released) = tokio::sync::oneshot::channel();
    let dispatch_task = tokio::task::spawn_blocking(move || {
        let _dispatch = dispatch;
        released.blocking_recv().unwrap();
    });
    let shutdown = tokio::spawn({
        let lifecycle = std::sync::Arc::clone(&lifecycle);
        async move {
            lifecycle
                .shutdown_until(tokio::time::Instant::now() + std::time::Duration::from_secs(5))
                .await
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(!shutdown.is_finished());
    release.send(()).unwrap();
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            dispatch_task.await.unwrap();
            shutdown.await.unwrap()
        })
        .await
        .expect("shutdown did not wait for dispatch and turn")
    );
    assert!(lifecycle.begin_dispatch().is_none());

    let saved = verify_store
        .load_session(&session_id)
        .expect("active turn was not persisted on shutdown");
    assert!(
        saved
            .messages
            .iter()
            .flat_map(|message| &message.parts)
            .any(|part| matches!(
                part,
                crate::types::Part::Tool(tool)
                    if matches!(tool.status, crate::types::ToolStatus::Failed(_))
            )),
        "shutdown returned before the active turn finished"
    );
}

#[test]
fn turn_target_holds_edit_claim_after_the_peer_drops() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(dir.path().to_owned(), "test-workspace".into());
    let mut editor = super::edit::Editor::new(&store);
    let draft = editor.create().unwrap();
    let target = editor.turn_target(&draft.session_id).unwrap();

    drop(editor);
    assert!(store.claim_session(&draft.session_id).is_err());
    drop(target);
    assert!(store.claim_session(&draft.session_id).is_ok());
}

#[tokio::test]
async fn shutdown_deadline_bounds_waits_for_blocked_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(dir.path().to_owned(), "test-workspace".into());
    let connection = protocol_connection(&store, dir.path().to_path_buf());
    let lifecycle = connection.lifecycle();
    let dispatch = lifecycle
        .begin_dispatch()
        .expect("dispatch before shutdown is admitted");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(100);
    let completed = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        lifecycle.shutdown_until(deadline),
    )
    .await
    .expect("shutdown did not enforce its deadline");
    assert!(
        !completed,
        "shutdown reported completion while a dispatch was still blocked"
    );
    assert!(lifecycle.begin_dispatch().is_none());

    drop(dispatch);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            lifecycle.shutdown_until(deadline),
        )
        .await
        .expect("shutdown did not finish after the dispatch was released")
    );
}

#[test]
fn native_history_rpc_keeps_provider_workspaces_inside_the_station() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let store = SessionStore::with_dir(dir.path().join("sessions"), "test-workspace".into());
    let mut connection = protocol_connection(&store, workspace.clone());
    rpc(&mut connection, "initialize", json!({"protocol_version": 1}));

    let invalid_source = rpc(
        &mut connection,
        "native/list",
        json!({"source": "unknown"}),
    );
    assert_eq!(invalid_source["error"]["code"], -32602);

    let outside = rpc(
        &mut connection,
        "native/list",
        json!({"source": "opencode", "directory": dir.path().to_string_lossy()}),
    );
    assert_eq!(outside["error"]["code"], -32602);

    let invalid_open = rpc(
        &mut connection,
        "native/open",
        json!({
            "source": "kilo",
            "entry": {
                "id": "bad/id",
                "title": "Bad",
                "workspace": workspace.to_string_lossy(),
                "created_at": 1,
                "updated_at": 2,
            }
        }),
    );
    assert_eq!(invalid_open["error"]["code"], -32030);
}

#[test]
fn remote_connections_only_reach_advertised_capabilities() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let store = SessionStore::with_dir(dir.path().join("sessions"), "test-workspace".into());
    let mut connection = protocol::Connection::remote_in(
        &store,
        StationIdentity {
            installation_id: "installation".into(),
            workspace_id: "workspace".into(),
        },
        workspace,
    );

    let initialized = rpc(&mut connection, "initialize", json!({"protocol_version": 1}));
    assert_eq!(
        initialized["result"]["capabilities"],
        json!(["history.read", "history.write", "session.execute"])
    );
    assert_eq!(
        rpc(&mut connection, "session/list", json!({}))["result"],
        json!([])
    );
    let draft = rpc(&mut connection, "session/edit_create", json!({}));
    assert!(draft["result"]["session_id"].is_string());

    for (method, params) in [
        ("native/list", json!({"source": "opencode"})),
        (
            "native/open",
            json!({
                "source": "kilo",
                "entry": {
                    "id": "provider-id",
                    "title": "Native",
                    "workspace": ".",
                    "created_at": 1,
                    "updated_at": 2,
                }
            }),
        ),
    ] {
        assert_eq!(
            rpc(&mut connection, method, params)["error"]["code"],
            -32014,
            "{method}"
        );
    }
    assert_eq!(
        rpc(&mut connection, "session/unknown", json!({}))["error"]["code"],
        -32601
    );
}
