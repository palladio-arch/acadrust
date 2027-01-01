//! A block reference has its attributes in the order in which its own record
//! lists them.
//!
//! From AC1018 on the record of an owner lists its parts. The reader puts the
//! corners of a polyline into that order. The attributes of a block reference
//! it takes as they come, which is by their numbers. As long as nobody changes
//! the reference its records go back as they are, and the list with them; once
//! an attribute's text is changed, all are made anew, and the list names the
//! attributes in the order that the document has.
//!
//! Where the list and the attributes that name the reference as their owner do
//! not agree, the order is that of the numbers, and nothing is said about it.
//!
//! In each format from AC1018 on and in both ways of reading, for a plain
//! block reference and for one in rows and columns.

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/record_bits.rs"]
mod record_bits;

use acadrust::entities::{AttributeEntity, Insert};
use acadrust::tables::BlockRecord;
use acadrust::types::Vector3;
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};
use dwg_records::{assert_none, read, with_records, write, Reading, Records, FORMATS, READINGS};
use record_bits::{reference, Record, Written};

const PLAIN: u64 = 0x57110;
const PLAIN_PARTS: [u64; 3] = [0x57220, 0x57330, 0x57440];
const ARRAY: u64 = 0x58110;
const ARRAY_PARTS: [u64; 3] = [0x58220, 0x58330, 0x58440];
const ROWS: [(&str, u64, [u64; 3]); 2] =
    [("a block reference", PLAIN, PLAIN_PARTS), ("one in rows and columns", ARRAY, ARRAY_PARTS)];
/// A number that no record of the drawing has.
const NOBODY: u64 = 0x5fff1;

/// Orders of three that do not ascend, by their places.
const ORDERS: [[usize; 3]; 3] = [[2, 1, 0], [1, 2, 0], [0, 2, 1]];

fn drawing(version: DxfVersion) -> CadDocument {
    let mut doc = CadDocument::with_version(version);
    // Objects and table records that are put in with a handle of their own are
    // not counted. The document gives out its handles above all of these.
    doc.header.handle_seed = 0x80000;
    let mut block = BlockRecord::new("Tagged");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    doc.block_records.add(block).unwrap();
    for (_, owner, parts) in ROWS {
        let mut reference = Insert::new("Tagged", Vector3::new(3.0, 4.0, 0.0));
        reference.common.handle = Handle::new(owner);
        if owner == ARRAY {
            (reference.column_count, reference.row_count) = (2, 3);
            (reference.column_spacing, reference.row_spacing) = (4.0, 5.0);
        }
        for part in parts {
            let mut attribute = AttributeEntity::simple(format!("TAG{part:X}"), format!("text {part:X}"));
            attribute.common.handle = Handle::new(part);
            reference.attributes.push(attribute);
        }
        reference.seqend_handle = Some(Handle::new(owner + 0x880));
        doc.add_entity(EntityType::Insert(Box::new(reference))).unwrap();
    }
    doc
}

/// The attributes that the record of the reference lists; its end marker
/// stands behind them.
fn listed(records: &Records, owner: u64) -> Vec<u64> {
    let mut targets = Record::of(records, owner).own_targets();
    assert_eq!(targets.pop(), Some(owner + 0x880), "{owner:X}: the end marker is the last of the list");
    // The first one is the block.
    targets.split_off(1)
}

/// `file` with the lists that `list` gives, each as long as the one there.
fn listing(file: &[u8], list: impl Fn(&[u64; 3]) -> [u64; 3]) -> Vec<u8> {
    let records = Records::of(file);
    let changed: Vec<(u64, Vec<u8>)> = ROWS
        .iter()
        .map(|(_, owner, parts)| {
            let mut record = Record::of(&records, *owner);
            for (n, part) in list(parts).into_iter().enumerate() {
                record.own_references[1 + n] = reference(3, part);
            }
            (*owner, record.encoded())
        })
        .collect();
    let file = with_records(file, &changed);
    let held = Records::of(&file);
    for (_, owner, parts) in &ROWS {
        assert_eq!(listed(&held, *owner), list(parts), "{owner:X}: the list in the source");
        assert!(held.checksum_is_right(*owner), "{owner:X}: the checksum in the source");
    }
    file
}

fn source(version: DxfVersion, order: [usize; 3]) -> Vec<u8> {
    listing(&write(&drawing(version)), |parts| order.map(|n| parts[n]))
}

