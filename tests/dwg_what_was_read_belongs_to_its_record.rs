//! What the library keeps of a record that was read belongs to that record.
//!
//! Beside the stored bytes a document keeps more by a record's number: the
//! values of a corner and of an end marker that differ from their owner's, the
//! mark that a record has data in the data store, the number of a line weight,
//! an empty slot for a plot style. All of it is of the entity that was read
//! under the number. Something new under the same number has nothing of it, each
//! time it comes. The entity that was read has it again when it comes back. And
//! an object or the record of a table keeps what it has, whatever happens to an
//! entity that brings its number.

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/old_sequences.rs"]
mod old_sequences;

use acadrust::classes::DxfClass;
use acadrust::entities::{
    AttributeEntity, EntityCommon, Insert, Light, Line, PolyfaceFace, PolygonMeshVertex, Polyline2D, UnknownEntity,
    Vertex2D, Viewport, Wipeout,
};
use acadrust::io::dwg::dwg_document_builder::DwgDocumentBuilder;
use acadrust::io::dwg::dwg_stream_readers::object_reader::common::{OBJ_VERTEX_2D, OBJ_VERTEX_MESH};
use acadrust::io::dwg::dwg_stream_readers::object_reader::DwgObjectReader;
use acadrust::objects::ObjectType;
use acadrust::types::{Color, Vector3};
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};
use dwg_records::{
    assert_none, bits, framed, read, read_visiting, read_without_bytes, with_records, write, Reading, Records, FORMATS,
    READINGS,
};
use old_sequences::record_bits::{
    extended_data, head, put_together, record_bits, references, target, Bits, Common, Record, StoredColor, Written,
};
use old_sequences::*;
use std::sync::Arc;

/// The formats whose records say whether they have data in the data store.
const WITH_STORE: [DxfVersion; 2] = [DxfVersion::AC1027, DxfVersion::AC1032];

// ── What a record states, of any kind ───────────────────────────────────────

/// The bits of a record, and the place of its mark for the data store.
fn mark_of(records: &Records, handle: u64) -> (Vec<bool>, usize) {
    let (all, count) = record_bits(records, handle);
    let mut read = Bits::new(&all, 0);
    head(&mut read, records.version, count);
    assert_eq!(read.reference().1, handle, "the record's own handle");
    extended_data(&mut read);
    // Of an object: how many reactors it has, and whether it has no dictionary.
    read.bit_long();
    read.bit();
    let at = read.at;
    (all, at)
}

/// Whether this object or record of a table says that it has data in the store.
fn is_marked(records: &Records, handle: u64) -> bool {
    let (all, at) = mark_of(records, handle);
    all[at]
}

/// `file` with the mark in these objects.
fn marking(file: &[u8], handles: &[u64]) -> Vec<u8> {
    let records = Records::of(file);
    let marked: Vec<(u64, Vec<u8>)> = handles
        .iter()
        .map(|handle| {
            let (mut all, at) = mark_of(&records, *handle);
            all[at] = true;
            let bytes: Vec<u8> =
                all.chunks(8).map(|byte| byte.iter().fold(0, |value, bit| value << 1 | u8::from(*bit))).collect();
            let count = record_bits(&records, *handle).1.expect("the format says how long the references are");
            (*handle, framed(records.version, &bytes, count as i64))
        })
        .collect();
    with_records(file, &marked)
}

/// The colour of the single entities here, and as the library states it.
const COLOR: Color = Color::Rgb { r: 10, g: 20, b: 30 };
const MADE_ANEW: StoredColor = StoredColor::long(0xc20a_141e, 168);

type Numbers = (StoredColor, u16, u8);
const STATED: Numbers = (StoredColor::long(0xc20a_141e, 17), 2, 28);
const OF_A_NEW_ONE: Numbers = (MADE_ANEW, 0, 29);

fn numbers_of(records: &Records, handle: u64) -> Numbers {
    let common = Record::of(records, handle).common;
    (common.color, common.invisibility, common.line_weight)
}

/// `file` with the numbers above in a drawn record of any kind, also of one
/// that has the number of a class.
fn stating(file: &[u8], handle: u64) -> Vec<u8> {
    let records = Records::of(file);
    let version = records.version;
    let (all, count) = record_bits(&records, handle);
    let mut read = Bits::new(&all, 0);
    let (kind, end) = head(&mut read, version, count);
    let from_handle = read.at;
    let mut read = Bits::new(&all, from_handle);
    read.reference();
    extended_data(&mut read);
    assert!(!read.bit(), "{handle:X}: a record without a picture");
    let start = read.at;
    let all_references = references(&all, end);
    let mut used = 0;
    let mut next = || {
        used += 1;
        target(handle, &all_references[used - 1])
    };
    let common = Common::from_mode(&mut read, version, &mut next);
    let stop = read.at;
    assert_eq!(common.color, MADE_ANEW, "{handle:X}: the colour of the made drawing");
    let (color, invisibility, line_weight) = STATED;
    let common = Common { color, invisibility, line_weight, ..common };

    let mut main = Written::default();
    let mut size_at = None;
    if version >= DxfVersion::AC1024 {
        match kind {
            0..=0xff => main.number(u64::from(kind), 10),
            0x1f0..=0x2ef => main.number(0x100 | u64::from(kind - 0x1f0), 10),
            _ => {
                main.number(2, 2);
                main.bytes(&kind.to_le_bytes());
            }
        }
    } else {
        main.bit_short(kind);
        size_at = Some(main.0.len());
        main.number(0, 32);
    }
    main.0.extend_from_slice(&all[from_handle..start]);
    let mut handles = Vec::new();
    common.put_from_mode(version, &mut main, &mut handles);
    main.0.extend_from_slice(&all[stop..end]);
    handles.extend_from_slice(&all_references[used..]);
    let file = with_records(file, &[(handle, put_together(version, main.0, size_at, &handles))]);
    let held = Records::of(&file);
    assert_eq!(numbers_of(&held, handle), STATED, "{handle:X}: the source");
    assert_eq!(held.kind(handle) as u16, kind, "{handle:X}: the kind in the source");
    file
}

/// Where the line with this number ends in a saved file.
fn end_in(file: &[u8], handle: u64) -> Vector3 {
    let doc = read(file, Reading::Ordinary);
    let Some(EntityType::Line(line)) = doc.get_entity(Handle::new(handle)) else { panic!("the line {handle:X}") };
    line.end
}

/// The drawing of the rows without them, and with this entity.
fn with_entity(version: DxfVersion, entity: EntityType) -> (Vec<u8>, u64) {
    let mut doc = read(&source_without_rows(version), Reading::Ordinary);
    let handle = doc.add_entity(entity).expect("add").value();
    (write(&doc), handle)
}

// ── An object keeps its own mark ────────────────────────────────────────────

/// A layout and a layer say that they have data in the store. A new polyline
/// brings the number of one of them for a corner, and the save gives the corner
/// another. The layout and the layer still say so.
#[test]
fn an_object_keeps_its_mark_when_a_new_polyline_brings_its_number() {
    let mut wrong = Vec::new();
    for version in WITH_STORE {
        let made = source(version);
        let doc = read(&made, Reading::Ordinary);
        let layouts = doc.objects.iter().filter(|(_, object)| matches!(object, ObjectType::Layout(_)));
        let layout = layouts.map(|(handle, _)| handle.value()).min().expect("the drawing has a layout");
        let file = marking(&made, &[layout, PART_LAYER]);
        for reading in READINGS {
            let untouched = Records::of(&write(&read(&file, reading)));
            for (what, holder) in [("layout", layout), ("layer", PART_LAYER)] {
                assert!(is_marked(&untouched, holder), "{version:?} {reading:?}: the {what} of a drawing nobody changed");
                let mut doc = read(&file, reading);
                let mut polyline = Polyline2D::new();
                for x in [1.0, 2.0] {
                    polyline.add_vertex(Vertex2D::new(Vector3::new(x, 0.0, 0.0)));
                }
                polyline.vertices[0].handle = Handle::new(holder);
                doc.add_entity(EntityType::Polyline2D(Box::new(polyline))).expect("add");
                if !is_marked(&Records::of(&write(&doc)), holder) {
                    wrong.push(format!("{version:?} {reading:?}: the {what} {holder:X} lost its mark"));
                }
            }
        }
    }
    assert_none(&wrong);
}

// ── A new part has no old mark ──────────────────────────────────────────────

