use crate::{controls::*, draw::*, model::Page, pill::*, tab};
use std::time::Instant;
use windows::{UI::Composition::*, Win32::Foundation::HWND, core::*};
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
    focus: Pill,
    hover: Pill,
    menu: Option<Menu>,
    /// A list on its way out.
    closing: Option<ContainerVisual>,
    /// Switches on their way: which one, to what, since when.
    flips: Vec<(Action, bool, Instant)>,
    pub p: Palette,
    pub s: f32,
    pub solid: bool,
}
const FLIP: f32 = 0.24;
/// As long as the panel takes to grow.
const GROW: i64 = 520;
/// The height of the row a list grows out of.
const ROW: f32 = 34.;
/// An open drop-down list.
struct Menu {
    root: ContainerVisual,
    geo: CompositionRoundedRectangleGeometry,
    layer: Layer,
    pill: Pill,
    r: Rect,
    up: bool,
}
impl Menu {
    fn new(g: &Graphics, p: Palette, s: f32, y: f32, r: Rect, up: bool) -> Result<Self> {
        let c = &g.c;
        let root = c.CreateContainerVisual()?;
        root.SetSize(v(r.2 * s, r.3 * s))?;
        root.SetOffset(xyz((r.0 * s).round(), ((y + r.1) * s).round()))?;
        let geo = c.CreateRoundedRectangleGeometry()?;
        geo.SetCornerRadius(v(13. * s, 13. * s))?;
        root.SetClip(&c.CreateGeometricClipWithGeometry(&geo)?)?;
        let ground = c.CreateShapeVisual()?;
        ground.SetSize(root.Size()?)?;
        let shape = c.CreateSpriteShapeWithGeometry(&geo)?;
        let (fill, edge) = if p.light {
            (0xfff5f3fc, 0xffffffff)
        } else {
            (0xff26414f, 0x40ffffff)
        };
        shape.SetFillBrush(&c.CreateColorBrushWithColor(color(fill))?)?;
        shape.SetStrokeBrush(&c.CreateColorBrushWithColor(color(edge))?)?;
        shape.SetStrokeThickness(2. * s)?;
        ground.Shapes()?.Append(&shape)?;
        let kids = root.Children()?;
        kids.InsertAtTop(&ground)?;
        let pill = Pill::new(c, r, s, 0x30ffffff)?;
        kids.InsertAtTop(&pill.visual)?;
        let layer = g.layer(&root, r.2, r.3, s)?;
        Ok(Self {
            root,
            geo,
            layer,
            pill,
            r,
            up,
        })
    }
    fn folded(&self) -> Rect {
        let y = if self.up { self.r.3 - ROW } else { 0. };
        Rect(0., y, self.r.2, ROW)
    }
    fn open(&self, c: &Compositor, s: f32, animate: bool) -> Result<()> {
        let full = Rect(0., 0., self.r.2, self.r.3);
        if !animate {
            return shape(c, &self.geo, full, s, None);
        }
        shape(c, &self.geo, self.folded(), s, None)?;
        shape(c, &self.geo, full, s, Some(GROW))?;
        self.root.SetOpacity(0.)?;
        fade(c, &self.root.cast()?, 1., 140, 0)?;
        let text = &self.layer.visual;
        text.SetOpacity(0.)?;
        fade(c, &text.cast()?, 1., 300, 70)?;
        text.SetOffset(xyz(0., if self.up { 12. } else { -12. } * s))?;
        let a = c.CreateVector3KeyFrameAnimation()?;
        a.InsertKeyFrameWithEasingFunction(1., xyz(0., 0.), &ease(c)?)?;
        a.SetDuration(ms(GROW))?;
        text.StartAnimation(h!("Offset"), &a)
    }
    fn close(&self, c: &Compositor, s: f32) -> Result<()> {
        shape(c, &self.geo, self.folded(), s, Some(320))?;
        fade(c, &self.layer.visual.cast()?, 0., 110, 0)?;
        fade(c, &self.root.cast()?, 0., 170, 60)
    }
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
        let focus = Pill::new(c, Rect(0., 0., W, H), s, 0x30ffffff)?;
        root.Children()?.InsertAtTop(&focus.visual)?;
        let hover = Pill::new(c, Rect(0., 0., W, H), s, 0)?;
        let tab = g.layer(&root, TAB, 36., s)?;
        tab.draw(|d| {
            d.fill(Rect(0., 0., TAB, 36.), 12., LAV);
            Ok(())
        })?;
        let nav = g.layer(&root, W, 44., s)?;
        nav.visual.SetOffset(xyz(0., ((H - 44.) * s).round()))?;
        root.Children()?.InsertAtTop(&hover.visual)?;
        Ok(Self {
            rendered: None,
            root,
            geo,
            shine,
            tab,
            nav,
            current: None,
            previous: None,
            focus,
            hover,
            menu: None,
            closing: None,
            flips: Vec::new(),
            p,
            s,
            solid,
        })
    }
    /// Something drawn by the app itself, not by Windows, is still moving.
    pub fn moving(&self) -> bool {
        !self.flips.is_empty()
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
            let ease = ease(c)?;
            let size = v(W * s, H * s - y);
            let off = v(0., y);
            if motion {
                for (prop, to) in [("Size", size), ("Offset", off)] {
                    let a = c.CreateVector2KeyFrameAnimation()?;
                    a.InsertKeyFrameWithEasingFunction(1., to, &ease)?;
                    a.SetDuration(ms(GROW))?;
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
                a.SetDuration(ms(GROW))?;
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
                let kids = self.root.Children()?;
                kids.Remove(&l.visual)?;
                kids.InsertBelow(&l.visual, &self.hover.visual)?;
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
        let (c, s) = (&g.c, self.s);
        let turned = old != Some(page);
        self.flip(scene, animate && !turned);
        let moved: Vec<(Action, f32)> = self
            .flips
            .iter()
            .map(|&(a, on, since)| {
                let t = 1. - (since.elapsed().as_secs_f32() / FLIP).min(1.);
                let f = 1. - t * t * t;
                (a, if on { f } else { 1. - f })
            })
            .collect();
        let opened = self.list(g, scene, top(page), animate && !turned)?;
        for part in [Part::Page, Part::Nav, Part::Menu] {
            let changed = turned
                || part == Part::Menu && opened
                || part == Part::Page && !moved.is_empty()
                || self.rendered.as_ref().is_none_or(|(prior, previous)| {
                    let relevant = |a: Option<Action>| {
                        a.filter(|a| matches!(a, Action::Tab(_)) == (part == Part::Nav))
                    };
                    (part == Part::Page && (scene.scroll != prior.scroll || scene.max != prior.max))
                        || relevant(input.hover) != relevant(previous.hover)
                        || relevant(input.focus) != relevant(previous.focus)
                        || !scene.part(part).eq(prior.part(part))
                });
            let layer = match part {
                Part::Page => self.current.as_ref().map(|x| &x.1),
                Part::Nav => Some(&self.nav),
                Part::Menu => self.menu.as_ref().map(|m| &m.layer),
            };
            if changed && let Some(layer) = layer {
                layer.draw(|d| scene.paint(d, self.p, input, part, &moved))?;
            }
        }
        self.flips.retain(|x| x.2.elapsed().as_secs_f32() < FLIP);
        // An option that jumped takes its highlight along at once.
        let glide = !turned
            && self
                .rendered
                .as_ref()
                .is_some_and(|(prior, _)| prior.scroll == scene.scroll);
        let y = top(page);
        let place = |spot: Spot| Spot {
            r: spot.r.moved(0., y),
            ..spot
        };
        let focus = scene.focused(input, self.p);
        self.focus.go(
            c,
            focus.filter(|f| !f.1).map(|f| place(f.0)),
            s,
            animate,
            glide,
        )?;
        if let Some(m) = &mut self.menu {
            let spot = focus.filter(|f| f.1).map(|f| Spot {
                r: f.0.r.moved(-m.r.0, -m.r.1),
                ..f.0
            });
            m.pill.go(c, spot, s, animate && !opened, true)?;
            if opened && animate && spot.is_some() {
                // Together with the words.
                m.pill.visual.SetOpacity(0.)?;
                fade(c, &m.pill.visual.cast()?, 1., 300, 70)?;
            }
        }
        self.hover.go(
            c,
            scene.hovered(input, self.p).map(place),
            s,
            animate,
            glide,
        )?;
        self.rendered = Some((scene.clone(), input));
        Ok(())
    }
    /// Notice switches that changed since the last picture.
    fn flip(&mut self, scene: &Scene, animate: bool) {
        let Some((prior, _)) = self.rendered.as_ref().filter(|_| animate) else {
            return self.flips.clear();
        };
        for w in &scene.items {
            if let (Kind::Switch(on), Some(a)) = (w.kind, w.action)
                && prior
                    .items
                    .iter()
                    .any(|x| x.action == w.action && x.kind == Kind::Switch(!on))
            {
                self.flips.retain(|x| x.0 != a);
                self.flips.push((a, on, Instant::now()));
            }
        }
    }
    /// Open, keep or close the drop-down list. Returns whether it is new.
    fn list(&mut self, g: &Graphics, scene: &Scene, y: f32, animate: bool) -> Result<bool> {
        let wanted = scene.list();
        if self.menu.as_ref().map(|m| m.r) == wanted {
            return Ok(false);
        }
        let kids = self.root.Children()?;
        if let Some(gone) = self.closing.take() {
            kids.Remove(&gone)?;
        }
        if let Some(m) = self.menu.take() {
            if animate {
                m.close(&g.c, self.s)?;
                self.closing = Some(m.root);
            } else {
                kids.Remove(&m.root)?;
            }
        }
        let Some(r) = wanted else { return Ok(false) };
        let m = Menu::new(g, self.p, self.s, y, r, scene.up)?;
        kids.InsertBelow(&m.root, &self.hover.visual)?;
        m.open(&g.c, self.s, animate)?;
        self.menu = Some(m);
        Ok(true)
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
