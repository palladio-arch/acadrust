#![cfg(feature = "render")]

use acadrust::entities::{Circle, EntityType, Insert, Line, LwPolyline, Solid, Viewport};
use acadrust::render::{
    compile_with, CompileLimit, CompileOptions, Curve, DiagnosticKind, DisplaySpace, DrawingId,
    DrawingInput, FillMode, RecordId, SheetOptions, SheetResources, Showing,
};
use acadrust::tables::{BlockRecord, LineType, LineTypeComplexContent, LineTypeComplexData, LineTypeElement, TextStyle};
use acadrust::{CadDocument, Handle, Vector2, Vector3};

fn layout() -> CompileOptions {
    CompileOptions { space: DisplaySpace::Layout("Layout1".into()), ..Default::default() }
}

fn window() -> Viewport {
    let mut window = Viewport::new();
    window.id = 2;
    window.width = 20.0;
    window.height = 20.0;
    window.view_height = 20.0;
    window.view_direction = Vector3::UNIT_Z;
    window
}

fn solid(doc: &mut CadDocument, z: f64) -> Handle {
    doc.add_entity(EntityType::Solid(Box::new(Solid::new(
        Vector3::new(0.0, 0.0, z), Vector3::new(1.0, 0.0, z),
        Vector3::new(0.0, 1.0, z), Vector3::new(0.0, 1.0, z),
    )))).unwrap()
}

fn id(handle: Handle) -> RecordId {
    RecordId { drawing: DrawingId(0), handle }
}

#[test]
fn viewport_depth_keeps_the_intersection_and_hides_both_fill_forms() {
    let mut doc = CadDocument::new();
    let mut viewport = window();
    viewport.status.front_clipping = true;
    viewport.status.back_clipping = true;
    viewport.front_clip_z = 1.0;
    viewport.back_clip_z = -1.0;
    let view = doc.add_entity_to_layout(EntityType::Viewport(Box::new(viewport)), "Layout1").unwrap();
    let through = doc.add_entity(EntityType::Line(Line::from_coords(-5.0, 0.0, -5.0, 5.0, 0.0, 5.0))).unwrap();
    let one_end = doc.add_entity(EntityType::Line(Line::from_coords(0.0, 2.0, 0.0, 5.0, 2.0, 5.0))).unwrap();
    let visible = solid(&mut doc, 0.0);
    solid(&mut doc, 5.0);
    let a = Vector3::new(-4.0, -4.0, 0.0);
    let b = Vector3::new(-6.0, -4.0, 2.0);
    let c = Vector3::new(-4.0, -6.0, 2.0);
    doc.add_entity(EntityType::Solid(Box::new(Solid::new(a, b, c, c)))).unwrap();
    for (mode, expected) in [(FillMode::Triangles, (1, 0)), (FillMode::Outlines, (0, 1))] {
        let result = compile_with(&doc, &layout(), &SheetOptions { fills: mode, ..Default::default() }).unwrap();
        for (handle, start, end) in [(through, -1.0, 1.0), (one_end, 0.0, 1.0)] {
            let stroke = result.scene.strokes.iter().find(|s| s.source.handle == handle).expect("visible line interval");
            assert!((stroke.points[0].x - start).abs() < 1e-9);
            assert!((stroke.points.last().unwrap().x - end).abs() < 1e-9);
            assert_eq!(result.source(stroke.order).unwrap().showing, Showing::Viewport(id(view)));
        }
        assert!(!result.scene.fills.is_empty() || !result.fills.is_empty());
        assert!(result.scene.fills.iter().map(|fill| fill.order).chain(result.fills.iter().map(|fill| fill.order))
            .all(|order| result.source(order).unwrap().object == id(visible)));
        assert_eq!((result.scene.fills.len(), result.fills.len()), expected);
        assert!(result.diagnostics.iter().any(|diagnostic| {
            diagnostic.source.object == id(view) && diagnostic.kind == DiagnosticKind::ClipStandIn
        }), "a fill intersecting a depth plane is omitted and reported");
    }
}

#[test]
fn a_concave_window_retains_one_connected_analytic_arc() {
    let mut doc = CadDocument::new();
    let circle = doc.add_entity(EntityType::Circle(Circle::from_coords(0.0, 0.0, 0.0, 4.0))).unwrap();
    let mut boundary = LwPolyline::from_points(vec![Vector2::new(-10.0, -10.0), Vector2::new(10.0, -10.0),
        Vector2::new(10.0, 0.0), Vector2::ZERO, Vector2::new(0.0, 10.0), Vector2::new(-10.0, 10.0)]);
    boundary.is_closed = true;
    boundary.common.invisible = true;
    let mut view = window();
    view.clip_boundary_handle = doc.add_entity_to_layout(EntityType::LwPolyline(boundary), "Layout1").unwrap();
    let handle = doc.add_entity_to_layout(EntityType::Viewport(Box::new(view)), "Layout1").unwrap();
    let result = compile_with(&doc, &layout(), &SheetOptions::default()).unwrap();
    let arcs: Vec<_> = result.scene.strokes.iter().filter(|stroke| stroke.source.handle == circle).collect();
    assert_eq!(arcs.len(), 1, "the outline of the window has only two crossings");
    let sweep: f64 = arcs[0].curves.iter().map(|curve| match curve {
        Curve::Elliptic { sweep, .. } => sweep.abs(),
        _ => panic!("the kept arc must remain analytic"),
    }).sum();
    assert!((sweep - 1.5 * std::f64::consts::PI).abs() < 1e-8);
    assert_eq!(result.source(arcs[0].order).unwrap().showing, Showing::Viewport(id(handle)));
}

