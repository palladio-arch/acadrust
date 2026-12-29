//! The second header of a DWG file, AcDb:AuxHeader, holds five save counts and
//! a mark for a file saved by an educational version. These tests show that a
//! sound one is kept whatever its first three bytes are, and that no byte is
//! taken about which the file contradicts itself. Where that touches one of the
//! six values, a save writes those of a new drawing; where it touches only what
//! follows them, the six are kept and the rest is made anew. A read as stored
//! is refused in both cases. A second header that is not carried is told among
//! the parts that a save does not give back.
//!
//! In AC1015 four bytes of it are the place in the file of the record that
//! holds the drawing's properties, or -1. They are no part of what is kept: a
//! save sets them to the place in the file it writes.

use std::io::Cursor;
use std::ops::Range;

use acadrust::io::dwg::checksum::{adler32_checksum, apply_magic_sequence, apply_mask};
use acadrust::io::dwg::compressor_ac21::compress_ac21;
use acadrust::io::dwg::crc::{
    crc16, crc32, dwg_ac21_header_crc64, dwg_ac21_mirrored_crc64, dwg_ac21_normal_crc64,
    dwg_ac21_page_checksum, CRC16_SEED,
};
use acadrust::io::dwg::decompressor_ac18::decompress_ac18;
use acadrust::io::dwg::decompressor_ac21::{decompress_ac21, decompress_copy_n_reordered};
use acadrust::io::dwg::dwg_reader::{DwgFileHeaderInfo, DwgPageCrcInfo};
use acadrust::io::dwg::dwg_stream_readers::handle_reader::read_handles;
use acadrust::io::dwg::dwg_stream_writers::handle_writer::write_handles;
use acadrust::io::dwg::reed_solomon::{
    reed_solomon_decode, reed_solomon_encode, reed_solomon_encode_compact, RS_DATA_PRIM_POLY,
    RS_SYSTEM_PRIM_POLY,
};
use acadrust::document::{DwgPartId, DwgUnwrittenKind};
use acadrust::objects::{ObjectType, XRecord};
use acadrust::types::DxfVersion::{self, AC1015, AC1018, AC1021, AC1024, AC1032};
use acadrust::{CadDocument, DwgReadOptions, DwgReader, DwgWriter};

const AUX: &str = "AcDb:AuxHeader";
const LEGACY: &[u8] = include_bytes!("fixtures/legacy_escapes/ac1015_held_0.dwg");
/// Added to the offset of a page of an AC1021 file.
const AC21_DATA_START: usize = 0x480;

/// First count, its two parts, later count, last count, educational mark.
type Six = (i32, i16, i16, i16, i32, i32);
/// What the library writes for a new drawing.
const FRESH: Six = (1, 1, 0, 1, 1, 0);
const MARK: i32 = 0x0102_0304;
const UNMARKED: Six = (70_027, 3_122, 514, 2_619, 0x0a0b_0c0d, 0);
const MARKED: Six = (70_027, 3_122, 514, 2_619, 0x0a0b_0c0d, MARK);

fn short(bytes: &[u8], at: usize) -> i16 {
    i16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
}

