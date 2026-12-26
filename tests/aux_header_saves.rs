//! AcDb:AuxHeader stores five save-count fields and a mark for a DWG saved
//! by an educational version. These tests examine what the library writes
//! in that section after reading a DWG.

use std::io::Cursor;

use acadrust::io::dwg::dwg_stream_readers::header_reader::read_header_with_encoding;
use acadrust::io::dxf::code_page::encoding_from_dwg_code_page;
use acadrust::types::DxfVersion;
use acadrust::{CadDocument, DwgReader, DwgWriter};

const AUX_HEADER: &str = "AcDb:AuxHeader";
const POINT: &[u8] = include_bytes!("fixtures/dynamic-blocks/point.dwg");
const ANNOTATIVE_2018: &[u8] = include_bytes!("fixtures/issue177/annotative_2018.dwg");
const ANNOTATIVE_BLOCK_2007: &[u8] = include_bytes!("fixtures/issue1583/annotative-block-2007.dwg");
const ANNOTATIVE_BLOCK_2013: &[u8] = include_bytes!("fixtures/issue1583/annotative-block-2013.dwg");
const ANNOTATIVE_COLUMNS_2004: &[u8] =
    include_bytes!("fixtures/annotative-mtext-columns/annotative-columns-2004.dwg");
const LEGACY: &[u8] = include_bytes!("fixtures/legacy_escapes/ac1015_held_0.dwg");

type SaveCounts = (i32, i16, i16, i16, i32);
const FRESH_COUNTS: SaveCounts = (1, 1, 0, 1, 1);
const DISTINCT_COUNTS: SaveCounts = (70_027, 3_122, 514, 2_619, 70_031);
const EDUCATIONAL_MARK: i32 = 0x0102_0304;

