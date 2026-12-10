//! Execute a user-entered shell command without involving a model.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use tokio::sync::mpsc::UnboundedSender;

use super::{
    ContextManager, ContextManagerState, HarnessEvent, MorpheusTools, Tools,
    context::MAX_CONTEXT_TOKENS,
};

pub async fn run(
    command: String,
    cwd: String,
    state: Option<ContextManagerState>,
    events: UnboundedSender<HarnessEvent>,
    stop: Arc<AtomicBool>,
) {
    static NEXT_CALL: AtomicU64 = AtomicU64::new(0);
    let call_id = format!(
        "cmd-user-{}-{}",
        crate::types::now_ms(),
        NEXT_CALL.fetch_add(1, Ordering::Relaxed)
    );
    let mut context = ContextManager::new(MAX_CONTEXT_TOKENS);
    if let Some(state) = state {
        context.restore_state(&state);
    }
    context.add_hidden_user_command(&command);

    let input = serde_json::json!({ "command": command });
    let _ = events.send(HarnessEvent::ToolCall {
        tool: "bash_run".into(),
        input: input.clone(),
        call_ref: None,
    });
    let mut tools = MorpheusTools::new(&cwd);
    tools.set_event_tx(events.clone());
    tools.set_stop_signal(stop.clone());
    let interrupted = async {
        while !stop.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let result = tokio::select! {
        result = tools.dispatch("bash_run", input) => result,
        _ = interrupted => Err("interrupted".into()),
    };
    let output = match &result {
        Ok(output) => {
            let _ = events.send(HarnessEvent::ToolResult {
                call_ref: None,
                output: output.clone(),
            });
            output
        }
        Err(error) => {
            let _ = events.send(HarnessEvent::ToolError {
                error: error.clone(),
                call_ref: None,
            });
            error
        }
    };
    context.add_hidden_command_execution(&call_id, &command, output);
    let _ = events.send(HarnessEvent::Done {
        context: context.save_state(),
        checkup_verdict: None,
    });
}
