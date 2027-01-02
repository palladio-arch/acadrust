//! A step of a solid's history that sweeps, revolves, lofts or extrudes holds
//! whole curves, each with bits behind its last value that fill its last byte and
//! with its centre in the drawing's axes. Its record comes back as it is stored
//! while nobody changes the step.

mod stored_records;

use acadrust::entities::{Arc, Circle, EmbeddedEntity, Line};
use acadrust::objects::{
    DynamicBlockData, DynamicBlockObject, ObjectType, SolidHistoryLoft, SolidHistoryOperation,
    SolidHistoryRevolve, SolidHistorySweep,
};
use acadrust::types::DxfVersion::{
    self, AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
};
use acadrust::types::{Matrix3, Vector3};
use acadrust::{CadDocument, Handle};
use stored_records::*;

const FORMATS: [DxfVersion; 8] = [
    AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
];

/// No value of these curves is 0 or 1, so each takes 66 bits.
fn normal(n: usize) -> Vector3 {
    Vector3::new(0.3 + n as f64 / 7.0, -0.7, 0.9).normalize()
}

fn circle(n: usize) -> (EmbeddedEntity, usize, f64) {
    let mut circle = Circle::new();
    circle.normal = normal(n);
    circle.center = Vector3::new(1234.567 + n as f64, -89.013, 2.345);
    circle.radius = 2.5;
    let last = circle.normal.z;
    (EmbeddedEntity::Circle(circle), 7, last)
}

fn arc(n: usize) -> (EmbeddedEntity, usize, f64) {
    let mut arc = Arc::new();
    arc.normal = normal(n);
    arc.center = Vector3::new(77.123, 3.21 + n as f64, -4.56);
    (arc.radius, arc.start_angle, arc.end_angle) = (3.5, 0.25, 2.0 + n as f64 / 8.0);
    let last = arc.end_angle;
    (EmbeddedEntity::Arc(arc), 9, last)
}

fn line(n: usize) -> (EmbeddedEntity, usize, f64) {
    let mut line = Line::from_coords(2.5, 3.5, 4.5, 5.5, 6.5, 7.5);
    line.normal = normal(n);
    let last = line.normal.z;
    (EmbeddedEntity::Line(line), 9, last)
}

/// The steps with their classes and with the curves that each holds.
fn steps() -> Vec<(
    &'static str,
    &'static str,
    SolidHistoryOperation,
    Vec<(usize, f64)>,
)> {
    let [circles, arcs, lines] = [circle, arc, line].map(|make| [1, 2].map(make));
    let held = |curves: &[&(EmbeddedEntity, usize, f64)]| {
        curves
            .iter()
            .map(|(_, count, last)| (*count, *last))
            .collect()
    };
    let sweep = |profile: &(EmbeddedEntity, usize, f64), path: &(EmbeddedEntity, usize, f64)| {
        Box::new(SolidHistorySweep {
            sweep_entity: Some(profile.0.clone()),
            path_entity: Some(path.0.clone()),
            ..Default::default()
        })
    };
    vec![
        (
            "ACSH_SWEEP_CLASS",
            "AcDbShSweep",
            SolidHistoryOperation::Sweep(sweep(&circles[0], &lines[0])),
            held(&[&circles[0], &lines[0]]),
        ),
        (
            "ACSH_EXTRUSION_CLASS",
            "AcDbShExtrusion",
            SolidHistoryOperation::Extrusion(sweep(&arcs[0], &circles[1])),
            held(&[&arcs[0], &circles[1]]),
        ),
        (
            "ACSH_LOFT_CLASS",
            "AcDbShLoft",
            SolidHistoryOperation::Loft(Box::new(SolidHistoryLoft {
                cross_sections: vec![circles[0].0.clone(), arcs[1].0.clone()],
                guides: vec![lines[1].0.clone()],
                ..Default::default()
            })),
            held(&[&circles[0], &arcs[1], &lines[1]]),
        ),
        (
            "ACSH_REVOLVE_CLASS",
            "AcDbShRevolve",
            SolidHistoryOperation::Revolve(Box::new(SolidHistoryRevolve {
                revolve_angle: 1.25,
                sweep_entity: Some(arcs[0].0.clone()),
                ..Default::default()
            })),
            held(&[&arcs[0]]),
        ),
    ]
}

/// A drawing with each of the steps, in which ones fill the last byte of every
/// curve, and the steps' handles.
fn source(version: DxfVersion) -> (Vec<u8>, Vec<Handle>) {
    let mut document = CadDocument::with_version(version);
    let owner = document.header.named_objects_dict_handle;
    let mut handles = Vec::new();
    for (name, class, step, _) in steps() {
        let mut object = DynamicBlockObject::new(name, class);
        (object.handle, object.owner) = (document.allocate_handle(), owner);
        object.data = DynamicBlockData::SolidHistoryNode(step);
        handles.push(object.handle);
        document
            .named_objects_dictionary_mut()
            .unwrap()
            .add_entry(name, object.handle);
        document
            .objects
            .insert(object.handle, ObjectType::DynamicBlock(object));
    }
    let stored = Stored::open(&write(&document));
    let records: Vec<_> = handles
        .iter()
        .zip(steps())
        .map(|(handle, (name, _, _, curves))| {
            let mut record = stored.record(handle.value());
            for (count, last) in curves {
                let last = double(last);
                let behind = record
                    .bits
                    .windows(last.len())
                    .position(|bits| bits == last)
                    .unwrap_or_else(|| panic!("{version:?}: a curve of {name}"))
                    + last.len();
                let used = count * 66;
                let filling = behind..behind + used.next_multiple_of(8) - used;
                assert!(!filling.is_empty());
                let ones = vec![true; filling.len()];
                record.replace(filling, &ones);
            }
            record
        })
        .collect();
    (stored.with_records(&records), handles)
}

#[test]
fn a_step_comes_back_with_its_curves_as_they_are_stored() {
    // A centre that is turned into the axes of its curve and back is not always
    // the same.
    let axes = Matrix3::arbitrary_axis(normal(1));
    let EmbeddedEntity::Circle(circle) = circle(1).0 else {
        panic!("a circle")
    };
    let stored = axes * circle.center;
    assert_ne!(axes * (axes.transpose() * stored), stored);
    let mut faults = Vec::new();
    for version in FORMATS {
        let (file, handles) = source(version);
        let stated = Stored::open(&file);
        for way in WAYS {
            let mut document = read(&file, way);
            let written = Stored::open(&write(&document));
            for (handle, (name, ..)) in handles.iter().zip(steps()) {
                let handle = handle.value();
                if written.record(handle) != stated.record(handle) {
                    faults.push(format!("{version:?} {way:?}: {name}"));
                }
            }
            let revolution = *handles.last().unwrap();
            let Some(ObjectType::DynamicBlock(object)) = document.objects.get_mut(&revolution)
            else {
                panic!("the revolution");
            };
            let DynamicBlockData::SolidHistoryNode(SolidHistoryOperation::Revolve(step)) =
                &mut object.data
            else {
                panic!("the revolution");
            };
            step.revolve_angle = 0.5;
            let Some(ObjectType::DynamicBlock(object)) =
                read(&write(&document), way).objects.remove(&revolution)
            else {
                panic!("the revolution");
            };
            assert!(
                matches!(
                    &object.data,
                    DynamicBlockData::SolidHistoryNode(SolidHistoryOperation::Revolve(step))
                        if step.revolve_angle == 0.5
                ),
                "{version:?} {way:?}: a step that is changed"
            );
        }
    }
    assert_none(&faults);
}
