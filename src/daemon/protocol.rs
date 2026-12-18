//! Wire types shared by every daemon protocol: the handshake, the shutdown
//! reply and the common method names. Functional methods, params, results
//! and application error codes stay in each daemon's own `protocol` module.

use serde::{Deserialize, Serialize};

/// Methods every daemon speaks. Each daemon adds its own functional method.
pub mod method {
    pub const HELLO: &str = "hello";
    pub const HEALTH: &str = "health";
    pub const SHUTDOWN: &str = "shutdown";
}

/// `hello` params: the first message on every connection.
#[derive(Debug, Serialize, Deserialize)]
pub struct HelloParams {
    /// The client's protocol version.
    pub protocol: u32,
    /// The connecting process - keeps the daemon alive while it runs.
    pub pid: u32,
}

/// `hello` result.
#[derive(Debug, Serialize, Deserialize)]
pub struct HelloResult {
    /// The daemon's protocol version.
    pub protocol: u32,
    /// The daemon's name - guards against a foreign daemon on the socket.
    pub daemon: String,
    /// The daemon binary's version.
    pub version: String,
}

/// `shutdown` result: the daemon accepted the drain.
#[derive(Debug, Serialize, Deserialize)]
pub struct ShutdownResult {
    /// Always true on the success path.
    pub draining: bool,
}
