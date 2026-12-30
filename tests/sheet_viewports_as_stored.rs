//! A viewport on a sheet goes back as it is stored when a drawing that nobody
//! changed is saved in the format it was read in.
//!
//! So does every other drawn record from AC1018 on. The reader gives each viewport
//! on a sheet a number, which a DWG does not hold, and that is no change of it.
//! One that is made anew loses what this library writes otherwise, the bits
//! beside a true colour for one.
//!
//! The greater part of these tests is about a viewport that somebody changed, or
//! whose record has to change since something beside it did, the tests whose
//! name begins with `control`: a save that copies these records still writes what
//! the drawing says. The numbers have to stay as they are too: other programs' DXF
//! and callers go by them.
//!
//! Each test holds the saved file by its records, in the formats from AC1018 on
//! and in both ways of reading, unless it says another format.

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/own_bits.rs"]
mod own_bits;

use acadrust::entities::{Line, Viewport};
use acadrust::io::dwg::dwg_stream_readers::object_reader::entities::{read_viewport, ViewportData};
use acadrust::io::dwg::DwgVersion;
use acadrust::objects::ObjectType;
use acadrust::types::{Color, Vector3};
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};
use dwg_records::{assert_none, read, read_without_bytes, write, Reading, Records, FORMATS, READINGS};
use own_bits::{add_layer, as_bits, block_header, block_of, references, with_bits, with_changed, written_with_own_bits};
use std::{collections::BTreeMap, sync::Arc};

const LAYER: &str = "Own layer";
const RED: u8 = 0x12;
const GREEN: u8 = 0x34;
const BLUE: u8 = 0x56;

struct Source {
    file: Vec<u8>,
    /// The blocks of the sheet that is shown and of the other.
    sheets: [Handle; 2],
    /// Each viewport with its sheet and the number that a reading gives it.
    viewports: Vec<(Handle, usize, i16)>,
    /// The layers that a viewport can freeze.
    frozen: [Handle; 2],
}

/// Two sheets: the one that is shown has the viewport of the paper and two
/// more, the other that of the paper and one more. All but those of the paper
/// have a layer, a colour and a frozen layer of their own, and all have bits
/// that no save writes.
fn source(version: DxfVersion) -> Source {
    let mut doc = CadDocument::with_version(version);
    add_layer(&mut doc, LAYER);
    add_layer(&mut doc, "Another layer");
    let frozen = [add_layer(&mut doc, "Frozen"), add_layer(&mut doc, "Frozen later")];
    doc.add_layout("Second").unwrap();
    let mut add = |sheet: &str, id: i16, at: f64| {
        let mut viewport = Viewport::new();
        viewport.id = id;
        viewport.center = Vector3::new(at, 100.0, 0.0);
        viewport.width = 80.0;
        viewport.height = 60.0;
        viewport.view_center = Vector3::new(at / 2.0, 7.0, 0.0);
        viewport.view_height = 300.0;
        if id > 1 {
            viewport.common.layer = LAYER.into();
            viewport.common.color = Color::Rgb { r: RED, g: GREEN, b: BLUE };
            viewport.frozen_layers = vec![frozen[0]];
        }
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(viewport)), sheet).unwrap()
    };
    let added = [("Layout1", 1, 50.0), ("Layout1", 2, 150.0), ("Layout1", 3, 250.0), ("Second", 2, 150.0)]
        .map(|(sheet, id, at)| (add(sheet, id, at), usize::from(sheet == "Second"), id));

    let sheet = |name: &str| {
        doc.objects
            .values()
            .find_map(|object| match object {
                ObjectType::Layout(layout) if layout.name == name => Some((layout.block_record, layout.viewports.clone())),
                _ => None,
            })
            .expect("sheet")
    };
    let ((first, _), (second, of_second)) = (sheet("Layout1"), sheet("Second"));
    // The second sheet came with the viewport of its paper.
    let mut viewports = vec![(of_second[0], 1, 1)];
    viewports.extend(added);
    let handles: Vec<Handle> = viewports.iter().map(|(viewport, ..)| *viewport).collect();
    let file = written_with_own_bits(&mut doc, &handles);
    let source = Source { file, sheets: [first, second], viewports, frozen };

    let records = Records::of(&source.file);
    for (viewport, sheet, number) in &source.viewports {
        let common = records.common(viewport.value());
        let owner = if *sheet == 0 { (1, 0) } else { (0, second.value()) };
        assert_eq!((common.entity_mode, common.owner_handle), owner, "{version:?}: the source: {viewport:X}");
        let names = references(&records, viewport.value());
        assert_eq!(names.contains(&source.frozen[0].value()), *number > 1, "{version:?}: the source: {viewport:X}");
    }
    source
}

