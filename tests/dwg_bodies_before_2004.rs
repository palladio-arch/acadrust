//! Bodies in drawings of the formats before AC1018.
//!
//! There a body's shape stands in its record as text, and the lines of that
//! text end with two bytes, seldom with one. A save makes such a record anew
//! and has to give every line the end it was read with.

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/own_bits.rs"]
mod own_bits;

use acadrust::entities::acis::primitives::{build_box, build_planar_body, build_sphere};
use acadrust::entities::acis::{SabWriter, SatDocument, SatHeader, SatVersion};
use acadrust::entities::solid3d::{Body, Region, Solid3D};
use acadrust::entities::{AcisData, Circle, EmbeddedEntity, Surface, SurfaceData, SurfaceKind};
use acadrust::{CadDocument, DxfVersion, EntityType, Handle, Vector3};
use dwg_records::{assert_none, read, read_visiting, read_without_bytes, write, Reading, Records, READINGS};
use own_bits::{as_bits, letters, with_bits, with_changed};
use DxfVersion::{AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032};

const OLDER: [DxfVersion; 2] = [AC1014, AC1015];
/// A longer text stands in more than one block.
const BLOCK: usize = 4096;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Place {
    First,
    Second,
}

const KINDS: [&str; 4] = ["solid", "region", "body", "loft"];

fn circle(height: f64, radius: f64) -> EmbeddedEntity {
    let mut circle = Circle::new();
    circle.center = Vector3::new(0.0, 0.0, height);
    circle.radius = radius;
    EmbeddedEntity::Circle(circle)
}

fn entity(kind: &str, acis: AcisData) -> EntityType {
    match kind {
        "solid" => {
            let mut solid = Solid3D::new();
            solid.acis_data = acis;
            EntityType::Solid3D(Box::new(solid))
        }
        "region" => {
            let mut region = Region::new();
            region.acis_data = acis;
            EntityType::Region(Box::new(region))
        }
        "body" => {
            let mut body = Body::new();
            body.acis_data = acis;
            EntityType::Body(Box::new(body))
        }
        _ => {
            let mut surface = Surface::new(SurfaceKind::Lofted);
            let SurfaceData::Lofted { cross_section_entities, .. } = &mut surface.surface_data else {
                panic!("a loft")
            };
            cross_section_entities.extend([circle(0.0, 2.0), circle(5.0, 4.0)]);
            surface.acis_data = acis;
            EntityType::Surface(Box::new(surface))
        }
    }
}

fn first_body(entity: &mut EntityType) -> &mut AcisData {
    match entity {
        EntityType::Solid3D(solid) => &mut solid.acis_data,
        EntityType::Region(region) => &mut region.acis_data,
        EntityType::Body(body) => &mut body.acis_data,
        EntityType::Surface(surface) => &mut surface.acis_data,
        _ => panic!("an entity with a body"),
    }
}

fn body(document: &mut CadDocument, handle: Handle, place: Place) -> &mut AcisData {
    let first = first_body(document.get_entity_mut(handle).expect("entity"));
    match place {
        Place::First => first,
        Place::Second => first.extra_acis_data.as_deref_mut().expect("a second body"),
    }
}

/// The lines of a small shape in a release that these formats hold.
fn shape(version: SatVersion) -> Vec<String> {
    let mut document = build_sphere([1.0, 2.0, 3.0], 2.0);
    document.header = SatHeader::with_version(version);
    AcisData::from_sat(&document.to_sat_string()).sat_data.lines().map(str::to_owned).collect()
}

fn text_of(lines: &[String]) -> String {
    String::from_utf8(joined(lines, "\n")).expect("text")
}

fn joined(lines: &[String], end: &str) -> Vec<u8> {
    lines.iter().flat_map(|line| [line.as_str(), end]).collect::<String>().into_bytes()
}

/// The text as a record holds it.
fn enciphered(text: &[u8]) -> Vec<u8> {
    text.iter().map(|byte| if *byte <= 32 { *byte } else { 159_u8.wrapping_sub(*byte) }).collect()
}

fn bodies(first: &str, second: Option<&str>) -> AcisData {
    let mut acis = AcisData::from_sat(first);
    acis.wireframe_data_present = true;
    acis.extra_acis_data = second.map(|second| Box::new(AcisData::from_sat(second)));
    acis
}

/// A drawing made by a caller whose entity has these texts for its bodies.
fn made(version: DxfVersion, kind: &str, first: &str, second: Option<&str>) -> (CadDocument, Handle) {
    let acis = bodies(first, second);
    let mut document = CadDocument::with_version(version);
    let handle = document.add_entity(entity(kind, acis)).expect("add");
    (document, handle)
}

