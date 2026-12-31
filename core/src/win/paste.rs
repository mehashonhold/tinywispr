//! Clipboard-backed text delivery with delayed rendering and clipboard restoration (section 8).
//!
//! One background thread owns a hidden message-only window (`HWND_MESSAGE`). Deliveries are
//! queued in order and never block the caller.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, FALSE, GetLastError, GlobalFree, HANDLE, HGLOBAL, HWND,
    LPARAM, LRESULT, WPARAM,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, GetClipboardOwner,
    GetOpenClipboardWindow, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows_sys::Win32::System::Ole::{
    CF_BITMAP, CF_DSPBITMAP, CF_DSPENHMETAFILE, CF_DSPMETAFILEPICT, CF_ENHMETAFILE, CF_GDIOBJFIRST,
    CF_GDIOBJLAST, CF_METAFILEPICT, CF_OWNERDISPLAY, CF_PALETTE, CF_PRIVATEFIRST, CF_PRIVATELAST,
    CF_UNICODETEXT,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MapVirtualKeyW, SendInput,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
    GetForegroundWindow, GetWindowLongPtrW, GetWindowThreadProcessId, HWND_MESSAGE, MSG,
    MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, PostMessageW, QS_ALLINPUT,
    RegisterClassExW, SetWindowLongPtrW, TranslateMessage, UnregisterClassW, WM_DESTROYCLIPBOARD,
    WM_RENDERALLFORMATS, WM_RENDERFORMAT, WM_USER, WNDCLASSEXW,
};

use crate::flow::{CopyReason, PasteOutcome};
use crate::settings::vk;
use crate::text::prepend_space_if_needed;
use crate::win::OUR_EXTRA_INFO;

const WM_WAKE: u32 = WM_USER + 1;
const MAX_SAVE_BYTES: usize = 32 * 1024 * 1024;
const CONSECUTIVE_WINDOW: Duration = Duration::from_secs(120);
const MODIFIER_WAIT_LIMIT: Duration = Duration::from_millis(400);
const MONITOR_SETTLE: Duration = Duration::from_millis(25);
const READ_TIMEOUT: Duration = Duration::from_millis(2500);
const RESTORE_AFTER_TARGET_READ: Duration = Duration::from_millis(500);
const RESTORE_AFTER_OTHER_READ: Duration = Duration::from_millis(1500);
const OPEN_CLIPBOARD_TRIES: usize = 10;
const OPEN_CLIPBOARD_WAIT: Duration = Duration::from_millis(30);
/// Brief gap between back-to-back pastes so the target applies the first before seeing the next.
const INTER_PASTE_GAP: Duration = Duration::from_millis(40);

const VK_CONTROL: u16 = 0x11;
const VK_V: u16 = 0x56;

/// Snapshot of the target foreground window captured when the talk key was released.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TargetWindow {
    pub hwnd: isize,
    pub pid: u32,
}

/// Capture the current foreground window handle and owning process id.
pub fn foreground_window() -> TargetWindow {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return TargetWindow::default();
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        TargetWindow {
            hwnd: hwnd as isize,
            pid,
        }
    }
}

/// Options controlling one text delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PasteOptions {
    /// Save the user's previous clipboard and restore it after the paste lands.
    pub restore_clipboard: bool,
    /// True if the user neither typed nor clicked nor changed focus since the last paste.
    pub untouched_since_paste: bool,
}

impl Default for PasteOptions {
    fn default() -> Self {
        Self {
            restore_clipboard: true,
            untouched_since_paste: false,
        }
    }
}

enum Work {
    Deliver {
        text: String,
        target: TargetWindow,
        opts: PasteOptions,
        done: Box<dyn FnOnce(PasteOutcome) + Send + 'static>,
    },
    Copy {
        text: String,
        reply: mpsc::Sender<Result<(), String>>,
    },
    Shutdown,
}

