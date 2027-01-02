//! A drawing of a format before AC1018 is read as it is stored only if a save
//! gives every record that can hold a body back with the data it has in the
//! file: a solid, a region, a body, a surface, a step of a solid's history.
//!
//! There a save makes such a record anew, but for the steps of a history that
//! hold whole curves: these go back by their bytes while nobody changes them. Of
//! these a loft is made anew where the reading puts a path in the place of its
//! own, that of the record which the library keeps beside it. Where a new record
//! says something in other bits, up to its references, the read is refused and
//! names the record.

#![allow(clippy::string_slice, reason = "the texts that are cut are made of zeros and ones")]

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/own_bits.rs"]
mod own_bits;

use acadrust::entities::acis::primitives::build_sphere;
use acadrust::entities::acis::{SatHeader, SatVersion};
use acadrust::entities::solid3d::{Body, Region, Solid3D};
use acadrust::entities::{AcisData, EmbeddedEntity, Line, Surface, SurfaceKind, Text};
use acadrust::io::dwg::dwg_stream_readers::object_reader::DwgObjectReader;
use acadrust::objects::{
    DynamicBlockData, DynamicBlockObject, ObjectType, SolidHistory, SolidHistoryBrep, SolidHistoryCylinder,
    SolidHistoryLoft, SolidHistoryLoftParameters, SolidHistoryNodeBase, SolidHistoryOperation, SolidHistorySweep,
};
use acadrust::{CadDocument, DwgReadOptions, DwgReader, DxfVersion, EntityType, Handle, SabWriter, Vector3};
use dwg_records::{assert_none, read, read_visiting, section, try_read, write, Reading, Records};
use own_bits::{as_bits, sealed, with_bits, with_changed, written_with_own_bits};
use std::io::Cursor;
use DxfVersion::{AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032};

const OLDER: [DxfVersion; 3] = [AC1012, AC1014, AC1015];
const BLOCK: usize = 4096;
/// The entities that hold a body, by the names of their kinds.
const KINDS: [&str; 9] = [
    "3DSOLID", "REGION", "BODY", "SURFACE", "PLANESURFACE", "EXTRUDEDSURFACE", "LOFTEDSURFACE", "REVOLVEDSURFACE",
    "SWEPTSURFACE",
];
const BREP: &str = "ACSH_BREP_CLASS";
const SWEEP: &str = "ACSH_SWEEP_CLASS";
const LOFT: &str = "ACSH_LOFT_CLASS";
/// A number that stands in a step's record once.
const MARK: f64 = 0.123_456_789;

type Made = (CadDocument, Handle);

fn entity(kind: &str, acis: AcisData) -> EntityType {
    let surface = match kind {
        "3DSOLID" => {
            let mut solid = Solid3D::new();
            solid.acis_data = acis;
            return EntityType::Solid3D(Box::new(solid));
        }
        "REGION" => {
            let mut region = Region::new();
            region.acis_data = acis;
            return EntityType::Region(Box::new(region));
        }
        "BODY" => {
            let mut body = Body::new();
            body.acis_data = acis;
            return EntityType::Body(Box::new(body));
        }
        "SURFACE" => SurfaceKind::Generic,
        "PLANESURFACE" => SurfaceKind::Plane,
        "EXTRUDEDSURFACE" => SurfaceKind::Extruded,
        "LOFTEDSURFACE" => SurfaceKind::Lofted,
        "REVOLVEDSURFACE" => SurfaceKind::Revolved,
        "SWEPTSURFACE" => SurfaceKind::Swept,
        _ => panic!("{kind}: a kind with a body"),
    };
    let mut entity = Surface::new(surface);
    entity.acis_data = acis;
    EntityType::Surface(Box::new(entity))
}

/// The text of a small shape in this release, each line with this end.
fn shape(version: SatVersion, end: &str) -> String {
    let mut document = build_sphere([1.0, 2.0, 3.0], 2.0);
    document.header = SatHeader::with_version(version);
    let text = AcisData::from_sat(&document.to_sat_string()).sat_data;
    text.lines().flat_map(|line| [line, end]).collect()
}

/// The text of a shape with many points, which stands in two blocks.
fn long_text() -> String {
    let points = (0..250).map(|n| format!("point $-1 {n} {} 0 #\r\n", n * n));
    let text: String = std::iter::once(shape(SatVersion::V4_0, "\r\n")).chain(points).collect();
    assert!(AcisData::from_sat(&text).parse_sat().is_some(), "a text that a modeler's reader takes");
    assert!((BLOCK + 256..2 * BLOCK).contains(&text.len()), "two blocks of more than 255 bytes");
    text
}

