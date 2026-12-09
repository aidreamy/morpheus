//! GitHub App Device Flow. The application registration controls repository permissions.

use std::{fs::File, future::Future, sync::OnceLock, time::Duration};

use chrono::Utc;
use reqwest::{Client, Url, redirect, retry};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use thiserror::Error;
use tokio::time::{Instant, sleep, timeout_at};

use super::GitHubClient;

const DEVICE_URL: &str = "https://github.com/login/device/code";
const TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
pub const VERIFICATION_URL: &str = "https://github.com/login/device";
const BUILD_CLIENT_ID: Option<&str> = option_env!("MORPHEUS_GITHUB_CLIENT_ID");
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(5);
const MAX_RESPONSE_BYTES: usize = 64 * 1024;
static OAUTH_TRANSPORT: OnceLock<Option<Client>> = OnceLock::new();

#[derive(Debug, Error)]
pub enum OAuthError {
    #[error("GitHub sign-in was cancelled.")]
    Cancelled,
    #[error("GitHub sign-in is unavailable in this build.")]
    UnavailableInBuild,
    #[error("GitHub could not be reached. Check your connection and try again.")]
    Connection,
    #[error("GitHub sign-in is temporarily unavailable. Try again.")]
    Unavailable,
    #[error("GitHub returned an invalid sign-in response.")]
    InvalidResponse,
    #[error("The GitHub account could not be verified.")]
    UnverifiedAccount,
    #[error("The GitHub sign-in code expired. Start sign-in again.")]
    Expired,
    #[error("Connect your GitHub account again.")]
    Reconnect,
    #[error("The GitHub session could not be accessed in the OS keyring.")]
    Keyring,
    #[error("The GitHub session is busy or its lock could not be opened. Try again.")]
    SessionLock,
    #[error("{error}")]
    Provider {
        error: ProviderError,
        interval: Option<u64>,
    },
}

#[derive(Debug, Deserialize, Error)]
#[serde(rename_all = "snake_case")]
pub enum ProviderError {
    #[error("GitHub is waiting for authorization.")]
    AuthorizationPending,
    #[error("GitHub requested a longer polling interval.")]
    SlowDown,
    #[serde(alias = "token_expired")]
    #[error("The GitHub sign-in code expired. Start sign-in again.")]
    ExpiredToken,
    #[error("GitHub sign-in was denied.")]
    AccessDenied,
    #[error("Enable Device Flow in the GitHub App settings and try again.")]
    DeviceFlowDisabled,
    #[error("GitHub did not recognize this app's client ID.")]
    IncorrectClientCredentials,
    #[serde(other)]
    #[error("GitHub could not authorize this request.")]
    Rejected,
}

pub struct DeviceAuthorization {
    client_id: String,
    http: Client,
    token_url: Url,
    response: DeviceResponse,
    deadline: Instant,
}

#[derive(Deserialize)]
struct DeviceResponse {
    device_code: String,
    user_code: String,
    expires_in: u64,
    interval: Option<u64>,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: String,
    token_type: String,
    expires_in: u32,
    refresh_token_expires_in: u32,
}

#[derive(Deserialize, Serialize)]
struct Session {
    access_token: String,
    access_expires_at: i64,
    refresh_token: Option<String>,
    refresh_expires_at: i64,
}

impl TokenResponse {
    fn into_session(self, issued_at: i64) -> Result<Session, OAuthError> {
        if !self.token_type.eq_ignore_ascii_case("bearer")
            || !valid_credential(&self.access_token)
            || !valid_credential(&self.refresh_token)
            || self.expires_in == 0
            || self.refresh_token_expires_in == 0
        {
            return Err(OAuthError::InvalidResponse);
        }
        Ok(Session {
            access_token: self.access_token,
            access_expires_at: issued_at + i64::from(self.expires_in),
            refresh_token: Some(self.refresh_token),
            refresh_expires_at: issued_at + i64::from(self.refresh_token_expires_in),
        })
    }
}

fn valid_credential(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_graphic())
}

/// Initialize GitHub App sign-in before loading any checkout `.env`.
pub fn capture_launch_configuration() {
    if sign_in_available() {
        // Reqwest reads proxy and certificate configuration when the clients are built.
        let _ = http_client();
        let _ = GitHubClient::live_transport();
    }
}

pub fn sign_in_available() -> bool {
    configured_client_id().is_some()
}

fn configured_client_id() -> Option<&'static str> {
    valid_client_id(BUILD_CLIENT_ID?)
}