struct SharedQueue {
    items: Mutex<VecDeque<Work>>,
    /// Owner HWND stored as isize once the worker window is created, 0 before/after.
    hwnd: Mutex<isize>,
}

impl SharedQueue {
    fn push_and_wake(&self, work: Work) {
        {
            let mut q = self.items.lock().unwrap_or_else(|e| e.into_inner());
            q.push_back(work);
        }
        let raw = *self.hwnd.lock().unwrap_or_else(|e| e.into_inner());
        if raw != 0 {
            unsafe {
                PostMessageW(raw as HWND, WM_WAKE, 0, 0);
            }
        }
    }

    fn pop(&self) -> Option<Work> {
        let mut q = self.items.lock().unwrap_or_else(|e| e.into_inner());
        q.pop_front()
    }

    fn has_pending(&self) -> bool {
        let q = self.items.lock().unwrap_or_else(|e| e.into_inner());
        !q.is_empty()
    }
}

/// Cloneable handle for plain clipboard copies from another thread (e.g. an IPC command)
/// without borrowing or blocking the thread that owns [`Paster`].
#[derive(Clone)]
pub struct CopyHandle {
    shared: Arc<SharedQueue>,
}

impl CopyHandle {
    /// Place `text` on the clipboard as a normal plain copy (not excluded from history/cloud),
    /// cancelling any pending restore from an earlier dictation.
    pub fn copy(&self, text: String) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        self.shared.push_and_wake(Work::Copy { text, reply: tx });
        rx.recv_timeout(Duration::from_secs(5))
            .map_err(|_| "Clipboard worker did not respond.".to_string())?
    }
}

/// Background clipboard and paste worker.
pub struct Paster {
    shared: Arc<SharedQueue>,
    worker: Option<JoinHandle<()>>,
}

impl Paster {
    /// Spawn the background paste thread and wait briefly for its message window to be ready.
    pub fn spawn() -> Self {
        let shared = Arc::new(SharedQueue {
            items: Mutex::new(VecDeque::new()),
            hwnd: Mutex::new(0),
        });
        let (ready_tx, ready_rx) = mpsc::channel();
        let shared_w = shared.clone();

        let worker = thread::Builder::new()
            .name("tinywispr-paste".into())
            .spawn(move || {
                run_worker(shared_w, ready_tx);
            })
            .ok();

        let _ = ready_rx.recv_timeout(Duration::from_secs(2));
        Self { shared, worker }
    }

    /// Return a lightweight handle for copying from another thread.
    pub fn copy_handle(&self) -> CopyHandle {
        CopyHandle {
            shared: self.shared.clone(),
        }
    }

    /// Queue a text delivery without blocking the caller.
    /// `done` is invoked on the paste worker thread with no locks held.
    pub fn deliver(
        &self,
        text: String,
        target: TargetWindow,
        opts: PasteOptions,
        done: impl FnOnce(PasteOutcome) + Send + 'static,
    ) {
        self.shared.push_and_wake(Work::Deliver {
            text,
            target,
            opts,
            done: Box::new(done),
        });
    }

    /// Place `text` on the clipboard as a normal plain copy (not excluded from history/cloud),
    /// cancelling any pending restore from an earlier dictation.
    pub fn copy(&self, text: String) -> Result<(), String> {
        self.copy_handle().copy(text)
    }

