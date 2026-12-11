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
        is_manager: false,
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
    let tools = ManagerTools::new(registry.clone(), 1);
    let delegate = || {
        request(
            "agents_call",
            json!({ "pane_id": 2, "input": "Read the test" }),
        )
    };
    for _ in 0..MAX_RECEIPTS {
        let result = tools.call(delegate()).unwrap();
        assert_eq!(result.structured_content.unwrap()["status"], "accepted");
    }
    assert_eq!(tools.call(delegate()).unwrap().is_error, Some(true));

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
        tools.call(delegate()).unwrap().structured_content.unwrap()["status"],
        "accepted"
    );
    assert_eq!(tools.status(status()).await.unwrap().is_error, Some(true));
    assert_eq!(tools.call(delegate()).unwrap().is_error, Some(true));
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
        tools.call(delegate()).unwrap().structured_content.unwrap()["status"],
        "accepted"
    );
    tools.revoke();
}
