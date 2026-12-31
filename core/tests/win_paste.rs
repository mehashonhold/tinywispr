//! Ignored integration tests for `tinywispr_core::win::paste`.
//!
//! Run with:
//! `cargo test -p tinywispr-core --test win_paste -j3 -- --ignored --test-threads=1`
//!
//! Safety: every test saves and restores the user's real clipboard via a Drop guard,
//! only interacts with a Win32 window created by this process, and verifies foreground PID
//! before delivering.

#![cfg(windows)]

mod common;

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{FALSE, GlobalFree, HANDLE, HGLOBAL, HWND};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, CountClipboardFormats, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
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
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, ES_MULTILINE,
    GetWindowTextLengthW, GetWindowTextW, MSG, PM_REMOVE, PeekMessageW, RegisterClassExW,
    SW_SHOWNORMAL, ShowWindow, TranslateMessage, UnregisterClassW, WNDCLASSEXW, WS_CHILD,
    WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use tinywispr_core::flow::{CopyReason, PasteOutcome};
use tinywispr_core::win::paste::{PasteOptions, Paster, TargetWindow, foreground_window};

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn is_gdi(fmt: u32) -> bool {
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

fn open_clip() -> bool {
    for _ in 0..20 {
        if unsafe { OpenClipboard(null_mut()) } != FALSE {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

unsafe fn put_clip_bytes(fmt: u32, bytes: &[u8]) {
    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1));
        assert!(!hmem.is_null());
        let ptr = GlobalLock(hmem);
        assert!(!ptr.is_null());
        if !bytes.is_empty() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
        } else {
            *(ptr as *mut u8) = 0;
        }
        GlobalUnlock(hmem);
        if SetClipboardData(fmt, hmem as HANDLE).is_null() {
            GlobalFree(hmem);
            panic!("SetClipboardData failed for format {fmt}");
        }
    }
}

