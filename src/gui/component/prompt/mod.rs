mod attachments;
mod input;
mod layout;
mod mode_preview;
mod models;
mod send_button;
pub(crate) mod voice_button;

use std::{
    cell::RefCell,
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    App, CursorStyle, Div, EntityId, EventEmitter, FocusHandle, FontWeight, MouseButton, Pixels,
    Stateful, Window, div, ease_in_out, prelude::*, px,
};

use morpheus::{
    harness::Mode,
    skill_command::{self, SkillEntry},
    util::{
        edit_history::{EditHistory, EditKind, RedoOutcome, UndoOutcome},
        word_ops::{find_word_end, find_word_start},
    },
};

use attachments::Attachment;
use layout::{Editor, LINE_HEIGHT, Layout};
use models::Draft;

use crate::{
    component::agent_logo,
    keymap::{OpenAgentConfig, RunCommand},
    theme,
    ui::{
        model_picker::ModelPicker,
        slash_menu::{Command, Entry, Menu},
    },
};

/// Whether live voice input is compiled in.
const VOICE_AVAILABLE: bool = cfg!(feature = "listen");

const TAB_HEIGHT: Pixels = px(28.);
const TAB_LIFT: Pixels = px(8.);
const TAB_TRANSITION: Duration = Duration::from_millis(120);
const COMPOSER_INSET: Pixels = px(16.);

type ModelLabel = dyn Fn(Option<EntityId>, &App) -> String;
type InputHistory = dyn Fn(&App) -> Vec<String>;
type TurnStatus = dyn Fn(Option<EntityId>, &App) -> Option<Div>;

#[derive(Default)]
struct TabLift {
    hovered: bool,
    transition: Option<(Instant, Pixels)>,
}

impl TabLift {
    fn offset(&self, now: Instant) -> (Pixels, bool) {
        let target = if self.hovered { TAB_LIFT } else { px(0.) };
        if let Some((start, from)) = self.transition {
            let progress = now.duration_since(start).as_secs_f32() / TAB_TRANSITION.as_secs_f32();
            if progress < 1. {
                return (from + (target - from) * ease_in_out(progress), true);
            }
        }
        (target, false)
    }
}

pub(crate) struct Prompt {
    focus: FocusHandle,
    text: String,
    anchor: usize,
    caret: usize,
    marked: Option<Range<usize>>,
    layout: Option<Layout>,
    selecting: bool,
    busy: bool,
    queueable: bool,
    /// Whether the chat is running the one-shot correction of this draft.
    /// The band shows a spinner while it is, and Esc drops the request.
    correcting: bool,
    request_mode: Option<Mode>,
    menu: Menu,
    model_picker: ModelPicker,
    model_draft: Option<Draft>,
    preview_mode: Mode,
    external_primary: bool,
    primary_manager_available: bool,
    eye_preview: Rc<RefCell<mode_preview::PreviewState>>,
    field: Option<Field>,
    agent_modes: Option<&'static [Mode]>,
    target: Option<AgentTarget>,
    model_label: Option<Box<ModelLabel>>,
    turn_status: Option<Box<TurnStatus>>,
    /// Source of the sent-message texts for ↑/↓ history browsing. Only the
    /// chat prompt gets one; form and dialog fields have no message history.
    input_history: Option<Rc<InputHistory>>,
    history_index: Option<usize>,
    history: EditHistory,
    /// Images attached to the draft, shown as thumbnails above the editor and
    /// sent with the turn (the main agent's, or the delegated pane's when one
    /// owns the prompt). Only prompts opted in by
    /// [`Self::with_image_attachments`] accept them.
    images: Vec<Attachment>,
    /// Whether pasted image locations and clipboard pixels become attachments.
    /// The main chat prompt opts in; form, dialog and agent-pane fields do not,
    /// so a path typed into those stays text.
    allow_images: bool,
    /// Skill discovery config + workspace cwd used by the `/skill:` menu and
    /// to resolve a picked skill into its prompt.
    skills: Option<(morpheus::setup::SkillsConfig, String)>,
    tab_lift: TabLift,
    /// Mirrors the chat's live voice session so the button shows its state.
    voice_active: bool,
    voice_processing: bool,
}

pub(crate) struct AgentTarget {
    pub(crate) id: EntityId,
    pub(crate) name: String,
    pub(crate) external: bool,
    pub(crate) modes: &'static [Mode],
    pub(crate) mode: Mode,
    pub(crate) busy: bool,
    pub(crate) queueable: bool,
    pub(crate) request_mode: Option<Mode>,
}

