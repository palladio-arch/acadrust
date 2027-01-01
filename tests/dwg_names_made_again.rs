//! A drawn record that nobody touched, around which something changed: a layer,
//! a style, a block or another thing that it names was taken out of the drawing
//! and made again under the same name.
//!
//! A record holds no name of its layer but the layer's handle, and so do the
//! bytes that a save copies for an entity nobody changed. The thing made again
//! has another handle. The entity is what it was, but a copy of its bytes would
//! name what is no longer there: a reader would put the line on layer "0", and a
//! block reference would show nothing. Such a record is made anew.
//!
//! Each test holds the saved file by the handles that its records state, in
//! each format from AC1018 on, where records are copied, and in both ways of
//! reading. The drawings are made here; every record that counts has bits which
//! no save writes, so that a copied record can be told from one made anew. The
//! tests whose name begins with `control` hold the records that are still copied,
//! and what a look at the names must not take for a change.

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/own_bits.rs"]
mod own_bits;

use acadrust::entities::{
    AttributeDefinition, Circle, Dimension, DimensionAligned, Insert, Leader, Line, LwPolyline, MText, Table, Text,
    Tolerance,
};
use acadrust::objects::{BookColor, Material, ObjectType, PlaceHolder, VisualStyle};
use acadrust::tables::{DimStyle, LineType, TableEntry, TextStyle};
use acadrust::types::{Color, Vector2, Vector3};
use acadrust::{CadDocument, DwgWriter, DxfVersion, EntityType, Handle};
use dwg_records::{assert_none, read, write, Reading, Records, FORMATS, READINGS};
use own_bits::{add_block, add_layer, references, written_with_own_bits};
use std::io::Cursor;

const LAYER: &str = "Own layer";
const LINE_TYPE: &str = "Own line type";
const TEXT_STYLE: &str = "Own text style";
const DIM_STYLE: &str = "Own dimension style";
const BLOCK: &str = "Own block";
const TABLE_BLOCK: &str = "Own table";

/// What a drawn record can name, each in the drawing once.
#[derive(Copy, Clone, Debug, PartialEq)]
enum Thing {
    Layer,
    LineType,
    TextStyle,
    DimStyle,
    Block,
    /// The unnamed block with the lines of a dimension.
    DimBlock,
    Material,
    PlotStyle,
    VisualStyle,
    BookColor,
}

const TABLES: [Thing; 6] =
    [Thing::Layer, Thing::LineType, Thing::TextStyle, Thing::DimStyle, Thing::Block, Thing::DimBlock];
const OBJECTS: [Thing; 4] = [Thing::Material, Thing::PlotStyle, Thing::VisualStyle, Thing::BookColor];

impl Thing {
    fn is_in(self, version: DxfVersion) -> bool {
        match self {
            Self::Material => version >= DxfVersion::AC1021,
            Self::VisualStyle => version >= DxfVersion::AC1024,
            _ => true,
        }
    }

    /// The entities of the drawing that name it.
    fn named_by(self) -> &'static [&'static str] {
        match self {
            Self::Layer => &[
                "line", "circle", "text", "multiline text", "attribute definition", "light polyline",
                "block reference", "dimension", "leader", "tolerance",
            ],
            Self::LineType => &["line", "circle"],
            Self::TextStyle => &["text", "multiline text", "attribute definition"],
            Self::DimStyle => &["dimension", "leader", "tolerance"],
            Self::Block => &["block reference"],
            Self::DimBlock => &["dimension"],
            Self::Material => &["line of a material"],
            Self::PlotStyle => &["line of a plot style"],
            Self::VisualStyle => &["line of a visual style"],
            Self::BookColor => &["line of a book colour"],
        }
    }
}

struct Source {
    file: Vec<u8>,
    drawn: Vec<(&'static str, Handle)>,
    things: Vec<(Thing, Handle)>,
}

impl Source {
    fn handle(&self, kind: &str) -> Handle {
        self.drawn.iter().find(|(name, _)| *name == kind).expect("kind").1
    }

