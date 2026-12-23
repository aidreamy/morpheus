use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio_stream::StreamExt;
use tokio_util::sync::CancellationToken;

use super::{
    Service,
    protocol::{MAX_FRAME, Request},
};

#[derive(Deserialize)]
#[serde(untagged)]
enum Input {
    Subscribe { id: u64, subscribe: Subscription },
    Request { id: u64, request: Request },
}

#[derive(Deserialize)]
struct Subscription {
    session: String,
    turn: String,
    #[serde(default)]
    cursor: u64,
}

pub async fn serve_stdio(service: Service) -> Result<(), String> {
    let mut input = BufReader::new(tokio::io::stdin());
    let (output, mut writes) = mpsc::channel::<serde_json::Value>(64);
    let closing = CancellationToken::new();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(value) = writes.recv().await {
            let mut line = serde_json::to_vec(&value)?;
            line.push(b'\n');
            stdout.write_all(&line).await?;
            stdout.flush().await?;
        }
        Ok::<_, std::io::Error>(())
    });
    let result = async {
        loop {
            let mut line = Vec::new();
            if (&mut input).take((MAX_FRAME + 1) as u64).read_until(b'\n', &mut line).await? == 0 {
                break;
            }
            if line.len() > MAX_FRAME {
                return Err(std::io::Error::other("STDIO frame exceeds size limit"));
            }
            match serde_json::from_slice::<Input>(&line) {
                Ok(Input::Request { id, request }) => {
                    let message = match service.request(request).await {
                        Ok(response) => serde_json::json!({ "id": id, "response": response }),
                        Err(error) => serde_json::json!({ "id": id, "error": error }),
                    };
                    if output.send(message).await.is_err() { break; }
                }
                Ok(Input::Subscribe { id, subscribe }) => match service.turn(&subscribe.session, &subscribe.turn) {
                    Err(error) => {
                        if output.send(serde_json::json!({ "id": id, "error": error })).await.is_err() { break; }
                    }
                    Ok(turn) => {
                        let output = output.clone();
                        let closing = closing.clone();
                        tokio::spawn(async move {
                            let stream = turn.subscribe(subscribe.cursor, closing.clone());
                            tokio::pin!(stream);
                            while let Some(event) = stream.next().await {
                                let message = serde_json::json!({ "id": id, "event": event });
                                tokio::select! {
                                    _ = closing.cancelled() => return,
                                    result = output.send(message) => if result.is_err() { return },
                                }
                            }
                            if !closing.is_cancelled() {
                                let _ = output.send(serde_json::json!({ "id": id, "end": true })).await;
                            }
                        });
                    }
                },
                Err(error) => {
                    if output.send(serde_json::json!({ "error": { "code": "invalid", "message": error.to_string() } })).await.is_err() {
                        break;
                    }
                }
            }
        }
        Ok::<_, std::io::Error>(())
    }.await;
    closing.cancel();
    service.shutdown().await;
    drop(output);
    result.map_err(|error| error.to_string())?;
    writer
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}
