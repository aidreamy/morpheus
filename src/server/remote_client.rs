use std::io;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::{TlsConnector, client::TlsStream};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{
        Error, Message,
        client::IntoClientRequest,
        http::{HeaderValue, header},
        protocol::WebSocketConfig,
    },
};
use url::{Host, Url};

use super::client::{CatalogRpc, decode_response, poll_catalog};
use super::protocol::{JSON_RPC_VERSION, PROTOCOL_VERSION};
use super::edit::SessionDraft;
use super::native::{NativeCatalog, NativeEntry, NativeSource};
use super::turn::{TurnAnswer, TurnEvents, TurnPermission, TurnStartResult};
use super::{
    CatalogPage, CatalogSnapshot, ClientError, MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES,
    StationIdentity, TranscriptCursor, TranscriptPage,
};

const TIMEOUT: Duration = Duration::from_secs(30);
const CATALOG_BUDGET: usize = 32 * 1024 * 1024;

/// Authenticated read-only history on a pinned installation and workspace.
/// The caller supplies TLS trust roots and the already configured identity.
pub struct RemoteHistoryClient {
    connection: Option<RemoteConnection>,
}

impl RemoteHistoryClient {
    pub async fn connect(
        endpoint: &Url,
        token: &str,
        expected: &StationIdentity,
        trust: Arc<rustls::ClientConfig>,
    ) -> Result<Self, ClientError> {
        if endpoint.scheme() != "wss"
            || endpoint.host().is_none()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(invalid_input("Invalid WSS station endpoint"));
        }
        let host = endpoint.host().expect("validated endpoint host");
        let (hostname, server_name) = match host {
            Host::Domain(name) => (
                name.to_owned(),
                rustls::pki_types::ServerName::try_from(name.to_owned())
                    .map_err(|_| invalid_input("Invalid station server name"))?,
            ),
            Host::Ipv4(ip) => (
                ip.to_string(),
                rustls::pki_types::ServerName::IpAddress(ip.into()),
            ),
            Host::Ipv6(ip) => (
                ip.to_string(),
                rustls::pki_types::ServerName::IpAddress(ip.into()),
            ),
        };