/// Whether the record holds these bytes one behind the other.
fn holds(records: &Records, handle: Handle, bytes: &[u8]) -> bool {
    as_bits(records.bytes(handle.value())).contains(&as_bits(bytes))
}

/// A file whose record has `text`, byte for byte, for the body in this place.
fn file_with(version: DxfVersion, kind: &str, place: Place, text: &[u8]) -> (Vec<u8>, Handle) {
    let other = text_of(&shape(SatVersion::V4_0));
    file_of(&format!("{version:?}, {kind}, {place:?}"), text, |filling| match place {
        Place::First => made(version, kind, filling, Some(&other)),
        Place::Second => made(version, kind, &other, Some(filling)),
    })
}

/// A file whose record has `text`, byte for byte, in the place where `made`
/// puts a text. It is written with a filling of the same length, which then
/// gives way.
fn file_of(what: &str, text: &[u8], made: impl Fn(&str) -> (CadDocument, Handle)) -> (Vec<u8>, Handle) {
    let new = enciphered(text);
    ["\r\n", "\n"]
        .into_iter()
        .find_map(|end| {
            let mut filling: String = (0..text.len()).map(|n| format!("x{n:06}")).collect();
            filling.truncate(text.len() - end.len());
            let (document, handle) = made(&filling);
            let file = write(&document);
            let records = Records::of(&file);
            let old = enciphered(&[filling.as_bytes(), end.as_bytes()].concat());
            if !old.chunks(BLOCK).all(|block| holds(&records, handle, block)) {
                return None;
            }
            let record = old.chunks(BLOCK).zip(new.chunks(BLOCK)).fold(
                records.bytes(handle.value()).to_vec(),
                |record, (old, new)| with_bits(&record, &as_bits(old), &as_bits(new)),
            );
            Some((with_changed(&file, &[(handle.value(), record)]), handle))
        })
        .unwrap_or_else(|| panic!("{what}: the filling stands in the record"))
}

/// What stands behind the bit without a name of a second body whose text is
/// this one: the version 1, the length and the text.
fn behind_the_bit(text: &[u8]) -> String {
    assert!(text.len() < BLOCK, "one block");
    // A length of less than 256 stands in one byte.
    let length = match u8::try_from(text.len()) {
        Ok(short) => format!("01{short:08b}"),
        Err(_) => format!("00{}", as_bits(&u32::try_from(text.len()).expect("length").to_le_bytes())),
    };
    ["0100000001".to_owned(), length, as_bits(&enciphered(text))].concat()
}

/// `file` with the bit without a name set, which stands before `behind`.
fn with_bit_set(file: &[u8], handle: Handle, behind: &str) -> Vec<u8> {
    let record = Records::of(file).bytes(handle.value()).to_vec();
    let record = with_bits(&record, &format!("0{behind}"), &format!("1{behind}"));
    with_changed(file, &[(handle.value(), record)])
}

fn holds_bits(records: &Records, handle: Handle, bits: &str) -> bool {
    as_bits(records.bytes(handle.value())).contains(bits)
}

/// Whether the record has these lines for a new body in this place: two bytes
/// at each line end, and before a second body's version no bit set.
fn is_new_there(file: &[u8], handle: Handle, place: Place, lines: &[String]) -> bool {
    let records = Records::of(file);
    let text = joined(lines, "\r\n");
    match place {
        Place::First => holds(&records, handle, &enciphered(&text)),
        Place::Second => holds_bits(&records, handle, &format!("0{}", behind_the_bit(&text))),
    }
}

/// The record's own data as they are stored: all behind the common values, up
/// to the references.
fn own(file: &[u8], handle: Handle) -> String {
    let (_, mut bits) = Records::of(file).drawn(handle.value());
    let own = (0..bits.main_remaining_bits()).map(|_| if bits.read_bit() { '1' } else { '0' }).collect();
    bits.check_error().expect("own data");
    own
}

/// What is wrong with a save of a drawing whose record has this text: its own
/// data are to be the source's, bit for bit, in both ways of reading.
fn wrong_with(what: &str, place: Place, text: &[u8]) -> Vec<String> {
    wrong_of(what, place, text, |file, _| file)
}

fn wrong_of(
    what: &str,
    place: Place,
    text: &[u8],
    edited: impl Fn(Vec<u8>, Handle) -> Vec<u8>,
) -> Vec<String> {
    let mut wrong = Vec::new();
    for version in OLDER {
        for kind in KINDS {
            let (file, handle) = file_with(version, kind, place, text);
            let file = edited(file, handle);
            let source = own(&file, handle);
            for reading in READINGS {
                let mut document = read(&file, reading);
                assert!(!body(&mut document, handle, place).sat_data.is_empty(), "the text is read");
                let written = own(&write(&document), handle);
                if source != written {
                    let same = source.bytes().zip(written.bytes()).take_while(|(a, b)| a == b).count();
                    wrong.push(format!(
                        "{what}: {version:?}, {kind}, {reading:?}: {} bits and not {}, another from bit {same} on",
                        written.len(),
                        source.len()
                    ));
                }
            }
        }
    }
    wrong
}

