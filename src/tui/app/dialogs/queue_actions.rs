use super::super::App;
use crossterm::event::KeyCode;
use std::time::Instant;

use super::super::EditRequeueHint;
use super::super::agent_loop::QUEUE_ACTIONS_GRACE;
use super::super::agents_dispatch::either_split_mut;
use crate::routes::session::queue_choice::QueueTarget;
use crate::state::PendingTurn;
use crate::types::SessionStatus;
use crate::ui::dialogs::{DialogType, QueueAction, queue_action_options};
use crate::ui::toast::{ToastOptions, ToastVariant};
use crate::util::selection;

impl App {
    /// Open the Queue Actions box for one queued message. Grants the
    /// [`QUEUE_ACTIONS_GRACE`] window (the agent loop may not consume the
    /// next effective message for 5 seconds), remembers the owning session
    /// and clears the row highlight.
    pub(in crate::app) fn open_queue_actions_for(
        &mut self,
        queue: QueueTarget,
        index: usize,
        text: &str,
    ) {
        self.queue_actions_grace_until = Some(Instant::now() + QUEUE_ACTIONS_GRACE);
        self.active_queue_actions_session = self.state.current_session_id.clone();
        self.hovered_queue_row = None;
        // Sync the shared queued-input hold RIGHT NOW: the pump only syncs
        // once per main-loop iteration, and between opening this box and the
        // next pump tick the harness could otherwise drain (and inject) the
        // very message the user is about to delete or edit.
        self.sync_queued_input_hold();
        let preview = super::super::dialog_preview_text(text);
        let issue = queue == QueueTarget::NextLoop
            && self.state.current_pending_queues().is_some_and(|queues| {
                matches!(queues.next_loop.get(index), Some(PendingTurn::Issue { .. }))
            });
        let can_resume = self.primary_turn_slot_idle();
        self.dialog.replace(DialogType::QueueActions {
            queue,
            index,
            preview,
            issue,
            can_resume,
        });
    }

    pub(in crate::app) fn is_queue_actions_dialog_visible(&self) -> bool {
        self.dialog
            .current()
            .is_some_and(|d| matches!(d.dialog_type, DialogType::QueueActions { .. }))
    }

    pub(in crate::app) fn handle_queue_actions_dialog_key(&mut self, key: KeyCode) -> bool {
        let Some(dialog) = self.dialog.current_mut() else {
            return false;
        };
        let DialogType::QueueActions {
            queue,
            index,
            issue,
            can_resume,
            ..
        } = dialog.dialog_type
        else {
            return false;
        };
        let options = queue_action_options(issue, can_resume);
        match key {
            KeyCode::Up | KeyCode::Char('k') => {
                dialog.selected = if dialog.selected == 0 {
                    options.len() - 1
                } else {
                    dialog.selected - 1
                };
                true
            }
            KeyCode::Down | KeyCode::Char('j') => {
                dialog.selected = (dialog.selected + 1) % options.len();
                true
            }
            KeyCode::Enter => {
                let action = options[dialog.selected.min(options.len() - 1)].0;
                self.dialog.pop();
                self.run_queue_action(action, queue, index);
                true
            }
            KeyCode::Esc => {
                self.dialog.pop();
                true
            }
            _ => false,
        }
    }

    /// True when `queue`/`index` selects the message the chain will send
    /// NEXT - the head of the Next queue, the immediate one. The edit hold
    /// only ever applies to that message (per spec): while it is being
    /// edited, the loop chain must wait - a running loop waits at closure,
    /// an idle chain waits before its auto-start - so the user can finish
    /// editing before the message is sent. Any other position (or the
    /// next-request queue, whose correctness is handled by the shared-queue
    /// retraction above) never pauses the loop.
    fn is_head_of_next_chain(&self, queue: QueueTarget, index: usize) -> bool {
        if index != 0 || queue != QueueTarget::NextLoop {
            return false;
        }
        let Some(id) = self.state.current_session_id.as_deref() else {
            return false;
        };
        // The chain auto-starts the Next head in exactly these states: a
        // live loop hands it over at closure (Working), an idle chain fires
        // it right away (Idle, including the deferred start).
        matches!(
            self.state.status,
            SessionStatus::Idle | SessionStatus::Working
        ) && self
            .active_loop_session_id
            .as_deref()
            .is_none_or(|owner| owner == id)
    }

