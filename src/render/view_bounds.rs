//! Conservative candidate bounds without generating hatch lines or glyphs.

use crate::entities::{BoundaryEdge, EntityType, Hatch};
use crate::types::{Matrix3, Transform, Vector2, Vector3};

use super::polygon_cut::{xy, Bounds};

/// Bounds the geometry this entity draws before linetype adornments. An
/// unknown extent stays eligible; it must never be treated as an empty box.
pub(super) fn cheap_bounds(entity: &EntityType, transform: &Transform) -> Option<Bounds> {
    match entity {
        EntityType::Line(line) if line.thickness == 0.0 => {
            Some(Bounds::from_points([xy(transform.apply(line.start)), xy(transform.apply(line.end))]))
        }
        EntityType::Hatch(hatch) if !hatch.is_mpolygon => hatch_bounds(hatch, transform),
        _ => None,
    }
}

fn hatch_bounds(hatch: &Hatch, transform: &Transform) -> Option<Bounds> {
    // Straight edges are common, and need neither tessellation nor a list
    // of points. Other edges use the same analytic outline as the display.
    let mut low = Vector2::new(f64::INFINITY, f64::INFINITY);
    let mut high = Vector2::new(f64::NEG_INFINITY, f64::NEG_INFINITY);
    let ocs = Matrix3::arbitrary_axis(hatch.normal);
    for path in &hatch.paths {
        if path.edges.iter().all(|edge| match edge {
            BoundaryEdge::Line(_) => true,
            BoundaryEdge::Polyline(poly) => poly.vertices.iter().all(|v| v.z == 0.0),
            _ => false,
        }) {
            let mut include = |xy: Vector2| {
                let point = transform.apply(ocs * Vector3::new(xy.x, xy.y, hatch.elevation));
                low = Vector2::new(low.x.min(point.x), low.y.min(point.y));
                high = Vector2::new(high.x.max(point.x), high.y.max(point.y));
            };
            for edge in &path.edges {
                #[expect(clippy::unreachable, reason = "the straight-edge check precedes this walk")]
                match edge {
                    BoundaryEdge::Line(line) => {
                        include(line.start);
                        include(line.end);
                    }
                    BoundaryEdge::Polyline(poly) => {
                        for p in &poly.vertices { include(xy(*p)); }
                    }
                    _ => unreachable!("only straight boundaries"),
                }
            }
        } else {
            for curve in super::curves::boundary_curves(hatch, path) {
                let mapped = super::curves::transform_curve(transform, curve);
                let (a, b) = super::curves::curve_bounds(&mapped);
                // These points are already projected into paper coordinates.
                low = Vector2::new(low.x.min(a.x), low.y.min(a.y));
                high = Vector2::new(high.x.max(b.x), high.y.max(b.y));
            }
        }
    }
    (low.x <= high.x && low.y <= high.y).then_some(Bounds { low, high })
}
