//! Stroke text is clipped, glyph runs carry the same clip, and a caller can
//! instead receive the original text placements before font layout.
#![cfg(feature = "render")]

use acadrust::entities::{
    AttributeDefinition, AttributeEntity, Circle, Dimension, DimensionAligned, EntityType, Insert, Line, MText,
    MultiLeader, Solid, Table, Text, TextHorizontalAlignment, Tolerance, Viewport,
};
use acadrust::objects::{Dictionary, ObjectType, SpatialFilter};
use acadrust::render::{
    compile_with, compile_with_text, ClipSense, ClipSource, CompileOptions, CompileTextError,
    DisplaySpace, DrawingId, DrawingInput, FillMode, RecordId, SheetOptions, SheetResources, Showing,
    TextContent, TextContentRef, TextMode,
};
use acadrust::tables::{BlockRecord, LineType, LineTypeComplexContent, LineTypeComplexData, LineTypeElement};
use acadrust::types::{Color, Handle, LineWeight, Matrix4, Transparency, Vector2, Vector3};
use acadrust::{CadDocument, Layer};

const FONT: &[u8] = include_bytes!("data/acadrust-test.ttf");

#[test]
fn the_visitor_gets_the_stored_text_and_each_windows_placement_without_retaining_text() {
    let mut doc = CadDocument::new();
    let text = Text::with_value("Same label in two windows", Vector3::ZERO).with_height(1.0);
    let text = doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
    let first = window(&mut doc, 40.0, 20.0);
    let second = window(&mut doc, 40.0, 10.0);
    let Some(EntityType::Text(stored)) = doc.get_entity(text) else { panic!("the text record"); };
    let sheet_options = SheetOptions::default();
    let id = |handle| RecordId { drawing: sheet_options.root, handle };
    let mut seen = Vec::new();
    let sheet = compile_with_text(&doc, &layout(), &sheet_options, |item, source| {
        let TextContentRef::SingleLine(payload) = item.content else { panic!("single-line text"); };
        assert_eq!(payload.value.as_ptr(), stored.value.as_ptr(), "borrow the record's string");
        assert_eq!(source.record, Some(id(text)));
        assert_eq!(item.clips.len(), 1);
        seen.push((item.order, source.showing, item.transform.axis_x.x));
        Ok::<_, ()>(())
    }).unwrap();
    assert_eq!(seen.len(), 2);
    assert!(seen[0].0 < seen[1].0);
    assert_eq!((seen[0].1, seen[0].2), (Showing::Viewport(id(first)), 2.0));
    assert_eq!((seen[1].1, seen[1].2), (Showing::Viewport(id(second)), 4.0));
    assert!(sheet.text.is_empty());
    assert!(!sheet.scene.strokes.iter().any(|stroke| stroke.source.handle == text));
}

#[test]
fn a_text_visitor_can_stop_before_the_next_record() {
    let mut doc = CadDocument::new();
    let first = doc.add_entity(EntityType::Text(Box::new(Text::with_value("First", Vector3::ZERO)))).unwrap();
    doc.add_entity(EntityType::Text(Box::new(Text::with_value("Second", Vector3::UNIT_X)))).unwrap();
    let mut calls = 0;
    let result = compile_with_text(&doc, &CompileOptions::default(), &SheetOptions::default(), |_, source| {
        calls += 1;
        Err(source.object.handle)
    });
    assert_eq!(calls, 1);
    assert!(matches!(result, Err(CompileTextError::Visitor(handle)) if handle == first));
}

fn block(doc: &mut CadDocument, name: &str) -> Handle {
    let mut record = BlockRecord::new(name);
    record.handle = doc.allocate_handle();
    let handle = record.handle;
    doc.block_records.add(record).unwrap();
    handle
}

fn window(doc: &mut CadDocument, paper_size: f64, model_size: f64) -> Handle {
    let mut view = Viewport::new();
    view.id = 2;
    view.width = paper_size;
    view.height = paper_size;
    view.view_height = model_size;
    view.view_direction = Vector3::UNIT_Z;
    doc.add_entity_to_layout(EntityType::Viewport(Box::new(view)), "Layout1").unwrap()
}

