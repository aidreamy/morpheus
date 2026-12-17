//! Blocking playback through the system's audio output device.
//!
//! `cpal` opens the output device the machine already uses (WASAPI on
//! Windows, CoreAudio on macOS, ALSA on Linux). The utterance is decoded,
//! converted to the device's sample rate, and streamed from the audio
//! callback; nothing is written to a temporary file and no external player
//! binary is needed.
//!
//! [`Playback`] keeps the same controls the TUI and GUI have always driven:
//! pause, resume, stop and a finished check. Pause is enforced in the callback
//! (silence is written while the position stays put), so no process has to be
//! frozen. Dropping the handle closes the stream and releases the device.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, StreamConfig};

use super::config::SpeakError;
use super::engine::Speech;

/// How often blocking playback checks whether the stream reached its end.
const POLL_INTERVAL: Duration = Duration::from_millis(10);

pub(crate) fn play(speech: &Speech) -> Result<(), SpeakError> {
    let playback = start_samples(speech.samples(), speech.sample_rate())?;
    while !playback.is_finished() {
        thread::sleep(POLL_INTERVAL);
    }
    if let Some(kind) = playback.take_error() {
        return Err(SpeakError::Playback(format!(
            "the output stream stopped: {kind}"
        )));
    }
    Ok(())
}

/// A live playback the caller can pause, resume and stop.
///
/// The audio callback reads the utterance and advances the position; the
/// handle only flips flags, so `pause` and `resume` take effect at the next
/// callback without stopping the stream. The samples are kept in memory for
/// the lifetime of the handle.
pub struct Playback {
    track: Arc<Track>,
    /// Dropping the stream stops the device. `None` for test handles that
    /// have no device.
    stream: Option<cpal::Stream>,
}

impl Playback {
    /// Start playing the WAV file at `path`.
    ///
    /// The file has to be a mono WAV. The device's default output
    /// configuration is used and the samples are converted to its sample
    /// rate, channel count and sample format.
    pub fn start(path: &Path) -> Result<Self, SpeakError> {
        let (samples, sample_rate) = read_wav(path)?;
        start_samples(&samples, sample_rate)
    }

    /// Whether this playback is currently paused.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.track.paused.load(Ordering::Acquire)
    }

    /// Pause the audio. Returns `false` when playback is already paused or
    /// has finished.
    pub fn pause(&mut self) -> bool {
        if self.is_paused() || self.is_finished() {
            return false;
        }
        self.track.paused.store(true, Ordering::Release);
        true
    }

    /// Resume a paused playback. Returns `false` when playback is not paused.
    pub fn resume(&mut self) -> bool {
        if !self.is_paused() {
            return false;
        }
        self.track.paused.store(false, Ordering::Release);
        true
    }

    /// Stop playback now and release the output device.
    pub fn stop(&mut self) {
        self.track.finish();
        self.track.paused.store(false, Ordering::Release);
        self.stream = None;
    }

    /// Whether the utterance has played to the end (or was stopped).
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.track.is_finished()
    }

    fn take_error(&self) -> Option<cpal::ErrorKind> {
        self.track.take_error()
    }
}

impl Playback {
    /// A handle that stays alive until dropped, for tests that only inspect
    /// the playback state and never touch a sound device.
    #[doc(hidden)]
    pub fn idle_for_test() -> Self {
        Self {
            track: Arc::new(Track::idle()),
            stream: None,
        }
    }

    /// A device-less handle over `samples`, for tests that drive the
    /// callback logic directly.
    #[cfg(test)]
    fn detached(samples: Vec<f32>) -> Self {
        Self {
            track: Track::new(samples),
            stream: None,
        }
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        // A playback dropped while still running must not outlive the screen
        // that owns it: close the stream so the device goes quiet at once.
        self.track.finish();
        self.stream = None;
        // The audio callback must stay allocation- and lock-free, so it only
        // records the failure; report it here instead.
        if let Some(kind) = self.track.take_error() {
            log::warn!("speak: output stream stopped: {kind}");
        }
    }
}

/// The utterance a playback handle and its audio callback share.
///
/// Only the audio callback advances `position`. All shared state is atomic or
/// immutable, so callers can pause, resume, stop or report a failure from any
/// thread without locking the callback.
struct Track {
    samples: Arc<[f32]>,
    total: usize,
    position: AtomicUsize,
    paused: AtomicBool,
    /// Monotonic stop flag: once finished or failed it is never cleared, so a
    /// callback in flight cannot undo `finish`.
    finished: AtomicBool,
    /// The encoded `cpal::ErrorKind` of the failure that stopped the stream.
    error: AtomicU8,
}

