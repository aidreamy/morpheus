//! Microphone capture through `cpal`.
//!
//! `cpal` opens the system's default input device (WASAPI on Windows,
//! CoreAudio on macOS, ALSA on Linux). The stream callback appends mono
//! samples to a shared buffer: interleaved channels are averaged into one
//! channel and every sample format is converted to normalized `f32`. The
//! device's sample rate is kept as-is; sherpa-onnx resamples to its feature
//! rate during recognition.
//!
//! [`Recorder`] owns the live stream. Calling [`Recorder::stop`] drops the
//! stream before reading the buffer and returns the captured [`Recording`].
//! Dropping the handle also stops the stream.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, StreamConfig};

use super::config::ListenError;

/// Recorded mono audio at the input device's sample rate.
#[derive(Debug, Clone, PartialEq)]
pub struct Recording {
    samples: Vec<f32>,
    sample_rate: u32,
}

impl Recording {
    fn new(samples: Vec<f32>, sample_rate: u32) -> Self {
        Self {
            samples,
            sample_rate,
        }
    }

    /// Normalized `f32` PCM samples (mono).
    #[must_use]
    pub fn samples(&self) -> &[f32] {
        &self.samples
    }

    /// Input sample rate in Hz.
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Length of the recording.
    #[must_use]
    pub fn duration(&self) -> Duration {
        if self.sample_rate == 0 {
            return Duration::ZERO;
        }
        Duration::from_secs_f64(self.samples.len() as f64 / self.sample_rate as f64)
    }

    /// Consume the recording and take the samples.
    #[must_use]
    pub fn into_samples(self) -> Vec<f32> {
        self.samples
    }
}

/// An active microphone capture.
///
/// The stream runs from [`start`](Recorder::start) until [`stop`] is called
/// (or the handle is dropped). The audio callback only appends to a buffer;
/// use `stop` from any thread.
pub struct Recorder {
    samples: Arc<Mutex<Vec<f32>>>,
    error: Arc<Mutex<Option<String>>>,
    sample_rate: u32,
    /// Dropping the stream stops the device. `None` once stopped.
    stream: Option<cpal::Stream>,
}

impl Recorder {
    /// Open the default input device and start capturing.
    ///
    /// The device's default input configuration is used. Its sample format is
    /// converted to `f32` and its channels are mixed down to mono.
    pub fn start() -> Result<Self, ListenError> {
        let host = cpal::default_host();
        let device = host.default_input_device().ok_or_else(|| {
            ListenError::Capture("no input audio device is available".to_string())
        })?;
        let supported = device.default_input_config().map_err(|error| {
            ListenError::Capture(format!(
                "could not read the input device configuration: {error}"
            ))
        })?;
        let config = supported.config();
        if config.channels == 0 {
            return Err(ListenError::Capture(
                "the input device reports zero channels".to_string(),
            ));
        }

        let samples = Arc::new(Mutex::new(Vec::new()));
        let error = Arc::new(Mutex::new(None));
        let stream = open_stream(
            &device,
            config,
            supported.sample_format(),
            Arc::clone(&samples),
            Arc::clone(&error),
        )
        .map_err(|error| {
            ListenError::Capture(format!("could not open the input stream: {error}"))
        })?;
        stream
            .play()
            .map_err(|error| ListenError::Capture(format!("could not start recording: {error}")))?;

        Ok(Self {
            samples,
            error,
            sample_rate: config.sample_rate,
            stream: Some(stream),
        })
    }

    /// Input sample rate in Hz.
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// A copy of everything captured so far, without stopping the stream.
    /// Returns `None` before the device has produced any sample.
    #[must_use]
    pub fn snapshot(&self) -> Option<Recording> {
        let samples = lock(&self.samples).clone();
        if samples.is_empty() {
            return None;
        }
        Some(Recording::new(samples, self.sample_rate))
    }

    /// A copy of the samples captured since `start`, for incremental
    /// analysis such as a streaming voice-activity detector. Returns an empty
    /// vector when no newer samples exist.
    #[must_use]
    pub fn samples_from(&self, start: usize) -> Vec<f32> {
        let samples = lock(&self.samples);
        samples
            .get(start..)
            .map(<[f32]>::to_vec)
            .unwrap_or_default()
    }

    /// Root-mean-square level of the trailing audio in the last `window`.
    /// Returns `0.0` when no samples have arrived.
    #[must_use]
    pub fn recent_rms(&self, window: Duration) -> f32 {
        if self.sample_rate == 0 {
            return 0.0;
        }
        let count = (u64::from(self.sample_rate) * window.as_millis() as u64 / 1000).max(1);
        let samples = lock(&self.samples);
        let start = samples.len().saturating_sub(count as usize);
        rms(&samples[start..])
    }

    /// Live low-band levels for a short recent window, one value per bar in
    /// `0.0..=1.0`.
    #[must_use]
    pub fn bass_levels(&self, bars: usize) -> Vec<f32> {
        if self.sample_rate == 0 || bars == 0 {
            return vec![0.0; bars];
        }
        // ~50 ms: quick to react, stable for a low-band RMS.
        let window = (u64::from(self.sample_rate) / 20).max(1) as usize;
        let samples = lock(&self.samples);
        let start = samples.len().saturating_sub(window);
        crate::bass::band_levels(&samples[start..], self.sample_rate, bars)
    }

    /// Stop capturing and return everything recorded so far.
    ///
    /// Returns [`ListenError::NoAudio`] when the device produced no samples
    /// and [`ListenError::Capture`] when the stream failed while recording.
    pub fn stop(mut self) -> Result<Recording, ListenError> {
        // Drop the stream first so no callback can append after we read.
        self.stream = None;
        if let Some(message) = lock(&self.error).take() {
            return Err(ListenError::Capture(format!(
                "the input stream stopped: {message}"
            )));
        }
        let samples = std::mem::take(&mut *lock(&self.samples));
        if samples.is_empty() {
            return Err(ListenError::NoAudio);
        }
        Ok(Recording::new(samples, self.sample_rate))
    }
}

