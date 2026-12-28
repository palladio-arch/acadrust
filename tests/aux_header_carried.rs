//! A DWG file from AC1015 on has a second header, the section AcDb:AuxHeader.
//! These tests show that a file the library writes in the format it read holds
//! that section as the source does, but for a date or a next free handle for
//! which the header of the written file, AcDb:Header, says another value than
//! the header of the source.

use std::io::Cursor;
use std::ops::Range;
use std::path::{Path, PathBuf};

use acadrust::document::{DwgPartId, DwgUnwrittenKind, HeaderVariables};
use acadrust::io::dwg::checksum::{adler32_checksum, apply_mask};
use acadrust::io::dwg::compression::DwgLZ77AC18Compressor;
use acadrust::io::dwg::compressor_ac21::compress_ac21;
use acadrust::io::dwg::crc::{
    crc16, dwg_ac21_header_crc64, dwg_ac21_mirrored_crc64, dwg_ac21_normal_crc64,
    dwg_ac21_page_checksum, CRC16_SEED,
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
    /// AC1015 has the place of the record of the drawing's properties where the
    /// others have -1. It has -1 where there is no such record, as in every
    /// drawing here.
    has_place: bool,
}

impl Layout {
    fn of(version: DxfVersion) -> Self {
        Self { extra: if version == AC1032 { 2 } else { 0 }, has_place: version == AC1015 }
    }

    /// 123 bytes, or 129.
    fn len(self) -> usize {
        self.counts_end() + 16
    }

    /// The end of the last save count, which only 16 more bytes follow.
    fn counts_end(self) -> usize {
        107 + 3 * self.extra
    }

    /// The -1 behind the first save count.
    fn minus_one(self) -> Range<usize> {
        11 + self.extra..15 + self.extra
    }

    /// The second value that tells a second header, beside the small number at
    /// byte 3: the -1, and in AC1015 the 1 of two bytes at byte 41.
    fn second_sign(self) -> (Range<usize>, &'static [u8]) {
        if self.has_place { (41..43, &[1, 0]) } else { (self.minus_one(), &[0xff; 4]) }
    }