    /// Shut down the worker cleanly, restoring any pending clipboard backup first.
    pub fn shutdown(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.shared.push_and_wake(Work::Shutdown);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Paster {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

#[derive(Clone)]
struct SavedClipboard {
    formats: Vec<(u32, Vec<u8>)>,
}

enum SaveResult {
    Saved(SavedClipboard),
    TooLarge,
    Busy,
}

struct ExclusionFormats {
    exclude_monitor: u32,
    can_history: u32,
    can_cloud: u32,
}

impl ExclusionFormats {
    fn register() -> Self {
        unsafe {
            Self {
                exclude_monitor: RegisterClipboardFormatW(
                    wide("ExcludeClipboardContentFromMonitorProcessing").as_ptr(),
                ),
                can_history: RegisterClipboardFormatW(
                    wide("CanIncludeInClipboardHistory").as_ptr(),
                ),
                can_cloud: RegisterClipboardFormatW(wide("CanUploadToCloudClipboard").as_ptr()),
            }
        }
    }

    fn is_exclusion(&self, fmt: u32) -> bool {
        fmt != 0
            && (fmt == self.exclude_monitor || fmt == self.can_history || fmt == self.can_cloud)
    }

    unsafe fn apply(&self) {
        unsafe {
            if self.exclude_monitor != 0 {
                set_clipboard_bytes(self.exclude_monitor, &0u32.to_ne_bytes());
            }
            if self.can_history != 0 {
                set_clipboard_bytes(self.can_history, &0u32.to_ne_bytes());
            }
            if self.can_cloud != 0 {
                set_clipboard_bytes(self.can_cloud, &0u32.to_ne_bytes());
            }
        }
    }
}

#[derive(Clone, Copy)]
struct RenderHit {
    at: Instant,
    opener_pid: u32,
}

struct OwnerState {
    /// Text for the currently active delayed-render clipboard entry.
    active_text: Option<String>,
    /// False before Ctrl+V is sent so eager third-party clipboard monitors cannot prematurely
    /// materialize and consume the delayed-render slot.
    allow_render: bool,
    /// True while our own code is calling `EmptyClipboard()`, masking self-`WM_DESTROYCLIPBOARD`.
    ignoring_destroy: bool,
    /// Set when another process takes ownership of the clipboard.
    stolen: bool,
    /// Post-`Ctrl+V` render requests for the active delivery.
    renders: Vec<RenderHit>,
}

impl OwnerState {
    fn new() -> Self {
        Self {
            active_text: None,
            allow_render: false,
            ignoring_destroy: false,
            stolen: false,
            renders: Vec::new(),
        }
    }
}

unsafe extern "system" fn owner_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut OwnerState;
        if !ptr.is_null() {
            let st = &mut *ptr;
            match msg {
                WM_RENDERFORMAT => {
                    if wparam as u32 == CF_UNICODETEXT as u32 && st.allow_render {
                        let opener = GetOpenClipboardWindow();
                        let mut opener_pid = 0u32;
                        if !opener.is_null() {
                            GetWindowThreadProcessId(opener, &mut opener_pid);
                        }
                        if let Some(ref text) = st.active_text {
                            set_clipboard_bytes(CF_UNICODETEXT as u32, &utf16_bytes(text));
                            st.renders.push(RenderHit {
                                at: Instant::now(),
                                opener_pid,
                            });
                        }
                    }
                    return 0;
                }
                WM_RENDERALLFORMATS => {
                    if let Some(ref text) = st.active_text
                        && OpenClipboard(hwnd) != FALSE
                    {
                        set_clipboard_bytes(CF_UNICODETEXT as u32, &utf16_bytes(text));
                        CloseClipboard();
                    }
                    return 0;
                }
                WM_DESTROYCLIPBOARD => {
                    if !st.ignoring_destroy {
                        st.stolen = true;
                        st.active_text = None;
                        st.allow_render = false;
                    }
                    return 0;
                }
                _ => {}
            }
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

struct PendingRestore {
    deadline: Instant,
    saved: SavedClipboard,
    /// When the last paste was read, used to keep a small gap before a back-to-back paste.
    last_read_at: Instant,
    target_pid: u32,
    /// Number of renders already accounted for in `deadline`.
    seen_renders: usize,
}

struct WorkerCtx {
    hwnd: HWND,
    excl: ExclusionFormats,
    self_elevated: bool,
    state: Box<OwnerState>,
    pending_restore: Option<PendingRestore>,
    last_paste: Option<(isize, Instant)>,
}

impl WorkerCtx {
    fn still_owns_clipboard(&self) -> bool {
        !self.state.stolen && unsafe { GetClipboardOwner() == self.hwnd }
    }

    fn cancel_pending_restore(&mut self) {
        self.pending_restore = None;
    }

    fn restore_now_if_owned(&mut self) {
        let Some(pending) = self.pending_restore.take() else {
            return;
        };
        if !self.still_owns_clipboard() {
            return;
        }
        if !open_clipboard_retry(self.hwnd) {
            return;
        }
        self.state.ignoring_destroy = true;
        unsafe {
            EmptyClipboard();
            if !pending.saved.formats.is_empty() {
                for (fmt, data) in &pending.saved.formats {
                    set_clipboard_bytes(*fmt, data);
                }
                self.excl.apply();
            }
            CloseClipboard();
        }
        self.state.ignoring_destroy = false;
        self.state.active_text = None;
        self.state.allow_render = false;
        self.state.stolen = false;
    }

    fn place_text_direct(&mut self, text: &str, exclude: bool) -> bool {
        if !open_clipboard_retry(self.hwnd) {
            return false;
        }
        self.state.ignoring_destroy = true;
        let ok = unsafe {
            EmptyClipboard();
            let set = set_clipboard_bytes(CF_UNICODETEXT as u32, &utf16_bytes(text));
            if exclude {
                self.excl.apply();
            }
            CloseClipboard();
            set
        };
        self.state.ignoring_destroy = false;
        self.state.active_text = None;
        self.state.allow_render = false;
        self.state.stolen = false;
        ok
    }

    fn handle_copy(&mut self, text: &str) -> Result<(), String> {
        self.cancel_pending_restore();
        if self.place_text_direct(text, false) {
            Ok(())
        } else {
            Err("The clipboard is busy.".to_string())
        }
    }

    fn handle_deliver(
        &mut self,
        raw_text: String,
        target: TargetWindow,
        opts: PasteOptions,
    ) -> PasteOutcome {
        // Step 1: prepend a space for consecutive untouched pastes into the same window within 2 min.
        let consecutive = target.hwnd != 0
            && opts.untouched_since_paste
            && self
                .last_paste
                .is_some_and(|(h, at)| h == target.hwnd && at.elapsed() < CONSECUTIVE_WINDOW);
        let text = prepend_space_if_needed(&raw_text, consecutive);

        // Step 2: check focus and elevation before disturbing the clipboard.
        let fg = foreground_window();
        if target.pid == 0 || fg.pid != target.pid {
            self.cancel_pending_restore();
            return if self.place_text_direct(&text, true) {
                PasteOutcome::Copied(CopyReason::FocusMoved)
            } else {
                PasteOutcome::Busy
            };
        }
        if !self.self_elevated && fg.pid != 0 && is_process_elevated(fg.pid) {
            self.cancel_pending_restore();
            return if self.place_text_direct(&text, true) {
                PasteOutcome::Copied(CopyReason::Elevated)
            } else {
                PasteOutcome::Busy
            };
        }

        // Preserve any already-saved user clipboard if a restore from an earlier dictation is still
        // pending, so back-to-back dictations neither lose the original clipboard nor save the
        // first dictation's text over it.
        let carry_over_saved = if let Some(pending) = self.pending_restore.take() {
            // Leave a brief gap so the target finishes processing the previous Ctrl+V.
            let rem = INTER_PASTE_GAP.saturating_sub(pending.last_read_at.elapsed());
            if !rem.is_zero() {
                pump_for(rem);
            }
            if self.still_owns_clipboard() {
                Some(pending.saved)
            } else {
                None
            }
        } else {
            None
        };

        // Step 3: save user clipboard if restoring and we don't already hold a backup.
        let saved_for_restore: Option<SavedClipboard> = if !opts.restore_clipboard {
            None
        } else if let Some(existing) = carry_over_saved {
            Some(existing)
        } else {
            match save_clipboard(self.hwnd, &self.excl) {
                SaveResult::Saved(s) => Some(s),
                SaveResult::TooLarge => None,
                SaveResult::Busy => {
                    return PasteOutcome::Busy;
                }
            }
        };

        // Step 4: take ownership with delayed rendering + exclusion formats.
        if !open_clipboard_retry(self.hwnd) {
            // Put back any carried-over backup if we couldn't open for the new paste.
            if let Some(saved) = saved_for_restore {
                self.pending_restore = Some(PendingRestore {
                    deadline: Instant::now() + RESTORE_AFTER_TARGET_READ,
                    saved,
                    last_read_at: Instant::now(),
                    target_pid: fg.pid,
                    seen_renders: 0,
                });
            }
            return PasteOutcome::Busy;
        }

        self.state.ignoring_destroy = true;
        self.state.stolen = false;
        self.state.renders.clear();
        self.state.active_text = Some(text.clone());
        self.state.allow_render = false;
        unsafe {
            EmptyClipboard();
            SetClipboardData(CF_UNICODETEXT as u32, null_mut());
            self.excl.apply();
            CloseClipboard();
        }
        self.state.ignoring_destroy = false;

        // Let eager third-party monitors finish their WM_CLIPBOARDUPDATE peek while allow_render
        // is false so they neither consume the delayed slot nor hold the clipboard lock when
        // Ctrl+V reaches single-try OpenClipboard targets.
        pump_for(MONITOR_SETTLE);

        // Somebody else copied something: that stays, and ours is only in History.
        if !self.still_owns_clipboard() {
            return PasteOutcome::Busy;
        }

        // Step 5: wait up to 400 ms for held modifiers to be released, then release any left.
        wait_and_release_modifiers();

        // Re-check foreground right before sending Ctrl+V in case focus moved during the wait.
        let fg_now = foreground_window();
        if fg_now.pid != target.pid {
            return if self.place_text_direct(&text, true) {
                PasteOutcome::Copied(CopyReason::FocusMoved)
            } else {
                PasteOutcome::Busy
            };
        }

        // Somebody else copied something: that stays, and ours is only in History.
        if !self.still_owns_clipboard() {
            return PasteOutcome::Busy;
        }

        // Arm delayed rendering right before sending Ctrl+V.
        self.state.allow_render = true;
        send_ctrl_v();

        // Step 6 & 7: wait up to 2.5 s for WM_RENDERFORMAT or clipboard theft.
        let send_at = Instant::now();
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        loop {
            while unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) } != FALSE {
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }

            if !self.state.renders.is_empty() {
                let last_hit = self.state.renders[self.state.renders.len() - 1];
                let wait_restore = if last_hit.opener_pid == 0 || last_hit.opener_pid == fg_now.pid
                {
                    RESTORE_AFTER_TARGET_READ
                } else {
                    RESTORE_AFTER_OTHER_READ
                };
                if let Some(saved) = saved_for_restore {
                    self.pending_restore = Some(PendingRestore {
                        deadline: last_hit.at + wait_restore,
                        saved,
                        last_read_at: last_hit.at,
                        target_pid: fg_now.pid,
                        seen_renders: self.state.renders.len(),
                    });
                }
                self.last_paste = Some((target.hwnd, Instant::now()));
                return PasteOutcome::Landed;
            }

            if !self.still_owns_clipboard() {
                // Another app took the clipboard while we waited; never overwrite it.
                return PasteOutcome::Busy;
            }

            let elapsed = send_at.elapsed();
            if elapsed >= READ_TIMEOUT {
                break;
            }
            let wait_ms = (READ_TIMEOUT - elapsed).as_millis().min(u32::MAX as u128) as u32;
            unsafe {
                MsgWaitForMultipleObjects(0, null(), FALSE, wait_ms.max(1), QS_ALLINPUT);
            }
        }

        // Step 7: no read within 2.5 s -> materialize text for real and leave it on clipboard.
        if self.still_owns_clipboard() && self.place_text_direct(&text, true) {
            PasteOutcome::Copied(CopyReason::NotRead)
        } else {
            PasteOutcome::Busy
        }
    }
}

fn run_worker(shared: Arc<SharedQueue>, ready_tx: mpsc::Sender<()>) {
    let hinst = unsafe { GetModuleHandleW(null()) };
    let class_name = wide(&format!(
        "TinyWisprPasteOwner_{}_{}",
        unsafe { GetCurrentProcessId() },
        std::ptr::addr_of!(shared) as usize
    ));
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(owner_wndproc),
        hInstance: hinst,
        lpszClassName: class_name.as_ptr(),
        ..unsafe { std::mem::zeroed() }
    };
    let atom = unsafe { RegisterClassExW(&wc) };
    if atom == 0 {
        crate::log_error("paste: RegisterClassExW failed");
        let _ = ready_tx.send(());
        return;
    }

    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            wide("TinyWisprPaste").as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            hinst,
            null(),
        )
    };
    if hwnd.is_null() {
        crate::log_error("paste: CreateWindowExW failed");
        unsafe { UnregisterClassW(class_name.as_ptr(), hinst) };
        let _ = ready_tx.send(());
        return;
    }

    let mut ctx = WorkerCtx {
        hwnd,
        excl: ExclusionFormats::register(),
        self_elevated: is_current_process_elevated(),
        state: Box::new(OwnerState::new()),
        pending_restore: None,
        last_paste: None,
    };

    let state_ptr: *mut OwnerState = &mut *ctx.state;
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize) };

    {
        let mut h = shared.hwnd.lock().unwrap_or_else(|e| e.into_inner());
        *h = hwnd as isize;
    }
    let _ = ready_tx.send(());

    let mut msg: MSG = unsafe { std::mem::zeroed() };
    'main: loop {
        while unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) } != FALSE {
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        // Extend pending restore deadline if another render arrived while waiting.
        if ctx.pending_restore.is_some() {
            if !ctx.still_owns_clipboard() {
                ctx.pending_restore = None;
            } else if let Some(ref mut pending) = ctx.pending_restore
                && ctx.state.renders.len() > pending.seen_renders
            {
                pending.seen_renders = ctx.state.renders.len();
                let last_hit = ctx.state.renders[ctx.state.renders.len() - 1];
                let wait_restore =
                    if last_hit.opener_pid == 0 || last_hit.opener_pid == pending.target_pid {
                        RESTORE_AFTER_TARGET_READ
                    } else {
                        RESTORE_AFTER_OTHER_READ
                    };
                pending.deadline = last_hit.at + wait_restore;
                pending.last_read_at = last_hit.at;
            }
        }

        // Process queued work before waiting.
        while let Some(work) = shared.pop() {
            match work {
                Work::Deliver {
                    text,
                    target,
                    opts,
                    done,
                } => {
                    let outcome = ctx.handle_deliver(text, target, opts);
                    done(outcome);
                }
                Work::Copy { text, reply } => {
                    let res = ctx.handle_copy(&text);
                    let _ = reply.send(res);
                }
                Work::Shutdown => {
                    // On shutdown with a restore pending, restore first.
                    ctx.restore_now_if_owned();
                    break 'main;
                }
            }
        }

        // Restore if pending timer expired.
        if let Some(ref pending) = ctx.pending_restore
            && Instant::now() >= pending.deadline
        {
            ctx.restore_now_if_owned();
        }

        if shared.has_pending() {
            continue;
        }

        let timeout_ms = match ctx.pending_restore {
            Some(ref pending) => {
                let rem = pending.deadline.saturating_duration_since(Instant::now());
                rem.as_millis().clamp(1, u32::MAX as u128) as u32
            }
            None => 0xFFFF_FFFF, // INFINITE
        };

        unsafe {
            MsgWaitForMultipleObjects(0, null(), FALSE, timeout_ms, QS_ALLINPUT);
        }
    }

    {
        let mut h = shared.hwnd.lock().unwrap_or_else(|e| e.into_inner());
        *h = 0;
    }
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        DestroyWindow(hwnd);
        UnregisterClassW(class_name.as_ptr(), hinst);
    }
}

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn utf16_bytes(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity((text.len() + 1) * 2);
    for u in text.encode_utf16().chain(Some(0)) {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

fn is_gdi_or_unsaveable(fmt: u32) -> bool {
    let f = fmt as u16;
    matches!(
        f,
        CF_BITMAP
            | CF_METAFILEPICT
            | CF_PALETTE
            | CF_ENHMETAFILE
            | CF_OWNERDISPLAY
            | CF_DSPBITMAP
            | CF_DSPMETAFILEPICT
            | CF_DSPENHMETAFILE
    ) || (CF_GDIOBJFIRST..=CF_GDIOBJLAST).contains(&f)
        || (CF_PRIVATEFIRST..=CF_PRIVATELAST).contains(&f)
}

unsafe fn set_clipboard_bytes(fmt: u32, bytes: &[u8]) -> bool {
    unsafe {
        let size = bytes.len().max(1);
        let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, size);
        if hmem.is_null() {
            return false;
        }
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            GlobalFree(hmem);
            return false;
        }
        if !bytes.is_empty() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
        } else {
            *(ptr as *mut u8) = 0;
        }
        GlobalUnlock(hmem);
        if SetClipboardData(fmt, hmem as HANDLE).is_null() {
            GlobalFree(hmem);
            return false;
        }
        true
    }
}

