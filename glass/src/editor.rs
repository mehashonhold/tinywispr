//! Windows owns the focused edit control, including its IME context, caret and selection.
use super::*;
use windows::Win32::UI::{
    Controls::{EM_SETMARGINS, EM_SETSEL},
    Input::KeyboardAndMouse::SetFocus,
};
extern "system" fn host_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if (m == WM_ACTIVATE || m == WM_COMMAND)
            && let Ok(owner) = GetWindow(h, GW_OWNER)
        {
            let _ = PostMessageW(Some(owner), INPUT + m, w, l);
        }
        if m == WM_CTLCOLOREDIT {
            let light = GetWindowLongPtrW(h, GWLP_USERDATA) != 0;
            let dc = HDC(w.0 as _);
            let bg = COLORREF(if light { 0xeee6e1 } else { 0x49362a });
            SetBkColor(dc, bg);
            SetDCBrushColor(dc, bg);
            SetTextColor(dc, COLORREF(if light { 0x423618 } else { 0xeaeaea }));
            return LRESULT(GetStockObject(DC_BRUSH).0 as _);
        }
        DefWindowProcW(h, m, w, l)
    }
}
pub struct Editor {
    host: HWND,
    pub h: HWND,
    pub field: Field,
    font: HFONT,
}
impl Editor {
    pub fn open(
        owner: HWND,
        field: Field,
        r: Rect,
        text: &str,
        s: f32,
        quiet: bool,
        light: bool,
    ) -> Result<Self> {
        unsafe {
            let cn = w!("TinyWisprEdit");
            let inst = GetModuleHandleW(None)?;
            let wc = WNDCLASSW {
                lpfnWndProc: Some(host_proc),
                hInstance: inst.into(),
                lpszClassName: cn,
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(Error::from_thread());
            }
            let mut pt = POINT::default();
            let _ = ClientToScreen(owner, &mut pt);
            let ww = ((r.2 - 10.) * s).round() as i32;
            let hh = ((r.3 - 10.) * s).round() as i32;
            let host = CreateWindowExW(
                WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST
                    | if quiet {
                        WS_EX_NOACTIVATE
                    } else {
                        WINDOW_EX_STYLE(0)
                    },
                cn,
                None,
                WS_POPUP,
                pt.x + ((r.0 + 5.) * s).round() as i32,
                pt.y + ((r.1 + 5.) * s).round() as i32,
                ww,
                hh,
                Some(owner),
                None,
                Some(inst.into()),
                None,
            )?;
            SetWindowLongPtrW(host, GWLP_USERDATA, light as _);
            let h = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                &HSTRING::from(text),
                WS_VISIBLE | WS_CHILD | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                0,
                0,
                ww,
                hh,
                Some(host),
                None,
                Some(inst.into()),
                None,
            )?;
            let font = CreateFontW(
                -(14. * s).round() as i32,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                w!("Lexend Deca"),
            );
            let e = Self {
                host,
                h,
                field,
                font,
            };
            SendMessageW(
                h,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(0)),
            );
            SendMessageW(h, EM_SETMARGINS, Some(WPARAM(3)), Some(LPARAM(0x40004)));
            let _ = ShowWindow(host, SW_SHOWNOACTIVATE);
            if !quiet {
                let _ = SetFocus(Some(h));
            }
            SendMessageW(h, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            Ok(e)
        }
    }
    pub fn read(&self) -> String {
        unsafe {
            let mut t = vec![0; GetWindowTextLengthW(self.h) as usize + 1];
            let n = GetWindowTextW(self.h, &mut t);
            String::from_utf16_lossy(&t[..n as usize])
        }
    }
}
impl Drop for Editor {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.host);
            let _ = DeleteObject(self.font.into());
        }
    }
}
