//! The record of a drawing's dimension style table lists the styles in an
//! order; these tests show in what order the library gives them when it reads
//! a file and writes it again.

use acadrust::io::dwg::{
    crc::{crc16, CRC16_SEED},
    dwg_document_builder::DwgDocumentBuilder,
    dwg_reference_type::DwgReferenceType,
    DwgReadOptions,
    dwg_stream_readers::{
        handle_reader::read_handles,
        merged_reader::DwgMergedReader,
        object_reader::{
            common::{OBJ_DIMSTYLE, OBJ_DIMSTYLE_CONTROL},
            DwgObjectReader,
        },
    },
    dwg_stream_writers::object_writer::DwgObjectWriter,
};
use acadrust::tables::{BlockRecord, DimStyle};
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfVersion, Handle};
use std::io::Cursor;

const SORTED: &[u8] = include_bytes!("fixtures/dynamic-blocks/point.dwg");
const DIMASSOC: &[u8] = include_bytes!("fixtures/associative/dimassoc-perpendicular.dwg");
const ANNOTATIVE_2018: &[u8] = include_bytes!("fixtures/issue177/annotative_2018.dwg");

// AC1009 stores symbol-table rows directly, without a DIMSTYLE_CONTROL record.
const VERSIONS: [DxfVersion; 8] = [
    DxfVersion::AC1012,
    DxfVersion::AC1014,
    DxfVersion::AC1015,
    DxfVersion::AC1018,
    DxfVersion::AC1021,
    DxfVersion::AC1024,
    DxfVersion::AC1027,
    DxfVersion::AC1032,
];

struct DimStyleControl {
    version: DxfVersion,
    entries: Vec<u64>,
    extra_count: u8,
    extras: Vec<(u64, DwgReferenceType)>,
}

fn file_objects(bytes: &[u8]) -> (DxfVersion, i64, DwgObjectReader) {
    let mut reader = DwgReader::from_stream(Cursor::new(bytes));
    let header = reader.read_file_header().expect("DWG file header");
    let version = DxfVersion::from_version_string(&header.version_string);
    let mut handles =
        read_handles(&reader.get_section_buffer("AcDb:Handles", &header).unwrap()).unwrap();
    #[expect(clippy::iter_over_hash_type, reason = "each value is changed on its own")]
    for offset in handles.values_mut() {
        *offset -= header.objects_base_offset;
    }
    let objects = DwgObjectReader::new(
        reader.get_section_buffer("AcDb:AcDbObjects", &header).unwrap(),
        version,
        handles,
    )
    .unwrap();
    (version, header.objects_base_offset, objects)
}

fn control_body(objects: &DwgObjectReader) -> (u64, usize, DwgMergedReader) {
    for handle in objects.handles() {
        let Some(offset) = objects.offset_for(handle) else {
            continue;
        };
        let Ok((kind, mut bits)) = objects.read_record_at(offset as usize) else {
            continue;
        };
        if kind == OBJ_DIMSTYLE_CONTROL {
            objects.read_common_non_entity_data(&mut bits, kind);
            return (handle, offset as usize, bits);
        }
    }
    panic!("missing DIMSTYLE_CONTROL record");
}

fn record_kind(objects: &DwgObjectReader, handle: u64) -> i16 {
    let offset = objects.offset_for(handle).expect("object handle offset");
    objects.read_record_at(offset as usize).expect("object record").0
}

impl DimStyleControl {
    // Decode the record itself: the document's table is not a wire-order oracle.
    fn read(bytes: &[u8]) -> Self {
        let (version, _, objects) = file_objects(bytes);
        Self::from_objects(version, &objects)
    }

    fn from_objects(version: DxfVersion, objects: &DwgObjectReader) -> Self {
        let (handle, _, mut bits) = control_body(objects);
        let count = bits.read_bit_long();
        assert!(count >= 0, "negative dimension style entry count");
        let extra_count = if version >= DxfVersion::AC1015 {
            assert!(bits.main_remaining_bits() >= 8, "missing extra count byte");
            bits.read_byte()
        } else {
            0
        };
        let entries = (0..count)
            .map(|_| bits.read_handle_reference(handle).0)
            .filter(|&entry| entry != 0)
            .collect();
        let extras = (0..extra_count)
            .map(|_| bits.read_handle_reference(handle))
            .collect();
        bits.check_error().expect("DIMSTYLE_CONTROL body");
        Self {
            version,
            entries,
            extra_count,
            extras,
        }
    }
}