    /// Whether the bytes are a second header by what it holds.
    fn tells(self, aux: &[u8]) -> bool {
        let (range, sign) = self.second_sign();
        aux[3] != 0 && aux[4] == 0 && aux[range] == *sign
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

/// A drawing, and a second header for it of which every byte is neither zero
/// nor what the library writes there, and no two neighbours are alike; but the
/// first three bytes and the two values that tell a second header are the
/// library's, and the two dates and the next free handle say what the
/// drawing's main header says.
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
        assert!(layout.tells(&aux));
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

    /// Every place but the first three bytes, the two values that tell a second
    /// header, the -1 or the place in AC1015, and the three repeated values.
    fn telling(layout: Layout) -> Vec<usize> {
        let [create, _, seed] = layout.repeated();
        let (minus_one, (sign, _)) = (layout.minus_one(), layout.second_sign());
        (5..create.start)
            .filter(|at| !minus_one.contains(at) && !sign.contains(at))
            .chain(seed.end..layout.len())
            .collect()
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

/// As `ac18_page_supplying`, for AC1021. The checksum is that of the page
/// unpacked to its declared length, with zeros for the missing bytes.
fn ac21_page_supplying(source: &Dense, supplied: usize) -> Vec<u8> {
    let mut unpacked = source.aux[..supplied].to_vec();
    unpacked.resize(source.aux.len(), 0);
    let checksum = dwg_ac21_page_checksum(0, &unpacked);
    ac21_page_with(source, &ac21_literal(&source.aux[..supplied]), checksum.into())
}

/// As `ac18_page_with`, for AC1021. The section map states this checksum of
/// the unpacked page, 0 for none, and the CRC that is right for the payload.
fn ac21_page_with(source: &Dense, payload: &[u8], checksum: u64) -> Vec<u8> {
    let mut file = source.file();
    let (page, size) = Container::open(&file).aux_pages()[0];
    assert!(size >= 255 && payload.len() != source.aux.len());
    reed_solomon_encode(payload, &mut file[page..page + 255], 1, 251, RS_DATA_PRIM_POLY);
    edit_ac21_section_map(&mut file, |sections| {
        let aux = sections.iter_mut().find(|section| section.is_aux()).unwrap();
        assert_eq!((aux.fields[0], aux.pages[0][3]), (123, 123), "declared sizes stay");
        aux.pages[0][4] = payload.len() as u64;
        aux.pages[0][5] = checksum;
        aux.pages[0][6] = dwg_ac21_mirrored_crc64(0, payload.len() as u32, payload);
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
            // No checksum is right for bytes that the page does not give.
            ac21_page_with(&source, &payload, 0)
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
            for recovery in [false, true] {
                assert_not_carried(&source, &file, recovery, six, &context);
            }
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
/// to carry the part cut to the layout. None of the source's six values is what
/// the library writes there.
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

/// The number at byte 3 is a small one, so that byte 4 is zero. The first save
/// count is followed by -1, and in AC1015, which may have a place there, byte 41
/// begins a 1 of two bytes. A section with another byte there is not a second
/// header, whatever its first three bytes are.
#[test]
fn a_section_that_does_not_begin_as_a_second_header_is_not_carried() {
    for version in [AC1015, AC1021, AC1032] {
        let source = Dense::new(version);
        for at in [4].into_iter().chain(source.layout.second_sign().0) {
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

// ── A whole second header in a file whose header cannot be read ─────────────

use acadrust::io::dwg::checksum::apply_magic_sequence;
use acadrust::io::dwg::crc::crc32;
use acadrust::io::dwg::decompressor_ac18::decompress_ac18;
use acadrust::io::dwg::reed_solomon::reed_solomon_encode_compact;

/// Makes AcDb:Header, and nothing else, impossible to take out of the file.
fn break_main_header(file: &mut [u8], version: DxfVersion) {
    if version == AC1015 {
        let outside = i32::try_from(file.len() + 1).unwrap();
        let locators_end = 0x19 + 9 * long(file, 0x15) as usize;
        let record = (0x19..locators_end)
            .step_by(9)
            .find(|&at| file[at] == 0)
            .expect("Header locator");
        file[record + 1..record + 5].copy_from_slice(&outside.to_le_bytes());
        let checksum = crc16(CRC16_SEED, &file[..locators_end]);
        file[locators_end..locators_end + 2].copy_from_slice(&checksum.to_le_bytes());
    } else if version == AC1021 {
        edit_ac21_section_map(file, |sections| {
            let hash = 0x32B8_03D9; // AcDb:Header
            let header = sections.iter_mut().find(|section| section.fields[3] == hash).unwrap();
            header.pages[0][2] = 0x7fff_0000; // an id the page map does not have
        });
    } else {
        let info = Container::open(file).info;
        let header = DwgReader::<Cursor<&[u8]>>::find_section(&info, HEADER).unwrap();
        let (page, _) = info.page_records[&(header.pages[0].page_number as i32)];
        edit_ac18_page_header(file, page as usize, |header| header[8..12].fill(0)); // no data
    }
}

/// Reads a file of which the second header is told as lost, once among the
/// drawing's parts and once among the diagnostics. Gives the drawing and the
/// reason that both state.
fn read_told(file: &[u8], recovery: bool, context: &str) -> (CadDocument, &'static str) {
    let outcome = DwgReader::from_stream_with_options(Cursor::new(file), options(recovery))
        .read_with_stats()
        .expect("read DWG drawing");
    let id = DwgPartId::Name(AUX.into());
    let told: Vec<_> =
        outcome.document.dwg_unwritten_parts().iter().filter(|part| part.id == id).collect();
    let length = Container::open(file).aux_length();
    assert_eq!(
        told.iter().map(|part| (part.length, part.kind)).collect::<Vec<_>>(),
        [(length as u64, DwgUnwrittenKind::CannotBeGivenBack)],
        "{context}: told among the parts"
    );
    let reason = told[0].reason;
    let diagnostics = outcome.stats.diagnostics.iter().filter(|diagnostic| {
        diagnostic.code == "part-not-written-back" && diagnostic.section.as_deref() == Some(AUX)
    });
    let messages: Vec<_> = diagnostics.map(|diagnostic| &diagnostic.message).collect();
    assert_eq!(messages.len(), 1, "{context}: told among the diagnostics");
    let length = length.to_string();
    assert!(
        messages[0].split(|c: char| !c.is_ascii_digit()).any(|digits| digits == length),
        "{context}: the length in {messages:?}"
    );
    assert!(!reason.is_empty() && messages[0].contains(reason), "{context}: the reason in {messages:?}");
    (outcome.document, reason)
}

/// The file of the source with its second header in pages of this size, of
/// which it lists these alone. The part keeps its stated length.
fn ac18_listing(source: &Dense, page_size: usize, listed: &[usize]) -> Vec<u8> {
    let pages = listed.iter().zip(PAGE_IDS).map(|(&index, id)| {
        let chunk = source.aux.chunks(page_size).nth(index).expect("a page of the part");
        let payload = [&ac18_literal(chunk)[..], &[0x11, 0, 0]].concat();
        let logical = (page_size * index) as u64;
        let mut bytes = ac18_page(&payload, chunk.len());
        bytes[16..24].copy_from_slice(&logical.to_le_bytes());
        seal_ac18_page(&mut bytes);
        LaidPage {
            whole: bytes.len() as i64,
            bytes,
            id,
            stored: payload.len() as u64,
            unpacked: chunk.len() as u64,
            logical,
            checksum: 0,
            crc: 0,
        }
    });
    let laid = Laid {
        declared: source.aux.len() as u64,
        page_size: page_size as u64,
        encoding: 2,
        shift: 0,
        pages: pages.collect(),
    };
    lay_ac18(&source.precursor, &laid).0
}

/// The list of the part's pages has none for the bytes behind the last count,
/// or none for some in the middle. For other parts that says that those bytes
/// are zeros; of a second header it says that the file does not supply them. A
/// control lists every page.
#[test]
fn a_second_header_of_which_a_page_is_not_listed_is_told_or_refused() {
    for version in [AC1018, AC1024, AC1032] {
        let source = Dense::new(version);
        let prefix = source.layout.counts_end();
        let as_stored = |file: &[u8]| {
            DwgReader::from_stream(Cursor::new(file)).with_stored_form().read()
        };
        let control = ac18_listing(&source, prefix, &[0, 1]);
        for document in [read(&control), as_stored(&control).expect("read as stored")] {
            assert!(Headers::read(&write(&document), "control").aux == source.aux, "{version:?}");
        }
        for (what, page_size, listed, six) in [
            ("no page behind the last count", prefix, &[0][..], source.six()),
            ("no page in the middle", 50, &[0, 2], FRESH_SIX),
        ] {
            let file = ac18_listing(&source, page_size, listed);
            for recovery in [false, true] {
                assert_not_carried(&source, &file, recovery, six, what);
            }
            let error = as_stored(&file).err().map(|error| error.to_string());
            let error = error.unwrap_or_else(|| panic!("{version:?}, {what}: read as stored"));
            assert!(
                error.contains("cannot be read as it is stored") && error.contains(AUX),
                "{version:?}, {what}: {error}"
            );
            for recovery in [false, true] {
                read_told(&file, recovery, &format!("{version:?}, {what}, recovery={recovery}"));
            }
        }
    }
}

/// The file supplies the part whole each time. That it is no second header,
/// that it has another length than one, and that the main header beside it
/// cannot be read are three reasons.
#[test]
fn each_loss_of_a_whole_second_header_is_told_with_its_own_reason() {
    for version in [AC1015, AC1021, AC1024, AC1032] {
        let source = Dense::new(version);
        let with = |aux: &[u8]| {
            if version == AC1015 {
                ac1015_with_aux(&source.precursor, aux, aux.len())
            } else {
                repack(&source.precursor, aux, None)
            }
        };
        let mut other = source.aux.clone();
        other[4] ^= 0x10;
        let longer = [&source.aux[..], &[0; 6]].concat();
        let mut beside_no_header = source.file();
        break_main_header(&mut beside_no_header, version);
        for recovery in [false, true] {
            let reasons = [
                ("other content", &with(&other)),
                ("another length", &with(&longer)),
                ("no main header", &beside_no_header),
            ]
            .map(|(what, file)| {
                read_told(file, recovery, &format!("{version:?}, {what}, recovery={recovery}")).1
            });
            let [content, length, header] = reasons;
            assert!(
                content != length && length != header && header != content,
                "{version:?}, recovery={recovery}: {reasons:?}"
            );
        }
    }
}

#[test]
fn a_second_header_beside_an_unreadable_header_is_not_carried() {
    for version in [AC1015, AC1021, AC1024, AC1032] {
        let source = Dense::new(version);
        let mut file = source.file();
        break_main_header(&mut file, version);
        let mut container = Container::open(&file);
        assert!(container.section(AUX) == source.aux, "{version:?}: the second header is whole");
        let header = container.reader.get_section_buffer(HEADER, &container.info);
        assert!(header.is_err(), "{version:?}: the header cannot be taken out");

        let original = read(&source.precursor);
        for recovery in [false, true] {
            let context = format!("{version:?}, no header, recovery={recovery}");
            // The part is whole, and is told as lost all the same.
            let (document, _) = read_told(&file, recovery, &context);
            assert!(document.entities().eq(original.entities()), "{context}: entities");
            assert_eq!(
                Repeated::from(&document.header).dates,
                [(0, 0); 2],
                "{context}: the document has a header of the library's own"
            );
            assert_rebuilt(&write(&document), version, source.six(), &context);
        }
    }
}

// ── Dates that the document does not hold as the file stores them ───────────

/// A bit-coded number of 32 bits that needs all of them: two zero bits, then
/// its bytes.
fn push_bit_long(bits: &mut Vec<bool>, value: i32) {
    assert!(!(0..256).contains(&value), "a small number has a short form");
    bits.extend([false; 2]);
    push_bits(bits, &value.to_le_bytes());
}

fn push_bits(bits: &mut Vec<bool>, bytes: &[u8]) {
    bits.extend(bytes.iter().flat_map(|byte| (0..8).rev().map(move |bit| byte >> bit & 1 != 0)));
}

/// Where the data of AcDb:Header have this date, in bits from its first byte.
fn find_date(header: &[u8], (day, ms): (i32, i32)) -> usize {
    let (mut bits, mut date) = (Vec::new(), Vec::new());
    push_bits(&mut bits, header);
    push_bit_long(&mut date, day);
    push_bit_long(&mut date, ms);
    let mut found = (0..bits.len() - date.len()).filter(|&at| bits[at..].starts_with(&date));
    let at = found.next().unwrap_or_else(|| panic!("the header has no date ({day}, {ms})"));
    assert_eq!(found.next(), None, "the header has the date ({day}, {ms}) once");
    at
}

/// Puts another date in the place of one in the bytes of AcDb:Header, with the
/// checksum that covers it.
fn replace_date(header: &mut [u8], version: DxfVersion, old: (i32, i32), new: (i32, i32)) {
    let at = find_date(header, old);
    let mut date = Vec::new();
    push_bit_long(&mut date, new.0);
    push_bit_long(&mut date, new.1);
    // The checksum covers the size after the 16 bytes at the start, a word
    // that some formats have after it, and the data.
    let words = if version == AC1015 { 1 } else { 2 };
    let end = 16 + 4 * words + long(header, 16) as usize;
    let checksum = |header: &[u8]| crc16(CRC16_SEED, &header[16..end]).to_le_bytes();
    assert_eq!(header[end..end + 2], checksum(header), "the checksum of the header");
    for (at, bit) in (at..).zip(date) {
        let mask = 0x80 >> (at % 8);
        header[at / 8] = header[at / 8] & !mask | if bit { mask } else { 0 };
    }
    let checksum = checksum(header);
    header[end..end + 2].copy_from_slice(&checksum);
}

/// The file with another AcDb:Header of the same length.
fn with_main_header(file: &[u8], header: &[u8]) -> Vec<u8> {
    let mut input = Container::open(file);
    if input.version == AC1015 {
        let (start, size) = input.info.section_locators[HEADER];
        assert_eq!(size as usize, header.len());
        let mut file = file.to_vec();
        file[start as usize..][..header.len()].copy_from_slice(header);
        return file;
    }
    let mut output = Cursor::new(Vec::new());
    let maintenance = input.info.acad_maintenance_version;
    let mut writer = DwgFileHeaderWriterAC18::new(input.version, maintenance, &mut output).unwrap();
    writer.set_code_page(input.info.code_page);
    for section in &input.info.section_descriptors.clone() {
        let bytes = if section.name == HEADER {
            header.to_vec()
        } else if section.pages.is_empty() {
            vec![0; section.compressed_size as usize]
        } else {
            input.section(&section.name)
        };
        let (compressed, page_size) = (section.encoding == 2, section.decompressed_size as usize);
        writer.add_section(&mut output, &section.name, &bytes, compressed, page_size).unwrap();
    }
    writer.write_file(&mut output).unwrap();
    output.into_inner()
}

/// Gives the main header of a made source `stored` for one of its two dates,
/// and its second header `own`. The drawing is read and written with nothing
/// changed; `written` is what the written main header says for the date, and
/// `expected` what the second header must say.
fn rewritten_with_stored_date(
    version: DxfVersion,
    field: usize,
    [stored, own, written, expected]: [(i32, i32); 4],
) -> Option<String> {
    let context = format!("{version:?}, date {field} stored as {stored:?}");
    let bytes = |(day, ms): (i32, i32)| [day.to_le_bytes(), ms.to_le_bytes()].concat();
    let mut source = Dense::new(version);
    let place = source.layout.repeated()[field].clone();
    source.aux[place.clone()].copy_from_slice(&bytes(own));
    let file = source.file();
    let mut header = Container::open(&file).section(HEADER);
    replace_date(&mut header, version, source.main.dates[field], stored);
    let file = with_main_header(&file, &header);
    let mut container = Container::open(&file);
    find_date(&container.section(HEADER), stored);
    assert!(container.section(AUX) == source.aux, "{context}: the second header is unchanged");

    let document = read(&file);
    assert!(document.entities().eq(read(&source.precursor).entities()), "{context}: entities");
    let file = write(&document);
    let mut container = Container::open(&file);
    let header = container.section(HEADER);
    find_date(&header, written);
    find_date(&header, source.main.dates[1 - field]);
    source.aux[place].copy_from_slice(&bytes(expected));
    difference(&container.section(AUX), &source.aux, &context)
}

/// The document holds a date as one number, a day and its fraction. Not every
/// pair a file can store comes back from it: the library then writes another
/// into the main header than it read, with nothing changed. The second header
/// says what the written main header says. Both are taken from the bytes, since
/// a pair made from the document's number would not show the difference.
#[test]
fn a_date_that_the_main_header_does_not_keep_is_followed_by_the_second_header() {
    let mut differences = Vec::new();
    for (stored, written) in [
        // So far off, the number does not hold each millisecond.
        ((134_217_728, 1000), (134_217_728, 999)),
        // More milliseconds than a day has, and fewer than none.
        ((2_450_814, 90_000_000), (2_450_815, 3_600_000)),
        ((2_450_814, -1000), (2_450_813, 86_399_000)),
    ] {
        for version in [AC1015, AC1024, AC1032] {
            for field in [0, 1] {
                let dates = [stored, stored, written, written];
                differences.extend(rewritten_with_stored_date(version, field, dates));
            }
        }
    }
    assert_no_differences(&differences);
}

/// A control beside it, on the first of those days: this date is written as it
/// was read, so the second header keeps its bytes, though they say another.
#[test]
fn a_date_that_the_main_header_keeps_leaves_the_second_header_as_it_is() {
    const DAY: i32 = 134_217_728;
    const OWN: (i32, i32) = (2_450_012, 13_249_711);
    let mut differences = Vec::new();
    for version in [AC1015, AC1024, AC1032] {
        for field in [0, 1] {
            let dates = [(DAY, 999), OWN, (DAY, 999), OWN];
            differences.extend(rewritten_with_stored_date(version, field, dates));
        }
    }
    assert_no_differences(&differences);
}

// ── A sweep of damage to the page that holds the second header ──────────────

/// The ways a file stores the section.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Storage {
    /// At its locator, as it is.
    Linear,
    /// In pages with checksums that the reader compares.
    Ac18Stored,
    Ac18Packed,
    /// In pages whose checksums stand in the section map. The map states none
    /// here, so that nothing covers the bytes of a page.
    Ac21Stored,
    Ac21Packed,
}

/// What a damage is, decided before the file is read. Each case has one
/// outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Class {
    /// The page and the bytes of the section are as they were, and so is all
    /// that says where they lie: the section is carried.
    Sound,
    /// The same, but a number that the reader does not go by for this page says
    /// otherwise: a size or an offset beside the one that it goes by. No map
    /// fails its checksum and no page fails. The section is carried, and is
    /// what the source held.
    Unread,
    /// A limit, and no faithful carry: in AC1021 a number that contradicts the
    /// page makes the reader take other bytes than the section's, and nothing
    /// tells of it.
    Limit,
    /// A checksum, a number that the reader goes by or a failed page tells of
    /// it, or bytes are missing: the section is made anew.
    MustTell,
    /// The bytes are supplied and nothing covers them, but they are no second
    /// header, or not one of the layout's length: it is made anew.
    Unfit,
    /// Bytes of the section changed and nothing covers them: it is carried
    /// with them.
    Unseen,
}

#[derive(Clone, Debug)]
enum Outcome {
    Carried(Vec<u8>),
    Rebuilt(Six),
}

/// One page of the section, with what the file says of it.
#[derive(Clone)]
struct LaidPage {
    /// The page as it lies in the file, but for the mask of its header.
    bytes: Vec<u8>,
    id: u64,
    whole: i64,
    stored: u64,
    unpacked: u64,
    logical: u64,
    checksum: u64,
    crc: u64,
}

/// The section's entry in the section map, and its pages.
#[derive(Clone)]
struct Laid {
    declared: u64,
    page_size: u64,
    encoding: u64,
    /// Added to where the page map says that the first page begins.
    shift: i64,
    pages: Vec<LaidPage>,
}

const PAGE_IDS: [u64; 2] = [0x7100, 0x7101];
const MISSING_ID: u64 = 0x7fff;

fn ac18_page(payload: &[u8], unpacked: usize) -> Vec<u8> {
    let mut header = [0; 32];
    header[..4].copy_from_slice(&0x4163_043b_u32.to_le_bytes());
    header[8..12].copy_from_slice(&(payload.len() as i32).to_le_bytes());
    header[12..16].copy_from_slice(&(unpacked as i32).to_le_bytes());
    let mut page = [&header, payload].concat();
    seal_ac18_page(&mut page);
    page
}

/// Puts the two checksums of a page right.
fn seal_ac18_page(page: &mut [u8]) {
    let (header, payload) = page.split_at_mut(32);
    let data = adler32_checksum(0, payload);
    header[24..28].fill(0);
    header[28..32].copy_from_slice(&data.to_le_bytes());
    let checksum = adler32_checksum(data, header);
    header[24..28].copy_from_slice(&checksum.to_le_bytes());
}

/// A literal run of compressed data, without what ends it.
fn ac18_literal(data: &[u8]) -> Vec<u8> {
    if data.len() <= 18 {
        [&[(data.len() - 3) as u8], data].concat()
    } else {
        [&[0, (data.len() - 18) as u8], data].concat()
    }
}

fn ac18_system_page(kind: u32, data: &[u8]) -> Vec<u8> {
    let mut header = [0; 20];
    header[..4].copy_from_slice(&kind.to_le_bytes());
    header[4..8].copy_from_slice(&(data.len() as i32).to_le_bytes());
    header[8..12].copy_from_slice(&(data.len() as i32).to_le_bytes());
    header[12..16].copy_from_slice(&1_i32.to_le_bytes()); // not compressed
    let checksum = adler32_checksum(adler32_checksum(0, &header), data);
    header[16..20].copy_from_slice(&checksum.to_le_bytes());
    [&header, data].concat()
}

fn read_ac18_system_page(file: &[u8], at: usize) -> Vec<u8> {
    let data = &file[at + 20..at + 20 + long(file, at + 8) as usize];
    if long(file, at + 12) == 2 {
        decompress_ac18(data, long(file, at + 4) as usize)
    } else {
        data.to_vec()
    }
}

/// Puts the pages at the end of a file, after a section map and before a page
/// map that name them. Nothing that was in the file moves. Gives the file and
/// where the first page lies.
fn lay_ac18(base: &[u8], laid: &Laid) -> (Vec<u8>, usize) {
    const SECTION_MAP_ID: i32 = 0x7000;
    let mut file = base.to_vec();
    let mut inner: [u8; 0x6c] = file[0x80..0xec].try_into().unwrap();
    apply_magic_sequence(&mut inner);
    let page_map_at = 0x100 + long(&inner, 0x54) as usize;
    let mut page_map = read_ac18_system_page(&file, page_map_at);
    let info = Container::open(base).info;
    let (section_map_at, _) = info.page_records[&long(&inner, 0x5c)];
    let old_map = read_ac18_system_page(&file, section_map_at as usize);

    let mut section_map = old_map[..20].to_vec();
    let mut at = 20;
    for _ in 0..long(&old_map, 0) {
        let end = at + 96 + 16 * long(&old_map, at + 8) as usize;
        let mut entry = old_map[at..end].to_vec();
        if entry[32..].starts_with(AUX.as_bytes()) {
            entry.truncate(96);
            entry[..8].copy_from_slice(&laid.declared.to_le_bytes());
            entry[8..12].copy_from_slice(&(laid.pages.len() as i32).to_le_bytes());
            entry[12..16].copy_from_slice(&(laid.page_size as i32).to_le_bytes());
            entry[20..24].copy_from_slice(&(laid.encoding as i32).to_le_bytes());
            for page in &laid.pages {
                entry.extend_from_slice(&(page.id as i32).to_le_bytes());
                entry.extend_from_slice(&(page.stored as i32).to_le_bytes());
                entry.extend_from_slice(&page.logical.to_le_bytes());
            }
        }
        section_map.extend(entry);
        at = end;
    }

    let mapped: i64 = page_map.chunks_exact(8).map(|row| i64::from(long(row, 4).max(0))).sum();
    let mut add_record = |id: i32, size: i64| {
        page_map.extend_from_slice(&id.to_le_bytes());
        page_map.extend_from_slice(&(size as i32).to_le_bytes());
    };
    let section_map = ac18_system_page(0x4163_003b, &section_map);
    add_record(-1, file.len() as i64 - 0x100 - mapped);
    add_record(SECTION_MAP_ID, section_map.len() as i64);
    add_record(-1, 32 + laid.shift);
    file.extend(section_map);
    file.extend_from_slice(&[0xa5; 32]);
    let first = file.len();
    for (page, id) in laid.pages.iter().zip(PAGE_IDS) {
        let at = file.len();
        add_record(id as i32, page.whole);
        file.extend_from_slice(&page.bytes);
        apply_mask(&mut file[at..at + 32], at as u64);
    }

    let page_map_at = file.len() as u64 - 0x100;
    file.extend(ac18_system_page(0x4163_0e3b, &page_map));
    inner[0x54..0x5c].copy_from_slice(&page_map_at.to_le_bytes());
    inner[0x5c..0x60].copy_from_slice(&SECTION_MAP_ID.to_le_bytes());
    inner[0x68..].fill(0);
    let checksum = crc32(&inner);
    inner[0x68..].copy_from_slice(&checksum.to_le_bytes());
    apply_magic_sequence(&mut inner);
    file[0x80..0xec].copy_from_slice(&inner);
    (file, first)
}

/// As `lay_ac18`; the two maps are changed in their places.
fn lay_ac21(base: &[u8], laid: &Laid) -> (Vec<u8>, usize) {
    let mut file = base.to_vec();
    file.extend_from_slice(&[0xa5; 32]);
    let first = file.len();
    let mut records = Vec::new();
    for (page, id) in laid.pages.iter().zip(PAGE_IDS) {
        records.push((page.whole, id as i64));
        file.extend_from_slice(&page.bytes);
    }

    let info = Container::open(base).info;
    let mut metadata = info.ac21_metadata.expect("AC1021 metadata");
    let (_, room) = info.page_records[&(metadata.pages_map_id as i32)];
    let map_at = AC21_DATA_START + metadata.pages_map_offset as usize;
    let mapped = info.page_records.values().map(|&(offset, size)| offset + size).max().unwrap();
    let packed_len = metadata.pages_map_size_compressed as usize;
    let factor = (packed_len.next_multiple_of(8) * metadata.pages_map_correction_factor as usize)
        .div_ceil(239);
    let mut packed = vec![0; factor * 239];
    reed_solomon_decode(&file[map_at..], &mut packed, factor, 239);
    let mut map = vec![0; metadata.pages_map_size_uncompressed as usize];
    if packed_len == map.len() {
        map.copy_from_slice(&packed[..packed_len]);
    } else {
        decompress_ac21(&packed, 0, packed_len as u32, &mut map);
    }
    while map.ends_with(&[0; 16]) {
        map.truncate(map.len() - 16);
    }
    let gap = (first - AC21_DATA_START) as i64 + laid.shift - mapped;
    for (size, id) in [(gap, -0x7200)].into_iter().chain(records) {
        map.extend_from_slice(&size.to_le_bytes());
        map.extend_from_slice(&id.to_le_bytes());
    }
    let packed = compress_ac21(&map);
    let factor = packed.len().next_multiple_of(8).div_ceil(239);
    assert!(packed.len() < map.len(), "the changed page map is stored compressed");
    assert!(factor * 255 <= room as usize, "the changed page map fits its page");
    let page = &mut file[map_at..map_at + factor * 255];
    reed_solomon_encode(&packed, page, factor, 239, RS_SYSTEM_PRIM_POLY);
    let seed = metadata.crc_seed;
    metadata.pages_map_correction_factor = 1;
    metadata.pages_map_size_compressed = packed.len() as u64;
    metadata.pages_map_size_uncompressed = map.len() as u64;
    metadata.pages_map_crc_compressed =
        dwg_ac21_mirrored_crc64(seed, packed.len() as u32, &packed);
    metadata.pages_map_crc_uncompressed = dwg_ac21_mirrored_crc64(seed, map.len() as u32, &map);
    let metadata = metadata.to_bytes();
    let mut file_header = [0; 3 * 239];
    reed_solomon_decode(&file[0x80..], &mut file_header, 3, 239);
    file_header[24..28].copy_from_slice(&(-(metadata.len() as i32)).to_le_bytes());
    file_header[32..32 + metadata.len()].copy_from_slice(&metadata);
    let page = &mut file[0x80..0x80 + 3 * 255];
    reed_solomon_encode(&file_header, page, 3, 239, RS_SYSTEM_PRIM_POLY);

    // This puts the checksums of the file header right too.
    edit_ac21_section_map(&mut file, |sections| {
        let aux = sections.iter_mut().find(|section| section.is_aux()).unwrap();
        aux.fields[0] = laid.declared;
        aux.fields[1] = laid.page_size;
        aux.fields[6] = laid.encoding;
        aux.pages = laid
            .pages
            .iter()
            .map(|page| {
                let LaidPage { id, stored, unpacked, logical, checksum, crc, .. } = *page;
                [logical, laid.page_size, id, unpacked, stored, checksum, crc]
            })
            .collect();
    });
    (file, first)
}

/// What packed data of an AC1021 page supply, by the format: literal runs, whose
/// bytes are stored in another order, and copies of what came before. It ends
/// where an instruction is cut short or refers to before the first byte.
fn ac21_unpacked(packed: &[u8]) -> Vec<u8> {
    let mut given: Vec<u8> = Vec::new();
    let mut rest = packed.iter().copied();
    let mut next = || rest.next().map(usize::from);
    let mut unpack = || -> Option<()> {
        let mut op = next()?;
        let mut literal = 0;
        if op >> 4 == 2 {
            next()?;
            next()?;
            literal = next()? & 7;
        }
        loop {
            if literal == 0 {
                literal = op + 8;
                if op == 15 {
                    let more = next()?;
                    assert_ne!(more, 255, "no run here is so long");
                    literal += more;
                }
            }
            let run = (0..literal).map(|_| next().map(|byte| byte as u8)).collect::<Option<Vec<_>>>()?;
            for chunk in run.chunks(32) {
                let mut places: [u8; 32] =
                    std::array::from_fn(|index| (24 - index / 8 * 8 + index % 8) as u8);
                if chunk.len() < 32 {
                    let indices: [u8; 32] = std::array::from_fn(|index| index as u8);
                    decompress_copy_n_reordered(&indices, 0, &mut places, 0, chunk.len());
                }
                given.extend(places[..chunk.len()].iter().map(|&place| chunk[usize::from(place)]));
            }
            op = next()?;
            loop {
                let (first, mut last) = (next()?, 0);
                if op >> 4 < 3 {
                    last = next()?;
                }
                let (back, count) = match op >> 4 {
                    0 => (((last & 0x78) << 5) + 1 + first, op + 19 + ((last >> 3) & 16)),
                    1 => (((last & 0xf8) << 5) + 1 + first, (op & 15) + 3),
                    2 if op & 8 == 0 => {
                        let back = first | last << 8;
                        last = next()?;
                        (back, (op & 7) + (last & 0xf8))
                    }
                    2 => {
                        let (back, middle) = ((first | last << 8) + 1, next()?);
                        last = next()?;
                        (back, (op & 7) + (middle << 3) + ((last & 0xf8) << 8) + 0x100)
                    }
                    count => {
                        last = first;
                        (((first & 0xf8) << 1) + (op & 15) + 1, count)
                    }
                };
                if back == 0 || back > given.len() {
                    return None;
                }
                for _ in 0..count {
                    given.push(given[given.len() - back]);
                }
                literal = last & 7;
                if literal != 0 {
                    break;
                }
                op = next()?;
                match op >> 4 {
                    0 => break,
                    15 => op &= 15,
                    _ => {}
                }
            }
        }
    };
    unpack();
    given
}

/// How a damaged file comes from the sound one.
enum Damage {
    Bit(usize),
    File(Vec<u8>),
}

struct Case {
    name: String,
    class: Class,
    damage: Damage,
    /// Without recovery and with it.
    outcomes: [Outcome; 2],
}

struct Sweep {
    storage: Storage,
    source: Dense,
    original: CadDocument,
    /// The part the library makes for the drawing.
    own: Vec<u8>,
    sound: Vec<u8>,
    laid: Laid,
    cases: Vec<Case>,
}

impl Sweep {
    fn new(version: DxfVersion, storage: Storage) -> Self {
        let source = Dense::new(version);
        assert_rebuilt(&source.precursor, version, FRESH_SIX, "unchanged drawing");
        let own = Container::open(&source.precursor).section(AUX);
        let original = read(&source.precursor);
        let laid = Laid {
            declared: source.aux.len() as u64,
            page_size: 0x800,
            encoding: match storage {
                Storage::Linear | Storage::Ac18Stored | Storage::Ac21Stored => 1,
                Storage::Ac18Packed => 2,
                Storage::Ac21Packed => 4,
            },
            shift: 0,
            pages: Vec::new(),
        };
        let mut sweep =
            Self { storage, source, original, own, sound: Vec::new(), laid, cases: Vec::new() };
        if storage == Storage::Linear {
            sweep.sound = sweep.source.file();
        } else {
            sweep.laid.pages.push(sweep.page(&sweep.source.aux, PAGE_IDS[0]));
            sweep.sound = sweep.lay(&sweep.laid).0;
        }
        let headers = Headers::read(&sweep.sound, "sound page");
        assert!(headers.aux == sweep.source.aux, "{version:?} {storage:?}: the page gives the part");
        assert_eq!(headers.main, sweep.source.main);
        let sound = Damage::File(sweep.sound.clone());
        let part = sweep.source.aux.clone();
        sweep.add("sound", Class::Sound, sound, Outcome::Carried(part));
        if storage == Storage::Ac21Packed {
            let given = ac21_unpacked(&sweep.payload(&sweep.source.aux));
            assert!(given == sweep.source.aux, "the test's own unpacking gives the part");
        }
        sweep.flip_bits();
        if storage == Storage::Linear {
            sweep.change_locator();
        } else {
            sweep.change_numbers();
            sweep.lay_pages_over_each_other();
            if version == AC1021 {
                sweep.reach_the_limits();
            }
        }
        sweep
    }

    fn payload(&self, part: &[u8]) -> Vec<u8> {
        match self.storage {
            Storage::Ac18Packed => [&ac18_literal(part)[..], &[0x11, 0, 0]].concat(),
            Storage::Ac21Packed => ac21_literal(part),
            _ => part.to_vec(),
        }
    }

    fn page_of(&self, payload: &[u8], unpacked: usize, id: u64) -> LaidPage {
        let bytes = match self.storage {
            Storage::Linear => panic!("no pages"),
            Storage::Ac18Stored | Storage::Ac18Packed => ac18_page(payload, unpacked),
            Storage::Ac21Stored => reed_solomon_encode_compact(payload, 251),
            Storage::Ac21Packed => {
                let mut page = vec![0; 255];
                reed_solomon_encode(payload, &mut page, 1, 251, RS_DATA_PRIM_POLY);
                page
            }
        };
        LaidPage {
            whole: bytes.len() as i64,
            bytes,
            id,
            stored: payload.len() as u64,
            unpacked: unpacked as u64,
            logical: 0,
            checksum: 0,
            crc: 0,
        }
    }

    fn page(&self, part: &[u8], id: u64) -> LaidPage {
        self.page_of(&self.payload(part), part.len(), id)
    }

    fn lay(&self, laid: &Laid) -> (Vec<u8>, usize) {
        if self.source.version == AC1021 {
            lay_ac21(&self.source.precursor, laid)
        } else {
            lay_ac18(&self.source.precursor, laid)
        }
    }

    fn add(&mut self, name: impl Into<String>, class: Class, damage: Damage, outcome: Outcome) {
        let outcomes = [outcome.clone(), outcome];
        self.cases.push(Case { name: name.into(), class, damage, outcomes });
    }

    /// The outcome where nothing tells of what the part became.
    fn uncovered(&self, part: &[u8]) -> (Class, Outcome) {
        let layout = self.source.layout;
        if layout.tells(part) {
            let mut part = part.to_vec();
            if layout.has_place {
                // The drawing has no record whose place it could be.
                part[layout.minus_one()].fill(0xff);
            }
            (Class::Unseen, Outcome::Carried(part))
        } else {
            (Class::Unfit, Outcome::Rebuilt(FRESH_SIX))
        }
    }

    /// The outcome where the page has other packed data than was written, by
    /// what the format makes of them.
    fn unpacked(&self, packed: &[u8]) -> (Class, Outcome) {
        let layout = self.source.layout;
        let mut part = ac21_unpacked(packed);
        if part.len() < layout.counts_end() {
            (Class::MustTell, Outcome::Rebuilt(FRESH_SIX))
        } else if part.len() < layout.len() && layout.tells(&part) {
            (Class::MustTell, Outcome::Rebuilt(layout.read_six(&part)))
        } else {
            part.truncate(layout.len());
            self.uncovered(&part)
        }
    }

    /// The outcome where the file supplies the first bytes of the part only.
    fn cut(&self, supplied: usize) -> Outcome {
        let layout = self.source.layout;
        Outcome::Rebuilt(if supplied >= layout.counts_end() { self.source.six() } else { FRESH_SIX })
    }

    /// Every bit of the page, or of the part where it has no page.
    fn flip_bits(&mut self) {
        let part = self.source.aux.clone();
        let (at, len) = if self.storage == Storage::Linear {
            let info = Container::open(&self.sound).info;
            (info.section_locators[AUX].0 as usize, part.len())
        } else {
            (self.lay(&self.laid).1, self.laid.pages[0].bytes.len())
        };
        // Which byte of the part each byte of the packed literal is.
        let places = if self.storage == Storage::Ac21Packed {
            ac21_literal(&(0..part.len() as u8).collect::<Vec<_>>())
        } else {
            Vec::new()
        };
        for byte in 0..len {
            let place = match self.storage {
                Storage::Linear => Some(byte),
                Storage::Ac21Stored => (byte < part.len()).then_some(byte),
                Storage::Ac21Packed => places.get(byte).map(|&place| usize::from(place)),
                Storage::Ac18Stored | Storage::Ac18Packed => None,
            };
            for bit in 0..8 {
                let (class, outcome) = match (self.storage, place) {
                    (Storage::Ac18Stored | Storage::Ac18Packed, _) => {
                        (Class::MustTell, Outcome::Rebuilt(FRESH_SIX))
                    }
                    // The first byte says that a length follows, the second is
                    // the length: the rest of the page is taken otherwise.
                    (Storage::Ac21Packed, _) if byte < 2 => {
                        let mut packed = self.payload(&part);
                        packed[byte] ^= 1 << bit;
                        self.unpacked(&packed)
                    }
                    (_, Some(place)) => {
                        let mut part = part.clone();
                        part[place] ^= 1 << bit;
                        self.uncovered(&part)
                    }
                    // Error correction and padding, which hold no data.
                    (_, None) => (Class::Sound, Outcome::Carried(part.clone())),
                };
                let name = format!("bit {bit} of byte {byte}");
                self.add(name, class, Damage::Bit(8 * (at + byte) + bit), outcome);
            }
        }
    }

    fn change_locator(&mut self) {
        let whole = self.source.aux.len() as i32;
        let (start, _) = Container::open(&self.sound).info.section_locators[AUX];
        let start = start as i32;
        let outside = self.sound.len() as i32 + 1;
        let fresh = Outcome::Rebuilt(FRESH_SIX);
        let six = Outcome::Rebuilt(self.source.six());
        for (name, start, size, class, outcome) in [
            ("start one lower", start - 1, whole, Class::Unfit, &fresh),
            ("start one higher", start + 1, whole, Class::Unfit, &fresh),
            ("start zero", 0, whole, Class::Unfit, &fresh),
            ("start beyond the file", outside, whole, Class::MustTell, &fresh),
            ("length one lower", start, whole - 1, Class::Unfit, &six),
            ("length one higher", start, whole + 1, Class::Unfit, &six),
            ("length through the last count", start, 107, Class::Unfit, &six),
            ("length one short of that", start, 106, Class::Unfit, &fresh),
            ("length zero", start, 0, Class::MustTell, &fresh),
            ("length below zero", start, -1, Class::MustTell, &fresh),
            ("length beyond the file", start, 1 << 30, Class::MustTell, &six),
        ] {
            let mut file = self.sound.clone();
            let locators_end = 0x19 + 9 * long(&file, 0x15) as usize;
            let record = (0x19..locators_end).step_by(9).find(|&at| file[at] == 5).unwrap();
            file[record + 1..record + 5].copy_from_slice(&start.to_le_bytes());
            file[record + 5..record + 9].copy_from_slice(&size.to_le_bytes());
            let checksum = crc16(CRC16_SEED, &file[..locators_end]);
            file[locators_end..locators_end + 2].copy_from_slice(&checksum.to_le_bytes());
            self.add(name, class, Damage::File(file), outcome.clone());
        }
        // The file ends with the part: all of it is there, and no more, while
        // the locator says that there is more.
        for declared in [whole as usize + 1, 1 << 30] {
            let file = ac1015_with_aux(&self.sound, &self.source.aux, declared);
            let name = format!("length {declared} in a file that ends with the part");
            self.add(name, Class::MustTell, Damage::File(file), six.clone());
        }
    }

    /// Each number that the maps state of the section and of its page, and
    /// two pages with right checksums that do not hold what they say.
    fn change_numbers(&mut self) {
        use Class::{MustTell, Sound, Unfit, Unread};
        const FAR: u64 = 1 << 30;

        let layout = self.source.layout;
        let (whole, prefix) = (layout.len(), layout.counts_end());
        let ac18 = matches!(self.storage, Storage::Ac18Stored | Storage::Ac18Packed);
        let packed = matches!(self.storage, Storage::Ac18Packed | Storage::Ac21Packed);
        let other_page = {
            let info = Container::open(&self.source.precursor).info;
            let header = DwgReader::<Cursor<&[u8]>>::find_section(&info, HEADER).unwrap();
            header.pages[0].page_number as u64
        };
        let sound = self.laid.clone();
        let stored = sound.pages[0].stored;
        let fresh = Outcome::Rebuilt(FRESH_SIX);
        let six = Outcome::Rebuilt(self.source.six());
        let carried = Outcome::Carried(self.source.aux.clone());

        let mut changes: Vec<(String, Class, Outcome, Laid)> = Vec::new();
        let mut change = |name: String, class, outcome: &Outcome, edit: &dyn Fn(&mut Laid)| {
            let mut laid = sound.clone();
            edit(&mut laid);
            changes.push((name, class, outcome.clone(), laid));
        };

        for (value, class, outcome) in [
            (prefix as u64 - 1, Unfit, &fresh),
            (prefix as u64, Unfit, &six),
            (whole as u64 - 1, Unfit, &six),
            (whole as u64 + 1, Unfit, &six),
            (0, MustTell, &fresh),
            (FAR + 1, MustTell, &fresh),
            (u64::MAX, MustTell, &fresh),
        ] {
            change(format!("section length {value}"), class, outcome, &|laid| laid.declared = value);
        }
        for id in [0, MISSING_ID, other_page] {
            // The page of another section is no second header.
            change(format!("page number {id}"), MustTell, &fresh, &|laid| laid.pages[0].id = id);
        }
        for value in [1, FAR] {
            // The AC18 container's page says itself where it begins.
            let (class, outcome) = if ac18 { (Unread, &carried) } else { (MustTell, &fresh) };
            change(format!("page offset in the section {value}"), class, outcome, &|laid| {
                laid.pages[0].logical = value;
            });
        }
        // The other way of storing.
        match self.storage {
            Storage::Ac18Stored => {
                change("stored read as packed".into(), MustTell, &fresh, &|laid| laid.encoding = 2);
            }
            Storage::Ac18Packed => {
                change("packed read as stored".into(), MustTell, &fresh, &|laid| laid.encoding = 1);
            }
            Storage::Ac21Packed => {
                change("packed read as stored".into(), MustTell, &fresh, &|laid| laid.encoding = 1);
            }
            // A page whose two sizes are equal is read alike both ways.
            Storage::Ac21Stored => {
                change("stored read as packed".into(), Unread, &carried, &|laid| laid.encoding = 4);
            }
            Storage::Linear => panic!("no pages"),
        }

        if ac18 {
            // A packed page is unpacked no further than this size; a stored
            // one says itself how long it is.
            let (class, outcome) = if packed { (MustTell, &six) } else { (Unread, &carried) };
            for (value, class, outcome) in [
                (whole as u64 - 1, class, outcome),
                (prefix as u64, class, outcome),
                (0, MustTell, &fresh),
                (FAR, MustTell, &fresh),
            ] {
                change(format!("page size {value}"), class, outcome, &|laid| {
                    laid.page_size = value;
                });
            }
            // The page's own header has this length too. A shorter one here
            // takes the last byte of a page stored as it is, and of a packed
            // one the end mark alone. 0 states no length.
            let shorter = if packed { (Unread, &carried) } else { (MustTell, &six) };
            for (value, (class, outcome)) in [
                (0, (Unread, &carried)),
                (stored - 1, shorter),
                (stored + 1, (Unread, &carried)),
                (FAR, (Unread, &carried)),
            ] {
                change(format!("stored length {value}"), class, outcome, &|laid| {
                    laid.pages[0].stored = value;
                });
            }
        } else {
            for (value, outcome) in [
                (0, &fresh),
                (prefix as u64 - 1, &fresh),
                (prefix as u64, &six),
                (whole as u64 - 1, &six),
                (whole as u64 + 1, &six),
                (FAR, &fresh),
            ] {
                change(format!("unpacked length {value}"), MustTell, outcome, &|laid| {
                    laid.pages[0].unpacked = value;
                });
            }
            for (value, class, outcome) in if packed {
                [
                    (0, MustTell, &fresh),
                    (stored - 1, MustTell, &fresh),
                    // The run is whole and ends the section; a byte of the
                    // page's padding after it changes nothing.
                    (stored + 1, Unread, &carried),
                    (FAR, MustTell, &fresh),
                ]
            } else {
                [
                    (prefix as u64 - 1, MustTell, &fresh),
                    (whole as u64 - 1, MustTell, &six),
                    (whole as u64 + 1, Unread, &carried),
                    (FAR, MustTell, &fresh),
                ]
            } {
                change(format!("stored length {value}"), class, outcome, &|laid| {
                    laid.pages[0].stored = value;
                });
            }
            // Where the map states one of these two it has to be right.
            change("checksum".into(), MustTell, &fresh, &|laid| laid.pages[0].checksum = 1);
            change("CRC".into(), MustTell, &fresh, &|laid| laid.pages[0].crc = 1);
        }

        // How long the page is with its header, and how much of the part that
        // leaves. A packed literal follows its two bytes of instruction; in
        // AC1021 a run that is not whole gives nothing.
        let head = if ac18 { 32 } else { 0 } + if packed { 2 } else { 0 };
        for supplied in [whole, whole - 1, prefix, prefix - 1] {
            let (class, outcome) = if supplied == whole {
                (Sound, carried.clone())
            } else if self.storage == Storage::Ac21Packed {
                (MustTell, fresh.clone())
            } else {
                (MustTell, self.cut(supplied))
            };
            change(format!("page of {} bytes", head + supplied), class, &outcome, &|laid| {
                laid.pages[0].whole = (head + supplied) as i64;
            });
        }
        change("page of 0 bytes".into(), MustTell, &fresh, &|laid| laid.pages[0].whole = 0);
        change("page of far more bytes".into(), Sound, &carried, &|laid| {
            laid.pages[0].whole = FAR as i64;
        });
        for shift in [-1_i64, 1, 1 << 24] {
            let (class, outcome) = match self.storage {
                // Another byte becomes the first instruction.
                Storage::Ac21Packed if shift.abs() == 1 => {
                    let page = &sound.pages[0].bytes;
                    let before = 0xa5; // what lies in the file before the page
                    let bytes = [&[before], &page[..]].concat();
                    self.unpacked(&bytes[(1 + shift) as usize..][..stored as usize])
                }
                Storage::Ac21Stored if shift.abs() == 1 => (Unfit, fresh.clone()),
                _ => (MustTell, fresh.clone()),
            };
            change(format!("start moved by {shift}"), class, &outcome, &|laid| laid.shift = shift);
        }

        // Pages with right checksums. The first says that it begins one byte
        // on; the others end in a reference to before the page's first byte.
        if ac18 {
            change("page begins one byte on".into(), MustTell, &fresh, &|laid| {
                laid.pages[0].bytes[16] = 1;
                seal_ac18_page(&mut laid.pages[0].bytes);
            });
        }
        if packed {
            for (literal, outcome) in [(prefix, &six), (prefix - 20, &fresh)] {
                let data = &self.source.aux[..literal];
                let payload = if ac18 {
                    [&ac18_literal(data)[..], &[0x3f, 0xfc, 0xff, 0x11, 0, 0]].concat()
                } else {
                    [&ac21_literal(data)[..], &[0x0f, 0xff, 0x78]].concat()
                };
                let page = self.page_of(&payload, whole, PAGE_IDS[0]);
                change(format!("{literal} bytes and a reference to nowhere"), MustTell, outcome, &|laid| {
                    laid.pages[0] = page.clone();
                });
            }
        }

        // More than one page: the last count ends the first, and the second
        // holds what follows it.
        let mut in_two = self.laid.clone();
        let (head, tail) = self.source.aux.split_at(prefix);
        // A page of AC1021 that would not shrink is stored without packing.
        let tail_payload = if ac18 { self.payload(tail) } else { tail.to_vec() };
        in_two.pages = vec![
            self.page(head, PAGE_IDS[0]),
            self.page_of(&tail_payload, tail.len(), PAGE_IDS[1]),
        ];
        in_two.pages[1].logical = prefix as u64;
        if ac18 {
            in_two.pages[1].bytes[16..24].copy_from_slice(&(prefix as u64).to_le_bytes());
            seal_ac18_page(&mut in_two.pages[1].bytes);
        }
        changes.push(("two pages".into(), Sound, carried.clone(), in_two.clone()));
        let mut missing = in_two.clone();
        missing.pages[1].id = MISSING_ID;
        changes.push(("no page after the last count".into(), MustTell, six.clone(), missing));
        if ac18 {
            in_two.pages[1].bytes[24] ^= 1;
            changes.push(("wrong checksum after the last count".into(), MustTell, six, in_two));
        } else {
            let mut wrong = in_two.clone();
            wrong.pages[1].crc = 1;
            changes.push(("wrong CRC after the last count".into(), MustTell, six.clone(), wrong));
            in_two.pages[1].whole = tail.len() as i64 - 1;
            changes.push(("a byte missing after the last count".into(), MustTell, six, in_two));
        }

        for (name, class, outcome, laid) in changes {
            let file = self.lay(&laid).0;
            self.add(name, class, Damage::File(file), outcome);
        }
    }

    /// The two contradictions of AC1021 by which the reader takes bytes that
    /// are not the section's. The map states no checksum of the page, so the
    /// page counts as supplied. Such a file needs a page that holds more than
    /// the section, and bytes that look like a second header where they are not
    /// in their places; both are made so here, and each page is read as it was
    /// too.
    fn reach_the_limits(&mut self) {
        let whole = self.source.aux.len();
        let mut laid = self.laid.clone();
        if self.storage == Storage::Ac21Packed {
            // One literal of 263 bytes, whose length is in the first byte
            // alone, and three copies from 32 bytes back make 400 bytes.
            const UNPACKED: usize = 400;
            let mut data = self.source.aux.clone();
            // The literal stores these where a second header has its number
            // and its -1.
            data[26..28].copy_from_slice(&[27, 0]);
            data[18..22].fill(0xff);
            let part = data.clone();
            data.extend((whole..263).map(|at| (at * 7 % 251) as u8));
            let copies = [[0x0f, 0x1f, 0x80], [0xff, 0x1f, 0x80], [0xf2, 0x1f, 0x80]].concat();
            let payload = [&SIGNATURE[..1], &ac21_literal(&data)[2..], &copies].concat();
            let given = ac21_unpacked(&payload);
            assert_eq!((given.len(), &given[..263]), (UNPACKED, &data[..]));
            assert!(payload.len() < UNPACKED && self.source.layout.tells(&payload));

            let page = &mut laid.pages[0];
            page.bytes = vec![0; 2 * 255];
            reed_solomon_encode(&payload, &mut page.bytes, 2, 251, RS_DATA_PRIM_POLY);
            page.whole = page.bytes.len() as i64;
            page.stored = payload.len() as u64;
            page.unpacked = UNPACKED as u64;
            let file = Damage::File(self.lay(&laid).0);
            self.add("a packed page of 400 bytes", Class::Sound, file, Outcome::Carried(part));
            // Now the packed bytes are taken as they stand.
            laid.pages[0].stored = UNPACKED as u64;
            let file = Damage::File(self.lay(&laid).0);
            let taken = Outcome::Carried(payload[..whole].to_vec());
            self.add("stored length raised to the unpacked", Class::Limit, file, taken);
        } else {
            // Interleaved, 600 bytes are three blocks, and the first bytes of
            // the section are each third byte of the page.
            const STORED: usize = 600;
            let part = self.source.aux.clone();
            let mut data = part.clone();
            data.extend((whole..STORED).map(|at| (at * 7 % 251) as u8));
            laid.pages = vec![self.page(&data, PAGE_IDS[0])];
            let file = Damage::File(self.lay(&laid).0);
            self.add("a stored page of 600 bytes", Class::Sound, file, Outcome::Carried(part));

            // In their places these bytes are no second header, by byte 4.
            // Each third of them is one.
            data[4] = 1;
            data[9] = 27;
            data[12] = 0;
            for at in [33, 36, 39, 42] {
                data[at] = 0xff;
            }
            let taken: Vec<u8> = data.iter().copied().step_by(3).take(whole).collect();
            assert!(self.source.layout.tells(&taken) && !self.source.layout.tells(&data));
            laid.pages = vec![self.page(&data, PAGE_IDS[0])];
            let file = Damage::File(self.lay(&laid).0);
            let fresh = Outcome::Rebuilt(FRESH_SIX);
            self.add("a stored page of 600 other bytes", Class::Unfit, file, fresh);
            // Three blocks take more bytes than the page has: it is not whole,
            // and only the six values are taken.
            laid.encoding = 4;
            let file = Damage::File(self.lay(&laid).0);
            let six = Outcome::Rebuilt(self.source.layout.read_six(&taken));
            self.add("a stored page marked as interleaved", Class::Limit, file, six);
            // In a page with room for them the section is carried so.
            laid.pages[0].bytes.resize(3 * 255, 0xa5);
            laid.pages[0].whole = 3 * 255;
            let file = Damage::File(self.lay(&laid).0);
            let name = "a stored page with room, marked as interleaved";
            self.add(name, Class::Limit, file, Outcome::Carried(taken));
        }
    }

    /// Two pages for the same bytes of the section, with other values in each.
    fn lay_pages_over_each_other(&mut self) {
        let ac18 = self.source.version != AC1021;
        let mut second = self.source.aux.clone();
        for at in Dense::telling(self.source.layout) {
            second[at] ^= 0x80;
        }
        let second_six = self.source.layout.read_six(&second);
        let sound = self.page(&self.source.aux, PAGE_IDS[0]);
        let other = self.page(&second, PAGE_IDS[1]);
        let mut wrong_checksum = other.clone();
        wrong_checksum.bytes[24] ^= 1;
        let missing = LaidPage { id: MISSING_ID, ..other.clone() };
        // A page whose header says that it holds no data is not read at all.
        let mut empty = other.clone();
        empty.bytes[8..12].fill(0);

        let fresh = Outcome::Rebuilt(FRESH_SIX);
        let first_six = Outcome::Rebuilt(self.source.six());
        // In the AC18 container a page is put where it says, over what an
        // earlier one left there. In AC1021 pages follow one another, and one
        // that says it begins elsewhere contradicts the map.
        let mut orders = vec![
            (
                "two sound pages",
                [&sound, &other],
                if ac18 { Class::Unseen } else { Class::MustTell },
                if ac18 {
                    [Outcome::Carried(second.clone()), Outcome::Carried(second)]
                } else {
                    [first_six.clone(), first_six.clone()]
                },
            ),
            (
                "a missing page over a sound one",
                [&sound, &missing],
                Class::MustTell,
                if ac18 {
                    [fresh.clone(), fresh.clone()]
                } else {
                    [first_six.clone(), first_six.clone()]
                },
            ),
            (
                "a sound page over a missing one",
                [&missing, &sound],
                Class::MustTell,
                if ac18 {
                    [first_six.clone(), first_six.clone()]
                } else {
                    [fresh.clone(), fresh.clone()]
                },
            ),
        ];
        if ac18 {
            orders.push((
                "a page without data over a sound one",
                [&sound, &empty],
                Class::MustTell,
                [fresh.clone(), fresh.clone()],
            ));
            orders.push((
                "a page with a wrong checksum over a sound one",
                [&sound, &wrong_checksum],
                Class::MustTell,
                [fresh.clone(), fresh],
            ));
            orders.push((
                "a sound page over one with a wrong checksum",
                [&wrong_checksum, &sound],
                Class::MustTell,
                [first_six.clone(), first_six],
            ));
        }
        assert_ne!(second_six, self.source.six());
        for (name, pages, class, outcomes) in orders {
            let mut laid = self.laid.clone();
            // The first page of the two lies first in the file, whichever of
            // the numbers it has.
            laid.pages = pages.into_iter().zip(PAGE_IDS).map(|(page, id)| LaidPage {
                id: if page.id == MISSING_ID { MISSING_ID } else { id },
                ..page.clone()
            }).collect();
            let damage = Damage::File(self.lay(&laid).0);
            self.cases.push(Case { name: name.into(), class, damage, outcomes });
        }
    }

    /// Reads the damaged file, writes the drawing in the format read, and
    /// says what is wrong with the second header that was written.
    fn judge(&self, case: &Case, recovery: bool) -> Result<(), String> {
        let version = self.source.version;
        let mut flipped;
        let file = match &case.damage {
            Damage::File(file) => file,
            Damage::Bit(bit) => {
                flipped = self.sound.clone();
                flipped[bit / 8] ^= 1 << (bit % 8);
                &flipped
            }
        };
        let document = DwgReader::from_stream_with_options(Cursor::new(file), options(recovery))
            .read()
            .map_err(|error| format!("the drawing is not read: {error}"))?;
        if document.version != version
            || document.header != self.original.header
            || !document.entities().eq(self.original.entities())
        {
            return Err("another drawing is read".into());
        }
        let written = Headers::read(&write(&document), &case.name);
        if written.version != version || written.main != self.source.main {
            return Err("another main header is written".into());
        }

        let rebuilt = |six: Six| {
            let mut part = self.own.clone();
            for (range, value) in self.source.layout.six().into_iter().zip(six) {
                let len = range.len();
                part[range].copy_from_slice(&value.to_le_bytes()[..len]);
            }
            part
        };
        let expected = match &case.outcomes[usize::from(recovery)] {
            Outcome::Carried(part) => part.clone(),
            Outcome::Rebuilt(six) => rebuilt(*six),
        };
        difference(&written.aux, &expected, "the second header").map_or(Ok(()), Err)
    }

    /// Runs every case in both modes, and gives what failed.
    fn run(&self) -> Vec<String> {
        let version = self.source.version;
        let threads = std::thread::available_parallelism().map_or(1, usize::from);
        let failures: Vec<String> = std::thread::scope(|scope| {
            let parts: Vec<_> = self
                .cases
                .chunks(self.cases.len().div_ceil(threads))
                .map(|cases| {
                    scope.spawn(move || {
                        let mut failures = Vec::new();
                        for case in cases {
                            for recovery in [false, true] {
                                if let Err(error) = self.judge(case, recovery) {
                                    failures.push(format!(
                                        "{version:?} {:?}, recovery={recovery}, {:?}: {}: {error}",
                                        self.storage, case.class, case.name
                                    ));
                                }
                            }
                        }
                        failures
                    })
                })
                .collect();
            parts.into_iter().flat_map(|part| part.join().expect("sweep thread")).collect()
        });
        let mut classes = std::collections::BTreeMap::new();
        for case in &self.cases {
            *classes.entry(case.class).or_insert(0) += 1;
        }
        println!(
            "{version:?} {:?}: {} files read in each of the 2 modes, {classes:?}, {} failures",
            self.storage,
            self.cases.len(),
            failures.len()
        );
        failures
    }
}

/// A checksum of the page map or of the section map that is wrong, in the
/// container of AC1018 and later. The maps say which bytes are the second
/// header, so none counts as supplied. AC1021 has two such maps in a container
/// of its own, and the reader does not compare their checksums: there a second
/// header is carried all the same.
#[test]
fn a_second_header_behind_a_map_that_fails_its_checksum_is_made_anew_whole() {
    for version in [AC1024, AC1032] {
        let source = Dense::new(version);
        let sound = source.file();
        let mut inner: [u8; 0x6c] = sound[0x80..0xec].try_into().unwrap();
        apply_magic_sequence(&mut inner);
        let section_map_id = long(&inner, 0x5c);
        let (section_map, _) = Container::open(&sound).info.page_records[&section_map_id];
        for (name, map) in [
            ("page map", 0x100 + long(&inner, 0x54) as usize),
            ("section map", section_map as usize),
        ] {
            let mut file = sound.clone();
            file[map + 16] ^= 1;
            let context = format!("{version:?}, {name}");
            assert!(Container::open(&file).section(AUX) == source.aux, "{context}: the bytes");
            for recovery in [false, true] {
                let context = format!("{context}, recovery={recovery}");
                let document = source.read(&file, recovery);
                assert_rebuilt(&write(&document), version, FRESH_SIX, &context);
            }
        }
    }
}

fn sweep(version: DxfVersion, storages: &[Storage]) {
    let mut failures = Vec::new();
    for &storage in storages {
        failures.extend(Sweep::new(version, storage).run());
    }
    let shown = failures.len().min(40);
    assert!(
        failures.is_empty(),
        "{} of the damaged files gave another second header:\n{}",
        failures.len(),
        failures[..shown].join("\n")
    );
}

#[test]
fn ac1015_damage_to_the_second_header_gives_what_the_file_supplied() {
    sweep(AC1015, &[Storage::Linear]);
}

#[test]
fn ac1021_damage_to_the_second_header_gives_what_the_file_supplied() {
    sweep(AC1021, &[Storage::Ac21Stored, Storage::Ac21Packed]);
}

#[test]
fn ac1024_damage_to_the_second_header_gives_what_the_file_supplied() {
    sweep(AC1024, &[Storage::Ac18Stored, Storage::Ac18Packed]);
}

#[test]
fn ac1032_damage_to_the_second_header_gives_what_the_file_supplied() {
    sweep(AC1032, &[Storage::Ac18Stored, Storage::Ac18Packed]);
}
