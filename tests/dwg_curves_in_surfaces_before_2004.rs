//! Curves that a surface's record keeps, mostly in drawings of the formats before
//! AC1018.
//!
//! A surface keeps the curves it was made from inside its own record, each as
//! whole bytes, and bits behind a curve's last value fill its last byte. A save
//! makes such a record anew and has to give the curve back as it was read.

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/own_bits.rs"]
mod own_bits;

use acadrust::entities::acis::primitives::build_sphere;
use acadrust::entities::acis::{SatHeader, SatVersion};
use acadrust::entities::{AcisData, Arc, Circle, EmbeddedEntity, Line, Surface, SurfaceData, SurfaceKind};
use acadrust::types::Matrix3;
use acadrust::{CadDocument, DxfVersion, EntityType, Handle, Vector3};
use dwg_records::{assert_none, bits, read, read_without_bytes, write, Records, READINGS};
use own_bits::{sealed, with_changed};
use std::ops::Range;
use DxfVersion::{AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032};

const OLDER: [DxfVersion; 2] = [AC1014, AC1015];
/// What stands in the bits behind a curve's last value, as many as there are.
const FILLINGS: [[u8; 7]; 2] = [[1; 7], [0, 1, 0, 1, 1, 0, 1]];
const NO_FILLING: [u8; 7] = [0; 7];

fn circle(center: Vector3, normal: Vector3) -> EmbeddedEntity {
    let mut circle = Circle::new();
    (circle.center, circle.radius, circle.normal) = (center, 2.5, normal);
    EmbeddedEntity::Circle(circle)
}

fn arc_of(center: Vector3, normal: Vector3, end: f64) -> EmbeddedEntity {
    let mut arc = Arc::new();
    (arc.center, arc.radius, arc.normal) = (center, 2.5, normal);
    (arc.start_angle, arc.end_angle) = (0.0, end);
    EmbeddedEntity::Arc(arc)
}

fn arc(center: Vector3, normal: Vector3) -> EmbeddedEntity {
    arc_of(center, normal, 2.0)
}

fn line(normal: Vector3) -> EmbeddedEntity {
    let mut line = Line::new();
    (line.start, line.end, line.normal) = (Vector3::new(3.0, 0.0, 0.0), Vector3::new(3.0, 0.0, 5.0), normal);
    EmbeddedEntity::Line(line)
}

/// A surface that keeps these curves, in the order of its record.
fn surface(kind: SurfaceKind, curves: &[EmbeddedEntity]) -> Surface {
    let mut surface = Surface::new(kind);
    match (&mut surface.surface_data, curves) {
        (SurfaceData::Revolved { revolve_entity, revolve_angle, .. }, [curve]) => {
            *revolve_entity = Some(curve.clone());
            *revolve_angle = 1.25;
        }
        (SurfaceData::Extruded { sweep_entity, sweep_vector, .. }, [curve]) => {
            *sweep_entity = Some(curve.clone());
            *sweep_vector = Vector3::new(0.0, 0.0, 7.0);
        }
        (SurfaceData::Swept { sweep_entity, path_entity, .. }, [curve, path]) => {
            (*sweep_entity, *path_entity) = (Some(curve.clone()), Some(path.clone()));
        }
        (
            SurfaceData::Lofted { cross_section_entities, guide_entities, path_entity, .. },
            [first, second, guide, path],
        ) => {
            cross_section_entities.extend([first.clone(), second.clone()]);
            guide_entities.push(guide.clone());
            *path_entity = Some(path.clone());
        }
        _ => panic!("{kind:?} with {} curves", curves.len()),
    }
    surface
}

/// Every kind of surface that keeps a curve, with the curves it has here.
fn kinds() -> Vec<(SurfaceKind, Vec<EmbeddedEntity>)> {
    let z = Vector3::UNIT_Z;
    let ring = |height| circle(Vector3::new(3.0, 0.0, height), z);
    let bow = arc(Vector3::new(4.0, 0.0, 0.0), z);
    vec![
        (SurfaceKind::Revolved, vec![circle(Vector3::new(12.5, 3.75, 0.0), z)]),
        (SurfaceKind::Revolved, vec![line(z)]),
        (SurfaceKind::Revolved, vec![bow.clone()]),
        (SurfaceKind::Extruded, vec![line(z)]),
        (SurfaceKind::Swept, vec![ring(0.0), bow]),
        (SurfaceKind::Lofted, vec![ring(0.0), ring(5.0), line(z), line(z)]),
    ]
}

