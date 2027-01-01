//! What a stored record must not say once something beside it changed, asked
//! where a save of the whole drawing does not show it: of single records that
//! a caller asks for, of a block whose mark is cleared, of the count of the
//! blocks, and of a number that something of another kind has now.
//!
//! The tests whose name begins with `control` pass without the mends as well.
//! They hold what is made anew for the save's own reasons, and the order of the
//! records in the file.

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/own_bits.rs"]
mod own_bits;

use acadrust::count::{block_counts, block_instances, evaluate, single_json};
use acadrust::entities::{Insert, Line, Viewport};
use acadrust::io::dwg::dwg_stream_writers::handle_writer::write_handles;
use acadrust::objects::{Dictionary, Material, ObjectType, VisualStyle};
use acadrust::tables::AppId;
use acadrust::types::{Color, Vector3};
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::{CadDocument, DwgWriter, DxfReader, DxfVersion, DxfWriter, EntityType, Handle};
use dwg_records::{
    assert_none, read, read_without_bytes, with_sections, write, Reading, Records, FORMATS, READINGS,
};
use own_bits::{add_block, add_layer, as_bits, begin_name, block_header, letters, with_bits, with_changed};
use std::io::Cursor;

const LAYER: &str = "Own layer";
const COLOR: Color = Color::Rgb { r: 0x12, g: 0x34, b: 0x56 };
const TRUE_NAME: &str = "AcDbDynamicBlockTrueName";

/// The records that the tests ask for.
#[derive(Clone, Copy)]
struct Drawn {
    line: Handle,
    viewport: Handle,
    /// The begin and the end of the blocks "Named" and "*U2".
    named: [Handle; 2],
    unnamed: [Handle; 2],
}

impl Drawn {
    fn all(self) -> Vec<Handle> {
        [vec![self.line, self.viewport], self.named.to_vec(), self.unnamed.to_vec()].concat()
    }
}

fn application(doc: &mut CadDocument, name: &str) -> Handle {
    let mut application = AppId::new(name);
    application.handle = doc.allocate_handle();
    let handle = application.handle;
    doc.app_ids.add(application).unwrap();
    handle
}

fn data(application: &str, text: &str) -> ExtendedDataRecord {
    let mut data = ExtendedDataRecord::new(application);
    data.add_value(XDataValue::String(text.into()));
    data
}

/// A line, a viewport on the sheet and three blocks, the second and the third
/// without a name. The line, the viewport and the begins and ends are on one
/// layer and have a true colour.
fn drawing(version: DxfVersion) -> (CadDocument, Drawn) {
    let mut doc = CadDocument::with_version(version);
    add_layer(&mut doc, LAYER);
    for name in ["Named", "*U1", "*U2"] {
        add_block(&mut doc, name);
    }
    let line = doc.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 9.0, 0.0, 0.0))).unwrap();
    let mut viewport = Viewport::new();
    viewport.id = 1;
    let viewport = doc.add_paper_space_entity(EntityType::Viewport(Box::new(viewport))).unwrap();
    // The begins and ends are entities of the document once it is read.
    let mut doc = read(&write(&doc), Reading::Stored);
    let marks = |name: &str| {
        let block = doc.block_records.get(name).expect("block");
        [block.block_entity_handle, block.block_end_handle]
    };
    let drawn = Drawn { line, viewport, named: marks("Named"), unnamed: marks("*U2") };
    for handle in drawn.all() {
        let common = doc.get_entity_mut(handle).expect("entity").common_mut();
        common.layer = LAYER.into();
        common.color = COLOR;
    }
    (doc, drawn)
}

fn make_layer_again(doc: &mut CadDocument) -> Handle {
    let mut layer = doc.layers.remove(LAYER).expect("layer");
    layer.handle = doc.allocate_handle();
    let handle = layer.handle;
    doc.layers.add(layer).unwrap();
    handle
}

// ── Single records ──────────────────────────────────────────────────────────

