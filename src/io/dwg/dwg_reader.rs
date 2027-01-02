//! DWG file reader
//!
//! Reads DWG binary files and extracts structural information including
//! file headers, section metadata, and integrity checksums (CRC values).
//!
//! ## AC1021 (R2007) CRC-64 Extraction
//!
//! The AC1021 format stores a 64-bit CRC in the compressed metadata header.
//! This reader extracts and reports all CRC values, including:
//! - **Header CRC-64**: The master integrity checksum at offset 0x108
//! - **Pages Map CRC**: Checksums for the page directory
//! - **Sections Map CRC**: Checksums for the section directory
//! - **Per-page CRC**: Individual page checksums (in section map entries)
//!
//! ## Usage
//!
//! ```rust,ignore
//! use acadrust::io::dwg::dwg_reader::DwgReader;
//!
//! let reader = DwgReader::from_file("drawing.dwg")?;
//! let info = reader.read_file_header()?;
//!
//! // Access CRC-64 from AC1021 files
//! if let Some(metadata) = &info.ac21_metadata {
//!     println!("Header CRC-64: {:#018X}", metadata.header_crc64);
//! }
//! ```

use std::collections::HashMap;
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use byteorder::{LittleEndian, ReadBytesExt};

use crate::document::{
    DwgAuxHeaderRepeats, DwgAuxHeaderValues, DwgPartId, DwgReadRecord, DwgRebuilding,
    DwgSourceAuxHeader, DwgSourcePart, DwgSourceParts, DwgStoredForm, DwgStoredSection,
    DwgUnwrittenKind, DwgUnwrittenPart, DwgXrefManifest,
};
use crate::error::DxfError;
use crate::io::dwg::checksum::{adler32_checksum, apply_magic_sequence, apply_mask};
use crate::io::dwg::crc::{dwg_ac21_mirrored_crc64, dwg_ac21_page_checksum};
use crate::io::dwg::decompressor_ac18::{decompress_ac18, decompress_ac18_supplied};
use crate::io::dwg::decompressor_ac21::{decompress_ac21, decompress_ac21_supplied};
use crate::io::dwg::dwg21_metadata::Dwg21CompressedMetadata;
use crate::io::dwg::dwg_document_builder::joined_faults;
use crate::io::dwg::dwg_stream_readers::handle_reader::count_framed_pairs;
use crate::io::dwg::dwg_version::DwgVersion;
use crate::io::dwg::dwg_writer::records_changed_by_a_save;
use crate::io::dwg::file_headers::section_definition::{
    names, LEFT_OUT_SECTIONS, WRITTEN_SECTIONS,
};
use crate::io::dwg::parallel::{map_ordered, worker_count};
use crate::io::dwg::preview;
use crate::io::dwg::reed_solomon::reed_solomon_decode;
use crate::io::dwg::shard_plan::ShardState;
use crate::io::dwg::size_limits::{
    size_from_file, try_vec_with_capacity, try_zeroed_vec, MAX_DATA_PAGE_SIZE, MAX_SECTION_SIZE,
    MAX_SYSTEM_PAGE_SIZE,
};
use crate::io::read::{push_read_diagnostic, ReadDiagnostic, ReadStage, SourceFormat};
use crate::notification::{NotificationCollection, NotificationType};

fn report_read_error(
    notifications: &mut NotificationCollection,
    diagnostics: &mut Vec<ReadDiagnostic>,
    code: &str,
    stage: ReadStage,
    section: Option<&str>,
    message: String,
) {
    notifications.notify(NotificationType::Error, message.clone());
    let mut diagnostic = ReadDiagnostic::new(code, stage, message);
    diagnostic.section = section.map(str::to_owned);
    push_read_diagnostic(diagnostics, diagnostic);
}

// AC1032 widens each of the three maintenance release fields by two bytes.
pub(crate) fn aux_header_release_extra(version: crate::types::DxfVersion) -> usize {
    if version >= crate::types::DxfVersion::AC1032 {
        2
    } else {
        0
    }
}

const AUX_HEADER_SHORT_PREFIX: usize = 107;
const AUX_HEADER_LONG_PREFIX: usize = AUX_HEADER_SHORT_PREFIX + 6;
/// What follows the last save count in both layouts.
const AUX_HEADER_TRAILER: usize = 16;

/// Decode the save fields as a unit; do not keep just the readable prefix.
///
/// The section's first three bytes are not asked for: they differ between
/// sound drawings. What tells other bytes, or a section that is read off its
/// place, is the version number behind them and one constant. The number is of
/// the program that saved the file, which can be later than the format, so any
/// that fits one byte will do. The constant is the -1 after the first count
/// from AC1018 on. In AC1015 those bytes can hold a place in the file, and it
/// is the 1 before the zeros in front of the dates; later formats can hold
/// another value there.
fn parse_aux_header(data: &[u8], version: crate::types::DxfVersion) -> Option<DwgAuxHeaderValues> {
    let extra = aux_header_release_extra(version);
    if data.len() < AUX_HEADER_SHORT_PREFIX + 3 * extra {
        return None;
    }

    let long = |at| i32::from_le_bytes(data[at..at + 4].try_into().unwrap());
    let short = |at| i16::from_le_bytes(data[at..at + 2].try_into().unwrap());
    let constant = if version < crate::types::DxfVersion::AC1018 {
        short(41) == 1
    } else {
        long(11 + extra) == -1
    };
    if !(1..=0xff).contains(&short(3)) || !constant {
        return None;
    }
    Some(DwgAuxHeaderValues {
        first_save_count: long(7 + extra),
        save_count_part1: short(15 + extra),
        save_count_part2: short(17 + extra),
        educational_mark: long(83 + 3 * extra),
        later_save_count: short(89 + 3 * extra),
        last_save_count: long(103 + 3 * extra),
    })
}

#[cfg(test)]
mod aux_header_tests {
    use super::{decode_ac21_page, parse_aux_header, Ac21EncodedPage, DwgAuxHeaderValues};
    use crate::io::dwg::compressor_ac21::compress_ac21;
    use crate::io::dwg::reed_solomon::{reed_solomon_encode, RS_DATA_PRIM_POLY};
    use crate::document::HeaderVariables;
    use crate::io::dwg::dwg_stream_writers::aux_header_writer::write_aux_header;
    use crate::types::DxfVersion;

    #[test]
    fn aux_header_parser_requires_the_whole_last_count_in_each_layout() {
        for (version, required) in [(DxfVersion::AC1015, 107), (DxfVersion::AC1032, 113)] {
            let full = write_aux_header(version, &HeaderVariables::default());
            for length in 0..=full.len() {
                let expected = (length >= required).then(DwgAuxHeaderValues::default);
                assert_eq!(
                    parse_aux_header(&full[..length], version),
                    expected,
                    "{version:?} with {length} bytes"
                );
            }
        }
    }

    #[test]
    fn aux_header_ac21_decode_reports_supplied_bytes_before_padding() {
        let full = write_aux_header(DxfVersion::AC1021, &HeaderVariables::default());
        for length in [106, 107] {
            let compressed = compress_ac21(&full[..length]);
            assert!(compressed.len() < length);
            let mut encoded = [0_u8; 255];
            reed_solomon_encode(&compressed, &mut encoded, 1, 251, RS_DATA_PRIM_POLY);
            let (output, supplied) = decode_ac21_page(
                Ac21EncodedPage::OnDisk(&encoded),
                compressed.len(),
                1,
                251,
                compressed.len() as u64,
                full.len() as u64,
                None,
            )
            .unwrap();
            assert_eq!(supplied, length);
            assert_eq!(output[..supplied], full[..length]);
            assert_eq!(
                parse_aux_header(&output[..supplied], DxfVersion::AC1021),
                (length == 107).then(DwgAuxHeaderValues::default)
            );
        }
    }
}

#[cfg(test)]
mod aux_header_supply_sweep {
    // Exercise AuxHeader provenance after the page and section maps are
    // decoded: the trials build those records directly. Use the normal
    // section length for each layout; other whole lengths are not swept.
    // Sound AC1021 packed pages use literals so the oracle can locate their
    // bytes; this is not a sweep of general AC1021 back-reference programs.
    // AC18's section-wide declared page size and storage selector stay fixed
    // in each fixture (both storage methods are exercised separately).
    // Encrypted pages are excluded because their checksums are not checked.
    use super::*;
    use crate::document::{CadDocument, HeaderVariables};
    use crate::io::dwg::compression::DwgLZ77AC18Compressor;
    use crate::io::dwg::decompressor_ac21::decompress_copy_n_reordered;
    use crate::io::dwg::dwg_stream_writers::aux_header_writer::write_aux_header_with_release;
    use crate::io::dwg::reed_solomon::{
        reed_solomon_encode, reed_solomon_encode_compact, RS_DATA_PRIM_POLY,
    };
    use crate::types::DxfVersion;
    use crate::DwgWriter;

    const NAME: &str = "AcDb:AuxHeader";
    const NEW: [i32; 6] = [1, 1, 0, 1, 1, 0];
    const SOUND: [i32; 6] = [70_027, 3_122, 514, 2_619, 0x0a0b_0c0d, 0x0102_0304];
    const PAGE: i32 = 1;
    const PREFIX: usize = 32;

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Storage {
        Linear,
        Ac18Stored,
        Ac18Packed,
        Ac21Stored,
        Ac21Packed,
    }

    impl Storage {
        fn checks_data(self) -> bool {
            matches!(self, Self::Ac18Stored | Self::Ac18Packed)
        }

        fn page_base(self) -> usize {
            match self {
                Self::Ac21Stored | Self::Ac21Packed => AC21_FILE_HEADER_SIZE as usize,
                _ => 0,
            }
        }

        fn page(self, data: &[u8], at: usize) -> (Vec<u8>, usize) {
            match self {
                Self::Linear => (data.to_vec(), data.len()),
                Self::Ac21Stored => (reed_solomon_encode_compact(data, 251), data.len()),
                Self::Ac18Stored | Self::Ac18Packed => {
                    let payload = if self == Self::Ac18Packed {
                        DwgLZ77AC18Compressor::new().compress(data, 0, data.len())
                    } else {
                        data.to_vec()
                    };
                    (ac18_page(&payload, data.len(), at, 0), payload.len())
                }
                Self::Ac21Packed => {
                    // A single literal run in one RS lane. This makes the
                    // source byte of every literal independently enumerable.
                    let mut payload = vec![0x0f, (data.len() - 23) as u8];
                    let mut encoded_order = [0_u8; 32];
                    for chunk in data.chunks(32) {
                        let order = literal_order(chunk.len());
                        for (&byte, &source) in chunk.iter().zip(&order) {
                            encoded_order[source as usize] = byte;
                        }
                        payload.extend_from_slice(&encoded_order[..chunk.len()]);
                    }
                    let stored = payload.len();
                    let mut encoded = vec![0; 255];
                    reed_solomon_encode(&payload, &mut encoded, 1, 251, RS_DATA_PRIM_POLY);
                    (encoded, stored)
                }
            }
        }
    }

    fn ac18_page(payload: &[u8], unpacked: usize, at: usize, logical: usize) -> Vec<u8> {
        let mut header = [0_u8; 32];
        header[..4].copy_from_slice(&0x4163_043b_u32.to_le_bytes());
        header[4..8].copy_from_slice(&1_i32.to_le_bytes());
        header[8..12].copy_from_slice(&(payload.len() as i32).to_le_bytes());
        header[12..16].copy_from_slice(&(unpacked as i32).to_le_bytes());
        header[16..24].copy_from_slice(&(logical as i64).to_le_bytes());
        let checksum = adler32_checksum(0, payload);
        header[28..32].copy_from_slice(&checksum.to_le_bytes());
        let head = adler32_checksum(checksum, &header);
        header[24..28].copy_from_slice(&head.to_le_bytes());
        apply_mask(&mut header, at as u64);
        header.into_iter().chain(payload.iter().copied()).collect()
    }

    fn ac18_literal(raw: &[u8]) -> Vec<u8> {
        let mut packed = vec![0, (raw.len() - 18) as u8];
        packed.extend_from_slice(raw);
        packed
    }

    fn required_len(version: DxfVersion) -> usize {
        if version == DxfVersion::AC1032 { 113 } else { 107 }
    }

    fn literal_order(len: usize) -> [u8; 32] {
        let indices = std::array::from_fn::<_, 32, _>(|index| index as u8);
        if len == 32 {
            std::array::from_fn(|index| (24 - index / 8 * 8 + index % 8) as u8)
        } else {
            let mut order = [0; 32];
            decompress_copy_n_reordered(&indices, 0, &mut order, 0, len);
            order
        }
    }

    fn own_values(storage: Storage, version: DxfVersion, page: &[u8], stored: usize) -> Option<[i32; 6]> {
        let tail = if version == DxfVersion::AC1032 { 6 } else { 0 };
        let required = 107 + tail;
        let mut data;
        let bytes = if storage == Storage::Ac21Packed {
            let packed = page.get(..stored)?;
            let opcode = *packed.first()?;
            let (start, len) = match opcode {
                0x20..=0x2f => return None,
                15 => (2, usize::from(*packed.get(1)?) + 23),
                _ => (1, usize::from(opcode) + 8),
            };
            let literal = packed.get(start..start + len)?;
            data = literal
                .chunks(32)
                .flat_map(|chunk| {
                    literal_order(chunk.len())
                        .into_iter()
                        .take(chunk.len())
                        .map(|index| chunk[index as usize])
                })
                .collect::<Vec<_>>();
            if data.len() < required {
                // A shorter literal can leave a complete long match in the
                // originally literal bytes. Certify that match independently:
                // both operands must exist and the entire reference is to
                // data already supplied by the literal or copied from it.
                let operands: [u8; 3] = packed.get(start + len..start + len + 3)?.try_into().ok()?;
                let [op @ 0..=15, low, high] = operands else {
                    return None;
                };
                let distance = 1 + usize::from(low) + (usize::from(high & 0x78) << 5);
                let count = 19 + usize::from(op) + usize::from((high >> 3) & 0x10);
                if distance > data.len() || data.len() + count < required {
                    return None;
                }
                for _ in 0..count {
                    data.push(data[data.len() - distance]);
                }
            }
            data.as_slice()
        } else {
            page.get(..stored)?
        };
        if bytes.len() < required {
            return None;
        }
        let long = |at| i32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let short = |at| i32::from(i16::from_le_bytes(bytes[at..at + 2].try_into().unwrap()));
        let head = tail / 3;
        let constant = if version == DxfVersion::AC1015 {
            bytes[41..43] == [1, 0]
        } else {
            long(11 + head) == -1
        };
        if bytes[3] == 0 || bytes[4] != 0 || !constant {
            return None;
        }
        Some([long(7 + head), short(15 + head), short(17 + head), short(89 + tail),
            long(103 + tail), long(83 + tail)])
    }

    #[derive(Clone, Copy, Debug)]
    enum Word {
        Number, Start, Stored, Unpacked, Whole, Logical, Section, Checksum, Crc,
    }

    impl Word {
        fn bits(self, storage: Storage) -> u32 {
            match storage {
                Storage::Linear | Storage::Ac18Stored | Storage::Ac18Packed => 32,
                Storage::Ac21Stored | Storage::Ac21Packed => 64,
            }
        }

        fn base(self, page: &DwgPageCrcInfo, whole: usize, section: u64) -> u64 {
            match self {
                Self::Number => page.page_number as u64,
                Self::Start => PREFIX as u64,
                Self::Stored => page.compressed_size,
                Self::Unpacked => page.decompressed_size,
                Self::Whole => whole as u64,
                Self::Logical => page.offset,
                Self::Section => section,
                Self::Checksum => page.checksum,
                Self::Crc => page.crc,
            }
        }
    }

    struct Trial {
        version: DxfVersion,
        storage: Storage,
        info: DwgFileHeaderInfo,
        bytes: Vec<u8>,
        at: usize,
        page: DwgPageCrcInfo,
        whole: usize,
        section_len: usize,
    }

    impl Trial {
        fn new(version: DxfVersion, storage: Storage, data: &[u8]) -> Self {
            let seed = DwgWriter::write_to_vec(&CadDocument::with_version(version)).unwrap();
            let mut info = DwgReader::from_stream(Cursor::new(seed)).read_file_header().unwrap();
            let at = storage.page_base() + PREFIX;
            let (page, stored) = storage.page(data, at);
            let whole = page.len();
            let mut bytes = vec![0; at];
            bytes.extend(page);
            info.section_descriptors.clear();
            info.section_locators.clear();
            info.page_records.clear();
            let page = DwgPageCrcInfo {
                page_number: PAGE as i64,
                offset: 0,
                size: whole as i64,
                decompressed_size: data.len() as u64,
                compressed_size: stored as u64,
                checksum: 0,
                crc: 0,
            };
            if storage == Storage::Linear {
                info.section_locators.insert(NAME.to_owned(), (PREFIX as i64, data.len() as i64));
            } else {
                info.page_records.insert(PAGE, (PREFIX as i64, whole as i64));
                info.section_descriptors.push(DwgSectionInfo {
                    name: NAME.to_owned(),
                    compressed_size: data.len() as u64,
                    decompressed_size: data.len() as u64,
                    encrypted: 0,
                    hash_code: 0,
                    encoding: match storage {
                        Storage::Ac18Stored | Storage::Ac21Stored => 1,
                        Storage::Ac18Packed => 2,
                        Storage::Ac21Packed => 4,
                        Storage::Linear => panic!("linear storage takes the branch above"),
                    },
                    page_count: 1,
                    pages: vec![page.clone()],
                });
            }
            Self { version, storage, info, bytes, at, page, whole, section_len: data.len() }
        }

        fn word(&mut self, field: Word, value: u64) {
            if self.storage == Storage::Linear {
                let locator = self.info.section_locators.get_mut(NAME).unwrap();
                match field {
                    Word::Start => locator.0 = i64::from(value as i32),
                    Word::Stored => locator.1 = i64::from(value as i32),
                    _ => panic!("the tests change only the start and stored size of a linear section, not {field:?}"),
                }
                return;
            }
            let section = &mut self.info.section_descriptors[0];
            let page = &mut section.pages[0];
            match field {
                Word::Number => page.page_number = value as i64,
                // Physical locations are derived from preceding page records.
                Word::Start => self.info.page_records.get_mut(&PAGE).unwrap().0 = value as i64,
                Word::Stored => page.compressed_size = value,
                Word::Unpacked => page.decompressed_size = value,
                Word::Whole => self.info.page_records.get_mut(&PAGE).unwrap().1 = value as i64,
                Word::Logical => page.offset = value,
                Word::Section => section.compressed_size = value,
                Word::Checksum => page.checksum = value,
                Word::Crc => page.crc = value,
            }
        }

        fn read(&self, failsafe: bool) -> [i32; 6] {
            let options = DwgReadOptions {
                failsafe,
                ..DwgReadOptions::default()
            };
            let mut reader = DwgReader::from_stream_with_options(Cursor::new(&self.bytes), options);
            let numbered = self.info.page_records.iter().map(|(&id, &row)| (i64::from(id), row));
            reader.numbered_pages = numbered.collect();
            let values = reader.read_aux_header(&self.info, self.version).unwrap_or_default();
            [
                values.first_save_count, i32::from(values.save_count_part1),
                i32::from(values.save_count_part2), i32::from(values.later_save_count),
                values.last_save_count, values.educational_mark,
            ]
        }
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct Classes {
        defaults: usize,
        sound: usize,
        supplied: usize,
        opcode_either: usize,
        failures: usize,
    }

    #[derive(Default)]
    struct Tally {
        modes: [Classes; 2],
        examples: Vec<String>,
    }

    impl Tally {
        fn check(
            &mut self, trial: &Trial, damage: impl std::fmt::Debug,
            permitted: Option<[i32; 6]>, require: Option<[i32; 6]>,
        ) {
            for failsafe in [false, true] {
                let got = trial.read(failsafe);
                let counts = &mut self.modes[usize::from(failsafe)];
                let matches = match require {
                    Some(NEW) => { counts.defaults += 1; got == NEW }
                    Some(SOUND) => { counts.sound += 1; got == SOUND }
                    Some(expected) => { counts.supplied += 1; got == expected }
                    None => { counts.opcode_either += 1; got == NEW || got == SOUND }
                };
                if !matches {
                    counts.failures += 1;
                    if self.examples.len() < 8 {
                        self.examples.push(format!(
                            "{:?} {:?} failsafe={failsafe} {damage:?}: got {got:?}; damaged bytes {permitted:?}; exact {require:?}",
                            trial.version, trial.storage
                        ));
                    }
                }
            }
        }
    }

    fn damage_bits(trial: &mut Trial, tally: &mut Tally) {
        for byte in 0..trial.whole {
            for bit in 0..8 {
                trial.bytes[trial.at + byte] ^= 1 << bit;
                let checked = trial.storage.checks_data();
                let own = if checked {
                    None
                } else {
                    own_values(trial.storage, trial.version, &trial.bytes[trial.at..], trial.page.compressed_size as usize)
                };
                let required = if checked {
                    Some(NEW)
                } else if trial.storage != Storage::Ac21Packed || byte >= 2 {
                    // The literal layout is unchanged. The page states no
                    // checksum, so the actual stored byte (or unchanged
                    // parity) is authoritative; without the version number
                    // or the format's constant it defaults.
                    Some(own.unwrap_or(NEW))
                } else {
                    // A changed opcode can define a different instruction
                    // sequence. Require the prefix of any complete literal
                    // the test can establish; otherwise allow sound or
                    // default, not a value invented by the decoder.
                    own
                };
                tally.check(trial, ("page byte", byte, "bit", bit), own, required);
                trial.bytes[trial.at + byte] ^= 1 << bit;
            }
        }
    }

    fn record_outcome(trial: &Trial, word: Word, value: u64) -> [i32; 6] {
        let required = required_len(trial.version) as u64;
        let has_prefix = |enough| if enough { SOUND } else { NEW };
        match word {
            Word::Stored | Word::Unpacked
                if trial.version == DxfVersion::AC1021 && value > MAX_DATA_PAGE_SIZE as u64 =>
            {
                NEW
            }
            Word::Section => has_prefix(
                value >= required && value <= MAX_SECTION_SIZE as u64
                    // The single AC18 page permits at most one page of padding.
                    && (!trial.storage.checks_data() || value <= 2 * trial.section_len as u64),
            ),
            // The whole number counts, not the 32 bits that a page is
            // looked up by.
            Word::Number => has_prefix(value == PAGE as u64),
            Word::Start => has_prefix(value == PREFIX as u64),
            Word::Stored if trial.storage == Storage::Linear => {
                has_prefix(i64::from(value as i32) >= required as i64)
            }
            Word::Stored if trial.storage == Storage::Ac21Stored => has_prefix(value >= required),
            Word::Stored => {
                // The literal must be complete. Raising the stored length
                // within one lane leaves its bytes alone; additional lanes
                // use a stride that no longer decodes this fixture's marker.
                has_prefix(value >= trial.page.compressed_size && value.next_multiple_of(8) <= 251)
            }
            Word::Unpacked => has_prefix(
                value >= required && (trial.storage != Storage::Ac21Packed
                    || value != trial.page.compressed_size),
            ),
            Word::Logical => has_prefix(value == 0),
            Word::Checksum | Word::Crc => {
                // The page is as it was. Zero states no sum; no other value
                // tried here is the page's own.
                has_prefix(value == 0)
            }
            Word::Whole => {
                let limit = (value as i64).max(0) as usize;
                let enough = match trial.storage {
                    Storage::Ac18Stored => limit >= 32 + required as usize,
                    Storage::Ac18Packed => {
                        // This is a true prefix of a known-good compressed
                        // stream, not a changed instruction or match offset.
                        let payload = &trial.bytes[trial.at + 32..];
                        decompress_ac18(&payload[..payload.len().min(limit.saturating_sub(32))],
                            trial.section_len).len() >= required as usize
                    }
                    Storage::Ac21Stored => limit >= required as usize,
                    Storage::Ac21Packed => limit >= trial.page.compressed_size as usize,
                    Storage::Linear => panic!("`damage_records` leaves {word:?} out for linear storage"),
                };
                has_prefix(enough)
            }
        }
    }

    fn damage_records(trial: &mut Trial, tally: &mut Tally) {
        let fields: &[Word] = match trial.storage {
            Storage::Linear => &[Word::Start, Word::Stored],
            Storage::Ac18Stored | Storage::Ac18Packed => &[Word::Number, Word::Whole, Word::Section],
            Storage::Ac21Stored | Storage::Ac21Packed => &[
                Word::Number, Word::Stored, Word::Unpacked, Word::Whole, Word::Logical,
                Word::Section, Word::Checksum, Word::Crc,
            ],
        };
        for &word in fields {
            let base = word.base(&trial.page, trial.whole, trial.section_len as u64);
            let bits = (0..word.bits(trial.storage)).map(|bit| base ^ (1_u64 << bit));
            for value in bits.chain([base.saturating_sub(1), base + 1, 0, 1 << 24]) {
                trial.word(word, value);
                tally.check(trial, (word, value), None, Some(record_outcome(trial, word, value)));
            }
            trial.word(word, base);
        }
        if trial.storage == Storage::Linear {
            return;
        }
        for value in [PREFIX - 1, PREFIX + 1, 0, 1 << 24] {
            trial.word(Word::Start, value as u64);
            let own = if trial.storage == Storage::Ac21Packed {
                // This is a derived physical address, not bytes covered by a
                // checked checksum. A shifted address can still name a valid
                // stream (for example, the old length byte is a new opcode).
                trial.bytes.get(trial.storage.page_base() + value..).and_then(|page| {
                    own_values(trial.storage, trial.version, page, trial.page.compressed_size as usize)
                })
            } else {
                None
            };
            let required = own.unwrap_or_else(|| record_outcome(trial, Word::Start, value as u64));
            tally.check(trial, (Word::Start, value), own, Some(required));
        }
        trial.word(Word::Start, PREFIX as u64);

        // AC18 stores these words in the masked data-page header.
        if trial.storage.checks_data() {
            for (name, offset, width, base) in [
                ("stored", 8, 4, trial.page.compressed_size),
                ("unpacked", 12, 4, trial.page.decompressed_size),
                ("logical start", 16, 8, 0),
            ] {
                for value in [base.wrapping_sub(1), base + 1, 0, 1 << 24] {
                    if value == base {
                        continue;
                    }
                    for i in 0..width {
                        trial.bytes[trial.at + offset + i] ^= ((base ^ value) >> (i * 8)) as u8;
                    }
                    tally.check(trial, (name, value), None, Some(NEW));
                    for i in 0..width {
                        trial.bytes[trial.at + offset + i] ^= ((base ^ value) >> (i * 8)) as u8;
                    }
                }
            }
        }
    }

    fn overlaps(trial: &mut Trial, tally: &mut Tally, raw: &[u8]) {
        if trial.storage == Storage::Linear {
            return; // A linear section has a single locator, not a page list.
        }
        let mut different = raw.to_vec();
        let mark = if trial.version == DxfVersion::AC1032 { 89 } else { 83 };
        different[mark..mark + 4].copy_from_slice(&0x7654_3210_i32.to_le_bytes());
        // Place the damaged page at the same logical offset as the sound page.
        let at = trial.bytes.len();
        let (mut damaged, stored) = trial.storage.page(&different, at);
        let bounded_size = if trial.storage.checks_data() {
            damaged[24] ^= 1;
            damaged.len()
        } else {
            // No checked data checksum exists here. End the damaged page
            // inside its last count instead.
            106
        };
        trial.info.page_records.insert(2, ((at - trial.storage.page_base()) as i64, bounded_size as i64));
        trial.bytes.extend(damaged);
        let mut second = trial.page.clone();
        second.page_number = 2;
        second.compressed_size = stored as u64;
        {
            let section = &mut trial.info.section_descriptors[0];
            section.pages.push(second);
            section.page_count = 2;
        }
        // AC18 replaces bytes at their logical offsets. AC1021 appends,
        // so an overlapping later page cannot supply the section's prefix.
        let ac18 = trial.storage.checks_data();
        tally.check(trial, "damaged over sound", None, Some(if ac18 { NEW } else { SOUND }));
        trial.info.section_descriptors[0].pages.swap(0, 1);
        tally.check(trial, "sound over damaged", None, Some(if ac18 { SOUND } else { NEW }));
    }

    fn checked_packed_cases(trial: &mut Trial, tally: &mut Tally, raw: &[u8]) {
        let required = required_len(trial.version);
        let original = std::mem::take(&mut trial.bytes);
        let mut read_case = |damage, packed: &[u8], bound, declared, expected| {
            // Checksums always cover the entire supplied packed stream. A
            // shorter page record intentionally makes some of it unreachable.
            trial.bytes.truncate(trial.at);
            trial.bytes.resize(trial.at, 0);
            trial.bytes.extend(ac18_page(packed, raw.len(), trial.at, 0));
            trial.word(Word::Whole, bound as u64);
            trial.word(Word::Stored, packed.len() as u64);
            trial.word(Word::Section, declared as u64);
            tally.check(trial, damage, None, Some(expected));
        };

        let mut invalid = ac18_literal(&raw[..required - 33]);
        invalid.extend([0x3f, 0xfc, 0xff, 0x11]); // 33 bytes, distance 16384
        read_case(
            "checked match before page history", &invalid, 32 + invalid.len(), raw.len(), NEW,
        );

        let literal = ac18_literal(&raw[..required]);
        read_case(
            "checked literal cut by page record", &literal, 32 + literal.len() - 1, raw.len(), NEW,
        );
        read_case(
            "checked literal cut by section size", &literal, 32 + literal.len(), required - 1, NEW,
        );

        let mut matched = ac18_literal(&raw[..required - 4]);
        let bound = 32 + matched.len() + 1;
        matched.extend([0x50, 0x00, 0x11]); // 4 bytes, distance 1
        read_case("checked match cut before its operand", &matched, bound, raw.len(), NEW);
        read_case(
            "checked match cut by section size", &matched, 32 + matched.len(), required - 1, NEW,
        );

        let mut changed = raw.to_vec();
        let mark = required - 24;
        changed[mark] ^= 0x20;
        let mut expected = SOUND;
        expected[5] ^= 0x20;
        let literal = ac18_literal(&changed);
        read_case(
            "checked literal changes its own mark", &literal, 32 + literal.len(), raw.len(), expected,
        );

        trial.bytes = original;
        trial.word(Word::Whole, trial.whole as u64);
        trial.word(Word::Stored, trial.page.compressed_size);
        trial.word(Word::Section, raw.len() as u64);
    }

    fn split_page_cases(version: DxfVersion, storage: Storage, tally: &mut Tally, raw: &[u8]) {
        const SPLIT: usize = 64;
        let mut trial = Trial::new(version, storage, &raw[..SPLIT]);
        let at = trial.bytes.len();
        let tail = &raw[SPLIT..];
        let (page, stored) = if storage.checks_data() {
            let packed;
            let payload = if storage == Storage::Ac18Packed {
                packed = DwgLZ77AC18Compressor::new().compress(tail, 0, tail.len());
                packed.as_slice()
            } else {
                tail
            };
            (ac18_page(payload, tail.len(), at, SPLIT), payload.len())
        } else {
            storage.page(tail, at)
        };
        let location = (at - storage.page_base()) as i64;
        trial.info.page_records.insert(2, (location, page.len() as i64));
        let section = &mut trial.info.section_descriptors[0];
        section.compressed_size = raw.len() as u64;
        section.page_count = 2;
        section.pages.push(DwgPageCrcInfo {
            page_number: 2, offset: SPLIT as u64, size: page.len() as i64,
            decompressed_size: tail.len() as u64, compressed_size: stored as u64,
            checksum: 0, crc: 0,
        });
        trial.bytes.extend(page);
        tally.check(&trial, "sound section split across two pages", None, Some(SOUND));
        trial.info.page_records.get_mut(&2).unwrap().1 = if storage.checks_data() { 32 } else { 1 };
        tally.check(&trial, "split section missing its second page data", None, Some(NEW));
    }

    type ClassCases = Vec<(DxfVersion, Storage, [Classes; 2])>;

    fn sweep(pass: usize) -> (ClassCases, Vec<String>) {
        let values = DwgAuxHeaderValues {
            first_save_count: SOUND[0],
            save_count_part1: SOUND[1] as i16,
            save_count_part2: SOUND[2] as i16,
            later_save_count: SOUND[3] as i16,
            last_save_count: SOUND[4],
            educational_mark: SOUND[5],
        };
        let mut failures = Vec::new();
        let mut summary = Vec::new();
        for version in [
            DxfVersion::AC1015, DxfVersion::AC1018, DxfVersion::AC1021,
            DxfVersion::AC1024, DxfVersion::AC1027, DxfVersion::AC1032,
        ] {
            let raw = write_aux_header_with_release(version, &HeaderVariables::default(), 0, &values);
            let storages: &[Storage] = match version {
                DxfVersion::AC1015 => &[Storage::Linear],
                DxfVersion::AC1021 => &[Storage::Ac21Stored, Storage::Ac21Packed],
                _ => &[Storage::Ac18Stored, Storage::Ac18Packed],
            };
            for &storage in storages {
                let mut trial = Trial::new(version, storage, &raw);
                let mut tally = Tally::default();
                tally.check(&trial, "sound", None, Some(SOUND));
                damage_bits(&mut trial, &mut tally);
                damage_records(&mut trial, &mut tally);
                if storage == Storage::Ac21Stored {
                    // Framing bytes follow the stored data even though the
                    // unpacked-size field still says the section is whole.
                    let sound_page = trial.bytes[trial.at..].to_vec();
                    let short = reed_solomon_encode_compact(&raw[..106], 251);
                    trial.word(Word::Stored, 106);
                    trial.bytes[trial.at..].fill(0xa5);
                    trial.bytes[trial.at..trial.at + short.len()].copy_from_slice(&short);
                    tally.check(&trial, "stored=106 with framing after data", None, Some(NEW));
                    trial.bytes[trial.at..].copy_from_slice(&sound_page);
                    trial.word(Word::Stored, raw.len() as u64);
                }
                if storage == Storage::Ac18Packed {
                    checked_packed_cases(&mut trial, &mut tally, &raw);
                }
                overlaps(&mut trial, &mut tally, &raw);
                if storage != Storage::Linear {
                    split_page_cases(version, storage, &mut tally, &raw);
                }
                for (failsafe, counts) in [false, true].into_iter().zip(&tally.modes) {
                    println!(
                        "sweep {pass} {version:?} {storage:?} failsafe={failsafe}: {counts:?}"
                    );
                }
                summary.push((version, storage, tally.modes));
                failures.extend(tally.examples);
            }
        }
        (summary, failures)
    }

    #[test]
    fn aux_header_page_damage_only_keeps_values_the_file_supplied() {
        let (first, failures) = sweep(1);
        assert!(failures.is_empty(), "AuxHeader provenance failures:\n{}", failures.join("\n"));
        let (second, failures) = sweep(2);
        assert!(failures.is_empty(), "AuxHeader provenance failures:\n{}", failures.join("\n"));
        assert_eq!(first, second, "sweep classes must be repeatable");
    }
}

/// The description and MEASUREMENT of a Template section.
fn parse_template(
    data: &[u8],
    version: crate::types::DxfVersion,
    encoding: crate::io::dxf::code_page::LegacyEncoding,
) -> Result<(String, i16), DxfError> {
    let length_bytes = data
        .get(..2)
        .ok_or_else(|| DxfError::InvalidFormat("Truncated Template length".into()))?;
    let description_len = i16::from_le_bytes(length_bytes.try_into().unwrap());
    if description_len < 0 {
        return Err(DxfError::InvalidFormat(
            "Negative Template description length".into(),
        ));
    }

    let character_width = if version >= crate::types::DxfVersion::AC1021 {
        2
    } else {
        1
    };
    let description_bytes = (description_len as usize)
        .checked_mul(character_width)
        .ok_or_else(|| DxfError::InvalidFormat("Invalid Template length".into()))?;
    let measurement_offset = 2usize
        .checked_add(description_bytes)
        .ok_or_else(|| DxfError::InvalidFormat("Invalid Template length".into()))?;
    let measurement_bytes = data
        .get(measurement_offset..measurement_offset + 2)
        .ok_or_else(|| DxfError::InvalidFormat("Truncated Template payload".into()))?;
    let measurement = i16::from_le_bytes(measurement_bytes.try_into().unwrap());
    if !matches!(measurement, 0 | 1) {
        return Err(DxfError::InvalidFormat(format!(
            "Invalid MEASUREMENT value: {measurement}"
        )));
    }
    let bytes = &data[2..measurement_offset];
    let description = if character_width == 2 {
        let units: Vec<u16> = bytes
            .as_chunks::<2>().0.iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        encoding.decode(bytes).0.into_owned()
    };
    Ok((description.trim_end_matches('\0').to_string(), measurement))
}

#[cfg(test)]
mod template_tests {
    use super::parse_template;
    use crate::types::DxfVersion;

