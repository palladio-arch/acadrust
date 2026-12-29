//! From AC1021 on, a DWG header stores a handle for each of DIMLTYPE, DIMLTEX1
//! and DIMLTEX2. A file may store no linetype in one or more of these slots.
//! These tests check what the library gives when it reads such a file and
//! writes it again.

use std::io::Cursor;

use acadrust::io::dwg::dwg_stream_writers::header_writer::write_header;
use acadrust::io::dwg::file_headers::{DwgFileHeaderWriterAC18, DwgFileHeaderWriterAC21};
use acadrust::tables::LineType;
use acadrust::types::{DxfVersion, Handle};
use acadrust::{CadDocument, DwgReader, DwgWriter, TableEntry};

const VARIABLES: [&str; 3] = ["DIMLTYPE", "DIMLTEX1", "DIMLTEX2"];
const NO_LINETYPE: (Handle, &str) = (Handle::NULL, "");
const BYBLOCK: &str = "ByBlock";

fn handles(document: &CadDocument) -> [Handle; 3] {
    let h = &document.header;
    [
        h.dim_linetype_handle,
        h.dim_linetype1_handle,
        h.dim_linetype2_handle,
    ]
}

fn names(document: &CadDocument) -> [&str; 3] {
    let h = &document.header;
    [
        &h.dim_linetype_name,
        &h.dim_linetype1_name,
        &h.dim_linetype2_name,
    ]
}

fn set_dimension_linetypes(document: &mut CadDocument, slots: [(Handle, &str); 3]) {
    let h = &mut document.header;
    let [(handle, name), (handle1, name1), (handle2, name2)] = slots;
    h.dim_linetype_handle = handle;
    h.dim_linetype_name = name.into();
    h.dim_linetype1_handle = handle1;
    h.dim_linetype1_name = name1.into();
    h.dim_linetype2_handle = handle2;
    h.dim_linetype2_name = name2.into();
}

fn add_linetype(document: &mut CadDocument, name: &str) -> Handle {
    let mut linetype = LineType::new(name);
    let handle = document.allocate_handle();
    linetype.set_handle(handle);
    document.line_types.add(linetype).expect("add test linetype");
    handle
}

fn write_dwg(document: &CadDocument) -> Vec<u8> {
    DwgWriter::write_to_vec(document).expect("write DWG")
}

fn read_dwg(bytes: Vec<u8>) -> CadDocument {
    DwgReader::from_stream(Cursor::new(bytes))
        .read()
        .expect("read DWG")
}

fn input(version: DxfVersion) -> Vec<u8> {
    let mut document = CadDocument::with_version(version);
    set_dimension_linetypes(&mut document, [NO_LINETYPE; 3]);
    write_dwg(&document)
}

fn byblock_handle(document: &CadDocument) -> Option<Handle> {
    document.line_types.get(BYBLOCK).map(|lt| lt.handle)
}

fn resolved_name(document: &CadDocument, handle: Handle) -> Option<&str> {
    document
        .line_types
        .iter()
        .find(|lt| lt.handle == handle)
        .map(|lt| lt.name.as_str())
}

fn input_names_no_dimension_linetype(version: DxfVersion) {
    let read = read_dwg(input(version));
    assert_eq!(
        handles(&read),
        [Handle::NULL; 3],
        "{version:?} input must store null handles for {VARIABLES:?}"
    );
    assert!(
        !read.line_types.iter().any(|lt| lt.name.is_empty()),
        "{version:?} input must have no unnamed linetype"
    );
}

fn reads_no_name_where_the_file_has_none(version: DxfVersion) {
    let read = read_dwg(input(version));
    assert_eq!(
        names(&read),
        [""; 3],
        "{version:?} first read must give empty names for {VARIABLES:?}"
    );
}

fn writes_none_back(version: DxfVersion) {
    let read = read_dwg(input(version));
    let reread = read_dwg(write_dwg(&read));
    let actual = handles(&reread);
    let byblock = byblock_handle(&reread);
    assert_eq!(
        actual,
        [Handle::NULL; 3],
        "{version:?} second read: {VARIABLES:?} handles {actual:?} must stay null; ByBlock handle {byblock:?}"
    );
}

