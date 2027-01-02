//! What AutoCAD plots of a straight piece that lies along the edges of what
//! cuts it.

use crate::types::Vector2;

use super::polygon_cut::{line_gap, overlap, runs_along, EdgeLines, PolygonCut};
use super::ClipSense;

/// Up to this far off an edge, in units of the plane of the clip, AutoCAD
/// takes a piece for one on it, to either side.
const ON_EDGE: f64 = 1e-10;

/// From this far off on a piece goes by where it lies.
const BY_PLACE: f64 = 5e-7;

/// Between the two no rule is known: see [`beside_edge`].
const BESIDE_EDGE: f64 = 3e-8;

/// What cuts a piece, for what becomes of one along its edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipKind {
    /// The clip of a block or xref stored as a polygon, also as a rectangle
    /// with four corners.
    Polygon,
    /// One stored as the two corners of a rectangle: what lies along its edges
    /// is plotted.
    TwoCorners,
    /// One turned inside out, whose polygon is the hole. What lies along its
    /// edges is left out.
    InsideOut,
    /// A viewport, or the edge of the paper. What lies along it is left out.
    Window,
}

/// Where the edges lie that cut a piece, in the scene.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ClipCorners {
    pub kind: ClipKind,
    pub corners: Vec<Vector2>,
    /// The length of a unit of the plane that holds the corners. In it AutoCAD
    /// measures how near a piece is to an edge.
    pub unit: f64,
    /// How far rounding can have moved the corners against what they cut.
    pub noise: f64,
}

impl ClipCorners {
    /// Corners in a plane that is the scene itself.
    pub fn new(kind: ClipKind, corners: Vec<Vector2>) -> Self {
        Self { kind, corners, unit: 1.0, noise: 0.0 }
    }
}

/// A straight piece against the outline of a clip: see [`clip_edge_line`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ClipEdgeLine {
    /// What is plotted of the piece, as distances from its start, in order.
    pub plotted: Vec<[f64; 2]>,
    /// Some of the piece lies on an edge, or so near to one that AutoCAD may
    /// take it otherwise than by its place.
    pub along_edge: bool,
    /// The piece lies just beside an edge, where no rule is known, or an end of
    /// one along an edge lies just beside a corner: `plotted` can be wrong.
    pub uncertain: bool,
    /// An end of the piece lies at a corner of the clip. Where the piece lies
    /// along an edge and the clipped reference is turned by a right angle,
    /// the last digits decide in AutoCAD, and `plotted` can be wrong.
    pub ends_at_corner: bool,
    /// The piece goes on past a corner of the clip without lying on an edge
    /// there. What AutoCAD plots then is not known.
    pub through_corner: bool,
}

/// What AutoCAD plots of the straight piece from `start` to `end`, a LINE,
/// one side of a polyline or one dash, that `clip` cuts.
///
/// At a [`ClipKind::Polygon`] a piece on one edge alone is left out. One that
/// goes on inside, past a corner that turns inwards, is plotted with its part
/// on the edge. Of one that comes from outside or leaves the clip, the
/// direction decides, and where the outline goes on from the edge: the part
/// inside is left, with or without that on the edge, or only the part outside.
///
/// The ends are in the scene, placed by [`place_point`](super::place_point).
/// `axes` are the directions of X and Y there of the drawing that holds the
/// reference.
pub fn clip_edge_line(clip: &ClipCorners, start: Vector2, end: Vector2, axes: [Vector2; 2]) -> ClipEdgeLine {
    let sense = if clip.kind == ClipKind::InsideOut { ClipSense::KeepOutside } else { ClipSense::KeepInside };
    let cut = PolygonCut::new(&clip.corners, sense)
        .with_edge_lines(Some(EdgeLines::new(clip.kind, clip.unit, clip.noise, axes, &clip.corners)));
    let length = (end - start).length();
    let mut stops = Vec::new();
    let mut plotted = |near: Near| {
        let mut plotted = Vec::new();
        cut.parts(start, end, near, &mut stops, |from, to| plotted.push([from * length, to * length]));
        plotted
    };
    let near = cut.near(start, end);
    let noise = clip.noise + rounding(start, end);
    let (sure, widest) = ((ON_EDGE * clip.unit - noise).max(0.0), near.on.max(BY_PLACE * clip.unit - noise));
    let sides = || cut.corners.iter().copied().zip(cut.corners.iter().copied().cycle().skip(1));
    let gap = sides().filter(|(a, b)| overlap(start, end, *a, *b) > widest)
        .map(|(a, b)| line_gap(start, end, a, b)).filter(|gap| *gap <= widest).reduce(f64::max);
    let left = plotted(near);
    let uncertain = gap.is_some_and(|gap| gap > sure || !same(&left, &plotted(Near { along: widest, ..near }), 10.0 * widest));
    ClipEdgeLine {
        plotted: left,
        along_edge: gap.is_some(),
        uncertain,
        ends_at_corner: cut.corners.iter().any(|corner| [start, end].into_iter().any(|p| (p - *corner).length() <= near.beside)),
        through_corner: Course::new(&cut.corners, start, end, near).is_some_and(|course| course.corner_crossed),
    }
}

