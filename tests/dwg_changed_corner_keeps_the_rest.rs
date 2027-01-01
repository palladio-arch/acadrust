//! A corner of an old-style polyline that a caller changes, its neighbours and
//! the end marker keep what their records state beside the change.
//!
//! Such a record is not an entity of its own in a document: a corner of a 2D
//! or a 3D polyline and the end marker of any row are folded into their
//! owner. Once anything of the row is changed, all its records are made anew,
//! and what no field holds is lost: a layer, a line type, a material, a plot
//! style and visual styles of their own, a transparency, the number beside a
//! true colour, the full number of an invisibility. The stored bytes still
//! have these values.
//!
//! Three faults pull against each other, and there are tests for each:
//! - **too little:** a value of the file's is lost. Those tests fail where a
//!   save makes the records from the fields alone;
//! - **too much:** an old value stands where the polyline gave its parts
//!   another one, or an old number leads to what is gone. These hold what is
//!   to win over the stored bytes;
//! - **another's:** a new corner gets the values of an old one, under whose
//!   number it was put in.
//!
//! The values are read from the bits of the records, in each format from
//! AC1018 on and in both ways of reading. Nothing is asserted here of the
//! records that have their common values in fields: a polyline's own, a mesh's
//! corners and faces, a reference's attributes.

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/old_sequences.rs"]
mod old_sequences;

use acadrust::entities::{SubentityData, Vertex2D, Vertex3DPolyline, VertexFlags};
use acadrust::tables::{Layer, LineType};
use acadrust::types::{Color, LineWeight, Transparency, Vector3};
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};
use dwg_records::{
    assert_none, named_in, read, read_visiting, read_visiting_without_bytes, with_records, write, Reading, Records,
    FORMATS, READINGS,
};
use old_sequences::record_bits::{bytes_without_index, Common, Record, StoredColor};
use old_sequences::*;
use std::sync::Arc;

/// The number that a record states for a weight of 0.50 mm.
const HALF: u8 = 11;

// ── One change of each field ────────────────────────────────────────────────

type CommonEdit = Box<dyn Fn(u64, &mut Common)>;
type NamedEdit<T> = (&'static str, fn(&mut T));

/// A change of a row, and what it changes in the common values of its folded
/// records. What it changes of the record's own data, and what stands in the
/// fields for data, reactors and a dictionary, is held against a save that
/// knows no stored bytes.
struct Case {
    what: String,
    owner: u64,
    act: Box<dyn Fn(&mut EntityType)>,
    change: CommonEdit,
}

fn check(source: impl Fn(DxfVersion) -> Vec<u8>, cases: &[Case]) {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            for case in cases {
                let row = sequence(case.owner);
                let what = format!("{version:?} {reading:?} {}, {}", row.what, case.what);
                let saved = Saved::after(&file, &before, reading, |doc| edit(doc, case.owner, &case.act));
                wrong.extend(saved.wrong_folded(&what, &folded(row), &case.change));
            }
        }
    }
    assert_none(&wrong);
}

fn data() -> ExtendedDataRecord {
    let mut record = ExtendedDataRecord::new(OTHER_APPLICATION);
    record.add_value(XDataValue::Integer16(42));
    record
}

/// The three things that a folded record has in a field of its owner.
const ATTACHED: [NamedEdit<SubentityData>; 3] = [
    ("extended data", |held| held.extended_data.upsert_record(data())),
    ("reactors", |held| held.reactors.push(Handle::new(OTHER_REACTOR))),
    ("a dictionary", |held| held.xdictionary_handle = Some(Handle::new(OTHER_DICTIONARY))),
];

fn attached(data: &mut Option<Box<SubentityData>>) -> &mut SubentityData {
    data.get_or_insert_with(Box::default)
}

fn corner(entity: &mut EntityType, n: usize) -> &mut Vertex2D {
    let EntityType::Polyline2D(polyline) = entity else { panic!("a 2D polyline") };
    &mut polyline.vertices[n]
}

fn corner_3d(entity: &mut EntityType, n: usize) -> &mut Vertex3DPolyline {
    let EntityType::Polyline3D(polyline) = entity else { panic!("a 3D polyline") };
    &mut polyline.vertices[n]
}

/// One change of each public field of a corner but its handle, under another
/// of which it is a new one, on each of the three corners.
fn corner_cases() -> Vec<Case> {
    let fields: [NamedEdit<Vertex2D>; 8] = [
        ("place", |corner| corner.location = Vector3::new(7.5, -2.0, 0.0)),
        ("bulge", |corner| corner.bulge = -0.25),
        ("start width", |corner| corner.start_width = 2.0),
        ("end width", |corner| corner.end_width = 2.5),
        ("flags", |corner| corner.flags = VertexFlags::CURVE_FIT_TANGENT),
        ("tangent", |corner| corner.curve_tangent = 0.5),
        ("id", |corner| corner.id = 77),
        ("line weight", |corner| corner.line_weight = LineWeight::W0_50),
    ];
    let fields_3d: [NamedEdit<Vertex3DPolyline>; 2] = [
        ("place", |corner| corner.position = Vector3::new(7.5, -2.0, 0.0)),
        ("flags", |corner| corner.flags = 40),
    ];
    let mut cases = Vec::new();
    for (n, &corner_handle) in CORNERS.iter().enumerate() {
        for (what, act) in fields {
            cases.push(Case {
                what: format!("the {what} of corner {n}"),
                owner: POLYLINE,
                act: Box::new(move |entity| act(corner(entity, n))),
                change: Box::new(move |record, common| {
                    if what == "line weight" && record == corner_handle {
                        common.line_weight = HALF;
                    }
                }),
            });
        }
        for (what, act) in fields_3d {
            cases.push(Case {
                what: format!("the {what} of corner {n}"),
                owner: POLYLINE_3D,
                act: Box::new(move |entity| act(corner_3d(entity, n))),
                change: Box::new(|_, _| {}),
            });
        }
        for (what, act) in ATTACHED {
            cases.push(Case {
                what: format!("{what} for corner {n}"),
                owner: POLYLINE,
                act: Box::new(move |entity| act(attached(&mut corner(entity, n).subentity))),
                change: Box::new(|_, _| {}),
            });
            cases.push(Case {
                what: format!("{what} for corner {n}"),
                owner: POLYLINE_3D,
                act: Box::new(move |entity| act(attached(&mut corner_3d(entity, n).subentity))),
                change: Box::new(|_, _| {}),
            });
        }
    }
    cases
}

