//! Classification and segment intersection against a logical clip boundary.

use crate::types::{Transform, Vector2, Vector3};

use super::clip_edge::{rounding, Piece};
use super::{ClipCorners, ClipKind, ClipSense};

#[derive(Clone, Copy)]
pub(super) struct Bounds {
    pub low: Vector2,
    pub high: Vector2,
}

/// Shorter than any plotter shows, in units of the scene.
const SPECK: f64 = 1e-7;

/// A straight side of an entity, in the scene and as its drawing holds it.
pub(super) struct SourceLine {
    pub scene: [Vector2; 2],
    pub stored: [Vector3; 2],
}

impl SourceLine {
    /// The part from `a` to `b` as the drawing holds it, where it is one.
    fn part(&self, a: Vector2, b: Vector2) -> Option<[Vector3; 2]> {
        let [start, end] = self.scene;
        let along = end - start;
        let length = along.length();
        let near = 1e-10 * length + 4.0 * rounding(start, end);
        let at = |point: Vector2| {
            if point == start {
                return Some(self.stored[0]);
            }
            if point == end {
                return Some(self.stored[1]);
            }
            let (s, off) = (along.dot(&(point - start)) / length, along.cross(&(point - start)) / length);
            (off.abs() <= near && s >= -near && s <= length + near)
                .then(|| self.stored[0] + (self.stored[1] - self.stored[0]) * (s / length))
        };
        Some([at(a)?, at(b)?])
    }
}

/// Within this a line lies on an edge, and bounds touch.
const EPS: f64 = 1e-8;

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
    /// What becomes of a straight line along an edge. `None` counts an edge as
    /// part of the polygon.
    edge_lines: Option<ClipCorners>,
    /// From the block that is drawn to the content of the one this clips, where
    /// it is known.
    pub content: Option<Transform>,
    bounds: Bounds,
    edges: Vec<(Vector2, Vector2, Bounds)>,
}

impl PolygonCut {
    pub(super) fn new(ring: &[Vector2], sense: ClipSense) -> Self {
        Self {
            ring: ring.to_vec(),
            sense,
            edge_lines: None,
            content: Some(Transform::identity()),
            bounds: Bounds::from_points(ring.iter().copied()),
            edges: ring.iter().copied().zip(ring.iter().copied().cycle().skip(1))
                .filter(|(a, b)| a != b)
                .map(|(a, b)| (a, b, Bounds::from_points([a, b])))
                .collect(),
        }
    }

    pub(super) fn with_edge_lines(mut self, edge_lines: Option<ClipCorners>) -> Self {
        self.edge_lines = edge_lines;
        self
    }

    /// How far the piece is off an edge beside it, where it may go otherwise
    /// than by its place.
    pub(super) fn gap_beside(&self, a: Vector2, b: Vector2) -> Option<f64> {
        let lines = self.edge_lines.as_ref().filter(|_| a != b)?;
        let length = (b - a).length();
        let bounds = Bounds::from_points([a, b]);
        self.edges.iter().filter_map(|&(p, q, edge)| {
            let beside = lines.beside(length.min((q - p).length()));
            // At a block a piece that only meets the end of an edge on its
            // line goes by it too.
            let least = if lines.kind == ClipKind::Window { 1e-6 } else { -1e-6 } * lines.unit;
            if !edge.overlaps_within(bounds, beside) || overlap(a, b, p, q) <= least {
                return None;
            }
            Some(line_gap(a, b, p, q)).filter(|gap| *gap <= beside)
        }).reduce(f64::max)
    }

    /// Whether the dot of a line at `point` stays.
    pub(super) fn keeps_dot(&self, point: Vector2) -> bool {
        match &self.edge_lines {
            Some(lines) if self.edges.iter().any(|edge| lies_on(point, edge, lines.on_edge(point, point))) => lines.kind == ClipKind::TwoCorners,
            _ => self.keeps(point),
        }
    }

