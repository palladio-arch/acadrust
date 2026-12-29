//! The section AcDb:Header of a DWG drawing holds, between the variables that
//! have a name, some that have none: numbers, texts and longs at its beginning,
//! longs before USERI1, behind TDUPDATE and behind CAMERADISPLAY, some bits, and
//! TSTACKALIGN and TSTACKSIZE, which the library has no variable for. Some
//! drawings have further bits behind the last field, a block behind the last
//! handle, and bytes behind the mark that ends the section. Nobody knows what
//! they mean. These tests hold what a file states there: a drawing that is read
//! and written again in the same format has the same at each of these places.
//! So it has the corners of its extents where they say that there are none.
//!
//! The library's reader cannot tell whether a value it drops is in the written
//! file, so a header is read here by its bits, with a reader of the tests' own.
//! In what it gives, a field without a name has a name in small letters.

mod stored_records;

use std::io::Cursor;

use acadrust::io::dwg::crc::{crc16, CRC16_SEED};
use acadrust::io::dwg::dwg_reader::DwgFileHeaderInfo;
use acadrust::io::dwg::dwg_stream_readers::header_reader::read_header_with_encoding;
use acadrust::io::dwg::file_headers::section_definition::{end_sentinels, start_sentinels};
use acadrust::io::dwg::file_headers::{
    file_header_ac18::DwgFileHeaderWriterAC18, file_header_ac21::DwgFileHeaderWriterAC21,
};
use acadrust::io::dwg::DwgVersion;
use acadrust::io::dxf::code_page::encoding_from_dwg_code_page;
use acadrust::types::DxfVersion::{
    self, AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
};
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfError, DxfWriter, EntityType, Line, Vector3};

const HEADER: &str = "AcDb:Header";
const FORMATS: [DxfVersion; 8] =
    [AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032];
/// The bits of the flags that are variables of the library.
const NAMED_FLAGS: i32 = 0x6FFF;
/// The handles that the library writes as null whatever the file holds.
const NULL_HANDLES: [&str; 4] = ["PUCSBASE", "UCSBASE", "handle_without_name", "DRAGVS"];
const BEHIND_FIELDS: &str = "bits behind the last field";
const BEHIND_HANDLES: &str = "bits behind the last handle";
const BEHIND_END: &str = "bytes behind the end mark";

// ── The repository's drawings ───────────────────────────────────────────────

/// When a drawing gets its whole header back, byte for byte.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Whole {
    /// Also while the unnamed fields are constants: it holds just those.
    Always,
    /// With the unnamed fields, in both ways of reading. One of these needs its
    /// extents as read as well.
    BothWays,
    /// With them, read as it is stored. The ordinary way changes the next free
    /// handle.
    StoredOnly,
    /// Not even then: something else of it is written otherwise.
    Never,
}
use Whole::{Always, BothWays, Never, StoredOnly};

struct Drawing {
    path: &'static str,
    version: DxfVersion,
    whole: Whole,
    /// It has something other than the writer's constants at the unnamed places.
    unnamed: bool,
    /// What it has there takes another number of bits than the constants do.
    sized: bool,
}

const fn drawing(
    path: &'static str,
    version: DxfVersion,
    whole: Whole,
    unnamed: bool,
    sized: bool,
) -> Drawing {
    Drawing { path, version, whole, unnamed, sized }
}

const ANONYMOUS: &str = "anonymous-names.dwg";
const COLUMNS_2004: &str = "fixtures/annotative-mtext-columns/annotative-columns-2004.dwg";
const COLUMNS_2007: &str = "fixtures/annotative-mtext-columns/annotative-columns-2007.dwg";
const DIMASSOC: &str = "fixtures/associative/dimassoc-perpendicular.dwg";
const INLINE_GROUP: &str = "fixtures/associative/r2010-v2-inline-group.dwg";
const POINT: &str = "fixtures/dynamic-blocks/point.dwg";
const NOT_HELD: &str = "fixtures/legacy_escapes/ac1015_not_held.dwg";
const R13: &str = "fixtures/proxy_r13_r14/oda_r13.dwg";
const R14: &str = "fixtures/proxy_r13_r14/oda_r14.dwg";
const SUBENTITIES: &str = "fixtures/subentity-data/subentities-AC1032.dwg";
const SHORT_TRAILER: &str = "r2004_short_header_trailer.dwg";

/// Every drawing under `tests` from AC1012 on.
const DRAWINGS: [Drawing; 39] = [
    drawing(ANONYMOUS, AC1032, BothWays, true, true),
    drawing("datatable/point_object_id.dwg", AC1032, BothWays, true, true),
    drawing(COLUMNS_2004, AC1018, Never, true, true),
    drawing(COLUMNS_2007, AC1021, StoredOnly, true, true),
    drawing("fixtures/annotative-mtext-columns/annotative-columns-2018.dwg", AC1032, BothWays, true, true),
    drawing("fixtures/annotative-mtext-columns/annotative-columns-single-2007.dwg", AC1021, StoredOnly, true, true),
    drawing(DIMASSOC, AC1027, BothWays, true, true),
    drawing(INLINE_GROUP, AC1024, BothWays, true, false),
    drawing("fixtures/dynamic-blocks/constraints.dwg", AC1032, BothWays, true, true),
    drawing("fixtures/dynamic-blocks/lookup.dwg", AC1032, BothWays, true, true),
    drawing(POINT, AC1032, BothWays, true, true),
    drawing("fixtures/dynamic-blocks/polar.dwg", AC1032, BothWays, true, true),
    drawing("fixtures/dynamic-blocks/xy.dwg", AC1032, BothWays, true, true),
    drawing("fixtures/issue1583/annotative-block-2007.dwg", AC1021, StoredOnly, true, true),
    drawing("fixtures/issue1583/annotative-block-2013.dwg", AC1027, StoredOnly, true, true),
    drawing("fixtures/issue1583/annotative-block-2018.dwg", AC1032, BothWays, true, true),
    drawing("fixtures/issue1583/annotative-mixed-2007.dwg", AC1021, StoredOnly, true, true),
    drawing("fixtures/issue1583/annotative-mixed-2010.dwg", AC1024, BothWays, true, true),
    drawing("fixtures/issue1583/annotative-single-2007.dwg", AC1021, StoredOnly, true, true),
    drawing("fixtures/issue1583/annotative_2007.dwg", AC1021, StoredOnly, true, true),
    drawing("fixtures/issue177/annotative_2018.dwg", AC1032, BothWays, true, true),
    drawing("fixtures/issue234/poly_self_intersection.dwg", AC1032, StoredOnly, true, true),
    drawing("fixtures/legacy_escapes/ac1015_ansi_936_cif.dwg", AC1015, Always, false, false),
    drawing("fixtures/legacy_escapes/ac1015_ansi_936_mif.dwg", AC1015, Always, false, false),
    drawing("fixtures/legacy_escapes/ac1015_held_0.dwg", AC1015, Never, false, false),
    drawing("fixtures/legacy_escapes/ac1015_held_1.dwg", AC1015, Never, false, false),
    drawing("fixtures/legacy_escapes/ac1015_held_2.dwg", AC1015, Never, false, false),
    drawing(NOT_HELD, AC1015, Always, false, false),
    drawing("fixtures/legacy_escapes/ac1018_held_0.dwg", AC1018, Never, false, false),
    drawing("fixtures/legacy_escapes/ac1018_held_1.dwg", AC1018, Never, false, false),
    drawing("fixtures/legacy_escapes/ac1018_held_2.dwg", AC1018, Never, false, false),
    drawing("fixtures/mtext-frame/frame-without-scale.dwg", AC1032, Always, false, false),
    drawing(R13, AC1012, BothWays, true, true),
    drawing(R14, AC1014, BothWays, true, true),
    drawing("fixtures/subentity-data/subentities-AC1015.dwg", AC1015, Never, false, false),
    drawing(SUBENTITIES, AC1032, Never, true, false),
    drawing("fixtures/viewport-status-flags/viewport-status-flags.dwg", AC1032, Always, false, false),
    drawing("mpolygon-fixture.dwg", AC1027, BothWays, true, true),
    drawing(SHORT_TRAILER, AC1018, Never, true, false),
];

impl Drawing {
    fn bytes(&self) -> Vec<u8> {
        std::fs::read(format!("tests/{}", self.path))
            .unwrap_or_else(|error| panic!("{}: {error}", self.path))
    }

    fn name(&self) -> &'static str {
        self.path.rsplit('/').next().unwrap()
    }

    /// One drawing is refused where it is read as it is stored, for a part that
    /// has nothing to do with its header.
    fn read_by(&self, way: Way) -> bool {
        way == Way::Ordinary || self.path != SHORT_TRAILER
    }
}

fn drawing_at(path: &str) -> &'static Drawing {
    DRAWINGS.iter().find(|drawing| drawing.path == path).expect("a drawing of the list")
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    Stored,
    Ordinary,
}

const WAYS: [Way; 2] = [Way::Stored, Way::Ordinary];

fn try_read(file: &[u8], way: Way) -> Result<CadDocument, DxfError> {
    let reader = DwgReader::from_stream(Cursor::new(file));
    let mut reader = if way == Way::Stored { reader.with_stored_form() } else { reader };
    reader.read()
}

fn read(file: &[u8], way: Way) -> CadDocument {
    try_read(file, way).unwrap_or_else(|error| panic!("read a DWG drawing, {way:?}: {error}"))
}

fn write(document: &CadDocument) -> Vec<u8> {
    DwgWriter::write_to_vec(document).expect("write a DWG drawing")
}

// ── The container ───────────────────────────────────────────────────────────

struct Container<'a> {
    reader: DwgReader<Cursor<&'a [u8]>>,
    info: DwgFileHeaderInfo,
    version: DxfVersion,
}

impl<'a> Container<'a> {
    fn open(file: &'a [u8]) -> Self {
        let mut reader = DwgReader::from_stream(Cursor::new(file));
        let info = reader.read_file_header().expect("read the DWG file header");
        let version = DxfVersion::parse(&info.version_string).expect("a DWG format");
        Self { reader, info, version }
    }

    fn section(&mut self, name: &str) -> Vec<u8> {
        self.reader
            .get_section_buffer(name, &self.info)
            .unwrap_or_else(|error| panic!("{:?}: take out {name}: {error}", self.version))
    }

    /// What the library's reader gives for the header.
    fn variables(&mut self) -> acadrust::document::HeaderVariables {
        let section = self.section(HEADER);
        read_header_with_encoding(
            &section,
            self.version,
            self.info.acad_maintenance_version,
            encoding_from_dwg_code_page(self.info.code_page),
        )
        .expect("read AcDb:Header")
    }
}

fn header_part(file: &[u8]) -> Vec<u8> {
    Container::open(file).section(HEADER)
}