    #[test]
    fn parses_nonempty_description_and_rejects_malformed_payloads() {
        let parse =
            |data: &[u8], version| parse_template(data, version, encoding_rs::WINDOWS_1252.into());
        assert_eq!(
            parse(&[3, 0, b'a', b'b', b'c', 1, 0], DxfVersion::AC1018).unwrap(),
            ("abc".to_string(), 1)
        );
        assert_eq!(
            parse(&[1, 0, b'a', 0, 1, 0], DxfVersion::AC1032).unwrap(),
            ("a".to_string(), 1)
        );
        parse(&[], DxfVersion::AC1032).unwrap_err();
        parse(&[0xFF, 0xFF, 0, 0], DxfVersion::AC1032).unwrap_err();
        parse(&[3, 0, b'a', b'b', b'c'], DxfVersion::AC1018).unwrap_err();
        parse(&[0, 0, 2, 0], DxfVersion::AC1032).unwrap_err();
    }
}

/// AC1021 file header offset (data pages start after this)
const AC21_FILE_HEADER_SIZE: u64 = 0x480;

fn ac21_page_layout(
    compressed_size: u64,
    correction_factor: u64,
    block_size: usize,
) -> Result<(usize, usize, usize), DxfError> {
    let aligned = compressed_size.wrapping_add(7) & 0xFFFF_FFF8;
    let total_size = aligned.wrapping_mul(correction_factor) as usize;
    if total_size == 0 || total_size > 100_000_000 {
        return Err(DxfError::InvalidFormat(format!(
            "Invalid page buffer size: {} (compressed={}, factor={}, aligned={})",
            total_size, compressed_size, correction_factor, aligned
        )));
    }
    let factor = total_size.div_ceil(block_size);
    Ok((total_size, factor, factor * 255))
}

enum Ac21EncodedPage<'a> {
    Padded(&'a [u8]),
    OnDisk(&'a [u8]),
}

enum SectionCoverage<'a> {
    Prefix(&'a mut [bool]),
    Whole {
        required: usize,
        supplied: &'a mut Vec<bool>,
    },
    /// Hold each listed page to the section's entry, as part of what makes a
    /// page fail. That tells which bytes the file supplied without a list of
    /// them.
    Pages,
}

impl SectionCoverage<'_> {
    fn is_tracked(&self) -> bool {
        match self {
            Self::Prefix(supplied) => !supplied.is_empty(),
            Self::Whole { .. } | Self::Pages => true,
        }
    }

    /// Whether what the file states of the section is held against its bytes:
    /// for AuxHeader, whose save counts and mark nothing else in a drawing
    /// confirms. What contradicts itself there does not count as supplied.
    fn is_strict(&self, section_name: &str) -> bool {
        self.is_tracked() && section_name == names::AUX_HEADER
    }

    // Allocate whole-section tracking only after the same checks and budget
    // charge that authorize allocation of the section itself.
    fn prepare(&mut self) -> Result<&mut [bool], DxfError> {
        match self {
            Self::Prefix(supplied) => Ok(supplied),
            Self::Whole { required, supplied } => {
                supplied.try_reserve_exact(*required).map_err(|error| {
                    DxfError::Custom(format!("failed to allocate section provenance: {error}"))
                })?;
                supplied.resize(*required, false);
                Ok(supplied)
            }
            Self::Pages => Ok(&mut []),
        }
    }
}

/// The parts of a file, one entry for each of its own list, taken before the
/// reader gives an entry a name or drops it.
#[derive(Default)]
struct ListedParts {
    entries: Vec<ListedPart>,
    /// Where each entry of a head before AC1018 says that its part begins. The
    /// maps of the later formats give none.
    places: Vec<i32>,
    /// Why the list may hold more than `entries`.
    cut: Option<String>,
}

struct ListedPart {
    id: DwgPartId,
    /// The length the entry states for the part.
    length: u64,
    /// The count of pages the entry states; none in the formats before AC1018.
    page_count: u64,
}

/// Most locators that the head of a file before AC1018 is taken to hold. Its
/// count is not trusted; a part's number is one byte.
const MAX_LOCATORS: i32 = 256;

/// Most locators of such a head that the reader takes a section from.
const READ_LOCATORS: usize = 6;

/// The sections that the reader takes something from, in the order in which a
/// read as stored checks them. Those come last whose bytes the check keeps for
/// the reading, and with them what they are charged: for each of the others,
/// also the preview, which the reading does not charge, the check has what the
/// file's maps left of the caller's limit.
const READ_SECTIONS: [&str; 13] = [
    names::TEMPLATE,
    names::FILE_DEP_LIST,
    names::SUMMARY_INFO,
    names::AUX_HEADER,
    names::OBJ_FREE_SPACE,
    names::XREF_MANIFEST,
    names::PREVIEW,
    names::SECURITY,
    names::CLASSES,
    names::HEADER,
    names::HANDLES,
    names::ACDB_OBJECTS,
    names::ACDS_PROTOTYPE,
];

/// Most parts that an error names; it counts the others.
const MAX_NAMED_PARTS: usize = 20;

/// The code of the diagnostic for a part that a save does not give back.
const NOT_WRITTEN_BACK: &str = "part-not-written-back";

/// What a read says of a part that a save does not give back.
fn not_written_back(part: &DwgUnwrittenPart) -> ReadDiagnostic {
    let message = format!("{part} is not written back");
    let mut diagnostic = ReadDiagnostic::new(NOT_WRITTEN_BACK, ReadStage::Section, message);
    diagnostic.section = Some(part.id.to_string());
    diagnostic
}

/// Put `diagnostic` at `place`, as if it had been told there in the first
/// place: beyond the limit the last ones give way, not this one.
fn tell_at(diagnostics: &mut Vec<ReadDiagnostic>, place: usize, diagnostic: ReadDiagnostic) {
    const ROOM: usize = crate::io::read::MAX_READ_DIAGNOSTICS - 1;
    diagnostics.insert(place.min(diagnostics.len()), diagnostic);
    if diagnostics.len() > ROOM {
        let last = diagnostics.swap_remove(ROOM);
        diagnostics.truncate(ROOM);
        push_read_diagnostic(diagnostics, last);
    }
}

/// The error of a read as stored: what was found, and that the read ends.
fn stored_form_error(cause: impl std::fmt::Display) -> DxfError {
    DxfError::Parse(format!("the drawing cannot be read as it is stored: {cause}"))
}

// Mark the portion of a requested prefix actually supplied by a page.
fn mark_supplied(coverage: &mut [bool], offset: usize, len: usize) {
    if offset < coverage.len() {
        let end = offset + len.min(coverage.len() - offset);
        coverage[offset..end].fill(true);
    }
}

fn read_supplied_page<R: Read>(stream: &mut R, bytes: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < bytes.len() {
        match stream.read(&mut bytes[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// Deinterleave only data bytes that exist, stopping at the first hole in the
/// compressed stream, and give their count. Reed-Solomon parity is not data.
fn deinterleave_supplied(bytes: &[u8], data: &mut [u8], factor: usize, block_size: usize) -> usize {
    let mut filled = 0;
    for (lane, chunk) in data.chunks_mut(block_size).enumerate() {
        let mut count = 0;
        for (dst, src) in chunk.iter_mut().zip(bytes.iter().skip(lane).step_by(factor)) {
            *dst = *src;
            count += 1;
        }
        filled += count;
        if count < chunk.len() {
            break;
        }
    }
    filled
}

/// The checksum and the CRC that the section map states for an AC1021 page. A
/// zero states none.
struct Ac21PageSums {
    checksum: u64,
    crc: u64,
}

impl Ac21PageSums {
    /// Whether the CRC is that of the page as packed, in the length stated for
    /// it.
    fn match_packed(&self, bytes: &[u8], size: u64) -> bool {
        self.crc == dwg_ac21_mirrored_crc64(0, size as u32, bytes)
    }

    /// Whether the checksum is that of the page as unpacked, with zeros for
    /// what is missing.
    fn match_unpacked(&self, bytes: &[u8]) -> bool {
        self.checksum == 0 || self.checksum == u64::from(dwg_ac21_page_checksum(0, bytes))
    }
}

fn decode_ac21_page(
    encoded: Ac21EncodedPage<'_>,
    total_size: usize,
    factor: usize,
    block_size: usize,
    compressed_size: u64,
    uncompressed_size: u64,
    decryption_key: Option<&[u8]>,
) -> Result<(Vec<u8>, usize), DxfError> {
    let mut compressed_data = try_zeroed_vec(total_size, "AC21 compressed page data")?;
    let supplied = match encoded {
        Ac21EncodedPage::Padded(bytes) => {
            reed_solomon_decode(bytes, &mut compressed_data, factor, block_size);
            None
        }
        Ac21EncodedPage::OnDisk(bytes) => {
            let limit = (compressed_size as usize).min(compressed_data.len());
            Some(deinterleave_supplied(bytes, &mut compressed_data[..limit], factor, block_size))
        }
    };
    if let Some(key) = decryption_key {
        let mut rc4 = crate::io::dwg::security::Rc4::new(key);
        let decrypt_len = (compressed_size as usize).min(compressed_data.len());
        rc4.apply(&mut compressed_data[..decrypt_len]);
    }
    let output_size = uncompressed_size as usize;
    if compressed_size == uncompressed_size {
        compressed_data.truncate(output_size);
        let len = supplied.unwrap_or(compressed_data.len());
        return Ok((compressed_data, len));
    }

    // Leave room for the last literal group to be reordered at its full
    // width before truncating to the declared size.
    let mut decompressed_data =
        try_zeroed_vec(output_size + 64, "AC21 decompressed page data")?;
    if let Some(supplied) = supplied {
        let len = decompress_ac21_supplied(&compressed_data[..supplied], &mut decompressed_data);
        decompressed_data.truncate(output_size);
        return Ok((decompressed_data, len.min(output_size)));
    }

    let mut padded_source = try_zeroed_vec(compressed_data.len() + 64, "AC21 padded page data")?;
    padded_source[..compressed_data.len()].copy_from_slice(&compressed_data);
    decompress_ac21(
        &padded_source,
        0,
        compressed_size as u32,
        &mut decompressed_data,
    );
    decompressed_data.truncate(output_size);
    let len = decompressed_data.len();
    Ok((decompressed_data, len))
}

/// Results from reading a DWG file header.
///
/// Contains version info, section layout, and all extracted CRC values.
#[derive(Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DwgFileHeaderInfo {
    /// DWG version string (e.g., "AC1021")
    pub version_string: String,
    /// Parsed DWG version enum
    pub version: DwgVersion,
    /// ACAD maintenance version
    pub acad_maintenance_version: u8,
    /// The long word at 0x3C, which states the file's maintenance version once
    /// more. `None` in the formats before AC1018, whose head has no such word.
    pub maintenance_word: Option<u32>,
    /// Preview image address
    pub preview_address: i32,
    /// DWG internal version byte
    pub dwg_version: u8,
    /// Application release version
    pub app_release_version: u8,
    /// Drawing code page
    pub code_page: u16,
    /// Security type
    pub security_type: i32,
    /// Summary info address
    pub summary_info_addr: i32,
    /// VBA project address
    pub vba_project_addr: i32,

    // ── AC1021-specific data ──
    /// AC1021 compressed metadata (contains CRC-64 and section layout)
    pub ac21_metadata: Option<Dwg21CompressedMetadata>,
    /// Raw Reed-Solomon decoded values from file header
    pub ac21_header_crc: Option<i64>,
    /// Unknown key from AC1021 header
    pub ac21_unknown_key: Option<i64>,
    /// CRC of compressed data in AC1021 header
    pub ac21_compressed_data_crc: Option<i64>,
    /// Page records: page_id → (offset, size)
    pub page_records: HashMap<i32, (i64, i64)>,
    /// Section descriptors from the section map
    pub section_descriptors: Vec<DwgSectionInfo>,

    // ── AC15-specific data ──
    /// Section locator records for AC15 format: name → (file_offset, size)
    pub section_locators: HashMap<String, (i64, i64)>,
    /// Base file offset of AcDb:AcDbObjects section (AC15 only).
    /// Handle offsets in AC15 are absolute; subtract this to get buffer-relative.
    pub objects_base_offset: i64,
    /// Whether this file uses AC18 format (R2004/R2010/R2013/R2018).
    /// Determines which decompression path to use in `get_section_buffer`.
    pub is_ac18_format: bool,
}

/// Information about a DWG section (from the section map).
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DwgSectionInfo {
    /// Section name (e.g., "AcDb:Header")
    pub name: String,
    /// Compressed size
    pub compressed_size: u64,
    /// Decompressed size
    pub decompressed_size: u64,
    /// Encryption flag
    pub encrypted: u64,
    /// Hash code
    pub hash_code: u64,
    /// Encoding type (4 = Reed-Solomon + LZ77)
    pub encoding: u64,
    /// Number of pages
    pub page_count: u64,
    /// Per-page CRC values and metadata
    pub pages: Vec<DwgPageCrcInfo>,
}

/// CRC information for a single page within a section.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DwgPageCrcInfo {
    /// Page number
    pub page_number: i64,
    /// Page offset within section
    pub offset: u64,
    /// Page size
    pub size: i64,
    /// Decompressed size
    pub decompressed_size: u64,
    /// Compressed size
    pub compressed_size: u64,
    /// Checksum value
    pub checksum: u64,
    /// **CRC value for this page**
    pub crc: u64,
}

/// Options controlling how DWG files are read.
///
/// When `failsafe` is enabled the reader will attempt to recover as
/// much data as possible from damaged or partially-corrupt files
/// instead of returning an error.  Specific behaviours:
///
/// * File-header parsing errors are caught and an empty/partial
///   result is returned rather than propagating the error.
/// * Missing pages in a section are skipped instead of aborting.
/// * Skipped records and sections are reported through the
///   [`CadDocument::notifications`](crate::document::CadDocument::notifications) collection.
///
/// MLeader annotation contexts, associative geometry dependencies, and edge
/// action parameters with unsupported payload layouts are preserved as raw DWG
/// objects with diagnostics even in strict mode, if their framing and common
/// object metadata are valid. Same-version DWG saves retain those records.
///
/// MESH entities are stored up to [`crate::MeshFaceBudget::from_system`] unless
/// [`Self::max_mesh_faces`] or [`Self::max_mesh_face_indices`] is set.
/// `Some(usize::MAX)` removes that cap. The object record still bounds the
/// face list, and a mesh that exceeds the budget is truncated with a
/// `mesh-face-budget` diagnostic.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Default)]
pub struct DwgReadOptions {
    /// When `true`, recover as much data as possible from corrupt files.
    pub failsafe: bool,
    /// Faces retained from one MESH entity.
    ///
    /// `None` uses the system budget. `Some(usize::MAX)` stores every face
    /// that fits in the object record.
    #[cfg_attr(feature = "serde", serde(default))]
    pub max_mesh_faces: Option<usize>,
    /// Face-corner indices retained from one MESH entity.
    ///
    /// `None` uses the system budget. `Some(usize::MAX)` stores every index
    /// that fits in the object record.
    #[cfg_attr(feature = "serde", serde(default))]
    pub max_mesh_face_indices: Option<usize>,
    /// Upper bound on the decompressed bytes one read may allocate for
    /// sections and system pages (page map, section map).
    ///
    /// Each section's declared output size is charged against this budget
    /// before its buffer is allocated, so a file whose pages add up to
    /// gigabytes fails with a `DxfError` instead of exhausting memory. The
    /// budget is shared by every section in one read and is reset when a read
    /// starts. `None` keeps the previous per-section behaviour.
    #[cfg_attr(feature = "serde", serde(default))]
    pub max_decompressed_bytes: Option<usize>,
    /// Upper bound on the decompressed size of one section, and on the sum
    /// of its pages.
    ///
    /// `None` uses the default of 1 GiB. A large drawing can exceed it: a
    /// 424 MB AC1032 file with 10,000 proxy entities carries an
    /// `AcDb:AcDbObjects` section of about 1.25 GB. Raise it to read such
    /// files; [`Self::max_decompressed_bytes`] still caps the whole read.
    #[cfg_attr(feature = "serde", serde(default))]
    pub max_section_bytes: Option<usize>,
    /// Optional password for decrypting password-protected DWG files.
    #[cfg_attr(feature = "serde", serde(default))]
    pub password: Option<String>,
    /// When `true`, attaching an AcDs modeler blob does not parse it to derive
    /// the entity's `point_of_reference`; that parse is most of the attach
    /// cost on a drawing with many solids.
    ///
    /// The default (`false`) derives the point at load time, as before. When
    /// set, a solid, region or body whose file stored no wireframe anchor keeps
    /// `point_of_reference` at the origin and is flagged
    /// (`AcisData::reference_point_deferred`); `reference_point()` on the
    /// entity derives the point on request, and moving or transforming the
    /// entity derives it first. A DWG written back from such a document omits
    /// the derived anchor that an eager read would have written (the
    /// wireframe point of a pre-R2013 save, and the inline cache a point
    /// forces). The DXF reader always derives eagerly.
    #[cfg_attr(feature = "serde", serde(default))]
    pub defer_solid_reference_point: bool,
    /// When `true`, entities are read without the verbatim bytes a DWG save
    /// copies for an unedited entity: `EntityCommon::raw_record`, and the raw
    /// EED of every XDATA block that decoded into a record. That saves memory
    /// for read-only use. The model is the same; a DWG written from the
    /// document re-encodes those entities and their XDATA records instead of
    /// copying the source bytes. Objects keep their raw data.
    ///
    /// The default (`false`) keeps the bytes, so an unedited entity is saved
    /// byte for byte.
    #[cfg_attr(feature = "serde", serde(default))]
    pub skip_roundtrip_data: bool,
    /// When `true`, the decoded XDATA of non-entity objects and table records
    /// is not built: `CadDocument::object_xdata` stays empty. That saves the
    /// decode time and memory on drawings whose objects carry large EED (for
    /// example `DgnLineStyle` ACAD records), for readers that only draw or
    /// query the document and never save it.
    ///
    /// The map is also where readers find some records: an annotative block's
    /// `AcadAnnotative` and `AcDbBlockRepBTag` records in its block record,
    /// and an annotative layout's `AcadAnnoAV` record. A DWG written from the
    /// document still carries the object XDATA (the raw EED is kept), while a
    /// DXF written from it leaves the object XDATA out.
    ///
    /// The default (`false`) decodes the map, as a DXF read does.
    /// A read [as stored](DwgReader::with_stored_form) always decodes it for the save check.
    #[cfg_attr(feature = "serde", serde(default))]
    pub skip_object_xdata: bool,
}


impl DwgReadOptions {
    /// Create options with failsafe mode enabled.
    pub fn failsafe() -> Self {
        Self {
            failsafe: true,
            ..Self::default()
        }
    }

    /// Replace both MESH caps. `usize::MAX` removes a cap.
    pub fn with_mesh_limits(mut self, max_faces: usize, max_face_indices: usize) -> Self {
        self.max_mesh_faces = Some(max_faces);
        self.max_mesh_face_indices = Some(max_face_indices);
        self
    }

    /// Store every MESH face that fits in its object record.
    pub fn with_unlimited_mesh(self) -> Self {
        self.with_mesh_limits(usize::MAX, usize::MAX)
    }

    /// Limit the total decompressed bytes one read may allocate.
    ///
    /// `usize::MAX` effectively removes the limit while still using the
    /// fallible allocation path.
    pub fn with_max_decompressed_bytes(mut self, max_bytes: usize) -> Self {
        self.max_decompressed_bytes = Some(max_bytes);
        self
    }

    /// Limit the decompressed size of one section (see
    /// [`Self::max_section_bytes`]).
    pub fn with_max_section_bytes(mut self, max_bytes: usize) -> Self {
        self.max_section_bytes = Some(max_bytes);
        self
    }

    /// The largest decompressed section size this read accepts.
    pub(crate) fn section_size_limit(&self) -> usize {
        self.max_section_bytes.unwrap_or(MAX_SECTION_SIZE)
    }

    /// Set a password for decrypting password-protected DWG files.
    pub fn with_password(mut self, password: impl Into<String>) -> Self {
        self.password = Some(password.into());
        self
    }

    /// Skip deriving the reference point of AcDs-backed solids at load time
    /// (see [`Self::defer_solid_reference_point`]).
    pub fn with_deferred_solid_reference_point(mut self) -> Self {
        self.defer_solid_reference_point = true;
        self
    }

    /// Read without the bytes kept for a byte-exact re-save
    /// (see [`Self::skip_roundtrip_data`]).
    ///
    /// A block of extended data that had room in the file only as it was
    /// stored, its text in another code page than the drawing's, has none when
    /// it is written anew: a save then refuses the drawing and names the record.
    pub fn without_roundtrip_data(mut self) -> Self {
        self.skip_roundtrip_data = true;
        self
    }

    /// Read without decoding the object XDATA map
    /// (see [`Self::skip_object_xdata`]).
    pub fn without_object_xdata(mut self) -> Self {
        self.skip_object_xdata = true;
        self
    }

    /// Budget applied while reading MESH entities.
    pub fn mesh_budget(&self) -> crate::io::dwg::mesh_budget::MeshFaceBudget {
        crate::io::dwg::mesh_budget::MeshFaceBudget::from_system()
            .with_overrides(self.max_mesh_faces, self.max_mesh_face_indices)
    }
}

/// Name of the datastore schema whose records hold the modeler bodies.
const ACDS_MODELER_SCHEMA: &[u8] = b"AcDb3DSolid_ASM_Data";
/// Every datastore segment opens with this header: `AC D5`, the 6-byte
/// segment name, u32 segment index, u32 `is_blob01`, u32 `segsize`,
/// u32 unknown, u32 datastore version, u32 unknown, u32 `data_algn_offset`
/// and u32 `objdata_algn_offset` (both in 16-byte units from the segment
/// start), then eight `0x55` bytes.
const ACDS_SEGMENT_HEADER_LEN: usize = 48;
/// A `_data_` record whose data is stored in `blob01` pages holds this value
/// where the data size would be, followed by the page reference.
const ACDS_BLOB_REFERENCE: u32 = 0xBB10_6BB1;
/// A `blob01` page: the segment header, then `total_data_size` (u64),
/// `page_start_offset` (u64), `page_index` (u32), `page_count` (u32) and
/// `page_data_size` (u64); the page's data follows.
const BLOB01_FRAME_LEN: usize = 80;

fn le_u32(buf: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(buf.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn le_u64(buf: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(buf.get(at..at.checked_add(8)?)?.try_into().ok()?))
}

/// The segments of an AcDs datastore, located through its segment index.
///
/// The datastore file header (`jard`) holds, as u32 fields, the segment
/// index's offset at 24, its entry count at 32, and the segment index of the
/// schema index (36) and of the data index (40). The segment index (a
/// `segidx` segment) lists, after its header, one entry per segment index:
/// u64 offset from the datastore start and u32 size. A free index is all zero.
struct AcdsSegments<'a> {
    buf: &'a [u8],
    index: Vec<(u64, u32)>,
}

impl<'a> AcdsSegments<'a> {
    fn read(buf: &'a [u8]) -> Option<Self> {
        if buf.get(..4)? != b"jard" {
            return None;
        }
        let at = le_u32(buf, 24)? as usize;
        let count = le_u32(buf, 32)? as usize;
        let table = at.checked_add(ACDS_SEGMENT_HEADER_LEN)?;
        if count > buf.len().saturating_sub(table) / 12 || buf.get(at + 2..at + 8)? != b"segidx" {
            return None;
        }
        let index = (0..count)
            .map(|entry| {
                let p = table + 12 * entry;
                Some((le_u64(buf, p)?, le_u32(buf, p + 8)?))
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self { buf, index })
    }

    /// Segment `id` (its header included), when the index locates a segment
    /// of that name and index there.
    fn segment(&self, id: u32, name: &[u8; 6]) -> Option<&'a [u8]> {
        let &(offset, size) = self.index.get(id as usize)?;
        let start = usize::try_from(offset).ok()?;
        let segment = self.buf.get(start..start.checked_add(size as usize)?)?;
        (segment.get(..2)? == [0xAC, 0xD5]
            && segment.get(2..8)? == name
            && le_u32(segment, 8)? == id)
            .then_some(segment)
    }

    /// The index of schema `name` in the schema index (`schidx`) segment `id`.
    /// Its schema names sit at its data alignment offset: u32 count, then the
    /// names, each NUL-terminated; the i-th name is that of schema i.
    fn schema(&self, id: u32, name: &[u8]) -> Option<u32> {
        let segment = self.segment(id, b"schidx")?;
        let mut at = (le_u32(segment, 32)? as usize).checked_mul(16)?;
        let count = le_u32(segment, at)?;
        at += 4;
        for schema in 0..count {
            let text = segment.get(at..)?;
            let len = text.iter().position(|&byte| byte == 0)?;
            if &text[..len] == name {
                return Some(schema);
            }
            at += len + 1;
        }
        None
    }
}

/// Each modeler body stored in an AcDs datastore, with the handle of the
/// entity that owns it, read through the datastore's own indexes.
///
/// The data index (`datidx`) holds u32 entry count, u32 unknown, then per
/// record u32 segment index, u32 entry offset and u32 schema index; a
/// segment index of 0 is a free record. Only records of the modeler schema
/// are read. A record's entry in its `_data_` segment, at the entry offset
/// after the segment header, is u32 entry size (20), u32 unknown, u64 owner
/// handle and u32 data offset. Its data, at the data offset from the
/// segment's object-data alignment offset, is a u32 size and that many bytes
/// of SAB, or a blob reference ([`acds_blob_pages`]). A record that does not
/// read this way is left out, so its entity keeps no body.
fn acds_modeler_bodies(buf: &[u8]) -> Vec<(u64, Vec<u8>)> {
    let Some(segments) = AcdsSegments::read(buf) else {
        return Vec::new();
    };
    let schema = le_u32(buf, 36).and_then(|id| segments.schema(id, ACDS_MODELER_SCHEMA));
    let data_index = le_u32(buf, 40).and_then(|id| segments.segment(id, b"datidx"));
    let (Some(schema), Some(data_index)) = (schema, data_index) else {
        return Vec::new();
    };
    let count = le_u32(data_index, ACDS_SEGMENT_HEADER_LEN).unwrap_or(0) as usize;
    let entries = ACDS_SEGMENT_HEADER_LEN + 8;
    if count > data_index.len().saturating_sub(entries) / 12 {
        return Vec::new();
    }
    (0..count)
        .filter_map(|record| {
            let p = entries + 12 * record;
            let (segment, entry) = (le_u32(data_index, p)?, le_u32(data_index, p + 4)?);
            if segment == 0 || le_u32(data_index, p + 8)? != schema {
                return None;
            }
            acds_record(&segments, segment, entry as usize)
        })
        .collect()
}

/// Whether an AcDs datastore holds a record of another schema than the
/// modeler's, such as a picture, by the indexes that [`acds_modeler_bodies`]
/// goes by. A datastore whose indexes do not read counts as holding one.
pub(super) fn acds_holds_more_than_bodies(buf: &[u8]) -> bool {
    let other_record = || {
        let segments = AcdsSegments::read(buf)?;
        let modeler = segments.schema(le_u32(buf, 36)?, ACDS_MODELER_SCHEMA);
        let data_index = segments.segment(le_u32(buf, 40)?, b"datidx")?;
        // Every record that the index declares has to be in it, a free one too.
        let count = le_u32(data_index, ACDS_SEGMENT_HEADER_LEN)? as usize;
        let records = data_index.get(ACDS_SEGMENT_HEADER_LEN + 8..)?.get(..count.checked_mul(12)?)?;
        let is_other = |record: &[u8]| le_u32(record, 0) != Some(0) && le_u32(record, 8) != modeler;
        Some(records.chunks(12).any(is_other))
    };
    !buf.is_empty() && other_record().unwrap_or(true)
}

/// The owner handle and body of the `_data_` record entry `entry` of segment
/// `segment` (see [`acds_modeler_bodies`]).
fn acds_record(segments: &AcdsSegments<'_>, segment: u32, entry: usize) -> Option<(u64, Vec<u8>)> {
    let data = segments.segment(segment, b"_data_")?;
    let at = ACDS_SEGMENT_HEADER_LEN.checked_add(entry)?;
    if le_u32(data, at)? != 20 {
        return None;
    }
    let handle = le_u64(data, at + 8)?;
    let value = (le_u32(data, 36)? as usize)
        .checked_mul(16)?
        .checked_add(le_u32(data, at + 16)? as usize)?;
    let size = le_u32(data, value)?;
    let body = if size == ACDS_BLOB_REFERENCE {
        acds_blob_pages(segments, data.get(value..)?)?
    } else {
        let start = value + 4;
        data.get(start..start.checked_add(size as usize)?)?.to_vec()
    };
    Some((handle, body))
}

/// The data a `_data_` record keeps in `blob01` pages, from its blob
/// reference: u32 marker, u64 total data size, u32 page count, u32 size of
/// the reference after the marker (`32 + 8 * page_count`), u32 page size,
/// u32 last page size, two u32 unknown, then per page, in order, u32 segment
/// index and u32 size. Every page must be a `blob01` segment whose frame
/// agrees: the same total and page count, its own start offset, index and
/// size. The sizes add up to the total.
fn acds_blob_pages(segments: &AcdsSegments<'_>, reference: &[u8]) -> Option<Vec<u8>> {
    let total = le_u64(reference, 4)?;
    let count = le_u32(reference, 12)? as usize;
    if count == 0 || le_u32(reference, 16)? as usize != 32 + 8 * count {
        return None;
    }
    if total > segments.buf.len() as u64 {
        return None;
    }
    let mut body = Vec::with_capacity(total as usize);
    for index in 0..count {
        let id = le_u32(reference, 36 + 8 * index)?;
        let size = le_u32(reference, 40 + 8 * index)? as usize;
        let page = segments.segment(id, b"blob01")?;
        let agrees = le_u32(page, 12) == Some(1)
            && le_u64(page, 48) == Some(total)
            && le_u64(page, 56) == Some(body.len() as u64)
            && le_u32(page, 64) == Some(index as u32)
            && le_u32(page, 68) == Some(count as u32)
            && le_u64(page, 72) == Some(size as u64);
        if !agrees {
            return None;
        }
        body.extend_from_slice(page.get(BLOB01_FRAME_LEN..BLOB01_FRAME_LEN.checked_add(size)?)?);
    }
    (body.len() as u64 == total).then_some(body)
}

/// Fill an `AcisData` from a SAB blob and mark it binary v2.
fn acds_fill(acis: &mut crate::entities::solid3d::AcisData, blob: Vec<u8>) {
    acis.sab_data = blob;
    acis.sat_data = String::new();
    acis.is_binary = true;
    acis.version = crate::entities::solid3d::AcisVersion::Version2;
}

/// Attach the AcDs modeler bodies (from [`acds_modeler_bodies`]) to their
/// owning modeler entities, each body to the entity its record names.
/// Returns the number attached.
fn attach_acds_record_blobs(
    document: &mut crate::document::CadDocument,
    record_blobs: Vec<(u64, Vec<u8>)>,
    defer: bool,
) -> usize {
    // Finding a body's reference point parses the whole SAB,
    // and the blobs are independent: do that for all of them in parallel,
    // then hand the results to the document in record order.
    let prepared = map_ordered(record_blobs, |(h, blob)| {
        let mut acis = crate::entities::solid3d::AcisData::default();
        acds_fill(&mut acis, blob);
        // Deferred, the point is derived on request instead, so the SAB is
        // not parsed here.
        let centre = if defer {
            None
        } else {
            acis.geometry_centre().or_else(|| acis.placement_origin())
        };
        (h, acis, centre)
    });
    let mut attached = 0usize;
    for (h, acis, centre) in prepared {
        if let Some(entity) = document.get_entity_mut(crate::Handle::new(h)) {
            if acds_apply_prepared(entity, acis, centre, defer) {
                attached += 1;
            }
        }
    }
    attached
}

/// Apply a body already filled into `acis`, with its reference point already
/// found, so the expensive part can run off the document. A modeler entity
/// without a stored anchor takes the body's reference point, or with `defer`
/// is flagged to derive it on request. Returns false for other entities.
fn acds_apply_prepared(
    entity: &mut crate::entities::EntityType,
    acis: crate::entities::solid3d::AcisData,
    centre: Option<crate::types::Vector3>,
    defer: bool,
) -> bool {
    use crate::entities::EntityType;
    let (data, point) = match entity {
        EntityType::Solid3D(s) => (&mut s.acis_data, Some(&mut s.point_of_reference)),
        EntityType::Region(r) => (&mut r.acis_data, Some(&mut r.point_of_reference)),
        EntityType::Body(b) => (&mut b.acis_data, Some(&mut b.point_of_reference)),
        EntityType::Surface(s) => (&mut s.acis_data, None),
        _ => return false,
    };
    data.sab_data = acis.sab_data;
    data.sat_data = acis.sat_data;
    data.is_binary = acis.is_binary;
    data.version = acis.version;
    if let Some(point) = point {
        if *point == crate::types::Vector3::ZERO {
            if defer {
                data.reference_point_deferred = true;
            } else if let Some(centre) = centre {
                *point = centre;
            }
        }
    }
    true
}

/// Decode a section name from a fixed 64-byte, null-terminated field.
///
/// The name ends at the first null byte. Some writers leave non-zero garbage
/// in the bytes *after* the terminator instead of zero-padding the field, so
/// trimming trailing nulls is not enough — it would keep the embedded null and
/// the junk that follows (e.g. `"AcDb:Handles\0t…"`), and the name would then
/// fail to match when looking the section up.
fn section_name_from_field(name_buf: &[u8; 64]) -> String {
    let end = name_buf
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(name_buf.len());
    String::from_utf8_lossy(&name_buf[..end]).into_owned()
}

/// DWG file reader with CRC-64 extraction support.
///
/// Reads DWG binary files and provides access to all internal
/// integrity checksums including the AC1021 Header CRC-64.
/// Read one `T16` string (2-byte character-count prefix). R2007+ stores the
/// characters as UTF-16LE; earlier versions as one byte per character.
fn read_t16(
    cur: &mut &[u8],
    utf16: bool,
    encoding: crate::io::dxf::code_page::LegacyEncoding,
) -> String {
    if cur.len() < 2 {
        *cur = &[];
        return String::new();
    }
    let count = u16::from_le_bytes([cur[0], cur[1]]) as usize;
    *cur = &cur[2..];
    if utf16 {
        let bytes = count.saturating_mul(2).min(cur.len());
        let units: Vec<u16> = cur[..bytes]
            .as_chunks::<2>().0.iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        *cur = &cur[bytes..];
        String::from_utf16_lossy(&units)
            .trim_end_matches('\0')
            .to_string()
    } else {
        // Pre-R2007 strings are in the drawing code page
        let bytes = count.min(cur.len());
        let (s, _) = encoding.decode_without_bom_handling(&cur[..bytes]);
        *cur = &cur[bytes..];
        crate::io::dxf::code_page::decode_legacy_escapes_in(s.trim_end_matches('\0'), encoding)
    }
}

/// The extended data of each FIELD onto `Field::xdata`. The blocks stay beside
/// it: the writer holds the values against them.
fn decode_field_xdata(document: &mut crate::document::CadDocument) {
    let wide = document.version >= crate::types::DxfVersion::AC1021;
    #[expect(clippy::iter_over_hash_type, reason = "each field gets its own data")]
    for (h, blocks) in &document.eed_by_handle {
        let Some(crate::objects::ObjectType::Field(field)) = document.objects.get_mut(h) else {
            continue;
        };
        for (app, bytes) in blocks {
            let name = document
                .app_ids
                .iter()
                .find(|a| a.handle.value() == *app)
                .map(|a| a.name.clone());
            let values = crate::io::dwg::eed_codec::decode_values(bytes, wide, |handle| {
                document
                    .layers
                    .iter()
                    .find(|layer| layer.handle.value() == handle)
                    .map(|layer| layer.name.clone())
            });
            if let (Some(name), Some(values)) = (name, values) {
                let mut record = crate::xdata::ExtendedDataRecord::new(name);
                record.values = values;
                field.xdata.add_record(record);
            }
        }
    }
}

/// The units of each block record from its extended data, before R2007. The
/// blocks stay beside them: the writer holds the units against the stored ones.
fn decode_block_units_xdata(document: &mut crate::document::CadDocument) {
    if document.version >= crate::types::DxfVersion::AC1021 {
        return;
    }
    // A drawing read as it is stored can have it registered twice.
    let acad_apps = super::standing_eed::registrations(document, "ACAD");
    for record in document.block_records.iter_mut() {
        if record.units != 0 {
            continue;
        }
        let Some(blocks) = document.eed_by_handle.get(&record.handle) else {
            continue;
        };
        // The first block that holds them.
        let units = blocks.iter().filter(|(app, _)| acad_apps.contains(app)).find_map(|(_, bytes)| {
            let values = crate::io::dwg::eed_codec::decode_values(bytes, false, |_| None)?;
            crate::tables::block_record::design_center_units(&values)
        });
        if let Some(units) = units {
            record.units = units;
        }
    }
}

/// Parse the decompressed `AcDb:SummaryInfo` section (R2004+): eight fixed
fn parse_summary_info(
    buf: &[u8],
    utf16: bool,
    encoding: crate::io::dxf::code_page::LegacyEncoding,
) -> (crate::document::SummaryInfo, [u8; 24]) {
    let mut cur: &[u8] = buf;
    let mut si = crate::document::SummaryInfo {
        title: read_t16(&mut cur, utf16, encoding),
        subject: read_t16(&mut cur, utf16, encoding),
        author: read_t16(&mut cur, utf16, encoding),
        keywords: read_t16(&mut cur, utf16, encoding),
        comments: read_t16(&mut cur, utf16, encoding),
        last_saved_by: read_t16(&mut cur, utf16, encoding),
        revision_number: read_t16(&mut cur, utf16, encoding),
        hyperlink_base: read_t16(&mut cur, utf16, encoding),
        custom_properties: Vec::new(),
    };
    // TDINDWG, TDCREATE, TDUPDATE — each a TIMERLL (2×u32 = 8 bytes).
    let times = if let Some((times, rest)) = cur.split_first_chunk::<24>() {
        cur = rest;
        *times
    } else {
        [0; 24]
    };
    if cur.len() >= 2 {
        let n = u16::from_le_bytes([cur[0], cur[1]]) as usize;
        cur = &cur[2..];
        for _ in 0..n.min(256) {
            let tag = read_t16(&mut cur, utf16, encoding);
            let val = read_t16(&mut cur, utf16, encoding);
            if tag.is_empty() && val.is_empty() {
                break;
            }
            si.custom_properties.push((tag, val));
        }
    }
    (si, times)
}

pub struct DwgReader<R: Read + Seek> {
    stream: R,
    /// Options controlling read behaviour.
    pub options: DwgReadOptions,
    /// Notifications collected during reading
    pub notifications: NotificationCollection,
    /// Source path, when opened from a file — copied onto the document so the
    /// `Filename` / `FilePath` fields can resolve.
    source_path: Option<String>,
    /// Optional monotonic read progress callback. The value is in 0..=1000 so
    /// callers can map DWG parsing into a larger file-open pipeline without
    /// coupling this crate to a UI or an async runtime.
    progress: Option<std::sync::Arc<dyn Fn(u16) + Send + Sync>>,
    legacy_font_resolver: Option<std::sync::Arc<crate::io::dwg::r12::ImportFontResolver>>,
    r12_code_page: Option<String>,
    /// Section-level diagnostics collected by `get_section_buffer`.
    ///
    /// Section extraction is also a public API, so it cannot take the
    /// read_with_stats diagnostic accumulator as an argument. Keep these
    /// diagnostics on the reader and drain them when assembling ReadStats.
    pending_diagnostics: Vec<ReadDiagnostic>,
    /// Whether either checked map failed in the current file header, or in
    /// the formats before AC1018 the head, which lists the sections there, or
    /// whether that one's checksum was not compared.
    /// This gates section provenance, not ordinary extraction or diagnostics.
    map_checksum_failed: bool,
    /// The rows of an AC1021 page map, place and size, by the number that the
    /// map gives: whole, and below zero for a gap. `page_records` has them by
    /// its low 32 bits, without the sign.
    numbered_pages: HashMap<i64, (i64, i64)>,
    /// See [`Self::with_stored_form`].
    stored_form: bool,
    /// The parts that the current file lists.
    listed_parts: ListedParts,
    /// Sections that a read as stored has checked and not taken yet, so that
    /// the large ones are read once.
    checked_sections: HashMap<&'static str, Vec<u8>>,
    /// The first refusal of `max_decompressed_bytes` in the current read.
    budget_refusal: Option<String>,
    /// Decompressed bytes already charged against DwgReadOptions::max_decompressed_bytes in
    /// the current read.
    decompressed_bytes_used: usize,
    /// State of a [`Self::read_sharded`] call between shards.
    shard: Option<ShardState>,
    /// Derived decryption key for password-protected drawings.
    pub decryption_key: Option<Vec<u8>>,
}

impl DwgReader<File> {
    /// Open a DWG file from a filesystem path.
    pub fn from_file<P: AsRef<Path>>(path: P) -> Result<Self, DxfError> {
        Self::from_file_with_options(path, DwgReadOptions::default())
    }

    /// Open a DWG file from a filesystem path with custom options.
    pub fn from_file_with_options<P: AsRef<Path>>(
        path: P,
        options: DwgReadOptions,
    ) -> Result<Self, DxfError> {
        let path = path.as_ref();
        let file = File::open(path)?;
        Ok(Self {
            stream: file,
            options,
            notifications: NotificationCollection::new(),
            source_path: Some(path.to_string_lossy().into_owned()),
            progress: None,
            legacy_font_resolver: None,
            r12_code_page: None,
            pending_diagnostics: Vec::new(),
            map_checksum_failed: false,
            numbered_pages: HashMap::new(),
            stored_form: false,
            listed_parts: ListedParts::default(),
            checked_sections: HashMap::new(),
            budget_refusal: None,
            decompressed_bytes_used: 0,
            shard: None,
            decryption_key: None,
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl DwgReader<Cursor<memmap2::Mmap>> {
    /// Open through a read-only memory map. Section seeks then become pointer
    /// moves and the OS can page/readahead the file without repeated syscalls.
    pub fn from_mmap<P: AsRef<Path>>(path: P) -> Result<Self, DxfError> {
        let path = path.as_ref();
        let file = File::open(path)?;
        // SAFETY: read-only map owns its file-backed virtual-memory mapping;
        // this reader never mutates the file while the mapping is alive.
        let map = unsafe { memmap2::MmapOptions::new().map(&file)? };
        Ok(Self {
            stream: Cursor::new(map),
            options: DwgReadOptions::default(),
            notifications: NotificationCollection::new(),
            source_path: Some(path.to_string_lossy().into_owned()),
            progress: None,
            legacy_font_resolver: None,
            r12_code_page: None,
            pending_diagnostics: Vec::new(),
            map_checksum_failed: false,
            numbered_pages: HashMap::new(),
            stored_form: false,
            listed_parts: ListedParts::default(),
            checked_sections: HashMap::new(),
            budget_refusal: None,
            decompressed_bytes_used: 0,
            shard: None,
            decryption_key: None,
        })
    }
}

impl<R: Read + Seek> DwgReader<R> {
    /// Override the code page used to decode AC1009 strings.
    ///
    /// By default, the file's declared code page is honored. Some legacy
    /// importers use an application encoding instead. This explicit override
    /// applies to header strings, tables, and entities, while preserving the
    /// declared `document.header.code_page`. Later DWG versions are unaffected.
    /// No system locale or application configuration is queried by the reader.
    pub fn with_r12_code_page(mut self, code_page: impl Into<String>) -> Result<Self, DxfError> {
        let code_page = code_page.into();
        if crate::io::dxf::code_page::try_encoding_from_code_page(&code_page).is_none() {
            return Err(DxfError::InvalidFormat(format!(
                "Unsupported AC1009 code page override: {code_page}"
            )));
        }
        self.r12_code_page = Some(code_page);
        Ok(self)
    }

    /// Resolve legacy font files to canonical identities during R12 import.
    ///
    /// Missing R12 object handles are synthesized in import order. Loading a
    /// text font consumes a transient identity once per resolved font; aliases
    /// and unavailable fonts substituted with the same fallback share that
    /// identity. Supply the writer's font resolution when matching identities
    /// across a native reader and another application's writer.
    ///
    /// The callback receives the stored font filename and returns a stable key
    /// for the resolved font, including any fallback. No font files are read by
    /// acadrust. Without this callback, stored font names identify distinct fonts.
    /// Existing entity handles are preserved in either mode.
    pub fn with_legacy_font_resolver<F>(mut self, resolver: F) -> Self
    where
        F: Fn(&str) -> String + Send + Sync + 'static,
    {
        self.legacy_font_resolver = Some(std::sync::Arc::new(resolver));
        self
    }

    /// Create a reader from any seekable stream.
    pub fn from_stream(stream: R) -> Self {
        Self {
            stream,
            options: DwgReadOptions::default(),
            notifications: NotificationCollection::new(),
            source_path: None,
            progress: None,
            legacy_font_resolver: None,
            r12_code_page: None,
            pending_diagnostics: Vec::new(),
            map_checksum_failed: false,
            numbered_pages: HashMap::new(),
            stored_form: false,
            listed_parts: ListedParts::default(),
            checked_sections: HashMap::new(),
            budget_refusal: None,
            decompressed_bytes_used: 0,
            shard: None,
            decryption_key: None,
        }
    }

    /// Create a reader from any seekable stream with custom options.
    pub fn from_stream_with_options(stream: R, options: DwgReadOptions) -> Self {
        Self {
            stream,
            options,
            notifications: NotificationCollection::new(),
            source_path: None,
            progress: None,
            legacy_font_resolver: None,
            r12_code_page: None,
            pending_diagnostics: Vec::new(),
            map_checksum_failed: false,
            numbered_pages: HashMap::new(),
            stored_form: false,
            listed_parts: ListedParts::default(),
            checked_sections: HashMap::new(),
            budget_refusal: None,
            decompressed_bytes_used: 0,
            shard: None,
            decryption_key: None,
        }
    }

    /// Read the drawing as it is stored, for a caller that writes it back.
    ///
    /// The ordinary read rebuilds things: it puts the copies that an older
    /// format stores of an annotative object together into one object, turns
    /// hatches of release 14 into hatches, merges the lines of a multiline
    /// attribute, restores styles from their round-trip records, and makes
    /// records and links that the file lacks. A drawing read this way has none
    /// of that. The reader adds no object, takes none out and gives none
    /// another handle or kind; a record that it does not decode is kept with
    /// its bytes. Values may still be set right, as in the ordinary read.
    ///
    /// The read ends with an error, and no document, where the file cannot be
    /// read so: in the failsafe mode and for [`Self::recover`]; for a format
    /// before AC1012; where the file does not supply a part whole that the
    /// reader takes something from, or the budget of
    /// [`DwgReadOptions::max_decompressed_bytes`] leaves no room to see that;
    /// where the classes, the header, the object index or the objects do not
    /// decode; where the document has no place for a record; where a save would
    /// write another record in the place of one, leave one out or add one;
    /// before AC1018, where a save would write a solid, a region, a body, a
    /// surface, a step of a solid's history or a body that an associative
    /// action takes with other own data than the file has; and
    /// where the file has a part that a save cannot give back (see
    /// [`CadDocument::dwg_unwritten_parts`](crate::CadDocument::dwg_unwritten_parts)),
    /// but for `AcDb:AuxHeader` from R2000 on: where the file supplies that
    /// part and the reader cannot keep it, the read goes on, and the document
    /// names it in that list. A macro project, `AcDb:VBAProject`, ends the read
    /// also where the ordinary read has nothing to tell of it. Stop on every
    /// error: the text of one is for a reader's eyes, and says nothing that a
    /// program can go by.
    ///
    /// The own data of a record are those beside what every record has, such
    /// as layer, colour and extended data, and beside its references. A
    /// drawing that is refused for them can be read in the ordinary way to
    /// look at it. This check does not stand in an ordinary read: a save after
    /// one is not held by it and can write the record with other own data. The
    /// records that this library itself keeps beside a surface or a loft's
    /// step, under names that begin with `CADCODEC_`, are not asked. A save
    /// makes them anew from what the reading took from them and from the
    /// surface or the step, and leaves out what else they hold.
    ///
    /// [`CadDocument::is_read_as_stored`](crate::CadDocument::is_read_as_stored)
    /// tells such a document. A save as DWG in the format it was read in holds
    /// back seven preparations for the records that the file held and that
    /// nobody changed: it does not drop the dictionaries kept for the lines of
    /// a multiline attribute, does not fold the round-trip records of visual
    /// and table styles into the styles, adds no viewport to a layout that was
    /// never opened and no version mark to a multileader style, leaves a plain
    /// dictionary of plot style names plain, does not take out a sun of a
    /// format before R2007, and makes no second record of the curves of a
    /// lofted surface that held them in its own record alone, which goes for
    /// a surface that was changed too. What else was added or changed
    /// since is prepared as in any save. This is no promise of equal bytes:
    /// records are encoded anew, and what the writer leaves out of every save,
    /// such as spatial and layer indexes, is left out here too.
    ///
    /// To see what a save would write, the read ends with preparing one and
    /// encoding every record once. It so takes longer than the ordinary one,
    /// and holds the encoded records beside the drawing for that time, which no
    /// limit bounds. A caller who sets
    /// [`DwgReadOptions::max_decompressed_bytes`] has to allow for each part
    /// once, for the small parts that are written back as they were read a
    /// second time, for eight bytes for each page that the file lists, and for
    /// the size of the preview beside what the file's maps took.
    ///
    /// A read in shards or with a visitor rebuilds nothing either, but gives no
    /// whole drawing, and its documents do not say so.
    ///
    /// ```rust,no_run
    /// use acadrust::{DwgReader, DwgWriter};
    ///
    /// # fn main() -> acadrust::Result<()> {
    /// let document = DwgReader::from_file("plan.dwg")?.with_stored_form().read()?;
    /// assert!(document.is_read_as_stored());
    /// DwgWriter::write_to_file("copy.dwg", &document)?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn with_stored_form(mut self) -> Self {
        self.stored_form = true;
        self
    }

    /// Receive monotonic parsing progress in the inclusive range 0..=1000.
    ///
    /// The callback may run from Rayon worker threads while object records are
    /// decoded, so it must be thread-safe and should only perform cheap atomic
    /// updates.
    /// Set a password for decrypting password-protected DWG files.
    pub fn with_password(mut self, password: impl Into<String>) -> Self {
        self.options.password = Some(password.into());
        self
    }

    pub fn set_progress_callback(&mut self, progress: std::sync::Arc<dyn Fn(u16) + Send + Sync>) {
        self.progress = Some(progress);
    }

    #[inline]
    fn report_progress(&self, value: u16) {
        if let Some(progress) = &self.progress {
            progress(value.min(1000));
        }
    }

    /// Ensure the decryption key is derived and verified if the file is password-protected.
    pub fn ensure_decryption_key(&mut self, info: &DwgFileHeaderInfo) -> Result<(), DxfError> {
        if self.decryption_key.is_some() {
            return Ok(());
        }
        if !info
            .section_descriptors
            .iter()
            .any(|s| s.name == "AcDb:Security")
        {
            return Ok(());
        }
        let sec_data = self.get_section_buffer("AcDb:Security", info)?;
        let sec_info = crate::io::dwg::security::DwgSecurityInfo::parse(&sec_data)?;
        let Some(pwd) = &self.options.password else {
            return Err(DxfError::Decryption(
                "Drawing is password protected; please provide a password".to_string(),
            ));
        };
        let key = sec_info.derive_key(pwd)?;
        self.decryption_key = Some(key);
        Ok(())
    }

    /// Read the DWG file and reconstruct a `CadDocument`.
    ///
    /// This is the main entry point for reading a DWG file into a usable
    /// document. It orchestrates:
    /// 1. File header parsing
    /// 2. Section buffer extraction (Classes, Header, Handles, Objects)
    /// 3. Classes, header variables, and handle map parsing
    /// 4. Object dispatch and entity/object mapping via `DwgDocumentBuilder`
    ///
    /// In failsafe mode, file-header errors are caught and a partial
    /// document is returned instead of propagating the error.
    pub fn read(&mut self) -> Result<crate::document::CadDocument, DxfError> {
        self.read_with_stats().map(|outcome| outcome.document)
    }

    /// Tell the caller that a page's stored checksum does not match the
    /// bytes read: the data was damaged after it was written.
    fn check_page_checksum(
        &mut self,
        section: &str,
        source_offset: Option<u64>,
        stored: u32,
        computed: u32,
    ) {
        if stored == computed {
            return;
        }
        let message = format!(
            "{section}: page checksum mismatch at offset {:#X} (stored {stored:#010X}, computed {computed:#010X})",
            source_offset.unwrap_or(0)
        );
        self.notifications
            .notify(NotificationType::Warning, message.clone());
        self.report_section_diagnostic("checksum-mismatch", section, source_offset, message);
    }

    fn report_section_diagnostic(
        &mut self,
        code: &str,
        section: &str,
        source_offset: Option<u64>,
        message: impl Into<String>,
    ) {
        let mut diagnostic = ReadDiagnostic::new(code, ReadStage::Section, message);
        diagnostic.section = Some(section.to_owned());
        diagnostic.source_offset = source_offset;
        diagnostic.source_offset_basis = Some("file-byte".to_owned());
        push_read_diagnostic(&mut self.pending_diagnostics, diagnostic);
    }

    /// Charge decompressed bytes against the per-read budget before allocating them.
    fn charge_decompressed_bytes(
        &mut self,
        bytes: usize,
        what: impl std::fmt::Display,
    ) -> Result<(), DxfError> {
        let Some(limit) = self.options.max_decompressed_bytes else {
            return Ok(());
        };
        let used = self.decompressed_bytes_used;
        let remaining = limit.saturating_sub(used);
        if bytes > remaining {
            let message = format!(
                "{what} needs {bytes} decompressed bytes but only {remaining} of the {limit}-byte budget remains; raise or remove DwgReadOptions.max_decompressed_bytes"
            );
            self.budget_refusal.get_or_insert_with(|| message.clone());
            return Err(DxfError::InvalidFormat(message));
        }
        self.decompressed_bytes_used = used + bytes;
        Ok(())
    }

    /// Recover as much usable drawing data as possible and apply conservative
    /// document repairs. Recovery always enables failsafe parsing.
    ///
    /// Where two records of a damaged file share a handle, a repair gives an
    /// object another. If the library keeps that object only as the bytes of its
    /// record, which state the old handle, a save in the format of the file
    /// returns an error that names it until it is taken out of the document.
    pub fn recover(&mut self) -> Result<crate::io::recover::RecoverOutcome, DxfError> {
        self.options.failsafe = true;
        crate::io::recover::RecoverOutcome::from_read_outcome(self.read_with_stats()?)
    }

    /// Like [`read`], but each pass-2 entity is offered to `visit` before it
    /// is stored on the document. Return `None` to keep it out of
    /// `CadDocument::entities` (the visitor may consume the value).
    pub fn read_visiting<F>(
        &mut self,
        mut visit: F,
    ) -> Result<crate::document::CadDocument, DxfError>
    where
        F: FnMut(
            &crate::document::CadDocument,
            crate::entities::EntityType,
        ) -> Option<crate::entities::EntityType>,
    {
        self.read_with_optional_visitor(Some(&mut visit))
            .map(|outcome| outcome.document)
    }

    /// Read the file and return the document with source/decode statistics.
    pub fn read_with_stats(
        &mut self,
    ) -> Result<crate::io::read::ReadOutcome, DxfError> {
        self.read_with_optional_visitor(
            None::<
                &mut dyn FnMut(
                    &crate::document::CadDocument,
                    crate::entities::EntityType,
                ) -> Option<crate::entities::EntityType>,
            >,
        )
    }

    /// Read the file in shards of at most `max_entities` model-space entity
    /// records each, passing each shard's document to `each` before the next
    /// shard is decoded, so only one shard's entities are held at a time.
    ///
    /// Every shard is a complete document with the header, classes, tables,
    /// block records and non-entity objects of the whole file. Model-space
    /// entities are divided between the shards in the order of the model
    /// space entity list, and each stays in the same shard as its child
    /// records (attributes, vertices, faces and sequence end); a shard holds
    /// more than `max_entities` records only when one entity's children
    /// exceed the limit. Block contents and paper-space entities are read
    /// with the first shard, except the per-scale copies of a decomposed
    /// annotative object, which are read with its INSERT so the object is
    /// rebuilt in that shard.
    ///
    /// The handle map and the decompressed object section are read once and
    /// shared by every shard. A drawing whose model space fits in one shard,
    /// and a drawing older than R2004, is read as one shard, as
    /// [`Self::read_with_stats`] reads it. With [`Self::with_stored_form`] that
    /// read can still refuse a drawing that this one gives: only the read of
    /// the whole drawing sees what a save would write.
    ///
    /// Returns the number of shards read. An error from `each` stops the read
    /// and is returned.
    ///
    /// ```rust,no_run
    /// use acadrust::DwgReader;
    ///
    /// # fn main() -> acadrust::Result<()> {
    /// let mut reader = DwgReader::from_file("large.dwg")?;
    /// let mut entities = 0;
    /// let shards = reader.read_sharded(10_000, |shard| {
    ///     entities += shard.document.model_space_entities().count();
    ///     Ok(())
    /// })?;
    /// println!("{entities} model-space entities in {shards} shards");
    /// # Ok(())
    /// # }
    /// ```
    pub fn read_sharded<F>(
        &mut self,
        max_entities: usize,
        mut each: F,
    ) -> Result<usize, DxfError>
    where
        F: FnMut(crate::io::read::ReadOutcome) -> Result<(), DxfError>,
    {
        self.shard = Some(ShardState::new(max_entities));
        let mut shards = 0;
        let result = loop {
            if let Err(error) = self.read_with_stats().and_then(&mut each) {
                break Err(error);
            }
            shards += 1;
            match self.shard.as_mut() {
                Some(shard) if shard.index + 1 < shard.count() => shard.index += 1,
                _ => break Ok(shards),
            }
        };
        self.shard = None;
        result
    }

    /// Like [`Self::read_sharded`], but decodes up to `decoders` shards at
    /// once, each on its own reader over a clone of the stream, and hands
    /// them to `each` in file order on the calling thread. At most `decoders`
    /// decoded shards are held at a time besides the one being handed on.
    ///
    /// The first shard, which plans the others, is read on its own. With the
    /// `parallel` feature on a native target the later shards are decoded on
    /// the current Rayon pool; otherwise they are decoded one after another.
    /// A `decoders` of 0 or 1 is [`Self::read_sharded`]. The progress
    /// callback, if any, reports the first shard only.
    pub fn read_sharded_parallel<F>(
        &mut self,
        max_entities: usize,
        decoders: usize,
        mut each: F,
    ) -> Result<usize, DxfError>
    where
        R: Clone + Send,
        F: FnMut(crate::io::read::ReadOutcome) -> Result<(), DxfError>,
    {
        if decoders <= 1 {
            return self.read_sharded(max_entities, each);
        }
        self.shard = Some(ShardState::new(max_entities));
        let first = self.read_with_stats();
        let shard = self.shard.take();
        each(first?)?;
        let Some(mut shard) = shard else {
            return Ok(1);
        };
        let count = shard.count().max(1);
        let mut next = 1;
        while next < count {
            let window: Vec<Self> = (next..count.min(next + decoders))
                .map(|index| self.fork(shard.fork(index)))
                .collect();
            next += window.len();
            for outcome in map_ordered(window, |mut reader| reader.read_with_stats()) {
                each(outcome?)?;
            }
        }
        Ok(count)
    }

    /// A reader over a clone of the stream, with this reader's options, that
    /// decodes one shard.
    fn fork(&self, shard: ShardState) -> Self
    where
        R: Clone,
    {
        Self {
            stream: self.stream.clone(),
            options: self.options.clone(),
            notifications: NotificationCollection::new(),
            source_path: self.source_path.clone(),
            progress: None,
            legacy_font_resolver: self.legacy_font_resolver.clone(),
            r12_code_page: self.r12_code_page.clone(),
            pending_diagnostics: Vec::new(),
            map_checksum_failed: false,
            numbered_pages: HashMap::new(),
            stored_form: self.stored_form,
            listed_parts: ListedParts::default(),
            checked_sections: HashMap::new(),
            budget_refusal: None,
            decompressed_bytes_used: 0,
            shard: Some(shard),
            decryption_key: self.decryption_key.clone(),
        }
    }

    #[expect(clippy::type_complexity, reason = "an optional borrowed entity-visitor closure; an alias for the `dyn FnMut` would need a lifetime parameter to keep the borrow's object lifetime and would hide the closure's signature")]
    fn read_with_optional_visitor(
        &mut self,
        visit: Option<
            &mut dyn FnMut(
                &crate::document::CadDocument,
                crate::entities::EntityType,
            ) -> Option<crate::entities::EntityType>,
        >,
    ) -> Result<crate::io::read::ReadOutcome, DxfError> {
        // A decoder bug must reach the caller as `DxfError`, including when
        // failsafe is on. Record-level failures are handled inside the builder.
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.read_drawing(visit))) {
            Ok(result) => result.map(|mut outcome| {
                current_style_names(&mut outcome.document);
                current_ucs_names(&mut outcome.document);
                outcome.document.keep_as_read();
                outcome
            }),
            Err(payload) => Err(DxfError::Parse(format!(
                "DWG reader failed: {}",
                crate::io::dwg::unwind_message(payload.as_ref())
            ))),
        }
    }

    #[expect(clippy::type_complexity, reason = "an optional borrowed entity-visitor closure; an alias for the `dyn FnMut` would need a lifetime parameter to keep the borrow's object lifetime and would hide the closure's signature")]
    fn read_drawing(
        &mut self,
        visit: Option<
            &mut dyn FnMut(
                &crate::document::CadDocument,
                crate::entities::EntityType,
            ) -> Option<crate::entities::EntityType>,
        >,
    ) -> Result<crate::io::read::ReadOutcome, DxfError> {
        let failsafe = self.options.failsafe;
        let perf = std::env::var_os("PERF").is_some();
        let total_started = web_time::Instant::now();
        let mut diagnostics = Vec::new();
        self.decompressed_bytes_used = 0;
        self.budget_refusal = None;
        self.checked_sections.clear();
        self.report_progress(0);
        let stored = self.stored_form;
        // Shards and what a visitor lets through are parts of a drawing.
        let whole_drawing = visit.is_none() && self.shard.is_none();
        if stored && failsafe {
            return Err(stored_form_error("the failsafe mode, which recover() uses, does not offer it"));
        }

        // AC1009/R12 predates the section-map/object-stream model used by the
        // normal DWG reader. Dispatch it to the byte-aligned pre-R13 codec
        // before attempting the R13+ file-header parser. AC1006/R10 shares
        // that layout and is read into an R11/R12 document.
        self.stream.seek(SeekFrom::Start(0))?;
        let mut magic = [0u8; 6];
        self.stream.read_exact(&mut magic)?;
        self.stream.seek(SeekFrom::Start(0))?;
        if magic == *b"AC1009" || magic == *b"AD1009" || magic == *b"AC1006" {
            if stored {
                return Err(stored_form_error(format_args!(
                    "the format {} is not offered",
                    String::from_utf8_lossy(&magic)
                )));
            }
            let mut bytes = Vec::new();
            self.stream.read_to_end(&mut bytes)?;
            let mut recovery = crate::io::dwg::r12::TableRecovery::default();
            let read = crate::io::dwg::r12::read_document(
                &bytes,
                self.legacy_font_resolver.as_deref(),
                self.r12_code_page.as_deref(),
            )
            .or_else(|error| {
                if !failsafe {
                    return Err(error);
                }
                // Whatever else is wrong fails again; report the first error.
                crate::io::dwg::r12::recover_document(
                    &bytes,
                    self.legacy_font_resolver.as_deref(),
                    self.r12_code_page.as_deref(),
                    &mut recovery,
                )
                .map_err(|_still_unreadable| error)
            });
            let mut document = match read {
                Ok(document) => document,
                Err(error) if failsafe => {
                    report_read_error(
                        &mut self.notifications,
                        &mut diagnostics,
                        "legacy-read-failed",
                        ReadStage::RecordStream,
                        None,
                        format!("Failsafe: legacy AC1009 read failed: {}", error),
                    );
                    let mut document = crate::document::CadDocument::default();
                    document
                        .notifications
                        .extend(std::mem::take(&mut self.notifications));
                    let stats = crate::io::read::ReadStats::from_document(
                        &document,
                        SourceFormat::Dwg,
                        1,
                        0,
                        0,
                        1,
                        // The AC1009 read failed as a whole: nothing of
                        // its record stream reached the document.
                        false,
                        true,
                        false,
                        diagnostics,
                    );
                    return Ok(crate::io::read::ReadOutcome::new(document, stats));
                }
                Err(error) => return Err(error),
            };
            if let Some(visit) = visit {
                let handles: Vec<_> = document
                    .entities()
                    .map(|entity| entity.common().handle)
                    .collect();
                // Dropped entities are taken off the block records in one
                // pass afterwards: a visitor may drop most of the drawing.
                let mut dropped = std::collections::HashSet::new();
                for handle in handles {
                    let Some(entity) = document.get_entity(handle).cloned() else {
                        continue;
                    };
                    let owner = entity.common().owner_handle;
                    match visit(&document, entity) {
                        Some(entity)
                            if entity.common().handle == handle
                                && entity.common().owner_handle == owner =>
                        {
                            document.replace_loaded_entity(handle, std::sync::Arc::new(entity));
                        }
                        Some(entity) => {
                            document.remove_entity(handle);
                            document.push_entity(entity);
                        }
                        None => {
                            document.remove_entity_arc(handle);
                            dropped.insert(handle);
                        }
                    }
                }
                for record in document.block_records.iter_mut() {
                    record
                        .entity_handles
                        .retain(|handle| !dropped.contains(handle));
                }
            }
            self.report_progress(1000);
            crate::document::sync_dimension_arrow_header(&mut document);
            let recovered = !recovery.unmarked.is_empty() || recovery.appid_rows.is_some();
            for table in &recovery.unmarked {
                report_read_error(
                    &mut self.notifications,
                    &mut diagnostics,
                    "legacy-table-sentinels-missing",
                    ReadStage::RecordStream,
                    Some(table),
                    format!(
                        "Failsafe: AC1009 {table} table has no sentinels; \
                         its rows were checked by their own CRCs"
                    ),
                );
            }
            let lost_rows = recovery.appid_rows.map_or(0, |(rows, reason)| {
                report_read_error(
                    &mut self.notifications,
                    &mut diagnostics,
                    "legacy-table-rows-skipped",
                    ReadStage::RecordStream,
                    Some("APPID"),
                    format!("Failsafe: AC1009 APPID rows could not be read: {reason}"),
                );
                rows
            });
            document
                .notifications
                .extend(std::mem::take(&mut self.notifications));
            let entities = document.entities().count();
            let stats = crate::io::read::ReadStats::from_document(
                &document,
                SourceFormat::Dwg,
                1,
                entities + lost_rows,
                entities,
                lost_rows,
                true,
                recovered,
                true,
                diagnostics,
            );
            return Ok(crate::io::read::ReadOutcome::new(document, stats));
        }

        // 1. Read the DWG file header and section map
        let stage_started = web_time::Instant::now();
        let mut info = match self.read_file_header() {
            Ok(info) => info,
            Err(e) if failsafe => {
                report_read_error(
                    &mut self.notifications,
                    &mut diagnostics,
                    "file-header-read-failed",
                    ReadStage::FileHeader,
                    None,
                    format!(
                        "Failsafe: file header read failed, returning partial document: {}",
                        e
                    ),
                );
                let mut doc = crate::document::CadDocument::default();
                doc.notifications
                    .extend(std::mem::take(&mut self.notifications));
                let stats = crate::io::read::ReadStats::from_document(
                    &doc,
                    SourceFormat::Dwg,
                    0,
                    0,
                    0,
                    0,
                    false,
                    true,
                    false,
                    diagnostics,
                );
                return Ok(crate::io::read::ReadOutcome::new(doc, stats));
            }
            Err(e) => return Err(e),
        };
        if perf {
            diagnostic!(
                "[perf] dwg-read header={:.1}ms sections={} pages={}",
                stage_started.elapsed().as_secs_f64() * 1000.0,
                info.section_descriptors.len(),
                info.page_records.len(),
            );
        }
        if info
            .section_descriptors
            .iter()
            .any(|s| s.name == "AcDb:Security")
        {
            if let Err(e) = self.ensure_decryption_key(&info) {
                if !self.options.failsafe {
                    return Err(e);
                }
                report_read_error(
                    &mut self.notifications,
                    &mut diagnostics,
                    "decryption-failed",
                    ReadStage::FileHeader,
                    Some("AcDb:Security"),
                    format!("Failed to decrypt drawing: {}", e),
                );
            }
        }

        let dxf_version = crate::types::DxfVersion::parse(&info.version_string)
            .unwrap_or(crate::types::DxfVersion::Unknown);
        // One place on the way of every read, before anything is handed out.
        let (mut unwritten_parts, mut before_aux_header) = self.unwritten_parts(&info, dxf_version);
        // What a save does with the macro project is told once it is read.
        let macro_project = unwritten_parts
            .iter()
            .position(|part| matches!(&part.id, DwgPartId::Name(name) if name == names::VBA_PROJECT))
            .filter(|_| Self::find_section(&info, names::VBA_PROJECT).is_some());
        let told_from = diagnostics.len();
        for (index, part) in unwritten_parts.iter().enumerate() {
            if part.kind == DwgUnwrittenKind::CannotBeGivenBack && Some(index) != macro_project {
                push_read_diagnostic(&mut diagnostics, not_written_back(part));
            }
        }
        let file_dep_list_mark = Self::find_section(&info, names::FILE_DEP_LIST)
            .map_or(0, |section| section.encrypted);
        // The section map marks this section 2 ("unknown") where other
        // sections hold 0; without a password its pages are plain.
        if self.decryption_key.is_none() {
            for s in &mut info.section_descriptors {
                if s.name == names::FILE_DEP_LIST && s.encrypted == 2 {
                    s.encrypted = 0;
                }
            }
        }
        if stored {
            self.refuse_unwritten_parts(&unwritten_parts)?;
            // The first of several shards has checked the file for all.
            if self.shard.as_ref().is_none_or(|shard| shard.objects.is_none()) {
                self.check_supplied_sections(&info, dxf_version)?;
            }
        }
        self.report_progress(20);
        let mut document = crate::document::CadDocument::with_version(dxf_version);
        document.maintenance_version = info.acad_maintenance_version;
        document.dwg_source_maintenance_word = info.maintenance_word;
        document.dwg_source_version = Some(dxf_version);
        // Drop only the fresh document's optional defaults, before importing
        // any source registrations (which may be unused or own dictionaries).
        document.remove_default_writer_apps();

        // 2. Read Classes (AcDb:Classes)
        let mut mark_before_classes = true;
        match self.get_paged_section_buffer("AcDb:Classes", &info) {
            Ok(classes_buf) => {
                match crate::io::dwg::dwg_stream_readers::classes_reader::read_classes_and_mark(
                    &classes_buf,
                    dxf_version,
                    info.acad_maintenance_version,
                    crate::io::dxf::code_page::encoding_from_dwg_code_page(info.code_page),
                ) {
                    Ok((classes, mark)) => {
                        document.classes = classes;
                        mark_before_classes = mark;
                    }
                    Err(e) if stored => {
                        return Err(stored_form_error(format_args!("AcDb:Classes does not decode: {e}")))
                    }
                    Err(e) => report_read_error(
                        &mut self.notifications,
                        &mut diagnostics,
                        "classes-decode-failed",
                        ReadStage::Classes,
                        Some("AcDb:Classes"),
                        format!("Failed to read classes: {}", e),
                    ),
                }
            }
            Err(e) if stored => {
                return Err(stored_form_error(format_args!("AcDb:Classes is not supplied: {e}")))
            }
            Err(e) => report_read_error(
                &mut self.notifications,
                &mut diagnostics,
                "classes-extract-failed",
                ReadStage::Classes,
                Some("AcDb:Classes"),
                format!("Failed to extract classes section: {}", e),
            ),
        }
        self.report_progress(30);

        // 3. Read Header Variables (AcDb:Header)
        // What the AuxHeader and ObjFreeSpace sections are held against. A
        // header whose own page fails its checksum is still decoded, with a
        // warning. AuxHeader is then kept as read, but for a date or a next
        // free handle that the writer stores another value of, and for the
        // place of the properties' record in AC1015. ObjFreeSpace is made
        // anew, since its number would move by the difference.
        let mut header_as_read = None;
        let mut header_unnamed = None;
        match self.get_paged_section_buffer("AcDb:Header", &info) {
            Ok(header_buf) => {
                match crate::io::dwg::dwg_stream_readers::header_reader::read_header_with_stored_values(
                    &header_buf,
                    dxf_version,
                    info.acad_maintenance_version,
                    crate::io::dxf::code_page::encoding_from_dwg_code_page(info.code_page),
                ) {
                    Ok((header_vars, stored, mut unnamed)) => {
                        unnamed.before_classes = mark_before_classes;
                        header_as_read = Some(stored);
                        header_unnamed = Some(unnamed);
                        document.header = header_vars;
                    }
                    Err(e) if stored => {
                        return Err(stored_form_error(format_args!("AcDb:Header does not decode: {e}")))
                    }
                    Err(e) if !failsafe => return Err(e),
                    Err(e) => report_read_error(
                        &mut self.notifications,
                        &mut diagnostics,
                        "header-decode-failed",
                        ReadStage::Header,
                        Some("AcDb:Header"),
                        format!("Failed to read header: {}", e),
                    ),
                }
            }
            Err(e) if stored => {
                return Err(stored_form_error(format_args!("AcDb:Header is not supplied: {e}")))
            }
            Err(e) => report_read_error(
                &mut self.notifications,
                &mut diagnostics,
                "header-extract-failed",
                ReadStage::Header,
                Some("AcDb:Header"),
                format!("Failed to extract header section: {}", e),
            ),
        }
        if self.stored_form {
            document.count_handles_from_header();
        }
        document.header.code_page =
            crate::io::dxf::code_page::dwg_code_page_name(info.code_page).to_string();
        if !crate::io::dxf::code_page::dwg_code_page_is_known(info.code_page) {
            self.notifications.notify(
                NotificationType::Warning,
                format!(
                    "Unknown DWG code page index {}; falling back to ANSI_1252 for text",
                    info.code_page
                ),
            );
        }

        // MEASUREMENT is stored in the optional Template section, independently
        // of insertion units. Older files may omit the section entirely.
        // One without a page is all zeros, which is what a document says that
        // has none.
        if let Ok(template_buf) = self.get_paged_section_buffer("AcDb:Template", &info) {
            let encoding = crate::io::dxf::code_page::encoding_from_dwg_code_page(info.code_page);
            match parse_template(&template_buf, dxf_version, encoding) {
                Ok((description, measurement)) => {
                    document.header.template_description = description;
                    document.header.measurement = measurement;
                }
                Err(error) if failsafe => report_read_error(
                    &mut self.notifications,
                    &mut diagnostics,
                    "template-decode-failed",
                    ReadStage::Header,
                    Some("AcDb:Template"),
                    error.to_string(),
                ),
                Err(error) if stored => {
                    return Err(stored_form_error(format_args!("AcDb:Template does not decode: {error}")))
                }
                Err(error) => return Err(error),
            }
        }
        if info
            .section_descriptors
            .iter()
            .any(|s| s.name == "AcDb:FileDepList")
        {
            let dependencies =
                self.get_section_buffer("AcDb:FileDepList", &info)
                    .and_then(|bytes| {
                        super::file_dependencies::read(
                            &bytes,
                            dxf_version,
                            crate::io::dxf::code_page::encoding_from_dwg_code_page(info.code_page),
                        )
                    });
            match dependencies {
                Ok(files) => document.file_dependencies = files,
                Err(error) if failsafe => report_read_error(
                    &mut self.notifications,
                    &mut diagnostics,
                    "file-dependencies-decode-failed",
                    ReadStage::Header,
                    Some("AcDb:FileDepList"),
                    error.to_string(),
                ),
                Err(error) if stored => {
                    return Err(stored_form_error(format_args!("AcDb:FileDepList does not decode: {error}")))
                }
                Err(error) => return Err(error),
            }
        }
        self.report_progress(40);

        // 4. Read Handle Map (AcDb:Handles). The later shards of a sharded
        //    read reuse the handles and object section the first one read.
        let resumed = self.shard.as_mut().and_then(ShardState::resume);
        let later_shard = resumed.is_some();
        let mut handles_section_read = later_shard;
        let (cached_objects, handle_count, handle_map) = match resumed {
            Some((objects, handle_count, handle_map)) => (Some(objects), handle_count, handle_map),
            None => {
                let handle_map = match self.get_paged_section_buffer("AcDb:Handles", &info) {
                    Ok(handle_buf) => {
                        handles_section_read = true;
                        match crate::io::dwg::dwg_stream_readers::handle_reader::read_checked_handle_map(
                            &handle_buf,
                        ) {
                            Ok((mut hm, whole)) => {
                                if stored
                                    && (!whole || count_framed_pairs(&handle_buf) != Some(hm.len()))
                                {
                                    return Err(stored_form_error(format_args!(
                                        "the object index AcDb:Handles is not whole; {} objects are left in it",
                                        hm.len()
                                    )));
                                }
                                if !whole {
                                    report_read_error(
                                        &mut self.notifications,
                                        &mut diagnostics,
                                        "handles-damaged",
                                        ReadStage::Handles,
                                        Some("AcDb:Handles"),
                                        format!(
                                            "The object map is damaged; {} objects are left in it",
                                            hm.len()
                                        ),
                                    );
                                }
                                // AC15: Handle offsets are absolute file positions.
                                // Convert to buffer-relative by subtracting the objects
                                // section base offset.
                                if info.objects_base_offset != 0 {
                                    let base = info.objects_base_offset;
                                    #[expect(clippy::iter_over_hash_type, reason = "each value is changed on its own")]
                                    for offset in hm.values_mut() {
                                        *offset -= base;
                                    }
                                }
                                hm
                            }
                            Err(e) if stored => {
                                return Err(stored_form_error(format_args!(
                                    "the object index AcDb:Handles does not decode: {e}"
                                )))
                            }
                            Err(e) => {
                                report_read_error(
                                    &mut self.notifications,
                                    &mut diagnostics,
                                    "handles-decode-failed",
                                    ReadStage::Handles,
                                    Some("AcDb:Handles"),
                                    format!("Failed to read handles: {}", e),
                                );
                                Default::default()
                            }
                        }
                    }
                    Err(e) if stored => {
                        return Err(stored_form_error(format_args!(
                            "the object index AcDb:Handles is not supplied: {e}"
                        )))
                    }
                    Err(e) => {
                        report_read_error(
                            &mut self.notifications,
                            &mut diagnostics,
                            "handles-extract-failed",
                            ReadStage::Handles,
                            Some("AcDb:Handles"),
                            format!("Failed to extract handles section: {}", e),
                        );
                        Default::default()
                    }
                };
                (None, handle_map.len(), handle_map)
            }
        };
        self.report_progress(50);
        // Where the first object record lies in the file. ObjFreeSpace holds
        // it in the formats before AC1015.
        let first_record = if dxf_version < crate::types::DxfVersion::AC1015 {
            handle_map.values().min().map(|&offset| offset + info.objects_base_offset)
        } else {
            None
        };

        // 5. Read Objects (AcDb:AcDbObjects) and build document
        let mut objects_section_read = false;
        let mut record_stream_read = false;
        let mut decoded_source_records = 0usize;
        let mut skipped_source_records = 0usize;
        let mut consumed_source_records = 0usize;
        let mut stored_records = Vec::new();
        let mut ignored_source_records = 0usize;
        let objects_started = web_time::Instant::now();
        if !handle_map.is_empty() {
            let objects_buf = match cached_objects {
                Some(objects) => Ok(objects),
                None => self
                    .get_paged_section_buffer("AcDb:AcDbObjects", &info)
                    .map(std::sync::Arc::new),
            };
            match objects_buf {
                Ok(objects_buf) => {
                    objects_section_read = true;
                    match crate::io::dwg::dwg_stream_readers::object_reader::DwgObjectReader::with_handle_map(
                    std::sync::Arc::clone(&objects_buf),
                    dxf_version,
                    handle_map,
                    crate::io::dxf::code_page::encoding_from_dwg_code_page(info.code_page),
                ) {
                    Ok(mut obj_reader) => {
                        if let Some(shard) =
                            self.shard.as_mut().filter(|shard| shard.objects.is_none())
                        {
                            shard.plan_first(&mut obj_reader, objects_buf, handle_count, &document);
                        } else {
                            // The object reader holds the only other copy and
                            // frees it once every record is decoded.
                            drop(objects_buf);
                        }
                        record_stream_read = true;
                        obj_reader.set_mesh_budget(self.options.mesh_budget());
                        let mut builder = crate::io::dwg::dwg_document_builder::DwgDocumentBuilder::new(obj_reader);
                        builder.set_failsafe(failsafe);
                        builder.set_skip_roundtrip_data(self.options.skip_roundtrip_data);
                        builder.set_stored_form(stored, whole_drawing);
                        builder.set_skip_object_xdata(self.options.skip_object_xdata && !stored);
                        if let Some(progress) = &self.progress {
                            builder.set_progress_callback(std::sync::Arc::clone(progress));
                        }
                        let (build_outcome, records) =
                            builder.build_with_optional_visitor(&mut document, visit);
                        decoded_source_records = build_outcome.decoded_records;
                        skipped_source_records = build_outcome.skipped_records;
                        consumed_source_records = build_outcome.consumed_records;
                        ignored_source_records = build_outcome.ignored_records;
                        if !failsafe && skipped_source_records != 0 {
                            let cause = build_outcome.diagnostics.iter()
                                .find(|diagnostic| diagnostic.code != "auxiliary-object-preserved")
                                .map(|diagnostic| diagnostic.message.clone())
                                .unwrap_or_else(|| "Invalid DWG object records".to_string());
                            return Err(if stored {
                                stored_form_error(format_args!("AcDb:AcDbObjects does not decode: {cause}"))
                            } else {
                                DxfError::Parse(cause)
                            });
                        }
                        stored_records = records.map_err(stored_form_error)?;
                        for diagnostic in build_outcome.diagnostics {
                            push_read_diagnostic(&mut diagnostics, diagnostic);
                        }
                        self.notifications.extend(build_outcome.notifications);
                    },
                    Err(e) if stored => {
                        return Err(stored_form_error(format_args!("AcDb:AcDbObjects does not decode: {e}")))
                    }
                    Err(e) => report_read_error(
                        &mut self.notifications,
                        &mut diagnostics,
                        "objects-init-failed",
                        ReadStage::Objects,
                        Some("AcDb:AcDbObjects"),
                        format!("Failed to init object reader: {}", e),
                    ),
                    }
                }
                Err(e) if stored => {
                    return Err(stored_form_error(format_args!("AcDb:AcDbObjects is not supplied: {e}")))
                }
                Err(e) => report_read_error(
                    &mut self.notifications,
                    &mut diagnostics,
                    "objects-extract-failed",
                    ReadStage::Objects,
                    Some("AcDb:AcDbObjects"),
                    format!("Failed to extract objects section: {}", e),
                ),
            }
        }
        // From R2004 on the VBA project's bytes are in a section of their own.
        // A damaged one costs the project, never the drawing.
        if let Some(at) = macro_project {
            // Marked 2 like AcDb:FileDepList above; plain without a password.
            if self.decryption_key.is_none() {
                for s in &mut info.section_descriptors {
                    if s.name == "AcDb:VBAProject" && s.encrypted == 2 {
                        s.encrypted = 0;
                    }
                }
            }
            let is_wanted = super::vba_project::wanted(&mut document);
            // Where a record holds the project the part is read only to be
            // compared, and takes no room from the parts that are read behind.
            let mut written = if is_wanted { None } else { super::vba_project::write(&document) };
            let used = self.decompressed_bytes_used;
            let mut stored_bytes = None;
            if is_wanted || written.is_some() {
                let bytes = self
                    .get_section_buffer("AcDb:VBAProject", &info)
                    .map_err(|error| error.to_string());
                let result = match (is_wanted, &bytes) {
                    (false, _) => Ok(()),
                    (true, Ok(bytes)) => super::vba_project::read(&mut document, bytes),
                    (true, Err(message)) => Err(message.clone()),
                };
                stored_bytes = bytes.ok();
                if is_wanted {
                    written = super::vba_project::write(&document);
                } else {
                    self.decompressed_bytes_used = used;
                }
                if let Err(message) = result {
                    report_read_error(
                        &mut self.notifications,
                        &mut diagnostics,
                        "vba-project-decode-failed",
                        ReadStage::Objects,
                        Some("AcDb:VBAProject"),
                        message,
                    );
                }
            }
            let mut diagnostic = not_written_back(&unwritten_parts[at]);
            let is_same = written.is_some() && written == stored_bytes;
            if let Some(written) = written.filter(|_| !is_same) {
                let how = match stored_bytes {
                    Some(bytes) if bytes.len() == written.len() => {
                        "is written back otherwise than it was stored, with other bytes of the same length"
                    }
                    Some(_) => "is written back otherwise than it was stored, with another length",
                    None => "is written anew, and was not read to be compared with it",
                };
                diagnostic.message = format!("{} {how}", unwritten_parts[at]);
            }
            if is_same {
                unwritten_parts.remove(at);
                before_aux_header -= usize::from(at < before_aux_header);
            } else {
                let before = unwritten_parts[..at]
                    .iter()
                    .filter(|part| part.kind == DwgUnwrittenKind::CannotBeGivenBack)
                    .count();
                tell_at(&mut diagnostics, told_from + before, diagnostic);
            }
        }
        self.report_progress(930);
        if perf {
            diagnostic!(
                "[perf] dwg-read objects={:.1}ms handles={} entities={} objects={}",
                objects_started.elapsed().as_secs_f64() * 1000.0,
                handle_count,
                document.entities().count(),
                document.objects.len(),
            );
        }

        // 6. R2013+ (AC1027+): 3DSOLID / REGION / BODY ACIS geometry is not
        //    stored inline — it lives as SAB blobs in the AcDs (Autodesk Data
        //    Store) section. Extract those blobs and attach them, in document
        //    order, to the modeler-geometry entities that arrived with only a
        //    stub. Files without an AcDs section keep their inline data.
        let acds_buf = match self.get_paged_section_buffer("AcDb:AcDsPrototype_1b", &info) {
            Ok(acds_buf) => Some(acds_buf),
            Err(error) => {
                // Many drawings have no AcDs section; one that has it but
                // cannot be read loses every SAB blob.
                if Self::find_section(&info, "AcDb:AcDsPrototype_1b").is_some() {
                    self.notifications.notify(
                        NotificationType::Warning,
                        format!(
                            "AcDs: section 'AcDb:AcDsPrototype_1b' not read, modeler entities keep no SAB data: {}",
                            error
                        ),
                    );
                }
                None
            }
        };
        if let Some(acds_buf) = acds_buf {
            // Each record names the handle of the entity that owns its body;
            // a body whose record does not read is not attached.
            let attached = attach_acds_record_blobs(
                &mut document,
                acds_modeler_bodies(&acds_buf),
                self.options.defer_solid_reference_point,
            );
            let fingerprint = super::sab_fingerprint(document.entities().filter_map(|entity| {
                let acis = match entity {
                    crate::entities::EntityType::Solid3D(entity) => &entity.acis_data,
                    crate::entities::EntityType::Region(entity) => &entity.acis_data,
                    crate::entities::EntityType::Body(entity) => &entity.acis_data,
                    crate::entities::EntityType::Surface(entity) => &entity.acis_data,
                    _ => return None,
                };
                (!acis.sab_data.is_empty())
                    .then_some((entity.common().handle, acis.sab_data.as_slice()))
            }));
            document.raw_acds_data = Some(std::sync::Arc::new(acds_buf));
            document.raw_acds_fingerprint = fingerprint;
            if attached > 0 {
                self.notifications.notify(
                    NotificationType::Warning,
                    format!(
                        "AcDs: attached {} SAB blob(s) to modeler entities",
                        attached
                    ),
                );
            }
        }
        self.report_progress(970);

        // 7. Preview / thumbnail image. Stored uncompressed at the raw file
        //    offset in the header's preview seeker (all versions), wrapped in a
        //    sentinel-bracketed container. A read failure leaves the preview
        //    unset; a malformed list may still expose its first picture.
        if info.preview_address > 0 {
            let base = info.preview_address as u64;
            if self.stream.seek(SeekFrom::Start(base)).is_ok() {
                let mut head = [0u8; 20];
                if self.stream.read_exact(&mut head).is_ok() {
                    if let Some(overall) = preview::overall_size(&head) {
                        // Guard against a garbage size before allocating.
                        if overall > 0 && overall < preview::BODY_LIMIT {
                            let total = preview::container_len(overall);
                            // Best-effort: an allocation failure leaves the preview empty.
                            if let Ok(mut buf) = try_zeroed_vec(total, "DWG preview") {
                                if self.stream.seek(SeekFrom::Start(base)).is_ok()
                                    && self.stream.read_exact(&mut buf).is_ok()
                                {
                                    preview::read_preview(&mut document, buf, base);
                                }
                            }
                        }
                    }
                }
            }
        }

        // Record the source path (Filename / FilePath fields) when opened from a
        // file rather than a bare stream.
        document.source_path = self.source_path.clone();
        decode_field_xdata(&mut document);
        decode_block_units_xdata(&mut document);
        // Each rebuilding says itself whether it changed anything.
        let mut rebuildings = Vec::new();
        if !stored {
            if crate::objects::restore_visual_style_roundtrip(&mut document) {
                rebuildings.push(DwgRebuilding::VisualStyles);
            }
            if crate::objects::restore_table_style_roundtrip(&mut document) {
                rebuildings.push(DwgRebuilding::TableStyles);
            }
        }

        // Document summary information (Author/Title/Subject/… → the
        // Document-category dynamic-text fields).
        if let Ok(buf) = self.get_section_buffer("AcDb:SummaryInfo", &info) {
            let utf16 = DwgVersion::from_dxf_version(dxf_version)
                .map(|v| v.r2007_plus())
                .unwrap_or(true);
            let encoding = crate::io::dxf::code_page::encoding_from_dwg_code_page(info.code_page);
            (document.summary_info, document.dwg_summary_times) =
                parse_summary_info(&buf, utf16, encoding);
        }

        // AuxHeader is optional. Recovery padding cannot supply save metadata.
        let aux_header_loss = match self.read_aux_header_section(&info, dxf_version) {
            Ok((values, whole)) => {
                document.dwg_aux_header = values;
                match (whole, header_as_read) {
                    (Ok(bytes), Some(header)) => {
                        let source = DwgSourceAuxHeader { version: dxf_version, bytes, header };
                        document.dwg_source_aux_header = Some(std::sync::Arc::new(source));
                        None
                    }
                    (Ok(_), None) => Some(
                        "the drawing's main header, which it repeats, cannot be read; a save writes a new one with its save counts",
                    ),
                    (Err(reason), _) => Some(reason),
                }
            }
            Err(reason) => Some(reason),
        };
        let aux_header_loss = if dxf_version < crate::types::DxfVersion::AC1015 {
            Some("a second header, which this library leaves out of the formats before AC1015")
        } else {
            aux_header_loss
        };
        // Told here and not refused: a read as stored has already asked whether
        // the file supplies the section.
        if let Some(reason) = aux_header_loss {
            if let Some(part) = Self::unwritten_aux_header(&info, reason) {
                // Among the diagnostics too it stands before the parts that
                // the file lists behind it.
                let told = |part: &&DwgUnwrittenPart| part.kind == DwgUnwrittenKind::CannotBeGivenBack;
                let before = unwritten_parts[..before_aux_header].iter().filter(told).count();
                let behind = (diagnostics.iter().enumerate())
                    .filter(|(_, diagnostic)| diagnostic.code == NOT_WRITTEN_BACK)
                    .nth(before)
                    .map(|(place, _)| place);
                push_read_diagnostic(&mut diagnostics, not_written_back(&part));
                let is_last = diagnostics.last().is_some_and(|last| last.code == NOT_WRITTEN_BACK);
                if let Some(place) = behind.filter(|_| is_last) {
                    diagnostics[place..].rotate_right(1);
                }
                unwritten_parts.insert(before_aux_header, part);
            }
        }

        // A partial shard is a projection of the drawing, not a document
        // with all the objects that the file's manifest can name.
        if !later_shard && self.shard.as_ref().is_none_or(|shard| shard.count() <= 1) {
            document.dwg_xref_manifest =
                self.read_xref_manifest(&info, dxf_version).map(std::sync::Arc::new);
        }

        // R2000/R14 down-saved gradient hatches store their gradient in the
        // ACAD round-trip mechanism, not the object stream (the DWG gradient
        // block is R2004+): the two colours in EED (GradientColor1ACI /
        // GradientColor2ACI) and the gradient type in an ACAD_XREC_ROUNDTRIP
        // XRecord under the hatch's extension dictionary. Reconstruct the
        // gradient so it renders as ACAD/ODA show it instead of a flat
        // solid fill.
        //
        // Gate strictly to pre-R2004: a native R2004+ file carries the real
        // gradient in its hatch object (read_hatch reads `is_gradient` and the
        // colours directly), so that flag is authoritative. Such hatches often
        // ALSO keep stale GradientColor1/2ACI round-trip EED from an earlier
        // edit; recovering from it would resurrect a gradient the drawing has
        // since turned off (native `is_gradient` = 0), painting a solid-fill
        // hatch as a spurious gradient. Only R2000/R14, whose object stream has
        // no gradient block, need the round-trip fallback.
        let pre_r2004 = DwgVersion::from_dxf_version(dxf_version)
            .map(|v| !v.r2004_plus())
            .unwrap_or(false);
        if pre_r2004 {
            recover_roundtrip_gradients(&mut document);
            // Pre-R2004 stores an MTEXT background fill as round-trip EED
            // instead of the native codes (dimension text fills, etc.).
            recover_mtext_bg_roundtrip(&mut document);
        }
        // A down-saved MTEXT keeps its 2008+ contents in an
        // `ACAD_MTEXT_2008_RT` XRecord next to the legacy text.
        apply_mtext_2008_roundtrip(&mut document);
        // An annotative object saved down to an older format is stored as
        // one copy per scale; rebuild it as AutoCAD does on open.
        let copy_layers = self.shard.as_ref().map_or(&[][..], |s| s.copy_layers.as_slice());
        if !stored && crate::io::recompose_annotative_objects(&mut document, copy_layers) {
            rebuildings.push(DwgRebuilding::AnnotativeObjects);
        }
        // An R14 hatch is an INSERT of a block with its definition in the
        // INSERT's XDATA; AutoCAD opens it as a HATCH.
        if !stored && crate::io::convert_r14_hatches(&mut document) {
            rebuildings.push(DwgRebuilding::LegacyHatches);
        }
        document.source_hatch_links = document
            .entities()
            .filter_map(|e| {
                let crate::entities::EntityType::Hatch(hatch) = e else {
                    return None;
                };
                if !hatch.is_associative {
                    return None;
                }
                let id = hatch.common.handle;
                let mut missing = std::collections::HashSet::new();
                let mut any = false;
                for handle in hatch.paths.iter().flat_map(|p| &p.boundary_handles) {
                    let boundary = document.get_entity(*handle)?;
                    any = true;
                    if !boundary.common().reactors.contains(&id) {
                        missing.insert(*handle);
                    }
                }
                if any && missing.is_empty() {
                    return None;
                }
                Some((
                    id,
                    crate::document::SourceHatchLinks {
                        paths: hatch
                            .paths
                            .iter()
                            .map(|p| p.boundary_handles.clone())
                            .collect(),
                        missing,
                    },
                ))
            })
            .collect();

        // Transfer reader notifications to the document so callers can
        // inspect them via `document.notifications`.
        document
            .notifications
            .extend(std::mem::take(&mut self.notifications));

        // Pre-R2010 formats cannot store polyline vertex ids, but constraint
        // edge subentities already reference them; rebuild the ids so the
        // references survive a re-encode to R2010+ formats.
        document.take_read_vertex_ids(stored);

        // Last, so that it takes nothing from what the drawing is read with.
        let (parts, header_whole) = self.read_source_parts(
            &info,
            &document,
            file_dep_list_mark,
            header_as_read,
            first_record,
        );
        document.dwg_source_parts = Some(std::sync::Arc::new(parts));
        document.dwg_header_unnamed = header_unnamed
            .filter(|_| header_whole)
            .map(|unnamed| std::sync::Arc::new((dxf_version, unnamed)));

        // A section that the budget had no room for would be made anew.
        if let Some(cause) = self.budget_refusal.take().filter(|_| stored) {
            return Err(stored_form_error(cause));
        }
        document.dwg_read = Some(std::sync::Arc::new(DwgReadRecord {
            stored: (stored && whole_drawing).then(|| {
                let mut form = DwgStoredForm::of(&document);
                form.lofts = crate::io::loft_surface_curves::with_curves_of_their_own(&document);
                form
            }),
            rebuildings,
            unwritten_parts,
        }));

        if perf {
            diagnostic!(
                "[perf] dwg-read total={:.1}ms entities={} objects={} classes={}",
                total_started.elapsed().as_secs_f64() * 1000.0,
                document.entities().count(),
                document.objects.len(),
                document.classes.iter().count(),
            );
        }
        self.report_progress(1000);
        crate::document::sync_dimension_arrow_header(&mut document);
        for diagnostic in std::mem::take(&mut self.pending_diagnostics) {
            push_read_diagnostic(&mut diagnostics, diagnostic);
        }
        let source_sections =
            usize::from(handles_section_read).saturating_add(usize::from(objects_section_read));
        let mut stats = crate::io::read::ReadStats::from_document(
            &document,
            SourceFormat::Dwg,
            source_sections,
            handle_count,
            decoded_source_records,
            skipped_source_records,
            record_stream_read,
            failsafe,
            true,
            diagnostics,
        );
        stats.consumed_source_records = consumed_source_records;
        stats.ignored_source_records = ignored_source_records;
        let mut outcome = crate::io::read::ReadOutcome::new(document, stats);
        // What a save would not write back as the file has it, asked of the
        // save, of the document as the caller gets it: with the notes of what
        // was read, by which a record goes back as it is stored.
        if stored && whole_drawing {
            outcome.document.keep_as_read();
            let check_started = web_time::Instant::now();
            let changes = records_changed_by_a_save(&outcome.document, stored_records)
                .map_err(|error| stored_form_error(format_args!("a save of it fails: {error}")))?;
            if perf {
                diagnostic!(
                    "[perf] dwg-read save-check={:.1}ms",
                    check_started.elapsed().as_secs_f64() * 1000.0
                );
            }
            if let Some(cause) = joined_faults(changes) {
                return Err(stored_form_error(cause));
            }
            // The last step of every way of reading takes them anew.
            outcome.document.release_drawn_notes();
        }
        Ok(outcome)
    }

    /// Read the file header and extract all CRC values.
    ///
    /// For AC1021 files, this extracts:
    /// - The Header CRC-64 from the compressed metadata
    /// - Page map CRC values
    /// - Section map CRC values
    /// - Per-page CRC values
    ///
    /// # Returns
    /// A `DwgFileHeaderInfo` containing all extracted data.
    pub fn read_file_header(&mut self) -> Result<DwgFileHeaderInfo, DxfError> {
        self.decompressed_bytes_used = 0;
        self.map_checksum_failed = false;
        self.numbered_pages.clear();
        self.listed_parts = ListedParts::default();
        self.stream.seek(SeekFrom::Start(0))?;

        // Read version string (6 bytes)
        let mut version_buf = [0u8; 6];
        self.stream.read_exact(&mut version_buf)?;
        let version_string = String::from_utf8_lossy(&version_buf).to_string();

        let version = DwgVersion::from_version_string(&version_string)
            .ok_or_else(|| DxfError::UnsupportedVersion(version_string.clone()))?;

        self.notifications.notify(
            NotificationType::Warning,
            format!(
                "Reading DWG file version: {} ({:?})",
                version_string, version
            ),
        );

        let mut info = DwgFileHeaderInfo {
            version_string,
            version,
            acad_maintenance_version: 0,
            maintenance_word: None,
            preview_address: 0,
            dwg_version: 0,
            app_release_version: 0,
            code_page: 0,
            security_type: 0,
            summary_info_addr: 0,
            vba_project_addr: 0,
            ac21_metadata: None,
            ac21_header_crc: None,
            ac21_unknown_key: None,
            ac21_compressed_data_crc: None,
            page_records: HashMap::new(),
            section_descriptors: Vec::new(),
            section_locators: HashMap::new(),
            objects_base_offset: 0,
            is_ac18_format: false,
        };

        match version {
            DwgVersion::AC9 => {
                self.stream.seek(SeekFrom::Start(0))?;
                let mut bytes = Vec::new();
                self.stream.read_to_end(&mut bytes)?;
                let r12 = crate::io::dwg::r12::header::read_header(&bytes)?;
                info.acad_maintenance_version = r12.maintenance_version;
                info.section_locators = r12
                    .tables
                    .iter()
                    .enumerate()
                    .map(|(index, table)| {
                        (
                            crate::io::dwg::r12::header::TABLE_NAMES[index].to_owned(),
                            (
                                table.address as i64,
                                (table.record_size as u32 * table.count as u32) as i64,
                            ),
                        )
                    })
                    .collect();
                info.objects_base_offset = r12.layout.entities_start as i64;
            }
            DwgVersion::AC21 => {
                self.read_file_metadata(&mut info)?;
                self.read_file_header_ac21(&mut info)?;
            }
            DwgVersion::AC18 | DwgVersion::AC24 => {
                self.read_file_metadata(&mut info)?;
                self.read_file_header_ac18(&mut info)?;
            }
            _ => {
                // AC15 format (R13/R14/R2000) — linear file with section locator records
                self.read_file_header_ac15(&mut info)?;
            }
        }

        Ok(info)
    }

    /// Read common file metadata shared between AC18 and AC21 formats.
    ///
    /// This reads bytes 6–0xFF of the file (after the version string).
    fn read_file_metadata(&mut self, info: &mut DwgFileHeaderInfo) -> Result<(), DxfError> {
        // Skip 5 bytes after version string
        let mut skip = [0u8; 5];
        self.stream.read_exact(&mut skip)?;

        // Maintenance version (1 byte)
        info.acad_maintenance_version = self.stream.read_u8()?;

        // Skip 1 byte
        self.stream.read_exact(&mut [0u8; 1])?;

        // Preview address (4 bytes)
        info.preview_address = self.stream.read_i32::<LittleEndian>()?;

        // DWG version (1 byte)
        info.dwg_version = self.stream.read_u8()?;

        // App release version (1 byte)
        info.app_release_version = self.stream.read_u8()?;

        // Drawing code page (2 bytes)
        info.code_page = self.stream.read_u16::<LittleEndian>()?;

        // Skip 3 bytes
        self.stream.read_exact(&mut [0u8; 3])?;

        // Security type (4 bytes)
        info.security_type = self.stream.read_i32::<LittleEndian>()?;

        // Skip unknown (4 bytes)
        self.stream.read_i32::<LittleEndian>()?;

        // Summary info address (4 bytes)
        info.summary_info_addr = self.stream.read_i32::<LittleEndian>()?;

        // VBA project address (4 bytes)
        info.vba_project_addr = self.stream.read_i32::<LittleEndian>()?;

        // Skip 2 unknown ints (8 bytes)
        self.stream.read_i32::<LittleEndian>()?;
        self.stream.read_i32::<LittleEndian>()?;

        // 0x30: skip 12 unknown bytes
        self.stream.read_exact(&mut [0u8; 12])?;

        // 0x3C: the file's maintenance version as a long word
        info.maintenance_word = Some(self.stream.read_u32::<LittleEndian>()?);

        // 0x40: skip the maintenance version of the program that saved last
        // (4 bytes) and 60 bytes of padding/unknown data
        self.stream.read_exact(&mut [0u8; 64])?;

        Ok(())
    }

    /// List every locator that the head of a file before AC1018 declares, from
    /// the current place in the stream, and come back to that place.
    fn list_locators(
        &mut self,
        count: i32,
        name_of: impl Fn(u8) -> &'static str,
    ) -> Result<(), DxfError> {
        let start = self.stream.stream_position()?;
        for index in 0..count {
            let mut locator = [0u8; 9];
            if index == MAX_LOCATORS || read_supplied_page(&mut self.stream, &mut locator)? < 9 {
                self.listed_parts.cut =
                    Some(format!("the head declares {count} parts and holds {index} locators"));
                break;
            }
            let id = match name_of(locator[0]) {
                "Unknown" => DwgPartId::Number(locator[0].into()),
                name => DwgPartId::Name(name.to_owned()),
            };
            let [_, place @ .., _, _, _, _] = locator;
            let length = u32::from_le_bytes([locator[5], locator[6], locator[7], locator[8]]);
            self.listed_parts.entries.push(ListedPart { id, length: length.into(), page_count: 0 });
            self.listed_parts.places.push(i32::from_le_bytes(place));
        }
        self.stream.seek(SeekFrom::Start(start))?;
        Ok(())
    }

    /// The parts of the file's own list that a file written from the drawing
    /// does not hold, in the order of that list, and how many of them stand
    /// before the AuxHeader that the reader takes.
    fn unwritten_parts(
        &self,
        info: &DwgFileHeaderInfo,
        version: crate::types::DxfVersion,
    ) -> (Vec<DwgUnwrittenPart>, usize) {
        use DwgUnwrittenKind::{CannotBeGivenBack, LeftOutByDesign};

        let xref_manifest = Self::carried_xref_manifest(info, version);
        // The entry of a name that the reader takes: the first of a map, and
        // the last among the first locators of an older head.
        let paged = info.section_locators.is_empty();
        let entries = &self.listed_parts.entries;
        let mut taken: HashMap<&str, usize> = HashMap::new();
        let readable = if paged { entries.len() } else { entries.len().min(READ_LOCATORS) };
        for (index, part) in entries[..readable].iter().enumerate() {
            if let DwgPartId::Name(name) = &part.id {
                let entry = taken.entry(name).or_insert(index);
                if !paged {
                    *entry = index;
                }
            }
        }
        let unwritten: Vec<_> = entries
            .iter()
            .enumerate()
            .filter_map(|(index, part)| {
                let (kind, reason) = match &part.id {
                    DwgPartId::Name(name) => {
                        if let Some((_, reason)) = LEFT_OUT_SECTIONS.iter().find(|(n, _)| n == name) {
                            (LeftOutByDesign, *reason)
                        } else if name == names::XREF_MANIFEST {
                            (CannotBeGivenBack, xref_manifest.err()?)
                        } else if WRITTEN_SECTIONS.contains(&name.as_str()) {
                            let reason = match taken.get(name.as_str()) {
                                Some(&entry) if entry == index => return None,
                                Some(_) => "the file names it more than once, and this library reads another entry of it",
                                None => "the head names it behind the locators that this library reads",
                            };
                            (CannotBeGivenBack, reason)
                        } else {
                            let reason = match name.as_str() {
                                names::VBA_PROJECT => "a macro project, which a save does not give back as it was stored",
                                names::SIGNATURE => "a signature, which this library does not carry",
                                _ => "this library knows no part of this name",
                            };
                            (CannotBeGivenBack, reason)
                        }
                    }
                    DwgPartId::Number(_) | DwgPartId::Place(_) => {
                        // An intact map can hold an empty entry, which is no part.
                        if paged && part.length == 0 && part.page_count == 0 {
                            return None;
                        }
                        (CannotBeGivenBack, "it has no name, and this library does not know it")
                    }
                };
                let id = part.id.clone();
                Some((index, DwgUnwrittenPart { id, length: part.length, kind, reason }))
            })
            .collect();
        let row = taken.get(names::AUX_HEADER).copied().unwrap_or(0);
        let before = unwritten.partition_point(|&(index, _)| index < row);
        (unwritten.into_iter().map(|(_, part)| part).collect(), before)
    }

    /// The AuxHeader section, where the file names one, as a part that a save
    /// does not give back.
    fn unwritten_aux_header(
        info: &DwgFileHeaderInfo,
        reason: &'static str,
    ) -> Option<DwgUnwrittenPart> {
        let length = match info.section_locators.get(names::AUX_HEADER) {
            Some(&(_, size)) => u64::from(size as u32),
            None => Self::find_section(info, names::AUX_HEADER)?.compressed_size,
        };
        let id = DwgPartId::Name(names::AUX_HEADER.to_owned());
        Some(DwgUnwrittenPart { id, length, kind: DwgUnwrittenKind::CannotBeGivenBack, reason })
    }

    /// End a read as stored for a part that a save cannot give back. The error
    /// names each, or the first of many and how many more there are.
    fn refuse_unwritten_parts(&self, parts: &[DwgUnwrittenPart]) -> Result<(), DxfError> {
        if let Some(cause) = &self.listed_parts.cut {
            return Err(stored_form_error(format_args!("the file's list of its parts is cut off: {cause}")));
        }
        let lost: Vec<_> =
            parts.iter().filter(|part| part.kind == DwgUnwrittenKind::CannotBeGivenBack).collect();
        if lost.is_empty() {
            return Ok(());
        }
        let named: Vec<_> = lost.iter().take(MAX_NAMED_PARTS).map(ToString::to_string).collect();
        let rest = lost.len() - named.len();
        let named = named.join(", ");
        Err(if rest == 0 {
            stored_form_error(format_args!("a save cannot give back {named}"))
        } else {
            stored_form_error(format_args!("a save cannot give back {named} and {rest} more parts"))
        })
    }

    /// End a read as stored where the file does not supply a section whole
    /// that the reader takes something from. The one place that decides so,
    /// by [`Self::supplies_whole_section`]. The bytes of the large sections,
    /// by which that answers, are kept for the reading.
    fn check_supplied_sections(
        &mut self,
        info: &DwgFileHeaderInfo,
        version: crate::types::DxfVersion,
    ) -> Result<(), DxfError> {
        for name in READ_SECTIONS {
            let named = info.section_locators.contains_key(name)
                || Self::find_section(info, name).is_some();
            // Nothing is read from this section in the older formats.
            let unread =
                name == names::AUX_HEADER && version < crate::types::DxfVersion::AC1015;
            // The reader takes the preview from the place that the head gives.
            if name == names::PREVIEW && !self.holds_preview(info.preview_address, named)? {
                return Err(self.unsupplied(name));
            }
            let is_listed_empty = name == names::OBJ_FREE_SPACE && self.lists_empty_free_space(info);
            if !named || unread || is_listed_empty {
                continue;
            }
            let taken_once = matches!(
                name,
                names::CLASSES
                    | names::HEADER
                    | names::HANDLES
                    | names::ACDB_OBJECTS
                    | names::ACDS_PROTOTYPE
            );
            let whole = if taken_once {
                // The reading that supplies the bytes: what is said of them is
                // said here.
                self.read_whole_section_reporting(name, info)
                    .map(|(bytes, _)| self.checked_sections.insert(name, bytes))
                    .is_some()
            } else {
                // A list of referenced files is only carried from its first
                // page on.
                self.supplies_whole_section(name, info)
                    && (name != names::XREF_MANIFEST || Self::lists_pages_in_a_row(name, info))
            };
            if !whole {
                return Err(self.unsupplied(name));
            }
        }
        Ok(())
    }

    /// Whether the head of a file before AC1018 lists ObjFreeSpace with the
    /// place 0 and the length 0: AutoCAD does so where it saves a drawing of a
    /// later release. The part is then neither missing nor cut short. A head
    /// whose checksum fails does not tell.
    fn lists_empty_free_space(&self, info: &DwgFileHeaderInfo) -> bool {
        !self.map_checksum_failed && info.section_locators.get(names::OBJ_FREE_SPACE) == Some(&(0, 0))
    }

    /// Whether the pages that the AC18 container lists for a section follow
    /// one another from its first byte. Those of AC1021 always do in a section
    /// that is supplied whole.
    fn lists_pages_in_a_row(name: &str, info: &DwgFileHeaderInfo) -> bool {
        let Some(section) = Self::find_section(info, name).filter(|_| info.is_ac18_format) else {
            return true;
        };
        let mut offsets: Vec<_> = section.pages.iter().map(|page| page.offset).collect();
        offsets.sort_unstable();
        (0u64..).zip(offsets).all(|(index, offset)| offset == index * section.decompressed_size)
    }

    /// Whether the file holds a preview to its stated end at the place that
    /// its head gives, or gives none there and names no such section.
    fn holds_preview(&mut self, address: i32, named: bool) -> Result<bool, DxfError> {
        let Ok(address) = u64::try_from(address) else {
            return Ok(false);
        };
        if address == 0 {
            return Ok(!named);
        }
        self.stream.seek(SeekFrom::Start(address))?;
        let mut head = [0u8; 20];
        if read_supplied_page(&mut self.stream, &mut head)? < head.len() {
            return Ok(false);
        }
        let Some(size) = preview::overall_size(&head).filter(|size| *size < preview::BODY_LIMIT) else {
            return Ok(false);
        };
        let end = address + preview::container_len(size) as u64;
        Ok(end <= self.stream.seek(SeekFrom::End(0))?)
    }

    /// The error for a section that the file names and does not supply whole.
    fn unsupplied(&self, name: &str) -> DxfError {
        let cause = match &self.budget_refusal {
            Some(refusal) => refusal.as_str(),
            None if self.map_checksum_failed => {
                "a checksum fails that covers the file's list of its parts"
            }
            None => "a part of its bytes is missing or fails its check",
        };
        stored_form_error(format_args!("the file does not supply {name} whole: {cause}"))
    }

    /// Read AC15 (R13/R14/R2000) file header with section locator records.
    ///
    /// The AC15 file header is 0x61 (97) bytes:
    /// ```text
    /// [0x00] Version string (6 bytes)
    /// [0x06] Padding + maintenance version (7 bytes)
    /// [0x0D] Preview seeker (4 bytes)
    /// [0x11] Magic bytes (2 bytes: 0x1B, 0x19)
    /// [0x13] Code page (2 bytes LE)
    /// [0x15] Record count (4 bytes LE) — always 6
    /// [0x19] 6 × Section locator records (9 bytes each)
    /// [0x4F] CRC-16 (2 bytes)
    /// [0x51] End sentinel (16 bytes)
    /// [0x61] End of header → section data starts
    /// ```
    ///
    /// Section numbers: 0=Header, 1=Classes, 2=Handles,
    /// 3=ObjFreeSpace, 4=Template, 5=AuxHeader.
    /// AcDbObjects is not in the locator table — its position is
    /// inferred from the gap between the Classes section end and the
    /// Handles section start (see the calculation below for why the
    /// AuxHeader position is only used as a legacy fallback).
    fn read_file_header_ac15(&mut self, info: &mut DwgFileHeaderInfo) -> Result<(), DxfError> {
        // Seek past the version string (6 bytes already read)
        self.stream.seek(SeekFrom::Start(6))?;

        // 0x06: 5 zero bytes + maintenance version + 1 unknown byte (7 bytes total)
        let mut pad = [0u8; 5];
        self.stream.read_exact(&mut pad)?;
        info.acad_maintenance_version = self.stream.read_u8()?;
        let _unknown = self.stream.read_u8()?;

        // 0x0D: Preview seeker (4 bytes LE)
        info.preview_address = self.stream.read_i32::<LittleEndian>()?;

        // 0x11: Magic bytes (2 bytes)
        let _magic1 = self.stream.read_u8()?;
        let _magic2 = self.stream.read_u8()?;

        // 0x13: Code page (2 bytes LE)
        info.code_page = self.stream.read_u16::<LittleEndian>()?;

        // 0x15: Number of locator records (4 bytes LE) — should be 6
        let record_count = self.stream.read_i32::<LittleEndian>()?;

        // 0x19: Read locator records
        // Each record: number(1) + seeker(4) + size(4) = 9 bytes
        let section_name_for = |n: u8| -> &'static str {
            match n {
                0 => names::HEADER,
                1 => names::CLASSES,
                2 => names::HANDLES,
                3 => names::OBJ_FREE_SPACE,
                4 => names::TEMPLATE,
                5 => names::AUX_HEADER,
                _ => "Unknown",
            }
        };

        let mut handles_seeker: i64 = 0;
        let mut aux_header_end: i64 = 0;
        let mut classes_end: i64 = 0;

        self.list_locators(record_count, section_name_for)?;
        for _ in 0..record_count.min(READ_LOCATORS as i32) {
            let number = self.stream.read_u8()?;
            let seeker = self.stream.read_i32::<LittleEndian>()? as i64;
            let size = self.stream.read_i32::<LittleEndian>()? as i64;

            let name = section_name_for(number);
            info.section_locators
                .insert(name.to_string(), (seeker, size));

            // Track offsets for AcDbObjects position calculation
            if number == 1 {
                // Classes section
                classes_end = seeker + size;
            }
            if number == 2 {
                // Handles section
                handles_seeker = seeker;
            }
            if number == 5 {
                // AuxHeader — objects start right after this
                aux_header_end = seeker + size;
            }
        }

        // CRC-16 of every byte before it follows the locator records.
        if (0..=6).contains(&record_count) {
            let crc_at = self.stream.stream_position()?;
            let stored = self.stream.read_u16::<LittleEndian>()?;
            self.stream.seek(SeekFrom::Start(0))?;
            let mut bytes = vec![0u8; crc_at as usize];
            self.stream.read_exact(&mut bytes)?;
            self.stream.seek(SeekFrom::Start(crc_at + 2))?;
            let computed = crate::io::dwg::crc::crc16(crate::io::dwg::crc::CRC16_SEED, &bytes);
            if stored != computed {
                self.map_checksum_failed = true;
                let message = format!(
                    "AC15 file header: CRC mismatch (stored {stored:#06X}, computed {computed:#06X})"
                );
                self.notifications
                    .notify(NotificationType::Warning, message.clone());
                self.report_section_diagnostic(
                    "checksum-mismatch",
                    "FileHeader",
                    Some(crc_at),
                    message,
                );
            }
        } else {
            // Not compared, so the head does not establish what it lists.
            self.map_checksum_failed = true;
        }

        // Calculate AcDbObjects position.
        //
        // AcDbObjects is not in the locator table. It occupies the gap between
        // the end of the Classes section and the start of the Handles section,
        // regardless of where Template/AuxHeader are physically placed: many
        // real-world R2000 files store Template/AuxHeader *after* Handles (and
        // acadrust's own R13/R14 writer places ObjFreeSpace/Template after
        // Handles too), so inferring the region from the AuxHeader end yields
        // a negative size and an empty document (issue #55).
        //
        // Handle-map offsets are absolute file positions, so starting the
        // region at classes_end is always safe: the buffer may then include a
        // few leading non-object bytes (e.g. ObjFreeSpace/Template), but those
        // are never referenced by any handle offset.
        let objects_start: i64;
        let objects_size: i64;
        if classes_end > 0 && handles_seeker > classes_end {
            objects_start = classes_end;
            objects_size = handles_seeker - classes_end;
        } else {
            // Malformed Classes locator — fall back to the legacy inference:
            // objects start right after the AuxHeader, or, when AuxHeader is
            // missing (R13/R14 layout), at 0x61 + the sum of all known
            // sections that precede it.
            if aux_header_end == 0 {
                let file_header_size: i64 = 0x61;
                let mut offset = file_header_size;
                for &sect in &[
                    names::HEADER,
                    names::CLASSES,
                    names::OBJ_FREE_SPACE,
                    names::TEMPLATE,
                    names::AUX_HEADER,
                ] {
                    if let Some(&(_, size)) = info.section_locators.get(sect) {
                        offset += size;
                    }
                }
                aux_header_end = offset;
            }
            objects_start = aux_header_end;
            objects_size = handles_seeker - aux_header_end;
        }

        if objects_size > 0 {
            info.section_locators.insert(
                names::ACDB_OBJECTS.to_string(),
                (objects_start, objects_size),
            );
            info.objects_base_offset = objects_start;
        }

        self.notifications.notify(
            NotificationType::Warning,
            format!(
                "AC15 file header: {} locator records, objects at offset {}, size {}",
                record_count, objects_start, objects_size
            ),
        );

        Ok(())
    }

    /// Read AC18 (R2004/R2010/R2013/R2018) inner file header, page map, and section map.
    ///
    /// The AC18 format stores a 0x6C-byte inner file header at file offset 0x80,
    /// XOR'd with a magic sequence. This header contains pointers to the page map
    /// and section map, which together describe the layout of all section pages.
    fn read_file_header_ac18(&mut self, info: &mut DwgFileHeaderInfo) -> Result<(), DxfError> {
        // Read the 0x6C-byte inner file header at offset 0x80
        self.stream.seek(SeekFrom::Start(0x80))?;
        let mut inner = [0u8; 0x6C];
        self.stream.read_exact(&mut inner)?;

        // XOR unmask with magic sequence
        apply_magic_sequence(&mut inner);

        // Verify identifier "AcFssFcAJMB\0"
        if &inner[..12] != b"AcFssFcAJMB\0" {
            return Err(DxfError::InvalidFormat(
                "Invalid AC18 inner file header identifier".into(),
            ));
        }

        // Parse inner file header fields
        let mut cursor = Cursor::new(&inner[..]);
        cursor.set_position(0x28);
        let _last_page_id = cursor.read_i32::<LittleEndian>()?;
        let _last_section_addr = cursor.read_u64::<LittleEndian>()?;
        let _second_header_addr = cursor.read_u64::<LittleEndian>()?;
        let _gap_amount = cursor.read_u32::<LittleEndian>()?;
        let _section_amount = cursor.read_u32::<LittleEndian>()?;

        cursor.set_position(0x50);
        let _section_page_map_id = cursor.read_u32::<LittleEndian>()?;
        let page_map_address_stored = cursor.read_u64::<LittleEndian>()?;
        let section_map_id = cursor.read_u32::<LittleEndian>()?;

        // The stored address is (actual - 0x100)
        let page_map_address = page_map_address_stored + 0x100;

        info.is_ac18_format = true;

        self.notifications.notify(
            NotificationType::Warning,
            format!(
                "AC18 inner header: page_map_address={:#X}, section_map_id={}",
                page_map_address, section_map_id
            ),
        );

        // Read page map (page_number → file_offset mapping)
        self.read_page_map_ac18(info, page_map_address)?;

        // Read section map (section descriptors with per-page info)
        self.read_section_map_ac18(info, section_map_id as i32)?;

        Ok(())
    }

    /// Read the AC18 page map from a known file offset.
    ///
    /// The page map is a system page (20-byte unmasked header + LZ77 data)
    /// containing (page_number, page_size) pairs. File offsets are computed
    /// by accumulating page sizes from offset 0x100.
    fn read_page_map_ac18(
        &mut self,
        info: &mut DwgFileHeaderInfo,
        page_map_address: u64,
    ) -> Result<(), DxfError> {
        self.stream.seek(SeekFrom::Start(page_map_address))?;

        // Read 20-byte system page header (NOT XOR-masked)
        let section_type = self.stream.read_i32::<LittleEndian>()?;
        let decomp_size = self.stream.read_i32::<LittleEndian>()?;
        let comp_size = self.stream.read_i32::<LittleEndian>()?;
        let compression = self.stream.read_i32::<LittleEndian>()?;
        let checksum = self.stream.read_u32::<LittleEndian>()?;

        // Read compressed data
        if comp_size <= 0 || comp_size > 10_000_000 {
            return Err(DxfError::InvalidFormat(format!(
                "Invalid AC18 page map compressed size: {}",
                comp_size
            )));
        }
        // The declared decompressed size sizes the output buffer: reject negative, zero and
        // oversized values before allocating anything.
        let decomp_size = size_from_file(
            "AC18 page map decompressed size",
            decomp_size,
            1..=MAX_SYSTEM_PAGE_SIZE,
        )?;
        let output_size = if compression == 2 {
            decomp_size
        } else {
            comp_size as usize
        };
        self.charge_decompressed_bytes(output_size, "AC18 page map")?;
        let mut compressed = try_zeroed_vec(comp_size as usize, "AC18 page map compressed data")?;
        self.stream.read_exact(&mut compressed)?;
        let computed = system_page_checksum(
            [section_type, decomp_size as i32, comp_size, compression],
            &compressed,
        );
        self.check_page_checksum("AC18 page map", Some(page_map_address), checksum, computed);
        self.map_checksum_failed |= checksum != computed;

        // Decompress
        let decompressed = if compression == 2 {
            decompress_ac18(&compressed, decomp_size)
        } else {
            compressed
        };

        // Parse (page_number, page_size) pairs.
        // Pages are written sequentially starting at file offset 0x100.
        let mut cursor = Cursor::new(&decompressed);
        let mut file_offset: i64 = 0x100;

        while (cursor.position() as usize) + 8 <= decompressed.len() {
            let page_number = cursor.read_i32::<LittleEndian>()?;
            let page_size = cursor.read_i32::<LittleEndian>()?;

            // Entries with page_size <= 0 are alignment/padding markers
            // emitted by ACAD; skip them so they don't corrupt the
            // running file offset.
            if page_size <= 0 {
                continue;
            }

            if page_number > 0 {
                info.page_records
                    .insert(page_number, (file_offset, page_size as i64));
            }
            // Only advance for positive sizes; negative/zero sizes in gap entries are
            // invalid and must not corrupt subsequent page offsets.
            if page_size > 0 {
                file_offset += page_size as i64;
            }
        }

        self.notifications.notify(
            NotificationType::Warning,
            format!(
                "AC18: Read {} page records from page map",
                info.page_records.len()
            ),
        );

        Ok(())
    }

    /// Read the AC18 section map from a system page.
    ///
    /// The section map page describes all logical sections (Header, Classes,
    /// Handles, Objects, etc.) with their compression settings and per-page info.
    fn read_section_map_ac18(
        &mut self,
        info: &mut DwgFileHeaderInfo,
        section_map_id: i32,
    ) -> Result<(), DxfError> {
        let &(page_offset, _) = info.page_records.get(&section_map_id).ok_or_else(|| {
            DxfError::InvalidFormat(format!(
                "AC18 section map page {} not found in page records",
                section_map_id
            ))
        })?;

        self.stream.seek(SeekFrom::Start(page_offset as u64))?;

        // Read 20-byte system page header (NOT XOR-masked)
        let section_type = self.stream.read_i32::<LittleEndian>()?;
        let decomp_size = self.stream.read_i32::<LittleEndian>()?;
        let comp_size = self.stream.read_i32::<LittleEndian>()?;
        let compression = self.stream.read_i32::<LittleEndian>()?;
        let checksum = self.stream.read_u32::<LittleEndian>()?;

        // Read compressed data
        if comp_size <= 0 || comp_size > 10_000_000 {
            return Err(DxfError::InvalidFormat(format!(
                "Invalid AC18 section map compressed size: {}",
                comp_size
            )));
        }
        // The declared decompressed size sizes the output buffer: reject negative, zero and
        // oversized values before allocating anything.
        let decomp_size = size_from_file(
            "AC18 section map decompressed size",
            decomp_size,
            1..=MAX_SYSTEM_PAGE_SIZE,
        )?;
        let output_size = if compression == 2 {
            decomp_size
        } else {
            comp_size as usize
        };
        self.charge_decompressed_bytes(output_size, "AC18 section map")?;
        let mut compressed =
            try_zeroed_vec(comp_size as usize, "AC18 section map compressed data")?;
        self.stream.read_exact(&mut compressed)?;
        let computed = system_page_checksum(
            [section_type, decomp_size as i32, comp_size, compression],
            &compressed,
        );
        self.check_page_checksum(
            "AC18 section map",
            Some(page_offset as u64),
            checksum,
            computed,
        );
        self.map_checksum_failed |= checksum != computed;

        // Decompress
        let decompressed = if compression == 2 {
            decompress_ac18(&compressed, decomp_size)
        } else {
            compressed
        };

        // Parse section descriptors
        let mut cursor = Cursor::new(&decompressed);

        // Header: numDescriptions(4), 0x02(4), 0x7400(4), 0x00(4), numDescriptions(4)
        let num_descriptions = cursor.read_i32::<LittleEndian>()?;
        let _marker = cursor.read_i32::<LittleEndian>()?; // 0x02
        let _max_decomp = cursor.read_i32::<LittleEndian>()?; // 0x7400
        let _unknown = cursor.read_i32::<LittleEndian>()?; // 0x00
        let _num_desc2 = cursor.read_i32::<LittleEndian>()?; // repeat

        for _ in 0..num_descriptions {
            // Per-descriptor: size(8), pageCount(4), maxDecompSize(4),
            //   unknown(4), compressedCode(4), sectionId(4), encrypted(4), name(64)
            let data_size = cursor.read_u64::<LittleEndian>()?;
            let page_count = cursor.read_i32::<LittleEndian>()?;
            let max_decomp_page_size = cursor.read_i32::<LittleEndian>()?;
            let _unknown = cursor.read_i32::<LittleEndian>()?;
            let compressed_code = cursor.read_i32::<LittleEndian>()?;
            let section_id = cursor.read_i32::<LittleEndian>()?;
            let encrypted = cursor.read_i32::<LittleEndian>()?;

            // Section name (64-byte field, null-terminated). Some writers leave
            // non-zero garbage in the bytes *after* the terminator instead of
            // zero-padding, so cut at the first null rather than trimming
            // trailing nulls — otherwise the embedded null plus trailing junk
            // survives and the name fails to match (e.g. "AcDb:Handles\0t…").
            let mut name_buf = [0u8; 64];
            cursor.read_exact(&mut name_buf)?;
            let name = section_name_from_field(&name_buf);
            self.listed_parts.entries.push(ListedPart {
                id: if name.is_empty() {
                    DwgPartId::Number(section_id)
                } else {
                    DwgPartId::Name(name.clone())
                },
                length: data_size,
                page_count: page_count as u64,
            });

            // Per-page entries: pageNumber(4), compressedSize(4), offset(8)
            let mut pages = Vec::new();
            for _ in 0..page_count {
                let page_number = cursor.read_i32::<LittleEndian>()?;
                let page_compressed_size = cursor.read_i32::<LittleEndian>()?;
                let page_offset_in_section = cursor.read_u64::<LittleEndian>()?;

                pages.push(DwgPageCrcInfo {
                    page_number: page_number as i64,
                    offset: page_offset_in_section,
                    size: 0,
                    decompressed_size: max_decomp_page_size as u64,
                    compressed_size: page_compressed_size as u64,
                    checksum: 0,
                    crc: 0,
                });
            }

            if !name.is_empty() {
                info.section_descriptors.push(DwgSectionInfo {
                    name: name.clone(),
                    compressed_size: data_size,
                    decompressed_size: max_decomp_page_size as u64,
                    encrypted: encrypted as u64,
                    hash_code: 0,
                    encoding: compressed_code as u64,
                    page_count: page_count as u64,
                    pages,
                });
            }
        }

        self.notifications.notify(
            NotificationType::Warning,
            format!(
                "AC18: Read {} section descriptors from section map",
                info.section_descriptors.len()
            ),
        );

        Ok(())
    }

    /// Read AC1021 (R2007) file header with CRC-64 extraction.
    ///
    /// This performs the full AC1021 header decoding pipeline:
    /// 1. Reed-Solomon decode the 0x400-byte encoded header
    /// 2. Extract CRC, key, and compression parameters
    /// 3. LZ77 AC21 decompress into 0x110-byte metadata buffer
    /// 4. Parse the `Dwg21CompressedMetadata` (including Header CRC-64)
    /// 5. Decode the page map and section map
    fn read_file_header_ac21(&mut self, info: &mut DwgFileHeaderInfo) -> Result<(), DxfError> {
        // After read_file_metadata, stream is at position 0x80 (128).
        // The Reed-Solomon encoded data follows immediately.
        // Do NOT seek — continue reading from current position.

        // Step 1: Read 0x400 bytes of Reed-Solomon encoded data
        let mut compressed_data = [0u8; 0x400];
        self.stream.read_exact(&mut compressed_data)?;

        // Step 2: Reed-Solomon decode (factor=3, block_size=239)
        let mut decoded_data = vec![0u8; 3 * 239]; // 717 bytes
        reed_solomon_decode(&compressed_data, &mut decoded_data, 3, 239);

        // Step 3: Extract header values from decoded data
        let mut cursor = Cursor::new(&decoded_data);

        let crc = cursor.read_i64::<LittleEndian>()?;
        let unknown_key = cursor.read_i64::<LittleEndian>()?;
        let compressed_data_crc = cursor.read_i64::<LittleEndian>()?;
        let compr_len = cursor.read_i32::<LittleEndian>()?;
        let _length2 = cursor.read_i32::<LittleEndian>()?;

        info.ac21_header_crc = Some(crc);
        info.ac21_unknown_key = Some(unknown_key);
        info.ac21_compressed_data_crc = Some(compressed_data_crc);

        self.notifications.notify(
            NotificationType::Warning,
            format!(
                "AC1021 header: CRC={:#018X}, UnknownKey={:#018X}, CompressedDataCRC={:#018X}, ComprLen={}",
                crc as u64, unknown_key as u64, compressed_data_crc as u64, compr_len
            ),
        );

        // Step 4: Extract 0x110-byte metadata
        let mut metadata_buffer = vec![0u8; 0x110];

        if compr_len < 0 {
            // Negative ComprLen means data is stored uncompressed (raw).
            // |ComprLen| = raw data length. Copy directly from offset 0x20.
            let raw_len = compr_len.unsigned_abs() as usize;
            let src_start = 32; // offset 0x20 in decoded data
            let copy_len = raw_len
                .min(0x110)
                .min(decoded_data.len().saturating_sub(src_start));
            metadata_buffer[..copy_len]
                .copy_from_slice(&decoded_data[src_start..src_start + copy_len]);
        } else {
            // Positive ComprLen means data is LZ77 compressed.
            // Decompress from byte offset 32 in decoded_data.
            decompress_ac21(&decoded_data, 32, compr_len as u32, &mut metadata_buffer);
        }

        // Step 5: Parse compressed metadata (extracts CRC-64)
        let metadata = Dwg21CompressedMetadata::from_bytes(&metadata_buffer)?;

        self.notifications.notify(
            NotificationType::Warning,
            format!(
                "AC1021 Header CRC-64 extracted: {:#018X}",
                metadata.header_crc64
            ),
        );

        // Note: The exact CRC-64 algorithm used by Autodesk for this field is
        // undocumented. No known open reference validates
        // this value. It is stored for informational/round-trip purposes.

        self.notifications.notify(
            NotificationType::Warning,
            format!(
                "AC1021 CRC Seeds: CrcSeed={:#018X}, CrcSeedEncoded={:#018X}, RandomSeed={:#018X}",
                metadata.crc_seed, metadata.crc_seed_encoded, metadata.random_seed
            ),
        );

        self.notifications.notify(
            NotificationType::Warning,
            format!(
                "AC1021 Pages Map CRC: compressed={:#018X}, uncompressed={:#018X}, seed={:#018X}",
                metadata.pages_map_crc_compressed,
                metadata.pages_map_crc_uncompressed,
                metadata.pages_map_crc_seed
            ),
        );

        self.notifications.notify(
            NotificationType::Warning,
            format!(
                "AC1021 Sections Map CRC: compressed={:#018X}, uncompressed={:#018X}, seed={:#018X}",
                metadata.sections_map_crc_compressed,
                metadata.sections_map_crc_uncompressed,
                metadata.sections_map_crc_seed
            ),
        );

        // Step 6: Read page map
        self.read_page_map_ac21(info, &metadata)?;

        // Step 7: Read section map
        self.read_section_map_ac21(info, &metadata)?;

        // Store metadata even if reads above fail (for diagnostics)
        info.ac21_metadata = Some(metadata.clone());

        Ok(())
    }

    /// Read the page map from an AC1021 file.
    ///
    /// The page map lists all data pages and their sizes, allowing
    /// the reader to build a page ID → file offset lookup table.
    fn read_page_map_ac21(
        &mut self,
        info: &mut DwgFileHeaderInfo,
        metadata: &Dwg21CompressedMetadata,
    ) -> Result<(), DxfError> {
        // The page map sizes come from the file header; check them before get_page_buffer
        // allocates buffers of these sizes.
        size_from_file(
            "AC21 page map compressed size",
            metadata.pages_map_size_compressed,
            1..=MAX_SYSTEM_PAGE_SIZE,
        )?;
        let decompressed_size = size_from_file(
            "AC21 page map decompressed size",
            metadata.pages_map_size_uncompressed,
            1..=MAX_SYSTEM_PAGE_SIZE,
        )?;
        self.charge_decompressed_bytes(decompressed_size, "AC21 page map")?;
        let page_buffer = self.get_page_buffer(
            metadata.pages_map_offset,
            metadata.pages_map_size_compressed,
            metadata.pages_map_size_uncompressed,
            metadata.pages_map_correction_factor,
            0xEF,
        )?;

        let mut cursor = Cursor::new(&page_buffer);
        let mut offset: i64 = 0;

        while (cursor.position() as usize) < page_buffer.len() {
            let size = cursor.read_i64::<LittleEndian>()?;
            let id = cursor.read_i64::<LittleEndian>()?;

            if size == 0 && id == 0 {
                // Terminator — all remaining bytes are padding
                break;
            }

            let ind = id.unsigned_abs();

            info.page_records.insert(ind as i32, (offset, size));
            self.numbered_pages.insert(id, (offset, size));
            // Sizes that no file has must not end the read in a panic.
            offset = offset.wrapping_add(size);
        }

        self.notifications.notify(
            NotificationType::Warning,
            format!(
                "AC1021: Read {} page records from page map",
                info.page_records.len()
            ),
        );

        Ok(())
    }

    /// Read the section map from an AC1021 file.
    ///
    /// The section map describes all logical sections (Header, Classes,
    /// Handles, Objects, etc.) and their per-page CRC values.
    fn read_section_map_ac21(
        &mut self,
        info: &mut DwgFileHeaderInfo,
        metadata: &Dwg21CompressedMetadata,
    ) -> Result<(), DxfError> {
        // Look up the section map page
        let sections_map_id = metadata.sections_map_id as i32;
        let seeker = info
            .page_records
            .get(&sections_map_id)
            .map(|&(offset, _)| offset)
            .ok_or_else(|| {
                DxfError::InvalidFormat(format!(
                    "Section map page ID {} not found in page records",
                    sections_map_id
                ))
            })?;

        // The section map sizes come from the file header; check them before
        // get_page_buffer_at allocates buffers of these sizes.
        size_from_file(
            "AC21 section map compressed size",
            metadata.sections_map_size_compressed,
            1..=MAX_SYSTEM_PAGE_SIZE,
        )?;
        let decompressed_size = size_from_file(
            "AC21 section map decompressed size",
            metadata.sections_map_size_uncompressed,
            1..=MAX_SYSTEM_PAGE_SIZE,
        )?;
        self.charge_decompressed_bytes(decompressed_size, "AC21 section map")?;
        let section_buffer = self.get_page_buffer_at(
            seeker as u64,
            metadata.sections_map_size_compressed,
            metadata.sections_map_size_uncompressed,
            metadata.sections_map_correction_factor,
            239,
        )?;

        let mut cursor = Cursor::new(&section_buffer);

        while (cursor.position() as usize) < section_buffer.len() {
            // Check if there's enough data for at least the fixed header fields
            if section_buffer.len() - (cursor.position() as usize) < 64 {
                break;
            }

            let compressed_size = cursor.read_u64::<LittleEndian>()?;
            let decompressed_size = cursor.read_u64::<LittleEndian>()?;
            let encrypted = cursor.read_u64::<LittleEndian>()?;
            let hash_code = cursor.read_u64::<LittleEndian>()?;
            let section_name_length = cursor.read_i64::<LittleEndian>()?;
            let _unknown = cursor.read_u64::<LittleEndian>()?;
            let encoding = cursor.read_u64::<LittleEndian>()?;
            let page_count = cursor.read_u64::<LittleEndian>()?;

            // Read section name (UTF-16LE)
            let name = if section_name_length > 0 {
                let byte_len = section_name_length as usize;
                if byte_len > section_buffer.len() - cursor.position() as usize {
                    let place = self.listed_parts.entries.len() + 1;
                    let id = DwgPartId::Place(place);
                    let length = compressed_size;
                    self.listed_parts.entries.push(ListedPart { id, length, page_count });
                    self.listed_parts.cut =
                        Some(format!("the name of entry {place} runs past the end of the list"));
                    break;
                }
                let mut name_bytes = vec![0u8; byte_len];
                cursor.read_exact(&mut name_bytes)?;
                // Decode UTF-16LE
                let words: Vec<u16> = name_bytes
                    .as_chunks::<2>().0.iter()
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                String::from_utf16_lossy(&words)
                    .trim_end_matches('\0')
                    .to_string()
            } else {
                String::new()
            };

            let place = self.listed_parts.entries.len() + 1;
            self.listed_parts.entries.push(ListedPart {
                id: if name.is_empty() {
                    DwgPartId::Place(place)
                } else {
                    DwgPartId::Name(name.clone())
                },
                length: compressed_size,
                page_count,
            });

            // Read per-page CRC information
            let mut pages = Vec::new();
            for _ in 0..page_count {
                if section_buffer.len() - (cursor.position() as usize) < 56 {
                    break;
                }
                let page_offset = cursor.read_u64::<LittleEndian>()?;
                let page_size = cursor.read_i64::<LittleEndian>()?;
                let page_number = cursor.read_i64::<LittleEndian>()?;
                let page_decompressed_size = cursor.read_u64::<LittleEndian>()?;
                let page_compressed_size = cursor.read_u64::<LittleEndian>()?;
                let page_checksum = cursor.read_u64::<LittleEndian>()?;
                let page_crc = cursor.read_u64::<LittleEndian>()?;

                self.notifications.notify(
                    NotificationType::Warning,
                    format!(
                        "  Section '{}' page {}: CRC={:#018X}, Checksum={:#018X}, CompSize={}, DecompSize={}",
                        name, page_number, page_crc, page_checksum,
                        page_compressed_size, page_decompressed_size
                    ),
                );

                pages.push(DwgPageCrcInfo {
                    page_number,
                    offset: page_offset,
                    size: page_size,
                    decompressed_size: page_decompressed_size,
                    compressed_size: page_compressed_size,
                    checksum: page_checksum,
                    crc: page_crc,
                });
            }

            if section_name_length > 0 {
                info.section_descriptors.push(DwgSectionInfo {
                    name: name.clone(),
                    compressed_size,
                    decompressed_size,
                    encrypted,
                    hash_code,
                    encoding,
                    page_count,
                    pages,
                });
            }
        }

        self.notifications.notify(
            NotificationType::Warning,
            format!(
                "AC1021: Read {} section descriptors from section map",
                info.section_descriptors.len()
            ),
        );

        Ok(())
    }

    /// Get a decompressed page buffer from the file.
    ///
    /// Handles the Reed-Solomon + LZ77 AC21 decompression pipeline.
    fn get_page_buffer(
        &mut self,
        page_offset: u64,
        compressed_size: u64,
        uncompressed_size: u64,
        correction_factor: u64,
        block_size: usize,
    ) -> Result<Vec<u8>, DxfError> {
        self.get_page_buffer_at(
            page_offset,
            compressed_size,
            uncompressed_size,
            correction_factor,
            block_size,
        )
    }

    /// Get a decompressed page buffer from a specific file offset.
    fn get_page_buffer_at(
        &mut self,
        page_offset: u64,
        compressed_size: u64,
        uncompressed_size: u64,
        correction_factor: u64,
        block_size: usize,
    ) -> Result<Vec<u8>, DxfError> {
        let (total_size, factor, read_length) =
            ac21_page_layout(compressed_size, correction_factor, block_size)?;

        // Read encoded data from file
        self.stream
            .seek(SeekFrom::Start(AC21_FILE_HEADER_SIZE + page_offset))?;
        let mut encoded_buffer = try_zeroed_vec(read_length, "AC21 encoded page data")?;
        let bytes_read = self.stream.read(&mut encoded_buffer)?;
        if bytes_read < read_length {
            // Pad remaining with zeros
            encoded_buffer[bytes_read..].fill(0);
        }

        decode_ac21_page(
            Ac21EncodedPage::Padded(&encoded_buffer),
            total_size,
            factor,
            block_size,
            compressed_size,
            uncompressed_size,
            None,
        )
        .map(|(data, _)| data)
    }

    /// Get the merged decompressed buffer for a named section (AC21).
    ///
    /// Reads and concatenates all pages belonging to the given section,
    /// producing the complete section data ready for parsing.
    ///
    /// In failsafe mode, missing or unreadable pages are skipped and a
    /// warning notification is emitted rather than aborting the entire
    /// section read.
    ///
    /// # Arguments
    /// * `section_name` - Section name (e.g., "AcDb:Header", "AcDb:Classes")
    /// * `info` - Previously read file header info containing section descriptors
    ///
    /// # Returns
    /// The complete decompressed section buffer, or an error if the section
    /// is not found or a page cannot be read (unless in failsafe mode). In the
    /// AC18 container a section that states a length and no page is its zeros,
    /// but an error where zeros cannot make it: the header, the classes, the
    /// handles, the objects and the data store.
    pub fn get_section_buffer(
        &mut self,
        section_name: &str,
        info: &DwgFileHeaderInfo,
    ) -> Result<Vec<u8>, DxfError> {
        const NEVER_ZEROS: [&str; 5] = [
            "AcDb:Header",
            "AcDb:Classes",
            "AcDb:Handles",
            "AcDb:AcDbObjects",
            "AcDb:AcDsPrototype_1b",
        ];
        if NEVER_ZEROS.contains(&section_name) {
            Self::refuse_without_page(section_name, info)?;
        }
        self.get_section_buffer_tracking(section_name, info, SectionCoverage::Prefix(&mut []))
            .map(|(bytes, _)| bytes)
    }

    /// An error for a section that has a length and no page.
    fn refuse_without_page(section_name: &str, info: &DwgFileHeaderInfo) -> Result<(), DxfError> {
        if info.is_ac18_format {
            if let Some(section) = Self::find_section(info, section_name)
                .filter(|section| section.page_count == 0 && section.compressed_size != 0)
            {
                return Err(DxfError::Parse(format!(
                    "AC18 section '{}' of size {} has 0 page(s)",
                    section_name, section.compressed_size
                )));
            }
        }
        Ok(())
    }

    /// `get_section_buffer` for a section that zeros cannot make: one that has
    /// a length and no page is an error, and the drawing is read without it.
    fn get_paged_section_buffer(
        &mut self,
        section_name: &str,
        info: &DwgFileHeaderInfo,
    ) -> Result<Vec<u8>, DxfError> {
        if let Some(bytes) = self.checked_sections.remove(section_name) {
            return Ok(bytes);
        }
        Self::refuse_without_page(section_name, info)?;
        self.get_section_buffer(section_name, info)
    }

    /// Whether the pages of a section are taken as encrypted. The section map
    /// marks FileDepList 2 ("unknown") where other sections hold 0; without a
    /// password its pages are plain.
    fn is_encrypted(&self, section: &DwgSectionInfo) -> bool {
        section.encrypted != 0
            && !(section.encrypted == 2
                && section.name == "AcDb:FileDepList"
                && self.options.password.is_none()
                && self.decryption_key.is_none())
    }

    /// What the file holds of the four small sections that a drawing gets back
    /// as they were read, with what `document` says of each. `header` is what
    /// the header of the file stated, and `file_dep_list_mark` what the
    /// entry of FileDepList did. Also whether the file supplied that header
    /// whole, so that values nobody can check may be taken from it.
    fn read_source_parts(
        &mut self,
        info: &DwgFileHeaderInfo,
        document: &crate::document::CadDocument,
        file_dep_list_mark: u64,
        header: Option<DwgAuxHeaderRepeats>,
        first_record: Option<i64>,
    ) -> (DwgSourceParts, bool) {
        let version = document.version;
        let template = self.read_source_section("AcDb:Template", info).map(|section| {
            let header = &document.header;
            let restated = (header.template_description.clone(), header.measurement);
            DwgSourcePart { section, restated }
        });
        let file_dependencies =
            self.read_source_section("AcDb:FileDepList", info).map(|mut section| {
                if let Some(section) = &mut section {
                    section.mark = file_dep_list_mark;
                }
                DwgSourcePart { section, restated: document.file_dependencies.clone() }
            });
        let summary = self.read_source_section("AcDb:SummaryInfo", info).map(|section| {
            let restated = (document.summary_info.clone(), document.dwg_summary_times);
            DwgSourcePart { section, restated }
        });
        let free_space = self.read_source_section("AcDb:ObjFreeSpace", info);
        // Before AC1018 and in AC1021 the reader compares no checksum over the
        // header's bytes: there a changed bit of them is not told. A read as
        // stored has found it whole before it began, and needs no room to ask
        // again.
        let header_whole = header.is_some()
            && (self.stored_form || self.supplies_whole_section("AcDb:Header", info));
        let free_space = free_space.and_then(|section| {
            let Some(section) = section else {
                return Some(DwgSourcePart { section: None, restated: ((0, 0), 0) });
            };
            // Four bytes of the older formats name the place of the first
            // object record, or are zero. Any other place cannot be moved.
            if version < crate::types::DxfVersion::AC1015 {
                let place = section.bytes.get(16..20)?;
                let place = u32::from_le_bytes(place.try_into().unwrap());
                if place != 0 && first_record != Some(i64::from(place)) {
                    return None;
                }
            }
            // The section's number moves with the next free handle, so that one
            // must not come from a damaged header.
            let header = header.filter(|_| header_whole)?;
            let restated = (header.updated, header.handle_seed);
            Some(DwgSourcePart { section: Some(section), restated })
        });
        let free_space = if self.lists_empty_free_space(info) {
            let section =
                DwgStoredSection { bytes: Vec::new(), mark: 0, decrypted: false, page_size: 0, paged_to: 0 };
            Some(DwgSourcePart { section: Some(section), restated: ((0, 0), 0) })
        } else {
            free_space
        };

        let parts = DwgSourceParts {
            version,
            code_page: document.header.code_page.clone(),
            template,
            file_dependencies,
            summary,
            free_space,
        };
        (parts, header_whole)
    }

    /// A section to be written back as the file stored it: `Some(None)` where
    /// the file names no such section, and `None` where that is not certain,
    /// the file did not supply the section whole, or its pages cannot be laid
    /// out again: one is left out in the middle, or they contradict its entry.
    fn read_source_section(
        &mut self,
        name: &str,
        info: &DwgFileHeaderInfo,
    ) -> Option<Option<DwgStoredSection>> {
        if info.section_locators.contains_key(name) {
            let (bytes, paged_to) = self.read_whole_section(name, info)?;
            return Some(Some(DwgStoredSection {
                bytes,
                mark: 0,
                decrypted: false,
                page_size: 0,
                paged_to: paged_to?,
            }));
        }

        let Some(section) = Self::find_section(info, name) else {
            // Only a list of sections that is intact tells what the file lacks.
            return (!self.map_checksum_failed).then_some(None);
        };
        let mark = section.encrypted;
        let decrypted = mark != 0 && self.decryption_key.is_some();
        let pages = section.pages.len();
        let pageless = info.is_ac18_format && section.page_count == 0;
        let page_size = usize::try_from(section.decompressed_size).ok()?;
        let (bytes, paged_to) = self.read_whole_section(name, info)?;
        let paged_to = paged_to?;
        // The section is written in pages of this size up to that byte: they
        // have to be the pages it came in.
        if !pageless
            && (!(1..=MAX_DATA_PAGE_SIZE).contains(&page_size)
                || paged_to.div_ceil(page_size) != pages)
        {
            return None;
        }
        Some(Some(DwgStoredSection { bytes, mark, decrypted, page_size, paged_to }))
    }

    /// Whether the file supplies a section that it names whole: each byte
    /// comes from a page, or is a zero for which the AC18 container has none.
    ///
    /// Such zeros may be the whole section, its end or a page in its middle.
    /// The answer is no where
    ///
    /// - the file does not name the section, or its list of sections fails its
    ///   checksum. Before AC1018 the head is that list, and one that states a
    ///   number of locators outside 0 to 6 counts as failed, since the reader
    ///   does not compare its checksum;
    /// - the entry states another count of pages than it lists;
    /// - a listed page fails or is short, or in the AC18 container holds more
    ///   than the size of the section's pages, also where another page covers
    ///   what is missing;
    /// - a listed page begins elsewhere than its entry says, or at or beyond
    ///   the section's stated end;
    /// - a page is listed twice, or two pages overlap;
    /// - what the reading so far has left of the caller's limits does not allow
    ///   the section to be read once more.
    ///
    /// Nothing is reported or kept, and what the reading is charged is given
    /// back. A checksum that the reader does not compare is not asked: that
    /// of an encrypted page, and those of the pages of AC1021 but for
    /// AuxHeader's.
    ///
    /// For AuxHeader the answer is no also where the file lists no page for
    /// some of its bytes, or where what it states of the section contradicts
    /// itself; see [`Self::read_aux_header_section`].
    pub(crate) fn supplies_whole_section(&mut self, name: &str, info: &DwgFileHeaderInfo) -> bool {
        let charged = self.decompressed_bytes_used;
        let whole = self.read_whole_section(name, info).is_some();
        self.decompressed_bytes_used = charged;
        whole
    }

    /// A section that `supplies_whole_section` holds for, with up to which
    /// byte pages gave it, if none is left out before that byte. Its bytes are
    /// charged.
    fn read_whole_section(
        &mut self,
        name: &str,
        info: &DwgFileHeaderInfo,
    ) -> Option<(Vec<u8>, Option<usize>)> {
        // What is wrong with a section is reported where the drawing is read
        // from it.
        let notifications = std::mem::take(&mut self.notifications);
        let diagnostics = std::mem::take(&mut self.pending_diagnostics);
        let whole = self.read_whole_section_reporting(name, info);
        self.notifications = notifications;
        self.pending_diagnostics = diagnostics;
        whole
    }

    fn read_whole_section_reporting(
        &mut self,
        name: &str,
        info: &DwgFileHeaderInfo,
    ) -> Option<(Vec<u8>, Option<usize>)> {
        let (size, paged_to) = if let Some(&(_, size)) = info.section_locators.get(name) {
            let size = usize::try_from(size).ok()?;
            (size, Some(size))
        } else {
            let section = Self::find_section(info, name)?;
            (usize::try_from(section.compressed_size).ok()?, self.listed_extent(section, info.is_ac18_format)?)
        };
        // A page left out stands for zeros, which no AuxHeader is.
        if SectionCoverage::Pages.is_strict(name) && paged_to != Some(size) {
            return None;
        }
        let (bytes, page_failed) =
            self.get_section_buffer_tracking(name, info, SectionCoverage::Pages).ok()?;
        (!page_failed && bytes.len() == size).then_some((bytes, paged_to))
    }

    /// Up to which byte the entry of a section lists pages, with `Some(None)`
    /// where it leaves one out before the last. `None` where the list
    /// contradicts itself: another count of pages is stated, one is listed
    /// twice, or one begins at or beyond the section's end or within another.
    fn listed_extent(
        &mut self,
        section: &DwgSectionInfo,
        is_ac18_format: bool,
    ) -> Option<Option<usize>> {
        let size = section.compressed_size;
        let count = section.pages.len();
        if section.page_count != count as u64 {
            return None;
        }
        // The list is as long as the file says, and charged as the section is.
        let bytes = count.checked_mul(size_of::<u64>())?;
        self.charge_decompressed_bytes(bytes, "section page list").ok()?;
        let mut listed: Vec<u64> = Vec::new();
        listed.try_reserve_exact(count).ok()?;

        // The page map is asked for the low 32 bits of a page's number, and for
        // the whole of it where the page is AuxHeader's.
        let whole = SectionCoverage::Pages.is_strict(&section.name);
        let key = |number: i64| if whole { number as u64 } else { number as u32 as u64 };
        listed.extend(section.pages.iter().map(|page| key(page.page_number)));
        listed.sort_unstable();
        if listed.windows(2).any(|pair| pair[0] == pair[1]) {
            return None;
        }

        listed.clear();
        listed.extend(section.pages.iter().map(|page| page.offset));
        listed.sort_unstable();
        if listed.last().is_some_and(|&last| last >= size) {
            return None;
        }
        if !is_ac18_format {
            // The reading puts these pages one behind the other, and holds
            // each to its place.
            return Some(usize::try_from(size).ok());
        }
        let (mut end, mut contiguous) = (0, true);
        for offset in listed {
            if offset < end {
                return None;
            }
            contiguous &= offset == end;
            end = offset.checked_add(section.decompressed_size)?;
        }
        Some(if contiguous { usize::try_from(end.min(size)).ok() } else { None })
    }

    #[cfg(test)]
    fn read_aux_header(
        &mut self,
        info: &DwgFileHeaderInfo,
        version: crate::types::DxfVersion,
    ) -> Option<DwgAuxHeaderValues> {
        self.read_aux_header_section(info, version).map(|(values, _)| values).ok()
    }

    /// The save values of the AuxHeader section, which need its bytes through
    /// the last save count, and the section itself when it is whole: it has
    /// the length of the format's layout, by its declaration too, the file
    /// supplied every byte of it, and none of its pages failed.
    ///
    /// Bytes do not count as supplied where the file contradicts itself:
    ///
    /// - before AC1018, those from where another part begins;
    /// - from AC1018 on, those of a page beyond the length that the section
    ///   map states for it, those that a later page should replace and is too
    ///   short to, and zeros for which no page is listed;
    /// - in AC1021, those of a page whose stated checksum or CRC is not its
    ///   own, whose number the page map does not have, whole and above zero,
    ///   or which that map puts before the first; and all of a section that is
    ///   marked as encrypted in a file without a key.
    ///
    /// AC1021 has checksums for its two maps that nothing here compares, so
    /// damage they would tell of does not count as a failure.
    ///
    /// Where the values or the section are not there, the reason is, in words.
    fn read_aux_header_section(
        &mut self,
        info: &DwgFileHeaderInfo,
        version: crate::types::DxfVersion,
    ) -> Result<(DwgAuxHeaderValues, Result<Vec<u8>, &'static str>), &'static str> {
        const NAME: &str = "AcDb:AuxHeader";
        const NOT_SUPPLIED: &str = "the file does not supply its save counts, or contradicts itself about them; a save writes a new one";
        if version < crate::types::DxfVersion::AC1015 {
            return Err("this format's second header is not read");
        }
        let mut supplied = [false; AUX_HEADER_LONG_PREFIX + AUX_HEADER_TRAILER];
        let required = AUX_HEADER_SHORT_PREFIX + 3 * aux_header_release_extra(version);
        let supplied = &mut supplied[..required + AUX_HEADER_TRAILER];
        let declared = match info.section_locators.get(NAME) {
            Some(&(_, size)) => u64::try_from(size).ok(),
            None => Self::find_section(info, NAME).map(|section| section.compressed_size),
        };
        // The first refusal of the whole read is kept; another part can have
        // met the limit before.
        let earlier_refusal = self.budget_refusal.take();
        let read =
            self.get_section_buffer_tracking(NAME, info, SectionCoverage::Prefix(supplied));
        let no_room = self.budget_refusal.is_some();
        self.budget_refusal = earlier_refusal.or(self.budget_refusal.take());
        let (buf, page_failed) = read.map_err(|_unread| {
            if no_room {
                "the limit on unpacked bytes leaves no room for it; a save writes a new one"
            } else {
                NOT_SUPPLIED
            }
        })?;
        let (prefix, trailer) = supplied.split_at(required);
        if !prefix.iter().all(|&present| present) {
            return Err(if declared.is_some_and(|declared| declared < required as u64) {
                "it is too short to hold the save counts of a second header; a save writes a new one"
            } else {
                NOT_SUPPLIED
            });
        }
        let values = parse_aux_header(&buf, version)
            .ok_or("it does not hold what a second header does; a save writes a new one")?;
        let whole = if declared != Some(supplied.len() as u64) {
            Err("it is not as long as a second header of this format; a save writes a new one with its save counts")
        } else if page_failed || buf.len() != supplied.len() || !trailer.iter().all(|&present| present) {
            Err("the file does not supply all of it, or contradicts itself about it; a save writes a new one with its save counts")
        } else {
            Ok(buf)
        };
        Ok((values, whole))
    }

    /// The entry of the XrefManifest section, if the file names one that a save
    /// gives back, or why a save cannot. The one place that tells the two
    /// apart, by the entry and its list of pages. Whether the bytes are there,
    /// and all pages that the entry states, is not asked here.
    fn carried_xref_manifest(
        info: &DwgFileHeaderInfo,
        version: crate::types::DxfVersion,
    ) -> Result<Option<&DwgSectionInfo>, &'static str> {
        use super::file_headers::section_definition::{
            ac21_section_info, names::XREF_MANIFEST, AC18_XREF_MANIFEST_PAGE_SIZE,
        };

        let mut matching = info.section_descriptors.iter().filter(|s| s.name == XREF_MANIFEST);
        let Some(section) = matching.next() else {
            return Ok(None);
        };
        if matching.next().is_some() {
            return Err("a list of referenced files, which the file names more than once");
        }
        let supported = if info.is_ac18_format {
            section.encoding == 2
                && section.decompressed_size == AC18_XREF_MANIFEST_PAGE_SIZE as u64
        } else {
            version == crate::types::DxfVersion::AC1021
                && Some(section.encoding) == ac21_section_info::encoding(XREF_MANIFEST)
                && Some(section.decompressed_size) == ac21_section_info::page_size(XREF_MANIFEST)
                && Some(section.hash_code) == ac21_section_info::hash_code(XREF_MANIFEST).map(u64::from)
        };
        if !supported || section.encrypted != 0 || section.compressed_size == 0 {
            return Err("a list of referenced files that is stored in a way this library does not write");
        }
        let complete = section.page_count == section.pages.len() as u64;
        if info.is_ac18_format && complete && Self::leaves_out_more_than_its_end(section) {
            return Err("a list of referenced files without its pages of zeros, a layout this library does not write");
        }
        Ok(Some(section))
    }

    /// Whether the list of pages of an AC18 section has none for zeros other
    /// than those of its last page, the only one that is part of a page. A list
    /// with as many pages as the section needs leaves none out, whatever places
    /// it gives them: where the pages lie is for the reading of them.
    fn leaves_out_more_than_its_end(section: &DwgSectionInfo) -> bool {
        let count = section.pages.len() as u64;
        let page_size = section.decompressed_size;
        count < section.compressed_size.div_ceil(page_size)
            && (count == 0
                || count != section.compressed_size / page_size
                || section.pages.iter().zip(0u64..).any(|(page, index)| page.offset != index * page_size))
    }

    fn read_xref_manifest(
        &mut self,
        info: &DwgFileHeaderInfo,
        version: crate::types::DxfVersion,
    ) -> Option<DwgXrefManifest> {
        use super::file_headers::section_definition::{
            names::XREF_MANIFEST, AC18_XREF_MANIFEST_PAGE_SIZE,
        };

        let section = Self::carried_xref_manifest(info, version).ok()??;
        if section.pages.is_empty() || section.page_count != section.pages.len() as u64 {
            return None;
        }
        let size = usize::try_from(section.compressed_size).ok()?;

        // The AC18 writer omits an all-zero final partial page. Recognize
        // that layout only after a contiguous run of full page descriptors;
        // an absent or failed listed page must not pass as a sparse tail.
        let full_pages = size / AC18_XREF_MANIFEST_PAGE_SIZE;
        let sparse_tail = info.is_ac18_format
            && size % AC18_XREF_MANIFEST_PAGE_SIZE != 0
            && section.pages.len() == full_pages
            && section.pages.iter().enumerate().all(|(i, page)| {
                page.offset == (i * AC18_XREF_MANIFEST_PAGE_SIZE) as u64
            });
        let required = if sparse_tail {
            full_pages * AC18_XREF_MANIFEST_PAGE_SIZE
        } else {
            size
        };
        let mut supplied = Vec::new();
        let coverage = SectionCoverage::Whole { required, supplied: &mut supplied };
        let (bytes, page_failed) = self.get_section_buffer_tracking(XREF_MANIFEST, info, coverage).ok()?;
        if page_failed || bytes.len() != size || !supplied.into_iter().all(|present| present) {
            return None;
        }
        Some(DwgXrefManifest { source_version: version, bytes })
    }

    /// Where the first other part begins, at or behind `start`, that the head
    /// of a file before AC1018 gives a place and a length. It is asked by the
    /// head's own rows: parts without a name share one key in
    /// `section_locators`, and the place of the objects there is inferred and
    /// may run across other sections.
    fn next_stated_part(&self, section_name: &str, start: i64) -> Option<i64> {
        let listed = &self.listed_parts;
        listed
            .entries
            .iter()
            .zip(&listed.places)
            .filter(|(part, _)| (1..=i32::MAX as u64).contains(&part.length))
            .map(|(part, &place)| (part, i64::from(place)))
            .filter(|&(part, place)| {
                // The section's own row, and not another row of its name.
                let own = place == start
                    && matches!(&part.id, DwgPartId::Name(name) if name == section_name);
                place >= start && !own
            })
            .map(|(_, place)| place)
            .min()
    }

    /// Assemble the section and optionally mark which bytes of its prefix
    /// came from the file. Report page failures separately: an overlapping
    /// page can leave complete coverage even when another page failed.
    fn get_section_buffer_tracking(
        &mut self,
        section_name: &str,
        info: &DwgFileHeaderInfo,
        mut coverage: SectionCoverage<'_>,
    ) -> Result<(Vec<u8>, bool), DxfError> {
        if self.map_checksum_failed && coverage.is_tracked() {
            // The maps give every section its identity and location. A
            // valid data page cannot establish those after a map failed.
            return Err(DxfError::Parse("DWG section provenance requires intact maps".into()));
        }
        let failsafe = self.options.failsafe;
        let track_supplied = coverage.is_tracked();
        let strict = coverage.is_strict(section_name);
        let max_section = self.options.section_size_limit();
        let perf = std::env::var_os("PERF").is_some();
        let started = web_time::Instant::now();

        // ── AC15 path: direct read from section locators ──
        // If we have section_locators (AC15 format), read raw bytes
        // directly from the file at the recorded offset.
        if !info.section_locators.is_empty() {
            if let Some(&(offset, size)) = info.section_locators.get(section_name) {
                let supplied = coverage.prepare()?;
                if offset < 0 || size <= 0 {
                    return Err(DxfError::Parse(format!(
                        "Section '{}' has invalid locator offset/size ({offset}, {size})",
                        section_name
                    )));
                }
                let requested_size = usize::try_from(size).map_err(|_out_of_range| {
                    DxfError::Parse(format!(
                        "Section '{}' size {} does not fit in memory",
                        section_name, size
                    ))
                })?;
                // The section is stored uncompressed in the file, so only
                // what the file holds past the offset can be read.
                let file_len = self.stream.seek(SeekFrom::End(0))?;
                let available = file_len.saturating_sub(offset as u64);
                if !failsafe && !track_supplied && requested_size as u64 > available {
                    return Err(DxfError::Parse(format!(
                        "Section '{}' size {} runs past the end of the file",
                        section_name, requested_size
                    )));
                }
                self.stream.seek(SeekFrom::Start(offset as u64))?;
                let read_size = requested_size.min(available as usize);
                self.charge_decompressed_bytes(
                    read_size,
                    format_args!("AC15 section '{}'", section_name),
                )?;
                let mut buf =
                    try_zeroed_vec(read_size, format_args!("AC15 section '{}'", section_name))?;
                if failsafe {
                    let mut filled = 0usize;
                    let mut read_error = None;
                    while filled < buf.len() {
                        match self.stream.read(&mut buf[filled..]) {
                            Ok(0) => break,
                            Ok(count) => filled += count,
                            Err(error) => {
                                read_error = Some(error);
                                break;
                            }
                        }
                    }
                    if filled != requested_size || read_error.is_some() {
                        let detail =
                            read_error
                                .map(|error| error.to_string())
                                .unwrap_or_else(|| {
                                    format!(
                                        "unexpected end of file after {} of {} bytes",
                                        filled, requested_size
                                    )
                                });
                        buf.truncate(filled);
                        self.notifications.notify(
                            NotificationType::Warning,
                            format!(
                                "Failsafe: truncated AC15 section '{}' at byte {}: {}",
                                section_name,
                                offset.saturating_add(filled as i64),
                                detail
                            ),
                        );
                        self.report_section_diagnostic(
                            "section-read-truncated",
                            section_name,
                            Some(offset.saturating_add(filled as i64) as u64),
                            format!(
                                "AC15 section read stopped after {} of {} bytes: {}",
                                filled, requested_size, detail
                            ),
                        );
                    }
                } else if !track_supplied {
                    self.stream.read_exact(&mut buf)?;
                } else {
                    let filled = read_supplied_page(&mut self.stream, &mut buf)?;
                    buf.truncate(filled);
                }
                if perf {
                    diagnostic!(
                        "[perf] dwg-section name={} format=ac15 time={:.1}ms bytes={}",
                        section_name,
                        started.elapsed().as_secs_f64() * 1000.0,
                        buf.len(),
                    );
                }
                let own = match self.next_stated_part(section_name, offset) {
                    Some(next) if strict => buf.len().min((next - offset) as usize),
                    _ => buf.len(),
                };
                mark_supplied(supplied, 0, own);
                let runs_over = own < buf.len();
                return Ok((buf, runs_over));
            }
            return Err(DxfError::Parse(format!(
                "Section '{}' not found in AC15 locator records",
                section_name
            )));
        }

        // ── AC18 path: page-based with LZ77 AC18 compression ──
        if info.is_ac18_format {
            let result = self.get_section_buffer_ac18(section_name, info, coverage);
            if perf {
                diagnostic!(
                    "[perf] dwg-section name={} format=ac18 time={:.1}ms bytes={}",
                    section_name,
                    started.elapsed().as_secs_f64() * 1000.0,
                    result.as_ref().map_or(0, |(bytes, _)| bytes.len()),
                );
            }
            return result;
        }

        // ── AC21 path: page-based section descriptors ──
        // Find the section descriptor
        let section = info
            .section_descriptors
            .iter()
            .find(|s| s.name == section_name)
            .ok_or_else(|| {
                DxfError::Parse(format!("Section '{}' not found in file", section_name))
            })?;

        let encrypted = self.is_encrypted(section);
        if encrypted && self.decryption_key.is_none() {
            self.ensure_decryption_key(info)?;
        }

        if strict && encrypted && self.decryption_key.is_none() {
            // Marked as encrypted in a file that holds no key: nobody can say
            // what its bytes are.
            return Err(DxfError::Decryption(format!(
                "Section '{section_name}' is encrypted but no decryption key is available"
            )));
        }
        // A page of AuxHeader that fails is missing at its own place in every
        // read. What it costs is told with the section.
        let recovering = failsafe;
        let failsafe = failsafe || (strict && matches!(coverage, SectionCoverage::Prefix(_)));

        // Field 0x00 ("Data size") holds the total section data size.
        // Field 0x08 ("Max size") is the page partition size per spec §5.4.
        // We truncate to the total data size, not the page size.
        // Check the section size and every page size before any page is read, so that
        // neither strict nor failsafe mode allocates an unchecked size.
        let total_size = size_from_file(
            format_args!("AC21 section '{}' size", section_name),
            section.compressed_size,
            0..=max_section,
        )?;
        let mut page_total = 0u64;
        for page in &section.pages {
            size_from_file(
                format_args!(
                    "AC21 section '{}' page {} decompressed size",
                    section_name, page.page_number
                ),
                page.decompressed_size,
                0..=MAX_DATA_PAGE_SIZE,
            )?;
            size_from_file(
                format_args!(
                    "AC21 section '{}' page {} compressed size",
                    section_name, page.page_number
                ),
                page.compressed_size,
                0..=MAX_DATA_PAGE_SIZE,
            )?;
            page_total = page_total.saturating_add(page.decompressed_size);
        }
        let page_total = size_from_file(
            format_args!("AC21 section '{}' page total", section_name),
            page_total,
            0..=max_section,
        )?;
        // Charge the larger of the declared section size and the sum of its
        // pages, so a section that declares padding is still budgeted.
        self.charge_decompressed_bytes(
            total_size.max(page_total),
            format_args!("AC21 section '{}'", section_name),
        )?;
        let supplied = coverage.prepare()?;
        // The pages append at most `page_total` bytes, so reserve that once,
        // fallibly: later `extend_from_slice`/`resize` calls cannot reallocate
        // (and so cannot hit the aborting allocator path) within this capacity.
        let mut result =
            try_vec_with_capacity(page_total, format_args!("AC21 section '{}'", section_name))?;

        // encoding=1 (stored): contiguous data followed by non-interleaved RS
        // parity. Reading only the payload deliberately skips that parity.
        // encoding=4 (compressed): data is LZ77-compressed then RS-encoded with RS(255,251).
        // System pages (page map, section map) use RS(255,239) per §5.3,
        // but those are decoded separately in read_page_map_ac21 / read_section_map_ac21.
        let encoding = section.encoding;
        let block_size: usize = 251;

        enum PagePayload {
            Ready(Vec<u8>),
            Encoded {
                bytes: Vec<u8>,
                total_size: usize,
                factor: usize,
                compressed_size: u64,
                uncompressed_size: u64,
            },
            Failed(String),
        }
        struct PreparedPage {
            number: i64,
            offset: u64,
            fill_size: usize,
            packed_size: u64,
            sums: Option<Ac21PageSums>,
            payload: PagePayload,
        }

        // File seeks stay ordered; CPU-heavy Reed-Solomon and LZ77 work runs
        // concurrently in bounded batches. This keeps peak memory near
        // `result + 2 * worker pages` instead of retaining encoded and decoded
        // copies of the whole section at once.
        let batch_pages = worker_count().saturating_mul(2);
        let mut skipped_pages = 0u32;
        let mut incomplete_page = false;
        for page_batch in section.pages.chunks(batch_pages) {
            let mut prepared = Vec::with_capacity(page_batch.len());
            for page in page_batch {
                let fill_size = page.decompressed_size as usize;
                let record = if strict {
                    let own = self.numbered_pages.get(&page.page_number);
                    own.filter(|&&(at, _)| at >= 0 && page.page_number > 0)
                } else {
                    info.page_records.get(&(page.page_number as i32))
                };
                let payload = match record {
                    Some(&(page_offset, page_size)) if encoding == 1 => {
                        let read = (|| -> Result<Vec<u8>, DxfError> {
                            self.stream.seek(SeekFrom::Start(
                                AC21_FILE_HEADER_SIZE + page_offset as u64,
                            ))?;
                            let mut bytes = try_zeroed_vec(
                                fill_size,
                                format_args!("AC21 page {}", page.page_number),
                            )?;
                            if track_supplied {
                                // The stored payload ends before its parity
                                // and padding, even if the output claims more.
                                let limit = fill_size
                                    .min(page.compressed_size as usize)
                                    .min(page_size.max(0) as usize);
                                let read =
                                    read_supplied_page(&mut self.stream, &mut bytes[..limit])?;
                                bytes.truncate(read);
                            } else {
                                self.stream.read_exact(&mut bytes)?;
                            }
                            if encrypted {
                                if let Some(key) = &self.decryption_key {
                                    let mut rc4 = crate::io::dwg::security::Rc4::new(key);
                                    rc4.apply(&mut bytes);
                                } else {
                                    return Err(DxfError::Decryption(format!(
                                        "Section '{}' is encrypted but no decryption key is available",
                                        section_name
                                    )));
                                }
                            }
                            Ok(bytes)
                        })();
                        match read {
                            Ok(bytes) => PagePayload::Ready(bytes),
                            Err(error) if failsafe => PagePayload::Failed(error.to_string()),
                            Err(error) => return Err(error),
                        }
                    }
                    Some(&(page_offset, page_size)) => {
                        match ac21_page_layout(page.compressed_size, 1, block_size) {
                            Ok((total_size, factor, read_length)) => {
                                let read = (|| -> Result<Vec<u8>, DxfError> {
                                    self.stream.seek(SeekFrom::Start(
                                        AC21_FILE_HEADER_SIZE + page_offset as u64,
                                    ))?;
                                    let mut bytes = try_zeroed_vec(
                                        read_length,
                                        format_args!("AC21 page {}", page.page_number),
                                    )?;
                                    if track_supplied {
                                        let limit = read_length.min(page_size.max(0) as usize);
                                        let read =
                                            read_supplied_page(&mut self.stream, &mut bytes[..limit])?;
                                        bytes.truncate(read);
                                    } else {
                                        let read = self.stream.read(&mut bytes)?;
                                        bytes[read..].fill(0);
                                    }
                                    Ok(bytes)
                                })();
                                match read {
                                    Ok(bytes) => PagePayload::Encoded {
                                        bytes,
                                        total_size,
                                        factor,
                                        compressed_size: page.compressed_size,
                                        uncompressed_size: page.decompressed_size,
                                    },
                                    Err(error) if failsafe => {
                                        PagePayload::Failed(error.to_string())
                                    }
                                    Err(error) => return Err(error),
                                }
                            }
                            Err(error) if failsafe => PagePayload::Failed(error.to_string()),
                            Err(error) => return Err(error),
                        }
                    }
                    None if failsafe => PagePayload::Failed(format!(
                        "page {} not found in page map",
                        page.page_number
                    )),
                    None => {
                        return Err(DxfError::Parse(format!(
                            "Page {} not found in page map",
                            page.page_number
                        )))
                    }
                };
                prepared.push(PreparedPage {
                    number: page.page_number,
                    offset: page.offset,
                    fill_size,
                    packed_size: page.compressed_size,
                    // What these cover in an encrypted page is not settled.
                    sums: (strict && !encrypted)
                        .then_some(Ac21PageSums { checksum: page.checksum, crc: page.crc }),
                    payload,
                });
            }

            let key_ref = if encrypted {
                self.decryption_key.as_deref()
            } else {
                None
            };
            let decoded = map_ordered(prepared, |page| {
                // Without a stated CRC the packed bytes are not looked at.
                let stated = page.sums.as_ref().filter(|sums| sums.crc != 0);
                let packed_right = stated.is_none_or(|sums| match &page.payload {
                    PagePayload::Ready(bytes) => sums.match_packed(bytes, page.packed_size),
                    PagePayload::Encoded { bytes, total_size, factor, .. } => {
                        let size = (page.packed_size as usize).min(*total_size);
                        try_zeroed_vec(size, "AC21 packed page data").is_ok_and(|mut data| {
                            let len = deinterleave_supplied(bytes, &mut data, *factor, block_size);
                            sums.match_packed(&data[..len], page.packed_size)
                        })
                    }
                    PagePayload::Failed(_) => false,
                });
                let data = match page.payload {
                    PagePayload::Ready(bytes) => {
                        let len = bytes.len();
                        Ok((bytes, len))
                    }
                    PagePayload::Encoded {
                        bytes,
                        total_size,
                        factor,
                        compressed_size,
                        uncompressed_size,
                    } => decode_ac21_page(
                        if track_supplied {
                            Ac21EncodedPage::OnDisk(&bytes)
                        } else {
                            Ac21EncodedPage::Padded(&bytes)
                        },
                        total_size,
                        factor,
                        block_size,
                        compressed_size,
                        uncompressed_size,
                        key_ref,
                    )
                    .map_err(|error| error.to_string()),
                    PagePayload::Failed(error) => Err(error),
                };
                let data = data.map(|(mut data, present)| match &page.sums {
                    Some(sums) => {
                        data.truncate(present);
                        data.resize(page.fill_size, 0);
                        let right = packed_right && sums.match_unpacked(&data);
                        (data, if right { present } else { 0 })
                    }
                    None => (data, present),
                });
                (page.number, page.offset, page.fill_size, data)
            });

            for (page_number, offset, fill_size, page_result) in decoded {
                match page_result {
                    Ok((page_data, present)) => {
                        let start = result.len();
                        if track_supplied {
                            incomplete_page |= offset != start as u64 || present < fill_size;
                            if offset == start as u64 {
                                mark_supplied(
                                    supplied,
                                    start,
                                    present.min(total_size.saturating_sub(start)),
                                );
                            }
                        }
                        result.extend_from_slice(&page_data);
                        if track_supplied && page_data.len() < fill_size {
                            result.resize(start + fill_size, 0);
                        }
                    }
                    Err(error) => {
                        skipped_pages += 1;
                        if recovering {
                            self.notifications.notify(
                                NotificationType::Error,
                                format!(
                                    "Failsafe: skipped corrupt page {} in section '{}': {}",
                                    page_number, section_name, error
                                ),
                            );
                        }
                        result.resize(result.len() + fill_size, 0);
                    }
                }
            }
        }

        if recovering && skipped_pages > 0 {
            self.notifications.notify(
                NotificationType::Warning,
                format!(
                    "Failsafe: {} of {} pages skipped in section '{}'",
                    skipped_pages,
                    section.pages.len(),
                    section_name
                ),
            );
        }

        // Truncate to the declared section size (last page may be padded)
        result.truncate(total_size);

        if perf {
            diagnostic!(
                "[perf] dwg-section name={} format=ac21 time={:.1}ms bytes={} pages={}",
                section_name,
                started.elapsed().as_secs_f64() * 1000.0,
                result.len(),
                section.pages.len(),
            );
        }
        Ok((result, incomplete_page || skipped_pages != 0))
    }

    /// Get the merged decompressed buffer for a named section (AC18).
    ///
    /// Reads data pages for the given section, XOR-unmasks their 32-byte
    /// headers, and decompresses the LZ77 AC18 data.
    fn get_section_buffer_ac18(
        &mut self,
        section_name: &str,
        info: &DwgFileHeaderInfo,
        mut coverage: SectionCoverage<'_>,
    ) -> Result<(Vec<u8>, bool), DxfError> {
        let recovering = self.options.failsafe;
        let check_pages = matches!(coverage, SectionCoverage::Pages);
        let strict = coverage.is_strict(section_name);
        // As for the pages of AC1021.
        let failsafe = recovering || (strict && matches!(coverage, SectionCoverage::Prefix(_)));
        let max_section = self.options.section_size_limit();
        let section = info
            .section_descriptors
            .iter()
            .find(|s| s.name == section_name)
            .ok_or_else(|| {
                DxfError::Parse(format!("Section '{}' not found in AC18 file", section_name))
            })?;

        let encrypted = self.is_encrypted(section);
        if encrypted && self.decryption_key.is_none() {
            self.ensure_decryption_key(info)?;
        }

        // compressed_size field actually holds the total uncompressed section data size
        let total_size = size_from_file(
            format_args!("AC18 section '{}' size", section_name),
            section.compressed_size,
            0..=max_section,
        )?;
        let is_compressed = section.encoding == 2;
        let max_page_size = size_from_file(
            format_args!("AC18 section '{}' page size", section_name),
            section.decompressed_size,
            0..=MAX_DATA_PAGE_SIZE,
        )?;
        // The section is its pages: a declared size they cannot hold is a
        // corrupt header, while a large drawing legitimately spans many pages.
        // Count the page descriptors actually parsed: the declared count is file
        // data, and -1 reads as u64::MAX, which would lift this bound entirely.
        // Pages of zeros are not stored, and each page is placed at its own
        // offset with the gaps zero-filled, so a sparse section reaches as far
        // as its furthest page. The section size limit and the decompressed budget
        // still bound the allocation.
        let page_count = section.pages.len();
        let furthest_page_end = section
            .pages
            .iter()
            .map(|page| {
                usize::try_from(page.offset)
                    .unwrap_or(usize::MAX)
                    .saturating_add(max_page_size)
            })
            .max()
            .unwrap_or(0);
        let page_capacity = page_count
            .saturating_mul(max_page_size)
            .max(furthest_page_end);
        // A section that states no page at all is stored as zeros.
        if total_size > page_capacity && section.page_count != 0 {
            // Some AC1032 writers include a small amount of section padding in the
            // declared size, beyond the sum of the parsed page capacities. Keep the
            // bounded allocation and zero-filled tail, while rejecting a declaration
            // that is clearly unrelated to the pages it names.
            let hard_limit = page_capacity.saturating_mul(2);
            if page_capacity == 0 || total_size > hard_limit {
                return Err(DxfError::Parse(format!(
                    "AC18 section '{}' size {} exceeds its {} page(s) of {} bytes",
                    section_name, total_size, page_count, max_page_size
                )));
            }
            self.notifications.notify(
                NotificationType::Warning,
                format!(
                    "AC18 section '{}' declared size {} is slightly larger than its {} page(s) of {} bytes; retaining the bounded section",
                    section_name, total_size, page_count, max_page_size
                ),
            );
        }

        self.charge_decompressed_bytes(
            total_size,
            format_args!("AC18 section '{}'", section_name),
        )?;
        let supplied = coverage.prepare()?;
        let mut result =
            try_zeroed_vec(total_size, format_args!("AC18 section '{}'", section_name))?;
        let batch_pages = worker_count().saturating_mul(2);
        let mut skipped_pages = 0usize;
        let mut incomplete_page = false;

        for page_batch in section.pages.chunks(batch_pages) {
            let mut prepared = Vec::with_capacity(page_batch.len());
            for page in page_batch {
                let page_number = page.page_number as i32;
                let page_result = (|| {
                    let &(page_file_offset, page_total_size) =
                        info.page_records.get(&page_number).ok_or_else(|| {
                            DxfError::Parse(format!(
                                "AC18 page {} not found in page records for section '{}'",
                                page_number, section_name
                            ))
                        })?;
                    if page_file_offset < 0 {
                        return Err(DxfError::Parse(format!(
                            "AC18 page {} has a negative file offset {}",
                            page_number, page_file_offset
                        )));
                    }

                    self.stream.seek(SeekFrom::Start(page_file_offset as u64))?;

                    // Read 32-byte data section header (XOR-masked)
                    let mut header = [0u8; 32];
                    self.stream.read_exact(&mut header)?;

                    // XOR unmask using the page's file position
                    apply_mask(&mut header, page_file_offset as u64);

                    // Parse header fields
                    let mut hcursor = Cursor::new(&header[..]);
                    let _section_type = hcursor.read_i32::<LittleEndian>()?;
                    let _section_id = hcursor.read_i32::<LittleEndian>()?;
                    let data_compressed_size = hcursor.read_i32::<LittleEndian>()?;
                    let _page_size = hcursor.read_i32::<LittleEndian>()?;
                    let data_offset = hcursor.read_i64::<LittleEndian>()?;
                    if data_compressed_size <= 0 || data_compressed_size > 10_000_000 {
                        return Err(DxfError::Parse(format!(
                            "invalid compressed size {}",
                            data_compressed_size
                        )));
                    }
                    if data_offset < 0 {
                        return Err(DxfError::Parse(format!(
                            "negative destination offset {}",
                            data_offset
                        )));
                    }

                    // Read compressed data
                    let mut compressed = try_zeroed_vec(
                        data_compressed_size as usize,
                        format_args!("AC18 page {} compressed data", page_number),
                    )?;
                    self.stream.read_exact(&mut compressed)?;
                    // Header checksum at 0x18 (its header with that field as
                    // zero, seeded with the data checksum), data checksum at
                    // 0x1C (the stored data, seed 0).
                    let stored_header = u32::from_le_bytes(header[0x18..0x1C].try_into().unwrap());
                    let stored_data = u32::from_le_bytes(header[0x1C..0x20].try_into().unwrap());
                    let computed_data = adler32_checksum(0, &compressed);
                    let mut zeroed = header;
                    zeroed[0x18..0x1C].fill(0);
                    let computed_header = adler32_checksum(stored_data, &zeroed);
                    let checksums = [stored_header, computed_header, stored_data, computed_data];
                    if encrypted {
                        if let Some(key) = &self.decryption_key {
                            let mut rc4 = crate::io::dwg::security::Rc4::new(key);
                            rc4.apply(&mut compressed);
                        } else {
                            return Err(DxfError::Decryption(format!(
                                "Section '{}' is encrypted but no decryption key is available",
                                section_name
                            )));
                        }
                    }

                    let mut supplied_input = (page_total_size - 32).max(0) as usize;
                    // The section map states the page's length too, in 32
                    // bits. A zero states none.
                    let listed = page.compressed_size as i32;
                    if strict && listed != 0 {
                        supplied_input = supplied_input.min(listed.max(0) as usize);
                    }
                    Ok((data_offset as usize, compressed, checksums, supplied_input))
                })();

                match page_result {
                    Ok((offset, data, checksums, supplied_input)) => {
                        // An encrypted page's checksums are not checked: what
                        // they cover is not settled for that layout.
                        if !encrypted {
                            let at = info
                                .page_records
                                .get(&page_number)
                                .map(|&(offset, _)| offset as u64);
                            let name = format!("AC18 section '{section_name}' page {page_number}");
                            self.check_page_checksum(&name, at, checksums[0], checksums[1]);
                            self.check_page_checksum(&name, at, checksums[2], checksums[3]);
                        }
                        let checksums_match = encrypted
                            || (checksums[0] == checksums[1] && checksums[2] == checksums[3]);
                        incomplete_page |=
                            !checksums_match || (check_pages && offset as u64 != page.offset);
                        let backed = (check_pages || offset < supplied.len()) && checksums_match;
                        let supplied_input = backed.then_some(supplied_input.min(data.len()));
                        prepared.push((offset, data, supplied_input));
                    }
                    Err(error) if failsafe => {
                        skipped_pages += 1;
                        if strict {
                            // Nor does an earlier page fill in for one that
                            // cannot be read: it holds nothing at the place
                            // the section map gives it.
                            let place = usize::try_from(page.offset).unwrap_or(usize::MAX);
                            prepared.push((place, Vec::new(), None));
                        }
                        let page_offset = info
                            .page_records
                            .get(&page_number)
                            .and_then(|(offset, _)| (*offset >= 0).then_some(*offset as u64));
                        if recovering {
                            self.notifications.notify(
                                NotificationType::Warning,
                                format!(
                                    "Failsafe: skipped corrupt AC18 page {} in section '{}': {}",
                                    page_number, section_name, error
                                ),
                            );
                        }
                        self.report_section_diagnostic(
                            "section-page-skipped",
                            section_name,
                            page_offset,
                            format!(
                                "AC18 page {} skipped while reading section '{}': {}",
                                page_number, section_name, error
                            ),
                        );
                    }
                    Err(error) => return Err(error),
                }
            }

            // One byte more tells a page that holds more than its size.
            let unpack_to = max_page_size + usize::from(check_pages);
            let decoded = map_ordered(prepared, |(dst_start, compressed, supplied_input)| {
                let (decompressed, backed) = match (is_compressed, supplied_input) {
                    // Stands for a page that cannot be read.
                    _ if compressed.is_empty() => (compressed, 0),
                    (true, Some(limit)) => decompress_ac18_supplied(&compressed, unpack_to, limit),
                    (true, None) => (decompress_ac18(&compressed, max_page_size), 0),
                    (false, limit) => (compressed, limit.unwrap_or(0)),
                };
                (dst_start, decompressed, backed)
            });

            for (dst_start, decompressed, backed) in decoded {
                if check_pages {
                    let expected = max_page_size.min(total_size.saturating_sub(dst_start));
                    incomplete_page |= backed < expected || decompressed.len() > max_page_size;
                }
                if dst_start < total_size {
                    let copy_len = decompressed.len().min(total_size - dst_start);
                    result[dst_start..dst_start + copy_len]
                        .copy_from_slice(&decompressed[..copy_len]);
                    if dst_start < supplied.len() {
                        // A later overlapping page replaces both the bytes
                        // and their provenance.
                        let copied = copy_len.min(supplied.len() - dst_start);
                        incomplete_page |= backed < copied;
                        let coverage = &mut supplied[dst_start..dst_start + copied];
                        let (real, invented) = coverage.split_at_mut(backed.min(copied));
                        real.fill(true);
                        invented.fill(false);
                        if strict {
                            // Nor does what it lacks count from an earlier one.
                            let end = dst_start.saturating_add(max_page_size).min(supplied.len());
                            if let Some(missing) = supplied.get_mut(dst_start + copied..end) {
                                missing.fill(false);
                            }
                        }
                    }
                }
            }
        }

        if recovering && skipped_pages > 0 {
            self.notifications.notify(
                NotificationType::Warning,
                format!(
                    "Failsafe: {} of {} pages skipped in AC18 section '{}'",
                    skipped_pages,
                    section.pages.len(),
                    section_name
                ),
            );
        }

        Ok((result, incomplete_page || skipped_pages != 0))
    }

    /// Find a section descriptor by name.
    pub fn find_section<'a>(info: &'a DwgFileHeaderInfo, name: &str) -> Option<&'a DwgSectionInfo> {
        info.section_descriptors.iter().find(|s| s.name == name)
    }

    /// Extract all CRC values from the file and return them as a summary.
    ///
    /// This is a convenience method that reads the file header and
    /// formats all CRC values for display.
    pub fn extract_all_crcs(&mut self) -> Result<CrcExtractionReport, DxfError> {
        let info = self.read_file_header()?;

        let mut report = CrcExtractionReport {
            version: info.version_string.clone(),
            header_crc64: None,
            header_crc: info.ac21_header_crc,
            compressed_data_crc: info.ac21_compressed_data_crc,
            pages_map_crc_compressed: None,
            pages_map_crc_uncompressed: None,
            pages_map_crc_seed: None,
            sections_map_crc_compressed: None,
            sections_map_crc_uncompressed: None,
            sections_map_crc_seed: None,
            crc_seed: None,
            crc_seed_encoded: None,
            random_seed: None,
            page_crcs: Vec::new(),
            notifications: std::mem::take(&mut self.notifications),
        };

        if let Some(ref metadata) = info.ac21_metadata {
            report.header_crc64 = Some(metadata.header_crc64);
            report.pages_map_crc_compressed = Some(metadata.pages_map_crc_compressed);
            report.pages_map_crc_uncompressed = Some(metadata.pages_map_crc_uncompressed);
            report.pages_map_crc_seed = Some(metadata.pages_map_crc_seed);
            report.sections_map_crc_compressed = Some(metadata.sections_map_crc_compressed);
            report.sections_map_crc_uncompressed = Some(metadata.sections_map_crc_uncompressed);
            report.sections_map_crc_seed = Some(metadata.sections_map_crc_seed);
            report.crc_seed = Some(metadata.crc_seed);
            report.crc_seed_encoded = Some(metadata.crc_seed_encoded);
            report.random_seed = Some(metadata.random_seed);
        }

        for section in &info.section_descriptors {
            for page in &section.pages {
                report.page_crcs.push(PageCrcEntry {
                    section_name: section.name.clone(),
                    page_number: page.page_number,
                    crc: page.crc,
                    checksum: page.checksum,
                    compressed_size: page.compressed_size,
                    decompressed_size: page.decompressed_size,
                });
            }
        }

        Ok(report)
    }
}

/// Complete CRC extraction report from a DWG file.
#[derive(Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CrcExtractionReport {
    /// DWG version string
    pub version: String,
    /// Header CRC-64 (AC1021 only)
    pub header_crc64: Option<u64>,
    /// Header CRC from Reed-Solomon decoded data
    pub header_crc: Option<i64>,
    /// Compressed data CRC
    pub compressed_data_crc: Option<i64>,
    /// Pages map CRC (compressed)
    pub pages_map_crc_compressed: Option<u64>,
    /// Pages map CRC (uncompressed)
    pub pages_map_crc_uncompressed: Option<u64>,
    /// Pages map CRC seed
    pub pages_map_crc_seed: Option<u64>,
    /// Sections map CRC (compressed)
    pub sections_map_crc_compressed: Option<u64>,
    /// Sections map CRC (uncompressed)
    pub sections_map_crc_uncompressed: Option<u64>,
    /// Sections map CRC seed
    pub sections_map_crc_seed: Option<u64>,
    /// Global CRC seed
    pub crc_seed: Option<u64>,
    /// Encoded CRC seed
    pub crc_seed_encoded: Option<u64>,
    /// Random seed
    pub random_seed: Option<u64>,
    /// Per-page CRC values
    pub page_crcs: Vec<PageCrcEntry>,
    /// Notifications collected during reading
    pub notifications: NotificationCollection,
}