impl Source {
    /// The viewports that have a layer and more of their own.
    fn own(&self) -> impl Iterator<Item = Handle> + '_ {
        self.viewports.iter().filter(|(.., number)| *number > 1).map(|(viewport, ..)| *viewport)
    }
}

fn for_each_reading(mut check: impl FnMut(&Source, Reading, &mut Vec<String>)) {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let source = source(version);
        for reading in READINGS {
            let mut here = Vec::new();
            check(&source, reading, &mut here);
            wrong.extend(here.into_iter().map(|what| format!("{version:?} {reading:?}: {what}")));
        }
    }
    assert_none(&wrong);
}

fn viewport(doc: &CadDocument, handle: Handle) -> &Viewport {
    match doc.get_entity(handle) {
        Some(EntityType::Viewport(viewport)) => viewport,
        other => panic!("{handle:X}: {other:?}"),
    }
}

/// The values that a viewport's record has behind its common data.
fn stored(records: &Records, handle: Handle) -> ViewportData {
    let (_, mut bits) = records.drawn(handle.value());
    let version = DwgVersion::from_dxf_version(records.version).expect("format");
    let data = read_viewport(&mut bits, version, records.version);
    bits.check_error().unwrap_or_else(|error| panic!("{handle:X}: {error}"));
    data
}

fn is_as_stored(before: &Records, after: &Records, handle: Handle) -> bool {
    after.holds(handle.value()) && after.bytes(handle.value()) == before.bytes(handle.value())
}

// ── As stored ───────────────────────────────────────────────────────────────

/// The viewports of drawings that other programs wrote. Each sheet of a drawing
/// begins with number 1.
///
/// The ordinary reading puts the copies of an annotative object together again
/// and takes their layers out of the drawing, also out of what a viewport
/// freezes. A viewport whose record names such a layer was changed by the
/// reading itself, and it alone is made anew.
#[test]
fn viewports_of_drawings_nobody_changed_go_back_as_stored() {
    const DRAWINGS: [(&str, &[u8], usize); 5] = [
        ("2007", include_bytes!("fixtures/issue1583/annotative-mixed-2007.dwg"), 5),
        ("2010", include_bytes!("fixtures/issue1583/annotative-mixed-2010.dwg"), 5),
        ("2018, constraints", include_bytes!("fixtures/dynamic-blocks/constraints.dwg"), 2),
        ("2018, states", include_bytes!("fixtures/viewport-status-flags/viewport-status-flags.dwg"), 3),
        ("2018, polylines", include_bytes!("fixtures/subentity-data/subentities-AC1032.dwg"), 1),
    ];
    let mut wrong = Vec::new();
    for (name, file, count) in DRAWINGS {
        let before = Records::of(file);
        let source = read(file, Reading::Stored);
        for reading in READINGS {
            let doc = read(file, reading);
            let gone = doc.recomposed_layer_handles();
            let freezes_gone =
                |doc: &CadDocument, handle| viewport(doc, handle).frozen_layers.iter().any(|layer| gone.contains(layer));
            let numbers = |doc: &CadDocument| -> BTreeMap<Handle, i16> {
                doc.entities()
                    .filter_map(|entity| match entity {
                        EntityType::Viewport(viewport) => Some((viewport.common.handle, viewport.id)),
                        _ => None,
                    })
                    .collect()
            };
            let given = numbers(&doc);
            assert_eq!(given.len(), count, "{name} {reading:?}: its viewports");
            let mut sorted: Vec<i16> = given.values().copied().collect();
            sorted.sort_unstable();
            let wanted: Vec<i16> = (1..).take(count).collect();
            assert_eq!(sorted, wanted, "{name} {reading:?}: the numbers of its one sheet");
            let saved = write(&doc);
            let after = Records::of(&saved);
            let written = read(&saved, Reading::Stored);
            for handle in given.keys() {
                let is_changed = freezes_gone(&source, *handle);
                if is_as_stored(&before, &after, *handle) == is_changed {
                    let what = if is_changed { "the source's" } else { "another" };
                    wrong.push(format!("{name} {reading:?}: {handle:X} is {what}"));
                }
                if freezes_gone(&written, *handle) {
                    wrong.push(format!("{name} {reading:?}: {handle:X} names a layer that is gone"));
                }
            }
            assert_eq!(numbers(&read(&saved, reading)), given, "{name} {reading:?}: the numbers of the saved drawing");
        }
    }
    assert_none(&wrong);
}