fn valid_client_id(value: &str) -> Option<&str> {
    (value.bytes().any(|b| b.is_ascii_alphabetic())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.'))
    .then_some(value)
}

fn http_client() -> Result<Client, OAuthError> {
    OAUTH_TRANSPORT
        .get_or_init(|| {
            Client::builder()
                .user_agent(concat!("morpheus/", env!("CARGO_PKG_VERSION")))
                .https_only(true)
                .redirect(redirect::Policy::none())
                .retry(retry::never())
                .connect_timeout(DEFAULT_POLL_INTERVAL)
                .timeout(REQUEST_TIMEOUT)
                .build()
                .ok()
        })
        .clone()
        .ok_or(OAuthError::Unavailable)
}

fn transport_error(error: reqwest::Error) -> OAuthError {
    if error.is_connect() {
        OAuthError::Connection
    } else {
        OAuthError::Unavailable
    }
}

async fn exchange<T: DeserializeOwned>(
    http: &Client,
    url: &Url,
    form: &[(&str, &str)],
) -> Result<T, OAuthError> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Reply<T> {
        Error {
            error: ProviderError,
            interval: Option<u64>,
        },
        Success(T),
    }

    let mut response = http
        .post(url.clone())
        .header(reqwest::header::ACCEPT, "application/json")
        .form(form)
        .send()
        .await
        .map_err(transport_error)?;
    let status = response.status();
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
        if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
            return Err(OAuthError::InvalidResponse);
        }
        body.extend_from_slice(&chunk);
    }
    // GitHub reports pending authorization and other protocol errors in HTTP 200 bodies.
    match serde_json::from_slice(&body) {
        Ok(Reply::Error { error, interval }) => Err(OAuthError::Provider { error, interval }),
        Ok(Reply::Success(value)) if status.is_success() => Ok(value),
        _ if status.is_success() => Err(OAuthError::InvalidResponse),
        _ => Err(OAuthError::Unavailable),
    }
}

impl DeviceAuthorization {
    pub async fn begin() -> Result<Self, OAuthError> {
        let client_id = configured_client_id().ok_or(OAuthError::UnavailableInBuild)?;
        Self::start(
            http_client()?,
            Url::parse(DEVICE_URL).expect("fixed GitHub device endpoint"),
            Url::parse(TOKEN_URL).expect("fixed GitHub token endpoint"),
            client_id.to_owned(),
        )
        .await
    }

    async fn start(
        http: Client,
        device_url: Url,
        token_url: Url,
        client_id: String,
    ) -> Result<Self, OAuthError> {
        let started = Instant::now();
        let response: DeviceResponse = exchange(
            &http,
            &device_url,
            &[("client_id", &client_id), ("scope", "offline_access")],
        )
        .await?;
        let deadline = started
            .checked_add(Duration::from_secs(response.expires_in))
            .ok_or(OAuthError::InvalidResponse)?;
        if deadline <= Instant::now() {
            return Err(OAuthError::Expired);
        }
        if !valid_credential(&response.device_code) || !valid_credential(&response.user_code) {
            return Err(OAuthError::InvalidResponse);
        }
        Ok(Self {
            client_id,
            http,
            token_url,
            response,
            deadline,
        })
    }

    pub fn user_code(&self) -> &str {
        &self.response.user_code
    }

    pub async fn authorize(self) -> Result<(), OAuthError> {
        self.authorize_until(std::future::pending()).await
    }

    pub async fn authorize_until(self, cancel: impl Future<Output = ()>) -> Result<(), OAuthError> {
        let (session, _lock) = tokio::select! {
            biased;
            () = cancel => return Err(OAuthError::Cancelled),
            prepared = async {
                let session = self.poll().await?;
                let client = GitHubClient::new(Some(&session.access_token))
                    .map_err(|_| OAuthError::UnverifiedAccount)?;
                if !matches!(client.authenticated_user_id().await, Ok(Some(_))) {
                    return Err(OAuthError::UnverifiedAccount);
                }
                let lock = session_lock().await?;
                Ok((session, lock))
            } => prepared?,
        };
        // Once the keyring write begins, keep the lock until it finishes.
        save_session(&self.client_id, &session).await
    }

