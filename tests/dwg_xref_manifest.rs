//! A DWG file from AC1018 on can hold AcDb:XrefManifest, a section listing
//! the files the drawing names. These tests check what happens to that section
//! when the library reads a DWG and writes it again.

use std::{fs, io::Cursor};

use acadrust::document::{FileDependency, Preview};
use acadrust::io::dwg::dwg_reader::{DwgFileHeaderInfo, DwgSectionInfo};
use acadrust::io::dwg::{preview::build_preview, DwgFileHeaderWriterAC18};
use acadrust::DxfVersion::{AC1018, AC1021, AC1024, AC1027, AC1032};
use acadrust::{CadDocument, DwgReadOptions, DwgReader, DwgWriter, DxfVersion};

const MANIFEST: &str = "AcDb:XrefManifest";
const ACDS: &str = "AcDb:AcDsPrototype_1b";
const PREVIEW: &str = "AcDb:Preview";
const AC18_PAGE_SIZE: usize = 0x7400;
const AC18_FORMATS: [DxfVersion; 4] = [AC1018, AC1024, AC1027, AC1032];

struct Fixture {
    path: &'static str,
    version: DxfVersion,
    payload_len: usize,
    fingerprint: u64,
    has_acds: bool,
}

const COLUMNS_2004: Fixture = Fixture {
    path: "tests/fixtures/annotative-mtext-columns/annotative-columns-2004.dwg",
    version: AC1018,
    payload_len: 205,
    fingerprint: 0xb976_238b_b8b3_b8a1,
    has_acds: false,
};
const COLUMNS_2007: Fixture = Fixture {
    path: "tests/fixtures/annotative-mtext-columns/annotative-columns-2007.dwg",
    version: AC1021,
    payload_len: 205,
    fingerprint: 0xb976_238b_b8b3_b8a1,
    has_acds: false,
};
const ANNOTATIVE_2007: Fixture = Fixture {
    path: "tests/fixtures/issue1583/annotative_2007.dwg",
    version: AC1021,
    payload_len: 342,
    fingerprint: 0x9d02_e199_97aa_f34e,
    has_acds: false,
};
const BLOCK_2013: Fixture = Fixture {
    path: "tests/fixtures/issue1583/annotative-block-2013.dwg",
    version: AC1027,
    payload_len: 342,
    fingerprint: 0x9d02_e199_97aa_f34e,
    has_acds: true,
};
const POINT_OBJECT_ID: Fixture = Fixture {
    path: "tests/datatable/point_object_id.dwg",
    version: AC1032,
    payload_len: 329,
    fingerprint: 0x6d4d_271d_3dc2_5d13,
    has_acds: false,
};
const BLOCK_2018: Fixture = Fixture {
    path: "tests/fixtures/issue1583/annotative-block-2018.dwg",
    version: AC1032,
    payload_len: 342,
    fingerprint: 0x9d02_e199_97aa_f34e,
    has_acds: true,
};

#[derive(Debug, PartialEq, Eq)]
struct Storage {
    encoding: u64,
    encrypted: u64,
    max_page_size: u64,
    name_hash: u64,
    page_count: u64,
}

impl Storage {
    fn expected(version: DxfVersion, page_count: u64) -> Self {
        let (encoding, max_page_size, name_hash) = if version == AC1021 {
            (4, 0xf800, 0x7ae4_0662)
        } else {
            (2, AC18_PAGE_SIZE as u64, 0)
        };
        Self {
            encoding,
            encrypted: 0,
            max_page_size,
            name_hash,
            page_count,
        }
    }
}

struct Manifest {
    bytes: Vec<u8>,
    storage: Storage,
}

struct Container<'a> {
    reader: DwgReader<Cursor<&'a [u8]>>,
    info: DwgFileHeaderInfo,
}

impl<'a> Container<'a> {
    fn open(file: &'a [u8], version: DxfVersion, stage: &str) -> Self {
        let mut reader = DwgReader::from_stream(Cursor::new(file));
        let info = reader
            .read_file_header()
            .unwrap_or_else(|err| panic!("{stage}: read DWG header and section map: {err}"));
        assert_eq!(info.version_string, version.as_str(), "{stage}: DWG format");
        Self { reader, info }
    }

    fn section(&mut self, name: &str, stage: &str) -> Vec<u8> {
        self.reader
            .get_section_buffer(name, &self.info)
            .unwrap_or_else(|err| panic!("{stage}: extract {name}: {err}"))
    }

    fn manifests(&self) -> impl Iterator<Item = &DwgSectionInfo> {
        self.info
            .section_descriptors
            .iter()
            .filter(|section| section.name == MANIFEST)
    }

    fn manifest(&mut self, stage: &str) -> Manifest {
        let mut entries = self.manifests();
        let entry = entries.next();
        assert!(entry.is_some(), "{stage}: missing {MANIFEST}");
        assert!(entries.next().is_none(), "{stage}: duplicate {MANIFEST}");
        let entry = entry.unwrap();
        let size = entry.compressed_size; // The map's total unpacked section size.
        let storage = Storage {
            encoding: entry.encoding,
            encrypted: entry.encrypted,
            max_page_size: entry.decompressed_size,
            name_hash: entry.hash_code,
            page_count: entry.page_count,
        };
        drop(entries);
        let bytes = self.section(MANIFEST, stage);
        assert_eq!(bytes.len() as u64, size, "{stage}: {MANIFEST} size");
        Manifest { bytes, storage }
    }

    fn assert_no_manifest(&self, stage: &str) {
        assert!(self.manifests().next().is_none(), "{stage}: unexpected {MANIFEST}");
    }

    fn assert_no_orphaned_ac18_pages(&self, stage: &str) {
        if self.info.is_ac18_format {
            // A second write under the same name can replace the descriptor
            // but leave the first data page in the page map. Only the two
            // system pages (section map and page map) have no descriptor.
            let data_pages: usize = self.info.section_descriptors.iter().map(|s| s.pages.len()).sum();
            assert_eq!(self.info.page_records.len(), data_pages + 2, "{stage}: orphaned AC18 data page");
        }
    }
}

fn fixture_bytes(path: &str) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|err| panic!("read fixture {path}: {err}"))
}

fn read_drawing(file: &[u8], stage: &str) -> CadDocument {
    DwgReader::from_stream(Cursor::new(file))
        .read()
        .unwrap_or_else(|err| panic!("{stage}: read DWG drawing: {err}"))
}

fn write_drawing(document: &CadDocument, stage: &str) -> Vec<u8> {
    DwgWriter::write_to_vec(document)
        .unwrap_or_else(|err| panic!("{stage}: write DWG drawing: {err}"))
}

impl Fixture {
    fn manifest(&self, file: &[u8]) -> Manifest {
        let source = Container::open(file, self.version, self.path).manifest(self.path);
        assert_eq!(source.bytes.len(), self.payload_len, "{}: source payload size", self.path);
        // FNV-1a identifies the particular fixture payload. The rewrites
        // below are compared to the source byte for byte, not by fingerprint.
        let fingerprint = source.bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |hash, &byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
        assert_eq!(fingerprint, self.fingerprint, "{}: source payload", self.path);
        assert_eq!(source.storage, Storage::expected(self.version, 1), "{}: source storage", self.path);
        source
    }

    fn read(&self) -> (CadDocument, Manifest) {
        let file = fixture_bytes(self.path);
        let manifest = self.manifest(&file);
        (read_drawing(&file, self.path), manifest)
    }

    fn assert_round_trip(&self) {
        let (document, source) = self.read();
        assert_two_rewrites(&document, &source, self.version);
    }
}

fn assert_written_manifest(file: &[u8], source: &Manifest, version: DxfVersion, stage: &str) {
    let mut container = Container::open(file, version, stage);
    let actual = container.manifest(stage);
    assert_eq!(actual.bytes.len(), source.bytes.len(), "{stage}: {MANIFEST} byte length");
    assert!(actual.bytes == source.bytes, "{stage}: {MANIFEST} bytes differ");
    assert_eq!(actual.storage, source.storage, "{stage}: {MANIFEST} storage");
    container.assert_no_orphaned_ac18_pages(stage);
}

fn assert_two_rewrites(document: &CadDocument, source: &Manifest, version: DxfVersion) {
    let first = write_drawing(document, "first rewrite");
    assert_written_manifest(&first, source, version, "first rewrite");
    let reread = read_drawing(&first, "read first rewrite");
    let second = write_drawing(&reread, "second rewrite");
    assert_written_manifest(&second, source, version, "second rewrite");
}

