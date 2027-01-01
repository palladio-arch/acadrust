//! The order in which a block lists its entities is the caller's. It is the
//! order in which they are drawn where nothing else gives one.
//!
//! Each test holds the saved file by the block's own record. From AC1018 on
//! the record lists the entities. Earlier formats name the first and last,
//! and each entity names its neighbours. The file is also read again, since
//! a list that does not fit together can lose entities there.

#[path = "support/dwg_records.rs"]
mod dwg_records;

use acadrust::entities::{Line, UnknownEntity};
use acadrust::io::dwg::dwg_stream_readers::object_reader::common::{OBJ_BLOCK_HEADER, OBJ_LINE};
use acadrust::io::dwg::dwg_stream_readers::object_reader::tables::{read_block_header, BlockHeaderData};
use acadrust::io::dwg::dwg_stream_readers::object_reader::DwgObjectReader;
use acadrust::io::dwg::DwgVersion;
use acadrust::tables::BlockRecord;
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};
use dwg_records::{assert_none, read, section, with_records, write, Reading, Records, FORMATS, READINGS};

const MODEL: &str = "*Model_Space";
const PAPER: &str = "*Paper_Space";
const NAMED: &str = "Own block";
const BLOCKS: [&str; 3] = [MODEL, NAMED, PAPER];
const CHAIN_FORMATS: [DxfVersion; 3] = [DxfVersion::AC1012, DxfVersion::AC1014, DxfVersion::AC1015];

fn line(at: f64) -> EntityType {
    EntityType::Line(Line::from_coords(at, 0.0, 0.0, at, 1.0, 0.0))
}

