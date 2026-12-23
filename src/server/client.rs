//! HTTPS Station client shared by the desktop interfaces and WhatsApp.

use std::{sync::LazyLock, time::Duration};

use morpheus_sdk::sse::{self, FrameBuffer};
use reqwest::{Client, Response as HttpResponse};
use url::Url;

use crate::{
    session::store::SessionSummary,
    station::{self, Station},
};

use super::protocol::{
    Event, Failure, Request, Response, Snapshot, Start, Status, Update, VERSION,
};

static HTTPS: LazyLock<Result<Client, String>> = LazyLock::new(|| {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .https_only(true)
        .connect_timeout(Duration::from_secs(8))
        .build()
        .map_err(|error| error.to_string())
});

#[derive(Clone)]
pub struct Remote {
    id: String,
    name: String,
    url: Url,
    token: reqwest::header::HeaderValue,
    http: Client,
}

impl Remote {
    pub async fn connect(id: &str) -> Result<Self, String> {
        let stations = station::configured()?;
        let entry = stations
            .get(id)
            .ok_or_else(|| format!("Station '{id}' is no longer configured"))?;
        Self::connect_to(id, entry).await
    }

    pub async fn connect_to(id: &str, entry: &Station) -> Result<Self, String> {
        let token = std::env::var(&entry.token_env)
            .map_err(|_| format!("Station '{}': set {}", entry.name, entry.token_env))?;
        let mut token = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| format!("Station '{}': invalid bearer credential", entry.name))?;
        token.set_sensitive(true);
        let mut url = entry.url.clone();
        if !url.path().ends_with('/') {
            url.set_path(&format!("{}/", url.path()));
        }
        let remote = Self {
            id: id.into(),
            name: entry.name.clone(),
            url,
            token,
            http: (*HTTPS).clone()?,
        };
        match remote.request(Request::Initialize).await? {
            Response::Initialized { station, version } if station == id && version == VERSION => {
                Ok(remote)
            }
            Response::Initialized { station, version } => Err(format!(
                "Expected Station '{id}' protocol {VERSION}, received '{station}' protocol {version}"
            )),
            _ => Err(remote.error("unexpected initialization response")),
        }
    }

    fn error(&self, error: impl std::fmt::Display) -> String {
        format!("Station '{}': {error}", self.name)
    }

    pub async fn request(&self, request: Request) -> Result<Response, String> {
        self.rpc(&request).await.map_err(RpcError::message)
    }

    pub async fn start(&self, start: Start) -> Result<(), String> {
        let turn = start.turn.clone();
        let request = Request::Start(start);
        // The host deduplicates an identical request by turn ID. Retry only
        // when transport failure leaves the result of admission unknown.
        let response = match self.rpc(&request).await {
            Err(RpcError::Transport(_)) => self.rpc(&request).await,
            result => result,
        }
        .map_err(RpcError::message)?;
        match response {
            Response::Started { turn: accepted } if accepted == turn => Ok(()),
            _ => Err(self.error("unexpected turn response")),
        }
    }

    async fn rpc(&self, request: &Request) -> Result<Response, RpcError> {
        let address = self
            .url
            .join("v1/rpc")
            .map_err(|error| RpcError::Response(self.error(error)))?;
        let response = self
            .http
            .post(address)
            .header(reqwest::header::AUTHORIZATION, self.token.clone())
            .timeout(Duration::from_secs(25))
            .json(request)
            .send()
            .await
            .map_err(|error| {
                if error.is_builder() {
                    RpcError::Response(self.error(error))
                } else {
                    RpcError::Transport(self.error(error))
                }
            })?;
        self.check(response)
            .await
            .map_err(RpcError::Response)?
            .json()
            .await
            .map_err(|error| {
                if error.is_body() || error.is_timeout() {
                    RpcError::Transport(self.error(error))
                } else {
                    RpcError::Response(self.error(error))
                }
            })
    }

    async fn check(&self, response: HttpResponse) -> Result<HttpResponse, String> {
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let failure = response.json::<Failure>().await;
        Err(match failure {
            Ok(error) => self.error(error),
            Err(_) => self.error(format!("HTTP {status}")),
        })
    }

    async fn refresh_sessions(&self) -> Result<(), String> {
        let Response::Sessions(rows) = self.request(Request::List).await? else {
            return Err(self.error("unexpected session listing"));
        };
        self.save_index(rows, true).await
    }

    async fn save_index(&self, rows: Vec<SessionSummary>, replace: bool) -> Result<(), String> {
        let id = self.id.clone();
        tokio::task::spawn_blocking(move || station::update_index(&id, rows, replace))
            .await
            .map_err(|error| self.error(error))?
            .map_err(|error| self.error(error))
    }

    pub async fn read(&self, id: &str) -> Result<Snapshot, String> {
        let Response::Session(snapshot) =
            self.request(Request::Read { session: id.into() }).await?
        else {
            return Err(self.error("unexpected session response"));
        };
        let session = &snapshot.session;
        if session.id != id {
            return Err(self.error("unexpected session ID"));
        }
        let row = SessionSummary::from_session(session, String::new());
        if let Err(error) = self.save_index(vec![row], false).await {
            log::warn!("Could not update the Station index: {error}");
        }
        Ok(*snapshot)
    }

    async fn events(&self, session: &str, turn: &str, cursor: u64) -> Result<Events, String> {
        if !station::valid_id(session) || !station::valid_id(turn) {
            return Err(self.error("invalid session or turn ID"));
        }
        let address = self
            .url
            .join(&format!("v1/sessions/{session}/turns/{turn}/events"))
            .map_err(|error| self.error(error))?;
        let req = self
            .http
            .get(address)
            .header(reqwest::header::AUTHORIZATION, self.token.clone())
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .header("Last-Event-ID", cursor.to_string());
        let response = tokio::time::timeout(Duration::from_secs(15), req.send())
            .await
            .map_err(|error| self.error(error))?
            .map_err(|error| self.error(error))?;
        let response = self.check(response).await?;
        Ok(Events {
            response,
            frames: FrameBuffer::new(super::protocol::MAX_FRAME),
            station: self.clone(),
        })
    }
}

