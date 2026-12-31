//! Background recognizer worker thread owning TinyASR models, language detection, live preview,
//! and crash-safe `.part` audio journaling (sections 6.1–6.5).

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tinyasr::{
    DEFAULT_BEAM, DEFAULT_CONTEXT_SCORE, Event as AsrEvent, Models, Options, Session,
    Transcription, Word,
};

use crate::flow::Id;
use crate::history::now_ms;
use crate::language::{self, END_SWITCH_SHARE, MID_CHECK_SECS, MID_SWITCH_SHARE};
use crate::packs;
use crate::text::{Fix, apply_fixes, join_words};
use crate::wav::{self, SAMPLE_RATE};
#[cfg(windows)]
use crate::win::priority::PriorityBoost;

/// Drop loaded models this long after the last dictation (overridable via `TINYWISPR_IDLE_UNLOAD_SECS`
/// for automated memory-unload verification). Short on purpose: loading takes about 0.3 s, which passes
/// while the next dictation is being spoken, so its text comes just as fast (`examples/memory.rs`).
const IDLE_UNLOAD_AFTER: Duration = Duration::from_secs(30);

fn idle_unload_after() -> Duration {
    std::env::var("TINYWISPR_IDLE_UNLOAD_SECS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&secs| secs > 0)
        .map(Duration::from_secs)
        .unwrap_or(IDLE_UNLOAD_AFTER)
}

/// Trailing silence pushed before `Transcription::finish()` (0.4 s at 16 kHz).
const END_SILENCE_SAMPLES: usize = (SAMPLE_RATE as usize * 4) / 10;

/// Minimum interval between `Out::Partial` emissions (at most 4/s).
const PARTIAL_MIN_INTERVAL: Duration = Duration::from_millis(250);

/// Maximum number of recognizer packs kept loaded in memory at once.
const MAX_LOADED_PACKS: usize = 2;

/// Rolling window for live-preview CPU budget check (5 s of audio).
const LIVE_BUDGET_WINDOW_SECS: f64 = 5.0;

/// Drop live preview for this dictation if it spends over 80% of real time.
const LIVE_BUDGET_MAX_RTF: f64 = 0.80;

/// Parameters for one dictation or retry job.
#[derive(Clone, Debug)]
pub struct Job {
    pub id: Id,
    pub langs: Vec<String>,
    pub last_lang: Option<String>,
    pub preview: bool,
    pub names: Vec<String>,
    pub fixes: Vec<Fix>,
    pub keep_audio: bool,
}

impl Default for Job {
    fn default() -> Self {
        Self {
            id: 0,
            langs: vec!["en".to_string()],
            last_lang: None,
            preview: false,
            names: Vec::new(),
            fixes: Vec::new(),
            keep_audio: false,
        }
    }
}

/// Commands sent to the recognizer worker thread.
#[derive(Debug)]
pub enum Cmd {
    Begin(Job),
    Audio { id: Id, pcm: Vec<f32> },
    End { id: Id },
    Abort { id: Id },
    Retry { job: Job, file: PathBuf },
    Unload,
    Quit,
}

/// Outputs emitted by the recognizer worker thread.
#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    Partial {
        id: Id,
        settled: String,
        tail: String,
    },
    Final {
        id: Id,
        text: String,
        lang: String,
        audio: Option<String>,
        secs: f32,
    },
    Failed {
        id: Id,
        message: String,
        audio: Option<String>,
        secs: f32,
    },
    RetryDone {
        id: Id,
        result: Result<(String, String, f32), String>,
    },
}

/// Handle to the background recognizer worker thread.
pub struct Recognizer {
    tx: Sender<Cmd>,
    aborted_id: Arc<AtomicU64>,
    active_pack: Arc<Mutex<Option<String>>>,
    panic_next: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

/// Spawn the recognizer worker thread (section 6.1).
pub fn spawn(
    models: PathBuf,
    recordings: PathBuf,
    out: impl Fn(Out) + Send + 'static,
) -> Recognizer {
    let (tx, rx) = mpsc::channel();
    let aborted_id = Arc::new(AtomicU64::new(0));
    let active_pack = Arc::new(Mutex::new(None));
    let panic_next = Arc::new(AtomicBool::new(false));

    let aborted_w = aborted_id.clone();
    let active_w = active_pack.clone();
    let panic_w = panic_next.clone();

    let worker = thread::Builder::new()
        .name("tinywispr-recognizer".into())
        .spawn(move || {
            let mut state = Worker::new(
                models,
                recordings,
                rx,
                Box::new(out),
                aborted_w,
                active_w,
                panic_w,
            );
            state.run();
        })
        .ok();

    Recognizer {
        tx,
        aborted_id,
        active_pack,
        panic_next,
        worker,
    }
}

impl Recognizer {
    /// Send a command to the worker thread.
    pub fn send(&self, cmd: Cmd) -> Result<(), String> {
        self.tx
            .send(cmd)
            .map_err(|_| "recognizer worker is not running".to_string())
    }

