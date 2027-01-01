//! Restrict scanline work to the part of a straight-edged hatch a window can see.

use i_overlay::core::fill_rule::FillRule;

use crate::entities::{BoundaryEdge, BoundaryPath, Hatch, HatchStyleType, PolylineEdge};
use crate::types::{Matrix3, Transform, Vector2, Vector3};

use super::outline::{cut_rings, CutFailure};
use super::polygon_cut::{xy, Bounds, Cut, PolygonCut};
use super::ClipSense;

pub(super) fn crop(
    hatch: &Hatch,
    map: &Transform,
    window: Bounds,
    max_parts: usize,
) -> Result<Option<Hatch>, CutFailure> {
    let [path] = &hatch.paths[..] else { return Ok(None); };
    let Some(ring) = straight_ring(path) else { return Ok(None); };
    if ring.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) {
        return Err(CutFailure);
    }
    let ocs = Matrix3::arbitrary_axis(hatch.normal);
    let origin = xy(map.apply(ocs * Vector3::new(0.0, 0.0, hatch.elevation)));
    let x = xy(map.apply_rotation(ocs * Vector3::UNIT_X));
    let y = xy(map.apply_rotation(ocs * Vector3::UNIT_Y));
    let det = cross(x, y);
    if !det.is_finite() || det.abs() <= 1e-10 * (x.length() * y.length()).max(f64::MIN_POSITIVE) {
        return Ok(None);
    }
    let extent = Bounds::from_points(ring.iter().map(|p| origin + x * p.x + y * p.y));
    if extent.low.x >= window.low.x && extent.high.x <= window.high.x
        && extent.low.y >= window.low.y && extent.high.y <= window.high.y
    {
        return Ok(None);
    }
    // Keep the original density cutoff. A scan line crosses an n-edge
    // boundary in at most n/2 filled intervals, even if it crosses itself.
    if !under_limit(hatch, &ring, max_parts) {
        return Ok(None);
    }
    let spare = 1e-7 * (window.high - window.low).length().max(1.0);
    let padding = Vector2::new(spare, spare);
    let mut local_window = super::clip::rectangle(window.low - padding, window.high + padding);
    for p in &mut local_window {
        let delta = *p - origin;
        *p = Vector2::new(cross(delta, y) / det, cross(x, delta) / det);
    }
    let cut = PolygonCut::new(&local_window, ClipSense::KeepInside);
    let rings = match cut.classify(Bounds::from_points(ring.iter().copied())) {
        Cut::Keep => return Ok(None),
        Cut::Drop => Vec::new(),
        // A single source path uses even-odd point containment, irrespective
        // of the hatch's treatment of islands between multiple paths.
        Cut::Crosses => cut_rings(
            &[ring.into_iter().map(|p| [p.x, p.y]).collect()],
            &local_window, ClipSense::KeepInside, FillRule::EvenOdd,
        )?,
    };
    let mut cropped = hatch.clone();
    cropped.style = HatchStyleType::Normal;
    cropped.paths = rings.into_iter().map(|ring| {
        let mut path = BoundaryPath::new();
        path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
            ring.into_iter().map(|[x, y]| Vector2::new(x, y)).collect(), true,
        )));
        path
    }).collect();
    Ok(Some(cropped))
}

fn straight_ring(path: &BoundaryPath) -> Option<Vec<Vector2>> {
    let mut ring: Vec<Vector2> = match &path.edges[..] {
        [BoundaryEdge::Polyline(poly)] if poly.is_closed && poly.vertices.iter().all(|p| p.z == 0.0) => {
            poly.vertices.iter().copied().map(xy).collect()
        }
        edges => {
            let mut ring = Vec::with_capacity(edges.len() + 1);
            for edge in edges {
                let BoundaryEdge::Line(line) = edge else { return None; };
                if ring.last().is_none_or(|p| *p == line.start) {
                    if ring.is_empty() { ring.push(line.start); }
                    ring.push(line.end);
                } else {
                    return None;
                }
            }
            if ring.first() != ring.last() { return None; }
            ring
        }
    };
    ring.dedup();
    if ring.first() == ring.last() { ring.pop(); }
    (ring.len() >= 3).then_some(ring)
}

fn under_limit(hatch: &Hatch, ring: &[Vector2], limit: usize) -> bool {
    let bounds = Bounds::from_points(ring.iter().copied());
    let diameter = (bounds.high - bounds.low).length();
    let mut count = 0.0;
    for line in &hatch.pattern.lines {
        let (sin, cos) = line.angle.sin_cos();
        let cross = Vector2::new(-sin, cos);
        let spacing = line.offset.dot(&cross).abs();
        let lines = if spacing <= 1e-9 { 1.0 } else { (diameter / spacing).ceil() + 6.0 };
        let parts = if line.dash_lengths.is_empty() {
            1.0
        } else {
            let period: f64 = line.dash_lengths.iter().map(|dash| dash.abs()).sum();
            if !period.is_finite() || period <= 1e-9 { return false; }
            ((diameter / period).ceil() + 2.0) * line.dash_lengths.len() as f64
        };
        count += lines * parts * (ring.len() / 2) as f64;
    }
    count <= limit as f64
}

fn cross(a: Vector2, b: Vector2) -> f64 {
    a.x * b.y - a.y * b.x
}
