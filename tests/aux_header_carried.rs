//! A DWG file from AC1015 on has a second header, the section AcDb:AuxHeader.
//! These tests show that a file the library writes in the format it read holds
//! that section as the source does, but for a date or a next free handle for
//! which the header of the written file, AcDb:Header, says another value than
//! the header of the source.

use std::io::Cursor;
use std::ops::Range;
use std::path::{Path, PathBuf};

use acadrust::document::HeaderVariables;
use acadrust::io::dwg::checksum::{adler32_checksum, apply_mask};
use acadrust::io::dwg::compression::DwgLZ77AC18Compressor;
use acadrust::io::dwg::compressor_ac21::compress_ac21;
use acadrust::io::dwg::crc::{
    crc16, dwg_ac21_header_crc64, dwg_ac21_mirrored_crc64, dwg_ac21_normal_crc64, CRC16_SEED,
};
use acadrust::io::dwg::decompressor_ac21::{decompress_ac21, decompress_copy_n_reordered};
use acadrust::io::dwg::dwg_reader::{DwgFileHeaderInfo, DwgSectionInfo};
use acadrust::io::dwg::dwg_stream_readers::header_reader::read_header_with_encoding;
use acadrust::io::dwg::file_headers::{
    file_header_ac18::DwgFileHeaderWriterAC18, file_header_ac21::DwgFileHeaderWriterAC21,
};
use acadrust::io::dwg::reed_solomon::{
    reed_solomon_decode, reed_solomon_encode, RS_DATA_PRIM_POLY, RS_SYSTEM_PRIM_POLY,
};
use acadrust::io::dxf::code_page::encoding_from_dwg_code_page;
use acadrust::types::DxfVersion::{self, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032};
use acadrust::{CadDocument, DwgReadOptions, DwgReader, DwgWriter, EntityType, Line, Vector3};

const AUX: &str = "AcDb:AuxHeader";
const HEADER: &str = "AcDb:Header";
const LEGACY: &[u8] = include_bytes!("fixtures/legacy_escapes/ac1015_held_0.dwg");
const FORMATS: [DxfVersion; 6] = [AC1015, AC1018, AC1021, AC1024, AC1027, AC1032];
const SIGNATURE: [u8; 3] = [0xff, 0x77, 1];
const MS_PER_DAY: f64 = 86_400_000.0;
/// Added to the offset of a page of an AC1021 file.
const AC21_DATA_START: usize = 0x480;

/// The five save counts and the educational mark, in the section's order.
type Six = [i32; 6];
/// What the library writes for a drawing that brings none of the six.
const FRESH_SIX: Six = [1, 1, 0, 0, 1, 1];

fn long(bytes: &[u8], offset: usize) -> i32 {
    i32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

// ── Where the section keeps its values ──────────────────────────────────────

/// AC1032 widens each of the three maintenance numbers by two bytes; that is
/// the only difference between the layouts.
#[derive(Clone, Copy)]
struct Layout {
    extra: usize,
}

impl Layout {
    fn of(version: DxfVersion) -> Self {
        Self { extra: if version == AC1032 { 2 } else { 0 } }
    }

    /// 123 bytes, or 129.
    fn len(self) -> usize {
        self.counts_end() + 16
    }

    /// The end of the last save count, which only 16 more bytes follow.
    fn counts_end(self) -> usize {
        107 + 3 * self.extra
    }

    /// The values that repeat AcDb:Header: creation date, update date and
    /// next free handle.
    fn repeated(self) -> [Range<usize>; 3] {
        let at = 63 + 3 * self.extra;
        [at..at + 8, at + 8..at + 16, at + 16..at + 20]
    }

    fn six(self) -> [Range<usize>; 6] {
        let (x, y) = (self.extra, 3 * self.extra);
        [
            7 + x..11 + x,
            15 + x..17 + x,
            17 + x..19 + x,
            83 + y..87 + y,
            89 + y..91 + y,
            103 + y..107 + y,
        ]
    }

    fn read_six(self, aux: &[u8]) -> Six {
        self.six().map(|range| match aux[range] {
            [a, b] => i32::from(i16::from_le_bytes([a, b])),
            [a, b, c, d] => i32::from_le_bytes([a, b, c, d]),
            _ => panic!("a value has two bytes or four"),
        })
    }
}

/// The three values of AcDb:Header that AcDb:AuxHeader repeats.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Repeated {
    /// Creation and update, each as Julian day and milliseconds.
    dates: [(i32, i32); 2],
    seed: u64,
}

impl From<&HeaderVariables> for Repeated {
    fn from(header: &HeaderVariables) -> Self {
        let dates = [header.universal_create_date_julian, header.universal_update_date_julian]
            .map(|julian| (julian.trunc() as i32, (julian.fract() * MS_PER_DAY).round() as i32));
        Self { dates, seed: header.handle_seed }
    }
}

impl Repeated {
    /// The bytes AcDb:AuxHeader has for one of the values.
    fn stored(&self, field: usize) -> Vec<u8> {
        if field == 2 {
            // The field has 32 bits; a next free handle beyond it is stored as -1.
            return i32::try_from(self.seed).unwrap_or(-1).to_le_bytes().to_vec();
        }
        let (day, ms) = self.dates[field];
        [day.to_le_bytes(), ms.to_le_bytes()].concat()
    }

    fn differs(&self, other: &Self) -> [bool; 3] {
        [
            self.dates[0] != other.dates[0],
            self.dates[1] != other.dates[1],
            self.seed != other.seed,
        ]
    }
}

// ── Reading and writing files ───────────────────────────────────────────────

fn options(recovery: bool) -> DwgReadOptions {
    let mut options = DwgReadOptions::default();
    options.failsafe = recovery;
    options
}

fn read_as(file: &[u8], recovery: bool) -> CadDocument {
    DwgReader::from_stream_with_options(Cursor::new(file), options(recovery))
        .read()
        .expect("read DWG drawing")
}

fn read(file: &[u8]) -> CadDocument {
    read_as(file, false)
}

fn write(document: &CadDocument) -> Vec<u8> {
    DwgWriter::write_to_vec(document).expect("write DWG drawing")
}

/// The library's other public writer, which writes AC1021 only.
fn write_without_compression(document: &CadDocument) -> Vec<u8> {
    let mut output = Cursor::new(Vec::new());
    DwgWriter::write_to_writer_no_lz77(&mut output, document).expect("write DWG drawing");
    output.into_inner()
}

/// A file's sections as its container gives them.
struct Container<'a> {
    reader: DwgReader<Cursor<&'a [u8]>>,
    info: DwgFileHeaderInfo,
    version: DxfVersion,
}

impl<'a> Container<'a> {
    fn open_as(file: &'a [u8], recovery: bool) -> Self {
        let mut reader = DwgReader::from_stream_with_options(Cursor::new(file), options(recovery));
        let info = reader.read_file_header().expect("read DWG file header");
        let version = DxfVersion::parse(&info.version_string).expect("DWG format");
        Self { reader, info, version }
    }

    fn open(file: &'a [u8]) -> Self {
        Self::open_as(file, false)
    }

    fn section(&mut self, name: &str) -> Vec<u8> {
        self.reader
            .get_section_buffer(name, &self.info)
            .unwrap_or_else(|error| panic!("{:?}: extract {name}: {error}", self.version))
    }

    fn aux_descriptor(&self) -> &DwgSectionInfo {
        DwgReader::<Cursor<&[u8]>>::find_section(&self.info, AUX).expect("AuxHeader descriptor")
    }

    /// Where the pages of AcDb:AuxHeader begin in the file, with their sizes.
    fn aux_pages(&self) -> Vec<(usize, usize)> {
        let base = if self.version == AC1021 { AC21_DATA_START } else { 0 };
        self.aux_descriptor()
            .pages
            .iter()
            .map(|page| {
                let (offset, size) = self.info.page_records[&(page.page_number as i32)];
                (base + offset as usize, size as usize)
            })
            .collect()
    }

    /// The section's length as the file declares it.
    fn aux_length(&self) -> usize {
        if self.version == AC1015 {
            self.info.section_locators[AUX].1 as usize
        } else {
            self.aux_descriptor().compressed_size as usize
        }
    }