fn layout() -> CompileOptions {
    CompileOptions { space: DisplaySpace::Layout("Layout1".into()), ..Default::default() }
}

fn inverted_clip(doc: &mut CadDocument, insert: Handle) -> Handle {
    let extension = doc.ensure_extension_dictionary(insert);
    let mut dictionary = Dictionary::new();
    dictionary.handle = doc.allocate_handle();
    dictionary.owner = extension;
    let mut filter = SpatialFilter::new();
    filter.handle = doc.allocate_handle();
    filter.owner = dictionary.handle;
    // Rectangle minus a central hole, stored as a ring with a narrow slit to
    // the hole; the round-trip record keeps the hole's original corners.
    filter.boundary_points = [(-2.0, -3.0), (2.0, -3.0), (2.0, 3.0), (-2.0, 3.0),
        (-40.0, 3.0), (-40.0, 20.0), (40.0, 20.0), (40.0, -20.0),
        (-40.0, -20.0), (-40.0, 2.99996), (-2.0, 2.99996)]
        .into_iter().map(|(x, y)| Vector2::new(x, y)).collect();
    dictionary.add_entry("SPATIAL", filter.handle);
    let Some(ObjectType::Dictionary(extension)) = doc.objects.get_mut(&extension) else { panic!("insert extension"); };
    extension.add_entry("ACAD_FILTER", dictionary.handle);
    let handle = filter.handle;
    doc.objects.insert(handle, ObjectType::SpatialFilter(Box::new(filter)));
    doc.objects.insert(dictionary.handle, ObjectType::Dictionary(dictionary));
    doc.set_inverted_clip(handle, &[Vector2::new(-2.0, -3.0), Vector2::new(2.0, 3.0)]).unwrap();
    handle
}

#[test]
fn a_moved_insert_composes_both_stored_clip_transforms() {
    let mut doc = CadDocument::new();
    let owner = block(&mut doc, "PART");
    let mut line = Line::from_coords(-4.0, 0.0, 0.0, 4.0, 0.0, 0.0);
    line.common.owner_handle = owner;
    let line = doc.add_entity(EntityType::Line(line)).unwrap();
    let insert = doc.add_entity(EntityType::Insert(Box::new(Insert::new("PART", Vector3::new(30.0, 0.0, 0.0))))).unwrap();
    let filter = inverted_clip(&mut doc, insert);
    let Some(ObjectType::SpatialFilter(filter)) = doc.objects.get_mut(&filter) else { panic!("spatial filter"); };
    filter.inverse_block_transform = Matrix4::translation(-11.0, 0.0, 0.0);
    filter.clip_bound_transform = Matrix4::scaling(2.0, 2.0, 1.0) * Matrix4::translation(-10.0, 0.0, 0.0);
    let result = compile_with(&doc, &CompileOptions::default(), &SheetOptions::default()).unwrap();
    let strokes: Vec<_> = result.scene.strokes.iter().filter(|stroke| stroke.source.handle == line)
        .map(|stroke| (stroke.points.first().unwrap().x, stroke.points.last().unwrap().x)).collect();
    assert_eq!(strokes, [(26.0, 28.0), (30.0, 34.0)]);
}

#[test]
fn a_deferred_label_stands_in_its_own_plane_and_a_paragraph_in_the_world() {
    // Seen from behind, x runs the other way in the plane of the object.
    let at = Vector3::new(3.0, 4.0, 0.0);
    let mut text = Text::with_value("text", at);
    text.normal = -Vector3::UNIT_Z;
    let mut definition = AttributeDefinition::constant("DEFINITION", "value");
    definition.insertion_point = at;
    definition.normal = -Vector3::UNIT_Z;
    let mut attribute = AttributeEntity::simple("TAG", "attribute");
    attribute.insertion_point = at;
    attribute.normal = -Vector3::UNIT_Z;
    let mut insert = Insert::new("PART", Vector3::ZERO);
    insert.attributes.push(attribute);
    let mut paragraph = MText::with_value("paragraph", at);
    paragraph.normal = -Vector3::UNIT_Z;
    for (entity, x) in [
        (EntityType::Text(Box::new(text)), -3.0),
        (EntityType::AttributeDefinition(Box::new(definition)), -3.0),
        (EntityType::Insert(Box::new(insert)), -3.0),
        (EntityType::MText(Box::new(paragraph)), 3.0),
    ] {
        let mut doc = CadDocument::new();
        block(&mut doc, "PART");
        doc.add_entity(entity).unwrap();
        let result = compile_with(&doc, &CompileOptions::default(), &SheetOptions {
            text: TextMode::Defer, ..Default::default()
        }).unwrap();
        let [item] = result.text.as_slice() else { panic!("one text"); };
        assert!((item.transform.origin - Vector3::new(x, 4.0, 0.0)).length() < 1e-9, "{:?}", item.content);
    }
}