/// CRC entry for a single page.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PageCrcEntry {
    /// Section name
    pub section_name: String,
    /// Page number
    pub page_number: i64,
    /// CRC value
    pub crc: u64,
    /// Checksum value
    pub checksum: u64,
    /// Compressed size
    pub compressed_size: u64,
    /// Decompressed size
    pub decompressed_size: u64,
}

impl std::fmt::Display for CrcExtractionReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "=== DWG CRC Extraction Report ===")?;
        writeln!(f, "Version: {}", self.version)?;
        writeln!(f)?;

        if let Some(crc64) = self.header_crc64 {
            writeln!(f, "--- Header CRC-64 ---")?;
            writeln!(f, "  Header CRC-64:              {:#018X}", crc64)?;
        }

        if let Some(crc) = self.header_crc {
            writeln!(f, "  Header CRC (RS decoded):    {:#018X}", crc as u64)?;
        }
        if let Some(crc) = self.compressed_data_crc {
            writeln!(f, "  Compressed Data CRC:        {:#018X}", crc as u64)?;
        }

        if self.crc_seed.is_some() {
            writeln!(f)?;
            writeln!(f, "--- CRC Seeds ---")?;
            if let Some(v) = self.crc_seed {
                writeln!(f, "  CRC Seed:                   {:#018X}", v)?;
            }
            if let Some(v) = self.crc_seed_encoded {
                writeln!(f, "  CRC Seed Encoded:           {:#018X}", v)?;
            }
            if let Some(v) = self.random_seed {
                writeln!(f, "  Random Seed:                {:#018X}", v)?;
            }
        }

        if self.pages_map_crc_compressed.is_some() {
            writeln!(f)?;
            writeln!(f, "--- Pages Map CRC ---")?;
            if let Some(v) = self.pages_map_crc_compressed {
                writeln!(f, "  Compressed:                 {:#018X}", v)?;
            }
            if let Some(v) = self.pages_map_crc_uncompressed {
                writeln!(f, "  Uncompressed:               {:#018X}", v)?;
            }
            if let Some(v) = self.pages_map_crc_seed {
                writeln!(f, "  Seed:                       {:#018X}", v)?;
            }
        }

        if self.sections_map_crc_compressed.is_some() {
            writeln!(f)?;
            writeln!(f, "--- Sections Map CRC ---")?;
            if let Some(v) = self.sections_map_crc_compressed {
                writeln!(f, "  Compressed:                 {:#018X}", v)?;
            }
            if let Some(v) = self.sections_map_crc_uncompressed {
                writeln!(f, "  Uncompressed:               {:#018X}", v)?;
            }
            if let Some(v) = self.sections_map_crc_seed {
                writeln!(f, "  Seed:                       {:#018X}", v)?;
            }
        }

        if !self.page_crcs.is_empty() {
            writeln!(f)?;
            writeln!(f, "--- Per-Page CRC Values ---")?;
            for entry in &self.page_crcs {
                writeln!(
                    f,
                    "  {} [page {}]: CRC={:#018X}, Checksum={:#018X} (comp={}, decomp={})",
                    entry.section_name,
                    entry.page_number,
                    entry.crc,
                    entry.checksum,
                    entry.compressed_size,
                    entry.decompressed_size
                )?;
            }
        }

        Ok(())
    }
}

