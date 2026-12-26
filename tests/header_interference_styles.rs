//! From AC1021 on, a DWG header stores two handles, INTERFEREOBJVS and
//! INTERFEREVPVS, each a hard pointer to a visual style. These tests check what
//! the library gives for them when it reads a DWG and writes it again.

use std::{collections::HashMap, io::Cursor};

use acadrust::io::dwg::dwg_stream_readers::{
    bit_reader::DwgBitReader, handle_reader::read_handles, header_reader::read_header,
    merged_reader::DwgMergedReader,
};
use acadrust::io::dwg::{DwgReferenceType, DwgVersion};
use acadrust::objects::{ObjectType, VisualStyle};
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfVersion, Handle};

const ANNOTATIVE_2018: &str = "tests/fixtures/issue177/annotative_2018.dwg";
const ANNOTATIVE_BLOCK_2013: &str = "tests/fixtures/issue1583/annotative-block-2013.dwg";
const ANNOTATIVE_BLOCK_2007: &str = "tests/fixtures/issue1583/annotative-block-2007.dwg";
const VARIABLES: [&str; 2] = ["INTERFEREOBJVS", "INTERFEREVPVS"];
type StyleReferences = [(u64, DwgReferenceType); 2];

/// Position the header handle stream at the interference style references.
fn interference_style_stream(bytes: &[u8]) -> Option<DwgMergedReader> {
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

    Some(bits)
}

/// Read the references from the header handle stream, which is absent before AC1021.
fn interference_styles(bytes: &[u8]) -> Option<StyleReferences> {
    let mut bits = interference_style_stream(bytes)?;
    let styles = read_style_references(&mut bits);
    bits.check_error().expect("read header handle stream");
    Some(styles)
}

