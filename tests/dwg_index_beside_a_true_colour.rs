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

use acadrust::entities::{AttributeEntity, Circle, Insert, Line, Polyline2D, Vertex2D};
use acadrust::types::{Color, Vector3};
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};
use dwg_records::{
    assert_none, read, read_without_bytes, with_records, write, Reading, Records, FORMATS, READINGS,
};
use old_sequences::record_bits::{Record, StoredColor};
use old_sequences::{edit, sequence, source, source_without_rows, ATTRIBUTES, POLYLINE, REFERENCE};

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
    let polyline = doc.add_entity(EntityType::Polyline2D(polyline)).expect("add").value();
    let mut reference = Insert::new("Tagged", Vector3::new(3.0, 4.0, 0.0));
    reference.common.color = color;
    let mut attribute = AttributeEntity::simple("TAG", "new");
    attribute.common.color = color;
    reference.attributes.push(attribute);
    let reference = doc.add_entity(EntityType::Insert(reference)).expect("add").value();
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
    let acts: [(&str, fn(&mut EntityType)); 2] = [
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
