//! Callers can count substitutions and omissions without parsing prose.
#![cfg(feature = "render")]

use acadrust::entities::{
    BoundaryEdge, BoundaryPath, Circle, EntityType, Hatch, HatchPattern, HatchPatternLine, Line,
    PolylineEdge, Text, Viewport,
};
use acadrust::render::{
    compile, compile_with, CompileOptions, DiagnosticKind, DisplaySpace, FillMode, FillRule, RecordId,
    SheetOptions, ViewportProjection,
};
use acadrust::types::{Handle, Vector2, Vector3};
use acadrust::{CadDocument, Layer};

fn square(low: f64, high: f64) -> BoundaryPath {
    let mut boundary = BoundaryPath::new();
    boundary.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(vec![
        Vector2::new(low, low), Vector2::new(high, low),
        Vector2::new(high, high), Vector2::new(low, high),
    ], true)));
    boundary
}

#[test]
fn layer_omissions_are_opt_in_but_substitutions_name_kind_and_object() {
    let mut doc = CadDocument::new();
    let mut layer = Layer::new("INTERNAL-LAYER-NAME");
    layer.flags.off = true;
    doc.layers.add(layer).unwrap();
    let mut hidden = Vec::new();
    for i in 0..64 {
        let x = f64::from(i);
        let mut line = Line::from_coords(x, 0.0, 0.0, x, 1.0, 0.0);
        line.common.layer = "INTERNAL-LAYER-NAME".into();
        hidden.push(doc.add_entity(EntityType::Line(line)).unwrap());
    }
    doc.text_styles.get_mut("Standard").unwrap().font_file = "unsupplied-font.ttf".into();
    let text = doc.add_entity(EntityType::Text(Box::new(Text::with_value("AB", Vector3::ZERO).with_height(2.0)))).unwrap();
    let mut pattern = HatchPattern::new("FINE");
    pattern.lines.push(HatchPatternLine {
        angle: 0.0,
        base_point: Vector2::ZERO,
        offset: Vector2::new(0.0, 0.25),
        dash_lengths: Vec::new(),
    });
    let mut hatch = Hatch::with_pattern(pattern);
    hatch.paths.push(square(0.0, 10.0));
    let hatch = doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
    let display = CompileOptions { max_hatch_pattern_lines: Some(2), ..Default::default() };
    for list_hidden in [false, true] {
        let options = SheetOptions { list_hidden, ..Default::default() };
        let result = compile_with(&doc, &display, &options).unwrap();
        let diagnostics = &result.diagnostics;
        let ids = |kind| diagnostics.iter().filter(move |d| d.kind == kind).map(|d| d.source.object.handle).collect::<Vec<_>>();
        assert_eq!(ids(DiagnosticKind::LayerOff), if list_hidden { hidden.clone() } else { Vec::new() });
        for (kind, handle, entity_kind) in [(DiagnosticKind::FontStandIn, text, "Text"), (DiagnosticKind::HatchSolidStandIn, hatch, "Hatch")] {
            assert_eq!(ids(kind), [handle]);
            assert!(diagnostics.iter().any(|d| d.kind == kind && d.entity_kind == entity_kind && d.source.record == Some(RecordId { drawing: options.root, handle })));
        }
        assert!(result.scene.skipped.is_empty() && result.scene.fallbacks.is_empty());
        assert!(result.scene.strokes.iter().all(|s| !hidden.contains(&s.source.handle)));
    }
}

fn window(doc: &mut CadDocument, boundary: Handle) -> Handle {
    let mut viewport = Viewport::new();
    viewport.id = 2;
    viewport.width = 12.0;
    viewport.height = 12.0;
    viewport.view_height = 12.0;
    viewport.view_direction = Vector3::UNIT_Z;
    viewport.clip_boundary_handle = boundary;
    doc.add_entity_to_layout(EntityType::Viewport(Box::new(viewport)), "Layout1").unwrap()
}

fn sheet() -> CompileOptions {
    CompileOptions { space: DisplaySpace::Layout("Layout1".into()), ..Default::default() }
}