    fn thing(&self, thing: Thing) -> Handle {
        self.things.iter().find(|(known, _)| *known == thing).expect("thing").1
    }
}

fn text_style(doc: &mut CadDocument, name: &str) -> Handle {
    let mut style = TextStyle::new(name);
    style.handle = doc.allocate_handle();
    let handle = style.handle;
    doc.text_styles.add(style).unwrap();
    handle
}

/// An object that a drawn record can name, as a new one.
fn new_object(doc: &mut CadDocument, thing: Thing) -> Handle {
    let handle = doc.allocate_handle();
    let header = &doc.header;
    let (object, dictionary) = match thing {
        Thing::Material => {
            let mut material = Material::new();
            material.name = "Own material".into();
            material.handle = handle;
            material.owner = header.acad_material_dict_handle;
            (ObjectType::Material(Box::new(material)), header.acad_material_dict_handle)
        }
        Thing::PlotStyle => {
            let mut style = PlaceHolder::new();
            style.handle = handle;
            style.owner = header.acad_plotstylename_dict_handle;
            (ObjectType::PlaceHolder(style), header.acad_plotstylename_dict_handle)
        }
        Thing::VisualStyle => {
            let mut style = VisualStyle::new();
            style.description = "Own visual style".into();
            style.handle = handle;
            style.owner = header.acad_visualstyle_dict_handle;
            (ObjectType::VisualStyle(style), header.acad_visualstyle_dict_handle)
        }
        Thing::BookColor => {
            let mut color = BookColor::new();
            color.color = BOOK_COLOR;
            color.book_name = "OWN BOOK".into();
            color.color_name = "OWN COLOUR".into();
            color.handle = handle;
            color.owner = header.acad_color_dict_handle;
            (ObjectType::BookColor(color), header.acad_color_dict_handle)
        }
        other => panic!("{other:?} is in a table"),
    };
    doc.objects.insert(handle, object);
    let name = format!("{thing:?}");
    match doc.objects.get_mut(&dictionary) {
        Some(ObjectType::Dictionary(entries)) => {
            entries.entries.retain(|(entry, _)| *entry != name);
            entries.add_entry(name, handle);
        }
        Some(ObjectType::DictionaryWithDefault(entries)) => {
            entries.entries.retain(|(entry, _)| *entry != name);
            entries.entries.push((name, handle));
        }
        other => panic!("{thing:?}: its dictionary: {other:?}"),
    }
    handle
}

const BOOK_COLOR: Color = Color::Rgb { r: 12, g: 200, b: 77 };

fn source(version: DxfVersion) -> Source {
    let mut doc = CadDocument::with_version(version);
    let mut things = vec![(Thing::Layer, add_layer(&mut doc, LAYER))];
    let mut line_type = LineType::new(LINE_TYPE);
    line_type.handle = doc.allocate_handle();
    things.push((Thing::LineType, line_type.handle));
    doc.line_types.add(line_type).unwrap();
    things.push((Thing::TextStyle, text_style(&mut doc, TEXT_STYLE)));
    let mut dim_style = DimStyle::new(DIM_STYLE);
    dim_style.handle = doc.allocate_handle();
    things.push((Thing::DimStyle, dim_style.handle));
    doc.dim_styles.add(dim_style).unwrap();
    things.push((Thing::Block, add_block(&mut doc, BLOCK)));
    // The name by which a reading knows the second block of the list.
    things.push((Thing::DimBlock, add_block(&mut doc, "*D1")));
    for thing in OBJECTS {
        if thing.is_in(version) {
            things.push((thing, new_object(&mut doc, thing)));
        }
    }
    let of = |thing| things.iter().find(|(known, _)| *known == thing).map(|(_, handle)| *handle);

    let at = |x: f64, y: f64| Vector3::new(x, y, 0.0);
    let line = |y: f64| Line::from_points(at(0.0, y), at(10.0, y));
    let on_layer = |mut entity: EntityType| {
        entity.common_mut().layer = LAYER.into();
        entity
    };
    let mut plain = line(0.0);
    plain.common.linetype = LINE_TYPE.into();
    let mut circle = Circle::from_coords(5.0, 5.0, 0.0, 3.0);
    circle.common.linetype = LINE_TYPE.into();
    let mut text = Text::with_value("a text", at(1.0, 2.0)).with_height(2.5);
    text.style = TEXT_STYLE.into();
    let mut multiline = MText::with_value("two\\Plines", at(1.0, 9.0));
    multiline.style = TEXT_STYLE.into();
    let definition = AttributeDefinition::new("TAG".into(), "Prompt".into(), "value".into()).with_text_style(TEXT_STYLE);
    let mut dimension = DimensionAligned::new(at(0.0, 20.0), at(8.0, 20.0));
    dimension.base.style_name = DIM_STYLE.into();
    dimension.base.block_name = "*D1".into();
    let mut leader = Leader::from_vertices(vec![at(0.0, 30.0), at(4.0, 33.0), at(8.0, 33.0)]);
    leader.dimension_style = DIM_STYLE.into();
    let mut tolerance = Tolerance::with_text(at(0.0, 40.0), "{\\Fgdt;c}%%v0.1%%v%%v%%v%%v");
    tolerance.dimension_style_name = DIM_STYLE.into();
    let mut made = vec![
        ("line", on_layer(EntityType::Line(plain))),
        ("circle", on_layer(EntityType::Circle(circle))),
        ("text", on_layer(EntityType::Text(Box::new(text)))),
        ("multiline text", on_layer(EntityType::MText(Box::new(multiline)))),
        ("attribute definition", on_layer(EntityType::AttributeDefinition(Box::new(definition)))),
        (
            "light polyline",
            on_layer(EntityType::LwPolyline(LwPolyline::from_points(vec![Vector2::new(0.0, 0.0), Vector2::new(4.0, 3.0)]))),
        ),
        ("block reference", on_layer(EntityType::Insert(Box::new(Insert::new(BLOCK, at(7.0, 8.0)))))),
        ("dimension", on_layer(EntityType::Dimension(Box::new(Dimension::Aligned(dimension))))),
        ("leader", on_layer(EntityType::Leader(Box::new(leader)))),
        ("tolerance", on_layer(EntityType::Tolerance(Box::new(tolerance)))),
        ("line that names none", EntityType::Line(line(50.0))),
    ];
    if let Some(material) = of(Thing::Material) {
        let mut line = line(60.0);
        line.common.material_flags = 3;
        line.common.material_handle = Some(material);
        made.push(("line of a material", EntityType::Line(line)));
    }
    let mut styled = line(70.0);
    styled.common.plotstyle_flags = 3;
    styled.common.plotstyle_handle = of(Thing::PlotStyle);
    made.push(("line of a plot style", EntityType::Line(styled)));
    if let Some(style) = of(Thing::VisualStyle) {
        let mut line = line(80.0);
        line.common.full_visual_style_handle = Some(style);
        line.common.face_visual_style_handle = Some(style);
        line.common.edge_visual_style_handle = Some(style);
        made.push(("line of a visual style", EntityType::Line(line)));
    }
    let mut coloured = line(90.0);
    coloured.common.color = BOOK_COLOR;
    coloured.common.color_book_handle = of(Thing::BookColor);
    made.push(("line of a book colour", EntityType::Line(coloured)));

    let drawn: Vec<_> =
        made.into_iter().map(|(kind, entity)| (kind, doc.add_entity(entity).expect(kind))).collect();
    let handles: Vec<Handle> = drawn.iter().map(|(_, handle)| *handle).collect();
    let file = written_with_own_bits(&mut doc, &handles);

    let source = Source { file, drawn, things };
    let records = Records::of(&source.file);
    for (thing, named) in &source.things {
        let by: Vec<_> = source
            .drawn
            .iter()
            .filter(|(_, handle)| references(&records, handle.value()).contains(&named.value()))
            .map(|(kind, _)| *kind)
            .collect();
        assert_eq!(by, thing.named_by(), "{version:?}: the records that name the {thing:?}");
    }
    source
}

/// Gives a table's record another handle, behind the others of its table: what
/// a caller does who takes it out and adds one of the same name.
fn again<T: TableEntry>(table: &mut acadrust::tables::Table<T>, old: Handle, new: Handle) {
    let name = table.iter().find(|entry| entry.handle() == old).expect("record").name().to_owned();
    let mut entry = table.remove(&name).expect("record");
    entry.set_handle(new);
    table.add(entry).unwrap();
}

/// Takes out of the drawing what stands under `old` and makes it again under
/// the same name with the handle that is given back.
fn make_again(doc: &mut CadDocument, thing: Thing, old: Handle) -> Handle {
    if OBJECTS.contains(&thing) {
        doc.objects.remove(&old).expect("object");
        return new_object(doc, thing);
    }
    let new = doc.allocate_handle();
    match thing {
        Thing::Layer => again(&mut doc.layers, old, new),
        Thing::LineType => again(&mut doc.line_types, old, new),
        Thing::TextStyle => again(&mut doc.text_styles, old, new),
        Thing::DimStyle => again(&mut doc.dim_styles, old, new),
        _ => {
            again(&mut doc.block_records, old, new);
            let begin = doc.allocate_handle();
            let end = doc.allocate_handle();
            let block = doc.block_records.iter_mut().find(|block| block.handle == new).expect("block");
            (block.block_entity_handle, block.block_end_handle) = (begin, end);
        }
    }
    new
}

fn for_each_reading(mut check: impl FnMut(&Source, &Records, Reading, &mut Vec<String>)) {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let source = source(version);
        let before = Records::of(&source.file);
        for reading in READINGS {
            let mut here = Vec::new();
            check(&source, &before, reading, &mut here);
            wrong.extend(here.into_iter().map(|what| format!("{version:?} {reading:?}: {what}")));
        }
    }
    assert_none(&wrong);
}

