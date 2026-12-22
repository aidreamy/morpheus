//! Live voice input shared by every UI: microphone capture, endpoint
//! detection and the speech-to-text daemon client.
//!
//! [`VoiceSession`] runs the capture loop on a worker thread and streams
//! [`VoiceEvent`]s to its consumer: low-band levels for an equalizer, live
//! transcripts, committed utterance transcripts and the final result.
//! [`VoiceDraft`] holds the prompt-side state that places those transcripts
//! into an editable draft while preserving the user's own edits.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use crate::prompt_correction::Corrector;

use super::{
    Recorder, Recording,
    speech::{MIN_RMS, SpeechActivity, vad_model_override},
};

/// Number of low-band levels reported with each tick.
pub const LEVEL_BARS: usize = 8;

/// How often the worker samples the microphone levels.
const LEVEL_TICK: Duration = Duration::from_millis(33);
/// How often a live transcript is requested while recording.
const LIVE_TRANSCRIBE_EVERY: Duration = Duration::from_millis(1_200);
/// Minimum audio before the first live transcription.
const MIN_LIVE_AUDIO: Duration = LIVE_TRANSCRIBE_EVERY;
/// New audio needed between two live transcriptions.
const MIN_NEW_AUDIO: Duration = Duration::from_millis(500);
/// Recent audio sampled to tell speech from silence.
const ACTIVITY_WINDOW: Duration = Duration::from_millis(50);
/// Silence that ends the current utterance.
const ENDPOINT_SILENCE: Duration = Duration::from_millis(900);
/// Fraction of the utterance peak below which a frame counts as quiet.
const QUIET_RATIO: f32 = 0.03;

/// Events streamed by a [`VoiceSession`].
pub enum VoiceEvent {
    /// Low-band equalizer levels for the current audio window.
    Levels(Vec<f32>),
    /// The recognizer or prompt corrector is processing an utterance.
    Processing(bool),
    /// Transcript of the uncommitted audio recorded so far.
    Transcript(String),
    /// Transcript of an utterance ended by a pause.
    Commit(Utterance),
    /// The session ended; `Ok` carries the final uncommitted transcript.
    Finished(Result<Utterance, String>),
}

/// Final speech recognition and its optional correction.
#[derive(Default)]
pub struct Utterance {
    raw: String,
    corrected: Option<String>,
}

impl Utterance {
    fn finish(
        raw: String,
        corrector: Option<&Corrector>,
        events: &Sender<VoiceEvent>,
        cancel: &CancellationToken,
    ) -> Self {
        let corrected = corrector.filter(|_| !raw.is_empty()).and_then(|corrector| {
            // Keep a usable draft visible while the correction route runs.
            events.send(VoiceEvent::Transcript(raw.clone())).ok()?;
            let cancelled = Arc::new(AtomicBool::new(false));
            crate::assembly::agent_runtime().block_on(async {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => {
                        cancelled.store(true, Ordering::Relaxed);
                        None
                    }
                    result = corrector.correct_text(&raw, &cancelled) => {
                        result.ok().map(|text| text.trim().to_owned()).filter(|text| !text.is_empty())
                    }
                }
            })
        });
        Self { raw, corrected }
    }
}

/// Work handed from the capture loop to the transcription thread.
enum Job {
    Live(Recording),
    /// Ends the current utterance; its transcript is committed and later
    /// transcripts start after this audio.
    Endpoint(Recording),
    /// Ends the session once its transcript arrives.
    Final(Recording),
}

/// A running live voice-input session.
///
/// Dropping the session stops its worker. The worker also ends on its own
/// when the final result or an error arrives.
pub struct VoiceSession {
    stop: Arc<AtomicBool>,
    events: Receiver<VoiceEvent>,
    cancel: CancellationToken,
}

impl VoiceSession {
    /// Open the default input device and start a worker session.
    ///
    /// A capture error is delivered as [`VoiceEvent::Finished`] with `Err`, so
    /// callers only need to poll events and surface the failure.
    #[must_use]
    pub fn start() -> Self {
        Self::start_with_correction(None)
    }

