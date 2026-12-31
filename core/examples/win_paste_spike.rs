//! Paste spike.
//!
//! Tests delayed-rendering clipboard paste across four targets:
//! 1. Our own Win32 EDIT window
//! 2. Notepad
//! 3. Microsoft Edge (local HTML file with textarea, isolated temp --user-data-dir)
//! 4. conhost (cmd.exe with CREATE_NEW_CONSOLE)
//!
//! Safety: saves and restores the user's clipboard on exit; only sends Ctrl+V after
//! verifying GetForegroundWindow() belongs to the exact PID we created; closes only
//! what it opened.

#[cfg(not(windows))]
fn main() {
    eprintln!("win_paste_spike is Windows-only");
}

#[cfg(windows)]
mod win_spike {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Child, Command};
    use std::ptr::{null, null_mut};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{
        FALSE, GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM,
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
        CF_BITMAP, CF_DSPBITMAP, CF_DSPENHMETAFILE, CF_DSPMETAFILEPICT, CF_ENHMETAFILE,
        CF_GDIOBJFIRST, CF_GDIOBJLAST, CF_METAFILEPICT, CF_OWNERDISPLAY, CF_PALETTE,
        CF_PRIVATEFIRST, CF_PRIVATELAST, CF_UNICODETEXT,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC,
        MapVirtualKeyW, SendInput, SetFocus,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, ES_MULTILINE,
        FindWindowExW, GWLP_USERDATA, GetForegroundWindow, GetWindowLongPtrW, GetWindowTextLengthW,
        GetWindowTextW, GetWindowThreadProcessId, HWND_MESSAGE, MSG, MsgWaitForMultipleObjects,
        PM_REMOVE, PeekMessageW, QS_ALLINPUT, RegisterClassExW, SW_SHOWNORMAL, SendMessageW,
        SetForegroundWindow, SetWindowLongPtrW, ShowWindow, TranslateMessage, UnregisterClassW,
        WM_CLOSE, WM_DESTROYCLIPBOARD, WM_RENDERALLFORMATS, WM_RENDERFORMAT, WNDCLASSEXW, WS_CHILD,
        WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    };

    const EXTRA_INFO: usize = 0x54575350;
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    const WM_GETTEXT: u32 = 0x000D;
    const WM_GETTEXTLENGTH: u32 = 0x000E;
    const VK_CONTROL: u16 = 0x11;
    const VK_RETURN: u16 = 0x0D;
    const VK_V: u16 = 0x56;

    const MAX_SAVE_BYTES: usize = 32 * 1024 * 1024;
    const SENTINEL_CLIP: &str = "TINYWISPR_SPIKE_PREVIOUS_CLIPBOARD_98765";
    const PASTE_TEXT: &str = "Hello from TinyWispr spike.";

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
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

    #[derive(Clone)]
    struct SavedClipboard {
        formats: Vec<(u32, Vec<u8>)>,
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

        unsafe fn apply(&self) {
            unsafe {
                if self.exclude_monitor != 0 {
                    set_bytes(self.exclude_monitor, &0u32.to_ne_bytes());
                }
                if self.can_history != 0 {
                    set_bytes(self.can_history, &0u32.to_ne_bytes());
                }
                if self.can_cloud != 0 {
                    set_bytes(self.can_cloud, &0u32.to_ne_bytes());
                }
            }
        }
    }

    unsafe fn set_bytes(fmt: u32, bytes: &[u8]) -> bool {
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

    fn utf16_bytes(text: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity((text.len() + 1) * 2);
        for u in text.encode_utf16().chain(Some(0)) {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out
    }

    fn open_clipboard_retry(hwnd: HWND) -> bool {
        for _ in 0..10 {
            if unsafe { OpenClipboard(hwnd) } != FALSE {
                return true;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        false
    }

    fn save_clipboard(owner: HWND) -> Option<SavedClipboard> {
        if !open_clipboard_retry(owner) {
            return None;
        }
        let mut formats = Vec::new();
        let mut total = 0usize;
        unsafe {
            let mut fmt = EnumClipboardFormats(0);
            while fmt != 0 {
                if !is_gdi_or_unsaveable(fmt) {
                    let h = GetClipboardData(fmt);
                    if !h.is_null() {
                        let size = GlobalSize(h as HGLOBAL);
                        if size > 0 && total.saturating_add(size) <= MAX_SAVE_BYTES {
                            let ptr = GlobalLock(h as HGLOBAL);
                            if !ptr.is_null() {
                                let slice = std::slice::from_raw_parts(ptr as *const u8, size);
                                formats.push((fmt, slice.to_vec()));
                                total += size;
                                GlobalUnlock(h as HGLOBAL);
                            }
                        } else if total.saturating_add(size) > MAX_SAVE_BYTES {
                            formats.clear();
                            break;
                        }
                    }
                }
                fmt = EnumClipboardFormats(fmt);
            }
            CloseClipboard();
        }
        Some(SavedClipboard { formats })
    }

    fn restore_clipboard(owner: HWND, saved: &SavedClipboard, excl: Option<&ExclusionFormats>) {
        if !open_clipboard_retry(owner) {
            return;
        }
        unsafe {
            EmptyClipboard();
            for (fmt, data) in &saved.formats {
                set_bytes(*fmt, data);
            }
            if let Some(ex) = excl {
                ex.apply();
            }
            CloseClipboard();
        }
    }

    fn set_clipboard_text_plain(owner: HWND, text: &str) -> bool {
        if !open_clipboard_retry(owner) {
            return false;
        }
        unsafe {
            EmptyClipboard();
            let ok = set_bytes(CF_UNICODETEXT as u32, &utf16_bytes(text));
            CloseClipboard();
            ok
        }
    }

    fn read_clipboard_text(owner: HWND) -> Option<String> {
        if !open_clipboard_retry(owner) {
            return None;
        }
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
                    let s = String::from_utf16_lossy(&units[..len]);
                    GlobalUnlock(h as HGLOBAL);
                    Some(s)
                }
            }
        };
        unsafe { CloseClipboard() };
        res
    }

    struct UserClipboardGuard {
        saved: Option<SavedClipboard>,
    }

    impl Drop for UserClipboardGuard {
        fn drop(&mut self) {
            if let Some(ref saved) = self.saved {
                restore_clipboard(null_mut(), saved, None);
            }
        }
    }

    struct RenderEvent {
        ms: u128,
        before_send: bool,
        format: u32,
        opener_hwnd: usize,
        opener_pid: u32,
    }

    struct OwnerState {
        text: String,
        sent: bool,
        t_send: Instant,
        renders: Vec<RenderEvent>,
        render_all_count: usize,
        destroyed: bool,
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
                        let opener = GetOpenClipboardWindow();
                        let mut opener_pid = 0u32;
                        if !opener.is_null() {
                            GetWindowThreadProcessId(opener, &mut opener_pid);
                        }
                        st.renders.push(RenderEvent {
                            ms: st.t_send.elapsed().as_millis(),
                            before_send: !st.sent,
                            format: wparam as u32,
                            opener_hwnd: opener as usize,
                            opener_pid,
                        });
                        if wparam as u32 == CF_UNICODETEXT as u32 && st.sent {
                            set_bytes(CF_UNICODETEXT as u32, &utf16_bytes(&st.text));
                        }
                        return 0;
                    }
                    WM_RENDERALLFORMATS => {
                        st.render_all_count += 1;
                        if OpenClipboard(hwnd) != FALSE {
                            set_bytes(CF_UNICODETEXT as u32, &utf16_bytes(&st.text));
                            CloseClipboard();
                        }
                        return 0;
                    }
                    WM_DESTROYCLIPBOARD => {
                        st.destroyed = true;
                        return 0;
                    }
                    _ => {}
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }

    fn key_input(vk: u16, up: bool) -> INPUT {
        let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                    time: 0,
                    dwExtraInfo: EXTRA_INFO,
                },
            },
        }
    }

    fn send_ctrl_v() {
        let inputs = [
            key_input(VK_CONTROL, false),
            key_input(VK_V, false),
            key_input(VK_V, true),
            key_input(VK_CONTROL, true),
        ];
        unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            );
        }
    }

    fn send_enter() {
        let inputs = [key_input(VK_RETURN, false), key_input(VK_RETURN, true)];
        unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            );
        }
    }

    fn fg_window_and_pid() -> (HWND, u32) {
        unsafe {
            let hwnd = GetForegroundWindow();
            let mut pid = 0u32;
            if !hwnd.is_null() {
                GetWindowThreadProcessId(hwnd, &mut pid);
            }
            (hwnd, pid)
        }
    }

    fn wait_for_fg_pid(expected_pid: u32, timeout: Duration) -> Option<HWND> {
        let start = Instant::now();
        while start.elapsed() < timeout {
            let (hwnd, pid) = fg_window_and_pid();
            if !hwnd.is_null() && pid == expected_pid {
                return Some(hwnd);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    }

    fn get_window_text(hwnd: HWND) -> String {
        unsafe {
            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len as usize) + 1];
            let got = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            String::from_utf16_lossy(&buf[..got.max(0) as usize])
        }
    }

    fn get_edit_text_cross_process(edit_hwnd: HWND) -> String {
        unsafe {
            let len = SendMessageW(edit_hwnd, WM_GETTEXTLENGTH, 0, 0);
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len as usize) + 1];
            let got = SendMessageW(edit_hwnd, WM_GETTEXT, buf.len(), buf.as_mut_ptr() as LPARAM);
            String::from_utf16_lossy(&buf[..got.max(0) as usize])
        }
    }

    fn pump_messages(duration: Duration) {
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

    struct SpikeResult {
        target: &'static str,
        aborted_reason: Option<String>,
        render_count: usize,
        render_details: Vec<String>,
        first_ms: Option<u128>,
        last_ms: Option<u128>,
        text_ok: bool,
        got_text: String,
        clipboard_restored: bool,
    }

    fn run_delayed_paste(
        owner_hwnd: HWND,
        excl: &ExclusionFormats,
        target_pid: u32,
        text: &str,
        extra_pump: &mut dyn FnMut(),
    ) -> Result<(Vec<RenderEvent>, bool), String> {
        // Seed known sentinel clipboard.
        if !set_clipboard_text_plain(owner_hwnd, SENTINEL_CLIP) {
            return Err("failed to seed sentinel clipboard".into());
        }
        let saved = save_clipboard(owner_hwnd).ok_or("failed to save sentinel clipboard")?;

        let mut state = Box::new(OwnerState {
            text: text.to_string(),
            sent: false,
            t_send: Instant::now(),
            renders: Vec::new(),
            render_all_count: 0,
            destroyed: false,
        });
        let state_ptr: *mut OwnerState = &mut *state;

        // Take ownership with delayed rendering + exclusion formats.
        // Arm GWLP_USERDATA after EmptyClipboard() because EmptyClipboard() synchronously
        // sends WM_DESTROYCLIPBOARD to owner_hwnd if owner_hwnd was already the owner.
        if !open_clipboard_retry(owner_hwnd) {
            return Err("failed to open clipboard for delayed render".into());
        }
        unsafe {
            EmptyClipboard();
            SetWindowLongPtrW(owner_hwnd, GWLP_USERDATA, state_ptr as isize);
            SetClipboardData(CF_UNICODETEXT as u32, null_mut());
            excl.apply();
            CloseClipboard();
        }

        // Let any eager clipboard monitor (e.g. IDMan) finish its WM_CLIPBOARDUPDATE read
        // before we send Ctrl+V, so it does not collide with single-try OpenClipboard targets.
        let settle = Instant::now();
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        while settle.elapsed() < Duration::from_millis(25) {
            while unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) } != FALSE {
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            let rem = 25u32.saturating_sub(settle.elapsed().as_millis() as u32);
            if rem == 0 {
                break;
            }
            unsafe {
                MsgWaitForMultipleObjects(0, null(), FALSE, rem, QS_ALLINPUT);
            }
        }
        let pre_send_renders = state.renders.len();

        // Verify foreground PID immediately before sending keys.
        let (_, fg_pid) = fg_window_and_pid();
        if fg_pid != target_pid {
            restore_clipboard(owner_hwnd, &saved, Some(excl));
            unsafe { SetWindowLongPtrW(owner_hwnd, GWLP_USERDATA, 0) };
            return Err(format!(
                "foreground PID {fg_pid} != expected target PID {target_pid}; aborted before SendInput"
            ));
        }

        state.sent = true;
        state.t_send = Instant::now();
        send_ctrl_v();

        // Pump up to 2.5 s; if rendered after Ctrl+V, wait 500 ms after last render.
        // If an external monitor already forced rendering before Ctrl+V, wait 1500 ms quiet.
        let start = Instant::now();
        let mut last_render_at: Option<Instant> = None;
        let mut seen_renders = pre_send_renders;
        loop {
            while unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) } != FALSE {
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            extra_pump();

            if state.renders.len() > seen_renders {
                seen_renders = state.renders.len();
                last_render_at = Some(Instant::now());
            }

            let wait_ms = if let Some(last) = last_render_at {
                let elapsed = last.elapsed();
                if elapsed >= Duration::from_millis(500) {
                    break;
                }
                (500 - elapsed.as_millis() as u32).max(1)
            } else if pre_send_renders > 0 {
                let elapsed = start.elapsed();
                if elapsed >= Duration::from_millis(1500) {
                    break;
                }
                (1500 - elapsed.as_millis() as u32).max(1)
            } else {
                let elapsed = start.elapsed();
                if elapsed >= Duration::from_millis(2500) {
                    break;
                }
                (2500 - elapsed.as_millis() as u32).max(1)
            };
            if state.destroyed {
                break;
            }
            unsafe {
                MsgWaitForMultipleObjects(0, null(), FALSE, wait_ms, QS_ALLINPUT);
            }
        }

        // Restore saved clipboard if we still own it.
        let still_owner = unsafe { GetClipboardOwner() == owner_hwnd };
        if still_owner && !state.destroyed {
            restore_clipboard(owner_hwnd, &saved, Some(excl));
        }

        unsafe { SetWindowLongPtrW(owner_hwnd, GWLP_USERDATA, 0) };

        let restored = read_clipboard_text(owner_hwnd).as_deref() == Some(SENTINEL_CLIP);
        let renders = std::mem::take(&mut state.renders);
        Ok((renders, restored))
    }

    fn run_direct_paste(
        owner_hwnd: HWND,
        excl: &ExclusionFormats,
        target_pid: u32,
        text: &str,
    ) -> Result<(Vec<RenderEvent>, bool), String> {
        if !set_clipboard_text_plain(owner_hwnd, SENTINEL_CLIP) {
            return Err("failed to seed sentinel clipboard".into());
        }
        let saved = save_clipboard(owner_hwnd).ok_or("failed to save sentinel clipboard")?;

        let mut state = Box::new(OwnerState {
            text: text.to_string(),
            sent: false,
            t_send: Instant::now(),
            renders: Vec::new(),
            render_all_count: 0,
            destroyed: false,
        });
        let state_ptr: *mut OwnerState = &mut *state;

        if !open_clipboard_retry(owner_hwnd) {
            return Err("failed to open clipboard for direct paste".into());
        }
        unsafe {
            EmptyClipboard();
            SetWindowLongPtrW(owner_hwnd, GWLP_USERDATA, state_ptr as isize);
            set_bytes(CF_UNICODETEXT as u32, &utf16_bytes(text));
            excl.apply();
            CloseClipboard();
        }

        let (_, fg_pid) = fg_window_and_pid();
        if fg_pid != target_pid {
            restore_clipboard(owner_hwnd, &saved, Some(excl));
            unsafe { SetWindowLongPtrW(owner_hwnd, GWLP_USERDATA, 0) };
            return Err(format!(
                "foreground PID {fg_pid} != expected target PID {target_pid}; aborted before SendInput"
            ));
        }

        state.sent = true;
        state.t_send = Instant::now();
        send_ctrl_v();

        // Wait 1.5 s of quiet, pumping messages so WM_DESTROYCLIPBOARD is noticed.
        let start = Instant::now();
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        loop {
            while unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) } != FALSE {
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if state.destroyed {
                break;
            }
            let elapsed = start.elapsed();
            if elapsed >= Duration::from_millis(1500) {
                break;
            }
            let wait_ms = (1500 - elapsed.as_millis() as u32).max(1);
            unsafe {
                MsgWaitForMultipleObjects(0, null(), FALSE, wait_ms, QS_ALLINPUT);
            }
        }

        let still_owner = unsafe { GetClipboardOwner() == owner_hwnd };
        if still_owner && !state.destroyed {
            restore_clipboard(owner_hwnd, &saved, Some(excl));
        }
        unsafe { SetWindowLongPtrW(owner_hwnd, GWLP_USERDATA, 0) };

        let restored = read_clipboard_text(owner_hwnd).as_deref() == Some(SENTINEL_CLIP);
        Ok((vec![], restored))
    }

    fn run_paste_mode(
        direct: bool,
        owner_hwnd: HWND,
        excl: &ExclusionFormats,
        target_pid: u32,
        text: &str,
    ) -> Result<(Vec<RenderEvent>, bool), String> {
        if direct {
            run_direct_paste(owner_hwnd, excl, target_pid, text)
        } else {
            run_delayed_paste(owner_hwnd, excl, target_pid, text, &mut || {})
        }
    }

    fn summarize(
        target: &'static str,
        target_pid: u32,
        res: Result<(Vec<RenderEvent>, bool), String>,
        got_text: String,
    ) -> SpikeResult {
        match res {
            Err(reason) => SpikeResult {
                target,
                aborted_reason: Some(reason),
                render_count: 0,
                render_details: vec![],
                first_ms: None,
                last_ms: None,
                text_ok: false,
                got_text,
                clipboard_restored: false,
            },
            Ok((renders, restored)) => {
                let first_ms = renders.first().map(|r| r.ms);
                let last_ms = renders.last().map(|r| r.ms);
                let details = renders
                    .iter()
                    .map(|r| {
                        let who = if r.opener_pid == target_pid {
                            format!("target(pid={})", r.opener_pid)
                        } else if r.opener_hwnd == 0 {
                            "opener_hwnd=NULL(pid=0)".to_string()
                        } else {
                            format!("OTHER(hwnd=0x{:X},pid={})", r.opener_hwnd, r.opener_pid)
                        };
                        let phase = if r.before_send {
                            "pre-Ctrl+V"
                        } else {
                            "post-Ctrl+V"
                        };
                        format!("@{}ms({phase}) fmt={} by {}", r.ms, r.format, who)
                    })
                    .collect();
                let text_ok = got_text.trim() == PASTE_TEXT;
                SpikeResult {
                    target,
                    aborted_reason: None,
                    render_count: renders.len(),
                    render_details: details,
                    first_ms,
                    last_ms,
                    text_ok,
                    got_text,
                    clipboard_restored: restored,
                }
            }
        }
    }

    fn test_own_edit(owner_hwnd: HWND, excl: &ExclusionFormats, direct: bool) -> SpikeResult {
        let hinst = unsafe { GetModuleHandleW(null()) };
        let class_name = wide("TinyWisprSpikeEditHost");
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
                wide("TinyWispr Paste Spike").as_ptr(),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                100,
                100,
                400,
                200,
                null_mut(),
                null_mut(),
                hinst,
                null(),
            )
        };
        let edit = unsafe {
            CreateWindowExW(
                0,
                wide("EDIT").as_ptr(),
                wide("").as_ptr(),
                WS_CHILD | WS_VISIBLE | (ES_MULTILINE as u32),
                10,
                10,
                360,
                140,
                host,
                null_mut(),
                hinst,
                null(),
            )
        };
        unsafe {
            ShowWindow(host, SW_SHOWNORMAL);
            SetForegroundWindow(host);
            SetFocus(edit);
        }
        pump_messages(Duration::from_millis(150));

        let my_pid = unsafe { GetCurrentProcessId() };
        let res = if wait_for_fg_pid(my_pid, Duration::from_secs(2)).is_none() {
            Err("own edit window did not become foreground".into())
        } else {
            run_paste_mode(direct, owner_hwnd, excl, my_pid, PASTE_TEXT)
        };

        pump_messages(Duration::from_millis(100));
        let got = get_window_text(edit);
        unsafe {
            DestroyWindow(host);
            UnregisterClassW(class_name.as_ptr(), hinst);
        }
        summarize("Own EDIT", my_pid, res, got)
    }

    fn close_child(mut child: Child, hwnd: Option<HWND>) {
        if let Some(h) = hwnd {
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(h, WM_CLOSE, 0, 0);
            }
        }
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(800) {
            if let Ok(Some(_)) = child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    fn test_notepad(owner_hwnd: HWND, excl: &ExclusionFormats, direct: bool) -> SpikeResult {
        let mut child = match Command::new("notepad.exe").spawn() {
            Ok(c) => c,
            Err(e) => {
                return summarize(
                    "Notepad",
                    0,
                    Err(format!("spawn failed: {e}")),
                    String::new(),
                );
            }
        };
        let pid = child.id();
        let fg = wait_for_fg_pid(pid, Duration::from_secs(5));
        let Some(hwnd) = fg else {
            let _ = child.kill();
            let _ = child.wait();
            let (_, cur) = fg_window_and_pid();
            return summarize(
                "Notepad",
                pid,
                Err(format!("not foreground (fg pid={cur}, expected={pid})")),
                String::new(),
            );
        };
        std::thread::sleep(Duration::from_millis(200));

        let res = run_paste_mode(direct, owner_hwnd, excl, pid, PASTE_TEXT);
        std::thread::sleep(Duration::from_millis(100));

        let edit = unsafe { FindWindowExW(hwnd, null_mut(), wide("Edit").as_ptr(), null()) };
        let got = if !edit.is_null() {
            get_edit_text_cross_process(edit)
        } else {
            String::new()
        };

        // Kill Notepad directly so it never pops up a "Save changes?" dialog.
        let _ = child.kill();
        let _ = child.wait();
        summarize("Notepad", pid, res, got)
    }

    fn test_edge(owner_hwnd: HWND, excl: &ExclusionFormats, direct: bool) -> SpikeResult {
        let edge_candidates = [
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        ];
        let Some(edge_exe) = edge_candidates
            .iter()
            .find(|p| std::path::Path::new(p).exists())
        else {
            return summarize("Edge", 0, Err("msedge.exe not found".into()), String::new());
        };

        let base_dir = std::env::temp_dir().join(format!("tinywispr-edge-spike-{}", unsafe {
            GetCurrentProcessId()
        }));
        let profile_dir = base_dir.join("profile");
        let html_path = base_dir.join("index.html");
        let _ = std::fs::remove_dir_all(&base_dir);
        let _ = std::fs::create_dir_all(&profile_dir);
        let html = r#"<!doctype html>
<html><head><meta charset="utf-8"><title>SPIKE_LOADING</title></head>
<body><textarea id="t" autofocus style="width:90vw;height:80vh"></textarea>
<script>
const t = document.getElementById('t');
function focusIt() {
  t.focus();
  if (!t.value && document.activeElement === t) document.title = 'SPIKE_READY';
}
t.addEventListener('focus', () => { if (!t.value) document.title = 'SPIKE_READY'; });
t.addEventListener('input', () => { document.title = 'SPIKE_VAL:' + t.value; });
window.addEventListener('focus', focusIt);
setInterval(focusIt, 50);
focusIt();
</script></body></html>"#;
        if let Err(e) = std::fs::write(&html_path, html) {
            return summarize("Edge", 0, Err(format!("write html: {e}")), String::new());
        }
        let file_url = format!("file:///{}", html_path.to_string_lossy().replace('\\', "/"));

        let child = match Command::new(edge_exe)
            .arg(format!("--user-data-dir={}", profile_dir.display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--disable-sync")
            .arg(format!("--app={file_url}"))
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&base_dir);
                return summarize("Edge", 0, Err(format!("spawn edge: {e}")), String::new());
            }
        };
        let pid = child.id();
        let fg = wait_for_fg_pid(pid, Duration::from_secs(10));
        let Some(hwnd) = fg else {
            let (_, cur) = fg_window_and_pid();
            close_child(child, None);
            let _ = std::fs::remove_dir_all(&base_dir);
            return summarize(
                "Edge",
                pid,
                Err(format!(
                    "Edge not foreground (fg pid={cur}, expected={pid})"
                )),
                String::new(),
            );
        };

        // Wait until our page loads and sets title to SPIKE_READY.
        let load_start = Instant::now();
        while load_start.elapsed() < Duration::from_secs(8) {
            if get_window_text(hwnd).contains("SPIKE_READY") {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_millis(300));

        let res = run_paste_mode(direct, owner_hwnd, excl, pid, PASTE_TEXT);
        std::thread::sleep(Duration::from_millis(200));

        let title = get_window_text(hwnd);
        let got = title
            .split_once("SPIKE_VAL:")
            .map(|(_, rest)| {
                // Edge appends " - Personal - Microsoft​ Edge" to the title.
                rest.split(" - ").next().unwrap_or(rest).to_string()
            })
            .unwrap_or(title);

        close_child(child, Some(hwnd));
        std::thread::sleep(Duration::from_millis(300));
        let _ = std::fs::remove_dir_all(&base_dir);
        summarize("Edge", pid, res, got)
    }

    fn test_conhost(owner_hwnd: HWND, excl: &ExclusionFormats, direct: bool) -> SpikeResult {
        let pid_self = unsafe { GetCurrentProcessId() };
        let out_path: PathBuf =
            std::env::temp_dir().join(format!("tinywispr-conhost-spike-{pid_self}.txt"));
        let bat_path: PathBuf =
            std::env::temp_dir().join(format!("tinywispr-conhost-spike-{pid_self}.cmd"));
        let _ = std::fs::remove_file(&out_path);
        let bat_body = format!(
            "@echo off\r\nsetlocal EnableDelayedExpansion\r\nset /p LINE=<CON\r\necho(!LINE!>\"{}\"\r\n",
            out_path.display()
        );
        if let Err(e) = std::fs::write(&bat_path, bat_body) {
            return summarize(
                "conhost (cmd.exe)",
                0,
                Err(format!("write bat: {e}")),
                String::new(),
            );
        }

        let mut child = match Command::new("cmd.exe")
            .raw_arg(format!("/S /C \"\"{}\"\"", bat_path.display()))
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                let _ = std::fs::remove_file(&bat_path);
                return summarize(
                    "conhost (cmd.exe)",
                    0,
                    Err(format!("spawn cmd: {e}")),
                    String::new(),
                );
            }
        };
        let pid = child.id();
        let fg = wait_for_fg_pid(pid, Duration::from_secs(5));
        let Some(_hwnd) = fg else {
            let (_, cur) = fg_window_and_pid();
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&bat_path);
            return summarize(
                "conhost (cmd.exe)",
                pid,
                Err(format!(
                    "conhost not foreground (fg pid={cur}, expected={pid})"
                )),
                String::new(),
            );
        };
        std::thread::sleep(Duration::from_millis(250));

        let res = run_paste_mode(direct, owner_hwnd, excl, pid, PASTE_TEXT);

        // Submit the pasted line with Enter only if our cmd.exe is STILL foreground.
        let (_, fg_pid_now) = fg_window_and_pid();
        if fg_pid_now == pid {
            send_enter();
            let wait_start = Instant::now();
            while wait_start.elapsed() < Duration::from_secs(2) {
                if let Ok(Some(_)) = child.try_wait() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let _ = child.kill();
        let _ = child.wait();

        let got = std::fs::read_to_string(&out_path).unwrap_or_default();
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(&bat_path);
        summarize("conhost (cmd.exe)", pid, res, got)
    }

    pub fn run() {
        let hinst = unsafe { GetModuleHandleW(null()) };
        let class_name = wide("TinyWisprSpikeClipOwner");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(owner_wndproc),
            hInstance: hinst,
            lpszClassName: class_name.as_ptr(),
            ..unsafe { std::mem::zeroed() }
        };
        unsafe { RegisterClassExW(&wc) };
        let owner_hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                wide("TinyWisprSpikeOwner").as_ptr(),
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
        assert!(!owner_hwnd.is_null(), "failed to create owner window");

        // Save user's real clipboard and restore automatically on exit.
        let _guard = UserClipboardGuard {
            saved: save_clipboard(owner_hwnd),
        };
        let excl = ExclusionFormats::register();

        let arg = std::env::args().nth(1);
        let direct = arg.as_deref() == Some("--direct");
        let results: Vec<SpikeResult> = match arg.as_deref() {
            Some("conhost") => vec![test_conhost(owner_hwnd, &excl, false)],
            _ => vec![
                test_own_edit(owner_hwnd, &excl, direct),
                test_notepad(owner_hwnd, &excl, direct),
                test_edge(owner_hwnd, &excl, direct),
                test_conhost(owner_hwnd, &excl, direct),
            ],
        };
        println!(
            "Mode: {}",
            if direct {
                "direct placement (1.5 s quiet restore)"
            } else {
                "delayed rendering"
            }
        );

        println!(
            "\n{:<18} | {:<8} | {:<12} | {:<7} | {:<8} | Details",
            "Target", "Renders", "ms", "Text OK", "Restored"
        );
        println!("{}", "-".repeat(95));
        for r in &results {
            if let Some(ref reason) = r.aborted_reason {
                println!(
                    "{:<18} | {:<8} | {:<12} | {:<7} | {:<8} | ABORTED: {}",
                    r.target, "-", "-", "no", "-", reason
                );
            } else {
                let ms_str = match (r.first_ms, r.last_ms) {
                    (Some(a), Some(b)) if a == b => format!("{a} ms"),
                    (Some(a), Some(b)) => format!("{a}..{b} ms"),
                    _ => "none".into(),
                };
                println!(
                    "{:<18} | {:<8} | {:<12} | {:<7} | {:<8} | {} | got={:?}",
                    r.target,
                    r.render_count,
                    ms_str,
                    if r.text_ok { "yes" } else { "NO" },
                    if r.clipboard_restored { "yes" } else { "NO" },
                    r.render_details.join(", "),
                    r.got_text.trim(),
                );
            }
        }

        unsafe {
            DestroyWindow(owner_hwnd);
            UnregisterClassW(class_name.as_ptr(), hinst);
        }
    }
}

#[cfg(windows)]
fn main() {
    win_spike::run();
}
