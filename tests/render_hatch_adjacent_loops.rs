//! Loops of a hatch that sit edge to edge are both filled: touching is not
//! lying inside.
#![cfg(feature = "render")]

use acadrust::entities::{BoundaryEdge, BoundaryPath, EntityType, Hatch, Insert, LineEdge, PolylineEdge, SplineEdge};
use acadrust::render::{compile, CompileOptions};
use acadrust::tables::BlockRecord;
use acadrust::types::{Vector2, Vector3};
use acadrust::CadDocument;

/// A spline edge is filled along its curve, also in a turned, mirrored and
/// stretched block.
#[test]
fn a_spline_edge_is_filled_along_its_curve() {
    let spline = |degree, weighted, control: &[(f64, f64, f64)], fit: &[(f64, f64)]| BoundaryEdge::Spline(SplineEdge {
        degree,
        rational: weighted,
        periodic: false,
        knots: if control.is_empty() { Vec::new() } else { [vec![0.0; control.len()], vec![1.0; control.len()]].concat() },
        control_points: control.iter().map(|&(x, y, w)| Vector3::new(x, y, w)).collect(),
        fit_points: fit.iter().map(|&(x, y)| Vector2::new(x, y)).collect(),
        start_tangent: Vector2::ZERO,
        end_tangent: Vector2::ZERO,
    });
    let line = |from: (f64, f64), to: (f64, f64)| BoundaryEdge::Line(LineEdge {
        start: Vector2::new(from.0, from.1), end: Vector2::new(to.0, to.1),
    });
    let arch = [(0.0, 0.0, 1.0), (0.0, 10.0, 1.0), (10.0, 10.0, 1.0), (10.0, 0.0, 1.0)];
    let quarter = [(10.0, 0.0, 1.0), (10.0, 10.0, 0.5_f64.sqrt()), (0.0, 10.0, 1.0)];
    let cases = [
        // y = 30 t (1 - t) over x = 10 (3 t^2 - 2 t^3): 1800 / 30. Its control points enclose 100.
        ("an arch alone", vec![spline(3, false, &arch, &[])], 60.0),
        ("an arch and its chord", vec![spline(3, false, &arch, &[]), line((10.0, 0.0), (0.0, 0.0))], 60.0),
        // The control points say what the curve is; the fit points lie on it.
        ("an arch with fit points", vec![spline(3, false, &arch, &[(0.0, 0.0), (5.0, 7.5), (10.0, 0.0)])], 60.0),
        // A quarter of a circle of 10 by its weights.
        ("a quarter circle", vec![spline(2, true, &quarter, &[]), line((0.0, 10.0), (0.0, 0.0)), line((0.0, 0.0), (10.0, 0.0))],
            25.0 * std::f64::consts::PI),
        // The natural cubic through the three: each half has 25 under its chord and 6.25 above it.
        ("through fit points", vec![spline(3, false, &[], &[(0.0, 0.0), (10.0, 5.0), (20.0, 0.0)])], 62.5),
    ];
    for (name, edges, expected) in cases {
        for (scale, angle) in [((1.0, 1.0), 0.0), ((3.0, -0.5), 0.7)] {
            let mut doc = CadDocument::new();
            let mut block = BlockRecord::new("HOLDER");
            block.handle = doc.allocate_handle();
            let mut hatch = Hatch::solid();
            hatch.common.owner_handle = block.handle;
            let mut path = BoundaryPath::external();
            path.edges = edges.clone();
            hatch.paths.push(path);
            doc.block_records.add(block).unwrap();
            doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
            let holder = Insert::new("HOLDER", Vector3::new(40.0, 30.0, 0.0)).with_scale(scale.0, scale.1, 1.0).with_rotation(angle);
            doc.add_entity(EntityType::Insert(Box::new(holder))).unwrap();
            let area: f64 = compile(&doc, &CompileOptions::default()).fills.iter()
                .flat_map(|fill| fill.triangles.as_chunks::<3>().0.iter())
                .map(|t| (t[1] - t[0]).cross(&(t[2] - t[0])).length() / 2.0).sum();
            let expected = expected * (scale.0 * scale.1).abs();
            assert!((area - expected).abs() < expected * 2e-4, "{name}, scaled {scale:?}: filled {area}, not {expected}");
        }
    }
}