fn file_of(version: DxfVersion, kind: SurfaceKind, curves: &[EmbeddedEntity]) -> (Vec<u8>, Handle) {
    let mut body = build_sphere([1.0, 2.0, 3.0], 2.0);
    if version <= AC1018 {
        body.header = SatHeader::with_version(SatVersion::V4_0);
    }
    let mut surface = surface(kind, curves);
    surface.acis_data = AcisData::from_sat(&body.to_sat_string());
    surface.acis_data.wireframe_data_present = true;
    let mut document = CadDocument::with_version(version);
    let handle = document.add_entity(EntityType::Surface(Box::new(surface))).expect("add");
    (write(&document), handle)
}

/// The numbers of a curve that its record has. Its normal is the third axis or
/// its centre is zero, so the centre stands there as it is.
fn numbers(curve: &EmbeddedEntity) -> Vec<f64> {
    let (points, others) = match curve {
        EmbeddedEntity::Circle(circle) => (vec![circle.center, circle.normal], vec![circle.radius]),
        EmbeddedEntity::Arc(arc) => (vec![arc.center, arc.normal], vec![arc.radius, arc.start_angle, arc.end_angle]),
        EmbeddedEntity::Line(line) => (vec![line.start, line.end, line.normal], vec![]),
        _ => panic!("a curve of these tests"),
    };
    points.into_iter().flat_map(|point| [point.x, point.y, point.z]).chain(others).collect()
}

/// Where the own data of the record begin and end, in bits, and its bytes.
fn own_place(records: &Records, handle: Handle) -> (Range<usize>, Vec<u8>) {
    let (_, reader) = records.drawn(handle.value());
    let start = usize::try_from(reader.position_in_bits()).expect("place");
    let length = usize::try_from(reader.main_remaining_bits()).expect("length");
    reader.check_error().expect("own data");
    (start..start + length, reader.raw_merged_data())
}

/// The record's own data as they are stored: all behind the common values, up
/// to the references.
fn own(file: &[u8], handle: Handle) -> Vec<u8> {
    let (place, bytes) = own_place(&Records::of(file), handle);
    place.map(|at| u8::from(bits(&bytes, at, 1) == 1)).collect()
}

/// Where the bits stand that fill each curve's last byte. The curves end the
/// own data of a surface, and each has its kind and its length before it.
fn filling_places(records: &Records, handle: Handle, curves: &[EmbeddedEntity]) -> Vec<Range<usize>> {
    let (place, bytes) = own_place(records, handle);
    let mut end = place.end;
    let mut places: Vec<_> = curves
        .iter()
        .rev()
        .map(|curve| {
            // A number has two bits, and 64 more where it is not 0 or 1.
            let used: usize =
                numbers(curve).into_iter().map(|number| if number == 0.0 || number == 1.0 { 2 } else { 66 }).sum();
            let length = used.next_multiple_of(8);
            let start = end - length;
            assert_eq!(bits(&bytes, start - 10, 2), 1, "a length of one byte");
            assert_eq!(bits(&bytes, start - 8, 8), length as u64, "the length of the curve");
            assert!(used < length, "a curve whose last byte is filled up");
            let filling = start + used..end;
            end = start - 20;
            filling
        })
        .collect();
    places.reverse();
    places
}

/// The bits that fill each curve's last byte.
fn fillings(file: &[u8], handle: Handle, curves: &[EmbeddedEntity]) -> Vec<Vec<u8>> {
    let records = Records::of(file);
    let (_, bytes) = own_place(&records, handle);
    let of = |place: Range<usize>| place.map(|at| u8::from(bits(&bytes, at, 1) == 1)).collect();
    filling_places(&records, handle, curves).into_iter().map(of).collect()
}

