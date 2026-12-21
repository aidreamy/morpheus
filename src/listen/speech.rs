//! Backend-agnostic speech gating: trim silence and drop non-speech audio
//! before it reaches a recognition model.
//!
//! Whisper-family models tend to invent text when fed silence or background
//! noise. A quick energy gate rejects silent input without loading a model;
//! when a Silero VAD model is installed, the remaining audio is segmented by
//! voice activity and only speech reaches the backend.

use std::env;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use sherpa_onnx::{LinearResampler, SileroVadModelConfig, VadModelConfig, VoiceActivityDetector};

use super::backend::cache_models_dir;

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
const MIN_RMS: f32 = 0.0015;
/// Active audio shorter than this is treated as a click, not speech.
const MIN_SPEECH_MS: u64 = 150;
/// Frame size for the energy gate, in milliseconds.
const ENERGY_FRAME_MS: u32 = 20;

/// Filters raw microphone audio before recognition.
pub(crate) struct SpeechGate {
    vad: Option<Mutex<VoiceActivityDetector>>,
}

impl SpeechGate {
    /// Load the Silero VAD model when installed; otherwise keep the energy
    /// gate as the fallback path.
    pub(crate) fn load() -> Self {
        let vad = resolve_vad_model().as_deref().and_then(load_vad).map(|vad| {
            log::info!("listen: using the Silero VAD model");
            Mutex::new(vad)
        });
        if vad.is_none() {
            log::warn!(
                "listen: Silero VAD model not found at {}; using the energy gate",
                cache_models_dir().join(VAD_MODEL_FILE).display()
            );
        }
        Self { vad }
    }

    /// Return speech-only audio and its sample rate, or `None` when the input
    /// has no speech.
    pub(crate) fn filter(&self, samples: &[f32], sample_rate: u32) -> Option<(Vec<f32>, u32)> {
        let active = energy_trim(samples, sample_rate)?;
        let Some(vad) = &self.vad else {
            return Some((active, sample_rate));
        };
        let speech = extract_speech(vad, &active, sample_rate)?;
        Some((speech, VAD_SAMPLE_RATE))
    }
}

/// Resolve the Silero VAD model: explicit environment override, then the
/// shared model cache.
fn resolve_vad_model() -> Option<PathBuf> {
    if let Some(path) = env::var_os(VAD_MODEL_ENV).filter(|value| !value.is_empty()) {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
        log::warn!(
            "listen: {VAD_MODEL_ENV} points to a missing VAD model: {}",
            path.display()
        );
        return None;
    }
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
            min_speech_duration: 0.25,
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

    let mut speech = Vec::new();
    for chunk in resampled.chunks(VAD_WINDOW) {
        if chunk.len() == VAD_WINDOW {
            detector.accept_waveform(chunk);
        } else {
            let mut padded = vec![0.0; VAD_WINDOW];
            padded[..chunk.len()].copy_from_slice(chunk);
            detector.accept_waveform(&padded);
        }
        drain_segments(&detector, &mut speech);
    }
    detector.flush();
    drain_segments(&detector, &mut speech);
    detector.reset();
    (!speech.is_empty()).then_some(speech)
}

fn drain_segments(detector: &VoiceActivityDetector, speech: &mut Vec<f32>) {
    while let Some(segment) = detector.front() {
        speech.extend_from_slice(segment.samples());
        detector.pop();
    }
}

/// Keep the audio between the first and last energetic frame, with one frame
/// of padding. Input that is silent or only a short click returns `None`.
fn energy_trim(samples: &[f32], sample_rate: u32) -> Option<Vec<f32>> {
    if samples.is_empty() || sample_rate == 0 {
        return None;
    }
    let frame_len = ((u64::from(sample_rate) * u64::from(ENERGY_FRAME_MS)) / 1000).max(1) as usize;
    let frames: Vec<f32> = samples.chunks(frame_len).map(frame_rms).collect();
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
    let min_samples = (u64::from(sample_rate) * MIN_SPEECH_MS / 1000).max(1) as usize;
    if active_samples < min_samples {
        return None;
    }
    let first = active.iter().position(|&on| on)?;
    let last = active.iter().rposition(|&on| on)?;
    let start = first.saturating_sub(1) * frame_len;
    let end = ((last + 2) * frame_len).min(samples.len());
    Some(samples[start..end].to_vec())
}

fn frame_rms(frame: &[f32]) -> f32 {
    if frame.is_empty() {
        return 0.0;
    }
    let sum: f32 = frame.iter().map(|&sample| sample * sample).sum();
    (sum / frame.len() as f32).sqrt()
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
        let resolved = resolve_vad_model();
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
        let gate = SpeechGate::load();
        assert!(gate.vad.is_some());
        let tone = tone(1.0, 16_000, 0.2);
        assert!(gate.filter(&tone, 16_000).is_none());
    }
}