fn filled_area(loops: &[&[(f64, f64)]]) -> f64 {
    let mut hatch = Hatch::solid();
    for points in loops {
        let mut path = BoundaryPath::external();
        path.edges.push(BoundaryEdge::Polyline(PolylineEdge {
            vertices: points.iter().map(|&(x, y)| Vector3::new(x, y, 0.0)).collect(),
            is_closed: true,
        }));
        hatch.paths.push(path);
    }
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
    compile(&doc, &CompileOptions::default())
        .fills
        .iter()
        .flat_map(|fill| fill.triangles.as_chunks::<3>().0.iter())
        .map(|t| (t[1] - t[0]).cross(&(t[2] - t[0])).length() / 2.0)
        .sum()
}

const WALL: &[(f64, f64)] = &[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];

/// The second loop starts on the edge it shares with the first.
#[test]
fn loops_sharing_an_edge_are_both_filled() {
    let slab: &[(f64, f64)] = &[(10.0, 5.0), (10.0, 0.0), (30.0, 0.0), (30.0, 5.0)];
    let area = filled_area(&[WALL, slab]);
    assert!((area - 200.0).abs() < 1e-6, "filled {area}");
}

/// A loop inside another, touching its edge at its first corner, is a hole.
#[test]
fn a_hole_touching_the_edge_is_still_a_hole() {
    let hole: &[(f64, f64)] = &[(10.0, 5.0), (8.0, 4.0), (8.0, 6.0)];
    let area = filled_area(&[WALL, hole]);
    assert!((area - 98.0).abs() < 1e-6, "filled {area}");
}

/// The same on the other side, where the ray from the shared corner counts
/// the neighbour's far edge.
#[test]
fn a_neighbour_on_the_left_is_not_a_hole() {
    let slab: &[(f64, f64)] = &[(0.0, 5.0), (0.0, 0.0), (-20.0, 0.0), (-20.0, 5.0)];
    let area = filled_area(&[WALL, slab]);
    assert!((area - 200.0).abs() < 1e-6, "filled {area}");
}

/// A loop stored twice leaves nothing, and a loop that crosses itself is
/// filled on both sides of the crossing.
#[test]
fn a_loop_stored_twice_is_empty_and_a_crossed_one_is_filled() {
    assert!(filled_area(&[WALL, WALL]) < 1e-6);
    let bow: &[(f64, f64)] = &[(0.0, 0.0), (10.0, 10.0), (10.0, 0.0), (0.0, 10.0)];
    let area = filled_area(&[bow]);
    assert!((area - 50.0).abs() < 1e-6, "filled {area}");
}

/// Where two loops of one fill overlap, neither inside the other, the plot
/// is empty; what lies inside one of them alternates from there.
#[test]
fn overlapping_loops_leave_their_overlap_empty() {
    let beside: &[(f64, f64)] = &[(6.0, -4.0), (16.0, -4.0), (16.0, 6.0), (6.0, 6.0)];
    let hole: &[(f64, f64)] = &[(1.0, 1.0), (3.0, 1.0), (3.0, 3.0), (1.0, 3.0)];
    let area = filled_area(&[WALL, beside]);
    assert!((area - 152.0).abs() < 1e-6, "filled {area}");
    let area = filled_area(&[WALL, beside, hole]);
    assert!((area - 148.0).abs() < 1e-6, "filled {area}");
    // Crossing at corners alone.
    let shifted: &[(f64, f64)] = &[(5.0, 0.0), (15.0, 0.0), (15.0, 10.0), (5.0, 10.0)];
    let area = filled_area(&[WALL, shifted]);
    assert!((area - 100.0).abs() < 1e-6, "filled {area}");
}
