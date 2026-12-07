// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The projector's sound on the PC's default output device.
//!
//! The player fills a queue of interleaved float samples at the device's
//! rate and channel count; the device's callback drains it while the
//! projector plays; what is left in it gives the media clock.
//! Paused, the callback plays silence and drains nothing, so the clock
//! holds. The level ramps toward its target over a few milliseconds so a
//! volume change or the listener walking through the cabin never clicks.
//!
//! cpal's stream is not `Send`, so it lives on a thread of its own, which
//! ends when the [`AudioOut`] is dropped.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};

/// The level ramp's time constant.
const RAMP_S: f32 = 0.03;

#[derive(Debug, Default)]
pub(crate) struct Shared {
    queue: Mutex<VecDeque<f32>>,
    running: AtomicBool,
    /// Target level, `f32` bits.
    gain: AtomicU32,
    /// The device failed (unplugged, changed): open it again.
    failed: AtomicBool,
}

#[derive(Debug)]
pub(crate) struct AudioOut {
    pub(crate) rate: u32,
    pub(crate) channels: usize,
    pub(crate) device: String,
    shared: Arc<Shared>,
    stop: Option<mpsc::Sender<()>>,
}

impl AudioOut {
    /// Opens the default output device.
    pub(crate) fn open() -> Result<Self, String> {
        let shared = Arc::new(Shared::default());
        let (ready_tx, ready_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let thread_shared = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("projector-audio".into())
            .spawn(move || match build(thread_shared) {
                Ok((stream, info)) => {
                    let _ = ready_tx.send(Ok(info));
                    // Holds the stream until the AudioOut goes.
                    let _ = stop_rx.recv();
                    drop(stream);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            })
            .map_err(|e| format!("audio thread: {e}"))?;
        let (rate, channels, device) = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "the audio device did not open".to_owned())??;
        Ok(Self {
            rate,
            channels,
            device,
            shared,
            stop: Some(stop_tx),
        })
    }

    fn queue(&self) -> MutexGuard<'_, VecDeque<f32>> {
        lock(&self.shared.queue)
    }

    /// Frames waiting to be played.
    pub(crate) fn queued_frames(&self) -> usize {
        self.queue().len() / self.channels.max(1)
    }

    pub(crate) fn push(&self, samples: &[f32]) {
        self.queue().extend(samples.iter().copied());
    }

    /// Drop everything queued, as for a seek or a new item.
    pub(crate) fn clear(&self) {
        self.queue().clear();
    }

    pub(crate) fn set_running(&self, running: bool) {
        self.shared.running.store(running, Ordering::Release);
    }

    pub(crate) fn set_gain(&self, gain: f32) {
        let g = if gain.is_finite() { gain.clamp(0.0, 1.0) } else { 0.0 };
        self.shared.gain.store(g.to_bits(), Ordering::Release);
    }

    pub(crate) fn failed(&self) -> bool {
        self.shared.failed.load(Ordering::Acquire)
    }
}

impl Drop for AudioOut {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

type Info = (u32, usize, String);

fn build(shared: Arc<Shared>) -> Result<(cpal::Stream, Info), String> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| "no audio output device".to_owned())?;
    #[allow(deprecated)]
    let name = device.name().unwrap_or_else(|_| "default output".into());
    let supported = device
        .default_output_config()
        .map_err(|e| format!("{name}: {e}"))?;
    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let (rate, channels) = (config.sample_rate.0, usize::from(config.channels));
    let stream = match format {
        SampleFormat::F32 => stream::<f32>(&device, &config, shared),
        SampleFormat::I16 => stream::<i16>(&device, &config, shared),
        SampleFormat::U16 => stream::<u16>(&device, &config, shared),
        SampleFormat::I32 => stream::<i32>(&device, &config, shared),
        other => return Err(format!("{name}: unsupported sample format {other}")),
    }
    .map_err(|e| format!("{name}: {e}"))?;
    stream.play().map_err(|e| format!("{name}: {e}"))?;
    Ok((stream, (rate, channels, name)))
}

fn stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    shared: Arc<Shared>,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = usize::from(config.channels).max(1);
    let k = 1.0 - (-1.0 / (RAMP_S * config.sample_rate.0 as f32)).exp();
    let mut level = 0.0f32;
    let err_shared = Arc::clone(&shared);
    device.build_output_stream(
        config,
        move |out: &mut [T], _| {
            let running = shared.running.load(Ordering::Acquire);
            let target = f32::from_bits(shared.gain.load(Ordering::Acquire));
            let mut q = lock(&shared.queue);
            for frame in out.chunks_mut(channels) {
                let have = running && q.len() >= channels;
                level += ((if have { target } else { 0.0 }) - level) * k;
                for s in frame.iter_mut() {
                    let v = if have { q.pop_front().unwrap_or(0.0) } else { 0.0 };
                    *s = T::from_sample(v * level);
                }
            }
        },
        move |e| {
            tracing::warn!(error = %e, "projector: audio device error");
            err_shared.failed.store(true, Ordering::Release);
        },
        None,
    )
}
