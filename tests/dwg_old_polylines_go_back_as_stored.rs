//! An old-style polyline, its corners and its end marker are written back as
//! the file had them while nobody has changed them, and as the drawing now
//! says once somebody has.
//!
//! The library folds such a row of records into one entity. The records state
//! more than the entity has a place for: a line weight and a colour of a
//! corner, an end marker's line type, the higher bits of an invisibility. A
//! save that makes them anew loses that, in a drawing nobody changed as well.
//! A save that copies them can lose more: an old corner over a new one. So
//! there are two kinds of test here.
//!
//! - **Unchanged:** each record of the row has the bytes it had. These fail
//!   where a save makes the records anew.
//! - **Changed:** what is changed is in the file, and each record of the row
//!   has the data of its own that a save gives it which knows no stored
//!   record: the same drawing read without them, changed the same way. The
//!   values that every drawn record has are the source's, but for what is
//!   changed, what follows the owner and what is gone (`Saved::wrong_row`).
//!   These fail where a save copies one record too many, and where one that is
//!   made anew loses a value. In the source every record of a row differs
//!   from the one the library makes, so each copied one shows
//!   (`control_every_record_of_the_source_is_another_when_it_is_made_anew`).
//!
//! Each is held in each format from AC1018 on and in both ways of reading.
//! The same holds for the corners and faces of the two kinds of mesh and for a
//! block reference with its attributes.

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/old_sequences.rs"]
mod old_sequences;

use acadrust::entities::{
    polyline3d, AttributeEntity, EntityCommon, HorizontalAlignment, Insert, Line, MTextFlag, PolyfaceMesh,
    PolyfaceSmoothType,
    PolyfaceVertexFlags, PolygonMeshEntity, PolygonMeshFlags, Polyline2D, Polyline3D, SmoothSurfaceType,
    SubentityData, SurfaceSmoothType, Vertex2D, Vertex3DPolyline, VertexFlags, VerticalAlignment,
};
use acadrust::io::dwg::dwg_stream_readers::object_reader::common::{
    is_entity_type, OBJ_LINE, OBJ_SEQEND, OBJ_VERTEX_2D, OBJ_VERTEX_3D,
};
use acadrust::objects::{Dictionary, ObjectType, XRecord};
use acadrust::tables::Layer;
use acadrust::types::{Color, LineWeight, Transparency, Vector3};
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};
use dwg_records::{
    assert_none, named_in, read, read_visiting, read_without_bytes, section, try_read, write, Reading, Records,
    FORMATS, READINGS,
};
use old_sequences::record_bits::{bytes_without_index, Record, StoredColor};
use old_sequences::*;
use std::collections::BTreeMap;
use std::sync::Arc;

const AC1015_DATA: &[u8] = include_bytes!("fixtures/subentity-data/subentities-AC1015.dwg");
const AC1032_DATA: &[u8] = include_bytes!("fixtures/subentity-data/subentities-AC1032.dwg");
const ANONYMOUS_NAMES: &[u8] = include_bytes!("anonymous-names.dwg");
const MODEL: &str = "*Model_Space";

/// The rows of a file by their owners: the owner's record and those that name
/// it as theirs.
fn rows(records: &Records) -> BTreeMap<u64, Vec<u64>> {
    let owns = |kind: i16| (15..=16).contains(&kind) || (29..=30).contains(&kind) || kind == 7;
    let is_part = |kind: i16| kind == 2 || kind == OBJ_SEQEND || (10..=14).contains(&kind);
    let mut rows: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for handle in records.index.keys().copied() {
        let kind = records.kind(handle);
        if owns(kind) {
            rows.entry(handle).or_default().insert(0, handle);
        } else if is_part(kind) {
            rows.entry(records.common(handle).owner_handle).or_default().push(handle);
        }
    }
    // A block reference without attributes is one record and no row.
    rows.retain(|_, row| row.len() > 1);
    rows
}

/// What of the row at `owner` is otherwise in a drawing `written` after a
/// change than it is to be, with the source and the save that knows no stored
/// record.
fn wrong_row(what: &str, owner: u64, files: [&[u8]; 3], gone: Option<Gone>) -> Vec<String> {
    let [before, without, written] = files.map(Records::of);
    Saved { before: &before, anew: without, written }.wrong_row(what, owner, gone)
}

/// The same of a row that nobody changed, some of whose parts the save gave
/// other numbers (`Saved::wrong_renumbered_row`).
fn wrong_renumbered_row(what: &str, owner: u64, files: [&[u8]; 3]) -> Vec<String> {
    let [before, without, written] = files.map(Records::of);
    Saved { before: &before, anew: without, written }.wrong_renumbered_row(what, owner)
}

/// What of the row at `owner` is other in one file than in another.
fn other_records(what: &str, owner: u64, wanted: &Records, written: &Records) -> Vec<String> {
    let is_other = |record: u64| wanted.bytes(record) != written.bytes(record);
    records_where(is_other, what, owner, wanted, written)
}

/// What of the row at `owner` is other than in `anew`, a save that knows no
/// stored bytes, where the row was read and is made anew by no act of a caller
/// on it. Nobody chose its colours: each record states 0 beside a true one,
/// where `anew` has the nearest index. No other bit differs.
fn other_than_anew(what: &str, owner: u64, anew: &Records, written: &Records) -> Vec<String> {
    let is_other = |record: u64| {
        let (has, index) = bytes_without_index(written, record);
        index != 0 || has != bytes_without_index(anew, record).0
    };
    records_where(is_other, what, owner, anew, written)
}

/// The records of the row at `owner` of which `is_other` holds, or that the row
/// is not of the same records in both files.
fn records_where(
    is_other: impl Fn(u64) -> bool,
    what: &str,
    owner: u64,
    wanted: &Records,
    written: &Records,
) -> Vec<String> {
    let (all, none) = (rows(written), Vec::new());
    let row = |rows: &BTreeMap<u64, Vec<u64>>| rows.get(&owner).unwrap_or(&none).clone();
    let (want, have) = (row(&rows(wanted)), row(&all));
    if want != have {
        return vec![format!("{what}: the row of {owner:X} has the records {have:X?} and not {want:X?}")];
    }
    let other: Vec<_> = want.iter().filter(|handle| is_other(**handle)).collect();
    if other.is_empty() { Vec::new() } else { vec![format!("{what}: other bytes in {other:X?} of {want:X?}")] }
}

// ── Unchanged ───────────────────────────────────────────────────────────────

/// Every record of the row at `owner` comes back by its bytes.
fn check_unchanged(owner: u64) {
    let mut wrong = Vec::new();
    for version in FORMATS {
        // With two blocks of data of one application in one record.
        let file = source_of(version, false, true);
        let before = Records::of(&file);
        for reading in READINGS {
            let written = Records::of(&write(&read(&file, reading)));
            wrong.extend(other_records(&format!("{version:?} {reading:?}"), owner, &before, &written));
        }
    }
    assert_none(&wrong);
}

#[test]
fn an_untouched_2d_polyline_goes_back_with_its_corners_and_its_end_marker() {
    check_unchanged(POLYLINE);
}

#[test]
fn an_untouched_3d_polyline_goes_back_with_its_corners_and_its_end_marker() {
    check_unchanged(POLYLINE_3D);
}

#[test]
fn an_untouched_polygon_mesh_goes_back_with_its_corners_and_its_end_marker() {
    check_unchanged(MESH);
}

#[test]
fn an_untouched_polyface_mesh_goes_back_with_its_corners_its_faces_and_its_end_marker() {
    check_unchanged(FACES);
}

#[test]
fn an_untouched_block_reference_goes_back_with_its_attributes_and_its_end_marker() {
    check_unchanged(REFERENCE);
}

/// The drawings of the repository that hold such rows.
fn check_drawing(file: &[u8], at_least: usize) {
    let before = Records::of(file);
    let rows = rows(&before);
    assert!(rows.len() >= at_least, "{} rows", rows.len());
    let mut wrong = Vec::new();
    for reading in READINGS {
        let written = Records::of(&write(&read(file, reading)));
        for owner in rows.keys() {
            wrong.extend(other_records(&format!("{reading:?}"), *owner, &before, &written));
        }
    }
    assert_none(&wrong);
}

/// AutoCAD wrote this one: an end marker says "the one before me" for its
/// owner and has an empty slot for a plot style.
#[test]
fn an_end_marker_comes_back_by_its_bytes() {
    let before = Records::of(ANONYMOUS_NAMES);
    let markers: Vec<u64> =
        before.index.keys().copied().filter(|handle| before.kind(*handle) == OBJ_SEQEND).collect();
    assert_eq!(markers.len(), 5, "the end markers of the drawing");
    let mut wrong = Vec::new();
    for reading in READINGS {
        let written = Records::of(&write(&read(ANONYMOUS_NAMES, reading)));
        for marker in &markers {
            if written.bytes(*marker) != before.bytes(*marker) {
                wrong.push(format!(
                    "{reading:?} {marker:X}: {:02X?} and not {:02X?}",
                    written.bytes(*marker),
                    before.bytes(*marker)
                ));
            }
        }
    }
    assert_none(&wrong);
}

#[test]
fn the_rows_of_a_drawing_that_autocad_wrote_go_back_as_stored() {
    check_drawing(ANONYMOUS_NAMES, 5);
}

#[test]
fn rows_with_data_reactors_and_dictionaries_go_back_as_stored() {
    check_drawing(AC1032_DATA, 6);
}

