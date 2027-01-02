//! Union of planar mesh triangles, then intersection or subtraction of clips.

use i_overlay::core::{fill_rule::FillRule, overlay_rule::OverlayRule};
use i_overlay::float::overlay::FloatOverlay;

use crate::types::{Vector2, Vector3};

use super::polygon_cut::{xy, Bounds, Cut, PolygonCut};
use super::{ClipBoundary, ClipSense};

type Point = [f64; 2];

#[derive(Debug)]
pub(super) struct CutFailure;

fn point(p: Vector2) -> Point { [p.x, p.y] }

fn check(points: impl Iterator<Item = Point>) -> Result<(), CutFailure> {
    // The floating overlay contract admits finite coordinates up to 2^500.
    const LIMIT: f64 = f64::from_bits((1023 + 500) << 52);
    if points.flatten().all(|coordinate| coordinate.abs() <= LIMIT) {
        Ok(())
    } else {
        Err(CutFailure)
    }
}

pub(super) fn cut_rings(
    subject: &[Vec<Point>],
    boundary: &[Vector2],
    sense: ClipSense,
    fill: FillRule,
) -> Result<Vec<Vec<Point>>, CutFailure> {
    check(subject.iter().flatten().copied().chain(boundary.iter().copied().map(point)))?;
    let clip: Vec<_> = boundary.iter().copied().map(point).collect();
    let rule = if sense == ClipSense::KeepInside { OverlayRule::Intersect } else { OverlayRule::Difference };
    // A shared overlay resolves intersections once, with the multiplicity and
    // winding of all source edges. Use the 64-bit engine for drawing units.
    Ok(FloatOverlay::<Point, i64>::from_subj_and_clip(subject, &clip)
        .overlay(rule, fill).into_iter().flatten().collect())
}

/// The areas that lie in an odd number of `rings` and outside `kept_clear`,
/// each as its outer ring and the holes in it.
pub(super) fn odd_areas(rings: &[Vec<Point>], kept_clear: &[Vec<Point>]) -> Result<Vec<Vec<Vec<Point>>>, CutFailure> {
    check(rings.iter().chain(kept_clear).flatten().copied())?;
    let odd = FloatOverlay::<Point, i64>::from_subj(rings).overlay(OverlayRule::Subject, FillRule::EvenOdd);
    if kept_clear.is_empty() {
        return Ok(odd);
    }
    // Boxes that overlap keep clear together, whichever way each runs.
    let boxes: Vec<Vec<Point>> = kept_clear.iter().map(|ring| {
        let twice: f64 = ring.iter().zip(ring.iter().cycle().skip(1)).map(|(a, b)| a[0] * b[1] - b[0] * a[1]).sum();
        if twice < 0.0 { ring.iter().rev().copied().collect() } else { ring.clone() }
    }).collect();
    let odd: Vec<Vec<Point>> = odd.into_iter().flatten().collect();
    Ok(FloatOverlay::<Point, i64>::from_subj_and_clip(&odd, &boxes)
        .overlay(OverlayRule::Difference, FillRule::NonZero))
}

pub(super) fn mesh_rings(triangles: &[Vector3], clips: &[ClipBoundary]) -> Result<Vec<Vec<Vector3>>, CutFailure> {
    check(triangles.iter().copied().map(xy).map(point))?;
    if triangles.iter().any(|p| !p.z.is_finite()) {
        return Err(CutFailure);
    }
    let mut plane = None;
    let mut rings: Vec<Vec<Point>> = Vec::new();
    for &[a, b, c] in triangles.as_chunks::<3>().0 {
        let normal = (b - a).cross(&(c - a));
        if normal.z == 0.0 {
            continue;
        }
        if plane.is_none_or(|(_, best): (Vector3, Vector3)| best.z.abs() < normal.z.abs()) {
            plane = Some((a, normal));
        }
        let ring = if normal.z > 0.0 { [a, b, c] } else { [a, c, b] };
        rings.push(ring.into_iter().map(xy).map(point).collect());
    }
    let Some((origin, normal)) = plane else { return Ok(Vec::new()); };
    let mut overlaid = false;
    for boundary in clips {
        if rings.is_empty() {
            return Ok(Vec::new());
        }
        let bounds = Bounds::from_points(rings.iter().flatten().map(|&[x, y]| Vector2::new(x, y)));
        let clip = PolygonCut::new(&boundary.polygon, boundary.sense);
        match clip.classify(bounds) {
            Cut::Keep => {}
            Cut::Drop => return Ok(Vec::new()),
            Cut::Crosses => {
                rings = cut_rings(&rings, &boundary.polygon, boundary.sense, FillRule::NonZero)?;
                overlaid = true;
            }
        }
    }
    if !overlaid && rings.len() > 1 {
        rings = FloatOverlay::<Point, i64>::from_subj(&rings)
            .overlay(OverlayRule::Subject, FillRule::NonZero).into_iter().flatten().collect();
    }
    let lift = |[x, y]: Point| {
        let z = origin.z - ((x - origin.x) * normal.x + (y - origin.y) * normal.y) / normal.z;
        z.is_finite().then_some(Vector3::new(x, y, z)).ok_or(CutFailure)
    };
    rings.into_iter().map(|ring| ring.into_iter().map(lift).collect()).collect()
}
