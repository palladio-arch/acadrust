#![cfg(feature = "render")]

use acadrust::entities::{AttributeDefinition, AttributeEntity, Dimension, DimensionDiameter, DimensionLinear, EntityType, Insert, Leader, Text, TextHorizontalAlignment};
use acadrust::render::{compile, compile_with, CompileOptions, DiagnosticKind, DrawingId, RecordId, Scene, SheetOptions, TextContent, TextMode};
use acadrust::tables::{BlockRecord, DimStyle};
use acadrust::types::{Handle, Vector3};
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::CadDocument;

const TTF: &[u8] = include_bytes!("data/acadrust-test.ttf");
// A's stroke spans 8 units with a 10-unit advance and a 6-unit cap height.
const SHP: &[u8] = b"*0,4,TEST\n6,2,0,0\n*65,12,A\n1,8,(4,6),8,(4,-6),2,8,(2,0),0\n";

fn use_font(doc: &mut CadDocument, name: &str, bytes: &[u8]) -> CompileOptions {
    let style = doc.text_styles.get_mut("Standard").unwrap();
    style.font_file = name.into();
    CompileOptions {
        font_files: vec![(name.into(), bytes.to_vec())],
        ..CompileOptions::default()
    }
}

fn x_extent(scene: &Scene, handle: Handle) -> (f64, f64) {
    scene.strokes.iter().filter(|s| s.source.handle == handle)
        .flat_map(|s| &s.points).fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| (lo.min(p.x), hi.max(p.x)))
}

#[test]
fn an_ordinary_leader_uses_its_own_arrow_size_and_scale_over_the_style() {
    let mut doc = CadDocument::new();
    let mut style = DimStyle::new("LeaderStyle");
    style.dimasz = 2.0;
    style.dimscale = 1.0;
    doc.dim_styles.add(style).unwrap();
    let mut leader = Leader::two_point(Vector3::ZERO, Vector3::new(40.0, 0.0, 0.0));
    leader.dimension_style = "LeaderStyle".into();
    leader.arrow_size = 2.0;
    leader.arrow_enabled = true;
    let mut record = ExtendedDataRecord::new("ACAD");
    for value in [XDataValue::String("DSTYLE".into()), XDataValue::ControlString("{".into()),
        XDataValue::Integer16(41), XDataValue::Real(3.0), XDataValue::Integer16(40), XDataValue::Real(2.0),
        XDataValue::ControlString("}".into())] {
        record.add_value(value);
    }
    leader.common.extended_data.add_record(record);
    let handle = doc.add_entity(EntityType::Leader(Box::new(leader))).unwrap();
    let scene = compile(&doc, &CompileOptions::default());
    let arrow = scene.fills.iter().find(|f| f.source.handle == handle).expect("leader arrow");
    let length = arrow.triangles.iter().map(|p| p.x).reduce(f64::max).unwrap();
    assert!((length - 6.0).abs() < 1e-9, "arrow has length {length}; DIMASZ 3 × DIMSCALE 2 gives 6");
}

#[test]
#[expect(clippy::iter_over_hash_type, reason = "independent layout flag changes do not depend on iteration order")]
fn the_plotted_leader_shaft_and_tip_take_the_style() {
    let mut doc = CadDocument::new();
    for object in doc.objects.values_mut() {
        if let acadrust::objects::ObjectType::Layout(layout) = object {
            layout.plot_flags.print_lineweights = true;
        }
    }
    let mut style = DimStyle::new("Blue");
    style.dimasz = 95.0;
    style.dimscale = 1.0;
    style.dimclrd = 5;
    style.dimlwd = 35;
    doc.dim_styles.add(style).unwrap();
    let mut leader = Leader::two_point(Vector3::ZERO, Vector3::UNIT_X * 200.0);
    leader.dimension_style = "Blue".into();
    leader.arrow_enabled = true;
    let handle = doc.add_entity(EntityType::Leader(Box::new(leader))).unwrap();
    let options = CompileOptions { skip_non_plot_layers: true, ..Default::default() };
    let scene = compile(&doc, &options);
    let shaft = scene.strokes.iter().find(|stroke| stroke.source.handle == handle).unwrap();
    assert_eq!(shaft.style.rgb, [0, 0, 255]);
    assert!((shaft.style.lineweight_mm - 0.35).abs() < 1e-9);
    assert!((shaft.points[0].x - 95.0).abs() < 1e-9);
    let tip = scene.fills.iter().find(|fill| fill.source.handle == handle).unwrap();
    assert_eq!(tip.style.rgb, [0, 0, 255]);
    let extent = tip.triangles.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| (lo.min(p.y), hi.max(p.y)));
    assert!((extent.1 - extent.0 - 95.0 / 3.0).abs() < 1e-9);
}