fn open_clipboard_retry(hwnd: HWND) -> bool {
    for i in 0..OPEN_CLIPBOARD_TRIES {
        if unsafe { OpenClipboard(hwnd) } != FALSE {
            return true;
        }
        if i + 1 < OPEN_CLIPBOARD_TRIES {
            pump_for(OPEN_CLIPBOARD_WAIT);
        }
    }
    false
}

fn save_clipboard(owner: HWND, excl: &ExclusionFormats) -> SaveResult {
    if !open_clipboard_retry(owner) {
        return SaveResult::Busy;
    }
    let mut formats = Vec::new();
    let mut total = 0usize;
    let mut too_large = false;
    unsafe {
        let mut fmt = EnumClipboardFormats(0);
        while fmt != 0 {
            if !is_gdi_or_unsaveable(fmt) && !excl.is_exclusion(fmt) {
                let h = GetClipboardData(fmt);
                if !h.is_null() {
                    let size = GlobalSize(h as HGLOBAL);
                    if size > 0 {
                        if total.saturating_add(size) > MAX_SAVE_BYTES {
                            too_large = true;
                            break;
                        }
                        let ptr = GlobalLock(h as HGLOBAL);
                        if !ptr.is_null() {
                            let slice = std::slice::from_raw_parts(ptr as *const u8, size);
                            formats.push((fmt, slice.to_vec()));
                            total += size;
                            GlobalUnlock(h as HGLOBAL);
                        }
                    }
                }
            }
            fmt = EnumClipboardFormats(fmt);
        }
        CloseClipboard();
    }
    if too_large {
        SaveResult::TooLarge
    } else {
        SaveResult::Saved(SavedClipboard { formats })
    }
}