    fn main_header(&mut self) -> Repeated {
        let section = self.section(HEADER);
        let header = read_header_with_encoding(
            &section,
            self.version,
            self.info.acad_maintenance_version,
            encoding_from_dwg_code_page(self.info.code_page),
        )
        .expect("decode AcDb:Header");
        Repeated::from(&header)
    }
}

/// Both headers of a file, from its bytes.
struct Headers {
    version: DxfVersion,
    layout: Layout,
    main: Repeated,
    aux: Vec<u8>,
}

impl Headers {
    fn read(file: &[u8], context: &str) -> Self {
        let mut container = Container::open(file);
        let version = container.version;
        let layout = Layout::of(version);
        let aux = container.section(AUX);
        assert_eq!(
            (container.aux_length(), aux.len()),
            (layout.len(), layout.len()),
            "{context}: declared and extracted AuxHeader length"
        );
        Self { version, layout, main: container.main_header(), aux }
    }

    /// The second header a rewrite of this file in its own format must have:
    /// this file's, with those of the three repeated values for which the main
    /// header of the written file says another than this file's main header.
    fn carried_to(&self, written: &Self) -> Vec<u8> {
        assert_eq!(written.version, self.version, "written in the format read");
        let mut aux = self.aux.clone();
        let changed = self.main.differs(&written.main);
        for (field, range) in self.layout.repeated().into_iter().enumerate() {
            if changed[field] {
                aux[range].copy_from_slice(&written.main.stored(field));
            }
        }
        aux
    }
}

/// How many bytes differ, and the first of them as `offset:written(expected)`.
fn difference(written: &[u8], expected: &[u8], context: &str) -> Option<String> {
    assert_eq!(written.len(), expected.len(), "{context}: AuxHeader length");
    let bytes: Vec<_> = (0..written.len())
        .filter(|&at| written[at] != expected[at])
        .map(|at| format!("{at}:{:02x}({:02x})", written[at], expected[at]))
        .collect();
    (!bytes.is_empty()).then(|| {
        let first = bytes[..bytes.len().min(32)].join(" ");
        format!("{context}: {} AuxHeader bytes, written(expected): {first}", bytes.len())
    })
}

fn assert_no_differences(differences: &[String]) {
    assert!(differences.is_empty(), "\n{}", differences.join("\n"));
}

/// Writes a file in the format it was read in, and what was written once more.
/// Each time the second header is held against that of the file just read.
fn rewrite_twice(file: &[u8], context: &str) -> Vec<String> {
    let mut source = Headers::read(file, context);
    let mut document = read(file);
    let mut differences = Vec::new();
    for pass in ["written", "written again"] {
        let context = format!("{context}, {pass}");
        let bytes = write(&document);
        let written = Headers::read(&bytes, &context);
        assert_eq!(written.main.dates, source.main.dates, "{context}: dates of the main header");
        if written.main.seed != source.main.seed {
            println!("{context}: next free handle {} to {}", source.main.seed, written.main.seed);
        }
        differences.extend(difference(&written.aux, &source.carried_to(&written), &context));
        document = read(&bytes);
        source = written;
    }
    differences
}

// ── The repository's drawings ───────────────────────────────────────────────

/// Drawings whose second header is already what the library writes from them.
const ALREADY_EQUAL: [&str; 11] = [
    "fixtures/associative/r2010-v2-inline-group.dwg",
    "fixtures/legacy_escapes/ac1015_ansi_936_cif.dwg",
    "fixtures/legacy_escapes/ac1015_ansi_936_mif.dwg",
    "fixtures/legacy_escapes/ac1015_held_0.dwg",
    "fixtures/legacy_escapes/ac1015_held_1.dwg",
    "fixtures/legacy_escapes/ac1015_held_2.dwg",
    "fixtures/legacy_escapes/ac1015_not_held.dwg",
    "fixtures/legacy_escapes/ac1018_held_0.dwg",
    "fixtures/legacy_escapes/ac1018_held_1.dwg",
    "fixtures/legacy_escapes/ac1018_held_2.dwg",
    "fixtures/viewport-status-flags/viewport-status-flags.dwg",
];

/// The only drawing whose second header has another length than the layout of
/// its format: 135 bytes, where AC1032 has 129.
const LONGER: &str = "fixtures/subentity-data/subentities-AC1032.dwg";

fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("read {name}: {error}"))
}

fn collect_drawings(folder: &Path, drawings: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).expect("list test drawings") {
        let path = entry.expect("test folder entry").path();
        if path.is_dir() {
            collect_drawings(&path, drawings);
        } else if path.extension().is_some_and(|extension| extension == "dwg") {
            drawings.push(path);
        }
    }
}

#[test]
fn every_repository_drawing_keeps_its_second_header() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut paths = Vec::new();
    collect_drawings(&root, &mut paths);
    paths.sort();

    let (mut seen, mut failed, mut differences) = ([0_usize; 6], 0, Vec::new());
    for path in paths {
        let file = std::fs::read(&path).expect("read test drawing");
        let Some(format) = FORMATS.iter().position(|version| {
            file.starts_with(format!("{version:?}").as_bytes())
        }) else {
            continue; // Older formats have no AcDb:AuxHeader.
        };
        seen[format] += 1;
        let path = path.strip_prefix(&root).unwrap();
        // Compared as a path: its text has other separators on Windows.
        let longer = path == Path::new(LONGER);
        let name = path.display().to_string();
        let found = if longer {
            longer_second_header_is_made_anew()
        } else if let Some(fault) = aux_length_fault(&file) {
            vec![format!("{name}: {fault}")]
        } else {
            rewrite_twice(&file, &name)
        };
        let outcome = match (found.is_empty(), longer) {
            (true, true) => "made anew",
            (true, false) => "kept",
            (false, _) => "changed",
        };
        println!("{:?} {name}: {outcome}", FORMATS[format]);
        failed += usize::from(!found.is_empty());
        differences.extend(found);
    }
    println!("drawings by format {seen:?}, {failed} with a changed second header");
    assert!(seen.iter().all(|&count| count > 0), "each format has a drawing: {seen:?}");
    assert_no_differences(&differences);
}

/// What is wrong with the length of a file's second header, if anything. The
/// declared length is looked at before the section is taken out, and an error
/// of the taking out is returned, so that the caller can name the drawing.
fn aux_length_fault(file: &[u8]) -> Option<String> {
    let mut container = Container::open(file);
    let whole = Layout::of(container.version).len();
    let declared = if container.version == AC1015 {
        container.info.section_locators.get(AUX).map(|&(_, size)| size as usize)
    } else {
        DwgReader::<Cursor<&[u8]>>::find_section(&container.info, AUX)
            .map(|section| section.compressed_size as usize)
    };
    if declared != Some(whole) {
        return Some(format!("AuxHeader length, declared {declared:?}, not {whole}"));
    }
    match container.reader.get_section_buffer(AUX, &container.info) {
        Ok(aux) if aux.len() == whole => None,
        Ok(aux) => Some(format!("AuxHeader length, extracted {}, not {whole}", aux.len())),
        Err(error) => Some(format!("extract AuxHeader: {error}")),
    }
}

/// A second header of another length than the layout's is not carried: the
/// written file has the library's own, with the six values of the source. What
/// was written has the layout's length, so a further write keeps it; what does
/// not come back there is returned.
///
/// But for the maintenance number, which stands in it three times, this part
/// holds what the library writes of its own. So this drawing does not tell a
/// part made anew from one cut to the layout's length. The made part in
/// `a_second_header_with_zeros_beyond_its_layout_is_not_carried` does.
fn longer_second_header_is_made_anew() -> Vec<String> {
    let file = fixture(LONGER);
    let mut container = Container::open(&file);
    assert_eq!(container.version, AC1032, "{LONGER}: format");
    let layout = Layout::of(AC1032);
    let aux = container.section(AUX);
    assert_eq!(
        (container.aux_length(), aux.len(), layout.len()),
        (135, 135, 129),
        "{LONGER}: AuxHeader length, declared, extracted and of the layout"
    );
    // The six further bytes are at the end, so every value has its usual place.
    assert_eq!(aux[..3], SIGNATURE);
    assert!(aux[layout.counts_end()..].iter().all(|&byte| byte == 0), "{LONGER}: the last bytes");
    let (main, six) = (container.main_header(), layout.read_six(&aux));

    let mut differences = Vec::new();
    for recovery in [false, true] {
        let context = format!("{LONGER}, recovery={recovery}");
        let written = write(&read_as(&file, recovery));
        assert_rebuilt(&written, AC1032, six, &context);
        let headers = Headers::read(&written, &context);
        assert_eq!(headers.main.dates, main.dates, "{context}: dates of the main header");
        differences.extend(rewrite_twice(&written, &context));
    }
    differences
}

