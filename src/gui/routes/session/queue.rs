use std::collections::VecDeque;

use gpui::{Context, Div, Entity, Subscription, Task, Window, div, prelude::*, px};
use morpheus::{
    github::issues::MainAgentReport,
    harness::{Mode, queued_input::QUEUED_ACTIONS_GRACE},
};

use super::Chat;
use crate::{
    component::prompt::{Delivery, Prompt, Submitted},
    component::toast::{Toast, ToastVariant},
    theme::Theme,
    ui::button,
    util::selectable::Text,
};

pub(super) struct Entry {
    id: usize,
    pub(super) text: String,
    pub(super) images: Vec<Vec<u8>>,
    pub(super) mode: Mode,
    issue: Option<Box<MainAgentReport>>,
}

struct Edit {
    id: usize,
    prompt: Entity<Prompt>,
    _submission: Subscription,
}

#[derive(Default)]
pub(super) struct Queue {
    requests: VecDeque<Entry>,
    turns: VecDeque<Entry>,
    next_id: usize,
    actions: Option<usize>,
    grace: Option<Task<()>>,
    edit: Option<Edit>,
    in_flight: Option<usize>,
    deferred: bool,
}

impl Queue {
    pub(super) fn clear(&mut self) {
        *self = Self {
            next_id: self.next_id,
            ..Self::default()
        };
    }

    pub(super) fn deferred(&self) -> bool {
        self.deferred
    }

    pub(super) fn is_empty(&self) -> bool {
        self.turns.is_empty() && self.requests.is_empty()
    }

    fn get(&self, id: usize) -> Option<&Entry> {
        self.turns
            .iter()
            .chain(&self.requests)
            .find(|entry| entry.id == id)
    }

    fn take(&mut self, id: usize) -> Option<Entry> {
        for queue in [&mut self.turns, &mut self.requests] {
            if let Some(index) = queue.iter().position(|entry| entry.id == id) {
                return queue.remove(index);
            }
        }
        None
    }

    pub(super) fn enqueue(
        &mut self,
        text: String,
        images: Vec<Vec<u8>>,
        mode: Mode,
        delivery: Delivery,
    ) {
        self.push(text, images, mode, delivery, None);
    }

    fn push(
        &mut self,
        text: String,
        images: Vec<Vec<u8>>,
        mode: Mode,
        delivery: Delivery,
        issue: Option<Box<MainAgentReport>>,
    ) {
        self.next_id += 1;
        let queue = match delivery {
            Delivery::Turn => &mut self.turns,
            Delivery::Request => &mut self.requests,
        };
        queue.push_back(Entry {
            id: self.next_id,
            text,
            images,
            mode,
            issue,
        });
    }

    pub(super) fn end_turn(&mut self, resume: bool, promote_requests: bool) {
        self.in_flight = None;
        if promote_requests {
            self.turns.append(&mut self.requests);
        }
        self.deferred = resume && !(self.turns.is_empty() && self.requests.is_empty());
    }

    pub(super) fn pop_deferred(&mut self) -> Option<Entry> {
        if self.hard_hold() || !self.deferred {
            return None;
        }
        let queue = if self.requests.is_empty() {
            &mut self.turns
        } else {
            &mut self.requests
        };
        if queue
            .front()
            .is_some_and(|head| self.edit.as_ref().is_some_and(|edit| edit.id == head.id))
        {
            return None;
        }
        self.deferred = false;
        queue.pop_front()
    }

    fn hard_hold(&self) -> bool {
        self.actions.is_some() || self.grace.is_some()
    }
}

impl Chat {
    pub(super) fn enqueue_github_report(
        &mut self,
        report: MainAgentReport,
        cx: &mut Context<Self>,
    ) {
        self.queue.push(
            report.report.title(),
            Vec::new(),
            report.mode,
            Delivery::Turn,
            Some(Box::new(report)),
        );
        if self.compaction.is_some() || self.changing_worktree {
            self.queue.deferred = true;
        }
        cx.notify();
    }

    pub(super) fn can_queue(&self) -> bool {
        self.turn.as_ref().is_some_and(|turn| !turn.stopping)
            || self
                .compaction
                .as_ref()
                .is_some_and(|compact| !compact.stopping)
    }

    pub(super) fn request_mode(&self) -> Option<Mode> {
        self.turn
            .as_ref()
            .filter(|turn| !turn.stopping && turn.queued_input.is_some())
            .map(|turn| turn.mode)
    }

