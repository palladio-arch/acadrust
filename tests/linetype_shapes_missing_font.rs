//! A complex linetype whose shapes come from an SHX file that is not
//! available must still draw its curve. The dashes are kept and the shapes
//! left out; a linetype made of shapes and gaps only, which would draw
//! nothing once its shapes are gone, is drawn continuous. The font is
//! reported in `Scene::missing_fonts`, not as a skipped entity.
#![cfg(feature = "render")]

use acadrust::entities::{EntityType, Line, LwPolyline};
use acadrust::render::{compile, compile_with, CompileOptions, DiagnosticKind, SheetOptions};
use acadrust::tables::{
    LineType, LineTypeComplexContent, LineTypeComplexData, LineTypeElement, TextStyle,
};
use acadrust::types::Vector2;
use acadrust::CadDocument;

/// Adds a shape-file text style for `font_file` and returns its handle.
/// Shape-file styles have no name in real drawings.
fn shape_style(doc: &mut CadDocument, name: &str, font_file: &str) -> acadrust::types::Handle {
    let mut style = TextStyle::new(name);
    style.handle = doc.allocate_handle();
    style.font_file = font_file.to_string();
    style.is_shape_file = true;
    let handle = style.handle;
    doc.text_styles.add(style).unwrap();
    handle
}

fn shape_mark(length: f64, style: acadrust::types::Handle) -> LineTypeElement {
    let mut element = LineTypeElement {
        length,
        complex: None,
    };
    element.complex = Some(LineTypeComplexData {
        content: LineTypeComplexContent::Shape { shape_number: 132 },
        style_handle: style,
        scale: 0.5,
        ..LineTypeComplexData::default()
    });
    element
}

fn add_linetype(doc: &mut CadDocument, name: &str, elements: Vec<LineTypeElement>) {
    let mut linetype = LineType::new(name);
    linetype.pattern_length = elements.iter().map(|element| element.length.abs()).sum();
    linetype.elements = elements;
    doc.line_types.add(linetype).unwrap();
}

fn line(doc: &mut CadDocument, linetype: &str, length: f64) {
    let mut line = Line::from_coords(0.0, 0.0, 0.0, length, 0.0, 0.0);
    line.common.linetype = linetype.to_string();
    doc.add_entity(EntityType::Line(line)).unwrap();
}

fn font_skips(scene: &acadrust::render::Scene) -> Vec<String> {
    scene
        .skipped
        .iter()
        .filter(|entry| entry.reason.contains("font"))
        .map(|entry| format!("{}: {}", entry.kind, entry.reason))
        .collect()
}

#[test]
fn an_unavailable_number_in_a_loaded_shape_font_keeps_the_line_and_is_reported() {
    let mut doc = CadDocument::new();
    let style = shape_style(&mut doc, "SHAPES", "shapes.shp");
    let mut missing = shape_mark(-1.0, style);
    missing.complex.as_mut().unwrap().content = LineTypeComplexContent::Shape { shape_number: 133 };
    add_linetype(&mut doc, "MISSING", vec![missing.clone(), LineTypeElement::space(1.0)]);
    add_linetype(&mut doc, "MIXED", vec![LineTypeElement::dash(2.0), missing, shape_mark(-1.0, style)]);
    let handles = ["MISSING", "MIXED"].map(|name| {
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 8.0, 0.0, 0.0);
        line.common.linetype = name.into();
        doc.add_entity(EntityType::Line(line)).unwrap()
    });
    let options = CompileOptions {
        font_files: vec![("shapes.shp".into(), b"*0,4,TEST\n6,2,0,0\n*132,6,MARK\n1,8,(0,6),2,0\n".to_vec())],
        ..Default::default()
    };
    let result = compile_with(&doc, &options, &SheetOptions::default()).unwrap();
    let strokes = |handle| result.scene.strokes.iter().filter(move |s| s.source.handle == handle);
    let continuous: Vec<_> = strokes(handles[0]).collect();
    assert_eq!(continuous.len(), 1);
    assert!((continuous[0].points[1].x - 8.0).abs() < 1e-9);
    assert!(strokes(handles[1]).any(|stroke| stroke.points.iter().all(|p| p.y.abs() < 1e-9)));
    assert!(strokes(handles[1]).any(|stroke| stroke.points.iter().any(|p| p.y.abs() > 1e-9)));
    for handle in handles {
        assert!(result.diagnostics.iter().any(|entry| entry.source.object.handle == handle
            && entry.kind == DiagnosticKind::FontStandIn));
    }
    assert!(result.scene.missing_fonts.is_empty(), "the file loaded successfully");
}

#[test]
fn a_zero_declared_pattern_length_draws_continuous_even_with_dashes() {
    let mut doc = CadDocument::new();
    add_linetype(&mut doc, "ZERO", vec![LineTypeElement::dash(2.0), LineTypeElement::space(1.0)]);
    doc.line_types.get_mut("ZERO").unwrap().pattern_length = 0.0;
    line(&mut doc, "ZERO", 12.0);
    let scene = compile(&doc, &CompileOptions::default());
    let [stroke] = scene.strokes.as_slice() else { panic!("expected one unbroken stroke"); };
    assert!(!stroke.dot && stroke.pattern.is_none());
    assert!((stroke.points[1].x - 12.0).abs() < 1e-9);
}

