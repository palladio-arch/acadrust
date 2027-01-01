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
            b"AC1024" => 29,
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
        .as_chunks::<9>().0.iter()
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
    // Each drawing with another format to write it in; together all six.
    for (source, other_format) in [
        (POINT, DxfVersion::AC1027),
        (ANNOTATIVE_2018, DxfVersion::AC1015),
        (ANNOTATIVE_BLOCK_2007, DxfVersion::AC1024),
        (ANNOTATIVE_BLOCK_2013, DxfVersion::AC1032),
        (ANNOTATIVE_COLUMNS_2004, DxfVersion::AC1021),
        (LEGACY, DxfVersion::AC1018),
    ] {
        let mut doc = read_drawing(source);
        // Editing these values makes a byte-for-byte copy of the source
        // AuxHeader observably wrong even when the save counts are right.
        doc.header.universal_create_date_julian = 2_451_544.25;
        doc.header.universal_update_date_julian = 2_451_545.5;
        doc.header.handle_seed = 0x100_0000;
        let written = write_drawing(&doc);
        let aux = AuxHeader::read(&written);
        let original = AuxHeader::read(source);
        assert_eq!(aux.mark(), 0, "unmarked drawings stay unmarked");

        let (version, header) = read_written_header(&written);

        let at = 63 + 3 * aux.extra_per_release;
        // In the format read, all but the two dates and HANDSEED is the source's.
        assert_eq!(aux.bytes[..at], original.bytes[..at], "{version:?} before the dates");
        assert_eq!(aux.bytes[at + 20..], original.bytes[at + 20..], "{version:?} after HANDSEED");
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

        // In another format the constants and the releases are the library's.
        assert_ne!(version, other_format);
        doc.version = other_format;
        let converted = write_drawing(&doc);
        assert_eq!(read_written_header(&converted).0, other_format);
        let aux = AuxHeader::read(&converted);
        aux.assert_constants();
        aux.assert_releases(&converted);
        assert_eq!(aux.mark(), 0, "unmarked drawings stay unmarked");
    }
}

fn change_aux_locator(change: impl FnOnce(&mut [u8])) -> Vec<u8> {
    use acadrust::io::dwg::crc::{crc16, CRC16_SEED};

    let mut source = legacy_with_aux_values(DISTINCT_COUNTS, EDUCATIONAL_MARK);
    let locator_end = 0x19 + 9 * long(&source, 0x15) as usize;
    let aux_locator = source[0x19..locator_end]
        .as_chunks_mut::<9>().0.iter_mut()
        .find(|record| record[0] == 5)
        .expect("AC1015 AuxHeader locator");
    change(aux_locator);
    let crc = crc16(CRC16_SEED, &source[..locator_end]);
    source[locator_end..locator_end + 2].copy_from_slice(&crc.to_le_bytes());
    source
}

fn assert_unavailable_aux_writes_defaults(source: &[u8]) {
    let original = read_drawing(LEGACY);
    let doc = read_drawing(source);
    assert!(original.entities().next().is_some());
    assert!(doc.entities().eq(original.entities()), "drawing entities remain readable");
    let written = AuxHeader::read(&write_drawing(&doc));
    assert_eq!(written.counts(), FRESH_COUNTS);
    assert_eq!(written.mark(), 0);
}

#[test]
fn unavailable_aux_header_defaults_when_cut_short() {
    // End just before the mark, or one byte before the end of the last count.
    for size in [83_i32, 106] {
        let source = change_aux_locator(|record| record[5..9].copy_from_slice(&size.to_le_bytes()));
        let mut reader = DwgReader::from_stream(Cursor::new(&source));
        let info = reader.read_file_header().expect("read DWG file header");
        let partial = reader
            .get_section_buffer(AUX_HEADER, &info)
            .expect("extract shortened AuxHeader");
        assert_eq!(partial.len(), size as usize);
        assert_eq!(long(&partial, 7), DISTINCT_COUNTS.0);
        assert_unavailable_aux_writes_defaults(&source);
    }
}