fn is_copied(before: &Records, after: &Records, handle: Handle) -> bool {
    after.holds(handle.value()) && after.bytes(handle.value()) == before.bytes(handle.value())
}

/// `thing` made again: every record that named the old one, which its name leads
/// to the new one, names that and not the old one.
fn check_named_again(thing: Thing, by_name: &[&str]) {
    for_each_reading(|source, before, reading, wrong| {
        let old = source.thing(thing);
        let mut doc = read(&source.file, reading);
        let new = make_again(&mut doc, thing, old);
        let after = Records::of(&write(&doc));
        assert!(after.holds(new.value()) && !after.holds(old.value()), "{thing:?}: the file has the new one alone");
        for kind in by_name {
            let handle = source.handle(kind);
            let named = references(&after, handle.value());
            if !named.contains(&new.value()) || named.contains(&old.value()) {
                let copied = if is_copied(before, &after, handle) { "by its old bytes" } else { "made anew" };
                wrong.push(format!(
                    "{kind}, {copied}, names {named:X?}: the {thing:?} is {:X} now and was {:X}",
                    new.value(),
                    old.value()
                ));
            }
        }
    });
}

#[test]
fn a_record_names_the_layer_that_was_made_again() {
    check_named_again(Thing::Layer, Thing::Layer.named_by());
}