/// Where the style, or what the object overrides of it, says ByBlock, the
/// lines and arrows of a leader, and of a dimension without a stored picture,
/// have the colour, weight and linetype of the object itself: its own, its
/// layer's, or those of the reference that holds it.
#[test]
#[expect(clippy::iter_over_hash_type, reason = "independent layout flag changes do not depend on iteration order")]
fn a_style_by_block_is_the_look_of_the_leader_or_dimension_itself() {
    use acadrust::entities::EntityCommon;
    use acadrust::tables::{Layer, LineType, LineTypeElement};
    use acadrust::types::{Color, LineWeight};

    let look = |common: &mut EntityCommon, from: &str, color: Color| {
        (common.color, common.line_weight, common.linetype) = match from {
            "own" => (color, LineWeight::from_value(50), "DASHES".into()),
            "layer" => (Color::ByLayer, LineWeight::ByLayer, "ByLayer".into()),
            _ => (Color::ByBlock, LineWeight::ByBlock, "ByBlock".into()),
        };
        if from == "layer" {
            common.layer = "LOOK".into();
        }
    };
    let overrides = || {
        let mut record = ExtendedDataRecord::new("ACAD");
        record.values = vec![XDataValue::String("DSTYLE".into()), XDataValue::ControlString("{".into()),
            XDataValue::Integer16(176), XDataValue::Integer16(0), XDataValue::Integer16(371), XDataValue::Integer16(-2),
            XDataValue::ControlString("}".into())];
        record
    };
    for (from, overridden, rgb) in [
        ("own", false, [255, 0, 0]), ("layer", false, [0, 255, 0]), ("block", false, [0, 0, 255]), ("own", true, [255, 0, 0]),
    ] {
        for dimension in [false, true] {
            let mut doc = CadDocument::new();
            doc.header.lineweight_display = true;
            for object in doc.objects.values_mut() {
                if let acadrust::objects::ObjectType::Layout(layout) = object {
                    layout.plot_flags.print_lineweights = true;
                }
            }
            let mut pattern = LineType::new("DASHES");
            pattern.elements = vec![LineTypeElement::dash(10.0), LineTypeElement::space(5.0)];
            pattern.pattern_length = 15.0;
            doc.line_types.add(pattern).unwrap();
            let mut layer = Layer::with_color("LOOK", Color::Index(3));
            (layer.line_weight, layer.line_type) = (LineWeight::from_value(50), "DASHES".into());
            doc.layers.add(layer).unwrap();
            let mut style = DimStyle::new("Look");
            (style.dimasz, style.dimscale) = (10.0, 1.0);
            (style.dimclrd, style.dimlwd) = if overridden { (6, 35) } else { (0, -2) };
            style.dimltex_handle = doc.header.byblock_linetype_handle;
            assert!(!style.dimltex_handle.is_null());
            (style.dimse1, style.dimse2) = (true, true);
            doc.dim_styles.add(style).unwrap();

            let mut entity = if dimension {
                let mut linear = DimensionLinear::new(Vector3::ZERO, Vector3::UNIT_X * 200.0);
                linear.definition_point = Vector3::new(200.0, 20.0, 0.0);
                let mut dimension = Dimension::Linear(linear);
                let base = dimension.base_mut();
                (base.definition_point, base.style_name, base.user_text) = (Vector3::new(200.0, 20.0, 0.0), "Look".into(), Some(" ".into()));
                EntityType::Dimension(Box::new(dimension))
            } else {
                let mut leader = Leader::two_point(Vector3::ZERO, Vector3::UNIT_X * 200.0);
                (leader.dimension_style, leader.arrow_enabled) = ("Look".into(), true);
                EntityType::Leader(Box::new(leader))
            };
            look(entity.common_mut(), from, Color::Index(1));
            if overridden {
                entity.common_mut().extended_data.add_record(overrides());
            }
            if from == "block" {
                let mut block = BlockRecord::new("HOLDER");
                block.handle = doc.allocate_handle();
                entity.common_mut().owner_handle = block.handle;
                doc.block_records.add(block).unwrap();
                let mut holder = Insert::new("HOLDER", Vector3::ZERO);
                look(&mut holder.common, "own", Color::Index(5));
                doc.add_entity(EntityType::Insert(Box::new(holder))).unwrap();
            }
            let handle = doc.add_entity(entity).unwrap();
            for plot in [true, false] {
                let scene = compile(&doc, &CompileOptions { skip_non_plot_layers: plot, ..Default::default() });
                let case = format!("{from}, overridden: {overridden}, dimension: {dimension}, plot: {plot}");
                let strokes: Vec<_> = scene.strokes.iter().filter(|stroke| stroke.source.handle == handle).collect();
                assert!(strokes.iter().all(|stroke| stroke.style.rgb == rgb), "{case}: {:?}", strokes[0].style.rgb);
                assert!(strokes.len() > 5, "{case}: {} dashes", strokes.len());
                for stroke in strokes {
                    assert!((stroke.style.lineweight_mm - 0.5).abs() < 1e-9, "{case}: {}", stroke.style.lineweight_mm);
                }
                let mut arrows = scene.fills.iter().filter(|fill| fill.source.handle == handle).peekable();
                assert!(arrows.peek().is_some(), "{case}: no arrow");
                assert!(arrows.all(|fill| fill.style.rgb == rgb), "{case}: arrow");
            }
        }
    }
}

