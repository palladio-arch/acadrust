//! The records of a DWG drawing by their stored bits, and drawings made by
//! changing them.
//!
//! The library's reader drops some of what a record states, so a test that asks
//! whether it comes back reads both files here. Only the container is taken
//! apart by the library: its parts, the index of handles and the list of
//! classes. What a record holds is read bit by bit.

#![expect(dead_code, reason = "each test file uses its own share")]

use std::collections::HashSet;
use std::io::Cursor;
use std::ops::Range;

use acadrust::classes::DxfClass;
use acadrust::io::dwg::crc::{crc16, CRC16_SEED};
use acadrust::io::dwg::dwg_reader::DwgFileHeaderInfo;
use acadrust::io::dwg::dwg_stream_readers::classes_reader::read_classes_with_encoding;
use acadrust::io::dwg::dwg_stream_readers::handle_reader::read_handles;
use acadrust::io::dwg::dwg_stream_writers::classes_writer::write_classes_with_encoding;
use acadrust::io::dwg::dwg_stream_writers::handle_writer::write_handles;
use acadrust::io::dwg::file_headers::{
    file_header_ac18::DwgFileHeaderWriterAC18, file_header_ac21::DwgFileHeaderWriterAC21,
};
use acadrust::io::dxf::code_page::{encode_legacy_string, encoding_from_dwg_code_page};
use acadrust::types::DxfVersion::{self, AC1012, AC1015, AC1018, AC1021, AC1024, AC1027};
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfError, Handle};

pub const HEADER: &str = "AcDb:Header";
pub const CLASSES: &str = "AcDb:Classes";
pub const HANDLES: &str = "AcDb:Handles";
pub const OBJECTS: &str = "AcDb:AcDbObjects";

// ── The two ways of reading ─────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Way {
    Stored,
    Ordinary,
}

pub const WAYS: [Way; 2] = [Way::Stored, Way::Ordinary];

pub fn try_read(file: &[u8], way: Way) -> Result<CadDocument, DxfError> {
    let reader = DwgReader::from_stream(Cursor::new(file));
    let mut reader = if way == Way::Stored { reader.with_stored_form() } else { reader };
    reader.read()
}

pub fn read(file: &[u8], way: Way) -> CadDocument {
    try_read(file, way).unwrap_or_else(|error| panic!("read a DWG drawing, {way:?}: {error}"))
}

pub fn write(document: &CadDocument) -> Vec<u8> {
    DwgWriter::write_to_vec(document).expect("write a DWG drawing")
}

/// The drawing read and saved in another format.
pub fn saved_as(file: &[u8], way: Way, version: DxfVersion) -> Vec<u8> {
    let mut document = read(file, way);
    document.version = version;
    let written = write(&document);
    assert_eq!(&written[..6], version.as_str().as_bytes(), "the format of the save");
    written
}

pub fn assert_none(faults: &[String]) {
    assert!(faults.is_empty(), "\n{} faults:\n{}", faults.len(), faults.join("\n"));
}

// ── Bits ────────────────────────────────────────────────────────────────────

pub type Bits = Vec<bool>;

pub fn bits_of(bytes: &[u8]) -> Bits {
    bytes.iter().flat_map(|byte| (0..8).rev().map(move |bit| byte >> bit & 1 != 0)).collect()
}

/// The bytes, the last one filled with zeros.
pub fn bytes_of(bits: &[bool]) -> Vec<u8> {
    bits.chunks(8)
        .map(|bits| bits.iter().fold(0, |byte, &bit| byte << 1 | u8::from(bit)) << (8 - bits.len()))
        .collect()
}

pub fn shown(bits: &[bool]) -> String {
    bits.iter().map(|&bit| if bit { '1' } else { '0' }).collect()
}

fn little_endian(bits: &[bool]) -> u64 {
    bytes_of(bits).iter().rev().fold(0, |value, &byte| value << 8 | u64::from(byte))
}

/// The two bits that say how much of a number follows, and the number.
pub fn short(value: i16) -> Bits {
    match value {
        0 => vec![true, false],
        1..=255 => [vec![false, true], bits_of(&[value as u8])].concat(),
        _ => [vec![false; 2], bits_of(&value.to_le_bytes())].concat(),
    }
}

pub fn double(value: f64) -> Bits {
    if value == 0.0 {
        vec![true, false]
    } else if value == 1.0 {
        vec![false, true]
    } else {
        [vec![false; 2], bits_of(&value.to_le_bytes())].concat()
    }
}

