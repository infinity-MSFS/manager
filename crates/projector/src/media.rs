// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! Decoding a local video file with Windows Media Foundation: whatever
//! Windows can play (MP4/MOV/M4V with H.264 or HEVC, WMV, AVI; MKV on
//! current Windows), with no codec of our own to ship.
//!
//! Two source readers on the same file, one per stream, so the picture and
//! the sound are pulled at their own pace. The video reader scales and
//! converts to RGB32 itself (advanced video processing); the audio reader
//! hands out float PCM, at the device's rate and channel count when it
//! agrees to, otherwise at the file's and [`crate::sync::Resampler`] does
//! the rest.
//!
//! Everything here runs on the player thread, which joins the COM
//! multithreaded apartment first.

#![allow(unsafe_code)] // Media Foundation is COM: every call is `unsafe`.

use std::path::Path;
use std::sync::Once;

use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFAttributes, IMFMediaBuffer, IMFMediaType, IMFSample, IMFSourceReader,
    MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_PIXEL_ASPECT_RATIO,
    MF_MT_SUBTYPE, MF_PD_DURATION, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_AUDIO_STREAM,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READER_MEDIASOURCE,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MF_VERSION, MFAudioFormat_Float,
    MFCreateAttributes, MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Audio,
    MFMediaType_Video, MFSTARTUP_FULL, MFStartup, MFVideoFormat_RGB32,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Variant::{VT_I8, VT_UI8};
use windows::core::{GUID, HSTRING, Interface};

use crate::error::{ProjectorError, Result};

/// 100-nanosecond units per second, Media Foundation's time.
const HNS: f64 = 10_000_000.0;

fn media_err(what: &str) -> impl Fn(windows::core::Error) -> ProjectorError + '_ {
    move |e| ProjectorError::Media(format!("{what}: {}", e.message()))
}

/// Joins the MTA and starts Media Foundation, once per thread / process.
pub(crate) fn init_thread() -> Result<()> {
    static STARTUP: Once = Once::new();
    // SAFETY: plain COM/MF initialisation; S_FALSE (already initialised)
    // is success and RPC_E_CHANGED_MODE means the thread is already in an
    // apartment, which MF can use too.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut result = Ok(());
    STARTUP.call_once(|| {
        // SAFETY: called once for the process; never shut down (the
        // manager keeps MF for its lifetime).
        result = unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }
            .map_err(media_err("Media Foundation did not start"));
    });
    result
}

/// One decoded picture: tightly packed RGB, top row first.
#[derive(Debug, Clone)]
pub(crate) struct Picture {
    pub(crate) pts_s: f64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rgb: Vec<u8>,
}

/// Interleaved float samples at [`AudioReader::rate`] /
/// [`AudioReader::channels`].
#[derive(Debug, Clone)]
pub(crate) struct Sound {
    pub(crate) pts_s: f64,
    pub(crate) samples: Vec<f32>,
}

pub(crate) struct VideoReader {
    reader: IMFSourceReader,
    width: u32,
    height: u32,
    /// Signed bytes per row of the delivered buffers, when no 2D buffer
    /// says so itself.
    stride: i32,
    ended: bool,
}

pub(crate) struct AudioReader {
    reader: IMFSourceReader,
    pub(crate) rate: u32,
    pub(crate) channels: usize,
    ended: bool,
}

impl std::fmt::Debug for VideoReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoReader")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for AudioReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioReader")
            .field("rate", &self.rate)
            .field("channels", &self.channels)
            .finish_non_exhaustive()
    }
}

/// An opened file.
#[derive(Debug)]
pub(crate) struct Media {
    pub(crate) video: VideoReader,
    /// `None` for a silent video.
    pub(crate) audio: Option<AudioReader>,
    pub(crate) duration_s: Option<f64>,
}

const FIRST_VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const FIRST_AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

/// Opens `path`, its picture scaled to fit `max_width` (see
/// [`crate::sync::fit`]) and its sound offered at `rate` × `channels`.
pub(crate) fn open(path: &Path, max_width: u32, rate: u32, channels: usize) -> Result<Media> {
    let url = HSTRING::from(path.as_os_str());
    let video = open_video(&url, max_width)?;
    // A file whose sound cannot be decoded still plays, silently.
    let audio = match open_audio(&url, rate, channels) {
        Ok(a) => a,
        Err(e) => {
            tracing::warn!(error = %e, path = %path.display(), "projector: no usable sound");
            None
        }
    };
    let duration_s = duration(&video.reader);
    Ok(Media {
        video,
        audio,
        duration_s,
    })
}