fn utf16_bytes(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity((s.len() + 1) * 2);
    for u in s.encode_utf16().chain(Some(0)) {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

fn set_clip_formats(formats: &[(u32, Vec<u8>)]) {
    assert!(open_clip(), "could not open clipboard");
    unsafe {
        EmptyClipboard();
        for (fmt, data) in formats {
            put_clip_bytes(*fmt, data);
        }
        CloseClipboard();
    }
}

fn set_clip_text(s: &str) {
    set_clip_formats(&[(CF_UNICODETEXT as u32, utf16_bytes(s))]);
}

fn set_clip_empty() {
    set_clip_formats(&[]);
}

fn read_clip_text() -> Option<String> {
    assert!(open_clip(), "could not open clipboard to read");
    let res = unsafe {
        let h = GetClipboardData(CF_UNICODETEXT as u32);
        if h.is_null() {
            None
        } else {
            let size = GlobalSize(h as HGLOBAL);
            let ptr = GlobalLock(h as HGLOBAL);
            if ptr.is_null() {
                None
            } else {
                let units = std::slice::from_raw_parts(ptr as *const u16, size / 2);
                let len = units.iter().position(|&c| c == 0).unwrap_or(units.len());
                let text = String::from_utf16_lossy(&units[..len]);
                GlobalUnlock(h as HGLOBAL);
                Some(text)
            }
        }
    };
    unsafe { CloseClipboard() };
    res
}

fn read_clip_format(fmt: u32) -> Option<Vec<u8>> {
    assert!(open_clip(), "could not open clipboard to read format");
    let res = unsafe {
        let h = GetClipboardData(fmt);
        if h.is_null() {
            None
        } else {
            let size = GlobalSize(h as HGLOBAL);
            let ptr = GlobalLock(h as HGLOBAL);
            if ptr.is_null() {
                None
            } else {
                let bytes = std::slice::from_raw_parts(ptr as *const u8, size).to_vec();
                GlobalUnlock(h as HGLOBAL);
                Some(bytes)
            }
        }
    };
    unsafe { CloseClipboard() };
    res
}

fn clip_format_count() -> i32 {
    unsafe { CountClipboardFormats() }
}

/// Saves the user's real clipboard before a test and restores it on drop.
struct UserClipboardGuard {
    formats: Vec<(u32, Vec<u8>)>,
}

impl UserClipboardGuard {
    fn save() -> Self {
        let mut formats = Vec::new();
        if open_clip() {
            unsafe {
                let mut fmt = EnumClipboardFormats(0);
                while fmt != 0 {
                    if !is_gdi(fmt) {
                        let h = GetClipboardData(fmt);
                        if !h.is_null() {
                            let size = GlobalSize(h as HGLOBAL);
                            if size > 0 && size <= 32 * 1024 * 1024 {
                                let ptr = GlobalLock(h as HGLOBAL);
                                if !ptr.is_null() {
                                    let bytes =
                                        std::slice::from_raw_parts(ptr as *const u8, size).to_vec();
                                    formats.push((fmt, bytes));
                                    GlobalUnlock(h as HGLOBAL);
                                }
                            }
                        }
                    }
                    fmt = EnumClipboardFormats(fmt);
                }
                CloseClipboard();
            }
        }
        Self { formats }
    }
}

impl Drop for UserClipboardGuard {
    fn drop(&mut self) {
        if open_clip() {
            unsafe {
                EmptyClipboard();
                for (fmt, data) in &self.formats {
                    put_clip_bytes(*fmt, data);
                }
                CloseClipboard();
            }
        }
    }
}

struct TestWindow {
    class_name: Vec<u16>,
    host: HWND,
    edit: Option<HWND>,
}

impl TestWindow {
    fn new(with_edit: bool, tag: &str) -> Self {
        let hinst = unsafe { GetModuleHandleW(null()) };
        let class_name = wide(&format!("TinyWisprPasteTest_{tag}_{}", unsafe {
            GetCurrentProcessId()
        }));
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(DefWindowProcW),
            hInstance: hinst,
            lpszClassName: class_name.as_ptr(),
            ..unsafe { std::mem::zeroed() }
        };
        unsafe { RegisterClassExW(&wc) };

        let host = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                wide("TinyWispr Paste Test").as_ptr(),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                120,
                120,
                420,
                220,
                null_mut(),
                null_mut(),
                hinst,
                null(),
            )
        };
        assert!(!host.is_null());

        let edit = if with_edit {
            let e = unsafe {
                CreateWindowExW(
                    0,
                    wide("EDIT").as_ptr(),
                    wide("").as_ptr(),
                    WS_CHILD | WS_VISIBLE | (ES_MULTILINE as u32),
                    10,
                    10,
                    380,
                    160,
                    host,
                    null_mut(),
                    hinst,
                    null(),
                )
            };
            assert!(!e.is_null());
            Some(e)
        } else {
            None
        };

        unsafe {
            ShowWindow(host, SW_SHOWNORMAL);
            common::bring_to_front(host);
            SetFocus(edit.unwrap_or(host));
        }
        pump_for(Duration::from_millis(120));

        let fg = foreground_window();
        let my_pid = unsafe { GetCurrentProcessId() };
        assert_eq!(
            fg.pid, my_pid,
            "test window did not acquire foreground (fg pid={}, expected {my_pid}); aborting safely",
            fg.pid
        );

        Self {
            class_name,
            host,
            edit,
        }
    }

    fn target(&self) -> TargetWindow {
        TargetWindow {
            hwnd: self.host as isize,
            pid: unsafe { GetCurrentProcessId() },
        }
    }

    fn edit_text(&self) -> String {
        let Some(e) = self.edit else {
            return String::new();
        };
        unsafe {
            let len = GetWindowTextLengthW(e);
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len as usize) + 1];
            let got = GetWindowTextW(e, buf.as_mut_ptr(), buf.len() as i32);
            String::from_utf16_lossy(&buf[..got.max(0) as usize])
        }
    }
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        let hinst = unsafe { GetModuleHandleW(null()) };
        unsafe {
            DestroyWindow(self.host);
            UnregisterClassW(self.class_name.as_ptr(), hinst);
        }
    }
}

