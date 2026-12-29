//! From AC1027 on the last reference of a layer's record leads to a visual
//! style, or it is empty. A drawing that is read and saved in the format it
//! came in has it as it was, while the visual style is there.
//!
//! The library reads the reference without a name and drops it, so it is read
//! here from the bits of each file's own record.

mod stored_records;

use acadrust::objects::{Dictionary, ObjectType};
use acadrust::tables::Layer;
use acadrust::types::DxfVersion::{self, AC1012, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032};
use acadrust::types::Color;
use acadrust::{CadDocument, Handle};
use stored_records::*;

/// The formats that have the reference.
const FORMATS: [DxfVersion; 2] = [AC1027, AC1032];
const EARLIER: [DxfVersion; 5] = [AC1012, AC1015, AC1018, AC1021, AC1024];
/// The kind of the reference: to something that has to be there, and that the
/// layer does not own.
const HARD_POINTER: u8 = 5;

/// A drawing of AutoCAD's in this format: its visual styles are AutoCAD's own.
fn drawing(version: DxfVersion) -> Vec<u8> {
    let path = match version {
        AC1027 => "issue1583/annotative-block-2013.dwg",
        AC1032 => "dynamic-blocks/point.dwg",
        _ => panic!("{version:?} has no such reference"),
    };
    std::fs::read(format!("tests/fixtures/{path}")).unwrap_or_else(|error| panic!("{path}: {error}"))
}

/// A drawing with two layers of its own and visual styles, the handles of the
/// layers and that of one style.
struct Made {
    file: Vec<u8>,
    layers: [u64; 2],
    style: u64,
}

const NAMES: [&str; 2] = ["Shaded", "Plain"];

fn add_layers(document: &mut CadDocument) -> [u64; 2] {
    NAMES.map(|name| {
        let mut layer = Layer::new(name);
        layer.handle = document.allocate_handle();
        let handle = layer.handle.value();
        document.layers.add(layer).unwrap();
        handle
    })
}

/// The entries of the drawing's dictionary of visual styles.
fn visual_styles(document: &mut CadDocument) -> &mut Dictionary {
    let handle = document.header.acad_visualstyle_dict_handle;
    match document.objects.get_mut(&handle) {
        Some(ObjectType::Dictionary(styles)) => styles,
        other => panic!("the dictionary of visual styles: {other:?}"),
    }
}

fn plain(version: DxfVersion) -> Made {
    let mut document = read(&drawing(version), Way::Stored);
    let layers = add_layers(&mut document);
    let style = visual_styles(&mut document).entries.last().expect("a visual style").1;
    assert!(matches!(document.objects.get(&style), Some(ObjectType::VisualStyle(_))), "{version:?}");
    Made { file: write(&document), layers, style: style.value() }
}

/// The last reference of a layer: its kind and its number.
fn last_reference(file: &[u8], layer: u64) -> (u8, u64) {
    let record = Stored::open(file).record(layer);
    assert_eq!(record.code, LAYER);
    let place = record.places_of_references().pop().expect("a reference");
    Walk::new(&record.bits, place.start).handle()
}

/// The first of the two layers names `target`, the other one nothing.
fn naming(version: DxfVersion, target: impl Fn(&Made) -> u64) -> Made {
    let made = plain(version);
    let target = target(&made);
    let file = Stored::open(&made.file).with_changed(|record| {
        if record.handle == made.layers[0] {
            let place = record.places_of_references().pop().expect("a reference");
            record.replace(place, &reference(HARD_POINTER, target));
        }
    });
    assert_eq!(last_reference(&file, made.layers[0]), (HARD_POINTER, target), "{version:?}: the source has it");
    assert_eq!(last_reference(&file, made.layers[1]).1, 0, "{version:?}: the other layer has none");
    Made { file, ..made }
}

fn naming_the_style(version: DxfVersion) -> Made {
    naming(version, |made| made.style)
}

/// The layer has the reference in each file that `save` makes of the drawing.
fn check(save: impl Fn(CadDocument) -> Vec<u8>) {
    let mut faults = Vec::new();
    for version in FORMATS {
        let made = naming_the_style(version);
        for way in WAYS {
            let written = save(read(&made.file, way));
            let there = Stored::open(&written).records().iter().any(|record| record.handle == made.style);
            assert!(there, "{version:?} {way:?}: the visual style is written");
            let now = last_reference(&written, made.layers[0]);
            if now != (HARD_POINTER, made.style) {
                faults.push(format!("{version:?} {way:?}: {:X} became {now:X?}", made.style));
            }
        }
    }
    assert_none(&faults);
}

#[test]
fn a_layer_keeps_its_reference_to_a_visual_style() {
    check(|document| write(&document));
}

#[test]
fn a_layer_of_a_cloned_document_keeps_its_reference_to_a_visual_style() {
    check(|document| write(&document.clone()));
}

/// The caller changes something else of the layer.
#[test]
fn a_recoloured_layer_keeps_its_reference_to_a_visual_style() {
    check(|mut document| {
        document.layers.get_mut(NAMES[0]).unwrap().color = Color::Index(3);
        write(&document)
    });
}

