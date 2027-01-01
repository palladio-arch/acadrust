#![cfg(feature = "render")]

use acadrust::entities::{Circle, Dimension, DimensionAligned, EntityType, Insert, Line, LwPolyline, RasterImage, Solid, Spline, Text, TextHorizontalAlignment, Viewport};
use acadrust::render::{
    compile, compile_with, compile_with_text, CompileLimit, CompileOptions, Curve, DiagnosticKind,
    DisplaySpace, DrawingId, DrawingInput, FillMode, PictureMode, RecordId,
    SheetOptions, SheetResources, Showing,
};
use acadrust::tables::{BlockRecord, LineType, LineTypeComplexContent, LineTypeComplexData, LineTypeElement, TextStyle};
use acadrust::{CadDocument, Handle, Vector2, Vector3};

fn layout() -> CompileOptions {
    CompileOptions { space: DisplaySpace::Layout("Layout1".into()), ..Default::default() }
}

#[test]
fn a_long_cubic_crossing_a_tiny_window_keeps_its_analytic_ink() {
    let mut doc = CadDocument::new();
    let spline = Spline::from_control_points(3, vec![
        Vector3::new(-5000.0, 0.0, 0.0), Vector3::new(-3600.0, 1.0, 0.0),
        Vector3::new(4400.0, -1.0, 0.0), Vector3::new(5000.0, 0.0, 0.0),
    ]);
    let spline = doc.add_entity(EntityType::Spline(Box::new(spline))).unwrap();
    let mut view = window();
    view.width = 2.0;
    view.height = 2.0;
    view.view_height = 2.0;
    doc.add_entity_to_layout(EntityType::Viewport(Box::new(view)), "Layout1").unwrap();
    for scene in [compile(&doc, &layout()), compile_with(&doc, &layout(), &SheetOptions::default()).unwrap().scene] {
        let stroke = scene.strokes.iter().find(|stroke| stroke.source.handle == spline).expect("the spline crosses the whole window");
        assert!(stroke.curves.iter().any(|curve| matches!(curve, Curve::Cubic { .. })));
        assert!((stroke.points.first().unwrap().x + 1.0).abs() < 1e-7);
        assert!((stroke.points.last().unwrap().x - 1.0).abs() < 1e-7);
    }
}

#[test]
fn depth_uses_a_unit_direction_and_preserves_unaffected_analytic_strokes() {
    let make = |clipped| {
        let mut doc = CadDocument::new();
        let circle = doc.add_entity(EntityType::Circle(Circle::from_coords(0.0, 0.0, 0.0, 2.0))).unwrap();
        let line = doc.add_entity(EntityType::Line(Line::from_coords(-2.0, 3.0, 0.75, 2.0, 3.0, 0.75))).unwrap();
        let mut view = window();
        view.view_direction = Vector3::UNIT_Z * 2.0;
        view.status.front_clipping = clipped;
        view.status.back_clipping = clipped;
        view.front_clip_z = 1.0;
        view.back_clip_z = -1.0;
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(view)), "Layout1").unwrap();
        (doc, circle, line)
    };
    let (base, circle, line) = make(false);
    let (cut, _, _) = make(true);
    for (a, b) in [
        (compile(&base, &layout()), compile(&cut, &layout())),
        (compile_with(&base, &layout(), &SheetOptions::default()).unwrap().scene,
         compile_with(&cut, &layout(), &SheetOptions::default()).unwrap().scene),
    ] {
        for handle in [circle, line] {
            let old = a.strokes.iter().find(|stroke| stroke.source.handle == handle).unwrap();
            let now = b.strokes.iter().find(|stroke| stroke.source.handle == handle).unwrap();
            assert_eq!(old.points, now.points);
        }
    }
}

struct Raster(Vec<u8>);
impl SheetResources for Raster {
    fn xref(&self, _: RecordId) -> Option<DrawingId> { None }
    fn drawing(&self, _: DrawingId) -> Option<DrawingInput<'_>> { None }
    fn image(&self, _: RecordId) -> Option<&[u8]> { Some(&self.0) }
}

