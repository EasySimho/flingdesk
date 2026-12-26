//! Screen geometry, the same on both systems (origin at the top left).
use crate::proto::Frame;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    pub fn opposite(self) -> Side {
        match self {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
            Side::Top => Side::Bottom,
            Side::Bottom => Side::Top,
        }
    }
    pub fn parse(s: &str) -> Option<Side> {
        Some(match s {
            "left" => Side::Left,
            "right" => Side::Right,
            "top" | "above" => Side::Top,
            "bottom" | "below" => Side::Bottom,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Side::Left => "left",
            Side::Right => "right",
            Side::Top => "top",
            Side::Bottom => "bottom",
        }
    }
    fn horizontal(self) -> bool {
        matches!(self, Side::Left | Side::Right)
    }
}

pub type Point = (f64, f64);

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn contains(&self, (x, y): Point) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    /// Closest point on the screen (the last pixel is w-1).
    fn clamp(&self, (x, y): Point) -> Point {
        (x.clamp(self.x, self.x + (self.w - 1.0).max(0.0)), y.clamp(self.y, self.y + (self.h - 1.0).max(0.0)))
    }
}

#[derive(Debug, Clone, Default)]
pub struct Layout(pub Vec<Rect>);

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step {
    Inside(Point),
    /// Left through the requested side, at fraction 0..1 along the edge.
    Exit(f64),
}

impl Layout {
    /// Position of window `w` as fractions of the screen it is on.
    pub fn frame(&self, w: Rect) -> Frame {
        let c = self.clamp((w.x + w.w / 2.0, w.y + w.h / 2.0));
        let d = self.0.iter().find(|r| r.contains(c)).copied().unwrap_or(w);
        let (fw, fh) = ((w.w / d.w).clamp(0.15, 1.0), (w.h / d.h).clamp(0.15, 1.0));
        // Always fully inside the screen.
        let at = |p: f64, max: f64| p.clamp(0.0, max.max(0.0));
        Frame { x: at((w.x - d.x) / d.w, 1.0 - fw), y: at((w.y - d.y) / d.h, 1.0 - fh), w: fw, h: fh }
    }
    pub fn contains(&self, p: Point) -> bool {
        self.0.iter().any(|r| r.contains(p))
    }

    pub fn clamp(&self, p: Point) -> Point {
        let dist = |q: Point| (q.0 - p.0).powi(2) + (q.1 - p.1).powi(2);
        self.0.iter().map(|r| r.clamp(p)).min_by(|a, b| dist(*a).total_cmp(&dist(*b))).unwrap_or(p)
    }

    fn bounds(&self) -> Rect {
        let min = |f: fn(&Rect) -> f64| self.0.iter().map(f).fold(f64::INFINITY, f64::min);
        let max = |f: fn(&Rect) -> f64| self.0.iter().map(f).fold(f64::NEG_INFINITY, f64::max);
        let (x, y) = (min(|r| r.x), min(|r| r.y));
        Rect { x, y, w: max(|r| r.x + r.w) - x, h: max(|r| r.y + r.h) - y }
    }

    pub fn step(&self, pos: Point, d: Point, exit: Option<Side>) -> Step {
        let target = (pos.0 + d.0, pos.1 + d.1);
        if self.0.is_empty() || self.contains(target) {
            return Step::Inside(target);
        }
        let from = self.clamp(pos);
        if let (Some(side), Some(r)) = (exit, self.0.iter().find(|r| r.contains(from))) {
            let along = r.clamp(target);
            // `beyond` is just past the edge: if another screen is there, it isn't an exit.
            let (crossed, beyond) = match side {
                Side::Left => (target.0 < r.x, (r.x - 1.0, along.1)),
                Side::Right => (target.0 >= r.x + r.w, (r.x + r.w, along.1)),
                Side::Top => (target.1 < r.y, (along.0, r.y - 1.0)),
                Side::Bottom => (target.1 >= r.y + r.h, (along.0, r.y + r.h)),
            };
            if crossed && !self.contains(beyond) {
                let b = self.bounds();
                let f = if side.horizontal() { (along.1 - b.y) / b.h } else { (along.0 - b.x) / b.w };
                return Step::Exit(f.clamp(0.0, 1.0));
            }
        }
        Step::Inside(self.clamp(target))
    }

    /// Strip along the `side` edge of the screen containing `pos`, and how far it is.
    pub fn edge_strip(&self, side: Side, pos: Point) -> Option<(Rect, f64)> {
        const W: f64 = 8.0;
        let pos = self.clamp(pos);
        let r = *self.0.iter().find(|r| r.contains(pos))?;
        let (strip, dist, beyond) = match side {
            Side::Left => (Rect { w: W, ..r }, pos.0 - r.x, (r.x - 1.0, pos.1)),
            Side::Right => (Rect { x: r.x + r.w - W, w: W, ..r }, r.x + r.w - pos.0, (r.x + r.w, pos.1)),
            Side::Top => (Rect { h: W, ..r }, pos.1 - r.y, (pos.0, r.y - 1.0)),
            Side::Bottom => (Rect { y: r.y + r.h - W, h: W, ..r }, r.y + r.h - pos.1, (pos.0, r.y + r.h)),
        };
        (!self.contains(beyond)).then_some((strip, dist))
    }