#[test]
fn dashes_are_kept_when_the_shape_font_is_missing() {
    // Dash 2, shape on a gap of 1, gap 1: period 4, five repeats on 20.
    let mut doc = CadDocument::new();
    let style = shape_style(&mut doc, "SHAPES_1", "missing_shapes.shx");
    add_linetype(
        &mut doc,
        "FENCE",
        vec![
            LineTypeElement::dash(2.0),
            shape_mark(-1.0, style),
            LineTypeElement::space(1.0),
        ],
    );
    line(&mut doc, "FENCE", 20.0);
    let scene = compile(&doc, &CompileOptions::default());
    assert_eq!(font_skips(&scene), Vec::<String>::new());
    // Alignment A shares the first dash between the two ends. Missing
    // shapes must leave the four interior dashes and both end caps intact.
    let spans = [(0.0, 1.0), (3.0, 5.0), (7.0, 9.0), (11.0, 13.0), (15.0, 17.0), (19.0, 20.0)];
    assert_eq!(scene.strokes.len(), spans.len());
    for (stroke, (start, end)) in scene.strokes.iter().zip(spans) {
        assert!(!stroke.dot);
        assert!((stroke.points[0].x - start).abs() < 1e-9);
        assert!((stroke.points[1].x - end).abs() < 1e-9);
        assert!(stroke.points.iter().all(|point| point.y.abs() < 1e-9));
    }
    assert_eq!(scene.missing_fonts, vec!["missing_shapes.shx".to_string()]);
}

#[test]
fn shapes_only_linetype_is_drawn_continuous_when_the_font_is_missing() {
    let mut doc = CadDocument::new();
    let style = shape_style(&mut doc, "", "missing_shapes.shx");
    add_linetype(
        &mut doc,
        "MARKS",
        vec![shape_mark(-0.5, style), LineTypeElement::space(0.5)],
    );
    let mut poly = LwPolyline::from_points(vec![
        Vector2::new(0.0, 0.0),
        Vector2::new(10.0, 0.0),
        Vector2::new(10.0, 10.0),
    ]);
    poly.common.linetype = "MARKS".to_string();
    let handle = doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
    for bulge in [0.0, 0.5] {
        let Some(EntityType::LwPolyline(poly)) = doc.get_entity_mut(handle) else {
            panic!("the polyline fixture");
        };
        poly.vertices[0].bulge = bulge;
        let scene = compile(&doc, &CompileOptions::default());
        assert_eq!(font_skips(&scene), Vec::<String>::new());
        assert_eq!(scene.strokes.len(), 1, "one continuous stroke at bulge {bulge}");
        let stroke = &scene.strokes[0];
        assert_eq!(stroke.points.first().map(|p| (p.x, p.y)), Some((0.0, 0.0)));
        assert_eq!(stroke.points.last().map(|p| (p.x, p.y)), Some((10.0, 10.0)));
        if bulge > 0.0 {
            assert!(stroke.curves.iter().any(|curve| matches!(curve, acadrust::render::Curve::Elliptic { .. })));
        }
        assert_eq!(scene.missing_fonts, vec!["missing_shapes.shx".to_string()]);
    }
}

#[test]
fn dot_and_shapes_linetype_is_drawn_continuous_when_the_font_is_missing() {
    // The usual shape linetype: a dot, then shapes on the gaps. Without
    // its shapes it would draw a sparse row of dots.
    let mut doc = CadDocument::new();
    let style = shape_style(&mut doc, "", "missing_shapes.shx");
    add_linetype(
        &mut doc,
        "ZIGZAG",
        vec![
            LineTypeElement::dot(),
            shape_mark(-0.2, style),
            shape_mark(-0.4, style),
            LineTypeElement::space(0.2),
        ],
    );
    line(&mut doc, "ZIGZAG", 100.0);
    let scene = compile(&doc, &CompileOptions::default());
    assert_eq!(font_skips(&scene), Vec::<String>::new());
    assert_eq!(scene.strokes.len(), 1, "one continuous stroke");
    assert!(!scene.strokes[0].dot);
    assert!((scene.strokes[0].points[1].x - 100.0).abs() < 1e-9);
}

#[test]
fn dotted_linetype_without_shapes_stays_dotted() {
    let mut doc = CadDocument::new();
    add_linetype(
        &mut doc,
        "DOTS",
        vec![LineTypeElement::dot(), LineTypeElement::space(1.0)],
    );
    line(&mut doc, "DOTS", 10.0);
    let scene = compile(&doc, &CompileOptions::default());
    assert!(scene.strokes.len() > 1);
    assert!(scene.strokes.iter().all(|stroke| stroke.dot));
    assert!(scene.missing_fonts.is_empty());
}

#[test]
fn missing_font_is_reported_once() {
    let mut doc = CadDocument::new();
    let style = shape_style(&mut doc, "SHAPES_1", "Missing_Shapes.SHX");
    add_linetype(
        &mut doc,
        "FENCE",
        vec![LineTypeElement::dash(2.0), shape_mark(-1.0, style)],
    );
    for y in [0.0, 1.0, 2.0] {
        let mut line = Line::from_coords(0.0, y, 0.0, 30.0, y, 0.0);
        line.common.linetype = "FENCE".into();
        doc.add_entity(EntityType::Line(line)).unwrap();
    }
    let scene = compile(&doc, &CompileOptions::default());
    assert_eq!(font_skips(&scene), Vec::<String>::new());
    for y in [0.0, 1.0, 2.0] {
        let ink = scene.strokes.iter().filter(|stroke| (stroke.points[0].y - y).abs() < 1e-9);
        assert!(ink.clone().any(|stroke| stroke.points[0].x.abs() < 1e-9));
        assert!(ink.clone().any(|stroke| (stroke.points[1].x - 30.0).abs() < 1e-9));
        assert!(ink.clone().all(|stroke| !stroke.dot));
    }
    assert_eq!(scene.missing_fonts, vec!["missing_shapes.shx".to_string()]);
}