/// The other ways to a document that nobody changed.
#[test]
fn a_clone_and_a_visited_reading_give_the_rows_back_as_stored() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            let copy = read(&file, reading).clone();
            let visited = read_visiting(&file, reading, |_, entity| Some(entity));
            for (way, doc) in [("a clone", copy), ("visited", visited)] {
                let written = Records::of(&write(&doc));
                for sequence in &SEQUENCES {
                    let what = format!("{version:?} {reading:?}, {way}, {}", sequence.what);
                    wrong.extend(other_records(&what, sequence.owner, &before, &written));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The question is asked of each row by itself.
#[test]
fn a_change_of_one_row_leaves_the_others_as_stored() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            for changed in &SEQUENCES {
                let mut doc = read(&file, reading);
                let entity = doc.get_entity_mut(Handle::new(changed.owner)).expect("owner");
                entity.common_mut().color = Color::Index(5);
                let written = Records::of(&write(&doc));
                for sequence in SEQUENCES.iter().filter(|other| other.owner != changed.owner) {
                    let what = format!("{version:?} {reading:?}, {} beside a changed {}", sequence.what, changed.what);
                    wrong.extend(other_records(&what, sequence.owner, &before, &written));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// Each entry of the index leads to a record that states its handle, with a
/// right checksum, and the list of classes with its counts is the one of a
/// save that copies no record.
#[test]
fn control_the_index_and_the_list_of_classes_of_a_save_are_sound() {
    let sources = FORMATS.map(source).into_iter().chain([ANONYMOUS_NAMES.to_vec(), AC1032_DATA.to_vec()]);
    let mut wrong = Vec::new();
    for file in sources {
        for reading in READINGS {
            let written = write(&read(&file, reading));
            let records = Records::of(&written);
            for handle in records.index.keys().copied() {
                let stated = records.stated_handle(handle);
                if stated != handle || !records.checksum_is_right(handle) {
                    wrong.push(format!("{:?} {reading:?}: {handle:X} leads to {stated:X}", records.version));
                }
            }
            if file.starts_with(ANONYMOUS_NAMES) || file.starts_with(AC1032_DATA) {
                continue;
            }
            let without = write(&read_without_bytes(&file, reading));
            if section(&written, "AcDb:Classes") != section(&without, "AcDb:Classes") {
                wrong.push(format!("{:?} {reading:?}: another list of classes", records.version));
            }
        }
    }
    assert_none(&wrong);
}

// ── Changed ─────────────────────────────────────────────────────────────────

/// What a caller does to the document.
type Act = Box<dyn Fn(&mut CadDocument)>;
/// What the changed place says, in the document and in the file read again.
type Said = Box<dyn Fn(&CadDocument) -> String>;

struct Case {
    what: String,
    owner: u64,
    /// The first format that has the place.
    from: DxfVersion,
    act: Act,
    /// None for a field that the format has no place for. A row with such a
    /// field changed is still made anew.
    said: Option<Said>,
}

fn entity<T>(doc: &CadDocument, owner: u64, of: impl Fn(&EntityType) -> Option<&T>) -> &T {
    doc.get_entity(Handle::new(owner)).and_then(of).unwrap_or_else(|| panic!("{owner:X} is in the document"))
}

macro_rules! kinds {
    ($($name:ident, $name_mut:ident, $variant:ident, $type:ty, $owner:ident;)*) => {$(
        fn $name(doc: &CadDocument) -> &$type {
            entity(doc, $owner, |entity| match entity { EntityType::$variant(entity) => Some(entity), _ => None })
        }
        fn $name_mut(doc: &mut CadDocument) -> &mut $type {
            match doc.get_entity_mut(Handle::new($owner)) {
                Some(EntityType::$variant(entity)) => entity,
                _ => panic!("{:X} is in the document", $owner),
            }
        }
    )*};
}

kinds! {
    polyline, polyline_mut, Polyline2D, Polyline2D, POLYLINE;
    polyline_3d, polyline_3d_mut, Polyline3D, Polyline3D, POLYLINE_3D;
    mesh, mesh_mut, PolygonMesh, PolygonMeshEntity, MESH;
    faces, faces_mut, PolyfaceMesh, PolyfaceMesh, FACES;
    reference, reference_mut, Insert, Insert, REFERENCE;
}

/// A case with a place of its own: `case!(what, owner, |entity| change, |entity| place)`.
macro_rules! case {
    ($what:expr, $owner:ident, $get:ident, $get_mut:ident, |$e:ident| $change:expr, |$s:ident| $said:expr) => {
        case!($what, $owner, AC1018, $get, $get_mut, |$e| $change, |$s| $said)
    };
    ($what:expr, $owner:ident, $from:ident, $get:ident, $get_mut:ident, |$e:ident| $change:expr, |$s:ident| $said:expr) => {
        Case {
            what: $what.to_string(),
            owner: $owner,
            from: DxfVersion::$from,
            act: Box::new(move |doc| { let $e = $get_mut(doc); $change; }),
            said: Some(Box::new(move |doc| { let $s = $get(doc); format!("{:?}", $said) })),
        }
    };
}

/// A case of a field that the format does not store.
macro_rules! unstored {
    ($what:expr, $owner:ident, $get_mut:ident, |$e:ident| $change:expr) => {
        Case {
            what: $what.to_string(),
            owner: $owner,
            from: DxfVersion::AC1018,
            act: Box::new(move |doc| { let $e = $get_mut(doc); $change; }),
            said: None,
        }
    };
}

/// A number without the sign that a zero can have: the file has it, and a
/// record made anew does not.
fn at(place: Vector3) -> [f64; 3] {
    [place.x + 0.0, place.y + 0.0, place.z + 0.0]
}

/// Each case in each format that has its place and in both ways of reading:
/// the saved file says what the document says, and each record of the row is
/// what a changed one is to be.
fn check_cases(source: impl Fn(DxfVersion) -> Vec<u8>, cases: &[Case]) {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        for reading in READINGS {
            let as_read = read(&file, reading);
            for case in cases.iter().filter(|case| case.from <= version) {
                let what = format!("{version:?} {reading:?}, {}: {}", sequence(case.owner).what, case.what);
                let mut doc = read(&file, reading);
                (case.act)(&mut doc);
                let written = write(&doc);
                if let Some(said) = &case.said {
                    let now = said(&doc);
                    assert_ne!(now, said(&as_read), "{what}: the change changes something");
                    let saved = said(&read(&written, Reading::Ordinary));
                    if saved != now {
                        wrong.push(format!("{what}: the file says {saved}, the drawing {now}"));
                    }
                }
                let mut without = read_without_bytes(&file, reading);
                (case.act)(&mut without);
                wrong.extend(wrong_row(&what, case.owner, [&file, &write(&without), &written], None));
            }
        }
    }
    assert_none(&wrong);
}

fn corner_places(polyline: &Polyline2D) -> Vec<[f64; 3]> {
    polyline.vertices.iter().map(|corner| at(corner.location)).collect()
}

fn corner_places_3d(polyline: &Polyline3D) -> Vec<[f64; 3]> {
    polyline.vertices.iter().map(|corner| at(corner.position)).collect()
}

#[test]
fn a_moved_corner_is_written_where_it_is_now() {
    let moved = Vector3::new(7.5, -2.0, 0.0);
    let mut cases = Vec::new();
    for n in 0..3 {
        cases.push(case!(format!("corner {n}"), POLYLINE, polyline, polyline_mut,
            |e| e.vertices[n].location = moved, |e| corner_places(e)));
        cases.push(case!(format!("corner {n}"), POLYLINE_3D, polyline_3d, polyline_3d_mut,
            |e| e.vertices[n].position = moved, |e| corner_places_3d(e)));
    }
    check_cases(source, &cases);
}

#[test]
fn a_corner_with_another_bulge_or_width_is_written_with_it() {
    check_cases(source, &[
        case!("a bulge taken away", POLYLINE, polyline, polyline_mut, |e| e.vertices[1].bulge = 0.0, |e| e.vertices[1].bulge),
        case!("a bulge given", POLYLINE, polyline, polyline_mut, |e| e.vertices[0].bulge = -0.25, |e| e.vertices[0].bulge),
        case!("a start width", POLYLINE, polyline, polyline_mut, |e| e.vertices[1].start_width = 2.0, |e| e.vertices[1].start_width),
        case!("an end width", POLYLINE, polyline, polyline_mut, |e| e.vertices[0].end_width = 2.0, |e| e.vertices[0].end_width),
    ]);
}

#[test]
fn a_corner_put_in_is_written_at_its_place() {
    let new = Vector3::new(9.0, 9.0, 0.0);
    let mut cases = Vec::new();
    for n in [0, 1, 3] {
        cases.push(case!(format!("before the place {n}"), POLYLINE, polyline, polyline_mut,
            |e| e.vertices.insert(n, Vertex2D::new(new)), |e| corner_places(e)));
        cases.push(case!(format!("before the place {n}"), POLYLINE_3D, polyline_3d, polyline_3d_mut,
            |e| e.vertices.insert(n, Vertex3DPolyline::new(new)), |e| corner_places_3d(e)));
    }
    check_cases(source, &cases);
}

#[test]
fn a_corner_taken_out_is_not_written() {
    let mut cases = Vec::new();
    for n in 0..3 {
        cases.push(case!(format!("corner {n}"), POLYLINE, polyline, polyline_mut,
            |e| e.vertices.remove(n), |e| corner_places(e)));
        cases.push(case!(format!("corner {n}"), POLYLINE_3D, polyline_3d, polyline_3d_mut,
            |e| e.vertices.remove(n), |e| corner_places_3d(e)));
    }
    check_cases(source, &cases);
    // Its record is not in the file under any owner.
    for version in FORMATS {
        for reading in READINGS {
            let mut doc = read(&source(version), reading);
            polyline_mut(&mut doc).vertices.remove(1);
            polyline_3d_mut(&mut doc).vertices.remove(1);
            let written = Records::of(&write(&doc));
            for corner in [CORNERS[1], CORNERS_3D[1]] {
                assert!(!written.holds(corner), "{version:?} {reading:?}: {corner:X} is in the file");
            }
        }
    }
}

/// The corners themselves are as they were read, each with its handle.
#[test]
fn corners_in_another_order_are_written_in_it() {
    let handles = |corners: &[Vertex2D]| corners.iter().map(|corner| corner.handle).collect::<Vec<_>>();
    let handles_3d = |corners: &[Vertex3DPolyline]| corners.iter().map(|corner| corner.handle).collect::<Vec<_>>();
    check_cases(source, &[
        case!("two changed about", POLYLINE, polyline, polyline_mut, |e| e.vertices.swap(0, 2), |e| handles(&e.vertices)),
        case!("moved on by one", POLYLINE, polyline, polyline_mut, |e| e.vertices.rotate_left(1), |e| handles(&e.vertices)),
        case!("two changed about", POLYLINE_3D, polyline_3d, polyline_3d_mut, |e| e.vertices.swap(0, 2), |e| handles_3d(&e.vertices)),
        case!("moved on by one", POLYLINE_3D, polyline_3d, polyline_3d_mut, |e| e.vertices.rotate_left(1), |e| handles_3d(&e.vertices)),
    ]);
}

#[test]
fn a_polyline_that_was_closed_or_opened_is_written_so() {
    for closed in [true, false] {
        check_cases(|version| source_of(version, !closed, false), &[
            case!(format!("closed {closed}"), POLYLINE, polyline, polyline_mut,
                |e| e.flags.set_closed(closed), |e| e.flags.is_closed()),
            case!(format!("closed {closed}"), POLYLINE_3D, polyline_3d, polyline_3d_mut,
                |e| e.flags.closed = closed, |e| e.flags.closed),
        ]);
    }
}

/// The corners and the end marker follow the polyline: no record of the row
/// names what the polyline has left.
#[test]
fn a_polyline_with_another_layer_colour_or_line_type_is_written_with_it() {
    let mut cases = Vec::new();
    for owner in [POLYLINE, POLYLINE_3D] {
        cases.extend(common_cases(owner, None).into_iter()
            .filter(|case| ["layer", "colour", "line type"].contains(&case.what.as_str())));
    }
    assert_eq!(cases.len(), 6);
    check_cases(source, &cases);
}

/// Every way to erase a polyline takes each of its records out of the file.
#[test]
fn an_erased_polyline_leaves_no_record() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        for reading in READINGS {
            for for_good in [true, false] {
                for sequence in &SEQUENCES {
                    let mut doc = read(&file, reading);
                    let owner = Handle::new(sequence.owner);
                    if for_good {
                        doc.remove_entity(owner).expect("erase");
                    } else {
                        // An undo could put it back; the block still lists it.
                        doc.remove_entity_arc(owner).expect("take out");
                    }
                    let written = Records::of(&write(&doc));
                    let left: Vec<_> = sequence.records().filter(|record| written.holds(*record)).collect();
                    if !left.is_empty() {
                        wrong.push(format!("{version:?} {reading:?} {}, for good {for_good}: {left:X?}", sequence.what));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// `act` takes something out of the drawing, or puts something else under its
/// number, that parts of the rows name at that `place` and nobody else. Each
/// record of a row is then what one made anew is to be, and none names it.
fn check_named(what: &str, from: DxfVersion, place: &str, number: u64, act: impl Fn(&mut CadDocument)) {
    check_around(what, from, place, number, true, |doc| {
        act(doc);
        Gone::out(number)
    });
}

/// The same where a record that is made anew can still name it. No stored
/// record goes out.
fn check_made_anew(what: &str, from: DxfVersion, place: &str, number: u64, act: impl Fn(&mut CadDocument)) {
    check_around(what, from, place, number, false, |doc| {
        act(doc);
        Gone::out(number)
    });
}

/// `act` says what became of the number.
fn check_around(what: &str, from: DxfVersion, place: &str, number: u64, is_left: bool, act: impl Fn(&mut CadDocument) -> Gone) {
    let mut wrong = Vec::new();
    for version in FORMATS.into_iter().filter(|version| *version >= from) {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            let mut doc = read(&file, reading);
            let gone = act(&mut doc);
            let mut without = read_without_bytes(&file, reading);
            act(&mut without);
            let saved = Saved { before: &before, anew: Records::of(&write(&without)), written: Records::of(&write(&doc)) };
            for sequence in &SEQUENCES {
                let what = format!("{version:?} {reading:?} {}, {what}", sequence.what);
                let names = |records: &Records, record: u64| {
                    records.holds(record) && named_in(&records.common(record)).contains(&(leak(place), number))
                };
                assert!(sequence.records().any(|record| names(&before, record)), "{what}: a record named it");
                let naming: Vec<_> = sequence.records().filter(|record| names(&saved.written, *record)).collect();
                if is_left && !naming.is_empty() {
                    wrong.push(format!("{what}: {naming:X?} still name {number:X} as {place}"));
                }
                wrong.extend(saved.wrong_row(&what, sequence.owner, Some(gone)));
            }
        }
    }
    assert_none(&wrong);
}

fn leak(place: &str) -> &'static str {
    ["layer", "line type", "reactor", "extension dictionary", "material", "plot style", "book colour",
        "full visual style", "face visual style", "edge visual style"]
        .into_iter().find(|known| *known == place).expect("a place that a record has")
}

fn take_object(doc: &mut CadDocument, number: u64) {
    doc.objects.remove(&Handle::new(number)).expect("the object is in the document");
}

#[test]
fn a_layer_that_only_a_corner_names_is_named_by_none_when_it_is_taken_out() {
    check_named("the layer taken out", DxfVersion::AC1018, "layer", PART_LAYER, |doc| {
        doc.layers.remove(PART_LAYER_NAME).expect("layer");
    });
}

#[test]
fn a_row_that_names_a_line_type_that_is_taken_out_is_made_anew() {
    check_made_anew("the line type taken out", DxfVersion::AC1018, "line type", PART_LINE_TYPE, |doc| {
        doc.line_types.remove(PART_LINE_TYPE_NAME).expect("line type");
    });
}

#[test]
fn a_material_a_style_or_a_book_colour_that_is_taken_out_is_named_by_no_part() {
    for (from, place, number) in [
        (DxfVersion::AC1021, "material", MATERIAL),
        (DxfVersion::AC1018, "book colour", BOOK_COLOR),
        (DxfVersion::AC1024, "full visual style", VISUAL_STYLES[0]),
        (DxfVersion::AC1024, "face visual style", VISUAL_STYLES[1]),
        (DxfVersion::AC1024, "edge visual style", VISUAL_STYLES[2]),
        (DxfVersion::AC1018, "reactor", REACTOR),
    ] {
        check_named(&format!("the {place} taken out"), from, place, number, |doc| take_object(doc, number));
    }
}

/// A dictionary that belongs to one part, taken out.
#[test]
fn a_dictionary_that_is_taken_out_is_named_by_no_part() {
    let owners = [CORNERS[2], CORNERS_3D[2], MESH_CORNERS[2], FACES_PARTS[2], FACES_PARTS[5], ATTRIBUTES[2],
        sequence(POLYLINE_3D).end, sequence(REFERENCE).end];
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        for reading in READINGS {
            let held = read(&file, reading);
            for part in owners {
                let dictionary = dictionary_of(part);
                assert_eq!(Records::of(&file).common(part).xdictionary_handle, Some(dictionary), "{part:X}");
                let is_held = held.objects.contains_key(&Handle::new(dictionary));
                assert!(is_held, "{version:?} {reading:?}: the document has the dictionary of {part:X}");
                let mut doc = read(&file, reading);
                take_object(&mut doc, dictionary);
                let mut without = read_without_bytes(&file, reading);
                take_object(&mut without, dictionary);
                let (written, without) = (write(&doc), write(&without));
                let what = format!("{version:?} {reading:?}, the dictionary of {part:X}");
                if Records::of(&written).common(part).xdictionary_handle == Some(dictionary) {
                    wrong.push(format!("{what} is still named"));
                }
                let owner = Records::of(&file).common(part).owner_handle;
                wrong.extend(wrong_row(&what, owner, [&file, &without, &written], Some(Gone::out(dictionary))));
            }
        }
    }
    assert_none(&wrong);
}

/// A number that named nothing in the file is given to something new. The
/// stored bytes would now name that.
#[test]
fn a_row_that_names_a_missing_number_is_made_anew_when_something_gets_it() {
    let root = |doc: &CadDocument| doc.header.named_objects_dict_handle;
    let enter = |doc: &mut CadDocument, name: &str, number: u64, object: ObjectType| {
        let root = root(doc);
        let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&root) else { panic!("root") };
        entries.add_entry(name, Handle::new(number));
        doc.objects.insert(Handle::new(number), object);
    };
    check_made_anew("the missing reactor's number given away", DxfVersion::AC1018, "reactor", NOBODY, |doc| {
        let mut record = XRecord::named("NEW");
        (record.handle, record.owner) = (Handle::new(NOBODY), root(doc));
        enter(doc, "NEW", NOBODY, ObjectType::XRecord(record));
    });
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        for reading in READINGS {
            let give = |doc: &mut CadDocument| {
                let mut dictionary = Dictionary::new();
                (dictionary.handle, dictionary.owner) = (Handle::new(NO_DICTIONARY), root(doc));
                enter(doc, "NEW", NO_DICTIONARY, ObjectType::Dictionary(dictionary));
            };
            let mut doc = read(&file, reading);
            give(&mut doc);
            let mut without = read_without_bytes(&file, reading);
            give(&mut without);
            let (written, without) = (write(&doc), write(&without));
            for sequence in &SEQUENCES {
                let what = format!("{version:?} {reading:?} {}, the missing dictionary's number", sequence.what);
                let files = [&file[..], &without, &written];
                wrong.extend(wrong_row(&what, sequence.owner, files, Some(Gone::out(NO_DICTIONARY))));
            }
        }
    }
    assert_none(&wrong);
}

/// A repair gives an object another handle where a layer has the same. The
/// number in the stored bytes then leads to the layer. A part with a field for
/// it names the object by its new number, any other names nothing.
#[test]
fn a_row_that_names_an_object_that_a_repair_renumbered_is_made_anew() {
    for (from, place, number) in [
        (DxfVersion::AC1021, "material", MATERIAL),
        (DxfVersion::AC1018, "book colour", BOOK_COLOR),
        (DxfVersion::AC1018, "plot style", PLOT_STYLE),
        (DxfVersion::AC1024, "full visual style", VISUAL_STYLES[0]),
        (DxfVersion::AC1024, "face visual style", VISUAL_STYLES[1]),
        (DxfVersion::AC1024, "edge visual style", VISUAL_STYLES[2]),
    ] {
        check_around(&format!("the {place} renumbered"), from, place, number, true, |doc| {
            Gone::moved(number, renumbered(doc, number))
        });
    }
}

// ── A corner's number taken by another record ───────────────────────────────

/// `take` adds a record under the number of a part. That record is in the file
/// under the number, the row keeps all its parts, and none of them is an old
/// record under a number that is no longer its own. Nobody changed the row, so
/// a part that got another number states 0 beside its colour.
fn check_taken_number(what: &str, kind: Option<i16>, take: impl Fn(&mut CadDocument, Handle)) {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        for reading in READINGS {
            for part in [CORNERS[0], CORNERS[1], sequence(POLYLINE).end, CORNERS_3D[0], sequence(POLYLINE_3D).end] {
                let owner = Records::of(&file).common(part).owner_handle;
                let what = format!("{version:?} {reading:?}, {what} takes {part:X}");
                let mut doc = read(&file, reading);
                let counts = (polyline(&doc).vertices.len(), polyline_3d(&doc).vertices.len());
                take(&mut doc, Handle::new(part));
                let mut without = read_without_bytes(&file, reading);
                take(&mut without, Handle::new(part));
                let written = write(&doc);
                let records = Records::of(&written);
                let held = records.kind(part);
                if kind.map_or(is_entity_type(held), |kind| kind != held) {
                    wrong.push(format!("{what}: the index leads to a record of the kind {held}"));
                }
                let saved = read(&written, Reading::Ordinary);
                if (polyline(&saved).vertices.len(), polyline_3d(&saved).vertices.len()) != counts {
                    wrong.push(format!("{what}: a corner is lost"));
                }
                if (corner_places(polyline(&saved)), corner_places_3d(polyline_3d(&saved)))
                    != (corner_places(polyline(&doc)), corner_places_3d(polyline_3d(&doc)))
                {
                    wrong.push(format!("{what}: a corner is elsewhere"));
                }
                wrong.extend(wrong_renumbered_row(&what, owner, [&file, &write(&without), &written]));
            }
        }
    }
    assert_none(&wrong);
}

#[test]
fn a_line_that_takes_a_corners_number_is_written_under_it() {
    check_taken_number("a line", Some(OBJ_LINE), |doc, number| {
        let mut line = Line::from_coords(1.0, 2.0, 0.0, 3.0, 4.0, 0.0);
        line.common.handle = number;
        assert_eq!(doc.add_entity(EntityType::Line(line)).expect("add"), number);
    });
}

#[test]
fn a_layer_that_takes_a_corners_number_is_written_under_it() {
    check_taken_number("a layer", None, |doc, number| {
        let mut layer = Layer::new("New");
        layer.handle = number;
        doc.layers.add(layer).unwrap();
    });
}

#[test]
fn an_object_that_takes_a_corners_number_is_written_under_it() {
    check_taken_number("an object", None, |doc, number| {
        let root = doc.header.named_objects_dict_handle;
        let mut record = XRecord::named("NEW");
        (record.handle, record.owner) = (number, root);
        let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&root) else { panic!("root") };
        entries.add_entry("NEW", number);
        doc.objects.insert(number, ObjectType::XRecord(record));
    });
}