/// Whether two answers are one, but for stretches and shifts up to `by`.
fn same(a: &[[f64; 2]], b: &[[f64; 2]], by: f64) -> bool {
    let long = |parts: &[[f64; 2]]| parts.iter().copied().filter(|[low, high]| high - low > by).collect::<Vec<_>>();
    let (a, b) = (long(a), long(b));
    a.len() == b.len() && a.iter().flatten().zip(b.iter().flatten()).all(|(a, b)| (a - b).abs() <= by)
}

/// Whether the stretch of a piece beside an edge of a [`ClipKind::Polygon`] is
/// plotted. Which way the edge looks has a part in it, and how the piece goes
/// on; the rule is not known, and [`ClipEdgeLine::uncertain`] says so.
pub(super) fn beside_edge() -> bool {
    true
}

/// How far a piece may be off for what.
#[derive(Clone, Copy)]
pub(super) struct Near {
    /// To lie on an edge.
    pub on: f64,
    /// To end at a corner, along the edge.
    pub along: f64,
    /// To go by [`beside_edge`], or by the rule of the other kinds.
    pub beside: f64,
}

impl Near {
    /// Of a piece at a polygon with this unit, in the scene.
    pub(super) fn of(start: Vector2, end: Vector2, unit: f64, noise: f64) -> Self {
        let on = ON_EDGE * unit + noise + rounding(start, end);
        Self { on, along: on, beside: on.max(BESIDE_EDGE * unit) }
    }
}

/// How far a piece and an edge beside it are apart by the last digits of their
/// places.
pub(super) fn rounding(a: Vector2, b: Vector2) -> f64 {
    2.0 * f64::EPSILON * a.x.abs().max(a.y.abs()).max(b.x.abs()).max(b.y.abs())
}

/// Whether a piece runs towards the larger x of the drawing with these axes,
/// an upright one towards the larger y.
pub(super) fn rises(piece: Vector2, [x, y]: [Vector2; 2]) -> bool {
    let along = piece.dot(&x);
    if along.abs() > 1e-9 * piece.length() * x.length() { along > 0.0 } else { piece.dot(&y) > 0.0 }
}

#[derive(Clone, Copy, PartialEq)]
enum Place {
    Inside,
    On,
    Outside,
}

/// The line of a piece through the outline of a clip, in distances from the
/// start of the piece.
pub(super) struct Course<'a> {
    corners: &'a [Vector2],
    start: Vector2,
    along: Vector2,
    length: f64,
    near: Near,
    /// Edges on the line, where the outline goes on to its other side.
    over: Vec<[f64; 2]>,
    /// Edges on the line, where it comes back to the side it came from.
    back: Vec<[f64; 2]>,
    /// Where the outline crosses the line.
    crossed: Vec<f64>,
    corner_crossed: bool,
}

impl<'a> Course<'a> {
    /// `corners` holds no point twice in a row. `None` for a piece without a
    /// length, or an outline without an area beside it.
    pub(super) fn new(corners: &'a [Vector2], start: Vector2, end: Vector2, near: Near) -> Option<Self> {
        let length = (end - start).length();
        if !(length > near.along && length.is_finite()) || corners.len() < 3 {
            return None;
        }
        let along = (end - start) / length;
        let count = corners.len();
        let at: Vec<(f64, f64)> = corners.iter().map(|corner| (along.dot(&(*corner - start)), along.cross(&(*corner - start)))).collect();
        // A short piece has few digits of its direction: whether it is on the
        // line of a long edge shows at its own ends, not at far corners.
        let runs: Vec<bool> = (0..count).map(|index| runs_along(start, end, corners[index], corners[(index + 1) % count], near.on)).collect();
        let sides: Vec<i8> = (0..count).map(|index| {
            let off = at[index].1;
            if off.abs() <= near.on || runs[index] || runs[(index + count - 1) % count] { 0 } else if off > 0.0 { 1 } else { -1 }
        }).collect();
        let side = |index: usize| sides[index % count];
        let first = (0..count).find(|index| side(*index) != 0)?;
        let mut course = Self { corners, start, along, length, near, over: Vec::new(), back: Vec::new(), crossed: Vec::new(), corner_crossed: false };
        let mut index = first;
        while index < first + count {
            // From a corner beside the line over those on it to the next beside it.
            let next = (index + 1..).find(|next| side(*next) != 0)?;
            let goes_over = side(index) != side(next);
            let on = index + 1..next;
            if on.len() >= 2 {
                let reach = on.fold([f64::INFINITY, f64::NEG_INFINITY], |[low, high], corner| {
                    let s = at[corner % count].0;
                    [low.min(s), high.max(s)]
                });
                if goes_over { course.over.push(reach) } else { course.back.push(reach) }
            } else {
                let crossing = if on.len() == 1 {
                    let s = at[(index + 1) % count].0;
                    course.corner_crossed |= s > near.along && s < length - near.along;
                    s
                } else {
                    let (a, b) = (at[index % count], at[next % count]);
                    a.0 + (b.0 - a.0) * a.1 / (a.1 - b.1)
                };
                if goes_over {
                    course.crossed.push(crossing);
                }
            }
            index = next;
        }
        Some(course)
    }