    async fn poll(&self) -> Result<Session, OAuthError> {
        let mut interval = self
            .response
            .interval
            .map(Duration::from_secs)
            .unwrap_or(DEFAULT_POLL_INTERVAL)
            .max(Duration::from_secs(1));
        let form = [
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ("device_code", &self.response.device_code),
            ("client_id", &self.client_id),
        ];
        timeout_at(self.deadline, async {
            loop {
                sleep(interval).await;
                let now = Utc::now().timestamp();
                match exchange::<TokenResponse>(&self.http, &self.token_url, &form).await {
                    Ok(tokens) => return tokens.into_session(now),
                    Err(OAuthError::Provider {
                        error: ProviderError::AuthorizationPending,
                        ..
                    }) => {}
                    Err(OAuthError::Provider {
                        error: ProviderError::SlowDown,
                        interval: reported,
                    }) => {
                        interval = interval
                            .saturating_add(DEFAULT_POLL_INTERVAL)
                            .max(Duration::from_secs(reported.unwrap_or_default()));
                    }
                    Err(OAuthError::Connection | OAuthError::Unavailable) => {
                        interval = interval.saturating_mul(2);
                    }
                    Err(error) => return Err(error),
                }
            }
        })
        .await
        .map_err(|_| OAuthError::Expired)?
    }
}

fn entry(client_id: &str) -> keyring::Result<keyring::Entry> {
    keyring::Entry::new(crate::KEYRING_SERVICE, &format!("GITHUB_OAUTH:{client_id}"))
}

fn load_session(client_id: &str) -> Result<Option<Session>, OAuthError> {
    match entry(client_id).and_then(|entry| entry.get_password()) {
        Ok(value) => serde_json::from_str(&value)
            .map(Some)
            .map_err(|_| OAuthError::Reconnect),
        Err(keyring::Error::NoEntry | keyring::Error::NoDefaultStore) => Ok(None),
        Err(_) => Err(OAuthError::Keyring),
    }
}

fn save_session(
    client_id: &str,
    session: &Session,
) -> impl Future<Output = Result<(), OAuthError>> + Send + use<> {
    let value = serde_json::to_string(session).map_err(|_| OAuthError::Keyring);
    let client_id = client_id.to_owned();
    keyring_task(move || {
        let value = value?;
        entry(&client_id)
            .and_then(|entry| entry.set_password(&value))
            .map_err(|_| OAuthError::Keyring)
    })
}

async fn keyring_task<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, OAuthError> + Send + 'static,
) -> Result<T, OAuthError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| OAuthError::Keyring)?
}

async fn session_lock() -> Result<File, OAuthError> {
    // The keyring is shared by processes even when a process overrides its config directory.
    let project =
        directories::ProjectDirs::from("", "", "morpheus").ok_or(OAuthError::SessionLock)?;
    let dir = project.config_dir();
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|_| OAuthError::SessionLock)?;
    let file = tokio::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("github-oauth.lock"))
        .await
        .map_err(|_| OAuthError::SessionLock)?
        .into_std()
        .await;
    timeout_at(Instant::now() + REQUEST_TIMEOUT, async {
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(std::fs::TryLockError::WouldBlock) => sleep(Duration::from_millis(100)).await,
                Err(std::fs::TryLockError::Error(_)) => return Err(OAuthError::SessionLock),
            }
        }
    })
    .await
    .map_err(|_| OAuthError::SessionLock)?
}

pub async fn has_session() -> Result<bool, OAuthError> {
    let client_id = configured_client_id().ok_or(OAuthError::UnavailableInBuild)?;
    keyring_task(
        move || match entry(client_id).and_then(|entry| entry.get_password()) {
            Ok(_) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(_) => Err(OAuthError::Keyring),
        },
    )
    .await
}

pub async fn disconnect() -> Result<(), OAuthError> {
    let client_id = configured_client_id().ok_or(OAuthError::UnavailableInBuild)?;
    let _lock = session_lock().await?;
    keyring_task(
        move || match entry(client_id).and_then(|entry| entry.delete_credential()) {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(OAuthError::Keyring),
        },
    )
    .await
}

pub async fn access_token() -> Result<Option<String>, OAuthError> {
    let Some(client_id) = configured_client_id() else {
        return Ok(None);
    };
    let Some(session) = keyring_task(move || load_session(client_id)).await? else {
        return Ok(None);
    };
    if session.access_expires_at > Utc::now().timestamp() {
        return Ok(Some(session.access_token));
    }
    // A dashboard request can be cancelled or superseded. Once a refresh starts it must finish
    // saving the rotated credentials even when the dashboard no longer needs the response.
    tokio::spawn(renew_session(client_id))
        .await
        .map_err(|_| OAuthError::Unavailable)?
}