fn modeler(text: &str) -> AcisData {
    let mut acis = AcisData::from_sat(text);
    acis.wireframe_data_present = true;
    acis
}

fn made(version: DxfVersion, kind: &str, first: &str, second: Option<&str>) -> Made {
    let mut acis = modeler(first);
    acis.extra_acis_data = second.map(|second| Box::new(AcisData::from_sat(second)));
    let mut document = CadDocument::with_version(version);
    let handle = document.add_entity(entity(kind, acis)).expect("add");
    (document, handle)
}

/// A drawing with a step of a solid's history, which its root dictionary names.
fn with_step(version: DxfVersion, kind: &str, class: &str, step: SolidHistoryOperation) -> Made {
    let mut document = CadDocument::with_version(version);
    let handle = add_object(&mut document, kind, class, DynamicBlockData::SolidHistoryNode(step));
    (document, handle)
}

fn add_object(document: &mut CadDocument, kind: &str, class: &str, data: DynamicBlockData) -> Handle {
    let handle = document.allocate_handle();
    let root = document.header.named_objects_dict_handle;
    let mut object = DynamicBlockObject::new(kind, class);
    object.handle = handle;
    object.owner = root;
    object.data = data;
    document.objects.insert(handle, ObjectType::DynamicBlock(object));
    let Some(ObjectType::Dictionary(entries)) = document.objects.get_mut(&root) else { panic!("root dictionary") };
    entries.entries.push((kind.into(), handle));
    handle
}

fn brep(version: DxfVersion, text: &str) -> Made {
    let step = SolidHistoryBrep { base: SolidHistoryNodeBase::new(1), acis_data: modeler(text), ..Default::default() };
    with_step(version, BREP, "AcDbShBrep", SolidHistoryOperation::Brep(Box::new(step)))
}

/// The text as a record holds it.
fn enciphered(text: &str) -> Vec<u8> {
    text.bytes().map(|byte| if byte <= 32 { byte } else { 159 - byte }).collect()
}

/// A length in the form that a number above 255 has.
fn long(length: usize) -> String {
    format!("00{}", as_bits(&u32::try_from(length).expect("length").to_le_bytes()))
}

fn blocks(text: &[u8], first: usize) -> String {
    let (first, second) = text.split_at(first.min(text.len()));
    [first, second].iter().filter(|part| !part.is_empty()).map(|part| [long(part.len()), as_bits(part)].concat()).collect()
}

/// A file whose record has `text` for the body that `make` gives a text, byte
/// for byte, its first block of `first` bytes. It is written with a filling of
/// the same length, which then gives way.
fn file_with(text: &str, first: usize, make: impl Fn(&str) -> Made) -> (Vec<u8>, Handle) {
    let new = blocks(&enciphered(text), first);
    for end in ["\r\n", "\n"] {
        let mut filling: String = (0..text.len()).map(|n| format!("x{n:06}")).collect();
        filling.truncate(text.len() - end.len());
        let (document, handle) = make(&filling);
        let file = write(&document);
        let old = blocks(&enciphered(&[&filling, end].concat()), BLOCK);
        let records = Records::of(&file);
        let record = records.bytes(handle.value());
        if as_bits(record).contains(&old) {
            return (with_changed(&file, &[(handle.value(), with_bits(record, &old, &new))]), handle);
        }
    }
    panic!("the filling stands in the record");
}

/// A body of a release that a save in these formats turns into an older one.
fn of_a_later_release(version: DxfVersion, kind: &str) -> (Vec<u8>, Handle) {
    file_with(&shape(SatVersion::V7_0, "\r\n"), BLOCK, |text| made(version, kind, text, None))
}

fn sweep(version: DxfVersion, profile: EmbeddedEntity) -> Made {
    let step = SolidHistorySweep {
        base: SolidHistoryNodeBase::new(1),
        align_angle: MARK,
        sweep_entity: Some(profile),
        ..Default::default()
    };
    with_step(version, SWEEP, "AcDbShSweep", SolidHistoryOperation::Sweep(Box::new(step)))
}

/// The step's file with the number 256 for the way it aligns its profile, of
/// which the library keeps 255 at the most.
fn aligned_by_256((document, handle): &Made) -> Vec<u8> {
    let file = write(document);
    let marked = format!("00{}0", as_bits(&MARK.to_le_bytes()));
    let record = with_bits(
        Records::of(&file).bytes(handle.value()),
        &format!("{marked}10"),
        &format!("{marked}11"),
    );
    with_changed(&file, &[(handle.value(), record)])
}