#[test]
fn unavailable_aux_header_defaults_when_the_locator_is_unreadable() {
    let outside_file = i32::try_from(LEGACY.len() + 1).unwrap();
    let source =
        change_aux_locator(|record| record[1..5].copy_from_slice(&outside_file.to_le_bytes()));
    let mut reader = DwgReader::from_stream(Cursor::new(&source));
    let info = reader.read_file_header().expect("read DWG file header");
    reader.get_section_buffer(AUX_HEADER, &info).unwrap_err();
    assert_unavailable_aux_writes_defaults(&source);
}

fn paged_aux_without_tail(version: DxfVersion, supplied: usize) -> Vec<u8> {
    use acadrust::io::dwg::checksum::{adler32_checksum, apply_mask};
    use acadrust::io::dwg::compression::DwgLZ77AC18Compressor;
    use acadrust::io::dwg::decompressor_ac18::decompress_ac18;

    let mut doc = read_drawing(&legacy_with_aux_values(DISTINCT_COUNTS, EDUCATIONAL_MARK));
    doc.version = version;
    let mut source = write_drawing(&doc);
    let mut reader = DwgReader::from_stream(Cursor::new(&source));
    let info = reader.read_file_header().expect("read paged file header");
    let section = DwgReader::<Cursor<&Vec<u8>>>::find_section(&info, AUX_HEADER)
        .expect("paged AuxHeader descriptor");
    let [page] = section.pages.as_slice() else {
        panic!("fixture has one AuxHeader page");
    };
    let &(offset, _) = &info.page_records[&(page.page_number as i32)];
    let offset = offset as usize;
    let aux = reader
        .get_section_buffer(AUX_HEADER, &info)
        .expect("extract original AuxHeader");
    let payload = DwgLZ77AC18Compressor::new().compress(&aux[..supplied], 0, supplied);
    assert_eq!(
        decompress_ac18(&payload, aux.len()),
        aux[..supplied],
        "compressed page supplies only the specified prefix"
    );

    // Keep the section's declared length; shorten the data in the page itself.
    let (prefix, data) = source.split_at_mut(offset + 32);
    let header = &mut prefix[offset..];
    apply_mask(header, offset as u64);
    assert!(payload.len() <= long(header, 8) as usize);
    header[8..12].copy_from_slice(&(payload.len() as i32).to_le_bytes());
    let data_checksum = adler32_checksum(0, &payload);
    header[24..28].fill(0);
    header[28..32].copy_from_slice(&data_checksum.to_le_bytes());
    let header_checksum = adler32_checksum(data_checksum, header);
    header[24..28].copy_from_slice(&header_checksum.to_le_bytes());
    apply_mask(header, offset as u64);
    data[..payload.len()].copy_from_slice(&payload);
    source
}

fn rewritten_paged_aux_values(missing_required_bytes: usize) -> [(SaveCounts, i32); 2] {
    [(DxfVersion::AC1024, 107), (DxfVersion::AC1032, 113)].map(|(version, required)| {
        let source = paged_aux_without_tail(version, required - missing_required_bytes);
        let written = AuxHeader::read(&write_drawing(&read_drawing(&source)));
        (written.counts(), written.mark())
    })
}

#[test]
fn paged_aux_header_defaults_when_last_count_is_incomplete() {
    assert_eq!(
        rewritten_paged_aux_values(1),
        [(FRESH_COUNTS, 0); 2],
        "AC1024 and AC1032 default rather than parse page padding"
    );
}

#[test]
fn paged_aux_header_keeps_all_values_without_a_trailer() {
    assert_eq!(
        rewritten_paged_aux_values(0),
        [(DISTINCT_COUNTS, EDUCATIONAL_MARK); 2],
        "AC1024 and AC1032 do not need bytes after the last count"
    );
}