    /// Start dictation with the session's optional prompt correction route.
    #[must_use]
    pub fn start_with_correction(corrector: Option<Corrector>) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_worker = Arc::clone(&stop);
        let cancel = CancellationToken::new();
        let worker_cancel = cancel.clone();
        std::thread::spawn(move || {
            run_worker(tx, stop_worker, corrector, worker_cancel);
        });
        Self {
            stop,
            events: rx,
            cancel,
        }
    }

    /// Ask the worker to stop; the final transcript arrives as
    /// [`VoiceEvent::Finished`].
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// Collect the events ready since the last call.
    #[must_use]
    pub fn events(&self) -> Vec<VoiceEvent> {
        self.events.try_iter().collect()
    }
}

impl Drop for VoiceSession {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.stop();
    }
}

/// Tracks speech and silence to detect the end of an utterance.
struct EndpointDetector {
    active_for: Duration,
    peak: f32,
    quiet: Duration,
}

impl EndpointDetector {
    const fn new() -> Self {
        Self {
            active_for: Duration::ZERO,
            peak: 0.0,
            quiet: Duration::ZERO,
        }
    }

    /// Feed the current level and elapsed time; returns `true` when the
    /// utterance ends.
    fn observe(&mut self, rms: f32, elapsed: Duration) -> bool {
        let threshold = if self.active_for.is_zero() {
            if rms >= MIN_RMS {
                self.peak = rms;
            }
            MIN_RMS
        } else {
            self.peak = self.peak.max(rms);
            (self.peak * QUIET_RATIO).max(MIN_RMS)
        };
        self.observe_speech(rms >= threshold, elapsed)
    }

    /// Feed a frame-level speech decision from Silero VAD; returns `true`
    /// when the utterance ends after enough non-speech audio.
    fn observe_speech(&mut self, speech: bool, elapsed: Duration) -> bool {
        if self.active_for.is_zero() {
            if speech {
                self.active_for = elapsed;
                self.quiet = Duration::ZERO;
            }
            return false;
        }
        self.active_for += elapsed;
        if speech {
            self.quiet = Duration::ZERO;
            return false;
        }
        self.quiet += elapsed;
        if self.quiet < ENDPOINT_SILENCE {
            return false;
        }
        *self = Self::new();
        true
    }
}

/// Replacement requested by [`VoiceDraft`] on a draft buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftEdit {
    /// Byte offset where the replacement starts.
    pub start: usize,
    /// Byte offset where the replacement ends.
    pub end: usize,
    /// Text to write in `start..end`.
    pub text: String,
}

/// Prompt-side state for live transcripts.
///
/// Tracks the live range inserted in a draft and the transcript prefix the
/// user already edited or deleted, so later cumulative transcripts never
/// bring removed speech back and new utterances are appended after existing
/// text.
#[derive(Default)]
pub struct VoiceDraft {
    /// Byte position in the draft where the live transcript starts.
    anchor: usize,
    /// The live transcript currently inserted at `anchor`.
    live_text: String,
    /// The last full transcript for the audio since the last commit.
    last_transcript: String,
    /// Prefix of the segment transcript the user already edited or deleted.
    consumed: String,
}

impl VoiceDraft {
    /// Place a new live transcript in `draft` at the tracked range or cursor.
    ///
    /// Returns the replacement the caller must apply to its buffer, or `None`
    /// when the transcript adds nothing to write.
    pub fn apply_live(
        &mut self,
        draft: &str,
        cursor: usize,
        transcript: &str,
    ) -> Option<DraftEdit> {
        if transcript.is_empty() {
            return None;
        }
        self.replace_live(draft, cursor, transcript)
    }

    fn live_range_is_intact(&self, draft: &str) -> bool {
        draft.get(self.anchor..self.anchor + self.live_text.len()) == Some(self.live_text.as_str())
    }

    fn replace_live(&mut self, draft: &str, cursor: usize, transcript: &str) -> Option<DraftEdit> {
        let live_len = self.live_text.len();
        if !self.live_range_is_intact(draft) {
            // The user edited or deleted the live range, so it now belongs to
            // them. Keep its transcript out of later transcripts of this
            // segment.
            self.consumed = self.last_transcript.clone();
            self.anchor = cursor;
            self.live_text.clear();
        } else if live_len == 0 && cursor != self.anchor {
            // The previous utterance was committed and the user moved the
            // cursor (or typed); start the new utterance where they are.
            self.anchor = cursor;
        }
        // The worker transcribes the whole segment so far, so every new
        // transcript repeats the audio already consumed. Write only the part
        // that has not been consumed yet.
        let to_insert = match transcript.strip_prefix(&self.consumed) {
            Some(rest) => rest.trim_start(),
            None => transcript,
        };
        let preceded_by_word = draft
            .get(..self.anchor)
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
        if insert == self.live_text {
            // Unchanged text needs no edit or caret move.
            self.last_transcript.clear();
            self.last_transcript.push_str(transcript);
            return None;
        }
        let end = self.anchor + replace_len;
        if end > draft.len() || !draft.is_char_boundary(self.anchor) || !draft.is_char_boundary(end)
        {
            return None;
        }
        self.live_text.clone_from(&insert);
        self.last_transcript.clear();
        self.last_transcript.push_str(transcript);
        Some(DraftEdit {
            start: self.anchor,
            end,
            text: insert,
        })
    }