fn region_of(text: &str) -> EmbeddedEntity {
    let mut region = Region::new();
    region.acis_data = modeler(text);
    EmbeddedEntity::Region(region)
}

fn region_profile() -> EmbeddedEntity {
    region_of(&shape(SatVersion::V4_0, "\n"))
}

/// The own data that a drawn record of this kind has, as a step keeps them for
/// a profile, under this type code.
fn as_profile(code: i32, (document, handle): &Made) -> EmbeddedEntity {
    let bits = own(&write(document), "", *handle);
    let bytes = bits.as_bytes().chunks(8).map(|byte| {
        byte.iter().enumerate().fold(0, |value, (place, bit)| value | (bit - b'0') << (7 - place))
    });
    EmbeddedEntity::Unknown { type_code: code, bit_count: bits.len(), bytes: bytes.collect() }
}

/// A region of a later release, which a save could not write to the same bits
/// and the reader keeps as bytes.
fn region_kept_as_bytes(version: DxfVersion) -> EmbeddedEntity {
    let text = shape(SatVersion::V7_0, "\r\n");
    let (file, handle) = file_with(&text, BLOCK, |text| sweep(version, region_of(text)));
    let profile = profile_of(&file, handle);
    assert!(matches!(profile, EmbeddedEntity::Unknown { type_code: 37, .. }), "{version:?}: read as {profile:?}");
    profile
}

fn shape_as(version: DxfVersion, kind: &str, code: i32) -> EmbeddedEntity {
    as_profile(code, &made(version, kind, &shape(SatVersion::V4_0, "\n"), None))
}

fn text_as_bytes(version: DxfVersion) -> EmbeddedEntity {
    let mut document = CadDocument::with_version(version);
    let handle = document.add_entity(EntityType::Text(Box::new(Text::with_value("AB", Vector3::ZERO)))).expect("add");
    as_profile(1, &(document, handle))
}

fn line(from: f64) -> EmbeddedEntity {
    EmbeddedEntity::Line(Line::from_points(Vector3::new(from, 0.0, 0.0), Vector3::new(7.25, 3.0, 0.0)))
}

/// A loft along a line, which the record of the library's own beside the step
/// has as well.
fn loft(version: DxfVersion) -> Made {
    let step = SolidHistoryLoft {
        base: SolidHistoryNodeBase::new(1),
        cross_sections: vec![line(1.0), line(2.0)],
        path_entity: Some(line(MARK)),
        parameters: Some(SolidHistoryLoftParameters { path_entity: Some(line(MARK)), ..Default::default() }),
        ..Default::default()
    };
    with_step(version, LOFT, "AcDbShLoft", SolidHistoryOperation::Loft(Box::new(step)))
}

/// A cylinder's step, and the head of a history.
fn cylinder(version: DxfVersion) -> Made {
    let step = SolidHistoryCylinder {
        base: SolidHistoryNodeBase::new(1),
        height: 5.0,
        major_radius: 2.0,
        minor_radius: 2.0,
        x_radius: 2.0,
        ..Default::default()
    };
    let step = SolidHistoryOperation::Cylinder(Box::new(step));
    let (mut document, handle) = with_step(version, "ACSH_CYLINDER_CLASS", "AcDbShCylinder", step);
    let head = SolidHistory { major: 1, history_node_id: 1, ..Default::default() };
    add_object(&mut document, "ACSH_HISTORY_CLASS", "AcDbShHistory", DynamicBlockData::SolidHistory(head));
    (document, handle)
}

/// The step beside a surface, whose class the drawing then has.
fn beside_a_surface(version: DxfVersion, profile: EmbeddedEntity) -> Made {
    let (mut document, handle) = sweep(version, profile);
    let surface = entity("PLANESURFACE", modeler(&shape(SatVersion::V4_0, "\n")));
    document.add_entity(surface).expect("add");
    (document, handle)
}

fn surface_class(file: &[u8]) -> i32 {
    let document = read(file, Reading::Ordinary);
    i32::from(document.classes.get_by_name("PLANESURFACE").expect("the surface's class").class_number)
}

