//! Audio engine: symphonia decoding -> lock-free ring buffer -> cpal output.
//!
//! One background thread owns the decoder and the output stream. The UI talks to it
//! through commands and reads the shared state (position, segments, visualisation).

use std::collections::VecDeque;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig};
use crossbeam_channel::{Receiver, Sender, unbounded};
use rtrb::{Consumer, Producer, RingBuffer};
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Time, TimeBase};

pub const VIS_LEN: usize = 2048;

fn debug() -> bool {
    static D: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *D.get_or_init(|| std::env::var_os("FOOBAR2001_DEBUG").is_some())
}

fn t0() -> Instant {
    static T: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *T.get_or_init(Instant::now)
}

#[derive(Clone, Debug)]
pub struct PlayItem {
    pub radio: Option<Arc<crate::radio::Connection>>,
    pub member: Option<String>,
    pub id: u64,
    pub path: PathBuf,
    /// Linear gain (ReplayGain etc.) applied while decoding.
    pub gain: f32,
}

enum Cmd {
    Play(PlayItem),
    SetNext(Option<PlayItem>),
    Seek(f64),
    Stop,
}

/// A stretch of the output stream that belongs to one track.
#[derive(Clone, Debug)]
struct Segment {
    start: u64,
    id: u64,
    offset: f64,
}

struct Shared {
    played: AtomicU64,
    paused: AtomicBool,
    flush: AtomicBool,
    volume: AtomicU32,
    out_rate: AtomicU32,
    stopped: AtomicBool,
    segments: Mutex<VecDeque<Segment>>,
    vis: Mutex<VisBuf>,
    capture: Mutex<Option<Vec<f32>>>,
    error: Mutex<Option<(u64, String)>>,
}

struct VisBuf {
    l: Vec<f32>,
    r: Vec<f32>,
    pos: usize,
}

#[derive(Clone)]
pub struct Player {
    tx: Sender<Cmd>,
    sh: Arc<Shared>,
}

impl Player {
    pub fn new() -> Self {
        let sh = Arc::new(Shared {
            played: AtomicU64::new(0),
            paused: AtomicBool::new(false),
            flush: AtomicBool::new(false),
            volume: AtomicU32::new(1.0f32.to_bits()),
            out_rate: AtomicU32::new(44100),
            stopped: AtomicBool::new(true),
            segments: Mutex::new(VecDeque::new()),
            capture: Mutex::new(None),
            vis: Mutex::new(VisBuf { l: vec![0.0; VIS_LEN], r: vec![0.0; VIS_LEN], pos: 0 }),
            error: Mutex::new(None),
        });
        let (tx, rx) = unbounded();
        let sh2 = sh.clone();
        std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || Engine::new(sh2, rx).run())
            .expect("spawn audio thread");
        Player { tx, sh }
    }

    pub fn play(&self, item: PlayItem) {
        self.sh.paused.store(false, Ordering::Relaxed);
        let _ = self.tx.send(Cmd::Play(item));
    }
    pub fn set_next(&self, item: Option<PlayItem>) {
        let _ = self.tx.send(Cmd::SetNext(item));
    }
    pub fn seek(&self, secs: f64) {
        let _ = self.tx.send(Cmd::Seek(secs.max(0.0)));
    }
    pub fn stop(&self) {
        self.sh.paused.store(false, Ordering::Relaxed);
        let _ = self.tx.send(Cmd::Stop);
    }
    pub fn set_paused(&self, p: bool) {
        self.sh.paused.store(p, Ordering::Relaxed);
    }
    pub fn paused(&self) -> bool {
        self.sh.paused.load(Ordering::Relaxed)
    }
    pub fn set_volume(&self, gain: f32) {
        self.sh.volume.store(gain.to_bits(), Ordering::Relaxed);
    }
    pub fn take_error(&self) -> Option<(u64, String)> {
        self.sh.error.lock().unwrap().take()
    }

    /// Currently audible track id and position in seconds.
    pub fn now(&self) -> Option<(u64, f64)> {
        if self.sh.stopped.load(Ordering::Acquire) {
            return None;
        }
        let played = self.sh.played.load(Ordering::Acquire);
        let rate = self.sh.out_rate.load(Ordering::Relaxed).max(1) as f64;
        let mut segs = self.sh.segments.lock().unwrap();
        while segs.len() > 1 && segs[1].start <= played {
            segs.pop_front();
        }
        let s = segs.front()?;
        let pos = s.offset + played.saturating_sub(s.start) as f64 / rate;
        Some((s.id, pos))
    }

    pub fn start_capture(&self) {
        let capacity = self.sh.out_rate.load(Ordering::Relaxed) as usize * 12;
        *self.sh.capture.lock().unwrap() = Some(Vec::with_capacity(capacity));
    }
    pub fn take_capture(&self) -> Option<(Vec<f32>, u32)> {
        let rate = self.sh.out_rate.load(Ordering::Relaxed);
        let mut capture = self.sh.capture.lock().unwrap();
        if capture.as_ref().is_some_and(|samples| samples.len() >= rate as usize * 12) {
            capture.take().map(|samples| (samples, rate))
        } else { None }
    }
    pub fn cancel_capture(&self) { *self.sh.capture.lock().unwrap() = None; }
    /// Copy of the most recent mono samples (oldest first) and the output rate.
    pub fn vis_samples(&self, out: &mut Vec<f32>) -> u32 {
        out.clear();
        let v = self.sh.vis.lock().unwrap();
        let (l, r) = (&v.l, &v.r);
        out.extend((v.pos..VIS_LEN).chain(0..v.pos).map(|i| (l[i] + r[i]) * 0.5));
        self.sh.out_rate.load(Ordering::Relaxed)
    }

    /// Copy of the most recent left/right samples (oldest first) and the output rate.
    pub fn vis_stereo(&self, l_out: &mut Vec<f32>, r_out: &mut Vec<f32>) -> u32 {
        l_out.clear();
        r_out.clear();
        let v = self.sh.vis.lock().unwrap();
        l_out.extend_from_slice(&v.l[v.pos..]);
        l_out.extend_from_slice(&v.l[..v.pos]);
        r_out.extend_from_slice(&v.r[v.pos..]);
        r_out.extend_from_slice(&v.r[..v.pos]);
        self.sh.out_rate.load(Ordering::Relaxed)
    }
}

