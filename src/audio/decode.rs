//! The decoder of one deck: on a thread of its own, it reads the stream, decodes it, turns it into
//! stereo at the rate the engine picked for it and feeds it into the deck's ring buffer, about a
//! second ahead of what is heard. When the ring is full it waits; the output callback never waits
//! for it.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use rubato::Resampler as _;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo};
use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

use super::stream::{Plan, StreamReader, Stopper};
use crate::manifest::Source;

/// A saved song that cannot be read (changed on disk, or another installation's).
#[derive(Debug)]
pub struct Damaged(pub String);

impl std::fmt::Display for Damaged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Damaged {}

/// A saved DASH song read from a later segment on: the initialisation segment, then the audio
/// from `jump` on (as a stream would send it).
struct Spliced {
    inner: crate::download::crypto::Reader,
    init_len: u64,
    jump: u64,
    pos: u64,
}

impl std::io::Read for Spliced {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        use std::io::Seek as _;
        if self.pos < self.init_len {
            let n = (self.init_len - self.pos).min(out.len() as u64) as usize;
            self.inner.seek(std::io::SeekFrom::Start(self.pos))?;
            let n = self.inner.read(&mut out[..n])?;
            self.pos += n as u64;
            if self.pos == self.init_len {
                self.inner.seek(std::io::SeekFrom::Start(self.jump))?;
            }
            return Ok(n);
        }
        let n = self.inner.read(out)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl std::io::Seek for Spliced {
    fn seek(&mut self, _: std::io::SeekFrom) -> std::io::Result<u64> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "not seekable"))
    }
}

impl MediaSource for Spliced {
    fn is_seekable(&self) -> bool {
        false
    }

    fn byte_len(&self) -> Option<u64> {
        None
    }
}

/// Frames the resampler takes at once.
const CHUNK: usize = 1024;

/// What the decoder found out once the stream was open.
#[derive(Clone, Copy, Debug)]
pub struct Ready {
    /// Length of the track in seconds (0 if unknown).
    pub duration: f64,
    /// Where in the track the first frame of the ring is.
    pub start: f64,
    /// The stream's own sample rate, channels and bits per sample (lossless only).
    pub rate: u32,
    pub channels: u16,
    pub bits: Option<u32>,
}

/// Shared between a deck's decoder thread and the engine.
#[derive(Default)]
pub struct Status {
    ready: OnceLock<Ready>,
    /// Every frame of the track is in the ring.
    finished: AtomicBool,
    /// Frames in the ring after the decoder's last write.
    filled: AtomicU64,
    failed: Mutex<Option<String>>,
}

impl Status {
    pub fn ready(&self) -> Option<Ready> {
        self.ready.get().copied()
    }

    pub fn finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    /// Frames waiting in the ring as of the decoder's last write (it stops writing while the
    /// ring is full, so a paused deck that is ready shows a full ring).
    pub fn filled(&self) -> u64 {
        self.filled.load(Ordering::Relaxed)
    }

    pub fn failed(&self) -> Option<String> {
        self.failed.lock().ok()?.clone()
    }
}

/// The decoder thread of a deck. Dropping it stops the thread (without waiting for it).
pub struct Feed {
    pub status: Arc<Status>,
    /// Ask the decoder to stop; it notices within a few milliseconds.
    stop: Arc<AtomicBool>,
    /// The stream's download, to wake a decoder waiting for bytes.
    stopper: Arc<Mutex<Option<Stopper>>>,
    thread: Option<JoinHandle<()>>,
}