#[test]
fn ac1018_annotative_columns_2004_keeps_manifest() {
    COLUMNS_2004.assert_round_trip();
}

#[test]
fn ac1021_annotative_columns_2007_keeps_manifest() {
    COLUMNS_2007.assert_round_trip();
}

#[test]
fn ac1021_annotative_2007_keeps_manifest() {
    ANNOTATIVE_2007.assert_round_trip();
}

#[test]
fn ac1027_annotative_block_2013_keeps_manifest() {
    BLOCK_2013.assert_round_trip();
}

#[test]
fn ac1032_point_object_id_keeps_manifest() {
    POINT_OBJECT_ID.assert_round_trip();
}

#[test]
fn ac1032_annotative_block_2018_keeps_manifest() {
    BLOCK_2018.assert_round_trip();
}

fn source_with_ac1024_manifest() -> (CadDocument, Manifest) {
    let fixture = include_bytes!("fixtures/associative/r2010-v2-inline-group.dwg");
    let mut drawing = read_drawing(fixture, "AC1024 base fixture");
    assert_eq!(drawing.version, AC1024, "base fixture format");
    // Give FileDepList and Template nonzero data so that each has a stored
    // page. An entirely sparse section has none, and is read as its zeros.
    drawing.file_dependencies.push(FileDependency {
        feature: "Font".into(),
        file_name: "fixture-font.shx".into(),
        found_path: String::new(),
        fingerprint_guid: None,
        version_guid: None,
        timestamp: 0,
        file_size: 0,
        affects_graphics: false,
        reference_count: 1,
    });
    drawing.header.template_description = "Manifest fixture".into();
    assert!(drawing.preview.is_none(), "no preview image offsets to move");
    let precursor = write_drawing(&drawing, "AC1024 precursor");
    let mut input = Container::open(&precursor, AC1024, "AC1024 precursor");
    input.assert_no_manifest("AC1024 precursor");

    let mut output = Cursor::new(Vec::new());
    let mut writer = DwgFileHeaderWriterAC18::new(AC1024, input.info.acad_maintenance_version, &mut output)
        .expect("start AC1024 container");
    writer.set_code_page(input.info.code_page);
    let mut original_sections = Vec::with_capacity(input.info.section_descriptors.len());
    for entry in &input.info.section_descriptors {
        let bytes = input.reader.get_section_buffer(&entry.name, &input.info)
            .unwrap_or_else(|err| panic!("extract AC1024 precursor {}: {err}", entry.name));
        writer.add_section(&mut output, &entry.name, &bytes, entry.encoding == 2, entry.decompressed_size as usize)
            .unwrap_or_else(|err| panic!("repack AC1024 precursor {}: {err}", entry.name));
        original_sections.push((entry.name.as_str(), bytes));
    }

    // A length-prefixed text body. Each page has distinct, nonzero text,
    // including the partial last page.
    const TEXT_SIZE: u64 = 70_000 - 8;
    let mut payload = Vec::with_capacity(TEXT_SIZE as usize + 8);
    payload.extend_from_slice(&TEXT_SIZE.to_le_bytes());
    payload.extend((8..70_000).map(|i| b'!' + ((i + 13 * (i / AC18_PAGE_SIZE)) % 91) as u8));
    writer.add_section(&mut output, MANIFEST, &payload, true, AC18_PAGE_SIZE)
        .expect("add synthetic AC1024 manifest");
    writer.write_file(&mut output).expect("finish AC1024 container");
    let source = output.into_inner();
    let stage = "synthetic AC1024 source";
    let mut repacked = Container::open(&source, AC1024, stage);
    let manifest = repacked.manifest(stage);
    assert!(manifest.bytes == payload, "{stage}: manifest bytes differ from injected payload");
    assert_eq!(
        manifest.storage,
        Storage::expected(AC1024, payload.len().div_ceil(AC18_PAGE_SIZE) as u64),
        "{stage}: manifest storage"
    );
    assert_eq!(repacked.info.section_descriptors.len(), original_sections.len() + 1);
    for (name, bytes) in original_sections {
        assert_eq!(repacked.section(name, stage), bytes, "{stage}: repacked {name} bytes");
    }

    let before = read_drawing(&precursor, "AC1024 precursor");
    let document = read_drawing(&source, "synthetic AC1024 source");
    assert_eq!(document.version, AC1024);
    assert!(before.entities().next().is_some(), "precursor contains drawing entities");
    assert!(document.entities().eq(before.entities()), "repacked entities");
    assert_eq!(document.objects, before.objects, "repacked objects");
    assert_eq!(document.file_dependencies, before.file_dependencies, "repacked file dependencies");
    assert_eq!(document.header.template_description, before.header.template_description, "repacked template description");
    (document, manifest)
}

#[test]
fn ac1024_repacked_inline_group_keeps_manifest() {
    let (document, source) = source_with_ac1024_manifest();
    assert_two_rewrites(&document, &source, AC1024);
}

#[test]
fn two_live_ac1021_drawings_keep_their_own_manifests() {
    let (first, first_manifest) = COLUMNS_2007.read();
    let (second, second_manifest) = ANNOTATIVE_2007.read();
    assert!(first_manifest.bytes != second_manifest.bytes, "source manifests must differ");

    let first_written = write_drawing(&first, "first live AC1021 drawing");
    let second_written = write_drawing(&second, "second live AC1021 drawing");
    assert_written_manifest(&first_written, &first_manifest, AC1021, "first live AC1021 drawing");
    assert_written_manifest(&second_written, &second_manifest, AC1021, "second live AC1021 drawing");
}

fn read_manifest_source(version: DxfVersion) -> CadDocument {
    match version {
        AC1018 => COLUMNS_2004.read().0,
        AC1021 => ANNOTATIVE_2007.read().0,
        AC1024 => source_with_ac1024_manifest().0,
        AC1027 => BLOCK_2013.read().0,
        AC1032 => BLOCK_2018.read().0,
        _ => panic!("the tests ask for the five versions above only: no manifest source for {version}"),
    }
}

#[test]
fn cold_start_drawings_do_not_invent_a_manifest() {
    for version in std::iter::once(AC1021).chain(AC18_FORMATS) {
        let stage = format!("fresh {version} without a prior read");
        let written = write_drawing(&CadDocument::with_version(version), &stage);
        Container::open(&written, version, &stage).assert_no_manifest(&stage);
    }
}

#[test]
fn fresh_drawings_do_not_invent_a_manifest() {
    for version in std::iter::once(AC1021).chain(AC18_FORMATS) {
        let _source = read_manifest_source(version);
        let stage = format!("fresh {version} after reading a manifest");
        let written = write_drawing(&CadDocument::with_version(version), &stage);
        Container::open(&written, version, &stage).assert_no_manifest(&stage);
    }
}

fn assert_omitted_on_conversions(source: DxfVersion, targets: &[DxfVersion]) {
    for &target in targets.iter().filter(|&&target| target != source) {
        let mut document = read_manifest_source(source);
        document.version = target;
        let stage = format!("conversion {source} to {target}");
        let written = write_drawing(&document, &stage);
        Container::open(&written, target, &stage).assert_no_manifest(&stage);
        assert_eq!(read_drawing(&written, &stage).version, target, "{stage}: reread format");
    }
}

#[test]
fn ac18_container_conversions_omit_the_manifest() {
    for source in AC18_FORMATS {
        assert_omitted_on_conversions(source, &AC18_FORMATS);
    }
}

#[test]
fn conversions_to_ac1021_omit_the_manifest() {
    for source in AC18_FORMATS {
        assert_omitted_on_conversions(source, &[AC1021]);
    }
}

#[test]
fn conversions_from_ac1021_omit_the_manifest() {
    assert_omitted_on_conversions(AC1021, &AC18_FORMATS);
}

fn assert_stays_without_manifest(source: &[u8], version: DxfVersion) {
    Container::open(source, version, "source without a manifest").assert_no_manifest("source");
    let document = read_drawing(source, "source without a manifest");
    let written = write_drawing(&document, "rewrite without a manifest");
    Container::open(&written, version, "rewrite without a manifest").assert_no_manifest("rewrite");
}

#[test]
fn ac1032_anonymous_names_stays_without_manifest() {
    let _source = BLOCK_2018.read();
    assert_stays_without_manifest(include_bytes!("anonymous-names.dwg"), AC1032);
}

