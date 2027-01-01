//! Culling and clipping should spend work on the picture, not on discarded
//! model geometry or on internal diagonals of a concave boundary.
#![cfg(feature = "render")]

use acadrust::entities::{Circle, EntityType, Line, LwPolyline, Text, Viewport};
use acadrust::render::{compile, compile_with, CompileOptions, DisplaySpace, SheetOptions, VERTEX_BUDGET_EXCEEDED};
use acadrust::types::{Vector2, Vector3};
use acadrust::{CadDocument, Handle};

fn viewport(doc: &mut CadDocument, clip_boundary_handle: Handle) {
    let mut viewport = Viewport::new();
    viewport.id = 2;
    viewport.width = 20.0;
    viewport.height = 20.0;
    viewport.view_height = 20.0;
    viewport.view_direction = Vector3::UNIT_Z;
    viewport.clip_boundary_handle = clip_boundary_handle;
    doc.add_entity_to_layout(EntityType::Viewport(Box::new(viewport)), "Layout1")
        .unwrap();
}

fn layout() -> CompileOptions {
    CompileOptions {
        space: DisplaySpace::Layout("Layout1".into()),
        ..Default::default()
    }
}

#[test]
fn geometry_outside_the_first_window_cannot_spend_its_budget() {
    let mut doc = CadDocument::new();
    for i in 0..32 {
        let x = 100.0 + f64::from(i);
        doc.add_entity(EntityType::Line(Line::from_coords(x, 0.0, 0.0, x, 1.0, 0.0)))
            .unwrap();
    }
    let visible = doc
        .add_entity(EntityType::Line(Line::from_coords(-20.0, 0.0, 0.0, 20.0, 0.0, 0.0)))
        .unwrap();
    viewport(&mut doc, Handle::NULL);
    let scene = compile(&doc, &CompileOptions { max_vertices: Some(16), ..layout() });
    assert!(
        !scene.skipped.iter().any(|item| item.reason == VERTEX_BUDGET_EXCEEDED),
        "the only model stroke that reaches the sheet costs two vertices"
    );
    let crossing = scene.strokes.iter().find(|s| s.source.handle == visible).unwrap();
    assert_eq!(crossing.points, [Vector3::new(-10.0, 0.0, 0.0), Vector3::new(10.0, 0.0, 0.0)]);
}

#[test]
fn the_first_window_does_not_tessellate_far_away_curves() {
    let mut doc = CadDocument::new();
    for i in 0..32 {
        let x = 100.0 + f64::from(i) * 2.0;
        doc.add_entity(EntityType::Circle(Circle::from_coords(x, 0.0, 0.0, 1.0))).unwrap();
    }
    let visible = doc
        .add_entity(EntityType::Line(Line::from_coords(-3.0, 0.0, 0.0, 3.0, 0.0, 0.0)))
        .unwrap();
    viewport(&mut doc, Handle::NULL);
    let scene = compile(&doc, &CompileOptions { max_vertices: Some(16), ..layout() });
    assert!(!scene.skipped.iter().any(|item| item.reason == VERTEX_BUDGET_EXCEEDED));
    assert!(scene.strokes.iter().any(|s| s.source.handle == visible));
}

#[test]
fn a_concave_window_does_not_cut_at_internal_diagonals() {
    let mut doc = CadDocument::new();
    let crossing = doc
        .add_entity(EntityType::Line(Line::from_coords(-20.0, -5.0, 0.0, 20.0, -5.0, 0.0)))
        .unwrap();
    let mut boundary = LwPolyline::from_points(vec![
        Vector2::new(-10.0, -10.0), Vector2::new(10.0, -10.0),
        Vector2::new(10.0, 0.0), Vector2::ZERO,
        Vector2::new(0.0, 10.0), Vector2::new(-10.0, 10.0),
    ]);
    boundary.is_closed = true;
    let clip = doc.add_entity_to_layout(EntityType::LwPolyline(boundary), "Layout1").unwrap();
    viewport(&mut doc, clip);
    let scene = compile(&doc, &layout());
    let cuts: Vec<_> = scene.strokes.iter().filter(|s| s.source.handle == crossing).collect();
    assert_eq!(cuts.len(), 1, "a continuous cut through the bottom arm became {} pieces", cuts.len());
    assert_eq!(cuts[0].points.first().unwrap().x, -10.0);
    assert_eq!(cuts[0].points.last().unwrap().x, 10.0);
}

#[test]
fn a_record_bound_window_charges_only_the_kept_strokes() {
    let mut doc = CadDocument::new();
    let mut boundary = LwPolyline::from_points(vec![
        Vector2::new(-10.0, -10.0), Vector2::new(10.0, -10.0),
        Vector2::new(10.0, 0.0), Vector2::ZERO,
        Vector2::new(0.0, 10.0), Vector2::new(-10.0, 10.0),
    ]);
    boundary.is_closed = true;
    boundary.common.invisible = true;
    let clip = doc.add_entity_to_layout(EntityType::LwPolyline(boundary), "Layout1").unwrap();
    viewport(&mut doc, clip);
    // These strokes are inside the window's box, but in the excluded notch.
    for i in 1..32 {
        let x = f64::from(i) / 4.0;
        doc.add_entity(EntityType::Line(Line::from_coords(x, 2.0, 0.0, x, 3.0, 0.0))).unwrap();
    }
    let visible = doc.add_entity(EntityType::Line(Line::from_coords(-20.0, -5.0, 0.0, 20.0, -5.0, 0.0))).unwrap();
    let result = compile_with(
        &doc, &CompileOptions { max_vertices: Some(16), ..layout() }, &SheetOptions::default(),
    ).unwrap();
    let mut strokes = result.scene.strokes.iter().filter(|s| s.source.handle == visible);
    let points = &strokes.next().expect("the line spans the visible arm").points;
    assert_eq!(points, &[Vector3::new(-10.0, -5.0, 0.0), Vector3::new(10.0, -5.0, 0.0)]);
    assert!(strokes.next().is_none());
}

#[test]
fn stroke_text_is_cut_by_a_viewport_with_no_font_file() {
    let mut doc = CadDocument::new();
    let text = Text::with_value("AB".repeat(25), Vector3::new(-16.0, 0.0, 0.0)).with_height(2.0);
    let record = doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
    viewport(&mut doc, Handle::NULL);
    let scene = compile(&doc, &layout());
    let points: Vec<_> = scene
        .strokes
        .iter()
        .filter(|s| s.source.handle == record)
        .flat_map(|s| &s.points)
        .collect();
    assert!(points.iter().any(|p| p.x < -5.0) && points.iter().any(|p| p.x > 5.0));
    assert!(points.iter().all(|p| p.x.abs() <= 10.0 + 1e-8 && p.y.abs() <= 10.0 + 1e-8));
}