    /// For the microphone thread, which sends `Audio` and `End` itself.
    pub fn sender(&self) -> Sender<Cmd> {
        self.tx.clone()
    }

    /// Immediately flag `id` as aborted via an atomic and enqueue `Cmd::Abort`.
    pub fn abort(&self, id: Id) {
        self.aborted_id.store(id, Ordering::Release);
        let _ = self.tx.send(Cmd::Abort { id });
    }

    /// Returns true if `pack_id` is currently in use by an active dictation.
    pub fn is_pack_in_use(&self, pack_id: &str) -> bool {
        self.active_pack
            .lock()
            .ok()
            .and_then(|g| g.as_deref().map(|p| p == pack_id))
            .unwrap_or(false)
    }

    /// Test helper: causes the next dictation to panic inside the worker so panic recovery can be verified.
    #[doc(hidden)]
    pub fn inject_panic_once(&self) {
        self.panic_next.store(true, Ordering::SeqCst);
    }

    /// Gracefully stop the worker thread and wait for it to finish.
    pub fn shutdown(mut self) {
        let _ = self.tx.send(Cmd::Quit);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Recognizer {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Quit);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn default_threads() -> usize {
    let cpus = thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(2);
    (cpus / 2).clamp(1, 4)
}

struct PackCache {
    models_dir: PathBuf,
    threads: usize,
    /// Loaded packs in LRU order (most recently used at the back; max 2).
    packs: Vec<(String, Models)>,
}

impl PackCache {
    fn new(models_dir: PathBuf, threads: usize) -> Self {
        Self {
            models_dir,
            threads,
            packs: Vec::with_capacity(MAX_LOADED_PACKS),
        }
    }

    fn is_empty(&self) -> bool {
        self.packs.is_empty()
    }

    fn drop_all(&mut self) {
        self.packs.clear();
    }

    /// Ensure the pack for `lang` is loaded and return its pack id.
    fn ensure_for_lang(&mut self, lang: &str) -> Result<String, String> {
        let pack = packs::catalog()
            .pack_for(&self.models_dir, lang)
            .ok_or_else(|| format!("No installed language pack for '{lang}'."))?;
        let pack_id = pack.id().to_string();

        if let Some(pos) = self.packs.iter().position(|(id, _)| id == &pack_id) {
            let item = self.packs.remove(pos);
            self.packs.push(item);
            return Ok(pack_id);
        }

        if self.packs.len() >= MAX_LOADED_PACKS {
            self.packs.remove(0);
        }

        let asr_path = self.models_dir.join(&pack.file);
        let vad_path = self.models_dir.join("silero_vad.onnx");
        let mut models = Models::load_file(&asr_path, &vad_path)
            .map_err(|e| format!("failed to load model {}: {e}", pack.file))?;
        models.set_threads(self.threads);

        let para_path = self.models_dir.join("tinypar.tpar");
        if para_path.exists()
            && let Err(e) = models.set_para_file(Some(&para_path))
        {
            crate::log_warn(&format!("failed to load tinypar.tpar: {e}"));
        }

        self.packs.push((pack_id.clone(), models));
        Ok(pack_id)
    }

    fn get(&self, pack_id: &str) -> Option<&Models> {
        self.packs
            .iter()
            .find(|(id, _)| id == pack_id)
            .map(|(_, m)| m)
    }
}

struct LidCache {
    models_dir: PathBuf,
    threads: usize,
    model: Option<tinyasr::lid::Model>,
}

impl LidCache {
    fn new(models_dir: PathBuf, threads: usize) -> Self {
        Self {
            models_dir,
            threads,
            model: None,
        }
    }

    fn is_loaded(&self) -> bool {
        self.model.is_some()
    }

    fn drop_model(&mut self) {
        self.model = None;
    }

    fn ensure_loaded(&mut self) -> Result<&tinyasr::lid::Model, String> {
        if self.model.is_none() {
            let lid_path = self.models_dir.join("tinylid.bin");
            let vad_path = self.models_dir.join("silero_vad.onnx");
            let mut m = tinyasr::lid::Model::from_file(&lid_path)
                .map_err(|e| format!("failed to load tinylid.bin: {e}"))?;
            if let Ok(vad_bytes) = fs::read(&vad_path) {
                let _ = m.set_vad(&vad_bytes);
            }
            m.set_threads(self.threads);
            self.model = Some(m);
        }
        self.model
            .as_ref()
            .ok_or_else(|| "tinylid model unavailable".to_string())
    }
}

/// Raw 16-bit LE PCM `.part` journal that flushes at least once per second and closes cleanly on Drop.
struct Journal {
    writer: Option<BufWriter<File>>,
    last_flush: Instant,
    scratch: Vec<u8>,
}

impl Journal {
    fn append_to(part_path: &Path) -> Result<Self, String> {
        if let Some(parent) = part_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create recordings dir: {e}"))?;
        }
        let file = File::options()
            .create(true)
            .append(true)
            .open(part_path)
            .map_err(|e| format!("create journal {}: {e}", part_path.display()))?;
        Ok(Self {
            writer: Some(BufWriter::new(file)),
            last_flush: Instant::now(),
            scratch: Vec::new(),
        })
    }

    fn append(&mut self, pcm: &[f32]) {
        if pcm.is_empty() {
            return;
        }
        let Some(ref mut w) = self.writer else {
            return;
        };
        self.scratch.clear();
        wav::samples_to_i16_le(pcm, &mut self.scratch);
        let _ = w.write_all(&self.scratch);
        if self.last_flush.elapsed() >= Duration::from_secs(1) {
            let _ = w.flush();
            self.last_flush = Instant::now();
        }
    }

    fn close(&mut self) {
        if let Some(mut w) = self.writer.take() {
            let _ = w.flush();
        }
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        self.close();
    }
}

enum DictationOutcome {
    Finished {
        text: String,
        lang: String,
        secs: f32,
        keep_audio: bool,
    },
    Aborted,
    /// The app is closing: leave the journal for recovery at the next start.
    Quit,
}

enum LangPassEnd {
    Done { lang: String, words: Vec<Word> },
    Aborted,
    Quit,
}

/// What was waiting in the channel for one dictation.
#[derive(Default)]
struct Batch {
    chunks: Vec<Vec<f32>>,
    ended: bool,
    aborted: bool,
    quit: bool,
}

struct Worker {
    recordings_dir: PathBuf,
    rx: Receiver<Cmd>,
    pending: VecDeque<Cmd>,
    out: Box<dyn Fn(Out) + Send>,
    aborted_id: Arc<AtomicU64>,
    active_pack: Arc<Mutex<Option<String>>>,
    panic_next: Arc<AtomicBool>,
    packs: PackCache,
    lid: LidCache,
    /// `End` of the current dictation was received.
    end_seen: bool,
}

impl Worker {
    fn new(
        models_dir: PathBuf,
        recordings_dir: PathBuf,
        rx: Receiver<Cmd>,
        out: Box<dyn Fn(Out) + Send>,
        aborted_id: Arc<AtomicU64>,
        active_pack: Arc<Mutex<Option<String>>>,
        panic_next: Arc<AtomicBool>,
    ) -> Self {
        let threads = default_threads();
        Self {
            recordings_dir,
            rx,
            pending: VecDeque::new(),
            out,
            aborted_id,
            active_pack,
            panic_next,
            packs: PackCache::new(models_dir.clone(), threads),
            lid: LidCache::new(models_dir, threads),
            end_seen: false,
        }
    }