#[test]
fn the_background_of_a_deferred_paragraph_keeps_its_colour_number() {
    for (color, number) in [(Color::Index(9), Some(9)), (Color::Rgb { r: 1, g: 2, b: 3 }, None)] {
        let mut paragraph = MText::with_value("paragraph", Vector3::ZERO);
        paragraph.common.color = Color::Index(5);
        paragraph.background_fill_flags = 1;
        paragraph.background_color = color;
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::MText(Box::new(paragraph))).unwrap();
        let result = compile_with(&doc, &CompileOptions::default(), &SheetOptions {
            text: TextMode::Defer, ..Default::default()
        }).unwrap();
        let [item] = result.text.as_slice() else { panic!("one text"); };
        let TextContent::Paragraph(content) = &item.content else { panic!("a paragraph"); };
        let background = content.background.unwrap();
        assert_eq!((background.aci, background.rgb), (number, color.rgb().unwrap().into()));
    }
}

#[test]
fn the_outline_of_a_clip_plots_in_the_paint_of_its_insert_when_the_drawing_says_so() {
    let mut doc = CadDocument::new();
    doc.layers.add(Layer::with_color("PARTS", Color::Index(5))).unwrap();
    block(&mut doc, "PART");
    let mut insert = Insert::new("PART", Vector3::ZERO);
    insert.common.layer = "PARTS".into();
    let insert = doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
    inverted_clip(&mut doc, insert);
    for (mode, plot, shown) in [(0, true, false), (1, true, true), (2, true, false), (1, false, false)] {
        doc.header.xclip_frame = mode;
        let options = CompileOptions { skip_non_plot_layers: plot, ..Default::default() };
        let result = compile_with(&doc, &options, &SheetOptions::default()).unwrap();
        assert_eq!(result.scene.strokes.len(), usize::from(shown), "mode {mode}, plot {plot}");
        for stroke in &result.scene.strokes {
            let corners: Vec<_> = stroke.points.iter().map(|p| (p.x, p.y)).collect();
            assert_eq!(corners, [(-2.0, -3.0), (2.0, -3.0), (2.0, 3.0), (-2.0, 3.0), (-2.0, -3.0)]);
            assert_eq!(stroke.style.rgb, [0, 0, 255]);
            let source = result.source(stroke.order).unwrap();
            assert_eq!(source.record, Some(RecordId { drawing: DrawingId(0), handle: insert }));
            assert!(source.instances.is_empty());
        }
    }
}