    pub(super) fn enqueue(
        &mut self,
        text: String,
        images: Vec<Vec<u8>>,
        mode: Mode,
        delivery: Delivery,
        cx: &mut Context<Self>,
    ) {
        let delivery = if delivery == Delivery::Request
            && images.is_empty()
            && self.request_mode() == Some(mode)
        {
            Delivery::Request
        } else {
            Delivery::Turn
        };
        self.queue.enqueue(text, images, mode, delivery);
        if self.compaction.is_some() {
            self.queue.deferred = true;
        }
        self.pump_queue(cx);
        cx.notify();
    }

    pub(super) fn acknowledge_request(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(id) = self.queue.in_flight.take() {
            debug_assert!(self.queue.get(id).is_some_and(|entry| entry.text == text));
            self.queue.take(id);
            if self.queue.actions == Some(id) {
                self.queue.actions = None;
            }
        }
        self.record_submission(text, &[], cx);
        self.pump_queue(cx);
    }

    pub(super) fn end_queue_turn(&mut self, resume: bool, cx: &mut Context<Self>) {
        let promote_requests = !self.is_agent_pane || !resume;
        self.queue.end_turn(resume, promote_requests);
        self.pump_queue(cx);
    }

    pub(super) fn clear_queue(&mut self) {
        if let Some(input) = self
            .turn
            .as_ref()
            .and_then(|turn| turn.queued_input.as_ref())
        {
            // Keep any acknowledgement already on its way to the GUI visible in
            // the transcript. Everything still in the shared channel is removed.
            input.clear();
        }
        self.queue.clear();
    }

    pub(super) fn pump_queue(&mut self, cx: &mut Context<Self>) {
        let held = self.queue.hard_hold();
        let editing = self.queue.edit.as_ref().map(|edit| edit.id);
        if let Some(turn) = &self.turn {
            if let Some(input) = &turn.queued_input {
                input.set_hold(held);
                if !held
                    && !turn.stopping
                    && self.queue.in_flight.is_none()
                    && let Some(head) = self.queue.requests.front()
                    && editing != Some(head.id)
                {
                    self.queue.in_flight = Some(head.id);
                    input.push(head.text.clone());
                }
            }
            return;
        }
        while !self.is_busy()
            && let Some(entry) = self.queue.pop_deferred()
        {
            if let Some(issue) = entry.issue {
                match self.start_main_github_report(*issue, cx) {
                    Ok(()) => break,
                    Err(error) => {
                        self.toast(Toast::new(error, ToastVariant::Error).title("Issues"), cx);
                        self.queue.deferred = !self.queue.is_empty();
                    }
                }
            } else {
                self.start_submission(entry.text, entry.images, entry.mode, None, cx);
                break;
            }
        }
    }
}