    fn set_active_pack(&self, pack: Option<String>) {
        if let Ok(mut g) = self.active_pack.lock() {
            *g = pack;
        }
    }

    fn is_aborted(&self, id: Id) -> bool {
        self.aborted_id.load(Ordering::Acquire) == id
    }

    fn unload_all(&mut self) {
        if !self.packs.is_empty() || self.lid.is_loaded() {
            self.packs.drop_all();
            self.lid.drop_model();
            trim_working_set();
        }
    }

    fn next_idle_cmd(&mut self) -> Option<Cmd> {
        if let Some(cmd) = self.pending.pop_front() {
            return Some(cmd);
        }
        loop {
            let has_loaded = !self.packs.is_empty() || self.lid.is_loaded();
            if has_loaded {
                match self.rx.recv_timeout(idle_unload_after()) {
                    Ok(cmd) => return Some(cmd),
                    Err(RecvTimeoutError::Timeout) => {
                        self.unload_all();
                    }
                    Err(RecvTimeoutError::Disconnected) => return None,
                }
            } else {
                return self.rx.recv().ok();
            }
        }
    }

    fn run(&mut self) {
        while let Some(cmd) = self.next_idle_cmd() {
            match cmd {
                Cmd::Begin(job) => {
                    self.handle_begin(job);
                    release_freed_memory();
                }
                Cmd::Retry { job, file } => {
                    self.handle_retry(job, file);
                    release_freed_memory();
                }
                Cmd::Unload => self.unload_all(),
                Cmd::Quit => break,
                // Late Audio / End / Abort for an already finished or aborted dictation.
                Cmd::Audio { .. } | Cmd::End { .. } | Cmd::Abort { .. } => {}
            }
        }
        self.set_active_pack(None);
        self.unload_all();
    }