    /// Whether some of the piece lies along an edge.
    pub(super) fn on_edge(&self) -> bool {
        self.over.iter().chain(&self.back).any(|[low, high]| high.min(self.length) - low.max(0.0) > self.near.along)
    }

    fn place(&self, distance: f64) -> Place {
        let point = self.start + self.along * distance;
        let mut inside = false;
        for (a, b) in self.corners.iter().zip(self.corners.iter().cycle().skip(1)) {
            let edge = *b - *a;
            let length = edge.length();
            let (s, off) = (edge.dot(&(point - *a)) / length, edge.cross(&(point - *a)) / length);
            if off.abs() <= self.near.on && s >= -self.near.along && s <= length + self.near.along {
                return Place::On;
            }
            if (a.y > point.y) != (b.y > point.y) && point.x < edge.x * (point.y - a.y) / edge.y + a.x {
                inside = !inside;
            }
        }
        if inside { Place::Inside } else { Place::Outside }
    }

    /// What is left of a piece that lies along an edge. Found by measuring
    /// what AutoCAD plots, not by how it gets there: where the piece passes
    /// the outline it counts from one end whether it is inside, half a step
    /// at each end of an edge the outline goes over, a whole one at a crossing.
    pub(super) fn plotted(&self, rises: bool) -> Vec<[f64; 2]> {
        let (near, length) = (self.near.along, self.length);
        let (first, last) = (self.place(0.0), self.place(length));
        let within = |s: f64| s > near && s < length - near;
        let mut passes: Vec<(f64, u32)> = self.over.iter().flatten().filter(|s| within(**s)).map(|s| (*s, 1)).collect();
        let over_an_edge = !passes.is_empty();
        passes.extend(self.crossed.iter().filter(|s| within(**s)).map(|s| (*s, 2)));
        if passes.is_empty() {
            // An edge the outline goes over ends where the piece begins, or
            // begins where it ends: the piece goes on from it inside.
            let corner = first != Place::Outside && last != Place::Outside
                && self.over.iter().any(|[low, high]| high.abs() <= near || (low - length).abs() <= near);
            let whole = first == Place::Inside || corner || self.place(length * 0.5) == Place::Inside;
            return if whole { vec![[0.0, length]] } else { Vec::new() };
        }
        // Off the floor of a notch and out towards the smaller x, AutoCAD
        // takes the outside for the inside.
        let outside_in = !over_an_edge && last == Place::Outside && !rises
            && self.back.iter().any(|[low, high]| *low <= near && *high >= -near)
            && self.back.iter().any(|[low, high]| high.min(length) - low.max(0.0) > near);
        passes.sort_unstable_by(|a, b| if rises { a.0.total_cmp(&b.0) } else { b.0.total_cmp(&a.0) });
        let (mut from, to, begins, ends) = if rises { (0.0, length, first, last) } else { (length, 0.0, last, first) };
        let mut halves = if begins == Place::Outside { 0 } else { 2 };
        let mut parts: Vec<[f64; 2]> = Vec::new();
        let mut keep = |from: f64, to: f64, halves: u32| {
            if (halves / 2 % 2 == 1) != outside_in {
                parts.push([from.min(to), from.max(to)]);
            }
        };
        for (s, step) in passes {
            keep(from, s, halves);
            halves += step;
            from = s;
        }
        if (halves / 2 % 2 == 1) != outside_in && !outside_in && ends == Place::Outside {
            return Vec::new();
        }
        keep(from, to, halves);
        parts.retain(|[low, high]| high - low > near);
        parts.sort_unstable_by(|a, b| a[0].total_cmp(&b[0]));
        parts.dedup_by(|next, last| {
            let joined = next[0] - last[1] <= near;
            if joined {
                last[1] = next[1];
            }
            joined
        });
        parts
    }
}
