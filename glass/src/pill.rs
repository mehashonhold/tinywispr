//! The highlight behind or over an option. Windows moves it, so it stays smooth while the app does nothing.
use crate::draw::*;
use windows::{Foundation::TimeSpan, UI::Composition::*, core::*};

pub fn ms(n: i64) -> TimeSpan {
    TimeSpan {
        Duration: n * 10000,
    }
}
/// The motion of the whole app: quick at first, then a long soft stop.
pub fn ease(c: &Compositor) -> Result<CubicBezierEasingFunction> {
    c.CreateCubicBezierEasingFunction(v(0.32, 0.72), v(0., 1.))
}
pub fn fade(c: &Compositor, visual: &Visual, to: f32, time: i64, delay: i64) -> Result<()> {
    let a = c.CreateScalarKeyFrameAnimation()?;
    a.InsertKeyFrame(1., to)?;
    a.SetDuration(ms(time))?;
    if delay > 0 {
        a.SetDelayTime(ms(delay))?;
    }
    visual.StartAnimation(h!("Opacity"), &a)
}
/// Animate or set the place and size of a rounded shape.
pub fn shape(
    c: &Compositor,
    geo: &CompositionRoundedRectangleGeometry,
    r: Rect,
    s: f32,
    time: Option<i64>,
) -> Result<()> {
    let (offset, size) = (v(r.0 * s, r.1 * s), v(r.2 * s, r.3 * s));
    let Some(time) = time else {
        geo.StopAnimation(h!("Offset"))?;
        geo.StopAnimation(h!("Size"))?;
        geo.SetOffset(offset)?;
        return geo.SetSize(size);
    };
    let ease = ease(c)?;
    for (what, to) in [(h!("Offset"), offset), (h!("Size"), size)] {
        let a = c.CreateVector2KeyFrameAnimation()?;
        a.InsertKeyFrameWithEasingFunction(1., to, &ease)?;
        a.SetDuration(ms(time))?;
        geo.StartAnimation(what, &a)?;
    }
    Ok(())
}
#[derive(Clone, Copy, PartialEq)]
pub struct Spot {
    pub r: Rect,
    pub color: u32,
    pub radius: f32,
}
pub struct Pill {
    pub visual: ShapeVisual,
    geo: CompositionRoundedRectangleGeometry,
    fill: CompositionColorBrush,
    now: Option<Spot>,
}
impl Pill {
    /// `edge` is the colour of the thin line of light around it.
    pub fn new(c: &Compositor, size: Rect, s: f32, edge: u32) -> Result<Self> {
        let visual = c.CreateShapeVisual()?;
        visual.SetSize(v(size.2 * s, size.3 * s))?;
        visual.SetOpacity(0.)?;
        let geo = c.CreateRoundedRectangleGeometry()?;
        let fill = c.CreateColorBrushWithColor(color(0))?;
        let shape = c.CreateSpriteShapeWithGeometry(&geo)?;
        shape.SetFillBrush(&fill)?;
        shape.SetStrokeBrush(&c.CreateColorBrushWithColor(color(edge))?)?;
        shape.SetStrokeThickness(s)?;
        visual.Shapes()?.Append(&shape)?;
        Ok(Self {
            visual,
            geo,
            fill,
            now: None,
        })
    }
    /// `glide` is false when the option itself jumped, as in scrolling.
    pub fn go(
        &mut self,
        c: &Compositor,
        to: Option<Spot>,
        s: f32,
        animate: bool,
        glide: bool,
    ) -> Result<()> {
        if self.now == to {
            return Ok(());
        }
        let old = std::mem::replace(&mut self.now, to);
        let Some(spot) = to else {
            if animate {
                return fade(c, &self.visual.cast()?, 0., 180, 0);
            }
            self.visual.StopAnimation(h!("Opacity"))?;
            return self.visual.SetOpacity(0.);
        };
        self.geo
            .SetCornerRadius(v(spot.radius * s, spot.radius * s))?;
        // Far away it appears in its new place instead of flying across the panel.
        let near = old.is_some_and(|o| (o.r.1 - spot.r.1).abs() < 100.);
        if !animate {
            shape(c, &self.geo, spot.r, s, None)?;
            self.fill.StopAnimation(h!("Color"))?;
            self.fill.SetColor(color(spot.color))?;
            self.visual.StopAnimation(h!("Opacity"))?;
            return self.visual.SetOpacity(1.);
        }
        if near && glide {
            // A press is quick, the way back and the way to another option are soft.
            let same = old.is_some_and(|o| o.r.inset(3.).overlaps(spot.r.inset(3.)));
            let time = if same { 170 } else { 260 };
            shape(c, &self.geo, spot.r, s, Some(time))?;
            let a = c.CreateColorKeyFrameAnimation()?;
            a.InsertKeyFrame(1., color(spot.color))?;
            a.SetDuration(ms(120))?;
            self.fill.StartAnimation(h!("Color"), &a)?;
        } else {
            self.fill.StopAnimation(h!("Color"))?;
            self.fill.SetColor(color(spot.color))?;
            let from = if glide { spot.r.inset(2.5) } else { spot.r };
            shape(c, &self.geo, from, s, None)?;
            if glide {
                self.visual.StopAnimation(h!("Opacity"))?;
                self.visual.SetOpacity(0.)?;
                shape(c, &self.geo, spot.r, s, Some(260))?;
            }
        }
        fade(c, &self.visual.cast()?, 1., 120, 0)
    }
}
