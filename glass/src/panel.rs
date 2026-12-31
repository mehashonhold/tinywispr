use crate::{controls::*, draw::*, model::Page, tab};
use windows::{Foundation::TimeSpan, UI::Composition::*, Win32::Foundation::HWND, core::*};
pub const TAB: f32 = (W - 12.) / 3.;
pub fn top(page: Page) -> f32 {
    if page == Page::Home { H - SMALL } else { 0. }
}
pub struct Panel {
    rendered: Option<(Scene, Interaction)>,
    pub root: ContainerVisual,
    geo: CompositionRoundedRectangleGeometry,
    shine: SpriteVisual,
    tab: Layer,
    nav: Layer,
    current: Option<(Page, Layer)>,
    previous: Option<(Page, Layer)>,
    pub p: Palette,
    pub s: f32,
    pub solid: bool,
}
pub fn background(g: &Graphics, root: &ContainerVisual, tint: u32, solid: bool) -> Result<()> {
    let c = &g.c;
    let kids = root.Children()?;
    if !solid {
        let glass = c.CreateSpriteVisual()?;
        glass.SetSize(root.Size()?)?;
        glass.SetBrush(&c.CreateHostBackdropBrush()?)?;
        kids.InsertAtTop(&glass)?;
    }
    let t = c.CreateSpriteVisual()?;
    t.SetSize(root.Size()?)?;
    t.SetBrush(&c.CreateColorBrushWithColor(color(if solid {
        alpha(tint, 255)
    } else {
        tint
    }))?)?;
    kids.InsertAtTop(&t)
}
impl Panel {
    pub fn page(&self) -> Option<Page> {
        self.current.as_ref().map(|a| a.0)
    }
    pub fn new(g: &Graphics, p: Palette, s: f32, solid: bool) -> Result<Self> {
        let c = &g.c;
        let root = c.CreateContainerVisual()?;
        root.SetSize(v(W * s, H * s))?;
        let geo = c.CreateRoundedRectangleGeometry()?;
        geo.SetCornerRadius(v(18. * s, 18. * s))?;
        root.SetClip(&c.CreateGeometricClipWithGeometry(&geo)?)?;
        background(g, &root, p.tint, solid)?;
        let shine = c.CreateSpriteVisual()?;
        shine.SetSize(root.Size()?)?;
        let grad = c.CreateLinearGradientBrush()?;
        grad.SetStartPoint(v(0., 0.))?;
        grad.SetEndPoint(v(0.25, 1.))?;
        for (x, a) in if p.light {
            [(0., 128), (0.45, 26)]
        } else {
            [(0., 28), (0.4, 5)]
        } {
            grad.ColorStops()?.Append(
                &c.CreateColorGradientStopWithOffsetAndColor(x, color(alpha(0xffffff, a)))?,
            )?;
        }
        shine.SetBrush(&grad)?;
        root.Children()?.InsertAtTop(&shine)?;
        let edge = c.CreateShapeVisual()?;
        edge.SetSize(root.Size()?)?;
        let shape = c.CreateSpriteShapeWithGeometry(&geo)?;
        shape.SetStrokeThickness(2. * s)?;
        shape.SetStrokeBrush(&c.CreateColorBrushWithColor(color(if p.light {
            0x80ffffff
        } else {
            0x26ffffff
        }))?)?;
        edge.Shapes()?.Append(&shape)?;
        root.Children()?.InsertAtTop(&edge)?;
        let tab = g.layer(&root, TAB, 36., s)?;
        tab.draw(|d| {
            d.fill(Rect(0., 0., TAB, 36.), 12., LAV);
            Ok(())
        })?;
        let nav = g.layer(&root, W, 44., s)?;
        nav.visual.SetOffset(xyz(0., ((H - 44.) * s).round()))?;
        Ok(Self {
            rendered: None,
            root,
            geo,
            shine,
            tab,
            nav,
            current: None,
            previous: None,
            p,
            s,
            solid,
        })
    }
    pub fn update(
        &mut self,
        g: &Graphics,
        page: Page,
        animate: bool,
        scene: &Scene,
        input: Interaction,
    ) -> Result<()> {
        let old = self.current.as_ref().map(|x| x.0);
        if old != Some(page) {
            let s = self.s;
            let c = &g.c;
            let y = top(page) * s;
            let motion = old.is_some() && animate;
            let ease = c.CreateCubicBezierEasingFunction(v(0.32, 0.72), v(0., 1.))?;
            let size = v(W * s, H * s - y);
            let off = v(0., y);
            if motion {
                for (prop, to) in [("Size", size), ("Offset", off)] {
                    let a = c.CreateVector2KeyFrameAnimation()?;
                    a.InsertKeyFrameWithEasingFunction(1., to, &ease)?;
                    a.SetDuration(ms(520))?;
                    self.geo.StartAnimation(&prop.into(), &a)?;
                }
            } else {
                self.geo.SetSize(size)?;
                self.geo.SetOffset(off)?;
            }
            let move_to = |vis: &SpriteVisual, x: f32, y: f32, move_it: bool| -> Result<()> {
                let pos = xyz(x.round(), y.round());
                if !move_it {
                    return vis.SetOffset(pos);
                }
                let a = c.CreateVector3KeyFrameAnimation()?;
                a.InsertKeyFrameWithEasingFunction(1., pos, &ease)?;
                a.SetDuration(ms(520))?;
                vis.StartAnimation(&"Offset".into(), &a)
            };
            let fade = |vis: &SpriteVisual, on: bool, delay: bool| -> Result<()> {
                let end = if on { 1. } else { 0. };
                if !motion {
                    return vis.SetOpacity(end);
                }
                let a = c.CreateScalarKeyFrameAnimation()?;
                a.InsertKeyFrame(1., end)?;
                a.SetDuration(ms(if delay { 340 } else { 200 }))?;
                if delay {
                    a.SetDelayTime(ms(90))?;
                }
                vis.StartAnimation(&"Opacity".into(), &a)
            };
            move_to(&self.shine, 0., y, motion)?;
            if let Some(i) = tab(page) {
                move_to(
                    &self.tab.visual,
                    (6. + TAB * i as f32) * s,
                    (H - 42.) * s,
                    motion && old != Some(Page::Home),
                )?;
            }
            fade(&self.tab.visual, tab(page).is_some(), false)?;
            if self.previous.as_ref().is_some_and(|x| x.0 != page)
                && let Some((_, l)) = self.previous.take()
            {
                self.root.Children()?.Remove(&l.visual)?;
            }
            let layer = if let Some((_, l)) = self.previous.take() {
                l
            } else {
                let l = g.layer(&self.root, W, H - top(page) - 46., s)?;
                l.visual.SetOpacity(0.)?;
                l.visual.SetOffset(xyz(0., y + 14. * s))?;
                l
            };
            if let Some((prev, l)) = &self.current {
                fade(&l.visual, false, false)?;
                move_to(&l.visual, 0., (top(*prev) + 14.) * s, motion)?;
            }
            self.previous = self.current.take();
            move_to(&layer.visual, 0., y, motion)?;
            fade(&layer.visual, true, true)?;
            self.current = Some((page, layer));
        }
        for nav in [false, true] {
            let changed = old != Some(page)
                || self.rendered.as_ref().is_none_or(|(prior, previous)| {
                    let include = |w: &&Widget| matches!(w.kind, Kind::Tab(_)) == nav;
                    let relevant =
                        |a: Option<Action>| a.filter(|a| matches!(a, Action::Tab(_)) == nav);
                    (!nav && (scene.scroll != prior.scroll || scene.max != prior.max))
                        || relevant(input.hover) != relevant(previous.hover)
                        || relevant(input.pressed) != relevant(previous.pressed)
                        || relevant(input.focus) != relevant(previous.focus)
                        || !scene
                            .items
                            .iter()
                            .filter(include)
                            .eq(prior.items.iter().filter(include))
                });
            if changed && let Some((_, layer)) = &self.current {
                let layer = if nav { &self.nav } else { layer };
                layer.draw(|d| scene.paint(d, self.p, input, nav))?;
            }
        }
        self.rendered = Some((scene.clone(), input));
        Ok(())
    }
}
fn ms(n: i64) -> TimeSpan {
    TimeSpan {
        Duration: n * 10000,
    }
}
pub fn backdrop(h: HWND) -> bool {
    unsafe {
        use windows::Win32::{Graphics::Dwm::*, System::LibraryLoader::*};
        let on = BOOL(1);
        if DwmSetWindowAttribute(h, DWMWA_USE_HOSTBACKDROPBRUSH, &on as *const _ as _, 4).is_ok() {
            return true;
        }
        #[repr(C)]
        struct Accent(u32, u32, u32, u32);
        #[repr(C)]
        struct Data(u32, *mut Accent, usize);
        let Ok(m) = GetModuleHandleA(s!("user32.dll")) else {
            return false;
        };
        let Some(f) = GetProcAddress(m, s!("SetWindowCompositionAttribute")) else {
            return false;
        };
        let f: unsafe extern "system" fn(HWND, *mut Data) -> BOOL = std::mem::transmute(f);
        f(h, &mut Data(0x13, &mut Accent(5, 0, 0, 0), 16)).as_bool()
    }
}