#[cfg(feature = "serde")]
#[test]
fn aux_header_values_survive_json_and_a_dwg_write() {
    let source = legacy_with_aux_values(DISTINCT_COUNTS, EDUCATIONAL_MARK);
    let doc = read_drawing(&source);
    let json = serde_json::to_string(&doc).expect("serialize drawing");
    let restored = serde_json::from_str::<CadDocument>(&json).expect("deserialize drawing");
    let written = AuxHeader::read(&write_drawing(&restored));
    assert_eq!(
        (written.counts(), written.mark()),
        (DISTINCT_COUNTS, EDUCATIONAL_MARK),
        "JSON must preserve all six values"
    );
}

#[cfg(feature = "serde")]
#[test]
fn aux_header_defaults_when_loading_json_without_the_field() {
    let mut json = serde_json::to_value(CadDocument::with_version(DxfVersion::AC1015))
        .expect("serialize drawing");
    json.as_object_mut().unwrap().remove("dwg_aux_header");
    let restored = serde_json::from_value::<CadDocument>(json).expect("deserialize older drawing");
    let written = AuxHeader::read(&write_drawing(&restored));
    assert_eq!((written.counts(), written.mark()), (FRESH_COUNTS, 0));
}

fn ac18_aux_page(
    version: DxfVersion,
    change: impl FnOnce(&mut Vec<u8>, usize, usize, i32, &[u8]),
) -> Vec<u8> {
    let mut doc = read_drawing(&legacy_with_aux_values(DISTINCT_COUNTS, EDUCATIONAL_MARK));
    doc.version = version;
    let mut source = write_drawing(&doc);
    let mut reader = DwgReader::from_stream(Cursor::new(&source));
    let info = reader.read_file_header().unwrap();
    let section = DwgReader::<Cursor<&Vec<u8>>>::find_section(&info, AUX_HEADER).unwrap();
    let [page] = section.pages.as_slice() else {
        panic!("fixture has one AuxHeader page");
    };
    let number = page.page_number as i32;
    let &(offset, size) = &info.page_records[&number];
    let data = reader.get_section_buffer(AUX_HEADER, &info).unwrap();
    change(&mut source, offset as usize, size as usize, number, &data);
    source
}

/// The section map states the packed length of the AuxHeader page too.
fn set_ac18_mapped_length(source: &mut [u8], length: usize) {
    use acadrust::io::dwg::checksum::{adler32_checksum, apply_magic_sequence};
    use acadrust::io::dwg::compression::DwgLZ77AC18Compressor;
    use acadrust::io::dwg::decompressor_ac18::decompress_ac18;

    let mut inner: [u8; 0x6c] = source[0x80..0xec].try_into().unwrap();
    apply_magic_sequence(&mut inner);
    let info = DwgReader::from_stream(Cursor::new(&*source)).read_file_header().unwrap();
    let (at, room) = info.page_records[&long(&inner, 0x5c)];
    let page = &mut source[at as usize..][..room as usize];
    assert_eq!(long(page, 12), 2, "the section map is compressed");
    let packed = &page[20..20 + long(page, 8) as usize];
    let mut map = decompress_ac18(packed, long(page, 4) as usize);
    let entry =
        map.windows(AUX_HEADER.len()).position(|name| name == AUX_HEADER.as_bytes()).unwrap() - 32;
    map[entry + 100..entry + 104].copy_from_slice(&(length as i32).to_le_bytes());

    let packed = DwgLZ77AC18Compressor::new().compress(&map, 0, map.len());
    assert!(20 + packed.len() <= page.len(), "the changed section map fits its page");
    page[8..12].copy_from_slice(&(packed.len() as i32).to_le_bytes());
    page[16..20].fill(0);
    let checksum = adler32_checksum(adler32_checksum(0, &page[..20]), &packed);
    page[16..20].copy_from_slice(&checksum.to_le_bytes());
    page[20..20 + packed.len()].copy_from_slice(&packed);
    let info = DwgReader::from_stream(Cursor::new(&*source)).read_file_header().unwrap();
    let section = DwgReader::<Cursor<&[u8]>>::find_section(&info, AUX_HEADER).unwrap();
    assert_eq!(section.pages[0].compressed_size, length as u64);
}