/// Beside its text a plotted leader goes on under the text to its far end:
/// the gap and the saved width of the text, level, to the side it comes in
/// from. With the text centred on the line (DIMTAD 0) it ends at its last
/// vertex, as without a text.
#[test]
fn a_plotted_leader_runs_on_under_its_text() {
    use acadrust::entities::{LeaderCreationType, LeaderPathType, MText};
    let (straight, spline) = (LeaderPathType::StraightLine, LeaderPathType::Spline);
    let hooked = [(7.0, 4.0), (12.0, 4.0)];
    // Path, vertices after the tip, the text's saved width, DIMTAD, where the line ends.
    let cases: [(_, &[(f64, f64)], _, _, _); 8] = [
        (straight, &hooked, Some(6.0), 1, (21.0, 4.0)),
        (straight, &[(-7.0, 4.0), (-12.0, 4.0)], Some(6.0), 1, (-21.0, 4.0)),
        (spline, &[(5.0, 1.0), (6.0, 6.0), (9.0, 9.0)], Some(6.0), 1, (18.0, 9.0)),
        (straight, &[(12.0, 1.0)], Some(6.0), 1, (21.0, 1.0)),
        // The text it names is not in the drawing.
        (straight, &hooked, Some(0.0), 1, (15.0, 4.0)),
        (straight, &hooked, Some(6.0), 0, (12.0, 4.0)),
        (spline, &hooked, Some(6.0), 0, (12.0, 4.0)),
        (straight, &hooked, None, 1, (12.0, 4.0)),
    ];
    for (path, vertices, text, above, end) in cases {
        let mut doc = CadDocument::new();
        let style = doc.dim_styles.get_mut("Standard").unwrap();
        (style.dimgap, style.dimscale, style.dimtad) = (2.0, 1.5, above);
        let mut leader = Leader::new();
        leader.arrow_enabled = false;
        leader.path_type = path;
        leader.creation_type = if text.is_some() { LeaderCreationType::WithText } else { LeaderCreationType::NoAnnotation };
        leader.vertices = std::iter::once(Vector3::ZERO)
            .chain(vertices.iter().map(|&(x, y)| Vector3::new(x, y, 0.0))).collect();
        if let Some(width) = text.filter(|width| *width > 0.0) {
            let mut text = MText::new();
            text.extents_width = width;
            leader.annotation_handle = doc.add_entity(EntityType::MText(Box::new(text))).unwrap();
        }
        // One that names a text and leaves unsaid what it is ends as it does once it is saved.
        let unsaid = (!leader.annotation_handle.is_null()).then_some(LeaderCreationType::NoAnnotation);
        for kind in std::iter::once(leader.creation_type).chain(unsaid) {
            leader.creation_type = kind;
            let handle = doc.add_entity(EntityType::Leader(Box::new(leader.clone()))).unwrap();
            let scene = compile(&doc, &CompileOptions { skip_non_plot_layers: true, ..Default::default() });
            let strokes: Vec<_> = scene.strokes.iter().filter(|stroke| stroke.source.handle == handle).collect();
            let far = strokes.iter().flat_map(|stroke| &stroke.points).copied()
                .max_by(|a, b| a.x.abs().total_cmp(&b.x.abs())).unwrap();
            assert!((far - Vector3::new(end.0, end.1, 0.0)).length() < 1e-9, "{vertices:?} {text:?} DIMTAD {above}: ends at {far:?}");
            if path == spline && above == 1 {
                let level = strokes.iter().flat_map(|stroke| &stroke.curves).any(|curve| matches!(curve,
                    acadrust::render::Curve::Cubic { p2, p3, .. } if p3.x == 9.0 && p2.x < p3.x && (p2.y - p3.y).abs() < 1e-9));
                assert!(level, "the curve turns level into the line under the text");
            }
        }
    }
}