/// Root-mean-square level of `samples`, or `0.0` when empty.
pub(super) fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f32 = samples.iter().map(|sample| sample * sample).sum();
    (sum / samples.len() as f32).sqrt()
}

/// Lock a buffer shared with the audio callback. The callback never panics,
/// so poisoning cannot happen in normal use; recover instead of aborting.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Append interleaved `data` to `out` as mono `f32`: average the channels of
/// every frame and convert the sample format.
fn append_mono<T>(out: &mut Vec<f32>, data: &[T], channels: usize)
where
    T: Sample,
    f32: FromSample<T>,
{
    if channels == 0 {
        return;
    }
    out.extend(data.chunks(channels).map(|frame| {
        let sum: f32 = frame.iter().map(|&sample| f32::from_sample(sample)).sum();
        sum / frame.len() as f32
    }));
}

/// Build the typed input stream for the device's sample format.
fn build_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    samples: Arc<Mutex<Vec<f32>>>,
    error: Arc<Mutex<Option<String>>>,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = usize::from(config.channels);
    let data_samples = Arc::clone(&samples);
    device.build_input_stream(
        config,
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            let mut out = lock(&data_samples);
            append_mono(&mut out, data, channels);
        },
        move |err: cpal::Error| {
            let mut slot = lock(&error);
            slot.get_or_insert_with(|| err.to_string());
        },
        None,
    )
}

/// Open the default input device with the sample format dispatch.
fn open_stream(
    device: &cpal::Device,
    config: StreamConfig,
    format: SampleFormat,
    samples: Arc<Mutex<Vec<f32>>>,
    error: Arc<Mutex<Option<String>>>,
) -> Result<cpal::Stream, cpal::Error> {
    match format {
        SampleFormat::I8 => build_stream::<i8>(device, config, samples, error),
        SampleFormat::I16 => build_stream::<i16>(device, config, samples, error),
        SampleFormat::I24 => build_stream::<cpal::I24>(device, config, samples, error),
        SampleFormat::I32 => build_stream::<i32>(device, config, samples, error),
        SampleFormat::I64 => build_stream::<i64>(device, config, samples, error),
        SampleFormat::U8 => build_stream::<u8>(device, config, samples, error),
        SampleFormat::U16 => build_stream::<u16>(device, config, samples, error),
        SampleFormat::U24 => build_stream::<cpal::U24>(device, config, samples, error),
        SampleFormat::U32 => build_stream::<u32>(device, config, samples, error),
        SampleFormat::U64 => build_stream::<u64>(device, config, samples, error),
        SampleFormat::F32 => build_stream::<f32>(device, config, samples, error),
        SampleFormat::F64 => build_stream::<f64>(device, config, samples, error),
        SampleFormat::DsdU8 | SampleFormat::DsdU16 | SampleFormat::DsdU32 => {
            Err(cpal::ErrorKind::UnsupportedConfig.into())
        }
        _ => Err(cpal::ErrorKind::UnsupportedConfig.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorder_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        // The TUI and GUI start a recording on a worker thread and keep the
        // handle in their own state afterwards.
        assert_send_sync::<Recorder>();
    }

    #[test]
    fn append_mono_averages_channels_into_one_frame() {
        let mut out = Vec::new();
        append_mono(&mut out, &[1.0f32, 0.0, 0.5, 0.5], 2);
        assert_eq!(out, vec![0.5, 0.5]);
    }

    #[test]
    fn append_mono_converts_integer_samples_to_normalized_f32() {
        let mut out = Vec::new();
        append_mono(&mut out, &[i16::MAX, i16::MIN], 1);
        assert!((out[0] - 1.0).abs() < 1e-3, "got {}", out[0]);
        assert!((out[1] + 1.0).abs() < 1e-3, "got {}", out[1]);
    }

    #[test]
    fn append_mono_ignores_zero_channels() {
        let mut out = vec![0.25];
        append_mono(&mut out, &[1.0f32, 1.0], 0);
        assert_eq!(out, vec![0.25]);
    }

    #[test]
    fn rms_measures_level_and_is_zero_for_empty_audio() {
        assert_eq!(rms(&[]), 0.0);
        assert_eq!(rms(&[0.0, 0.0]), 0.0);
        assert!((rms(&[0.5, -0.5]) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn recording_reports_its_duration_and_keeps_samples() {
        let recording = Recording::new(vec![0.0; 16_000], 16_000);
        assert_eq!(recording.sample_rate(), 16_000);
        assert_eq!(recording.duration(), Duration::from_secs(1));
        assert_eq!(recording.clone().into_samples().len(), 16_000);
        assert_eq!(Recording::new(vec![0.5], 0).duration(), Duration::ZERO);
    }

    /// Validation against the real device: records a short quiet span from
    /// the default input and checks samples arrived. Ignored because it needs
    /// a working input device; run it by hand with
    /// `cargo test --features listen --lib -- --ignored records_a_short_span`.
    #[test]
    #[ignore = "opens the default input device; run on a machine with a microphone"]
    fn records_a_short_span_from_the_default_input_device() {
        let recorder = Recorder::start().expect("open the default input device");
        let rate = recorder.sample_rate();
        assert!(rate > 0);
        std::thread::sleep(Duration::from_millis(200));
        let recording = recorder.stop().expect("capture some samples");
        assert!(!recording.samples().is_empty());
        assert_eq!(recording.sample_rate(), rate);
    }
}