fn set_ac18_page_payload(source: &mut [u8], offset: usize, payload: &[u8]) {
    use acadrust::io::dwg::checksum::{adler32_checksum, apply_mask};
    set_ac18_mapped_length(source, payload.len());
    let (prefix, data) = source.split_at_mut(offset + 32);
    let header = &mut prefix[offset..];
    apply_mask(header, offset as u64);
    header[8..12].copy_from_slice(&(payload.len() as i32).to_le_bytes());
    header[24..28].fill(0);
    let data_checksum = adler32_checksum(0, payload);
    header[28..32].copy_from_slice(&data_checksum.to_le_bytes());
    let header_checksum = adler32_checksum(data_checksum, header);
    header[24..28].copy_from_slice(&header_checksum.to_le_bytes());
    apply_mask(header, offset as u64);
    data[..payload.len()].copy_from_slice(payload);
}

fn ac18_literal(data: &[u8]) -> Vec<u8> {
    let mut payload = vec![0, (data.len() - 18) as u8];
    payload.extend_from_slice(data);
    payload
}

fn shrink_ac18_page_record(source: &mut Vec<u8>, number: i32, size: usize) {
    use acadrust::io::dwg::checksum::{adler32_checksum, apply_magic_sequence};
    use acadrust::io::dwg::crc::crc32;
    use acadrust::io::dwg::decompressor_ac18::decompress_ac18;

    let mut inner: [u8; 0x6c] = source[0x80..0xec].try_into().unwrap();
    apply_magic_sequence(&mut inner);
    let old_address = u64::from_le_bytes(inner[0x54..0x5c].try_into().unwrap()) as usize + 0x100;
    let header = &source[old_address..old_address + 20];
    let payload = &source[old_address + 20..][..long(header, 8) as usize];
    let mut map = if long(header, 12) == 2 {
        decompress_ac18(payload, long(header, 4) as usize)
    } else {
        payload.to_vec()
    };
    let at = map.as_chunks::<8>().0.iter().position(|row| long(row, 0) == number).unwrap() * 8;
    let old_size = long(&map, at + 4);
    let size = size as i32;
    assert!(old_size > size);
    map[at + 4..at + 8].copy_from_slice(&size.to_le_bytes());
    // Preserve the physical offsets of all following pages.
    map.splice(at + 8..at + 8, (-1_i32).to_le_bytes().into_iter()
        .chain((old_size - size).to_le_bytes()));

    let mut new_header = [0_u8; 20];
    new_header[..4].copy_from_slice(&header[..4]);
    new_header[4..8].copy_from_slice(&(map.len() as i32).to_le_bytes());
    new_header[8..12].copy_from_slice(&(map.len() as i32).to_le_bytes());
    new_header[12..16].copy_from_slice(&1_i32.to_le_bytes());
    let checksum = adler32_checksum(adler32_checksum(0, &new_header), &map);
    new_header[16..20].copy_from_slice(&checksum.to_le_bytes());
    inner[0x54..0x5c].copy_from_slice(&(source.len() as u64 - 0x100).to_le_bytes());
    inner[0x68..].fill(0);
    let crc = crc32(&inner);
    inner[0x68..].copy_from_slice(&crc.to_le_bytes());
    apply_magic_sequence(&mut inner);
    source[0x80..0xec].copy_from_slice(&inner);
    source.extend_from_slice(&new_header);
    source.extend_from_slice(&map);
}