/// A control: this second header is made anew with and without carrying.
#[test]
fn a_repository_drawing_with_a_longer_second_header_gets_the_librarys_own() {
    assert_no_differences(&longer_second_header_is_made_anew());
}

fn assert_drawing_keeps_its_second_header(name: &str, version: DxfVersion) {
    let file = fixture(name);
    assert_eq!(Container::open(&file).version, version, "{name}: format");
    assert_no_differences(&rewrite_twice(&file, name));
}

#[test]
fn ac1018_annotative_columns_2004_keeps_its_second_header() {
    assert_drawing_keeps_its_second_header(
        "fixtures/annotative-mtext-columns/annotative-columns-2004.dwg",
        AC1018,
    );
}

#[test]
fn ac1021_annotative_block_2007_keeps_its_second_header() {
    assert_drawing_keeps_its_second_header("fixtures/issue1583/annotative-block-2007.dwg", AC1021);
}

#[test]
fn ac1027_annotative_block_2013_keeps_its_second_header() {
    assert_drawing_keeps_its_second_header("fixtures/issue1583/annotative-block-2013.dwg", AC1027);
}

#[test]
fn ac1032_point_keeps_its_second_header() {
    assert_drawing_keeps_its_second_header("fixtures/dynamic-blocks/point.dwg", AC1032);
}

#[test]
fn a_next_free_handle_that_differs_between_the_two_headers_stays_so() {
    let name = "r2004_short_header_trailer.dwg";
    let file = fixture(name);
    let source = Headers::read(&file, name);
    let seed = source.layout.repeated()[2].start;
    assert_eq!((source.main.seed, long(&source.aux, seed)), (55, 56), "header, second header");
    let written = Headers::read(&write(&read(&file)), name);
    assert_eq!(written.main, source.main, "the main header is written as it was read");
    assert_no_differences(&difference(&written.aux, &source.aux, name).into_iter().collect::<Vec<_>>());
}

/// A control: it passes whether the second header is carried or made anew.
#[test]
fn drawings_with_the_librarys_own_second_header_keep_it() {
    for name in ALREADY_EQUAL {
        assert_no_differences(&rewrite_twice(&fixture(name), name));
    }
}

// ── Sources in which every byte of the second header tells ──────────────────

/// An AC1015 file with another second header. The section is stored as it is,
/// where the locator with the number 5 says; every other section keeps its
/// place, since the handle map holds offsets into the file.
///
/// `declared` is the length the locator gives. A header that does not fill the
/// old one's place exactly goes to the end of the file, so that nothing
/// follows its last byte.
fn ac1015_with_aux(file: &[u8], aux: &[u8], declared: usize) -> Vec<u8> {
    let mut file = file.to_vec();
    let locators_end = 0x19 + 9 * long(&file, 0x15) as usize;
    let record = (0x19..locators_end)
        .step_by(9)
        .find(|&at| file[at] == 5)
        .expect("AuxHeader locator");
    let mut start = long(&file, record + 1) as usize;
    if aux.len() == declared && declared == long(&file, record + 5) as usize {
        file[start..start + declared].copy_from_slice(aux);
    } else {
        start = file.len();
        file.extend_from_slice(aux);
    }
    file[record + 1..record + 5].copy_from_slice(&(start as i32).to_le_bytes());
    file[record + 5..record + 9].copy_from_slice(&(declared as i32).to_le_bytes());
    let checksum = crc16(CRC16_SEED, &file[..locators_end]);
    file[locators_end..locators_end + 2].copy_from_slice(&checksum.to_le_bytes());
    file
}

/// Takes a file with paged sections apart and puts it into its container anew
/// with another second header, in one page or in pages of `page_size` bytes.
fn repack(file: &[u8], aux: &[u8], page_size: Option<usize>) -> Vec<u8> {
    let mut input = Container::open(file);
    let sections = input.info.section_descriptors.clone();
    let mut output = Cursor::new(Vec::new());
    if input.version == AC1021 {
        let mut writer = DwgFileHeaderWriterAC21::new(AC1021, &mut output).unwrap();
        for section in &sections {
            if section.name == AUX {
                // The writer gives this section pages of a fixed size, so each
                // page is added as a section and they are joined below.
                for page in aux.chunks(page_size.unwrap_or(aux.len())) {
                    writer.add_section(&mut output, AUX, page).unwrap();
                }
            } else {
                let bytes = input.section(&section.name);
                writer.add_section(&mut output, &section.name, &bytes).unwrap();
            }
        }
        writer.write_file(&mut output).unwrap();
        let mut file = output.into_inner();
        if page_size.is_some() {
            edit_ac21_section_map(&mut file, |sections| {
                let first = sections.iter().position(Ac21Section::is_aux).unwrap();
                while sections.get(first + 1).is_some_and(Ac21Section::is_aux) {
                    let mut next = sections.remove(first + 1);
                    next.pages[0][0] = sections[first].fields[0];
                    sections[first].fields[0] += next.fields[0];
                    sections[first].pages.append(&mut next.pages);
                }
            });
        }
        return file;
    }

    let maintenance = input.info.acad_maintenance_version;
    let mut writer =
        DwgFileHeaderWriterAC18::new(input.version, maintenance, &mut output).unwrap();
    writer.set_code_page(input.info.code_page);
    for section in &sections {
        let full_page = section.decompressed_size as usize;
        if section.name == AUX {
            let page_size = page_size.unwrap_or(full_page);
            writer.add_section(&mut output, AUX, aux, true, page_size).unwrap();
        } else {
            // A section of zeros has no page in the file.
            let bytes = if section.pages.is_empty() {
                vec![0; section.compressed_size as usize]
            } else {
                input.section(&section.name)
            };
            let compressed = section.encoding == 2;
            writer.add_section(&mut output, &section.name, &bytes, compressed, full_page).unwrap();
        }
    }
    writer.write_file(&mut output).unwrap();
    output.into_inner()
}

/// One entry of the section map of an AC1021 file.
struct Ac21Section {
    /// Data size, page size, encryption, hash, name length, unknown, encoding
    /// and number of pages.
    fields: [u64; 8],
    name: Vec<u8>,
    /// Offset in the section, page size, page id, decompressed size,
    /// compressed size, checksum and CRC.
    pages: Vec<[u64; 7]>,
}

impl Ac21Section {
    fn is_aux(&self) -> bool {
        self.name.chunks_exact(2).map(|pair| pair[0]).eq(AUX.bytes().chain([0]))
    }
}

fn take_words<const N: usize>(bytes: &mut &[u8]) -> [u64; N] {
    std::array::from_fn(|_| {
        let (word, rest) = bytes.split_at(8);
        *bytes = rest;
        u64::from_le_bytes(word.try_into().unwrap())
    })
}