    fn handle_begin(&mut self, job: Job) {
        #[cfg(windows)]
        let _priority = PriorityBoost::new();
        let id = job.id;
        // Ids start over with the app; the time keeps a leftover journal from being overwritten.
        let part_path = self.recordings_dir.join(format!("{}-{id}.part", now_ms()));
        self.end_seen = false;

        let res = catch_unwind(AssertUnwindSafe(|| self.run_dictation(&job, &part_path)));
        self.set_active_pack(None);

        match res {
            Ok(Ok(DictationOutcome::Aborted)) => {
                let _ = fs::remove_file(&part_path);
            }
            Ok(Ok(DictationOutcome::Quit)) => {}
            Ok(Ok(DictationOutcome::Finished {
                text,
                lang,
                secs,
                keep_audio,
            })) => {
                let audio = if !text.is_empty() && keep_audio && part_has_audio(&part_path) {
                    finalize_journal(&part_path, &self.recordings_dir, id)
                } else {
                    let _ = fs::remove_file(&part_path);
                    None
                };
                (self.out)(Out::Final {
                    id,
                    text,
                    lang,
                    audio,
                    secs,
                });
            }
            Ok(Err(msg)) => self.fail(id, &part_path, msg),
            Err(panic_payload) => {
                self.unload_all();
                self.fail(
                    id,
                    &part_path,
                    crate::panic_message(&*panic_payload).to_string(),
                );
            }
        }
    }

    /// The text is lost for now, the voice is not: keep recording until the user stops, then report.
    fn fail(&mut self, id: Id, part_path: &Path, message: String) {
        crate::log_error(&format!("dictation {id} failed: {message}"));
        if !self.end_seen {
            let mut journal = Journal::append_to(part_path);
            loop {
                let batch = collect_cmds_for(&self.rx, &mut self.pending, &self.aborted_id, id);
                if batch.aborted {
                    drop(journal);
                    let _ = fs::remove_file(part_path);
                    return;
                }
                if let Ok(ref mut j) = journal {
                    for chunk in &batch.chunks {
                        j.append(chunk);
                    }
                }
                if batch.quit {
                    return;
                }
                if batch.ended {
                    break;
                }
            }
        }
        let (audio, secs) = preserve_failed_journal(part_path, &self.recordings_dir, id);
        (self.out)(Out::Failed {
            id,
            message,
            audio,
            secs,
        });
    }

