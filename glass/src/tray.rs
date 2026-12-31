use super::*;
use std::time::{Duration, Instant};
use windows::Win32::{System::Registry::*, UI::Shell::*};
pub const TRAY: u32 = WM_APP + 120;
pub fn personalization(key: PCWSTR, default: bool) -> bool {
    unsafe {
        let mut v = 0u32;
        let mut len = 4;
        if RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            key,
            RRF_RT_REG_DWORD,
            None,
            Some((&mut v as *mut u32).cast()),
            Some(&mut len),
        ) == ERROR_SUCCESS
        {
            v != 0
        } else {
            default
        }
    }
}
struct Icon(HICON);
impl Drop for Icon {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyIcon(self.0);
        }
    }
}
impl Icon {
    fn create(state: TrayState, light: bool) -> Result<Self> {
        unsafe {
            let png: &[u8] = match state {
                TrayState::Listening => include_bytes!("../assets/tray-listening.png"),
                _ if light => include_bytes!("../assets/tray-on-light.png"),
                _ => include_bytes!("../assets/tray-on-dark.png"),
            };
            let size = GetSystemMetrics(SM_CXSMICON).max(16);
            let icon = Self(CreateIconFromResourceEx(
                png,
                true,
                0x30000,
                size,
                size,
                LR_DEFAULTCOLOR,
            )?);
            if state != TrayState::Paused {
                return Ok(icon);
            }
            let mut info = ICONINFO::default();
            GetIconInfo(icon.0, &mut info)?;
            let bytes = (size * size * 4) as usize;
            let mut pixels = vec![0u8; bytes];
            let result = if GetBitmapBits(info.hbmColor, bytes as _, pixels.as_mut_ptr().cast())
                == bytes as i32
            {
                for b in &mut pixels {
                    *b = (*b as u16 * 45 / 100) as u8
                }
                SetBitmapBits(info.hbmColor, bytes as _, pixels.as_ptr().cast());
                CreateIconIndirect(&info).map(Self)
            } else {
                Ok(icon)
            };
            let _ = DeleteObject(info.hbmColor.into());
            let _ = DeleteObject(info.hbmMask.into());
            result
        }
    }
}
#[derive(Default)]
struct Toggle {
    blur: Option<Instant>,
    suppress: bool,
}
impl Toggle {
    fn down(&mut self, visible: bool) -> bool {
        self.suppress = visible
            || self
                .blur
                .take()
                .is_some_and(|t| t.elapsed() < Duration::from_millis(250));
        self.suppress
    }
    fn up(&mut self) -> bool {
        !std::mem::take(&mut self.suppress)
    }
}
pub fn created_message() -> u32 {
    static CREATED: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *CREATED.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}
