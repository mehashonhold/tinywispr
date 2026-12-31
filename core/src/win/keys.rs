//! Global low-level keyboard hook, shortcut matching, rebinding capture, and session-away events
//! (section 7).
//!
//! All classification and swallowing logic lives in the pure [`KeyTracker`] struct so it can be
//! thoroughly unit-tested without Win32 hooks. The Win32 thread runs at `THREAD_PRIORITY_HIGHEST`,
//! renews its hooks every 10 s without gaps or duplicate events, and forwards events to a separate
//! delivery thread so user callbacks can never stall the low-level hook.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{FALSE, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetForegroundWindow, GetMessageW, HHOOK, KBDLLHOOKSTRUCT, KillTimer, PBT_APMSUSPEND,
    PostMessageW, PostQuitMessage, RegisterClassExW, SetTimer, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, UnregisterClassW, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP,
    WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_POWERBROADCAST, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_SYSKEYUP,
    WM_TIMER, WM_USER, WM_WTSSESSION_CHANGE, WM_XBUTTONDOWN, WNDCLASSEXW, WTS_CONSOLE_DISCONNECT,
    WTS_REMOTE_DISCONNECT, WTS_SESSION_LOCK,
};

use crate::settings::{Shortcut, vk};
use crate::win::OUR_EXTRA_INFO;

/// Unused virtual key sent when Alt or Win is part of a swallowed shortcut so Windows does not
/// activate a menu bar or the Start menu when the modifier is released.
const VK_MENU_MASK: u16 = 0xE8;

/// Scan code of the synthetic Left Ctrl injected by Windows AltGr keyboard layouts.
pub const ALTGR_FAKE_LCTRL_SCAN: u32 = 0x21D;

/// If another key-down arrives for a held key after more than 1500 ms with no intervening up,
/// assume the release was lost (e.g. UAC prompt or lock screen).
const LOST_RELEASE_MS: u64 = 1500;

const TIMER_RENEW_HOOKS: usize = 1;
const TIMER_POLL_STATE: usize = 2;
const TIMER_CAPTURE_TIMEOUT: usize = 3;

const RENEW_INTERVAL_MS: u32 = 10_000;
const POLL_INTERVAL_MS: u32 = 250;
const CAPTURE_TIMEOUT_MS: u32 = 10_000;
/// As long as the paster still adds a space, see `paste::CONSECUTIVE_WINDOW`.
const TOUCH_WATCH: Duration = Duration::from_secs(120);

const WM_CMD: u32 = WM_USER + 10;
const WM_MASK_MENU: u32 = WM_USER + 11;
const WM_STOP: u32 = WM_USER + 12;

/// Events emitted by [`Keys`] to the conductor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyEvent {
    TalkDown {
        t: u64,
    },
    TalkUp {
        t: u64,
    },
    OtherKey,
    Cancel,
    Away,
    Captured {
        shortcut: Shortcut,
        check: Result<(), String>,
    },
    CaptureEnded,
    /// The shortcut's release arrived but its press did not: another app's hook sits before ours and keeps it.
    ShortcutMissed,
}

/// Bitmask of the eight physical Windows modifier keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModBits(u8);

impl ModBits {
    pub const LCTRL: u8 = 1 << 0;
    pub const RCTRL: u8 = 1 << 1;
    pub const LALT: u8 = 1 << 2;
    pub const RALT: u8 = 1 << 3;
    pub const LSHIFT: u8 = 1 << 4;
    pub const RSHIFT: u8 = 1 << 5;
    pub const LWIN: u8 = 1 << 6;
    pub const RWIN: u8 = 1 << 7;

    pub const EMPTY: Self = Self(0);

    pub fn from_bits(bits: u8) -> Self {
        Self(bits)
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn ctrl(self) -> bool {
        (self.0 & (Self::LCTRL | Self::RCTRL)) != 0
    }

    pub fn alt(self) -> bool {
        (self.0 & (Self::LALT | Self::RALT)) != 0
    }

    pub fn shift(self) -> bool {
        (self.0 & (Self::LSHIFT | Self::RSHIFT)) != 0
    }

    pub fn win(self) -> bool {
        (self.0 & (Self::LWIN | Self::RWIN)) != 0
    }

    pub fn has(self, bit: u8) -> bool {
        (self.0 & bit) != 0
    }

    pub fn set(&mut self, bit: u8) {
        self.0 |= bit;
    }

    pub fn clear(&mut self, bit: u8) {
        self.0 &= !bit;
    }

    pub fn without(self, bit: u8) -> Self {
        Self(self.0 & !bit)
    }
}

fn modifier_bit(code: u32) -> Option<u8> {
    match code {
        vk::LCONTROL | vk::CONTROL => Some(ModBits::LCTRL),
        vk::RCONTROL => Some(ModBits::RCTRL),
        vk::LALT | vk::ALT => Some(ModBits::LALT),
        vk::RALT => Some(ModBits::RALT),
        vk::LSHIFT | vk::SHIFT => Some(ModBits::LSHIFT),
        vk::RSHIFT => Some(ModBits::RSHIFT),
        vk::LWIN => Some(ModBits::LWIN),
        vk::RWIN => Some(ModBits::RWIN),
        _ => None,
    }
}

/// Pure input to [`KeyTracker::handle`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawKey {
    pub vk: u32,
    pub scan: u32,
    pub down: bool,
    pub injected_by_us: bool,
    pub t: u64,
}

/// Pure output of [`KeyTracker::handle`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyAction {
    pub swallow: bool,
    /// True when the hook thread should send the unused 0xE8 key to prevent Alt/Win menu opening.
    pub mask_menu_key: bool,
    pub events: Vec<KeyEvent>,
    /// True when this key represents normal user typing (clears `untouched_since_paste`).
    pub user_typed: bool,
}

/// Pure key-event classifier and swallow tracker with zero OS calls.
pub struct KeyTracker {
    shortcut: Shortcut,
    /// Snapshot of the shortcut that initiated the current `talk_down`, so changing the shortcut
    /// while a key is held still releases and unswallows cleanly.
    active_shortcut: Option<Shortcut>,
    held_mods: ModBits,
    talk_down: bool,
    last_talk_down_at: u64,
    /// Main key currently being swallowed until its real key-up (even if modifiers released first).
    swallowed_main_vk: Option<u32>,
    last_swallowed_at: u64,
    cancel_active: bool,
    esc_swallowed: bool,
    capture_active: bool,
    /// Single modifier pressed during capture; emitted as a lone-modifier candidate on clean release.
    capture_pending_mod: Option<u32>,
    /// VKs whose key-down was swallowed during capture so their matching key-up is also swallowed.
    capture_swallowed: [bool; 256],
    /// Modifiers a paste let go of while the user still holds them: Windows reports them as up.
    released_by_us: ModBits,
    paused: bool,
    /// The shortcut's main key was seen going down and is not up yet.
    main_down_seen: bool,
}

impl KeyTracker {
    pub fn new(shortcut: Shortcut) -> Self {
        Self {
            shortcut,
            active_shortcut: None,
            held_mods: ModBits::EMPTY,
            talk_down: false,
            last_talk_down_at: 0,
            swallowed_main_vk: None,
            last_swallowed_at: 0,
            cancel_active: false,
            esc_swallowed: false,
            capture_active: false,
            capture_pending_mod: None,
            capture_swallowed: [false; 256],
            released_by_us: ModBits::EMPTY,
            paused: false,
            main_down_seen: false,
        }
    }

