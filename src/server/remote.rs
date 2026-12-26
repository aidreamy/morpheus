use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use subtle::ConstantTimeEq;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::timeout;
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::{
    accept_hdr_async_with_config,
    tungstenite::{
        Message,
        handshake::server::{ErrorResponse, Request, Response},
        http::{StatusCode, header},
        protocol::WebSocketConfig,
    },
};

use super::{MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES, protocol::Connection};
use crate::session::store::{SessionStore, workspace_storage_key};

const MAX_CONNECTIONS: usize = 16;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const PROCESS_TIMEOUT: Duration = Duration::from_secs(30);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WssOptions {
    pub address: SocketAddr,
    pub certificate: PathBuf,
    pub private_key: PathBuf,
}

/// Identifies the station installation and its configured history workspace.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StationIdentity {
    pub installation_id: String,
    pub workspace_id: String,
}

/// Listen for authenticated, read-only connections to the startup workspace.
pub async fn run_wss(options: WssOptions) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let token = std::env::var("MORPHEUS_STATION_TOKEN")
        .ok()
        .filter(|token| {
            token.len() >= 32
                && token.len() <= 512
                && token.bytes().all(|byte| byte.is_ascii_graphic())
        })
        .ok_or("MORPHEUS_STATION_TOKEN must contain 32–512 printable non-space ASCII bytes")?;
    let certificates =
        CertificateDer::pem_file_iter(options.certificate)?.collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_file(options.private_key)?;
    let tls = rustls::ServerConfig::builder_with_provider(
        rustls::crypto::ring::default_provider().into(),
    )
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(certificates, key)?;
    let workspace = std::env::current_dir()?.canonicalize()?;
    let data = crate::setup::data_dir_override();
    let key = workspace_storage_key(&workspace);
    let store = SessionStore::with_dir(data.join("sessions").join(&key), key);
    bind_workspace(store.sessions_dir(), &workspace)?;
    let identity = StationIdentity {
        installation_id: persistent_id(&data, "station-id")?,
        workspace_id: persistent_id(store.sessions_dir(), "station-workspace-id")?,
    };
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let token = Arc::<str>::from(token);
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let listener = TcpListener::bind(options.address).await?;
    eprintln!("Morpheus WSS listening on {}", listener.local_addr()?);
    eprintln!("Installation ID {}", identity.installation_id);
    eprintln!("Workspace ID {}", identity.workspace_id);
    let shutdown = tokio::signal::ctrl_c();
    tokio::pin!(shutdown);

    loop {
        let (socket, _) = tokio::select! {
            result = listener.accept() => result?,
            signal = &mut shutdown => {
                signal?;
                return Ok(());
            }
        };
        let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
            continue;
        };
        let (tls, token) = (acceptor.clone(), Arc::clone(&token));
        let connection = Connection::remote(&store, identity.clone());
        tokio::spawn(async move {
            if let Err(error) = serve_peer(socket, tls, token, connection, Arc::new(permit)).await {
                log::debug!("WSS peer ended: {error}");
            }
        });
    }
}

async fn serve_peer(
    socket: TcpStream,
    tls: TlsAcceptor,
    token: Arc<str>,
    mut connection: Connection,
    permit: Arc<OwnedSemaphorePermit>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let stream = timeout(HANDSHAKE_TIMEOUT, tls.accept(socket)).await??;
    let config = WebSocketConfig::default()
        .read_buffer_size(8 * 1024)
        .write_buffer_size(8 * 1024)
        .max_write_buffer_size(MAX_RESPONSE_BYTES as usize + 16 * 1024)
        .max_message_size(Some(MAX_REQUEST_BYTES as usize))
        .max_frame_size(Some(MAX_REQUEST_BYTES as usize));
    let mut socket = timeout(
        HANDSHAKE_TIMEOUT,
        accept_hdr_async_with_config(
            stream,
            move |request: &Request, response: Response| {
                authorize(request, &token).map(|()| response)
            },
            Some(config),
        ),
    )
    .await??;

    while let Some(message) = timeout(IDLE_TIMEOUT, socket.next()).await? {
        match message? {
            Message::Text(frame) => {
                let dispatch_permit = Arc::clone(&permit);
                let dispatch = tokio::task::spawn_blocking(move || {
                    // A timed-out peer retains its slot until filesystem work ends.
                    let _permit = dispatch_permit;
                    let reply = connection
                        .receive(frame.as_bytes())
                        .map(|value| value.to_string());
                    (connection, reply)
                });
                let (next, reply) = timeout(PROCESS_TIMEOUT, dispatch).await??;
                connection = next;
                if let Some(reply) = reply {
                    if reply.len() as u64 > MAX_RESPONSE_BYTES {
                        return Err("WSS response exceeds the message limit".into());
                    }
                    timeout(WRITE_TIMEOUT, socket.send(Message::Text(reply.into()))).await??;
                }
            }
            Message::Ping(_) => timeout(WRITE_TIMEOUT, socket.flush()).await??,
            Message::Pong(_) => {}
            Message::Close(_) => {
                timeout(WRITE_TIMEOUT, socket.flush()).await??;
                return Ok(());
            }
            _ => return Err("WSS application messages must be text frames".into()),
        }
    }
    Ok(())
}