fn add_named_block(doc: &mut CadDocument) -> Handle {
    let mut block = BlockRecord::new(NAMED);
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let handle = block.handle;
    doc.block_records.add(block).unwrap();
    handle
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

/// Walk from the end the block names, following links to the other end.
fn chain(file: &[u8], block: Handle, backward: bool) -> (Vec<Handle>, bool) {
    let records = Records::of(file);
    let header = header(file, &records, block);
    let first = header.first_entity_handle.expect("first");
    let last = header.last_entity_handle.expect("last");
    let (mut at, end) = if backward { (last, first) } else { (first, last) };
    let mut chain = Vec::new();
    while records.holds(at) && records.kind(at) == OBJ_LINE && chain.len() < records.index.len() {
        chain.push(Handle::new(at));
        let common = records.common(at);
        let next = if backward {
            common.prev_entity_handle.unwrap_or(at - 1)
        } else {
            common.next_entity_handle.unwrap_or(at + 1)
        };
        if at == end {
            return (chain, next == 0);
        }
        at = next;
    }
    (chain, false)
}

/// The forward order the file gives, whether as a list or a chain.
fn listed(file: &[u8], block: Handle) -> Vec<Handle> {
    let records = Records::of(file);
    if records.version >= DxfVersion::AC1018 {
        return header(file, &records, block).entity_handles.into_iter().map(Handle::new).collect();
    }
    chain(file, block, false).0
}

/// The header lists the second line twice and omits the third, which still
/// belongs to model space.
fn contradictory() -> (Vec<u8>, Handle, [Handle; 3]) {
    let mut doc = CadDocument::with_version(DxfVersion::AC1018);
    let block = doc.block_records.get(MODEL).unwrap().handle;
    let [a, b, c] = [0., 1., 2.].map(|at| doc.add_entity(line(at)).unwrap());
    let whole = Records::of(&write(&doc));
    *list_mut(&mut doc, MODEL) = vec![b, a, b];
    let file = with_records(&write(&doc), &[(c.value(), whole.bytes(c.value()).to_vec())]);
    assert_eq!(listed(&file, block), [b, a, b], "source header");
    (file, block, [a, b, c])
}

#[test]
fn saving_contradictory_blocks_writes_the_documents_lists() {
    let (source, block, [a, b, c]) = contradictory();
    let mut wrong = Vec::new();
    for reading in READINGS {
        let original = read(&source, reading);
        let mut check = |doc: &CadDocument, label: &str, wanted: &[Handle]| {
            assert_eq!(list(doc, MODEL), wanted, "{reading:?} {label}: document order");
            let saved = listed(&write(doc), block);
            if saved != wanted {
                wrong.push(format!("{reading:?} {label}: saved header order {saved:X?}, not {wanted:X?}"));
            }
        };
        check(&original, "unchanged", &[a, b, c]);

        let mut reordered = original.clone();
        list_mut(&mut reordered, MODEL).rotate_left(1);
        check(&reordered, "reordered", &[b, c, a]);

        let mut erased = original.clone();
        erased.remove_entity(a).expect("erase a listed line");
        check(&erased, "erased", &[b, c]);

        let mut replaced = original;
        replaced.remove_entity(c).expect("erase the line omitted from the source header");
        let d = replaced.add_entity(line(3.0)).expect("add a new line");
        assert_ne!(d, c);
        check(&replaced, "replaced", &[a, b, d]);

        replaced.version = DxfVersion::AC1015;
        check_chain(&write(&replaced), block, &[a, b, d], &format!("{reading:?} replaced, saved as AC1015"), &mut wrong);
    }

    // In a named block the header determines which entities will be drawable
    // on read. A duplicate must not take the place of a newly added line.
    let mut doc = CadDocument::with_version(DxfVersion::AC1018);
    let block = add_named_block(&mut doc);
    let add_line = |doc: &mut CadDocument, at| {
        let mut entity = line(at);
        entity.common_mut().owner_handle = block;
        doc.add_entity(entity).unwrap()
    };
    let [a, b] = [0., 1.].map(|at| add_line(&mut doc, at));
    *list_mut(&mut doc, NAMED) = vec![a, b, a];
    let source = write(&doc);
    assert_eq!(listed(&source, block), [a, b, a], "source header");

    for reading in READINGS {
        let mut doc = read(&source, reading);
        assert_eq!(list(&doc, NAMED), [b, a], "{reading:?}: named block's rebuilt list");
        let c = add_line(&mut doc, 2.0);
        let wanted = [b, a, c];
        assert_eq!(list(&doc, NAMED), wanted, "{reading:?}: named block after add");
        let saved = write(&doc);
        let header = listed(&saved, block);
        if header != wanted {
            wrong.push(format!("{reading:?} named block after add: saved header order {header:X?}, not {wanted:X?}"));
        }
        let read_back = list(&read(&saved, Reading::Ordinary), NAMED);
        if read_back != wanted {
            wrong.push(format!("{reading:?} named block after add: read back {read_back:X?}, not {wanted:X?}"));
        }
    }
    assert_none(&wrong);
}

/// A drawing whose blocks have four lines each, listed out of handle order.
fn source(version: DxfVersion) -> Vec<u8> {
    let mut doc = CadDocument::with_version(version);
    add_named_block(&mut doc);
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

/// The saved record, and the file read again, agree with the document's
/// order whether or not `act` changed it.
fn check(act: impl Fn(&mut CadDocument, &str)) {
    let mut wrong = Vec::new();
    for version in CHAIN_FORMATS.into_iter().chain(FORMATS) {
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
fn two_entities_that_a_caller_exchanged_are_listed_so() {
    check(|doc, name| list_mut(doc, name).swap(0, 3));
}

/// The first entity is taken out and added again under its number: it is then
/// the last.
#[test]
fn an_entity_taken_out_and_added_again_is_listed_where_the_caller_put_it() {
    check(|doc, name| {
        let before = list(doc, name);
        let entity = doc.remove_entity(before[0]).expect("take out");
        assert_eq!(doc.add_entity(entity).expect("add"), before[0]);
        assert_eq!(list(doc, name), [before[1], before[2], before[3], before[0]], "{name}: the document's list");
    });
}

#[test]
fn a_reordered_chain_agrees_with_its_header_in_both_directions() {
    let mut wrong = Vec::new();
    for version in CHAIN_FORMATS {
        let file = source(version);
        for reading in READINGS {
            for name in BLOCKS {
                let mut doc = read(&file, reading);
                let block = doc.block_records.get(name).unwrap().handle;
                list_mut(&mut doc, name).rotate_left(1);
                let written = write(&doc);
                check_chain(&written, block, &list(&doc, name), &format!("{version:?} {reading:?} {name}"), &mut wrong);
            }
        }
    }
    assert_none(&wrong);
}

fn check_chain(file: &[u8], block: Handle, order: &[Handle], label: &str, wrong: &mut Vec<String>) {
    for backward in [false, true] {
        let mut wanted = order.to_vec();
        if backward {
            wanted.reverse();
        }
        let (saved, complete) = chain(file, block, backward);
        if saved != wanted || !complete {
            let direction = if backward { "backward" } else { "forward" };
            wrong.push(format!("{label}: {direction} chain {saved:X?}, complete: {complete}; expected {wanted:X?}"));
        }
    }
}

#[test]
fn a_reordered_parallel_batch_is_listed_in_the_callers_order() {
    let mut doc = CadDocument::with_version(DxfVersion::AC1018);
    let handles: Vec<_> = (0..1024).map(|x| doc.add_entity(line(f64::from(x))).unwrap()).collect();
    let source = write(&doc);
    let mut wrong = Vec::new();
    for reading in READINGS {
        let mut doc = read(&source, reading);
        assert_eq!(list(&doc, MODEL), handles);
        list_mut(&mut doc, MODEL).reverse();
        let wanted = list(&doc, MODEL);
        let block = doc.block_records.get(MODEL).unwrap().handle;
        let written = write(&doc);
        let records = Records::of(&written);
        assert!(wanted.windows(2).all(|pair| records.index[&pair[0].value()] < records.index[&pair[1].value()]));
        let saved = header(&written, &records, block).entity_handles;
        let mismatch = saved.iter().copied().zip(wanted.iter().map(|h| h.value())).position(|(a, b)| a != b);
        if saved.len() != wanted.len() || mismatch.is_some() {
            wrong.push(format!("{reading:?}: listed {} entities instead of {} in the caller's order, first mismatch at {mismatch:?}",
                saved.len(), wanted.len()));
        }
    }
    assert_none(&wrong);
}

#[test]
fn a_reordered_chain_relinks_a_byte_record_with_stated_links() {
    reordered_bytes(false);
}

#[test]
fn a_reordered_chain_relinks_a_byte_record_with_implied_links() {
    reordered_bytes(true);
}

fn reordered_bytes(implied: bool) {
    let mut wrong = Vec::new();
    for version in CHAIN_FORMATS {
        let mut doc = CadDocument::with_version(version);
        let numbers: Vec<_> = (0..4).map(|x| doc.add_entity(line(f64::from(x))).unwrap()).collect();
        if !implied {
            list_mut(&mut doc, MODEL).swap(0, 2);
        }
        let file = write(&doc);
        let kept = numbers[1];
        let (common, bits) = Records::of(&file).drawn(kept.value());
        assert_eq!(common.prev_entity_handle.is_none(), implied);
        assert_eq!(common.next_entity_handle.is_none(), implied);

        for reading in READINGS {
            let mut doc = read(&file, reading);
            assert_eq!(list(&doc, MODEL), list(&read(&file, Reading::Ordinary), MODEL));
            // Keep a line by its bytes, as for a class the reader does not decode.
            let mut entity = UnknownEntity::new("ACME_LINE");
            entity.common = doc.get_entity(kept).unwrap().common().clone();
            entity.common.raw_record = None;
            entity.raw_dwg_data = Some(bits.raw_merged_data());
            entity.dwg_source_version = Some(version);
            doc.replace_entity_arc(kept, std::sync::Arc::new(EntityType::Unknown(Box::new(entity))));
            list_mut(&mut doc, MODEL).rotate_left(1);

            let written = write(&doc);
            let order = list(&doc, MODEL);
            let block = doc.block_records.get(MODEL).unwrap().handle;
            check_chain(&written, block, &order, &format!("{version:?} {reading:?}"), &mut wrong);
            let again = read(&written, Reading::Ordinary);
            if list(&again, MODEL) != order {
                wrong.push(format!("{version:?} {reading:?}: reading the saved chain did not recover the caller's order"));
            }
            assert!(matches!(again.get_entity(kept), Some(EntityType::Line(l)) if l.start.x == 1.0 && l.end.y == 1.0));
        }
    }
    assert_none(&wrong);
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