/// The lines of a shape whose text stands in more than one block.
fn long_text() -> Vec<String> {
    // A column on a base of ten corners.
    let corner = |n: usize, height: f64| {
        let turn = n as f64 * std::f64::consts::TAU / 10.0;
        [2.0 * turn.cos(), 2.0 * turn.sin(), height]
    };
    let corners: Vec<_> = (0..10).map(|n| corner(n, 0.0)).chain((0..10).map(|n| corner(n, 5.0))).collect();
    let mut faces: Vec<Vec<usize>> = vec![(0..10).rev().collect(), (10..20).collect()];
    faces.extend((0..10).map(|n| vec![n, (n + 1) % 10, (n + 1) % 10 + 10, n + 10]));
    let mut document = build_planar_body(&corners, &faces).expect("a column");
    document.header = SatHeader::with_version(SatVersion::V4_0);
    let body = AcisData::from_sat(&document.to_sat_string());
    let read = body.parse_sat().expect("a text of the modeler");
    assert_eq!(read.header.version, SatVersion::V4_0);
    assert_eq!(read.records.len(), document.records.len(), "each record is read");
    body.sat_data.lines().map(str::to_owned).collect()
}

#[test]
fn a_second_body_goes_back_with_two_bytes_at_each_line_end() {
    let small = wrong_with("one block", Place::Second, &joined(&shape(SatVersion::V4_0), "\r\n"));
    let text = joined(&long_text(), "\r\n");
    assert!(text.len() > BLOCK, "more than one block");
    let large = wrong_with("two blocks", Place::Second, &text);
    assert_none(&[small, large].concat());
}

/// Before its version a second body has a bit for which no name is known. A
/// body that is new or changed has none set.
#[test]
fn a_second_body_goes_back_with_the_bit_before_its_version() {
    let lines = shape(SatVersion::V4_0);
    let wrong_ending = |end: &str| {
        let text = joined(&lines, end);
        let behind = behind_the_bit(&text);
        wrong_of(&format!("{end:?}"), Place::Second, &text, |file, handle| with_bit_set(&file, handle, &behind))
    };
    assert_none(&[wrong_ending("\r\n"), wrong_ending("\n")].concat());
}

#[test]
fn a_first_body_goes_back_with_the_line_ends_it_was_read_with() {
    let lines = shape(SatVersion::V4_0);
    let single = joined(&lines, "\n");
    let mixed: Vec<u8> = lines
        .iter()
        .enumerate()
        .flat_map(|(n, line)| joined(std::slice::from_ref(line), if n % 3 == 0 { "\n" } else { "\r\n" }))
        .collect();
    assert_none(
        &[wrong_with("one byte", Place::First, &single), wrong_with("both", Place::First, &mixed)].concat(),
    );
}

/// The reader makes a sign of three bytes from a byte that is no letter.
#[test]
fn a_body_goes_back_with_a_byte_that_is_no_letter() {
    let mut text = joined(&shape(SatVersion::V4_0), "\r\n");
    let at = text.windows(4).position(|word| word == b"ACIS").expect("the name in the head");
    text[at] = 0xe4;
    assert_none(
        &[wrong_with("first", Place::First, &text), wrong_with("second", Place::Second, &text)].concat(),
    );
}

#[test]
fn control_the_usual_line_ends_of_each_body_go_back() {
    let lines = shape(SatVersion::V4_0);
    assert_none(
        &[
            wrong_with("first, two bytes", Place::First, &joined(&lines, "\r\n")),
            wrong_with("second, one byte", Place::Second, &joined(&lines, "\n")),
        ]
        .concat(),
    );
}