#[test]
fn a_record_names_the_line_type_that_was_made_again() {
    check_named_again(Thing::LineType, Thing::LineType.named_by());
}

#[test]
fn a_text_names_the_text_style_that_was_made_again() {
    check_named_again(Thing::TextStyle, Thing::TextStyle.named_by());
}

/// A tolerance keeps the handle of its style beside the name, so a record of it
/// that is made anew can name the old one again. It has a test of its own.
#[test]
fn a_dimension_and_a_leader_name_the_dimension_style_that_was_made_again() {
    check_named_again(Thing::DimStyle, &["dimension", "leader"]);
}

#[test]
fn a_block_reference_names_the_block_that_was_made_again() {
    check_named_again(Thing::Block, Thing::Block.named_by());
}

#[test]
fn a_dimension_names_its_block_that_was_made_again() {
    check_named_again(Thing::DimBlock, Thing::DimBlock.named_by());
}

/// `thing` made again, where an entity holds its handle and no name leads to
/// the new one. The record does not go out by its old bytes. Whether the old
/// handle is left out of it is asked where `is_left_out`; a plot style's and a
/// tolerance's stays, as it does in every record made from such an entity.
fn check_not_copied(thing: Thing, kind: &str, is_left_out: bool) {
    for_each_reading(|source, before, reading, wrong| {
        if !thing.is_in(before.version) {
            return;
        }
        let old = source.thing(thing);
        let handle = source.handle(kind);
        let mut doc = read(&source.file, reading);
        make_again(&mut doc, thing, old);
        let after = Records::of(&write(&doc));
        assert!(!after.holds(old.value()), "{thing:?}: the old one is not in the file");
        assert!(after.holds(handle.value()), "{kind} is in the file");
        if is_copied(before, &after, handle) {
            wrong.push(format!("{kind} went out by its old bytes and names {:X}, which is gone", old.value()));
        } else if is_left_out && references(&after, handle.value()).contains(&old.value()) {
            wrong.push(format!("{kind} was made anew and names {:X}, which is gone", old.value()));
        }
    });
}

