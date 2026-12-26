//! A DWG header stores each date as a day and the milliseconds of that day,
//! and each time span as whole days and remaining milliseconds. These tests
//! check which values the library preserves when it reads and rewrites a DWG
//! and what it writes for dates and time spans on a new drawing.

use std::io::Cursor;

use acadrust::document::HeaderVariables;
use acadrust::io::dwg::dwg_reader::DwgFileHeaderInfo;
use acadrust::io::dwg::dwg_stream_readers::{bit_reader::DwgBitReader, header_reader::read_header};
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfVersion};

const DAY: i32 = 2_456_309;
const MS_PER_DAY: f64 = 86_400_000.0;
type DayMillis = (i32, i32);

fn days((day, ms): DayMillis) -> f64 {
    f64::from(day) + f64::from(ms) / MS_PER_DAY
}

fn dates(header: &HeaderVariables) -> [f64; 2] {
    [
        header.universal_create_date_julian,
        header.universal_update_date_julian,
    ]
}

fn set_dates(document: &mut CadDocument, [creation, update]: [DayMillis; 2]) {
    document.header.universal_create_date_julian = days(creation);
    document.header.universal_update_date_julian = days(update);
}

fn write_dwg(document: &CadDocument) -> Vec<u8> {
    DwgWriter::write_to_vec(document).expect("write DWG drawing")
}

struct Sections<'a> {
    reader: DwgReader<Cursor<&'a [u8]>>,
    info: DwgFileHeaderInfo,
    version: DxfVersion,
}

impl<'a> Sections<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        let mut reader = DwgReader::from_stream(Cursor::new(bytes));
        let info = reader.read_file_header().expect("read DWG file header");
        let version = DxfVersion::from_version_string(&info.version_string);
        Self {
            reader,
            info,
            version,
        }
    }

    fn get(&mut self, name: &str) -> Vec<u8> {
        self.reader
            .get_section_buffer(name, &self.info)
            .unwrap_or_else(|error| panic!("read {name} section: {error}"))
    }

    fn header(&mut self) -> HeaderVariables {
        let section = self.get("AcDb:Header");
        read_header(&section, self.version, self.info.acad_maintenance_version)
            .expect("decode AcDb:Header variables")
    }

    fn aux_date_bytes(&mut self) -> [u8; 16] {
        let section = self.get("AcDb:AuxHeader");
        // The two dates follow the fixed 63-byte prefix. AC1032 adds six
        // bytes to that prefix by widening its three maintenance fields.
        let start = if self.version >= DxfVersion::AC1032 {
            69
        } else {
            63
        };
        section
            .get(start..start + 16)
            .expect("AcDb:AuxHeader contains both eight-byte dates")
            .try_into()
            .expect("16 bytes for the two AuxHeader dates")
    }

    fn aux_dates(&mut self) -> [DayMillis; 2] {
        let bytes = self.aux_date_bytes();
        let word = |start: usize| {
            i32::from_le_bytes(
                bytes[start..start + 4]
                    .try_into()
                    .expect("four-byte date word"),
            )
        };
        [(word(0), word(4)), (word(8), word(12))]
    }

    fn header_date_bits(&mut self) -> DwgBitReader {
        assert_eq!(
            self.version,
            DxfVersion::AC1032,
            "raw date reader expects AC1032"
        );
        let section = self.get("AcDb:Header");
        let size = u32::from_le_bytes(section[16..20].try_into().expect("header section size"));
        // AC1032 starts the data after the sentinel, size and extra RL.
        let payload = section[24..24 + size as usize].to_vec();
        let mut bits = DwgBitReader::new(payload, self.info.version, self.version);
        bits.read_raw_long(); // handle-stream position
        bits.read_bit_long_long(); // REQUIREDVERSIONS
        for _ in 0..4 {
            bits.read_bit_double(); // initial defaults
        }
        for _ in 0..2 {
            bits.read_bit_long(); // initial defaults, continued
        }
        for _ in 0..21 {
            bits.read_bit(); // drawing mode flags
        }
        for _ in 0..8 {
            bits.read_bit_short(); // proxy graphics and unit settings
        }
        for _ in 0..3 {
            bits.read_bit_long(); // reserved fields
        }
        for _ in 0..19 {
            bits.read_bit_short(); // user integers and drawing settings
        }
        for _ in 0..21 {
            bits.read_bit_double(); // scale and size settings
        }
        // The text preceding these fields and MENU are in the separate text stream.
        bits.check_error()
            .expect("read AcDb:Header up to the date fields");
        bits
    }

    fn header_date_pairs(&mut self) -> [DayMillis; 2] {
        let mut bits = self.header_date_bits();
        let pairs = std::array::from_fn(|_| (bits.read_bit_long(), bits.read_bit_long()));
        bits.check_error().expect("read both AcDb:Header date pairs");
        pairs
    }

    fn header_time_span_pairs(&mut self) -> [DayMillis; 2] {
        let mut bits = self.header_date_bits();
        for _ in 0..4 {
            bits.read_bit_long(); // creation and update day/millisecond pairs
        }
        skip_reserved_time_fields(&mut bits);
        let pairs = std::array::from_fn(|_| (bits.read_bit_long(), bits.read_bit_long()));
        bits.check_error()
            .expect("read both AcDb:Header time span pairs");
        pairs
    }
}