/// A reference: its kind, the number of its bytes, and they.
pub fn reference(kind: u8, handle: u64) -> Bits {
    let bytes = handle.to_be_bytes();
    let bytes = &bytes[handle.leading_zeros() as usize / 8..];
    [bits_of(&[kind << 4 | bytes.len() as u8]), bits_of(bytes)].concat()
}

/// A place in the bits of a record, moved over one value after another.
#[derive(Clone)]
pub struct Walk<'a> {
    bits: &'a [bool],
    pub at: usize,
}

impl<'a> Walk<'a> {
    pub fn new(bits: &'a [bool], at: usize) -> Self {
        Self { bits, at }
    }

    pub fn take(&mut self, count: usize) -> &'a [bool] {
        self.at += count;
        &self.bits[self.at - count..self.at]
    }

    pub fn bit(&mut self) -> bool {
        self.take(1)[0]
    }

    pub fn byte(&mut self) -> u8 {
        little_endian(self.take(8)) as u8
    }

    pub fn raw_long(&mut self) -> u32 {
        little_endian(self.take(32)) as u32
    }

    pub fn short(&mut self) -> i16 {
        match self.take(2) {
            [false, false] => little_endian(self.take(16)) as i16,
            [false, true] => i16::from(self.byte()),
            [true, false] => 0,
            _ => 256,
        }
    }

    pub fn long(&mut self) -> i32 {
        match self.take(2) {
            [false, false] => self.raw_long() as i32,
            [false, true] => i32::from(self.byte()),
            [true, false] => 0,
            _ => panic!("a number in a form that is none"),
        }
    }

    /// The bits that a real number takes, in the form it is stored in.
    pub fn double(&mut self) -> &'a [bool] {
        let count = if self.bits[self.at..self.at + 2] == [false, false] { 66 } else { 2 };
        self.take(count)
    }

    pub fn doubles(&mut self, count: usize) {
        (0..count).for_each(|_| _ = self.double());
    }

    /// The bytes of a text that stands in line, before AC1021.
    pub fn text(&mut self) -> Vec<u8> {
        let length = usize::try_from(self.short()).expect("a length");
        bytes_of(self.take(8 * length))
    }

    /// The kind of a reference and its number.
    pub fn handle(&mut self) -> (u8, u64) {
        let head = self.byte();
        let bytes = bytes_of(self.take(8 * usize::from(head & 15)));
        (head >> 4, bytes.iter().fold(0, |value, &byte| value << 8 | u64::from(byte)))
    }
}

// ── A record ────────────────────────────────────────────────────────────────

pub const DICTIONARY: i16 = 42;
pub const XRECORD: i16 = 79;
pub const VIEW: i16 = 61;
pub const COORDINATE_SYSTEM: i16 = 63;
pub const VIEW_PORT: i16 = 65;
pub const DIMENSION_STYLE: i16 = 69;
pub const LAYER: i16 = 51;
pub const TEXT_STYLE: i16 = 53;
pub const LINETYPE: i16 = 57;
pub const APPLICATION: i16 = 67;
pub const BLOCK_RECORD: i16 = 49;
pub const PLACEHOLDER: i16 = 80;
pub const LAYOUT: i16 = 82;

#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    version: DxfVersion,
    pub handle: u64,
    pub code: i16,
    /// The record without its length and its checksum.
    pub bits: Bits,
    /// Where its references begin.
    pub references: usize,
    /// Where the record states that, before AC1024.
    states_references: Option<usize>,
    /// Its extended data, of every application that has some.
    pub extended: Range<usize>,
    /// Where the values begin that its kind alone has. None for an entity.
    pub own: Option<usize>,
}