/// Changes the section map of an AC1021 file in its place, with the checksums
/// that cover it.
fn edit_ac21_section_map(file: &mut [u8], edit: impl FnOnce(&mut Vec<Ac21Section>)) {
    let info = Container::open(file).info;
    let mut metadata = info.ac21_metadata.expect("AC1021 metadata");
    let (map_offset, map_size) = info.page_records[&(metadata.sections_map_id as i32)];
    let start = AC21_DATA_START + map_offset as usize;
    let packed_len = metadata.sections_map_size_compressed as usize;
    let factor = (packed_len.next_multiple_of(8)
        * metadata.sections_map_correction_factor as usize)
        .div_ceil(239);
    let mut packed = vec![0; factor * 239];
    reed_solomon_decode(&file[start..], &mut packed, factor, 239);
    let mut map = vec![0; metadata.sections_map_size_uncompressed as usize];
    if packed_len == map.len() {
        map.copy_from_slice(&packed[..packed_len]);
    } else {
        decompress_ac21(&packed, 0, packed_len as u32, &mut map);
    }
    // The map's checksums start from `crc_seed`. `sections_map_crc_seed` is
    // that seed in an encoded form, not the one they are made with.
    let seed = metadata.crc_seed;
    assert_eq!(
        metadata.sections_map_crc_uncompressed,
        dwg_ac21_mirrored_crc64(seed, map.len() as u32, &map),
        "the checksum the file has for its section map"
    );

    let mut sections = Vec::new();
    let mut rest = map.as_slice();
    while rest.len() >= 64 {
        let fields: [u64; 8] = take_words(&mut rest);
        let (name, after) = rest.split_at(fields[4] as usize);
        rest = after;
        let pages = (0..fields[7]).map(|_| take_words(&mut rest)).collect();
        sections.push(Ac21Section { fields, name: name.to_vec(), pages });
    }
    edit(&mut sections);
    map.clear();
    for section in &mut sections {
        section.fields[7] = section.pages.len() as u64;
        map.extend(section.fields.iter().flat_map(|word| word.to_le_bytes()));
        map.extend_from_slice(&section.name);
        map.extend(section.pages.iter().flatten().flat_map(|word| word.to_le_bytes()));
    }

    let packed = compress_ac21(&map);
    let factor = packed.len().next_multiple_of(8).div_ceil(239);
    assert!(packed.len() < map.len(), "the changed section map is stored compressed");
    assert!(factor * 255 <= map_size as usize, "the changed section map fits its page");
    let page = &mut file[start..start + factor * 255];
    reed_solomon_encode(&packed, page, factor, 239, RS_SYSTEM_PRIM_POLY);

    metadata.sections_amount = sections.len() as u64 + 1;
    metadata.sections_map_correction_factor = 1;
    metadata.sections_map_size_compressed = packed.len() as u64;
    metadata.sections_map_size_uncompressed = map.len() as u64;
    metadata.sections_map_crc_compressed =
        dwg_ac21_mirrored_crc64(seed, packed.len() as u32, &packed);
    metadata.sections_map_crc_uncompressed = dwg_ac21_mirrored_crc64(seed, map.len() as u32, &map);
    metadata.header_crc64 = dwg_ac21_header_crc64(&metadata.to_bytes());
    let metadata = metadata.to_bytes();
    let mut file_header = [0; 3 * 239];
    reed_solomon_decode(&file[0x80..], &mut file_header, 3, 239);
    let crc = dwg_ac21_normal_crc64(0, metadata.len() as u32, &metadata);
    file_header[16..24].copy_from_slice(&crc.to_le_bytes());
    file_header[24..28].copy_from_slice(&(-(metadata.len() as i32)).to_le_bytes());
    file_header[32..32 + metadata.len()].copy_from_slice(&metadata);
    let page = &mut file[0x80..0x80 + 3 * 255];
    reed_solomon_encode(&file_header, page, 3, 239, RS_SYSTEM_PRIM_POLY);
}

/// A drawing, and a second header for it of which every byte after the three
/// the section begins with is neither zero nor what the library writes there,
/// and no two neighbours are alike; but the two dates and the next free handle
/// say what the drawing's main header says.
struct Dense {
    version: DxfVersion,
    layout: Layout,
    precursor: Vec<u8>,
    main: Repeated,
    aux: Vec<u8>,
}

impl Dense {
    fn new(version: DxfVersion) -> Self {
        Self::with_header(version, |_| {})
    }

    /// The same with `edit` made in the drawing's main header.
    fn with_header(version: DxfVersion, edit: impl FnOnce(&mut HeaderVariables)) -> Self {
        // The drawing's own dates are zero, which would not tell a date that
        // was kept from one that was lost.
        let mut document = read(LEGACY);
        document.version = version;
        document.header.universal_create_date_julian = 2_450_814.0 + 41_738_156.0 / MS_PER_DAY;
        document.header.universal_update_date_julian = 2_451_179.0 + 76_319_553.0 / MS_PER_DAY;
        document.header.create_date_julian = 2_450_814.0 + 34_538_156.0 / MS_PER_DAY;
        document.header.update_date_julian = 2_451_179.0 + 69_119_553.0 / MS_PER_DAY;
        edit(&mut document.header);
        let precursor = write(&document);
        let unchanged = Headers::read(&precursor, "unchanged drawing");
        let rebuilt = Headers::read(&write(&read(&precursor)), "unchanged drawing, written");
        assert_eq!((unchanged.version, rebuilt.version), (version, version));
        assert_eq!(rebuilt.main, unchanged.main, "{version:?}: a rewrite keeps the main header");

        let (layout, main) = (unchanged.layout, unchanged.main);
        assert_eq!(
            main.dates,
            Repeated::from(&document.header).dates,
            "{version:?}: the dates reached the main header"
        );
        let mut aux = unchanged.aux;
        for (field, range) in layout.repeated().into_iter().enumerate() {
            aux[range].copy_from_slice(&main.stored(field));
        }
        let telling = Self::telling(layout);
        for &at in &telling {
            aux[at] = (0..254)
                .map(|step| ((step + at * 17) % 254 + 1) as u8)
                .find(|&value| {
                    value != rebuilt.aux[at]
                        && value != aux[at - 1]
                        && (telling.contains(&(at + 1)) || aux.get(at + 1) != Some(&value))
                })
                .unwrap();
        }
        for &at in &telling {
            assert!(
                aux[at] != 0 && aux[at] != rebuilt.aux[at] && aux[at] != aux[at - 1],
                "{version:?}: byte {at} tells"
            );
        }
        assert_eq!(aux[..3], SIGNATURE);
        Self { version, layout, precursor, main, aux }
    }

    /// A source whose second header says other dates and another next free
    /// handle than its main header.
    fn saying_otherwise(version: DxfVersion) -> Self {
        Self::new(version).with_own_values()
    }

    /// The same drawing with other dates and another next free handle in its
    /// second header than its main header says.
    fn with_own_values(mut self) -> Self {
        let own = Repeated {
            dates: [(2_450_012, 13_249_711), (2_450_456, 73_912_002)],
            seed: self.main.seed + 0x0102_0304,
        };
        assert_eq!(own.differs(&self.main), [true; 3], "the two headers differ in all three");
        for (field, range) in self.layout.repeated().into_iter().enumerate() {
            self.aux[range].copy_from_slice(&own.stored(field));
        }
        self
    }

    /// Every place but the first three bytes and the three repeated values.
    fn telling(layout: Layout) -> Vec<usize> {
        let [create, _, seed] = layout.repeated();
        (3..create.start).chain(seed.end..layout.len()).collect()
    }

    fn six(&self) -> Six {
        self.layout.read_six(&self.aux)
    }

    /// The file in which the drawing has this second header, stored whole.
    fn file(&self) -> Vec<u8> {
        self.file_in_pages(None)
    }

    fn file_in_pages(&self, page_size: Option<usize>) -> Vec<u8> {
        let file = if self.version == AC1015 {
            assert!(page_size.is_none(), "AC1015 has no pages");
            ac1015_with_aux(&self.precursor, &self.aux, self.aux.len())
        } else {
            repack(&self.precursor, &self.aux, page_size)
        };
        let headers = Headers::read(&file, "made source");
        assert_eq!(headers.version, self.version);
        assert!(headers.aux == self.aux, "{:?}: the container gives the changed part", self.version);
        assert_eq!(headers.main, self.main, "{:?}: the main header is unchanged", self.version);
        if self.version != AC1015 {
            let pages = page_size.map_or(1, |size| self.aux.len().div_ceil(size));
            assert_eq!(Container::open(&file).aux_pages().len(), pages, "pages of the part");
        }
        self.read(&file, false);
        file
    }

    /// Reads a file made from the drawing, and checks that it is the drawing.
    fn read(&self, file: &[u8], recovery: bool) -> CadDocument {
        let original = read(&self.precursor);
        let document = read_as(file, recovery);
        assert_eq!(document.version, self.version);
        assert!(original.entities().next().is_some(), "the drawing has entities");
        assert!(document.entities().eq(original.entities()), "{:?}: entities", self.version);
        assert!(document.header == original.header, "{:?}: header variables", self.version);
        document
    }
}