#[test]
fn a_tolerance_whose_style_was_made_again_is_made_anew() {
    check_not_copied(Thing::DimStyle, "tolerance", false);
}

#[test]
fn a_record_whose_material_was_made_again_does_not_name_the_old_one() {
    check_not_copied(Thing::Material, "line of a material", true);
}

#[test]
fn a_record_whose_plot_style_was_made_again_is_made_anew() {
    check_not_copied(Thing::PlotStyle, "line of a plot style", false);
}

#[test]
fn a_record_whose_visual_style_was_made_again_does_not_name_the_old_one() {
    check_not_copied(Thing::VisualStyle, "line of a visual style", true);
}

/// A layer that is gone and not made again: the entity is on layer "0", as in
/// every record that a save makes of it.
#[test]
fn a_record_whose_layer_is_gone_names_the_layer_that_every_drawing_has() {
    for_each_reading(|source, _, reading, wrong| {
        let mut doc = read(&source.file, reading);
        let old = doc.layers.remove(LAYER).expect("layer").handle;
        let zero = doc.layers.get("0").expect("layer").handle;
        let after = Records::of(&write(&doc));
        for kind in Thing::Layer.named_by() {
            let named = after.common(source.handle(kind).value()).layer_handle;
            if named != zero.value() {
                wrong.push(format!("{kind} names {named:X}: layer \"0\" is {:X}, the one gone {:X}", zero.value(), old.value()));
            }
        }
    });
}

/// An object that is gone and not made again. A save leaves such a reference
/// out of a record that it makes.
#[test]
fn a_record_does_not_name_an_object_that_is_gone() {
    for_each_reading(|source, before, reading, wrong| {
        for thing in [Thing::Material, Thing::VisualStyle] {
            if !thing.is_in(before.version) {
                continue;
            }
            let gone = source.thing(thing);
            let mut doc = read(&source.file, reading);
            doc.objects.remove(&gone).expect("object");
            let after = Records::of(&write(&doc));
            assert!(!after.holds(gone.value()), "{thing:?} is not in the file");
            for kind in thing.named_by() {
                if references(&after, source.handle(kind).value()).contains(&gone.value()) {
                    wrong.push(format!("{kind} names {:X}, which is gone", gone.value()));
                }
            }
        }
    });
}