/// The same drawing with another part AcDb:Header. An AC1021 drawing loses its
/// part AcDb:AppInfoHistory, for which the library's container has no place and
/// which its reader does not read.
fn with_header_part(file: &[u8], part: &[u8]) -> Vec<u8> {
    let mut input = Container::open(file);
    let changed = if input.version <= AC1015 {
        // The part goes to the end of the file, and its locator, the one with
        // the number 0, says so. Everything else keeps its place.
        let long = |at: usize| i32::from_le_bytes(file[at..at + 4].try_into().unwrap());
        let locators_end = 0x19 + 9 * long(0x15) as usize;
        let locator = (0x19..locators_end).step_by(9).find(|&at| file[at] == 0).unwrap();
        assert_eq!(long(locator + 1), input.info.section_locators[HEADER].0 as i32);
        let mut changed = file.to_vec();
        changed[locator + 1..locator + 5].copy_from_slice(&(file.len() as i32).to_le_bytes());
        changed[locator + 5..locator + 9].copy_from_slice(&(part.len() as i32).to_le_bytes());
        let checksum = |file: &[u8]| crc16(CRC16_SEED, &file[..locators_end]).to_le_bytes();
        assert_eq!(file[locators_end..locators_end + 2], checksum(file), "the locators' checksum");
        let sum = checksum(&changed);
        changed[locators_end..locators_end + 2].copy_from_slice(&sum);
        changed.extend_from_slice(part);
        changed
    } else {
        let sections: Vec<_> = input
            .info
            .section_descriptors
            .clone()
            .into_iter()
            .filter(|section| {
                let left_out = input.version == AC1021 && section.name == "AcDb:AppInfoHistory";
                !section.name.is_empty() && !left_out
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|section| {
                let bytes = if section.name == HEADER {
                    part.to_vec()
                } else if section.pages.is_empty() {
                    vec![0; section.compressed_size as usize]
                } else {
                    input.section(&section.name)
                };
                (section, bytes)
            })
            .collect();
        let mut output = Cursor::new(Vec::new());
        if input.version == AC1021 {
            let mut writer = DwgFileHeaderWriterAC21::new(AC1021, &mut output).unwrap();
            for (section, bytes) in &sections {
                writer.add_section(&mut output, &section.name, bytes).unwrap();
            }
            writer.write_file(&mut output).unwrap();
        } else {
            let maintenance = input.info.acad_maintenance_version;
            let mut writer =
                DwgFileHeaderWriterAC18::new(input.version, maintenance, &mut output).unwrap();
            writer.set_code_page(input.info.code_page);
            for (section, bytes) in &sections {
                let page = section.decompressed_size as usize;
                writer
                    .add_section(&mut output, &section.name, bytes, section.encoding == 2, page)
                    .unwrap();
            }
            writer.write_file(&mut output).unwrap();
        }
        output.into_inner()
    };
    assert!(header_part(&changed) == part, "the drawing has the changed header");
    changed
}

// ── The header by its bits ──────────────────────────────────────────────────

type Bits = Vec<bool>;

fn bits_of(bytes: &[u8]) -> Bits {
    bytes.iter().flat_map(|byte| (0..8).rev().map(move |bit| byte >> bit & 1 != 0)).collect()
}

fn bytes_of(bits: &[bool]) -> Vec<u8> {
    bits.chunks(8)
        .map(|bits| bits.iter().fold(0, |byte, &bit| byte << 1 | u8::from(bit)) << (8 - bits.len()))
        .collect()
}

fn shown(bits: &[bool]) -> String {
    let digits: String = bits.iter().map(|&bit| if bit { '1' } else { '0' }).collect();
    format!("{} bits {digits}", bits.len())
}

/// How a field is stored.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Bit,
    Byte,
    /// These four begin with two bits, or three, that say how much follows.
    Short,
    Long,
    LongLong,
    Double,
    RawDouble,
    /// A `Short` with the number of characters, and they.
    Text,
    /// Four bits for the kind of reference, four for the number of bytes.
    Handle,
}
use Kind::{Bit, Byte, Double, Long, LongLong, RawDouble, Short, Text};

#[derive(Clone, Debug, PartialEq)]
struct Field {
    name: String,
    kind: Kind,
    bits: Bits,
}

fn little_endian(bits: &[bool]) -> u64 {
    bytes_of(bits).iter().rev().fold(0, |value, &byte| value << 8 | u64::from(byte))
}

/// The value of a field, or none for a text or a double.
fn whole_number(kind: Kind, bits: &[bool]) -> Option<i64> {
    Some(match (kind, bits) {
        (Bit | Byte, _) => bytes_of(bits)[0] as i64 >> (8 - bits.len()),
        (Short, [false, false, rest @ ..]) => i64::from(little_endian(rest) as i16),
        (Long, [false, false, rest @ ..]) => i64::from(little_endian(rest) as i32),
        (Short | Long, [false, true, rest @ ..]) => little_endian(rest) as i64,
        (Short, [true, true]) => 256,
        (Short | Long, [true, false]) => 0,
        (LongLong, _) => little_endian(&bits[3..]) as i64,
        (Kind::Handle, _) => {
            bytes_of(&bits[8..]).iter().fold(0, |value, &byte| value << 8 | i64::from(byte))
        }
        _ => return None,
    })
}

impl Field {
    fn number(&self) -> i64 {
        whole_number(self.kind, &self.bits)
            .unwrap_or_else(|| panic!("{} has no whole number: {self:?}", self.name))
    }

    /// The value in words, the same for two forms of one value.
    fn value(&self) -> String {
        match (self.kind, self.bits.as_slice()) {
            (Double, [true, false]) => "0.0".to_owned(),
            (Double, [false, true]) => "1.0".to_owned(),
            (Double, [false, false, rest @ ..]) | (RawDouble, rest) => {
                format!("{:?}", f64::from_bits(little_endian(rest)))
            }
            (Text, bits) => {
                let (prefix, characters) = text_prefix(bits);
                let bytes = bytes_of(&bits[prefix..]);
                if bytes.len() == characters {
                    let end = bytes.iter().rposition(|&byte| byte != 0).map_or(0, |last| last + 1);
                    return format!("\"{}\"", bytes[..end].escape_ascii());
                }
                let units: Vec<_> =
                    bytes.chunks(2).map(|unit| u16::from_le_bytes([unit[0], unit[1]])).collect();
                format!("{:?}", String::from_utf16_lossy(&units).trim_end_matches('\0'))
            }
            (Kind::Handle, _) => format!("{:X}", self.number()),
            _ => self.number().to_string(),
        }
    }

    fn is_unnamed(&self) -> bool {
        self.name.starts_with(|first: char| first.is_ascii_lowercase())
            && !NULL_HANDLES.contains(&self.name.as_str())
    }
}

/// How many bits the number at the beginning of a text takes, and the number.
fn text_prefix(bits: &[bool]) -> (usize, usize) {
    let prefix = width(Short, AC1015, bits);
    (prefix, whole_number(Short, &bits[..prefix]).unwrap().max(0) as usize)
}

/// How many bits the field takes that begins here.
fn width(kind: Kind, version: DxfVersion, bits: &[bool]) -> usize {
    let code = |payloads: [usize; 4]| 2 + payloads[usize::from(bits[0]) * 2 + usize::from(bits[1])];
    match kind {
        Bit => 1,
        Byte => 8,
        Short => code([16, 8, 0, 0]),
        Long => code([32, 8, 0, 0]),
        Double => code([64, 0, 0, 0]),
        LongLong => {
            3 + 8 * bits[..3].iter().fold(0, |count, &bit| count << 1 | usize::from(bit))
        }
        RawDouble => 64,
        Text => {
            let (prefix, characters) = text_prefix(bits);
            prefix + characters * if version >= AC1021 { 16 } else { 8 }
        }
        Kind::Handle => 8 + 8 * usize::from(bytes_of(&bits[..8])[0] & 0xF),
    }
}

fn long(value: i32) -> Bits {
    match value {
        0 => vec![true, false],
        1..=255 => [vec![false, true], bits_of(&[value as u8])].concat(),
        _ => [vec![false; 2], bits_of(&value.to_le_bytes())].concat(),
    }
}

fn short(value: i16) -> Bits {
    match value {
        256 => vec![true, true],
        0..=255 => long(value.into()),
        _ => [vec![false; 2], bits_of(&value.to_le_bytes())].concat(),
    }
}

fn double(value: f64) -> Bits {
    [vec![false; 2], bits_of(&value.to_le_bytes())].concat()
}

/// A text without a zero at its end: units of two bytes from AC1021 on, before
/// that single bytes, which are ASCII here.
fn text(version: DxfVersion, characters: &str) -> Bits {
    let (count, bytes): (_, Vec<u8>) = if version >= AC1021 {
        let units: Vec<_> = characters.encode_utf16().collect();
        (units.len(), units.into_iter().flat_map(u16::to_le_bytes).collect())
    } else {
        assert!(characters.is_ascii());
        (characters.len(), characters.bytes().collect())
    };
    [short(count as i16), bits_of(&bytes)].concat()
}

/// A header taken apart. From AC1021 on the data, the texts and the handles
/// stand apart; before, all stand in `data` in one row.
#[derive(Clone, Debug, PartialEq)]
struct Header {
    version: DxfVersion,
    /// A second long behind the section's size, in some formats.
    second_long: Vec<u8>,
    data: Vec<Field>,
    texts: Vec<Field>,
    handles: Vec<Field>,
    /// With the bits that fill the last byte, where nothing else follows.
    behind_fields: Bits,
    behind_handles: Bits,
    behind_end: Vec<u8>,
}

/// The bits from `at` to `end`, taken field by field.
struct Row<'a> {
    bits: &'a [bool],
    at: usize,
    end: usize,
}

impl Row<'_> {
    fn rest(&self) -> Bits {
        self.bits[self.at..self.end].to_vec()
    }
}

struct Walk<'a> {
    version: DxfVersion,
    data: Row<'a>,
    /// Texts and handles, from AC1021 on.
    apart: Option<(Row<'a>, Row<'a>)>,
    header: Header,
}