#[test]
fn a_plotted_leader_whose_first_stretch_is_shorter_than_its_arrow_has_none() {
    let mut doc = CadDocument::new();
    let style = doc.dim_styles.get_mut("Standard").unwrap();
    (style.dimasz, style.dimscale) = (2.5, 1.0);
    let mut leader = Leader::new();
    leader.vertices = vec![Vector3::ZERO, Vector3::new(1.0, 1.0, 0.0), Vector3::new(6.0, 7.0, 0.0)];
    let handle = doc.add_entity(EntityType::Leader(Box::new(leader))).unwrap();
    let scene = compile(&doc, &CompileOptions { skip_non_plot_layers: true, ..Default::default() });
    assert!(scene.fills.is_empty());
    let line = scene.strokes.iter().find(|stroke| stroke.source.handle == handle).unwrap();
    assert_eq!(line.points[0], Vector3::ZERO);
}

#[test]
fn a_run_through_leader_arrow_keeps_the_shaft_at_its_tip() {
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("_Oblique");
    block.handle = doc.allocate_handle();
    let block_handle = block.handle;
    doc.block_records.add(block).unwrap();
    let mut tick = acadrust::entities::Line::from_coords(-0.2, -0.2, 0.0, 0.2, 0.2, 0.0);
    tick.common.owner_handle = block_handle;
    let tick = doc.add_entity(EntityType::Line(tick)).unwrap();
    let mut style = DimStyle::new("Tick");
    style.dimasz = 5.0;
    style.dimldrblk = block_handle;
    doc.dim_styles.add(style).unwrap();
    let mut leader = Leader::two_point(Vector3::ZERO, Vector3::new(40.0, 0.0, 0.0));
    leader.dimension_style = "Tick".into();
    leader.arrow_enabled = true;
    let leader = doc.add_entity(EntityType::Leader(Box::new(leader))).unwrap();
    let sheet = compile_with(&doc, &CompileOptions::default(), &SheetOptions::default()).unwrap();
    let shaft = sheet.scene.strokes.iter().find(|s| s.source.handle == leader).unwrap();
    assert_eq!(shaft.points[0], Vector3::ZERO);
    let tick = sheet.scene.strokes.iter().find(|s| s.source.handle == tick).unwrap();
    let source = sheet.source(tick.order).unwrap();
    assert_eq!(source.object.handle, leader);
    assert_eq!(source.record.map(|record| record.handle), Some(tick.source.handle));
    assert!(source.instances.is_empty());
}