fn assert_every_byte_kept(version: DxfVersion) {
    let source = Dense::new(version);
    let file = source.file();
    let mut differences = rewrite_twice(&file, &format!("{version:?}"));
    for recovery in [false, true] {
        let context = format!("{version:?}, recovery={recovery}");
        let written = Headers::read(&write(&source.read(&file, recovery)), &context);
        assert_eq!(written.main, source.main, "{context}: nothing in the main header changed");
        differences.extend(difference(&written.aux, &source.aux, &context));
    }
    assert_no_differences(&differences);
}

#[test]
fn ac1015_keeps_every_byte_of_the_second_header() {
    assert_every_byte_kept(AC1015);
}

#[test]
fn ac1018_keeps_every_byte_of_the_second_header() {
    assert_every_byte_kept(AC1018);
}

#[test]
fn ac1021_keeps_every_byte_of_the_second_header() {
    assert_every_byte_kept(AC1021);
}

#[test]
fn ac1024_keeps_every_byte_of_the_second_header() {
    assert_every_byte_kept(AC1024);
}

#[test]
fn ac1027_keeps_every_byte_of_the_second_header() {
    assert_every_byte_kept(AC1027);
}

#[test]
fn ac1032_keeps_every_byte_of_the_second_header() {
    assert_every_byte_kept(AC1032);
}

#[test]
fn ac1021_written_without_compression_keeps_every_byte_of_the_second_header() {
    let source = Dense::new(AC1021);
    let file = write_without_compression(&read(&source.file()));
    let written = Headers::read(&file, "without compression");
    assert_eq!(written.main, source.main, "nothing in the main header changed");
    let differences: Vec<_> =
        difference(&written.aux, &source.aux, "without compression").into_iter().collect();
    assert_no_differences(&differences);
}

#[test]
fn a_second_header_laid_over_several_pages_is_kept_whole() {
    let mut differences = Vec::new();
    for version in [AC1021, AC1024, AC1032] {
        let source = Dense::new(version);
        for page_size in [50, source.layout.counts_end()] {
            let file = source.file_in_pages(Some(page_size));
            for recovery in [false, true] {
                let context = format!("{version:?}, pages of {page_size}, recovery={recovery}");
                let written = Headers::read(&write(&source.read(&file, recovery)), &context);
                assert_eq!(written.main, source.main, "{context}: main header");
                differences.extend(difference(&written.aux, &source.aux, &context));
            }
        }
    }
    assert_no_differences(&differences);
}

#[test]
fn two_open_drawings_keep_their_own_second_headers() {
    let first = Dense::new(AC1032);
    let mut second = Dense::new(AC1032);
    for at in Dense::telling(second.layout) {
        second.aux[at] ^= 0x80;
    }
    let documents = [&first, &second].map(|source| read(&source.file()));
    let mut differences = Vec::new();
    for (source, document) in [&first, &second].into_iter().zip(&documents) {
        let written = Headers::read(&write(document), "open drawing");
        assert_eq!(written.main, source.main);
        differences.extend(difference(&written.aux, &source.aux, "open drawing"));
    }
    assert_no_differences(&differences);
}

// ── A value of the main header that changed ─────────────────────────────────

/// A day and a time of day that no whole fraction of a day gives.
const NEW_DATE: f64 = 2_451_545.0 + 32_123_457.0 / MS_PER_DAY;

fn clear_dates(header: &mut HeaderVariables) {
    header.universal_create_date_julian = 0.0;
    header.universal_update_date_julian = 0.0;
    header.create_date_julian = 0.0;
    header.update_date_julian = 0.0;
}

struct Edit {
    name: &'static str,
    apply: fn(&mut CadDocument),
    /// Which values of the written main header then differ from the source's:
    /// creation date, update date, next free handle.
    changes: [bool; 3],
}

const EDITS: [Edit; 20] = [
    Edit { name: "nothing", apply: |_| {}, changes: [false; 3] },
    Edit {
        name: "creation date",
        apply: |document| document.header.universal_create_date_julian = NEW_DATE,
        changes: [true, false, false],
    },
    Edit {
        name: "update date",
        apply: |document| document.header.universal_update_date_julian = NEW_DATE,
        changes: [false, true, false],
    },
    Edit {
        name: "next free handle",
        apply: |document| document.header.handle_seed = 0x3a12_3456,
        changes: [false, false, true],
    },
    Edit {
        name: "next free handle beyond 32 bits",
        apply: |document| document.header.handle_seed = 0x1_2345_6789,
        changes: [false, false, true],
    },
    Edit {
        name: "next free handle, to the largest signed number of 32 bits",
        apply: |document| document.header.handle_seed = 0x7fff_ffff,
        changes: [false, false, true],
    },
    Edit {
        // The second header's field is signed, so this one is too large for it.
        name: "next free handle, to one more than the largest signed number",
        apply: |document| document.header.handle_seed = 0x8000_0000,
        changes: [false, false, true],
    },
    Edit {
        name: "a line added",
        apply: |document| {
            let line = Line::from_points(Vector3::ZERO, Vector3::new(5.0, 3.0, 0.0));
            document.add_entity(EntityType::Line(line)).expect("add a line");
        },
        changes: [false, false, true],
    },
    Edit {
        // The writer raises the handle above the line's. The second header
        // must say what the written main header says, not what was set here.
        name: "a line added, and the next free handle set to one that is in use",
        apply: |document| {
            let line = Line::from_points(Vector3::ZERO, Vector3::new(5.0, 3.0, 0.0));
            document.add_entity(EntityType::Line(line)).expect("add a line");
            document.header.handle_seed = 1;
        },
        changes: [false, false, true],
    },
    Edit {
        // The writer raises it above every handle in use, to what it was.
        name: "next free handle, to one that is in use",
        apply: |document| document.header.handle_seed = 1,
        changes: [false; 3],
    },
    Edit {
        name: "all three",
        apply: |document| {
            document.header.universal_create_date_julian = NEW_DATE;
            document.header.universal_update_date_julian = NEW_DATE + 1.25;
            document.header.handle_seed = 0x3a12_3456;
        },
        changes: [true; 3],
    },
    Edit {
        name: "both dates, to earlier ones",
        apply: |document| {
            let earlier = 2_440_000.0 + 45_296_789.0 / MS_PER_DAY;
            document.header.universal_create_date_julian = earlier;
            document.header.universal_update_date_julian = earlier + 1.25;
        },
        changes: [true, true, false],
    },
    Edit {
        name: "all dates cleared",
        apply: |document| clear_dates(&mut document.header),
        changes: [true, true, false],
    },
    Edit {
        // The least change a file stores; both dates stay on their day.
        name: "both dates by a millisecond",
        apply: |document| {
            document.header.universal_create_date_julian += 1.0 / MS_PER_DAY;
            document.header.universal_update_date_julian += 1.0 / MS_PER_DAY;
        },
        changes: [true, true, false],
    },
    Edit {
        name: "both dates by less than a file stores",
        apply: |document| {
            document.header.universal_create_date_julian += 1e-9;
            document.header.universal_update_date_julian += 1e-9;
        },
        changes: [false; 3],
    },
    Edit {
        name: "the local dates, beside universal dates that are set",
        apply: |document| {
            document.header.create_date_julian = NEW_DATE;
            document.header.update_date_julian = NEW_DATE;
        },
        changes: [false; 3],
    },
    Edit {
        // For a universal date of zero the library writes the local date, so
        // the written main header says what the source's says.
        name: "the universal dates cleared, the local dates equal to them",
        apply: |document| {
            let header = &mut document.header;
            header.create_date_julian = std::mem::take(&mut header.universal_create_date_julian);
            header.update_date_julian = std::mem::take(&mut header.universal_update_date_julian);
        },
        changes: [false; 3],
    },
    Edit {
        name: "the drawing's units",
        apply: |document| document.header.insertion_units = 6,
        changes: [false; 3],
    },
    // A caller can set the field for the format read. It does not change what
    // the drawing was read from.
    Edit {
        name: "the field for the format read, cleared",
        apply: |document| document.dwg_source_version = None,
        changes: [false; 3],
    },
    Edit {
        name: "the field for the format read, set to another format",
        apply: |document| {
            assert_ne!(document.version, AC1018);
            document.dwg_source_version = Some(AC1018);
        },
        changes: [false; 3],
    },
];