/// A face with the mark is taken out of its mesh by hand, then the mesh is
/// taken out and a new one put in under its number, with parts of its own.
/// Later a face of the new one gets the old face's number: it has no data in
/// the store, and says none.
#[test]
fn a_new_face_has_no_mark_of_one_that_left_its_mesh_before() {
    let marked = FACES_PARTS[5];
    let shift = |handle: &mut Handle| *handle = Handle::new(handle.value() + 0x2_0000);
    let faces = |entity: &mut EntityType, act: &dyn Fn(&mut Vec<PolyfaceFace>)| {
        let EntityType::PolyfaceMesh(mesh) = entity else { panic!("a polyface mesh") };
        act(&mut mesh.faces);
    };
    let mut wrong = Vec::new();
    for version in WITH_STORE {
        let file = source(version);
        assert!(Record::of(&Records::of(&file), marked).common.in_store, "{version:?}: the source");
        for reading in READINGS {
            for (way, replace) in REPLACEMENTS {
                let mut doc = read(&file, reading);
                edit(&mut doc, FACES, |entity| {
                    faces(entity, &|faces| faces.retain(|face| face.common.handle != Handle::new(marked)));
                });
                let mut new = new_row(version, FACES);
                let EntityType::PolyfaceMesh(mesh) = &mut new else { panic!("a polyface mesh") };
                mesh.vertices.iter_mut().for_each(|corner| shift(&mut corner.common.handle));
                mesh.faces.iter_mut().for_each(|face| shift(&mut face.common.handle));
                mesh.seqend_handle.iter_mut().for_each(shift);
                replace(&mut doc, new);
                edit(&mut doc, FACES, |entity| {
                    faces(entity, &|faces| faces[0].common.handle = Handle::new(marked));
                });
                let written = Records::of(&write(&doc));
                if Record::of(&written, marked).common.in_store {
                    wrong.push(format!("{version:?} {reading:?}, {way}: the new face {marked:X} has the mark"));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// A new mesh brings the number of a corner of a 2D polyline that has the mark.
/// The save leaves it to the mesh and gives the old corner another: the mesh's
/// corner is new and has no mark.
#[test]
fn a_new_corner_that_the_save_gives_an_old_number_has_no_mark() {
    let marked = CORNERS[2];
    let mut wrong = Vec::new();
    for version in WITH_STORE {
        let file = source(version);
        let before = Records::of(&file);
        assert_eq!(before.kind(marked), OBJ_VERTEX_2D);
        assert!(Record::of(&before, marked).common.in_store, "{version:?}: the source");
        for reading in READINGS {
            let mut doc = read(&file, reading);
            let EntityType::PolygonMesh(mut mesh) = new_row(version, MESH) else { panic!("a polygon mesh") };
            mesh.common.handle = Handle::NULL;
            mesh.seqend_handle = None;
            let free = |corner: &mut PolygonMeshVertex| corner.common.handle = Handle::NULL;
            mesh.vertices.iter_mut().for_each(free);
            mesh.vertices[0].common.handle = Handle::new(marked);
            doc.add_entity(EntityType::PolygonMesh(mesh)).expect("add");
            let written = Records::of(&write(&doc));
            assert_eq!(written.kind(marked), OBJ_VERTEX_MESH, "{version:?} {reading:?}: the mesh's corner has the number");
            if Record::of(&written, marked).common.in_store {
                wrong.push(format!("{version:?} {reading:?}: the new corner {marked:X} has the mark"));
            }
        }
    }
    assert_none(&wrong);
}

// ── Undo and redo ───────────────────────────────────────────────────────────

/// What an undo puts back beside the entity: the lists of the blocks and the
/// objects.
struct Rest {
    blocks: acadrust::tables::Table<acadrust::tables::BlockRecord>,
    entity: Arc<EntityType>,
    objects: Vec<(Handle, ObjectType)>,
}

impl Rest {
    fn of(doc: &CadDocument, owner: u64) -> Self {
        Self {
            blocks: doc.block_records.clone(),
            entity: doc.get_entity_arc(Handle::new(owner)).expect("the entity is in the document"),
            objects: doc.objects.iter().map(|(handle, object)| (*handle, object.clone())).collect(),
        }
    }

    fn put_back(&self, doc: &mut CadDocument, put: fn(&mut CadDocument, Arc<EntityType>)) {
        put(doc, Arc::clone(&self.entity));
        doc.block_records = self.blocks.clone();
        doc.objects.clear();
        doc.objects.extend(self.objects.iter().cloned());
    }
}

type Undo = (&'static str, fn(&mut CadDocument, Arc<EntityType>));

/// The ways by which an undo puts an image in the place of what is there.
const UNDOS: [Undo; 2] = [
    ("remove_entity_arc, restore_entity_arc", |doc, image| {
        doc.remove_entity_arc(image.common().handle).expect("take out");
        doc.restore_entity_arc(image).expect("put back");
    }),
    ("replace_entity_arc", |doc, image| {
        doc.replace_entity_arc(image.common().handle, image).expect("replace");
    }),
];

/// What of a row is other than in a drawing that never had another row under
/// its number. The space it is in is left out.
fn wrong_as_new(what: &str, written: &Records, alone: &Records, row: &Sequence) -> Vec<String> {
    let mut wrong = Vec::new();
    for record in row.records() {
        let (has, mut wanted) = (Record::of(written, record), Record::of(alone, record));
        (wanted.common.mode, wanted.common.owner) = (has.common.mode, has.common.owner);
        let other = has.common.other_than(&wanted.common);
        wrong.extend(other.iter().map(|other| format!("{what}: {record:X} states {other}")));
        if !has.has_own_data_of(&wanted) {
            wrong.push(format!("{what}: {record:X} has other data of its own"));
        }
    }
    wrong
}

/// A new row takes the place of an old one under all its numbers. An undo puts
/// the old one back, and a redo the new one: it is as new as it was, and as in
/// a drawing that never had the old one.
#[test]
fn a_new_row_that_a_redo_puts_back_has_nothing_of_the_old_one() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        for row in &SEQUENCES {
            let mut doc = read(&source_without_rows(version), Reading::Ordinary);
            doc.add_entity(new_row(version, row.owner)).expect("add");
            let alone = Records::of(&write(&doc));
            for reading in READINGS {
                for (way, replace) in REPLACEMENTS {
                    for (undo, put) in UNDOS {
                        let mut doc = read(&file, reading);
                        let before = Rest::of(&doc, row.owner);
                        replace(&mut doc, new_row(version, row.owner));
                        let after = Rest::of(&doc, row.owner);
                        before.put_back(&mut doc, put);
                        after.put_back(&mut doc, put);
                        let what = format!("{version:?} {reading:?} {}, {way}, then {undo}", row.what);
                        wrong.extend(wrong_as_new(&what, &Records::of(&write(&doc)), &alone, row));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The same of a line, which has the three numbers beside its values alone.
#[test]
fn a_new_line_that_a_redo_puts_back_has_no_number_of_the_old_one() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
        line.common.color = COLOR;
        let (file, handle) = with_entity(version, EntityType::Line(line.clone()));
        let file = stating(&file, handle);
        line.common.handle = Handle::new(handle);
        for reading in READINGS {
            for (way, replace) in REPLACEMENTS {
                for (undo, put) in UNDOS {
                    let mut doc = read(&file, reading);
                    let before = Rest::of(&doc, handle);
                    replace(&mut doc, EntityType::Line(line.clone()));
                    let after = Rest::of(&doc, handle);
                    before.put_back(&mut doc, put);
                    after.put_back(&mut doc, put);
                    let states = numbers_of(&Records::of(&write(&doc)), handle);
                    if states != OF_A_NEW_ONE {
                        wrong.push(format!("{version:?} {reading:?}, {way}, then {undo}: the new line states {states:X?}"));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// After the undo alone the old row is the one that was read. Edited then, it
/// keeps what its records state, as if nothing had been in its place.
#[test]
fn an_old_row_that_an_undo_puts_back_keeps_its_values_when_it_is_edited() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            for row in &SEQUENCES {
                for (way, replace) in REPLACEMENTS {
                    for (undo, put) in UNDOS {
                        let saved = Saved::after(&file, &before, reading, |doc| {
                            let old = Rest::of(doc, row.owner);
                            replace(doc, new_row(version, row.owner));
                            old.put_back(doc, put);
                            drop(old);
                            edit(doc, row.owner, move_a_part);
                        });
                        let what = format!("{version:?} {reading:?} {}, {way}, then {undo}", row.what);
                        wrong.extend(saved.wrong_row(&what, row.owner, None));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The old row out for an undo, `new` in under its number, the new one out
/// again and the old one back.
fn out_and_back(doc: &mut CadDocument, owner: u64, new: EntityType) {
    let blocks = doc.block_records.clone();
    let old = doc.remove_entity_arc(Handle::new(owner)).expect("take the old one out");
    doc.add_entity(new).expect("add the new one");
    doc.remove_entity_arc(Handle::new(owner)).expect("take the new one out");
    assert_eq!(doc.restore_entity_arc(old), Some(Handle::new(owner)));
    doc.block_records = blocks;
}

/// Nobody changed the old row, and nothing is in its place any more. Its
/// records go back by their bytes, the marks for the data store with them.
#[test]
fn an_old_row_that_comes_back_after_a_new_one_goes_back_as_stored() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            for row in &SEQUENCES {
                let mut doc = read(&file, reading);
                out_and_back(&mut doc, row.owner, new_row(version, row.owner));
                let written = Records::of(&write(&doc));
                let other: Vec<u64> =
                    row.records().filter(|record| written.bytes(*record) != before.bytes(*record)).collect();
                if !other.is_empty() {
                    wrong.push(format!("{version:?} {reading:?} {}: other bytes in {other:X?}", row.what));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The same in a drawing read without its stored bytes: the corners and end
/// markers have their own colour, scale and weight, and every part its mark,
/// as in a save of the drawing that nobody touched.
#[test]
fn an_old_row_that_comes_back_has_its_own_values_without_stored_bytes() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        for reading in READINGS {
            let untouched = Records::of(&write(&read_without_bytes(&file, reading)));
            for row in &SEQUENCES {
                let mut doc = read_without_bytes(&file, reading);
                out_and_back(&mut doc, row.owner, new_row(version, row.owner));
                let written = Records::of(&write(&doc));
                for record in row.records() {
                    // The link to an object that is missing is let go when
                    // something new comes under the number, as it always was.
                    let [has, wanted] = [&written, &untouched].map(|records| {
                        let mut common = Record::of(records, record).common;
                        common.reactors.retain(|reactor| *reactor != NOBODY);
                        common
                    });
                    let other = has.other_than(&wanted);
                    wrong.extend(other.iter().map(|other| {
                        format!("{version:?} {reading:?} {}: {record:X} states {other}", row.what)
                    }));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// `file`, a drawing of the format AC1015, with the index 3 for the colour of
/// this corner, and with 0.50 mm for its line weight if it is `heavy`. Its
/// record is as long as before, so it is changed where it stands.
fn with_own_values(file: &[u8], corner: u64, heavy: bool) -> Vec<u8> {
    let records = Records::of(file);
    let (common, frame) = records.drawn(corner);
    assert_eq!(common.color, Color::Index(5), "{corner:X}: the polyline's colour");
    let end = usize::try_from(frame.position_in_bits()).unwrap();
    let mut bytes = frame.raw_merged_data();
    // Behind the colour stand the scale 1, two flags for a line type, two for a
    // plot style and the invisibility 0, each two bits long, and the weight.
    let mut set = |at: usize, value: u8| {
        for bit in 0..8 {
            let (byte, mask) = ((at + bit) / 8, 0x80 >> ((at + bit) % 8));
            bytes[byte] = if value << bit & 0x80 == 0 { bytes[byte] & !mask } else { bytes[byte] | mask };
        }
    };
    set(end - 24, 3);
    if heavy {
        set(end - 8, HALF);
    }
    assert_eq!(bits(&bytes, end - 26, 10), 0x103, "{corner:X}: a colour of one byte");
    let old = records.bytes(corner);
    let new = framed(DxfVersion::AC1015, &bytes, 0);
    assert_eq!(new.len(), old.len());
    let at = file.windows(old.len()).position(|bytes| bytes == old).expect("the record is in the file");
    let mut file = file.to_vec();
    file[at..at + new.len()].copy_from_slice(&new);
    let held = Records::of(&file);
    assert!(held.checksum_is_right(corner), "{corner:X}: the checksum");
    assert_eq!(held.common(corner).color, Color::Index(3), "{corner:X}: the source");
    assert_eq!(held.common(corner).line_weight == HALF, heavy, "{corner:X}: the weight in the source");
    file
}

/// A polyline for a drawing of AC1015, with the index 5 for its colour.
fn polyline_of_ac1015(owner: u64) -> EntityType {
    let mut new = new_row(DxfVersion::AC1015, owner);
    new.common_mut().color = Color::Index(5);
    new
}

/// A drawing of AC1015 with a 2D and a 3D polyline, whose corners have a colour
/// of their own, and those of the 3D one a line weight.
fn polylines_of_ac1015() -> Vec<u8> {
    let mut doc = read(&source_without_rows(DxfVersion::AC1015), Reading::Ordinary);
    for owner in [POLYLINE, POLYLINE_3D] {
        doc.add_entity(polyline_of_ac1015(owner)).expect("add");
    }
    let mut file = write(&doc);
    for corner in CORNERS {
        file = with_own_values(&file, corner, false);
    }
    for corner in CORNERS_3D {
        file = with_own_values(&file, corner, true);
    }
    file
}

/// The number that a record states for a weight of 0.50 mm.
const HALF: u8 = 11;

/// In a drawing of AC1015 no record goes back by its bytes. What a corner has
/// of its own is still there when its polyline comes back: the colour, and of
/// the 3D one the line weight.
#[test]
fn a_polyline_of_ac1015_that_comes_back_has_its_corners_own_values() {
    let file = polylines_of_ac1015();
    let mut wrong = Vec::new();
    for reading in READINGS {
        let stated = |doc: &CadDocument, corner: u64| {
            let common = Records::of(&write(doc)).common(corner);
            (common.color, common.line_weight)
        };
        for (owner, corners) in [(POLYLINE, CORNERS), (POLYLINE_3D, CORNERS_3D)] {
            let untouched = read(&file, reading);
            let mut doc = read(&file, reading);
            out_and_back(&mut doc, owner, polyline_of_ac1015(owner));
            for corner in corners {
                let (has, wanted) = (stated(&doc, corner), stated(&untouched, corner));
                assert_eq!(wanted.0, Color::Index(3), "{reading:?}: {corner:X} of a drawing nobody changed");
                let is_heavy = wanted.1 == HALF;
                assert_eq!(is_heavy, owner == POLYLINE_3D, "{reading:?}: {corner:X} of a drawing nobody changed: {wanted:?}");
                if has != wanted {
                    wrong.push(format!("{reading:?} {}: {corner:X} states {has:?} and not {wanted:?}", sequence(owner).what));
                }
            }
        }
    }
    assert_none(&wrong);
}

// ── Of another reading, and of another build ────────────────────────────────

/// An attribute of another reading of the drawing, with the record it was read
/// from, takes the place of one under its number. It has its own values, and
/// none of the old one's three numbers; the attributes beside it keep theirs.
#[test]
fn an_attribute_of_another_reading_has_none_of_the_old_ones_numbers() {
    let take = |doc: &mut CadDocument, at: usize| {
        let mut taken = None;
        edit(doc, REFERENCE, |entity| {
            let EntityType::Insert(reference) = entity else { panic!("a block reference") };
            taken = Some(reference.attributes.remove(at));
        });
        taken.expect("the attribute")
    };
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            for (at, record) in ATTRIBUTES.into_iter().enumerate() {
                let saved = Saved::after(&file, &before, reading, |doc| {
                    let new = take(&mut read(&file, reading), at);
                    assert!(new.common.raw_record.is_some(), "it has its record");
                    assert_eq!(new.common.handle, Handle::new(record));
                    take(doc, at);
                    edit(doc, REFERENCE, |entity| {
                        let EntityType::Insert(reference) = entity else { panic!("a block reference") };
                        reference.attributes.insert(at, new);
                    });
                });
                let what = format!("{version:?} {reading:?}");
                let has = Record::of(&saved.written, record).common;
                // What the fields say: the colour with the nearest index beside it,
                // visible, and the weight that the old number means.
                let (color, line_weight) = match at {
                    0 => (StoredColor::long(0xc240_80c0, 163), 7),
                    1 => (has.color, 29),
                    _ => (StoredColor::index(3), 31),
                };
                let (states, wanted) = ((has.color, has.invisibility, has.line_weight), (color, 0, line_weight));
                if states != wanted {
                    wrong.push(format!("{what}: {record:X} states {states:X?} and not {wanted:X?}"));
                }
                let others: Vec<u64> = ATTRIBUTES.into_iter().filter(|other| *other != record).collect();
                wrong.extend(saved.wrong_numbers(&format!("{what}, beside {record:X}"), &others));
            }
        }
    }
    assert_none(&wrong);
}

/// A second build of no records at all into the document, by the public
/// builder. It lets go of the document's objects, and the caller puts them
/// back. Nobody touched the meshes, and the material that a corner and a face
/// name in a field is in the drawing: they still name it, also where their
/// records are made anew from the fields.
#[test]
fn a_mesh_keeps_the_material_of_a_corner_after_a_second_build() {
    let mut wrong = Vec::new();
    for version in FORMATS.into_iter().filter(|version| *version >= DxfVersion::AC1021) {
        let file = source(version);
        let before = Records::of(&file);
        let mut doc = read(&file, Reading::Ordinary);
        let objects: Vec<(Handle, ObjectType)> =
            doc.objects.iter().map(|(handle, object)| (*handle, object.clone())).collect();
        let nothing = DwgObjectReader::new(Vec::new(), version, Default::default()).expect("no records");
        DwgDocumentBuilder::new(nothing).build(&mut doc);
        let is_left = doc.objects.contains_key(&Handle::new(MATERIAL));
        doc.objects.clear();
        doc.objects.extend(objects);
        let written = Records::of(&write(&doc));
        for owner in [MESH, FACES] {
            for record in unfolded(sequence(owner)) {
                let [has, wanted] = [&written, &before].map(|records| Record::of(records, record).common.material);
                if has != wanted {
                    wrong.push(format!(
                        "{version:?}: {record:X} has the material {has:X?} and not {wanted:X?}; the build left it: {is_left}"
                    ));
                }
            }
        }
    }
    assert_none(&wrong);
}

// ── What a caller made ──────────────────────────────────────────────────────

/// Puts an entity that a caller made in the place of the one with its number.
type Put = fn(&mut CadDocument, EntityType);

/// The entity with the owner of the one in the document, and its number listed
/// where that one's is.
fn in_its_place(doc: &mut CadDocument, mut new: EntityType, restore: fn(&mut CadDocument, Arc<EntityType>)) {
    let blocks = doc.block_records.clone();
    let old = doc.get_entity(new.common().handle).expect("the old one");
    new.common_mut().owner_handle = old.common().owner_handle;
    restore(doc, Arc::new(new));
    doc.block_records = blocks;
}

/// Every way by which an entity comes into a document, or takes a place there.
const WAYS_IN: [(&str, Put); 10] = [
    ("remove_entity, add_entity", |doc, new| {
        doc.remove_entity(new.common().handle).expect("take out");
        doc.add_entity(new).expect("add");
    }),
    ("remove_entities, add_entity", |doc, new| {
        assert_eq!(doc.remove_entities([new.common().handle]).len(), 1);
        doc.add_entity(new).expect("add");
    }),
    ("remove_entity_arc, add_entity", |doc, new| {
        doc.remove_entity_arc(new.common().handle).expect("take out");
        doc.add_entity(new).expect("add");
    }),
    ("remove_entity_arc, add_paper_space_entity", |doc, new| {
        doc.remove_entity_arc(new.common().handle).expect("take out");
        doc.add_paper_space_entity(new).expect("add");
    }),
    ("remove_entity, add_entity_to_layout", |doc, new| {
        doc.remove_entity(new.common().handle).expect("take out");
        let model = doc.header.model_space_block_handle;
        let layout = doc.objects.values().find_map(|object| match object {
            ObjectType::Layout(layout) if layout.block_record == model => Some(layout.name.clone()),
            _ => None,
        });
        doc.add_entity_to_layout(new, &layout.expect("the layout of model space")).expect("add");
    }),
    ("replace_entity_arc", |doc, new| {
        in_its_place(doc, new, |doc, image| {
            doc.replace_entity_arc(image.common().handle, image).expect("replace");
        });
    }),
    ("remove_entity_arc, restore_entity_arc", |doc, new| {
        in_its_place(doc, new, |doc, image| {
            doc.remove_entity_arc(image.common().handle).expect("take out");
            doc.restore_entity_arc(image).expect("put back");
        });
    }),
    ("remove_entity, restore_entity_arc", |doc, new| {
        in_its_place(doc, new, |doc, image| {
            doc.remove_entity(image.common().handle).expect("take out");
            doc.restore_entity_arc(image).expect("put back");
        });
    }),
    ("assigned to what get_entity_mut gives", |doc, new| {
        in_its_place(doc, new, |doc, image| {
            let old = doc.get_entity_mut(image.common().handle).expect("the old one");
            *old = Arc::unwrap_or_clone(image);
        });
    }),
    ("assigned to what entities_mut gives", |doc, new| {
        in_its_place(doc, new, |doc, image| {
            let mut all = doc.entities_mut();
            let old = all.find(|entity| entity.common().handle == image.common().handle).expect("the old one");
            *old = Arc::unwrap_or_clone(image);
        });
    }),
];

/// The common part as a caller makes it who names what he sets and takes the
/// rest by the default. That has to build, and to say that the entity is new.
fn made_by_a_caller(handle: u64, color: Color) -> EntityCommon {
    EntityCommon { handle: Handle::new(handle), color, layer: "0".into(), ..EntityCommon::default() }
}

/// A line that a caller made, under the number of one that was read, with the
/// same colour, shown and with the layer's weight as that one: only a number
/// can be other, and it states none of the old one's, by whichever way it comes.
/// The same where a reading's visitor gives it back for the one it was handed,
/// and where only the common part is assigned.
#[test]
fn a_line_that_a_caller_made_takes_nothing_by_any_way() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
        line.common.color = COLOR;
        let (file, handle) = with_entity(version, EntityType::Line(line));
        let file = stating(&file, handle);
        let made = || {
            let mut line = Line::from_coords(0.0, 0.0, 0.0, 12.0, 0.0, 0.0);
            line.common = made_by_a_caller(handle, COLOR);
            EntityType::Line(line)
        };
        for reading in READINGS {
            let mut hold = |way: &str, doc: &CadDocument| {
                let states = numbers_of(&Records::of(&write(doc)), handle);
                if states != OF_A_NEW_ONE {
                    wrong.push(format!("{version:?} {reading:?}, {way}: the line states {states:X?}"));
                }
            };
            for (way, put) in WAYS_IN {
                let mut doc = read(&file, reading);
                put(&mut doc, made());
                hold(way, &doc);
            }
            let mut doc = read(&file, reading);
            edit(&mut doc, handle, |entity| {
                let owner = entity.common().owner_handle;
                *entity.common_mut() = made_by_a_caller(handle, COLOR);
                entity.common_mut().owner_handle = owner;
            });
            hold("its common part assigned", &doc);
            let doc = read_visiting(&file, reading, |_, entity| {
                if entity.common().handle != Handle::new(handle) {
                    return Some(entity);
                }
                let mut new = made();
                new.common_mut().owner_handle = entity.common().owner_handle;
                Some(new)
            });
            hold("given back by a visitor", &doc);
        }
    }
    assert_none(&wrong);
}

/// The same of a row with new parts, all under the numbers of an old one: it is
/// as in a drawing that never had the old one.
#[test]
fn a_row_that_a_caller_made_takes_nothing_by_any_way() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        for row in &SEQUENCES {
            let mut doc = read(&source_without_rows(version), Reading::Ordinary);
            doc.add_entity(new_row(version, row.owner)).expect("add");
            let alone = Records::of(&write(&doc));
            for reading in READINGS {
                for (way, put) in WAYS_IN {
                    let mut doc = read(&file, reading);
                    put(&mut doc, new_row(version, row.owner));
                    let what = format!("{version:?} {reading:?} {}, {way}", row.what);
                    wrong.extend(wrong_as_new(&what, &Records::of(&write(&doc)), &alone, row));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// An attribute and a mesh's corner that a caller made, put in the place of the
/// one with their number in an entity that was read. A corner of a 2D or a 3D
/// polyline is not asked: it has no common part that could say what it is.
#[test]
fn a_part_that_a_caller_made_takes_nothing_in_an_old_entity() {
    let color = Color::Rgb { r: 0x40, g: 0x80, b: 0xc0 };
    let wanted = (StoredColor::long(0xc240_80c0, 163), 0, 29);
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        assert_eq!(numbers_of(&Records::of(&file), ATTRIBUTES[0]).0.word, 0x80fb, "{version:?}: a number beside it");
        for reading in READINGS {
            for (owner, part) in [(REFERENCE, ATTRIBUTES[0]), (MESH, MESH_CORNERS[0])] {
                let mut doc = read(&file, reading);
                edit(&mut doc, owner, |entity| match entity {
                    EntityType::Insert(reference) => {
                        let mut new = AttributeEntity::simple("TAG", "new");
                        new.common = made_by_a_caller(part, color);
                        reference.attributes[0] = new;
                    }
                    EntityType::PolygonMesh(mesh) => {
                        let mut new = PolygonMeshVertex::at(Vector3::new(5.0, 5.0, 0.0));
                        new.common = made_by_a_caller(part, color);
                        mesh.vertices[0] = new;
                    }
                    other => panic!("{other:?}"),
                });
                let states = numbers_of(&Records::of(&write(&doc)), part);
                if states != wanted {
                    wrong.push(format!("{version:?} {reading:?}: the new part {part:X} states {states:X?}"));
                }
            }
        }
    }
    assert_none(&wrong);
}

// ── What a caller built again ───────────────────────────────────────────────

/// The entity built again with every value it has.
type Rebuild = fn(&EntityType) -> EntityType;

/// The common part field by field. Whatever is not named has the default.
fn built_again(of: &EntityCommon) -> EntityCommon {
    let of = of.clone();
    EntityCommon {
        handle: of.handle,
        layer: of.layer,
        layer_handle: of.layer_handle,
        color: of.color,
        line_weight: of.line_weight,
        linetype: of.linetype,
        linetype_handle: of.linetype_handle,
        linetype_scale: of.linetype_scale,
        transparency: of.transparency,
        invisible: of.invisible,
        extended_data: of.extended_data,
        owner_handle: of.owner_handle,
        material_flags: of.material_flags,
        shadow_flags: of.shadow_flags,
        plotstyle_flags: of.plotstyle_flags,
        entity_mode: of.entity_mode,
        extras: of.extras,
        ..EntityCommon::default()
    }
}

/// The entity and each of its parts that has a common part, field by field.
fn field_by_field(entity: &EntityType) -> EntityType {
    let mut new = entity.clone();
    *new.common_mut() = built_again(entity.common());
    let again = |common: &mut EntityCommon| *common = built_again(common);
    match &mut new {
        EntityType::PolygonMesh(mesh) => mesh.vertices.iter_mut().for_each(|corner| again(&mut corner.common)),
        EntityType::PolyfaceMesh(mesh) => {
            mesh.vertices.iter_mut().for_each(|corner| again(&mut corner.common));
            mesh.faces.iter_mut().for_each(|face| again(&mut face.common));
        }
        EntityType::Insert(reference) => reference.attributes.iter_mut().for_each(|part| again(&mut part.common)),
        _ => {}
    }
    new
}

/// Built again field by field, and given the old one's storage data.
fn field_by_field_and_told(entity: &EntityType) -> EntityType {
    let mut new = field_by_field(entity);
    new.preserve_storage_data_from(entity);
    new
}

/// The drawing read, and the entity with this number built again and assigned in
/// place.
fn rebuilt(file: &[u8], reading: Reading, handle: u64, rebuild: Rebuild) -> Records {
    let mut doc = read(file, reading);
    edit(&mut doc, handle, |entity| *entity = rebuild(entity));
    Records::of(&write(&doc))
}

/// What a line states beside its values, what the corners of polylines of
/// AC1015 have of their own, and which records of a row say that they have data
/// in the store: kept if `is_kept` says so, and otherwise as of something new. A
/// record that did not say so in the source does not in either case.
fn check_rebuilt(rebuild: Rebuild, is_kept: bool) {
    let mut wrong = Vec::new();
    let mut hold = |what: String, has: String, wanted: String| {
        if has != wanted {
            wrong.push(format!("{what} states {has} and not {wanted}"));
        }
    };
    for reading in READINGS {
        for version in FORMATS {
            let (file, handle) = file_with_line(version);
            let states = numbers_of(&rebuilt(&file, reading, handle, rebuild), handle);
            let wanted = if is_kept { STATED } else { OF_A_NEW_ONE };
            hold(format!("{version:?} {reading:?}: the line"), format!("{states:X?}"), format!("{wanted:X?}"));
        }
        let file = polylines_of_ac1015();
        for (owner, corners) in [(POLYLINE, CORNERS), (POLYLINE_3D, CORNERS_3D)] {
            let written = rebuilt(&file, reading, owner, rebuild);
            for corner in corners {
                let wanted = Color::Index(if is_kept { 3 } else { 5 });
                let has = written.common(corner).color;
                hold(format!("AC1015 {reading:?}: {corner:X}"), format!("{has:?}"), format!("{wanted:?}"));
            }
        }
        for version in WITH_STORE {
            let file = source(version);
            let before = Records::of(&file);
            for row in &SEQUENCES {
                let written = rebuilt(&file, reading, row.owner, rebuild);
                let is_marked = |record: u64| Record::of(&before, record).common.in_store;
                let marked = row.records().filter(|record| is_marked(*record)).count();
                assert!((1..row.records().count()).contains(&marked), "{version:?} {}: the source", row.what);
                for record in row.records() {
                    let has = Record::of(&written, record).common.in_store;
                    let what = format!("{version:?} {reading:?} {}: for data in the store {record:X}", row.what);
                    hold(what, has.to_string(), (is_kept && is_marked(record)).to_string());
                }
            }
        }
    }
    assert_none(&wrong);
}

/// A drawing with a line that states the numbers above, and its number.
fn file_with_line(version: DxfVersion) -> (Vec<u8>, u64) {
    let mut line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
    line.common.color = COLOR;
    let (file, handle) = with_entity(version, EntityType::Line(line));
    (stating(&file, handle), handle)
}

/// A named limit, shown as it is. A caller builds an entity again field by field
/// and assigns it in the place of the old one. Nothing says that it is the one
/// that was read, so it is new: a line loses the numbers beside its values, 28
/// for its weight among them, a corner of AC1015 its own colour, and from AC1027
/// on a part its mark for the data store. The next test has what a caller does
/// against it.
#[test]
fn limit_an_entity_that_a_caller_built_again_is_new() {
    check_rebuilt(field_by_field, false);
}

/// The same entity after `preserve_storage_data_from` with the old one is the
/// one that was read, with its parts, and keeps all of that.
#[test]
fn an_entity_built_again_with_the_old_ones_storage_data_keeps_what_was_read() {
    check_rebuilt(field_by_field_and_told, true);
}

// ── The serialized form ─────────────────────────────────────────────────────

/// The entity as it comes back from its serialized form, which `act` changes
/// on the way.
#[cfg(feature = "serde")]
fn through_the_form(entity: &EntityType, act: impl FnOnce(&mut serde_json::Value)) -> EntityType {
    let mut form = serde_json::to_value(entity).expect("the serialized form");
    act(&mut form);
    serde_json::from_value(form).expect("the entity from its form")
}

/// `act` on every object in the form that says of which record it is.
#[cfg(feature = "serde")]
fn each_mark(form: &mut serde_json::Value, act: &mut dyn FnMut(&mut serde_json::Map<String, serde_json::Value>)) {
    match form {
        serde_json::Value::Object(fields) => {
            if fields.contains_key("read_as") {
                act(fields);
            }
            fields.values_mut().for_each(|field| each_mark(field, act));
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(|item| each_mark(item, act)),
        _ => {}
    }
}

/// An entity goes out by the library's own form and comes back in the place of
/// the old one, in the same open document: it is the one that was read, without
/// any call that says so.
#[cfg(feature = "serde")]
#[test]
fn an_entity_that_comes_back_by_its_serialized_form_keeps_what_was_read() {
    check_rebuilt(|entity| through_the_form(entity, |_| {}), true);
}

/// The marks of the parts go with their owner: a mesh or a reference that came
/// back by the form and was changed then keeps what the records of its corners,
/// faces and attributes state.
#[cfg(feature = "serde")]
#[test]
fn the_parts_of_an_entity_from_its_serialized_form_keep_what_was_read() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            for row in &SEQUENCES {
                let saved = Saved::after(&file, &before, reading, |doc| {
                    edit(doc, row.owner, |entity| *entity = through_the_form(entity, |_| {}));
                    edit(doc, row.owner, move_a_part);
                });
                wrong.extend(saved.wrong_row(&format!("{version:?} {reading:?} {}", row.what), row.owner, None));
            }
        }
    }
    assert_none(&wrong);
}

/// A form from another reading of the same file, as from another session, and a
/// form that was written before it said of which record it is: both still read,
/// and what they give is new.
#[cfg(feature = "serde")]
#[test]
fn a_form_of_another_reading_or_without_the_mark_gives_a_new_entity() {
    type EditForm = (&'static str, bool, fn(&mut serde_json::Value));
    let forms: [EditForm; 3] = [
        ("of another reading", true, |_| {}),
        ("without the mark", false, |form| {
            each_mark(form, &mut |fields| {
                fields.remove("read_as");
            });
        }),
        ("with an empty mark", false, |form| {
            each_mark(form, &mut |fields| {
                fields.insert("read_as".into(), serde_json::Value::Null);
            });
        }),
    ];
    let mut wrong = Vec::new();
    let mut hold = |what: String, is_right: bool| {
        if !is_right {
            wrong.push(what);
        }
    };
    for (which, is_of_another, act) in forms {
        for reading in READINGS {
            let put = |file: &[u8], handle: u64| {
                let mut doc = read(file, reading);
                let other = read(file, reading);
                let handle = Handle::new(handle);
                let from = if is_of_another { &other } else { &doc };
                let mut marks = 0;
                let new = through_the_form(from.get_entity(handle).expect("the entity"), |form| {
                    each_mark(form, &mut |fields| marks += usize::from(fields["read_as"].is_string()));
                    act(form);
                });
                assert!(marks > 0, "{which}: the form says of which record the entity is");
                edit(&mut doc, handle.value(), |entity| *entity = new);
                Records::of(&write(&doc))
            };
            for version in FORMATS {
                let (file, handle) = file_with_line(version);
                let states = numbers_of(&put(&file, handle), handle);
                hold(format!("{version:?} {reading:?}, {which}: the line states {states:X?}"), states == OF_A_NEW_ONE);
            }
            for version in WITH_STORE {
                let file = source(version);
                for row in &SEQUENCES {
                    let written = put(&file, row.owner);
                    for record in row.records() {
                        let is_marked = Record::of(&written, record).common.in_store;
                        let what = format!("{version:?} {reading:?}, {which}: {record:X} says it has data in the store");
                        hold(what, !is_marked);
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// Each reading has a number of its own, by which a mark is told from one of
/// another drawing that is open beside it.
#[cfg(feature = "serde")]
#[test]
fn no_two_readings_of_one_process_have_the_same_number() {
    let (file, handle) = file_with_line(DxfVersion::AC1032);
    let mut numbers = std::collections::BTreeSet::new();
    for n in 0..200 {
        let doc = read(&file, READINGS[n % 2]);
        let entity = doc.get_entity(Handle::new(handle)).expect("the line");
        through_the_form(entity, |form| {
            each_mark(form, &mut |fields| {
                let mark = fields["read_as"].as_str().expect("the line was read").to_owned();
                assert!(numbers.insert(mark), "reading {n} has the number of an earlier one");
            });
        });
    }
    assert_eq!(numbers.len(), 200);
}

// ── A second file ───────────────────────────────────────────────────────────

/// The first file is read, one of its entities taken out, and a second file is
/// built into the document that has another entity under the same number, with
/// stored values of its own. The first file's image comes back in its place:
/// nothing of the second one's is written for it.
#[test]
fn an_entity_of_a_first_file_takes_nothing_of_a_second_ones() {
    let back = |first: &[u8], second: &[u8], handle: u64| {
        let mut doc = read(first, Reading::Ordinary);
        let image = doc.remove_entity_arc(Handle::new(handle)).expect("the first file has it");
        build_again(&mut doc, second);
        assert!(doc.replace_entity_arc(Handle::new(handle), image).is_some(), "the second file has one");
        Records::of(&write(&doc))
    };
    let mut wrong = Vec::new();
    for version in FORMATS {
        let (second, handle) = file_with_line(version);
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
        line.common.color = COLOR;
        let (first, same) = with_entity(version, EntityType::Line(line));
        assert_eq!(same, handle, "the two lines have one number");
        assert_eq!(numbers_of(&Records::of(&first), handle), OF_A_NEW_ONE, "{version:?}: the first file");
        let states = numbers_of(&back(&first, &second, handle), handle);
        if states != OF_A_NEW_ONE {
            wrong.push(format!("{version:?}: the first file's line states {states:X?}"));
        }

        let second = source(version);
        for row in &SEQUENCES {
            let mut doc = read(&source_without_rows(version), Reading::Ordinary);
            doc.add_entity(new_row(version, row.owner)).expect("add");
            let first = write(&doc);
            let what = format!("{version:?} {}", row.what);
            wrong.extend(wrong_as_new(&what, &back(&first, &second, row.owner), &Records::of(&first), row));
        }
    }
    assert_none(&wrong);
}

/// The height at which the line lies that a visitor changes.
const VISITED: f64 = 15.0;

/// A visitor that changes one line and gives back everything it gets.
fn visit(_: &CadDocument, mut entity: EntityType) -> Option<EntityType> {
    if let EntityType::Line(line) = &mut entity {
        if line.start.y.to_bits() == VISITED.to_bits() {
            line.end.x = 12.0;
        }
    }
    Some(entity)
}

/// The builder alone, by one of its public calls, into a document that has been
/// read. What it builds is held against its records as after a reading, so it
/// has to take note of its entities. A line that a caller changes keeps the
/// numbers beside its values, and so does one that a visitor changed. One that
/// is changed and gets its stored record back by hand is saved as changed. A
/// polyline that nobody touched goes back by its bytes with its corners, which
/// a line would do without any note.
fn check_build(is_visited: bool, build: fn(DwgDocumentBuilder, &mut CadDocument)) {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let mut drawing = read(&source(version), Reading::Stored);
        let lines = [0.0, 5.0, VISITED].map(|y| {
            let mut line = Line::from_coords(0.0, y, 0.0, 10.0, y, 0.0);
            line.common.color = COLOR;
            drawing.add_entity(EntityType::Line(line)).expect("add")
        });
        let file = lines.iter().fold(write(&drawing), |file, line| stating(&file, line.value()));
        let before = Records::of(&file);

        let mut doc = read(&source_without_rows(version), Reading::Ordinary);
        build(builder_of(&file), &mut doc);
        let [changed, given_back, visited] = lines;
        let record = doc.get_entity(given_back).expect("the line is built").common().raw_record.clone();
        assert!(record.is_some(), "{version:?}: the line has its record");
        for line in [changed, given_back] {
            edit(&mut doc, line.value(), |entity| {
                let EntityType::Line(line) = entity else { panic!("a line") };
                line.end.x = 12.0;
            });
        }
        edit(&mut doc, given_back.value(), |entity| entity.common_mut().raw_record = record);

        let file = write(&doc);
        let saved = read(&file, Reading::Ordinary);
        let written = Records::of(&file);
        let is_moved = |line: Handle| {
            let Some(EntityType::Line(line)) = saved.get_entity(line) else { panic!("{version:?}: a line is lost") };
            line.end.x == 12.0
        };
        if !is_moved(given_back) {
            wrong.push(format!("{version:?}: the change of the line whose record was given back is not in the file"));
        }
        assert_eq!(is_moved(visited), is_visited, "{version:?}: what the visitor changed is in the file");
        let whose = [("a caller", Some(changed)), ("a visitor", is_visited.then_some(visited))];
        for (who, line) in whose {
            let Some(line) = line else { continue };
            assert!(is_moved(line), "{version:?}: the line that {who} changed is moved");
            let states = numbers_of(&written, line.value());
            if states != STATED {
                wrong.push(format!("{version:?}: the line that {who} changed does not keep its numbers: {states:X?}"));
            }
        }
        for record in sequence(POLYLINE).records() {
            if !written.holds(record) || written.bytes(record) != before.bytes(record) {
                wrong.push(format!("{version:?}: {record:X} of the polyline that nobody touched has other bytes"));
            }
        }
    }
    assert_none(&wrong);
}

#[test]
fn a_build_alone_takes_note_of_its_entities() {
    check_build(false, |builder, doc| {
        builder.build(doc);
    });
}

#[test]
fn a_build_with_stats_takes_note_of_its_entities() {
    check_build(false, |builder, doc| {
        builder.build_with_stats(doc);
    });
}

#[test]
fn a_build_with_a_visitor_takes_note_of_its_entities() {
    check_build(true, |builder, doc| {
        builder.build_with_visitor(doc, &mut visit);
    });
}

#[test]
fn a_build_with_a_visitor_and_stats_takes_note_of_its_entities() {
    check_build(true, |builder, doc| {
        builder.build_with_visitor_stats(doc, &mut visit);
    });
}

/// A named limit, shown as it is. Two files in one document share their
/// numbers: a number that an entity of the first one names is read against what
/// the second one has under it. So it is also with a number that named nothing
/// in the first file: rows that nobody touched name the second file's object.
/// Content of another drawing is brought in by reading that drawing into a
/// document of its own and carrying the entities over.
#[test]
fn limit_a_name_for_nothing_in_a_first_file_names_a_second_ones_object() {
    for version in FORMATS {
        let first = source(version);
        let mut other = read(&source_without_rows(version), Reading::Ordinary);
        put_object(&mut other, "OTHER", NOBODY);
        let second = write(&other);
        let before = Records::of(&first);
        assert!(!before.holds(NOBODY) && Records::of(&second).holds(NOBODY), "{version:?}: the files");
        let mut doc = read(&first, Reading::Ordinary);
        build_again(&mut doc, &second);
        let written = Records::of(&write(&doc));
        assert!(written.holds(NOBODY), "{version:?}: the second file's object is in the drawing");
        let [has, had] = [&written, &before].map(|records| {
            let rows = SEQUENCES.iter().flat_map(|row| row.records());
            rows.filter(|record| Record::of(records, *record).common.names("reactor", NOBODY)).collect::<Vec<u64>>()
        });
        assert!(!had.is_empty(), "{version:?}: the first file names it");
        assert_eq!(has, had, "{version:?}: the records that name the second file's object");
    }
}

/// A named limit, shown as it is. Once a second file is built into a document,
/// nothing counts any more of what was kept of the first. Its entities are
/// written as new, also those that nobody touched: a line without the numbers
/// beside its values, a corner in its polyline's colour and layer and without
/// a material and a mark for the data store. A stage that joins drawings by the
/// builder takes it up.
#[test]
fn limit_a_second_file_ends_what_was_kept_of_the_first() {
    for version in FORMATS {
        let (first, handle) = file_with_line(version);
        let mut doc = read(&first, Reading::Ordinary);
        build_again(&mut doc, &source_without_rows(version));
        assert_eq!(numbers_of(&Records::of(&write(&doc)), handle), OF_A_NEW_ONE, "{version:?}: the line");

        let first = source(version);
        let before = Records::of(&first);
        let mut doc = read(&first, Reading::Ordinary);
        build_again(&mut doc, &source_without_rows(version));
        let written = Records::of(&write(&doc));
        for (owner, corners) in [(POLYLINE, CORNERS), (POLYLINE_3D, CORNERS_3D)] {
            let of_owner = Record::of(&written, owner).common;
            assert_eq!(of_owner.color, StoredColor::long(0xc211_2233, 158), "{version:?}: the colour of {owner:X}");
            for corner in corners {
                let [has, had] = [&written, &before].map(|records| Record::of(records, corner).common);
                let what = format!("{version:?}: {corner:X}, which stated {had:X?}");
                assert_eq!((has.color, has.material, has.in_store), (of_owner.color, (0, 0), false), "{what}");
                assert_eq!((has.transparency, has.invisibility), (None, 0), "{what}");
                if owner == POLYLINE {
                    // A 3D corner has its layer in a field.
                    assert_eq!(has.layer, of_owner.layer, "{what}");
                }
            }
        }
    }
}

/// A named limit, shown as it is. A second file is never read into a working
/// document: content of another drawing comes in through a document of its own
/// and is carried over entity by entity. Here a line of the first file says that
/// it has data in the store and is taken out for an undo. The second file has a
/// line under the same number that says it has none. Once that line is changed,
/// it is written as having data there: the first one's mark stands on it, and
/// not the first one's line, since the change is in the file.
#[test]
fn limit_a_second_files_line_gets_the_mark_of_a_first_ones() {
    for version in WITH_STORE {
        let (second, handle) = file_with_line(version);
        let mut record = Record::of(&Records::of(&second), handle);
        assert!(!record.common.in_store, "{version:?}: the second file's line has no data in the store");
        record.common.in_store = true;
        let first = with_records(&second, &[(handle, record.encoded())]);
        let is_marked = |file: &[u8]| Record::of(&Records::of(file), handle).common.in_store;
        assert!(is_marked(&first), "{version:?}: the first file's line has the mark");

        let mut doc = read(&first, Reading::Ordinary);
        doc.remove_entity_arc(Handle::new(handle)).expect("the first file's line");
        build_again(&mut doc, &second);
        edit(&mut doc, handle, |entity| {
            let EntityType::Line(line) = entity else { panic!("the second file's line") };
            line.end.x += 1.0;
        });
        let saved = write(&doc);
        assert!(is_marked(&saved), "{version:?}: the second file's line has the first one's mark");
        assert_eq!(end_in(&saved, handle), Vector3::new(11.0, 0.0, 0.0), "{version:?}: the line as it was changed");
    }
}

// ── A part in another's place ───────────────────────────────────────────────

/// A named limit, shown as it is. A part is not carried by hand from one entity
/// to another: one that is to stand on another entity is made anew there. Here
/// a face with the mark goes by hand from one mesh to another, the other one is
/// removed for good, and an undo puts the first back as it was read. The face
/// is in it again, and is written without its mark for the data store.
#[test]
fn limit_a_face_loses_its_mark_when_a_mesh_that_had_it_for_a_while_is_removed() {
    let marked = FACES_PARTS[5];
    let shift = |handle: &mut Handle| *handle = Handle::new(handle.value() + 0x2_0000);
    let mut wrong = Vec::new();
    for version in WITH_STORE {
        // The drawing with a second mesh, which is in the file as well.
        let mut second = new_row(version, FACES);
        shift(&mut second.common_mut().handle);
        let EntityType::PolyfaceMesh(mesh) = &mut second else { panic!("a polyface mesh") };
        mesh.vertices.iter_mut().for_each(|corner| shift(&mut corner.common.handle));
        mesh.faces.iter_mut().for_each(|face| shift(&mut face.common.handle));
        mesh.seqend_handle.iter_mut().for_each(shift);
        let other = second.common().handle;
        let mut doc = read(&source(version), Reading::Stored);
        doc.add_entity(second).expect("add");
        let file = write(&doc);
        let before = Records::of(&file);
        assert!(Record::of(&before, marked).common.in_store && before.holds(other.value()), "{version:?}: the source");
        for reading in READINGS {
            for (undo, put) in UNDOS {
                let mut doc = read(&file, reading);
                let old = Rest::of(&doc, FACES);
                let mut moved = None;
                edit(&mut doc, FACES, |entity| {
                    let EntityType::PolyfaceMesh(mesh) = entity else { panic!("a polyface mesh") };
                    let at = mesh.faces.iter().position(|face| face.common.handle == Handle::new(marked));
                    moved = Some(mesh.faces.remove(at.expect("the face is in the mesh")));
                });
                edit(&mut doc, other.value(), |entity| {
                    let EntityType::PolyfaceMesh(mesh) = entity else { panic!("a polyface mesh") };
                    mesh.faces.push(moved.expect("the face"));
                });
                doc.remove_entity(other).expect("the second mesh");
                put(&mut doc, old.entity);
                let written = Records::of(&write(&doc));
                if Record::of(&written, marked).common.in_store {
                    wrong.push(format!("{version:?} {reading:?}, {undo}: the face {marked:X} kept its mark"));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The method alone makes the difference: a line that a caller made from
/// nothing but a number and a colour is new without it, and with it the one
/// that was read. This fails where the method does not say so. In both cases the
/// line in the file is the caller's and not the old one.
#[test]
fn preserve_storage_data_from_says_that_an_entity_is_the_one_read() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
        line.common.color = COLOR;
        let (file, handle) = with_entity(version, EntityType::Line(line));
        let file = stating(&file, handle);
        for reading in READINGS {
            for (is_told, wanted) in [(false, OF_A_NEW_ONE), (true, STATED)] {
                let mut doc = read(&file, reading);
                edit(&mut doc, handle, |entity| {
                    let mut line = Line::from_coords(0.0, 0.0, 0.0, 12.0, 0.0, 0.0);
                    line.common = made_by_a_caller(handle, COLOR);
                    line.common.owner_handle = entity.common().owner_handle;
                    let mut new = EntityType::Line(line);
                    if is_told {
                        new.preserve_storage_data_from(entity);
                    }
                    *entity = new;
                });
                let saved = write(&doc);
                let states = numbers_of(&Records::of(&saved), handle);
                if states != wanted {
                    wrong.push(format!("{version:?} {reading:?}, told {is_told}: the line states {states:X?}"));
                }
                let end = end_in(&saved, handle);
                if end != Vector3::new(12.0, 0.0, 0.0) {
                    wrong.push(format!("{version:?} {reading:?}, told {is_told}: the line ends at {end:?}"));
                }
            }
        }
    }
    assert_none(&wrong);
}

// ── Classes ─────────────────────────────────────────────────────────────────

/// The two classes of a block reference that names a view. The library writes
/// the first.
const VIEW_CLASSES: [(&str, &str); 2] =
    [("ACDBVIEWREPBLOCKREFERENCE", "AcDbViewRepBlockReference"), ("ACIDBLOCKREFERENCE", "AcIdBlockReference")];

/// The name of the class that a record in the file is of.
fn class_of(file: &[u8], handle: u64) -> String {
    let kind = Records::of(file).kind(handle);
    let doc = read(file, Reading::Ordinary);
    let class = doc.classes.iter().find(|class| class.class_number == kind);
    class.unwrap_or_else(|| panic!("the kind {kind} is no class of the drawing")).dxf_name.clone()
}

/// A drawing that declares both classes, with a block reference that names a
/// view and states the numbers above. The library has no declaration of its own
/// for them, and without one it writes such a reference as a plain one.
fn with_view_reference(version: DxfVersion) -> (Vec<u8>, u64) {
    let mut doc = read(&source_without_rows(version), Reading::Ordinary);
    for (name, class) in VIEW_CLASSES {
        doc.classes.add_or_update(DxfClass::new_entity(name, class));
    }
    let mut reference = Insert::new("Tagged", Vector3::new(3.0, 4.0, 0.0));
    reference.common.color = COLOR;
    reference.view_rep_handle = Some(Handle::new(REACTOR));
    let handle = doc.add_entity(EntityType::Insert(Box::new(reference))).expect("add").value();
    let file = stating(&write(&doc), handle);
    assert_eq!(class_of(&file, handle), VIEW_CLASSES[0].0, "{version:?}: the class that the library writes");
    (file, handle)
}

/// The same drawing where the two declarations have changed their names, so that
/// the reference is of the second class. The library would write it as of the
/// first again, so its record is put in by its bytes.
fn of_the_second_class(file: &[u8], handle: u64) -> Vec<u8> {
    let records = Records::of(file);
    let (_, frame) = records.drawn(handle);
    let mut doc = read(file, Reading::Ordinary);
    let classes: Vec<DxfClass> = doc.classes.iter().cloned().collect();
    doc.classes.clear();
    for mut class in classes {
        if let Some(at) = VIEW_CLASSES.iter().position(|(name, _)| *name == class.dxf_name) {
            let (name, cpp_name) = VIEW_CLASSES[1 - at];
            (class.dxf_name, class.cpp_class_name) = (name.into(), cpp_name.into());
        }
        doc.classes.push_preserving(class);
    }
    let mut unknown = UnknownEntity::new(VIEW_CLASSES[1].0);
    unknown.common.handle = Handle::new(handle);
    unknown.dwg_type_code = records.kind(handle);
    unknown.raw_dwg_data = Some(frame.raw_merged_data());
    unknown.dwg_handle_bits = frame.get_handle_bits();
    unknown.dwg_source_version = Some(doc.version);
    doc.remove_entity(Handle::new(handle)).expect("the reference");
    doc.add_entity(EntityType::Unknown(Box::new(unknown))).expect("add");
    let file = write(&doc);
    assert_eq!(class_of(&file, handle), VIEW_CLASSES[1].0, "{:?}: the class in the source", doc.version);
    file
}

/// A block reference that names a view is of one of two classes, and the
/// library writes the first for both. One that was read as of the second and is
/// moved is the same reference: it is saved in its new place and keeps its
/// numbers.
#[test]
fn a_moved_block_reference_of_the_second_class_keeps_its_numbers() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let (first, handle) = with_view_reference(version);
        let second = of_the_second_class(&first, handle);
        for file in [first, second] {
            let class = class_of(&file, handle);
            assert_eq!(numbers_of(&Records::of(&file), handle), STATED, "{version:?} {class}: the source");
            for reading in READINGS {
                let mut doc = read(&file, reading);
                edit(&mut doc, handle, |entity| {
                    let EntityType::Insert(reference) = entity else { panic!("a block reference") };
                    assert_eq!(reference.view_rep_handle, Some(Handle::new(REACTOR)), "it names the view");
                    reference.insert_point.x += 1.0;
                });
                let written = write(&doc);
                assert_eq!(class_of(&written, handle), VIEW_CLASSES[0].0, "{version:?} {reading:?}: as it is written");
                let saved = read(&written, Reading::Ordinary);
                let Some(EntityType::Insert(reference)) = saved.get_entity(Handle::new(handle)) else {
                    panic!("a block reference")
                };
                let place = reference.insert_point;
                if place != Vector3::new(4.0, 4.0, 0.0) {
                    wrong.push(format!("{version:?} {reading:?}, read as {class}: it was moved and stands at {place:?}"));
                }
                let states = numbers_of(&Records::of(&written), handle);
                if states != STATED {
                    wrong.push(format!("{version:?} {reading:?}, read as {class}: it states {states:X?}"));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// A light, and in its place a wipeout that a caller gave the whole common part
/// of the light. So it says that it is what was read, and it has the number of a
/// class as well: only that it is another class stands between them, and it
/// takes nothing. This fails where every class counts as the same kind.
#[test]
fn a_record_of_another_class_takes_no_numbers() {
    let mut wrong = Vec::new();
    for version in FORMATS.into_iter().filter(|version| *version >= DxfVersion::AC1021) {
        let mut light = Light::new();
        light.common.color = COLOR;
        let (file, handle) = with_entity(version, EntityType::Light(Box::new(light)));
        let file = stating(&file, handle);
        let before = Records::of(&file).kind(handle);
        for reading in READINGS {
            let mut doc = read(&file, reading);
            let mut wipeout = Wipeout::new();
            wipeout.common = doc.get_entity(Handle::new(handle)).expect("the light").common().clone();
            let image = Arc::new(EntityType::Wipeout(Box::new(wipeout)));
            assert!(doc.replace_entity_arc(Handle::new(handle), image).is_some());
            let written = Records::of(&write(&doc));
            let now = written.kind(handle);
            assert!(before >= 500 && now >= 500 && before != now, "{version:?}: the classes {before} and {now}");
            // Read as stored, the form of a line weight goes with the record's
            // number: 28 there and 29 else, and both say "by the layer".
            let (color, invisibility, new_weight) = OF_A_NEW_ONE;
            let line_weight = if reading == Reading::Stored { 28 } else { new_weight };
            let states = numbers_of(&written, handle);
            if states != (color, invisibility, line_weight) {
                wrong.push(format!("{version:?} {reading:?}: the wipeout states {states:X?}"));
            }
        }
    }
    assert_none(&wrong);
}

/// A viewport of another reading, which has the record it was read from, in the
/// place of the one here. It is in model space: of one in paper space the
/// reading takes the record away, and an image of it cannot be told.
#[test]
fn a_viewport_of_another_reading_takes_no_numbers() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let mut viewport = Viewport::new();
        viewport.common.color = COLOR;
        let (file, handle) = with_entity(version, EntityType::Viewport(Box::new(viewport)));
        let file = stating(&file, handle);
        for reading in READINGS {
            let mut doc = read(&file, reading);
            let image = read(&file, reading).get_entity_arc(Handle::new(handle)).expect("the other drawing has it");
            assert!(image.common().raw_record.is_some(), "{version:?} {reading:?}: it has its record");
            assert!(doc.replace_entity_arc(Handle::new(handle), image).is_some());
            let states = numbers_of(&Records::of(&write(&doc)), handle);
            if states != OF_A_NEW_ONE {
                wrong.push(format!("{version:?} {reading:?}: the viewport states {states:X?}"));
            }
        }
    }
    assert_none(&wrong);
}
