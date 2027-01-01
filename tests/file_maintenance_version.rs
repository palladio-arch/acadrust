//! From AC1018 on, the DWG file header stores maintenance versions at four
//! places: bytes at 0x0B and 0x12, and little-endian long words at 0x3C and 0x40.
//! These tests distinguish the original file's release from the writer's
//! release and inspect how the original release affects framed MTEXT.

use std::io::Cursor;

use acadrust::entities::{AttributeDefinition, MTextFlag};
use acadrust::io::dwg::crc::{crc16, CRC16_SEED};
use acadrust::io::dwg::dwg_stream_readers::{
    handle_reader::read_handles,
    merged_reader::DwgMergedReader,
    object_reader::{common, entities::read_attribute_definition, DwgObjectReader},
};
use acadrust::io::dwg::dwg_version::DwgVersion;
use acadrust::io::dwg::file_headers::file_header_ac18::DwgFileHeaderWriterAC18;
use acadrust::tables::BlockRecord;
use acadrust::{
    CadDocument, Color, DwgReader, DwgWriter, DxfVersion, EntityType, Handle, MText, Vector3,
};

use DxfVersion::{AC1018, AC1021, AC1024, AC1027, AC1032};

const COLUMNS_2004: &[u8] =
    include_bytes!("fixtures/annotative-mtext-columns/annotative-columns-2004.dwg");
const COLUMNS_2007: &[u8] =
    include_bytes!("fixtures/annotative-mtext-columns/annotative-columns-2007.dwg");
const INLINE_GROUP: &[u8] = include_bytes!("fixtures/associative/r2010-v2-inline-group.dwg");
const DIMASSOC: &[u8] = include_bytes!("fixtures/associative/dimassoc-perpendicular.dwg");
const ANNOTATIVE_2018: &[u8] = include_bytes!("fixtures/issue177/annotative_2018.dwg");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Head {
    at_0b: u8,
    at_12: u8,
    at_3c: u32,
    at_40: u32,
}

fn head(at_0b: u8, at_12: u8, at_3c: u32, at_40: u32) -> Head {
    Head {
        at_0b,
        at_12,
        at_3c,
        at_40,
    }
}

fn stored_head(bytes: &[u8]) -> Head {
    head(
        bytes[0x0b],
        bytes[0x12],
        u32::from_le_bytes(bytes[0x3c..0x40].try_into().unwrap()),
        u32::from_le_bytes(bytes[0x40..0x44].try_into().unwrap()),
    )
}

fn check_version(bytes: &[u8], version: DxfVersion) {
    assert_eq!(
        &bytes[..6],
        version.as_str().as_bytes(),
        "DWG version signature"
    );
}

fn patched_head(source: &[u8], expected: Head) -> Vec<u8> {
    let mut bytes = source.to_vec();
    bytes[0x0b] = expected.at_0b;
    bytes[0x12] = expected.at_12;
    bytes[0x3c..0x40].copy_from_slice(&expected.at_3c.to_le_bytes());
    bytes[0x40..0x44].copy_from_slice(&expected.at_40.to_le_bytes());
    assert_eq!(stored_head(&bytes), expected, "patched source header");
    for range in [0..0x0b, 0x0c..0x12, 0x13..0x3c, 0x44..bytes.len()] {
        assert_eq!(
            &bytes[range.clone()],
            &source[range],
            "unpatched source bytes"
        );
    }
    bytes
}

fn read(bytes: &[u8]) -> CadDocument {
    DwgReader::from_stream(Cursor::new(bytes))
        .read()
        .expect("read DWG")
}

fn write(doc: &CadDocument) -> Vec<u8> {
    let bytes = DwgWriter::write_to_vec(doc).expect("write DWG");
    check_version(&bytes, doc.version);
    bytes
}

fn rewrite(source: &[u8], version: DxfVersion) -> Vec<u8> {
    check_version(source, version);
    let doc = read(source);
    assert_eq!(doc.version, version);
    write(&doc)
}

fn assert_head(bytes: &[u8], expected: Head) {
    let actual = stored_head(bytes);
    println!("written header {actual:?}; expected {expected:?}");
    assert_eq!(actual, expected, "maintenance versions in the written file");
}

fn check_patched_header(source: &[u8], version: DxfVersion, input: Head) {
    let source = patched_head(source, input);
    let origin = Origin::File(version, stored_head(&source));
    assert_head(&rewrite(&source, version), expected_header(version, origin));
}

#[test]
fn control_r2010_inline_group_original_header() {
    let source = stored_head(INLINE_GROUP);
    assert_eq!(source, head(30, 30, 0, 0));
    assert_head(
        &rewrite(INLINE_GROUP, AC1024),
        expected_header(AC1024, Origin::File(AC1024, source)),
    );
}

#[test]
fn annotative_columns_2004_keeps_original_release_and_stamps_saver() {
    check_patched_header(
        COLUMNS_2004,
        AC1018,
        head(104, 83, 0x0001_2345, 0x0123_4567),
    );
}

#[test]
fn annotative_columns_2007_keeps_original_release_and_stamps_saver() {
    check_patched_header(
        COLUMNS_2007,
        AC1021,
        head(50, 81, 0x0002_1234, 0x0234_5678),
    );
}

#[test]
fn r2010_inline_group_keeps_maintenance_four_and_stamps_saver() {
    check_patched_header(
        INLINE_GROUP,
        AC1024,
        head(4, 82, 0x0003_1234, 0x0345_6789),
    );
}

#[test]
fn dimassoc_perpendicular_keeps_maintenance_four_and_stamps_saver() {
    check_patched_header(DIMASSOC, AC1027, head(4, 84, 0x0004_1234, 0x0456_789a));
}

#[test]
fn annotative_2018_keeps_original_release_and_stamps_saver() {
    check_patched_header(
        ANNOTATIVE_2018,
        AC1032,
        head(23, 85, 0x0005_1234, 0x0567_89ab),
    );
}

#[test]
fn control_dimassoc_perpendicular_stamps_saver_over_zero() {
    let source = patched_head(DIMASSOC, head(19, 0, 0x0006_1234, 0x0678_9abc));
    check_saver_byte(&source, AC1027);
}

#[test]
fn control_annotative_columns_2004_stamps_saver_over_255() {
    assert_eq!(stored_head(COLUMNS_2004), head(104, 255, 0, 0));
    check_saver_byte(COLUMNS_2004, AC1018);
}

#[test]
fn annotative_columns_2007_stamps_saver_over_255() {
    assert_eq!(stored_head(COLUMNS_2007), head(50, 255, 0, 0));
    check_saver_byte(COLUMNS_2007, AC1021);
}

#[test]
fn control_dimassoc_perpendicular_stamps_saver_over_255() {
    assert_eq!(stored_head(DIMASSOC), head(125, 255, 0, 0));
    check_saver_byte(DIMASSOC, AC1027);
}

fn check_saver_byte(source: &[u8], version: DxfVersion) {
    let input = stored_head(source);
    let expected = expected_header(version, Origin::File(version, input)).at_12;
    let actual = stored_head(&rewrite(source, version)).at_12;
    println!("0x12: {} in source, {actual} written, {expected} expected", input.at_12);
    assert_eq!(actual, expected, "written byte at 0x12");
}

fn declared_source(version: DxfVersion, maintenance: u8) -> CadDocument {
    // No input file: exercise only the source version and release supplied by the caller.
    let mut doc = CadDocument::with_version(version);
    doc.dwg_source_version = Some(version);
    doc.maintenance_version = maintenance;
    doc
}

fn assert_maintenance_byte(doc: &CadDocument, expected: u8) {
    let actual = stored_head(&write(doc)).at_0b;
    println!("0x0B: {actual} written; {expected} expected");
    assert_eq!(actual, expected, "written byte at 0x0B");
}

#[test]
fn declared_ac1024_source_keeps_maintenance_four() {
    let doc = declared_source(AC1024, 4);
    assert_maintenance_byte(&doc, doc.maintenance_version);
}

#[test]
fn declared_ac1027_source_keeps_maintenance_four() {
    let doc = declared_source(AC1027, 4);
    assert_maintenance_byte(&doc, doc.maintenance_version);
}

#[test]
fn control_declared_ac1024_source_uses_fixed_byte_at_three() {
    check_fallback_layout(AC1024, 30);
}

#[test]
fn control_declared_ac1027_source_uses_fixed_byte_at_three() {
    check_fallback_layout(AC1027, 29);
}

