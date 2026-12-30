//! The two records that enclose a block in a DWG, its begin and its end, go
//! back as they are stored when a drawing that nobody changed is saved in the
//! format it was read in.
//!
//! So does every other drawn record from AC1018 on. A begin and an end that are
//! made anew lose what this library writes otherwise: the begin's own name,
//! where it is not the one the library would give it, and the bits beside a true
//! colour.
//!
//! The begin says things that the drawing holds elsewhere: the block's name,
//! and for an unnamed block its place in the list of blocks. So the greater
//! part of these tests is about a begin or an end that somebody changed, or
//! that has to change since something beside it did, the tests whose name begins
//! with `control`: a save that copies the two records still writes what the
//! drawing says.
//!
//! Each test holds the saved file by its records, in the formats from AC1018 on
//! and in both ways of reading, unless it says another format.

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/own_bits.rs"]
mod own_bits;

use acadrust::entities::{EntityCommon, Line};
use acadrust::io::dwg::dwg_stream_readers::object_reader::EntityCommonData;
use acadrust::tables::AppId;
use acadrust::types::{Color, Vector3};
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};
use dwg_records::{assert_none, read, read_without_bytes, write, Reading, Records, FORMATS, READINGS};
use own_bits::{
    add_block, add_layer, as_bits, begin_name, block_header, block_of, letters, with_bits, with_changed,
    written_with_own_bits,
};
use std::collections::BTreeMap;
use std::sync::Arc;

const LAYER: &str = "Own layer";
const APPLICATION: &str = "OWN_APPLICATION";
const RED: u8 = 0x12;
const GREEN: u8 = 0x34;
const BLUE: u8 = 0x56;

/// The records of one block: its own, its begin and its end.
#[derive(Copy, Clone, Debug)]
struct Block {
    record: Handle,
    begin: Handle,
    end: Handle,
}

struct Source {
    file: Vec<u8>,
    /// By the name that the document has for them after a reading.
    blocks: BTreeMap<&'static str, Block>,
}

impl Source {
    fn block(&self, name: &str) -> Block {
        self.blocks[name]
    }

    fn markers(&self) -> Vec<Handle> {
        self.blocks.values().flat_map(|block| [block.begin, block.end]).collect()
    }
}

fn block(doc: &CadDocument, name: &str) -> Block {
    let record = doc.block_records.get(name).unwrap_or_else(|| panic!("no block {name}"));
    Block { record: record.handle, begin: record.block_entity_handle, end: record.block_end_handle }
}

/// Both spaces, a second sheet, two named blocks and three unnamed ones, in this
/// order in the list of blocks. The begins and ends of the blocks "Named" and
/// "*U3" have a layer, a true colour and extended data of their own, and all of
/// them have bits that no save writes.
fn source(version: DxfVersion) -> Source {
    let mut doc = CadDocument::with_version(version);
    add_layer(&mut doc, LAYER);
    add_layer(&mut doc, "Another layer");
    let mut application = AppId::new(APPLICATION);
    application.handle = doc.allocate_handle();
    doc.app_ids.add(application).unwrap();
    for name in ["Named", "*U1", "Another", "*U3", "*U4"] {
        let owner = add_block(&mut doc, name);
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 5.0, 5.0, 0.0);
        line.common.owner_handle = owner;
        doc.add_entity(EntityType::Line(line)).unwrap();
    }
    doc.add_layout("Second").unwrap();

    // The begins and ends are entities of the document once it is read.
    let mut doc = read(&write(&doc), Reading::Stored);
    for name in ["Named", "*U3"] {
        let block = block(&doc, name);
        for (marker, text) in [(block.begin, "of a begin"), (block.end, "of an end")] {
            let common = doc.get_entity_mut(marker).expect("marker").common_mut();
            common.layer = LAYER.into();
            common.color = Color::Rgb { r: RED, g: GREEN, b: BLUE };
            common.extended_data.upsert_record(data(text));
        }
    }
    let blocks: BTreeMap<_, _> =
        ["*Model_Space", "*Paper_Space", "Named", "*U1", "Another", "*U3", "*U4", "*Paper_Space0"]
            .into_iter()
            .map(|name| (name, block(&doc, name)))
            .collect();
    let mut source = Source { file: Vec::new(), blocks };
    source.file = written_with_own_bits(&mut doc, &source.markers());

    let records = Records::of(&source.file);
    for (name, block) in &source.blocks {
        assert_eq!(begin_name(&records, block.begin.value()), *name, "{version:?}: the source");
    }
    source
}