pub struct Tray {
    h: HWND,
    attempts: u8,
    state: TrayState,
    light: bool,
    paused: bool,
    copy: bool,
    toggle: Toggle,
}
impl Tray {
    pub fn new(h: HWND) -> Result<Self> {
        let mut t = Self {
            h,
            attempts: 0,
            state: TrayState::Idle,
            light: false,
            paused: false,
            copy: false,
            toggle: Toggle::default(),
        };
        let _ = created_message();
        t.install(true)?;
        Ok(t)
    }
    fn data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as _,
            hWnd: self.h,
            uID: 1,
            ..Default::default()
        }
    }
    pub fn install(&mut self, add: bool) -> Result<()> {
        // Explorer can announce TaskbarCreated before the notification area is ready.
        if let Err(error) = self.notify(add) {
            if self.attempts >= 3 {
                return Err(error);
            }
            self.attempts += 1;
            unsafe {
                SetTimer(Some(self.h), 6, 1000, None);
            }
        } else {
            self.attempts = 0;
            unsafe {
                let _ = KillTimer(Some(self.h), 6);
            }
        }
        Ok(())
    }
    fn notify(&mut self, add: bool) -> Result<()> {
        unsafe {
            self.light = personalization(w!("SystemUsesLightTheme"), false);
            let icon = Icon::create(self.state, self.light)?;
            let mut data = self.data();
            data.uCallbackMessage = TRAY;
            data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
            data.hIcon = icon.0;
            for (v, k) in data.szTip.iter_mut().zip("TinyWispr".encode_utf16()) {
                *v = k;
            }
            if !Shell_NotifyIconW(if add { NIM_ADD } else { NIM_MODIFY }, &data).as_bool() {
                if add && Shell_NotifyIconW(NIM_MODIFY, &data).as_bool() {
                    return Ok(());
                }
                return Err(Error::from_thread());
            }
            if add {
                data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                if !Shell_NotifyIconW(NIM_SETVERSION, &data).as_bool() {
                    return Err(Error::from_thread());
                }
            }
            Ok(())
        }
    }
    pub fn update(&mut self, state: TrayState, paused: bool, copy: bool) -> Result<()> {
        self.paused = paused;
        self.copy = copy;
        if state != self.state || self.light != personalization(w!("SystemUsesLightTheme"), false) {
            self.state = state;
            self.install(false)?;
        }
        Ok(())
    }
    pub fn anchor(&self) -> Option<PhysRect> {
        unsafe {
            Shell_NotifyIconGetRect(&NOTIFYICONIDENTIFIER {
                cbSize: size_of::<NOTIFYICONIDENTIFIER>() as _,
                hWnd: self.h,
                uID: 1,
                ..Default::default()
            })
            .ok()
            .map(phys)
        }
    }
    fn menu(&self, x: i32, y: i32) -> Result<i32> {
        unsafe {
            let menu = CreatePopupMenu()?;
            let result = (|| {
                AppendMenuW(menu, MF_STRING, 1, w!("Open"))?;
                AppendMenuW(
                    menu,
                    if self.copy { MF_STRING } else { MF_GRAYED },
                    2,
                    w!("Copy last text"),
                )?;
                AppendMenuW(
                    menu,
                    if self.paused { MF_CHECKED } else { MF_STRING },
                    3,
                    w!("Pause"),
                )?;
                AppendMenuW(menu, MF_SEPARATOR, 0, None)?;
                AppendMenuW(menu, MF_STRING, 4, w!("Quit"))?;
                let _ = SetForegroundWindow(self.h);
                let id = TrackPopupMenu(
                    menu,
                    TPM_RETURNCMD | TPM_RIGHTBUTTON,
                    x,
                    y,
                    None,
                    self.h,
                    None,
                )
                .0;
                let _ = PostMessageW(Some(self.h), WM_NULL, WPARAM(0), LPARAM(0));
                Ok(id)
            })();
            let _ = DestroyMenu(menu);
            result
        }
    }
}
impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.data());
        }
    }
}
impl Runtime {
    pub(super) fn blur_hide(&mut self) {
        if self.visible
            && let Some(t) = &mut self.tray
        {
            t.toggle.blur = Some(Instant::now());
        }
        self.hide()
    }
    pub(super) fn tray_action(&self, a: TrayAction) {
        self.worker
            .run(move |b| b.tray_action(a).map(|_| api::Event::Done))
    }
    fn open_from_tray(&mut self, anchor: Option<PhysRect>) -> Result<()> {
        self.worker
            .run(|b| b.panel_shown().map(|_| api::Event::Done));
        self.show(anchor, Page::Home)
    }
    pub(super) fn tray_message(&mut self, w: WPARAM, l: LPARAM) -> Result<()> {
        let Some(t) = &mut self.tray else {
            return Ok(());
        };
        let a = t.anchor();
        match l.0 as u32 & 65535 {
            WM_LBUTTONDOWN => {
                if t.toggle.down(self.visible) {
                    self.hide()
                }
            }
            WM_LBUTTONUP => {
                if t.toggle.up() {
                    self.open_from_tray(a)?
                }
            }
            n if n == NIN_SELECT + 1 => self.open_from_tray(a)?,
            WM_CONTEXTMENU if !self.opt.quiet => {
                match t.menu(w.0 as i16 as i32, (w.0 >> 16) as i16 as i32)? {
                    1 => self.open_from_tray(a)?,
                    2 => self.tray_action(TrayAction::CopyLast),
                    3 => self.tray_action(TrayAction::TogglePause),
                    4 => self.tray_action(TrayAction::Quit),
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn suppress_reopen_after_blur() {
        let mut t = Toggle {
            blur: Some(Instant::now()),
            ..Default::default()
        };
        assert!(t.down(false));
        assert!(!t.up());
        assert!(!t.down(false));
        assert!(t.up());
    }
    #[test]
    fn all_icons_load() {
        for light in [true, false] {
            for state in [TrayState::Idle, TrayState::Paused, TrayState::Listening] {
                assert!(Icon::create(state, light).is_ok())
            }
        }
    }
}