    pub fn shortcut(&self) -> &Shortcut {
        &self.shortcut
    }

    pub fn is_capturing(&self) -> bool {
        self.capture_active
    }

    pub fn is_talk_down(&self) -> bool {
        self.talk_down
    }

    pub fn held_mods(&self) -> ModBits {
        self.held_mods
    }

    pub fn set_shortcut(&mut self, shortcut: Shortcut) {
        self.shortcut = shortcut;
    }

    pub fn set_cancel_active(&mut self, active: bool) {
        self.cancel_active = active;
    }

    /// While paused the shortcut belongs to the other apps again.
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// Start or stop shortcut capture. Stopping an active capture returns `CaptureEnded`.
    pub fn set_capture(&mut self, on: bool) -> Option<KeyEvent> {
        if on {
            self.capture_active = true;
            self.capture_pending_mod = None;
            None
        } else if self.capture_active {
            self.capture_active = false;
            self.capture_pending_mod = None;
            Some(KeyEvent::CaptureEnded)
        } else {
            None
        }
    }

    /// Called on session lock / suspend to clear any held state.
    pub fn reset_on_away(&mut self) {
        self.held_mods = ModBits::EMPTY;
        self.released_by_us = ModBits::EMPTY;
        self.talk_down = false;
        self.active_shortcut = None;
        self.swallowed_main_vk = None;
        self.esc_swallowed = false;
        self.capture_pending_mod = None;
        self.capture_swallowed = [false; 256];
    }

    /// Reconcile tracked pass-through modifiers against OS `GetAsyncKeyState` polling.
    /// Repairs lost modifier releases (e.g. after a UAC prompt).
    pub fn reconcile_modifiers(&mut self, actually_down: ModBits, t: u64) -> Option<KeyEvent> {
        let mut new_mods = self.held_mods;
        let mod_vks = [
            (ModBits::LCTRL, vk::LCONTROL),
            (ModBits::RCTRL, vk::RCONTROL),
            (ModBits::LALT, vk::LALT),
            (ModBits::RALT, vk::RALT),
            (ModBits::LSHIFT, vk::LSHIFT),
            (ModBits::RSHIFT, vk::RSHIFT),
            (ModBits::LWIN, vk::LWIN),
            (ModBits::RWIN, vk::RWIN),
        ];
        for (bit, code) in mod_vks {
            let swallowed_in_capture = (code as usize) < self.capture_swallowed.len()
                && self.capture_swallowed[code as usize];
            if new_mods.has(bit)
                && !actually_down.has(bit)
                && !swallowed_in_capture
                && !self.released_by_us.has(bit)
            {
                new_mods.clear(bit);
            }
        }
        self.held_mods = new_mods;

        if self.talk_down
            && let Some(ref active) = self.active_shortcut
            && !self.active_shortcut_still_satisfied(active)
        {
            self.talk_down = false;
            self.active_shortcut = None;
            return Some(KeyEvent::TalkUp { t });
        }
        None
    }

    fn active_shortcut_still_satisfied(&self, sc: &Shortcut) -> bool {
        if sc.is_lone_modifier() {
            // Lone Right Alt is swallowed so Windows does not report it via GetAsyncKeyState;
            // only pass-through lone modifiers (Right Ctrl, Right Shift) are reconciled via held_mods.
            match sc.vk {
                vk::RCONTROL => self.held_mods.has(ModBits::RCTRL),
                vk::RSHIFT => self.held_mods.has(ModBits::RSHIFT),
                _ => true,
            }
        } else {
            (!sc.ctrl || self.held_mods.ctrl())
                && (!sc.alt || self.held_mods.alt())
                && (!sc.shift || self.held_mods.shift())
                && (!sc.win || self.held_mods.win())
        }
    }

    fn matches_exact_modifiers(&self, sc: &Shortcut) -> bool {
        self.held_mods.ctrl() == sc.ctrl
            && self.held_mods.alt() == sc.alt
            && self.held_mods.shift() == sc.shift
            && self.held_mods.win() == sc.win
    }

    fn should_swallow_main_key(sc: &Shortcut) -> bool {
        // Lone Right Ctrl and Right Shift pass through so shortcuts like RCtrl+C still work.
        // All other lone keys (Right Alt, Caps Lock, F1-F24, etc.) and combo main keys are swallowed.
        !(sc.is_lone_modifier() && matches!(sc.vk, vk::RCONTROL | vk::RSHIFT))
    }

    fn needs_menu_mask(sc: &Shortcut) -> bool {
        // Combo shortcuts using Alt or Win let the modifier pass through while swallowing the main
        // key; send 0xE8 before the modifier releases so Windows does not open menus / Start.
        !sc.is_lone_modifier() && (sc.alt || sc.win)
    }

    fn is_part_of_shortcut(sc: &Shortcut, code: u32) -> bool {
        if code == sc.vk {
            return true;
        }
        if sc.is_lone_modifier() {
            return false;
        }
        match code {
            vk::LCONTROL | vk::RCONTROL | vk::CONTROL => sc.ctrl,
            vk::LALT | vk::RALT | vk::ALT => sc.alt,
            vk::LSHIFT | vk::RSHIFT | vk::SHIFT => sc.shift,
            vk::LWIN | vk::RWIN => sc.win,
            _ => false,
        }
    }

    /// Classify one raw keyboard event.
    pub fn handle(&mut self, key: RawKey) -> KeyAction {
        let mut action = KeyAction::default();

        // Skip our own synthetic SendInput keys (Ctrl+V, modifier releases, 0xE8 menu mask).
        let mod_bit = modifier_bit(key.vk);
        if key.injected_by_us {
            if let Some(bit) = mod_bit.filter(|_| !key.down) {
                self.released_by_us.set(bit);
            }
            return action;
        }

        // Ignore the fake Left Ctrl injected by Windows AltGr keyboard layouts (scan code 0x21D).
        if key.vk == vk::LCONTROL && key.scan == ALTGR_FAKE_LCTRL_SCAN {
            return action;
        }

        if let Some(bit) = mod_bit {
            self.released_by_us.clear(bit);
        }

        // 1. Capture mode intercepts everything (nothing reaches other apps).
        if self.capture_active {
            self.handle_capture(key, &mut action);
            return action;
        }

        // A key pressed during a capture that just ended: swallow its repeats, which would otherwise start
        // a dictation with the new shortcut, and its release.
        if (key.vk as usize) < self.capture_swallowed.len()
            && self.capture_swallowed[key.vk as usize]
        {
            action.swallow = true;
            if key.down {
                return action;
            }
            self.capture_swallowed[key.vk as usize] = false;
            if let Some(bit) = modifier_bit(key.vk) {
                self.held_mods.clear(bit);
            }
            return action;
        }

        // 2. Esc cancellation: swallowed only while cancel_active, together with its release.
        if key.vk == vk::ESC {
            if key.down {
                if self.cancel_active {
                    action.swallow = true;
                    if !self.esc_swallowed {
                        self.esc_swallowed = true;
                        action.events.push(KeyEvent::Cancel);
                    }
                    return action;
                }
            } else if self.esc_swallowed {
                self.esc_swallowed = false;
                action.swallow = true;
                return action;
            }
        }

        // 3. Handle key-up events.
        if !key.down {
            self.handle_key_up(key, &mut action);
            return action;
        }

        // 4. Handle key-down events.
        self.handle_key_down(key, &mut action);
        action
    }