    pub(super) fn classify(&self, bounds: Bounds) -> Cut {
        let within = self.edge_lines.as_ref().map_or(EPS, |lines| lines.beside((bounds.high - bounds.low).length()));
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

    /// The piece from `a` to `b` by the numbers of the drawing, where it is part
    /// of one of `sources`, and else by those of the scene.
    fn piece(&self, lines: &ClipCorners, a: Vector2, b: Vector2, sources: &[SourceLine]) -> Piece {
        let of_scene = lines.scene_piece(a, b);
        let source = |content: &Transform| sources.iter().find_map(|source| source.part(a, b))
            .map(|[start, end]| lines.piece(content, start, end)).filter(|piece| piece.is_near(&of_scene));
        self.content.as_ref().and_then(source).unwrap_or(of_scene)
    }

    /// Visits maximal kept intervals of a segment in traversal order.
    /// `stops` is scratch space reused between successive segments.
    pub(super) fn segments(
        &self,
        start: Vector3,
        end: Vector3,
        sources: &[SourceLine],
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
        let piece = || self.piece(self.edge_lines.as_ref().expect("a piece goes along the edge of a clip"), a, b, sources);
        self.parts(a, b, piece, stops, |from, to| keep(point(from), point(to)));
    }

    /// The kept intervals of a piece, in shares of it. `piece` is the same one
    /// in the plane of the clip.
    pub(super) fn parts(&self, a: Vector2, b: Vector2, piece: impl FnOnce() -> Piece, stops: &mut Vec<f64>, mut keep: impl FnMut(f64, f64)) {
        let length = (b - a).length();
        // What rounding leaves of a line that only meets an edge.
        let speck = if self.edge_lines.is_some() && length > SPECK { SPECK / length } else { 0.0 };
        let mut keep = |from: f64, to: f64| if to - from >= speck { keep(from, to) };
        let of_block = self.edge_lines.as_ref().filter(|lines| lines.kind != ClipKind::Window);
        if let Some(lines) = of_block.filter(|_| self.gap_beside(a, b).is_some()) {
            for [from, to] in lines.left(&piece()) {
                keep(from, to);
            }
            return;
        }
        let bounds = Bounds::from_points([a, b]);
        stops.clear();
        stops.push(0.0);
        stops.push(1.0);
        // Along an edge the crossing of the two is rounding; the ends of the
        // edge are where the line comes to it and leaves it.
        let within = self.edge_lines.as_ref().map_or(EPS, |lines| lines.on_edge(a, b));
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
        let stay = self.edge_lines.as_ref().is_some_and(|lines| lines.kind == ClipKind::TwoCorners);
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
fn runs_along(a: Vector2, b: Vector2, p: Vector2, q: Vector2, within: f64) -> bool {
    line_gap(a, b, p, q) <= within
}

/// How far the line `ab` and the edge `pq` are apart, as seen from the one
/// where it is less. The longer one knows its direction better.
fn line_gap(a: Vector2, b: Vector2, p: Vector2, q: Vector2) -> f64 {
    let from_edge = distance_to_line(a, p, q).max(distance_to_line(b, p, q));
    from_edge.min(distance_to_line(p, a, b).max(distance_to_line(q, a, b)))
}

/// How much of the line `ab` lies beside the edge `pq`.
fn overlap(a: Vector2, b: Vector2, p: Vector2, q: Vector2) -> f64 {
    let length = (b - a).length();
    let at = |point: Vector2| (b - a).dot(&(point - a)) / length;
    let (from, to) = (at(p), at(q));
    from.max(to).min(length) - from.min(to).max(0.0)
}

/// How far past the ends of an edge a crossing still counts, in shares of the
/// edge: at a corner rounding may put it past the end of both edges.
pub(super) fn edge_slack(p: Vector2, q: Vector2) -> f64 {
    1e-9 + 8.0 * rounding(p, q) / (q - p).length()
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
        let slack = edge_slack(p, q);
        if t > 0.0 && t < 1.0 && (-slack..=1.0 + slack).contains(&u) {
            stops.push(t);
        }
    } else if cross(p - a, d).abs() <= 1e-10 {
        let t = |v: Vector2| if d.x.abs() >= d.y.abs() { (v.x - a.x) / d.x } else { (v.y - a.y) / d.y };
        stops.extend([t(p), t(q)].into_iter().filter(|t| *t > 0.0 && *t < 1.0));
    }
}