    fn run_dictation(&mut self, job: &Job, part_path: &Path) -> Result<DictationOutcome, String> {
        let mut lang = language::pick_initial(&job.langs, job.last_lang.as_deref())
            .ok_or_else(|| "No language is switched on.".to_string())?;
        let mut journal = Journal::append_to(part_path)?;

        let detect_langs = language::should_detect(&job.langs) && self.lid_ready();

        let name_refs: Vec<&str> = job
            .names
            .iter()
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
            .collect();
        let lang_refs: Vec<&str> = job.langs.iter().map(String::as_str).collect();

        let mut audio: Vec<f32> = Vec::new();
        let mut end_received = false;
        let mut end_checked = false;
        // Heard at the end, but not surely enough to switch: tried if the current language gives no words.
        let mut second_choice: Option<String> = None;
        let mut next_mid_check = 0usize;
        let mut live_dropped = !job.preview;
        let mut last_partial = (String::new(), String::new());
        let mut last_partial_at = Instant::now()
            .checked_sub(PARTIAL_MIN_INTERVAL)
            .unwrap_or_else(Instant::now);

        let pass_end = 'language: loop {
            if self.is_aborted(job.id) {
                break 'language LangPassEnd::Aborted;
            }

            let pack_id = self.packs.ensure_for_lang(&lang)?;
            self.set_active_pack(Some(pack_id.clone()));

            // Borrow `packs` immutably inside this scope; `lid` is a separate field and already loaded.
            let models = self
                .packs
                .get(&pack_id)
                .ok_or_else(|| format!("pack {pack_id} missing from cache"))?;

            let mut full = Transcription::new(models, &lang, DEFAULT_BEAM)?;
            if !name_refs.is_empty() {
                full.set_context_phrases(&name_refs, DEFAULT_CONTEXT_SCORE);
            }
            let mut full_words: Vec<Word> = Vec::new();

            let mut live: Option<Session<'_>> = if !live_dropped && !end_received {
                let start = Instant::now();
                let opts = Options {
                    clock: Some(Box::new(move || start.elapsed().as_secs_f64())),
                    ..Options::default()
                };
                match Session::new(models, &lang, opts) {
                    Ok(mut s) => {
                        if !name_refs.is_empty() {
                            s.set_context_phrases(&name_refs, DEFAULT_CONTEXT_SCORE);
                        }
                        Some(s)
                    }
                    Err(_) => {
                        live_dropped = true;
                        None
                    }
                }
            } else {
                None
            };
            let mut live_committed: Vec<Word> = Vec::new();
            let mut live_open: Vec<Word> = Vec::new();
            let mut live_tail: Vec<Word> = Vec::new();
            let mut live_budget: VecDeque<(f64, f64)> = VecDeque::new();

            // Feed whatever audio we already collected before this language pass started.
            if !audio.is_empty() {
                full.push(&audio);
                for piece in &mut full {
                    full_words.extend(piece);
                }
                if !end_received && let Some(ref mut s) = live {
                    let push_ok = push_live_safe(
                        s,
                        &audio,
                        &mut live_committed,
                        &mut live_open,
                        &mut live_tail,
                        &mut live_budget,
                    );
                    if !push_ok {
                        live = None;
                        live_dropped = true;
                        emit_partial_reset(job.id, &mut last_partial, &self.out);
                    }
                }
            }