fn pump_for(duration: Duration) {
    let start = Instant::now();
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        while unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) } != FALSE {
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let elapsed = start.elapsed();
        if elapsed >= duration {
            break;
        }
        let rem = (duration - elapsed).as_millis().clamp(1, u32::MAX as u128) as u32;
        unsafe {
            MsgWaitForMultipleObjects(0, null(), FALSE, rem, QS_ALLINPUT);
        }
    }
}

const MODIFIER_VKS: &[u32] = &[
    vk::LCONTROL,
    vk::RCONTROL,
    vk::LALT,
    vk::RALT,
    vk::LSHIFT,
    vk::RSHIFT,
    vk::LWIN,
    vk::RWIN,
];

fn is_extended_vk(code: u32) -> bool {
    matches!(code, vk::RCONTROL | vk::RALT | vk::LWIN | vk::RWIN)
}

fn key_input(code: u16, up: bool, extended: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(code as u32, MAPVK_VK_TO_VSC) } as u16;
    let mut flags = if up { KEYEVENTF_KEYUP } else { 0 };
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: code,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: OUR_EXTRA_INFO,
            },
        },
    }
}

fn any_modifier_down() -> bool {
    MODIFIER_VKS
        .iter()
        .any(|&code| unsafe { GetAsyncKeyState(code as i32) } < 0)
}