fn check_fallback_layout(version: DxfVersion, release: u8) {
    let expected = read(&write(&CadDocument::with_version(version)));
    let written = write(&declared_source(version, 3));
    let actual = stored_head(&written).at_0b;
    println!("{version:?} at 3: wrote {actual} at 0x0B; expected {release}");
    assert_eq!(actual, release, "written byte at 0x0B");
    let decoded = DwgReader::from_stream(Cursor::new(&written)).read();
    let decoded = decoded.unwrap_or_else(|error| {
        panic!("{version:?}: header layout disagrees with written release {actual}: {error}")
    });
    assert_eq!(
        decoded.header, expected.header,
        "header variables at release {actual}"
    );
    println!("{version:?} at 3: reopened with the fresh drawing's header variables");
}

#[test]
fn annotative_2018_keeps_caller_edited_maintenance_byte() {
    assert_eq!(stored_head(ANNOTATIVE_2018).at_0b, 0);
    let mut doc = read(ANNOTATIVE_2018);
    doc.maintenance_version = 43;
    assert_maintenance_byte(&doc, 43);
}

#[test]
fn control_fresh_documents_use_format_defaults() {
    for version in FORMATS {
        println!("fresh {version:?}");
        assert_head(
            &write(&CadDocument::with_version(version)),
            expected_header(version, Origin::New),
        );
    }
}

#[test]
fn ac1021_same_format_declared_source_keeps_release_and_stamps_saver() {
    let mut sweep = Sweep::default();
    for release in [1, 0, 50] {
        let written = write(&declared_source(AC1021, release));
        sweep.check(
            format_args!("AC1021 declared release {release}"),
            stored_head(&written),
            expected_header(AC1021, Origin::Declared(AC1021, release)),
        );
        assert_eq!(read(&written).maintenance_version, release);
    }
    sweep.finish("AC1021 declared releases");
}

#[test]
fn control_ac1021_fresh_and_converted_declared_sources_use_fixed_release() {
    for (source, release) in [(None, 0), (Some(AC1018), 1)] {
        let mut doc = CadDocument::with_version(AC1021);
        doc.dwg_source_version = source;
        doc.maintenance_version = release;
        let written = write(&doc);
        let origin = source.map_or(Origin::New, |version| Origin::Declared(version, release));
        assert_head(&written, expected_header(AC1021, origin));
        assert_eq!(read(&written).maintenance_version, 25);
    }
}

fn conversion_source(version: DxfVersion, maintenance: u8) -> CadDocument {
    let generated = write(&CadDocument::with_version(version));
    let source = patched_head(&generated, head(maintenance, 73, 0x0007_1234, 0x0789_abcd));
    read(&source)
}

#[test]
fn control_ac1032_to_ac1027_uses_exact_target_format_defaults() {
    let mut doc = conversion_source(AC1032, 37);
    doc.version = AC1027;
    let written = write(&doc);
    assert_head(
        &written,
        stored_head(&write(&CadDocument::with_version(AC1027))),
    );
    assert_eq!(read(&written).version, AC1027);
}

#[test]
fn control_ac1021_to_ac1032_uses_target_container_defaults_and_frame_layout() {
    let mut doc = conversion_source(AC1021, 50);
    doc.version = AC1032;
    let handle = add_text(&mut doc, frame());
    let written = write(&doc);
    assert_head(
        &written,
        stored_head(&write(&CadDocument::with_version(AC1032))),
    );
    assert_eq!(read(&written).version, AC1032);
    let actual = stored_text(&written, AC1032, handle);
    println!("converted AC1032 frame: {actual:?}");
    assert_eq!(actual, (FRAME, Some(FILL)));
}

const VALUE: &str = "Maintenance version frame";
const FRAME: i32 = 0x10;
type Fill = (f64, Color, i32);
const FILL: Fill = (
    2.25,
    Color::Rgb { r: 31, g: 79, b: 127 },
    0x0200_0080,
);
const DEFAULT_FILL: Fill = (1.5, Color::ByLayer, 0);

fn set_fill(text: &mut MText) {
    (text.background_scale, text.background_color, text.background_transparency) = FILL;
}

fn frame() -> MText {
    let mut text = MText::with_value(VALUE, Vector3::new(12.0, 23.0, 4.0));
    text.background_fill_flags = FRAME;
    text.height = 2.5;
    text.rectangle_width = 40.0;
    // For this AC1032 text, only the annotative bit follows the background block.
    text.is_annotative = true;
    set_fill(&mut text);
    text
}

fn add_text(doc: &mut CadDocument, text: MText) -> Handle {
    doc.add_entity(EntityType::MText(Box::new(text))).unwrap()
}

fn object_record(bytes: &[u8], version: DxfVersion, handle: Handle, kind: i16) -> DwgMergedReader {
    check_version(bytes, version);
    let mut file = DwgReader::from_stream(Cursor::new(bytes));
    let header = file.read_file_header().unwrap();
    let handles =
        read_handles(&file.get_section_buffer("AcDb:Handles", &header).unwrap()).unwrap();
    let objects = DwgObjectReader::new(
        file.get_section_buffer("AcDb:AcDbObjects", &header).unwrap(),
        version,
        handles,
    )
    .unwrap();
    let offset = objects
        .offset_for(handle.value())
        .expect("handle in written DWG");
    let (code, mut bits) = objects.read_record_at(offset as usize).unwrap();
    assert_eq!(code, kind, "object type in written DWG");
    let entity = objects.read_common_entity_data(&mut bits, code);
    assert_eq!(entity.common.handle, handle.value());
    bits
}

fn before_text_background(bits: &mut DwgMergedReader, value: &str) {
    for _ in 0..3 {
        bits.read_3bit_double(); // insertion, extrusion, x axis
    }
    for _ in 0..3 {
        bits.read_bit_double(); // rectangle width and height, text height
    }
    bits.read_bit_short(); // attachment
    bits.read_bit_short(); // drawing direction
    bits.read_bit_double(); // extents height
    bits.read_bit_double(); // extents width
    assert_eq!(bits.read_variable_text(), value);
    bits.read_handle(); // style
    bits.read_bit_short(); // line spacing style
    bits.read_bit_double(); // line spacing factor
    assert!(!bits.read_bit(), "reserved bit before background flags");
}

fn stored_text(bytes: &[u8], version: DxfVersion, handle: Handle) -> (i32, Option<Fill>) {
    stored_text_with_value(bytes, version, handle, VALUE)
}

fn stored_text_with_value(
    bytes: &[u8],
    version: DxfVersion,
    handle: Handle,
    value: &str,
) -> (i32, Option<Fill>) {
    let mut bits = object_record(bytes, version, handle, common::OBJ_MTEXT);
    before_text_background(&mut bits, value);
    let flags = bits.read_bit_long();

    // Inspect the record boundary rather than asking the MTEXT reader, which
    // accepts both layouts. These examples have no column tail.
    let tail_bits = if version == AC1032 { 1 } else { 0 };
    let fill = (bits.main_remaining_bits() > tail_bits).then(|| {
        (
            bits.read_bit_double(),
            bits.read_cm_color(),
            bits.read_bit_long(),
        )
    });
    if version == AC1032 {
        assert!(!bits.read_bit(), "annotative bit after the background block");
    }
    assert_eq!(bits.main_remaining_bits(), 0, "end of MTEXT main stream");
    bits.check_error().expect("MTEXT bits");
    (flags, fill)
}

fn decoded_text(doc: &CadDocument, handle: Handle) -> &MText {
    let Some(EntityType::MText(text)) = doc.get_entity(handle) else {
        panic!("MTEXT {handle:?} missing after reading written DWG");
    };
    text
}

fn text_fill(text: &MText) -> Fill {
    (
        text.background_scale,
        text.background_color,
        text.background_transparency,
    )
}

fn assert_decoded_frame(doc: &CadDocument, handle: Handle, fill: Option<Fill>) {
    let text = decoded_text(doc, handle);
    assert_eq!(text.value, VALUE);
    assert_eq!(text.background_fill_flags, FRAME);
    assert_eq!(text.frame_fill_properties, fill.is_some());
    assert_eq!(text_fill(text), fill.unwrap_or(DEFAULT_FILL));
}

