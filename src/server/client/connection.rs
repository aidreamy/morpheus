//! The child process and its one-at-a-time JSON-RPC exchange.

use std::io;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;

use super::ClientError;
use crate::server::protocol::{JSON_RPC_VERSION, PROTOCOL_VERSION};
use crate::server::{MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES};
use crate::util::rpc_error::RpcError;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const EXIT_TIMEOUT: Duration = Duration::from_secs(12);

pub(crate) struct Connection {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    next_id: u64,
}

impl Connection {
    pub(crate) async fn shutdown(self) -> io::Result<()> {
        let Self {
            mut child,
            input,
            output,
            ..
        } = self;
        drop(input);
        drop(output);
        match timeout(EXIT_TIMEOUT, child.wait()).await {
            Ok(result) => {
                result?;
            }
            Err(_) => child.kill().await?,
        }
        Ok(())
    }

    pub(crate) async fn start(command: &mut Command) -> Result<Self, ClientError> {
        let mut child = command.spawn()?;
        let input = child.stdin.take().expect("piped app server stdin");
        let output = BufReader::new(child.stdout.take().expect("piped app server stdout"));
        let mut connection = Self {
            child,
            input,
            output,
            next_id: 1,
        };
        let result: Value = connection
            .call(
                "initialize",
                json!({ "protocol_version": PROTOCOL_VERSION }),
            )
            .await?;
        if result["protocol_version"].as_u64() != Some(u64::from(PROTOCOL_VERSION)) {
            return Err(ClientError::InvalidResponse("wrong protocol version"));
        }
        Ok(connection)
    }

    pub(crate) async fn call<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<T, ClientError> {
        timeout(REQUEST_TIMEOUT, self.exchange(method, params))
            .await
            .map_err(|_| ClientError::Timeout)?
    }

    async fn exchange<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<T, ClientError> {
        let id = self.next_id;
        self.next_id += 1;
        let mut request = json!({
            "jsonrpc": JSON_RPC_VERSION,
            "id": id,
            "method": method,
            "params": params,
        })
        .to_string()
        .into_bytes();
        request.push(b'\n');
        if request.len() as u64 > MAX_REQUEST_BYTES {
            return Err(ClientError::RequestTooLarge);
        }
        self.input.write_all(&request).await?;
        self.input.flush().await?;

        let mut response = Vec::new();
        let len = (&mut self.output)
            .take(MAX_RESPONSE_BYTES + 1)
            .read_until(b'\n', &mut response)
            .await?;
        if len == 0 || (response.last() != Some(&b'\n') && len as u64 <= MAX_RESPONSE_BYTES) {
            return Err(ClientError::Disconnected);
        }
        if len as u64 > MAX_RESPONSE_BYTES {
            return Err(ClientError::InvalidResponse(
                "response exceeds the STDIO size limit",
            ));
        }

        decode_response(id, &response)
    }
}

pub(crate) trait CatalogRpc {
    async fn catalog_call<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<T, ClientError>;
}

impl CatalogRpc for Connection {
    async fn catalog_call<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<T, ClientError> {
        self.call(method, params).await
    }
}

pub(crate) fn decode_response<T: DeserializeOwned>(
    id: u64,
    response: &[u8],
) -> Result<T, ClientError> {
    let mut response: Value = serde_json::from_slice(response)
        .map_err(|_| ClientError::InvalidResponse("malformed JSON"))?;
    if response["jsonrpc"].as_str() != Some(JSON_RPC_VERSION) || response["id"].as_u64() != Some(id)
    {
        return Err(ClientError::InvalidResponse(
            "unexpected version or request ID",
        ));
    }
    let object = response.as_object_mut().expect("validated response object");
    match (object.remove("result"), object.remove("error")) {
        (Some(result), None) => serde_json::from_value(result)
            .map_err(|_| ClientError::InvalidResponse("unexpected result")),
        (None, Some(error)) => {
            let error: RpcError = serde_json::from_value(error)
                .map_err(|_| ClientError::InvalidResponse("malformed error object"))?;
            Err(ClientError::Rpc {
                code: error.code,
                message: error.message,
            })
        }
        _ => Err(ClientError::InvalidResponse(
            "expected a result or an error",
        )),
    }
}
