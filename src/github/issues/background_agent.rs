use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

use tokio::sync::mpsc;

use crate::{
    harness::Mode,
    session::{
        execution::PrimaryHarness,
        external::{ExternalPrimary, ExternalPrompt},
    },
};

use super::{VerifiedReport, append_background_log, routing, start_background_log};

/// Start one direct external-agent turn for an approved Issues report.
/// The agent runs on the shared runtime, without a chat, session tab or pane.
pub fn start_background_agent(
    report: VerifiedReport,
    mode: Mode,
    cwd: PathBuf,
    harness: PrimaryHarness,
) -> Result<PathBuf, String> {
    if !matches!(mode, Mode::Build | Mode::Yolo) {
        return Err("External agent in background supports Build or Yolo.".into());
    }
    let PrimaryHarness::External { agent, .. } = &harness else {
        return Err("External agent in background needs an external harness.".into());
    };
    if !routing::harness_installed(&harness) {
        return Err(format!(
            "{} is unavailable. Choose an installed harness in Settings.",
            routing::harness_label(&harness)
        ));
    }
    let timestamp = crate::session::store::generate_session_id();
    let header = format!(
        "Issues background agent: {}\nMode: {mode:?}\nHarness: {}\nCheckout: {}\nAgent: {agent}",
        report.title,
        routing::harness_label(&harness),
        cwd.display()
    );
    // Independent instances can dispatch in the same millisecond. Reserve
    // the log before starting the agent so their output stays separate.
    for attempt in 0..=5 {
        let id = format!("issue-agent-{timestamp}-{attempt}");
        let log = match start_background_log(&id, &header) {
            Ok(path) => path,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "Could not create the background agent log: {error}"
                ));
            }
        };
        crate::assembly::agent_runtime().spawn(async move {
            if let Err(error) = run_agent(&id, report, mode, cwd, harness).await {
                append_background_log(&id, &format!("=== Error ===\n{error}"));
            }
        });
        return Ok(log);
    }
    Err("Could not reserve a unique background agent log. Try again.".into())
}

async fn run_agent(
    id: &str,
    report: VerifiedReport,
    mode: Mode,
    cwd: PathBuf,
    harness: PrimaryHarness,
) -> Result<(), String> {
    let live = ExternalPrimary::open(&harness, None, cwd, None, false)?;
    let (events_tx, mut events_rx) = mpsc::unbounded_channel();
    let (approvals_tx, approvals_rx) = mpsc::unbounded_channel();
    let (answers_tx, answers_rx) = mpsc::unbounded_channel::<
        Result<Vec<morpheus_tools::question::types::AnswerItem>, String>,
    >();
    // Closed channels cancel interactive requests. ExternalPrimary handles
    // Yolo on its own, as it does for interactive sessions.
    drop(approvals_tx);
    drop(answers_tx);
    tokio::spawn(async move { while events_rx.recv().await.is_some() {} });
    let outcome = live
        .run(
            ExternalPrompt {
                text: report.external_input(mode),
                images: Vec::new(),
                picks: Vec::new(),
                mode,
                rewind: None,
            },
            approvals_rx,
            answers_rx,
            Arc::new(AtomicBool::new(false)),
            events_tx,
        )
        .await;
    live.shutdown();
    append_background_log(
        id,
        &format!("=== {} ===\n{}", outcome.stop_reason, outcome.output),
    );
    Ok(())
}