/// A corner of one polyline is taken out, and a new one of another gets its
/// number. The old record had another owner.
#[test]
fn another_polylines_corner_that_takes_a_corners_number_is_written_as_the_new_one() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            let act = |doc: &mut CadDocument| {
                polyline_mut(doc).vertices.remove(0);
                let mut other = Polyline2D::new();
                for n in 0..2 {
                    other.add_vertex(Vertex2D::new(Vector3::new(20.0 + f64::from(n), 5.0, 0.0)));
                }
                other.vertices[0].handle = Handle::new(CORNERS[0]);
                doc.add_entity(EntityType::Polyline2D(Box::new(other))).expect("add")
            };
            let (mut doc, mut without) = (read(&file, reading), read_without_bytes(&file, reading));
            let new = act(&mut doc).value();
            assert_eq!(act(&mut without).value(), new);
            let (written, without) = (Records::of(&write(&doc)), Records::of(&write(&without)));
            let what = format!("{version:?} {reading:?}");
            let holder = written.common(CORNERS[0]).owner_handle;
            if (written.kind(CORNERS[0]), holder) != (OBJ_VERTEX_2D, new) {
                wrong.push(format!("{what}: {:X} belongs to {holder:X} and not to {new:X}", CORNERS[0]));
            }
            let saved = Saved { before: &before, anew: without, written };
            for owner in [POLYLINE, new] {
                wrong.extend(saved.wrong_row(&what, owner, None));
            }
        }
    }
    assert_none(&wrong);
}