fn wait_and_release_modifiers() {
    let start = Instant::now();
    while any_modifier_down() && start.elapsed() < MODIFIER_WAIT_LIMIT {
        pump_for(Duration::from_millis(10));
    }

    let mut releases = Vec::new();
    for &code in MODIFIER_VKS {
        if unsafe { GetAsyncKeyState(code as i32) } < 0 {
            releases.push(key_input(code as u16, true, is_extended_vk(code)));
        }
    }
    if !releases.is_empty() {
        unsafe {
            SendInput(
                releases.len() as u32,
                releases.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            );
        }
    }
}

fn send_ctrl_v() {
    let inputs = [
        key_input(VK_CONTROL, false, false),
        key_input(VK_V, false, false),
        key_input(VK_V, true, false),
        key_input(VK_CONTROL, true, false),
    ];
    unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
    }
}

fn token_is_elevated(hproc: HANDLE) -> Option<bool> {
    unsafe {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(hproc, TOKEN_QUERY, &mut token) == FALSE {
            return if GetLastError() == ERROR_ACCESS_DENIED {
                Some(true)
            } else {
                None
            };
        }
        let mut elev = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elev as *mut TOKEN_ELEVATION as *mut core::ffi::c_void,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        );
        CloseHandle(token);
        if ok != FALSE {
            Some(elev.TokenIsElevated != 0)
        } else {
            None
        }
    }
}