fn read_document(bytes: &[u8]) -> CadDocument {
    DwgReader::from_stream(Cursor::new(bytes))
        .read()
        .expect("read drawing")
}

fn write_document(doc: &CadDocument) -> Vec<u8> {
    DwgWriter::write_to_vec(doc).expect("write drawing")
}

fn document_order(doc: &CadDocument) -> Vec<u64> {
    doc.dim_styles.iter().map(|style| style.handle.value()).collect()
}

fn assert_fixture_order(bytes: &[u8], version: DxfVersion, name: &str) {
    let original = DimStyleControl::read(bytes);
    assert_eq!(original.version, version);
    let mut by_handle = original.entries.clone();
    by_handle.sort_unstable();
    assert!(original.entries.len() >= 3, "{name}: need at least three entries");
    assert_ne!(original.entries, by_handle, "{name}: source must not be handle-sorted");

    let doc = read_document(bytes);
    let written = DimStyleControl::read(&write_document(&doc));
    assert_eq!(written.version, version);
    let document = document_order(&doc);
    let expected = original.entries.as_slice();
    assert_eq!(
        (document.as_slice(), written.entries.as_slice()),
        (expected, expected),
        "{name}: (document order, written record order) versus original record order; handles sorted: {by_handle:X?}"
    );
}

#[test]
fn dimassoc_perpendicular_preserves_dimstyle_order() {
    assert_fixture_order(DIMASSOC, DxfVersion::AC1027, "dimassoc-perpendicular.dwg");
}

#[test]
fn annotative_block_2013_preserves_dimstyle_order() {
    assert_fixture_order(
        include_bytes!("fixtures/issue1583/annotative-block-2013.dwg"),
        DxfVersion::AC1027,
        "annotative-block-2013.dwg",
    );
}

#[test]
fn annotative_2018_preserves_dimstyle_order() {
    assert_fixture_order(ANNOTATIVE_2018, DxfVersion::AC1032, "annotative_2018.dwg");
}

fn add_style(doc: &mut CadDocument, name: &str, handle: Handle) {
    let mut style = DimStyle::new(name);
    style.handle = handle;
    doc.dim_styles.add(style).expect("new dimension style");
}

fn new_unsorted_document(version: DxfVersion) -> (CadDocument, Vec<u64>) {
    let mut doc = CadDocument::with_version(version);
    let mut expected = document_order(&doc);
    let low = doc.allocate_handle();
    let high = doc.allocate_handle();
    add_style(&mut doc, "FirstAdded", high);
    add_style(&mut doc, "SecondAdded", low);
    expected.extend([high.value(), low.value()]);
    (doc, expected)
}

fn write_unsorted_source(version: DxfVersion) -> (Vec<u8>, Vec<u64>) {
    let (doc, expected) = new_unsorted_document(version);
    let bytes = write_document(&doc);
    let source = DimStyleControl::read(&bytes);
    assert_eq!(source.version, version);
    assert_eq!(source.entries, expected, "{version:?}: source entry order");
    assert_eq!(source.extra_count, 0, "{version:?}: source has no second list");
    assert!(
        source.entries.windows(2).any(|pair| pair[0] < pair[1])
            && source.entries.windows(2).any(|pair| pair[0] > pair[1]),
        "{version:?}: source must be neither ascending nor descending: {:?}",
        source.entries
    );
    (bytes, source.entries)
}

fn assert_new_document_roundtrip(from: DxfVersion, to: DxfVersion) {
    let (bytes, expected) = write_unsorted_source(from);
    let mut read = read_document(&bytes);
    let document = document_order(&read);
    read.version = to;
    let converted = write_document(&read);
    let written = DimStyleControl::read(&converted);
    assert_eq!(written.version, to);
    let reopened = document_order(&read_document(&converted));
    let expected = expected.as_slice();
    assert_eq!(
        (document.as_slice(), written.entries.as_slice(), reopened.as_slice()),
        (expected, expected, expected),
        "{from:?} to {to:?}: (document order, converted record order, reopened order) versus insertion order"
    );
}

