//! A DWG summary holds a total editing time and two dates after its eight
//! texts. These tests check what the library writes there for a file it read.

use std::{fs, io::Cursor};

use acadrust::document::SummaryInfo;
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfVersion};

const R2004: &str = "annotative-columns-2004.dwg";
const R2007: &str = "annotative-columns-2007.dwg";
const R2018: &str = "annotative-columns-2018.dwg";

fn fixture(name: &str) -> Vec<u8> {
    fs::read(format!("tests/fixtures/annotative-mtext-columns/{name}")).unwrap()
}

fn read(bytes: &[u8]) -> CadDocument {
    DwgReader::from_stream(Cursor::new(bytes)).read().unwrap()
}

fn summary_section(bytes: &[u8]) -> (Vec<u8>, usize) {
    let mut reader = DwgReader::from_stream(Cursor::new(bytes));
    let header = reader.read_file_header().unwrap();
    let section = reader
        .get_section_buffer("AcDb:SummaryInfo", &header)
        .unwrap();
    let unit_width = if header.version.uses_unicode_text() {
        2
    } else {
        1
    };
    (section, unit_width)
}

fn take_text<'a>(remaining: &mut &'a [u8], unit_width: usize) -> &'a [u8] {
    // Each text's little-endian count is in storage units, not bytes.
    let count = u16::from_le_bytes(remaining[..2].try_into().unwrap());
    let (text, rest) = remaining[2..].split_at(usize::from(count) * unit_width);
    *remaining = rest;
    text
}

fn after_summary_texts(mut remaining: &[u8], unit_width: usize) -> &[u8] {
    for _ in 0..8 {
        take_text(&mut remaining, unit_width);
    }
    remaining
}

fn summary_times(bytes: &[u8]) -> [[u8; 8]; 3] {
    let (section, unit_width) = summary_section(bytes);
    let remaining = after_summary_texts(&section, unit_width);
    std::array::from_fn(|i| remaining[8 * i..8 * (i + 1)].try_into().unwrap())
}

fn original_times(name: &str, input: &[u8]) -> [[u8; 8]; 3] {
    let original = summary_times(input);
    assert!(
        original.iter().all(|time| *time != [0; 8]),
        "{name}: expected three nonzero original times, got {original:02x?}"
    );
    original
}

fn assert_times_preserved(name: &str) {
    let input = fixture(name);
    let original = original_times(name, &input);
    let output = DwgWriter::write_to_vec(&read(&input)).unwrap();
    let written = summary_times(&output);
    assert_eq!(
        written, original,
        "{name}: summary editing time, creation date, and last-save date"
    );
}

#[test]
fn annotative_columns_2004_keeps_summary_times() {
    assert_times_preserved(R2004);
}

#[test]
fn annotative_columns_2007_keeps_summary_times() {
    assert_times_preserved(R2007);
}

#[test]
fn annotative_columns_2018_keeps_summary_times() {
    assert_times_preserved(R2018);
}

fn assert_times_independent_of_header(name: &str) {
    let input = fixture(name);
    let original = original_times(name, &input);
    let mut doc = read(&input);
    let changed = [0.5, 2_460_000.25, 2_460_001.75];
    let [editing, creation, update] = changed;
    doc.header.total_editing_time = editing;
    doc.header.create_date_julian = creation;
    doc.header.universal_create_date_julian = creation;
    doc.header.update_date_julian = update;
    doc.header.universal_update_date_julian = update;

    let output = DwgWriter::write_to_vec(&doc).unwrap();
    assert_eq!(
        summary_times(&output),
        original,
        "{name}: rewriting with different header times"
    );

    // Verify that all three stored header times now differ from the summary
    // times before testing that another read and write keeps the summary.
    let reopened = read(&output);
    assert_eq!(
        [
            reopened.header.total_editing_time,
            reopened.header.universal_create_date_julian,
            reopened.header.universal_update_date_julian,
        ],
        changed,
        "{name}: reopened header must contain all three changed times"
    );
    let output = DwgWriter::write_to_vec(&reopened).unwrap();
    assert_eq!(
        summary_times(&output),
        original,
        "{name}: reopening and rewriting with different header times"
    );
}

#[test]
fn annotative_columns_2004_summary_times_are_independent_of_header() {
    assert_times_independent_of_header(R2004);
}

#[test]
fn annotative_columns_2007_summary_times_are_independent_of_header() {
    assert_times_independent_of_header(R2007);
}

#[test]
fn annotative_columns_2018_summary_times_are_independent_of_header() {
    assert_times_independent_of_header(R2018);
}

fn assert_conversion_preserves_times(name: &str, target: DxfVersion) {
    let input = fixture(name);
    let original = original_times(name, &input);
    let mut doc = read(&input);
    doc.version = target;
    let output = DwgWriter::write_to_vec(&doc).unwrap();
    assert_eq!(
        &output[..6],
        target.as_str().as_bytes(),
        "{name}: output format"
    );
    assert_eq!(
        summary_times(&output),
        original,
        "{name}: summary times after conversion to {target:?}"
    );
}