impl Walk<'_> {
    fn take(&mut self, kind: Kind, name: String, in_data: bool) -> &Field {
        let (row, fields) = match (&mut self.apart, kind) {
            (Some((texts, _)), Text) => (texts, &mut self.header.texts),
            (Some((_, handles)), Kind::Handle) if !in_data => (handles, &mut self.header.handles),
            _ => (&mut self.data, &mut self.header.data),
        };
        let bits = &row.bits[row.at..row.end];
        let bits = bits[..width(kind, self.version, bits)].to_vec();
        row.at += bits.len();
        fields.push(Field { name, kind, bits });
        fields.last().unwrap()
    }

    /// Fields of one kind, one after another, by their names.
    fn all(&mut self, kind: Kind, names: &str) {
        for name in names.split_whitespace() {
            self.take(kind, name.to_owned(), false);
        }
    }

    fn parts(&mut self, kind: Kind, names: &str, parts: &[&str]) {
        for name in names.split_whitespace() {
            for part in parts {
                self.take(kind, format!("{name}.{part}"), false);
            }
        }
    }

    fn points(&mut self, names: &str) {
        self.parts(Double, names, &["x", "y", "z"]);
    }

    fn color(&mut self, name: &str) {
        self.all(Short, name);
        if self.version >= AC1018 {
            self.take(Long, format!("{name}.color"), false);
            let names = self.take(Byte, format!("{name}.names"), false).number();
            for (bit, part) in [(1, "name"), (2, "book")] {
                if names & bit != 0 {
                    self.take(Text, format!("{name}.{part}"), false);
                }
            }
        }
    }

    fn handles(&mut self, names: &str) {
        self.all(Kind::Handle, names);
    }

    /// The fields in the order of the file.
    fn fields(&mut self) {
        let version = self.version;
        let r14 = version <= AC1014;
        let [r2000, r2004, r2007, r2010, r2013] =
            [AC1015, AC1018, AC1021, AC1024, AC1027].map(|first| version >= first);

        if r2013 {
            self.all(LongLong, "REQUIREDVERSIONS");
        }
        self.all(Double, "number_1 number_2 number_3 number_4");
        self.all(Text, "text_1 text_2 text_3 text_4");
        self.all(Long, "long_1 long_2");
        if r14 {
            self.all(Short, "short");
        }
        if !r2004 {
            self.handles("CURRENT_VIEWPORT");
        }

        self.all(Bit, "DIMASO DIMSHO");
        if r14 {
            self.all(Bit, "dimsav");
        }
        self.all(Bit, "PLINEGEN ORTHOMODE REGENMODE FILLMODE QTEXTMODE PSLTSCALE LIMCHECK");
        if r14 {
            self.all(Bit, "BLIPMODE");
        }
        if r2004 {
            self.all(Bit, "behind_limcheck");
        }
        self.all(Bit, "USRTIMER SKPOLY ANGDIR SPLFRAME");
        if r14 {
            self.all(Bit, "ATTREQ ATTDIA");
        }
        self.all(Bit, "MIRRTEXT WORLDVIEW");
        if r14 {
            self.all(Bit, "wireframe");
        }
        self.all(Bit, "TILEMODE PLIMCHECK VISRETAIN");
        if r14 {
            self.all(Bit, "DELOBJ");
        }
        self.all(Bit, "DISPSILH PELLIPSE");
        self.all(Short, "PROXYGRAPHICS");
        if r14 {
            self.all(Short, "DRAGMODE");
        }

        self.all(Short, "TREEDEPTH LUNITS LUPREC AUNITS AUPREC");
        if r14 {
            self.all(Short, "OSMODE");
        }
        self.all(Short, "ATTMODE");
        if r14 {
            self.all(Short, "COORDS");
        }
        self.all(Short, "PDMODE");
        if r14 {
            self.all(Short, "PICKSTYLE");
        }
        if r2004 {
            self.all(Long, "before_useri1_1 before_useri1_2 before_useri1_3");
        }
        self.all(Short, "USERI1 USERI2 USERI3 USERI4 USERI5");
        self.all(Short, "SPLINESEGS SURFU SURFV SURFTYPE SURFTAB1 SURFTAB2 SPLINETYPE SHADEDGE");
        self.all(Short, "SHADEDIF UNITMODE MAXACTVP ISOLINES CMLJUST TEXTQLTY");
        self.all(Double, "LTSCALE TEXTSIZE TRACEWID SKETCHINC FILLETRAD THICKNESS ANGBASE PDSIZE");
        self.all(Double, "PLINEWID USERR1 USERR2 USERR3 USERR4 USERR5 CHAMFERA CHAMFERB CHAMFERC");
        self.all(Double, "CHAMFERD FACETRES CMLSCALE CELTSCALE");
        self.all(Text, "MENU");

        self.parts(Long, "TDCREATE TDUPDATE", &["day", "ms"]);
        if r2004 {
            self.all(Long, "behind_tdupdate_1 behind_tdupdate_2 behind_tdupdate_3");
        }
        self.parts(Long, "TDINDWG TDUSRTIMER", &["days", "ms"]);
        self.color("CECOLOR");
        self.take(Kind::Handle, "HANDSEED".to_owned(), true);
        self.handles("CLAYER TEXTSTYLE CELTYPE");
        if r2007 {
            self.handles("CMATERIAL");
        }
        self.handles("DIMSTYLE CMLSTYLE");
        if r2000 {
            self.all(Double, "PSVPSCALE");
        }

        for (space, base) in [("P", "PUCSBASE"), ("", "UCSBASE")] {
            let own = |names: &str| {
                names.split_whitespace().map(|name| format!("{space}{name} ")).collect::<String>()
            };
            self.points(&own("INSBASE EXTMIN EXTMAX"));
            self.parts(RawDouble, &own("LIMMIN LIMMAX"), &["x", "y"]);
            self.all(Double, &own("ELEVATION"));
            self.points(&own("UCSORG UCSXDIR UCSYDIR"));
            self.handles(&own("UCSNAME"));
            if r2000 {
                self.handles(&own("UCSORTHOREF"));
                self.all(Short, &own("UCSORTHOVIEW"));
                self.handles(base);
                self.points(&own("UCSORGTOP UCSORGBOTTOM UCSORGLEFT UCSORGRIGHT"));
                self.points(&own("UCSORGFRONT UCSORGBACK"));
            }
        }
        if r2000 {
            self.all(Text, "DIMPOST DIMAPOST");
        }

        if r14 {
            self.all(Bit, "DIMTOL DIMLIM DIMTIH DIMTOH DIMSE1 DIMSE2 DIMALT DIMTOFL DIMSAH DIMTIX");
            self.all(Bit, "DIMSOXD");
            self.all(Byte, "DIMALTD DIMZIN");
            self.all(Bit, "DIMSD1 DIMSD2");
            self.all(Byte, "DIMTOLJ DIMJUST DIMFIT");
            self.all(Bit, "DIMUPT");
            self.all(Byte, "DIMTZIN DIMALTZ DIMALTTZ DIMTAD");
            self.all(Short, "DIMUNIT DIMAUNIT DIMDEC DIMTDEC DIMALTU DIMALTTD");
            self.handles("DIMTXSTY");
        }
        self.all(Double, "DIMSCALE DIMASZ DIMEXO DIMDLI DIMEXE DIMRND DIMDLE DIMTP DIMTM");
        if r2007 {
            self.all(Double, "DIMFXL DIMJOGANG");
            self.all(Short, "DIMTFILL");
            self.color("DIMTFILLCLR");
        }
        if r2000 {
            self.all(Bit, "DIMTOL DIMLIM DIMTIH DIMTOH DIMSE1 DIMSE2");
            self.all(Short, "DIMTAD DIMZIN DIMAZIN");
        }
        if r2007 {
            self.all(Short, "DIMARCSYM");
        }
        self.all(Double, "DIMTXT DIMCEN DIMTSZ DIMALTF DIMLFAC DIMTVP DIMTFAC DIMGAP");
        if r14 {
            self.all(Text, "DIMPOST DIMAPOST DIMBLK DIMBLK1 DIMBLK2");
        }
        if r2000 {
            self.all(Double, "DIMALTRND");
            self.all(Bit, "DIMALT");
            self.all(Short, "DIMALTD");
            self.all(Bit, "DIMTOFL DIMSAH DIMTIX DIMSOXD");
        }
        for name in ["DIMCLRD", "DIMCLRE", "DIMCLRT"] {
            self.color(name);
        }
        if r2000 {
            self.all(Short, "DIMADEC DIMDEC DIMTDEC DIMALTU DIMALTTD DIMAUNIT DIMFRAC DIMLUNIT");
            self.all(Short, "DIMDSEP DIMTMOVE DIMJUST");
            self.all(Bit, "DIMSD1 DIMSD2");
            self.all(Short, "DIMTOLJ DIMTZIN DIMALTZ DIMALTTZ");
            self.all(Bit, "DIMUPT");
            self.all(Short, "DIMATFIT");
        }
        if r2007 {
            self.all(Bit, "DIMFXLON");
        }
        if r2010 {
            self.all(Bit, "DIMTXTDIRECTION");
            self.all(Double, "DIMALTMZF");
            self.all(Text, "DIMALTMZS");
            self.all(Double, "DIMMZF");
            self.all(Text, "DIMMZS");
        }
        if r2000 {
            self.handles("DIMTXSTY DIMLDRBLK DIMBLK DIMBLK1 DIMBLK2");
        }
        if r2007 {
            self.handles("DIMLTYPE DIMLTEX1 DIMLTEX2");
        }
        if r2000 {
            self.all(Short, "DIMLWD DIMLWE");
        }

        self.handles("BLOCKS LAYERS STYLES LINETYPES VIEWS UCSS VPORTS APPIDS DIMSTYLES");
        if !r2004 {
            self.handles("VIEWPORT_HEADERS");
        }
        self.handles("GROUPS MLINESTYLES NAMED_OBJECTS");
        if r2000 {
            self.all(Short, "tstackalign tstacksize");
            self.all(Text, "HYPERLINKBASE STYLESHEET");
            self.handles("LAYOUTS PLOTSETTINGS PLOTSTYLES");
        }
        if r2004 {
            self.handles("MATERIALS COLORS");
        }
        if r2007 {
            self.handles("VISUALSTYLES");
        }
        if r2013 {
            self.handles("handle_without_name");
        }
        if r2000 {
            self.all(Long, "FLAGS");
            self.all(Short, "INSUNITS");
            if self.take(Short, "CEPSNTYPE".to_owned(), false).number() == 3 {
                self.handles("CPSNID");
            }
            self.all(Text, "FINGERPRINTGUID VERSIONGUID");
        }
        if r2004 {
            self.all(Byte, "SORTENTS INDEXCTL HIDETEXT XCLIPFRAME DIMASSOC HALOGAP");
            self.all(Short, "OBSCOLOR INTERSECTIONCOLOR");
            self.all(Byte, "OBSLTYPE INTERSECTIONDISPLAY");
            self.all(Text, "PROJECTNAME");
        }
        self.handles("PAPER_SPACE MODEL_SPACE BYLAYER BYBLOCK CONTINUOUS");
        if r2007 {
            self.all(Bit, "CAMERADISPLAY");
            self.all(Long, "behind_cameradisplay_1 behind_cameradisplay_2");
            self.all(Double, "behind_cameradisplay_3");
            self.all(Double, "STEPSPERSEC STEPSIZE 3DDWFPREC LENSLENGTH CAMERAHEIGHT");
            self.all(Byte, "SOLIDHIST SHOWHIST");
            self.all(Double, "PSOLWIDTH PSOLHEIGHT LOFTANG1 LOFTANG2 LOFTMAG1 LOFTMAG2");
            self.all(Short, "LOFTPARAM");
            self.all(Byte, "LOFTNORMALS");
            self.all(Double, "LATITUDE LONGITUDE NORTHDIRECTION");
            self.all(Long, "TIMEZONE");
            self.all(Byte, "LIGHTGLYPHDISPLAY TILEMODELIGHTSYNCH DWFFRAME DGNFRAME");
            self.all(Bit, "REALWORLDSCALE");
            self.color("INTERFERECOLOR");
            self.handles("INTERFEREOBJVS INTERFEREVPVS DRAGVS");
            self.all(Byte, "CSHADOW");
            self.all(Double, "SHADOWPLANELOCATION");
        }
    }
}

fn width_of(fields: &[Field]) -> usize {
    fields.iter().map(|field| field.bits.len()).sum()
}

fn joined(fields: &[Field]) -> Bits {
    fields.iter().flat_map(|field| field.bits.iter().copied()).collect()
}

impl Header {
    fn of(file: &[u8]) -> Self {
        let mut container = Container::open(file);
        let maintenance = container.info.acad_maintenance_version;
        Self::read(&container.section(HEADER), container.version, maintenance)
    }

    fn read(part: &[u8], version: DxfVersion, maintenance: u8) -> Self {
        assert_eq!(part[..16], start_sentinels::HEADER, "the mark at the start");
        let size = u32::from_le_bytes(part[16..20].try_into().unwrap()) as usize;
        let start = if DwgVersion::has_section_extra_rl(version, maintenance) { 24 } else { 20 };
        let end = start + size;
        assert_eq!(
            part[end..end + 2],
            crc16(CRC16_SEED, &part[16..end]).to_le_bytes(),
            "{version:?}: the checksum inside the header"
        );
        assert_eq!(part[end + 2..end + 18], end_sentinels::HEADER, "the mark at the end");

        let bits = bits_of(&part[start..end]);
        let row = |at, end| Row { bits: &bits, at, end };
        let word = |at: usize| little_endian(&bits[at..at + 16]) as usize;
        let mut data = row(0, bits.len());
        let mut apart = None;
        if version >= AC1021 {
            // The data begin with the place at which the handles do. The bit
            // before it says whether there are texts; then their length
            // stands before that bit, and they before their length.
            let handles = little_endian(&bits[..32]) as usize;
            let mut end = handles - 1;
            let mut texts = end;
            if bits[handles - 1] {
                end -= 16;
                let mut length = word(end);
                if length & 0x8000 != 0 {
                    end -= 16;
                    length = length & 0x7FFF | word(end) << 15;
                }
                texts = end - length;
            }
            data = row(32, texts);
            apart = Some((row(texts, end), row(handles, bits.len())));
        }
        let header = Self {
            version,
            second_long: part[20..start].to_vec(),
            data: Vec::new(),
            texts: Vec::new(),
            handles: Vec::new(),
            behind_fields: Vec::new(),
            behind_handles: Vec::new(),
            behind_end: part[end + 18..].to_vec(),
        };
        let mut walk = Walk { version, data, apart, header };
        walk.fields();
        let Walk { data, apart, mut header, .. } = walk;
        header.behind_fields = data.rest();
        if let Some((texts, handles)) = apart {
            assert_eq!(texts.at, texts.end, "{version:?}: the last text ends the texts");
            header.behind_handles = handles.rest();
        }
        header
    }