fn skip_reserved_time_fields(bits: &mut DwgBitReader) {
    for _ in 0..3 {
        bits.read_bit_long(); // reserved fields between dates and time spans
    }
}

fn assert_fixture_dates_preserved(path: &str) {
    let bytes = std::fs::read(path).unwrap_or_else(|error| panic!("read fixture {path}: {error}"));
    let expected = dates(&Sections::new(&bytes).header());
    let document = DwgReader::from_stream(Cursor::new(&bytes[..]))
        .read()
        .unwrap_or_else(|error| panic!("read DWG fixture {path}: {error}"));
    let rewritten = write_dwg(&document);
    let mut sections = Sections::new(&rewritten);
    assert_eq!(
        [dates(&sections.header()), sections.aux_dates().map(days)],
        [expected; 2],
        "{path}: [creation, update] in each rewritten section (AcDb:Header, AcDb:AuxHeader) must match the original header's universal dates"
    );
}

#[test]
fn dimassoc_perpendicular_preserves_header_dates() {
    assert_fixture_dates_preserved("tests/fixtures/associative/dimassoc-perpendicular.dwg");
}

#[test]
fn dynamic_blocks_point_preserves_header_dates() {
    assert_fixture_dates_preserved("tests/fixtures/dynamic-blocks/point.dwg");
}

#[test]
fn annotative_columns_2018_preserves_header_dates() {
    assert_fixture_dates_preserved(
        "tests/fixtures/annotative-mtext-columns/annotative-columns-2018.dwg",
    );
}

#[test]
fn set_dates_preserve_milliseconds() {
    let mut document = CadDocument::new();
    let set = [(DAY, 41_001), (DAY, 1_000)];
    set_dates(&mut document, set);
    let bytes = write_dwg(&document);
    let mut sections = Sections::new(&bytes);
    assert_eq!(
        (dates(&sections.header()), sections.aux_dates()),
        (set.map(days), set),
        "[creation, update] set to {set:?}: AcDb:Header Julian dates and AcDb:AuxHeader day/millisecond pairs must preserve the set milliseconds"
    );
}

#[test]
fn set_time_spans_preserve_milliseconds() {
    let mut document = CadDocument::new();
    let set = [(DAY, 41_001), (DAY, 1_000)].map(days);
    document.header.total_editing_time = set[0];
    document.header.user_elapsed_time = set[1];
    let bytes = write_dwg(&document);
    let mut sections = Sections::new(&bytes);
    let header = sections.header();
    assert_eq!(
        (
            [header.total_editing_time, header.user_elapsed_time],
            sections.aux_dates(),
        ),
        (set, [(0, 0); 2]),
        "[total editing time, user elapsed time] in AcDb:Header must retain all milliseconds without setting the AcDb:AuxHeader dates"
    );
}