/// Writes the source with `writer` after each edit. For each of the three
/// repeated values, and for the other bytes, it is printed whether they are as
/// they must be; all that is wrong is returned.
fn check_edits(source: &Dense, context: &str, writer: fn(&CadDocument) -> Vec<u8>) -> Vec<String> {
    let file = source.file();
    let original = Headers::read(&file, context);
    let mut differences = Vec::new();
    for edit in &EDITS {
        let context = format!("{:?}, {context}, changed: {}", source.version, edit.name);
        let mut document = read(&file);
        (edit.apply)(&mut document);
        let written = Headers::read(&writer(&document), &context);
        assert_eq!(original.main.differs(&written.main), edit.changes, "{context}: main header");

        let expected = original.carried_to(&written);
        let [create, update, seed] = source.layout.repeated();
        let mut verdict = Vec::new();
        for (label, range) in [("creation", create), ("update", update), ("handle", seed)] {
            let kept = written.aux[range.clone()] == expected[range];
            verdict.push(format!("{label} {}", if kept { "right" } else { "WRONG" }));
        }
        let rest = Dense::telling(source.layout).into_iter().all(|at| written.aux[at] == expected[at]);
        verdict.push(format!("the rest {}", if rest { "right" } else { "WRONG" }));
        println!("{context}: {}", verdict.join(", "));
        differences.extend(difference(&written.aux, &expected, &context));
    }
    differences
}

#[test]
fn a_changed_date_or_next_free_handle_alone_is_written_into_the_second_header() {
    let mut differences = Vec::new();
    for version in [AC1015, AC1021, AC1024, AC1032] {
        differences.extend(check_edits(&Dense::new(version), "both headers alike", write));
    }
    assert_no_differences(&differences);
}

#[test]
fn a_second_header_that_says_otherwise_follows_only_the_value_that_changed() {
    let mut differences = Vec::new();
    for version in [AC1015, AC1021, AC1024, AC1032] {
        let source = Dense::saying_otherwise(version);
        differences.extend(check_edits(&source, "headers that differ", write));
    }
    assert_no_differences(&differences);
}

#[test]
fn ac1021_written_without_compression_follows_only_the_value_that_changed() {
    let source = Dense::saying_otherwise(AC1021);
    let context = "headers that differ, without compression";
    assert_no_differences(&check_edits(&source, context, write_without_compression));
}

#[test]
fn a_next_free_handle_too_large_for_the_second_header_is_written_where_it_changed() {
    const TOO_LARGE: u64 = 0x1_2345_6789;
    let mut differences = Vec::new();
    for version in [AC1015, AC1021, AC1024, AC1032] {
        let mut source = Dense::with_header(version, |header| header.handle_seed = TOO_LARGE);
        assert_eq!(source.main.seed, TOO_LARGE, "{version:?}: the main header has the handle");
        let field = source.layout.repeated()[2].clone();
        source.aux[field].copy_from_slice(&0x0102_0304_i32.to_le_bytes());
        let file = source.file();
        let original = Headers::read(&file, "handle too large");
        // Unchanged; the next one; and one that has the same low 32 bits.
        for seed in [TOO_LARGE, TOO_LARGE + 1, TOO_LARGE + (1 << 32)] {
            let context = format!("{version:?}, next free handle {TOO_LARGE:#x} to {seed:#x}");
            let mut document = read(&file);
            document.header.handle_seed = seed;
            let written = Headers::read(&write(&document), &context);
            assert_eq!(written.main, Repeated { seed, ..source.main }, "{context}: main header");
            differences.extend(difference(&written.aux, &original.carried_to(&written), &context));
        }
    }
    assert_no_differences(&differences);
}

/// Reads the source, makes `edit` in its main header and writes it. The main
/// header of the written file must say `main`.
fn rewritten_with(
    source: &Dense,
    edit: fn(&mut HeaderVariables),
    main: Repeated,
    context: &str,
) -> Option<String> {
    let context = format!("{:?}, {context}", source.version);
    let file = source.file();
    let original = Headers::read(&file, &context);
    let mut document = read(&file);
    edit(&mut document.header);
    let written = Headers::read(&write(&document), &context);
    assert_eq!(written.main, main, "{context}: main header");
    difference(&written.aux, &original.carried_to(&written), &context)
}

#[test]
fn a_next_free_handle_that_falls_is_written_into_the_second_header() {
    let mut differences = Vec::new();
    for version in FORMATS {
        // Both handles are above every handle in use, so the writer keeps them.
        let source = Dense::with_header(version, |header| header.handle_seed = 0x5000)
            .with_own_values();
        assert_eq!(source.main.seed, 0x5000, "{version:?}: the main header has the handle");
        differences.extend(rewritten_with(
            &source,
            |header| header.handle_seed = 0x4000,
            Repeated { seed: 0x4000, ..source.main },
            "next free handle 0x5000 to 0x4000",
        ));
    }
    assert_no_differences(&differences);
}

#[test]
fn dates_that_round_to_the_same_midnight_leave_the_second_header_as_it_is() {
    const MIDNIGHTS: [f64; 2] = [2_450_815.0, 2_451_180.0];
    let mut differences = Vec::new();
    for version in FORMATS {
        let source = Dense::with_header(version, |header| {
            [header.universal_create_date_julian, header.universal_update_date_julian] = MIDNIGHTS;
        })
        .with_own_values();
        assert_eq!(source.main.dates, [(2_450_815, 0), (2_451_180, 0)], "{version:?}: midnights");
        differences.extend(rewritten_with(
            &source,
            |header| {
                // Still the day before, but nearer to midnight than to the
                // last millisecond a file stores for that day.
                let [created, updated] = MIDNIGHTS.map(|midnight| midnight - 0.25 / MS_PER_DAY);
                assert!(created < MIDNIGHTS[0] && updated < MIDNIGHTS[1]);
                header.universal_create_date_julian = created;
                header.universal_update_date_julian = updated;
            },
            source.main,
            "dates a quarter of a millisecond before midnight",
        ));
    }
    assert_no_differences(&differences);
}

#[test]
fn a_second_header_with_dates_beside_a_main_header_without_keeps_them() {
    let mut differences = Vec::new();
    for version in FORMATS {
        let source = Dense::with_header(version, clear_dates).with_own_values();
        assert_eq!(source.main.dates, [(0, 0); 2], "{version:?}: the main header has no dates");
        differences.extend(rewritten_with(&source, |_| {}, source.main, "nothing changed"));
    }
    assert_no_differences(&differences);
}

/// Sets the local dates of a drawing that has no dates. The library then writes
/// them as the universal dates too, and the second header must follow.
fn date_an_undated_drawing(file: &[u8], context: &str) -> Option<String> {
    let original = Headers::read(file, context);
    assert_eq!(original.main.dates, [(0, 0); 2], "{context}: the source has no dates");
    let mut document = read(file);
    document.header.create_date_julian = NEW_DATE;
    document.header.update_date_julian = NEW_DATE + 1.25;
    let written = Headers::read(&write(&document), context);
    assert_eq!(
        written.main.dates,
        [(2_451_545, 32_123_457), (2_451_546, 53_723_457)],
        "{context}: the main header has the new dates"
    );
    difference(&written.aux, &original.carried_to(&written), context)
}

#[test]
fn local_dates_set_in_an_undated_drawing_are_written_into_the_second_header() {
    let mut differences = Vec::new();
    for version in FORMATS {
        let source = Dense::with_header(version, clear_dates);
        let context = format!("{version:?}, local dates set");
        differences.extend(date_an_undated_drawing(&source.file(), &context));
    }
    assert_no_differences(&differences);
}

/// A control: in these drawings the second header is the library's own, so a
/// second header made anew has the new dates too.
#[test]
fn local_dates_set_in_the_repositorys_undated_drawings_reach_the_second_header() {
    for name in ALREADY_EQUAL {
        let differences: Vec<_> = date_an_undated_drawing(&fixture(name), name).into_iter().collect();
        assert_no_differences(&differences);
    }
}

// ── Controls: where the second header is made anew ──────────────────────────