    /// The bits up to those behind the last field, or from AC1021 on up to
    /// those behind the last handle.
    fn bits(&self) -> Bits {
        let mut bits = joined(&self.data);
        if self.version < AC1021 {
            return bits;
        }
        let texts = joined(&self.texts);
        bits.extend(&self.behind_fields);
        bits.extend(&texts);
        if !texts.is_empty() {
            assert!(texts.len() < 0x8000, "the length of the texts takes one word");
            bits.extend(bits_of(&(texts.len() as u16).to_le_bytes()));
        }
        bits.push(!texts.is_empty());
        let handles = 32 + bits.len() as u32;
        [bits_of(&handles.to_le_bytes()), bits, joined(&self.handles)].concat()
    }

    /// The part these fields make.
    fn part(&self) -> Vec<u8> {
        let mut bits = self.bits();
        bits.extend(if self.version < AC1021 { &self.behind_fields } else { &self.behind_handles });
        assert_eq!(bits.len() % 8, 0, "whole bytes");
        let mut summed = (bits.len() as u32 / 8).to_le_bytes().to_vec();
        summed.extend_from_slice(&self.second_long);
        summed.extend(bytes_of(&bits));
        let checksum = crc16(CRC16_SEED, &summed).to_le_bytes();
        [
            start_sentinels::HEADER.as_slice(),
            &summed,
            &checksum,
            &end_sentinels::HEADER,
            &self.behind_end,
        ]
        .concat()
    }

    /// The size the header states, in bits: from AC1021 on that of the data and
    /// the texts, before that the section's, which counts in bytes.
    fn size(&self) -> i64 {
        let handles = if self.version < AC1021 { 0 } else { width_of(&self.handles) };
        let behind = if self.version < AC1021 { self.behind_fields.len() } else { 0 };
        (self.bits().len() + behind - handles) as i64
    }

    fn all_fields(&self) -> impl Iterator<Item = &Field> {
        self.data.iter().chain(&self.texts).chain(&self.handles)
    }

    fn field(&self, name: &str) -> &Field {
        self.all_fields()
            .find(|field| field.name == name)
            .unwrap_or_else(|| panic!("{:?} has no {name}", self.version))
    }

    fn has(&self, name: &str) -> bool {
        self.all_fields().any(|field| field.name == name)
    }

    fn set(&mut self, name: &str, bits: Bits) {
        let version = self.version;
        let field = [&mut self.data, &mut self.texts, &mut self.handles]
            .into_iter()
            .flatten()
            .find(|field| field.name == name)
            .unwrap_or_else(|| panic!("{version:?} has no {name}"));
        assert_eq!(width(field.kind, version, &bits), bits.len(), "{name} in its form");
        field.bits = bits;
    }

    /// The bits that the library fills a last byte with: ones behind handles
    /// that stand apart, else zeros.
    fn fill(&self, taken: usize) -> Bits {
        vec![self.version >= AC1021; taken.next_multiple_of(8) - taken]
    }

    fn set_ends(&mut self, behind_fields: Bits, behind_handles: Bits, behind_end: Vec<u8>) {
        self.behind_fields = behind_fields;
        self.behind_handles = Vec::new();
        self.behind_end = behind_end;
        let taken = self.bits().len();
        if self.version < AC1021 {
            let fill = self.fill(taken + self.behind_fields.len());
            self.behind_fields.extend(fill);
        } else {
            self.behind_handles = behind_handles;
            let fill = self.fill(taken + self.behind_handles.len());
            self.behind_handles.extend(fill);
        }
    }

    /// Every place that these tests are about, with what the header has there.
    /// A text counts in the form it is stored in: some drawings end one with a
    /// zero that belongs to its length, and others do not.
    fn unnamed(&self) -> Vec<(String, String)> {
        let value = |field: &Field| match field.kind {
            Text => format!("{} in {}", field.value(), shown(&field.bits)),
            _ => field.value(),
        };
        let mut places: Vec<_> = self
            .all_fields()
            .filter(|field| field.is_unnamed())
            .map(|field| (field.name.clone(), value(field)))
            .collect();
        if self.has("FLAGS") {
            let flags = self.field("FLAGS").number() as i32 & !NAMED_FLAGS;
            places.push(("flags without a name".to_owned(), format!("{flags:#X}")));
        }
        places.extend(self.ends());
        places
    }

    /// What stands behind the last field, the last handle and the end mark.
    fn ends(&self) -> Vec<(String, String)> {
        let mut ends = vec![(BEHIND_FIELDS.to_owned(), shown(&self.behind_fields))];
        if self.version >= AC1021 {
            ends.push((BEHIND_HANDLES.to_owned(), shown(&self.behind_handles)));
        }
        let bytes = format!("{} bytes {:02X?}", self.behind_end.len(), self.behind_end);
        ends.push((BEHIND_END.to_owned(), bytes));
        ends
    }

    /// The same header with the constants the library writes for a new drawing.
    fn with_constants(&self) -> Self {
        let mut header = self.clone();
        for (name, value) in
            [("number_1", 412_148_564_080.0), ("number_2", 1.0), ("number_3", 1.0), ("number_4", 1.0)]
        {
            let one = value > 0.5 && value < 1.5;
            header.set(name, if one { vec![false, true] } else { double(value) });
        }
        for (name, characters) in [("text_1", "m"), ("text_2", ""), ("text_3", ""), ("text_4", "")] {
            header.set(name, text(self.version, characters));
        }
        for (name, bits) in [
            ("long_1", long(24)),
            ("long_2", long(0)),
            ("short", short(0)),
            ("dimsav", vec![false]),
            ("wireframe", vec![false]),
            ("behind_limcheck", vec![false]),
            ("before_useri1_1", long(0)),
            ("before_useri1_2", long(0)),
            ("before_useri1_3", long(0)),
            ("behind_tdupdate_1", long(0)),
            ("behind_tdupdate_2", long(0)),
            ("behind_tdupdate_3", long(0)),
            ("tstackalign", short(1)),
            ("tstacksize", short(70)),
            ("behind_cameradisplay_1", long(0)),
            ("behind_cameradisplay_2", long(0)),
            ("behind_cameradisplay_3", vec![true, false]),
        ] {
            if self.has(name) {
                header.set(name, bits);
            }
        }
        if self.has("FLAGS") {
            header.set("FLAGS", long(self.field("FLAGS").number() as i32 & NAMED_FLAGS));
        }
        let mut behind_fields = Vec::new();
        if self.version >= AC1014 {
            behind_fields.extend((0..4).flat_map(|_| short(-1)));
        }
        if self.version >= AC1018 {
            behind_fields.extend([long(0), long(0), vec![false]].concat());
        }
        let behind_end = if self.version >= AC1018 { vec![0; 8] } else { Vec::new() };
        header.set_ends(behind_fields, Vec::new(), behind_end);
        header
    }

    /// The same header with another value at every place that has no name, none
    /// of them the library's constant. Every bit of the flags without a name is
    /// set, and those that are variables stay.
    fn altered(&self) -> Self {
        let mut header = self.clone();
        // Four characters outside ASCII, each one unit of two bytes.
        let beyond_ascii = "\u{E9}\u{80}\u{81}\u{4E2D}";
        for (name, bits) in [
            ("number_1", double(412_148_564_081.5)),
            ("number_2", double(2.5)),
            ("number_3", vec![true, false]),
            ("number_4", double(-4.25)),
            ("text_1", text(self.version, "inch")),
            ("text_2", text(self.version, if self.version >= AC1021 { beyond_ascii } else { "a" })),
            ("text_3", text(self.version, "bc")),
            ("text_4", text(self.version, "def")),
            ("long_1", long(77)),
            ("long_2", long(70_000)),
            ("short", short(300)),
            ("dimsav", vec![true]),
            ("wireframe", vec![true]),
            ("behind_limcheck", vec![true]),
            ("before_useri1_1", long(1_000_001)),
            ("before_useri1_2", long(-2)),
            ("before_useri1_3", long(33)),
            ("behind_tdupdate_1", long(44)),
            ("behind_tdupdate_2", long(5_000_005)),
            ("behind_tdupdate_3", long(-6)),
            ("tstackalign", short(2)),
            ("tstacksize", short(355)),
            ("behind_cameradisplay_1", long(123_456)),
            ("behind_cameradisplay_2", long(11)),
            ("behind_cameradisplay_3", double(2.75)),
        ] {
            if self.has(name) {
                header.set(name, bits);
            }
        }
        if self.has("FLAGS") {
            header.set("FLAGS", long(self.field("FLAGS").number() as i32 | !NAMED_FLAGS));
        }
        // Four shorts, two longs and a bit, as the library reads them there
        // before AC1021, and eleven bits that belong to nothing.
        let mut behind_fields = [17, -2, 300, 5].map(short).concat();
        behind_fields.extend([long(9), long(100_000), vec![true]].concat());
        behind_fields.extend(bits_of(&[0b1011_0011, 0b1010_0000]).iter().take(11));
        let behind_handles = bits_of(&[0x1B, 0xD8, 0x05, 0xE2, 0x34, 0x71, 0x9C, 0x46, 0xA8]);
        header.set_ends(behind_fields, behind_handles, (1..=11).collect());
        let kept = self.with_constants();
        for ((name, altered), (_, constant)) in header.unnamed().iter().zip(kept.unnamed()) {
            assert_ne!(*altered, constant, "{:?}: {name} is altered", self.version);
        }
        header
    }
}

// ── What a written header is held against ───────────────────────────────────

/// The places at which a written header has another value than it must.
fn differences(
    written: &[(String, String)],
    expected: &[(String, String)],
    context: &str,
) -> Vec<String> {
    let names = |places: &[(String, String)]| {
        places.iter().map(|(name, _)| name.clone()).collect::<Vec<_>>()
    };
    assert_eq!(names(written), names(expected), "{context}: the same places");
    written
        .iter()
        .zip(expected)
        .filter(|(written, expected)| written != expected)
        .map(|((name, written), (_, expected))| {
            format!("{context}: {name}: written {written}, expected {expected}")
        })
        .collect()
}

/// The first byte at which a written part differs, if it does.
fn part_difference(written: &[u8], expected: &[u8], context: &str) -> Option<String> {
    (written != expected).then(|| {
        let shared = written.len().min(expected.len());
        let at = (0..shared).find(|&at| written[at] != expected[at]).unwrap_or(shared);
        let byte = |part: &[u8]| part.get(at).map_or("none".to_owned(), |byte| format!("{byte:02X}"));
        format!(
            "{context}: {} bytes for {}, byte {at}: written {}, expected {}",
            written.len(),
            expected.len(),
            byte(written),
            byte(expected)
        )
    })
}

#[track_caller]
fn assert_none(faults: &[String], cases: usize) {
    assert!(faults.is_empty(), "\n{} faults in {cases} cases:\n{}", faults.len(), faults.join("\n"));
}

/// Reads and writes each of the drawings, and gathers what `check` finds in the
/// source's header, the written one and both parts.
fn for_rewrites<'a>(
    drawings: impl Iterator<Item = &'a Drawing>,
    way: Way,
    count: usize,
    check: impl Fn(&str, &[u8], &[u8]) -> Vec<String>,
) {
    let mut faults = Vec::new();
    let mut cases = 0;
    for drawing in drawings.filter(|drawing| drawing.read_by(way)) {
        let source = drawing.bytes();
        let written = write(&read(&source, way));
        let context = format!("{:?} {} {way:?}", drawing.version, drawing.name());
        faults.extend(check(&context, &source, &written));
        cases += 1;
    }
    assert_eq!(cases, count, "drawings");
    assert_none(&faults, cases);
}

// ── The reader of these tests ───────────────────────────────────────────────