fn rewritten_aux_values(source: &[u8], failsafe: bool) -> (SaveCounts, i32) {
    let options = acadrust::DwgReadOptions {
        failsafe,
        ..Default::default()
    };
    let mut reader = DwgReader::from_stream_with_options(Cursor::new(source), options);
    let doc = reader.read().expect("read drawing with auxiliary page");
    assert!(doc.entities().next().is_some(), "drawing entities remain readable");
    let written = AuxHeader::read(&write_drawing(&doc));
    (written.counts(), written.mark())
}

fn check_ac18_aux_page_fault(
    change: impl Fn(&mut Vec<u8>, usize, usize, i32, &[u8], usize),
) {
    let mut results = Vec::new();
    for (version, required) in [(DxfVersion::AC1024, 107), (DxfVersion::AC1032, 113)] {
        let sound = ac18_aux_page(version, |_, _, _, _, _| {});
        let damaged = ac18_aux_page(version, |source, offset, size, number, aux| {
            change(source, offset, size, number, aux, required);
        });
        for failsafe in [false, true] {
            assert_eq!(rewritten_aux_values(&sound, failsafe), (DISTINCT_COUNTS, EDUCATIONAL_MARK));
            results.push((version, failsafe, rewritten_aux_values(&damaged, failsafe)));
        }
    }
    let expected: Vec<_> = results
        .iter()
        .map(|&(version, failsafe, _)| (version, failsafe, (FRESH_COUNTS, 0)))
        .collect();
    assert_eq!(results, expected, "damaged auxiliary pages must supply no invented values");
}

#[test]
fn ac18_aux_header_rejects_an_out_of_history_back_reference() {
    check_ac18_aux_page_fault(|source, offset, size, _, aux, required| {
        let mut payload = ac18_literal(&aux[..required - 33]);
        // A 33-byte match that points back 16384 bytes, before this page begins.
        payload.extend_from_slice(&[0x3f, 0xfc, 0xff, 0x11]);
        assert!(32 + payload.len() <= size);
        set_ac18_page_payload(source, offset, &payload);
    });
}

#[test]
fn ac18_aux_header_does_not_read_past_its_page_record() {
    check_ac18_aux_page_fault(|source, offset, size, number, aux, required| {
        let mut payload = ac18_literal(aux);
        payload.push(0x11);
        assert!(32 + payload.len() <= size);
        set_ac18_page_payload(source, offset, &payload);
        shrink_ac18_page_record(source, number, 32 + 2 + required - 1);
    });
}

#[test]
fn ac18_aux_header_does_not_complete_a_match_with_an_operand_outside_its_page() {
    check_ac18_aux_page_fault(|source, offset, size, number, aux, required| {
        let mut payload = ac18_literal(&aux[..required - 4]);
        let bounded = 32 + payload.len() + 1;
        // Four bytes from distance one; the page record ends after the opcode.
        payload.extend([0x50, 0x00, 0x11]);
        assert!(32 + payload.len() <= size);
        set_ac18_page_payload(source, offset, &payload);
        shrink_ac18_page_record(source, number, bounded);
    });
}

#[test]
fn ac18_aux_header_rejects_a_bad_page_checksum() {
    check_ac18_aux_page_fault(|source, offset, _, _, _, _| {
        // Toggle one bit of the stored header checksum (the mask is XOR).
        source[offset + 24] ^= 1;
    });
}

fn ac21_literal(data: &[u8]) -> Vec<u8> {
    use acadrust::io::dwg::decompressor_ac21::decompress_copy_n_reordered;

    let mut payload = vec![0x0f, (data.len() - 23) as u8];
    let (chunks, tail) = data.as_chunks::<32>();
    for chunk in chunks {
        for lane in chunk.as_chunks::<8>().0.iter().rev() {
            payload.extend_from_slice(lane);
        }
    }
    let mut order = [0_u8; 32];
    let indices = std::array::from_fn::<u8, 32, _>(|index| index as u8);
    decompress_copy_n_reordered(&indices, 0, &mut order, 0, tail.len());
    let start = payload.len();
    payload.resize(start + tail.len(), 0);
    for (&index, &byte) in order.iter().zip(tail) {
        payload[start + index as usize] = byte;
    }
    payload
}