#[test]
fn plotted_constant_definitions_render_their_value_not_their_tag() {
    let mut doc = CadDocument::new();
    let mut options = use_font(&mut doc, "test.ttf", TTF);
    options.skip_non_plot_layers = true;
    let mut block = BlockRecord::new("LABEL");
    block.handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).unwrap();
    let mut definition = AttributeDefinition::constant("FIELD", "45%%d %%uAB%%u");
    definition.common.owner_handle = owner;
    let constant = doc.add_entity(EntityType::AttributeDefinition(Box::new(definition))).unwrap();
    let mut variable = AttributeDefinition::new("MISSING".into(), "Prompt".into(), "DO NOT DRAW".into());
    variable.common.owner_handle = owner;
    let variable = doc.add_entity(EntityType::AttributeDefinition(Box::new(variable))).unwrap();
    let standalone = AttributeDefinition::constant("VISIBLE TAG", "NOT THE TAG");
    let standalone = doc.add_entity(EntityType::AttributeDefinition(Box::new(standalone))).unwrap();
    doc.add_entity(EntityType::Insert(Box::new(Insert::new("LABEL", Vector3::ZERO)))).unwrap();
    let scene = compile(&doc, &options);
    let value = |handle| scene.glyphs.iter().find(|g| g.source.handle == handle).map(|g| g.text.as_str());
    assert_eq!(value(constant), Some("45° AB"));
    assert!(scene.strokes.iter().any(|stroke| stroke.source.handle == constant), "the underline is missing");
    let deferred = compile_with(&doc, &options, &SheetOptions { text: TextMode::Defer, ..Default::default() }).unwrap();
    assert!(deferred.text.iter().any(|item| matches!(&item.content,
        TextContent::SingleLine(line) if line.value == "45%%d %%uAB%%u")));
    assert_eq!(value(variable), None);
    assert_eq!(value(standalone), Some("VISIBLE TAG"));
}

#[test]
fn fit_and_aligned_truetype_use_the_saved_start_slope_and_size() {
    let mut doc = CadDocument::new();
    let options = use_font(&mut doc, "test.ttf", TTF);
    let start = Vector3::new(3.0, 4.0, 0.0);
    for alignment in [TextHorizontalAlignment::Fit, TextHorizontalAlignment::Aligned] {
        let mut text = Text::with_value("AB", start).with_height(3.0);
        text.horizontal_alignment = alignment;
        text.alignment_point = Some(Vector3::new(23.0, 14.0, 0.0));
        text.rotation = std::f64::consts::FRAC_PI_2;
        text.width_factor = 0.5;
        doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
    }
    let scene = compile(&doc, &options);
    assert_eq!(scene.glyphs.len(), 2);
    for run in &scene.glyphs {
        assert_eq!(run.anchor, start);
        assert!((run.axis_x - Vector3::UNIT_Y).length() < 1e-9);
        assert!((run.height - 3.0).abs() < 1e-9);
        assert!((run.width_factor - 0.5).abs() < 1e-9);
    }
}

#[test]
fn fitted_text_uses_its_saved_start_in_the_object_plane() {
    for (font, bytes) in [("test.ttf", TTF), ("test.shp", SHP)] {
        let mut doc = CadDocument::new();
        let options = use_font(&mut doc, font, bytes);
        let mut text = Text::with_value("%%uAA%%u", Vector3::new(3.0, 4.0, 0.0)).with_height(6.0);
        text.horizontal_alignment = TextHorizontalAlignment::Fit;
        text.alignment_point = Some(Vector3::new(43.0, 4.0, 0.0));
        text.normal = -Vector3::UNIT_Z;
        let handle = doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
        let scene = compile(&doc, &options);
        if let Some(run) = scene.glyphs.first() {
            assert_eq!(run.anchor, Vector3::new(-3.0, 4.0, 0.0));
            assert_eq!(run.axis_x, -Vector3::UNIT_X);
        }
        let (lo, hi) = x_extent(&scene, handle);
        assert!(lo > -43.0 && (hi + 3.0).abs() < 1e-9, "{font} ink spans {lo}..{hi}");
    }
}

#[test]
fn fit_shape_text_keeps_its_stored_width() {
    let mut doc = CadDocument::new();
    let options = use_font(&mut doc, "test.shp", SHP);
    let from = Vector3::new(5.0, 3.0, 0.0);
    let mut text = Text::with_value("%%uAA%%u", from).with_height(6.0);
    text.horizontal_alignment = TextHorizontalAlignment::Fit;
    text.alignment_point = Some(from + Vector3::UNIT_X * 40.0);
    let handle = doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
    let (lo, hi) = x_extent(&compile(&doc, &options), handle);
    // The underline spans both 10-unit glyph advances, not the 40-unit alignment.
    assert!((lo - 5.0).abs() < 1e-9 && (hi - 25.0).abs() < 1e-9, "fit ink spans {lo}..{hi}, expected 5..25");
}

