//! Backend-agnostic speech gating: trim silence and drop non-speech audio
//! before it reaches a recognition model.
//!
//! Whisper-family models tend to invent text when fed silence or background
//! noise. A quick energy gate rejects silent input without loading a model;
//! when a Silero VAD model is installed, voice activity marks the outer
//! bounds of the utterance while preserving its internal pauses.

use std::env;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use sherpa_onnx::{LinearResampler, SileroVadModelConfig, VadModelConfig, VoiceActivityDetector};

use crate::setup::stt::{SttConfig, configured_path};

use super::{backend::cache_models_dir, capture::rms};

/// Environment variable that overrides the Silero VAD model path.
pub const VAD_MODEL_ENV: &str = "MORPHEUS_VAD_MODEL";
/// File name looked up in the shared model cache.
pub const VAD_MODEL_FILE: &str = "silero_vad.onnx";

/// Sample rate Silero VAD expects.
const VAD_SAMPLE_RATE: u32 = 16_000;
/// Silero VAD window size in samples (`512` at 16 kHz, about 32 ms).
const VAD_WINDOW: usize = 512;
const VAD_BUFFER_SECONDS: f32 = 30.0;
/// Minimum frame RMS kept by the energy gate (about -56 dBFS).
pub(super) const MIN_RMS: f32 = 0.0015;
/// Active audio shorter than this is treated as a click, not speech.
const MIN_SPEECH_MS: u32 = 150;
/// Frame size for the energy gate, in milliseconds.
const ENERGY_FRAME_MS: u32 = 20;
/// Keep low-energy phonemes beside the detected speech.
const SPEECH_PADDING_MS: u32 = 250;

/// Filters raw microphone audio before recognition.
pub(crate) struct SpeechGate {
    vad: Option<Mutex<VoiceActivityDetector>>,
}

impl SpeechGate {
    /// Load the Silero VAD model when installed; otherwise keep the energy
    /// gate as the fallback path.
    pub(crate) fn load(path: Option<&Path>) -> Self {
        let vad = resolve_vad_model(path)
            .as_deref()
            .and_then(load_vad)
            .map(|vad| {
                log::info!("listen: using the Silero VAD model");
                Mutex::new(vad)
            });
        if vad.is_none() {
            log::warn!("listen: Silero VAD unavailable; using the energy gate");
        }
        Self { vad }
    }

    /// Return the detected utterance and its sample rate, or `None` when
    /// there is no speech.
    pub(crate) fn filter(&self, samples: &[f32], sample_rate: u32) -> Option<(Vec<f32>, u32)> {
        let active = energy_trim(samples, sample_rate)?;
        let Some(vad) = &self.vad else {
            return Some((active.to_vec(), sample_rate));
        };
        let speech = extract_speech(vad, samples, sample_rate)?;
        Some((speech, VAD_SAMPLE_RATE))
    }
}

pub(super) fn vad_model_override(stt: &SttConfig) -> Option<PathBuf> {
    configured_path(&stt.vad_model).or_else(vad_model_from_env)
}