    /// Execute the picked action on the queue that owns it.
    ///
    /// Both mutations operate in-place on the target `VecDeque`: removal
    /// only shifts the following elements, so the FIFO order of the queue
    /// is always preserved.
    pub(in crate::app) fn run_queue_action(
        &mut self,
        action: QueueAction,
        queue: QueueTarget,
        index: usize,
    ) {
        // A box left open across a session switch must never mutate another
        // session's queue.
        let Some(owner) = self.active_queue_actions_session.clone() else {
            return;
        };
        if self.state.current_session_id.as_deref() != Some(owner.as_str()) {
            self.dialog.clear();
            return;
        }
        if action == QueueAction::Resume {
            if self.primary_turn_slot_idle()
                && let Some(queue) = self.state.current_pending_queues_mut()
            {
                self.queue_actions_grace_until = None;
                queue.resume_when_idle = true;
            }
            return;
        }
        // Snapshot the loop-ownership check BEFORE the mutation block: the
        // Edit branch moves `owner` into the requeue hint.
        let loop_owner_matches = self.active_loop_session_id.as_deref() == Some(owner.as_str());
        let text = {
            let Some(queues) = self.state.current_pending_queues_mut() else {
                return;
            };
            let text = match queue {
                QueueTarget::NextRequest => match action {
                    QueueAction::Edit | QueueAction::Remove => queues.next_request.remove(index),
                    _ => queues.next_request.get(index).cloned(),
                },
                QueueTarget::NextLoop => match action {
                    QueueAction::Edit
                        if matches!(queues.next_loop.get(index), Some(PendingTurn::Prompt(_))) =>
                    {
                        queues
                            .next_loop
                            .remove(index)
                            .map(PendingTurn::into_preview)
                    }
                    QueueAction::Edit => None,
                    QueueAction::Remove => queues
                        .next_loop
                        .remove(index)
                        .map(PendingTurn::into_preview),
                    _ => queues
                        .next_loop
                        .get(index)
                        .map(|turn| turn.preview().to_owned()),
                },
            };
            if text.is_some() && action == QueueAction::Edit {
                self.edit_requeue_hint = Some(EditRequeueHint {
                    session_id: owner,
                    queue,
                    index,
                });
            } else if text.is_some()
                && action == QueueAction::Remove
                && let Some(hint) = &mut self.edit_requeue_hint
                && hint.queue == queue
                && hint.index > index
            {
                hint.index -= 1;
            }
            text
        };
        let Some(text) = text else {
            return;
        };

        // The deque mutation above and the shared queued-input retraction
        // must stay consistent: the HEAD message may already have been pumped
        // into the shared queue (in-flight, awaiting injection) while the
        // pending deque still carries it. Retract it there too - otherwise a
        // Delete would only be visual and the model would still receive the
        // removed text on the next request. ONLY index 0 qualifies: the pump
        // forwards one message at a time, so the shared queue can hold at
        // most the head - a remove-by-text on a non-head action could match
        // the in-flight head when duplicate texts exist.
        if matches!(action, QueueAction::Edit | QueueAction::Remove)
            && index == 0
            && queue == QueueTarget::NextRequest
            && self.state.status == SessionStatus::Working
            && loop_owner_matches
            && self.next_request_in_flight
        {
            // Retract the pumped copy so the model never sees the removed or
            // stale text (the shared queue held at most this one message -
            // the pump forwards one at a time).
            self.queued_input.remove(&text);
            // Reopen the delivery lane for the message that now follows.
            self.next_request_in_flight = false;
        }

        // Editing the head of the NEXT queue - the immediate message -
        // pauses the chain until the edit is submitted:
        // * while idle: the auto-start waits (the submit clears the hold and
        //   starts the loop with the edited text).
        // * while working: the loop waits at CLOSURE - the deferred start
        //   fires only after the hold lifts (the pump branch).
        // Delete never holds the chain: the retraction above already keeps
        // the removed text away from the model. Any other position runs the
        // loop on untouched.
        if action == QueueAction::Edit && self.is_head_of_next_chain(queue, index) {
            self.edit_hold_queue = Some(queue);
        }

        match action {
            QueueAction::Edit => {
                // Edit: take the message out of the queue and load it into
                // the prompt for editing/resending.
                self.load_into_prompt(text);
            }
            QueueAction::Remove => {
                // Delete: the message was already removed above.
                self.hovered_queue_row = None;
            }
            QueueAction::Copy => {
                // Copy: put the queued text into the clipboard.
                selection::copy_selection(&text, &mut self.toast_state);
            }
            QueueAction::Resume => {}
        }
    }

