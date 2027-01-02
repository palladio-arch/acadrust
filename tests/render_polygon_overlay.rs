#![cfg(feature = "render")]

use acadrust::entities::{BoundaryEdge, BoundaryPath, EntityType, Hatch, HatchPattern, HatchPatternLine, LwPolyline, PolylineEdge, Solid, Viewport};
use acadrust::render::{compile, compile_with, CompileOptions, DiagnosticKind, DisplaySpace, FillMode, Scene, SheetOptions};
use acadrust::{CadDocument, Handle, Vector2, Vector3};

fn layout() -> CompileOptions {
    CompileOptions { space: DisplaySpace::Layout("Layout1".into()), ..Default::default() }
}

fn viewport(doc: &mut CadDocument, angle: f64) {
    let mut view = Viewport::with_size(Vector3::new(100.0, 80.0, 0.0), 120.0, 90.0);
    view.id = 2;
    view.view_direction = Vector3::UNIT_Z;
    view.view_height = 12.0;
    view.view_center = Vector3::new(8.0, 9.0, 0.0);
    view.twist_angle = angle;
    doc.add_entity_to_layout(EntityType::Viewport(Box::new(view)), "Layout1").unwrap();
}

fn path(ring: Vec<Vector2>) -> BoundaryPath {
    let mut path = BoundaryPath::new();
    path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(ring, true)));
    path
}

fn patterned(ring: Vec<Vector2>) -> Hatch {
    let angle = 0.7_f64;
    let mut pattern = HatchPattern::new("LINES");
    pattern.lines.push(HatchPatternLine { angle, base_point: Vector2::ZERO,
        offset: Vector2::new(-angle.sin(), angle.cos()), dash_lengths: Vec::new() });
    let mut hatch = Hatch::with_pattern(pattern);
    hatch.paths.push(path(ring));
    hatch
}

fn unoptimized_hatch_length(doc: &mut CadDocument, handle: Handle) -> f64 {
    let Some(EntityType::Hatch(hatch)) = doc.get_entity_mut(handle) else { panic!("patterned hatch"); };
    // This disjoint path is out of view, but disables the single-path crop.
    hatch.paths.push(path(vec![Vector2::new(-90.0, -90.0), Vector2::new(-89.9, -90.0), Vector2::new(-90.0, -89.9)]));
    stroke_length(&compile(doc, &layout()), handle)
}

fn stroke_length(scene: &Scene, handle: Handle) -> f64 {
    scene.strokes.iter().filter(|stroke| stroke.source.handle == handle)
        .flat_map(|stroke| stroke.points.windows(2)).map(|pair| (pair[1] - pair[0]).length()).sum()
}

fn v3(p: Vector2) -> Vector3 { Vector3::new(p.x, p.y, 0.0) }
fn cross(a: Vector3, b: Vector3, p: Vector3) -> f64 { (b - a).cross(&(p - a)).z }
fn area(ring: &[Vector3]) -> f64 {
    ring.iter().copied().zip(ring.iter().copied().cycle().skip(1))
        .map(|(a, b)| a.cross(&b).z * 0.5).sum()
}

#[test]
fn moving_ink_through_a_straight_or_turning_window_does_not_lose_fragments() {
    let mut failures = Vec::new();
    for twist in [0.0, 0.0031] {
        for sample in 0..1000 {
            let mut doc = CadDocument::new();
            let x = 0.013 * f64::from(sample);
            let ring = vec![Vector2::new(1.0 + x, 2.0), Vector2::new(21.0 + x, 7.0),
                Vector2::new(18.0 + x, 20.0), Vector2::new(-3.0 + x, 14.0)];
            let pattern = doc.add_entity(EntityType::Hatch(Box::new(patterned(ring.clone())))).unwrap();
            let triangle = Solid::triangle(v3(ring[0]), v3(ring[1]), v3(ring[2]));
            let solid = doc.add_entity(EntityType::Solid(Box::new(triangle))).unwrap();
            let mut hatch = Hatch::solid();
            hatch.paths.push(path(ring));
            let fill = doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
            viewport(&mut doc, twist * f64::from(sample));
            let old = compile_with(&doc, &layout(), &SheetOptions::default()).unwrap();
            let outlines = compile_with(&doc, &layout(), &SheetOptions { fills: FillMode::Outlines, ..Default::default() }).unwrap();
            for handle in [solid, fill] {
                let expected: f64 = old.scene.fills.iter().filter(|f| f.source.handle == handle)
                    .flat_map(|f| f.triangles.as_chunks::<3>().0.iter()).map(|t| cross(t[0], t[1], t[2]).abs() * 0.5).sum();
                let actual: f64 = outlines.fills.iter().filter(|f| outlines.source(f.order).unwrap().object.handle == handle)
                    .flat_map(|f| &f.rings).map(|ring| area(ring)).sum();
                if (expected - actual.abs()).abs() > 1e-3 * expected.max(1.0) {
                    failures.push((sample, twist, handle, actual, expected));
                }
            }
            let actual = stroke_length(&old.scene, pattern);
            let expected = unoptimized_hatch_length(&mut doc, pattern);
            if (expected - actual).abs() > 1e-3 * expected.max(1.0) {
                failures.push((sample, twist, pattern, actual, expected));
            }
        }
    }
    assert!(failures.is_empty(), "{} mismatches; first: {:?}", failures.len(), failures.first());
}

