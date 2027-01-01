//! The records of a written drawing by their bytes, for tests that hold one
//! file against another without the library's document between them.

#![allow(dead_code, reason = "each test file uses a part of it")]

use acadrust::io::dwg::crc::{crc16, CRC16_SEED};
use acadrust::io::dwg::dwg_stream_readers::handle_reader::read_handles;
use acadrust::io::dwg::dwg_stream_readers::merged_reader::DwgMergedReader;
use acadrust::io::dwg::dwg_stream_readers::object_reader::{DwgObjectReader, EntityCommonData};
use acadrust::{CadDocument, DwgReadOptions, DwgReader, DwgWriter, DxfVersion, EntityType};
use std::{collections::BTreeMap, io::Cursor};

/// The formats in which a drawn record can go back by its bytes.
pub const FORMATS: [DxfVersion; 5] =
    [DxfVersion::AC1018, DxfVersion::AC1021, DxfVersion::AC1024, DxfVersion::AC1027, DxfVersion::AC1032];

/// The two ways of reading a drawing.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Reading {
    Ordinary,
    Stored,
}

pub const READINGS: [Reading; 2] = [Reading::Ordinary, Reading::Stored];

fn reader(source: &[u8], reading: Reading) -> DwgReader<Cursor<&[u8]>> {
    let reader = DwgReader::from_stream(Cursor::new(source));
    match reading {
        Reading::Ordinary => reader,
        Reading::Stored => reader.with_stored_form(),
    }
}

pub fn read(source: &[u8], reading: Reading) -> CadDocument {
    reader(source, reading).read().unwrap_or_else(|error| panic!("{reading:?}: {error}"))
}

/// The words of the error where the drawing is refused.
pub fn try_read(source: &[u8], reading: Reading) -> Result<CadDocument, String> {
    reader(source, reading).read().map_err(|error| error.to_string())
}

pub fn read_visiting(
    source: &[u8],
    reading: Reading,
    visit: impl FnMut(&CadDocument, EntityType) -> Option<EntityType>,
) -> CadDocument {
    reader(source, reading).read_visiting(visit).unwrap_or_else(|error| panic!("{reading:?}: {error}"))
}

pub fn write(document: &CadDocument) -> Vec<u8> {
    DwgWriter::write_to_vec(document).expect("write drawing")
}

/// The records of a file, each at the place that the file's index gives.
pub struct Records {
    pub version: DxfVersion,
    pub index: BTreeMap<u64, usize>,
    objects: Vec<u8>,
    decoder: DwgObjectReader,
}

impl Records {
    pub fn of(file: &[u8]) -> Self {
        let mut reader = DwgReader::from_stream(Cursor::new(file));
        let info = reader.read_file_header().expect("file header");
        let version = DxfVersion::parse(&info.version_string).expect("format");
        let handles = reader.get_section_buffer("AcDb:Handles", &info).expect("index");
        let index = read_handles(&handles)
            .expect("index")
            .into_iter()
            .map(|(handle, place)| (handle, usize::try_from(place - info.objects_base_offset).expect("place")))
            .collect();
        let objects = reader.get_section_buffer("AcDb:AcDbObjects", &info).expect("records");
        let decoder = DwgObjectReader::new(objects.clone(), version, Default::default()).expect("records");
        Self { version, index, objects, decoder }
    }

    pub fn holds(&self, handle: u64) -> bool {
        self.index.contains_key(&handle)
    }

    fn place(&self, handle: u64) -> usize {
        *self.index.get(&handle).unwrap_or_else(|| panic!("{handle:X} is not in the index"))
    }

    /// A record from its length to its checksum.
    pub fn bytes(&self, handle: u64) -> &[u8] {
        let start = self.place(handle);
        let word = u16::from_le_bytes([self.objects[start], self.objects[start + 1]]);
        assert!(word < 0x8000, "{handle:X}: the length of a record in these tests is one word");
        // From AC1024 on the length of the references stands behind it.
        let mut head = 2;
        if self.version >= DxfVersion::AC1024 {
            head += 1 + self.objects[start + 2..].iter().take_while(|byte| **byte & 0x80 != 0).count();
        }
        &self.objects[start..start + head + usize::from(word) + 2]
    }

    pub fn checksum_is_right(&self, handle: u64) -> bool {
        let (body, sum) = self.bytes(handle).split_at(self.bytes(handle).len() - 2);
        sum == crc16(CRC16_SEED, body).to_le_bytes()
    }

    pub fn kind(&self, handle: u64) -> i16 {
        self.decoder.type_code_at(self.place(handle)).unwrap_or_else(|error| panic!("{handle:X}: {error}"))
    }

    /// The handle that a record of any kind states as its own.
    pub fn stated_handle(&self, handle: u64) -> u64 {
        let (kind, mut bits) = self
            .decoder
            .read_record_at(self.place(handle))
            .unwrap_or_else(|error| panic!("{handle:X}: {error}"));
        self.decoder.read_common_data(&mut bits, kind).handle
    }

