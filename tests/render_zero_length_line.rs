//! A LINE whose two ends coincide is drawn by AutoCAD as a dot, like a POINT
//! in the default display mode. It must not vanish from the compiled scene.
#![cfg(feature = "render")]

use acadrust::entities::{EntityType, Line};
use acadrust::render::{compile, CompileOptions};
use acadrust::CadDocument;

#[test]
fn a_zero_length_line_draws_a_dot() {
    let mut doc = CadDocument::new();
    let handle = doc
        .add_entity(EntityType::Line(Line::from_coords(3.0, 4.0, 0.0, 3.0, 4.0, 0.0)))
        .unwrap();
    let scene = compile(&doc, &CompileOptions::default());
    let strokes: Vec<_> = scene.strokes.iter().filter(|s| s.source.handle == handle).collect();
    assert_eq!(strokes.len(), 1, "one dot, got {:?}", scene.strokes);
    assert!(strokes[0].dot);
    assert!(strokes[0].points.iter().all(|p| (p.x - 3.0).abs() < 1e-12 && (p.y - 4.0).abs() < 1e-12));
}

#[test]
fn an_ordinary_line_is_not_a_dot() {
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0)))
        .unwrap();
    let scene = compile(&doc, &CompileOptions::default());
    assert_eq!(scene.strokes.len(), 1);
    assert!(!scene.strokes[0].dot);
}

/// A polyline whose vertices are all one point is plotted as the same dot.
#[test]
fn a_polyline_of_one_point_draws_a_dot() {
    use acadrust::entities::{LwPolyline, Polyline3D};
    use acadrust::types::{LineWeight, Vector2, Vector3};
    let mut flat = LwPolyline::from_points(vec![Vector2::new(3.0, 4.0); 2]);
    flat.common.line_weight = LineWeight::from_value(100);
    let mut spatial = Polyline3D::from_points(vec![Vector3::new(3.0, 4.0, 0.0); 3]);
    spatial.common.line_weight = LineWeight::from_value(100);
    for entity in [EntityType::LwPolyline(flat), EntityType::Polyline3D(Box::new(spatial))] {
        let mut doc = CadDocument::new();
        doc.add_entity(entity).unwrap();
        for skip_non_plot_layers in [false, true] {
            let scene = compile(&doc, &CompileOptions { skip_non_plot_layers, ..Default::default() });
            let [stroke] = &scene.strokes[..] else { panic!("one dot, got {:?}", scene.strokes) };
            assert!(stroke.dot);
            assert_eq!(stroke.points, [Vector3::new(3.0, 4.0, 0.0)]);
        }
    }
}