fn are_zeros(fillings: &[Vec<u8>]) -> bool {
    fillings.iter().flatten().all(|bit| *bit == 0)
}

/// The file with `filling` behind the last value of each curve. The second
/// curve of a surface has the other bits, so that no two change places unseen.
fn filled(file: &[u8], handle: Handle, curves: &[EmbeddedEntity], filling: [u8; 7]) -> Vec<u8> {
    let records = Records::of(file);
    let (_, mut bytes) = own_place(&records, handle);
    assert!(are_zeros(&fillings(file, handle, curves)), "the library fills up with zeros");
    for (n, place) in filling_places(&records, handle, curves).into_iter().enumerate() {
        for (at, bit) in place.zip(filling) {
            let bit = if n % 2 == 0 { bit } else { u8::from(at % 2 == 0) };
            bytes[at / 8] |= bit << (7 - at % 8);
        }
    }
    let mut record = records.bytes(handle.value()).to_vec();
    let end = record.len() - 2;
    record[end - bytes.len()..end].copy_from_slice(&bytes);
    let file = with_changed(file, &[(handle.value(), sealed(record))]);
    assert!(!are_zeros(&fillings(&file, handle, curves)), "the file has these bits");
    file
}

/// Which bits of the own data are other, counted from their end.
fn difference(source: &[u8], written: &[u8]) -> Option<String> {
    if source.len() != written.len() {
        return Some(format!("{} bits and not {}", written.len(), source.len()));
    }
    let other: Vec<_> = (0..source.len()).filter(|at| source[*at] != written[*at]).collect();
    let (first, last) = (other.first()?, other.last()?);
    Some(format!(
        "{} bits are other, between the last {} and the last {}",
        other.len(),
        source.len() - first,
        source.len() - last
    ))
}

/// What is other in a save in the format of the file, in both ways of reading.
fn wrong_with(what: &str, file: &[u8], handle: Handle) -> Vec<String> {
    let source = own(file, handle);
    READINGS
        .into_iter()
        .filter_map(|reading| {
            let written = own(&write(&read(file, reading)), handle);
            Some(format!("{what}, {reading:?}: {}", difference(&source, &written)?))
        })
        .collect()
}

fn surface_of(document: &mut CadDocument, handle: Handle) -> &mut Surface {
    match document.get_entity_mut(handle) {
        Some(EntityType::Surface(surface)) => surface,
        _ => panic!("a surface"),
    }
}

fn name(version: DxfVersion, kind: SurfaceKind, curves: &[EmbeddedEntity]) -> String {
    let curves: Vec<_> = curves
        .iter()
        .map(|curve| match curve {
            EmbeddedEntity::Circle(_) => "circle",
            EmbeddedEntity::Arc(_) => "arc",
            _ => "line",
        })
        .collect();
    format!("{version:?}, {kind:?}, {}", curves.join(" and "))
}

#[test]
fn a_curve_goes_back_with_the_bits_that_fill_its_last_byte() {
    let mut wrong = Vec::new();
    for version in OLDER {
        for (kind, curves) in kinds() {
            let (file, handle) = file_of(version, kind, &curves);
            for filling in FILLINGS {
                let file = filled(&file, handle, &curves, filling);
                let what = format!("{}, {:?}", name(version, kind, &curves), fillings(&file, handle, &curves));
                wrong.extend(wrong_with(&what, &file, handle));
            }
        }
    }
    assert_none(&wrong);
}