#[test]
fn ac1021_keeps_dimstyle_insertion_order_on_read_and_conversion() {
    assert_new_document_roundtrip(DxfVersion::AC1021, DxfVersion::AC1032);
}

#[test]
fn ac1032_keeps_dimstyle_insertion_order_on_read_and_conversion() {
    assert_new_document_roundtrip(DxfVersion::AC1032, DxfVersion::AC1021);
}

#[test]
fn ac1032_to_ac1014_preserves_dimstyle_order() {
    assert_new_document_roundtrip(DxfVersion::AC1032, DxfVersion::AC1014);
}

#[test]
fn ac1014_to_ac1032_preserves_dimstyle_order() {
    assert_new_document_roundtrip(DxfVersion::AC1014, DxfVersion::AC1032);
}

#[test]
fn generated_dimstyle_order_survives_in_each_control_record_format() {
    let mut mismatches = Vec::new();
    for version in VERSIONS {
        let (bytes, source) = write_unsorted_source(version);
        let doc = read_document(&bytes);
        let document = document_order(&doc);
        let written = DimStyleControl::read(&write_document(&doc));
        assert_eq!(written.version, version);
        if document != source || written.entries != source {
            mismatches.push((version, source, document, written.entries));
        }
    }
    assert!(
        mismatches.is_empty(),
        "(format, source record, document, rewritten record): {mismatches:?}"
    );
}

#[test]
fn new_documents_write_dimstyles_in_insertion_order() {
    for version in VERSIONS {
        write_unsorted_source(version);
    }
}

#[test]
fn point_keeps_handle_sorted_dimstyle_order() {
    let original = DimStyleControl::read(SORTED);
    assert!(original.entries.len() >= 2);
    assert!(original.entries.windows(2).all(|pair| pair[0] < pair[1]));

    let doc = read_document(SORTED);
    let written = DimStyleControl::read(&write_document(&doc));
    assert_eq!(document_order(&doc), original.entries, "document order");
    assert_eq!(written.entries, original.entries, "written record order");
}

#[test]
fn point_writes_new_dimstyle_after_original_entries() {
    let mut expected = DimStyleControl::read(SORTED).entries;
    let mut doc = read_document(SORTED);
    let handle = doc.allocate_handle();
    add_style(&mut doc, "AddedAfterRead", handle);
    expected.push(handle.value());

    let bytes = write_document(&doc);
    assert_eq!(DimStyleControl::read(&bytes).entries, expected, "written record order");
    assert_eq!(document_order(&read_document(&bytes)), expected, "reopened order");
}

#[test]
fn dimassoc_omits_removed_dimstyle_and_writes_readded_style_last() {
    let original = DimStyleControl::read(DIMASSOC);
    let mut expected = original.entries;
    assert!(expected.len() >= 3 && expected[0] > expected[2]);

    let removed_handle = expected.remove(1);
    let mut doc = read_document(DIMASSOC);
    let name = doc
        .dim_styles
        .iter()
        .find(|style| style.handle.value() == removed_handle)
        .expect("style listed in original record")
        .name
        .clone();
    let style = doc.dim_styles.remove(&name).expect("remove listed style");
    let after_removal = DimStyleControl::read(&write_document(&doc)).entries;

    doc.dim_styles.add(style).expect("re-add removed style");
    let after_readding = DimStyleControl::read(&write_document(&doc)).entries;
    let mut readded = expected.clone();
    readded.push(removed_handle);
    assert_eq!(
        (after_removal, after_readding),
        (expected, readded),
        "written record order (after removal, after re-adding)"
    );
}

#[test]
fn dimassoc_writes_two_added_dimstyles_in_insertion_order() {
    let mut expected = DimStyleControl::read(DIMASSOC).entries;
    assert!(expected.windows(2).any(|pair| pair[0] > pair[1]));
    let mut doc = read_document(DIMASSOC);
    let low = doc.allocate_handle();
    let high = doc.allocate_handle();
    assert!(low < high);
    add_style(&mut doc, "FirstAdded", high);
    add_style(&mut doc, "SecondAdded", low);
    expected.extend([high.value(), low.value()]);

    let written = DimStyleControl::read(&write_document(&doc));
    assert_eq!(written.entries, expected, "written record order after adding two styles");
}