impl Record {
    /// `handle_bits` is what AC1024 and the later formats state before a record.
    fn new(version: DxfVersion, bytes: &[u8], handle_bits: usize, is_entity: impl Fn(i16) -> bool) -> Self {
        let bits = bits_of(bytes);
        let mut walk = Walk::new(&bits, 0);
        let code = if version < AC1024 {
            walk.short()
        } else {
            match walk.take(2) {
                [false, false] => i16::from(walk.byte()),
                [false, true] => i16::from(walk.byte()) + 0x1F0,
                _ => little_endian(walk.take(16)) as i16,
            }
        };
        let entity = is_entity(code);
        let mut states_references = None;
        if (AC1015..AC1024).contains(&version) {
            states_references = Some(walk.at);
            walk.take(32);
        }
        let (_, handle) = walk.handle();
        let extended = walk.at;
        loop {
            let length = walk.short();
            if length == 0 {
                break;
            }
            walk.handle();
            walk.take(8 * usize::try_from(length).expect("a length of extended data"));
        }
        let extended = extended..walk.at;
        if version < AC1015 {
            if entity && walk.bit() {
                let length = walk.raw_long() as usize;
                walk.take(8 * length);
            }
            states_references = Some(walk.at);
            walk.take(32);
        }
        let references = match states_references {
            Some(at) => little_endian(&bits[at..at + 32]) as usize,
            None => bits.len() - handle_bits,
        };
        let own = (!entity).then(|| {
            walk.long(); // reactors
            if version >= AC1018 {
                walk.bit(); // no extension dictionary
            }
            if version >= AC1027 {
                walk.bit(); // data in the store
            }
            walk.at
        });
        Self { version, handle, code, bits, references, states_references, extended, own }
    }

    pub fn own(&self) -> Walk<'_> {
        Walk::new(&self.bits, self.own.expect("a record of an object"))
    }

    /// The places of its references, one behind the other. Fewer than eight
    /// bits that fill the last byte are left.
    pub fn places_of_references(&self) -> Vec<Range<usize>> {
        let mut places = Vec::new();
        let mut walk = Walk::new(&self.bits, self.references);
        while walk.at + 8 <= self.bits.len() {
            let start = walk.at;
            walk.handle();
            places.push(start..walk.at);
        }
        places
    }

    /// Where the last reference ends and the filling begins.
    fn end(&self) -> usize {
        self.places_of_references().last().map_or(self.references, |place| place.end)
    }

    /// Other bits in the place of some of the record's.
    pub fn replace(&mut self, place: Range<usize>, by: &[bool]) {
        assert!(place.end <= self.references || place.start >= self.references);
        let end = self.end();
        self.bits.truncate(end);
        let grown = by.len();
        let shrunk = place.len();
        if place.end <= self.references {
            self.references = self.references + grown - shrunk;
        }
        self.bits.splice(place, by.iter().copied());
        // As the library fills the last byte.
        while !self.bits.len().is_multiple_of(8) {
            self.bits.push(true);
        }
        if let Some(at) = self.states_references {
            let stated = bits_of(&(self.references as u32).to_le_bytes());
            self.bits[at..at + 32].copy_from_slice(&stated);
        }
    }

    /// The record as a file has it, with its length and its checksum.
    fn framed(&self) -> Vec<u8> {
        let bytes = bytes_of(&self.bits);
        let mut frame = Vec::with_capacity(bytes.len() + 8);
        let mut length = bytes.len();
        while length >= 0x8000 {
            frame.extend_from_slice(&(length as u16 | 0x8000).to_le_bytes());
            length >>= 15;
        }
        frame.extend_from_slice(&(length as u16).to_le_bytes());
        if self.version >= AC1024 {
            let mut count = self.bits.len() - self.references;
            while count >= 0x80 {
                frame.push(count as u8 | 0x80);
                count >>= 7;
            }
            frame.push(count as u8);
        }
        frame.extend_from_slice(&bytes);
        let checksum = crc16(CRC16_SEED, &frame);
        frame.extend_from_slice(&checksum.to_le_bytes());
        frame
    }

    /// Before AC1021: the name of a table's record and the place of the flag
    /// right behind it.
    pub fn name_and_flag(&self) -> (Vec<u8>, usize) {
        assert!(self.version < AC1021);
        let mut walk = self.own();
        (walk.text(), walk.at)
    }

    pub fn flag(&self) -> bool {
        self.bits[self.name_and_flag().1]
    }
}

// ── A file ──────────────────────────────────────────────────────────────────

pub struct Stored {
    pub version: DxfVersion,
    file: Vec<u8>,
    info: DwgFileHeaderInfo,
    objects: Vec<u8>,
    /// Handle and place in `objects`, by the handle.
    index: Vec<(u64, usize)>,
}

fn open(file: &[u8]) -> (DwgReader<Cursor<&[u8]>>, DwgFileHeaderInfo, DxfVersion) {
    let mut reader = DwgReader::from_stream(Cursor::new(file));
    let info = reader.read_file_header().expect("read the head of a DWG file");
    let version = DxfVersion::parse(&info.version_string).expect("a DWG format");
    assert!(version >= AC1012);
    (reader, info, version)
}