#[test]
fn dates_near_midnight_carry_into_next_day() {
    let mut document = CadDocument::new();
    let until_midnight = 0.25 / MS_PER_DAY;
    document.header.universal_create_date_julian = f64::from(DAY + 1) - until_midnight;
    document.header.universal_update_date_julian = f64::from(DAY + 2) - until_midnight;
    let bytes = write_dwg(&document);
    let mut sections = Sections::new(&bytes);
    assert_eq!(
        [sections.header_date_pairs(), sections.aux_dates()],
        [[(DAY + 1, 0), (DAY + 2, 0)]; 2],
        "[creation, update] set to {:?}, a quarter millisecond before midnight: AcDb:Header and AcDb:AuxHeader must both encode the next day with zero milliseconds",
        dates(&document.header)
    );
}

#[test]
fn time_spans_near_whole_days_carry_into_next_day() {
    let mut document = CadDocument::new();
    let quarter_ms = 0.25 / MS_PER_DAY;
    let set = [3.0 - quarter_ms, 5.0 - quarter_ms];
    document.header.total_editing_time = set[0];
    document.header.user_elapsed_time = set[1];
    let bytes = write_dwg(&document);
    assert_eq!(
        Sections::new(&bytes).header_time_span_pairs(),
        [(3, 0), (5, 0)],
        "[total editing time, user elapsed time] set to {set:?}: each raw AcDb:Header pair must carry to the next whole day with zero milliseconds"
    );
}

#[test]
fn last_millisecond_stays_on_its_day() {
    let mut document = CadDocument::new();
    let set = [(DAY, 86_399_999), (DAY + 1, 86_399_999)];
    set_dates(&mut document, set);
    let bytes = write_dwg(&document);
    let mut sections = Sections::new(&bytes);
    assert_eq!(
        [sections.header_date_pairs(), sections.aux_dates()],
        [set; 2],
        "the last whole millisecond of each [creation, update] day must stay on that day in AcDb:Header and AcDb:AuxHeader"
    );
}

#[test]
fn local_dates_supply_unset_universal_dates() {
    let mut document = CadDocument::new();
    let set = [(DAY, 43_200_000), (DAY + 1, 21_600_000)];
    document.header.create_date_julian = days(set[0]);
    document.header.update_date_julian = days(set[1]);
    let bytes = write_dwg(&document);
    let mut sections = Sections::new(&bytes);
    assert_eq!(
        [sections.header_date_pairs(), sections.aux_dates()],
        [set; 2],
        "with neither universal date set, AcDb:Header and AcDb:AuxHeader must encode the local [creation, update] dates"
    );
}

#[test]
fn whole_days_are_unchanged() {
    let mut document = CadDocument::new();
    let set = [(DAY, 0), (DAY + 1, 0)];
    set_dates(&mut document, set);
    document.header.total_editing_time = 3.0;
    document.header.user_elapsed_time = 5.0;
    let bytes = write_dwg(&document);
    let mut sections = Sections::new(&bytes);
    let header = sections.header();
    assert_eq!(
        dates(&header),
        set.map(days),
        "whole-day creation and update dates must round trip"
    );
    assert_eq!(
        [header.total_editing_time, header.user_elapsed_time],
        [3.0, 5.0],
        "whole-day total editing and user elapsed times must round trip"
    );
    assert_eq!(
        [sections.header_date_pairs(), sections.aux_dates()],
        [set; 2],
        "both sections must encode the set creation and update days with zero milliseconds"
    );
}

#[test]
fn unset_dates_and_time_spans_keep_their_zero_encoding() {
    let bytes = write_dwg(&CadDocument::new());
    let mut sections = Sections::new(&bytes);
    let mut bits = sections.header_date_bits();
    let date_encoding = std::array::from_fn(|_| bits.read_2bits());
    assert_eq!(
        date_encoding,
        [0b10; 4],
        "AcDb:Header must encode each unset date's day and milliseconds as zero BitLongs"
    );
    skip_reserved_time_fields(&mut bits);
    let span_encoding = std::array::from_fn(|_| bits.read_2bits());
    bits.check_error()
        .expect("read AcDb:Header date and time span encodings");
    assert_eq!(
        span_encoding,
        [0b10; 4],
        "AcDb:Header must encode each unset time span's days and milliseconds as zero BitLongs"
    );
    assert_eq!(
        sections.aux_date_bytes(),
        [0; 16],
        "AcDb:AuxHeader must encode both unset dates as all-zero words"
    );
}