#[test]
fn ac1021_written_source_stays_without_manifest() {
    let source = write_drawing(&CadDocument::with_version(AC1021), "AC1021 source without a manifest");
    assert_stays_without_manifest(&source, AC1021);
}

const OTHER_SECTIONS: [&str; 13] = [
    "AcDb:AcDbObjects",
    ACDS,
    "AcDb:AppInfo",
    "AcDb:AuxHeader",
    "AcDb:Classes",
    "AcDb:FileDepList",
    "AcDb:Handles",
    "AcDb:Header",
    "AcDb:ObjFreeSpace",
    PREVIEW,
    "AcDb:RevHistory",
    "AcDb:SummaryInfo",
    "AcDb:Template",
];

/// Sections that a rewrite has only where the source named them.
const KEPT_AS_READ: [&str; 4] =
    ["AcDb:FileDepList", "AcDb:ObjFreeSpace", "AcDb:SummaryInfo", "AcDb:Template"];

fn assert_other_sections(
    document: &CadDocument,
    version: DxfVersion,
    has_acds: bool,
    source_names: impl Fn(&str) -> bool,
    stage: &str,
) {
    let written = write_drawing(document, stage);
    let container = Container::open(&written, version, stage);
    let mut actual: Vec<_> = container.info.section_descriptors.iter()
        .map(|section| section.name.as_str())
        .filter(|&name| name != MANIFEST)
        .collect();
    actual.sort_unstable();
    let expected: Vec<_> = OTHER_SECTIONS.into_iter()
        .filter(|&name| has_acds || name != ACDS)
        .filter(|name| !KEPT_AS_READ.contains(name) || source_names(name))
        .collect();
    assert_eq!(actual, expected, "{stage}: other written sections");
    container.assert_no_orphaned_ac18_pages(stage);
}

#[test]
fn sources_with_a_manifest_keep_their_other_written_sections() {
    for fixture in [COLUMNS_2004, COLUMNS_2007, ANNOTATIVE_2007, BLOCK_2013, POINT_OBJECT_ID, BLOCK_2018] {
        let (document, _) = fixture.read();
        let file = fixture_bytes(fixture.path);
        let source = Container::open(&file, fixture.version, fixture.path);
        let named = |name: &str| source.info.section_descriptors.iter().any(|s| s.name == name);
        assert_other_sections(&document, fixture.version, fixture.has_acds, named, fixture.path);
    }
    // This source is packed with all the sections that the library writes.
    let (document, _) = source_with_ac1024_manifest();
    assert_other_sections(&document, AC1024, false, |_| true, "synthetic AC1024 source");
}

#[test]
fn ac1027_annotative_block_2013_keeps_acds_bytes() {
    let file = fixture_bytes(BLOCK_2013.path);
    let mut original = Container::open(&file, AC1027, BLOCK_2013.path);
    let manifest = original.manifest(BLOCK_2013.path);
    let expected = original.section(ACDS, BLOCK_2013.path);
    assert_eq!(expected.len(), 4096, "source {ACDS} size");
    assert!(expected != manifest.bytes, "source {ACDS} must not alias the manifest");

    let document = read_drawing(&file, BLOCK_2013.path);
    let written = write_drawing(&document, "AC1027 rewrite");
    let actual = Container::open(&written, AC1027, "AC1027 rewrite").section(ACDS, "AC1027 rewrite");
    assert_eq!(actual.len(), expected.len(), "AC1027 rewrite: {ACDS} byte length");
    assert!(actual == expected, "AC1027 rewrite: {ACDS} bytes differ");
}

#[test]
fn sources_with_a_manifest_keep_their_decoded_pictures() {
    for fixture in [COLUMNS_2004, ANNOTATIVE_2007, BLOCK_2013, BLOCK_2018] {
        let (before, _) = fixture.read();
        assert!(before.preview.is_some(), "{}: source picture", fixture.path);
        let after = read_drawing(&write_drawing(&before, fixture.path), fixture.path);
        assert!(after.preview == before.preview, "{}: rewritten picture differs", fixture.path);
    }
}

// The library omits storage for an all-zero remainder. A section with no
// pages in a library-written file therefore represents zeros of its declared size.
fn written_ac18_parts<'a>(
    reader: &mut DwgReader<Cursor<&[u8]>>,
    info: &'a DwgFileHeaderInfo,
    stage: &str,
) -> Vec<(&'a DwgSectionInfo, Vec<u8>)> {
    info.section_descriptors
        .iter()
        .map(|entry| {
            let bytes = if entry.pages.is_empty() {
                vec![0; entry.compressed_size as usize]
            } else {
                reader.get_section_buffer(&entry.name, info)
                    .unwrap_or_else(|err| panic!("{stage}: extract {}: {err}", entry.name))
            };
            (entry, bytes)
        })
        .collect()
}

fn repack_comparison_source(
    parts: &[(&DwgSectionInfo, Vec<u8>)],
    info: &DwgFileHeaderInfo,
    version: DxfVersion,
    preview: Option<&Preview>,
    manifest: Option<&Manifest>,
) -> Vec<u8> {
    let mut output = Cursor::new(Vec::new());
    let mut writer = DwgFileHeaderWriterAC18::new(version, info.acad_maintenance_version, &mut output)
        .expect("start comparison container");
    writer.set_code_page(info.code_page);
    for (entry, bytes) in parts.iter().filter(|(entry, _)| entry.name != MANIFEST) {
        let mut page_size = entry.decompressed_size as usize;
        let rebuilt;
        let bytes = if entry.name == PREVIEW && preview.is_some() {
            // The uncompressed preview's offsets are absolute. Rebase them
            // to the next AC18 page's payload after its alignment and header.
            let pos = output.position();
            rebuilt = build_preview(preview, pos + pos % 0x20 + 0x20);
            page_size = rebuilt.len().next_multiple_of(0x20);
            &rebuilt
        } else {
            bytes
        };
        writer.add_section(&mut output, &entry.name, bytes, entry.encoding == 2, page_size)
            .unwrap_or_else(|err| panic!("repack {}: {err}", entry.name));
    }
    if let Some(manifest) = manifest {
        writer.add_section(&mut output, MANIFEST, &manifest.bytes, true, AC18_PAGE_SIZE)
            .expect("repack comparison manifest");
    }
    writer.write_file(&mut output).expect("finish comparison container");
    output.into_inner()
}

fn assert_same_other_payloads(with: &[u8], without: &[u8], version: DxfVersion, stage: &str) {
    let mut left = Container::open(with, version, stage);
    let mut right = Container::open(without, version, stage);
    right.assert_no_manifest(stage);
    let mut left = written_ac18_parts(&mut left.reader, &left.info, stage);
    let mut right = written_ac18_parts(&mut right.reader, &right.info, stage);
    left.retain(|(section, _)| section.name != MANIFEST && section.name != PREVIEW);
    right.retain(|(section, _)| section.name != PREVIEW);
    left.sort_unstable_by(|(a, _), (b, _)| a.name.cmp(&b.name));
    right.sort_unstable_by(|(a, _), (b, _)| a.name.cmp(&b.name));
    assert_eq!(left.len(), right.len(), "{stage}: other section count");
    for ((a, bytes_a), (b, bytes_b)) in left.iter().zip(&right) {
        assert_eq!(a.name, b.name, "{stage}: other section name");
        assert!(bytes_a == bytes_b, "{stage}: {} bytes differ", a.name);
    }
    let left_preview = read_drawing(with, stage).preview;
    let right_preview = read_drawing(without, stage).preview;
    assert!(left_preview == right_preview, "{stage}: decoded pictures differ");
}

fn assert_manifest_does_not_change_other_payloads(
    first_write: &[u8],
    manifest: &Manifest,
    version: DxfVersion,
    stage: &str,
) {
    let mut input = Container::open(first_write, version, stage);
    let parts = written_ac18_parts(&mut input.reader, &input.info, stage);
    let preview = read_drawing(first_write, stage).preview;
    // Inject via the container API, so this control has a source with a
    // manifest even when the document writer does not preserve it yet.
    let with = repack_comparison_source(&parts, &input.info, version, preview.as_ref(), Some(manifest));
    let without = repack_comparison_source(&parts, &input.info, version, preview.as_ref(), None);
    assert_written_manifest(&with, manifest, version, stage);
    assert_same_other_payloads(&with, &without, version, stage);

    let left = write_drawing(&read_drawing(&with, stage), stage);
    let right = write_drawing(&read_drawing(&without, stage), stage);
    assert_same_other_payloads(&left, &right, version, stage);
}