/// The same of a group, which is a reactor of its members, and of the entity's
/// own dictionary.
#[test]
fn a_record_does_not_name_a_group_or_a_dictionary_that_is_gone() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let mut doc = CadDocument::with_version(version);
        let line = doc.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 9.0, 0.0, 0.0))).unwrap();
        let group = doc.create_group("Own group", &[line]).unwrap();
        doc.ensure_xrecord(line, "Own data");
        let dictionary = doc.extension_dictionary_handle(line).expect("dictionary");
        let file = write(&doc);
        let named = references(&Records::of(&file), line.value());
        assert!(named.contains(&group.value()) && named.contains(&dictionary.value()), "{version:?}: the source");
        for reading in READINGS {
            for (what, gone) in [("group", group), ("dictionary", dictionary)] {
                let mut doc = read(&file, reading);
                doc.objects.remove(&gone).expect("object");
                let after = Records::of(&write(&doc));
                assert!(!after.holds(gone.value()), "{version:?} {reading:?}: the {what} is not in the file");
                if references(&after, line.value()).contains(&gone.value()) {
                    wrong.push(format!("{version:?} {reading:?}: the line names the {what} {:X}, which is gone", gone.value()));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The old handle is in the drawing again, but a record of another kind has it.
/// A look whether the handle is there finds it.
#[test]
fn a_record_names_the_new_layer_where_another_kind_has_the_old_handle() {
    for_each_reading(|source, _, reading, wrong| {
        let old = source.thing(Thing::Layer);
        let mut doc = read(&source.file, reading);
        let new = make_again(&mut doc, Thing::Layer, old);
        let mut style = TextStyle::new("Another");
        style.handle = old;
        doc.text_styles.add(style).unwrap();
        let after = Records::of(&write(&doc));
        assert!(after.holds(old.value()), "the text style has the old handle");
        for kind in Thing::Layer.named_by() {
            let named = after.common(source.handle(kind).value()).layer_handle;
            if named != new.value() {
                wrong.push(format!("{kind} has the layer {named:X}, not {:X}", new.value()));
            }
        }
    });
}

/// The way of writing AC1021 without compression prepares a document by itself.
#[test]
fn a_record_names_the_new_layer_in_a_file_without_compression() {
    let source = source(DxfVersion::AC1021);
    for reading in READINGS {
        let mut doc = read(&source.file, reading);
        let new = make_again(&mut doc, Thing::Layer, source.thing(Thing::Layer));
        let mut file = Cursor::new(Vec::new());
        DwgWriter::write_to_writer_no_lz77(&mut file, &doc).expect("write drawing");
        let after = Records::of(&file.into_inner());
        let wrong: Vec<_> = Thing::Layer
            .named_by()
            .iter()
            .map(|kind| (kind, after.common(source.handle(kind).value()).layer_handle))
            .filter(|(_, named)| *named != new.value())
            .map(|(kind, named)| format!("{reading:?}: {kind} has the layer {named:X}, not {:X}", new.value()))
            .collect();
        assert_none(&wrong);
    }
}

/// A block with very many entities is written in parts, side by side, each by a
/// writer of its own that has to know what is gone.
#[test]
fn every_record_of_a_large_block_names_the_new_layer() {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let old = add_layer(&mut doc, LAYER);
    let lines: Vec<Handle> = (0..3000)
        .map(|at| {
            let mut line = Line::from_coords(f64::from(at), 0.0, 0.0, f64::from(at), 5.0, 0.0);
            line.common.layer = LAYER.into();
            doc.add_entity(EntityType::Line(line)).unwrap()
        })
        .collect();
    let file = write(&doc);
    for reading in READINGS {
        let mut doc = read(&file, reading);
        let new = make_again(&mut doc, Thing::Layer, old);
        let after = Records::of(&write(&doc));
        let named: Vec<u64> = lines.iter().map(|line| after.common(line.value()).layer_handle).collect();
        let wrong = named.iter().filter(|named| **named != new.value()).count();
        assert_eq!(wrong, 0, "{reading:?}: of {} lines, so many do not name the new layer", lines.len());
    }
}

// ── What is still copied ────────────────────────────────────────────────────

/// An entity holds the name of its colour's book beside the handle, and a colour
/// that is not there under that handle is looked up by the name before a save,
/// in a step of its own.
#[test]
fn control_a_record_names_the_book_colour_that_was_made_again() {
    check_named_again(Thing::BookColor, Thing::BookColor.named_by());
}

/// A table's block is looked up by its name before the table is written, in a
/// step of its own.
#[test]
fn control_a_table_names_its_block_that_was_made_again() {
    for version in FORMATS {
        let mut doc = CadDocument::with_version(version);
        let old = add_block(&mut doc, TABLE_BLOCK);
        let mut table = Table::new(Vector3::new(0.0, 100.0, 0.0), 1, 1);
        table.block_name = TABLE_BLOCK.into();
        table.block_record_handle = Some(old);
        let table = doc.add_entity(EntityType::Table(Box::new(table))).unwrap();
        let file = write(&doc);
        assert!(references(&Records::of(&file), table.value()).contains(&old.value()), "{version:?}: the source");
        for reading in READINGS {
            let mut doc = read(&file, reading);
            let new = make_again(&mut doc, Thing::Block, old);
            let named = references(&Records::of(&write(&doc)), table.value());
            assert!(named.contains(&new.value()), "{version:?} {reading:?}: it names {named:X?}, not {:X}", new.value());
            assert!(!named.contains(&old.value()), "{version:?} {reading:?}: it names {:X}, which is gone", old.value());
        }
    }
}

/// Against a save that makes every record anew as soon as anything is gone: a
/// record made anew loses what this library does not hold of it.
#[test]
fn control_a_record_that_names_nothing_gone_goes_back_by_its_bytes() {
    for_each_reading(|source, before, reading, wrong| {
        for thing in TABLES.into_iter().chain(OBJECTS).filter(|thing| thing.is_in(before.version)) {
            let mut doc = read(&source.file, reading);
            make_again(&mut doc, thing, source.thing(thing));
            let after = Records::of(&write(&doc));
            for (kind, handle) in &source.drawn {
                if !thing.named_by().contains(kind) && !is_copied(before, &after, *handle) {
                    wrong.push(format!("{thing:?} made again: {kind}, which does not name it, was made anew"));
                }
            }
        }
    });
}

/// Against a save that looks at more than whether each handle still stands for
/// what it did: nothing is gone here. One of the same kind that has the old
/// handle is what the record says, and a layer that only got another name is
/// the same layer.
#[test]
fn control_a_record_goes_back_by_its_bytes_where_its_handles_stand_for_the_same() {
    for_each_reading(|source, before, reading, wrong| {
        let mut documents = vec![("untouched", read(&source.file, reading))];
        let mut doc = read(&source.file, reading);
        for thing in TABLES {
            let old = source.thing(thing);
            match thing {
                Thing::Layer => again(&mut doc.layers, old, old),
                Thing::LineType => again(&mut doc.line_types, old, old),
                Thing::TextStyle => again(&mut doc.text_styles, old, old),
                Thing::DimStyle => again(&mut doc.dim_styles, old, old),
                // Another place in the list would give an unnamed block another
                // number.
                _ => {}
            }
        }
        documents.push(("made again under the old handles", doc));
        let mut doc = read(&source.file, reading);
        doc.layers.rename(LAYER, "Another name").unwrap();
        documents.push(("the layer renamed", doc));
        let mut doc = read(&source.file, reading);
        add_layer(&mut doc, "One more");
        text_style(&mut doc, "One more");
        documents.push(("a layer and a style more", doc));
        for (what, doc) in documents {
            let after = Records::of(&write(&doc));
            for (kind, handle) in &source.drawn {
                if !is_copied(before, &after, *handle) {
                    wrong.push(format!("{what}: {kind} was made anew"));
                }
            }
        }
    });
}

/// An object that was taken out and put back is where it was: the whole file is
/// the one that a save of the untouched drawing gives.
#[test]
fn control_an_object_put_back_leaves_the_file_as_it_was() {
    for_each_reading(|source, before, reading, wrong| {
        let untouched = write(&read(&source.file, reading));
        for thing in OBJECTS.into_iter().filter(|thing| thing.is_in(before.version)) {
            let mut doc = read(&source.file, reading);
            let handle = source.thing(thing);
            let taken = doc.objects.remove(&handle).expect("object");
            doc.objects.insert(handle, taken);
            if write(&doc) != untouched {
                wrong.push(format!("{thing:?} taken out and put back: the file is another"));
            }
        }
    });
}

/// Taking a drawn record out is what users do all day, and a reactor may name
/// it. Against a save that counts drawn records among what is gone: the others
/// go back by their bytes, one that has the erased one for a reactor too.
#[test]
fn control_an_erased_entity_leaves_every_other_record_by_its_bytes() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let mut doc = CadDocument::with_version(version);
        let [erased, bound, other] = [0.0, 10.0, 20.0]
            .map(|y| doc.add_entity(EntityType::Line(Line::from_coords(0.0, y, 0.0, 9.0, y, 0.0))).unwrap());
        doc.get_entity_mut(bound).expect("line").common_mut().reactors.push(erased);
        let file = written_with_own_bits(&mut doc, &[erased, bound, other]);
        let before = Records::of(&file);
        assert_eq!(before.common(bound.value()).reactors, [erased.value()], "{version:?}: the source");
        for reading in READINGS {
            let mut doc = read(&file, reading);
            doc.remove_entity(erased).expect("line");
            let after = Records::of(&write(&doc));
            assert!(!after.holds(erased.value()), "{version:?} {reading:?}: the erased line is not in the file");
            for (what, line) in [("the line bound to it", bound), ("another line", other)] {
                if !is_copied(&before, &after, line) {
                    wrong.push(format!("{version:?} {reading:?}: {what} was made anew"));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// Drawings that other programs wrote, with nothing changed. A save prepares a
/// copy of the document, in which objects are folded away and one dictionary is
/// of another kind; against a look for what is gone in that copy.
#[test]
fn control_drawings_that_nobody_changed_give_their_lines_back_by_their_bytes() {
    const DRAWINGS: [(&str, &[u8], usize); 7] = [
        ("2007, a block", include_bytes!("fixtures/issue1583/annotative-block-2007.dwg"), 2),
        ("2010, mixed", include_bytes!("fixtures/issue1583/annotative-mixed-2010.dwg"), 2),
        ("2013, a block", include_bytes!("fixtures/issue1583/annotative-block-2013.dwg"), 2),
        ("2013, a dimension", include_bytes!("fixtures/associative/dimassoc-perpendicular.dwg"), 5),
        ("2018, a lookup", include_bytes!("fixtures/dynamic-blocks/lookup.dwg"), 20),
        ("2018, constraints", include_bytes!("fixtures/dynamic-blocks/constraints.dwg"), 20),
        ("2018, two moves", include_bytes!("fixtures/dynamic-blocks/xy.dwg"), 20),
    ];
    let mut wrong = Vec::new();
    for (name, file, least) in DRAWINGS {
        let before = Records::of(file);
        for reading in READINGS {
            let doc = read(file, reading);
            let after = Records::of(&write(&doc));
            let plain: Vec<Handle> = doc
                .entities()
                .filter(|entity| {
                    matches!(
                        entity,
                        EntityType::Line(_) | EntityType::Circle(_) | EntityType::Arc(_) | EntityType::Text(_)
                            | EntityType::LwPolyline(_)
                    )
                })
                .map(|entity| entity.common().handle)
                .filter(|handle| before.holds(handle.value()))
                .collect();
            let copied = plain.iter().filter(|handle| is_copied(&before, &after, **handle)).count();
            if copied != plain.len() || copied < least {
                wrong.push(format!("{name} {reading:?}: {copied} of {} records by their bytes, at least {least}", plain.len()));
            }
        }
    }
    assert_none(&wrong);
}