    fn handle_capture(&mut self, key: RawKey, action: &mut KeyAction) {
        let vk_idx = key.vk as usize;

        if !key.down {
            if vk_idx < self.capture_swallowed.len() && self.capture_swallowed[vk_idx] {
                self.capture_swallowed[vk_idx] = false;
                action.swallow = true;
            }
            if let Some(bit) = modifier_bit(key.vk) {
                self.held_mods.clear(bit);
                // Clean tap of a single modifier key tests that modifier as a lone-key shortcut.
                if self.capture_pending_mod == Some(key.vk) {
                    self.capture_pending_mod = None;
                    let candidate = Shortcut {
                        ctrl: false,
                        alt: false,
                        shift: false,
                        win: false,
                        vk: key.vk,
                    };
                    let check = candidate.check();
                    if check.is_ok() {
                        self.shortcut = candidate.clone();
                        self.capture_active = false;
                    }
                    action.events.push(KeyEvent::Captured {
                        shortcut: candidate,
                        check,
                    });
                }
            }
            return;
        }

        // Key-down during capture: always swallow so nothing reaches other apps.
        action.swallow = true;
        if vk_idx < self.capture_swallowed.len() {
            self.capture_swallowed[vk_idx] = true;
        }

        if key.vk == vk::ESC {
            self.capture_active = false;
            self.capture_pending_mod = None;
            action.events.push(KeyEvent::CaptureEnded);
            return;
        }

        if let Some(bit) = modifier_bit(key.vk) {
            let was_already_down = self.held_mods.has(bit);
            let other_mods_down = !self.held_mods.without(bit).is_empty();
            self.held_mods.set(bit);
            if !was_already_down {
                if !other_mods_down {
                    self.capture_pending_mod = Some(key.vk);
                } else {
                    self.capture_pending_mod = None;
                }
            }
            return;
        }

        // Main key pressed during capture.
        self.capture_pending_mod = None;
        let candidate = Shortcut {
            ctrl: self.held_mods.ctrl(),
            alt: self.held_mods.alt(),
            shift: self.held_mods.shift(),
            win: self.held_mods.win(),
            vk: key.vk,
        };
        let check = candidate.check();
        if check.is_ok() {
            self.shortcut = candidate.clone();
            self.capture_active = false;
        }
        action.events.push(KeyEvent::Captured {
            shortcut: candidate,
            check,
        });
    }

    fn handle_key_up(&mut self, key: RawKey, action: &mut KeyAction) {
        if let Some(bit) = modifier_bit(key.vk) {
            self.held_mods.clear(bit);
        }

        // Unswallow the held main key on its real release (even if a modifier released earlier).
        let was_swallowed_main = self.swallowed_main_vk == Some(key.vk);
        if was_swallowed_main {
            self.swallowed_main_vk = None;
            action.swallow = true;
        }
        if key.vk == self.shortcut.vk
            && !std::mem::take(&mut self.main_down_seen)
            && !self.paused
            && !was_swallowed_main
            && self.matches_exact_modifiers(&self.shortcut)
        {
            action.events.push(KeyEvent::ShortcutMissed);
        }

        if self.talk_down
            && let Some(ref active) = self.active_shortcut
        {
            let main_released = key.vk == active.vk;
            let mod_released =
                !active.is_lone_modifier() && !self.active_shortcut_still_satisfied(active);
            if main_released || mod_released {
                self.talk_down = false;
                self.active_shortcut = None;
                action.events.push(KeyEvent::TalkUp { t: key.t });
            }
        }
    }

    fn handle_key_down(&mut self, key: RawKey, action: &mut KeyAction) {
        self.main_down_seen |= key.vk == self.shortcut.vk;
        // First repair any lost release (> 1500 ms since previous down while held).
        if self.talk_down
            && let Some(ref active) = self.active_shortcut
            && key.vk == active.vk
            && key.t.saturating_sub(self.last_talk_down_at) > LOST_RELEASE_MS
        {
            self.talk_down = false;
            self.active_shortcut = None;
            if self.swallowed_main_vk == Some(key.vk) {
                self.swallowed_main_vk = None;
            }
            action.events.push(KeyEvent::TalkUp { t: key.t });
        } else if self.swallowed_main_vk == Some(key.vk)
            && key.t.saturating_sub(self.last_swallowed_at) > LOST_RELEASE_MS
        {
            // Stale swallowed main key whose release was lost after its modifier already went up.
            self.swallowed_main_vk = None;
        }

        // If this is a repeat of an already-swallowed main key, keep swallowing and ignore.
        if self.swallowed_main_vk == Some(key.vk) {
            self.last_swallowed_at = key.t;
            if self.talk_down
                && self
                    .active_shortcut
                    .as_ref()
                    .is_some_and(|a| a.vk == key.vk)
            {
                self.last_talk_down_at = key.t;
            }
            action.swallow = true;
            return;
        }

        // Track modifier state (remembering what was held before this press).
        let mods_before = self.held_mods;
        let mod_bit = modifier_bit(key.vk);
        let mod_was_held = mod_bit.is_some_and(|b| mods_before.has(b));
        if let Some(bit) = mod_bit {
            self.held_mods.set(bit);
        }

        // If talk is currently down, ignore repeats of its own keys and emit OtherKey for any other key.
        if self.talk_down {
            if let Some(ref active) = self.active_shortcut {
                if key.vk == active.vk {
                    self.last_talk_down_at = key.t;
                    return;
                }
                if mod_was_held && Self::is_part_of_shortcut(active, key.vk) {
                    // Auto-repeat of a modifier that belongs to the active shortcut.
                    return;
                }
            }
            action.events.push(KeyEvent::OtherKey);
            if mod_bit.is_none() {
                action.user_typed = true;
            }
            return;
        }

        // Not currently in talk_down: check whether this key-down triggers the configured shortcut.
        let sc = self.shortcut.clone();
        let triggered = if self.paused {
            false
        } else if sc.is_lone_modifier() {
            // Lone modifier triggers only when NO other modifier was already down.
            key.vk == sc.vk && mods_before.is_empty()
        } else {
            key.vk == sc.vk && self.matches_exact_modifiers(&sc)
        };

        if triggered {
            let swallow = Self::should_swallow_main_key(&sc);
            self.talk_down = true;
            self.last_talk_down_at = key.t;
            self.active_shortcut = Some(sc.clone());
            if swallow {
                self.swallowed_main_vk = Some(key.vk);
                self.last_swallowed_at = key.t;
            }
            action.swallow = swallow;
            action.mask_menu_key = Self::needs_menu_mask(&sc);
            action.events.push(KeyEvent::TalkDown { t: key.t });
            return;
        }

        // Ordinary non-shortcut key-down counts as user typing (for consecutive-paste spacing).
        if mod_bit.is_none() {
            action.user_typed = true;
        }
    }
}

enum HookCmd {
    SetShortcut(Shortcut),
    SetCancelActive(bool),
    SetPaused(bool),
    Capture(bool),
    WatchTouch,
}

struct SharedControl {
    cmds: Mutex<Vec<HookCmd>>,
    hwnd: AtomicIsize,
    touched: AtomicBool,
    pasted_hwnd: AtomicIsize,
}

impl SharedControl {
    fn send_cmd(&self, cmd: HookCmd) {
        {
            let mut q = self.cmds.lock().unwrap_or_else(|e| e.into_inner());
            q.push(cmd);
        }
        let raw = self.hwnd.load(Ordering::Acquire);
        if raw != 0 {
            unsafe {
                PostMessageW(raw as HWND, WM_CMD, 0, 0);
            }
        }
    }
}