fn is_current_process_elevated() -> bool {
    token_is_elevated(unsafe { GetCurrentProcess() }).unwrap_or(false)
}

fn is_process_elevated(pid: u32) -> bool {
    if pid == unsafe { GetCurrentProcessId() } {
        return is_current_process_elevated();
    }
    unsafe {
        let hproc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
        if hproc.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let res = token_is_elevated(hproc).unwrap_or(false);
        CloseHandle(hproc);
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gdi_and_private_formats_are_skipped_while_memory_formats_are_kept() {
        assert!(is_gdi_or_unsaveable(CF_BITMAP as u32));
        assert!(is_gdi_or_unsaveable(CF_ENHMETAFILE as u32));
        assert!(is_gdi_or_unsaveable(CF_METAFILEPICT as u32));
        assert!(is_gdi_or_unsaveable(CF_PALETTE as u32));
        assert!(is_gdi_or_unsaveable(CF_OWNERDISPLAY as u32));
        assert!(is_gdi_or_unsaveable(CF_GDIOBJFIRST as u32));
        assert!(is_gdi_or_unsaveable(CF_PRIVATEFIRST as u32));
        assert!(!is_gdi_or_unsaveable(CF_UNICODETEXT as u32));
        assert!(!is_gdi_or_unsaveable(0xC001)); // Registered format
    }

    #[test]
    fn utf16_bytes_encodes_with_nul_terminator() {
        let b = utf16_bytes("Hi");
        assert_eq!(b, vec![b'H', 0, b'i', 0, 0, 0]);
        assert_eq!(utf16_bytes(""), vec![0, 0]);
    }

    #[test]
    fn copy_handle_is_send_sync_clone() {
        fn assert_traits<T: Clone + Send + Sync>() {}
        assert_traits::<CopyHandle>();
    }
}
