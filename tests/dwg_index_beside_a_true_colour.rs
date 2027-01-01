//! The index that a drawn record states beside a true colour.
//!
//! A drawn record of AC1018 and later states a true colour in 32 bits, and in
//! the colour's word an index beside it. For a record that is new, and for one
//! whose colour a caller set, that is the nearest of the 255 colours of the
//! table: the least sum of the squares of the three differences, and of two
//! that are equally near the lower index. A record that was read and whose
//! colour nobody changed keeps the index that the file stores, whatever it is.

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/old_sequences.rs"]
mod old_sequences;

use acadrust::entities::hatch::{BoundaryEdge, BoundaryPath, LineEdge};
use acadrust::entities::{
    AttributeDefinition, AttributeEntity, Circle, Hatch, Insert, Line, MText, MTextFlag, Polyline2D, Vertex2D,
};
use acadrust::io::dwg::dwg_stream_readers::object_reader::common::{OBJ_ATTDEF, OBJ_ATTRIB, OBJ_INSERT};
use acadrust::objects::{ObjectType, Scale, XRecord, XRecordEntry};
use acadrust::tables::{AppId, BlockRecord, Layer};
use acadrust::types::{Color, Vector2, Vector3};
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};
use dwg_records::{
    assert_none, read, read_without_bytes, with_records, write, Reading, Records, FORMATS, READINGS,
};
use old_sequences::record_bits::{Record, StoredColor};
use old_sequences::{
    edit, put_object, sequence, source, source_listing, source_without_rows, ATTRIBUTES, MESH, MESH_CORNERS, NOBODY,
    POLYLINE, REFERENCE,
};

/// A colour, and the index that is the nearest to it.
struct Case {
    what: &'static str,
    rgb: (u8, u8, u8),
    nearest: u16,
}

/// The indexes are found by hand in the table, and not by the library's search.
const CASES: [Case; 6] = [
    // 32 is (204, 102, 0): 16 + 4 + 2500.
    Case { what: "near one colour of the table", rgb: (200, 100, 50), nearest: 32 },
    // 158 is (0, 38, 76): 144 + 16 + 400.
    Case { what: "a dark one", rgb: (12, 34, 56), nearest: 158 },
    // 1 and 10 are both this red.
    Case { what: "in the table twice", rgb: (255, 0, 0), nearest: 1 },
    // 18, 98 and 178 have 76 in one of the three and 0 in the others.
    Case { what: "black, equally near to three", rgb: (0, 0, 0), nearest: 18 },
    // 38 is (76, 38, 0) and 78 is (38, 76, 0): 1681 + 9 for both.
    Case { what: "equally near to two", rgb: (35, 35, 0), nearest: 38 },
    // 94 is (0, 153, 0) and 96 is (0, 127, 0): 169 for both.
    Case { what: "between two greens", rgb: (0, 140, 0), nearest: 94 },
];

impl Case {
    fn color(&self) -> Color {
        let (r, g, b) = self.rgb;
        Color::Rgb { r, g, b }
    }

    fn with_index(&self, index: u16) -> StoredColor {
        let (r, g, b) = self.rgb;
        StoredColor::long(u32::from_be_bytes([0xc2, r, g, b]), index)
    }

    /// What of these records does not state the colour with its nearest index.
    fn wrong(&self, what: &str, written: &Records, records: &[u64]) -> Vec<String> {
        let wanted = self.with_index(self.nearest);
        let states = records.iter().map(|record| (record, Record::of(written, *record).common.color));
        states
            .filter(|(_, color)| *color != wanted)
            .map(|(record, color)| format!("{what}, {}: {record:X} states {color:X?} and not {wanted:X?}", self.what))
            .collect()
    }
}

/// The record of an entity and all those that it lists as its own and that are
/// drawn: corners or attributes, and the end marker.
fn with_its_parts(written: &Records, owner: u64, parts: usize) -> Vec<u64> {
    let listed = Record::of(written, owner).own_targets();
    let mut records = vec![owner];
    records.extend(&listed[listed.len() - parts..]);
    records
}