impl Feed {
    /// Decode `source` from `start_at` seconds into `ring` at `out_rate`. `known_duration` is the
    /// track length TIDAL gives, for streams that do not say. An `out_rate` of 0 is decided by the
    /// engine once the stream's own rate is known (see `Status::ready`): the decoder waits for it.
    pub fn start(source: Source, codec: Option<String>, start_at: f64, known_duration: f64, out_rate: Arc<AtomicU32>, ring: rtrb::Producer<f32>) -> Self {
        let status = Arc::new(Status::default());
        let stop = Arc::new(AtomicBool::new(false));
        let stopper = Arc::new(Mutex::new(None));
        let (st, sp, so) = (status.clone(), stop.clone(), stopper.clone());
        let thread = std::thread::Builder::new()
            .name("oxytide-decode".into())
            .spawn(move || {
                let mut job = Job { stop: sp, stopper: so, ring, out_rate };
                if let Err(e) = job.run(&source, codec.as_deref(), start_at, known_duration, &st) {
                    if !job.stopped() {
                        let e = crate::http::describe(&e);
                        log::warn!("decoding failed: {e}");
                        if let Ok(mut f) = st.failed.lock() {
                            *f = Some(e);
                        }
                        crate::wake::wake();
                    }
                }
            })
            .map_err(|e| log::error!("no decoder thread: {e}"))
            .ok();
        if thread.is_none() {
            if let Ok(mut f) = status.failed.lock() {
                *f = Some("no decoder thread".into());
            }
        }
        Self { status, stop, stopper, thread }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(s) = self.stopper.lock().ok().and_then(|s| s.clone()) {
            s.stop();
        }
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.stop();
        // the thread ends on its own; nobody needs to wait for it
        drop(self.thread.take());
    }
}

struct Job {
    stop: Arc<AtomicBool>,
    stopper: Arc<Mutex<Option<Stopper>>>,
    ring: rtrb::Producer<f32>,
    out_rate: Arc<AtomicU32>,
}

/// The decoder's view of a deck's position: decoded frames are dropped until `skip` is 0.
struct Output {
    resampler: Option<rubato::Fft<f32>>,
    /// Interleaved stereo waiting for the resampler.
    pending: Vec<f32>,
    out_buf: Vec<f32>,
    /// Resampler output still to drop (its delay).
    delay: usize,
    in_frames: u64,
    out_frames: u64,
    ratio: f64,
}

