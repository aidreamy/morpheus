//! Voice input for the TUI: microphone capture plus live transcription.
//!
//! A worker thread owns the [`Recorder`] and calls the resident STT daemon
//! (`morpheus-sttd`) with snapshots of the audio as it grows. The last
//! transcript replaces the live text in the prompt while the user speaks; a
//! short pause ends the utterance, committing that text so the next utterance
//! is appended after it. The same worker reports low-band levels every tick;
//! the prompt-row equalizer follows them.

use std::time::Duration;

#[cfg(feature = "listen")]
use std::sync::Arc;
#[cfg(feature = "listen")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "listen")]
use std::time::Instant;

use ratatui::buffer::Buffer;

#[cfg(feature = "listen")]
use crate::component::agent_spinner_bass::AgentSpinnerBass;
use crate::component::prompt::PromptView;
use crate::theme::Theme;
use morpheus_tui::core::lib::rgba::RGBA;

/// Equalizer bars requested from the bass spinner.
pub const VOICE_BARS: usize = 8;

/// How often the worker samples the microphone levels.
const LEVEL_TICK: Duration = Duration::from_millis(33);
/// How often a live transcript is requested while recording.
const LIVE_TRANSCRIBE_EVERY: Duration = Duration::from_millis(1_200);
/// Minimum audio before the first live transcription.
const MIN_LIVE_AUDIO: Duration = Duration::from_millis(600);
/// New audio needed between two live transcriptions.
const MIN_NEW_AUDIO: Duration = Duration::from_millis(500);
/// Recent audio sampled to tell speech from silence.
const ACTIVITY_WINDOW: Duration = Duration::from_millis(50);
/// Silence that ends the current utterance.
const ENDPOINT_SILENCE: Duration = Duration::from_millis(600);
/// RMS level at which an utterance starts.
const SPEECH_START_RMS: f32 = 0.015;
/// Fraction of the utterance peak below which a frame counts as quiet.
const QUIET_RATIO: f32 = 0.12;

const AVAILABLE: bool = cfg!(feature = "listen");

/// Energy-based endpoint detector: tracks the peak of an utterance and signals
/// when a long enough quiet period ends it.
struct EndpointDetector {
    active: bool,
    peak: f32,
    quiet: Duration,
}

impl EndpointDetector {
    const fn new() -> Self {
        Self {
            active: false,
            peak: 0.0,
            quiet: Duration::ZERO,
        }
    }

    /// Feed the current level and elapsed time; returns `true` when the
    /// utterance ends.
    fn observe(&mut self, rms: f32, elapsed: Duration) -> bool {
        if !self.active {
            if rms >= SPEECH_START_RMS {
                self.active = true;
                self.peak = rms;
                self.quiet = Duration::ZERO;
            }
            return false;
        }
        self.peak = self.peak.max(rms);
        let threshold = (self.peak * QUIET_RATIO).max(SPEECH_START_RMS);
        if rms >= threshold {
            self.quiet = Duration::ZERO;
            return false;
        }
        self.quiet += elapsed;
        if self.quiet < ENDPOINT_SILENCE {
            return false;
        }
        self.active = false;
        self.peak = 0.0;
        self.quiet = Duration::ZERO;
        true
    }
}

#[cfg(feature = "listen")]
enum VoiceEvent {
    Levels(Vec<f32>),
    Transcript(String),
    Commit(String),
    Finished(Result<String, String>),
}

/// Work handed from the capture loop to the transcription thread.
#[cfg(feature = "listen")]
enum Job {
    Live(morpheus::listen::Recording),
    /// Ends the current utterance; its transcript is committed and later
    /// transcripts start after this audio.
    Endpoint(morpheus::listen::Recording),
    /// Ends the session once its transcript arrives.
    Final(morpheus::listen::Recording),
}

#[cfg(feature = "listen")]
struct Session {
    stop: Arc<AtomicBool>,
    rx: std::sync::mpsc::Receiver<VoiceEvent>,
}

