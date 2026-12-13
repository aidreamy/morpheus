//! Tool dispatch: dequeue the next pending call and run it through the
//! three-tier dispatch (morpheus tools → MCP servers).

use std::time::Duration;

use morpheus_agents::types::SubAgentCallInput;

use super::{Harness, Mode, background, wait_for_stop_signal};
use crate::harness::tools::{Tools, is_tool_disabled};

impl Harness {
    /// Dequeue and dispatch the next pending tool call through the
    /// three-tier dispatch: morpheus tools → MCP servers.
    ///
    /// Returns the text content of the tool response on success.
    /// Returns an error if the queue is empty, the tool is not found,
    /// arguments are malformed, or the execution fails.
    ///
    /// # Errors
    ///
    /// Returns an error if the queue is empty, the tool is unknown,
    /// arguments are not a JSON object, or the execution fails.
    pub async fn dispatch_next(&mut self) -> Result<String, String> {
        self.dispatch_with_routine(None).await
    }

    pub(super) async fn dispatch_with_routine(
        &mut self,
        prepared_routine: Option<morpheus_tools::computer::PreparedRoutine>,
    ) -> Result<String, String> {
        let (tool_name, args_map) = {
            let tc = self
                .tool_issuer
                .front()
                .ok_or_else(|| "no pending tool calls".to_string())?;

            let serde_json::Value::Object(ref args_map) = tc.arguments else {
                let name = tc.name.clone();
                self.tool_issuer.pop_front();
                return Err(self.enrich_with_schema_hint(
                    &name,
                    "tool arguments must be a JSON object".to_string(),
                ));
            };

            (tc.name.clone(), args_map.clone())
        };

        // A tool the user disabled on the Internal Tools screen is never
        // dispatched, even if the model hallucinates a call (its schema was
        // already hidden). Group prefixes (e.g. `lsp`) expand to their tools.
        if is_tool_disabled(&tool_name, &self.disabled_tools) {
            self.tool_issuer.pop_front();
            return Err(format!("tool '{tool_name}' is disabled"));
        }

        // A Build approval is for an already resolved plan and cannot be reused
        // to load a different catalog revision or queue entry.
        if tool_name == "computer_routine" {
            if self.mode == Mode::Ask || (self.mode == Mode::Build && prepared_routine.is_none()) {
                self.tool_issuer.pop_front();
                return Err("computer_routine requires a mode that permits desktop changes and Build approval".into());
            }
        } else if prepared_routine.is_some() {
            self.tool_issuer.pop_front();
            return Err("the approved routine does not match the queued tool".into());
        }

        // The merged `subagent_call` tool has TWO dispatch paths behind one
        // visible definition: `agent` present → external CLI (the MorpheusTools
        // arm below); `agent` omitted or empty → INTERNAL sub-agent (a nested
        // harness that reuses this connector, starts with an empty context,
        // runs in Yolo mode, persists nothing, and reports only its final
        // answer). The internal path needs this harness's connector and stop
        // signal, so it is routed here, at harness level, before Tier 1.
        if tool_name == "subagent_call" {
            // Background sub-agent calls are now the DEFAULT: the
            // `run_in_background` argument was removed from the model-facing
            // schema, so a call is non-blocking unless the loop cannot receive
            // the completion notification. Nested harnesses and non-main
            // (manager) loops stay FOREGROUND-ONLY (Claude Code's
            // non-interactive nesting rule): a background task spawned there
            // could outlive the loop that requested it, and its completion
            // notification has nowhere coherent to land. The removed
            // argument-handling code is kept commented for easy restore.
            //
            // let run_in_background = args_map
            //     .get("run_in_background")
            //     .and_then(|v| v.as_bool())
            //     .unwrap_or(false);
            // if run_in_background
            //     && (self.nested || self.coworkers_requester != super::agent_coworkers::MAIN)
            // {
            //     self.tool_issuer.pop_front();
            //     return Err(
            //         "run_in_background is not available in this loop: background \
            //          sub-agent spawns are disabled here - the completion \
            //          notification would have nowhere coherent to land. Run the \
            //          task in the foreground (omit run_in_background) instead."
            //             .to_string(),
            //     );
            // }
            let background_allowed =
                !self.nested && self.coworkers_requester == super::agent_coworkers::MAIN;
            let agent_empty = args_map
                .get("agent")
                .and_then(|v| v.as_str())
                .is_none_or(|a| a.trim().is_empty());
            if agent_empty {
                // Pop BEFORE any fallible step: dispatch_next consumes the
                // item on both success and error, so the caller never
                // re-dispatches a failed internal call.
                self.tool_issuer.pop_front();
                let input: SubAgentCallInput =
                    serde_json::from_value(serde_json::Value::Object(args_map.clone()))
                        .map_err(|e| e.to_string())?;
                let raw_input = args_map
                    .get("input")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                let call_input = self
                    .morpheus_tools
                    .as_ref()
                    .ok_or_else(|| "internal sub-agent unavailable".to_string())?
                    .resolve_subagent_input(raw_input)?;
                // Review tasks carry the severity contract (same as the
                // external path): appended AFTER the stored-input resolution
                // so a retry never double-appends it. The same review
                // decision is kept for the report side: the internal turn's
                // final report gets the header ENFORCED in
                // `run_internal_subagent`.
                let is_review =
                    morpheus_agents::severity::is_review_task(&call_input, input.code_review);
                // Right-panel list entry description (same contract as the
                // external path): explicit values pass through; a code-review
                // call may omit it (inferred `code-review-NN`), non-review
                // calls must carry one. The RESOLVED value is display-only -
                // the TUI derives the entry from the raw input - so this
                // call exists to VALIDATE.
                if let Some(tools) = self.morpheus_tools.as_ref() {
                    // The issuer slot was ALREADY popped above ("Pop BEFORE
                    // any fallible step"): a validation failure here must
                    // NOT pop again, or the next queued tool call would be
                    // silently dropped.
                    tools.resolve_subagent_description(input.description.clone(), is_review)?;
                }
                let call_input = morpheus_agents::severity::with_severity_contract(
                    &call_input,
                    input.code_review,
                );
                // Background is now the default for the main loop: register
                // the task BEFORE the spawn so `subagent_status` already
                // reports it as `running` when the acknowledgment below
                // reaches the model, then return the spawn receipt
                // immediately. Nested/pane loops stay foreground
                // (task_id = None). The removed `run_in_background` gate is
                // kept commented for easy restore.
                // let task_id = input.run_in_background.then(|| {
                let task_id = background_allowed.then(|| {
                    background::register_for_session(
                        self.background_session(),
                        "internal",
                        &call_input,
                        self.active_call_ref.clone(),
                    )
                });
                return self
                    .run_internal_subagent(
                        call_input,
                        is_review,
                        task_id,
                        self.active_call_ref.clone(),
                    )
                    .await;
            }
        }

        if tool_name == "agents_peer_update" {
            self.tool_issuer.pop_front();
            let args = serde_json::from_value(serde_json::Value::Object(args_map.clone()))
                .map_err(|error| format!("Invalid peer update: {error}"))?;
            let registry = super::agent_coworkers::CoworkerRegistry::current();
            return super::agent_coworkers::exchange_peer_updates(
                &registry,
                super::agent_coworkers::current_manager_id(),
                args,
            )
            .await
            .map(|result| result.to_string());
        }

        // The /agents coworker tool (`agents_call`): enqueue the message in the
        // coworker registry and either await the coworker's report (wait mode,
        // raced against the stop signal so Esc unblocks the tool) or
        // return the receipt immediately (background mode - the report
        // arrives later as an automated notification in THIS loop's drain;
        // the other loop never sees it). The queue itself IS the race
        // handling: a coworker busy with the user's turn (or an earlier
        // request) receives the message after its current work - the
        // registry holds it, the App dispatches it when the coworker frees.
        if tool_name == "agents_call" {
            self.tool_issuer.pop_front();
            let coworker = args_map
                .get("pane")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let input = args_map
                .get("input")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if coworker.is_empty() || input.trim().is_empty() {
                return Err("`agents_call` requires a non-empty `pane` and `input`.".to_string());
            }
            if self.own_coworker_id.is_some()
                && !super::agent_coworkers::current_pane_can_delegate()
            {
                return Err(
                    "`agents_call` is only available to a pane with an active Manager grant."
                        .to_string(),
                );
            }
            // Self-call guard (deadlock): a PANE loop runs INSIDE its own
            // coworker, so asking that same coworker to run a turn would queue behind
            // the turn making the call - the `wait` could never resolve and
            // the background busy-guard would spin forever. This refuses
            // BOTH modes for the coworker's OWN id; the cross-coworker `Wait` case
            // (a pane targeting ANOTHER morpheus coworker) is refused inside
            // `agent_coworkers::enqueue` with a pointer to background mode. Sibling
            // morpheus coworkers reached in background stay addressable.
            if self.own_coworker_id.as_deref() == Some(coworker.as_str()) {
                return Err(format!(
                    "`agents_call` cannot target this coworker's own session ('{coworker}'): the pane is already running in it, so the request could never be served. Address a different coworker."
                ));
            }
            let background = args_map
                .get("run_in_background")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let mode = if background {
                super::agent_coworkers::ReplyMode::Background
            } else {
                super::agent_coworkers::ReplyMode::Wait
            };
            let peer = args_map
                .get("manager_task")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let request = if peer {
                let participants = args_map
                    .get("manager_participants")
                    .map(|value| {
                        serde_json::from_value::<Vec<String>>(value.clone()).map_err(|_| {
                            "`manager_participants` must list Manager labels.".to_owned()
                        })
                    })
                    .transpose()?
                    .unwrap_or_default();
                super::agent_coworkers::enqueue_manager_request(
                    &coworker,
                    &input,
                    self.coworkers_requester,
                    &participants,
                )
                .await
            } else {
                super::agent_coworkers::enqueue(&coworker, &input, self.coworkers_requester, mode)
            };
            let handle = match request {
                Ok(handle) => handle,
                Err(error) => return Err(error),
            };
            if let Some(mut rx) = handle.receiver {
                // Wait mode: the report IS the tool result. Esc unblocks:
                // the stop wait wins the race and the tool returns the stop
                // error (the request is cancelled for THIS requester - a
                // coworker already working on it finishes its turn normally,
                // the report simply is not delivered to a dead caller).
                // A QUEUED USER MESSAGE wakes the wait too: the user's
                // input outranks the block, and the wait is INSIDE a tool
                // call - the loop cannot drain the queue until this tool
                // returns. The wait degrades to background WITHOUT
                // `cancel_wait`: dropping the oneshot receiver parks the
                // report for this requester's drain (the dead-waiter branch
                // in `complete_request`), so the coworker's work is not lost -
                // it just stops blocking the loop.
                // The result goes through `report_block` - the SAME builder
                // the background drain uses - because this is the path where
                // a non-final report is most dangerous: the requester blocked
                // on the call, gets the text as its tool result, and has no
                // other signal telling it the coworker may not have finished. The
                // old code returned the raw report here, so a blocked caller
                // never saw the qualification a background caller did.
                let queued_wake = self.loop_queued_input.clone();
                let answer = tokio::select! {
                    answer = &mut rx => {
                        answer.unwrap_or_else(|_| {
                            super::agent_coworkers::AgentCoworkerReport::new(
                                Err("the pane request was cancelled".to_string()),
                                super::agent_coworkers::AgentCoworkerTurnEnd::Error,
                            )
                        })
                    }
                    () = wait_for_stop_signal(self.stop_signal.clone()) => {
                        super::agent_coworkers::cancel_wait(&handle.request_id);
                        return Err(
                            "the agents_call wait was interrupted (stop requested)".to_string()
                        );
                    }
                    () = async {
                        loop {
                            if queued_wake.as_ref().is_some_and(|q| q.has_pending()) {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    } => {
                        match super::agent_coworkers::close_report_wait(&mut rx) {
                            Some(report) => report,
                            None => return Err(
                                "the agents_call wait was interrupted: a user message arrived \
                                 while waiting - the coworker keeps working and its report arrives \
                                 as an automated notification."
                                    .to_string(),
                            ),
                        }
                    }
                };
                return Ok(super::agent_coworkers::report_block(
                    &coworker,
                    handle.coworker_id,
                    &handle.request_id,
                    answer.output.as_deref().map_err(String::as_str),
                    answer.end,
                ));
            }
            return Ok(format!(
                "Message sent to coworker '{coworker}' in the background (request {}). \
                 Its report arrives as an [automated notification] when the coworker's turn ends.",
                handle.request_id
            ));
        }

        // The /agents worktree ask (`agents_worktree`): VALIDATE here (so
        // the model can correct itself in place), park the op in the coworker
        // registry, then PAUSE this dispatch until the outcome exists. The
        // TOOL never touches git: the App's frame drain pops, supervises
        // (the user's supremacy over a User-assigned coworker - even in Yolo)
        // and executes it. The loop does NOT proceed on a bare receipt -
        // the model must not keep working while its ask (and possibly the
        // cwd it depends on) is still undecided; the tool result IS the
        // outcome (executed / refused by the user / failed in git), so the
        // next request sees exactly what happened. Esc interrupts the wait
        // like every other blocking tool; the op stays parked and its
        // outcome still reaches this loop's drain on a later turn.
        if tool_name == "agents_worktree" {
            self.tool_issuer.pop_front();
            let coworker = args_map
                .get("pane")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let action = match args_map
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("")
            {
                "assign" => super::agent_coworkers::WorktreeAction::Assign,
                "sync" => super::agent_coworkers::WorktreeAction::Sync,
                "reset" => super::agent_coworkers::WorktreeAction::Reset,
                "clear" => super::agent_coworkers::WorktreeAction::Clear,
                other => {
                    return Err(format!(
                        "`agents_worktree` action must be one of \"assign\", \"sync\", \"reset\" \
                         or \"clear\" - got \"{other}\"."
                    ));
                }
            };
            let branch = args_map
                .get("branch")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            // Coworker-call guard (defense in depth): `with_own_coworker_id` strips
            // the tool from every coworker loop; if a coworker ever reaches it
            // anyway, refuse BEFORE the registry is touched - a coworker must
            // never rebind the coworker set. (Popped at the arm's top already.)
            if self.own_coworker_id.is_some() {
                return Err(
                    "`agents_worktree` is not available to a pane: pane agents execute their \
                     delegated task and report back - the coordinating agent owns the panes."
                        .to_string(),
                );
            }
            let op_id = match super::agent_coworkers::enqueue_worktree_op(
                &coworker,
                action,
                branch.as_deref(),
                self.coworkers_requester,
            ) {
                Ok(id) => id,
                Err(error) => return Err(error),
            };
            // PAUSE here until the App drain resolves the ask (the user's
            // permission box, or an immediate execution): poll the
            // registry's deliveries for this op's Worktree outcome. Esc
            // wins the race - the op stays parked and its outcome still
            // reaches this loop's drain on a later turn, like a
            // background `agents_call` report.
            loop {
                tokio::select! {
                    () = wait_for_stop_signal(self.stop_signal.clone()) => {
                        return Err(
                            "the worktree ask was interrupted (stop requested) - the ask \
                             stays parked with the App; its outcome arrives as an \
                             [automated notification] on a later turn"
                                .to_string(),
                        );
                    }
                    () = tokio::time::sleep(Duration::from_millis(100)) => {
                        if let Some(delivery) = super::agent_coworkers::take_ready_worktree_delivery(
                            self.coworkers_requester,
                            &op_id,
                        ) {
                            return match delivery.output {
                                Ok(note) => Ok(note),
                                Err(error) => Err(error),
                            };
                        }
                    }
                }
            }
        }

        // The /agents compaction ask (`agents_compact`): park the op in the
        // coworker registry, then PAUSE this dispatch until the App drain
        // resolves it - the App runs the actual compaction (the SAME
        // mechanism its `/compact` slash command uses on the coworker's own
        // session), so the tool result IS the outcome and the model never
        // proceeds while the ask is undecided. Esc interrupts the wait like
        // every other blocking tool; the op stays parked and its outcome
        // still reaches this loop's drain on a later turn. Validation is
        // coworker-membership only; everything else (session existence, busy
        // state, the compaction itself) belongs to the App, which owns the
        // sessions and the permission-free compaction path.
        if tool_name == "agents_compact" {
            self.tool_issuer.pop_front();
            let coworker = args_map
                .get("pane")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            // Coworker-call guard (defense in depth): `with_own_coworker_id` strips
            // the tool from every coworker loop; if a coworker ever reaches it
            // anyway, refuse BEFORE the registry is touched - compaction is
            // coordination, and a coworker must never fold a sibling's context
            // into a summary only IT can then steer.
            if self.own_coworker_id.is_some() {
                return Err(
                    "`agents_compact` is not available to a pane: pane agents execute their \
                     delegated task and report back - the coordinating agent owns the panes."
                        .to_string(),
                );
            }
            let op_id = match super::agent_coworkers::enqueue_compact_op(
                &coworker,
                self.coworkers_requester,
            ) {
                Ok(id) => id,
                Err(error) => return Err(error),
            };
            loop {
                tokio::select! {
                    () = wait_for_stop_signal(self.stop_signal.clone()) => {
                        return Err(
                            "the compaction ask was interrupted (stop requested) - the ask \
                             stays parked with the App; its outcome arrives as an \
                             [automated notification] on a later turn"
                                .to_string(),
                        );
                    }
                    () = tokio::time::sleep(Duration::from_millis(100)) => {
                        if let Some(delivery) = super::agent_coworkers::take_ready_compact_delivery(
                            self.coworkers_requester,
                            &op_id,
                        ) {
                            return match delivery.output {
                                Ok(note) => Ok(note),
                                Err(error) => Err(error),
                            };
                        }
                    }
                }
            }
        }

        // Task board (F1): coordinator creates/lists; panes claim/update.
        if tool_name == "agents_task_create" {
            self.tool_issuer.pop_front();
            if self.own_coworker_id.is_some() {
                return Err("`agents_task_create` is not available to a pane.".to_string());
            }
            let title = args_map
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if title.is_empty() {
                return Err("`agents_task_create` requires a non-empty `title`.".to_string());
            }
            let description = args_map
                .get("description")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let deps: Vec<u64> = args_map
                .get("deps")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_u64()).collect())
                .unwrap_or_default();
            match super::agent_coworkers::task_create(&title, description, deps) {
                Ok(id) => return Ok(format!("Created task #{}: {}", id, title)),
                Err(e) => return Err(e),
            }
        }
        if tool_name == "agents_task_claim" {
            self.tool_issuer.pop_front();
            let task_id = match args_map.get("task").and_then(|v| v.as_u64()) {
                Some(id) => id,
                None => return Err("`agents_task_claim` requires a `task` id.".to_string()),
            };
            let by = self
                .own_coworker_id
                .clone()
                .unwrap_or_else(|| "main".to_string());
            return match super::agent_coworkers::task_claim(task_id, &by) {
                Ok(note) => Ok(note),
                Err(e) => Err(e),
            };
        }
        if tool_name == "agents_task_update" {
            self.tool_issuer.pop_front();
            let task_id = match args_map.get("task").and_then(|v| v.as_u64()) {
                Some(id) => id,
                None => return Err("`agents_task_update` requires a `task` id.".to_string()),
            };
            let status_raw = args_map.get("status").and_then(|v| v.as_str());
            if let Some(s) = status_raw
                && !matches!(s, "pending" | "in_progress" | "completed" | "blocked")
            {
                return Err(format!("unknown task status '{s}'"));
            }
            let status = status_raw.map(super::agent_coworkers::TaskStatus::parse);
            let artifacts = args_map
                .get("artifacts")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                });
            let owner = args_map
                .get("owner")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let caller = self.own_coworker_id.as_deref();
            return match super::agent_coworkers::task_update_for(
                task_id, caller, status, artifacts, owner,
            ) {
                Ok(note) => Ok(note),
                Err(e) => Err(e),
            };
        }
        if tool_name == "agents_task_list" {
            self.tool_issuer.pop_front();
            if self.own_coworker_id.is_some() {
                return Err("`agents_task_list` is not available to a pane.".to_string());
            }
            let tasks = super::agent_coworkers::task_list();
            let mut out = String::new();
            for t in tasks {
                out.push_str(&format!(
                    "#{} [{}] {} (owner: {})
",
                    t.id,
                    t.status.as_str(),
                    t.title,
                    t.owner.as_deref().unwrap_or("unclaimed")
                ));
            }
            if out.is_empty() {
                out = "No tasks.".to_string();
            }
            return Ok(out);
        }

        // Test-only tools have no real dispatch implementation; return a
        // canned, deterministic success so tests (e.g. loop detection) can
        // drive repeated identical (tool, args, result) interactions.
        #[cfg(test)]
        if let Some(schema) = self.test_tools.iter().find(|t| t.name == tool_name) {
            self.tool_issuer.pop_front();
            return Ok(format!("ok:{}", schema.name));
        }

        // Tier 1: morpheus tools
        let mut dispatched: Option<String> = None;
        // Drop any image payload abandoned by an earlier dispatch (permission
        // hook halt, user stop, MCP fallback): it can never be attached to
        // the result it belonged to anymore, so carrying it forward would
        // risk leaking an old screenshot onto a later tool result.
        self.pending_images.clear();
        let mut images = Vec::new();
        if let Some(ref morpheus) = self.morpheus_tools {
            // Clear any stale staged payload BEFORE dispatching: if a previous
            // screenshot was staged but its caller bailed out early (permission
            // hook halt, user stop), this reset guarantees the bytes never
            // surface on an unrelated tool result.
            let _ = morpheus.take_pending_images();
            let args = serde_json::Value::Object(args_map.clone());
            let result = match prepared_routine {
                Some(plan) => morpheus.dispatch_computer_routine(plan).await,
                None => morpheus.dispatch(&tool_name, args).await,
            };
            match result {
                Ok(result) => {
                    self.tool_issuer.pop_front();
                    images = morpheus.take_pending_images();
                    dispatched = Some(result);
                }
                Err(err) if err.starts_with("unknown morpheus tool") => {}
                Err(err) => {
                    self.tool_issuer.pop_front();
                    // Drop any staged payload: the error string returned to
                    // the caller has no image channel, and a stale PNG must
                    // never leak onto a later tool result.
                    let _ = morpheus.take_pending_images();
                    return Err(self.enrich_with_schema_hint(&tool_name, err));
                }
            }
        }
        self.pending_images = images;
        if let Some(result) = dispatched {
            // Any plan tool may have changed the TODO list; mirror the
            // authoritative Plan state into the protected TODO block so the
            // model always sees the up-to-date plan.
            if tool_name.starts_with("plan_") {
                self.sync_todo_context();
            }

            return Ok(result);
        }

        // Tier 2: MCP servers (managed). Hidden in Ask mode, like the
        // header: the planning agent must not reach tools of unknown safety.
        // The harness-level "no server found" message is kept stable.
        if !matches!(self.mode, Mode::Ask) && self.mcp.owner_of(&tool_name).is_some() {
            self.tool_issuer.pop_front();
            if self.disabled_tools.contains(&tool_name) {
                return Err(format!("tool '{tool_name}' is disabled"));
            }
            return match self.mcp.call_tool(&tool_name, args_map).await {
                Ok(result) => Ok(crate::mcp::result_to_text(&result)),
                Err(crate::mcp::McpError::UnknownTool(_)) => {
                    Err(self.unknown_tool_message(&tool_name))
                }
                Err(err) => Err(self.enrich_with_schema_hint(&tool_name, err.to_string())),
            };
        }

        self.tool_issuer.pop_front();
        Err(self.unknown_tool_message(&tool_name))
    }
}