/// Where the text is not the one that was read, or not in the format it was
/// read in, each line ends as the format has it.
fn wrong_with_new_text(place: Place) -> Vec<String> {
    let lines = shape(SatVersion::V4_0);
    let mut other = lines.clone();
    other.last_mut().expect("lines").push_str(" other");
    let mut changed = lines.clone();
    changed.last_mut().expect("lines").push_str(" changed");
    let mut wrong = Vec::new();
    let mut hold = |what: &str, document: &CadDocument, handle: Handle, lines: &[String]| {
        let file = write(document);
        if !holds(&Records::of(&file), handle, &enciphered(&joined(lines, "\r\n"))) {
            wrong.push(format!("{what}, {place:?}: the lines do not end with two bytes"));
        }
    };
    for version in OLDER {
        for kind in KINDS {
            let (first, second) = match place {
                Place::First => (&other, &lines),
                Place::Second => (&lines, &other),
            };
            let (document, handle) = made(version, kind, &text_of(first), Some(&text_of(second)));
            hold(&format!("{version:?}, {kind}, made"), &document, handle, &other);
            let (file, handle) = file_with(version, kind, place, &joined(&other, "\n"));
            for reading in READINGS {
                let what = format!("{version:?}, {kind}, {reading:?}");
                let mut document = read(&file, reading);
                body(&mut document, handle, place).sat_data = text_of(&changed);
                hold(&format!("{what}, changed"), &document, handle, &changed);
                let mut document = read(&file, reading);
                document.version = if version == AC1014 { AC1015 } else { AC1014 };
                hold(&format!("{what}, in the other format"), &document, handle, &other);
            }
        }
    }
    wrong
}

#[test]
fn a_new_text_of_a_second_body_ends_its_lines_with_two_bytes() {
    assert_none(&wrong_with_new_text(Place::Second));
}

#[test]
fn control_a_new_text_of_a_first_body_ends_its_lines_with_two_bytes() {
    assert_none(&wrong_with_new_text(Place::First));
}

/// From AC1018 on a second body that is text is written as before.
#[test]
fn control_a_newer_format_keeps_one_byte() {
    let text = text_of(&shape(SatVersion::V4_0));
    for version in [AC1018, AC1021, AC1024, AC1027, AC1032] {
        for kind in KINDS {
            let (document, handle) = made(version, kind, &text, Some(&text));
            let file = write(&document);
            let one = enciphered(text.as_bytes());
            assert!(holds(&Records::of(&file), handle, &one), "{version:?}, {kind}: one byte at each line end");
            for reading in READINGS {
                let written = own(&write(&read(&file, reading)), handle);
                assert!(own(&file, handle) == written, "{version:?}, {kind}, {reading:?}: its own data");
            }
            // Without its stored bytes a record is made anew, and the bit
            // before the second body goes back as it always did.
            let behind = behind_the_bit(text.as_bytes());
            let with_bit = with_bit_set(&file, handle, &behind);
            for reading in READINGS {
                let what = format!("{version:?}, {kind}, {reading:?}");
                for source in [&file, &with_bit] {
                    let written = own(&write(&read_without_bytes(source, reading)), handle);
                    assert!(own(&file, handle) == written, "{what}: its own data, made anew");
                }
            }
        }
    }
}

/// The drawing's other entity with a body.
fn beside(document: &CadDocument, handle: Handle) -> Handle {
    let is_other = |entity: &&EntityType| {
        entity.common().handle != handle
            && matches!(
                entity,
                EntityType::Solid3D(_) | EntityType::Region(_) | EntityType::Body(_) | EntityType::Surface(_)
            )
    };
    document.entities().find(is_other).expect("two entities with bodies").common().handle
}

/// A file with two entities that have two bodies each. A body of the first has
/// lines that end with one byte, and a second body the bit before it set.
fn file_with_two(version: DxfVersion, kind: &str, place: Place, lines: &[String]) -> (Vec<u8>, Handle) {
    let usual = text_of(&shape(SatVersion::V4_0));
    let text = joined(lines, "\n");
    let (file, handle) = file_of(&format!("{version:?}, {kind}, {place:?}"), &text, |filling| {
        let (mut document, handle) = match place {
            Place::First => made(version, kind, filling, Some(&usual)),
            Place::Second => made(version, kind, &usual, Some(filling)),
        };
        document.add_entity(entity(kind, bodies(&usual, Some(&usual)))).expect("add");
        (document, handle)
    });
    match place {
        Place::First => (file, handle),
        Place::Second => (with_bit_set(&file, handle, &behind_the_bit(&text)), handle),
    }
}

/// Put `new` in this place. A first body keeps the second one it had.
fn put(document: &mut CadDocument, handle: Handle, place: Place, mut new: AcisData) {
    let old = body(document, handle, place);
    new.extra_acis_data = old.extra_acis_data.take();
    *old = new;
}

