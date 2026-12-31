//! End-to-end Windows verification and idle CPU/memory measurement. It sends real keys: leave the PC alone.
//! Photographs of the window are taken with `tools/look.py` instead.
//!
//! Safety rules:
//! - Always runs with a fresh temporary `TINYWISPR_DATA` and `TINYWISPR_MIC_FILE` (never real mic).
//! - Waits until the machine has had >= 8 s with no keyboard/mouse input (`GetLastInputInfo`).
//! - Opens its own Notepad on a temp file and verifies it is foreground before every key injection.
//! - Saves and restores the user's real clipboard in a `Drop` guard.
//! - Takes no screenshots.
//! - Never enables autostart and closes only processes it started.

#[cfg(not(windows))]
fn main() {
    eprintln!("e2e_verify is Windows-only");
}

#[cfg(windows)]
fn main() {
    if let Err(err) = win_main::run() {
        eprintln!("E2E FAILED: {err}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod win_main {
    use std::ffi::OsStr;
    use std::fs;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command};
    use std::ptr::{null, null_mut};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use tinywispr_core::history::{EntryState, History};
    use tinywispr_core::settings::{Settings, Shortcut, vk};
    use windows_sys::Win32::Foundation::{
        CloseHandle, FILETIME, GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, RECT,
    };
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, OpenClipboard,
        SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
    };
    use windows_sys::Win32::System::Ole::{
        CF_BITMAP, CF_DSPBITMAP, CF_DSPENHMETAFILE, CF_DSPMETAFILEPICT, CF_ENHMETAFILE,
        CF_GDIOBJFIRST, CF_GDIOBJLAST, CF_METAFILEPICT, CF_OWNERDISPLAY, CF_PALETTE,
        CF_PRIVATEFIRST, CF_PRIVATELAST, CF_UNICODETEXT,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::System::Threading::{
        AttachThreadInput, GetCurrentThreadId, GetProcessTimes, OpenProcess,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetLastInputInfo, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
        LASTINPUTINFO, MAPVK_VK_TO_VSC, MapVirtualKeyW, SendInput,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, EnumWindows, FindWindowExW, GetForegroundWindow, GetWindowRect,
        GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, SW_SHOWNORMAL,
        SendMessageW, SetForegroundWindow, ShowWindow, WM_CLOSE, WM_ENDSESSION, WM_GETTEXT,
        WM_GETTEXTLENGTH, WM_SETTEXT,
    };

    const HARD_LIMIT: Duration = Duration::from_secs(110);
    const IDLE_WAIT_REQUIRED_MS: u32 = 8_000;
    const IDLE_WAIT_MAX: Duration = Duration::from_secs(45);
    const CLIP_SENTINEL: &str = "TW_E2E_CLIP_SENTINEL_42";

    /// The default shortcut, Ctrl + Space, unless `TINYWISPR_E2E_F13` is set: another dictation app that
    /// listens to Ctrl + Space (Hex, for one) would take the keys, and start recording.
    fn test_shortcut() -> Shortcut {
        if std::env::var_os("TINYWISPR_E2E_F13").is_some() {
            Shortcut {
                ctrl: false,
                vk: vk::F13,
                ..Shortcut::default()
            }
        } else {
            Shortcut::default()
        }
    }
    const VK_ESCAPE: u16 = 0x1B;

    fn e2e_settings() -> Settings {
        Settings {
            shortcut: test_shortcut(),
            ..Settings::default()
        }
    }

    pub fn run() -> Result<(), String> {
        // Match TinyWispr's Per-Monitor DPI v2 awareness so GetWindowRect and PrintWindow use
        // physical pixels rather than 96-DPI virtualized coordinates.
        unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        let started = Instant::now();
        let abort_flag = Arc::new(AtomicBool::new(false));
        let abort_watch = abort_flag.clone();
        thread::spawn(move || {
            while !abort_watch.load(Ordering::Relaxed) {
                if started.elapsed() >= HARD_LIMIT {
                    eprintln!(
                        "Hard time limit ({}s) exceeded; aborting.",
                        HARD_LIMIT.as_secs()
                    );
                    std::process::exit(2);
                }
                thread::sleep(Duration::from_millis(200));
            }
        });

        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .ok_or("missing repo root")?
            .to_path_buf();
        let exe_path = std::env::var("TINYWISPR_EXE")
            .map(PathBuf::from)
            .unwrap_or_else(|_| repo_root.join("target").join("debug").join("tinywispr.exe"));
        if !exe_path.is_file() {
            return Err(format!(
                "tinywispr binary not found at {}; build it first",
                exe_path.display()
            ));
        }

        let short_wav = repo_root.join(".dev").join("audio").join("short.wav");
        if !short_wav.is_file() {
            return Err(format!("missing test audio {}", short_wav.display()));
        }

        let out_dir = std::env::temp_dir().join("tw-app");
        fs::create_dir_all(&out_dir).map_err(|e| format!("create out dir: {e}"))?;

        let run_root = std::env::temp_dir().join(format!("tw-e2e-{}", std::process::id()));
        let _ = fs::remove_dir_all(&run_root);
        fs::create_dir_all(&run_root).map_err(|e| format!("create run root: {e}"))?;
        let _cleanup_root = DirGuard(run_root.clone());

        println!("=== TinyWispr Stage 3 E2E Verification ===");
        println!("Binary: {}", exe_path.display());
        println!("Screenshots dir: {}", out_dir.display());

        // 0. Wait for >= 8 s of no user keyboard/mouse input.
        wait_for_user_idle()?;

        // Save the user's real clipboard and always restore it on drop.
        let _clip_guard = ClipboardGuard::capture()?;

        // 1. Main E2E run first (before any window focus changes): idle CPU and memory with the windows
        //    hidden, Notepad dictation, cancel, two fast dictations, memory after dictation and unload.
        let main_data = run_root.join("data-main");
        fs::create_dir_all(&main_data).map_err(|e| format!("mkdir main_data: {e}"))?;
        // Write settings.json beforehand so startup is NOT first-run and BOTH windows stay hidden
        // while the bundled models unpack silently in the background.
        e2e_settings()
            .save(&main_data)
            .map_err(|e| format!("save settings: {e}"))?;

        let mut app = AppProc::spawn(
            &exe_path,
            &main_data,
            &short_wav,
            Some(5), // unload models after 5 s idle so we can measure post-unload memory
        )?;

        // Wait for silent background unpack to complete, then settle before measuring.
        let main_models = main_data.join("models");
        let unpack_deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < unpack_deadline {
            if main_models.join("en-ru-uk.tzf").is_file()
                && main_models.join("silero_vad.onnx").is_file()
                && main_models.join("tinylid.bin").is_file()
            {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        thread::sleep(Duration::from_millis(2000));
        let tray_vis = find_window_by_pid_and_title(app.pid(), "TinyWispr", true).is_some();
        let cap_vis =
            find_window_by_pid_and_title(app.pid(), "TinyWispr indicator", true).is_some();
        println!("Hidden startup check: tray_visible={tray_vis}, caption_visible={cap_vis}");
        if tray_vis || cap_vis {
            return Err(format!(
                "expected both windows hidden at startup (tray={tray_vis}, caption={cap_vis})"
            ));
        }

        // Idle memory, and processor time over 10 s.
        print_memory("Idle (windows hidden, no model loaded)", app.pid());
        print_idle_cpu(app.pid());

        // Make sure user is still idle before opening our own Notepad.
        wait_for_user_idle()?;

        let note_file = run_root.join("note.txt");
        fs::write(&note_file, "").map_err(|e| format!("write note file: {e}"))?;
        let notepad = NotepadProc::spawn(&note_file)?;

        set_clipboard_text(CLIP_SENTINEL)?;

        // --- Test A: Normal dictation ---
        notepad.ensure_foreground()?;
        let mut held_keys = HeldShortcut::press();

        // Wait for caption indicator to appear and capture two frames 250 ms apart.
        let cap_hwnd = match wait_for_window(
            app.pid(),
            "TinyWispr indicator",
            true,
            Duration::from_secs(3),
        ) {
            Some(h) => h,
            None => {
                held_keys.release();
                dump_app_diagnostics(app.pid(), &main_data, &notepad);
                return Err("caption indicator did not appear while listening".into());
            }
        };

        // Verify caption did NOT steal focus from Notepad!
        let fg_now = unsafe { GetForegroundWindow() };
        if fg_now != notepad.hwnd {
            return Err("caption window stole foreground focus from Notepad!".into());
        }
        let cap_rect = window_rect(cap_hwnd);
        let cap_dpi = unsafe { GetDpiForWindow(cap_hwnd) };
        println!(
            "Caption indicator rect: ({}, {})..({}, {}) size {}x{} @ {} DPI ({:.0}%)",
            cap_rect.left,
            cap_rect.top,
            cap_rect.right,
            cap_rect.bottom,
            cap_rect.right - cap_rect.left,
            cap_rect.bottom - cap_rect.top,
            cap_dpi,
            cap_dpi as f64 / 96.0 * 100.0
        );

        // Hold for the rest of short.wav (~3.4 s total).
        let remaining = Duration::from_millis(3400).saturating_sub(held_keys.elapsed());
        if !remaining.is_zero() {
            thread::sleep(remaining);
        }

        notepad.ensure_foreground()?;
        held_keys.release();
        let key_up_at = Instant::now();

        // Wait for text to appear in Notepad and measure key-up-to-text latency.
        let text_a = notepad.wait_for_non_empty(Duration::from_secs(8))?;
        let keyup_to_text_ms = key_up_at.elapsed().as_millis();
        println!("Test A (normal dictation): key-up to text = {keyup_to_text_ms} ms");
        println!("Test A Notepad text: {text_a:?}");

        // Wait for clipboard restore (500 ms after target read) and verify sentinel.
        thread::sleep(Duration::from_millis(850));
        let clip_after_a = get_clipboard_text()?;
        if clip_after_a != CLIP_SENTINEL {
            return Err(format!(
                "clipboard not restored after Test A: got {clip_after_a:?}, expected {CLIP_SENTINEL:?}"
            ));
        }
        println!("Test A clipboard restored OK.");

        let hist_a = History::load(&main_data);
        if hist_a.entries().len() != 1 || hist_a.entries()[0].state != EntryState::Ok {
            return Err(format!(
                "unexpected history after Test A: {:?}",
                hist_a.entries()
            ));
        }
        println!(
            "Test A history entry OK (id={}, lang={}, text={:?}).",
            hist_a.entries()[0].id,
            hist_a.entries()[0].lang,
            hist_a.entries()[0].text
        );

        print_memory("After dictation (model loaded)", app.pid());

        // --- Test B: Cancel with Esc in the middle ---
        notepad.clear_text();
        notepad.ensure_foreground()?;
        let mut held_b = HeldShortcut::press();
        thread::sleep(Duration::from_millis(900));
        notepad.ensure_foreground()?;
        send_key(VK_ESCAPE, false);
        thread::sleep(Duration::from_millis(25));
        send_key(VK_ESCAPE, true);
        thread::sleep(Duration::from_millis(80));
        notepad.ensure_foreground()?;
        held_b.release();
        thread::sleep(Duration::from_millis(1200));

        let text_b = notepad.read_text();
        if !text_b.is_empty() {
            return Err(format!(
                "Test B cancel leaked text into Notepad: {text_b:?}"
            ));
        }
        let hist_b = History::load(&main_data);
        if hist_b.entries().len() != 1 {
            return Err(format!(
                "Test B cancel added history entry: count={}",
                hist_b.entries().len()
            ));
        }
        println!("Test B (Esc cancel) OK: Notepad empty, no history entry added.");

        // --- Test C: Two short dictations in quick succession ---
        notepad.clear_text();
        notepad.ensure_foreground()?;
        let mut held_c1 = HeldShortcut::press();
        thread::sleep(Duration::from_millis(1600));
        notepad.ensure_foreground()?;
        held_c1.release();

        // Start second dictation 120 ms later while first is still finishing its 250 ms tail.
        thread::sleep(Duration::from_millis(120));
        notepad.ensure_foreground()?;
        let mut held_c2 = HeldShortcut::press();
        thread::sleep(Duration::from_millis(1600));
        notepad.ensure_foreground()?;
        held_c2.release();

        // Wait until history reaches 3 entries (1 from A + 2 from C) and Notepad has both.
        let c_deadline = Instant::now() + Duration::from_secs(10);
        let mut hist_c_len = 0usize;
        while Instant::now() < c_deadline {
            let h = History::load(&main_data);
            hist_c_len = h.entries().len();
            if hist_c_len >= 3 {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        if hist_c_len < 3 {
            return Err(format!(
                "Test C expected 3 history entries, got {hist_c_len}"
            ));
        }
        // Give paster a moment to finish second paste + restore clipboard.
        thread::sleep(Duration::from_millis(1200));
        let text_c = notepad.read_text();
        let hist_c = History::load(&main_data);
        let first_c = &hist_c.entries()[1].text;
        let second_c = &hist_c.entries()[0].text;
        println!("Test C Notepad text: {text_c:?}");
        println!("Test C history #1={first_c:?}, #2={second_c:?}");
        let pos1 = text_c
            .find(first_c.as_str())
            .ok_or("Test C missing first dictation in Notepad")?;
        let pos2 = text_c[pos1 + first_c.len()..]
            .find(second_c.as_str())
            .ok_or("Test C missing second dictation after first in Notepad")?;
        let _ = pos2;
        let clip_after_c = get_clipboard_text()?;
        if clip_after_c != CLIP_SENTINEL {
            return Err(format!(
                "clipboard not restored after Test C: got {clip_after_c:?}"
            ));
        }
        println!("Test C (two fast dictations in order + clipboard restored) OK.");

        // Wait for idle model unload (TINYWISPR_IDLE_UNLOAD_SECS=5) and measure post-unload memory.
        println!("Waiting 7s for recognizer idle unload...");
        thread::sleep(Duration::from_secs(7));
        print_memory("After idle unload", app.pid());

        // Shut down main app cleanly.
        app.shutdown_clean();

        // --- Test D: A silent recording ends in a message ("Nothing heard") ---
        let silence_wav = run_root.join("silence.wav");
        write_silence_wav(&silence_wav, 16_000)?; // 1.0 s of silence
        let msg_data = run_root.join("data-msg");
        copy_dir_files(&main_models, &msg_data.join("models"))?;
        e2e_settings()
            .save(&msg_data)
            .map_err(|e| format!("save msg settings: {e}"))?;

        let mut msg_app = AppProc::spawn(&exe_path, &msg_data, &silence_wav, None)?;
        // Wait until the keyboard hook of msg_app is in.
        wait_for_window(
            msg_app.pid(),
            "TinyWisprKeys",
            false,
            Duration::from_secs(8),
        )
        .ok_or("msg_app hook window did not initialize")?;
        thread::sleep(Duration::from_millis(1200));
        notepad.clear_text();
        notepad.ensure_foreground()?;
        let mut held_d = HeldShortcut::press();
        let msg_cap = wait_for_window(
            msg_app.pid(),
            "TinyWispr indicator",
            true,
            Duration::from_secs(3),
        )
        .ok_or("msg_app caption did not appear while listening")?;
        thread::sleep(Duration::from_millis(650));
        notepad.ensure_foreground()?;
        held_d.release();

        // The message box is far wider than the wave alone.
        let msg_deadline = Instant::now() + Duration::from_secs(5);
        let width = |hwnd| {
            let r = window_rect(hwnd);
            r.right - r.left
        };
        let mut shown = false;
        while Instant::now() < msg_deadline && !shown {
            shown = unsafe { IsWindowVisible(msg_cap) != 0 }
                && width(msg_cap) > unsafe { GetDpiForWindow(msg_cap) } as i32;
            thread::sleep(Duration::from_millis(60));
        }
        if !shown {
            return Err("the \"Nothing heard\" message did not appear".into());
        }
        msg_app.shutdown_clean();

        // Clear Notepad so WM_CLOSE does not prompt to save, then close it and let focus settle.
        notepad.clear_text();
        drop(notepad);
        thread::sleep(Duration::from_millis(450));

        // 2. A first run opens the panel by itself.
        let first_data = run_root.join("data-first");
        copy_dir_files(&main_models, &first_data.join("models"))?;
        let mut first = AppProc::spawn(&exe_path, &first_data, &short_wav, None)?;
        let panel = wait_for_window(first.pid(), "TinyWispr", true, Duration::from_secs(12))
            .ok_or("the panel did not open on a first run")?;
        let r = window_rect(panel);
        println!(
            "Panel: ({}, {})..({}, {}) @ {} DPI",
            r.left,
            r.top,
            r.right,
            r.bottom,
            unsafe { GetDpiForWindow(panel) }
        );
        first.shutdown_clean();

        abort_flag.store(true, Ordering::Relaxed);
        println!(
            "=== ALL E2E CHECKS PASSED in {:.1}s ===",
            started.elapsed().as_secs_f32()
        );
        Ok(())
    }

    fn copy_dir_files(src: &Path, dst: &Path) -> Result<(), String> {
        fs::create_dir_all(dst).map_err(|e| format!("mkdir {}: {e}", dst.display()))?;
        for entry in fs::read_dir(src).map_err(|e| format!("readdir: {e}"))? {
            let entry = entry.map_err(|e| format!("entry: {e}"))?;
            let path = entry.path();
            if path.is_file() {
                fs::copy(&path, dst.join(entry.file_name()))
                    .map_err(|e| format!("copy {:?}: {e}", entry.file_name()))?;
            }
        }
        Ok(())
    }

    fn write_silence_wav(path: &Path, samples: usize) -> Result<(), String> {
        let data_bytes = (samples * 2) as u32;
        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&16000u32.to_le_bytes());
        wav.extend_from_slice(&32000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        wav.resize(44 + data_bytes as usize, 0);
        fs::write(path, wav).map_err(|e| format!("write silence wav: {e}"))
    }

    fn wait_for_user_idle() -> Result<(), String> {
        let deadline = Instant::now() + IDLE_WAIT_MAX;
        loop {
            let mut lii = LASTINPUTINFO {
                cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
                dwTime: 0,
            };
            let ok = unsafe { GetLastInputInfo(&mut lii) != 0 };
            if ok {
                let now = unsafe { GetTickCount() };
                let idle_ms = now.wrapping_sub(lii.dwTime);
                if idle_ms >= IDLE_WAIT_REQUIRED_MS {
                    println!(
                        "User input idle for {:.1}s (>= 8.0s); proceeding.",
                        idle_ms as f64 / 1000.0
                    );
                    return Ok(());
                }
            }
            if Instant::now() >= deadline {
                return Err(
                    "User input did not become idle for 8 s within 45 s; aborting cleanly.".into(),
                );
            }
            thread::sleep(Duration::from_millis(250));
        }
    }

    struct HeldShortcut {
        started: Instant,
        released: bool,
    }

    impl HeldShortcut {
        fn press() -> Self {
            let sc = test_shortcut();
            if sc.ctrl {
                send_key(vk::LCONTROL as u16, false);
            }
            send_key(sc.vk as u16, false);
            Self {
                started: Instant::now(),
                released: false,
            }
        }

        fn elapsed(&self) -> Duration {
            self.started.elapsed()
        }

        fn release(&mut self) {
            if !self.released {
                self.released = true;
                let sc = test_shortcut();
                send_key(sc.vk as u16, true);
                if sc.ctrl {
                    send_key(vk::LCONTROL as u16, true);
                }
            }
        }
    }

    impl Drop for HeldShortcut {
        fn drop(&mut self) {
            self.release();
        }
    }

    fn dump_app_diagnostics(pid: u32, data_dir: &Path, notepad: &NotepadProc) {
        println!("--- Diagnostics for pid={pid} ---");
        println!("Notepad text: {:?}", notepad.read_text());
        if let Ok(log) = fs::read_to_string(data_dir.join("log.txt")) {
            println!("log.txt:\n{log}");
        } else {
            println!("log.txt: <not present>");
        }
        if let Ok(entries) = fs::read_dir(data_dir.join("models")) {
            let files: Vec<_> = entries
                .flatten()
                .map(|e| {
                    let sz = e.metadata().map(|m| m.len()).unwrap_or(0);
                    format!("{} ({sz} B)", e.file_name().to_string_lossy())
                })
                .collect();
            println!("models/: {files:?}");
        }
        struct Dump {
            pid: u32,
        }
        unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> i32 {
            let d = unsafe { &*(lparam as *const Dump) };
            let mut wpid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, &mut wpid) };
            if wpid == d.pid {
                let vis = unsafe { IsWindowVisible(hwnd) != 0 };
                let r = window_rect(hwnd);
                println!(
                    "  hwnd={:?} title={:?} vis={} rect=({},{})..({},{})",
                    hwnd,
                    window_title(hwnd),
                    vis,
                    r.left,
                    r.top,
                    r.right,
                    r.bottom
                );
            }
            1
        }
        let d = Dump { pid };
        unsafe {
            EnumWindows(Some(cb), &d as *const Dump as LPARAM);
        }
    }

    fn send_key(vk: u16, up: bool) -> u32 {
        let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u16 };
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                    time: 0,
                    dwExtraInfo: 0, // NOT TinyWispr's own marker (0x54575350)
                },
            },
        };
        unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) }
    }

    struct AppProc {
        child: Child,
        pid: u32,
        closed: bool,
    }

    impl AppProc {
        fn spawn(
            exe: &Path,
            data_dir: &Path,
            mic_file: &Path,
            unload_secs: Option<u64>,
        ) -> Result<Self, String> {
            let mut cmd = Command::new(exe);
            cmd.env("TINYWISPR_DATA", data_dir)
                .env("TINYWISPR_MIC_FILE", mic_file);
            if let Some(s) = unload_secs {
                cmd.env("TINYWISPR_IDLE_UNLOAD_SECS", s.to_string());
            }
            let child = cmd
                .spawn()
                .map_err(|e| format!("spawn {}: {e}", exe.display()))?;
            let pid = child.id();
            Ok(Self {
                child,
                pid,
                closed: false,
            })
        }

        fn pid(&self) -> u32 {
            self.pid
        }

        fn shutdown_clean(&mut self) {
            if self.closed {
                return;
            }
            self.closed = true;
            // The same message Windows sends at shutdown: hooks and clipboard are released inside it, and
            // the app then ends by itself.
            if let Some(main) = find_window_by_pid_and_title(self.pid, "TinyWispr", false) {
                unsafe {
                    SendMessageW(main, WM_ENDSESSION, 1, 0);
                }
            }
            let deadline = Instant::now() + Duration::from_secs(4);
            while Instant::now() < deadline && matches!(self.child.try_wait(), Ok(None)) {
                thread::sleep(Duration::from_millis(50));
            }
            if matches!(self.child.try_wait(), Ok(None)) {
                println!("Warning: the app had to be ended (pid {})", self.pid);
                let _ = self.child.kill();
            }
            let _ = self.child.wait();
            thread::sleep(Duration::from_millis(200));
        }
    }

    impl Drop for AppProc {
        fn drop(&mut self) {
            self.shutdown_clean();
        }
    }

    struct NotepadProc {
        child: Child,
        hwnd: HWND,
        edit_hwnd: HWND,
    }

    impl NotepadProc {
        fn spawn(file: &Path) -> Result<Self, String> {
            let child = Command::new("notepad.exe")
                .arg(file)
                .spawn()
                .map_err(|e| format!("spawn notepad: {e}"))?;
            let pid = child.id();
            let hwnd = wait_for_any_visible_window(pid, Duration::from_secs(5))
                .ok_or("own Notepad window did not appear")?;
            let edit_cls = wide("Edit");
            let edit_hwnd = unsafe { FindWindowExW(hwnd, null_mut(), edit_cls.as_ptr(), null()) };
            if edit_hwnd.is_null() {
                return Err("could not locate Edit control inside own Notepad".into());
            }
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                let fg = unsafe { GetForegroundWindow() };
                if fg == hwnd {
                    break;
                }
                unsafe {
                    ShowWindow(hwnd, SW_SHOWNORMAL);
                    if SetForegroundWindow(hwnd) == 0 && !fg.is_null() {
                        let me = GetCurrentThreadId();
                        let fg_tid = GetWindowThreadProcessId(fg, null_mut());
                        if fg_tid != 0 && fg_tid != me {
                            let attached = AttachThreadInput(me, fg_tid, 1) != 0;
                            BringWindowToTop(hwnd);
                            SetForegroundWindow(hwnd);
                            if attached {
                                AttachThreadInput(me, fg_tid, 0);
                            }
                        }
                    }
                }
                thread::sleep(Duration::from_millis(50));
            }
            thread::sleep(Duration::from_millis(150));
            Ok(Self {
                child,
                hwnd,
                edit_hwnd,
            })
        }

        fn ensure_foreground(&self) -> Result<(), String> {
            let fg = unsafe { GetForegroundWindow() };
            if fg != self.hwnd {
                let mut fg_pid = 0u32;
                if !fg.is_null() {
                    unsafe { GetWindowThreadProcessId(fg, &mut fg_pid) };
                }
                let title = if fg.is_null() {
                    "<none>".into()
                } else {
                    window_title(fg)
                };
                return Err(format!(
                    "own Notepad is not foreground (fg_pid={fg_pid}, title={title:?}); giving up cleanly"
                ));
            }
            Ok(())
        }

        fn read_text(&self) -> String {
            let len = unsafe { SendMessageW(self.edit_hwnd, WM_GETTEXTLENGTH, 0, 0) } as usize;
            if len == 0 {
                return String::new();
            }
            let mut buf = vec![0u16; len + 2];
            let copied = unsafe {
                SendMessageW(
                    self.edit_hwnd,
                    WM_GETTEXT,
                    buf.len(),
                    buf.as_mut_ptr() as LPARAM,
                )
            } as usize;
            String::from_utf16_lossy(&buf[..copied.min(buf.len())])
        }

        fn clear_text(&self) {
            let empty = wide("");
            unsafe {
                SendMessageW(self.edit_hwnd, WM_SETTEXT, 0, empty.as_ptr() as LPARAM);
            }
        }

        fn wait_for_non_empty(&self, limit: Duration) -> Result<String, String> {
            let deadline = Instant::now() + limit;
            while Instant::now() < deadline {
                let s = self.read_text();
                if !s.trim().is_empty() {
                    return Ok(s);
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err("timed out waiting for text in Notepad".into())
        }
    }

    impl Drop for NotepadProc {
        fn drop(&mut self) {
            self.clear_text();
            unsafe {
                PostMessageW(self.hwnd, WM_CLOSE, 0, 0);
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if let Ok(Some(_)) = self.child.try_wait() {
                    return;
                }
                thread::sleep(Duration::from_millis(50));
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    struct DirGuard(PathBuf);
    impl Drop for DirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    // ---- Window lookup ----

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn window_title(hwnd: HWND) -> String {
        let mut buf = [0u16; 256];
        let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if n <= 0 {
            String::new()
        } else {
            String::from_utf16_lossy(&buf[..n as usize])
        }
    }

    fn window_rect(hwnd: HWND) -> RECT {
        let mut r = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        unsafe {
            GetWindowRect(hwnd, &mut r);
        }
        r
    }

    fn find_window_by_pid_and_title(pid: u32, title: &str, must_be_visible: bool) -> Option<HWND> {
        struct Search<'a> {
            pid: u32,
            title: &'a str,
            must_be_visible: bool,
            found: Option<HWND>,
        }
        unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> i32 {
            let s = unsafe { &mut *(lparam as *mut Search<'_>) };
            let mut wpid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, &mut wpid) };
            if wpid != s.pid {
                return 1;
            }
            if s.must_be_visible && unsafe { IsWindowVisible(hwnd) == 0 } {
                return 1;
            }
            if window_title(hwnd) == s.title {
                s.found = Some(hwnd);
                return 0;
            }
            1
        }
        let mut search = Search {
            pid,
            title,
            must_be_visible,
            found: None,
        };
        unsafe {
            EnumWindows(Some(cb), &mut search as *mut Search<'_> as LPARAM);
        }
        search.found
    }

    fn wait_for_window(pid: u32, title: &str, visible: bool, limit: Duration) -> Option<HWND> {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            if let Some(h) = find_window_by_pid_and_title(pid, title, visible) {
                return Some(h);
            }
            thread::sleep(Duration::from_millis(30));
        }
        None
    }

    fn wait_for_any_visible_window(pid: u32, limit: Duration) -> Option<HWND> {
        struct Search {
            pid: u32,
            found: Option<HWND>,
        }
        unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> i32 {
            let s = unsafe { &mut *(lparam as *mut Search) };
            let mut wpid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, &mut wpid) };
            if wpid == s.pid && unsafe { IsWindowVisible(hwnd) != 0 } {
                let r = window_rect(hwnd);
                if r.right - r.left > 50 && r.bottom - r.top > 50 {
                    s.found = Some(hwnd);
                    return 0;
                }
            }
            1
        }
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            let mut s = Search { pid, found: None };
            unsafe {
                EnumWindows(Some(cb), &mut s as *mut Search as LPARAM);
            }
            if s.found.is_some() {
                return s.found;
            }
            thread::sleep(Duration::from_millis(50));
        }
        None
    }

    // ---- Clipboard save / restore ----

    fn is_gdi_or_private_format(fmt: u32) -> bool {
        let Ok(f) = u16::try_from(fmt) else {
            return false;
        };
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

    struct ClipboardGuard {
        saved: Vec<(u32, Vec<u8>)>,
    }

    impl ClipboardGuard {
        fn capture() -> Result<Self, String> {
            let mut saved = Vec::new();
            open_clipboard_retry()?;
            unsafe {
                let mut fmt = EnumClipboardFormats(0);
                while fmt != 0 {
                    if !is_gdi_or_private_format(fmt) {
                        let h = GetClipboardData(fmt);
                        if !h.is_null() {
                            let sz = GlobalSize(h as HGLOBAL);
                            if sz > 0 && sz <= 16 * 1024 * 1024 {
                                let ptr = GlobalLock(h as HGLOBAL) as *const u8;
                                if !ptr.is_null() {
                                    let bytes = std::slice::from_raw_parts(ptr, sz).to_vec();
                                    GlobalUnlock(h as HGLOBAL);
                                    saved.push((fmt, bytes));
                                }
                            }
                        }
                    }
                    fmt = EnumClipboardFormats(fmt);
                }
                CloseClipboard();
            }
            Ok(Self { saved })
        }
    }

    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            if open_clipboard_retry().is_err() {
                return;
            }
            unsafe {
                EmptyClipboard();
                for (fmt, bytes) in &self.saved {
                    let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
                    if !h.is_null() {
                        let ptr = GlobalLock(h) as *mut u8;
                        if !ptr.is_null() {
                            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
                            GlobalUnlock(h);
                            if SetClipboardData(*fmt, h as HANDLE).is_null() {
                                GlobalFree(h);
                            }
                        } else {
                            GlobalFree(h);
                        }
                    }
                }
                CloseClipboard();
            }
        }
    }

    fn open_clipboard_retry() -> Result<(), String> {
        for _ in 0..20 {
            if unsafe { OpenClipboard(null_mut()) != 0 } {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(25));
        }
        Err("could not open clipboard".into())
    }

    fn set_clipboard_text(text: &str) -> Result<(), String> {
        let utf16: Vec<u16> = OsStr::new(text).encode_wide().chain(Some(0)).collect();
        let byte_len = utf16.len() * 2;
        open_clipboard_retry()?;
        let ok = unsafe {
            EmptyClipboard();
            let h = GlobalAlloc(GMEM_MOVEABLE, byte_len);
            let placed = if !h.is_null() {
                let ptr = GlobalLock(h) as *mut u16;
                if !ptr.is_null() {
                    std::ptr::copy_nonoverlapping(utf16.as_ptr(), ptr, utf16.len());
                    GlobalUnlock(h);
                    if SetClipboardData(u32::from(CF_UNICODETEXT), h as HANDLE).is_null() {
                        GlobalFree(h);
                        false
                    } else {
                        true
                    }
                } else {
                    GlobalFree(h);
                    false
                }
            } else {
                false
            };
            CloseClipboard();
            placed
        };
        if ok {
            Ok(())
        } else {
            Err("failed to set clipboard sentinel".into())
        }
    }

    fn get_clipboard_text() -> Result<String, String> {
        open_clipboard_retry()?;
        let out = unsafe {
            let h = GetClipboardData(u32::from(CF_UNICODETEXT));
            let text = if h.is_null() {
                String::new()
            } else {
                let ptr = GlobalLock(h as HGLOBAL) as *const u16;
                if ptr.is_null() {
                    String::new()
                } else {
                    let max_u16 = GlobalSize(h as HGLOBAL) / 2;
                    let slice = std::slice::from_raw_parts(ptr, max_u16);
                    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
                    let s = String::from_utf16_lossy(&slice[..end]);
                    GlobalUnlock(h as HGLOBAL);
                    s
                }
            };
            CloseClipboard();
            text
        };
        Ok(out)
    }

    // ---- Process tree CPU and memory measurement ----

    fn print_memory(label: &str, pid: u32) {
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        let ok = unsafe {
            let ok = GetProcessMemoryInfo(
                h,
                &mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
                pmc.cb,
            ) != 0;
            CloseHandle(h);
            ok
        };
        if ok {
            println!(
                "Memory [{label}]: working set {:.1} MB, private {:.1} MB",
                pmc.WorkingSetSize as f64 / 1_048_576.0,
                pmc.PrivateUsage as f64 / 1_048_576.0
            );
        }
    }

    fn filetime_to_u64(ft: FILETIME) -> u64 {
        ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
    }

    fn cpu_100ns(pid: u32) -> u64 {
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        let mut c = FILETIME::default();
        let mut e = FILETIME::default();
        let mut k = FILETIME::default();
        let mut u = FILETIME::default();
        unsafe {
            GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u);
            CloseHandle(h);
        }
        filetime_to_u64(k) + filetime_to_u64(u)
    }

    fn print_idle_cpu(pid: u32) {
        let before = cpu_100ns(pid);
        thread::sleep(Duration::from_secs(10));
        let ms = cpu_100ns(pid).saturating_sub(before) as f64 / 10_000.0;
        println!("Idle CPU over 10 s: {ms:.1} ms");
    }
}
