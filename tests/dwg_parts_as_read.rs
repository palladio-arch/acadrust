//! What becomes of AcDb:ObjFreeSpace, AcDb:Template, AcDb:FileDepList and
//! AcDb:SummaryInfo when the library reads a DWG drawing and writes it again.

use std::{collections::HashMap, fs, io::Cursor, path::{Path, PathBuf}};

use acadrust::document::{FileDependency, SummaryInfo};
use acadrust::entities::{EntityType, Line};
use acadrust::io::dwg::{
    dwg_reader::DwgFileHeaderInfo,
    dwg_stream_readers::handle_reader::read_handles,
    file_headers::{DwgFileHeaderWriterAC18, DwgFileHeaderWriterAC21},
};
use acadrust::tables::Layer;
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfVersion, Handle};
use DxfVersion::{AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032};

const FREE: &str = "AcDb:ObjFreeSpace";
const TEMPLATE: &str = "AcDb:Template";
const FILES: &str = "AcDb:FileDepList";
const SUMMARY: &str = "AcDb:SummaryInfo";
const PARTS: [&str; 4] = [FREE, TEMPLATE, FILES, SUMMARY];
const AC18_FORMATS: [DxfVersion; 4] = [AC1018, AC1024, AC1027, AC1032];
const PAGED_FORMATS: [DxfVersion; 5] = [AC1018, AC1021, AC1024, AC1027, AC1032];
const LINEAR_FORMATS: [DxfVersion; 3] = [AC1012, AC1014, AC1015];
const ANONYMOUS: &str = "tests/anonymous-names.dwg";
const COLUMNS_2004: &str = "tests/fixtures/annotative-mtext-columns/annotative-columns-2004.dwg";
const COLUMNS_2007: &str = "tests/fixtures/annotative-mtext-columns/annotative-columns-2007.dwg";
const INLINE_GROUP: &str = "tests/fixtures/associative/r2010-v2-inline-group.dwg";
const ANNOTATIVE_BLOCK: &str = "tests/fixtures/issue1583/annotative-block-2013.dwg";
const CONSTRAINTS: &str = "tests/fixtures/dynamic-blocks/constraints.dwg";
const SHORT_HEADER: &str = "tests/r2004_short_header_trailer.dwg";
const VIEWPORT: &str = "tests/fixtures/viewport-status-flags/viewport-status-flags.dwg";
const LEGACY_ESCAPES: &str = "tests/fixtures/legacy_escapes/ac1018_held_0.dwg";
const R13: &str = "tests/fixtures/proxy_r13_r14/oda_r13.dwg";
const R14: &str = "tests/fixtures/proxy_r13_r14/oda_r14.dwg";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    len: usize,
    pages: Option<u64>, // None for a linear section locator.
}

struct Container<'a> {
    reader: DwgReader<Cursor<&'a [u8]>>,
    info: DwgFileHeaderInfo,
}

impl<'a> Container<'a> {
    fn open(bytes: &'a [u8], version: DxfVersion) -> Self {
        let mut reader = DwgReader::from_stream(Cursor::new(bytes));
        let info = reader.read_file_header().expect("read DWG section map");
        assert_eq!(info.version_string, version.as_str(), "DWG signature");
        Self { reader, info }
    }

    fn entry(&self, name: &str) -> Option<Entry> {
        let mut entries = self.info.section_descriptors.iter().filter(|e| e.name == name);
        if let Some(entry) = entries.next() {
            assert!(entries.next().is_none(), "duplicate {name}");
            return Some(Entry {
                len: usize::try_from(entry.compressed_size).unwrap(),
                pages: Some(entry.page_count),
            });
        }
        self.info.section_locators.get(name).map(|&(_, len)| Entry {
            len: usize::try_from(len).unwrap(),
            pages: None,
        })
    }

    fn bytes(&mut self, name: &str) -> Vec<u8> {
        let entry = self.entry(name).unwrap_or_else(|| panic!("missing {name}"));
        let result = self.reader.get_section_buffer(name, &self.info);
        assert!(result.is_ok(), "refused {name} ({entry:?}): {:?}", result.as_ref().err());
        let bytes = result.unwrap();
        assert_eq!(bytes.len(), entry.len, "{name}: length stated in map");
        bytes
    }

    // Only the census interprets the map in lieu of the public section reader.
    fn census_bytes(&mut self, name: &str, entry: Entry) -> Vec<u8> {
        if entry.pages == Some(0) { vec![0; entry.len] } else { self.bytes(name) }
    }

    fn index(&mut self) -> HashMap<u64, i64> {
        read_handles(&self.bytes("AcDb:Handles")).expect("read handle index")
    }
}

fn fixture(path: &str) -> Vec<u8> { fs::read(path).unwrap_or_else(|e| panic!("fixture {path}: {e}")) }
fn read(bytes: &[u8]) -> CadDocument {
    DwgReader::from_stream(Cursor::new(bytes)).read().expect("read drawing")
}
fn write(doc: &CadDocument) -> Vec<u8> { DwgWriter::write_to_vec(doc).expect("write drawing") }

fn written_part(doc: &CadDocument, name: &str) -> Vec<u8> {
    Container::open(&write(doc), doc.version).bytes(name)
}

fn equal(actual: &[u8], expected: &[u8], context: &str) {
    let first = actual.iter().zip(expected).position(|(a, b)| a != b);
    assert!(actual == expected, "{context}: other bytes (length {} vs {}, first differing shared offset {first:?})", actual.len(), expected.len());
}

fn fixtures(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            fixtures(&entry.path(), files);
        } else if kind.is_file() && entry.path().extension().is_some_and(|ext| ext == "dwg") {
            files.push(entry.path());
        }
    }
}

#[test]
fn control_census_of_repository_drawings() {
    let mut paths = Vec::new();
    fixtures(Path::new("tests"), &mut paths);
    paths.sort();
    assert_eq!(paths.len(), 39, "lowercase DWG fixture census");
    for path in paths {
        let bytes = fs::read(&path).unwrap();
        let doc = read(&bytes);
        let out = write(&doc);
        let mut before = Container::open(&bytes, doc.version);
        let mut after = Container::open(&out, doc.version);
        for name in PARTS {
            let a = before.entry(name);
            let marks = [&before, &after].map(|c| c.info.section_descriptors.iter()
                .find(|entry| entry.name == name).map(|entry| entry.encrypted));
            let b = after.entry(name);
            for mark in marks.into_iter().flatten() {
                assert_eq!(mark, 0, "{} {name}: repository and default-written entry mark", path.display());
            }
            let original = a.map(|e| before.census_bytes(name, e));
            let written = b.map(|e| after.census_bytes(name, e));
            let status = match (&original, &written) {
                (None, None) => "absent",
                (Some(_), None) => "left out",
                (None, Some(_)) => "new",
                (Some(a), Some(b)) if a == b => "same",
                _ => "differs",
            };
            println!("CENSUS\t{}\t{}\t{name}\t{a:?}\t{b:?}\t{status}", path.display(), doc.version.as_str());
            println!("STORAGE\t{}\t{}\t{name}\t{:?}\t{:?}\t{:?}\t{:?}",
                path.display(), doc.version.as_str(), marks[0], marks[1],
                original.as_ref().filter(|bytes| bytes.iter().all(|&b| b == 0)).map(|_| a.unwrap().pages),
                written.as_ref().filter(|bytes| bytes.iter().all(|&b| b == 0)).map(|_| b.unwrap().pages));
        }
    }
}

#[test]
fn subentities_ac1032_keeps_short_free_space_page() {
    let path = "tests/fixtures/subentity-data/subentities-AC1032.dwg";
    let bytes = fixture(path);
    let mut source = Container::open(&bytes, AC1032);
    let expected_entry = Some(Entry { len: 53, pages: Some(1) });
    assert_eq!(source.entry(FREE), expected_entry, "{path}: source short free-space page");
    assert_eq!(entry_mark(&bytes, AC1032, FREE), 0, "{path}: source free-space mark");
    let expected = source.bytes(FREE);
    let written = write(&read(&bytes));
    let mut output = Container::open(&written, AC1032);
    assert_eq!(output.entry(FREE), expected_entry, "{path}: rewrite retains short free-space page");
    assert_eq!(entry_mark(&written, AC1032, FREE), 0, "{path}: rewritten free-space mark");
    assert_fixture_bytes(path, FREE, AC1032, &bytes, &written, &mut output, &expected, 1);
    assert_eq!(
        page_geometry(&written, AC1032, FREE),
        page_geometry(&bytes, AC1032, FREE),
        "{path}: rewrite retains free-space page geometry",
    );
}

fn assert_fixture_part(path: &str, name: &str, present: bool, zero_len: Option<usize>) {
    let bytes = fixture(path);
    let doc = read(&bytes);
    let mut source = Container::open(&bytes, doc.version);
    assert_eq!(source.entry(name).is_some(), present, "{path}: source {name} presence");
    if let Some(len) = zero_len {
        assert_eq!(source.entry(name), Some(Entry { len, pages: Some(0) }), "{path}: source {name} has no page");
    }
    let check = |output: &Container<'_>, iteration| {
        if present {
            assert!(output.entry(name).is_some(), "{path}: rewrite {iteration} missing {name}");
        } else {
            assert!(output.entry(name).is_none(), "{path}: rewrite {iteration} added {name}");
        }
        if let Some(len) = zero_len {
            assert_eq!(output.entry(name), Some(Entry { len, pages: Some(0) }), "{path}: {name} zero storage");
        }
    };
    let first = write(&doc);
    let mut output = Container::open(&first, doc.version);
    check(&output, 1);
    let expected = present.then(|| source.bytes(name));
    if let Some(expected) = &expected {
        if let Some(len) = zero_len { equal(expected, &vec![0; len], name); }
        assert_fixture_bytes(path, name, doc.version, &bytes, &first, &mut output, expected, 1);
    }
    let second = write(&read(&first));
    let mut output = Container::open(&second, doc.version);
    check(&output, 2);
    if let Some(expected) = &expected {
        let previous = if name == FREE {
            Container::open(&first, doc.version).bytes(name)
        } else { expected.clone() };
        assert_fixture_bytes(path, name, doc.version, &first, &second, &mut output, &previous, 2);
    }
}

fn assert_fixture_bytes(
    path: &str, name: &str, version: DxfVersion, source: &[u8], written: &[u8],
    output: &mut Container<'_>, expected: &[u8], iteration: usize,
) {
    let context = format!("{path}: rewrite {iteration} {name}");
    let mut expected = expected.to_vec();
    if name == FREE {
        move_number_between_files(&mut expected, source, written, version, &context);
    }
    equal(&output.bytes(name), &expected, &context);
}

macro_rules! fixture_tests {
    ($($test:ident => $path:expr, $part:ident, $present:expr, $zeros:expr;)*) => {$ (
        #[test]
        fn $test() { assert_fixture_part($path, $part, $present, $zeros); }
    )*};
}

fixture_tests! {
    obj_free_space_columns_2004 => COLUMNS_2004, FREE, true, None;
    obj_free_space_columns_2007 => COLUMNS_2007, FREE, true, None;
    obj_free_space_inline_group_2010 => INLINE_GROUP, FREE, true, None;
    obj_free_space_annotative_block_2013 => ANNOTATIVE_BLOCK, FREE, true, None;
    obj_free_space_constraints_2018 => CONSTRAINTS, FREE, true, None;
    template_columns_2004_zero => COLUMNS_2004, TEMPLATE, true, Some(4);
    template_columns_2007 => COLUMNS_2007, TEMPLATE, true, None;
    template_inline_group_2010_zero => INLINE_GROUP, TEMPLATE, true, Some(4);
    template_annotative_block_2013 => ANNOTATIVE_BLOCK, TEMPLATE, true, None;
    template_constraints_2018 => CONSTRAINTS, TEMPLATE, true, None;
    template_viewport_2018_zero => VIEWPORT, TEMPLATE, true, Some(4);
    template_short_header_2004 => SHORT_HEADER, TEMPLATE, true, None;
    file_dep_list_columns_2004_absent => COLUMNS_2004, FILES, false, None;
    file_dep_list_legacy_escapes_2004_zero => LEGACY_ESCAPES, FILES, true, Some(8);
    file_dep_list_columns_2007_absent => COLUMNS_2007, FILES, false, None;
    file_dep_list_inline_group_2010_zero => INLINE_GROUP, FILES, true, Some(8);
    file_dep_list_annotative_block_2013_absent => ANNOTATIVE_BLOCK, FILES, false, None;
    file_dep_list_anonymous_names_absent => ANONYMOUS, FILES, false, None;
    file_dep_list_viewport_2018_zero => VIEWPORT, FILES, true, Some(8);
    summary_info_short_header_2004 => SHORT_HEADER, SUMMARY, true, None;
    summary_info_anonymous_names_absent => ANONYMOUS, SUMMARY, false, None;
}

fn wide(version: DxfVersion) -> usize { if version >= AC1021 { 2 } else { 1 } }
fn u16_at(bytes: &[u8], at: usize) -> u16 { u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap()) }
fn u32_at(bytes: &[u8], at: usize) -> u32 { u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) }
fn set32(bytes: &mut [u8], at: usize, value: u32) { bytes[at..at + 4].copy_from_slice(&value.to_le_bytes()); }
fn count_bytes(bytes: &[u8]) -> std::ops::Range<usize> { if bytes.len() == 53 { 4..8 } else { 8..16 } }
fn date_at(bytes: &[u8]) -> usize { count_bytes(bytes).end }
fn count(bytes: &[u8]) -> u64 {
    let mut word = [0; 8];
    let slot = &bytes[count_bytes(bytes)];
    word[..slot.len()].copy_from_slice(slot);
    u64::from_le_bytes(word)
}
fn is_count_marker(bytes: &[u8]) -> bool {
    bytes.len() == 53 && u32_at(bytes, 0) == 0xffff_0000 && count(bytes) == 0xffff_0000
}

fn number_fits(bytes: &[u8], delta: u64) -> bool {
    count(bytes).checked_add(delta).is_some_and(|number| bytes.len() != 53 || u32::try_from(number).is_ok())
}

fn move_number(bytes: &mut [u8], old: u64, new: u64, context: &str) -> u64 {
    let delta = new.checked_sub(old).unwrap_or_else(|| panic!("{context}: unexpected lower stored next free handle {old} → {new}"));
    println!("HANDSEED\t{context}\t{old}\t{new}\t{}", if is_count_marker(bytes) { "marker unchanged" } else if delta == 0 { "number unchanged" } else { "number moves" });
    if !is_count_marker(bytes) {
        assert!(number_fits(bytes, delta), "{context}: moved number must fit");
        let number = count(bytes) + delta;
        set_count(bytes, number);
    }
    delta
}

fn move_number_between_files(bytes: &mut [u8], source: &[u8], written: &[u8], version: DxfVersion, context: &str) -> u64 {
    move_number(bytes, stored_next_handle(source, version), stored_next_handle(written, version), context)
}

fn set_count(bytes: &mut [u8], value: u64) {
    let slot = count_bytes(bytes);
    let width = slot.len();
    bytes[slot].copy_from_slice(&value.to_le_bytes()[..width]);
}
fn set_date(bytes: &mut [u8], day: u32, millis: u32) {
    let at = date_at(bytes);
    set32(bytes, at, day);
    set32(bytes, at + 4, millis);
}

fn dependency(stem: &str) -> FileDependency {
    FileDependency {
        feature: "Font".into(), file_name: format!("{stem}.shx"), found_path: String::new(),
        fingerprint_guid: None, version_guid: None, timestamp: 123, file_size: 456,
        affects_graphics: true, reference_count: 2,
    }
}