#[test]
fn control_the_list_has_every_drawing_and_its_header_is_read_to_the_last_bit() {
    fn gather(folder: &std::path::Path, paths: &mut Vec<String>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                gather(&path, paths);
            } else if path.extension().is_some_and(|extension| extension == "dwg") {
                let path = path.strip_prefix("tests").unwrap();
                paths.push(path.to_str().unwrap().replace('\\', "/"));
            }
        }
    }
    let mut paths = Vec::new();
    gather("tests".as_ref(), &mut paths);
    // Two drawings have a format without such a header.
    paths.retain(|path| !std::fs::read(format!("tests/{path}")).unwrap().starts_with(b"AC1009"));
    paths.sort();
    let mut listed = DRAWINGS.map(|drawing| drawing.path);
    listed.sort_unstable();
    assert_eq!(paths, listed);

    let mut holding = std::collections::BTreeMap::<String, usize>::new();
    for drawing in &DRAWINGS {
        let file = drawing.bytes();
        let header = Header::of(&file);
        assert_eq!(header.version, drawing.version, "{}", drawing.path);
        assert!(header.part() == header_part(&file), "{}: put together again", drawing.path);
        let constants = header.with_constants().unnamed();
        let found = differences(&header.unnamed(), &constants, "");
        assert_eq!(!found.is_empty(), drawing.unnamed, "{}: {found:#?}", drawing.path);
        for ((name, value), constant) in header.unnamed().into_iter().zip(constants) {
            *holding.entry(name).or_default() += usize::from(value != constant.1);
        }
    }
    // In how many drawings each place has something other than the constant.
    holding.retain(|_, count| *count > 0);
    let holding: Vec<_> = holding.iter().map(|(name, &count)| (name.as_str(), count)).collect();
    println!("{holding:?}");
    for (name, count) in [
        ("long_1", 18),
        ("before_useri1_1", 22),
        ("before_useri1_2", 22),
        ("before_useri1_3", 22),
        ("behind_tdupdate_1", 22),
        ("behind_tdupdate_2", 22),
        ("behind_tdupdate_3", 22),
        ("behind_cameradisplay_2", 18),
        ("behind_cameradisplay_3", 18),
        // A block in twenty; the last fills its last byte with zeros, not ones.
        (BEHIND_HANDLES, 22),
        (BEHIND_END, 24),
    ] {
        assert!(holding.contains(&(name, count)), "{name} in {count} drawings: {holding:?}");
    }
}

// ── Regressions on the drawings as they are ─────────────────────────────────

fn assert_unnamed_fields_are_the_sources(version: DxfVersion, way: Way, count: usize) {
    let drawings = DRAWINGS.iter().filter(|drawing| drawing.version == version && drawing.unnamed);
    for_rewrites(drawings, way, count, |context, source, written| {
        differences(&Header::of(written).unnamed(), &Header::of(source).unnamed(), context)
    });
}

macro_rules! unnamed_fields {
    ($($test:ident: $version:ident, $way:ident, $count:literal;)*) => {$(
        #[test]
        fn $test() {
            assert_unnamed_fields_are_the_sources($version, Way::$way, $count);
        }
    )*};
}

unnamed_fields! {
    ac1012_read_as_stored_keeps_each_field: AC1012, Stored, 1;
    ac1014_read_as_stored_keeps_each_field: AC1014, Stored, 1;
    ac1018_read_as_stored_keeps_each_field: AC1018, Stored, 1;
    ac1021_read_as_stored_keeps_each_field: AC1021, Stored, 6;
    ac1024_read_as_stored_keeps_each_field: AC1024, Stored, 2;
    ac1027_read_as_stored_keeps_each_field: AC1027, Stored, 3;
    ac1032_read_as_stored_keeps_each_field: AC1032, Stored, 12;
    ac1012_read_in_the_ordinary_way_keeps_each_field: AC1012, Ordinary, 1;
    ac1014_read_in_the_ordinary_way_keeps_each_field: AC1014, Ordinary, 1;
    ac1018_read_in_the_ordinary_way_keeps_each_field: AC1018, Ordinary, 2;
    ac1021_read_in_the_ordinary_way_keeps_each_field: AC1021, Ordinary, 6;
    ac1024_read_in_the_ordinary_way_keeps_each_field: AC1024, Ordinary, 2;
    ac1027_read_in_the_ordinary_way_keeps_each_field: AC1027, Ordinary, 3;
    ac1032_read_in_the_ordinary_way_keeps_each_field: AC1032, Ordinary, 12;
}

/// By how much each variable the library knows is wider in the written header,
/// those that take the same width left out. The size a header states from
/// AC1021 on does not count the handles, which stand apart.
fn changes_of_width(source: &Header, written: &Header) -> Vec<(String, i64)> {
    let counted = |header: &Header| {
        let fields = header.data.iter().chain(&header.texts);
        fields.filter(|field| !field.is_unnamed()).cloned().collect::<Vec<_>>()
    };
    let (source, written) = (counted(source), counted(written));
    assert_eq!(source.len(), written.len(), "the same variables");
    source
        .iter()
        .zip(&written)
        .map(|(source, written)| {
            assert_eq!(source.name, written.name);
            (source.name.clone(), written.bits.len() as i64 - source.bits.len() as i64)
        })
        .filter(|&(_, change)| change != 0)
        .collect()
}

fn size_fault(context: &str, source: &[u8], written: &[u8]) -> Vec<String> {
    let (source, written) = (Header::of(source), Header::of(written));
    let changes = changes_of_width(&source, &written);
    let expected = source.size() + changes.iter().map(|(_, change)| change).sum::<i64>();
    let size = written.size();
    (size != expected)
        .then(|| {
            format!(
                "{context}: written {size} bits, expected {expected}, which is the source's {} \
                 with {changes:?}",
                source.size()
            )
        })
        .into_iter()
        .collect()
}

#[test]
fn the_size_in_bits_is_the_sources_but_for_the_variables_widths() {
    let drawings = DRAWINGS.iter().filter(|drawing| drawing.sized);
    for_rewrites(drawings, Way::Stored, 24, size_fault);
}

#[test]
fn control_the_size_of_headers_with_as_many_bits_as_the_constants_stays_so() {
    let drawings = DRAWINGS.iter().filter(|drawing| !drawing.sized);
    for_rewrites(drawings, Way::Stored, 14, size_fault);
}

/// The one drawing from AC1021 on whose own variables take another width: the
/// writer has 0.25 and 4.0 for a width and a height of zero.
#[test]
fn control_the_size_of_subentities_is_more_by_two_numbers_alone() {
    let source = drawing_at(SUBENTITIES).bytes();
    let written = Header::of(&write(&read(&source, Way::Stored)));
    let source = Header::of(&source);
    let two = ["PSOLWIDTH", "PSOLHEIGHT"].map(|name| (name.to_owned(), 66 - 2));
    assert_eq!(changes_of_width(&source, &written), two);
    assert_eq!(source.size(), 4312, "the source's size in bits");
    assert_eq!(written.size(), 4440, "the written size in bits, 4312 and 2 times 64");
}

fn whole_part_fault(context: &str, source: &[u8], written: &[u8]) -> Vec<String> {
    part_difference(&header_part(written), &header_part(source), context).into_iter().collect()
}

#[test]
fn read_as_stored_24_drawings_get_their_whole_header_back() {
    let drawings =
        DRAWINGS.iter().filter(|drawing| matches!(drawing.whole, BothWays | StoredOnly));
    for_rewrites(drawings, Way::Stored, 24, whole_part_fault);
}

#[test]
fn read_in_the_ordinary_way_16_drawings_get_their_whole_header_back() {
    let drawings = DRAWINGS.iter().filter(|drawing| drawing.whole == BothWays);
    for_rewrites(drawings, Way::Ordinary, 16, whole_part_fault);
}

/// Nothing is added where the source has nothing, and a block is there where
/// the source has one.
fn assert_the_ends_are_the_sources(way: Way, count: usize) {
    let drawings = DRAWINGS.iter().filter(|drawing| drawing.unnamed);
    for_rewrites(drawings, way, count, |context, source, written| {
        differences(&Header::of(written).ends(), &Header::of(source).ends(), context)
    });
}

#[test]
fn read_as_stored_what_stands_behind_fields_handles_and_end_mark_is_the_sources() {
    assert_the_ends_are_the_sources(Way::Stored, 26);
}

#[test]
fn read_in_the_ordinary_way_what_stands_behind_fields_handles_and_end_mark_is_the_sources() {
    assert_the_ends_are_the_sources(Way::Ordinary, 27);
}

// ── Copies altered at every place ───────────────────────────────────────────

/// A drawing of the format whose header is altered. Of those for AC1018 none
/// gets its whole header back.
fn base(version: DxfVersion) -> &'static Drawing {
    let path = match version {
        AC1012 => R13,
        AC1014 => R14,
        AC1015 => NOT_HELD,
        AC1018 => COLUMNS_2004,
        AC1021 => COLUMNS_2007,
        AC1024 => INLINE_GROUP,
        AC1027 => DIMASSOC,
        AC1032 => POINT,
        _ => panic!("{version:?} has no such header"),
    };
    let drawing = drawing_at(path);
    assert_eq!(drawing.version, version);
    drawing
}

/// The drawing with every unnamed place altered, and its header.
fn with_altered_header(file: &[u8]) -> (Vec<u8>, Header) {
    let header = Header::of(file).altered();
    let file = with_header_part(file, &header.part());
    assert!(Header::of(&file) == header, "{:?}: the altered header is read back", header.version);
    (file, header)
}

fn altered(version: DxfVersion) -> (Vec<u8>, Header) {
    with_altered_header(&base(version).bytes())
}

fn gets_whole_back(version: DxfVersion, way: Way) -> bool {
    match base(version).whole {
        Always | BothWays => true,
        StoredOnly => way == Way::Stored,
        Never => false,
    }
}

/// Holds a written file against the header it must have: at each unnamed place,
/// and byte for byte where the library writes the rest as the file has it.
fn faults_against(written: &[u8], expected: &Header, way: Way, context: &str) -> Vec<String> {
    let mut faults =
        differences(&Header::of(written).unnamed(), &expected.unnamed(), context);
    if faults.is_empty() && gets_whole_back(expected.version, way) {
        faults.extend(part_difference(&header_part(written), &expected.part(), context));
    }
    faults
}

fn assert_altered_values_come_back(version: DxfVersion) {
    let (file, header) = altered(version);
    let faults = WAYS.map(|way| {
        let context = format!("{version:?} {way:?}");
        faults_against(&write(&read(&file, way)), &header, way, &context)
    });
    assert_none(&faults.concat(), WAYS.len());
}

macro_rules! altered_values {
    ($($test:ident: $version:ident;)*) => {$(
        #[test]
        fn $test() {
            assert_altered_values_come_back($version);
        }
    )*};
}

altered_values! {
    ac1012_altered_values_come_back: AC1012;
    ac1014_altered_values_come_back: AC1014;
    ac1015_altered_values_come_back: AC1015;
    ac1018_altered_values_come_back: AC1018;
    ac1021_altered_values_come_back: AC1021;
    ac1024_altered_values_come_back: AC1024;
    ac1027_altered_values_come_back: AC1027;
    ac1032_altered_values_come_back: AC1032;
}

/// Changes a variable that then takes more bits, in the drawing as read and in
/// the header it must be written with. What stands behind it moves.
fn assert_the_rest_moves(name: &str, change: impl Fn(&mut CadDocument), bits: impl Fn(DxfVersion) -> Bits) {
    let mut faults = Vec::new();
    for version in FORMATS {
        let (file, mut header) = altered(version);
        let wider = bits(version);
        assert!(wider.len() > header.field(name).bits.len(), "{version:?}: {name} takes more bits");
        header.set(name, wider.clone());
        for way in WAYS {
            let mut document = read(&file, way);
            change(&mut document);
            let written = write(&document);
            let context = format!("{version:?} {way:?}, {name} changed");
            assert_eq!(Header::of(&written).field(name).bits, wider, "{context}");
            faults.extend(faults_against(&written, &header, way, &context));
        }
    }
    assert_none(&faults, 2 * FORMATS.len());
}

#[test]
fn a_changed_number_that_takes_more_bits_moves_the_rest_unchanged() {
    assert_the_rest_moves("USERR1", |document| document.header.user_real1 = 2.5, |_| double(2.5));
}

#[test]
fn a_changed_short_that_takes_more_bits_moves_the_rest_unchanged() {
    assert_the_rest_moves("USERI1", |document| document.header.user_int1 = 1234, |_| short(1234));
}