fn assert_named_slot(
    document: &CadDocument,
    slot: usize,
    expected: &str,
    version: DxfVersion,
    stage: &str,
) {
    let variable = VARIABLES[slot];
    let handle = handles(document)[slot];
    assert!(
        !handle.is_null(),
        "{version:?} {stage}: {variable} must have a handle for {expected:?}"
    );
    assert_eq!(
        resolved_name(document, handle),
        Some(expected),
        "{version:?} {stage}: {variable} handle {handle:?} must resolve to {expected:?}"
    );
    assert_eq!(
        names(document)[slot],
        expected,
        "{version:?} {stage}: {variable} header name"
    );
}

fn keeps_a_named_linetype(version: DxfVersion) {
    let mut document = CadDocument::with_version(version);
    let name = "BATTING";
    let handle = add_linetype(&mut document, name);
    set_dimension_linetypes(&mut document, [(handle, name); 3]);

    let read = read_dwg(write_dwg(&document));
    for slot in 0..VARIABLES.len() {
        assert_named_slot(&read, slot, name, version, "first read");
    }
    let reread = read_dwg(write_dwg(&read));
    for slot in 0..VARIABLES.len() {
        assert_named_slot(&reread, slot, name, version, "second read");
    }
}

fn new_document_keeps_byblock(version: DxfVersion) {
    let read = read_dwg(write_dwg(&CadDocument::with_version(version)));
    let byblock = byblock_handle(&read).expect("new DWG must have a ByBlock linetype");
    assert_eq!(
        handles(&read),
        [byblock; 3],
        "{version:?} new drawing: {VARIABLES:?} must have the ByBlock handle"
    );
    assert_eq!(
        names(&read),
        [BYBLOCK; 3],
        "{version:?} new drawing: {VARIABLES:?} must have the ByBlock name"
    );
}

fn keeps_one_empty_slot(version: DxfVersion, empty: usize) {
    let mut document = CadDocument::with_version(version);
    let mut slots = [NO_LINETYPE; 3];
    let named_slots = slots.iter_mut().enumerate().filter(|(slot, _)| *slot != empty);
    for ((_, slot), name) in named_slots.zip(["BATTING", "TRACKS"]) {
        *slot = (add_linetype(&mut document, name), name);
    }
    assert_mixed_slots(&mut document, version, slots);
}

fn keeps_two_empty_slots(version: DxfVersion, named: usize) {
    let mut document = CadDocument::with_version(version);
    let mut slots = [NO_LINETYPE; 3];
    let name = "BATTING";
    slots[named] = (add_linetype(&mut document, name), name);
    assert_mixed_slots(&mut document, version, slots);
}

fn assert_mixed_slots(
    document: &mut CadDocument,
    version: DxfVersion,
    slots: [(Handle, &str); 3],
) {
    set_dimension_linetypes(document, slots);

    let check = |document: &CadDocument, stage| {
        for (slot, &(_, name)) in slots.iter().enumerate() {
            if !name.is_empty() {
                assert_named_slot(document, slot, name, version, stage);
            }
        }
        for (slot, &(_, name)) in slots.iter().enumerate() {
            if name.is_empty() {
                assert_empty_slot(document, slot, version, stage);
            }
        }
    };

    let read = read_dwg(write_dwg(document));
    check(&read, "first read");
    let reread = read_dwg(write_dwg(&read));
    check(&reread, "second read");
}

fn assert_empty_slot(document: &CadDocument, slot: usize, version: DxfVersion, stage: &str) {
    assert_eq!(
        (handles(document)[slot], names(document)[slot]),
        NO_LINETYPE,
        "{version:?} {stage}: empty slot {} must have a null handle and an empty name",
        VARIABLES[slot]
    );
}

/// `document` written with a header whose three slots hold `slots`, each taken
/// as it is. The library's own save gives a handle that names no linetype
/// another one, so the header is put into the file afterwards.
fn write_with_slots(document: &CadDocument, version: DxfVersion, slots: [Handle; 3]) -> Vec<u8> {
    let file = write_dwg(document);
    let mut header = read_dwg(file.clone()).header;
    [header.dim_linetype_handle, header.dim_linetype1_handle, header.dim_linetype2_handle] = slots;
    let mut reader = DwgReader::from_stream(Cursor::new(&file));
    let info = reader.read_file_header().expect("read file header");
    let header = write_header(version, &header, info.acad_maintenance_version);
    let mut entries: Vec<_> = info.section_descriptors.iter().collect();
    // The list of AC1021 has an order of its own; keep the places in the file.
    entries.sort_by_key(|entry| {
        entry.pages.first().map(|page| info.page_records[&(page.page_number as i32)].0)
    });
    let parts: Vec<_> = entries
        .into_iter()
        .map(|entry| {
            let bytes = if entry.name == "AcDb:Header" {
                header.clone()
            } else {
                reader.get_section_buffer(&entry.name, &info).expect("read part")
            };
            (entry, bytes)
        })
        .collect();
    let mut out = Cursor::new(Vec::new());
    if version == DxfVersion::AC1021 {
        let mut writer = DwgFileHeaderWriterAC21::new(version, &mut out).unwrap();
        for (entry, bytes) in &parts {
            writer.add_section(&mut out, &entry.name, bytes).unwrap();
        }
        writer.write_file(&mut out).unwrap();
    } else {
        let mut writer =
            DwgFileHeaderWriterAC18::new(version, info.acad_maintenance_version, &mut out).unwrap();
        writer.set_code_page(info.code_page);
        for (entry, bytes) in &parts {
            let page = entry.decompressed_size as usize;
            writer.add_section(&mut out, &entry.name, bytes, entry.encoding == 2, page).unwrap();
        }
        writer.write_file(&mut out).unwrap();
    }
    out.into_inner()
}

