//! Voice input for the TUI: microphone capture plus live transcription.
//!
//! A worker thread owns the [`Recorder`] and calls the resident STT daemon
//! (`morpheus-sttd`) with snapshots of the audio as it grows. Each successful
//! transcript replaces the previous live text in the prompt, so the draft
//! fills in while the user speaks. The same worker reports low-band levels
//! every tick; the prompt-row equalizer follows them.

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

const AVAILABLE: bool = cfg!(feature = "listen");

#[cfg(feature = "listen")]
enum VoiceEvent {
    Levels(Vec<f32>),
    Transcript(String),
    Finished(Result<String, String>),
}

/// Work handed from the capture loop to the transcription thread.
#[cfg(feature = "listen")]
enum Job {
    Live(morpheus::listen::Recording),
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
                self.enabled = false;
                self.session = None;
                self.levels = vec![0.0; VOICE_BARS];
                if let Some(spinner) = &mut self.bass {
                    spinner.set_bass_levels(None);
                }
            }
            return error;
        }
        #[cfg(not(feature = "listen"))]
        {
            let _ = prompt;
            None
        }
    }

    /// Replace the previous live transcript with `text`, preserving the rest
    /// of the draft. If the user changed the text under the live range, the
    /// insertion restarts at the current cursor.
    fn apply_live(&mut self, prompt: &mut PromptView, text: &str) {
        let old_len = self.live_text.len();
        let intact = self.live_anchor + old_len <= prompt.input.len()
            && prompt
                .input
                .get(self.live_anchor..self.live_anchor + old_len)
                == Some(self.live_text.as_str());
        if !intact {
            self.live_anchor = prompt.cursor_pos;
            self.live_text.clear();
        }
        let old_len = self.live_text.len();
        if prompt.replace_range(self.live_anchor, self.live_anchor + old_len, text) {
            self.live_text.clear();
            self.live_text.push_str(text);
        }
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
        let mut last_text = String::new();
        while let Ok(job) = job_rx.recv() {
            let recording = match job {
                Job::Live(recording) => {
                    if stop_transcriber.load(Ordering::Relaxed) {
                        continue;
                    }
                    recording
                }
                Job::Final(recording) => {
                    let result = client
                        .transcribe(recording.samples(), recording.sample_rate())
                        .map(|result| result.text);
                    let _ = transcribe_tx.send(VoiceEvent::Finished(result));
                    done_transcriber.store(true, Ordering::Relaxed);
                    return;
                }
            };
            busy_transcriber.store(true, Ordering::Relaxed);
            let outcome = client.transcribe(recording.samples(), recording.sample_rate());
            busy_transcriber.store(false, Ordering::Relaxed);
            match outcome {
                Ok(result) => {
                    if result.text != last_text {
                        last_text = result.text.clone();
                        if !stop_transcriber.load(Ordering::Relaxed) {
                            let _ = transcribe_tx.send(VoiceEvent::Transcript(result.text));
                        }
                    }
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

    while !stop.load(Ordering::Relaxed) && !done.load(Ordering::Relaxed) {
        std::thread::sleep(LEVEL_TICK);
        if stop.load(Ordering::Relaxed) || done.load(Ordering::Relaxed) {
            break;
        }
        let _ = tx.send(VoiceEvent::Levels(recorder.bass_levels(VOICE_BARS)));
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
