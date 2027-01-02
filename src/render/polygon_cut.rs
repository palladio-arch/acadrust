//! Classification and segment intersection against a logical clip boundary.

use crate::types::{Vector2, Vector3};

use super::clip_edge::{rises, Course, Near};
use super::ClipSense;

#[derive(Clone, Copy)]
pub(super) struct Bounds {
    pub low: Vector2,
    pub high: Vector2,
}

/// Within this a line lies on an edge, and bounds touch.
const EPS: f64 = 1e-8;

/// What a cut does with a straight line along one of its edges.
#[derive(Clone, Copy)]
pub(super) struct EdgeLines {
    rule: EdgeRule,
    /// How far from the edge a line still counts as along it.
    pub within: f64,
}

#[derive(Clone, Copy)]
enum EdgeRule {
    Stay,
    Go,
    /// As at a clip stored as a polygon: see [`Course::plotted`]. A line just
    /// beside the edge counts as inside. `noise` is how far rounding may have
    /// moved the edges, `axes` are those of the drawing, in the scene.
    Course { noise: f64, axes: [Vector2; 2] },
}

impl EdgeLines {
    /// `size` is that of the largest number the places come from, in units of
    /// the scene: each step from there rounds by a part of it.
    pub(super) fn new(stay: bool, size: f64) -> Self {
        Self { rule: if stay { EdgeRule::Stay } else { EdgeRule::Go }, within: (size * 64.0 * f64::EPSILON).max(EPS) }
    }

    /// Those of a clip stored as the polygon `ring`, in a drawing with these
    /// axes: see [`clip_edge_line`](super::clip_edge_line).
    pub(super) fn of_polygon(noise: f64, axes: [Vector2; 2], ring: &[Vector2]) -> Self {
        let bounds = Bounds::from_points(ring.iter().copied());
        let within = Near::of(bounds.low, bounds.high, axes[0].length(), noise).beside;
        Self { rule: EdgeRule::Course { noise, axes }, within }
    }
}

impl Bounds {
    pub(super) fn from_points(points: impl IntoIterator<Item = Vector2>) -> Self {
        points.into_iter().fold(
            Self {
                low: Vector2::new(f64::INFINITY, f64::INFINITY),
                high: Vector2::new(f64::NEG_INFINITY, f64::NEG_INFINITY),
            },
            |bounds, point| Self {
                low: Vector2::new(bounds.low.x.min(point.x), bounds.low.y.min(point.y)),
                high: Vector2::new(bounds.high.x.max(point.x), bounds.high.y.max(point.y)),
            },
        )
    }

    pub(super) fn intersect(self, other: Self) -> Self {
        Self {
            low: Vector2::new(self.low.x.max(other.low.x), self.low.y.max(other.low.y)),
            high: Vector2::new(self.high.x.min(other.high.x), self.high.y.min(other.high.y)),
        }
    }

    pub(super) fn overlaps(self, other: Self) -> bool {
        self.overlaps_within(other, EPS)
    }

    fn overlaps_within(self, other: Self, eps: f64) -> bool {
        self.low.x <= other.high.x + eps && self.high.x >= other.low.x - eps
            && self.low.y <= other.high.y + eps && self.high.y >= other.low.y - eps
    }

    pub(super) fn grown(self, by: f64) -> Self {
        let by = Vector2::new(by, by);
        Self { low: self.low - by, high: self.high + by }
    }

