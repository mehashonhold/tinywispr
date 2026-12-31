//! The icon on the Start menu, the desktop and the taskbar follows the light or dark Windows mode.
//!
//! A program file has one fixed icon for Windows, so its shortcuts are pointed at the fitting one of the
//! two in the file. Only shortcuts that start this very program are touched.
use super::*;
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU8, Ordering},
};
use windows::Win32::{System::Com::*, UI::Shell::*};
const UNKNOWN: u8 = 2;
/// The icon set last. Windows announces many settings; only a change of mode needs work.
static SET: AtomicU8 = AtomicU8::new(UNKNOWN);

pub fn follow_theme() {
    // The place in the program file: app.rc puts the icon for light Windows first.
    let icon = !tray::personalization(w!("SystemUsesLightTheme"), false) as u8;
    if SET.swap(icon, Ordering::AcqRel) == icon {
        return;
    }
    let started = std::thread::Builder::new()
        .name("glass-shortcuts".into())
        .spawn(move || unsafe {
            if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
                return;
            }
            if let Ok(exe) = std::env::current_exe() {
                for file in places() {
                    // A shortcut that cannot be changed keeps the icon it has.
                    let _ = point(&file, &exe, icon as i32);
                }
            }
            CoUninitialize()
        });
    if started.is_err() {
        SET.store(UNKNOWN, Ordering::Release);
    }
}
fn places() -> Vec<PathBuf> {
    let folder = |id| unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let path = p.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(p.0.cast()));
        path
    };
    [
        folder(&FOLDERID_Programs),
        folder(&FOLDERID_Desktop),
        folder(&FOLDERID_RoamingAppData)
            .map(|p| p.join("Microsoft\\Internet Explorer\\Quick Launch\\User Pinned\\TaskBar")),
    ]
    .into_iter()
    .flatten()
    .map(|p| p.join("TinyWispr.lnk"))
    .filter(|p| p.is_file())
    .collect()
}
/// Give one shortcut to `exe` the icon at this place in it. Returns whether it was changed.
fn point(file: &Path, exe: &Path, icon: i32) -> Result<bool> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let disk: IPersistFile = link.cast()?;
        let name = HSTRING::from(file);
        disk.Load(&name, STGM_READWRITE)?;
        let text = |b: &[u16]| {
            String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())])
        };
        let mut buffer = [0u16; 1024];
        link.GetPath(&mut buffer, std::ptr::null_mut(), 0)?;
        if text(&buffer).to_lowercase() != exe.to_string_lossy().to_lowercase() {
            return Ok(false);
        }
        let mut now = 0;
        buffer.fill(0);
        link.GetIconLocation(&mut buffer, &mut now)?;
        let from = text(&buffer).to_lowercase();
        let own = from.is_empty() || from == exe.to_string_lossy().to_lowercase();
        // An icon somebody chose from another file stays.
        if !own || now == icon {
            return Ok(false);
        }
        link.SetIconLocation(&HSTRING::from(exe), icon)?;
        disk.Save(&name, true)?;
        SHChangeNotify(
            SHCNE_UPDATEITEM,
            SHCNF_PATHW,
            Some(name.as_ptr().cast()),
            None,
        );
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_our_own_shortcut_changes() -> Result<()> {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
            let exe = std::env::current_exe().unwrap();
            let file = std::env::temp_dir().join(format!("tinywispr-{}.lnk", std::process::id()));
            {
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
                link.SetPath(&HSTRING::from(exe.as_path()))?;
                link.cast::<IPersistFile>()?
                    .Save(&HSTRING::from(file.as_path()), true)?;
            }
            assert!(!point(&file, &exe, 0)?);
            assert!(point(&file, &exe, 1)?);
            assert!(!point(&file, &exe, 1)?);
            assert!(!point(&file, Path::new("C:\\other.exe"), 0)?);
            assert!(point(&file, &exe, 0)?);
            let _ = std::fs::remove_file(&file);
        }
        Ok(())
    }
}
