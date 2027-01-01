#![cfg(feature = "render")]

use acadrust::entities::{AttributeDefinition, AttributeEntity, Dimension, DimensionDiameter, DimensionLinear, EntityType, Insert, Leader, Text, TextHorizontalAlignment};
use acadrust::render::{compile, compile_with, CompileOptions, DiagnosticKind, DrawingId, RecordId, Scene, SheetOptions};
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
fn a_fit_truetype_run_starts_at_its_first_point() {
    let mut doc = CadDocument::new();
    let options = use_font(&mut doc, "test.ttf", TTF);
    let from = Vector3::new(3.0, 4.0, 0.0);
    let to = Vector3::new(23.0, 14.0, 0.0);
    let mut text = Text::with_value("AB", from).with_height(3.0);
    text.horizontal_alignment = TextHorizontalAlignment::Fit;
    text.alignment_point = Some(to);
    doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
    let scene = compile(&doc, &options);
    assert_eq!(scene.glyphs[0].anchor, from, "the second point is the end, not the start");
}

#[test]
fn fit_shape_text_fills_the_distance_between_its_points() {
    let mut doc = CadDocument::new();
    let options = use_font(&mut doc, "test.shp", SHP);
    let from = Vector3::new(5.0, 3.0, 0.0);
    let mut text = Text::with_value("%%uAA%%u", from).with_height(6.0);
    text.horizontal_alignment = TextHorizontalAlignment::Fit;
    text.alignment_point = Some(from + Vector3::UNIT_X * 40.0);
    let handle = doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
    let (lo, hi) = x_extent(&compile(&doc, &options), handle);
    assert!((lo - 5.0).abs() < 1e-9 && (hi - 45.0).abs() < 1e-9, "fit ink spans {lo}..{hi}, expected 5..45");
}

#[test]
fn effective_text_width_is_not_multiplied_by_the_style_width() {
    let mut doc = CadDocument::new();
    let options = use_font(&mut doc, "test.shp", SHP);
    doc.text_styles.get_mut("Standard").unwrap().width_factor = 1.5;
    let mut text = Text::with_value("A", Vector3::ZERO).with_height(6.0);
    text.width_factor = 0.5;
    let text = doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
    let mut definition = AttributeDefinition::default();
    definition.tag = "A".into();
    definition.height = 6.0;
    definition.width_factor = 0.5;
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
fn the_generated_diameter_sign_matches_the_explicit_diameter_code() {
    let mut doc = CadDocument::new();
    let options = use_font(&mut doc, "test.ttf", TTF);
    let d = DimensionDiameter::new(Vector3::ZERO, Vector3::new(20.0, 0.0, 0.0));
    let d = doc.add_entity(EntityType::Dimension(Box::new(Dimension::Diameter(d)))).unwrap();
    let code = doc.add_entity(EntityType::Text(Box::new(Text::with_value("%%c", Vector3::ZERO)))).unwrap();
    let empty_set = doc.add_entity(EntityType::Text(Box::new(Text::with_value("∅", Vector3::ZERO)))).unwrap();
    let scene = compile(&doc, &options);
    let value = |handle| scene.glyphs.iter().find(|g| g.source.handle == handle).unwrap().text.as_str();
    assert_eq!(value(code), "Ø");
    assert_eq!(value(empty_set), "∅");
    assert!(value(d).starts_with(value(code)), "generated diameter label: {:?}", value(d));
}

#[test]
fn truetype_ink_missing_from_an_otherwise_drawn_label_is_reported() {
    let mut doc = CadDocument::new();
    let options = use_font(&mut doc, "test.ttf", TTF);
    let missing = '\u{10fffd}';
    let other = '\u{10fffc}';
    let label = doc.add_entity(EntityType::Text(Box::new(Text::with_value(format!("A{missing}{other}{missing}"), Vector3::ZERO)))).unwrap();
    let scene = compile(&doc, &options);
    assert!(scene.glyphs.iter().any(|g| g.source.handle == label && g.text.starts_with('A')));
    let reported: Vec<_> = scene.missing_glyphs.iter().map(|entry| (entry.source.handle, entry.character)).collect();
    assert_eq!(reported, [(label, missing), (label, other), (label, missing)]);
    let sheet = compile_with(&doc, &options, &SheetOptions { root: DrawingId(7), ..SheetOptions::default() }).unwrap();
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