/// Today it states its polyline's layer, no material and 0 for its
/// invisibility.
#[test]
fn a_changed_corner_keeps_its_other_values() {
    check(source, &corner_cases());
}

/// The layer of a 3D corner is a public field: the caller's wins, and every
/// other value stays.
#[test]
fn a_3d_corner_on_another_layer_keeps_its_other_values() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            for (n, moved) in CORNERS_3D.into_iter().enumerate() {
                let saved = Saved::after(&file, &before, reading, |doc| {
                    edit(doc, POLYLINE_3D, |entity| corner_3d(entity, n).layer = OTHER_LAYER.into());
                });
                let layer = Record::of(&saved.anew, moved).common.layer;
                assert_ne!(layer, PART_LAYER, "the change changes something");
                let row = folded(sequence(POLYLINE_3D));
                wrong.extend(saved.wrong_folded(&format!("{version:?} {reading:?}"), &row, |record, common| {
                    if record == moved {
                        common.layer = layer;
                    }
                }));
            }
        }
    }
    assert_none(&wrong);
}

fn end_data(entity: &mut EntityType) -> &mut Option<Box<SubentityData>> {
    match entity {
        EntityType::Polyline2D(row) => &mut row.seqend_data,
        EntityType::Polyline3D(row) => &mut row.seqend_data,
        EntityType::PolygonMesh(row) => &mut row.seqend_data,
        EntityType::PolyfaceMesh(row) => &mut row.seqend_data,
        EntityType::Insert(row) => &mut row.seqend_data,
        other => panic!("{other:?} has no end marker"),
    }
}

/// Each field of an end marker, for each kind of owner. Today the marker
/// states its owner's layer, no material and 0 for its invisibility.
#[test]
fn a_changed_end_marker_keeps_its_other_values() {
    let mut cases = Vec::new();
    for row in &SEQUENCES {
        for (what, act) in ATTACHED {
            cases.push(Case {
                what: format!("{what} for the end marker"),
                owner: row.owner,
                act: Box::new(move |entity| act(attached(end_data(entity)))),
                change: Box::new(|_, _| {}),
            });
        }
    }
    cases.push(Case {
        what: "the line weight of the end marker".into(),
        owner: POLYLINE,
        act: Box::new(|entity| {
            let EntityType::Polyline2D(polyline) = entity else { panic!("a 2D polyline") };
            polyline.seqend_line_weight = LineWeight::W0_50;
        }),
        change: Box::new(|record, common| {
            if record == sequence(POLYLINE).end {
                common.line_weight = HALF;
            }
        }),
    });
    check(source, &cases);
}

/// Today the end marker states the reference's layer and 0 for its
/// invisibility.
#[test]
fn an_attribute_with_another_text_leaves_the_end_marker_its_values() {
    let cases: Vec<Case> = (0..ATTRIBUTES.len())
        .map(|n| Case {
            what: format!("the text of attribute {n}"),
            owner: REFERENCE,
            act: Box::new(move |entity| {
                let EntityType::Insert(reference) = entity else { panic!("a block reference") };
                reference.attributes[n].set_value("changed");
            }),
            change: Box::new(|_, _| {}),
        })
        .collect();
    check(source, &cases);
}

/// Every record of a row states a true colour of its own, each another, with an
/// index beside it: the owner, all of its corners, faces or attributes, and the
/// end marker. The library writes 0 for the index. One corner is moved, or the
/// words of one attribute are changed, and nobody touches a colour: each record
/// keeps its own with the index, and the rest of what it states. Today every
/// index is 0.
#[test]
fn every_record_of_a_changed_row_keeps_the_index_beside_a_colour_of_its_own() {
    let color_of = |record: u64| StoredColor::long(0xc200_0000 | record as u32, 100 + (record >> 4 & 0x7f) as u16);
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source_with(version, |record, _, common| common.color = color_of(record));
        let before = Records::of(&file);
        for reading in READINGS {
            for row in &SEQUENCES {
                let saved = Saved::after(&file, &before, reading, |doc| {
                    edit(doc, row.owner, |entity| match entity {
                        EntityType::Insert(reference) => reference.attributes[0].set_value("changed"),
                        other => move_a_part(other),
                    });
                });
                let what = format!("{version:?} {reading:?} {}", row.what);
                for record in row.records() {
                    let has = Record::of(&saved.written, record).common.color;
                    if has != color_of(record) {
                        wrong.push(format!("{what}: {record:X} has the colour {has:X?} and not {:X?}", color_of(record)));
                    }
                }
                wrong.extend(saved.wrong_row(&what, row.owner, None));
            }
        }
    }
    assert_none(&wrong);
}

/// A true colour of another kind than the library writes. `C3` is the kind of
/// an index in the place of a colour.
#[test]
fn a_changed_row_keeps_the_byte_that_says_a_corners_kind_of_colour() {
    for kind in [0x00, 0xc3] {
        let cases: Vec<Case> = SEQUENCES
            .iter()
            .map(|row| Case {
                what: format!("a colour of the kind {kind:02X}"),
                owner: row.owner,
                act: Box::new(move_a_part),
                change: Box::new(|_, _| {}),
            })
            .collect();
        check(|version| source_of_kind(version, kind), &cases);
    }
}

// ── Changed outside the document ────────────────────────────────────────────

/// `way` gives the drawing with a part of the row moved.
fn check_outside(way: impl Fn(&[u8], Reading, Handle, bool) -> CadDocument) {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            for row in &SEQUENCES {
                let what = format!("{version:?} {reading:?} {}", row.what);
                let saved = Saved::of(&before, |without| way(&file, reading, Handle::new(row.owner), without));
                wrong.extend(saved.wrong_folded(&what, &folded(row), |_, _| {}));
            }
        }
    }
    assert_none(&wrong);
}

