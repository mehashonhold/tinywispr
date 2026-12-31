//! TinyWispr for Windows: start-up order, wiring, and clean shutdown.
//!
//! `--test-instance` runs without the keyboard hook, the microphone, the clipboard, the Run key and the
//! focus, for checks and measurements on a PC somebody is using. It needs `TINYWISPR_DATA`.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod backend;
mod conductor;
mod downloads;
mod sounds;
mod state;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use tinywispr_core::control::Request;
use tinywispr_core::flow::{Id, Page, SoundKind, TrayState};
use tinywispr_core::history::History;
use tinywispr_core::packs::{
    DownloadProgress, FileSpec, INCLUDED_PACK, catalog, is_valid_unpacked_file,
    verify_and_unpack_gz,
};
use tinywispr_core::recognizer::{self, Cmd as RecCmd, Recognizer};
use tinywispr_core::settings::{Settings, Shortcut};
use tinywispr_core::win::keys::{self, Keys};
use tinywispr_core::win::mic::{self, MicEvent, Recording};
use tinywispr_core::win::paste::{self, PasteOptions, Paster, TargetWindow};
use tinywispr_core::win::pipe::{self, CallError};
use tinywispr_glass::model::{AppStateDto, CaptionEventDto, DownloadEventDto, ShortcutEventDto};
use tinywispr_glass::{Options, Ui, UiHandle};

use crate::backend::{App, Shutdown, Slot, conductor_in};
use crate::conductor::{
    ConductorConfig, ConductorEnv, ConductorMsg, ConductorRuntime, answer_control,
};
use crate::downloads::DownloadManager;

const MISSING_MODELS_MSG: &str = if cfg!(debug_assertions) {
    "Bundled speech models are missing. Run: cargo run -p tinywispr-core --example fetch_included"
} else {
    "The built-in speech model is missing. Install TinyWispr again."
};

/// Buffers recognizer commands while startup unpacking runs so dictations started during
/// `"Getting ready"` are flushed in exact order once models are unpacked.
enum RecPipe {
    Buffering(Vec<RecCmd>),
    Live(mpsc::Sender<RecCmd>),
}

impl RecPipe {
    fn send(&mut self, cmd: RecCmd) {
        match self {
            Self::Buffering(buf) => buf.push(cmd),
            Self::Live(tx) => {
                let _ = tx.send(cmd);
            }
        }
    }

    fn go_live(&mut self, tx: mpsc::Sender<RecCmd>) {
        if let Self::Buffering(buf) = std::mem::replace(self, Self::Live(tx.clone())) {
            for cmd in buf {
                let _ = tx.send(cmd);
            }
        }
    }
}

struct RealEnv {
    ui: UiHandle,
    slot: Slot,
    recognizer: Option<Recognizer>,
    rec_pipe: Arc<Mutex<RecPipe>>,
    keys: Option<Keys>,
    paster: Option<Paster>,
    downloads: DownloadManager,
    recordings: HashMap<Id, Recording>,
    /// Keeps a test instance away from the microphone, the clipboard, the speakers and the Run key.
    test: bool,
}

impl ConductorEnv for RealEnv {
    fn now_ms(&self) -> u64 {
        self.keys.as_ref().map_or(0, Keys::now_ms)
    }

    fn start_mic(&mut self, id: Id, mic_name: Option<String>) {
        if self.test {
            return;
        }
        let pipe = self.rec_pipe.clone();
        let slot = self.slot.clone();
        let rec = mic::start(
            id,
            mic_name,
            move |cmd| {
                pipe.lock().unwrap_or_else(|e| e.into_inner()).send(cmd);
            },
            move |ev| {
                let msg = match ev {
                    MicEvent::Level(rms) => ConductorMsg::MicLevel { id, rms },
                    MicEvent::MicSilent { id } => ConductorMsg::MicSilent { id },
                    MicEvent::MicSound { id } => ConductorMsg::MicSound { id },
                    MicEvent::MicFailed { id, message } => ConductorMsg::MicFailed { id, message },
                };
                if let Some(h) = conductor_in(&slot) {
                    h.send(msg);
                }
            },
        );
        self.recordings.insert(id, rec);
    }
    fn end_mic(&mut self, id: Id) {
        if let Some(rec) = self.recordings.get(&id) {
            rec.end();
        }
    }