            loop {
                if self.is_aborted(job.id) {
                    break 'language LangPassEnd::Aborted;
                }

                // If End was not received yet, read everything waiting in the channel.
                if !end_received {
                    let batch =
                        collect_cmds_for(&self.rx, &mut self.pending, &self.aborted_id, job.id);
                    if batch.aborted {
                        break 'language LangPassEnd::Aborted;
                    }

                    let batch_start = audio.len();
                    for chunk in batch.chunks {
                        journal.append(&chunk);
                        audio.extend_from_slice(&chunk);
                    }
                    if batch.quit {
                        break 'language LangPassEnd::Quit;
                    }
                    if batch.ended {
                        end_received = true;
                        self.end_seen = true;
                    }

                    // Optional test hook: force a panic after audio has been journaled.
                    if self.panic_next.swap(false, Ordering::SeqCst) {
                        panic!("injected test panic inside recognizer");
                    }

                    let new_pcm = &audio[batch_start..];
                    if !new_pcm.is_empty() {
                        full.push(new_pcm);
                        for piece in &mut full {
                            full_words.extend(piece);
                        }

                        // Only feed live if End is not already waiting.
                        if !end_received && let Some(ref mut s) = live {
                            let ok = push_live_safe(
                                s,
                                new_pcm,
                                &mut live_committed,
                                &mut live_open,
                                &mut live_tail,
                                &mut live_budget,
                            );
                            if !ok {
                                live = None;
                                live_dropped = true;
                                emit_partial_reset(job.id, &mut last_partial, &self.out);
                            } else {
                                maybe_emit_partial(
                                    job.id,
                                    &live_committed,
                                    &live_open,
                                    &live_tail,
                                    &job.fixes,
                                    &mut last_partial,
                                    &mut last_partial_at,
                                    &self.out,
                                );
                            }
                        }
                    }

                    // Mid-dictation language detection at 1.5 s, 3 s, and 6 s.
                    if !end_received && detect_langs {
                        let mut switched_to: Option<String> = None;
                        while next_mid_check < MID_CHECK_SECS.len()
                            && audio.len()
                                >= (MID_CHECK_SECS[next_mid_check] * SAMPLE_RATE as f32) as usize
                        {
                            next_mid_check += 1;
                            if let Some(ref lid) = self.lid.model {
                                let heard = language::detect(lid, &audio, &lang_refs);
                                switched_to =
                                    language::switch_to(&lang, heard.as_ref(), MID_SWITCH_SHARE);
                                if switched_to.is_some() {
                                    break;
                                }
                            }
                        }
                        if let Some(next_lang) = switched_to {
                            lang = next_lang;
                            continue 'language;
                        }
                    }
                }

                if end_received {
                    if !end_checked && detect_langs {
                        end_checked = true;
                        if let Some(ref lid) = self.lid.model {
                            let heard = language::detect(lid, &audio, &lang_refs);
                            if let Some(next) =
                                language::switch_to(&lang, heard.as_ref(), END_SWITCH_SHARE)
                            {
                                lang = next;
                                continue 'language;
                            }
                            second_choice = language::switch_to(&lang, heard.as_ref(), 0.0);
                        }
                    }

                    // Push 0.4 s of silence, finish, and drain remaining pieces.
                    full.push(&vec![0.0f32; END_SILENCE_SAMPLES]);
                    full.finish();
                    for piece in &mut full {
                        full_words.extend(piece);
                    }
                    if full_words.is_empty()
                        && let Some(next) = second_choice.take()
                    {
                        lang = next;
                        continue 'language;
                    }
                    break 'language LangPassEnd::Done {
                        lang: lang.clone(),
                        words: full_words,
                    };
                }
            }
        };

        journal.close();
        let secs = audio.len() as f32 / SAMPLE_RATE as f32;

        let (final_lang, final_words) = match pass_end {
            LangPassEnd::Aborted => return Ok(DictationOutcome::Aborted),
            LangPassEnd::Done { lang, words } => (lang, words),
            LangPassEnd::Quit => return Ok(DictationOutcome::Quit),
        };