pub fn section(file: &[u8], name: &str) -> Vec<u8> {
    let (mut reader, info, version) = open(file);
    reader
        .get_section_buffer(name, &info)
        .unwrap_or_else(|error| panic!("{version:?}: take out {name}: {error}"))
}

impl Stored {
    pub fn open(file: &[u8]) -> Self {
        let (_, info, version) = open(file);
        let objects = section(file, OBJECTS);
        let mut index: Vec<_> = read_handles(&section(file, HANDLES))
            .expect("read the index of handles")
            .into_iter()
            .map(|(handle, place)| (handle, usize::try_from(place - info.objects_base_offset).unwrap()))
            .collect();
        index.sort_unstable();
        Self { version, file: file.to_vec(), info, objects, index }
    }

    pub fn classes(&self) -> Vec<DxfClass> {
        let encoding = encoding_from_dwg_code_page(self.info.code_page);
        let maintenance = self.info.acad_maintenance_version;
        read_classes_with_encoding(&section(&self.file, CLASSES), self.version, maintenance, encoding)
            .expect("read the list of classes")
            .iter()
            .cloned()
            .collect()
    }

    fn part_of_classes(&self, classes: &[DxfClass]) -> Vec<u8> {
        let encoding = encoding_from_dwg_code_page(self.info.code_page);
        write_classes_with_encoding(self.version, classes, self.info.acad_maintenance_version, encoding)
    }

    /// The same drawing with another list of classes. Before AC1018 the records
    /// lie behind the classes, so there the two are changed together.
    pub fn with_classes(&self, classes: &[DxfClass]) -> Vec<u8> {
        assert!(self.version >= AC1018);
        with_parts(&self.file, &[(CLASSES, &self.part_of_classes(classes))])
    }

    /// Every record that the index gives, by its handle.
    pub fn records(&self) -> Vec<Record> {
        let classes = self.classes();
        let is_entity = |code: i16| match code {
            1..=41 | 43..=47 | 74 | 77 | 78 | 498 => true,
            500.. => classes.iter().any(|class| class.class_number == code && class.is_an_entity),
            _ => false,
        };
        self.index
            .iter()
            .map(|&(handle, place)| {
                let mut at = place;
                let mut length = 0;
                for shift in [0, 15] {
                    let word = u16::from_le_bytes(self.objects[at..at + 2].try_into().unwrap());
                    at += 2;
                    length |= usize::from(word & 0x7FFF) << shift;
                    if word & 0x8000 == 0 {
                        break;
                    }
                }
                let mut handle_bits = 0;
                if self.version >= AC1024 {
                    for shift in (0..).step_by(7) {
                        let byte = self.objects[at];
                        at += 1;
                        handle_bits |= usize::from(byte & 0x7F) << shift;
                        if byte & 0x80 == 0 {
                            break;
                        }
                    }
                }
                let end = at + length;
                let checksum = crc16(CRC16_SEED, &self.objects[place..end]).to_le_bytes();
                assert_eq!(self.objects[end..end + 2], checksum, "the checksum of the record {handle:X}");
                let record = Record::new(self.version, &self.objects[at..end], handle_bits, is_entity);
                assert_eq!(record.handle, handle, "the handle that the record states");
                record
            })
            .collect()
    }

    pub fn record(&self, handle: u64) -> Record {
        self.records()
            .into_iter()
            .find(|record| record.handle == handle)
            .unwrap_or_else(|| panic!("no record {handle:X}"))
    }

    /// The same drawing with these records in the place of those that have
    /// their handles. They lie behind all others.
    pub fn with_records(&self, changed: &[Record]) -> Vec<u8> {
        self.with_records_and_parts(changed, &[])
    }