fn pump_for(duration: Duration) {
    let start = Instant::now();
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    while start.elapsed() < duration {
        while unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) } != FALSE {
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_outcome(rx: &mpsc::Receiver<PasteOutcome>, timeout: Duration) -> PasteOutcome {
    let start = Instant::now();
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        while unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) } != FALSE {
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if let Ok(outcome) = rx.try_recv() {
            return outcome;
        }
        assert!(
            start.elapsed() < timeout,
            "timed out waiting for PasteOutcome"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "uses real clipboard and sends Ctrl+V to own test window"]
fn clipboard_round_trip_with_text() {
    let _guard = UserClipboardGuard::save();
    set_clip_text("ORIGINAL_TEXT_VALUE");

    let win = TestWindow::new(true, "text");
    let paster = Paster::spawn();

    let (tx, rx) = mpsc::channel();
    let t0 = Instant::now();
    paster.deliver(
        "Hello world.".into(),
        win.target(),
        PasteOptions::default(),
        move |o| {
            let _ = tx.send(o);
        },
    );
    let outcome = wait_outcome(&rx, Duration::from_secs(5));
    let elapsed_ms = t0.elapsed().as_millis();
    assert_eq!(outcome, PasteOutcome::Landed);
    pump_for(Duration::from_millis(50));
    assert_eq!(win.edit_text(), "Hello world.");
    eprintln!("TIMING win_paste round_trip_with_text deliver->Landed = {elapsed_ms} ms");

    // Wait past the 500 ms restore window.
    pump_for(Duration::from_millis(700));
    assert_eq!(read_clip_text().as_deref(), Some("ORIGINAL_TEXT_VALUE"));

    // Plain copy() for History page puts text on clipboard without restore.
    paster.copy("HISTORY_COPY".into()).expect("plain copy");
    assert_eq!(read_clip_text().as_deref(), Some("HISTORY_COPY"));

    paster.shutdown();
}

#[test]
#[ignore = "uses real clipboard and sends Ctrl+V to own test window"]
fn clipboard_round_trip_with_several_formats() {
    let _guard = UserClipboardGuard::save();
    let custom_fmt = unsafe { RegisterClipboardFormatW(wide("TinyWisprCustomTestFmt").as_ptr()) };
    assert_ne!(custom_fmt, 0);
    let custom_payload = vec![0xDE, 0xAD, 0xBE, 0xEF, 0x42, 0x01, 0x02, 0x03];
    set_clip_formats(&[
        (CF_UNICODETEXT as u32, utf16_bytes("MULTI_FMT_TEXT")),
        (custom_fmt, custom_payload.clone()),
    ]);

    let win = TestWindow::new(true, "multifmt");
    let paster = Paster::spawn();

    let (tx, rx) = mpsc::channel();
    paster.deliver(
        "Dictated text".into(),
        win.target(),
        PasteOptions::default(),
        move |o| {
            let _ = tx.send(o);
        },
    );
    assert_eq!(
        wait_outcome(&rx, Duration::from_secs(5)),
        PasteOutcome::Landed
    );
    pump_for(Duration::from_millis(700));

    assert_eq!(win.edit_text(), "Dictated text");
    assert_eq!(read_clip_text().as_deref(), Some("MULTI_FMT_TEXT"));
    assert_eq!(read_clip_format(custom_fmt), Some(custom_payload));

    paster.shutdown();
}

#[test]
#[ignore = "uses real clipboard and sends Ctrl+V to own test window"]
fn clipboard_round_trip_with_empty_clipboard() {
    let _guard = UserClipboardGuard::save();
    set_clip_empty();
    assert_eq!(clip_format_count(), 0);

    let win = TestWindow::new(true, "empty");
    let paster = Paster::spawn();

    let (tx, rx) = mpsc::channel();
    paster.deliver(
        "From empty".into(),
        win.target(),
        PasteOptions::default(),
        move |o| {
            let _ = tx.send(o);
        },
    );
    assert_eq!(
        wait_outcome(&rx, Duration::from_secs(5)),
        PasteOutcome::Landed
    );
    pump_for(Duration::from_millis(700));

    assert_eq!(win.edit_text(), "From empty");
    assert_eq!(clip_format_count(), 0);
    assert_eq!(read_clip_text(), None);

    paster.shutdown();
}

#[test]
#[ignore = "uses real clipboard and sends Ctrl+V to own test window"]
fn two_deliveries_in_quick_succession_preserve_original_and_restore_on_shutdown() {
    let _guard = UserClipboardGuard::save();
    set_clip_text("USER_BEFORE_BOTH");

    let win = TestWindow::new(true, "two");
    let paster = Paster::spawn();

    let (tx1, rx1) = mpsc::channel();
    let (tx2, rx2) = mpsc::channel();
    paster.deliver(
        "First.".into(),
        win.target(),
        PasteOptions {
            restore_clipboard: true,
            untouched_since_paste: false,
        },
        move |o| {
            let _ = tx1.send(o);
        },
    );
    assert_eq!(
        wait_outcome(&rx1, Duration::from_secs(5)),
        PasteOutcome::Landed
    );

    // Queue second delivery immediately while first is still inside its 500 ms restore wait.
    paster.deliver(
        "Second.".into(),
        win.target(),
        PasteOptions {
            restore_clipboard: true,
            untouched_since_paste: true,
        },
        move |o| {
            let _ = tx2.send(o);
        },
    );
    assert_eq!(
        wait_outcome(&rx2, Duration::from_secs(5)),
        PasteOutcome::Landed
    );
    pump_for(Duration::from_millis(50));

    // Leading space added automatically on untouched consecutive paste into same window.
    assert_eq!(win.edit_text(), "First. Second.");

    // Shut down immediately while restore is still pending: shutdown must restore first.
    paster.shutdown();
    assert_eq!(read_clip_text().as_deref(), Some("USER_BEFORE_BOTH"));
}

#[test]
#[ignore = "uses real clipboard and sends Ctrl+V to own test window"]
fn somebody_else_taking_clipboard_meanwhile_is_not_overwritten() {
    let _guard = UserClipboardGuard::save();
    set_clip_text("BEFORE_STEAL");

    let win = TestWindow::new(true, "steal");
    let paster = Paster::spawn();

    let (tx, rx) = mpsc::channel();
    paster.deliver(
        "Pasted once".into(),
        win.target(),
        PasteOptions::default(),
        move |o| {
            let _ = tx.send(o);
        },
    );
    assert_eq!(
        wait_outcome(&rx, Duration::from_secs(5)),
        PasteOutcome::Landed
    );

    // Immediately replace the clipboard from outside Paster while restore is still pending.
    set_clip_text("SOMEBODY_ELSE_COPIED_THIS");

    // Wait past the restore window; Paster must NOT overwrite the external clipboard value.
    pump_for(Duration::from_millis(750));
    assert_eq!(win.edit_text(), "Pasted once");
    assert_eq!(
        read_clip_text().as_deref(),
        Some("SOMEBODY_ELSE_COPIED_THIS")
    );

    paster.shutdown();
    assert_eq!(
        read_clip_text().as_deref(),
        Some("SOMEBODY_ELSE_COPIED_THIS")
    );
}

#[test]
#[ignore = "uses real clipboard and sends Ctrl+V to own non-edit window"]
fn no_reader_within_2_5s_leaves_text_on_clipboard() {
    let _guard = UserClipboardGuard::save();
    set_clip_text("PREV_BEFORE_NOT_READ");

    // Plain window without an EDIT child ignores Ctrl+V and never reads the clipboard.
    let win = TestWindow::new(false, "noread");
    let paster = Paster::spawn();

    let (tx, rx) = mpsc::channel();
    let t0 = Instant::now();
    paster.deliver(
        "Fallback copied text".into(),
        win.target(),
        PasteOptions::default(),
        move |o| {
            let _ = tx.send(o);
        },
    );
    let outcome = wait_outcome(&rx, Duration::from_secs(6));
    assert!(t0.elapsed() >= Duration::from_millis(2400));
    assert_eq!(outcome, PasteOutcome::Copied(CopyReason::NotRead));
    assert_eq!(read_clip_text().as_deref(), Some("Fallback copied text"));

    paster.shutdown();
    // Shutdown must not restore over NotRead text that was intentionally left on clipboard.
    assert_eq!(read_clip_text().as_deref(), Some("Fallback copied text"));
}
