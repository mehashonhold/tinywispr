//! Dictation first: a higher process priority while there is speech to record or recognize.

use std::sync::{Mutex, MutexGuard};

use windows_sys::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetPriorityClass,
    IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, SetPriorityClass,
};

/// Guards alive, and the class to go back to (0: nothing was changed).
static STATE: Mutex<(u32, u32)> = Mutex::new((0, 0));

fn state() -> MutexGuard<'static, (u32, u32)> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// While at least one of these lives the process runs at above-normal priority. Measured with the CPU
/// fully busy, that took the median live lag from 260 ms to 42 ms. A class that is already higher is left.
#[must_use]
pub struct PriorityBoost(());

impl PriorityBoost {
    pub fn new() -> Self {
        let mut s = state();
        if s.0 == 0 {
            // SAFETY: the pseudo handle of our own process is always valid.
            unsafe {
                let current = GetPriorityClass(GetCurrentProcess());
                let lower = matches!(
                    current,
                    IDLE_PRIORITY_CLASS | BELOW_NORMAL_PRIORITY_CLASS | NORMAL_PRIORITY_CLASS
                );
                let raised = lower
                    && SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS) != 0;
                s.1 = if raised { current } else { 0 };
            }
        }
        s.0 += 1;
        Self(())
    }
}

impl Default for PriorityBoost {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for PriorityBoost {
    fn drop(&mut self) {
        let mut s = state();
        s.0 -= 1;
        if s.0 == 0 && s.1 != 0 {
            // SAFETY: as above.
            if unsafe { SetPriorityClass(GetCurrentProcess(), s.1) } == 0 {
                crate::log_warn("could not restore the process priority");
            }
            s.1 = 0;
        }
    }
}