fn line() -> EntityType { EntityType::Line(Line::from_coords(1., 2., 0., 3., 5., 0.)) }

fn seed(version: DxfVersion, label: &str) -> CadDocument {
    let mut doc = CadDocument::with_version(version);
    doc.header.code_page = "ANSI_1252".into();
    doc.header.template_description = format!("Café {label}");
    doc.header.measurement = 1;
    doc.file_dependencies.push(dependency(&format!("café-{label}")));
    doc.summary_info = SummaryInfo {
        title: format!("Café {label}"), author: "Writer".into(),
        custom_properties: vec![("Finish".into(), "Matte".into())], ..Default::default()
    };
    doc.header.update_date_julian = 2_460_000.25;
    doc.header.universal_update_date_julian = 2_460_000.25;
    doc.add_entity(line()).unwrap();
    doc
}

// Repack logical sections, and verify the whole map and each payload before
// handing the synthetic file to the drawing reader. No preview images to move.
fn repack(
    base: &[u8], version: DxfVersion, changes: &[(&str, Option<&[u8]>)],
    file_list_page_size: Option<usize>,
) -> Vec<u8> {
    let page = file_list_page_size.map(|size| (FILES, size));
    repack_with_pages(base, version, changes, page)
}

fn repack_with_pages(
    base: &[u8], version: DxfVersion, changes: &[(&str, Option<&[u8]>)],
    page: Option<(&str, usize)>,
) -> Vec<u8> {
    let mut input = Container::open(base, version);
    let descriptors = input.info.section_descriptors.clone();
    let sections: Vec<_> = descriptors.iter().filter(|e| !e.name.is_empty()).filter_map(|e| {
        let name = e.name.as_str();
        let bytes = match changes.iter().find(|(part, _)| *part == name) {
            Some((_, bytes)) => bytes.as_ref()?.to_vec(),
            None => input.census_bytes(name, input.entry(name).unwrap()),
        };
        Some((e, bytes))
    }).collect();
    let mut output = Cursor::new(Vec::new());
    if version == AC1021 {
        let mut writer = DwgFileHeaderWriterAC21::new(version, &mut output).unwrap();
        // The AC1021 container constructor uses the same defaults as
        // the fresh document used for its precursor.
        for (e, bytes) in &sections { writer.add_section(&mut output, &e.name, bytes).unwrap(); }
        writer.write_file(&mut output).unwrap();
    } else {
        let mut writer = DwgFileHeaderWriterAC18::new(version, input.info.acad_maintenance_version, &mut output).unwrap();
        writer.set_code_page(input.info.code_page);
        for (e, bytes) in &sections {
            let size = page.filter(|(name, _)| *name == e.name)
                .map_or(e.decompressed_size as usize, |(_, size)| size);
            writer.add_section(&mut output, &e.name, bytes, e.encoding == 2 || size % 32 != 0, size).unwrap();
        }
        writer.write_file(&mut output).unwrap();
    }
    let result = output.into_inner();
    let mut actual = Container::open(&result, version);
    assert_eq!(actual.info.section_descriptors.iter().filter(|e| !e.name.is_empty()).count(), sections.len(), "repacked section count");
    for (e, bytes) in sections {
        let entry = actual.entry(&e.name).expect("repacked section entry");
        equal(&actual.census_bytes(&e.name, entry), &bytes, &format!("repacked {}", e.name));
    }
    for &(part, payload) in changes {
        if payload.is_none() { assert!(actual.entry(part).is_none(), "repack still names {part}"); }
    }
    result
}

struct Made {
    file: Vec<u8>,
    doc: CadDocument,
    original: [Vec<u8>; 4],
}

fn part_bytes(file: &[u8], version: DxfVersion) -> [Vec<u8>; 4] {
    let mut c = Container::open(file, version);
    PARTS.map(|part| c.bytes(part))
}

fn made(version: DxfVersion, label: &str, number: u64, sparse: bool) -> Made {
    make_parts(seed(version, label), number, sparse)
}

fn make_parts(seed: CadDocument, number: u64, sparse: bool) -> Made {
    let version = seed.version;
    let base = write(&seed);
    let [mut free, mut template, mut files, mut summary] = part_bytes(&base, version);
    set_count(&mut free, number);
    set_date(&mut free, 2_450_123, 12_345);
    // The first range word follows the date and range count; it is not a
    // field any caller edit below is supposed to replace.
    set32(&mut free, 25, 0x123);
    let width = wide(version);
    let units = u16_at(&template, 0);
    let end = 2 + width * usize::from(units);
    template.splice(end..end, [0, 0][..width].iter().copied());
    template[..2].copy_from_slice(&(units + 1).to_le_bytes());
    // Nonzero high padding byte in the last record's two-byte flag slot.
    let pad = files.len() - 5;
    assert_eq!(files[pad], 0);
    files[pad] = 0x50;
    if sparse { assert!(files.len() <= 128); files.resize(132, 0); }
    // Empty subject stored with length zero instead of a counted terminator.
    let subject = 2 + width * usize::from(u16_at(&summary, 0));
    assert_eq!(u16_at(&summary, subject), 1);
    summary[subject..subject + 2].fill(0);
    summary.drain(subject + 2..subject + 2 + width);
    let original = [free, template, files, summary];
    let changes = std::array::from_fn::<_, 4, _>(|i| (PARTS[i], Some(original[i].as_slice())));
    let base_parts = part_bytes(&base, version);
    for i in 0..4 { assert_ne!(original[i], base_parts[i], "{} must distinguish carry from rebuild", PARTS[i]); }
    let file = repack(&base, version, &changes, sparse.then_some(128));
    let doc = read(&file);
    assert_eq!(doc.header.update_date_julian, seed.header.update_date_julian);
    assert_eq!(doc.header.template_description, seed.header.template_description);
    assert_eq!(doc.header.measurement, seed.header.measurement);
    assert_eq!(doc.file_dependencies, seed.file_dependencies);
    assert_eq!(doc.summary_info, seed.summary_info);
    assert_eq!(doc.entities().count(), 1);
    Made { file, doc, original }
}

fn keep_all(actual: &[Vec<u8>; 4], expected: &[Vec<u8>; 4], context: &str) {
    let wrong: Vec<_> = (0..4).filter(|&i| actual[i] != expected[i]).map(|i| PARTS[i]).collect();
    assert!(wrong.is_empty(), "{context}: other bytes in {wrong:?}");
}

fn assert_made_round_trip(version: DxfVersion) {
    let a = made(version, "First", 0x1_0023, false);
    let b = made(version, "Second", 0x2_0045, false);
    for source in [&b, &a] {
        let first = write(&source.doc);
        let mut expected = source.original.clone();
        move_number_between_files(&mut expected[0], &source.file, &first, version, "made source first rewrite");
        keep_all(&part_bytes(&first, version), &expected, "made source first rewrite");
        let second = write(&read(&first));
        move_number_between_files(&mut expected[0], &first, &second, version, "made source second rewrite");
        keep_all(&part_bytes(&second, version), &expected, "made source second rewrite");
    }
}

macro_rules! made_round_trips {
    ($($test:ident => $version:ident;)*) => {$ (
        #[test] fn $test() { assert_made_round_trip($version); }
    )*};
}
made_round_trips! {
    ac1018_made_parts_stay_with_their_drawing => AC1018;
    ac1021_made_parts_stay_with_their_drawing => AC1021;
    ac1024_made_parts_stay_with_their_drawing => AC1024;
    ac1027_made_parts_stay_with_their_drawing => AC1027;
    ac1032_made_parts_stay_with_their_drawing => AC1032;
}

#[derive(Clone, Copy, Debug)]
enum Edit { Description, Measurement, AddDependency, RemoveDependency, Title, Property, CodePage, Date }

impl Edit {
    fn apply(self, doc: &mut CadDocument) {
        match self {
            Self::Description => doc.header.template_description = "New description".into(),
            Self::Measurement => doc.header.measurement = 0,
            Self::AddDependency => doc.file_dependencies.push(dependency("extra")),
            Self::RemoveDependency => { doc.file_dependencies.pop().unwrap(); }
            Self::Title => doc.summary_info.title = "New title".into(),
            Self::Property => doc.summary_info.custom_properties[0].1 = "Gloss".into(),
            Self::CodePage => doc.header.code_page = "ANSI_1251".into(),
            Self::Date => {
                doc.header.update_date_julian = 2_460_011.5;
                doc.header.universal_update_date_julian = 2_460_011.5;
            }
        }
    }

    fn changed(self, version: DxfVersion) -> &'static [usize] {
        match self {
            Self::Description | Self::Measurement => &[1],
            Self::AddDependency | Self::RemoveDependency => &[2],
            Self::Title | Self::Property => &[3],
            Self::CodePage if version < AC1021 => &[1, 2, 3],
            Self::CodePage => &[],
            Self::Date => &[0],
        }
    }
}

fn assert_semantics(actual: &CadDocument, expected: &CadDocument) {
    assert_eq!(actual.header.template_description, expected.header.template_description, "template description");
    assert_eq!(actual.header.measurement, expected.header.measurement, "template measurement");
    assert_eq!(actual.file_dependencies, expected.file_dependencies, "file dependencies");
    assert_eq!(actual.summary_info, expected.summary_info, "summary");
}

fn edit_case(version: DxfVersion, edit: Edit, control: bool) {
    let Made { file, mut doc, mut original } = made(version, "Edit", 0x1_0023, false);
    let mut fresh = seed(version, "Edit");
    edit.apply(&mut doc);
    edit.apply(&mut fresh);
    let output = write(&doc);
    let rebuilt = write(&fresh);
    let reread = read(&output);
    let expected_doc = read(&rebuilt);
    let changed = edit.changed(version);
    let mut actual = Container::open(&output, version);
    let mut canonical = Container::open(&rebuilt, version);
    if control {
        assert_semantics(&reread, &expected_doc);
        assert_eq!(actual.info.code_page, canonical.info.code_page, "written code page");
        if matches!(edit, Edit::Date) {
            assert_eq!(reread.header.update_date_julian, 2_460_011.5, "written last-save date");
        }
        for &i in changed.iter().filter(|&&i| i != 0) {
            let part = PARTS[i];
            // For removing the last dependency the independent zero-part
            // regressions check the public read; this control checks contents
            // as read into the drawing and the map's unpadded length.
            if actual.entry(part).is_some_and(|e| e.pages == Some(0)) {
                assert_eq!(actual.entry(part), canonical.entry(part), "{part}: empty section map entry");
                assert_eq!(actual.entry(part).unwrap().len, 8);
            } else {
                let expected = canonical.bytes(part);
                assert_ne!(expected, original[i], "{part}: edit must reject the source bytes");
                equal(&actual.bytes(part), &expected, part);
            }
        }
    } else {
        if matches!(edit, Edit::Date) {
            assert_eq!(reread.header.update_date_julian, 2_460_011.5, "written last-save date");
            set_date(&mut original[0], 2_460_011, 43_200_000);
        } else {
            for &i in changed { original[i] = canonical.census_bytes(PARTS[i], canonical.entry(PARTS[i]).unwrap()); }
        }
        move_number_between_files(&mut original[0], &file, &output, version, "edited paged drawing");
        let bytes = PARTS.map(|part| {
            if actual.entry(part).is_some_and(|e| e.pages == Some(0)) {
                // The empty dependency case has its own named public-reader regression.
                assert_eq!(part, FILES);
                actual.census_bytes(part, actual.entry(part).unwrap())
            } else {
                actual.bytes(part)
            }
        });
        keep_all(&bytes, &original, &format!("{version:?} {edit:?} edit"));
    }
}

macro_rules! edit_tests {
    ($($control:ident, $test:ident => $edit:ident;)*) => {$ (
        #[test] fn $control() { for version in PAGED_FORMATS { edit_case(version, Edit::$edit, true); } }
        #[test] fn $test() { for version in PAGED_FORMATS { edit_case(version, Edit::$edit, false); } }
    )*};
}
edit_tests! {
    control_changed_description_is_written, description_edit_keeps_other_parts => Description;
    control_changed_measurement_is_written, measurement_edit_keeps_other_parts => Measurement;
    control_added_dependency_is_written, dependency_add_keeps_other_parts => AddDependency;
    control_removed_dependency_is_written, dependency_removal_keeps_other_parts => RemoveDependency;
    control_changed_title_is_written, title_edit_keeps_other_parts => Title;
    control_changed_property_is_written, property_edit_keeps_other_parts => Property;
    control_changed_code_page_is_written, code_page_edit_invalidates_only_legacy_text_parts => CodePage;
    control_changed_header_date_is_written, date_edit_updates_only_free_space_date => Date;
}

#[test]
fn ac1021_code_page_edit_keeps_all_four_parts() { edit_case(AC1021, Edit::CodePage, false); }

fn assert_metadata_edit(part: usize, label: &str, edit: impl Fn(&mut CadDocument)) {
    for version in PAGED_FORMATS {
        let mut fresh = seed(version, "Metadata");
        fresh.file_dependencies.push(dependency("Second"));
        let Made { file, mut doc, mut original } = make_parts(fresh.clone(), 0x1_0023, false);
        edit(&mut fresh);
        edit(&mut doc);
        let rebuilt = written_part(&fresh, PARTS[part]);
        assert_ne!(rebuilt, original[part], "{version:?} {label}: edit must distinguish carry from rebuild");
        original[part] = rebuilt;
        let output = write(&doc);
        let reread = read(&output);
        assert_semantics(&reread, &doc);
        move_number_between_files(&mut original[0], &file, &output, version, label);
        keep_all(&part_bytes(&output, version), &original, &format!("{version:?} {label} edit and other parts"));
    }
}

macro_rules! metadata_edits {
    ($part:expr; $($test:ident => $edit:expr;)*) => {$(
        #[test]
        fn $test() { assert_metadata_edit($part, stringify!($test), $edit); }
    )*};
}

metadata_edits! {
    2;
    dependency_feature_edit_keeps_other_parts => |d| d.file_dependencies[0].feature = "Image".into();
    dependency_file_name_edit_keeps_other_parts => |d| d.file_dependencies[0].file_name = "other.shx".into();
    dependency_found_path_edit_keeps_other_parts => |d| d.file_dependencies[0].found_path = "references/other.shx".into();
    dependency_fingerprint_edit_keeps_other_parts => |d| d.file_dependencies[0].fingerprint_guid = Some("11223344-0000-0000-0000-000000000000".into());
    dependency_version_guid_edit_keeps_other_parts => |d| d.file_dependencies[0].version_guid = Some("aabbccdd-0000-0000-0000-000000000000".into());
    dependency_timestamp_edit_keeps_other_parts => |d| d.file_dependencies[0].timestamp += 1;
    dependency_file_size_edit_keeps_other_parts => |d| d.file_dependencies[0].file_size += 1;
    dependency_graphics_flag_edit_keeps_other_parts => |d| d.file_dependencies[0].affects_graphics = false;
    dependency_reference_count_edit_keeps_other_parts => |d| d.file_dependencies[0].reference_count = 9;
    dependency_reordering_keeps_other_parts => |d| d.file_dependencies.swap(0, 1);
}

metadata_edits! {
    3;
    summary_subject_edit_keeps_other_parts => |d| d.summary_info.subject = "New subject".into();
    summary_author_edit_keeps_other_parts => |d| d.summary_info.author = "New author".into();
    summary_keywords_edit_keeps_other_parts => |d| d.summary_info.keywords = "plan sheet".into();
    summary_comments_edit_keeps_other_parts => |d| d.summary_info.comments = "New comment".into();
    summary_last_saved_by_edit_keeps_other_parts => |d| d.summary_info.last_saved_by = "Editor".into();
    summary_revision_number_edit_keeps_other_parts => |d| d.summary_info.revision_number = "B".into();
    summary_hyperlink_base_edit_keeps_other_parts => |d| d.summary_info.hyperlink_base = "references/".into();
    summary_property_name_edit_keeps_other_parts => |d| d.summary_info.custom_properties[0].0 = "Texture".into();
}

