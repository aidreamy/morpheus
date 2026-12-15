//! Side-by-side A/B run: the Morpheus harness and the Goose CLI, driven by the
//! SAME prompt against the SAME model, with every provider request and every
//! provider response recorded by one local proxy.
//!
//! The trace shows which tool calls Flint emitted and what each harness sent
//! back on the following turn. Both harnesses use [`spawn_proxy`] with the
//! same upstream, key, model, prompt, and working directory.
//!
//! Output goes to a directory (default `/tmp/morpheus-ab`, override with
//! `MORPHEUS_AB_DIR`):
//!
//! - `NNN-<phase>-request.json`  - the exact body the harness sent
//! - `NNN-<phase>-response.sse`  - the exact bytes the gateway returned
//! - `NNN-<phase>-meta.json`     - status, byte counts, empty-args hits
//! - `morpheus-events.log`       - the harness event stream, one line each
//! - `goose-stdout.log`          - the Goose CLI output
//!
//! Run (real network, real key from `.env`):
//!
//! ```text
//! cargo test --lib ab_morpheus_vs_goose -- --ignored --nocapture
//! ```
//!
//! `MORPHEUS_AB_ONLY=morpheus|goose` runs one side only. The model is rate
//! limited (about 5 requests/minute), so a full run is slow on purpose.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::harness::Mode;
use crate::harness::core::Harness;
use crate::harness::events::HarnessEvent;
use crate::harness::guardrails::PermissionAction;

/// The prompt both harnesses receive. Override with `MORPHEUS_AB_PROMPT` to
/// replay a real user turn; the default is a small task that exercises a few
/// tool calls.
const DEFAULT_PROMPT: &str = "List the files in this directory, read notes.txt, and tell me how many words it has. Use the tools.";

fn prompt() -> String {
    std::env::var("MORPHEUS_AB_PROMPT").unwrap_or_else(|_| DEFAULT_PROMPT.to_string())
}

/// Upstream used by the proxy. Overridable so the same fixture can compare the
/// two documented Vercel surfaces.
const DEFAULT_UPSTREAM: &str = "https://ai-gateway.vercel.sh/coding-agent/v1/chat/completions";

const MODEL: &str = "recursive/flint-v1.1";

/// One recorded request/response pair.
#[derive(Debug, serde::Serialize)]
struct Meta {
    seq: usize,
    phase: String,
    path: String,
    status: u16,
    request_bytes: usize,
    response_bytes: usize,
    /// How many times the response carried an empty tool-call argument object.
    empty_argument_objects: usize,
    /// How many `"tool_calls"` occurrences the response carried.
    tool_call_mentions: usize,
}

fn out_dir() -> PathBuf {
    let dir = std::env::var("MORPHEUS_AB_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp/morpheus-ab"));
    std::fs::create_dir_all(&dir).expect("create ab output dir");
    dir
}

/// Current phase name, shared with the proxy so recorded files are labelled
/// with the harness that produced them.
type Phase = Arc<Mutex<String>>;

fn set_phase(phase: &Phase, name: &str) {
    *phase.lock().unwrap() = name.to_string();
}

fn current_phase(phase: &Phase) -> String {
    phase.lock().unwrap().clone()
}