struct Field {
    placeholder: &'static str,
    masked: bool,
    multiline: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Delivery {
    Turn,
    Request,
}

pub(crate) struct Submitted(pub(crate) String, pub(crate) Delivery);
pub(crate) struct ModeChanged;
/// The band's correction control asked for the whole draft to be corrected.
/// The chat owns the model route, so the request leaves the composer as an
/// event instead of being run here.
pub(crate) struct CorrectRequested;
/// A picked `/skill:<name>` could not be resolved into a prompt.
pub(crate) struct SkillFailed(pub(crate) String);

/// The composer's microphone button asked the chat to toggle voice input.
pub(crate) struct VoiceToggleRequested;
/// The composer's stop button asked to interrupt the active agent loop.
pub(crate) struct StopRequested;

impl EventEmitter<Submitted> for Prompt {}
impl EventEmitter<ModeChanged> for Prompt {}
impl EventEmitter<CorrectRequested> for Prompt {}
impl EventEmitter<SkillFailed> for Prompt {}
impl EventEmitter<VoiceToggleRequested> for Prompt {}
impl EventEmitter<StopRequested> for Prompt {}

impl Prompt {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        cx.on_release(|prompt, cx| prompt.eye_preview.borrow_mut().release(cx))
            .detach();
        Self {
            focus: cx.focus_handle(),
            text: String::new(),
            anchor: 0,
            caret: 0,
            marked: None,
            layout: None,
            selecting: false,
            busy: false,
            queueable: false,
            correcting: false,
            request_mode: None,
            menu: Menu::default(),
            model_picker: ModelPicker::default(),
            model_draft: None,
            preview_mode: Mode::Build,
            external_primary: false,
            primary_manager_available: true,
            eye_preview: Rc::default(),
            field: None,
            agent_modes: None,
            target: None,
            model_label: None,
            turn_status: None,
            input_history: None,
            history_index: None,
            history: EditHistory::new(),
            images: Vec::new(),
            allow_images: false,
            skills: None,
            tab_lift: TabLift::default(),
            voice_active: false,
            voice_processing: false,
        }
    }

    fn apply_skills(&mut self, config: morpheus::setup::SkillsConfig, cwd: String) {
        self.menu.set_skills(skill_command::entries(&config, &cwd));
        self.skills = Some((config, cwd));
    }

    /// Enable the `/skill:` menu and skill resolution for this prompt.
    pub(crate) fn with_skills(
        mut self,
        config: morpheus::setup::SkillsConfig,
        cwd: String,
    ) -> Self {
        self.apply_skills(config, cwd);
        self
    }

    /// Re-scan skills after settings or the working directory changed.
    pub(crate) fn refresh_skills(
        &mut self,
        config: morpheus::setup::SkillsConfig,
        cwd: String,
        cx: &mut Context<Self>,
    ) {
        self.apply_skills(config, cwd);
        cx.notify();
    }

    pub(crate) fn set_voice_state(&mut self, active: bool, processing: bool, cx: &mut Context<Self>) {
        if self.voice_active != active || self.voice_processing != processing {
            self.voice_active = active;
            self.voice_processing = processing;
            cx.notify();
        }
    }

    /// Byte offset of the caret in the draft.
    #[must_use]
    pub(crate) fn caret_pos(&self) -> usize {
        self.caret
    }

    /// Replace a byte range in the draft for a live voice transcript.
    ///
    /// Ignored while the model search owns the field or a masked input is
    /// active, so a late transcript cannot corrupt those drafts.
    pub(crate) fn voice_replace(&mut self, start: usize, end: usize, text: &str) -> bool {
        if self.model_draft.is_some()
            || self.masked()
            || start > end
            || end > self.text.len()
            || !self.text.is_char_boundary(start)
            || !self.text.is_char_boundary(end)
        {
            return false;
        }
        self.replace(start..end, text);
        true
    }

    pub(crate) fn with_model_label(
        mut self,
        label: impl Fn(Option<EntityId>, &App) -> String + 'static,
    ) -> Self {
        self.model_label = Some(Box::new(label));
        self
    }

    pub(crate) fn with_input_history(
        mut self,
        source: impl Fn(&App) -> Vec<String> + 'static,
    ) -> Self {
        self.input_history = Some(Rc::new(source));
        self
    }

    pub(crate) fn with_turn_status(
        mut self,
        status: impl Fn(Option<EntityId>, &App) -> Option<Div> + 'static,
    ) -> Self {
        self.turn_status = Some(Box::new(status));
        self
    }

    /// Accept pasted image locations and clipboard pixels as attachments,
    /// whether the draft goes to the main agent or to a delegated pane.
    pub(crate) fn with_image_attachments(mut self) -> Self {
        self.allow_images = true;
        self
    }

    pub(crate) fn field(
        placeholder: &'static str,
        text: String,
        masked: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut input = Self::new(cx);
        input.field = Some(Field {
            placeholder,
            masked,
            multiline: false,
        });
        input.text = text;
        input.caret = input.text.len();
        input.anchor = input.caret;
        input.history.seed(input.text.clone(), input.caret);
        input
    }