/// Steps with a body that is kept as bytes: a region, a solid, a body and a
/// surface.
fn steps_with_bytes(version: DxfVersion) -> Vec<(&'static str, Made)> {
    let region = region_kept_as_bytes(version);
    let number = surface_class(&write(&beside_a_surface(version, region.clone()).0));
    let surface = beside_a_surface(version, shape_as(version, "PLANESURFACE", number));
    assert_eq!(surface_class(&write(&surface.0)), number, "{version:?}: the class keeps its number");
    vec![
        ("a region", sweep(version, region)),
        ("a solid", sweep(version, shape_as(version, "3DSOLID", 38))),
        ("a body", sweep(version, shape_as(version, "BODY", 39))),
        ("a surface", surface),
    ]
}

fn body_profile() -> EmbeddedEntity {
    let mut body = build_sphere([1.0, 2.0, 3.0], 2.0);
    body.header = SatHeader::with_version(SatVersion::V4_0);
    EmbeddedEntity::Body { type_code: 37, acis_data: AcisData::from_sab(SabWriter::write(&body)) }
}

/// The profile that the step was read with.
fn profile_of(file: &[u8], handle: Handle) -> EmbeddedEntity {
    match read(file, Reading::Ordinary).objects.get(&handle) {
        Some(ObjectType::DynamicBlock(object)) => match &object.data {
            DynamicBlockData::SolidHistoryNode(SolidHistoryOperation::Sweep(step)) => step.sweep_entity.clone(),
            _ => None,
        },
        _ => None,
    }
    .expect("the step is read with its profile")
}

/// The record's own data: all behind the common values, up to the references.
fn own(file: &[u8], kind: &str, handle: Handle) -> String {
    let records = Records::of(file);
    let objects =
        DwgObjectReader::new(section(file, "AcDb:AcDbObjects"), records.version, Default::default()).expect("records");
    let (code, mut bits) = objects.read_record_at(records.index[&handle.value()]).expect("record");
    if kind.starts_with("ACSH") {
        objects.read_common_non_entity_data(&mut bits, code);
    } else {
        objects.read_common_entity_data(&mut bits, code);
    }
    let own = (0..bits.main_remaining_bits()).map(|_| if bits.read_bit() { '1' } else { '0' }).collect();
    bits.check_error().expect("own data");
    own
}

/// What is wrong where the drawing has to be refused over this record.
fn not_refused(
    what: &str,
    file: &[u8],
    answer: Result<CadDocument, String>,
    kind: &str,
    handle: Handle,
) -> Option<String> {
    // Asked of the bits themselves, after a reading that refuses nothing here.
    let saved = write(&read(file, Reading::Ordinary));
    assert!(own(file, kind, handle) != own(&saved, kind, handle), "{what}: a save writes the same own data");
    let named = format!("record {:#X} can hold a body and would be written with other own data", handle.value());
    match answer {
        Ok(_) => Some(format!("{what}: read, and a save writes other own data")),
        Err(error) if error.contains(kind) && error.contains(&named) => None,
        Err(error) => Some(format!("{what}: refused for something else: {error}")),
    }
}

fn not_read(what: &str, file: &[u8]) -> Option<String> {
    try_read(file, Reading::Stored).err().map(|error| format!("{what}: {error}"))
}

#[test]
fn a_drawing_is_refused_where_a_save_writes_a_body_of_another_release() {
    let mut wrong = Vec::new();
    for version in OLDER {
        for kind in KINDS {
            let (file, handle) = of_a_later_release(version, kind);
            let what = format!("{version:?}, {kind}");
            wrong.extend(not_refused(&what, &file, try_read(&file, Reading::Stored), kind, handle));
            let options = DwgReadOptions::default().without_roundtrip_data();
            let mut reader =
                DwgReader::from_stream_with_options(Cursor::new(&file[..]), options).with_stored_form();
            let answer = reader.read().map_err(|error| error.to_string());
            wrong.extend(not_refused(&format!("{what}, without bytes"), &file, answer, kind, handle));
        }
    }
    assert_none(&wrong);
}

/// A save cuts a text into blocks of 4096 bytes, however it was cut.
#[test]
fn a_drawing_is_refused_where_a_save_cuts_the_text_of_a_body_otherwise() {
    let text = long_text();
    let other = shape(SatVersion::V4_0, "\n");
    let mut wrong = Vec::new();
    for version in OLDER {
        for kind in KINDS {
            for place in ["first", "second"] {
                let (file, handle) = file_with(&text, text.len() - BLOCK, |text| match place {
                    "first" => made(version, kind, text, Some(&other)),
                    _ => made(version, kind, &other, Some(text)),
                });
                let what = format!("{version:?}, {kind}, {place} body");
                wrong.extend(not_refused(&what, &file, try_read(&file, Reading::Stored), kind, handle));
            }
        }
    }
    assert_none(&wrong);
}