#[test]
fn ac18_manifest_does_not_change_other_section_payloads() {
    for fixture in [COLUMNS_2004, BLOCK_2013, BLOCK_2018, POINT_OBJECT_ID] {
        let file = fixture_bytes(fixture.path);
        let manifest = fixture.manifest(&file);
        let first_write = write_drawing(&read_drawing(&file, fixture.path), fixture.path);
        if fixture.has_acds {
            // Don't let corruption on the first save seed both comparison files.
            let expected = Container::open(&file, fixture.version, fixture.path)
                .section(ACDS, fixture.path);
            let actual = Container::open(&first_write, fixture.version, fixture.path)
                .section(ACDS, fixture.path);
            assert!(actual == expected, "{}: first rewrite changed {ACDS} bytes", fixture.path);
        }
        assert_manifest_does_not_change_other_payloads(
            &first_write, &manifest, fixture.version, fixture.path,
        );
    }

    let (document, manifest) = source_with_ac1024_manifest();
    let stage = "synthetic AC1024 other sections";
    let written = write_drawing(&document, stage);
    assert_manifest_does_not_change_other_payloads(&written, &manifest, AC1024, stage);
}

#[test]
fn repeated_saves_of_one_live_drawing_keep_its_manifest() {
    let (document, source) = ANNOTATIVE_2007.read();
    let first = write_drawing(&document, "first save of live drawing");
    let second = write_drawing(&document, "second save of live drawing");
    assert_written_manifest(&first, &source, AC1021, "first save of live drawing");
    assert_written_manifest(&second, &source, AC1021, "second save of live drawing");
}

#[test]
fn conversion_does_not_consume_the_live_drawings_manifest() {
    let (mut document, source) = ANNOTATIVE_2007.read();
    document.version = AC1032;
    let converted = write_drawing(&document, "cross-format copy");
    document.version = AC1021;
    let restored = write_drawing(&document, "original-format save after cross-format copy");
    Container::open(&converted, AC1032, "cross-format copy")
        .assert_no_manifest("cross-format copy");
    assert_written_manifest(&restored, &source, AC1021, "original-format save after cross-format copy");
}

fn assert_reader_keeps_manifest(
    stage: &str,
    read: impl FnOnce(&[u8]) -> acadrust::Result<CadDocument>,
) {
    let file = fixture_bytes(COLUMNS_2004.path);
    let source = COLUMNS_2004.manifest(&file);
    let document = read(&file).unwrap_or_else(|err| panic!("{stage}: read DWG drawing: {err}"));
    assert_eq!(document.version, AC1018, "{stage}: decoded format");
    let written = write_drawing(&document, stage);
    assert_written_manifest(&written, &source, AC1018, stage);
}

#[test]
fn read_with_stats_keeps_manifest() {
    assert_reader_keeps_manifest("read_with_stats rewrite", |file| {
        Ok(DwgReader::from_stream(Cursor::new(file)).read_with_stats()?.document)
    });
}

#[test]
fn read_visiting_keeps_manifest() {
    assert_reader_keeps_manifest("read_visiting rewrite", |file| {
        DwgReader::from_stream(Cursor::new(file)).read_visiting(|_, entity| Some(entity))
    });
}

#[test]
fn recover_keeps_manifest_from_a_sound_file() {
    assert_reader_keeps_manifest("recover rewrite", |file| {
        Ok(DwgReader::from_stream(Cursor::new(file)).recover()?.document)
    });
}

fn assert_sharded_read_keeps_manifest(parallel: bool, stage: &str) {
    assert_reader_keeps_manifest(stage, |file| {
        let mut reader = DwgReader::from_stream(Cursor::new(file));
        let mut document = None;
        let mut receive = |outcome: acadrust::io::read::ReadOutcome| {
            document = Some(outcome.document);
            Ok(())
        };
        // One complete drawing, not a subset with different entities.
        let count = if parallel {
            reader.read_sharded_parallel(usize::MAX, 2, &mut receive)?
        } else {
            reader.read_sharded(usize::MAX, &mut receive)?
        };
        assert_eq!(count, 1, "{stage}: expected one complete shard");
        Ok(document.expect("complete shard's drawing"))
    });
}

#[test]
fn read_sharded_keeps_manifest_in_a_complete_shard() {
    assert_sharded_read_keeps_manifest(false, "read_sharded rewrite");
}

#[test]
fn read_sharded_parallel_keeps_manifest_in_a_complete_shard() {
    assert_sharded_read_keeps_manifest(true, "read_sharded_parallel rewrite");
}

#[test]
fn file_mapped_and_configured_readers_keep_manifest() {
    assert_reader_keeps_manifest("path-backed reader rewrite", |_| {
        DwgReader::from_file(COLUMNS_2004.path)?.read()
    });
    assert_reader_keeps_manifest("configured path-backed reader rewrite", |_| {
        DwgReader::from_file_with_options(COLUMNS_2004.path, DwgReadOptions::default())?.read()
    });
    assert_reader_keeps_manifest("configured stream reader rewrite", |file| {
        DwgReader::from_stream_with_options(Cursor::new(file), DwgReadOptions::default()).read()
    });
    #[cfg(not(target_arch = "wasm32"))]
    assert_reader_keeps_manifest("memory-mapped reader rewrite", |_| {
        DwgReader::from_mmap(COLUMNS_2004.path)?.read()
    });
}

fn assert_writer_keeps_manifest(
    stage: &str,
    write: impl FnOnce(&CadDocument) -> Vec<u8>,
) {
    let (document, source) = ANNOTATIVE_2007.read();
    assert_written_manifest(&write(&document), &source, AC1021, stage);
}

#[test]
fn write_to_writer_keeps_manifest() {
    assert_writer_keeps_manifest("write_to_writer output", |document| {
        let mut output = Cursor::new(Vec::new());
        DwgWriter::write_to_writer(&mut output, document).expect("write DWG stream");
        output.into_inner()
    });
}

#[test]
fn write_to_writer_no_lz77_keeps_manifest() {
    assert_writer_keeps_manifest("write_to_writer_no_lz77 output", |document| {
        let mut output = Cursor::new(Vec::new());
        DwgWriter::write_to_writer_no_lz77(&mut output, document).expect("write diagnostic DWG stream");
        output.into_inner()
    });
}

fn assert_file_writer_keeps_manifest(diagnostic: bool, stage: &str) {
    assert_writer_keeps_manifest(stage, |document| {
        let path = std::env::temp_dir().join(format!(
            "acadrust-manifest-{}-{diagnostic}.dwg",
            std::process::id()
        ));
        if diagnostic {
            DwgWriter::write_to_file_no_lz77(&path, document).expect("write diagnostic DWG file");
        } else {
            DwgWriter::write_to_file(&path, document).expect("write DWG file");
        }
        let file = fs::read(&path);
        fs::remove_file(&path).expect("remove temporary DWG");
        file.expect("read written DWG file")
    });
}

#[test]
fn write_to_file_keeps_manifest() {
    assert_file_writer_keeps_manifest(false, "write_to_file output");
}

#[test]
fn write_to_file_no_lz77_keeps_manifest() {
    assert_file_writer_keeps_manifest(true, "write_to_file_no_lz77 output");
}

