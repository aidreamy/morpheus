//! Authenticated WSS access to one workspace over the advertised capabilities.

mod auth;
mod identity;

pub use identity::StationIdentity;

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt, future::join_all};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::{Id, JoinSet};
use tokio::time::{Instant, timeout, timeout_at};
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
    /// Listener TLS files. `None` serves clear WebSocket on a loopback
    /// address for a TLS-terminating reverse proxy.
    pub tls: Option<WssTls>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WssTls {
    pub certificate: PathBuf,
    pub private_key: PathBuf,
}

/// Listen for authenticated connections to the startup workspace.
pub async fn run_wss(options: WssOptions) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if options.tls.is_none() && !options.address.ip().is_loopback() {
        return Err(
            "cleartext WSS requires a loopback bind address; configure TLS for external listeners"
                .into(),
        );
    }
    let token = token_from_env()?;
    let tls = options
        .tls
        .as_ref()
        .map(
            |files| -> Result<rustls::ServerConfig, Box<dyn std::error::Error + Send + Sync>> {
                let certificates = CertificateDer::pem_file_iter(&files.certificate)?
                    .collect::<Result<Vec<_>, _>>()?;
                let key = PrivateKeyDer::from_pem_file(&files.private_key)?;
                Ok(rustls::ServerConfig::builder_with_provider(
                    rustls::crypto::ring::default_provider().into(),
                )
                .with_safe_default_protocol_versions()?
                .with_no_client_auth()
                .with_single_cert(certificates, key)?)
            },
        )
        .transpose()?;
    let workspace = std::env::current_dir()?.canonicalize()?;
    let data = crate::setup::data_dir_override();
    let key = workspace_storage_key(&workspace);
    let store = SessionStore::with_dir(data.join("sessions").join(&key), key);
    bind_workspace(store.sessions_dir(), &workspace)?;
    let identity = StationIdentity {
        installation_id: persistent_id(&data, "station-id")?,
        workspace_id: persistent_id(store.sessions_dir(), "station-workspace-id")?,
    };
    let acceptor = tls.map(|tls| TlsAcceptor::from(Arc::new(tls)));
    let token = Arc::<str>::from(token);
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let listener = TcpListener::bind(options.address).await?;
    eprintln!("Morpheus WSS listening on {}", listener.local_addr()?);
    if acceptor.is_none() {
        eprintln!("Cleartext listener; terminate TLS at a loopback reverse proxy.");
    }
    eprintln!("Installation ID {}", identity.installation_id);
    eprintln!("Workspace ID {}", identity.workspace_id);
    let shutdown = tokio::signal::ctrl_c();
    tokio::pin!(shutdown);
    let (stop, _) = watch::channel(false);
    let mut peers = JoinSet::new();
    let mut lifecycles: HashMap<Id, TrackedLifecycle> = HashMap::new();

    let outcome = loop {
        tokio::select! {
            result = listener.accept() => {
                let (socket, _) = match result {
                    Ok(accepted) => accepted,
                    Err(error) => break Err(error),
                };
                lifecycles.retain(|_, tracked| !tracked.pruneable());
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
                let permit = Arc::new(permit);
                let peer_permit = Arc::clone(&permit);
                let stop = stop.subscribe();
                let peer = peers.spawn(serve_peer(socket, tls, token, connection, peer_permit, stop));
                lifecycles.insert(peer.id(), TrackedLifecycle {
                    lifecycle,
                    peer_done: false,
                    _permit: permit,
                });
            }
            signal = &mut shutdown => break signal,
            result = peers.join_next_with_id(), if !peers.is_empty() => {
                reap_peer(result, &mut lifecycles);
            }
        }
    };

    let _ = stop.send(true);
    drop(stop);
    let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
    shutdown_connections(peers, lifecycles, deadline).await;
    outcome?;
    Ok(())
}

type PeerResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

struct TrackedLifecycle {
    lifecycle: Arc<ConnectionLifecycle>,
    peer_done: bool,
    // Keep the admission slot while this connection can still be writing.
    _permit: Arc<OwnedSemaphorePermit>,
}

impl TrackedLifecycle {
    fn pruneable(&self) -> bool {
        self.peer_done && self.lifecycle.is_idle()
    }
}

async fn shutdown_connections(
    mut peers: JoinSet<PeerResult>,
    mut lifecycles: HashMap<Id, TrackedLifecycle>,
    deadline: Instant,
) {
    for tracked in lifecycles.values() {
        tracked.lifecycle.begin_shutdown();
    }
    let drain = async {
        while let Some(result) = peers.join_next_with_id().await {
            reap_peer(Some(result), &mut lifecycles);
        }
    };
    if timeout_at(deadline, drain).await.is_err() {
        log::warn!("WSS shutdown deadline elapsed with peers still active");
    }
    // Dropping the set aborts remaining peers without another wait.
    drop(peers);
    let completed = join_all(
        lifecycles
            .values()
            .map(|tracked| tracked.lifecycle.shutdown_until(deadline)),
    )
    .await;
    let unfinished = completed.iter().filter(|done| !**done).count();
    if unfinished > 0 {
        log::warn!("WSS shutdown deadline elapsed with {unfinished} connection(s) still draining");
    }
}

fn reap_peer(
    result: Option<Result<(Id, PeerResult), tokio::task::JoinError>>,
    lifecycles: &mut HashMap<Id, TrackedLifecycle>,
) {
    let peer_id = match result {
        Some(Ok((id, outcome))) => {
            if let Err(error) = outcome {
                log::debug!("WSS peer ended: {error}");
            }
            id
        }
        Some(Err(error)) => {
            log::debug!("WSS peer task failed: {error}");
            error.id()
        }
        None => return,
    };
    if let Some(tracked) = lifecycles.get_mut(&peer_id) {
        // A panicked peer may still have an in-flight dispatch or turn.
        tracked.lifecycle.begin_shutdown();
        tracked.peer_done = true;
        if tracked.pruneable() {
            lifecycles.remove(&peer_id);
        }
    }
}

enum Transport {
    Tls(Box<TlsStream<TcpStream>>),
    Plain(TcpStream),
}

impl AsyncRead for Transport {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_read(cx, buf),
            Self::Plain(stream) => Pin::new(stream).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Transport {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_write(cx, buf),
            Self::Plain(stream) => Pin::new(stream).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_flush(cx),
            Self::Plain(stream) => Pin::new(stream).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_shutdown(cx),
            Self::Plain(stream) => Pin::new(stream).poll_shutdown(cx),
        }
    }
}

type PeerSocket = WebSocketStream<Transport>;

// The Tungstenite upgrade callback requires the large HTTP ErrorResponse type.
#[allow(clippy::result_large_err)]
async fn serve_peer(
    socket: TcpStream,
    tls: Option<TlsAcceptor>,
    token: Arc<str>,
    connection: Connection,
    permit: Arc<OwnedSemaphorePermit>,
    stop: watch::Receiver<bool>,
) -> PeerResult {
    let stream = match tls {
        Some(tls) => Transport::Tls(Box::new(
            timeout(HANDSHAKE_TIMEOUT, tls.accept(socket)).await??,
        )),
        None => Transport::Plain(socket),
    };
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
    let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
    let drained = if let Some(mut connection) = connection {
        connection.shutdown_until(deadline).await
    } else {
        lifecycle.shutdown_until(deadline).await
    };
    if !drained {
        log::warn!("WSS connection shutdown deadline elapsed with in-flight work");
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
