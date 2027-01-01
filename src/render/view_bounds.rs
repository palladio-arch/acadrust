//! Conservative candidate bounds without generating hatch lines or glyphs.

use crate::entities::{BoundaryEdge, EntityType, Hatch, LwPolyline};
use crate::types::{Matrix3, Transform, Vector2, Vector3};

use super::polygon_cut::{xy, Bounds};

/// Bounds the geometry this entity draws before linetype adornments. An
/// unknown extent stays eligible; it must never be treated as an empty box.
pub(super) fn cheap_bounds(entity: &EntityType, transform: &Transform) -> Option<Bounds> {
    match entity {
        EntityType::Line(line) if line.thickness == 0.0 => {
            Some(Bounds::from_points([xy(transform.apply(line.start)), xy(transform.apply(line.end))]))
        }
        EntityType::Circle(circle) => Some(curve_bounds(super::curves::circle_curve(circle), transform)),
        EntityType::Arc(arc) => Some(curve_bounds(super::curves::arc_curve(arc), transform)),
        EntityType::Ellipse(ellipse) => super::curves::ellipse_curve(ellipse).map(|curve| curve_bounds(curve, transform)),
        EntityType::LwPolyline(poly)
            if poly.constant_width <= 0.0 && poly.thickness == 0.0
                && poly.vertices.iter().all(|v| v.start_width <= 0.0 && v.end_width <= 0.0) =>
        {
            lwpolyline_bounds(poly, transform)
        }
        EntityType::Polyline(poly) => Some(Bounds::from_points(
            poly.vertices.iter().map(|vertex| xy(transform.apply(vertex.location))),
        )),
        EntityType::Polyline3D(poly) => Some(Bounds::from_points(
            poly.vertices.iter().map(|vertex| xy(transform.apply(vertex.position))),
        )),
        EntityType::Face3D(face) => Some(Bounds::from_points(
            [face.first_corner, face.second_corner, face.third_corner, face.fourth_corner]
                .map(|point| xy(transform.apply(point))),
        )),
        EntityType::RasterImage(image) => Some(Bounds::from_points(
            image.corners().map(|point| xy(transform.apply(point))),
        )),
        EntityType::Hatch(hatch) if !hatch.is_mpolygon => hatch_bounds(hatch, transform),
        _ => None,
    }
}

fn curve_bounds(curve: super::Curve, transform: &Transform) -> Bounds {
    let (low, high) = super::curves::curve_bounds(&super::curves::transform_curve(transform, curve));
    Bounds { low: xy(low), high: xy(high) }
}

fn lwpolyline_bounds(poly: &LwPolyline, transform: &Transform) -> Option<Bounds> {
    let vertices = &poly.vertices;
    if vertices.is_empty() {
        return None;
    }
    let ocs = Matrix3::arbitrary_axis(poly.normal);
    let point = |point: Vector2| ocs * Vector3::new(point.x, point.y, poly.elevation);
    let mut bounds = Bounds::from_points(vertices.iter().map(|v| xy(transform.apply(point(v.location)))));
    for (from, to) in vertices.iter().zip(vertices.iter().cycle().skip(1)).take(
        if poly.is_closed { vertices.len() } else { vertices.len().saturating_sub(1) },
    ) {
        if from.bulge.abs() > 1e-10 {
            let curve = super::curves::map_curve(
                super::curves::bulge_curve(
                    Vector3::new(from.location.x, from.location.y, poly.elevation),
                    Vector3::new(to.location.x, to.location.y, poly.elevation),
                    from.bulge,
                ),
                &|p| ocs * p,
            );
            let edge = curve_bounds(curve, transform);
            bounds.low.x = bounds.low.x.min(edge.low.x);
            bounds.low.y = bounds.low.y.min(edge.low.y);
            bounds.high.x = bounds.high.x.max(edge.high.x);
            bounds.high.y = bounds.high.y.max(edge.high.y);
        }
    }
    Some(bounds)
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