    /// The size of the largest number in it.
    pub(super) fn size(self) -> f64 {
        [self.low.x, self.low.y, self.high.x, self.high.y].into_iter().fold(0.0, |size, v| v.abs().max(size))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Cut {
    Keep,
    Drop,
    Crosses,
}

pub(super) struct PolygonCut {
    pub ring: Vec<Vector2>,
    pub sense: ClipSense,
    /// `None` counts an edge as part of the polygon.
    edge_lines: Option<EdgeLines>,
    /// The corners, none twice in a row, where lines go by [`EdgeRule::Course`].
    pub corners: Vec<Vector2>,
    bounds: Bounds,
    edges: Vec<(Vector2, Vector2, Bounds)>,
}

impl PolygonCut {
    pub(super) fn new(ring: &[Vector2], sense: ClipSense) -> Self {
        Self {
            ring: ring.to_vec(),
            sense,
            edge_lines: None,
            corners: Vec::new(),
            bounds: Bounds::from_points(ring.iter().copied()),
            edges: ring.iter().copied().zip(ring.iter().copied().cycle().skip(1))
                .filter(|(a, b)| a != b)
                .map(|(a, b)| (a, b, Bounds::from_points([a, b])))
                .collect(),
        }
    }

    pub(super) fn with_edge_lines(mut self, edge_lines: Option<EdgeLines>) -> Self {
        self.edge_lines = edge_lines;
        if matches!(edge_lines, Some(EdgeLines { rule: EdgeRule::Course { .. }, .. })) {
            self.corners = self.edges.iter().map(|edge| edge.0).collect();
        }
        self
    }

    fn within(&self) -> f64 {
        self.edge_lines.map_or(EPS, |lines| lines.within)
    }

    /// How near a piece must be to an edge, and for what.
    pub(super) fn near(&self, a: Vector2, b: Vector2) -> Near {
        match self.edge_lines.map(|lines| lines.rule) {
            Some(EdgeRule::Course { noise, axes }) => Near::of(a, b, axes[0].length(), noise),
            _ => Near { on: self.within(), along: self.within(), beside: self.within() },
        }
    }

    /// Whether the dot of a line at `point` stays.
    pub(super) fn keeps_dot(&self, point: Vector2) -> bool {
        let on_edge = |within: f64| self.edges.iter().any(|edge| lies_on(point, edge, within));
        match self.edge_lines {
            Some(lines) if on_edge(lines.within) => match lines.rule {
                EdgeRule::Stay => true,
                EdgeRule::Go => false,
                EdgeRule::Course { .. } => !on_edge(self.near(point, point).on),
            },
            _ => self.keeps(point),
        }
    }

    pub(super) fn classify(&self, bounds: Bounds) -> Cut {
        let within = self.within();
        if !self.bounds.overlaps_within(bounds, within) {
            return if self.sense == ClipSense::KeepInside { Cut::Drop } else { Cut::Keep };
        }
        if self.edges.iter().any(|(_, _, edge)| edge.overlaps_within(bounds, within)) {
            return Cut::Crosses;
        }
        if self.keeps(bounds.low) { Cut::Keep } else { Cut::Drop }
    }

    pub(super) fn keeps(&self, point: Vector2) -> bool {
        self.contains(point) == (self.sense == ClipSense::KeepInside)
    }

    fn contains(&self, point: Vector2) -> bool {
        let mut inside = false;
        for &(a, b, bounds) in &self.edges {
            if point.y < bounds.low.y || point.y > bounds.high.y || point.x > bounds.high.x {
                continue;
            }
            let side = cross(b - a, point - a);
            if side.abs() <= 1e-10 && point.x >= bounds.low.x {
                return true;
            }
            if (a.y > point.y) != (b.y > point.y) && (side > 0.0) == (b.y > a.y) {
                inside = !inside;
            }
        }
        inside
    }

    /// Visits maximal kept intervals of a segment in traversal order.
    /// `stops` is scratch space reused between successive segments.
    pub(super) fn segments(
        &self,
        start: Vector3,
        end: Vector3,
        stops: &mut Vec<f64>,
        mut keep: impl FnMut(Vector3, Vector3),
    ) {
        let (a, b) = (xy(start), xy(end));
        match self.classify(Bounds::from_points([a, b])) {
            Cut::Keep => { keep(start, end); return; }
            Cut::Drop => return,
            Cut::Crosses => {}
        }
        let point = |t| if t == 0.0 { start } else if t == 1.0 { end } else { start + (end - start) * t };
        self.parts(a, b, self.near(a, b), stops, |from, to| keep(point(from), point(to)));
    }

    /// The kept intervals of a piece, in shares of it.
    pub(super) fn parts(&self, a: Vector2, b: Vector2, near: Near, stops: &mut Vec<f64>, mut keep: impl FnMut(f64, f64)) {
        let bounds = Bounds::from_points([a, b]);
        stops.clear();
        stops.push(0.0);
        stops.push(1.0);
        // Along an edge the crossing of the two is rounding; the ends of the
        // edge are where the line comes to it and leaves it.
        let within = near.beside;
        let along = |edge: &(Vector2, Vector2, Bounds)| self.edge_lines.is_some() && a != b && runs_along(a, b, edge.0, edge.1, within);
        let mut meets_edge = false;
        for edge in self.edges.iter().filter(|edge| edge.2.overlaps_within(bounds, within)) {
            if along(edge) {
                meets_edge = true;
                let d = b - a;
                let length = d.x * d.x + d.y * d.y;
                stops.extend([edge.0, edge.1].map(|p| ((p.x - a.x) * d.x + (p.y - a.y) * d.y) / length)
                    .into_iter().filter(|t| *t > 0.0 && *t < 1.0));
            } else {
                add_intersections(a, b, edge.0, edge.1, stops);
            }
        }
        let stay = meets_edge && match self.edge_lines.map(|lines| lines.rule) {
            Some(EdgeRule::Course { axes, .. }) => {
                if let Some(course) = Course::new(&self.corners, a, b, near).filter(Course::on_edge) {
                    let length = (b - a).length();
                    for [from, to] in course.plotted(rises(b - a, axes)) {
                        keep(from / length, to / length);
                    }
                    return;
                }
                true
            }
            rule => matches!(rule, Some(EdgeRule::Stay)),
        };
        stops.sort_unstable_by(f64::total_cmp);
        stops.dedup_by(|a, b| (*a - *b).abs() <= 1e-12);
        let mut open = None;
        for interval in stops.windows(2) {
            let middle = a + (b - a) * (0.5 * (interval[0] + interval[1]));
            let on_edge = meets_edge && self.edges.iter().any(|edge| lies_on(middle, edge, within) && along(edge));
            let kept = if on_edge { stay } else { self.keeps(middle) };
            if kept {
                open.get_or_insert(interval[0]);
            } else if let Some(from) = open.take() {
                keep(from, interval[0]);
            }
        }
        if let Some(from) = open {
            keep(from, 1.0);
        }
    }
}

fn lies_on(point: Vector2, &(a, b, bounds): &(Vector2, Vector2, Bounds), within: f64) -> bool {
    bounds.overlaps_within(Bounds { low: point, high: point }, within) && distance_to_line(point, a, b) <= within
}

/// Whether the line `ab` and an edge are on one line, as seen from the longer
/// of the two.
pub(super) fn runs_along(a: Vector2, b: Vector2, p: Vector2, q: Vector2, within: f64) -> bool {
    (distance_to_line(a, p, q) <= within && distance_to_line(b, p, q) <= within)
        || (distance_to_line(p, a, b) <= within && distance_to_line(q, a, b) <= within)
}

fn distance_to_line(point: Vector2, a: Vector2, b: Vector2) -> f64 {
    let d = b - a;
    cross(d, point - a).abs() / d.x.hypot(d.y)
}

/// Subtract the union of counterclockwise convex pieces from a triangle.
/// Each surviving polygon is convex and has the source winding.
pub(super) fn subtract_convex(
    triangle: &[Vector3; 3],
    pieces: &[Vec<Vector2>],
) -> Vec<Vec<Vector3>> {
    let mut fragments = vec![triangle.to_vec()];
    let mut next = Vec::new();
    for piece in pieces {
        for mut fragment in fragments.drain(..) {
            for (a, b) in piece.iter().copied().zip(piece.iter().copied().cycle().skip(1)) {
                if fragment.is_empty() {
                    break;
                }
                let side = |p: Vector3| cross(b - a, xy(p) - a);
                if fragment.iter().all(|p| side(*p) >= 0.0) {
                    continue;
                }
                if fragment.iter().all(|p| side(*p) <= 0.0) {
                    next.push(std::mem::take(&mut fragment));
                    break;
                }
                let mut inside = Vec::new();
                let mut outside = Vec::new();
                let mut previous = fragment[fragment.len() - 1];
                let mut d0 = side(previous);
                for point in fragment {
                    let d1 = side(point);
                    if (d0 < 0.0 && d1 > 0.0) || (d0 > 0.0 && d1 < 0.0) {
                        let hit = previous + (point - previous) * (d0 / (d0 - d1));
                        inside.push(hit);
                        outside.push(hit);
                    }
                    if d1 >= 0.0 { inside.push(point); }
                    if d1 <= 0.0 { outside.push(point); }
                    previous = point;
                    d0 = d1;
                }
                if outside.len() >= 3 {
                    next.push(outside);
                }
                fragment = inside;
            }
        }
        std::mem::swap(&mut fragments, &mut next);
    }
    fragments
}

pub(super) fn xy(point: Vector3) -> Vector2 {
    Vector2::new(point.x, point.y)
}

fn cross(a: Vector2, b: Vector2) -> f64 {
    a.x * b.y - a.y * b.x
}

pub(super) fn add_intersections(a: Vector2, b: Vector2, p: Vector2, q: Vector2, stops: &mut Vec<f64>) {
    let d = b - a;
    let e = q - p;
    let den = cross(d, e);
    if den != 0.0 {
        let t = cross(p - a, e) / den;
        let u = cross(p - a, d) / den;
        if t > 0.0 && t < 1.0 && (-1e-12..=1.0 + 1e-12).contains(&u) {
            stops.push(t);
        }
    } else if cross(p - a, d).abs() <= 1e-10 {
        let t = |v: Vector2| if d.x.abs() >= d.y.abs() { (v.x - a.x) / d.x } else { (v.y - a.y) / d.y };
        stops.extend([t(p), t(q)].into_iter().filter(|t| *t > 0.0 && *t < 1.0));
    }
}