/// The index nearest to each of the two true colours that the records of the
/// source state.
fn nearest(color: StoredColor) -> u16 {
    match color.long {
        Some(0xc211_2233) => 158,
        Some(0xc240_80c0) => 163,
        other => panic!("{other:X?} is no true colour of the source"),
    }
}

/// A copy that keeps the numbers of the parts stands before its original, so
/// it claims them. No number is in the file twice, both have all their parts,
/// and no old record or value stands under the copy. The copy is new, and it and
/// its parts state the nearest index beside a true colour. Nobody changed the
/// original: its parts, which the save gives other numbers, state 0.
#[test]
fn a_copy_before_its_original_gets_no_stored_record() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        for reading in READINGS {
            for sequence in &SEQUENCES {
                let act = |doc: &mut CadDocument| {
                    let original = doc.remove_entity_arc(Handle::new(sequence.owner)).expect("take out");
                    let mut copy = (*original).clone();
                    let new = doc.allocate_handle();
                    copy.common_mut().handle = new;
                    copy.common_mut().xdictionary_handle = None;
                    assert_eq!(doc.restore_entity_arc(Arc::new(copy)), Some(new));
                    assert_eq!(doc.restore_entity_arc(original), Some(Handle::new(sequence.owner)));
                    doc.block_records.get_mut(MODEL).expect("model space").entity_handles.insert(0, new);
                    new.value()
                };
                let (mut doc, mut without) = (read(&file, reading), read_without_bytes(&file, reading));
                let copy = act(&mut doc);
                assert_eq!(act(&mut without), copy);
                let (written, without) = (write(&doc), write(&without));
                let what = format!("{version:?} {reading:?} {}", sequence.what);
                let records = Records::of(&written);
                let rows = rows(&records);
                for record in rows.get(&copy).into_iter().flatten() {
                    let color = Record::of(&records, *record).common.color;
                    let index = color.word & 0x1fff;
                    if color.long.is_some() && index != nearest(color) {
                        wrong.push(format!("{what}: {record:X} of the copy has {index} beside its colour"));
                    }
                }
                for owner in [copy, sequence.owner] {
                    let count = rows.get(&owner).map_or(0, Vec::len);
                    if count != sequence.records().count() {
                        wrong.push(format!("{what}: {owner:X} has {count} records"));
                    }
                    wrong.extend(if owner == copy {
                        wrong_row(&what, owner, [&file, &without, &written], None)
                    } else {
                        wrong_renumbered_row(&what, owner, [&file, &without, &written])
                    });
                }
            }
        }
    }
    assert_none(&wrong);
}

// ── One change of each value a caller can reach ─────────────────────────────

fn data() -> ExtendedDataRecord {
    let mut record = ExtendedDataRecord::new(OTHER_APPLICATION);
    record.add_value(XDataValue::Integer16(42));
    record
}

/// Which part's common data a case is about: the owner's own without one.
type Part = Option<usize>;

fn commons_of(entity: &EntityType, part: Part) -> &EntityCommon {
    let Some(n) = part else { return entity.common() };
    match entity {
        EntityType::PolygonMesh(mesh) => &mesh.vertices[n].common,
        EntityType::PolyfaceMesh(faces) if n < faces.vertices.len() => &faces.vertices[n].common,
        EntityType::PolyfaceMesh(faces) => &faces.faces[n - faces.vertices.len()].common,
        EntityType::Insert(reference) => &reference.attributes[n].common,
        other => panic!("the parts of {other:?} have no common data"),
    }
}

fn commons_of_mut(entity: &mut EntityType, part: Part) -> &mut EntityCommon {
    let Some(n) = part else { return entity.common_mut() };
    match entity {
        EntityType::PolygonMesh(mesh) => &mut mesh.vertices[n].common,
        EntityType::PolyfaceMesh(faces) => {
            let corners = faces.vertices.len();
            if n < corners { &mut faces.vertices[n].common } else { &mut faces.faces[n - corners].common }
        }
        EntityType::Insert(reference) => &mut reference.attributes[n].common,
        _ => panic!("these parts have no common data"),
    }
}