        let raw_text = join_words(&final_words);
        let text = apply_fixes(raw_text.trim(), &job.fixes);
        Ok(DictationOutcome::Finished {
            text,
            lang: final_lang,
            secs,
            keep_audio: job.keep_audio,
        })
    }

    /// Load the detector; without it the last language is used, which beats losing the dictation.
    fn lid_ready(&mut self) -> bool {
        self.lid
            .ensure_loaded()
            .inspect_err(|e| crate::log_warn(e))
            .is_ok()
    }

    fn decode_full_once(
        &mut self,
        audio: &[f32],
        lang: &str,
        names: &[&str],
    ) -> Result<Vec<Word>, String> {
        let pack_id = self.packs.ensure_for_lang(lang)?;
        self.set_active_pack(Some(pack_id.clone()));
        let models = self
            .packs
            .get(&pack_id)
            .ok_or_else(|| format!("pack {pack_id} missing from cache"))?;

        let mut full = Transcription::new(models, lang, DEFAULT_BEAM)?;
        if !names.is_empty() {
            full.set_context_phrases(names, DEFAULT_CONTEXT_SCORE);
        }
        full.push(audio);
        full.push(&vec![0.0f32; END_SILENCE_SAMPLES]);
        full.finish();
        let mut words = Vec::new();
        for piece in &mut full {
            words.extend(piece);
        }
        Ok(words)
    }

    fn handle_retry(&mut self, job: Job, file: PathBuf) {
        #[cfg(windows)]
        let _priority = PriorityBoost::new();
        let id = job.id;
        let res = catch_unwind(AssertUnwindSafe(
            || -> Result<(String, String, f32), String> {
                let audio = wav::read_wav(&file)?;
                let secs = audio.len() as f32 / SAMPLE_RATE as f32;
                let mut lang = language::pick_initial(&job.langs, job.last_lang.as_deref())
                    .ok_or_else(|| "No language is switched on.".to_string())?;
                let name_refs: Vec<&str> = job
                    .names
                    .iter()
                    .map(String::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .collect();

                let mut second_choice = None;
                if language::should_detect(&job.langs) && self.lid_ready() {
                    let lang_refs: Vec<&str> = job.langs.iter().map(String::as_str).collect();
                    let heard = language::detect(self.lid.ensure_loaded()?, &audio, &lang_refs);
                    match language::switch_to(&lang, heard.as_ref(), END_SWITCH_SHARE) {
                        Some(next) => lang = next,
                        None => second_choice = language::switch_to(&lang, heard.as_ref(), 0.0),
                    }
                }
                let mut words = self.decode_full_once(&audio, &lang, &name_refs)?;
                if words.is_empty()
                    && let Some(next) = second_choice
                {
                    words = self.decode_full_once(&audio, &next, &name_refs)?;
                    lang = next;
                }

                let raw = join_words(&words);
                let text = apply_fixes(raw.trim(), &job.fixes);
                Ok((text, lang, secs))
            },
        ));
        self.set_active_pack(None);

        let result = match res {
            Ok(r) => r,
            Err(payload) => {
                self.unload_all();
                Err(format!(
                    "Recognizer error: {}",
                    crate::panic_message(&*payload)
                ))
            }
        };
        (self.out)(Out::RetryDone { id, result });
    }
}

impl Batch {
    fn sort(&mut self, cmd: Cmd, id: Id, pending: &mut VecDeque<Cmd>) {
        match cmd {
            Cmd::Audio { id: cid, pcm } if cid == id => self.chunks.push(pcm),
            Cmd::End { id: cid } if cid == id => self.ended = true,
            Cmd::Abort { id: cid } if cid == id => self.aborted = true,
            other => {
                self.quit |= matches!(other, Cmd::Quit);
                pending.push_back(other);
            }
        }
    }

    fn is_empty(&self) -> bool {
        self.chunks.is_empty() && !self.ended && !self.aborted && !self.quit
    }
}

/// Take everything waiting for dictation `id`, or wait for the first command that concerns it.
/// Commands for other dictations stay in `pending`, in order.
fn collect_cmds_for(
    rx: &Receiver<Cmd>,
    pending: &mut VecDeque<Cmd>,
    aborted_id: &AtomicU64,
    id: Id,
) -> Batch {
    let mut batch = Batch::default();
    for cmd in std::mem::take(pending) {
        batch.sort(cmd, id, pending);
    }
    while let Ok(cmd) = rx.try_recv() {
        batch.sort(cmd, id, pending);
    }
    batch.aborted |= aborted_id.load(Ordering::Acquire) == id;
    while batch.is_empty() {
        match rx.recv() {
            Ok(cmd) => batch.sort(cmd, id, pending),
            Err(_) => batch.quit = true,
        }
    }
    batch
}

