//! Classification and segment intersection against a logical clip boundary.

use crate::types::{Vector2, Vector3};

use super::ClipSense;

#[derive(Clone, Copy)]
pub(super) struct Bounds {
    pub low: Vector2,
    pub high: Vector2,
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
        const EPS: f64 = 1e-8;
        self.low.x <= other.high.x + EPS && self.high.x >= other.low.x - EPS
            && self.low.y <= other.high.y + EPS && self.high.y >= other.low.y - EPS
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
    bounds: Bounds,
    edges: Vec<(Vector2, Vector2, Bounds)>,
}

impl PolygonCut {
    pub(super) fn new(ring: &[Vector2], sense: ClipSense) -> Self {
        Self {
            ring: ring.to_vec(),
            sense,
            bounds: Bounds::from_points(ring.iter().copied()),
            edges: ring.iter().copied().zip(ring.iter().copied().cycle().skip(1))
                .filter(|(a, b)| a != b)
                .map(|(a, b)| (a, b, Bounds::from_points([a, b])))
                .collect(),
        }
    }

    pub(super) fn classify(&self, bounds: Bounds) -> Cut {
        if !self.bounds.overlaps(bounds) {
            return if self.sense == ClipSense::KeepInside { Cut::Drop } else { Cut::Keep };
        }
        if self.edges.iter().any(|(_, _, edge)| edge.overlaps(bounds)) {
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
        let a = xy(start);
        let b = xy(end);
        let bounds = Bounds::from_points([a, b]);
        match self.classify(bounds) {
            Cut::Keep => { keep(start, end); return; }
            Cut::Drop => return,
            Cut::Crosses => {}
        }
        stops.clear();
        stops.push(0.0);
        stops.push(1.0);
        for &(p, q, edge) in &self.edges {
            if edge.overlaps(bounds) {
                add_intersections(a, b, p, q, stops);
            }
        }
        stops.sort_unstable_by(f64::total_cmp);
        stops.dedup_by(|a, b| (*a - *b).abs() <= 1e-12);
        let point = |t| if t == 0.0 { start } else if t == 1.0 { end } else { start + (end - start) * t };
        let mut open = None;
        for interval in stops.windows(2) {
            if self.keeps(a + (b - a) * (0.5 * (interval[0] + interval[1]))) {
                open.get_or_insert(interval[0]);
            } else if let Some(from) = open.take() {
                keep(point(from), point(interval[0]));
            }
        }
        if let Some(from) = open {
            keep(point(from), end);
        }
    }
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