type Field = (&'static str, DxfVersion, fn(&mut EntityCommon), fn(&EntityCommon) -> String);

/// One change of each value of the common data.
const COMMON: &[Field] = &[
    ("layer", DxfVersion::AC1018, |c| c.layer = OTHER_LAYER.into(), |c| c.layer.clone()),
    ("colour", DxfVersion::AC1018, |c| c.color = Color::Index(5), |c| format!("{:?}", c.color)),
    ("line type", DxfVersion::AC1018, |c| {
        c.linetype = OTHER_LINE_TYPE.into();
        c.linetype_handle = None;
    }, |c| c.linetype.clone()),
    ("line type scale", DxfVersion::AC1018, |c| c.linetype_scale = 3.5, |c| format!("{:?}", c.linetype_scale)),
    ("line weight", DxfVersion::AC1018, |c| c.line_weight = LineWeight::W0_50, |c| format!("{:?}", c.line_weight)),
    ("transparency", DxfVersion::AC1018, |c| c.transparency = Transparency::new(33), |c| format!("{:?}", c.transparency)),
    ("visibility", DxfVersion::AC1018, |c| c.invisible = true, |c| format!("{:?}", c.invisible)),
    ("extended data", DxfVersion::AC1018, |c| c.extended_data.upsert_record(data()),
        |c| format!("{:?}", c.extended_data.get_record(OTHER_APPLICATION))),
    ("reactors", DxfVersion::AC1018, |c| c.reactors.push(Handle::new(OTHER_REACTOR)),
        |c| format!("{:?}", c.reactors.contains(&Handle::new(OTHER_REACTOR)))),
    ("extension dictionary", DxfVersion::AC1018, |c| c.xdictionary_handle = Some(Handle::new(OTHER_DICTIONARY)),
        |c| format!("{:?}", c.xdictionary_handle)),
    ("material", DxfVersion::AC1021, |c| (c.material_flags, c.material_handle) = (1, None),
        |c| format!("{:?}", (c.material_flags, c.material_handle))),
    ("shadow", DxfVersion::AC1021, |c| c.shadow_flags = 2, |c| format!("{:?}", c.shadow_flags)),
    ("plot style", DxfVersion::AC1018, |c| (c.plotstyle_flags, c.plotstyle_handle) = (1, None),
        |c| format!("{:?}", (c.plotstyle_flags, c.plotstyle_handle))),
    ("visual style", DxfVersion::AC1024, |c| c.full_visual_style_handle = Some(Handle::new(VISUAL_STYLES[1])),
        |c| format!("{:?}", c.full_visual_style_handle)),
];

fn common_cases(owner: u64, part: Part) -> Vec<Case> {
    COMMON.iter().map(|&(what, from, change, said)| Case {
        what: part.map_or_else(|| what.to_owned(), |n| format!("the {what} of its part {n}")),
        owner,
        from,
        act: Box::new(move |doc| {
            change(commons_of_mut(doc.get_entity_mut(Handle::new(owner)).expect("owner"), part));
        }),
        said: Some(Box::new(move |doc| said(commons_of(doc.get_entity(Handle::new(owner)).expect("owner"), part)))),
    }).collect()
}

#[test]
fn a_change_of_an_owners_common_data_is_written() {
    let cases: Vec<Case> = SEQUENCES.iter().flat_map(|sequence| common_cases(sequence.owner, None)).collect();
    check_cases(source, &cases);
}

#[test]
fn a_change_of_an_owners_own_fields_is_written() {
    let normal = Vector3::new(0.0, 0.0, -1.0);
    check_cases(source, &[
        case!("elevation", POLYLINE, polyline, polyline_mut, |e| e.elevation = 9.0, |e| e.elevation),
        case!("thickness", POLYLINE, polyline, polyline_mut, |e| e.thickness = 9.0, |e| e.thickness),
        case!("normal", POLYLINE, polyline, polyline_mut, |e| e.normal = normal, |e| at(e.normal)),
        case!("smooth surface", POLYLINE, polyline, polyline_mut,
            |e| e.smooth_surface = SmoothSurfaceType::CubicBSpline, |e| e.smooth_surface),
        case!("flags", POLYLINE, polyline, polyline_mut,
            |e| e.flags |= acadrust::entities::PolylineFlags::LINETYPE_CONTINUOUS, |e| e.flags),
        // The reader gives zero for a polyline whose corners state widths.
        unstored!("default start width", POLYLINE, polyline_mut, |e| e.start_width = 4.0),
        unstored!("default end width", POLYLINE, polyline_mut, |e| e.end_width = 4.0),
        case!("smooth type", POLYLINE_3D, polyline_3d, polyline_3d_mut,
            |e| e.smooth_type = polyline3d::SmoothSurfaceType::CubicBSpline, |e| e.smooth_type),
        unstored!("elevation", POLYLINE_3D, polyline_3d_mut, |e| e.elevation = 9.0),
        unstored!("default width", POLYLINE_3D, polyline_3d_mut, |e| e.default_start_width = 9.0),
        unstored!("normal", POLYLINE_3D, polyline_3d_mut, |e| e.normal = normal),
        case!("flags", MESH, mesh, mesh_mut, |e| e.flags |= PolygonMeshFlags::CLOSED_M, |e| e.flags),
        case!("density in M", MESH, mesh, mesh_mut, |e| e.m_smooth_density = 6, |e| e.m_smooth_density),
        case!("density in N", MESH, mesh, mesh_mut, |e| e.n_smooth_density = 6, |e| e.n_smooth_density),
        case!("counts", MESH, mesh, mesh_mut, |e| (e.m_vertex_count, e.n_vertex_count) = (4, 1),
            |e| (e.m_vertex_count, e.n_vertex_count)),
        case!("smooth type", MESH, mesh, mesh_mut, |e| e.smooth_type = SurfaceSmoothType::Cubic, |e| e.smooth_type),
        unstored!("elevation", MESH, mesh_mut, |e| e.elevation = 9.0),
        unstored!("elevation", FACES, faces_mut, |e| e.elevation = 9.0),
        unstored!("thickness", FACES, faces_mut, |e| e.thickness = 9.0),
        unstored!("smooth surface", FACES, faces_mut, |e| e.smooth_surface = PolyfaceSmoothType::Cubic),
        case!("place", REFERENCE, reference, reference_mut, |e| e.insert_point = Vector3::new(8.0, 8.0, 0.0), |e| at(e.insert_point)),
        case!("scale", REFERENCE, reference, reference_mut,
            |e| *e = e.clone().with_scale(2.0, 3.0, 4.0), |e| (e.x_scale(), e.y_scale(), e.z_scale())),
        case!("rotation", REFERENCE, reference, reference_mut, |e| e.rotation = 0.5, |e| e.rotation),
        case!("normal", REFERENCE, reference, reference_mut, |e| e.normal = normal, |e| at(e.normal)),
        case!("block", REFERENCE, reference, reference_mut, |e| e.block_name = "Other block".into(), |e| e.block_name.clone()),
        case!("rows and columns", REFERENCE, reference, reference_mut,
            |e| (e.column_count, e.row_count, e.column_spacing, e.row_spacing) = (2, 3, 4.0, 5.0),
            |e| (e.column_count, e.row_count, e.column_spacing, e.row_spacing)),
    ]);
}

fn with_data(data: &mut Option<Box<SubentityData>>) -> &mut SubentityData {
    data.get_or_insert_with(Box::default)
}

fn own_data(data: Option<&SubentityData>) -> String {
    format!("{:?}", data.and_then(|data| data.extended_data.get_record(OTHER_APPLICATION)))
}

fn has_reactor(data: Option<&SubentityData>) -> bool {
    data.is_some_and(|data| data.reactors.contains(&Handle::new(OTHER_REACTOR)))
}

fn dictionary(data: Option<&SubentityData>) -> Option<Handle> {
    data?.xdictionary_handle
}

/// The three things that a record without common data of its own shows a
/// caller, of the place that `$data` gives.
macro_rules! attached_cases {
    ($what:literal, $owner:ident, $get:ident, $get_mut:ident, |$e:ident| $data:expr) => {
        [
            case!(concat!($what, ": extended data"), $owner, $get, $get_mut,
                |$e| with_data(&mut $data).extended_data.upsert_record(data()), |$e| own_data($data.as_deref())),
            case!(concat!($what, ": reactors"), $owner, $get, $get_mut,
                |$e| with_data(&mut $data).reactors.push(Handle::new(OTHER_REACTOR)), |$e| has_reactor($data.as_deref())),
            case!(concat!($what, ": dictionary"), $owner, $get, $get_mut,
                |$e| with_data(&mut $data).xdictionary_handle = Some(Handle::new(OTHER_DICTIONARY)),
                |$e| dictionary($data.as_deref())),
        ]
    };
}

#[test]
fn a_change_of_a_corners_other_fields_is_written() {
    let mut cases = vec![
        case!("flags", POLYLINE, polyline, polyline_mut,
            |e| e.vertices[1].flags = VertexFlags::CURVE_FIT_TANGENT, |e| e.vertices[1].flags),
        case!("tangent", POLYLINE, polyline, polyline_mut, |e| e.vertices[1].curve_tangent = 0.5, |e| e.vertices[1].curve_tangent),
        case!("id", POLYLINE, AC1024, polyline, polyline_mut, |e| e.vertices[1].id = 77, |e| e.vertices[1].id),
        unstored!("id where there is no place for it", POLYLINE, polyline_mut, |e| e.vertices[1].id = 78),
        case!("line weight", POLYLINE, polyline, polyline_mut,
            |e| e.vertices[1].line_weight = LineWeight::W0_50, |e| e.vertices[1].line_weight),
        case!("the end marker's line weight", POLYLINE, polyline, polyline_mut,
            |e| e.seqend_line_weight = LineWeight::W0_50, |e| e.seqend_line_weight),
        // A corner without a handle gets a new one, and so does a marker.
        case!("handle", POLYLINE, polyline, polyline_mut,
            |e| e.vertices[1].handle = Handle::new(0x70010), |e| e.vertices[1].handle),
        unstored!("no handle", POLYLINE, polyline_mut, |e| e.vertices[1].handle = Handle::NULL),
        unstored!("no end marker", POLYLINE, polyline_mut, |e| e.seqend_handle = None),
        case!("flags", POLYLINE_3D, polyline_3d, polyline_3d_mut, |e| e.vertices[1].flags = 40, |e| e.vertices[1].flags),
        case!("layer", POLYLINE_3D, polyline_3d, polyline_3d_mut,
            |e| e.vertices[1].layer = OTHER_LAYER.into(), |e| e.vertices[1].layer.clone()),
        case!("handle", POLYLINE_3D, polyline_3d, polyline_3d_mut,
            |e| e.vertices[1].handle = Handle::new(0x70010), |e| e.vertices[1].handle),
        unstored!("no end marker", POLYLINE_3D, polyline_3d_mut, |e| e.seqend_handle = None),
    ];
    cases.extend(attached_cases!("a corner", POLYLINE, polyline, polyline_mut, |e| e.vertices[1].subentity));
    cases.extend(attached_cases!("the end marker", POLYLINE, polyline, polyline_mut, |e| e.seqend_data));
    cases.extend(attached_cases!("a corner", POLYLINE_3D, polyline_3d, polyline_3d_mut, |e| e.vertices[1].subentity));
    cases.extend(attached_cases!("the end marker", POLYLINE_3D, polyline_3d, polyline_3d_mut, |e| e.seqend_data));
    check_cases(source, &cases);
}

#[test]
fn a_change_of_a_meshs_corner_or_face_is_written() {
    let moved = Vector3::new(7.5, -2.0, 3.0);
    let mut cases = vec![
        case!("a corner moved", MESH, mesh, mesh_mut, |e| e.vertices[1].location = moved, |e| at(e.vertices[1].location)),
        case!("a corner's flags", MESH, mesh, mesh_mut, |e| e.vertices[1].flags = 65, |e| e.vertices[1].flags),
        case!("a corner moved", FACES, faces, faces_mut, |e| e.vertices[1].location = moved, |e| at(e.vertices[1].location)),
        case!("a corner's flags", FACES, faces, faces_mut,
            |e| e.vertices[1].flags |= PolyfaceVertexFlags::CURVE_FIT_TANGENT, |e| e.vertices[1].flags),
        unstored!("a corner's bulge", FACES, faces_mut, |e| e.vertices[1].bulge = 1.0),
        unstored!("a corner's start width", FACES, faces_mut, |e| e.vertices[1].start_width = 1.0),
        unstored!("a corner's end width", FACES, faces_mut, |e| e.vertices[1].end_width = 1.0),
        unstored!("a corner's tangent", FACES, faces_mut, |e| e.vertices[1].curve_tangent = 1.0),
        unstored!("a corner's id", FACES, faces_mut, |e| e.vertices[1].id = 5),
        case!("a face's first corner", FACES, faces, faces_mut, |e| e.faces[1].index1 = -1, |e| e.faces[1].index1),
        case!("a face's second corner", FACES, faces, faces_mut, |e| e.faces[1].index2 = 3, |e| e.faces[1].index2),
        case!("a face's third corner", FACES, faces, faces_mut, |e| e.faces[1].index3 = -3, |e| e.faces[1].index3),
        case!("a face's fourth corner", FACES, faces, faces_mut, |e| e.faces[1].index4 = 1, |e| e.faces[1].index4),
        unstored!("a face's flags", FACES, faces_mut, |e| e.faces[1].flags = PolyfaceVertexFlags::POLYFACE_MESH),
        unstored!("a face's own colour", FACES, faces_mut, |e| e.faces[1].color = Some(Color::Index(5))),
        case!("a face taken out", FACES, faces, faces_mut, |e| e.faces.remove(1), |e| e.faces.len()),
        case!("two faces changed about", FACES, faces, faces_mut, |e| e.faces.swap(0, 2),
            |e| e.faces.iter().map(|face| face.common.handle).collect::<Vec<_>>()),
        case!("two corners changed about", MESH, mesh, mesh_mut, |e| e.vertices.swap(0, 2),
            |e| e.vertices.iter().map(|corner| corner.common.handle).collect::<Vec<_>>()),
    ];
    cases.extend(common_cases(MESH, Some(1)));
    cases.extend(common_cases(FACES, Some(1)));
    cases.extend(common_cases(FACES, Some(4)));
    cases.extend(attached_cases!("the end marker", MESH, mesh, mesh_mut, |e| e.seqend_data));
    cases.extend(attached_cases!("the end marker", FACES, faces, faces_mut, |e| e.seqend_data));
    check_cases(source, &cases);
}

#[test]
fn a_change_of_an_attribute_is_written() {
    macro_rules! attribute {
        ($what:literal, |$a:ident| $change:expr, |$s:ident| $said:expr) => {
            attribute!($what, AC1018, |$a| $change, |$s| $said)
        };
        ($what:literal, $from:ident, |$a:ident| $change:expr, |$s:ident| $said:expr) => {
            case!(concat!("an attribute's ", $what), REFERENCE, $from, reference, reference_mut,
                |e| { let $a = &mut e.attributes[1]; $change }, |e| { let $s = &e.attributes[1]; $said })
        };
    }
    let place = Vector3::new(11.0, 12.0, 0.0);
    let mut cases = vec![
        attribute!("text", |a| a.value = "changed".into(), |a| a.value.clone()),
        attribute!("tag", |a| a.tag = "CHANGED".into(), |a| a.tag.clone()),
        attribute!("place", |a| a.insertion_point = place, |a| at(a.insertion_point)),
        attribute!("second place", |a| {
            a.horizontal_alignment = HorizontalAlignment::Right;
            a.alignment_point = place;
        }, |a| at(a.alignment_point)),
        attribute!("height", |a| a.height = 7.0, |a| a.height),
        attribute!("thickness", |a| a.thickness = 7.0, |a| a.thickness),
        attribute!("rotation", |a| a.rotation = 0.5, |a| a.rotation),
        attribute!("width factor", |a| a.width_factor = 0.5, |a| a.width_factor),
        attribute!("oblique angle", |a| a.oblique_angle = 0.25, |a| a.oblique_angle),
        attribute!("style", |a| a.text_style = "Other style".into(), |a| a.text_style.clone()),
        attribute!("generation flags", |a| a.text_generation_flags = 2, |a| a.text_generation_flags),
        attribute!("horizontal alignment", |a| a.horizontal_alignment = HorizontalAlignment::Center, |a| a.horizontal_alignment),
        attribute!("vertical alignment", |a| a.vertical_alignment = VerticalAlignment::Top, |a| a.vertical_alignment),
        attribute!("flags", |a| a.flags.constant = true, |a| a.flags.constant),
        attribute!("field length", |a| a.field_length = 12, |a| a.field_length),
        attribute!("normal", |a| a.normal = Vector3::new(0.0, 0.0, -1.0), |a| at(a.normal)),
        attribute!("lock", AC1021, |a| a.lock_position = true, |a| a.lock_position),
        attribute!("lines", AC1032, |a| {
            a.is_multiline = true;
            a.mtext_flag = MTextFlag::MultiLine;
        }, |a| a.is_multiline),
        unstored!("an attribute's count of lines", REFERENCE, reference_mut, |e| e.attributes[1].line_count = 5),
        unstored!("an attribute's definition", REFERENCE, reference_mut, |e| e.attributes[1].attdef_handle = Handle::new(PART_LAYER)),
        case!("an attribute taken out", REFERENCE, reference, reference_mut, |e| e.attributes.remove(1), |e| e.attributes.len()),
        case!("an attribute added", REFERENCE, reference, reference_mut,
            |e| e.attributes.push(AttributeEntity::simple("NEW", "new")), |e| e.attributes.len()),
    ];
    cases.extend(common_cases(REFERENCE, Some(1)));
    cases.extend(attached_cases!("the end marker", REFERENCE, reference, reference_mut, |e| e.seqend_data));
    check_cases(source, &cases);
}

/// The parts and the end marker that an owner's record lists: the references
/// that follow those of its common data, and of a block reference its block.
fn listed(records: &Records, sequence: &Sequence) -> Vec<u64> {
    let mut references = records.drawn(sequence.owner).1;
    if sequence.owner == REFERENCE {
        references.read_handle();
    }
    (0..=sequence.parts.len()).map(|_| references.read_handle()).collect()
}

/// A reading puts attributes in the order of their handles, so the order is
/// held by the list in the record of the reference.
#[test]
fn attributes_in_another_order_are_listed_in_it() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let listed = |records: &Records| listed(records, sequence(REFERENCE));
        let [first, second, third] = ATTRIBUTES;
        let end = sequence(REFERENCE).end;
        assert_eq!(listed(&Records::of(&file)), [first, second, third, end], "{version:?}: the source");
        for reading in READINGS {
            let (mut doc, mut without) = (read(&file, reading), read_without_bytes(&file, reading));
            for doc in [&mut doc, &mut without] {
                reference_mut(doc).attributes.swap(0, 2);
            }
            let (written, without) = (write(&doc), write(&without));
            let what = format!("{version:?} {reading:?}");
            let now = listed(&Records::of(&written));
            if now != [third, second, first, end] {
                wrong.push(format!("{what}: the reference lists {now:X?}"));
            }
            wrong.extend(wrong_row(&what, REFERENCE, [&file, &without, &written], None));
        }
    }
    assert_none(&wrong);
}

