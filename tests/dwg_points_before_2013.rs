//! The point beside the shape of a solid, a region or a body in drawings of the
//! formats before AC1027.
//!
//! A record can state (0, 0, 0) there while the shape lies elsewhere, or no
//! point at all. The reading gives the entity the centre of its shape then. A
//! drawing that is read as stored has to get back what its record had, wherever
//! a save makes the record anew: before AC1018 always, from there on where a
//! caller changed the entity.

#[path = "support/dwg_records.rs"]
mod dwg_records;

use acadrust::entities::acis::primitives::build_box;
use acadrust::entities::acis::{SatHeader, SatVersion};
use acadrust::entities::solid3d::{Body, Region, Silhouette, Solid3D, Wire};
use acadrust::entities::AcisData;
use acadrust::io::dwg::dwg_stream_readers::object_reader::entities::read_acis_entity;
use acadrust::io::dwg::DwgVersion;
use acadrust::tables::Layer;
use acadrust::types::Color;
use acadrust::{CadDocument, DxfVersion, EntityType, Handle, Vector3};
use dwg_records::{assert_none, read, write, Reading, Records, READINGS};
use DxfVersion::{AC1014, AC1015, AC1018, AC1021, AC1024};

const OLDER: [DxfVersion; 2] = [AC1014, AC1015];
/// Here an unchanged record goes back by its bytes.
const NEWER: [DxfVersion; 3] = [AC1018, AC1021, AC1024];
const EVERY: [DxfVersion; 5] = [AC1014, AC1015, AC1018, AC1021, AC1024];
const KINDS: [&str; 3] = ["solid", "region", "body"];
/// What a record can hold behind the point.
const BEHIND: [&str; 4] = ["nothing", "a wire", "a silhouette", "a second body"];
const CENTRE: Vector3 = Vector3 { x: 10.0, y: 20.0, z: 30.0 };
/// What a record can state where the reading gives the entity the centre.
const STATED: [Option<Vector3>; 2] = [Some(Vector3::ZERO), None];
const OTHER: Vector3 = Vector3 { x: 5.5, y: 6.5, z: 7.5 };

/// A box around [`CENTRE`], as text of a release that these formats hold.
fn shape(length: f64) -> AcisData {
    let mut document = build_box([CENTRE.x, CENTRE.y, CENTRE.z], length, 4.0, 6.0);
    document.header = SatHeader::with_version(SatVersion::V4_0);
    AcisData::from_sat(&document.to_sat_string())
}

fn entity(kind: &str) -> EntityType {
    match kind {
        "solid" => EntityType::Solid3D(Box::new(Solid3D::new())),
        "region" => EntityType::Region(Box::new(Region::new())),
        _ => EntityType::Body(Box::new(Body::new())),
    }
}

fn each_stated() -> impl Iterator<Item = (&'static str, Option<Vector3>)> {
    KINDS.into_iter().flat_map(|kind| STATED.map(|stated| (kind, stated)))
}

type Parts<'a> = (&'a mut AcisData, &'a mut Vector3, &'a mut Vec<Wire>, &'a mut Vec<Silhouette>);

fn parts(entity: &mut EntityType) -> Parts<'_> {
    match entity {
        EntityType::Solid3D(e) => (&mut e.acis_data, &mut e.point_of_reference, &mut e.wires, &mut e.silhouettes),
        EntityType::Region(e) => (&mut e.acis_data, &mut e.point_of_reference, &mut e.wires, &mut e.silhouettes),
        EntityType::Body(e) => (&mut e.acis_data, &mut e.point_of_reference, &mut e.wires, &mut e.silhouettes),
        _ => panic!("a solid, a region or a body"),
    }
}

/// An entity whose record states this point, or none.
fn pointed(kind: &str, point: Option<Vector3>, behind: &str) -> EntityType {
    let mut entity = entity(kind);
    let (acis, at, wires, silhouettes) = parts(&mut entity);
    *acis = shape(2.0);
    acis.wireframe_data_present = true;
    acis.wireframe_point_present = point.is_some();
    *at = point.unwrap_or(Vector3::ZERO);
    let wire = || Wire::from_points(vec![Vector3::new(9.0, 18.0, 27.0), Vector3::new(11.0, 18.0, 27.0)]);
    match behind {
        "a wire" => wires.push(wire()),
        "a silhouette" => {
            let mut silhouette = Silhouette::new(1);
            silhouette.add_wire(wire());
            silhouettes.push(silhouette);
        }
        "a second body" => acis.extra_acis_data = Some(Box::new(shape(3.0))),
        _ => {}
    }
    entity
}