/// An insert on a layer that is off, or on Defpoints, still shows what its
/// block has on other layers, cut; the outline is on the insert's layer.
#[test]
fn a_clip_outline_does_not_plot_on_a_layer_that_hides_its_ink() {
    struct Part<'a>(&'a CadDocument);
    impl SheetResources for Part<'_> {
        fn xref(&self, _: RecordId) -> Option<DrawingId> { Some(DrawingId(1)) }
        fn drawing(&self, _: DrawingId) -> Option<DrawingInput<'_>> { Some(DrawingInput::Document(self.0)) }
        fn image(&self, _: RecordId) -> Option<&[u8]> { None }
    }

    let off = || {
        let mut layer = Layer::new("PARTS");
        layer.flags.off = true;
        layer
    };
    // The attached drawing has the layer on; the insert is in the host.
    let mut part = CadDocument::new();
    part.layers.add(Layer::new("PARTS")).unwrap();
    part.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 8.0, 0.0, 0.0))).unwrap();
    for (name, attached, nested, outlined) in [
        ("PARTS", false, false, false), ("Defpoints", false, false, false), ("PARTS", true, false, false),
        ("PARTS", false, true, false), ("SHOWN", false, false, true), ("SHOWN", true, false, true),
    ] {
        let mut doc = CadDocument::new();
        doc.header.xclip_frame = 1;
        doc.layers.add(off()).unwrap();
        doc.layers.add(Layer::new("SHOWN")).unwrap();
        doc.layers.add(Layer::new("Defpoints")).ok();
        let owner = block(&mut doc, "PART");
        if attached {
            doc.block_records.get_mut("PART").unwrap().flags.is_xref = true;
        } else {
            let mut line = Line::from_coords(0.0, 0.0, 0.0, 8.0, 0.0, 0.0);
            line.common.layer = "SHOWN".into();
            line.common.owner_handle = owner;
            doc.add_entity(EntityType::Line(line)).unwrap();
        }
        let mut insert = Insert::new("PART", Vector3::ZERO);
        // On layer 0 in a block the insert is on the layer of the one around it.
        if nested {
            let group = block(&mut doc, "GROUP");
            insert.common.owner_handle = group;
            let mut around = Insert::new("GROUP", Vector3::ZERO);
            around.common.layer = name.into();
            doc.add_entity(EntityType::Insert(Box::new(around))).unwrap();
        } else {
            insert.common.layer = name.into();
        }
        let insert = doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
        inverted_clip(&mut doc, insert);
        let options = CompileOptions { skip_non_plot_layers: true, ..Default::default() };
        let result = compile_with(&doc, &options, &SheetOptions { resources: Some(&Part(&part)), ..Default::default() }).unwrap();
        let (outline, contents): (Vec<_>, Vec<_>) = result.scene.strokes.iter()
            .partition(|stroke| stroke.source.handle == insert);
        let case = format!("{name}, attached {attached}, nested {nested}");
        assert_eq!(outline.len(), usize::from(outlined), "{case}");
        // The line on layer 0 of an attached drawing is on the insert's layer.
        if !attached || outlined {
            assert!(!contents.is_empty(), "{case}");
            assert!(contents.iter().flat_map(|stroke| &stroke.points).all(|point| point.x > 2.0 - 1e-9), "{case}");
        }
    }
}

#[test]
fn a_clip_outline_lies_under_what_it_frames_and_inside_the_clip_around_it() {
    struct Part<'a>(&'a CadDocument);
    impl SheetResources for Part<'_> {
        fn xref(&self, _: RecordId) -> Option<DrawingId> { Some(DrawingId(1)) }
        fn drawing(&self, _: DrawingId) -> Option<DrawingInput<'_>> { Some(DrawingInput::Document(self.0)) }
        fn image(&self, _: RecordId) -> Option<&[u8]> { None }
    }

    // Two cells of a clipped array, in a clipped reference whose hole runs
    // over the left edge of the first outline.
    let mut part = CadDocument::new();
    let owner = block(&mut part, "PART");
    let mut line = Line::from_coords(3.0, 0.0, 0.0, 8.0, 0.0, 0.0);
    line.common.owner_handle = owner;
    let line = part.add_entity(EntityType::Line(line)).unwrap();
    let mut array = Insert::new("PART", Vector3::new(3.0, 0.0, 0.0));
    array.column_count = 2;
    array.column_spacing = 17.0;
    let array = part.add_entity(EntityType::Insert(Box::new(array))).unwrap();
    inverted_clip(&mut part, array);

    let mut host = CadDocument::new();
    let mut reference = BlockRecord::new("REFER");
    reference.handle = host.allocate_handle();
    reference.flags.is_xref = true;
    host.block_records.add(reference).unwrap();
    let outer = host.add_entity(EntityType::Insert(Box::new(Insert::new("REFER", Vector3::ZERO)))).unwrap();
    inverted_clip(&mut host, outer);
    host.header.xclip_frame = 1;

    let options = CompileOptions { skip_non_plot_layers: true, ..Default::default() };
    let result = compile_with(&host, &options, &SheetOptions { resources: Some(&Part(&part)), ..Default::default() }).unwrap();
    let mut strokes: Vec<_> = result.scene.strokes.iter().collect();
    strokes.sort_by_key(|stroke| stroke.order);
    let mut drawn: Vec<_> = strokes.iter().map(|stroke| {
        let source = result.source(stroke.order).unwrap();
        assert_eq!(source.record, Some(source.object));
        (stroke.order, source.object, source.instances.len())
    }).collect();
    drawn.dedup();
    let inner = |handle| RecordId { drawing: DrawingId(1), handle };
    let drawn: Vec<_> = drawn.into_iter().map(|(_, object, depth)| (object, depth)).collect();
    assert_eq!(drawn, [(RecordId { drawing: DrawingId(0), handle: outer }, 0), (inner(array), 1),
        (inner(line), 2), (inner(line), 2)]);
    let outlines = || strokes.iter().filter(|stroke| stroke.source.handle == array).flat_map(|stroke| &stroke.points);
    assert!(outlines().all(|point| point.x > 2.0 - 1e-9), "the outline leaves the clip around it");
    assert!(outlines().any(|point| point.x > 20.0), "the second cell has one too");
}