/// The two calls that take a shared image. Today the corners state their
/// polyline's layer.
#[test]
fn a_corner_changed_outside_the_document_keeps_its_other_values() {
    check_outside(|file, reading, owner, without| {
        let mut doc = read_either(file, reading, without);
        let mut taken = doc.remove_entity_arc(owner).expect("take out");
        move_a_part(Arc::make_mut(&mut taken));
        assert_eq!(doc.restore_entity_arc(taken), Some(owner));
        doc
    });
    check_outside(|file, reading, owner, without| {
        let mut doc = read_either(file, reading, without);
        let mut image = doc.get_entity_arc(owner).expect("the entity is in the document");
        move_a_part(Arc::make_mut(&mut image));
        assert!(doc.replace_entity_arc(owner, image).is_some());
        doc
    });
}

/// A visitor gets a row with its corners, and a reference without its
/// attributes. Today the corners state their polyline's layer.
#[test]
fn a_corner_that_a_readings_visitor_changed_keeps_its_other_values() {
    check_outside(|file, reading, owner, without| {
        let visit = |_: &CadDocument, mut entity: EntityType| {
            if entity.common().handle == owner {
                move_a_part(&mut entity);
            }
            Some(entity)
        };
        if without { read_visiting_without_bytes(file, reading, visit) } else { read_visiting(file, reading, visit) }
    });
}

// ── What follows the owner ──────────────────────────────────────────────────