#[test]
fn effective_text_width_is_not_multiplied_by_the_style_width() {
    let mut doc = CadDocument::new();
    let options = use_font(&mut doc, "test.shp", SHP);
    doc.text_styles.get_mut("Standard").unwrap().width_factor = 1.5;
    let mut text = Text::with_value("A", Vector3::ZERO).with_height(6.0);
    text.width_factor = 0.5;
    let text = doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
    let definition = AttributeDefinition {
        tag: "A".into(),
        height: 6.0,
        width_factor: 0.5,
        ..AttributeDefinition::default()
    };
    let definition = doc.add_entity(EntityType::AttributeDefinition(Box::new(definition))).unwrap();
    doc.block_records.add(BlockRecord::new("HOLDER")).unwrap();
    let mut attribute = AttributeEntity::new("TAG".into(), "A".into());
    attribute.common.handle = doc.allocate_handle();
    attribute.height = 6.0;
    attribute.width_factor = 0.5;
    let attribute_handle = attribute.common.handle;
    let mut insert = Insert::new("HOLDER", Vector3::ZERO);
    insert.attributes.push(attribute);
    doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
    let scene = compile(&doc, &options);
    let widths = [text, definition, attribute_handle].map(|h| { let (lo, hi) = x_extent(&scene, h); hi - lo });
    assert!(widths.iter().all(|w| (w - 4.0).abs() < 1e-9), "TEXT, ATTDEF and ATTRIB widths: {widths:?}");
}

#[test]
fn paragraph_runs_use_the_style_width_and_measure_it_for_placement() {
    let mut doc = CadDocument::new();
    let options = use_font(&mut doc, "test.ttf", TTF);
    doc.text_styles.get_mut("Standard").unwrap().width_factor = 0.5;
    let mut mtext = acadrust::entities::MText::new();
    mtext.value = r"AA{\W2;BB}CC".into();
    mtext.height = 6.0;
    let mark = doc.add_entity(EntityType::MText(Box::new(mtext))).unwrap();
    let scene = compile(&doc, &options);
    let glyph = |text| scene.glyphs.iter().find(|glyph| glyph.source.handle == mark && glyph.text == text).unwrap();
    let (a, b, c) = (glyph("AA"), glyph("BB"), glyph("CC"));
    assert!((a.width_factor - 0.5).abs() < 1e-9 && (b.width_factor - 1.0).abs() < 1e-9
        && (c.width_factor - 0.5).abs() < 1e-9, "showing widths {:?}", [a.width_factor,b.width_factor,c.width_factor]);
    assert!(a.anchor.x < b.anchor.x && b.anchor.x < c.anchor.x);
}

#[test]
fn diameter_text_preserves_its_raw_sign_and_uses_the_selected_face_for_ink() {
    let mut doc = CadDocument::new();
    let options = use_font(&mut doc, "test.ttf", TTF);
    let d = DimensionDiameter::new(Vector3::ZERO, Vector3::new(20.0, 0.0, 0.0));
    let d = doc.add_entity(EntityType::Dimension(Box::new(Dimension::Diameter(d)))).unwrap();
    let code = doc.add_entity(EntityType::Text(Box::new(Text::with_value("%%c", Vector3::ZERO)))).unwrap();
    let empty_set = doc.add_entity(EntityType::Text(Box::new(Text::with_value("∅", Vector3::ZERO)))).unwrap();
    let scene = compile(&doc, &options);
    let value = |handle| scene.glyphs.iter().find(|g| g.source.handle == handle).unwrap().text.as_str();
    let face = fontdue::Font::from_bytes(TTF, fontdue::FontSettings::default()).unwrap();
    let display = if face.lookup_glyph_index('∅') == 0 && face.lookup_glyph_index('Ø') != 0 {
        "Ø"
    } else {
        "∅"
    };
    assert_eq!(value(code), display);
    assert_eq!(value(empty_set), display);
    assert!(value(d).starts_with(display), "generated diameter label: {:?}", value(d));
    let sheet = compile_with(&doc, &options, &SheetOptions::default()).unwrap();
    let d_text = sheet.scene.glyphs.iter().find(|glyph| glyph.source.handle == d).unwrap();
    let source = sheet.source(d_text.order).unwrap();
    assert_eq!(source.object.handle, d);
    assert_eq!(source.record, None);
    let deferred = compile_with(&doc, &options, &SheetOptions { text: TextMode::Defer, ..Default::default() }).unwrap();
    let authored_code = deferred.text.iter().find(|item| item.record.is_some_and(|record| record.handle == code)).unwrap();
    assert!(matches!(&authored_code.content, TextContent::SingleLine(line) if line.value == "%%c"));
    assert!(deferred.text.iter().any(|item| matches!(&item.content,
        TextContent::Paragraph(paragraph) if (paragraph.value.contains('∅') || paragraph.value.contains("\\U+2205"))
            && !paragraph.value.contains('Ø')
    )));
}