#[test]
fn a_drawing_is_refused_over_a_step_of_a_history_that_is_a_body() {
    let mut wrong = Vec::new();
    for version in OLDER {
        let (file, handle) = file_with(&shape(SatVersion::V7_0, "\r\n"), BLOCK, |text| brep(version, text));
        let what = format!("{version:?}, a body");
        wrong.extend(not_refused(&what, &file, try_read(&file, Reading::Stored), BREP, handle));
    }
    assert_none(&wrong);
}

/// What is wrong where a step does not go back as the file has it.
fn not_as_it_was(what: &str, file: &[u8], kind: &str, handle: Handle) -> Vec<String> {
    let readings = [Reading::Ordinary, Reading::Stored].into_iter();
    readings
        .filter_map(|reading| match try_read(file, reading) {
            Ok(document) if own(&write(&document), kind, handle) == own(file, kind, handle) => None,
            Ok(_) => Some(format!("{what}, {reading:?}: a save writes other own data")),
            Err(error) => Some(format!("{what}, {reading:?}: {error}")),
        })
        .collect()
}

/// A sweep holds its profile as the library reads it or as bytes, and a number
/// that the library has no place for. A save copies the record.
#[test]
fn a_sweep_goes_back_as_it_was_whatever_it_holds() {
    let mut wrong = Vec::new();
    for version in OLDER {
        let mut steps = vec![
            ("a region", sweep(version, region_profile())),
            ("a profile", sweep(version, body_profile())),
            ("a line", sweep(version, line(1.0))),
            ("a text", sweep(version, text_as_bytes(version))),
        ];
        steps.extend(steps_with_bytes(version));
        for (profile, made) in steps {
            let file = aligned_by_256(&made);
            wrong.extend(not_as_it_was(&format!("{version:?}, {profile}"), &file, SWEEP, made.1));
        }
    }
    assert_none(&wrong);
}

/// A loft whose record has another line for its path than the library's own record
/// beside it. The reading puts the line of that one in its place.
fn along_another_line(version: DxfVersion) -> (Vec<u8>, Handle) {
    let (document, handle) = loft(version);
    let file = write(&document);
    let [old, new] = [MARK, 0.223_456_789].map(|number: f64| as_bits(&number.to_le_bytes()));
    let record = with_bits(Records::of(&file).bytes(handle.value()), &old, &new);
    (with_changed(&file, &[(handle.value(), record)]), handle)
}

#[test]
fn a_drawing_is_refused_over_a_loft_along_another_line() {
    let mut wrong = Vec::new();
    for version in OLDER {
        let (file, handle) = along_another_line(version);
        let what = format!("{version:?}, a loft along another line");
        wrong.extend(not_refused(&what, &file, try_read(&file, Reading::Stored), LOFT, handle));
    }
    assert_none(&wrong);
}

#[test]
fn control_a_step_that_holds_no_body_and_goes_back_is_not_refused() {
    let mut wrong = Vec::new();
    for version in OLDER {
        for (what, made) in [
            ("a cylinder and a history's head", cylinder(version)),
            ("a line", sweep(version, line(1.0))),
            ("a text", sweep(version, text_as_bytes(version))),
            ("a loft along a line", loft(version)),
        ] {
            wrong.extend(not_read(&format!("{version:?}, {what}"), &write(&made.0)));
        }
    }
    assert_none(&wrong);
}

#[test]
fn control_a_step_whose_body_goes_back_as_bytes_is_not_refused() {
    let mut wrong = Vec::new();
    for version in OLDER {
        for (body, made) in steps_with_bytes(version) {
            wrong.extend(not_read(&format!("{version:?}, {body}"), &write(&made.0)));
        }
    }
    assert_none(&wrong);
}

#[test]
fn control_a_body_that_goes_back_as_read_is_not_refused() {
    let mut wrong = Vec::new();
    for version in OLDER {
        for (what, text) in [
            ("the usual text", shape(SatVersion::V4_0, "\r\n")),
            ("a later release, one byte at each line end", shape(SatVersion::V7_0, "\n")),
        ] {
            for kind in KINDS {
                let (file, _) = file_with(&text, BLOCK, |text| made(version, kind, text, None));
                wrong.extend(not_read(&format!("{version:?}, {kind}, {what}"), &file));
            }
            let (file, _) = file_with(&text, BLOCK, |text| brep(version, text));
            wrong.extend(not_read(&format!("{version:?}, a step, {what}"), &file));
        }
        for profile in [region_profile(), body_profile()] {
            wrong.extend(not_read(&format!("{version:?}, {profile:?}"), &write(&sweep(version, profile.clone()).0)));
        }
    }
    assert_none(&wrong);
}