fn long(bytes: &[u8], at: usize) -> i32 {
    i32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn wide(bytes: &[u8], at: usize) -> i64 {
    i64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

fn put(bytes: &mut [u8], at: usize, value: &[u8]) {
    bytes[at..at + value.len()].copy_from_slice(value);
}

/// The end of the last save count, which 16 more bytes follow in both layouts.
fn counts_end(part: &[u8]) -> usize {
    assert!(matches!(part.len(), 123 | 129), "a layout of {} bytes", part.len());
    part.len() - 16
}

fn six_of(part: &[u8]) -> Six {
    let end = counts_end(part);
    let extra = (end - 107) / 3;
    (
        long(part, 7 + extra),
        short(part, 15 + extra),
        short(part, 17 + extra),
        short(part, end - 18),
        long(part, end - 4),
        long(part, end - 24),
    )
}

/// Two bytes outside the six values, one on each side of the last count, that
/// the library leaves zero: they tell a part that was carried from one that
/// was made anew.
fn make_telling(part: &mut [u8]) {
    let end = counts_end(part);
    for (at, value) in [(end - 64, 0x5b), (end + 10, 0x6d)] {
        assert_eq!(part[at], 0);
        part[at] = value;
    }
}

fn differing(a: &[u8], b: &[u8]) -> Vec<usize> {
    assert_eq!(a.len(), b.len(), "of one length");
    (0..a.len()).filter(|&at| a[at] != b[at]).collect()
}

// ── Reading, writing and what is asked of it ────────────────────────────────

fn file_info(file: &[u8]) -> DwgFileHeaderInfo {
    DwgReader::from_stream(Cursor::new(file)).read_file_header().expect("read the file header")
}

fn part_of(file: &[u8]) -> Vec<u8> {
    let info = file_info(file);
    DwgReader::from_stream(Cursor::new(file)).get_section_buffer(AUX, &info).expect("the part")
}

fn read(file: &[u8], recovery: bool) -> Result<CadDocument, String> {
    let options = if recovery { DwgReadOptions::failsafe() } else { DwgReadOptions::default() };
    let mut reader = DwgReader::from_stream_with_options(Cursor::new(file), options);
    reader.read().map_err(|error| error.to_string())
}

fn read_as_stored(file: &[u8]) -> Result<CadDocument, String> {
    let mut reader = DwgReader::from_stream(Cursor::new(file)).with_stored_form();
    reader.read().map_err(|error| error.to_string())
}

fn every_way(file: &[u8]) -> [(&'static str, Result<CadDocument, String>); 3] {
    [
        ("recovery=false", read(file, false)),
        ("recovery=true", read(file, true)),
        ("as stored", read_as_stored(file)),
    ]
}

/// The second header of the drawing written in the format it was read in.
fn rewritten(document: &CadDocument) -> Vec<u8> {
    part_of(&DwgWriter::write_to_vec(document).expect("write the drawing"))
}

/// What a test found wrong, so that one run tells it of every file.
#[derive(Default)]
struct Faults(Vec<String>);

impl Faults {
    /// In the ordinary way the second header is made anew with these values.
    fn unless_made_anew(&mut self, what: &str, file: &[u8], six: Six) {
        let expected = made_anew(version_of(file), six);
        for recovery in [false, true] {
            match read(file, recovery) {
                Ok(document) => {
                    let written = rewritten(&document);
                    if six_of(&written) != six {
                        self.0.push(format!(
                            "{what}, recovery={recovery}: six values {:?}, not {six:?}",
                            six_of(&written)
                        ));
                    } else if written != expected {
                        self.0.push(format!(
                            "{what}, recovery={recovery}: not made anew, other at {:?}",
                            differing(&written, &expected)
                        ));
                    }
                }
                Err(error) => self.0.push(format!("{what}, recovery={recovery}: not read: {error}")),
            }
        }
    }

    /// The file's second header is kept, every byte of it, in both ways of
    /// reading. Its dates and next free handle are those of the main header.
    fn unless_kept(&mut self, what: &str, file: &[u8], part: &[u8]) {
        for (way, read) in every_way(file) {
            match read {
                Ok(document) => {
                    let written = rewritten(&document);
                    if written != part {
                        let first = written.iter().zip(part).position(|(a, b)| a != b);
                        self.0.push(format!(
                            "{what}, {way}: another second header, first at byte {first:?}, \
                             six values {:?}, the file has {:?}",
                            six_of(&written),
                            six_of(part)
                        ));
                    }
                }
                Err(error) => self.0.push(format!("{what}, {way}: not read: {error}")),
            }
        }
    }

    /// The AC1015 file's six values are kept, in every way of reading.
    fn unless_six_kept(&mut self, what: &str, file: &[u8], six: Six) {
        for (way, read) in every_way(file) {
            match read {
                Ok(document) => {
                    let written = six_of(&rewritten(&document));
                    if written != six {
                        self.0.push(format!("{what}, {way}: six values {written:?}, not {six:?}"));
                    }
                }
                Err(error) => self.0.push(format!("{what}, {way}: not read: {error}")),
            }
        }
    }

    /// The AC1015 file's second header is kept, but for the place in it: that is
    /// the one at which the written file has the record of the properties. The
    /// drawing is saved as `edit` leaves it.
    fn unless_kept_but_the_place(
        &mut self,
        what: &str,
        file: &[u8],
        part: &[u8],
        edit: impl Fn(&mut CadDocument),
    ) {
        let record = properties_handle(file);
        for (way, read) in every_way(file) {
            match read {
                Ok(mut document) => {
                    edit(&mut document);
                    let file = DwgWriter::write_to_vec(&document).expect("write the drawing");
                    self.unless_part_is(&format!("{what}, {way}"), &file, part, record);
                }
                Err(error) => self.0.push(format!("{what}, {way}: not read: {error}")),
            }
        }
    }

    /// The written AC1015 file has this record of the properties, or none, and
    /// this second header with the record's place in the file, or -1.
    fn unless_part_is(&mut self, what: &str, file: &[u8], part: &[u8], record: Option<u64>) {
        let written = part_of(file);
        let found = properties_handle(file);
        if found != record {
            self.0.push(format!("{what}: the file has the record {found:?}, not {record:?}"));
        }
        let place = record.and_then(|_| properties_place(file)).unwrap_or(-1);
        if long(&written, PLACE) != place {
            let found = long(&written, PLACE);
            self.0.push(format!("{what}: the place is {found}, not {place}"));
        }
        let rest = differing(&written, part);
        let rest: Vec<_> = rest.into_iter().filter(|at| !(PLACE..PLACE + 4).contains(at)).collect();
        if !rest.is_empty() {
            self.0.push(format!("{what}: other beside the place, at {rest:?}"));
        }
    }

    /// In the ordinary way the drawing is read as its sound twin is, and gets
    /// the second header of a new one, all six values with it.
    fn unless_fresh(&mut self, what: &str, file: &[u8], sound: &[u8]) {
        let sound = read(sound, false).expect("read the sound file");
        assert!(sound.entities().next().is_some(), "the drawing has entities");
        for recovery in [false, true] {
            // A file that is not read is told of below.
            if read(file, recovery).is_ok_and(|document| !document.entities().eq(sound.entities())) {
                self.0.push(format!("{what}, recovery={recovery}: other entities"));
            }
        }
        self.unless_made_anew(what, file, FRESH);
    }

    /// The drawing is read as stored, and gets the second header of a new one.
    fn unless_fresh_as_stored(&mut self, what: &str, file: &[u8]) {
        match read_as_stored(file) {
            Ok(document) => {
                let written = rewritten(&document);
                if written != made_anew(version_of(file), FRESH) {
                    let six = six_of(&written);
                    self.0.push(format!("{what}, as stored: not made anew, six values {six:?}"));
                }
            }
            Err(error) => self.0.push(format!("{what}, as stored: not read: {error}")),
        }
    }

    /// The drawing cannot be read as stored, on account of this part.
    fn unless_refused(&mut self, what: &str, file: &[u8]) {
        match read_as_stored(file) {
            Ok(document) => self.0.push(format!(
                "{what}, as stored: not refused, six values {:?}",
                six_of(&rewritten(&document))
            )),
            Err(error) => {
                if !(error.contains("cannot be read as it is stored") && error.contains(AUX)) {
                    self.0.push(format!("{what}, as stored: refused for another reason: {error}"));
                }
            }
        }
    }

    fn assert_none(self) {
        assert!(self.0.is_empty(), "{} faults:\n{}", self.0.len(), self.0.join("\n"));
    }
}

fn assert_kept(what: &str, file: &[u8], part: &[u8]) {
    let mut faults = Faults::default();
    faults.unless_kept(what, file, part);
    faults.assert_none();
}

// ── AC1015: a locator for each part ─────────────────────────────────────────

fn locator(file: &[u8], number: u8) -> usize {
    let count = long(file, 0x15) as usize;
    (0..count).map(|index| 0x19 + 9 * index).find(|&at| file[at] == number).expect("locator")
}

/// Where the head's checksum lies, behind the locators.
fn head_checksum(file: &[u8]) -> usize {
    0x19 + 9 * long(file, 0x15) as usize
}

fn located(file: &[u8], number: u8) -> (usize, usize) {
    let at = locator(file, number);
    (long(file, at + 1) as usize, long(file, at + 5) as usize)
}

/// The AC1015 fixture with these six values.
fn ac1015(six: Six) -> Vec<u8> {
    let mut file = LEGACY.to_vec();
    let (start, size) = located(&file, 5);
    assert_eq!(size, 123);
    for (at, value) in [(7, six.0), (103, six.4), (83, six.5)] {
        put(&mut file, start + at, &value.to_le_bytes());
    }
    for (at, value) in [(15, six.1), (17, six.2), (89, six.3)] {
        put(&mut file, start + at, &value.to_le_bytes());
    }
    make_telling(&mut file[start..start + size]);
    assert_eq!(six_of(&part_of(&file)), six);
    file
}

/// The numbers of the locators of AcDb:Handles and AcDb:ObjFreeSpace.
const HANDLES: u8 = 2;
const FREE_SPACE: u8 = 3;

/// Puts the place and the size of a part into its locator, and the checksum of
/// the head right.
fn locate(file: &mut [u8], number: u8, start: usize, size: usize) {
    let at = locator(file, number);
    put(file, at + 1, &(start as i32).to_le_bytes());
    put(file, at + 5, &(size as i32).to_le_bytes());
    let end = head_checksum(file);
    let checksum = crc16(CRC16_SEED, &file[..end]);
    put(file, end, &checksum.to_le_bytes());
}

/// Gives locators other numbers, and puts the checksum of the head right.
fn renumber(file: &mut [u8], numbers: &[(u8, u8)]) {
    for &(from, to) in numbers {
        let at = locator(file, from);
        file[at] = to;
    }
    let end = head_checksum(file);
    let checksum = crc16(CRC16_SEED, &file[..end]);
    put(file, end, &checksum.to_le_bytes());
}

/// The second header's first `supplied` bytes at the end of the file, the part
/// with the locator `next` right behind them, and a locator that declares
/// `declared` bytes of the second header.
fn ac1015_before(next: u8, six: Six, supplied: usize, declared: usize) -> Vec<u8> {
    let mut file = ac1015(six);
    let part = part_of(&file);
    let (start, size) = located(&file, next);
    let behind = file[start..start + size].to_vec();
    let part_at = file.len();
    file.extend_from_slice(&part[..supplied]);
    file.extend(behind);
    locate(&mut file, 5, part_at, declared);
    locate(&mut file, next, part_at + supplied, size);
    file
}

/// The drawing with the second header first of the three parts behind the
/// classes, where the fixture has it last.
fn ac1015_behind_the_classes(six: Six) -> Vec<u8> {
    let mut file = ac1015(six);
    let (classes, size) = located(&file, 1);
    let mut at = classes + size;
    let [free, template, aux] = [FREE_SPACE, 4, 5].map(|number| {
        let (start, size) = located(&file, number);
        (number, start, file[start..start + size].to_vec())
    });
    assert_eq!((free.1, template.1), (at, at + free.2.len()), "the three lie in a row");
    assert_eq!(aux.1, template.1 + template.2.len(), "the three lie in a row");
    for (number, _, bytes) in [aux, free, template] {
        put(&mut file, at, &bytes);
        locate(&mut file, number, at, bytes.len());
        at += bytes.len();
    }
    file
}

// ── AC1018 and later: pages with checksums, and two maps ────────────────────

fn converted(version: DxfVersion, six: Six) -> Vec<u8> {
    let mut document = read(&ac1015(six), false).expect("read the fixture");
    document.version = version;
    let file = DwgWriter::write_to_vec(&document).expect("write the drawing");
    assert_eq!(six_of(&part_of(&file)), six);
    file
}

/// The second header of that drawing with the two telling bytes.
fn telling_part(version: DxfVersion, six: Six) -> Vec<u8> {
    let mut part = part_of(&converted(version, six));
    make_telling(&mut part);
    part
}

fn version_of(file: &[u8]) -> DxfVersion {
    DxfVersion::parse(std::str::from_utf8(&file[..6]).unwrap()).expect("a DWG format")
}

/// The second header that the library makes for the drawing in this format,
/// with these six values and nothing else of the source's.
fn made_anew(version: DxfVersion, six: Six) -> Vec<u8> {
    let part = if version == AC1015 {
        // Without its last 16 bytes a second header is not carried.
        let file = ac1015_before(HANDLES, six, 107, 107);
        rewritten(&read(&file, false).expect("read the fixture"))
    } else {
        part_of(&converted(version, six))
    };
    let mut telling = part.clone();
    make_telling(&mut telling);
    assert_eq!((six_of(&part), differing(&part, &telling).len()), (six, 2));
    part
}

fn aux_pages(info: &DwgFileHeaderInfo) -> &[DwgPageCrcInfo] {
    &DwgReader::<Cursor<&[u8]>>::find_section(info, AUX).expect("the part's entry").pages
}

/// Packed data that is one literal run and its end. The run's bytes follow the
/// first two.
fn ac18_literal(data: &[u8]) -> Vec<u8> {
    [&[0, (data.len() - 18) as u8], data, &[0x11, 0, 0]].concat()
}

fn read_system_page(file: &[u8], at: usize) -> (i32, Vec<u8>) {
    let header = &file[at..at + 20];
    let payload = &file[at + 20..][..long(header, 8) as usize];
    let data = if long(header, 12) == 2 {
        decompress_ac18(payload, long(header, 4) as usize)
    } else {
        payload.to_vec()
    };
    (long(header, 0), data)
}

/// A page of a map, not compressed, with its checksum.
fn system_page(kind: i32, data: &[u8]) -> Vec<u8> {
    let size = data.len() as i32;
    let mut header = [kind, size, size, 1, 0].map(i32::to_le_bytes).concat();
    let checksum = adler32_checksum(adler32_checksum(0, &header), data);
    put(&mut header, 16, &checksum.to_le_bytes());
    [&header, data].concat()
}

fn inner_header(file: &[u8]) -> [u8; 0x6c] {
    let mut inner: [u8; 0x6c] = file[0x80..0xec].try_into().unwrap();
    apply_magic_sequence(&mut inner);
    inner
}

/// The rows of the page map while pages are added at the end of a file. No
/// page that was there moves.
struct Paged {
    file: Vec<u8>,
    rows: Vec<(i32, i32)>,
}

impl Paged {
    fn offset_of(&self, id: i32) -> usize {
        let index = self.rows.iter().position(|row| row.0 == id).expect("a mapped page");
        0x100 + self.rows[..index].iter().map(|row| row.1 as usize).sum::<usize>()
    }

    fn unused_id(&self) -> i32 {
        self.rows.iter().map(|row| row.0).max().unwrap() + 1
    }

    /// Give the page's place in the file to a number that no part lists.
    fn retire(&mut self, id: i32) {
        let unused = self.unused_id();
        self.rows.iter_mut().find(|row| row.0 == id).expect("a mapped page").0 = unused;
    }

    /// Where the next page begins, with a row for what lies before it.
    fn next_offset(&mut self) -> usize {
        let end = 0x100 + self.rows.iter().map(|row| row.1 as usize).sum::<usize>();
        self.file.resize(self.file.len().max(end).next_multiple_of(32), 0);
        if end < self.file.len() {
            let gap = (self.unused_id(), (self.file.len() - end) as i32);
            self.rows.push(gap);
        }
        self.file.len()
    }

    fn append(&mut self, id: i32, page: &[u8]) {
        self.file.extend_from_slice(page);
        self.file.resize(self.file.len().next_multiple_of(32), 0);
        self.rows.push((id, page.len().next_multiple_of(32) as i32));
    }
}

/// The drawing with its second header in these packed pages, each at the
/// part's first byte and with right checksums. With each comes the packed
/// length that the section map states for it.
fn ac18_with_pages(version: DxfVersion, pages: &[(&[u8], usize)]) -> Vec<u8> {
    let file = ac18_edited(version, pages, |_, _| {});
    assert_ac18_pages(&file, pages);
    file
}

/// The same with the section map changed by `edit`, which gets the place of the
/// part's entry in it.
fn ac18_edited(
    version: DxfVersion,
    pages: &[(&[u8], usize)],
    edit: impl FnOnce(&mut Vec<u8>, Range<usize>),
) -> Vec<u8> {
    let file = converted(version, MARKED);
    let mut inner = inner_header(&file);
    let (page_map_kind, page_map) = read_system_page(&file, wide(&inner, 0x54) as usize + 0x100);
    let rows = page_map.chunks(8).map(|row| (long(row, 0), long(row, 4))).collect();
    let mut paged = Paged { file, rows };
    let section_map_id = long(&inner, 0x5c);
    let (section_map_kind, mut section_map) =
        read_system_page(&paged.file, paged.offset_of(section_map_id));
    let entry =
        section_map.windows(AUX.len()).position(|name| name == AUX.as_bytes()).unwrap() - 32;
    assert_eq!(long(&section_map, entry + 8), 1, "the part has one page");
    assert_eq!(long(&section_map, entry + 20), 2, "the part is packed");
    let old_id = long(&section_map, entry + 96);
    let at = paged.offset_of(old_id);
    let mut old_header = paged.file[at..at + 32].to_vec();
    apply_mask(&mut old_header, at as u64);
    assert_eq!(wide(&old_header, 16), 0, "the page begins the part");
    paged.retire(old_id);

    let mut listed = Vec::new();
    for &(payload, stated) in pages {
        let at = paged.next_offset();
        let mut header = old_header.clone();
        put(&mut header, 8, &(payload.len() as i32).to_le_bytes());
        let size = (32 + payload.len()).next_multiple_of(32) as i32;
        put(&mut header, 12, &size.to_le_bytes());
        header[24..28].fill(0);
        let data_checksum = adler32_checksum(0, payload);
        put(&mut header, 28, &data_checksum.to_le_bytes());
        let checksum = adler32_checksum(data_checksum, &header);
        put(&mut header, 24, &checksum.to_le_bytes());
        apply_mask(&mut header, at as u64);
        let id = paged.unused_id();
        paged.append(id, &[&header, payload].concat());
        listed.extend(id.to_le_bytes());
        listed.extend((stated as i32).to_le_bytes());
        listed.extend(0_i64.to_le_bytes());
    }
    put(&mut section_map, entry + 8, &(pages.len() as i32).to_le_bytes());
    section_map.splice(entry + 96..entry + 112, listed);
    edit(&mut section_map, entry..entry + 96 + 16 * pages.len());

    paged.retire(section_map_id);
    paged.next_offset();
    paged.append(section_map_id, &system_page(section_map_kind, &section_map));

    let page_map_at = paged.next_offset();
    let size = (20 + 8 * (paged.rows.len() + 1)).next_multiple_of(32) as i32;
    let id = paged.unused_id();
    paged.rows.push((id, size));
    let page_map: Vec<u8> =
        paged.rows.iter().flat_map(|&(id, size)| [id.to_le_bytes(), size.to_le_bytes()].concat()).collect();
    let mut file = paged.file;
    file.extend(system_page(page_map_kind, &page_map));
    file.resize(page_map_at + size as usize, 0);

    put(&mut inner, 0x54, &(page_map_at as u64 - 0x100).to_le_bytes());
    inner[0x68..].fill(0);
    let checksum = crc32(&inner);
    put(&mut inner, 0x68, &checksum.to_le_bytes());
    apply_magic_sequence(&mut inner);
    put(&mut file, 0x80, &inner);
    file
}

/// Changes the number of parts that a section map states, in both its places.
fn count_parts(map: &mut [u8], change: i32) {
    let count = long(map, 0);
    assert_eq!(long(map, 16), count);
    for at in [0, 16] {
        put(map, at, &(count + change).to_le_bytes());
    }
}

/// The library's own reading of the maps finds the pages as they were meant,
/// and both checksums of each are right.
fn assert_ac18_pages(file: &[u8], pages: &[(&[u8], usize)]) {
    let info = file_info(file);
    assert_eq!(aux_pages(&info).len(), pages.len());
    for (listed, &(payload, stated)) in aux_pages(&info).iter().zip(pages) {
        assert_eq!((listed.offset, listed.compressed_size), (0, stated as u64));
        let (at, size) = info.page_records[&(listed.page_number as i32)];
        let at = at as usize;
        assert!(size as usize >= 32 + payload.len(), "the page has room for its data");
        let mut header = file[at..at + 32].to_vec();
        apply_mask(&mut header, at as u64);
        assert_eq!((long(&header, 8) as usize, wide(&header, 16)), (payload.len(), 0));
        assert_eq!(&file[at + 32..][..payload.len()], payload);
        let data_checksum = adler32_checksum(0, payload);
        assert_eq!(long(&header, 28) as u32, data_checksum);
        let checksum = long(&header, 24) as u32;
        header[24..28].fill(0);
        assert_eq!(checksum, adler32_checksum(data_checksum, &header));
    }
}

/// The drawing with this second header in one page.
fn ac18_with(version: DxfVersion, part: &[u8]) -> Vec<u8> {
    let payload = ac18_literal(part);
    let pages: [(&[u8], usize); 1] = [(&payload, payload.len())];
    let file = ac18_edited(version, &pages, |map, entry| {
        put(map, entry.start, &(part.len() as u64).to_le_bytes());
    });
    assert_ac18_pages(&file, &pages);
    file
}

// ── AC1021: pages whose checksums stand in the section map ──────────────────

/// How a page holds the part: as it is, or as one packed literal run.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Form {
    Stored,
    Packed,
}

const FORMS: [Form; 2] = [Form::Stored, Form::Packed];

fn ac21_literal(data: &[u8]) -> Vec<u8> {
    let mut payload = vec![0x0f, (data.len() - 23) as u8];
    let (whole, tail) = data.split_at(data.len() - data.len() % 32);
    for chunk in whole.chunks(32) {
        for lane in chunk.chunks(8).rev() {
            payload.extend_from_slice(lane);
        }
    }
    let places: [u8; 32] = std::array::from_fn(|index| index as u8);
    let mut order = [0; 32];
    decompress_copy_n_reordered(&places, 0, &mut order, 0, tail.len());
    let start = payload.len();
    payload.resize(start + tail.len(), 0);
    for (&place, &byte) in order.iter().zip(tail) {
        payload[start + place as usize] = byte;
    }
    payload
}

/// The page's data, and the page with its error correction.
fn ac21_page(part: &[u8], form: Form) -> (Vec<u8>, Vec<u8>) {
    match form {
        Form::Stored => {
            let mut padded = part.to_vec();
            padded.resize(part.len().next_multiple_of(8), 0);
            (part.to_vec(), reed_solomon_encode_compact(&padded, 251))
        }
        Form::Packed => {
            let payload = ac21_literal(part);
            let mut page = vec![0; 255];
            reed_solomon_encode(&payload, &mut page, 1, 251, RS_DATA_PRIM_POLY);
            (payload, page)
        }
    }
}

/// The two sums that the section map states of a page: over the part's bytes,
/// and over the data as the page holds them.
fn ac21_sums(part: &[u8], payload: &[u8]) -> (u64, u64) {
    let crc = dwg_ac21_mirrored_crc64(0, payload.len() as u32, payload);
    (u64::from(dwg_ac21_page_checksum(0, part)), crc)
}

struct Ac21 {
    file: Vec<u8>,
    /// Where the part's page begins in the file.
    page_at: usize,
    page_id: i64,
}

/// The drawing with this second header in one page, whose sums are right.
fn ac21_with(part: &[u8], form: Form) -> Ac21 {
    ac21_stating(part, form, |sums| sums)
}

/// The same with the page's checksum and CRC stated as `state` makes them of
/// the right ones.
fn ac21_stating(part: &[u8], form: Form, state: impl FnOnce((u64, u64)) -> (u64, u64)) -> Ac21 {
    let mut file = converted(AC1021, MARKED);
    let info = file_info(&file);
    let page_id = aux_pages(&info)[0].page_number;
    let (offset, size) = info.page_records[&(page_id as i32)];
    let page_at = AC21_DATA_START + offset as usize;
    let (payload, page) = ac21_page(part, form);
    assert!(page.len() <= size as usize, "the page fits");
    file[page_at..page_at + size as usize].fill(0);
    put(&mut file, page_at, &page);
    let (checksum, crc) = state(ac21_sums(part, &payload));
    let encoding: u64 = if form == Form::Stored { 1 } else { 4 };
    edit_ac21_maps(
        &mut file,
        |_| {},
        |map| {
            let (encoding_at, page) = ac21_aux_entry(map);
            put(map, encoding_at, &encoding.to_le_bytes());
            put(map, encoding_at - 48, &(part.len() as u64).to_le_bytes());
            let sizes = [part.len() as u64, payload.len() as u64];
            for (index, value) in sizes.into_iter().chain([checksum, crc]).enumerate() {
                put(map, page + 24 + 8 * index, &value.to_le_bytes());
            }
        },
    );
    assert_eq!(part_of(&file), part);
    let info = file_info(&file);
    let listed = &aux_pages(&info)[0];
    assert_eq!((listed.checksum, listed.crc), (checksum, crc));
    Ac21 { file, page_at, page_id }
}

/// Where the section map has the part's encoding, and its one page.
fn ac21_aux_entry(map: &[u8]) -> (usize, usize) {
    let name: Vec<u8> = AUX.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    let at = map.windows(name.len()).position(|bytes| bytes == name).expect("the part's entry");
    assert_eq!(wide(map, at - 8), 1, "the part has one page");
    (at - 16, at + name.len())
}

fn read_ac21_map(file: &[u8], at: usize, [packed, whole, correction]: [u64; 3]) -> Vec<u8> {
    let (packed, whole) = (packed as usize, whole as usize);
    let factor = (packed.next_multiple_of(8) * correction as usize).div_ceil(239);
    let mut data = vec![0; factor * 239];
    reed_solomon_decode(&file[at..], &mut data, factor, 239);
    if packed == whole {
        data.truncate(whole);
        return data;
    }
    let mut map = vec![0; whole];
    decompress_ac21(&data, 0, packed as u32, &mut map);
    map
}

/// Writes a map at each of the places. Gives its packed length and its sums,
/// packed and unpacked.
fn write_ac21_map(file: &mut [u8], places: [(usize, usize); 2], map: &[u8], seed: u64) -> [u64; 3] {
    let packed = compress_ac21(map);
    assert!(packed.len() < map.len(), "the map is stored packed");
    let factor = packed.len().next_multiple_of(8).div_ceil(239);
    let mut page = vec![0; factor * 255];
    reed_solomon_encode(&packed, &mut page, factor, 239, RS_SYSTEM_PRIM_POLY);
    for (at, room) in places {
        assert!(page.len() <= room, "the map fits its page");
        put(file, at, &page);
    }
    let packed_crc = dwg_ac21_mirrored_crc64(seed, packed.len() as u32, &packed);
    [packed.len() as u64, packed_crc, dwg_ac21_mirrored_crc64(seed, map.len() as u32, map)]
}

/// Changes the page map and the section map, both copies of each, and puts
/// every checksum over them right.
fn edit_ac21_maps(
    file: &mut [u8],
    edit_pages: impl FnOnce(&mut Vec<u8>),
    edit_sections: impl FnOnce(&mut Vec<u8>),
) {
    let info = file_info(file);
    let mut metadata = info.ac21_metadata.clone().expect("AC1021 metadata");
    let place = |id: u64| {
        let (at, size) = info.page_records[&(id as i32)];
        (AC21_DATA_START + at as usize, size as usize)
    };

    let places = [place(metadata.sections_map_id), place(metadata.sections_map2_id)];
    let sizes = [
        metadata.sections_map_size_compressed,
        metadata.sections_map_size_uncompressed,
        metadata.sections_map_correction_factor,
    ];
    let mut map = read_ac21_map(file, places[0].0, sizes);
    edit_sections(&mut map);
    let sums = write_ac21_map(file, places, &map, metadata.sections_map_crc_seed);
    metadata.sections_map_size_compressed = sums[0];
    metadata.sections_map_size_uncompressed = map.len() as u64;
    metadata.sections_map_correction_factor = 1;
    metadata.sections_map_crc_compressed = sums[1];
    metadata.sections_map_crc_uncompressed = sums[2];

    let places = [place(metadata.pages_map_id), place(metadata.map2_id)];
    let sizes = [
        metadata.pages_map_size_compressed,
        metadata.pages_map_size_uncompressed,
        metadata.pages_map_correction_factor,
    ];
    let mut map = read_ac21_map(file, places[0].0, sizes);
    edit_pages(&mut map);
    let sums = write_ac21_map(file, places, &map, metadata.pages_map_crc_seed);
    let ids: Vec<u64> = page_rows(&map).iter().map(|row| row.1.unsigned_abs()).collect();
    metadata.pages_amount = ids.iter().filter(|&&id| id != 0).count() as u64;
    metadata.pages_max_id = ids.into_iter().max().unwrap();
    metadata.pages_map_size_compressed = sums[0];
    metadata.pages_map_size_uncompressed = map.len() as u64;
    metadata.pages_map_correction_factor = 1;
    metadata.pages_map_crc_compressed = sums[1];
    metadata.pages_map_crc_uncompressed = sums[2];

    metadata.header_crc64 = dwg_ac21_header_crc64(&metadata.to_bytes());
    let bytes = metadata.to_bytes();
    let mut header = [0; 3 * 239];
    reed_solomon_decode(&file[0x80..], &mut header, 3, 239);
    let crc = dwg_ac21_normal_crc64(0, bytes.len() as u32, &bytes);
    put(&mut header, 16, &crc.to_le_bytes());
    put(&mut header, 24, &(-(bytes.len() as i32)).to_le_bytes());
    put(&mut header, 32, &bytes);
    reed_solomon_encode(&header, &mut file[0x80..0x80 + 3 * 255], 3, 239, RS_SYSTEM_PRIM_POLY);
}

/// Adds pages with these sizes and numbers behind the last that an AC1021 page
/// map lists. The empty rows behind that one are not read.
fn add_pages(map: &mut Vec<u8>, pages: &[(i64, i64)]) {
    while map.ends_with(&[0; 16]) {
        map.truncate(map.len() - 16);
    }
    for (size, number) in pages {
        map.extend(size.to_le_bytes());
        map.extend(number.to_le_bytes());
    }
}

/// Size and number of each page that an AC1021 page map lists.
fn page_rows(map: &[u8]) -> Vec<(i64, i64)> {
    map.chunks(16).map(|row| (wide(row, 0), wide(row, 8))).collect()
}

// ── What tells a second header ──────────────────────────────────────────────

/// Some values for each of the first three bytes, where the library writes
/// `ff 77 01`.
const OTHER_BYTES: [u8; 8] = [0x00, 0x03, 0x08, 0x09, 0x2a, 0x5c, 0x91, 0xd4];

/// Gives the file with the second header it is handed, and right checksums.
type Make = Box<dyn Fn(&[u8]) -> Vec<u8>>;

/// The drawing of a format, with a second header put into it.
struct Holder {
    name: String,
    part: Vec<u8>,
    make: Make,
}

fn ac1015_holder() -> Holder {
    let sound = ac1015(MARKED);
    let (start, size) = located(&sound, 5);
    Holder {
        name: "AC1015".into(),
        part: part_of(&sound),
        make: Box::new(move |part| {
            let mut file = sound.clone();
            if part.len() == size {
                put(&mut file, start, part);
            } else {
                let end = file.len();
                file.extend_from_slice(part);
                locate(&mut file, 5, end, part.len());
            }
            file
        }),
    }
}

/// A holder for each container and layout, and for both forms of page where
/// the checksums stand in the section map.
fn holders() -> Vec<Holder> {
    let mut holders = vec![ac1015_holder()];
    let part = telling_part(AC1021, MARKED);
    holders.extend(FORMS.map(|form| Holder {
        name: format!("AC1021 {form:?}"),
        part: part.clone(),
        make: Box::new(move |part| ac21_with(part, form).file),
    }));
    holders.extend([AC1024, AC1032].map(|version| Holder {
        name: format!("{version:?}"),
        part: telling_part(version, MARKED),
        make: Box::new(move |part| ac18_with(version, part)),
    }));
    for Holder { name, part, make } in &holders {
        assert_kept(&format!("{name}, sound"), &make(part), part);
    }
    holders
}

impl Holder {
    /// The file and its second header with these bytes put into it.
    fn with(&self, at: usize, bytes: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let mut part = self.part.clone();
        put(&mut part, at, bytes);
        let file = (self.make)(&part);
        assert_eq!(part_of(&file), part, "the file holds the changed second header");
        (file, part)
    }
}

/// Files that AutoCAD wrote differ in these bytes, so none of them is asked.
#[test]
fn a_second_header_is_kept_whatever_each_of_its_first_three_bytes_is() {
    let holder = ac1015_holder();
    let mut faults = Faults::default();
    for at in 0..3 {
        for value in 0..=u8::MAX {
            let (file, part) = holder.with(at, &[value]);
            faults.unless_kept(&format!("byte {at} is {value:#04x}"), &file, &part);
        }
    }
    faults.assert_none();
}

#[test]
fn a_second_header_with_one_of_its_first_three_bytes_other_is_kept_in_every_container() {
    let mut faults = Faults::default();
    for holder in holders() {
        for at in 0..3 {
            for value in OTHER_BYTES {
                assert_ne!(holder.part[at], value);
                let (file, part) = holder.with(at, &[value]);
                let what = format!("{}, byte {at} is {value:#04x}", holder.name);
                faults.unless_kept(&what, &file, &part);
            }
        }
        let (file, part) = holder.with(0, &[0x2a, 0x91, 0x5c]);
        faults.unless_kept(&format!("{}, all three bytes other", holder.name), &file, &part);
    }
    faults.assert_none();
}

/// A control. The number at byte 3 is that of the format or of a later one: a
/// program that saves in an older format puts its own there. 35 belongs to no
/// format that the library knows; 1 and 255 are the least and the greatest
/// that are taken for such a number.
#[test]
fn a_second_header_with_the_number_of_a_later_format_is_kept() {
    let mut faults = Faults::default();
    for holder in holders() {
        let own = short(&holder.part, 3);
        assert!([23, 27, 29, 33].contains(&own), "{}: number {own}", holder.name);
        for number in [23, 25, 27, 29, 31, 33, 35].into_iter().filter(|&number| number >= own) {
            let (file, part) = holder.with(3, &i16::to_le_bytes(number));
            faults.unless_kept(&format!("{}, number {number}", holder.name), &file, &part);
        }
        for number in [1, 255] {
            let (file, part) = holder.with(3, &i16::to_le_bytes(number));
            faults.unless_kept(&format!("{}, number {number}", holder.name), &file, &part);
        }
    }
    faults.assert_none();
}

/// Without a small number at byte 3 the part is something else. That is no
/// contradiction in the file, so a read as stored goes on, and a new second
/// header is written.
#[test]
fn a_part_without_a_small_number_at_byte_3_is_not_taken() {
    let mut faults = Faults::default();
    for holder in holders() {
        for number in [0_i16, 0x0121] {
            let (file, _) = holder.with(3, &number.to_le_bytes());
            let what = format!("{}, number {number}", holder.name);
            faults.unless_fresh(&what, &file, &(holder.make)(&holder.part));
            faults.unless_fresh_as_stored(&what, &file);
        }
    }
    faults.assert_none();
}

/// The same without the -1 behind the first save count; but AC1015 has the
/// place of a record in those bytes, and nothing is asked of them there.
#[test]
fn a_part_without_the_minus_one_is_taken_in_ac1015_alone() {
    let mut faults = Faults::default();
    for holder in holders() {
        let after_first_count = if holder.part.len() == 129 { 13 } else { 11 };
        assert_eq!(long(&holder.part, after_first_count), -1);
        let (file, part) = holder.with(after_first_count, &5_i32.to_le_bytes());
        let what = format!("{}, no -1", holder.name);
        if version_of(&file) == AC1015 {
            faults.unless_kept_but_the_place(&what, &file, &part, |_| {});
        } else {
            faults.unless_fresh(&what, &file, &(holder.make)(&holder.part));
            faults.unless_fresh_as_stored(&what, &file);
        }
    }
    faults.assert_none();
}

/// AC1015 has a 1 of two bytes at byte 41, which tells a second header there as
/// the -1 does in the later formats. With another low byte or another high byte
/// the part is something else.
#[test]
fn an_ac1015_part_without_the_one_at_byte_41_is_not_taken() {
    let holder = ac1015_holder();
    assert_eq!(short(&holder.part, 41), 1);
    let mut faults = Faults::default();
    for bytes in [[0, 0], [2, 0], [0xff, 0], [1, 1], [1, 0x80]] {
        let (file, _) = holder.with(41, &bytes);
        let what = format!("bytes 41 and 42 are {bytes:02x?}");
        faults.unless_fresh(&what, &file, &(holder.make)(&holder.part));
        faults.unless_fresh_as_stored(&what, &file);
    }
    faults.assert_none();
}

/// A control. Autodesk's own files of the later formats hold other values in
/// the place of that 1, and the -1 tells their second header.
#[test]
fn a_second_header_with_another_value_for_that_one_is_kept_after_ac1015() {
    let mut faults = Faults::default();
    for holder in holders().into_iter().skip(1) {
        let at = if holder.part.len() == 129 { 47 } else { 41 };
        assert_eq!(short(&holder.part, at), 1, "{}", holder.name);
        for bytes in [[0, 0], [2, 0], [1, 1]] {
            let (file, part) = holder.with(at, &bytes);
            assert_ne!(version_of(&file), AC1015);
            let what = format!("{}, bytes {at} and {} are {bytes:02x?}", holder.name, at + 1);
            faults.unless_kept(&what, &file, &part);
        }
    }
    faults.assert_none();
}

// ── What is told of a second header that is not carried ─────────────────────

const ORDINARY: usize = 2;
const EVERY_WAY: usize = 3;

impl Faults {
    /// In the first `ways` of reading the drawing is read as `sound` is and its
    /// save has these six values. A second header with each of these stated
    /// lengths, in this order, is told once as not given back.
    fn unless_told(
        &mut self,
        what: &str,
        file: &[u8],
        sound: &CadDocument,
        (told, six, ways): (&[usize], Six, usize),
    ) {
        let reader = |options| DwgReader::from_stream_with_options(Cursor::new(file), options);
        let readers = [
            ("recovery=false", reader(DwgReadOptions::default())),
            ("recovery=true", reader(DwgReadOptions::failsafe())),
            ("as stored", reader(DwgReadOptions::default()).with_stored_form()),
        ];
        for (way, mut reader) in readers.into_iter().take(ways) {
            let what = format!("{what}, {way}");
            let outcome = match reader.read_with_stats() {
                Ok(outcome) => outcome,
                Err(error) => {
                    self.0.push(format!("{what}: not read: {error}"));
                    continue;
                }
            };
            let document = outcome.document;
            assert!(document.entities().eq(sound.entities()), "{what}: other entities");
            let parts = document.dwg_unwritten_parts();
            let id = DwgPartId::Name(AUX.into());
            let own: Vec<_> = parts.iter().filter(|part| part.id == id).collect();
            let found: Vec<_> = own.iter().map(|part| (part.length, part.kind)).collect();
            let expected: Vec<_> = told
                .iter()
                .map(|&length| (length as u64, DwgUnwrittenKind::CannotBeGivenBack))
                .collect();
            if found != expected {
                self.0.push(format!("{what}: told {found:?}, not {expected:?}"));
            }
            assert!(parts.iter().all(|part| !part.reason.is_empty()), "{what}: no reason");
            let diagnostics = outcome.stats.diagnostics.iter().filter(|diagnostic| {
                diagnostic.code == "part-not-written-back"
                    && diagnostic.section.as_deref() == Some(AUX)
            });
            let messages: Vec<_> = diagnostics.map(|diagnostic| &diagnostic.message).collect();
            if messages.len() != expected.len() {
                self.0.push(format!("{what}: {} diagnostics, not {}", messages.len(), expected.len()));
            }
            for part in own {
                let length = part.length.to_string();
                let tells = |message: &&String| {
                    message.split(|c: char| !c.is_ascii_digit()).any(|digits| digits == length)
                        && message.contains(part.reason)
                };
                if messages.iter().copied().filter(tells).count() != 1 {
                    self.0.push(format!("{what}: not one diagnostic says {part}: {messages:?}"));
                }
            }
            let written = six_of(&rewritten(&document));
            if written != six {
                self.0.push(format!("{what}: six values {written:?}, not {six:?}"));
            }
        }
    }
}

/// Where a layout has the -1 behind the first save count, and the 1 of two
/// bytes that AC1015 is told by.
fn places_of_signs(part: &[u8]) -> (usize, usize) {
    if part.len() == 129 { (13, 47) } else { (11, 41) }
}

/// The file supplies every byte of the part, and the part is no second header,
/// or has another length than one. The drawing is read, and the part is told.
#[test]
fn a_second_header_that_is_not_carried_is_told() {
    let mut faults = Faults::default();
    for Holder { name, part, make } in holders() {
        let sound = read(&make(&part), false).expect("read the sound file");
        assert!(sound.entities().next().is_some(), "the drawing has entities");
        let (minus_one, one) = places_of_signs(&part);
        let changed = |at: usize, bytes: &[u8]| {
            let mut part = part.clone();
            put(&mut part, at, bytes);
            part
        };
        let sign = if name == "AC1015" { changed(one, &[2, 0]) } else { changed(minus_one, &[5]) };
        let end = counts_end(&part);
        for (what, part, six) in [
            ("another number at byte 3", changed(3, &[0x21, 1]), FRESH),
            ("the second sign other", sign, FRESH),
            ("without its last 16 bytes", part[..end].to_vec(), MARKED),
            ("one byte short of the last count", part[..end - 1].to_vec(), FRESH),
            ("six zeros longer", [&part[..], &[0; 6]].concat(), MARKED),
        ] {
            let file = make(&part);
            assert_eq!(part_of(&file), part, "{name}, {what}: the file supplies the part");
            let what = format!("{name}, {what}");
            faults.unless_told(&what, &file, &sound, (&[part.len()], six, EVERY_WAY));
        }
    }
    faults.assert_none();
}

/// The same where the file contradicts itself about the part: an ordinary read
/// tells it, and a read as stored is refused.
#[test]
fn a_second_header_that_the_file_does_not_supply_is_told_or_refused() {
    let mut faults = Faults::default();
    let mut check = |what: &str, file: &[u8], sound: &[u8], length: usize| {
        let sound = read(sound, false).expect("read the sound file");
        faults.unless_told(what, file, &sound, (&[length], FRESH, ORDINARY));
        faults.unless_refused(what, file);
    };
    let part = telling_part(AC1021, MARKED);
    for form in FORMS {
        let file = ac21_stating(&part, form, |(checksum, crc)| (checksum ^ 1, crc)).file;
        check(&format!("{form:?}, wrong checksum"), &file, &ac21_with(&part, form).file, 123);
    }
    for version in [AC1024, AC1032] {
        let part = telling_part(version, MARKED);
        let payload = ac18_literal(&part);
        let file = ac18_with_pages(version, &[(&payload, counts_end(&part) - 22)]);
        let what = format!("{version:?}, the map's length ends before the mark");
        check(&what, &file, &ac18_with(version, &part), part.len());
    }
    faults.assert_none();
}

/// The part is listed with its length and without a page: the file supplies no
/// byte of it. Other parts have pages left out where they hold zeros, and are
/// read as stored; a second header is not all zeros.
#[test]
fn a_second_header_without_a_page_is_told_or_refused() {
    let mut faults = Faults::default();
    for version in [AC1018, AC1021, AC1024, AC1032] {
        let sound = converted(version, MARKED);
        let file = if version == AC1021 {
            let mut file = sound.clone();
            edit_ac21_maps(
                &mut file,
                |_| {},
                |map| {
                    let (encoding, page) = ac21_aux_entry(map);
                    map.drain(page..page + 56);
                    put(map, encoding + 8, &0_u64.to_le_bytes());
                },
            );
            file
        } else {
            ac18_edited(version, &[], |_, _| {})
        };
        let length = part_of(&sound).len();
        let info = file_info(&file);
        let listed = DwgReader::<Cursor<&[u8]>>::find_section(&info, AUX).expect("the entry");
        assert_eq!((listed.compressed_size, listed.pages.len()), (length as u64, 0));

        let what = format!("{version:?}, no page");
        let sound = read(&sound, false).expect("read the sound file");
        faults.unless_told(&what, &file, &sound, (&[length], FRESH, ORDINARY));
        faults.unless_refused(&what, &file);
    }
    faults.assert_none();
}

/// Marks the second header of an AC1021 file as encrypted. The file has no part
/// from which a key could be made.
fn mark_encrypted(file: &mut [u8], mark: u64) {
    edit_ac21_maps(
        file,
        |_| {},
        |map| {
            let (encoding, _) = ac21_aux_entry(map);
            assert_eq!(wide(map, encoding - 32), 0);
            put(map, encoding - 32, &mark.to_le_bytes());
        },
    );
    let info = file_info(file);
    let find = |name| DwgReader::<Cursor<&[u8]>>::find_section(&info, name);
    assert_eq!(find(AUX).expect("the entry").encrypted, mark);
    assert!(find("AcDb:Security").is_none());
}

/// The reason told of the second header, if it is told.
fn told_reason(document: &CadDocument) -> Option<&'static str> {
    let id = DwgPartId::Name(AUX.into());
    document.dwg_unwritten_parts().iter().find(|part| part.id == id).map(|part| part.reason)
}

/// The caller's limit on unpacked bytes leaves out the drawing's summary, which
/// is read before the second header and may be missing. A second header that is
/// lost for a cause of its own is told with that cause.
#[test]
fn a_second_header_is_told_with_its_own_reason_where_the_summary_passes_a_limit() {
    let mut document = read(&converted(AC1021, MARKED), false).expect("read the drawing");
    document.summary_info.comments = "x".repeat(30_000);
    let sound = DwgWriter::write_to_vec(&document).expect("write the drawing");
    let within = |file: &[u8], limit: usize| {
        let options = DwgReadOptions::default().with_max_decompressed_bytes(limit);
        DwgReader::from_stream_with_options(Cursor::new(file), options).read()
    };
    // A limit with which all is read but the summary. The comment alone has
    // 60,000 bytes, so that a step cannot pass over every such limit.
    let limit = (1..100).map(|step| step * 10_000).find(|&limit| {
        within(&sound, limit).is_ok_and(|document| {
            document.summary_info.comments.is_empty()
                && six_of(&rewritten(&document)) == MARKED
                && told_reason(&document).is_none()
        })
    });
    let limit = limit.expect("a limit that leaves out the summary alone");

    let mut marked = sound;
    mark_encrypted(&mut marked, 1);
    let unlimited = read(&marked, false).expect("read the drawing");
    let limited = within(&marked, limit).expect("read without the summary");
    assert_eq!(unlimited.summary_info.comments.len(), 30_000);
    assert_eq!(limited.summary_info.comments, "");
    let reason = told_reason(&unlimited);
    assert!(reason.is_some(), "the loss is told without a limit");
    assert_eq!(told_reason(&limited), reason);
}

/// The section map says that the part is encrypted, and the file has no part
/// from which a key could be made: its bytes cannot be told, though they lie
/// there as they are, with the sums that the map states or with others.
#[test]
fn ac1021_second_header_marked_as_encrypted_without_a_key_is_told_or_refused() {
    let part = telling_part(AC1021, MARKED);
    let mut faults = Faults::default();
    for form in FORMS {
        let sound = ac21_with(&part, form).file;
        assert_kept(&format!("{form:?}, not marked"), &sound, &part);
        let drawing = read(&sound, false).expect("read the sound file");
        for (sums, file) in [
            ("both sums right", sound.clone()),
            ("wrong checksum", ac21_stating(&part, form, |(checksum, crc)| (checksum ^ 1, crc)).file),
            ("wrong CRC", ac21_stating(&part, form, |(checksum, crc)| (checksum, crc ^ 1)).file),
        ] {
            for mark in [1_u64, 2] {
                let mut file = file.clone();
                mark_encrypted(&mut file, mark);
                let what = format!("{form:?}, mark {mark}, {sums}");
                faults.unless_told(&what, &file, &drawing, (&[part.len()], FRESH, ORDINARY));
                faults.unless_refused(&what, &file);
            }
        }
    }
    faults.assert_none();
}

/// Two of the six locators of an AC1015 file name the second header, and the
/// last is the one that is read. Its part is no second header, so both are
/// told, in the order of the head.
#[test]
fn ac1015_second_header_that_the_file_names_twice_and_is_not_carried_is_told_in_order() {
    let sound = ac1015(MARKED);
    let mut file = sound.clone();
    let (start, _) = located(&file, 5);
    file[start + 4] = 1;
    let (free_space, _) = located(&file, FREE_SPACE);
    locate(&mut file, FREE_SPACE, free_space, 777);
    let (first, last) = (locator(&file, FREE_SPACE), locator(&file, 5));
    assert!(first < last);
    renumber(&mut file, &[(FREE_SPACE, 5)]);
    assert_eq!(file_info(&file).section_locators[AUX], (start as i64, 123));

    let mut faults = Faults::default();
    let sound = read(&sound, false).expect("read the sound file");
    faults.unless_told("named twice", &file, &sound, (&[777, 123], FRESH, ORDINARY));
    faults.unless_refused("named twice", &file);
    faults.assert_none();
}

/// Another locator of an AC1015 file names the second header too, and its part
/// begins inside the one that is read, or where that ends. The one that is read
/// ends there.
#[test]
fn ac1015_second_header_ends_where_another_of_its_name_begins() {
    let sound = ac1015(MARKED);
    let drawing = read(&sound, false).expect("read the sound file");
    let part = part_of(&sound);
    let mut faults = Faults::default();
    for (begins, six) in [(106, FRESH), (123, MARKED)] {
        let mut file = sound.clone();
        let (start, _) = located(&file, 5);
        locate(&mut file, FREE_SPACE, start + begins, 17);
        assert!(locator(&file, FREE_SPACE) < locator(&file, 5), "the last is the one read");
        renumber(&mut file, &[(FREE_SPACE, 5)]);
        assert_eq!(file_info(&file).section_locators[AUX], (start as i64, 123));

        let what = format!("another begins at byte {begins}");
        if six == FRESH {
            faults.unless_fresh(&what, &file, &sound);
            faults.unless_told(&what, &file, &drawing, (&[17, 123], six, ORDINARY));
        } else {
            faults.unless_told(&what, &file, &drawing, (&[17], six, ORDINARY));
            for recovery in [false, true] {
                let document = read(&file, recovery).expect("read the drawing");
                assert_eq!(rewritten(&document), part, "{what}, recovery={recovery}");
            }
        }
        faults.unless_refused(&what, &file);
    }
    faults.assert_none();
}

/// The part's name stands in the section map a second time, with another
/// length. The first entry is the one that is read and carried; the other is
/// told, and a read as stored is refused.
#[test]
fn a_second_header_that_the_file_names_twice_is_told_or_refused() {
    let mut faults = Faults::default();
    for version in [AC1024, AC1032] {
        let part = telling_part(version, MARKED);
        let payload = ac18_literal(&part);
        let file = ac18_edited(version, &[(&payload, payload.len())], |map, entry| {
            let mut second = map[entry.clone()].to_vec();
            put(&mut second, 0, &777_u64.to_le_bytes());
            map.splice(entry.end..entry.end, second);
            count_parts(map, 1);
        });
        let sound = read(&ac18_with(version, &part), false).expect("read the sound file");
        let what = format!("{version:?}, named twice");
        faults.unless_told(&what, &file, &sound, (&[777], MARKED, ORDINARY));
        for recovery in [false, true] {
            let document = read(&file, recovery).expect("read the drawing");
            assert_eq!(rewritten(&document), part, "{what}, recovery={recovery}");
        }
        faults.unless_refused(&what, &file);
    }
    faults.assert_none();
}

/// The parts that are told as not given back, by the drawing's list and by the
/// diagnostics.
fn told_in_order(file: &[u8], recovery: bool) -> (Vec<String>, Vec<String>) {
    let options = if recovery { DwgReadOptions::failsafe() } else { DwgReadOptions::default() };
    let outcome = DwgReader::from_stream_with_options(Cursor::new(file), options)
        .read_with_stats()
        .expect("read the drawing");
    let parts = outcome.document.dwg_unwritten_parts();
    let listed = parts.iter().map(|part| part.id.to_string()).collect();
    let diagnostics = outcome.stats.diagnostics.into_iter();
    let told = diagnostics
        .filter(|diagnostic| diagnostic.code == "part-not-written-back")
        .filter_map(|diagnostic| diagnostic.section)
        .collect();
    (listed, told)
}

/// Between two parts that the library does not know, the second header is told
/// in its place in the file's list, by the drawing and by the diagnostics.
#[test]
fn a_second_header_that_is_not_carried_is_told_in_the_order_of_the_file() {
    for version in [AC1024, AC1032] {
        let mut part = telling_part(version, MARKED);
        put(&mut part, 3, &[0x21, 1]);
        let payload = ac18_literal(&part);
        let file = ac18_edited(version, &[(&payload, payload.len())], |map, entry| {
            for (at, name) in [(entry.end, "Vendor:Behind"), (entry.start, "Vendor:Before")] {
                let mut other = vec![0; 96];
                other[8..32].copy_from_slice(&map[entry.start + 8..entry.start + 32]);
                other[8..12].fill(0);
                put(&mut other, 32, name.as_bytes());
                map.splice(at..at, other);
            }
            count_parts(map, 2);
        });
        for recovery in [false, true] {
            let (listed, told) = told_in_order(&file, recovery);
            let order = ["Vendor:Before", AUX, "Vendor:Behind"];
            assert_eq!(listed, order, "{version:?}, recovery={recovery}, the drawing");
            assert_eq!(told, order, "{version:?}, recovery={recovery}, the diagnostics");
        }
    }
}

/// The template stands in the section map twice, alike in name and length, once
/// before the second header and once behind it. The first is the one that is
/// read, so the second header is the first of the two that are lost.
#[test]
fn a_second_header_between_two_entries_of_one_part_is_told_in_the_order_of_the_file() {
    const TEMPLATE: &str = "AcDb:Template";
    for version in [AC1024, AC1032] {
        let mut part = telling_part(version, MARKED);
        put(&mut part, 3, &[0x21, 1]);
        let payload = ac18_literal(&part);
        let file = ac18_edited(version, &[(&payload, payload.len())], |map, aux| {
            let name = |bytes: &[u8]| bytes == TEMPLATE.as_bytes();
            let at = map.windows(TEMPLATE.len()).position(name).expect("the template's entry") - 32;
            let own = at..at + 96 + 16 * long(map, at + 8) as usize;
            let template = map[own.clone()].to_vec();
            map.splice(aux.end..aux.end, template.iter().copied());
            if own.start > aux.start {
                // It lies behind the second header: one goes before it instead.
                map.drain(own.start + template.len()..own.end + template.len());
                map.splice(aux.start..aux.start, template);
            }
            count_parts(map, 1);
        });
        let info = file_info(&file);
        let names = info.section_descriptors.iter().map(|entry| entry.name.as_str());
        let names: Vec<_> = names.filter(|name| [AUX, TEMPLATE].contains(name)).collect();
        assert_eq!(names, [TEMPLATE, AUX, TEMPLATE], "{version:?}");
        for recovery in [false, true] {
            let what = format!("{version:?}, recovery={recovery}");
            let (listed, told) = told_in_order(&file, recovery);
            assert_eq!(listed, [AUX, TEMPLATE], "{what}, the drawing");
            assert_eq!(told, [AUX, TEMPLATE], "{what}, the diagnostics");
        }
    }
}

/// Controls: nothing is told of a second header that is carried, whatever the
/// bytes hold that tell nothing, nor of the place that AC1015 gets anew.
#[test]
fn nothing_is_told_of_a_second_header_that_is_carried() {
    let mut faults = Faults::default();
    for holder in holders() {
        let (minus_one, one) = places_of_signs(&holder.part);
        let sound = read(&(holder.make)(&holder.part), false).expect("read the sound file");
        let other = if holder.name == "AC1015" { (minus_one, [5, 0]) } else { (one, [2, 0]) };
        for (at, bytes) in [(0, [0xff, 0x77]), (0, [0, 0x77]), other] {
            let (file, _) = holder.with(at, &bytes);
            let what = format!("{}, {bytes:02x?} at byte {at}", holder.name);
            faults.unless_told(&what, &file, &sound, (&[], MARKED, EVERY_WAY));
        }
    }
    faults.assert_none();
}

/// A control: nor of one beside a part that the file lists without a place and
/// without a length, as AutoCAD lists AcDb:ObjFreeSpace.
#[test]
fn ac1015_second_header_beside_a_part_without_a_place_is_carried() {
    let sound = ac1015(MARKED);
    let mut file = sound.clone();
    locate(&mut file, FREE_SPACE, 0, 0);
    assert_eq!(located(&file, FREE_SPACE), (0, 0));
    let mut faults = Faults::default();
    let sound = read(&sound, false).expect("read the sound file");
    faults.unless_told("no free space", &file, &sound, (&[], MARKED, ORDINARY));
    for recovery in [false, true] {
        let document = read(&file, recovery).expect("read the drawing");
        assert_eq!(rewritten(&document), part_of(&file), "recovery={recovery}");
    }
    faults.assert_none();
}

/// A control: nor of one that the file does not list.
#[test]
fn nothing_is_told_of_a_second_header_that_is_not_there() {
    let mut faults = Faults::default();
    let mut check = |what: &str, file: &[u8], sound: &[u8]| {
        assert!(!file_info(file).section_locators.contains_key(AUX), "{what}");
        assert!(DwgReader::<Cursor<&[u8]>>::find_section(&file_info(file), AUX).is_none(), "{what}");
        let sound = read(sound, false).expect("read the sound file");
        faults.unless_told(what, file, &sound, (&[], FRESH, EVERY_WAY));
    };
    let sound = ac1015(MARKED);
    let mut file = sound.clone();
    let end = head_checksum(&file);
    assert_eq!(locator(&file, 5) + 9, end, "the last locator");
    file.copy_within(end + 2..end + 18, end - 7);
    put(&mut file, 0x15, &5_i32.to_le_bytes());
    let checksum = crc16(CRC16_SEED, &file[..end - 9]);
    put(&mut file, end - 9, &checksum.to_le_bytes());
    check("AC1015", &file, &sound);
    for version in [AC1024, AC1032] {
        let payload = ac18_literal(&telling_part(version, MARKED));
        let pages: [(&[u8], usize); 1] = [(&payload, payload.len())];
        let file = ac18_edited(version, &pages, |map, entry| {
            map.drain(entry);
            count_parts(map, -1);
        });
        check(&format!("{version:?}"), &file, &ac18_with_pages(version, &pages));
    }
    faults.assert_none();
}

// ── Files that contradict themselves ────────────────────────────────────────

/// One bit of the mark, or of the -1 behind the first count, changes in the
/// page, and the section map still states the sums of the page as it was. A
/// control is the page with the other mark under its own sums.
#[test]
fn ac1021_page_that_fails_its_checksums_gives_no_second_header() {
    let part = telling_part(AC1021, UNMARKED);
    let mut faults = Faults::default();
    for (form, at) in FORMS.into_iter().flat_map(|form| [(form, 83), (form, 12)]) {
        let mut changed = part.clone();
        changed[at] ^= 0x20;
        let sound = ac21_with(&part, form);
        assert_kept(&format!("{form:?}, sound"), &sound.file, &part);
        if at == 83 {
            assert_kept(&format!("{form:?}, right sums"), &ac21_with(&changed, form).file, &changed);
        }

        let (old, _) = ac21_page(&part, form);
        let (new, page) = ac21_page(&changed, form);
        let moved = differing(&old, &new);
        assert_eq!(moved.len(), 1, "one byte of the page's data");
        let mut one_byte = sound.file.clone();
        one_byte[sound.page_at + moved[0]] = new[moved[0]];
        assert_eq!(differing(&sound.file, &one_byte), [sound.page_at + moved[0]]);
        let mut corrected = sound.file.clone();
        put(&mut corrected, sound.page_at, &page);
        let place = sound.page_at..sound.page_at + page.len();
        assert!(differing(&sound.file, &corrected).iter().all(|at| place.contains(at)));
        let (stated, right) = (ac21_sums(&part, &old), ac21_sums(&changed, &new));
        assert!(stated.0 != right.0 && stated.1 != right.1);

        for (what, file) in [
            (format!("{form:?}, byte {at} changed"), one_byte),
            (format!("{form:?}, byte {at} changed, its error correction right"), corrected),
        ] {
            assert_eq!(part_of(&file), changed);
            faults.unless_fresh(&what, &file, &sound.file);
            faults.unless_refused(&what, &file);
        }
    }
    faults.assert_none();
}

/// One of the two sums that the section map states of a sound page is wrong,
/// and the other is right or left out.
#[test]
fn ac1021_page_with_one_wrong_sum_gives_no_second_header() {
    let part = telling_part(AC1021, MARKED);
    let mut faults = Faults::default();
    for form in FORMS {
        let sound = ac21_with(&part, form);
        assert_kept(&format!("{form:?}, sound"), &sound.file, &part);
        for (what, made) in [
            ("checksum", ac21_stating(&part, form, |(checksum, crc)| (checksum ^ 1, crc))),
            ("CRC", ac21_stating(&part, form, |(checksum, crc)| (checksum, crc ^ 1))),
            ("checksum, no CRC", ac21_stating(&part, form, |(checksum, _)| (checksum ^ 1, 0))),
            ("CRC, no checksum", ac21_stating(&part, form, |(_, crc)| (0, crc ^ 1))),
        ] {
            let what = format!("{form:?}, wrong {what}");
            let drawing = read(&sound.file, false).expect("read the sound file");
            faults.unless_told(&what, &made.file, &drawing, (&[part.len()], FRESH, ORDINARY));
            faults.unless_fresh(&what, &made.file, &sound.file);
            faults.unless_refused(&what, &made.file);
        }
    }
    faults.assert_none();
}

/// The part is something else than a second header, which refuses no read as
/// stored; but where its page fails a sum too, the file contradicts itself.
#[test]
fn ac1021_page_with_a_wrong_sum_is_refused_whatever_the_part_holds() {
    let sound = telling_part(AC1021, MARKED);
    let mut faults = Faults::default();
    for form in FORMS {
        let sound_file = ac21_with(&sound, form).file;
        for number in [0_i16, 0x0121] {
            let mut part = sound.clone();
            put(&mut part, 3, &number.to_le_bytes());
            let what = format!("{form:?}, number {number}, no checksum, right CRC");
            let file = ac21_stating(&part, form, |(_, crc)| (0, crc)).file;
            faults.unless_fresh(&what, &file, &sound_file);
            faults.unless_fresh_as_stored(&what, &file);

            let what = format!("{form:?}, number {number}, no checksum, wrong CRC");
            let file = ac21_stating(&part, form, |(_, crc)| (0, crc ^ 1)).file;
            faults.unless_fresh(&what, &file, &sound_file);
            faults.unless_refused(&what, &file);
        }
    }
    faults.assert_none();
}

/// A control: a sum of 0 is one that the program which wrote the file left
/// out, and says nothing against the page.
#[test]
fn ac1021_page_without_stated_sums_is_taken() {
    let part = telling_part(AC1021, MARKED);
    for form in FORMS {
        for (what, made) in [
            ("neither sum", ac21_stating(&part, form, |_| (0, 0))),
            ("no checksum", ac21_stating(&part, form, |(_, crc)| (0, crc))),
            ("no CRC", ac21_stating(&part, form, |(checksum, _)| (checksum, 0))),
        ] {
            assert_kept(&format!("{form:?}, {what}"), &made.file, &part);
        }
    }
}

/// The page's own header and both its checksums speak for all of its data. The
/// section map says that they end before the last count does, or before the
/// mark begins.
#[test]
fn ac18_page_longer_than_the_section_map_states_gives_no_second_header() {
    let mut faults = Faults::default();
    for version in [AC1024, AC1032] {
        let part = telling_part(version, MARKED);
        let payload = ac18_literal(&part);
        let sound = ac18_with_pages(version, &[(&payload, payload.len())]);
        assert_kept(&format!("{version:?}, the lengths agree"), &sound, &part);

        // Two bytes of the packed data come before those of the part.
        let end = 2 + counts_end(&part);
        for (what, stated) in
            [("one byte before the last count ends", end - 1), ("before the mark", end - 24)]
        {
            let file = ac18_with_pages(version, &[(&payload, stated)]);
            // The stated length, and the checksum of the map that states it.
            assert!((1..=8).contains(&differing(&sound, &file).len()));
            let what = format!("{version:?}, the map's length ends {what}");
            faults.unless_fresh(&what, &file, &sound);
            faults.unless_refused(&what, &file);
        }

        // Behind the last count it takes nothing from the six values, and the
        // part is not whole all the same.
        let file = ac18_with_pages(version, &[(&payload, end + 5)]);
        let what = format!("{version:?}, the map's length ends behind the last count");
        faults.unless_made_anew(&what, &file, MARKED);
        faults.unless_refused(&what, &file);
    }
    faults.assert_none();
}

/// A control: the length that the section map states leaves out the end mark of
/// the packed data, or its last byte, and no byte of the part.
#[test]
fn ac18_page_of_which_the_section_map_leaves_out_the_end_mark_is_taken() {
    let mut faults = Faults::default();
    for version in [AC1024, AC1032] {
        let part = telling_part(version, MARKED);
        let payload = ac18_literal(&part);
        for short in [1, 3] {
            let file = ac18_with_pages(version, &[(&payload, payload.len() - short)]);
            faults.unless_kept(&format!("{version:?}, {short} bytes short"), &file, &part);
        }
    }
    faults.assert_none();
}

/// Controls: where the section map states no length for the page, the page is
/// taken by its own, and has to pass its checksums all the same.
#[test]
fn ac18_page_without_a_length_in_the_section_map_is_taken() {
    let mut faults = Faults::default();
    for version in [AC1024, AC1032] {
        let part = telling_part(version, MARKED);
        let sound = ac18_with_pages(version, &[(&ac18_literal(&part), 0)]);
        let what = format!("{version:?}, stated length 0");
        faults.unless_kept(&what, &sound, &part);

        let info = file_info(&sound);
        let (at, _) = info.page_records[&(aux_pages(&info)[0].page_number as i32)];
        // The page's header has its own checksum at byte 24. The mark lies
        // behind it and the first two bytes of the packed data: changed there,
        // the data alone fail, and the header is as it was.
        let mark = 32 + 2 + counts_end(&part) - 24;
        for (checksum, place) in [("header", 24), ("data", mark)] {
            let mut file = sound.clone();
            file[at as usize + place] ^= 1;
            let what = format!("{what}, wrong {checksum} checksum");
            faults.unless_fresh(&what, &file, &sound);
            faults.unless_refused(&what, &file);
        }
    }
    faults.assert_none();
}

/// A whole page, and one laid over it that lacks the last byte of the last
/// count. All checksums are right.
struct ShortOverWhole {
    version: DxfVersion,
    sound: Vec<u8>,
    short_alone: Vec<u8>,
    file: Vec<u8>,
}

fn short_over_whole() -> [ShortOverWhole; 2] {
    [AC1024, AC1032].map(|version| {
        let first = telling_part(version, UNMARKED);
        let end = counts_end(&first);
        let mut second = first.clone();
        put(&mut second, end - 4, &0x2122_2324_i32.to_le_bytes());
        put(&mut second, end - 24, &MARK.to_le_bytes());
        let (whole, short) = (ac18_literal(&first), ac18_literal(&second[..end - 1]));
        assert_eq!(decompress_ac18(&short, first.len()), second[..end - 1]);
        let sound = ac18_with_pages(version, &[(&whole, whole.len())]);
        assert_kept(&format!("{version:?}, the whole page alone"), &sound, &first);
        ShortOverWhole {
            version,
            sound,
            short_alone: ac18_with_pages(version, &[(&short, short.len())]),
            file: ac18_with_pages(version, &[(&whole, whole.len()), (&short, short.len())]),
        }
    })
}

#[test]
fn ac18_short_page_over_a_whole_one_gives_no_mixture() {
    let mut faults = Faults::default();
    for made in short_over_whole() {
        faults.unless_fresh(&format!("{:?}", made.version), &made.file, &made.sound);
    }
    faults.assert_none();
}

/// A control: neither the short page alone nor the two together are taken for
/// a whole second header.
#[test]
fn ac18_short_page_is_refused_as_stored() {
    let mut faults = Faults::default();
    for made in short_over_whole() {
        let version = made.version;
        faults.unless_fresh(&format!("{version:?}, the short page alone"), &made.short_alone, &made.sound);
        faults.unless_refused(&format!("{version:?}, the short page alone"), &made.short_alone);
        faults.unless_refused(&format!("{version:?}, over a whole one"), &made.file);
    }
    faults.assert_none();
}

/// Two rows more in the page map take the running offset to one byte before
/// the first page, and back again behind the second header's page.
#[test]
fn ac1021_page_before_the_first_gives_no_second_header() {
    let part = telling_part(AC1021, MARKED);
    let mut faults = Faults::default();
    for form in FORMS {
        let sound = ac21_with(&part, form);
        assert_kept(&format!("{form:?}, sound"), &sound.file, &part);
        let mut file = sound.file.clone();
        edit_ac21_maps(
            &mut file,
            |map| {
                let rows = page_rows(map);
                let index = rows.iter().position(|row| row.1 == sound.page_id).unwrap();
                let before: i64 = rows[..index].iter().map(|row| row.0).sum();
                let unused = rows.iter().map(|row| row.1.abs()).max().unwrap() + 1;
                let row = |size: i64, id: i64| [size.to_le_bytes(), id.to_le_bytes()].concat();
                let (at, end) = (16 * index, 16 * (index + 1));
                map.splice(end..end, row(before + 1, unused + 1));
                map.splice(at..at, row(-1 - before, unused));
            },
            |_| {},
        );

        let (old, new) = (file_info(&sound.file), file_info(&file));
        let id = sound.page_id as i32;
        assert_eq!(new.page_records[&id], (-1, old.page_records[&id].1));
        assert_eq!(new.page_records.len(), old.page_records.len() + 2);
        let mut others = old.page_records.iter().filter(|(other, _)| **other != id);
        assert!(others.all(|(other, record)| new.page_records[other] == *record));

        let what = format!("{form:?}, page at -1");
        let drawing = read(&sound.file, false).expect("read the sound file");
        faults.unless_told(&what, &file, &drawing, (&[part.len()], FRESH, ORDINARY));
        faults.unless_fresh(&what, &file, &sound.file);
        faults.unless_refused(&what, &file);
    }
    faults.assert_none();
}

/// The locator of the second header reaches into the part that begins where
/// the second header's bytes end: by the last byte of the last count, or from
/// the mark on.
#[test]
fn ac1015_locator_that_reaches_into_the_next_part_gives_no_second_header() {
    let sound = ac1015_before(HANDLES, MARKED, 123, 123);
    let mut faults = Faults::default();
    for (next, six, supplied, declared) in [
        (HANDLES, MARKED, 106, 107),
        (HANDLES, MARKED, 106, 123),
        (HANDLES, UNMARKED, 83, 107),
        (HANDLES, UNMARKED, 83, 123),
        (FREE_SPACE, MARKED, 106, 107),
        (FREE_SPACE, MARKED, 106, 123),
    ] {
        let honest = ac1015_before(next, six, supplied, supplied);
        let file = ac1015_before(next, six, supplied, declared);
        let (size, checksum) = (locator(&file, 5) + 5, head_checksum(&file));
        let changed = differing(&honest, &file);
        assert!(changed.contains(&size));
        assert!(changed.iter().all(|at| *at == size || (checksum..checksum + 2).contains(at)));
        let (start, _) = located(&file, 5);
        assert_eq!(start + supplied, located(&file, next).0, "the next part begins there");
        assert!(supplied != 83 || long(&file, start + 83) != 0, "its bytes read as a mark");

        let what = format!("{supplied} bytes, declared {declared}, before part {next}");
        faults.unless_fresh(&what, &file, &sound);
        faults.unless_refused(&what, &file);
    }

    // Where the six values lie before the next part they are the file's own,
    // and the second header is not whole all the same.
    let file = ac1015_before(HANDLES, MARKED, 115, 123);
    let what = "115 bytes, declared 123";
    faults.unless_made_anew(what, &file, MARKED);
    faults.unless_refused(what, &file);
    faults.assert_none();
}

/// Two parts with numbers that the library does not know lie behind the second
/// header, and it reaches into the nearer one, whether that is named before the
/// farther or after it. A control is the second header that ends before both.
/// The two numbers alone are enough to refuse a read as stored.
#[test]
fn ac1015_second_header_ends_at_the_nearer_of_two_parts_with_unknown_numbers() {
    const TEMPLATE: u8 = 4;
    let sound = ac1015_before(HANDLES, MARKED, 123, 123);
    let part = part_of(&sound);
    let drawing = read(&sound, false).expect("read the sound file");
    let mut faults = Faults::default();
    for (near, far) in [(FREE_SPACE, TEMPLATE), (TEMPLATE, FREE_SPACE)] {
        for (supplied, declared) in [(106, 107), (106, 123), (115, 123), (123, 123)] {
            let mut file = ac1015_before(near, MARKED, supplied, declared);
            let (start, size) = located(&file, far);
            let behind = file[start..start + size].to_vec();
            file.extend([0; 64]);
            let end = file.len();
            file.extend(behind);
            locate(&mut file, far, end, size);
            let (aux, _) = located(&file, 5);
            assert_eq!(located(&file, near).0, aux + supplied, "the nearer begins there");
            assert!(end >= aux + declared, "the farther lies behind the second header");
            assert!(locator(&file, FREE_SPACE) < locator(&file, TEMPLATE));
            renumber(&mut file, &[(FREE_SPACE, 201), (TEMPLATE, 202)]);

            let what = format!("{supplied} bytes, declared {declared}, part {near} the nearer");
            match supplied {
                106 => {
                    faults.unless_fresh(&what, &file, &sound);
                    faults.unless_told(&what, &file, &drawing, (&[declared], FRESH, ORDINARY));
                }
                115 => {
                    faults.unless_made_anew(&what, &file, MARKED);
                    faults.unless_told(&what, &file, &drawing, (&[declared], MARKED, ORDINARY));
                }
                _ => {
                    faults.unless_told(&what, &file, &drawing, (&[], MARKED, ORDINARY));
                    for recovery in [false, true] {
                        let document = read(&file, recovery).expect("read the drawing");
                        assert_eq!(rewritten(&document), part, "{what}, recovery={recovery}");
                    }
                }
            }
            let error = read_as_stored(&file).expect_err("refused as stored");
            assert!(error.contains("cannot be read as it is stored"), "{what}: {error}");
        }
    }
    faults.assert_none();
}

/// Controls: a locator that ends where the next part begins is sound, whether
/// it covers the whole layout or ends with the last count.
#[test]
fn ac1015_locator_that_ends_at_the_next_part_is_taken() {
    let part = part_of(&ac1015(MARKED));
    assert_kept("where the fixture has it", &ac1015(MARKED), &part);
    for next in [HANDLES, FREE_SPACE] {
        let sound = ac1015_before(next, MARKED, 123, 123);
        assert_eq!(located(&sound, 5).0 + 123, located(&sound, next).0, "the next begins there");
        assert_kept(&format!("123 bytes before part {next}"), &sound, &part);

        let file = ac1015_before(next, MARKED, 107, 107);
        assert_eq!(located(&file, 5).0 + 107, located(&file, next).0, "the next begins there");
        for recovery in [false, true] {
            let document = read(&file, recovery).expect("read the drawing");
            let six = six_of(&rewritten(&document));
            assert_eq!(six, MARKED, "107 bytes before part {next}, recovery={recovery}");
        }
    }
}

/// A control. The objects have no locator: the library takes them to begin
/// where the classes end, and here the second header lies there.
#[test]
fn ac1015_second_header_directly_behind_the_classes_is_taken() {
    let part = part_of(&ac1015(MARKED));
    let file = ac1015_behind_the_classes(MARKED);
    let (classes, size) = located(&file, 1);
    let (start, _) = located(&file, 5);
    assert_eq!(start, classes + size);
    assert_eq!(file_info(&file).section_locators["AcDb:AcDbObjects"].0, start as i64);
    assert_kept("behind the classes", &file, &part);
}

// ── AC1015: the place of the record of the drawing's properties ─────────────

/// Where the second header of AC1015 has that place, or -1.
const PLACE: usize = 11;
/// The record's name in the drawing's root dictionary.
const PROPERTIES: &str = "DWGPROPS";
/// The number that a program of a later release puts at byte 3.
const LATER_NUMBER: i16 = 33;

fn add_properties(document: &mut CadDocument) {
    let owner = document.ensure_named_objects_dictionary();
    let mut record = XRecord::named(PROPERTIES);
    record.handle = document.allocate_handle();
    record.owner = owner;
    record.add_string(2, "A title");
    let root = document.named_objects_dictionary_mut().expect("the root dictionary");
    assert_eq!(root.insert(PROPERTIES, record.handle), None);
    document.objects.insert(record.handle, ObjectType::XRecord(record));
}

type Edit = fn(&mut CadDocument);

fn remove_properties(document: &mut CadDocument) {
    remove_properties_object(document);
    remove_properties_entry(document);
}

/// The record stays, and the root dictionary does not name it.
fn remove_properties_entry(document: &mut CadDocument) {
    let root = document.named_objects_dictionary_mut().expect("the root dictionary");
    assert!(root.remove(PROPERTIES).is_some());
}

/// The root dictionary names a record that is not there.
fn remove_properties_object(document: &mut CadDocument) {
    let root = document.named_objects_dictionary().expect("the root dictionary");
    let handle = root.get(PROPERTIES).expect("the record's entry");
    assert!(document.objects.remove(&handle).is_some());
}

/// The index of an AC1015 file: where each record begins, by its handle.
fn index_of(file: &[u8]) -> Vec<(u64, i64)> {
    let (start, size) = located(file, HANDLES);
    let index = read_handles(&file[start..start + size]).expect("the index of handles");
    index.into_iter().collect()
}

/// The record that the root dictionary names, if it is there.
fn properties_handle(file: &[u8]) -> Option<u64> {
    let document = read(file, false).expect("read the drawing");
    let handle = document.named_objects_dictionary()?.get(PROPERTIES)?;
    document.objects.contains_key(&handle).then(|| handle.value())
}

/// Where the file has the record of the properties, by its index.
fn properties_place(file: &[u8]) -> Option<i32> {
    let handle = properties_handle(file)?;
    let entry = index_of(file).into_iter().find(|entry| entry.0 == handle);
    Some(entry.expect("the index has the record").1 as i32)
}

/// Puts a number and a place into the second header.
fn with_place(mut file: Vec<u8>, number: i16, place: i32) -> Vec<u8> {
    let (start, _) = located(&file, 5);
    put(&mut file, start + 3, &number.to_le_bytes());
    put(&mut file, start + PLACE, &place.to_le_bytes());
    file
}

/// An AC1015 drawing with properties, as the library lays it out.
fn with_properties() -> Vec<u8> {
    let mut document = read(&ac1015(MARKED), false).expect("read the fixture");
    add_properties(&mut document);
    let file = DwgWriter::write_to_vec(&document).expect("write the drawing");
    assert_eq!(six_of(&part_of(&file)), MARKED);
    assert!(properties_place(&file).is_some());
    file
}

/// The same drawing with the record of the properties last of all records, and
/// nothing where the library has it.
fn with_properties_elsewhere() -> Vec<u8> {
    let mut file = with_properties();
    let handle = properties_handle(&file).unwrap();
    let from = properties_place(&file).unwrap() as usize;
    // The length of the record's data comes first, and a checksum last.
    let size = 2 + short(&file, from) as usize + 2;
    let record = file[from..from + size].to_vec();
    file[from..from + size].fill(0);
    let to = file.len();
    file.extend(record);
    let mut index = index_of(&file);
    index.iter_mut().find(|entry| entry.0 == handle).unwrap().1 = to as i64;
    let index = write_handles(&index, 0);
    let index_at = file.len();
    file.extend_from_slice(&index);
    locate(&mut file, HANDLES, index_at, index.len());
    assert_eq!(properties_place(&file), Some(to as i32));
    file
}

/// Drawings with properties whose second header has their place, under the
/// number of the format and under a later one.
fn drawings_with_a_place() -> Vec<(String, Vec<u8>)> {
    [("in the library's place", with_properties()), ("elsewhere", with_properties_elsewhere())]
        .into_iter()
        .flat_map(|(what, file)| {
            let place = properties_place(&file).unwrap();
            [23, LATER_NUMBER].map(|number| {
                let what = format!("properties {what}, number {number}");
                (what, with_place(file.clone(), number, place))
            })
        })
        .collect()
}

/// What a later release saves in this format: a second header with its own
/// number and a place where others have -1.
#[test]
fn ac1015_second_header_with_a_place_in_it_is_taken() {
    let mut faults = Faults::default();
    for (what, file) in drawings_with_a_place() {
        assert_ne!(long(&part_of(&file), PLACE), -1);
        faults.unless_six_kept(&what, &file, MARKED);
    }
    faults.assert_none();
}

/// The place is the one in the written file, also where the record lay
/// elsewhere in the file read, where a part before it has grown since, and
/// where the file read had no place or a wrong one.
#[test]
fn ac1015_second_header_gets_the_place_of_the_properties_as_written() {
    let mut faults = Faults::default();
    for (what, file) in drawings_with_a_place() {
        faults.unless_kept_but_the_place(&what, &file, &part_of(&file), |_| {});
        let what = format!("{what}, a longer header");
        faults.unless_kept_but_the_place(&what, &file, &part_of(&file), |document| {
            document.header.dim_post = "a text that makes the header longer".into();
        });
    }
    for place in [-1, 7] {
        let file = with_place(with_properties(), LATER_NUMBER, place);
        let what = format!("properties, {place} for their place");
        faults.unless_kept_but_the_place(&what, &file, &part_of(&file), |_| {});
    }
    faults.assert_none();
}

/// The rows above ask something: the record comes to lie elsewhere.
#[test]
fn ac1015_properties_move_in_the_drawings_made_for_it() {
    let place = |document: &CadDocument| {
        properties_place(&DwgWriter::write_to_vec(document).expect("write the drawing")).unwrap()
    };
    let file = with_properties_elsewhere();
    for (way, document) in every_way(&file) {
        let document = document.expect("read the drawing");
        assert_ne!(Some(place(&document)), properties_place(&file), "{way}");
    }
    let file = with_properties();
    for (way, document) in every_way(&file) {
        let mut document = document.expect("read the drawing");
        document.header.dim_post = "a text that makes the header longer".into();
        assert_ne!(Some(place(&document)), properties_place(&file), "{way}, a longer header");
    }
}

/// A drawing without the record has -1 there, whatever the file read had.
#[test]
fn ac1015_second_header_without_properties_gets_no_place() {
    let mut faults = Faults::default();
    for number in [23, LATER_NUMBER] {
        for place in [-1, 7, 5_000, i32::MAX] {
            let file = with_place(ac1015(MARKED), number, place);
            assert_eq!(properties_place(&file), None);
            let what = format!("no properties, number {number}, place {place}");
            faults.unless_kept_but_the_place(&what, &file, &part_of(&file), |_| {});
        }
    }
    for (what, file) in drawings_with_a_place() {
        let handle = properties_handle(&file).expect("the record");
        let edits: [(&str, Edit, bool); 3] = [
            ("taken out", remove_properties, false),
            ("its entry taken out", remove_properties_entry, true),
            ("its object taken out", remove_properties_object, false),
        ];
        for (edited, edit, stays) in edits {
            for (way, document) in every_way(&file) {
                let mut document = document.expect("read the drawing");
                edit(&mut document);
                let written = DwgWriter::write_to_vec(&document).expect("write the drawing");
                let what = format!("{what}, {edited}, {way}");
                let there = index_of(&written).iter().any(|entry| entry.0 == handle);
                assert_eq!(there, stays, "{what}: the record in the written file");
                faults.unless_part_is(&what, &written, &part_of(&file), None);
            }
        }
    }
    faults.assert_none();
}

/// A second header made anew has the place too: of a drawing read from another
/// format, or from a file whose own second header lacks its last bytes, and of
/// one that was not read from a file.
#[test]
fn ac1015_second_header_made_anew_gets_the_place_of_the_properties() {
    let mut faults = Faults::default();
    let source = with_properties();
    let mut short = source.clone();
    let (start, _) = located(&short, 5);
    locate(&mut short, 5, start, 107);

    let mut document = read(&source, false).expect("read the drawing");
    document.version = AC1024;
    let later = DwgWriter::write_to_vec(&document).expect("write the drawing");
    assert_eq!(version_of(&later), AC1024);
    let mut new = CadDocument::new();
    add_properties(&mut new);
    for (what, mut document, six) in [
        ("from AC1024", read(&later, false).expect("read the drawing"), MARKED),
        ("from a short one", read(&short, false).expect("read the drawing"), MARKED),
        ("of a new drawing", new, FRESH),
    ] {
        let root = document.named_objects_dictionary().expect("the root dictionary");
        let record = root.get(PROPERTIES).expect("the record's entry").value();
        document.version = AC1015;
        let written = DwgWriter::write_to_vec(&document).expect("write the drawing");
        assert_eq!(six_of(&part_of(&written)), six, "{what}");
        assert_eq!(properties_handle(&written), Some(record), "{what}: the record is written");
        let place = properties_place(&written).expect("the record's place");
        let found = long(&part_of(&written), PLACE);
        if found != place {
            faults.0.push(format!("{what}: the place is {found}, the record lies at {place}"));
        }
    }
    faults.assert_none();
}

/// A control: the later formats keep the properties in a part of their own, and
/// have -1 there.
#[test]
fn a_place_does_not_go_into_a_later_format() {
    for (what, file) in drawings_with_a_place() {
        for version in [AC1018, AC1021, AC1024, AC1032] {
            let mut document = read(&file, false).expect("read the drawing");
            document.version = version;
            let part = rewritten(&document);
            let at = if version == AC1032 { PLACE + 2 } else { PLACE };
            assert_eq!(long(&part, at), -1, "{what}, saved as {version:?}");
            assert_eq!(six_of(&part), MARKED, "{what}, saved as {version:?}");
        }
    }
}

// ── AC1021: the number of a page in its two maps ────────────────────────────

/// The file with the second header's page under these numbers in the page map
/// and in the section map.
fn ac21_numbered(sound: &Ac21, mapped: i64, listed: i64) -> Vec<u8> {
    let mut file = sound.file.clone();
    edit_ac21_maps(
        &mut file,
        |map| {
            let index = page_rows(map).iter().position(|row| row.1 == sound.page_id).unwrap();
            put(map, 16 * index + 8, &mapped.to_le_bytes());
            let numbers: Vec<_> = page_rows(map).iter().map(|row| row.1).collect();
            assert_eq!(numbers.iter().filter(|&&number| number == mapped).count(), 1);
            assert_eq!(numbers.contains(&listed), mapped == listed);
        },
        |map| {
            let (_, page) = ac21_aux_entry(map);
            assert_eq!(wide(map, page + 16), sound.page_id);
            put(map, page + 16, &listed.to_le_bytes());
        },
    );
    assert_eq!(aux_pages(&file_info(&file))[0].page_number, listed);
    file
}

/// One of the two maps gives the page a number whose low 32 bits are those of
/// the number in the other, or the page map has it as a gap, whose number is
/// below zero. The page map has no page of the number listed.
#[test]
fn ac1021_page_number_that_is_not_mapped_gives_no_second_header() {
    let part = telling_part(AC1021, MARKED);
    let mut faults = Faults::default();
    for form in FORMS {
        let sound = ac21_with(&part, form);
        assert_kept(&format!("{form:?}, sound"), &sound.file, &part);
        let (own, other) = (sound.page_id, sound.page_id + (1 << 32));
        for (mapped, listed) in [(own, other), (other, own), (-own, own)] {
            let file = ac21_numbered(&sound, mapped, listed);
            let what = format!("{form:?}, page {listed} listed, {mapped} mapped");
            let drawing = read(&sound.file, false).expect("read the sound file");
            faults.unless_told(&what, &file, &drawing, (&[part.len()], FRESH, ORDINARY));
            faults.unless_fresh(&what, &file, &sound.file);
            faults.unless_refused(&what, &file);
        }
    }
    faults.assert_none();
}

/// A control: a number of more than 32 bits that both maps give the page.
#[test]
fn ac1021_page_number_of_more_than_32_bits_in_both_maps_is_taken() {
    let part = telling_part(AC1021, MARKED);
    let mut faults = Faults::default();
    for form in FORMS {
        let sound = ac21_with(&part, form);
        let number = sound.page_id + (1 << 32);
        let file = ac21_numbered(&sound, number, number);
        faults.unless_kept(&format!("{form:?}, page {number}"), &file, &part);
    }
    faults.assert_none();
}

/// The drawing with the second header in two pages, of which the first ends
/// with the last count. The first keeps its number, and `second` makes that of
/// the other from it and from one that is not in use.
fn ac21_in_two(part: &[u8], form: Form, second: impl Fn(i64, i64) -> i64) -> Vec<u8> {
    let (head, tail) = part.split_at(counts_end(part));
    let mut file = converted(AC1021, MARKED);
    let info = file_info(&file);
    let page_id = aux_pages(&info)[0].page_number;
    let (offset, size) = info.page_records[&(page_id as i32)];
    let page_at = AC21_DATA_START + offset as usize;
    let (payload, page) = ac21_page(head, form);
    file[page_at..page_at + size as usize].fill(0);
    put(&mut file, page_at, &page);

    // So few bytes do not shrink, and are not packed in either form.
    let (_, last) = ac21_page(tail, Form::Stored);
    let last = if form == Form::Stored {
        last
    } else {
        let mut page = vec![0; 255];
        reed_solomon_encode(tail, &mut page, 1, 251, RS_DATA_PRIM_POLY);
        page
    };
    let end = (file.len() - AC21_DATA_START) as i64;
    file.extend_from_slice(&last);
    let mut number = 0;
    edit_ac21_maps(
        &mut file,
        |map| {
            let rows = page_rows(map);
            let unused = rows.iter().map(|row| row.1.abs()).max().unwrap() + 1;
            let mapped: i64 = rows.iter().map(|row| row.0).sum();
            assert!(mapped <= end);
            number = second(page_id, unused);
            if mapped < end {
                add_pages(map, &[(end - mapped, -unused - 1)]);
            }
            add_pages(map, &[(last.len() as i64, number)]);
        },
        |_| {},
    );
    let encoding: u64 = if form == Form::Stored { 1 } else { 4 };
    edit_ac21_maps(
        &mut file,
        |_| {},
        |map| {
            let (encoding_at, at) = ac21_aux_entry(map);
            put(map, encoding_at, &encoding.to_le_bytes());
            put(map, encoding_at + 8, &2_u64.to_le_bytes());
            let mut pages = Vec::new();
            for (id, logical, bytes, payload) in
                [(page_id, 0, head, &payload[..]), (number, head.len(), tail, tail)]
            {
                let mut page = map[at..at + 56].to_vec();
                put(&mut page, 0, &(logical as u64).to_le_bytes());
                put(&mut page, 16, &id.to_le_bytes());
                let (checksum, crc) = ac21_sums(bytes, payload);
                let sizes = [bytes.len() as u64, payload.len() as u64];
                for (index, value) in sizes.into_iter().chain([checksum, crc]).enumerate() {
                    put(&mut page, 24 + 8 * index, &value.to_le_bytes());
                }
                pages.extend(page);
            }
            map.splice(at..at + 56, pages);
        },
    );
    let info = file_info(&file);
    let numbers: Vec<_> = aux_pages(&info).iter().map(|page| page.page_number).collect();
    assert_eq!(numbers, [page_id, number]);
    file
}

/// One second header in two pages whose numbers have the same low 32 bits. A
/// control has two numbers that differ in them.
#[test]
fn ac1021_second_header_in_two_pages_with_the_same_low_bits_in_their_numbers_is_taken() {
    let part = telling_part(AC1021, MARKED);
    let mut faults = Faults::default();
    for form in FORMS {
        let control = ac21_in_two(&part, form, |_, unused| unused);
        assert_kept(&format!("{form:?}, two other numbers"), &control, &part);
        let file = ac21_in_two(&part, form, |first, _| first + (1 << 32));
        faults.unless_kept(&format!("{form:?}, the same low bits"), &file, &part);
    }
    faults.assert_none();
}

/// Two pages more, which no part lists, take the running sum of the sizes past
/// the largest number. Each way of reading ends with a drawing or an error, and
/// not with a panic, which the reader turns into an error of its own.
#[test]
fn ac1021_page_sizes_beyond_the_largest_number_end_the_read_without_a_panic() {
    let mut faults = Faults::default();
    for form in FORMS {
        let mut file = ac21_with(&telling_part(AC1021, MARKED), form).file;
        edit_ac21_maps(
            &mut file,
            |map| {
                let unused = page_rows(map).iter().map(|row| row.1.abs()).max().unwrap() + 1;
                add_pages(map, &[(i64::MAX, unused), (1, unused + 1)]);
            },
            |_| {},
        );
        for (way, read) in every_way(&file) {
            if let Err(error) = read {
                if error.contains("DWG reader failed") {
                    faults.0.push(format!("{form:?}, {way}: {error}"));
                }
            }
        }
    }
    faults.assert_none();
}

/// The page map has a page more, whose number has the same low 32 bits as that
/// of the second header's page. They are two pages all the same.
#[test]
fn ac1021_page_beside_one_with_the_same_low_bits_in_its_number_is_taken() {
    let part = telling_part(AC1021, MARKED);
    let mut faults = Faults::default();
    for form in FORMS {
        let sound = ac21_with(&part, form);
        let (own, wide) = (sound.page_id, sound.page_id + (1 << 32));
        for (number, other) in [(own, wide), (wide, own)] {
            let mut file = ac21_numbered(&sound, number, number);
            edit_ac21_maps(
                &mut file,
                |map| add_pages(map, &[(0x400, other)]),
                |_| {},
            );
            let what = format!("{form:?}, page {number} beside {other}");
            faults.unless_kept(&what, &file, &part);
        }
    }
    faults.assert_none();
}
