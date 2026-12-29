//! Records that hold bits which no save writes, so that a record which goes
//! back by its stored bytes can be told from one that a save made anew.
//!
//! This library fills the bits behind a record's last reference with ones, as
//! AutoCAD does; other programs fill them with zeros. A drawing that the library
//! made gets the zeros here, in the records a test names; nothing that the
//! records say is another by it.

#![allow(dead_code, reason = "each test file uses a part of it")]
#![allow(clippy::string_slice, reason = "the texts that are cut are made of zeros and ones")]

use super::dwg_records::{named_in, section, with_sections, write, Records};
use acadrust::io::dwg::crc::{crc16, CRC16_SEED};
use acadrust::io::dwg::dwg_stream_readers::object_reader::tables::{read_block_header, BlockHeaderData};
use acadrust::io::dwg::dwg_stream_readers::object_reader::{DwgObjectReader, NonEntityCommonData};
use acadrust::io::dwg::DwgVersion;
use acadrust::tables::{BlockRecord, Layer};
use acadrust::types::Transparency;
use acadrust::{CadDocument, DxfVersion, Handle};

const OBJECTS: &str = "AcDb:AcDbObjects";

/// Every reference of a drawn record, those of its own data as well.
pub fn references(records: &Records, handle: u64) -> Vec<u64> {
    let (common, mut bits) = records.drawn(handle);
    let mut named: Vec<u64> = named_in(&common).into_iter().map(|(_, named)| named).collect();
    while bits.handle_remaining_bits() >= 8 {
        named.push(bits.read_handle());
    }
    bits.check_error().unwrap_or_else(|error| panic!("{handle:X}: its references: {error}"));
    named.retain(|named| *named != 0);
    named
}

/// How many bits stand behind the last reference of a drawn record.
fn bits_behind(records: &Records, handle: u64) -> u32 {
    let (_, mut bits) = records.drawn(handle);
    while bits.handle_remaining_bits() >= 8 {
        bits.read_handle();
    }
    bits.check_error().unwrap_or_else(|error| panic!("{handle:X}: its references: {error}"));
    u32::try_from(bits.handle_remaining_bits()).expect("bits")
}

/// `file` with zeros behind the last reference of each of these drawn records.
pub fn with_own_bits(file: &[u8], handles: &[Handle]) -> Vec<u8> {
    let records = Records::of(file);
    let changed: Vec<_> = handles
        .iter()
        .map(|handle| {
            let handle = handle.value();
            let behind = bits_behind(&records, handle);
            assert!((1..8).contains(&behind), "{handle:X}: {behind} bits behind its references");
            let mut record = records.bytes(handle).to_vec();
            let last = record.len() - 3;
            record[last] &= !((1_u8 << behind) - 1);
            (handle, sealed(record))
        })
        .collect();
    let file = with_changed(file, &changed);
    let after = Records::of(&file);
    for (handle, record) in &changed {
        assert_ne!(records.bytes(*handle), record, "{handle:X}: it had zeros there before");
        assert_eq!(after.bytes(*handle), record, "{handle:X}: the file has the changed record");
        assert_eq!(references(&after, *handle), references(&records, *handle), "{handle:X}");
    }
    file
}

/// `doc` as a file, with zeros behind the last reference of each of these drawn
/// records. One whose references end with a byte gets a transparency of its
/// own first, which moves that end. Before AC1018 there is no transparency, and
/// such a record stays as it is.
pub fn written_with_own_bits(doc: &mut CadDocument, handles: &[Handle]) -> Vec<u8> {
    let records = Records::of(&write(doc));
    for handle in handles {
        if bits_behind(&records, handle.value()) == 0 {
            doc.get_entity_mut(*handle).expect("entity").common_mut().transparency = Transparency::T_50;
        }
    }
    let file = write(doc);
    let records = Records::of(&file);
    let can_have: Vec<Handle> = handles
        .iter()
        .copied()
        .filter(|handle| records.version >= DxfVersion::AC1018 || bits_behind(&records, handle.value()) > 0)
        .collect();
    with_own_bits(&file, &can_have)
}