fn assert_dangling_slot(document: &CadDocument, slot: usize, version: DxfVersion) {
    let variable = VARIABLES[slot];
    let handle = handles(document)[slot];
    assert!(
        !handle.is_null(),
        "{version:?} first read: {variable} must have a non-null handle"
    );
    assert_eq!(
        resolved_name(document, handle),
        None,
        "{version:?} first read: {variable} handle {handle:?} must name no linetype"
    );
    assert_eq!(
        names(document)[slot],
        BYBLOCK,
        "{version:?} first read: {variable} must keep the ByBlock fallback name"
    );
}

fn keeps_the_fallback_for_a_handle_that_names_nothing(version: DxfVersion) {
    let mut document = CadDocument::with_version(version);
    let nothing = document.allocate_handle();

    let read = read_dwg(write_with_slots(&document, version, [nothing; 3]));
    let actual = handles(&read);
    let resolved = actual.map(|handle| resolved_name(&read, handle));
    let header_names = names(&read);
    println!(
        "{version:?} dangling handle first read: {VARIABLES:?} handles {actual:?}, resolved names {resolved:?}, header names {header_names:?}"
    );
    for slot in 0..VARIABLES.len() {
        assert_dangling_slot(&read, slot, version);
    }

    let reread = read_dwg(write_dwg(&read));
    let actual = handles(&reread);
    let byblock = byblock_handle(&reread).expect("reread DWG must have a ByBlock linetype");
    println!(
        "{version:?} dangling handle second read: {VARIABLES:?} handles {actual:?}, ByBlock handle {byblock:?}"
    );
    assert_eq!(
        actual,
        [byblock; 3],
        "{version:?} second read: {VARIABLES:?} must have the ByBlock handle"
    );
}

fn keeps_empty_beside_a_handle_that_names_nothing(version: DxfVersion, empty: usize) {
    let mut document = CadDocument::with_version(version);
    let dangling = (empty + 1) % VARIABLES.len();
    let named = (empty + 2) % VARIABLES.len();
    let mut slots = [Handle::NULL; 3];
    let named_linetype = "TRACKS";
    slots[dangling] = document.allocate_handle();
    slots[named] = add_linetype(&mut document, named_linetype);

    let read = read_dwg(write_with_slots(&document, version, slots));
    assert_named_slot(&read, named, named_linetype, version, "first read");
    assert_dangling_slot(&read, dangling, version);
    let handle = handles(&read)[dangling];
    let resolved = resolved_name(&read, handle);
    println!(
        "{version:?} first read with {} empty: {} names {named_linetype:?}; {} handle {handle:?} resolves to {resolved:?}, header name {:?}",
        VARIABLES[empty],
        VARIABLES[named],
        VARIABLES[dangling],
        names(&read)[dangling]
    );
    assert_empty_slot(&read, empty, version, "first read");

    let reread = read_dwg(write_dwg(&read));
    assert_named_slot(&reread, named, named_linetype, version, "second read");
    let byblock = byblock_handle(&reread).expect("reread DWG must have a ByBlock linetype");
    assert_eq!(
        (handles(&reread)[dangling], names(&reread)[dangling]),
        (byblock, BYBLOCK),
        "{version:?} second read: {} must have the ByBlock handle and name",
        VARIABLES[dangling]
    );
    assert_empty_slot(&reread, empty, version, "second read");
}

macro_rules! cases {
    ($version:ident, $($test:ident => $check:ident $(, $slot:literal)?);+ $(;)?) => {
        $(
            #[test]
            fn $test() {
                $check(DxfVersion::$version $(, $slot)?);
            }
        )+
    };
}