#[test]
fn the_depth_slab_hides_flat_raster_placements_and_streamed_labels() {
    let mut doc = CadDocument::new();
    let hidden = doc.add_entity(EntityType::Text(Box::new(Text::with_value("hidden", Vector3::new(0.0, 0.0, -5.0))))).unwrap();
    let visible = doc.add_entity(EntityType::Text(Box::new(Text::with_value("shown", Vector3::ZERO)))).unwrap();
    doc.add_entity(EntityType::RasterImage(Box::new(RasterImage::new("provided.png", Vector3::new(0.0, 0.0, 5.0), 2.0, 2.0)))).unwrap();
    let visible_raster = doc.add_entity(EntityType::RasterImage(Box::new(RasterImage::new("visible.png", Vector3::ZERO, 2.0, 2.0)))).unwrap();
    let mut tilted_label = Text::with_value("tilted", Vector3::ZERO);
    tilted_label.normal = Vector3::UNIT_Y;
    let tilted_label = doc.add_entity(EntityType::Text(Box::new(tilted_label))).unwrap();
    let mut tilted_raster = RasterImage::new("tilted.png", Vector3::ZERO, 2.0, 2.0);
    tilted_raster.v_vector = Vector3::new(0.0, 1.0, 2.0);
    let tilted_raster = doc.add_entity(EntityType::RasterImage(Box::new(tilted_raster))).unwrap();
    let mut view = window();
    view.status.front_clipping = true;
    view.status.back_clipping = true;
    view.front_clip_z = 1.0;
    view.back_clip_z = -1.0;
    doc.add_entity_to_layout(EntityType::Viewport(Box::new(view)), "Layout1").unwrap();
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 0, 0, 255])))
        .write_to(&mut png, image::ImageFormat::Png).unwrap();
    let pixels = Raster(png.into_inner());
    for pictures in [PictureMode::Triangles, PictureMode::Placements] {
        let mut text = Vec::new();
        let result = compile_with_text(&doc, &layout(), &SheetOptions {
            resources: Some(&pixels), pictures, ..Default::default()
        }, |_, source| { text.push(source.object); Ok::<_, ()>(()) }).unwrap();
        assert_eq!(text, [id(visible), id(tilted_label)], "a depth-hidden label {hidden:?} cannot reach the callback");
        let showing: Vec<_> = result.pictures.iter().map(|p| p.order)
            .chain(result.scene.pictures.iter().map(|p| p.order))
            .map(|order| result.source(order).unwrap().object).collect();
        assert_eq!(showing, [id(visible_raster), id(tilted_raster)]);
        for handle in [tilted_label, tilted_raster] {
            assert!(result.diagnostics.iter().any(|d| d.kind == DiagnosticKind::ClipStandIn
                && d.source.object == id(handle) && d.source.record == Some(id(handle))));
        }
    }
}

#[test]
fn tilted_labels_and_rasters_are_judged_by_their_distance_to_the_depth_planes() {
    const FONT: &[u8] = include_bytes!("data/acadrust-test.ttf");
    // The label rises from its base line, the image from its lower edge.
    for (z, shown, told) in [(0.0, true, false), (999.5, true, true), (5000.0, false, false), (-5000.0, false, false)] {
        let mut doc = CadDocument::new();
        doc.text_styles.get_mut("Standard").unwrap().font_file = "test.ttf".into();
        let at = Vector3::new(0.0, 0.0, z);
        // A fitted text keeps its points in the plane it stands in.
        let mut label = Text::with_value("A", Vector3::new(0.0, z, 0.0)).with_height(2.0);
        label.horizontal_alignment = TextHorizontalAlignment::Fit;
        label.alignment_point = Some(Vector3::new(1.0, z, 0.0));
        label.normal = -Vector3::UNIT_Y;
        let label = doc.add_entity(EntityType::Text(Box::new(label))).unwrap();
        let mut raster = RasterImage::new("plan.png", at, 2.0, 2.0);
        raster.v_vector = Vector3::new(0.0, 1.0, 1.0);
        let raster = doc.add_entity(EntityType::RasterImage(Box::new(raster))).unwrap();
        let mut view = window();
        view.status.front_clipping = true;
        view.status.back_clipping = true;
        view.front_clip_z = 1000.0;
        view.back_clip_z = -1000.0;
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(view)), "Layout1").unwrap();
        let options = CompileOptions { font_files: vec![("test.ttf".into(), FONT.to_vec())], ..layout() };
        let legacy = compile(&doc, &options);
        assert_eq!(legacy.glyphs.iter().any(|glyph| glyph.source.handle == label), shown, "label at {z}");
        assert_eq!(legacy.fallbacks.iter().any(|entry| entry.source.handle == label), told, "label at {z}");
        let mut texts = Vec::new();
        let bound = compile_with_text(&doc, &options, &SheetOptions {
            pictures: PictureMode::Placements, ..Default::default()
        }, |_, source| { texts.push(source.object); Ok::<_, ()>(()) }).unwrap();
        assert_eq!(texts == [id(label)], shown, "deferred label at {z}");
        assert_eq!(bound.pictures.len(), usize::from(shown), "image at {z}");
        for object in [label, raster] {
            assert_eq!(bound.diagnostics.iter().any(|d| d.kind == DiagnosticKind::ClipStandIn
                && d.source.object == id(object)), told, "{object:?} at {z}");
        }
    }
}