/// Voice-input state attached to the App.
pub struct VoiceState {
    enabled: bool,
    #[cfg(feature = "listen")]
    session: Option<Session>,
    #[cfg(feature = "listen")]
    bass: Option<AgentSpinnerBass>,
    #[cfg(feature = "listen")]
    levels: Vec<f32>,
    /// Byte position in the prompt where the live transcript starts.
    live_anchor: usize,
    /// The live transcript currently inserted at `live_anchor`.
    live_text: String,
    /// The last full transcript for the audio since the last commit.
    last_transcript: String,
    /// Prefix of the segment transcript the user already edited or deleted.
    /// Later transcripts are stripped of it so the removed speech is not
    /// inserted again.
    consumed: String,
}

impl Default for VoiceState {
    fn default() -> Self {
        Self {
            enabled: false,
            #[cfg(feature = "listen")]
            session: None,
            #[cfg(feature = "listen")]
            bass: None,
            #[cfg(feature = "listen")]
            levels: vec![0.0; VOICE_BARS],
            live_anchor: 0,
            live_text: String::new(),
            last_transcript: String::new(),
            consumed: String::new(),
        }
    }
}

impl Drop for VoiceState {
    fn drop(&mut self) {
        #[cfg(feature = "listen")]
        if let Some(session) = &self.session {
            session.stop.store(true, Ordering::Relaxed);
        }
    }
}