fn attributes(doc: &CadDocument, owner: u64) -> &[AttributeEntity] {
    match doc.get_entity(Handle::new(owner)) {
        Some(EntityType::Insert(reference)) => &reference.attributes,
        _ => panic!("{owner:X} is in the document"),
    }
}

fn numbers(doc: &CadDocument, owner: u64) -> Vec<u64> {
    attributes(doc, owner).iter().map(|attribute| attribute.common.handle.value()).collect()
}

/// Today the order is that of the numbers.
#[test]
fn a_block_references_attributes_are_read_in_the_order_of_its_list() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        for order in ORDERS {
            let file = source(version, order);
            for reading in READINGS {
                let doc = read(&file, reading);
                for (what, owner, parts) in ROWS {
                    let (has, wanted) = (numbers(&doc, owner), order.map(|n| parts[n]));
                    if has != wanted {
                        wrong.push(format!("{version:?} {reading:?} {what}: {has:X?} and not {wanted:X?}"));
                    }
                    for attribute in attributes(&doc, owner) {
                        let part = attribute.common.handle.value();
                        assert_eq!(attribute.tag, format!("TAG{part:X}"), "each attribute has its own values");
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// Today the reference then lists its attributes by their numbers.
#[test]
fn a_changed_block_reference_lists_its_attributes_in_the_files_order() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        for order in ORDERS {
            let file = source(version, order);
            for reading in READINGS {
                for (what, owner, parts) in ROWS {
                    for changed in parts {
                        let mut doc = read(&file, reading);
                        let Some(EntityType::Insert(reference)) = doc.get_entity_mut(Handle::new(owner)) else {
                            panic!("{owner:X} is in the document");
                        };
                        let attribute = reference
                            .attributes
                            .iter_mut()
                            .find(|attribute| attribute.common.handle.value() == changed)
                            .expect("the attribute is in the reference");
                        attribute.set_value("as changed");
                        let written = write(&doc);
                        let what = format!("{version:?} {reading:?} {what}, {changed:X} changed");
                        let (has, wanted) = (listed(&Records::of(&written), owner), order.map(|n| parts[n]));
                        if has != wanted {
                            wrong.push(format!("{what}: it lists {has:X?} and not {wanted:X?}"));
                        }
                        for attribute in attributes(&read(&written, Reading::Ordinary), owner) {
                            let part = attribute.common.handle.value();
                            let text = if part == changed { "as changed".into() } else { format!("text {part:X}") };
                            assert_eq!(attribute.value, text, "{what}: the text of {part:X}");
                        }
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// A list that ascends gives the order it gives today. This fails where the
/// list is taken from its end, or with what stands before or behind it.
#[test]
fn control_an_ascending_list_is_read_as_before() {
    for version in FORMATS {
        let file = source(version, [0, 1, 2]);
        for reading in READINGS {
            let doc = read(&file, reading);
            for (what, owner, parts) in ROWS {
                assert_eq!(numbers(&doc, owner), parts, "{version:?} {reading:?} {what}");
            }
        }
    }
}

/// A reference that nobody changed goes back with its attributes and its list
/// bit for bit. This fails where the new order counts as a change.
#[test]
fn control_an_unchanged_block_reference_goes_back_in_the_files_order() {
    for version in FORMATS {
        for order in ORDERS {
            let file = source(version, order);
            let before = Records::of(&file);
            for reading in READINGS {
                let written = Records::of(&write(&read(&file, reading)));
                for (what, owner, parts) in ROWS {
                    for record in [owner, owner + 0x880].into_iter().chain(parts) {
                        let is_same = written.bytes(record) == before.bytes(record);
                        assert!(is_same, "{version:?} {reading:?} {what}: other bytes in {record:X}");
                    }
                }
            }
        }
    }
}

/// `file` where the plain reference states that it owns two and lists the last
/// two of its attributes, the higher number first.
fn listing_two(file: &[u8]) -> Vec<u8> {
    let records = Records::of(file);
    let mut record = Record::of(&records, PLAIN);
    let [_, second, third] = PLAIN_PARTS;
    record.own_references.remove(1);
    (record.own_references[1], record.own_references[2]) = (reference(3, third), reference(3, second));
    stating_two(&mut record, records.version);
    with_records(file, &[(PLAIN, record.encoded())])
}

/// The record of a reference that states three attributes states two.
fn stating_two(record: &mut Record, version: DxfVersion) {
    // The count ends the data of a plain reference. From AC1021 on one bit
    // behind all of it says that the record has no text.
    let count = |value: u32| {
        let mut bits = Written::default();
        bits.bit_long(value);
        bits.0
    };
    let mut behind = Written::default();
    if record.handle == ARRAY {
        // Its columns and rows, and how far they are apart.
        behind.bit_short(2);
        behind.bit_short(3);
        behind.bit_double(4.0);
        behind.bit_double(5.0);
    }
    let end = record.own.len() - behind.0.len() - usize::from(version >= DxfVersion::AC1021);
    let start = end - count(3).len();
    assert_eq!(record.own[start..end], count(3), "the count of the attributes");
    record.own.splice(start..end, count(2));
}

/// What the reading says, each up to its first number: the places in a file
/// are other in another file.
fn told(doc: &CadDocument) -> Vec<String> {
    let words = |message: &str| message.chars().take_while(|letter| !letter.is_ascii_digit()).collect();
    doc.notifications.iter().map(|told| words(&told.message)).collect()
}

/// A list that names something else than the attributes that name the reference
/// gives no order: it is that of the numbers, as before, and the reading says
/// nothing that it does not say of a drawing with the right list. This fails
/// where the list is taken as far as it goes, or an attribute is left out.
#[test]
fn control_a_list_that_does_not_agree_gives_the_order_of_the_numbers() {
    for version in FORMATS {
        let made = write(&drawing(version));
        let files = [
            ("one that is not in the file", listing(&made, |parts| [parts[2], NOBODY, parts[0]])),
            ("one of them twice", listing(&made, |parts| [parts[2], parts[2], parts[0]])),
            ("another reference's", listing(&made, |parts| {
                let other = if parts == &PLAIN_PARTS { ARRAY_PARTS } else { PLAIN_PARTS };
                [parts[2], other[0], parts[0]]
            })),
            ("one too few", listing_two(&made)),
        ];
        for reading in READINGS {
            let right = read(&made, reading);
            for (which, file) in &files {
                let doc = read(file, reading);
                for (what, owner, parts) in ROWS {
                    assert_eq!(numbers(&doc, owner), parts, "{version:?} {reading:?} {what}, {which}");
                }
                assert_eq!(told(&doc), told(&right), "{version:?} {reading:?}, {which}");
            }
        }
    }
}

/// The record states two attributes and lists all three, the highest number
/// first. Its count and its list do not agree, so the list gives no order, and
/// the reading says nothing new. This fails where the list is taken without a
/// look at the count.
#[test]
fn a_list_that_is_longer_than_the_count_gives_no_order() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let made = write(&drawing(version));
        let file = listing(&made, |parts| [parts[2], parts[1], parts[0]]);
        let records = Records::of(&file);
        let changed: Vec<(u64, Vec<u8>)> = ROWS
            .iter()
            .map(|(_, owner, parts)| {
                let mut record = Record::of(&records, *owner);
                stating_two(&mut record, version);
                assert_eq!(record.own_targets().len(), 5, "the block, three attributes and the end marker");
                assert_eq!(record.own_targets()[1..4], [parts[2], parts[1], parts[0]], "the list is whole");
                (*owner, record.encoded())
            })
            .collect();
        let file = with_records(&file, &changed);
        for reading in READINGS {
            let (doc, right) = (read(&file, reading), read(&made, reading));
            for (what, owner, parts) in ROWS {
                let has = numbers(&doc, owner);
                if has != parts {
                    wrong.push(format!("{version:?} {reading:?} {what}: {has:X?} and not {parts:X?}"));
                }
            }
            assert_eq!(told(&doc), told(&right), "{version:?} {reading:?}");
        }
    }
    assert_none(&wrong);
}

/// In AC1015 a reference names its first and its last attribute, and each
/// attribute the next. There is no list, and the order is that of the numbers
/// as before.
#[test]
fn control_without_a_list_the_order_is_as_before() {
    for order in ORDERS {
        let mut doc = drawing(DxfVersion::AC1015);
        for (_, owner, _) in ROWS {
            let Some(EntityType::Insert(reference)) = doc.get_entity_mut(Handle::new(owner)) else {
                panic!("{owner:X} is in the document");
            };
            let made = reference.attributes.clone();
            reference.attributes = order.map(|n| made[n].clone()).into();
        }
        let file = write(&doc);
        for reading in READINGS {
            let doc = read(&file, reading);
            for (what, owner, parts) in ROWS {
                assert_eq!(numbers(&doc, owner), parts, "{reading:?} {what}");
            }
        }
    }
}