    pub(crate) fn multiline_field(placeholder: &'static str, cx: &mut Context<Self>) -> Self {
        let mut input = Self::field(placeholder, String::new(), false, cx);
        input.field.as_mut().unwrap().multiline = true;
        input
    }

    pub(crate) fn set_initial_mode(&mut self, mode: Mode) {
        self.preview_mode = if self.agent_modes.is_some() {
            mode_preview::pane_mode(mode)
        } else {
            morpheus::session::execution::primary_mode_for_harness(mode, self.external_primary)
        };
    }

    pub(crate) fn set_primary_harness(&mut self, external: bool, mode: Option<Mode>) -> Mode {
        self.menu.cancel_pending();
        self.external_primary = external;
        self.set_initial_mode(mode.unwrap_or(self.preview_mode));
        self.preview_mode
    }

    pub(crate) fn set_primary_manager_available(&mut self, available: bool) {
        self.primary_manager_available = available;
    }

    pub(crate) fn set_tab_focus(&mut self, enabled: bool) {
        self.focus = self.focus.clone().tab_stop(enabled);
    }

    pub(crate) fn agent(initial: Mode, external: bool, cx: &mut Context<Self>) -> Self {
        let mut prompt = Self::new(cx);
        prompt.agent_modes = Some(mode_preview::PANE_MODES);
        prompt.set_initial_mode(initial);
        prompt.menu.set_local_pane();
        prompt.menu.set_target(true, external);
        prompt.allow_images = true;
        prompt.field = Some(Field {
            placeholder: "Message the agent",
            masked: false,
            multiline: false,
        });
        prompt
    }

    pub(crate) fn set_agent_expanded(&mut self, expanded: bool, cx: &mut Context<Self>) {
        self.field = (!expanded).then_some(Field {
            placeholder: "Message the agent",
            masked: false,
            multiline: false,
        });
        self.layout = None;
        cx.notify();
    }

    pub(crate) fn mode(&self) -> Mode {
        self.target
            .as_ref()
            .map_or(self.preview_mode, |agent| agent.mode)
    }

    pub(crate) fn main_mode(&self) -> Mode {
        self.preview_mode
    }

    fn busy(&self) -> bool {
        self.target.as_ref().map_or(self.busy, |agent| agent.busy)
    }

    fn queueable(&self) -> bool {
        self.target
            .as_ref()
            .map_or(self.queueable, |agent| agent.queueable)
    }

    pub(crate) fn set_queueable(
        &mut self,
        queueable: bool,
        request_mode: Option<Mode>,
        cx: &mut Context<Self>,
    ) {
        self.queueable = queueable;
        self.request_mode = request_mode;
        cx.notify();
    }

    pub(crate) fn can_queue_request(&self) -> bool {
        let mode = self
            .target
            .as_ref()
            .map_or(self.request_mode, |agent| agent.request_mode);
        self.busy()
            && mode == Some(self.mode())
            && !self.text.trim().is_empty()
            && !self.has_composer_images()
            && self.menu.submit(&self.text).is_none()
    }

    pub(crate) fn target(&self) -> Option<EntityId> {
        self.target.as_ref().map(|agent| agent.id)
    }

