//! The record of a block says whether the block has attribute definitions. One
//! that says no of a block with some comes back so, as long as the block has the
//! definitions that it was read with.

mod stored_records;

use acadrust::entities::{AttributeDefinition, EntityType, Line};
use acadrust::tables::BlockRecord;
use acadrust::types::DxfVersion::{
    self, AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
};
use acadrust::{CadDocument, Handle};
use stored_records::*;

const FORMATS: [DxfVersion; 8] = [
    AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
];

fn definition(tag: &str) -> EntityType {
    let definition = AttributeDefinition::new(tag.into(), "Prompt".into(), String::new());
    EntityType::AttributeDefinition(Box::new(definition))
}

fn line() -> EntityType {
    EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0))
}

fn add(document: &mut CadDocument, block: Handle, mut entity: EntityType) -> Handle {
    entity.common_mut().owner_handle = block;
    document.add_entity(entity).expect("add to the block")
}

fn with_block(version: DxfVersion) -> (CadDocument, Handle, [Handle; 2]) {
    let mut document = CadDocument::with_version(version);
    let mut block = BlockRecord::new("Example");
    block.handle = document.allocate_handle();
    block.block_entity_handle = document.allocate_handle();
    block.block_end_handle = document.allocate_handle();
    let handle = block.handle;
    document.block_records.add(block).unwrap();
    add(&mut document, handle, line());
    let definitions = ["ONE", "TWO"].map(|tag| add(&mut document, handle, definition(tag)));
    (document, handle, definitions)
}

/// Where the record of a block has the mark.
fn place(record: &Record, version: DxfVersion) -> usize {
    let mut walk = record.own();
    if version < AC1021 {
        walk.text();
        walk.bit();
        walk.short();
        walk.bit();
    } else {
        walk.short();
    }
    walk.bit(); // unnamed
    walk.at
}

fn is_marked(document: &CadDocument, block: Handle) -> bool {
    let stored = Stored::open(&write(document));
    let record = stored.record(block.value());
    record.bits[place(&record, stored.version)]
}

#[test]
fn a_block_that_says_it_has_no_definitions_keeps_saying_so() {
    for version in FORMATS {
        let (document, block, definitions) = with_block(version);
        assert!(is_marked(&document, block), "{version:?}: a new block");
        let stored = Stored::open(&write(&document));
        let mut record = stored.record(block.value());
        let at = place(&record, version);
        record.replace(at..at + 1, &[false]);
        let source = stored.with_records(std::slice::from_ref(&record));
        for way in WAYS {
            let what = format!("{version:?}, {way:?}");
            let read = || read(&source, way);
            let held = read();
            assert!(!is_marked(&held, block), "{what}: unchanged");

            let mut changed = read();
            add(&mut changed, block, line());
            assert!(!is_marked(&changed, block), "{what}: with another line");

            let mut changed = read();
            add(&mut changed, block, definition("THREE"));
            assert!(is_marked(&changed, block), "{what}: with one more");

            let mut changed = read();
            changed.remove_entity(definitions[0]).expect("a definition");
            assert!(is_marked(&changed, block), "{what}: with one less");

            let mut changed = read();
            let record = changed.block_records.get_mut("Example").unwrap();
            record.flags.has_attributes = true;
            assert!(is_marked(&changed, block), "{what}: marked by a caller");
        }
    }
}
