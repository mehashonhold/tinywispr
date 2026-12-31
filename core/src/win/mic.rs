//! Microphone capture via WinMM `waveIn` (16 kHz mono 16-bit PCM, `CALLBACK_EVENT`) and
//! `TINYWISPR_MIC_FILE` real-time playback for tests/demos (section 7).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::ptr::null;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, FALSE, HANDLE, TRUE};
use windows_sys::Win32::Media::Audio::{
    CALLBACK_EVENT, HWAVEIN, WAVE_FORMAT_PCM, WAVE_MAPPER, WAVEFORMATEX, WAVEHDR, WAVEINCAPSW,
    WHDR_DONE, WHDR_PREPARED, waveInAddBuffer, waveInClose, waveInGetDevCapsW, waveInGetNumDevs,
    waveInOpen, waveInPrepareHeader, waveInReset, waveInStart, waveInUnprepareHeader,
};
use windows_sys::Win32::Media::{
    MMSYSERR_ALLOCATED, MMSYSERR_BADDEVICEID, MMSYSERR_ERROR, MMSYSERR_NODRIVER, MMSYSERR_NOERROR,
    MMSYSERR_NOTENABLED,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};

use crate::flow::Id;
use crate::recognizer::Cmd;
use crate::wav::{self, SAMPLE_RATE};

/// 16 buffers of 50 ms each (800 samples = 1600 bytes at 16 kHz mono 16-bit).
const NUM_BUFFERS: usize = 16;
const BUFFER_MS: usize = 50;
const BUFFER_SAMPLES: usize = (SAMPLE_RATE as usize * BUFFER_MS) / 1000;

/// Tail captured after `Recording::end()` so the last syllable is not clipped.
const END_TAIL: Duration = Duration::from_millis(250);
/// Emit `MicEvent::Level` roughly 30 times per second.
const LEVEL_INTERVAL: Duration = Duration::from_millis(33);
/// Pure-zero duration before emitting `MicSilent`.
const SILENT_ZERO_SAMPLES: usize = (SAMPLE_RATE as usize * 5) / 2; // 2.5 s
/// Rate limit for `MicSound` (at most 2 per second).
const SOUND_MIN_GAP_SAMPLES: usize = SAMPLE_RATE as usize / 2; // 0.5 s
/// Stall timeout when no buffer arrives from the driver.
const STALL_TIMEOUT: Duration = Duration::from_secs(2);
/// Open and close driver hang limits; hung drivers are abandoned on their helper thread.
const OPEN_TIMEOUT: Duration = Duration::from_secs(4);
const CLOSE_TIMEOUT: Duration = Duration::from_millis(1500);

const STATE_RUNNING: u8 = 0;
const STATE_ENDING: u8 = 1;
const STATE_ABORTED: u8 = 2;

/// Events emitted by an active [`Recording`].
#[derive(Clone, Debug, PartialEq)]
pub enum MicEvent {
    /// Current RMS microphone level in `0.0..=1.0`, emitted about 30 times per second.
    Level(f32),
    /// 2.5 s of pure zero samples received from the microphone.
    MicSilent { id: Id },
    /// Sound above the adaptive noise floor detected (rate-limited to <= 2/s).
    MicSound { id: Id },
    /// Driver failed to open, stalled for 2 s, or disconnected.
    MicFailed { id: Id, message: String },
}

/// Output of feeding one PCM chunk into [`AudioAnalyzer`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ChunkAnalysis {
    pub rms: f32,
    pub emit_silent: bool,
    pub emit_sound: bool,
}

/// Pure buffer analyzer: RMS level, 2.5 s pure-zero `MicSilent`, and adaptive-noise-floor
/// `MicSound` (rate-limited to <= 2/s). Factored out so it can be unit-tested without opening
/// any real microphone.
pub struct AudioAnalyzer {
    consecutive_zero_samples: usize,
    silent_reported: bool,
    /// Recent frame RMS history (~2.5 s at 50 ms frames) for minimum-statistics noise floor.
    rms_window: VecDeque<f32>,
    noise_floor: f32,
    samples_since_sound: usize,
}

const NOISE_WINDOW_FRAMES: usize = 50; // ~2.5 s at 50 ms per frame
const MIN_SPEECH_RMS: f32 = 0.008;
const MAX_NOISE_FLOOR: f32 = 0.08;
const SPEECH_OVER_FLOOR_RATIO: f32 = 2.0;

