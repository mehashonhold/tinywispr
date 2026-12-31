use crate::{draw::*, model::Page, panel::*, pill::Spot, tab};
use windows::core::Result;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Search,
    Find,
    Written,
    Heard,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    Mode,
    Mic,
    Preview,
    Sounds,
    Restore,
    Autostart,
    Theme,
    Keep,
    Days,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Go(Page),
    Tab(Page),
    Copy(u64),
    Retry(u64),
    Delete(u64),
    Clear,
    Yes,
    No,
    Edit(Field),
    Add,
    Save,
    Cancel,
    RemoveName(usize),
    RemoveFix(usize),
    ChangeName(usize),
    ChangeFix(usize),
    Capture,
    Reset,
    Set(Setting),
    Choose(Setting, usize),
    Language(usize),
    Get(usize),
    Stop(usize),
    Remove(usize),
}
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Kind {
    Dropdown,
    Section,
    Title,
    Text,
    Note,
    Error,
    Button,
    Link,
    Delete,
    Edit,
    Switch(bool),
    Value,
    Keys,
    Entry,
    Rule,
    Bar(f32),
    Tab(bool),
    Wave,
}
#[derive(Clone, PartialEq)]
pub struct Widget {
    pub r: Rect,
    pub name: String,
    pub value: String,
    pub kind: Kind,
    pub action: Option<Action>,
    pub disabled: bool,
    pub list: bool,
}
#[derive(Default, PartialEq, Clone)]
pub struct Scene {
    pub items: Vec<Widget>,
    pub start: f32,
    pub end: f32,
    pub max: f32,
    pub scroll: f32,
    /// Where the items of an open drop-down list start; 0 without one. It opens upwards if `up`.
    pub menu: usize,
    pub up: bool,
}
/// The scene is drawn in three pictures, which move separately.
#[derive(PartialEq, Clone, Copy)]
pub enum Part {
    Page,
    Nav,
    Menu,
}
/// How far a switch has moved, from 0 (off) to 1 (on), while it is on its way.
pub type Flips = [(Action, f32)];
#[derive(Default, PartialEq, Clone, Copy)]
pub struct Interaction {
    pub hover: Option<Action>,
    pub pressed: Option<Action>,
    pub focus: Option<Action>,
}
impl Scene {
    pub fn put(
        &mut self,
        r: Rect,
        kind: Kind,
        name: impl Into<String>,
        value: impl Into<String>,
        action: Option<Action>,
    ) -> &mut Widget {
        self.items.push(Widget {
            r,
            name: name.into(),
            value: value.into(),
            kind,
            action,
            disabled: false,
            list: self.start > 0. && self.end == 0.,
        });
        let i = self.items.len() - 1;
        &mut self.items[i]
    }
    pub fn text(&mut self, r: Rect, k: Kind, t: impl Into<String>) {
        self.put(r, k, t, "", None);
    }
    pub fn button(&mut self, r: Rect, k: Kind, t: impl Into<String>, a: Action) -> &mut Widget {
        self.put(r, k, t, "", Some(a))
    }
    pub fn rows(
        &mut self,
        start: f32,
        end: f32,
        n: usize,
        height: f32,
        scroll: f32,
    ) -> impl Iterator<Item = (usize, f32)> + use<> {
        self.start = start;
        self.max = (n as f32 * height - (end - start)).max(0.);
        self.scroll = scroll.clamp(0., self.max);
        let first = (self.scroll / height) as usize;
        let last = ((self.scroll + end - start) / height).ceil() as usize;
        let y = start - self.scroll;
        (first..last.min(n)).map(move |i| (i, y + i as f32 * height))
    }
    pub fn finish(&mut self, end: f32) {
        self.end = end;
    }
    pub fn rule(&mut self, y: f32) {
        self.text(Rect(16., y, 332., 1.), Kind::Rule, "")
    }
    pub fn nav(&mut self, page: Page) {
        for (i, (to, name)) in [
            (Page::History, "History"),
            (Page::Words, "Words"),
            (Page::Settings, "Settings"),
        ]
        .into_iter()
        .enumerate()
        {
            self.button(
                Rect(6. + TAB * i as f32, H - top(page) - 42., TAB, 36.),
                Kind::Tab(tab(page) == Some(i)),
                name,
                Action::Tab(to),
            );
        }
    }
    pub fn hit(&self, x: f32, y: f32) -> Option<Action> {
        self.items
            .iter()
            .rev()
            .find(|w| {
                !w.disabled
                    && w.action.is_some()
                    && w.r.inside(x, y)
                    && (!w.list || y >= self.start && y < self.end)
            })
            .and_then(|w| w.action)
    }
    pub fn thumb(&self) -> Rect {
        let h = self.end - self.start;
        let size = (h * h / (h + self.max).max(1.)).max(22.);
        Rect(
            356.,
            self.start + (h - size) * self.scroll / self.max.max(1.),
            3.,
            size,
        )
    }
    pub fn part(&self, part: Part) -> impl Iterator<Item = &Widget> {
        self.items
            .iter()
            .enumerate()
            .filter(move |(i, w)| {
                part == if matches!(w.kind, Kind::Tab(_)) {
                    Part::Nav
                } else if self.menu > 0 && *i >= self.menu {
                    Part::Menu
                } else {
                    Part::Page
                }
            })
            .map(|(_, w)| w)
    }
    /// The open drop-down list.
    pub fn list(&self) -> Option<Rect> {
        self.part(Part::Menu).next().map(|w| w.r)
    }
    pub fn paint(
        &self,
        d: &Canvas,
        p: Palette,
        i: Interaction,
        part: Part,
        flips: &Flips,
    ) -> Result<()> {
        let at = self.list().filter(|_| part == Part::Menu);
        for w in self.part(part) {
            if let Some(at) = at {
                // The list is a picture of its own, with its own corner; its ground is drawn by Windows.
                if w.kind != Kind::Dropdown {
                    let mut w = w.clone();
                    w.r = w.r.moved(-at.0, -at.1);
                    w.paint(d, p, i, flips)?;
                }
                continue;
            }
            if w.list {
                d.clip(Rect(0., self.start, W, self.end - self.start))
            }
            let result = w.paint(d, p, i, flips);
            if w.list {
                d.pop()
            }
            result?;
        }
        if part == Part::Page && self.max > 0. {
            d.fill(self.thumb(), 1.5, alpha(p.ink, 95))
        }
        Ok(())
    }
    /// The part of an option that shows inside its scrolling list.
    fn seen(&self, w: &Widget, r: Rect) -> Option<Rect> {
        if !w.list {
            return Some(r);
        }
        let (from, to) = (r.1.max(self.start), (r.1 + r.3).min(self.end));
        (to - from > 4.).then_some(Rect(r.0, from, r.2, to - from))
    }
    fn target(&self, a: Option<Action>) -> Option<&Widget> {
        a?;
        self.items
            .iter()
            .rev()
            .find(|w| w.action == a && !w.disabled)
    }
    /// The highlight under the pointer. It lies over the option.
    pub fn hovered(&self, i: Interaction, p: Palette) -> Option<Spot> {
        let w = self.target(i.hover)?;
        if matches!(w.kind, Kind::Dropdown | Kind::Tab(true)) {
            return None;
        }
        let down = i.pressed == i.hover;
        let r = self.seen(w, w.highlight())?;
        Some(Spot {
            r: if down { r.inset(1.8) } else { r },
            color: match (p.light, down) {
                (false, false) => 0x1cffffff,
                (false, true) => 0x3affffff,
                (true, false) => 0x1a313d5a,
                (true, true) => 0x38313d5a,
            },
            radius: w.radius(),
        })
    }
    /// The highlight of the chosen option, and whether it is in the drop-down list. It lies under the option.
    pub fn focused(&self, i: Interaction, p: Palette) -> Option<(Spot, bool)> {
        let w = self.target(i.focus)?;
        let r = self.seen(w, w.highlight())?;
        let (r, color) = match w.kind {
            Kind::Edit | Kind::Dropdown => return None,
            // These are filled themselves: a strong rim around them.
            Kind::Button | Kind::Tab(true) => (r.inset(-2.5), p.front),
            Kind::Tab(false) => (r, alpha(LAV, 130)),
            _ => (r, LAV),
        };
        let listed = self.part(Part::Menu).any(|x| x.action == i.focus);
        Some((
            Spot {
                r,
                color,
                radius: w.radius() + if color == p.front { 2.5 } else { 0. },
            },
            listed,
        ))
    }
}
impl Widget {
    fn radius(&self) -> f32 {
        if matches!(self.kind, Kind::Tab(_)) {
            12.
        } else if matches!(self.kind, Kind::Button | Kind::Edit) {
            7.
        } else {
            9.
        }
    }
    fn highlight(&self) -> Rect {
        use Kind::*;
        let r = self.r;
        if matches!(self.kind, Entry | Keys | Value | Switch(_) | Text) {
            Rect(r.0 - 7., r.1 + 1., r.2 + 14., r.3 - 2.)
        } else {
            r
        }
    }
    fn paint(&self, d: &Canvas, p: Palette, i: Interaction, flips: &Flips) -> Result<()> {
        use Align::*;
        use Kind::*;
        let mut r = self.r;
        let a = self.action;
        if matches!(self.kind, Tab(_)) {
            r.1 = 2.;
        }
        let on = matches!(self.kind, Tab(true));
        let hot = self.kind != Dropdown && a.is_some() && a == i.hover && !self.disabled;
        // White on the lavender of the chosen option, in both themes.
        let chosen = a.is_some() && a == i.focus && !matches!(self.kind, Button | Edit | Tab(_));
        let p = if chosen {
            Palette {
                ink: WHITE,
                muted: 0xffe4dff2,
                error: WHITE,
                ..p
            }
        } else {
            p
        };
        let t = &self.name;
        let val = &self.value;
        let c = if self.disabled {
            alpha(p.ink, 110)
        } else {
            p.ink
        };
        if self.kind == Button {
            d.fill(r, 7., if self.disabled { alpha(LAV, 110) } else { LAV })
        }
        match self.kind {
            Dropdown => {}
            Wave => d.wave(r, p, 1.4, 1.)?,
            Section => d.text(r, t, 13., true, c, Start)?,
            Title => d.text(r, t, 18., true, c, Start)?,
            Text => d.text(r, t, 14., false, c, Start)?,
            Note | Error => d.text(
                r,
                t,
                12.,
                false,
                if self.kind == Error { p.error } else { p.muted },
                Start,
            )?,
            Button | Link | Tab(_) => d.text(
                r,
                t,
                if matches!(self.kind, Tab(_)) {
                    13.
                } else {
                    12.
                },
                true,
                if on || self.kind == Button {
                    WHITE
                } else if matches!(a, Some(Action::Yes | Action::Remove(_))) {
                    p.error
                } else {
                    c
                },
                Center,
            )?,
            Keys => {
                if !t.is_empty() {
                    d.text(Rect(r.0, r.1, 80., r.3), t, 14., false, c, Start)?
                }
                d.keys(r, val, p)?
            }
            Value | Switch(_) => {
                let sw = matches!(self.kind, Switch(_));
                let reserve = if sw { 46. } else { 166. };
                d.text(Rect(r.0, r.1, r.2 - reserve, r.3), t, 14., false, c, Start)?;
                if let Switch(on) = self.kind {
                    let x = r.0 + r.2 - 34.;
                    let y = r.1 + (r.3 - 20.) / 2.;
                    let track = Rect(x, y, 34., 20.);
                    let f = flips
                        .iter()
                        .find(|x| Some(x.0) == a)
                        .map_or(if on { 1. } else { 0. }, |x| x.1);
                    let part = |n: u32, f: f32| alpha(n, ((n >> 24) as f32 * f) as u8);
                    d.fill(track, 10., part(if chosen { 0x70ffffff } else { LAV }, f));
                    d.outline(track.inset(0.5), 10., part(p.muted, 1. - f), 1.);
                    // The knob stretches a little on its way.
                    let wide = 14. + 5. * (f * (1. - f) * 4.);
                    let knob = Rect(x + 3. + (14. - (wide - 14.)) * f, y + 3., wide, 14.);
                    d.fill(knob, 7., part(c, 1. - f));
                    d.fill(knob, 7., part(WHITE, f));
                } else {
                    d.text(
                        Rect(r.0 + r.2 - 164., r.1, 164., r.3),
                        val,
                        12.,
                        false,
                        p.muted,
                        End,
                    )?
                }
            }
            Entry => {
                d.text(Rect(r.0, r.1 + 5., r.2, 21.), t, 14., false, c, Start)?;
                d.text(
                    Rect(r.0, r.1 + 26., r.2, 18.),
                    val,
                    12.,
                    false,
                    p.muted,
                    Start,
                )?;
            }
            Delete => {
                let (x, y) = (r.0 + r.2 / 2., r.1 + r.3 / 2.);
                for a in [-4., 4.] {
                    d.line(
                        v(x - 4., y - a),
                        v(x + 4., y + a),
                        if hot { p.error } else { p.muted },
                        1.4,
                    );
                }
            }
            Rule => d.fill(r, 0., p.line),
            Bar(f) => {
                d.fill(r, 2., p.line);
                d.fill(Rect(r.0, r.1, r.2 * f, r.3), 2., p.front)
            }
            Edit => {
                d.fill(r, 7., p.hover);
                d.outline(r.inset(0.5), 7., p.line, 1.);
                d.text(
                    Rect(r.0 + 9., r.1, r.2 - 18., r.3),
                    if val.is_empty() { t } else { val },
                    13.,
                    false,
                    if val.is_empty() { p.muted } else { c },
                    Start,
                )?;
            }
        }
        if self.kind == Edit && a.is_some() && a == i.focus {
            d.outline(r.inset(1.), 7., p.front, 2.)
        }
        Ok(())
    }
}