    /// Finalize the current utterance so the next one is appended after it.
    /// An empty result clears an untouched preview.
    pub fn commit_live(
        &mut self,
        draft: &str,
        cursor: usize,
        transcript: &str,
    ) -> Option<DraftEdit> {
        let edit = self.replace_live(draft, cursor, transcript);
        self.anchor += self.live_text.len();
        self.live_text.clear();
        self.last_transcript.clear();
        self.consumed.clear();
        edit
    }

    /// Apply a correction only while the corresponding raw preview is still
    /// owned by this utterance. Otherwise finalize using the raw transcript.
    pub fn commit_utterance(
        &mut self,
        draft: &str,
        cursor: usize,
        utterance: &Utterance,
    ) -> Option<DraftEdit> {
        let text = if self.consumed.is_empty()
            && self.last_transcript == utterance.raw
            && self.live_range_is_intact(draft)
        {
            utterance.corrected.as_deref().unwrap_or(&utterance.raw)
        } else {
            &utterance.raw
        };
        self.commit_live(draft, cursor, text)
    }

    /// Start a fresh recording session at `cursor`.
    pub fn reset(&mut self, cursor: usize) {
        self.anchor = cursor;
        self.live_text.clear();
        self.last_transcript.clear();
        self.consumed.clear();
    }
}