#[test]
fn unchanged_header_keeps_the_free_space_parts_own_date() {
    let source = made(AC1018, "Dates", 0x1_0023, false);
    let output = write(&source.doc);
    let actual = Container::open(&output, AC1018).bytes(FREE);
    let at = date_at(&source.original[0]);
    equal(&actual[at..at + 8], &source.original[0][at..at + 8], "unchanged header: free-space date");
}

#[test]
fn submillisecond_header_edit_keeps_free_space_date() {
    let mut source = made(AC1018, "Rounded", 0x1_0023, false);
    let original = source.doc.header.update_date_julian;
    source.doc.header.universal_update_date_julian += 1e-9;
    assert_ne!(source.doc.header.universal_update_date_julian, original);
    let written = write(&source.doc);
    assert_eq!(read(&written).header.update_date_julian, original, "same stored header date");
    move_number_between_files(&mut source.original[0], &source.file, &written, AC1018, "submillisecond last-save edit");
    equal(&Container::open(&written, AC1018).bytes(FREE), &source.original[0], "same stored date must not replace the free-space date");
}

#[derive(Clone, Copy, Debug)]
enum Records { Add, Remove, Layer, Alias, Replace }

impl Records {
    fn apply(self, doc: &mut CadDocument) {
        match self {
            Self::Add => { doc.add_entity(line()).unwrap(); }
            Self::Remove => {
                let handle = doc.entities().next().unwrap().common().handle;
                assert!(doc.remove_entity(handle).is_some());
            }
            Self::Layer => {
                let layer = Layer::new("Extra layer");
                assert!(layer.handle.is_null(), "count an unassigned layer record");
                doc.layers.add(layer).unwrap();
            }
            Self::Alias => {
                let dictionary = doc.named_objects_dictionary().unwrap();
                let existing = dictionary.entries.iter().map(|&(_, h)| h)
                    .find(|h| doc.objects.contains_key(h)).expect("existing dictionary object");
                doc.named_objects_dictionary_mut().unwrap().add_entry("Alias of existing object", existing);
            }
            Self::Replace => {
                Self::Remove.apply(doc);
                Self::Add.apply(doc);
            }
        }
    }
}

fn assert_moved_count(edit: Records) {
    let Made { file, mut doc, original: [mut free, ..] } = made(AC1018, "Count", 0x1_0023, false);
    edit.apply(&mut doc);
    let output = write(&doc);
    let context = format!("{FREE}: {edit:?} follows the stored next free handle");
    let delta = move_number_between_files(&mut free, &file, &output, AC1018, &context);
    let want = u64::from(matches!(edit, Records::Add | Records::Layer | Records::Replace));
    assert_eq!(delta, want, "{context}: fixture must distinguish a spent handle from a record-count change");
    equal(&Container::open(&output, AC1018).bytes(FREE), &free, &context);
}

#[test]
fn free_space_count_moves_for_added_entity() { assert_moved_count(Records::Add); }
#[test]
fn free_space_count_does_not_move_for_removed_entity() { assert_moved_count(Records::Remove); }
#[test]
fn free_space_count_moves_when_an_entity_replaces_another() { assert_moved_count(Records::Replace); }
#[test]
fn free_space_count_moves_for_unassigned_layer() { assert_moved_count(Records::Layer); }
#[test]
fn free_space_count_does_not_move_for_dictionary_alias() { assert_moved_count(Records::Alias); }

#[test]
fn free_space_number_follows_handle_of_writer_registered_appid() {
    use acadrust::xdata::{ExtendedDataRecord, XDataValue};
    const APP: &str = "FREE_SPACE_TEST";
    let mut source = made(AC1018, "AppId", 0x1_0023, false);
    let baseline = write(&source.doc);
    assert!(source.doc.app_ids.get(APP).is_none());
    let mut record = ExtendedDataRecord::new(APP);
    record.add_value(XDataValue::String("new application data".into()));
    source.doc.entities_mut().next().unwrap().common_mut().extended_data.add_record(record);
    assert!(source.doc.app_ids.get(APP).is_none(), "caller still supplied no APPID record");
    let written = write(&source.doc);
    assert!(read(&written).app_ids.get(APP).is_some(), "writer added the APPID record");
    let mut output = Container::open(&written, AC1018);
    assert_eq!(output.index().len(), Container::open(&baseline, AC1018).index().len() + 1);
    let mut expected = source.original[0].clone();
    move_number_between_files(&mut expected, &source.file, &written, AC1018, "writer-registered APPID");
    equal(&output.bytes(FREE), &expected, "writer-registered APPID follows stored next free handle");
}

#[test]
fn free_space_number_follows_next_handle_of_annotative_rebuild() {
    let bytes = fixture(ANNOTATIVE_BLOCK);
    let written = write(&read(&bytes));
    let mut source = Container::open(&bytes, AC1027);
    let mut output = Container::open(&written, AC1027);
    assert_ne!(source.index().len(), output.index().len(), "fixture must change the handle index when rewritten");
    let mut expected = source.bytes(FREE);
    assert_eq!(count(&expected), 226);
    let old = stored_next_handle(&bytes, AC1027);
    let new = stored_next_handle(&written, AC1027);
    assert_eq!((old, new), (1010, 1011), "annotative rebuild's next free handle");
    move_number(&mut expected, old, new, "annotative rebuild");
    assert_eq!(count(&expected), 227);
    equal(&output.bytes(FREE), &expected, "annotative rebuild: number follows header, not index");
}

#[test]
fn constraints_free_space_count_is_not_the_handle_index_size() {
    let bytes = fixture(CONSTRAINTS);
    let written = write(&read(&bytes));
    let mut source = Container::open(&bytes, AC1032);
    let mut output = Container::open(&written, AC1032);
    assert_eq!(source.index().len(), 357, "source handle index");
    let mut expected = source.bytes(FREE);
    assert_eq!(count(&expected), 779, "independent source number");
    assert_eq!(move_number_between_files(&mut expected, &bytes, &written, AC1032, "constraints fixture"), 0);
    assert_eq!(count(&output.bytes(FREE)), 779, "written free-space number, not the index size");
}

fn assert_count_and_date(version: DxfVersion, source: &[u8], mut doc: CadDocument, mut original: Vec<u8>) {
    Records::Add.apply(&mut doc);
    Edit::Date.apply(&mut doc);
    let file = write(&doc);
    assert_eq!(move_number_between_files(&mut original, source, &file, version, "combined paged edit"), 1);
    set_date(&mut original, 2_460_011, 43_200_000);
    equal(&Container::open(&file, version).bytes(FREE), &original,
        &format!("{version:?}: date and number both move; other bytes stay"));
}

#[test]
fn short_paged_free_space_updates_date_and_count_together() {
    let bytes = fixture(INLINE_GROUP);
    let original = Container::open(&bytes, AC1024).bytes(FREE);
    assert_eq!((original.len(), count(&original)), (53, 44));
    assert_count_and_date(AC1024, &bytes, read(&bytes), original);
}

#[test]
fn long_free_space_updates_date_and_count_without_rebuilding_range_words() {
    for version in PAGED_FORMATS {
        let Made { file, doc, original: [free, ..] } = made(version, "Combined", 0x1_0023, false);
        assert_eq!((free.len(), u32_at(&free, 25)), (89, 0x123), "distinctive range word");
        assert_count_and_date(version, &file, doc, free);
    }
}

#[test]
fn marked_short_free_space_updates_date_without_moving_marker() {
    let bytes = fixture(COLUMNS_2004);
    let mut expected = Container::open(&bytes, AC1018).bytes(FREE);
    assert_eq!((expected.len(), u32_at(&expected, 0), count(&expected)), (53, 0xffff_0000, 0xffff_0000));
    let mut doc = read(&bytes);
    Edit::Date.apply(&mut doc);
    set_date(&mut expected, 2_460_011, 43_200_000);
    let file = write(&doc);
    move_number_between_files(&mut expected, &bytes, &file, AC1018, "marker with date edit");
    equal(&Container::open(&file, AC1018).bytes(FREE), &expected, "marked short part: date moves but marker does not");
}

#[test]
fn free_space_count_moves_in_each_paged_format() {
    for version in PAGED_FORMATS {
        let Made { file, mut doc, original: [mut free, ..] } = made(version, "Count", 0x1_0023, false);
        Records::Add.apply(&mut doc);
        let written = write(&doc);
        assert_eq!(move_number_between_files(&mut free, &file, &written, version, "paged entity addition"), 1);
        equal(&Container::open(&written, version).bytes(FREE), &free, &format!("{version:?}: paged number moves"));
    }
}

#[test]
fn free_space_number_follows_a_new_dictionary_objects_high_handle() {
    use acadrust::objects::{Dictionary, ObjectType};
    let Made { file: source, mut doc, original: [mut free, ..] } = made(AC1018, "Object", 0x1_0023, false);
    let handle = Handle::new(0x9000);
    let mut object = Dictionary::new();
    object.handle = handle;
    object.owner = doc.named_objects_dictionary().unwrap().handle;
    assert!(doc.objects.insert(handle, ObjectType::Dictionary(object)).is_none());
    doc.named_objects_dictionary_mut().unwrap().add_entry("Extra", handle);
    let file = write(&doc);
    assert!(read(&file).objects.contains_key(&handle), "written dictionary object");
    assert!(move_number_between_files(&mut free, &source, &file, AC1018, "new dictionary with a high handle") > 1,
        "the source must distinguish one record from the handles consumed");
    equal(&Container::open(&file, AC1018).bytes(FREE), &free, "new dictionary follows stored next free handle, not record count");
}

#[test]
fn free_space_number_follows_a_new_text_styles_handle() {
    let Made { file: source, mut doc, original: [mut free, ..] } = made(AC1018, "Style", 0x1_0023, false);
    doc.text_styles.add(acadrust::tables::TextStyle::new("Extra")).unwrap();
    let file = write(&doc);
    assert!(read(&file).text_styles.get("Extra").is_some(), "written text style");
    assert_eq!(move_number_between_files(&mut free, &source, &file, AC1018, "new text style"), 1);
    equal(&Container::open(&file, AC1018).bytes(FREE), &free, "new text style consumes one handle");
}

#[test]
fn changing_only_time_of_day_updates_free_space_date() {
    let Made { file: source, mut doc, original: [mut free, ..] } = made(AC1018, "Time", 0x1_0023, false);
    doc.header.universal_update_date_julian = 2_460_000.5;
    let file = write(&doc);
    assert_eq!(stored_header_date(&file, AC1018), (2_460_000, 43_200_000));
    move_number_between_files(&mut free, &source, &file, AC1018, "time-of-day edit");
    set_date(&mut free, 2_460_000, 43_200_000);
    equal(&Container::open(&file, AC1018).bytes(FREE), &free, "same day, different time of day");
}

fn assert_rebuilt_free_space(file: &[u8], version: DxfVersion, context: &str) {
    let mut c = Container::open(file, version);
    let mut expected = written_part(&seed(version, "Bounds"), FREE);
    set_count(&mut expected, c.index().len() as u64);
    let (day, millis) = stored_header_date(file, version);
    set_date(&mut expected, day, millis);
    equal(&c.bytes(FREE), &expected, context);
}

fn file_with_higher_next_handle(file: &[u8], version: DxfVersion) -> (Vec<u8>, u64) {
    use acadrust::io::dwg::dwg_stream_writers::header_writer::write_header;
    let mut header = stored_header(file, version);
    let initial = header.handle_seed;
    // Raising HANDSEED through a whole-document write could allocate a real
    // record above the old seed. Instead change just the stored header.
    header.handle_seed = 0x1_0000;
    let mut c = Container::open(file, version);
    assert!(c.index().keys().all(|&handle| handle < initial));
    let new_header = write_header(version, &header, c.info.acad_maintenance_version);
    let source = repack(file, version, &[("AcDb:Header", Some(&new_header))], None);
    assert_eq!(stored_next_handle(&source, version), 0x1_0000, "source declares a high next free handle without any high record");
    (source, initial)
}

fn write_with_lower_next_handle(source: &[u8], version: DxfVersion, initial: u64) -> Vec<u8> {
    let mut doc = read(source);
    doc.header.handle_seed = initial;
    let written = write(&doc);
    let next = stored_next_handle(&written, version);
    assert!(next < stored_next_handle(source, version), "{version:?}: expected lower written next handle, got {next}");
    written
}

#[test]
fn lower_written_next_free_handle_rebuilds_free_space() {
    for version in PAGED_FORMATS {
        let Made { file, .. } = made(version, "Handle bound", 0x1_0023, false);
        let (source, initial) = file_with_higher_next_handle(&file, version);
        let written = write_with_lower_next_handle(&source, version, initial);
        assert_rebuilt_free_space(&written, version, &format!("{version:?}: lower written next handle rebuilds the whole free-space part"));
    }
}

#[test]
fn free_space_count_overflow_rebuilds_part() {
    let Made { file, mut doc, original: [free, ..] } = made(AC1018, "Bounds", u64::MAX, false);
    Records::Add.apply(&mut doc);
    let written = write(&doc);
    let delta = stored_next_handle(&written, AC1018).checked_sub(stored_next_handle(&file, AC1018)).unwrap();
    assert!(delta > 0 && !number_fits(&free, delta), "stored next-handle delta {delta} must overflow the field");
    assert_rebuilt_free_space(&written, AC1018, "64-bit overflow rebuilds the whole free-space part");
}

fn assert_marker_stays(edit: Records) {
    let bytes = fixture(COLUMNS_2004);
    let mut doc = read(&bytes);
    let mut c = Container::open(&bytes, AC1018);
    let mut expected = c.bytes(FREE);
    assert!(is_count_marker(&expected), "source has the no-count marker");
    edit.apply(&mut doc);
    let written = write(&doc);
    move_number_between_files(&mut expected, &bytes, &written, AC1018, "no-count marker");
    equal(&Container::open(&written, AC1018).bytes(FREE), &expected, "free-space marker is not a count");
}

#[test]
fn free_space_count_marker_survives_added_entity() { assert_marker_stays(Records::Add); }
#[test]
fn free_space_count_marker_survives_removed_entity() { assert_marker_stays(Records::Remove); }

fn places(c: &mut Container<'_>) -> (u32, u32) {
    let index = c.index();
    let first = *index.values().min().unwrap();
    let lowest_handle = *index.iter().min_by_key(|(handle, _)| *handle).unwrap().1;
    (first.try_into().unwrap(), lowest_handle.try_into().unwrap())
}

fn assert_legacy_place(source: &[u8], version: DxfVersion, expected_place: u32, split: bool) {
    let mut c = Container::open(source, version);
    let original = c.bytes(FREE);
    let (first, by_handle) = places(&mut c);
    assert_eq!(u32_at(&original, 16), expected_place, "source free-space place");
    assert_eq!(first, expected_place, "source first object record by place");
    assert_eq!(first != by_handle, split, "source distinction between place and handle ordering");
    let mut expected = original;
    let mut previous = source.to_vec();
    for rewrite in 1..=2 {
        let written = write(&read(&previous));
        let mut output = Container::open(&written, version);
        move_number_between_files(&mut expected, &previous, &written, version, "legacy record relocation");
        let (first, by_handle) = places(&mut output);
        if split { assert_ne!(first, by_handle, "written file must distinguish place from handle"); }
        let actual = output.bytes(FREE);
        set32(&mut expected, 16, first);
        assert_eq!(u32_at(&actual, 16), first, "rewrite {rewrite}: free-space place must follow first object record");
        equal(&actual, &expected, "free-space bytes apart from relocated place");
        previous = written;
    }
}