#[test]
fn a_shape_font_prefers_the_real_diameter_or_draws_its_alternate() {
    const ALTERNATE: &str = "*0,4,TEST\n6,2,0,0\n*216,6,ALT\n1,8,(6,0),2,0\n";
    const TRUE_SIGN: &str = "*8709,6,DIAMETER\n1,8,(3,0),2,0\n";
    for (real, width) in [(false, 6.0), (true, 3.0)] {
        let mut doc = CadDocument::new();
        let bytes = if real { format!("{ALTERNATE}{TRUE_SIGN}") } else { ALTERNATE.to_owned() };
        let options = use_font(&mut doc, "test.shp", bytes.as_bytes());
        let labels = ["%%c", "∅", "Ø"].map(|value| {
            let text = Text::with_value(value, Vector3::ZERO).with_height(6.0);
            doc.add_entity(EntityType::Text(Box::new(text))).unwrap()
        });
        let scene = compile(&doc, &options);
        for (handle, expected) in labels.into_iter().zip([width, width, 6.0]) {
            let (lo, hi) = x_extent(&scene, handle);
            assert!((hi - lo - expected).abs() < 1e-9, "real glyph present: {real}, ink: {lo}..{hi}, expected {expected}");
        }
    }
}

#[test]
fn truetype_ink_missing_from_an_otherwise_drawn_label_is_reported() {
    let mut doc = CadDocument::new();
    let options = use_font(&mut doc, "test.ttf", TTF);
    let missing = '\u{10fffd}';
    let other = '\u{10fffc}';
    let label = doc.add_entity(EntityType::Text(Box::new(Text::with_value(format!("A{missing}{other}{missing}"), Vector3::ZERO)))).unwrap();
    let sheet = compile_with(&doc, &options, &SheetOptions { root: DrawingId(7), ..SheetOptions::default() }).unwrap();
    assert!(sheet.scene.glyphs.iter().any(|g| g.source.handle == label && g.text.starts_with('A')));
    let typed: Vec<_> = sheet.diagnostics.iter().filter_map(|entry| match entry.kind {
        DiagnosticKind::MissingGlyph(character) => Some((entry.source.object, character)),
        _ => None,
    }).collect();
    let object = RecordId { drawing: DrawingId(7), handle: label };
    assert_eq!(typed, [(object, missing), (object, other), (object, missing)]);
}

#[test]
fn dimension_text_in_a_shape_font_centers_on_the_measured_advance() {
    let mut doc = CadDocument::new();
    let options = use_font(&mut doc, "test.shp", SHP);
    let mut dimension = DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(50.0, 0.0, 0.0));
    dimension.definition_point.y = 10.0;
    dimension.base.text_middle_point = Vector3::new(25.0, 10.0, 0.0);
    dimension.base.set_text_override(Some("AA".into()));
    dimension.base.text_user_positioned = true;
    let mut style = DimStyle::new("Measured");
    style.dimtxt = 6.0;
    style.dimtxsty = "Standard".into();
    doc.dim_styles.add(style).unwrap();
    dimension.base.style_name = "Measured".into();
    let handle = doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dimension)))).unwrap();
    let scene = compile(&doc, &options);
    // The glyphs have a sloping stroke; the dimension and extension lines do not.
    let start = scene.strokes.iter().filter(|s| s.source.handle == handle && s.points.windows(2).any(|pair| {
        let delta = pair[1] - pair[0];
        delta.x.abs() > 1e-9 && delta.y.abs() > 1e-9
    })).flat_map(|s| &s.points).map(|p| p.x).reduce(f64::min).expect("dimension lettering");
    assert!((start - 15.0).abs() < 1e-9, "two 10-unit advances should start at 15, got {start}");
}