    /// Load `text` into the prompt input for editing/resending.
    fn load_into_prompt(&mut self, text: String) {
        // One Replace group: a single Ctrl+Z undoes the load.
        self.prompt_view.set_draft(text);
        self.prompt_view.focus();
        self.hovered_queue_row = None;
    }

    /// Enqueue a message into the chosen pending queue (the queue-choice
    /// dialog submit path).
    ///
    /// While an edit hint for the CURRENT session is outstanding, submitting
    /// to the hint's queue re-inserts at the tracked position - even if the
    /// text was changed, since editing is the whole point. Choosing the
    /// other queue (or a stale cross-session hint) appends at the end.
    pub(in crate::app) fn enqueue_pending_message(&mut self, target: QueueTarget, text: String) {
        self.record_user_input(&text);
        let current = self.state.current_session_id.clone();
        let hint = self.edit_requeue_hint.take();
        // A hint from another session is meaningless here: drop it and send
        // like a plain queued message.
        let hint = match (&hint, &current) {
            (Some(h), Some(id)) if h.session_id == *id => Some(h),
            _ => None,
        };
        let restore = match &hint {
            Some(h) if h.queue == target => Some(h.index),
            _ => None,
        };
        let Some(queues) = self.state.current_pending_queues_mut() else {
            return;
        };
        // The deque may have shrunk since the edit (delivered heads).
        match target {
            QueueTarget::NextRequest => {
                let len = queues.next_request.len();
                queues
                    .next_request
                    .insert(restore.unwrap_or(len).min(len), text);
            }
            QueueTarget::NextLoop => {
                let len = queues.next_loop.len();
                queues
                    .next_loop
                    .insert(restore.unwrap_or(len).min(len), text.into());
            }
        }
    }

    /// Commit the queue-choice dialog's pick: consume the prompt text and
    /// queue it on the pane the dialog was opened for, or on the main
    /// agent's session queues when it named no pane.
    ///
    /// The prompt keeps the authoritative text until THIS call, so Esc (or
    /// a click outside the dialog) still leaves the message unsent in the
    /// input, exactly like the main-agent flow it was built for.
    pub(in crate::app) fn commit_queue_choice(&mut self) {
        let text = self.prompt_view.send_message();
        let target = self.queue_choice_dialog.choice();
        let pane = self.queue_choice_dialog.pane();
        self.queue_choice_dialog.hide();
        match pane {
            // Edited message returning to its queue → original position;
            // otherwise appended at the end (helper).
            None => self.enqueue_pending_message(target, text),
            Some(pane_id) => self.enqueue_pane_message(pane_id, target, text),
        }
        self.prompt_view.focus();
    }