#[test]
fn free_space_oda_r13_place_follows_first_record() { assert_legacy_place(&fixture(R13), AC1012, 0x10f2, false); }
#[test]
fn free_space_oda_r14_place_follows_first_record() { assert_legacy_place(&fixture(R14), AC1014, 0x116d, false); }

fn legacy_source(version: DxfVersion) -> Vec<u8> {
    let mut fresh = seed(version, "Place");
    let handle = Handle::new(0x811);
    fresh.block_records.set_handle(handle);
    fresh.header.block_control_handle = handle;
    write(&fresh)
}

fn with_legacy_place(mut file: Vec<u8>, version: DxfVersion, place: u32) -> Vec<u8> {
    let mut c = Container::open(&file, version);
    let (offset, _) = c.info.section_locators[FREE];
    let at = offset as usize + 16;
    assert_eq!(u32_at(&c.bytes(FREE), 16), 0, "precursor free-space place");
    assert_ne!(place, 0);
    set32(&mut file, at, place);
    assert_eq!(u32_at(&Container::open(&file, version).bytes(FREE), 16), place, "injected free-space place");
    assert_eq!(read(&file).version, version);
    file
}

fn assert_split_legacy_place(version: DxfVersion) {
    let file = legacy_source(version);
    let (first, by_handle) = places(&mut Container::open(&file, version));
    assert_ne!(first, by_handle, "precursor record order distinguishes place from handle");
    assert_legacy_place(&with_legacy_place(file, version, first), version, first, true);
}

#[test]
fn free_space_ac1012_place_is_not_lowest_handle() { assert_split_legacy_place(AC1012); }
#[test]
fn free_space_ac1014_place_is_not_lowest_handle() { assert_split_legacy_place(AC1014); }

fn assert_linear_made_part(version: DxfVersion, part: &str) {
    let mut doc = seed(version, "LinearX");
    let base = write(&doc);
    let mut c = Container::open(&base, version);
    let (offset, size) = c.info.section_locators[part];
    let mut injected = c.bytes(part);
    if part == FREE {
        set_count(&mut injected, 0x1_0023);
        set_date(&mut injected, 2_450_123, 12_345);
    } else {
        let end = 2 + usize::from(u16_at(&injected, 0));
        assert_eq!(injected[end - 1], b'X', "precursor template's last character");
        injected[end - 1] = 0;
        doc.header.template_description.pop();
    }
    let canonical = write(&doc);
    assert_ne!(injected, Container::open(&canonical, version).bytes(part), "linear source differs from rebuild");
    let mut source = base;
    source[offset as usize..(offset + size) as usize].copy_from_slice(&injected);
    equal(&Container::open(&source, version).bytes(part), &injected, "injected linear source");
    let doc = read(&source);
    assert_eq!(doc.header.template_description, format!("Café Linear{}", if part == FREE { "X" } else { "" }));
    assert_eq!(doc.entities().count(), 1);
    let mut input = source;
    let mut output = write(&doc);
    for rewrite in 1..=2 {
        if part == FREE {
            move_number_between_files(&mut injected, &input, &output, version, "made linear rewrite");
        }
        equal(&Container::open(&output, version).bytes(part), &injected, part);
        if rewrite == 1 {
            let next = write(&read(&output));
            input = output;
            output = next;
        }
    }
}

macro_rules! linear_cases {
    ($($test:ident => $version:ident, $part:ident;)*) => {$ (
        #[test] fn $test() { assert_linear_made_part($version, $part); }
    )*};
}

linear_cases! {
    ac1012_made_template_keeps_terminator => AC1012, TEMPLATE;
    ac1014_made_template_keeps_terminator => AC1014, TEMPLATE;
    ac1015_made_template_keeps_terminator => AC1015, TEMPLATE;
    ac1015_made_free_space_keeps_date_and_count => AC1015, FREE;
}

fn inject_linear_free_space(file: &mut [u8], version: DxfVersion, number: u32) -> Vec<u8> {
    let mut c = Container::open(file, version);
    let at = c.info.section_locators[FREE].0 as usize;
    let mut free = c.bytes(FREE);
    assert_eq!(free.len(), 53);
    set_count(&mut free, number.into());
    set_date(&mut free, 2_450_123, 12_345);
    set32(&mut free, 21, 0x123);
    file[at..at + free.len()].copy_from_slice(&free);
    equal(&Container::open(file, version).bytes(FREE), &free, "injected short free-space part");
    free
}

fn linear_parts(version: DxfVersion, number: u32) -> (CadDocument, Vec<u8>, Vec<u8>, u64) {
    let mut file = write(&seed(version, "LinearX"));
    let free = inject_linear_free_space(&mut file, version, number);
    let mut c = Container::open(&file, version);
    let offset = c.info.section_locators[TEMPLATE].0 as usize;
    let mut template = c.bytes(TEMPLATE);
    let end = 2 + usize::from(u16_at(&template, 0));
    assert_eq!(template[end - 1], b'X');
    template[end - 1] = 0;
    file[offset..offset + template.len()].copy_from_slice(&template);
    equal(&Container::open(&file, version).bytes(TEMPLATE), &template, "injected short template");
    let doc = read(&file);
    assert_eq!(doc.header.template_description, "Café Linear");
    assert_eq!(doc.entities().count(), 1);
    (doc, free, template, stored_next_handle(&file, version))
}

fn assert_linear_template_edit(edit: Edit, control: bool) {
    for version in LINEAR_FORMATS {
        let (mut doc, mut free, template, next) = linear_parts(version, 0x1_0023);
        let mut fresh = seed(version, "Linear");
        edit.apply(&mut doc);
        edit.apply(&mut fresh);
        let canonical = write(&fresh);
        let written = write(&doc);
        let mut c = Container::open(&written, version);
        let mut expected = Container::open(&canonical, version);
        let template_rebuilt = expected.bytes(TEMPLATE);
        assert_ne!(template_rebuilt, template, "{version:?}: old template must not suffice after {edit:?}");
        assert_eq!(c.info.code_page, expected.info.code_page);
        equal(&c.bytes(TEMPLATE), &template_rebuilt, &format!("{version:?} linear template after {edit:?}"));
        let reread = read(&written);
        let rebuilt = read(&canonical);
        assert_eq!(reread.header.template_description, rebuilt.header.template_description);
        assert_eq!(reread.header.measurement, rebuilt.header.measurement);
        if !control {
            move_number(&mut free, next, stored_next_handle(&written, version), "linear template edit");
            equal(&c.bytes(FREE), &free, &format!("{version:?}: template edit {edit:?} preserves free space"));
        }
    }
}

#[test]
fn control_linear_template_rebuilds_after_description_unit_and_code_page_edits() {
    for edit in [Edit::Description, Edit::Measurement, Edit::CodePage] {
        assert_linear_template_edit(edit, true);
    }
}

#[test]
fn linear_description_edit_preserves_free_space() { assert_linear_template_edit(Edit::Description, false); }
#[test]
fn linear_measurement_edit_preserves_free_space() { assert_linear_template_edit(Edit::Measurement, false); }
#[test]
fn linear_code_page_edit_rebuilds_template_and_preserves_free_space() {
    assert_linear_template_edit(Edit::CodePage, false);
}

#[test]
fn linear_date_and_count_edits_preserve_template() {
    for version in LINEAR_FORMATS {
        let (mut doc, mut free, template, next) = linear_parts(version, 0x1_0023);
        Records::Add.apply(&mut doc);
        Edit::Date.apply(&mut doc);
        let file = write(&doc);
        let mut c = Container::open(&file, version);
        assert_eq!(move_number(&mut free, next, stored_next_handle(&file, version), "combined linear edit"), 1);
        set_date(&mut free, 2_460_011, 43_200_000);
        equal(&c.bytes(FREE), &free, &format!("{version:?}: short date and count both move"));
        equal(&c.bytes(TEMPLATE), &template, "date and count edits preserve template");
    }
}

#[test]
fn linear_count_overflow_rebuilds_the_whole_part() {
    for version in LINEAR_FORMATS {
        let (mut doc, original, _, next) = linear_parts(version, u32::MAX);
        assert_eq!((count(&original), u32_at(&original, 21)), (u64::from(u32::MAX), 0x123));
        Records::Add.apply(&mut doc);
        let file = write(&doc);
        let delta = stored_next_handle(&file, version).checked_sub(next).unwrap();
        assert!(delta > 0 && !number_fits(&original, delta), "{version:?}: next-handle delta must overflow four-byte field");
        assert_rebuilt_free_space(&file, version, &format!("{version:?}: four-byte overflow rebuilds the whole free-space part"));
    }
}

#[test]
fn legacy_free_space_with_zero_place_preserves_the_whole_part() {
    for version in [AC1012, AC1014] {
        let (doc, mut free, _, next) = linear_parts(version, 0x1_0023);
        assert_eq!(u32_at(&free, 16), 0, "source place is zero");
        let first = write(&doc);
        let first_next = stored_next_handle(&first, version);
        move_number(&mut free, next, first_next, "zero place first write");
        equal(&Container::open(&first, version).bytes(FREE), &free, "zero place, first write");
        let second = write(&read(&first));
        move_number(&mut free, first_next, stored_next_handle(&second, version), "zero place second write");
        equal(&Container::open(&second, version).bytes(FREE), &free, "zero place, second write");
    }
}

#[test]
fn control_zero_legacy_free_space_place_stays_zero() {
    for version in [AC1012, AC1014] {
        let bytes = legacy_source(version);
        for file in [&bytes, &write(&read(&bytes))] {
            assert_eq!(u32_at(&Container::open(file, version).bytes(FREE), 16), 0, "zero free-space place");
        }
    }
}

#[test]
fn invalid_nonzero_legacy_free_space_place_rebuilds_part() {
    for version in [AC1012, AC1014] {
        let bytes = legacy_source(version);
        assert_ne!(places(&mut Container::open(&bytes, version)).0, 1);
        let mut bad = with_legacy_place(bytes, version, 1);
        inject_linear_free_space(&mut bad, version, 0x1_0023);
        let written = write(&read(&bad));
        let mut c = Container::open(&written, version);
        let actual = c.bytes(FREE);
        let mut expected = Container::open(&legacy_source(version), version).bytes(FREE);
        set_count(&mut expected, c.index().len() as u64);
        set_date(&mut expected, 2_460_000, 21_600_000);
        equal(&actual, &expected, "invalid nonzero free-space place rebuilds bytes");
    }
}

fn absent_source(name: &str) -> CadDocument {
    let base = write(&seed(AC1018, "Absent"));
    let file = repack(&base, AC1018, &[(name, None)], None);
    assert!(Container::open(&file, AC1018).entry(name).is_none(), "source must not name {name}");
    read(&file)
}

#[test]
fn absent_template_is_not_added_without_a_ground() {
    let doc = absent_source(TEMPLATE);
    assert!(doc.header.template_description.is_empty());
    let written = write(&doc);
    assert!(Container::open(&written, AC1018).entry(TEMPLATE).is_none(), "added absent {TEMPLATE}");
}

#[test]
fn control_absent_template_can_be_added_by_description_or_measurement() {
    for description in [true, false] {
        let mut doc = absent_source(TEMPLATE);
        if description {
            doc.header.template_description = "Sheet".into();
        } else {
            assert_eq!(doc.header.measurement, 0, "default without a template");
            doc.header.measurement = 1;
        }
        let written = write(&doc);
        let actual = Container::open(&written, AC1018).bytes(TEMPLATE);
        let expected: &[u8] = if description {
            &[5, 0, b'S', b'h', b'e', b'e', b't', 0, 0]
        } else { &[0, 0, 1, 0] };
        equal(&actual, expected, "grounded template");
        let result = read(&written);
        assert_eq!(result.header.template_description, doc.header.template_description);
        assert_eq!(result.header.measurement, doc.header.measurement);
    }
}

fn assert_absent_free_space(edit: Option<Records>, date: bool) {
    for version in PAGED_FORMATS {
        let base = write(&seed(version, "Absent free space"));
        let source = repack(&base, version, &[(FREE, None)], None);
        assert!(Container::open(&source, version).entry(FREE).is_none());
        let mut doc = read(&source);
        if let Some(edit) = edit { edit.apply(&mut doc); }
        if date { Edit::Date.apply(&mut doc); }
        let written = write(&doc);
        assert!(Container::open(&written, version).entry(FREE).is_none(), "{version:?}: added absent {FREE} after {edit:?}, date edit {date}");
    }
}

#[test]
fn absent_free_space_stays_absent_without_edits() { assert_absent_free_space(None, false); }
#[test]
fn absent_free_space_stays_absent_after_entity_added() { assert_absent_free_space(Some(Records::Add), false); }
#[test]
fn absent_free_space_stays_absent_after_date_changed() { assert_absent_free_space(None, true); }

#[test]
fn control_absent_anonymous_names_parts_can_be_added() {
    let file = fixture(ANONYMOUS);
    let c = Container::open(&file, AC1032);
    assert!(c.entry(FILES).is_none() && c.entry(SUMMARY).is_none());
    for name in [FILES, SUMMARY] {
        let mut doc = read(&file);
        let mut fresh = CadDocument::with_version(AC1032);
        if name == FILES {
            doc.file_dependencies.push(dependency("added"));
            fresh.file_dependencies.clone_from(&doc.file_dependencies);
        } else {
            doc.summary_info.title = "Added title".into();
            fresh.summary_info.title.clone_from(&doc.summary_info.title);
        }
        let written = write(&doc);
        let bytes = Container::open(&written, AC1032).bytes(name);
        let canonical = write(&fresh);
        let expected = Container::open(&canonical, AC1032).bytes(name);
        if name == SUMMARY {
            let end = 2 + 2 * usize::from(u16_at(&expected, 0));
            equal(&bytes[..end], &expected[..end], "added summary title");
        } else { equal(&bytes, &expected, "added dependency list"); }
        let reread = read(&written);
        assert_eq!(reread.file_dependencies, doc.file_dependencies);
        assert_eq!(reread.summary_info, doc.summary_info);
    }
}

#[test]
fn only_the_missing_anonymous_names_part_with_a_ground_is_added() {
    let bytes = fixture(ANONYMOUS);
    let mut source = Container::open(&bytes, AC1032);
    assert!(source.entry(FILES).is_none() && source.entry(SUMMARY).is_none());
    let free = source.bytes(FREE);
    let template = source.bytes(TEMPLATE);
    for (added, absent) in [(FILES, SUMMARY), (SUMMARY, FILES)] {
        let mut doc = read(&bytes);
        if added == FILES {
            doc.file_dependencies.push(dependency("added"));
        } else {
            doc.summary_info.author = "New author".into();
        }
        let file = write(&doc);
        let mut c = Container::open(&file, AC1032);
        assert!(c.entry(added).is_some(), "missing grounded {added}");
        assert!(c.entry(absent).is_none(), "added absent {absent} merely because {added} changed");
        c.bytes(added);
        let mut expected_free = free.clone();
        move_number_between_files(&mut expected_free, &bytes, &file, AC1032, "new metadata for anonymous names");
        equal(&c.bytes(FREE), &expected_free, "adding one metadata part preserves free space");
        equal(&c.bytes(TEMPLATE), &template, "adding one metadata part preserves template");
        assert_semantics(&read(&file), &doc);
    }
}