    /// Where the cursor appears when entering from `side`.
    pub fn entry(&self, side: Side, frac: f64) -> Point {
        if self.0.is_empty() {
            return (0.0, 0.0);
        }
        const INSET: f64 = 2.0;
        let b = self.bounds();
        let frac = if frac.is_finite() { frac.clamp(0.0, 1.0) } else { 0.5 };
        let (px, py) = (b.x + frac * b.w, b.y + frac * b.h);
        let mut best: Option<(f64, f64, Point)> = None;
        for r in &self.0 {
            let (off, depth, p) = if side.horizontal() {
                let y = r.clamp((r.x, py)).1;
                let x = if side == Side::Left { r.x + INSET } else { r.x + r.w - 1.0 - INSET };
                let depth = if side == Side::Left { x - b.x } else { b.x + b.w - x };
                ((y - py).abs().floor(), depth, (x, y))
            } else {
                let x = r.clamp((px, r.y)).0;
                let y = if side == Side::Top { r.y + INSET } else { r.y + r.h - 1.0 - INSET };
                let depth = if side == Side::Top { y - b.y } else { b.y + b.h - y };
                ((x - px).abs().floor(), depth, (x, y))
            };
            // First the screen at that height, then the outermost one.
            if best.is_none_or(|(o, d, _)| (off, depth) < (o, d)) {
                best = Some((off, depth, p));
            }
        }
        best.unwrap().2
    }
}

/// How far to push past the edge to send a window across: enough not to be mistaken for window
/// snapping.
pub const PUSH: f64 = 180.0;

/// A window dragged by its title bar: it moved, and the cursor is near the top and away from the
/// sides (otherwise it is being resized).
pub fn is_moving(before: Rect, now: Rect, cursor: Point) -> bool {
    let moved = (before.x - now.x).abs() > 4.0 || (before.y - now.y).abs() > 4.0;
    let (x, y) = (cursor.0 - now.x, cursor.1 - now.y);
    moved && x > 10.0 && x < now.w - 10.0 && y > -4.0 && y < 120.0
}

#[cfg(test)]
mod tests {
    use super::*;
    fn r(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn leaves_only_through_the_chosen_side() {
        let l = Layout(vec![r(0.0, 0.0, 100.0, 100.0)]);
        assert_eq!(l.step((99.0, 50.0), (5.0, 0.0), Some(Side::Right)), Step::Exit(0.5));
        assert_eq!(l.step((99.0, 50.0), (5.0, 0.0), Some(Side::Left)), Step::Inside((99.0, 50.0)));
        assert_eq!(l.step((99.0, 50.0), (5.0, 0.0), None), Step::Inside((99.0, 50.0)));
        assert_eq!(l.step((0.0, 25.0), (-1.0, 0.0), Some(Side::Left)), Step::Exit(0.25));
        assert_eq!(l.step((50.0, 0.0), (0.0, -1.0), Some(Side::Top)), Step::Exit(0.5));
        assert_eq!(l.step((50.0, 99.0), (0.0, 2.0), Some(Side::Bottom)), Step::Exit(0.5));
    }

    #[test]
    fn two_screens_side_by_side() {
        let l = Layout(vec![r(0.0, 0.0, 100.0, 100.0), r(100.0, 0.0, 200.0, 200.0)]);
        // The inner edge is not an exit.
        assert_eq!(l.step((99.0, 50.0), (5.0, 0.0), Some(Side::Right)), Step::Inside((104.0, 50.0)));
        assert_eq!(l.step((299.0, 100.0), (5.0, 0.0), Some(Side::Right)), Step::Exit(0.5));
        // Left side of the right screen, below the left one: this is an exit.
        assert_eq!(l.step((100.0, 150.0), (-5.0, 0.0), Some(Side::Left)), Step::Exit(0.75));
    }

    #[test]
    fn negative_coordinates_and_entry() {
        let l = Layout(vec![r(-100.0, 0.0, 100.0, 100.0), r(0.0, 0.0, 100.0, 200.0)]);
        assert_eq!(l.entry(Side::Left, 0.25), (-98.0, 50.0));
        assert_eq!(l.entry(Side::Left, 0.75), (2.0, 150.0));
        assert_eq!(l.entry(Side::Right, 1.0), (97.0, 199.0));
        for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
            for f in [0.0, 0.3, 1.0, f64::NAN] {
                assert!(l.contains(l.entry(side, f)), "{side:?} {f}");
            }
        }
    }
}