fn reader(url: &HSTRING, video_processing: bool) -> Result<IMFSourceReader> {
    // SAFETY: COM calls on owned interfaces; MF initialised by init_thread.
    unsafe {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 1).map_err(media_err("reader attributes"))?;
        let attrs = attrs.ok_or_else(|| ProjectorError::Media("reader attributes".into()))?;
        if video_processing {
            attrs
                .SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)
                .map_err(media_err("video processing"))?;
        }
        MFCreateSourceReaderFromURL(url, &attrs).map_err(media_err("cannot open the file"))
    }
}

fn select_only(reader: &IMFSourceReader, stream: u32) -> Result<()> {
    // SAFETY: as above.
    unsafe {
        reader
            .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
            .map_err(media_err("stream selection"))?;
        reader
            .SetStreamSelection(stream, true)
            .map_err(media_err("stream selection"))
    }
}

fn split(packed: u64) -> (u32, u32) {
    ((packed >> 32) as u32, packed as u32)
}

fn open_video(url: &HSTRING, max_width: u32) -> Result<VideoReader> {
    let reader = reader(url, true)?;
    select_only(&reader, FIRST_VIDEO)
        .map_err(|_| ProjectorError::Media("the file has no video".into()))?;
    // SAFETY: as above.
    unsafe {
        let native = reader
            .GetNativeMediaType(FIRST_VIDEO, 0)
            .map_err(media_err("the file has no video"))?;
        let (nw, nh) = split(native.GetUINT64(&MF_MT_FRAME_SIZE).map_err(media_err("frame size"))?);
        // Anamorphic video: scale the width by the pixel aspect.
        let (par_n, par_d) = native
            .GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO)
            .map(split)
            .unwrap_or((1, 1));
        let display_w = if par_n > 0 && par_d > 0 {
            (u64::from(nw) * u64::from(par_n) / u64::from(par_d)) as u32
        } else {
            nw
        };
        let (w, h) = crate::sync::fit(display_w, nh, max_width);

        let want = |sized: bool| -> windows::core::Result<()> {
            let mt: IMFMediaType = MFCreateMediaType()?;
            mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            if sized {
                mt.SetUINT64(&MF_MT_FRAME_SIZE, (u64::from(w) << 32) | u64::from(h))?;
                mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
            }
            reader.SetCurrentMediaType(FIRST_VIDEO, None, &mt)
        };
        if let Err(e) = want(true) {
            tracing::debug!(error = %e.message(), "projector: no scaled output, scaling ourselves");
            want(false).map_err(media_err("cannot convert the video to RGB"))?;
        }
        let current = reader
            .GetCurrentMediaType(FIRST_VIDEO)
            .map_err(media_err("video output"))?;
        let (cw, ch) = split(
            current
                .GetUINT64(&MF_MT_FRAME_SIZE)
                .map_err(media_err("frame size"))?,
        );
        let stride = current
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .map(|s| s as i32)
            .unwrap_or((cw * 4) as i32);
        Ok(VideoReader {
            reader,
            width: cw,
            height: ch,
            stride,
            ended: false,
        })
    }
}

fn open_audio(url: &HSTRING, rate: u32, channels: usize) -> Result<Option<AudioReader>> {
    let reader = reader(url, false)?;
    if select_only(&reader, FIRST_AUDIO).is_err() {
        return Ok(None);
    }
    // SAFETY: as above.
    unsafe {
        if reader.GetNativeMediaType(FIRST_AUDIO, 0).is_err() {
            return Ok(None);
        }
        let want = |exact: bool| -> windows::core::Result<()> {
            let mt: IMFMediaType = MFCreateMediaType()?;
            mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            mt.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float)?;
            mt.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 32)?;
            if exact {
                mt.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
                mt.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels as u32)?;
            }
            reader.SetCurrentMediaType(FIRST_AUDIO, None, &mt)
        };
        if want(true).is_err() {
            want(false).map_err(media_err("cannot decode the sound"))?;
        }
        let current = reader
            .GetCurrentMediaType(FIRST_AUDIO)
            .map_err(media_err("audio output"))?;
        let r = current
            .GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)
            .map_err(media_err("sample rate"))?;
        let c = current
            .GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)
            .map_err(media_err("channels"))?;
        if r == 0 || c == 0 {
            return Ok(None);
        }
        Ok(Some(AudioReader {
            reader,
            rate: r,
            channels: c as usize,
            ended: false,
        }))
    }
}

fn duration(reader: &IMFSourceReader) -> Option<f64> {
    // SAFETY: as above.
    let pv = unsafe {
        reader
            .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
            .ok()?
    };
    // SAFETY: reading the union after checking its tag.
    let hns = unsafe {
        let v = &pv.Anonymous.Anonymous;
        (v.vt == VT_UI8).then(|| v.Anonymous.uhVal)?
    };
    (hns > 0).then(|| hns as f64 / HNS)
}