    /// A drawn record's common data, and the reader behind it.
    pub fn drawn(&self, handle: u64) -> (EntityCommonData, DwgMergedReader) {
        let (kind, mut bits) = self
            .decoder
            .read_record_at(self.place(handle))
            .unwrap_or_else(|error| panic!("{handle:X}: {error}"));
        let common = self.decoder.read_common_entity_data(&mut bits, kind);
        (common, bits)
    }

    /// A drawn record, framed as a file holds it, with another word on its
    /// owner: the mode says "the active paper space" (1) or "model space" (2),
    /// or 0, where the owner's handle stands among the references. No other bit
    /// is changed.
    pub fn with_owner(&self, handle: u64, mode: u64, owner: Option<u64>) -> Vec<u8> {
        assert_eq!(mode == 0, owner.is_some(), "an owner is written out in mode 0 alone");
        let (kind, mut reader) = self
            .decoder
            .read_record_at(self.place(handle))
            .unwrap_or_else(|error| panic!("{handle:X}: {error}"));
        self.decoder.read_common_data(&mut reader, kind);
        assert!(!reader.read_bit(), "{handle:X}: a record without a picture");
        let at = usize::try_from(reader.position_in_bits()).unwrap();
        let start = usize::try_from(reader.handle_start()).unwrap();
        let bytes = reader.raw_merged_data();
        // The owner is the first reference: a code, a length and the handle.
        let skipped = if bits(&bytes, at, 2) == 0 { 8 + 8 * bits(&bytes, start + 4, 4) as usize } else { 0 };
        let mut references: Vec<u8> = Vec::new();
        if let Some(owner) = owner {
            let length = (64 - owner.leading_zeros()).div_ceil(8);
            references.push(0x40 | length as u8);
            references.extend_from_slice(&owner.to_be_bytes()[8 - length as usize..]);
        }
        let all = (0..start)
            .map(|bit| match bit.checked_sub(at) {
                Some(place @ 0..=1) => mode >> (1 - place) & 1,
                _ => bits(&bytes, bit, 1),
            })
            .chain((0..references.len() * 8).map(|bit| bits(&references, bit, 1)))
            .chain((start + skipped..bytes.len() * 8).map(|bit| bits(&bytes, bit, 1)))
            .collect::<Vec<_>>();
        // The references moved by whole bytes, so the record still ends with one.
        let merged: Vec<u8> =
            all.as_chunks::<8>().0.iter().map(|byte| byte.iter().fold(0, |value, bit| value << 1 | *bit as u8)).collect();
        assert_eq!(merged.len() * 8, all.len(), "{handle:X}: whole bytes");
        framed(self.version, &merged, (all.len() - start) as i64)
    }

    pub fn common(&self, handle: u64) -> EntityCommonData {
        self.drawn(handle).0
    }
}

/// Every reference of a drawn record's common data that names something.
pub fn named_in(common: &EntityCommonData) -> Vec<(&'static str, u64)> {
    let mut named = vec![("layer", common.layer_handle)];
    named.push(("owner", common.owner_handle));
    named.push(("line type", common.linetype_handle));
    named.extend(common.reactors.iter().map(|reactor| ("reactor", *reactor)));
    named.extend(
        [
            ("extension dictionary", common.xdictionary_handle),
            ("material", common.material_handle),
            ("plot style", common.plotstyle_handle),
            ("book colour", common.color_book_handle),
            ("full visual style", common.full_visual_style_handle),
            ("face visual style", common.face_visual_style_handle),
            ("edge visual style", common.edge_visual_style_handle),
        ]
        .into_iter()
        .filter_map(|(what, handle)| Some((what, handle?))),
    );
    named.retain(|(_, handle)| *handle != 0);
    named
}

/// All that is wrong at once, so that one run shows every case.
pub fn assert_none(wrong: &[String]) {
    assert!(wrong.is_empty(), "{} cases:\n{}", wrong.len(), wrong.join("\n"));
}

/// The drawing read without the bytes of its records, so that a save makes
/// every one of them from the document: what a save writes where no stored
/// record is used.
pub fn read_without_bytes(source: &[u8], reading: Reading) -> CadDocument {
    let options = DwgReadOptions::default().without_roundtrip_data();
    let reader = DwgReader::from_stream_with_options(Cursor::new(source), options);
    let mut reader = match reading {
        Reading::Ordinary => reader,
        Reading::Stored => reader.with_stored_form(),
    };
    reader.read().unwrap_or_else(|error| panic!("{reading:?} without bytes: {error}"))
}