/// The texts stand between the data and the handles from AC1021 on. Of the
/// drawings before that the one of AC1018 closes its texts with a zero, and so
/// the changed one.
#[test]
fn a_changed_text_that_takes_more_bits_moves_the_rest_unchanged() {
    const MENU: &str = "a menu with a name";
    let change = |document: &mut CadDocument| document.header.menu_name = MENU.to_owned();
    assert_the_rest_moves("MENU", change, |version| {
        if version == AC1018 { text(version, &format!("{MENU}\0")) } else { text(version, MENU) }
    });
}

/// The flags are one number that holds variables of the library beside bits
/// without a name: a change of a variable turns its own bit and no other.
#[test]
fn a_changed_flag_turns_its_own_bit_and_leaves_the_unnamed_ones() {
    // The first two bits say that a variable is off.
    const LINEWEIGHT_DISPLAY_OFF: i32 = 0x200;
    const XEDIT_OFF: i32 = 0x400;
    const EXTENDED_NAMES: i32 = 0x800;
    const OLE_STARTUP: i32 = 0x4000;
    // Two are set in the source, so that they are cleared, and two are not.
    const SET: i32 = LINEWEIGHT_DISPLAY_OFF | EXTENDED_NAMES;
    const CLEAR: i32 = XEDIT_OFF | OLE_STARTUP;

    let formats = FORMATS.into_iter().filter(|&version| version >= AC1015);
    let mut faults = Vec::new();
    let mut cases = 0;
    for version in formats {
        let (file, mut header) = altered(version);
        let flags = header.field("FLAGS").number() as i32 & !CLEAR | SET;
        header.set("FLAGS", long(flags));
        let file = with_header_part(&file, &header.part());
        let expected = flags ^ (SET | CLEAR);
        assert_eq!(flags & !expected & NAMED_FLAGS, SET, "bits that go from 1 to 0");
        assert_eq!(expected & !flags & NAMED_FLAGS, CLEAR, "bits that go from 0 to 1");
        header.set("FLAGS", long(expected));
        for way in WAYS {
            let mut document = read(&file, way);
            let variables = &mut document.header;
            for variable in [
                &mut variables.lineweight_display,
                &mut variables.xedit,
                &mut variables.extended_names,
                &mut variables.ole_startup,
            ] {
                *variable = !*variable;
            }
            let written = write(&document);
            let context = format!("{version:?} {way:?}, four flags changed");
            let found = Header::of(&written).field("FLAGS").number() as i32;
            if found != expected {
                faults.push(format!(
                    "{context}: FLAGS: written {found:#X}, expected {expected:#X}, read {flags:#X}"
                ));
            }
            faults.extend(faults_against(&written, &header, way, &context));
            cases += 1;
        }
    }
    assert_none(&faults, cases);
}

#[test]
fn a_clone_keeps_each_field_by_itself() {
    let mut faults = Vec::new();
    for version in FORMATS {
        let (file, header) = altered(version);
        for way in WAYS {
            let mut document = read(&file, way);
            let clone = document.clone();
            document.header.user_int1 = 1234;
            assert_eq!(Header::of(&write(&document)).field("USERI1").number(), 1234);
            drop(document);
            let context = format!("{version:?} {way:?}, a clone");
            faults.extend(faults_against(&write(&clone), &header, way, &context));
        }
    }
    assert_none(&faults, 2 * FORMATS.len());
}

// ── Extents that say that there are none ────────────────────────────────────

/// The lower corner and the upper one, each x, y and z.
type Corners = [[f64; 3]; 2];
/// Five ways to say that there are no extents. The first two have numbers too
/// large to be meant, in both corners or in the lower one alone, above an upper
/// one of 1e-20. The third has a lower corner above the upper one, by its z
/// alone, and no such number. The fourth has one such number, and each lower
/// number below its upper one. The last has a number that is none, which is not
/// equal to itself.
const NONE: [Corners; 5] = [
    [[1e20; 3], [-1e20; 3]],
    [[1e20; 3], [f64::from_bits(0x3BC7_9CA1_0C92_4223); 3]],
    [[-2.0, -3.0, 7.5], [9.0, 8.0, -4.5]],
    [[-2.0, -3.0, -4.5], [9.0, 8.0, 1e20]],
    [[f64::NAN, -6.0, -7.0], [50.0, 60.0, 70.0]],
];
const REAL: Corners = [[-5.0, -6.0, -7.0], [50.0, 60.0, 70.0]];
/// The corners of the one line that a drawing made here has.
const LINE: Corners = [[2.0, 3.0, 0.0], [5.0, 7.0, 0.0]];
const EXTENTS: [&str; 2] = ["EXTMIN", "EXTMAX"];
const PAPER_EXTENTS: [&str; 2] = ["PEXTMIN", "PEXTMAX"];

fn with_extents() -> impl Iterator<Item = DxfVersion> {
    FORMATS.into_iter().filter(|&version| version >= AC1015)
}

fn line(corners: Corners) -> EntityType {
    let [from, to] = points(corners);
    EntityType::Line(Line::from_points(from, to))
}

fn points(corners: Corners) -> [Vector3; 2] {
    corners.map(|[x, y, z]| Vector3::new(x, y, z))
}

fn add_a_line(document: &mut CadDocument) {
    document.add_entity(line([[10.0; 3], [30.0; 3]])).expect("add a line");
}

fn with_a_line(version: DxfVersion) -> CadDocument {
    let mut document = CadDocument::with_version(version);
    document.add_entity(line(LINE)).expect("add a line");
    document
}

/// Each number of two corners by its name, in the bits it is stored in.
fn stored_corners(names: [&str; 2], corners: Corners) -> Vec<(String, f64, Bits)> {
    let mut stored = Vec::new();
    for (name, corner) in names.into_iter().zip(corners) {
        for (axis, value) in ["x", "y", "z"].into_iter().zip(corner) {
            let bits = if value.to_bits() == 0 { vec![true, false] } else { double(value) };
            stored.push((format!("{name}.{axis}"), value, bits));
        }
    }
    stored
}

/// The drawing with these corners in its header.
fn with_corners(file: &[u8], names: [&str; 2], corners: Corners) -> Vec<u8> {
    let mut header = Header::of(file);
    for (name, _, bits) in stored_corners(names, corners) {
        header.set(&name, bits);
    }
    with_header_part(file, &header.part())
}

/// A drawing with a line, whose header states these corners.
fn stating(version: DxfVersion, names: [&str; 2], corners: Corners) -> Vec<u8> {
    with_corners(&write(&with_a_line(version)), names, corners)
}

fn corner_faults(file: &[u8], names: [&str; 2], corners: Corners, context: &str) -> Vec<String> {
    let header = Header::of(file);
    stored_corners(names, corners)
        .into_iter()
        .filter(|(name, _, bits)| header.field(name).bits != *bits)
        .map(|(name, value, _)| {
            format!("{context}: {name}: written {}, expected {value:?}", header.field(&name).value())
        })
        .collect()
}

/// Reads a drawing that states such corners, in each format from AC1015 on and
/// in both ways, changes the document, and holds the corners it is written with.
fn assert_corners(
    names: [&str; 2],
    stated: &[Corners],
    change: impl Fn(&mut CadDocument, Corners),
    expected: impl Fn(Corners) -> Corners,
) {
    let mut faults = Vec::new();
    let mut cases = 0;
    for version in with_extents() {
        for &corners in stated {
            let file = stating(version, names, corners);
            for way in WAYS {
                let mut document = read(&file, way);
                change(&mut document, corners);
                let context = format!("{version:?} {way:?}, {corners:?} stated");
                faults.extend(corner_faults(&write(&document), names, expected(corners), &context));
                cases += 1;
            }
        }
    }
    assert_eq!(cases, 6 * 2 * stated.len());
    assert_none(&faults, cases);
}

#[test]
fn anonymous_names_that_states_no_extents_states_none_when_written() {
    let source = drawing_at(ANONYMOUS).bytes();
    assert_none(&corner_faults(&source, EXTENTS, NONE[0], "the drawing itself"), 1);
    let faults = WAYS
        .map(|way| corner_faults(&write(&read(&source, way)), EXTENTS, NONE[0], &format!("{way:?}")));
    assert_none(&faults.concat(), WAYS.len());
}

#[test]
fn extents_that_say_none_in_any_form_come_back_bit_for_bit() {
    assert_corners(EXTENTS, &NONE, |_, _| {}, |stated| stated);
}

#[test]
fn extents_that_say_none_in_another_form_in_each_space_come_back_bit_for_bit() {
    let [paper, model, ..] = NONE;
    let mut faults = Vec::new();
    for version in with_extents() {
        let file = with_corners(&stating(version, EXTENTS, model), PAPER_EXTENTS, paper);
        for way in WAYS {
            let written = write(&read(&file, way));
            let context = format!("{version:?} {way:?}");
            faults.extend(corner_faults(&written, EXTENTS, model, &context));
            faults.extend(corner_faults(&written, PAPER_EXTENTS, paper, &context));
        }
    }
    assert_none(&faults, 6 * 2);
}

/// The caller sets no corners, so the drawing states what it stated.
#[test]
fn extents_that_say_none_stay_after_an_entity_was_added() {
    assert_corners(EXTENTS, &NONE, |document, _| add_a_line(document), |stated| stated);
}

/// The caller sets the very values that were read, which leaves them as read.
#[test]
fn extents_that_say_none_stay_where_the_same_are_set_again() {
    let set_again = |document: &mut CadDocument, stated| set_extents(document, EXTENTS, stated);
    assert_corners(EXTENTS, &NONE, set_again, |stated| stated);
}

#[test]
fn control_paper_space_extents_that_say_none_come_back_bit_for_bit() {
    assert_corners(PAPER_EXTENTS, &NONE, |_, _| {}, |stated| stated);
}

#[test]
fn control_real_extents_are_written_as_they_were_read() {
    assert_corners(EXTENTS, &[REAL], |_, _| {}, |stated| stated);
    assert_corners(PAPER_EXTENTS, &[REAL], |_, _| {}, |stated| stated);
}

fn set_extents(document: &mut CadDocument, names: [&str; 2], corners: Corners) {
    let header = &mut document.header;
    let extents = if names == EXTENTS {
        [&mut header.model_space_extents_min, &mut header.model_space_extents_max]
    } else {
        [&mut header.paper_space_extents_min, &mut header.paper_space_extents_max]
    };
    for (extent, corner) in extents.into_iter().zip(points(corners)) {
        *extent = corner;
    }
}

/// They are other corners than those of the lines the drawing has.
#[test]
fn control_extents_that_a_caller_sets_are_written() {
    for names in [EXTENTS, PAPER_EXTENTS] {
        let set = |document: &mut CadDocument| set_extents(document, names, REAL);
        assert_corners(names, &NONE, |document, _| set(document), |_| REAL);
        let set_before = |document: &mut CadDocument, _| {
            set(document);
            add_a_line(document);
        };
        assert_corners(names, &NONE, set_before, |_| REAL);
        let set_after = |document: &mut CadDocument, _| {
            add_a_line(document);
            set(document);
        };
        assert_corners(names, &NONE, set_after, |_| REAL);
    }
}

/// Corners that say none are written only where they are those that were read.
/// The two forms of the second case differ in the upper corner alone, and those
/// of the third in the sign of a zero, which no comparison of numbers tells.
#[test]
fn control_extents_that_a_caller_sets_to_another_none_are_worked_out() {
    let zero = |zero| [[zero, -3.0, 7.5], [9.0, 8.0, -4.5]];
    for (stated, set) in [(REAL, NONE[0]), (NONE[0], NONE[1]), (zero(0.0), zero(-0.0))] {
        let set_other = |document: &mut CadDocument, _| set_extents(document, EXTENTS, set);
        assert_corners(EXTENTS, &[stated], set_other, |_| LINE);
    }
}