// ---------------------------------------------------------------------------------------------

struct Source {
    decoder: SourceDecoder,
    time_base: Option<TimeBase>,
    rate: u32,
    gain: f32,
    id: u64,
    skip_frames: u64,
}

enum SourceDecoder {
    Symphonia { format: Box<dyn FormatReader>, decoder: Box<dyn AudioDecoder>, track_id: u32 },
    OpenMpt(openmpt::module::Module),
    Retro(crate::retro::Retro),
}

fn open_source(item: &PlayItem) -> Result<Source, String> {
    if item.path.extension().and_then(|e| e.to_str()).is_some_and(|e| ["mid", "midi", "spc", "rsn"].contains(&e.to_ascii_lowercase().as_str())) {
        let decoder = crate::retro::Retro::open(&item.path, item.member.as_deref())?;
        return Ok(Source { rate: decoder.rate(), decoder: SourceDecoder::Retro(decoder), time_base: None, gain: item.gain, id: item.id, skip_frames: 0 });
    }
    if is_module_file(&item.path) {
        return open_module_source(item);
    }
    let input: Box<dyn symphonia::core::io::MediaSource> = if let Some(connection) = &item.radio {
        Box::new(symphonia::core::io::ReadOnlySource::new(connection.reader()?))
    } else {
        Box::new(File::open(&item.path).map_err(|e| format!("{}: {e}", item.path.display()))?)
    };
    let mss = MediaSourceStream::new(input, Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = item.path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let format = symphonia::default::get_probe()
        .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
        .map_err(|e| item.radio.as_ref().and_then(|c| c.failure()).unwrap_or_else(|| if item.radio.is_some() { format!("Station stream could not be decoded ({e})") } else { format!("{}: unsupported format ({e})", file_name(&item.path)) }))?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| format!("{}: no audio track", file_name(&item.path)))?;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or_else(|| format!("{}: no audio codec parameters", file_name(&item.path)))?;
    let rate = params.sample_rate.unwrap_or(44100);
    let decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|e| format!("{}: unsupported codec ({e})", file_name(&item.path)))?;
    let track_id = track.id;
    let time_base = track.time_base;
    Ok(Source { decoder: SourceDecoder::Symphonia { format, decoder, track_id }, time_base, rate, gain: item.gain, id: item.id, skip_frames: 0 })
}

