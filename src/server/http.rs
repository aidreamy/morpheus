use std::{net::SocketAddr, time::Duration};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Path, State},
    http::{HeaderMap, StatusCode, header::AUTHORIZATION},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use subtle::ConstantTimeEq;
use tokio_stream::StreamExt;

use super::{
    Service,
    protocol::{ErrorCode, Failure, MAX_FRAME, Request},
};

#[derive(Clone)]
struct Http {
    service: Service,
    token: std::sync::Arc<str>,
    closing: tokio_util::sync::CancellationToken,
}

/// Listen privately behind the HTTPS reverse proxy.
pub async fn serve_http(service: Service, addr: SocketAddr, token: String) -> Result<(), String> {
    if !addr.ip().is_loopback() {
        return Err("The HTTP backend must listen on loopback behind an HTTPS proxy".into());
    }
    if token.len() < 24 || token.chars().any(char::is_whitespace) {
        return Err(
            "MORPHEUS_STATION_TOKEN requires a secret of at least 24 characters without spaces"
                .into(),
        );
    }
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|error| error.to_string())?;
    let closing = tokio_util::sync::CancellationToken::new();
    let state = Http {
        service: service.clone(),
        token: token.into(),
        closing: closing.clone(),
    };
    let router = Router::new()
        .route("/readyz", get(|| async { StatusCode::NO_CONTENT }))
        .route("/v1/rpc", post(rpc))
        .route("/v1/sessions/{session}/turns/{turn}/events", get(events))
        .layer(DefaultBodyLimit::max(MAX_FRAME))
        .with_state(state);
    eprintln!(
        "Station HTTP backend listening on {}",
        listener.local_addr().map_err(|error| error.to_string())?
    );
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            closing.cancel();
            service.shutdown().await;
        })
        .await
        .map_err(|error| error.to_string())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        if let Ok(mut term) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! {
                _ = term.recv() => {},
                _ = tokio::signal::ctrl_c() => {},
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

fn authenticate(http: &Http, headers: &HeaderMap) -> Result<(), HttpError> {
    let token = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default();
    if token.as_bytes().ct_eq(http.token.as_bytes()).into() {
        Ok(())
    } else {
        Err(HttpError(Failure {
            code: ErrorCode::Unauthorized,
            message: "Invalid Station credential".into(),
        }))
    }
}

async fn rpc(
    State(http): State<Http>,
    request: axum::extract::Request,
) -> Result<Json<super::protocol::Response>, HttpError> {
    authenticate(&http, request.headers())?;
    if http.closing.is_cancelled() {
        return Err(HttpError(Failure {
            code: ErrorCode::Unavailable,
            message: "Station is shutting down".into(),
        }));
    }
    let Json(request) = Json::<Request>::from_request(request, &http)
        .await
        .map_err(|error| {
            HttpError(Failure {
                code: ErrorCode::Invalid,
                message: error.body_text(),
            })
        })?;
    http.service
        .request(request)
        .await
        .map(Json)
        .map_err(HttpError)
}

async fn events(
    State(http): State<Http>,
    Path((session, turn)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, HttpError> {
    authenticate(&http, &headers)?;
    let cursor = headers
        .get("last-event-id")
        .map(|value| {
            value
                .to_str()
                .ok()
                .and_then(|value| value.parse().ok())
                .ok_or_else(|| {
                    HttpError(Failure {
                        code: ErrorCode::Invalid,
                        message: "Invalid event cursor".into(),
                    })
                })
        })
        .transpose()?
        .unwrap_or_default();
    let turn = http.service.turn(&session, &turn).map_err(HttpError)?;
    let stream = turn.subscribe(cursor, http.closing).map(|update| {
        Event::default()
            .id(update.sequence.to_string())
            .json_data(update)
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(10))))
}

struct HttpError(Failure);

impl IntoResponse for HttpError {
    fn into_response(self) -> Response {
        let status = match self.0.code {
            ErrorCode::Invalid => StatusCode::BAD_REQUEST,
            ErrorCode::Unauthorized => StatusCode::UNAUTHORIZED,
            ErrorCode::NotFound => StatusCode::NOT_FOUND,
            ErrorCode::Conflict => StatusCode::CONFLICT,
            ErrorCode::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        };
        (status, Json(self.0)).into_response()
    }
}
