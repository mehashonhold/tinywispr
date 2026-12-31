//! Windows-specific subsystems: keyboard hook, microphone, paste, control pipe, priority.

pub mod keys;
pub mod mic;
pub mod paste;
pub mod pipe;
pub mod priority;

/// Marker placed in `dwExtraInfo` on every `SendInput` call TinyWispr makes
/// ("TWSP" in ASCII) so the keyboard hook skips our own synthetic keys.
pub const OUR_EXTRA_INFO: usize = 0x5457_5350;