#[test]
fn a_tilted_raster_is_judged_by_the_part_its_own_boundary_leaves() {
    let mut doc = CadDocument::new();
    let mut raster = RasterImage::new("plan.png", Vector3::ZERO, 2.0, 2.0);
    raster.v_vector = Vector3::new(0.0, 1.0, 1.0);
    // The lower quarter: the boundary counts down the image.
    raster.set_clip_rect(Vector2::new(-0.5, 1.0), Vector2::new(1.5, 1.5));
    doc.add_entity(EntityType::RasterImage(Box::new(raster))).unwrap();
    let mut view = window();
    view.status.front_clipping = true;
    view.front_clip_z = 1.0;
    doc.add_entity_to_layout(EntityType::Viewport(Box::new(view)), "Layout1").unwrap();
    let result = compile_with(&doc, &layout(), &SheetOptions {
        pictures: PictureMode::Placements, ..Default::default()
    }).unwrap();
    assert_eq!(result.pictures.len(), 1);
    assert!(result.diagnostics.is_empty());
}

#[test]
fn a_small_viewport_scale_keeps_the_depth_slab() {
    let mut doc = CadDocument::new();
    let mut labels = Vec::new();
    let mut rasters = Vec::new();
    for z in [0.0, -5.0, 5.0] {
        let at = Vector3::new(0.0, 0.0, z);
        labels.push(doc.add_entity(EntityType::Text(Box::new(Text::with_value("label", at)))).unwrap());
        rasters.push(doc.add_entity(EntityType::RasterImage(Box::new(RasterImage::new("plan.png", at, 2.0, 2.0)))).unwrap());
    }
    let mut view = window();
    view.view_height = view.height * 10_000.0;
    view.status.front_clipping = true;
    view.status.back_clipping = true;
    view.front_clip_z = 1.0;
    view.back_clip_z = -1.0;
    doc.add_entity_to_layout(EntityType::Viewport(Box::new(view)), "Layout1").unwrap();
    let mut shown = Vec::new();
    let result = compile_with_text(&doc, &layout(), &SheetOptions {
        pictures: PictureMode::Placements, ..Default::default()
    }, |_, source| { shown.push(source.object); Ok::<_, ()>(()) }).unwrap();
    assert_eq!(shown, [id(labels[0])]);
    let pictures: Vec<_> = result.pictures.iter().map(|p| result.source(p.order).unwrap().object).collect();
    assert_eq!(pictures, [id(rasters[0])]);
    assert!(!result.diagnostics.iter().any(|d| d.kind == DiagnosticKind::ClipStandIn));
}

#[test]
fn cached_dimension_blocks_spend_the_same_nesting_limit() {
    let mut doc = CadDocument::new();
    let mut parent = None;
    for level in 0..80 {
        let name = format!("*D{level}");
        let mut record = BlockRecord::new(&name);
        record.handle = doc.allocate_handle();
        let owner = record.handle;
        doc.block_records.add(record).unwrap();
        let mut dimension = DimensionAligned::new(Vector3::ZERO, Vector3::new(1.0, 0.0, 0.0));
        dimension.base.block_name = name;
        if let Some(parent) = parent {
            dimension.base.common.owner_handle = parent;
        }
        doc.add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dimension)))).unwrap();
        parent = Some(owner);
    }
    let mut line = Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0);
    line.common.owner_handle = parent.unwrap();
    doc.add_entity(EntityType::Line(line)).unwrap();
    let result = std::thread::Builder::new().stack_size(16 * 1024 * 1024).spawn(move || {
        compile_with(&doc, &CompileOptions::default(), &SheetOptions::default())
    }).unwrap().join().unwrap();
    assert!(matches!(result, Err(CompileLimit::BlockDepth { record, limit: 64 })
        if record.drawing == DrawingId(0) && !record.handle.is_null()));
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
    let crossing = doc.add_entity(EntityType::Solid(Box::new(Solid::new(a, b, c, c)))).unwrap();
    for (mode, expected) in [(FillMode::Triangles, (2, 0)), (FillMode::Outlines, (0, 2))] {
        let result = compile_with(&doc, &layout(), &SheetOptions { fills: mode, ..Default::default() }).unwrap();
        for (handle, start, end) in [(through, -1.0, 1.0), (one_end, 0.0, 1.0)] {
            let stroke = result.scene.strokes.iter().find(|s| s.source.handle == handle).expect("visible line interval");
            assert!((stroke.points[0].x - start).abs() < 1e-9);
            assert!((stroke.points.last().unwrap().x - end).abs() < 1e-9);
            assert_eq!(result.source(stroke.order).unwrap().showing, Showing::Viewport(id(view)));
        }
        assert!(!result.scene.fills.is_empty() || !result.fills.is_empty());
        assert!(result.scene.fills.iter().map(|fill| fill.order).chain(result.fills.iter().map(|fill| fill.order))
            .all(|order| [id(visible), id(crossing)].contains(&result.source(order).unwrap().object)));
        assert_eq!((result.scene.fills.len(), result.fills.len()), expected);
        assert!(result.diagnostics.iter().any(|diagnostic| {
            diagnostic.source.object == id(crossing) && diagnostic.kind == DiagnosticKind::ClipStandIn
        }), "a fill intersecting a depth plane is drawn whole and reported");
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