#[test]
fn inverted_xclip_removes_only_its_hole_from_local_and_referred_strokes() {
    struct Part<'a>(&'a CadDocument, Handle);
    impl SheetResources for Part<'_> {
        fn xref(&self, record: RecordId) -> Option<DrawingId> {
            (record == RecordId { drawing: DrawingId(0), handle: self.1 }).then_some(DrawingId(1))
        }

        fn drawing(&self, id: DrawingId) -> Option<DrawingInput<'_>> {
            (id == DrawingId(1)).then_some(DrawingInput::Document(self.0))
        }

        fn image(&self, _: RecordId) -> Option<&[u8]> { None }
    }

    let mut part = CadDocument::new();
    let owner = block(&mut part, "PART");
    let mut line = Line::from_coords(45.0, 0.0, 0.0, 50.0, 0.0, 0.0);
    line.common.owner_handle = owner;
    let line = part.add_entity(EntityType::Line(line)).unwrap();
    let mut circle = Circle::from_coords(0.0, 0.0, 0.0, 2.5);
    circle.common.owner_handle = owner;
    let circle = part.add_entity(EntityType::Circle(circle)).unwrap();
    let mut fill = Solid::new(Vector3::new(45.0, 0.0, 0.0), Vector3::new(50.0, 0.0, 0.0),
        Vector3::new(50.0, 5.0, 0.0), Vector3::new(50.0, 5.0, 0.0));
    fill.common.owner_handle = owner;
    let fill = part.add_entity(EntityType::Solid(Box::new(fill))).unwrap();
    let mut part_insert = Insert::new("PART", Vector3::ZERO);
    let mut attribute = AttributeEntity::simple("LABEL", "ink");
    attribute.insertion_point = Vector3::new(45.0, 0.0, 0.0);
    part_insert.attributes.push(attribute);
    let insert = part.add_entity(EntityType::Insert(Box::new(part_insert))).unwrap();
    inverted_clip(&mut part, insert);
    window(&mut part, 120.0, 120.0);

    let mut host = CadDocument::new();
    let mut reference = BlockRecord::new("REFER");
    reference.handle = host.allocate_handle();
    reference.flags.is_xref = true;
    let definition = reference.handle;
    host.block_records.add(reference).unwrap();
    let mut outer = Insert::new("REFER", Vector3::ZERO);
    let mut attribute = AttributeEntity::simple("OUTER", "parent");
    attribute.common.handle = host.allocate_handle();
    let outer_attribute = attribute.common.handle;
    attribute.insertion_point = Vector3::new(50.0, 0.0, 0.0);
    outer.attributes.push(attribute);
    let outer = host.add_entity(EntityType::Insert(Box::new(outer))).unwrap();
    inverted_clip(&mut host, outer);
    window(&mut host, 120.0, 120.0);
    let resources = Part(&part, definition);
    for (doc, drawing, options) in [
        (&part, DrawingId(0), SheetOptions::default()),
        (&host, DrawingId(1), SheetOptions { resources: Some(&resources), ..SheetOptions::default() }),
    ] {
        let result = compile_with(doc, &layout(), &options).unwrap();
        let sheet = &result;
        let from = |handle| sheet.scene.strokes.iter().filter(move |stroke| {
            sheet.source(stroke.order).is_some_and(|source| source.record == Some(RecordId { drawing, handle }))
        });
        assert!(from(line).any(|stroke| stroke.points.iter().any(|point| point.x > 49.0)),
            "ink outside the storage rectangle must survive: {drawing:?}");
        let arcs = from(circle).collect::<Vec<_>>();
        assert!(arcs.iter().any(|arc| arc.points.iter().any(|point| point.x < -2.4)));
        assert!(arcs.iter().any(|arc| arc.points.iter().any(|point| point.x > 2.4)));
        assert!(arcs.iter().all(|arc| !arc.curves.is_empty()));
        assert!(arcs.iter().flat_map(|arc| &arc.points).all(|point| point.x.abs() >= 2.0 - 1e-7));
        let owns = |order| result.source(order).is_some_and(|source| source.object == RecordId { drawing, handle: fill });
        assert!(result.scene.fills.iter().any(|f| owns(f.order) && f.triangles.iter().any(|p| p.x == 50.0)));
        let outlines = compile_with(doc, &layout(), &SheetOptions { fills: FillMode::Outlines, text: TextMode::Defer, ..options }).unwrap();
        let fill = RecordId { drawing, handle: fill };
        assert!(outlines.fills.iter().any(|f| outlines.source(f.order).unwrap().object == fill
            && f.rings.iter().flatten().any(|p| p.x == 50.0)));
        let attr = outlines.text.iter().find(|item| outlines.source(item.order).unwrap().object == RecordId { drawing, handle: insert }).unwrap();
        assert!(attr.clips.iter().any(|cut| cut.sense == ClipSense::KeepOutside
            && cut.source == ClipSource::Insert(RecordId { drawing, handle: insert })));
        if drawing == DrawingId(1) {
            let owner = RecordId { drawing: DrawingId(0), handle: outer };
            let attached = outlines.text.iter().find(|item| outlines.source(item.order).unwrap().object == owner).unwrap();
            assert_eq!(attached.record, Some(RecordId { drawing: DrawingId(0), handle: outer_attribute }));
            assert!(attached.clips.iter().any(|cut| cut.source == ClipSource::Insert(owner) && cut.sense == ClipSense::KeepOutside));
        }
    }
}