/// The whole record is the source's, not the reference alone.
#[test]
fn the_record_of_a_layer_with_a_visual_style_is_written_as_read() {
    let mut faults = Vec::new();
    for version in FORMATS {
        let made = naming_the_style(version);
        let record = Stored::open(&made.file).record(made.layers[0]);
        for way in WAYS {
            let now = Stored::open(&write(&read(&made.file, way))).record(made.layers[0]);
            if now != record {
                faults.push(format!("{version:?} {way:?}: {} became {}", shown(&record.bits), shown(&now.bits)));
            }
        }
    }
    assert_none(&faults);
}

#[test]
fn control_a_layer_without_a_visual_style_keeps_the_empty_reference() {
    for version in FORMATS {
        let made = naming_the_style(version);
        let layers: Vec<_> = Stored::open(&made.file).records().into_iter()
            .filter(|record| record.code == LAYER && record.handle != made.layers[0]).collect();
        assert!(layers.len() > 1);
        for way in WAYS {
            let file = write(&read(&made.file, way));
            let written = Stored::open(&file).records();
            for record in &layers {
                let what = format!("{version:?} {way:?}: layer {:X}", record.handle);
                // The ordinary way of reading makes the layers of annotative
                // copies anew, or leaves them out.
                if way == Way::Stored || record.handle == made.layers[1] {
                    assert!(written.contains(record), "{what}");
                } else if written.iter().any(|now| now.handle == record.handle && now.code == LAYER) {
                    assert_eq!(last_reference(&file, record.handle).1, 0, "{what}");
                }
            }
        }
    }
}

/// Taken out, or gone and another object under its handle.
#[test]
fn control_a_reference_to_a_visual_style_that_is_gone_is_written_empty() {
    for version in FORMATS {
        let made = naming_the_style(version);
        let handle = Handle::new(made.style);
        for way in WAYS {
            for reused in [false, true] {
                let mut document = read(&made.file, way);
                assert!(matches!(document.objects.remove(&handle), Some(ObjectType::VisualStyle(_))));
                visual_styles(&mut document).entries.retain(|entry| entry.1 != handle);
                if reused {
                    let mut other = Dictionary::new();
                    other.handle = handle;
                    other.owner = document.header.named_objects_dict_handle;
                    document.objects.insert(handle, ObjectType::Dictionary(other));
                    document.named_objects_dictionary_mut().unwrap().add_entry("Other", handle);
                }
                let written = write(&document);
                let there = Stored::open(&written).records().iter().any(|record| record.handle == made.style);
                assert_eq!(there, reused, "{version:?} {way:?}: a record under the handle");
                assert_eq!(last_reference(&written, made.layers[0]).1, 0, "{version:?} {way:?}, reused {reused}");
            }
        }
    }
}

/// The reference is that of a visual style and of nothing else.
#[test]
fn control_a_reference_to_an_object_of_another_kind_is_written_empty() {
    for version in FORMATS {
        // The number of the dictionary that every drawing begins with.
        let made = naming(version, |_| 0xC);
        for way in WAYS {
            let written = write(&read(&made.file, way));
            assert_eq!(last_reference(&written, made.layers[0]).1, 0, "{version:?} {way:?}");
        }
    }
}

#[test]
fn control_a_new_layer_has_an_empty_reference() {
    for version in FORMATS {
        let made = naming_the_style(version);
        for way in WAYS {
            let mut document = read(&made.file, way);
            // One beside the others, and one under the handle of the layer that
            // names the visual style.
            let taken = document.layers.remove(NAMES[0]).unwrap().handle;
            let handles = [document.allocate_handle(), taken];
            for (at, handle) in handles.into_iter().enumerate() {
                let mut layer = Layer::new(format!("Added {at}"));
                layer.handle = handle;
                document.layers.add(layer).unwrap();
            }
            let written = write(&document);
            for handle in handles {
                assert_eq!(last_reference(&written, handle.value()).1, 0, "{version:?} {way:?}: layer {handle:?}");
            }
        }
    }
}

/// A save in another format is the same file whether the layer named a visual
/// style or not.
#[test]
fn control_a_save_in_another_format_does_not_have_the_reference() {
    for version in FORMATS {
        let with = naming_the_style(version);
        let without = plain(version);
        assert_eq!((with.style, with.layers), (without.style, without.layers));
        for way in WAYS {
            for target in EARLIER.into_iter().chain(FORMATS).filter(|&target| target != version) {
                let what = format!("{version:?} {way:?} as {target:?}");
                assert!(saved_as(&with.file, way, target) == saved_as(&without.file, way, target), "{what}");
            }
        }
    }
}

/// The formats before AC1027 have no such reference: their layers come back bit
/// for bit.
#[test]
fn control_the_layers_of_the_earlier_formats_are_written_as_read() {
    for version in EARLIER {
        let mut document = CadDocument::with_version(version);
        add_layers(&mut document);
        let source = write(&document);
        for way in WAYS {
            let written = Stored::open(&write(&read(&source, way))).records();
            for record in Stored::open(&source).records().iter().filter(|record| record.code == LAYER) {
                assert!(written.contains(record), "{version:?} {way:?}: layer {:X}", record.handle);
            }
        }
    }
}