/// The checksum of an AC18 system page (page map, section map): Adler-32 of
/// its 20-byte header with the checksum field as zero, then of its data.
fn system_page_checksum(header: [i32; 4], data: &[u8]) -> u32 {
    let mut bytes = [0u8; 20];
    for (slot, value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(header) {
        slot.copy_from_slice(&value.to_le_bytes());
    }
    adler32_checksum(adler32_checksum(0, &bytes), data)
}

#[cfg(test)]
mod field_xdata_tests {
    use crate::objects::{Field, ObjectType};
    use crate::tables::{AppId, TableEntry};
    use crate::{CadDocument, DwgReader, DwgWriter};

    /// A field with one application's data that decodes and another's that does not (a value
    /// type this reader does not know): the first must still be there after reading.
    #[test]
    fn extended_data_survives_beside_a_block_that_does_not_decode() {
        let mut doc = CadDocument::new();
        let mut apps = Vec::new();
        for name in ["KNOWN", "OTHER"] {
            let mut app = AppId::new(name);
            let handle = doc.allocate_handle();
            app.set_handle(handle);
            doc.app_ids.add(app).unwrap();
            apps.push(handle.value());
        }
        let handle = doc.allocate_handle();
        let mut field = Field {
            handle,
            ..Field::default()
        };
        let mut class = crate::classes::DxfClass::new("FIELD", "AcDbField");
        class.proxy_flags = crate::classes::ProxyFlags(1152);
        doc.classes.add_or_update(class);
        // Listed in the root dictionary, so that it is written.
        let root = doc.header.named_objects_dict_handle;
        field.owner = root;
        doc.objects.insert(handle, ObjectType::Field(Box::new(field)));
        let Some(ObjectType::Dictionary(dictionary)) = doc.objects.get_mut(&root) else { panic!("no root dictionary") };
        dictionary.add_entry("ACAD_TEST_FIELD", handle);
        // 1070 (16 bit integer) = 7; then a code no value has.
        doc.eed_by_handle.insert(handle, vec![(apps[0], vec![70, 7, 0]), (apps[1], vec![200, 1])]);

        let bytes = DwgWriter::write_to_vec(&doc).unwrap();
        let read = DwgReader::from_stream(std::io::Cursor::new(bytes)).read().unwrap();

        let Some(ObjectType::Field(field)) = read.objects.get(&handle) else { panic!("the field was not read back") };
        let names: Vec<&str> = field.xdata.records().iter().map(|r| r.application_name.as_str()).collect();
        assert_eq!(names, ["KNOWN"]);
    }
}

#[cfg(test)]
mod dwg_reader_tests {
    use super::{acds_modeler_bodies, section_name_from_field};

    fn field(prefix: &[u8]) -> [u8; 64] {
        let mut b = [0u8; 64];
        b[..prefix.len()].copy_from_slice(prefix);
        b
    }

    #[test]
    fn clean_zero_padded_name() {
        assert_eq!(
            section_name_from_field(&field(b"AcDb:Handles")),
            "AcDb:Handles"
        );
    }

    #[test]
    fn stops_at_first_null_ignoring_trailing_garbage() {
        // Terminator at index 12, then non-zero junk — the real-world case that
        // broke `trim_end_matches('\0')`.
        let mut b = field(b"AcDb:Handles");
        b[13] = b't';
        b[14] = 0x01;
        b[20] = b'X';
        assert_eq!(section_name_from_field(&b), "AcDb:Handles");
    }

    #[test]
    fn empty_when_first_byte_null() {
        assert_eq!(section_name_from_field(&[0u8; 64]), "");
    }

    use crate::entities::{EntityType, Solid3D};
    use crate::types::{Transform, Vector3};

    /// The SAB of a body whose two vertex points have the bounding-box centre
    /// (2, 4, 6).
    fn centred_sab() -> Vec<u8> {
        use crate::entities::acis::{SabWriter, SatDocument};
        let mut sat = SatDocument::new_body();
        sat.add_point(0.0, 0.0, 0.0);
        sat.add_point(4.0, 8.0, 12.0);
        SabWriter::write(&sat)
    }

    const CENTRE: Vector3 = Vector3 {
        x: 2.0,
        y: 4.0,
        z: 6.0,
    };

    /// A document with one solid, one region and one body (no anchor stored),
    /// each given `centred_sab()` through the record-table attach path.
    fn attached_modelers(defer: bool) -> (crate::document::CadDocument, [crate::Handle; 3]) {
        let sab = centred_sab();
        let mut document = crate::document::CadDocument::new();
        let solid = document
            .add_entity(EntityType::Solid3D(Box::default()))
            .unwrap();
        let region = document
            .add_entity(EntityType::Region(Box::default()))
            .unwrap();
        let body = document.add_entity(EntityType::Body(Box::default())).unwrap();
        let handles = [solid, region, body];
        let blobs = handles.iter().map(|h| (h.value(), sab.clone())).collect();
        assert_eq!(
            super::attach_acds_record_blobs(&mut document, blobs, defer),
            3
        );
        (document, handles)
    }

    /// `(point_of_reference, reference_point_deferred, reference_point())` of
    /// the solid, region and body.
    fn reference_state(
        document: &crate::document::CadDocument,
        handles: &[crate::Handle; 3],
    ) -> [(Vector3, bool, Vector3); 3] {
        handles.map(|h| match document.get_entity(h) {
            Some(EntityType::Solid3D(e)) => (
                e.point_of_reference,
                e.acis_data.reference_point_deferred,
                e.reference_point(),
            ),
            Some(EntityType::Region(e)) => (
                e.point_of_reference,
                e.acis_data.reference_point_deferred,
                e.reference_point(),
            ),
            Some(EntityType::Body(e)) => (
                e.point_of_reference,
                e.acis_data.reference_point_deferred,
                e.reference_point(),
            ),
            other => panic!("expected a modeler entity, got {other:?}"),
        })
    }

    #[test]
    fn acds_attach_derives_the_reference_point_by_default() {
        let (document, handles) = attached_modelers(false);
        for (field, deferred, point) in reference_state(&document, &handles) {
            assert_eq!(field, CENTRE);
            assert!(!deferred);
            assert_eq!(point, CENTRE);
        }
    }

    #[test]
    fn acds_attach_defers_the_reference_point_when_asked() {
        let (document, handles) = attached_modelers(true);
        for (field, deferred, point) in reference_state(&document, &handles) {
            // The blob was stored but not parsed for a centre; asking derives it.
            assert_eq!(field, Vector3::ZERO);
            assert!(deferred);
            assert_eq!(point, CENTRE);
        }
        match document.get_entity(handles[0]) {
            Some(EntityType::Solid3D(e)) => assert_eq!(e.acis_data.sab_data, centred_sab()),
            other => panic!("expected a solid, got {other:?}"),
        }
    }

    #[test]
    fn a_stored_anchor_wins_over_the_deferred_point() {
        let mut document = crate::document::CadDocument::new();
        let mut solid = Solid3D::new();
        solid.point_of_reference = Vector3::new(1.0, 2.0, 3.0);
        let handle = document.add_entity(EntityType::Solid3D(Box::new(solid))).unwrap();
        let blobs = vec![(handle.value(), centred_sab())];
        assert_eq!(
            super::attach_acds_record_blobs(&mut document, blobs, true),
            1
        );
        match document.get_entity(handle) {
            Some(EntityType::Solid3D(e)) => {
                assert_eq!(e.point_of_reference, Vector3::new(1.0, 2.0, 3.0));
                assert!(!e.acis_data.reference_point_deferred);
                assert_eq!(e.reference_point(), Vector3::new(1.0, 2.0, 3.0));
            }
            other => panic!("expected a solid, got {other:?}"),
        }
    }

    #[test]
    fn moving_a_deferred_modeler_gives_the_moved_centre() {
        use crate::entities::modification::{transform, translate};

        fn close(a: Vector3, b: Vector3) {
            assert!(
                (a.x - b.x).abs() < 1e-9 && (a.y - b.y).abs() < 1e-9 && (a.z - b.z).abs() < 1e-9,
                "{a:?} != {b:?}"
            );
        }
        fn apply(document: &mut crate::document::CadDocument, handle: crate::Handle, op: u8) {
            let offset = Vector3::new(10.0, -3.0, 0.5);
            let turn = Transform::from_rotation(Vector3::new(0.0, 0.0, 1.0), 0.5)
                .then(&Transform::from_translation(offset));
            match document.get_entity_mut(handle) {
                Some(EntityType::Solid3D(e)) if op == 0 => translate::translate_solid3d(e, offset),
                Some(EntityType::Solid3D(e)) => transform::transform_solid3d(e, &turn),
                Some(EntityType::Region(e)) if op == 0 => translate::translate_region(e, offset),
                Some(EntityType::Region(e)) => transform::transform_region(e, &turn),
                Some(EntityType::Body(e)) if op == 0 => translate::translate_body(e, offset),
                Some(EntityType::Body(e)) => transform::transform_body(e, &turn),
                other => panic!("expected a modeler entity, got {other:?}"),
            }
        }

        // op 0 translates, op 1 rotates then translates. The eager read is the
        // reference: its field is the moved centre.
        for op in [0u8, 1] {
            let (mut eager, eager_handles) = attached_modelers(false);
            let (mut deferred, deferred_handles) = attached_modelers(true);
            for (e, d) in eager_handles.iter().zip(deferred_handles.iter()) {
                apply(&mut eager, *e, op);
                apply(&mut deferred, *d, op);
            }
            let want = reference_state(&eager, &eager_handles);
            let got = reference_state(&deferred, &deferred_handles);
            for ((want_field, _, _), (field, flag, point)) in want.into_iter().zip(got) {
                assert_ne!(want_field, CENTRE);
                assert!(!flag, "a moved entity is resolved");
                close(field, want_field);
                close(point, want_field);
            }
        }
    }

    /// The 48-byte segment header: `AC D5`, the name, u32 segment index,
    /// u32 `is_blob01`, u32 `segsize`, u32 unknown, u32 version, u32 unknown,
    /// u32 `data_algn_offset`, u32 `objdata_algn_offset`, eight `0x55`.
    fn segment(
        name: &[u8; 6],
        id: u32,
        is_blob: u32,
        align: (u32, u32),
        content: &[u8],
    ) -> Vec<u8> {
        let mut seg = vec![0xAC, 0xD5];
        seg.extend_from_slice(name);
        for value in [id, is_blob, 0, 0, 1, 0, align.0, align.1] {
            seg.extend_from_slice(&value.to_le_bytes());
        }
        seg.extend_from_slice(&[0x55; 8]);
        seg.extend_from_slice(content);
        seg.resize(seg.len().div_ceil(16) * 16, 0x70);
        let size = seg.len() as u32;
        seg[16..20].copy_from_slice(&size.to_le_bytes());
        seg
    }

    fn words(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|value| value.to_le_bytes()).collect()
    }

    /// A datastore as saved: the 128-byte `jard` header (segment-index offset
    /// at 24, entry count at 32, schema-index and data-index segments at 36
    /// and 40), the segments, then the segment index (segment 1): per index a
    /// u64 offset and u32 size, a free index all zero.
    fn datastore(segments: &[(u32, Vec<u8>)], schema_index: u32, data_index: u32) -> Vec<u8> {
        let count = segments.iter().map(|(id, _)| *id).max().unwrap() as usize + 1;
        let mut buf = vec![0u8; 128];
        let mut index = vec![(0u64, 0u32); count];
        for (id, bytes) in segments {
            index[*id as usize] = (buf.len() as u64, bytes.len() as u32);
            buf.extend_from_slice(bytes);
        }
        let at = buf.len() as u32;
        let mut table = Vec::new();
        for (offset, size) in &index {
            table.extend_from_slice(&offset.to_le_bytes());
            table.extend_from_slice(&size.to_le_bytes());
        }
        buf.extend_from_slice(&segment(b"segidx", 1, 0, (0, 0), &table));
        buf[..4].copy_from_slice(b"jard");
        let fields = [
            (24, at),
            (32, count as u32),
            (36, schema_index),
            (40, data_index),
        ];
        for (field, value) in fields {
            buf[field..field + 4].copy_from_slice(&value.to_le_bytes());
        }
        buf
    }

    /// A schema index whose names start at its data alignment offset.
    fn schema_index(id: u32, names: &[&[u8]]) -> Vec<u8> {
        let mut content = words(&[names.len() as u32, 0]);
        content.resize(48, 0x73);
        content.extend_from_slice(&(names.len() as u32).to_le_bytes());
        for name in names {
            content.extend_from_slice(name);
            content.push(0);
        }
        segment(b"schidx", id, 0, (6, 0), &content)
    }

    /// A data index: per record (segment, entry offset, schema).
    fn data_index(id: u32, records: &[(u32, u32, u32)]) -> Vec<u8> {
        let mut content = words(&[records.len() as u32, 0]);
        for (segment, entry, schema) in records {
            content.extend_from_slice(&words(&[*segment, *entry, *schema]));
        }
        segment(b"datidx", id, 0, (0, 0), &content)
    }

    /// A `_data_` segment: the 20-byte entries (u32 20, u32 1, u64 handle,
    /// u32 data offset), then the data from the object-data alignment offset.
    fn data_segment(id: u32, records: &[(u64, Vec<u8>)]) -> Vec<u8> {
        let table = (records.len() * 20).div_ceil(16) * 16;
        let mut content = Vec::new();
        let mut data = Vec::new();
        for (handle, value) in records {
            content.extend_from_slice(&words(&[20, 1]));
            content.extend_from_slice(&handle.to_le_bytes());
            content.extend_from_slice(&(data.len() as u32).to_le_bytes());
            data.extend_from_slice(value);
        }
        content.resize(table, 0x62);
        content.extend_from_slice(&data);
        segment(b"_data_", id, 0, (0, ((48 + table) / 16) as u32), &content)
    }

    /// Inline data: u32 size, then the bytes.
    fn inline(body: &[u8]) -> Vec<u8> {
        let mut value = (body.len() as u32).to_le_bytes().to_vec();
        value.extend_from_slice(body);
        value
    }

    /// A blob reference: marker, u64 total, u32 page count, u32 reference
    /// size, u32 page size, u32 last page size, two u32, then the pages.
    fn blob_reference(total: usize, pages: &[(u32, usize)]) -> Vec<u8> {
        let mut value = words(&[0xBB10_6BB1]);
        value.extend_from_slice(&(total as u64).to_le_bytes());
        value.extend_from_slice(&words(&[
            pages.len() as u32,
            32 + 8 * pages.len() as u32,
            pages[0].1 as u32,
            pages[pages.len() - 1].1 as u32,
            0,
            0,
        ]));
        for (id, size) in pages {
            value.extend_from_slice(&words(&[*id, *size as u32]));
        }
        value
    }

    /// A `blob01` page: u64 total, u64 start, u32 index, u32 count, u64 size,
    /// then the page's data.
    fn blob_page(
        id: u32,
        total: usize,
        start: usize,
        index: u32,
        count: u32,
        data: &[u8],
    ) -> Vec<u8> {
        let mut content = (total as u64).to_le_bytes().to_vec();
        content.extend_from_slice(&(start as u64).to_le_bytes());
        content.extend_from_slice(&words(&[index, count]));
        content.extend_from_slice(&(data.len() as u64).to_le_bytes());
        content.extend_from_slice(data);
        let mut page = segment(b"blob01", id, 1, (0, 0), &content);
        page[16..20].copy_from_slice(&48u32.to_le_bytes());
        page
    }

    fn body(label: &[u8]) -> Vec<u8> {
        let mut value = b"ASM BinaryFile".to_vec();
        value.extend_from_slice(label);
        value
    }

    /// Records are read through the data index, each body paired with the
    /// handle its own entry names, whatever order the records, segments and
    /// pages are in. Free records and records of another schema are skipped,
    /// and a body no record names attaches to nothing.
    #[test]
    fn acds_bodies_follow_the_datastore_indexes() {
        const ASM: u32 = 2;
        let inline_a = body(b" inline a");
        let inline_b = body(b" inline b, second data segment");
        let paged = body(b" split across two blob01 pages");
        let split = 11;
        let first = data_segment(
            7,
            &[
                (0x22, inline(b"\x89PNG thumbnail")),
                (
                    0xA2,
                    blob_reference(paged.len(), &[(9, split), (8, paged.len() - split)]),
                ),
                (0x91, inline(&inline_a)),
            ],
        );
        let second = data_segment(12, &[(0x95, inline(&inline_b))]);
        let buf = datastore(
            &[
                (
                    3,
                    schema_index(
                        3,
                        &[
                            b"AcDb_Thumbnail_Schema",
                            b"AcDbDs::LegacySchema",
                            b"AcDb3DSolid_ASM_Data",
                        ],
                    ),
                ),
                (
                    4,
                    data_index(
                        4,
                        &[(7, 0, 0), (12, 0, ASM), (0, 0, 0), (7, 20, ASM), (7, 40, ASM)],
                    ),
                ),
                (12, second),
                (6, segment(b"_data_", 6, 0, (0, 0), &inline(&body(b" stale")))),
                (8, blob_page(8, paged.len(), split, 1, 2, &paged[split..])),
                (7, first),
                (9, blob_page(9, paged.len(), 0, 0, 2, &paged[..split])),
            ],
            3,
            4,
        );
        assert_eq!(
            acds_modeler_bodies(&buf),
            vec![(0x95, inline_b), (0xA2, paged), (0x91, inline_a)]
        );
    }

    /// A record that does not read as the layout says is left out: a page
    /// whose frame disagrees with the reference, an entry of another size,
    /// a data index naming a segment that is not `_data_`. The others read.
    #[test]
    fn acds_records_that_do_not_read_keep_no_body() {
        let good = body(b" good");
        let paged = body(b" one page");
        let mut odd_entry = data_segment(5, &[(0x31, inline(&good))]);
        odd_entry[48..52].copy_from_slice(&24u32.to_le_bytes());
        let buf = datastore(
            &[
                (2, schema_index(2, &[b"AcDb3DSolid_ASM_Data"])),
                (
                    3,
                    data_index(3, &[(4, 0, 0), (4, 20, 0), (4, 40, 0), (5, 0, 0), (2, 0, 0)]),
                ),
                (
                    4,
                    data_segment(
                        4,
                        &[
                            (0x11, inline(&good)),
                            (0x12, blob_reference(paged.len(), &[(6, paged.len())])),
                            (0x13, inline(&good)[..8].to_vec()),
                        ],
                    ),
                ),
                (5, odd_entry),
                (6, blob_page(6, paged.len() + 1, 0, 0, 1, &paged)),
            ],
            2,
            3,
        );
        assert_eq!(acds_modeler_bodies(&buf), vec![(0x11, good)]);
        // No datastore header: nothing is read.
        assert!(acds_modeler_bodies(&buf[4..]).is_empty());
    }
}