impl Track {
    fn new(samples: Vec<f32>) -> Arc<Self> {
        let total = samples.len();
        Arc::new(Self {
            samples: samples.into(),
            total,
            position: AtomicUsize::new(0),
            paused: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            error: AtomicU8::new(NO_ERROR),
        })
    }

    /// A track that never reaches its end and holds no samples.
    fn idle() -> Self {
        Self {
            samples: Vec::<f32>::new().into(),
            total: usize::MAX,
            position: AtomicUsize::new(0),
            paused: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            error: AtomicU8::new(NO_ERROR),
        }
    }

    fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire) || self.position.load(Ordering::Acquire) >= self.total
    }

    fn finish(&self) {
        self.finished.store(true, Ordering::Release);
    }

    fn fail(&self, kind: cpal::ErrorKind) {
        let code = encode_error_kind(kind);
        // Keep the first failure: later errors are consequences of it.
        let _ = self
            .error
            .compare_exchange(NO_ERROR, code, Ordering::AcqRel, Ordering::Acquire);
        self.finished.store(true, Ordering::Release);
    }

    fn take_error(&self) -> Option<cpal::ErrorKind> {
        decode_error_kind(self.error.swap(NO_ERROR, Ordering::AcqRel))
    }

    /// Fill an interleaved output buffer: the mono sample is written to every
    /// channel of its frame, silence follows the end of the utterance, and the
    /// position does not move while paused.
    fn fill<T>(&self, out: &mut [T], channels: usize)
    where
        T: Sample + FromSample<f32>,
    {
        if channels == 0 {
            return;
        }
        let start = self.position.load(Ordering::Acquire);
        let paused = self.paused.load(Ordering::Acquire);
        let finished = self.finished.load(Ordering::Acquire);
        let mut position = start;
        for frame in out.chunks_mut(channels) {
            let value = if paused || finished || position >= self.total {
                T::EQUILIBRIUM
            } else {
                let sample = self.samples.get(position).copied().unwrap_or(0.0);
                position += 1;
                T::from_sample(sample)
            };
            for slot in frame {
                *slot = value;
            }
        }
        if position != start {
            self.position
                .store(position.min(self.total), Ordering::Release);
        }
    }
}

/// `0` means no failure; valid errors are one-based indices into `ERROR_KINDS`.
const NO_ERROR: u8 = 0;

/// `cpal::ErrorKind` is non-exhaustive and cannot be cast to an integer, so
/// this table lets the callback store a failure without allocating or locking.
/// Keep `Other` last: it is the fallback for variants added by future releases.
const ERROR_KINDS: [cpal::ErrorKind; 14] = [
    cpal::ErrorKind::DeviceBusy,
    cpal::ErrorKind::DeviceChanged,
    cpal::ErrorKind::DeviceNotAvailable,
    cpal::ErrorKind::HostUnavailable,
    cpal::ErrorKind::InvalidInput,
    cpal::ErrorKind::PermissionDenied,
    cpal::ErrorKind::RealtimeDenied,
    cpal::ErrorKind::ResourceExhausted,
    cpal::ErrorKind::StreamInvalidated,
    cpal::ErrorKind::UnsupportedConfig,
    cpal::ErrorKind::UnsupportedOperation,
    cpal::ErrorKind::Xrun,
    cpal::ErrorKind::BackendError,
    cpal::ErrorKind::Other,
];

fn encode_error_kind(kind: cpal::ErrorKind) -> u8 {
    let index = ERROR_KINDS
        .iter()
        .position(|&known| known == kind)
        .unwrap_or(ERROR_KINDS.len() - 1);
    index as u8 + 1
}

fn decode_error_kind(code: u8) -> Option<cpal::ErrorKind> {
    let Some(index) = code.checked_sub(1).map(usize::from) else {
        return None;
    };
    Some(
        ERROR_KINDS
            .get(index)
            .copied()
            .unwrap_or(cpal::ErrorKind::Other),
    )
}