async fn renew_session(client_id: &'static str) -> Result<Option<String>, OAuthError> {
    let _lock = session_lock().await?;
    let Some(session) = keyring_task(move || load_session(client_id)).await? else {
        return Ok(None);
    };
    if session.access_expires_at > Utc::now().timestamp() {
        return Ok(Some(session.access_token));
    }
    let http = http_client()?;
    let token_url = Url::parse(TOKEN_URL).expect("fixed GitHub token endpoint");
    rotate_session(session, &http, &token_url, client_id, |session| {
        save_session(client_id, session)
    })
    .await
    .map(Some)
}

async fn rotate_session<Write>(
    mut session: Session,
    http: &Client,
    token_url: &Url,
    client_id: &str,
    mut persist: impl FnMut(&Session) -> Write,
) -> Result<String, OAuthError>
where
    Write: Future<Output = Result<(), OAuthError>>,
{
    let now = Utc::now().timestamp();
    if session.refresh_expires_at <= now {
        return Err(OAuthError::Reconnect);
    }
    let Some(refresh_token) = session.refresh_token.take() else {
        return Err(OAuthError::Reconnect);
    };
    // The server can rotate a refresh token even if we never see the response. Persist its
    // consumption first so a crash or lost response cannot lead to replay on the next launch.
    persist(&session).await?;
    let form = [
        ("grant_type", "refresh_token"),
        ("client_id", client_id),
        ("refresh_token", &refresh_token),
    ];
    let response: TokenResponse = match exchange(http, token_url, &form).await {
        Ok(response) => response,
        Err(OAuthError::Connection) => {
            // No connection was established, so GitHub could not consume the token.
            session.refresh_token = Some(refresh_token);
            persist(&session).await?;
            return Err(OAuthError::Connection);
        }
        Err(_) => return Err(OAuthError::Reconnect),
    };
    let renewed = response
        .into_session(now)
        .map_err(|_| OAuthError::Reconnect)?;
    persist(&renewed).await?;
    Ok(renewed.access_token)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::github::test_support::{Reply, serve, serve_with_quiet_period};

    #[test]
    fn build_client_id_accepts_github_app_identifiers() {
        assert_eq!(valid_client_id("Iv1.ab123"), Some("Iv1.ab123"));
        assert_eq!(valid_client_id("Iv23ab123"), Some("Iv23ab123"));
        for invalid in ["", " ", "123456", "Iv1.ab 123", "Iv1.ab&scope=repo"] {
            assert_eq!(valid_client_id(invalid), None);
        }
    }

    fn device_reply(lifetime: u64) -> Reply {
        Reply::json(json!({
            "device_code": "device-secret",
            "user_code": "ABCD-EFGH",
            "verification_uri": "https://invalid.example/login",
            "expires_in": lifetime,
            "interval": 1,
        }))
    }

    fn token_reply() -> Reply {
        Reply::json(json!({
            "access_token": "ghu_test",
            "refresh_token": "ghr_test",
            "token_type": "bearer",
            "expires_in": 28_800,
            "refresh_token_expires_in": 15_897_600,
            "scope": "",
        }))
    }

    async fn begin_at(address: std::net::SocketAddr) -> Result<DeviceAuthorization, OAuthError> {
        let base = Url::parse(&format!("http://{address}")).unwrap();
        DeviceAuthorization::start(
            Client::new(),
            base.join("/login/device/code").unwrap(),
            base.join("/login/oauth/access_token").unwrap(),
            "Iv1.test".into(),
        )
        .await
    }

    #[tokio::test]
    async fn a_cancelled_device_flow_does_not_poll_or_store_credentials() {
        let (address, server) =
            serve_with_quiet_period(vec![device_reply(10)], Duration::from_millis(150)).await;
        let authorization = begin_at(address).await.unwrap();
        assert!(matches!(
            authorization.authorize_until(std::future::ready(())).await,
            Err(OAuthError::Cancelled),
        ));
        assert_eq!(server.await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn an_http_200_pending_response_keeps_polling_until_authorized() {
        let (address, server) = serve(vec![
            device_reply(10),
            Reply::json(json!({"error": "authorization_pending"})),
            token_reply(),
        ])
        .await;
        let auth = begin_at(address).await.unwrap();
        assert_eq!(auth.user_code(), "ABCD-EFGH");
        let session = auth.poll().await.unwrap();
        assert_eq!(session.access_token, "ghu_test");
        assert_eq!(session.refresh_token.as_deref(), Some("ghr_test"));
        assert!(session.access_expires_at > Utc::now().timestamp());
        let requests = server.await.unwrap();
        assert!(requests[0].header.starts_with("POST /login/device/code "));
        assert_eq!(requests[0].body, b"client_id=Iv1.test&scope=offline_access");
        for request in &requests[1..] {
            assert!(
                request
                    .header
                    .starts_with("POST /login/oauth/access_token ")
            );
            let fields = url::form_urlencoded::parse(&request.body)
                .collect::<std::collections::HashMap<_, _>>();
            assert_eq!(fields["client_id"], "Iv1.test");
            assert_eq!(fields["device_code"], "device-secret");
            assert_eq!(
                fields["grant_type"],
                "urn:ietf:params:oauth:grant-type:device_code"
            );
            assert_eq!(fields.len(), 3);
        }
    }

    #[tokio::test]
    async fn slowdown_does_not_poll_again_after_the_device_code_deadline() {
        let (address, server) = serve_with_quiet_period(
            vec![
                device_reply(8),
                Reply::json(json!({"error": "slow_down", "interval": 30})),
            ],
            Duration::from_secs(8),
        )
        .await;
        let auth = begin_at(address).await.unwrap();
        assert!(matches!(auth.poll().await, Err(OAuthError::Expired)));
        assert_eq!(server.await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn authorization_denied_is_terminal_and_does_not_expose_the_provider_message() {
        let (address, server) = serve(vec![
            device_reply(10),
            Reply::json(json!({"error": "access_denied", "error_description": "device-secret"})),
        ])
        .await;
        let auth = begin_at(address).await.unwrap();
        let Err(error) = auth.poll().await else {
            panic!("denied authorization must fail")
        };
        assert!(matches!(
            error,
            OAuthError::Provider {
                error: ProviderError::AccessDenied,
                ..
            }
        ));
        assert!(!error.to_string().contains("device-secret"));
        assert_eq!(server.await.unwrap().len(), 2);
    }

    fn expired_session() -> Session {
        let now = Utc::now().timestamp();
        Session {
            access_token: "ghu_old".into(),
            access_expires_at: now - 10,
            refresh_token: Some("ghr_old".into()),
            refresh_expires_at: now + 600,
        }
    }

    #[tokio::test]
    async fn refresh_marks_the_old_token_consumed_and_persists_the_rotated_pair() {
        let (address, server) = serve(vec![token_reply()]).await;
        let endpoint = Url::parse(&format!("http://{address}/token")).unwrap();
        let mut saved = Vec::new();
        let access = rotate_session(
            expired_session(),
            &Client::new(),
            &endpoint,
            "Iv1.test",
            |session| {
                saved.push((session.access_token.clone(), session.refresh_token.clone()));
                std::future::ready(Ok(()))
            },
        )
        .await
        .unwrap();
        assert_eq!(access, "ghu_test");
        assert_eq!(
            saved,
            [
                ("ghu_old".into(), None),
                ("ghu_test".into(), Some("ghr_test".into()))
            ]
        );
        let requests = server.await.unwrap();
        assert_eq!(
            requests[0].body,
            b"grant_type=refresh_token&client_id=Iv1.test&refresh_token=ghr_old"
        );
    }

    #[tokio::test]
    async fn refresh_preserves_a_token_only_when_the_request_could_not_connect() {
        let (address, server) = serve(vec![Reply {
            status: "503 Service Unavailable",
            headers: String::new(),
            body: String::new(),
        }])
        .await;
        let endpoint = Url::parse(&format!("http://{address}/token")).unwrap();
        let mut saved = Vec::new();
        let client = Client::builder().no_proxy().build().unwrap();

        let ambiguous = rotate_session(
            expired_session(),
            &client,
            &endpoint,
            "Iv1.test",
            |session| {
                saved.push(session.refresh_token.clone());
                std::future::ready(Ok(()))
            },
        )
        .await;
        assert!(matches!(ambiguous, Err(OAuthError::Reconnect)));
        assert_eq!(saved, [None]);
        assert_eq!(server.await.unwrap().len(), 1);

        let closed = Url::parse("http://127.0.0.1:0/token").unwrap();
        let offline = rotate_session(expired_session(), &client, &closed, "Iv1.test", |session| {
            saved.push(session.refresh_token.clone());
            std::future::ready(Ok(()))
        })
        .await;
        assert!(matches!(offline, Err(OAuthError::Connection)));
        assert_eq!(saved, [None, None, Some("ghr_old".into())]);
    }
}
