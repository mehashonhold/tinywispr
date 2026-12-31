use super::*;
use crate::caret::*;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::{
    Direct2D::{Common::*, *},
    DirectWrite::*,
};
const FRAME: usize = 4;
const TIMEOUT: usize = 5;
const RETRY: usize = 6;
/// Between two drawings of the moving line, and while words slide.
const SLOW: u32 = 34;
const FAST: u32 = 15;
/// How long the words wait for the text cursor before they show at the bottom. They still move to it later.
const PATIENCE: u32 = 200;
/// Between two looks for a text cursor that was not found.
const RETRY_EVERY: u32 = 400;
/// The moving line, where it starts, and where the words start after it.
const WAVE: f32 = 44.;
const WAVE_X: f32 = 4.;
const TEXT: f32 = WAVE_X + WAVE + 8.;
/// The text cursor stands between the two, this far before the words.
const GAP: f32 = 3.5;
const TALL: f32 = 28.;
/// The longest box. After that the words slide under the moving line and fade away there.
const LONGEST: f32 = 340.;
const FADE: f32 = 40.;
/// Free space around the words, so that no letter is cut.
const EDGE: f32 = 2.;
/// The size of the words without a text cursor to compare with, and how tall a cursor is beside such words.
const SIZE: f32 = 15.;
const CURSOR: f32 = 20.;
/// How strong the fill is: about 85 % of what is behind shows through.
const FILL: u8 = 38;
/// The words, drawn again for each step of a slide.
struct Words {
    layer: Layer,
    layout: IDWriteTextLayout,
    /// The last words, which can still change: where they start and how many.
    tail: DWRITE_TEXT_RANGE,
    rtl: bool,
    /// The width of the text and of the place it shows in.
    width: f32,
    room: f32,
    ink: u32,
    halo: u32,
    /// How strong the settled and the last words are.
    strength: (u8, u8),
}
impl Words {
    fn hidden(&self) -> f32 {
        (self.width - self.room).max(0.)
    }
    fn draw(&self, slid: f32) -> Result<()> {
        let l = &self.layout;
        self.layer.draw(|d| unsafe {
            // Nothing hidden, nothing faded. The fade grows with the first pixels that slide away.
            let faded = (slid / FADE).min(1.);
            let make = |c: u32| -> Result<ID2D1LinearGradientBrush> {
                let a = (c >> 24) as f32;
                let stops = [
                    D2D1_GRADIENT_STOP {
                        position: 0.,
                        color: rgba(alpha(c, (a * (1. - faded)) as u8)),
                    },
                    D2D1_GRADIENT_STOP {
                        position: 1.,
                        color: rgba(c),
                    },
                ];
                let dc: ID2D1RenderTarget = d.dc.cast()?;
                let stops = dc.CreateGradientStopCollection(
                    &stops,
                    D2D1_GAMMA_2_2,
                    D2D1_EXTEND_MODE_CLAMP,
                )?;
                let (from, to) = if self.rtl {
                    (EDGE + self.room, EDGE + self.room - FADE)
                } else {
                    (EDGE, EDGE + FADE)
                };
                dc.CreateLinearGradientBrush(
                    &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                        startPoint: v(from, 0.),
                        endPoint: v(to, 0.),
                    },
                    None,
                    &stops,
                )
            };
            let x = if self.rtl {
                EDGE + self.room - 100000. + slid
            } else {
                EDGE - slid
            };
            let draw = |x: f32, y: f32, b: &ID2D1LinearGradientBrush| {
                d.dc.DrawTextLayout(v(x, y), l, b, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT)
            };
            // The colour behind the words, drawn close around the letters. Not visible on an even
            // background, and keeps them readable on anything else without a filled box.
            l.SetDrawingEffect(None, self.tail)?;
            let halo = make(self.halo)?;
            for (dx, dy) in [
                (-1.6, 0.),
                (1.6, 0.),
                (0., -1.6),
                (0., 1.6),
                (-1.1, -1.1),
                (1.1, -1.1),
                (-1.1, 1.1),
                (1.1, 1.1),
            ] {
                draw(x + dx, dy, &halo);
            }
            if self.tail.length > 0 {
                l.SetDrawingEffect(&make(alpha(self.ink, self.strength.1))?, self.tail)?;
            }
            draw(x, 0., &make(alpha(self.ink, self.strength.0))?);
            Ok(())
        })
    }
}
pub struct Caption {
    h: HWND,
    owner: HWND,
    target: DesktopWindowTarget,
    data: CaptionEventDto,
    caret: Option<Caret>,
    /// The colour behind the words when there is no text cursor.
    under: Option<u32>,
    work: PhysRect,
    s: f32,
    sequence: u64,
    waiting: bool,
    wave: Option<Layer>,
    words: Option<Words>,
    /// How far the words have slid, on its way to how far they must.
    slid: f32,
    p: Palette,
    phase: f32,
    level: f32,
    amp: f32,
    last: Instant,
}
/// What survives a rebuild of the window: the words and where they are.
pub type Kept = (CaptionEventDto, Option<Caret>, PhysRect, f32);
impl Caption {
    pub fn kept(&self) -> Kept {
        (self.data.clone(), self.caret, self.work, self.s)
    }
    pub fn new(owner: HWND, g: &Graphics) -> Result<Self> {
        unsafe {
            let h = CreateWindowExW(
                WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    // Only the pair lets clicks through to other programs.
                    | WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_NOREDIRECTIONBITMAP,
                w!("TinyWisprGlass"),
                w!("TinyWispr indicator"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(GetModuleHandleW(None)?.into()),
                None,
            )?;
            let target = g.target(h, &g.c.CreateContainerVisual()?)?;
            Ok(Self {
                h,
                owner,
                target,
                data: Default::default(),
                caret: None,
                under: None,
                work: monitor(None).1,
                s: 1.,
                sequence: 0,
                waiting: false,
                wave: None,
                words: None,
                slid: 0.,
                p: Palette::new(false),
                phase: 1.4,
                level: 0.,
                amp: 0.,
                last: Instant::now(),
            })
        }
    }
    fn listening(&self) -> bool {
        matches!(self.data.kind.as_str(), "listening" | "words")
    }
    fn sliding(&self) -> bool {
        self.words.as_ref().is_some_and(|t| t.hidden() != self.slid)
    }
    fn frame(&mut self) -> Result<()> {
        let dt = self.last.elapsed().as_secs_f32().min(0.1);
        self.last = Instant::now();
        if self.sliding()
            && let Some(t) = &self.words
        {
            let left = t.hidden() - self.slid;
            self.slid += left * (1. - (-dt * 9.).exp());
            if left.abs() < 0.4 {
                self.slid = t.hidden();
                unsafe { SetTimer(Some(self.owner), FRAME, SLOW, None) };
            }
            t.draw(self.slid)?;
        }
        let Some(w) = &self.wave else { return Ok(()) };
        self.phase += dt * 10.;
        let goal = 0.14 + 0.86 * self.level.powf(0.7);
        self.amp += (goal - self.amp) * (1. - (-dt * 14.).exp());
        w.draw(|d| d.wave(Rect(0., 0., WAVE, 16.), self.p, self.phase, self.amp))
    }
    /// Pixels per unit. The words follow the size of the text they are written into, which shows in
    /// the height of its cursor. Without one, only the Windows scaling counts.
    fn zoom(&self) -> f32 {
        self.s
            * self.caret.map_or(1., |c| {
                (c.line.height() as f32 / self.s / CURSOR).clamp(0.75, 1.5)
            })
    }
    fn paint(&mut self, g: &Graphics, solid: bool, animate: bool) -> Result<()> {
        unsafe {
            let s = self.zoom();
            let data = &self.data;
            let message = data.kind == "message";
            let t = if message {
                data.text.clone()
            } else {
                let gap = !data.settled.is_empty() && !data.tail.is_empty();
                format!(
                    "{}{}{}",
                    data.settled,
                    if gap { " " } else { "" },
                    data.tail
                )
            };
            let t = t.replace(['\r', '\n'], " ");
            let rtl = rtl(&t);
            let l = layout(&g.dw, &t, SIZE, false, 100000., TALL)?;
            let tw = width(&l)?.ceil();
            // The text cursor divides the two: the line on its left, the words on its right. Only at the very
            // edge of the screen, and for right-to-left text, does everything start at the cursor.
            let before = ((TEXT - GAP) * s).round() as i32;
            let lead = match self.caret {
                Some(c) if !rtl && c.line.left - before >= self.work.left => before,
                _ => -4,
            };
            let room = self.caret.map_or(self.work.width(), |c| {
                let gap = c.window.right.min(self.work.right) - c.line.left;
                if gap >= ROOM {
                    gap + lead
                } else {
                    c.window.width()
                }
            });
            let (start, after) = if message { (10., 10.) } else { (TEXT, 8.) };
            let inset = if t.is_empty() {
                WAVE + 2. * WAVE_X
            } else {
                start + after
            };
            let most = if message { 444. } else { LONGEST };
            let w = (tw + inset).min(most).min(room as f32 / s).max(inset);
            let size = v((w * s).round(), (TALL * s).round());
            let c = &g.c;
            let root = c.CreateContainerVisual()?;
            root.SetSize(size)?;
            let geo = c.CreateRoundedRectangleGeometry()?;
            geo.SetSize(size)?;
            geo.SetCornerRadius(v(8. * s, 8. * s))?;
            root.SetClip(&c.CreateGeometricClipWithGeometry(&geo)?)?;
            let p = self.p;
            // No blur here: it smears what is behind into a visible box.
            let behind = self.caret.map(|c| c.rgb).or(self.under).unwrap_or(p.tint);
            let fill = c.CreateSpriteVisual()?;
            fill.SetSize(size)?;
            fill.SetBrush(&c.CreateColorBrushWithColor(color(alpha(
                behind,
                match (solid, message) {
                    (true, _) => 255,
                    (_, true) => 215,
                    _ => FILL,
                },
            )))?)?;
            root.Children()?.InsertAtTop(&fill)?;
            if self.caret.is_none() || solid {
                g.layer(&root, w, TALL, s)?.draw(|d| {
                    d.outline(
                        Rect(0.5, 0.5, w - 1., TALL - 1.),
                        7.5,
                        alpha(if p.light { 0x313d5a } else { WHITE }, 20),
                        1.,
                    );
                    Ok(())
                })?;
            }
            // Text that is already there would show through. Cover only its line, only under the words and the
            // moving line, in exactly its own background: nothing of a box is visible.
            if let Some(caret) = self.caret.filter(|c| c.even && !solid) {
                g.layer(&root, w, TALL, s)?.draw(|d| {
                    let cover = |from: f32, to: f32, soft: f32, edge: f32| -> Result<()> {
                        let stops = [(0., 0), (1., 255)].map(|(position, a)| D2D1_GRADIENT_STOP {
                            position,
                            color: rgba(alpha(behind, a)),
                        });
                        let dc: ID2D1RenderTarget = d.dc.cast()?;
                        let stops = dc.CreateGradientStopCollection(
                            &stops,
                            D2D1_GAMMA_2_2,
                            D2D1_EXTEND_MODE_CLAMP,
                        )?;
                        let brush = dc.CreateLinearGradientBrush(
                            &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                                startPoint: v(edge, 0.),
                                endPoint: v(edge + soft, 0.),
                            },
                            None,
                            &stops,
                        )?;
                        d.dc.FillRectangle(&Rect(from, 3., to - from, TALL - 6.).d2(), &brush);
                        Ok(())
                    };
                    if lead < 0 {
                        return cover(0., w, -7., w);
                    }
                    if caret.before > 0 {
                        // The words before the cursor fade out towards the line instead of being cut.
                        let to = TEXT - GAP - 1.5;
                        let from = (TEXT - GAP - caret.before as f32 / s - 1.).max(0.);
                        cover(from, to, 9., from)?;
                    }
                    if !t.is_empty() {
                        cover(TEXT, w, -7., w)?;
                    }
                    Ok(())
                })?;
            }
            self.words = None;
            if t.is_empty() {
                self.slid = 0.;
            } else {
                let room = w - inset;
                let layer = g.layer(&root, room + 2. * EDGE, TALL, s)?;
                let x = if rtl { after } else { start };
                layer.visual.SetOffset(xyz(((x - EDGE) * s).round(), 0.))?;
                let tail = if message {
                    0
                } else {
                    data.tail.encode_utf16().count() as u32
                };
                let words = Words {
                    layer,
                    layout: l,
                    tail: DWRITE_TEXT_RANGE {
                        startPosition: (t.encode_utf16().count() as u32).saturating_sub(tail),
                        length: tail,
                    },
                    rtl,
                    width: tw,
                    room,
                    ink: p.ink,
                    halo: alpha(behind, if solid { 0 } else { 150 }),
                    // Like the grey text of a message box while it is not yet yours.
                    strength: match (message, self.caret.is_some()) {
                        (true, _) => (255, 255),
                        (_, true) => (175, 120),
                        _ => (225, 165),
                    },
                };
                if !animate || !self.listening() {
                    self.slid = words.hidden();
                }
                words.draw(self.slid)?;
                self.words = Some(words);
            }
            self.wave = None;
            if !message {
                let wave = g.layer(&root, WAVE, 16., s)?;
                let x = if rtl { w - WAVE - WAVE_X } else { WAVE_X };
                wave.visual
                    .SetOffset(xyz((x * s).round(), (6. * s).round()))?;
                wave.draw(|d| {
                    d.wave(
                        Rect(0., 0., WAVE, 16.),
                        p,
                        self.phase,
                        if self.listening() {
                            self.amp.max(0.25)
                        } else {
                            0.
                        },
                    )
                })?;
                self.wave = Some(wave);
            }
            self.target.SetRoot(&root)?;
            let (x, y) = position(self.caret, self.work, s, size.X as _, size.Y as _, lead);
            SetWindowPos(
                self.h,
                Some(HWND_TOPMOST),
                x,
                y,
                size.X as _,
                size.Y as _,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )?;
            if animate && self.listening() {
                let every = if self.sliding() { FAST } else { SLOW };
                SetTimer(Some(self.owner), FRAME, every, None);
            } else {
                let _ = KillTimer(Some(self.owner), FRAME);
            }
            Ok(())
        }
    }
}
impl Drop for Caption {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.h);
        }
    }
}
/// The middle of where the words go when there is no text cursor.
fn fallback(work: PhysRect, s: f32) -> PhysRect {
    let (left, top) = position(None, work, s, 160, (TALL * s) as i32, 0);
    PhysRect {
        left,
        top,
        right: left + 160,
        bottom: top + (TALL * s) as i32,
    }
}
impl Runtime {
    pub(super) fn caption(&mut self, d: CaptionEventDto) -> Result<()> {
        unsafe {
            if d.kind == "hidden" {
                self.follow(false);
                let _ = KillTimer(Some(self.h), FRAME);
                let _ = KillTimer(Some(self.h), TIMEOUT);
                let _ = KillTimer(Some(self.h), RETRY);
                if let Some(a) = &mut self.caption {
                    let _ = ShowWindow(a.h, SW_HIDE);
                    a.data = d;
                    a.wave = None;
                    a.words = None;
                    a.slid = 0.;
                    a.waiting = false;
                    a.amp = 0.;
                    a.target.SetRoot(&self.g.c.CreateContainerVisual()?)?;
                }
                return Ok(());
            }
            if self.caption.is_none() {
                self.caption = Some(Caption::new(self.h, &self.g)?)
            }
            let Some(a) = self.caption.as_mut() else {
                return Ok(());
            };
            let fresh =
                matches!(a.data.kind.as_str(), "" | "message" | "hidden") || d.kind == "message";
            a.data = d;
            if fresh {
                self.locate();
                self.follow(true);
            }
            self.paint_caption()
        }
    }
    pub(super) fn paint_caption(&mut self) -> Result<()> {
        if let Some(a) = &mut self.caption
            && !a.waiting
            && a.data.kind != "hidden"
        {
            let light = a.caret.map(|c| c.rgb).or(a.under).map_or(
                self.policy.light(self.view.state.settings.inner.theme),
                |rgb| {
                    let [_, r, g, b] = rgb.to_be_bytes();
                    299 * r as u32 + 587 * g as u32 + 114 * b as u32 > 140000
                },
            );
            a.p = Palette::new(light);
            let painted = self
                .paints
                .test_hook(&mut self.opt.fail_paints)
                .and_then(|()| a.paint(&self.g, self.policy.solid, self.policy.animate));
            self.paints.note(painted)?;
        }
        Ok(())
    }
    /// Find where the words go: the text cursor of the program in front, or else the bottom of its screen.
    fn locate(&mut self) {
        let Some(a) = self.caption.as_mut() else {
            return;
        };
        unsafe {
            a.sequence = a.sequence.wrapping_add(1);
            a.caret = None;
            a.under = None;
            a.waiting = false;
            let _ = KillTimer(Some(self.h), RETRY);
            let fg = if self.opt.quiet {
                HWND::default()
            } else {
                GetForegroundWindow()
            };
            let mut r = RECT::default();
            let rect = if !fg.is_invalid() && GetWindowRect(fg, &mut r).is_ok() {
                Some(phys(r))
            } else {
                None
            };
            let (_, work, s) = monitor(rect);
            a.work = work;
            a.s = self.opt.scale.unwrap_or(s).clamp(0.5, 4.);
            if a.data.kind == "message" {
                if !self.opt.quiet {
                    a.under = sample(fallback(work, a.s));
                }
                return;
            }
            if self.opt.quiet {
                let x = work.center_x() - 190;
                let y = work.center_y();
                a.caret = Some(Caret {
                    line: PhysRect {
                        left: x,
                        top: y,
                        right: x + 1,
                        bottom: y + (CURSOR * a.s) as i32,
                    },
                    window: work,
                    rgb: if self.policy.light(self.view.state.settings.inner.theme) {
                        0xffffff
                    } else {
                        0x26282d
                    },
                    before: 200,
                    even: true,
                })
            } else if rect.is_some() {
                if probe(self.ui.clone(), a.sequence, fg, fallback(work, a.s)) {
                    a.waiting = true;
                    SetTimer(Some(self.h), TIMEOUT, PATIENCE, None);
                } else {
                    SetTimer(Some(self.h), RETRY, RETRY_EVERY, None);
                }
            }
        }
    }
    /// Listen for a change of the program in front while words are showing.
    fn follow(&mut self, on: bool) {
        let wanted = on
            && !self.opt.quiet
            && self
                .caption
                .as_ref()
                .is_some_and(|a| a.data.kind != "message");
        match (wanted, self.front.is_some()) {
            (true, false) => self.front = Front::watch(&self.ui),
            (false, true) => self.front = None,
            _ => {}
        }
    }
    pub(super) fn front_changed(&mut self) -> Result<()> {
        if self.front.is_none() {
            return Ok(());
        }
        self.locate();
        self.paint_caption()
    }
    pub(super) fn restore_caption(&mut self, kept: Kept) -> Result<()> {
        let (data, caret, work, s) = kept;
        if matches!(data.kind.as_str(), "" | "hidden") {
            return Ok(());
        }
        let mut a = Caption::new(self.h, &self.g)?;
        (a.data, a.caret, a.work, a.s) = (data, caret, work, s);
        self.caption = Some(a);
        self.paint_caption()
    }
    pub(super) fn caret_result(&mut self, n: u64, h: isize, found: Found) -> Result<()> {
        let Some(a) = self.caption.as_mut().filter(|a| n == a.sequence) else {
            return Ok(());
        };
        let waited = std::mem::take(&mut a.waiting);
        if !a.listening() {
            return self.paint_caption();
        }
        unsafe {
            let _ = KillTimer(Some(self.h), TIMEOUT);
            if GetForegroundWindow().0 as isize == h {
                a.caret = found.caret;
                // Once the words are showing, the colour behind them would be their own.
                if waited {
                    a.under = found.under;
                }
            }
            if a.caret.is_none() {
                SetTimer(Some(self.h), RETRY, RETRY_EVERY, None);
            }
        }
        if waited || a.caret.is_some() {
            self.paint_caption()?
        }
        Ok(())
    }
    /// Look again: some programs only learn that somebody asks for their cursor from the first question.
    fn retry_caret(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.h), RETRY);
            if let Some(a) = self.caption.as_ref().filter(|a| a.listening())
                && a.caret.is_none()
                && !probe(
                    self.ui.clone(),
                    a.sequence,
                    GetForegroundWindow(),
                    fallback(a.work, a.s),
                )
            {
                SetTimer(Some(self.h), RETRY, RETRY_EVERY, None);
            }
        }
    }
    pub(super) fn caption_timer(&mut self, id: usize) -> Result<()> {
        if let Some(a) = &mut self.caption {
            if id == FRAME
                && a.listening()
                && (a.sliding() || a.last.elapsed() >= Duration::from_secs_f64(1. / 30.))
            {
                let drawn = a.frame();
                self.paints.note(drawn)?;
            }
            if id == RETRY {
                self.retry_caret();
                return Ok(());
            }
            if id == TIMEOUT {
                unsafe {
                    let _ = KillTimer(Some(self.h), TIMEOUT);
                }
                a.waiting = false;
                self.paint_caption()?;
            }
        }
        Ok(())
    }
    pub(super) fn level(&mut self, l: f32) {
        if let Some(a) = &mut self.caption {
            a.level = l
        }
    }
}
