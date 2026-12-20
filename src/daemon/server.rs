//! Shared server runtime for every daemon: socket bind under the activation
//! lock, accept loop, connection threads, handshake, client liveness, idle
//! shutdown, drain and the engine-slot wait.
//!
//! Each daemon implements [`DaemonService`] with its protocol constants and
//! its functional methods; the lifecycle stays here. `hello`, `health` and
//! `shutdown` are routed here so every daemon behaves the same on the wire.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::activation::{self, ActivationLock};
use super::ipc::{self, Message, RpcError};
use super::protocol::{
    HelloParams, HelloResult, ShutdownResult,
    method::{HEALTH, HELLO, SHUTDOWN},
};
use super::transport::Listener;

/// The daemon's version, from the crate itself.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Idle shutdown default (the backstop for a daemon whose clients never
/// greeted): long enough that a working session never bounces the daemon,
/// short enough that an abandoned one does not linger. A daemon whose
/// greeted clients all exited does not wait for this - see
/// [`DaemonServer::clients_gone`].
pub(crate) const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// Per-daemon protocol facts and functional methods. Everything shared by all
/// daemons lives in [`DaemonServer`].
pub(crate) trait DaemonService: Send + Sync + 'static {
    /// The daemon's name - socket stem, activation key and `hello` identity.
    const NAME: &'static str;
    /// Protocol version replied by `hello`.
    const PROTOCOL: u32;
    /// Log prefix, e.g. `"tts daemon"`.
    const LOG_NAME: &'static str;
    /// Application code for a missing or incompatible handshake.
    const HANDSHAKE_CODE: i32;
    /// Application code for a functional call while draining.
    const DRAINING_CODE: i32;
    /// Per-connection read/write socket budget.
    const CONNECTION_BUDGET: Duration;

    /// Route a functional method. `None` answers `METHOD_NOT_FOUND`.
    fn dispatch(&self, method: &str, id: Value, params: Option<Value>) -> Option<Message>;

    /// Answer `health`; the lifecycle supplies the daemon uptime.
    fn health(&self, id: Value, uptime_secs: u64) -> Message;
}

/// One bound daemon socket plus its activation lock. Dropping the value
/// releases both; the lock must stay alive for the daemon's lifetime.
pub(crate) struct Bound {
    pub(crate) listener: Listener,
    pub(crate) path: PathBuf,
    pub(crate) _lock: Option<std::fs::File>,
}

/// Acquire the activation lock and bind `name`'s socket.
///
/// `Ok(None)` means a live daemon already owns the path: the spawning process
/// lost the activation race and exits with status 0. `Err` is a real bind
/// failure; the message already names the binary and the path.
pub(crate) fn bind(name: &'static str, binary: &str) -> Result<Option<Bound>, String> {
    let lock = match activation::acquire_activation_lock(name) {
        ActivationLock::Contended => return Ok(None),
        ActivationLock::Held(file) => file,
    };
    let path = activation::socket_path(name);
    std::fs::create_dir_all(path.parent().unwrap_or(&path)).ok();
    let listener = match ipc::bind(&path) {
        Ok(listener) => listener,
        // Under the lock this means a stale socket whose connect-probe raced
        // us - the loser is about to bind; treat as contended (winner serves).
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => return Ok(None),
        Err(e) => return Err(format!("{binary}: cannot bind {}: {e}", path.display())),
    };
    Ok(Some(Bound {
        listener,
        path,
        _lock: lock,
    }))
}

/// Idle timeout from `var`, falling back to [`DEFAULT_IDLE_TIMEOUT`].
pub(crate) fn idle_timeout(var: &str) -> Duration {
    std::env::var(var)
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_IDLE_TIMEOUT)
}

/// Poll for a mutex slot (the engine / inference slot) within `window`.
/// `None` means the wait expired or the mutex was poisoned.
pub(crate) fn acquire_lock<T>(slot: &Mutex<T>, window: Duration) -> Option<MutexGuard<'_, T>> {
    let deadline = Instant::now() + window;
    loop {
        match slot.try_lock() {
            Ok(guard) => return Some(guard),
            Err(std::sync::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(std::sync::TryLockError::Poisoned(_)) => return None,
        }
    }
}

/// The daemon server: protocol lifecycle around a [`DaemonService`].
pub(crate) struct DaemonServer<S> {
    service: S,
    /// The processes that greeted this daemon. Once none is alive the daemon
    /// exits, so closing an app does not leave a resident process holding the
    /// `.exe`.
    clients: Mutex<HashSet<u32>>,
    /// Shared drain flag: once set, the accept loop winds down.
    draining: AtomicBool,
    started: Instant,
    /// Millis since `started` of the last served request - makes an open
    /// connection with traffic count as activity for the idle check.
    last_request_millis: AtomicU64,
}