#[test]
fn generated_unlisted_standard_dimstyle_follows_listed_styles() {
    let version = DxfVersion::AC1032;
    let (mut doc, expected) = new_unsorted_document(version);
    let removed = doc.dim_styles.remove("Standard").expect("default style");
    let bytes = write_document(&doc);
    let source = DimStyleControl::read(&bytes);
    assert_eq!(source.version, version);
    assert_eq!(source.entries, expected[1..], "source lists only the two added styles");
    assert!(!source.entries.contains(&removed.handle.value()));

    let read = read_document(&bytes);
    let standard = read.dim_styles.get("Standard").expect("reader supplies Standard");
    let handle = standard.handle.value();
    assert!(!source.entries.contains(&handle), "Standard is unlisted");
    let mut expected = source.entries;
    expected.push(handle);
    assert_document_and_rewrite_order(&read, &expected, "unlisted Standard");
}

fn assert_document_and_rewrite_order(doc: &CadDocument, expected: &[u64], label: &str) {
    let bytes = write_document(doc);
    let written = DimStyleControl::read(&bytes);
    let reopened = read_document(&bytes);
    assert_eq!(
        (
            document_order(doc).as_slice(),
            written.entries.as_slice(),
            document_order(&reopened).as_slice(),
        ),
        (expected, expected, expected),
        "{label}: (document order, rewritten record order, reopened order)"
    );
}

fn null_last_ac1014_dimstyle_entry(bytes: &mut [u8], omitted: u64) {
    replace_ac1014_dimstyle_entry(bytes, 0, omitted, 0);
}

// AC1014 stores objects uncompressed. Replace a one-byte handle payload
// without changing the record size or the objects in the handle map.
fn replace_ac1014_dimstyle_entry(
    bytes: &mut [u8],
    index_from_end: i32,
    original: u64,
    replacement: u8,
) {
    let (version, base, objects) = file_objects(bytes);
    assert_eq!(version, DxfVersion::AC1014);
    let (control, offset, mut bits) = control_body(&objects);
    let count = bits.read_bit_long();
    assert!(index_from_end < count);
    for _ in 1..(count - index_from_end) {
        bits.read_handle_reference(control);
    }
    let before = bits.handle_remaining_bits();
    assert_eq!(
        bits.read_handle_reference(control),
        (original, DwgReferenceType::SoftOwnership)
    );
    bits.check_error().expect("original control record");
    let remaining = bits.handle_remaining_bits();
    assert_eq!(before - remaining, 16, "one-byte absolute handle payload");

    let record = base as usize + offset;
    let size = u16::from_le_bytes([bytes[record], bytes[record + 1]]);
    assert!(size < 0x8000, "single-word modular short");
    let end = record + 2 + usize::from(size);
    let payload_bit = end * 8 - remaining as usize - 8;
    for (index, bit) in (payload_bit..payload_bit + 8).enumerate() {
        let mask = 0x80 >> (bit % 8);
        let value = if replacement & (0x80 >> index) == 0 { 0 } else { mask };
        bytes[bit / 8] = (bytes[bit / 8] & !mask) | value;
    }
    let crc = crc16(CRC16_SEED, &bytes[record..end]);
    bytes[end..end + 2].copy_from_slice(&crc.to_le_bytes());
}

#[test]
fn stored_unlisted_dimstyle_follows_listed_styles_on_read_and_write() {
    let (doc, order) = new_unsorted_document(DxfVersion::AC1014);
    let mut bytes = write_document(&doc);
    assert_eq!(DimStyleControl::read(&bytes).entries, order);
    let [standard, listed, omitted] = order[..] else {
        panic!("expected the default and two new styles");
    };
    assert!(standard < omitted && omitted < listed);

    null_last_ac1014_dimstyle_entry(&mut bytes, omitted);
    let (version, _, objects) = file_objects(&bytes);
    let source = DimStyleControl::from_objects(version, &objects);
    assert_eq!(source.entries, [standard, listed]);
    assert_eq!(record_kind(&objects, omitted), OBJ_DIMSTYLE);

    let doc = read_document(&bytes);
    assert_document_and_rewrite_order(&doc, &order, "stored unlisted style");
}

