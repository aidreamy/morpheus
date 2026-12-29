//! Authenticated, read-only WSS access to one workspace.

mod auth;
mod identity;

pub use identity::StationIdentity;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::timeout;
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::{
    accept_hdr_async_with_config,
    tungstenite::{
        Message,
        handshake::server::{Request, Response},
        protocol::WebSocketConfig,
    },
};

use super::protocol::Connection;
use super::{MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES};
use crate::session::store::{SessionStore, workspace_storage_key};
use auth::{authorize, token_from_env};
use identity::{bind_workspace, persistent_id};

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

/// Listen for authenticated, read-only connections to the startup workspace.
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
        let connection = Connection::remote_in(&store, identity.clone(), workspace.clone());
        tokio::spawn(async move {
            if let Err(error) = serve_peer(socket, tls, token, connection, Arc::new(permit)).await {
                log::debug!("WSS peer ended: {error}");
            }
        });
    }
}

// The Tungstenite upgrade callback requires the large HTTP ErrorResponse type.
#[allow(clippy::result_large_err)]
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
                authorize(request, &token)
                    .map(|()| response)
                    .map_err(|error| *error)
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

#[cfg(test)]
mod tests;
