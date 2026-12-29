use super::*;
use std::io;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::http::{StatusCode, header};


#[test]
fn upgrade_requires_a_single_token_on_the_native_rpc_route() {
    let mut request = Request::builder().uri("/rpc").body(()).unwrap();
    assert_eq!(
        authorize(&request, "secret").unwrap_err().status(),
        StatusCode::UNAUTHORIZED
    );
    request
        .headers_mut()
        .insert(header::AUTHORIZATION, "Bearer secret".parse().unwrap());
    assert!(authorize(&request, "secret").is_ok());
    request
        .headers_mut()
        .append(header::AUTHORIZATION, "Bearer secret".parse().unwrap());
    assert_eq!(
        authorize(&request, "secret").unwrap_err().status(),
        StatusCode::UNAUTHORIZED
    );
    request
        .headers_mut()
        .insert(header::ORIGIN, "https://example.test".parse().unwrap());
    assert_eq!(
        authorize(&request, "secret").unwrap_err().status(),
        StatusCode::FORBIDDEN
    );
    *request.uri_mut() = "/rpc?token=secret".parse().unwrap();
    assert_eq!(
        authorize(&request, "secret").unwrap_err().status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn trusted_tls_upgrade_serves_history_and_remote_turns() {
    use serde_json::{Value, json};
    use tokio_tungstenite::{client_async, tungstenite::client::IntoClientRequest};

    let rcgen::CertifiedKey { cert, key_pair } =
        rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let certificate = cert.der().clone();
    let private_key = rustls::pki_types::PrivatePkcs8KeyDer::from(key_pair.serialize_der());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate.clone()], private_key.into())
        .unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(certificate).unwrap();
    let client = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();

    let directory = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(directory.path().to_owned(), "test-workspace".into());
    std::fs::write(
        directory.path().join("session-one.jsonl"),
        r#"{"title":"Scoped history","title_generated":false,"created_at":0,"cwd":"."}"#,
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let identity = StationIdentity {
        installation_id: "test-installation".into(),
        workspace_id: "test-workspace".into(),
    };
    let advertised = identity.clone();
    let workspace = directory.path().to_path_buf();
    let verify_store = store.clone();
    let (stop_tx, stop) = tokio::sync::watch::channel(false);
    let peer = tokio::spawn(async move {
        let tls = TlsAcceptor::from(Arc::new(server));
        for index in 0..3 {
            let (socket, _) = listener.accept().await.unwrap();
            let outcome = serve_peer(
                socket,
                Some(tls.clone()),
                Arc::from("test-token"),
                Connection::remote_in(&store, advertised.clone(), workspace.clone()),
                Arc::new(Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap()),
                stop.clone(),
            )
            .await;
            if index == 0 {
                outcome.unwrap();
            }
        }
    });

    let trust = Arc::new(client);
    let socket = TcpStream::connect(address).await.unwrap();
    let tls = tokio_rustls::TlsConnector::from(trust.clone())
        .connect(
            rustls::pki_types::ServerName::try_from("localhost").unwrap(),
            socket,
        )
        .await
        .unwrap();
    let mut request = "wss://localhost/rpc".into_client_request().unwrap();
    request
        .headers_mut()
        .insert(header::AUTHORIZATION, "Bearer test-token".parse().unwrap());
    let (mut client, _) = timeout(HANDSHAKE_TIMEOUT, client_async(request, tls))
        .await
        .unwrap()
        .unwrap();
    for (method, params) in [
        ("initialize", json!({"protocol_version": 1})),
        ("session/poll_catalog", json!({})),
        ("session/read_page", json!({"session_id": "one"})),
        ("native/list", json!({"source": "opencode"})),
        ("session/unknown", json!({})),
    ] {
        let frame =
            json!({"jsonrpc":"2.0", "id":1, "method":method, "params":params}).to_string();
        client.send(Message::Text(frame.into())).await.unwrap();
        let reply = timeout(WRITE_TIMEOUT, client.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let reply: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
        match method {
            "initialize" => {
                assert_eq!(reply["result"]["installation_id"], "test-installation");
                assert_eq!(reply["result"]["workspace_id"], "test-workspace");
                assert_eq!(
                    reply["result"]["capabilities"],
                    json!(["history.read", "history.write", "session.execute"])
                );
            }
            "session/poll_catalog" => {
                assert_eq!(
                    reply["result"]["first"]["rows"][0]["title"],
                    "Scoped history"
                );
            }
            "session/read_page" => {
                assert!(reply["result"]["messages"].is_array());
            }
            "native/list" => assert_eq!(reply["error"]["code"], -32014),
            _ => assert_eq!(reply["error"]["code"], -32601),
        }
    }
    client.close(None).await.unwrap();
    let endpoint = url::Url::parse(&format!("wss://localhost:{}/rpc", address.port())).unwrap();
    let other = StationIdentity {
        workspace_id: "different".into(),
        ..identity.clone()
    };
    let result = crate::server::RemoteHistoryClient::connect(
        &endpoint,
        "test-token",
        &other,
        trust.clone(),
    )
    .await;
    assert!(matches!(
        result,
        Err(crate::server::ClientError::StationMismatch)
    ));
    let mut remote =
        crate::server::RemoteHistoryClient::connect(&endpoint, "test-token", &identity, trust)
            .await
            .unwrap();
    let snapshot = remote.poll_catalog(None).await.unwrap().unwrap();
    assert_eq!(snapshot.rows[0].session_id, "one");
    assert!(
        remote
            .read_page("one", None)
            .await
            .unwrap()
            .messages
            .is_empty()
    );
    let draft = remote.edit_create().await.unwrap();
    let turn = remote
        .start_turn(
            &draft.session_id,
            "printf remote",
            Some(crate::harness::Mode::Command),
        )
        .await
        .unwrap();
    let mut after = None;
    let mut events = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let page = remote.turn_events(&turn.turn_id, after).await.unwrap();
        events.extend(page.events.into_iter().map(|event| event.event));
        after = Some(page.next);
        if page.done {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "remote turn timed out");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(events.iter().any(|event| matches!(
        event,
        crate::server::TurnEvent::ToolResult { output, .. } if output == "remote"
    )));
    assert!(events
        .iter()
        .any(|event| matches!(event, crate::server::TurnEvent::Done { .. })));

    remote
        .start_turn(
            &draft.session_id,
            "sleep 10",
            Some(crate::harness::Mode::Command),
        )
        .await
        .unwrap();
    let stopping = std::time::Instant::now();
    stop_tx.send(true).unwrap();
    timeout(WRITE_TIMEOUT, peer).await.unwrap().unwrap();
    assert!(
        stopping.elapsed() < std::time::Duration::from_secs(4),
        "WSS shutdown did not interrupt the active turn"
    );
    let saved = verify_store
        .load_session(&draft.session_id)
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
    drop(remote);
}

#[tokio::test]
async fn shutdown_deadline_bounds_peer_and_blocking_dispatch_drain() {
    let directory = tempfile::tempdir().unwrap();
    let store = SessionStore::with_dir(directory.path().to_owned(), "test-workspace".into());
    let connection = Connection::new(&store);
    let lifecycle = connection.lifecycle();
    let dispatch = lifecycle
        .begin_dispatch()
        .expect("dispatch before shutdown is admitted");
    let mut peers = JoinSet::new();
    let peer = peers.spawn(std::future::pending::<PeerResult>());
    let permits = Arc::new(Semaphore::new(1));
    let mut lifecycles = HashMap::new();
    lifecycles.insert(
        peer.id(),
        TrackedLifecycle {
            lifecycle: Arc::clone(&lifecycle),
            peer_done: false,
            _permit: Arc::new(Arc::clone(&permits).try_acquire_owned().unwrap()),
        },
    );

    let started = Instant::now();
    shutdown_connections(
        peers,
        lifecycles,
        started + std::time::Duration::from_millis(100),
    )
    .await;
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "shutdown did not enforce its deadline"
    );
    assert_eq!(permits.available_permits(), 1);
    assert!(lifecycle.begin_dispatch().is_none());

    drop(dispatch);
    assert!(
        lifecycle
            .shutdown_until(Instant::now() + std::time::Duration::from_secs(1))
            .await
    );
}

#[test]
fn a_history_bucket_cannot_be_reassigned_to_another_workspace() {
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("first");
    let second = directory.path().join("second");
    bind_workspace(directory.path(), &first).unwrap();
    bind_workspace(directory.path(), &first).unwrap();
    assert!(bind_workspace(directory.path(), &second).is_err());
}

#[test]
fn installation_identity_survives_reopening_and_rejects_corruption() {
    let directory = tempfile::tempdir().unwrap();
    let initial = persistent_id(directory.path(), "station-id").unwrap();
    assert_eq!(
        persistent_id(directory.path(), "station-id").unwrap(),
        initial
    );
    std::fs::write(directory.path().join("station-id"), "damaged").unwrap();
    assert_eq!(
        persistent_id(directory.path(), "station-id")
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
}
