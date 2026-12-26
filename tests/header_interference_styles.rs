//! From AC1021 on, a DWG header stores two handles, INTERFEREOBJVS and
//! INTERFEREVPVS, each a hard pointer to a visual style. These tests check what
//! the library gives for them when it reads a DWG and writes it again.

use std::io::Cursor;

use acadrust::io::dwg::dwg_stream_readers::{
    bit_reader::DwgBitReader, header_reader::read_header, merged_reader::DwgMergedReader,
};
use acadrust::io::dwg::{DwgReferenceType, DwgVersion};
use acadrust::objects::ObjectType;
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfVersion, Handle};

const ANNOTATIVE_2018: &str = "tests/fixtures/issue177/annotative_2018.dwg";
const ANNOTATIVE_BLOCK_2013: &str = "tests/fixtures/issue1583/annotative-block-2013.dwg";
const ANNOTATIVE_BLOCK_2007: &str = "tests/fixtures/issue1583/annotative-block-2007.dwg";
const VARIABLES: [&str; 2] = ["INTERFEREOBJVS", "INTERFEREVPVS"];
type StyleReferences = [(u64, DwgReferenceType); 2];

/// Read the references from the header handle stream, which is absent before AC1021.
fn interference_styles(bytes: &[u8]) -> Option<StyleReferences> {
    let mut reader = DwgReader::from_stream(Cursor::new(bytes));
    let info = reader.read_file_header().expect("read DWG file header");
    let version = DxfVersion::from_version_string(&info.version_string);
    if version < DxfVersion::AC1021 {
        return None;
    }

    let section = reader
        .get_section_buffer("AcDb:Header", &info)
        .expect("get AcDb:Header section");
    let maintenance = info.acad_maintenance_version;
    let header = read_header(&section, version, maintenance).expect("read AcDb:Header section");

    // The 16-byte sentinel precedes the section size and the optional extra RL.
    let size = i32::from_le_bytes(section[16..20].try_into().expect("header section size")) as usize;
    let start = if DwgVersion::has_section_extra_rl(version, maintenance) {
        24
    } else {
        20
    };
    let mut bits = DwgMergedReader::new(section[start..start + size].to_vec(), version, 0);
    let handles_at = bits.main_mut().read_raw_long();
    bits.setup_text_and_handle(handles_at);

    // In header-reader order: current settings (6), paper/model UCS (6),
    // dimension styles/blocks/linetypes (8), table controls (9), dictionaries
    // (9), then the AC1027+ extra handle and the optional CPSNID.
    let before = 38
        + usize::from(version >= DxfVersion::AC1027)
        + usize::from(header.current_plotstyle_type == 3);
    for _ in 0..before {
        bits.read_handle_reference(0);
    }
    for (name, expected) in [
        ("paper space block", header.paper_space_block_handle),
        ("model space block", header.model_space_block_handle),
        ("ByLayer linetype", header.bylayer_linetype_handle),
        ("ByBlock linetype", header.byblock_linetype_handle),
        ("Continuous linetype", header.continuous_linetype_handle),
    ] {
        assert_eq!(
            bits.read_handle_reference(0).0,
            expected.value(),
            "{version:?}: wrong handle-stream position for {name} before {VARIABLES:?}"
        );
    }

    let styles = [bits.read_handle_reference(0), bits.read_handle_reference(0)];
    bits.check_error().expect("read header handle stream");
    Some(styles)
}

fn fixture_bytes(path: &str) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|error| panic!("read fixture {path}: {error}"))
}

fn read_dwg(bytes: &[u8]) -> CadDocument {
    DwgReader::from_stream(Cursor::new(bytes))
        .read()
        .expect("read DWG drawing")
}

fn write_dwg(document: &CadDocument) -> Vec<u8> {
    DwgWriter::write_to_vec(document).expect("write DWG drawing")
}

fn assert_style_descriptions(document: &CadDocument, references: StyleReferences, stage: &str) {
    for ((variable, (handle, _)), expected) in VARIABLES
        .into_iter()
        .zip(references)
        .zip(["Realistic", "Wireframe"])
    {
        let description = match document.objects.get(&Handle::new(handle)) {
            Some(ObjectType::VisualStyle(style)) => Some(style.description.as_str()),
            _ => None,
        };
        assert_eq!(
            description,
            Some(expected),
            "{stage}: {variable} handle {handle:X} must name a visual style described as {expected:?}"
        );
    }
}

fn names_two_interference_styles(path: &str) {
    let bytes = fixture_bytes(path);
    let references = interference_styles(&bytes).expect("original DWG has both header slots");
    for (variable, (handle, kind)) in VARIABLES.into_iter().zip(references) {
        assert_ne!(handle, 0, "original {variable} must not be null");
        assert_eq!(
            kind,
            DwgReferenceType::HardPointer,
            "original {variable} must be a hard pointer"
        );
    }
    assert_ne!(
        references[0].0, references[1].0,
        "original {VARIABLES:?} must point to different styles"
    );

    let original = read_dwg(&bytes);
    assert_style_descriptions(&original, references, "original");
    let rewritten = read_dwg(&write_dwg(&original));
    assert_style_descriptions(&rewritten, references, "rewritten");
}

fn references_before_and_after(path: &str) -> [Option<StyleReferences>; 2] {
    let bytes = fixture_bytes(path);
    let original = interference_styles(&bytes);
    let rewritten = interference_styles(&write_dwg(&read_dwg(&bytes)));
    [original, rewritten]
}

fn assert_null_interference_styles(path: &str) {
    let [original, rewritten] = references_before_and_after(path);
    for (stage, references) in [("original", original), ("rewritten", rewritten)] {
        assert_eq!(
            references,
            Some([(0, DwgReferenceType::HardPointer); 2]),
            "{stage} {path}: both {VARIABLES:?} slots must be null hard pointers"
        );
    }
}