#[test]
fn an_unsupported_window_boundary_reports_the_rectangular_stand_in() {
    let mut doc = CadDocument::new();
    let edge = doc.add_entity_to_layout(EntityType::Line(Line::from_coords(-5.0, 0.0, 0.0, 5.0, 0.0, 0.0)), "Layout1").unwrap();
    let view = window(&mut doc, edge);
    let options = SheetOptions::default();
    let result = compile_with(&doc, &sheet(), &options).unwrap();
    let diagnostic = result.diagnostics.iter().find(|d| d.kind == DiagnosticKind::ClipStandIn).unwrap();
    assert_eq!(diagnostic.source.object, RecordId { drawing: options.root, handle: view });
    assert_eq!(result.viewports[0].boundary.polygon.len(), 4);
}

#[test]
fn a_circular_window_exposes_its_cut_ring_and_marks_a_nonplan_projection() {
    let mut doc = CadDocument::new();
    let circle = doc.add_entity_to_layout(
        EntityType::Circle(Circle::from_coords(0.0, 0.0, 0.0, 4.0)), "Layout1",
    ).unwrap();
    let handle = window(&mut doc, circle);
    let Some(EntityType::Viewport(view)) = doc.get_entity_mut(handle) else { panic!("the window"); };
    view.view_direction = Vector3::new(0.0, 1.0, 1.0);
    let result = compile_with(&doc, &sheet(), &SheetOptions::default()).unwrap();
    assert_eq!(result.viewports.len(), 1);
    let window = &result.viewports[0];
    assert!(matches!(window.projection, ViewportProjection::NonPlan));
    let ring = &window.boundary.polygon;
    assert!(ring.len() > 4);
    assert!(ring.iter().all(|p| (p.x.hypot(p.y) - 4.0).abs() < 1e-7));
    assert!(!result.diagnostics.iter().any(|d| d.kind == DiagnosticKind::ClipStandIn));
}

#[test]
fn a_window_outline_cuts_on_an_off_layer_but_not_on_a_frozen_one() {
    for frozen in [false, true] {
        let mut doc = CadDocument::new();
        let mut layer = Layer::new("OUTLINE");
        if frozen { layer.freeze(); } else { layer.turn_off(); }
        doc.layers.add(layer).unwrap();
        let line = doc.add_entity(EntityType::Line(Line::from_coords(-20.0, 0.0, 0.0, 20.0, 0.0, 0.0))).unwrap();
        let mut outline = Circle::from_coords(0.0, 0.0, 0.0, 4.0);
        outline.common.layer = "OUTLINE".into();
        let outline = doc.add_entity_to_layout(EntityType::Circle(outline), "Layout1").unwrap();
        window(&mut doc, outline);
        let bound = compile_with(&doc, &sheet(), &SheetOptions::default()).unwrap();
        assert!(!bound.diagnostics.iter().any(|d| d.kind == DiagnosticKind::ClipStandIn));
        for scene in [compile(&doc, &sheet()), bound.scene] {
            let reach = scene.strokes.iter().filter(|stroke| stroke.source.handle == line)
                .flat_map(|stroke| &stroke.points).map(|p| p.x).fold(0.0, f64::max);
            assert!((reach - if frozen { 6.0 } else { 4.0 }).abs() < 1e-6, "frozen {frozen}: ink to {reach}");
        }
    }
}

#[test]
fn source_lookup_does_not_expose_an_entirely_clipped_rank() {
    let mut doc = CadDocument::new();
    // The bounding box overlaps the sheet window, but the ink passes
    // diagonally outside its upper-right corner.
    let clipped = doc.add_entity(EntityType::Line(Line::from_coords(5.0, 8.0, 0.0, 8.0, 5.0, 0.0))).unwrap();
    let drawn = doc.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 2.0, 0.0, 0.0))).unwrap();
    window(&mut doc, Handle::NULL);
    let result = compile_with(&doc, &sheet(), &SheetOptions::default()).unwrap();
    let kept = result.scene.strokes.iter().find(|stroke| stroke.source.handle == drawn).unwrap();
    assert_eq!(result.source(kept.order).unwrap().object.handle, drawn);
    assert!((1..kept.order).filter_map(|rank| result.source(rank)).all(|source| source.object.handle != clipped));
}