struct Events {
    response: HttpResponse,
    frames: FrameBuffer,
    station: Remote,
}

impl Events {
    async fn next(&mut self) -> Result<Option<Event>, String> {
        loop {
            if let Some(frame) = self
                .frames
                .next_frame()
                .map_err(|error| self.station.error(error))?
            {
                let text =
                    std::str::from_utf8(&frame).map_err(|error| self.station.error(error))?;
                let data = sse::data(text);
                if !data.is_empty() {
                    return serde_json::from_str(&data)
                        .map(Some)
                        .map_err(|error| self.station.error(error));
                }
                continue;
            }
            let chunk = tokio::time::timeout(Duration::from_secs(35), self.response.chunk())
                .await
                .map_err(|error| self.station.error(error))?
                .map_err(|error| self.station.error(error))?;
            let Some(chunk) = chunk else { return Ok(None) };
            self.frames.push(&chunk);
        }
    }
}

enum RpcError {
    Transport(String),
    Response(String),
}

impl RpcError {
    fn message(self) -> String {
        match self {
            Self::Transport(message) | Self::Response(message) => message,
        }
    }
}

pub enum Change {
    Snapshot(Box<Snapshot>),
    Update(super::protocol::Update),
}

impl Remote {
    /// Follow an admitted turn. The caller's view can go away independently.
    pub async fn follow(
        &self,
        session: &str,
        turn: &str,
        mut cursor: u64,
        out: &tokio::sync::mpsc::Sender<Change>,
    ) -> Result<(), String> {
        let mut consecutive_errors = 0;
        loop {
            let receive = async {
                let mut events = self.events(session, turn, cursor).await?;
                while let Some(event) = events.next().await? {
                    match event.update {
                        Update::Resync => {
                            let snapshot = self.read(session).await?;
                            cursor = snapshot.cursor;
                            consecutive_errors = 0;
                            if out
                                .send(Change::Snapshot(Box::new(snapshot)))
                                .await
                                .is_err()
                            {
                                return Ok(true);
                            }
                        }
                        Update::Finished(status) => {
                            let snapshot = self.read(session).await?;
                            if out.send(Change::Snapshot(Box::new(snapshot))).await.is_ok() {
                                let _ = out.send(Change::Update(Update::Finished(status))).await;
                            }
                            return Ok(true);
                        }
                        update if event.sequence > cursor => {
                            cursor = event.sequence;
                            consecutive_errors = 0;
                            if out.send(Change::Update(update)).await.is_err() {
                                return Ok(true);
                            }
                        }
                        _ => {}
                    }
                }
                Ok::<_, String>(false)
            };
            let result = tokio::select! {
                result = receive => result,
                _ = out.closed() => return Ok(()),
            };
            match result {
                Ok(true) => return Ok(()),
                Ok(false) | Err(_) if out.is_closed() => return Ok(()),
                _ => {}
            }
            if let Ok(snapshot) = self.read(session).await {
                let status = snapshot
                    .turn
                    .as_ref()
                    .filter(|active| active.id == turn)
                    .map_or(Status::Interrupted, |active| active.status.clone());
                cursor = snapshot.cursor;
                if out
                    .send(Change::Snapshot(Box::new(snapshot)))
                    .await
                    .is_err()
                {
                    return Ok(());
                }
                if status != Status::Running {
                    let _ = out.send(Change::Update(Update::Finished(status))).await;
                    return Ok(());
                }
            }
            consecutive_errors += 1;
            if consecutive_errors >= 3 {
                return Err(result
                    .err()
                    .unwrap_or_else(|| self.error("event stream terminated")));
            }
            tokio::time::sleep(Duration::from_millis(250 * (1 << consecutive_errors))).await;
        }
    }
}