/// How a body was stored counts in the record, the place and the format it was
/// read from. Put elsewhere it is a new one.
#[test]
fn a_body_put_elsewhere_is_a_new_one_there() {
    let mut lines = shape(SatVersion::V4_0);
    lines.last_mut().expect("lines").push_str(" taken");
    let mut wrong = Vec::new();
    for (version, other_version) in [(AC1014, AC1015), (AC1015, AC1014)] {
        for kind in KINDS {
            for (place, other_place) in [(Place::First, Place::Second), (Place::Second, Place::First)] {
                let (file, handle) = file_with_two(version, kind, place, &lines);
                let (other_file, other_handle) =
                    file_with_two(other_version, kind, place, &shape(SatVersion::V4_0));
                for reading in READINGS {
                    let what = format!("{version:?}, {kind}, {place:?}, {reading:?}");
                    let source = read(&file, reading);
                    let taken = body(&mut source.clone(), handle, place).clone();
                    let mut hold = |case: &str, document: &CadDocument, handle: Handle, place: Place| {
                        if !is_new_there(&write(document), handle, place, &lines) {
                            wrong.push(format!("{what}, {case}: it goes back as it was read"));
                        }
                    };

                    let mut document = source.clone();
                    let other = beside(&document, handle);
                    put(&mut document, other, place, taken.clone());
                    hold("another record", &document, other, place);
                    assert!(
                        own(&file, handle) == own(&write(&document), handle),
                        "{what}: the body in its own place goes back as it was read"
                    );

                    let mut document = source.clone();
                    put(&mut document, handle, other_place, taken.clone());
                    hold("the other place", &document, handle, other_place);

                    let mut document = read(&file, reading);
                    put(&mut document, handle, place, taken.clone());
                    hold("the same drawing read again", &document, handle, place);

                    let mut document = read(&other_file, reading);
                    put(&mut document, other_handle, place, taken.clone());
                    hold("a drawing of the other format", &document, other_handle, place);

                    let mut seen = None;
                    let document = read_visiting(&file, reading, |_, mut entity| {
                        let at = entity.common().handle;
                        if at != handle && at != other {
                            return Some(entity);
                        }
                        let first = first_body(&mut entity);
                        let body = match place {
                            Place::First => first,
                            Place::Second => first.extra_acis_data.as_deref_mut().expect("a second body"),
                        };
                        if at == handle {
                            seen = Some(body.clone());
                        } else {
                            let mut new = seen.clone().expect("the first entity comes first");
                            new.extra_acis_data = body.extra_acis_data.take();
                            *body = new;
                        }
                        Some(entity)
                    });
                    hold("another record, by a visitor", &document, other, place);
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The same for a profile that is a body: it stands in a place of its own.
#[test]
fn a_profile_that_is_a_body_keeps_the_bit_in_its_own_place() {
    let sab = |size: f64| {
        let mut document = build_box([0.0; 3], size, size, size);
        document.header = SatHeader::with_version(SatVersion::V4_0);
        SabWriter::write(&document)
    };
    let (sweep, path) = (sab(2.0), sab(3.0));
    // The version 2 stands before a binary body, which ends itself.
    let behind = |sab: &[u8]| format!("0100000010{}", as_bits(sab));
    for version in OLDER {
        let mut surface = Surface::new(SurfaceKind::Swept);
        let SurfaceData::Swept { sweep_entity, path_entity, .. } = &mut surface.surface_data else {
            panic!("a swept surface")
        };
        *sweep_entity = Some(EmbeddedEntity::Body { type_code: 15, acis_data: AcisData::from_sab(sweep.clone()) });
        *path_entity = Some(EmbeddedEntity::Body { type_code: 15, acis_data: AcisData::from_sab(path.clone()) });
        surface.acis_data = bodies(&text_of(&shape(SatVersion::V4_0)), None);
        let mut document = CadDocument::with_version(version);
        let handle = document.add_entity(EntityType::Surface(Box::new(surface))).expect("add");
        let file = with_bit_set(&write(&document), handle, &behind(&sweep));
        for reading in READINGS {
            let mut document = read(&file, reading);
            assert!(own(&file, handle) == own(&write(&document), handle), "{version:?}, {reading:?}: as it was read");
            let Some(EntityType::Surface(surface)) = document.get_entity_mut(handle) else { panic!("the surface") };
            let SurfaceData::Swept { sweep_entity, path_entity, .. } = &mut surface.surface_data else {
                panic!("a swept surface")
            };
            std::mem::swap(sweep_entity, path_entity);
            let file = write(&document);
            for sab in [&sweep, &path] {
                assert!(
                    holds_bits(&Records::of(&file), handle, &format!("0{}", behind(sab))),
                    "{version:?}, {reading:?}: no bit is set for a body in another place"
                );
            }
        }
    }
}

/// A surface that is made from these curves, a body among them.
fn made_from(kind: SurfaceKind, (mut profiles, guides, path): Lists) -> Surface {
    let usual = text_of(&shape(SatVersion::V4_0));
    let mut surface = Surface::new(kind);
    surface.acis_data = bodies(&usual, Some(&usual));
    match &mut surface.surface_data {
        SurfaceData::Swept { sweep_entity, path_entity, .. } => {
            (*sweep_entity, *path_entity) = (profiles.pop(), path);
        }
        SurfaceData::Lofted { cross_section_entities, guide_entities, path_entity, .. } => {
            (*cross_section_entities, *guide_entities, *path_entity) = (profiles, guides, path);
        }
        _ => panic!("a surface of another kind"),
    }
    surface
}

/// The curves of a surface: its profiles, its guides and its path.
type Lists = (Vec<EmbeddedEntity>, Vec<EmbeddedEntity>, Option<EmbeddedEntity>);

fn lists_of(surface: Surface) -> Lists {
    match surface.surface_data {
        SurfaceData::Swept { sweep_entity, path_entity, .. } => {
            (sweep_entity.into_iter().collect(), Vec::new(), path_entity)
        }
        SurfaceData::Lofted { cross_section_entities, guide_entities, path_entity, .. } => {
            (cross_section_entities, guide_entities, path_entity)
        }
        _ => panic!("a surface of another kind"),
    }
}

fn sab() -> Vec<u8> {
    let mut document = build_box([0.0; 3], 2.0, 3.0, 4.0);
    document.header = SatHeader::with_version(SatVersion::V4_0);
    SabWriter::write(&document)
}

/// The surface that is read, what a caller does with its curves, and whether the
/// body among them then stands where it stood.
type Case = (&'static str, SurfaceKind, Lists, fn(&mut Lists), bool);

/// The body has the bit before it set in the file. A save unchanged gives the
/// surface's own data back, and one of the changed surface has the bit where the
/// body stands in its place.
fn wrong_with_moved(cases: &[Case]) -> Vec<String> {
    // The version 2 stands before a binary body, which ends itself.
    let behind = format!("0100000010{}", as_bits(&sab()));
    let mut wrong = Vec::new();
    for version in OLDER {
        for (case, kind, lists, change, stays) in cases {
            let surface = made_from(*kind, lists.clone());
            let mut document = CadDocument::with_version(version);
            let handle = document.add_entity(EntityType::Surface(Box::new(surface))).expect("add");
            let file = with_bit_set(&write(&document), handle, &behind);
            for reading in READINGS {
                let what = format!("{version:?}, {reading:?}, {case}");
                let mut document = read(&file, reading);
                if own(&file, handle) != own(&write(&document), handle) {
                    wrong.push(format!("{what}: unchanged, its own data are other"));
                }
                let Some(EntityType::Surface(surface)) = document.get_entity_mut(handle) else {
                    panic!("the surface")
                };
                let mut lists = lists_of((**surface).clone());
                change(&mut lists);
                surface.surface_data = made_from(*kind, lists).surface_data;
                let file = write(&document);
                let bit = u8::from(*stays);
                if !holds_bits(&Records::of(&file), handle, &format!("{bit}{behind}")) {
                    wrong.push(format!("{what}: the bit before the body is not {bit}"));
                }
            }
        }
    }
    wrong
}

fn body_among_curves() -> EmbeddedEntity {
    EmbeddedEntity::Body { type_code: 15, acis_data: AcisData::from_sab(sab()) }
}

/// A body's place is the list and the number in it, whatever stands in the
/// others: moved to where a curve stood, or nothing, it is a new one there. In
/// each case it is the surface's only such body before and after.
#[test]
fn a_body_moved_among_the_curves_of_a_surface_is_a_new_one_there() {
    use SurfaceKind::{Lofted, Swept};
    let body = body_among_curves;
    let two = || vec![circle(0.0, 2.0), circle(5.0, 4.0)];
    assert_none(&wrong_with_moved(&[
        (
            "a sweep's profile exchanged with the curve of its path",
            Swept,
            (vec![body()], vec![], Some(circle(0.0, 2.0))),
            |(profiles, _, path)| std::mem::swap(&mut profiles[0], path.as_mut().expect("a path")),
            false,
        ),
        (
            "a sweep's profile moved to the empty path",
            Swept,
            (vec![body()], vec![], None),
            |(profiles, _, path)| *path = profiles.pop(),
            false,
        ),
        (
            "a loft's section moved behind a curve",
            Lofted,
            (vec![body(), circle(5.0, 4.0)], vec![], None),
            |(sections, _, _)| sections.swap(0, 1),
            false,
        ),
        (
            "a loft's section moved by a curve put before it",
            Lofted,
            (vec![body(), circle(5.0, 4.0)], vec![], None),
            |(sections, _, _)| sections.insert(0, circle(0.0, 2.0)),
            false,
        ),
        (
            "a loft's section moved to its guides",
            Lofted,
            ([two(), vec![body()]].concat(), vec![], None),
            |(sections, guides, _)| guides.extend(sections.pop()),
            false,
        ),
        (
            "a loft's guide moved to its path",
            Lofted,
            (two(), vec![body()], None),
            |(_, guides, path)| *path = guides.pop(),
            false,
        ),
        (
            "a loft's path exchanged with a section",
            Lofted,
            (two(), vec![], Some(body())),
            |(sections, _, path)| std::mem::swap(&mut sections[0], path.as_mut().expect("a path")),
            false,
        ),
    ]));
}

/// In its own place it keeps the bit, also where the lists have another curve or
/// one more.
#[test]
fn control_a_body_among_curves_keeps_its_place() {
    use SurfaceKind::{Lofted, Swept};
    let body = body_among_curves;
    assert_none(&wrong_with_moved(&[
        ("a sweep, nothing changed", Swept, (vec![body()], vec![], Some(circle(0.0, 2.0))), |_| {}, true),
        ("a sweep, its path taken out", Swept, (vec![body()], vec![], Some(circle(0.0, 2.0))), |lists| lists.2 = None, true),
        ("a sweep, a body as its path", Swept, (vec![circle(0.0, 2.0)], vec![], Some(body())), |_| {}, true),
        ("a loft, nothing changed", Lofted, (vec![circle(0.0, 2.0), body()], vec![], None), |_| {}, true),
        (
            "a loft, one more section behind the body",
            Lofted,
            (vec![circle(0.0, 2.0), body()], vec![], None),
            |(sections, _, _)| sections.push(circle(5.0, 4.0)),
            true,
        ),
        (
            "a loft, a section before its guide",
            Lofted,
            (vec![circle(0.0, 2.0), circle(5.0, 4.0)], vec![body()], None),
            |(sections, _, _)| sections.insert(0, circle(-5.0, 1.0)),
            true,
        ),
    ]));
}

/// A body that a caller makes or changes has the bit before it not set, also
/// where the one it takes the place of had it.
#[test]
fn a_replacement_has_no_bit_set() {
    let lines = shape(SatVersion::V4_0);
    let mut changed = lines.clone();
    changed.last_mut().expect("lines").push_str(" changed");
    let mut wrong = Vec::new();
    for version in OLDER {
        for kind in KINDS {
            let (file, handle) = file_with_two(version, kind, Place::Second, &lines);
            for reading in READINGS {
                let source = read(&file, reading);
                for (case, lines) in [("the same text", &lines), ("another text", &changed)] {
                    let mut document = source.clone();
                    put(&mut document, handle, Place::Second, AcisData::from_sat(&text_of(lines)));
                    if !is_new_there(&write(&document), handle, Place::Second, lines) {
                        wrong.push(format!("{version:?}, {kind}, {reading:?}, {case}: it is not written as a new one"));
                    }
                }
                let mut document = source.clone();
                body(&mut document, handle, Place::Second).sat_data = text_of(&changed);
                if !is_new_there(&write(&document), handle, Place::Second, &changed) {
                    wrong.push(format!("{version:?}, {kind}, {reading:?}, changed: it is not written as a new one"));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// A second body's text keeps its letters beyond ASCII, also where it is new.
#[test]
fn a_new_text_of_a_second_body_keeps_its_letters() {
    let lines = shape(SatVersion::V4_0);
    let mut lettered = lines.clone();
    lettered.last_mut().expect("lines").push_str(" gr\u{fc}n \u{5e9}");
    let mut wrong = Vec::new();
    let mut hold = |what: String, document: &CadDocument, handle: Handle| {
        let file = write(document);
        if !is_new_there(&file, handle, Place::Second, &lettered) {
            wrong.push(format!("{what}: the bytes of the text"));
        }
        for reading in READINGS {
            if body(&mut read(&file, reading), handle, Place::Second).sat_data != text_of(&lettered) {
                wrong.push(format!("{what}, {reading:?}: the text as it is read again"));
            }
        }
    };
    for (version, other_version) in [(AC1014, AC1015), (AC1015, AC1014)] {
        for kind in KINDS {
            let (document, handle) = made(version, kind, &text_of(&lines), Some(&text_of(&lettered)));
            hold(format!("{version:?}, {kind}, made"), &document, handle);
            let (file, handle) = file_with(version, kind, Place::Second, &joined(&lettered, "\n"));
            let (plain, plain_handle) = file_with(version, kind, Place::Second, &joined(&lines, "\r\n"));
            for reading in READINGS {
                let what = format!("{version:?}, {kind}, {reading:?}");
                let mut document = read(&plain, reading);
                body(&mut document, plain_handle, Place::Second).sat_data = text_of(&lettered);
                hold(format!("{what}, changed"), &document, plain_handle);
                let mut document = read(&file, reading);
                let mut copy = document.get_entity(handle).expect("entity").clone();
                copy.common_mut().handle = Handle::NULL;
                let copied = document.add_entity(copy).expect("add");
                hold(format!("{what}, copied"), &document, copied);
                let mut document = read(&file, reading);
                document.version = other_version;
                hold(format!("{what}, in the other format"), &document, handle);
            }
        }
    }
    assert_none(&wrong);
}

/// The name under which a save keeps a copy of a loft's profiles beside it.
const COPY: &str = "CADCODEC_LOFT_CURVES_V1";
/// The product that the first body of a region kept as a profile names.
const PRODUCT: &str = "a region kept as a profile";

/// A file with a loft whose first profile is a region that has a second body
/// with this text, and without a copy of the profiles that a read would find.
fn file_with_region_profile(version: DxfVersion, text: &[u8]) -> (Vec<u8>, Handle) {
    let usual = text_of(&shape(SatVersion::V4_0));
    let mut named: SatDocument = build_sphere([1.0, 2.0, 3.0], 2.0);
    named.header = SatHeader::with_version(SatVersion::V4_0);
    named.header.product_id = PRODUCT.to_owned();
    let named = named.to_sat_string();
    let (file, handle) = file_of(&format!("{version:?}, a region as a profile"), text, |filling| {
        let mut region = Region::new();
        region.acis_data = bodies(&named, Some(filling));
        let mut surface = Surface::new(SurfaceKind::Lofted);
        let SurfaceData::Lofted { cross_section_entities, .. } = &mut surface.surface_data else {
            panic!("a loft")
        };
        cross_section_entities.extend([EmbeddedEntity::Region(region), circle(5.0, 4.0)]);
        surface.acis_data = bodies(&usual, Some(&usual));
        let mut document = CadDocument::with_version(version);
        let handle = document.add_entity(EntityType::Surface(Box::new(surface))).expect("add");
        (document, handle)
    });
    let document = read(&file, Reading::Ordinary);
    let dictionary = document.get_entity(handle).expect("loft").common().xdictionary_handle.expect("dictionary");
    let record = Records::of(&file).bytes(dictionary.value()).to_vec();
    let hidden = COPY.replace("V1", "V0");
    let record = with_bits(&record, &letters(version, COPY), &letters(version, &hidden));
    (with_changed(&file, &[(dictionary.value(), record)]), handle)
}

/// The records that hold the region's first body as text, which a region
/// written for a later format does not have.
fn with_region_as_text(file: &[u8]) -> Vec<u64> {
    let records = Records::of(file);
    let name = enciphered(PRODUCT.as_bytes());
    records.index.keys().copied().filter(|handle| holds(&records, Handle::from(*handle), &name)).collect()
}

/// A region kept as a profile is read as one where a save gives its bytes back,
/// and as bytes elsewhere: with one byte at each line end of its second body,
/// and not with two. What a save makes of it follows from that.
#[test]
fn a_region_kept_as_a_profile_is_read_as_before() {
    let lines = shape(SatVersion::V4_0);
    let mut wrong = Vec::new();
    for version in OLDER {
        for (end, is_region) in [("\n", true), ("\r\n", false)] {
            let (file, handle) = file_with_region_profile(version, &joined(&lines, end));
            for reading in READINGS {
                let what = format!("{version:?}, {end:?}, {reading:?}");
                let mut document = read(&file, reading);
                let Some(EntityType::Surface(surface)) = document.get_entity(handle) else { panic!("the loft") };
                let SurfaceData::Lofted { cross_section_entities, .. } = &surface.surface_data else {
                    panic!("a loft")
                };
                let is_read = match &cross_section_entities[0] {
                    EmbeddedEntity::Region(_) => true,
                    EmbeddedEntity::Unknown { .. } => false,
                    other => panic!("{what}: {other:?}"),
                };
                if is_read != is_region {
                    wrong.push(format!("{what}: read as a region: {is_read}"));
                }

                let same = write(&document);
                let as_text = with_region_as_text(&same);
                if !as_text.contains(&handle.value()) {
                    wrong.push(format!("{what}: the profile is another one in the loft"));
                }
                // An ordinary save keeps the profiles beside the loft as well,
                // in the form of a later format.
                let copies = usize::from(!is_region && reading == Reading::Ordinary);
                if as_text.len() != 1 + copies {
                    wrong.push(format!("{what}: {} copies with the old bytes", as_text.len() - 1));
                }
                let (source, written) = (own(&file, handle), own(&same, handle));
                if source != written {
                    wrong.push(format!("{what}: the loft's own data"));
                }

                for later in [AC1018, AC1024, AC1032] {
                    document.version = later;
                    let is_as_text = with_region_as_text(&write(&document)).contains(&handle.value());
                    if is_as_text == is_region {
                        wrong.push(format!("{what}, saved as {later:?}: the old bytes stand in the loft: {is_as_text}"));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}