fn seek(reader: &IMFSourceReader, pos_s: f64) -> Result<()> {
    let mut pv = PROPVARIANT::default();
    // SAFETY: writing a zeroed union's tag and its matching member.
    unsafe {
        let v = &mut *pv.Anonymous.Anonymous;
        v.vt = VT_I8;
        v.Anonymous.hVal = (pos_s.max(0.0) * HNS) as i64;
    }
    // SAFETY: as above; GUID_NULL is 100-ns time.
    unsafe {
        reader
            .SetCurrentPosition(&GUID::zeroed(), &pv)
            .map_err(media_err("seek"))
    }
}

/// One `ReadSample`: `None` at the end of the stream.
fn read(reader: &IMFSourceReader, stream: u32) -> Result<Option<(f64, IMFSample)>> {
    loop {
        let mut flags = 0u32;
        let mut ts = 0i64;
        let mut sample: Option<IMFSample> = None;
        // SAFETY: synchronous ReadSample with out-pointers we own.
        unsafe {
            reader
                .ReadSample(stream, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))
                .map_err(media_err("decode"))?;
        }
        if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
            return Err(ProjectorError::Media("the decoder failed".into()));
        }
        if let Some(s) = sample {
            return Ok(Some((ts as f64 / HNS, s)));
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            return Ok(None);
        }
        // A gap or a format change with no sample: read on.
    }
}

impl VideoReader {
    pub(crate) fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub(crate) fn ended(&self) -> bool {
        self.ended
    }

    pub(crate) fn seek(&mut self, pos_s: f64) -> Result<()> {
        self.ended = false;
        seek(&self.reader, pos_s)
    }

    /// The next picture, `None` at the end.
    pub(crate) fn next(&mut self) -> Result<Option<Picture>> {
        if self.ended {
            return Ok(None);
        }
        let Some((pts_s, sample)) = read(&self.reader, FIRST_VIDEO)? else {
            self.ended = true;
            return Ok(None);
        };
        // SAFETY: as above.
        let buffer: IMFMediaBuffer =
            unsafe { sample.GetBufferByIndex(0) }.map_err(media_err("video buffer"))?;
        let rgb = self.copy_rgb(&buffer)?;
        Ok(Some(Picture {
            pts_s,
            width: self.width,
            height: self.height,
            rgb,
        }))
    }

    /// BGRX rows (top-down or bottom-up) to packed RGB, top row first.
    fn copy_rgb(&self, buffer: &IMFMediaBuffer) -> Result<Vec<u8>> {
        let (w, h) = (self.width as usize, self.height as usize);
        let mut out = vec![0u8; w * h * 3];
        let row_bytes = w * 4;
        let mut convert = |first: *const u8, pitch: isize, len: Option<usize>| {
            bgrx_to_rgb(&mut out, w, h, first, pitch, len)
        };
        if let Ok(b2) = buffer.cast::<IMF2DBuffer>() {
            let mut first: *mut u8 = std::ptr::null_mut();
            let mut pitch = 0i32;
            // SAFETY: Lock2D/Unlock2D pair on a buffer we hold.
            unsafe { b2.Lock2D(&mut first, &mut pitch) }.map_err(media_err("video buffer"))?;
            let r = if first.is_null() || pitch.unsigned_abs() < row_bytes as u32 {
                Err(ProjectorError::Media("video buffer too small".into()))
            } else {
                convert(first, pitch as isize, None)
            };
            // SAFETY: matches the Lock2D above.
            let _ = unsafe { b2.Unlock2D() };
            return r.map(|()| out);
        }
        let mut data: *mut u8 = std::ptr::null_mut();
        let mut len = 0u32;
        // SAFETY: Lock/Unlock pair on a buffer we hold.
        unsafe { buffer.Lock(&mut data, None, Some(&mut len)) }.map_err(media_err("video buffer"))?;
        let r = if data.is_null() {
            Err(ProjectorError::Media("video buffer empty".into()))
        } else {
            let pitch = self.stride as isize;
            // A negative stride is bottom-up: row 0 is the last in memory.
            let first = if pitch < 0 {
                // SAFETY: inside the locked buffer, checked by `convert`.
                unsafe { data.add(pitch.unsigned_abs() * (h.saturating_sub(1))) }
            } else {
                data
            };
            convert(first, pitch, Some(len as usize))
        };
        // SAFETY: matches the Lock above.
        let _ = unsafe { buffer.Unlock() };
        r.map(|()| out)
    }
}