    fn with_records_and_parts(&self, changed: &[Record], parts: &[(&str, &[u8])]) -> Vec<u8> {
        let is_linear = self.version <= AC1015;
        let base = usize::try_from(self.info.objects_base_offset).unwrap();
        let mut index: Vec<_> = self.index.iter().map(|&(handle, place)| (handle, (base + place) as i64)).collect();
        let mut lain = if is_linear { with_parts(&self.file, parts) } else { self.objects.clone() };
        for record in changed {
            let entry = index.iter_mut().find(|entry| entry.0 == record.handle).expect("a record of the file");
            entry.1 = lain.len() as i64;
            lain.extend(record.framed());
        }
        let index = write_handles(&index, 0);
        let made = if is_linear {
            // The part that holds the records ends where the index begins.
            with_parts(&lain, &[(HANDLES, &index)])
        } else {
            let own: [(&str, &[u8]); 2] = [(OBJECTS, &lain), (HANDLES, &index)];
            with_parts(&self.file, &[parts, &own].concat())
        };
        let read = Self::open(&made).records();
        for record in changed {
            assert!(read.contains(record), "the record {:X} is in the file as made", record.handle);
        }
        assert_eq!(read.len(), self.index.len());
        made
    }

    /// The same drawing with every record that `change` alters.
    pub fn with_changed(&self, mut change: impl FnMut(&mut Record)) -> Vec<u8> {
        let changed: Vec<_> = self
            .records()
            .into_iter()
            .filter_map(|record| {
                let mut other = record.clone();
                change(&mut other);
                (other != record).then_some(other)
            })
            .collect();
        assert!(!changed.is_empty(), "the change alters something");
        self.with_records(&changed)
    }
}

/// A file in which a number from 1 to 255 of a record is `value`. `files` are the
/// same drawing twice, with that number alone another, and 1 to 3 in both.
pub fn with_small_number(files: &[Vec<u8>; 2], handle: Handle, value: u8) -> Vec<u8> {
    let stored = Stored::open(&files[0]);
    let [mut record, other] = [stored.record(handle.value()), Stored::open(&files[1]).record(handle.value())];
    let differing: Vec<_> = (0..record.bits.len()).filter(|&at| record.bits[at] != other.bits[at]).collect();
    assert_eq!(record.bits.len(), other.bits.len());
    assert!(matches!(differing[..], [_]) || matches!(differing[..], [at, next] if next == at + 1), "{differing:?}");
    // Six bits that are 0 in both stand before the two that hold 1 to 3.
    let start = differing[0] - 6;
    assert_eq!(record.bits[start - 2..differing[0]], [&[false, true][..], &[false; 6]].concat());
    record.replace(start..start + 8, &bits_of(&[value]));
    stored.with_records(&[record])
}

// ── Texts before AC1021 ─────────────────────────────────────────────────────

/// The kinds of a table's record. Each begins with its name.
pub const TABLE_RECORDS: [i16; 9] = [
    BLOCK_RECORD, LAYER, TEXT_STYLE, LINETYPE, VIEW, COORDINATE_SYSTEM, VIEW_PORT, APPLICATION, DIMENSION_STYLE,
];

/// A text stored in the common way, as a length and that many bytes in the
/// drawing's code page. A program may count a zero behind the last letter: the
/// text is closed then.
pub fn text(letters: &[u8], closed: bool) -> Bits {
    let bytes = [letters, &[0][..usize::from(closed)]].concat();
    [short(bytes.len() as i16), bits_of(&bytes)].concat()
}

/// A text that a file holds.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Text {
    /// The record it stands in, or 0 for a part without records.
    pub handle: u64,
    pub letters: Vec<u8>,
    pub closed: bool,
}

/// The texts of a drawing, by which they are found among a record's bits. Only
/// a text of three letters or more is looked for: its length and its letters are
/// more bits than another value is alike to.
pub struct Texts {
    letters: HashSet<Vec<u8>>,
    beginnings: HashSet<(usize, u8)>,
}

impl Texts {
    /// Every text of the document that the library reads from the file: as it is
    /// stored, or in the ordinary way where that is refused, as it is for some
    /// drawings that were saved in another format than they came in.
    pub fn of(file: &[u8]) -> Self {
        let (_, info, version) = open(file);
        assert!(version < AC1021);
        let encoding = encoding_from_dwg_code_page(info.code_page);
        let document = try_read(file, Way::Stored).unwrap_or_else(|_refused| read(file, Way::Ordinary));
        let shown = format!("{document:?}");
        let mut letters = HashSet::new();
        let mut rest = shown.chars();
        while rest.by_ref().any(|letter| letter == '"') {
            let mut text = String::new();
            loop {
                match rest.next().expect("the end of a text") {
                    '"' => break,
                    '\\' => match rest.next().expect("an escape") {
                        'n' => text.push('\n'),
                        'r' => text.push('\r'),
                        't' => text.push('\t'),
                        '0' => text.push('\0'),
                        'u' => {
                            let digits: String = rest.by_ref().skip(1).take_while(|&letter| letter != '}').collect();
                            text.push(char::from_u32(u32::from_str_radix(&digits, 16).unwrap()).unwrap());
                        }
                        letter => text.push(letter),
                    },
                    letter => text.push(letter),
                }
            }
            let bytes = encode_legacy_string(&text, encoding);
            if (3..=i16::MAX as usize).contains(&bytes.len()) && !bytes.contains(&0) {
                letters.insert(bytes);
            }
        }
        let beginnings = letters.iter().flat_map(|text| [0, 1].map(|zero| (text.len() + zero, text[0]))).collect();
        Self { letters, beginnings }
    }