#[test]
fn relocated_dimstyle_keeps_its_listed_position() {
    let version = DxfVersion::AC1032;
    let mut source = CadDocument::with_version(version);
    let standard = source.dim_styles.get("Standard").unwrap().handle;
    let other = source.allocate_handle();
    let shared = Handle::new(0x1234);
    assert!(standard < other && other < shared);
    add_style(&mut source, "SharedHandle", shared);
    add_style(&mut source, "Other", other);

    let (bytes, records, _, _) = DwgObjectWriter::new(&source).unwrap().write();
    let offsets = records
        .into_iter()
        .map(|(handle, offset)| (handle, i64::from(offset)))
        .collect();
    let objects = DwgObjectReader::new(bytes, version, offsets).unwrap();
    let control = DimStyleControl::from_objects(version, &objects);
    assert_eq!(control.entries, [standard, shared, other].map(|handle| handle.value()));
    assert_eq!(record_kind(&objects, shared.value()), OBJ_DIMSTYLE);

    let mut doc = CadDocument::with_version(version);
    let mut block = BlockRecord::new("SharedHandle");
    block.handle = shared;
    doc.block_records.add(block).unwrap();
    DwgDocumentBuilder::new(objects).build(&mut doc);

    let moved = doc.dim_styles.get("SharedHandle").expect("relocated style").handle;
    assert_ne!(moved, shared, "reader must relocate the colliding style");
    let expected = [standard, moved, other].map(|handle| handle.value());
    assert_document_and_rewrite_order(&doc, &expected, "relocated style");
}

#[test]
fn annotative_2018_keeps_second_list_order() {
    let original = DimStyleControl::read(ANNOTATIVE_2018);
    let expected = [
        (0x27, DwgReferenceType::HardPointer),
        (0x137, DwgReferenceType::HardPointer),
    ];
    assert_eq!(original.extra_count, 2);
    assert_eq!(original.extras, expected);
    assert!(
        original
            .entries
            .iter()
            .position(|&handle| handle == expected[1].0)
            .unwrap()
            < original
                .entries
                .iter()
                .position(|&handle| handle == expected[0].0)
                .unwrap(),
        "the second list must disagree with the primary entry order"
    );
    let doc = read_document(ANNOTATIVE_2018);
    assert_eq!(
        doc.header.dimstyle_control_pointers,
        expected.map(|(handle, _)| Handle::new(handle)),
        "second list in the document header"
    );
    let written = DimStyleControl::read(&write_document(&doc));
    assert_eq!(written.extra_count, original.extra_count);
    assert_eq!(written.extras, original.extras, "written second list");
}

fn ac1014_primary_entries(objects: &DwgObjectReader) -> Vec<u64> {
    let (handle, _, mut bits) = control_body(objects);
    let count = bits.read_bit_long();
    let entries = (0..count)
        .map(|_| bits.read_handle_reference(handle).0)
        .collect();
    bits.check_error().expect("DIMSTYLE_CONTROL primary entries");
    entries
}

#[test]
fn dimstyle_primary_order_continues_after_a_null_entry() {
    let mut source = CadDocument::with_version(DxfVersion::AC1014);
    let standard = source.dim_styles.get("Standard").unwrap().handle;
    let [low, omitted, middle, high] = std::array::from_fn(|_| source.allocate_handle());
    for (name, handle) in [
        ("High", high),
        ("Omitted", omitted),
        ("Middle", middle),
        ("Low", low),
    ] {
        add_style(&mut source, name, handle);
    }

    let mut bytes = write_document(&source);
    replace_ac1014_dimstyle_entry(&mut bytes, 2, omitted.value(), 0);
    let (version, _, objects) = file_objects(&bytes);
    assert_eq!(version, DxfVersion::AC1014);
    assert_eq!(
        ac1014_primary_entries(&objects),
        [standard.value(), high.value(), 0, middle.value(), low.value()]
    );
    assert_eq!(record_kind(&objects, omitted.value()), OBJ_DIMSTYLE);

    let doc = read_document(&bytes);
    let expected = [standard, high, middle, low, omitted].map(|handle| handle.value());
    assert_document_and_rewrite_order(&doc, &expected, "null in the primary list");
}

