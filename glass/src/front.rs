//! Tells the window thread when another program comes to the front.

use super::*;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};

thread_local! {
    static TO: RefCell<Option<UiHandle>> = const { RefCell::new(None) };
}

extern "system" fn changed(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    TO.with(|to| {
        if let Some(ui) = to.borrow().as_ref() {
            ui.post(api::Event::Front)
        }
    })
}

pub struct Front(HWINEVENTHOOK);
impl Front {
    pub fn watch(ui: &UiHandle) -> Option<Self> {
        TO.set(Some(ui.clone()));
        // Out of context: nothing of ours is loaded into other programs.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(changed),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        (!hook.is_invalid()).then_some(Self(hook))
    }
}
impl Drop for Front {
    fn drop(&mut self) {
        unsafe {
            let _ = UnhookWinEvent(self.0);
        }
    }
}