/// Push `pcm` into `live` inside `catch_unwind`, checking the 80% real-time CPU budget over 5 s.
/// Returns `false` if live panicked or fell behind its budget and should be dropped.
fn push_live_safe(
    live: &mut Session<'_>,
    pcm: &[f32],
    committed: &mut Vec<Word>,
    open: &mut Vec<Word>,
    tail: &mut Vec<Word>,
    budget: &mut VecDeque<(f64, f64)>,
) -> bool {
    let t0 = Instant::now();
    let pushed = catch_unwind(AssertUnwindSafe(|| live.push(pcm)));
    let elapsed = t0.elapsed().as_secs_f64();

    let Ok(events) = pushed else {
        return false;
    };

    for ev in events {
        match ev {
            AsrEvent::Commit(ws) => committed.extend(ws),
            AsrEvent::Replace(ws) => *committed = ws,
            AsrEvent::Partial { open: o, tail: t } => {
                *open = o;
                *tail = t;
            }
            AsrEvent::Eou { .. } => {}
        }
    }

    let audio_secs = pcm.len() as f64 / SAMPLE_RATE as f64;
    if audio_secs > 0.0 {
        budget.push_back((audio_secs, elapsed));
        let mut sum_audio: f64 = budget.iter().map(|(a, _)| *a).sum();
        while sum_audio > LIVE_BUDGET_WINDOW_SECS && budget.len() > 1 {
            if let Some((a, _)) = budget.pop_front() {
                sum_audio -= a;
            }
        }
        if sum_audio >= LIVE_BUDGET_WINDOW_SECS {
            let sum_cpu: f64 = budget.iter().map(|(_, c)| *c).sum();
            if sum_cpu / sum_audio > LIVE_BUDGET_MAX_RTF {
                return false;
            }
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn maybe_emit_partial(
    id: Id,
    committed: &[Word],
    open: &[Word],
    tail: &[Word],
    fixes: &[Fix],
    last_partial: &mut (String, String),
    last_at: &mut Instant,
    out: &(dyn Fn(Out) + Send),
) {
    if last_at.elapsed() < PARTIAL_MIN_INTERVAL {
        return;
    }
    let mut settled_words = Vec::with_capacity(committed.len() + open.len());
    settled_words.extend_from_slice(committed);
    settled_words.extend_from_slice(open);

    let settled = apply_fixes(join_words(&settled_words).trim(), fixes);
    let tail_str = apply_fixes(join_words(tail).trim(), fixes);

    if settled != last_partial.0 || tail_str != last_partial.1 {
        *last_partial = (settled.clone(), tail_str.clone());
        *last_at = Instant::now();
        out(Out::Partial {
            id,
            settled,
            tail: tail_str,
        });
    }
}

fn emit_partial_reset(id: Id, last_partial: &mut (String, String), out: &(dyn Fn(Out) + Send)) {
    if !last_partial.0.is_empty() || !last_partial.1.is_empty() {
        *last_partial = (String::new(), String::new());
        out(Out::Partial {
            id,
            settled: String::new(),
            tail: String::new(),
        });
    }
}

fn part_has_audio(part_path: &Path) -> bool {
    fs::metadata(part_path).is_ok_and(|m| m.len() >= 2)
}

fn finalize_journal(part_path: &Path, recordings_dir: &Path, id: Id) -> Option<String> {
    let wav_name = format!("{}-{id}.wav", now_ms());
    let wav_path = recordings_dir.join(&wav_name);
    match wav::finalize_part_to_wav(part_path, &wav_path) {
        Ok(_) => Some(wav_name),
        Err(e) => {
            crate::log_warn(&format!("failed to finalize recording {id}: {e}"));
            let _ = fs::remove_file(part_path);
            None
        }
    }
}

fn preserve_failed_journal(
    part_path: &Path,
    recordings_dir: &Path,
    id: Id,
) -> (Option<String>, f32) {
    if !part_has_audio(part_path) {
        let _ = fs::remove_file(part_path);
        return (None, 0.0);
    }
    let wav_name = format!("failed-{}-{id}.wav", now_ms());
    let wav_path = recordings_dir.join(&wav_name);
    match wav::finalize_part_to_wav(part_path, &wav_path) {
        Ok(secs) => (Some(wav_name), secs),
        Err(_) => (None, 0.0),
    }
}

/// Hand the memory that was freed back to Windows. The heap keeps it for later otherwise.
#[cfg(windows)]
fn release_freed_memory() {
    use windows_sys::Win32::System::Memory::{HeapOptimizeResources, HeapSetInformation};
    // HEAP_OPTIMIZE_RESOURCES_INFORMATION: version 1, no flags.
    let info = [1u32, 0];
    // SAFETY: no heap handle means every heap of the process; `info` has the size that is passed.
    unsafe {
        HeapSetInformation(
            std::ptr::null_mut(),
            HeapOptimizeResources,
            info.as_ptr().cast(),
            size_of_val(&info),
        );
    }
}

#[cfg(not(windows))]
fn release_freed_memory() {}

#[cfg(windows)]
fn trim_working_set() {
    use windows_sys::Win32::System::ProcessStatus::EmptyWorkingSet;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    release_freed_memory();
    unsafe {
        let _ = EmptyWorkingSet(GetCurrentProcess());
    }
}

#[cfg(not(windows))]
fn trim_working_set() {}