        let mut request = endpoint
            .as_str()
            .into_client_request()
            .map_err(socket_error)?;
        let mut authorization = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| invalid_input("Invalid station credential header"))?;
        authorization.set_sensitive(true);
        request
            .headers_mut()
            .insert(header::AUTHORIZATION, authorization);
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_RESPONSE_BYTES as usize))
            .max_frame_size(Some(MAX_RESPONSE_BYTES as usize));

        let socket = timeout(TIMEOUT, async {
            let socket =
                TcpStream::connect((hostname.as_str(), endpoint.port().unwrap_or(443))).await?;
            let tls = TlsConnector::from(trust)
                .connect(server_name, socket)
                .await?;
            let (socket, _) = client_async_with_config(request, tls, Some(config))
                .await
                .map_err(socket_error)?;
            Ok::<_, ClientError>(socket)
        })
        .await
        .map_err(|_| ClientError::Timeout)??;
        let mut connection = RemoteConnection {
            socket,
            next_id: 1,
            budget: None,
        };
        let reply: Value = connection
            .catalog_call(
                "initialize",
                json!({ "protocol_version": PROTOCOL_VERSION }),
            )
            .await?;
        if reply["protocol_version"] != PROTOCOL_VERSION
            || !reply["capabilities"]
                .as_array()
                .is_some_and(|values| values.iter().any(|value| value == "history.read"))
        {
            return Err(ClientError::InvalidResponse(
                "station did not advertise history access",
            ));
        }
        let identity: StationIdentity = serde_json::from_value(reply)
            .map_err(|_| ClientError::InvalidResponse("station identity is missing"))?;
        if &identity != expected {
            return Err(ClientError::StationMismatch);
        }

        Ok(Self {
            connection: Some(connection),
        })
    }

    pub async fn poll_catalog(
        &mut self,
        revision: Option<u64>,
    ) -> Result<Option<CatalogSnapshot>, ClientError> {
        let mut connection = self.connection.take().ok_or(ClientError::Disconnected)?;
        connection.budget = Some(CATALOG_BUDGET);
        let result = timeout(TIMEOUT, poll_catalog(&mut connection, revision))
            .await
            .unwrap_or(Err(ClientError::Timeout));
        connection.budget = None;
        self.finish(connection, result)
    }

    pub async fn list_page(&mut self, before: Option<&str>) -> Result<CatalogPage, ClientError> {
        let mut connection = self.connection.take().ok_or(ClientError::Disconnected)?;
        let result = connection
            .catalog_call("session/list_page", json!({ "before": before }))
            .await;
        self.finish(connection, result)
    }

    pub async fn read_page(
        &mut self,
        id: &str,
        cursor: Option<&TranscriptCursor>,
    ) -> Result<TranscriptPage, ClientError> {
        let mut connection = self.connection.take().ok_or(ClientError::Disconnected)?;
        let result = connection
            .catalog_call(
                "session/read_page",
                json!({ "session_id": id, "cursor": cursor }),
            )
            .await;
        self.finish(connection, result)
    }

    pub async fn native_list(
        &mut self,
        source: NativeSource,
        directory: Option<&str>,
    ) -> Result<NativeCatalog, ClientError> {
        self.call(
            "native/list",
            json!({ "source": source, "directory": directory }),
        )
        .await
    }

    pub async fn native_open(
        &mut self,
        source: NativeSource,
        entry: NativeEntry,
    ) -> Result<crate::types::Session, ClientError> {
        self.call("native/open", json!({ "source": source, "entry": entry }))
            .await
    }

    pub async fn edit_create(&mut self) -> Result<SessionDraft, ClientError> {
        self.call("session/edit_create", json!({})).await
    }

    pub async fn edit_open(&mut self, id: &str) -> Result<(), ClientError> {
        self.call("session/edit_open", json!({ "session_id": id }))
            .await
    }

    pub async fn edit_close(&mut self, id: &str) -> Result<(), ClientError> {
        self.call("session/edit_close", json!({ "session_id": id }))
            .await
    }

    pub async fn edit_rename(&mut self, id: &str, title: &str) -> Result<(), ClientError> {
        self.call(
            "session/edit_rename",
            json!({ "session_id": id, "title": title }),
        )
        .await
    }

    pub async fn delete_catalog_sessions(
        &mut self,
        ids: Vec<String>,
    ) -> Result<super::edit::DeleteBatch, ClientError> {
        self.call("session/delete_catalog", json!({ "session_ids": ids }))
            .await
    }

    pub async fn start_turn(
        &mut self,
        id: &str,
        prompt: &str,
        mode: Option<crate::harness::Mode>,
    ) -> Result<TurnStartResult, ClientError> {
        self.call(
            "session/turn_start",
            json!({ "session_id": id, "prompt": prompt, "mode": mode }),
        )
        .await
    }

    pub async fn turn_input(&mut self, turn_id: &str, text: &str) -> Result<(), ClientError> {
        self.call(
            "session/turn_input",
            json!({ "turn_id": turn_id, "text": text }),
        )
        .await
    }

    pub async fn turn_cancel(&mut self, turn_id: &str) -> Result<(), ClientError> {
        self.call("session/turn_cancel", json!({ "turn_id": turn_id }))
            .await
    }

    pub async fn turn_permission(
        &mut self,
        turn_id: &str,
        action: TurnPermission,
    ) -> Result<(), ClientError> {
        self.call(
            "session/turn_permission",
            json!({ "turn_id": turn_id, "action": action }),
        )
        .await
    }

    pub async fn turn_answer(
        &mut self,
        turn_id: &str,
        answer: TurnAnswer,
    ) -> Result<(), ClientError> {
        self.call(
            "session/turn_answer",
            json!({ "turn_id": turn_id, "answers": answer.answers, "error": answer.error }),
        )
        .await
    }

    pub async fn turn_events(
        &mut self,
        turn_id: &str,
        after: Option<u64>,
    ) -> Result<TurnEvents, ClientError> {
        self.call(
            "session/turn_events",
            json!({ "turn_id": turn_id, "after": after }),
        )
        .await
    }

    async fn call<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<T, ClientError> {
        let mut connection = self.connection.take().ok_or(ClientError::Disconnected)?;
        let result = connection.catalog_call(method, params).await;
        self.finish(connection, result)
    }

    fn finish<T>(
        &mut self,
        connection: RemoteConnection,
        result: Result<T, ClientError>,
    ) -> Result<T, ClientError> {
        if matches!(
            result,
            Ok(_) | Err(ClientError::Rpc { .. } | ClientError::RequestTooLarge)
        ) {
            self.connection = Some(connection);
        }
        result
    }
}

struct RemoteConnection {
    socket: WebSocketStream<TlsStream<TcpStream>>,
    next_id: u64,
    budget: Option<usize>,
}

impl CatalogRpc for RemoteConnection {
    async fn catalog_call<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<T, ClientError> {
        let id = self.next_id;
        self.next_id += 1;
        let frame = json!({
            "jsonrpc": JSON_RPC_VERSION, "id": id, "method": method, "params": params,
        })
        .to_string();
        if frame.len() as u64 > MAX_REQUEST_BYTES {
            return Err(ClientError::RequestTooLarge);
        }
        timeout(TIMEOUT, async {
            self.socket
                .send(Message::Text(frame.into()))
                .await
                .map_err(socket_error)?;
            while let Some(result) = self.socket.next().await {
                match result.map_err(socket_error)? {
                    Message::Text(reply) => {
                        if let Some(remaining) = &mut self.budget {
                            *remaining = remaining.checked_sub(reply.len()).ok_or(
                                ClientError::InvalidResponse(
                                    "remote catalog exceeds the traversal budget",
                                ),
                            )?;
                        }
                        return decode_response(id, reply.as_bytes());
                    }
                    Message::Ping(_) => self.socket.flush().await.map_err(socket_error)?,
                    Message::Pong(_) => {}
                    Message::Close(_) => return Err(ClientError::Disconnected),
                    _ => {
                        return Err(ClientError::InvalidResponse(
                            "expected a text WebSocket reply",
                        ));
                    }
                }
            }
            Err(ClientError::Disconnected)
        })
        .await
        .map_err(|_| ClientError::Timeout)?
    }
}

fn socket_error(error: Error) -> ClientError {
    match error {
        Error::Http(response) => ClientError::HttpStatus(response.status().as_u16()),
        error => ClientError::WebSocket(Box::new(error)),
    }
}

fn invalid_input(message: &'static str) -> ClientError {
    io::Error::new(io::ErrorKind::InvalidInput, message).into()
}