fn authorize(request: &Request, token: &str) -> Result<(), ErrorResponse> {
    let headers = request.headers();
    if request.uri().path_and_query().map(|path| path.as_str()) != Some("/rpc") {
        return Err(reject(StatusCode::NOT_FOUND));
    }
    if headers.contains_key(header::ORIGIN) {
        return Err(reject(StatusCode::FORBIDDEN));
    }
    let mut authorization = headers.get_all(header::AUTHORIZATION).iter();
    let valid = authorization
        .next()
        .and_then(|value| value.as_bytes().strip_prefix(b"Bearer "))
        .is_some_and(|supplied| bool::from(supplied.ct_eq(token.as_bytes())))
        && authorization.next().is_none();
    if !valid {
        return Err(reject(StatusCode::UNAUTHORIZED));
    }
    Ok(())
}

fn reject(status: StatusCode) -> ErrorResponse {
    let mut response = ErrorResponse::new(None);
    *response.status_mut() = status;
    response
}

fn persistent_id(data_dir: &Path, filename: &str) -> io::Result<String> {
    std::fs::create_dir_all(data_dir)?;
    let path = data_dir.join(filename);
    match std::fs::read_to_string(&path) {
        Ok(id) => return parse_identity(&id),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut bytes = [0u8; 16];
    rustls::crypto::ring::default_provider()
        .secure_random
        .fill(&mut bytes)
        .map_err(|_| io::Error::other("could not generate a station identity"))?;
    let id: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let stored = publish_once(data_dir, &path, format!("{id}\n").as_bytes())?;
    parse_identity(&stored)
}

fn bind_workspace(directory: &Path, workspace: &Path) -> io::Result<()> {
    let bytes = serde_json::to_vec(workspace).map_err(io::Error::other)?;
    let stored = publish_once(directory, &directory.join("station-workspace"), &bytes)?;
    let bound: PathBuf = serde_json::from_str(&stored).map_err(io::Error::other)?;
    if bound == workspace {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "station history directory belongs to another workspace",
        ))
    }
}

fn publish_once(directory: &Path, path: &Path, bytes: &[u8]) -> io::Result<String> {
    match std::fs::read_to_string(path) {
        Ok(value) => return Ok(value),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    match temporary.persist_noclobber(path) {
        Ok(_) => String::from_utf8(bytes.to_vec()).map_err(io::Error::other),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            std::fs::read_to_string(path)
        }
        Err(error) => Err(error.error),
    }
}

fn parse_identity(value: &str) -> io::Result<String> {
    let id = value.trim();
    if id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(id.to_owned())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid station identity",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    async fn trusted_tls_upgrade_serves_history_and_rejects_editing() {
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
        let peer = tokio::spawn(async move {
            let tls = TlsAcceptor::from(Arc::new(server));
            for index in 0..3 {
                let (socket, _) = listener.accept().await.unwrap();
                let outcome = serve_peer(
                    socket,
                    tls.clone(),
                    Arc::from("test-token"),
                    Connection::remote(&store, advertised.clone()),
                    Arc::new(Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap()),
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
            ("session/edit_open", json!({"session_id": "one"})),
            ("session/delete_catalog", json!({"session_ids": ["one"]})),
            ("session/get", json!({"session_id": "one"})),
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
                    assert_eq!(reply["result"]["capabilities"], json!(["history.read"]));
                }
                "session/poll_catalog" => {
                    assert_eq!(
                        reply["result"]["first"]["rows"][0]["title"],
                        "Scoped history"
                    );
                }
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
        drop(remote);
        timeout(WRITE_TIMEOUT, peer).await.unwrap().unwrap();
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
}
