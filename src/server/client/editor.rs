//! Write access for the local profiles: claims live with this connection.

use std::io;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::process::Command;

use super::connection::Connection;
use super::{ClientError, configure};
use crate::server::edit::SessionDraft;
use crate::server::history::{TranscriptCursor, TranscriptPage};
use crate::server::turn::{
    TurnAnswer, TurnEvents, TurnPermission, TurnStartResult,
};

/// A dedicated connection for edit claims. A failed or cancelled exchange
/// drops the child and ends its claims. Opening a new editor is explicit.
pub struct LocalEditor {
    connection: Option<Connection>,
}

impl LocalEditor {
    pub async fn connect(mut command: Command) -> Result<Self, ClientError> {
        configure(&mut command);
        let connection = Connection::start(&mut command).await?;
        Ok(Self {
            connection: Some(connection),
        })
    }

    pub async fn create(&mut self) -> Result<SessionDraft, ClientError> {
        self.call("session/edit_create", json!({})).await
    }

    pub async fn open(&mut self, id: &str) -> Result<(), ClientError> {
        self.call("session/edit_open", json!({ "session_id": id }))
            .await
    }

    pub async fn rename(&mut self, id: &str, title: &str) -> Result<(), ClientError> {
        self.call(
            "session/edit_rename",
            json!({ "session_id": id, "title": title }),
        )
        .await
    }

    pub async fn close(&mut self, id: &str) -> Result<(), ClientError> {
        self.call("session/edit_close", json!({ "session_id": id }))
            .await
    }

    pub async fn read_page(
        &mut self,
        id: &str,
        cursor: Option<&TranscriptCursor>,
    ) -> Result<TranscriptPage, ClientError> {
        self.call(
            "session/edit_read_page",
            json!({ "session_id": id, "cursor": cursor }),
        )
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
        request_id: u64,
        action: TurnPermission,
    ) -> Result<(), ClientError> {
        self.call(
            "session/turn_permission",
            json!({ "turn_id": turn_id, "request_id": request_id, "action": action }),
        )
        .await
    }

    pub async fn turn_answer(
        &mut self,
        turn_id: &str,
        request_id: u64,
        answer: TurnAnswer,
    ) -> Result<(), ClientError> {
        self.call(
            "session/turn_answer",
            json!({
                "turn_id": turn_id,
                "request_id": request_id,
                "answers": answer.answers,
                "error": answer.error
            }),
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

    pub async fn shutdown(mut self) -> io::Result<()> {
        if let Some(connection) = self.connection.take() {
            connection.shutdown().await?;
        }
        Ok(())
    }

    async fn call<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<T, ClientError> {
        let mut connection = self.connection.take().ok_or(ClientError::Disconnected)?;
        let result = connection.call(method, params).await;
        if matches!(
            result,
            Ok(_) | Err(ClientError::Rpc { .. } | ClientError::RequestTooLarge)
        ) {
            self.connection = Some(connection);
        }
        result
    }
}