pub(super) trait QueueOwner: Sized + 'static {
    fn pending(&self) -> &Queue;
    fn pending_mut(&mut self) -> &mut Queue;
    fn pump(&mut self, cx: &mut Context<Self>);
    fn focus_composer(&self, window: &mut Window, cx: &mut gpui::App);
    fn queue_busy(&self) -> bool;
    fn accepts_request(&self, entry: &Entry) -> bool;

    fn retract_request(&mut self, id: usize) -> bool {
        self.pending().get(id).is_some()
    }

    fn dismiss_queue(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(edit) = &self.pending().edit
            && edit.prompt.read(cx).is_focused(window)
        {
            self.cancel_queue_edit(window, cx);
            return true;
        }
        if self.pending_mut().actions.take().is_some() {
            self.pump(cx);
            cx.notify();
            return true;
        }
        false
    }

    fn set_queue_actions(&mut self, id: usize, cx: &mut Context<Self>) {
        if self.pending().get(id).is_none() {
            return;
        }
        if self.pending().actions == Some(id) {
            self.pending_mut().actions = None;
        } else {
            self.pending_mut().actions = Some(id);
            self.pending_mut().grace = Some(cx.spawn(async move |chat, cx| {
                cx.background_executor().timer(QUEUED_ACTIONS_GRACE).await;
                let _ = chat.update(cx, |chat, cx| {
                    chat.pending_mut().grace = None;
                    chat.pump(cx);
                    cx.notify();
                });
            }));
        }
        self.pump(cx);
        cx.notify();
    }

    /// An entry stays in its position while edited, including when a turn
    /// ends and moves unconsumed requests behind the queued turns.
    fn edit_queue_entry(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending().edit.is_some() || !self.retract_request(id) {
            return;
        }
        let Some(entry) = self.pending().get(id).filter(|entry| entry.issue.is_none()) else {
            return;
        };
        let text = entry.text.clone();
        let prompt = cx.new(|cx| {
            let mut field = Prompt::multiline_field("Queued message", cx);
            field.set_text(text, cx);
            field
        });
        prompt.read(cx).focus_handle(cx).focus(window, cx);
        let submission = cx.subscribe_in(
            &prompt,
            window,
            move |chat, _, Submitted(text, _), window, cx| {
                chat.save_queue_edit(id, text.clone(), window, cx);
            },
        );
        self.pending_mut().edit = Some(Edit {
            id,
            prompt,
            _submission: submission,
        });
        self.pending_mut().actions = None;
        self.pump(cx);
        cx.notify();
    }

    fn save_queue_edit(
        &mut self,
        id: usize,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pending = self.pending_mut();
        for queue in [&mut pending.turns, &mut pending.requests] {
            if let Some(entry) = queue.iter_mut().find(|entry| entry.id == id) {
                if text.trim().is_empty() && entry.images.is_empty() {
                    return;
                }
                entry.text = text;
                break;
            }
        }
        self.cancel_queue_edit(window, cx);
    }

    fn cancel_queue_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_mut().edit = None;
        self.focus_composer(window, cx);
        self.pump(cx);
        cx.notify();
    }

    fn remove_queue_entry(&mut self, id: usize, cx: &mut Context<Self>) {
        if self.retract_request(id) {
            self.pending_mut().take(id);
        }
        self.pending_mut().actions = None;
        self.pump(cx);
        cx.notify();
    }

    fn move_queue_entry(&mut self, id: usize, to_request: bool, cx: &mut Context<Self>) {
        let allowed = !to_request
            || self
                .pending()
                .get(id)
                .is_some_and(|entry| self.accepts_request(entry));
        if allowed
            && self.retract_request(id)
            && let Some(entry) = self.pending_mut().take(id)
        {
            if to_request {
                self.pending_mut().requests.push_back(entry);
            } else {
                self.pending_mut().turns.push_back(entry);
            }
        }
        self.pending_mut().actions = None;
        self.pump(cx);
        cx.notify();
    }

    fn render_queue(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let count = self.pending().requests.len() + self.pending().turns.len();
        if count == 0 {
            return None;
        }
        let rows = self
            .pending()
            .requests
            .iter()
            .map(|entry| (entry, true))
            .chain(self.pending().turns.iter().map(|entry| (entry, false)));
        Some(
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .gap(px(4.))
                .mb(px(8.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(theme.muted)
                                .child(format!("Queued ({count})")),
                        )
                        .when(!self.queue_busy() && !self.pending().deferred, |header| {
                            header.child(button(theme, "resume-queue", "Run queue").on_click(
                                cx.listener(|chat, _, _, cx| {
                                    chat.pending_mut().deferred = true;
                                    chat.pump(cx);
                                    cx.notify();
                                }),
                            ))
                        }),
                )
                .child(
                    div()
                        .id("queued-messages")
                        .max_h(px(160.))
                        .overflow_y_scroll()
                        .children(
                            rows.map(|(entry, request)| {
                                self.queue_entry(theme, entry, request, cx)
                            }),
                        ),
                ),
        )
    }

    fn queue_entry(
        &self,
        theme: &Theme,
        entry: &Entry,
        request: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = entry.id;
        let label = if request { "Next request" } else { "Next turn" };
        let row = div().flex().flex_col().gap(px(4.)).py(px(4.));
        if let Some(edit) = self.pending().edit.as_ref().filter(|edit| edit.id == id) {
            let prompt = edit.prompt.clone();
            return row.child(edit.prompt.clone()).child(
                div()
                    .flex()
                    .gap(px(6.))
                    .child(button(theme, ("save-queued", id), "Save").on_click(
                        move |_, window, cx| {
                            prompt.update(cx, |prompt, cx| prompt.submit(window, cx))
                        },
                    ))
                    .child(button(theme, ("cancel-queued", id), "Cancel").on_click(
                        cx.listener(|chat, _, window, cx| chat.cancel_queue_edit(window, cx)),
                    )),
            );
        }
        let text = if entry.text.trim().is_empty() {
            "[image]"
        } else {
            entry.text.as_str()
        };
        row.child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.muted)
                        .flex_shrink_0()
                        .child(label),
                )
                .child(div().flex_1().min_w_0().truncate().child(Text::new(
                    theme,
                    ("queued-message", id),
                    text.to_owned(),
                )))
                .child(
                    button(theme, ("manage-queued", id), "Actions").on_click(
                        cx.listener(move |chat, _, _, cx| chat.set_queue_actions(id, cx)),
                    ),
                ),
        )
        .when(self.pending().actions == Some(id), |row| {
            row.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .when(
                        entry.issue.is_none() && self.pending().edit.is_none(),
                        |actions| {
                            actions.child(button(theme, ("edit-queued", id), "Edit").on_click(
                                cx.listener(move |chat, _, window, cx| {
                                    chat.edit_queue_entry(id, window, cx)
                                }),
                            ))
                        },
                    )
                    .child(button(theme, ("delete-queued", id), "Remove").on_click(
                        cx.listener(move |chat, _, _, cx| chat.remove_queue_entry(id, cx)),
                    ))
                    .when(request || self.accepts_request(entry), |actions| {
                        actions.child(
                            button(
                                theme,
                                ("move-queued", id),
                                if request { "Next turn" } else { "Next request" },
                            )
                            .on_click(cx.listener(
                                move |chat, _, _, cx| chat.move_queue_entry(id, !request, cx),
                            )),
                        )
                    }),
            )
        })
    }
}