fn short(bytes: &[u8], offset: usize) -> i16 {
    i16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn long(bytes: &[u8], offset: usize) -> i32 {
    i32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

struct AuxHeader {
    bytes: Vec<u8>,
    // AC1032 widens each of the three maintenance release fields by two bytes.
    extra_per_release: usize,
}

impl AuxHeader {
    fn read(file: &[u8]) -> Self {
        let mut reader = DwgReader::from_stream(Cursor::new(file));
        let info = reader.read_file_header().expect("read DWG file header");
        let bytes = reader
            .get_section_buffer(AUX_HEADER, &info)
            .expect("extract AcDb:AuxHeader");
        let extra_per_release = if &file[..6] == b"AC1032" { 2 } else { 0 };
        assert_eq!(bytes.len(), 123 + 3 * extra_per_release, "AuxHeader size");
        Self {
            bytes,
            extra_per_release,
        }
    }

    fn counts(&self) -> SaveCounts {
        let x = self.extra_per_release;
        let b = &self.bytes;
        (
            long(b, 7 + x),
            short(b, 15 + x),
            short(b, 17 + x),
            short(b, 89 + 3 * x),
            long(b, 103 + 3 * x),
        )
    }

    fn mark(&self) -> i32 {
        long(&self.bytes, 83 + 3 * self.extra_per_release)
    }

    fn assert_constants(&self) {
        let x = self.extra_per_release;
        let b = &self.bytes;
        assert_eq!(&b[..3], &[0xff, 0x77, 1], "AuxHeader prefix");
        assert_eq!(long(b, 11 + x), -1, "constant after first count");
        assert_eq!(long(b, 19 + x), 0, "constant before repeated releases");
        let shorts = 31 + 3 * x;
        assert_eq!(
            &b[shorts..shorts + 12],
            &[5, 0, 0x93, 8, 5, 0, 0x93, 8, 0, 0, 1, 0],
            "constant shorts after repeated releases"
        );
        assert_eq!(&b[shorts + 12..shorts + 32], &[0; 20], "before dates");
        assert_eq!(short(b, 87 + 3 * x), 0, "constant after mark");
        assert_eq!(&b[91 + 3 * x..103 + 3 * x], &[0; 12], "before last count");
        assert_eq!(&b[107 + 3 * x..], &[0; 16], "after last count");
    }

    fn assert_releases(&self, file: &[u8]) {
        let x = self.extra_per_release;
        let b = &self.bytes;
        let release = |at| {
            if x == 0 {
                i32::from(short(b, at))
            } else {
                long(b, at)
            }
        };
        // These are drawing-format numbers. The first bytes of the file
        // identify the format, independently of the writing application's version.
        let format = match &file[..6] {
            b"AC1015" => 23,
            b"AC1018" => 25,
            b"AC1021" => 27,
            b"AC1027" => 31,
            b"AC1032" => 33,
            other => panic!("unexpected DWG format {other:?}"),
        };
        assert_eq!(
            [short(b, 3), short(b, 23 + x), short(b, 27 + 2 * x)],
            [format; 3],
            "drawing-format numbers"
        );
        // AC1015 uses separate legacy file-header metadata; its AuxHeader
        // maintenance release fields are zero.
        let maintenance = if &file[..6] == b"AC1015" {
            0
        } else {
            i32::from(file[0x0b])
        };
        assert_eq!(
            [release(5), release(25 + x), release(29 + 2 * x)],
            [maintenance; 3],
            "AuxHeader maintenance releases for {:?}",
            &file[..6]
        );
    }
}

fn read_drawing(file: &[u8]) -> CadDocument {
    DwgReader::from_stream(Cursor::new(file))
        .read()
        .expect("read DWG drawing")
}

fn write_drawing(doc: &CadDocument) -> Vec<u8> {
    DwgWriter::write_to_vec(doc).expect("write DWG drawing")
}

fn assert_source_counts(source: &[u8], expected: SaveCounts) {
    let original = AuxHeader::read(source);
    assert_eq!(original.counts(), expected, "original save-count fields");
    assert_eq!(original.mark(), 0, "original educational mark");
}

fn assert_counts_survive(source: &[u8], expected: SaveCounts) {
    assert_source_counts(source, expected);
    let written = AuxHeader::read(&write_drawing(&read_drawing(source)));
    assert_eq!(
        written.counts(),
        expected,
        "save-count fields (written vs original)"
    );
}

#[test]
fn point_keeps_its_five_save_counts() {
    assert_counts_survive(POINT, (58, 45, 10, 51, 58));
}

#[test]
fn annotative_2018_keeps_its_five_save_counts() {
    assert_counts_survive(ANNOTATIVE_2018, (72, 52, 11, 61, 72));
}

#[test]
fn annotative_block_2007_keeps_its_five_save_counts() {
    assert_counts_survive(ANNOTATIVE_BLOCK_2007, (69, 52, 11, 61, 69));
}

#[test]
fn annotative_block_2013_keeps_its_five_save_counts() {
    assert_counts_survive(ANNOTATIVE_BLOCK_2013, (69, 52, 11, 61, 69));
}

#[test]
fn annotative_columns_2004_keeps_its_five_save_counts() {
    assert_counts_survive(ANNOTATIVE_COLUMNS_2004, (4, 2, 0, 2, 4));
}

fn patch_legacy(fields: &[(usize, &[u8])]) -> Vec<u8> {
    let original = AuxHeader::read(LEGACY);
    assert_eq!(&LEGACY[..6], b"AC1015");
    assert_eq!(original.counts(), FRESH_COUNTS);
    assert_eq!(original.mark(), 0);

    // The AC1015 locator table starts at 0x19. Section 5 is stored raw;
    // keep the locators and the rest of the file byte-for-byte unchanged.
    let record_count = long(LEGACY, 0x15) as usize;
    let record = LEGACY[0x19..][..9 * record_count]
        .chunks_exact(9)
        .find(|record| record[0] == 5)
        .expect("AC1015 AuxHeader locator");
    let start = long(record, 1) as usize;
    let size = long(record, 5) as usize;
    assert_eq!(&LEGACY[start..start + size], original.bytes);
    let mut file = LEGACY.to_vec();
    for &(offset, value) in fields {
        file[start..start + size][offset..offset + value.len()].copy_from_slice(value);
    }
    file
}

fn legacy_with_aux_values((first, part1, part2, later, last): SaveCounts, mark: i32) -> Vec<u8> {
    patch_legacy(&[
        (7, &first.to_le_bytes()),
        (15, &part1.to_le_bytes()),
        (17, &part2.to_le_bytes()),
        (83, &mark.to_le_bytes()),
        (89, &later.to_le_bytes()),
        (103, &last.to_le_bytes()),
    ])
}

fn legacy_with_counts(counts: SaveCounts) -> Vec<u8> {
    legacy_with_aux_values(counts, 0)
}

#[test]
fn ac1015_keeps_distinct_first_and_last_save_counts() {
    assert_counts_survive(&legacy_with_counts(DISTINCT_COUNTS), DISTINCT_COUNTS);
}

#[test]
fn ac1015_keeps_nondefault_fields_when_the_first_count_is_one() {
    let (_, part1, part2, later, last) = DISTINCT_COUNTS;
    let counts = (1, part1, part2, later, last);
    assert_counts_survive(&legacy_with_counts(counts), counts);
}

fn assert_converted_counts_survive(version: DxfVersion) {
    let source = legacy_with_counts(DISTINCT_COUNTS);
    assert_source_counts(&source, DISTINCT_COUNTS);
    let mut doc = read_drawing(&source);
    doc.version = version;
    let converted = write_drawing(&doc);
    assert_eq!(
        AuxHeader::read(&converted).counts(),
        DISTINCT_COUNTS,
        "{version:?} save-count fields (converted vs original)"
    );

    let written = write_drawing(&read_drawing(&converted));
    assert_eq!(
        AuxHeader::read(&written).counts(),
        DISTINCT_COUNTS,
        "{version:?} save-count fields (rewritten vs original)"
    );
}

#[test]
fn ac1024_keeps_save_counts_read_from_ac1015() {
    assert_converted_counts_survive(DxfVersion::AC1024);
}

#[test]
fn ac1032_keeps_save_counts_read_from_ac1015() {
    assert_converted_counts_survive(DxfVersion::AC1032);
}

fn read_marked_legacy() -> (CadDocument, i32) {
    let source = patch_legacy(&[(83, &EDUCATIONAL_MARK.to_le_bytes())]);
    let original = read_drawing(LEGACY);
    let marked = read_drawing(&source);
    assert_eq!(marked.version, original.version);
    assert!(
        original.entities().next().is_some(),
        "fixture contains a drawing"
    );
    assert!(
        marked.entities().eq(original.entities()),
        "marked drawing reads the same entities"
    );
    assert_eq!(marked.header.dim_post, original.header.dim_post);

    let aux = AuxHeader::read(&source);
    assert_eq!(
        aux.counts(),
        FRESH_COUNTS,
        "setting the mark leaves the counts alone"
    );
    assert_eq!(aux.mark(), EDUCATIONAL_MARK, "original educational mark");
    (marked, aux.mark())
}

#[test]
fn ac1015_keeps_its_educational_mark() {
    let (marked, original) = read_marked_legacy();
    let written = AuxHeader::read(&write_drawing(&marked));
    assert_eq!(
        written.mark(),
        original,
        "AC1015 educational mark (written vs original)"
    );
}

fn assert_converted_mark_survives(version: DxfVersion) {
    let (mut marked, original) = read_marked_legacy();
    marked.version = version;
    let converted = write_drawing(&marked);
    assert_eq!(
        AuxHeader::read(&converted).mark(),
        original,
        "{version:?} educational mark (converted vs original)"
    );

    let written = write_drawing(&read_drawing(&converted));
    assert_eq!(
        AuxHeader::read(&written).mark(),
        original,
        "{version:?} educational mark (rewritten vs original)"
    );
}

#[test]
fn ac1021_keeps_an_educational_mark_read_from_ac1015() {
    assert_converted_mark_survives(DxfVersion::AC1021);
}

#[test]
fn ac1032_keeps_an_educational_mark_read_from_ac1015() {
    assert_converted_mark_survives(DxfVersion::AC1032);
}

#[test]
fn all_six_aux_values_survive_in_every_format_with_an_aux_header() {
    let source = legacy_with_aux_values(DISTINCT_COUNTS, EDUCATIONAL_MARK);
    let aux_values = |file: &[u8]| {
        let aux = AuxHeader::read(file);
        (aux.counts(), aux.mark())
    };
    let expected = (DISTINCT_COUNTS, EDUCATIONAL_MARK);
    assert_eq!(aux_values(&source), expected, "original AuxHeader values");
    let mut doc = read_drawing(&source);

    // AC1009, AC1012 and AC1014 do not write an AuxHeader.
    let formats = [
        DxfVersion::AC1015,
        DxfVersion::AC1018,
        DxfVersion::AC1021,
        DxfVersion::AC1024,
        DxfVersion::AC1027,
        DxfVersion::AC1032,
    ];
    let results = formats.map(|version| {
        doc.version = version;
        let converted = write_drawing(&doc);
        let reread = read_drawing(&converted);
        let written = write_drawing(&reread);
        (version, reread.version, aux_values(&converted), aux_values(&written))
    });
    assert_eq!(
        results,
        formats.map(|version| (version, version, expected, expected)),
        "requested format, read format, converted (counts, mark), rewritten (counts, mark)"
    );
}

#[test]
fn a_fresh_drawing_starts_at_one_without_an_educational_mark() {
    for version in [DxfVersion::AC1015, DxfVersion::AC1021, DxfVersion::AC1032] {
        let doc = CadDocument::with_version(version);
        let aux = AuxHeader::read(&write_drawing(&doc));
        assert_eq!(aux.counts(), FRESH_COUNTS, "{version:?} fresh save counts");
        assert_eq!(aux.mark(), 0, "{version:?} fresh educational mark");
    }
}

fn read_written_header(file: &[u8]) -> (DxfVersion, acadrust::document::HeaderVariables) {
    let mut reader = DwgReader::from_stream(Cursor::new(file));
    let info = reader.read_file_header().expect("read written file header");
    let section = reader
        .get_section_buffer("AcDb:Header", &info)
        .expect("extract written AcDb:Header");
    let version = DxfVersion::parse(&info.version_string).expect("written DWG format");
    let header = read_header_with_encoding(
        &section,
        version,
        info.acad_maintenance_version,
        encoding_from_dwg_code_page(info.code_page),
    )
    .expect("decode written AcDb:Header");
    (version, header)
}

#[test]
fn aux_header_uses_the_corrected_handle_seed() {
    let mut doc = read_drawing(POINT);
    doc.header.handle_seed = 1;
    let written = write_drawing(&doc);
    let (_, header) = read_written_header(&written);
    assert!(header.handle_seed > 1, "written Header corrected the stale seed");
    let aux = AuxHeader::read(&written);
    assert_eq!(
        long(&aux.bytes, 79 + 3 * aux.extra_per_release),
        i32::try_from(header.handle_seed).unwrap(),
        "corrected HANDSEED (written AuxHeader vs written Header)"
    );
}

#[test]
fn aux_header_constants_and_metadata_match_the_written_file() {
    for source in [
        POINT,
        ANNOTATIVE_2018,
        ANNOTATIVE_BLOCK_2007,
        ANNOTATIVE_BLOCK_2013,
        ANNOTATIVE_COLUMNS_2004,
        LEGACY,
    ] {
        let mut doc = read_drawing(source);
        // Editing these values makes a byte-for-byte copy of the source
        // AuxHeader observably wrong even when the save counts are right.
        doc.header.universal_create_date_julian = 2_451_544.25;
        doc.header.universal_update_date_julian = 2_451_545.5;
        doc.header.handle_seed = 0x100_0000;
        let written = write_drawing(&doc);
        let aux = AuxHeader::read(&written);
        aux.assert_constants();
        aux.assert_releases(&written);
        assert_eq!(aux.mark(), 0, "unmarked drawings stay unmarked");

        let (version, header) = read_written_header(&written);

        let at = 63 + 3 * aux.extra_per_release;
        for (name, offset, julian) in [
            ("creation", at, header.universal_create_date_julian),
            ("update", at + 8, header.universal_update_date_julian),
        ] {
            let day = long(&aux.bytes, offset);
            let ms = long(&aux.bytes, offset + 4);
            assert_eq!(day, julian.trunc() as i32, "{version:?} {name} Julian day");
            assert_eq!(
                ms,
                (julian.fract() * 86_400_000.0).round() as i32,
                "{version:?} {name} milliseconds"
            );
        }
        let seed = i32::try_from(header.handle_seed).unwrap_or(-1);
        assert_eq!(long(&aux.bytes, at + 16), seed, "{version:?} HANDSEED");
    }
}