fn ac21_aux_literal_page(declared: usize, supplied: usize) -> Vec<u8> {
    ac21_aux_page(declared, supplied, false)
}

fn ac21_aux_page(declared: usize, supplied: usize, stored: bool) -> Vec<u8> {
    use acadrust::io::dwg::compressor_ac21::compress_ac21;
    use acadrust::io::dwg::crc::{
        dwg_ac21_header_crc64, dwg_ac21_mirrored_crc64, dwg_ac21_normal_crc64,
        dwg_ac21_page_checksum,
    };
    use acadrust::io::dwg::decompressor_ac21::decompress_ac21;
    use acadrust::io::dwg::reed_solomon::{
        reed_solomon_decode, reed_solomon_encode, reed_solomon_encode_compact, RS_DATA_PRIM_POLY,
        RS_SYSTEM_PRIM_POLY,
    };

    let mut doc = read_drawing(&legacy_with_aux_values(DISTINCT_COUNTS, EDUCATIONAL_MARK));
    doc.version = DxfVersion::AC1021;
    let mut source = write_drawing(&doc);
    let mut reader = DwgReader::from_stream(Cursor::new(&source));
    let info = reader.read_file_header().unwrap();
    let aux = reader.get_section_buffer(AUX_HEADER, &info).unwrap();
    let section = DwgReader::<Cursor<&Vec<u8>>>::find_section(&info, AUX_HEADER).unwrap();
    let [page] = section.pages.as_slice() else {
        panic!("fixture has one AuxHeader page");
    };
    assert_eq!(section.encoding, 4);
    let &(offset, size) = &info.page_records[&(page.page_number as i32)];
    let start = 0x480 + offset as usize;
    assert!(size >= 255);
    let data = if stored {
        let payload = reed_solomon_encode_compact(&aux[..supplied], 251);
        source[start..start + 255].fill(0xa5);
        source[start..start + payload.len()].copy_from_slice(&payload);
        aux[..supplied].to_vec()
    } else {
        let payload = ac21_literal(&aux[..supplied]);
        reed_solomon_encode(&payload, &mut source[start..start + 255], 1, 251, RS_DATA_PRIM_POLY);
        payload
    };
    // The checksum is that of the page unpacked to its declared length, with
    // zeros for missing bytes; the CRC is that of the data in the page.
    let mut unpacked = aux[..supplied.min(declared)].to_vec();
    unpacked.resize(declared, 0);
    let checksum = u64::from(dwg_ac21_page_checksum(0, &unpacked));
    let crc = dwg_ac21_mirrored_crc64(0, data.len() as u32, &data);

    let mut metadata = info.ac21_metadata.unwrap();
    let &(map_offset, map_size) = &info.page_records[&(metadata.sections_map_id as i32)];
    let map_start = 0x480 + map_offset as usize;
    let old_compressed = metadata.sections_map_size_compressed as usize;
    let old_factor = (old_compressed.next_multiple_of(8)
        * metadata.sections_map_correction_factor as usize).div_ceil(239);
    let mut packed = vec![0_u8; old_factor * 239];
    reed_solomon_decode(&source[map_start..], &mut packed, old_factor, 239);
    let mut map = vec![0_u8; metadata.sections_map_size_uncompressed as usize];
    if old_compressed == map.len() {
        let map_len = map.len();
        map.copy_from_slice(&packed[..map_len]);
    } else {
        decompress_ac21(&packed, 0, old_compressed as u32, &mut map);
    }
    let name: Vec<_> = AUX_HEADER.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    let name_start = map.windows(name.len()).position(|bytes| bytes == name).unwrap();
    if stored {
        map[name_start - 16..name_start - 8].copy_from_slice(&1_u64.to_le_bytes());
    }
    let page_record = name_start + name.len();
    map[page_record + 24..page_record + 32].copy_from_slice(&(declared as u64).to_le_bytes());
    map[page_record + 32..page_record + 40].copy_from_slice(&(data.len() as u64).to_le_bytes());
    map[page_record + 40..page_record + 48].copy_from_slice(&checksum.to_le_bytes());
    map[page_record + 48..page_record + 56].copy_from_slice(&crc.to_le_bytes());

    let packed = compress_ac21(&map);
    let factor = packed.len().next_multiple_of(8).div_ceil(239);
    assert!(packed.len() < map.len() && factor * 255 <= map_size as usize);
    reed_solomon_encode(
        &packed, &mut source[map_start..map_start + factor * 255], factor, 239, RS_SYSTEM_PRIM_POLY,
    );
    metadata.sections_map_size_compressed = packed.len() as u64;
    metadata.sections_map_correction_factor = 1;
    let seed = metadata.sections_map_crc_seed;
    metadata.sections_map_crc_compressed = dwg_ac21_mirrored_crc64(seed, packed.len() as u32, &packed);
    metadata.sections_map_crc_uncompressed = dwg_ac21_mirrored_crc64(seed, map.len() as u32, &map);
    metadata.header_crc64 = dwg_ac21_header_crc64(&metadata.to_bytes());
    let bytes = metadata.to_bytes();
    let mut file_header = [0_u8; 3 * 239];
    reed_solomon_decode(&source[0x80..], &mut file_header, 3, 239);
    let crc = dwg_ac21_normal_crc64(0, bytes.len() as u32, &bytes);
    file_header[16..24].copy_from_slice(&crc.to_le_bytes());
    file_header[24..28].copy_from_slice(&(-(bytes.len() as i32)).to_le_bytes());
    file_header[32..32 + bytes.len()].copy_from_slice(&bytes);
    reed_solomon_encode(
        &file_header, &mut source[0x80..0x80 + 3 * 255], 3, 239, RS_SYSTEM_PRIM_POLY,
    );
    source
}