#[test]
fn an_unrepresentable_outline_keeps_the_triangles_and_names_the_solid() {
    let mut doc = CadDocument::new();
    let x = 2.0_f64.powi(501);
    let side = 2.0_f64.powi(460);
    let solid = Solid::triangle(Vector3::new(x, 0.0, 0.0), Vector3::new(x + side, side, 0.0), Vector3::new(x, side, 0.0));
    let handle = doc.add_entity(EntityType::Solid(Box::new(solid))).unwrap();
    let sheet = compile_with(&doc, &CompileOptions::default(), &SheetOptions {
        fills: FillMode::Outlines, ..Default::default()
    }).unwrap();
    assert!(sheet.scene.fills.iter().any(|fill| fill.source.handle == handle));
    assert!(sheet.diagnostics.iter().any(|d| d.kind == DiagnosticKind::ClipStandIn && d.source.object.handle == handle));
}

fn contains_triangle(t: &[Vector3], p: Vector3) -> bool {
    let sides = [cross(t[0], t[1], p), cross(t[1], t[2], p), cross(t[2], t[0], p)];
    sides.iter().all(|s| *s > 1e-8) || sides.iter().all(|s| *s < -1e-8)
}

fn winding(ring: &[Vector3], p: Vector3) -> i32 {
    ring.iter().copied().zip(ring.iter().copied().cycle().skip(1)).map(|(a, b)| {
        if a.y <= p.y && p.y < b.y && cross(a, b, p) > 0.0 { 1 }
        else if b.y <= p.y && p.y < a.y && cross(a, b, p) < 0.0 { -1 }
        else { 0 }
    }).sum()
}

#[test]
fn random_crossings_and_overlaps_preserve_the_triangle_ink() {
    let mut state = 971_u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as f64 / (1_u64 << 53) as f64
    };
    let mut failures = Vec::new();
    for sample in 0..150 {
        let mut doc = CadDocument::new();
        let ring: Vec<_> = (0..7).map(|_| Vector2::new(24.0 * next() - 4.0, 24.0 * next() - 4.0)).collect();
        let pattern = doc.add_entity(EntityType::Hatch(Box::new(patterned(ring.clone())))).unwrap();
        let mut hatch = Hatch::solid();
        hatch.paths.push(path(ring.clone()));
        let fill = doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
        let mut band = LwPolyline::from_points(ring);
        band.constant_width = 1.75;
        band.is_closed = true;
        let band = doc.add_entity(EntityType::LwPolyline(band)).unwrap();
        viewport(&mut doc, 3.0 * next());
        let old = compile_with(&doc, &layout(), &SheetOptions::default()).unwrap();
        let outlines = compile_with(&doc, &layout(), &SheetOptions { fills: FillMode::Outlines, ..Default::default() }).unwrap();
        for handle in [fill, band] {
            let triangles: Vec<_> = old.scene.fills.iter().filter(|f| f.source.handle == handle)
                .flat_map(|f| f.triangles.as_chunks::<3>().0.iter()).collect();
            let rings: Vec<_> = outlines.fills.iter().filter(|f| outlines.source(f.order).unwrap().object.handle == handle)
                .flat_map(|f| &f.rings).collect();
            for u in 0..17 {
                for v in 0..13 {
                    let p = Vector3::new(40.0 + (f64::from(u) + 0.47) * 120.0 / 17.0,
                        35.0 + (f64::from(v) + 0.53) * 90.0 / 13.0, 0.0);
                    if triangles.iter().any(|t| (0..3).any(|i| cross(t[i], t[(i + 1) % 3], p).abs() < 1e-7)) { continue; }
                    let expected = triangles.iter().copied().any(|t| contains_triangle(t, p));
                    let actual = rings.iter().map(|ring| winding(ring, p)).sum::<i32>() != 0;
                    if actual != expected {
                        failures.push((sample, handle, p));
                    }
                }
            }
        }
        let actual = stroke_length(&old.scene, pattern);
        let expected = unoptimized_hatch_length(&mut doc, pattern);
        if (expected - actual).abs() > 1e-3 * expected.max(1.0) {
            failures.push((sample, pattern, Vector3::new(actual, expected, 0.0)));
        }
    }
    assert!(failures.is_empty(), "{} mismatches; first: {:?}", failures.len(), failures.first());
}
