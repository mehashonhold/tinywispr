use std::ptr::null_mut;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
};

/// Bring our own test window to the front. Windows refuses that to a program that was not just used, unless
/// it shares the input state of the window in front. The caller still has to check that it worked.
pub fn bring_to_front(hwnd: HWND) {
    unsafe {
        let me = GetCurrentThreadId();
        let front = GetWindowThreadProcessId(GetForegroundWindow(), null_mut());
        let attached = front != 0 && front != me && AttachThreadInput(me, front, 1) != 0;
        SetForegroundWindow(hwnd);
        if attached {
            AttachThreadInput(me, front, 0);
        }
    }
}