fn data(text: &str) -> ExtendedDataRecord {
    let mut data = ExtendedDataRecord::new(APPLICATION);
    data.add_value(XDataValue::String(text.into()));
    data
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

/// What a begin or an end in the file says of itself that another could say.
#[derive(Debug, PartialEq)]
struct Said {
    /// The begin's name.
    name: Option<String>,
    owner: u64,
    layer: u64,
    color: Color,
    /// The text of the extended data, in the bytes of the format.
    data: Vec<(u64, Vec<u8>)>,
}

/// `spaces` are the handles of the active sheet's block and the model space's,
/// which a record names by its mode.
fn said(records: &Records, marker: Handle, is_begin: bool, spaces: (Handle, Handle)) -> Said {
    let common = records.common(marker.value());
    Said {
        name: is_begin.then(|| begin_name(records, marker.value())),
        owner: match common.entity_mode {
            1 => spaces.0.value(),
            2 => spaces.1.value(),
            _ => common.owner_handle,
        },
        layer: common.layer_handle,
        color: common.color,
        data: common.common.eed_raw,
    }
}

fn spaces(doc: &CadDocument) -> (Handle, Handle) {
    (doc.header.paper_space_block_handle, doc.header.model_space_block_handle)
}

fn not_as_stored(before: &Records, after: &Records, markers: &[Handle]) -> Vec<String> {
    markers
        .iter()
        .map(|marker| marker.value())
        .filter(|marker| !after.holds(*marker) || after.bytes(*marker) != before.bytes(*marker))
        .map(|marker| format!("{marker:X}"))
        .collect()
}

// ── As stored ───────────────────────────────────────────────────────────────

/// Drawings of AutoCAD's, which writes the reference to the owner by its
/// distance and fills the last byte with ones. An ordinary reading can put
/// annotative objects together again and take their blocks away, by which the
/// unnamed ones behind them get another number: such a drawing is held by the
/// reading as stored alone.
#[test]
fn begins_and_ends_of_drawings_nobody_changed_go_back_as_stored() {
    const DRAWINGS: [(&str, &[u8]); 13] = [
        ("2004", include_bytes!("fixtures/annotative-mtext-columns/annotative-columns-2004.dwg")),
        ("2007, columns", include_bytes!("fixtures/annotative-mtext-columns/annotative-columns-2007.dwg")),
        ("2007, a block", include_bytes!("fixtures/issue1583/annotative-block-2007.dwg")),
        ("2007, a dimension", include_bytes!("fixtures/issue1583/annotative-single-2007.dwg")),
        ("2010", include_bytes!("fixtures/issue1583/annotative-mixed-2010.dwg")),
        ("2013, a block", include_bytes!("fixtures/issue1583/annotative-block-2013.dwg")),
        ("2013, a dimension", include_bytes!("fixtures/associative/dimassoc-perpendicular.dwg")),
        ("2018, unnamed blocks", include_bytes!("anonymous-names.dwg")),
        ("2018, constraints", include_bytes!("fixtures/dynamic-blocks/constraints.dwg")),
        ("2018, a lookup", include_bytes!("fixtures/dynamic-blocks/lookup.dwg")),
        ("2018, a point", include_bytes!("fixtures/dynamic-blocks/point.dwg")),
        ("2018, an angle", include_bytes!("fixtures/dynamic-blocks/polar.dwg")),
        ("2018, a block", include_bytes!("fixtures/issue1583/annotative-block-2018.dwg")),
    ];
    let mut wrong = Vec::new();
    let mut held = [0; 2];
    for (name, file) in DRAWINGS {
        let before = Records::of(file);
        let blocks = |doc: &CadDocument| -> Vec<Block> {
            doc.block_records.iter().map(|record| block(doc, &record.name)).collect()
        };
        let own = blocks(&read(file, Reading::Stored));
        for reading in READINGS {
            let doc = read(file, reading);
            if reading == Reading::Ordinary && blocks(&doc).len() != own.len() {
                continue;
            }
            let markers: Vec<Handle> = own.iter().flat_map(|block| [block.begin, block.end]).collect();
            assert!(markers.len() >= 8, "{name}: {} begins and ends", markers.len());
            held[usize::from(reading == Reading::Stored)] += markers.len();
            let other = not_as_stored(&before, &Records::of(&write(&doc)), &markers);
            if !other.is_empty() {
                wrong.push(format!("{name} {reading:?}: {} of {} are other: {}", other.len(), markers.len(), other.join(" ")));
            }
        }
    }
    assert!(held[0] >= 60 && held[1] >= 150, "begins and ends held in the two readings: {held:?}");
    assert_none(&wrong);
}

/// The same in every format and both readings, with a layer, a colour and
/// extended data on some of them.
#[test]
fn begins_and_ends_with_data_of_their_own_go_back_as_stored() {
    for_each_reading(|source, reading, wrong| {
        let before = Records::of(&source.file);
        let after = Records::of(&write(&read(&source.file, reading)));
        for (name, block) in &source.blocks {
            for (what, marker) in [("begin", block.begin), ("end", block.end)] {
                if !not_as_stored(&before, &after, &[marker]).is_empty() {
                    wrong.push(format!("the {what} of {name} is another"));
                }
            }
        }
    });
}

/// The begin of a sheet or of an unnamed block can have another name than a
/// save would give it: a small letter where the library has a capital one, and
/// a number that the block had before others were taken out.
fn with_other_names(source: &Source) -> Vec<u8> {
    let records = Records::of(&source.file);
    let changed: Vec<_> = [("*Paper_Space", "*paper_Space"), ("*U3", "*U7"), ("*U4", "*U9")]
        .into_iter()
        .map(|(name, other)| {
            let begin = source.block(name).begin.value();
            let old = letters(records.version, name);
            (begin, with_bits(records.bytes(begin), &old, &letters(records.version, other)))
        })
        .collect();
    let file = with_changed(&source.file, &changed);
    let after = Records::of(&file);
    for (name, other) in [("*Paper_Space", "*paper_Space"), ("*U3", "*U7"), ("*U4", "*U9")] {
        assert_eq!(begin_name(&after, source.block(name).begin.value()), other, "the source");
    }
    file
}

#[test]
fn a_begin_keeps_a_name_that_no_save_would_give_it() {
    for_each_reading(|source, reading, wrong| {
        let file = with_other_names(source);
        let before = Records::of(&file);
        let after = Records::of(&write(&read(&file, reading)));
        for name in ["*Paper_Space", "*U3", "*U4"] {
            let begin = source.block(name).begin;
            if !not_as_stored(&before, &after, &[begin]).is_empty() {
                let [had, has] = [&before, &after].map(|records| begin_name(records, begin.value()));
                wrong.push(format!("the begin of {name} had the name {had} and has {has}"));
            }
        }
    });
}

/// Beside a true colour a record has room for the number of a colour, and its
/// first byte says what kind of colour it is. A save writes the nearest number,
/// 148 here, and one kind.
#[test]
fn a_begin_and_an_end_keep_the_bits_beside_a_true_colour() {
    for_each_reading(|source, reading, wrong| {
        // The word before the colour also says whether a transparency follows.
        let colour = |common: &EntityCommonData, number: u8, kind: u8| {
            let word = if common.transparency.is_by_layer() { 0x80 } else { 0xA0 };
            format!("00{}00{}", as_bits(&[number, word]), as_bits(&[BLUE, GREEN, RED, kind]))
        };
        for (what, number, kind) in [("number", 7, 0xC2), ("kind", 148, 0x00)] {
            let records = Records::of(&source.file);
            let block = source.block("Named");
            let markers = [block.begin, block.end];
            let changed: Vec<_> = markers
                .iter()
                .map(|marker| {
                    let marker = marker.value();
                    let common = records.common(marker);
                    let (old, new) = (colour(&common, 148, 0xC2), colour(&common, number, kind));
                    (marker, with_bits(records.bytes(marker), &old, &new))
                })
                .collect();
            let file = with_changed(&source.file, &changed);
            let before = Records::of(&file);
            for marker in markers {
                let color = before.common(marker.value()).color;
                assert_eq!(color, Color::Rgb { r: RED, g: GREEN, b: BLUE }, "the source: the {what}");
            }
            let after = Records::of(&write(&read(&file, reading)));
            for lost in not_as_stored(&before, &after, &markers) {
                wrong.push(format!("{lost} lost the {what} beside its colour"));
            }
        }
    });
}

/// A change of one block is no change of another.
#[test]
fn begins_and_ends_beside_a_changed_block_go_back_as_stored() {
    for_each_reading(|source, reading, wrong| {
        let before = Records::of(&source.file);
        let mut doc = read(&source.file, reading);
        doc.block_records.rename("Another", "Renamed").unwrap();
        let after = Records::of(&write(&doc));
        assert_eq!(begin_name(&after, source.block("Another").begin.value()), "Renamed");
        for (name, block) in source.blocks.iter().filter(|(name, _)| **name != "Another") {
            for (what, marker) in [("begin", block.begin), ("end", block.end)] {
                if !not_as_stored(&before, &after, &[marker]).is_empty() {
                    wrong.push(format!("the {what} of {name}, beside the renamed block, is another"));
                }
            }
        }
    });
}

// ── What somebody changed, or what changed beside it ────────────────────────

/// Against a begin copied by its bytes because the entity in the document is
/// the one that was read: its name is the block's, and that is in the table.
#[test]
fn control_a_renamed_block_has_its_new_name_at_its_begin() {
    type Rename = fn(&mut CadDocument, &str, &str);
    let ways: [(&str, Rename); 2] = [
        ("by the table", |doc, old, new| doc.block_records.rename(old, new).unwrap()),
        ("in its place", |doc, old, new| doc.block_records.get_mut(old).unwrap().name = new.into()),
    ];
    for_each_reading(|source, reading, wrong| {
        for (how, rename) in ways {
            // The second differs by a capital letter alone.
            for (old, new) in [("Named", "A new name"), ("Named", "NAMED"), ("*U3", "No longer unnamed")] {
                let mut doc = read(&source.file, reading);
                rename(&mut doc, old, new);
                let file = write(&doc);
                let block = source.block(old);
                let begin = begin_name(&Records::of(&file), block.begin.value());
                let record = block_header(&file, block.record).1.name;
                if begin != new || record != new {
                    wrong.push(format!("{old} renamed {how} to {new}: its record has {record}, its begin {begin}"));
                }
            }
        }
    });
}

/// A DWG has the base point in the block's record alone. Against a save that
/// holds the begin against the block and writes that from what was read too.
#[test]
fn control_a_changed_base_point_is_saved() {
    for_each_reading(|source, reading, wrong| {
        let block = source.block("Named");
        let point = Vector3::new(5.0, 6.0, 7.0);
        let mut doc = read(&source.file, reading);
        doc.block_records.get_mut("Named").unwrap().base_point = point;
        let file = write(&doc);
        let saved = block_header(&file, block.record).1.base_point;
        if saved != point || begin_name(&Records::of(&file), block.begin.value()) != "Named" {
            wrong.push(format!("the base point is {saved:?}, not {point:?}"));
        }
    });
}

/// The ways by which a caller changes an entity, on a begin and on an end. The
/// second leaves the stored bytes on it.
#[test]
fn control_a_changed_begin_or_end_is_saved_as_changed() {
    type Way = fn(&mut CadDocument, Handle, &dyn Fn(&mut EntityCommon));
    let ways: [(&str, Way); 2] = [
        ("in the document", |doc, marker, change| change(doc.get_entity_mut(marker).expect("marker").common_mut())),
        ("taken out and put back", |doc, marker, change| {
            let mut taken = doc.remove_entity_arc(marker).expect("marker");
            change(Arc::make_mut(&mut taken).common_mut());
            assert_eq!(doc.restore_entity_arc(taken), Some(marker));
        }),
    ];
    for_each_reading(|source, reading, wrong| {
        let before = Records::of(&source.file);
        for (how, way) in ways {
            for name in ["Named", "*U3"] {
                let block = source.block(name);
                for (marker, is_begin) in [(block.begin, true), (block.end, false)] {
                    for what in ["layer", "colour", "extended data"] {
                        let mut doc = read(&source.file, reading);
                        let mut wanted = said(&before, marker, is_begin, spaces(&doc));
                        way(&mut doc, marker, &|common| match what {
                            "layer" => common.layer = "Another layer".into(),
                            "colour" => common.color = Color::Index(3),
                            _ => common.extended_data.upsert_record(data("changed")),
                        });
                        match what {
                            "layer" => wanted.layer = doc.layers.get("Another layer").unwrap().handle.value(),
                            "colour" => wanted.color = Color::Index(3),
                            _ => {
                                let bits = as_bits(&wanted.data[0].1);
                                let changed = letters(before.version, "changed");
                                assert!(!bits.contains(&changed));
                                let after = Records::of(&write(&doc));
                                let saved = said(&after, marker, is_begin, spaces(&doc));
                                if !as_bits(&saved.data[0].1).contains(&changed) {
                                    wrong.push(format!("{name}, {marker:X}, {how}: its extended data is the old one"));
                                }
                                continue;
                            }
                        }
                        let saved = said(&Records::of(&write(&doc)), marker, is_begin, spaces(&doc));
                        if saved != wanted {
                            wrong.push(format!("{name}, {marker:X}, {how}, its {what}: {saved:?}, not {wanted:?}"));
                        }
                    }
                }
            }
        }
    });
}

/// Two blocks exchange their begins and their ends. Neither entity is another
/// than it was read; each has the owner of the other, and a begin its name.
#[test]
fn control_a_begin_and_an_end_in_anothers_place_say_whose_they_are() {
    for_each_reading(|source, reading, wrong| {
        let (one, two) = (source.block("Named"), source.block("Another"));
        let mut doc = read(&source.file, reading);
        for (record, begin, end) in [("Named", two.begin, two.end), ("Another", one.begin, one.end)] {
            let record = doc.block_records.get_mut(record).unwrap();
            (record.block_entity_handle, record.block_end_handle) = (begin, end);
        }
        let after = Records::of(&write(&doc));
        for (name, owner, marker, is_begin) in [
            ("Another", two.record, one.begin, true),
            ("Another", two.record, one.end, false),
            ("Named", one.record, two.begin, true),
            ("Named", one.record, two.end, false),
        ] {
            let saved = said(&after, marker, is_begin, spaces(&doc));
            if saved.owner != owner.value() || is_begin && saved.name.as_deref() != Some(name) {
                wrong.push(format!("{marker:X} stands at {name}, {owner:X}, and says {saved:?}"));
            }
        }
    });
}

/// A block whose record was made again has another handle and the old begin and
/// end, which name it as their owner.
#[test]
fn control_the_begin_and_end_of_a_block_made_again_name_its_new_record() {
    for_each_reading(|source, reading, wrong| {
        let block = source.block("Named");
        let mut doc = read(&source.file, reading);
        let new = doc.allocate_handle();
        let mut record = doc.block_records.remove("Named").unwrap();
        record.handle = new;
        doc.block_records.add(record).unwrap();
        let after = Records::of(&write(&doc));
        for (marker, is_begin) in [(block.begin, true), (block.end, false)] {
            let owner = said(&after, marker, is_begin, spaces(&doc)).owner;
            if owner != new.value() {
                wrong.push(format!("{marker:X} names the owner {owner:X}, not {new:X}"));
            }
        }
    });
}

/// The layer is gone: both records are on layer "0", as every record that a
/// save makes.
#[test]
fn control_a_begin_and_an_end_whose_layer_is_gone_are_on_the_layer_that_every_drawing_has() {
    check_layer(|doc| {
        doc.layers.remove(LAYER).expect("layer");
        doc.layers.get("0").expect("layer").handle
    });
}

/// Nobody asked for a change of the begin or the end: a layer of the same name
/// has another handle, and their bytes name the one that is gone.
#[test]
fn control_a_begin_and_an_end_name_the_layer_that_was_made_again() {
    check_layer(|doc| {
        let mut layer = doc.layers.remove(LAYER).expect("layer");
        layer.handle = doc.allocate_handle();
        let new = layer.handle;
        doc.layers.add(layer).unwrap();
        new
    });
}

fn check_layer(change: impl Fn(&mut CadDocument) -> Handle) {
    for_each_reading(|source, reading, wrong| {
        let mut doc = read(&source.file, reading);
        let layer = change(&mut doc);
        let after = Records::of(&write(&doc));
        for name in ["Named", "*U3"] {
            let block = source.block(name);
            for marker in [block.begin, block.end] {
                let named = after.common(marker.value()).layer_handle;
                if named != layer.value() {
                    wrong.push(format!("{marker:X} of {name} names the layer {named:X}, not {layer:X}"));
                }
            }
        }
    });
}

/// A reader counts the unnamed blocks by their place in the list, so one that
/// is erased gives each behind it another number. Nobody touched those, and
/// neither their entities nor their records in the document are another. The
/// same with begins that have a number of their own at first.
#[test]
fn control_an_unnamed_block_behind_an_erased_one_has_its_new_number_at_its_begin() {
    for_each_reading(|source, reading, wrong| {
        for (what, file) in [("its number", source.file.clone()), ("another number", with_other_names(source))] {
            for gone in ["*U1", "Named"] {
                let mut doc = read(&file, reading);
                doc.block_records.remove(gone).expect("block");
                let saved = write(&doc);
                let after = Records::of(&saved);
                let again = read(&saved, Reading::Stored);
                for (name, wanted) in [("*U3", "*U2"), ("*U4", "*U3")] {
                    let block = source.block(name);
                    let begin = begin_name(&after, block.begin.value());
                    let read_as = &block_of(&again, block.record).name;
                    if begin != wanted || read_as != wanted {
                        wrong.push(format!(
                            "{gone} erased, {name} with {what} at its begin: that says {begin}, a reader counts {read_as}, not {wanted}"
                        ));
                    }
                }
            }
        }
    });
}

/// The records of the sheet that is shown have no owner in them, and say by
/// their mode that they are on it. With another sheet shown the same bytes
/// would put them on that one. The names of the two sheets change places too.
#[test]
fn control_the_begins_and_ends_of_sheets_follow_the_sheet_that_is_shown() {
    for_each_reading(|source, reading, wrong| {
        let (first, second) = (source.block("*Paper_Space"), source.block("*Paper_Space0"));
        assert_eq!(Records::of(&source.file).common(first.begin.value()).entity_mode, 1, "the source");
        let mut doc = read(&source.file, reading);
        doc.header.paper_space_block_handle = second.record;
        let after = Records::of(&write(&doc));
        for (name, block) in [("*Paper_Space0", first), ("*Paper_Space", second)] {
            for (marker, is_begin) in [(block.begin, true), (block.end, false)] {
                let saved = said(&after, marker, is_begin, spaces(&doc));
                if saved.owner != block.record.value() || is_begin && saved.name.as_deref() != Some(name) {
                    wrong.push(format!("{marker:X} is of the sheet {:X}, {name}, and says {saved:?}", block.record));
                }
            }
        }
    });
}

/// Extended data of an application that the drawing has no longer is left out.
#[test]
fn control_a_begin_and_an_end_lose_the_data_of_an_application_that_is_gone() {
    for_each_reading(|source, reading, wrong| {
        let block = source.block("Named");
        let mut doc = read(&source.file, reading);
        let gone = doc.app_ids.remove(APPLICATION).expect("application").handle.value();
        let after = Records::of(&write(&doc));
        for marker in [block.begin, block.end] {
            if after.common(marker.value()).common.eed_raw.iter().any(|(application, _)| *application == gone) {
                wrong.push(format!("{marker:X} has data of {gone:X}, which is gone"));
            }
        }
    });
}

/// The bytes are those of one format. In a file of another they are no record.
#[test]
fn control_begins_and_ends_are_made_anew_for_another_format() {
    for_each_reading(|source, reading, wrong| {
        let before = Records::of(&source.file);
        for format in [DxfVersion::AC1015].into_iter().chain(FORMATS).filter(|format| *format != before.version) {
            let mut doc = read(&source.file, reading);
            doc.version = format;
            let after = Records::of(&write(&doc));
            for (name, block) in &source.blocks {
                for (marker, is_begin) in [(block.begin, true), (block.end, false)] {
                    let [mut had, mut has] =
                        [&before, &after].map(|records| said(records, marker, is_begin, spaces(&doc)));
                    // Before AC1018 there is no true colour, and a text of the
                    // extended data has another form in each group of formats.
                    (had.color, has.color) = (Color::ByLayer, Color::ByLayer);
                    assert_eq!(had.data.len(), has.data.len(), "{name}: {marker:X}: its extended data");
                    (had.data, has.data) = (Vec::new(), Vec::new());
                    if had != has {
                        wrong.push(format!("{name} in {format:?}: {marker:X} says {has:?}, not {had:?}"));
                    }
                }
            }
        }
    });
}

/// Before AC1018 no drawn record is copied: the bytes are those that a save
/// writes which has none to copy.
#[test]
fn control_begins_and_ends_before_ac1018_are_made_anew() {
    let source = source(DxfVersion::AC1015);
    let before = Records::of(&source.file);
    let markers = source.markers();
    for reading in READINGS {
        let made = Records::of(&write(&read_without_bytes(&source.file, reading)));
        let after = Records::of(&write(&read(&source.file, reading)));
        let other = not_as_stored(&before, &made, &markers).len();
        assert!(other >= 12, "{reading:?}: {other} of {} records have bits of their own", markers.len());
        assert_none(&not_as_stored(&made, &after, &markers));
    }
}

#[test]
fn control_a_new_block_has_its_begin_and_end() {
    for_each_reading(|source, reading, wrong| {
        let mut doc = read(&source.file, reading);
        for name in ["Added", "*U7"] {
            add_block(&mut doc, name);
        }
        let file = write(&doc);
        let after = Records::of(&file);
        for name in ["Added", "*U7"] {
            let block = block(&doc, name);
            for (marker, is_begin) in [(block.begin, true), (block.end, false)] {
                let saved = said(&after, marker, is_begin, spaces(&doc));
                if saved.owner != block.record.value() || is_begin && saved.name.as_deref() != Some(name) {
                    wrong.push(format!("{marker:X} of the new block {name} says {saved:?}"));
                }
            }
        }
    });
}

/// Against a save that keeps more of the block than its begin and its end: the
/// block's record has the new object in its list, and the two say what they did.
#[test]
fn control_a_block_given_one_more_object_lists_it() {
    for_each_reading(|source, reading, wrong| {
        let before = Records::of(&source.file);
        for name in ["Named", "*U3"] {
            let block = source.block(name);
            let mut doc = read(&source.file, reading);
            let mut line = Line::from_coords(1.0, 1.0, 0.0, 2.0, 2.0, 0.0);
            line.common.owner_handle = block.record;
            let line = doc.add_entity(EntityType::Line(line)).unwrap();
            let file = write(&doc);
            let after = Records::of(&file);
            let listed = block_header(&file, block.record).1.entity_handles;
            if listed.len() != 2 || !listed.contains(&line.value()) || !after.holds(line.value()) {
                wrong.push(format!("{name} lists {listed:X?} and not the new line {line:X}"));
            }
            for (marker, is_begin) in [(block.begin, true), (block.end, false)] {
                let [had, has] = [&before, &after].map(|records| said(records, marker, is_begin, spaces(&doc)));
                if had != has {
                    wrong.push(format!("{marker:X} of {name} says {has:?}, not {had:?}"));
                }
            }
        }
    });
}