/// What a document is serialized with does not say what was read.
#[cfg(feature = "serde")]
#[test]
fn control_a_drawing_taken_through_json_has_extents_worked_out() {
    let through_json = |document: &mut CadDocument, _| {
        let json = serde_json::to_vec(document).expect("serialize a drawing");
        *document = serde_json::from_slice(&json).expect("deserialize a drawing");
    };
    // JSON has no form for the number that is none.
    assert_corners(EXTENTS, &NONE[..4], through_json, |_| LINE);
}

/// The writer works the corners out, for a new drawing as for one that was read
/// in another format.
#[test]
fn control_a_new_drawing_and_a_save_in_another_format_have_extents_worked_out() {
    let mut faults = Vec::new();
    let mut cases = 0;
    for version in FORMATS {
        let context = format!("a new drawing in {version:?}");
        faults.extend(corner_faults(&write(&with_a_line(version)), EXTENTS, LINE, &context));
        cases += 1;
    }
    for source in with_extents() {
        for corners in NONE {
            let file = stating(source, EXTENTS, corners);
            for way in WAYS {
                let mut document = read(&file, way);
                for target in FORMATS.into_iter().filter(|&target| target != source) {
                    document.version = target;
                    let context = format!("{source:?} {way:?} {corners:?} written as {target:?}");
                    faults.extend(corner_faults(&write(&document), EXTENTS, LINE, &context));
                    cases += 1;
                }
            }
        }
    }
    assert_none(&faults, cases);
}

/// A DXF has the corners the document holds, whether it was read or made.
#[test]
fn control_a_dxf_has_the_extents_of_the_document() {
    let extents = |document: &CadDocument| {
        let dxf = DxfWriter::new(document).write_to_vec().expect("write a DXF drawing");
        let dxf = String::from_utf8(dxf).expect("a DXF in text");
        let lines: Vec<_> = dxf.lines().map(|line| line.trim().to_owned()).collect();
        EXTENTS.map(|name| {
            let at = lines.iter().position(|line| *line == format!("${name}")).expect("extents");
            lines[at..at + 7].to_vec()
        })
    };
    for version in with_extents() {
        for &corners in &NONE[..2] {
            let mut made = with_a_line(version);
            set_extents(&mut made, EXTENTS, corners);
            let made = extents(&made);
            assert_eq!(made[0][2].parse(), Ok(1e20), "the lower corner says that there are none");
            for way in WAYS {
                let document = read(&stating(version, EXTENTS, corners), way);
                assert_eq!(extents(&document), made, "{version:?} {way:?} {corners:?}");
            }
        }
    }
}

// ── Controls ────────────────────────────────────────────────────────────────

fn assert_constants(file: &[u8], context: &str) -> Vec<String> {
    let header = Header::of(file);
    differences(&header.unnamed(), &header.with_constants().unnamed(), context)
}

#[test]
fn control_a_new_drawing_has_the_constants() {
    let faults = FORMATS.map(|version| {
        let file = write(&CadDocument::with_version(version));
        assert_eq!(Container::open(&file).version, version);
        assert_constants(&file, &format!("a new drawing in {version:?}"))
    });
    assert_none(&faults.concat(), FORMATS.len());
}

/// What a file states at these places belongs to its format. The drawings are
/// the library's own, since every format can take those.
#[test]
fn control_a_save_in_another_format_has_the_constants() {
    let mut faults = Vec::new();
    for source in FORMATS {
        let (file, _) = with_altered_header(&write(&CadDocument::with_version(source)));
        for way in WAYS {
            let mut document = read(&file, way);
            for target in FORMATS.into_iter().filter(|&target| target != source) {
                document.version = target;
                let written = write(&document);
                assert_eq!(Container::open(&written).version, target);
                let context = format!("{source:?} {way:?} written as {target:?}");
                faults.extend(assert_constants(&written, &context));
            }
        }
    }
    assert_none(&faults, 2 * 8 * 7);
}

/// The unnamed places are not among what a document is serialized with.
#[cfg(feature = "serde")]
#[test]
fn control_a_drawing_taken_through_json_has_the_constants() {
    let mut faults = Vec::new();
    for version in FORMATS {
        let (file, _) = with_altered_header(&write(&CadDocument::with_version(version)));
        for way in WAYS {
            let json = serde_json::to_vec(&read(&file, way)).expect("serialize a drawing");
            let document: CadDocument =
                serde_json::from_slice(&json).expect("deserialize a drawing");
            assert_eq!(document.version, version);
            let context = format!("{version:?} {way:?}, taken through JSON");
            faults.extend(assert_constants(&write(&document), &context));
        }
    }
    assert_none(&faults, 2 * FORMATS.len());
}

#[test]
fn control_five_drawings_read_as_stored_have_their_whole_header_back_today() {
    let drawings = DRAWINGS.iter().filter(|drawing| drawing.whole == Always);
    for_rewrites(drawings, Way::Stored, 5, whole_part_fault);
}

#[test]
fn control_five_drawings_read_in_the_ordinary_way_have_their_whole_header_back_today() {
    let drawings = DRAWINGS.iter().filter(|drawing| drawing.whole == Always);
    for_rewrites(drawings, Way::Ordinary, 5, whole_part_fault);
}

#[test]
fn control_drawings_that_hold_the_constants_keep_them() {
    for way in WAYS {
        let drawings = DRAWINGS.iter().filter(|drawing| !drawing.unnamed);
        for_rewrites(drawings, way, 12, |context, source, written| {
            differences(&Header::of(written).unnamed(), &Header::of(source).unnamed(), context)
        });
    }
}

/// A known limit. A handle that is carried without its meaning could name an
/// object that was erased since.
#[test]
fn control_known_limit_four_handles_are_written_null() {
    let mut faults = Vec::new();
    let mut held = 0;
    let check = |file: &[u8], way, context: &str, faults: &mut Vec<String>| {
        let written = Header::of(&write(&read(file, way)));
        for name in NULL_HANDLES.into_iter().filter(|name| written.has(name)) {
            let handle = written.field(name).number();
            if handle != 0 {
                faults.push(format!("{context}: {name}: written {handle:X}, expected null"));
            }
        }
    };
    for way in WAYS {
        for drawing in DRAWINGS.iter().filter(|drawing| drawing.read_by(way)) {
            let context = format!("{} {way:?}", drawing.name());
            check(&drawing.bytes(), way, &context, &mut faults);
        }
        for version in FORMATS {
            let file = base(version).bytes();
            let mut header = Header::of(&file);
            // Each names the layer 0, an object that is there.
            let layer = header.field("CLAYER").bits.clone();
            assert_ne!(header.field("CLAYER").number(), 0);
            for name in NULL_HANDLES.into_iter().filter(|name| Header::of(&file).has(name)) {
                assert_eq!(header.field(name).number(), 0, "{name} of the drawing itself");
                header.set(name, layer.clone());
                held += 1;
            }
            let file = with_header_part(&file, &header.part());
            check(&file, way, &format!("{version:?} {way:?}, altered"), &mut faults);
        }
    }
    // Two from AC1015 on, one more from AC1021 on and one from AC1027 on.
    assert_eq!(held, 2 * (6 * 2 + 4 + 2), "altered handles");
    assert_none(&faults, 2 * 8 + 38 + 39);
}

/// Makes the checksum wrong of the page that holds the header. All its bytes
/// are there.
fn with_a_wrong_checksum(mut file: Vec<u8>) -> Vec<u8> {
    let header = Header::of(&file);
    let container = Container::open(&file);
    let section = DwgReader::<Cursor<&[u8]>>::find_section(&container.info, HEADER).unwrap();
    assert_eq!(section.encrypted, 0, "a page that is encrypted is not checked");
    assert_eq!(section.pages.len(), 1);
    let (page, _) = container.info.page_records[&(section.pages[0].page_number as i32)];
    // The checksum of the page's own head stands in it from byte 24 on.
    file[page as usize + 24] ^= 1;
    assert!(Header::of(&file) == header, "the header itself is unharmed");
    file
}

/// Nothing says which byte of such a page is wrong, so they are no ground for a
/// value whose meaning is not known. The drawing closes its texts with a zero,
/// and so is the one constant that is a text with letters: AutoCAD stores the
/// same letter so in this drawing.
#[test]
fn control_a_header_in_a_page_with_a_wrong_checksum_gives_the_constants() {
    let file = with_a_wrong_checksum(altered(AC1018).0);
    let document = read(&file, Way::Ordinary);
    let sound = read(&altered(AC1018).0, Way::Ordinary);
    assert_eq!(document.header, sound.header, "the variables are read");
    let written = Header::of(&write(&document));
    let mut constants = written.with_constants();
    constants.set("text_1", text(AC1018, "m\0"));
    let faults = differences(&written.unnamed(), &constants.unnamed(), "a page with a wrong checksum");
    assert_none(&faults, 1);

    let refusal = try_read(&file, Way::Stored).expect_err("read as stored").to_string();
    assert!(refusal.contains("cannot be read as it is stored"), "{refusal}");
    assert!(refusal.contains(HEADER), "the refusal names the part: {refusal}");
}

#[test]
fn control_a_header_in_a_page_with_a_wrong_checksum_has_extents_worked_out() {
    let faults = NONE.map(|corners| {
        let file = with_a_wrong_checksum(stating(AC1018, EXTENTS, corners));
        let context = format!("a page with a wrong checksum, {corners:?} stated");
        corner_faults(&write(&read(&file, Way::Ordinary)), EXTENTS, LINE, &context)
    });
    assert_none(&faults.concat(), NONE.len());
}

/// The variables that a rewrite changes today, by the drawing. It is the
/// writer's work: it writes a character that a code page
/// has in place of its escape, names the objects that are there, and holds
/// numbers within their range.
fn changed_today(drawing: &Drawing, way: Way) -> Vec<&'static str> {
    let mut names = match drawing.name() {
        name if name.contains("_held_") && drawing.path != NOT_HELD => vec!["DIMPOST"],
        "subentities-AC1015.dwg" => vec!["PLOTSETTINGS"],
        "subentities-AC1032.dwg" => vec![
            "3DDWFPREC",
            "PSOLWIDTH",
            "PSOLHEIGHT",
            "TILEMODELIGHTSYNCH",
            "PLOTSETTINGS",
            "VISUALSTYLES",
        ],
        _ => Vec::new(),
    };
    let next_handle_moves = drawing.whole == StoredOnly
        || drawing.path == COLUMNS_2004
        || drawing.name() == "subentities-AC1015.dwg";
    if way == Way::Ordinary && next_handle_moves {
        names.push("HANDSEED");
    }
    names
}

#[test]
fn control_the_variables_the_library_knows_are_read_and_written_as_before() {
    // From AC1018 on a color has its value in a long of its own, in which the
    // number 0 is one form of "by block". The short before it is not read.
    let named = |header: &Header| {
        let value = |field: &Field| match field.name.as_str() {
            "FLAGS" => (field.number() & i64::from(NAMED_FLAGS)).to_string(),
            name if name.ends_with(".color") && field.number() as u32 == 0xC300_0000 => {
                i64::from(0xC100_0000_u32 as i32).to_string()
            }
            _ => field.value(),
        };
        header
            .all_fields()
            .filter(|field| !field.is_unnamed() && !header.has(&format!("{}.color", field.name)))
            .map(|field| (field.name.clone(), value(field)))
            .collect::<Vec<_>>()
    };
    let mut faults = Vec::new();
    for way in WAYS {
        for drawing in DRAWINGS.iter().filter(|drawing| drawing.read_by(way)) {
            let source = drawing.bytes();
            let document = read(&source, way);
            let context = format!("{} {way:?}", drawing.path);
            let [mut source, mut written] = [&source, &write(&document)].map(|file| named(&Header::of(file)));
            if drawing.path == ANONYMOUS {
                // It has no extents. Tests of their own hold what is written.
                for fields in [&mut source, &mut written] {
                    fields.retain(|(name, _)| !name.starts_with("EXTM"));
                }
            }
            let mut changed: Vec<_> = source
                .iter()
                .zip(&written)
                .filter(|(source, written)| source != written)
                .map(|((name, _), _)| name.as_str())
                .collect();
            let mut expected = changed_today(drawing, way);
            changed.sort_unstable();
            expected.sort_unstable();
            if changed != expected {
                faults.push(format!("{context}: {changed:?} changed, expected {expected:?}"));
                faults.extend(differences(&written, &source, &context));
            }
        }
    }
    assert_none(&faults, 38 + 39);
}