    /// The places of the texts between two places, one behind the other.
    fn find(&self, bits: &[bool], within: Range<usize>) -> Vec<(Range<usize>, Vec<u8>, bool)> {
        let mut found = Vec::new();
        let mut at = within.start;
        while at + 34 <= within.end {
            let mut walk = Walk::new(bits, at);
            at += 1;
            if bits[walk.at] {
                continue; // neither of the two forms of a length
            }
            let Ok(length) = usize::try_from(walk.short()) else { continue };
            if walk.at + 8 * length > within.end || length < 3 {
                continue;
            }
            if !self.beginnings.contains(&(length, walk.clone().byte())) {
                continue;
            }
            let mut letters = bytes_of(walk.take(8 * length));
            let closed = letters.last() == Some(&0);
            if closed {
                letters.pop();
            }
            if self.letters.contains(&letters) {
                found.push((at - 1..walk.at, letters, closed));
                at = walk.at;
            }
        }
        found
    }

    /// The places of a record's texts. Extended data and the data of an XRECORD
    /// have a way of their own of storing a text, and are passed over.
    fn places_in(&self, record: &Record) -> Vec<(Range<usize>, Vec<u8>, bool)> {
        if record.code == XRECORD {
            return Vec::new();
        }
        let mut from = record.own.unwrap_or(record.extended.end);
        let mut found = Vec::new();
        if TABLE_RECORDS.contains(&record.code) {
            let mut name = record.own();
            let mut letters = name.text();
            let closed = letters.last() == Some(&0);
            if closed {
                letters.pop();
            }
            if !letters.is_empty() {
                found.push((from..name.at, letters, closed));
            }
            from = name.at;
        }
        found.extend(self.find(&record.bits, from..record.references));
        found
    }

    /// The texts of every record of a file.
    pub fn in_records(&self, file: &[u8]) -> Vec<Text> {
        let records = Stored::open(file).records();
        records
            .iter()
            .flat_map(|record| {
                let texts = self.places_in(record).into_iter();
                texts.map(|(_, letters, closed)| Text { handle: record.handle, letters, closed })
            })
            .collect()
    }

    /// The texts in the list of classes, three for each class.
    pub fn in_classes(&self, file: &[u8]) -> Vec<Text> {
        let bits = bits_of(&section(file, CLASSES));
        let found = self.find(&bits, 160..bits.len());
        found.into_iter().map(|(_, letters, closed)| Text { handle: 0, letters, closed }).collect()
    }

    /// The drawing's settings with every text closed that is not empty.
    fn closed_header(&self, part: &[u8]) -> Vec<u8> {
        let size = u32::from_le_bytes(part[16..20].try_into().unwrap()) as usize;
        let mut bits = bits_of(&part[20..20 + size]);
        // Four numbers and four texts without a name begin it.
        let mut walk = Walk::new(&bits, 0);
        walk.doubles(4);
        let mut places = Vec::new();
        for _ in 0..4 {
            let start = walk.at;
            let letters = walk.text();
            if !letters.is_empty() {
                places.push((start..walk.at, letters));
            }
        }
        let rest = self.find(&bits, walk.at..bits.len());
        places.extend(rest.into_iter().map(|(place, letters, closed)| {
            assert!(!closed);
            (place, letters)
        }));
        let filled = bits.len();
        for (place, letters) in places.into_iter().rev() {
            bits.splice(place, text(&letters, true));
        }
        assert_eq!((bits.len() - filled) % 8, 0, "a letter more takes whole bytes");
        let data = bytes_of(&bits);
        let summed = [&(data.len() as u32).to_le_bytes()[..], &data].concat();
        let checksum = crc16(CRC16_SEED, &summed).to_le_bytes();
        [&part[..16], &summed[..], &checksum[..], &part[20 + size + 2..]].concat()
    }
}