    pub(crate) fn agent_modes(&self) -> &'static [Mode] {
        self.agent_modes.unwrap_or_default()
    }

    pub(crate) fn set_target(&mut self, target: Option<AgentTarget>, cx: &mut Context<Self>) {
        self.close_models();
        self.menu.cancel_pending();
        self.menu.set_target(
            target.is_some(),
            target.as_ref().is_some_and(|agent| agent.external),
        );
        self.target = target;
        cx.notify();
    }

    pub(crate) fn set_native_context(
        &mut self,
        commands: Vec<morpheus_agents::events::AgentCommand>,
        options: Vec<morpheus_agents::events::AgentConfigOption>,
        agent: String,
        loading: bool,
        cx: &mut Context<Self>,
    ) {
        self.menu
            .set_native_context(commands, options, agent, loading);
        cx.notify();
    }

    pub(crate) fn cancel_pending_catalog(&mut self) {
        self.menu.cancel_pending();
    }

    pub(crate) fn set_native_compaction(&mut self, supported: bool) {
        self.menu.set_native_compaction(supported);
    }

    pub(crate) fn set_target_busy(
        &mut self,
        busy: bool,
        queueable: bool,
        request_mode: Option<Mode>,
        cx: &mut Context<Self>,
    ) {
        if let Some(agent) = &mut self.target
            && (agent.busy != busy
                || agent.queueable != queueable
                || agent.request_mode != request_mode)
        {
            agent.busy = busy;
            agent.queueable = queueable;
            agent.request_mode = request_mode;
            cx.notify();
        }
    }

    pub(crate) fn agent_expanded(&self) -> bool {
        self.agent_modes.is_some() && self.field.is_none()
    }

    pub(crate) fn value(&self) -> &str {
        &self.text
    }

    pub(crate) fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.text.len();
    }

    pub(crate) fn clear_field(&mut self, cx: &mut Context<Self>) {
        self.set_text(String::new(), cx);
    }

    /// Replace the draft with `text` and put the caret at its end. Used by
    /// the slash menu to leave a command's hint typed, and by draft restores.
    /// Keeps the image attachments (only `clear_field` drops them) so
    /// prefilling never loses a draft's pictures.
    pub(crate) fn set_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.text = text.into();
        self.caret = self.text.len();
        self.anchor = self.caret;
        if self.text.is_empty() && self.target.is_none() {
            self.images.clear();
        }
        self.history.clear();
        self.history.seed(self.text.clone(), self.caret);
        self.history_index = None;
        self.reset_editing();
        cx.notify();
    }

    /// Replace the draft with the corrector's answer. The answer is one
    /// undoable step marked as a correction, so a single Ctrl+Z brings back
    /// the text the corrector replaced.
    pub(crate) fn apply_correction(&mut self, text: String, cx: &mut Context<Self>) {
        self.text = text;
        self.caret = self.text.len();
        self.anchor = self.caret;
        self.marked = None;
        self.layout = None;
        self.history_index = None;
        self.menu.input_changed();
        self.history.record_correction(self.text.clone(), self.caret);
        cx.notify();
    }

    pub(crate) fn set_correcting(&mut self, correcting: bool, cx: &mut Context<Self>) {
        if self.correcting != correcting {
            self.correcting = correcting;
            cx.notify();
        }
    }

    /// Step back one edit-history entry (Ctrl+Z). Consecutive typing coalesces
    /// into a single step, and a whole draft replacement is one step too.
    pub(super) fn undo(&mut self) {
        if self.history.undo() != UndoOutcome::Noop {
            self.apply_snapshot();
        }
    }

    /// Step forward again (Ctrl+Y / Ctrl+Shift+Z), reapplying the last undone
    /// edit.
    pub(super) fn redo(&mut self) {
        if self.history.redo() != RedoOutcome::Noop {
            self.apply_snapshot();
        }
    }

    /// Copy the history's mirrored state back into the live draft.
    fn apply_snapshot(&mut self) {
        let (text, caret, _) = self.history.snapshot();
        self.text = text.to_string();
        self.caret = caret.min(self.text.len());
        self.anchor = self.caret;
        self.marked = None;
        self.layout = None;
        self.history_index = None;
        self.menu.input_changed();
    }

    /// Record the post-mutation draft state so Ctrl+Z can walk back to it.
    pub(super) fn record_edit(&mut self, kind: EditKind) {
        self.history
            .record_text(self.text.clone(), self.caret, kind);
    }

    /// Replace the whole draft with a sent-message text (↑/↓ history).
    /// Recorded as one atomic step, like the TUI's history browsing.
    fn load_draft(&mut self, text: String) {
        self.text = text;
        self.caret = self.text.len();
        self.anchor = self.caret;
        self.marked = None;
        self.layout = None;
        self.menu.input_changed();
        self.record_edit(EditKind::Replace);
    }

    /// ↑ / Ctrl+↑: step back through the sent messages of the current session.
    pub(super) fn history_up(&mut self, cx: &App) {
        let Some(source) = self.input_history.as_ref() else {
            return;
        };
        let messages = source(cx);
        let Some(last) = messages.len().checked_sub(1) else {
            return;
        };
        // A carried index can point past a freshly opened session's history;
        // clamp it to the newest entry instead of indexing out of bounds.
        let index = self
            .history_index
            .map_or(last, |index| index.saturating_sub(1))
            .min(last);
        self.history_index = Some(index);
        self.load_draft(messages[index].clone());
    }

    /// ↓ / Ctrl+↓: step forward again, clearing the draft past the newest one.
    pub(super) fn history_down(&mut self, cx: &App) {
        let Some(index) = self.history_index else {
            return;
        };
        let messages = self
            .input_history
            .as_ref()
            .map_or_else(Vec::new, |source| source(cx));
        let next = index + 1;
        if next >= messages.len() {
            self.history_index = None;
            self.load_draft(String::new());
        } else {
            self.history_index = Some(next);
            self.load_draft(messages[next].clone());
        }
    }

    /// Ctrl+Backspace: delete the word (and any spaces) before the caret.
    pub(super) fn delete_word_before_cursor(&mut self) {
        if self.caret == 0 {
            return;
        }
        let start = find_word_start(&self.text, self.caret);
        if start < self.caret {
            self.replace(start..self.caret, "");
        }
    }

    /// Ctrl+← / Ctrl+→: jump to the neighbouring word boundary.
    pub(super) fn cursor_word_left(&mut self, extend_selection: bool) {
        let offset = find_word_start(&self.text, self.caret);
        self.move_caret(offset, extend_selection);
    }

    pub(super) fn cursor_word_right(&mut self, extend_selection: bool) {
        let offset = find_word_end(&self.text, self.caret);
        self.move_caret(offset, extend_selection);
    }

    fn masked(&self) -> bool {
        self.field.as_ref().is_some_and(|field| field.masked)
    }

    fn single_line(&self) -> bool {
        self.field.as_ref().is_some_and(|field| !field.multiline) || self.model_draft.is_some()
    }

    pub(crate) fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }

    pub(crate) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    pub(crate) fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    pub(crate) fn can_yield_focus(&self, window: &Window) -> bool {
        self.is_focused(window) && self.marked.is_none()
    }

    pub(crate) fn set_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        self.busy = busy;
        cx.notify();
    }

    fn cycle_mode_preview(&mut self, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        if let Some(agent) = &mut self.target {
            agent.mode = next_agent_mode(agent.modes, agent.mode);
        } else if let Some(modes) = self.agent_modes {
            self.preview_mode = next_agent_mode(modes, self.preview_mode);
        } else {
            self.preview_mode = morpheus::session::execution::next_primary_mode(
                self.preview_mode,
                self.external_primary,
                self.primary_manager_available,
            );
            morpheus::setup::Setup::load().set_mode_selection(self.preview_mode);
        }
        self.menu.cancel_pending();
        cx.emit(ModeChanged);
        cx.notify();
    }

    pub(crate) fn toggle_commands(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus(window, cx);
        if !self.close_models() {
            let text = if self.mode() == Mode::Command {
                ""
            } else {
                &self.text
            };
            self.menu.toggle(text);
        }
        cx.notify();
    }

    pub(crate) fn dismiss_commands(&mut self, cx: &mut Context<Self>) -> bool {
        let dismissed = self.close_models()
            || if self.mode() == Mode::Command {
                self.menu.is_forced() && self.menu.dismiss("")
            } else {
                self.menu.dismiss(&self.text)
            };
        if dismissed {
            cx.notify();
        }
        dismissed
    }

    pub(crate) fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.submit_with(Delivery::Turn, window, cx);
    }

    pub(crate) fn submit_with(
        &mut self,
        delivery: Delivery,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.marked.is_some() || (delivery == Delivery::Request && !self.can_queue_request()) {
            return;
        }

        if self.field.is_some() && self.agent_modes.is_none() {
            cx.emit(Submitted(self.text.clone(), Delivery::Turn));
            return;
        }

        if self.model_draft.is_some() {
            if let Some(model) = self.model_picker.selected(&self.text).cloned() {
                self.pick_model(model, window, cx);
            }
            return;
        }

        if self.mode() != Mode::Command || self.menu.is_forced() {
            if self.menu.waits_for_catalog(&self.text) {
                self.submit_after_catalog(window, cx);
                return;
            }
            if let Some((command, args)) = self.menu.submit(&self.text) {
                self.pick_entry(command, args.to_owned(), window, cx);
                return;
            }
        }
        if (self.busy() && !self.queueable())
            || (self.text.trim().is_empty() && !self.has_composer_images())
        {
            return;
        }

        let text = std::mem::take(&mut self.text);
        // The draft context ends here: sent text stays reachable through the
        // ↑/↓ message history, not the edit history.
        self.history.clear();
        self.history_index = None;
        self.reset_editing();
        cx.emit(Submitted(text, delivery));
        cx.notify();
    }

    fn submit_after_catalog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ready) = self.menu.wait_for_catalog(&self.text) else {
            return;
        };
        let draft = self.text.clone();
        let target = self.target();
        let mode = self.mode();
        cx.spawn_in(window, async move |view, cx| {
            if ready.await.is_err() {
                return;
            }
            let _ = cx.update(|window, cx| {
                view.update(cx, |prompt, cx| {
                    if prompt.text == draft
                        && prompt.target() == target
                        && prompt.mode() == mode
                        && prompt.marked.is_none()
                        && prompt.focus.is_focused(window)
                        && let Some((command, args)) = prompt.menu.deferred_submission(&draft)
                    {
                        prompt.pick_entry(command, args.to_owned(), window, cx);
                    }
                })
            });
        })
        .detach();
        cx.notify();
    }

    fn pick_entry(
        &mut self,
        entry: Entry,
        args: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match entry {
            Entry::Builtin(command) => self.pick(command, args, window, cx),
            Entry::Config(group) => {
                if self.menu.consumes_draft() {
                    self.clear_field(cx);
                }
                self.menu.dismiss(&self.text);
                window.dispatch_action(Box::new(OpenAgentConfig(group.target, cx.entity_id())), cx);
                cx.notify();
            }
            Entry::Native(command) if !self.busy() => {
                let name = command.name;
                let text = if args.is_empty() {
                    format!("/{name}")
                } else {
                    format!("/{name} {args}")
                };
                if args.is_empty() && command.input_hint.is_some() {
                    self.set_text(format!("{text} "), cx);
                    self.menu.dismiss(&self.text);
                    self.focus(window, cx);
                    return;
                }
                if self.menu.consumes_draft() {
                    self.clear_field(cx);
                }
                self.menu.dismiss(&self.text);
                cx.emit(Submitted(text, Delivery::Turn));
                cx.notify();
            }
            Entry::Native(_) => {}
            Entry::Skill(skill) => self.pick_skill(skill, window, cx),
        }
    }

    fn pick_skill(&mut self, skill: SkillEntry, window: &mut Window, cx: &mut Context<Self>) {
        let resolved = match &self.skills {
            Some((config, cwd)) => skill_command::resolve_prompt(config, cwd, &skill.name),
            None => Err(format!("Skill `{}` is not available.", skill.name)),
        };
        let prompt = match resolved {
            Ok(prompt) => prompt,
            Err(error) => {
                cx.emit(SkillFailed(error));
                cx.notify();
                return;
            }
        };
        if self.busy() && !self.queueable() {
            return;
        }
        if self.menu.consumes_draft() {
            self.text.clear();
            if self.target.is_none() {
                self.images.clear();
            }
            self.history.clear();
            self.history_index = None;
            self.reset_editing();
        }
        self.menu.dismiss(&self.text);
        self.focus(window, cx);
        cx.emit(Submitted(prompt, Delivery::Turn));
        cx.notify();
    }

    fn pick(
        &mut self,
        command: Command,
        args: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if command == Command::Skill {
            // `/skill` is the visible entry that leads into the `/skill:`
            // menu: pre-fill the colon so the skill list opens for picking.
            self.set_text(format!("/{}", skill_command::PREFIX), cx);
            self.focus(window, cx);
            return;
        }
        if self.menu.consumes_draft() {
            self.text.clear();
            if self.target.is_none() && command != Command::Issues {
                self.images.clear();
            }
            self.history.clear();
            self.history_index = None;
            self.reset_editing();
        }
        self.dispatch_command(command, args, window, cx);
    }

    fn dispatch_command(
        &mut self,
        command: Command,
        args: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.menu.dismiss(&self.text);
        window.dispatch_action(Box::new(RunCommand(command, args, cx.entity_id())), cx);
        cx.notify();
    }

    fn reset_editing(&mut self) {
        self.anchor = 0;
        self.caret = 0;
        self.marked = None;
        self.layout = None;
        self.selecting = false;
        self.menu.input_changed();
    }

    fn has_composer_images(&self) -> bool {
        self.mode() != Mode::Command && self.has_images()
    }

    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }

    fn current_layout(&self) -> Option<&Layout> {
        self.layout.as_ref().filter(|layout| {
            if self.masked() {
                layout.text.len() == self.text.len()
            } else {
                layout.text.as_ref() == self.text
            }
        })
    }

    fn render_input(&self, id: &'static str, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = theme::current(cx);
        div()
            .id(id)
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .flex()
            .flex_col()
            .text_size(px(15.))
            .text_color(theme.text)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_scroll(cx.listener(Self::scroll))
            .children(self.render_attachments(cx))
            .child(Editor(cx.entity()))
    }

    fn render_commands(
        &self,
        theme: crate::theme::Theme,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement> {
        if self.mode() == Mode::Command && !self.menu.is_forced() {
            return None;
        }
        let view = cx.entity().downgrade();
        let dismiss_view = view.clone();
        self.menu
            .render(
                theme,
                &self.text,
                (window.viewport_size().height - px(218.)).min(px(294.)),
                move |command, _, window, cx| {
                    let _ = view.update(cx, |prompt, cx| {
                        // A click during IME composition must not pick a
                        // command, matching the `submit` guard.
                        if prompt.marked.is_some() {
                            return;
                        }
                        let args = prompt
                            .menu
                            .submit(&prompt.text)
                            .filter(|(typed, _)| *typed == command)
                            .map_or("", |(_, args)| args)
                            .to_owned();
                        prompt.pick_entry(command, args, window, cx);
                    });
                },
            )
            .map(|menu| {
                menu.on_mouse_down_out(move |_, _, cx| {
                    let _ = dismiss_view.update(cx, |prompt, cx| {
                        prompt.dismiss_commands(cx);
                    });
                })
            })
    }

    fn render_composer(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *theme::current(cx);
        let searching = self.model_draft.is_some();
        let focused = !searching && self.focus.is_focused(window);
        let can_send = !searching
            && (!self.busy()
                || self.queueable()
                || self.menu.waits_for_catalog(&self.text)
                || self.menu.submit(&self.text).is_some())
            && (!self.text.trim().is_empty() || self.has_composer_images());
        // Apply italics to the resolved family so the system font fallback retains the style.
        let font = window.text_style().font();
        let text_system = cx.text_system();
        let label_font = text_system
            .get_font_for_id(text_system.resolve_font(&font))
            .unwrap_or(font)
            .italic();
        let badge = theme::mode_badge(self.mode(), &theme);
        let footer = div()
            .flex()
            .items_center()
            .justify_between()
            .flex_shrink_0()
            .mt(px(6.))
            .h(px(36.))
            .child(
                div()
                    .rounded(px(6.))
                    .bg(badge.background)
                    .px(px(6.))
                    .py(px(1.))
                    .line_height(px(18.))
                    .text_size(px(13.))
                    .font(label_font)
                    .font_weight(FontWeight::BOLD)
                    .text_color(badge.text)
                    .child(mode_preview::label(self.mode())),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .min_w_0()
                    .gap(px(8.))
                    .children(self.target.as_ref().map(|agent| {
                        agent_logo::with_tooltip(
                            &agent.name,
                            agent_logo::display(&theme, &agent.name, px(18.))
                                .id("prompt-agent")
                                .min_w_0()
                                .truncate(),
                        )
                    }))
                    .when(can_send && self.can_queue_request(), |actions| {
                        actions.child(
                            crate::ui::button(&theme, "queue-request", "Next request").on_click(
                                cx.listener(|prompt, _, window, cx| {
                                    prompt.submit_with(Delivery::Request, window, cx);
                                }),
                            ),
                        )
                    })
                    .when(!searching && VOICE_AVAILABLE, |actions| {
                        actions.child(voice_button::render(
                            &theme,
                            self.voice_active,
                            self.voice_processing,
                            theme::mode_accent(self.mode(), &theme),
                            cx.listener(|prompt, _, window, cx| {
                                prompt.focus(window, cx);
                                cx.emit(VoiceToggleRequested);
                            }),
                        ))
                    })
                    .when(can_send && self.busy() && self.queueable(), |actions| {
                        actions.child(
                            crate::ui::button(&theme, "queue-prompt", "Next turn").on_click(
                                cx.listener(|prompt, _, window, cx| prompt.submit(window, cx)),
                            ),
                        )
                    })
                    .when(self.busy() && self.queueable(), |actions| {
                        actions.child(send_button::render_stop(
                            &theme,
                            cx.listener(|_, _, _, cx| cx.emit(StopRequested)),
                        ))
                    })
                    .when(!self.busy() && can_send, |actions| {
                        actions.child(send_button::render(
                            &theme,
                            cx.listener(|prompt, _, window, cx| prompt.submit(window, cx)),
                        ))
                    }),
            );

        let input = if let Some(draft) = &self.model_draft {
            self.render_draft(draft, cx)
        } else {
            self.render_input("prompt", cx)
        };
        let input = input
            .relative()
            .w_full()
            .min_w_0()
            .px(COMPOSER_INSET)
            .pt(px(18.))
            .pb(px(8.))
            .rounded(px(16.))
            .border_1()
            .border_color(theme.prompt.border(focused))
            .bg(theme.prompt.fill)
            .child(footer);

        div()
            .flex()
            .flex_col()
            .w_full()
            .children(self.render_turn_status(COMPOSER_INSET + px(1.), cx))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .w_full()
                    .pt(TAB_HEIGHT)
                    .child(self.render_tab(&theme, window, cx))
                    .child(input),
            )
    }

    fn render_turn_status(&self, inset: Pixels, cx: &App) -> Option<Stateful<Div>> {
        let status = self.turn_status.as_ref()?(self.target(), cx)?;
        Some(
            div()
                .id("turn-status")
                .px(inset)
                .pb(px(7.))
                .line_height(px(16.))
                .text_size(px(12.))
                .child(status),
        )
    }

    fn render_tab(
        &self,
        theme: &theme::Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (offset, animating) = self.tab_lift.offset(Instant::now());
        if animating {
            window.request_animation_frame();
        }
        let label = self
            .model_label
            .as_ref()
            .map(|label| label(self.target(), cx));
        // Keep the hover region fixed and the tab flush with the editor as it lifts.
        div()
            .id("composer-tab")
            .absolute()
            .top(-TAB_LIFT)
            .left(COMPOSER_INSET)
            .right(COMPOSER_INSET)
            .h(TAB_HEIGHT + TAB_LIFT)
            .when(self.model_label.is_some(), |tab| {
                tab.on_hover(cx.listener(|prompt, hovered: &bool, _, cx| {
                    if prompt.tab_lift.hovered != *hovered {
                        let now = Instant::now();
                        let (from, _) = prompt.tab_lift.offset(now);
                        prompt.tab_lift.hovered = *hovered;
                        prompt.tab_lift.transition = Some((now, from));
                        cx.notify();
                    }
                }))
            })
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .h(TAB_HEIGHT + offset)
                    .rounded_t(px(16.))
                    .border_t_1()
                    .border_l_1()
                    .border_r_1()
                    .border_color(theme.prompt.border(false))
                    .bg(theme.prompt.fill)
                    .px(px(14.))
                    .text_size(px(11.))
                    .line_height(px(16.))
                    .text_color(theme.muted)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(self.render_band_controls(theme, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_align(gpui::TextAlign::Right)
                            .children(label.map(|label| {
                                // Clip at the final width instead of truncating during text measurement.
                                div()
                                    .w_full()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(label)
                            })),
                    ),
            )
    }

    /// The band's controls, left to right on the strip above the input: the
    /// `/models` command's own spelling, which runs that command's dispatch
    /// so it lands where typing it would, and the whole-draft correction.
    /// Compact versions of the sidebar's segmented controls, muted at rest
    /// and highlighted on hover.
    fn render_band_controls(
        &self,
        theme: &theme::Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (muted, text, hover) = (theme.muted, theme.text, theme.hover);
        let control = move |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .cursor_pointer()
                .px(px(8.))
                .py(px(2.))
                .rounded(px(5.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(muted)
                .hover(move |style| style.bg(hover).text_color(text))
                .child(label)
        };
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(7.))
            .bg(theme.menu)
            .text_size(px(11.))
            .line_height(px(14.))
            .child(control("band-models", "/models").on_click(cx.listener(
                |prompt, _, window, cx| {
                    prompt.focus(window, cx);
                    prompt.dispatch_command(Command::Models, String::new(), window, cx);
                },
            )))
            .child(if self.correcting {
                div()
                    .id("band-correct-running")
                    .px(px(8.))
                    .py(px(2.))
                    .child(crate::component::spinner::spinner(theme.muted, 12.))
                    .into_any_element()
            } else {
                control("band-correct", "correct")
                    .on_click(cx.listener(|prompt, _, window, cx| {
                        prompt.focus(window, cx);
                        cx.emit(CorrectRequested);
                    }))
                    .into_any_element()
            })
            .child(control("band-shortcuts", "shortcuts").on_click(cx.listener(
                |_, _, window, cx| {
                    window.dispatch_action(Box::new(crate::keymap::ToggleShortcuts), cx);
                },
            )))
    }
}