// ── Changed outside the document ────────────────────────────────────────────

/// The corner of an entity, moved, wherever a caller holds the entity.
fn move_a_corner(entity: &mut EntityType) {
    let moved = Vector3::new(7.5, -2.0, 0.0);
    match entity {
        EntityType::Polyline2D(polyline) => polyline.vertices[1].location = moved,
        EntityType::Polyline3D(polyline) => polyline.vertices[1].position = moved,
        EntityType::PolygonMesh(mesh) => mesh.vertices[1].location = moved,
        EntityType::PolyfaceMesh(faces) => faces.vertices[1].location = moved,
        // A visitor gets the reference before its attributes are in it.
        EntityType::Insert(reference) => match reference.attributes.get_mut(1) {
            Some(attribute) => attribute.insertion_point = moved,
            None => reference.insert_point = moved,
        },
        other => panic!("{other:?}"),
    }
}

fn moved_places(entity: &EntityType) -> String {
    match entity {
        EntityType::Polyline2D(polyline) => format!("{:?}", corner_places(polyline)),
        EntityType::Polyline3D(polyline) => format!("{:?}", corner_places_3d(polyline)),
        EntityType::PolygonMesh(mesh) => format!("{:?}", mesh.vertices.iter().map(|v| at(v.location)).collect::<Vec<_>>()),
        EntityType::PolyfaceMesh(faces) => format!("{:?}", faces.vertices.iter().map(|v| at(v.location)).collect::<Vec<_>>()),
        EntityType::Insert(reference) => format!("{:?} {:?}", at(reference.insert_point),
            reference.attributes.iter().map(|a| at(a.insertion_point)).collect::<Vec<_>>()),
        other => panic!("{other:?}"),
    }
}

