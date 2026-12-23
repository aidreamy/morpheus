//! Station service and its process and HTTP adapters.

pub mod client;
mod http;
pub mod projection;
pub mod protocol;
mod service;
mod stdio;

pub use http::serve_http;
pub use service::Service;
pub use stdio::serve_stdio;