/// A part that had its owner's layer, colour or line type gets what the owner
/// has now, and one that had another keeps it. All other values are the
/// part's own, whether the owner had the same or not.
///
/// Today the parts that differed go along with the owner's layer, and the
/// corners with its line type. Taken from the bytes without this question, the
/// parts that had the owner's keep what it left.
#[test]
fn a_part_follows_its_owner_only_where_it_had_the_owners_value() {
    let changes: [NamedEdit<EntityType>; 8] = [
        ("layer", |entity| entity.common_mut().layer = OTHER_LAYER.into()),
        ("colour", |entity| entity.common_mut().color = Color::Index(5)),
        ("colour of a book", |entity| {
            let common = entity.common_mut();
            common.color = Color::Rgb { r: 10, g: 20, b: 30 };
            common.color_book_handle = Some(Handle::new(BOOK_COLOR));
        }),
        ("line type", |entity| {
            entity.common_mut().linetype = OTHER_LINE_TYPE.into();
            entity.common_mut().linetype_handle = None;
        }),
        ("line type scale", |entity| entity.common_mut().linetype_scale = 3.5),
        ("transparency", |entity| entity.common_mut().transparency = Transparency::new(33)),
        ("visibility", |entity| entity.common_mut().invisible = true),
        ("line weight", |entity| entity.common_mut().line_weight = LineWeight::W0_50),
    ];
    let is_end = |record: u64| SEQUENCES.iter().any(|row| row.end == record);
    // Which parts have the owner's values, and whether every end marker says
    // "by the layer" for its line type.
    type SourceCase = (&'static str, fn(u64) -> bool, bool);
    let sources: [SourceCase; 3] = [
        ("the first and the last corner follow", |record| {
            [CORNERS, CORNERS_3D].iter().any(|corners| [corners[0], corners[2]].contains(&record))
        }, false),
        ("the second corner and the end marker follow", |record| {
            [CORNERS[1], CORNERS_3D[1]].contains(&record) || SEQUENCES.iter().any(|row| row.end == record)
        }, false),
        ("the end marker's line type is the layer's", |_| false, true),
    ];
    let mut wrong = Vec::new();
    for version in FORMATS {
        for (which, follows, by_layer) in sources {
            let file = source_with(version, |record, owner, common| {
                if follows(record) {
                    common.layer = owner.layer;
                    common.color = owner.color;
                    common.line_type = owner.line_type;
                }
                if by_layer && is_end(record) {
                    common.line_type = (0, 0);
                }
            });
            let before = Records::of(&file);
            for reading in READINGS {
                for row in &SEQUENCES {
                    for (changed, act) in changes {
                        let what = format!("{version:?} {reading:?} {}, another {changed}, {which}", row.what);
                        let saved = Saved::after(&file, &before, reading, |doc| edit(doc, row.owner, act));
                        let owner = Record::of(&saved.anew, row.owner).common;
                        wrong.extend(saved.wrong_folded(&what, &folded(row), |record, common| {
                            if !follows(record) {
                                return;
                            }
                            match changed {
                                // A 3D corner has its layer in a field.
                                "layer" if !CORNERS_3D.contains(&record) => common.layer = owner.layer,
                                "colour" | "colour of a book" => common.color = owner.color,
                                "line type" => common.line_type = owner.line_type,
                                _ => {}
                            }
                        }));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The number 28 says "by the layer" as 29 does, and 25 has no meaning of its
/// own and is read as the default. Each comes back beside a corner that
/// moved, and gives way to a caller's weight. Today 28 becomes 29 in the
/// ordinary way of reading, and 25 becomes 31 in both.
#[test]
fn a_number_is_kept_while_it_means_the_same() {
    let [_, second, third] = CORNERS;
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        let stated = |records: &Records, record: u64| Record::of(records, record).common.line_weight;
        assert_eq!([second, third].map(|corner| stated(&before, corner)), [28, 25], "{version:?}: the source");
        for reading in READINGS {
            let what = format!("{version:?} {reading:?}");
            for row in &SEQUENCES {
                let saved = Saved::after(&file, &before, reading, |doc| edit(doc, row.owner, move_a_part));
                for record in folded(row) {
                    let (has, wanted) = (stated(&saved.written, record), stated(&before, record));
                    if has != wanted {
                        wrong.push(format!("{what}, a part moved: {record:X} states {has} and not {wanted}"));
                    }
                }
            }
            for (n, weight, wanted) in [
                (1, LineWeight::W0_50, HALF),
                (1, LineWeight::Default, 31),
                (2, LineWeight::W0_50, HALF),
                (2, LineWeight::ByLayer, 29),
                (0, LineWeight::ByLayer, 29),
            ] {
                let saved = Saved::after(&file, &before, reading, |doc| {
                    edit(doc, POLYLINE, |entity| corner(entity, n).line_weight = weight);
                });
                let has = stated(&saved.written, CORNERS[n]);
                if has != wanted {
                    wrong.push(format!("{what}, {weight:?} for corner {n}: it states {has} and not {wanted}"));
                }
            }
        }
    }
    assert_none(&wrong);
}

// ── What is gone ────────────────────────────────────────────────────────────

/// Something that parts of a row name, and a way to take it away.
struct Named {
    from: DxfVersion,
    place: &'static str,
    number: u64,
    how: &'static str,
    take: fn(&mut CadDocument, u64),
}

fn take_object(doc: &mut CadDocument, number: u64) {
    doc.objects.remove(&Handle::new(number)).expect("the object is in the document");
}

/// A row with a part moved, and what `named` says taken away: none of the
/// folded records names the number in that place, and each has what `change`
/// says beside the source's values.
fn wrong_beside_gone(
    named: &Named,
    check_rest: bool,
    change: impl Fn(u64, &Common, &mut Common),
) -> Vec<String> {
    let mut wrong = Vec::new();
    for version in FORMATS.into_iter().filter(|version| *version >= named.from) {
        let file = source(version);
        let before = Records::of(&file);
        let mut naming = 0;
        for reading in READINGS {
            let saved = Saved::after(&file, &before, reading, |doc| {
                (named.take)(doc, named.number);
                for row in &SEQUENCES {
                    edit(doc, row.owner, move_a_part);
                }
            });
            for row in &SEQUENCES {
                let what =
                    format!("{version:?} {reading:?} {}, the {} {}", row.what, named.place, named.how);
                let owner = Record::of(&saved.anew, row.owner).common;
                for record in folded(row) {
                    if !Record::of(&before, record).common.names(named.place, named.number) {
                        continue;
                    }
                    naming += 1;
                    let common = Record::of(&saved.written, record).common;
                    if common.names(named.place, named.number) {
                        wrong.push(format!("{what}: {record:X} still names {:X}", named.number));
                    }
                    // A 3D corner has its layer in a field.
                    let follows = named.place == "layer" && !CORNERS_3D.contains(&record);
                    if follows && named.how == "taken out" && common.layer != owner.layer {
                        wrong.push(format!("{what}: {record:X} is on the layer {:X}", common.layer));
                    }
                }
                if check_rest {
                    wrong.extend(saved.wrong_folded(&what, &folded(row), |record, common| {
                        change(record, &owner, common);
                    }));
                }
            }
        }
        assert!(naming > 0, "{version:?}: a record names the {}", named.place);
    }
    wrong
}

/// The records made anew name nothing that was taken out of the drawing, or
/// that has another number now, but for what the next tests have. This passes
/// where no value is taken from the stored bytes, and fails where one is taken
/// without a look at what became of the number.
#[test]
fn a_changed_row_names_nothing_that_is_gone() {
    use DxfVersion::{AC1018, AC1021, AC1024};
    let take_layer = |doc: &mut CadDocument, _: u64| {
        doc.layers.remove(PART_LAYER_NAME).expect("layer");
    };
    let mut gone = vec![Named { from: AC1018, place: "layer", number: PART_LAYER, how: "taken out", take: take_layer }];
    let objects = [
        (AC1021, "material", MATERIAL),
        (AC1018, "plot style", PLOT_STYLE),
        (AC1024, "visual style", VISUAL_STYLES[0]),
        (AC1024, "visual style", VISUAL_STYLES[1]),
        (AC1024, "visual style", VISUAL_STYLES[2]),
        (AC1018, "book colour", BOOK_COLOR),
    ];
    for (from, place, number) in objects {
        gone.push(Named { from, place, number, how: "taken out", take: take_object });
        gone.push(Named { from, place, number, how: "renumbered", take: renumber_object });
    }
    let wrong: Vec<String> = gone.iter().flat_map(|named| wrong_beside_gone(named, false, |_, _, _| {})).collect();
    assert_none(&wrong);
}

/// A corner then gets its polyline's line type, and an end marker the
/// layer's. Today a marker names the old number.
#[test]
fn a_line_type_that_only_a_part_names_is_named_by_none_when_it_is_taken_out() {
    let take = |doc: &mut CadDocument, _: u64| {
        doc.line_types.remove(PART_LINE_TYPE_NAME).expect("line type");
    };
    let named =
        Named { from: DxfVersion::AC1018, place: "line type", number: PART_LINE_TYPE, how: "taken out", take };
    assert_none(&wrong_beside_gone(&named, true, |record, owner, common| {
        if common.line_type == (3, PART_LINE_TYPE) {
            let is_end = SEQUENCES.iter().any(|row| row.end == record);
            common.line_type = if is_end { (0, 0) } else { owner.line_type };
        }
    }));
}

/// A reactor that named nothing in the file is not one of the new object that
/// has its number. Today it is, in the ordinary way of reading.
#[test]
fn a_missing_number_given_to_a_new_object_is_named_by_no_part() {
    let give = |doc: &mut CadDocument, number: u64| put_object(doc, "NEW", number);
    let named = Named { from: DxfVersion::AC1018, place: "reactor", number: NOBODY, how: "given away", take: give };
    assert_none(&wrong_beside_gone(&named, false, |_, _, _| {}));
}

/// The corner of a 2D or a 3D polyline with this number: the data that stand in
/// a field for it.
fn corner_data(entity: &mut EntityType, number: u64) -> &mut Option<Box<SubentityData>> {
    let handle = Handle::new(number);
    let found = match entity {
        EntityType::Polyline2D(row) => {
            row.vertices.iter_mut().find(|corner| corner.handle == handle).map(|corner| &mut corner.subentity)
        }
        EntityType::Polyline3D(row) => {
            row.vertices.iter_mut().find(|corner| corner.handle == handle).map(|corner| &mut corner.subentity)
        }
        other => panic!("{other:?} is no polyline"),
    };
    found.expect("the polyline has the corner")
}

/// A named limit, shown as it is: the one exception to "a caller's change
/// always wins". A corner names an object as a reactor that is not in the file.
/// A caller makes an object under that very number and names it in that corner:
/// the save leaves the link out, since the corner's record named the number when
/// it led to nothing. The object is in the file, and a corner whose record did
/// not name the number is linked to it. A stage in which a caller's own link
/// can be told from the file's takes this up.
#[test]
fn limit_a_link_to_a_new_object_under_a_missing_ones_number_is_left_out() {
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        assert!(!before.holds(NOBODY), "{version:?}: the object is missing");
        for reading in READINGS {
            for (owner, corners) in [(POLYLINE, CORNERS), (POLYLINE_3D, CORNERS_3D)] {
                let [other, named, _] = corners;
                let reactors = |records: &Records, corner: u64| Record::of(records, corner).common.reactors;
                assert!(reactors(&before, named).contains(&NOBODY), "{version:?}: the corner names it");
                assert!(!reactors(&before, other).contains(&NOBODY), "{version:?}: the other one does not");
                let mut doc = read_either(&file, reading, false);
                put_object(&mut doc, "NEW", NOBODY);
                edit(&mut doc, owner, |entity| {
                    for corner in [other, named] {
                        attached(corner_data(entity, corner)).reactors = vec![Handle::new(NOBODY)];
                    }
                });
                let written = Records::of(&write(&doc));
                let what = format!("{version:?} {reading:?} {}", sequence(owner).what);
                assert!(written.holds(NOBODY), "{what}: the new object is in the file");
                assert_eq!(reactors(&written, other), [NOBODY], "{what}: the corner that did not name it");
                assert_eq!(reactors(&written, named), [0; 0], "{what}: the corner that named it");
            }
        }
    }
}

/// An object to which the library gives a number itself never meets that limit
/// in a drawing whose next number is right: that lies above every number that
/// the drawing names, one of a missing object among them that is above all
/// records. The new object gets a number above all of these, and the link to it
/// is written.
#[test]
fn an_object_that_the_library_numbers_never_gets_a_missing_ones_number() {
    for version in FORMATS {
        // A number that the drawing gives out and that nothing has then.
        let mut doc = read(&source(version), Reading::Stored);
        let missing = doc.allocate_handle().value();
        let file = write(&doc);
        let records = Records::of(&file);
        let naming: Vec<(u64, Vec<u8>)> = [CORNERS[1], CORNERS_3D[1]]
            .into_iter()
            .map(|corner| {
                let mut record = Record::of(&records, corner);
                record.common.reactors.push(missing);
                (corner, record.encoded())
            })
            .collect();
        let file = with_records(&file, &naming);
        let before = Records::of(&file);
        let highest_record = before.index.keys().max().expect("the drawing has records");
        assert!(*highest_record < missing, "{version:?}: {missing:X} is above all records, {highest_record:X} the highest");
        let named = SEQUENCES.iter().flat_map(|row| row.records()).flat_map(|record| {
            let record = Record::of(&before, record);
            named_in(&before.common(record.handle)).into_iter().map(|(_, number)| number).chain(record.own_targets())
        });
        let highest = named.chain(before.index.keys().copied()).max().expect("the drawing names something");
        assert_eq!(highest, missing, "{version:?}: no number is above it");
        for reading in READINGS {
            for (owner, corners) in [(POLYLINE, CORNERS), (POLYLINE_3D, CORNERS_3D)] {
                let what = format!("{version:?} {reading:?} {}", sequence(owner).what);
                let mut doc = read_either(&file, reading, false);
                let new = doc.allocate_handle();
                assert!(new.value() > highest, "{what}: {new:X} is above {highest:X}");
                put_object(&mut doc, "NEW", new.value());
                edit(&mut doc, owner, |entity| {
                    attached(corner_data(entity, corners[1])).reactors.push(new);
                });
                let written = Records::of(&write(&doc));
                assert!(written.holds(new.value()), "{what}: the new object is in the file");
                let reactors = Record::of(&written, corners[1]).common.reactors;
                assert!(reactors.contains(&new.value()), "{what}: the corner names {reactors:X?}");
            }
        }
    }
}

/// A faulty drawing: two corners name a missing object by a number above the
/// drawing's next one.
const MISSING: u64 = 0x9_0000;

fn source_with_a_low_next_number(version: DxfVersion) -> Vec<u8> {
    source_with(version, |record, _, common| {
        if record == CORNERS[1] || record == CORNERS_3D[1] {
            common.reactors.push(MISSING);
        }
    })
}

/// The library holds such a number back, in both ways of reading: it gives a new
/// object the one behind, and the link to it is written. The drawing's next
/// number itself is left as it was read.
#[test]
fn a_new_object_gets_no_missing_ones_number_in_a_drawing_whose_next_number_is_too_low() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source_with_a_low_next_number(version);
        for reading in READINGS {
            for (owner, corners) in [(POLYLINE, CORNERS), (POLYLINE_3D, CORNERS_3D)] {
                let what = format!("{version:?} {reading:?} {}", sequence(owner).what);
                let mut doc = read_either(&file, reading, false);
                let next = doc.header.handle_seed;
                assert_eq!(next, read_either(&source(version), reading, false).header.handle_seed, "{what}: as read");
                assert!(next <= MISSING, "{what}: the next number is {next:X}");
                let given = std::iter::repeat_with(|| doc.allocate_handle()).find(|given| given.value() >= MISSING);
                let new = given.expect("a number").value();
                if new != MISSING + 1 {
                    wrong.push(format!("{what}: the library comes to give {new:X}"));
                    continue;
                }
                put_object(&mut doc, "NEW", new);
                edit(&mut doc, owner, |entity| {
                    attached(corner_data(entity, corners[1])).reactors = vec![Handle::new(new)];
                });
                let written = Records::of(&write(&doc));
                assert!(written.holds(new), "{what}: the new object is in the file");
                let reactors = Record::of(&written, corners[1]).common.reactors;
                if reactors != [new] {
                    wrong.push(format!("{what}: the corner names {reactors:X?}"));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The same where a save itself has to give a number: two parts have one, so
/// one of them gets the drawing's next. That is the missing object's, and the
/// part gets the one behind.
#[test]
fn a_save_gives_no_part_a_missing_ones_number() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source_with_a_low_next_number(version);
        for reading in READINGS {
            let mut doc = read_either(&file, reading, false);
            let EntityType::Polyline2D(mut other) = new_row(version, POLYLINE) else { panic!("a 2D polyline") };
            other.common.handle = doc.allocate_handle();
            other.seqend_handle = Some(doc.allocate_handle());
            while doc.header.handle_seed < MISSING {
                doc.allocate_handle();
            }
            // Its corners have the numbers of the old one's.
            doc.add_entity(EntityType::Polyline2D(other)).expect("add");
            assert!(doc.header.handle_seed <= MISSING + 1, "{version:?} {reading:?}: {:X}", doc.header.handle_seed);
            let written = Records::of(&write(&doc));
            assert!(written.holds(MISSING + 1), "{version:?} {reading:?}: the save gave numbers");
            if written.holds(MISSING) {
                wrong.push(format!("{version:?} {reading:?}: a part has the missing object's number"));
            }
        }
    }
    assert_none(&wrong);
}

/// Another line type of the old one's name has taken its place: an end marker
/// that had the old one names it. This passes today, and fails where a number
/// that is gone is taken for "by the layer" without a look at the name.
#[test]
fn an_end_marker_names_the_line_type_that_was_made_again() {
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            let saved = Saved::after(&file, &before, reading, |doc| {
                doc.line_types.remove(PART_LINE_TYPE_NAME).expect("line type");
                let mut line_type = LineType::new(PART_LINE_TYPE_NAME);
                line_type.handle = Handle::new(0x70040);
                doc.line_types.add(line_type).unwrap();
                for row in &SEQUENCES {
                    edit(doc, row.owner, move_a_part);
                }
            });
            let line_type = |records: &Records, record: u64| Record::of(records, record).common.line_type;
            let naming: Vec<u64> =
                SEQUENCES.iter().map(|row| row.end).filter(|end| line_type(&before, *end) == (3, PART_LINE_TYPE)).collect();
            assert!(!naming.is_empty(), "{version:?}: an end marker names it");
            for end in naming {
                assert_eq!(line_type(&saved.written, end), (3, 0x70040), "{version:?} {reading:?}: {end:X}");
            }
        }
    }
}

/// Another layer of the old one's name has taken its place: the parts that
/// were on the old one go to it. Today they go to their owner's.
#[test]
fn a_part_goes_to_the_layer_that_has_the_old_ones_name() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            let saved = Saved::after(&file, &before, reading, |doc| {
                doc.layers.remove(PART_LAYER_NAME).expect("layer");
                let mut layer = Layer::new(PART_LAYER_NAME);
                layer.handle = Handle::new(0x70020);
                doc.layers.add(layer).unwrap();
                for row in &SEQUENCES {
                    edit(doc, row.owner, move_a_part);
                }
            });
            for row in &SEQUENCES {
                let what = format!("{version:?} {reading:?} {}", row.what);
                wrong.extend(saved.wrong_folded(&what, &folded(row), |_, common| common.layer = 0x70020));
            }
        }
    }
    assert_none(&wrong);
}

// ── What is new ─────────────────────────────────────────────────────────────

/// The common values of a new corner or end marker of the owner whose record
/// states `owner`: the owner's layer, colour and line type, and nothing else.
fn new_part(owner: u64, common: &Common, is_end: bool) -> Common {
    Common {
        data: Vec::new(),
        picture: None,
        mode: 0,
        owner,
        reactors: Vec::new(),
        dictionary: None,
        in_store: false,
        color: common.color,
        transparency: None,
        scale: 1.0,
        layer: common.layer,
        line_type: if is_end { (0, 0) } else { common.line_type },
        material: (0, 0),
        shadow: 0,
        plot_style: (0, 0),
        visual_styles: [None; 3],
        invisibility: 0,
        line_weight: 29,
    }
}

/// What of these records is other than in a save that knows no stored bytes.
fn wrong_against_anew(what: &str, saved: &Saved<'_>, records: &[u64]) -> Vec<String> {
    let is_other = |record: &&u64| saved.written.bytes(**record) != saved.anew.bytes(**record);
    records.iter().filter(is_other).map(|record| format!("{what}: {record:X} is not as a new one")).collect()
}

/// A corner without a number, one with a number of its own, one of another
/// polyline that has the number of a corner taken out, and the parts of a new
/// row that was put in under all the numbers of an old one. This passes where
/// no value is taken from the stored bytes. It fails where one is taken for a
/// number without a look at whose it was, or the old row is not forgotten.
#[test]
fn a_new_corner_gets_no_values_of_an_old_one() {
    let place = Vector3::new(9.0, 9.0, 0.0);
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            for number in [Handle::NULL, Handle::new(0x70010)] {
                for owner in [POLYLINE, POLYLINE_3D] {
                    let what = format!("{version:?} {reading:?} {}, number {number:X}", sequence(owner).what);
                    let saved = Saved::after(&file, &before, reading, |doc| {
                        edit(doc, owner, |entity| match entity {
                            EntityType::Polyline2D(polyline) => {
                                polyline.vertices.insert(1, Vertex2D { handle: number, ..Vertex2D::new(place) });
                            }
                            EntityType::Polyline3D(polyline) => {
                                let mut new = Vertex3DPolyline::new(place);
                                new.handle = number;
                                new.layer = OWNER_LAYER.into();
                                polyline.vertices.insert(1, new);
                            }
                            other => panic!("{other:?}"),
                        });
                    });
                    // The owner lists its corners and then its end marker.
                    let record = Record::of(&saved.written, owner);
                    let new = record.own_targets()[1];
                    assert_eq!(record.own_targets().len(), 5, "{what}: the owner's list");
                    assert!(!before.holds(new), "{what}: {new:X} is new");
                    let of_owner = Record::of(&saved.anew, owner).common;
                    let other = Record::of(&saved.written, new).common.other_than(&new_part(owner, &of_owner, false));
                    wrong.extend(other.iter().map(|other| format!("{what}: {new:X} states {other}")));
                    wrong.extend(wrong_against_anew(&what, &saved, &[new]));
                }
            }

            let what = format!("{version:?} {reading:?}, another polyline's corner");
            let saved = Saved::after(&file, &before, reading, |doc| {
                edit(doc, POLYLINE, |entity| {
                    let EntityType::Polyline2D(polyline) = entity else { panic!("a 2D polyline") };
                    polyline.vertices.remove(0);
                });
                let EntityType::Polyline2D(mut other) = new_row(version, POLYLINE) else { panic!("a 2D polyline") };
                other.common.handle = Handle::new(0x70030);
                other.vertices.truncate(1);
                other.seqend_handle = None;
                doc.add_entity(EntityType::Polyline2D(other)).expect("add");
            });
            let new = Record::of(&saved.written, CORNERS[0]).common;
            let of_owner = Record::of(&saved.anew, 0x70030).common;
            let other = new.other_than(&new_part(0x70030, &of_owner, false));
            wrong.extend(other.iter().map(|other| format!("{what} states {other}")));
        }
    }
    assert_none(&wrong);
    for_each_new_row(|what, row, saved| wrong_against_anew(what, saved, &folded(row)));
}