/// Reconstruct a gradient hatch that was down-saved (R2000/R2004) as a solid
/// fill plus round-trip metadata: the two colours live in EED
/// (`GradientColor1ACI` / `GradientColor2ACI`) and the gradient type name in an
/// `ACAD_XREC_ROUNDTRIP` XRecord under the hatch's extension dictionary. When a
/// solid hatch carries this metadata but no live gradient block, rebuild
/// `gradient_color` so it renders as the intended gradient.
pub(crate) fn recover_roundtrip_gradients(document: &mut crate::document::CadDocument) {
    use crate::entities::EntityType;
    use crate::objects::ObjectType;
    use crate::types::{Color, Handle};

    const GRADIENT_NAMES: &[&str] = &[
        "SPHERICAL",
        "HEMISPHERICAL",
        "CURVED",
        "CYLINDER",
        "INVSPHERICAL",
        "INVHEMISPHERICAL",
        "INVCURVED",
        "INVCYLINDER",
        "LINEAR",
    ];

    // Phase 1 — collect (immutable): which hatches need a gradient, and what.
    let mut recovered: Vec<(Handle, u8, u8, String)> = Vec::new();
    for e in document.entities() {
        let EntityType::Hatch(h) = e else { continue };
        if h.gradient_color.enabled || !h.is_solid {
            continue;
        }
        let eed = &h.common.extended_data;
        // EED app names vary in case across versions (R14 upper-cases them:
        // GRADIENTCOLOR1ACI vs R2000's GradientColor1ACI), so match loosely.
        let aci = |app: &str| -> Option<u8> {
            eed.records()
                .iter()
                .find(|r| r.application_name.eq_ignore_ascii_case(app))
                .and_then(|r| {
                    r.values.iter().find_map(|v| match v {
                        crate::xdata::XDataValue::Integer16(n) => Some(*n as u8),
                        _ => None,
                    })
                })
        };
        let (Some(c1), Some(c2)) = (aci("GradientColor1ACI"), aci("GradientColor2ACI")) else {
            continue;
        };

        // A live down-saved gradient always carries an ACAD_XREC_ROUNDTRIP
        // XRecord (under the hatch's extension dictionary) alongside the
        // GradientColor*ACI EED. When only the EED survives — no extension
        // dictionary, or one without that XRecord — the colours are stale
        // metadata left behind by an edit that turned a gradient into a plain
        // solid fill (or recoloured it). Resurrecting a gradient then paints a
        // genuine single-colour solid hatch as a two-colour gradient, so treat
        // the missing round-trip XRecord as proof the hatch is really solid.
        //
        // Gradient type: the trailing name string in that same XRecord
        // (hatch xdict → "ACAD_XREC_ROUNDTRIP" → XRecord raw_data).
        let mut name = String::new();
        let mut has_roundtrip = false;
        if let Some(xd) = h.common.xdictionary_handle {
            if let Some(ObjectType::Dictionary(d)) = document.objects.get(&xd) {
                // R14 mis-sizes dictionary key strings, leaving trailing
                // garbage bytes ("ACAD_XREC_ROUNDTRIP\x03q0…"), so match by
                // prefix rather than equality.
                if let Some((_, xrec_h)) = d.entries.iter().find(|(k, _)| {
                    k.get(..19).is_some_and(|prefix| prefix.eq_ignore_ascii_case("ACAD_XREC_ROUNDTRIP"))
                }) {
                    has_roundtrip = true;
                    if let Some(ObjectType::XRecord(xr)) = document.objects.get(xrec_h) {
                        let ascii: String = xr
                            .raw_data
                            .iter()
                            .map(|&b| {
                                if (32..127).contains(&b) {
                                    b as char
                                } else {
                                    ' '
                                }
                            })
                            .collect();
                        let up = ascii.to_ascii_uppercase();
                        for cand in GRADIENT_NAMES {
                            if up.contains(cand) {
                                name = (*cand).to_string();
                                break;
                            }
                        }
                        // A DXF-sourced round-trip XRecord encodes the gradient
                        // type as a number in the 1004 binary (first LE int32 =
                        // 123 + gradient index in ACAD's dropdown order),
                        // not as an ASCII name; decode it when no name matched.
                        if name.is_empty() && xr.raw_data.len() >= 4 {
                            const BY_INDEX: &[&str] = &[
                                "LINEAR",
                                "CYLINDER",
                                "INVCYLINDER",
                                "SPHERICAL",
                                "HEMISPHERICAL",
                                "CURVED",
                                "INVSPHERICAL",
                                "INVHEMISPHERICAL",
                                "INVCURVED",
                            ];
                            let v = u32::from_le_bytes([
                                xr.raw_data[0],
                                xr.raw_data[1],
                                xr.raw_data[2],
                                xr.raw_data[3],
                            ]);
                            if (123..123 + BY_INDEX.len() as u32).contains(&v) {
                                name = BY_INDEX[(v - 123) as usize].to_string();
                            }
                        }
                    }
                }
            }
        }
        // No round-trip XRecord ⇒ the gradient EED is stale; keep it solid.
        if !has_roundtrip {
            continue;
        }
        if name.is_empty() {
            name = "LINEAR".to_string();
        }
        recovered.push((e.common().handle, c1, c2, name));
    }

    // Phase 2 — apply (mutable).
    for (handle, c1, c2, name) in recovered {
        if let Some(EntityType::Hatch(h)) = document.get_entity_mut(handle) {
            h.gradient_color.enabled = true;
            h.gradient_color.is_single_color = c1 == c2;
            h.gradient_color.colors = vec![
                crate::entities::hatch::GradientColorEntry {
                    value: 0.0,
                    color: Color::from_index(c1 as i16),
                    color_name: None,
                    book_name: None,
                },
                crate::entities::hatch::GradientColorEntry {
                    value: 1.0,
                    color: Color::from_index(c2 as i16),
                    color_name: None,
                    book_name: None,
                },
            ];
            h.gradient_color.name = name;
        }
    }
}