/// `encode_records` gives the records that a file of the drawing holds, also
/// after something that they name, or the block they belong to, is another, and
/// for a begin and an end that a caller changed.
#[test]
fn a_record_by_itself_is_the_one_in_the_file_after_a_change_beside_it() {
    type Change = fn(&mut CadDocument);
    let changes: [(&str, Change); 6] = [
        ("nothing changed", |_| {}),
        ("their layer made again", |doc| {
            make_layer_again(doc);
        }),
        ("their layer taken out", |doc| {
            doc.layers.remove(LAYER).expect("layer");
        }),
        ("the named block renamed", |doc| doc.block_records.rename("Named", "Another").unwrap()),
        ("an unnamed block before another erased", |doc| {
            doc.block_records.remove("*U1").expect("block");
        }),
        ("a begin and an end changed themselves", |doc| {
            let block = doc.block_records.get("Named").expect("block");
            for mark in [block.block_entity_handle, block.block_end_handle] {
                doc.get_entity_mut(mark).expect("mark").common_mut().color = Color::Index(3);
            }
        }),
    ];
    let mut wrong = Vec::new();
    for version in FORMATS {
        let (doc, drawn) = drawing(version);
        let source = write(&doc);
        for reading in READINGS {
            for (what, change) in changes {
                let mut doc = read(&source, reading);
                change(&mut doc);
                let file = Records::of(&write(&doc));
                let encoded = DwgWriter::encode_records(&doc, drawn.all()).expect("encode");
                for handle in drawn.all() {
                    let held = file.drawn(handle.value()).1.raw_merged_data();
                    match encoded.get(&handle) {
                        Some(record) if record.data == held => {}
                        Some(_) => wrong.push(format!("{version:?} {reading:?}, {what}: {handle:X} is another than in the file")),
                        None => wrong.push(format!("{version:?} {reading:?}, {what}: no record of {handle:X}")),
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

// ── A block that is unnamed no more ─────────────────────────────────────────

/// The begin of an unnamed block can have a number that it had before others
/// were taken out. A block without the mark is named by its whole name, and its
/// begin says that name.
#[test]
fn a_block_whose_mark_is_cleared_has_its_name_at_its_begin() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let (doc, drawn) = drawing(version);
        let file = write(&doc);
        let records = Records::of(&file);
        let begin = drawn.unnamed[0].value();
        let stale = with_bits(records.bytes(begin), &letters(version, "*U2"), &letters(version, "*U7"));
        let source = with_changed(&file, &[(begin, stale)]);
        for reading in READINGS {
            let mut doc = read(&source, reading);
            let block = doc.block_records.get_mut("*U2").expect("block");
            block.flags.anonymous = false;
            let block = block.handle;
            let saved = write(&doc);
            let names = (block_header(&saved, block).1.name, begin_name(&Records::of(&saved), begin));
            if names != ("*U2".into(), "*U2".into()) {
                wrong.push(format!("{version:?} {reading:?}: the block and its begin have the names {names:?}"));
            }
        }
    }
    assert_none(&wrong);
}

// ── A hidden name ───────────────────────────────────────────────────────────

/// Unnamed blocks with a true name in their data, two of them the same, one
/// that a named block has, and one without. Each is shown twice.
fn with_hidden_names(version: DxfVersion) -> Vec<u8> {
    let mut doc = CadDocument::with_version(version);
    application(&mut doc, TRUE_NAME);
    let blocks = [
        ("*U0", Some("Door")),
        ("*U1", Some("Door")),
        ("*U2", Some("Window")),
        ("*U3", Some("Plain")),
        ("*U4", None),
        ("Plain", None),
    ];
    for (at, (name, hidden)) in blocks.into_iter().enumerate() {
        let block = add_block(&mut doc, name);
        if let Some(hidden) = hidden {
            doc.set_object_xdata_record(block, data(TRUE_NAME, hidden));
        }
        for x in [0.0, 5.0] {
            let place = Vector3::new(x, at as f64, 0.0);
            doc.add_entity(EntityType::Insert(Box::new(Insert::new(name, place)))).unwrap();
        }
    }
    write(&doc)
}

/// Give the block `*U0`, whose hidden name is "Door", the name "Gate".
fn name_the_first_block(doc: &mut CadDocument) {
    doc.block_records.rename("*U0", "Gate").unwrap();
    for entity in doc.entities_mut() {
        if let EntityType::Insert(insert) = entity {
            if insert.block_name == "*U0" {
                insert.block_name = "Gate".into();
            }
        }
    }
    doc.block_records.get_mut("Gate").unwrap().flags.anonymous = false;
}

/// The count of the blocks is by the names their authors gave them.
#[test]
fn a_drawing_read_as_stored_has_the_same_count_of_blocks() {
    for version in FORMATS {
        let source = with_hidden_names(version);
        let [ordinary, stored] = READINGS.map(|reading| block_instances(&read(&source, reading), None));
        let counted: Vec<(String, usize)> =
            block_counts(&ordinary).into_iter().map(|block| (block.name, block.counted.len())).collect();
        let wanted = ["Door", "Plain", "Window"].map(|name| (name.to_owned(), 2));
        assert_eq!(counted, wanted, "{version:?}: the ordinary reading");
        assert_eq!(stored, ordinary, "{version:?}");

        // A caller's own name goes before the hidden one.
        let mut doc = read(&source, Reading::Stored);
        name_the_first_block(&mut doc);
        let names: Vec<String> =
            block_counts(&block_instances(&doc, None)).into_iter().map(|block| block.name).collect();
        assert_eq!(names, ["Gate", "Plain", "Window"], "{version:?}");
    }
}

/// The count of one reference's block, as a field asks for it, for each block of
/// [`with_hidden_names`]. The unnamed ones without a name of their author's
/// count nothing.
#[test]
fn a_reference_in_a_drawing_read_as_stored_has_the_same_count_of_its_block() {
    let wanted = [2, 0, 2, 0, 0, 2];
    let check = |doc: &CadDocument, what: &str| {
        let mut asked = 0;
        for entity in doc.model_space_entities() {
            let EntityType::Insert(insert) = entity else { continue };
            let code = format!("%<\\AcCount2 {} >%", single_json(&[insert.common.handle]));
            let block = insert.insert_point.y as usize;
            assert_eq!(evaluate(doc, &code), wanted[block].to_string(), "{what}: a reference to block {block}");
            asked += 1;
        }
        assert_eq!(asked, 12, "{what}");
    };
    for version in FORMATS {
        let source = with_hidden_names(version);
        for reading in READINGS {
            check(&read(&source, reading), &format!("{version:?}, {reading:?}"));
        }

        // A caller's own name goes before the hidden one.
        let mut doc = read(&source, Reading::Stored);
        name_the_first_block(&mut doc);
        check(&doc, &format!("{version:?}, a block that a caller named"));
    }
}

/// A block whose hidden name a caller takes off is counted no more, as after a
/// save and an ordinary reading.
#[test]
fn a_block_whose_hidden_name_is_taken_off_is_not_counted_by_it() {
    let counted = |doc: &CadDocument| -> Vec<String> {
        block_counts(&block_instances(doc, None)).into_iter().map(|block| block.name).collect()
    };
    for version in FORMATS {
        let mut doc = read(&with_hidden_names(version), Reading::Stored);
        let block = doc.block_records.get("*U2").expect("block").handle;
        assert!(doc.remove_object_xdata_record(block, TRUE_NAME), "{version:?}");
        assert_eq!(counted(&doc), ["Door", "Plain"], "{version:?}");
        assert_eq!(counted(&read(&write(&doc), Reading::Ordinary)), ["Door", "Plain"], "{version:?}: saved");
    }
}

/// A drawing can have the application twice, and a block other data under the
/// second, before the name. Nobody changed that drawing, so the block is counted
/// by its name.
#[test]
fn a_block_with_data_of_two_applications_of_one_name_is_counted_by_its_hidden_name() {
    const OTHER: &str = "AcDbDynamicBlockTrueNamX";
    for version in FORMATS {
        let mut doc = read(&with_hidden_names(version), Reading::Stored);
        let second = application(&mut doc, OTHER).value();
        let block = doc.block_records.get("*U2").expect("block").handle;
        assert!(doc.remove_object_xdata_record(block, TRUE_NAME), "{version:?}");
        doc.set_object_xdata_record(block, data(OTHER, "Another"));
        doc.set_object_xdata_record(block, data(TRUE_NAME, "Window"));
        let file = write(&doc);
        let renamed =
            with_bits(Records::of(&file).bytes(second), &letters(version, OTHER), &letters(version, TRUE_NAME));

        let doc = read(&with_changed(&file, &[(second, renamed)]), Reading::Stored);
        let held: Vec<_> = doc.object_xdata(block).expect("data").records().to_vec();
        assert_eq!(held, [data(TRUE_NAME, "Another"), data(TRUE_NAME, "Window")], "{version:?}: both, in this order");
        let counted: Vec<String> =
            block_counts(&block_instances(&doc, None)).into_iter().map(|block| block.name).collect();
        assert_eq!(counted, ["Door", "Plain", "Window"], "{version:?}");
    }
}

/// Whatever is made from a drawing that was read as it is stored has the block
/// under the name and the mark that stand in it: a DXF, and a DWG of another
/// format.
#[test]
fn control_a_dxf_and_another_format_have_the_name_that_is_stored() {
    let source = with_hidden_names(DxfVersion::AC1021);
    for (reading, name, is_unnamed) in [(Reading::Ordinary, "Window", false), (Reading::Stored, "*U2", true)] {
        let mut doc = read(&source, reading);
        let dxf = DxfWriter::new(&doc).write_to_vec().expect("write DXF");
        let from_dxf = DxfReader::from_reader(Cursor::new(dxf)).expect("DXF").read().expect("read DXF");
        doc.version = DxfVersion::AC1032;
        let from_dwg = read(&write(&doc), Reading::Stored);
        for (way, again) in [("DXF", from_dxf), ("DWG", from_dwg)] {
            let block = again.block_records.get(name).unwrap_or_else(|| panic!("{reading:?}, {way}: no block {name}"));
            assert_eq!(block.flags.anonymous, is_unnamed, "{reading:?}, {way}");
            let shown = again.entities().filter(|entity| matches!(entity, EntityType::Insert(insert) if insert.block_name == name));
            assert_eq!(shown.count(), 2, "{reading:?}, {way}: the references to {name}");
        }
    }
}

// ── A number that something of another kind has ─────────────────────────────

/// An object of another kind has the number of a material or of a visual style.
/// A line that names the old one is made anew and names neither.
#[test]
fn a_record_names_no_object_of_another_kind_as_its_material_or_visual_style() {
    let mut wrong = Vec::new();
    for version in FORMATS.into_iter().filter(|version| *version >= DxfVersion::AC1021) {
        let mut doc = CadDocument::with_version(version);
        let [material, style, later] = [(); 3].map(|()| doc.allocate_handle());
        let owner = doc.header.named_objects_dict_handle;
        let mut object = Material::new();
        (object.name, object.handle, object.owner) = ("Own material".into(), material, owner);
        doc.objects.insert(material, ObjectType::Material(Box::new(object)));
        let mut object = VisualStyle::new();
        (object.handle, object.owner) = (style, owner);
        doc.objects.insert(style, ObjectType::VisualStyle(object));
        let dictionary = |handle: Handle| {
            let mut object = Dictionary::new();
            (object.handle, object.owner) = (handle, owner);
            ObjectType::Dictionary(object)
        };
        doc.objects.insert(later, dictionary(later));
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 9.0, 0.0, 0.0);
        line.common.material_flags = 3;
        line.common.material_handle = Some(material);
        if version >= DxfVersion::AC1024 {
            line.common.full_visual_style_handle = Some(style);
            line.common.face_visual_style_handle = Some(style);
            line.common.edge_visual_style_handle = Some(style);
        }
        let line = doc.add_entity(EntityType::Line(line)).unwrap();
        let source = write(&doc);
        assert_eq!(Records::of(&source).common(line.value()).material_handle, Some(material.value()), "{version:?}: the source");
        for reading in READINGS {
            let mut doc = read(&source, reading);
            for number in [material, style] {
                doc.objects.insert(number, dictionary(number));
            }
            let after = Records::of(&write(&doc));
            assert!(after.holds(material.value()) && after.holds(style.value()), "{version:?}: the dictionaries are in the file");
            let common = after.common(line.value());
            let named = [
                common.material_handle,
                common.full_visual_style_handle,
                common.face_visual_style_handle,
                common.edge_visual_style_handle,
            ];
            if named.into_iter().flatten().any(|named| named != 0) {
                wrong.push(format!("{version:?} {reading:?}: the line names {named:X?}"));
            }

            // One of the right kind that a caller put under such a number and
            // names is named.
            let mut doc = read(&source, reading);
            let mut object = Material::new();
            (object.name, object.handle, object.owner) = ("Later".into(), later, owner);
            doc.objects.insert(later, ObjectType::Material(Box::new(object)));
            doc.get_entity_mut(line).expect("line").common_mut().material_handle = Some(later);
            let named = Records::of(&write(&doc)).common(line.value()).material_handle;
            assert_eq!(named, Some(later.value()), "{version:?} {reading:?}: the caller's own material");
        }
    }
    assert_none(&wrong);
}

// ── What a save makes anew for its own reasons ──────────────────────────────

/// `file` without the record of this handle.
fn without(file: &[u8], handle: Handle) -> Vec<u8> {
    let mut index = Records::of(file).index;
    index.remove(&handle.value()).expect("record");
    let pairs: Vec<(u64, i64)> = index.into_iter().map(|(handle, place)| (handle, place as i64)).collect();
    with_sections(file, &[("AcDb:Handles", write_handles(&pairs, 0))])
}

/// The record of this entity, whose colour is [`COLOR`], with a number beside it.
fn with_number_beside(records: &Records, handle: u64, number: u8) -> Vec<u8> {
    // The word also says whether a transparency follows.
    let word = if records.common(handle).transparency.is_by_layer() { 0x80 } else { 0xA0 };
    let colour = |number: u8| format!("00{}00{}", as_bits(&[number, word]), as_bits(&[0x56, 0x34, 0x12, 0xC2]));
    with_bits(records.bytes(handle), &colour(148), &colour(number))
}

/// The ordinary reading gives an unnamed block the name its author gave it, so
/// its begin is made anew in a drawing that nobody changed. It has the new name
/// then, and the number that stood beside its colour.
#[test]
fn a_begin_of_a_block_that_the_reading_names_keeps_the_number_beside_its_colour() {
    const BESIDE: u8 = 7;
    let mut wrong = Vec::new();
    for version in FORMATS {
        let mut doc = CadDocument::with_version(version);
        add_block(&mut doc, "*U0");
        // The begin and the end are entities of the document once it is read.
        let mut doc = read(&write(&doc), Reading::Stored);
        application(&mut doc, TRUE_NAME);
        let block = doc.block_records.get("*U0").expect("block");
        let (block, marks) = (block.handle, [block.block_entity_handle, block.block_end_handle]);
        doc.set_object_xdata_record(block, data(TRUE_NAME, "Door"));
        for mark in marks {
            doc.get_entity_mut(mark).expect("mark").common_mut().color = COLOR;
        }
        let file = write(&doc);
        let records = Records::of(&file);
        let marks = marks.map(|mark| mark.value());
        let source = with_changed(&file, &marks.map(|mark| (mark, with_number_beside(&records, mark, BESIDE))));

        let doc = read(&source, Reading::Ordinary);
        assert!(doc.block_records.get("Door").is_some(), "{version:?}: the reading names the block");
        let after = Records::of(&write(&doc));
        assert_eq!(begin_name(&after, marks[0]), "Door", "{version:?}");
        for (mark, what) in marks.into_iter().zip(["begin", "end"]) {
            let beside = after.common(mark).color_word & 0x1FFF;
            if beside != u16::from(BESIDE) {
                wrong.push(format!("{version:?}: the {what} has {beside} beside its colour, not {BESIDE}"));
            }
        }
    }
    assert_none(&wrong);
}

/// A record with data of an application that the file itself does not have is
/// made anew although nobody changed the drawing. A viewport, which is still the
/// very one read, takes nothing from its record then, as any other entity. A
/// begin and an end take the number beside their colour whatever the reason:
/// they are to come back as the source has them.
#[test]
fn control_a_begin_and_an_end_alone_take_their_numbers_for_every_reason() {
    const BESIDE: u8 = 7;
    let mut wrong = Vec::new();
    for version in FORMATS {
        let (mut doc, drawn) = drawing(version);
        let gone = application(&mut doc, "GONE");
        let handles = [drawn.viewport, drawn.named[0], drawn.named[1]];
        for handle in handles {
            let common = doc.get_entity_mut(handle).expect("entity").common_mut();
            common.extended_data.upsert_record(data("GONE", "own"));
        }
        let file = write(&doc);
        let records = Records::of(&file);
        let changed: Vec<_> = handles
            .iter()
            .map(|handle| {
                let handle = handle.value();
                (handle, with_number_beside(&records, handle, BESIDE))
            })
            .collect();
        let source = without(&with_changed(&file, &changed), gone);
        let after = Records::of(&write(&read(&source, Reading::Ordinary)));
        for (handle, wanted) in handles.into_iter().zip([0, BESIDE, BESIDE]) {
            let common = after.common(handle.value());
            assert!(common.common.eed_raw.iter().all(|(application, _)| *application != gone.value()), "{version:?}: made anew");
            let beside = common.color_word & 0x1FFF;
            if beside != u16::from(wanted) {
                wrong.push(format!("{version:?}: {handle:X} has {beside} beside its colour, not {wanted}"));
            }
        }
    }
    assert_none(&wrong);
}

/// A viewport on a sheet that goes back by its record leaves the objects of the
/// drawing in the order that they have where it is made anew: its dictionary
/// comes when the viewport does.
#[test]
fn control_the_records_keep_their_order_beside_a_viewport_with_a_dictionary() {
    for version in FORMATS {
        let (mut doc, drawn) = drawing(version);
        doc.ensure_xrecord(drawn.viewport, "Own data");
        assert!(doc.extension_dictionary_handle(drawn.viewport).is_some());
        let source = write(&doc);
        for reading in READINGS {
            let order = |doc: &CadDocument| {
                let mut places: Vec<(usize, u64)> =
                    Records::of(&write(doc)).index.into_iter().map(|(handle, place)| (place, handle)).collect();
                places.sort_unstable();
                places.into_iter().map(|(_, handle)| handle).collect::<Vec<u64>>()
            };
            let [written, anew] = [read(&source, reading), read_without_bytes(&source, reading)].map(|doc| order(&doc));
            assert_eq!(written, anew, "{version:?} {reading:?}");
        }
    }
}