    fn abort_mic(&mut self, id: Id) {
        if let Some(rec) = self.recordings.remove(&id) {
            rec.abort();
        }
    }

    fn release_mic(&mut self, id: Id) {
        self.recordings.remove(&id);
    }

    fn send_recognizer(&mut self, cmd: RecCmd) {
        self.rec_pipe
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(cmd);
    }

    fn abort_recognizer(&mut self, id: Id) {
        let mut pipe = self.rec_pipe.lock().unwrap_or_else(|e| e.into_inner());
        if let RecPipe::Buffering(ref mut buf) = *pipe {
            buf.retain(|c| match c {
                RecCmd::Begin(j) => j.id != id,
                RecCmd::Audio { id: cid, .. }
                | RecCmd::End { id: cid }
                | RecCmd::Abort { id: cid } => *cid != id,
                _ => true,
            });
            return;
        }
        drop(pipe);
        if let Some(ref rec) = self.recognizer {
            rec.abort(id);
        }
    }

    fn is_pack_in_use(&self, pack_id: &str) -> bool {
        self.recognizer
            .as_ref()
            .is_some_and(|r| r.is_pack_in_use(pack_id))
    }

    fn mark_models_ready(&mut self) {
        if let Some(ref rec) = self.recognizer {
            self.rec_pipe
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .go_live(rec.sender());
        }
    }

    fn foreground_window(&self) -> TargetWindow {
        paste::foreground_window()
    }

    fn deliver_paste(&mut self, id: Id, text: String, target: TargetWindow, opts: PasteOptions) {
        // Clean up finished recording handle once its dictation is delivering.
        self.recordings.remove(&id);
        let slot = self.slot.clone();
        if let Some(ref paster) = self.paster {
            paster.deliver(text, target, opts, move |outcome| {
                if let Some(h) = conductor_in(&slot) {
                    h.send(ConductorMsg::Pasted { id, outcome });
                }
            });
        }
    }

    fn copy_last_text(&mut self, text: String) {
        let Some(copier) = self.paster.as_ref().map(Paster::copy_handle) else {
            return;
        };
        let slot = self.slot.clone();
        let _ = thread::Builder::new()
            .name("tinywispr-copy-last".into())
            .spawn(move || {
                let ok = copier.copy(text).is_ok();
                if let Some(h) = conductor_in(&slot) {
                    h.send(ConductorMsg::LastCopyDone { ok });
                }
            });
    }
    fn set_shortcut(&mut self, shortcut: Shortcut) {
        if let Some(ref k) = self.keys {
            k.set_shortcut(shortcut);
        }
    }

    fn set_cancel_active(&mut self, active: bool) {
        if let Some(ref k) = self.keys {
            k.set_cancel_active(active);
        }
    }

    fn set_paused(&mut self, paused: bool) {
        if let Some(ref k) = self.keys {
            k.set_paused(paused);
        }
    }

    fn set_capture(&mut self, on: bool) {
        if let Some(ref k) = self.keys {
            k.capture(on);
        }
    }

    fn mark_pasted(&mut self) {
        if let Some(ref k) = self.keys {
            k.mark_pasted();
        }
    }

    fn untouched_since_paste(&self) -> bool {
        self.keys.as_ref().is_some_and(Keys::untouched_since_paste)
    }

    fn list_mics(&self) -> Vec<String> {
        mic::devices()
    }

    fn autostart_enabled(&self) -> bool {
        !self.test && autostart::enabled()
    }

    fn set_autostart(&mut self, on: bool) -> Result<(), String> {
        if self.test {
            return Ok(());
        }
        autostart::set(on)
    }

    fn enqueue_download(
        &mut self,
        pack_id: String,
        lang: String,
        total: u64,
    ) -> Option<DownloadProgress> {
        self.downloads.enqueue(pack_id, lang, total)
    }