/// The same in every format, on the sheet that is shown and on another.
#[test]
fn viewports_with_data_of_their_own_go_back_as_stored() {
    for_each_reading(|source, reading, wrong| {
        let before = Records::of(&source.file);
        let doc = read(&source.file, reading);
        let after = Records::of(&write(&doc));
        for (handle, sheet, number) in &source.viewports {
            assert_eq!(viewport(&doc, *handle).id, *number, "{reading:?}: {handle:X}: its number");
            if !is_as_stored(&before, &after, *handle) {
                wrong.push(format!("{handle:X}, number {number} on sheet {sheet}, is another"));
            }
        }
    });
}

/// Beside a true colour a record has room for the number of a colour, and its
/// first byte says what kind of colour it is. A save writes the nearest number,
/// 148 here, and one kind.
#[test]
fn a_viewport_keeps_the_bits_beside_a_true_colour() {
    for_each_reading(|source, reading, wrong| {
        for (what, number, kind) in [("number", 7, 0xC2), ("kind", 148, 0x00)] {
            let records = Records::of(&source.file);
            let changed: Vec<_> = source
                .own()
                .map(|handle| {
                    let handle = handle.value();
                    // The word also says whether a transparency follows.
                    let word = if records.common(handle).transparency.is_by_layer() { 0x80 } else { 0xA0 };
                    let colour = |number: u8, kind: u8| {
                        format!("00{}00{}", as_bits(&[number, word]), as_bits(&[BLUE, GREEN, RED, kind]))
                    };
                    (handle, with_bits(records.bytes(handle), &colour(148, 0xC2), &colour(number, kind)))
                })
                .collect();
            let file = with_changed(&source.file, &changed);
            let before = Records::of(&file);
            let after = Records::of(&write(&read(&file, reading)));
            for handle in source.own() {
                let color = before.common(handle.value()).color;
                assert_eq!(color, Color::Rgb { r: RED, g: GREEN, b: BLUE }, "the source: the {what}");
                if !is_as_stored(&before, &after, handle) {
                    wrong.push(format!("{handle:X} lost the {what} beside its colour"));
                }
            }
        }
    });
}

/// A change of one viewport is no change of another on the same sheet.
#[test]
fn viewports_beside_a_changed_one_go_back_as_stored() {
    for_each_reading(|source, reading, wrong| {
        let before = Records::of(&source.file);
        let changed = source.own().next().expect("viewport");
        let mut doc = read(&source.file, reading);
        doc.get_entity_mut(changed).expect("viewport").common_mut().layer = "Another layer".into();
        let after = Records::of(&write(&doc));
        assert!(!is_as_stored(&before, &after, changed), "the changed one is another");
        for (handle, ..) in source.viewports.iter().filter(|(handle, ..)| *handle != changed) {
            if !is_as_stored(&before, &after, *handle) {
                wrong.push(format!("{handle:X}, beside the changed one, is another"));
            }
        }
    });
}

// ── What somebody changed, or what changed beside it ────────────────────────

