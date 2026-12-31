use crate::{model::*, placement::PhysRect};
use std::sync::{
    Arc,
    mpsc::{Sender, channel},
};
use windows::Win32::{Foundation::*, UI::WindowsAndMessaging::*};

pub type Reply<T = ()> = Result<T, String>;
pub trait Backend: Send + Sync + 'static {
    fn get_state(&self) -> Reply<AppStateDto>;
    /// Apply one change to the settings as they are now, then check and save them.
    fn change_settings(&self, edit: Edit) -> Reply<AppStateDto>;
    fn history(&self, query: String, offset: usize, limit: usize) -> Reply<Vec<EntryDto>>;
    fn copy_entry(&self, id: u64) -> Reply;
    fn delete_entry(&self, id: u64) -> Reply;
    fn retry_entry(&self, id: u64) -> Reply;
    fn clear_history(&self) -> Reply;
    fn get_language(&self, code: String) -> Reply;
    fn cancel_download(&self, pack: String) -> Reply;
    fn remove_pack(&self, pack: String) -> Reply;
    fn capture_shortcut(&self, on: bool) -> Reply;
    fn reset_shortcut(&self) -> Reply<AppStateDto>;
    fn hide_tray(&self) -> Reply;
    fn tray_action(&self, action: TrayAction) -> Reply;
    /// The panel was opened from the tray icon.
    fn panel_shown(&self) -> Reply {
        Ok(())
    }
    /// Windows is shutting down and may end the process as soon as this returns. The only call made on
    /// the window thread; it must finish within 3 seconds.
    fn end_session(&self) {}
}
pub type Edit = Box<dyn FnOnce(SettingsDto) -> Result<SettingsDto, String> + Send>;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    CopyLast,
    TogglePause,
    Quit,
}
/// Which of the three buttons under the panel a page belongs to.
pub(crate) fn tab(page: Page) -> Option<usize> {
    match page {
        Page::Home => None,
        Page::History => Some(0),
        Page::Words => Some(1),
        Page::Settings | Page::Languages => Some(2),
    }
}

pub struct Options {
    pub ready: Box<dyn FnOnce(UiHandle) + Send>,
    pub tray: bool,
    /// For the gallery and test instances: never take the focus, never ask about other applications,
    /// and let the pointer through.
    pub quiet: bool,
    /// Test hook: this many repaints fail.
    pub fail_paints: u32,
    pub scale: Option<f32>,
    pub solid: bool,
    pub reduce_motion: bool,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            ready: Box::new(|_| {}),
            tray: true,
            quiet: false,
            fail_paints: 0,
            scale: None,
            solid: false,
            reduce_motion: false,
        }
    }
}

pub(crate) const WAKE: u32 = WM_APP + 1;
pub(crate) enum Event {
    Collapsed(u64),
    Refresh,
    Accessible(accesskit::Action, u64),
    Caret(u64, isize, crate::caret::Found),
    State(Box<AppStateDto>),
    Caption(CaptionEventDto),
    Level(f32),
    Shortcut(ShortcutEventDto),
    Download(DownloadEventDto),
    Tray(TrayState, bool, bool),
    Show(Option<PhysRect>, Page),
    Hide,
    Quit,
    Front,
    History(u64, Vec<EntryDto>),
    Copied(u64),
    Error(String),
    Done,
}

#[derive(Clone)]
pub struct UiHandle {
    pub(crate) hwnd: isize,
    pub(crate) tx: Sender<Event>,
}
impl UiHandle {
    pub(crate) fn post(&self, e: Event) {
        if self.tx.send(e).is_ok() {
            unsafe {
                let _ = PostMessageW(Some(HWND(self.hwnd as _)), WAKE, WPARAM(0), LPARAM(0));
            }
        }
    }
    pub fn set_state(&self, s: AppStateDto) {
        self.post(Event::State(Box::new(s)))
    }
    pub fn set_caption(&self, c: CaptionEventDto) {
        self.post(Event::Caption(c))
    }
    pub fn set_level(&self, v: f32) {
        if v.is_finite() {
            self.post(Event::Level(v.clamp(0., 1.)))
        }
    }
    pub fn set_shortcut(&self, s: ShortcutEventDto) {
        self.post(Event::Shortcut(s))
    }
    pub fn set_download(&self, d: DownloadEventDto) {
        self.post(Event::Download(d))
    }
    pub fn set_tray(&self, t: TrayState, paused: bool, has_last_ok: bool) {
        self.post(Event::Tray(t, paused, has_last_ok))
    }
    pub fn show(&self, a: Option<PhysRect>, p: Page) {
        self.post(Event::Show(a, p))
    }
    pub fn hide(&self) {
        self.post(Event::Hide)
    }
    pub fn quit(&self) {
        self.post(Event::Quit)
    }
}
type Job = Box<dyn FnOnce(&dyn Backend) -> Reply<Event> + Send>;
pub(crate) struct Worker(Sender<Job>);
impl Worker {
    pub fn new(b: Arc<dyn Backend>, ui: UiHandle) -> std::io::Result<Self> {
        let (tx, rx) = channel::<Job>();
        std::thread::Builder::new()
            .name("glass-commands".into())
            .spawn(move || {
                for job in rx {
                    ui.post(job(&*b).unwrap_or_else(Event::Error))
                }
            })?;
        Ok(Self(tx))
    }
    pub fn run(&self, job: impl FnOnce(&dyn Backend) -> Reply<Event> + Send + 'static) {
        let _ = self.0.send(Box::new(job));
    }
}