    fn cancel_download(&mut self, pack_id: &str) -> Option<DownloadProgress> {
        self.downloads.cancel(pack_id)
    }

    fn active_downloads(&self) -> Vec<DownloadProgress> {
        self.downloads.active_progress()
    }

    fn play_sound(&mut self, kind: SoundKind) {
        if !self.test {
            sounds::play(kind);
        }
    }

    fn emit_state(&mut self, state: AppStateDto) {
        self.ui.set_state(state);
    }

    fn emit_caption(&mut self, caption: CaptionEventDto) {
        self.ui.set_caption(caption);
    }

    fn emit_level(&mut self, level: f32) {
        self.ui.set_level(level);
    }

    fn emit_shortcut(&mut self, ev: ShortcutEventDto) {
        self.ui.set_shortcut(ev);
    }

    fn emit_download(&mut self, ev: DownloadEventDto) {
        self.ui.set_download(ev);
    }

    fn update_tray(&mut self, tray: TrayState, paused: bool, has_last_ok: bool) {
        self.ui.set_tray(tray, paused, has_last_ok);
    }

    fn open_tray(&mut self, page: Page) {
        self.ui.show(None, page);
    }

    fn shutdown_all(&mut self, deadline: Instant) {
        // Abort all remaining mic handles (does not send Cmd::Abort to recognizer).
        for (_, rec) in self.recordings.drain() {
            rec.abort();
        }
        // Cancel downloads (keeps .gz.part files).
        self.downloads.shutdown(deadline);

        // Shut down recognizer (Cmd::Quit keeps .part journal), paster (restores clipboard),
        // and keys (removes hooks) in parallel under the shared 3 s deadline so nothing hangs.
        let rec = self.recognizer.take();
        let paster = self.paster.take();
        let keys = self.keys.take();

        let h_rec = rec.map(|r| thread::spawn(move || r.shutdown()));
        let h_paste = paster.map(|p| thread::spawn(move || p.shutdown()));
        let h_keys = keys.map(|k| thread::spawn(move || k.shutdown()));

        for h in [h_keys, h_paste, h_rec].into_iter().flatten() {
            while !h.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(15));
            }
            if h.is_finished() {
                let _ = h.join();
            } else {
                tinywispr_core::log_warn("shutdown timed out waiting for a worker thread");
            }
        }
    }
}

/// Locate the directory holding the bundled `.gz` model archives (`resources/models/`).
fn find_bundled_models_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("resources").join("models"));
    }
    #[cfg(debug_assertions)]
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("models"),
    );

    candidates
        .into_iter()
        .find(|dir| dir.join("silero_vad.onnx.gz").is_file())
}

/// Compute which bundled archives must be unpacked at startup.
/// Base files are always ensured; `en-ru-uk` is skipped if the user removed it and another pack is installed
/// with none of `en-ru-uk`'s languages switched on (item 15).
fn startup_files_to_unpack(models_dir: &Path, settings: &Settings) -> Vec<FileSpec> {
    let cat = catalog();
    let mut needed = Vec::new();

    for base in &cat.base {
        if !is_valid_unpacked_file(&models_dir.join(&base.file)) {
            needed.push(base.as_spec());
        }
    }

    if let Some(en_pack) = cat.pack(INCLUDED_PACK)
        && !is_valid_unpacked_file(&models_dir.join(&en_pack.file))
    {
        let any_installed = !cat.installed_packs(models_dir).is_empty();
        let wants_en_pack = settings.langs_on.iter().any(|code| {
            en_pack.langs.iter().any(|l| l.eq_ignore_ascii_case(code))
                && cat.pack_for(models_dir, code).is_none()
        });
        if !any_installed || wants_en_pack {
            needed.push(en_pack.as_spec());
        }
    }

    needed
}