/// New entities with this colour, put into the drawing: a line, a 2D polyline
/// with two corners, and a block reference with an attribute. The numbers of
/// their records in the file are in what is given back.
fn with_new_entities(mut doc: CadDocument, color: Color) -> (Records, Vec<u64>) {
    let mut line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
    line.common.color = color;
    let line = doc.add_entity(EntityType::Line(line)).expect("add").value();
    let mut polyline = Polyline2D::new();
    polyline.common.color = color;
    for x in [0.0, 5.0] {
        polyline.add_vertex(Vertex2D::new(Vector3::new(x, 0.0, 0.0)));
    }
    let polyline = doc.add_entity(EntityType::Polyline2D(Box::new(polyline))).expect("add").value();
    let mut reference = Insert::new("Tagged", Vector3::new(3.0, 4.0, 0.0));
    reference.common.color = color;
    let mut attribute = AttributeEntity::simple("TAG", "new");
    attribute.common.color = color;
    reference.attributes.push(attribute);
    let reference = doc.add_entity(EntityType::Insert(Box::new(reference))).expect("add").value();
    let written = Records::of(&write(&doc));
    let mut records = vec![line];
    records.extend(with_its_parts(&written, polyline, 3));
    // The end marker of a reference has no colour of its own here.
    records.extend(&with_its_parts(&written, reference, 2)[..2]);
    (written, records)
}

/// Today each states 0 beside its colour.
#[test]
fn a_new_record_states_the_nearest_index_beside_its_colour() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source_without_rows(version);
        for case in &CASES {
            for reading in READINGS {
                let (written, records) = with_new_entities(read(&file, reading), case.color());
                assert_eq!(records.len(), 7, "{version:?}: a line, a polyline of four records and a reference of two");
                wrong.extend(case.wrong(&format!("{version:?} {reading:?}"), &written, &records));
            }
        }
    }
    assert_none(&wrong);
}

/// The same in a drawing that was never read.
#[test]
fn a_record_of_a_made_drawing_states_the_nearest_index_beside_its_colour() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        for case in &CASES {
            let mut line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
            line.common.color = case.color();
            let mut doc = CadDocument::with_version(version);
            let line = doc.add_entity(EntityType::Line(line)).expect("add").value();
            wrong.extend(case.wrong(&format!("{version:?}"), &Records::of(&write(&doc)), &[line]));
        }
    }
    assert_none(&wrong);
}

/// The drawing of the rows with a line and a circle beside them. The line
/// states an index for its colour, the circle a true colour.
fn source_of_old_ones(version: DxfVersion, circle: StoredColor) -> (Vec<u8>, [u64; 2]) {
    let mut doc = read(&source(version), Reading::Stored);
    let mut line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
    line.common.color = Color::Index(3);
    let line = doc.add_entity(EntityType::Line(line)).expect("add").value();
    let round = doc.add_entity(EntityType::Circle(Circle::from_coords(0.0, 0.0, 0.0, 1.0))).expect("add").value();
    let made = write(&doc);
    let mut record = Record::of(&Records::of(&made), round);
    record.common.color = circle;
    let file = with_records(&made, &[(round, record.encoded())]);
    assert_eq!(Record::of(&Records::of(&file), round).common.color, circle, "{version:?}: the source");
    (file, [line, round])
}

/// A caller sets the colour of a record that was read: of a line that had an
/// index, of a circle that had another true colour with a number beside it, of
/// a polyline, and of an attribute in its reference. The old number is not the
/// new colour's. Today each states 0.
#[test]
fn a_colour_that_a_caller_set_gets_the_nearest_index_beside_it() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let (file, [line, circle]) = source_of_old_ones(version, StoredColor::long(0xc27a_7b7c, 251));
        for case in &CASES {
            for reading in READINGS {
                let mut doc = read(&file, reading);
                for owner in [line, circle, POLYLINE] {
                    edit(&mut doc, owner, |entity| entity.common_mut().color = case.color());
                }
                edit(&mut doc, REFERENCE, |entity| {
                    let EntityType::Insert(reference) = entity else { panic!("a block reference") };
                    let common = &mut reference.attributes[0].common;
                    assert_eq!(common.handle, Handle::new(ATTRIBUTES[0]));
                    common.color = case.color();
                });
                let written = Records::of(&write(&doc));
                let records = [line, circle, POLYLINE, ATTRIBUTES[0]];
                wrong.extend(case.wrong(&format!("{version:?} {reading:?}"), &written, &records));
            }
        }
    }
    assert_none(&wrong);
}

