use morpheus_agents::acp::{McpServer, McpServerStdio};
use rmcp::ServiceExt;
use rmcp::model::CallToolRequestParams;
use rmcp::service::{RoleClient, RunningService};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::runtime::Handle;
use tokio::time::timeout;

use super::*;
use crate::harness::agent_coworkers::{
    MAIN, pop_next_request, set_coworkers, take_ready_deliveries,
};

fn pane(id: u64, label: &str) -> crate::harness::agent_coworkers::AgentCoworkerDescriptor {
    crate::harness::agent_coworkers::AgentCoworkerDescriptor {
        id: label.into(),
        coworker_id: id,
        agent: "test-agent".into(),
        is_morpheus: false,
        bound: false,
        worktree: None,
        cwd: std::env::temp_dir(),
        model: None,
        profile: None,
    }
}

fn request(name: &'static str, arguments: Value) -> CallToolRequestParams {
    CallToolRequestParams::new(name).with_arguments(arguments.as_object().unwrap().clone())
}

fn registration(endpoint: &ManagerEndpoint) -> McpServerStdio {
    let McpServer::Stdio(config) = endpoint.registration().unwrap() else {
        panic!("Expected an ACP stdio registration");
    };
    config
}

async fn connect(config: &McpServerStdio) -> RunningService<RoleClient, ()> {
    let port = config.env[0].value.parse::<u16>().unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream
        .write_all(config.env[1].value.as_bytes())
        .await
        .unwrap();
    timeout(Duration::from_secs(5), ().serve(stream))
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn a_revoked_manager_grant_cannot_be_reopened() {
    let registry = CoworkerRegistry::default();
    registry.scope(|| set_coworkers(vec![pane(1, "manager"), pane(2, "worker")]));
    let endpoint = ManagerEndpoint::bind(&Handle::current(), registry, 1).unwrap();
    let client = connect(&registration(&endpoint)).await;
    assert!(endpoint.is_active());
    assert!(!endpoint.tools_discovered());
    client.list_tools(None).await.unwrap();
    assert!(endpoint.tools_discovered());

    endpoint.revoke();

    assert!(!endpoint.is_active());
    assert!(!endpoint.tools_discovered());
    assert!(endpoint.registration().is_err());
    let result = client.call_tool(request("agents_list", json!({}))).await;
    assert!(result.is_err() || result.unwrap().is_error == Some(true));
}

#[test]
fn prepared_delegation_is_invisible_and_rechecks_scope_before_publication() {
    use crate::harness::agent_coworkers::{
        CoordinationAccess, has_queued_request, set_coworkers_with_access,
    };
    use std::collections::{HashMap, HashSet};

    let registry = CoworkerRegistry::default();
    let set_scope = |workers| {
        registry.scope(|| {
            set_coworkers_with_access(
                vec![pane(1, "manager"), pane(2, "worker")],
                Some(CoordinationAccess {
                    panels: HashMap::from([(1, workers)]),
                    ..Default::default()
                }),
            )
        });
    };
    set_scope(HashSet::from([2]));
    let delegation = registry.prepare_external_delegation(1, 2, None).unwrap();
    assert!(!registry.scope(|| has_queued_request("worker")));

    set_scope(HashSet::new());
    assert!(
        registry
            .publish_external_delegation(delegation, "Read the guide", None)
            .is_err()
    );
    assert!(!registry.scope(|| has_queued_request("worker")));
}

#[test]
fn peer_follow_ups_require_workflow_membership_and_cannot_expand_it() {
    use crate::harness::agent_coworkers::{CoordinationAccess, set_coworkers_with_access};

    let registry = CoworkerRegistry::default();
    registry.scope(|| {
        set_coworkers_with_access(
            vec![
                pane(1, "manager-a"),
                pane(2, "manager-b"),
                pane(3, "manager-c"),
                pane(4, "manager-d"),
            ],
            Some(CoordinationAccess {
                panels: (1..=4).map(|id| (id, Default::default())).collect(),
                ..Default::default()
            }),
        )
    });
    let initial = registry
        .prepare_external_delegation(1, 2, Some(vec![3]))
        .unwrap();
    let _initial_receipt = registry
        .publish_external_delegation(initial, "Review the guide", None)
        .unwrap();
    let initial_task = registry.scope(|| pop_next_request("manager-b")).unwrap();
    assert_eq!(
        registry
            .manager_peers(2)
            .unwrap()
            .iter()
            .map(|(id, _)| *id)
            .collect::<Vec<_>>(),
        vec![1, 3]
    );
    assert!(
        registry
            .prepare_external_delegation(2, 4, Some(Vec::new()))
            .is_err()
    );
    assert!(
        registry
            .prepare_external_delegation(2, 3, Some(vec![4]))
            .is_err()
    );
    let follow_up = registry
        .prepare_external_delegation(2, 3, Some(Vec::new()))
        .unwrap();
    let _follow_up_receipt = registry
        .publish_external_delegation(follow_up, "Check terminology", None)
        .unwrap();
    let follow_up_task = registry.scope(|| pop_next_request("manager-c")).unwrap();
    assert!(
        follow_up_task
            .text
            .contains(&format!("Workflow: {}", initial_task.id))
    );
    assert!(
        registry
            .prepare_external_delegation(3, 1, Some(Vec::new()))
            .is_err()
    );
}

#[tokio::test]
async fn manager_peer_tasks_preserve_worker_scopes_and_reject_a_cycle() {
    use crate::harness::agent_coworkers::{
        CoordinationAccess, PRIMARY_MANAGER_QUEUE, set_coworkers_with_access,
    };
    use std::collections::{HashMap, HashSet};

    let registry = CoworkerRegistry::default();
    registry.scope(|| {
        set_coworkers_with_access(
            vec![pane(1, "manager"), pane(2, "worker")],
            Some(CoordinationAccess {
                primary_enabled: true,
                primary: HashSet::new(),
                panels: HashMap::from([(1, HashSet::from([2]))]),
            }),
        )
    });
    let root = ManagerEndpoint::bind(&Handle::current(), registry.clone(), 0).unwrap();
    let manager = ManagerEndpoint::bind(&Handle::current(), registry.clone(), 1).unwrap();
    let primary = connect(&registration(&root)).await;
    let panel = connect(&registration(&manager)).await;
    let direct = primary
        .call_tool(request(
            "agents_call",
            json!({ "pane_id": 2, "input": "Update the guide" }),
        ))
        .await
        .unwrap();
    assert_eq!(direct.is_error, Some(true));
    let result = primary
        .call_tool(request(
            "agents_request",
            json!({ "pane_id": 1, "input": "Review the guide" }),
        ))
        .await
        .unwrap();
    let receipt = result.structured_content.unwrap()["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let peer_work = registry.scope(|| pop_next_request("manager")).unwrap();
    assert!(peer_work.is_manager_request());
    assert!(peer_work.text.contains(&receipt));
    let note = request(
        "agents_peer_update",
        json!({
            "request_id": receipt,
            "update": { "kind": "clarification", "question": "Which guide should I review?" }
        }),
    );
    let posted = panel.call_tool(note).await.unwrap();
    assert_eq!(
        posted.structured_content.unwrap()["updates"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let updates = primary
        .call_tool(request(
            "agents_peer_update",
            json!({ "request_id": receipt }),
        ))
        .await
        .unwrap();
    assert_eq!(
        updates.structured_content.unwrap()["updates"][0]["content"]["kind"],
        "clarification"
    );
    let cycle = panel
        .call_tool(request(
            "agents_request",
            json!({ "pane_id": 0, "input": "Review the same task" }),
        ))
        .await
        .unwrap();
    assert_eq!(cycle.is_error, Some(true));
    assert!(
        registry
            .scope(|| pop_next_request(PRIMARY_MANAGER_QUEUE))
            .is_none()
    );
    registry.complete(
        1,
        AgentCoworkerReport::new(Ok("Guide reviewed.".into()), AgentCoworkerTurnEnd::EndTurn),
    );
    let report = primary
        .call_tool(request(
            "agents_status",
            json!({ "request_id": receipt, "wait": true }),
        ))
        .await
        .unwrap();
    let report = report.structured_content.unwrap();
    assert_eq!(report["output"], "Guide reviewed.");
    assert_eq!(
        report["updates"][0]["content"]["question"],
        "Which guide should I review?"
    );
}

#[tokio::test]
async fn a_morpheus_manager_persists_its_peer_task_updates_and_result() {
    use crate::harness::agent_coworkers::{
        CoordinationAccess, PeerUpdateContent, enqueue_manager_request, set_coworkers_with_access,
    };

    let directory = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(directory.path().to_owned(), "peer-test".into());
    let session: crate::types::Session = serde_json::from_value(json!({
        "id": "9002", "title": "Peer test", "messages": [], "created_at": 0, "title_generated": false,
    })).unwrap();
    store.save_session(&session);
    let registry = CoworkerRegistry::default();
    registry.set_coordination_history(Some((&store, &session.id)));
    registry.scope(|| {
        set_coworkers_with_access(
            vec![pane(1, "peer")],
            Some(CoordinationAccess {
                primary_enabled: true,
                panels: [(1, Default::default())].into_iter().collect(),
                ..Default::default()
            }),
        );
    });
    let request = registry
        .run(enqueue_manager_request(
            "peer",
            "Review the guide",
            MAIN,
            &[],
        ))
        .await
        .unwrap();
    let task = registry.scope(|| pop_next_request("peer")).unwrap();
    assert_eq!(task.id, request.request_id);
    assert!(task.text.contains(&request.request_id));

    exchange_peer_updates(
        &registry,
        1,
        PeerUpdateArgs {
            request_id: task.id.clone(),
            update: Some(PeerUpdateContent::Blocked {
                reason: "The guide is missing.".into(),
            }),
        },
    )
    .await
    .unwrap();
    let persisted = store.load_session(&session.id).unwrap();
    let receipt = &persisted.execution.receipts[&task.id];
    assert_eq!(receipt.owner, "primary");
    assert_eq!(receipt.updates.len(), 1);
    assert_eq!(receipt.workflow.as_ref().unwrap().id, task.id);

    registry.complete(
        1,
        AgentCoworkerReport::new(Ok("Guide reviewed.".into()), AgentCoworkerTurnEnd::EndTurn),
    );
    let deliveries = registry.scope(|| take_ready_deliveries(MAIN));
    assert_eq!(deliveries[0].request_id, task.id);
    timeout(Duration::from_secs(5), async {
        loop {
            let result = exchange_peer_updates(
                &registry,
                0,
                PeerUpdateArgs {
                    request_id: task.id.clone(),
                    update: None,
                },
            )
            .await
            .unwrap();
            if result["report"]["output"] == "Guide reviewed." {
                assert_eq!(result["updates"][0]["content"]["kind"], "blocked");
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_reopened_manager_can_read_its_durable_receipt() {
    let directory = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(directory.path().to_owned(), "manager-test".into());
    let session: crate::types::Session = serde_json::from_value(json!({
        "id": "9001", "title": "Manager test", "messages": [], "created_at": 0, "title_generated": false,
    })).unwrap();
    store.save_session(&session);
    let registry = CoworkerRegistry::default();
    registry.scope(|| set_coworkers(vec![pane(1, "manager"), pane(2, "worker")]));
    let history = ManagerHistory::new(store.clone(), session.id.clone(), "stable-manager".into());
    let endpoint =
        ManagerEndpoint::bind_for_session(&Handle::current(), registry.clone(), 1, history.clone())
            .unwrap();
    let client = connect(&registration(&endpoint)).await;
    let call = client
        .call_tool(request(
            "agents_call",
            json!({ "pane_id": 2, "input": "Review the guide", "retry_key": "review-guide" }),
        ))
        .await
        .unwrap();
    let receipt = call.structured_content.unwrap()["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let duplicate = client
        .call_tool(request(
            "agents_call",
            json!({ "pane_id": 2, "input": "Review the guide", "retry_key": "review-guide" }),
        ))
        .await
        .unwrap()
        .structured_content
        .unwrap();
    assert_eq!(duplicate["status"], "already_accepted");
    assert_eq!(duplicate["request_id"], receipt);
    assert!(registry.scope(|| pop_next_request("worker")).is_some());
    registry.complete(
        2,
        AgentCoworkerReport::new(Ok("Reviewed.".into()), AgentCoworkerTurnEnd::EndTurn),
    );
    let report = client
        .call_tool(request(
            "agents_status",
            json!({ "request_id": receipt, "wait": true }),
        ))
        .await
        .unwrap();
    assert_eq!(report.structured_content.unwrap()["output"], "Reviewed.");
    drop(endpoint);

    let reopened = CoworkerRegistry::default();
    reopened.scope(|| set_coworkers(vec![pane(11, "manager")]));
    let endpoint =
        ManagerEndpoint::bind_for_session(&Handle::current(), reopened.clone(), 11, history)
            .unwrap();
    let client = connect(&registration(&endpoint)).await;
    let report = client
        .call_tool(request("agents_status", json!({ "request_id": receipt })))
        .await
        .unwrap();
    assert_eq!(report.structured_content.unwrap()["output"], "Reviewed.");
    let other = ManagerHistory::new(store, session.id, "different-manager".into());
    let other = ManagerEndpoint::bind_for_session(&Handle::current(), reopened, 11, other).unwrap();
    let client = connect(&registration(&other)).await;
    let rejected = client
        .call_tool(request("agents_status", json!({ "request_id": receipt })))
        .await
        .unwrap();
    assert_eq!(rejected.is_error, Some(true));
}

#[tokio::test]
async fn manager_mcp_scopes_delegation_and_reports_to_its_workspace() {
    let registry = CoworkerRegistry::default();
    let other = CoworkerRegistry::default();
    registry.scope(|| set_coworkers(vec![pane(1, "manager"), pane(2, "worker")]));
    other.scope(|| {
        set_coworkers(vec![
            pane(1, "manager"),
            pane(2, "worker"),
            pane(3, "private"),
        ])
    });

    let endpoint = ManagerEndpoint::bind(&Handle::current(), registry.clone(), 1).unwrap();
    let config = registration(&endpoint);
    let port = config.env[0].value.parse::<u16>().unwrap();

    let mut wrong_client = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    wrong_client.write_all(&[b'0'; 64]).await.unwrap();
    let client = connect(&config).await;

    let names: Vec<_> = client
        .list_tools(None)
        .await
        .unwrap()
        .tools
        .into_iter()
        .map(|tool| tool.name.into_owned())
        .collect();
    assert_eq!(names, ["agents_list", "agents_call", "agents_status"]);
    assert_eq!(
        client.peer_info().unwrap().instructions.as_deref(),
        Some(INSTRUCTIONS)
    );

    let workers = client
        .call_tool(request("agents_list", json!({})))
        .await
        .unwrap()
        .structured_content
        .unwrap();
    assert_eq!(workers["workers"].as_array().unwrap().len(), 1);
    assert_eq!(workers["workers"][0]["pane_id"], 2);

    for pane_id in [1, 3] {
        let rejected = client
            .call_tool(request(
                "agents_call",
                json!({ "pane_id": pane_id, "input": "Read the test" }),
            ))
            .await
            .unwrap();
        assert_eq!(rejected.is_error, Some(true));
    }
    let delegate = || {
        request(
            "agents_call",
            json!({ "pane_id": 2, "input": "Read the test" }),
        )
    };
    let accepted = client
        .call_tool(delegate())
        .await
        .unwrap()
        .structured_content
        .unwrap();
    let id = accepted["request_id"].as_str().unwrap();
    let status = || request("agents_status", json!({ "request_id": id }));
    assert_eq!(
        client
            .call_tool(status())
            .await
            .unwrap()
            .structured_content
            .unwrap()["status"],
        "pending"
    );
    assert!(other.scope(|| pop_next_request("worker")).is_none());
    let work = registry.scope(|| pop_next_request("worker")).unwrap();
    assert_eq!(work.text, "Read the test");
    assert_eq!(work.id, id);
    let (waited, ()) = tokio::join!(
        client.call_tool(request(
            "agents_status",
            json!({ "request_id": id, "wait": true })
        )),
        async {
            tokio::task::yield_now().await;
            registry.complete(
                2,
                AgentCoworkerReport::new(Ok("Worker report".into()), AgentCoworkerTurnEnd::Partial),
            );
        },
    );
    assert_eq!(
        waited.unwrap().structured_content.unwrap()["status"],
        "partial"
    );

    for _ in 0..2 {
        let report = client
            .call_tool(status())
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(report["status"], "partial");
        assert_eq!(report["output"], "Worker report");
    }
    assert!(registry.scope(|| take_ready_deliveries(MAIN)).is_empty());

    assert_eq!(
        client
            .call_tool(delegate())
            .await
            .unwrap()
            .structured_content
            .unwrap()["status"],
        "accepted"
    );
    drop(endpoint);
    assert!(registry.scope(|| pop_next_request("worker")).is_none());
}

#[tokio::test]
async fn manager_mcp_reopening_revokes_the_old_connection_and_preserves_receipts() {
    let registry = CoworkerRegistry::default();
    registry.scope(|| set_coworkers(vec![pane(1, "manager"), pane(2, "worker")]));
    let endpoint = ManagerEndpoint::bind(&Handle::current(), registry.clone(), 1).unwrap();
    let first = registration(&endpoint);
    let old_client = connect(&first).await;
    let receipt = old_client
        .call_tool(request(
            "agents_call",
            json!({ "pane_id": 2, "input": "Read the test" }),
        ))
        .await
        .unwrap()
        .structured_content
        .unwrap();

    let second = registration(&endpoint);
    assert!(first.env[1].value != second.env[1].value);
    let port = first.env[0].value.parse::<u16>().unwrap();
    let mut stale = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stale
        .write_all(first.env[1].value.as_bytes())
        .await
        .unwrap();
    let mut byte = [0];
    assert_eq!(
        timeout(Duration::from_secs(5), stale.read(&mut byte))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    let new_client = connect(&second).await;
    let old_result = timeout(
        Duration::from_secs(1),
        old_client.call_tool(request("agents_list", json!({}))),
    )
    .await
    .unwrap();
    assert!(old_result.is_err());
    let work = registry.scope(|| pop_next_request("worker")).unwrap();
    assert_eq!(work.id, receipt["request_id"].as_str().unwrap());
    assert_eq!(
        new_client
            .call_tool(request("agents_status", json!({ "request_id": work.id })))
            .await
            .unwrap()
            .structured_content
            .unwrap()["status"],
        "pending"
    );
}

#[tokio::test]
async fn manager_mcp_evicts_completed_receipts_without_delaying_status_checks() {
    let registry = CoworkerRegistry::default();
    registry.scope(|| set_coworkers(vec![pane(1, "manager"), pane(2, "worker")]));
    let tools = ManagerTools::new(registry.clone(), 1, None);
    let delegate = || {
        request(
            "agents_call",
            json!({ "pane_id": 2, "input": "Read the test" }),
        )
    };
    for _ in 0..MAX_RECEIPTS {
        let result = tools.call(delegate()).await.unwrap();
        assert_eq!(result.structured_content.unwrap()["status"], "accepted");
    }
    assert_eq!(tools.call(delegate()).await.unwrap().is_error, Some(true));

    let id = registry.scope(|| pop_next_request("worker")).unwrap().id;
    let status = || request("agents_status", json!({ "request_id": id }));
    let (completed, ()) = tokio::join!(
        tools.status(request(
            "agents_status",
            json!({ "request_id": id, "wait": true })
        )),
        async {
            let pending = timeout(Duration::from_secs(1), tools.status(status()))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(pending.structured_content.unwrap()["status"], "pending");
            registry.complete(
                2,
                AgentCoworkerReport::new(Ok("Done".into()), AgentCoworkerTurnEnd::EndTurn),
            );
        },
    );
    assert_eq!(
        completed.unwrap().structured_content.unwrap()["status"],
        "end_turn"
    );
    let unread = registry.scope(|| pop_next_request("worker")).unwrap();
    let mut unread_report = tools.requests.lock().unwrap().as_ref().unwrap()[1]
        .report
        .clone();
    registry.complete(
        2,
        AgentCoworkerReport::new(Ok("Unread report".into()), AgentCoworkerTurnEnd::EndTurn),
    );
    timeout(Duration::from_secs(1), unread_report.changed())
        .await
        .unwrap()
        .unwrap();

    assert_eq!(
        tools
            .call(delegate())
            .await
            .unwrap()
            .structured_content
            .unwrap()["status"],
        "accepted"
    );
    assert_eq!(tools.status(status()).await.unwrap().is_error, Some(true));
    assert_eq!(tools.call(delegate()).await.unwrap().is_error, Some(true));
    let unread_status = request("agents_status", json!({ "request_id": unread.id }));
    assert_eq!(
        tools
            .status(unread_status)
            .await
            .unwrap()
            .structured_content
            .unwrap()["output"],
        "Unread report"
    );
    assert_eq!(
        tools
            .call(delegate())
            .await
            .unwrap()
            .structured_content
            .unwrap()["status"],
        "accepted"
    );
    tools.revoke();
}