/// A recording forward-proxy: accepts a request, records it, forwards it to
/// the upstream gateway, records the response, and writes the response back.
///
/// The response is buffered rather than streamed: the bytes reach the client
/// unchanged (an SSE body parses the same whether it arrives at once or in
/// pieces), and the recording stays trivial.
async fn spawn_proxy(
    upstream: String,
    api_key: String,
    dir: PathBuf,
    phase: Phase,
) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind proxy");
    let address = listener.local_addr().expect("proxy addr");
    let client = reqwest::Client::new();
    let seq = Arc::new(AtomicUsize::new(0));

    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let client = client.clone();
            let upstream = upstream.clone();
            let api_key = api_key.clone();
            let dir = dir.clone();
            let phase = phase.clone();
            let seq = seq.clone();
            tokio::spawn(async move {
                // Read headers + body.
                let mut bytes = Vec::new();
                let mut buffer = [0u8; 8192];
                let body_start = loop {
                    if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&bytes[..end]).to_lowercase();
                        let length: usize = head
                            .lines()
                            .find_map(|line| {
                                line.strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse().ok())
                            })
                            .unwrap_or(0);
                        if bytes.len() >= end + 4 + length {
                            break end + 4;
                        }
                    }
                    match tokio::io::AsyncReadExt::read(&mut socket, &mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => bytes.extend_from_slice(&buffer[..n]),
                    }
                };
                let head = String::from_utf8_lossy(&bytes[..body_start]).to_string();
                let path = head
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let body = bytes[body_start..].to_vec();

                let index = seq.fetch_add(1, Ordering::Relaxed) + 1;
                let tag = current_phase(&phase);
                let stem = format!("{dir}/{index:03}-{tag}", dir = dir.display());
                let _ = std::fs::write(format!("{stem}-request.json"), &body);

                let response = client
                    .post(&upstream)
                    .header("authorization", format!("Bearer {api_key}"))
                    .header("content-type", "application/json")
                    .header("accept", "text/event-stream")
                    .body(body.clone())
                    .send()
                    .await;

                let (status, content_type, payload) = match response {
                    Ok(response) => {
                        let status = response.status().as_u16();
                        let content_type = response
                            .headers()
                            .get("content-type")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("text/event-stream")
                            .to_string();
                        let payload = response.bytes().await.unwrap_or_default().to_vec();
                        (status, content_type, payload)
                    }
                    Err(error) => {
                        let text = format!("proxy upstream error: {error}");
                        (502, "text/plain".to_string(), text.clone().into_bytes())
                    }
                };

                let text = String::from_utf8_lossy(&payload).to_string();
                let _ = std::fs::write(format!("{stem}-response.sse"), &payload);
                let meta = Meta {
                    seq: index,
                    phase: tag.clone(),
                    path,
                    status,
                    request_bytes: body.len(),
                    response_bytes: payload.len(),
                    empty_argument_objects: text.matches("\"arguments\":\"{}\"").count()
                        + text.matches("\"arguments\":\"\" ").count(),
                    tool_call_mentions: text.matches("tool_calls").count(),
                };
                let _ = std::fs::write(
                    format!("{stem}-meta.json"),
                    serde_json::to_vec_pretty(&meta).unwrap_or_default(),
                );

                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                use tokio::io::AsyncWriteExt;
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&payload).await;
                let _ = socket.shutdown().await;
            });
        }
    });

    address
}

/// Load `.env` and read the gateway key. The key never leaves this process: it
/// is passed to the proxy and to the Goose child environment, never written to
/// a file and never printed.
fn gateway_key() -> String {
    let _ = dotenvy::dotenv();
    std::env::var("AI_GATEWAY_API_KEY")
        .or_else(|_| std::env::var("VERCEL_AI_GATEWAY_API_KEY"))
        .expect("AI_GATEWAY_API_KEY must be set in .env")
}

/// Working directory both harnesses run in. `MORPHEUS_AB_CWD` replays a real
/// repository checkout; the default is a small throwaway fixture.
fn workdir() -> PathBuf {
    if let Ok(dir) = std::env::var("MORPHEUS_AB_CWD") {
        return PathBuf::from(dir);
    }
    fixture_dir()
}

fn fixture_dir() -> PathBuf {
    let dir = out_dir().join("workdir");
    std::fs::create_dir_all(&dir).expect("create fixture dir");
    std::fs::write(
        dir.join("notes.txt"),
        "alpha beta gamma delta epsilon zeta\n",
    )
    .expect("write notes.txt");
    std::fs::write(dir.join("second.txt"), "one two three\n").expect("write second.txt");
    dir
}

/// Run the Morpheus harness against the proxy until it finishes or the budget
/// runs out. Permissions are auto-approved so the run never blocks on a UI.
async fn run_morpheus(proxy: &str, workdir: &Path, dir: &Path) {
    use aiface::connector::{Connector, ToolCallMode};

    let connector = Connector::new("vercel")
        .expect("vercel connector")
        .with_base_url(format!("http://{proxy}/v1"))
        .with_api_key("proxy-injected")
        .with_model(MODEL)
        .with_tool_call_mode(ToolCallMode::Native);

    let mut harness = Harness::new(
        connector,
        &workdir.to_string_lossy(),
        std::collections::HashSet::new(),
    )
    .with_mode(Mode::Build);
    // The app layer builds the system header before the first turn
    // (`assembly::build_harness`); without it the request carries an empty
    // system message and the gateway rejects it.
    harness.format_header_context();

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let log_path = dir.join("morpheus-events.log");
    let mut log = String::new();
    let collector = tokio::spawn(async move {
        let mut lines = Vec::new();
        while let Some(event) = rx.recv().await {
            match event {
                HarnessEvent::PermissionRequest { tool, args, .. } => {
                    lines.push(format!("PERMISSION tool={tool} args={args}"));
                    let _ = perm_tx.send(PermissionAction::AllowOnce);
                }
                HarnessEvent::ToolCall { tool, input, .. } => {
                    lines.push(format!("TOOL_CALL {tool} {input}"));
                }
                HarnessEvent::ToolResult { output, .. } => {
                    let first: String = output
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(160)
                        .collect();
                    lines.push(format!("TOOL_RESULT {first}"));
                }
                HarnessEvent::ToolError { error, .. } => {
                    lines.push(format!("TOOL_ERROR {error}"));
                }
                HarnessEvent::Reasoning { text } => {
                    lines.push(format!("REASONING {}", text.replace('\n', " ")));
                }
                HarnessEvent::Token { text } => {
                    lines.push(format!("TOKEN {text}"));
                }
                HarnessEvent::Done { .. } => {
                    lines.push("DONE".to_string());
                    break;
                }
                HarnessEvent::Stopped { .. } => {
                    lines.push("STOPPED".to_string());
                    break;
                }
                HarnessEvent::Error { message, .. } => {
                    lines.push(format!("ERROR {message}"));
                    break;
                }
                _ => {}
            }
        }
        lines.join("\n")
    });

    let input = prompt();
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(900),
        harness.run_agent_loop(&input, tx, answer_rx, perm_rx, stop),
    )
    .await;
    if outcome.is_err() {
        log.push_str("TIMEOUT after 900s\n");
    }
    match collector.await {
        Ok(lines) => {
            log.push_str(&lines);
            let _ = std::fs::write(&log_path, log);
        }
        Err(error) => {
            let _ = std::fs::write(&log_path, format!("{log}\ncollector joined: {error}"));
        }
    }
}