fn frame_case(original_word: u32, saved_by_word: u32, expected_fill: Option<Fill>) {
    assert_eq!(stored_head(ANNOTATIVE_2018), head(0, 0, 427, 427));
    let source = patched_head(ANNOTATIVE_2018, head(0, 0, original_word, saved_by_word));
    assert_eq!(&source[..0x3c], &ANNOTATIVE_2018[..0x3c]);
    let source_head = stored_head(&source);
    let source_words = (source_head.at_3c, source_head.at_40);
    let expected_head = expected_header(AC1032, Origin::File(AC1032, source_head));
    let expected_words = (expected_head.at_3c, expected_head.at_40);
    let mut doc = read(&source);
    let handle = add_text(&mut doc, frame());
    let written = write(&doc);
    let actual_head = stored_head(&written);
    let actual_words = (actual_head.at_3c, actual_head.at_40);
    let (flags, actual_fill) = stored_text(&written, AC1032, handle);
    assert_eq!(flags, FRAME, "written MTEXT flags: frame, no fill");
    assert_decoded_frame(&read(&written), handle, actual_fill);
    println!(
        "0x3C/0x40: {actual_words:?} written, source {source_words:?}, expected {expected_words:?}; \
         MTEXT payload: {actual_fill:?} written, expected {expected_fill:?}"
    );
    // Finish both observations on the same write, even when both differ.
    assert_eq!(
        (actual_words, actual_fill),
        (expected_words, expected_fill),
        "written (words at 0x3C and 0x40, MTEXT fill payload)",
    );
}

#[test]
fn control_annotative_2018_frame_words_zero_zero() {
    frame_case(0, 0, None);
}

#[test]
fn annotative_2018_frame_words_one_one_without_payload() {
    frame_case(1, 1, None);
}

#[test]
fn annotative_2018_frame_words_two_two_with_payload() {
    frame_case(2, 2, Some(FILL));
}

#[test]
fn annotative_2018_frame_words_427_427_with_payload() {
    frame_case(427, 427, Some(FILL));
}

#[test]
fn annotative_2018_frame_words_one_427_without_payload() {
    frame_case(1, 427, None);
}

#[test]
fn annotative_2018_frame_words_427_one_with_payload() {
    frame_case(427, 1, Some(FILL));
}

/// A drawing read from a file with zero at 0x3C, by which a frame added to it
/// is written without fill properties: a source for a test of the short form.
fn short_form_seed() -> CadDocument {
    let fresh = write(&CadDocument::with_version(AC1032));
    read(&patched_head(&fresh, head(0, 0, 0, 0)))
}

fn generated_frame(with_payload: bool) -> (Vec<u8>, Handle) {
    let mut doc = short_form_seed();
    let handle = add_text(&mut doc, frame());
    let handles = [handle];
    let payloads = if with_payload { handles.as_slice() } else { &[] };
    (frame_seed(&mut doc, payloads), handle)
}

fn frame_seed(doc: &mut CadDocument, long_frames: &[Handle]) -> Vec<u8> {
    // Generate a valid payload as part of a filled text, then clear just its
    // fill flag in the encoded object. A source for a test of writing the
    // long form must not rely on the writer choosing that form for new text.
    for &handle in long_frames {
        let Some(EntityType::MText(text)) = doc.get_entity_mut(handle) else {
            panic!("missing seeded frame");
        };
        text.background_fill_flags = FRAME | 1;
    }
    let bytes = write(doc);
    if long_frames.is_empty() {
        return bytes;
    }
    let mut reader = DwgReader::from_stream(Cursor::new(&bytes));
    let header = reader.read_file_header().unwrap();
    let map = reader.get_section_buffer("AcDb:Handles", &header).unwrap();
    let mut objects = reader.get_section_buffer("AcDb:AcDbObjects", &header).unwrap();
    let records = DwgObjectReader::new(objects.clone(), AC1032, read_handles(&map).unwrap()).unwrap();
    for &handle in long_frames {
        let offset = records.offset_for(handle.value()).unwrap() as usize;
        let (code, mut bits) = records.read_record_at(offset).unwrap();
        assert_eq!(code, common::OBJ_MTEXT);
        records.read_common_entity_data(&mut bits, code);
        before_text_background(&mut bits, VALUE);
        let flags = bits.position_in_bits() as usize;
        assert_eq!(bits.read_bit_long(), FRAME | 1);
        assert_eq!(bits.position_in_bits() as usize - flags, 10);
        // These small AC1032 records have one size word, followed by a
        // variable-length handle-bit count. The merged record follows.
        let size = u16::from_le_bytes(objects[offset..offset + 2].try_into().unwrap()) as usize;
        assert!(size < 0x8000);
        let merged = offset + 3 + objects[offset + 2..].iter().take_while(|b| **b & 0x80 != 0).count();
        let bit = merged * 8 + flags + 9;
        let mask = 0x80 >> (bit % 8);
        assert_ne!(objects[bit / 8] & mask, 0);
        objects[bit / 8] &= !mask;
        let crc_at = merged + size;
        let checksum = crc16(CRC16_SEED, &objects[offset..crc_at]);
        objects[crc_at..crc_at + 2].copy_from_slice(&checksum.to_le_bytes());
    }
    let mut output = Cursor::new(Vec::new());
    let mut container = DwgFileHeaderWriterAC18::new(AC1032, 0, &mut output).unwrap();
    container.set_code_page(header.code_page);
    for section in ["AcDb:Header", "AcDb:Classes"] {
        let data = reader.get_section_buffer(section, &header).unwrap();
        container.add_section(&mut output, section, &data, true, 0x7400).unwrap();
    }
    container.add_section(&mut output, "AcDb:AcDbObjects", &objects, true, 0x7400).unwrap();
    container.add_section(&mut output, "AcDb:Handles", &map, true, 0x7400).unwrap();
    container.write_file(&mut output).unwrap();
    output.into_inner()
}

fn fresh_frame() -> (Vec<u8>, Handle) {
    let mut doc = CadDocument::with_version(AC1032);
    let handle = add_text(&mut doc, frame());
    (write(&doc), handle)
}

#[test]
fn control_fresh_ac1032_frame_writes_its_fill_properties() {
    let (written, handle) = fresh_frame();
    assert_eq!(stored_text(&written, AC1032, handle), (FRAME, Some(FILL)));
    assert_decoded_frame(&read(&written), handle, Some(FILL));
    println!("fresh frame: flags {FRAME:#x}, payload and decoded values are the text's own");
}

#[test]
fn generated_ac1032_frame_read_without_payload_stays_short_at_two() {
    let (generated, handle) = generated_frame(false);
    let source = patched_head(&generated, head(0, 0, 2, 0));
    assert_eq!(
        stored_text(&source, AC1032, handle),
        (FRAME, None),
        "source MTEXT bytes"
    );
    let doc = read(&source);
    assert_decoded_frame(&doc, handle, None);
    // Do not edit or replace the existing entity: those operations can
    // discard the original record and make it indistinguishable from new text.
    let written = write(&doc);
    let header = stored_head(&written);
    let actual = ((header.at_3c, header.at_40), stored_text(&written, AC1032, handle));
    let expected = ((2, 0), (FRAME, None));
    println!("rewritten existing short frame: {actual:?}; expected {expected:?}");
    assert_eq!(actual, expected, "written words and existing short MTEXT");
    assert_decoded_frame(&read(&written), handle, None);
}

#[test]
fn generated_ac1032_long_frame_at_427_keeps_original_word_and_payload() {
    let (generated, handle) = generated_frame(true);
    let source = patched_head(&generated, head(0, 0, 427, 427));
    assert_eq!(
        stored_text(&source, AC1032, handle),
        (FRAME, Some(FILL)),
        "source MTEXT bytes"
    );
    let doc = read(&source);
    assert_decoded_frame(&doc, handle, Some(FILL));
    let written = write(&doc);
    let header = stored_head(&written);
    let actual = (
        (header.at_3c, header.at_40),
        stored_text(&written, AC1032, handle),
    );
    let expected = ((427, 0), (FRAME, Some(FILL)));
    let retained = decoded_text(&doc, handle);
    println!(
        "untouched AC1032 long frame: {actual:?} written; {expected:?} expected; \
         after writing, the source document still has flag {} and {:?}",
        retained.frame_fill_properties,
        text_fill(retained),
    );
    assert_decoded_frame(&doc, handle, Some(FILL));
    assert_eq!(
        actual, expected,
        "written words and existing MTEXT fill properties"
    );
    assert_decoded_frame(&read(&written), handle, Some(FILL));
}

#[test]
fn control_annotative_2018_frame_with_fill_keeps_payload_below_two() {
    let source = patched_head(ANNOTATIVE_2018, head(0, 0, 1, 0));
    let mut doc = read(&source);
    let mut text = frame();
    text.background_fill_flags |= 1;
    let handle = add_text(&mut doc, text);
    let actual = stored_text(&write(&doc), AC1032, handle);
    println!("frame with fill: {actual:?}");
    assert_eq!(actual, (FRAME | 1, Some(FILL)));
}

#[test]
fn control_dimassoc_perpendicular_frame_has_no_payload_before_ac1032() {
    let source = patched_head(DIMASSOC, head(125, 255, 427, 1));
    let mut doc = read(&source);
    let handle = add_text(&mut doc, frame());
    let actual = stored_text(&write(&doc), AC1027, handle);
    println!("AC1027 frame with source word 427: {actual:?}");
    assert_eq!(actual, (FRAME, None));
}