#[test]
fn ac21_aux_header_keeps_literal_bytes_across_the_declared_end() {
    let (sound, short_declared, long_declared) = (
        ac21_aux_literal_page(123, 123),
        ac21_aux_literal_page(107, 123),
        ac21_aux_literal_page(122, 123),
    );
    let results = [false, true].map(|failsafe| {
        [&sound, &short_declared, &long_declared].map(|source| rewritten_aux_values(source, failsafe))
    });
    assert_eq!(results, [[(DISTINCT_COUNTS, EDUCATIONAL_MARK); 3]; 2]);
}

#[test]
fn ac21_aux_header_defaults_for_a_short_page_in_a_whole_drawing() {
    let with_all_fields = ac21_aux_literal_page(123, 107);
    let short = ac21_aux_literal_page(123, 106);
    for failsafe in [false, true] {
        assert_eq!(rewritten_aux_values(&with_all_fields, failsafe), (DISTINCT_COUNTS, EDUCATIONAL_MARK));
        assert_eq!(rewritten_aux_values(&short, failsafe), (FRESH_COUNTS, 0));
    }
}

#[test]
fn ac21_stored_aux_header_does_not_count_parity_as_section_data() {
    for stored_bytes in [123, 107, 106, 104, 103] {
        let source = ac21_aux_page(123, stored_bytes, true);
        let expected = if stored_bytes >= 107 {
            (DISTINCT_COUNTS, EDUCATIONAL_MARK)
        } else {
            (FRESH_COUNTS, 0)
        };
        for failsafe in [false, true] {
            assert_eq!(
                rewritten_aux_values(&source, failsafe),
                expected,
                "AC1021 stored={stored_bytes} declared=123 failsafe={failsafe}"
            );
        }
    }
}