impl VoiceState {
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.enabled
    }

    /// Whether a worker is still running (recording or finalizing the stop).
    #[must_use]
    pub fn is_busy(&self) -> bool {
        #[cfg(feature = "listen")]
        {
            self.session.is_some()
        }
        #[cfg(not(feature = "listen"))]
        {
            false
        }
    }

    pub fn toggle(&mut self, prompt: &mut PromptView) {
        if !AVAILABLE {
            let _ = prompt;
            return;
        }
        #[cfg(feature = "listen")]
        {
            if self.enabled {
                self.stop();
                return;
            }
            if self.session.is_some() {
                return;
            }
            self.enabled = true;
            self.live_anchor = prompt.cursor_pos;
            self.live_text.clear();
            self.last_transcript.clear();
            self.consumed.clear();
            self.levels = vec![0.0; VOICE_BARS];
            self.session = Some(spawn_worker());
        }
    }

    fn stop(&mut self) {
        self.enabled = false;
        #[cfg(feature = "listen")]
        if let Some(session) = &self.session {
            session.stop.store(true, Ordering::Relaxed);
        }
    }

    /// Apply worker events to the prompt; returns an error to show as a toast.
    pub fn tick(&mut self, prompt: &mut PromptView) -> Option<String> {
        #[cfg(feature = "listen")]
        {
            let mut finished = None;
            let mut error = None;
            let events: Vec<VoiceEvent> = self
                .session
                .as_ref()
                .map(|session| session.rx.try_iter().collect())
                .unwrap_or_default();
            for event in events {
                match event {
                    VoiceEvent::Levels(levels) => self.levels = levels,
                    VoiceEvent::Transcript(text) => self.apply_live(prompt, &text),
                    VoiceEvent::Commit(text) => self.commit_live(prompt, &text),
                    VoiceEvent::Finished(result) => {
                        finished = Some(result);
                        break;
                    }
                }
            }
            if let Some(result) = finished {
                match result {
                    Ok(text) => self.apply_live(prompt, &text),
                    Err(message) => error = Some(message),
                }
                self.live_text.clear();
                self.last_transcript.clear();
                self.consumed.clear();
                self.enabled = false;
                self.session = None;
                self.levels = vec![0.0; VOICE_BARS];
                if let Some(spinner) = &mut self.bass {
                    spinner.set_bass_levels(None);
                }
            }
            error
        }
        #[cfg(not(feature = "listen"))]
        {
            let _ = prompt;
            None
        }
    }

    /// Replace the previous live transcript with `text`, preserving the rest
    /// of the draft. If the user changed the text under the live range, the
    /// insertion restarts at the current cursor and everything the previous
    /// transcript contributed is marked as consumed.
    fn apply_live(&mut self, prompt: &mut PromptView, text: &str) {
        if text.is_empty() {
            return;
        }
        let live_len = self.live_text.len();
        let intact = self.live_anchor + live_len <= prompt.input.len()
            && prompt
                .input
                .get(self.live_anchor..self.live_anchor + live_len)
                == Some(self.live_text.as_str());
        if !intact {
            // The user edited or deleted the live range, so it now belongs to
            // them. Keep its transcript out of later transcripts of this
            // segment.
            self.consumed = self.last_transcript.clone();
            self.live_anchor = prompt.cursor_pos;
            self.live_text.clear();
        } else if live_len == 0 && prompt.cursor_pos != self.live_anchor {
            // The previous utterance was committed and the user moved the
            // cursor (or typed); start the new utterance where they are.
            self.live_anchor = prompt.cursor_pos;
        }
        // The worker transcribes the whole segment so far, so every new
        // transcript repeats the audio already consumed. Write only the part
        // that has not been consumed yet.
        let to_insert = match text.strip_prefix(&self.consumed) {
            Some(rest) => rest.trim_start(),
            None => text,
        };
        let preceded_by_word = prompt
            .input
            .get(..self.live_anchor)
            .and_then(|prefix| prefix.chars().next_back())
            .is_some_and(|prev| !prev.is_whitespace());
        let starts_with_word = to_insert
            .chars()
            .next()
            .is_some_and(|first| first.is_alphanumeric());
        let insert = if preceded_by_word && starts_with_word {
            format!(" {to_insert}")
        } else {
            to_insert.to_string()
        };
        let replace_len = self.live_text.len();
        if insert.is_empty() && replace_len == 0 {
            // Nothing new to write; avoid moving the cursor or recording an
            // edit.
            self.last_transcript.clear();
            self.last_transcript.push_str(text);
            return;
        }
        if prompt.replace_range(self.live_anchor, self.live_anchor + replace_len, &insert) {
            self.live_text = insert;
        }
        self.last_transcript.clear();
        self.last_transcript.push_str(text);
    }

    /// Freeze the current utterance in the prompt so the next one is appended
    /// after it.
    fn commit_live(&mut self, prompt: &mut PromptView, text: &str) {
        self.apply_live(prompt, text);
        self.live_anchor += self.live_text.len();
        self.live_text.clear();
        self.last_transcript.clear();
        self.consumed.clear();
    }

    /// Advance the equalizer animation by `ticks` 30-fps frames.
    pub fn advance(&mut self, ticks: u32) {
        #[cfg(feature = "listen")]
        if let Some(spinner) = &mut self.bass {
            for _ in 0..ticks {
                spinner.advance();
            }
        }
        #[cfg(not(feature = "listen"))]
        let _ = ticks;
    }

    /// Draw the voice equalizer at the shared spinner row position.
    pub fn render_spinner(
        &mut self,
        buf: &mut Buffer,
        x: u16,
        y: u16,
        theme: &Theme,
        color: RGBA,
    ) {
        #[cfg(feature = "listen")]
        {
            let levels = self.levels.clone();
            let spinner = self.bass.get_or_insert_with(|| {
                let mut spinner = AgentSpinnerBass::new("", theme);
                spinner.set_mode_color(color);
                spinner
            });
            spinner.set_mode_color(color);
            spinner.set_bass_levels(Some(levels));
            spinner.render(buf, x, y);
        }
        #[cfg(not(feature = "listen"))]
        let _ = (buf, x, y, theme, color);
    }
}

/// Use the latest live transcript when a committing pass returns no text.
#[cfg(feature = "listen")]
fn or_previous(text: String, previous: &mut String) -> String {
    if text.trim().is_empty() {
        std::mem::take(previous)
    } else {
        text
    }
}