fn is_module_file(path: &Path) -> bool {
    matches!(path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(), Some("mod" | "xm" | "s3m" | "it" | "mptm" | "mtm" | "669" | "amf" | "ams" | "dbm" | "dmf" | "dsm" | "far" | "gdm" | "med" | "okt" | "ptm" | "stm" | "ult" | "umx"))
}

fn open_module_source(item: &PlayItem) -> Result<Source, String> {
    let mut bytes = std::fs::read(&item.path).map_err(|e| format!("{}: {e}", item.path.display()))?;
    let mut module = openmpt::module::Module::create_from_memory(&mut bytes, openmpt::module::Logger::None, &[])
        .map_err(|_| format!("{}: unsupported tracker module", file_name(&item.path)))?;
    module.set_repeat_count(0);
    Ok(Source {
        decoder: SourceDecoder::OpenMpt(module), time_base: None, rate: 48000,
        gain: item.gain, id: item.id, skip_frames: 0,
    })
}

pub(crate) fn probe_radio(item: &PlayItem) -> Result<(), String> {
    let mut source = open_source(item)?;
    let mut scratch = Vec::new();
    let mut samples = Vec::new();
    match source.decode_into(&mut scratch, &mut samples)? {
        Decoded::Frames if !samples.is_empty() => Ok(()),
        _ => Err("Station sent no audio".into()),
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

enum Decoded {
    Frames,
    Eof,
}

impl Source {
    /// Decode one packet into interleaved stereo f32 appended to `out`.
    fn decode_into(&mut self, scratch: &mut Vec<f32>, out: &mut Vec<f32>) -> Result<Decoded, String> {
        loop {
            let (format, decoder, track_id) = match &mut self.decoder {
                SourceDecoder::Retro(retro) => {
                    let start = out.len();
                    if !retro.render(out)? { return Ok(Decoded::Eof); }
                    for sample in &mut out[start..] { *sample *= self.gain; }
                    return Ok(Decoded::Frames);
                }
                SourceDecoder::OpenMpt(module) => {
                    let mut samples = Vec::with_capacity(4096);
                    let frames = module.read_interleaved_float_stereo(48000, &mut samples);
                    if frames == 0 { return Ok(Decoded::Eof); }
                    // Vec length is zero after capacity allocation, the C API writes into
                    // its allocation. Set the initialized length before reading samples.
                    unsafe { samples.set_len(frames * 2); }
                    out.extend(samples.into_iter().map(|s| s * self.gain));
                    return Ok(Decoded::Frames);
                }
                SourceDecoder::Symphonia { format, decoder, track_id } => (format, decoder, *track_id),
            };
            let packet = match format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => return Ok(Decoded::Eof),
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return Ok(Decoded::Eof);
                }
                Err(SymError::ResetRequired) => {
                    decoder.reset();
                    continue;
                }
                Err(e) => return Err(e.to_string()),
            };
            if packet.track_id != track_id {
                continue;
            }
            let buf = match decoder.decode(&packet) {
                Ok(b) => b,
                Err(SymError::DecodeError(_)) => continue,
                Err(e) => return Err(e.to_string()),
            };
            let ch = buf.spec().channels().count().max(1);
            scratch.resize(buf.samples_interleaved(), 0.0);
            buf.copy_to_slice_interleaved(&mut scratch[..]);
            let frames = scratch.len() / ch;
            let skip = (self.skip_frames as usize).min(frames);
            self.skip_frames -= skip as u64;
            let g = self.gain;
            for f in skip..frames {
                let s = &scratch[f * ch..f * ch + ch];
                let (l, r) = match ch {
                    1 => (s[0], s[0]),
                    2 => (s[0], s[1]),
                    // Standard 5.1/7.1 order: FL FR FC LFE BL BR (SL SR)
                    n if n >= 6 => {
                        let c = s[2] * 0.7071;
                        let mut bl = s[4] * 0.7071;
                        let mut br = s[5] * 0.7071;
                        if n >= 8 {
                            bl += s[6] * 0.7071;
                            br += s[7] * 0.7071;
                        }
                        (s[0] + c + bl, s[1] + c + br)
                    }
                    _ => (s[0], s[1]),
                };
                out.push(l * g);
                out.push(r * g);
            }
            return Ok(Decoded::Frames);
        }
    }

    fn seek(&mut self, secs: f64) -> Result<f64, String> {
        if let SourceDecoder::Retro(retro) = &mut self.decoder { return retro.seek(secs); }
        if let SourceDecoder::OpenMpt(module) = &mut self.decoder {
            return Ok(module.set_position_seconds(secs));
        }
        let SourceDecoder::Symphonia { format, decoder, track_id } = &mut self.decoder else { unreachable!() };
        let time = Time::try_from_secs_f64(secs).unwrap_or(Time::ZERO);
        let seeked = format
            .seek(SeekMode::Accurate, SeekTo::Time { time, track_id: Some(*track_id) })
            .map_err(|e| e.to_string())?;
        decoder.reset();
        self.skip_frames = 0;
        if let Some(tb) = self.time_base {
            let req = tb.calc_time(seeked.required_ts).map(|t| t.as_secs_f64());
            let act = tb.calc_time(seeked.actual_ts).map(|t| t.as_secs_f64());
            if let (Some(req), Some(act)) = (req, act) {
                if req > act {
                    self.skip_frames = ((req - act) * self.rate as f64).round() as u64;
                }
                return Ok(req);
            }
        }
        Ok(secs)
    }
}