impl Default for AudioAnalyzer {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioAnalyzer {
    pub fn new() -> Self {
        Self {
            consecutive_zero_samples: 0,
            silent_reported: false,
            rms_window: VecDeque::with_capacity(NOISE_WINDOW_FRAMES),
            noise_floor: 0.004,
            // Start ready to emit MicSound immediately on the first audible frame.
            samples_since_sound: SOUND_MIN_GAP_SAMPLES,
        }
    }

    pub fn noise_floor(&self) -> f32 {
        self.noise_floor
    }

    /// Analyze one chunk of 16 kHz mono f32 samples in `[-1.0, 1.0]`.
    pub fn push(&mut self, samples: &[f32]) -> ChunkAnalysis {
        if samples.is_empty() {
            return ChunkAnalysis::default();
        }

        let mut sum_sq = 0.0f64;
        let mut all_zero = true;
        for &s in samples {
            if s != 0.0 {
                all_zero = false;
                let v = s as f64;
                sum_sq += v * v;
            }
        }
        let rms = ((sum_sq / samples.len() as f64).sqrt() as f32).clamp(0.0, 1.0);

        let mut emit_silent = false;
        if all_zero {
            self.consecutive_zero_samples =
                self.consecutive_zero_samples.saturating_add(samples.len());
            if !self.silent_reported && self.consecutive_zero_samples >= SILENT_ZERO_SAMPLES {
                self.silent_reported = true;
                emit_silent = true;
            }
        } else {
            self.consecutive_zero_samples = 0;
            self.silent_reported = false;
        }

        // Update minimum-statistics noise floor from non-zero frames so steady room noise
        // (fan, AC) is absorbed while speech bursts stay above the floor.
        if !all_zero {
            if self.rms_window.len() >= NOISE_WINDOW_FRAMES {
                self.rms_window.pop_front();
            }
            self.rms_window.push_back(rms);

            // Once we have ~0.5 s (10 frames) of audio, take a low percentile (~8th) of recent
            // frame RMS as the ambient noise floor so steady room noise (fan/AC) is absorbed while
            // continuous speech with brief inter-word dips never raises the floor onto speech.
            if self.rms_window.len() >= 10 {
                let mut sorted: Vec<f32> = self.rms_window.iter().copied().collect();
                sorted.sort_by(f32::total_cmp);
                let low = sorted[sorted.len() / 12].clamp(0.001, MAX_NOISE_FLOOR);
                let alpha = if low < self.noise_floor { 0.30 } else { 0.15 };
                self.noise_floor = (self.noise_floor + alpha * (low - self.noise_floor))
                    .clamp(0.001, MAX_NOISE_FLOOR);
            } else if rms < self.noise_floor {
                self.noise_floor = rms.max(0.001);
            }
        }

        self.samples_since_sound = self.samples_since_sound.saturating_add(samples.len());
        let threshold = (self.noise_floor * SPEECH_OVER_FLOOR_RATIO).max(MIN_SPEECH_RMS);
        let mut emit_sound = false;
        if !all_zero && rms >= threshold && self.samples_since_sound >= SOUND_MIN_GAP_SAMPLES {
            self.samples_since_sound = 0;
            emit_sound = true;
        }

        ChunkAnalysis {
            rms,
            emit_silent,
            emit_sound,
        }
    }
}

/// Convert 16-bit signed PCM samples to `[-1.0, 1.0]` f32 samples.
pub fn i16_to_f32(pcm: &[i16]) -> Vec<f32> {
    pcm.iter().map(|&s| s as f32 / 32768.0).collect()
}

fn caps_name(caps: &WAVEINCAPSW) -> String {
    // WAVEINCAPSW is packed(1), so copy szPname by value before taking a slice.
    let raw = caps.szPname;
    let len = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
    String::from_utf16_lossy(&raw[..len]).trim().to_string()
}

/// List available Windows waveIn recording device names (never opens any microphone).
pub fn devices() -> Vec<String> {
    let count = unsafe { waveInGetNumDevs() };
    let mut out = Vec::with_capacity(count as usize);
    for idx in 0..count {
        let mut caps: WAVEINCAPSW = unsafe { std::mem::zeroed() };
        let res = unsafe {
            waveInGetDevCapsW(
                idx as usize,
                &mut caps,
                std::mem::size_of::<WAVEINCAPSW>() as u32,
            )
        };
        if res == MMSYSERR_NOERROR {
            let name = caps_name(&caps);
            if !name.is_empty() {
                out.push(name);
            }
        }
    }
    out
}

fn resolve_device_id(device_name: Option<&str>) -> u32 {
    let Some(wanted) = device_name.map(str::trim).filter(|s| !s.is_empty()) else {
        return WAVE_MAPPER;
    };
    let count = unsafe { waveInGetNumDevs() };
    for idx in 0..count {
        let mut caps: WAVEINCAPSW = unsafe { std::mem::zeroed() };
        let res = unsafe {
            waveInGetDevCapsW(
                idx as usize,
                &mut caps,
                std::mem::size_of::<WAVEINCAPSW>() as u32,
            )
        };
        if res == MMSYSERR_NOERROR && caps_name(&caps) == wanted {
            return idx;
        }
    }
    // Chosen device is gone: fall back to the default device.
    WAVE_MAPPER
}

fn map_open_error(code: u32, num_devs: u32) -> String {
    if num_devs == 0 || code == MMSYSERR_NODRIVER {
        return "No microphone found.".to_string();
    }
    match code {
        MMSYSERR_ALLOCATED => "Another app is using the microphone.".to_string(),
        MMSYSERR_NOTENABLED | MMSYSERR_ERROR | MMSYSERR_BADDEVICEID | 5 => {
            "Windows is blocking the microphone. Allow it under Settings, Privacy, Microphone."
                .to_string()
        }
        _ => "No microphone found.".to_string(),
    }
}

struct SignalEvent(HANDLE);
unsafe impl Send for SignalEvent {}
unsafe impl Sync for SignalEvent {}

impl SignalEvent {
    fn new_manual() -> Option<Self> {
        let h = unsafe { CreateEventW(null(), TRUE, FALSE, null()) };
        if h.is_null() { None } else { Some(Self(h)) }
    }