#[test]
fn control_author_alone_supplies_a_missing_summary() {
    let bytes = fixture(ANONYMOUS);
    assert!(Container::open(&bytes, AC1032).entry(SUMMARY).is_none());
    let mut doc = read(&bytes);
    assert_eq!(doc.summary_info, SummaryInfo::default());
    doc.summary_info.author = "New author".into();
    let file = write(&doc);
    let mut fresh = CadDocument::with_version(AC1032);
    fresh.summary_info.author.clone_from(&doc.summary_info.author);
    equal(&Container::open(&file, AC1032).bytes(SUMMARY), &written_part(&fresh, SUMMARY), "author alone supplies summary");
    assert_eq!(read(&file).summary_info, doc.summary_info);
}

#[test]
fn absent_parts_stay_absent_in_ac1021_and_later_ac18_formats() {
    for version in [AC1021, AC1024, AC1027, AC1032] {
        let base = write(&seed(version, "Absent"));
        for part in PARTS {
            let source = repack(&base, version, &[(part, None)], None);
            let mut attempt = write(&read(&source));
            for rewrite in 1..=2 {
                let mut c = Container::open(&attempt, version);
                assert!(c.entry(part).is_none(), "{version:?} rewrite {rewrite} added absent {part}");
                for other in PARTS.into_iter().filter(|name| *name != part) { c.bytes(other); }
                if rewrite == 1 { attempt = write(&read(&attempt)); }
            }
        }
    }
}

const LOCATORS_START: usize = 0x19;
const LOCATOR_BYTES: usize = 9;

fn linear_locator_table(file: &[u8]) -> &[[u8; LOCATOR_BYTES]] {
    let count = u32_at(file, 0x15) as usize;
    assert!(count <= 6, "linear file header locator count");
    file[LOCATORS_START..LOCATORS_START + count * LOCATOR_BYTES].as_chunks().0
}

fn assert_linear_locators(file: &[u8], version: DxfVersion, free: bool, template: bool) {
    assert_eq!(&file[..6], version.as_str().as_bytes(), "linear DWG signature");
    let mut seen = [false; 6];
    for locator in linear_locator_table(file) {
        let id = locator[0] as usize;
        assert!(id < seen.len() && !seen[id], "{version:?}: unexpected or duplicate raw locator {id}");
        seen[id] = true;
        assert!(u32_at(locator, 5) > 0, "{version:?}: locator {id} has zero size instead of being omitted");
    }
    assert_eq!(seen, [true, true, true, free, template, version == AC1015], "{version:?}: raw locator presence");
}

fn linear_without_small_parts(version: DxfVersion) -> Vec<u8> {
    use acadrust::io::dwg::crc::{crc16, CRC16_SEED};
    let mut file = write(&seed(version, "Absent"));
    assert_linear_locators(&file, version, true, true);
    let old_end = LOCATORS_START + linear_locator_table(&file).len() * LOCATOR_BYTES;
    let table: Vec<_> = linear_locator_table(&file).iter().copied()
        .filter(|locator| !matches!(locator[0], 3 | 4)).collect();
    set32(&mut file, 0x15, table.len() as u32);
    let new_end = LOCATORS_START + table.len() * LOCATOR_BYTES;
    file[LOCATORS_START..new_end].copy_from_slice(table.as_flattened());
    let checksum = crc16(CRC16_SEED, &file[..new_end]);
    file[new_end..new_end + 2].copy_from_slice(&checksum.to_le_bytes());
    // Preserve section offsets; the header's list, CRC and sentinel move.
    file.copy_within(old_end + 2..old_end + 18, new_end + 2);
    file[new_end + 18..old_end + 18].fill(0);
    assert_linear_locators(&file, version, false, false);
    let doc = read(&file);
    assert_eq!(doc.entities().count(), 1);
    assert!(doc.header.template_description.is_empty());
    assert_eq!(doc.header.measurement, 0);
    file
}

fn check_linear_omission(ground: Option<Edit>) {
    for version in LINEAR_FORMATS {
        let mut doc = read(&linear_without_small_parts(version));
        Records::Add.apply(&mut doc);
        Edit::Date.apply(&mut doc);
        if let Some(edit) = ground { edit.apply(&mut doc); }
        let first = write(&doc);
        assert_linear_locators(&first, version, false, ground.is_some());
        let reread = read(&first);
        assert_eq!(reread.entities().count(), 2);
        assert_eq!(reread.header.template_description, doc.header.template_description);
        assert_eq!(reread.header.measurement, doc.header.measurement);
        let second = write(&reread);
        assert_linear_locators(&second, version, false, ground.is_some());
        if ground.is_some() {
            let mut fresh = CadDocument::with_version(version);
            fresh.header.template_description.clone_from(&doc.header.template_description);
            fresh.header.measurement = doc.header.measurement;
            let expected = written_part(&fresh, TEMPLATE);
            equal(&Container::open(&first, version).bytes(TEMPLATE), &expected, "grounded template");
            equal(&Container::open(&second, version).bytes(TEMPLATE), &expected, "grounded template on rewrite");
        }
    }
}

#[test]
fn linear_omits_both_raw_locators_without_template_ground() {
    for version in LINEAR_FORMATS {
        let source = linear_without_small_parts(version);
        let first = write(&read(&source));
        assert_linear_locators(&first, version, false, false);
        let second = write(&read(&first));
        assert_linear_locators(&second, version, false, false);
    }
    check_linear_omission(None);
}
#[test]
fn linear_description_restores_only_template_locator() { check_linear_omission(Some(Edit::Description)); }

#[test]
fn linear_units_restore_only_template_locator() {
    for version in LINEAR_FORMATS {
        let mut doc = read(&linear_without_small_parts(version));
        doc.header.measurement = 1;
        let first = write(&doc);
        assert_linear_locators(&first, version, false, true);
        equal(&Container::open(&first, version).bytes(TEMPLATE), &[0, 0, 1, 0], "unit alone supplies template");
        let second = write(&read(&first));
        assert_linear_locators(&second, version, false, true);
        equal(&Container::open(&second, version).bytes(TEMPLATE), &[0, 0, 1, 0], "unit template survives rewrite");
    }
}

#[test]
fn noncanonical_pageless_dependency_list_is_read_at_its_declared_length() {
    let base = write(&seed(AC1018, "Zero list"));
    let zeros = [0; 12];
    let file = repack(&base, AC1018, &[(FILES, Some(&zeros))], None);
    let mut c = Container::open(&file, AC1018);
    assert_empty_storage(&c, FILES, zeros.len());
    equal(&c.bytes(FILES), &zeros, "declared twelve-byte pageless dependency list");
}

fn empty_sections(version: DxfVersion, convert: bool) -> Vec<u8> {
    let mut document = CadDocument::with_version(if convert { AC1021 } else { version });
    document.header.measurement = 0;
    if convert {
        let bytes = write(&document);
        document = read(&bytes);
        assert_eq!(document.dwg_source_version, Some(AC1021));
        assert_ne!(version, AC1021);
        document.version = version;
    }
    write(&document)
}

fn assert_empty_storage(c: &Container<'_>, part: &str, len: usize) {
    assert_eq!(c.entry(part), Some(Entry { len, pages: Some(0) }), "{part}: named with its original zero-page storage");
}

const AC18_SECTION_MAP: u32 = 0x4163_003b;
const AC18_PAGE_MAP: u32 = 0x4163_0e3b;

fn ac18_system_page(file: &[u8], kind: u32) -> (usize, &[u8], usize) {
    let mut pages = (0..file.len().saturating_sub(20)).filter_map(|at| {
        if file[at..at + 4] != kind.to_le_bytes() { return None; }
        let compressed = u32_at(file, at + 8) as usize;
        let logical = u32_at(file, at + 4) as usize;
        (compressed > 0 && (1..=8192).contains(&logical) && u32_at(file, at + 12) == 2)
            .then(|| file.get(at + 20..at + 20 + compressed).map(|data| (at, data, logical)))
            .flatten()
    });
    let page = pages.next().expect("AC18 system page");
    assert!(pages.next().is_none(), "duplicate AC18 system page {kind:#x}");
    page
}

fn ac18_raw_map(file: &[u8]) -> (usize, Vec<u8>) {
    use acadrust::io::dwg::decompressor_ac18::decompress_ac18;
    let (at, data, logical) = ac18_system_page(file, AC18_SECTION_MAP);
    (at, decompress_ac18(data, logical))
}

fn ac18_map_checksum(file: &[u8]) -> (u32, u32) {
    use acadrust::io::dwg::checksum::adler32_checksum;
    let (at, data, _) = ac18_system_page(file, AC18_SECTION_MAP);
    let mut header: [u8; 20] = file[at..at + 20].try_into().unwrap();
    let checksum = u32_at(&header, 16);
    set32(&mut header, 16, 0);
    (checksum, adler32_checksum(adler32_checksum(0, &header), data))
}

fn ac18_descriptor_at(map: &[u8], part: &str) -> usize {
    let mut found = None;
    let mut at = 20;
    for _ in 0..u32_at(map, 0) {
        let field = &map[at + 32..at + 96];
        let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
        if &field[..end] == part.as_bytes() {
            assert!(found.replace(at).is_none(), "raw section map has duplicate {part}");
        }
        at += 96 + 16 * u32_at(map, at + 8) as usize;
    }
    found.unwrap_or_else(|| panic!("raw section map is missing {part}"))
}

fn ac18_raw_mark(file: &[u8], part: &str) -> u32 {
    let (_, map) = ac18_raw_map(file);
    u32_at(&map, ac18_descriptor_at(&map, part) + 28)
}

fn assert_ac18_null_record(file: &[u8]) {
    // Public descriptors omit the nameless first entry.
    let (_, map) = ac18_raw_map(file);
    assert_eq!(u32_at(&map, 20 + 24), 0, "nameless AC18 map record id");
    assert_eq!(&map[20..32], &[0; 12], "nameless AC18 map record size and page count");
    assert_eq!(map[20 + 32], 0, "nameless AC18 map record name");
}

fn assert_empty_read(version: DxfVersion, part: &str, len: usize, convert: bool) {
    let output = empty_sections(version, convert);
    let mut c = Container::open(&output, version);
    if version != AC1021 { assert_empty_storage(&c, part, len); }
    equal(&c.bytes(part), &vec![0; len], &format!("{version:?}: empty {part}"));
}

macro_rules! zeros {
    ($($test:ident => $version:ident, $part:ident, $len:expr, $convert:expr;)*) => {$ (
        #[test] fn $test() { assert_empty_read($version, $part, $len, $convert); }
    )*};
}
zeros! {
    ac1018_new_zero_template_is_read => AC1018, TEMPLATE, 4, false;
    ac1018_new_zero_dependencies_are_read => AC1018, FILES, 8, false;
    ac1024_new_zero_template_is_read => AC1024, TEMPLATE, 4, false;
    ac1024_new_zero_dependencies_are_read => AC1024, FILES, 8, false;
    ac1027_new_zero_template_is_read => AC1027, TEMPLATE, 4, false;
    ac1027_new_zero_dependencies_are_read => AC1027, FILES, 8, false;
    ac1032_new_zero_template_is_read => AC1032, TEMPLATE, 4, false;
    ac1032_new_zero_dependencies_are_read => AC1032, FILES, 8, false;
    ac1018_converted_zero_template_is_read => AC1018, TEMPLATE, 4, true;
    ac1018_converted_zero_dependencies_are_read => AC1018, FILES, 8, true;
    control_ac1021_new_zero_template_is_read => AC1021, TEMPLATE, 4, false;
    control_ac1021_new_zero_dependencies_are_read => AC1021, FILES, 8, false;
}

#[test]
fn control_nonempty_sections_of_new_and_converted_drawings_are_readable() {
    for (version, convert) in [(AC1018, false), (AC1021, false), (AC1024, true)] {
        let file = empty_sections(version, convert);
        let mut c = Container::open(&file, version);
        let names: Vec<_> = c.info.section_descriptors.iter().map(|e| e.name.clone()).collect();
        for name in names {
            let entry = c.entry(&name).unwrap();
            if entry.pages == Some(0) {
                assert!(matches!(name.as_str(), TEMPLATE | FILES), "unexpected pageless section {name}");
            } else {
                c.bytes(&name);
            }
        }
        assert_eq!(read(&file).version, version);
    }
}

#[test]
fn control_ac18_writer_leaves_new_zero_parts_pageless() {
    for version in AC18_FORMATS {
        let output = empty_sections(version, false);
        let c = Container::open(&output, version);
        assert_empty_storage(&c, TEMPLATE, 4);
        assert_empty_storage(&c, FILES, 8);
        assert_ac18_null_record(&output);
    }
}

#[test]
fn ac1018_removed_last_dependency_is_read_as_zeros() {
    let mut doc = made(AC1018, "Removed", 0x1_0023, false).doc;
    Edit::RemoveDependency.apply(&mut doc);
    let written = write(&doc);
    let mut c = Container::open(&written, AC1018);
    assert_empty_storage(&c, FILES, 8);
    equal(&c.bytes(FILES), &[0; 8], "removed last dependency");
}

#[test]
fn control_partial_file_dependency_page_reads_with_zero_tail() {
    let source = made(AC1018, "Sparse", 0x1_0023, true);
    let mut c = Container::open(&source.file, AC1018);
    assert_eq!(c.entry(FILES), Some(Entry { len: 132, pages: Some(1) }));
    let entry = c.info.section_descriptors.iter().find(|e| e.name == FILES).unwrap();
    assert_eq!(entry.decompressed_size, 128);
    assert_eq!(entry.pages[0].offset, 0);
    let bytes = c.bytes(FILES);
    equal(&bytes, &source.original[2], "partial page and omitted zero tail");
    equal(&bytes[128..], &[0; 4], "zero tail");
}

#[test]
fn file_dependency_list_with_omitted_zero_tail_is_carried() {
    let source = made(AC1018, "Sparse", 0x1_0023, true);
    assert_eq!(ac18_page_boundary(&source.file, FILES), (132, 128, 1, 128));
    let written = write(&source.doc);
    assert_eq!(ac18_page_boundary(&written, FILES), (132, 128, 1, 128), "file list covers 128 bytes, not its four trailing zeros");
    equal(&Container::open(&written, AC1018).bytes(FILES), &source.original[2], "carry file list including its zero tail");
}

fn ac18_page_boundary(file: &[u8], part: &str) -> (u64, u32, u32, u64) {
    let (_, map) = ac18_raw_map(file);
    let at = ac18_descriptor_at(&map, part);
    let len = u64::from_le_bytes(map[at..at + 8].try_into().unwrap());
    let pages = u32_at(&map, at + 8);
    let page_size = u32_at(&map, at + 12);
    let end = (0..pages as usize).map(|i| {
        let offset = at + 96 + 16 * i + 8;
        u64::from_le_bytes(map[offset..offset + 8].try_into().unwrap()) + u64::from(page_size)
    }).max().unwrap_or(0);
    (len, page_size, pages, end.min(len))
}

#[test]
fn an_all_zero_dependency_page_that_was_stored_is_carried() {
    let base = write(&seed(AC1018, "Stored zero page"));
    let zeros = [0; 32];
    let source = repack(&base, AC1018, &[(FILES, Some(&zeros))], Some(zeros.len()));
    assert_eq!(ac18_page_boundary(&source, FILES), (32, 32, 1, 32), "source includes one complete zero page");
    equal(&Container::open(&source, AC1018).bytes(FILES), &zeros, "source stored zeros");
    let doc = read(&source);
    assert!(doc.file_dependencies.is_empty());
    let written = write(&doc);
    assert_eq!(ac18_page_boundary(&written, FILES), (32, 32, 1, 32), "carry the complete zero page");
    equal(&Container::open(&written, AC1018).bytes(FILES), &zeros, "carried stored zeros");
}