fn next_agent_mode(modes: &[Mode], current: Mode) -> Mode {
    let index = modes.iter().position(|mode| *mode == current).unwrap_or(0);
    modes[(index + 1) % modes.len()]
}

impl Render for Prompt {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *theme::current(cx);
        if let Some(field) = &self.field
            && self.model_draft.is_none()
        {
            let input = self
                .render_input("route-input", cx)
                .min_w_0()
                .relative()
                .px(px(12.))
                .py(px(8.))
                .rounded(px(8.))
                .bg(theme.prompt.fill)
                .border_1()
                .border_color(theme.prompt.border(self.focus.is_focused(window)))
                .when(self.text.is_empty(), |input| {
                    input.child(
                        div()
                            .absolute()
                            .top(px(8.))
                            .left(px(13.))
                            .text_size(px(14.))
                            .line_height(LINE_HEIGHT)
                            .text_color(theme.muted)
                            .child(field.placeholder),
                    )
                })
                .into_any_element();
            if self.agent_modes.is_none() {
                return input;
            }
            let badge = theme::mode_badge(self.mode(), &theme);
            return div()
                .flex()
                .flex_col()
                .children(self.render_commands(theme, window, cx))
                .children(self.render_turn_status(px(13.), cx))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(div().flex_1().min_w_0().child(input))
                        .child(
                            crate::ui::button(
                                &theme,
                                "pane-mode",
                                mode_preview::label(self.mode()),
                            )
                            .bg(badge.background)
                            .font_weight(FontWeight::BOLD)
                            .text_color(badge.text)
                            .on_click(cx.listener(
                                |prompt, _, window, cx| {
                                    prompt.cycle_mode_preview(cx);
                                    prompt.focus(window, cx);
                                },
                            )),
                        )
                        .when(self.can_queue_request(), |editor| {
                            editor.child(
                                crate::ui::button(&theme, "queue-pane-request", "Next request")
                                    .on_click(cx.listener(|prompt, _, window, cx| {
                                        prompt.submit_with(Delivery::Request, window, cx);
                                    })),
                            )
                        }),
                )
                .into_any_element();
        }
        let searching = self.model_draft.is_some();
        let composer = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .when(!searching, |prompt| {
                prompt.children(self.render_commands(theme, window, cx))
            })
            .child(self.render_composer(window, cx))
            .when(searching, |prompt| {
                prompt.child(self.render_models(window, cx))
            });
        let cycle = cx.listener(|prompt, _, window, cx| {
            prompt.cycle_mode_preview(cx);
            prompt.focus(window, cx);
        });
        let preview = mode_preview::render(
            self.eye_preview.clone(),
            self.mode(),
            window.viewport_size().width < px(640.),
            window,
            cx,
            cycle,
        );
        div()
            .flex()
            .items_end()
            .gap(px(8.))
            .min_h_0()
            .min_w_0()
            .child(preview)
            .child(composer)
            .into_any_element()
    }
}