#[test]
fn a_run_and_its_deferred_text_carry_a_window_and_an_inverted_insert_clip() {
    let mut doc = CadDocument::new();
    doc.text_styles.get_mut("Standard").unwrap().font_file = "test.ttf".into();
    let owner = block(&mut doc, "LABEL");
    let mut text = Text::with_value("AB".repeat(25), Vector3::new(-16.0, 0.0, 0.0)).with_height(2.0);
    text.common.owner_handle = owner;
    let record = doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
    let insert = doc.add_entity(EntityType::Insert(Box::new(Insert::new("LABEL", Vector3::ZERO)))).unwrap();
    inverted_clip(&mut doc, insert);
    let view = window(&mut doc, 20.0, 20.0);
    let display = CompileOptions { font_files: vec![("test.ttf".into(), FONT.to_vec())], ..layout() };
    let options = SheetOptions::default();
    let id = |handle| RecordId { drawing: options.root, handle };
    let draws = compile_with(&doc, &display, &options).unwrap();
    assert_eq!(draws.scene.glyphs.len(), 1);
    let clips = draws.glyph_clips(0).unwrap();
    assert_eq!(clips.len(), 2);
    assert_eq!(clips[0].source, ClipSource::Viewport(id(view)));
    assert_eq!(clips[0].sense, ClipSense::KeepInside);
    assert_eq!(clips[1].source, ClipSource::Insert(id(insert)));
    assert_eq!(clips[1].sense, ClipSense::KeepOutside);
    assert_eq!(clips[1].polygon.len(), 4);
    assert!(clips[1].polygon.contains(&Vector2::new(-2.0, -3.0)));
    assert!(clips[1].polygon.contains(&Vector2::new(2.0, 3.0)));
    let deferred = compile_with(&doc, &display, &SheetOptions { text: TextMode::Defer, ..Default::default() }).unwrap();
    assert!(deferred.scene.glyphs.is_empty());
    assert_eq!(deferred.text.len(), 1);
    let item = &deferred.text[0];
    assert_eq!(item.record, Some(id(record)));
    assert_eq!(item.clips.len(), clips.len());
    for (actual, expected) in item.clips.iter().zip(clips) {
        assert_eq!((actual.source, actual.sense, &actual.polygon), (expected.source, expected.sense, &expected.polygon));
    }
    assert_eq!(deferred.source(item.order).unwrap().showing, Showing::Viewport(id(view)));
}