impl<S: DaemonService> DaemonServer<S> {
    pub(crate) fn new(service: S) -> Self {
        Self {
            service,
            clients: Mutex::new(HashSet::new()),
            draining: AtomicBool::new(false),
            started: Instant::now(),
            last_request_millis: AtomicU64::new(0),
        }
    }

    /// Serve until the listener errors, the idle budget is exceeded, or
    /// `shutdown` drains the server; then join in-flight connections.
    pub(crate) fn serve(self: Arc<Self>, listener: Listener, idle_timeout: Duration) {
        listener
            .set_nonblocking(true)
            .expect("listener nonblocking");
        let mut last_activity = Instant::now();
        let mut connections = Vec::new();

        loop {
            match listener.accept() {
                Ok((stream, _addr)) => {
                    last_activity = Instant::now();
                    let server = Arc::clone(&self);
                    connections.push(std::thread::spawn(move || {
                        stream.set_nonblocking(false).ok();
                        stream
                            .set_read_timeout(Some(S::CONNECTION_BUDGET))
                            .ok();
                        stream
                            .set_write_timeout(Some(S::CONNECTION_BUDGET))
                            .ok();
                        let mut handshaken = false;
                        if let Err(e) = ipc::serve_connection(stream, &mut handshaken, |state, request| {
                            server.handle(request, state)
                        }) {
                            log::debug!("{}: connection ended: {e}", S::LOG_NAME);
                        }
                    }));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    connections.retain(|handle| !handle.is_finished());
                    if self.clients_gone() {
                        log::info!("{}: every client exited, exiting", S::LOG_NAME);
                        break;
                    }
                    if self.idle_for(last_activity) >= idle_timeout {
                        log::info!(
                            "{}: idle for {idle_timeout:?}, exiting",
                            S::LOG_NAME
                        );
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
                // Transient accept failures (EMFILE under fd pressure) must
                // not kill the daemon; clients reconnect, only permanent
                // listener errors end the loop.
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    log::warn!("{}: accept failed: {e}", S::LOG_NAME);
                    std::thread::sleep(Duration::from_millis(500));
                }
                Err(e) => {
                    log::warn!("{}: accept failed: {e}", S::LOG_NAME);
                    break;
                }
            }

            if self.draining.load(Ordering::SeqCst) {
                break;
            }
        }

        for handle in connections.drain(..) {
            let _ = handle.join();
        }
    }

    /// Register a greeting client and forget the ones that died.
    ///
    /// `true` only after at least one client was seen and all of them are
    /// gone: a daemon that was activated but never greeted stays on the idle
    /// budget, so the activation race cannot make it exit under a client
    /// that is still connecting.
    fn clients_gone(&self) -> bool {
        let mut clients = self
            .clients
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if clients.is_empty() {
            return false;
        }
        clients.retain(|pid| activation::is_process_alive(*pid));
        clients.is_empty()
    }

    fn note_client(&self, pid: u32) {
        self.clients
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(pid);
    }

    fn idle_for(&self, last_accept: Instant) -> Duration {
        let last_request_millis = self.last_request_millis.load(Ordering::Relaxed);
        if last_request_millis == 0 {
            last_accept.elapsed()
        } else {
            let since_request =
                Instant::now() - self.started - Duration::from_millis(last_request_millis);
            since_request.min(last_accept.elapsed())
        }
    }

    /// Route one request. `handshaken` is per-connection state: the first
    /// message must be `hello`.
    fn handle(&self, request: Message, handshaken: &mut bool) -> Option<Message> {
        let id = request.request_id()?.clone();
        let Message::Request { method, params, .. } = request else {
            return Some(Message::err(
                id,
                RpcError::new(RpcError::INVALID_REQUEST, "not a request"),
            ));
        };

        if !*handshaken && method != HELLO {
            return Some(Message::err(
                id,
                RpcError::new(
                    S::HANDSHAKE_CODE,
                    "handshake required: send hello first",
                ),
            ));
        }

        // Stamp activity only after the handshake gate: unauthenticated junk
        // must not keep the daemon and its resident model alive.
        self.last_request_millis
            .store(self.started.elapsed().as_millis() as u64, Ordering::Relaxed);

        // Draining refuses every functional method; hello, health and
        // shutdown stay routable so drain is idempotent and observable.
        if self.draining.load(Ordering::SeqCst)
            && !matches!(method.as_str(), HELLO | HEALTH | SHUTDOWN)
        {
            return Some(Message::err(
                id,
                RpcError::new(S::DRAINING_CODE, "daemon is draining for shutdown"),
            ));
        }

        let response = match method.as_str() {
            HELLO => self.hello(id, params),
            HEALTH => self
                .service
                .health(id, self.started.elapsed().as_secs()),
            SHUTDOWN => self.shutdown(id),
            _ => match self.service.dispatch(&method, id.clone(), params) {
                Some(response) => response,
                None => Message::err(
                    id,
                    RpcError::new(
                        RpcError::METHOD_NOT_FOUND,
                        format!("unknown method: {method}"),
                    ),
                ),
            },
        };
        if method == HELLO && response.is_ok_shape() {
            *handshaken = true;
        }
        Some(response)
    }

    fn hello(&self, id: Value, params: Option<Value>) -> Message {
        let params: HelloParams = match params.map(ipc::from_value) {
            Some(Ok(params)) => params,
            _ => {
                return Message::err(
                    id,
                    RpcError::new(RpcError::INVALID_PARAMS, "hello params required"),
                );
            }
        };
        if params.protocol > S::PROTOCOL {
            return Message::err(
                id,
                RpcError::new(
                    S::HANDSHAKE_CODE,
                    format!(
                        "protocol {} newer than daemon {}",
                        params.protocol,
                        S::PROTOCOL
                    ),
                ),
            );
        }
        // A greeted client keeps the daemon alive; once the last one exits
        // the serve loop returns, so no resident process holds the `.exe`.
        self.note_client(params.pid);
        Message::ok(
            id,
            ipc::to_value(&HelloResult {
                protocol: S::PROTOCOL,
                daemon: S::NAME.to_owned(),
                version: VERSION.to_owned(),
            })
            .unwrap_or(Value::Null),
        )
    }

    fn shutdown(&self, id: Value) -> Message {
        self.draining.store(true, Ordering::SeqCst);
        Message::ok(
            id,
            ipc::to_value(&ShutdownResult { draining: true }).unwrap_or(Value::Null),
        )
    }
}

impl Message {
    /// Whether this message is a success response (the handshake-completed
    /// signal for the connection state).
    fn is_ok_shape(&self) -> bool {
        matches!(
            self,
            Self::Response {
                result: Some(_),
                error: None,
                ..
            }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dummy;

    impl DaemonService for Dummy {
        const NAME: &'static str = "dummy";
        const PROTOCOL: u32 = 1;
        const LOG_NAME: &'static str = "dummy daemon";
        const HANDSHAKE_CODE: i32 = -1;
        const DRAINING_CODE: i32 = -2;
        const CONNECTION_BUDGET: Duration = Duration::from_secs(1);

        fn dispatch(&self, _method: &str, id: Value, _params: Option<Value>) -> Option<Message> {
            Some(Message::ok(id, Value::Null))
        }

        fn health(&self, id: Value, _uptime_secs: u64) -> Message {
            Message::ok(id, Value::Null)
        }
    }

    /// The serve loop must keep the daemon alive while one greeted client is
    /// alive and close it once none is - this is what stops a closed app from
    /// leaving a daemon binary resident (and locked) on Windows.
    #[test]
    fn the_daemon_exits_only_after_every_greeted_client_is_gone() {
        let server = DaemonServer::new(Dummy);
        assert!(
            !server.clients_gone(),
            "a daemon nobody greeted is the idle timer's business"
        );

        server.note_client(std::process::id());
        assert!(!server.clients_gone(), "the test process itself is alive");

        server.note_client(u32::MAX);
        assert!(
            !server.clients_gone(),
            "one live client is enough to keep the daemon"
        );

        server
            .clients
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        server.note_client(u32::MAX);
        assert!(server.clients_gone(), "no live client left");
    }

    #[test]
    fn a_functional_call_before_hello_asks_for_the_handshake() {
        let server = DaemonServer::new(Dummy);
        let mut handshaken = false;
        let request = Message::request(1, "dummy/call", Value::Null);
        let response = server.handle(request, &mut handshaken).expect("response");
        match response {
            Message::Response {
                error: Some(error), ..
            } => assert_eq!(error.code, Dummy::HANDSHAKE_CODE),
            other => panic!("expected a handshake error, got {other:?}"),
        }
        assert!(!handshaken);
    }
}