struct Reference<'a>(&'a CadDocument);
impl SheetResources for Reference<'_> {
    fn xref(&self, _: RecordId) -> Option<DrawingId> { Some(DrawingId(1)) }
    fn drawing(&self, _: DrawingId) -> Option<DrawingInput<'_>> { Some(DrawingInput::Document(self.0)) }
    fn image(&self, _: RecordId) -> Option<&[u8]> { None }
}

#[test]
fn refused_reference_array_names_the_insert_in_the_parent() {
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("PART");
    block.handle = doc.allocate_handle();
    block.flags.is_xref = true;
    doc.block_records.add(block).unwrap();
    let mut insert = Insert::new("PART", Vector3::ZERO);
    insert.row_count = u16::MAX;
    insert.column_count = u16::MAX;
    let handle = doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
    let part = CadDocument::new();
    let result = compile_with(&doc, &CompileOptions::default(), &SheetOptions {
        resources: Some(&Reference(&part)), ..Default::default()
    }).unwrap();
    let refused = result.diagnostics.iter().find(|d| d.kind == DiagnosticKind::Unsupported).unwrap();
    assert_eq!(refused.source.object, id(handle));
    assert_eq!(refused.source.record, Some(id(handle)));
}

#[test]
fn outline_vertices_spend_the_same_sheet_budget() {
    let mut doc = CadDocument::new();
    for _ in 0..6 { solid(&mut doc, 0.0); }
    for fills in [FillMode::Triangles, FillMode::Outlines] {
        let result = compile_with(&doc, &CompileOptions { max_vertices: Some(4), ..Default::default() },
            &SheetOptions { fills, ..Default::default() });
        assert!(matches!(result, Err(CompileLimit::Vertices { limit: 4 })), "{fills:?}");
    }
}

#[test]
fn an_acyclic_block_chain_has_a_reported_depth_limit() {
    let mut doc = CadDocument::new();
    for level in 0..192 {
        let mut block = BlockRecord::new(format!("LEVEL_{level}"));
        block.handle = doc.allocate_handle();
        let owner = block.handle;
        doc.block_records.add(block).unwrap();
        if level > 0 {
            let mut child = Insert::new(format!("LEVEL_{}", level - 1), Vector3::ZERO);
            child.common.owner_handle = owner;
            doc.add_entity(EntityType::Insert(Box::new(child))).unwrap();
        }
    }
    doc.add_entity(EntityType::Insert(Box::new(Insert::new("LEVEL_191", Vector3::ZERO)))).unwrap();
    // A generous stack lets the regression fail on the public result rather
    // than aborting on a platform with a small default test-thread stack.
    let result = std::thread::Builder::new().stack_size(16 * 1024 * 1024).spawn(move || {
        compile_with(&doc, &CompileOptions::default(), &SheetOptions::default())
    }).unwrap().join().unwrap();
    assert!(matches!(result, Err(CompileLimit::BlockDepth { record, limit: 64 })
        if record.drawing == DrawingId(0) && !record.handle.is_null()));
}

#[test]
fn a_missing_shape_linetype_reports_the_line_and_keeps_its_ink() {
    let mut doc = CadDocument::new();
    let mut shape = TextStyle::new("MARKS");
    shape.handle = doc.allocate_handle();
    shape.font_file = "absent_marks.shx".into();
    shape.is_shape_file = true;
    let style_handle = shape.handle;
    doc.text_styles.add(shape).unwrap();
    let mut linetype = LineType::new("MARKED");
    linetype.pattern_length = 2.0;
    linetype.elements = vec![LineTypeElement {
        length: -2.0,
        complex: Some(LineTypeComplexData { style_handle, content: LineTypeComplexContent::Shape { shape_number: 132 },
            ..Default::default() }),
    }];
    doc.line_types.add(linetype).unwrap();
    let mut line = Line::from_coords(0.0, 0.0, 0.0, 20.0, 0.0, 0.0);
    line.common.linetype = "MARKED".into();
    let handle = doc.add_entity(EntityType::Line(line)).unwrap();
    let result = compile_with(&doc, &CompileOptions::default(), &SheetOptions::default()).unwrap();
    assert!(result.scene.strokes.iter().any(|s| s.source.handle == handle));
    assert_eq!(result.scene.missing_fonts, ["absent_marks.shx"]);
    assert!(result.diagnostics.iter().any(|d| d.kind == DiagnosticKind::FontStandIn && d.source.object == id(handle)));
}