/// The checksum an `ACAD_MTEXT_2008_RT` XRecord keeps of the legacy MTEXT
/// contents it was written next to: the sum of each UTF-16 code unit times its
/// 1-based position.
pub(crate) fn mtext_roundtrip_checksum(text: &str) -> f64 {
    text.encode_utf16()
        .enumerate()
        .map(|(i, unit)| (i as f64 + 1.0) * f64::from(unit))
        .sum()
}

/// The MTEXT contents a `_text` FIELD stands for: its code with the cached
/// value of each child field in place of its `%<\_FldIdx N>%`.
pub(crate) fn field_text(
    document: &crate::document::CadDocument,
    field: crate::types::Handle,
) -> Option<String> {
    use crate::objects::ObjectType;

    let Some(ObjectType::Field(field)) = document.objects.get(&field) else {
        return None;
    };
    let mut out = String::new();
    let mut rest = field.code.as_str();
    while let Some(p) = rest.find("%<\\_FldIdx ") {
        out.push_str(rest.get(..p)?);
        let after = rest.get(p + "%<\\_FldIdx ".len()..)?;
        let end = after.find(">%")?;
        let n: usize = after.get(..end)?.trim().parse().ok()?;
        let Some(ObjectType::Field(child)) = document.objects.get(field.child_fields.get(n)?)
        else {
            return None;
        };
        out.push_str(&child.value_string.replace('\\', "\\\\"));
        rest = after.get(end + 2..)?;
    }
    out.push_str(rest);
    Some(out)
}