#[test]
fn annotative_2018_names_two_interference_styles() {
    names_two_interference_styles(ANNOTATIVE_2018);
}

#[test]
fn annotative_2018_keeps_its_interference_styles() {
    let [original, rewritten] = references_before_and_after(ANNOTATIVE_2018);
    assert_eq!(
        rewritten, original,
        "rewritten {VARIABLES:?} references (left) must match the original (right)"
    );
}

#[test]
fn annotative_block_2013_names_two_interference_styles() {
    names_two_interference_styles(ANNOTATIVE_BLOCK_2013);
}

#[test]
fn annotative_block_2013_keeps_its_interference_styles() {
    let [original, rewritten] = references_before_and_after(ANNOTATIVE_BLOCK_2013);
    assert_eq!(
        rewritten, original,
        "rewritten {VARIABLES:?} references (left) must match the original (right)"
    );
}

#[test]
fn annotative_block_2007_names_two_interference_styles() {
    names_two_interference_styles(ANNOTATIVE_BLOCK_2007);
}

#[test]
fn annotative_block_2007_keeps_its_interference_styles() {
    let [original, rewritten] = references_before_and_after(ANNOTATIVE_BLOCK_2007);
    assert_eq!(
        rewritten, original,
        "rewritten {VARIABLES:?} references (left) must match the original (right)"
    );
}

#[test]
fn mpolygon_fixture_keeps_null_interference_styles() {
    assert_null_interference_styles("tests/mpolygon-fixture.dwg");
}

#[test]
fn viewport_status_flags_keeps_null_interference_styles() {
    assert_null_interference_styles("tests/fixtures/viewport-status-flags/viewport-status-flags.dwg");
}

fn ac1018_inline_trailer(bytes: &[u8], stage: &str) -> DwgBitReader {
    let mut reader = DwgReader::from_stream(Cursor::new(bytes));
    let info = reader.read_file_header().expect("read DWG file header");
    let version = DxfVersion::from_version_string(&info.version_string);
    assert_eq!(version, DxfVersion::AC1018, "{stage} fixture must be AC1018");

    let section = reader
        .get_section_buffer("AcDb:Header", &info)
        .expect("get AcDb:Header section");
    let header = read_header(&section, version, info.acad_maintenance_version)
        .expect("read AcDb:Header section");
    let size = u32::from_le_bytes(section[16..20].try_into().expect("header section size")) as usize;
    let mut bits = DwgBitReader::new(section[20..20 + size].to_vec(), DwgVersion::AC18, version);

    // Locate the last five inline handles, which this fixture and its rewrite
    // encode as hard pointers with one byte per handle value. Earlier fields
    // can change encoded length, so the header size is not a useful comparison.
    let preceding_handles = [
        header.paper_space_block_handle,
        header.model_space_block_handle,
        header.bylayer_linetype_handle,
        header.byblock_linetype_handle,
        header.continuous_linetype_handle,
    ];
    let reference_header = (DwgReferenceType::HardPointer.code() << 4) | 1;
    let last_start = bits.remaining_bits() - 16 * preceding_handles.len() as i64;
    let found = (0..=last_start).any(|position| {
        bits.set_position_in_bits(position);
        preceding_handles.iter().all(|handle| {
            bits.read_byte() == reference_header && u64::from(bits.read_byte()) == handle.value()
        })
    });
    assert!(found, "{stage} AC1018 header must contain the block and linetype handles");
    bits
}

fn assert_only_trailer_padding(bits: &DwgBitReader, stage: &str) {
    bits.check_error().expect("read AC1018 inline header trailer");
    let remaining = bits.remaining_bits();
    assert!(
        (0..8).contains(&remaining),
        "{stage} AC1018 header must have only byte padding after the inline trailer; \
         {remaining} bits remain (unexpected {VARIABLES:?} references)"
    );
}

#[test]
fn annotative_columns_2004_has_no_interference_style_slots() {
    let original =
        fixture_bytes("tests/fixtures/annotative-mtext-columns/annotative-columns-2004.dwg");
    let rewritten = write_dwg(&read_dwg(&original));
    assert_eq!(
        interference_styles(&original),
        None,
        "original AC1018 has no {VARIABLES:?} slots"
    );
    assert_eq!(
        interference_styles(&rewritten),
        None,
        "rewritten AC1018 has no {VARIABLES:?} slots"
    );
    // The original may use different trailer values and encodings.
    let mut original_trailer = ac1018_inline_trailer(&original, "original");
    for _ in 0..4 {
        original_trailer.read_bit_short();
    }
    original_trailer.read_bit_long();
    original_trailer.read_bit_long();
    original_trailer.read_bit();
    assert_only_trailer_padding(&original_trailer, "original");

    // The header writer emits four -1 bit shorts (00 followed by a raw
    // short), two zero bit longs (10 with no payload), then one false bit.
    let mut written_trailer = ac1018_inline_trailer(&rewritten, "rewritten");
    for index in 1..=4 {
        assert_eq!(
            (written_trailer.read_2bits(), written_trailer.read_raw_short()),
            (0b00, -1),
            "rewritten AC1018 trailer bit short {index} must encode -1 with a 00 prefix"
        );
    }
    for index in 1..=2 {
        assert_eq!(
            written_trailer.read_2bits(),
            0b10,
            "rewritten AC1018 trailer bit long {index} must encode zero with a 10 prefix"
        );
    }
    assert!(
        !written_trailer.read_bit(),
        "rewritten AC1018 trailer must end with a false bit"
    );
    assert_only_trailer_padding(&written_trailer, "rewritten");
}