fn run_worker(
    tx: Sender<VoiceEvent>,
    stop: Arc<AtomicBool>,
    corrector: Option<Corrector>,
    cancel: CancellationToken,
) {
    use super::ListenError;
    use crate::daemon::stt::SttClient;

    let recorder = match Recorder::start() {
        Ok(recorder) => recorder,
        Err(error) => {
            let _ = tx.send(VoiceEvent::Finished(Err(error.to_string())));
            return;
        }
    };
    let sample_rate = recorder.sample_rate();
    let min_new_samples =
        ((u64::from(sample_rate) * MIN_NEW_AUDIO.as_millis() as u64) / 1000).max(1) as usize;
    let stt = crate::setup::Setup::load().stt;
    let mut speech_activity = if stt.noise_filter {
        SpeechActivity::load(vad_model_override(&stt).as_deref(), sample_rate)
    } else {
        None
    };
    let mut vad_cursor = 0usize;

    // Transcription runs on its own thread: a slow Whisper pass must never
    // stall the level loop, or the equalizer freezes between requests.
    let (job_tx, job_rx) = std::sync::mpsc::channel::<Job>();
    // A queued or running recognition job reserves this slot. Capture can
    // continue and retain the latest endpoint while a correction runs.
    let busy = Arc::new(AtomicBool::new(false));
    // Set when the transcription thread ends the session (final result or error).
    let done = Arc::new(AtomicBool::new(false));
    let busy_transcriber = Arc::clone(&busy);
    let done_transcriber = Arc::clone(&done);
    let stop_transcriber = Arc::clone(&stop);
    let transcribe_tx = tx.clone();
    std::thread::spawn(move || {
        let client = SttClient::new();
        let mut last_text = String::new();
        let mut segment_base = 0usize;
        while let Ok(job) = job_rx.recv() {
            if cancel.is_cancelled() {
                break;
            }
            // A stop leaves queued audio for the final pass.
            let finalizing = matches!(job, Job::Final(_));
            if !finalizing && stop_transcriber.load(Ordering::Relaxed) {
                continue;
            }
            let recording = match &job {
                Job::Live(recording) | Job::Endpoint(recording) | Job::Final(recording) => {
                    recording
                }
            };
            let total = recording.samples().len();
            let slice = &recording.samples()[segment_base.min(total)..];
            let outcome = if slice.is_empty() {
                Ok(String::new())
            } else {
                let _ = transcribe_tx.send(VoiceEvent::Processing(true));
                client
                    .transcribe(slice, recording.sample_rate())
                    .map(|result| result.text)
            };
            match (job, outcome) {
                (Job::Live(_), Ok(text)) => {
                    if !text.is_empty()
                        && text != last_text
                        && !stop_transcriber.load(Ordering::Relaxed)
                    {
                        last_text = text.clone();
                        let _ = transcribe_tx.send(VoiceEvent::Transcript(text));
                    }
                }
                (Job::Endpoint(_), Ok(text)) => {
                    if !stop_transcriber.load(Ordering::Relaxed) {
                        // Once committed to correcting this segment, publish
                        // it even if Stop is pressed while the corrector runs.
                        segment_base = total;
                        last_text.clear();
                        let utterance =
                            Utterance::finish(text, corrector.as_ref(), &transcribe_tx, &cancel);
                        let _ = transcribe_tx.send(VoiceEvent::Commit(utterance));
                    }
                }
                (_, result) => {
                    let result = result.map(|text| {
                        Utterance::finish(text, corrector.as_ref(), &transcribe_tx, &cancel)
                    });
                    done_transcriber.store(true, Ordering::Relaxed);
                    let _ = transcribe_tx.send(VoiceEvent::Finished(result));
                    return;
                }
            }
            let _ = transcribe_tx.send(VoiceEvent::Processing(false));
            busy_transcriber.store(false, Ordering::Relaxed);
        }
    });

    let mut last_transcribe = Instant::now()
        .checked_sub(LIVE_TRANSCRIBE_EVERY)
        .unwrap_or_else(Instant::now);
    let mut last_samples = 0usize;
    let mut detector = EndpointDetector::new();
    let mut pending_endpoint = None;
    let mut last_tick = Instant::now();

    while !stop.load(Ordering::Relaxed) && !done.load(Ordering::Relaxed) {
        std::thread::sleep(LEVEL_TICK);
        if stop.load(Ordering::Relaxed) || done.load(Ordering::Relaxed) {
            break;
        }
        let now = Instant::now();
        let elapsed = now.duration_since(last_tick);
        last_tick = now;
        let _ = tx.send(VoiceEvent::Levels(recorder.bass_levels(LEVEL_BARS)));
        let ended = if let Some(activity) = speech_activity.as_mut() {
            let samples = recorder.samples_from(vad_cursor);
            vad_cursor += samples.len();
            detector.observe_speech(activity.observe(&samples), elapsed)
        } else {
            let rms = recorder.recent_rms(ACTIVITY_WINDOW);
            detector.observe(rms, elapsed)
        };
        if ended {
            pending_endpoint = recorder.snapshot();
            if let Some(activity) = speech_activity.as_mut() {
                activity.reset();
            }
        }
        if busy.load(Ordering::Relaxed) {
            continue;
        }
        if let Some(snapshot) = pending_endpoint.take() {
            last_samples = snapshot.samples().len();
            last_transcribe = now;
            busy.store(true, Ordering::Relaxed);
            if job_tx.send(Job::Endpoint(snapshot)).is_err() {
                break;
            }
            continue;
        }
        if detector.active_for < MIN_LIVE_AUDIO
            || !detector.quiet.is_zero()
            || last_transcribe.elapsed() < LIVE_TRANSCRIBE_EVERY
        {
            continue;
        }
        let Some(snapshot) = recorder.snapshot() else {
            continue;
        };
        let new_samples = snapshot.samples().len().saturating_sub(last_samples);
        if new_samples < min_new_samples {
            continue;
        }
        last_transcribe = Instant::now();
        last_samples = snapshot.samples().len();
        busy.store(true, Ordering::Relaxed);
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
            let _ = tx.send(VoiceEvent::Finished(Ok(Utterance::default())));
        }
        Err(error) => {
            let _ = tx.send(VoiceEvent::Finished(Err(error.to_string())));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ENDPOINT_SILENCE, EndpointDetector, MIN_RMS, Utterance, VoiceDraft};
    use std::time::Duration;

    fn type_text(draft: &mut String, text: &str) {
        draft.push_str(text);
    }

    fn apply(draft_state: &mut VoiceDraft, draft: &mut String, cursor: usize, text: &str) {
        if let Some(edit) = draft_state.apply_live(draft, cursor, text) {
            draft.replace_range(edit.start..edit.end, &edit.text);
        }
    }

    fn commit(draft_state: &mut VoiceDraft, draft: &mut String, cursor: usize, text: &str) {
        if let Some(edit) = draft_state.commit_live(draft, cursor, text) {
            draft.replace_range(edit.start..edit.end, &edit.text);
        }
    }

    #[test]
    fn deleted_live_text_does_not_reappear() {
        let mut state = VoiceDraft::default();
        let mut draft = String::new();
        let mut cursor = 0;

        apply(&mut state, &mut draft, cursor, "olá");
        assert_eq!(draft, "olá");

        // The user manually deletes the inserted text.
        draft.clear();
        cursor = 0;

        // A later transcription of the accumulated audio still contains the
        // old utterance; it must not reappear in the prompt.
        apply(&mut state, &mut draft, cursor, "olá mundo");
        assert_eq!(draft, "mundo");
        assert!(!draft.contains("olá"));
    }

    #[test]
    fn deleted_live_text_stays_gone_across_later_transcripts() {
        let mut state = VoiceDraft::default();
        let mut draft = String::new();

        apply(&mut state, &mut draft, 0, "olá");
        draft.clear();

        // Every later transcript is cumulative and still starts with the
        // deleted text, so all of them must be stripped.
        apply(&mut state, &mut draft, 0, "olá mundo");
        apply(&mut state, &mut draft, 0, "olá mundo feliz");
        assert_eq!(draft, "mundo feliz");
        assert!(!draft.contains("olá"));
    }

    #[test]
    fn deleting_again_consumes_the_latest_transcript() {
        let mut state = VoiceDraft::default();
        let mut draft = String::new();

        apply(&mut state, &mut draft, 0, "olá");
        draft.clear();
        apply(&mut state, &mut draft, 0, "olá mundo");
        draft.clear();

        apply(&mut state, &mut draft, 0, "olá mundo feliz");
        assert_eq!(draft, "feliz");
    }

    #[test]
    fn intact_live_range_still_replaces_with_full_transcript() {
        let mut state = VoiceDraft::default();
        let mut draft = String::new();

        apply(&mut state, &mut draft, 0, "olá");
        apply(&mut state, &mut draft, 0, "olá mundo");
        assert_eq!(draft, "olá mundo");
    }

    #[test]
    fn live_transcript_preserves_untouched_draft() {
        let mut state = VoiceDraft::default();
        let mut draft = String::from("x");
        let cursor = draft.len();
        state.reset(cursor);

        apply(&mut state, &mut draft, cursor, "olá");
        apply(&mut state, &mut draft, cursor, "olá mundo");
        assert_eq!(draft, "x olá mundo");
    }

    #[test]
    fn pause_commits_then_appends_next_utterance() {
        let mut state = VoiceDraft::default();
        let mut draft = String::new();

        apply(&mut state, &mut draft, 0, "olá");
        commit(&mut state, &mut draft, 0, "olá");
        assert_eq!(draft, "olá");

        let cursor = draft.len();
        apply(&mut state, &mut draft, cursor, "mundo");
        apply(&mut state, &mut draft, cursor, "mundo feliz");
        assert_eq!(draft, "olá mundo feliz");
    }

    #[test]
    fn commit_after_delete_keeps_deleted_text_out() {
        let mut state = VoiceDraft::default();
        let mut draft = String::new();

        apply(&mut state, &mut draft, 0, "olá");
        draft.clear();
        commit(&mut state, &mut draft, 0, "olá mundo");
        assert_eq!(draft, "mundo");

        let cursor = draft.len();
        apply(&mut state, &mut draft, cursor, "tudo bem");
        assert_eq!(draft, "mundo tudo bem");
    }

    #[test]
    fn new_utterance_follows_cursor_after_commit() {
        let mut state = VoiceDraft::default();
        let mut draft = String::new();

        apply(&mut state, &mut draft, 0, "olá");
        commit(&mut state, &mut draft, 0, "olá");

        type_text(&mut draft, "x");
        let cursor = draft.len();
        apply(&mut state, &mut draft, cursor, "mundo");
        assert_eq!(draft, "oláx mundo");
    }

    #[test]
    fn empty_commit_removes_only_untouched_preview() {
        let mut state = VoiceDraft::default();
        let mut draft = String::new();

        apply(&mut state, &mut draft, 0, "olá");
        apply(&mut state, &mut draft, 0, "");
        assert_eq!(draft, "olá");

        let cursor = draft.len();
        commit(&mut state, &mut draft, cursor, "");
        assert_eq!(draft, "");

        apply(&mut state, &mut draft, 0, "olá");
        draft.insert(0, '!');
        let cursor = draft.len();
        commit(&mut state, &mut draft, cursor, "");
        assert_eq!(draft, "!olá");
    }

    #[test]
    fn corrected_utterance_replaces_only_its_untouched_preview() {
        let utterance = Utterance {
            raw: "ola mundo".into(),
            corrected: Some("Olá, mundo.".into()),
        };
        let mut state = VoiceDraft::default();
        let mut draft = "Contexto".to_owned();
        let cursor = draft.len();
        apply(&mut state, &mut draft, cursor, &utterance.raw);
        let edit = state
            .commit_utterance(&draft, draft.len(), &utterance)
            .unwrap();
        draft.replace_range(edit.start..edit.end, &edit.text);
        assert_eq!(draft, "Contexto Olá, mundo.");

        let mut state = VoiceDraft::default();
        let mut draft = String::new();
        apply(&mut state, &mut draft, 0, &utterance.raw);
        draft.replace_range(..3, "Oi");
        assert!(
            state
                .commit_utterance(&draft, draft.len(), &utterance)
                .is_none()
        );
        assert_eq!(draft, "Oi mundo");
    }

    #[test]
    fn failed_correction_leaves_the_raw_preview_in_the_draft() {
        let (tx, rx) = std::sync::mpsc::channel();
        let corrector = crate::prompt_correction::Corrector {
            fallbacks: Vec::new(),
            session_route: None,
            cwd: String::new(),
            local_base_urls: Default::default(),
        };
        let utterance = Utterance::finish(
            "texto puro".into(),
            Some(&corrector),
            &tx,
            &tokio_util::sync::CancellationToken::new(),
        );
        let super::VoiceEvent::Transcript(preview) = rx.try_recv().unwrap() else {
            panic!("expected the raw transcript before correction");
        };
        assert!(utterance.corrected.is_none());
        let mut state = VoiceDraft::default();
        let mut draft = String::new();
        apply(&mut state, &mut draft, 0, &preview);
        assert!(state.commit_utterance(&draft, 0, &utterance).is_none());
        assert_eq!(draft, "texto puro");
    }

    #[test]
    fn detector_ignores_levels_below_speech_threshold() {
        let mut detector = EndpointDetector::new();
        let tick = Duration::from_millis(50);

        for _ in 0..20 {
            assert!(!detector.observe(MIN_RMS / 2.0, tick));
        }
    }

    #[test]
    fn detector_keeps_quiet_speech_after_a_louder_onset() {
        let mut detector = EndpointDetector::new();
        let tick = Duration::from_millis(50);

        assert!(!detector.observe(0.2, tick));
        for _ in 0..ENDPOINT_SILENCE.as_millis() / tick.as_millis() {
            assert!(!detector.observe(0.008, tick));
        }
    }

    #[test]
    fn speech_detector_ignores_non_speech_and_ends_after_silence() {
        let mut detector = EndpointDetector::new();
        let tick = Duration::from_millis(50);

        for _ in 0..20 {
            assert!(!detector.observe_speech(false, tick));
        }
        assert!(detector.active_for.is_zero());

        assert!(!detector.observe_speech(true, tick));
        let mut ended = false;
        for _ in 0..ENDPOINT_SILENCE.as_millis() / tick.as_millis() {
            if detector.observe_speech(false, tick) {
                ended = true;
                break;
            }
        }
        assert!(ended);
        assert!(detector.active_for.is_zero());
    }

    #[test]
    fn speech_detector_keeps_short_pauses_inside_an_utterance() {
        let mut detector = EndpointDetector::new();
        let tick = Duration::from_millis(50);

        assert!(!detector.observe_speech(true, tick));
        for _ in 0..3 {
            assert!(!detector.observe_speech(false, tick));
        }
        assert!(!detector.quiet.is_zero());
        assert!(!detector.observe_speech(true, tick));
        assert!(detector.quiet.is_zero());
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
        for _ in 0..ENDPOINT_SILENCE.as_millis() / tick.as_millis() {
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