/// The 2008+ contents an MTEXT's `ACAD_MTEXT_2008_RT` XRecord keeps for the
/// legacy contents `legacy`; `None` when it has none for them.
pub(crate) fn restored_text(
    document: &crate::document::CadDocument,
    m: &crate::entities::MText,
    legacy: &str,
) -> Option<String> {
    use crate::objects::{ObjectType, XRecordValue};

    let xd = m.common.xdictionary_handle?;
    let Some(ObjectType::Dictionary(d)) = document.objects.get(&xd) else { return None };
    let rt = d.get("ACAD_MTEXT_2008_RT")?;
    let Some(ObjectType::XRecord(xr)) = document.objects.get(&rt) else { return None };
    let Some(XRecordValue::Double(sum)) = xr.entries.first().filter(|e| e.code == 40).map(|e| &e.value)
    else {
        return None;
    };
    if *sum != mtext_roundtrip_checksum(legacy) {
        return None;
    }
    let rest = &xr.entries[1..];
    match rest.first().map(|e| (e.code, &e.value)) {
        Some((360, XRecordValue::Handle(h))) => field_text(document, *h),
        Some((1, _)) => rest
            .iter()
            .map(|e| match (e.code, &e.value) {
                (1, XRecordValue::String(s)) => Some(s.as_str()),
                _ => None,
            })
            .collect::<Option<String>>(),
        _ => None,
    }
}