cases!(AC1021,
    ac1021_input_names_no_dimension_linetype => input_names_no_dimension_linetype;
    ac1021_reads_no_name_where_the_file_has_none => reads_no_name_where_the_file_has_none;
    ac1021_writes_none_back => writes_none_back;
    ac1021_keeps_a_named_linetype => keeps_a_named_linetype;
    ac1021_new_document_keeps_byblock => new_document_keeps_byblock;
    ac1021_keeps_dimltype_empty => keeps_one_empty_slot, 0;
    ac1021_keeps_dimltex1_empty => keeps_one_empty_slot, 1;
    ac1021_keeps_dimltex2_empty => keeps_one_empty_slot, 2;
    ac1021_keeps_only_dimltype_named => keeps_two_empty_slots, 0;
    ac1021_keeps_only_dimltex1_named => keeps_two_empty_slots, 1;
    ac1021_keeps_only_dimltex2_named => keeps_two_empty_slots, 2;
    ac1021_keeps_the_fallback_for_a_handle_that_names_nothing => keeps_the_fallback_for_a_handle_that_names_nothing;
    ac1021_keeps_dimltype_empty_beside_a_handle_that_names_nothing => keeps_empty_beside_a_handle_that_names_nothing, 0;
    ac1021_keeps_dimltex1_empty_beside_a_handle_that_names_nothing => keeps_empty_beside_a_handle_that_names_nothing, 1;
    ac1021_keeps_dimltex2_empty_beside_a_handle_that_names_nothing => keeps_empty_beside_a_handle_that_names_nothing, 2;
);
cases!(AC1024,
    ac1024_input_names_no_dimension_linetype => input_names_no_dimension_linetype;
    ac1024_reads_no_name_where_the_file_has_none => reads_no_name_where_the_file_has_none;
    ac1024_writes_none_back => writes_none_back;
    ac1024_keeps_a_named_linetype => keeps_a_named_linetype;
    ac1024_new_document_keeps_byblock => new_document_keeps_byblock;
    ac1024_keeps_dimltype_empty => keeps_one_empty_slot, 0;
    ac1024_keeps_dimltex1_empty => keeps_one_empty_slot, 1;
    ac1024_keeps_dimltex2_empty => keeps_one_empty_slot, 2;
    ac1024_keeps_only_dimltype_named => keeps_two_empty_slots, 0;
    ac1024_keeps_only_dimltex1_named => keeps_two_empty_slots, 1;
    ac1024_keeps_only_dimltex2_named => keeps_two_empty_slots, 2;
    ac1024_keeps_the_fallback_for_a_handle_that_names_nothing => keeps_the_fallback_for_a_handle_that_names_nothing;
    ac1024_keeps_dimltype_empty_beside_a_handle_that_names_nothing => keeps_empty_beside_a_handle_that_names_nothing, 0;
    ac1024_keeps_dimltex1_empty_beside_a_handle_that_names_nothing => keeps_empty_beside_a_handle_that_names_nothing, 1;
    ac1024_keeps_dimltex2_empty_beside_a_handle_that_names_nothing => keeps_empty_beside_a_handle_that_names_nothing, 2;
);
cases!(AC1027,
    ac1027_input_names_no_dimension_linetype => input_names_no_dimension_linetype;
    ac1027_reads_no_name_where_the_file_has_none => reads_no_name_where_the_file_has_none;
    ac1027_writes_none_back => writes_none_back;
    ac1027_keeps_a_named_linetype => keeps_a_named_linetype;
    ac1027_new_document_keeps_byblock => new_document_keeps_byblock;
    ac1027_keeps_dimltype_empty => keeps_one_empty_slot, 0;
    ac1027_keeps_dimltex1_empty => keeps_one_empty_slot, 1;
    ac1027_keeps_dimltex2_empty => keeps_one_empty_slot, 2;
    ac1027_keeps_only_dimltype_named => keeps_two_empty_slots, 0;
    ac1027_keeps_only_dimltex1_named => keeps_two_empty_slots, 1;
    ac1027_keeps_only_dimltex2_named => keeps_two_empty_slots, 2;
    ac1027_keeps_the_fallback_for_a_handle_that_names_nothing => keeps_the_fallback_for_a_handle_that_names_nothing;
    ac1027_keeps_dimltype_empty_beside_a_handle_that_names_nothing => keeps_empty_beside_a_handle_that_names_nothing, 0;
    ac1027_keeps_dimltex1_empty_beside_a_handle_that_names_nothing => keeps_empty_beside_a_handle_that_names_nothing, 1;
    ac1027_keeps_dimltex2_empty_beside_a_handle_that_names_nothing => keeps_empty_beside_a_handle_that_names_nothing, 2;
);
cases!(AC1032,
    ac1032_input_names_no_dimension_linetype => input_names_no_dimension_linetype;
    ac1032_reads_no_name_where_the_file_has_none => reads_no_name_where_the_file_has_none;
    ac1032_writes_none_back => writes_none_back;
    ac1032_keeps_a_named_linetype => keeps_a_named_linetype;
    ac1032_new_document_keeps_byblock => new_document_keeps_byblock;
    ac1032_keeps_dimltype_empty => keeps_one_empty_slot, 0;
    ac1032_keeps_dimltex1_empty => keeps_one_empty_slot, 1;
    ac1032_keeps_dimltex2_empty => keeps_one_empty_slot, 2;
    ac1032_keeps_only_dimltype_named => keeps_two_empty_slots, 0;
    ac1032_keeps_only_dimltex1_named => keeps_two_empty_slots, 1;
    ac1032_keeps_only_dimltex2_named => keeps_two_empty_slots, 2;
    ac1032_keeps_the_fallback_for_a_handle_that_names_nothing => keeps_the_fallback_for_a_handle_that_names_nothing;
    ac1032_keeps_dimltype_empty_beside_a_handle_that_names_nothing => keeps_empty_beside_a_handle_that_names_nothing, 0;
    ac1032_keeps_dimltex1_empty_beside_a_handle_that_names_nothing => keeps_empty_beside_a_handle_that_names_nothing, 1;
    ac1032_keeps_dimltex2_empty_beside_a_handle_that_names_nothing => keeps_empty_beside_a_handle_that_names_nothing, 2;
);

