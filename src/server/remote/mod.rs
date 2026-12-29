//! Authenticated WSS access to one workspace over the advertised capabilities.

mod auth;
mod identity;

pub use identity::StationIdentity;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt, future::join_all};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_rustls::{TlsAcceptor, server::TlsStream};
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async_with_config,
    tungstenite::{
        Message,
        handshake::server::{Request, Response},
        protocol::WebSocketConfig,
    },
};

use super::protocol::Connection;
use super::turn::ConnectionLifecycle;
use super::{MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES};
use crate::session::store::{SessionStore, workspace_storage_key};
use auth::{authorize, token_from_env};
use identity::{bind_workspace, persistent_id};

const MAX_CONNECTIONS: usize = 16;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const PROCESS_TIMEOUT: Duration = Duration::from_secs(30);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WssOptions {
    pub address: SocketAddr,
    pub certificate: PathBuf,
    pub private_key: PathBuf,
}

/// Listen for authenticated connections to the startup workspace.
pub async fn run_wss(options: WssOptions) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let token = token_from_env()?;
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
    let (stop, _) = watch::channel(false);
    let mut peers: JoinSet<(u64, PeerResult)> = JoinSet::new();
    let mut lifecycles: HashMap<u64, Arc<ConnectionLifecycle>> = HashMap::new();
    let mut next_peer = 0u64;

    loop {
        tokio::select! {
            result = listener.accept() => {
                let (socket, _) = result?;
                let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                    continue;
                };
                let (tls, token) = (acceptor.clone(), Arc::clone(&token));
                let connection = Connection::remote_in(
                    &store,
                    identity.clone(),
                    workspace.clone(),
                );
                let lifecycle = connection.lifecycle();
                let peer_id = next_peer;
                next_peer += 1;
                lifecycles.insert(peer_id, lifecycle);
                let stop = stop.subscribe();
                peers.spawn(async move {
                    let outcome =
                        serve_peer(socket, tls, token, connection, Arc::new(permit), stop).await;
                    (peer_id, outcome)
                });
            }
            signal = &mut shutdown => {
                signal?;
                break;
            }
            result = peers.join_next(), if !peers.is_empty() => {
                reap_peer(result, &mut lifecycles);
            }
        }
    }

    let _ = stop.send(true);
    drop(stop);
    for lifecycle in lifecycles.values() {
        lifecycle.begin_shutdown();
    }
    let drain = async {
        while let Some(result) = peers.join_next().await {
            reap_peer(Some(result), &mut lifecycles);
        }
    };
    if timeout(SHUTDOWN_TIMEOUT, drain).await.is_err() {
        log::warn!("WSS shutdown timed out with peers still active");
        peers.abort_all();
        while peers.join_next().await.is_some() {}
    }
    let pending: Vec<Arc<ConnectionLifecycle>> = lifecycles.into_values().collect();
    join_all(pending.iter().map(|lifecycle| lifecycle.shutdown())).await;
    Ok(())
}

type PeerResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

fn reap_peer(
    result: Option<Result<(u64, PeerResult), tokio::task::JoinError>>,
    lifecycles: &mut HashMap<u64, Arc<ConnectionLifecycle>>,
) {
    match result {
        Some(Ok((peer_id, outcome))) => {
            lifecycles.remove(&peer_id);
            if let Err(error) = outcome {
                log::debug!("WSS peer ended: {error}");
            }
        }
        Some(Err(error)) => log::debug!("WSS peer task failed: {error}"),
        None => {}
    }
}

type PeerSocket = WebSocketStream<TlsStream<TcpStream>>;

// The Tungstenite upgrade callback requires the large HTTP ErrorResponse type.
#[allow(clippy::result_large_err)]
async fn serve_peer(
    socket: TcpStream,
    tls: TlsAcceptor,
    token: Arc<str>,
    connection: Connection,
    permit: Arc<OwnedSemaphorePermit>,
    stop: watch::Receiver<bool>,
) -> PeerResult {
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
                authorize(request, &token)
                    .map(|()| response)
                    .map_err(|error| *error)
            },
            Some(config),
        ),
    )
    .await??;

    let lifecycle = connection.lifecycle();
    let mut connection = Some(connection);
    let outcome = peer_messages(&mut socket, &mut connection, permit, stop).await;
    if let Some(mut connection) = connection {
        connection.shutdown().await;
    } else {
        lifecycle.shutdown().await;
    }
    outcome
}

async fn peer_messages(
    socket: &mut PeerSocket,
    connection: &mut Option<Connection>,
    permit: Arc<OwnedSemaphorePermit>,
    mut stop: watch::Receiver<bool>,
) -> PeerResult {
    loop {
        if *stop.borrow() {
            return Ok(());
        }
        let message = tokio::select! {
            biased;
            changed = stop.changed() => {
                if changed.is_err() || *stop.borrow() {
                    return Ok(());
                }
                continue;
            }
            message = timeout(IDLE_TIMEOUT, socket.next()) => message?,
        };
        let Some(message) = message else {
            return Ok(());
        };
        match message? {
            Message::Text(frame) => {
                let mut current = connection
                    .take()
                    .ok_or("WSS connection state is unavailable")?;
                let Some(dispatch_guard) = current.lifecycle().begin_dispatch() else {
                    *connection = Some(current);
                    return Ok(());
                };
                let dispatch_permit = Arc::clone(&permit);
                let dispatch = tokio::task::spawn_blocking(move || {
                    let _dispatch_guard = dispatch_guard;
                    // A timed-out peer retains its slot until filesystem work ends.
                    let _permit = dispatch_permit;
                    let reply = current
                        .receive(frame.as_bytes())
                        .map(|value| value.to_string());
                    (current, reply)
                });
                let (next, reply) = timeout(PROCESS_TIMEOUT, dispatch).await??;
                *connection = Some(next);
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
}

#[cfg(test)]
mod tests;