/// The bits that fill a record's last byte stand behind its references, and a
/// save sets its own.
#[test]
fn control_another_filling_of_the_last_byte_is_not_refused() {
    let text = shape(SatVersion::V4_0, "\n");
    let mut wrong = Vec::new();
    for version in OLDER {
        let mut filled = 0;
        for kind in KINDS {
            let (mut document, handle) = made(version, kind, &text, None);
            let plain = write(&document);
            let file = written_with_own_bits(&mut document, &[handle]);
            if file == plain {
                continue;
            }
            filled += 1;
            match try_read(&file, Reading::Stored) {
                Ok(document) => {
                    let (source, written) = (Records::of(&file), Records::of(&write(&document)));
                    let (source, written) = (source.bytes(handle.value()), written.bytes(handle.value()));
                    assert_ne!(source, written, "{version:?}, {kind}: a save fills the byte otherwise");
                }
                Err(error) => wrong.push(format!("{version:?}, {kind}: {error}")),
            }
        }
        assert!(filled > 0, "{version:?}: no record has a last byte to fill");
    }
    assert_none(&wrong);
}

/// The layer named by a reference of another code, which names the same.
#[test]
fn control_a_reference_in_another_form_is_not_refused() {
    let text = shape(SatVersion::V4_0, "\n");
    let mut wrong = Vec::new();
    for version in OLDER {
        for kind in KINDS {
            let (document, handle) = made(version, kind, &text, None);
            let file = write(&document);
            let records = Records::of(&file);
            let record = records.bytes(handle.value());
            let bits = as_bits(&record[..record.len() - 2]);
            // The length of the record stands before its data.
            let mut at = 16 + usize::try_from(records.drawn(handle.value()).1.handle_start()).expect("references");
            while &bits[at..at + 4] != "0101" {
                at += 8 + 8 * usize::from_str_radix(&bits[at + 4..at + 8], 2).expect("length");
            }
            let changed = [&bits[..at], "0100", &bits[at + 4..]].concat();
            let mut changed: Vec<u8> = (0..changed.len() / 8)
                .map(|byte| u8::from_str_radix(&changed[byte * 8..byte * 8 + 8], 2).expect("bits"))
                .collect();
            changed.extend([0; 2]);
            let file = with_changed(&file, &[(handle.value(), sealed(changed))]);
            match try_read(&file, Reading::Stored) {
                Ok(document) => {
                    let written = Records::of(&write(&document));
                    assert_eq!(written.bytes(handle.value()), record, "{version:?}, {kind}: a save has its own form");
                }
                Err(error) => wrong.push(format!("{version:?}, {kind}: {error}")),
            }
        }
    }
    assert_none(&wrong);
}

/// A save writes this loft otherwise in the newer formats as well, and the drawing
/// is read all the same.
#[test]
fn control_a_newer_format_is_not_asked() {
    let mut wrong = Vec::new();
    for version in [AC1018, AC1021, AC1024, AC1027, AC1032] {
        let (file, handle) = along_another_line(version);
        match try_read(&file, Reading::Stored) {
            Ok(document) => {
                let written = own(&write(&document), LOFT, handle);
                assert!(own(&file, LOFT, handle) != written, "{version:?}: a save writes the step otherwise");
            }
            Err(error) => wrong.push(format!("{version:?}: {error}")),
        }
    }
    assert_none(&wrong);
}

#[test]
fn control_an_ordinary_read_and_one_with_a_visitor_are_not_asked() {
    for version in OLDER {
        for kind in KINDS {
            let (file, handle) = of_a_later_release(version, kind);
            let documents = [
                read(&file, Reading::Ordinary),
                read_visiting(&file, Reading::Ordinary, |_, entity| Some(entity)),
                read_visiting(&file, Reading::Stored, |_, entity| Some(entity)),
            ];
            for document in documents {
                let written = own(&write(&document), kind, handle);
                assert!(own(&file, kind, handle) != written, "{version:?}, {kind}: a save writes the body otherwise");
            }
        }
    }
}