/// The second header is the library's own: its fixed numbers, the numbers of
/// the written format, what the written file's main header says, and `six`.
fn assert_rebuilt(file: &[u8], version: DxfVersion, six: Six, context: &str) {
    let written = Headers::read(file, context);
    assert_eq!(written.version, version, "{context}: written format");
    let layout = written.layout;
    assert_eq!(layout.read_six(&written.aux), six, "{context}: save counts and mark");

    let x = layout.extra;
    let release: i16 = match version {
        AC1015 => 23,
        AC1018 => 25,
        AC1021 => 27,
        AC1024 => 29,
        AC1027 => 31,
        AC1032 => 33,
        other => panic!("no AuxHeader in {other:?}"),
    };
    // An AC1015 file has no maintenance number in the section.
    let maintenance = if version == AC1015 { 0 } else { i32::from(file[0x0b]) };
    let mut expected = vec![0; layout.len()];
    expected[..3].copy_from_slice(&SIGNATURE);
    for at in [3, 23 + x, 27 + 2 * x] {
        expected[at..at + 2].copy_from_slice(&release.to_le_bytes());
        expected[at + 2..at + 4 + x].copy_from_slice(&maintenance.to_le_bytes()[..2 + x]);
    }
    expected[11 + x..15 + x].fill(0xff);
    let shorts = 31 + 3 * x;
    expected[shorts..shorts + 12].copy_from_slice(&[5, 0, 0x93, 8, 5, 0, 0x93, 8, 0, 0, 1, 0]);
    for (field, range) in layout.repeated().into_iter().enumerate() {
        expected[range].copy_from_slice(&written.main.stored(field));
    }
    for (range, value) in layout.six().into_iter().zip(six) {
        let len = range.len();
        expected[range].copy_from_slice(&value.to_le_bytes()[..len]);
    }
    assert_no_differences(&difference(&written.aux, &expected, context).into_iter().collect::<Vec<_>>());
}

#[test]
fn a_new_drawing_gets_the_librarys_own_second_header() {
    for version in FORMATS {
        // A drawing of the same format was read and written before.
        let source = Dense::new(version);
        write(&read(&source.file()));
        for read_format in [None, Some(version)] {
            let mut document = CadDocument::with_version(version);
            // A caller can set this for a drawing that was never read.
            document.dwg_source_version = read_format;
            let context = format!("new {version:?} drawing, format read {read_format:?}");
            assert_rebuilt(&write(&document), version, FRESH_SIX, &context);
        }
    }
}

#[test]
fn a_drawing_written_in_another_format_keeps_only_the_six_values() {
    for (from, targets) in [
        (AC1015, vec![AC1018, AC1021, AC1024, AC1032]),
        (AC1018, vec![AC1024, AC1015]),
        (AC1021, vec![AC1024, AC1032, AC1015]),
        (AC1024, vec![AC1018, AC1027, AC1032, AC1021, AC1015]),
        (AC1027, vec![AC1024, AC1032]),
        (AC1032, vec![AC1027, AC1024, AC1021, AC1015]),
    ] {
        let source = Dense::new(from);
        let file = source.file();
        for to in targets {
            // A caller may also say that the drawing was read in the new format.
            for read_format in [from, to] {
                let mut document = read(&file);
                document.version = to;
                document.dwg_source_version = Some(read_format);
                let context = format!("{from:?} as {to:?}, format read {read_format:?}");
                assert_rebuilt(&write(&document), to, source.six(), &context);
            }
        }
    }
}

/// Reads a file whose second header is not whole and writes it in the format
/// read. The six values are as given, and all else is the library's own.
fn assert_not_carried(source: &Dense, file: &[u8], recovery: bool, six: Six, context: &str) {
    let context = format!("{:?}, {context}, recovery={recovery}", source.version);
    let document = source.read(file, recovery);
    assert_rebuilt(&write(&document), source.version, six, &context);
}

#[test]
fn ac1015_second_header_without_its_last_bytes_is_not_carried() {
    let source = Dense::new(AC1015);
    for supplied in [107, 122] {
        let part = &source.aux[..supplied];
        let declared_short = ac1015_with_aux(&source.precursor, part, supplied);
        let mut container = Container::open(&declared_short);
        assert_eq!((container.aux_length(), container.section(AUX)), (supplied, part.to_vec()));

        let ends_early = ac1015_with_aux(&source.precursor, part, 123);
        let mut container = Container::open_as(&ends_early, true);
        assert_eq!((container.aux_length(), container.section(AUX)), (123, part.to_vec()));

        for recovery in [false, true] {
            for (file, how) in [(&declared_short, "declares"), (&ends_early, "ends after")] {
                let context = format!("{how} {supplied} of 123 bytes");
                assert_not_carried(&source, file, recovery, source.six(), &context);
            }
        }
    }
}

/// Changes the header of a page of an AC18 container, which is stored masked.
fn edit_ac18_page_header(file: &mut [u8], page: usize, edit: impl FnOnce(&mut [u8])) {
    let header = &mut file[page..page + 32];
    apply_mask(header, page as u64);
    edit(header);
    apply_mask(header, page as u64);
}

/// The page of the second header gives only the first `supplied` bytes; the
/// file still declares the whole length, and the page's checksums are right.
fn ac18_page_supplying(source: &Dense, supplied: usize) -> Vec<u8> {
    let payload = DwgLZ77AC18Compressor::new().compress(&source.aux[..supplied], 0, supplied);
    ac18_page_with(source, &payload)
}

/// The page of the second header has `payload` as its compressed data, with
/// the checksums that are right for it.
fn ac18_page_with(source: &Dense, payload: &[u8]) -> Vec<u8> {
    let mut file = source.file();
    let page = Container::open(&file).aux_pages()[0].0;
    edit_ac18_page_header(&mut file, page, |header| {
        assert!(payload.len() <= long(header, 8) as usize, "the shorter page fits");
        header[8..12].copy_from_slice(&(payload.len() as i32).to_le_bytes());
        header[24..28].fill(0);
        let data_checksum = adler32_checksum(0, payload);
        header[28..32].copy_from_slice(&data_checksum.to_le_bytes());
        let checksum = adler32_checksum(data_checksum, header);
        header[24..28].copy_from_slice(&checksum.to_le_bytes());
    });
    file[page + 32..page + 32 + payload.len()].copy_from_slice(payload);
    file
}

/// Compressed data of an AC1021 page that is one literal run.
fn ac21_literal(data: &[u8]) -> Vec<u8> {
    let mut payload = vec![0x0f, (data.len() - 23) as u8];
    let mut chunks = data.chunks_exact(32);
    for chunk in &mut chunks {
        for lane in chunk.chunks_exact(8).rev() {
            payload.extend_from_slice(lane);
        }
    }
    let tail = chunks.remainder();
    let places: [u8; 32] = std::array::from_fn(|index| index as u8);
    let mut order = [0; 32];
    decompress_copy_n_reordered(&places, 0, &mut order, 0, tail.len());
    let start = payload.len();
    payload.resize(start + tail.len(), 0);
    for (&place, &byte) in order.iter().zip(tail) {
        payload[start + place as usize] = byte;
    }
    payload
}

/// As `ac18_page_supplying`, for AC1021.
fn ac21_page_supplying(source: &Dense, supplied: usize) -> Vec<u8> {
    ac21_page_with(source, &ac21_literal(&source.aux[..supplied]))
}

/// As `ac18_page_with`, for AC1021.
fn ac21_page_with(source: &Dense, payload: &[u8]) -> Vec<u8> {
    let mut file = source.file();
    let (page, size) = Container::open(&file).aux_pages()[0];
    assert!(size >= 255 && payload.len() != source.aux.len());
    reed_solomon_encode(payload, &mut file[page..page + 255], 1, 251, RS_DATA_PRIM_POLY);
    edit_ac21_section_map(&mut file, |sections| {
        let aux = sections.iter_mut().find(|section| section.is_aux()).unwrap();
        assert_eq!((aux.fields[0], aux.pages[0][3]), (123, 123), "declared sizes stay");
        aux.pages[0][4] = payload.len() as u64;
    });
    file
}