/// `way` gives the drawing with a corner of the entity at the handle moved;
/// `without` reads it without the bytes of its records.
fn check_moved_outside(way: impl Fn(&[u8], Reading, Handle, bool) -> CadDocument) {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        for reading in READINGS {
            let as_read = read(&file, reading);
            for sequence in &SEQUENCES {
                let owner = Handle::new(sequence.owner);
                let what = format!("{version:?} {reading:?} {}", sequence.what);
                let doc = way(&file, reading, owner, false);
                let now = moved_places(doc.get_entity(owner).expect("owner"));
                assert_ne!(now, moved_places(as_read.get_entity(owner).expect("owner")), "{what}: it is moved");
                let written = write(&doc);
                let saved = moved_places(read(&written, Reading::Ordinary).get_entity(owner).expect("owner"));
                if saved != now {
                    wrong.push(format!("{what}: the file says {saved}, the drawing {now}"));
                }
                let without = write(&way(&file, reading, owner, true));
                wrong.extend(wrong_row(&what, sequence.owner, [&file, &without, &written], None));
            }
        }
    }
    assert_none(&wrong);
}

fn read_either(file: &[u8], reading: Reading, without: bool) -> CadDocument {
    if without { read_without_bytes(file, reading) } else { read(file, reading) }
}

#[test]
fn a_row_taken_out_changed_and_restored_is_written_as_changed() {
    check_moved_outside(|file, reading, owner, without| {
        let mut doc = read_either(file, reading, without);
        let mut taken = doc.remove_entity_arc(owner).expect("take out");
        move_a_corner(Arc::make_mut(&mut taken));
        assert_eq!(doc.restore_entity_arc(taken), Some(owner));
        doc
    });
}

#[test]
fn a_row_handed_out_by_a_replacement_changed_and_put_back_is_written_as_changed() {
    check_moved_outside(|file, reading, owner, without| {
        let mut doc = read_either(file, reading, without);
        let copy = Arc::new(doc.get_entity(owner).expect("owner").clone());
        let mut taken = doc.replace_entity_arc(owner, copy).expect("replace");
        move_a_corner(Arc::make_mut(&mut taken));
        assert!(doc.replace_entity_arc(owner, taken).is_some());
        doc
    });
}

#[test]
fn a_row_changed_by_a_readings_visitor_is_written_as_changed() {
    check_moved_outside(|file, reading, owner, without| {
        let visit = |_: &CadDocument, mut entity: EntityType| {
            if entity.common().handle == owner {
                move_a_corner(&mut entity);
            }
            Some(entity)
        };
        if without { dwg_records::read_visiting_without_bytes(file, reading, visit) } else { read_visiting(file, reading, visit) }
    });
}

/// `get_entity_mut` takes the stored bytes from what it hands out. The row is
/// made anew as a whole, also where the caller changed nothing.
#[test]
fn a_row_that_was_handed_out_is_made_anew_as_a_whole() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        for reading in READINGS {
            let (mut doc, mut without) = (read(&file, reading), read_without_bytes(&file, reading));
            for sequence in &SEQUENCES {
                for doc in [&mut doc, &mut without] {
                    assert!(doc.get_entity_mut(Handle::new(sequence.owner)).is_some());
                }
            }
            let (written, without) = (write(&doc), write(&without));
            for sequence in &SEQUENCES {
                let what = format!("{version:?} {reading:?}, {}", sequence.what);
                wrong.extend(wrong_row(&what, sequence.owner, [&file, &without, &written], None));
            }
        }
    }
    assert_none(&wrong);
}

/// `owner`'s entity with a corner moved and with the very bytes it was read
/// from: only the save's own comparison tells that it is not what was read.
fn moved_beside_its_bytes(image: &Arc<EntityType>, without: bool) -> Arc<EntityType> {
    let mut moved = (**image).clone();
    move_a_corner(&mut moved);
    moved.common_mut().raw_record = image.common().raw_record.clone();
    assert_eq!(moved.common().raw_record.is_some(), !without, "the bytes are there at the save");
    Arc::new(moved)
}

#[test]
fn a_changed_row_beside_the_very_bytes_of_the_reading_is_written_as_changed() {
    check_moved_outside(|file, reading, owner, without| {
        let mut doc = read_either(file, reading, without);
        let image = doc.get_entity_arc(owner).expect("owner");
        assert!(doc.replace_entity_arc(owner, moved_beside_its_bytes(&image, without)).is_some());
        doc
    });
}

#[test]
fn a_changed_row_of_an_undos_image_beside_its_bytes_is_written_as_changed() {
    check_moved_outside(|file, reading, owner, without| {
        let mut doc = read_either(file, reading, without);
        let recorder = doc.begin_entity_change_recording();
        doc.get_entity_mut(owner).expect("owner").common_mut().linetype_scale = 9.0;
        doc.end_entity_change_recording();
        let images = recorder.take_before_images();
        let image = images.into_iter().find(|(touched, _)| *touched == owner).expect("recorded").1;
        let image = image.expect("it was there before");
        assert!(doc.replace_entity_arc(owner, moved_beside_its_bytes(&image, without)).is_some());
        doc
    });
}

// ── The entity as it was read, and its records fit no longer ────────────────

/// Nobody changes an entity. `act` changes something else that its records
/// state: each row is then made anew, and `holds` says what of it is wrong
/// beside that.
fn check_unfit(
    from: DxfVersion,
    source: impl Fn(DxfVersion) -> Vec<u8>,
    act: impl Fn(&mut CadDocument),
    holds: impl Fn(&Records) -> Option<String>,
) {
    let mut wrong = Vec::new();
    for version in FORMATS.into_iter().filter(|version| *version >= from) {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            let (mut doc, mut without) = (read(&file, reading), read_without_bytes(&file, reading));
            act(&mut doc);
            act(&mut without);
            let (written, without) = (Records::of(&write(&doc)), Records::of(&write(&without)));
            for (name, records) in [("the save", &written), ("the save that knows no stored record", &without)] {
                if let Some(error) = holds(records) {
                    wrong.push(format!("{version:?} {reading:?}, {name}: {error}"));
                }
            }
            let saved = Saved { before: &before, anew: without, written };
            for sequence in &SEQUENCES {
                let what = format!("{version:?} {reading:?} {}", sequence.what);
                // Otherwise a stored row could pass for one made anew.
                assert!(!other_records(&what, sequence.owner, &before, &saved.anew).is_empty(), "{what}: it shows");
                wrong.extend(saved.wrong_row(&what, sequence.owner, None));
            }
        }
    }
    assert_none(&wrong);
}

/// Every record of a row that has data of an application, with the data.
fn data_of_rows(records: &Records) -> Vec<(u64, u64, Vec<u8>)> {
    let rows = SEQUENCES.iter().flat_map(|sequence| sequence.records()).filter(|record| records.holds(*record));
    rows.flat_map(|record| {
        let blocks = records.common(record).common.eed_raw;
        blocks.into_iter().map(move |(application, bytes)| (record, application, bytes))
    })
    .collect()
}

#[test]
fn a_row_with_data_of_an_application_that_is_taken_out_is_made_anew() {
    check_unfit(DxfVersion::AC1018, source, |doc| {
        doc.app_ids.remove(APPLICATION_NAME).expect("application");
    }, |records| {
        let old: Vec<_> = data_of_rows(records).into_iter()
            .filter(|(_, application, _)| *application == APPLICATION).map(|(record, ..)| record).collect();
        (!old.is_empty()).then(|| format!("{old:X?} have data under the application's old number"))
    });
}

/// Each part that states data in the data store, one of every row.
const IN_STORE: [u64; 5] = [CORNERS[2], CORNERS_3D[2], MESH_CORNERS[2], FACES_PARTS[2], ATTRIBUTES[2]];

/// `remove_entity` lets go of the marks that an entity's parts have data in
/// the data store. The entity itself comes back as it was, with its bytes, and
/// these still state the mark.
#[test]
fn a_row_whose_mark_for_the_data_store_was_let_go_is_made_anew() {
    let stated = |version| {
        let file = source(version);
        let records = Records::of(&file);
        assert!(IN_STORE.iter().all(|part| records.common(*part).has_ds_data), "{version:?}: the source");
        file
    };
    check_unfit(DxfVersion::AC1027, stated, |doc| {
        for sequence in &SEQUENCES {
            let owner = Handle::new(sequence.owner);
            let image = doc.get_entity_arc(owner).expect("owner");
            let objects = doc.objects.clone();
            assert!(doc.remove_entity(owner).is_some());
            doc.objects = objects;
            assert_eq!(doc.restore_entity_arc(image), Some(owner));
            doc.block_records.get_mut(MODEL).expect("model space").entity_handles.push(owner);
        }
    }, |records| {
        let marked: Vec<_> = IN_STORE.iter().filter(|part| records.common(**part).has_ds_data).collect();
        (!marked.is_empty()).then(|| format!("{marked:X?} state a mark that was let go"))
    });
}