fn vad_model_from_env() -> Option<PathBuf> {
    env::var_os(VAD_MODEL_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn resolve_vad_model(path: Option<&Path>) -> Option<PathBuf> {
    match path {
        Some(path) => resolve_vad_override(path),
        None => default_cached_vad_model(),
    }
}

fn resolve_vad_override(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    log::warn!("listen: missing Silero VAD model at {}", path.display());
    None
}

fn default_cached_vad_model() -> Option<PathBuf> {
    let path = cache_models_dir().join(VAD_MODEL_FILE);
    path.is_file().then_some(path)
}

fn load_vad(path: &Path) -> Option<VoiceActivityDetector> {
    let path = path.to_str()?;
    let config = VadModelConfig {
        silero_vad: SileroVadModelConfig {
            model: Some(path.to_owned()),
            threshold: 0.5,
            min_silence_duration: 0.25,
            min_speech_duration: MIN_SPEECH_MS as f32 / 1000.0,
            window_size: VAD_WINDOW as i32,
            max_speech_duration: 10.0,
        },
        sample_rate: VAD_SAMPLE_RATE as i32,
        num_threads: 1,
        ..Default::default()
    };
    let vad = VoiceActivityDetector::create(&config, VAD_BUFFER_SECONDS);
    if vad.is_none() {
        log::warn!("listen: could not load the VAD model at {path}");
    }
    vad
}

/// Incremental Silero voice-activity detection for one live recording.
pub(super) struct SpeechActivity {
    detector: VoiceActivityDetector,
    resampler: Option<LinearResampler>,
    pending: Vec<f32>,
}

impl SpeechActivity {
    /// Return a streaming detector when the model is available.
    pub(super) fn load(path: Option<&Path>, sample_rate: u32) -> Option<Self> {
        let detector = load_vad(&resolve_vad_model(path)?)?;
        let resampler = if sample_rate == VAD_SAMPLE_RATE {
            None
        } else {
            Some(LinearResampler::create(
                sample_rate as i32,
                VAD_SAMPLE_RATE as i32,
            )?)
        };
        log::info!("listen: using the Silero VAD model for live activity");
        Some(Self {
            detector,
            resampler,
            pending: Vec::new(),
        })
    }

    /// Forget buffered audio and detector state at an utterance boundary.
    pub(super) fn reset(&mut self) {
        self.detector.reset();
        if let Some(resampler) = &self.resampler {
            resampler.reset();
        }
        self.pending.clear();
    }

    /// Feed new microphone samples and report whether speech is detected.
    pub(super) fn observe(&mut self, samples: &[f32]) -> bool {
        match &self.resampler {
            Some(resampler) => self.pending.extend(resampler.resample(samples, false)),
            None => self.pending.extend_from_slice(samples),
        }
        for window in self.pending.chunks_exact(VAD_WINDOW) {
            self.detector.accept_waveform(window);
        }
        let consumed = self.pending.len() / VAD_WINDOW * VAD_WINDOW;
        if consumed > 0 {
            self.pending.drain(..consumed);
        }
        // One batch can contain both speech and the silence that ends it.
        let mut speech = self.detector.detected();
        while !self.detector.is_empty() {
            speech = true;
            self.detector.pop();
        }
        speech
    }
}

fn extract_speech(
    vad: &Mutex<VoiceActivityDetector>,
    samples: &[f32],
    sample_rate: u32,
) -> Option<Vec<f32>> {
    let detector = vad.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    detector.reset();
    let resampled = if sample_rate == VAD_SAMPLE_RATE {
        samples.to_vec()
    } else {
        let resampler = LinearResampler::create(sample_rate as i32, VAD_SAMPLE_RATE as i32)?;
        resampler.resample(samples, true)
    };

    let mut bounds = None;
    for chunk in resampled.chunks(VAD_WINDOW) {
        if chunk.len() == VAD_WINDOW {
            detector.accept_waveform(chunk);
        } else {
            let mut padded = vec![0.0; VAD_WINDOW];
            padded[..chunk.len()].copy_from_slice(chunk);
            detector.accept_waveform(&padded);
        }
        drain_segments(&detector, &mut bounds);
    }
    detector.flush();
    drain_segments(&detector, &mut bounds);
    detector.reset();
    let (start, end) = bounds?;
    let padding = samples_for_ms(VAD_SAMPLE_RATE, SPEECH_PADDING_MS);
    let start = start.saturating_sub(padding);
    let end = end.saturating_add(padding).min(resampled.len());
    resampled.get(start..end).map(<[f32]>::to_vec)
}

fn drain_segments(detector: &VoiceActivityDetector, bounds: &mut Option<(usize, usize)>) {
    while let Some(segment) = detector.front() {
        let start = segment.start().max(0) as usize;
        let end = start.saturating_add(segment.n().max(0) as usize);
        match bounds {
            Some((first, last)) => {
                *first = (*first).min(start);
                *last = (*last).max(end);
            }
            None => *bounds = Some((start, end)),
        }
        detector.pop();
    }
}

fn samples_for_ms(sample_rate: u32, ms: u32) -> usize {
    (u64::from(sample_rate) * u64::from(ms) / 1000) as usize
}

/// Keep the audio between the first and last energetic frame, with padding.
/// Input that is silent or only a short click returns `None`.
fn energy_trim(samples: &[f32], sample_rate: u32) -> Option<&[f32]> {
    if samples.is_empty() || sample_rate == 0 {
        return None;
    }
    let frame_len = samples_for_ms(sample_rate, ENERGY_FRAME_MS).max(1);
    let frames: Vec<f32> = samples.chunks(frame_len).map(rms).collect();
    let max = frames.iter().copied().fold(0.0, f32::max);
    if !max.is_finite() || max < MIN_RMS {
        return None;
    }
    let mut sorted = frames.clone();
    sorted.sort_by(f32::total_cmp);
    let floor = sorted[sorted.len() / 10];
    let threshold = (floor * 2.0).max(MIN_RMS).min(max * 0.25);
    let active: Vec<bool> = frames.iter().map(|&rms| rms >= threshold).collect();
    let active_samples = active.iter().filter(|&&on| on).count() * frame_len;
    let min_samples = samples_for_ms(sample_rate, MIN_SPEECH_MS).max(1);
    if active_samples < min_samples {
        return None;
    }
    let first = active.iter().position(|&on| on)?;
    let last = active.iter().rposition(|&on| on)?;
    let padding = samples_for_ms(sample_rate, SPEECH_PADDING_MS);
    let start = (first * frame_len).saturating_sub(padding);
    let end = ((last + 1) * frame_len)
        .saturating_add(padding)
        .min(samples.len());
    Some(&samples[start..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::listen::backend::MODEL_DIR_ENV;

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn vad_lookup_ignores_the_whisper_model_override() {
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let whisper = tempfile::tempdir().unwrap();
        let bundle = whisper.path().join("sherpa-onnx-whisper-small");
        std::fs::create_dir_all(&bundle).unwrap();
        let stray_vad = whisper.path().join(VAD_MODEL_FILE);
        std::fs::write(&stray_vad, b"not a real model").unwrap();

        let previous_whisper = env::var_os(MODEL_DIR_ENV);
        let previous_vad = env::var_os(VAD_MODEL_ENV);
        // SAFETY: this module's tests hold ENV_LOCK while touching these vars.
        unsafe {
            env::set_var(MODEL_DIR_ENV, &bundle);
            env::remove_var(VAD_MODEL_ENV);
        }
        let resolved = resolve_vad_model(vad_model_override(&SttConfig::default()).as_deref());
        // SAFETY: restore the test process environment before asserting.
        unsafe {
            match previous_whisper {
                Some(value) => env::set_var(MODEL_DIR_ENV, value),
                None => env::remove_var(MODEL_DIR_ENV),
            }
            match previous_vad {
                Some(value) => env::set_var(VAD_MODEL_ENV, value),
                None => env::remove_var(VAD_MODEL_ENV),
            }
        }

        assert_ne!(cache_models_dir(), whisper.path());
        assert_ne!(
            resolved,
            Some(stray_vad),
            "the VAD model must come from the shared cache, not the Whisper override"
        );
    }

    fn tone(seconds: f32, sample_rate: u32, amplitude: f32) -> Vec<f32> {
        let count = (sample_rate as f32 * seconds) as usize;
        (0..count)
            .map(|index| {
                let phase = index as f32 / sample_rate as f32 * 440.0 * std::f32::consts::TAU;
                phase.sin() * amplitude
            })
            .collect()
    }

    #[test]
    fn silence_is_rejected() {
        assert!(energy_trim(&vec![0.0; 16_000], 16_000).is_none());
    }

    #[test]
    fn quiet_noise_is_rejected() {
        let noise: Vec<f32> = (0..16_000u32)
            .map(|index| {
                let sample = index.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                (sample as f32 / u32::MAX as f32 - 0.5) * 0.001
            })
            .collect();
        assert!(energy_trim(&noise, 16_000).is_none());
    }

    #[test]
    fn speech_is_kept_and_silence_trimmed() {
        let mut audio = vec![0.0; 16_000 / 2];
        audio.extend(tone(0.5, 16_000, 0.3));
        audio.extend(vec![0.0; 16_000 / 2]);
        let trimmed = energy_trim(&audio, 16_000).unwrap();
        assert!(trimmed.len() < audio.len());
        assert!(trimmed.len() > 16_000 / 2);
        assert!(trimmed.iter().any(|&sample| sample.abs() > 0.2));
    }

    #[test]
    fn energy_trim_keeps_quiet_edges_and_internal_pauses() {
        let rate = 16_000;
        let mut audio = vec![0.0; rate / 2];
        let onset = audio.len();
        audio.extend(tone(0.18, rate as u32, 0.001));
        audio.extend(tone(0.30, rate as u32, 0.3));
        audio.extend(vec![0.0; rate / 5]);
        audio.extend(tone(0.30, rate as u32, 0.3));
        audio.extend(tone(0.18, rate as u32, 0.001));
        let offset = audio.len();
        audio.resize(offset + rate / 2, 0.0);
        let trimmed = energy_trim(&audio, rate as u32).unwrap();
        let edge_ms = SPEECH_PADDING_MS - 180;
        let edge = samples_for_ms(rate as u32, edge_ms);
        assert_eq!(trimmed, &audio[onset - edge..offset + edge]);
    }

    #[test]
    fn short_click_is_rejected() {
        let mut audio = vec![0.0; 16_000];
        audio[8000..8080].fill(1.0);
        assert!(energy_trim(&audio, 16_000).is_none());
    }

    #[test]
    fn continuous_speech_is_kept() {
        let audio = tone(1.0, 16_000, 0.2);
        assert!(energy_trim(&audio, 16_000).is_some());
    }

    #[test]
    #[ignore = "requires silero_vad.onnx in the model cache"]
    fn silero_vad_filters_out_non_speech() {
        let model = vad_model_from_env();
        let gate = SpeechGate::load(model.as_deref());
        assert!(gate.vad.is_some());
        let tone = tone(1.0, 16_000, 0.2);
        assert!(gate.filter(&tone, 16_000).is_none());
    }

    #[test]
    #[ignore = "requires silero_vad.onnx in the model cache"]
    fn streaming_vad_does_not_flag_a_tone_as_speech() {
        let model = vad_model_from_env();
        let mut activity = SpeechActivity::load(model.as_deref(), 16_000).unwrap();
        let tone = tone(1.0, 16_000, 0.2);
        for chunk in tone.chunks(1_600) {
            assert!(!activity.observe(chunk));
        }
    }

    #[test]
    #[ignore = "requires Silero VAD and a Whisper bundle with test_wavs/0.wav"]
    fn streaming_vad_keeps_speech_that_ends_within_one_batch() {
        let wav = crate::listen::default_model_dir().join("test_wavs/0.wav");
        let wav = sherpa_onnx::Wave::read(wav.to_str().unwrap()).unwrap();
        let sample_rate = wav.sample_rate() as u32;
        let mut samples = wav.samples().to_vec();
        samples.resize(samples.len() + 2 * sample_rate as usize, 0.0);

        let model = vad_model_from_env();
        let mut activity = SpeechActivity::load(model.as_deref(), sample_rate).unwrap();
        assert!(activity.observe(&samples));
    }
}