fn manifest_source(
    version: DxfVersion,
    payload: &[u8],
    ac18_page_size: usize,
    ac21_stored: bool,
) -> Vec<u8> {
    let mut drawing = CadDocument::with_version(version);
    for x in [0.0, 2.0] {
        drawing
            .add_entity(acadrust::EntityType::Line(acadrust::entities::Line::from_coords(
                x, 0.0, 0.0, x + 1.0, 1.0, 0.0,
            )))
            .expect("add source line");
    }
    let base = write_drawing(&drawing, "manifest precursor");
    let mut input = Container::open(&base, version, "manifest precursor");
    input.assert_no_manifest("manifest precursor");

    let mut output = Cursor::new(Vec::new());
    if version == AC1021 {
        use acadrust::io::dwg::file_headers::DwgFileHeaderWriterAC21;
        let mut writer = DwgFileHeaderWriterAC21::new(version, &mut output).unwrap();
        for entry in &input.info.section_descriptors {
            let bytes = input.reader.get_section_buffer(&entry.name, &input.info).unwrap();
            writer.add_section(&mut output, &entry.name, &bytes).unwrap();
        }
        writer.skip_lz77 = ac21_stored;
        writer.add_section(&mut output, MANIFEST, payload).unwrap();
        writer.write_file(&mut output).unwrap();
    } else {
        let parts = written_ac18_parts(&mut input.reader, &input.info, "manifest precursor");
        let mut writer =
            DwgFileHeaderWriterAC18::new(version, input.info.acad_maintenance_version, &mut output)
                .unwrap();
        writer.set_code_page(input.info.code_page);
        for (entry, bytes) in parts {
            writer
                .add_section(
                    &mut output,
                    &entry.name,
                    &bytes,
                    entry.encoding == 2,
                    entry.decompressed_size as usize,
                )
                .unwrap();
        }
        writer.add_section(&mut output, MANIFEST, payload, true, ac18_page_size).unwrap();
        writer.write_file(&mut output).unwrap();
    }
    let file = output.into_inner();
    let manifest = Container::open(&file, version, "generated source").manifest("generated source");
    assert!(manifest.bytes == payload, "generated source bytes");
    assert_eq!(read_drawing(&file, "generated source").entities().count(), 2);
    file
}

#[test]
fn ac1021_drop_removes_only_the_manifest() {
    let (mut document, source) = ANNOTATIVE_2007.read();
    assert!(document.has_dwg_xref_manifest());
    let with = write_drawing(&document, "before manifest drop");
    assert_written_manifest(&with, &source, AC1021, "before manifest drop");
    document.drop_dwg_xref_manifest();
    assert!(!document.has_dwg_xref_manifest());
    document.drop_dwg_xref_manifest();
    let without = write_drawing(&document, "after manifest drop");
    assert_same_other_payloads(&with, &without, AC1021, "AC1021 manifest drop");
}

#[test]
fn unsupported_storage_is_not_normalized_into_a_manifest() {
    let payload = b"complete section with a different maximum page size";
    let file = manifest_source(AC1024, payload, 0x1000, false);
    let source = Container::open(&file, AC1024, "unsupported source").manifest("unsupported source");
    assert_eq!(source.bytes, payload);
    assert_eq!(source.storage.max_page_size, 0x1000);
    let document = read_drawing(&file, "unsupported source");
    assert!(!document.has_dwg_xref_manifest());
    let written = write_drawing(&document, "unsupported rewrite");
    Container::open(&written, AC1024, "unsupported rewrite").assert_no_manifest("unsupported rewrite");
}

#[test]
fn manifest_does_not_replace_file_dependencies_on_first_save() {
    let (source, _) = source_with_ac1024_manifest();
    assert!(!source.file_dependencies.is_empty());
    let written = write_drawing(&source, "file dependency rewrite");
    let rewritten = read_drawing(&written, "file dependency rewrite");
    assert_eq!(rewritten.file_dependencies, source.file_dependencies);
}

#[test]
fn ac1021_keeps_a_manifest_spanning_three_pages() {
    let payload: Vec<_> = (0..150_000)
        .map(|index| ((index + 29 * (index / 0xf800)) % 251 + 1) as u8)
        .collect();
    let file = manifest_source(AC1021, &payload, AC18_PAGE_SIZE, false);
    let source = Container::open(&file, AC1021, "long AC1021 source").manifest("long AC1021 source");
    assert_eq!(source.storage, Storage::expected(AC1021, 3));
    assert_two_rewrites(&read_drawing(&file, "long AC1021 source"), &source, AC1021);
}

#[test]
fn opaque_manifest_does_not_need_a_recognized_length_prefix() {
    let payload = b"\xff\0\x80\0\x12\x34\x56\x78opaque bytes\xfe";
    let file = manifest_source(AC1024, payload, AC18_PAGE_SIZE, false);
    let source = Container::open(&file, AC1024, "opaque source").manifest("opaque source");
    assert_eq!(source.storage, Storage::expected(AC1024, 1));
    assert_two_rewrites(&read_drawing(&file, "opaque source"), &source, AC1024);
}

#[test]
fn ac1018_repeated_saves_of_a_live_drawing_keep_the_manifest() {
    let (document, source) = COLUMNS_2004.read();
    let first = write_drawing(&document, "first save of live AC1018 drawing");
    let second = write_drawing(&document, "second save of live AC1018 drawing");
    assert_written_manifest(&first, &source, AC1018, "first save of live AC1018 drawing");
    assert_written_manifest(&second, &source, AC1018, "second save of live AC1018 drawing");
}

#[test]
fn fresh_dwg_revision_history_bytes_do_not_change() {
    const HISTORY: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0];
    for version in std::iter::once(AC1021).chain(AC18_FORMATS) {
        let written = write_drawing(&CadDocument::with_version(version), "new revision history");
        assert_eq!(
            Container::open(&written, version, "new revision history")
                .section("AcDb:RevHistory", "new revision history"),
            HISTORY,
            "{version}: fresh revision history",
        );
    }
}

#[test]
fn adding_a_line_does_not_filter_the_manifest() {
    let (mut document, source) = COLUMNS_2004.read();
    let handle = document
        .add_entity(acadrust::EntityType::Line(acadrust::entities::Line::from_coords(
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0,
        )))
        .expect("add line to drawing with a manifest");
    let written = write_drawing(&document, "edited drawing");
    assert_written_manifest(&written, &source, AC1018, "edited drawing");
    let reread = read_drawing(&written, "edited drawing");
    assert!(matches!(reread.get_entity(handle), Some(acadrust::EntityType::Line(_))));
}

#[test]
fn public_source_version_is_not_manifest_provenance() {
    let (mut document, source) = COLUMNS_2004.read();
    document.dwg_source_version = None;
    let written = write_drawing(&document, "same format with no public provenance");
    assert_written_manifest(&written, &source, AC1018, "same format with no public provenance");

    document.version = AC1032;
    document.dwg_source_version = Some(AC1032);
    let written = write_drawing(&document, "new format with forged public provenance");
    Container::open(&written, AC1032, "new format with forged public provenance")
        .assert_no_manifest("new format with forged public provenance");
}

#[test]
fn partial_shards_do_not_carry_a_whole_drawings_manifest() {
    let source = manifest_source(AC1024, b"manifest for both source lines", AC18_PAGE_SIZE, false);
    let mut reader = DwgReader::from_stream(Cursor::new(source.as_slice()));
    let mut seen = 0;
    let count = reader
        .read_sharded_parallel(1, 2, |outcome| {
            let document = outcome.document;
            assert_eq!(document.model_space_entities().count(), 1);
            assert!(!document.has_dwg_xref_manifest());
            let written = write_drawing(&document, "partial shard");
            Container::open(&written, AC1024, "partial shard").assert_no_manifest("partial shard");
            seen += 1;
            Ok(())
        })
        .expect("read both partial shards");
    assert_eq!((count, seen), (2, 2));
}

#[cfg(feature = "serde")]
#[test]
fn serde_cannot_export_or_supply_a_manifest() {
    let (document, _) = COLUMNS_2004.read();
    assert!(document.has_dwg_xref_manifest());
    let mut json = serde_json::to_value(&document).expect("serialize drawing");
    assert!(json.get("dwg_xref_manifest").is_none());
    json.as_object_mut().unwrap().insert(
        "dwg_xref_manifest".into(),
        serde_json::json!({"source_version": document.version, "bytes": [1, 2, 3]}),
    );
    let restored: CadDocument = serde_json::from_value(json).expect("deserialize drawing");
    assert!(!restored.has_dwg_xref_manifest());
    let written = write_drawing(&restored, "deserialized drawing");
    Container::open(&written, AC1018, "deserialized drawing").assert_no_manifest("deserialized drawing");
}

mod supply_sweep {
    use super::*;
    use acadrust::io::dwg::checksum::{adler32_checksum, apply_magic_sequence, apply_mask};
    use acadrust::io::dwg::compressor_ac21::compress_ac21;
    use acadrust::io::dwg::crc::{
        crc32, dwg_ac21_header_crc64, dwg_ac21_mirrored_crc64, dwg_ac21_normal_crc64,
    };
    use acadrust::io::dwg::decompressor_ac18::decompress_ac18;
    use acadrust::io::dwg::decompressor_ac21::decompress_ac21;
    use acadrust::io::dwg::reed_solomon::{
        reed_solomon_decode, reed_solomon_encode, RS_SYSTEM_PRIM_POLY,
    };
    use std::collections::BTreeMap;

