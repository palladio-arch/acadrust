//! The order in which a block lists its entities is the caller's. It is the
//! order in which they are drawn where nothing else gives one.
//!
//! A drawing keeps, beside each block's list, the order that was read. A save
//! that takes that order whenever the list has the same members undoes what a
//! caller did to the order, without a word.
//!
//! Each test holds the saved file by the block's own record. From AC1018 on
//! the record lists the entities. In AC1015 it names the first and the last,
//! and each entity names the next one. The file is also read again, since a
//! list that does not fit together can lose entities there.

#[path = "support/dwg_records.rs"]
mod dwg_records;

use acadrust::entities::Line;
use acadrust::io::dwg::dwg_stream_readers::object_reader::common::{OBJ_BLOCK_HEADER, OBJ_LINE};
use acadrust::io::dwg::dwg_stream_readers::object_reader::tables::{read_block_header, BlockHeaderData};
use acadrust::io::dwg::dwg_stream_readers::object_reader::DwgObjectReader;
use acadrust::io::dwg::DwgVersion;
use acadrust::tables::BlockRecord;
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};
use dwg_records::{assert_none, read, section, write, Reading, Records, FORMATS, READINGS};

/// Model space, and a block that a caller made.
const BLOCKS: [&str; 2] = ["*Model_Space", "Own block"];

fn line(at: f64) -> EntityType {
    EntityType::Line(Line::from_coords(at, 0.0, 0.0, at, 1.0, 0.0))
}

/// The entities of the block `name`, in the order the document lists them.
fn list(doc: &CadDocument, name: &str) -> Vec<Handle> {
    doc.block_records.get(name).expect("block").entity_handles.clone()
}

fn list_mut<'a>(doc: &'a mut CadDocument, name: &str) -> &'a mut Vec<Handle> {
    &mut doc.block_records.get_mut(name).expect("block").entity_handles
}

/// The record of a block in a file.
fn header(file: &[u8], records: &Records, block: Handle) -> BlockHeaderData {
    let bytes = section(file, "AcDb:AcDbObjects");
    let decoder = DwgObjectReader::new(bytes, records.version, Default::default()).expect("records");
    let (kind, mut bits) = decoder.read_record_at(records.index[&block.value()]).expect("the block's record");
    assert_eq!(kind, OBJ_BLOCK_HEADER, "{block:X} is a block");
    decoder.read_common_non_entity_data(&mut bits, kind);
    read_block_header(&mut bits, DwgVersion::from_dxf_version(records.version).expect("format"))
}

/// The entities of a block in the order its record in the file gives.
fn listed(file: &[u8], block: Handle) -> Vec<Handle> {
    let records = Records::of(file);
    let header = header(file, &records, block);
    if records.version >= DxfVersion::AC1018 {
        return header.entity_handles.into_iter().map(Handle::new).collect();
    }
    let (first, last) = (header.first_entity_handle.expect("first"), header.last_entity_handle.expect("last"));
    let mut chain = vec![Handle::new(first)];
    let mut at = first;
    // A chain that never comes to its last entity ends with the index, or
    // where the number is no line's.
    while at != last && chain.len() < records.index.len() {
        // An entity that names no neighbours has the next number behind it.
        at = records.common(at).next_entity_handle.unwrap_or(at + 1);
        if !records.holds(at) || records.kind(at) != OBJ_LINE {
            break;
        }
        chain.push(Handle::new(at));
    }
    chain
}

/// A drawing whose two blocks have four lines each, listed in another order
/// than that of their numbers.
fn source(version: DxfVersion) -> Vec<u8> {
    let mut doc = CadDocument::with_version(version);
    let mut block = BlockRecord::new(BLOCKS[1]);
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    doc.block_records.add(block).unwrap();
    for name in BLOCKS {
        let owner = doc.block_records.get(name).expect("block").handle;
        for at in 0..4 {
            let mut line = line(f64::from(at));
            line.common_mut().owner_handle = owner;
            doc.add_entity(line).unwrap();
        }
        let numbers = list(&doc, name);
        assert!(numbers.len() == 4 && numbers.is_sorted(), "{name}: {numbers:X?}");
        *list_mut(&mut doc, name) = [2, 0, 3, 1].map(|n| numbers[n]).into();
    }
    let file = write(&doc);
    for name in BLOCKS {
        let block = doc.block_records.get(name).expect("block").handle;
        assert_eq!(listed(&file, block), list(&doc, name), "{version:?} {name}: the source");
    }
    file
}

/// `act` changes the list of one block of a drawing that was read, in each
/// format from AC1015 on. The saved record, and the file read again, have the
/// list as the document had it. Without a change they have the list of the
/// source.
fn check(act: impl Fn(&mut CadDocument, &str)) {
    let mut wrong = Vec::new();
    for version in [DxfVersion::AC1015].into_iter().chain(FORMATS) {
        let file = source(version);
        for reading in READINGS {
            for name in BLOCKS {
                let mut doc = read(&file, reading);
                let block = doc.block_records.get(name).expect("block").handle;
                assert_eq!(list(&doc, name), listed(&file, block), "{version:?} {reading:?} {name}: as read");
                act(&mut doc, name);
                let wanted = list(&doc, name);
                let written = write(&doc);
                for (what, saved) in [
                    ("the record lists", listed(&written, block)),
                    ("read again, it has", list(&read(&written, Reading::Ordinary), name)),
                ] {
                    if saved != wanted {
                        wrong.push(format!("{version:?} {reading:?} {name}: {what} {saved:X?} and not {wanted:X?}"));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

#[test]
#[ignore = "shows that a save undoes a caller's exchange of two entities; passes once a caller's order of a block's entities is written"]
fn two_entities_that_a_caller_exchanged_are_listed_so() {
    check(|doc, name| list_mut(doc, name).swap(0, 3));
}

/// The first entity is taken out and added again under its number: it is then
/// the last.
#[test]
#[ignore = "shows that a save puts an entity added again back to its old place; passes once a caller's order of a block's entities is written"]
fn an_entity_taken_out_and_added_again_is_listed_where_the_caller_put_it() {
    check(|doc, name| {
        let before = list(doc, name);
        let entity = doc.remove_entity(before[0]).expect("take out");
        assert_eq!(doc.add_entity(entity).expect("add"), before[0]);
        assert_eq!(list(doc, name), [before[1], before[2], before[3], before[0]], "{name}: the document's list");
    });
}

#[test]
fn control_a_list_that_nobody_changed_keeps_the_order_of_the_file() {
    check(|_, _| {});
}

#[test]
fn control_an_added_entity_is_the_last_and_the_others_keep_their_order() {
    check(|doc, name| {
        let before = list(doc, name);
        let mut line = line(9.0);
        line.common_mut().owner_handle = doc.block_records.get(name).expect("block").handle;
        let new = doc.add_entity(line).expect("add");
        assert_eq!(list(doc, name), [&before[..], &[new]].concat(), "{name}: the document's list");
    });
}

#[test]
fn control_the_others_keep_their_order_when_an_entity_is_taken_out() {
    check(|doc, name| {
        let before = list(doc, name);
        doc.remove_entity(before[1]).expect("take out");
        assert_eq!(list(doc, name), [before[0], before[2], before[3]], "{name}: the document's list");
    });
}