/// A changed value or changed round-trip record must not resurrect old text.
pub(crate) fn stored_mtext<'a>(
    document: &'a crate::document::CadDocument,
    m: &'a crate::entities::MText,
) -> &'a str {
    if document.dwg_source_version == Some(document.version) {
        if let Some(pair) = document.legacy_mtext.0.get(&m.common.handle) {
            if m.value == pair.1 && restored_text(document, m, &pair.0).as_ref() == Some(&pair.1) {
                return &pair.0;
            }
        }
    }
    &m.value
}

/// Apply the 2008+ contents that a down-save (R2007 and older) keeps in an
/// MTEXT's `ACAD_MTEXT_2008_RT` XRecord: group 40 is the checksum of the legacy
/// contents, then either the contents as group 1 strings (250-character
/// pieces) or a 360 to the `_text` FIELD whose code is the contents with
/// `%<\_FldIdx N>%` for each child field. The legacy text carries older
/// paragraph codes and hard line breaks where the paragraph wrapped. Applied
/// only while the checksum still matches, so a text an older program edited
/// keeps its edit; the XRecord itself is kept.
pub(crate) fn apply_mtext_2008_roundtrip(document: &mut crate::document::CadDocument) {
    use crate::entities::EntityType;
    use crate::types::Handle;

    let mut applied: Vec<(Handle, String)> = Vec::new();
    for e in document.entities() {
        let EntityType::MText(m) = e else { continue };
        let text = restored_text(document, m, &m.value);
        if let Some(text) = text.filter(|t| *t != m.value) {
            applied.push((m.common.handle, text));
        }
    }
    for (h, text) in applied {
        if let Some(EntityType::MText(m)) = document.get_entity_mut(h) {
            let old = std::mem::replace(&mut m.value, text.clone());
            document.legacy_mtext.0.insert(h, std::sync::Arc::new((old, text)));
        }
    }
}

/// Recover an MTEXT background fill that a pre-R2004 (R2000/R14) save stored as
/// round-trip EED (`ACAD_MTEXT_BBRT` … `ACAD_MTEXT_BERT`) instead of the native
/// codes (90 flags / 63|421 colour / 45 scale / 441 transparency), which those
/// versions predate. ACAD/ODA render the fill from this metadata; without it
/// a down-saved dimension text (or any MTEXT) shows no background. Applied only
/// when the entity has no native fill flag. The colour is stored with the
/// ACAD "method byte" (0xC2 = RGB, 0xC3 = ACI, 0xC0/0xC1 = ByLayer/ByBlock).
pub(crate) fn recover_mtext_bg_roundtrip(document: &mut crate::document::CadDocument) {
    use crate::entities::EntityType;
    use crate::types::{Color, Handle};
    use crate::xdata::XDataValue;

    fn color_from_method(v: i32) -> Color {
        let u = v as u32;
        match (u >> 24) & 0xFF {
            0xC0 => Color::ByLayer,
            0xC1 => Color::ByBlock,
            0xC3 => Color::from_index((u & 0xFF) as i16),
            _ => Color::Rgb {
                r: ((u >> 16) & 0xFF) as u8,
                g: ((u >> 8) & 0xFF) as u8,
                b: (u & 0xFF) as u8,
            },
        }
    }

    let mut recovered: Vec<(Handle, i32, f64, Color, i32)> = Vec::new();
    for e in document.entities() {
        let EntityType::MText(m) = e else { continue };
        if m.background_fill_flags != 0 {
            continue; // native fill present — nothing to recover
        }
        let Some(rec) = m
            .common
            .extended_data
            .records()
            .iter()
            .find(|r| r.application_name.eq_ignore_ascii_case("ACAD"))
        else {
            continue;
        };
        let vals = &rec.values;
        let Some(begin) = vals
            .iter()
            .position(|v| matches!(v, XDataValue::String(s) if s == "ACAD_MTEXT_BBRT"))
        else {
            continue;
        };
        // Walk the BBRT…BERT block as (Integer16 code, value) pairs.
        let (mut flags, mut scale, mut color, mut transp) = (0i32, 1.0f64, Color::ByLayer, 0i32);
        let mut i = begin + 1;
        while i + 1 < vals.len() {
            if matches!(&vals[i], XDataValue::String(s) if s == "ACAD_MTEXT_BERT") {
                break;
            }
            if let XDataValue::Integer16(code) = vals[i] {
                match (code, &vals[i + 1]) {
                    (91, XDataValue::Integer32(v)) => flags = *v,
                    (46, XDataValue::Real(v)) => scale = *v,
                    (64, XDataValue::Integer32(v)) => color = color_from_method(*v),
                    (442, XDataValue::Integer32(v)) => transp = *v,
                    _ => {}
                }
                i += 2;
            } else {
                i += 1;
            }
        }
        if flags != 0 {
            recovered.push((m.common.handle, flags, scale, color, transp));
        }
    }
    for (h, flags, scale, color, transp) in recovered {
        if let Some(EntityType::MText(m)) = document.get_entity_mut(h) {
            m.background_fill_flags = flags;
            m.background_scale = scale;
            m.background_color = color;
            m.background_transparency = transp;
        }
    }
}

#[cfg(test)]
mod whole_section_tests {
    use super::*;
    use crate::io::dwg::file_headers::{
        section_names::{FILE_DEP_LIST, HEADER, TEMPLATE},
        DwgFileHeaderWriterAC15, DwgFileHeaderWriterAC18, DwgFileHeaderWriterAC21,
    };
    use crate::types::DxfVersion::{AC1015, AC1021, AC1024};

    type Reader = DwgReader<Cursor<Vec<u8>>>;

    /// Four pages of 32 bytes, of which the last holds eight.
    const LEN: usize = 104;

    fn data(zeros: std::ops::Range<usize>) -> Vec<u8> {
        (0..LEN).map(|at| if zeros.contains(&at) { 0 } else { at as u8 + 1 }).collect()
    }

    fn open(file: &[u8], failsafe: bool) -> (Reader, DwgFileHeaderInfo) {
        let options = DwgReadOptions {
            failsafe,
            ..DwgReadOptions::default()
        };
        let mut reader = DwgReader::from_stream_with_options(Cursor::new(file.to_vec()), options);
        let info = reader.read_file_header().unwrap();
        (reader, info)
    }

    fn ac18(bytes: &[u8], compressed: bool, paged_to: usize) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        let mut writer = DwgFileHeaderWriterAC18::new(AC1024, 0, &mut out).unwrap();
        writer
            .add_section_paged_to(&mut out, TEMPLATE, bytes, compressed, 32, paged_to, 0)
            .unwrap();
        writer.write_file(&mut out).unwrap();
        out.into_inner()
    }

    /// The answer in both modes, for the section map as `edit` leaves it.
    fn answer(file: &[u8], name: &str, edit: impl Fn(&mut DwgSectionInfo)) -> bool {
        let [strict, failsafe] = [false, true].map(|failsafe| {
            let (mut reader, mut info) = open(file, failsafe);
            if let Some(section) = info.section_descriptors.iter_mut().find(|s| s.name == name) {
                edit(section);
            }
            let before = format!("{:?}", info.section_descriptors);
            let state = |reader: &Reader| {
                (
                    reader.notifications.len(),
                    reader.pending_diagnostics.len(),
                    reader.decompressed_bytes_used,
                )
            };
            let reader_before = state(&reader);
            let whole = reader.supplies_whole_section(name, &info);
            assert_eq!(format!("{:?}", info.section_descriptors), before, "the map stays");
            assert_eq!(state(&reader), reader_before, "nothing is reported or charged");
            whole
        });
        assert_eq!(strict, failsafe);
        strict
    }

    fn leave_out(section: &mut DwgSectionInfo, page: usize) {
        section.pages.remove(page);
        section.page_count -= 1;
    }

    fn entry<'a>(info: &'a mut DwgFileHeaderInfo, name: &str) -> &'a mut DwgSectionInfo {
        info.section_descriptors.iter_mut().find(|section| section.name == name).unwrap()
    }

    #[test]
    fn zeros_that_the_ac18_container_leaves_out_are_supplied() {
        for compressed in [false, true] {
            let same = |_: &mut DwgSectionInfo| {};
            assert!(answer(&ac18(&data(0..0), compressed, LEN), TEMPLATE, same), "every page");
            assert!(answer(&ac18(&[0; LEN], compressed, 0), TEMPLATE, same), "no page");
            assert!(answer(&ac18(&data(64..LEN), compressed, 64), TEMPLATE, same), "no end");
            let middle = ac18(&data(32..64), compressed, LEN);
            assert!(answer(&middle, TEMPLATE, |section| leave_out(section, 1)), "no middle");
            // Which leaves the bytes as they are.
            let (mut reader, mut info) = open(&middle, false);
            leave_out(&mut info.section_descriptors[0], 1);
            let whole = reader.read_whole_section(TEMPLATE, &info).unwrap();
            assert_eq!(whole, (data(32..64), None));
        }
    }

    #[test]
    fn a_listed_page_that_fails_or_is_cut_is_not_supplied() {
        for compressed in [false, true] {
            let end = ac18(&data(64..LEN), compressed, 64);
            let middle = ac18(&data(32..64), compressed, LEN);
            let same = |_: &mut DwgSectionInfo| {};
            let gap = |section: &mut DwgSectionInfo| leave_out(section, 1);
            type PageLayout<'a> = (&'a Vec<u8>, &'a dyn Fn(&mut DwgSectionInfo));
            let layouts: [PageLayout<'_>; 2] =
                [(&end, &same), (&middle, &gap)];
            for (file, edit) in layouts {
                let missing = |section: &mut DwgSectionInfo| {
                    edit(section);
                    section.pages[1].page_number = 0x7fff;
                };
                assert!(!answer(file, TEMPLATE, missing), "a page that is not in the file");
                let cut = |section: &mut DwgSectionInfo| {
                    edit(section);
                    section.decompressed_size = 31;
                };
                assert!(!answer(file, TEMPLATE, cut), "pages that hold more than their size");
                let short = |section: &mut DwgSectionInfo| {
                    edit(section);
                    section.decompressed_size = 33;
                };
                assert!(!answer(file, TEMPLATE, short), "pages that hold less than their size");
                let moved = |section: &mut DwgSectionInfo| {
                    edit(section);
                    section.pages[1].offset += 1;
                };
                assert!(!answer(file, TEMPLATE, moved), "a page that is not where it is listed");

                let info = open(file, false).1;
                let page = info.section_descriptors[0].pages.last().unwrap().page_number;
                let mut damaged = file.clone();
                damaged[info.page_records[&(page as i32)].0 as usize + 33] ^= 1;
                assert!(!answer(&damaged, TEMPLATE, edit), "a page with a wrong checksum");
            }
        }
    }

    #[test]
    fn a_list_of_sections_with_a_wrong_checksum_supplies_none() {
        for (bytes, paged_to) in [(data(0..0), LEN), (data(64..LEN), 64), (vec![0; LEN], 0)] {
            let file = ac18(&bytes, false, paged_to);
            for kind in [0x4163_003b_u32, 0x4163_0e3b] {
                let at = file.windows(4).position(|bytes| bytes == kind.to_le_bytes()).unwrap();
                let mut damaged = file.clone();
                damaged[at + 16] ^= 1;
                assert!(!answer(&damaged, TEMPLATE, |_| {}), "map {kind:#x}");
            }
        }

        let mut writer = DwgFileHeaderWriterAC15::new(AC1015);
        writer.add_section(HEADER, data(0..0));
        writer.add_section(TEMPLATE, data(0..0));
        let mut out = Cursor::new(Vec::new());
        writer.write_file(&mut out).unwrap();
        let mut file = out.into_inner();
        assert!(answer(&file, TEMPLATE, |_| {}));
        file[0x19 + 6 * 9] ^= 1;
        assert!(!answer(&file, TEMPLATE, |_| {}), "the head of the older containers");
    }

    #[test]
    fn ac1021_supplies_a_section_by_its_pages_alone() {
        let mut out = Cursor::new(Vec::new());
        let mut writer = DwgFileHeaderWriterAC21::new(AC1021, &mut out).unwrap();
        writer.add_section_in_pages(&mut out, FILE_DEP_LIST, &data(32..64), 32, 0).unwrap();
        writer.write_file(&mut out).unwrap();
        let file = out.into_inner();
        assert!(answer(&file, FILE_DEP_LIST, |_| {}));
        // Its reading puts the pages one behind the other.
        assert!(!answer(&file, FILE_DEP_LIST, |section| leave_out(section, 1)), "no middle");
        assert!(!answer(&file, FILE_DEP_LIST, |section| leave_out(section, 3)), "no end");
        // As it does with one that is listed twice, or that begins beyond.
        assert!(!answer(&file, FILE_DEP_LIST, |section| {
            section.pages[1].page_number = section.pages[0].page_number;
        }));
        assert!(
            !answer(&file, FILE_DEP_LIST, |section| {
                section.pages[1].page_number = section.pages[0].page_number + (1 << 32);
            }),
            "two numbers of one page"
        );
        assert!(!answer(&file, FILE_DEP_LIST, |section| section.compressed_size = 96), "beyond");
        for count in [3, 5] {
            assert!(!answer(&file, FILE_DEP_LIST, |section| section.page_count = count), "{count}");
        }
        assert!(!answer(&file, TEMPLATE, |_| {}), "not named");
    }

    /// Every page has right checksums, and every byte of the section comes from
    /// one, although the first is not what its entry says.
    #[test]
    fn a_page_cut_to_the_size_of_its_entry_supplies_no_section() {
        for compressed in [false, true] {
            // Another section with one page, longer than the first page of
            // the template.
            for long in [41, 64] {
                let mut out = Cursor::new(Vec::new());
                let mut writer = DwgFileHeaderWriterAC18::new(AC1024, 0, &mut out).unwrap();
                let bytes = data(0..0);
                writer
                    .add_section_paged_to(&mut out, TEMPLATE, &bytes, compressed, 32, LEN, 0)
                    .unwrap();
                let long_page = &bytes[..long];
                writer
                    .add_section_paged_to(&mut out, HEADER, long_page, compressed, long, long, 0)
                    .unwrap();
                writer.write_file(&mut out).unwrap();
                let file = out.into_inner();
                let page = entry(&mut open(&file, false).1, HEADER).pages[0].page_number;
                let cut = |section: &mut DwgSectionInfo| section.pages[0].page_number = page;
                assert!(!answer(&file, TEMPLATE, cut), "a page of {long} bytes cut to 32");
                // The same page where nothing covers what is cut off.
                let alone = |section: &mut DwgSectionInfo| {
                    cut(section);
                    section.pages.truncate(1);
                    section.page_count = 1;
                    section.compressed_size = 32;
                };
                assert!(!answer(&file, TEMPLATE, alone), "a page of {long} bytes alone");
            }
        }
    }

    #[test]
    fn a_page_that_begins_at_the_sections_end_supplies_no_section() {
        for compressed in [false, true] {
            let file = ac18(&data(0..0), compressed, LEN);
            let beyond = |section: &mut DwgSectionInfo| {
                leave_out(section, 3);
                leave_out(section, 1);
                section.compressed_size = 64;
            };
            assert!(!answer(&file, TEMPLATE, beyond));
        }
    }

    #[test]
    fn a_page_listed_twice_supplies_no_section() {
        for compressed in [false, true] {
            let file = ac18(&data(0..0), compressed, LEN);
            let twice = |section: &mut DwgSectionInfo| {
                section.pages.truncate(2);
                section.pages[1] = section.pages[0].clone();
                section.page_count = 2;
                section.compressed_size = 64;
            };
            assert!(!answer(&file, TEMPLATE, twice));
        }
    }

    #[test]
    fn a_page_listed_at_another_place_supplies_no_section() {
        for compressed in [false, true] {
            let file = ac18(&data(0..0), compressed, LEN);
            let elsewhere = |section: &mut DwgSectionInfo| {
                section.pages.truncate(1);
                section.pages[0].offset = 1;
                section.page_count = 1;
                section.compressed_size = 32;
            };
            assert!(!answer(&file, TEMPLATE, elsewhere));
        }
    }

    #[test]
    fn another_count_of_pages_than_is_listed_supplies_no_section() {
        for compressed in [false, true] {
            let file = ac18(&data(0..0), compressed, LEN);
            for count in [0, 3, 5, u64::MAX] {
                let stated = |section: &mut DwgSectionInfo| section.page_count = count;
                assert!(!answer(&file, TEMPLATE, stated), "{count} pages stated for four");
            }
            let empty = |section: &mut DwgSectionInfo| {
                section.pages.clear();
                section.page_count = u64::MAX;
                section.compressed_size = 0;
            };
            assert!(!answer(&file, TEMPLATE, empty), "a count below zero beside no length");
        }
    }

    /// Both pages whole, uncut and where they are listed: the second lies
    /// within the first.
    #[test]
    fn overlapping_pages_supply_no_section() {
        let mut out = Cursor::new(Vec::new());
        let mut writer = DwgFileHeaderWriterAC18::new(AC1024, 0, &mut out).unwrap();
        let bytes = data(0..0);
        writer.add_section_paged_to(&mut out, TEMPLATE, &bytes[..64], false, 64, 64, 0).unwrap();
        writer.add_section_paged_to(&mut out, HEADER, &bytes[..64], false, 32, 64, 0).unwrap();
        writer.write_file(&mut out).unwrap();
        let file = out.into_inner();
        assert!(answer(&file, TEMPLATE, |_| {}));
        let within = entry(&mut open(&file, false).1, HEADER).pages[1].clone();
        assert_eq!(within.offset, 32);
        let overlap = |section: &mut DwgSectionInfo| {
            section.pages.push(within.clone());
            section.page_count = 2;
        };
        assert!(!answer(&file, TEMPLATE, overlap));
    }

    #[test]
    fn the_answer_stays_within_the_limit_on_the_whole_read_and_is_not_charged() {
        let file = ac18(&data(64..LEN), false, 64);
        // The section, and eight bytes for each of its two listed pages.
        let needed = LEN + 2 * 8;
        // What the reading of the drawing used before, and what it left.
        const USED: usize = 1000;
        for (left, whole) in [(0, false), (needed - 1, false), (needed, true)] {
            let (mut reader, info) = open(&file, false);
            reader.options.max_decompressed_bytes = Some(USED + left);
            reader.decompressed_bytes_used = USED;
            assert_eq!(reader.supplies_whole_section(TEMPLATE, &info), whole, "{left} bytes left");
            assert_eq!(reader.decompressed_bytes_used, USED, "{left} bytes left: charged");
        }
    }

    /// A locator may state any length: what the file does not hold is not
    /// allocated.
    #[test]
    fn a_locator_that_runs_past_the_file_supplies_no_section() {
        let mut writer = DwgFileHeaderWriterAC15::new(AC1015);
        writer.add_section(TEMPLATE, data(0..0));
        let mut out = Cursor::new(Vec::new());
        writer.write_file(&mut out).unwrap();
        let file = out.into_inner();
        for failsafe in [false, true] {
            let (mut reader, mut info) = open(&file, failsafe);
            let (offset, size) = info.section_locators[TEMPLATE];
            // Only what lies in the file is charged, before the answer is no.
            reader.options.max_decompressed_bytes = Some(file.len());
            for size in [size + file.len() as i64, i64::from(i32::MAX)] {
                info.section_locators.insert(TEMPLATE.into(), (offset, size));
                assert!(!reader.supplies_whole_section(TEMPLATE, &info));
            }
        }
    }
}

#[cfg(test)]
mod section_recovery_tests {
    use super::*;

    fn ac15_info(offset: i64, size: i64) -> DwgFileHeaderInfo {
        DwgFileHeaderInfo {
            version_string: "AC1015".to_owned(),
            version: DwgVersion::AC15,
            acad_maintenance_version: 0,
            maintenance_word: None,
            preview_address: 0,
            dwg_version: 0,
            app_release_version: 0,
            code_page: 0,
            security_type: 0,
            summary_info_addr: 0,
            vba_project_addr: 0,
            ac21_metadata: None,
            ac21_header_crc: None,
            ac21_unknown_key: None,
            ac21_compressed_data_crc: None,
            page_records: HashMap::new(),
            section_descriptors: Vec::new(),
            section_locators: HashMap::from([("AcDb:Header".to_owned(), (offset, size))]),
            objects_base_offset: 0,
            is_ac18_format: false,
        }
    }

    fn ac18_info(page_number: i64) -> DwgFileHeaderInfo {
        DwgFileHeaderInfo {
            version_string: "AC1018".to_owned(),
            version: DwgVersion::AC18,
            acad_maintenance_version: 0,
            maintenance_word: None,
            preview_address: 0,
            dwg_version: 0,
            app_release_version: 0,
            code_page: 0,
            security_type: 0,
            summary_info_addr: 0,
            vba_project_addr: 0,
            ac21_metadata: None,
            ac21_header_crc: None,
            ac21_unknown_key: None,
            ac21_compressed_data_crc: None,
            page_records: HashMap::new(),
            section_descriptors: vec![DwgSectionInfo {
                name: "AcDb:Header".to_owned(),
                compressed_size: 8,
                decompressed_size: 8,
                encrypted: 0,
                hash_code: 0,
                encoding: 0,
                page_count: 1,
                pages: vec![DwgPageCrcInfo {
                    page_number,
                    offset: 0,
                    size: 0,
                    decompressed_size: 8,
                    compressed_size: 0,
                    checksum: 0,
                    crc: 0,
                }],
            }],
            section_locators: HashMap::new(),
            objects_base_offset: 0,
            is_ac18_format: true,
        }
    }

    #[test]
    fn ac15_failsafe_keeps_readable_prefix_after_truncated_section() {
        let stream = Cursor::new(vec![0, 1, 2, 3, 4]);
        let mut reader = DwgReader::from_stream_with_options(stream, DwgReadOptions::failsafe());
        let bytes = reader
            .get_section_buffer("AcDb:Header", &ac15_info(2, 10))
            .unwrap();
        assert_eq!(bytes, vec![2, 3, 4]);
        assert_eq!(reader.pending_diagnostics.len(), 1);
        assert_eq!(reader.pending_diagnostics[0].code, "section-read-truncated");
    }

    #[test]
    fn ac15_strict_mode_still_rejects_truncated_section() {
        let stream = Cursor::new(vec![0, 1, 2, 3, 4]);
        let mut reader = DwgReader::from_stream(stream);
        reader.get_section_buffer("AcDb:Header", &ac15_info(2, 10)).unwrap_err();
    }

    #[test]
    fn ac18_failsafe_skips_missing_page_and_preserves_section_offsets() {
        let mut reader = DwgReader::from_stream_with_options(
            Cursor::new(Vec::new()),
            DwgReadOptions::failsafe(),
        );
        let bytes = reader
            .get_section_buffer("AcDb:Header", &ac18_info(7))
            .unwrap();
        assert_eq!(bytes, vec![0; 8]);
        assert_eq!(reader.pending_diagnostics.len(), 1);
        assert_eq!(reader.pending_diagnostics[0].code, "section-page-skipped");
    }

    #[test]
    fn ac18_strict_mode_still_rejects_missing_page() {
        let mut reader = DwgReader::from_stream(Cursor::new(Vec::new()));
        reader.get_section_buffer("AcDb:Header", &ac18_info(7)).unwrap_err();
    }
}

/// The current text and dimension styles' names from their handles: a DWG stores only the handles, and the
/// names stayed "Standard", so a drawing read from DWG lost its current styles (and wrote them as Standard).
/// Ported from CADCraft's DWG bridge (storytold/cadcraft #1051; MIT OR Apache-2.0).
fn current_style_names(doc: &mut crate::document::CadDocument) {
    let h = doc.header.current_text_style_handle;
    if let Some(s) = doc
        .text_styles
        .iter()
        .find(|s| !h.is_null() && s.handle == h)
    {
        doc.header.current_text_style_name = s.name.clone();
    }
    let h = doc.header.current_dimstyle_handle;
    if let Some(s) = doc
        .dim_styles
        .iter()
        .find(|s| !h.is_null() && s.handle == h)
    {
        doc.header.current_dimstyle_name = s.name.clone();
    }
}

/// The current model and paper space UCS names from the header's UCSNAME
/// handles: a DWG stores only the handles of the named UCS records.
fn current_ucs_names(doc: &mut crate::document::CadDocument) {
    let name = |doc: &crate::document::CadDocument, handle: crate::types::Handle| {
        doc.ucss
            .iter()
            .find(|u| !handle.is_null() && u.handle == handle)
            .map(|u| u.name.clone())
    };
    if let Some(n) = name(doc, doc.header.model_space_ucs_handle) {
        doc.header.model_space_ucs_name = n;
    }
    if let Some(n) = name(doc, doc.header.paper_space_ucs_handle) {
        doc.header.paper_space_ucs_name = n;
    }
}

#[cfg(test)]
mod roundtrip_gradient_tests {
    use super::recover_roundtrip_gradients;
    use crate::document::CadDocument;
    use crate::entities::{EntityType, Hatch};
    use crate::objects::{Dictionary, ObjectType};
    use crate::xdata::{ExtendedDataRecord, XDataValue};

    #[test]
    fn a_dictionary_key_cut_inside_a_character_is_not_the_roundtrip_key() {
        let mut document = CadDocument::new();
        let xdictionary = document.allocate_handle();
        let mut dictionary = Dictionary::new();
        dictionary.handle = xdictionary;
        // 18 ASCII bytes and a two-byte character: byte 19 falls inside it.
        dictionary.entries.push(("ACAD_XREC_ROUNDTRIé".to_owned(), document.allocate_handle()));
        document.objects.insert(xdictionary, ObjectType::Dictionary(dictionary));
        let mut hatch = Hatch::solid();
        hatch.common.xdictionary_handle = Some(xdictionary);
        for (app, aci) in [("GradientColor1ACI", 1), ("GradientColor2ACI", 5)] {
            let mut record = ExtendedDataRecord::new(app);
            record.add_value(XDataValue::Integer16(aci));
            hatch.common.extended_data.add_record(record);
        }
        let handle = document.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();

        recover_roundtrip_gradients(&mut document);

        let Some(EntityType::Hatch(hatch)) = document.get_entity(handle) else {
            panic!("expected EntityType::Hatch");
        };
        assert!(!hatch.gradient_color.enabled, "no roundtrip XRecord, so the hatch stays solid");
    }
}

#[cfg(test)]
mod mtext_2008_roundtrip_tests {
    use super::{apply_mtext_2008_roundtrip, mtext_roundtrip_checksum};
    use crate::document::CadDocument;
    use crate::entities::{EntityType, MText};
    use crate::objects::{Dictionary, ObjectType, XRecord};

    /// An MTEXT with `legacy` contents whose round-trip record has `checksum`.
    fn read_back(legacy: &str, checksum: f64) -> String {
        let mut document = CadDocument::new();
        let xdictionary = document.allocate_handle();
        let record = document.allocate_handle();
        let mut dictionary = Dictionary::new();
        dictionary.handle = xdictionary;
        dictionary.entries.push(("ACAD_MTEXT_2008_RT".to_owned(), record));
        document.objects.insert(xdictionary, ObjectType::Dictionary(dictionary));
        let mut xrecord = XRecord::new();
        xrecord.handle = record;
        xrecord.add_double(40, checksum);
        xrecord.add_string(1, "\\pxqc;PANIC BAR FIRE ");
        xrecord.add_string(1, "EXIT\\PDOOR");
        document.objects.insert(record, ObjectType::XRecord(xrecord));
        let mut mtext = MText::new();
        mtext.value = legacy.to_owned();
        mtext.common.xdictionary_handle = Some(xdictionary);
        let handle = document.add_entity(EntityType::MText(Box::new(mtext))).unwrap();

        apply_mtext_2008_roundtrip(&mut document);

        let Some(EntityType::MText(mtext)) = document.get_entity(handle) else {
            panic!("expected EntityType::MText");
        };
        mtext.value.clone()
    }

    #[test]
    fn the_checksum_is_the_position_weighted_sum_of_the_legacy_text() {
        // ATMOS-DC22S.dwg (libredwg test data): 116634 for this legacy text.
        let legacy = "\\pi102.25;{\\f@Arial Unicode MS|b1|i0|c0|p34;A T M O S}";
        assert_eq!(mtext_roundtrip_checksum(legacy), 116634.0);
    }

    #[test]
    fn a_matching_record_gives_the_2008_contents() {
        let legacy = "PANIC BAR \\PFIRE \\PEXIT\\PDOOR";
        let sum = mtext_roundtrip_checksum(legacy);
        assert_eq!(read_back(legacy, sum), "\\pxqc;PANIC BAR FIRE EXIT\\PDOOR");
    }

    #[test]
    fn a_legacy_text_edited_since_keeps_its_edit() {
        let legacy = "PANIC BAR \\PFIRE \\PEXIT\\PDOOR";
        let sum = mtext_roundtrip_checksum("an older text");
        assert_eq!(read_back(legacy, sum), legacy);
    }
}