    fn new_auto() -> Option<Self> {
        let h = unsafe { CreateEventW(null(), FALSE, FALSE, null()) };
        if h.is_null() { None } else { Some(Self(h)) }
    }

    fn signal(&self) {
        unsafe {
            SetEvent(self.0);
        }
    }

    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for SignalEvent {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

struct SharedRec {
    state: AtomicU8,
    level_bits: AtomicU32,
    stop_event: Option<SignalEvent>,
}

impl SharedRec {
    fn state(&self) -> u8 {
        self.state.load(Ordering::Acquire)
    }

    fn set_level(&self, rms: f32) {
        self.level_bits.store(rms.to_bits(), Ordering::Relaxed);
    }

    fn level(&self) -> f32 {
        f32::from_bits(self.level_bits.load(Ordering::Relaxed))
    }

    fn request_end(&self) {
        if self
            .state
            .compare_exchange(
                STATE_RUNNING,
                STATE_ENDING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
            && let Some(ref ev) = self.stop_event
        {
            ev.signal();
        }
    }

    fn request_abort(&self) {
        self.state.store(STATE_ABORTED, Ordering::Release);
        if let Some(ref ev) = self.stop_event {
            ev.signal();
        }
    }

    /// Wait until `end()` or `abort()` is called (used after a failure so `end()` still emits
    /// `Cmd::End` and `abort()` emits nothing).
    fn wait_for_stop(&self) -> u8 {
        loop {
            let st = self.state();
            if st != STATE_RUNNING {
                return st;
            }
            if let Some(ref ev) = self.stop_event {
                unsafe {
                    WaitForSingleObject(ev.raw(), INFINITE);
                }
            } else {
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

/// Handle to one in-progress microphone recording.
pub struct Recording {
    shared: Arc<SharedRec>,
}

impl Recording {
    /// Current RMS level in `0.0..=1.0` from the atomic meter.
    pub fn level(&self) -> f32 {
        self.shared.level()
    }

    /// Keep recording the 250 ms tail, then flush remaining audio and send `Cmd::End`.
    /// Never blocks the caller. Always produces `Cmd::End` on every path including failed open.
    pub fn end(&self) {
        self.shared.request_end();
    }

    /// Stop immediately without sending `Cmd::End`. Never blocks the caller.
    pub fn abort(&self) {
        self.shared.request_abort();
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        // If neither end() nor abort() was called, abort so the worker thread cannot leak.
        if self.shared.state() == STATE_RUNNING {
            self.shared.request_abort();
        }
    }
}

/// Start a recording immediately on its own background thread without blocking the caller.
///
/// If `TINYWISPR_MIC_FILE` is set to a non-empty WAV path, audio is streamed from that file
/// at real-time speed followed by silence instead of opening a real microphone.
pub fn start(
    id: Id,
    device_name: Option<String>,
    send_cmd: impl Fn(Cmd) + Send + 'static,
    on_event: impl Fn(MicEvent) + Send + 'static,
) -> Recording {
    let shared = Arc::new(SharedRec {
        state: AtomicU8::new(STATE_RUNNING),
        level_bits: AtomicU32::new(0.0f32.to_bits()),
        stop_event: SignalEvent::new_manual(),
    });
    let shared_w = shared.clone();

    let mic_file = std::env::var("TINYWISPR_MIC_FILE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let spawn_res = thread::Builder::new()
        .name(format!("tinywispr-mic-{id}"))
        .spawn(move || {
            if let Some(path) = mic_file {
                run_file_recording(id, path, shared_w, send_cmd, on_event);
            } else {
                run_wavein_recording(id, device_name, shared_w, send_cmd, on_event);
            }
        });

    if let Err(e) = spawn_res {
        crate::log_error(&format!("mic {id}: failed to spawn thread: {e}"));
    }

    Recording { shared }
}

fn finish_after_failure(
    id: Id,
    message: String,
    shared: &SharedRec,
    send_cmd: &impl Fn(Cmd),
    on_event: &impl Fn(MicEvent),
) {
    if shared.state() == STATE_ABORTED {
        return;
    }
    on_event(MicEvent::MicFailed { id, message });
    if shared.wait_for_stop() == STATE_ENDING {
        send_cmd(Cmd::End { id });
    }
}

fn run_file_recording(
    id: Id,
    path: PathBuf,
    shared: Arc<SharedRec>,
    send_cmd: impl Fn(Cmd),
    on_event: impl Fn(MicEvent),
) {
    let samples = match wav::read_wav(&path) {
        Ok(s) => s,
        Err(e) => {
            crate::log_error(&format!("mic file {}: {e}", path.display()));
            finish_after_failure(
                id,
                format!("Could not read test audio file: {e}"),
                &shared,
                &send_cmd,
                &on_event,
            );
            return;
        }
    };

    let mut analyzer = AudioAnalyzer::new();
    let start_at = Instant::now();
    let mut next_chunk_idx: u64 = 0;
    let mut cursor: usize = 0;
    let mut tail_deadline: Option<Instant> = None;
    let mut last_level_at = Instant::now()
        .checked_sub(LEVEL_INTERVAL)
        .unwrap_or_else(Instant::now);

    loop {
        let st = shared.state();
        if st == STATE_ABORTED {
            return;
        }
        if st == STATE_ENDING && tail_deadline.is_none() {
            tail_deadline = Some(Instant::now() + END_TAIL);
        }
        if let Some(dl) = tail_deadline
            && Instant::now() >= dl
        {
            break;
        }

        // Wait until next 50 ms chunk boundary, waking every ~33 ms to emit smooth Level updates.
        let chunk_due = start_at + Duration::from_millis(next_chunk_idx * BUFFER_MS as u64);
        let now = Instant::now();
        if now < chunk_due {
            let mut wait_until = chunk_due;
            if let Some(dl) = tail_deadline
                && dl < wait_until
            {
                wait_until = dl;
            }
            let level_due = last_level_at + LEVEL_INTERVAL;
            if level_due < wait_until {
                wait_until = level_due;
            }
            let wait_ms = wait_until
                .saturating_duration_since(now)
                .as_millis()
                .clamp(1, 50) as u32;
            if let Some(ref ev) = shared.stop_event {
                if shared.state() == STATE_RUNNING {
                    unsafe {
                        WaitForSingleObject(ev.raw(), wait_ms);
                    }
                } else {
                    thread::sleep(Duration::from_millis(wait_ms as u64));
                }
            } else {
                thread::sleep(Duration::from_millis(wait_ms as u64));
            }
            if Instant::now().duration_since(last_level_at) >= LEVEL_INTERVAL
                && shared.state() != STATE_ABORTED
            {
                last_level_at = Instant::now();
                on_event(MicEvent::Level(shared.level()));
            }
            continue;
        }

        // Build the next 50 ms chunk (file audio, then silence after EOF).
        let mut chunk = vec![0.0f32; BUFFER_SAMPLES];
        if cursor < samples.len() {
            let avail = (samples.len() - cursor).min(BUFFER_SAMPLES);
            chunk[..avail].copy_from_slice(&samples[cursor..cursor + avail]);
            cursor += avail;
        }
        next_chunk_idx += 1;

        let analysis = analyzer.push(&chunk);
        shared.set_level(analysis.rms);
        if shared.state() == STATE_ABORTED {
            return;
        }

        send_cmd(Cmd::Audio { id, pcm: chunk });

        if Instant::now().duration_since(last_level_at) >= LEVEL_INTERVAL {
            last_level_at = Instant::now();
            on_event(MicEvent::Level(analysis.rms));
        }
        if analysis.emit_silent {
            on_event(MicEvent::MicSilent { id });
        }
        if analysis.emit_sound {
            on_event(MicEvent::MicSound { id });
        }
    }

    if shared.state() == STATE_ENDING {
        send_cmd(Cmd::End { id });
    }
}

struct WaveInOpenResult {
    mmresult: u32,
    handle: usize,
}

fn open_wavein_with_timeout(device_id: u32, cb_event: HANDLE) -> Result<HWAVEIN, (u32, String)> {
    let num_devs = unsafe { waveInGetNumDevs() };
    if num_devs == 0 {
        return Err((MMSYSERR_NODRIVER, "No microphone found.".to_string()));
    }

    let cb_raw = cb_event as usize;
    let (tx, rx) = mpsc::channel::<WaveInOpenResult>();
    let _ = thread::Builder::new()
        .name("tinywispr-wavein-open".into())
        .spawn(move || {
            let fmt = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: 1,
                nSamplesPerSec: SAMPLE_RATE,
                nAvgBytesPerSec: SAMPLE_RATE * 2,
                nBlockAlign: 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            let mut hwi: HWAVEIN = std::ptr::null_mut();
            let mmresult =
                unsafe { waveInOpen(&mut hwi, device_id, &fmt, cb_raw, 0, CALLBACK_EVENT) };
            if tx
                .send(WaveInOpenResult {
                    mmresult,
                    handle: hwi as usize,
                })
                .is_err()
                && mmresult == MMSYSERR_NOERROR
                && !hwi.is_null()
            {
                // Caller timed out and abandoned us: close the handle immediately.
                unsafe {
                    waveInClose(hwi);
                }
            }
        });

    match rx.recv_timeout(OPEN_TIMEOUT) {
        Ok(res) if res.mmresult == MMSYSERR_NOERROR && res.handle != 0 => Ok(res.handle as HWAVEIN),
        Ok(res) => Err((res.mmresult, map_open_error(res.mmresult, num_devs))),
        Err(_) => Err((MMSYSERR_ERROR, "No microphone found.".to_string())),
    }
}

struct WaveBuffers {
    headers: Box<[WAVEHDR]>,
    _data: Vec<Box<[i16]>>,
    /// The buffer the driver fills next. Buffers come back in the order they were queued, so reading from here
    /// keeps the sound in order when several are done at once.
    next: usize,
}

impl WaveBuffers {
    /// The recorded samples of the next buffer, or `None` if the driver still has it.
    fn take_next(&mut self) -> Option<Vec<f32>> {
        let count = self.headers.len();
        let hdr = &mut self.headers[self.next];
        if hdr.dwFlags & WHDR_DONE == 0 {
            return None;
        }
        hdr.dwFlags &= !WHDR_DONE;
        let samples = hdr.dwBytesRecorded.min(hdr.dwBufferLength) as usize / 2;
        hdr.dwBytesRecorded = 0;
        self.next = (self.next + 1) % count;
        if samples == 0 {
            return Some(Vec::new());
        }
        Some(i16_to_f32(unsafe {
            std::slice::from_raw_parts(hdr.lpData as *const i16, samples)
        }))
    }
}

unsafe impl Send for WaveBuffers {}

fn close_wavein_with_timeout(hwi: HWAVEIN, buffers: WaveBuffers, collect_tail: bool) -> Vec<f32> {
    let hwi_raw = hwi as usize;
    let (tx, rx) = mpsc::channel::<Vec<f32>>();
    let _ = thread::Builder::new()
        .name("tinywispr-wavein-close".into())
        .spawn(move || {
            let mut buffers = buffers;
            let h = hwi_raw as HWAVEIN;
            let mut tail = Vec::new();
            unsafe {
                waveInReset(h);
                if collect_tail {
                    // At most one round: a reset returns every buffer, the unused ones empty.
                    for _ in 0..NUM_BUFFERS {
                        let Some(pcm) = buffers.take_next() else {
                            break;
                        };
                        tail.extend(pcm);
                    }
                }
                for hdr in buffers.headers.iter_mut() {
                    if (hdr.dwFlags & WHDR_PREPARED) != 0 {
                        waveInUnprepareHeader(
                            h,
                            hdr as *mut WAVEHDR,
                            std::mem::size_of::<WAVEHDR>() as u32,
                        );
                    }
                }
                waveInClose(h);
            }
            let _ = tx.send(tail);
        });
    // Wait up to 1.5 s; if a buggy driver hangs in waveInReset/waveInClose, abandon the closer
    // thread (which still owns `buffers` so no use-after-free can occur).
    rx.recv_timeout(CLOSE_TIMEOUT).unwrap_or_default()
}

struct StreamSink<'a, F, E> {
    id: Id,
    analyzer: AudioAnalyzer,
    shared: &'a SharedRec,
    send_cmd: &'a F,
    on_event: &'a E,
    last_level_at: Instant,
}

impl<F: Fn(Cmd), E: Fn(MicEvent)> StreamSink<'_, F, E> {
    fn feed(&mut self, pcm: Vec<f32>) {
        let analysis = self.analyzer.push(&pcm);
        self.shared.set_level(analysis.rms);
        if self.shared.state() == STATE_ABORTED {
            return;
        }
        (self.send_cmd)(Cmd::Audio { id: self.id, pcm });
        if Instant::now().duration_since(self.last_level_at) >= LEVEL_INTERVAL {
            self.last_level_at = Instant::now();
            (self.on_event)(MicEvent::Level(analysis.rms));
        }
        if analysis.emit_silent {
            (self.on_event)(MicEvent::MicSilent { id: self.id });
        }
        if analysis.emit_sound {
            (self.on_event)(MicEvent::MicSound { id: self.id });
        }
    }

    fn maybe_emit_level(&mut self) {
        if Instant::now().duration_since(self.last_level_at) >= LEVEL_INTERVAL
            && self.shared.state() != STATE_ABORTED
        {
            self.last_level_at = Instant::now();
            (self.on_event)(MicEvent::Level(self.shared.level()));
        }
    }
}

fn drain_done_buffers<F: Fn(Cmd), E: Fn(MicEvent)>(
    hwi: HWAVEIN,
    buffers: &mut WaveBuffers,
    sink: &mut StreamSink<'_, F, E>,
) -> Result<usize, u32> {
    let mut got = 0usize;
    loop {
        let index = buffers.next;
        let Some(pcm) = buffers.take_next() else {
            break;
        };
        if !pcm.is_empty() {
            sink.feed(pcm);
            got += 1;
        }
        let res = unsafe {
            waveInAddBuffer(
                hwi,
                &mut buffers.headers[index],
                std::mem::size_of::<WAVEHDR>() as u32,
            )
        };
        if res != MMSYSERR_NOERROR {
            return Err(res);
        }
    }
    Ok(got)
}

fn run_wavein_recording(
    id: Id,
    device_name: Option<String>,
    shared: Arc<SharedRec>,
    send_cmd: impl Fn(Cmd),
    on_event: impl Fn(MicEvent),
) {
    let Some(cb_event) = SignalEvent::new_auto() else {
        finish_after_failure(
            id,
            "Could not initialize microphone event.".to_string(),
            &shared,
            &send_cmd,
            &on_event,
        );
        return;
    };

    let dev_id = resolve_device_id(device_name.as_deref());
    let hwi = match open_wavein_with_timeout(dev_id, cb_event.raw()) {
        Ok(h) => h,
        Err((code, msg)) => {
            crate::log_error(&format!("mic {id}: waveInOpen failed (code={code})"));
            finish_after_failure(id, msg, &shared, &send_cmd, &on_event);
            return;
        }
    };

    // Allocate 16 pinned 50 ms buffers and queue them all before starting capture.
    let mut data: Vec<Box<[i16]>> = (0..NUM_BUFFERS)
        .map(|_| vec![0i16; BUFFER_SAMPLES].into_boxed_slice())
        .collect();
    let mut headers: Box<[WAVEHDR]> = (0..NUM_BUFFERS)
        .map(|i| {
            let mut h: WAVEHDR = unsafe { std::mem::zeroed() };
            h.lpData = data[i].as_mut_ptr() as *mut u8;
            h.dwBufferLength = (BUFFER_SAMPLES * 2) as u32;
            h
        })
        .collect::<Vec<_>>()
        .into_boxed_slice();

    for hdr in headers.iter_mut() {
        let prep = unsafe {
            waveInPrepareHeader(
                hwi,
                hdr as *mut WAVEHDR,
                std::mem::size_of::<WAVEHDR>() as u32,
            )
        };
        if prep != MMSYSERR_NOERROR {
            let bufs = WaveBuffers {
                headers,
                _data: data,
                next: 0,
            };
            close_wavein_with_timeout(hwi, bufs, false);
            crate::log_error(&format!("mic {id}: waveInPrepareHeader failed ({prep})"));
            finish_after_failure(
                id,
                "Could not prepare microphone buffers.".to_string(),
                &shared,
                &send_cmd,
                &on_event,
            );
            return;
        }
        let add = unsafe {
            waveInAddBuffer(
                hwi,
                hdr as *mut WAVEHDR,
                std::mem::size_of::<WAVEHDR>() as u32,
            )
        };
        if add != MMSYSERR_NOERROR {
            let bufs = WaveBuffers {
                headers,
                _data: data,
                next: 0,
            };
            close_wavein_with_timeout(hwi, bufs, false);
            crate::log_error(&format!("mic {id}: waveInAddBuffer failed ({add})"));
            finish_after_failure(
                id,
                "No microphone found.".to_string(),
                &shared,
                &send_cmd,
                &on_event,
            );
            return;
        }
    }

    let mut buffers = WaveBuffers {
        headers,
        _data: data,
        next: 0,
    };

    let start_res = unsafe { waveInStart(hwi) };
    if start_res != MMSYSERR_NOERROR {
        close_wavein_with_timeout(hwi, buffers, false);
        crate::log_error(&format!("mic {id}: waveInStart failed ({start_res})"));
        finish_after_failure(
            id,
            "No microphone found.".to_string(),
            &shared,
            &send_cmd,
            &on_event,
        );
        return;
    }

    let mut sink = StreamSink {
        id,
        analyzer: AudioAnalyzer::new(),
        shared: &shared,
        send_cmd: &send_cmd,
        on_event: &on_event,
        last_level_at: Instant::now()
            .checked_sub(LEVEL_INTERVAL)
            .unwrap_or_else(Instant::now),
    };
    let mut last_buffer_at = Instant::now();
    let mut tail_deadline: Option<Instant> = None;
    let mut failed_msg: Option<String> = None;

    loop {
        let st = shared.state();
        if st == STATE_ABORTED {
            close_wavein_with_timeout(hwi, buffers, false);
            return;
        }
        if st == STATE_ENDING && tail_deadline.is_none() {
            tail_deadline = Some(Instant::now() + END_TAIL);
        }
        if let Some(dl) = tail_deadline
            && Instant::now() >= dl
        {
            break;
        }

        let wait_ms = if let Some(dl) = tail_deadline {
            dl.saturating_duration_since(Instant::now())
                .as_millis()
                .clamp(1, LEVEL_INTERVAL.as_millis()) as u32
        } else {
            LEVEL_INTERVAL.as_millis() as u32
        };

        if let Some(ref stop_ev) = shared.stop_event
            && shared.state() == STATE_RUNNING
        {
            let handles = [cb_event.raw(), stop_ev.raw()];
            let _ = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), FALSE, wait_ms) };
        } else {
            let _ = unsafe { WaitForSingleObject(cb_event.raw(), wait_ms) };
        }

        if shared.state() == STATE_ABORTED {
            close_wavein_with_timeout(hwi, buffers, false);
            return;
        }

        match drain_done_buffers(hwi, &mut buffers, &mut sink) {
            Ok(count) if count > 0 => {
                last_buffer_at = Instant::now();
            }
            Ok(_) => {
                sink.maybe_emit_level();
                if last_buffer_at.elapsed() >= STALL_TIMEOUT {
                    crate::log_error(&format!("mic {id}: no buffer arrived for 2 s"));
                    failed_msg = Some("No microphone found.".to_string());
                    break;
                }
            }
            Err(code) => {
                crate::log_error(&format!(
                    "mic {id}: waveInAddBuffer failed mid-stream ({code})"
                ));
                failed_msg = Some("No microphone found.".to_string());
                break;
            }
        }
    }

    // Stop recording, collect any final partial buffer left in the driver, and close with 1.5 s cap.
    let collect_tail = failed_msg.is_none() && shared.state() == STATE_ENDING;
    let tail_pcm = close_wavein_with_timeout(hwi, buffers, collect_tail);
    if !tail_pcm.is_empty() && shared.state() == STATE_ENDING {
        send_cmd(Cmd::Audio { id, pcm: tail_pcm });
    }

    if let Some(msg) = failed_msg {
        finish_after_failure(id, msg, &shared, &send_cmd, &on_event);
        return;
    }

    if shared.state() == STATE_ENDING {
        send_cmd(Cmd::End { id });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_frame(amp: f32, freq_hz: f32, frame_idx: usize) -> Vec<f32> {
        let start = frame_idx * BUFFER_SAMPLES;
        (0..BUFFER_SAMPLES)
            .map(|i| {
                let t = (start + i) as f32 / SAMPLE_RATE as f32;
                (2.0 * std::f32::consts::PI * freq_hz * t).sin() * amp
            })
            .collect()
    }

    #[test]
    fn buffers_that_are_done_together_stay_in_order() {
        let mut data: Vec<Box<[i16]>> = (0..4)
            .map(|i| vec![(i + 1) * 1000; 2].into_boxed_slice())
            .collect();
        let headers = data
            .iter_mut()
            .map(|d| WAVEHDR {
                lpData: d.as_mut_ptr() as *mut u8,
                dwBufferLength: 4,
                ..unsafe { std::mem::zeroed() }
            })
            .collect();
        let mut b = WaveBuffers {
            headers,
            _data: data,
            next: 3,
        };
        // The driver wrapped around: the last buffer is older than the first two.
        for i in [0, 1, 3] {
            b.headers[i].dwFlags = WHDR_DONE;
            b.headers[i].dwBytesRecorded = 4;
        }
        let order: Vec<f32> = std::iter::from_fn(|| b.take_next())
            .map(|pcm| pcm[0] * 32.768)
            .collect();
        assert_eq!(order, [4.0, 1.0, 2.0]);
    }

    #[test]
    fn pure_zeros_emit_mic_silent_at_2_5_seconds_and_reset_on_sound() {
        let mut a = AudioAnalyzer::new();
        let zeros = vec![0.0f32; BUFFER_SAMPLES]; // 50 ms each -> 50 frames = 2.5 s
        let mut silent_at = None;
        for i in 0..60 {
            let r = a.push(&zeros);
            assert_eq!(r.rms, 0.0);
            assert!(!r.emit_sound);
            if r.emit_silent {
                assert!(
                    silent_at.is_none(),
                    "MicSilent should only fire once per silent run"
                );
                silent_at = Some(i + 1);
            }
        }
        assert_eq!(silent_at, Some(50));

        // Real audio clears silent state and emits MicSound.
        let r = a.push(&sine_frame(0.15, 440.0, 0));
        assert!(!r.emit_silent);
        assert!(r.emit_sound);
        assert!(r.rms > 0.09);
    }

    #[test]
    fn mic_sound_keeps_coming_at_most_twice_per_second_during_speech() {
        let mut a = AudioAnalyzer::new();
        let mut sound_events = 0usize;
        // 5 seconds (100 x 50 ms frames) of speech bursts with brief pauses.
        for i in 0..100 {
            let frame = if i % 6 == 5 {
                sine_frame(0.002, 200.0, i)
            } else {
                sine_frame(0.15, 300.0, i)
            };
            let r = a.push(&frame);
            if r.emit_sound {
                sound_events += 1;
            }
        }
        // 5 s at <= 2/s => at most 10 events, and should keep firing (>= 7).
        assert!(
            (7..=10).contains(&sound_events),
            "expected 7..=10 MicSound events over 5 s, got {sound_events}"
        );
    }

    #[test]
    fn noise_floor_adapts_to_noisy_room_while_speech_still_triggers() {
        let mut a = AudioAnalyzer::new();
        // 3 seconds (60 frames) of steady room noise at amplitude 0.045 (RMS ~0.032).
        let mut late_noise_triggers = 0usize;
        for i in 0..60 {
            let r = a.push(&sine_frame(0.045, 120.0, i));
            if i >= 30 && r.emit_sound {
                late_noise_triggers += 1;
            }
        }
        assert!(
            a.noise_floor() > 0.02,
            "noise floor should adapt up to noisy room, got {}",
            a.noise_floor()
        );
        assert_eq!(
            late_noise_triggers, 0,
            "steady room noise should stop triggering MicSound after adaptation"
        );

        // Now speak above the noisy room (amplitude 0.16, RMS ~0.113 > 2 * floor).
        let mut speech_triggers = 0usize;
        for i in 60..100 {
            let r = a.push(&sine_frame(0.16, 400.0, i));
            if r.emit_sound {
                speech_triggers += 1;
            }
        }
        assert!(
            speech_triggers >= 3,
            "speech above noisy floor must trigger MicSound, got {speech_triggers}"
        );
    }

    #[test]
    fn devices_lists_without_opening_microphone() {
        // Only enumerates waveIn device names; never calls waveInOpen.
        let _list = devices();
    }
}
