use crate::font::Fonts;
use std::rc::Rc;
use windows::{
    Foundation::Size,
    Graphics::DirectX::*,
    UI::{Color, Composition::*},
    Win32::{
        Foundation::*,
        Graphics::{
            Direct2D::{Common::*, *},
            Direct3D::*,
            Direct3D11::*,
            DirectWrite::*,
            Dxgi::*,
        },
        System::WinRT::Composition::*,
    },
    core::*,
};
use windows_numerics::{Matrix3x2, Vector2, Vector3};
pub const W: f32 = 364.;
pub const H: f32 = 452.;
pub const SMALL: f32 = 166.;
pub const WHITE: u32 = 0xffeaeaea;
pub const LAV: u32 = 0xff73628a;
pub fn v(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}
pub fn xyz(x: f32, y: f32) -> Vector3 {
    Vector3 { X: x, Y: y, Z: 0. }
}
pub fn color(n: u32) -> Color {
    let [a, r, g, b] = n.to_be_bytes();
    Color {
        A: a,
        R: r,
        G: g,
        B: b,
    }
}
pub fn alpha(n: u32, a: u8) -> u32 {
    n & 0xffffff | (a as u32) << 24
}
pub fn rgba(n: u32) -> D2D1_COLOR_F {
    let [a, r, g, b] = n.to_be_bytes().map(|c| c as f32 / 255.);
    D2D1_COLOR_F { a, r, g, b }
}
#[derive(Copy, Clone, PartialEq)]
pub struct Palette {
    pub light: bool,
    pub ink: u32,
    pub muted: u32,
    pub key: u32,
    pub front: u32,
    pub back: u32,
    pub line: u32,
    pub hover: u32,
    pub error: u32,
    pub tint: u32,
}
impl Palette {
    pub fn new(light: bool) -> Self {
        if light {
            Self {
                light,
                ink: 0xff0b1a22,
                muted: 0xff182438,
                key: 0x8cffffff,
                front: 0xff313d5a,
                back: 0xd98f83c4,
                line: 0x26313d5a,
                hover: 0x50ffffff,
                error: 0xff7a1226,
                tint: 0xccdedaf5,
            }
        } else {
            Self {
                light,
                ink: 0xffffffff,
                muted: 0xf7f4f4f4,
                key: 0xcc313d5a,
                front: 0xffcbc5ea,
                back: 0xd96f7fae,
                line: 0x20ffffff,
                hover: 0x14ffffff,
                error: 0xffffb3b3,
                tint: 0xcc0e2530,
            }
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Rect(pub f32, pub f32, pub f32, pub f32);
impl Rect {
    pub fn inside(self, x: f32, y: f32) -> bool {
        x >= self.0 && x < self.0 + self.2 && y >= self.1 && y < self.1 + self.3
    }
    pub fn inset(self, d: f32) -> Self {
        Self(self.0 + d, self.1 + d, self.2 - 2. * d, self.3 - 2. * d)
    }
    pub fn overlaps(self, o: Self) -> bool {
        self.0 < o.0 + o.2 && o.0 < self.0 + self.2 && self.1 < o.1 + o.3 && o.1 < self.1 + self.3
    }
    pub fn moved(self, x: f32, y: f32) -> Self {
        Self(self.0 + x, self.1 + y, self.2, self.3)
    }
    pub fn d2(self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.0,
            top: self.1,
            right: self.0 + self.2,
            bottom: self.1 + self.3,
        }
    }
    fn rounded(self, r: f32) -> D2D1_ROUNDED_RECT {
        D2D1_ROUNDED_RECT {
            rect: self.d2(),
            radiusX: r,
            radiusY: r,
        }
    }
}
pub struct Graphics {
    pub c: Compositor,
    pub dw: Rc<Fonts>,
    gd: CompositionGraphicsDevice,
}
impl Graphics {
    pub fn new() -> Result<Self> {
        unsafe {
            let c = Compositor::new()?;
            let mut d3d = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_SINGLETHREADED,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                None,
            )?;
            let f: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dd = f.CreateDevice(&d3d.ok_or_else(Error::empty)?.cast::<IDXGIDevice>()?)?;
            let gd = c.cast::<ICompositorInterop>()?.CreateGraphicsDevice(&dd)?;
            Ok(Self {
                c,
                gd,
                dw: Rc::new(Fonts::new()?),
            })
        }
    }
    pub fn target(&self, h: HWND, root: &ContainerVisual) -> Result<Desktop::DesktopWindowTarget> {
        unsafe {
            let t = self
                .c
                .cast::<ICompositorDesktopInterop>()?
                .CreateDesktopWindowTarget(h, false)?;
            t.SetRoot(root)?;
            Ok(t)
        }
    }
    pub fn layer(&self, parent: &ContainerVisual, w: f32, h: f32, s: f32) -> Result<Layer> {
        let size = Size {
            Width: (w * s).round(),
            Height: (h * s).round(),
        };
        let surf = self.gd.CreateDrawingSurface(
            size,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )?;
        let visual = self.c.CreateSpriteVisual()?;
        visual.SetSize(v(size.Width, size.Height))?;
        visual.SetBrush(&self.c.CreateSurfaceBrushWithSurface(&surf)?)?;
        parent.Children()?.InsertAtTop(&visual)?;
        Ok(Layer {
            visual,
            surface: surf.cast()?,
            scale: s,
            dw: self.dw.clone(),
        })
    }
}
pub struct Layer {
    pub visual: SpriteVisual,
    surface: ICompositionDrawingSurfaceInterop,
    pub scale: f32,
    dw: Rc<Fonts>,
}
impl Layer {
    pub fn draw(&self, f: impl FnOnce(&Canvas) -> Result<()>) -> Result<()> {
        unsafe {
            let mut o = POINT::default();
            let dc: ID2D1DeviceContext = self.surface.BeginDraw(None, &mut o)?;
            let s = self.scale;
            dc.SetDpi(96., 96.);
            dc.Clear(None);
            dc.SetTransform(&Matrix3x2 {
                M11: s,
                M12: 0.,
                M21: 0.,
                M22: s,
                M31: o.x as f32,
                M32: o.y as f32,
            });
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let result = dc
                .CreateSolidColorBrush(&rgba(WHITE), None)
                .and_then(|brush| {
                    f(&Canvas {
                        dc,
                        brush,
                        dw: &self.dw,
                    })
                });
            self.surface.EndDraw()?;
            result
        }
    }
}
pub struct Canvas<'a> {
    pub dc: ID2D1DeviceContext,
    brush: ID2D1SolidColorBrush,
    pub dw: &'a Fonts,
}
pub fn rtl(t: &str) -> bool {
    t.chars()
        .find(|c| c.is_alphabetic())
        .is_some_and(|c| matches!(c as u32,0x590..=0x8ff|0xfb1d..=0xfdff|0xfe70..=0xfefc))
}
pub fn layout(
    dw: &Fonts,
    t: &str,
    sz: f32,
    bold: bool,
    w: f32,
    h: f32,
) -> Result<IDWriteTextLayout> {
    unsafe {
        let tf = dw.format(
            sz,
            if !bold {
                400
            } else if sz == 13. {
                500
            } else {
                600
            },
        )?;
        let dw = &dw.dw;
        tf.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        tf.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        if rtl(t) {
            tf.SetReadingDirection(DWRITE_READING_DIRECTION_RIGHT_TO_LEFT)?;
        }
        if w < 1000. {
            let sign = dw.CreateEllipsisTrimmingSign(&tf)?;
            tf.SetTrimming(
                &DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    ..Default::default()
                },
                &sign,
            )?;
        }
        dw.CreateTextLayout(&t.encode_utf16().collect::<Vec<_>>(), &tf, w, h)
    }
}
pub fn width(l: &IDWriteTextLayout) -> Result<f32> {
    unsafe {
        let mut m = DWRITE_TEXT_METRICS::default();
        l.GetMetrics(&mut m)?;
        Ok(m.widthIncludingTrailingWhitespace)
    }
}
#[derive(Clone, Copy, PartialEq)]
pub enum Align {
    Start,
    Center,
    End,
}
impl Canvas<'_> {
    pub fn brush(&self, c: u32) -> &ID2D1SolidColorBrush {
        unsafe {
            self.brush.SetColor(&rgba(c));
        }
        &self.brush
    }
    pub fn fill(&self, r: Rect, radius: f32, c: u32) {
        unsafe {
            self.dc
                .FillRoundedRectangle(&r.rounded(radius), self.brush(c))
        }
    }
    pub fn outline(&self, r: Rect, radius: f32, c: u32, w: f32) {
        unsafe {
            self.dc
                .DrawRoundedRectangle(&r.rounded(radius), self.brush(c), w, None)
        }
    }
    pub fn line(&self, p: Vector2, q: Vector2, c: u32, w: f32) {
        unsafe { self.dc.DrawLine(p, q, self.brush(c), w, None) }
    }
    pub fn clip(&self, r: Rect) {
        unsafe {
            self.dc
                .PushAxisAlignedClip(&r.d2(), D2D1_ANTIALIAS_MODE_ALIASED)
        }
    }
    pub fn pop(&self) {
        unsafe { self.dc.PopAxisAlignedClip() }
    }
    pub fn text(
        &self,
        r: Rect,
        t: &str,
        sz: f32,
        bold: bool,
        col: u32,
        align: Align,
    ) -> Result<()> {
        if t.is_empty() {
            return Ok(());
        }
        let l = layout(self.dw, t, sz, bold, r.2, r.3)?;
        unsafe {
            match align {
                Align::Center => l.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?,
                Align::End => l.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING)?,
                _ => {}
            }
            self.dc.DrawTextLayout(
                v(r.0, r.1),
                &l,
                self.brush(col),
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT | D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
        Ok(())
    }
    pub fn wave(&self, r: Rect, p: Palette, phase: f32, amp: f32) -> Result<()> {
        unsafe {
            let Rect(x, y, w, h) = r;
            let big = w > 100.;
            let rad = if big { 2.6 } else { 1.9 };
            let e = w - rad - 1.;
            let m = h / 2.;
            for (ph, k, col) in [(phase * 0.8 + 2., 0.6, p.back), (phase, 0.85, p.front)] {
                let path = self.dc.GetFactory()?.CreatePathGeometry()?;
                let sink = path.Open()?;
                let mut dx = 2.;
                while dx <= e - rad * 2. {
                    let t = dx / e;
                    let q = v(
                        x + dx,
                        y + m
                            + (t * if big { 14. } else { 13. } - ph).sin()
                                * (m - 2.)
                                * k
                                * (1. - t).powf(0.8)
                                * amp,
                    );
                    if dx == 2. {
                        sink.BeginFigure(q, D2D1_FIGURE_BEGIN_HOLLOW)
                    } else {
                        sink.AddLine(q)
                    }
                    dx += 1.5;
                }
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                sink.Close()?;
                self.dc.DrawGeometry(&path, self.brush(col), 2.2, None);
            }
            self.fill(
                Rect(x + e - rad, y + m - rad, 2. * rad, 2. * rad),
                rad,
                p.front,
            );
            Ok(())
        }
    }
    pub fn keys(&self, r: Rect, t: &str, p: Palette) -> Result<()> {
        let mut right = r.0 + r.2;
        for part in t.rsplit(" + ") {
            let w = (width(&layout(self.dw, part, 12., true, 2000., 20.)?)?.ceil() + 14.)
                .min(right - r.0);
            if w < 14. {
                break;
            }
            right -= w;
            let key = Rect(right, r.1 + (r.3 - 20.) / 2., w, 20.);
            self.fill(key, 6., p.key);
            self.text(key, part, 12., true, p.ink, Align::Center)?;
            right -= 4.;
        }
        Ok(())
    }
}
