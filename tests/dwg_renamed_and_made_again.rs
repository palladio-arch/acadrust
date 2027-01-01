//! A row of records, a polyline, a mesh or a block reference with its parts,
//! goes back by its bytes only while each name it carries leads to the record
//! it led to when the drawing was read. The bytes have numbers for these
//! names, and a record that was renamed keeps its number: another record made
//! under the old name is the one that the drawing now names.
//!
//! Beside it: where a save cannot ask, since it writes another format than the
//! document says it was read in, nothing goes back by its bytes; and what a
//! reading notes for all this is no content of a drawing.

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/old_sequences.rs"]
mod old_sequences;

use acadrust::tables::{BlockRecord, Layer, TextStyle};
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};
use dwg_records::{assert_none, read, read_without_bytes, write, Reading, Records, FORMATS, READINGS};
use old_sequences::record_bits::{bytes_without_index, head, record_bits, references, target, Bits};
use old_sequences::*;

/// The records of a row that have other bytes in `written` than in `wanted`.
fn other(sequence: &Sequence, wanted: &Records, written: &Records) -> Vec<u64> {
    sequence.records().filter(|record| wanted.bytes(*record) != written.bytes(*record)).collect()
}

/// The references of this record that lead to `made`, each as it is stored: the
/// kind of the pointer, and the number or the distance.
fn references_to(records: &Records, record: u64, made: u64) -> Vec<Vec<bool>> {
    let (all, count) = record_bits(records, record);
    let (_, end) = head(&mut Bits::new(&all, 0), records.version, count);
    references(&all, end).into_iter().filter(|bits| target(record, bits) == made).collect()
}

/// `act` leaves every row alone and makes something again that the rows at
/// `owners` name. Those are then made anew as a changed row is: with the data and
/// the names that the drawing has now, and with the values that their records
/// state (`Saved::wrong_row`). All others go back by their bytes. `says` asks the
/// saved file whether the rows name what was made again. `act` gives its number,
/// and the records at `naming` name it in the form in which a save does that
/// knows no stored record.
fn check_made_anew(
    what: &str,
    owners: &[u64],
    naming: &[u64],
    act: impl Fn(&mut CadDocument) -> Handle,
    says: impl Fn(&CadDocument) -> bool,
) {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            let what = format!("{version:?} {reading:?}, {what}");
            let [(saved, made), (anew, again)] =
                [read(&file, reading), read_without_bytes(&file, reading)].map(|mut doc| {
                    let made = act(&mut doc).value();
                    (write(&doc), made)
                });
            assert_eq!(made, again, "{what}: the number of what was made again");
            let save = Saved { before: &before, anew: Records::of(&anew), written: Records::of(&saved) };
            for record in naming {
                let [has, wanted] = [&save.written, &save.anew].map(|records| references_to(records, *record, made));
                if has.is_empty() || has != wanted {
                    wrong.push(format!("{what}: {record:X} names {made:X} by {has:?} and not by {wanted:?}"));
                }
            }
            for sequence in &SEQUENCES {
                if owners.contains(&sequence.owner) {
                    let what = format!("{what}: {}", sequence.what);
                    wrong.extend(save.wrong_row(&what, sequence.owner, None));
                    if other(sequence, &before, &save.written).is_empty() {
                        wrong.push(format!("{what} goes back by its bytes"));
                    }
                    continue;
                }
                let other = other(sequence, &before, &save.written);
                if !other.is_empty() {
                    wrong.push(format!("{what}: {other:X?} of the {} is not written by its bytes", sequence.what));
                }
            }
            if !says(&read(&saved, Reading::Ordinary)) {
                wrong.push(format!("{what}: the file leads to the record that was renamed"));
            }
        }
    }
    assert_none(&wrong);
}

fn entity(doc: &CadDocument, owner: u64) -> &EntityType {
    doc.get_entity(Handle::new(owner)).expect("owner")
}

fn rename_layer(doc: &mut CadDocument) {
    doc.layers.rename(OWNER_LAYER, "Layer before").unwrap();
}

fn rename_block(doc: &mut CadDocument) {
    doc.block_records.rename("Tagged", "Block before").unwrap();
}

fn rename_style(doc: &mut CadDocument) {
    doc.text_styles.rename("Standard", "Style before").unwrap();
}