#[cfg(feature = "listen")]
fn spawn_worker() -> Session {
    let (tx, rx) = std::sync::mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = Arc::clone(&stop);
    std::thread::spawn(move || {
        run_worker(tx, stop_thread);
    });
    Session { stop, rx }
}

#[cfg(feature = "listen")]
fn run_worker(tx: std::sync::mpsc::Sender<VoiceEvent>, stop: Arc<AtomicBool>) {
    use morpheus::listen::{ListenError, Recorder};

    let recorder = match Recorder::start() {
        Ok(recorder) => recorder,
        Err(error) => {
            let _ = tx.send(VoiceEvent::Finished(Err(error.to_string())));
            return;
        }
    };
    let sample_rate = recorder.sample_rate();
    let min_new_samples = ((u64::from(sample_rate) * MIN_NEW_AUDIO.as_millis() as u64) / 1000)
        .max(1) as usize;

    // Transcription runs on its own thread: a slow Whisper pass must never
    // stall the level loop, or the equalizer freezes between requests.
    let (job_tx, job_rx) = std::sync::mpsc::channel::<Job>();
    // Whether the transcription thread is busy; live snapshots are skipped
    // while it is, so stale requests never pile up.
    let busy = Arc::new(AtomicBool::new(false));
    // Set when the transcription thread ends the session (final result or error).
    let done = Arc::new(AtomicBool::new(false));
    let busy_transcriber = Arc::clone(&busy);
    let done_transcriber = Arc::clone(&done);
    let stop_transcriber = Arc::clone(&stop);
    let transcribe_tx = tx.clone();
    std::thread::spawn(move || {
        use morpheus::daemon::stt::SttClient;

        let client = SttClient::new();
        let transcribe_slice = |slice: &[f32], sample_rate: u32| {
            if slice.is_empty() {
                Ok(String::new())
            } else {
                client
                    .transcribe(slice, sample_rate)
                    .map(|result| result.text)
            }
        };
        let mut last_text = String::new();
        let mut segment_base = 0usize;
        while let Ok(job) = job_rx.recv() {
            // A stop request drops queued live and endpoint work: `Final`
            // transcribes everything from the uncommitted base.
            if !matches!(&job, Job::Final(_)) && stop_transcriber.load(Ordering::Relaxed) {
                continue;
            }
            let (recording, endpoint) = match job {
                Job::Live(recording) => (recording, false),
                Job::Endpoint(recording) => (recording, true),
                Job::Final(recording) => {
                    let total = recording.samples().len();
                    let base = segment_base.min(total);
                    let result =
                        transcribe_slice(&recording.samples()[base..], recording.sample_rate())
                            .map(|text| or_previous(text, &mut last_text));
                    let _ = transcribe_tx.send(VoiceEvent::Finished(result));
                    done_transcriber.store(true, Ordering::Relaxed);
                    return;
                }
            };

            let total = recording.samples().len();
            let base = segment_base.min(total);
            let slice = &recording.samples()[base..];
            busy_transcriber.store(true, Ordering::Relaxed);
            let outcome = transcribe_slice(slice, recording.sample_rate());
            busy_transcriber.store(false, Ordering::Relaxed);
            match outcome {
                Ok(text) if !endpoint => {
                    if text.trim().is_empty() || text == last_text {
                        continue;
                    }
                    last_text = text.clone();
                    if !stop_transcriber.load(Ordering::Relaxed) {
                        let _ = transcribe_tx.send(VoiceEvent::Transcript(text));
                    }
                }
                Ok(text) => {
                    // A stop request leaves the audio to `Final`, which still
                    // starts at the uncommitted base.
                    if stop_transcriber.load(Ordering::Relaxed) {
                        continue;
                    }
                    let text = or_previous(text, &mut last_text);
                    segment_base = total;
                    last_text.clear();
                    let _ = transcribe_tx.send(VoiceEvent::Commit(text));
                }
                Err(error) => {
                    let _ = transcribe_tx.send(VoiceEvent::Finished(Err(error)));
                    done_transcriber.store(true, Ordering::Relaxed);
                    return;
                }
            }
        }
    });

    let mut last_transcribe = Instant::now()
        .checked_sub(LIVE_TRANSCRIBE_EVERY)
        .unwrap_or_else(Instant::now);
    let mut last_samples = 0usize;
    let mut detector = EndpointDetector::new();
    let mut last_tick = Instant::now();

    while !stop.load(Ordering::Relaxed) && !done.load(Ordering::Relaxed) {
        std::thread::sleep(LEVEL_TICK);
        if stop.load(Ordering::Relaxed) || done.load(Ordering::Relaxed) {
            break;
        }
        let now = Instant::now();
        let elapsed = now.duration_since(last_tick);
        last_tick = now;
        let _ = tx.send(VoiceEvent::Levels(recorder.bass_levels(VOICE_BARS)));
        let rms = recorder.recent_rms(ACTIVITY_WINDOW);
        if detector.observe(rms, elapsed) {
            if let Some(snapshot) = recorder.snapshot() {
                last_samples = snapshot.samples().len();
                last_transcribe = Instant::now()
                    .checked_sub(LIVE_TRANSCRIBE_EVERY)
                    .unwrap_or_else(Instant::now);
                if job_tx.send(Job::Endpoint(snapshot)).is_err() {
                    break;
                }
            }
            continue;
        }
        if last_transcribe.elapsed() < LIVE_TRANSCRIBE_EVERY
            || busy.load(Ordering::Relaxed)
        {
            continue;
        }
        let Some(snapshot) = recorder.snapshot() else {
            continue;
        };
        let new_samples = snapshot.samples().len().saturating_sub(last_samples);
        if snapshot.duration() < MIN_LIVE_AUDIO || new_samples < min_new_samples {
            continue;
        }
        last_transcribe = Instant::now();
        last_samples = snapshot.samples().len();
        if job_tx.send(Job::Live(snapshot)).is_err() {
            break;
        }
    }

    // Error already reported by the transcription thread; dropping the
    // recorder ends capture.
    if done.load(Ordering::Relaxed) {
        return;
    }
    match recorder.stop() {
        Ok(recording) => {
            let _ = job_tx.send(Job::Final(recording));
        }
        Err(ListenError::NoAudio) => {
            let _ = tx.send(VoiceEvent::Finished(Ok(String::new())));
        }
        Err(error) => {
            let _ = tx.send(VoiceEvent::Finished(Err(error.to_string())));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{EndpointDetector, VoiceState};
    use crate::component::prompt::PromptView;
    use std::time::Duration;

    fn delete_all(prompt: &mut PromptView) {
        while !prompt.input.is_empty() {
            prompt.backspace();
        }
    }

    #[test]
    fn deleted_live_text_does_not_reappear() {
        let mut state = VoiceState::default();
        let mut prompt = PromptView::new();

        // First utterance is transcribed and inserted into the prompt.
        state.apply_live(&mut prompt, "olá");
        assert_eq!(prompt.input, "olá");

        // The user manually deletes the inserted text.
        delete_all(&mut prompt);

        // A later transcription of the accumulated audio still contains the
        // old utterance; it must not reappear in the prompt.
        state.apply_live(&mut prompt, "olá mundo");
        assert_eq!(prompt.input, "mundo");
        assert!(!prompt.input.contains("olá"));
    }

    #[test]
    fn deleted_live_text_stays_gone_across_later_transcripts() {
        let mut state = VoiceState::default();
        let mut prompt = PromptView::new();

        state.apply_live(&mut prompt, "olá");
        delete_all(&mut prompt);

        // Every later transcript is cumulative and still starts with the
        // deleted text, so all of them must be stripped.
        state.apply_live(&mut prompt, "olá mundo");
        state.apply_live(&mut prompt, "olá mundo feliz");
        assert_eq!(prompt.input, "mundo feliz");
        assert!(!prompt.input.contains("olá"));
    }

    #[test]
    fn deleting_again_consumes_the_latest_transcript() {
        let mut state = VoiceState::default();
        let mut prompt = PromptView::new();

        state.apply_live(&mut prompt, "olá");
        delete_all(&mut prompt);
        state.apply_live(&mut prompt, "olá mundo");
        delete_all(&mut prompt);

        state.apply_live(&mut prompt, "olá mundo feliz");
        assert_eq!(prompt.input, "feliz");
    }

    #[test]
    fn intact_live_range_still_replaces_with_full_transcript() {
        let mut state = VoiceState::default();
        let mut prompt = PromptView::new();

        state.apply_live(&mut prompt, "olá");
        state.apply_live(&mut prompt, "olá mundo");
        assert_eq!(prompt.input, "olá mundo");
    }

    #[test]
    fn live_transcript_preserves_untouched_draft() {
        let mut state = VoiceState::default();
        let mut prompt = PromptView::new();

        prompt.type_char('x');
        state.live_anchor = prompt.cursor_pos;

        state.apply_live(&mut prompt, "olá");
        state.apply_live(&mut prompt, "olá mundo");
        assert_eq!(prompt.input, "x olá mundo");
    }

    #[test]
    fn pause_commits_then_appends_next_utterance() {
        let mut state = VoiceState::default();
        let mut prompt = PromptView::new();

        state.apply_live(&mut prompt, "olá");
        state.commit_live(&mut prompt, "olá");
        assert_eq!(prompt.input, "olá");

        state.apply_live(&mut prompt, "mundo");
        state.apply_live(&mut prompt, "mundo feliz");
        assert_eq!(prompt.input, "olá mundo feliz");
    }

    #[test]
    fn commit_after_delete_keeps_deleted_text_out() {
        let mut state = VoiceState::default();
        let mut prompt = PromptView::new();

        state.apply_live(&mut prompt, "olá");
        delete_all(&mut prompt);
        state.commit_live(&mut prompt, "olá mundo");
        assert_eq!(prompt.input, "mundo");

        state.apply_live(&mut prompt, "tudo bem");
        assert_eq!(prompt.input, "mundo tudo bem");
    }

    #[test]
    fn new_utterance_follows_cursor_after_commit() {
        let mut state = VoiceState::default();
        let mut prompt = PromptView::new();

        state.apply_live(&mut prompt, "olá");
        state.commit_live(&mut prompt, "olá");

        prompt.type_char('x');
        state.apply_live(&mut prompt, "mundo");
        assert_eq!(prompt.input, "oláx mundo");
    }

    #[test]
    fn empty_transcript_does_not_change_the_prompt() {
        let mut state = VoiceState::default();
        let mut prompt = PromptView::new();

        state.apply_live(&mut prompt, "olá");
        state.apply_live(&mut prompt, "");
        assert_eq!(prompt.input, "olá");

        state.commit_live(&mut prompt, "");
        assert_eq!(prompt.input, "olá");
    }

    #[test]
    fn detector_ignores_levels_below_speech_threshold() {
        let mut detector = EndpointDetector::new();
        let tick = Duration::from_millis(50);

        for _ in 0..20 {
            assert!(!detector.observe(0.005, tick));
        }
    }

    #[test]
    fn detector_ends_utterance_after_enough_silence() {
        let mut detector = EndpointDetector::new();
        let tick = Duration::from_millis(50);

        assert!(!detector.observe(0.05, tick));
        // A short pause does not end the utterance...
        assert!(!detector.observe(0.001, tick));
        assert!(!detector.observe(0.001, tick));
        // ...and speech resets the quiet timer.
        assert!(!detector.observe(0.05, tick));

        let mut ended = false;
        for _ in 0..12 {
            if detector.observe(0.001, tick) {
                ended = true;
                break;
            }
        }
        assert!(ended);
        // Once ended, quiet stays silent and a new utterance can start.
        assert!(!detector.observe(0.001, tick));
        assert!(!detector.observe(0.05, tick));
    }
}