pub async fn refresh_index() -> Vec<String> {
    let stations = match station::configured() {
        Ok(stations) => stations,
        Err(error) => return vec![error],
    };
    let mut requests = tokio::task::JoinSet::new();
    for (id, entry) in stations {
        requests.spawn(async move {
            Remote::connect_to(&id, &entry)
                .await?
                .refresh_sessions()
                .await
        });
    }
    let mut errors = Vec::new();
    while let Some(result) = requests.join_next().await {
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => errors.push(error),
            Err(error) => errors.push(error.to_string()),
        }
    }
    errors
}

/// Open or submit a remote session and follow any active turn.
pub async fn session(
    station: &str,
    id: &str,
    start: Option<Start>,
    out: &tokio::sync::mpsc::Sender<Change>,
) -> Result<(), String> {
    let remote = Remote::connect(station).await?;
    if let Some(start) = start {
        remote.start(start).await?;
    }
    let snapshot = remote.read(id).await?;
    let turn = snapshot.turn.clone();
    let cursor = snapshot.cursor;
    if out
        .send(Change::Snapshot(Box::new(snapshot)))
        .await
        .is_err()
    {
        return Ok(());
    }
    match turn {
        Some(turn) if turn.status == Status::Running => {
            remote.follow(id, &turn.id, cursor, out).await
        }
        Some(turn) if matches!(turn.status, Status::Interrupted | Status::Failed(_)) => {
            let _ = out
                .send(Change::Update(Update::Finished(turn.status)))
                .await;
            Ok(())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use super::*;
    use crate::server::protocol::ErrorCode;

    #[tokio::test]
    async fn explicit_start_rejection_is_not_retried() {
        let requests = Arc::new(AtomicUsize::new(0));
        let count = requests.clone();
        let router = axum::Router::new().route(
            "/v1/rpc",
            axum::routing::post(move || {
                let count = count.clone();
                async move {
                    count.fetch_add(1, Ordering::Relaxed);
                    (
                        axum::http::StatusCode::CONFLICT,
                        axum::Json(Failure {
                            code: ErrorCode::Conflict,
                            message: "A turn is already running".into(),
                        }),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let worker = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let remote = Remote {
            id: "test".into(),
            name: "Test".into(),
            url,
            token: reqwest::header::HeaderValue::from_static("Bearer fixture"),
            http: Client::new(),
        };
        let error = remote
            .start(Start {
                session: "session".into(),
                turn: "turn".into(),
                new: false,
                text: "test".into(),
                mode: None,
                images: Vec::new(),
                interactive: true,
            })
            .await
            .unwrap_err();

        assert!(error.contains("A turn is already running"), "{error}");
        assert_eq!(requests.load(Ordering::Relaxed), 1);
        worker.abort();
    }
}
