//! Upgrade authentication for the native RPC route.

use subtle::ConstantTimeEq;
use tokio_tungstenite::tungstenite::{
    handshake::server::{ErrorResponse, Request},
    http::{StatusCode, header},
};

/// Read the station token from the environment. Reject short or blank tokens.
pub(super) fn token_from_env() -> Result<String, &'static str> {
    std::env::var("MORPHEUS_STATION_TOKEN")
        .ok()
        .filter(|token| {
            token.len() >= 32
                && token.len() <= 512
                && token.bytes().all(|byte| byte.is_ascii_graphic())
        })
        .ok_or("MORPHEUS_STATION_TOKEN must contain 32–512 printable non-space ASCII bytes")
}

pub(super) fn authorize(request: &Request, token: &str) -> Result<(), Box<ErrorResponse>> {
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

fn reject(status: StatusCode) -> Box<ErrorResponse> {
    let mut response = ErrorResponse::new(None);
    *response.status_mut() = status;
    Box::new(response)
}