fn keeps_what_it_gives_today(version: DxfVersion) {
    let read = read_dwg(write_dwg(&CadDocument::with_version(version)));
    let actual = handles(&read);
    let header_names = names(&read);
    println!(
        "{version:?} first read: {VARIABLES:?} handles {actual:?}, header names {header_names:?}"
    );
    assert_eq!(
        actual,
        [Handle::NULL; 3],
        "{version:?} stores no handles for {VARIABLES:?}"
    );
    assert_eq!(
        header_names,
        [BYBLOCK; 3],
        "the {version:?} reader keeps the default names for {VARIABLES:?}"
    );
}

cases!(AC1012, ac1012_keeps_what_it_gives_today => keeps_what_it_gives_today);
cases!(AC1014, ac1014_keeps_what_it_gives_today => keeps_what_it_gives_today);
cases!(AC1015, ac1015_keeps_what_it_gives_today => keeps_what_it_gives_today);
cases!(AC1018, ac1018_keeps_what_it_gives_today => keeps_what_it_gives_today);

fn print_fixture_header(path: &str, stage: &str, document: &CadDocument) {
    let handles = handles(document);
    let resolved = handles.map(|handle| resolved_name(document, handle));
    let byblock = byblock_handle(document);
    println!(
        "{path} {stage}: {VARIABLES:?} handles {handles:?}, resolved names {resolved:?}, ByBlock handle {byblock:?}"
    );
}

fn fixture_keeps_header_dimension_linetype_handles(path: &str) {
    let read = DwgReader::from_file(path)
        .expect("open fixture DWG")
        .read()
        .expect("read fixture DWG");
    print_fixture_header(path, "before", &read);
    let reread = read_dwg(write_dwg(&read));
    print_fixture_header(path, "after", &reread);
    assert_eq!(
        handles(&reread),
        handles(&read),
        "{path}: writing the drawing must preserve its {VARIABLES:?} handles"
    );
}

#[test]
fn annotative_2018_keeps_header_dimension_linetype_handles() {
    fixture_keeps_header_dimension_linetype_handles("tests/fixtures/issue177/annotative_2018.dwg");
}

#[test]
fn annotative_block_2013_keeps_header_dimension_linetype_handles() {
    fixture_keeps_header_dimension_linetype_handles(
        "tests/fixtures/issue1583/annotative-block-2013.dwg",
    );
}

#[test]
fn annotative_block_2007_keeps_header_dimension_linetype_handles() {
    fixture_keeps_header_dimension_linetype_handles(
        "tests/fixtures/issue1583/annotative-block-2007.dwg",
    );
}