/// `file` with other bytes for the parts that `changed` names, put together
/// anew by the public writer of its container.
pub fn with_sections(file: &[u8], changed: &[(&str, Vec<u8>)]) -> Vec<u8> {
    use acadrust::io::dwg::file_headers::{DwgFileHeaderWriterAC18, DwgFileHeaderWriterAC21};
    let mut reader = DwgReader::from_stream(Cursor::new(file));
    let info = reader.read_file_header().expect("file header");
    let version = DxfVersion::parse(&info.version_string).expect("format");
    assert!(version >= DxfVersion::AC1018, "{version:?}: another container");
    let mut entries: Vec<_> = info.section_descriptors.iter().collect();
    if version == DxfVersion::AC1021 {
        // Its list has an order of its own; keep the places in the file.
        entries.sort_by_key(|entry| {
            entry.pages.first().map(|page| info.page_records[&(page.page_number as i32)].0)
        });
    }
    let parts: Vec<_> = entries
        .into_iter()
        .map(|entry| {
            let bytes = match changed.iter().find(|(name, _)| *name == entry.name) {
                Some((_, bytes)) => bytes.clone(),
                None if entry.pages.is_empty() => vec![0; entry.compressed_size as usize],
                None => reader.get_section_buffer(&entry.name, &info).expect("part"),
            };
            (entry, bytes)
        })
        .collect();
    let mut out = Cursor::new(Vec::new());
    if version == DxfVersion::AC1021 {
        let mut writer = DwgFileHeaderWriterAC21::new(version, &mut out).expect("container");
        for (entry, bytes) in &parts {
            writer.add_section(&mut out, &entry.name, bytes).expect("part");
        }
        writer.write_file(&mut out).expect("container");
    } else {
        let mut writer =
            DwgFileHeaderWriterAC18::new(version, info.acad_maintenance_version, &mut out).expect("container");
        writer.set_code_page(info.code_page);
        for (entry, bytes) in &parts {
            let page = entry.decompressed_size as usize;
            writer.add_section(&mut out, &entry.name, bytes, entry.encoding == 2, page).expect("part");
        }
        writer.write_file(&mut out).expect("container");
    }
    out.into_inner()
}

/// `file` with each of these records behind all others, and its index giving
/// them for their handles.
pub fn with_records(file: &[u8], records: &[(u64, Vec<u8>)]) -> Vec<u8> {
    let held = Records::of(file);
    let mut index = held.index;
    let mut objects = held.objects;
    for (handle, record) in records {
        index.insert(*handle, objects.len());
        objects.extend_from_slice(record);
    }
    let pairs: Vec<(u64, i64)> = index.into_iter().map(|(handle, place)| (handle, place as i64)).collect();
    let index = acadrust::io::dwg::dwg_stream_writers::handle_writer::write_handles(&pairs, 0);
    with_sections(file, &[("AcDb:Handles", index), ("AcDb:AcDbObjects", objects)])
}

/// A part of a file by its name.
pub fn section(file: &[u8], name: &str) -> Vec<u8> {
    let mut reader = DwgReader::from_stream(Cursor::new(file));
    let info = reader.read_file_header().expect("file header");
    reader.get_section_buffer(name, &info).unwrap_or_else(|error| panic!("{name}: {error}"))
}

/// `bytes`, the merged data of a record of which the last `references` bits
/// are its references, framed as a file holds it.
pub fn framed(version: DxfVersion, bytes: &[u8], references: i64) -> Vec<u8> {
    let mut record = u16::try_from(bytes.len()).expect("short record").to_le_bytes().to_vec();
    if version >= DxfVersion::AC1024 {
        let mut length = references;
        while length > 0x7f {
            record.push(length as u8 & 0x7f | 0x80);
            length >>= 7;
        }
        record.push(length as u8);
    }
    record.extend_from_slice(bytes);
    record.extend(crc16(CRC16_SEED, &record).to_le_bytes());
    record
}

/// The number that `count` bits from the bit place `at` make.
pub fn bits(bytes: &[u8], at: usize, count: usize) -> u64 {
    (at..at + count).fold(0, |value, bit| value << 1 | u64::from(bytes[bit / 8] >> (7 - bit % 8) & 1))
}

pub fn read_visiting_without_bytes(
    source: &[u8],
    reading: Reading,
    visit: impl FnMut(&CadDocument, EntityType) -> Option<EntityType>,
) -> CadDocument {
    let options = DwgReadOptions::default().without_roundtrip_data();
    let reader = DwgReader::from_stream_with_options(Cursor::new(source), options);
    let mut reader = match reading {
        Reading::Ordinary => reader,
        Reading::Stored => reader.with_stored_form(),
    };
    reader.read_visiting(visit).unwrap_or_else(|error| panic!("{reading:?} without bytes: {error}"))
}

/// `file` with the number 28 for the line weight of a record that states 29.
/// Both say "by the layer" and are read alike, and a record made anew states
/// 29: so 28 shows that a record was copied.
pub fn stating_28(file: &[u8], handle: u64) -> Vec<u8> {
    let records = Records::of(file);
    let (common, reader) = records.drawn(handle);
    assert_eq!(common.line_weight, 29, "{handle:X}: the number that the library writes");
    // The line weight ends the data that every drawn record has.
    let last = usize::try_from(reader.position_in_bits() - 1).unwrap();
    let mut bytes = reader.raw_merged_data();
    bytes[last / 8] &= !(0x80 >> (last % 8));
    let references = bytes.len() as i64 * 8 - reader.handle_start();
    let file = with_records(file, &[(handle, framed(records.version, &bytes, references))]);
    assert_eq!(Records::of(&file).common(handle).line_weight, 28, "{handle:X}");
    file
}
