//! Start with Windows: the `Run` value 0.1 wrote through Tauri, under the same name, so that a choice made
//! there survives. Task Manager's own on/off switch for start-up programs is honoured and reset too.

use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_BINARY, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegDeleteKeyValueW,
    RegGetValueW, RegSetKeyValueW,
};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const NAME: &str = "TinyWispr";
/// What Task Manager writes for a program it lets start.
const ALLOWED: [u8; 12] = [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub fn enabled() -> bool {
    let (run, approved, name) = (wide(RUN), wide(APPROVED), wide(NAME));
    let mut data = [0u8; 32];
    let mut len = data.len() as u32;
    // SAFETY: terminated names, and `len` is the size of `data`.
    unsafe {
        if RegGetValueW(
            HKEY_CURRENT_USER,
            run.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            null_mut(),
        ) != ERROR_SUCCESS
        {
            return false;
        }
        RegGetValueW(
            HKEY_CURRENT_USER,
            approved.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_BINARY,
            null_mut(),
            data.as_mut_ptr().cast(),
            &mut len,
        ) != ERROR_SUCCESS
            || allowed(&data[..len as usize])
    }
}

/// Task Manager records when a program was switched off in the last eight bytes; zeros mean it is on.
fn allowed(value: &[u8]) -> bool {
    value.len() < 8 || value[value.len() - 8..].iter().all(|&b| b == 0)
}

pub fn set(on: bool) -> Result<(), String> {
    let (run, approved, name) = (wide(RUN), wide(APPROVED), wide(NAME));
    let failed = |code: u32| format!("registry error {code}");
    // SAFETY: terminated names, and each length is that of the buffer passed with it.
    unsafe {
        if !on {
            return match RegDeleteKeyValueW(HKEY_CURRENT_USER, run.as_ptr(), name.as_ptr()) {
                ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
                e => Err(failed(e)),
            };
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let command = wide(&format!("\"{}\"", exe.display()));
        match RegSetKeyValueW(
            HKEY_CURRENT_USER,
            run.as_ptr(),
            name.as_ptr(),
            REG_SZ,
            command.as_ptr().cast(),
            (command.len() * 2) as u32,
        ) {
            ERROR_SUCCESS => {}
            e => return Err(failed(e)),
        }
        // Only where Task Manager already keeps its list.
        if RegGetValueW(
            HKEY_CURRENT_USER,
            approved.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_BINARY,
            null_mut(),
            null_mut(),
            null_mut(),
        ) == ERROR_SUCCESS
        {
            let written = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                approved.as_ptr(),
                name.as_ptr(),
                REG_BINARY,
                ALLOWED.as_ptr().cast(),
                ALLOWED.len() as u32,
            );
            if written != ERROR_SUCCESS {
                return Err(failed(written));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_manager_marks_a_switched_off_program() {
        assert!(allowed(&ALLOWED));
        assert!(!allowed(&[3, 0, 0, 0, 9, 8, 7, 6, 5, 4, 3, 2]));
    }
}
