use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::{
    System::{Com::*, Variant::*},
    UI::Accessibility::*,
};
#[derive(Clone, Copy)]
pub struct Caret {
    pub line: PhysRect,
    pub window: PhysRect,
    pub rgb: u32,
    /// Empty pixels to the left of the cursor, where the moving line can go.
    pub clear: i32,
    /// The colour behind is one even colour, apart from text.
    pub even: bool,
}
/// What a probe found. Without a text cursor, `under` is the colour where the words go instead.
#[derive(Clone, Copy)]
pub struct Found {
    pub caret: Option<Caret>,
    pub under: Option<u32>,
}
static BUSY: AtomicBool = AtomicBool::new(false);
/// COM can outlive the deadline in an unresponsive application. Never queue a second probe.
pub fn probe(ui: UiHandle, serial: u64, fg: HWND, fallback: PhysRect) -> bool {
    if BUSY.swap(true, Ordering::AcqRel) {
        return false;
    }
    let raw = fg.0 as isize;
    if std::thread::Builder::new()
        .name("glass-caret".into())
        .spawn(move || {
            let fg = HWND(raw as _);
            let result = unsafe {
                // Every position here is in real pixels, whatever the program's own setting.
                let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
                let caret = find(fg, initialized);
                if initialized {
                    CoUninitialize()
                }
                Found {
                    under: if caret.is_none() {
                        sample(fallback)
                    } else {
                        None
                    },
                    caret,
                }
            };
            BUSY.store(false, Ordering::Release);
            ui.post(api::Event::Caret(serial, raw, result))
        })
        .is_err()
    {
        BUSY.store(false, Ordering::Release);
        return false;
    }
    true
}
fn find(fg: HWND, com: bool) -> Option<Caret> {
    unsafe {
        let mut rect = RECT::default();
        GetWindowRect(fg, &mut rect).ok()?;
        let tid = GetWindowThreadProcessId(fg, None);
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as _,
            ..Default::default()
        };
        GetGUIThreadInfo(tid, &mut info).ok()?;
        let mut p = POINT {
            x: info.rcCaret.left,
            y: info.rcCaret.top,
        };
        let mut height = info.rcCaret.bottom - info.rcCaret.top;
        if info.hwndCaret.is_invalid()
            || height <= 0
            || !ClientToScreen(info.hwndCaret, &mut p).as_bool()
        {
            if !com || info.hwndFocus.is_invalid() {
                return None;
            }
            let mut ptr = std::ptr::null_mut();
            AccessibleObjectFromWindow(
                info.hwndFocus,
                OBJID_CARET.0 as u32,
                &IAccessible::IID,
                &mut ptr,
            )
            .ok()?;
            if ptr.is_null() {
                return None;
            }
            let obj = IAccessible::from_raw(ptr);
            let mut width = 0;
            obj.accLocation(
                &mut p.x,
                &mut p.y,
                &mut width,
                &mut height,
                &VARIANT::from(0i32),
            )
            .ok()?;
        }
        if height <= 0
            || height > 500
            || fg != GetForegroundWindow()
            || !PtInRect(&rect, p).as_bool()
            || MonitorFromPoint(p, MONITOR_DEFAULTTONULL).is_invalid()
        {
            return None;
        }
        let line = PhysRect {
            left: p.x,
            top: p.y,
            right: p.x + 1,
            bottom: p.y + height,
        };
        // Both sides of the cursor in one copy.
        let left = (p.x - LOOK_LEFT).max(rect.left);
        let shot = shot(PhysRect {
            left,
            right: (p.x + 44).min(rect.right),
            ..line
        })?;
        let at = p.x - left;
        let right = shot.part(at + 4, shot.w);
        let beside = if right.len() as i32 >= 20 * shot.h {
            right
        } else {
            shot.part(0, at - 3)
        };
        let all = beside.len();
        let (rgb, count) = commonest(beside)?;
        Some(Caret {
            line,
            window: phys(rect),
            rgb,
            clear: shot.clear(at),
            even: count * 2 > all,
        })
    }
}
/// How far left of the text cursor to look for an empty place, in pixels.
const LOOK_LEFT: i32 = 130;
/// The commonest colour in a part of the screen, which is the one behind any text there.
pub fn sample(r: PhysRect) -> Option<u32> {
    commonest(shot(r)?.pixels).map(|(rgb, _)| rgb)
}
struct Shot {
    w: i32,
    h: i32,
    pixels: Vec<u32>,
}
impl Shot {
    fn part(&self, from: i32, to: i32) -> Vec<u32> {
        let (from, to) = (from.clamp(0, self.w), to.clamp(0, self.w));
        self.pixels
            .chunks_exact(self.w as usize)
            .flat_map(|row| &row[from as usize..to.max(from) as usize])
            .copied()
            .collect()
    }
    /// How many pixels left of `at` hold no text. A column of one colour is empty, and so is the edge
    /// of a text box. A few mixed columns are allowed for its round corner.
    fn clear(&self, at: i32) -> i32 {
        let mut mixed = 0;
        // The cursor itself can be a few pixels wide.
        for x in (0..at - 3).rev() {
            let column = self.part(x, x + 1);
            if column.iter().any(|p| p != &column[0]) {
                mixed += 1;
                if mixed > 4 {
                    return at - x - 1;
                }
            }
        }
        at.max(0)
    }
}
/// One copy of a part of the screen: each separate `GetPixel` waits for the next screen refresh, about 16 ms.
fn shot(r: PhysRect) -> Option<Shot> {
    let (w, h) = (r.width().clamp(1, 200), r.height().clamp(1, 60));
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return None;
        }
        let memory = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(memory, bitmap.into());
        let copied = BitBlt(memory, 0, 0, w, h, Some(screen), r.left, r.top, SRCCOPY).is_ok();
        SelectObject(memory, old);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as _,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u32; (w * h) as usize];
        let lines = GetDIBits(
            memory,
            bitmap,
            0,
            h as _,
            Some(pixels.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        pixels.iter_mut().for_each(|p| *p &= 0xffffff);
        (copied && lines == h).then_some(Shot { w, h, pixels })
    }
}
/// The commonest colour and how often it is there.
fn commonest(mut pixels: Vec<u32>) -> Option<(u32, usize)> {
    pixels.sort_unstable();
    pixels
        .chunk_by(|a, b| a == b)
        .max_by_key(|run| run.len())
        .map(|run| (run[0], run.len()))
}
/// With less than this to the right of the cursor, the words go below its line.
pub const ROOM: i32 = 220;
/// Where the box goes. `lead` is the part of it that stands left of the cursor.
pub fn position(
    caret: Option<Caret>,
    work: PhysRect,
    s: f32,
    width: i32,
    height: i32,
    lead: i32,
) -> (i32, i32) {
    let (x, y) = if let Some(c) = caret {
        let l = c.line;
        if c.window.right.min(work.right) - l.left >= ROOM {
            (l.left - lead, l.center_y() - height / 2)
        } else {
            (l.left.min(c.window.right - width), l.bottom + 2)
        }
    } else {
        (
            work.center_x() - width / 2,
            work.bottom - (24. * s).round() as i32 - height,
        )
    };
    (
        x.clamp(work.left, (work.right - width).max(work.left)),
        y.clamp(work.top, (work.bottom - height).max(work.top)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_colour_behind_the_text() {
        assert_eq!(
            commonest(vec![0x26282d, 0xffffff, 0x26282d]),
            Some((0x26282d, 2))
        );
        assert_eq!(commonest(vec![]), None);
    }
    #[test]
    fn caret_or_bottom() {
        let work = PhysRect {
            left: -1600,
            top: 0,
            right: 0,
            bottom: 900,
        };
        let mut c = Caret {
            line: PhysRect {
                left: -400,
                top: 100,
                right: -399,
                bottom: 120,
            },
            window: work,
            rgb: 0,
            clear: 0,
            even: true,
        };
        assert_eq!(position(Some(c), work, 1., 300, 28, 0), (-400, 96));
        assert_eq!(position(Some(c), work, 1., 300, 28, 50), (-450, 96));
        c.line.left = -100;
        assert_eq!(position(Some(c), work, 1., 300, 28, 0), (-300, 122));
        assert_eq!(position(None, work, 1., 300, 28, 0), (-950, 848));
    }
    #[test]
    fn empty_place_left_of_the_cursor() {
        let (w, h) = (60, 4);
        let mut shot = Shot {
            w,
            h,
            pixels: vec![7; (w * h) as usize],
        };
        assert_eq!(shot.clear(50), 50);
        // The straight edge of a text box.
        (0..h).for_each(|y| shot.pixels[(y * w + 30) as usize] = 9);
        assert_eq!(shot.clear(50), 50);
        // Letters.
        (10..20).for_each(|x| shot.pixels[(w + x) as usize] = 9);
        assert_eq!(shot.clear(50), 34);
        assert_eq!(shot.clear(2), 2);
    }
}