/// The same drawing, before AC1021, with every text in the common way closed: in
/// the settings, the list of classes and the records. It is as AutoCAD saves a
/// drawing in the format of AC1018.
pub fn closed(file: &[u8]) -> Vec<u8> {
    let texts = Texts::of(file);
    let header = texts.closed_header(&section(file, HEADER));
    let stored = Stored::open(file);
    let mut records = stored.records();
    for record in &mut records {
        for (place, letters, closed) in texts.places_in(record).into_iter().rev() {
            // The value in a table's content is closed already.
            if !closed {
                record.replace(place, &text(&letters, true));
            }
        }
    }
    let mut classes = stored.classes();
    for class in &mut classes {
        for name in [&mut class.dxf_name, &mut class.cpp_class_name, &mut class.application_name] {
            assert!(!name.is_empty());
            name.push('\0');
        }
    }
    let classes = stored.part_of_classes(&classes);
    // Every record is laid anew: before AC1018 none may lie before the classes.
    let made = stored.with_records_and_parts(&records, &[(HEADER, &header), (CLASSES, &classes)]);
    for texts in [texts.in_records(&made), texts.in_classes(&made)] {
        assert!(!texts.is_empty() && texts.iter().all(|text| text.closed), "every text is closed");
    }
    made
}

/// The number of a part in the head of a file before AC1018.
fn number_of(name: &str) -> u8 {
    [HEADER, CLASSES, HANDLES].iter().position(|part| *part == name).expect("a part with a number") as u8
}

/// The same drawing with other bytes for some of its parts. An AC1021 drawing
/// loses its part AcDb:AppInfoHistory, for which the library's container has
/// no place and which its reader does not read.
pub fn with_parts(file: &[u8], changes: &[(&str, &[u8])]) -> Vec<u8> {
    let (mut reader, info, version) = open(file);
    let made = if version <= AC1015 {
        // The part goes to the end of the file, and its locator says so.
        let mut made = file.to_vec();
        let count = u32::from_le_bytes(file[0x15..0x19].try_into().unwrap()) as usize;
        let end = 0x19 + 9 * count;
        for (name, bytes) in changes {
            let number = number_of(name);
            let start = made.len() as u32;
            let locator = made[0x19..end].as_chunks_mut::<9>().0.iter_mut().find(|locator| locator[0] == number).unwrap();
            locator[1..5].copy_from_slice(&start.to_le_bytes());
            locator[5..9].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
            made.extend_from_slice(bytes);
        }
        let checksum = crc16(CRC16_SEED, &made[..end]);
        made[end..end + 2].copy_from_slice(&checksum.to_le_bytes());
        made
    } else {
        let sections: Vec<_> = info
            .section_descriptors
            .iter()
            .filter(|part| !part.name.is_empty() && !(version == AC1021 && part.name == "AcDb:AppInfoHistory"))
            .map(|part| {
                let bytes = match changes.iter().find(|(name, _)| *name == part.name) {
                    Some((_, bytes)) => bytes.to_vec(),
                    None if part.pages.is_empty() => vec![0; part.compressed_size as usize],
                    None => reader.get_section_buffer(&part.name, &info).expect("take out a part"),
                };
                (part, bytes)
            })
            .collect();
        let mut output = Cursor::new(Vec::new());
        if version == AC1021 {
            let mut writer = DwgFileHeaderWriterAC21::new(version, &mut output).unwrap();
            for (part, bytes) in &sections {
                writer.add_section(&mut output, &part.name, bytes).unwrap();
            }
            writer.write_file(&mut output).unwrap();
        } else {
            let maintenance = info.acad_maintenance_version;
            let mut writer = DwgFileHeaderWriterAC18::new(version, maintenance, &mut output).unwrap();
            writer.set_code_page(info.code_page);
            for (part, bytes) in &sections {
                let page = part.decompressed_size as usize;
                writer.add_section(&mut output, &part.name, bytes, part.encoding == 2, page).unwrap();
            }
            writer.write_file(&mut output).unwrap();
        }
        output.into_inner()
    };
    for (name, bytes) in changes {
        assert!(section(&made, name) == *bytes, "{version:?}: the drawing has the changed {name}");
    }
    made
}
