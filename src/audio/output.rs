//! The cpal output stream and its real-time callback.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig};

use super::Shared;

pub struct Output {
    pub producer: rtrb::Producer<f32>,
    pub rate: u32,
    pub channels: u16,
    pub name: String,
    // Dropping the stream stops the callback.
    _stream: cpal::Stream,
}

impl Output {
    pub fn open(shared: Arc<Shared>) -> Result<Output, String> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| "no audio output device".to_string())?;
        let supported = device
            .default_output_config()
            .map_err(|error| format!("audio device has no usable format: {error}"))?;
        let format = supported.sample_format();
        let config: StreamConfig = supported.into();
        let rate = config.sample_rate;
        let channels = config.channels;
        let name = device
            .description()
            .map(|description| description.name().to_string())
            .unwrap_or_else(|_| "audio output".to_string());

        // One second of interleaved stereo.
        let (producer, consumer) = rtrb::RingBuffer::<f32>::new(rate as usize * 2);

        let stream = match format {
            SampleFormat::F32 => build::<f32>(&device, config, consumer, shared),
            SampleFormat::F64 => build::<f64>(&device, config, consumer, shared),
            SampleFormat::I8 => build::<i8>(&device, config, consumer, shared),
            SampleFormat::I16 => build::<i16>(&device, config, consumer, shared),
            SampleFormat::I24 => build::<cpal::I24>(&device, config, consumer, shared),
            SampleFormat::I32 => build::<i32>(&device, config, consumer, shared),
            SampleFormat::I64 => build::<i64>(&device, config, consumer, shared),
            SampleFormat::U8 => build::<u8>(&device, config, consumer, shared),
            SampleFormat::U16 => build::<u16>(&device, config, consumer, shared),
            SampleFormat::U32 => build::<u32>(&device, config, consumer, shared),
            SampleFormat::U64 => build::<u64>(&device, config, consumer, shared),
            other => Err(format!("unsupported sample format {other}")),
        }?;
        stream.play().map_err(|error| format!("could not start audio: {error}"))?;

        Ok(Output { producer, rate, channels, name, _stream: stream })
    }

    /// Asks the device to run: a browser holds it back until the page's
    /// user has clicked or typed.
    #[cfg(target_family = "wasm")]
    pub fn resume(&self) {
        let _ = self._stream.play();
    }
}

fn build<T>(
    device: &cpal::Device,
    config: StreamConfig,
    mut consumer: rtrb::Consumer<f32>,
    shared: Arc<Shared>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    let rate = config.sample_rate as f32;
    // One-pole smoothing for volume and pause/resume, ~4 ms time constant.
    let smoothing = 1.0 - (-1.0 / (0.004 * rate)).exp();
    let mut gain = 0.0f32;
    let error_shared = shared.clone();

    let callback = move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
        #[cfg(target_family = "wasm")]
        shared.pump_from_callback();
        let now = shared.epoch.elapsed().as_nanos() as u64;
        let timestamp = info.timestamp();
        let latency = timestamp.playback.duration_since(timestamp.callback).as_secs_f32();
        let frames = data.len() / channels.max(1);

        let mut read = shared.read_frames.load(Ordering::Relaxed);

        // Publish the clock: frame `read` starts playing `latency` from now.
        shared.clock.seq.fetch_add(1, Ordering::AcqRel);
        shared.clock.frames.store(read, Ordering::Release);
        shared.clock.nanos.store(now, Ordering::Release);
        shared.clock.seq.fetch_add(1, Ordering::AcqRel);
        shared.latency_frames.store((latency * rate) as u32, Ordering::Relaxed);
        shared.callback_frames.store(frames as u32, Ordering::Relaxed);

        // Skip audio that a seek made obsolete.
        let discard_until = shared.discard_until.load(Ordering::Acquire);
        if read < discard_until {
            let stale = ((discard_until - read) as usize).min(consumer.slots() / 2);
            if let Ok(chunk) = consumer.read_chunk(stale * 2) {
                chunk.commit_all();
                read += stale as u64;
            }
        }

        let playing = shared.playing.load(Ordering::Relaxed);
        let target = if playing { shared.volume() } else { 0.0 };
        // Keep draining briefly after a pause so the fade-out is audible.
        let active = (playing || gain > 1e-4) && read >= discard_until;

        let available = if active { (consumer.slots() / 2).min(frames) } else { 0 };
        let mut consumed = 0;
        if available > 0 {
            if let Ok(chunk) = consumer.read_chunk(available * 2) {
                let (first, second) = chunk.as_slices();
                let mut samples = first.iter().chain(second.iter()).copied();
                for frame in data.chunks_mut(channels).take(available) {
                    let left = samples.next().unwrap_or(0.0);
                    let right = samples.next().unwrap_or(0.0);
                    gain += (target - gain) * smoothing;
                    write_frame(frame, left * gain, right * gain);
                }
                chunk.commit_all();
                consumed = available;
            }
        }
        for frame in data.chunks_mut(channels).skip(consumed) {
            write_frame(frame, 0.0, 0.0);
        }
        if consumed < frames {
            if active && playing && !shared.ended.load(Ordering::Relaxed) {
                shared.underruns.fetch_add(1, Ordering::Relaxed);
            }
            if !playing {
                gain = 0.0;
            }
        }

        shared.read_frames.store(read + consumed as u64, Ordering::Release);
    };

    let on_error = move |error: cpal::Error| {
        use cpal::ErrorKind;
        match error.kind() {
            // Transient conditions that do not invalidate the stream.
            ErrorKind::Xrun | ErrorKind::RealtimeDenied => {}
            _ => error_shared.device_lost.store(true, Ordering::Release),
        }
    };

    device
        .build_output_stream(config, callback, on_error, None)
        .map_err(|error| format!("could not open audio stream: {error}"))
}

#[inline]
fn write_frame<T: SizedSample + FromSample<f32>>(frame: &mut [T], left: f32, right: f32) {
    match frame.len() {
        0 => {}
        1 => frame[0] = T::from_sample((left + right) * 0.5),
        _ => {
            frame[0] = T::from_sample(left);
            frame[1] = T::from_sample(right);
            for extra in &mut frame[2..] {
                *extra = T::from_sample(0.0);
            }
        }
    }
}