/// Simple linear-interpolating stereo resampler used only when the device cannot run
/// at the file's native rate.
struct Resampler {
    step: f64,
    pos: f64,
    prev: [f32; 2],
    buf: Vec<f32>,
}

impl Resampler {
    fn new(src: u32, dst: u32) -> Self {
        Resampler { step: src as f64 / dst as f64, pos: 0.0, prev: [0.0; 2], buf: Vec::new() }
    }
    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if input.is_empty() {
            return;
        }
        self.buf.clear();
        self.buf.extend_from_slice(&self.prev);
        self.buf.extend_from_slice(input);
        let n = self.buf.len() / 2;
        let mut t = self.pos;
        while t < (n - 1) as f64 {
            let i = t as usize;
            let fr = (t - i as f64) as f32;
            for c in 0..2 {
                let a = self.buf[i * 2 + c];
                let b = self.buf[i * 2 + 2 + c];
                out.push(a + (b - a) * fr);
            }
            t += self.step;
        }
        self.pos = t - (n - 1) as f64;
        self.prev = [self.buf[(n - 1) * 2], self.buf[(n - 1) * 2 + 1]];
    }
}

struct Output {
    _stream: cpal::Stream,
    producer: Producer<f32>,
    capacity: usize,
    /// rate of the source material this output was opened for
    src_rate: u32,
    out_rate: u32,
}

struct Engine {
    sh: Arc<Shared>,
    rx: Receiver<Cmd>,
    out: Option<Output>,
    src: Option<Source>,
    next: Option<PlayItem>,
    resampler: Option<Resampler>,
    pending: Vec<f32>,
    pending_pos: usize,
    scratch: Vec<f32>,
    decoded: Vec<f32>,
    written: u64,
    draining: bool,
    /// A track waiting for the current audio to drain before the device is reopened.
    switch_to: Option<Source>,
}

impl Engine {
    fn new(sh: Arc<Shared>, rx: Receiver<Cmd>) -> Self {
        Engine {
            sh,
            rx,
            out: None,
            src: None,
            next: None,
            resampler: None,
            pending: Vec::new(),
            pending_pos: 0,
            scratch: Vec::new(),
            decoded: Vec::new(),
            written: 0,
            draining: false,
            switch_to: None,
        }
    }

    fn report(&self, id: u64, msg: String) {
        eprintln!("audio: {msg}");
        *self.sh.error.lock().unwrap() = Some((id, msg));
    }