#[test]
fn control_annotative_2018_frame_embedded_in_attribute_keeps_payload_below_two() {
    let source = patched_head(ANNOTATIVE_2018, head(0, 0, 1, 0));
    let mut doc = read(&source);
    let mut block = BlockRecord::new("EmbeddedFrame");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let mut attribute = AttributeDefinition::new("NOTE".into(), "Note".into(), VALUE.into());
    attribute.common.owner_handle = block.handle;
    doc.block_records.add(block).unwrap();
    attribute.is_multiline = true;
    attribute.mtext_flag = MTextFlag::ConstantMultiLine;
    attribute.embedded_mtext = Some(Box::new(frame()));
    let handle = doc.add_entity(EntityType::AttributeDefinition(Box::new(attribute))).unwrap();
    let written = write(&doc);
    let mut bits = object_record(&written, AC1032, handle, common::OBJ_ATTDEF);
    let attr = read_attribute_definition(
        &mut bits,
        DwgVersion::from_dxf_version(AC1032).unwrap(),
        AC1032,
    );
    assert_eq!(attr.tag, "NOTE");
    assert_eq!(attr.prompt, "Note");
    assert_eq!(bits.main_remaining_bits(), 0, "end of attribute record");
    bits.check_error().expect("attribute bits");
    let text = attr.embedded_mtext.expect("embedded MTEXT in attribute record");
    assert_eq!(text.value, VALUE);
    let actual = (
        text.background_flags,
        (
            text.background_scale,
            text.background_color,
            text.background_transparency,
        ),
    );
    println!("embedded frame: {actual:?}");
    assert_eq!(actual, (FRAME, FILL));
}

#[derive(Default)]
struct Sweep {
    cases: usize,
    failures: Vec<String>,
}

impl Sweep {
    fn check<T: std::fmt::Debug + PartialEq>(
        &mut self,
        case: std::fmt::Arguments<'_>,
        written: T,
        expected: T,
    ) {
        self.cases += 1;
        if written != expected {
            self.failures
                .push(format!("{case}: written {written:?}; expected {expected:?}"));
        }
    }

    fn finish(self, name: &str) {
        let count = self.failures.len();
        println!("{name}: {} cases, {count} failed", self.cases);
        assert!(
            self.failures.is_empty(),
            "{name}: {} of {} cases failed\n{}",
            count,
            self.cases,
            self.failures.join("\n"),
        );
    }
}

const FORMATS: [DxfVersion; 5] = [AC1018, AC1021, AC1024, AC1027, AC1032];

#[derive(Clone, Copy)]
enum Origin {
    File(DxfVersion, Head),
    Declared(DxfVersion, u8),
    New,
}

fn fixed_release(version: DxfVersion) -> u8 {
    match version {
        AC1018 | AC1032 => 0,
        AC1021 => 25,
        AC1024 => 30,
        AC1027 => 29,
        _ => panic!("format outside the sweep"),
    }
}

/// The long word that this library gives a file it makes new or converts, at
/// 0x3C and at 0x40.
fn fixed_word(version: DxfVersion) -> u32 {
    if version == AC1032 { 328 } else { 0 }
}

fn expected_header(version: DxfVersion, origin: Origin) -> Head {
    let fixed = fixed_release(version);
    let (source_release, read_places) = match origin {
        Origin::File(source, stored) if source == version => (stored.at_0b, Some(stored)),
        Origin::Declared(source, release) if source == version => (release, None),
        _ => (fixed, None),
    };
    // Only these formats use the maintenance byte to lay out Header and Classes.
    let release = if matches!(version, AC1024 | AC1027) && source_release <= 3 {
        fixed
    } else {
        source_release
    };
    // The saver byte identifies this writer, regardless of the source. The
    // saver word is zero beside a word that was read.
    let (original_word, saver_word) = read_places
        .map_or((fixed_word(version), fixed_word(version)), |stored| (stored.at_3c, 0));
    head(release, fixed, original_word, saver_word)
}

const BYTE_CASES: [u8; 6] = [0, 1, 3, 4, 197, 255];
const DWORD_CASES: [u32; 4] = [0, 1, 2, 0x0123_4567];

fn header_inputs() -> impl Iterator<Item = (&'static str, Head)> {
    let distinct = head(73, 97, 0x10003, 0x20004);
    BYTE_CASES
        .into_iter()
        .map(move |b| ("0x0B", Head { at_0b: b, ..distinct }))
        .chain(BYTE_CASES.into_iter().map(move |b| ("0x12", Head { at_12: b, ..distinct })))
        .chain(DWORD_CASES.into_iter().map(move |w| ("0x3C", Head { at_3c: w, ..distinct })))
        .chain(DWORD_CASES.into_iter().map(move |w| ("0x40", Head { at_40: w, ..distinct })))
}