impl QueueOwner for Chat {
    fn pending(&self) -> &Queue {
        &self.queue
    }

    fn pending_mut(&mut self) -> &mut Queue {
        &mut self.queue
    }

    fn pump(&mut self, cx: &mut Context<Self>) {
        self.pump_queue(cx);
    }

    fn focus_composer(&self, window: &mut Window, cx: &mut gpui::App) {
        self.focus_prompt(window, cx);
    }

    fn queue_busy(&self) -> bool {
        self.is_busy()
    }

    fn accepts_request(&self, entry: &Entry) -> bool {
        entry.issue.is_none() && entry.images.is_empty() && self.request_mode() == Some(entry.mode)
    }

    /// Taking from the shared queue under the actions hold also proves the
    /// harness has not already consumed this entry.
    fn retract_request(&mut self, id: usize) -> bool {
        if self.queue.in_flight != Some(id) {
            return true;
        }
        let pending = self
            .turn
            .as_ref()
            .and_then(|turn| turn.queued_input.as_ref())
            .zip(self.queue.get(id))
            .is_some_and(|(input, entry)| input.remove(&entry.text));
        if pending {
            self.queue.in_flight = None;
        }
        pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unacknowledged_native_requests_follow_queued_turns() {
        let mut queue = Queue::default();
        queue.enqueue("next turn".into(), Vec::new(), Mode::Build, Delivery::Turn);
        queue.enqueue(
            "undelivered".into(),
            Vec::new(),
            Mode::Build,
            Delivery::Request,
        );
        let request = queue.requests.front().unwrap().id;
        queue.in_flight = Some(request);
        queue.end_turn(true, true);
        assert_eq!(queue.in_flight, None);
        assert_eq!(queue.pop_deferred().unwrap().text, "next turn");
        queue.end_turn(true, true);
        let entry = queue.pop_deferred().unwrap();
        assert_eq!(entry.id, request);
        assert_eq!(entry.text, "undelivered");
    }

    #[test]
    fn deferred_start_waits_for_actions_and_the_grace_window() {
        let mut queue = Queue::default();
        queue.enqueue("held".into(), Vec::new(), Mode::Build, Delivery::Turn);
        queue.actions = Some(queue.turns.front().unwrap().id);
        queue.end_turn(true, true);
        assert!(queue.pop_deferred().is_none());
        queue.grace = Some(Task::ready(()));
        queue.actions = None;
        assert!(queue.pop_deferred().is_none());
        queue.grace = None;
        assert_eq!(queue.pop_deferred().unwrap().text, "held");
    }

    #[test]
    fn pane_requests_go_first_after_success_and_stay_queued_on_error() {
        let mut queue = Queue::default();
        queue.enqueue("next turn".into(), Vec::new(), Mode::Build, Delivery::Turn);
        queue.enqueue(
            "next request".into(),
            Vec::new(),
            Mode::Build,
            Delivery::Request,
        );
        queue.end_turn(true, false);
        assert_eq!(queue.pop_deferred().unwrap().text, "next request");
        queue.end_turn(false, true);
        assert!(queue.pop_deferred().is_none());
        assert_eq!(queue.turns.front().unwrap().text, "next turn");
    }
}