/// `check` gets each new row that was put in under the numbers of an old one,
/// by each way and also while a copy of the drawing is alive.
fn for_each_new_row(check: impl Fn(&str, &'static Sequence, &Saved<'_>) -> Vec<String>) {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            for row in &SEQUENCES {
                for (way, replace) in REPLACEMENTS {
                    for with_copy in [false, true] {
                        let what = format!("{version:?} {reading:?} {}, {way}, a copy {with_copy}", row.what);
                        let saved = Saved::after(&file, &before, reading, |doc| {
                            let copy = with_copy.then(|| doc.clone());
                            replace(doc, new_row(version, row.owner));
                            drop(copy);
                        });
                        wrong.extend(check(&what, row, &saved));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The new row under old numbers holds nothing at all of the old one. Today a corner and an end
/// marker state the old one's colour, line type scale and line weight, which
/// the document keeps by their number beside the stored bytes.
#[test]
fn a_new_row_under_old_numbers_gets_no_values_that_the_document_kept() {
    for_each_new_row(|what, row, saved| {
        let owner = Record::of(&saved.anew, row.owner).common;
        assert_eq!(owner.color, StoredColor::long(0xc211_2233, 158), "{what}: the new owner's colour");
        folded(row)
            .into_iter()
            .flat_map(|record| {
                let wanted = new_part(row.owner, &owner, record == row.end);
                let other = Record::of(&saved.written, record).common.other_than(&wanted);
                other.into_iter().map(move |other| format!("{what}: {record:X} states {other}"))
            })
            .collect()
    });
}

/// A new row under the number of an old one, its parts under numbers of their
/// own. Later its end marker gets the old one's number, and a corner that of an
/// old corner: neither takes anything from it. This fails where only what the
/// new row has the numbers of is forgotten when it is added.
#[test]
fn a_part_that_gets_an_old_number_later_gets_no_values_of_the_old_one() {
    let shift = |handle: &mut Handle| *handle = Handle::new(handle.value() + 0x2_0000);
    let shift_end = |end: &mut Option<Handle>| end.iter_mut().for_each(shift);
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        for reading in READINGS {
            for row in &SEQUENCES {
                for (way, replace) in REPLACEMENTS {
                    let mut doc = read_either(&file, reading, false);
                    let mut new = new_row(version, row.owner);
                    match &mut new {
                        EntityType::Polyline2D(polyline) => {
                            polyline.vertices.iter_mut().for_each(|corner| shift(&mut corner.handle));
                            shift_end(&mut polyline.seqend_handle);
                        }
                        EntityType::Polyline3D(polyline) => {
                            polyline.vertices.iter_mut().for_each(|corner| shift(&mut corner.handle));
                            shift_end(&mut polyline.seqend_handle);
                        }
                        EntityType::PolygonMesh(mesh) => shift_end(&mut mesh.seqend_handle),
                        EntityType::PolyfaceMesh(faces) => shift_end(&mut faces.seqend_handle),
                        EntityType::Insert(reference) => shift_end(&mut reference.seqend_handle),
                        other => panic!("{other:?} is no row"),
                    }
                    replace(&mut doc, new);
                    let end = Some(Handle::new(row.end));
                    edit(&mut doc, row.owner, |entity| match entity {
                        EntityType::Polyline2D(polyline) => {
                            for (corner, handle) in polyline.vertices.iter_mut().zip(CORNERS) {
                                corner.handle = Handle::new(handle);
                            }
                            polyline.seqend_handle = end;
                        }
                        EntityType::Polyline3D(polyline) => {
                            for (corner, handle) in polyline.vertices.iter_mut().zip(CORNERS_3D) {
                                corner.handle = Handle::new(handle);
                            }
                            polyline.seqend_handle = end;
                        }
                        EntityType::PolygonMesh(mesh) => mesh.seqend_handle = end,
                        EntityType::PolyfaceMesh(faces) => faces.seqend_handle = end,
                        EntityType::Insert(reference) => reference.seqend_handle = end,
                        other => panic!("{other:?} is no row"),
                    });
                    let written = Records::of(&write(&doc));
                    let owner = Record::of(&written, row.owner).common;
                    for record in folded(row) {
                        let wanted = new_part(row.owner, &owner, record == row.end);
                        let other = Record::of(&written, record).common.other_than(&wanted);
                        wrong.extend(other.iter().map(|other| {
                            format!("{version:?} {reading:?} {}, {way}: {record:X} states {other}", row.what)
                        }));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// A visitor changes a row, the caller puts a new one under all its numbers,
/// and more records are built into the document. The build knows nothing of the
/// old row, and the new one is still new.
#[test]
fn a_new_row_gets_no_values_of_one_that_a_visitor_changed_after_a_second_build() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let others = source_without_rows(version);
        for row in &SEQUENCES {
            let visit = |_: &CadDocument, mut entity: EntityType| {
                if entity.common().handle.value() == row.owner {
                    move_a_part(&mut entity);
                }
                Some(entity)
            };
            for (way, replace) in REPLACEMENTS {
                let mut doc = read_visiting(&file, Reading::Ordinary, visit);
                replace(&mut doc, new_row(version, row.owner));
                build_again(&mut doc, &others);
                let what = format!("{version:?} {}, {way}", row.what);
                let written = Records::of(&write(&doc));
                assert!(written.holds(row.owner), "{what}: the new row is in the file");
                let owner = Record::of(&written, row.owner).common;
                for record in folded(row) {
                    let wanted = new_part(row.owner, &owner, record == row.end);
                    let other = Record::of(&written, record).common.other_than(&wanted);
                    wrong.extend(other.iter().map(|other| format!("{what}: {record:X} states {other}")));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The polyline of another reading of the same drawing, put in the place of
/// this one's by the calls that take a shared image. It is not the entity that
/// this document read: what its fields hold goes with it, and its corners and
/// its end marker take nothing from the records here.
#[test]
fn a_polyline_of_another_reading_takes_no_values_of_the_one_it_replaces() {
    type Replacement = (&'static str, fn(&mut CadDocument, Arc<EntityType>));
    let ways: [Replacement; 2] = [
        ("replace_entity_arc", |doc, image| {
            assert!(doc.replace_entity_arc(image.common().handle, image).is_some());
        }),
        ("remove_entity_arc, restore_entity_arc", |doc, image| {
            assert!(doc.remove_entity_arc(image.common().handle).is_some());
            assert!(doc.restore_entity_arc(image).is_some());
        }),
    ];
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            for owner in [POLYLINE, POLYLINE_3D] {
                for (way, put) in ways {
                    let row = sequence(owner);
                    let what = format!("{version:?} {reading:?} {}, {way}", row.what);
                    let saved = Saved::after(&file, &before, reading, |doc| {
                        let other = read(&file, reading);
                        put(doc, other.get_entity_arc(Handle::new(owner)).expect("the other drawing has it"));
                    });
                    let of_owner = Record::of(&saved.written, owner).common;
                    let wanted = StoredColor::long(0xc211_2233, 158);
                    if (of_owner.color, of_owner.invisibility, of_owner.line_weight) != (wanted, 0, 29) {
                        wrong.push(format!("{what}: {owner:X} states a number of the old one"));
                    }
                    let of_owner = Record::of(&saved.anew, owner).common;
                    for record in folded(row) {
                        let fields = Record::of(&saved.anew, record).common;
                        let mut wanted = Common {
                            data: fields.data,
                            reactors: fields.reactors,
                            dictionary: fields.dictionary,
                            in_store: fields.in_store,
                            ..new_part(owner, &of_owner, record == row.end)
                        };
                        // A field: a 3D corner's layer, and the line weight of
                        // a 2D corner and of its polyline's end marker.
                        if CORNERS_3D.contains(&record) {
                            wanted.layer = fields.layer;
                        }
                        if owner == POLYLINE {
                            wanted.line_weight = fields.line_weight;
                        }
                        let other = Record::of(&saved.written, record).common.other_than(&wanted);
                        wrong.extend(other.iter().map(|other| format!("{what}: {record:X} states {other}")));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// Two line types have one name, a polyline names the second by its number,
/// and that one is renamed. The number says which was meant: the row names the
/// second, by its bytes, made anew beside a corner that moved, and without
/// stored bytes. Today a row made anew names the first.
#[test]
fn a_row_names_the_renamed_one_of_two_line_types_by_its_number() {
    let [first, second] = [0x7_0050, 0x7_0060];
    let mut wrong = Vec::new();
    for version in FORMATS {
        let mut doc = read_either(&source_without_rows(version), Reading::Ordinary, false);
        for handle in [first, second] {
            let mut line_type = LineType::new("Twice");
            line_type.handle = Handle::new(handle);
            doc.line_types.add_allow_duplicate(line_type);
        }
        let EntityType::Polyline2D(mut polyline) = new_row(version, POLYLINE) else { panic!("a 2D polyline") };
        polyline.common.linetype = "Twice".into();
        polyline.common.linetype_handle = Some(Handle::new(second));
        doc.add_entity(EntityType::Polyline2D(polyline)).unwrap();
        let file = write(&doc);
        let before = Records::of(&file);
        let line_type = |records: &Records, record: u64| Record::of(records, record).common.line_type;
        for record in [POLYLINE].into_iter().chain(CORNERS) {
            assert_eq!(line_type(&before, record), (3, second), "{version:?}: {record:X} in the source");
        }
        for reading in READINGS {
            for (way, without, is_moved) in
                [("nobody changed the row", false, false), ("a corner moved", false, true), ("no stored bytes", true, false)]
            {
                let mut doc = read_either(&file, reading, without);
                let renamed = doc.line_types.iter_mut().find(|line_type| line_type.handle == Handle::new(second));
                renamed.expect("the second").name = "Renamed".into();
                doc.resync_table_keys();
                if is_moved {
                    edit(&mut doc, POLYLINE, move_a_part);
                }
                let written = Records::of(&write(&doc));
                for record in sequence(POLYLINE).records() {
                    let (has, wanted) = (line_type(&written, record), line_type(&before, record));
                    if has != wanted {
                        wrong.push(format!("{version:?} {reading:?}, {way}: {record:X} names {has:X?} and not {wanted:X?}"));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The stored bytes are of one format and give no value to another. A record
/// that was read has the bytes that a save gives it which knows no stored ones,
/// but that it has 0 beside a true colour.
#[test]
fn a_changed_row_in_another_format_takes_no_stored_values() {
    let mut wrong = Vec::new();
    for from in FORMATS {
        let file = source(from);
        let before = Records::of(&file);
        for to in FORMATS.into_iter().filter(|to| *to != from) {
            for reading in READINGS {
                let saved = Saved::after(&file, &before, reading, |doc| {
                    for row in &SEQUENCES {
                        edit(doc, row.owner, move_a_part);
                    }
                    doc.version = to;
                });
                assert_eq!(saved.written.version, to);
                for row in &SEQUENCES {
                    let what = format!("{from:?} to {to:?} {reading:?} {}", row.what);
                    for record in folded(row) {
                        let (has, index) = bytes_without_index(&saved.written, record);
                        let is_as_anew = has == bytes_without_index(&saved.anew, record).0;
                        if !is_as_anew || index != 0 {
                            wrong.push(format!("{what}: {record:X}, as made anew {is_as_anew}, has {index} beside it"));
                        }
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

// ── What the tests above rest on ────────────────────────────────────────────

/// The source's folded records state values that no field holds, and a
/// drawing read and saved unchanged still has them.
#[test]
fn control_the_source_states_what_no_field_of_a_part_holds() {
    for version in FORMATS {
        let file = source(version);
        let records = Records::of(&file);
        let [first, second, third] = CORNERS.map(|corner| Record::of(&records, corner).common);
        assert_eq!([first.invisibility, second.invisibility, third.invisibility], [2, 10, 4], "{version:?}");
        assert_eq!(first.color, StoredColor::long(0xc240_80c0, 251), "{version:?}");
        assert_eq!(second.color.book, Some(BOOK_COLOR), "{version:?}");
        assert_eq!(first.transparency, Some(0x0200_0060), "{version:?}");
        assert_eq!([first.layer, second.layer, third.layer], [PART_LAYER; 3], "{version:?}");
        for reading in READINGS {
            let written = Records::of(&write(&read_either(&file, reading, false)));
            for record in SEQUENCES.iter().flat_map(folded) {
                assert_eq!(Record::of(&written, record), Record::of(&records, record), "{version:?} {reading:?}");
            }
        }
    }
}