#[test]
fn deferred_text_keeps_native_layout_values_and_resolved_style_in_draw_order() {
    let mut doc = CadDocument::new();
    doc.header.lineweight_display = true;
    doc.layers.add(Layer::new("NOTES")).unwrap();
    doc.text_styles.get_mut("Standard").unwrap().font_file = "unsupplied.ttf".into();
    let owner = block(&mut doc, "ANNOTATION");
    let mut text = Text::with_value("AB", Vector3::new(1.0, 2.0, 0.0)).with_height(2.0);
    text.common.owner_handle = owner;
    text.common.color = Color::Index(1);
    text.common.layer = "NOTES".into();
    text.common.line_weight = LineWeight::Value(35);
    text.common.transparency = Transparency::T_50;
    text.rotation = std::f64::consts::FRAC_PI_2;
    text.width_factor = 0.8;
    text.oblique_angle = 0.2;
    text.horizontal_alignment = TextHorizontalAlignment::Fit;
    text.alignment_point = Some(Vector3::new(1.0, 5.0, 0.0));
    let text = doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
    let mut paragraph = MText::new();
    paragraph.common.owner_handle = owner;
    paragraph.insertion_point = Vector3::new(2.0, 2.0, 0.0);
    paragraph.value = r"{\H2x;AB}\Pnext".into();
    paragraph.rectangle_width = 5.0;
    paragraph.height = 1.0;
    let paragraph = doc.add_entity(EntityType::MText(Box::new(paragraph))).unwrap();
    let mut insert = Insert::new("ANNOTATION", Vector3::new(3.0, 0.0, 0.0));
    insert.set_x_scale(2.0);
    insert.set_y_scale(3.0);
    doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
    let line = doc.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0))).unwrap();
    window(&mut doc, 60.0, 30.0);
    let options = SheetOptions { text: TextMode::Defer, ..Default::default() };
    let result = compile_with(&doc, &layout(), &options).unwrap();
    assert_eq!(result.text.len(), 2);
    let item = &result.text[0];
    let line_order = result.scene.strokes.iter().find(|s| s.source.handle == line).unwrap().order;
    assert!(item.order < result.text[1].order && result.text[1].order < line_order);
    assert_eq!(item.record.unwrap().handle, text);
    assert_eq!(item.style.rgb, [255, 0, 0]);
    assert_eq!(item.style.layer, "NOTES");
    assert!((item.style.lineweight_mm - 0.35).abs() < 1e-9);
    assert!((item.style.opacity - 0.5).abs() < 0.01);
    assert_eq!(item.font.primary, "unsupplied.ttf");
    assert!((item.transform.origin - Vector3::new(10.0, 12.0, 0.0)).length() < 1e-8);
    assert!((item.transform.axis_x - Vector3::new(0.0, 6.0, 0.0)).length() < 1e-8);
    assert!((item.transform.axis_y - Vector3::new(-4.0, 0.0, 0.0)).length() < 1e-8);
    let TextContent::SingleLine(single) = &item.content else { panic!("single-line input"); };
    assert_eq!((&*single.value, single.height, single.width_factor, single.oblique), ("AB", 2.0, 0.8, 0.2));
    assert_eq!(single.horizontal, TextHorizontalAlignment::Fit);
    assert!((single.alignment_point - Vector3::new(3.0, 0.0, 0.0)).length() < 1e-8);
    let item = &result.text[1];
    assert_eq!(item.record.unwrap().handle, paragraph);
    let TextContent::Paragraph(paragraph) = &item.content else { panic!("paragraph input"); };
    assert_eq!((&*paragraph.value, paragraph.rectangle_width), (r"{\H2x;AB}\Pnext", 5.0));
    assert!(result.scene.glyphs.is_empty());
    assert!(!result.scene.strokes.iter().any(|s| s.source.handle == text || s.source.handle == item.record.unwrap().handle));
}