#[test]
fn control_columns_2004_zero_template_stays_pageless() {
    let source = fixture(COLUMNS_2004);
    let original = ac18_page_boundary(&source, TEMPLATE);
    assert_eq!((original.0, original.2, original.3), (4, 0, 0));
    let written = write(&read(&source));
    assert_eq!(ac18_page_boundary(&written, TEMPLATE), original, "a template with no page keeps that storage");
}

fn ac18_with_mark(source: &[u8], part: &str, mark: u32) -> Vec<u8> {
    use acadrust::io::dwg::{checksum::adler32_checksum, compression::DwgLZ77AC18Compressor};
    let (at, mut map) = ac18_raw_map(source);
    let field = ac18_descriptor_at(&map, part) + 28;
    assert_eq!(u32_at(&map, field), 0, "plain precursor mark");
    set32(&mut map, field, mark);
    let packed = DwgLZ77AC18Compressor::new().compress(&map, 0, map.len());
    let (next, _, _) = ac18_system_page(source, AC18_PAGE_MAP);
    let mut file = source.to_vec();
    assert!(at + 20 + packed.len() <= next, "marked section map fits before page map");
    set32(&mut file, at + 8, u32::try_from(packed.len()).unwrap());
    set32(&mut file, at + 16, 0);
    let checksum = adler32_checksum(adler32_checksum(0, &file[at..at + 20]), &packed);
    set32(&mut file, at + 16, checksum);
    file[at + 20..at + 20 + packed.len()].copy_from_slice(&packed);
    let (stored, computed) = ac18_map_checksum(&file);
    assert_eq!(stored, computed, "marked source has a valid on-disk map checksum");
    assert_eq!(ac18_raw_mark(&file, part), mark, "injected raw mark for {part}");
    file
}

fn ac21_edit_descriptor(source: &[u8], part: &str, edit: impl FnOnce(&mut [u8])) -> Vec<u8> {
    use acadrust::io::dwg::{
        compressor_ac21::compress_ac21,
        crc::{dwg_ac21_header_crc64, dwg_ac21_mirrored_crc64, dwg_ac21_normal_crc64},
        decompressor_ac21::decompress_ac21,
        reed_solomon::{reed_solomon_decode, reed_solomon_encode, RS_SYSTEM_PRIM_POLY},
    };
    const HEADER_AREA: usize = 0x480;
    const K: usize = 239;
    const N: usize = 255;
    let c = Container::open(source, AC1021);
    let mut metadata = c.info.ac21_metadata.clone().unwrap();
    let record = |id| {
        let (offset, size) = c.info.page_records[&(id as i32)];
        (HEADER_AREA + offset as usize, size as usize)
    };
    let (at, capacity) = record(metadata.sections_map_id);
    let (copy_at, copy_capacity) = record(metadata.sections_map2_id);
    let old_compressed = metadata.sections_map_size_compressed as usize;
    let old_aligned = old_compressed.next_multiple_of(8);
    let old_factor = (old_aligned * metadata.sections_map_correction_factor as usize).div_ceil(K);
    let mut decoded = vec![0; old_factor * K];
    reed_solomon_decode(&source[at..at + old_factor * N], &mut decoded, old_factor, K);
    let logical = metadata.sections_map_size_uncompressed as usize;
    let mut map = vec![0; logical];
    if old_compressed == logical {
        map.copy_from_slice(&decoded[..logical]);
    } else {
        decompress_ac21(&decoded, 0, old_compressed as u32, &mut map);
    }
    let name: Vec<_> = part.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let offset = map.windows(name.len()).position(|w| w == name).expect("named section in raw AC1021 map");
    let descriptor = &map[offset - 64..offset];
    let name_len = u64::from_le_bytes(descriptor[32..40].try_into().unwrap()) as usize;
    let pages = u64::from_le_bytes(descriptor[56..64].try_into().unwrap()) as usize;
    assert!(name_len >= name.len());
    edit(&mut map[offset - 64..offset + name_len + 56 * pages]);
    let compressed = compress_ac21(&map);
    assert!(compressed.len() < map.len());
    let aligned = compressed.len().next_multiple_of(8);
    let copies = ((capacity.min(copy_capacity) / N) * K) / aligned;
    assert!(copies >= 2, "rewritten section map fits both existing allocations with redundant copies");
    let factor = (aligned * copies).div_ceil(K);
    let mut padded = vec![0; factor * K];
    for slot in padded[..aligned * copies].chunks_exact_mut(aligned) {
        slot[..compressed.len()].copy_from_slice(&compressed);
    }
    let mut file = source.to_vec();
    for offset in [at, copy_at] {
        reed_solomon_encode(&padded, &mut file[offset..offset + factor * N], factor, K, RS_SYSTEM_PRIM_POLY);
    }
    metadata.sections_map_size_compressed = compressed.len() as u64;
    metadata.sections_map_correction_factor = copies as u64;
    metadata.sections_map_crc_uncompressed = dwg_ac21_mirrored_crc64(metadata.crc_seed, logical as u32, &map);
    metadata.sections_map_crc_compressed = dwg_ac21_mirrored_crc64(metadata.crc_seed, compressed.len() as u32, &compressed);
    metadata.header_crc64 = dwg_ac21_header_crc64(&metadata.to_bytes());
    let raw = metadata.to_bytes();

    // The header permits an uncompressed metadata block. Retain its
    // checking sequence; restate the metadata, size, and integrity fields
    // in both copies without relocating any data page.
    let mut header = [0; 3 * K];
    reed_solomon_decode(&source[0x80..HEADER_AREA], &mut header, 3, K);
    header[16..24].copy_from_slice(&dwg_ac21_normal_crc64(0, raw.len() as u32, &raw).to_le_bytes());
    header[24..28].copy_from_slice(&(-(raw.len() as i32)).to_le_bytes());
    header[28..32].fill(0);
    header[32..32 + raw.len()].copy_from_slice(&raw);
    let block = (32 + raw.len()).next_multiple_of(8);
    header.copy_within(..block, block);
    for offset in [0x80, HEADER_AREA + metadata.header2_offset as usize] {
        reed_solomon_encode(&header, &mut file[offset..offset + 3 * N], 3, K, RS_SYSTEM_PRIM_POLY);
    }
    file
}

fn ac21_partition(base: &[u8], part: &str, payload: &[u8], size: usize) -> Vec<u8> {
    const PAGE_AREA: usize = 0x480;
    let default_size = page_geometry(base, AC1021, part).1 as usize;
    let chunks = payload.len().div_ceil(size);
    // Have the public writer allocate the right number of data pages. Then
    // obtain one real, position-independent data page for each small chunk
    // from that same writer, and use the existing page-map allocations.
    let mut temporary = payload.to_vec();
    temporary.resize(default_size * chunks, 0);
    let precursor = repack(base, AC1021, &[(part, Some(&temporary))], None);
    let container = Container::open(&precursor, AC1021);
    let descriptor = container.info.section_descriptors.iter().find(|e| e.name == part).unwrap();
    assert_eq!(descriptor.pages.len(), chunks);
    let mut page_bytes = Vec::with_capacity(chunks);
    for (data, page) in payload.chunks(size).zip(&descriptor.pages) {
        let mut stream = Cursor::new(Vec::new());
        let mut writer = DwgFileHeaderWriterAC21::new(AC1021, &mut stream).unwrap();
        writer.add_section(&mut stream, part, data).unwrap();
        writer.write_file(&mut stream).unwrap();
        let packed = stream.into_inner();
        let c = Container::open(&packed, AC1021);
        let entry = c.info.section_descriptors.iter().find(|e| e.name == part).unwrap();
        assert_eq!((entry.encoding, entry.pages.len()), (descriptor.encoding, 1));
        let stored = entry.pages[0].clone();
        let (offset, len) = c.info.page_records[&(stored.page_number as i32)];
        let (slot, capacity) = container.info.page_records[&(page.page_number as i32)];
        assert!(len <= capacity, "{part}: small AC1021 page fits its slot");
        let start = PAGE_AREA + offset as usize;
        page_bytes.push((stored, PAGE_AREA + slot as usize, packed[start..start + len as usize].to_vec()));
    }
    let mut output = ac21_edit_descriptor(&precursor, part, |entry| {
        let put = |target: &mut [u8], value: u64| target.copy_from_slice(&value.to_le_bytes());
        put(&mut entry[..8], payload.len() as u64);
        put(&mut entry[8..16], size as u64);
        let names = u64::from_le_bytes(entry[32..40].try_into().unwrap()) as usize;
        for (i, (page, _, _)) in page_bytes.iter().enumerate() {
            let row = &mut entry[64 + names + 56 * i..][..56];
            put(&mut row[0..8], (size * i) as u64);
            put(&mut row[8..16], size as u64);
            // Keep the page ID and its file allocation from the precursor.
            put(&mut row[24..32], page.decompressed_size);
            put(&mut row[32..40], page.compressed_size);
            put(&mut row[40..48], page.checksum);
            put(&mut row[48..56], page.crc);
        }
    });
    for (_, offset, bytes) in page_bytes {
        output[offset..offset + bytes.len()].copy_from_slice(&bytes);
    }
    equal(&Container::open(&output, AC1021).bytes(part), payload, "repartitioned AC1021 logical bytes");
    output
}

fn entry_mark(file: &[u8], version: DxfVersion, part: &str) -> u64 {
    if version != AC1021 { return ac18_raw_mark(file, part).into(); }
    let c = Container::open(file, version);
    c.info.section_descriptors.iter().find(|e| e.name == part)
        .unwrap_or_else(|| panic!("{version:?}: missing raw entry {part}")).encrypted
}

fn file_with_mark(file: &[u8], version: DxfVersion, part: &str, mark: u32) -> Vec<u8> {
    if version != AC1021 { return ac18_with_mark(file, part, mark); }
    let result = ac21_edit_descriptor(file, part, |entry| {
        assert_eq!(&entry[16..24], &[0; 8]);
        entry[16..24].copy_from_slice(&u64::from(mark).to_le_bytes());
    });
    assert_eq!(entry_mark(&result, version, part), u64::from(mark), "injected AC1021 entry mark");
    result
}

fn file_list_marked_two_in(version: DxfVersion) -> Made {
    let source = made(version, "Marked file list", 0x1_0023, false);
    let file = file_with_mark(&source.file, version, FILES, 2);
    let doc = read(&file);
    assert_semantics(&doc, &source.doc);
    Made { file, doc, original: source.original }
}

fn file_list_marked_two() -> Made { file_list_marked_two_in(AC1018) }

#[test]
fn carried_plain_file_list_preserves_its_raw_mark_two() {
    let source = file_list_marked_two();
    let written = write(&source.doc);
    assert_eq!(ac18_raw_mark(&written, FILES), 2, "carried plain list must retain raw mark 2");
}

#[test]
fn plain_file_list_with_mark_two_is_read_as_a_single_section() {
    let source = file_list_marked_two();
    let written = write(&source.doc);
    for (label, file) in [("source", &source.file), ("rewrite", &written)] {
        assert_eq!(ac18_raw_mark(file, FILES), 2, "{label}: plain file-list mark");
        equal(&Container::open(file, AC1018).bytes(FILES), &source.original[2], &format!("{label}: read plain file list marked 2"));
    }
}

#[test]
fn control_rebuilt_file_list_uses_the_default_plain_mark() {
    let mut source = file_list_marked_two();
    source.doc.file_dependencies[0].reference_count = 9;
    let written = write(&source.doc);
    assert_eq!(ac18_raw_mark(&written, FILES), 0, "rebuilt plain list uses the default mark");
    let mut fresh = seed(AC1018, "Marked file list");
    fresh.file_dependencies[0].reference_count = 9;
    equal(&Container::open(&written, AC1018).bytes(FILES), &written_part(&fresh, FILES), "marked source's edited dependency list is rebuilt");
}

#[derive(Clone, Copy, Debug)]
enum StorageCase { Multiple, OmittedTail, StoredZeros, Pageless }

const STORAGE_CASES: [StorageCase; 4] = [
    StorageCase::Multiple, StorageCase::OmittedTail, StorageCase::StoredZeros, StorageCase::Pageless,
];

fn page_geometry(file: &[u8], version: DxfVersion, part: &str) -> (u64, u32, u32, u64) {
    if version != AC1021 {
        return ac18_page_boundary(file, part);
    }
    let c = Container::open(file, version);
    let e = c.info.section_descriptors.iter().find(|e| e.name == part)
        .unwrap_or_else(|| panic!("{version:?}: missing {part} map entry"));
    let end = e.pages.iter().map(|p| p.offset + p.decompressed_size).max().unwrap_or(0);
    (e.compressed_size, e.decompressed_size as u32, e.page_count as u32, end.min(e.compressed_size))
}

fn storage_source(version: DxfVersion, part: usize, layout: StorageCase) -> (Vec<u8>, Vec<u8>) {
    let name = PARTS[part];
    let s = made(version, "A long description for a partitioned DWG section", 0x1_0023, false);
    let (base, _) = if name == FREE {
        file_with_higher_next_handle(&s.file, version)
    } else { (s.file, 0) };
    let mut payload = s.original[part].clone();
    let canonical_size = page_geometry(&base, version, name).1 as usize;
    let zero_len = [89, 4, 8, 64][part];
    let page = match layout {
        StorageCase::Multiple => {
            // Full pages remain stored even if their padding is zero.
            if version != AC1021 && name != FREE {
                payload.resize(payload.len().next_multiple_of(32), 0);
            }
            32
        }
        StorageCase::OmittedTail => {
            payload.resize(payload.len().next_multiple_of(32) + 4, 0);
            32
        }
        StorageCase::StoredZeros => {
            payload = vec![0; zero_len];
            zero_len
        }
        StorageCase::Pageless => {
            payload = vec![0; zero_len];
            128
        }
    };
    let file = if version == AC1021 && matches!(layout, StorageCase::Multiple) {
        ac21_partition(&base, name, &payload, page)
    } else {
        repack_with_pages(&base, version, &[(name, Some(&payload))], (version != AC1021).then_some((name, page)))
    };
    let len = payload.len() as u64;
    let expected = if version == AC1021 && !matches!(layout, StorageCase::Multiple) {
        (len, canonical_size as u32, payload.len().div_ceil(canonical_size) as u32, len)
    } else {
        let (pages, end) = match layout {
            StorageCase::Multiple => (payload.len().div_ceil(page), len),
            StorageCase::OmittedTail => (payload.len() / page, len - 4),
            StorageCase::StoredZeros => (1, len),
            StorageCase::Pageless => (0, 0),
        };
        (len, page as u32, pages as u32, end)
    };
    assert_eq!(page_geometry(&file, version, name), expected, "{version:?} {name} {layout:?}: source storage");
    if matches!(layout, StorageCase::Multiple) {
        assert!(expected.2 > 1, "{version:?} {name}: source really uses multiple pages");
    }
    (file, payload)
}

fn assert_storage_carried(version: DxfVersion, part: usize, layout: StorageCase) {
    let (source, mut original) = storage_source(version, part, layout);
    let name = PARTS[part];
    let before = page_geometry(&source, version, name);
    equal(&Container::open(&source, version).bytes(name), &original,
        &format!("{version:?} {name} {layout:?}: source logical bytes"));
    let written = write(&read(&source));
    let context = format!("{version:?} {name} {layout:?}");
    assert_eq!(page_geometry(&written, version, name), before, "{context}: carried page geometry");
    if name == FREE {
        move_number_between_files(&mut original, &source, &written, version, &context);
    }
    equal(&Container::open(&written, version).bytes(name), &original, &context);
}