#[test]
fn header_rules_across_formats_values_and_origins() {
    let mut sweep = Sweep::default();
    for source in FORMATS {
        let fresh = write(&CadDocument::with_version(source));
        sweep.check(
            format_args!("{source:?} new; all four places"),
            stored_head(&fresh),
            expected_header(source, Origin::New),
        );

        for release in BYTE_CASES {
            let doc = declared_source(source, release);
            sweep.check(
                format_args!("{source:?} declared, 0x0B={release}; no stored header"),
                stored_head(&write(&doc)),
                expected_header(source, Origin::Declared(source, release)),
            );
        }

        for (place, input) in header_inputs() {
            if matches!(source, AC1024 | AC1027) && input.at_0b <= 3 {
                // A header edit alone cannot make a valid low-release file:
                // its Header and Classes still contain the high-release layout.
                println!(
                    "omitted {source:?} read source with 0x0B={}; sections use a different layout",
                    input.at_0b
                );
                continue;
            }
            let patched = patched_head(&fresh, input);
            let origin = Origin::File(source, stored_head(&patched));
            let mut doc = read(&patched);
            assert_eq!(doc.version, source);
            for target in FORMATS {
                doc.version = target;
                let path = if source == target {
                    "same-format"
                } else if source != AC1021 && target != AC1021 {
                    // AC1021 is the only format in the other container.
                    "same-container conversion"
                } else {
                    "cross-container conversion"
                };
                sweep.check(
                    format_args!("{source:?} -> {target:?} {path}, varying {place}, source {input:?}"),
                    stored_head(&write(&doc)),
                    expected_header(target, origin),
                );
            }
        }
    }
    sweep.finish("header sweep");
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextKind {
    Plain,
    Filled,
    Framed,
}

impl TextKind {
    fn flags(self) -> i32 {
        match self {
            Self::Plain => 0,
            Self::Filled => 1,
            Self::Framed => FRAME,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextOrigin {
    ReadWith,
    ReadWithout,
    Added,
    AddedWithFlag,
}

impl TextOrigin {
    fn added(self) -> bool {
        matches!(self, Self::Added | Self::AddedWithFlag)
    }
}

const ADDED_ORIGINS: [TextOrigin; 2] = [TextOrigin::Added, TextOrigin::AddedWithFlag];

#[derive(Clone, Copy, Debug)]
struct TextCase {
    kind: TextKind,
    origin: TextOrigin,
    embedded: bool,
    annotative: bool,
    count: usize,
}

fn expected_payload(case: TextCase, header: Head) -> Option<Fill> {
    match case.kind {
        TextKind::Plain => None,
        TextKind::Filled => Some(FILL),
        TextKind::Framed if case.embedded || case.origin == TextOrigin::ReadWith => Some(FILL),
        TextKind::Framed if case.origin.added() && header.at_3c >= 2 => Some(FILL),
        TextKind::Framed => None,
    }
}

fn add_sweep_text(doc: &mut CadDocument, case: TextCase, index: usize) -> Handle {
    let mut text = frame();
    text.background_fill_flags = case.kind.flags();
    text.is_annotative = case.annotative;
    text.frame_fill_properties = case.origin == TextOrigin::AddedWithFlag;

    if !case.embedded {
        return add_text(doc, text);
    }

    let mut block = BlockRecord::new(format!("SweepFrame{index}"));
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let mut attribute = AttributeDefinition::new("NOTE".into(), "Note".into(), VALUE.into());
    attribute.common.owner_handle = block.handle;
    doc.block_records.add(block).unwrap();
    attribute.is_multiline = true;
    attribute.mtext_flag = MTextFlag::ConstantMultiLine;
    attribute.embedded_mtext = Some(Box::new(text));
    doc.add_entity(EntityType::AttributeDefinition(Box::new(attribute))).unwrap()
}

fn read_payload(bits: &mut DwgMergedReader) -> Fill {
    (
        bits.read_bit_double(),
        bits.read_cm_color(),
        bits.read_bit_long(),
    )
}

fn complete_text_tail(bits: &mut DwgMergedReader, annotative: bool) -> bool {
    if bits.read_bit() == annotative {
        return false;
    }
    if !annotative {
        // Non-annotative MTEXT repeats geometry before the column fields.
        // Verify those fields and the column type, not just the next bit.
        if bits.read_bit_short() != 4
            || !bits.read_bit()
            || bits.read_handle() != 0
            || bits.read_bit_long() != 1
            || bits.read_3bit_double() != Vector3::new(1.0, 0.0, 0.0)
            || bits.read_3bit_double() != Vector3::new(12.0, 23.0, 4.0)
            || bits.read_bit_double() != 40.0
            || bits.read_bit_double() != 0.0
            || bits.read_bit_double() != 0.0
            || bits.read_bit_double() != 0.0
            || bits.read_bit_short() != 0
        {
            return false;
        }
    }
    bits.main_remaining_bits() == 0 && bits.check_error().is_ok()
}

fn swept_text(
    bytes: &[u8],
    case: TextCase,
    handle: Handle,
) -> Result<(i32, Option<Fill>), &'static str> {
    if case.embedded {
        let mut bits = object_record(bytes, AC1032, handle, common::OBJ_ATTDEF);
        let attribute = read_attribute_definition(
            &mut bits,
            DwgVersion::from_dxf_version(AC1032).unwrap(),
            AC1032,
        );
        let text = attribute.embedded_mtext.ok_or("missing embedded text")?;
        if attribute.tag != "NOTE"
            || attribute.prompt != "Note"
            || text.value != VALUE
            || text.is_annotative != case.annotative
            || bits.main_remaining_bits() != 0
            || bits.check_error().is_err()
        {
            return Err("invalid embedded text or attribute tail");
        }
        let flags = text.background_flags;
        return Ok((flags, (flags & (1 | FRAME) != 0).then_some((
            text.background_scale,
            text.background_color,
            text.background_transparency,
        ))));
    }
    let mut bits = object_record(bytes, AC1032, handle, common::OBJ_MTEXT);
    before_text_background(&mut bits, VALUE);
    let flags = bits.read_bit_long();
    // Measure the payload independently of the flags and both header words:
    // extra bytes after a plain text's flags must be detected too.
    if complete_text_tail(&mut bits.clone(), case.annotative) {
        return Ok((flags, None));
    }
    let fill = read_payload(&mut bits);
    if complete_text_tail(&mut bits, case.annotative) {
        return Ok((flags, Some(fill)));
    }
    Err("invalid MTEXT tail with and without fill properties")
}

const TEXT_WORDS: [u32; 4] = [0, 1, 2, 427];

fn sweep_text_case(
    sweep: &mut Sweep,
    case: TextCase,
    original_words: &[u32],
    expectation: impl Fn(Head) -> (Head, Option<Fill>),
) {
    let mut seed = short_form_seed();
    let mut existing = [Handle::NULL; 2];
    if !case.origin.added() {
        for (i, handle) in existing[..case.count].iter_mut().enumerate() {
            *handle = add_sweep_text(&mut seed, case, i);
        }
    }
    let long_frames = if case.kind == TextKind::Framed && case.origin == TextOrigin::ReadWith && !case.embedded {
        &existing[..case.count]
    } else {
        &[]
    };
    let generated = frame_seed(&mut seed, long_frames);
    for &original in original_words {
        for saved_by in TEXT_WORDS {
            let source = patched_head(&generated, head(0, 0, original, saved_by));
            let source_head = stored_head(&source);
            let (expected, expected_fill) =
                expectation(expected_header(AC1032, Origin::File(AC1032, source_head)));
            let source_fill = (case.origin == TextOrigin::ReadWith).then_some(FILL);
            if !case.origin.added() {
                for &handle in &existing[..case.count] {
                    assert_eq!(
                        swept_text(&source, case, handle),
                        Ok((case.kind.flags(), source_fill)),
                        "source record for {case:?} at {original}/{saved_by}, handle {handle:?}",
                    );
                }
            }

            let mut doc = read(&source);
            let mut handles = existing;
            if case.origin.added() {
                for (i, handle) in handles[..case.count].iter_mut().enumerate() {
                    *handle = add_sweep_text(&mut doc, case, i);
                }
            }
            let output = write(&doc);
            let written = stored_head(&output);
            let mut layouts = [Ok((0, None)); 2];
            for (layout, &handle) in layouts.iter_mut().zip(&handles[..case.count]) {
                *layout = swept_text(&output, case, handle);
            }
            let expected_layouts = [Ok((case.kind.flags(), expected_fill)); 2];
            sweep.check(
                format_args!("AC1032 {case:?} from words ({original}, {saved_by}); records in creation order"),
                ((written.at_3c, written.at_40), &layouts[..case.count]),
                ((expected.at_3c, expected.at_40), &expected_layouts[..case.count]),
            );
        }
    }
}

#[test]
fn framed_text_rules_across_words_provenance_and_layouts() {
    let mut sweep = Sweep::default();
    for kind in [TextKind::Plain, TextKind::Filled, TextKind::Framed] {
        for origin in [
            TextOrigin::ReadWith,
            TextOrigin::ReadWithout,
            TextOrigin::Added,
            TextOrigin::AddedWithFlag,
        ] {
            if origin == TextOrigin::AddedWithFlag && kind != TextKind::Framed {
                // An explicit frame payload flag matters only for frame-only text.
                continue;
            }
            for embedded in [false, true] {
                let unavailable = match (kind, origin, embedded) {
                    (TextKind::Plain, TextOrigin::ReadWith, _) => {
                        Some("plain records cannot carry fill properties")
                    }
                    (TextKind::Filled, TextOrigin::ReadWithout, _) => {
                        Some("the fill flag requires fill properties")
                    }
                    (TextKind::Framed, TextOrigin::ReadWithout, true) => {
                        Some("embedded frames always carry fill properties")
                    }
                    _ => None,
                };
                if let Some(reason) = unavailable {
                    println!("omitted {kind:?} {origin:?}, embedded={embedded}: {reason}");
                    continue;
                }
                // Existing standalone long frames at 0 and 1 have separate
                // tests; embedded text has its own layout.
                let original_words: &[u32] =
                    if kind == TextKind::Framed && origin == TextOrigin::ReadWith && !embedded {
                        &TEXT_WORDS[2..]
                    } else {
                        &TEXT_WORDS
                    };
                for annotative in [false, true] {
                    for count in [1, 2] {
                        let case = TextCase { kind, origin, embedded, annotative, count };
                        sweep_text_case(&mut sweep, case, original_words, |header| {
                            (header, expected_payload(case, header))
                        });
                    }
                }
            }
        }
    }
    sweep.finish("MTEXT sweep");
}

fn check_existing_long_standalone_frames_at_low_word(original: u32) {
    let mut sweep = Sweep::default();
    for annotative in [false, true] {
        for count in [1, 2] {
            sweep_text_case(
                &mut sweep,
                TextCase {
                    kind: TextKind::Framed,
                    origin: TextOrigin::ReadWith,
                    embedded: false,
                    annotative,
                    count,
                },
                &[original],
                |header| (header, Some(FILL)),
            );
        }
    }
    sweep.finish(if original == 0 {
        "existing long standalone MTEXT at word 0"
    } else {
        "existing long standalone MTEXT at word 1"
    });
}

#[test]
fn control_existing_long_standalone_frames_at_word_zero_keep_word_and_payload() {
    check_existing_long_standalone_frames_at_low_word(0);
}

#[test]
fn existing_long_standalone_frames_at_word_one_keep_word_and_payload() {
    check_existing_long_standalone_frames_at_low_word(1);
}

#[test]
fn control_fresh_frame_after_preserved_write_uses_fresh_header_and_layout() {
    let source = patched_head(ANNOTATIVE_2018, head(23, 85, 427, 1));
    let preserved = write(&read(&source));
    let (fresh, handle) = fresh_frame();
    let actual = (stored_head(&fresh), stored_text(&fresh, AC1032, handle));
    println!(
        "previous header {:?}; fresh header and frame {actual:?}",
        stored_head(&preserved)
    );
    assert_eq!(
        actual,
        (expected_header(AC1032, Origin::New), (FRAME, Some(FILL))),
        "fresh write after a same-format write with source maintenance metadata",
    );
}

fn written_words(bytes: &[u8]) -> (u32, u32) {
    let header = stored_head(bytes);
    (header.at_3c, header.at_40)
}

fn standalone(origin: TextOrigin, annotative: bool, count: usize) -> TextCase {
    TextCase { kind: TextKind::Framed, origin, embedded: false, annotative, count }
}

fn source_frame(generated: &[u8], handle: Handle, case: TextCase, words: (u32, u32)) -> Vec<u8> {
    let source = patched_head(generated, head(0, 0, words.0, words.1));
    let fill = (case.origin == TextOrigin::ReadWith).then_some(FILL);
    assert_eq!(swept_text(&source, case, handle), Ok((FRAME, fill)), "source MTEXT bytes");
    source
}

#[test]
fn mixed_read_and_added_frames_follow_their_own_provenance() {
    let mut sweep = Sweep::default();
    for existing in [TextOrigin::ReadWithout, TextOrigin::ReadWith] {
        let original_fill = (existing == TextOrigin::ReadWith).then_some(FILL);
        for annotative in [false, true] {
            let original = standalone(existing, annotative, 1);
            let mut seed = short_form_seed();
            let read_handle = add_sweep_text(&mut seed, original, 0);
            let long_frames = [read_handle];
            let generated = frame_seed(&mut seed, if original_fill.is_some() { &long_frames } else { &[] });
            for first in TEXT_WORDS {
                for second in TEXT_WORDS {
                    let source = source_frame(&generated, read_handle, original, (first, second));
                    for addition in ADDED_ORIGINS {
                        let added = standalone(addition, annotative, 1);
                        let mut doc = read(&source);
                        let added_handle = add_sweep_text(&mut doc, added, 1);
                        let output = write(&doc);
                        sweep.check(
                            format_args!("AC1032 mixed {existing:?}/{addition:?}, annotative={annotative}, source ({first},{second})"),
                            (written_words(&output), [
                                swept_text(&output, original, read_handle),
                                swept_text(&output, added, added_handle),
                            ]),
                            ((first, 0), [Ok((FRAME, original_fill)), Ok((FRAME, (first >= 2).then_some(FILL)))]),
                        );
                    }
                }
            }
        }
    }
    sweep.finish("mixed frame sweep");
}

#[test]
fn fresh_and_converted_frames_use_long_form_even_without_the_flag() {
    let mut sweep = Sweep::default();
    let cross_container = patched_head(COLUMNS_2007, head(50, 255, 427, 2));
    let same_container = patched_head(&write(&CadDocument::with_version(AC1027)), head(29, 29, 427, 2));
    for source in [None, Some((AC1021, &cross_container)), Some((AC1027, &same_container))] {
        for origin in ADDED_ORIGINS {
            for annotative in [false, true] {
                for count in [1, 2] {
                    let case = standalone(origin, annotative, count);
                    let mut doc = match source {
                        Some((version, bytes)) => {
                            check_version(bytes, version);
                            read(bytes)
                        }
                        None => CadDocument::with_version(AC1032),
                    };
                    doc.version = AC1032;
                    let mut handles = [Handle::NULL; 2];
                    for (i, handle) in handles[..count].iter_mut().enumerate() {
                        *handle = add_sweep_text(&mut doc, case, i);
                    }

                    let output = write(&doc);
                    let back = read(&output);
                    let mut observations = [None; 2];
                    for (item, &handle) in observations.iter_mut().zip(&handles[..count]) {
                        let text = decoded_text(&back, handle);
                        *item = Some((
                            swept_text(&output, case, handle),
                            text.background_fill_flags,
                            text.frame_fill_properties,
                            text_fill(text),
                        ));
                    }
                    let expected = [Some((Ok((FRAME, Some(FILL))), FRAME, true, FILL)); 2];
                    let provenance = match source {
                        Some((AC1021, _)) => "converted AC1021 at 427",
                        Some((AC1027, _)) => "converted AC1027 at 427",
                        _ => "fresh AC1032",
                    };
                    sweep.check(
                        format_args!("{provenance}, {case:?}"),
                        (written_words(&output), &observations[..count]),
                        ((328, 328), &expected[..count]),
                    );
                }
            }
        }
    }
    sweep.finish("fresh and converted frame sweep");
}

#[derive(Clone, Copy, Debug)]
enum Admission {
    Model,
    Paper,
    Layout,
}

impl Admission {
    fn add(self, doc: &mut CadDocument, text: EntityType) -> Handle {
        match self {
            Self::Model => doc.add_entity(text),
            Self::Paper => doc.add_paper_space_entity(text),
            Self::Layout => {
                doc.add_layout("FramePlacement").unwrap();
                doc.add_entity_to_layout(text, "FramePlacement")
            }
        }.unwrap()
    }
}

#[derive(Clone, Copy, Debug)]
enum Handling {
    Unchanged,
    EditByHandle,
    EditByIteration,
    EditWithKeptDocument,
    EditWithKeptImage,
    UndoRemoval,
    ReplaceWithKeptImage,
    InvertFillHint,
    EditFillValues,
    Copy(Admission),
    Reinsert(Admission),
}

const EDITED: &str = "Moved and edited frame";
const EDITED_POSITION: Vector3 = Vector3::new(81.0, -23.0, 5.0);
const OTHER_FILL: Fill = (3.25, Color::Rgb { r: 166, g: 94, b: 43 }, 0x0200_0040);
const THIRD_FILL: Fill = (4.5, Color::Rgb { r: 53, g: 121, b: 170 }, 0x0200_0020);

fn edit_text_and_position(entity: &mut EntityType) {
    let EntityType::MText(text) = entity else { panic!("missing MTEXT to edit") };
    text.value = EDITED.into();
    text.insertion_point = EDITED_POSITION;
}

#[test]
fn framed_text_lifecycle_preserves_or_resets_read_form() {
    use Handling::*;
    let mut sweep = Sweep::default();
    for (word, long) in [(427, false), (1, true)] {
        let (generated, handle) = generated_frame(long);
        let origin = if long { TextOrigin::ReadWith } else { TextOrigin::ReadWithout };
        let source = source_frame(&generated, handle, standalone(origin, true, 1), (word, 2));
        for handling in [
            Unchanged,
            EditByHandle,
            EditByIteration,
            EditWithKeptDocument,
            EditWithKeptImage,
            UndoRemoval,
            ReplaceWithKeptImage,
            InvertFillHint,
            EditFillValues,
            Copy(Admission::Model),
            Copy(Admission::Paper),
            Copy(Admission::Layout),
            Reinsert(Admission::Model),
            Reinsert(Admission::Paper),
            Reinsert(Admission::Layout),
        ] {
            if !long && matches!(handling, EditFillValues) {
                continue;
            }
            let mut doc = read(&source);
            let mut subject = handle;
            match handling {
                Unchanged => {}
                EditByHandle => edit_text_and_position(doc.get_entity_mut(handle).unwrap()),
                EditByIteration => edit_text_and_position(
                    doc.entities_mut().find(|entity| entity.common().handle == handle).unwrap(),
                ),
                EditWithKeptDocument => {
                    let snapshot = doc.clone();
                    edit_text_and_position(doc.get_entity_mut(handle).unwrap());
                    assert_eq!(decoded_text(&snapshot, handle).value, VALUE);
                }
                EditWithKeptImage => {
                    let snapshot = doc.get_entity_arc(handle).unwrap();
                    edit_text_and_position(doc.get_entity_mut(handle).unwrap());
                    let EntityType::MText(text) = snapshot.as_ref() else { panic!("kept image is not an MTEXT") };
                    assert_eq!(text.value, VALUE);
                }
                UndoRemoval => {
                    let image = doc.remove_entity_arc(handle).unwrap();
                    assert!(doc.get_entity(handle).is_none());
                    assert_eq!(doc.restore_entity_arc(image), Some(handle));
                }
                ReplaceWithKeptImage => {
                    let image = doc.get_entity_arc(handle).unwrap();
                    edit_text_and_position(doc.get_entity_mut(handle).unwrap());
                    let previous = doc.replace_entity_arc(handle, image).unwrap();
                    let EntityType::MText(text) = previous.as_ref() else { panic!("replaced image is not an MTEXT") };
                    assert_eq!(text.value, EDITED);
                }
                InvertFillHint | EditFillValues => {
                    let Some(EntityType::MText(text)) = doc.get_entity_mut(handle) else { panic!("missing MTEXT to refill") };
                    if matches!(handling, InvertFillHint) {
                        text.frame_fill_properties = !long;
                    } else {
                        (text.background_scale, text.background_color, text.background_transparency) = OTHER_FILL;
                    }
                }
                Copy(admission) => {
                    let mut copy = doc.get_entity(handle).unwrap().clone();
                    copy.common_mut().handle = Handle::NULL;
                    subject = admission.add(&mut doc, copy);
                    assert_ne!(subject, handle);
                }
                Reinsert(admission) => {
                    let text = doc.remove_entity(handle).unwrap();
                    assert!(doc.get_entity(handle).is_none());
                    assert_eq!(admission.add(&mut doc, text), handle);
                }
            }

            let edited = matches!(handling, EditByHandle | EditByIteration | EditWithKeptDocument | EditWithKeptImage);
            let value = if edited { EDITED } else { VALUE };
            let expected_fill = match handling {
                EditFillValues => Some(OTHER_FILL),
                Copy(_) | Reinsert(_) => (word >= 2).then_some(if long { FILL } else { DEFAULT_FILL }),
                _ => long.then_some(FILL),
            };
            let output = write(&doc);
            let original = (subject != handle).then(|| stored_text(&output, AC1032, handle));
            let found = stored_text_with_value(&output, AC1032, subject, value);
            if edited {
                assert_eq!(decoded_text(&read(&output), subject).insertion_point, EDITED_POSITION);
            }
            sweep.check(
                format_args!("{handling:?}, read {}, original word {word}, subject {subject:?}", if long { "long" } else { "short" }),
                (written_words(&output), found, original),
                ((word, 0), (FRAME, expected_fill), (subject != handle).then_some((FRAME, long.then_some(FILL)))),
            );
        }
    }
    sweep.finish("frame lifecycle sweep");
}

#[test]
fn each_frame_has_its_own_layout_and_fill_at_independent_header_releases() {
    let mut sweep = Sweep::default();
    for annotative in [false, true] {
        let long = standalone(TextOrigin::ReadWith, annotative, 1);
        let short = standalone(TextOrigin::ReadWithout, annotative, 1);
        let added = standalone(TextOrigin::Added, annotative, 1);
        let mut seed = short_form_seed();
        let long_handle = add_sweep_text(&mut seed, long, 0);
        let short_handle = add_sweep_text(&mut seed, short, 1);
        let generated = frame_seed(&mut seed, &[long_handle]);
        for release in [0, 23] {
            for word in TEXT_WORDS {
                let source = patched_head(&generated, head(release, 85, word, 427));
                assert_eq!(swept_text(&source, long, long_handle), Ok((FRAME, Some(FILL))));
                assert_eq!(swept_text(&source, short, short_handle), Ok((FRAME, None)));
                let mut doc = read(&source);
                let Some(EntityType::MText(text)) = doc.get_entity_mut(short_handle) else { panic!("missing short MTEXT to fill") };
                (text.background_scale, text.background_color, text.background_transparency) = OTHER_FILL;
                let mut new = frame();
                new.is_annotative = annotative;
                (new.background_scale, new.background_color, new.background_transparency) = THIRD_FILL;
                let added_handle = add_text(&mut doc, new);
                let output = write(&doc);
                sweep.check(
                    format_args!("AC1032 annotative={annotative}, 0x0B={release}, 0x3C={word}, read long / read short / added"),
                    (stored_head(&output), [
                        swept_text(&output, long, long_handle),
                        swept_text(&output, short, short_handle),
                        swept_text(&output, added, added_handle),
                    ]),
                    (head(release, 0, word, 0), [
                        Ok((FRAME, Some(FILL))),
                        Ok((FRAME, None)),
                        Ok((FRAME, (word >= 2).then_some(THIRD_FILL))),
                    ]),
                );
            }
        }
    }
    sweep.finish("independent frame forms, values and releases");
}

#[test]
fn control_reopened_frame_uses_its_latest_files_form_after_conversion() {
    let (generated, handle) = generated_frame(true);
    let source = source_frame(&generated, handle, standalone(TextOrigin::ReadWith, true, 1), (427, 2));
    let mut doc = read(&source);
    assert_decoded_frame(&doc, handle, Some(FILL));
    doc.version = AC1027;
    let older = write(&doc);
    assert_eq!((written_words(&older), stored_text(&older, AC1027, handle)), ((0, 0), (FRAME, None)));
    let mut older = read(&older);
    assert_decoded_frame(&older, handle, None);
    assert!(!decoded_text(&older, handle).is_annotative);
    older.version = AC1032;
    // The earlier format has no inline annotative bit. The next AC1032
    // record therefore has the non-annotative tail as well as the long form,
    // with the default values, since the earlier format holds none either.
    let case = standalone(TextOrigin::ReadWith, false, 1);
    let check = |step: &str, bytes: &[u8], words: (u32, u32)| {
        let actual = (written_words(bytes), swept_text(bytes, case, handle));
        println!("AC1032 -> AC1027 -> AC1032, {step}: {actual:?}");
        assert_eq!(actual, (words, Ok((FRAME, Some(DEFAULT_FILL)))));
    };
    let modern = write(&older);
    check("converted", &modern, (328, 328));
    let reopened = read(&modern);
    assert_decoded_frame(&reopened, handle, Some(DEFAULT_FILL));
    check("rewritten", &write(&reopened), (328, 0));
}

#[test]
fn control_fresh_filled_text_keeps_its_payload_with_or_without_a_frame() {
    let mut doc = CadDocument::with_version(AC1032);
    let flags = [1, 3, 0x11, 0x12, 0x13];
    let handles = flags.map(|flag| {
        let mut text = frame();
        text.background_fill_flags = flag;
        add_text(&mut doc, text)
    });
    let output = write(&doc);
    assert_eq!(written_words(&output), (328, 328));
    for (handle, flag) in handles.into_iter().zip(flags) {
        let actual = stored_text(&output, AC1032, handle);
        println!("fresh text with fill or window colour flags {flag:#x}: {actual:?}");
        assert_eq!(actual, (flag, Some(FILL)));
    }
    let back = read(&output);
    for (handle, flag) in handles.into_iter().zip(flags) {
        let text = decoded_text(&back, handle);
        assert_eq!(text.background_fill_flags, flag);
        assert_eq!(text_fill(text), FILL);
    }
}

fn set_background_flags(doc: &mut CadDocument, handle: Handle, flags: i32) {
    let Some(EntityType::MText(text)) = doc.get_entity_mut(handle) else {
        panic!("missing MTEXT to change");
    };
    text.background_fill_flags = flags;
}

#[test]
fn read_plain_or_filled_text_turned_into_frame_follows_file_word() {
    let mut sweep = Sweep::default();
    for flags in [0, 1, 0x11, 0x12] {
        let original_fill = if flags == 0 { DEFAULT_FILL } else { FILL };
        for annotative in [false, true] {
            let original = standalone(TextOrigin::Added, annotative, 1);
            let mut seed = CadDocument::with_version(AC1032);
            let mut text = frame();
            text.is_annotative = annotative;
            text.background_fill_flags = flags;
            let handle = add_text(&mut seed, text);
            let generated = write(&seed);
            for word in TEXT_WORDS {
                for saver_word in TEXT_WORDS {
                    let source = patched_head(&generated, head(0, 0, word, saver_word));
                    let source_fill = (flags != 0).then_some(FILL);
                    assert_eq!(
                        swept_text(&source, original, handle),
                        Ok((flags, source_fill)),
                        "source flags {flags:#x}",
                    );
                    let mut doc = read(&source);
                    assert_eq!(text_fill(decoded_text(&doc, handle)), original_fill);
                    set_background_flags(&mut doc, handle, FRAME);
                    let framed = standalone(TextOrigin::Added, annotative, 1);
                    let output = write(&doc);
                    sweep.check(
                        format_args!("AC1032 read flags {flags:#x}, changed into frame, annotative={annotative}, source ({word},{saver_word})"),
                        (written_words(&output), swept_text(&output, framed, handle)),
                        ((word, 0), Ok((FRAME, (word >= 2).then_some(original_fill)))),
                    );
                }
            }
        }
    }
    sweep.finish("text turned into a frame sweep");
}

#[test]
fn control_read_frame_made_plain_or_given_fill_uses_its_current_flags() {
    let mut sweep = Sweep::default();
    for long in [false, true] {
        let (generated, handle) = generated_frame(long);
        let origin = if long { TextOrigin::ReadWith } else { TextOrigin::ReadWithout };
        let source = source_frame(&generated, handle, standalone(origin, true, 1), (0, 427));
        for (flags, expected_fill) in [(0, None), (1, Some(FILL)), (FRAME | 1, Some(FILL)), (0x12, Some(FILL))] {
            let mut doc = read(&source);
            set_background_flags(&mut doc, handle, flags);
            if flags & 3 != 0 {
                let Some(EntityType::MText(text)) = doc.get_entity_mut(handle) else {
                    panic!("missing MTEXT to fill");
                };
                set_fill(text);
            }
            let output = write(&doc);
            sweep.check(
                format_args!("AC1032 read frame, originally long={long}, changed to flags {flags:#x}"),
                (written_words(&output), stored_text(&output, AC1032, handle)),
                ((0, 0), (flags, expected_fill)),
            );
        }
    }
    sweep.finish("frame made plain or filled sweep");
}

#[test]
fn control_unchanged_window_colour_frame_keeps_fill_properties_at_word_zero() {
    let mut seed = CadDocument::with_version(AC1032);
    let mut text = frame();
    text.background_fill_flags = 0x12;
    let handle = add_text(&mut seed, text);
    let source = patched_head(&write(&seed), head(0, 0, 0, 0));
    let expected = ((0, 0), (0x12, Some(FILL)));
    assert_eq!((written_words(&source), stored_text(&source, AC1032, handle)), expected);
    let doc = read(&source);
    let output = write(&doc);
    let actual = (written_words(&output), stored_text(&output, AC1032, handle));
    println!("unchanged window-colour MTEXT: {actual:?}; expected {expected:?}");
    assert_eq!(actual, expected, "written words, flags and window-colour payload");
}

#[test]
fn low_release_file_keeps_original_word_with_fixed_written_byte() {
    use acadrust::io::dwg::dwg_stream_writers::{
        classes_writer::write_classes, header_writer::write_header,
    };

    const RELEASE: u8 = 3;
    const WORD: u32 = 427;
    let mut sweep = Sweep::default();
    for version in [AC1024, AC1027] {
        let fresh = write(&CadDocument::with_version(version));
        let original = read(&fresh);
        let mut reader = DwgReader::from_stream(Cursor::new(&fresh));
        let info = reader.read_file_header().unwrap();
        let classes: Vec<_> = original.classes.iter().cloned().collect();
        let mut bytes = Cursor::new(Vec::new());
        let mut container = DwgFileHeaderWriterAC18::new(version, RELEASE, &mut bytes).unwrap();
        container.set_code_page(info.code_page);
        // Build Header and Classes in the low-release layout rather than
        // changing the byte over sections written in the high-release layout.
        for (name, data) in [
            ("AcDb:Header", write_header(version, &original.header, RELEASE)),
            ("AcDb:Classes", write_classes(version, &classes, RELEASE)),
            ("AcDb:AcDbObjects", reader.get_section_buffer("AcDb:AcDbObjects", &info).unwrap()),
            ("AcDb:Handles", reader.get_section_buffer("AcDb:Handles", &info).unwrap()),
        ] {
            container.add_section(&mut bytes, name, &data, true, 0x7400).unwrap();
        }
        container.write_file(&mut bytes).unwrap();
        let source = patched_head(&bytes.into_inner(), head(RELEASE, 97, WORD, 0));
        check_version(&source, version);
        let doc = read(&source);
        assert_eq!(doc.header, original.header, "{version:?} low-release source");
        assert_eq!(doc.classes.iter().count(), classes.len());
        assert_eq!(doc.entities().count(), original.entities().count());
        assert_eq!(doc.objects.len(), original.objects.len());
        let written = stored_head(&write(&doc));
        let actual = (written.at_0b, written.at_3c);
        let expected = (fixed_release(version), WORD);
        println!("{version:?} source (0x0B, 0x3C)=({RELEASE}, {WORD}): wrote {actual:?}; expected {expected:?}");
        sweep.check(format_args!("{version:?} low-release source, 0x0B and 0x3C"), actual, expected);
    }
    sweep.finish("low-release file header");
}

#[test]
fn read_frames_with_background_flags_changed_and_restored_keep_their_form() {
    let mut sweep = Sweep::default();
    for (word, long) in [(427, false), (0, true)] {
        let (generated, handle) = generated_frame(long);
        let origin = if long { TextOrigin::ReadWith } else { TextOrigin::ReadWithout };
        let source = source_frame(&generated, handle, standalone(origin, true, 1), (word, 427));
        let mut doc = read(&source);
        set_background_flags(&mut doc, handle, 1);
        set_background_flags(&mut doc, handle, FRAME);
        let output = write(&doc);
        sweep.check(
            format_args!("AC1032 read frame, flags changed and restored, original word {word}, originally long={long}"),
            (written_words(&output), stored_text(&output, AC1032, handle)),
            ((word, 0), (FRAME, long.then_some(FILL))),
        );
    }
    sweep.finish("frame flags changed and restored sweep");
}

use acadrust::document::HeaderVariables;
use acadrust::io::dwg::dwg_stream_readers::header_reader::read_header;

/// AC1032 widens each of the three maintenance numbers of AcDb:AuxHeader by
/// two bytes; otherwise the section has one layout from AC1018 on.
fn second_header(bytes: &[u8], version: DxfVersion) -> Vec<u8> {
    check_version(bytes, version);
    let mut reader = DwgReader::from_stream(Cursor::new(bytes));
    let info = reader.read_file_header().unwrap();
    reader.get_section_buffer("AcDb:AuxHeader", &info).unwrap()
}

fn second_header_releases(section: &[u8], version: DxfVersion) -> [u32; 3] {
    let extra = if version == AC1032 { 2 } else { 0 };
    [5, 25 + extra, 29 + 2 * extra].map(|at| {
        let mut number = [0; 4];
        number[..2 + extra].copy_from_slice(&section[at..at + 2 + extra]);
        u32::from_le_bytes(number)
    })
}

fn main_header(bytes: &[u8], version: DxfVersion) -> HeaderVariables {
    let mut reader = DwgReader::from_stream(Cursor::new(bytes));
    let info = reader.read_file_header().unwrap();
    let section = reader.get_section_buffer("AcDb:Header", &info).unwrap();
    read_header(&section, version, info.acad_maintenance_version).unwrap()
}

#[test]
fn control_carried_second_header_does_not_follow_the_maintenance_byte() {
    for (drawing, version, input) in [
        (INLINE_GROUP, AC1024, head(4, 82, 0x0003_1234, 0x0345_6789)),
        (DIMASSOC, AC1027, head(4, 84, 0x0004_1234, 0x0456_789a)),
    ] {
        let source = patched_head(drawing, input);
        let written = rewrite(&source, version);
        let mut expected = second_header(&source, version);
        assert_eq!(expected.len(), 123, "{version:?} source: second header length");
        assert!(
            !second_header_releases(&expected, version).contains(&u32::from(input.at_0b)),
            "{version:?} source: the second header must say another release than the first bytes"
        );
        // The section repeats two dates and the next free handle of
        // AcDb:Header. Only the handle may change in an unedited rewrite.
        let (before, after) = (main_header(&source, version), main_header(&written, version));
        assert_eq!(
            (before.universal_create_date_julian, before.universal_update_date_julian),
            (after.universal_create_date_julian, after.universal_update_date_julian),
            "{version:?}: dates in AcDb:Header"
        );
        if after.handle_seed != before.handle_seed {
            let seed = i32::try_from(after.handle_seed).unwrap();
            expected[79..83].copy_from_slice(&seed.to_le_bytes());
        }
        println!(
            "{version:?}: {} at 0x0B in the source, {} written; second header {:?}",
            input.at_0b,
            stored_head(&written).at_0b,
            second_header_releases(&expected, version),
        );
        assert_eq!(second_header(&written, version), expected, "{version:?}: second header");
    }
}

#[test]
fn control_new_second_header_repeats_the_written_maintenance_byte() {
    let mut sweep = Sweep::default();
    for version in FORMATS {
        for release in BYTE_CASES {
            // This source never had a second header, so the writer makes one.
            let written = write(&declared_source(version, release));
            let byte = u32::from(stored_head(&written).at_0b);
            sweep.check(
                format_args!("{version:?} declared release {release}, {byte} at 0x0B; second header"),
                second_header_releases(&second_header(&written, version), version),
                [byte; 3],
            );
        }
    }
    sweep.finish("second headers made anew");
}

#[test]
fn subentities_ac1032_keeps_original_release_in_a_new_second_header() {
    let source = include_bytes!("fixtures/subentity-data/subentities-AC1032.dwg");
    let input = stored_head(source);
    assert_eq!((input.at_0b, input.at_12), (228, 228));
    let original = second_header(source, AC1032);
    // The section is longer than its layout of 129 bytes, so it is not
    // written back as read: the writer makes a new one.
    assert_eq!(original.len(), 135);
    assert_eq!(second_header_releases(&original, AC1032), [228; 3]);

    let written = rewrite(source, AC1032);
    assert_head(&written, head(228, 0, input.at_3c, 0));
    let section = second_header(&written, AC1032);
    assert_eq!(section.len(), 129);
    assert_eq!(second_header_releases(&section, AC1032), [228; 3]);
}