/// Extended data names a layer by its number, where no reference of a record
/// does. The save lets such a block stand as it was read, also in a record it
/// makes anew, so what is held here is that the row is made anew. A row is made
/// anew as a whole, and one of its records that keeps all its values can come
/// out as it was: so it is asked of the row, by any record that is another.
#[test]
fn a_row_whose_data_names_a_layer_that_is_taken_out_is_made_anew() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source_with_layer_data(version);
        let before = Records::of(&file);
        let naming: Vec<u64> = data_of_rows(&before).into_iter()
            .filter(|(.., bytes)| bytes[0] == 3 && bytes[1..] == DATA_LAYER.to_be_bytes()).map(|(record, ..)| record).collect();
        assert_eq!(naming, SEQUENCES.iter().map(|sequence| sequence.parts[0]).collect::<Vec<_>>(), "{version:?}: the source");
        for reading in READINGS {
            for is_taken_out in [false, true] {
                let mut doc = read(&file, reading);
                if is_taken_out {
                    doc.layers.remove(DATA_LAYER_NAME).expect("layer");
                }
                let written = Records::of(&write(&doc));
                for sequence in &SEQUENCES {
                    let stored: Vec<_> =
                        sequence.records().filter(|record| written.bytes(*record) == before.bytes(*record)).collect();
                    let is_as_stored = stored.len() == sequence.records().count();
                    if is_as_stored == is_taken_out {
                        wrong.push(format!(
                            "{version:?} {reading:?} {}, taken out {is_taken_out}: stored bytes in {stored:X?}",
                            sequence.what
                        ));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The list in an owner's record has a number that no record has, in the place
/// of a part that names the owner all the same. A reading takes the part in,
/// and the owner's bytes would leave it out again. No caller changed the row, so
/// its records state 0 beside a true colour.
#[test]
fn a_row_whose_owner_does_not_list_a_part_is_made_anew() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source_listing(version, false, false, |sequence| {
            let mut parts = sequence.parts.to_vec();
            parts[1] = NOBODY;
            parts
        });
        for reading in READINGS {
            let doc = match try_read(&file, reading) {
                Ok(doc) => doc,
                // A read as stored may refuse what does not fit together.
                Err(error) => {
                    assert_eq!(reading, Reading::Stored, "{version:?}: {error}");
                    println!("{version:?}: read as stored, refused: {error}");
                    continue;
                }
            };
            assert_eq!(polyline(&doc).vertices.len(), CORNERS.len(), "{version:?}: the corner is in the document");
            let written = Records::of(&write(&doc));
            let without = Records::of(&write(&read_without_bytes(&file, reading)));
            for sequence in &SEQUENCES {
                let what = format!("{version:?} {reading:?} {}", sequence.what);
                let lost: Vec<_> = listed(&written, sequence).into_iter().filter(|part| !written.holds(*part)).collect();
                if !lost.is_empty() {
                    wrong.push(format!("{what}: the owner lists {lost:X?}, which the file does not have"));
                }
                wrong.extend(other_than_anew(&what, sequence.owner, &without, &written));
            }
        }
    }
    assert_none(&wrong);
}

/// The parts of an owner in the order opposite to that of their numbers, the
/// corners of a polyface mesh before its faces.
fn listed_backwards(sequence: &Sequence) -> Vec<u64> {
    let corners = if sequence.owner == FACES { 3 } else { sequence.parts.len() };
    let (corners, faces) = sequence.parts.split_at(corners);
    corners.iter().rev().chain(faces.iter().rev()).copied().collect()
}

#[test]
fn an_untouched_row_goes_back_whatever_the_order_of_its_owners_list() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source_listing(version, false, false, listed_backwards);
        let before = Records::of(&file);
        for reading in READINGS {
            let written = Records::of(&write(&read(&file, reading)));
            for sequence in &SEQUENCES {
                let what = format!("{version:?} {reading:?} {}", sequence.what);
                wrong.extend(other_records(&what, sequence.owner, &before, &written));
            }
        }
    }
    assert_none(&wrong);
}

/// Once a row is made anew its owner lists the parts as the document has them:
/// the corners of a polyline and the attributes of a block reference are in the
/// order of the file's list.
#[test]
fn a_changed_row_lists_its_parts_as_the_document_has_them() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source_listing(version, false, false, listed_backwards);
        for reading in READINGS {
            for owner in [POLYLINE, POLYLINE_3D, REFERENCE] {
                let sequence = sequence(owner);
                let mut parts = listed_backwards(sequence);
                let mut before = parts.clone();
                before.push(sequence.end);
                assert_eq!(listed(&Records::of(&file), sequence), before, "{version:?}: the source");
                parts.push(sequence.end);
                let mut doc = read(&file, reading);
                move_a_corner(doc.get_entity_mut(Handle::new(owner)).expect("owner"));
                let now = listed(&Records::of(&write(&doc)), sequence);
                if now != parts {
                    wrong.push(format!("{version:?} {reading:?} {}: it lists {now:X?} and not {parts:X?}", sequence.what));
                }
            }
        }
    }
    assert_none(&wrong);
}

// ── Another format ──────────────────────────────────────────────────────────

/// The stored bytes are of one format and serve no other. A record that was read
/// states 0 beside a true colour there.
#[test]
fn a_save_in_another_format_makes_every_record_anew() {
    let mut wrong = Vec::new();
    for from in FORMATS {
        let file = source(from);
        for to in FORMATS.into_iter().filter(|to| *to != from) {
            for reading in READINGS {
                let (mut doc, mut without) = (read(&file, reading), read_without_bytes(&file, reading));
                doc.version = to;
                without.version = to;
                let (written, without) = (Records::of(&write(&doc)), Records::of(&write(&without)));
                assert_eq!(written.version, to);
                for sequence in &SEQUENCES {
                    let what = format!("{from:?} to {to:?} {reading:?} {}", sequence.what);
                    wrong.extend(other_than_anew(&what, sequence.owner, &without, &written));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// A format before AC1018 has no place for a colour of a book, and a save with
/// one on a part that shows it to a caller is refused: so it is taken off.
#[test]
fn a_save_down_to_ac1015_makes_every_record_anew() {
    let mut wrong = Vec::new();
    for from in FORMATS {
        let file = source(from);
        for reading in READINGS {
            let (mut doc, mut without) = (read(&file, reading), read_without_bytes(&file, reading));
            for doc in [&mut doc, &mut without] {
                doc.version = DxfVersion::AC1015;
                for (owner, parts) in [(MESH, MESH_CORNERS.len()), (FACES, FACES_PARTS.len()), (REFERENCE, ATTRIBUTES.len())] {
                    let entity = doc.get_entity_mut(Handle::new(owner)).expect("owner");
                    for part in 0..parts {
                        let common = commons_of_mut(entity, Some(part));
                        common.color_book_handle = None;
                        common.color_name = None;
                    }
                }
            }
            let (written, without) = (Records::of(&write(&doc)), Records::of(&write(&without)));
            for sequence in &SEQUENCES {
                let what = format!("{from:?} {reading:?} {}", sequence.what);
                wrong.extend(other_records(&what, sequence.owner, &without, &written));
            }
        }
    }
    assert_none(&wrong);
}

/// Before AC1018 a record names its neighbours, and a save makes it anew as
/// before.
#[test]
fn a_save_in_a_format_before_ac1018_makes_every_record_anew() {
    let mut wrong = Vec::new();
    let found = rows(&Records::of(AC1015_DATA));
    assert!(found.len() >= 6, "{} rows", found.len());
    for reading in READINGS {
        let written = Records::of(&write(&read(AC1015_DATA, reading)));
        let without = Records::of(&write(&read_without_bytes(AC1015_DATA, reading)));
        for owner in found.keys() {
            wrong.extend(other_records(&format!("{reading:?}"), *owner, &without, &written));
        }
    }
    assert_none(&wrong);
}

// ── What the tests above rest on ────────────────────────────────────────────

/// Without this a copied record could pass for one made anew.
#[test]
fn control_every_record_of_the_source_is_another_when_it_is_made_anew() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            let written = Records::of(&write(&read_without_bytes(&file, reading)));
            for sequence in &SEQUENCES {
                for record in sequence.records() {
                    if written.bytes(record) == before.bytes(record) {
                        wrong.push(format!("{version:?} {reading:?} {}: {record:X} is the same", sequence.what));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// What the source's records state, by a decoding of their bytes.
#[test]
fn control_the_source_states_what_the_library_does_not_write() {
    for version in FORMATS {
        let records = Records::of(&source_of(version, false, true));
        for sequence in &SEQUENCES {
            for record in sequence.records() {
                let (common, bits) = records.drawn(record);
                bits.check_error().unwrap_or_else(|error| panic!("{version:?} {record:X}: {error}"));
                assert_eq!(common.common.handle, record, "{version:?}");
                assert!(records.checksum_is_right(record), "{version:?} {record:X}");
            }
            assert_eq!(records.kind(sequence.owner), kind_of(sequence));
            for part in sequence.parts.iter().chain([&sequence.end]) {
                assert_eq!(records.common(*part).owner_handle, sequence.owner, "{version:?} {part:X}");
            }
        }
        assert_eq!(records.kind(CORNERS_3D[0]), OBJ_VERTEX_3D);
        let [first, second, third] = CORNERS.map(|corner| records.common(corner));
        assert_eq!((first.color_word & 0x1fff, first.line_weight, first.linetype_scale), (251, 7, 0.25), "{version:?}");
        assert_eq!((first.linetype_flags, first.linetype_handle, first.layer_handle), (3, PART_LINE_TYPE, PART_LAYER));
        assert_eq!(first.plotstyle_handle, Some(PLOT_STYLE), "{version:?}");
        assert_eq!(first.material_handle, (version >= DxfVersion::AC1021).then_some(MATERIAL), "{version:?}");
        assert_eq!(first.edge_visual_style_handle, (version >= DxfVersion::AC1024).then_some(VISUAL_STYLES[2]));
        assert_eq!(second.common.eed_raw, [(APPLICATION, vec![70, 7, 0]), (APPLICATION, vec![70, 9, 0])], "{version:?}");
        assert_eq!(second.reactors, [REACTOR, NOBODY, 0], "{version:?}");
        assert_eq!((second.xdictionary_handle, second.color_book_handle), (Some(NO_DICTIONARY), Some(BOOK_COLOR)));
        assert_eq!((second.plotstyle_handle, second.line_weight), (Some(0), 28), "{version:?}");
        assert_eq!((third.xdictionary_handle, third.line_weight), (Some(dictionary_of(CORNERS[2])), 25), "{version:?}");
        assert_eq!(third.has_ds_data, version >= DxfVersion::AC1027, "{version:?}");
    }
}