fn unpack_list(
    resources_dir: Option<&Path>,
    models_dir: &Path,
    specs: &[FileSpec],
) -> Result<(), String> {
    let Some(res_dir) = resources_dir else {
        return Err(MISSING_MODELS_MSG.to_string());
    };
    if let Err(e) = std::fs::create_dir_all(models_dir) {
        tinywispr_core::log_error(&format!("create models dir: {e}"));
        return Err("Could not prepare the speech models folder.".into());
    }
    for spec in specs {
        let gz_path = res_dir.join(format!("{}.gz", spec.file));
        if !gz_path.is_file() {
            return Err(MISSING_MODELS_MSG.to_string());
        }
        let dest = models_dir.join(&spec.file);
        if let Err(e) = verify_and_unpack_gz(&gz_path, spec, &dest) {
            tinywispr_core::log_error(&format!("unpack {}: {e}", spec.file));
            return Err("Could not unpack the built-in speech model.".into());
        }
    }
    Ok(())
}

fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread_name = thread::current().name().unwrap_or("unnamed").to_string();
        let loc = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "unknown".into());
        let msg = tinywispr_core::panic_message(info.payload());
        tinywispr_core::log_error(&format!("thread '{thread_name}' panicked at {loc}: {msg}"));
        prev(info);
    }));
}

/// Serve the control pipe, which also keeps a second copy from running. `None`: run without it.
/// Ends the process if another TinyWispr has it, after asking that one to open its panel.
fn serve_or_hand_over(data_dir: &Path, slot: &Slot) -> Option<pipe::Server> {
    for _ in 0..20 {
        let slot = slot.clone();
        match pipe::serve(data_dir, move |request| answer_control(&slot, request)) {
            Ok(server) => return Some(server),
            Err(serve) => match pipe::call(data_dir, &Request::Show) {
                Ok(_) => std::process::exit(0),
                Err(CallError::Failed(why)) => {
                    tinywispr_core::log_warn(&format!("second start: {why}"));
                    std::process::exit(0);
                }
                // The one that had it is just closing.
                Err(CallError::NotRunning) => {
                    tinywispr_core::log_warn(&format!("control pipe: {serve}"));
                    thread::sleep(Duration::from_millis(100));
                }
            },
        }
    }
    None
}