#[test]
fn annotative_columns_2004_keeps_summary_times_when_written_as_2007() {
    assert_conversion_preserves_times(R2004, DxfVersion::AC1021);
}

#[test]
fn annotative_columns_2007_keeps_summary_times_when_written_as_2004() {
    assert_conversion_preserves_times(R2007, DxfVersion::AC1018);
}

#[test]
fn new_drawing_writes_zero_summary_times() {
    for version in [DxfVersion::AC1018, DxfVersion::AC1021, DxfVersion::AC1032] {
        let mut doc = CadDocument::with_version(version);
        let output = DwgWriter::write_to_vec(&doc).unwrap();
        assert_eq!(summary_times(&output), [[0; 8]; 3], "{version:?}");

        // Header times are independent of the three fields in the summary.
        doc.header.total_editing_time = 0.5;
        doc.header.create_date_julian = 2_460_000.25;
        doc.header.update_date_julian = 2_460_001.75;
        let output = DwgWriter::write_to_vec(&doc).unwrap();
        assert_eq!(
            summary_times(&output),
            [[0; 8]; 3],
            "{version:?} with header times"
        );
    }
}

fn texts(info: &SummaryInfo) -> [&str; 8] {
    [
        &info.title,
        &info.subject,
        &info.author,
        &info.keywords,
        &info.comments,
        &info.last_saved_by,
        &info.revision_number,
        &info.hyperlink_base,
    ]
}

fn assert_metadata_preserved(name: &str, drawing: &CadDocument, output: &[u8]) {
    let reopened = read(output);
    assert_eq!(
        texts(&reopened.summary_info),
        texts(&drawing.summary_info),
        "{name}: summary texts"
    );
    assert_eq!(
        reopened.summary_info.custom_properties, drawing.summary_info.custom_properties,
        "{name}: summary custom properties"
    );
}

#[test]
fn annotative_columns_keep_original_summary_metadata() {
    for name in [R2004, R2007, R2018] {
        let doc = read(&fixture(name));
        let output = DwgWriter::write_to_vec(&doc).unwrap();
        assert_metadata_preserved(name, &doc, &output);
    }
}

fn populate_summary(summary: &mut SummaryInfo) {
    summary.title = "Column drawing".into();
    summary.subject = "Text layout".into();
    summary.author = "Drafting desk".into();
    summary.keywords = "columns, text".into();
    summary.comments = "Résumé of the layout".into();
    summary.last_saved_by = "Editorial desk".into();
    summary.revision_number = "R3".into();
    summary.hyperlink_base = "https://example.org/drawings/".into();
    summary.custom_properties = vec![
        ("Paper".into(), "A4".into()),
        ("Status".into(), "Draft".into()),
    ];
}

fn assert_stored_properties(name: &str, output: &[u8], expected: &[(String, String)]) {
    let (section, unit_width) = summary_section(output);
    // The property count and pairs immediately follow the three time fields.
    let mut properties = &after_summary_texts(&section, unit_width)[24..];
    let count = u16::from_le_bytes(properties[..2].try_into().unwrap());
    properties = &properties[2..];
    assert_eq!(
        usize::from(count),
        expected.len(),
        "{name}: stored property count"
    );
    for (key, value) in expected {
        for text in [key, value] {
            let stored = take_text(&mut properties, unit_width);
            let matches = if unit_width == 2 {
                text.encode_utf16()
                    .chain([0])
                    .flat_map(u16::to_le_bytes)
                    .eq(stored.iter().copied())
            } else {
                // The test's property names and values use only ASCII.
                text.bytes().chain([0]).eq(stored.iter().copied())
            };
            assert!(
                matches,
                "{name}: expected stored property text {text:?}, got {stored:02x?}"
            );
        }
    }
}

#[test]
fn populated_summary_keeps_every_text_and_custom_property() {
    // The fixtures have only last_saved_by filled and no custom properties.
    for name in [R2004, R2007, R2018] {
        let mut doc = read(&fixture(name));
        populate_summary(&mut doc.summary_info);
        let output = DwgWriter::write_to_vec(&doc).unwrap();
        assert_stored_properties(name, &output, &doc.summary_info.custom_properties);
        assert_metadata_preserved(name, &doc, &output);
    }
}

#[test]
fn editing_summary_metadata_keeps_summary_times() {
    for name in [R2004, R2007, R2018] {
        let input = fixture(name);
        let original = original_times(name, &input);
        let mut doc = read(&input);
        populate_summary(&mut doc.summary_info);
        let output = DwgWriter::write_to_vec(&doc).unwrap();
        assert_eq!(
            summary_times(&output),
            original,
            "{name}: summary times after editing texts and properties"
        );
    }
}