fn winding(ring: &[Vector3], p: Vector2) -> i32 {
    let mut winding = 0;
    for (a, b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
        let cross = (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
        if a.y <= p.y && p.y < b.y && cross > 0.0 { winding += 1; }
        if b.y <= p.y && p.y < a.y && cross < 0.0 { winding -= 1; }
    }
    winding
}

#[test]
fn a_clipped_solid_hatch_has_one_outline_with_a_hole_and_no_triangle_seams() {
    let mut doc = CadDocument::new();
    let mut hatch = Hatch::solid();
    hatch.paths.extend([square(-10.0, 10.0), square(-2.0, 2.0)]);
    let handle = doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
    window(&mut doc, Handle::NULL);
    let result = compile_with(&doc, &sheet(), &SheetOptions { fills: FillMode::Outlines, ..Default::default() }).unwrap();
    let fills: Vec<_> = result.fills.iter().filter(|f| result.source(f.order).unwrap().object.handle == handle).collect();
    assert_eq!(fills.len(), 1);
    let fill = fills[0];
    assert_eq!(fill.rings.len(), 2);
    assert!(fill.rings.iter().flatten().all(|p| p.x.abs() <= 6.0 + 1e-9 && p.y.abs() <= 6.0 + 1e-9));
    let covers = |x, y| {
        let n: i32 = fill.rings.iter().map(|r| winding(r, Vector2::new(x, y))).sum();
        match fill.rule { FillRule::EvenOdd => n.rem_euclid(2) != 0, FillRule::NonZero => n != 0 }
    };
    assert!(covers(5.0, 5.0));
    assert!(!covers(0.0, 0.0));
    assert!(!covers(7.0, 0.0));
}

#[test]
fn a_stroke_whose_width_reaches_over_a_window_outline_is_left_to_the_caller_on_request() {
    use acadrust::types::LineWeight;
    let mut doc = CadDocument::new();
    doc.header.measurement = 1;
    for object in doc.objects.values_mut() {
        if let acadrust::objects::ObjectType::Layout(layout) = object { layout.plot_flags.print_lineweights = true; }
    }
    // The window is a circle of 4. Each line stands at x, 2.0 mm or a hairline wide.
    let mut line = |x: f64, weight| {
        let mut line = Line::from_coords(x, -9.0, 0.0, x, 9.0, 0.0);
        line.common.line_weight = weight;
        doc.add_entity(EntityType::Line(line)).unwrap()
    };
    let [within, over, near, far, thin] = [(0.0, 200), (3.5, 200), (4.5, 200), (5.5, 200), (4.5, 0)]
        .map(|(x, weight)| line(x, LineWeight::Value(weight)));
    let outline = doc.add_entity_to_layout(EntityType::Circle(Circle::from_coords(0.0, 0.0, 0.0, 4.0)), "Layout1").unwrap();
    window(&mut doc, outline);
    let options = CompileOptions { skip_non_plot_layers: true, ..sheet() };
    for keep_overhang in [false, true] {
        let result = compile_with(&doc, &options, &SheetOptions { keep_overhang, ..SheetOptions::default() }).unwrap();
        let reach = |handle| result.scene.strokes.iter().filter(|stroke| stroke.source.handle == handle)
            .flat_map(|stroke| &stroke.points).map(|p| p.y).reduce(f64::max);
        let whole = |handle| reach(handle).is_some_and(|y| (y - 9.0).abs() < 1e-9);
        assert_eq!([within, over, near].map(whole), [keep_overhang; 3]);
        assert_eq!([near, far, thin].map(|handle| reach(handle).is_some()), [keep_overhang, false, false]);
    }
}
