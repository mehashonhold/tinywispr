//! What the window asks for. Every call but [`Backend::end_session`] runs on the window's worker thread,
//! so the window thread itself never waits for the conductor.

use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use tinywispr_core::win::paste::CopyHandle;
use tinywispr_glass::model::{AppStateDto, EntryDto};
use tinywispr_glass::{Backend, Edit, Reply, TrayAction, UiHandle};

use crate::conductor::{ConductorHandle, ConductorMsg};

/// How long a first request waits for the conductor to start.
const START_TIMEOUT: Duration = Duration::from_secs(5);

/// Shared with the input callbacks and the control pipe, which start before the conductor does.
pub type Slot = Arc<Mutex<Option<ConductorHandle>>>;

pub fn conductor_in(slot: &Slot) -> Option<ConductorHandle> {
    slot.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Stops the conductor once. A second caller waits until the first is done: Windows may end the process
/// as soon as it returns.
pub struct Shutdown {
    slot: Slot,
    done: Mutex<bool>,
}

impl Shutdown {
    pub fn new(slot: Slot) -> Self {
        Self {
            slot,
            done: Mutex::new(false),
        }
    }

    pub fn run_once(&self) {
        let mut done = self.done.lock().unwrap_or_else(|e| e.into_inner());
        if !std::mem::replace(&mut *done, true)
            && let Some(conductor) = conductor_in(&self.slot)
        {
            conductor.shutdown_sync();
        }
    }
}

pub struct App {
    pub slot: Slot,
    /// `None` in a test instance, which leaves the clipboard alone.
    pub copier: Option<CopyHandle>,
    pub ui: Arc<OnceLock<UiHandle>>,
    pub shutdown: Arc<Shutdown>,
}

impl App {
    fn conductor(&self) -> Reply<ConductorHandle> {
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            if let Some(h) = conductor_in(&self.slot) {
                return Ok(h);
            }
            if Instant::now() >= deadline {
                return Err("TinyWispr is still starting.".into());
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn send(&self, msg: ConductorMsg) -> Reply {
        self.conductor()?.send(msg);
        Ok(())
    }

    fn call<T>(&self, make: impl FnOnce(std::sync::mpsc::Sender<T>) -> ConductorMsg) -> Reply<T> {
        self.conductor()?.call(make)
    }
}

impl Backend for App {
    fn get_state(&self) -> Reply<AppStateDto> {
        self.call(|reply| ConductorMsg::GetState { reply })
    }

    fn change_settings(&self, edit: Edit) -> Reply<AppStateDto> {
        self.call(|reply| ConductorMsg::ChangeSettings { edit, reply })?
    }

    fn history(&self, query: String, offset: usize, limit: usize) -> Reply<Vec<EntryDto>> {
        self.call(|reply| ConductorMsg::QueryHistory {
            query,
            offset,
            limit,
            reply,
        })
    }

    fn copy_entry(&self, id: u64) -> Reply {
        let text = self.call(|reply| ConductorMsg::GetEntryText { id, reply })??;
        match &self.copier {
            Some(copier) => copier.copy(text),
            None => Ok(()),
        }
    }

    fn delete_entry(&self, id: u64) -> Reply {
        self.call(|reply| ConductorMsg::DeleteEntry { id, reply })?
    }

    fn retry_entry(&self, id: u64) -> Reply {
        self.call(|reply| ConductorMsg::RetryEntry { id, reply })?
    }

    fn clear_history(&self) -> Reply {
        self.call(|reply| ConductorMsg::ClearHistory { reply })?
    }

    fn get_language(&self, code: String) -> Reply {
        self.call(|reply| ConductorMsg::GetLanguage { code, reply })?
    }

    fn cancel_download(&self, pack: String) -> Reply {
        self.call(|reply| ConductorMsg::CancelDownload { pack, reply })?
    }

    fn remove_pack(&self, pack: String) -> Reply {
        self.call(|reply| ConductorMsg::RemovePack { pack, reply })?
    }

    fn capture_shortcut(&self, on: bool) -> Reply {
        self.call(|reply| ConductorMsg::CaptureShortcut { on, reply })?
    }

    fn reset_shortcut(&self) -> Reply<AppStateDto> {
        self.call(|reply| ConductorMsg::ResetShortcut { reply })?
    }

    fn hide_tray(&self) -> Reply {
        self.send(ConductorMsg::TrayBlurred)
    }

    fn panel_shown(&self) -> Reply {
        self.send(ConductorMsg::TrayShown)
    }

    fn tray_action(&self, action: TrayAction) -> Reply {
        match action {
            TrayAction::CopyLast => self.send(ConductorMsg::CopyLast),
            TrayAction::TogglePause => self.send(ConductorMsg::TogglePause),
            TrayAction::Quit => {
                self.shutdown.run_once();
                if let Some(ui) = self.ui.get() {
                    ui.quit();
                }
                Ok(())
            }
        }
    }

    fn end_session(&self) {
        self.shutdown.run_once();
    }
}
