//! Single-threaded conductor owning `Flow`, `Settings`, `History`, and coordinating all side effects.
//!
//! No other thread mutates dictation state. The window, keyboard hooks, microphone threads,
//! the recognizer, paster, downloads, and tray menu all send [`ConductorMsg`] into one channel.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tinywispr_core::control::{self, Reply, Request};
use tinywispr_core::flow::{
    Caption, Effect, Event as FlowEvent, Flow, Id, Page, PasteOutcome, SoundKind, TrayState,
};
use tinywispr_core::history::{Entry, EntryState, History, is_safe_audio_name, now_ms};
use tinywispr_core::packs::{self, DownloadProgress, catalog};
use tinywispr_core::recognizer::{Cmd as RecCmd, Job, Out as RecOut};
use tinywispr_core::settings::{Settings, Shortcut};
use tinywispr_core::win::keys::KeyEvent;
use tinywispr_core::win::paste::{PasteOptions, TargetWindow};

use tinywispr_glass::Edit;
use tinywispr_glass::model::{
    AppStateDto, CaptionEventDto, DownloadEventDto, EntryDto, SettingsDto, ShortcutEventDto,
};

use crate::downloads::DownloadUpdate;
use crate::state::{
    APP_VERSION, build_langs, caption_to_dto, download_event, entry_to_dto, has_usable_model,
    perceptual_level, validate_and_merge_settings,
};

const TICK_INTERVAL: Duration = Duration::from_millis(100);
const LEVEL_MIN_GAP: Duration = Duration::from_millis(33);
const TRANSIENT_MSG_DURATION: Duration = Duration::from_millis(3500);
/// One miss can be chance (a key held while we started); two in a row are another app.
const SHORTCUT_MISSES: u32 = 2;
const SHUTDOWN_BUDGET: Duration = Duration::from_secs(3);
/// Old history is looked for this often, and only while deleting it is switched on.
const PURGE_INTERVAL: Duration = Duration::from_secs(3600);
/// How long a pipe request waits for the app to start up, and then for its answer.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);

/// High-bit tag keeping retry job ids strictly disjoint from Flow dictation ids (`1, 2, ...`).
const RETRY_ID_BIT: Id = 1u64 << 62;

/// Side-effect boundary so the conductor can be driven deterministically by unit tests.
pub trait ConductorEnv: Send + 'static {
    fn now_ms(&self) -> u64;
    /// The date and time, which history entries carry.
    fn wall_ms(&self) -> u64 {
        now_ms()
    }
    /// The monotonic clock that spaces the history clean-ups.
    fn steady(&self) -> Instant {
        Instant::now()
    }
    fn start_mic(&mut self, id: Id, mic_name: Option<String>);
    fn end_mic(&mut self, id: Id);
    fn abort_mic(&mut self, id: Id);
    fn release_mic(&mut self, _id: Id) {}
    fn send_recognizer(&mut self, cmd: RecCmd);
    fn abort_recognizer(&mut self, id: Id);
    fn is_pack_in_use(&self, pack_id: &str) -> bool;
    /// Flush any recognizer commands buffered while startup unpacking was running.
    fn mark_models_ready(&mut self);
    fn foreground_window(&self) -> TargetWindow;
    fn deliver_paste(&mut self, id: Id, text: String, target: TargetWindow, opts: PasteOptions);
    fn copy_last_text(&mut self, text: String);
    fn set_shortcut(&mut self, shortcut: Shortcut);
    fn set_cancel_active(&mut self, active: bool);
    fn set_paused(&mut self, paused: bool);
    fn set_capture(&mut self, on: bool);
    fn mark_pasted(&mut self);
    fn untouched_since_paste(&self) -> bool;
    fn list_mics(&self) -> Vec<String>;
    fn autostart_enabled(&self) -> bool;
    fn set_autostart(&mut self, on: bool) -> Result<(), String>;
    fn enqueue_download(
        &mut self,
        pack_id: String,
        lang: String,
        total: u64,
    ) -> Option<DownloadProgress>;
    fn cancel_download(&mut self, pack_id: &str) -> Option<DownloadProgress>;
    fn active_downloads(&self) -> Vec<DownloadProgress>;
    fn play_sound(&mut self, kind: SoundKind);
    fn emit_state(&mut self, state: AppStateDto);
    fn emit_caption(&mut self, caption: CaptionEventDto);
    fn emit_level(&mut self, level: f32);
    fn emit_shortcut(&mut self, ev: ShortcutEventDto);
    fn emit_download(&mut self, ev: DownloadEventDto);
    fn update_tray(&mut self, tray: TrayState, paused: bool, has_last_ok: bool);
    fn open_tray(&mut self, page: Page);
    fn shutdown_all(&mut self, deadline: Instant);
}

/// Messages processed sequentially by the conductor thread.
pub enum ConductorMsg {
    Key(KeyEvent),
    MicLevel {
        id: Id,
        rms: f32,
    },
    MicSilent {
        id: Id,
    },
    MicSound {
        id: Id,
    },
    MicFailed {
        id: Id,
        message: String,
    },
    Recognizer(RecOut),
    Pasted {
        id: Id,
        outcome: PasteOutcome,
    },
    LastCopyDone {
        ok: bool,
    },
    Download(DownloadUpdate),
    Prepared(Result<(), String>),
    TogglePause,
    CopyLast,
    TrayShown,
    TrayBlurred,
    GetState {
        reply: Sender<AppStateDto>,
    },
    /// One change to the settings as they are now, so that nothing written meanwhile is lost.
    ChangeSettings {
        edit: Edit,
        reply: Sender<Result<AppStateDto, String>>,
    },
    QueryHistory {
        query: String,
        offset: usize,
        limit: usize,
        reply: Sender<Vec<EntryDto>>,
    },
    GetEntryText {
        id: Id,
        reply: Sender<Result<String, String>>,
    },
    DeleteEntry {
        id: Id,
        reply: Sender<Result<(), String>>,
    },
    RetryEntry {
        id: Id,
        reply: Sender<Result<(), String>>,
    },
    ClearHistory {
        reply: Sender<Result<(), String>>,
    },
    GetLanguage {
        code: String,
        reply: Sender<Result<(), String>>,
    },
    CancelDownload {
        pack: String,
        reply: Sender<Result<(), String>>,
    },
    RemovePack {
        pack: String,
        reply: Sender<Result<(), String>>,
    },
    CaptureShortcut {
        on: bool,
        reply: Sender<Result<(), String>>,
    },
    ResetShortcut {
        reply: Sender<Result<AppStateDto, String>>,
    },
    /// From the control pipe.
    Control {
        request: Request,
        reply: Sender<Reply>,
    },
    Shutdown {
        reply: Sender<()>,
    },
}

/// Cloneable sender handle shared with the window and input callbacks.
#[derive(Clone)]
pub struct ConductorHandle {
    tx: Sender<ConductorMsg>,
}

impl ConductorHandle {
    pub fn send(&self, msg: ConductorMsg) {
        let _ = self.tx.send(msg);
    }

    pub fn call<T>(&self, make: impl FnOnce(Sender<T>) -> ConductorMsg) -> Result<T, String> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(make(tx))
            .map_err(|_| "TinyWispr is closing.".to_string())?;
        rx.recv()
            .map_err(|_| "TinyWispr did not respond.".to_string())
    }

    /// Ask the conductor to stop everything cleanly within the 3 s budget.
    pub fn shutdown_sync(&self) {
        let (tx, rx) = mpsc::channel();
        if self.tx.send(ConductorMsg::Shutdown { reply: tx }).is_ok() {
            let _ = rx.recv_timeout(SHUTDOWN_BUDGET + Duration::from_millis(250));
        }
    }
}

/// Answer one request from the control pipe. Runs on a pipe thread: the conductor only ever receives a
/// message, it never waits for whoever asked.
pub fn answer_control(slot: &Mutex<Option<ConductorHandle>>, request: Request) -> Reply {
    let deadline = Instant::now() + CONTROL_TIMEOUT;
    let handle = loop {
        if let Some(h) = slot.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            break h;
        }
        if Instant::now() >= deadline {
            return Reply::error("TinyWispr is still starting. Try again in a moment.");
        }
        thread::sleep(Duration::from_millis(20));
    };
    let (tx, rx) = mpsc::channel();
    handle.send(ConductorMsg::Control { request, reply: tx });
    rx.recv_timeout(CONTROL_TIMEOUT)
        .unwrap_or_else(|_| Reply::error("TinyWispr did not respond."))
}

pub struct ConductorConfig {
    pub data_dir: PathBuf,
    pub settings: Settings,
    pub history: History,
    pub preparing: bool,
    pub startup_problem: Option<String>,
}

pub struct ConductorRuntime {
    pub handle: ConductorHandle,
    thread: Option<JoinHandle<()>>,
}

impl ConductorRuntime {
    pub fn spawn<E: ConductorEnv>(cfg: ConductorConfig, env: E) -> Self {
        let (tx, rx) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("tinywispr-conductor".into())
            .spawn(move || {
                let mut core = Conductor::new(cfg, env);
                core.run(rx);
            })
            .ok();
        Self {
            handle: ConductorHandle { tx },
            thread,
        }
    }