/// Copies `h` BGRX rows, `pitch` bytes apart from row 0 at `first`, into
/// packed RGB. `len`, when known, bounds the memory behind `first`'s
/// buffer and is checked first.
fn bgrx_to_rgb(
    out: &mut [u8],
    w: usize,
    h: usize,
    first: *const u8,
    pitch: isize,
    len: Option<usize>,
) -> Result<()> {
    let row_bytes = w * 4;
    if pitch.unsigned_abs() < row_bytes || out.len() < w * h * 3 {
        return Err(ProjectorError::Media("video buffer too small".into()));
    }
    if let Some(len) = len {
        let span = pitch.unsigned_abs() * h.saturating_sub(1) + row_bytes;
        if span > len {
            return Err(ProjectorError::Media("video buffer too small".into()));
        }
    }
    for y in 0..h {
        // SAFETY: `first` is row 0 of a locked buffer of `h` rows, `pitch`
        // apart, each at least `row_bytes` long (checked above when the
        // length is known; Lock2D guarantees it otherwise).
        let row = unsafe { std::slice::from_raw_parts(first.offset(pitch * y as isize), row_bytes) };
        let dst = &mut out[y * w * 3..(y + 1) * w * 3];
        for (d, s) in dst.chunks_exact_mut(3).zip(row.chunks_exact(4)) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
        }
    }
    Ok(())
}

impl AudioReader {
    pub(crate) fn ended(&self) -> bool {
        self.ended
    }

    pub(crate) fn seek(&mut self, pos_s: f64) -> Result<()> {
        self.ended = false;
        seek(&self.reader, pos_s)
    }

    /// The next run of samples, `None` at the end.
    pub(crate) fn next(&mut self) -> Result<Option<Sound>> {
        if self.ended {
            return Ok(None);
        }
        let Some((pts_s, sample)) = read(&self.reader, FIRST_AUDIO)? else {
            self.ended = true;
            return Ok(None);
        };
        // SAFETY: as above.
        let buffer = unsafe { sample.ConvertToContiguousBuffer() }.map_err(media_err("audio buffer"))?;
        let mut data: *mut u8 = std::ptr::null_mut();
        let mut len = 0u32;
        // SAFETY: Lock/Unlock pair on a buffer we hold.
        unsafe { buffer.Lock(&mut data, None, Some(&mut len)) }.map_err(media_err("audio buffer"))?;
        let samples = if data.is_null() {
            Vec::new()
        } else {
            // SAFETY: `len` bytes are locked at `data`; read as bytes and
            // decode the floats ourselves (no alignment assumption).
            let bytes = unsafe { std::slice::from_raw_parts(data, len as usize) };
            bytes
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect()
        };
        // SAFETY: matches the Lock above.
        let _ = unsafe { buffer.Unlock() };
        Ok(Some(Sound { pts_s, samples }))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::print_stdout)]
    use super::*;

    /// Decodes a real file: `PROJECTOR_TEST_VIDEO=<path> cargo test -p
    /// infinity-projector -- --ignored`.
    #[test]
    #[ignore = "needs a video file"]
    fn decodes_a_real_file() {
        let path = std::env::var("PROJECTOR_TEST_VIDEO").unwrap();
        init_thread().unwrap();
        let mut m = open(Path::new(&path), 480, 48_000, 2).unwrap();
        let (w, h) = m.video.size();
        println!("size {w}x{h}, duration {:?}", m.duration_s);
        assert!(w <= 480 && h <= 270);
        let mut pics = 0;
        let mut last_pts = -1.0;
        while let Some(p) = m.video.next().unwrap() {
            assert_eq!(p.rgb.len(), (p.width * p.height * 3) as usize);
            assert!(p.pts_s > last_pts);
            last_pts = p.pts_s;
            pics += 1;
        }
        println!("{pics} pictures, last at {last_pts:.2}s");
        assert!(pics > 0);
        let a = m.audio.as_mut().unwrap();
        println!("audio {} Hz x {}", a.rate, a.channels);
        let mut samples = 0usize;
        while let Some(s) = a.next().unwrap() {
            samples += s.samples.len();
        }
        let secs = samples as f64 / a.channels as f64 / f64::from(a.rate);
        println!("{secs:.2}s of sound");
        assert!(secs > 0.5);
        // Seek back and read again.
        m.video.seek(1.0).unwrap();
        let p = m.video.next().unwrap().unwrap();
        println!("after seek to 1.0: picture at {:.2}s", p.pts_s);
        assert!(p.pts_s <= 1.05);
        // To eyeball orientation and colour: PROJECTOR_TEST_DUMP=<file.png>.
        if let Ok(out) = std::env::var("PROJECTOR_TEST_DUMP") {
            image::RgbImage::from_raw(p.width, p.height, p.rgb)
                .unwrap()
                .save(out)
                .unwrap();
        }
    }
}