/// Run the Goose CLI against the same proxy, in the same fixture directory.
fn run_goose(proxy: &str, workdir: &Path, dir: &Path, api_key: &str) {
    let output = std::process::Command::new("goose")
        .current_dir(workdir)
        .env("GOOSE_PROVIDER", "openai")
        .env("GOOSE_MODEL", MODEL)
        .env("GOOSE_DISABLE_KEYRING", "1")
        .env("GOOSE_TELEMETRY_ENABLED", "false")
        .env("OPENAI_HOST", format!("http://{proxy}"))
        .env("OPENAI_BASE_PATH", "v1/chat/completions")
        .env("OPENAI_API_KEY", api_key)
        .arg("run")
        .arg("-t")
        .arg(prompt())
        .args(["--no-session", "-q", "--max-turns", "8"])
        .output()
        .expect("spawn goose");
    let log = format!(
        "status: {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = std::fs::write(dir.join("goose-stdout.log"), log);
}

/// Print the recorded summary: one line per request, with the counts that show
/// how the model behaved and how each harness answered.
fn print_summary(dir: &Path) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("read ab dir")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().ends_with("-meta.json"))
        })
        .collect();
    entries.sort();
    println!("--- recorded calls ({}) ---", entries.len());
    for entry in entries {
        let text = std::fs::read_to_string(&entry).unwrap_or_default();
        let meta: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
        println!(
            "{:<28} status={} req={}B resp={}B tool_calls={} empty_args={}",
            entry
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            meta["status"],
            meta["request_bytes"],
            meta["response_bytes"],
            meta["tool_call_mentions"],
            meta["empty_argument_objects"],
        );
    }
}

#[tokio::test]
#[ignore = "real network run: needs AI_GATEWAY_API_KEY and a network connection"]
async fn ab_morpheus_vs_goose() {
    let dir = out_dir();
    let workdir = workdir();
    let api_key = gateway_key();
    let upstream =
        std::env::var("MORPHEUS_AB_UPSTREAM").unwrap_or_else(|_| DEFAULT_UPSTREAM.to_string());

    let phase: Phase = Arc::new(Mutex::new(String::from("idle")));
    let address = spawn_proxy(
        upstream.clone(),
        api_key.clone(),
        dir.clone(),
        phase.clone(),
    )
    .await;
    println!("[ab] proxy on {address} -> {upstream}");
    println!("[ab] output dir {}", dir.display());

    let only = std::env::var("MORPHEUS_AB_ONLY").unwrap_or_default();
    if only != "goose" {
        set_phase(&phase, "morpheus");
        println!("[ab] running the Morpheus harness");
        run_morpheus(&address.to_string(), &workdir, &dir).await;
    }
    if only != "morpheus" {
        set_phase(&phase, "goose");
        println!("[ab] running the Goose CLI");
        let proxy = address.to_string();
        let workdir = workdir.clone();
        let dir = dir.clone();
        tokio::task::spawn_blocking(move || run_goose(&proxy, &workdir, &dir, &api_key))
            .await
            .expect("goose task");
    }

    print_summary(&dir);
}

