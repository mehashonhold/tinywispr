//! Runs the window with made-up data in a second process and looks at it from this one, as another program
//! would. Its windows never take the focus, let the pointer through and close after a few seconds.

use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use tinywispr_glass::{model::*, *};
use windows::Win32::{
    Foundation::*,
    UI::{HiDpi::*, WindowsAndMessaging::*},
};
use windows::core::BOOL;

const CHILD: &str = "TINYWISPR_GLASS_TEST_CHILD";

struct Nothing;
impl Backend for Nothing {
    fn get_state(&self) -> Reply<AppStateDto> {
        Ok(AppStateDto::default())
    }
    fn change_settings(&self, _: Edit) -> Reply<AppStateDto> {
        self.get_state()
    }
    fn history(&self, _: String, _: usize, _: usize) -> Reply<Vec<EntryDto>> {
        Ok(Vec::new())
    }
    fn copy_entry(&self, _: u64) -> Reply {
        Ok(())
    }
    fn delete_entry(&self, _: u64) -> Reply {
        Ok(())
    }
    fn retry_entry(&self, _: u64) -> Reply {
        Ok(())
    }
    fn clear_history(&self) -> Reply {
        Ok(())
    }
    fn get_language(&self, _: String) -> Reply {
        Ok(())
    }
    fn cancel_download(&self, _: String) -> Reply {
        Ok(())
    }
    fn remove_pack(&self, _: String) -> Reply {
        Ok(())
    }
    fn capture_shortcut(&self, _: bool) -> Reply {
        Ok(())
    }
    fn reset_shortcut(&self) -> Reply<AppStateDto> {
        self.get_state()
    }
    fn hide_tray(&self) -> Reply {
        Ok(())
    }
    fn tray_action(&self, _: TrayAction) -> Reply {
        Ok(())
    }
}

/// The panel and the live words, with the first four repaints failing.
fn child() {
    let options = Options {
        quiet: true,
        tray: false,
        fail_paints: 4,
        ready: Box::new(|ui| {
            ui.show(None, Page::Home);
            ui.set_caption(CaptionEventDto {
                kind: "words".into(),
                settled: "one two three".into(),
                ..Default::default()
            });
            thread::spawn(move || {
                thread::sleep(Duration::from_secs(4));
                ui.quit();
            });
        }),
        ..Default::default()
    };
    Ui::run(Arc::new(Nothing), options).expect("run");
}

struct Find {
    pid: u32,
    found: Vec<(HWND, String)>,
}

unsafe extern "system" fn collect(h: HWND, l: LPARAM) -> BOOL {
    unsafe {
        let find = &mut *(l.0 as *mut Find);
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid == find.pid && IsWindowVisible(h).as_bool() {
            let mut title = [0u16; 64];
            let n = GetWindowTextW(h, &mut title);
            find.found
                .push((h, String::from_utf16_lossy(&title[..n as usize])));
        }
        true.into()
    }
}

fn visible(pid: u32, title: &str) -> Option<HWND> {
    let mut find = Find {
        pid,
        found: Vec::new(),
    };
    unsafe {
        EnumWindows(Some(collect), LPARAM(&mut find as *mut _ as isize)).ok()?;
    }
    find.found.iter().find(|w| w.1 == title).map(|w| w.0)
}

#[test]
fn survives_failed_repaints_and_lets_clicks_through_the_words() {
    if std::env::var_os(CHILD).is_some() {
        return child();
    }
    let data = std::env::temp_dir().join(format!("tw-glass-window-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    let mut process = Command::new(std::env::current_exe().expect("exe"))
        .args([
            "--exact",
            "survives_failed_repaints_and_lets_clicks_through_the_words",
        ])
        .env(CHILD, "1")
        .env("TINYWISPR_DATA", &data)
        .spawn()
        .expect("child");
    let pid = process.id();
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let start = Instant::now();
    let found = loop {
        let both = visible(pid, "TinyWispr indicator").zip(visible(pid, "TinyWispr"));
        if both.is_some() || start.elapsed() > Duration::from_secs(3) {
            break both;
        }
        thread::sleep(Duration::from_millis(50));
    };
    let (words, _panel) = found.expect("the panel and the words are up after the failed repaints");
    thread::sleep(Duration::from_millis(300));
    let mut r = RECT::default();
    unsafe { GetWindowRect(words, &mut r) }.expect("rect");
    let middle = POINT {
        x: (r.left + r.right) / 2,
        y: (r.top + r.bottom) / 2,
    };
    assert!(r.right - r.left > 40, "the words have a size");
    assert_ne!(unsafe { WindowFromPoint(middle) }, words);
    assert!(process.wait().expect("exit").success());
    let log = std::fs::read_to_string(data.join("log.txt")).expect("log");
    assert_eq!(log.matches("window: 0x80004005").count(), 4, "{log}");
    let _ = std::fs::remove_dir_all(&data);
}
