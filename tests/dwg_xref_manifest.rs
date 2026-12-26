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
    // Give FileDepList and Template nonzero data so neither is an entirely
    // sparse section. The container reader rejects such nonempty sections
    // when the map has no stored pages for them.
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
        _ => unreachable!("no manifest source for {version}"),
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

fn assert_other_sections(document: &CadDocument, version: DxfVersion, has_acds: bool, stage: &str) {
    let written = write_drawing(document, stage);
    let container = Container::open(&written, version, stage);
    let mut actual: Vec<_> = container.info.section_descriptors.iter()
        .map(|section| section.name.as_str())
        .filter(|&name| name != MANIFEST)
        .collect();
    actual.sort_unstable();
    let expected: Vec<_> = OTHER_SECTIONS.into_iter()
        .filter(|&name| has_acds || name != ACDS)
        .collect();
    assert_eq!(actual, expected, "{stage}: other written sections");
    container.assert_no_orphaned_ac18_pages(stage);
}

#[test]
fn sources_with_a_manifest_keep_their_other_written_sections() {
    for fixture in [COLUMNS_2004, COLUMNS_2007, ANNOTATIVE_2007, BLOCK_2013, POINT_OBJECT_ID, BLOCK_2018] {
        let (document, _) = fixture.read();
        assert_other_sections(&document, fixture.version, fixture.has_acds, fixture.path);
    }
    let (document, _) = source_with_ac1024_manifest();
    assert_other_sections(&document, AC1024, false, "synthetic AC1024 source");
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