/// The reader's half by itself, where the writer hides it: for extents that say
/// that there are none, the writer works others out, whatever was read.
#[test]
fn control_the_extents_of_the_document_are_those_the_drawing_states() {
    let mut faults = Vec::new();
    for way in WAYS {
        for drawing in DRAWINGS.iter().filter(|drawing| drawing.read_by(way)) {
            let source = drawing.bytes();
            let variables = read(&source, way).header;
            let source = Header::of(&source);
            for (name, read) in [
                ("EXTMIN", variables.model_space_extents_min),
                ("EXTMAX", variables.model_space_extents_max),
                ("PEXTMIN", variables.paper_space_extents_min),
                ("PEXTMAX", variables.paper_space_extents_max),
            ] {
                let stated = ["x", "y", "z"].map(|axis| source.field(&format!("{name}.{axis}")).value());
                let read = [read.x, read.y, read.z].map(|value| format!("{value:?}"));
                if drawing.path == ANONYMOUS && !name.starts_with('P') {
                    let none = if name == "EXTMIN" { "1e20" } else { "-1e20" };
                    assert_eq!(stated, [none; 3], "{name} of the drawing says that there are none");
                }
                if read != stated {
                    faults.push(format!(
                        "{} {way:?}: {name}: read {read:?}, the drawing states {stated:?}",
                        drawing.path
                    ));
                }
            }
        }
    }
    assert_none(&faults, 38 + 39);
}

/// What stands at the unnamed places changes nothing in what the library reads
/// for its own variables.
#[test]
fn control_the_variables_of_an_altered_header_are_those_of_the_drawing() {
    for version in FORMATS {
        let (file, _) = altered(version);
        let own = Container::open(&base(version).bytes()).variables();
        assert_eq!(Container::open(&file).variables(), own, "{version:?}");
    }
}

/// Before AC1021 a text is a length and that many bytes, and some programs count
/// a zero behind the last letter. AutoCAD closes every text of a drawing so, and
/// other programs none. The texts that have a name come back as they were.
mod closing_zeros {
    use super::*;
    use super::stored_records::closed;
    use acadrust::BlockRecord;

    const CLOSED_FORMATS: [DxfVersion; 4] = [AC1012, AC1014, AC1015, AC1018];
    const LATER: [DxfVersion; 4] = [AC1021, AC1024, AC1027, AC1032];

    /// The texts with a name that a format has, each with letters of its own.
    /// The three names of blocks are those of blocks of the drawing.
    fn names(version: DxfVersion) -> &'static [(&'static str, &'static str)] {
        static OLDEST: [(&str, &str); 6] = [
            ("MENU", "acad"), ("DIMPOST", "<> cm"), ("DIMAPOST", "[] in"),
            ("DIMBLK", "Arrow"), ("DIMBLK1", "Arrow1"), ("DIMBLK2", "Arrow2"),
        ];
        static FROM_AC1015: [(&str, &str); 8] = [
            ("MENU", "acad"), ("DIMPOST", "<> cm"), ("DIMAPOST", "[] in"),
            ("HYPERLINKBASE", "sheets/"), ("STYLESHEET", "office.ctb"),
            ("FINGERPRINTGUID", "{01234567-89AB-CDEF-0123-456789ABCDEF}"),
            ("VERSIONGUID", "{FEDCBA98-7654-3210-FEDC-BA9876543210}"),
            ("PROJECTNAME", "Harbour"),
        ];
        match version {
            AC1012 | AC1014 => &OLDEST,
            AC1015 => &FROM_AC1015[..7],
            AC1018 => &FROM_AC1015,
            _ => panic!("{version:?} stores its texts otherwise"),
        }
    }

    fn stored(version: DxfVersion, letters: &str, is_closed: bool) -> Bits {
        let zero = if is_closed && !letters.is_empty() { "\0" } else { "" };
        text(version, &format!("{letters}{zero}"))
    }

    fn new_drawing(version: DxfVersion) -> CadDocument {
        let mut document = CadDocument::with_version(version);
        document.header.menu_name = "acad".into();
        for name in ["Arrow", "Arrow1", "Arrow2"] {
            let mut block = BlockRecord::new(name);
            block.handle = document.allocate_handle();
            block.block_entity_handle = document.allocate_handle();
            block.block_end_handle = document.allocate_handle();
            document.block_records.add(block).unwrap();
        }
        document
    }

    /// A drawing all of whose texts are closed, or none, with these letters in
    /// the texts of its header that have a name.
    fn with_texts(version: DxfVersion, is_closed: bool, letters: impl Fn(&'static str) -> &'static str) -> Vec<u8> {
        let mut file = write(&new_drawing(version));
        if is_closed {
            file = closed(&file);
        }
        let mut header = Header::of(&file);
        let own = header.all_fields().filter(|field| field.kind == Text && !field.is_unnamed()).count();
        assert_eq!(own, names(version).len(), "{version:?}: every text with a name");
        for (name, usual) in names(version) {
            header.set(name, stored(version, letters(usual), is_closed));
        }
        let file = with_header_part(&file, &header.part());
        assert!(Header::of(&file) == header);
        file
    }

    fn filled(version: DxfVersion, is_closed: bool) -> Vec<u8> { with_texts(version, is_closed, |usual| usual) }

    /// Text by text, what the source has in bits and the written file has not.
    fn changed(what: &str, source: &[u8], written: &[u8]) -> Vec<String> {
        let [source, written] = [source, written].map(Header::of);
        let texts = source.all_fields().filter(|field| field.kind == Text);
        texts
            .filter(|field| written.field(&field.name).bits != field.bits)
            .map(|field| format!("{what}: {}: {} became {}", field.name, shown(&field.bits), shown(&written.field(&field.name).bits)))
            .collect()
    }

    fn check_filled(version: DxfVersion, is_closed: bool) {
        let source = filled(version, is_closed);
        let faults = WAYS.map(|way| changed(&format!("{way:?}"), &source, &write(&read(&source, way))));
        assert_none(&faults.concat(), WAYS.len());
    }

    #[test]
    fn the_six_texts_of_an_ac1012_header_keep_their_closing_zero() { check_filled(AC1012, true); }

    #[test]
    fn the_six_texts_of_an_ac1014_header_keep_their_closing_zero() { check_filled(AC1014, true); }

    #[test]
    fn the_seven_texts_of_an_ac1015_header_keep_their_closing_zero() { check_filled(AC1015, true); }

    #[test]
    fn the_eight_texts_of_an_ac1018_header_keep_their_closing_zero() { check_filled(AC1018, true); }

    /// The drawing that AutoCAD saved. The ordinary way of reading gives it
    /// another next free handle, and its texts are held alone.
    #[test]
    fn the_header_of_a_drawing_of_autocads_is_written_with_its_closing_zeros() {
        let source = drawing_at(COLUMNS_2004).bytes();
        let zeros = |header: &Header| {
            let texts = header.all_fields().filter(|field| field.kind == Text);
            texts.filter(|field| field.bits.len() > 8 && field.bits.ends_with(&[false; 8])).count()
        };
        assert_eq!(zeros(&Header::of(&source)), 2, "VERSIONGUID and a text without a name");
        let mut faults = Vec::new();
        for way in WAYS {
            let written = write(&read(&source, way));
            let what = format!("{way:?}");
            faults.extend(changed(&what, &source, &written));
            if way == Way::Stored {
                faults.extend(part_difference(&header_part(&written), &header_part(&source), &what));
            }
        }
        assert_none(&faults, WAYS.len());
    }

    /// A text that a caller changes is stored as the drawing's others are, and
    /// the others stay.
    #[test]
    fn a_changed_text_of_a_closed_header_is_closed() {
        let mut faults = Vec::new();
        for version in CLOSED_FORMATS {
            let source = filled(version, true);
            for way in WAYS {
                let mut document = read(&source, way);
                document.header.menu_name = "another menu".into();
                let written = write(&document);
                let what = format!("{version:?} {way:?}");
                let others = changed(&what, &source, &written);
                faults.extend(others.into_iter().filter(|fault| !fault.contains(": MENU: ")));
                let menu = Header::of(&written).field("MENU").bits.clone();
                if menu != stored(version, "another menu", true) {
                    faults.push(format!("{what}: the changed MENU is {}", shown(&menu)));
                }
            }
        }
        assert_none(&faults, CLOSED_FORMATS.len() * WAYS.len());
    }

    /// In a save in another of these formats the texts are closed too, those that
    /// both formats have.
    #[test]
    fn the_texts_of_a_closed_header_stay_closed_in_another_format_before_ac1021() {
        let mut faults = Vec::new();
        for version in CLOSED_FORMATS {
            let source = filled(version, true);
            for way in WAYS {
                for target in CLOSED_FORMATS.into_iter().filter(|&target| target != version) {
                    let mut document = read(&source, way);
                    document.version = target;
                    let written = Header::of(&write(&document));
                    // From AC1015 on the blocks of the arrows are references.
                    let is_text = |name: &str| names(target).iter().any(|text| text.0 == name);
                    for (name, letters) in names(version).iter().filter(|text| is_text(text.0)) {
                        let bits = &written.field(name).bits;
                        if *bits != stored(target, letters, true) {
                            faults.push(format!("{version:?} {way:?} as {target:?}: {name} is {}", shown(bits)));
                        }
                    }
                }
            }
        }
        assert_none(&faults, 2 * 12);
    }

    #[test]
    fn control_the_texts_of_a_header_without_closing_zeros_get_none() {
        for version in CLOSED_FORMATS {
            check_filled(version, false);
        }
    }

    #[test]
    fn control_the_empty_texts_of_a_header_keep_the_length_zero() {
        for version in CLOSED_FORMATS {
            // One text is left, by which the drawing's header is closed too.
            for is_closed in [true, false] {
                let source = with_texts(version, is_closed, |usual| if usual == "acad" { usual } else { "" });
                for way in WAYS {
                    let written = Header::of(&write(&read(&source, way)));
                    for (name, _) in &names(version)[1..] {
                        assert_eq!(written.field(name).bits, short(0), "{version:?} {way:?}, closed {is_closed}: {name}");
                    }
                }
            }
        }
    }

    #[test]
    fn control_a_new_drawing_and_one_of_a_later_format_have_no_closing_zero_in_the_header() {
        for version in CLOSED_FORMATS {
            let made = Header::of(&write(&new_drawing(version)));
            assert_eq!(made.field("MENU").bits, stored(version, "acad", false), "{version:?}: a new drawing");
            for later in LATER {
                let source = write(&new_drawing(later));
                for way in WAYS {
                    let mut document = read(&source, way);
                    document.version = version;
                    let written = Header::of(&write(&document));
                    let what = format!("{later:?} {way:?} as {version:?}");
                    assert_eq!(written.field("MENU").bits, stored(version, "acad", false), "{what}");
                }
            }
        }
    }

    /// The later formats store a text in letters of two bytes, and are written
    /// from a closed drawing as from another.
    #[test]
    fn control_a_later_format_has_no_closing_zero_in_the_header() {
        for version in CLOSED_FORMATS {
            let sources = [true, false].map(|is_closed| filled(version, is_closed));
            for way in WAYS {
                for later in LATER {
                    let [closed, open] = [&sources[0], &sources[1]].map(|source| {
                        let mut document = read(source, way);
                        document.version = later;
                        write(&document)
                    });
                    let what = format!("{version:?} {way:?} as {later:?}");
                    assert!(header_part(&closed) == header_part(&open), "{what}");
                    assert_eq!(Header::of(&closed).field("MENU").bits, text(later, "acad"), "{what}");
                }
            }
        }
    }
}