/// Handle to the global keyboard hook and session monitor.
pub struct Keys {
    shared: Arc<SharedControl>,
    origin: Instant,
    hook_thread: Option<JoinHandle<()>>,
    sink_thread: Option<JoinHandle<()>>,
}

/// Spawn the global keyboard hook thread and event delivery thread (section 7).
pub fn spawn(shortcut: Shortcut, sink: impl Fn(KeyEvent) + Send + 'static) -> Keys {
    spawn_inner(shortcut, None, sink)
}

/// Test-only constructor that only processes keyboard events whose `dwExtraInfo` equals
/// `only_extra_info`, passing every real user keystroke through untouched.
#[doc(hidden)]
pub fn spawn_for_test(
    shortcut: Shortcut,
    only_extra_info: usize,
    sink: impl Fn(KeyEvent) + Send + 'static,
) -> Keys {
    spawn_inner(shortcut, Some(only_extra_info), sink)
}

fn spawn_inner(
    shortcut: Shortcut,
    only_extra_info: Option<usize>,
    sink: impl Fn(KeyEvent) + Send + 'static,
) -> Keys {
    let shared = Arc::new(SharedControl {
        cmds: Mutex::new(Vec::new()),
        hwnd: AtomicIsize::new(0),
        touched: AtomicBool::new(true),
        pasted_hwnd: AtomicIsize::new(0),
    });
    let (ev_tx, ev_rx) = mpsc::channel::<KeyEvent>();
    let (ready_tx, ready_rx) = mpsc::channel::<()>();

    let sink_thread = thread::Builder::new()
        .name("tinywispr-keys-sink".into())
        .spawn(move || {
            while let Ok(ev) = ev_rx.recv() {
                sink(ev);
            }
        })
        .ok();

    let origin = Instant::now();
    let shared_w = shared.clone();
    let hook_thread = thread::Builder::new()
        .name("tinywispr-keys-hook".into())
        .spawn(move || {
            run_hook_thread(shortcut, only_extra_info, origin, shared_w, ev_tx, ready_tx);
        })
        .ok();

    let _ = ready_rx.recv_timeout(Duration::from_secs(2));
    Keys {
        shared,
        origin,
        hook_thread,
        sink_thread,
    }
}

impl Keys {
    /// Monotonic milliseconds on the same time base as [`KeyEvent::TalkDown`] and [`KeyEvent::TalkUp`].
    pub fn now_ms(&self) -> u64 {
        self.origin.elapsed().as_millis() as u64
    }

    pub fn set_shortcut(&self, shortcut: Shortcut) {
        self.shared.send_cmd(HookCmd::SetShortcut(shortcut));
    }

    pub fn set_cancel_active(&self, active: bool) {
        self.shared.send_cmd(HookCmd::SetCancelActive(active));
    }

    pub fn set_paused(&self, paused: bool) {
        self.shared.send_cmd(HookCmd::SetPaused(paused));
    }

    pub fn capture(&self, on: bool) {
        self.shared.send_cmd(HookCmd::Capture(on));
    }

    /// Record that TinyWispr just pasted into the current foreground window.
    pub fn mark_pasted(&self) {
        let fg = unsafe { GetForegroundWindow() } as isize;
        self.shared.pasted_hwnd.store(fg, Ordering::Release);
        self.shared.touched.store(false, Ordering::Release);
        self.shared.send_cmd(HookCmd::WatchTouch);
    }

    /// True if no typing, mouse click, or foreground window change occurred since `mark_pasted()`.
    pub fn untouched_since_paste(&self) -> bool {
        if self.shared.touched.load(Ordering::Acquire) {
            return false;
        }
        let pasted = self.shared.pasted_hwnd.load(Ordering::Acquire);
        if pasted == 0 {
            return false;
        }
        let now_fg = unsafe { GetForegroundWindow() } as isize;
        if now_fg != pasted {
            self.shared.touched.store(true, Ordering::Release);
            return false;
        }
        true
    }

    /// Cleanly stop the hook and delivery threads.
    pub fn shutdown(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        let raw = self.shared.hwnd.load(Ordering::Acquire);
        if raw != 0 {
            unsafe {
                PostMessageW(raw as HWND, WM_STOP, 0, 0);
            }
        }
        if let Some(h) = self.hook_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.sink_thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for Keys {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

// --- Hook thread state (thread-local so WH_KEYBOARD_LL / WH_MOUSE_LL callbacks have zero lock) ---

struct HookThreadState {
    tracker: KeyTracker,
    origin: Instant,
    hwnd: HWND,
    tx: mpsc::Sender<KeyEvent>,
    shared: Arc<SharedControl>,
    /// When `Some(tag)`, ignore all keyboard events whose `dwExtraInfo != tag` (test isolation).
    only_extra_info: Option<usize>,
    /// Active keyboard hook slot (0 = proc A, 1 = proc B) to prevent double delivery during renewal.
    kbd_active_slot: AtomicU8,
    kbd_hook: HHOOK,
    /// Only while a paste is fresh: a mouse hook wakes this thread on every movement.
    mouse_hook: HHOOK,
    watch_until: Instant,
    polling: bool,
}

impl HookThreadState {
    fn now_ms(&self) -> u64 {
        self.origin.elapsed().as_millis() as u64
    }

    fn emit(&self, ev: KeyEvent) {
        let _ = self.tx.send(ev);
    }

    fn install_kbd_hook(&mut self) {
        let hinst = unsafe { GetModuleHandleW(null()) };
        let next_slot = if self.kbd_active_slot.load(Ordering::Relaxed) == 0 {
            1
        } else {
            0
        };
        let proc_fn = if next_slot == 0 {
            kbd_hook_proc_a
        } else {
            kbd_hook_proc_b
        };
        let new_hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(proc_fn), hinst, 0) };
        if !new_hook.is_null() {
            let old = self.kbd_hook;
            // Flip active slot before unhooking old so at every instant exactly one hook handles events.
            self.kbd_active_slot.store(next_slot, Ordering::Release);
            self.kbd_hook = new_hook;
            if !old.is_null() {
                unsafe { UnhookWindowsHookEx(old) };
            }
        }
    }

    /// After a paste, watch for a click, typing or another window: they end the "same spot" for spacing.
    fn watch_touch(&mut self) {
        self.watch_until = Instant::now() + TOUCH_WATCH;
        // Tests do not hook the user's mouse.
        if self.only_extra_info.is_none() && self.mouse_hook.is_null() {
            let hinst = unsafe { GetModuleHandleW(null()) };
            self.mouse_hook =
                unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), hinst, 0) };
        }
    }

    fn unhook_mouse(&mut self) {
        if !self.mouse_hook.is_null() {
            unsafe { UnhookWindowsHookEx(self.mouse_hook) };
            self.mouse_hook = null_mut();
        }
    }

    /// The 250 ms timer runs only while a key is held or a paste is fresh, so idle stays idle.
    fn sync_poll(&mut self) {
        let want = !self.tracker.held_mods().is_empty()
            || self.tracker.is_talk_down()
            || !self.shared.touched.load(Ordering::Acquire);
        if want != self.polling {
            self.polling = want;
            unsafe {
                if want {
                    SetTimer(self.hwnd, TIMER_POLL_STATE, POLL_INTERVAL_MS, None);
                } else {
                    KillTimer(self.hwnd, TIMER_POLL_STATE);
                }
            }
        }
    }

    fn unhook_all(&mut self) {
        if !self.kbd_hook.is_null() {
            unsafe { UnhookWindowsHookEx(self.kbd_hook) };
            self.kbd_hook = null_mut();
        }
        self.unhook_mouse();
    }
}