/// Two ways to change a viewport. The second leaves the stored bytes on it.
#[test]
fn control_a_changed_viewport_is_saved_as_changed() {
    type Way = fn(&mut CadDocument, Handle, &dyn Fn(&mut Viewport));
    fn inside(entity: &mut EntityType) -> &mut Viewport {
        match entity {
            EntityType::Viewport(viewport) => viewport,
            other => panic!("{other:?}"),
        }
    }
    let ways: [(&str, Way); 2] = [
        ("in the document", |doc, handle, change| change(inside(doc.get_entity_mut(handle).expect("viewport")))),
        ("taken out and put back", |doc, handle, change| {
            let mut taken = doc.remove_entity_arc(handle).expect("viewport");
            change(inside(Arc::make_mut(&mut taken)));
            assert_eq!(doc.restore_entity_arc(taken), Some(handle));
        }),
    ];
    for_each_reading(|source, reading, wrong| {
        for (how, way) in ways {
            for handle in source.own() {
                for what in ["view", "scale", "place", "layer", "frozen layers"] {
                    let mut doc = read(&source.file, reading);
                    let [_, later] = source.frozen;
                    way(&mut doc, handle, &|viewport| match what {
                        "view" => {
                            viewport.view_target = Vector3::new(1.0, 2.0, 3.0);
                            viewport.view_center = Vector3::new(8.0, 9.0, 0.0);
                        }
                        "scale" => viewport.view_height = 1200.0,
                        "place" => viewport.center = Vector3::new(33.0, 44.0, 0.0),
                        "layer" => viewport.common.layer = "Another layer".into(),
                        _ => viewport.frozen_layers = vec![later],
                    });
                    let after = Records::of(&write(&doc));
                    let data = stored(&after, handle);
                    let named = references(&after, handle.value());
                    let layer = doc.layers.get("Another layer").expect("layer").handle.value();
                    let is_saved = match what {
                        "view" => {
                            data.view_target == Vector3::new(1.0, 2.0, 3.0)
                                && (data.view_center.x, data.view_center.y) == (8.0, 9.0)
                        }
                        "scale" => data.view_height == 1200.0,
                        "place" => data.center == Vector3::new(33.0, 44.0, 0.0),
                        "layer" => after.common(handle.value()).layer_handle == layer,
                        _ => named.contains(&later.value()) && !named.contains(&source.frozen[0].value()),
                    };
                    if !is_saved {
                        wrong.push(format!("{handle:X}, changed {how}: its {what} is the old one"));
                    }
                }
            }
        }
    });
}

/// Nobody asked for a change of the viewport: a layer of the same name has
/// another handle, and the viewport's bytes name the one that is gone.
#[test]
fn control_a_viewport_names_the_layer_that_was_made_again() {
    check_layer(|doc| {
        let mut layer = doc.layers.remove(LAYER).expect("layer");
        layer.handle = doc.allocate_handle();
        let new = layer.handle;
        doc.layers.add(layer).unwrap();
        new
    });
}

#[test]
fn control_a_viewport_whose_layer_is_gone_is_on_the_layer_that_every_drawing_has() {
    check_layer(|doc| {
        doc.layers.remove(LAYER).expect("layer");
        doc.layers.get("0").expect("layer").handle
    });
}

fn check_layer(change: impl Fn(&mut CadDocument) -> Handle) {
    for_each_reading(|source, reading, wrong| {
        let mut doc = read(&source.file, reading);
        let layer = change(&mut doc);
        let after = Records::of(&write(&doc));
        for handle in source.own() {
            let named = after.common(handle.value()).layer_handle;
            if named != layer.value() {
                wrong.push(format!("{handle:X} names the layer {named:X}, not {layer:X}"));
            }
        }
    });
}

/// A DWG has no place for the number. Another one is no change of the record's
/// values, and a reader gives its own again.
#[test]
fn control_another_number_alone_changes_nothing_that_is_saved() {
    for_each_reading(|source, reading, wrong| {
        let before = Records::of(&source.file);
        let (handle, _, number) = *source.viewports.last().expect("viewport");
        let mut doc = read(&source.file, reading);
        match doc.get_entity_mut(handle) {
            Some(EntityType::Viewport(viewport)) => viewport.id = 9,
            other => panic!("{other:?}"),
        }
        let file = write(&doc);
        let after = Records::of(&file);
        let [had, has] = [&before, &after]
            .map(|records| format!("{:?} {:X?}", stored(records, handle), references(records, handle.value())));
        if had != has {
            wrong.push(format!("{handle:X} says {has}, not {had}"));
        }
        let again = viewport(&read(&file, reading), handle).id;
        if again != number {
            wrong.push(format!("{handle:X} has number {again} in the saved drawing, not {number}"));
        }
    });
}