/// A record that was read is moved, or its own colour is set again. Its colour
/// is what it was, and it keeps the index that the file stores: none, one that
/// is far from the colour, and the higher of two that are equally near. This
/// passes today, and fails where the nearest is put over the file's.
#[test]
fn control_an_unchanged_colour_keeps_the_index_that_the_file_stores() {
    type EntityEdit = (&'static str, fn(&mut EntityType));
    let acts: [EntityEdit; 2] = [
        ("moved", |entity| {
            let EntityType::Circle(circle) = entity else { panic!("a circle") };
            circle.center.x += 1.0;
        }),
        ("moved, and its own colour set again", |entity| {
            let EntityType::Circle(circle) = entity else { panic!("a circle") };
            circle.center.x += 1.0;
            let color = circle.common.color;
            circle.common.color = Color::ByLayer;
            circle.common.color = color;
        }),
    ];
    let mut wrong = Vec::new();
    for version in FORMATS {
        for case in &CASES {
            for index in [0, 251, 78] {
                let stated = case.with_index(index);
                let (file, [_, circle]) = source_of_old_ones(version, stated);
                let before = Records::of(&file);
                for reading in READINGS {
                    for (act_name, act) in acts {
                        let mut doc = read(&file, reading);
                        edit(&mut doc, circle, act);
                        let written = Records::of(&write(&doc));
                        assert_ne!(written.bytes(circle), before.bytes(circle), "{version:?} {reading:?}: it is moved");
                        let states = Record::of(&written, circle).common.color;
                        if states != stated {
                            let what = format!("{version:?} {reading:?}, {}, {act_name}", case.what);
                            wrong.push(format!("{what}: it states {states:X?} and not {stated:X?}"));
                        }
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The parts of a row beside a changed one are read too, and nobody changed
/// their colours: the corner of a polyline that is moved, the other corners and
/// the end marker keep the file's index. This passes today.
#[test]
fn control_a_row_with_a_moved_corner_keeps_the_files_index() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            let mut doc = read(&file, reading);
            edit(&mut doc, POLYLINE, old_sequences::move_a_part);
            let written = Records::of(&write(&doc));
            for record in sequence(POLYLINE).records() {
                let [states, stated] = [&written, &before].map(|records| Record::of(records, record).common.color);
                if stated.long.is_some() && states != stated {
                    wrong.push(format!("{version:?} {reading:?}: {record:X} states {states:X?} and not {stated:X?}"));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// In a drawing read without its stored bytes the library cannot tell a colour
/// that a caller set from one that nobody changed, or a new corner from an old
/// one. The file's indexes are let go there by the reading, so every record
/// states the nearest: one that was read, changed or not, one that is added, and
/// a new corner in an old polyline. Today each states 0.
#[test]
fn every_record_states_the_nearest_index_after_a_reading_without_stored_bytes() {
    // The source's circle is nearest to 8, (128, 128, 128): 36 + 25 + 16. Its
    // polyline is nearest to 158, (0, 38, 76): 289 + 16 + 625.
    let circles = Case { what: "nobody's change", rgb: (0x7a, 0x7b, 0x7c), nearest: 8 };
    let polylines = Case { what: "the polyline's colour", rgb: (0x11, 0x22, 0x33), nearest: 158 };
    let mut wrong = Vec::new();
    for version in FORMATS {
        let (file, [line, circle]) = source_of_old_ones(version, circles.with_index(251));
        for case in &CASES {
            for reading in READINGS {
                let what = format!("{version:?} {reading:?}");
                let mut doc = read_without_bytes(&file, reading);
                edit(&mut doc, line, |entity| entity.common_mut().color = case.color());
                edit(&mut doc, POLYLINE, |entity| {
                    let EntityType::Polyline2D(polyline) = entity else { panic!("a 2D polyline") };
                    polyline.vertices.insert(1, Vertex2D::new(Vector3::new(9.0, 9.0, 0.0)));
                });
                let (written, mut records) = with_new_entities(doc, case.color());
                records.push(line);
                wrong.extend(case.wrong(&what, &written, &records));
                wrong.extend(circles.wrong(&what, &written, &[circle]));
                let corner = Record::of(&written, POLYLINE).own_targets()[1];
                wrong.extend(polylines.wrong(&what, &written, &[POLYLINE, corner]));
            }
        }
    }
    assert_none(&wrong);
}

/// A named limit, shown as it is. In a save in another format than the one
/// read, a colour that a caller set on a record that was read gets 0 beside it,
/// as one that nobody changed does. A record that is added gets the nearest
/// there too: that part fails before the change.
#[test]
fn limit_a_colour_set_before_a_save_in_another_format_gets_0_beside_it() {
    let stated = StoredColor::long(0xc27a_7b7c, 251);
    let mut wrong = Vec::new();
    for from in FORMATS {
        let (file, [line, circle]) = source_of_old_ones(from, stated);
        for to in FORMATS.into_iter().filter(|to| *to != from) {
            for case in &CASES[..2] {
                for reading in READINGS {
                    let what = format!("{from:?} to {to:?} {reading:?}, {}", case.what);
                    let mut doc = read(&file, reading);
                    edit(&mut doc, line, |entity| entity.common_mut().color = case.color());
                    doc.version = to;
                    let (written, added) = with_new_entities(doc, case.color());
                    assert_eq!(written.version, to);
                    let [set, unchanged] = [line, circle].map(|record| Record::of(&written, record).common.color);
                    assert_eq!(set, case.with_index(0), "{what}: a colour that was set");
                    assert_eq!(unchanged, StoredColor::long(0xc27a_7b7c, 0), "{what}: one that nobody changed");
                    wrong.extend(case.wrong(&format!("{from:?} to {to:?} {reading:?}, added"), &written, &added));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// A named limit, shown as it is. In a save in another format than the one
/// read, what a caller puts new into a row that was read gets 0 beside its
/// colour, though it is new: a corner in a polyline, and an attribute in the
/// place of an old one and under its number. In the format that was read both
/// get the nearest.
#[test]
fn limit_a_new_part_of_an_old_row_gets_0_beside_it_in_another_format() {
    for from in FORMATS {
        let file = source(from);
        for to in FORMATS.into_iter().filter(|to| *to != from) {
            for case in &CASES[..2] {
                for reading in READINGS {
                    let what = format!("{from:?} to {to:?} {reading:?}, {}", case.what);
                    let mut doc = read(&file, reading);
                    edit(&mut doc, POLYLINE, |entity| {
                        let EntityType::Polyline2D(polyline) = entity else { panic!("a 2D polyline") };
                        polyline.vertices.insert(1, Vertex2D::new(Vector3::new(9.0, 9.0, 0.0)));
                    });
                    edit(&mut doc, REFERENCE, |entity| {
                        let EntityType::Insert(reference) = entity else { panic!("a block reference") };
                        let old = &mut reference.attributes[1];
                        assert_eq!(old.common.handle, Handle::new(ATTRIBUTES[1]));
                        let mut attribute = AttributeEntity::simple("NEW", "new");
                        attribute.common.handle = old.common.handle;
                        attribute.common.color = case.color();
                        *old = attribute;
                    });
                    doc.version = to;
                    let written = Records::of(&write(&doc));
                    assert_eq!(written.version, to);

                    let corners = with_its_parts(&written, POLYLINE, 5);
                    assert!(!sequence(POLYLINE).parts.contains(&corners[2]), "{what}: the new corner is the second");
                    // It has the colour of its polyline, which nobody changed.
                    let corner = Record::of(&written, corners[2]).common.color;
                    assert_eq!(corner, StoredColor::long(0xc211_2233, 0), "{what}: a new corner");

                    let attributes = with_its_parts(&written, REFERENCE, 4);
                    assert_eq!(attributes[2], ATTRIBUTES[1], "{what}: the new attribute has the old one's number");
                    let attribute = Record::of(&written, ATTRIBUTES[1]).common.color;
                    assert_eq!(attribute, case.with_index(0), "{what}: a new attribute in an old one's place");
                }
            }
        }
    }
}

// ── What the reading puts together ──────────────────────────────────────────

/// An annotative block reference as an older format stores it: one copy for
/// each of its two scales, in an unnamed block, and a marked reference of that
/// block in the object's place. The ordinary reading makes one object of them,
/// from the first copy and under the number of the marked reference.
struct TakenApart {
    file: Vec<u8>,
    object: u64,
    copies: Vec<Handle>,
}

const DECOMPOSITION: &str = "AcadAnnotativeDecomposition";

/// The first copy and its attribute state `color`.
fn taken_apart(version: DxfVersion, color: StoredColor) -> TakenApart {
    let mark = || {
        let mut mark = ExtendedDataRecord::new(DECOMPOSITION);
        mark.add_value(XDataValue::Integer16(1));
        mark
    };
    let mut doc = CadDocument::with_version(version);
    let mut application = AppId::new(DECOMPOSITION);
    application.handle = doc.allocate_handle();
    doc.app_ids.add(application).expect("the application");
    let [_, unnamed] = ["Tagged", "*U1"].map(|name| {
        let mut block = BlockRecord::new(name);
        block.handle = doc.allocate_handle();
        block.block_entity_handle = doc.allocate_handle();
        block.block_end_handle = doc.allocate_handle();
        let handle = block.handle;
        doc.block_records.add(block).expect("a block");
        handle
    });
    let original_layer = doc.layers.get("0").expect("layer 0").handle;
    let mut copies = Vec::new();
    for (name, units, text) in [("0 @ 2", 2.0, "first copy"), ("0 @ 5", 5.0, "second copy")] {
        let mut scale = Scale::new(name, 1.0, units);
        scale.handle = doc.allocate_handle();
        let scale_handle = scale.handle;
        doc.objects.insert(scale_handle, ObjectType::Scale(scale));
        let mut layer = Layer::new(name);
        layer.handle = doc.allocate_handle();
        let layer_handle = layer.handle;
        doc.layers.add(layer).expect("a copy's layer");
        // Without it the reader takes the name for an override of layer 0.
        doc.set_object_xdata_record(layer_handle, mark());
        doc.ensure_xrecord(layer_handle, "ASDK_XREC_ANNO_SCALE_INFO");
        let of_scale = doc.xrecord_mut(layer_handle, "ASDK_XREC_ANNO_SCALE_INFO").expect("the scale's record");
        of_scale.entries = vec![
            XRecordEntry::int16(70, 1),
            XRecordEntry::handle(340, scale_handle),
            XRecordEntry::handle(340, original_layer),
            XRecordEntry::int16(70, -1),
        ];
        of_scale.synchronize_object_references();

        let mut copy = Insert::new("Tagged", Vector3::ZERO);
        copy.common.owner_handle = unnamed;
        copy.common.layer = name.into();
        copy.attributes.push(AttributeEntity::simple("TAG", text));
        copies.push(doc.add_entity(EntityType::Insert(Box::new(copy))).expect("a copy"));
    }
    let mut marked = Insert::new("*U1", Vector3::ZERO);
    marked.common.extended_data.upsert_record(mark());
    let object = doc.add_entity(EntityType::Insert(Box::new(marked))).expect("the marked reference");
    let mut list = XRecord::named("ACDB_RECOMPOSE_DATA");
    list.handle = doc.allocate_handle();
    list.owner = doc.header.named_objects_dict_handle;
    list.entries = vec![XRecordEntry::int32(90, 1), XRecordEntry::handle(330, object)];
    list.synchronize_object_references();
    let list_handle = list.handle;
    doc.objects.insert(list_handle, ObjectType::XRecord(list));
    doc.named_objects_dictionary_mut().expect("root").add_entry("ACDB_RECOMPOSE_DATA", list_handle);

    let made = write(&doc);
    let records = Records::of(&made);
    let first = with_its_parts(&records, copies[0].value(), 2);
    let stated: Vec<(u64, Vec<u8>)> = first[..2]
        .iter()
        .map(|record| {
            let mut stated = Record::of(&records, *record);
            stated.common.color = color;
            (*record, stated.encoded())
        })
        .collect();
    TakenApart { file: with_records(&made, &stated), object: object.value(), copies }
}

/// The drawing read the ordinary way, where the object is one again.
fn put_together(source: &TakenApart, what: &str) -> CadDocument {
    let doc = read(&source.file, Reading::Ordinary);
    let Some(EntityType::Insert(reference)) = doc.get_entity(Handle::new(source.object)) else {
        panic!("{what}: a block reference")
    };
    assert_eq!(reference.block_name, "Tagged", "{what}: the object is put together");
    assert_eq!(reference.attributes[0].value, "first copy", "{what}: from its first copy");
    assert!(source.copies.iter().all(|copy| doc.get_entity(*copy).is_none()), "{what}: the copies are gone");
    doc
}

/// The formats that store such a block reference in copies.
const WITH_COPIES: [DxfVersion; 4] = [DxfVersion::AC1018, DxfVersion::AC1021, DxfVersion::AC1024, DxfVersion::AC1027];

/// The object is made anew by the reading's own doing, and nobody chose its
/// colour: in a drawing that nobody changed it states 0 as before, and so does
/// its attribute. This passes today, and fails where the object counts as new.
#[test]
fn control_an_object_that_the_reading_puts_together_states_0() {
    let mut wrong = Vec::new();
    for version in WITH_COPIES {
        for case in &CASES {
            let source = taken_apart(version, case.with_index(17));
            let what = format!("{version:?}, {}", case.what);
            let written = Records::of(&write(&put_together(&source, &what)));
            for record in &with_its_parts(&written, source.object, 2)[..2] {
                let states = Record::of(&written, *record).common.color;
                if states != case.with_index(0) {
                    wrong.push(format!("{what}: {record:X} states {states:X?}"));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// A named limit, shown as it is. A caller sets another true colour on an object
/// that the reading put together, and it gets 0 beside it. The object has no
/// record of its own that would tell the caller's colour from the file's.
#[test]
fn limit_a_colour_set_on_an_object_that_the_reading_put_together_gets_0() {
    for version in WITH_COPIES {
        for case in &CASES {
            let what = format!("{version:?}, {}", case.what);
            let source = taken_apart(version, StoredColor::long(0xc27a_7b7c, 17));
            let mut doc = put_together(&source, &what);
            edit(&mut doc, source.object, |entity| entity.common_mut().color = case.color());
            let states = Record::of(&Records::of(&write(&doc)), source.object).common.color;
            assert_eq!(states, case.with_index(0), "{what}");
        }
    }
}

// ── What the reading joins and the save takes apart ─────────────────────────

/// The block reference with the attributes, the block's definition, and the text
/// of two lines in both.
const TAGGED: u64 = 0x7_0080;
const DEFINITION: u64 = 0x7_0090;
const TWO_LINES: &str = "first\\Psecond";

fn inner_text() -> Option<Box<MText>> {
    Some(Box::new(MText::with_value(TWO_LINES, Vector3::new(1.0, 2.0, 0.0))))
}

/// The numbers of all records of this kind in the file.
fn all_of(records: &Records, kind: i16) -> Vec<u64> {
    let mut all: Vec<u64> = records.index.keys().copied().filter(|handle| records.kind(*handle) == kind).collect();
    all.sort_unstable();
    all
}

/// A block reference with an attribute of two lines and one of a single line
/// beside it, and a definition of two lines in its block, all of this colour. A
/// format before 2018 stores one record for each line; every one states 17
/// beside the colour.
fn with_lines(version: DxfVersion, case: &Case) -> Vec<u8> {
    let mut doc = CadDocument::with_version(version);
    doc.header.handle_seed = 0x8_0000;
    let mut block = BlockRecord::new("Tagged");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).expect("a block");
    let mut definition = AttributeDefinition::new("NOTE".into(), "Note".into(), TWO_LINES.into());
    definition.common.handle = Handle::new(DEFINITION);
    definition.common.owner_handle = owner;
    definition.common.color = case.color();
    definition.is_multiline = true;
    definition.mtext_flag = MTextFlag::MultiLine;
    definition.embedded_mtext = inner_text();
    doc.add_entity(EntityType::AttributeDefinition(Box::new(definition))).expect("the definition");
    let mut reference = Insert::new("Tagged", Vector3::new(3.0, 4.0, 0.0));
    reference.common.handle = Handle::new(TAGGED);
    reference.common.color = case.color();
    let mut lines = AttributeEntity::simple("NOTE", TWO_LINES);
    lines.is_multiline = true;
    lines.mtext_flag = MTextFlag::MultiLine;
    lines.embedded_mtext = inner_text();
    for mut attribute in [lines, AttributeEntity::simple("PLAIN", "one line")] {
        attribute.common.color = case.color();
        reference.attributes.push(attribute);
    }
    doc.add_entity(EntityType::Insert(Box::new(reference))).expect("the reference");

    let made = write(&doc);
    let records = Records::of(&made);
    let [attributes, definitions] = [OBJ_ATTRIB, OBJ_ATTDEF].map(|kind| all_of(&records, kind));
    assert_eq!((attributes.len(), definitions.len()), (3, 2), "{version:?}: a record for each line");
    let stated: Vec<(u64, Vec<u8>)> = attributes
        .into_iter()
        .chain(definitions)
        .chain([TAGGED])
        .map(|record| {
            let mut stated = Record::of(&records, record);
            stated.common.color = case.with_index(17);
            (record, stated.encoded())
        })
        .collect();
    with_records(&made, &stated)
}

/// The drawing read the ordinary way, where the lines are one text again.
fn joined(file: &[u8], what: &str) -> CadDocument {
    let doc = read(file, Reading::Ordinary);
    let Some(EntityType::Insert(reference)) = doc.get_entity(Handle::new(TAGGED)) else {
        panic!("{what}: a block reference")
    };
    assert_eq!(reference.attributes.len(), 2, "{what}: the lines are joined");
    assert!(reference.attributes[0].embedded_mtext.is_some(), "{what}: in a text of several lines");
    doc
}

/// The reading joins the lines and the save takes them apart, and nobody
/// chose a colour. In a drawing that nobody changed an attribute's record states
/// 0, that of each line and that of the attribute beside them, and so does the
/// definition's later line. The reference and the definition's first line have a
/// record of their own still, and state the file's number. This fails where what
/// the save changes on its own copy counts as new or as a caller's.
#[test]
fn control_joined_lines_that_nobody_changed_state_what_they_did() {
    let mut wrong = Vec::new();
    for version in WITH_COPIES {
        for case in &CASES {
            let what = format!("{version:?}, {}", case.what);
            let written = Records::of(&write(&joined(&with_lines(version, case), &what)));
            for (name, kind, count) in [("INSERT", OBJ_INSERT, 1), ("ATTRIB", OBJ_ATTRIB, 3), ("ATTDEF", OBJ_ATTDEF, 2)] {
                let records = all_of(&written, kind);
                assert_eq!(records.len(), count, "{what}: the {name} records");
                for (place, record) in records.into_iter().enumerate() {
                    let states = Record::of(&written, record).common.color;
                    let wanted = case.with_index(if [TAGGED, DEFINITION].contains(&record) { 17 } else { 0 });
                    if states != wanted {
                        wrong.push(format!("{what}: {name} {place}, {record:X}, states {states:X?} and not {wanted:X?}"));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// A caller adds an attribute to that reference, in a colour of its own: it is
/// new and gets the nearest index. The other attributes are not asked. The
/// reading lost their index, and in a reference that a caller changed nothing
/// tells a colour that was set from one that was read.
#[test]
fn an_attribute_added_beside_joined_lines_states_the_nearest_index() {
    let [.., added] = &CASES;
    let mut wrong = Vec::new();
    for version in WITH_COPIES {
        for case in &CASES[..2] {
            let what = format!("{version:?}, beside {}", case.what);
            let mut doc = joined(&with_lines(version, case), &what);
            edit(&mut doc, TAGGED, |entity| {
                let EntityType::Insert(reference) = entity else { panic!("a block reference") };
                let mut attribute = AttributeEntity::simple("ADDED", "new");
                attribute.common.color = added.color();
                reference.attributes.push(attribute);
            });
            let written = Records::of(&write(&doc));
            let long = added.with_index(0).long;
            let is_added = |record: &u64| Record::of(&written, *record).common.color.long == long;
            let records: Vec<u64> = all_of(&written, OBJ_ATTRIB).into_iter().filter(is_added).collect();
            assert_eq!(records.len(), 1, "{what}: the added attribute is in the file");
            wrong.extend(added.wrong(&what, &written, &records));
        }
    }
    assert_none(&wrong);
}

// ── What the save alone makes another ───────────────────────────────────────

/// The file with this colour, and 17 beside it, on each attribute of the block
/// reference and on each corner of the mesh.
fn with_coloured_parts(file: &[u8], case: &Case) -> Vec<u8> {
    let records = Records::of(file);
    let parts = ATTRIBUTES.iter().chain(&MESH_CORNERS);
    let stated: Vec<(u64, Vec<u8>)> = parts
        .map(|part| {
            let mut stated = Record::of(&records, *part);
            stated.common.color = case.with_index(17);
            (*part, stated.encoded())
        })
        .collect();
    with_records(file, &stated)
}

/// The colours that the parts of this owner state, in the order of its list.
fn colours_of_parts(written: &Records, owner: u64) -> Vec<(u64, StoredColor)> {
    let parts = sequence(owner).parts.len();
    // Behind them stands the end marker.
    let listed = with_its_parts(written, owner, parts + 1);
    listed[1..=parts].iter().map(|part| (*part, Record::of(written, *part).common.color)).collect()
}

/// An object takes the number of an attribute and one that of a mesh's corner.
/// The save gives each of the two parts another number, on its own copy, and
/// nobody changed the reference or the mesh: such a part has no record any more
/// and states 0 as before, and those beside it keep what the file states. This
/// fails where a part under a new number counts as new.
#[test]
fn control_a_part_that_the_save_gives_another_number_states_0() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        for case in &CASES[..2] {
            let mut doc = read(&with_coloured_parts(&source(version), case), Reading::Ordinary);
            put_object(&mut doc, "FIRST", ATTRIBUTES[1]);
            put_object(&mut doc, "SECOND", MESH_CORNERS[1]);
            let written = Records::of(&write(&doc));
            for owner in [REFERENCE, MESH] {
                let what = format!("{version:?}, {}, {}", case.what, sequence(owner).what);
                for (place, (part, states)) in colours_of_parts(&written, owner).into_iter().enumerate() {
                    let has_its_number = part == sequence(owner).parts[place];
                    assert_eq!(has_its_number, place != 1, "{what}: {part:X} in place {place}");
                    let wanted = case.with_index(if has_its_number { 17 } else { 0 });
                    if states != wanted {
                        wrong.push(format!("{what}: {part:X} in place {place} states {states:X?} and not {wanted:X?}"));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// A caller adds a hatch along a block reference and a mesh, and the save gives
/// both the link back to it, on its own copy. Their records did not fit together
/// at the read, so nothing is kept of the parts. Nobody changed the two, and
/// each part states 0 as before. This fails where a part of what the save
/// changes counts as new or as a caller's.
#[test]
fn control_the_parts_of_a_hatchs_boundary_that_nobody_changed_state_0() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        // The owner names nobody in the place of its second part.
        let file = source_listing(version, false, false, |sequence| {
            let mut parts = sequence.parts.to_vec();
            parts[1] = NOBODY;
            parts
        });
        for case in &CASES[..2] {
            let mut doc = read(&with_coloured_parts(&file, case), Reading::Ordinary);
            let mut path = BoundaryPath::new();
            path.edges.push(BoundaryEdge::Line(LineEdge { start: Vector2::new(0.0, 0.0), end: Vector2::new(9.0, 0.0) }));
            path.boundary_handles = [REFERENCE, MESH].map(Handle::new).into();
            let mut hatch = Hatch::solid();
            hatch.is_associative = true;
            hatch.paths.push(path);
            let hatch = doc.add_entity(EntityType::Hatch(Box::new(hatch))).expect("the hatch").value();
            let written = Records::of(&write(&doc));
            for owner in [REFERENCE, MESH] {
                let what = format!("{version:?}, {}, {}", case.what, sequence(owner).what);
                let reactors = Record::of(&written, owner).common.reactors;
                assert!(reactors.contains(&hatch), "{what}: the save links it to the hatch");
                for (part, states) in colours_of_parts(&written, owner) {
                    let wanted = case.with_index(0);
                    if states != wanted {
                        wrong.push(format!("{what}: {part:X} states {states:X?} and not {wanted:X?}"));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}