thread_local! {
    static HOOK_STATE: RefCell<Option<HookThreadState>> = const { RefCell::new(None) };
}

static CLASS_SEQ: AtomicUsize = AtomicUsize::new(1);

unsafe extern "system" fn kbd_hook_proc_a(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    handle_kbd_hook(0, ncode, wparam, lparam)
}

unsafe extern "system" fn kbd_hook_proc_b(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    handle_kbd_hook(1, ncode, wparam, lparam)
}

fn handle_kbd_hook(slot: u8, ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if ncode < 0 || lparam == 0 {
        return unsafe { CallNextHookEx(null_mut(), ncode, wparam, lparam) };
    }

    let swallow = catch_unwind(AssertUnwindSafe(|| {
        let down = match wparam as u32 {
            WM_KEYDOWN | WM_SYSKEYDOWN => true,
            WM_KEYUP | WM_SYSKEYUP => false,
            _ => return false,
        };
        let info = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };

        HOOK_STATE.with(|cell| {
            let Ok(mut borrow) = cell.try_borrow_mut() else {
                return false;
            };
            let Some(st) = borrow.as_mut() else {
                return false;
            };
            if st.kbd_active_slot.load(Ordering::Acquire) != slot {
                return false;
            }
            if let Some(required_tag) = st.only_extra_info
                && info.dwExtraInfo != required_tag
            {
                return false;
            }

            let raw = RawKey {
                vk: info.vkCode,
                scan: info.scanCode,
                down,
                injected_by_us: info.dwExtraInfo == OUR_EXTRA_INFO,
                t: st.now_ms(),
            };
            let was_capturing = st.tracker.is_capturing();
            let action = st.tracker.handle(raw);
            let now_capturing = st.tracker.is_capturing();

            if was_capturing && !now_capturing && !st.hwnd.is_null() {
                unsafe { KillTimer(st.hwnd, TIMER_CAPTURE_TIMEOUT) };
            }
            if action.user_typed {
                st.shared.touched.store(true, Ordering::Release);
            }
            if action.mask_menu_key && !st.hwnd.is_null() {
                unsafe { PostMessageW(st.hwnd, WM_MASK_MENU, 0, 0) };
            }
            for ev in action.events {
                st.emit(ev);
            }
            st.sync_poll();
            action.swallow
        })
    }))
    .unwrap_or(false);

    if swallow {
        1
    } else {
        unsafe { CallNextHookEx(null_mut(), ncode, wparam, lparam) }
    }
}

unsafe extern "system" fn mouse_hook_proc(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if ncode >= 0
        && matches!(
            wparam as u32,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        )
    {
        HOOK_STATE.with(|cell| {
            if let Ok(borrow) = cell.try_borrow()
                && let Some(st) = borrow.as_ref()
            {
                st.shared.touched.store(true, Ordering::Release);
            }
        });
    }
    unsafe { CallNextHookEx(null_mut(), ncode, wparam, lparam) }
}

fn poll_async_modifiers() -> ModBits {
    let mut bits = ModBits::EMPTY;
    let pairs = [
        (ModBits::LCTRL, vk::LCONTROL),
        (ModBits::RCTRL, vk::RCONTROL),
        (ModBits::LALT, vk::LALT),
        (ModBits::RALT, vk::RALT),
        (ModBits::LSHIFT, vk::LSHIFT),
        (ModBits::RSHIFT, vk::RSHIFT),
        (ModBits::LWIN, vk::LWIN),
        (ModBits::RWIN, vk::RWIN),
    ];
    for (bit, code) in pairs {
        if unsafe { GetAsyncKeyState(code as i32) } < 0 {
            bits.set(bit);
        }
    }
    bits
}

fn send_menu_mask_key() {
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_MENU_MASK,
                    wScan: 0,
                    dwFlags: 0,
                    time: 0,
                    dwExtraInfo: OUR_EXTRA_INFO,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_MENU_MASK,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: OUR_EXTRA_INFO,
                },
            },
        },
    ];
    unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
    }
}

unsafe extern "system" fn hidden_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let handled = catch_unwind(AssertUnwindSafe(|| match msg {
        WM_CMD => {
            HOOK_STATE.with(|cell| {
                if let Ok(mut borrow) = cell.try_borrow_mut()
                    && let Some(st) = borrow.as_mut()
                {
                    let cmds = {
                        let mut q = st.shared.cmds.lock().unwrap_or_else(|e| e.into_inner());
                        std::mem::take(&mut *q)
                    };
                    for cmd in cmds {
                        match cmd {
                            HookCmd::SetShortcut(sc) => st.tracker.set_shortcut(sc),
                            HookCmd::SetCancelActive(a) => st.tracker.set_cancel_active(a),
                            HookCmd::SetPaused(p) => st.tracker.set_paused(p),
                            HookCmd::WatchTouch => st.watch_touch(),
                            HookCmd::Capture(on) => {
                                if on {
                                    unsafe {
                                        SetTimer(
                                            hwnd,
                                            TIMER_CAPTURE_TIMEOUT,
                                            CAPTURE_TIMEOUT_MS,
                                            None,
                                        )
                                    };
                                } else {
                                    unsafe { KillTimer(hwnd, TIMER_CAPTURE_TIMEOUT) };
                                }
                                if let Some(ev) = st.tracker.set_capture(on) {
                                    st.emit(ev);
                                }
                            }
                        }
                    }
                    st.sync_poll();
                }
            });
            true
        }
        WM_MASK_MENU => {
            send_menu_mask_key();
            true
        }
        WM_TIMER => {
            HOOK_STATE.with(|cell| {
                if let Ok(mut borrow) = cell.try_borrow_mut()
                    && let Some(st) = borrow.as_mut()
                {
                    match wparam {
                        TIMER_RENEW_HOOKS => {
                            st.install_kbd_hook();
                        }
                        TIMER_POLL_STATE => {
                            // Reconcile pass-through modifiers against GetAsyncKeyState while held.
                            if !st.tracker.held_mods().is_empty() || st.tracker.is_talk_down() {
                                let actual = poll_async_modifiers();
                                let t = st.now_ms();
                                if let Some(ev) = st.tracker.reconcile_modifiers(actual, t) {
                                    st.emit(ev);
                                }
                            }
                            // Detect foreground window change since last paste even if user switches back later.
                            if !st.shared.touched.load(Ordering::Acquire) {
                                let pasted = st.shared.pasted_hwnd.load(Ordering::Acquire);
                                let now_fg = unsafe { GetForegroundWindow() } as isize;
                                if pasted == 0
                                    || now_fg != pasted
                                    || Instant::now() >= st.watch_until
                                {
                                    st.shared.touched.store(true, Ordering::Release);
                                }
                            }
                            if st.shared.touched.load(Ordering::Acquire) {
                                st.unhook_mouse();
                            }
                            st.sync_poll();
                        }
                        TIMER_CAPTURE_TIMEOUT => {
                            unsafe { KillTimer(hwnd, TIMER_CAPTURE_TIMEOUT) };
                            if let Some(ev) = st.tracker.set_capture(false) {
                                st.emit(ev);
                            }
                        }
                        _ => {}
                    }
                }
            });
            true
        }
        WM_WTSSESSION_CHANGE => {
            if matches!(
                wparam as u32,
                WTS_SESSION_LOCK | WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT
            ) {
                HOOK_STATE.with(|cell| {
                    if let Ok(mut borrow) = cell.try_borrow_mut()
                        && let Some(st) = borrow.as_mut()
                    {
                        st.tracker.reset_on_away();
                        st.emit(KeyEvent::Away);
                    }
                });
            }
            true
        }
        WM_POWERBROADCAST => {
            if wparam as u32 == PBT_APMSUSPEND {
                HOOK_STATE.with(|cell| {
                    if let Ok(mut borrow) = cell.try_borrow_mut()
                        && let Some(st) = borrow.as_mut()
                    {
                        st.tracker.reset_on_away();
                        st.emit(KeyEvent::Away);
                    }
                });
            }
            true
        }
        WM_STOP => {
            unsafe { PostQuitMessage(0) };
            true
        }
        _ => false,
    }))
    .unwrap_or(false);

    if handled {
        0
    } else {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
}