    const MISSING_PAGE: i32 = i32::MAX;
    const AC21_PAGE_BASE: usize = 0x480;
    const PAYLOAD: [u8; 32] = *b"manifest data for the two lines\n";

    type Counts = BTreeMap<(DxfVersion, bool, &'static str), usize>;

    fn word(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
    }

    fn long(bytes: &[u8], at: usize) -> u64 {
        u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
    }

    fn put_word(bytes: &mut [u8], at: usize, value: u32) {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put_long(bytes: &mut [u8], at: usize, value: u64) {
        bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn read_in_mode(file: &[u8], failsafe: bool, stage: &str) -> acadrust::io::read::ReadOutcome {
        let options = if failsafe { DwgReadOptions::failsafe() } else { DwgReadOptions::default() };
        DwgReader::from_stream_with_options(Cursor::new(file), options)
            .read_with_stats()
            .unwrap_or_else(|err| panic!("{stage}: could not read drawing: {err}"))
    }

    fn assert_map_warning(outcome: &acadrust::io::read::ReadOutcome, map: &str, stage: &str) {
        assert!(
            outcome.stats.diagnostics.iter().any(|d| {
                d.code == "checksum-mismatch" && d.section.as_deref() == Some(map)
            }),
            "{stage}: no checksum warning for {map}",
        );
    }

    // Each expectation is supplied by the mutation, before any drawing read.
    fn check(
        counts: &mut Counts,
        version: DxfVersion,
        file: &[u8],
        class: &'static str,
        damage: impl std::fmt::Display,
        expected: Option<&[u8]>,
    ) {
        for failsafe in [false, true] {
            let stage = format!("{version} failsafe={failsafe} {class}: {damage}");
            let outcome = read_in_mode(file, failsafe, &stage);
            if matches!(class, "AC18 section map" | "AC18 page map") {
                assert_map_warning(&outcome, class, &stage);
            }
            let document = outcome.document;
            assert_eq!(document.entities().count(), 2, "{stage}: drawing entities");
            let written = write_drawing(&document, &stage);
            let mut output = Container::open(&written, version, &stage);
            match expected {
                None => output.assert_no_manifest(&stage),
                Some(bytes) => {
                    let manifest = output.manifest(&stage);
                    assert!(manifest.bytes == bytes, "{stage}: written manifest bytes differ");
                }
            }
            assert_eq!(document.has_dwg_xref_manifest(), expected.is_some(), "{stage}: carried state");
            *counts.entry((version, failsafe, class)).or_default() += 1;
        }
    }

    fn ac18_header(file: &mut [u8], at: usize, edit: impl FnOnce(&mut [u8])) {
        let header = &mut file[at..at + 32];
        apply_mask(header, at as u64);
        edit(header);
        let data_checksum = word(header, 28);
        put_word(header, 24, 0);
        let header_checksum = adler32_checksum(data_checksum, header);
        put_word(header, 24, header_checksum);
        apply_mask(header, at as u64);
    }

    fn ac18_system_data(file: &[u8], at: usize) -> Vec<u8> {
        let packed_size = word(file, at + 8) as usize;
        let stored = &file[at + 20..][..packed_size];
        if word(file, at + 12) == 2 {
            decompress_ac18(stored, word(file, at + 4) as usize)
        } else {
            stored.to_vec()
        }
    }

    fn append_ac18_system_page(file: &mut Vec<u8>, page_type: u32, bytes: &[u8]) {
        let mut header = [0; 20];
        put_word(&mut header, 0, page_type);
        put_word(&mut header, 4, bytes.len() as u32);
        put_word(&mut header, 8, bytes.len() as u32);
        put_word(&mut header, 12, 1);
        let checksum = adler32_checksum(adler32_checksum(0, &header), bytes);
        put_word(&mut header, 16, checksum);
        file.extend_from_slice(&header);
        file.extend_from_slice(bytes);
    }

    fn ac18_map_locations(file: &[u8], info: &DwgFileHeaderInfo) -> ([u8; 0x6c], usize, usize) {
        let mut inner: [u8; 0x6c] = file[0x80..0xec].try_into().unwrap();
        apply_magic_sequence(&mut inner);
        let page_map_at = long(&inner, 0x54) as usize + 0x100;
        let section_map_id = word(&inner, 0x5c) as i32;
        (inner, info.page_records[&section_map_id].0 as usize, page_map_at)
    }

    fn ac18_manifest_descriptor(map: &[u8]) -> usize {
        let mut descriptor = 20;
        for _ in 0..word(map, 0) {
            let name = descriptor + 32;
            if map[name..name + 64].starts_with(MANIFEST.as_bytes()) {
                return descriptor;
            }
            descriptor += 96 + 16 * word(map, descriptor + 8) as usize;
        }
        panic!("no manifest in AC18 section map");
    }

    fn ac18_with_stored_maps(
        file: &[u8],
        info: &DwgFileHeaderInfo,
        edit: impl FnOnce(&mut Vec<u8>, &mut Vec<u8>),
    ) -> (Vec<u8>, usize, usize) {
        let (mut inner, section_map_at, page_map_at) = ac18_map_locations(file, info);
        let page_map_id = word(&inner, 0x50);
        let mut page_map = ac18_system_data(file, page_map_at);
        let mut map = ac18_system_data(file, section_map_at);
        edit(&mut map, &mut page_map);

        // Replace the old last page map with the section map, then append
        // the page map. Earlier data pages and their records do not move.
        assert_eq!(info.page_records[&(page_map_id as i32)].0 as usize, page_map_at);
        let section_out = page_map_at;
        let mut output = file[..section_out].to_vec();
        append_ac18_system_page(&mut output, word(file, section_map_at), &map);
        let page_out = output.len();
        append_ac18_system_page(&mut output, word(file, page_map_at), &page_map);
        put_long(&mut inner, 0x54, page_out as u64 - 0x100);
        put_word(&mut inner, 0x5c, page_map_id);
        put_word(&mut inner, 0x68, 0);
        let crc = crc32(&inner);
        put_word(&mut inner, 0x68, crc);
        apply_magic_sequence(&mut inner);
        output[0x80..0xec].copy_from_slice(&inner);
        (output, section_out, page_out)
    }

    fn ac18_with_missing_overlap(file: &[u8], info: &DwgFileHeaderInfo) -> Vec<u8> {
        ac18_with_stored_maps(file, info, |map, _| {
            let descriptor = ac18_manifest_descriptor(map);
            let first = descriptor + 96;
            assert_eq!(word(map, descriptor + 8), 1);
            let mut overlapping: [u8; 16] = map[first..first + 16].try_into().unwrap();
            put_word(&mut overlapping, 0, MISSING_PAGE as u32);
            assert_eq!(long(&overlapping, 8), 0);
            put_word(map, descriptor + 8, 2);
            map.splice(first + 16..first + 16, overlapping);
        }).0
    }

    fn ac21_edit_map(
        file: &[u8],
        info: &DwgFileHeaderInfo,
        edit: impl FnOnce(&mut Vec<u8>, usize),
    ) -> Vec<u8> {
        let mut metadata = info.ac21_metadata.clone().unwrap();
        let (offset, room) = info.page_records[&(metadata.sections_map_id as i32)];
        let at = AC21_PAGE_BASE + offset as usize;
        let stored = metadata.sections_map_size_compressed as usize;
        let size = metadata.sections_map_size_uncompressed as usize;
        let lanes = (stored.next_multiple_of(8) * metadata.sections_map_correction_factor as usize)
            .div_ceil(239);
        let mut decoded = vec![0; lanes * 239];
        reed_solomon_decode(&file[at..], &mut decoded, lanes, 239);
        let mut map = if stored == size {
            decoded[..size].to_vec()
        } else {
            let mut output = vec![0; size];
            decompress_ac21(&decoded, 0, stored as u32, &mut output);
            output
        };
        let name: Vec<_> = MANIFEST.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        let name_at = map.windows(name.len()).position(|bytes| bytes == name).unwrap();
        edit(&mut map, name_at + name.len());
        let packed = compress_ac21(&map);
        let lanes = packed.len().next_multiple_of(8).div_ceil(239);
        assert!(packed.len() < map.len() && lanes * 255 <= room as usize);
        let mut output = file.to_vec();
        reed_solomon_encode(
            &packed, &mut output[at..at + lanes * 255], lanes, 239, RS_SYSTEM_PRIM_POLY,
        );
        metadata.sections_map_size_compressed = packed.len() as u64;
        metadata.sections_map_size_uncompressed = map.len() as u64;
        metadata.sections_map_correction_factor = 1;
        let seed = metadata.sections_map_crc_seed;
        metadata.sections_map_crc_compressed = dwg_ac21_mirrored_crc64(seed, packed.len() as u32, &packed);
        metadata.sections_map_crc_uncompressed = dwg_ac21_mirrored_crc64(seed, map.len() as u32, &map);
        metadata.header_crc64 = dwg_ac21_header_crc64(&metadata.to_bytes());
        let bytes = metadata.to_bytes();
        let mut header = [0; 3 * 239];
        reed_solomon_decode(&file[0x80..], &mut header, 3, 239);
        put_long(&mut header, 16, dwg_ac21_normal_crc64(0, bytes.len() as u32, &bytes));
        put_word(&mut header, 24, (-(bytes.len() as i32)) as u32);
        header[32..32 + bytes.len()].copy_from_slice(&bytes);
        reed_solomon_encode(
            &header, &mut output[0x80..0x80 + 3 * 255], 3, 239, RS_SYSTEM_PRIM_POLY,
        );
        output
    }

    fn assert_overlap_fixture(file: &[u8], version: DxfVersion) {
        let input = Container::open(file, version, "overlap fixture");
        let entry = input.manifests().next().expect("overlap manifest");
        let [sound, broken] = entry.pages.as_slice() else { panic!("expected two page entries") };
        assert_eq!(sound.offset, 0);
        assert_eq!(broken.offset, sound.offset);
        assert!(input.info.page_records.contains_key(&(sound.page_number as i32)));
        assert_eq!(broken.page_number, i64::from(MISSING_PAGE));
        assert!(!input.info.page_records.contains_key(&MISSING_PAGE));
    }

    fn ac18_cases(counts: &mut Counts) {
        let version = AC1024;
        let mut file = manifest_source(version, &PAYLOAD, AC18_PAGE_SIZE, false);
        let info = Container::open(&file, version, "AC18 sweep source").info;
        let entry = info.section_descriptors.iter().find(|s| s.name == MANIFEST).unwrap();
        let [page] = entry.pages.as_slice() else { panic!("expected one AC18 data page") };
        let (at, _) = info.page_records[&(page.page_number as i32)];
        let at = at as usize;
        let mut header: [u8; 32] = file[at..at + 32].try_into().unwrap();
        apply_mask(&mut header, at as u64);
        let stored = word(&header, 8) as usize;
        assert_eq!(stored as u64, page.compressed_size);
        check(counts, version, &file, "sound", "packed page", Some(&PAYLOAD));
        for index in 0..32 + stored {
            let class = match index {
                24..32 => "checked checksum",
                _ => "checked data",
            };
            for bit in 0..8 {
                file[at + index] ^= 1 << bit;
                check(counts, version, &file, class, format_args!("byte {index} bit {bit}"), None);
                file[at + index] ^= 1 << bit;
            }
        }

        let mut bad = file.clone();
        ac18_header(&mut bad, at, |header| {
            let bad_data_checksum = word(header, 28) ^ 1;
            put_word(header, 28, bad_data_checksum);
        });
        check(counts, version, &bad, "checked checksum", "data checksum only", None);

        for value in [0, 1, 16_000_000] {
            let mut bad = file.clone();
            ac18_header(&mut bad, at, |header| put_word(header, 8, value));
            check(counts, version, &bad, "contradictory number", format_args!("stored size {value}"), None);
        }
        let mut bad = file.clone();
        ac18_header(&mut bad, at, |header| put_long(header, 16, 1));
        check(counts, version, &bad, "contradictory number", "logical offset 1", None);

        let bad = ac18_with_missing_overlap(&file, &info);
        assert_overlap_fixture(&bad, version);
        check(counts, version, &bad, "failed overlap", "missing page after complete page", None);

        let mut bad = file.clone();
        let mut invalid_match = vec![0, 2]; // A run of 20 literal bytes.
        invalid_match.extend_from_slice(&PAYLOAD[..20]);
        invalid_match.extend_from_slice(&[0x3f, 0xfc, 0xff, 0x11]); // 33 bytes from before the page.
        assert!(invalid_match.len() <= stored);
        let supplied_by_public_unpacker = decompress_ac18(&invalid_match, PAYLOAD.len());
        assert_eq!(supplied_by_public_unpacker.len(), PAYLOAD.len());
        assert_ne!(supplied_by_public_unpacker, PAYLOAD);
        bad[at + 32..][..invalid_match.len()].copy_from_slice(&invalid_match);
        ac18_header(&mut bad, at, |header| {
            put_word(header, 8, invalid_match.len() as u32);
            put_word(header, 28, adler32_checksum(0, &invalid_match));
        });
        let (bad, _, _) = ac18_with_stored_maps(&bad, &info, |map, _| {
            let descriptor = ac18_manifest_descriptor(map);
            put_word(map, descriptor + 96 + 4, invalid_match.len() as u32);
        });
        assert_eq!(
            Container::open(&bad, version, "invalid reference fixture")
                .section(MANIFEST, "invalid reference fixture"),
            supplied_by_public_unpacker,
        );
        check(counts, version, &bad, "checked invalid back-reference", "invented bytes", None);

        let mut two_pages = vec![b'A'; AC18_PAGE_SIZE];
        two_pages.resize(AC18_PAGE_SIZE + 17, b'B');
        let mut multi = manifest_source(version, &two_pages, AC18_PAGE_SIZE, false);
        let pages = Container::open(&multi, version, "two-page manifest").info;
        let entry = pages.section_descriptors.iter().find(|entry| entry.name == MANIFEST).unwrap();
        assert_eq!(entry.pages.len(), 2);
        check(counts, version, &multi, "sound multipage", "two stored pages", Some(&two_pages));
        for (i, page) in entry.pages.iter().enumerate() {
            let checksum_at = pages.page_records[&(page.page_number as i32)].0 as usize + 24;
            multi[checksum_at] ^= 1;
            check(counts, version, &multi, "damaged multipage", format_args!("page {}", i + 1), None);
            multi[checksum_at] ^= 1;
        }

        let mut zeros = vec![b'A'; AC18_PAGE_SIZE];
        zeros.resize(AC18_PAGE_SIZE + 17, 0);
        let sparse = manifest_source(version, &zeros, AC18_PAGE_SIZE, false);
        let mut input = Container::open(&sparse, version, "sparse tail source");
        let expected = input.manifest("sparse tail source");
        assert_eq!(expected.storage, Storage::expected(version, 1));
        check(counts, version, &sparse, "sound sparse tail", "omitted zero remainder", Some(&zeros));
        let document = read_drawing(&sparse, "sparse tail source");
        assert_two_rewrites(&document, &expected, version);
    }

    fn ac21_cases(counts: &mut Counts) {
        let version = AC1021;
        let mut file = manifest_source(version, &PAYLOAD, AC18_PAGE_SIZE, true);
        let info = Container::open(&file, version, "AC1021 sweep source").info;
        let entry = info.section_descriptors.iter().find(|s| s.name == MANIFEST).unwrap();
        let [page] = entry.pages.as_slice() else { panic!("expected one AC1021 data page") };
        assert_eq!(entry.encoding, 4);
        assert_eq!(page.compressed_size, PAYLOAD.len() as u64);
        assert_eq!(page.decompressed_size, page.compressed_size);
        let at = AC21_PAGE_BASE + info.page_records[&(page.page_number as i32)].0 as usize;
        assert_eq!(&file[at..][..PAYLOAD.len()], &PAYLOAD, "one interleaved lane is contiguous");
        check(counts, version, &file, "sound", "stored page in encoding 4", Some(&PAYLOAD));

        let mut changed = PAYLOAD;
        for index in 0..PAYLOAD.len() {
            for bit in 0..8 {
                file[at + index] ^= 1 << bit;
                changed[index] ^= 1 << bit;
                check(
                    counts, version, &file, "unchecked data", format_args!("byte {index} bit {bit}"),
                    Some(&changed),
                );
                file[at + index] ^= 1 << bit;
                changed[index] ^= 1 << bit;
            }
        }

        for (what, offset, values) in [
            ("page number", 16, [0, MISSING_PAGE as u64]),
            ("stored size", 32, [0, (PAYLOAD.len() - 1) as u64]),
            ("unpacked size", 24, [0, (PAYLOAD.len() - 1) as u64]),
            ("logical start", 0, [1, 0xf800]),
        ] {
            for value in values {
                let bad = ac21_edit_map(&file, &info, |map, page| put_long(map, page + offset, value));
                check(counts, version, &bad, "contradictory number", format_args!("{what} {value}"), None);
            }
        }
        for offset in [40, 48] {
            let bad = ac21_edit_map(&file, &info, |map, page| {
                let changed = long(map, page + offset) ^ 1;
                put_long(map, page + offset, changed);
            });
            check(counts, version, &bad, "unchecked checksum", format_args!("record offset {offset}"), Some(&PAYLOAD));
        }
        let bad = ac21_edit_map(&file, &info, |map, page| {
            let name_len = (MANIFEST.len() + 1) * 2;
            put_long(map, page - name_len - 8, 2);
            let mut overlapping: [u8; 56] = map[page..page + 56].try_into().unwrap();
            put_long(&mut overlapping, 16, MISSING_PAGE as u64);
            map.splice(page + 56..page + 56, overlapping);
        });
        assert_overlap_fixture(&bad, version);
        check(counts, version, &bad, "failed overlap", "missing page after complete page", None);
    }

    fn sweep_map_checksum(section_map: bool) {
        let version = AC1024;
        let source = manifest_source(version, &PAYLOAD, AC18_PAGE_SIZE, false);
        let info = Container::open(&source, version, "map sweep source").info;
        let (mut file, section_at, page_at) = ac18_with_stored_maps(&source, &info, |_, pages| {
            // The last, unreferenced row cannot move a page used by the drawing.
            pages.extend_from_slice(&0_u32.to_le_bytes());
            pages.extend_from_slice(&1_u32.to_le_bytes());
        });
        let mut counts = Counts::new();
        check(&mut counts, version, &file, "sound map", "stored maps", Some(&PAYLOAD));

        let (class, at, number_at, number_bytes, replacements): (_, _, _, _, &[_]) =
            if section_map {
                let descriptor = ac18_manifest_descriptor(&file[section_at + 20..]);
                ("AC18 section map", section_at, section_at + 20 + descriptor, 8, &[0, 31, 33, 40])
            } else {
                let last_size = page_at + 20 + word(&file, page_at + 8) as usize - 4;
                ("AC18 page map", page_at, last_size, 4, &[0, 2, 64, 0x7fff_ffff])
            };

        // These mutations leave ordinary sections readable by construction.
        // Do not recompute the map checksum.
        for index in (at + 16..at + 20).chain(number_at..number_at + number_bytes) {
            for bit in 0..8 {
                file[index] ^= 1 << bit;
                check(&mut counts, version, &file, class, format_args!("byte {} bit {bit}", index - at), None);
                file[index] ^= 1 << bit;
            }
        }
        let original = long_or_word(&file, number_at, number_bytes);
        for &value in replacements {
            put_long_or_word(&mut file, number_at, number_bytes, value);
            check(&mut counts, version, &file, class, format_args!("number {value}"), None);
        }
        put_long_or_word(&mut file, number_at, number_bytes, original);
        for ((version, failsafe, class), reads) in counts {
            println!("{version} failsafe={failsafe} {class}: {reads} reads");
        }
    }

    fn long_or_word(file: &[u8], at: usize, size: usize) -> u64 {
        if size == 8 { long(file, at) } else { u64::from(word(file, at)) }
    }

    fn put_long_or_word(file: &mut [u8], at: usize, size: usize, value: u64) {
        if size == 8 { put_long(file, at, value); } else { put_word(file, at, value as u32); }
    }

    #[test]
    fn ac18_section_map_checksum_supply_sweep() {
        sweep_map_checksum(true);
    }

    #[test]
    fn ac18_page_map_checksum_supply_sweep() {
        sweep_map_checksum(false);
    }

    fn assert_damaged_fixture_keeps_drawing(fixture: Fixture, damage: &[(usize, u8, usize)]) {
        let source = fixture_bytes(fixture.path);
        let manifest = fixture.manifest(&source);
        let before = read_drawing(&source, fixture.path);
        assert!(before.entities().next().is_some());
        let input = Container::open(&source, fixture.version, fixture.path);
        let (_, section_at, _) = ac18_map_locations(&source, &input.info);
        for &(byte, bit, bad_size) in damage {
            let mut bad = source.clone();
            bad[section_at + byte] ^= 1 << bit;
            let stage = format!("{} section map byte {byte} bit {bit}", fixture.path);
            let mut container = Container::open(&bad, fixture.version, &stage);
            let changed = container.section(MANIFEST, &stage);
            assert_eq!(changed.len(), bad_size, "{stage}: damaged container manifests the fixture");
            assert_ne!(changed, manifest.bytes, "{stage}: damaged bytes must differ");
            for failsafe in [false, true] {
                let stage = format!("{stage} failsafe={failsafe}");
                let outcome = read_in_mode(&bad, failsafe, &stage);
                assert_map_warning(&outcome, "AC18 section map", &stage);
                assert!(outcome.document.entities().eq(before.entities()), "{stage}: drawing entities changed");
                let written = write_drawing(&outcome.document, &stage);
                Container::open(&written, fixture.version, &stage).assert_no_manifest(&stage);
                assert!(!outcome.document.has_dwg_xref_manifest(), "{stage}: carried state");
            }
        }
    }

    #[test]
    fn ac1018_fixture_does_not_keep_manifest_from_a_bad_map_checksum() {
        assert_damaged_fixture_keeps_drawing(COLUMNS_2004, &[(96, 3, 205), (56, 0, 204), (56, 3, 197)]);
    }

    #[test]
    fn ac1032_fixture_does_not_keep_manifest_from_a_bad_map_checksum() {
        assert_damaged_fixture_keeps_drawing(BLOCK_2018, &[(97, 1, 342), (56, 0, 343)]);
    }

    fn ac1018_aux_values(file: &[u8]) -> [i32; 6] {
        let bytes = Container::open(file, AC1018, "AuxHeader")
            .section("AcDb:AuxHeader", "AuxHeader");
        let short = |at| i32::from(i16::from_le_bytes(bytes[at..at + 2].try_into().unwrap()));
        [word(&bytes, 7) as i32, short(15), short(17), short(89), word(&bytes, 103) as i32, word(&bytes, 83) as i32]
    }

    #[test]
    fn bad_map_checksum_defaults_aux_header_without_changing_its_raw_bytes() {
        let source = fixture_bytes(COLUMNS_2004.path);
        let stage = COLUMNS_2004.path;
        let before = read_drawing(&source, stage);
        let mut input = Container::open(&source, AC1018, stage);
        let (_, section_at, page_at) = ac18_map_locations(&source, &input.info);
        let expected_raw = input.section("AcDb:AuxHeader", stage);
        let expected = [1, 1, 0, 1, 1, 0];
        let sound = ac1018_aux_values(&source);
        assert_ne!(sound, expected, "fixture has non-default values");
        assert_eq!(ac1018_aux_values(&write_drawing(&before, stage)), sound);
        for (map, at) in [("AC18 section map", section_at), ("AC18 page map", page_at)] {
            let mut bad = source.clone();
            bad[at + 16] ^= 1; // Only the stored checksum changes.
            assert_eq!(
                Container::open(&bad, AC1018, map).section("AcDb:AuxHeader", map),
                expected_raw,
            );
            for failsafe in [false, true] {
                let stage = format!("{map} failsafe={failsafe}");
                let outcome = read_in_mode(&bad, failsafe, &stage);
                assert_map_warning(&outcome, map, &stage);
                assert!(outcome.document.entities().eq(before.entities()), "{stage}: drawing entities changed");
                assert_eq!(
                    ac1018_aux_values(&write_drawing(&outcome.document, &stage)),
                    expected,
                    "{stage}: AuxHeader values from a failed map were carried",
                );
            }
        }
    }

    #[test]
    fn manifest_page_supply_sweep_is_repeatable() {
        let run = || {
            let mut counts = Counts::new();
            ac18_cases(&mut counts);
            ac21_cases(&mut counts);
            counts
        };
        let first = run();
        let second = run();
        assert_eq!(first, second);
        for ((version, failsafe, class), reads) in first {
            println!("{version} failsafe={failsafe} {class}: {reads} reads per sweep");
        }
    }
}