fn read_style_references(bits: &mut DwgMergedReader) -> StyleReferences {
    [bits.read_handle_reference(0), bits.read_handle_reference(0)]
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

fn fixture_document_and_styles(path: &str) -> (CadDocument, [Handle; 2]) {
    let bytes = fixture_bytes(path);
    let styles = interference_styles(&bytes).expect("fixture has interference style slots");
    (
        read_dwg(&bytes),
        styles.map(|(handle, _)| Handle::new(handle)),
    )
}

fn document_styles(document: &CadDocument) -> [Handle; 2] {
    [
        document.header.interference_object_visual_style_handle,
        document.header.interference_viewport_visual_style_handle,
    ]
}

fn set_document_styles(document: &mut CadDocument, [object, viewport]: [Handle; 2]) {
    document.header.interference_object_visual_style_handle = object;
    document.header.interference_viewport_visual_style_handle = viewport;
}

fn expected_references(styles: [Handle; 2]) -> StyleReferences {
    styles.map(|handle| (handle.value(), DwgReferenceType::HardPointer))
}

fn written_object_map(bytes: &[u8]) -> HashMap<u64, i64> {
    let mut reader = DwgReader::from_stream(Cursor::new(bytes));
    let info = reader
        .read_file_header()
        .expect("read written DWG file header");
    let section = reader
        .get_section_buffer("AcDb:Handles", &info)
        .expect("get written AcDb:Handles section");
    read_handles(&section).expect("read written object map")
}

fn assert_written_style_targets(styles: StyleReferences, objects: &HashMap<u64, i64>) {
    for (variable, (handle, _)) in VARIABLES.into_iter().zip(styles) {
        assert!(
            handle == 0 || objects.contains_key(&handle),
            "written {variable} handle {handle:X} must be in AcDb:Handles"
        );
    }
}

fn written_styles(bytes: &[u8]) -> (StyleReferences, HashMap<u64, i64>) {
    let styles = interference_styles(bytes).expect("written DWG has interference style slots");
    let objects = written_object_map(bytes);
    assert_written_style_targets(styles, &objects);
    (styles, objects)
}

fn reads_its_interference_styles(path: &str) {
    let (document, expected) = fixture_document_and_styles(path);
    assert_eq!(
        document_styles(&document),
        expected,
        "{path}: read {VARIABLES:?}"
    );
}

#[test]
fn annotative_2018_reads_its_interference_styles() {
    reads_its_interference_styles(ANNOTATIVE_2018);
}

#[test]
fn annotative_block_2013_reads_its_interference_styles() {
    reads_its_interference_styles(ANNOTATIVE_BLOCK_2013);
}

#[test]
fn annotative_block_2007_reads_its_interference_styles() {
    reads_its_interference_styles(ANNOTATIVE_BLOCK_2007);
}

#[test]
fn writes_the_interference_styles_the_header_names() {
    let (mut document, [object, viewport]) = fixture_document_and_styles(ANNOTATIVE_2018);
    let swapped = [viewport, object];
    set_document_styles(&mut document, swapped);
    let (written, _) = written_styles(&write_dwg(&document));
    assert_eq!(
        written,
        expected_references(swapped),
        "write swapped {VARIABLES:?}"
    );
}

fn keeps_one_interference_style(kept: usize, missing: usize) {
    let (mut document, styles) = fixture_document_and_styles(ANNOTATIVE_2018);
    for omitted in [false, true] {
        let mut requested = styles;
        requested[missing] = if omitted {
            add_unwritten_index_cache(&mut document)
        } else {
            document.allocate_handle()
        };
        set_document_styles(&mut document, requested);

        let (written, _) = written_styles(&write_dwg(&document));
        assert_eq!(
            written[kept],
            (styles[kept].value(), DwgReferenceType::HardPointer),
            "keep {} when {} is unavailable (omitted object: {omitted})",
            VARIABLES[kept],
            VARIABLES[missing]
        );
        assert_eq!(
            written[missing],
            (0, DwgReferenceType::HardPointer),
            "clear unavailable {} (omitted object: {omitted})",
            VARIABLES[missing]
        );
    }
}

#[test]
fn keeps_the_object_style_where_the_viewport_style_is_gone() {
    keeps_one_interference_style(0, 1);
}

#[test]
fn keeps_the_viewport_style_where_the_object_style_is_gone() {
    keeps_one_interference_style(1, 0);
}

#[test]
fn an_interference_style_is_followed_to_its_new_handle() {
    const DESCRIPTION: &str = "Colliding interference style";
    let outcomes = [0, 1].map(|index| {
        let mut document = CadDocument::new();
        let colliding = document.layers.get("0").unwrap().handle;
        let mut style = VisualStyle::new();
        style.handle = colliding;
        style.description = DESCRIPTION.to_owned();
        document
            .objects
            .insert(colliding, ObjectType::VisualStyle(style));
        let mut styles = [Handle::NULL; 2];
        styles[index] = colliding;
        set_document_styles(&mut document, styles);

        document.resolve_references();
        let moved = document
            .objects
            .values()
            .find_map(|object| match object {
                ObjectType::VisualStyle(style) if style.description == DESCRIPTION => {
                    Some(style.handle)
                }
                _ => None,
            })
            .expect("find the moved visual style");
        assert_eq!(document.layers.get("0").unwrap().handle, colliding);
        assert_ne!(
            moved, colliding,
            "the visual style must move, not the layer"
        );
        (document_styles(&document)[index], moved)
    });
    assert_eq!(
        outcomes.map(|(actual, _)| actual),
        outcomes.map(|(_, expected)| expected),
        "{VARIABLES:?} must follow the moved style"
    );
}

#[test]
fn writes_no_style_the_document_does_not_hold() {
    let (mut document, _) = fixture_document_and_styles(ANNOTATIVE_2018);
    let missing = [document.allocate_handle(), document.allocate_handle()];
    set_document_styles(&mut document, missing);
    let (written, _) = written_styles(&write_dwg(&document));
    assert_eq!(written, expected_references([Handle::NULL; 2]));
}

fn add_unwritten_index_cache(document: &mut CadDocument) -> Handle {
    let handle = document.allocate_handle();
    let object = ObjectType::Unknown {
        type_name: "SPATIAL_INDEX".to_owned(),
        handle,
        owner: document.header.named_objects_dict_handle,
        raw_dxf_codes: None,
        raw_dwg_data: Some(vec![0; 8]),
        raw_dwg_handle_bits: 0,
        raw_dwg_version: Some(document.version),
    };
    assert!(document.is_unwritten_object(&object));
    document.objects.insert(handle, object);
    handle
}

#[test]
fn writes_no_style_for_an_object_the_writer_leaves_out() {
    let (mut document, styles) = fixture_document_and_styles(ANNOTATIVE_2018);
    let handle = add_unwritten_index_cache(&mut document);
    for (index, variable) in VARIABLES.into_iter().enumerate() {
        let mut requested = styles;
        requested[index] = handle;
        set_document_styles(&mut document, requested);

        let (written, objects) = written_styles(&write_dwg(&document));
        assert!(
            !objects.contains_key(&handle.value()),
            "{variable}: index cache must not be written"
        );
        assert_eq!(
            written[index],
            (0, DwgReferenceType::HardPointer),
            "clear {variable}, which names the omitted object"
        );
    }
}

fn new_document_names_no_interference_style(version: DxfVersion) {
    let bytes = write_dwg(&CadDocument::with_version(version));
    let (written, _) = written_styles(&bytes);
    assert_eq!(
        written,
        expected_references([Handle::NULL; 2]),
        "{version:?}"
    );
    assert_eq!(
        document_styles(&read_dwg(&bytes)),
        [Handle::NULL; 2],
        "{version:?}"
    );
}

#[test]
fn ac1021_new_document_names_no_interference_style() {
    new_document_names_no_interference_style(DxfVersion::AC1021);
}

#[test]
fn ac1024_new_document_names_no_interference_style() {
    new_document_names_no_interference_style(DxfVersion::AC1024);
}

#[test]
fn ac1027_new_document_names_no_interference_style() {
    new_document_names_no_interference_style(DxfVersion::AC1027);
}

#[test]
fn ac1032_new_document_names_no_interference_style() {
    new_document_names_no_interference_style(DxfVersion::AC1032);
}

fn interference_trailer(bytes: &[u8]) -> (StyleReferences, (u64, DwgReferenceType), i64) {
    let mut bits = interference_style_stream(bytes).expect("DWG has interference style slots");
    let styles = read_style_references(&mut bits);
    let drag_style = bits.read_handle_reference(0);
    bits.check_error().expect("read the final header handle");
    (styles, drag_style, bits.handle_remaining_bits())
}

#[test]
fn the_handle_after_the_two_stays_null() {
    for path in [ANNOTATIVE_2018, ANNOTATIVE_BLOCK_2013, ANNOTATIVE_BLOCK_2007] {
        let original = fixture_bytes(path);
        let rewritten = write_dwg(&read_dwg(&original));
        // The fixtures have further bits that the header reader does not read.
        // The writer ends its handle stream with DRAGVS, then byte padding.
        let (_, (original_drag_style, _), _) = interference_trailer(&original);
        assert_eq!(original_drag_style, 0, "original {path}: DRAGVS must be null");
        let (styles, drag_style, remaining) = interference_trailer(&rewritten);
        assert_eq!(
            drag_style,
            (0, DwgReferenceType::HardPointer),
            "rewritten {path}: DRAGVS must be a null hard pointer"
        );
        assert!(
            (0..8).contains(&remaining),
            "rewritten {path}: {remaining} bits remain after DRAGVS, expected only byte padding"
        );
        assert_written_style_targets(styles, &written_object_map(&rewritten));
    }
}

#[test]
fn annotative_2018_written_as_ac1024_keeps_its_interference_styles() {
    let (mut document, styles) = fixture_document_and_styles(ANNOTATIVE_2018);
    document.version = DxfVersion::AC1024;
    let bytes = write_dwg(&document);
    assert_eq!(&bytes[..6], b"AC1024");
    let (written, objects) = written_styles(&bytes);
    let present = styles.map(|handle| objects.contains_key(&handle.value()));
    let expected = match present {
        [true, true] => styles,
        [false, false] => [Handle::NULL; 2],
        _ => panic!("expected both styles or neither in the AC1024 object map: {present:?}"),
    };
    assert_eq!(
        written,
        expected_references(expected),
        "AC1024 {VARIABLES:?}: original styles in the object map: {present:?}"
    );
    assert_eq!(
        document_styles(&read_dwg(&bytes)),
        expected,
        "AC1024 reread must keep the written {VARIABLES:?} handles"
    );
}