/// The viewports of the sheet that is shown have no owner in their records, and
/// say by their mode that they are on it. With another sheet shown the same
/// bytes would put them on that one.
#[test]
fn control_viewports_stay_on_their_sheet_when_another_is_shown() {
    for_each_reading(|source, reading, wrong| {
        let [first, second] = source.sheets;
        let mut doc = read(&source.file, reading);
        doc.header.paper_space_block_handle = second;
        let file = write(&doc);
        let after = Records::of(&file);
        for (handle, sheet, _) in &source.viewports {
            let common = after.common(handle.value());
            let on = match common.entity_mode {
                1 => second.value(),
                0 => common.owner_handle,
                other => panic!("{handle:X}: mode {other}"),
            };
            let own = [first, second][*sheet];
            if on != own.value() {
                wrong.push(format!("{handle:X} of the sheet {own:X} says that it is on {on:X}"));
            }
        }
    });
}

/// The bytes are those of one format. In a file of another they are no record.
#[test]
fn control_viewports_are_made_anew_for_another_format() {
    for_each_reading(|source, reading, wrong| {
        let before = Records::of(&source.file);
        for format in [DxfVersion::AC1015].into_iter().chain(FORMATS).filter(|format| *format != before.version) {
            let mut doc = read(&source.file, reading);
            doc.version = format;
            let after = Records::of(&write(&doc));
            for (handle, ..) in &source.viewports {
                let [had, has] = [&before, &after].map(|records| {
                    let data = stored(records, *handle);
                    let common = records.common(handle.value());
                    let place = (common.layer_handle, common.entity_mode, common.owner_handle);
                    (place, data.center, data.width, data.view_height, data.view_center, data.frozen_layer_count)
                });
                if had != has {
                    wrong.push(format!("in {format:?} {handle:X} says {has:?}, not {had:?}"));
                }
            }
        }
    });
}

/// Before AC1018 no drawn record is copied: the bytes are those that a save
/// writes which has none to copy.
#[test]
fn control_viewports_before_ac1018_are_made_anew() {
    let source = source(DxfVersion::AC1015);
    let before = Records::of(&source.file);
    for reading in READINGS {
        let made = Records::of(&write(&read_without_bytes(&source.file, reading)));
        let after = Records::of(&write(&read(&source.file, reading)));
        let has_own_bits = source.viewports.iter().any(|(handle, ..)| !is_as_stored(&before, &made, *handle));
        assert!(has_own_bits, "{reading:?}: a record of the source has bits of its own");
        for (handle, ..) in &source.viewports {
            assert!(is_as_stored(&made, &after, *handle), "{reading:?}: {handle:X} is not what a save makes");
        }
    }
}

/// A viewport more has no bytes, and is on its sheet beside those that have.
#[test]
fn control_a_new_viewport_is_saved_with_the_sheet() {
    for_each_reading(|source, reading, wrong| {
        let mut doc = read(&source.file, reading);
        let mut new = Viewport::new();
        new.id = 4;
        new.center = Vector3::new(350.0, 100.0, 0.0);
        new.view_height = 77.0;
        let new = doc.add_entity_to_layout(EntityType::Viewport(Box::new(new)), "Layout1").unwrap();
        let line = doc
            .add_entity_to_layout(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 9.0, 9.0, 0.0)), "Second")
            .unwrap();
        let file = write(&doc);
        let after = Records::of(&file);
        let data = stored(&after, new);
        if (data.center.x, data.view_height) != (350.0, 77.0) {
            wrong.push(format!("the new viewport says {data:?}"));
        }
        for (sheet, added) in [(0, new), (1, line)] {
            let listed = block_header(&file, source.sheets[sheet]).1.entity_handles;
            let own = source.viewports.iter().filter(|(_, on, _)| *on == sheet).map(|(handle, ..)| *handle);
            for handle in own.chain([added]) {
                if !listed.contains(&handle.value()) {
                    wrong.push(format!("sheet {sheet} lists {listed:X?} and not {handle:X}"));
                }
            }
        }
        let again = read(&file, reading);
        for (handle, _, number) in source.viewports.iter().chain([&(new, 0, 4)]) {
            let given = viewport(&again, *handle).id;
            if given != *number {
                wrong.push(format!("{handle:X} has number {given} in the saved drawing, not {number}"));
            }
        }
        assert!(block_of(&again, source.sheets[0]).is_paper_space());
    });
}