/// A file with two such entities.
fn file_with(version: DxfVersion, kind: &str, point: Option<Vector3>, behind: &str) -> (Vec<u8>, [Handle; 2]) {
    let mut document = CadDocument::with_version(version);
    let handles = [(); 2].map(|()| document.add_entity(pointed(kind, point, behind)).expect("add"));
    let file = write(&document);
    for handle in handles {
        assert_eq!(stated(&file, handle), point, "{version:?}, {kind}, {behind}: the point in the file");
    }
    (file, handles)
}

/// The point that the record states, if it has the mark of one.
fn stated(file: &[u8], handle: Handle) -> Option<Vector3> {
    let records = Records::of(file);
    let (common, mut bits) = records.drawn(handle.value());
    let version = DwgVersion::from_dxf_version(records.version).expect("format");
    let data = read_acis_entity(&mut bits, version, records.version, common.has_ds_data);
    bits.check_error().expect("own data");
    data.wireframe_point_present.then_some(data.point)
}

/// The record's own data as they are stored: all behind the common values, up
/// to the references.
fn own(file: &[u8], handle: Handle) -> String {
    let (_, mut bits) = Records::of(file).drawn(handle.value());
    let own = (0..bits.main_remaining_bits()).map(|_| if bits.read_bit() { '1' } else { '0' }).collect();
    bits.check_error().expect("own data");
    own
}

/// What is wrong with a save whose record is to have the source's own data.
fn wrong_own(what: &str, source: &[u8], written: &[u8], handle: Handle) -> Option<String> {
    let (was, is) = (own(source, handle), own(written, handle));
    (was != is).then(|| {
        let points = [source, written].map(|file| stated(file, handle));
        format!("{what}: {} bits and not {}, the point {:?} and not {:?}", is.len(), was.len(), points[1], points[0])
    })
}

/// What is wrong with a save whose record is to state this point, or none.
fn wrong_point(what: &str, written: &[u8], handle: Handle, point: Option<Vector3>) -> Option<String> {
    let is = stated(written, handle);
    (is != point).then(|| format!("{what}: the point {is:?} and not {point:?}"))
}

fn edit(document: &mut CadDocument, handle: Handle) -> &mut EntityType {
    document.get_entity_mut(handle).expect("entity")
}

/// The reading gives the entity the centre in both ways, so that the point is
/// told from the one in the record. It is asked of a copy: an entity that is
/// handed out to be changed loses the bytes of its record.
fn read_with_centre(file: &[u8], handles: [Handle; 2], reading: Reading) -> CadDocument {
    let document = read(file, reading);
    for handle in handles {
        let mut copy = document.get_entity(handle).expect("entity").clone();
        assert_eq!(*parts(&mut copy).1, CENTRE, "{reading:?}: the entity's point");
    }
    document
}

#[test]
fn a_point_of_zeros_or_none_goes_back_as_it_was_read() {
    let mut wrong = Vec::new();
    for version in OLDER {
        for (kind, stated) in each_stated() {
            for behind in BEHIND {
                let (file, handles) = file_with(version, kind, stated, behind);
                let document = read_with_centre(&file, handles, Reading::Stored);
                let once = write(&document);
                let twice = write(&read(&once, Reading::Stored));
                let copy = write(&document.clone());
                for (way, written) in [("saved", once), ("saved twice", twice), ("a clone", copy)] {
                    let what = format!("{version:?}, {kind}, {stated:?}, {behind}, {way}");
                    wrong.extend(handles.iter().filter_map(|handle| wrong_own(&what, &file, &written, *handle)));
                }
            }
        }
    }
    assert_none(&wrong);
}

fn recolour(document: &mut CadDocument, handle: Handle) {
    edit(document, handle).as_entity_mut().set_color(Color::Index(3));
}

fn put_on_another_layer(document: &mut CadDocument, handle: Handle) {
    let mut layer = Layer::new("OTHER");
    layer.handle = document.allocate_handle();
    document.layers.add(layer).expect("layer");
    edit(document, handle).as_entity_mut().set_layer("OTHER".to_owned());
}