#[test]
fn dimstyle_primary_order_survives_all_dwg_format_pairs() {
    let mut mismatches = Vec::new();
    for from in VERSIONS {
        let (bytes, source) = write_unsorted_source(from);
        let mut doc = read_document(&bytes);
        let document = document_order(&doc);
        for to in VERSIONS {
            doc.version = to;
            let converted = write_document(&doc);
            let written = DimStyleControl::read(&converted);
            assert_eq!(written.version, to, "{from:?} to {to:?}: output format");
            let reopened = document_order(&read_document(&converted));
            if document != source || written.entries != source || reopened != source {
                mismatches.push((from, to, source.clone(), document.clone(), written.entries, reopened));
            }
        }
    }
    assert!(
        mismatches.is_empty(),
        "(source format, output format, source record, document, rewritten record, reopened): {mismatches:?}"
    );
}

#[test]
fn dimstyle_primary_order_uses_the_first_occurrence_of_a_handle() {
    let (mut source, mut expected) = new_unsorted_document(DxfVersion::AC1014);
    let omitted = source.allocate_handle();
    add_style(&mut source, "Omitted", omitted);
    let repeated = expected[1];
    let mut bytes = write_document(&source);
    replace_ac1014_dimstyle_entry(&mut bytes, 0, omitted.value(), u8::try_from(repeated).unwrap());
    let (version, _, objects) = file_objects(&bytes);
    assert_eq!(version, DxfVersion::AC1014);
    assert_eq!(ac1014_primary_entries(&objects), [expected[0], repeated, expected[2], repeated]);
    assert_eq!(record_kind(&objects, omitted.value()), OBJ_DIMSTYLE);

    let doc = read_document(&bytes);
    expected.push(omitted.value());
    assert_document_and_rewrite_order(&doc, &expected, "repeated handle in the primary list");
}

#[test]
fn dimstyle_order_survives_recovery_and_failsafe_read() {
    let bytes = include_bytes!("fixtures/issue234/poly_self_intersection.dwg");
    let original = DimStyleControl::read(bytes);
    assert_eq!(original.entries, [0x30, 0x2F], "unsorted source with no Standard entry");
    let expected = [0x30, 0x2F, 0xA9];

    let recovered = DwgReader::from_stream(Cursor::new(bytes))
        .recover()
        .expect("recover drawing")
        .document;
    let failsafe =
        DwgReader::from_stream_with_options(Cursor::new(bytes), DwgReadOptions::failsafe())
            .read()
            .expect("read drawing in failsafe mode");
    let [recovered, failsafe] = [&recovered, &failsafe].map(|doc| {
        assert_eq!(doc.dim_styles.get("Standard").expect("default style").handle.value(), 0xA9);
        let written = DimStyleControl::read(&write_document(doc));
        (document_order(doc), written.entries)
    });
    assert_eq!(
        (
            (recovered.0.as_slice(), recovered.1.as_slice()),
            (failsafe.0.as_slice(), failsafe.1.as_slice()),
        ),
        ((expected.as_slice(), expected.as_slice()), (expected.as_slice(), expected.as_slice())),
        "(recover(), failsafe read), each as (document order, rewritten record order), in hex: {recovered:X?}, {failsafe:X?}"
    );
}

#[test]
fn unlisted_dimstyles_follow_listed_styles_in_decode_order() {
    let mut source = CadDocument::with_version(DxfVersion::AC1014);
    let standard = source.dim_styles.get("Standard").unwrap().handle;
    let [unlisted_low, middle, unlisted_high, high] =
        std::array::from_fn(|_| source.allocate_handle());
    for (name, handle) in [
        ("High", high),
        ("UnlistedHigh", unlisted_high),
        ("Middle", middle),
        ("UnlistedLow", unlisted_low),
    ] {
        add_style(&mut source, name, handle);
    }

    let mut bytes = write_document(&source);
    replace_ac1014_dimstyle_entry(&mut bytes, 2, unlisted_high.value(), 0);
    replace_ac1014_dimstyle_entry(&mut bytes, 0, unlisted_low.value(), 0);
    let (version, _, objects) = file_objects(&bytes);
    assert_eq!(version, DxfVersion::AC1014);
    assert_eq!(
        ac1014_primary_entries(&objects),
        [standard.value(), high.value(), 0, middle.value(), 0]
    );
    for handle in [unlisted_low, unlisted_high] {
        assert_eq!(record_kind(&objects, handle.value()), OBJ_DIMSTYLE);
    }

    let doc = read_document(&bytes);
    let expected =
        [standard, high, middle, unlisted_low, unlisted_high].map(|handle| handle.value());
    assert_document_and_rewrite_order(&doc, &expected, "unlisted style decode order");
}