fn main() {
    install_panic_hook();
    let test = std::env::args().any(|a| a == "--test-instance");
    // A test instance must never open the real data folder.
    if test && std::env::var_os("TINYWISPR_DATA").is_none() {
        std::process::exit(2);
    }

    // Data dir, settings, first-run detection, and history recovery (section 9).
    let data_dir = tinywispr_core::data_dir();
    let models_dir = data_dir.join("models");
    let recordings_dir = data_dir.join("recordings");

    // Shared slot filled right after the conductor starts so callbacks route to it.
    let slot: Slot = Arc::new(Mutex::new(None));

    // Before the settings are read: the command line must not edit them behind our back.
    let server = serve_or_hand_over(&data_dir, &slot);

    let is_first_run = !Settings::file_path(&data_dir).exists();
    let settings = Settings::load(&data_dir);
    if is_first_run && let Err(e) = settings.save(&data_dir) {
        tinywispr_core::log_warn(&format!("save initial settings: {e}"));
    }

    let mut history = History::load(&data_dir);
    if let Err(e) = history.recover_orphans() {
        tinywispr_core::log_warn(&format!("recover_orphans: {e}"));
    }

    let to_unpack = startup_files_to_unpack(&models_dir, &settings);
    let preparing = !to_unpack.is_empty();
    let resources_dir = find_bundled_models_dir();

    // Recognizer, paster, keys, downloads.
    let slot_rec = slot.clone();
    let recognizer = recognizer::spawn(models_dir.clone(), recordings_dir, move |out| {
        if let Some(h) = conductor_in(&slot_rec) {
            h.send(ConductorMsg::Recognizer(out));
        }
    });

    let rec_pipe = Arc::new(Mutex::new(if preparing {
        RecPipe::Buffering(Vec::new())
    } else {
        RecPipe::Live(recognizer.sender())
    }));

    let paster = (!test).then(Paster::spawn);
    let copier = paster.as_ref().map(Paster::copy_handle);

    let keys = (!test).then(|| {
        let slot_keys = slot.clone();
        keys::spawn(settings.shortcut.clone(), move |ev| {
            if let Some(h) = conductor_in(&slot_keys) {
                h.send(ConductorMsg::Key(ev));
            }
        })
    });

    let slot_dl = slot.clone();
    let downloads = DownloadManager::spawn(models_dir.clone(), resources_dir.clone(), move |upd| {
        if let Some(h) = conductor_in(&slot_dl) {
            h.send(ConductorMsg::Download(upd));
        }
    });

    // The window and its tray icon, then the conductor.
    let shutdown = Arc::new(Shutdown::new(slot.clone()));
    let ui_slot = Arc::new(OnceLock::new());
    let runtime = Arc::new(Mutex::new(None));
    let app = Arc::new(App {
        slot: slot.clone(),
        copier,
        ui: ui_slot.clone(),
        shutdown: shutdown.clone(),
    });

    let runtime_slot = runtime.clone();
    let ready = Box::new(move |ui: UiHandle| {
        let _ = ui_slot.set(ui.clone());
        let env = RealEnv {
            ui: ui.clone(),
            slot: slot.clone(),
            recognizer: Some(recognizer),
            rec_pipe,
            keys,
            paster,
            downloads,
            recordings: HashMap::new(),
            test,
        };
        let conductor = ConductorRuntime::spawn(
            ConductorConfig {
                data_dir,
                settings,
                history,
                preparing,
                startup_problem: None,
            },
            env,
        );
        let handle = conductor.handle.clone();
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle.clone());
        *runtime_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(conductor);

        // Unpack missing included models on a background thread (never blocks conductor/UI).
        if preparing {
            let cond = handle.clone();
            let _ = thread::Builder::new()
                .name("tinywispr-unpack".into())
                .spawn(move || {
                    let res = unpack_list(resources_dir.as_deref(), &models_dir, &to_unpack);
                    cond.send(ConductorMsg::Prepared(res));
                });
        }

        // On first run, open the window on Home once.
        if is_first_run || test {
            ui.show(None, Page::Home);
            handle.send(ConductorMsg::TrayShown);
        }
    });

    let options = Options {
        ready,
        quiet: test,
        ..Default::default()
    };
    if let Err(e) = Ui::run(app, options) {
        tinywispr_core::log_error(&format!("window: 0x{:08X}", e.code().0));
    }
    shutdown.run_once();
    drop(server);
    drop(runtime.lock().unwrap_or_else(|e| e.into_inner()).take());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_unpack_skips_removed_included_pack_when_another_pack_is_installed() {
        let dir = std::env::temp_dir().join(format!("tw-unpack-rule-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Install base files + Bengali pack only; English is off and removed.
        std::fs::write(dir.join("silero_vad.onnx"), vec![1u8; 2048]).unwrap();
        let mut lid = b"TLID".to_vec();
        lid.resize(64, 0);
        std::fs::write(dir.join("tinylid.bin"), lid).unwrap();
        let mut par = b"TPAR".to_vec();
        par.resize(64, 0);
        std::fs::write(dir.join("tinypar.tpar"), par).unwrap();
        let mut bn = b"TZF7".to_vec();
        bn.resize(64, 0);
        std::fs::write(dir.join("bn.tzf"), bn).unwrap();

        let settings_bn = Settings {
            langs_on: vec!["bn".into()],
            ..Settings::default()
        };
        assert!(startup_files_to_unpack(&dir, &settings_bn).is_empty());

        // If English is requested again, en-ru-uk IS scheduled for unpack.
        let settings_en = Settings {
            langs_on: vec!["en".into()],
            ..Settings::default()
        };
        let list = startup_files_to_unpack(&dir, &settings_en);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].file, "en-ru-uk.tzf");

        // If nothing else is installed, en-ru-uk IS scheduled for unpack.
        let _ = std::fs::remove_file(dir.join("bn.tzf"));
        let list_empty = startup_files_to_unpack(&dir, &settings_bn);
        assert_eq!(list_empty.len(), 1);
        assert_eq!(list_empty[0].file, "en-ru-uk.tzf");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