/// Open the default output device and start streaming `samples` at
/// `sample_rate`.
fn start_samples(samples: &[f32], sample_rate: u32) -> Result<Playback, SpeakError> {
    if samples.is_empty() {
        return Err(SpeakError::Playback("the audio is empty".to_string()));
    }
    if sample_rate == 0 {
        return Err(SpeakError::Playback(
            "the audio has a sample rate of zero".to_string(),
        ));
    }

    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| SpeakError::Playback("no output audio device is available".to_string()))?;
    let supported = device.default_output_config().map_err(|error| {
        SpeakError::Playback(format!(
            "could not read the output device configuration: {error}"
        ))
    })?;
    let config = supported.config();
    if config.channels == 0 {
        return Err(SpeakError::Playback(
            "the output device reports zero channels".to_string(),
        ));
    }

    let resampled = resample(samples, sample_rate, config.sample_rate);
    let track = Track::new(resampled);
    let stream = build_stream(
        &device,
        config,
        supported.sample_format(),
        Arc::clone(&track),
    )
    .map_err(|error| SpeakError::Playback(format!("could not open the output stream: {error}")))?;
    stream
        .play()
        .map_err(|error| SpeakError::Playback(format!("could not start playback: {error}")))?;
    Ok(Playback {
        track,
        stream: Some(stream),
    })
}

/// Build the typed output stream for the device's sample format.
fn build_stream(
    device: &cpal::Device,
    config: StreamConfig,
    format: SampleFormat,
    track: Arc<Track>,
) -> Result<cpal::Stream, cpal::Error> {
    fn run<T>(
        device: &cpal::Device,
        config: StreamConfig,
        track: Arc<Track>,
    ) -> Result<cpal::Stream, cpal::Error>
    where
        T: SizedSample + FromSample<f32>,
    {
        let channels = usize::from(config.channels);
        let data_track = Arc::clone(&track);
        let error_track = track;
        device.build_output_stream(
            config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| data_track.fill(data, channels),
            move |error: cpal::Error| {
                let kind = error.kind();
                // Transient conditions (an underrun, a refused real-time
                // promotion, a route change) keep the stream alive; anything
                // else means it stopped and the caller has to start again.
                if !matches!(
                    kind,
                    cpal::ErrorKind::Xrun
                        | cpal::ErrorKind::RealtimeDenied
                        | cpal::ErrorKind::DeviceChanged
                ) {
                    error_track.fail(kind);
                }
            },
            None,
        )
    }

    match format {
        SampleFormat::I8 => run::<i8>(device, config, track),
        SampleFormat::I16 => run::<i16>(device, config, track),
        SampleFormat::I24 => run::<cpal::I24>(device, config, track),
        SampleFormat::I32 => run::<i32>(device, config, track),
        SampleFormat::I64 => run::<i64>(device, config, track),
        SampleFormat::U8 => run::<u8>(device, config, track),
        SampleFormat::U16 => run::<u16>(device, config, track),
        SampleFormat::U24 => run::<cpal::U24>(device, config, track),
        SampleFormat::U32 => run::<u32>(device, config, track),
        SampleFormat::U64 => run::<u64>(device, config, track),
        SampleFormat::F32 => run::<f32>(device, config, track),
        SampleFormat::F64 => run::<f64>(device, config, track),
        SampleFormat::DsdU8 | SampleFormat::DsdU16 | SampleFormat::DsdU32 => {
            Err(cpal::ErrorKind::UnsupportedConfig.into())
        }
        _ => Err(cpal::ErrorKind::UnsupportedConfig.into()),
    }
}

/// Read a mono WAV file into normalized samples and its sample rate.
fn read_wav(path: &Path) -> Result<(Vec<f32>, u32), SpeakError> {
    let name = path.to_str().ok_or_else(|| {
        SpeakError::Playback(format!("path `{}` is not valid UTF-8", path.display()))
    })?;
    let wave = sherpa_onnx::Wave::read(name).ok_or_else(|| {
        SpeakError::Playback(format!("could not read the WAV file `{}`", path.display()))
    })?;
    let rate = u32::try_from(wave.sample_rate()).unwrap_or(0);
    Ok((wave.samples().to_vec(), rate))
}

/// Resample mono samples from `from` Hz to `to` Hz.
///
/// The TTS models produce 24 kHz audio while output devices may run at other
/// rates. Upsampling uses linear interpolation, enough for speech; downsampling
/// first applies a windowed-sinc low-pass so frequencies above the target
/// Nyquist do not alias into the speech band. Equal rates (or a zero rate)
/// return the samples unchanged.
fn resample(samples: &[f32], from: u32, to: u32) -> Vec<f32> {
    if samples.is_empty() || from == to || from == 0 || to == 0 {
        return samples.to_vec();
    }
    if from > to {
        let filtered = low_pass(samples, from, to);
        interpolate(&filtered, from, to)
    } else {
        interpolate(samples, from, to)
    }
}