#[test]
fn stored_picture_text_and_inline_text_keep_their_different_record_identities() {
    let mut doc = CadDocument::new();
    let dim_block = block(&mut doc, "*D1");
    let table_block = block(&mut doc, "*T1");
    let mut members = Vec::new();
    for (owner, value) in [(dim_block, "DIM"), (table_block, "CELL")] {
        let mut text = Text::with_value(value, Vector3::ZERO).with_height(1.0);
        text.common.owner_handle = owner;
        let text = doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 4.0, 0.0, 0.0);
        line.common.owner_handle = owner;
        let line = doc.add_entity(EntityType::Line(line)).unwrap();
        members.push((text, line));
    }
    let mut dim = DimensionAligned::new(Vector3::ZERO, Vector3::new(4.0, 0.0, 0.0));
    dim.base.block_name = "*D1".into();
    let dimension = doc.add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dim)))).unwrap();
    let mut table = Table::new(Vector3::new(0.0, 10.0, 0.0), 1, 1);
    table.block_record_handle = Some(table_block);
    let table = doc.add_entity(EntityType::Table(Box::new(table))).unwrap();
    let leader = MultiLeader::with_text("LEADER", Vector3::new(5.0, 20.0, 0.0), vec![Vector3::ZERO, Vector3::new(4.0, 20.0, 0.0)]);
    let leader = doc.add_entity(EntityType::MultiLeader(Box::new(leader))).unwrap();
    let tolerance = doc.add_entity(EntityType::Tolerance(Box::new(Tolerance::with_text(Vector3::new(0.0, 30.0, 0.0), r"{\Fgdt;j}%%v0.5")))).unwrap();
    let mut gap = LineTypeElement::space(4.0);
    gap.complex = Some(LineTypeComplexData { content: LineTypeComplexContent::Text { text: "LT".into() }, scale: 1.0, ..Default::default() });
    let mut linetype = LineType::new("LABELS");
    linetype.elements = vec![LineTypeElement::dash(6.0), gap];
    linetype.pattern_length = 10.0;
    doc.line_types.add(linetype).unwrap();
    let mut dashed = Line::from_coords(0.0, 40.0, 0.0, 50.0, 40.0, 0.0);
    dashed.common.linetype = "LABELS".into();
    let dashed = doc.add_entity(EntityType::Line(dashed)).unwrap();
    let options = SheetOptions { text: TextMode::Defer, ..Default::default() };
    let result = compile_with(&doc, &CompileOptions::default(), &options).unwrap();
    let belongs_to = |handle| {
        let sheet = &result;
        sheet.text.iter().filter(move |item| sheet.source(item.order).unwrap().object.handle == handle)
    };
    for (owner, (text, line)) in [dimension, table].into_iter().zip(members) {
        assert!(belongs_to(owner).any(|item| item.record.unwrap().handle == text));
        assert!(result.scene.strokes.iter().any(|s| {
            let source = result.source(s.order).unwrap();
            source.object.handle == owner && source.record.is_some_and(|r| r.handle == line)
        }));
    }
    for owner in [leader, tolerance, dashed] {
        let inline: Vec<_> = belongs_to(owner).collect();
        assert!(!inline.is_empty(), "no text from {owner:?}");
        assert!(inline.iter().all(|item| item.record.is_none()));
    }
    assert!(result.scene.glyphs.is_empty());
}