impl Job {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed) || self.ring.is_abandoned()
    }

    fn open(&self, plan: Plan) -> Result<StreamReader> {
        let reader = StreamReader::start(plan);
        if let Ok(mut s) = self.stopper.lock() {
            *s = Some(reader.stopper());
        }
        if self.stopped() {
            reader.stopper().stop();
        }
        reader.ready().context("opening the stream")?;
        Ok(reader)
    }

    fn run(&mut self, source: &Source, codec: Option<&str>, start_at: f64, known_duration: f64, status: &Status) -> Result<()> {
        let began = std::time::Instant::now();
        let mut hint = Hint::new();
        // where the stream begins in the track, and how much to drop after that to reach start_at
        let file_hint = match codec {
            Some(c) if c.starts_with("FLAC") => "flac",
            Some(c) if c.starts_with("MP4A") || c.starts_with("AAC") => "m4a",
            _ => "flac",
        };
        let (reader, offset): (Box<dyn MediaSource>, f64) = match source {
            Source::File(url) => {
                hint.with_extension(file_hint);
                (Box::new(self.open(Plan::File(url.clone()))?), 0.0)
            }
            Source::Segments { init, media, starts } => {
                hint.with_extension("mp4");
                // start at the segment that holds start_at
                let k = starts.iter().rposition(|s| *s <= start_at).unwrap_or(0);
                let urls = std::iter::once(init.clone()).chain(media[k..].iter().cloned()).collect();
                (Box::new(self.open(Plan::Sequence(urls))?), starts.get(k).copied().unwrap_or(0.0))
            }
            Source::Local(local) => {
                let reader = crate::download::crypto::Reader::open(&local.path, &local.key, local.track_id).map_err(|e| anyhow!(Damaged(e.to_string())))?;
                match &local.segments {
                    None => {
                        hint.with_extension(file_hint);
                        (Box::new(reader), 0.0)
                    }
                    Some(seg) => {
                        hint.with_extension("mp4");
                        let k = seg.starts.iter().rposition(|s| *s <= start_at).unwrap_or(0);
                        let jump = seg.offsets.get(k).copied().unwrap_or(seg.init_len);
                        (Box::new(Spliced { inner: reader, init_len: seg.init_len, jump, pos: 0 }), seg.starts.get(k).copied().unwrap_or(0.0))
                    }
                }
            }
        };
        log::debug!("stream open after {:?}", began.elapsed());
        let seekable = reader.is_seekable();
        let mss = MediaSourceStream::new(reader, MediaSourceStreamOptions::default());
        let probed = symphonia::default::get_probe()
            .format(&hint, mss, &FormatOptions { enable_gapless: true, ..Default::default() }, &MetadataOptions::default())
            .map_err(|e| anyhow!("unknown stream format: {e}"))?;
        let mut format = probed.format;
        let track = format
            .default_track()
            .filter(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .or_else(|| format.tracks().iter().find(|t| t.codec_params.codec != CODEC_TYPE_NULL))
            .ok_or_else(|| anyhow!("no audio in the stream"))?
            .clone();
        let params = &track.codec_params;
        let rate = params.sample_rate.ok_or_else(|| anyhow!("stream without a sample rate"))?;
        let mut decoder = symphonia::default::get_codecs().make(params, &DecoderOptions::default()).map_err(|e| anyhow!("unsupported codec: {e}"))?;
        let duration = match (source, params.n_frames) {
            (_, Some(n)) if n > 0 && seekable => n as f64 / f64::from(rate),
            _ => known_duration,
        };

        // frames of the track (at its own rate) to drop before the first one heard
        let mut skip: u64 = 0;
        let mut start = offset;
        if start_at - offset > 0.05 {
            if seekable {
                let seeked = format
                    .seek(SeekMode::Accurate, SeekTo::Time { time: Time::from(start_at), track_id: Some(track.id) })
                    .map_err(|e| anyhow!("seeking failed: {e}"))?;
                decoder.reset();
                // a timestamp in the track's time base: with codecs we play that is the sample rate
                start = seeked.required_ts as f64 / f64::from(rate);
                skip = seeked.required_ts.saturating_sub(seeked.actual_ts);
            } else {
                skip = ((start_at - offset) * f64::from(rate)) as u64;
                start = start_at;
            }
        }
        log::debug!("decoder ready after {:?} (at {start:.2} s)", began.elapsed());
        let channels = params.channels.map_or(2, |c| u16::try_from(c.count()).unwrap_or(2));
        let bits = params.bits_per_sample.filter(|b| (1..=64).contains(b));
        let _ = status.ready.set(Ready { duration, start: start.max(0.0), rate, channels, bits });
        crate::wake::wake();

        // the engine picks the rate to write at, now that it knows the stream's
        let out_rate = loop {
            let r = self.out_rate.load(Ordering::Acquire);
            if r > 0 {
                break r;
            }
            if self.stopped() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        let mut out = Output::new(rate, out_rate)?;
        let mut samples: Option<SampleBuffer<f32>> = None;
        let mut stereo: Vec<f32> = Vec::new();
        loop {
            if self.stopped() {
                return Ok(());
            }
            let packet = match format.next_packet() {
                Ok(p) => p,
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(SymError::ResetRequired) => break,
                Err(e) => return Err(anyhow!("reading the stream: {e}")),
            };
            if packet.track_id() != track.id {
                continue;
            }
            let decoded = match decoder.decode(&packet) {
                Ok(d) => d,
                // a damaged packet: skip it, as players do
                Err(SymError::DecodeError(e)) => {
                    log::debug!("skipped a damaged packet: {e}");
                    continue;
                }
                Err(e) => return Err(anyhow!("decoding: {e}")),
            };
            let spec = *decoded.spec();
            let frames = decoded.frames();
            if frames == 0 {
                continue;
            }
            let buf = match &mut samples {
                Some(b) if b.capacity() >= frames * spec.channels.count() => b,
                _ => samples.insert(SampleBuffer::new(decoded.capacity() as u64, spec)),
            };
            buf.copy_interleaved_ref(decoded);
            let channels = spec.channels.count().max(1);
            let data = buf.samples();
            stereo.clear();
            for frame in data.chunks_exact(channels) {
                let (l, r) = if channels == 1 { (frame[0], frame[0]) } else { (frame[0], frame[1]) };
                stereo.push(l);
                stereo.push(r);
            }
            let mut from = 0;
            if skip > 0 {
                let n = (skip as usize).min(stereo.len() / 2);
                skip -= n as u64;
                from = n * 2;
            }
            out.push(&stereo[from..], &mut self.ring, &self.stop)?;
            let waiting = self.ring.buffer().capacity() - self.ring.slots();
            status.filled.store((waiting / 2) as u64, Ordering::Relaxed);
        }
        out.finish(&mut self.ring, &self.stop)?;
        status.finished.store(true, Ordering::Release);
        crate::wake::wake();
        Ok(())
    }
}

impl Output {
    fn new(in_rate: u32, out_rate: u32) -> Result<Self> {
        let resampler = if in_rate == out_rate {
            None
        } else {
            Some(rubato::Fft::<f32>::new(in_rate as usize, out_rate as usize, CHUNK, 2, rubato::FixedSync::Input).map_err(|e| anyhow!("no resampler: {e}"))?)
        };
        let (out_len, delay) = resampler.as_ref().map_or((0, 0), |r| (r.output_frames_max() * 2, r.output_delay()));
        Ok(Self {
            resampler,
            pending: Vec::with_capacity(CHUNK * 4),
            out_buf: vec![0.0; out_len],
            delay,
            in_frames: 0,
            out_frames: 0,
            ratio: f64::from(out_rate) / f64::from(in_rate),
        })
    }

    /// Interleaved stereo at the stream's rate.
    fn push(&mut self, stereo: &[f32], ring: &mut rtrb::Producer<f32>, stop: &AtomicBool) -> Result<()> {
        self.in_frames += (stereo.len() / 2) as u64;
        if self.resampler.is_none() {
            return write(ring, stereo, stop);
        }
        self.pending.extend_from_slice(stereo);
        while self.pending.len() >= CHUNK * 2 {
            self.run_chunk(CHUNK, ring, stop)?;
            self.pending.drain(..CHUNK * 2);
        }
        Ok(())
    }

    fn run_chunk(&mut self, frames: usize, ring: &mut rtrb::Producer<f32>, stop: &AtomicBool) -> Result<()> {
        let Some(resampler) = &mut self.resampler else { return Ok(()) };
        let mut input = [0.0f32; CHUNK * 2];
        input[..frames * 2].copy_from_slice(&self.pending[..frames * 2]);
        let adapter_in = rubato::audioadapter_buffers::direct::InterleavedSlice::new(&input[..], 2, CHUNK).map_err(|e| anyhow!("{e}"))?;
        let max = self.out_buf.len() / 2;
        let mut adapter_out = rubato::audioadapter_buffers::direct::InterleavedSlice::new_mut(&mut self.out_buf[..], 2, max).map_err(|e| anyhow!("{e}"))?;
        let indexing = rubato::Indexing { input_offset: 0, output_offset: 0, partial_len: (frames < CHUNK).then_some(frames), active_channels_mask: None };
        let (_, produced) = resampler.process_into_buffer(&adapter_in, &mut adapter_out, Some(&indexing)).map_err(|e| anyhow!("resampling: {e}"))?;
        let mut from = 0;
        if self.delay > 0 {
            let n = self.delay.min(produced);
            self.delay -= n;
            from = n;
        }
        // never more than the input is worth: the tail of the last chunk is the resampler's padding
        let expected = (self.in_frames as f64 * self.ratio).round() as u64;
        let room = expected.saturating_sub(self.out_frames) as usize;
        let to = produced.min(from + room);
        if to > from {
            self.out_frames += (to - from) as u64;
            write(ring, &self.out_buf[from * 2..to * 2], stop)?;
        }
        Ok(())
    }

    /// The end of the stream: push what the resampler still holds.
    fn finish(&mut self, ring: &mut rtrb::Producer<f32>, stop: &AtomicBool) -> Result<()> {
        if self.resampler.is_none() {
            return Ok(());
        }
        let rest = self.pending.len() / 2;
        if rest > 0 {
            self.run_chunk(rest, ring, stop)?;
            self.pending.clear();
        }
        // zeros push the delayed tail out
        let expected = (self.in_frames as f64 * self.ratio).round() as u64;
        let mut guard = 0;
        while self.out_frames < expected && guard < 16 {
            self.pending.clear();
            self.pending.resize(CHUNK * 2, 0.0);
            self.run_chunk(CHUNK, ring, stop)?;
            guard += 1;
        }
        self.pending.clear();
        Ok(())
    }
}

/// Put samples into the ring, waiting while it is full.
fn write(ring: &mut rtrb::Producer<f32>, mut samples: &[f32], stop: &AtomicBool) -> Result<()> {
    while !samples.is_empty() {
        if stop.load(Ordering::Relaxed) || ring.is_abandoned() {
            return Err(anyhow!("stopped"));
        }
        // whole frames only, so the callback never sees half of one
        let room = ring.slots() & !1;
        if room == 0 {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        let n = room.min(samples.len());
        let (done, _) = ring.push_partial_slice(&samples[..n]);
        samples = &samples[done.len()..];
    }
    Ok(())
}

/// Decode up to `frames` frames of `source` from `start_at` at `out_rate` (tests).
#[cfg(test)]
pub fn decode_some(source: Source, codec: Option<String>, start_at: f64, out_rate: u32, frames: usize) -> Result<(Ready, Vec<f32>)> {
    let (producer, mut consumer) = rtrb::RingBuffer::new(out_rate as usize * 2);
    let feed = Feed::start(source, codec, start_at, 0.0, Arc::new(AtomicU32::new(out_rate)), producer);
    let mut out = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while out.len() < frames * 2 && std::time::Instant::now() < deadline {
        if let Some(e) = feed.status.failed() {
            return Err(anyhow!(e));
        }
        match consumer.pop() {
            Ok(s) => out.push(s),
            Err(_) if feed.status.finished() => break,
            Err(_) => std::thread::sleep(Duration::from_millis(2)),
        }
    }
    let ready = feed.status.ready().ok_or_else(|| anyhow!("never ready"))?;
    Ok((ready, out))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::Arc;

    /// A WAV file: 16-bit stereo at `rate`, a 440 Hz sine on the left and its frame number
    /// (scaled) on the right.
    pub fn wav(rate: u32, secs: f64) -> Vec<u8> {
        let frames = (f64::from(rate) * secs) as u32;
        let mut out = Vec::new();
        let data_len = frames * 4;
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * 4).to_le_bytes());
        out.extend_from_slice(&4u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for i in 0..frames {
            let s = ((f64::from(i) * 440.0 * std::f64::consts::TAU / f64::from(rate)).sin() * 16000.0) as i16;
            out.extend_from_slice(&s.to_le_bytes());
            out.extend_from_slice(&((i % 30000) as i16).to_le_bytes());
        }
        out
    }

    #[test]
    fn decodes_a_stream_from_the_start_and_from_the_middle() {
        let (url, _) = super::super::stream::tests::serve(Arc::new(wav(48_000, 6.0)), true);
        let (ready, pcm) = decode_some(Source::File(url.clone()), None, 0.0, 48_000, 48_000).unwrap();
        assert!((ready.duration - 6.0).abs() < 0.01, "{}", ready.duration);
        assert_eq!(ready.start, 0.0);
        assert_eq!(pcm.len(), 96_000);
        // the right channel counts the frames: no frame lost or doubled
        assert!((pcm[2 * 1000 + 1] * 32768.0 - 1000.0).abs() < 1.0);

        let (ready, pcm) = decode_some(Source::File(url), None, 4.0, 48_000, 1000).unwrap();
        assert!((ready.start - 4.0).abs() < 0.01, "{}", ready.start);
        let first = (pcm[1] * 32768.0).round() as i64;
        assert!((first - (4 * 48_000) % 30_000).abs() <= 1, "{first}");
    }

    #[test]
    fn resamples_to_the_output_rate_without_losing_length() {
        let (url, _) = super::super::stream::tests::serve(Arc::new(wav(44_100, 2.0)), true);
        let (ready, pcm) = decode_some(Source::File(url), None, 0.0, 48_000, 1_000_000).unwrap();
        assert!((ready.duration - 2.0).abs() < 0.01);
        // 2 s at 48 kHz, give or take a frame
        assert!((pcm.len() as i64 / 2 - 96_000).abs() <= 1, "{}", pcm.len() / 2);
        // the sine is still a sine of about the same level
        let peak = pcm.iter().step_by(2).fold(0f32, |m, s| m.max(s.abs()));
        assert!(peak > 0.4 && peak < 0.55, "{peak}");
    }
}