/// Linearly interpolate `samples` from `from` Hz to `to` Hz.
fn interpolate(samples: &[f32], from: u32, to: u32) -> Vec<f32> {
    let out_len = (samples.len() as u64 * u64::from(to) + u64::from(from) / 2) / u64::from(from);
    let mut out = Vec::with_capacity(out_len as usize);
    let step = f64::from(from) / f64::from(to);
    let last = samples.len() - 1;
    for index in 0..out_len as usize {
        let position = index as f64 * step;
        let first = position.floor() as usize;
        let fraction = (position - first as f64) as f32;
        let a = samples[first.min(last)];
        let b = samples[(first + 1).min(last)];
        out.push(a + (b - a) * fraction);
    }
    out
}

/// Apply a Hamming-windowed sinc low-pass to prepare `samples` for
/// downsampling from `from` Hz to `to` Hz.
fn low_pass(samples: &[f32], from: u32, to: u32) -> Vec<f32> {
    const PI: f64 = std::f64::consts::PI;
    let ratio = f64::from(from) / f64::from(to);
    // Four zero crossings per unit of downsampling narrows the transition
    // enough for speech while keeping the tap count bounded.
    let half = ((4.0 * ratio).ceil() as isize).clamp(8, 128);
    // Leave 10% of the target Nyquist as a transition band.
    let cutoff = 0.45 * f64::from(to) / f64::from(from);
    let mut weights = Vec::with_capacity((2 * half + 1) as usize);
    let mut sum = 0.0f64;
    for offset in -half..=half {
        let x = offset as f64;
        let kernel = if offset == 0 {
            2.0 * cutoff
        } else {
            (2.0 * PI * cutoff * x).sin() / (PI * x)
        };
        let window = 0.54 + 0.46 * (PI * x / half as f64).cos();
        let weight = kernel * window;
        weights.push(weight);
        sum += weight;
    }
    for weight in &mut weights {
        *weight /= sum;
    }

    // Extrapolate linearly outside the utterance so ramps keep their slope.
    let last_index = samples.len() - 1;
    let last = last_index as isize;
    let first = samples[0];
    let end = samples[last_index];
    let first_slope = if last_index > 0 {
        samples[1] - first
    } else {
        0.0
    };
    let end_slope = if last_index > 0 {
        end - samples[last_index - 1]
    } else {
        0.0
    };
    let mut out = Vec::with_capacity(samples.len());
    for index in 0..=last {
        let mut acc = 0.0f64;
        for (slot, &weight) in weights.iter().enumerate() {
            let offset = slot as isize - half;
            let position = index + offset;
            let sample = if position < 0 {
                first + first_slope * position as f32
            } else if position > last {
                end + end_slope * (position - last) as f32
            } else {
                samples[position as usize]
            };
            acc += weight * f64::from(sample);
        }
        out.push(acc as f32);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_freezes_and_resume_thaws_the_player() {
        let mut playback = Playback::idle_for_test();
        assert!(!playback.is_paused());
        assert!(!playback.resume(), "resume without a pause is refused");

        assert!(playback.pause(), "the platform freezes the player");
        assert!(playback.is_paused());
        assert!(!playback.pause(), "a second pause is refused");
        assert!(
            !playback.is_finished(),
            "a frozen player is alive, not finished"
        );

        assert!(playback.resume(), "the platform thaws the player");
        assert!(!playback.is_paused());
        assert!(!playback.is_finished());
    }

    #[test]
    fn playback_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        // The TUI and GUI start a playback on a worker thread and keep the
        // handle in their own state afterwards.
        assert_send_sync::<Playback>();
    }

    #[test]
    fn resample_keeps_equal_rates_and_empty_input() {
        let samples = [0.1, -0.2, 0.3];
        assert_eq!(resample(&samples, 24_000, 24_000), samples);
        assert!(resample(&[], 24_000, 48_000).is_empty());
        assert_eq!(resample(&samples, 0, 48_000), samples);
        assert_eq!(resample(&samples, 24_000, 0), samples);
    }

    #[test]
    fn resample_interpolates_when_upsampling() {
        let samples = [0.0, 1.0, 0.0];
        let out = resample(&samples, 24_000, 48_000);
        assert_eq!(out.len(), 6);
        assert!((out[0] - 0.0).abs() < 1e-6);
        assert!((out[1] - 0.5).abs() < 1e-6);
        assert!((out[2] - 1.0).abs() < 1e-6);
        assert!((out[3] - 0.5).abs() < 1e-6);
        assert!((out[4] - 0.0).abs() < 1e-6);
        // The last output point never reads past the end.
        assert!((out[5] - 0.0).abs() < 1e-6);
    }

    #[test]
    fn resample_shortens_when_downsampling() {
        let samples: Vec<f32> = (0..480).map(|index| index as f32 / 480.0).collect();
        let out = resample(&samples, 48_000, 24_000);
        assert_eq!(out.len(), 240);
        assert!((out[0] - samples[0]).abs() < 1e-6);
    }

    fn downsampled_tone_rms(frequency: f32) -> f32 {
        const FROM: u32 = 48_000;
        const TO: u32 = 16_000;
        let samples: Vec<f32> = (0..FROM)
            .map(|index| {
                let t = index as f32 / FROM as f32;
                (std::f32::consts::TAU * frequency * t).sin()
            })
            .collect();
        let out = resample(&samples, FROM, TO);
        assert_eq!(out.len(), TO as usize);
        let margin = 64;
        let body = &out[margin..out.len() - margin];
        (body.iter().map(|sample| sample * sample).sum::<f32>() / body.len() as f32).sqrt()
    }

    #[test]
    fn resample_rejects_tones_above_the_target_nyquist() {
        let rms = downsampled_tone_rms(20_000.0);
        assert!(
            rms < 0.05,
            "the 20 kHz tone folded into the 16 kHz band with rms {rms}"
        );
    }

    #[test]
    fn resample_keeps_low_tones_when_downsampling() {
        let rms = downsampled_tone_rms(1_000.0);
        assert!(
            (0.5..=0.8).contains(&rms),
            "a passband tone lost amplitude: rms {rms}"
        );
    }

    #[test]
    fn finish_is_sticky_and_late_callbacks_write_silence() {
        let track = Track::new(vec![0.5; 4]);
        let mut first = [0.0f32; 4];
        track.fill(&mut first, 1);
        assert_eq!(first, [0.5; 4]);

        track.finish();
        let mut later = [9.0f32; 4];
        track.fill(&mut later, 1);
        assert_eq!(later, [0.0; 4]);
        assert!(track.is_finished());
    }

    #[test]
    fn finish_stays_finished_while_a_callback_is_filling() {
        for _ in 0..16 {
            let track = Track::new(vec![0.25; 120_000]);
            let filler = {
                let track = Arc::clone(&track);
                thread::spawn(move || {
                    let mut out = vec![0.0f32; 60_000];
                    track.fill(&mut out, 1);
                })
            };
            track.finish();
            filler.join().unwrap();
            assert!(track.is_finished(), "a fill in flight must not undo finish");
        }
    }

    #[test]
    fn stream_failure_marks_finished_and_reports_the_first_error() {
        let track = Track::new(vec![0.5; 4]);
        track.fail(cpal::ErrorKind::DeviceNotAvailable);
        track.fail(cpal::ErrorKind::StreamInvalidated);
        assert!(track.is_finished());
        assert_eq!(
            track.take_error(),
            Some(cpal::ErrorKind::DeviceNotAvailable),
            "the first failure is the cause"
        );
        assert_eq!(track.take_error(), None);
        assert!(
            track.is_finished(),
            "taking the error must not clear finished"
        );
    }

    #[test]
    fn every_error_kind_survives_the_atomic_encoding() {
        use cpal::ErrorKind;
        for kind in [
            ErrorKind::DeviceBusy,
            ErrorKind::DeviceChanged,
            ErrorKind::DeviceNotAvailable,
            ErrorKind::HostUnavailable,
            ErrorKind::InvalidInput,
            ErrorKind::PermissionDenied,
            ErrorKind::RealtimeDenied,
            ErrorKind::ResourceExhausted,
            ErrorKind::StreamInvalidated,
            ErrorKind::UnsupportedConfig,
            ErrorKind::UnsupportedOperation,
            ErrorKind::Xrun,
            ErrorKind::BackendError,
            ErrorKind::Other,
        ] {
            assert_eq!(decode_error_kind(encode_error_kind(kind)), Some(kind));
        }
    }

    #[test]
    fn fill_writes_each_sample_to_every_channel_and_ends_in_silence() {
        let track = Track::new(vec![0.25, -0.5, 0.75]);
        let mut out = [9.0f32; 8]; // 4 frames, 2 channels
        track.fill(&mut out, 2);
        assert_eq!(out[0], 0.25);
        assert_eq!(out[1], 0.25);
        assert_eq!(out[2], -0.5);
        assert_eq!(out[3], -0.5);
        assert_eq!(out[4], 0.75);
        assert_eq!(out[5], 0.75);
        assert_eq!(out[6], 0.0);
        assert_eq!(out[7], 0.0);
        assert!(track.is_finished());

        let mut again = [9.0f32; 4];
        track.fill(&mut again, 2);
        assert_eq!(again, [0.0; 4]);
    }

    #[test]
    fn fill_converts_to_the_device_sample_format() {
        let track = Track::new(vec![0.5, -0.5]);
        let mut out = [0i16; 2];
        track.fill(&mut out, 1);
        assert!(out[0] > 16_000, "0.5 maps near half of i16::MAX");
        assert!(out[1] < -16_000, "-0.5 maps near half of i16::MIN");
        assert!(track.is_finished());
    }

    #[test]
    fn fill_holds_the_position_while_paused_and_resumes_on_the_same_sample() {
        let track = Track::new(vec![0.1, 0.2, 0.3]);
        let mut first = [0.0f32; 2]; // 2 frames, 1 channel
        track.fill(&mut first, 1);
        assert_eq!(first, [0.1, 0.2]);
        assert!(!track.is_finished());

        track.paused.store(true, Ordering::Release);
        let mut paused = [9.0f32; 4];
        track.fill(&mut paused, 1);
        assert_eq!(paused, [0.0; 4], "a paused stream writes silence");
        assert!(!track.is_finished());

        track.paused.store(false, Ordering::Release);
        let mut resumed = [0.0f32; 2];
        track.fill(&mut resumed, 1);
        assert_eq!(resumed, [0.3, 0.0], "playback continues where it stopped");
        assert!(track.is_finished());
    }

    #[test]
    fn playback_handle_pause_resume_and_stop_follow_the_track() {
        let mut playback = Playback::detached(vec![0.5, 0.5, 0.5]);
        assert!(!playback.is_finished());
        assert!(playback.pause());
        assert!(playback.is_paused());
        assert!(playback.resume());
        assert!(!playback.is_paused());
        playback.stop();
        assert!(playback.is_finished());
        assert!(!playback.pause(), "a finished playback cannot be paused");
        assert!(
            !playback.resume(),
            "a finished playback has nothing to resume"
        );
    }

    #[test]
    fn read_wav_reads_back_what_save_wav_wrote() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("utterance.wav");
        let speech = Speech::new(vec![0.0, 0.25, -0.25, 0.5], 24_000);
        speech.save_wav(&path).unwrap();

        let (samples, rate) = read_wav(&path).unwrap();
        assert_eq!(rate, 24_000);
        assert_eq!(samples.len(), 4);
        for (read, expected) in samples.iter().zip(speech.samples()) {
            assert!(
                (read - expected).abs() < 1e-3,
                "read {read}, expected {expected}"
            );
        }
    }

    #[test]
    fn read_wav_reports_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let error = read_wav(&dir.path().join("missing.wav")).unwrap_err();
        assert!(matches!(error, SpeakError::Playback(_)), "{error}");
    }

    #[test]
    fn start_rejects_an_empty_utterance() {
        let Err(error) = start_samples(&[], 24_000) else {
            panic!("an empty utterance must not start a stream");
        };
        assert!(matches!(error, SpeakError::Playback(_)), "{error}");
    }

    /// Validation against the real device: plays a short quiet tone through
    /// the default output and waits for the callback to consume it. Ignored
    /// because it needs a working output device; run it by hand with
    /// `cargo test --features speak --lib -- --ignored plays_a_tone`.
    #[test]
    #[ignore = "opens the default output device; run on a machine with audio"]
    fn plays_a_tone_through_the_default_output_device() {
        let rate = 24_000;
        let samples: Vec<f32> = (0..rate / 10)
            .map(|index| {
                let t = index as f32 / rate as f32;
                (t * 440.0 * 2.0 * std::f32::consts::PI).sin() * 0.05
            })
            .collect();
        let playback = start_samples(&samples, rate).expect("open the default output device");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !playback.is_finished() {
            assert!(
                std::time::Instant::now() < deadline,
                "the output callback never consumed the utterance"
            );
            thread::sleep(POLL_INTERVAL);
        }
    }
}