fn run_hook_thread(
    shortcut: Shortcut,
    only_extra_info: Option<usize>,
    origin: Instant,
    shared: Arc<SharedControl>,
    tx: mpsc::Sender<KeyEvent>,
    ready_tx: mpsc::Sender<()>,
) {
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }

    let hinst = unsafe { GetModuleHandleW(null()) };
    let seq = CLASS_SEQ.fetch_add(1, Ordering::Relaxed);
    let class_name = wide(&format!("TinyWisprKeysHidden_{}_{seq}", unsafe {
        GetCurrentProcessId()
    }));
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(hidden_wndproc),
        hInstance: hinst,
        lpszClassName: class_name.as_ptr(),
        ..unsafe { std::mem::zeroed() }
    };
    if unsafe { RegisterClassExW(&wc) } == 0 {
        crate::log_error("keys: RegisterClassExW failed");
        let _ = ready_tx.send(());
        return;
    }

    // Hidden top-level window (not HWND_MESSAGE) so WM_POWERBROADCAST and WTS notifications arrive.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            wide("TinyWisprKeys").as_ptr(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        )
    };
    if hwnd.is_null() {
        crate::log_error("keys: CreateWindowExW failed");
        unsafe { UnregisterClassW(class_name.as_ptr(), hinst) };
        let _ = ready_tx.send(());
        return;
    }

    let wts_ok = unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) != FALSE };

    HOOK_STATE.with(|cell| {
        let mut st = HookThreadState {
            tracker: KeyTracker::new(shortcut),
            origin,
            hwnd,
            tx,
            shared: shared.clone(),
            only_extra_info,
            kbd_active_slot: AtomicU8::new(1),
            kbd_hook: null_mut(),
            mouse_hook: null_mut(),
            watch_until: Instant::now(),
            polling: false,
        };
        st.install_kbd_hook();
        *cell.borrow_mut() = Some(st);
    });

    unsafe {
        SetTimer(hwnd, TIMER_RENEW_HOOKS, RENEW_INTERVAL_MS, None);
    }

    shared.hwnd.store(hwnd as isize, Ordering::Release);
    let _ = ready_tx.send(());

    let mut msg = unsafe { std::mem::zeroed() };
    while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    shared.hwnd.store(0, Ordering::Release);
    unsafe {
        KillTimer(hwnd, TIMER_RENEW_HOOKS);
        KillTimer(hwnd, TIMER_POLL_STATE);
        KillTimer(hwnd, TIMER_CAPTURE_TIMEOUT);
    }
    HOOK_STATE.with(|cell| {
        if let Some(mut st) = cell.borrow_mut().take() {
            st.unhook_all();
        }
    });
    if wts_ok {
        unsafe { WTSUnRegisterSessionNotification(hwnd) };
    }
    unsafe {
        DestroyWindow(hwnd);
        UnregisterClassW(class_name.as_ptr(), hinst);
    }
}

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(vk: u32, down: bool, t: u64) -> RawKey {
        RawKey {
            vk,
            scan: 0,
            down,
            injected_by_us: false,
            t,
        }
    }

    fn sc(ctrl: bool, alt: bool, shift: bool, win: bool, code: u32) -> Shortcut {
        Shortcut {
            ctrl,
            alt,
            shift,
            win,
            vk: code,
        }
    }

    #[test]
    fn ctrl_space_space_first_and_ctrl_first_and_autorepeat() {
        // Case A: Ctrl down, Space down, Space repeat, Space up, Ctrl up.
        let mut tr = KeyTracker::new(Shortcut::default());
        let steps_a: &[(RawKey, bool, &[KeyEvent])] = &[
            (raw(vk::LCONTROL, true, 10), false, &[]),
            (
                raw(vk::SPACE, true, 20),
                true,
                &[KeyEvent::TalkDown { t: 20 }],
            ),
            (raw(vk::SPACE, true, 50), true, &[]), // auto-repeat swallowed & ignored
            (raw(vk::SPACE, true, 80), true, &[]),
            (
                raw(vk::SPACE, false, 120),
                true,
                &[KeyEvent::TalkUp { t: 120 }],
            ),
            (raw(vk::LCONTROL, false, 140), false, &[]),
        ];
        for (k, exp_swallow, exp_evs) in steps_a {
            let act = tr.handle(*k);
            assert_eq!(act.swallow, *exp_swallow, "space-first step {k:?}");
            assert_eq!(act.events.as_slice(), *exp_evs, "space-first step {k:?}");
        }

        // Case B: Ctrl released FIRST -> TalkUp fires on Ctrl up, Space repeats & Space up still swallowed!
        let steps_b: &[(RawKey, bool, &[KeyEvent])] = &[
            (raw(vk::LCONTROL, true, 200), false, &[]),
            (
                raw(vk::SPACE, true, 210),
                true,
                &[KeyEvent::TalkDown { t: 210 }],
            ),
            (
                raw(vk::LCONTROL, false, 260),
                false,
                &[KeyEvent::TalkUp { t: 260 }],
            ),
            (raw(vk::SPACE, true, 300), true, &[]), // repeat after Ctrl up still swallowed!
            (raw(vk::SPACE, false, 340), true, &[]), // real Space up swallowed, no second TalkUp
            (raw(vk::SPACE, true, 400), false, &[]), // normal Space afterwards passes through
            (raw(vk::SPACE, false, 420), false, &[]),
        ];
        for (k, exp_swallow, exp_evs) in steps_b {
            let act = tr.handle(*k);
            assert_eq!(act.swallow, *exp_swallow, "ctrl-first step {k:?}");
            assert_eq!(act.events.as_slice(), *exp_evs, "ctrl-first step {k:?}");
        }
    }

    #[test]
    fn paste_during_the_next_dictation_does_not_end_it() {
        let mut tr = KeyTracker::new(Shortcut::default());
        tr.handle(raw(vk::LCONTROL, true, 10));
        tr.handle(raw(vk::SPACE, true, 20));
        // The paste of the previous dictation sends Ctrl+V; Windows now says Ctrl is up.
        for down in [true, false] {
            tr.handle(RawKey {
                injected_by_us: true,
                ..raw(vk::LCONTROL, down, 100)
            });
        }
        assert_eq!(tr.reconcile_modifiers(ModBits::EMPTY, 250), None);
        assert_eq!(
            tr.handle(raw(vk::LCONTROL, false, 900)).events,
            [KeyEvent::TalkUp { t: 900 }]
        );
        // From here on a lost release is repaired again.
        tr.handle(raw(vk::SPACE, false, 910));
        tr.handle(raw(vk::LCONTROL, true, 1000));
        tr.handle(raw(vk::SPACE, true, 1010));
        assert_eq!(
            tr.reconcile_modifiers(ModBits::EMPTY, 1250),
            Some(KeyEvent::TalkUp { t: 1250 })
        );
    }

    #[test]
    fn keys_still_held_after_a_capture_do_nothing() {
        let mut tr = KeyTracker::new(Shortcut::default());
        for (code, ok) in [(b'K' as u32, true), (vk::ESC, false)] {
            tr.set_capture(true);
            tr.handle(raw(vk::LCONTROL, true, 10));
            tr.handle(raw(code, true, 20));
            assert!(!tr.is_capturing());
            let repeat = tr.handle(raw(code, true, 520));
            assert!(repeat.swallow && repeat.events.is_empty());
            assert!(tr.handle(raw(code, false, 600)).swallow);
            tr.handle(raw(vk::LCONTROL, false, 610));
            assert_eq!(tr.shortcut().vk == code, ok);
        }
    }

    #[test]
    fn paused_leaves_the_shortcut_to_other_apps() {
        let mut tr = KeyTracker::new(Shortcut::default());
        tr.set_paused(true);
        tr.handle(raw(vk::LCONTROL, true, 10));
        let space = tr.handle(raw(vk::SPACE, true, 20));
        assert!(!space.swallow && space.events.is_empty());
    }

    #[test]
    fn extra_modifiers_held_and_left_right_modifiers() {
        let mut tr = KeyTracker::new(Shortcut::default());

        // Extra modifier Shift held -> Ctrl+Shift+Space does NOT trigger and passes through.
        assert!(!tr.handle(raw(vk::LCONTROL, true, 10)).swallow);
        assert!(!tr.handle(raw(vk::LSHIFT, true, 15)).swallow);
        let a = tr.handle(raw(vk::SPACE, true, 20));
        assert!(!a.swallow);
        assert!(a.events.is_empty());
        assert!(!tr.handle(raw(vk::SPACE, false, 30)).swallow);
        assert!(!tr.handle(raw(vk::LSHIFT, false, 35)).swallow);
        assert!(!tr.handle(raw(vk::LCONTROL, false, 40)).swallow);

        // Right Ctrl + Space triggers Ctrl + Space just like Left Ctrl.
        assert!(!tr.handle(raw(vk::RCONTROL, true, 50)).swallow);
        let b = tr.handle(raw(vk::SPACE, true, 60));
        assert!(b.swallow);
        assert_eq!(b.events, vec![KeyEvent::TalkDown { t: 60 }]);
        let c = tr.handle(raw(vk::RCONTROL, false, 90));
        assert!(!c.swallow);
        assert_eq!(c.events, vec![KeyEvent::TalkUp { t: 90 }]);
        assert!(tr.handle(raw(vk::SPACE, false, 100)).swallow);
    }

    #[test]
    fn lone_right_ctrl_followed_by_c_and_with_other_mod_already_down() {
        let mut tr = KeyTracker::new(sc(false, false, false, false, vk::RCONTROL));

        // Left Ctrl does NOT trigger lone Right Ctrl.
        assert!(tr.handle(raw(vk::LCONTROL, true, 10)).events.is_empty());
        assert!(tr.handle(raw(vk::LCONTROL, false, 20)).events.is_empty());

        // Lone Right Ctrl passes through, then C emits OtherKey and passes through.
        let down = tr.handle(raw(vk::RCONTROL, true, 30));
        assert!(!down.swallow);
        assert_eq!(down.events, vec![KeyEvent::TalkDown { t: 30 }]);

        let c_down = tr.handle(raw(b'C' as u32, true, 40));
        assert!(!c_down.swallow);
        assert_eq!(c_down.events, vec![KeyEvent::OtherKey]);
        assert!(!tr.handle(raw(b'C' as u32, false, 50)).swallow);

        let up = tr.handle(raw(vk::RCONTROL, false, 60));
        assert!(!up.swallow);
        assert_eq!(up.events, vec![KeyEvent::TalkUp { t: 60 }]);

        // Shift already down before Right Ctrl -> someone else's shortcut, no TalkDown.
        assert!(!tr.handle(raw(vk::LSHIFT, true, 100)).swallow);
        let rc = tr.handle(raw(vk::RCONTROL, true, 110));
        assert!(!rc.swallow);
        assert!(rc.events.is_empty());
        assert!(tr.handle(raw(vk::RCONTROL, false, 120)).events.is_empty());
        assert!(tr.handle(raw(vk::LSHIFT, false, 130)).events.is_empty());
    }

    #[test]
    fn altgr_fake_left_ctrl_is_ignored_for_lone_right_alt() {
        let mut tr = KeyTracker::new(sc(false, false, false, false, vk::RALT));

        let fake_down = RawKey {
            vk: vk::LCONTROL,
            scan: ALTGR_FAKE_LCTRL_SCAN,
            down: true,
            injected_by_us: false,
            t: 10,
        };
        let a = tr.handle(fake_down);
        assert!(!a.swallow);
        assert!(a.events.is_empty());
        assert!(tr.held_mods().is_empty());

        // Right Alt immediately after fake Left Ctrl still triggers lone Right Alt (swallowed).
        let b = tr.handle(raw(vk::RALT, true, 10));
        assert!(b.swallow);
        assert_eq!(b.events, vec![KeyEvent::TalkDown { t: 10 }]);

        let fake_up = RawKey {
            down: false,
            t: 500,
            ..fake_down
        };
        assert!(!tr.handle(fake_up).swallow);

        let c = tr.handle(raw(vk::RALT, false, 500));
        assert!(c.swallow);
        assert_eq!(c.events, vec![KeyEvent::TalkUp { t: 500 }]);
    }

    #[test]
    fn alt_and_win_shortcuts_request_menu_mask() {
        for (mod_vk, shortcut) in [
            (vk::LALT, sc(false, true, false, false, vk::SPACE)),
            (vk::LWIN, sc(false, false, false, true, vk::SPACE)),
        ] {
            let mut tr = KeyTracker::new(shortcut);
            assert!(!tr.handle(raw(mod_vk, true, 10)).swallow);
            let act = tr.handle(raw(vk::SPACE, true, 20));
            assert!(act.swallow);
            assert!(act.mask_menu_key);
            assert_eq!(act.events, vec![KeyEvent::TalkDown { t: 20 }]);

            // Our injected 0xE8 mask key is skipped completely.
            let mask_down = tr.handle(RawKey {
                vk: VK_MENU_MASK as u32,
                scan: 0,
                down: true,
                injected_by_us: true,
                t: 21,
            });
            assert!(!mask_down.swallow);
            assert!(mask_down.events.is_empty());

            assert_eq!(
                tr.handle(raw(vk::SPACE, false, 100)).events,
                vec![KeyEvent::TalkUp { t: 100 }]
            );
            assert!(tr.handle(raw(mod_vk, false, 110)).events.is_empty());
        }
    }

    #[test]
    fn lost_release_repairs_via_timeout_and_modifier_reconcile() {
        let mut tr = KeyTracker::new(Shortcut::default());
        tr.handle(raw(vk::LCONTROL, true, 100));
        assert_eq!(
            tr.handle(raw(vk::SPACE, true, 110)).events,
            vec![KeyEvent::TalkDown { t: 110 }]
        );

        // No Space up arrived; 2000 ms later (> 1500 ms) another Space down repairs with TalkUp + TalkDown.
        let repaired = tr.handle(raw(vk::SPACE, true, 2111));
        assert!(repaired.swallow);
        assert_eq!(
            repaired.events,
            vec![KeyEvent::TalkUp { t: 2111 }, KeyEvent::TalkDown { t: 2111 }]
        );

        // Simulate lost Ctrl release repaired by 250 ms GetAsyncKeyState poll.
        let ev = tr.reconcile_modifiers(ModBits::EMPTY, 2400);
        assert_eq!(ev, Some(KeyEvent::TalkUp { t: 2400 }));
        assert!(!tr.is_talk_down());

        // Space release also lost; > 1500 ms later normal Space press is unswallowed and passes through.
        let normal = tr.handle(raw(vk::SPACE, true, 4000));
        assert!(!normal.swallow);
        assert!(normal.events.is_empty());
    }

    #[test]
    fn a_release_without_its_press_reports_that_another_app_keeps_the_shortcut() {
        let mut tr = KeyTracker::new(Shortcut::default());
        // Another dictation app's hook ate Ctrl + Space's press, but lets the release through.
        tr.handle(raw(vk::LCONTROL, true, 10));
        let up = tr.handle(raw(vk::SPACE, false, 20));
        assert_eq!(up.events, vec![KeyEvent::ShortcutMissed]);
        assert!(!up.swallow);

        // Not a miss: a normal press, and Space going down before Ctrl does.
        tr.handle(raw(vk::SPACE, true, 30));
        assert_eq!(
            tr.handle(raw(vk::SPACE, false, 40)).events,
            vec![KeyEvent::TalkUp { t: 40 }]
        );
        tr.handle(raw(vk::LCONTROL, false, 50));
        tr.handle(raw(vk::SPACE, true, 60));
        tr.handle(raw(vk::LCONTROL, true, 70));
        assert!(tr.handle(raw(vk::SPACE, false, 80)).events.is_empty());

        // Plain Space, or anything while paused, says nothing.
        tr.handle(raw(vk::LCONTROL, false, 90));
        assert!(tr.handle(raw(vk::SPACE, false, 100)).events.is_empty());
        tr.set_paused(true);
        tr.handle(raw(vk::LCONTROL, true, 110));
        assert!(tr.handle(raw(vk::SPACE, false, 120)).events.is_empty());
    }

    #[test]
    fn esc_swallowed_only_while_cancel_active_together_with_release() {
        let mut tr = KeyTracker::new(Shortcut::default());

        // Idle: Esc passes through.
        let a = tr.handle(raw(vk::ESC, true, 10));
        assert!(!a.swallow);
        assert!(a.events.is_empty());
        assert!(!tr.handle(raw(vk::ESC, false, 20)).swallow);

        // Active: Esc down swallowed + emits Cancel; repeat swallowed; release swallowed even after cancel turned off.
        tr.set_cancel_active(true);
        let b = tr.handle(raw(vk::ESC, true, 30));
        assert!(b.swallow);
        assert_eq!(b.events, vec![KeyEvent::Cancel]);

        let rep = tr.handle(raw(vk::ESC, true, 60));
        assert!(rep.swallow);
        assert!(rep.events.is_empty());

        // Conductor turns cancel_active off in response to Cancel before user lifts Esc.
        tr.set_cancel_active(false);
        let up = tr.handle(raw(vk::ESC, false, 90));
        assert!(up.swallow);
        assert!(up.events.is_empty());

        // Next Esc passes through again.
        assert!(!tr.handle(raw(vk::ESC, true, 150)).swallow);
    }

    #[test]
    fn capture_refused_keeps_capturing_accepted_ends_and_esc_ends() {
        let mut tr = KeyTracker::new(Shortcut::default());
        assert_eq!(tr.set_capture(true), None);

        // Refused: Ctrl + C keeps capturing and swallows both keys.
        assert!(tr.handle(raw(vk::LCONTROL, true, 10)).swallow);
        let refused = tr.handle(raw(b'C' as u32, true, 20));
        assert!(refused.swallow);
        assert!(tr.is_capturing());
        assert!(matches!(
            refused.events.as_slice(),
            [KeyEvent::Captured { check: Err(_), .. }]
        ));
        assert!(tr.handle(raw(b'C' as u32, false, 30)).swallow);
        assert!(tr.handle(raw(vk::LCONTROL, false, 40)).swallow);

        // Accepted: lone Right Ctrl on clean release ends capture and updates shortcut.
        assert!(tr.handle(raw(vk::RCONTROL, true, 50)).swallow);
        let accepted = tr.handle(raw(vk::RCONTROL, false, 60));
        assert!(accepted.swallow);
        assert!(!tr.is_capturing());
        assert_eq!(
            accepted.events,
            vec![KeyEvent::Captured {
                shortcut: sc(false, false, false, false, vk::RCONTROL),
                check: Ok(()),
            }]
        );
        assert_eq!(*tr.shortcut(), sc(false, false, false, false, vk::RCONTROL));

        // Capture again, press Esc -> CaptureEnded, Esc release swallowed.
        assert_eq!(tr.set_capture(true), None);
        let esc_down = tr.handle(raw(vk::ESC, true, 100));
        assert!(esc_down.swallow);
        assert!(!tr.is_capturing());
        assert_eq!(esc_down.events, vec![KeyEvent::CaptureEnded]);
        assert!(tr.handle(raw(vk::ESC, false, 110)).swallow);

        // Capture again, stopped programmatically -> CaptureEnded.
        assert_eq!(tr.set_capture(true), None);
        assert_eq!(tr.set_capture(false), Some(KeyEvent::CaptureEnded));
        assert_eq!(tr.set_capture(false), None);
    }

    #[test]
    fn shortcut_changed_while_held_releases_and_unswallows_cleanly() {
        let mut tr = KeyTracker::new(Shortcut::default());
        assert!(!tr.handle(raw(vk::LCONTROL, true, 10)).swallow);
        assert_eq!(
            tr.handle(raw(vk::SPACE, true, 20)).events,
            vec![KeyEvent::TalkDown { t: 20 }]
        );

        // Rebind to F13 while Ctrl + Space is still held.
        tr.set_shortcut(sc(false, false, false, false, vk::F13));

        // Space release still swallowed and emits TalkUp cleanly.
        let up = tr.handle(raw(vk::SPACE, false, 80));
        assert!(up.swallow);
        assert_eq!(up.events, vec![KeyEvent::TalkUp { t: 80 }]);
        assert!(!tr.handle(raw(vk::LCONTROL, false, 90)).swallow);

        // Old shortcut no longer triggers; new F13 shortcut triggers and is swallowed.
        tr.handle(raw(vk::LCONTROL, true, 100));
        assert!(!tr.handle(raw(vk::SPACE, true, 110)).swallow);
        tr.handle(raw(vk::SPACE, false, 120));
        tr.handle(raw(vk::LCONTROL, false, 130));

        let f13_down = tr.handle(raw(vk::F13, true, 200));
        assert!(f13_down.swallow);
        assert_eq!(f13_down.events, vec![KeyEvent::TalkDown { t: 200 }]);
        let f13_up = tr.handle(raw(vk::F13, false, 250));
        assert!(f13_up.swallow);
        assert_eq!(f13_up.events, vec![KeyEvent::TalkUp { t: 250 }]);
    }

    #[test]
    fn keys_now_ms_shares_monotonic_origin() {
        let keys = spawn_for_test(Shortcut::default(), 0x5457_00FF, |_| {});
        let t1 = keys.now_ms();
        std::thread::sleep(Duration::from_millis(15));
        let t2 = keys.now_ms();
        assert!(t2 >= t1 + 10, "expected monotonic now_ms: {t1} -> {t2}");
        keys.shutdown();
    }
}