fn storage_cases(version: DxfVersion, part: usize) -> impl Iterator<Item = StorageCase> {
    STORAGE_CASES.into_iter().filter(move |layout| match (version, part, layout) {
        (AC1021, _, StorageCase::OmittedTail | StorageCase::Pageless) => false,
        (_, 0, StorageCase::OmittedTail) => false,
        _ => true,
    })
}

macro_rules! storage_cells {
    ($version:ident, $layout:ident; $($test:ident : $part:expr),+ $(,)?) => {
        $(#[test] fn $test() { assert_storage_carried($version, $part, StorageCase::$layout); })+
    };
}

macro_rules! ac18_storage_tests {
    ($module:ident, $version:ident) => {
        mod $module {
            use super::*;
            storage_cells!($version, Multiple; multiple_free:0, multiple_template:1, multiple_files:2, multiple_summary:3);
            storage_cells!($version, OmittedTail; tail_template:1, tail_files:2, tail_summary:3);
            storage_cells!($version, StoredZeros; stored_zero_free:0, stored_zero_template:1, stored_zero_files:2, stored_zero_summary:3);
            storage_cells!($version, Pageless; pageless_free:0, pageless_template:1, pageless_files:2, pageless_summary:3);
        }
    };
}

ac18_storage_tests!(ac1018_storage, AC1018);
ac18_storage_tests!(ac1024_storage, AC1024);
ac18_storage_tests!(ac1027_storage, AC1027);
ac18_storage_tests!(ac1032_storage, AC1032);

mod ac1021_storage {
    use super::*;
    storage_cells!(AC1021, Multiple; multiple_free:0, multiple_template:1, multiple_files:2, multiple_summary:3);
    storage_cells!(AC1021, StoredZeros; stored_zero_free:0, stored_zero_summary:3);

    #[test]
    fn control_canonical_zero_template_and_list_have_pages() {
        for part in [1, 2] { assert_storage_carried(AC1021, part, StorageCase::StoredZeros); }
    }
}

#[test]
fn ac1021_dependency_list_keeps_small_pages_with_identical_logical_bytes() {
    let base = write(&seed(AC1021, "Same logical bytes in a partition"));
    let expected = Container::open(&base, AC1021).bytes(FILES);
    let source = ac21_partition(&base, FILES, &expected, 32);
    let geometry = page_geometry(&source, AC1021, FILES);
    assert_eq!(geometry, (expected.len() as u64, 32, expected.len().div_ceil(32) as u32, expected.len() as u64));
    assert!(geometry.2 > 1);
    let written = write(&read(&source));
    equal(&Container::open(&written, AC1021).bytes(FILES), &expected, "canonical logical list bytes in both cases");
    assert_eq!(page_geometry(&written, AC1021, FILES), geometry, "identical bytes still need their original pages");
}

#[test]
fn ac1021_keeps_nondefault_page_sizes_even_for_identical_logical_bytes() {
    let fresh = seed(AC1021, "X");
    let base = write(&fresh);
    for part in PARTS {
        let initial = page_geometry(&base, AC1021, part);
        assert_eq!(initial.2, 1);
        let size = u64::from(initial.1) + 32;
        let source = ac21_edit_descriptor(&base, part, |entry| entry[8..16].copy_from_slice(&size.to_le_bytes()));
        let geometry = (initial.0, size as u32, initial.2, initial.3);
        assert_ne!(geometry, initial);
        assert_eq!(page_geometry(&source, AC1021, part), geometry, "{part}: injected nondefault geometry");
        let expected = Container::open(&base, AC1021).bytes(part);
        equal(&Container::open(&source, AC1021).bytes(part), &expected, "changed only source geometry");
        let written = write(&read(&source));
        assert_eq!(page_geometry(&written, AC1021, part), geometry, "AC1021 {part}: preserve source geometry");
        equal(&Container::open(&written, AC1021).bytes(part), &expected, "identical logical bytes");
    }
}

#[test]
fn control_rebuilt_parts_use_default_storage() {
    for version in PAGED_FORMATS {
        for (part, name) in PARTS.into_iter().enumerate() {
            for layout in storage_cases(version, part) {
                let (source, _) = storage_source(version, part, layout);
                let mut doc = read(&source);
                let mut fresh = CadDocument::with_version(version);
                match part {
                    0 => doc.header.handle_seed = 1,
                    1 => {
                        Edit::Description.apply(&mut doc);
                        fresh.header.template_description.clone_from(&doc.header.template_description);
                        fresh.header.measurement = doc.header.measurement;
                    }
                    2 => {
                        Edit::AddDependency.apply(&mut doc);
                        fresh.file_dependencies.clone_from(&doc.file_dependencies);
                    }
                    _ => {
                        Edit::Title.apply(&mut doc);
                        fresh.summary_info.clone_from(&doc.summary_info);
                    }
                }
                let output = write(&doc);
                let canonical = write(&fresh);
                let context = format!("{version:?} {name} {layout:?}: rebuilt default storage");
                assert_eq!(page_geometry(&output, version, name), page_geometry(&canonical, version, name), "{context}");
                if part == 0 {
                    assert!(stored_next_handle(&output, version) < stored_next_handle(&source, version), "{context}: lower seed forces rebuild");
                } else {
                    equal(&Container::open(&output, version).bytes(name), &Container::open(&canonical, version).bytes(name), &context);
                }
            }
        }
    }
}

fn assert_short_header_keeps_stored_zero_page(part: &str, len: u64) {
    let file = fixture(SHORT_HEADER);
    let written = write(&read(&file));
    let before = page_geometry(&file, AC1018, part);
    assert_eq!((before.0, before.2, before.3), (len, 1, len), "{part}: stored source page");
    equal(&Container::open(&file, AC1018).bytes(part), &vec![0; len as usize], "source stored zeros");
    assert_eq!(page_geometry(&written, AC1018, part), before, "{part}: stored zero page survives");
}

#[test]
fn short_header_fixture_keeps_stored_zero_template_page() {
    assert_short_header_keeps_stored_zero_page(TEMPLATE, 4);
}

#[test]
fn short_header_fixture_keeps_stored_zero_summary_page() {
    assert_short_header_keeps_stored_zero_page(SUMMARY, 50);
}

#[test]
fn control_zero_marks_stay_zero_for_each_paged_part() {
    for version in PAGED_FORMATS {
        let source = made(version, "Default marks", 0x1_0023, false);
        let written = write(&source.doc);
        for file in [&source.file, &written] {
            let c = Container::open(file, version);
            for part in PARTS {
                let entry = c.info.section_descriptors.iter().find(|e| e.name == part).unwrap();
                assert_eq!(entry.encrypted, 0, "{version:?} {part}: plain entry mark");
            }
        }
    }
}

fn check_marked_list_carry(version: DxfVersion) {
    let source = file_list_marked_two_in(version);
    let written = write(&source.doc);
    assert_eq!(entry_mark(&written, version, FILES), 2, "{version:?}: carried list retains mark 2");
    for file in [&source.file, &written] {
        equal(&Container::open(file, version).bytes(FILES), &source.original[2], "plain marked list bytes");
    }
}

#[test] fn ac1021_carried_list_retains_mark_two() { check_marked_list_carry(AC1021); }
#[test] fn ac1024_carried_list_retains_mark_two() { check_marked_list_carry(AC1024); }
#[test] fn ac1027_carried_list_retains_mark_two() { check_marked_list_carry(AC1027); }
#[test] fn ac1032_carried_list_retains_mark_two() { check_marked_list_carry(AC1032); }

#[test]
fn control_mark_two_is_not_copied_when_a_list_is_rebuilt_or_converted() {
    for from in PAGED_FORMATS {
        let source = file_list_marked_two_in(from);
        for to in PAGED_FORMATS {
            let mut doc = read(&source.file);
            doc.version = to;
            if from == to { Edit::AddDependency.apply(&mut doc); }
            let written = write(&doc);
            let mut c = Container::open(&written, to);
            let entry = c.info.section_descriptors.iter().find(|e| e.name == FILES).unwrap();
            assert_eq!(entry.encrypted, 0, "{from:?} → {to:?}: rebuilt list has default mark");
            let mut fresh = seed(to, "Marked file list");
            fresh.file_dependencies.clone_from(&doc.file_dependencies);
            let expected = written_part(&fresh, FILES);
            assert_ne!(expected, source.original[2], "{from:?} → {to:?}: rebuilt list differs from carried list");
            equal(&c.bytes(FILES), &expected, "rebuilt list bytes");
        }
    }
}

#[test]
fn control_marks_other_than_two_on_file_dep_list_are_not_read_as_plain() {
    for version in PAGED_FORMATS {
        let source = made(version, "Marked file list", 0x1_0023, false);
        assert_mark_refused(&source.file, version, FILES, 1);
        assert_mark_refused(&source.file, version, SUMMARY, 2);
        if version != AC1021 {
            assert_mark_refused(&source.file, version, TEMPLATE, 2);
            assert_mark_refused(&source.file, version, FREE, 2);
        }
    }
}

fn assert_mark_refused(base: &[u8], version: DxfVersion, part: &str, mark: u32) {
    let file = file_with_mark(base, version, part, mark);
    let mut c = Container::open(&file, version);
    assert!(c.reader.get_section_buffer(part, &c.info).is_err(),
        "{version:?} {part} with mark {mark} must not be treated as plain bytes");
}

fn ac1021_marked_compressed_part(part: &str) -> (Vec<u8>, Vec<u8>) {
    let source = made(AC1021, "Marked compressed part", 0x1_0023, false);
    let mut container = Container::open(&source.file, AC1021);
    let descriptor = container.info.section_descriptors.iter().find(|e| e.name == part).unwrap();
    assert_eq!(descriptor.encoding, 4);
    let plain = container.bytes(part);
    let file = file_with_mark(&source.file, AC1021, part, 2);
    assert_eq!(entry_mark(&file, AC1021, part), 2);
    equal(&Container::open(&file, AC1021).bytes(part), &plain, "AC1021 takes the same compressed bytes with mark 2");
    (file, plain)
}

#[test]
fn control_ac1021_compressed_parts_still_read_with_mark_two() {
    for part in [TEMPLATE, FREE] {
        ac1021_marked_compressed_part(part);
    }
}

fn assert_ac1021_compressed_part_keeps_mark(part: &str) {
    let (file, mut plain) = ac1021_marked_compressed_part(part);
    let output = write(&read(&file));
    assert_eq!(entry_mark(&output, AC1021, part), 2, "{part}: carried compressed entry retains mark 2");
    if part == FREE {
        move_number_between_files(&mut plain, &file, &output, AC1021, part);
    }
    equal(&Container::open(&output, AC1021).bytes(part), &plain, part);
}

#[test]
fn ac1021_carried_compressed_template_keeps_mark_two() {
    assert_ac1021_compressed_part_keeps_mark(TEMPLATE);
}

#[test]
fn ac1021_carried_compressed_free_space_keeps_mark_two() {
    assert_ac1021_compressed_part_keeps_mark(FREE);
}

#[test]
fn ac1021_plain_file_list_with_mark_two_is_read_as_a_single_section() {
    let source = file_list_marked_two_in(AC1021);
    let written = write(&source.doc);
    for file in [&source.file, &written] {
        assert_eq!(entry_mark(file, AC1021, FILES), 2);
        equal(&Container::open(file, AC1021).bytes(FILES), &source.original[2], "plain marked AC1021 list bytes");
    }
}

#[test]
fn free_space_number_follows_header_only_increase_with_same_index() {
    let source = fixture(INLINE_GROUP);
    let mut doc = read(&source);
    let old_seed = stored_next_handle(&source, AC1024);
    assert_eq!(old_seed, 51);
    let mut expected = Container::open(&source, AC1024).bytes(FREE);
    assert_eq!(count(&expected), 44);
    doc.header.handle_seed = 151;
    let written = write(&doc);
    let mut before = Container::open(&source, AC1024);
    let mut after = Container::open(&written, AC1024);
    let before_index = before.index();
    let after_index = after.index();
    assert_eq!(before_index.len(), after_index.len());
    assert!(before_index.keys().all(|h| after_index.contains_key(h)), "header-only edit leaves index handles unchanged");
    assert_eq!(stored_next_handle(&written, AC1024), 151);
    assert_eq!(move_number_between_files(&mut expected, &source, &written, AC1024, "header-only edit"), 100);
    assert_eq!(count(&expected), 144);
    equal(&after.bytes(FREE), &expected, "header-only change moves only the free-space number");
}

#[test]
fn legacy_free_space_place_stays_current_after_date_and_handle_change() {
    for (path, version, first) in [(R13, AC1012, 0x10f2), (R14, AC1014, 0x116d)] {
        let source = fixture(path);
        let mut c = Container::open(&source, version);
        let mut expected = c.bytes(FREE);
        assert_eq!((u32_at(&expected, 16), places(&mut c).0), (first, first));
        let mut doc = read(&source);
        Records::Add.apply(&mut doc);
        Edit::Date.apply(&mut doc);
        let written = write(&doc);
        let mut c = Container::open(&written, version);
        assert!(move_number_between_files(&mut expected, &source, &written, version, path) > 0);
        let (day, millis) = stored_header_date(&written, version);
        assert_eq!((day, millis), (2_460_011, 43_200_000));
        set_date(&mut expected, day, millis);
        let place = places(&mut c).0;
        assert_ne!(place, first, "{path}: relocation must be observable");
        set32(&mut expected, 16, place);
        equal(&c.bytes(FREE), &expected, &format!("{path}: relocated place with changed date and next handle"));
    }
}

#[test]
fn absent_text_parts_stay_absent_after_code_page_only_edit() {
    for version in PAGED_FORMATS {
        let base = write(&seed(version, "No text parts"));
        let source = repack(&base, version, &[(TEMPLATE, None), (FILES, None), (SUMMARY, None)], None);
        let before = Container::open(&source, version);
        let mut doc = read(&source);
        Edit::CodePage.apply(&mut doc);
        let written = write(&doc);
        let mut c = Container::open(&written, version);
        let mut fresh = CadDocument::with_version(version);
        Edit::CodePage.apply(&mut fresh);
        let canonical = write(&fresh);
        assert_ne!(c.info.code_page, before.info.code_page, "{version:?}: code page changed");
        assert_eq!(c.info.code_page, Container::open(&canonical, version).info.code_page);
        for part in [TEMPLATE, FILES, SUMMARY] {
            assert!(before.entry(part).is_none());
            assert!(c.entry(part).is_none(), "{version:?}: changing code page added absent {part}");
        }
        let mut original = Container::open(&source, version).bytes(FREE);
        move_number_between_files(&mut original, &source, &written, version, "code-page-only edit");
        equal(&c.bytes(FREE), &original, "code-page-only edit leaves free-space provenance intact");
    }
}

#[test]
fn absent_free_space_stays_absent_after_edits_in_each_paged_format() {
    for version in PAGED_FORMATS {
        let source = repack(&write(&seed(version, "No free space")), version, &[(FREE, None)], None);
        assert!(Container::open(&source, version).entry(FREE).is_none());
        let mut doc = read(&source);
        Records::Add.apply(&mut doc);
        Edit::Date.apply(&mut doc);
        let written = write(&doc);
        let reread = read(&written);
        assert_eq!(reread.entities().count(), 2);
        assert_eq!(stored_header_date(&written, version), (2_460_011, 43_200_000));
        assert!(Container::open(&written, version).entry(FREE).is_none(), "{version:?}: edits added absent {FREE}");
    }
}

#[test]
fn summary_property_order_edit_rebuilds_only_summary() {
    for version in PAGED_FORMATS {
        let mut fresh = seed(version, "Properties");
        fresh.summary_info.custom_properties.push(("Stock".into(), "Paper".into()));
        let Made { file, mut doc, mut original } = make_parts(fresh.clone(), 0x1_0023, false);
        fresh.summary_info.custom_properties.swap(0, 1);
        doc.summary_info.custom_properties.swap(0, 1);
        let expected = written_part(&fresh, SUMMARY);
        assert_ne!(expected, original[3]);
        original[3] = expected;
        let written = write(&doc);
        assert_eq!(read(&written).summary_info.custom_properties, doc.summary_info.custom_properties,
            "{version:?}: changed property order");
        move_number_between_files(&mut original[0], &file, &written, version, "property order edit");
        keep_all(&part_bytes(&written, version), &original, &format!("{version:?}: only summary is rebuilt after property reorder"));
    }
}

fn summary_times_at(bytes: &[u8], version: DxfVersion) -> usize {
    let mut at = 0;
    for _ in 0..8 { at += 2 + usize::from(u16_at(bytes, at)) * wide(version); }
    at
}

#[test]
fn control_summary_title_rebuild_retains_three_different_stored_times() {
    for version in PAGED_FORMATS {
        let Made { file, mut original, .. } = made(version, "Summary times", 0x1_0023, false);
        let at = summary_times_at(&original[3], version);
        let times = [(17u32, 42u32), (2_450_123, 1234), (2_450_456, 5678)];
        for (i, (day, millis)) in times.into_iter().enumerate() {
            set32(&mut original[3], at + 8 * i, day);
            set32(&mut original[3], at + 8 * i + 4, millis);
        }
        let source = repack(&file, version, &[(SUMMARY, Some(&original[3]))], None);
        let mut doc = read(&source);
        Edit::Title.apply(&mut doc);
        let out = write(&doc);
        assert_eq!(read(&out).summary_info.title, doc.summary_info.title, "{version:?}: edited title");
        let written = Container::open(&out, version).bytes(SUMMARY);
        let at = summary_times_at(&written, version);
        for (i, expected) in times.into_iter().enumerate() {
            assert_eq!((u32_at(&written, at + 8 * i), u32_at(&written, at + 8 * i + 4)), expected,
                "{version:?}: title edit must preserve summary time {i}");
        }
    }
}

#[test]
fn second_ac1021_writer_rebuilds_edited_template_only() {
    let Made { file, mut doc, mut original } = made(AC1021, "Alternate writer", 0x1_0023, false);
    let mut fresh = seed(AC1021, "Alternate writer");
    Edit::Description.apply(&mut doc);
    Edit::Description.apply(&mut fresh);
    let expected = written_part(&fresh, TEMPLATE);
    assert_ne!(original[1], expected);
    original[1] = expected;
    let mut output = Cursor::new(Vec::new());
    DwgWriter::write_to_writer_no_lz77(&mut output, &doc).expect("write edited template without LZ77");
    let written = output.into_inner();
    assert_eq!(read(&written).header.template_description, doc.header.template_description, "alternate writer retains caller's edit");
    move_number_between_files(&mut original[0], &file, &written, AC1021, "alternate writer template edit");
    keep_all(&part_bytes(&written, AC1021), &original, "alternate writer rebuilds edited template only");
}

#[test]
fn live_document_keeps_read_parts_after_a_save_in_another_format() {
    let Made { file, mut doc, mut original } = made(AC1018, "Saved back", 0x1_0023, false);
    let first = write(&doc);
    let mut expected_first = original.clone();
    move_number_between_files(&mut expected_first[0], &file, &first, AC1018, "first save");
    let actual_first = part_bytes(&first, AC1018);
    doc.version = AC1024;
    check_rebuild(&doc, &original, "Saved back");
    doc.version = AC1018;
    let last = write(&doc);
    move_number_between_files(&mut original[0], &file, &last, AC1018, "save back to source format");
    keep_all(&part_bytes(&last, AC1018), &original, "conversion must not consume original provenance");
    keep_all(&actual_first, &expected_first, "initial save in source format");
}

fn check_rebuild(doc: &CadDocument, source: &[Vec<u8>; 4], label: &str) {
    let version = doc.version;
    let file = write(doc);
    let fresh = write(&seed(version, label));
    let actual = part_bytes(&file, version);
    let mut expected = part_bytes(&fresh, version);
    for i in 0..4 {
        assert_ne!(expected[i], source[i], "{} must discriminate rebuild from carry", PARTS[i]);
    }
    // A read document and a fresh one can acquire different synthesized records.
    let index = Container::open(&file, version).index();
    set_count(&mut expected[0], index.len() as u64);
    keep_all(&actual, &expected, "rebuild from the drawing");
    let result = read(&file);
    assert_eq!(result.version, version);
    assert_semantics(&result, doc);
}

#[test]
fn control_conversions_within_and_across_containers_rebuild_parts() {
    for (source, target) in [
        (AC1018, AC1024), (AC1024, AC1027), (AC1027, AC1032), (AC1024, AC1032),
        (AC1018, AC1021), (AC1021, AC1027),
    ] {
        let Made { mut doc, original, .. } = made(source, "Convert", 0x1_0023, false);
        assert_ne!(doc.version, target);
        doc.version = target;
        check_rebuild(&doc, &original, "Convert");
    }
}

#[test]
fn control_caller_cannot_retag_read_parts_for_a_different_format() {
    for (from, to) in [(AC1018, AC1024), (AC1021, AC1027)] {
        let Made { mut doc, original, .. } = made(from, "Retagged", 0x1_0023, false);
        assert_eq!(doc.dwg_source_version, Some(from));
        doc.version = to;
        doc.dwg_source_version = Some(to);
        check_rebuild(&doc, &original, "Retagged");
    }
}

#[test]
fn control_conversions_between_linear_formats_rebuild_both_parts() {
    for from in LINEAR_FORMATS {
        for to in LINEAR_FORMATS.into_iter().filter(|&to| to != from) {
            let (mut doc, free, template, _) = linear_parts(from, 0x1_0023);
            doc.version = to;
            let file = write(&doc);
            let mut c = Container::open(&file, to);
            let fresh = write(&seed(to, "Linear"));
            let mut canonical = Container::open(&fresh, to);
            let mut rebuilt = canonical.bytes(FREE);
            set_count(&mut rebuilt, c.index().len() as u64);
            assert_ne!(rebuilt, free, "{from:?} to {to:?}: free space must distinguish rebuild");
            equal(&c.bytes(FREE), &rebuilt, &format!("{from:?} to {to:?}: rebuild free space"));
            let rebuilt = canonical.bytes(TEMPLATE);
            assert_ne!(rebuilt, template, "{from:?} to {to:?}: template must distinguish rebuild");
            equal(&c.bytes(TEMPLATE), &rebuilt, &format!("{from:?} to {to:?}: rebuild template"));
        }
    }
}

#[test]
fn control_linear_to_paged_conversion_writes_empty_summary_and_dependencies() {
    for from in LINEAR_FORMATS {
        let (mut doc, _, _, _) = linear_parts(from, 0x1_0023);
        assert!(doc.file_dependencies.is_empty());
        assert_eq!(doc.summary_info, SummaryInfo::default());
        doc.version = AC1018;
        let file = write(&doc);
        let mut fresh = seed(AC1018, "Linear");
        fresh.file_dependencies.clear();
        fresh.summary_info = SummaryInfo::default();
        let canonical = write(&fresh);
        let mut c = Container::open(&file, AC1018);
        assert_empty_storage(&c, FILES, 8);
        equal(&c.bytes(SUMMARY), &Container::open(&canonical, AC1018).bytes(SUMMARY), "linear conversion writes the default summary");
    }
}

#[test]
fn control_source_version_alone_does_not_create_read_parts() {
    for version in [AC1018, AC1021] {
        let source = made(version, "Fresh", 0x1_0023, false);
        let mut doc = seed(version, "Fresh");
        assert_eq!(doc.dwg_source_version, None);
        doc.dwg_source_version = Some(version);
        check_rebuild(&doc, &source.original, "Fresh");
    }
}

#[cfg(feature = "serde")]
#[test]
fn control_json_round_trip_rebuilds_parts() {
    for version in [AC1018, AC1021] {
        let source = made(version, "JSON", 0x1_0023, false);
        let json = serde_json::to_vec(&source.doc).expect("serialize read drawing");
        let doc: CadDocument = serde_json::from_slice(&json).expect("deserialize drawing");
        check_rebuild(&doc, &source.original, "JSON");
    }
}

#[test]
fn control_ac1018_failed_template_page_is_rebuilt_after_recovery() {
    use acadrust::io::dwg::DwgReadOptions;
    let Made { mut file, original, .. } = made(AC1018, "Damaged", 0x1_0023, false);
    let mut c = Container::open(&file, AC1018);
    let descriptor = c.info.section_descriptors.iter().find(|e| e.name == TEMPLATE).unwrap();
    assert_eq!(descriptor.pages.len(), 1);
    let page = descriptor.pages[0].page_number as i32;
    let offset = c.info.page_records[&page].0 as usize;
    assert_eq!(c.bytes(TEMPLATE), original[1]);
    // Set the sign bit of this data page's compressed-size field.
    file[offset + 11] ^= 0x80;
    let mut c = Container::open(&file, AC1018);
    assert_eq!(c.entry(TEMPLATE).unwrap().pages, Some(1), "damaged section still named");
    let error = c.reader.get_section_buffer(TEMPLATE, &c.info).unwrap_err();
    assert!(error.to_string().contains("invalid compressed size"), "{error}");
    let mut reader = DwgReader::from_stream_with_options(Cursor::new(&file), DwgReadOptions::failsafe());
    let doc = reader.read().expect("recover drawing with failed template page");
    assert_eq!(doc.entities().count(), 1);
    assert!(doc.header.template_description.is_empty());
    assert_eq!(doc.file_dependencies, seed(AC1018, "Damaged").file_dependencies);
    let written = write(&doc);
    let mut c = Container::open(&written, AC1018);
    let entry = c.entry(TEMPLATE).expect("rebuild rather than omit unread template");
    assert_eq!(entry.len, 4, "failed template is rebuilt, not copied");
    if entry.pages != Some(0) {
        equal(&c.bytes(TEMPLATE), &[0, 0, doc.header.measurement as u8, 0], "recovered template");
    }
}

fn stored_header(file: &[u8], version: DxfVersion) -> acadrust::document::HeaderVariables {
    use acadrust::io::dwg::dwg_stream_readers::header_reader::read_header;
    let mut c = Container::open(file, version);
    read_header(&c.bytes("AcDb:Header"), version, c.info.acad_maintenance_version)
        .expect("decode stored drawing header")
}

fn stored_next_handle(file: &[u8], version: DxfVersion) -> u64 {
    stored_header(file, version).handle_seed
}

fn stored_header_date(file: &[u8], version: DxfVersion) -> (u32, u32) {
    let julian = stored_header(file, version).update_date_julian;
    (julian.trunc() as u32, (julian.fract() * 86_400_000.0).round() as u32)
}

fn assert_rebuilt_date(doc: &CadDocument, context: &str) {
    let file = write(doc);
    let header = stored_header_date(&file, doc.version);
    assert_eq!(header, (2_460_000, 21_600_000), "{context}: nonzero written header date");
    let part = Container::open(&file, doc.version).bytes(FREE);
    let offset = date_at(&part);
    assert_eq!((u32_at(&part, offset), u32_at(&part, offset + 4)), header, "{context}: rebuilt free-space date must match stored header");
}

#[test]
fn rebuilt_free_space_date_matches_header_in_a_fresh_drawing() {
    for version in LINEAR_FORMATS.into_iter().chain(PAGED_FORMATS) {
        assert_rebuilt_date(&seed(version, "Fresh date"), &format!("{version:?} fresh drawing"));
    }
}

#[test]
fn rebuilt_free_space_date_matches_header_after_conversion() {
    for (from, to) in [(AC1018, AC1024), (AC1021, AC1027)] {
        let mut doc = made(from, "Converted date", 0x1_0023, false).doc;
        doc.version = to;
        assert_rebuilt_date(&doc, &format!("{from:?} to {to:?} converted drawing"));
    }
}

#[cfg(feature = "serde")]
#[test]
fn rebuilt_free_space_date_matches_header_after_json_round_trip() {
    for version in [AC1018, AC1021] {
        let source = made(version, "JSON date", 0x1_0023, false);
        let json = serde_json::to_vec(&source.doc).expect("serialize read drawing");
        let doc: CadDocument = serde_json::from_slice(&json).expect("deserialize drawing");
        assert_rebuilt_date(&doc, &format!("{version:?} JSON round trip"));
    }
}

#[test]
fn second_ac1021_writer_carries_unchanged_parts_and_moves_count() {
    let Made { file, mut doc, mut original } = made(AC1021, "Stored pages", 0x1_0023, false);
    Records::Add.apply(&mut doc);
    let mut output = Cursor::new(Vec::new());
    DwgWriter::write_to_writer_no_lz77(&mut output, &doc).expect("write AC1021 without compression");
    let bytes = output.into_inner();
    assert_eq!(move_number_between_files(&mut original[0], &file, &bytes, AC1021, "uncompressed AC1021 writer"), 1);
    let reread = read(&bytes);
    assert_eq!(reread.entities().count(), 2);
    keep_all(&part_bytes(&bytes, AC1021), &original, "AC1021 writer without compression");
}

#[test]
fn control_ac1021_failed_template_page_is_rebuilt_after_recovery() {
    use acadrust::io::dwg::DwgReadOptions;
    use std::io::{self, Read, Seek, SeekFrom};

    struct FailedPage<'a> {
        inner: Cursor<&'a [u8]>,
        start: u64,
    }
    impl Read for FailedPage<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.inner.position() == self.start {
                return Err(io::Error::other("template page unavailable"));
            }
            self.inner.read(buf)
        }
    }
    impl Seek for FailedPage<'_> {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> { self.inner.seek(pos) }
    }

    let Made { file, original, .. } = made(AC1021, "Unavailable", 0x1_0023, false);
    let mut c = Container::open(&file, AC1021);
    let entry = c.info.section_descriptors.iter().find(|e| e.name == TEMPLATE).unwrap();
    assert_eq!(entry.pages.len(), 1);
    let offset = c.info.page_records[&(entry.pages[0].page_number as i32)].0;
    // AC1021 page-map offsets are relative to the start of the page area.
    let start = 0x480 + u64::try_from(offset).unwrap();
    equal(&c.bytes(TEMPLATE), &original[1], "template before page failure");
    let stream = || FailedPage { inner: Cursor::new(file.as_slice()), start };
    let mut strict = DwgReader::from_stream(stream());
    let info = strict.read_file_header().expect("page failure must not affect the section map");
    let err = strict.get_section_buffer(TEMPLATE, &info).unwrap_err();
    assert!(err.to_string().contains("template page unavailable"), "{err}");
    let mut recovery = DwgReader::from_stream_with_options(stream(), DwgReadOptions::failsafe());
    let info = recovery.read_file_header().unwrap();
    let padded = recovery.get_section_buffer(TEMPLATE, &info).expect("failsafe fills the failed page");
    equal(&padded, &vec![0; original[1].len()], "failed page's padded logical section");
    let doc = DwgReader::from_stream_with_options(stream(), DwgReadOptions::failsafe())
        .read().expect("recover AC1021 drawing without the template page");
    assert_eq!(doc.entities().count(), 1);
    assert!(doc.header.template_description.is_empty());
    assert_eq!(doc.header.measurement, 0);
    equal(&written_part(&doc, TEMPLATE), &[0; 4], "failed template is rebuilt, not carried with its padded length");
}