    fn run(mut self) {
        loop {
            let busy = self.src.is_some() || self.draining;
            let cmd = if busy {
                match self.rx.try_recv() {
                    Ok(c) => Some(c),
                    Err(crossbeam_channel::TryRecvError::Empty) => None,
                    Err(_) => return,
                }
            } else {
                match self.rx.recv() {
                    Ok(c) => Some(c),
                    Err(_) => return,
                }
            };
            if let Some(cmd) = cmd {
                self.handle(cmd);
                continue;
            }
            if self.draining {
                self.step_drain();
            } else {
                self.step_decode();
            }
        }
    }

    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Play(item) => {
                self.next = None;
                self.flush();
                self.switch_to = None;
                self.draining = false;
                match open_source(&item) {
                    Ok(src) => self.start(src, 0.0),
                    Err(e) => {
                        self.report(item.id, e);
                        self.stop_all();
                    }
                }
            }
            Cmd::SetNext(n) => self.next = n,
            Cmd::Stop => {
                self.flush();
                self.stop_all();
            }
            Cmd::Seek(secs) => {
                if let Some(src) = self.src.as_mut() {
                    let id = src.id;
                    match src.seek(secs) {
                        Ok(at) => {
                            self.flush();
                            self.push_segment(id, at);
                        }
                        Err(e) => self.report(id, format!("seek failed: {e}")),
                    }
                }
            }
        }
    }

    fn stop_all(&mut self) {
        self.src = None;
        self.switch_to = None;
        self.draining = false;
        self.pending.clear();
        self.pending_pos = 0;
        self.sh.stopped.store(true, Ordering::Release);
        self.sh.segments.lock().unwrap().clear();
    }

    /// Throw away everything buffered but not yet heard.
    fn flush(&mut self) {
        self.pending.clear();
        self.pending_pos = 0;
        if self.out.is_some() {
            self.sh.flush.store(true, Ordering::Release);
            let t0 = Instant::now();
            while self.sh.flush.load(Ordering::Acquire) && t0.elapsed() < Duration::from_millis(300) {
                std::thread::sleep(Duration::from_millis(1));
            }
            if self.sh.flush.swap(false, Ordering::AcqRel) {
                // Callback isn't running (device gone?) – drop the output entirely.
                self.out = None;
            }
        }
        self.written = self.sh.played.load(Ordering::Acquire);
    }

    fn push_segment(&mut self, id: u64, offset: f64) {
        let start = self.written;
        if debug() {
            let rate = self.out.as_ref().map(|o| o.out_rate).unwrap_or(0);
            eprintln!(
                "[{:.3}] segment id={id} offset={offset:.2} start={start} played={} out_rate={rate}",
                t0().elapsed().as_secs_f64(),
                self.sh.played.load(Ordering::Relaxed)
            );
        }
        let mut segs = self.sh.segments.lock().unwrap();
        // A segment that starts where this one starts is superseded.
        while segs.back().is_some_and(|s| s.start >= start) {
            segs.pop_back();
        }
        segs.push_back(Segment { start, id, offset });
        drop(segs);
        self.sh.stopped.store(false, Ordering::Release);
    }

    fn start(&mut self, src: Source, offset: f64) {
        if let Err(e) = self.ensure_output(src.rate) {
            self.report(src.id, e);
            self.stop_all();
            return;
        }
        let out = self.out.as_ref().unwrap();
        self.resampler =
            (out.out_rate != src.rate).then(|| Resampler::new(src.rate, out.out_rate));
        let id = src.id;
        self.src = Some(src);
        self.push_segment(id, offset);
    }

    fn ensure_output(&mut self, rate: u32) -> Result<(), String> {
        if let Some(o) = &self.out {
            if o.src_rate == rate {
                return Ok(());
            }
        }
        self.out = None;
        self.sh.segments.lock().unwrap().clear();
        let out = build_output(self.sh.clone(), rate)?;
        self.written = self.sh.played.load(Ordering::Acquire);
        self.out = Some(out);
        Ok(())
    }

    fn step_decode(&mut self) {
        // Feed pending samples first.
        if self.pending_pos < self.pending.len() {
            if !self.feed() {
                std::thread::sleep(Duration::from_millis(4));
            }
            return;
        }
        self.pending.clear();
        self.pending_pos = 0;
        let Some(src) = self.src.as_mut() else { return };
        self.decoded.clear();
        let source_id = src.id;
        match src.decode_into(&mut self.scratch, &mut self.decoded) {
            Ok(Decoded::Frames) => {
                if let Some(rs) = self.resampler.as_mut() {
                    rs.process(&self.decoded, &mut self.pending);
                } else {
                    std::mem::swap(&mut self.pending, &mut self.decoded);
                }
            }
            Ok(Decoded::Eof) => self.on_eof(),
            Err(e) => {
                self.report(source_id, format!("decode error: {e}"));
                self.on_eof();
            }
        }
    }

    fn on_eof(&mut self) {
        if debug() {
            eprintln!("[{:.3}] eof written={}", t0().elapsed().as_secs_f64(), self.written);
        }
        self.src = None;
        let Some(next) = self.next.take() else {
            self.draining = true;
            return;
        };
        match open_source(&next) {
            Ok(src) => {
                let same_rate = self.out.as_ref().is_some_and(|o| o.src_rate == src.rate);
                if same_rate {
                    // Gapless: continue straight into the same stream.
                    let id = src.id;
                    self.src = Some(src);
                    self.push_segment(id, 0.0);
                } else {
                    self.switch_to = Some(src);
                    self.draining = true;
                }
            }
            Err(e) => {
                self.report(next.id, e);
                self.draining = true;
            }
        }
    }

    fn step_drain(&mut self) {
        if self.pending_pos < self.pending.len() {
            if !self.feed() {
                std::thread::sleep(Duration::from_millis(4));
            }
            return;
        }
        let empty = match &self.out {
            Some(o) => o.producer.slots() == o.capacity,
            None => true,
        };
        if !empty && !self.sh.paused.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(5));
            return;
        }
        if !empty {
            std::thread::sleep(Duration::from_millis(10));
            return;
        }
        self.draining = false;
        if let Some(src) = self.switch_to.take() {
            self.start(src, 0.0);
        } else {
            self.stop_all();
        }
    }

    /// Push as much of `pending` as fits. Returns true if anything was written.
    fn feed(&mut self) -> bool {
        let Some(out) = self.out.as_mut() else {
            self.pending_pos = self.pending.len();
            return false;
        };
        let avail = out.producer.slots() & !1;
        let n = avail.min(self.pending.len() - self.pending_pos);
        if n == 0 {
            return false;
        }
        if let Ok(mut chunk) = out.producer.write_chunk_uninit(n) {
            let (a, b) = chunk.as_mut_slices();
            let src = &self.pending[self.pending_pos..self.pending_pos + n];
            for (d, s) in a.iter_mut().chain(b.iter_mut()).zip(src) {
                d.write(*s);
            }
            unsafe { chunk.commit_all() };
        }
        self.pending_pos += n;
        self.written += (n / 2) as u64;
        true
    }
}

