//! A SOLID whose corners coincide, lie on one line or are not in the stored
//! order of a rectangle.
#![cfg(feature = "render")]

use acadrust::entities::{EntityType, Solid};
use acadrust::render::{compile, compile_with, solid_parts, CompileOptions, FillMode, SheetOptions};
use acadrust::types::Vector3;
use acadrust::CadDocument;

const P: (f64, f64) = (2.0, 1.0);
const Q: (f64, f64) = (14.0, 1.0);
const R: (f64, f64) = (2.0, 10.0);
const S: (f64, f64) = (14.0, 10.0);
/// On the side from P to Q.
const T: (f64, f64) = (8.0, 1.0);
/// Inside of P, Q and R.
const U: (f64, f64) = (5.0, 3.0);

fn at((x, y): (f64, f64)) -> Vector3 {
    Vector3::new(x, y, 0.0)
}

fn solid(corners: [(f64, f64); 4]) -> Solid {
    let [a, b, c, d] = corners.map(at);
    Solid::new(a, b, c, d)
}

fn area(triangles: &[[Vector3; 3]]) -> f64 {
    triangles.iter().map(|[a, b, c]| 0.5 * ((b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x))).sum()
}

type Case = ([(f64, f64); 4], f64, &'static [[(f64, f64); 2]]);

/// The corners as stored, the filled area and the bare lines.
const CASES: [Case; 15] = [
    ([P, Q, R, S], 108.0, &[]),
    // Round the rectangle: a bow tie of two triangles that meet in its middle.
    ([P, Q, S, R], 54.0, &[]),
    ([P, Q, R, R], 54.0, &[]),
    ([P, Q, R, P], 54.0, &[]),
    ([P, Q, R, Q], 54.0, &[]),
    ([P, P, R, S], 54.0, &[]),
    ([P, Q, P, S], 54.0, &[]),
    ([P, Q, Q, S], 0.0, &[[P, Q], [Q, S]]),
    // The first three on one line: what is not under the triangle is bare.
    ([P, T, Q, S], 27.0, &[[P, Q]]),
    // A corner that turns inwards.
    ([P, Q, R, U], 12.0 + 13.5, &[]),
    ([P, Q, T, (11.0, 1.0)], 0.0, &[[P, Q]]),
    ([P, Q, P, Q], 0.0, &[[P, Q]]),
    ([P, P, Q, Q], 0.0, &[[P, Q]]),
    ([P, Q, Q, P], 0.0, &[[P, Q]]),
    ([P, P, P, P], 0.0, &[]),
];

#[test]
fn what_is_filled_of_a_solid_goes_by_its_outline() {
    for (corners, filled, lines) in CASES {
        let parts = solid_parts(&solid(corners));
        assert!((area(&parts.triangles) - filled).abs() < 1e-9, "{corners:?}: {parts:?}");
        assert_eq!(parts.lines.len(), lines.len(), "{corners:?}: {parts:?}");
        for line in lines {
            assert!(parts.lines.iter().any(|drawn| line.iter().all(|end| drawn.contains(&at(*end)))), "{corners:?}: {parts:?}");
        }
    }
}

/// Triangles and outlines hold the same area, and a bare line has no width.
#[test]
fn a_solid_is_drawn_by_its_parts() {
    for (corners, filled, lines) in CASES {
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Solid(Box::new(solid(corners)))).unwrap();
        let options = CompileOptions { skip_non_plot_layers: true, ..Default::default() };
        let scene = compile(&doc, &options);
        let triangles: Vec<_> = scene.fills.iter().flat_map(|fill| fill.triangles.as_chunks::<3>().0).copied().collect();
        assert!((area(&triangles) - filled).abs() < 1e-9, "{corners:?}");
        assert_eq!(scene.strokes.len(), lines.len(), "{corners:?}");
        assert!(scene.strokes.iter().all(|stroke| stroke.style.lineweight_mm == 0.0));

        let sheet = compile_with(&doc, &options, &SheetOptions { fills: FillMode::Outlines, ..Default::default() }).unwrap();
        let ring_area = |ring: &Vec<Vector3>| ring.iter().zip(ring.iter().cycle().skip(1)).map(|(a, b)| 0.5 * (a.x * b.y - b.x * a.y)).sum::<f64>();
        let outlined: f64 = sheet.fills.iter().flat_map(|fill| &fill.rings).map(ring_area).sum();
        assert!((outlined.abs() - filled).abs() < 1e-6, "{corners:?}: {outlined}");
        assert!(sheet.diagnostics.is_empty(), "{corners:?}: {:?}", sheet.diagnostics);
    }
}
