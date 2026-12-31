//! Single-stream pack download queue on its own background thread (item 15).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tinywispr_core::packs::{
    DownloadProgress, DownloadState, INCLUDED_PACK, catalog, download_pack, verify_and_unpack_gz,
};

/// Notifications sent from the download thread back to the conductor.
#[derive(Clone, Debug)]
pub enum DownloadUpdate {
    Progress(DownloadProgress),
    Finished {
        pack_id: String,
        wanted_langs: Vec<String>,
        ok: bool,
    },
}

struct DownloadTask {
    pack_id: String,
    wanted_langs: Vec<String>,
    total: u64,
    cancel: Arc<AtomicBool>,
}

struct QueueState {
    active: Option<DownloadTask>,
    pending: VecDeque<DownloadTask>,
    latest_progress: Vec<DownloadProgress>,
    shutting_down: bool,
}

pub struct DownloadManager {
    shared: Arc<(Mutex<QueueState>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl DownloadManager {
    pub fn spawn(
        models_dir: PathBuf,
        resources_dir: Option<PathBuf>,
        on_update: impl Fn(DownloadUpdate) + Send + Sync + 'static,
    ) -> Self {
        let shared = Arc::new((
            Mutex::new(QueueState {
                active: None,
                pending: VecDeque::new(),
                latest_progress: Vec::new(),
                shutting_down: false,
            }),
            Condvar::new(),
        ));
        let shared_w = shared.clone();
        let on_update = Arc::new(on_update);

        let worker = thread::Builder::new()
            .name("tinywispr-downloads".into())
            .spawn(move || {
                run_worker(shared_w, models_dir, resources_dir, on_update);
            })
            .ok();

        Self { shared, worker }
    }

    /// Enqueue `pack_id` so `lang_code` is switched on when it finishes.
    /// If `pack_id` is already downloading or queued, just remembers `lang_code`.
    pub fn enqueue(
        &self,
        pack_id: String,
        lang_code: String,
        total: u64,
    ) -> Option<DownloadProgress> {
        let (lock, cvar) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        if st.shutting_down {
            return None;
        }

        if let Some(ref mut active) = st.active
            && active.pack_id == pack_id
        {
            if !active.wanted_langs.iter().any(|c| c == &lang_code) {
                active.wanted_langs.push(lang_code);
            }
            return None;
        }
        if let Some(queued) = st.pending.iter_mut().find(|t| t.pack_id == pack_id) {
            if !queued.wanted_langs.iter().any(|c| c == &lang_code) {
                queued.wanted_langs.push(lang_code);
            }
            return None;
        }

        let already_busy = st.active.is_some() || !st.pending.is_empty();
        st.pending.push_back(DownloadTask {
            pack_id: pack_id.clone(),
            wanted_langs: vec![lang_code],
            total,
            cancel: Arc::new(AtomicBool::new(false)),
        });

        let waiting_ev = if already_busy {
            let p = DownloadProgress {
                pack: pack_id,
                done: 0,
                total,
                state: DownloadState::Waiting,
                message: None,
            };
            upsert_progress(&mut st.latest_progress, p.clone());
            Some(p)
        } else {
            None
        };

        cvar.notify_one();
        waiting_ev
    }

    /// Cancel an active or queued download (leaving any `.gz.part` file intact for resume).
    /// Returns a `Cancelled` progress event immediately if the pack was only queued.
    pub fn cancel(&self, pack_id: &str) -> Option<DownloadProgress> {
        let (lock, _) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());

        if let Some(ref active) = st.active
            && active.pack_id == pack_id
        {
            active.cancel.store(true, Ordering::Relaxed);
            return None;
        }

        if let Some(pos) = st.pending.iter().position(|t| t.pack_id == pack_id) {
            let removed = st.pending.remove(pos)?;
            remove_progress(&mut st.latest_progress, pack_id);
            return Some(DownloadProgress {
                pack: removed.pack_id,
                done: 0,
                total: removed.total,
                state: DownloadState::Cancelled,
                message: None,
            });
        }
        None
    }

    /// Snapshot of currently running or waiting downloads (re-emitted when the tray opens).
    pub fn active_progress(&self) -> Vec<DownloadProgress> {
        let (lock, _) = &*self.shared;
        lock.lock()
            .unwrap_or_else(|e| e.into_inner())
            .latest_progress
            .clone()
    }

    /// Cancel all active/queued downloads (keeping `.part` files) and wait up to `deadline`.
    pub fn shutdown(&mut self, deadline: Instant) {
        {
            let (lock, cvar) = &*self.shared;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            st.shutting_down = true;
            st.pending.clear();
            st.latest_progress.clear();
            if let Some(ref active) = st.active {
                active.cancel.store(true, Ordering::Relaxed);
            }
            cvar.notify_all();
        }

        if let Some(handle) = self.worker.take() {
            while !handle.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }
}

fn upsert_progress(list: &mut Vec<DownloadProgress>, p: DownloadProgress) {
    if matches!(
        p.state,
        DownloadState::Done | DownloadState::Cancelled | DownloadState::Failed
    ) {
        remove_progress(list, &p.pack);
        return;
    }
    if let Some(existing) = list.iter_mut().find(|item| item.pack == p.pack) {
        *existing = p;
    } else {
        list.push(p);
    }
}

fn remove_progress(list: &mut Vec<DownloadProgress>, pack_id: &str) {
    list.retain(|item| item.pack != pack_id);
}

fn run_worker(
    shared: Arc<(Mutex<QueueState>, Condvar)>,
    models_dir: PathBuf,
    resources_dir: Option<PathBuf>,
    on_update: Arc<dyn Fn(DownloadUpdate) + Send + Sync>,
) {
    let (lock, cvar) = &*shared;
    loop {
        let (pack_id, total, cancel) = {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            while st.pending.is_empty() && !st.shutting_down {
                st = cvar.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            if st.shutting_down {
                return;
            }
            let Some(next) = st.pending.pop_front() else {
                continue;
            };
            let id = next.pack_id.clone();
            let total = next.total;
            let cancel = next.cancel.clone();
            st.active = Some(next);
            (id, total, cancel)
        };

        let start_ev = DownloadProgress {
            pack: pack_id.clone(),
            done: 0,
            total,
            state: DownloadState::Running,
            message: None,
        };
        {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            upsert_progress(&mut st.latest_progress, start_ev.clone());
        }
        on_update(DownloadUpdate::Progress(start_ev));

        // If the user removed the bundled English pack earlier and asks for it again,
        // unpack locally from the bundled archive when available instead of re-downloading.
        let mut ok = false;
        let mut handled_locally = false;
        if pack_id == INCLUDED_PACK
            && let Some(ref res_dir) = resources_dir
            && let Some(pack_info) = catalog().pack(INCLUDED_PACK)
        {
            let gz_path = res_dir.join(format!("{}.gz", pack_info.file));
            if gz_path.is_file() {
                let dest = models_dir.join(&pack_info.file);
                if verify_and_unpack_gz(&gz_path, &pack_info.as_spec(), &dest).is_ok() {
                    handled_locally = true;
                    ok = true;
                    let done_ev = DownloadProgress {
                        pack: pack_id.clone(),
                        done: total,
                        total,
                        state: DownloadState::Done,
                        message: None,
                    };
                    {
                        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                        upsert_progress(&mut st.latest_progress, done_ev.clone());
                    }
                    on_update(DownloadUpdate::Progress(done_ev));
                }
            }
        }

        if !handled_locally {
            let shared_prog = shared.clone();
            let cb_prog = on_update.clone();
            let res = download_pack(&pack_id, &models_dir, &cancel, move |mut p| {
                if p.state == DownloadState::Failed
                    && let Some(ref msg) = p.message
                    && looks_like_raw_io_error(msg)
                {
                    tinywispr_core::log_warn(&format!("download {}: {msg}", p.pack));
                    p.message = Some("Could not save the language pack.".into());
                }
                {
                    let (l, _) = &*shared_prog;
                    let mut st = l.lock().unwrap_or_else(|e| e.into_inner());
                    upsert_progress(&mut st.latest_progress, p.clone());
                }
                cb_prog(DownloadUpdate::Progress(p));
            });
            ok = res.is_ok();
        }

        let wanted_langs = {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            remove_progress(&mut st.latest_progress, &pack_id);
            st.active.take().map(|t| t.wanted_langs).unwrap_or_default()
        };

        on_update(DownloadUpdate::Finished {
            pack_id,
            wanted_langs,
            ok,
        });
    }
}

/// Filter out internal I/O errors containing filesystem paths so the UI only shows plain words.
fn looks_like_raw_io_error(msg: &str) -> bool {
    msg.contains(":\\")
        || msg.contains(":/")
        || msg.starts_with("mkdir ")
        || msg.starts_with("open ")
        || msg.starts_with("read ")
        || msg.starts_with("write ")
        || msg.starts_with("rename ")
        || msg.starts_with("flush ")
        || msg.starts_with("create ")
}