#[test]
fn a_row_on_a_layer_made_again_under_its_name_is_written_on_the_new_one() {
    let all = SEQUENCES.each_ref().map(|sequence| sequence.owner);
    check_made_anew(
        "the layer renamed and made again",
        &all,
        &all,
        |doc| {
            rename_layer(doc);
            let mut layer = Layer::new(OWNER_LAYER);
            layer.handle = doc.allocate_handle();
            let made = layer.handle;
            doc.layers.add(layer).unwrap();
            made
        },
        |doc| all.iter().all(|owner| entity(doc, *owner).common().layer == OWNER_LAYER),
    );
}

#[test]
fn a_reference_to_a_block_made_again_under_its_name_is_written_to_the_new_one() {
    check_made_anew(
        "the block renamed and made again",
        &[REFERENCE],
        &[REFERENCE],
        |doc| {
            rename_block(doc);
            let mut block = BlockRecord::new("Tagged");
            block.handle = doc.allocate_handle();
            block.block_entity_handle = doc.allocate_handle();
            block.block_end_handle = doc.allocate_handle();
            let made = block.handle;
            doc.block_records.add(block).unwrap();
            made
        },
        |doc| matches!(entity(doc, REFERENCE), EntityType::Insert(insert) if insert.block_name == "Tagged"),
    );
}

#[test]
fn an_attribute_in_a_style_made_again_under_its_name_is_written_in_the_new_one() {
    check_made_anew(
        "the text style renamed and made again",
        &[REFERENCE],
        &ATTRIBUTES,
        |doc| {
            rename_style(doc);
            let mut style = TextStyle::new("Standard");
            style.handle = doc.allocate_handle();
            let made = style.handle;
            doc.text_styles.add(style).unwrap();
            made
        },
        |doc| {
            matches!(entity(doc, REFERENCE), EntityType::Insert(insert)
                if insert.attributes.iter().all(|attribute| attribute.text_style == "Standard"))
        },
    );
}

/// The number in the bytes is still right, and the old name leads nowhere.
#[test]
fn control_a_row_goes_back_by_its_bytes_when_what_it_names_is_only_renamed() {
    type Rename = (&'static str, fn(&mut CadDocument));
    let renames: [Rename; 3] =
        [("layer", rename_layer), ("block", rename_block), ("text style", rename_style)];
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            for (what, rename) in renames {
                let mut doc = read(&file, reading);
                rename(&mut doc);
                let written = Records::of(&write(&doc));
                for sequence in &SEQUENCES {
                    let other = other(sequence, &before, &written);
                    if !other.is_empty() {
                        wrong.push(format!(
                            "{version:?} {reading:?}, the {what} renamed: other bytes in {other:X?} of the {}",
                            sequence.what
                        ));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// A caller can set the format that a document says it was read in. The names
/// in the bytes cannot be asked then, and one of them is gone. Every row is
/// written as by a save that knows no stored record, and as one that was read:
/// nobody chose its colours, so each record states 0 beside a true one, where
/// that save has the nearest index.
#[test]
fn a_row_is_made_anew_when_the_document_states_another_format_than_it_is_saved_in() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        for reading in READINGS {
            for stated in [None, Some(DxfVersion::AC1015)] {
                let [written, anew] = [read(&file, reading), read_without_bytes(&file, reading)].map(|mut doc| {
                    doc.dwg_source_version = stated;
                    doc.objects.remove(&Handle::new(REACTOR)).expect("the reactor");
                    Records::of(&write(&doc))
                });
                for record in SEQUENCES.iter().flat_map(Sequence::records) {
                    let (has, index) = bytes_without_index(&written, record);
                    let is_as_anew = has == bytes_without_index(&anew, record).0;
                    if !is_as_anew || index != 0 {
                        wrong.push(format!(
                            "{version:?} {reading:?}, read in {stated:?} by its own word: {record:X}, as made anew {is_as_anew}, has {index} beside its colour"
                        ));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

#[test]
fn two_readings_of_a_drawing_stay_equal_when_an_entity_of_one_is_looked_at() {
    for version in FORMATS {
        let file = source(version);
        for reading in READINGS {
            let (mut looked_at, other) = (read(&file, reading), read(&file, reading));
            assert!(looked_at == other, "{version:?} {reading:?}: two readings");
            for sequence in &SEQUENCES {
                assert!(looked_at.get_entity_mut(Handle::new(sequence.owner)).is_some());
            }
            assert!(looked_at == other, "{version:?} {reading:?}: after a look at one");
        }
    }
}