fn build_output(sh: Arc<Shared>, rate: u32) -> Result<Output, String> {
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or("no audio output device found")?;
    let mut chosen: Option<cpal::SupportedStreamConfig> = None;
    if let Ok(cfgs) = device.supported_output_configs() {
        let mut cands: Vec<_> = cfgs
            .filter(|c| c.min_sample_rate() <= rate && rate <= c.max_sample_rate())
            .collect();
        // Prefer float, stereo.
        cands.sort_by_key(|c| {
            (
                c.sample_format() != SampleFormat::F32,
                c.channels() != 2,
                c.channels() < 2,
            )
        });
        if let Some(c) = cands.into_iter().next() {
            chosen = c.try_with_sample_rate(rate);
        }
    }
    let cfg = match chosen {
        Some(c) => c,
        None => device.default_output_config().map_err(|e| format!("audio device: {e}"))?,
    };
    let fmt = cfg.sample_format();
    let config: StreamConfig = cfg.into();
    let out_rate = config.sample_rate;
    let capacity = (out_rate as usize / 3).max(4096) * 2; // ~330 ms stereo
    let (producer, consumer) = RingBuffer::<f32>::new(capacity);
    sh.out_rate.store(out_rate, Ordering::Relaxed);
    sh.played.store(0, Ordering::Release);
    let stream = match fmt {
        SampleFormat::F32 => make_stream::<f32>(&device, config, sh, consumer),
        SampleFormat::I16 => make_stream::<i16>(&device, config, sh, consumer),
        SampleFormat::I32 => make_stream::<i32>(&device, config, sh, consumer),
        SampleFormat::U16 => make_stream::<u16>(&device, config, sh, consumer),
        SampleFormat::F64 => make_stream::<f64>(&device, config, sh, consumer),
        other => return Err(format!("unsupported output sample format {other}")),
    }?;
    stream.play().map_err(|e| format!("audio device: {e}"))?;
    Ok(Output { _stream: stream, producer, capacity, src_rate: rate, out_rate })
}