    #[cfg(test)]
    pub fn join(mut self) {
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for ConductorRuntime {
    fn drop(&mut self) {
        self.handle.shutdown_sync();
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

struct Conductor<E: ConductorEnv> {
    data_dir: PathBuf,
    models_dir: PathBuf,
    recordings_dir: PathBuf,
    settings: Settings,
    history: History,
    flow: Flow,
    env: E,
    preparing: bool,
    startup_problem: Option<String>,
    mic_problem: Option<String>,
    retry_problem: Option<String>,
    /// Presses in a row of which only the release reached us: another app keeps the shortcut.
    shortcut_misses: u32,
    active_recording_id: Option<Id>,
    ending_recording_ids: HashSet<Id>,
    targets: HashMap<Id, TargetWindow>,
    retry_jobs: HashMap<Id, Id>,
    retrying_entries: HashSet<Id>,
    next_retry_seq: u64,
    caption_key: u64,
    tray_state: TrayState,
    last_level_emit: Instant,
    ticking: bool,
    next_tick: Instant,
    transient_caption_until: Option<Instant>,
    next_purge: Option<Instant>,
}

impl<E: ConductorEnv> Conductor<E> {
    fn new(cfg: ConductorConfig, mut env: E) -> Self {
        let models_dir = cfg.data_dir.join("models");
        let recordings_dir = cfg.history.recordings_dir().to_path_buf();
        let mut flow = Flow::new(cfg.settings.flow_settings());

        // While preparing (first-run unpack), allow dictations to start and queue audio
        // instead of bouncing to Languages.
        let no_model = !cfg.preparing && !has_usable_model(&models_dir, &cfg.settings.langs_on);
        let _ = flow.step(FlowEvent::NoModel(no_model));

        let has_last_ok = cfg
            .history
            .entries()
            .iter()
            .any(|e| e.state == EntryState::Ok && !e.text.is_empty());
        env.update_tray(TrayState::Idle, false, has_last_ok);

        let mut conductor = Self {
            data_dir: cfg.data_dir,
            models_dir,
            recordings_dir,
            settings: cfg.settings,
            history: cfg.history,
            flow,
            env,
            preparing: cfg.preparing,
            startup_problem: cfg.startup_problem,
            mic_problem: None,
            retry_problem: None,
            shortcut_misses: 0,
            active_recording_id: None,
            ending_recording_ids: HashSet::new(),
            targets: HashMap::new(),
            retry_jobs: HashMap::new(),
            retrying_entries: HashSet::new(),
            next_retry_seq: 1,
            caption_key: 0,
            tray_state: TrayState::Idle,
            last_level_emit: Instant::now()
                .checked_sub(LEVEL_MIN_GAP)
                .unwrap_or_else(Instant::now),
            ticking: false,
            next_tick: Instant::now(),
            transient_caption_until: None,
            next_purge: None,
        };
        conductor.purge_history();
        conductor
    }

    /// Delete what has outlived the setting, and say when to look again.
    fn purge_history(&mut self) {
        let days = self.settings.keep_history_days;
        self.next_purge = (days != 0).then(|| self.env.steady() + PURGE_INTERVAL);
        if days == 0 {
            return;
        }
        match self
            .history
            .purge(self.env.wall_ms(), days, &self.retrying_entries)
        {
            Ok(0) => {}
            Ok(_) => {
                self.sync_tray();
                self.emit_state();
            }
            Err(e) => tinywispr_core::log_warn(&format!("delete old history: {e}")),
        }
    }

    fn run(&mut self, rx: Receiver<ConductorMsg>) {
        loop {
            // `None`: a timer is due. Idle has no timers and no wakeups.
            let msg = match self.next_wakeup() {
                Some(deadline) => {
                    match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                        Ok(m) => Some(m),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
                None => match rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => break,
                },
            };
            if let Some(ConductorMsg::Shutdown { reply }) = msg {
                self.handle_shutdown();
                let _ = reply.send(());
                break;
            }
            // The panic hook has already logged it.
            let _ = catch_unwind(AssertUnwindSafe(|| {
                if let Some(msg) = msg {
                    self.handle_msg(msg);
                }
                self.handle_timers();
            }));
        }
    }

    fn next_wakeup(&self) -> Option<Instant> {
        [
            self.ticking.then_some(self.next_tick),
            self.transient_caption_until,
            self.next_purge,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn handle_timers(&mut self) {
        if self.next_purge.is_some_and(|at| self.env.steady() >= at) {
            self.purge_history();
        }
        let now = Instant::now();
        if self.ticking && now >= self.next_tick {
            self.next_tick = now + TICK_INTERVAL;
            let t = self.env.now_ms();
            let effects = self.flow.step(FlowEvent::Tick { t });
            self.apply_effects(effects);
        }
        if let Some(until) = self.transient_caption_until
            && now >= until
        {
            self.transient_caption_until = None;
            if self.flow.is_idle() {
                self.caption_key += 1;
                self.env
                    .emit_caption(caption_to_dto(&Caption::Hidden, self.caption_key, None));
            }
        }
    }

    fn handle_msg(&mut self, msg: ConductorMsg) {
        match msg {
            ConductorMsg::Key(ev) => self.handle_key_event(ev),
            ConductorMsg::MicLevel { id, rms } => {
                if self.active_recording_id == Some(id)
                    && self.flow.is_recording()
                    && self.last_level_emit.elapsed() >= LEVEL_MIN_GAP
                {
                    self.last_level_emit = Instant::now();
                    self.env.emit_level(perceptual_level(rms));
                }
            }
            ConductorMsg::MicSilent { id } => {
                if self.active_recording_id == Some(id) {
                    self.mic_problem = Some(
                        "The microphone is silent. Check that it is not muted in Windows.".into(),
                    );
                    self.emit_state();
                }
                let effects = self.flow.step(FlowEvent::MicSilent { id });
                self.apply_effects(effects);
            }
            ConductorMsg::MicSound { id } => {
                if self.mic_problem.take().is_some() {
                    self.emit_state();
                }
                let effects = self.flow.step(FlowEvent::MicSound { id });
                self.apply_effects(effects);
            }
            ConductorMsg::MicFailed { id, message } => {
                self.mic_problem = Some(message.clone());
                self.emit_state();
                let effects = self.flow.step(FlowEvent::MicFailed { id, message });
                self.apply_effects(effects);
            }
            ConductorMsg::Recognizer(out) => self.handle_rec_out(out),
            ConductorMsg::Pasted { id, outcome } => {
                if outcome == PasteOutcome::Landed {
                    self.env.mark_pasted();
                }
                let effects = self.flow.step(FlowEvent::Pasted { id, outcome });
                self.apply_effects(effects);
            }
            ConductorMsg::LastCopyDone { ok } => {
                if self.flow.is_idle() {
                    let msg = if ok {
                        "Copied. Press Ctrl+V to paste."
                    } else {
                        "The clipboard is busy. The text is in History."
                    };
                    self.show_transient_caption(msg);
                }
            }
            ConductorMsg::Download(update) => self.handle_download_update(update),
            ConductorMsg::Prepared(res) => self.handle_prepared(res),
            ConductorMsg::TogglePause => {
                let next = !self.flow.is_paused();
                self.env.set_paused(next);
                let effects = self.flow.step(FlowEvent::Paused(next));
                self.apply_effects(effects);
                self.sync_tray();
                self.emit_state();
            }
            ConductorMsg::CopyLast => {
                if let Some(entry) = self
                    .history
                    .entries()
                    .iter()
                    .find(|e| e.state == EntryState::Ok && !e.text.is_empty())
                {
                    self.env.copy_last_text(entry.text.clone());
                }
            }
            ConductorMsg::TrayShown => {
                self.emit_state();
                for dl in self.env.active_downloads() {
                    self.env.emit_download(download_event(dl));
                }
            }
            ConductorMsg::TrayBlurred => {
                self.env.set_capture(false);
                if self.retry_problem.take().is_some() {
                    self.emit_state();
                }
            }
            ConductorMsg::GetState { reply } => {
                let _ = reply.send(self.build_app_state());
            }
            ConductorMsg::ChangeSettings { edit, reply } => {
                let res = edit(self.settings_dto()).and_then(|s| self.handle_save_settings(s));
                let _ = reply.send(res);
            }
            ConductorMsg::QueryHistory {
                query,
                offset,
                limit,
                reply,
            } => {
                let limit = limit.clamp(1, 200);
                let items: Vec<EntryDto> = self
                    .history
                    .query(&query, offset, limit)
                    .iter()
                    .map(|e| entry_to_dto(e, &self.retrying_entries))
                    .collect();
                let _ = reply.send(items);
            }
            ConductorMsg::GetEntryText { id, reply } => {
                let res = match self.history.get(id) {
                    Some(e) if !e.text.is_empty() => Ok(e.text.clone()),
                    Some(_) => Err("This recording has no text yet.".into()),
                    None => Err("That history item is no longer available.".into()),
                };
                let _ = reply.send(res);
            }
            ConductorMsg::DeleteEntry { id, reply } => {
                let res = self.history.delete(id).map(|_| ()).map_err(|e| {
                    tinywispr_core::log_error(&format!("delete history entry: {e}"));
                    "Could not delete that item.".to_string()
                });
                if res.is_ok() {
                    self.retrying_entries.remove(&id);
                    self.retry_problem = None;
                    self.sync_tray();
                    self.emit_state();
                }
                let _ = reply.send(res);
            }
            ConductorMsg::RetryEntry { id, reply } => {
                let res = self.handle_retry_entry(id);
                let _ = reply.send(res);
            }
            ConductorMsg::ClearHistory { reply } => {
                let res = self.history.clear().map_err(|e| {
                    tinywispr_core::log_error(&format!("clear history: {e}"));
                    "Could not clear history.".to_string()
                });
                if res.is_ok() {
                    self.retrying_entries.clear();
                    self.retry_problem = None;
                    self.sync_tray();
                    self.emit_state();
                }
                let _ = reply.send(res);
            }
            ConductorMsg::GetLanguage { code, reply } => {
                let res = self.handle_get_language(&code);
                let _ = reply.send(res);
            }
            ConductorMsg::CancelDownload { pack, reply } => {
                let res = self.handle_cancel_download(&pack);
                let _ = reply.send(res);
            }
            ConductorMsg::RemovePack { pack, reply } => {
                let res = self.handle_remove_pack(&pack);
                let _ = reply.send(res);
            }
            ConductorMsg::CaptureShortcut { on, reply } => {
                self.env.set_capture(on);
                let _ = reply.send(Ok(()));
            }
            ConductorMsg::ResetShortcut { reply } => {
                let res = self.handle_reset_shortcut();
                let _ = reply.send(res);
            }
            ConductorMsg::Control { request, reply } => {
                let _ = reply.send(self.handle_control(request));
            }
            ConductorMsg::Shutdown { .. } => unreachable!(),
        }
    }

    fn handle_control(&mut self, request: Request) -> Reply {
        if request == Request::Show {
            self.env.open_tray(Page::Home);
            self.handle_msg(ConductorMsg::TrayShown);
            return Reply::Done { changed: false };
        }
        // Answered on a copy, so that a change that cannot be saved is not kept.
        let mut settings = self.settings.clone();
        let reply = control::answer(&request, &mut settings, &self.history, self.env.wall_ms());
        if reply == (Reply::Done { changed: true }) {
            if let Err(e) = settings.save(&self.data_dir) {
                tinywispr_core::log_error(&format!("save words: {e}"));
                return Reply::error("Could not save settings.");
            }
            self.settings = settings;
            self.emit_state();
        }
        reply
    }

    fn handle_key_event(&mut self, ev: KeyEvent) {
        match ev {
            KeyEvent::TalkDown { t } => {
                self.retry_problem = None;
                self.shortcut_misses = 0;
                let effects = self.flow.step(FlowEvent::TalkDown { t });
                self.apply_effects(effects);
            }
            KeyEvent::TalkUp { t } => {
                let effects = self.flow.step(FlowEvent::TalkUp { t });
                self.apply_effects(effects);
            }
            KeyEvent::ShortcutMissed => {
                self.shortcut_misses += 1;
                if self.shortcut_misses == SHORTCUT_MISSES {
                    self.emit_state();
                }
            }
            KeyEvent::OtherKey => {
                let effects = self.flow.step(FlowEvent::OtherKey);
                self.apply_effects(effects);
            }
            KeyEvent::Cancel => {
                let effects = self.flow.step(FlowEvent::CancelKey);
                self.apply_effects(effects);
            }
            KeyEvent::Away => {
                let effects = self.flow.step(FlowEvent::Away);
                self.apply_effects(effects);
            }
            KeyEvent::Captured { shortcut, check } => match check {
                Ok(()) => {
                    let label = shortcut.label();
                    let prev = self.settings.shortcut.clone();
                    self.settings.shortcut = shortcut.clone();
                    self.shortcut_misses = 0;
                    if let Err(e) = self.settings.save(&self.data_dir) {
                        tinywispr_core::log_error(&format!("save shortcut: {e}"));
                        self.settings.shortcut = prev.clone();
                        self.env.set_shortcut(prev);
                        self.env.emit_shortcut(ShortcutEventDto {
                            label,
                            ok: false,
                            ended: false,
                            message: "Could not save the new shortcut.".into(),
                        });
                        return;
                    }
                    let effects = self
                        .flow
                        .step(FlowEvent::Settings(self.settings.flow_settings()));
                    self.apply_effects(effects);
                    self.env.emit_shortcut(ShortcutEventDto {
                        label,
                        ok: true,
                        ended: false,
                        message: String::new(),
                    });
                    self.emit_state();
                }
                Err(message) => {
                    self.env.emit_shortcut(ShortcutEventDto {
                        label: shortcut.label(),
                        ok: false,
                        ended: false,
                        message,
                    });
                }
            },
            KeyEvent::CaptureEnded => {
                self.env.emit_shortcut(ShortcutEventDto {
                    label: self.settings.shortcut.label(),
                    ok: false,
                    ended: true,
                    message: String::new(),
                });
            }
        }
    }

    fn handle_rec_out(&mut self, out: RecOut) {
        match out {
            RecOut::Partial { id, settled, tail } => {
                let effects = self.flow.step(FlowEvent::Partial { id, settled, tail });
                self.apply_effects(effects);
            }
            RecOut::Final {
                id,
                text,
                lang,
                audio,
                secs,
            } => {
                self.ending_recording_ids.remove(&id);
                self.env.release_mic(id);
                if !text.trim().is_empty() && self.mic_problem.take().is_some() {
                    self.emit_state();
                }
                let effects = self.flow.step(FlowEvent::Final {
                    id,
                    text,
                    lang,
                    audio,
                    secs,
                });
                self.apply_effects(effects);
            }
            RecOut::Failed {
                id,
                message,
                audio,
                secs,
            } => {
                self.ending_recording_ids.remove(&id);
                self.env.release_mic(id);
                let effects = self.flow.step(FlowEvent::Failed {
                    id,
                    message,
                    audio,
                    secs,
                });
                self.apply_effects(effects);
            }
            RecOut::RetryDone { id: job_id, result } => {
                let Some(entry_id) = self.retry_jobs.remove(&job_id) else {
                    return;
                };
                self.retrying_entries.remove(&entry_id);
                match result {
                    Ok((text, lang, secs)) => {
                        if text.trim().is_empty() {
                            // Rule 6: empty retry stays failed and tells the user plainly.
                            self.retry_problem = Some("Nothing heard in this recording.".into());
                            self.emit_state();
                            if self.flow.is_idle() {
                                self.show_transient_caption("Nothing heard in this recording.");
                            }
                        } else {
                            self.retry_problem = None;
                            if let Err(e) = self.history.mark_retried(
                                entry_id,
                                text,
                                lang,
                                secs,
                                self.settings.keep_recordings,
                            ) {
                                tinywispr_core::log_error(&format!("mark_retried: {e}"));
                                self.retry_problem =
                                    Some("Could not save the updated text.".into());
                            }
                            self.sync_tray();
                            self.emit_state();
                        }
                    }
                    Err(err) => {
                        tinywispr_core::log_warn(&format!("retry failed: {err}"));
                        self.retry_problem = Some("Could not write out that recording.".into());
                        self.emit_state();
                        if self.flow.is_idle() {
                            self.show_transient_caption("Could not write out that recording.");
                        }
                    }
                }
            }
        }
    }

    fn handle_prepared(&mut self, res: Result<(), String>) {
        self.preparing = false;
        match res {
            Ok(()) => {
                self.startup_problem = None;
                // Ensure at least one installed language is enabled if settings had an uninstalled default.
                if !has_usable_model(&self.models_dir, &self.settings.langs_on) {
                    let installed = catalog().installed_packs(&self.models_dir);
                    if let Some(first_lang) = installed.first().and_then(|p| p.langs.first()) {
                        self.settings.langs_on = vec![first_lang.clone()];
                        let _ = self.settings.save(&self.data_dir);
                    }
                }
                self.sync_no_model();
                self.env.mark_models_ready();
            }
            Err(msg) => {
                self.startup_problem = Some(msg);
                self.sync_no_model();
                // The recognizer fails what was queued meanwhile, but keeps the recordings for a retry.
                self.env.mark_models_ready();
            }
        }
        self.emit_state();
    }

    fn handle_download_update(&mut self, update: DownloadUpdate) {
        match update {
            DownloadUpdate::Progress(p) => {
                self.env.emit_download(download_event(p));
            }
            DownloadUpdate::Finished {
                pack_id,
                wanted_langs,
                ok,
            } => {
                if ok {
                    let cat = catalog();
                    let mut changed = false;
                    for code in wanted_langs {
                        if cat.pack_for(&self.models_dir, &code).is_some()
                            && !self
                                .settings
                                .langs_on
                                .iter()
                                .any(|c| c.eq_ignore_ascii_case(&code))
                        {
                            self.settings.langs_on.push(code);
                            changed = true;
                        }
                    }
                    if changed && let Err(e) = self.settings.save(&self.data_dir) {
                        tinywispr_core::log_error(&format!("save settings after download: {e}"));
                    }
                    if self.startup_problem.is_some()
                        && has_usable_model(&self.models_dir, &self.settings.langs_on)
                    {
                        self.startup_problem = None;
                    }
                    self.sync_no_model();
                    let _ = pack_id;
                    self.emit_state();
                } else {
                    self.emit_state();
                }
            }
        }
    }

    fn settings_dto(&self) -> SettingsDto {
        SettingsDto {
            inner: self.settings.clone(),
            autostart: self.env.autostart_enabled(),
        }
    }

    fn handle_save_settings(&mut self, incoming: SettingsDto) -> Result<AppStateDto, String> {
        let merged =
            validate_and_merge_settings(&incoming.inner, &self.settings, &self.models_dir)?;

        // Only touch the autostart plugin when the user actually changed the toggle.
        let cur_autostart = self.env.autostart_enabled();
        if incoming.autostart != cur_autostart {
            self.env.set_autostart(incoming.autostart).map_err(|e| {
                tinywispr_core::log_error(&format!("set autostart: {e}"));
                "Could not update Start with Windows.".to_string()
            })?;
        }

        if let Err(e) = merged.save(&self.data_dir) {
            tinywispr_core::log_error(&format!("save settings: {e}"));
            // Roll back autostart if it had just been toggled.
            if incoming.autostart != cur_autostart {
                let _ = self.env.set_autostart(cur_autostart);
            }
            return Err("Could not save settings.".into());
        }

        let shortcut_changed = self.settings.shortcut != merged.shortcut;
        let keep_changed = self.settings.keep_recordings != merged.keep_recordings;
        let age_changed = self.settings.keep_history_days != merged.keep_history_days;
        self.settings = merged;

        if shortcut_changed {
            self.env.set_shortcut(self.settings.shortcut.clone());
        }
        if keep_changed {
            self.history.prune_recordings(self.settings.keep_recordings);
            if let Err(e) = self.history.save() {
                tinywispr_core::log_warn(&format!("prune history save: {e}"));
            }
        }

        if age_changed {
            self.purge_history();
        }

        let effects = self
            .flow
            .step(FlowEvent::Settings(self.settings.flow_settings()));
        self.apply_effects(effects);
        self.sync_no_model();

        let snap = self.build_app_state();
        self.env.emit_state(snap.clone());
        Ok(snap)
    }

    fn handle_reset_shortcut(&mut self) -> Result<AppStateDto, String> {
        self.env.set_capture(false);
        let prev = self.settings.shortcut.clone();
        self.settings.shortcut = Shortcut::default();
        self.shortcut_misses = 0;
        if let Err(e) = self.settings.save(&self.data_dir) {
            tinywispr_core::log_error(&format!("reset shortcut save: {e}"));
            self.settings.shortcut = prev;
            return Err("Could not reset the shortcut.".into());
        }
        self.env.set_shortcut(self.settings.shortcut.clone());
        let effects = self
            .flow
            .step(FlowEvent::Settings(self.settings.flow_settings()));
        self.apply_effects(effects);

        let snap = self.build_app_state();
        self.env.emit_state(snap.clone());
        Ok(snap)
    }

    fn handle_retry_entry(&mut self, entry_id: Id) -> Result<(), String> {
        if self.preparing {
            return Err("Still getting ready. Try again in a moment.".into());
        }
        if !has_usable_model(&self.models_dir, &self.settings.langs_on) {
            return Err("Install a language first before trying again.".into());
        }
        if self.retrying_entries.contains(&entry_id) {
            return Ok(());
        }
        let Some(entry) = self.history.get(entry_id) else {
            return Err("That recording is no longer in History.".into());
        };
        let Some(file) = self.history.audio_path(entry) else {
            return Err("No saved recording is available for this item.".into());
        };
        if !file.is_file() {
            return Err("The recording file could not be found.".into());
        }

        let job_id = RETRY_ID_BIT | self.next_retry_seq;
        self.next_retry_seq = self.next_retry_seq.saturating_add(1);
        self.retry_jobs.insert(job_id, entry_id);
        self.retrying_entries.insert(entry_id);
        self.retry_problem = None;

        let job = self.make_job(job_id);
        self.env.send_recognizer(RecCmd::Retry { job, file });
        self.emit_state();
        Ok(())
    }

    fn handle_get_language(&mut self, raw_code: &str) -> Result<(), String> {
        let code = raw_code.trim().to_ascii_lowercase();
        let cat = catalog();
        let Some(info) = cat.lang(&code) else {
            return Err("That language is not supported.".into());
        };

        if cat.pack_for(&self.models_dir, &info.code).is_some() {
            if !self
                .settings
                .langs_on
                .iter()
                .any(|c| c.eq_ignore_ascii_case(&info.code))
            {
                self.settings.langs_on.push(info.code.clone());
                if let Err(e) = self.settings.save(&self.data_dir) {
                    tinywispr_core::log_error(&format!("enable language save: {e}"));
                    self.settings.langs_on.pop();
                    return Err("Could not save language setting.".into());
                }
                self.sync_no_model();
                self.emit_state();
            }
            return Ok(());
        }

        let Some(pack) = cat.pack_to_download(&info.code) else {
            return Err("No language pack is available for that language.".into());
        };
        if let Some(waiting) =
            self.env
                .enqueue_download(pack.id().to_string(), info.code.clone(), pack.gz_bytes)
        {
            self.env.emit_download(download_event(waiting));
        }
        Ok(())
    }

    fn handle_cancel_download(&mut self, raw_pack: &str) -> Result<(), String> {
        let pack_id = catalog()
            .pack(raw_pack)
            .map(|p| p.id().to_string())
            .unwrap_or_else(|| raw_pack.to_string());
        if let Some(cancelled) = self.env.cancel_download(&pack_id) {
            self.env.emit_download(download_event(cancelled));
        }
        Ok(())
    }

    fn handle_remove_pack(&mut self, raw_pack: &str) -> Result<(), String> {
        let cat = catalog();
        let Some(pack) = cat.pack(raw_pack) else {
            return Err("Unknown language pack.".into());
        };
        let pack_id = pack.id();

        let any_on = pack.langs.iter().any(|l| {
            self.settings
                .langs_on
                .iter()
                .any(|on| on.eq_ignore_ascii_case(l))
        });
        if any_on {
            return Err("Turn off this pack's languages before removing it.".into());
        }
        if self.env.is_pack_in_use(pack_id) {
            return Err("Cannot remove this language pack while a dictation is using it.".into());
        }

        packs::remove_pack(&self.models_dir, pack_id, false).map_err(|e| {
            tinywispr_core::log_error(&format!("remove pack {pack_id}: {e}"));
            "Could not remove that language pack.".to_string()
        })?;

        self.sync_no_model();
        self.emit_state();
        Ok(())
    }

    fn apply_effects(&mut self, effects: Vec<Effect>) {
        for eff in effects {
            match eff {
                Effect::Begin { id } => {
                    self.active_recording_id = Some(id);
                    let job = self.make_job(id);
                    self.env.send_recognizer(RecCmd::Begin(job));
                    let mic =
                        (!self.settings.mic.trim().is_empty()).then(|| self.settings.mic.clone());
                    self.env.start_mic(id, mic);
                }
                Effect::EndMic { id } => {
                    // Capture the foreground window at the moment the key is released (item 8).
                    let target = self.env.foreground_window();
                    self.targets.insert(id, target);
                    if self.active_recording_id == Some(id) {
                        self.active_recording_id = None;
                    }
                    self.ending_recording_ids.insert(id);
                    self.env.end_mic(id);
                }
                Effect::Abort { id } => {
                    if self.active_recording_id == Some(id) {
                        self.active_recording_id = None;
                    }
                    self.ending_recording_ids.remove(&id);
                    self.targets.remove(&id);
                    self.env.abort_mic(id);
                    self.env.abort_recognizer(id);
                }
                Effect::Deliver { id, text } => {
                    let target = self
                        .targets
                        .remove(&id)
                        .unwrap_or_else(|| self.env.foreground_window());
                    let opts = PasteOptions {
                        restore_clipboard: self.settings.restore_clipboard,
                        untouched_since_paste: self.env.untouched_since_paste(),
                    };
                    self.env.deliver_paste(id, text, target, opts);
                }
                Effect::Remember {
                    id: _,
                    text,
                    lang,
                    audio,
                    secs,
                    failed,
                } => {
                    let hist_id = self.history.next_id();
                    let entry = Entry {
                        id: hist_id,
                        at_ms: self.env.wall_ms(),
                        text,
                        lang: lang.clone(),
                        secs,
                        audio,
                        state: if failed {
                            EntryState::Failed
                        } else {
                            EntryState::Ok
                        },
                    };
                    if let Err(e) = self.history.add(entry, self.settings.keep_recordings) {
                        tinywispr_core::log_error(&format!("save history entry: {e}"));
                    }
                    // Item 4: a final text updates settings.last_lang.
                    if !failed
                        && !lang.is_empty()
                        && self.settings.last_lang.as_deref() != Some(&lang)
                    {
                        self.settings.last_lang = Some(lang);
                        if let Err(e) = self.settings.save(&self.data_dir) {
                            tinywispr_core::log_warn(&format!("save last_lang: {e}"));
                        }
                    }
                    self.sync_tray();
                    self.emit_state();
                }
                Effect::DeleteAudio(name) => {
                    if is_safe_audio_name(&name) {
                        let _ = fs::remove_file(self.recordings_dir.join(&name));
                    }
                }
                Effect::Caption(cap) => {
                    self.transient_caption_until = None;
                    self.caption_key += 1;
                    let dto = if self.preparing && matches!(cap, Caption::Finishing) {
                        caption_to_dto(
                            &Caption::Message {
                                text: "Getting ready…".into(),
                                ms: 0,
                            },
                            self.caption_key,
                            None,
                        )
                    } else {
                        caption_to_dto(&cap, self.caption_key, self.settings.last_lang.as_deref())
                    };
                    self.env.emit_caption(dto);
                }
                Effect::Tray(state) => {
                    self.tray_state = state;
                    self.sync_tray();
                }
                Effect::Sound(kind) => {
                    if self.settings.sounds {
                        self.env.play_sound(kind);
                    }
                }
                Effect::OpenTray(page) => {
                    self.env.open_tray(page);
                    self.emit_state();
                }
                Effect::CancelKeyActive(active) => {
                    self.env.set_cancel_active(active);
                }
                Effect::Ticking(on) => {
                    self.ticking = on;
                    if on {
                        self.next_tick = Instant::now() + TICK_INTERVAL;
                    }
                }
            }
        }
    }

    fn handle_shutdown(&mut self) {
        let deadline = Instant::now() + SHUTDOWN_BUDGET;
        // Stop mic threads WITHOUT sending Cmd::Abort to recognizer so `.part` stays on disk
        // and is recovered on the next start (item 12).
        if let Some(id) = self.active_recording_id.take() {
            self.env.abort_mic(id);
        }
        for id in self.ending_recording_ids.drain() {
            self.env.abort_mic(id);
        }
        self.env.shutdown_all(deadline);
    }

    fn make_job(&self, id: Id) -> Job {
        Job {
            id,
            langs: self.settings.langs_on.clone(),
            last_lang: self.settings.last_lang.clone(),
            preview: self.settings.preview,
            names: self.settings.names.clone(),
            fixes: self.settings.fixes.clone(),
            // Item 3: keep_audio reflects settings.keep_recordings > 0.
            keep_audio: self.settings.keep_recordings > 0,
        }
    }

    fn sync_no_model(&mut self) {
        let no_model =
            !self.preparing && !has_usable_model(&self.models_dir, &self.settings.langs_on);
        let effects = self.flow.step(FlowEvent::NoModel(no_model));
        self.apply_effects(effects);
    }

    fn sync_tray(&mut self) {
        let has_last_ok = self
            .history
            .entries()
            .iter()
            .any(|e| e.state == EntryState::Ok && !e.text.is_empty());
        self.env
            .update_tray(self.tray_state, self.flow.is_paused(), has_last_ok);
    }

    fn show_transient_caption(&mut self, text: &str) {
        self.caption_key += 1;
        let dto = caption_to_dto(
            &Caption::Message {
                text: text.to_string(),
                ms: TRANSIENT_MSG_DURATION.as_millis() as u32,
            },
            self.caption_key,
            None,
        );
        self.env.emit_caption(dto);
        self.transient_caption_until = Some(Instant::now() + TRANSIENT_MSG_DURATION);
    }

    fn current_problem(&self) -> Option<String> {
        if let Some(ref p) = self.startup_problem {
            return Some(p.clone());
        }
        if !self.preparing && !has_usable_model(&self.models_dir, &self.settings.langs_on) {
            return Some("No language model is installed. Open Languages to get one.".into());
        }
        if self.shortcut_misses >= SHORTCUT_MISSES {
            return Some(format!(
                "Another app is using {}. Close it, or change the shortcut in Settings.",
                self.settings.shortcut.label()
            ));
        }
        if let Some(ref p) = self.mic_problem {
            return Some(p.clone());
        }
        if let Some(ref p) = self.retry_problem {
            return Some(p.clone());
        }
        None
    }

    fn build_app_state(&self) -> AppStateDto {
        let recent = self
            .history
            .recent(3)
            .iter()
            .map(|e| entry_to_dto(e, &self.retrying_entries))
            .collect();
        let langs = build_langs(&self.models_dir, &self.settings.langs_on);
        let suggested = catalog().suggested(&self.models_dir);
        AppStateDto {
            version: APP_VERSION.to_string(),
            settings: self.settings_dto(),
            paused: self.flow.is_paused(),
            mics: self.env.list_mics(),
            langs,
            recent,
            suggested,
            problem: self.current_problem(),
            shortcut_label: self.settings.shortcut.label(),
            preparing: self.preparing,
        }
    }

    fn emit_state(&mut self) {
        let snap = self.build_app_state();
        self.env.emit_state(snap);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::{Arc, Mutex};
    use tinywispr_core::packs::DownloadState;

    #[derive(Default)]
    struct FakeLog {
        mics_started: Vec<(Id, Option<String>)>,
        mics_ended: Vec<Id>,
        mics_aborted: Vec<Id>,
        rec_cmds: Vec<String>,
        rec_jobs: Vec<Job>,
        rec_aborted: Vec<Id>,
        delivered: Vec<(Id, String, TargetWindow, PasteOptions)>,
        shortcuts_set: Vec<Shortcut>,
        cancel_active: Vec<bool>,
        paused_set: Vec<bool>,
        mark_pasted_count: usize,
        states: Vec<AppStateDto>,
        captions: Vec<CaptionEventDto>,
        levels: Vec<f32>,
        shortcut_evs: Vec<ShortcutEventDto>,
        downloads: Vec<DownloadEventDto>,
        enqueued_downloads: Vec<(String, String)>,
        sounds: Vec<SoundKind>,
        shutdown_called: bool,
        models_ready_called: bool,
        opened: Vec<Page>,
    }

    struct FakeEnv {
        log: Arc<Mutex<FakeLog>>,
        now: Arc<std::sync::atomic::AtomicU64>,
        fg: Arc<Mutex<TargetWindow>>,
        untouched: Arc<std::sync::atomic::AtomicBool>,
        autostart: Arc<std::sync::atomic::AtomicBool>,
        pack_in_use: Arc<Mutex<Option<String>>>,
        clock: Arc<Clock>,
    }

    /// Injected time: both clocks start at the real one and move only when a test moves them on.
    struct Clock {
        wall: std::sync::atomic::AtomicU64,
        start: Instant,
        ahead: std::sync::atomic::AtomicU64,
    }

    struct FakeHandles {
        log: Arc<Mutex<FakeLog>>,
        fg: Arc<Mutex<TargetWindow>>,
        untouched: Arc<std::sync::atomic::AtomicBool>,
        pack_in_use: Arc<Mutex<Option<String>>>,
        clock: Arc<Clock>,
    }

    impl FakeEnv {
        fn new() -> (Self, FakeHandles) {
            let log = Arc::new(Mutex::new(FakeLog::default()));
            let fg = Arc::new(Mutex::new(TargetWindow {
                hwnd: 1001,
                pid: 42,
            }));
            let untouched = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let pack_in_use = Arc::new(Mutex::new(None));
            let clock = Arc::new(Clock {
                wall: now_ms().into(),
                start: Instant::now(),
                ahead: 0.into(),
            });
            let env = Self {
                clock: clock.clone(),
                log: log.clone(),
                now: Arc::new(std::sync::atomic::AtomicU64::new(1000)),
                fg: fg.clone(),
                untouched: untouched.clone(),
                autostart: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                pack_in_use: pack_in_use.clone(),
            };
            (
                env,
                FakeHandles {
                    log,
                    fg,
                    untouched,
                    pack_in_use,
                    clock,
                },
            )
        }
    }

    impl ConductorEnv for FakeEnv {
        fn now_ms(&self) -> u64 {
            self.now.load(std::sync::atomic::Ordering::Relaxed)
        }
        fn wall_ms(&self) -> u64 {
            self.clock.wall.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn steady(&self) -> Instant {
            let ahead = self.clock.ahead.load(std::sync::atomic::Ordering::SeqCst);
            self.clock.start + Duration::from_millis(ahead)
        }
        fn start_mic(&mut self, id: Id, mic_name: Option<String>) {
            self.log.lock().unwrap().mics_started.push((id, mic_name));
        }
        fn end_mic(&mut self, id: Id) {
            self.log.lock().unwrap().mics_ended.push(id);
        }
        fn abort_mic(&mut self, id: Id) {
            self.log.lock().unwrap().mics_aborted.push(id);
        }
        fn send_recognizer(&mut self, cmd: RecCmd) {
            let mut g = self.log.lock().unwrap();
            match cmd {
                RecCmd::Begin(job) => {
                    g.rec_cmds.push(format!("begin:{}", job.id));
                    g.rec_jobs.push(job);
                }
                RecCmd::Retry { job, .. } => {
                    g.rec_cmds.push(format!("retry:{}", job.id));
                    g.rec_jobs.push(job);
                }
                RecCmd::Abort { id } => g.rec_cmds.push(format!("abort:{id}")),
                RecCmd::Quit => g.rec_cmds.push("quit".into()),
                _ => {}
            }
        }
        fn abort_recognizer(&mut self, id: Id) {
            self.log.lock().unwrap().rec_aborted.push(id);
        }
        fn is_pack_in_use(&self, pack_id: &str) -> bool {
            self.pack_in_use.lock().unwrap().as_deref() == Some(pack_id)
        }
        fn mark_models_ready(&mut self) {
            self.log.lock().unwrap().models_ready_called = true;
        }
        fn foreground_window(&self) -> TargetWindow {
            *self.fg.lock().unwrap()
        }
        fn deliver_paste(
            &mut self,
            id: Id,
            text: String,
            target: TargetWindow,
            opts: PasteOptions,
        ) {
            self.log
                .lock()
                .unwrap()
                .delivered
                .push((id, text, target, opts));
        }
        fn copy_last_text(&mut self, _text: String) {}
        fn set_shortcut(&mut self, shortcut: Shortcut) {
            self.log.lock().unwrap().shortcuts_set.push(shortcut);
        }
        fn set_cancel_active(&mut self, active: bool) {
            self.log.lock().unwrap().cancel_active.push(active);
        }
        fn set_paused(&mut self, paused: bool) {
            self.log.lock().unwrap().paused_set.push(paused);
        }
        fn set_capture(&mut self, _on: bool) {}
        fn mark_pasted(&mut self) {
            self.log.lock().unwrap().mark_pasted_count += 1;
        }
        fn untouched_since_paste(&self) -> bool {
            self.untouched.load(std::sync::atomic::Ordering::Relaxed)
        }
        fn list_mics(&self) -> Vec<String> {
            vec!["Test Mic".into()]
        }
        fn autostart_enabled(&self) -> bool {
            self.autostart.load(std::sync::atomic::Ordering::Relaxed)
        }
        fn set_autostart(&mut self, on: bool) -> Result<(), String> {
            self.autostart
                .store(on, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        }
        fn enqueue_download(
            &mut self,
            pack_id: String,
            lang: String,
            total: u64,
        ) -> Option<DownloadProgress> {
            self.log
                .lock()
                .unwrap()
                .enqueued_downloads
                .push((pack_id.clone(), lang));
            Some(DownloadProgress {
                pack: pack_id,
                done: 0,
                total,
                state: DownloadState::Waiting,
                message: None,
            })
        }
        fn cancel_download(&mut self, pack_id: &str) -> Option<DownloadProgress> {
            Some(DownloadProgress {
                pack: pack_id.into(),
                done: 0,
                total: 100,
                state: DownloadState::Cancelled,
                message: None,
            })
        }
        fn active_downloads(&self) -> Vec<DownloadProgress> {
            Vec::new()
        }
        fn play_sound(&mut self, kind: SoundKind) {
            self.log.lock().unwrap().sounds.push(kind);
        }
        fn emit_state(&mut self, state: AppStateDto) {
            self.log.lock().unwrap().states.push(state);
        }
        fn emit_caption(&mut self, caption: CaptionEventDto) {
            self.log.lock().unwrap().captions.push(caption);
        }
        fn emit_level(&mut self, level: f32) {
            self.log.lock().unwrap().levels.push(level);
        }
        fn emit_shortcut(&mut self, ev: ShortcutEventDto) {
            self.log.lock().unwrap().shortcut_evs.push(ev);
        }
        fn emit_download(&mut self, ev: DownloadEventDto) {
            self.log.lock().unwrap().downloads.push(ev);
        }
        fn update_tray(&mut self, _tray: TrayState, _paused: bool, _has_last_ok: bool) {}
        fn open_tray(&mut self, page: Page) {
            self.log.lock().unwrap().opened.push(page);
        }
        fn shutdown_all(&mut self, _deadline: Instant) {
            self.log.lock().unwrap().shutdown_called = true;
        }
    }

    fn setup_temp_env(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tw-cond-{tag}-{}-{}", std::process::id(), now_ms()));
        let _ = fs::remove_dir_all(&dir);
        let models = dir.join("models");
        let rec = dir.join("recordings");
        fs::create_dir_all(&models).expect("mkdir models");
        fs::create_dir_all(&rec).expect("mkdir rec");
        // Install valid stub base + en-ru-uk pack headers.
        fs::write(models.join("silero_vad.onnx"), vec![1u8; 2048]).expect("vad");
        let mut lid = b"TLID".to_vec();
        lid.resize(64, 0);
        fs::write(models.join("tinylid.bin"), lid).expect("lid");
        let mut en = b"TZF7".to_vec();
        en.resize(64, 0);
        fs::write(models.join("en-ru-uk.tzf"), en).expect("en");
        dir
    }

    fn spawn_test(dir: &Path, preparing: bool) -> (ConductorRuntime, FakeHandles) {
        let settings = Settings::load(dir);
        let history = History::load(dir);
        let (env, handles) = FakeEnv::new();
        let rt = ConductorRuntime::spawn(
            ConductorConfig {
                data_dir: dir.to_path_buf(),
                settings,
                history,
                preparing,
                startup_problem: None,
            },
            env,
        );
        (rt, handles)
    }

    /// An edit that puts `next` in place of whatever is there.
    fn replace(next: SettingsDto) -> Edit {
        Box::new(move |_| Ok(next))
    }

    fn sync(h: &ConductorHandle) -> AppStateDto {
        h.call(|reply| ConductorMsg::GetState { reply }).unwrap()
    }

    #[test]
    fn normal_dictation_updates_last_lang_history_and_marks_pasted() {
        let dir = setup_temp_env("normal");
        let (rt, fx) = spawn_test(&dir, false);
        let h = rt.handle.clone();

        fx.untouched
            .store(true, std::sync::atomic::Ordering::Relaxed);
        *fx.fg.lock().unwrap() = TargetWindow { hwnd: 777, pid: 99 };

        h.send(ConductorMsg::Key(KeyEvent::TalkDown { t: 100 }));
        h.send(ConductorMsg::MicLevel { id: 1, rms: 0.08 });
        // Hold > 350 ms so release finishes dictation.
        h.send(ConductorMsg::Key(KeyEvent::TalkUp { t: 600 }));
        sync(&h);
        // Change foreground AFTER EndMic was carried out to verify target was captured on EndMic.
        *fx.fg.lock().unwrap() = TargetWindow {
            hwnd: 888,
            pid: 100,
        };
        h.send(ConductorMsg::Recognizer(RecOut::Final {
            id: 1,
            text: "Hello world.".into(),
            lang: "en".into(),
            audio: Some("clip1.wav".into()),
            secs: 1.5,
        }));
        h.send(ConductorMsg::Pasted {
            id: 1,
            outcome: PasteOutcome::Landed,
        });

        let state = h.call(|reply| ConductorMsg::GetState { reply }).unwrap();
        assert_eq!(state.settings.inner.last_lang.as_deref(), Some("en"));
        assert_eq!(state.recent.len(), 1);
        assert_eq!(state.recent[0].text, "Hello world.");
        assert!(state.recent[0].has_audio);

        let g = fx.log.lock().unwrap();
        assert!(g.rec_jobs[0].keep_audio);
        assert_eq!(g.delivered.len(), 1);
        assert_eq!(g.delivered[0].2, TargetWindow { hwnd: 777, pid: 99 });
        assert!(g.delivered[0].3.untouched_since_paste);
        assert_eq!(g.mark_pasted_count, 1);
        assert!(!g.levels.is_empty());
        assert!(g.levels[0] > 0.5 && g.levels[0] <= 1.0);
        drop(g);

        h.shutdown_sync();
        rt.join();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_and_late_final_deletes_safe_audio_only() {
        let dir = setup_temp_env("cancel");
        let rec_dir = dir.join("recordings");
        fs::write(rec_dir.join("late.wav"), b"wav").unwrap();
        let outside = dir.join("keep.txt");
        fs::write(&outside, b"keep").unwrap();

        let (rt, fx) = spawn_test(&dir, false);
        let h = rt.handle.clone();

        h.send(ConductorMsg::Key(KeyEvent::TalkDown { t: 100 }));
        h.send(ConductorMsg::Key(KeyEvent::Cancel));
        // Late Final after cancel should trigger Effect::DeleteAudio.
        h.send(ConductorMsg::Recognizer(RecOut::Final {
            id: 1,
            text: "Ignored".into(),
            lang: "en".into(),
            audio: Some("late.wav".into()),
            secs: 1.0,
        }));
        // Unsafe traversal name must NOT delete outside file.
        h.send(ConductorMsg::Recognizer(RecOut::Final {
            id: 99,
            text: "Ignored".into(),
            lang: "en".into(),
            audio: Some("../keep.txt".into()),
            secs: 1.0,
        }));

        let state = h.call(|reply| ConductorMsg::GetState { reply }).unwrap();
        assert!(state.recent.is_empty());
        assert!(!rec_dir.join("late.wav").exists());
        assert!(outside.exists());
        assert!(fx.log.lock().unwrap().rec_aborted.contains(&1));

        h.shutdown_sync();
        rt.join();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_fast_dictations_deliver_in_order_with_distinct_targets() {
        let dir = setup_temp_env("fast2");
        let (rt, fx) = spawn_test(&dir, false);
        let h = rt.handle.clone();

        *fx.fg.lock().unwrap() = TargetWindow { hwnd: 10, pid: 1 };
        h.send(ConductorMsg::Key(KeyEvent::TalkDown { t: 100 }));
        h.send(ConductorMsg::Key(KeyEvent::TalkUp { t: 600 }));
        sync(&h);

        // Second dictation starts while first is still finishing.
        *fx.fg.lock().unwrap() = TargetWindow { hwnd: 20, pid: 2 };
        h.send(ConductorMsg::Key(KeyEvent::TalkDown { t: 700 }));
        h.send(ConductorMsg::Key(KeyEvent::TalkUp { t: 1200 }));
        sync(&h);

        // Even if #2 finishes before #1, Flow delivers #1 then #2.
        h.send(ConductorMsg::Recognizer(RecOut::Final {
            id: 2,
            text: "Second.".into(),
            lang: "en".into(),
            audio: None,
            secs: 0.5,
        }));
        h.send(ConductorMsg::Recognizer(RecOut::Final {
            id: 1,
            text: "First.".into(),
            lang: "en".into(),
            audio: None,
            secs: 0.5,
        }));

        let _ = h.call(|reply| ConductorMsg::GetState { reply }).unwrap();
        let g = fx.log.lock().unwrap();
        assert_eq!(g.mics_started.len(), 2);
        assert_eq!(g.mics_ended, vec![1, 2]);
        assert!(g.mics_aborted.is_empty());
        assert_eq!(g.delivered.len(), 2);
        assert_eq!(g.delivered[0].1, "First.");
        assert_eq!(g.delivered[0].2, TargetWindow { hwnd: 10, pid: 1 });
        assert_eq!(g.delivered[1].1, "Second.");
        assert_eq!(g.delivered[1].2, TargetWindow { hwnd: 20, pid: 2 });
        drop(g);

        h.shutdown_sync();
        rt.join();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn failure_and_retry_empty_then_success_uses_disjoint_retry_id() {
        let dir = setup_temp_env("retry");
        fs::write(dir.join("recordings").join("fail.wav"), b"RIFF0000WAVE").unwrap();

        let (rt, fx) = spawn_test(&dir, false);
        let h = rt.handle.clone();

        h.send(ConductorMsg::Key(KeyEvent::TalkDown { t: 100 }));
        h.send(ConductorMsg::Key(KeyEvent::TalkUp { t: 600 }));
        h.send(ConductorMsg::Recognizer(RecOut::Failed {
            id: 1,
            message: "engine error".into(),
            audio: Some("fail.wav".into()),
            secs: 2.0,
        }));

        let st = h.call(|reply| ConductorMsg::GetState { reply }).unwrap();
        assert_eq!(st.recent.len(), 1);
        assert_eq!(st.recent[0].state, EntryState::Failed);
        let hist_id = st.recent[0].id;

        // First retry: empty result -> stays failed, retrying goes true then false, plain problem shown.
        h.call(|reply| ConductorMsg::RetryEntry { id: hist_id, reply })
            .unwrap()
            .unwrap();
        let st_mid = h.call(|reply| ConductorMsg::GetState { reply }).unwrap();
        assert!(st_mid.recent[0].retrying);

        let retry_job_id_1 = fx.log.lock().unwrap().rec_jobs.last().unwrap().id;
        assert_ne!(retry_job_id_1, 1);
        assert!(retry_job_id_1 >= RETRY_ID_BIT);

        h.send(ConductorMsg::Recognizer(RecOut::RetryDone {
            id: retry_job_id_1,
            result: Ok((String::new(), "en".into(), 2.0)),
        }));
        let st_empty = h.call(|reply| ConductorMsg::GetState { reply }).unwrap();
        assert!(!st_empty.recent[0].retrying);
        assert_eq!(st_empty.recent[0].state, EntryState::Failed);
        assert_eq!(
            st_empty.problem.as_deref(),
            Some("Nothing heard in this recording.")
        );

        // Second retry: succeeds -> mark_retried, problem cleared.
        h.call(|reply| ConductorMsg::RetryEntry { id: hist_id, reply })
            .unwrap()
            .unwrap();
        let retry_job_id_2 = fx.log.lock().unwrap().rec_jobs.last().unwrap().id;
        assert_ne!(retry_job_id_2, retry_job_id_1);

        h.send(ConductorMsg::Recognizer(RecOut::RetryDone {
            id: retry_job_id_2,
            result: Ok(("Recovered words.".into(), "en".into(), 2.0)),
        }));
        let st_ok = h.call(|reply| ConductorMsg::GetState { reply }).unwrap();
        assert!(!st_ok.recent[0].retrying);
        assert_eq!(st_ok.recent[0].state, EntryState::Ok);
        assert_eq!(st_ok.recent[0].text, "Recovered words.");
        assert_eq!(st_ok.problem, None);

        h.shutdown_sync();
        rt.join();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pause_settings_validation_and_quit_while_recording() {
        let dir = setup_temp_env("pause_quit");
        let (rt, fx) = spawn_test(&dir, false);
        let h = rt.handle.clone();

        // Pause disables keys and ignores TalkDown.
        h.send(ConductorMsg::TogglePause);
        h.send(ConductorMsg::Key(KeyEvent::TalkDown { t: 100 }));
        let st_paused = h.call(|reply| ConductorMsg::GetState { reply }).unwrap();
        assert!(st_paused.paused);
        assert!(fx.log.lock().unwrap().mics_started.is_empty());
        assert_eq!(fx.log.lock().unwrap().paused_set, vec![true]);

        // Unpause.
        h.send(ConductorMsg::TogglePause);
        sync(&h);
        assert_eq!(fx.log.lock().unwrap().paused_set, vec![true, false]);

        // Invalid save_settings changes nothing.
        let bad = SettingsDto {
            inner: Settings {
                shortcut: Shortcut {
                    ctrl: true,
                    alt: false,
                    shift: false,
                    win: false,
                    vk: b'C' as u32,
                },
                ..Settings::default()
            },
            autostart: false,
        };
        assert!(
            h.call(|reply| ConductorMsg::ChangeSettings {
                edit: replace(bad),
                reply
            })
            .unwrap()
            .is_err()
        );

        // Removing included pack while English is on is refused.
        assert!(
            h.call(|reply| ConductorMsg::RemovePack {
                pack: "en-ru-uk".into(),
                reply
            })
            .unwrap()
            .is_err()
        );

        // Installing a second pack and switching to it allows removing en-ru-uk unless in use.
        let mut bn = b"TZF7".to_vec();
        bn.resize(64, 0);
        fs::write(dir.join("models").join("bn.tzf"), bn).unwrap();
        let switch_bn = SettingsDto {
            inner: Settings {
                langs_on: vec!["bn".into()],
                ..Settings::default()
            },
            autostart: false,
        };
        h.call(|reply| ConductorMsg::ChangeSettings {
            edit: replace(switch_bn),
            reply,
        })
        .unwrap()
        .unwrap();

        *fx.pack_in_use.lock().unwrap() = Some("en-ru-uk".into());
        assert!(
            h.call(|reply| ConductorMsg::RemovePack {
                pack: "en-ru-uk".into(),
                reply
            })
            .unwrap()
            .is_err()
        );
        *fx.pack_in_use.lock().unwrap() = None;
        h.call(|reply| ConductorMsg::RemovePack {
            pack: "en-ru-uk".into(),
            reply,
        })
        .unwrap()
        .unwrap();
        assert!(!dir.join("models").join("en-ru-uk.tzf").exists());

        // Start a dictation, then quit while recording -> mic aborted, recognizer NOT aborted
        // (so .part journal stays), shutdown_all called.
        h.send(ConductorMsg::Key(KeyEvent::TalkDown { t: 200 }));
        let _ = h.call(|reply| ConductorMsg::GetState { reply }).unwrap();
        h.shutdown_sync();
        rt.join();

        let g = fx.log.lock().unwrap();
        assert!(g.shutdown_called);
        assert_eq!(g.mics_aborted, vec![1]);
        assert!(g.rec_aborted.is_empty());
        drop(g);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dictation_started_while_preparing_is_not_lost() {
        let dir = setup_temp_env("prep");
        let (rt, fx) = spawn_test(&dir, true);
        let h = rt.handle.clone();

        h.send(ConductorMsg::Key(KeyEvent::TalkDown { t: 100 }));
        h.send(ConductorMsg::Key(KeyEvent::TalkUp { t: 600 }));
        // Startup finishes unpacking.
        h.send(ConductorMsg::Prepared(Ok(())));
        h.send(ConductorMsg::Recognizer(RecOut::Final {
            id: 1,
            text: "Not lost.".into(),
            lang: "en".into(),
            audio: None,
            secs: 0.8,
        }));

        let st = h.call(|reply| ConductorMsg::GetState { reply }).unwrap();
        assert!(!st.preparing);
        assert_eq!(st.recent.len(), 1);
        assert_eq!(st.recent[0].text, "Not lost.");
        assert!(fx.log.lock().unwrap().models_ready_called);

        h.shutdown_sync();
        rt.join();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dictation_queued_before_a_failed_unpack_still_reaches_the_recognizer() {
        let dir = setup_temp_env("prep_fail");
        let (rt, fx) = spawn_test(&dir, true);
        let h = rt.handle.clone();
        h.send(ConductorMsg::Key(KeyEvent::TalkDown { t: 100 }));
        h.send(ConductorMsg::Key(KeyEvent::TalkUp { t: 600 }));
        h.send(ConductorMsg::Prepared(Err("No models.".into())));
        assert!(!sync(&h).preparing);
        assert!(fx.log.lock().unwrap().models_ready_called);
        // Its answer, with the recording, ends up in history.
        h.send(ConductorMsg::Recognizer(RecOut::Failed {
            id: 1,
            message: "no model".into(),
            audio: Some("kept.wav".into()),
            secs: 0.5,
        }));
        let st = sync(&h);
        assert_eq!(st.recent.len(), 1);
        assert!(st.recent[0].has_audio);

        h.shutdown_sync();
        rt.join();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shortcut_capture_and_download_finish_update_state() {
        let dir = setup_temp_env("capture_dl");
        let (rt, fx) = spawn_test(&dir, false);
        let h = rt.handle.clone();

        // Refused shortcut emits ok=false, ended=false, message non-empty; settings unchanged.
        let bad_sc = Shortcut {
            ctrl: true,
            alt: false,
            shift: false,
            win: false,
            vk: b'C' as u32,
        };
        h.send(ConductorMsg::Key(KeyEvent::Captured {
            shortcut: bad_sc.clone(),
            check: bad_sc.check(),
        }));
        // Accepted shortcut saves and emits ok=true followed by state.
        let good_sc = Shortcut {
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
            vk: tinywispr_core::settings::vk::F13,
        };
        h.send(ConductorMsg::Key(KeyEvent::Captured {
            shortcut: good_sc.clone(),
            check: good_sc.check(),
        }));
        // One lost press may be chance, two in a row are another app; the next press that arrives clears it.
        h.send(ConductorMsg::Key(KeyEvent::ShortcutMissed));
        assert_eq!(sync(&h).problem, None);
        h.send(ConductorMsg::Key(KeyEvent::ShortcutMissed));
        assert!(
            sync(&h)
                .problem
                .is_some_and(|p| p.contains("Another app is using F13"))
        );
        h.send(ConductorMsg::Key(KeyEvent::TalkDown { t: 100 }));
        assert_eq!(sync(&h).problem, None);
        h.send(ConductorMsg::Key(KeyEvent::Cancel));

        // CaptureEnded emits ended=true, ok=false, label=current ("F13").
        h.send(ConductorMsg::Key(KeyEvent::CaptureEnded));

        let st = h.call(|reply| ConductorMsg::GetState { reply }).unwrap();
        assert_eq!(st.shortcut_label, "F13");
        {
            let g = fx.log.lock().unwrap();
            assert_eq!(g.shortcut_evs.len(), 3);
            assert!(
                !g.shortcut_evs[0].ok
                    && !g.shortcut_evs[0].ended
                    && !g.shortcut_evs[0].message.is_empty()
            );
            assert!(
                g.shortcut_evs[1].ok
                    && !g.shortcut_evs[1].ended
                    && g.shortcut_evs[1].label == "F13"
            );
            assert!(
                !g.shortcut_evs[2].ok
                    && g.shortcut_evs[2].ended
                    && g.shortcut_evs[2].label == "F13"
            );
        }

        // Download completion switches on all wanted languages in that pack.
        let mut pack_bytes = b"TZF7".to_vec();
        pack_bytes.resize(64, 0);
        fs::write(dir.join("models").join("en-es-it-pt.tzf"), pack_bytes).unwrap();
        h.send(ConductorMsg::Download(DownloadUpdate::Finished {
            pack_id: "en-es-it-pt".into(),
            wanted_langs: vec!["es".into(), "it".into()],
            ok: true,
        }));
        let st2 = h.call(|reply| ConductorMsg::GetState { reply }).unwrap();
        assert!(st2.settings.inner.langs_on.contains(&"es".to_string()));
        assert!(st2.settings.inner.langs_on.contains(&"it".to_string()));

        h.shutdown_sync();
        rt.join();
        let _ = fs::remove_dir_all(&dir);
    }

    const DAY: u64 = 86_400_000;

    fn seed(dir: &Path, id: Id, age_days: u64, state: EntryState) {
        let name = format!("{id}.wav");
        fs::write(dir.join("recordings").join(&name), b"RIFF0000WAVE").unwrap();
        History::load(dir)
            .add(
                Entry {
                    id,
                    at_ms: now_ms() - age_days * DAY,
                    text: format!("entry {id}"),
                    lang: "en".into(),
                    secs: 1.0,
                    audio: Some(name),
                    state,
                },
                50,
            )
            .unwrap();
    }

    fn save_days(h: &ConductorHandle, days: u32) {
        h.call(|reply| ConductorMsg::ChangeSettings {
            edit: Box::new(move |mut s| {
                s.inner.keep_history_days = days;
                Ok(s)
            }),
            reply,
        })
        .unwrap()
        .unwrap();
    }

    fn ids(state: &AppStateDto) -> Vec<Id> {
        state.recent.iter().map(|e| e.id).collect()
    }

    #[test]
    fn old_history_goes_at_start_on_a_change_and_hourly_but_not_during_a_retry() {
        let dir = setup_temp_env("purge");
        seed(&dir, 1, 30, EntryState::Failed);
        seed(&dir, 2, 9, EntryState::Ok);
        seed(&dir, 3, 6, EntryState::Ok);
        Settings {
            keep_history_days: 10,
            ..Settings::default()
        }
        .save(&dir)
        .unwrap();

        // Start-up deletes what is over ten days old.
        let (rt, fx) = spawn_test(&dir, false);
        let h = rt.handle.clone();
        assert_eq!(ids(&sync(&h)), [3, 2]);
        assert!(!dir.join("recordings/1.wav").exists());

        // Shortening the time deletes at once.
        save_days(&h, 7);
        assert_eq!(ids(&sync(&h)), [3]);
        assert!(!dir.join("recordings/2.wav").exists());

        // Entry 3 comes of age while running: not before an hour has passed, and never while retried.
        h.call(|reply| ConductorMsg::RetryEntry { id: 3, reply })
            .unwrap()
            .unwrap();
        fx.clock
            .wall
            .fetch_add(2 * DAY, std::sync::atomic::Ordering::SeqCst);
        sync(&h);
        assert_eq!(ids(&sync(&h)), [3]);
        let hour = PURGE_INTERVAL.as_millis() as u64;
        let next_hour = || {
            fx.clock
                .ahead
                .fetch_add(hour, std::sync::atomic::Ordering::SeqCst);
            sync(&h);
        };
        next_hour();
        assert_eq!(ids(&sync(&h)), [3]);
        let job = fx.log.lock().unwrap().rec_jobs.last().unwrap().id;
        h.send(ConductorMsg::Recognizer(RecOut::RetryDone {
            id: job,
            result: Err("no".into()),
        }));
        assert_eq!(ids(&sync(&h)), [3], "not before the next hour");
        next_hour();
        assert!(sync(&h).recent.is_empty());
        assert!(!dir.join("recordings/3.wav").exists());

        h.shutdown_sync();
        rt.join();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_dictation_in_progress_survives_the_clean_up() {
        let dir = setup_temp_env("purge_live");
        seed(&dir, 1, 30, EntryState::Ok);
        let (rt, fx) = spawn_test(&dir, false);
        let h = rt.handle.clone();
        assert_eq!(ids(&sync(&h)), [1], "kept by default");
        h.send(ConductorMsg::Key(KeyEvent::TalkDown { t: 100 }));
        save_days(&h, 7);
        assert!(sync(&h).recent.is_empty());
        h.send(ConductorMsg::Key(KeyEvent::TalkUp { t: 600 }));
        h.send(ConductorMsg::Recognizer(RecOut::Final {
            id: 1,
            text: "Still here.".into(),
            lang: "en".into(),
            audio: None,
            secs: 0.5,
        }));
        assert_eq!(sync(&h).recent[0].text, "Still here.");
        assert!(fx.log.lock().unwrap().mics_aborted.is_empty());
        h.shutdown_sync();
        rt.join();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pipe_requests_change_words_show_the_panel_and_read_history() {
        let dir = setup_temp_env("control");
        seed(&dir, 1, 1, EntryState::Ok);
        let (rt, fx) = spawn_test(&dir, false);
        let h = rt.handle.clone();
        let slot = Mutex::new(Some(h.clone()));
        let ask = |request| answer_control(&slot, request);
        let states = || fx.log.lock().unwrap().states.len();

        let add = Request::WordsAdd {
            name: "Gemini".into(),
            heard: vec!["Jemini".into()],
        };
        assert_eq!(ask(add.clone()), Reply::Done { changed: true });
        // Saved, shown to the window, and used by the next dictation.
        assert_eq!(Settings::load(&dir).names, ["Gemini"]);
        assert_eq!(states(), 1);
        assert_eq!(ask(add), Reply::Done { changed: false });
        assert_eq!(states(), 1);
        h.send(ConductorMsg::Key(KeyEvent::TalkDown { t: 100 }));
        sync(&h);
        let job = fx.log.lock().unwrap().rec_jobs[0].clone();
        assert_eq!(job.names, ["Gemini"]);
        assert_eq!(job.fixes[0].heard, "Jemini");

        let history = Request::History {
            since_ms: None,
            limit: None,
            offset: 0,
        };
        assert!(matches!(
            ask(history),
            Reply::History { entries, more: false } if entries.len() == 1 && entries[0].text == "entry 1"
        ));
        assert_eq!(ask(Request::Show), Reply::Done { changed: false });
        assert_eq!(fx.log.lock().unwrap().opened, [Page::Home]);
        assert_eq!(
            ask(Request::WordsRemove {
                name: "Gemini".into()
            }),
            Reply::Done { changed: true }
        );
        assert!(Settings::load(&dir).names.is_empty());

        // A save that fails changes nothing.
        fs::create_dir_all(dir.join("settings.json.tmp")).unwrap();
        let add = Request::WordsAdd {
            name: "Cole".into(),
            heard: vec![],
        };
        assert!(matches!(ask(add), Reply::Error { .. }));
        assert!(sync(&h).settings.inner.names.is_empty());

        h.shutdown_sync();
        rt.join();
        assert!(matches!(ask(Request::Ping), Reply::Error { .. }));
        let _ = fs::remove_dir_all(&dir);
    }
}