/// The curve is still the one that was read.
#[test]
fn a_curve_goes_back_with_these_bits_where_another_value_of_the_surface_changed() {
    let mut wrong = Vec::new();
    for version in OLDER {
        for (kind, curves) in kinds() {
            let (file, handle) = file_of(version, kind, &curves);
            let file = filled(&file, handle, &curves, FILLINGS[0]);
            let source = fillings(&file, handle, &curves);
            for reading in READINGS {
                let mut document = read(&file, reading);
                surface_of(&mut document, handle).u_isolines = 7;
                let written = fillings(&write(&document), handle, &curves);
                if written != source {
                    let what = name(version, kind, &curves);
                    wrong.push(format!("{what}, {reading:?}: {written:?} and not {source:?}"));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// An arc and a line can have the same nine numbers in the order of their
/// records.
#[test]
fn a_curve_of_another_kind_or_in_another_kind_of_surface_gets_zeros_there() {
    let bow = arc_of(Vector3::ZERO, Vector3::UNIT_Y, 1.0);
    let mut like_it = Line::new();
    (like_it.start, like_it.end) = (Vector3::ZERO, Vector3::new(2.5, 0.0, 1.0));
    let like_it = EmbeddedEntity::Line(like_it);
    let mut wrong = Vec::new();
    for version in OLDER {
        for (curve, kind, other) in [
            (bow.clone(), SurfaceKind::Revolved, like_it.clone()),
            (like_it.clone(), SurfaceKind::Revolved, bow.clone()),
            (line(Vector3::UNIT_Z), SurfaceKind::Extruded, line(Vector3::UNIT_Z)),
        ] {
            let curves = [curve];
            let (file, handle) = file_of(version, SurfaceKind::Revolved, &curves);
            let file = filled(&file, handle, &curves, FILLINGS[0]);
            let others = [other];
            for reading in READINGS {
                let mut document = read(&file, reading);
                let changed = surface_of(&mut document, handle);
                (changed.kind, changed.surface_data) = (kind, surface(kind, &others).surface_data);
                let written = fillings(&write(&document), handle, &others);
                if !are_zeros(&written) {
                    let [from, to] = [(SurfaceKind::Revolved, &curves), (kind, &others)]
                        .map(|(kind, curves)| name(version, kind, curves));
                    wrong.push(format!("{from}, now {to}, {reading:?}: {written:?}"));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// A curve that a caller gives as bytes, with the kind and the size of the one
/// that was read. The second count takes in one bit more than its last value.
#[test]
fn a_curve_that_is_given_as_bytes_goes_out_as_it_is_given() {
    let curves = [line(Vector3::UNIT_Z)];
    let mut wrong = Vec::new();
    for version in OLDER {
        let (with_zeros, handle) = file_of(version, SurfaceKind::Revolved, &curves);
        for given in [NO_FILLING, [1, 0, 1, 0, 1, 0, 1]] {
            let source = if given == NO_FILLING {
                with_zeros.clone()
            } else {
                filled(&with_zeros, handle, &curves, given)
            };
            // The curve is the last of the own data, and has 27 bytes.
            let bits = own(&source, handle);
            let bytes: Vec<u8> = bits[bits.len() - 27 * 8..]
                .chunks(8)
                .map(|byte| byte.iter().fold(0_u8, |value, bit| value << 1 | bit))
                .collect();
            for filling in FILLINGS {
                let file = filled(&with_zeros, handle, &curves, filling);
                for bit_count in [210, 211] {
                    for reading in READINGS {
                        let mut document = read(&file, reading);
                        match &mut surface_of(&mut document, handle).surface_data {
                            SurfaceData::Revolved { revolve_entity: Some(curve), .. } => {
                                *curve = EmbeddedEntity::Unknown { type_code: 19, bit_count, bytes: bytes.clone() };
                            }
                            _ => panic!("a revolved surface with its curve"),
                        }
                        let written = own(&write(&document), handle);
                        if let Some(difference) = difference(&bits, &written) {
                            wrong.push(format!(
                                "{version:?}, {filling:?} read, {given:?} given, {bit_count} bits, {reading:?}: {difference}"
                            ));
                        }
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// What is wrong where `take` takes a curve out of a surface of equal curves,
/// each with other bits there than the one before it.
fn wrong_without_one(
    kind: SurfaceKind,
    curves: &[EmbeddedEntity],
    take: impl Fn(&mut SurfaceData),
    right: impl Fn(&[Vec<u8>]) -> Vec<Vec<u8>>,
) -> Vec<String> {
    let mut wrong = Vec::new();
    for version in OLDER {
        let (file, handle) = file_of(version, kind, curves);
        let file = filled(&file, handle, curves, FILLINGS[0]);
        let right = right(&fillings(&file, handle, curves));
        for reading in READINGS {
            let mut document = read(&file, reading);
            take(&mut surface_of(&mut document, handle).surface_data);
            let written = fillings(&write(&document), handle, &curves[1..]);
            if written != right {
                let what = name(version, kind, curves);
                wrong.push(format!("{what}, without one, {reading:?}: {written:?} and not {right:?}"));
            }
        }
    }
    wrong
}

/// The path is still the one that was read.
#[test]
fn a_path_keeps_its_own_bits_where_the_profile_of_a_sweep_is_taken_out() {
    let equal = [line(Vector3::UNIT_Z), line(Vector3::UNIT_Z)];
    let take = |data: &mut SurfaceData| match data {
        SurfaceData::Swept { sweep_entity, .. } => *sweep_entity = None,
        _ => panic!("a sweep"),
    };
    assert_none(&wrong_without_one(SurfaceKind::Swept, &equal, take, |read| read[1..].to_vec()));
}

/// A guide has no part in the path's bits. Of two equal sections nothing says
/// which was taken out, so the other gets zeros.
#[test]
fn a_curve_of_a_loft_does_not_get_the_bits_of_another_that_is_taken_out() {
    let equal = vec![line(Vector3::UNIT_Z); 4];
    let without_guide = |data: &mut SurfaceData| match data {
        SurfaceData::Lofted { guide_entities, .. } => guide_entities.clear(),
        _ => panic!("a loft"),
    };
    let without_section = |data: &mut SurfaceData| match data {
        SurfaceData::Lofted { cross_section_entities, .. } => drop(cross_section_entities.remove(0)),
        _ => panic!("a loft"),
    };
    let own = |read: &[Vec<u8>]| vec![read[0].clone(), read[1].clone(), read[3].clone()];
    let zeros = |read: &[Vec<u8>]| vec![vec![0; 6], read[2].clone(), read[3].clone()];
    assert_none(
        &[
            wrong_without_one(SurfaceKind::Lofted, &equal, without_guide, own),
            wrong_without_one(SurfaceKind::Lofted, &equal, without_section, zeros),
        ]
        .concat(),
    );
}

/// A copy in the same drawing or in another that was read, and a surface that
/// was erased and added again under its handle, are new.
#[test]
fn control_a_surface_that_is_added_gets_zeros_there() {
    let mut wrong = Vec::new();
    for version in OLDER {
        for (kind, curves) in kinds() {
            let (file, handle) = file_of(version, kind, &curves);
            let file = filled(&file, handle, &curves, FILLINGS[0]);
            for reading in READINGS {
                let mut document = read(&file, reading);
                let mut copy = document.get_entity(handle).expect("the surface").clone();
                copy.common_mut().handle = Handle::NULL;
                let mut other = read(&file, reading);
                let in_the_other = other.add_entity(copy.clone()).expect("add");
                let in_the_same = document.add_entity(copy).expect("add");
                let mut again = read(&file, reading);
                let erased = again.remove_entity(handle).expect("the surface");
                assert_eq!(again.add_entity(erased).expect("add"), handle);
                for (what, document, handle) in [
                    ("a copy", document, in_the_same),
                    ("a copy in another drawing", other, in_the_other),
                    ("added again", again, handle),
                ] {
                    let written = fillings(&write(&document), handle, &curves);
                    if !are_zeros(&written) {
                        wrong.push(format!("{}, {what}, {reading:?}: {written:?}", name(version, kind, &curves)));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// A curve that stands upright is turned at the read and back at the save, and
/// both turnings are exact; a line is not turned at all.
#[test]
fn control_a_curve_with_zeros_there_goes_back() {
    let (center, upright) = (Vector3::new(1234.567, -89.01, 2.345), Vector3::new(0.0, -1.0, 0.0));
    let slanted = Vector3::new(1.0, 2.0, 3.0).normalize();
    let mut all = kinds();
    all.extend(
        [circle(center, upright), arc(center, upright), line(slanted)]
            .map(|curve| (SurfaceKind::Revolved, vec![curve])),
    );
    let mut wrong = Vec::new();
    for version in OLDER {
        for (kind, curves) in &all {
            let (file, handle) = file_of(version, *kind, curves);
            wrong.extend(wrong_with(&name(version, *kind, curves), &file, handle));
        }
    }
    assert_none(&wrong);
}

#[test]
fn control_a_new_curve_and_another_format_get_zeros_there() {
    let mut wrong = Vec::new();
    for version in OLDER {
        for curve in [circle(Vector3::new(12.5, 3.75, 0.0), Vector3::UNIT_Z), line(Vector3::UNIT_Z)] {
            let curves = [curve];
            let (file, handle) = file_of(version, SurfaceKind::Revolved, &curves);
            let file = filled(&file, handle, &curves, FILLINGS[0]);
            for reading in READINGS {
                let mut changed = read(&file, reading);
                let SurfaceData::Revolved { revolve_entity, .. } = &mut surface_of(&mut changed, handle).surface_data
                else {
                    panic!("a revolved surface")
                };
                match revolve_entity {
                    Some(EmbeddedEntity::Circle(circle)) => circle.radius = 3.5,
                    Some(EmbeddedEntity::Line(line)) => line.end.z = 6.0,
                    _ => panic!("the curve is read"),
                }
                let mut in_the_other = read(&file, reading);
                in_the_other.version = if version == AC1014 { AC1015 } else { AC1014 };
                for (what, document) in [("changed", changed), ("in the other format", in_the_other)] {
                    let written = fillings(&write(&document), handle, &curves);
                    if !are_zeros(&written) {
                        let of = name(version, SurfaceKind::Revolved, &curves);
                        wrong.push(format!("{of}, {what}, {reading:?}: {written:?}"));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// From AC1018 on a surface can go back by its record's bytes. One that is made
/// anew has these bits too.
#[test]
fn a_curve_of_a_newer_format_goes_back_with_these_bits() {
    let mut wrong = Vec::new();
    for version in [AC1018, AC1021, AC1024, AC1027, AC1032] {
        for (kind, curves) in kinds() {
            let (file, handle) = file_of(version, kind, &curves);
            let file = filled(&file, handle, &curves, FILLINGS[0]);
            let source = fillings(&file, handle, &curves);
            for reading in READINGS {
                let written = fillings(&write(&read_without_bytes(&file, reading)), handle, &curves);
                if written != source {
                    wrong.push(format!("{}, {reading:?}: {written:?} and not {source:?}", name(version, kind, &curves)));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The record has the centre in the drawing's axes and the library in those of the
/// curve, and a number that is turned there and back can have other last digits.
#[test]
fn a_centre_that_is_turned_goes_back_to_the_last_digit() {
    let centers: Vec<_> = (0..8).map(|n| Vector3::new(1234.567 + f64::from(n), -89.013, 2.345)).collect();
    let slanted = Vector3::new(0.3, -0.7, 0.9).normalize();
    let axes = Matrix3::arbitrary_axis(slanted);
    let is_lost = |center: &Vector3| {
        let stored = axes * *center;
        axes * (axes.transpose() * stored) != stored
    };
    assert!(centers.iter().any(is_lost), "a centre that is another once it is turned back");
    // The numbers of a circle are 7 and those of an arc 9, of 66 bits each.
    let curves = centers.iter().flat_map(|center| [(circle(*center, slanted), 464), (arc(*center, slanted), 600)]);
    let mut wrong = Vec::new();
    for (curve, size) in curves {
        for version in [AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032] {
            let (file, handle) = file_of(version, SurfaceKind::Revolved, std::slice::from_ref(&curve));
            // The curve ends the own data.
            let end = |file: &[u8]| own(file, handle).into_iter().rev().take(size).collect::<Vec<_>>();
            for reading in READINGS {
                if end(&write(&read_without_bytes(&file, reading))) != end(&file) {
                    wrong.push(format!("{version:?}, {reading:?}: {curve:?}"));
                }
            }
        }
    }
    assert_none(&wrong);
}
