//! Ignored real-hook integration test for `tinywispr_core::win::keys`.
//!
//! Run with:
//! `cargo test -p tinywispr-core --test win_keys -j3 -- --ignored --test-threads=1`
//!
//! Safety: uses `spawn_for_test` with a dedicated test `dwExtraInfo` tag (distinct from
//! `OUR_EXTRA_INFO`) so real user typing is never intercepted or swallowed, and only sends keys
//! after verifying our own Win32 EDIT window is foreground.

#![cfg(windows)]

mod common;

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{FALSE, HWND};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MapVirtualKeyW,
    SendInput, SetFocus,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, ES_MULTILINE,
    GetWindowTextLengthW, GetWindowTextW, MSG, PM_REMOVE, PeekMessageW, RegisterClassExW,
    SW_SHOWNORMAL, ShowWindow, TranslateMessage, UnregisterClassW, WNDCLASSEXW, WS_CHILD,
    WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use tinywispr_core::settings::{Shortcut, vk};
use tinywispr_core::win::OUR_EXTRA_INFO;
use tinywispr_core::win::keys::{self, KeyEvent};
use tinywispr_core::win::paste::foreground_window;

/// Distinct from `OUR_EXTRA_INFO` (`0x54575350`): only events carrying this tag are handled by the
/// test hook; every real keystroke passes straight through untouched.
const TEST_EXTRA_INFO: usize = 0x5457_5453;

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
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

fn send_key(code: u32, up: bool) {
    let scan = unsafe { MapVirtualKeyW(code, MAPVK_VK_TO_VSC) } as u16;
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: code as u16,
                wScan: scan,
                dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                time: 0,
                dwExtraInfo: TEST_EXTRA_INFO,
            },
        },
    };
    unsafe {
        SendInput(1, &input, std::mem::size_of::<INPUT>() as i32);
    }
}

struct EditWindow {
    class_name: Vec<u16>,
    host: HWND,
    edit: HWND,
}

impl EditWindow {
    fn open() -> Self {
        let hinst = unsafe { GetModuleHandleW(null()) };
        let class_name = wide(&format!("TinyWisprKeysTest_{}", unsafe {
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
                wide("TinyWispr Keys Test").as_ptr(),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                140,
                140,
                380,
                180,
                null_mut(),
                null_mut(),
                hinst,
                null(),
            )
        };
        assert!(!host.is_null());
        let edit = unsafe {
            CreateWindowExW(
                0,
                wide("EDIT").as_ptr(),
                wide("").as_ptr(),
                WS_CHILD | WS_VISIBLE | (ES_MULTILINE as u32),
                10,
                10,
                340,
                120,
                host,
                null_mut(),
                hinst,
                null(),
            )
        };
        assert!(!edit.is_null());
        unsafe {
            ShowWindow(host, SW_SHOWNORMAL);
            common::bring_to_front(host);
            SetFocus(edit);
        }
        pump_for(Duration::from_millis(120));
        Self {
            class_name,
            host,
            edit,
        }
    }

    fn text(&self) -> String {
        unsafe {
            let len = GetWindowTextLengthW(self.edit);
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len as usize) + 1];
            let got = GetWindowTextW(self.edit, buf.as_mut_ptr(), buf.len() as i32);
            String::from_utf16_lossy(&buf[..got.max(0) as usize])
        }
    }
}

impl Drop for EditWindow {
    fn drop(&mut self) {
        let hinst = unsafe { GetModuleHandleW(null()) };
        unsafe {
            DestroyWindow(self.host);
            UnregisterClassW(self.class_name.as_ptr(), hinst);
        }
    }
}

#[test]
#[ignore = "installs test-tagged WH_KEYBOARD_LL hook and injects Ctrl+Space into own test window"]
fn injected_ctrl_space_emits_talk_down_up_and_swallows_space() {
    assert_ne!(TEST_EXTRA_INFO, OUR_EXTRA_INFO);

    let win = EditWindow::open();
    let my_pid = unsafe { GetCurrentProcessId() };
    assert_eq!(
        foreground_window().pid,
        my_pid,
        "test edit window is not foreground; aborting safely"
    );

    let (tx, rx) = mpsc::channel();
    let keys = keys::spawn_for_test(Shortcut::default(), TEST_EXTRA_INFO, move |ev| {
        let _ = tx.send(ev);
    });
    pump_for(Duration::from_millis(50));

    // Re-verify foreground immediately before injecting keys.
    assert_eq!(foreground_window().pid, my_pid);
    keys.mark_pasted();
    assert!(keys.untouched_since_paste());

    // Inject Ctrl+Space (Ctrl down, Space down, Space up, Ctrl up).
    send_key(vk::LCONTROL, false);
    pump_for(Duration::from_millis(20));
    send_key(vk::SPACE, false);
    pump_for(Duration::from_millis(40));
    send_key(vk::SPACE, true);
    pump_for(Duration::from_millis(20));
    send_key(vk::LCONTROL, true);
    pump_for(Duration::from_millis(120));

    let mut events = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        events.push(ev);
    }
    assert_eq!(
        events.len(),
        2,
        "expected TalkDown + TalkUp, got {events:?}"
    );
    match (&events[0], &events[1]) {
        (KeyEvent::TalkDown { t: t1 }, KeyEvent::TalkUp { t: t2 }) => {
            assert!(t2 >= t1, "monotonic timestamps expected: {t1} -> {t2}");
        }
        other => panic!("unexpected events: {other:?}"),
    }

    // Swallowed Space must not have reached the test EDIT window, nor counted as user typing.
    assert_eq!(win.text(), "");
    assert!(keys.untouched_since_paste());

    // An ordinary key passes through to the EDIT window and marks touched.
    assert_eq!(foreground_window().pid, my_pid);
    send_key(b'A' as u32, false);
    send_key(b'A' as u32, true);
    pump_for(Duration::from_millis(100));
    assert_eq!(win.text().to_lowercase(), "a");
    assert!(!keys.untouched_since_paste());

    keys.shutdown();
}
