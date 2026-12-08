use std::{net::SocketAddr, time::Duration};

use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    task::JoinHandle,
};

pub(super) struct Reply {
    pub(super) status: &'static str,
    pub(super) headers: String,
    pub(super) body: String,
}

impl Reply {
    pub(super) fn json(value: Value) -> Self {
        Self {
            status: "200 OK",
            headers: "Content-Type: application/json\r\n".into(),
            body: value.to_string(),
        }
    }

    pub(super) fn sse(body: String) -> Self {
        Self {
            status: "200 OK",
            headers: "Content-Type: text/event-stream\r\n".into(),
            body,
        }
    }
}

pub(super) struct Request {
    pub(super) header: String,
    pub(super) body: Vec<u8>,
}

pub(super) async fn serve(replies: Vec<Reply>) -> (SocketAddr, JoinHandle<Vec<Request>>) {
    serve_with_quiet_period(replies, Duration::ZERO).await
}

pub(super) async fn serve_with_quiet_period(
    replies: Vec<Reply>,
    quiet_period: Duration,
) -> (SocketAddr, JoinHandle<Vec<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let mut requests = Vec::new();
        let expected = replies.len();
        for (index, reply) in replies.into_iter().enumerate() {
            let (socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .unwrap_or_else(|_| panic!("missing HTTP request {} of {expected}", index + 1))
                .unwrap();
            let mut reader = BufReader::new(socket);
            let mut header = String::new();
            let mut content_length = 0;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).await.unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(length) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_length = length.trim().parse().unwrap();
                }
                header.push_str(&line);
            }
            let mut body = vec![0; content_length];
            reader.read_exact(&mut body).await.unwrap();
            requests.push(Request { header, body });
            let response = format!(
                "HTTP/1.1 {}\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                reply.status,
                reply.headers,
                reply.body.len(),
                reply.body,
            );
            reader
                .get_mut()
                .write_all(response.as_bytes())
                .await
                .unwrap();
        }
        if !quiet_period.is_zero() {
            assert!(
                tokio::time::timeout(quiet_period, listener.accept())
                    .await
                    .is_err(),
                "unexpected request after the last response"
            );
        }
        requests
    });
    (address, server)
}