/// A record with the checksum that its bytes have.
pub fn sealed(mut record: Vec<u8>) -> Vec<u8> {
    let end = record.len() - 2;
    let sum = crc16(CRC16_SEED, &record[..end]);
    record[end..].copy_from_slice(&sum.to_le_bytes());
    record
}

/// `file` with other records in the places of its own, each of the same length.
pub fn with_changed(file: &[u8], changed: &[(u64, Vec<u8>)]) -> Vec<u8> {
    let records = Records::of(file);
    let objects = section(file, OBJECTS);
    let mut other = objects.clone();
    for (handle, record) in changed {
        assert_eq!(records.bytes(*handle).len(), record.len(), "{handle:X}: its length stays");
        assert_ne!(records.bytes(*handle), record, "{handle:X}: it is another record");
        let start = records.index[handle];
        other[start..start + record.len()].copy_from_slice(record);
    }
    if records.version >= DxfVersion::AC1018 {
        return with_sections(file, &[(OBJECTS, other)]);
    }
    // Before AC1018 the part stands in the file as it is.
    let start = file.windows(objects.len()).position(|bytes| bytes == objects).expect("part");
    let mut file = file.to_vec();
    file[start..start + other.len()].copy_from_slice(&other);
    file
}

pub fn as_bits(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:08b}")).collect()
}

/// The letters of a text as a record of this format has them, in bits.
pub fn letters(version: DxfVersion, text: &str) -> String {
    if version >= DxfVersion::AC1021 {
        text.encode_utf16().map(|unit| as_bits(&unit.to_le_bytes())).collect()
    } else {
        as_bits(text.as_bytes())
    }
}

/// `record` with other bits in the one place where it has `old`.
pub fn with_bits(record: &[u8], old: &str, new: &str) -> Vec<u8> {
    assert_eq!(old.len(), new.len(), "the record keeps its length");
    let bits = as_bits(&record[..record.len() - 2]);
    let places: Vec<usize> = (0..=bits.len() - old.len()).filter(|at| bits[*at..].starts_with(old)).collect();
    assert_eq!(places.len(), 1, "the record has these bits in one place");
    let bits = [&bits[..places[0]], new, &bits[places[0] + old.len()..]].concat();
    let mut record: Vec<u8> = (0..bits.len() / 8)
        .map(|byte| u8::from_str_radix(&bits[byte * 8..byte * 8 + 8], 2).expect("bits"))
        .collect();
    record.extend([0; 2]);
    sealed(record)
}

/// A block's record in the table of blocks.
pub fn block_header(file: &[u8], handle: Handle) -> (NonEntityCommonData, BlockHeaderData) {
    let records = Records::of(file);
    let objects = DwgObjectReader::new(section(file, OBJECTS), records.version, Default::default()).expect("records");
    let (kind, mut bits) = objects.read_record_at(records.index[&handle.value()]).expect("record");
    let common = objects.read_common_non_entity_data(&mut bits, kind);
    let version = DwgVersion::from_dxf_version(records.version).expect("format");
    let header = read_block_header(&mut bits, version);
    bits.check_error().unwrap_or_else(|error| panic!("{:X}: {error}", handle.value()));
    (common, header)
}

/// The name that the record at a block's begin has.
pub fn begin_name(records: &Records, begin: u64) -> String {
    let (_, mut bits) = records.drawn(begin);
    let name = bits.read_variable_text();
    bits.check_error().unwrap_or_else(|error| panic!("{begin:X}: {error}"));
    name
}

pub fn add_layer(doc: &mut CadDocument, name: &str) -> Handle {
    let mut layer = Layer::new(name);
    layer.handle = doc.allocate_handle();
    let handle = layer.handle;
    doc.layers.add(layer).expect("layer");
    handle
}

/// A block with a begin and an end. One whose name begins with an asterisk is
/// marked as unnamed.
pub fn add_block(doc: &mut CadDocument, name: &str) -> Handle {
    let mut block = BlockRecord::new(name);
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    block.flags.anonymous = name.starts_with('*');
    let handle = block.handle;
    doc.block_records.add(block).expect("block");
    handle
}

/// The block record that has this handle.
pub fn block_of(doc: &CadDocument, handle: Handle) -> &BlockRecord {
    doc.block_records.iter().find(|block| block.handle == handle).unwrap_or_else(|| panic!("no block {:X}", handle.value()))
}