fn make_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    sh: Arc<Shared>,
    mut cons: Consumer<f32>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let out_ch = config.channels as usize;
    let mut vis_tmp: Vec<f32> = Vec::with_capacity(32768);
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _| {
                if sh.flush.load(Ordering::Acquire) {
                    let n = cons.slots();
                    if let Ok(c) = cons.read_chunk(n) {
                        c.commit_all();
                    }
                    sh.flush.store(false, Ordering::Release);
                }
                let paused = sh.paused.load(Ordering::Relaxed);
                let vol = f32::from_bits(sh.volume.load(Ordering::Relaxed));
                let mut frames = 0u64;
                vis_tmp.clear();
                for frame in data.chunks_mut(out_ch) {
                    if paused || cons.slots() < 2 {
                        for s in frame.iter_mut() {
                            *s = T::from_sample(0.0f32);
                        }
                        continue;
                    }
                    let l = cons.pop().unwrap_or(0.0);
                    let r = cons.pop().unwrap_or(0.0);
                    frames += 1;
                    vis_tmp.push(l);
                    vis_tmp.push(r);
                    let (l, r) = ((l * vol).clamp(-1.0, 1.0), (r * vol).clamp(-1.0, 1.0));
                    match out_ch {
                        1 => frame[0] = T::from_sample((l + r) * 0.5),
                        _ => {
                            frame[0] = T::from_sample(l);
                            frame[1] = T::from_sample(r);
                            for s in frame[2..].iter_mut() {
                                *s = T::from_sample(0.0f32);
                            }
                        }
                    }
                }
                if frames > 0 {
                    if let Ok(mut capture) = sh.capture.try_lock() {
                        if let Some(samples) = capture.as_mut() {
                            let remaining = samples.capacity().saturating_sub(samples.len());
                            samples.extend(vis_tmp.chunks_exact(2).take(remaining).map(|p| (p[0] + p[1]) * 0.5));
                        }
                    }
                    sh.played.fetch_add(frames, Ordering::AcqRel);
                    if let Ok(mut v) = sh.vis.try_lock() {
                        let n = vis_tmp.len() / 2;
                        let skip = n.saturating_sub(VIS_LEN);
                        for f in vis_tmp[skip * 2..].chunks_exact(2) {
                            let p = v.pos;
                            v.l[p] = f[0];
                            v.r[p] = f[1];
                            v.pos = (p + 1) % VIS_LEN;
                        }
                    }
                }
            },
            |e| eprintln!("audio stream error: {e}"),
            None,
        )
        .map_err(|e| format!("could not open audio device: {e}"))
}

#[cfg(test)]
mod radio_tests {
    use super::*;
    #[test]
    #[ignore = "requires HTTP audio fixture at FOOBAR_RADIO_TEST_URL"]
    fn decode_http_audio() {
        let url=std::env::var("FOOBAR_RADIO_TEST_URL").unwrap();
        let connection=crate::radio::Connection::start(&url).unwrap();
        let item=PlayItem { radio:Some(connection.clone()),member:None,id:1,path:PathBuf::from(if url.ends_with(".aac"){"radio.aac"}else{"radio.mp3"}),gain:1.0 };
        let mut source=open_source(&item).unwrap();
        let(mut scratch,mut pcm)=(vec![],vec![]);
        for _ in 0..50 { if matches!(source.decode_into(&mut scratch,&mut pcm).unwrap(),Decoded::Eof){break;} }
        connection.cancel();
        assert!(pcm.iter().any(|v|v.abs()>0.001));
    }
}

#[cfg(test)]
mod module_tests {
    use super::*;

    #[test]
    fn render_module_fixture() {
        let Some(path) = std::env::var_os("FOOBAR2001_TEST_MODULE") else {
            return;
        };
        let item = PlayItem {
            id: 1,
            path: PathBuf::from(path),
            radio: None,
            member: None,
            gain: 1.0,
        };
        let mut source = open_module_source(&item).unwrap();
        let (mut scratch, mut pcm) = (Vec::new(), Vec::new());
        for _ in 0..20 {
            if matches!(source.decode_into(&mut scratch, &mut pcm).unwrap(), Decoded::Eof) {
                break;
            }
        }
        assert!(pcm.len() >= 2048);
        assert!(pcm.iter().all(|sample| sample.is_finite()));
        assert!(pcm.iter().any(|sample| sample.abs() > 0.001));
        assert!(source.seek(0.1).unwrap() >= 0.0);
    }
}