#[test]
fn a_paged_second_header_without_its_last_bytes_is_not_carried() {
    for version in [AC1021, AC1024, AC1032] {
        let source = Dense::new(version);
        let whole = source.layout.len();
        for supplied in [source.layout.counts_end(), whole - 1] {
            let file = if version == AC1021 {
                ac21_page_supplying(&source, supplied)
            } else {
                ac18_page_supplying(&source, supplied)
            };
            let mut container = Container::open(&file);
            assert_eq!(container.aux_length(), whole, "declared length");
            let aux = container.section(AUX);
            assert_eq!(aux.len(), whole);
            assert_eq!(aux[..supplied], source.aux[..supplied], "{version:?}: bytes supplied");
            assert!(aux[supplied..].iter().all(|&byte| byte == 0), "{version:?}: bytes missing");
            for recovery in [false, true] {
                let context = format!("page of {supplied} bytes");
                assert_not_carried(&source, &file, recovery, source.six(), &context);
            }
        }
    }
}

/// The page's compressed data gives every byte through the last count. The 16
/// after it are a copy of bytes from before the section begins, which no page
/// can supply: what stands there after unpacking is made up by the unpacker.
#[test]
fn a_second_header_whose_last_bytes_the_unpacker_made_up_is_not_carried() {
    for version in [AC1021, AC1024, AC1032] {
        let source = Dense::new(version);
        let (whole, supplied) = (source.layout.len(), source.layout.counts_end());
        assert_eq!(whole - supplied, 16);
        let literals = &source.aux[..supplied];
        let file = if version == AC1021 {
            let mut payload = ac21_literal(literals);
            // Copy 13 + 3 bytes from 4352 bytes back.
            payload.extend_from_slice(&[0x1d, 0xff, 0x80]);
            ac21_page_with(&source, &payload)
        } else {
            // A run of literals, whose length is stored less 18.
            let mut payload = vec![0, (supplied - 18) as u8];
            payload.extend_from_slice(literals);
            // Copy 14 + 2 bytes from 1025 bytes back; then the end.
            payload.extend_from_slice(&[0x2e, 0x00, 0x10, 0x11, 0, 0]);
            ac18_page_with(&source, &payload)
        };
        let mut container = Container::open(&file);
        assert_eq!(container.aux_length(), whole, "declared length");
        let aux = container.section(AUX);
        assert_eq!(aux.len(), whole);
        assert!(aux[..supplied] == *literals, "{version:?}: bytes supplied");
        assert!(aux[supplied..] != source.aux[supplied..], "{version:?}: bytes made up");
        for recovery in [false, true] {
            let context = "copy from before the section, after the last count";
            assert_not_carried(&source, &file, recovery, source.six(), context);
        }
    }
}

/// Makes one page of the second header unreadable.
fn break_page(file: &mut [u8], version: DxfVersion, page: usize) {
    if version == AC1021 {
        edit_ac21_section_map(file, |sections| {
            let aux = sections.iter_mut().find(|section| section.is_aux()).unwrap();
            aux.pages[page][2] = 0x7fff_0000; // an id the page map does not have
        });
    } else {
        let at = Container::open(file).aux_pages()[page].0;
        edit_ac18_page_header(file, at, |header| header[8..12].fill(0)); // no data
    }
}

#[test]
fn a_second_header_of_which_a_page_fails_is_not_carried() {
    for version in [AC1021, AC1024, AC1032] {
        let source = Dense::new(version);
        let (whole, counts_end) = (source.layout.len(), source.layout.counts_end());
        for (page_size, broken, six) in [
            // Only bytes after the last count are missing.
            (counts_end, 1, source.six()),
            // The first and the last of three pages are sound.
            (50, 1, FRESH_SIX),
            // The page is the first that begins after the last count. All
            // others are sound, the one with the last byte among them.
            (8, counts_end.div_ceil(8), source.six()),
        ] {
            let mut file = source.file_in_pages(Some(page_size));
            break_page(&mut file, version, broken);
            let hole = page_size * broken..(page_size * (broken + 1)).min(whole);
            let mut container = Container::open_as(&file, true);
            assert_eq!(container.aux_length(), whole, "declared length");
            let aux = container.section(AUX);
            for at in 0..whole {
                let expected = if hole.contains(&at) { 0 } else { source.aux[at] };
                assert_eq!(aux[at], expected, "{version:?}: byte {at} beside the failed page");
            }
            let context = format!("bytes {hole:?} in a failed page");
            assert_not_carried(&source, &file, true, six, &context);
        }
    }
}

#[test]
fn a_second_header_with_a_page_checksum_that_is_wrong_is_not_carried() {
    for version in [AC1024, AC1032] {
        let source = Dense::new(version);
        let mut file = source.file_in_pages(Some(source.layout.counts_end()));
        let page = Container::open(&file).aux_pages()[1].0;
        file[page + 24] ^= 1;
        let aux = Container::open(&file).section(AUX);
        assert!(aux == source.aux, "{version:?}: the page itself still reads");
        for recovery in [false, true] {
            let context = "wrong checksum of the page after the last count";
            assert_not_carried(&source, &file, recovery, source.six(), context);
        }
    }
}

#[test]
fn a_second_header_of_another_length_is_not_carried() {
    for (version, lengths) in [
        (AC1015, vec![124, 129, 139]),
        (AC1021, vec![124, 129]),
        (AC1024, vec![122, 124, 129]),
        // 123 is the length of the other layout.
        (AC1032, vec![123, 130, 145]),
    ] {
        let source = Dense::new(version);
        for length in lengths {
            let mut aux = source.aux.clone();
            aux.truncate(length);
            aux.extend((aux.len()..length).map(|at| (at % 200) as u8 + 7));
            let file = if version == AC1015 {
                ac1015_with_aux(&source.precursor, &aux, length)
            } else {
                repack(&source.precursor, &aux, None)
            };
            let mut container = Container::open(&file);
            assert_eq!(container.aux_length(), length, "{version:?}: declared length");
            assert!(container.section(AUX) == aux, "{version:?}: the container gives {length} bytes");
            for recovery in [false, true] {
                let context = format!("declares {length} bytes");
                assert_not_carried(&source, &file, recovery, source.six(), &context);
            }
        }
    }
}

/// A control: zeros beyond the layout are no reason to lose the six values, nor
/// to carry the part cut to the layout. No byte of the source's part outside
/// its first three and the repeated values is what the library writes there.
#[test]
fn a_second_header_with_zeros_beyond_its_layout_is_not_carried() {
    let source = Dense::new(AC1032);
    let six = source.six();
    assert!(six.iter().zip(FRESH_SIX).all(|(&value, fresh)| value != fresh), "the six values tell");
    let mut aux = source.aux.clone();
    aux.extend([0; 6]);
    let file = repack(&source.precursor, &aux, None);
    let mut container = Container::open(&file);
    assert_eq!(container.aux_length(), 135, "declared length");
    assert!(container.section(AUX) == aux, "the container gives all 135 bytes");
    for recovery in [false, true] {
        assert_not_carried(&source, &file, recovery, six, "six zeros beyond the layout");
    }
}

#[test]
fn a_section_that_does_not_begin_as_a_second_header_is_not_carried() {
    for version in [AC1015, AC1021, AC1032] {
        let source = Dense::new(version);
        for at in 0..SIGNATURE.len() {
            let mut aux = source.aux.clone();
            aux[at] ^= 0x10;
            let file = if version == AC1015 {
                ac1015_with_aux(&source.precursor, &aux, aux.len())
            } else {
                repack(&source.precursor, &aux, None)
            };
            assert!(Container::open(&file).section(AUX) == aux, "{version:?}: changed part");
            assert_not_carried(&source, &file, false, FRESH_SIX, &format!("other byte {at}"));
        }
    }
}

#[cfg(feature = "serde")]
#[test]
fn a_drawing_taken_through_json_keeps_only_the_six_values() {
    for version in [AC1015, AC1021, AC1024, AC1032] {
        let source = Dense::new(version);
        let json = serde_json::to_vec(&read(&source.file())).expect("serialize drawing");
        let document: CadDocument = serde_json::from_slice(&json).expect("deserialize drawing");
        assert_eq!(document.version, version);
        assert_rebuilt(&write(&document), version, source.six(), &format!("{version:?} from JSON"));
    }
}