    /// Queue ONE message for the `/agents` pane `pane_id` - the user's own
    /// counterpart of the `agents_call` registry queue, with the same two
    /// queues the main agent's session has.
    ///
    /// A "next request" message needs a LIVE loop to be the next request OF:
    /// the pane must be running. How that delivery happens is the turn's own
    /// business and is the ONE difference between pane kinds - a morpheus pane's
    /// harness drains its steering handle before the next request of the same
    /// turn ([`super::super::agents_dispatch`], `pump_agents_pane_queued_requests`),
    /// while an ACP pane's turn is one prompt, so the message goes out the
    /// moment that prompt completes, before the pane ever reports idle
    /// (`serve_agents_pane_user_queues`). Both read as "my message became the
    /// pane's next request", which is why the dialog offers the row for both.
    ///
    /// A pane that is NOT running (its bound history is replaying, or its
    /// session is being compacted) has no loop to be next from: the pick
    /// degrades to "next agent loop", and the toast says which one it became
    /// instead of leaving the message in a queue nothing would drain.
    pub(in crate::app) fn enqueue_pane_message(
        &mut self,
        pane_id: u64,
        target: QueueTarget,
        text: String,
    ) {
        if text.trim().is_empty() {
            return;
        }
        self.record_user_input(&text);
        let Some(split) = either_split_mut(&mut self.agents_split, &mut self.parked_agents_split)
        else {
            return;
        };
        let Some(index) = split.pane_index_by_id(pane_id) else {
            return;
        };
        let Some(pane) = split.panes.get_mut(index) else {
            return;
        };
        let delivered_as_request = target == QueueTarget::NextRequest && pane.running;
        if delivered_as_request {
            pane.queued.next_request.push_back(text);
        } else {
            pane.queued.next_loop.push_back(text.into());
        }
        let agent = pane.agent.clone();
        // The toast is the ONLY feedback a "next loop" message gets (it
        // does not echo into the pane until its turn starts), so it names
        // the pane and the delivery it actually got.
        let what = if delivered_as_request {
            "queued for its next request"
        } else {
            "queued for its next loop"
        };
        self.toast_state.show(ToastOptions {
            title: Some("Queued".into()),
            message: format!("{agent}: {what}"),
            variant: ToastVariant::Info,
            duration_ms: 3000,
        });
    }

    /// Submit the prompt text as a user message.
    ///
    /// Normally this starts a fresh agent loop right away. But when an
    /// EDITED queued message is outstanding (the hint armed by Queue Actions
    /// → Edit), the message MUST return to its slot in the queue instead of
    /// being treated as a direct provider input - otherwise submitting it
    /// right as the loop ends (status already Idle) would jump ahead of
    /// everything still queued. The queue chain then resumes in FIFO order:
    /// leftover "next request" messages are promoted and the head of "next
    /// agent loop" starts, honoring the queue-actions hold via the deferred
    /// start flag.
    pub(in crate::app) fn submit_prompt_message(&mut self, text: String) {
        // A manual `/compact` owns the session context. Queue the prompt
        // instead of starting a loop alongside it - the compaction's
        // snapshots and errors must stay attributable to it. The deferred
        // start fires from `pump_queued_messages` once `CompactOnDemand`
        // clears the guard.
        if self.manual_compaction_active {
            let target = match &self.edit_requeue_hint {
                Some(h) if Some(&h.session_id) == self.state.current_session_id.as_ref() => h.queue,
                _ => {
                    self.edit_requeue_hint = None;
                    QueueTarget::NextLoop
                }
            };
            self.enqueue_pending_message(target, text);
            self.edit_hold_queue = None;
            if let Some(queue) = self.state.current_pending_queues_mut() {
                queue.resume_when_idle = true;
            }
            return;
        }
        let target = match &self.edit_requeue_hint {
            // Only a hint belonging to the CURRENT session rewrites the
            // submit path; stale cross-session hints are dropped below.
            Some(h) if Some(&h.session_id) == self.state.current_session_id.as_ref() => h.queue,
            _ => {
                // Plain submission (no edited message in flight here).
                self.edit_requeue_hint = None;
                self.edit_hold_queue = None;
                self.record_user_input(&text);
                self.start_agent_loop(text);
                return;
            }
        };
        // An edited queued message carries text only; drop any pending
        // images so they cannot leak onto an unrelated later turn.
        self.pending_user_images.clear();
        self.enqueue_pending_message(target, text);
        // The edited message is back in its slot: the head-edit hold ends
        // here - the chain may consume it again.
        self.edit_hold_queue = None;

        if self.state.status != SessionStatus::Idle {
            return;
        }
        if self.queue_actions_hold_active() {
            // Deliveries are on hold: let the pump promote and start the
            // chain once the hold expires.
            if let Some(queue) = self.state.current_pending_queues_mut() {
                queue.resume_when_idle = true;
            }
            return;
        }
        let Some(id) = self.state.current_session_id.clone() else {
            return;
        };
        self.resume_pending_chain(&id);
    }
}