/// The point is one of the shape, and neither the colour of the entity nor
/// another entity has a part in it.
#[test]
fn a_point_of_zeros_or_none_goes_back_beside_what_a_caller_changes() {
    type EditPair = (&'static str, fn(&mut CadDocument, [Handle; 2]));
    let changes: [EditPair; 5] = [
        ("its colour changed", |document, [kept, _]| recolour(document, kept)),
        ("its layer changed", |document, [kept, _]| put_on_another_layer(document, kept)),
        ("another moved", |document, [_, other]| edit(document, other).as_entity_mut().translate(OTHER)),
        ("another erased", |document, [_, other]| {
            document.remove_entity(other).expect("erased");
        }),
        ("one added", |document, _| {
            document.add_entity(pointed("solid", Some(OTHER), "nothing")).expect("add");
        }),
    ];
    let mut wrong = Vec::new();
    for version in OLDER {
        for (kind, stated) in each_stated() {
            let (file, handles) = file_with(version, kind, stated, "a wire");
            for (cause, change) in changes {
                let mut document = read_with_centre(&file, handles, Reading::Stored);
                change(&mut document, handles);
                let what = format!("{version:?}, {kind}, {stated:?}, {cause}");
                wrong.extend(wrong_own(&what, &file, &write(&document), handles[0]));
            }
        }
    }
    assert_none(&wrong);
}

#[test]
fn a_point_of_zeros_or_none_goes_back_in_a_newer_record_that_is_made_anew() {
    type EditSolid = (&'static str, fn(&mut CadDocument, Handle));
    let changes: [EditSolid; 2] =
        [("its colour changed", recolour), ("its layer changed", put_on_another_layer)];
    let mut wrong = Vec::new();
    for version in NEWER {
        for (kind, stated) in each_stated() {
            for behind in BEHIND {
                let (file, handles) = file_with(version, kind, stated, behind);
                for (cause, change) in changes {
                    let mut document = read_with_centre(&file, handles, Reading::Stored);
                    change(&mut document, handles[0]);
                    let what = format!("{version:?}, {kind}, {stated:?}, {behind}, {cause}");
                    wrong.extend(wrong_point(&what, &write(&document), handles[0], stated));
                }
            }
        }
    }
    assert_none(&wrong);
}

#[test]
fn control_a_point_that_is_not_all_zeros_goes_back() {
    let mut wrong = Vec::new();
    for version in OLDER {
        for kind in KINDS {
            for point in [OTHER, CENTRE, Vector3::new(0.0, 0.0, 7.5)] {
                let (file, handles) = file_with(version, kind, Some(point), "a wire");
                for reading in READINGS {
                    let written = write(&read(&file, reading));
                    let what = format!("{version:?}, {kind}, {reading:?}, {point:?}");
                    wrong.extend(wrong_own(&what, &file, &written, handles[0]));
                }
            }
        }
    }
    assert_none(&wrong);
}

#[test]
fn control_the_ordinary_reading_puts_the_centre_in_the_place_of_zeros_or_none() {
    let mut wrong = Vec::new();
    for version in OLDER {
        for (kind, stated) in each_stated() {
            for behind in BEHIND {
                let (file, handles) = file_with(version, kind, stated, behind);
                let written = write(&read_with_centre(&file, handles, Reading::Ordinary));
                let what = format!("{version:?}, {kind}, {stated:?}, {behind}");
                wrong.extend(wrong_point(&what, &written, handles[0], Some(CENTRE)));
            }
        }
    }
    assert_none(&wrong);
}

/// Each with the point that the entity has then.
#[test]
fn control_a_solid_that_a_caller_changes_has_the_point_of_the_entity() {
    type EditWithPoint = (&'static str, Vector3, fn(&mut EntityType));
    let changes: [EditWithPoint; 7] = [
        ("moved", CENTRE + OTHER, |entity| entity.as_entity_mut().translate(OTHER)),
        ("another point", OTHER, |entity| *parts(entity).1 = OTHER),
        ("the mark set or taken away", CENTRE, |entity| {
            let acis = parts(entity).0;
            acis.wireframe_point_present = !acis.wireframe_point_present;
        }),
        ("another shape around the same centre", CENTRE, |entity| {
            let acis = parts(entity).0;
            (acis.is_binary, acis.sat_data) = (false, shape(8.0).sat_data);
            acis.sab_data.clear();
        }),
        ("another second body", CENTRE, |entity| {
            parts(entity).0.extra_acis_data = Some(Box::new(shape(8.0)));
        }),
        ("without the second body", CENTRE, |entity| parts(entity).0.extra_acis_data = None),
        ("another kind of entity", CENTRE, |changed| {
            let other = if matches!(changed, EntityType::Body(_)) { "region" } else { "body" };
            let mut other = entity(other);
            *other.common_mut() = changed.common().clone();
            let (acis, point, ..) = parts(changed);
            let (new_acis, new_point, ..) = parts(&mut other);
            (*new_acis, *new_point) = (acis.clone(), *point);
            *changed = other;
        }),
    ];
    let mut wrong = Vec::new();
    for version in EVERY {
        for (kind, stated) in each_stated() {
            let (file, handles) = file_with(version, kind, stated, "a second body");
            for (cause, point, change) in changes {
                let mut document = read_with_centre(&file, handles, Reading::Stored);
                change(edit(&mut document, handles[0]));
                let what = format!("{version:?}, {kind}, {stated:?}, {cause}");
                wrong.extend(wrong_point(&what, &write(&document), handles[0], Some(point)));
            }
        }
    }
    assert_none(&wrong);
}

/// A copy of one that was read is new, also under the handle of an erased one.
#[test]
fn control_a_solid_that_a_caller_makes_has_the_point_of_the_entity() {
    let mut wrong = Vec::new();
    for version in EVERY {
        for (kind, stated) in each_stated() {
            let (file, handles) = file_with(version, kind, stated, "nothing");
            let mut document = read_with_centre(&file, handles, Reading::Stored);
            let mut copy = document.get_entity(handles[1]).expect("entity").clone();
            copy.common_mut().handle = Handle::NULL;
            let copy = document.add_entity(copy).expect("a copy");
            let made = document.add_entity(pointed(kind, Some(CENTRE), "nothing")).expect("a new one");
            let erased = document.remove_entity(handles[0]).expect("erased");
            assert_eq!(document.add_entity(erased).expect("added again"), handles[0]);
            let written = write(&document);
            for (cause, handle) in [("a copy", copy), ("a new one", made), ("added again", handles[0])] {
                let what = format!("{version:?}, {kind}, {stated:?}, {cause}");
                wrong.extend(wrong_point(&what, &written, handle, Some(CENTRE)));
            }
        }
    }
    assert_none(&wrong);
}

#[test]
fn control_a_save_in_another_format_has_the_point_of_the_entity() {
    let mut wrong = Vec::new();
    for version in EVERY {
        for (kind, stated) in each_stated() {
            let (file, handles) = file_with(version, kind, stated, "a wire");
            for other in EVERY.into_iter().filter(|other| *other != version) {
                let mut document = read_with_centre(&file, handles, Reading::Stored);
                document.version = other;
                let what = format!("{version:?} as {other:?}, {kind}, {stated:?}");
                wrong.extend(wrong_point(&what, &write(&document), handles[0], Some(CENTRE)));
            }
        }
    }
    assert_none(&wrong);
}

#[test]
fn control_a_newer_record_goes_back_by_its_bytes_or_with_the_centre_of_the_ordinary_reading() {
    let mut wrong = Vec::new();
    for version in NEWER {
        for (kind, stated) in each_stated() {
            let (file, handles) = file_with(version, kind, stated, "nothing");
            for reading in READINGS {
                let mut document = read_with_centre(&file, handles, reading);
                recolour(&mut document, handles[0]);
                let written = write(&document);
                let what = format!("{version:?}, {kind}, {stated:?}, {reading:?}");
                let [was, is] = [&file, &written].map(|file| Records::of(file).bytes(handles[1].value()).to_vec());
                if was != is {
                    wrong.push(format!("{what}: the unchanged record has other bytes"));
                }
                if reading == Reading::Ordinary {
                    wrong.extend(wrong_point(&format!("{what}, made anew"), &written, handles[0], Some(CENTRE)));
                }
            }
        }
    }
    assert_none(&wrong);
}