/// Replay a stuck Flint turn at the Vercel gateway before and after cleaning
/// up rejection feedback, then send the harness recovery prompt. The replay
/// input is a request body from the old harness. Returned calls are inspected
/// without dispatching them.
///
/// `MORPHEUS_FLINT_REPLAY=/tmp/captured-request.json cargo test --lib
/// flint_recovers_on_vercel -- --ignored --nocapture`
#[tokio::test]
#[ignore = "live Flint replay: requires a Vercel key and MORPHEUS_FLINT_REPLAY"]
async fn flint_recovers_on_vercel() {
    use crate::harness::core::TOOL_LOOP_RECOVERY_PROMPT;
    use morpheus_sdk::extract_action::{ExtractAction, NativeToolCall, ToolSchema};
    use serde_json::{Value, json};
    use std::time::Duration;

    let path = std::env::var("MORPHEUS_FLINT_REPLAY").expect("capture of the stuck request");
    let mut original: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(original["model"], MODEL);
    let repeated = original["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find_map(|message| message["tool_calls"].as_array()?.first())
        .expect("the replay must include the repeated tool call");
    assert_eq!(repeated["function"]["name"], "bash_run");
    let previous: Value =
        serde_json::from_str(repeated["function"]["arguments"].as_str().unwrap()).unwrap();
    let command = previous["command"]
        .as_str()
        .expect("the repeated shell command");
    let mut extractor = ExtractAction::new();
    for tool in original["tools"].as_array().expect("the request's schemas") {
        let function = &tool["function"];
        extractor.add_tool(ToolSchema {
            name: function["name"].as_str().unwrap().to_owned(),
            input_schema: function["parameters"].clone(),
            example_args: None,
        });
    }
    original["stream"] = json!(true);
    original["max_tokens"] = json!(768);

    let mut paired_only = original.clone();
    let messages = paired_only["messages"].as_array_mut().unwrap();
    messages.retain(|message| {
        message["role"] != "assistant"
            || !message["content"].as_str().is_some_and(|content| {
                content
                    .trim_start()
                    .starts_with("> ⚠ Tool call rejected before dispatch")
            })
    });
    if messages.last().is_some_and(|message| {
        message["role"] == "user"
            && message["content"]
                .as_str()
                .is_some_and(|content| content.trim_start().starts_with("## Correction History\n"))
    }) {
        messages.pop();
    }
    let mut recovered = paired_only.clone();
    recovered["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role": "user", "content": TOOL_LOOP_RECOVERY_PROMPT}));

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(90))
        .build()
        .unwrap();
    let key = gateway_key();
    for (label, body) in [
        ("original", original),
        ("paired-only", paired_only),
        ("recovery", recovered),
    ] {
        let reply = client
            .post(DEFAULT_UPSTREAM)
            .bearer_auth(&key)
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .json(&body)
            .send()
            .await
            .expect("reach Vercel");
        assert!(
            reply.status().is_success(),
            "Vercel reply for {label}: {}",
            reply.status()
        );
        let sse = reply.text().await.expect("read the SSE response");
        let mut calls = std::collections::BTreeMap::<u64, (String, String)>::new();
        let mut text = String::new();
        let mut finish = None;
        for line in sse.lines().filter_map(|line| line.strip_prefix("data: ")) {
            if line == "[DONE]" {
                continue;
            }
            let frame: Value = serde_json::from_str(line).expect("SSE data frame");
            for choice in frame["choices"].as_array().into_iter().flatten() {
                if let Some(reason) = choice["finish_reason"].as_str() {
                    finish = Some(reason.to_owned());
                }
                let delta = &choice["delta"];
                if let Some(content) = delta["content"].as_str() {
                    text.push_str(content);
                }
                for call in delta["tool_calls"].as_array().into_iter().flatten() {
                    let (name, arguments) = calls
                        .entry(call["index"].as_u64().unwrap_or(0))
                        .or_default();
                    name.push_str(call["function"]["name"].as_str().unwrap_or(""));
                    arguments.push_str(call["function"]["arguments"].as_str().unwrap_or(""));
                }
            }
        }
        let repeated = calls.values().any(|(name, args)| {
            name == "bash_run"
                && serde_json::from_str::<Value>(args).is_ok_and(|args| {
                    args["command"]
                        .as_str()
                        .is_some_and(|next| next.trim() == command.trim())
                })
        });
        println!(
            "{label}: finish={finish:?}, calls={}, repeated={repeated}",
            calls.len()
        );
        if label == "recovery" {
            assert!(
                !repeated,
                "Flint repeated the stalled command after steering"
            );
            assert!(
                finish.as_deref() == Some("stop") && !text.trim().is_empty()
                    || finish.as_deref() == Some("tool_calls")
                        && calls.values().any(|(name, args)| {
                            name != "stop_agent_loop"
                                && extractor
                                    .validate_native_call(&NativeToolCall {
                                        id: String::new(),
                                        name: name.clone(),
                                        arguments: args.clone(),
                                        thought_signature: String::new(),
                                    })
                                    .is_ok()
                        }),
                "Flint should produce an answer or switch to a valid tool call"
            );
        }
    }
}
