//! A DWG drawing that is read as it is stored, and written in the format it
//! came in, holds the objects its source holds: none is added, none is taken
//! out, and none gets another handle or another kind. A drawing that cannot
//! be read so is refused.
//!
//! Two files are held against each other by their own object indexes, handle
//! by handle, with the kind that the record at each place states. The
//! library's document is not the measure: its reader could rebuild both files
//! alike and find them equal.
//!
//! What a test asks of the words of a refusal:
//!
//! 1. A number is compared as a number. A handle counts in hexadecimal, with
//!    the prefix `0x` or without it, in any width. The number of a part counts
//!    in decimal, or in hexadecimal with the prefix, in any width; bare
//!    hexadecimal digits do not, since they could be a place in a list.
//! 2. A word for a side or for a cause is one of a list. The lists stand
//!    below, and a refusal may use any word of a list. A test that finds none
//!    names the list.
//! 3. A count belongs to what it counts. How many parts bear one name stands
//!    directly before or behind that name, and how many parts are not named
//!    stands beside a word of `MORE`. A number elsewhere in the sentence, of a
//!    page or of bytes, is no count.
//! 4. No sentence is pinned: neither the order of the words nor any wording
//!    beyond these.

use std::{collections::BTreeMap, io::Cursor};

use acadrust::classes::DxfClass;
use acadrust::entities::{
    AttributeDefinition, AttributeEntity, Circle, Insert, MText, MTextFlag, PolyfaceFace, PolyfaceMesh, PolyfaceVertex,
    PolygonMeshEntity, PolygonMeshVertex, Polyline2D, Polyline3D, UnknownEntity, Vertex2D, Vertex3DPolyline,
};
use acadrust::io::dwg::dwg_reference_type::DwgReferenceType;
use acadrust::io::dwg::dwg_stream_readers::{
    classes_reader::read_classes_with_encoding,
    header_reader::read_header_with_encoding,
    object_reader::{
        common::fixed_type_name,
        entities::{read_attribute_entity, read_hatch, read_insert, read_viewport},
        objects::{read_dictionary, read_layout, read_xrecord},
        tables::{read_block_header, read_text_style},
        DwgObjectReader,
    },
    merged_reader::DwgMergedReader,
};
use acadrust::io::dwg::dwg_stream_writers::DwgMergedWriter;
use acadrust::io::dwg::DwgVersion;
use acadrust::io::dxf::code_page::encoding_from_dwg_code_page;
use acadrust::objects::{Dictionary, ObjectType, Scale, XRecord, XRecordEntry};
use acadrust::tables::{AppId, BlockRecord, DimStyle, Layer, LineType, TextStyle, Ucs, View};
use acadrust::types::{Color, Transparency};
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::{
    CadDocument, DwgReadOptions, DwgReader, DwgWriter, DxfError, DxfVersion, EntityType,
    Handle, Vector2, Vector3,
};

/// The record that begins a block. Its own name counts as well: "block" and
/// a word of `MARKER` behind it, in a sentence that has no word for the end,
/// and not where the block's handle follows, which makes it the block itself.
const BEGIN: &[&str] = &["begin", "start", "opening", "first"];
const MARKER: &[&str] = &["record", "marker", "entity"];
/// The record that ends a block.
const END: &[&str] = &["end", "closing", "last"];
/// Something is not there. That a record "could not be decoded" is another
/// cause.
const ABSENT: &[&str] = &[
    "no ", "none", "null", "missing", "absent", "without", "lacks", "lacking", "not there", "not in ", "not found",
    "not listed", "not present", "not hold", "not have", "not contain", "not exist", "nowhere",
];
/// Something is there twice.
const SECOND: &[&str] =
    &["two", "second", "twice", "already", "another", "more than one", "duplicate", "both", "same", "share"];
/// A record's owner.
const PARENT: &[&str] = &["parent", "owner"];
/// A vertex that its owner does not take.
const KIND: &[&str] = &["parent", "owner", "kind", "type"];
/// Parts that a refusal counts and does not name.
const MORE: &[&str] = &["more", "other", "others", "further", "additional", "remaining"];
/// What a count counts. Brackets, quotation marks, a colon and a
/// multiplication sign (`x`, `×` or `*`) may stand between it and a name too.
const ENTRIES: &[&str] = &["part", "parts", "entry", "entries"];
/// The counts that a word may give, from one on; "twice" is two as well.
const COUNTS: [&str; 4] = ["one", "two", "three", "four"];

const COLUMNS_2004: &[u8] = include_bytes!("fixtures/annotative-mtext-columns/annotative-columns-2004.dwg");
const COLUMNS_2007: &[u8] = include_bytes!("fixtures/annotative-mtext-columns/annotative-columns-2007.dwg");
const COLUMNS_SINGLE: &[u8] = include_bytes!("fixtures/annotative-mtext-columns/annotative-columns-single-2007.dwg");
const BLOCK_2007: &[u8] = include_bytes!("fixtures/issue1583/annotative-block-2007.dwg");
const BLOCK_2013: &[u8] = include_bytes!("fixtures/issue1583/annotative-block-2013.dwg");
const MIXED: &[u8] = include_bytes!("fixtures/issue1583/annotative-mixed-2007.dwg");
const SINGLE: &[u8] = include_bytes!("fixtures/issue1583/annotative-single-2007.dwg");
const ANNOTATIVE: &[u8] = include_bytes!("fixtures/issue1583/annotative_2007.dwg");
const R12: &[u8] = include_bytes!("fixtures/legacy_escapes/ac1009_escapes.dwg");

#[derive(Copy, Clone)]
enum ReadMode {
    Ordinary,
    Recovery,
    Recover,
    /// Hands every entity to a visitor that keeps it as it is.
    Visitor,
    /// In shards, of which one is large enough for the whole drawing.
    OneShard,
}

/// Every test that reads a drawing as it is stored reads through here.
fn read_as_stored(source: &[u8], mode: ReadMode) -> Result<CadDocument, DxfError> {
    let options = match mode {
        ReadMode::Recovery => DwgReadOptions::failsafe(),
        _ => DwgReadOptions::default(),
    };
    let mut reader = DwgReader::from_stream_with_options(Cursor::new(source), options).with_stored_form();
    match mode {
        ReadMode::Ordinary | ReadMode::Recovery => reader.read(),
        ReadMode::Recover => reader.recover().map(|outcome| outcome.document),
        ReadMode::Visitor => reader.read_visiting(|_, entity| Some(entity)),
        ReadMode::OneShard => {
            let mut documents = Vec::new();
            reader.read_sharded(usize::MAX, |shard| {
                documents.push(shard.document);
                Ok(())
            })?;
            assert_eq!(documents.len(), 1, "one shard holds the whole drawing");
            Ok(documents.remove(0))
        }
    }
}

/// The library's ordinary read, which these tests leave as it is.
fn read_ordinary(source: &[u8]) -> CadDocument {
    DwgReader::from_stream(Cursor::new(source)).read().expect("ordinary read")
}

fn write(doc: &CadDocument) -> Vec<u8> {
    DwgWriter::write_to_vec(doc).expect("write drawing")
}

fn rewrite_stored(source: &[u8]) -> Vec<u8> {
    write(&read_as_stored(source, ReadMode::Ordinary).expect("read drawing"))
}

fn rewrite_ordinary(source: &[u8]) -> Vec<u8> {
    write(&read_ordinary(source))
}

const HANDLES: &str = "AcDb:Handles";
const OBJECTS: &str = "AcDb:AcDbObjects";
const CLASSES: &str = "AcDb:Classes";

fn modular_char(bytes: &mut &[u8], signed: bool) -> Option<i128> {
    let mut value = 0_i128;
    for shift in (0..70).step_by(7) {
        let (&byte, tail) = bytes.split_first()?;
        *bytes = tail;
        let last = byte & 0x80 == 0;
        value |= i128::from(byte & if last && signed { 0x3f } else { 0x7f }) << shift;
        if last {
            return Some(if signed && byte & 0x40 != 0 { -value } else { value });
        }
    }
    None
}

// Keep physical pairs, even when two pairs claim the same handle. Check the
// chunk framing before interpreting any of its object offsets.
fn index_pairs(mut bytes: &[u8]) -> Option<Vec<(u64, i64)>> {
    let mut pairs = Vec::new();
    loop {
        let length = usize::from(u16::from_be_bytes(bytes.get(..2)?.try_into().ok()?));
        if length == 0 && bytes.iter().all(|&b| b == 0) {
            return (!pairs.is_empty()).then_some(pairs);
        }
        if length == 2 {
            return (!pairs.is_empty() && bytes.get(4..)?.iter().all(|&b| b == 0)).then_some(pairs);
        }
        if !(3..=2048).contains(&length) {
            return None;
        }
        let mut chunk = bytes.get(2..length)?;
        bytes = bytes.get(length + 2..)?;
        let (mut handle, mut offset) = (0_u64, 0_i64);
        while !chunk.is_empty() {
            handle = handle.checked_add(u64::try_from(modular_char(&mut chunk, false)?).ok()?)?;
            offset = offset.checked_add(i64::try_from(modular_char(&mut chunk, true)?).ok()?)?;
            pairs.push((handle, offset));
        }
    }
}

struct RawDrawing {
    version: DxfVersion,
    base: i64,
    pairs: Vec<(u64, i64)>,
    classes: BTreeMap<i16, (String, String)>,
    objects: DwgObjectReader,
}

type Inventory = BTreeMap<u64, String>;

impl RawDrawing {
    fn read(file: &[u8]) -> Self {
        let mut reader = DwgReader::from_stream(Cursor::new(file));
        let info = reader.read_file_header().expect("DWG file header");
        let version = DxfVersion::parse(&info.version_string).unwrap();
        let mut section = |name| reader.get_section_buffer(name, &info).unwrap_or_else(|err| {
            panic!("{} {name}: {err}", info.version_string)
        });
        let pairs = index_pairs(&section(HANDLES)).expect("complete physical handle index");
        let encoding = encoding_from_dwg_code_page(info.code_page);
        let classes = read_classes_with_encoding(&section(CLASSES), version, info.acad_maintenance_version, encoding)
            .expect("DWG classes").iter().map(|c| (c.class_number, (c.dxf_name.clone(), c.cpp_class_name.clone()))).collect();
        // Every decoder below is addressed by a physical pair, not by a map.
        let objects = DwgObjectReader::with_encoding(section(OBJECTS), version, Default::default(), encoding).unwrap();
        Self { version, base: info.objects_base_offset, pairs, classes, objects }
    }

    fn dwg_version(&self) -> DwgVersion {
        DwgVersion::from_dxf_version(self.version).unwrap()
    }

    fn record(&self, handle: u64) -> (i16, DwgMergedReader) {
        let &(_, position) = self.pairs.iter().find(|&&(h, _)| h == handle)
            .unwrap_or_else(|| panic!("handle {handle:X} is not in the physical index"));
        self.objects.read_record_at(usize::try_from(position - self.base).unwrap())
            .unwrap_or_else(|error| panic!("record {handle:X}: {error}"))
    }

    fn dictionary(&self, handle: u64) -> BTreeMap<String, u64> {
        let (code, mut reader) = self.record(handle);
        assert_eq!(fixed_type_name(code), Some("DICTIONARY"), "{handle:X}");
        self.objects.read_common_non_entity_data(&mut reader, code);
        read_dictionary(&mut reader, self.dwg_version()).entries.into_iter()
            .map(|entry| (entry.name, entry.handle)).collect()
    }

    fn xrecord(&self, handle: u64) -> Vec<XRecordEntry> {
        let (code, mut reader) = self.record(handle);
        assert_eq!(fixed_type_name(code), Some("XRECORD"), "{handle:X}");
        self.objects.read_common_non_entity_data(&mut reader, code);
        let record = read_xrecord(&mut reader);
        assert!(record.entries_complete, "{handle:X}: XRecord data is incomplete");
        record.entries
    }

    fn named_records(&self, kind: &str, name: &str) -> Inventory {
        self.inventory().into_iter().filter(|(h, stored_kind)| {
            if stored_kind != kind {
                return false;
            }
            let (code, mut reader) = self.record(*h);
            self.objects.read_common_non_entity_data(&mut reader, code);
            reader.read_variable_text().eq_ignore_ascii_case(name)
        }).collect()
    }

    fn inventory(&self) -> Inventory {
        let mut inventory = Inventory::new();
        for &(handle, offset) in &self.pairs {
            let code = self.objects.type_code_at(usize::try_from(offset - self.base).unwrap())
                .unwrap_or_else(|err| panic!("indexed record {handle:X}: {err}"));
            let kind = if let Some((dxf, cpp)) = self.classes.get(&code) {
                // Older files state some kinds by a class that have a type
                // number of their own as well: that is one kind.
                if (0..500).any(|code| fixed_type_name(code) == Some(dxf)) {
                    dxf.clone()
                } else {
                    format!("{dxf}/{cpp}")
                }
            } else {
                fixed_type_name(code).or_else(|| undefined_type_name(code))
                    .map_or_else(|| format!("type {code:#x}"), str::to_owned)
            };
            assert!(inventory.insert(handle, kind).is_none(), "duplicate physical index pair for {handle:X}");
        }
        inventory
    }
}

/// Two numbers that the format does not define. The library reads records
/// that bear them as these two kinds and writes them under the number of the
/// class, so they are named as the class is: the kind is the same in both
/// files, and only the number that states it is not. Every other number
/// without a name stays a number, so that a record of another kind shows.
fn undefined_type_name(code: i16) -> Option<&'static str> {
    match code {
        0x78 => Some("ACDBDICTIONARYWDFLT/AcDbDictionaryWithDefault"),
        0x7b => Some("MLEADERSTYLE/AcDbMLeaderStyle"),
        _ => None,
    }
}

fn header_root(source: &[u8]) -> u64 {
    let mut reader = DwgReader::from_stream(Cursor::new(source));
    let info = reader.read_file_header().unwrap();
    let header = reader.get_section_buffer("AcDb:Header", &info).unwrap();
    read_header_with_encoding(&header, DxfVersion::parse(&info.version_string).unwrap(),
        info.acad_maintenance_version, encoding_from_dwg_code_page(info.code_page))
        .unwrap().named_objects_dict_handle.value()
}

fn difference(source: &Inventory, written: &Inventory) -> String {
    let only = |a: &Inventory, b: &Inventory| -> Vec<String> {
        a.iter().filter(|(h, _)| !b.contains_key(h)).map(|(h, k)| format!("{h:X} {k}")).collect()
    };
    let changed: Vec<_> = source.iter().filter_map(|(h, a)| {
        let b = written.get(h)?;
        (a != b).then(|| format!("{h:X} {a} -> {b}"))
    }).collect();
    format!("only in source: {:?}; only in written file: {:?}; another kind: {changed:?}", only(source, written), only(written, source))
}

/// An ordinary read and write changes the index of `source`.
fn assert_ordinary_rewrite_differs(source: &[u8]) {
    let original = RawDrawing::read(source).inventory();
    let ordinary = RawDrawing::read(&rewrite_ordinary(source)).inventory();
    assert_ne!(original, ordinary, "the source does not set the fault off");
}

/// The files that every writer makes of one document. AC1021 has a second
/// way of writing, without compression, which prepares a document by itself.
fn write_each_way(document: &CadDocument) -> Vec<(&'static str, Vec<u8>)> {
    let mut files = vec![("save", write(document))];
    if document.version == DxfVersion::AC1021 {
        let mut plain = Cursor::new(Vec::new());
        DwgWriter::write_to_writer_no_lz77(&mut plain, document).expect("write without compression");
        files.push(("save without compression", plain.into_inner()));
    }
    files
}

/// `source` read as it is stored and saved: a first save, a save of that file
/// read again, a second save of the one document, and the other writer's.
fn saves_of(source: &[u8]) -> Vec<(&'static str, Vec<u8>)> {
    let document = read_as_stored(source, ReadMode::Ordinary).expect("read source");
    let first = write(&document);
    let reread = rewrite_stored(&first);
    let mut saves = vec![("first save", first), ("read and save again", reread)];
    let mut second = write_each_way(&document);
    second[0].0 = "second save of same document";
    saves.append(&mut second);
    saves
}

/// The index of `source` comes back from each of its saves.
fn check_index_is_kept(source: &[u8]) {
    let raw = RawDrawing::read(source);
    let original = raw.inventory();
    let mut failures = Vec::new();
    for (save, bytes) in saves_of(source) {
        let back = RawDrawing::read(&bytes);
        assert_eq!(back.version, raw.version, "{save}: format");
        let written = back.inventory();
        if original != written {
            failures.push(format!("{save}: {}", difference(&original, &written)));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

macro_rules! annotative_roundtrip {
    ($name:ident, $source:ident) => {
        #[test]
        fn $name() {
            assert_ordinary_rewrite_differs($source);
            check_index_is_kept($source);
        }
    };
}

annotative_roundtrip!(columns_2004_keep_stored_objects, COLUMNS_2004);
annotative_roundtrip!(columns_2007_keep_stored_objects, COLUMNS_2007);
annotative_roundtrip!(single_scale_columns_keep_stored_objects, COLUMNS_SINGLE);
annotative_roundtrip!(block_2007_keeps_stored_objects, BLOCK_2007);
annotative_roundtrip!(block_2013_keeps_stored_objects, BLOCK_2013);
annotative_roundtrip!(mixed_2007_keeps_stored_objects, MIXED);
annotative_roundtrip!(single_2007_keeps_stored_objects, SINGLE);
annotative_roundtrip!(annotative_2007_keeps_stored_objects, ANNOTATIVE);

#[test]
fn no_standard_dimension_style_is_added() {
    let source = include_bytes!("fixtures/issue234/poly_self_intersection.dwg");
    let dimension_styles = |bytes: &[u8]| {
        RawDrawing::read(bytes).inventory().into_iter().filter(|(_, k)| k == "DIMSTYLE").collect::<Inventory>()
    };
    let original = dimension_styles(source);
    assert_eq!(original.keys().copied().collect::<Vec<_>>(), [0x2f, 0x30]);
    assert!(dimension_styles(&rewrite_ordinary(source)).contains_key(&0xa9));
    let back = dimension_styles(&rewrite_stored(source));
    assert!(back == original, "{}", difference(&original, &back));
    check_index_is_kept(source);
}

/// The error that a read as stored ends with. One made of a panic of a
/// decoder does not count.
fn refusal(source: &[u8], mode: ReadMode, cause: &str) -> Result<String, String> {
    let error = match read_as_stored(source, mode) {
        Ok(_) => return Err(format!("{cause}: the read returned a document")),
        Err(error) => error.to_string(),
    };
    let lower = error.to_ascii_lowercase();
    if lower.contains("dwg reader failed:") || lower.contains("panicked") {
        return Err(format!("{cause}: {error}"));
    }
    Ok(error)
}

/// `error` holds one of `said`: words, or a handle in hexadecimal.
fn says(error: &str, said: &[&str]) -> bool {
    let lower = error.to_ascii_lowercase();
    let words: Vec<_> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .map(|word| word.strip_prefix("0x").unwrap_or(word))
        .collect();
    let holds = |text: &&str| {
        let text = text.to_ascii_lowercase();
        if u64::from_str_radix(&text, 16).is_ok() {
            words.iter().any(|word| word.trim_start_matches('0') == text)
        } else {
            lower.contains(&text)
        }
    };
    said.iter().any(holds)
}

/// The read ends with an error that holds one of `said`.
fn assert_refused(source: &[u8], mode: ReadMode, cause: &str, said: &[&str]) {
    let error = refusal(source, mode, cause).unwrap_or_else(|wrong| panic!("{wrong}"));
    assert!(says(&error, said), "{cause}: the error names none of {said:?}: {error}");
}

#[test]
fn a_read_in_the_recovery_mode_is_refused() {
    assert_refused(BLOCK_2007, ReadMode::Recovery, "recovery mode", &["failsafe", "recover"]);
}

#[test]
fn recover_is_refused() {
    assert_refused(BLOCK_2007, ReadMode::Recover, "recover()", &["failsafe", "recover"]);
}

#[test]
fn a_drawing_of_ac1009_is_not_offered() {
    assert_eq!(&R12[..6], b"AC1009");
    assert!(read_ordinary(R12).entities().next().is_some(), "the drawing is sound");
    assert_refused(R12, ReadMode::Ordinary, "AC1009 is not offered", &["AC1009"]);
}

/// The scales an entity has a record for.
fn scale_records(doc: &CadDocument, entity: &EntityType) -> usize {
    let dictionary = |handle: Handle| match doc.objects.get(&handle) {
        Some(ObjectType::Dictionary(dictionary)) => Some(dictionary),
        _ => None,
    };
    entity
        .common()
        .xdictionary_handle
        .and_then(dictionary)
        .and_then(|entries| entries.get("AcDbContextDataManager"))
        .and_then(dictionary)
        .and_then(|entries| entries.get("ACDB_ANNOTATIONSCALES"))
        .and_then(dictionary)
        .map_or(0, |scales| {
            scales.entries.iter()
                .filter(|(_, leaf)| matches!(doc.objects.get(leaf), Some(ObjectType::ObjectContextData(_))))
                .count()
        })
}

#[test]
fn an_ordinary_read_rebuilds_one_object_with_a_record_for_each_scale() {
    for (source, handle, kind, scales) in [
        (COLUMNS_2004, 0x33, "MTEXT", 2),
        (COLUMNS_2007, 0x33, "MTEXT", 2),
        (COLUMNS_SINGLE, 0x33, "MTEXT", 1),
        (BLOCK_2007, 0x2e4, "INSERT", 3),
        (BLOCK_2013, 0x2e4, "INSERT", 3),
        (MIXED, 0x454, "HATCH", 3),
        (SINGLE, 0x2d9, "TEXT", 1),
        (ANNOTATIVE, 0x2d9, "MTEXT", 2),
    ] {
        let ordinary = read_ordinary(source);
        let entity = ordinary.get_entity(Handle::new(handle)).expect("rebuilt object");
        assert_eq!(entity.as_entity().entity_type(), kind, "{handle:X}");
        assert_eq!(scale_records(&ordinary, entity), scales, "{kind} {handle:X}: records for single scales");
        assert!(!ordinary.recomposed_layer_handles().is_empty(), "{kind} {handle:X}: no scale layer was taken in");
    }
}

/// A read that hands out shards or single entities rebuilds nothing either.
#[test]
fn shards_and_visitors_get_the_stored_copies() {
    let copies = [0x3c6, 0x3d1, 0x3db].map(Handle::new);
    let ordinary = read_ordinary(BLOCK_2007);
    assert!(copies.iter().all(|copy| ordinary.get_entity(*copy).is_none()));
    for (way, mode) in [("visitor", ReadMode::Visitor), ("one shard", ReadMode::OneShard)] {
        let document = read_as_stored(BLOCK_2007, mode).expect("read AC1021 drawing");
        let missing: Vec<_> = copies.iter().filter(|copy| {
            !matches!(document.get_entity(**copy), Some(EntityType::Insert(_)))
        }).collect();
        assert!(missing.is_empty(), "{way}: only in source: INSERT {missing:X?}");
    }
}

#[test]
fn a_drawing_with_nothing_to_rebuild_is_written_the_same_both_ways() {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    doc.add_entity(EntityType::Circle(Circle::new())).unwrap();
    let source = write(&doc);
    assert_eq!(RawDrawing::read(&source).inventory(), RawDrawing::read(&rewrite_ordinary(&source)).inventory());
    assert!(rewrite_stored(&source) == rewrite_ordinary(&source), "the two written files differ");
}

#[test]
fn a_stored_drawing_can_be_written_in_another_format() {
    let mut document = read_as_stored(BLOCK_2007, ReadMode::Ordinary).expect("read AC1021 drawing");
    document.version = DxfVersion::AC1032;
    assert_eq!(&write(&document)[..6], b"AC1032");
}

#[test]
fn a_part_of_zeros_stored_with_no_page_is_read() {
    let mut reader = DwgReader::from_stream(Cursor::new(COLUMNS_2004));
    let info = reader.read_file_header().unwrap();
    let template = info.section_descriptors.iter().find(|s| s.name == "AcDb:Template").unwrap();
    assert_eq!(template.compressed_size, 4);
    assert!(template.pages.is_empty());
    assert_eq!(&rewrite_stored(COLUMNS_2004)[..6], b"AC1018");
}

#[test]
fn a_part_marked_as_encrypted_that_the_reader_does_not_need_is_no_refusal() {
    // A file that the library writes, with that one mark set in its list.
    let mut source = small_paged_source(DxfVersion::AC1018);
    let mut map = ac18_map(&source);
    let entry = ac18_entries(&map).into_iter().find(|(_, entry)| entry.part.name == "AcDb:AppInfo").unwrap().0;
    assert_eq!(number_at(&map, entry + 28, 4), 0);
    map[entry + 28] = 1;
    set_ac18_map(&mut source, &map);
    let mut reader = DwgReader::from_stream(Cursor::new(&source));
    let info = reader.read_file_header().unwrap();
    let app_info = info.section_descriptors.iter().find(|s| s.name == "AcDb:AppInfo").unwrap();
    assert_ne!(app_info.encrypted, 0);
    reader.get_section_buffer("AcDb:AppInfo", &info).expect_err("the marked part cannot be taken out");
    read_as_stored(&source, ReadMode::Ordinary).expect("encrypted AppInfo is not needed to read");
}

#[test]
fn a_drawing_whose_format_lacks_a_part_is_read() {
    for (version, absent) in [(DxfVersion::AC1014, AUX_HEADER), (DxfVersion::AC1015, SUMMARY)] {
        let source = write(&CadDocument::with_version(version));
        assert!(section_bytes(&source, absent).is_err(), "{version:?} has no {absent}");
        read_as_stored(&source, ReadMode::Ordinary)
            .unwrap_or_else(|error| panic!("{version:?} without {absent}: {error}"));
    }
}

fn check_missing_default(
    kind: &str,
    name: &str,
    remove: impl Fn(&mut CadDocument),
    held: impl Fn(&CadDocument) -> bool,
) {
    for version in [DxfVersion::AC1015, DxfVersion::AC1032] {
        let mut drawing = CadDocument::with_version(version);
        remove(&mut drawing);
        let source = write(&drawing);
        let original = RawDrawing::read(&source).named_records(kind, name);
        assert!(original.is_empty(), "{version:?} source already contains {kind} {name}: {original:X?}");
        let ordinary = RawDrawing::read(&rewrite_ordinary(&source)).named_records(kind, name);
        assert!(!ordinary.is_empty(), "{version:?}: an ordinary rewrite adds {kind} {name}");
        check_index_is_kept(&source);
        let document = read_as_stored(&source, ReadMode::Ordinary).unwrap();
        assert!(!held(&document), "{version:?}: the document holds {kind} {name}, which the file does not");
    }
}

macro_rules! missing_default {
    ($test:ident, $table:ident, $kind:literal, $name:literal) => {
        #[test]
        fn $test() {
            check_missing_default(
                $kind,
                $name,
                |doc| assert!(doc.$table.remove($name).is_some()),
                |doc| doc.$table.contains($name),
            );
        }
    };
}

missing_default!(missing_standard_dimstyle_stays_missing, dim_styles, "DIMSTYLE", "Standard");
missing_default!(missing_standard_text_style_stays_missing, text_styles, "STYLE", "Standard");
missing_default!(missing_bylayer_stays_missing, line_types, "LTYPE", "ByLayer");
missing_default!(missing_byblock_stays_missing, line_types, "LTYPE", "ByBlock");
missing_default!(missing_continuous_stays_missing, line_types, "LTYPE", "Continuous");
missing_default!(missing_acad_stays_missing, app_ids, "APPID", "ACAD");
missing_default!(missing_active_viewport_stays_missing, vports, "VPORT", "*Active");
missing_default!(missing_layer_zero_stays_missing, layers, "LAYER", "0");

#[test]
fn a_drawing_that_lacks_a_default_record_is_read() {
    let mut drawing = CadDocument::with_version(DxfVersion::AC1032);
    drawing.dim_styles.remove("Standard").unwrap();
    let source = write(&drawing);
    assert!(RawDrawing::read(&source).named_records("DIMSTYLE", "Standard").is_empty());
    read_as_stored(&source, ReadMode::Ordinary).expect("a missing Standard dimension style does not make a file unreadable");
}

/// The handle that the reader gives its own `Standard` belongs to a block
/// here. Only the reader's record and the file's are at odds, not two records
/// of the file, so the drawing is read.
#[test]
fn a_block_at_the_handle_of_a_default_style_is_read_and_kept() {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let handle = doc.dim_styles.remove("Standard").unwrap().handle;
    let mut block = BlockRecord::new("Taker");
    block.handle = handle;
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    doc.block_records.add(block).unwrap();
    let source = write(&doc);
    assert_eq!(RawDrawing::read(&source).inventory()[&handle.value()], "BLOCK_RECORD");
    let default = CadDocument::with_version(DxfVersion::AC1032).dim_styles.get("Standard").unwrap().handle;
    assert_eq!(default, handle, "the reader's own style starts at this handle");
    assert_ordinary_rewrite_differs(&source);
    check_index_is_kept(&source);
}

/// Two spellings of one name: a table takes names without regard to case.
const ONE_NAME: [[&str; 2]; 2] = [["Shared", "Shared"], ["Shared", "SHARED"]];

/// Two records of one table with one name, each at its own handle.
///
/// The ordinary read keeps the later of the two, but of linetypes both.
macro_rules! same_name {
    ($test:ident, $table:ident, $record:ty, $kind:literal, $first_kept:literal) => {
        #[test]
        fn $test() {
            for (version, names) in [DxfVersion::AC1015, DxfVersion::AC1032].into_iter()
                .flat_map(|version| ONE_NAME.map(|names| (version, names)))
            {
                let mut doc = CadDocument::with_version(version);
                let handles = names.map(|name| {
                    let mut record = <$record>::new(name);
                    record.handle = doc.allocate_handle();
                    let handle = record.handle.value();
                    doc.$table.add_allow_duplicate(record);
                    handle
                });
                let source = write(&doc);
                let named = |bytes: &[u8]| {
                    RawDrawing::read(bytes).named_records($kind, "Shared").into_keys().collect::<Vec<_>>()
                };
                assert_eq!(named(&source), handles, "{version:?} {names:?}: the source holds both");
                let ordinary = &handles[usize::from(!$first_kept)..];
                assert_eq!(named(&rewrite_ordinary(&source)), ordinary, "{version:?} {names:?}: read the ordinary way");
                check_index_is_kept(&source);
            }
        }
    };
}

same_name!(two_linetypes_of_one_name_are_kept, line_types, LineType, "LTYPE", true);
same_name!(two_dimension_styles_of_one_name_are_kept, dim_styles, DimStyle, "DIMSTYLE", false);
same_name!(two_applications_of_one_name_are_kept, app_ids, AppId, "APPID", false);
same_name!(two_views_of_one_name_are_kept, views, View, "VIEW", false);
same_name!(two_coordinate_systems_of_one_name_are_kept, ucss, Ucs, "UCS", false);

#[test]
fn two_text_styles_of_one_name_are_kept_each_with_its_font() {
    ONE_NAME.into_iter().for_each(check_two_text_styles);
}

fn check_two_text_styles(names: [&str; 2]) {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let handles = [(names[0], "first.shx"), (names[1], "second.shx")].map(|(name, font)| {
        let mut style = TextStyle::new(name);
        style.font_file = font.into();
        style.handle = doc.allocate_handle();
        let handle = style.handle.value();
        doc.text_styles.add_allow_duplicate(style);
        handle
    });
    let source = write(&doc);
    let original = RawDrawing::read(&source);
    let named = |raw: &RawDrawing| raw.named_records("STYLE", "Shared");
    assert_eq!(named(&original).keys().copied().collect::<Vec<_>>(), handles);
    let fonts = |raw: &RawDrawing| {
        handles.map(|h| {
            let (code, mut record) = raw.record(h);
            raw.objects.read_common_non_entity_data(&mut record, code);
            read_text_style(&mut record, raw.dwg_version()).font_file
        })
    };
    assert_eq!(fonts(&original), ["first.shx", "second.shx"]);
    let ordinary = RawDrawing::read(&rewrite_ordinary(&source));
    assert_eq!(named(&ordinary).keys().copied().collect::<Vec<_>>(), [handles[1]]);
    check_index_is_kept(&source);
    assert_eq!(fonts(&RawDrawing::read(&rewrite_stored(&source))), ["first.shx", "second.shx"]);
}

#[test]
fn a_missing_model_layout_is_not_made() {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let model = doc.block_records.iter_mut().find(|record| record.is_model_space()).unwrap();
    let model_handle = model.handle.value();
    let layout = std::mem::replace(&mut model.layout, Handle::NULL);
    doc.objects.remove(&layout).expect("Model layout");
    let ObjectType::Dictionary(dictionary) = doc.objects.get_mut(&doc.header.acad_layout_dict_handle).unwrap() else {
        panic!("expected layout dictionary")
    };
    dictionary.entries.retain(|(_, h)| *h != layout);
    let source = write(&doc);
    let model_layouts = |bytes: &[u8]| {
        let raw = RawDrawing::read(bytes);
        raw.inventory().into_iter().filter(|(handle, kind)| {
            if !kind.split('/').next().unwrap().eq_ignore_ascii_case("LAYOUT") {
                return false;
            }
            let (code, mut reader) = raw.record(*handle);
            raw.objects.read_common_non_entity_data(&mut reader, code);
            read_layout(&mut reader, raw.dwg_version()).block_record_handle == model_handle
        }).collect::<Inventory>()
    };
    let original = model_layouts(&source);
    assert!(original.is_empty(), "source names model space: {original:X?}");
    assert!(!model_layouts(&rewrite_ordinary(&source)).is_empty());
    let back = model_layouts(&rewrite_stored(&source));
    assert!(original == back, "Model layout: {}", difference(&original, &back));
    check_index_is_kept(&source);
}

/// A root without `ACAD_LAYOUT`, in the formats before AC1015.
fn check_acad_layout_root_entry(version: DxfVersion) {
    let mut drawing = CadDocument::with_version(version);
    let Some(ObjectType::Dictionary(root)) = drawing.objects.get_mut(&drawing.header.named_objects_dict_handle) else {
        panic!("a new drawing has a root")
    };
    root.entries.retain(|(name, _)| name != "ACAD_LAYOUT");
    let source = &write(&drawing);
    let root = header_root(source);
    let original = RawDrawing::read(source).dictionary(root);
    assert!(!original.contains_key("ACAD_LAYOUT"), "source root {root:X}: {original:X?}");
    let ordinary = RawDrawing::read(&rewrite_ordinary(source)).dictionary(root);
    assert!(ordinary.contains_key("ACAD_LAYOUT"), "ordinary rewrite root {root:X}: {ordinary:X?}");
    let written = RawDrawing::read(&rewrite_stored(source)).dictionary(root);
    assert!(!written.contains_key("ACAD_LAYOUT"), "root {root:X} DICTIONARY: only in written file: ACAD_LAYOUT -> {:X?}", written.get("ACAD_LAYOUT"));
    assert_eq!(written, original, "root {root:X}");
    check_index_is_kept(source);
}

#[test]
fn a_root_without_layouts_in_ac1012_keeps_its_entries() {
    check_acad_layout_root_entry(DxfVersion::AC1012);
}

#[test]
fn a_root_without_layouts_in_ac1014_keeps_its_entries() {
    check_acad_layout_root_entry(DxfVersion::AC1014);
}

/// Two drawings of the oldest formats that are read this way. Their roots
/// hold `ACAD_LAYOUT`, so the reader has nothing to add to them.
#[test]
fn drawings_of_ac1012_and_ac1014_that_lack_nothing_are_kept() {
    for source in [
        &include_bytes!("fixtures/proxy_r13_r14/oda_r13.dwg")[..],
        include_bytes!("fixtures/proxy_r13_r14/oda_r14.dwg"),
    ] {
        assert!(RawDrawing::read(source).dictionary(header_root(source)).contains_key("ACAD_LAYOUT"));
        check_index_is_kept(source);
    }
}

#[test]
fn a_missing_link_from_a_block_to_its_layout_is_not_filled() {
    for version in [DxfVersion::AC1015, DxfVersion::AC1032] {
        let mut doc = CadDocument::with_version(version);
        let model = doc.block_records.iter_mut().find(|record| record.is_model_space()).unwrap();
        let handle = model.handle.value();
        let layout = std::mem::replace(&mut model.layout, Handle::NULL).value();
        let source = write(&doc);
        let backlink = |bytes: &[u8]| {
            let raw = RawDrawing::read(bytes);
            let (code, mut reader) = raw.record(handle);
            assert_eq!(fixed_type_name(code), Some("BLOCK_RECORD"));
            raw.objects.read_common_non_entity_data(&mut reader, code);
            read_block_header(&mut reader, raw.dwg_version()).layout_handle
        };
        assert_eq!(backlink(&source), Some(0), "{version:?} source BLOCK_RECORD {handle:X}");
        assert_eq!(backlink(&rewrite_ordinary(&source)), Some(layout), "{version:?}");
        for (save, bytes) in saves_of(&source) {
            assert_eq!(
                backlink(&bytes), Some(0),
                "{version:?} {save}, BLOCK_RECORD {handle:X}: only in written file: link to LAYOUT {layout:X}"
            );
        }
        // The layout itself, and all else, is still there.
        check_index_is_kept(&source);
    }
}

#[test]
fn a_hatch_of_release_14_keeps_its_insert_and_block() {
    for version in [DxfVersion::AC1018, DxfVersion::AC1032] {
        check_r14_hatch(version);
    }
}

fn check_r14_hatch(version: DxfVersion) {
    use XDataValue::{Integer16 as S, Integer32 as N, Point3D as P, Real as R};
    let mut doc = CadDocument::with_version(version);
    let mut block = BlockRecord::new("*X1");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let block_handle = block.handle.value();
    doc.block_records.add(block).unwrap();
    let boundary = doc.add_entity(EntityType::Circle(Circle::new())).unwrap();
    let mut insert = Insert::new("*X1", Vector3::ZERO);
    let mut definition = ExtendedDataRecord::new("ACAD");
    definition.values = vec![
        XDataValue::String("R14_HATCH_DATA".into()), P(Vector3::UNIT_X), P(Vector3::UNIT_Y),
        P(Vector3::UNIT_Z), R(0.), P(Vector3::UNIT_Z), XDataValue::String("SOLID".into()),
        S(1), S(1), N(1), N(1), N(1), S(2), R(0.), R(0.), R(1.), R(0.), R(std::f64::consts::TAU),
        S(1), N(1), XDataValue::Handle(boundary), S(0), S(1), N(0),
    ];
    insert.common.extended_data.upsert_record(definition);
    let reference = doc.add_entity(EntityType::Insert(insert)).unwrap().value();
    let source = write(&doc);
    let raw = RawDrawing::read(&source);
    let original = raw.inventory();
    assert_eq!(original[&reference], "INSERT");
    assert_eq!(original[&block_handle], "BLOCK_RECORD");
    let (code, mut record) = raw.record(reference);
    let common = raw.objects.read_common_entity_data(&mut record, code);
    assert!(!common.common.eed_raw.is_empty(), "source reference holds the hatch definition");
    let ordinary = RawDrawing::read(&rewrite_ordinary(&source)).inventory();
    assert_eq!(ordinary[&reference], "HATCH", "source hatch definition is recognized");
    assert!(!ordinary.contains_key(&block_handle));
    check_index_is_kept(&source);
}

#[derive(Debug, PartialEq)]
struct StoredHatch {
    layer: u64,
    scale_info: Vec<XRecordEntry>,
    name: String,
    angle: f64,
    scale: f64,
    lines: Vec<(f64, Vector2, Vector2, Vec<f64>)>,
}

fn stored_hatch(raw: &RawDrawing, handle: u64) -> Option<StoredHatch> {
    let (code, mut reader) = raw.record(handle);
    if fixed_type_name(code) != Some("HATCH") {
        return None;
    }
    let layer = raw.objects.read_common_entity_data(&mut reader, code).layer_handle;
    let (code, mut layer_reader) = raw.record(layer);
    let dictionary = raw.objects.read_common_non_entity_data(&mut layer_reader, code).xdictionary_handle?;
    let info = raw.dictionary(dictionary).get("ASDK_XREC_ANNO_SCALE_INFO").copied()?;
    let hatch = read_hatch(&mut reader, raw.dwg_version());
    Some(StoredHatch {
        layer, scale_info: raw.xrecord(info), name: hatch.pattern_name, angle: hatch.pattern_angle,
        scale: hatch.pattern_scale, lines: hatch.pattern_lines.into_iter()
            .map(|line| (line.angle, line.base_point, line.offset, line.dashes)).collect(),
    })
}

fn stored_freezes(raw: &RawDrawing, inventory: &Inventory) -> BTreeMap<u64, Vec<u64>> {
    inventory.iter().filter(|(_, kind)| *kind == "VIEWPORT").map(|(&handle, _)| {
        let (code, mut reader) = raw.record(handle);
        raw.objects.read_common_entity_data(&mut reader, code);
        let viewport = read_viewport(&mut reader, raw.dwg_version(), raw.version);
        let layers = (0..viewport.frozen_layer_count).map(|_| reader.read_handle()).collect();
        (handle, layers)
    }).collect()
}

#[test]
fn copies_of_a_hatch_for_model_space_and_for_one_viewport_keep_what_they_hold() {
    let raw = RawDrawing::read(MIXED);
    let original = raw.inventory();
    let handles = [0x423, 0x439];
    let expected = handles.map(|h| stored_hatch(&raw, h).unwrap());
    assert_eq!(expected[0].name, "ANSI31");
    assert_eq!(expected[1].name, "ANSI31");
    assert_ne!(expected[0].layer, expected[1].layer);
    assert_ne!(expected[0].lines, expected[1].lines);
    for (hatch, view) in expected.iter().zip([-2, 1]) {
        assert_eq!(hatch.scale_info, [
            XRecordEntry::int16(70, 1),
            XRecordEntry::handle(340, Handle::new(0x1c7)),
            XRecordEntry::handle(340, Handle::new(0x2d7)),
            XRecordEntry::int16(70, view),
        ]);
    }
    let freezes = stored_freezes(&raw, &original);
    assert!(freezes.values().any(|layers| expected.iter().any(|copy| layers.contains(&copy.layer))));
    let ordinary = RawDrawing::read(&rewrite_ordinary(MIXED)).inventory();
    assert!(handles.iter().all(|h| ordinary.get(h).is_none_or(|k| k != "HATCH")));

    let back = RawDrawing::read(&rewrite_stored(MIXED));
    let written = back.inventory();
    assert!(original == written, "{}", difference(&original, &written));
    for (handle, expected) in handles.into_iter().zip(expected) {
        assert_eq!(stored_hatch(&back, handle), Some(expected), "HATCH {handle:X}: pattern or scale layer");
    }
    assert_eq!(stored_freezes(&back, &written), freezes, "VIEWPORT frozen layer handles");
}

const SCALE_INFO: &str = "ASDK_XREC_ANNO_SCALE_INFO";
const RECOMPOSE: &str = "ACDB_RECOMPOSE_DATA";
const DECOMPOSITION: &str = "AcadAnnotativeDecomposition";

/// A block reference with an attribute, stored as one copy for each of two
/// scales: the marked reference, its unnamed block with the copies, each
/// copy on a layer of its own with the record of its scale, and the list in
/// the root dictionary. The second copy's attribute has another text at
/// another place.
struct Decomposed {
    bytes: Vec<u8>,
    target: u64,
    wrapper: u64,
    wrapper_block: u64,
    list: u64,
    copies: Vec<DecomposedCopy>,
}

struct DecomposedCopy {
    insert: u64,
    attribute: u64,
    layer: u64,
    scale_record: u64,
    scale_entries: Vec<XRecordEntry>,
    text: String,
    point: Vector3,
}

fn decomposed_block(version: DxfVersion) -> Decomposed {
    let mut doc = CadDocument::with_version(version);
    let mut app = AppId::new(DECOMPOSITION);
    app.handle = doc.allocate_handle();
    doc.app_ids.add(app).unwrap();
    let mut add_block = |name| {
        let mut record = BlockRecord::new(name);
        record.handle = doc.allocate_handle();
        record.block_entity_handle = doc.allocate_handle();
        record.block_end_handle = doc.allocate_handle();
        let handle = record.handle;
        doc.block_records.add(record).unwrap();
        handle
    };
    let target = add_block("Tagged");
    let wrapper_block = add_block("*U1");
    let base_layer = doc.layers.get("0").unwrap().handle;
    let mut copies = Vec::new();
    for (name, units, text, point) in [
        ("0 @ 2", 2.0, "first copy", Vector3::new(1.0, 2.0, 0.0)),
        ("0 @ 5", 5.0, "second copy", Vector3::new(9.0, 6.0, 0.0)),
    ] {
        let mut scale = Scale::new(name, 1.0, units);
        scale.handle = doc.allocate_handle();
        let scale_handle = scale.handle;
        doc.objects.insert(scale_handle, ObjectType::Scale(scale));
        let mut layer = Layer::new(name);
        layer.handle = doc.allocate_handle();
        let layer_handle = layer.handle;
        doc.layers.add(layer).unwrap();
        // Without this mark the reader takes the layer's name for an override of layer 0.
        let mut mark = ExtendedDataRecord::new(DECOMPOSITION);
        mark.values.push(XDataValue::Integer16(1));
        doc.set_object_xdata_record(layer_handle, mark);
        let scale_record = doc.ensure_xrecord(layer_handle, SCALE_INFO);
        let scale_entries = vec![
            XRecordEntry::int16(70, 1),
            XRecordEntry::handle(340, scale_handle),
            XRecordEntry::handle(340, base_layer),
            XRecordEntry::int16(70, -1),
        ];
        let record = doc.xrecord_mut(layer_handle, SCALE_INFO).unwrap();
        record.entries = scale_entries.clone();
        record.synchronize_object_references();

        let mut copy = Insert::new("Tagged", Vector3::ZERO);
        copy.common.owner_handle = wrapper_block;
        copy.common.layer = name.into();
        let mut attribute = AttributeEntity::simple("TAG", text);
        attribute.common.handle = doc.allocate_handle();
        attribute.insertion_point = point;
        let attr = attribute.common.handle;
        copy.attributes.push(attribute);
        let insert = doc.add_entity(EntityType::Insert(copy)).unwrap();
        copies.push(DecomposedCopy {
            insert: insert.value(),
            attribute: attr.value(),
            layer: layer_handle.value(),
            scale_record: scale_record.value(),
            scale_entries,
            text: text.into(),
            point,
        });
    }
    let mut wrapper = Insert::new("*U1", Vector3::ZERO);
    let mut marker = ExtendedDataRecord::new(DECOMPOSITION);
    marker.values.push(XDataValue::Integer16(1));
    wrapper.common.extended_data.upsert_record(marker);
    let wrapper = doc.add_entity(EntityType::Insert(wrapper)).unwrap().value();
    let mut list = XRecord::named(RECOMPOSE);
    list.handle = doc.allocate_handle();
    list.owner = doc.header.named_objects_dict_handle;
    list.entries = vec![XRecordEntry::int32(90, 1), XRecordEntry::handle(330, Handle::new(wrapper))];
    list.synchronize_object_references();
    let list_handle = list.handle;
    doc.objects.insert(list_handle, ObjectType::XRecord(list));
    doc.named_objects_dictionary_mut().unwrap().add_entry(RECOMPOSE, list_handle);
    Decomposed {
        bytes: write(&doc),
        target: target.value(),
        wrapper,
        wrapper_block: wrapper_block.value(),
        list: list_handle.value(),
        copies,
    }
}

impl Decomposed {
    /// The records of `bytes`, not the library's document, hold this object.
    fn assert_held_by(&self, bytes: &[u8]) {
        let raw = &RawDrawing::read(bytes);
        let (wrapper, wrapper_block) = (self.wrapper, self.wrapper_block);
        let (code, mut frame) = raw.record(wrapper);
        assert_eq!(fixed_type_name(code), Some("INSERT"), "{wrapper:X}");
        let common = raw.objects.read_common_entity_data(&mut frame, code);
        assert!(!common.common.eed_raw.is_empty(), "wrapper {wrapper:X} is marked");
        assert_eq!(read_insert(&mut frame, raw.dwg_version()).block_handle, wrapper_block);
        let (code, mut frame) = raw.record(wrapper_block);
        raw.objects.read_common_non_entity_data(&mut frame, code);
        let block = read_block_header(&mut frame, raw.dwg_version());
        if raw.version >= DxfVersion::AC1018 {
            assert_eq!(block.entity_handles, self.copies.iter().map(|copy| copy.insert).collect::<Vec<_>>());
        }
        for copy in &self.copies {
            let DecomposedCopy { insert, attribute: attr, layer, scale_record, scale_entries: entries, text, point } = copy;
            let (code, mut frame) = raw.record(*insert);
            assert_eq!(fixed_type_name(code), Some("INSERT"), "{insert:X}");
            let common = raw.objects.read_common_entity_data(&mut frame, code);
            assert_eq!(common.layer_handle, *layer, "INSERT {insert:X}");
            let copy = read_insert(&mut frame, raw.dwg_version());
            assert_eq!(copy.block_handle, self.target);
            assert!(copy.has_attribs);
            let (code, mut frame) = raw.record(*layer);
            let dictionary = raw.objects.read_common_non_entity_data(&mut frame, code).xdictionary_handle.unwrap();
            assert_eq!(raw.dictionary(dictionary)[SCALE_INFO], *scale_record);
            assert_eq!(&raw.xrecord(*scale_record), entries);

            let (code, mut frame) = raw.record(*attr);
            assert_eq!(fixed_type_name(code), Some("ATTRIB"), "{attr:X}");
            let common = raw.objects.read_common_entity_data(&mut frame, code);
            assert_eq!(common.owner_handle, *insert, "ATTRIB {attr:X}");
            let attribute = read_attribute_entity(&mut frame, raw.dwg_version(), raw.version);
            assert_eq!(attribute.tag, "TAG", "ATTRIB {attr:X}");
            assert_eq!(attribute.text_data.value, *text, "ATTRIB {attr:X}");
            assert_eq!(attribute.text_data.insertion_point, *point, "ATTRIB {attr:X}");
        }
        assert_eq!(raw.dictionary(header_root(bytes))[RECOMPOSE], self.list);
        let listed = raw.xrecord(self.list).iter().filter(|entry| entry.code == 330)
            .filter_map(|entry| entry.value.as_handle()).collect::<std::collections::BTreeSet<_>>();
        assert_eq!(listed, [Handle::new(wrapper)].into_iter().collect(), "list of what to rebuild");
    }
}

/// The formats before and from AC1021 on write a block's records by paths of
/// their own, and AC1015 names no list of a block's entities.
#[test]
fn copies_of_a_block_keep_each_its_own_attribute() {
    for version in [DxfVersion::AC1015, DxfVersion::AC1018, DxfVersion::AC1021, DxfVersion::AC1027] {
        let source = decomposed_block(version);
        source.assert_held_by(&source.bytes);
        let ordinary = RawDrawing::read(&rewrite_ordinary(&source.bytes)).inventory();
        assert!(!ordinary.contains_key(&source.wrapper_block), "{version:?}: an ordinary read rebuilds the object");
        check_index_is_kept(&source.bytes);
        source.assert_held_by(&rewrite_stored(&source.bytes));
    }
}

/// What a caller changes in one copy is written as he set it, and every
/// other record stays where it was.
#[test]
fn a_change_to_one_copy_is_written_beside_the_stored_ones() {
    let mut source = decomposed_block(DxfVersion::AC1021);
    let original = RawDrawing::read(&source.bytes).inventory();
    let mut doc = read_as_stored(&source.bytes, ReadMode::Ordinary).unwrap();
    let copy = &mut source.copies[1];
    if let Some(EntityType::Insert(insert)) = doc.get_entity_mut(Handle::new(copy.insert)) {
        insert.attributes[0].value = "changed by the caller".into();
        copy.text = "changed by the caller".into();
    }
    let written = write(&doc);
    let after = RawDrawing::read(&written).inventory();
    assert!(original == after, "{}", difference(&original, &after));
    assert_eq!(copy.text, "changed by the caller", "the second copy is in the document");
    source.assert_held_by(&written);
}

const HEADER: &str = "AcDb:Header";
const AUX_HEADER: &str = "AcDb:AuxHeader";
const SUMMARY: &str = "AcDb:SummaryInfo";

fn section_bytes(file: &[u8], name: &str) -> Result<Vec<u8>, DxfError> {
    let mut reader = DwgReader::from_stream(Cursor::new(file));
    let info = reader.read_file_header().expect("file header remains readable");
    reader.get_section_buffer(name, &info)
}

fn ac18_page(file: &[u8], name: &str) -> (usize, usize, i32, bool) {
    let mut reader = DwgReader::from_stream(Cursor::new(file));
    let info = reader.read_file_header().unwrap();
    assert!(info.is_ac18_format);
    let section = info.section_descriptors.iter().find(|s| s.name == name).unwrap();
    assert_eq!(section.encrypted, 0);
    let [page] = section.pages.as_slice() else { panic!("{name} needs exactly one page") };
    let number = i32::try_from(page.page_number).unwrap();
    let (offset, size) = info.page_records[&number];
    (offset as usize, size as usize, number, section.encoding == 2)
}

fn set_ac18_payload(file: &mut [u8], offset: usize, payload: &[u8]) {
    use acadrust::io::dwg::checksum::{adler32_checksum, apply_mask};
    let (prefix, data) = file.split_at_mut(offset + 32);
    let header = &mut prefix[offset..];
    apply_mask(header, offset as u64);
    header[8..12].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    let checksum = adler32_checksum(0, payload);
    header[24..28].fill(0);
    header[28..32].copy_from_slice(&checksum.to_le_bytes());
    let checksum = adler32_checksum(checksum, header);
    header[24..28].copy_from_slice(&checksum.to_le_bytes());
    apply_mask(header, offset as u64);
    data[..payload.len()].copy_from_slice(payload);
}

fn put_ac18_section_prefix(file: &mut [u8], name: &str, prefix: &[u8]) -> (usize, usize, i32) {
    use acadrust::io::dwg::compression::DwgLZ77AC18Compressor;
    let (offset, size, number, compressed) = ac18_page(file, name);
    let packed;
    let payload = if compressed && !prefix.is_empty() {
        packed = DwgLZ77AC18Compressor::new().compress(prefix, 0, prefix.len());
        &packed
    } else {
        prefix
    };
    assert!(32 + payload.len() <= size, "{name}: encoded data must fit original page");
    set_ac18_payload(file, offset, payload);
    (offset, payload.len(), number)
}

fn small_paged_source(version: DxfVersion) -> Vec<u8> {
    let mut doc = CadDocument::with_version(version);
    // Short enough for one page of this part in every format.
    doc.summary_info.title = "Title".into();
    doc.summary_info.comments = "Whole".into();
    doc.add_entity(EntityType::Circle(Circle::new())).unwrap();
    write(&doc)
}

fn assert_unavailable_section_refused(name: &str) {
    let mut source = small_paged_source(DxfVersion::AC1032);
    assert!(!section_bytes(&source, name).unwrap().is_empty());
    let info = DwgReader::from_stream(Cursor::new(&source)).read_file_header().unwrap();
    let section = info.section_descriptors.iter().find(|s| s.name == name).unwrap();
    for page in &section.pages {
        let (offset, _) = info.page_records[&i32::try_from(page.page_number).unwrap()];
        set_ac18_payload(&mut source, offset as usize, &[]);
    }
    assert!(section_bytes(&source, name).is_err(), "source {name} must not extract");
    for other in [CLASSES, HEADER, HANDLES, OBJECTS].into_iter().filter(|&other| other != name) {
        assert!(!section_bytes(&source, other).unwrap().is_empty(), "source must still supply {other}");
    }
    read_ordinary(&source);
    assert_refused(&source, ReadMode::Ordinary, "cannot extract required section", &[name]);
}

#[test]
fn missing_classes_section_is_refused() { assert_unavailable_section_refused(CLASSES); }

#[test]
fn missing_header_section_is_refused() { assert_unavailable_section_refused(HEADER); }

#[test]
fn missing_index_section_is_refused() { assert_unavailable_section_refused(HANDLES); }

#[test]
fn missing_objects_section_is_refused() { assert_unavailable_section_refused(OBJECTS); }

const HEADER_LIST_AND_INDEX: [&str; 3] = [HEADER, CLASSES, HANDLES];

/// `bytes` in the place of a part that a file has. AC1015 stores a part of
/// another length anew at the end of the file; the other containers are put
/// together anew.
fn set_part(file: &mut Vec<u8>, name: &str, bytes: &[u8]) {
    let version = DxfVersion::parse(std::str::from_utf8(&file[..6]).unwrap()).unwrap();
    if version != DxfVersion::AC1015 {
        *file = repack(file, version, &[], Some((name, bytes)));
        assert!(section_bytes(file, name).unwrap() == bytes, "{version:?} {name}");
        return;
    }
    if name == OBJECTS {
        let base = RawDrawing::read(file).base as usize;
        file[base..base + bytes.len()].copy_from_slice(bytes);
        return;
    }
    let part = HEADER_LIST_AND_INDEX.iter().position(|part| *part == name).unwrap();
    let start = file.len();
    file.extend_from_slice(bytes);
    set_locator(file, part as u8, start, bytes.len());
}

/// One format of each container: AC1015, AC1021 and the one of AC1018.
const CONTAINERS: [DxfVersion; 3] = [DxfVersion::AC1015, DxfVersion::AC1021, DxfVersion::AC1032];

/// Every file is refused by the name of the part that is at fault, with or
/// without the beginning that all names share.
fn assert_all_refused(damaged: Vec<(String, &str, Vec<u8>)>) {
    let wrong: Vec<_> = damaged.iter().filter_map(|(cause, name, source)| {
        match refusal(source, ReadMode::Ordinary, cause) {
            Ok(error) if says(&error, &[name.trim_start_matches("AcDb:")]) => None,
            Ok(error) => Some(format!("{cause}: the error does not name {name}: {error}")),
            Err(wrong) => Some(wrong),
        }
    }).collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The part comes out of the file whole, and its bytes do not decode.
fn undecodable(name: &str, spoil: impl Fn(&mut [u8])) -> Vec<(String, &str, Vec<u8>)> {
    CONTAINERS.map(|version| {
        let mut source = small_paged_source(version);
        let mut bytes = section_bytes(&source, name).unwrap();
        spoil(&mut bytes);
        set_part(&mut source, name, &bytes);
        assert!(section_bytes(&source, name).unwrap() == bytes);
        (format!("{version:?}, {name} that does not decode"), name, source)
    }).into()
}

#[test]
fn classes_that_do_not_decode_are_refused() {
    let damaged = undecodable(CLASSES, |classes| classes[0] ^= 1);
    for (cause, _, source) in &damaged {
        let version = DxfVersion::parse(std::str::from_utf8(&source[..6]).unwrap()).unwrap();
        let classes = section_bytes(source, CLASSES).unwrap();
        assert!(read_classes_with_encoding(&classes, version, 0, encoding_from_dwg_code_page(30)).is_err(), "{cause}");
    }
    assert_all_refused(damaged);
}

#[test]
fn an_index_that_does_not_decode_is_refused() {
    let damaged = undecodable(HANDLES, |index| index[2..14].fill(0xff));
    for (cause, _, source) in &damaged {
        assert!(index_pairs(&section_bytes(source, HANDLES).unwrap()).is_none(), "{cause}");
        assert_eq!(read_ordinary(source).entities().count(), 0, "{cause}: the ordinary read finds no record");
    }
    assert_all_refused(damaged);
}

/// Half of the part is at the end of the file, and the head states it whole.
#[test]
fn parts_that_run_past_the_end_of_an_ac1015_file_are_refused() {
    assert_all_refused(HEADER_LIST_AND_INDEX.into_iter().enumerate().map(|(part, name)| {
        let mut source = small_paged_source(DxfVersion::AC1015);
        let bytes = section_bytes(&source, name).unwrap();
        let start = source.len();
        source.extend_from_slice(&bytes[..bytes.len() / 2]);
        set_locator(&mut source, part as u8, start, bytes.len());
        assert_eq!(locator(&source, part as u8), (start, bytes.len()));
        assert!(section_bytes(&source, name).is_err(), "{name} must not extract");
        (format!("{name} past the end of the file"), name, source)
    }).collect());
}

/// Let the pages of a part of an AC1021 file be `page`.
fn set_ac21_page(file: &mut [u8], part: &str, page: i32) {
    let mut map = ac21_map(file);
    let mut at = 0;
    loop {
        let (name, place, end) = ac21_entry(&map, at);
        if name == part {
            assert!(end > place.end, "{part} has a page");
            for entry in map[place.end..end].chunks_exact_mut(56) {
                entry[16..24].copy_from_slice(&i64::from(page).to_le_bytes());
            }
            break;
        }
        at = end;
    }
    set_ac21_map(file, &map);
}

fn last_ac21_page(file: &[u8]) -> i32 {
    let info = DwgReader::from_stream(Cursor::new(file)).read_file_header().unwrap();
    *info.page_records.keys().max().unwrap()
}

#[test]
fn parts_whose_page_an_ac1021_file_does_not_have_are_refused() {
    assert_all_refused([HEADER, CLASSES, HANDLES, OBJECTS].map(|name| {
        let mut source = small_paged_source(DxfVersion::AC1021);
        let page = last_ac21_page(&source) + 1;
        set_ac21_page(&mut source, name, page);
        assert!(section_bytes(&source, name).is_err(), "{name} must not extract");
        (format!("{name} on a page that is not there"), name, source)
    }).into());
}

#[test]
fn parts_that_run_past_the_end_of_an_ac1021_file_are_refused() {
    assert_all_refused([HEADER, CLASSES, HANDLES, OBJECTS].map(|name| {
        let mut source = small_paged_source(DxfVersion::AC1021);
        // Two pages more in the list of pages: a gap, then one behind it.
        let page = last_ac21_page(&source) + 2;
        let mut pages = ac21_list(&source, Ac21List::Pages);
        let used = pages.chunks_exact(16).position(|entry| *entry == [0; 16]).unwrap_or(pages.len() / 16);
        pages.truncate(16 * used);
        for (size, number) in [(0x100_0000_i64, page - 1), (0x400, page)] {
            pages.extend(size.to_le_bytes());
            pages.extend(i64::from(number).to_le_bytes());
        }
        set_ac21_list(&mut source, Ac21List::Pages, &pages);
        assert!(!section_bytes(&source, name).unwrap().is_empty(), "a longer list of pages changes no part");
        let info = DwgReader::from_stream(Cursor::new(&source)).read_file_header().unwrap();
        assert!(info.page_records[&page].0 as usize > source.len(), "the page lies past the end of the file");
        set_ac21_page(&mut source, name, page);
        (format!("{name} past the end of the file"), name, source)
    }).into());
}

#[test]
fn index_cut_short_is_refused() {
    assert_all_refused(CONTAINERS.map(|version| {
        (format!("{version:?}, index cut short"), HANDLES, index_cut_short(version))
    }).into());
}

fn index_cut_short(version: DxfVersion) -> Vec<u8> {
    let mut source = small_paged_source(version);
    let mut index = section_bytes(&source, HANDLES).unwrap();
    let original = index_pairs(&index).unwrap();
    let chunk_len = usize::from(u16::from_be_bytes(index[..2].try_into().unwrap()));
    let mut chunk = &index[2..chunk_len];
    for _ in 0..8 {
        modular_char(&mut chunk, false).unwrap();
        modular_char(&mut chunk, true).unwrap();
    }
    let cut = chunk_len - chunk.len();
    // A valid first chunk with eight original pairs, followed by a chunk that
    // states a length of 2049, one byte more than a chunk may have, and then
    // zeros. The section itself still extracts.
    index[..2].copy_from_slice(&(cut as u16).to_be_bytes());
    let crc = acadrust::io::dwg::crc::crc16(acadrust::io::dwg::crc::CRC16_SEED, &index[..cut]);
    index[cut..cut + 2].copy_from_slice(&crc.to_be_bytes());
    index[cut + 2..].fill(0);
    index[cut + 2..cut + 4].copy_from_slice(&2049_u16.to_be_bytes());
    set_part(&mut source, HANDLES, &index);
    let damaged = section_bytes(&source, HANDLES).unwrap();
    assert_eq!(damaged, index);
    assert_eq!(index_pairs(&[&damaged[..cut + 2], &[0, 2, 0, 0]].concat()).unwrap(), original[..8]);
    assert!(index_pairs(&damaged).is_none());
    source
}

#[test]
fn a_header_that_does_not_decode_is_refused_as_before() {
    let mut source = small_paged_source(DxfVersion::AC1032);
    let mut header = section_bytes(&source, HEADER).unwrap();
    header[0] ^= 1;
    put_ac18_section_prefix(&mut source, HEADER, &header);
    assert_eq!(section_bytes(&source, HEADER).unwrap(), header);
    assert!(DwgReader::from_stream(Cursor::new(&source)).read().is_err(), "the ordinary read refuses it");
    assert_refused(&source, ReadMode::Ordinary, "header with a wrong sentinel", &["Header", "sentinel"]);
}

fn shrink_ac18_page_record(file: &mut Vec<u8>, page_number: i32, size: usize) {
    use acadrust::io::dwg::{
        checksum::{adler32_checksum, apply_magic_sequence},
        crc::crc32,
        decompressor_ac18::decompress_ac18,
    };
    let word = |bytes: &[u8], at| i32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    let mut inner: [u8; 0x6c] = file[0x80..0xec].try_into().unwrap();
    apply_magic_sequence(&mut inner);
    let old_address = u64::from_le_bytes(inner[0x54..0x5c].try_into().unwrap()) as usize + 0x100;
    let header = &file[old_address..old_address + 20];
    let payload = &file[old_address + 20..][..word(header, 8) as usize];
    let mut map = if word(header, 12) == 2 {
        decompress_ac18(payload, word(header, 4) as usize)
    } else {
        payload.to_vec()
    };
    let at = map.chunks_exact(8).position(|row| word(row, 0) == page_number).unwrap() * 8;
    let old_size = word(&map, at + 4);
    let size = i32::try_from(size).unwrap();
    assert!(size < old_size);
    map[at + 4..at + 8].copy_from_slice(&size.to_le_bytes());
    // Leave all the following pages at their original physical offsets.
    map.splice(at + 8..at + 8, (-1_i32).to_le_bytes().into_iter().chain((old_size - size).to_le_bytes()));

    let mut replacement = [0_u8; 20];
    replacement[..4].copy_from_slice(&header[..4]);
    replacement[4..8].copy_from_slice(&(map.len() as i32).to_le_bytes());
    replacement[8..12].copy_from_slice(&(map.len() as i32).to_le_bytes());
    replacement[12..16].copy_from_slice(&1_i32.to_le_bytes());
    let checksum = adler32_checksum(adler32_checksum(0, &replacement), &map);
    replacement[16..20].copy_from_slice(&checksum.to_le_bytes());
    inner[0x54..0x5c].copy_from_slice(&(file.len() as u64 - 0x100).to_le_bytes());
    inner[0x68..].fill(0);
    let crc = crc32(&inner);
    inner[0x68..].copy_from_slice(&crc.to_le_bytes());
    apply_magic_sequence(&mut inner);
    file[0x80..0xec].copy_from_slice(&inner);
    file.extend_from_slice(&replacement);
    file.extend_from_slice(&map);
}

#[test]
fn aux_header_cut_after_every_value_is_refused_in_ac18() {
    let mut source = small_paged_source(DxfVersion::AC1032);
    let aux = section_bytes(&source, AUX_HEADER).unwrap();
    assert_eq!(aux.len(), 129);
    // The six values end at byte 113 in this format. The page still
    // advertises a 129-byte section, but its codec supplies only 113.
    let (offset, packed, _) = put_ac18_section_prefix(&mut source, AUX_HEADER, &aux[..113]);
    let (_, _, _, compressed) = ac18_page(&source, AUX_HEADER);
    assert!(compressed);
    assert_eq!(acadrust::io::dwg::decompressor_ac18::decompress_ac18(&source[offset + 32..][..packed], 129), aux[..113]);
    assert_eq!(section_bytes(&source, AUX_HEADER).unwrap().len(), 129);
    assert_refused(&source, ReadMode::Ordinary, "AuxHeader ends just after its last value", &[AUX_HEADER]);
}

/// AC1015 stores its parts without pages: here the part's locator states 123
/// bytes at the end of the file, where only the first 107 of them stand.
#[test]
fn aux_header_cut_after_every_value_is_refused_in_ac15() {
    let mut source = small_paged_source(DxfVersion::AC1015);
    let aux = section_bytes(&source, AUX_HEADER).unwrap();
    assert_eq!(aux.len(), 123);
    let start = source.len();
    source.extend_from_slice(&aux[..107]);
    set_locator(&mut source, 5, start, 123);
    read_ordinary(&source);
    assert_refused(&source, ReadMode::Ordinary, "AuxHeader runs past the end of the file", &[AUX_HEADER]);
}

fn bad_ac18_checksum(name: &str) -> Vec<u8> {
    let mut source = small_paged_source(DxfVersion::AC1032);
    let before = section_bytes(&source, name).unwrap();
    let (offset, _, _, _) = ac18_page(&source, name);
    source[offset + 24] ^= 1;
    assert_eq!(section_bytes(&source, name).unwrap(), before, "only the checked header checksum changed");
    source
}

// No such case for AC1021, whose data pages the reader takes without checking
// a checksum, nor for AC1015, where no checksum covers these bytes.
#[test]
fn aux_header_with_bad_checked_checksum_is_refused() {
    assert_refused(&bad_ac18_checksum(AUX_HEADER), ReadMode::Ordinary, "bad AuxHeader checksum", &[AUX_HEADER]);
}

#[test]
fn summary_with_bad_checked_checksum_is_refused() {
    assert_refused(&bad_ac18_checksum(SUMMARY), ReadMode::Ordinary, "bad SummaryInfo checksum", &[SUMMARY]);
}

#[test]
fn summary_page_claiming_bytes_past_its_page_record_is_refused() {
    let mut source = small_paged_source(DxfVersion::AC1032);
    let original = section_bytes(&source, SUMMARY).unwrap();
    let (offset, packed, number) = put_ac18_section_prefix(&mut source, SUMMARY, &original);
    let new_size = 32 + packed / 2;
    shrink_ac18_page_record(&mut source, number, new_size);
    assert_eq!(ac18_page(&source, SUMMARY).0, offset);
    assert_eq!(ac18_page(&source, SUMMARY).1, new_size, "record supplies only half the encoded byte count");
    assert_eq!(section_bytes(&source, SUMMARY).unwrap(), original, "ordinary extraction reads beyond this page's record");
    assert_refused(&source, ReadMode::Ordinary, "SummaryInfo page extends past its record", &[SUMMARY]);
}

fn put_short_ac21_page(file: &mut [u8], name: &str, supplied: &[u8]) {
    use acadrust::io::dwg::reed_solomon::reed_solomon_encode_compact;
    let mut reader = DwgReader::from_stream(Cursor::new(&*file));
    let info = reader.read_file_header().unwrap();
    let section = info.section_descriptors.iter().find(|s| s.name == name).unwrap();
    let [page] = section.pages.as_slice() else { panic!("{name} needs exactly one page") };
    let (offset, size) = info.page_records[&(page.page_number as i32)];
    let (start, size) = (0x480 + offset as usize, size as usize);
    let stored = reed_solomon_encode_compact(supplied, 251);
    assert!(supplied.len() <= 251 && stored.len() <= size);
    file[start..start + size].fill(0xa5);
    file[start..start + stored.len()].copy_from_slice(&stored);

    let mut map = ac21_map(file);
    let name: Vec<_> = name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    let offset = map.windows(name.len()).position(|window| window == name).unwrap();
    // Mark the page as stored, with fewer payload bytes than the unchanged
    // decompressed byte count. The parity bytes cannot supply the missing tail.
    map[offset - 16..offset - 8].copy_from_slice(&1_u64.to_le_bytes());
    let page = offset + name.len();
    map[page + 32..page + 40].copy_from_slice(&(supplied.len() as u64).to_le_bytes());
    set_ac21_map(file, &map);
}

fn short_ac21_section(name: &str, supplied: usize) -> Vec<u8> {
    let mut file = small_paged_source(DxfVersion::AC1021);
    let bytes = section_bytes(&file, name).unwrap();
    assert!(bytes.len() > supplied);
    put_short_ac21_page(&mut file, name, &bytes[..supplied]);
    let mut reader = DwgReader::from_stream(Cursor::new(&file));
    let info = reader.read_file_header().unwrap();
    let section = info.section_descriptors.iter().find(|s| s.name == name).unwrap();
    assert_eq!(section.encoding, 1);
    assert_eq!(section.pages[0].compressed_size, supplied as u64);
    assert!(section.pages[0].decompressed_size > supplied as u64);
    let extracted = section_bytes(&file, name).unwrap();
    assert_eq!(extracted.len(), bytes.len());
    assert_eq!(extracted[..supplied], bytes[..supplied]);
    file
}

#[test]
fn aux_header_cut_after_every_value_is_refused_in_ac21() {
    // In AC1021 the six values end at byte 107.
    let source = short_ac21_section(AUX_HEADER, 107);
    assert_refused(&source, ReadMode::Ordinary, "AuxHeader ends just after its last value", &[AUX_HEADER]);
}

#[test]
fn summary_page_with_invented_tail_is_refused_in_ac21() {
    let source = short_ac21_section(SUMMARY, 40);
    assert_refused(&source, ReadMode::Ordinary, "SummaryInfo claims an unsupplied tail", &[SUMMARY]);
}

fn add_masked_definition(doc: &mut CadDocument, name: &str, text: &str) -> u64 {
    let mut block = BlockRecord::new(name);
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).unwrap();

    let mut def = AttributeDefinition::new(name.into(), "Note".into(), text.into());
    def.common.owner_handle = owner;
    def.insertion_point = Vector3::new(2.0, 3.0, 0.0);
    def.height = 2.5;
    make_masked(&mut def, text);
    doc.add_entity(EntityType::AttributeDefinition(def)).unwrap().value()
}

/// Let a definition hold `text` of two lines, with a mask behind it.
fn make_masked(def: &mut AttributeDefinition, text: &str) {
    def.is_multiline = true;
    def.mtext_flag = MTextFlag::ConstantMultiLine;
    def.line_count = 2;
    let mut mtext = MText::with_value(text, def.insertion_point);
    mtext.height = 2.5;
    mtext.rectangle_width = 25.0;
    mtext.background_fill_flags = 3;
    mtext.background_scale = 1.2;
    def.embedded_mtext = Some(Box::new(mtext));
}

fn assert_masked_attribute(raw: &RawDrawing, handle: u64, text: &str) -> Inventory {
    let (code, mut frame) = raw.record(handle);
    assert_eq!(fixed_type_name(code), Some("ATTDEF"));
    let common = raw.objects.read_common_entity_data(&mut frame, code);
    let dict = common.xdictionary_handle.unwrap_or_else(|| panic!("ATTDEF {handle:X} is not split into its lines"));
    let links = raw.dictionary(dict);
    let record = links["ACAD_MLATT"];
    let entries = raw.xrecord(record);
    assert!(entries.contains(&XRecordEntry::string(1, text)), "ATTDEF {handle:X} ACAD_MLATT {record:X}: multiline text");
    assert!(entries.contains(&XRecordEntry::int32(90, 3)), "ATTDEF {handle:X} ACAD_MLATT {record:X}: mask flags");
    assert!(entries.contains(&XRecordEntry::double(45, 1.2)), "ATTDEF {handle:X} ACAD_MLATT {record:X}: mask scale");
    let mut handles = vec![handle, dict, record, links["ACAD_XREC_ROUNDTRIP"]];
    let later: Vec<_> = entries.iter().filter(|e| e.code == 340).filter_map(|e| e.value.as_handle()).collect();
    assert_eq!(later.len(), 1, "ATTDEF {handle:X} has two lines");
    for h in later {
        let (code, mut frame) = raw.record(h.value());
        assert_eq!(fixed_type_name(code), Some("ATTDEF"));
        let line = raw.objects.read_common_entity_data(&mut frame, code);
        handles.extend([h.value(), line.xdictionary_handle.unwrap()]);
    }
    raw.inventory().into_iter().filter(|(h, _)| handles.contains(h)).collect()
}

#[test]
fn a_new_multiline_definition_is_split_beside_the_stored_ones() {
    let mut doc = read_as_stored(ANNOTATIVE, ReadMode::Ordinary).expect("read stored multiline attributes");
    let text = "Added first line\\PAdded second line";
    let added = add_masked_definition(&mut doc, "ADDED", text);
    for (_, written) in write_each_way(&doc) {
        assert_masked_attribute(&RawDrawing::read(&written), added, text);
    }
}

#[test]
fn source_multiline_carriers_keep_handles_when_a_new_masked_attribute_is_added() {
    let handles = [0x320, 0x48c, 0x48d];
    let select = |raw: &RawDrawing| {
        raw.inventory().into_iter().filter(|(handle, _)| handles.contains(handle)).collect::<Inventory>()
    };
    let source = RawDrawing::read(ANNOTATIVE);
    assert_eq!(source.dictionary(0x320)["ACAD_XREC_ROUNDTRIP"], 0x48c);
    assert_eq!(source.dictionary(0x320)["ACAD_MLATT"], 0x48d);
    let original = select(&source);
    let mut ordinary = read_ordinary(ANNOTATIVE);
    let text = "Added first line\\PAdded second line";
    add_masked_definition(&mut ordinary, "ADDED", text);
    assert_ne!(select(&RawDrawing::read(&write(&ordinary))), original);

    let mut doc = read_as_stored(ANNOTATIVE, ReadMode::Ordinary).unwrap();
    let added = add_masked_definition(&mut doc, "ADDED", text);
    for (save, written) in write_each_way(&doc) {
        let written = RawDrawing::read(&written);
        assert_masked_attribute(&written, added, text);
        let back = select(&written);
        assert!(back == original, "{save}, multiline carriers: {}", difference(&original, &back));
    }
}

/// A record that the file held is changed before the save. It is prepared for
/// its format as after an ordinary read, which `prepared` looks at, and every
/// other record of the file stays: only those of `gone` are taken out, and
/// only records of the kinds `new` come in.
fn check_changed_record(
    source: &[u8],
    change: impl Fn(&mut CadDocument),
    prepared: impl Fn(&str, &[u8]),
    gone: &[u64],
    new: &[&str],
) {
    let mut ordinary = read_ordinary(source);
    change(&mut ordinary);
    for (save, written) in write_each_way(&ordinary) {
        prepared(&format!("ordinary read, {save}"), &written);
    }
    let mut untouched = RawDrawing::read(source).inventory();
    for handle in gone {
        untouched.remove(handle).expect("a record of the source");
    }
    let mut stored = read_as_stored(source, ReadMode::Ordinary).unwrap();
    change(&mut stored);
    for (save, written) in write_each_way(&stored) {
        prepared(&format!("stored read, {save}"), &written);
        let (kept, added): (Inventory, Inventory) = RawDrawing::read(&written).inventory().into_iter()
            .partition(|(handle, _)| untouched.contains_key(handle));
        assert!(kept == untouched, "{save}, beside the changed record: {}", difference(&untouched, &kept));
        let mut kinds: Vec<_> = added.values().map(|kind| kind.split('/').next().unwrap()).collect();
        kinds.sort_unstable();
        assert_eq!(kinds, new, "{save}: records that the source does not hold: {added:X?}");
    }
}

#[test]
fn a_stored_attribute_made_multiline_is_split_beside_an_untouched_one() {
    let text = "Changed first line\\PChanged second line";
    let mut doc = CadDocument::with_version(DxfVersion::AC1021);
    let untouched = add_masked_definition(&mut doc, "UNTOUCHED", "Source first line\\PSource second line");
    let mut single = AttributeDefinition::new("CHANGED".into(), "Prompt".into(), "One line".into());
    single.height = 2.5;
    let handle = doc.add_entity(EntityType::AttributeDefinition(single)).unwrap();
    let source = write(&doc);
    let raw = RawDrawing::read(&source);
    assert_masked_attribute(&raw, untouched, "Source first line\\PSource second line");
    let (code, mut frame) = raw.record(handle.value());
    assert_eq!(raw.objects.read_common_entity_data(&mut frame, code).xdictionary_handle.unwrap_or(0), 0);
    assert_ordinary_rewrite_differs(&source);
    check_changed_record(
        &source,
        |doc| {
            let Some(EntityType::AttributeDefinition(definition)) = doc.get_entity_mut(handle) else {
                panic!("the source's attribute definition")
            };
            definition.default_value = text.into();
            make_masked(definition, text);
        },
        |way, written| {
            let own = assert_masked_attribute(&RawDrawing::read(written), handle.value(), text);
            assert!(own.len() > 4, "{way}: {own:X?}");
        },
        &[],
        &["ATTDEF", "DICTIONARY", "DICTIONARY", "XRECORD", "XRECORD"],
    );
}

/// The attribute of a block reference that the file held, made multiline by
/// the caller, is split into its lines after either way of reading. It is so
/// already, and stays so: the library looks at references and at definitions
/// apart, and a reader of the stored form could pass over the ones it read.
#[test]
fn a_stored_attribute_of_a_reference_made_multiline_is_split() {
    let source = structured_source(DxfVersion::AC1021);
    let text = "Changed first line\\PChanged second line";
    let stored = read_as_stored(&source, ReadMode::Ordinary).unwrap();
    for (way, mut doc) in [("ordinary", read_ordinary(&source)), ("stored", stored)] {
        let Some(EntityType::Insert(insert)) = doc.get_entity_mut(Handle::new(INSERT)) else {
            panic!("the source's block reference")
        };
        let attribute = &mut insert.attributes[0];
        attribute.value = text.into();
        attribute.is_multiline = true;
        attribute.mtext_flag = MTextFlag::MultiLine;
        let mut mtext = MText::with_value(text, attribute.insertion_point);
        mtext.height = 2.5;
        attribute.embedded_mtext = Some(Box::new(mtext));
        let raw = RawDrawing::read(&write(&doc));
        let (code, mut frame) = raw.record(ATTRIBUTE);
        let dictionary = raw.objects.read_common_entity_data(&mut frame, code).xdictionary_handle;
        let split = dictionary.filter(|handle| *handle != 0)
            .is_some_and(|handle| raw.dictionary(handle).contains_key("ACAD_MLATT"));
        assert!(split, "{way} read: ATTRIB {ATTRIBUTE:X} is not split into its lines");
    }
}

#[test]
fn a_multiline_definition_keeps_its_lines_records_and_dictionaries() {
    let text = "Source first line\\PSource second line";
    for version in [DxfVersion::AC1018, DxfVersion::AC1021, DxfVersion::AC1027] {
        let mut doc = CadDocument::with_version(version);
        let handle = add_masked_definition(&mut doc, "SOURCE", text);
        let source = write(&doc);
        assert_masked_attribute(&RawDrawing::read(&source), handle, text);
        assert_ordinary_rewrite_differs(&source);
        check_index_is_kept(&source);
        assert_masked_attribute(&RawDrawing::read(&rewrite_stored(&source)), handle, text);
    }
}

/// The lines of a multiline attribute of a block reference, each with a
/// dictionary of its own that holds data of its own.
#[test]
fn lines_of_a_multiline_attribute_keep_their_own_dictionaries() {
    let mut doc = CadDocument::with_version(DxfVersion::AC1024);
    let mut block = BlockRecord::new("Tagged");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    doc.block_records.add(block).unwrap();
    let lines = [("NOTE", "first"), ("NOTE_002", "second")].map(|(tag, text)| {
        let mut line = AttributeEntity::simple(tag, text);
        line.common.handle = doc.allocate_handle();
        line
    });
    let handles = lines.each_ref().map(|line| line.common.handle);
    let mut insert = Insert::new("Tagged", Vector3::ZERO);
    insert.attributes.extend(lines);
    let insert = doc.add_entity(EntityType::Insert(insert)).unwrap();
    let mut held = Vec::new();
    for (n, line) in handles.into_iter().enumerate() {
        let mut dictionary = Dictionary::new();
        dictionary.handle = doc.allocate_handle();
        dictionary.owner = line;
        dictionary.hard_owner = true;
        let mut data = XRecord::named("LINE_DATA");
        data.handle = doc.allocate_handle();
        data.owner = dictionary.handle;
        data.entries = vec![XRecordEntry::string(1, format!("line {}", n + 1))];
        dictionary.add_entry("LINE_DATA", data.handle);
        held.push((line.value(), dictionary.handle.value(), data.handle.value()));
        doc.objects.insert(data.handle, ObjectType::XRecord(data));
        if n == 0 {
            let mut lines = XRecord::named("ACAD_MLATT");
            lines.handle = doc.allocate_handle();
            lines.owner = dictionary.handle;
            lines.entries = vec![
                XRecordEntry::int16(70, 2),
                XRecordEntry::int16(70, 0),
                XRecordEntry::int16(70, 1),
                XRecordEntry::handle(340, handles[1]),
                XRecordEntry::double(40, 1.0),
                XRecordEntry::string(2, "NOTE"),
                XRecordEntry::string(1, "Embedded Object"),
                XRecordEntry::point3d(10, 0.0, 0.0, 0.0),
                XRecordEntry::double(40, 3.0),
                XRecordEntry::double(41, 0.0),
                XRecordEntry::double(46, 0.0),
                XRecordEntry::int16(71, 1),
                XRecordEntry::int16(72, 5),
                XRecordEntry::string(1, "first\\Psecond"),
            ];
            dictionary.add_entry("ACAD_MLATT", lines.handle);
            doc.objects.insert(lines.handle, ObjectType::XRecord(lines));
        }
        let Some(EntityType::Insert(insert)) = doc.get_entity_mut(insert) else { panic!("no INSERT") };
        insert.attributes[n].common.xdictionary_handle = Some(dictionary.handle);
        doc.objects.insert(dictionary.handle, ObjectType::Dictionary(dictionary));
    }
    let source = write(&doc);
    let assert_held = |bytes: &[u8]| {
        let raw = RawDrawing::read(bytes);
        for (n, &(line, dictionary, data)) in held.iter().enumerate() {
            let (code, mut frame) = raw.record(line);
            assert_eq!(fixed_type_name(code), Some("ATTRIB"), "{line:X}");
            let common = raw.objects.read_common_entity_data(&mut frame, code);
            assert_eq!(common.xdictionary_handle, Some(dictionary), "ATTRIB {line:X}");
            assert_eq!(raw.dictionary(dictionary)["LINE_DATA"], data);
            assert_eq!(raw.xrecord(data), [XRecordEntry::string(1, format!("line {}", n + 1))]);
        }
        assert!(raw.dictionary(held[0].1).contains_key("ACAD_MLATT"));
    };
    assert_held(&source);
    assert_ordinary_rewrite_differs(&source);
    check_index_is_kept(&source);
    assert_held(&rewrite_stored(&source));
}

fn authored_viewport_only(doc: &mut CadDocument, name: &str, id: i16) -> (u64, u64, u64) {
    use acadrust::entities::Viewport;
    doc.add_layout(name).unwrap();
    let (layout, block) = doc.objects.iter().find_map(|(&h, object)| match object {
        ObjectType::Layout(layout) if layout.name == name => Some((h, layout.block_record)),
        _ => None,
    }).unwrap();
    let previous = doc.block_records.iter().find(|record| record.handle == block).unwrap().entity_handles.clone();
    assert_eq!(previous.len(), 1, "new layout's overall viewport");
    doc.remove_entity(previous[0]);
    let mut viewport = Viewport::new();
    viewport.id = id;
    viewport.center = Vector3::new(100.0, 100.0, 0.0);
    viewport.width = 150.0;
    viewport.height = 100.0;
    let authored = doc.add_entity_to_layout(EntityType::Viewport(Box::new(viewport)), name).unwrap();
    let Some(ObjectType::Layout(layout_obj)) = doc.objects.get_mut(&layout) else { panic!("missing layout") };
    layout_obj.viewport = Handle::NULL;
    layout_obj.viewports.clear();
    layout_obj.min_limits = (0.0, 0.0);
    layout_obj.max_limits = (420.0, 297.0);
    let record = doc.block_records.iter().find(|record| record.handle == block).unwrap();
    assert_eq!(record.entity_handles, [authored], "authored viewport is the only member");
    assert!(matches!(doc.get_entity(authored), Some(EntityType::Viewport(v)) if v.id == id && v.width == 150.0));
    (layout.value(), block.value(), authored.value())
}

fn raw_layout_viewports(raw: &RawDrawing, layout_handle: u64, block_handle: u64) -> (u64, Vec<u64>, Inventory) {
    let (code, mut frame) = raw.record(layout_handle);
    raw.objects.read_common_non_entity_data(&mut frame, code);
    let layout = read_layout(&mut frame, raw.dwg_version());
    assert_eq!(layout.block_record_handle, block_handle);
    let (code, mut frame) = raw.record(block_handle);
    raw.objects.read_common_non_entity_data(&mut frame, code);
    let block = read_block_header(&mut frame, raw.dwg_version());
    let viewports = raw.inventory().into_iter().filter(|(h, kind)| {
        kind == "VIEWPORT" && block.entity_handles.contains(h)
    }).collect();
    (layout.viewport_handle, layout.viewport_handles, viewports)
}

#[test]
fn a_layout_whose_overall_viewport_is_taken_out_gets_another_beside_an_untouched_layout() {
    use acadrust::entities::Viewport;
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    authored_viewport_only(&mut doc, "Untouched", 0);
    let layout = doc.add_layout("Changed").unwrap().value();
    let mut viewport = Viewport::new();
    (viewport.id, viewport.width, viewport.height) = (2, 150.0, 100.0);
    let authored = doc.add_entity_to_layout(EntityType::Viewport(Box::new(viewport)), "Changed").unwrap().value();
    let block = doc.block_records.iter().find(|record| record.entity_handles.contains(&Handle::new(authored)))
        .unwrap().handle.value();
    let source = write(&doc);
    let raw = RawDrawing::read(&source);
    let (_, _, held) = raw_layout_viewports(&raw, layout, block);
    let overall = *held.keys().find(|handle| **handle != authored).expect("the layout's overall viewport");
    assert_eq!(held.len(), 2);
    assert_ordinary_rewrite_differs(&source);
    check_changed_record(
        &source,
        |doc| { doc.remove_entity(Handle::new(overall)).expect("the overall viewport"); },
        |way, written| {
            let (_, _, viewports) = raw_layout_viewports(&RawDrawing::read(written), layout, block);
            assert!(viewports.contains_key(&authored) && !viewports.contains_key(&overall), "{way}: {viewports:X?}");
            assert_eq!(viewports.len(), 2, "{way}: the layout has no overall viewport of its own: {viewports:X?}");
        },
        &[overall],
        &["VIEWPORT"],
    );
}

#[test]
fn a_stored_layout_that_is_changed_gets_its_overall_viewport_beside_an_untouched_one() {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let (untouched, untouched_block, only) = authored_viewport_only(&mut doc, "Untouched", 0);
    let (layout, block, authored) = authored_viewport_only(&mut doc, "Changed", 0);
    let source = write(&doc);
    let raw = RawDrawing::read(&source);
    for (layout, block, own) in [(untouched, untouched_block, only), (layout, block, authored)] {
        let (_, _, held) = raw_layout_viewports(&raw, layout, block);
        assert_eq!(held.into_keys().collect::<Vec<_>>(), [own]);
    }
    assert_ordinary_rewrite_differs(&source);
    check_changed_record(
        &source,
        |doc| {
            let Some(ObjectType::Layout(layout)) = doc.objects.get_mut(&Handle::new(layout)) else { panic!("layout") };
            layout.max_limits = (210.0, 148.0);
            let Some(EntityType::Viewport(viewport)) = doc.get_entity_mut(Handle::new(authored)) else {
                panic!("viewport")
            };
            viewport.width = 90.0;
        },
        |way, written| {
            let raw = RawDrawing::read(written);
            let (_, _, viewports) = raw_layout_viewports(&raw, layout, block);
            assert_eq!(viewport_dimensions(&raw, authored), (90.0, 100.0), "{way}");
            let others: Vec<_> = viewports.into_keys().filter(|handle| *handle != authored).collect();
            assert_eq!(others.len(), 1, "{way}: the changed layout gets one overall viewport: {others:X?}");
            assert_eq!(viewport_dimensions(&raw, others[0]), (210.0, 148.0), "{way}");
        },
        &[],
        &["VIEWPORT"],
    );
}

fn viewport_dimensions(raw: &RawDrawing, h: u64) -> (f64, f64) {
    let (code, mut frame) = raw.record(h);
    assert_eq!(fixed_type_name(code), Some("VIEWPORT"));
    raw.objects.read_common_entity_data(&mut frame, code);
    let viewport = read_viewport(&mut frame, raw.dwg_version(), raw.version);
    (viewport.width, viewport.height)
}

#[test]
fn source_layout_without_overall_viewport_does_not_get_one_but_new_layout_does() {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    // An unnumbered viewport bypasses the writer's repair. The raw layout
    // still has a null active viewport and an empty viewport list.
    let (layout, block, authored) = authored_viewport_only(&mut doc, "Unopened", 0);
    let source = write(&doc);
    let raw = RawDrawing::read(&source);
    let (active, listed, original) = raw_layout_viewports(&raw, layout, block);
    assert_eq!(active, 0);
    assert!(listed.is_empty());
    assert_eq!(original.keys().copied().collect::<Vec<_>>(), [authored]);
    assert_eq!(viewport_dimensions(&raw, authored), (150.0, 100.0));

    let ordinary = RawDrawing::read(&rewrite_ordinary(&source));
    let (_, _, ordinary_viewports) = raw_layout_viewports(&ordinary, layout, block);
    assert_eq!(ordinary_viewports.len(), 2, "ordinary rewrite adds an overall viewport");

    let mut doc = read_as_stored(&source, ReadMode::Ordinary).unwrap();
    let (new_layout, new_block, new_authored) = authored_viewport_only(&mut doc, "Added", 3);
    let written = RawDrawing::read(&write(&doc));
    let (overall, _, new_viewports) = raw_layout_viewports(&written, new_layout, new_block);
    assert_ne!(overall, new_authored);
    assert!(new_viewports.contains_key(&overall), "new layout must get its own overall viewport");
    assert_eq!(viewport_dimensions(&written, overall), (420.0, 297.0));
    assert_eq!(viewport_dimensions(&written, new_authored), (150.0, 100.0));
    let (_, _, back) = raw_layout_viewports(&written, layout, block);
    assert!(back == original, "source layout {layout:X}: {}", difference(&original, &back));
    check_index_is_kept(&source);
}

const STYLE_ROUNDTRIP: &str = "ACAD_XREC_ROUNDTRIP";
const CELL_STYLE_MAP: &str = "ACAD_ROUNDTRIP_2008_TABLESTYLE_CELLSTYLEMAP";

/// A visual style with an older round-trip record, with the property list of
/// the newer formats, or with both.
fn add_visual_style(doc: &mut CadDocument, name: &str, record: bool, properties: bool) -> u64 {
    use acadrust::objects::{VisualStyle, VisualStyleProperty, VisualStylePropertyValue};
    let mut style = VisualStyle::new();
    style.handle = doc.allocate_handle();
    style.owner = doc.header.named_objects_dict_handle;
    style.description = name.into();
    if properties {
        style.properties = vec![VisualStyleProperty { value: VisualStylePropertyValue::Long(1), enabled: 1 }; 58];
        style.restored_from_roundtrip = record;
    }
    let handle = style.handle;
    doc.objects.insert(handle, ObjectType::VisualStyle(style));
    if record {
        let record = doc.ensure_xrecord(handle, STYLE_ROUNDTRIP);
        let dictionary = doc.extension_dictionary_handle(handle);
        let Some(ObjectType::VisualStyle(style)) = doc.objects.get_mut(&handle) else {
            panic!("expected the visual style just added")
        };
        style.xdictionary_handle = dictionary;
        let Some(ObjectType::XRecord(record)) = doc.objects.get_mut(&record) else {
            panic!("expected the style's round-trip record")
        };
        record.entries = vec![XRecordEntry::string(102, "RTVSPropertyOp0"), XRecordEntry::int16(70, 1)];
    }
    handle.value()
}

/// A table style with a map of its cell styles in its dictionary, as an older
/// format keeps them, with the cell styles in itself, or with both.
fn add_table_style(doc: &mut CadDocument, name: &str, record: bool, own: bool) -> u64 {
    use acadrust::objects::{CellStyleMap, DataObject, DataObjectData, NamedTableCellStyle, TableStyle};
    let mut style = TableStyle::new(name);
    style.handle = doc.allocate_handle();
    style.owner_handle = doc.header.named_objects_dict_handle;
    let handle = style.handle;
    let cell = NamedTableCellStyle { id: 7, name: "Marked cell".into(), ..Default::default() };
    if own {
        style.modern_overrides.push((cell.id, cell.clone()));
    }
    doc.objects.insert(handle, ObjectType::TableStyle(Box::new(style)));
    if record {
        if !doc.classes.contains("CELLSTYLEMAP") {
            doc.classes.add_or_update(DxfClass::new("CELLSTYLEMAP", "AcDbCellStyleMap"));
        }
        let dictionary = doc.ensure_extension_dictionary(handle);
        let mut map = DataObject::new(DataObjectData::CellStyleMap(CellStyleMap { cells: vec![cell] }));
        map.handle = doc.allocate_handle();
        map.owner = dictionary;
        map.reactors = vec![dictionary];
        let map_handle = map.handle;
        doc.objects.insert(map_handle, ObjectType::DataObject(map));
        let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&dictionary) else {
            panic!("expected the style's extension dictionary")
        };
        entries.add_entry(CELL_STYLE_MAP, map_handle);
    }
    handle.value()
}

fn style_record(raw: &RawDrawing, owner: u64, key: &str) -> Option<u64> {
    let (code, mut frame) = raw.record(owner);
    let dict = raw.objects.read_common_non_entity_data(&mut frame, code).xdictionary_handle?;
    raw.dictionary(dict).get(key).copied()
}

type AddStyle = fn(&mut CadDocument, &str, bool, bool) -> u64;

/// The source's style and its older record stay, while a style that a caller
/// adds after the read is prepared in the same save: its older record is
/// folded into it from AC1024 on, and made for it before.
fn check_styles(version: DxfVersion, add: AddStyle, key: &str) {
    let mut doc = CadDocument::with_version(version);
    let style = add(&mut doc, "Source", true, false);
    let source = write(&doc);
    let raw = RawDrawing::read(&source);
    let record = style_record(&raw, style, key).expect("the source's style has the older record");
    let original = raw.inventory();
    let newer = version >= DxfVersion::AC1024;

    let ordinary = read_ordinary(&source);
    let stored = read_as_stored(&source, ReadMode::Ordinary).unwrap();
    let [_, written] = [("ordinary", ordinary), ("stored", stored)].map(|(way, mut doc)| {
        let added = add(&mut doc, "Added", newer, true);
        let written = RawDrawing::read(&write(&doc));
        assert_eq!(
            style_record(&written, added, key).is_some(), !newer,
            "{version:?}, {way} read: {key} of the added style {added:X}"
        );
        written
    });
    let after = written.inventory();
    let kept: Inventory = after.iter().filter(|(h, _)| original.contains_key(h))
        .map(|(h, kind)| (*h, kind.clone())).collect();
    assert!(kept == original, "{version:?} beside an added style: {}", difference(&original, &kept));
    assert_eq!(style_record(&written, style, key), Some(record), "{version:?}: {key} of style {style:X}");
    check_index_is_kept(&source);
}

/// The library restores a visual style only where its format stores the
/// older form, and there the same format keeps the record.
#[test]
fn visual_styles_keep_their_older_record_beside_an_added_style() {
    check_styles(DxfVersion::AC1021, add_visual_style, STYLE_ROUNDTRIP);
    check_styles(DxfVersion::AC1032, add_visual_style, STYLE_ROUNDTRIP);
}

#[test]
fn table_styles_before_ac1024_keep_their_older_record_beside_an_added_style() {
    check_styles(DxfVersion::AC1021, add_table_style, CELL_STYLE_MAP);
}

#[test]
fn table_styles_from_ac1024_on_keep_their_older_record_beside_an_added_style() {
    for version in [DxfVersion::AC1024, DxfVersion::AC1032] {
        let mut doc = CadDocument::with_version(version);
        let style = add_table_style(&mut doc, "Source", true, false);
        let source = write(&doc);
        assert!(style_record(&RawDrawing::read(&source), style, CELL_STYLE_MAP).is_some());
        let ordinary = RawDrawing::read(&rewrite_ordinary(&source));
        assert_eq!(style_record(&ordinary, style, CELL_STYLE_MAP), None, "{version:?}: folded and deleted");
        check_styles(version, add_table_style, CELL_STYLE_MAP);
    }
}

#[test]
fn a_table_style_whose_cell_styles_are_changed_gives_up_its_older_map_beside_an_untouched_one() {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let untouched = add_table_style(&mut doc, "Untouched", true, false);
    let changed = add_table_style(&mut doc, "Changed", true, false);
    let source = write(&doc);
    let raw = RawDrawing::read(&source);
    let map = |style: u64| {
        let (code, mut frame) = raw.record(style);
        let common = raw.objects.read_common_non_entity_data(&mut frame, code);
        raw.dictionary(common.xdictionary_handle.unwrap())[CELL_STYLE_MAP]
    };
    let own = map(changed);
    assert_ne!(own, map(untouched));
    check_changed_record(
        &source,
        |doc| {
            // The cell styles of another style, under a name of their own.
            let other = add_table_style(doc, "Other", false, true);
            let Some(ObjectType::TableStyle(other)) = doc.objects.remove(&Handle::new(other)) else { panic!("style") };
            let mut styles = other.modern_overrides;
            assert!(!styles.is_empty());
            styles[0].1.name = "Changed cell".into();
            let Some(ObjectType::TableStyle(style)) = doc.objects.get_mut(&Handle::new(changed)) else { panic!("style") };
            style.modern_overrides = styles;
        },
        |way, written| {
            assert_eq!(style_record(&RawDrawing::read(written), changed, CELL_STYLE_MAP), None, "{way}: the older map");
            let back = read_ordinary(written);
            assert!(matches!(back.objects.get(&Handle::new(changed)), Some(ObjectType::TableStyle(style))
                if style.modern_overrides.iter().any(|(_, cell)| cell.name == "Changed cell")), "{way}: the cell style");
        },
        &[own],
        &[],
    );
}

/// A table style that holds its cell styles itself, as AC1024 and later store
/// them, with the older map still beside it. The library's writer deletes
/// that map even where the reader restored nothing from it, so the style is
/// put into the source as the bytes of its record.
#[test]
fn a_table_style_with_its_own_cell_styles_keeps_the_older_record_beside_them() {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let style = add_table_style(&mut doc, "Source", true, true);
    let (_, record) = RawDrawing::read(&write(&doc)).record(style);
    doc.dwg_source_version = Some(doc.version);
    doc.objects.insert(Handle::new(style), ObjectType::Unknown {
        type_name: "TABLESTYLE".into(),
        handle: Handle::new(style),
        owner: doc.header.named_objects_dict_handle,
        raw_dxf_codes: None,
        raw_dwg_data: Some(record.raw_merged_data()),
        raw_dwg_handle_bits: record.get_handle_bits(),
        raw_dwg_version: Some(doc.version),
    });
    let source = write(&doc);
    let raw = RawDrawing::read(&source);
    assert!(raw.inventory()[&style].starts_with("TABLESTYLE"));
    assert!(style_record(&raw, style, CELL_STYLE_MAP).is_some(), "the older map is in the source");
    let ordinary = read_ordinary(&source);
    assert!(
        matches!(ordinary.objects.get(&Handle::new(style)), Some(ObjectType::TableStyle(style))
            if style.modern_overrides.iter().any(|(_, cell)| cell.name == "Marked cell")),
        "the style itself holds the cell style"
    );
    assert_eq!(style_record(&RawDrawing::read(&write(&ordinary)), style, CELL_STYLE_MAP), None);
    check_index_is_kept(&source);
}

/// The library's own name for the dictionary of a later line of a multiline
/// attribute, here in a file that is read: its writer drops such entries, so
/// the dictionary that holds one is put into the source bit by bit.
#[test]
fn a_dictionary_of_a_later_line_is_kept_where_the_file_holds_it() {
    let mut doc = CadDocument::with_version(DxfVersion::AC1024);
    doc.dwg_source_version = Some(doc.version);
    let mut data = XRecord::named("LINE_DATA");
    data.handle = doc.allocate_handle();
    data.owner = Handle::new(RAW_HANDLE);
    data.entries = vec![XRecordEntry::string(1, "data of the second line")];
    let line = data.handle;
    doc.objects.insert(line, ObjectType::XRecord(data));
    let record = raw_record(&doc, 42, false, 0, |w| {
        w.write_bit_long(1);
        w.write_bit_short(1);
        w.write_byte(1);
        w.write_variable_text("ACAD_MLATT_LINE_1");
        w.write_handle(DwgReferenceType::SoftOwnership, line.value());
    });
    let source = record.write_into(doc, "DICTIONARY", false);
    let raw = RawDrawing::read(&source);
    assert_eq!(raw.dictionary(record.handle), BTreeMap::from([("ACAD_MLATT_LINE_1".to_owned(), line.value())]));
    assert_eq!(raw.inventory()[&line.value()], "XRECORD");
    assert_ordinary_rewrite_differs(&source);
    check_index_is_kept(&source);
    let back = RawDrawing::read(&rewrite_stored(&source)).dictionary(record.handle);
    assert_eq!(back, raw.dictionary(record.handle));
}

/// In AC1018 the library writes a second record beside a map it restored.
#[test]
fn a_table_style_of_ac1018_gets_no_record_its_file_does_not_hold() {
    let mut doc = CadDocument::with_version(DxfVersion::AC1018);
    let style = add_table_style(&mut doc, "Source", true, false);
    let source = write(&doc);
    let raw = RawDrawing::read(&source);
    assert!(style_record(&raw, style, CELL_STYLE_MAP).is_some());
    assert_eq!(style_record(&raw, style, STYLE_ROUNDTRIP), None);
    assert!(style_record(&RawDrawing::read(&rewrite_ordinary(&source)), style, STYLE_ROUNDTRIP).is_some());
    check_index_is_kept(&source);
}

/// A record written bit by bit, so that its body can be one that the library
/// does not write itself.
struct RawRecord {
    version: DxfVersion,
    code: i16,
    handle: u64,
    bytes: Vec<u8>,
    handle_bits: i64,
}

const RAW_HANDLE: u64 = 0x61000;
const RAW_CLASS: i16 = 900;

fn raw_record(
    doc: &CadDocument,
    code: i16,
    entity: bool,
    reactors: i32,
    body: impl FnOnce(&mut DwgMergedWriter),
) -> RawRecord {
    raw_record_with_data(doc, code, entity, reactors, &[], body)
}

/// The same with extended data, by application and bytes.
fn raw_record_with_data(
    doc: &CadDocument,
    code: i16,
    entity: bool,
    reactors: i32,
    data: &[(u64, Vec<u8>)],
    body: impl FnOnce(&mut DwgMergedWriter),
) -> RawRecord {
    let version = doc.version;
    let mut w = DwgMergedWriter::new(DwgVersion::from_dxf_version(version).unwrap(), version);
    w.write_object_type(code);
    if (DxfVersion::AC1015..DxfVersion::AC1024).contains(&version) {
        w.save_position_for_size();
    }
    w.main_mut().write_handle_undefined(RAW_HANDLE);
    for (application, bytes) in data {
        w.write_bit_short(i16::try_from(bytes.len()).unwrap());
        w.main_mut().write_handle(DwgReferenceType::HardPointer, *application);
        for byte in bytes { w.write_byte(*byte); }
    }
    w.write_bit_short(0); // no further extended data
    if entity {
        w.write_bit(false); // no picture
    }
    if version < DxfVersion::AC1015 {
        w.save_position_for_size();
    }
    if entity {
        w.write_2bits(2); // in model space
    } else {
        w.write_handle(DwgReferenceType::SoftPointer, doc.header.named_objects_dict_handle.value());
    }
    w.write_bit_long(reactors);
    if version < DxfVersion::AC1018 {
        w.write_handle(DwgReferenceType::HardOwnership, 0);
    } else {
        w.write_bit(true); // no extension dictionary
    }
    if version >= DxfVersion::AC1027 {
        w.write_bit(false); // no data-store data
    }
    if entity {
        if version < DxfVersion::AC1018 {
            w.write_bit(false); // the previous and the next entity follow: none
            w.write_handle(DwgReferenceType::SoftPointer, 0);
            w.write_handle(DwgReferenceType::SoftPointer, 0);
        }
        w.write_en_color(&Color::ByLayer, &Transparency::default());
        w.write_bit_double(1.0);
        w.write_handle(DwgReferenceType::HardPointer, doc.layers.get("0").unwrap().handle.value());
        w.write_2bits(0); // linetype by layer
        if version >= DxfVersion::AC1021 {
            w.write_2bits(0); // material by layer
            w.write_byte(0);
        }
        w.write_2bits(0); // plot style by layer
        if version >= DxfVersion::AC1024 {
            for _ in 0..3 {
                w.write_bit(false); // no visual style of its own
            }
        }
        w.write_bit_short(0);
        w.write_byte(29);
    }
    body(&mut w);
    let bytes = w.merge();
    let handle_bits = if version >= DxfVersion::AC1024 {
        bytes.len() as i64 * 8 - w.handle_start_bits()
    } else {
        0
    };
    RawRecord { version, code, handle: RAW_HANDLE, bytes, handle_bits }
}

fn drawing_with_class(version: DxfVersion, class: &(&str, &str), entity: bool) -> CadDocument {
    let mut doc = CadDocument::with_version(version);
    doc.dwg_source_version = Some(version);
    let mut class = if entity { DxfClass::new_entity(class.0, class.1) } else { DxfClass::new(class.0, class.1) };
    class.class_number = RAW_CLASS;
    doc.classes.clear();
    doc.classes.push_preserving(class);
    doc
}

impl RawRecord {
    fn write_into(&self, mut doc: CadDocument, name: &str, entity: bool) -> Vec<u8> {
        let handle = Handle::new(self.handle);
        if entity {
            let mut unknown = UnknownEntity::new(name);
            unknown.common.handle = handle;
            unknown.dwg_type_code = self.code;
            unknown.raw_dwg_data = Some(self.bytes.clone());
            unknown.dwg_handle_bits = self.handle_bits;
            unknown.dwg_source_version = Some(self.version);
            doc.add_entity(EntityType::Unknown(unknown)).unwrap();
        } else {
            doc.objects.insert(handle, ObjectType::Unknown {
                type_name: name.into(),
                handle,
                owner: doc.header.named_objects_dict_handle,
                raw_dxf_codes: None,
                raw_dwg_data: Some(self.bytes.clone()),
                raw_dwg_handle_bits: self.handle_bits,
                raw_dwg_version: Some(self.version),
            });
        }
        write(&doc)
    }

    /// The type code and the bytes of the record at this handle, if any.
    fn stored_in(&self, file: &[u8]) -> Option<(i16, Vec<u8>)> {
        let raw = RawDrawing::read(file);
        raw.inventory().contains_key(&self.handle).then(|| {
            let (code, frame) = raw.record(self.handle);
            (code, frame.raw_merged_data())
        })
    }

    fn is_kept_in(&self, file: &[u8]) -> bool {
        self.stored_in(file) == Some((self.code, self.bytes.clone()))
    }

    fn assert_kept(&self, source: &[u8], what: &str) {
        check_index_is_kept(source);
        assert!(
            self.is_kept_in(&rewrite_stored(source)),
            "{:?} {what} {:X}: another record is written in its place", self.version, self.handle
        );
    }
}

#[test]
fn records_of_a_type_without_objects_are_kept_with_their_bytes() {
    for version in [DxfVersion::AC1015, DxfVersion::AC1021, DxfVersion::AC1032] {
        for code in [54, 55, 58, 59] {
            let doc = CadDocument::with_version(version);
            let record = raw_record(&doc, code, false, 0, |w| w.write_bit_long(0x0123_4567));
            let source = record.write_into(doc, "UNUSED", false);
            assert!(record.is_kept_in(&source), "{version:?}: the source holds type {code}");
            assert_eq!(record.stored_in(&rewrite_ordinary(&source)), None, "{version:?}: type {code} is left out");
            record.assert_kept(&source, "record of an unused type");
        }
    }
}

/// The library takes no VBA project from a format before AC1015.
#[test]
fn a_vba_project_the_reader_does_not_take_is_kept_with_its_bytes() {
    let doc = CadDocument::with_version(DxfVersion::AC1014);
    let record = raw_record(&doc, 81, false, 0, |w| {
        w.write_bit_long(5);
        w.write_bytes(b"macro");
    });
    let source = record.write_into(doc, "VBA_PROJECT", false);
    assert!(record.is_kept_in(&source));
    assert_eq!(RawDrawing::read(&source).inventory()[&record.handle], "VBA_PROJECT");
    assert_eq!(record.stored_in(&rewrite_ordinary(&source)), None);
    record.assert_kept(&source, "VBA_PROJECT");
}

/// A component of a line style whose stored type names none that is known.
#[test]
fn a_line_style_component_of_an_unknown_type_is_kept_with_its_bytes() {
    let class = ("LSSYMBOLCOMPONENT", "AcDbLSSymbolComponent");
    for version in [DxfVersion::AC1015, DxfVersion::AC1032] {
        let doc = drawing_with_class(version, &class, false);
        let record = raw_record(&doc, RAW_CLASS, false, 0, |w| {
            w.write_bit_long(1);
            w.write_bit_long(99);
            w.write_bit_double(2.5);
        });
        let source = record.write_into(doc, class.0, false);
        assert!(record.is_kept_in(&source), "{version:?}: the source holds it");
        assert_eq!(record.stored_in(&rewrite_ordinary(&source)), None, "{version:?}: it is left out");
        record.assert_kept(&source, class.0);
    }
}

type Body = fn(&mut DwgMergedWriter);

/// Classes of entities for which the reader puts an empty object in place of
/// a body it does not decode.
const EMPTIED: [((&str, &str), Body); 2] = [
    (("LINEARPARAMETERENTITY", "AcDbBlockLinearParameterEntity"), |w| {
        w.write_bit_double(12.5);
        w.write_bit_long(0x0765_4321);
    }),
    (("SECTIONLINE", "AcDbSectionSymbol"), |w| {
        w.write_bit_short(1);
        w.write_handle(DwgReferenceType::HardPointer, 0);
        w.write_bit_double(2.5);
        w.write_handle(DwgReferenceType::SoftPointer, 0);
        w.write_bit_short(3);
        w.write_bit_short(1);
        w.write_bit_long(2);
        w.write_bit_long(0);
        w.write_bit_long(-1); // no number of points
    }),
];

#[test]
fn a_block_parameter_and_a_section_symbol_that_do_not_decode_are_kept_with_their_bytes() {
    for (class, body) in EMPTIED {
        let doc = drawing_with_class(DxfVersion::AC1015, &class, true);
        let record = raw_record(&doc, RAW_CLASS, true, 0, body);
        let source = record.write_into(doc, class.0, true);
        assert!(record.is_kept_in(&source), "{}: the source holds it", class.0);
        assert!(!record.is_kept_in(&rewrite_ordinary(&source)), "{}: an empty one is written", class.0);
        record.assert_kept(&source, class.0);
    }
}

/// From AC1018 on the library copies an entity's own bytes until a caller
/// takes it to change it. The undecoded body is still the file's then.
#[test]
fn an_undecoded_body_outlasts_a_caller_who_takes_the_entity() {
    for (class, body) in EMPTIED {
        let doc = drawing_with_class(DxfVersion::AC1032, &class, true);
        let record = raw_record(&doc, RAW_CLASS, true, 0, body);
        let source = record.write_into(doc, class.0, true);
        assert!(record.is_kept_in(&source), "{}: the source holds it", class.0);
        assert!(record.is_kept_in(&rewrite_ordinary(&source)), "{}: untouched, it is copied", class.0);
        let mut doc = read_as_stored(&source, ReadMode::Ordinary).unwrap();
        assert!(doc.get_entity_mut(Handle::new(record.handle)).is_some(), "{}", class.0);
        assert!(
            record.is_kept_in(&write(&doc)),
            "{} {:X}: another record is written in its place", class.0, record.handle
        );
    }
}

const AUXILIARY: (&str, &str) = ("LSSTROKEPATTERNCOMPONENT", "AcDbLSStrokePatternComponent");

#[test]
fn an_object_that_does_not_decode_is_kept_undecoded_in_both_ways_of_reading() {
    let doc = drawing_with_class(DxfVersion::AC1032, &AUXILIARY, false);
    let record = raw_record(&doc, RAW_CLASS, false, 0, |_| ());
    let source = record.write_into(doc, AUXILIARY.0, false);
    assert!(record.is_kept_in(&source));
    let stored = read_as_stored(&source, ReadMode::Ordinary).unwrap();
    for (way, doc) in [("ordinary", read_ordinary(&source)), ("stored", stored)] {
        let object = doc.objects.get(&Handle::new(record.handle));
        assert!(matches!(object, Some(ObjectType::Unknown { .. })), "{way}: {object:?}");
        assert!(record.is_kept_in(&write(&doc)), "{way}");
    }
}

#[test]
fn a_record_whose_common_data_fails_is_refused_as_before() {
    let doc = drawing_with_class(DxfVersion::AC1032, &AUXILIARY, false);
    let record = raw_record(&doc, RAW_CLASS, false, i32::MAX, |_| ());
    let source = record.write_into(doc, AUXILIARY.0, false);
    assert!(DwgReader::from_stream(Cursor::new(&source)).read().is_err(), "the ordinary read refuses it");
    assert_refused(&source, ReadMode::Ordinary, "a record that fails", &[&format!("{:X}", record.handle)]);
}

/// An image that a toolset embeds is stored under a class of its own.
#[cfg(feature = "raster")]
#[test]
fn an_embedded_image_is_held_as_the_kind_the_file_stores() {
    use acadrust::classes::raster::EMBEDDED_IMAGE;
    use acadrust::entities::{ImageStoredClass, RasterImage};
    let class = (EMBEDDED_IMAGE, "AeciDbEmbeddedRasterImage");
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let mut entry = DxfClass::new_entity(class.0, class.1);
    entry.class_number = RAW_CLASS;
    doc.classes.push_preserving(entry);
    let mut image = RasterImage::new("embedded", Vector3::ZERO, 8.0, 4.0);
    image.common.handle = Handle::new(RAW_HANDLE);
    image.stored_class = Some(Box::new(ImageStoredClass {
        dxf_name: class.0.into(),
        cpp_class_name: class.1.into(),
        type_code: RAW_CLASS,
        reference_forms: [None, None],
        tail: vec![true, false, true],
        online_map: None,
    }));
    let handle = doc.add_entity(EntityType::RasterImage(image)).unwrap();
    let source = write(&doc);
    let kind = format!("{}/{}", class.0, class.1);
    assert_eq!(RawDrawing::read(&source).inventory()[&handle.value()], kind);
    assert!(
        matches!(read_ordinary(&source).get_entity(handle), Some(EntityType::RasterImage(_))),
        "an ordinary read makes an image of it"
    );
    check_index_is_kept(&source);
    let doc = read_as_stored(&source, ReadMode::Ordinary).unwrap();
    let held = match doc.get_entity(handle) {
        Some(EntityType::Extended(entity)) => entity.class_name(),
        Some(EntityType::Unknown(entity)) => entity.dxf_name.as_str(),
        Some(other) => other.as_entity().entity_type(),
        None => "nothing",
    };
    assert_eq!(held, class.0, "{handle:X}: the document holds another kind than the file's {kind}");
}

// The sources below are files whose bytes are changed after the library wrote
// them. AC1015 stores its parts plainly, at places that a table at the head of
// the file gives; the later formats store them packed, so there a changed part
// is put into the file anew.

fn set_locator(file: &mut [u8], part: u8, start: usize, size: usize) {
    use acadrust::io::dwg::crc::{crc16, CRC16_SEED};
    let count = u32::from_le_bytes(file[0x15..0x19].try_into().unwrap()) as usize;
    let end = 0x19 + 9 * count;
    let locator = file[0x19..end].chunks_exact_mut(9).find(|locator| locator[0] == part).unwrap();
    locator[1..5].copy_from_slice(&(start as u32).to_le_bytes());
    locator[5..9].copy_from_slice(&(size as u32).to_le_bytes());
    let crc = crc16(CRC16_SEED, &file[..end]);
    file[end..end + 2].copy_from_slice(&crc.to_le_bytes());
}

fn locator(file: &[u8], part: u8) -> (usize, usize) {
    let count = u32::from_le_bytes(file[0x15..0x19].try_into().unwrap()) as usize;
    let found = file[0x19..][..9 * count].chunks_exact(9).find(|locator| locator[0] == part).unwrap();
    let word = |at: usize| u32::from_le_bytes(found[at..at + 4].try_into().unwrap()) as usize;
    (word(1), word(5))
}

/// Give the file another object index.
fn set_index(file: &mut Vec<u8>, pairs: &[(u64, i64)]) {
    let index = acadrust::io::dwg::dwg_stream_writers::handle_writer::write_handles(pairs, 0);
    assert_eq!(index_pairs(&index).unwrap(), pairs);
    set_part(file, HANDLES, &index);
}

/// The bytes of a record in the part that holds the objects, from its length
/// to its checksum.
fn record_place(raw: &RawDrawing, objects: &[u8], handle: u64) -> std::ops::Range<usize> {
    let &(_, start) = raw.pairs.iter().find(|(h, _)| *h == handle).expect("record in the index");
    let start = (start - raw.base) as usize;
    let word = |at: usize| usize::from(u16::from_le_bytes([objects[at], objects[at + 1]]));
    // A length from 0x8000 on has a second word.
    let (mut size, mut length) = (word(start), 2);
    if size & 0x8000 != 0 { (size, length) = (size & 0x7FFF | word(start + 2) << 15, 4); }
    // From AC1024 on the length of the record's references stands behind it.
    if raw.version >= DxfVersion::AC1024 {
        length += 1 + objects[start + length..].iter().take_while(|byte| **byte & 0x80 != 0).count();
    }
    start..start + length + size + 2
}

fn record_bytes(file: &[u8], handle: u64) -> Vec<u8> {
    let objects = section_bytes(file, OBJECTS).unwrap();
    objects[record_place(&RawDrawing::read(file), &objects, handle)].to_vec()
}

/// Change a record at its place.
fn edit_record(file: &mut Vec<u8>, handle: u64, change: impl FnOnce(&mut [u8])) {
    let mut objects = section_bytes(file, OBJECTS).unwrap();
    let place = record_place(&RawDrawing::read(file), &objects, handle);
    change(&mut objects[place]);
    set_part(file, OBJECTS, &objects);
}

/// Put a record behind all others and let the index give it for `handle`.
fn put_record(file: &mut Vec<u8>, handle: u64, record: &[u8]) {
    let raw = RawDrawing::read(file);
    let mut pairs = raw.pairs;
    pairs.retain(|(h, _)| *h != handle);
    if raw.version == DxfVersion::AC1015 {
        // The part that holds the objects ends where the index begins, and
        // the index moves behind the record.
        pairs.push((handle, file.len() as i64));
        file.extend_from_slice(record);
    } else {
        let mut objects = section_bytes(file, OBJECTS).unwrap();
        pairs.push((handle, objects.len() as i64));
        objects.extend_from_slice(record);
        set_part(file, OBJECTS, &objects);
    }
    pairs.sort_unstable();
    set_index(file, &pairs);
}

fn close_record(record: &mut [u8]) {
    use acadrust::io::dwg::crc::{crc16, CRC16_SEED};
    let (body, crc) = record.split_at_mut(record.len() - 2);
    crc.copy_from_slice(&crc16(CRC16_SEED, body).to_le_bytes());
}

fn bits(bytes: &[u8], at: usize, count: usize) -> u64 {
    (at..at + count).fold(0, |value, bit| value << 1 | u64::from(bytes[bit / 8] >> (7 - bit % 8) & 1))
}

fn set_bits(bytes: &mut [u8], at: usize, count: usize, value: u64) {
    for (n, bit) in (at..at + count).enumerate() {
        let mask = 0x80 >> (bit % 8);
        if value >> (count - 1 - n) & 1 == 1 { bytes[bit / 8] |= mask } else { bytes[bit / 8] &= !mask }
    }
}

/// The bit places at which `bytes` hold a reference to `target`: a code, a
/// length and the handle. Code 0 marks a record's own handle.
fn references(bytes: &[u8], codes: std::ops::RangeInclusive<u64>, target: u64) -> Vec<usize> {
    let length = (64 - target.leading_zeros() as usize).div_ceil(8);
    (0..=bytes.len() * 8 - 8 - 8 * length).filter(|&at| {
        codes.contains(&bits(bytes, at, 4))
            && bits(bytes, at + 4, 4) == length as u64
            && bits(bytes, at + 8, 8 * length) == target
    }).collect()
}

/// Let the one reference to `from` in a record name `to`, in as many bytes.
fn set_reference(record: &mut [u8], codes: std::ops::RangeInclusive<u64>, from: u64, to: u64) {
    let length = (64 - from.leading_zeros() as usize).div_ceil(8);
    assert!(to >> (8 * length) == 0);
    let places = references(record, codes, from);
    let [place] = places.as_slice() else { panic!("{} references to {from:X}", places.len()) };
    set_bits(record, place + 8, 8 * length, to);
    close_record(record);
}

const STYLE: u64 = 0x51110;
const BLOCK: u64 = 0x52110;
const BLOCK_BEGIN: u64 = 0x52220;
const BLOCK_END: u64 = 0x52330;
const POLYLINE: u64 = 0x53110;
const VERTICES: [u64; 2] = [0x53220, 0x53330];
const POLYLINE_END: u64 = 0x53440;
const INSERT: u64 = 0x54110;
const ATTRIBUTE: u64 = 0x54220;
const INSERT_END: u64 = 0x54330;
const CIRCLE: u64 = 0x55110;
const SECOND_END: u64 = 0x56110;
const POLYLINE_3D: u64 = 0x57110;
const VERTICES_3D: [u64; 2] = [0x57220, 0x57330];
const MESH: u64 = 0x58110;
const MESH_VERTICES: [u64; 2] = [0x58220, 0x58330];
const FACES: u64 = 0x59110;
const FACES_VERTICES: [u64; 2] = [0x59220, 0x59330];
const FACE: u64 = 0x59440;
const NOBODY: u64 = 0x5fff1;

/// The formats that the refusals below are looked at in: the plain one, and
/// two of the packed ones, whose records differ in their form.
const STRUCTURED: [DxfVersion; 3] = [DxfVersion::AC1015, DxfVersion::AC1018, DxfVersion::AC1032];

/// `check` gives what is wrong in one format.
fn in_each_format(check: impl Fn(DxfVersion) -> Result<(), String>) {
    let wrong: Vec<_> = STRUCTURED.into_iter()
        .filter_map(|version| check(version).err().map(|wrong| format!("{version:?}: {wrong}"))).collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// One of each kind of record that the refusals below need.
fn structured_source(version: DxfVersion) -> Vec<u8> {
    let mut doc = CadDocument::with_version(version);
    let mut style = DimStyle::new("Own");
    style.handle = Handle::new(STYLE);
    doc.dim_styles.add(style).unwrap();
    let mut block = BlockRecord::new("Tagged");
    block.handle = Handle::new(BLOCK);
    block.block_entity_handle = Handle::new(BLOCK_BEGIN);
    block.block_end_handle = Handle::new(BLOCK_END);
    doc.block_records.add(block).unwrap();
    let mut polyline = Polyline2D::new();
    polyline.common.handle = Handle::new(POLYLINE);
    polyline.seqend_handle = Some(Handle::new(POLYLINE_END));
    polyline.vertices = VERTICES.map(|handle| {
        let mut vertex = Vertex2D::new(Vector3::new(handle as f64, 1.0, 0.0));
        vertex.handle = Handle::new(handle);
        vertex
    }).into();
    doc.add_entity(EntityType::Polyline2D(polyline)).unwrap();
    let mut insert = Insert::new("Tagged", Vector3::ZERO);
    insert.common.handle = Handle::new(INSERT);
    insert.seqend_handle = Some(Handle::new(INSERT_END));
    let mut attribute = AttributeEntity::simple("TAG", "text");
    attribute.common.handle = Handle::new(ATTRIBUTE);
    insert.attributes.push(attribute);
    doc.add_entity(EntityType::Insert(insert)).unwrap();
    let mut circle = Circle::new();
    circle.common.handle = Handle::new(CIRCLE);
    doc.add_entity(EntityType::Circle(circle)).unwrap();
    let place = |handle: u64| Vector3::new(handle as f64, 1.0, 0.0);
    let mut polyline = Polyline3D::new();
    polyline.common.handle = Handle::new(POLYLINE_3D);
    polyline.vertices = VERTICES_3D.map(|handle| {
        let mut vertex = Vertex3DPolyline::new(place(handle));
        vertex.handle = Handle::new(handle);
        vertex
    }).into();
    doc.add_entity(EntityType::Polyline3D(polyline)).unwrap();
    let mut mesh = PolygonMeshEntity::new();
    mesh.common.handle = Handle::new(MESH);
    (mesh.m_vertex_count, mesh.n_vertex_count) = (1, 2);
    mesh.vertices = MESH_VERTICES.map(|handle| {
        let mut vertex = PolygonMeshVertex::new();
        vertex.common.handle = Handle::new(handle);
        vertex.location = place(handle);
        vertex
    }).into();
    doc.add_entity(EntityType::PolygonMesh(mesh)).unwrap();
    let mut faces = PolyfaceMesh::new();
    faces.common.handle = Handle::new(FACES);
    for handle in FACES_VERTICES {
        let mut vertex = PolyfaceVertex::new(place(handle));
        vertex.common.handle = Handle::new(handle);
        faces.add_vertex(vertex);
    }
    let mut face = PolyfaceFace::triangle(1, 2, 1);
    face.common.handle = Handle::new(FACE);
    faces.add_face(face);
    doc.add_entity(EntityType::PolyfaceMesh(faces)).unwrap();
    let source = write(&doc);
    let inventory = RawDrawing::read(&source).inventory();
    for (handle, kind) in [
        (STYLE, "DIMSTYLE"), (BLOCK, "BLOCK_RECORD"), (BLOCK_BEGIN, "BLOCK"), (BLOCK_END, "ENDBLK"),
        (POLYLINE_END, "SEQEND"), (VERTICES[0], "VERTEX"), (INSERT, "INSERT"), (ATTRIBUTE, "ATTRIB"),
        (INSERT_END, "SEQEND"), (CIRCLE, "CIRCLE"), (VERTICES_3D[0], "VERTEX"), (MESH_VERTICES[0], "VERTEX"),
        (FACES_VERTICES[0], "VERTEX"), (FACE, "VERTEX"),
    ] {
        let held = inventory.get(&handle).map_or("nothing", String::as_str);
        assert!(held.starts_with(kind), "{handle:X}: {held} instead of {kind}");
    }
    assert!(!inventory.contains_key(&NOBODY) && !inventory.contains_key(&SECOND_END));
    source
}

fn entity_owner(file: &[u8], handle: u64) -> u64 {
    let raw = RawDrawing::read(file);
    let (code, mut frame) = raw.record(handle);
    raw.objects.read_common_entity_data(&mut frame, code).owner_handle
}

/// A handle as an error may write it.
fn hex(handle: u64) -> String {
    format!("{handle:X}")
}

/// The file is read without an error as the library reads today. Where it has
/// to be read as it is stored it is refused, with an error that says one of
/// each group: the record that is at fault, and what is wrong with it.
fn only_stored_read_refuses(source: &[u8], cause: &str, groups: &[&[&str]]) -> Result<(), String> {
    read_ordinary(source);
    let error = refusal(source, ReadMode::Ordinary, cause)?;
    match groups.iter().find(|said| !says(&error, said)) {
        Some(said) => Err(format!("{cause}: the error says none of {said:?}: {error}")),
        None => Ok(()),
    }
}

/// The ways of changing a file that the refusals use are none themselves.
#[test]
fn a_sound_file_with_its_index_moved_is_read_and_kept() {
    for version in STRUCTURED {
        let mut source = structured_source(version);
        let pairs = RawDrawing::read(&source).pairs;
        set_index(&mut source, &pairs);
        edit_record(&mut source, CIRCLE, |record| {
            let before = record.to_vec();
            close_record(record);
            assert!(record == before, "{version:?}: a record is closed as the library closes it");
        });
        assert_eq!(RawDrawing::read(&source).pairs, pairs);
        check_index_is_kept(&source);
        // Records copied to other places, as the next tests put them.
        for handle in [VERTICES[0], FACE] {
            let record = record_bytes(&source, handle);
            put_record(&mut source, handle, &record);
        }
        check_index_is_kept(&source);
    }
}

fn check_wrong_owner(handle: u64, owner: u64, new_owner: u64, cause: &str) {
    in_each_format(|version| {
        let mut source = structured_source(version);
        assert_eq!(entity_owner(&source, handle), owner);
        edit_record(&mut source, handle, |record| set_reference(record, 2..=5, owner, new_owner));
        assert_eq!(entity_owner(&source, handle), new_owner, "the record names another owner");
        let owner = hex(new_owner);
        let owner = [&[owner.as_str()][..], PARENT].concat();
        only_stored_read_refuses(&source, cause, &[&[&hex(handle)], &owner])
    });
}

macro_rules! wrong_owner {
    ($test:ident, $handle:expr, $owner:expr, $new:expr) => {
        #[test]
        fn $test() { check_wrong_owner($handle, $owner, $new, stringify!($test)); }
    };
}

wrong_owner!(a_vertex_without_a_parent_is_refused, VERTICES[0], POLYLINE, NOBODY);
wrong_owner!(a_vertex_with_a_wrong_parent_is_refused, VERTICES[0], POLYLINE, CIRCLE);
wrong_owner!(an_attribute_without_a_parent_is_refused, ATTRIBUTE, INSERT, NOBODY);
wrong_owner!(an_attribute_with_a_wrong_parent_is_refused, ATTRIBUTE, INSERT, POLYLINE);
wrong_owner!(an_end_record_without_a_parent_is_refused, POLYLINE_END, POLYLINE, NOBODY);
wrong_owner!(an_end_record_with_a_wrong_parent_is_refused, POLYLINE_END, POLYLINE, CIRCLE);

/// In the place of the first of two vertices of `parent`, the drawing holds a
/// copy of a vertex of another parent, of a kind that this one has no place
/// for: the ordinary read leaves it out.
fn check_vertex_kind(parent: u64, place: u64, others: &[(u64, u64, i16)]) {
    in_each_format(|version| {
        for &(other, others_parent, code) in others {
            let mut source = structured_source(version);
            assert_eq!([entity_owner(&source, place), entity_owner(&source, other)], [parent, others_parent]);
            let mut record = record_bytes(&source, other);
            set_reference(&mut record, 0..=0, other, place);
            set_reference(&mut record, 2..=5, others_parent, parent);
            put_record(&mut source, place, &record);
            assert_eq!(RawDrawing::read(&source).record(place).0, code);
            assert_eq!(entity_owner(&source, place), parent);
            let left = match read_ordinary(&source).get_entity(Handle::new(parent)) {
                Some(EntityType::Polyline2D(polyline)) => polyline.vertices.len(),
                Some(EntityType::Polyline3D(polyline)) => polyline.vertices.len(),
                Some(EntityType::PolygonMesh(mesh)) => mesh.vertices.len(),
                Some(EntityType::PolyfaceMesh(faces)) => faces.vertices.len(),
                held => panic!("{parent:X}: {held:?}"),
            };
            assert_eq!(left, 1, "{version:?}: the ordinary read leaves the vertex of type {code} out");
            let owner = hex(parent);
            let kind = [&[owner.as_str()][..], KIND].concat();
            only_stored_read_refuses(
                &source, &format!("vertex of type {code} under {parent:X}"), &[&[&hex(place)], &kind],
            )?;
        }
        Ok(())
    });
}

const VERTEX_2D: (u64, u64, i16) = (VERTICES[1], POLYLINE, 10);
const FACE_RECORD: (u64, u64, i16) = (FACE, FACES, 14);

#[test]
fn a_vertex_of_a_kind_a_polyline_does_not_take_is_refused() {
    check_vertex_kind(POLYLINE, VERTICES[0], &[(VERTICES_3D[0], POLYLINE_3D, 11)]);
}

#[test]
fn a_vertex_of_a_kind_a_3d_polyline_does_not_take_is_refused() {
    check_vertex_kind(POLYLINE_3D, VERTICES_3D[0], &[VERTEX_2D, FACE_RECORD]);
}

#[test]
fn a_vertex_of_a_kind_a_polygon_mesh_does_not_take_is_refused() {
    check_vertex_kind(MESH, MESH_VERTICES[0], &[VERTEX_2D, FACE_RECORD]);
}

#[test]
fn a_vertex_of_a_kind_a_polyface_mesh_does_not_take_is_refused() {
    check_vertex_kind(FACES, FACES_VERTICES[0], &[VERTEX_2D]);
}

#[test]
fn two_end_records_for_one_parent_are_refused() {
    in_each_format(|version| {
        let mut source = structured_source(version);
        let mut second = record_bytes(&source, POLYLINE_END);
        set_reference(&mut second, 0..=0, POLYLINE_END, SECOND_END);
        put_record(&mut source, SECOND_END, &second);
        assert_eq!(RawDrawing::read(&source).inventory()[&SECOND_END], "SEQEND");
        assert_eq!([POLYLINE_END, SECOND_END].map(|end| entity_owner(&source, end)), [POLYLINE; 2]);
        let (first, second, parent) = (hex(POLYLINE_END), hex(SECOND_END), hex(POLYLINE));
        let cause = "two end records for one parent";
        // Both records, or one of the three and that there are two.
        only_stored_read_refuses(&source, cause, &[&[&first], &[&second]])
            .or_else(|_| only_stored_read_refuses(&source, cause, &[&[&first, &second, &parent], SECOND]))
    });
}

fn block_markers(file: &[u8]) -> (u64, u64) {
    let raw = RawDrawing::read(file);
    let (code, mut frame) = raw.record(BLOCK);
    raw.objects.read_common_non_entity_data(&mut frame, code);
    let block = read_block_header(&mut frame, raw.dwg_version());
    (block.block_entity_handle, block.endblk_handle)
}

/// A text names the record that begins `BLOCK`, by a word of `BEGIN` or by
/// the record's own name.
fn names_begin(text: &str) -> bool {
    let tokens = tokens(text);
    let words: Vec<_> = tokens.iter().map(String::as_str).filter(|word| word.starts_with(is_inside)).collect();
    let of_the_end = |word: &&str| word.starts_with("end") || END.contains(word);
    let is_block = |word: &&str| u64::from_str_radix(word.trim_start_matches("0x"), 16) == Ok(BLOCK);
    says(text, BEGIN)
        || !words.iter().any(of_the_end)
            && (1..words.len()).any(|at| {
                words[at - 1] == "block" && MARKER.contains(&words[at]) && !words.get(at + 1).is_some_and(is_block)
            })
}

/// `to` is null, or the handle of another record.
fn check_block_marker(end: bool, to: u64) {
    in_each_format(|version| {
        let mut source = structured_source(version);
        assert_eq!(block_markers(&source), (BLOCK_BEGIN, BLOCK_END));
        let from = if end { BLOCK_END } else { BLOCK_BEGIN };
        edit_record(&mut source, BLOCK, |record| set_reference(record, 2..=5, from, to));
        assert_eq!(block_markers(&source), if end { (BLOCK_BEGIN, to) } else { (to, BLOCK_END) });
        let cause = format!("block whose {} record is {to:X}", if end { "end" } else { "begin" });
        let other = hex(to);
        let other = [other.as_str()];
        let wrong = if to == 0 { ABSENT } else { &other };
        if end {
            return only_stored_read_refuses(&source, &cause, &[&[&hex(BLOCK)], END, wrong]);
        }
        only_stored_read_refuses(&source, &cause, &[&[&hex(BLOCK)], wrong])?;
        let error = refusal(&source, ReadMode::Ordinary, &cause)?;
        if names_begin(&error) {
            return Ok(());
        }
        Err(format!("{cause}: the error says none of {BEGIN:?}, nor names the block's {MARKER:?}: {error}"))
    });
}

#[test]
fn a_block_whose_begin_record_has_no_handle_is_refused() { check_block_marker(false, 0); }

#[test]
fn a_block_whose_begin_record_has_the_handle_of_another_is_refused() { check_block_marker(false, CIRCLE); }

#[test]
fn a_block_whose_end_record_has_no_handle_is_refused() { check_block_marker(true, 0); }

#[test]
fn a_block_whose_end_record_has_the_handle_of_another_is_refused() { check_block_marker(true, CIRCLE); }

#[test]
fn a_style_and_a_block_at_one_handle_are_refused() {
    in_each_format(|version| {
        let mut source = structured_source(version);
        edit_record(&mut source, STYLE, |record| set_reference(record, 0..=0, STYLE, BLOCK));
        let mut pairs = RawDrawing::read(&source).pairs;
        let at = pairs.iter().position(|(handle, _)| *handle == STYLE).unwrap();
        let (_, style) = pairs.remove(at);
        let at = pairs.iter().position(|(handle, _)| *handle == BLOCK).unwrap();
        pairs.insert(at, (BLOCK, style));
        set_index(&mut source, &pairs);
        let raw = RawDrawing::read(&source);
        let kinds: Vec<_> = raw.pairs.iter().filter(|(handle, _)| *handle == BLOCK)
            .map(|(_, offset)| fixed_type_name(raw.objects.type_code_at((offset - raw.base) as usize).unwrap()))
            .collect();
        assert_eq!(kinds, [Some("DIMSTYLE"), Some("BLOCK_RECORD")], "one handle twice in the file's index");
        let cause = "a style and a block at one handle";
        // The index is at fault, or the handle that it gives twice.
        only_stored_read_refuses(&source, cause, &[&[HANDLES]])
            .or_else(|_| only_stored_read_refuses(&source, cause, &[&[&hex(BLOCK)], SECOND]))
    });
}

fn check_missing_space(name: &str, handle: impl Fn(&CadDocument) -> Handle) {
    in_each_format(|version| {
        let mut source = structured_source(version);
        let space = handle(&read_ordinary(&source)).value();
        assert_eq!(RawDrawing::read(&source).inventory()[&space], "BLOCK_RECORD");
        let mut pairs = RawDrawing::read(&source).pairs;
        pairs.retain(|(handle, _)| *handle != space);
        set_index(&mut source, &pairs);
        assert!(!RawDrawing::read(&source).inventory().contains_key(&space));
        assert_eq!(handle(&read_ordinary(&source)).value(), space, "the file still names the record");
        only_stored_read_refuses(&source, &format!("{name} space"), &[&[&hex(space)], &["space"], ABSENT])
    });
}

#[test]
fn a_file_without_the_record_of_model_space_is_refused() {
    check_missing_space("model", |doc| doc.header.model_space_block_handle);
}

#[test]
fn a_file_without_the_record_of_paper_space_is_refused() {
    check_missing_space("paper", |doc| doc.header.paper_space_block_handle);
}

#[test]
fn a_root_that_is_no_dictionary_is_refused() {
    use acadrust::io::dwg::crc::{crc16, CRC16_SEED};
    in_each_format(|version| {
        let source = structured_source(version);
        let root = header_root(&source);
        let table = read_ordinary(&source).layers.handle().value();
        let header = section_bytes(&source, HEADER).unwrap();
        // A mark of 16 bytes, the length and the values, their checksum, a
        // mark. From AC1032 on the length has a second word.
        let first = 16;
        let words = if version == DxfVersion::AC1032 { 8 } else { 4 };
        let last = first + words + number_at(&header, first, 4) as usize;
        let checksum = |header: &[u8]| crc16(CRC16_SEED, &header[first..last]).to_le_bytes();
        assert_eq!(checksum(&header), header[last..last + 2], "{version:?}");
        let length = (64 - root.leading_zeros() as usize).div_ceil(8);
        assert!(table >> (8 * length) == 0);
        let changed = references(&header[first..last], 2..=5, root).into_iter().find_map(|place| {
            let mut header = header.clone();
            set_bits(&mut header[first..last], place + 8, 8 * length, table);
            let crc = checksum(&header);
            header[last..last + 2].copy_from_slice(&crc);
            let mut file = source.clone();
            set_part(&mut file, HEADER, &header);
            (header_root(&file) == table).then_some(file)
        }).expect("the header's reference to the root dictionary");
        let kind = &RawDrawing::read(&changed).inventory()[&table];
        assert_ne!(kind, "DICTIONARY", "{table:X}");
        only_stored_read_refuses(&changed, "root that is no dictionary", &[&[&hex(table)], &["dictionary"]])
    });
}

// Parts of a file that the library neither writes nor carries. The files
// below are written by the library, taken apart, and put into their
// container anew with one part more, or several.

/// A part as the file's own list of its parts states it. In AC1015 a part has
/// a number in place of a name.
#[derive(Clone, Debug, PartialEq)]
struct Part {
    name: String,
    length: u64,
}

impl Part {
    fn new(name: &str, length: u64) -> Self {
        Self { name: name.into(), length }
    }

    /// How often a text names the part. A number is matched as it is, or in
    /// hexadecimal with its prefix: bare digits could be another number.
    fn mentions(&self, text: &str) -> usize {
        let prefixed = self.name.parse::<u64>().map_or(0, |number| {
            let is_number = |word: &String| {
                word.strip_prefix("0x").is_some_and(|digits| u64::from_str_radix(digits, 16) == Ok(number))
            };
            tokens(text).iter().filter(|word| is_number(word)).count()
        });
        count_word(text, &self.name) + prefixed
    }

    /// A text that names the part says directly before or behind the name
    /// that `count` parts bear it.
    fn is_counted_in(&self, text: &str, count: usize) -> bool {
        let (text, name) = (tokens(text), tokens(&self.name));
        text.windows(name.len()).enumerate().any(|(at, words)| {
            words == name && (count_behind(&text, at + name.len(), count) || count_before(&text[..at], count))
        })
    }
}

fn is_inside(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// How often `text` holds `word`, and not only a longer word around it.
fn count_word(text: &str, word: &str) -> usize {
    let (text, word) = (text.to_ascii_lowercase(), word.to_ascii_lowercase());
    text.match_indices(&word).filter(|(at, _)| {
        let (before, found) = text.split_at(*at);
        let behind = found.strip_prefix(&word).expect("the word found there");
        !before.ends_with(is_inside) && !behind.starts_with(is_inside)
    }).count()
}

/// The words, numbers and signs of a text, in small letters. Every
/// multiplication sign is `×`, also one that a number is joined to.
fn tokens(text: &str) -> Vec<String> {
    let text = text.to_lowercase();
    let mut tokens: Vec<String> = Vec::new();
    let mut inside = false;
    for c in text.chars() {
        if inside && is_inside(c) {
            tokens.last_mut().unwrap().push(c);
        } else if !c.is_whitespace() {
            tokens.push(c.into());
        }
        inside = is_inside(c);
    }
    let is_number = |word: &str| !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_digit());
    let times = || String::from("×");
    tokens.into_iter().flat_map(|word| {
        if word == "x" || word == "*" {
            return vec![times()];
        }
        if let Some(number) = word.strip_prefix('x').filter(|rest| is_number(rest)) {
            return vec![times(), number.to_owned()];
        }
        if let Some(number) = word.strip_suffix('x').filter(|rest| is_number(rest)) {
            return vec![number.to_owned(), times()];
        }
        vec![word]
    }).collect()
}

fn is_count(word: &str, count: usize) -> bool {
    word == count.to_string() || count > 0 && COUNTS.get(count - 1) == Some(&word)
}

/// More than one of what is counted: with "part 2" a place is meant.
fn is_plural(word: &str) -> bool {
    matches!(word, "parts" | "entries")
}

/// Nothing at `at`, behind a number, makes it a number of something else: it
/// ends the clause or its bracket, or a word for parts follows.
fn count_ends(text: &[String], at: usize) -> bool {
    let word = |at: usize| text.get(at).map(String::as_str);
    match word(at) {
        None | Some("×" | "," | ";" | "\"" | "'" | "`") => true,
        // Without an opening bracket this is the sign behind a place: "2)".
        Some(")" | "]" | "}") => {
            let signs = |signs: &[&str]| text[..at].iter().filter(|word| signs.contains(&word.as_str())).count();
            signs(&["(", "[", "{"]) > signs(&[")", "]", "}"])
        }
        // Digits behind a point belong to the same number.
        Some(".") => !word(at + 1).is_some_and(|next| next.starts_with(|c: char| c.is_ascii_digit())),
        Some(next) => ENTRIES.contains(&next) && !word(at + 1).is_some_and(|next| MORE.contains(&next)),
    }
}

/// `count` stands directly behind the name that ends at `end`.
fn count_behind(text: &[String], end: usize, count: usize) -> bool {
    let behind = &text[end..];
    let joins = |word: &&String| {
        matches!(word.as_str(), "(" | "[" | "{" | ")" | "]" | "}" | "\"" | "'" | "`" | ":" | "×") || is_plural(word)
    };
    let joined = behind.iter().take_while(joins).count();
    let Some(word) = behind.get(joined) else { return false };
    let times = behind[..joined].iter().any(|word| word == "×");
    word == "twice" && count == 2 || is_count(word, count) && (times || count_ends(text, end + joined + 1))
}

/// `count` stands at the end of `before`, directly before a name.
fn count_before(before: &[String], count: usize) -> bool {
    let joins = |word: &&String| {
        matches!(word.as_str(), "(" | "[" | "{" | "\"" | "'" | "`" | ":" | "×") || ENTRIES.contains(&word.as_str())
    };
    let joined = before.iter().rev().take_while(joins).count();
    let (before, between) = before.split_at(before.len() - joined);
    let Some((word, before)) = before.split_last() else { return false };
    // "2: name" could be a place in a list; "2 entries: name" is none.
    let listed = between.iter().any(|word| word == ":")
        && !between.iter().any(|word| word == "×" || ENTRIES.contains(&word.as_str()));
    word == "twice" && count == 2 || is_count(word, count) && !listed && !is_place(before)
}

/// The number behind these words is that of one page or part.
fn is_place(before: &[String]) -> bool {
    before.last().is_some_and(|word| matches!(word.as_str(), "page" | "part" | "entry" | "number" | "no" | "#"))
}

/// A text says that `count` parts are left that it does not name.
fn counts_more(text: &str, count: usize) -> bool {
    let words = tokens(text);
    let parts = |word: &&String| ENTRIES.contains(&word.as_str());
    words.iter().enumerate().filter(|(_, word)| MORE.contains(&word.as_str())).any(|(at, _)| {
        let (before, behind) = (&words[..at], &words[at + 1..]);
        let end = before.len() - before.iter().rev().take_while(parts).count();
        let of_parts = !behind.first().is_some_and(|word| matches!(word.as_str(), "page" | "pages" | "byte" | "bytes"));
        let is_before = of_parts && before[..end].split_last()
            .is_some_and(|(word, before)| is_count(word, count) && !is_place(before));
        let joined = behind.iter().take_while(|word| matches!(word.as_str(), "(" | ":") || is_plural(word)).count();
        is_before || behind.get(joined).is_some_and(|word| is_count(word, count)) && count_ends(&words, at + joined + 2)
    })
}

fn holds_word(text: &str, word: &str) -> bool {
    count_word(text, word) > 0
}

/// The two lists that an AC1021 file packs in the same way.
#[derive(Clone, Copy, PartialEq)]
enum Ac21List {
    Pages,
    Parts,
}

/// The decoded list of parts of an AC1021 file.
fn ac21_map(file: &[u8]) -> Vec<u8> {
    ac21_list(file, Ac21List::Parts)
}

fn ac21_list(file: &[u8], list: Ac21List) -> Vec<u8> {
    use acadrust::io::dwg::{decompressor_ac21::decompress_ac21, reed_solomon::reed_solomon_decode};
    let info = DwgReader::from_stream(Cursor::new(file)).read_file_header().unwrap();
    let metadata = info.ac21_metadata.unwrap();
    let (id, packed_len, length, correction) = match list {
        Ac21List::Pages => (
            metadata.pages_map_id, metadata.pages_map_size_compressed,
            metadata.pages_map_size_uncompressed, metadata.pages_map_correction_factor,
        ),
        Ac21List::Parts => (
            metadata.sections_map_id, metadata.sections_map_size_compressed,
            metadata.sections_map_size_uncompressed, metadata.sections_map_correction_factor,
        ),
    };
    let (offset, _) = info.page_records[&(id as i32)];
    let packed_len = packed_len as usize;
    let mut map = vec![0; length as usize];
    let factor = (packed_len.next_multiple_of(8) * correction as usize).div_ceil(239);
    let mut packed = vec![0; factor * 239];
    reed_solomon_decode(&file[0x480 + offset as usize..], &mut packed, factor, 239);
    if packed_len == map.len() {
        packed.truncate(packed_len);
        return packed;
    }
    decompress_ac21(&packed, 0, packed_len as u32, &mut map);
    map
}

/// Put another list of parts in the place of the one an AC1021 file has.
fn set_ac21_map(file: &mut [u8], map: &[u8]) {
    set_ac21_list(file, Ac21List::Parts, map);
}

fn set_ac21_list(file: &mut [u8], list: Ac21List, map: &[u8]) {
    use acadrust::io::dwg::{
        compressor_ac21::compress_ac21,
        crc::{dwg_ac21_header_crc64, dwg_ac21_mirrored_crc64, dwg_ac21_normal_crc64},
        reed_solomon::{reed_solomon_decode, reed_solomon_encode, RS_SYSTEM_PRIM_POLY},
    };
    let info = DwgReader::from_stream(Cursor::new(&*file)).read_file_header().unwrap();
    let mut metadata = info.ac21_metadata.unwrap();
    let id = if list == Ac21List::Parts { metadata.sections_map_id } else { metadata.pages_map_id };
    let (offset, room) = info.page_records[&(id as i32)];
    let start = 0x480 + offset as usize;
    let packed = compress_ac21(map);
    let factor = packed.len().next_multiple_of(8).div_ceil(239);
    assert!(packed.len() < map.len() && factor * 255 <= room as usize);
    reed_solomon_encode(&packed, &mut file[start..start + factor * 255], factor, 239, RS_SYSTEM_PRIM_POLY);
    let checksums = |seed| {
        [&packed[..], map].map(|bytes| dwg_ac21_mirrored_crc64(seed, bytes.len() as u32, bytes))
    };
    if list == Ac21List::Parts {
        metadata.sections_map_size_compressed = packed.len() as u64;
        metadata.sections_map_size_uncompressed = map.len() as u64;
        metadata.sections_map_correction_factor = 1;
        [metadata.sections_map_crc_compressed, metadata.sections_map_crc_uncompressed] =
            checksums(metadata.sections_map_crc_seed);
    } else {
        metadata.pages_map_size_compressed = packed.len() as u64;
        metadata.pages_map_size_uncompressed = map.len() as u64;
        metadata.pages_map_correction_factor = 1;
        [metadata.pages_map_crc_compressed, metadata.pages_map_crc_uncompressed] =
            checksums(metadata.pages_map_crc_seed);
    }
    metadata.header_crc64 = dwg_ac21_header_crc64(&metadata.to_bytes());
    let bytes = metadata.to_bytes();
    let mut head = [0; 3 * 239];
    reed_solomon_decode(&file[0x80..], &mut head, 3, 239);
    let crc = dwg_ac21_normal_crc64(0, bytes.len() as u32, &bytes);
    head[16..24].copy_from_slice(&crc.to_le_bytes());
    head[24..28].copy_from_slice(&(-(bytes.len() as i32)).to_le_bytes());
    head[32..32 + bytes.len()].copy_from_slice(&bytes);
    reed_solomon_encode(&head, &mut file[0x80..0x80 + 3 * 255], 3, 239, RS_SYSTEM_PRIM_POLY);
}

fn number_at(bytes: &[u8], at: usize, length: usize) -> u64 {
    bytes[at..at + length].iter().rev().fold(0, |value, byte| value << 8 | u64::from(*byte))
}

/// One entry of an AC1021 list: 8 numbers, the name, 7 numbers for each page.
fn ac21_entry(map: &[u8], at: usize) -> (String, std::ops::Range<usize>, usize) {
    let name = at + 64..at + 64 + number_at(map, at + 32, 8) as usize;
    let units: Vec<_> = map[name.clone()].chunks_exact(2).map(|unit| u16::from_le_bytes([unit[0], unit[1]])).collect();
    let end = name.end + 56 * number_at(map, at + 56, 8) as usize;
    (String::from_utf16(&units).unwrap().trim_end_matches('\0').to_owned(), name, end)
}

/// An entry of the list of parts as its bytes state it, a name or none.
#[derive(Debug)]
struct Entry {
    part: Part,
    /// The number that the container of AC1018 gives each entry.
    number: Option<u64>,
    pages: u64,
    page_size: u64,
}

/// The place in the file of the page that holds the list of parts, and its room.
fn ac18_map_page(file: &[u8]) -> (usize, usize) {
    let info = DwgReader::from_stream(Cursor::new(file)).read_file_header().unwrap();
    let mut inner: [u8; 0x6c] = file[0x80..0xec].try_into().unwrap();
    acadrust::io::dwg::checksum::apply_magic_sequence(&mut inner);
    let (page, room) = info.page_records[&(number_at(&inner, 0x5c, 4) as i32)];
    (page as usize, room as usize)
}

/// The decoded list of parts of a file in the container of AC1018.
fn ac18_map(file: &[u8]) -> Vec<u8> {
    let page = &file[ac18_map_page(file).0..];
    let stored = &page[20..][..number_at(page, 8, 4) as usize];
    if number_at(page, 12, 4) == 2 {
        acadrust::io::dwg::decompressor_ac18::decompress_ac18(stored, number_at(page, 4, 4) as usize)
    } else {
        stored.to_vec()
    }
}

/// Put another list of parts in the place of the one the file has.
fn set_ac18_map(file: &mut [u8], map: &[u8]) {
    use acadrust::io::dwg::{checksum::adler32_checksum, compression::DwgLZ77AC18Compressor};
    let packed = DwgLZ77AC18Compressor::new().compress(map, 0, map.len());
    let (at, room) = ac18_map_page(file);
    assert!(20 + packed.len() <= room, "the list fits in its page");
    let page = &mut file[at..at + 20 + packed.len()];
    for (place, value) in [(4, map.len() as u32), (8, packed.len() as u32), (12, 2), (16, 0)] {
        page[place..place + 4].copy_from_slice(&value.to_le_bytes());
    }
    let checksum = adler32_checksum(adler32_checksum(0, &page[..20]), &packed);
    page[16..20].copy_from_slice(&checksum.to_le_bytes());
    page[20..].copy_from_slice(&packed);
    assert!(ac18_map(file) == map);
}

/// The entries of an AC1018 list, each with its place in the list's bytes.
fn ac18_entries(map: &[u8]) -> Vec<(usize, Entry)> {
    let mut at = 20;
    (0..number_at(map, 0, 4)).map(|_| {
        let name = map[at + 32..at + 96].split(|byte| *byte == 0).next().unwrap();
        let pages = number_at(map, at + 8, 4);
        let entry = Entry {
            part: Part::new(std::str::from_utf8(name).unwrap(), number_at(map, at, 8)),
            number: Some(number_at(map, at + 24, 4)),
            pages,
            page_size: number_at(map, at + 12, 4),
        };
        let start = at;
        at += 96 + 16 * pages as usize;
        (start, entry)
    }).collect()
}

/// Every entry of a paged file's list, those without a name too.
fn entries(file: &[u8]) -> Vec<Entry> {
    if !file.starts_with(b"AC1021") {
        return ac18_entries(&ac18_map(file)).into_iter().map(|(_, entry)| entry).collect();
    }
    let map = ac21_map(file);
    let (mut at, mut entries) = (0, Vec::new());
    while at < map.len() {
        let (name, _, end) = ac21_entry(&map, at);
        entries.push(Entry {
            part: Part::new(&name, number_at(&map, at, 8)),
            number: None,
            pages: number_at(&map, at + 56, 8),
            page_size: number_at(&map, at + 8, 8),
        });
        at = end;
    }
    entries
}

/// The parts that a file states by a name, or by a number in AC1015, from the
/// bytes of its own list.
fn stated_parts(file: &[u8]) -> Vec<Part> {
    if matches!(&file[..6], b"AC1012" | b"AC1014" | b"AC1015") {
        let count = number_at(file, 0x15, 4) as usize;
        return file[0x19..][..9 * count].chunks_exact(9)
            .map(|entry| Part::new(&entry[0].to_string(), number_at(entry, 5, 4))).collect();
    }
    entries(file).into_iter().map(|entry| entry.part).filter(|part| !part.name.is_empty()).collect()
}

const MACROS: &str = "AcDb:VBAProject";
const SIGNATURE: &str = "AcDb:Signature";
const HISTORY: &str = "AcDb:AppInfoHistory";
const NOT_WRITTEN_BACK: &str = "part-not-written-back";
/// The formats that share the container of AC1018.
const AC18_CONTAINER: [DxfVersion; 4] =
    [DxfVersion::AC1018, DxfVersion::AC1024, DxfVersion::AC1027, DxfVersion::AC1032];

/// `base`, put together anew by the container's public writer, with `more`,
/// and with other bytes for the part that `changed` names.
fn repack(base: &[u8], version: DxfVersion, more: &[Part], changed: Option<(&str, &[u8])>) -> Vec<u8> {
    use acadrust::io::dwg::file_headers::{DwgFileHeaderWriterAC18, DwgFileHeaderWriterAC21};
    let mut reader = DwgReader::from_stream(Cursor::new(base));
    let info = reader.read_file_header().unwrap();
    let mut entries: Vec<_> = info.section_descriptors.iter().collect();
    if version == DxfVersion::AC1021 {
        // Its list has an order of its own; keep the places in the file.
        entries.sort_by_key(|entry| {
            entry.pages.first().map(|page| info.page_records[&(page.page_number as i32)].0)
        });
    }
    let parts: Vec<_> = entries.into_iter().map(|entry| {
        let bytes = if let Some((_, bytes)) = changed.filter(|(name, _)| *name == entry.name) {
            bytes.to_vec()
        } else if entry.pages.is_empty() {
            vec![0; entry.compressed_size as usize]
        } else {
            reader.get_section_buffer(&entry.name, &info).unwrap()
        };
        (entry, bytes)
    }).collect();
    let more_bytes = more.iter().map(|part| (0..part.length).map(|n| b'!' + (n % 89) as u8).collect::<Vec<_>>());
    let mut out = Cursor::new(Vec::new());
    if version != DxfVersion::AC1021 {
        let mut writer = DwgFileHeaderWriterAC18::new(version, info.acad_maintenance_version, &mut out).unwrap();
        writer.set_code_page(info.code_page);
        for (entry, bytes) in &parts {
            let page = entry.decompressed_size as usize;
            writer.add_section(&mut out, &entry.name, bytes, entry.encoding == 2, page).unwrap();
        }
        for (part, bytes) in more.iter().zip(more_bytes) {
            writer.add_section(&mut out, &part.name, &bytes, true, 0x7400).unwrap();
        }
        writer.write_file(&mut out).unwrap();
        return out.into_inner();
    }
    let mut writer = DwgFileHeaderWriterAC21::new(version, &mut out).unwrap();
    for (entry, bytes) in &parts {
        writer.add_section(&mut out, &entry.name, bytes).unwrap();
    }
    // This writer takes no name it does not know: the parts are written under
    // one that it takes, and named in the file's list afterwards.
    for bytes in more_bytes {
        writer.add_section(&mut out, MACROS, &bytes).unwrap();
    }
    writer.write_file(&mut out).unwrap();
    let mut file = out.into_inner();
    if more.is_empty() {
        return file;
    }
    let mut map = ac21_map(&file);
    let (mut at, mut names) = (0, more.iter());
    while at < map.len() {
        let (name, place, mut end) = ac21_entry(&map, at);
        if name == MACROS {
            let part = names.next().unwrap();
            if part.name != MACROS {
                let name: Vec<_> = part.name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
                end = end + name.len() - place.len();
                map[at + 24..at + 32].fill(0); // no hash is known for it
                map[at + 32..at + 40].copy_from_slice(&(name.len() as u64).to_le_bytes());
                map.splice(place, name);
            }
        }
        at = end;
    }
    assert!(names.next().is_none(), "every added part is in the list");
    set_ac21_map(&mut file, &map);
    file
}

/// `made` states the parts of `base` and `more`, and holds the records of
/// `base`, which the library reads as before.
fn assert_holds_more(base: &[u8], made: &[u8], mut expected: Vec<Part>) {
    let mut stated = stated_parts(made);
    for parts in [&mut stated, &mut expected] {
        parts.sort_by(|a, b| (&a.name, a.length).cmp(&(&b.name, b.length)));
    }
    assert_eq!(stated, expected, "the parts the made file states");
    assert_eq!(RawDrawing::read(made).inventory(), RawDrawing::read(base).inventory());
    let (before, after) = (read_ordinary(base), read_ordinary(made));
    assert!(before.entities().next().is_some() && after.entities().eq(before.entities()));
    assert_eq!(after.objects, before.objects);
}

fn with_parts(version: DxfVersion, more: &[Part]) -> Vec<u8> {
    let base = small_paged_source(version);
    assert!(repack(&base, version, &[], None) == base, "{version:?}: taking a file apart changes nothing by itself");
    let made = repack(&base, version, more, None);
    assert_holds_more(&base, &made, [stated_parts(&base), more.to_vec()].concat());
    made
}

/// An AC1015 file whose third part, the one on free space, has the number
/// 201 instead, which the library does not know; with `seventh`, one part
/// more under the number 203, in a locator behind the usual six.
fn with_unknown_numbers(seventh: bool) -> (Vec<u8>, Vec<Part>) {
    use acadrust::io::dwg::crc::{crc16, CRC16_SEED};
    let base = small_paged_source(DxfVersion::AC1015);
    let mut expected = stated_parts(&base);
    assert_eq!(expected.len(), 6);
    let mut made = base.clone();
    let mut locators = base[0x19..][..54].to_vec();
    let free_space = locators.chunks_exact_mut(9).find(|entry| entry[0] == 3).unwrap();
    free_space[0] = 201;
    let entry = expected.iter_mut().find(|part| part.name == "3").unwrap();
    entry.name = "201".into();
    let mut more = vec![entry.clone()];
    if seventh {
        // The longer head needs the room of the part behind it, which moves
        // to the end of the file. No record's place changes.
        let (start, size) = locator(&base, 0);
        assert_eq!(start, 0x61);
        let header = locators.chunks_exact_mut(9).find(|entry| entry[0] == 0).unwrap();
        header[1..5].copy_from_slice(&(made.len() as u32).to_le_bytes());
        made.extend_from_slice(&base[start..start + size]);
        let part = Part::new("203", 777);
        locators.push(203);
        locators.extend((made.len() as u32).to_le_bytes());
        locators.extend((part.length as u32).to_le_bytes());
        made.extend((0..part.length).map(|n| b'!' + (n % 89) as u8));
        expected.push(part.clone());
        more.push(part);
    }
    let end = 0x19 + locators.len();
    made[0x15..0x19].copy_from_slice(&(locators.len() as u32 / 9).to_le_bytes());
    made[0x19..end].copy_from_slice(&locators);
    let crc = crc16(CRC16_SEED, &made[..end]);
    made[end..end + 2].copy_from_slice(&crc.to_le_bytes());
    made[end + 2..end + 18].copy_from_slice(&base[0x51..0x61]);
    assert_holds_more(&base, &made, expected);
    (made, more)
}

/// The diagnostics that an ordinary read gives of parts not written back.
fn tellings(source: &[u8]) -> Vec<String> {
    let outcome = DwgReader::from_stream(Cursor::new(source)).read_with_stats().expect("ordinary read");
    outcome.stats.diagnostics.iter().filter(|diagnostic| diagnostic.code == NOT_WRITTEN_BACK)
        .map(|diagnostic| format!("{}: {}", diagnostic.section.as_deref().unwrap_or_default(), diagnostic.message))
        .collect()
}

/// Each part is told once, with its length, and nothing else is.
fn untold(source: &[u8], parts: &[Part]) -> Option<String> {
    let told = tellings(source);
    let wrong: Vec<_> = parts.iter().filter(|part| {
        told.iter().filter(|text| part.mentions(text) > 0 && holds_word(text, &part.length.to_string())).count() != 1
    }).collect();
    (!wrong.is_empty() || told.len() != parts.len())
        .then(|| format!("not told once with their lengths: {wrong:?}; told: {told:?}"))
}

/// The parts that an error names. Two parts of one name are two: the name
/// stands there twice, or once with the length of both, or once with their
/// count beside it.
fn named_parts(parts: &[Part], error: &str) -> usize {
    parts.iter().enumerate().filter(|(at, part)| {
        let alike = || parts.iter().filter(|other| other.name == part.name);
        let earlier = parts[..*at].iter().filter(|other| other.name == part.name).count();
        let mentions = part.mentions(error);
        let told_together = alike().count() > 1
            && (part.is_counted_in(error, alike().count())
                || alike().all(|other| holds_word(error, &other.length.to_string())));
        mentions > earlier || mentions > 0 && told_together
    }).count()
}

/// Every way of reading as stored ends with an error that names each part,
/// or names some and says how many more there are.
fn unrefused(source: &[u8], parts: &[Part]) -> Option<String> {
    not_refused(source, parts, false)
}

/// The same, where an error has to name each part: a count is not enough.
fn unrefused_by_each(source: &[u8], parts: &[Part]) -> Option<String> {
    not_refused(source, parts, true)
}

fn not_refused(source: &[u8], parts: &[Part], each: bool) -> Option<String> {
    let ways = [("read", ReadMode::Ordinary), ("visitor", ReadMode::Visitor), ("one shard", ReadMode::OneShard)];
    let wrong: Vec<_> = ways.into_iter().filter_map(|(way, mode)| {
        let error = match read_as_stored(source, mode) {
            Ok(_) => return Some(format!("{way}: the read returned a document in spite of {parts:?}")),
            Err(error) => error.to_string(),
        };
        let named = named_parts(parts, &error);
        let rest = parts.len() - named;
        let panicked = error.to_ascii_lowercase().contains("dwg reader failed:");
        let right = !panicked && named > 0 && (rest == 0 || !each && counts_more(&error, rest));
        let or = if each { String::new() } else { format!(", nor counts the rest beside one of {MORE:?}") };
        (!right).then(|| format!("{way}: the error does not name {parts:?}{or}: {error}"))
    }).collect();
    (!wrong.is_empty()).then(|| wrong.join("; "))
}

type Check = fn(&[u8], &[Part]) -> Option<String>;

fn check_single_parts(versions: &[DxfVersion], check: Check) {
    let mut failures = Vec::new();
    for &version in versions {
        for part in [Part::new(MACROS, 5213), Part::new(SIGNATURE, 391), Part::new("Vendor:Notes", 1187)] {
            let source = with_parts(version, std::slice::from_ref(&part));
            failures.extend(check(&source, &[part]).map(|wrong| format!("{version:?}: {wrong}")));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_part_not_written_back_is_told_in_the_container_of_ac1018() {
    check_single_parts(&AC18_CONTAINER, untold);
}

#[test]
fn a_part_not_written_back_is_told_in_the_container_of_ac1021() {
    check_single_parts(&[DxfVersion::AC1021], untold);
}

#[test]
fn a_part_not_written_back_is_refused_in_the_container_of_ac1018() {
    check_single_parts(&AC18_CONTAINER, unrefused);
}

#[test]
fn a_part_not_written_back_is_refused_in_the_container_of_ac1021() {
    check_single_parts(&[DxfVersion::AC1021], unrefused);
}

/// Two unknown names, one of them the beginning of a third, which has no
/// length. AC1021 keeps two entries of one name apart; the writer of the
/// other container puts the later in the place of the earlier, so that case
/// is left out there.
fn check_several_parts(check: Check) {
    let mut failures = Vec::new();
    for version in AC18_CONTAINER.into_iter().chain([DxfVersion::AC1021]) {
        let mut parts = vec![
            Part::new("Vendor:Notes", 1187), Part::new("AcDb:Later", 2311), Part::new("Vendor:NotesEmpty", 0),
        ];
        if version == DxfVersion::AC1021 {
            parts.push(Part::new("Vendor:Notes", 647));
        }
        let source = with_parts(version, &parts);
        failures.extend(check(&source, &parts).map(|wrong| format!("{version:?}: {wrong}")));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn each_of_several_parts_not_written_back_is_told() { check_several_parts(untold); }

#[test]
fn several_parts_not_written_back_are_refused_by_name() { check_several_parts(unrefused); }

fn check_unknown_numbers(seventh: bool, check: Check) {
    let (source, parts) = with_unknown_numbers(seventh);
    if let Some(wrong) = check(&source, &parts) {
        panic!("AC1015: {wrong}");
    }
}

#[test]
fn a_part_under_an_unknown_number_is_told_by_the_number() { check_unknown_numbers(false, untold); }

#[test]
fn a_part_under_an_unknown_number_is_refused_by_the_number() { check_unknown_numbers(false, unrefused); }

/// The checksum of a head with seven locators is not compared, so an ordinary
/// read makes the second header anew, and tells that too.
#[test]
fn each_of_two_unknown_numbers_is_told_a_seventh_locator_too() {
    let (source, mut parts) = with_unknown_numbers(true);
    parts.push(Part::new(AUX_HEADER, 123));
    assert_eq!(untold(&source, &parts), None);
}

#[test]
fn two_unknown_numbers_are_refused_a_seventh_locator_too() { check_unknown_numbers(true, unrefused); }

/// The files the parts were added to: nothing is told or refused, and both
/// ways of reading write the parts the file has.
#[test]
fn a_file_without_such_a_part_is_read_and_written_with_its_parts() {
    let names = |file: &[u8]| {
        stated_parts(file).into_iter().map(|part| part.name).collect::<std::collections::BTreeSet<_>>()
    };
    for version in AC18_CONTAINER.into_iter().chain([DxfVersion::AC1015, DxfVersion::AC1021]) {
        let source = small_paged_source(version);
        assert!(tellings(&source).is_empty(), "{version:?}: {:?}", tellings(&source));
        assert_eq!(names(&rewrite_ordinary(&source)), names(&source), "{version:?}, ordinary read");
        assert_eq!(names(&rewrite_stored(&source)), names(&source), "{version:?}, stored read");
    }
}

/// The history of who saved a file is left out by design. That is no fault
/// to tell, and no reason to refuse the drawing.
#[test]
fn the_history_of_saves_is_neither_told_nor_refused() {
    for (name, source) in [("AC1021", BLOCK_2007), ("AC1027", BLOCK_2013)] {
        assert_eq!(&source[..6], name.as_bytes());
        let history = stated_parts(source).into_iter().find(|part| part.name == HISTORY);
        assert!(history.is_some_and(|part| part.length > 0), "{name}: the file names {HISTORY}");
        assert!(tellings(source).is_empty(), "{name}: {:?}", tellings(source));
        read_as_stored(source, ReadMode::Ordinary).unwrap_or_else(|error| panic!("{name}: {error}"));
    }
}

/// Of the parts of this drawing two have no name. The library's reader drops
/// such entries, so they are taken from the bytes of the file's list.
fn drawing_with_two_nameless_parts() -> (&'static [u8], [Part; 2]) {
    let source = include_bytes!("r2004_short_header_trailer.dwg");
    let nameless: Vec<_> = entries(source).into_iter().enumerate()
        .filter(|(_, entry)| entry.part.name.is_empty())
        .map(|(place, entry)| (place + 1, entry.number, entry.part.length, entry.pages)).collect();
    assert_eq!(nameless, [(12, Some(18), 2250, 1), (13, Some(19), 10240, 1)]);
    (source, [Part::new("18", 2250), Part::new("19", 10240)])
}

#[test]
fn each_of_two_parts_without_a_name_is_told_by_its_number() {
    let (source, parts) = drawing_with_two_nameless_parts();
    assert_eq!(untold(source, &parts), None);
}

#[test]
fn two_parts_without_a_name_are_refused_each_by_its_number() {
    let (source, parts) = drawing_with_two_nameless_parts();
    assert_eq!(unrefused_by_each(source, &parts), None);
}

/// A file whose last entry has no name: it states either bytes and no page,
/// or a page and no bytes. The library's writer makes the entry with a name,
/// bytes and a page, and the rest is taken from it in the file's list. That
/// of AC1021 has it near its beginning; there it is moved to the end, since a
/// place of 1 or 2 could be a count in the text that tells of it.
fn with_nameless_part(version: DxfVersion, paged: bool) -> (Vec<u8>, Entry) {
    const LENGTH: u64 = 1187;
    const NUMBER: u8 = 47;
    let base = small_paged_source(version);
    let mut file = repack(&base, version, &[Part::new(MACROS, LENGTH)], None);
    if version == DxfVersion::AC1021 {
        let mut map = ac21_map(&file);
        let mut at = 0;
        let (name, end) = loop {
            let (name, place, end) = ac21_entry(&map, at);
            if name == MACROS {
                break (place, end);
            }
            at = end;
        };
        let mut entry: Vec<_> = map.drain(at..end).collect();
        let pages = entry.split_off(name.end - at);
        entry.truncate(64);
        entry[32..40].fill(0); // the name's length in bytes
        if paged {
            entry[..8].fill(0);
            entry.extend(pages);
        } else {
            entry[56..64].fill(0); // the count of pages
        }
        map.extend(entry);
        set_ac21_map(&mut file, &map);
    } else {
        let mut map = ac18_map(&file);
        let (at, _) = ac18_entries(&map).into_iter().find(|(_, entry)| entry.part.name == MACROS).unwrap();
        map[at + 24] = NUMBER;
        map[at + 32..at + 96].fill(0);
        if paged {
            map[at..at + 8].fill(0);
        } else {
            let pages = number_at(&map, at + 8, 4) as usize;
            map[at + 8..at + 12].fill(0);
            map.drain(at + 96..at + 96 + 16 * pages);
        }
        set_ac18_map(&mut file, &map);
    }
    assert_holds_more(&base, &file, stated_parts(&base));
    let mut stated = entries(&file);
    let place = stated.iter().position(|entry| entry.part.name.is_empty() && entry.part.length + entry.pages > 0);
    let entry = stated.swap_remove(place.expect("the entry without a name"));
    assert_eq!((entry.part.length, entry.pages), if paged { (0, 1) } else { (LENGTH, 0) }, "{version:?}");
    assert_eq!(entry.number, (version != DxfVersion::AC1021).then_some(u64::from(NUMBER)));
    // AC1021 gives an entry no number: it is told by its place in the list,
    // counted from nought or from one.
    let place = place.unwrap() as u64;
    assert!(entry.number.is_some() || place > 9, "the place is no small number");
    let number = entry.number.unwrap_or(place);
    (file, Entry { number: Some(number), ..entry })
}

fn check_nameless_part(paged: bool, check: Check) {
    let wrong: Vec<_> = [DxfVersion::AC1018, DxfVersion::AC1032, DxfVersion::AC1021].into_iter().filter_map(|version| {
        let (source, entry) = with_nameless_part(version, paged);
        let number = entry.number.unwrap();
        let numbers = if version == DxfVersion::AC1021 { vec![number, number + 1] } else { vec![number] };
        let wrong: Option<Vec<_>> = numbers.into_iter()
            .map(|number| check(&source, &[Part::new(&number.to_string(), entry.part.length)])).collect();
        wrong.map(|wrong| format!("{version:?}: {}", wrong.join("; or ")))
    }).collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_part_without_a_name_and_without_a_page_is_told() { check_nameless_part(false, untold); }

#[test]
fn a_part_without_a_name_and_without_a_page_is_refused() { check_nameless_part(false, unrefused_by_each); }

#[test]
fn a_part_without_a_name_and_without_bytes_is_told() { check_nameless_part(true, untold); }

#[test]
fn a_part_without_a_name_and_without_bytes_is_refused() { check_nameless_part(true, unrefused_by_each); }

/// An entry without a name that states neither bytes nor a page is no part,
/// whatever size of page it states.
#[test]
fn an_entry_without_a_name_bytes_or_a_page_is_neither_told_nor_refused() {
    for (source, page_size) in [(COLUMNS_2004, 29696), (COLUMNS_2007, 63488)] {
        let stated = entries(source);
        assert!(stated.iter().any(|entry| entry.part.name == HISTORY));
        let nameless: Vec<_> = stated.iter().filter(|entry| entry.part.name.is_empty())
            .map(|entry| (entry.part.length, entry.pages, entry.page_size)).collect();
        assert_eq!(nameless, [(0, 0, page_size)]);
        assert!(tellings(source).is_empty(), "{:?}", tellings(source));
        read_as_stored(source, ReadMode::Ordinary).expect("an empty entry is no part");
    }
}

#[test]
fn no_part_that_the_library_writes_is_told_or_refused() {
    let mut open = vec![
        "AcDb:AcDbObjects", "AcDb:AcDsPrototype_1b", "AcDb:AppInfo", "AcDb:AuxHeader", "AcDb:Classes",
        "AcDb:FileDepList", "AcDb:Handles", "AcDb:Header", "AcDb:ObjFreeSpace", "AcDb:Preview",
        "AcDb:RevHistory", "AcDb:SummaryInfo", "AcDb:Template",
    ];
    let with_data_store = rewrite_ordinary(BLOCK_2013);
    for source in [small_paged_source(DxfVersion::AC1021), small_paged_source(DxfVersion::AC1018), with_data_store] {
        let stated = stated_parts(&source);
        for told in tellings(&source) {
            assert!(!stated.iter().any(|part| part.mentions(&told) > 0), "a part the library writes is told: {told}");
        }
        read_as_stored(&source, ReadMode::Ordinary).unwrap_or_else(|error| panic!("{stated:?}: {error}"));
        open.retain(|name| !stated.iter().any(|part| part.name == *name));
    }
    assert!(open.is_empty(), "no source holds {open:?}");
}

// What a read as stored says of itself, the parts it tells of, and what
// becomes of damaged files.
mod added {
    use super::*;

    use acadrust::compound_file::{
        CompoundEntry, CompoundFile, CompoundStream, CompoundStreamContent, StructuredStoragePayload,
    };
    use acadrust::document::{DwgPartId, DwgRebuilding, DwgUnwrittenKind, FileDependency};
    use acadrust::io::dwg::checksum::{adler32_checksum, apply_magic_sequence, apply_mask};
    use acadrust::io::dwg::crc::{
        crc16, crc32, dwg_ac21_header_crc64, dwg_ac21_mirrored_crc64, dwg_ac21_normal_crc64, CRC16_SEED,
    };
    use acadrust::io::dwg::dwg_reader::{DwgFileHeaderInfo, DwgPageCrcInfo, DwgSectionInfo};
    use acadrust::io::dwg::reed_solomon::{
        reed_solomon_decode, reed_solomon_encode, reed_solomon_encode_compact, RS_DATA_PRIM_POLY,
        RS_SYSTEM_PRIM_POLY,
    };
    use acadrust::DxfVersion::{AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032};

    const TEMPLATE: &str = "AcDb:Template";
    const FILES: &str = "AcDb:FileDepList";
    const FREE: &str = "AcDb:ObjFreeSpace";
    const PREVIEW: &str = "AcDb:Preview";
    const DATA_STORE: &str = "AcDb:AcDsPrototype_1b";
    const MANIFEST: &str = "AcDb:XrefManifest";
    const NOT_SUPPLIED: &str = "does not supply";
    /// How each refusal of a read as stored begins.
    const BEGINNING: &str = "the drawing cannot be read as it is stored: ";

    fn stored_reader(source: &[u8]) -> DwgReader<Cursor<&[u8]>> {
        DwgReader::from_stream(Cursor::new(source)).with_stored_form()
    }

    fn read_stored(source: &[u8]) -> Result<CadDocument, String> {
        stored_reader(source).read().map_err(|error| error.to_string())
    }

    fn info_of(file: &[u8]) -> DwgFileHeaderInfo {
        DwgReader::from_stream(Cursor::new(file)).read_file_header().unwrap()
    }

    // ── How the drawing was read ────────────────────────────────────────────

    /// A drawing with a block reference that stands for a hatch.
    fn hatch_of_release_14() -> Vec<u8> {
        use XDataValue::{Integer16 as S, Integer32 as N, Point3D as P, Real as R};
        let mut doc = CadDocument::with_version(AC1032);
        let mut block = BlockRecord::new("*X1");
        block.handle = doc.allocate_handle();
        block.block_entity_handle = doc.allocate_handle();
        block.block_end_handle = doc.allocate_handle();
        doc.block_records.add(block).unwrap();
        let mut insert = Insert::new("*X1", Vector3::ZERO);
        let mut definition = ExtendedDataRecord::new("ACAD");
        definition.values = vec![
            XDataValue::String("R14_HATCH_DATA".into()), P(Vector3::UNIT_X), P(Vector3::UNIT_Y),
            P(Vector3::UNIT_Z), R(0.), P(Vector3::UNIT_Z), XDataValue::String("SOLID".into()),
            S(1), S(0), N(1), N(1), N(1), S(2), R(0.), R(0.), R(1.), R(0.), R(std::f64::consts::TAU),
            S(1), N(0), S(0), S(1), N(0),
        ];
        insert.common.extended_data.upsert_record(definition);
        doc.add_entity(EntityType::Insert(insert)).unwrap();
        write(&doc)
    }

    fn styled(version: DxfVersion, add: AddStyle) -> Vec<u8> {
        let mut doc = CadDocument::with_version(version);
        add(&mut doc, "Source", true, false);
        write(&doc)
    }

    /// Each rebuilding is named by the read that ran it, and by no other.
    #[test]
    fn an_ordinary_read_names_the_rebuildings_that_changed_something() {
        for (source, expected) in [
            (ANNOTATIVE.to_vec(), vec![DwgRebuilding::AnnotativeObjects]),
            (hatch_of_release_14(), vec![DwgRebuilding::LegacyHatches]),
            (styled(AC1021, add_visual_style), vec![DwgRebuilding::VisualStyles]),
            (styled(AC1021, add_table_style), vec![DwgRebuilding::TableStyles]),
            (small_paged_source(AC1032), vec![]),
        ] {
            let ordinary = read_ordinary(&source);
            let named = ordinary.dwg_rebuildings();
            assert!(!ordinary.is_read_as_stored());
            for rebuilding in &expected {
                assert_eq!(named.iter().filter(|found| *found == rebuilding).count(), 1, "{named:?}");
            }
            if source != ANNOTATIVE {
                assert_eq!(named, expected);
            }
            let stored = read_stored(&source).unwrap();
            assert!(stored.is_read_as_stored(), "{expected:?}");
            assert!(stored.dwg_rebuildings().is_empty(), "{expected:?}: {:?}", stored.dwg_rebuildings());
        }
        let new = CadDocument::with_version(AC1032);
        assert!(!new.is_read_as_stored() && new.dwg_rebuildings().is_empty());
    }

    /// A drawing with a list of referenced files that is read in several shards.
    fn several_entities() -> Vec<u8> {
        let mut document = read_ordinary(BLOCK_2007);
        for _ in 0..4 {
            document.add_entity(EntityType::Circle(Circle::new())).unwrap();
        }
        write(&document)
    }

    #[test]
    fn a_read_in_shards_or_with_a_visitor_is_no_whole_drawing_read_as_stored() {
        for mode in [ReadMode::Visitor, ReadMode::OneShard] {
            let document = read_as_stored(BLOCK_2007, mode).unwrap();
            assert!(!document.is_read_as_stored());
            assert!(document.dwg_rebuildings().is_empty());
        }
        let source = several_entities();
        for decoders in [1, 2] {
            let mut shards = 0;
            stored_reader(&source).read_sharded_parallel(1, decoders, |outcome| {
                assert!(!outcome.document.is_read_as_stored());
                assert!(outcome.document.dwg_rebuildings().is_empty());
                assert!(outcome.stats.diagnostics.iter().all(|found| found.code != NOT_WRITTEN_BACK));
                shards += 1;
                Ok(())
            }).unwrap();
            assert!(shards > 1, "{decoders} decoders: {shards} shards");
        }
    }

    #[test]
    fn a_clone_says_and_writes_what_the_document_does() {
        for source in [BLOCK_2007, BLOCK_2013, ANNOTATIVE] {
            let document = read_stored(source).unwrap();
            let clone = document.clone();
            assert!(clone.is_read_as_stored());
            assert_eq!(clone.dwg_unwritten_parts(), document.dwg_unwritten_parts());
            assert!(write(&clone) == write(&document));
        }
    }

    /// The marks of the read are lost, and the drawing is written as one that
    /// was read without them: here a layout gets its overall viewport.
    #[cfg(feature = "serde")]
    #[test]
    fn a_document_from_json_says_nothing_of_its_reading() {
        let read = read_stored(BLOCK_2007).unwrap();
        assert!(read.is_read_as_stored() && !read.dwg_unwritten_parts().is_empty());
        let json = serde_json::to_string(&read).unwrap();
        let back: CadDocument = serde_json::from_str(&json).unwrap();
        assert!(!back.is_read_as_stored());
        assert!(back.dwg_rebuildings().is_empty() && back.dwg_unwritten_parts().is_empty());
        // The layout without an overall viewport tells how it is written.
        let mut doc = CadDocument::with_version(AC1032);
        let (layout, block, authored) = authored_viewport_only(&mut doc, "Unopened", 0);
        let read = read_stored(&write(&doc)).unwrap();
        let back: CadDocument = serde_json::from_str(&serde_json::to_string(&read).unwrap()).unwrap();
        let viewports = |doc: &CadDocument| raw_layout_viewports(&RawDrawing::read(&write(doc)), layout, block).2;
        assert_eq!(viewports(&read).into_keys().collect::<Vec<_>>(), [authored]);
        assert_eq!(viewports(&back).len(), 2, "written as after an ordinary read");
    }

    const VERSION_MARK: &str = "ACAD_MLEADERVER";

    /// The multileader styles of a file, each with whether its own data has the
    /// version mark, and how often the file registers the mark's application.
    fn marked_styles(file: &[u8]) -> (BTreeMap<u64, bool>, usize) {
        let raw = RawDrawing::read(file);
        let apps = raw.named_records("APPID", VERSION_MARK);
        let styles = raw.inventory().into_iter().filter(|(_, kind)| kind.starts_with("MLEADERSTYLE"));
        let styles = styles.map(|(handle, _)| {
            let (code, mut frame) = raw.record(handle);
            let data = raw.objects.read_common_non_entity_data(&mut frame, code).common.eed_raw;
            (handle, data.iter().any(|(app, _)| apps.contains_key(app)))
        }).collect();
        (styles, apps.len())
    }

    fn change_style(doc: &mut CadDocument, handle: u64) {
        let Some(ObjectType::MultiLeaderStyle(style)) = doc.objects.get_mut(&Handle::new(handle)) else {
            panic!("no multileader style {handle:X}")
        };
        style.description = "changed".into();
    }

    fn add_style_like(doc: &mut CadDocument, handle: u64) -> u64 {
        let Some(ObjectType::MultiLeaderStyle(mut style)) = doc.objects.get(&Handle::new(handle)).cloned() else {
            panic!("no multileader style {handle:X}")
        };
        style.handle = doc.allocate_handle();
        style.name = "Added".into();
        let (added, owner) = (style.handle, style.owner_handle);
        doc.objects.insert(added, ObjectType::MultiLeaderStyle(style));
        let Some(ObjectType::Dictionary(styles)) = doc.objects.get_mut(&owner) else { panic!("no styles") };
        styles.add_entry("Added", added);
        added.value()
    }

    /// A style without the version mark of its record is left so, and nothing
    /// is registered for it. One that a caller adds or changes gets the mark in
    /// the same save. That holds also where the file registers the mark's
    /// application already.
    #[test]
    fn a_multileader_style_without_a_version_mark_gets_one_only_where_it_changed() {
        let fixture = include_bytes!("fixtures/subentity-data/subentities-AC1015.dwg");
        let (styles, apps) = marked_styles(fixture);
        assert_eq!((styles.values().collect::<Vec<_>>(), apps), (vec![&false], 0));
        let style = *styles.keys().next().unwrap();
        let mut doc = read_stored(fixture).unwrap();
        let mut app = AppId::new(VERSION_MARK);
        app.handle = doc.allocate_handle();
        doc.app_ids.add(app).unwrap();
        let registered = write(&doc);
        assert_eq!(marked_styles(&registered), (styles.clone(), 1), "the application, and no mark");
        for (source, apps) in [(&fixture[..], 0), (&registered[..], 1)] {
            check_index_is_kept(source);
            let read = || read_stored(source).unwrap();
            assert_eq!(marked_styles(&write(&read())), (styles.clone(), apps), "alone");

            let mut doc = read();
            let added = add_style_like(&mut doc, style);
            let (found, registrations) = marked_styles(&write(&doc));
            assert_eq!(found, BTreeMap::from([(style, false), (added, true)]), "beside an added one");
            assert_eq!(registrations, 1, "beside an added one");

            let mut doc = read();
            change_style(&mut doc, style);
            assert_eq!(marked_styles(&write(&doc)), (BTreeMap::from([(style, true)]), 1), "changed");

            let ordinary = marked_styles(&rewrite_ordinary(source));
            assert_eq!(ordinary, (BTreeMap::from([(style, true)]), 1), "an ordinary read");
            for version in [AC1018, AC1021] {
                let mut doc = read();
                doc.version = version;
                let written = marked_styles(&write(&doc));
                assert_eq!(written, (BTreeMap::from([(style, true)]), 1), "written as {version:?}");
            }
        }
    }

    /// A caller makes the first of a stored attribute's lines multiline again:
    /// its record is replaced and not named twice.
    #[test]
    fn a_first_line_made_multiline_again_has_one_record() {
        let mut doc = CadDocument::with_version(AC1021);
        let handle = add_masked_definition(&mut doc, "SOURCE", "Source first line\\PSource second line");
        let mut doc = read_stored(&write(&doc)).unwrap();
        let text = "Changed first line\\PChanged second line";
        let Some(EntityType::AttributeDefinition(def)) = doc.get_entity_mut(Handle::new(handle)) else {
            panic!("no definition")
        };
        assert!(!def.is_multiline);
        let mut mtext = MText::with_value(text, Vector3::ZERO);
        mtext.background_fill_flags = 3;
        mtext.background_scale = 1.2;
        def.default_value = text.into();
        def.is_multiline = true;
        def.mtext_flag = MTextFlag::ConstantMultiLine;
        def.embedded_mtext = Some(Box::new(mtext));
        let written = RawDrawing::read(&write(&doc));
        assert_masked_attribute(&written, handle, text);
        let (code, mut frame) = written.record(handle);
        let dictionary = written.objects.read_common_entity_data(&mut frame, code).xdictionary_handle.unwrap();
        let (code, mut frame) = written.record(dictionary);
        written.objects.read_common_non_entity_data(&mut frame, code);
        let entries = read_dictionary(&mut frame, written.dwg_version()).entries;
        assert_eq!(entries.iter().filter(|entry| entry.name == "ACAD_MLATT").count(), 1);
    }

    // ── The parts that a save does not give back ────────────────────────────

    fn listed(document: &CadDocument) -> Vec<(DwgPartId, u64, DwgUnwrittenKind)> {
        document.dwg_unwritten_parts().iter().map(|part| (part.id.clone(), part.length, part.kind)).collect()
    }

    fn lost(parts: &[Part]) -> Vec<(DwgPartId, u64, DwgUnwrittenKind)> {
        parts.iter().map(|part| {
            (DwgPartId::Name(part.name.clone()), part.length, DwgUnwrittenKind::CannotBeGivenBack)
        }).collect()
    }

    #[test]
    fn the_document_lists_the_parts_that_a_save_does_not_give_back() {
        for source in [BLOCK_2007, BLOCK_2013] {
            let history = stated_parts(source).into_iter().find(|part| part.name == HISTORY).unwrap();
            let expected = [(DwgPartId::Name(HISTORY.into()), history.length, DwgUnwrittenKind::LeftOutByDesign)];
            for document in [read_ordinary(source), read_stored(source).unwrap()] {
                assert_eq!(listed(&document), expected);
                assert_eq!(listed(&document.clone()), expected);
                assert!(!document.dwg_unwritten_parts()[0].reason.is_empty());
            }
        }
        let parts = [Part::new(MACROS, 5213), Part::new(SIGNATURE, 391), Part::new("Vendor:Notes", 0)];
        for version in [AC1018, AC1021, AC1032] {
            let source = with_parts(version, &parts);
            let mut named = listed(&read_ordinary(&source));
            named.sort_by_key(|part| std::cmp::Reverse(part.1));
            assert_eq!(named, lost(&parts), "{version:?}");
            assert!(read_ordinary(&small_paged_source(version)).dwg_unwritten_parts().is_empty());
        }
        let (source, parts) = with_unknown_numbers(true);
        let mut numbers: Vec<_> = parts.iter().map(|part| {
            let number = DwgPartId::Number(part.name.parse().unwrap());
            (number, part.length, DwgUnwrittenKind::CannotBeGivenBack)
        }).collect();
        // Behind a head whose checksum is not compared the second header is
        // made anew. Its locator is between the two.
        numbers.splice(1..1, lost(&[Part::new(AUX_HEADER, 123)]));
        assert_eq!(listed(&read_ordinary(&source)), numbers);
        assert!(CadDocument::new().dwg_unwritten_parts().is_empty());
    }

    /// A drawing with the macro project `bytes`.
    fn with_project(version: DxfVersion, bytes: &[u8]) -> Vec<u8> {
        use acadrust::objects::{ClassObject, ClassObjectData, VbaProject};

        let mut doc = CadDocument::with_version(version);
        let (handle, root) = (doc.allocate_handle(), doc.header.named_objects_dict_handle);
        let storage = StructuredStoragePayload::decode(bytes);
        let mut object = ClassObject::new(ClassObjectData::VbaProject(Box::new(VbaProject { storage })));
        (object.handle, object.owner) = (handle, root);
        doc.objects.insert(handle, ObjectType::ClassObject(object));
        let Some(ObjectType::Dictionary(root)) = doc.objects.get_mut(&root) else { panic!("a root") };
        root.add_entry("VBAProject", handle);
        write(&doc)
    }

    /// The ordinary read takes a macro project and a save writes it. Nothing
    /// is told where the save writes the bytes of the file, and that they are
    /// others where it does not. A read as stored refuses either.
    #[test]
    fn a_macro_project_is_told_where_a_save_writes_other_bytes() {
        let mut compound = CompoundFile::default();
        compound.root.entries.push(CompoundEntry::Stream(CompoundStream {
            name: "PROJECT".into(), class_id: [0; 16], state_bits: 0, creation_time: 0, modified_time: 0,
            content: CompoundStreamContent::decode("PROJECT", &[7; 5000]),
        }));
        let project = StructuredStoragePayload::decode(&compound.encode()).encode();
        for version in AC18_CONTAINER.into_iter().chain([AC1021]) {
            let source = with_project(version, &project);
            let bytes = section_bytes(&source, MACROS).unwrap();
            assert_eq!(bytes.len(), project.len() + 20, "{version:?}");
            assert!(tellings(&source).is_empty(), "{version:?}: {:?}", tellings(&source));
            assert!(listed(&read_ordinary(&source)).is_empty(), "{version:?}");
            assert!(section_bytes(&rewrite_ordinary(&source), MACROS).unwrap() == bytes, "{version:?}");
            assert!(read_stored(&source).unwrap_err().contains(MACROS), "{version:?}");

            // Six bytes of a compound file's head are reserved.
            let mut reserved = bytes.clone();
            reserved[16 + 34..16 + 40].fill(0x5a);
            let longer = [&bytes[..], &[0; 4]].concat();
            for (other, said) in [(reserved, "other bytes of the same length"), (longer, "another length")] {
                let source = repack(&source, version, &[], Some((MACROS, &other)));
                assert!(section_bytes(&source, MACROS).unwrap() == other, "{version:?}");
                let part = stated_parts(&source).into_iter().find(|part| part.name == MACROS).unwrap();
                let told = tellings(&source);
                let whole = format!(
                    "{MACROS}: part {MACROS} of {} bytes (a macro project, which a save does not give back as it \
                     was stored) is written back otherwise than it was stored, with {said}",
                    part.length
                );
                assert_eq!(told, [whole], "{version:?}");
                assert_eq!(listed(&read_ordinary(&source)), lost(&[part]), "{version:?}");
                assert!(section_bytes(&rewrite_ordinary(&source), MACROS).unwrap() == bytes, "{version:?}");
                assert!(read_stored(&source).unwrap_err().contains(MACROS), "{version:?}");
            }
        }
    }

    /// A record that holds the project within itself: the part beside it is not
    /// read, and a save writes one from the record all the same.
    #[test]
    fn a_macro_project_within_its_record_is_told_by_what_a_save_writes() {
        const PROJECT: &[u8] = b"macro";
        for version in AC18_CONTAINER.into_iter().chain([AC1021]) {
            let mut doc = CadDocument::with_version(version);
            doc.dwg_source_version = Some(version);
            let record = raw_record(&doc, 81, false, 0, |w| {
                w.write_bit_long(PROJECT.len() as i32);
                w.write_bytes(PROJECT);
            });
            let base = record.write_into(doc, "VBA_PROJECT", false);
            let other = repack(&base, version, &[Part::new(MACROS, 700)], None);
            let written = [&[0; 8][..], &[5, 0, 0, 0], &[0x19, 0, 0, 0], PROJECT, &[0; 4]].concat();
            assert!(section_bytes(&rewrite_ordinary(&other), MACROS).unwrap() == written, "{version:?}");
            let told = tellings(&other);
            assert!(told.len() == 1 && told[0].ends_with("written back otherwise than it was stored, with another length"), "{version:?}: {told:?}");
            assert_eq!(listed(&read_ordinary(&other)).len(), 1, "{version:?}");
            let same = repack(&other, version, &[], Some((MACROS, &written)));
            assert_eq!(tellings(&same), [""; 0], "{version:?}");
            assert!(listed(&read_ordinary(&same)).is_empty(), "{version:?}");
            assert!(read_stored(&same).unwrap_err().contains(MACROS), "{version:?}");
        }
    }

    /// A project of which nothing is told takes no place among the diagnostics,
    /// and one that is told has its own, however many parts come behind it.
    #[test]
    fn a_macro_project_takes_a_place_among_the_diagnostics_only_where_it_is_told() {
        use acadrust::io::read::MAX_READ_DIAGNOSTICS;
        const ROOM: usize = MAX_READ_DIAGNOSTICS - 1;
        let parts: Vec<_> = (0..ROOM).map(|n| Part::new(&format!("Vendor:Part{n}"), 1)).collect();
        let same = repack(&with_project(AC1032, b"macro"), AC1032, &parts, None);
        let told = |source: &[u8]| {
            DwgReader::from_stream(Cursor::new(source)).read_with_stats().unwrap().stats.diagnostics
        };
        let names = |parts: &[Part]| parts.iter().map(|part| Some(part.name.clone())).collect::<Vec<_>>();
        let sections = |source| told(source).into_iter().map(|found| found.section).collect::<Vec<_>>();
        assert_eq!(sections(&same), names(&parts));
        let other = repack(&same, AC1032, &[], Some((MACROS, &[7; 30])));
        let found = told(&other);
        assert_eq!(found.len(), MAX_READ_DIAGNOSTICS);
        assert_eq!(found[0].section.as_deref(), Some(MACROS));
        assert_eq!(sections(&other)[1..ROOM], names(&parts[..ROOM - 1]));
        assert_eq!(found[ROOM].code, "diagnostic-limit-reached");
    }

    /// More parts than a read has room for among its diagnostics.
    #[test]
    fn the_list_and_the_refusal_count_more_parts_than_the_diagnostics_hold() {
        use acadrust::io::read::MAX_READ_DIAGNOSTICS;
        const COUNT: usize = 1203;
        let parts: Vec<_> = (0..COUNT).map(|n| Part::new(&format!("Vendor:Part{n}"), n as u64 % 3)).collect();
        let source = with_parts(AC1032, &parts);
        let outcome = DwgReader::from_stream(Cursor::new(&source)).read_with_stats().unwrap();
        assert_eq!(listed(&outcome.document), lost(&parts));
        let diagnostics = &outcome.stats.diagnostics;
        assert_eq!(diagnostics.len(), MAX_READ_DIAGNOSTICS);
        assert_eq!(diagnostics.last().unwrap().code, "diagnostic-limit-reached");
        assert!(diagnostics[..MAX_READ_DIAGNOSTICS - 1].iter().all(|found| found.code == NOT_WRITTEN_BACK));
        let error = read_stored(&source).unwrap_err();
        let named = parts.iter().filter(|part| part.mentions(&error) > 0).count();
        assert!(named > 0, "{error}");
        assert!(holds_word(&error, &format!("and {} more", COUNT - named)), "{error}");
    }

    /// Two parts without a name, in a list that numbers its entries.
    #[test]
    fn the_two_nameless_parts_of_a_drawing_are_told_by_number_and_refused() {
        let source = include_bytes!("r2004_short_header_trailer.dwg");
        let ordinary = read_ordinary(source);
        let lost: Vec<_> =
            listed(&ordinary).into_iter().filter(|part| part.2 == DwgUnwrittenKind::CannotBeGivenBack).collect();
        assert_eq!(lost, [(18, 2250), (19, 10240)].map(|(number, length)| {
            (DwgPartId::Number(number), length, DwgUnwrittenKind::CannotBeGivenBack)
        }));
        let told = tellings(source);
        assert_eq!(told.len(), 2, "{told:?}");
        for (text, number, length) in [(&told[0], "18", "2250"), (&told[1], "19", "10240")] {
            assert!(holds_word(text, number) && holds_word(text, length), "{text}");
        }
        let error = read_stored(source).unwrap_err();
        assert!(["18", "2250", "19", "10240"].iter().all(|word| holds_word(&error, word)), "{error}");
        assert!(!error.contains(NOT_SUPPLIED), "{error}");
    }

    #[test]
    fn an_entry_without_a_name_is_a_part_unless_it_states_neither_bytes_nor_pages() {
        for version in [AC1018, AC1021, AC1032] {
            let base = small_paged_source(version);
            for (length, page, told) in [(0, false, false), (391, false, true), (0, true, true), (391, true, true)] {
                let mut paged = Paged::take(&base, version, SUMMARY);
                let mut entry = paged.entries[paged.at].clone();
                entry.name.clear();
                // The number that a list of AC1018 gives the entry; no place in it.
                entry.hash_code = 77;
                entry.compressed_size = length;
                if !page {
                    entry.pages.clear();
                    entry.page_count = 0;
                }
                paged.entries.insert(2, entry);
                paged.at += usize::from(paged.at >= 2);
                let source = paged.lay();
                let id = if version == AC1021 { DwgPartId::Place(3) } else { DwgPartId::Number(77) };
                let expected = if told { vec![(id, length, DwgUnwrittenKind::CannotBeGivenBack)] } else { vec![] };
                let label = format!("{version:?}, {length} bytes, page {page}");
                assert_eq!(listed(&read_ordinary(&source)), expected, "{label}");
                assert_eq!(tellings(&source).len(), usize::from(told), "{label}");
                match read_stored(&source) {
                    Ok(_) => assert!(!told, "{label}"),
                    Err(error) => {
                        let word = if version == AC1021 { "place 3" } else { "number 77" };
                        assert!(told && holds_word(&error, word), "{label}: {error}");
                    }
                }
            }
        }
    }

    const WITH_MANIFEST: [&str; 12] = [
        "datatable/point_object_id.dwg",
        "fixtures/annotative-mtext-columns/annotative-columns-2004.dwg",
        "fixtures/annotative-mtext-columns/annotative-columns-2007.dwg",
        "fixtures/annotative-mtext-columns/annotative-columns-2018.dwg",
        "fixtures/annotative-mtext-columns/annotative-columns-single-2007.dwg",
        "fixtures/issue1583/annotative-block-2007.dwg",
        "fixtures/issue1583/annotative-block-2013.dwg",
        "fixtures/issue1583/annotative-block-2018.dwg",
        "fixtures/issue1583/annotative-mixed-2007.dwg",
        "fixtures/issue1583/annotative-single-2007.dwg",
        "fixtures/issue1583/annotative_2007.dwg",
        "fixtures/issue177/annotative_2018.dwg",
    ];

    #[test]
    fn drawings_with_a_list_of_files_are_read_and_written_with_it() {
        for path in WITH_MANIFEST {
            let source = std::fs::read(format!("tests/{path}")).unwrap();
            let manifest = section_bytes(&source, MANIFEST).unwrap();
            let document = read_as_stored(&source, ReadMode::Ordinary).unwrap_or_else(|error| panic!("{path}: {error}"));
            assert!(section_bytes(&write(&document), MANIFEST).unwrap() == manifest, "{path}");
            let told = document.dwg_unwritten_parts().iter().any(|part| part.id == DwgPartId::Name(MANIFEST.into()));
            assert!(!told, "{path}");
        }
    }

    /// Stored as no save writes it, or named twice, the list would be left out.
    #[test]
    fn a_list_of_files_that_is_not_carried_is_told_and_refused() {
        for (source, version) in [(COLUMNS_2004, AC1018), (COLUMNS_SINGLE, AC1021), (BLOCK_2013, AC1027)] {
            let sound = Paged::take(source, version, MANIFEST);
            const STORED: &str = "stored in a way this library does not write";
            let edits: [(&str, usize, &str, &dyn Fn(&mut Paged)); 6] = [
                ("as it was", 0, "", &|_| ()),
                ("another page size", 1, STORED, &|paged| paged.entry().decompressed_size += 32),
                ("another way of storing", 1, STORED, &|paged| paged.entry().encoding = 1),
                ("marked", 1, STORED, &|paged| paged.entry().encrypted = 2),
                ("named twice", 2, "names more than once", &|paged| {
                    let entry = paged.entry().clone();
                    paged.entries.push(entry);
                }),
                ("a page of zeros left out in its middle", 1, "without its pages of zeros", &|paged| {
                    paged.leave_out_the_middle();
                }),
            ];
            for (what, count, reason, edit) in edits {
                // A list of AC1021 has each page: they lie one behind the other.
                if version == AC1021 && reason.contains("zeros") { continue; }
                let mut paged = sound.clone();
                edit(&mut paged);
                let file = paged.lay();
                let label = format!("{version:?}, {what}");
                let told = tellings(&file);
                assert_eq!(told.len(), count, "{label}: {told:?}");
                assert!(told.iter().all(|text| text.contains(MANIFEST) && text.contains(reason)), "{label}: {told:?}");
                match read_as_stored(&file, ReadMode::Ordinary) {
                    Ok(_) => assert_eq!(count, 0, "{label}"),
                    Err(error) => {
                        let error = error.to_string();
                        assert_eq!(error.matches(MANIFEST).count(), count, "{label}: {error}");
                        assert_eq!(error.matches(reason).count(), count, "{label}: {error}");
                    }
                }
            }
        }
    }

    /// Several shards are asked no less than a whole read, before the first of
    /// them is handed out.
    #[test]
    fn a_list_of_files_that_is_not_carried_refuses_a_read_in_shards() {
        let mut document = read_ordinary(BLOCK_2013);
        for _ in 0..4 {
            document.add_entity(EntityType::Circle(Circle::new())).unwrap();
        }
        let mut paged = Paged::take(&write(&document), AC1027, MANIFEST);
        let shards = |file: &[u8]| {
            let mut shards = 0;
            let read = stored_reader(file).read_sharded(1, |_| { shards += 1; Ok(()) });
            (shards, read.err().map(|error| error.to_string()))
        };
        let (count, error) = shards(&paged.lay());
        assert!(count > 1 && error.is_none(), "{count} shards, {error:?}");
        paged.leave_out_the_middle();
        let (count, error) = shards(&paged.lay());
        assert_eq!(count, 0);
        assert!(error.is_some_and(|error| error.contains("without its pages of zeros")));
    }

    /// Where the file lists fewer pages than it states, it does not supply the
    /// list whole. That is no way of storing.
    #[test]
    fn a_list_of_files_whose_pages_are_not_all_listed_is_not_supplied() {
        let mut paged = Paged::take(COLUMNS_SINGLE, AC1021, MANIFEST);
        let mut entry = paged.entries.remove(paged.at);
        entry.page_count += 1;
        paged.entries.push(entry);
        paged.at = paged.entries.len() - 1;
        let file = paged.lay();
        assert_eq!(tellings(&file), [""; 0]);
        let error = read_stored(&file).unwrap_err();
        assert!(error.contains(NOT_SUPPLIED) && error.contains(MANIFEST), "{error}");
    }

    /// A constraint names the edges of a polyline by numbers that its vertices
    /// lack in the file. The reader sets them right, in that record alone.
    #[test]
    fn a_polyline_that_a_constraint_numbers_keeps_its_place_beside_untouched_records() {
        use acadrust::objects::{
            AssocDependency, AssocGeomDependency, AssocPersistentSubentId, AssociativeData, AssociativeObject,
        };
        use acadrust::entities::{LwPolyline, LwVertex};
        let mut doc = CadDocument::with_version(AC1032);
        let [numbered, other] = [0.0, 50.0].map(|x| {
            let mut polyline = LwPolyline::new();
            for n in 0..3 {
                polyline.vertices.push(LwVertex::from_coords(x + 10.0 * f64::from(n), f64::from(n % 2)));
            }
            doc.add_entity(EntityType::LwPolyline(polyline)).unwrap()
        });
        let circle = doc.add_entity(EntityType::Circle(Circle::new())).unwrap();
        for (from, to) in [(20, 21), (21, 22)] {
            let handle = doc.allocate_handle();
            doc.objects.insert(handle, ObjectType::Associative(AssociativeObject {
                handle,
                owner: doc.header.named_objects_dict_handle,
                dxf_name: "ACDBASSOCGEOMDEPENDENCY".into(),
                cpp_class_name: "AcDbAssocGeomDependency".into(),
                data: AssociativeData::GeomDependency(Box::new(AssocGeomDependency {
                    dependency: AssocDependency { dependent_on: numbered, ..Default::default() },
                    persistent_subent: AssocPersistentSubentId {
                        class_name: "AcDbAssocEdgePersSubentId".into(),
                        values: vec![0, from, to],
                        ..Default::default()
                    },
                    ..Default::default()
                })),
                ..Default::default()
            }));
        }
        let source = write(&doc);
        let ids = |doc: &CadDocument, handle| match doc.get_entity(handle) {
            Some(EntityType::LwPolyline(polyline)) => polyline.vertices.iter().map(|v| v.vertex_id).collect::<Vec<_>>(),
            _ => panic!("no polyline {handle}"),
        };
        let read = read_stored(&source).unwrap();
        assert!(read.is_read_as_stored() && read.dwg_rebuildings().is_empty());
        assert_eq!((ids(&read, numbered), ids(&read, other)), (vec![20, 21, 22], vec![0; 3]));
        let stored = |handle| read.get_entity(handle).unwrap().common().raw_record.is_some();
        assert_eq!([numbered, other, circle].map(stored), [false, true, true]);
        check_index_is_kept(&source);
        let bytes = |file: &[u8], handle: Handle| RawDrawing::read(file).record(handle.value()).1.raw_merged_data();
        let written = write(&read);
        for handle in [other, circle] { assert_eq!(bytes(&written, handle), bytes(&source, handle), "{handle}"); }
        assert_ne!(bytes(&written, numbered), bytes(&source, numbered));
    }

    /// The entry and the page agree that no page holds the first bytes. The
    /// ordinary reading does not take such a list.
    #[test]
    fn a_list_of_files_whose_first_bytes_no_page_holds_is_not_supplied() {
        for version in [AC1018, AC1027] {
            let mut doc = read_ordinary(if version == AC1018 { COLUMNS_2004 } else { BLOCK_2013 });
            for _ in 0..4 {
                doc.add_entity(EntityType::Circle(Circle::new())).unwrap();
            }
            let mut paged = Paged::take(&write(&doc), version, MANIFEST);
            let part = section_bytes(&paged.base, MANIFEST).unwrap();
            assert!(part.len() > 16);
            let page = ac18_page(&ac18_packed(&part[16..]), 16);
            paged.set_page(page, part.len(), 0, 2);
            paged.page().offset = 16;
            let file = paged.lay();
            assert!(section_bytes(&rewrite_ordinary(&file), MANIFEST).is_err(), "{version:?}: taken");
            let mut shards = 0;
            let sharded = stored_reader(&file).read_sharded(1, |_| { shards += 1; Ok(()) });
            assert_eq!(shards, 0, "{version:?}");
            for error in [read_stored(&file).unwrap_err(), sharded.map(|_| ()).unwrap_err().to_string()] {
                assert!(error.contains(NOT_SUPPLIED) && error.contains(MANIFEST), "{version:?}: {error}");
            }
        }
    }

    /// A shard leaves a sound list out on purpose, which is nothing to tell.
    #[test]
    fn shards_tell_nothing_of_a_sound_list_of_files() {
        let mut held = Vec::new();
        DwgReader::from_stream(Cursor::new(several_entities())).read_sharded(1, |outcome| {
            assert!(outcome.stats.diagnostics.iter().all(|found| found.code != NOT_WRITTEN_BACK));
            assert!(outcome.document.dwg_unwritten_parts().iter().all(|part| {
                part.kind == DwgUnwrittenKind::LeftOutByDesign
            }));
            held.push(outcome.document.has_dwg_xref_manifest());
            Ok(())
        }).unwrap();
        assert!(held.len() > 1 && held.iter().all(|held| !held), "{held:?}");
    }

    // ── What the file supplies ──────────────────────────────────────────────

    /// A list of dependencies marked 2 is read as plain. Whole, with its last
    /// four bytes left to the container as zeros, it is read; with a page that
    /// fails its check it is refused.
    #[test]
    fn a_marked_list_of_dependencies_is_checked_like_the_others() {
        for version in [AC1018, AC1032] {
            let base = rich_source(version);
            let mut paged = Paged::take(&base, version, FILES);
            let bytes = section_bytes(&base, FILES).unwrap();
            assert!(bytes.len() <= 128 && bytes.ends_with(&[0; 4]), "{version:?}: {}", bytes.len());
            let paged_to = bytes.len() - 4;
            let page = ac18_page(&ac18_packed(&bytes[..paged_to]), 0);
            paged.entry().decompressed_size = paged_to as u64;
            paged.entry().encrypted = 2;
            paged.entry().encoding = 2;
            paged.pages[0].record = page.len() as i64;
            paged.pages[0].bytes = page;
            let sound = paged.lay();
            assert_eq!(info_of(&sound).section_descriptors[paged.at].encrypted, 2);
            let document = read_stored(&sound).unwrap_or_else(|error| panic!("{version:?}: {error}"));
            assert_eq!(document.file_dependencies.len(), 1);
            assert_eq!(section_bytes(&write(&document), FILES).unwrap(), bytes);
            paged.pages[0].bytes[24] ^= 1;
            let error = read_stored(&paged.lay()).unwrap_err();
            assert!(error.contains(NOT_SUPPLIED) && error.contains(FILES), "{version:?}: {error}");
        }
    }

    /// Zeros are left out wherever a list of pages has none for them, in the
    /// middle of a part too. The file supplies them so.
    #[test]
    fn a_page_of_zeros_left_out_in_the_middle_of_a_part_is_supplied() {
        for version in [AC1018, AC1024, AC1032] {
            let mut paged = Paged::take(&rich_source(version), version, SUMMARY);
            let first = section_bytes(&paged.base, SUMMARY).unwrap();
            let size = first.len().next_multiple_of(32);
            let last = vec![b'x'; size];
            let page = ac18_page(&ac18_packed(&first), 0);
            paged.set_page(page, size, 0, 2);
            paged.entry().decompressed_size = size as u64;
            paged.entry().compressed_size = 3 * size as u64;
            let mut page = ac18_page(&ac18_packed(&last), 2 * size as u64);
            let mut listed = paged.page().clone();
            listed.page_number = FIRST_ID + 1;
            listed.offset = 2 * size as u64;
            paged.entry().pages.push(listed);
            paged.entry().page_count = 2;
            // The first page gives its whole size.
            let mut whole = first.clone();
            whole.resize(size, 0);
            paged.pages[0].bytes = ac18_page(&ac18_packed(&whole), 0);
            paged.pages[0].record = paged.pages[0].bytes.len() as i64;
            let record = page.len() as i64;
            paged.pages.push(Page { id: FIRST_ID + 1, bytes: page.clone(), record });
            let source = paged.lay();
            assert_eq!(section_bytes(&source, SUMMARY).unwrap(), [whole, vec![0; size], last].concat());
            read_stored(&source).unwrap_or_else(|error| panic!("{version:?}: {error}"));
            page[24] ^= 1;
            paged.pages[1].bytes = page;
            let error = read_stored(&paged.lay()).unwrap_err();
            assert!(error.contains(NOT_SUPPLIED) && error.contains(SUMMARY), "{version:?}: {error}");
        }
    }

    /// Drawings that AutoCAD saved have no page for the end of these two parts.
    /// What the file states of them is held against their pages no more than
    /// that: the end is zeros, and the drawing is read.
    #[test]
    fn classes_and_a_data_store_without_their_last_page_are_supplied() {
        for (version, source, name) in [
            (AC1024, rich_source(AC1024), CLASSES),
            (AC1032, rich_source(AC1032), CLASSES),
            (AC1027, BLOCK_2013.to_vec(), DATA_STORE),
        ] {
            let mut paged = Paged::take(&source, version, name);
            let part = section_bytes(&source, name).unwrap();
            let entry = paged.entry();
            let paged_to = entry.pages.len() as u64 * entry.decompressed_size;
            assert!(part.len() as u64 <= paged_to);
            entry.compressed_size = paged_to + 100;
            let file = paged.lay();
            let longer = section_bytes(&file, name).unwrap();
            assert_eq!(longer.len() as u64, paged_to + 100, "{version:?} {name}");
            assert!(longer.starts_with(&part) && longer[part.len()..].iter().all(|&byte| byte == 0));
            let document = read_stored(&file).unwrap_or_else(|error| panic!("{version:?} {name}: {error}"));
            assert!(document.entities().eq(read_stored(&source).unwrap().entities()), "{version:?} {name}");
        }
    }

    fn read_within(source: &[u8], budget: usize) -> Result<CadDocument, DxfError> {
        let options = DwgReadOptions::default().with_max_decompressed_bytes(budget);
        DwgReader::from_stream_with_options(Cursor::new(source), options).with_stored_form().read()
    }

    /// The least limit with which a drawing is read as it is stored.
    fn least_room(source: &[u8]) -> usize {
        let (mut low, mut high) = (0, 1 << 26);
        read_within(source, high).unwrap();
        while low + 1 < high {
            let middle = (low + high) / 2;
            if read_within(source, middle).is_ok() { high = middle } else { low = middle }
        }
        high
    }

    /// The reading does not charge the preview, and has the header once: that
    /// both are checked as well takes no more room than the reading.
    #[test]
    fn a_check_needs_no_room_that_the_reading_does_not() {
        use acadrust::document::{Preview, PreviewFormat};
        for version in [AC1015, AC1021, AC1032] {
            let source = rich_source(version);
            let least = least_room(&source);
            let mut doc = read_ordinary(&source);
            let mut picture = vec![0; 40 + 1024 + 4096];
            for (at, value) in [(0, 40), (4, 64), (8, 64), (12, 1), (14, 8)] { picture[at] = value; }
            assert!(picture.len() < least);
            doc.preview = Some(Preview { format: PreviewFormat::Bmp, data: picture });
            let with_picture = write(&doc);
            assert!(read_within(&with_picture, least).unwrap().preview.is_some(), "{version:?}");
            if version == AC1015 { continue; }

            // The third part, for which the header is asked, takes room for
            // itself alone, and none for a header read again.
            let mut paged = Paged::take(&source, version, FREE);
            paged.entries.remove(paged.at);
            paged.pages.clear();
            let header = section_bytes(&source, HEADER).unwrap().len();
            let without = least_room(&paged.lay());
            assert!(least < without + header, "{version:?}: {least}, without the part {without}");
        }
    }

    /// Whatever room the caller gives, the drawing is read whole or refused for
    /// want of room; no part is made anew for it.
    #[test]
    fn a_budget_that_runs_out_refuses_the_read() {
        for version in [AC1015, AC1021, AC1032] {
            let source = rich_source(version);
            let read = |budget| read_within(&source, budget);
            let whole = write(&read_stored(&source).unwrap());
            let high = least_room(&source);
            // Below the least room that does, each budget that ends in another
            // part of the read is met in steps of the smallest part.
            let mut refused = 0;
            for budget in (0..high).rev().step_by(7).take(4000) {
                let error = read(budget).err().unwrap_or_else(|| panic!("{version:?}: {budget} of {high}"));
                assert!(error.to_string().contains("max_decompressed_bytes"), "{version:?}: {error}");
                refused += 1;
            }
            assert!(write(&read(high).unwrap()) == whole, "{version:?}: the least budget");
            println!("BUDGET\t{version:?}\tleast {high}\trefused {refused}");
        }
    }

    /// The head does not say how many locators it holds.
    #[test]
    fn a_head_with_a_count_of_locators_that_cannot_be_is_refused() {
        for version in [AC1012, AC1014, AC1015] {
            for count in [0, 257, i32::MAX, -1] {
                let mut source = rich_source(version);
                source[0x15..0x19].copy_from_slice(&count.to_le_bytes());
                let error = read_stored(&source).err().unwrap_or_else(|| panic!("{version:?}, {count}: read"));
                assert!(error.contains(BEGINNING), "{version:?}, {count}: {error}");
            }
        }
    }

    /// The head's checksum covers the places and lengths of the parts.
    #[test]
    fn a_head_whose_checksum_fails_is_refused() {
        for version in [AC1012, AC1014, AC1015] {
            let mut source = rich_source(version);
            let end = 0x19 + 9 * number_at(&source, 0x15, 4) as usize;
            source[end] ^= 1;
            let error = read_stored(&source).err().unwrap_or_else(|| panic!("{version:?}: read"));
            assert!(error.contains(NOT_SUPPLIED), "{version:?}: {error}");
        }
    }

    // ── Files put together for the sweep ────────────────────────────────────

    fn rich_source(version: DxfVersion) -> Vec<u8> {
        let mut doc = CadDocument::with_version(version);
        doc.summary_info.title = "Title".into();
        doc.header.template_description = "Description".into();
        doc.header.measurement = 1;
        if version >= AC1018 {
            doc.file_dependencies.push(FileDependency {
                feature: "Font".into(), file_name: "font.shx".into(), found_path: String::new(),
                fingerprint_guid: None, version_guid: None, timestamp: 0, file_size: 0,
                affects_graphics: false, reference_count: 0,
            });
        }
        doc.add_entity(EntityType::Circle(Circle::new())).unwrap();
        write(&doc)
    }

    #[derive(Clone)]
    struct Page { id: i64, bytes: Vec<u8>, record: i64 }

    /// A file with the pages of one part apart from it. `lay` puts them back
    /// at the end, with maps that have right checksums.
    #[derive(Clone)]
    struct Paged {
        base: Vec<u8>,
        version: DxfVersion,
        entries: Vec<DwgSectionInfo>,
        at: usize,
        pages: Vec<Page>,
        shift: i64,
    }

    const FIRST_ID: i64 = 0x7100;
    const MISSING_ID: i64 = 0x7fff;

    fn put(out: &mut Vec<u8>, words: &[i32]) {
        out.extend(words.iter().flat_map(|word| word.to_le_bytes()));
    }

    fn put_long(out: &mut Vec<u8>, words: &[u64]) {
        out.extend(words.iter().flat_map(|word| word.to_le_bytes()));
    }

    /// A page with right checksums, its header not masked yet.
    fn ac18_page(payload: &[u8], offset: u64) -> Vec<u8> {
        let mut page = Vec::new();
        put(&mut page, &[0x4163_043b, 0, payload.len() as i32, payload.len() as i32 + 32]);
        put_long(&mut page, &[offset]);
        let data = adler32_checksum(0, payload);
        put(&mut page, &[0, data as i32]);
        let checksum = adler32_checksum(data, &page);
        page[24..28].copy_from_slice(&checksum.to_le_bytes());
        page.extend_from_slice(payload);
        page
    }

    fn ac18_packed(bytes: &[u8]) -> Vec<u8> {
        acadrust::io::dwg::compression::DwgLZ77AC18Compressor::new().compress(bytes, 0, bytes.len())
    }

    fn ac18_map_page(kind: i32, data: &[u8]) -> Vec<u8> {
        let mut page = Vec::new();
        put(&mut page, &[kind, data.len() as i32, data.len() as i32, 1, 0]);
        let checksum = adler32_checksum(adler32_checksum(0, &page), data);
        page[16..20].copy_from_slice(&checksum.to_le_bytes());
        page.extend_from_slice(data);
        page
    }

    fn ac21_map_page(map: &[u8]) -> Vec<u8> {
        let factor = map.len().next_multiple_of(8).div_ceil(239);
        let mut data = map.to_vec();
        data.resize(factor * 239, 0);
        let mut page = vec![0; factor * 255];
        reed_solomon_encode(&data, &mut page, factor, 239, RS_SYSTEM_PRIM_POLY);
        page
    }

    impl Paged {
        fn take(base: &[u8], version: DxfVersion, name: &str) -> Self {
            let info = info_of(base);
            let entries = info.section_descriptors.clone();
            let at = entries.iter().position(|entry| entry.name == name)
                .unwrap_or_else(|| panic!("{version:?}: no {name}"));
            let start = if version == AC1021 { 0x480 } else { 0 };
            let mut paged =
                Self { base: base.to_vec(), version, entries, at, pages: Vec::new(), shift: 0 };
            for index in 0..paged.entry().pages.len() {
                let (place, size) = info.page_records[&(paged.entry().pages[index].page_number as i32)];
                let place = place as usize + start;
                let end = (place + size as usize).min(base.len());
                let mut bytes = base[place..end].to_vec();
                if version != AC1021 { apply_mask(&mut bytes[..32], place as u64); }
                let id = FIRST_ID + index as i64;
                paged.entry().pages[index].page_number = id;
                paged.pages.push(Page { id, record: bytes.len() as i64, bytes });
            }
            paged
        }

        /// The part in one page of AC1021 that is stored as it stands, with
        /// room for the same length laid in lanes.
        fn store_plainly(&mut self, part: &[u8]) {
            let mut bytes = reed_solomon_encode_compact(part, 251);
            let room = part.len().next_multiple_of(8).div_ceil(251) * 255;
            if bytes.len() < room { bytes.resize(room, 0xa5); }
            self.set_page(bytes, part.len(), part.len(), 1);
        }

        fn set_page(&mut self, bytes: Vec<u8>, length: usize, stored: usize, encoding: u64) {
            let entry = self.entry();
            entry.encoding = encoding;
            entry.page_count = 1;
            entry.pages = vec![DwgPageCrcInfo {
                page_number: FIRST_ID, offset: 0, size: bytes.len() as i64,
                decompressed_size: length as u64, compressed_size: stored as u64, checksum: 0, crc: 0,
            }];
            self.pages = vec![Page { id: FIRST_ID, record: bytes.len() as i64, bytes }];
        }

        /// Another part, in two pages of AC1018 that lie one behind the other.
        fn fill_two_pages(&mut self) -> Vec<u8> {
            let size = self.entry().decompressed_size as usize;
            let part = [vec![b'x'; size], vec![b'y'; 100]].concat();
            self.set_page(ac18_page(&ac18_packed(&part[..size]), 0), size, 0, 2);
            let last = ac18_page(&ac18_packed(&part[size..]), size as u64);
            let mut listed = self.page().clone();
            listed.page_number = FIRST_ID + 1;
            listed.offset = size as u64;
            let entry = self.entry();
            entry.pages.push(listed);
            entry.page_count = 2;
            entry.compressed_size = part.len() as u64;
            self.pages.push(Page { id: FIRST_ID + 1, record: last.len() as i64, bytes: last });
            part
        }

        /// The part in three pages of AC1018 of which the second, all zeros, is
        /// not there.
        fn leave_out_the_middle(&mut self) {
            let size = self.entry().decompressed_size;
            let first = ac18_page(&ac18_packed(&vec![b'x'; size as usize]), 0);
            self.set_page(first, size as usize, 0, 2);
            let last = ac18_page(&ac18_packed(&vec![b'y'; 100]), 2 * size);
            let mut listed = self.page().clone();
            listed.page_number = FIRST_ID + 1;
            listed.offset = 2 * size;
            let entry = self.entry();
            entry.pages.push(listed);
            entry.page_count = 2;
            entry.compressed_size = 2 * size + 100;
            self.pages.push(Page { id: FIRST_ID + 1, record: last.len() as i64, bytes: last });
        }

        fn entry(&mut self) -> &mut DwgSectionInfo { &mut self.entries[self.at] }

        fn page(&mut self) -> &mut DwgPageCrcInfo { &mut self.entry().pages[0] }

        fn ac18_section_map(&self) -> Vec<u8> {
            let mut map = Vec::new();
            let count = self.entries.len() as i32;
            put(&mut map, &[count, 2, 0x7400, 0, count]);
            for (index, entry) in self.entries.iter().enumerate() {
                let number = if entry.hash_code == 0 { index as i32 + 1 } else { entry.hash_code as i32 };
                put_long(&mut map, &[entry.compressed_size]);
                put(&mut map, &[
                    entry.page_count as i32, entry.decompressed_size as i32, 1,
                    entry.encoding as i32, number, entry.encrypted as i32,
                ]);
                let mut name = [0; 64];
                name[..entry.name.len()].copy_from_slice(entry.name.as_bytes());
                map.extend_from_slice(&name);
                for page in &entry.pages {
                    put(&mut map, &[page.page_number as i32, page.compressed_size as i32]);
                    put_long(&mut map, &[page.offset]);
                }
            }
            map
        }

        fn ac21_section_map(&self) -> Vec<u8> {
            let mut map = Vec::new();
            for entry in &self.entries {
                let mut name: Vec<u8> = entry.name.encode_utf16().flat_map(u16::to_le_bytes).collect();
                if !name.is_empty() { name.extend([0, 0]); }
                put_long(&mut map, &[
                    entry.compressed_size, entry.decompressed_size, entry.encrypted, entry.hash_code,
                    name.len() as u64, 0, entry.encoding, entry.page_count,
                ]);
                map.extend_from_slice(&name);
                for page in &entry.pages {
                    put_long(&mut map, &[
                        page.offset, page.size as u64, page.page_number as u64,
                        page.decompressed_size, page.compressed_size, page.checksum, page.crc,
                    ]);
                }
            }
            map
        }

        fn lay(&self) -> Vec<u8> {
            const SECTION_MAP: i64 = 0x7001;
            const PAGE_MAP: i64 = 0x7002;
            let ac21 = self.version == AC1021;
            let info = info_of(&self.base);
            let mut old: Vec<_> =
                info.page_records.iter().map(|(&id, &(place, size))| (place, size, i64::from(id))).collect();
            old.sort_unstable();
            let (mut records, mut gap_id) = (Vec::new(), -0x6000);
            let mut gap = |records: &mut Vec<(i64, i64)>, size: i64| {
                if size != 0 {
                    records.push((gap_id, size));
                    gap_id -= 1;
                }
            };
            let mut end = if ac21 { 0 } else { 0x100 };
            for (place, size, id) in old {
                gap(&mut records, place - end);
                records.push((id, size));
                end = place + size;
            }
            let mut file = self.base.clone();
            let place = |file: &[u8]| (file.len() - if ac21 { 0x480 } else { 0 }) as i64;
            file.resize(file.len().max(end as usize + if ac21 { 0x480 } else { 0 }).next_multiple_of(32), 0xa5);
            let section_map = if ac21 { self.ac21_section_map() } else { self.ac18_section_map() };
            let laid = if ac21 { ac21_map_page(&section_map) } else { ac18_map_page(0x4163_003b, &section_map) };
            gap(&mut records, place(&file) - end);
            records.push((SECTION_MAP, laid.len() as i64));
            file.extend_from_slice(&laid);
            gap(&mut records, 32 + self.shift);
            file.extend_from_slice(&[0xa5; 32]);
            for page in &self.pages {
                let start = file.len();
                if page.id != MISSING_ID { records.push((page.id, page.record)); }
                file.extend_from_slice(&page.bytes);
                if !ac21 { apply_mask(&mut file[start..start + 32], start as u64); }
            }
            let map_at = file.len();
            if !ac21 {
                let mut map = Vec::new();
                for (id, size) in records { put(&mut map, &[id as i32, size as i32]); }
                file.extend(ac18_map_page(0x4163_0e3b, &map));
                let mut inner: [u8; 0x6c] = file[0x80..0xec].try_into().unwrap();
                apply_magic_sequence(&mut inner);
                inner[0x54..0x5c].copy_from_slice(&(map_at as u64 - 0x100).to_le_bytes());
                inner[0x5c..0x60].copy_from_slice(&(SECTION_MAP as u32).to_le_bytes());
                inner[0x68..].fill(0);
                let checksum = crc32(&inner);
                inner[0x68..].copy_from_slice(&checksum.to_le_bytes());
                apply_magic_sequence(&mut inner);
                file[0x80..0xec].copy_from_slice(&inner);
                return file;
            }
            let map: Vec<u8> =
                records.iter().flat_map(|&(id, size)| [size.to_le_bytes(), id.to_le_bytes()].concat()).collect();
            file.extend(ac21_map_page(&map));
            let mut metadata = info.ac21_metadata.unwrap();
            let seed = metadata.crc_seed;
            let crc = |bytes: &[u8]| dwg_ac21_mirrored_crc64(seed, bytes.len() as u32, bytes);
            metadata.pages_map_id = PAGE_MAP as u64;
            metadata.map2_id = PAGE_MAP as u64;
            metadata.pages_map_offset = (map_at - 0x480) as u64;
            metadata.map2_offset = metadata.pages_map_offset;
            metadata.pages_map_correction_factor = 1;
            metadata.pages_map_size_compressed = map.len() as u64;
            metadata.pages_map_size_uncompressed = map.len() as u64;
            metadata.pages_map_crc_compressed = crc(&map);
            metadata.pages_map_crc_uncompressed = crc(&map);
            metadata.sections_map_id = SECTION_MAP as u64;
            metadata.sections_map2_id = SECTION_MAP as u64;
            metadata.sections_map_correction_factor = 1;
            metadata.sections_map_size_compressed = section_map.len() as u64;
            metadata.sections_map_size_uncompressed = section_map.len() as u64;
            metadata.sections_map_crc_compressed = crc(&section_map);
            metadata.sections_map_crc_uncompressed = crc(&section_map);
            metadata.header_crc64 = dwg_ac21_header_crc64(&metadata.to_bytes());
            let metadata = metadata.to_bytes();
            let mut head = [0; 3 * 239];
            reed_solomon_decode(&file[0x80..], &mut head, 3, 239);
            let checksum = dwg_ac21_normal_crc64(0, metadata.len() as u32, &metadata);
            head[16..24].copy_from_slice(&checksum.to_le_bytes());
            head[24..28].copy_from_slice(&(-(metadata.len() as i32)).to_le_bytes());
            head[32..32 + metadata.len()].copy_from_slice(&metadata);
            reed_solomon_encode(&head, &mut file[0x80..0x80 + 3 * 255], 3, 239, RS_SYSTEM_PRIM_POLY);
            file
        }
    }

    // ── Files that are odd in ways of their own ─────────────────────────────

    fn own_handle(record: &mut [u8], from: u64, to: u64) { set_reference(record, 0..=0, from, to) }

    /// The file with a copy of a record under another handle.
    fn with_copy(source: &[u8], from: u64, to: u64) -> Vec<u8> {
        let mut source = source.to_vec();
        let mut bytes = record_bytes(&source, from);
        own_handle(&mut bytes, from, to);
        put_record(&mut source, to, &bytes);
        source
    }

    fn without(source: &[u8], handle: u64) -> Vec<u8> {
        let mut source = source.to_vec();
        let mut pairs = RawDrawing::read(&source).pairs;
        let count = pairs.len();
        pairs.retain(|(h, _)| *h != handle);
        assert_eq!(pairs.len() + 1, count, "{handle:X} is in the index");
        set_index(&mut source, &pairs);
        source
    }

    /// A free handle of one byte.
    fn free_byte(source: &[u8]) -> u64 {
        let pairs = RawDrawing::read(source).pairs;
        (1..0xff).rev().find(|free| !pairs.iter().any(|(handle, _)| handle == free)).unwrap()
    }

    /// Each record of the index is held once, by the handle it states itself
    /// and as what it is, where a save writes it from.
    #[test]
    fn a_table_record_that_states_another_handle_is_refused() {
        in_each_format(|version| {
            let sound = structured_source(version);
            for (cause, from, to) in [
                ("a style that states a free handle", STYLE, NOBODY),
                ("a block that states a free handle", BLOCK, NOBODY),
                ("a style that states the handle of a block", STYLE, BLOCK),
            ] {
                let mut source = sound.clone();
                edit_record(&mut source, from, |record| own_handle(record, from, to));
                only_stored_read_refuses(&source, cause, &[&[&hex(from)], &[&hex(to)], &["the index gives"]])?;
            }
            let mut source = sound.clone();
            edit_record(&mut source, STYLE, |record| own_handle(record, STYLE, BLOCK));
            edit_record(&mut source, BLOCK, |record| own_handle(record, BLOCK, STYLE));
            only_stored_read_refuses(&source, "two records that state each other's handles", &[&[&hex(STYLE)], &[&hex(BLOCK)]])
        });
    }

    #[test]
    fn a_record_that_nothing_holds_is_refused() {
        in_each_format(|version| {
            let sound = structured_source(version);
            for (cause, from) in [("a second BLOCK", BLOCK_BEGIN), ("a second ENDBLK", BLOCK_END)] {
                let source = with_copy(&sound, from, SECOND_END);
                only_stored_read_refuses(&source, cause, &[&[&hex(SECOND_END)]])?;
            }
            // Each is named.
            let source = with_copy(&with_copy(&sound, BLOCK_BEGIN, SECOND_END), BLOCK_END, NOBODY);
            only_stored_read_refuses(&source, "both", &[&[&hex(SECOND_END)], &[&hex(NOBODY)]])?;
            let layers = read_ordinary(&sound).layers.handle().value();
            let free = free_byte(&sound);
            let source = with_copy(&sound, layers, free);
            assert_eq!(RawDrawing::read(&source).inventory()[&free], "LAYER_CONTROL");
            only_stored_read_refuses(&source, "a second control of the layers", &[&["LAYER_CONTROL"]])
        });
    }

    #[test]
    fn a_control_record_that_the_index_does_not_give_is_refused() {
        in_each_format(|version| {
            let sound = structured_source(version);
            let doc = read_ordinary(&sound);
            for (kind, handle) in [
                ("UCS_CONTROL", doc.ucss.handle()), ("LAYER_CONTROL", doc.layers.handle()),
                ("DIMSTYLE_CONTROL", doc.dim_styles.handle()),
            ] {
                let source = without(&sound, handle.value());
                only_stored_read_refuses(&source, &format!("no {kind}"), &[&[kind]])?;
            }
            Ok(())
        });
    }

    /// The document has a control of a table that the file has none of, at the
    /// handle of another record, which nothing holds: the handles alone agree.
    #[test]
    fn a_record_of_another_kind_than_the_one_held_at_its_handle_is_refused() {
        in_each_format(|version| {
            let sound = structured_source(version);
            let control = read_ordinary(&sound).ucss.handle().value();
            let source = with_copy(&without(&sound, control), BLOCK_BEGIN, control);
            assert_eq!(read_ordinary(&source).ucss.handle().value(), control);
            assert_eq!(RawDrawing::read(&source).inventory()[&control], "BLOCK");
            only_stored_read_refuses(&source, "BLOCK at the control of the UCS table", &[&[&hex(control)], &["UCS_CONTROL"]])
        });
    }

    /// No save writes the contents of a block that stands for another file.
    #[test]
    fn an_entity_under_the_block_of_a_referenced_file_is_refused() {
        const REFERENCED: u64 = 0x5a110;
        const INNER: u64 = 0x5b110;
        in_each_format(|version| {
            let mut doc = read_ordinary(&structured_source(version));
            let mut block = BlockRecord::new("Referenced");
            block.handle = Handle::new(REFERENCED);
            block.block_entity_handle = Handle::new(0x5a220);
            block.block_end_handle = Handle::new(0x5a330);
            block.flags.is_xref = true;
            block.xref_path = "referenced.dwg".into();
            doc.block_records.add(block).unwrap();
            let mut circle = Circle::new();
            circle.common.handle = Handle::new(INNER);
            circle.common.owner_handle = Handle::new(BLOCK);
            doc.add_entity(EntityType::Circle(circle)).unwrap();
            let mut source = write(&doc);
            assert_eq!(entity_owner(&source, INNER), BLOCK);
            check_index_is_kept(&source);
            edit_record(&mut source, INNER, |record| set_reference(record, 2..=5, BLOCK, REFERENCED));
            // The list of the block that it was in goes before what it says.
            edit_record(&mut source, BLOCK, |record| {
                let places = references(record, 2..=5, INNER);
                assert!(!places.is_empty());
                for place in places { set_bits(record, place + 8, 24, NOBODY); }
                close_record(record);
            });
            assert_eq!(entity_owner(&source, INNER), REFERENCED);
            assert!(!RawDrawing::read(&rewrite_ordinary(&source)).inventory().contains_key(&INNER), "{version:?}");
            only_stored_read_refuses(&source, "an entity of a referenced file", &[&[&hex(INNER)], &["nothing in the drawing holds"]])
        });
    }

    #[test]
    fn an_entity_without_an_end_record_of_its_own_is_refused() {
        in_each_format(|version| {
            let sound = structured_source(version);
            let doc = read_ordinary(&sound);
            let ends = [POLYLINE_3D, MESH, FACES].map(|handle| {
                let end = match doc.get_entity(Handle::new(handle)) {
                    Some(EntityType::Polyline3D(e)) => e.seqend_handle,
                    Some(EntityType::PolygonMesh(e)) => e.seqend_handle,
                    Some(EntityType::PolyfaceMesh(e)) => e.seqend_handle,
                    _ => None,
                };
                (handle, end.unwrap().value())
            });
            for (entity, end) in [(POLYLINE, POLYLINE_END), (INSERT, INSERT_END)].into_iter().chain(ends) {
                let source = without(&sound, end);
                only_stored_read_refuses(&source, "no end record", &[&[&hex(entity)], &["end record", "SEQEND"], ABSENT])?;
            }
            // The polyline names the end record of the block reference.
            let mut source = without(&sound, POLYLINE_END);
            edit_record(&mut source, POLYLINE, |record| set_reference(record, 2..=5, POLYLINE_END, INSERT_END));
            only_stored_read_refuses(&source, "one end record for two", &[&[&hex(POLYLINE), &hex(INSERT_END)]])
        });
    }

    /// The ordinary reading takes such an index, and one entry of a handle that
    /// is given twice.
    #[test]
    fn an_index_that_loses_a_record_in_its_decoding_is_refused() {
        let mut damaged = Vec::new();
        for version in CONTAINERS {
            let sound = small_paged_source(version);
            let index = section_bytes(&sound, HANDLES).unwrap();
            let size = usize::from(u16::from_be_bytes([index[0], index[1]])) + 2;
            let (first, rest) = index.split_at(size);
            assert_eq!(rest[..2], [0, 2], "one stretch and the ending one");
            let end = &rest[..4];
            for (cause, made) in [
                ("a stretch given twice", [first, first, end].concat()),
                ("a stretch behind the ending one", [first, end, first, end].concat()),
            ] {
                let mut source = sound.clone();
                set_part(&mut source, HANDLES, &made);
                assert_eq!(read_ordinary(&source).entities().count(), read_ordinary(&sound).entities().count());
                damaged.push((format!("{version:?}, {cause}"), HANDLES, source));
            }
        }
        assert_all_refused(damaged);
    }

    /// The head of the file with the preview at another place.
    fn preview_at(file: &[u8], place: u32) -> Vec<u8> {
        let mut file = file.to_vec();
        file[0x0d..0x11].copy_from_slice(&place.to_le_bytes());
        if file.starts_with(b"AC1015") {
            let end = 0x19 + 9 * number_at(&file, 0x15, 4) as usize;
            let checksum = crc16(CRC16_SEED, &file[..end]);
            file[end..end + 2].copy_from_slice(&checksum.to_le_bytes());
        }
        file
    }

    #[test]
    fn a_preview_that_the_file_does_not_hold_where_its_head_says_is_refused() {
        use acadrust::document::{Preview, PreviewFormat};
        for version in CONTAINERS {
            let mut doc = read_ordinary(&small_paged_source(version));
            let mut picture = vec![0; 40 + 1024 + 256];
            for (at, value) in [(0, 40), (4, 16), (8, 16), (12, 1), (14, 8)] { picture[at] = value; }
            doc.preview = Some(Preview { format: PreviewFormat::Bmp, data: picture });
            let sound = write(&doc);
            assert!(read_stored(&sound).unwrap().preview.is_some(), "{version:?}");
            let place = number_at(&sound, 0x0d, 4) as usize;
            let mut cut = sound.clone();
            cut.extend_from_slice(&sound[place..place + 400]);
            let mut wrong = vec![
                ("cut by the end of the file", preview_at(&cut, sound.len() as u32)),
                ("beyond the file", preview_at(&sound, sound.len() as u32 + 100)),
                ("where none begins", preview_at(&sound, 0x20)),
                ("below zero", preview_at(&sound, u32::MAX - 15)),
            ];
            let none = preview_at(&sound, 0);
            if version == AC1015 {
                assert!(read_stored(&none).unwrap().preview.is_none(), "a head that names none");
            } else {
                wrong.push(("nowhere, beside a part of that name", none));
            }
            for (cause, source) in wrong {
                read_ordinary(&source);
                let error = read_stored(&source).err().unwrap_or_else(|| panic!("{version:?}: read with a preview {cause}"));
                assert!(error.contains(NOT_SUPPLIED) && error.contains(PREVIEW), "{version:?}, {cause}: {error}");
            }
        }
    }

    // ── What the writer leaves alone, and what it does not ──────────────────

    /// A file whose dictionary holds the library's own key for the dictionary of
    /// a later line, with the dictionary and the record.
    fn later_line_source() -> (Vec<u8>, u64, u64) {
        let mut doc = CadDocument::with_version(AC1024);
        doc.dwg_source_version = Some(doc.version);
        let mut data = XRecord::named("LINE_DATA");
        data.handle = doc.allocate_handle();
        data.owner = Handle::new(RAW_HANDLE);
        data.entries = vec![XRecordEntry::string(1, "data of the second line")];
        let line = data.handle;
        doc.objects.insert(line, ObjectType::XRecord(data));
        let record = raw_record(&doc, 42, false, 0, |w| {
            w.write_bit_long(1);
            w.write_bit_short(1);
            w.write_byte(1);
            w.write_variable_text("ACAD_MLATT_LINE_1");
            w.write_handle(DwgReferenceType::SoftOwnership, line.value());
        });
        (record.write_into(doc, "DICTIONARY", false), RAW_HANDLE, line.value())
    }

    #[test]
    fn only_the_files_own_entry_for_a_later_line_is_kept() {
        let (source, dictionary, line) = later_line_source();
        let entries = |file: &[u8]| {
            let raw = RawDrawing::read(file);
            raw.inventory().contains_key(&dictionary).then(|| raw.dictionary(dictionary)).unwrap_or_default()
        };
        let own = BTreeMap::from([("ACAD_MLATT_LINE_1".to_owned(), line)]);
        assert_eq!(entries(&source), own);

        // An entry that a caller adds beside it goes, as in any save.
        let mut doc = read_stored(&source).unwrap();
        let mut added = Dictionary::new();
        added.handle = doc.allocate_handle();
        added.owner = Handle::new(dictionary);
        let handle = added.handle;
        doc.objects.insert(handle, ObjectType::Dictionary(added));
        let Some(ObjectType::Dictionary(holder)) = doc.objects.get_mut(&Handle::new(dictionary)) else { panic!("holder") };
        holder.add_entry("ACAD_MLATT_LINE_2", handle);
        let written = write(&doc);
        assert_eq!(entries(&written), own, "beside an added entry");
        assert!(!RawDrawing::read(&written).inventory().contains_key(&handle.value()));

        // The key and the handle say nothing of the record behind them.
        let mut doc = read_stored(&source).unwrap();
        let Some(ObjectType::XRecord(record)) = doc.objects.get_mut(&Handle::new(line)) else { panic!("record") };
        record.entries = vec![XRecordEntry::string(1, "another record")];
        assert!(entries(&write(&doc)).is_empty(), "with another record behind it");
    }

    #[test]
    fn a_dxf_of_a_stored_drawing_is_prepared_as_every_dxf() {
        let (source, ..) = later_line_source();
        for version in [AC1024, AC1032] {
            for (way, doc) in [("ordinary", read_ordinary(&source)), ("stored", read_stored(&source).unwrap())] {
                let dxf = acadrust::DxfWriter::new(&doc).with_version(version).write_to_vec().unwrap();
                assert!(!String::from_utf8_lossy(&dxf).contains("ACAD_MLATT_LINE_"), "{way} read, {version:?}");
            }
        }
    }

    /// Of two styles that the file holds without the mark, the one that a
    /// caller changes gets it, by extended data as well as by a value.
    #[test]
    fn of_two_stored_multileader_styles_only_the_changed_one_gets_the_mark() {
        let fixture = include_bytes!("fixtures/subentity-data/subentities-AC1015.dwg");
        let changed = *marked_styles(fixture).0.keys().next().unwrap();
        let untouched = free_byte(fixture);
        let source = with_copy(fixture, changed, untouched);
        let both = |mark| BTreeMap::from([(changed, mark), (untouched, false)]);
        assert_eq!(marked_styles(&source), (both(false), 0));
        assert_eq!(marked_styles(&rewrite_stored(&source)), (both(false), 0));
        let changes: [(&str, fn(&mut CadDocument, u64)); 3] = [
            ("a value", change_style),
            ("extended data", |doc, style| {
                let mut record = ExtendedDataRecord::new("ACAD");
                record.values.push(XDataValue::Integer16(7));
                doc.set_object_xdata_record(Handle::new(style), record);
            }),
            ("a dictionary", |doc, style| {
                doc.ensure_xrecord(Handle::new(style), "NOTE");
            }),
        ];
        for (what, change) in changes {
            let mut doc = read_stored(&source).unwrap();
            change(&mut doc, changed);
            assert_eq!(marked_styles(&write(&doc)), (both(true), 1), "{what}");
        }
    }

    /// A caller puts an older record under a style that is itself as it was.
    #[test]
    fn a_new_record_under_a_stored_table_style_is_folded_as_ever() {
        use acadrust::objects::{CellStyleMap, DataObject, DataObjectData};
        for with_dictionary in [false, true] {
            let mut doc = CadDocument::with_version(AC1032);
            let style = add_table_style(&mut doc, "Source", false, true);
            doc.classes.add_or_update(DxfClass::new("CELLSTYLEMAP", "AcDbCellStyleMap"));
            if with_dictionary {
                doc.ensure_xrecord(Handle::new(style), "NOTE");
            }
            let source = write(&doc);
            for mut doc in [read_ordinary(&source), read_stored(&source).unwrap()] {
                let dictionary = doc.ensure_extension_dictionary(Handle::new(style));
                let mut map = DataObject::new(DataObjectData::CellStyleMap(CellStyleMap { cells: Vec::new() }));
                map.handle = doc.allocate_handle();
                map.owner = dictionary;
                let handle = map.handle;
                doc.objects.insert(handle, ObjectType::DataObject(map));
                let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&dictionary) else { panic!("dictionary") };
                entries.add_entry(CELL_STYLE_MAP, handle);
                let written = RawDrawing::read(&write(&doc));
                assert!(!written.inventory().contains_key(&handle.value()),
                    "stored: {}, in the file's own dictionary: {with_dictionary}", doc.is_read_as_stored());
            }
        }
    }

    /// A number that is no number is not equal to itself, and is no change.
    #[test]
    fn a_stored_record_with_a_number_that_is_none_is_unchanged() {
        let mut doc = CadDocument::with_version(AC1032);
        let (layout, block, authored) = authored_viewport_only(&mut doc, "Unopened", 0);
        let Some(EntityType::Viewport(viewport)) = doc.get_entity_mut(Handle::new(authored)) else { panic!("viewport") };
        viewport.twist_angle = f64::NAN;
        let source = write(&doc);
        let mut doc = read_stored(&source).unwrap();
        assert!(matches!(doc.get_entity(Handle::new(authored)),
            Some(EntityType::Viewport(viewport)) if viewport.twist_angle.is_nan()));
        let viewports = |doc: &CadDocument| raw_layout_viewports(&RawDrawing::read(&write(doc)), layout, block).2.len();
        assert_eq!(viewports(&doc), 1);
        doc.entities_mut().for_each(|_| ());
        assert_eq!(viewports(&doc), 1, "taken by a caller who changes nothing");
        assert_eq!(viewports(&read_ordinary(&source)), 2);

        // One of the numbers of a multileader style, at its place in the record.
        let fixture = include_bytes!("fixtures/subentity-data/subentities-AC1015.dwg");
        let style = *marked_styles(fixture).0.keys().next().unwrap();
        let gap = |doc: &CadDocument| match doc.objects.get(&Handle::new(style)) {
            Some(ObjectType::MultiLeaderStyle(values)) => values.landing_gap,
            other => panic!("{other:?}"),
        };
        let stored = gap(&read_stored(fixture).unwrap());
        let mut source = fixture.to_vec();
        edit_record(&mut source, style, |record| {
            let value = u64::from_be_bytes(stored.to_le_bytes());
            let places: Vec<_> = (0..=record.len() * 8 - 64).filter(|at| super::bits(record, *at, 64) == value).collect();
            assert_eq!(places.len(), 1, "{stored}");
            set_bits(record, places[0], 64, u64::from_be_bytes(f64::NAN.to_le_bytes()));
            close_record(record);
        });
        assert!(gap(&read_stored(&source).unwrap()).is_nan());
        assert_eq!(marked_styles(&rewrite_stored(&source)), (BTreeMap::from([(style, false)]), 0));
        assert_eq!(marked_styles(&rewrite_ordinary(&source)), (BTreeMap::from([(style, true)]), 1));
        check_index_is_kept(&source);
    }

    /// Removing another layout gives those behind it new numbers, which is no
    /// change of theirs. A caller's own move is one.
    #[test]
    fn a_stored_layout_is_changed_by_a_callers_move_and_not_by_renumbering() {
        let mut doc = CadDocument::with_version(AC1032);
        doc.add_layout("Before").unwrap();
        let (layout, block, authored) = authored_viewport_only(&mut doc, "Unopened", 0);
        let source = write(&doc);
        let tab = |doc: &CadDocument| match doc.objects.get(&Handle::new(layout)) {
            Some(ObjectType::Layout(values)) => values.tab_order,
            other => panic!("{other:?}"),
        };
        let viewports = |doc: &CadDocument| raw_layout_viewports(&RawDrawing::read(&write(doc)), layout, block).2.len();
        let mut doc = read_stored(&source).unwrap();
        let former = tab(&doc);
        doc.add_layout("Behind").unwrap();
        assert_eq!((tab(&doc), viewports(&doc)), (former, 1), "beside a new layout");
        let copy = doc.clone();
        doc.remove_layout("Before").unwrap();
        assert_eq!(tab(&doc), former - 1);
        let written = raw_layout_viewports(&RawDrawing::read(&write(&doc)), layout, block).2;
        assert_eq!(written.into_keys().collect::<Vec<_>>(), [authored], "renumbered");
        assert_eq!((tab(&copy), viewports(&copy)), (former, 1), "a clone keeps its own numbers");
        for mut moved in [read_stored(&source).unwrap(), doc] {
            let Some(ObjectType::Layout(values)) = moved.objects.get_mut(&Handle::new(layout)) else { panic!("layout") };
            values.tab_order += 1;
            assert_eq!(viewports(&moved), 2, "moved by the caller");
        }
        assert_eq!(viewports(&read_ordinary(&source)), 2);
    }

    /// The starting table of a style, whose record names another owner than the
    /// style.
    #[test]
    fn the_starting_table_of_a_stored_table_style_keeps_its_owner() {
        use acadrust::entities::Table;
        const STYLES: [u64; 2] = [0x71110, 0x71220];
        const TABLE: u64 = 0x72110;
        let mut doc = CadDocument::with_version(AC1032);
        for (style, name) in STYLES.into_iter().zip(["Source", "Other"]) {
            let mut values = acadrust::objects::TableStyle::new(name);
            values.handle = Handle::new(style);
            values.owner_handle = doc.header.named_objects_dict_handle;
            if style == STYLES[0] { values.modern_cell_style_handle = Handle::new(TABLE); }
            doc.objects.insert(values.handle, ObjectType::TableStyle(Box::new(values)));
        }
        let mut table = Table::new(Vector3::ZERO, 1, 1);
        table.common.handle = Handle::new(TABLE);
        table.common.owner_handle = Handle::new(STYLES[0]);
        doc.objects.insert(table.common.handle, ObjectType::TableTemplate(Box::new(table)));
        let mut source = write(&doc);
        edit_record(&mut source, TABLE, |record| {
            let place = references(record, 2..=5, STYLES[0])[0];
            set_bits(record, place + 8, 24, STYLES[1]);
            close_record(record);
        });
        let owner = |file: &[u8]| {
            let raw = RawDrawing::read(file);
            let (code, mut frame) = raw.record(TABLE);
            raw.objects.read_common_non_entity_data(&mut frame, code).owner_handle
        };
        assert_eq!(owner(&source), STYLES[1]);
        assert_eq!(owner(&rewrite_ordinary(&source)), STYLES[0]);
        assert_eq!(owner(&rewrite_stored(&source)), STYLES[1]);
        check_index_is_kept(&source);
    }

    const PLOT_STYLES: &str = "ACAD_PLOTSTYLENAME";

    /// A drawing whose dictionary of plot style names is a plain dictionary,
    /// with its handle.
    fn plain_plot_styles(version: DxfVersion) -> (Vec<u8>, u64) {
        let mut doc = CadDocument::with_version(version);
        doc.dwg_source_version = Some(version);
        let root = doc.header.named_objects_dict_handle;
        let mut normal = None;
        let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&root) else { panic!("root") };
        let former = entries.remove(PLOT_STYLES);
        if let Some(ObjectType::DictionaryWithDefault(former)) = former.and_then(|former| doc.objects.remove(&former)) {
            normal = former.entries.first().cloned();
        }
        let (name, normal) = normal.expect("a plot style");
        if let Some(ObjectType::PlaceHolder(normal)) = doc.objects.get_mut(&normal) { normal.owner = Handle::new(RAW_HANDLE); }
        let record = raw_record(&doc, 42, false, 0, |w| {
            w.write_bit_long(1);
            if version == AC1014 { w.write_byte(0); } else {
                w.write_bit_short(1);
                w.write_byte(0);
            }
            w.write_variable_text(&name);
            w.write_handle(DwgReferenceType::SoftOwnership, normal.value());
        });
        let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&root) else { panic!("root") };
        entries.add_entry(PLOT_STYLES, Handle::new(RAW_HANDLE));
        (record.write_into(doc, "DICTIONARY", false), RAW_HANDLE)
    }

    #[test]
    fn a_plain_dictionary_of_plot_style_names_stays_plain_while_nobody_changes_it() {
        const PROMOTED: &str = "ACDBDICTIONARYWDFLT/AcDbDictionaryWithDefault";
        for version in [AC1014, AC1015, AC1024, AC1032] {
            let (source, handle) = plain_plot_styles(version);
            let kind = |file: &[u8]| RawDrawing::read(file).inventory()[&handle].clone();
            let named = |file: &[u8]| RawDrawing::read(file).dictionary(header_root(file)).get(PLOT_STYLES).copied();
            assert_eq!((kind(&source).as_str(), named(&source)), ("DICTIONARY", Some(handle)), "{version:?}");
            check_index_is_kept(&source);
            assert_eq!(named(&rewrite_stored(&source)), Some(handle), "{version:?}");
            // The two formats before AC1015 have no other kind for it.
            if version == AC1014 {
                assert_eq!(kind(&rewrite_ordinary(&source)), "DICTIONARY");
                continue;
            }
            assert_eq!(kind(&rewrite_ordinary(&source)), PROMOTED, "{version:?}: an ordinary read");
            let mut doc = read_stored(&source).unwrap();
            let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&Handle::new(handle)) else { panic!("plain") };
            let normal = entries.entries[0].1;
            entries.add_entry("Added", normal);
            assert_eq!(kind(&write(&doc)), PROMOTED, "{version:?}: with an added name");
            let mut doc = read_stored(&source).unwrap();
            doc.version = if version == AC1032 { AC1024 } else { AC1032 };
            assert_eq!(kind(&write(&doc)), PROMOTED, "{version:?}: in another format");
        }
    }

    /// The record that a changed attribute gives up belongs to the root too.
    #[test]
    fn a_record_that_another_dictionary_names_outlasts_a_changed_attribute() {
        let mut doc = CadDocument::with_version(AC1021);
        let handle = add_masked_definition(&mut doc, "SOURCE", "Source first line\\PSource second line");
        let mut doc = read_stored(&write(&doc)).unwrap();
        let dictionary = doc.get_entity(Handle::new(handle)).unwrap().common().xdictionary_handle.unwrap();
        let Some(ObjectType::Dictionary(entries)) = doc.objects.get(&dictionary) else { panic!("dictionary") };
        let record = entries.get("ACAD_MLATT").unwrap();
        let root = doc.header.named_objects_dict_handle;
        for shared in [false, true] {
            if shared {
                let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&root) else { panic!("root") };
                entries.add_entry("SHARED", record);
            }
            let source = write(&doc);
            let mut changed = read_stored(&source).unwrap();
            let Some(EntityType::AttributeDefinition(definition)) = changed.get_entity_mut(Handle::new(handle)) else {
                panic!("definition")
            };
            definition.default_value = "Changed first line\\PChanged second line".into();
            make_masked(definition, "Changed first line\\PChanged second line");
            let written = RawDrawing::read(&write(&changed));
            assert_eq!(written.inventory().contains_key(&record.value()), shared, "named by the root: {shared}");
            assert_ne!(written.dictionary(dictionary.value())["ACAD_MLATT"], record.value());
        }
    }

    // ── What the save itself makes of a record ──────────────────────────────

    const REFERENCE: (&str, &str) = ("ACIDBLOCKREFERENCE", "AcIdBlockReference");
    const VIEW: (&str, &str) = ("ACDBVIEWREPBLOCKREFERENCE", "AcDbViewRepBlockReference");

    /// A drawing with one block reference of a class, with the viewport that it
    /// names or none, and with an attribute and its end record or without.
    fn classed_reference(version: DxfVersion, class: &(&str, &str), viewport: bool, attribute: bool) -> Vec<u8> {
        let mut doc = drawing_with_class(version, class, true);
        let mut block = BlockRecord::new("Tagged");
        block.handle = Handle::new(BLOCK);
        block.block_entity_handle = Handle::new(BLOCK_BEGIN);
        block.block_end_handle = Handle::new(BLOCK_END);
        doc.block_records.add(block).unwrap();
        if attribute {
            let mut insert = Insert::new("Tagged", Vector3::ZERO);
            insert.common.handle = Handle::new(INSERT);
            insert.seqend_handle = Some(Handle::new(INSERT_END));
            let mut value = AttributeEntity::simple("TAG", "text");
            value.common.handle = Handle::new(ATTRIBUTE);
            insert.attributes.push(value);
            doc.add_entity(EntityType::Insert(insert)).unwrap();
        }
        let record = raw_record(&doc, RAW_CLASS, true, 0, |w| {
            w.write_3bit_double(Vector3::new(1.0, 2.0, 0.0));
            w.write_2bits(3); // each scale is 1
            w.write_bit_double(0.0);
            w.write_3bit_double(Vector3::new(0.0, 0.0, 1.0));
            w.write_bit(attribute);
            if attribute && version >= AC1018 { w.write_bit_long(1); }
            w.write_handle(DwgReferenceType::HardPointer, BLOCK);
            w.write_handle(DwgReferenceType::SoftPointer, if viewport { BLOCK_BEGIN } else { 0 });
            if attribute {
                if version >= AC1018 {
                    w.write_handle(DwgReferenceType::HardOwnership, ATTRIBUTE);
                } else {
                    w.write_handle(DwgReferenceType::SoftPointer, ATTRIBUTE);
                    w.write_handle(DwgReferenceType::SoftPointer, ATTRIBUTE);
                }
                w.write_handle(DwgReferenceType::HardOwnership, INSERT_END);
            }
        });
        let mut source = record.write_into(doc, class.0, true);
        if attribute {
            for part in [ATTRIBUTE, INSERT_END] {
                edit_record(&mut source, part, |record| set_reference(record, 2..=5, INSERT, RAW_HANDLE));
            }
            source = without(&source, INSERT);
        }
        assert_eq!(RawDrawing::read(&source).inventory()[&RAW_HANDLE], format!("{}/{}", class.0, class.1));
        source
    }

    /// The writer has one class for a reference that names a viewport, and
    /// writes every other one that it encodes as a plain INSERT.
    #[test]
    fn a_block_reference_of_a_class_keeps_it_or_is_refused() {
        in_each_format(|version| {
            for class in [REFERENCE, VIEW] {
                for (viewport, attribute) in [(false, false), (false, true), (true, false), (true, true)] {
                    let label = format!("{}, viewport {viewport}, attribute {attribute}", class.0);
                    let source = classed_reference(version, &class, viewport, attribute);
                    let ordinary = read_ordinary(&source);
                    let Some(EntityType::Insert(insert)) = ordinary.get_entity(Handle::new(RAW_HANDLE)) else {
                        panic!("{version:?}, {label}: no reference")
                    };
                    assert_eq!(insert.attributes.len(), usize::from(attribute), "{version:?}, {label}");
                    // Before AC1018 and with attributes it is never copied.
                    if class == VIEW && viewport || version >= AC1018 && !attribute {
                        check_index_is_kept(&source);
                    } else {
                        only_stored_read_refuses(&source, &label, &[&[&hex(RAW_HANDLE)], &[class.0], &["INSERT"]])?;
                    }
                }
            }
            Ok(())
        });
    }

    /// A block reference of a class that nobody changed has its class's number
    /// in its record, and goes back by its bytes with its attribute and its
    /// end marker.
    fn check_classed_row(read: impl Fn(&[u8]) -> CadDocument) {
        for version in STRUCTURED.into_iter().filter(|version| *version >= AC1018) {
            for (class, viewport) in [(REFERENCE, false), (REFERENCE, true), (VIEW, true)] {
                let source = classed_reference(version, &class, viewport, true);
                let written = write(&read(&source));
                let label = format!("{version:?}, {}, viewport {viewport}", class.0);
                for handle in [RAW_HANDLE, ATTRIBUTE, INSERT_END] {
                    assert!(record_bytes(&written, handle) == record_bytes(&source, handle), "{label}: {handle:X} has other bytes");
                }
                assert_eq!(RawDrawing::read(&written).inventory()[&RAW_HANDLE], format!("{}/{}", class.0, class.1), "{label}");
            }
        }
    }

    #[test]
    fn an_untouched_block_reference_of_a_class_goes_back_with_its_attribute() {
        check_classed_row(read_ordinary);
    }

    /// The reading refuses it, since a save used to write it as a plain INSERT:
    /// `a_block_reference_of_a_class_keeps_it_or_is_refused` holds that until
    /// the reading asks what a save now does.
    #[test]
    #[ignore = "waits for the reading as stored to take a block reference of a class that has attributes"]
    fn an_untouched_block_reference_of_a_class_read_as_stored_goes_back_with_its_attribute() {
        check_classed_row(|source| read_as_stored(source, ReadMode::Ordinary).expect("the drawing is read as it is stored"));
    }

    /// The reader takes some classes under a second name, which the writer does
    /// not know. Each record comes back as it is or is refused.
    #[test]
    fn an_object_under_the_second_name_of_its_class_keeps_it_or_is_refused() {
        use acadrust::objects::{Field, FieldList, GeoData, SpatialFilter};
        let mut refused = Vec::new();
        for version in [AC1015, AC1018, AC1021, AC1032] {
            for second in ["ACDBFIELDLIST", "ACDBFIELD", "ACDBGEODATA", "SPATIALFILTER"] {
                let mut doc = CadDocument::with_version(version);
                for (dxf, cpp) in [
                    ("FIELDLIST", "AcDbFieldList"), ("FIELD", "AcDbField"),
                    ("GEODATA", "AcDbGeoData"), ("SPATIAL_FILTER", "AcDbSpatialFilter"),
                ] {
                    if !doc.classes.contains(dxf) { doc.classes.add_or_update(DxfClass::new(dxf, cpp)); }
                }
                let handle = Handle::new(RAW_HANDLE);
                let owner = doc.header.named_objects_dict_handle;
                doc.objects.insert(handle, match second {
                    "ACDBFIELDLIST" => ObjectType::FieldList(FieldList { handle, owner, ..Default::default() }),
                    "ACDBFIELD" => ObjectType::Field(Box::new(Field { handle, owner, ..Default::default() })),
                    "ACDBGEODATA" => ObjectType::GeoData(Box::new(GeoData { handle, owner, ..Default::default() })),
                    _ => ObjectType::SpatialFilter(Box::new(SpatialFilter { handle, owner, ..Default::default() })),
                });
                // Its record as the library writes it, under the other name.
                let raw = RawDrawing::read(&write(&doc));
                let (code, frame) = raw.record(RAW_HANDLE);
                assert!(raw.classes.contains_key(&code), "{version:?}: {second} has no class");
                doc.dwg_source_version = Some(version);
                doc.classes.clear();
                for (number, (dxf, cpp)) in &raw.classes {
                    let mut class = DxfClass::new(if *number == code { second } else { dxf }, cpp);
                    class.class_number = *number;
                    doc.classes.push_preserving(class);
                }
                let record = RawRecord {
                    version, code, handle: RAW_HANDLE,
                    bytes: frame.raw_merged_data(), handle_bits: frame.get_handle_bits(),
                };
                let source = record.write_into(doc, second, false);
                let kind = RawDrawing::read(&source).inventory()[&RAW_HANDLE].clone();
                assert!(kind.starts_with(second), "{version:?}: {kind}");
                read_ordinary(&source);
                match read_stored(&source) {
                    Ok(_) => check_index_is_kept(&source),
                    Err(error) => {
                        assert!(error.contains(&format!("{RAW_HANDLE:#X} is a record of the kind {kind} ")), "{version:?}: {error}");
                        refused.push((version, second));
                    }
                }
            }
        }
        println!("REFUSED\t{refused:?}");
        for version in [AC1015, AC1018, AC1021, AC1032] {
            assert!(refused.contains(&(version, "ACDBFIELDLIST")), "{version:?}: {refused:?}");
        }
    }

    /// Of a number that the file declares twice the last class counts. The first
    /// has the name that the writer looks for, which it finds under another
    /// number.
    #[test]
    fn a_record_of_a_class_number_that_is_declared_twice_is_refused() {
        use acadrust::objects::FieldList;
        for version in [AC1015, AC1018, AC1021, AC1032] {
            let mut doc = CadDocument::with_version(version);
            if !doc.classes.contains("FIELDLIST") {
                doc.classes.add_or_update(DxfClass::new("FIELDLIST", "AcDbFieldList"));
            }
            let handle = Handle::new(RAW_HANDLE);
            let owner = doc.header.named_objects_dict_handle;
            doc.objects.insert(handle, ObjectType::FieldList(FieldList { handle, owner, ..Default::default() }));
            let raw = RawDrawing::read(&write(&doc));
            let (code, frame) = raw.record(RAW_HANDLE);
            doc.dwg_source_version = Some(version);
            doc.classes.clear();
            let mut declare = |number: i16, dxf: &str, cpp: &str| {
                let mut class = DxfClass::new(dxf, cpp);
                class.class_number = number;
                doc.classes.push_preserving(class);
            };
            for (number, (dxf, cpp)) in &raw.classes {
                declare(*number, dxf, cpp);
                if *number == code { declare(code, "ACDBFIELDLIST", cpp); }
            }
            let next = raw.classes.keys().max().unwrap() + 1;
            declare(next, "FIELDLIST", "AcDbFieldList");
            let record = RawRecord {
                version, code, handle: RAW_HANDLE,
                bytes: frame.raw_merged_data(), handle_bits: frame.get_handle_bits(),
            };
            let source = record.write_into(doc, "ACDBFIELDLIST", false);
            let kind = |file: &[u8]| RawDrawing::read(file).inventory()[&RAW_HANDLE].clone();
            assert_eq!(kind(&source), "ACDBFIELDLIST/AcDbFieldList", "{version:?}");
            assert_eq!(kind(&rewrite_ordinary(&source)), "FIELDLIST/AcDbFieldList", "{version:?}");
            let error = read_stored(&source).unwrap_err();
            let said = format!(
                "{RAW_HANDLE:#X} is a record of the kind ACDBFIELDLIST/AcDbFieldList in the file and would be written as FIELDLIST/AcDbFieldList"
            );
            assert!(error.contains(&said), "{version:?}: {error}");
        }
    }

    /// A save completes what an odd file lacks by a record of its own, as here
    /// for a viewport of the oldest formats that their table does not list.
    #[test]
    fn a_file_to_which_a_save_would_add_a_record_is_refused() {
        let mut doc = CadDocument::with_version(AC1014);
        doc.add_entity(EntityType::Viewport(Box::new(acadrust::entities::Viewport::new()))).unwrap();
        let sound = write(&doc);
        check_index_is_kept(&sound);
        let raw = RawDrawing::read(&sound);
        let kinds = raw.inventory();
        let mut pairs = raw.pairs;
        pairs.retain(|(handle, _)| kinds[handle] != "VX_TABLE_RECORD");
        assert!(pairs.len() < kinds.len());
        let index = acadrust::io::dwg::dwg_stream_writers::handle_writer::write_handles(&pairs, 0);
        let source = [&sound[..], &index].concat();
        let source = with_locator(&source, 2, sound.len() as i64, index.len() as i64);
        assert_eq!(RawDrawing::read(&source).pairs, pairs);
        read_ordinary(&source);
        let error = read_stored(&source).unwrap_err();
        assert!(error.contains("a save would add the VX_TABLE_RECORD record"), "{error}");
    }

    /// The curves of a lofted surface get a record of the library's own, in a
    /// dictionary, where the file has neither. Each names the surface.
    #[test]
    fn a_record_that_a_save_would_add_is_told_with_what_it_belongs_to() {
        use acadrust::entities::{EmbeddedEntity, Surface, SurfaceData, SurfaceKind};
        let mut doc = CadDocument::with_version(AC1032);
        let mut surface = Surface::new(SurfaceKind::Lofted);
        let SurfaceData::Lofted { cross_section_entities, .. } = &mut surface.surface_data else { panic!("lofted") };
        cross_section_entities.push(EmbeddedEntity::Circle(Circle::new()));
        let surface = doc.add_entity(EntityType::Surface(Box::new(surface))).unwrap();
        let mut source = write(&doc);
        check_index_is_kept(&source);
        let written = read_ordinary(&source);
        let dictionary = written.extension_dictionary_handle(surface).unwrap();
        let Some(ObjectType::Dictionary(entries)) = written.objects.get(&dictionary) else { panic!("dictionary") };
        assert_eq!(entries.entries.len(), 1);
        for handle in [entries.entries[0].1, dictionary] { source = without(&source, handle.value()); }
        let kind = RawDrawing::read(&source).inventory()[&surface.value()].clone();
        let error = read_stored(&source).unwrap_err();
        for added in ["DICTIONARY", "XRECORD"] {
            let (_, rest) = error.split_once(&format!("a save would add the {added} record 0x")).unwrap();
            let (_, rest) = rest.split_once(", which the file does not hold").unwrap();
            assert!(rest.starts_with(&format!(", for the {kind} record {:#X}", surface.value())), "{added}: {error}");
        }
    }

    /// The settings of a loft stand in a record of the library's own, which the
    /// reader takes in at its very end: only then does a save write it back.
    #[test]
    fn the_settings_of_a_loft_are_kept_where_the_file_holds_them() {
        use acadrust::entities::Solid3D;
        use acadrust::objects::{
            SolidHistoryLoft, SolidHistoryLoftParameters, SolidHistoryNodeBase, SolidHistoryOperation,
        };
        let mut doc = CadDocument::with_version(AC1032);
        let solid = doc.add_entity(EntityType::Solid3D(Solid3D::new())).unwrap();
        doc.create_solid_history(solid, SolidHistoryOperation::Loft(Box::new(SolidHistoryLoft {
            base: SolidHistoryNodeBase::new(1),
            parameters: Some(SolidHistoryLoftParameters { start_magnitude: 2.5, ..Default::default() }),
            ..Default::default()
        }))).unwrap();
        let source = write(&doc);
        let kinds = RawDrawing::read(&source).inventory();
        assert!(kinds.values().any(|kind| kind == "XRECORD"), "the settings have a record");
        check_index_is_kept(&source);
    }

    /// What every save leaves out is no reason to refuse a drawing, and nothing
    /// else is missing from the written file.
    #[test]
    fn records_that_every_save_leaves_out_refuse_nothing() {
        use acadrust::entities::Solid3D;
        use acadrust::objects::{AssociativeData, SolidHistoryBox, SolidHistoryNodeBase, SolidHistoryOperation};
        let check = |source: &[u8], left_out: &[u64]| {
            let written = RawDrawing::read(&rewrite_stored(source)).inventory();
            let mut kept = RawDrawing::read(source).inventory();
            for handle in left_out { assert!(kept.remove(handle).is_some(), "{handle:X} is in the source"); }
            assert_eq!(written, kept);
        };
        for class in [("SPATIAL_INDEX", "AcDbSpatialIndex"), ("LAYER_INDEX", "AcDbLayerIndex")] {
            let doc = drawing_with_class(AC1032, &class, false);
            let record = raw_record(&doc, RAW_CLASS, false, 0, |w| w.write_bytes(&[0; 64]));
            check(&record.write_into(doc, "OPAQUE", false), &[RAW_HANDLE]);
        }

        let source = include_bytes!("fixtures/associative/dimassoc-perpendicular.dwg");
        let (association, dimension) = read_ordinary(source).objects.iter().find_map(|(handle, object)| {
            let ObjectType::Associative(object) = object else { return None };
            let AssociativeData::DimensionAssociation(data) = &object.data else { return None };
            Some((handle.value(), data.dimension.value()))
        }).unwrap();
        check(&without(source, dimension), &[association]);

        // A solid that names its history by the record of the older formats. The
        // library writes such a file only with the record put in as bytes.
        let mut doc = CadDocument::with_version(AC1032);
        let solid = doc.add_entity(EntityType::Solid3D(Solid3D::new())).unwrap();
        let operation = SolidHistoryOperation::Box(Box::new(SolidHistoryBox {
            base: SolidHistoryNodeBase::new(1), length: 2.0, width: 3.0, height: 4.0, ..Default::default()
        }));
        let history = doc.create_solid_history(solid, operation).unwrap().root;
        let Some(EntityType::Solid3D(values)) = doc.get_entity_mut(solid) else { panic!("solid") };
        values.history_handle = None;
        let dictionary = doc.ensure_extension_dictionary(solid);
        let mut record = XRecord::new();
        record.handle = doc.allocate_handle();
        record.owner = dictionary;
        record.add_string(102, "ACAD_SOLID_HIST");
        record.add_handle(360, history);
        let handle = record.handle;
        doc.objects.insert(handle, ObjectType::XRecord(record));
        let rename = |doc: &mut CadDocument, former: &str, name: &str| {
            let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&dictionary) else { panic!("dictionary") };
            entries.remove(former);
            entries.add_entry(name, handle);
        };
        rename(&mut doc, "", "OTHER");
        let (_, frame) = RawDrawing::read(&write(&doc)).record(handle.value());
        doc.dwg_source_version = Some(doc.version);
        doc.objects.insert(handle, ObjectType::Unknown {
            type_name: "XRECORD".into(), handle, owner: dictionary, raw_dxf_codes: None,
            raw_dwg_data: Some(frame.raw_merged_data()), raw_dwg_handle_bits: frame.get_handle_bits(),
            raw_dwg_version: Some(doc.version),
        });
        rename(&mut doc, "OTHER", "ACAD_XREC_ROUNDTRIP");
        let source = write(&doc);
        assert!(RawDrawing::read(&source).inventory().contains_key(&history.value()));
        check(&source, &[handle.value(), dictionary.value()]);
    }

    /// The bytes that a save copies do not change, and still their class number
    /// can come to name a class that the save adds to the file.
    #[test]
    fn a_copied_record_whose_class_number_a_save_gives_away_is_refused() {
        const UNKNOWN: u64 = 0x61110;
        in_each_format(|version| {
            let mut doc = CadDocument::with_version(version);
            doc.dwg_source_version = Some(version);
            doc.classes.clear();
            let root = doc.header.named_objects_dict_handle;
            let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&root) else { panic!("root") };
            let plot_styles = entries.remove("ACAD_PLOTSTYLENAME").unwrap();
            doc.objects.remove(&plot_styles);
            let classes = |file: &[u8]| RawDrawing::read(file).classes;
            let next = classes(&write(&doc)).keys().max().map_or(500, |last| last + 1);
            // The dictionary that lacks its class, under the number for which
            // the format has no name.
            let dictionary = raw_record(&doc, 0x78, false, 0, |w| {
                w.write_bit_long(0);
                w.write_bit_short(1);
                w.write_byte(0);
                w.write_handle(DwgReferenceType::HardPointer, 0);
            });
            let mut unknown = raw_record(&doc, next, false, 0, |w| w.write_bit_long(0x0123_4567));
            let own = references(&unknown.bytes, 0..=0, RAW_HANDLE)[0];
            set_bits(&mut unknown.bytes, own + 8, 24, UNKNOWN);
            unknown.handle = UNKNOWN;
            for (record, name) in [(&dictionary, "DICTIONARY"), (&unknown, "UNKNOWN")] {
                doc.objects.insert(Handle::new(record.handle), ObjectType::Unknown {
                    type_name: name.into(), handle: Handle::new(record.handle), owner: root, raw_dxf_codes: None,
                    raw_dwg_data: Some(record.bytes.clone()), raw_dwg_handle_bits: record.handle_bits,
                    raw_dwg_version: Some(version),
                });
            }
            let source = write(&doc);
            assert!(!classes(&source).contains_key(&next) && unknown.is_kept_in(&source));
            let ordinary = rewrite_ordinary(&source);
            assert!(unknown.is_kept_in(&ordinary), "{version:?}: copied");
            assert_eq!(classes(&ordinary)[&next].0, "ACDBDICTIONARYWDFLT", "{version:?}");
            let error = read_stored(&source).unwrap_err();
            let said = format!(
                "{UNKNOWN:#X} is a record of the kind type {next} in the file and would be written as ACDBDICTIONARYWDFLT"
            );
            if error.contains(&said) { Ok(()) } else { Err(error) }
        });
    }

    /// Only from R2007 on a viewport names its sun, but the record can stand in
    /// an older file too.
    #[test]
    fn a_sun_in_a_format_before_ac1021_is_kept_with_what_it_owns() {
        for version in [AC1015, AC1018] {
            let mut doc = drawing_with_class(version, &("SUN", "AcDbSun"), false);
            let mut entries = Dictionary::new();
            entries.handle = doc.allocate_handle();
            entries.owner = Handle::new(RAW_HANDLE);
            let mut data = XRecord::named("DATA");
            data.handle = doc.allocate_handle();
            data.owner = entries.handle;
            data.entries = vec![XRecordEntry::string(1, "owned by the sun")];
            entries.add_entry("DATA", data.handle);
            let (dictionary, child) = (entries.handle.value(), data.handle.value());
            doc.objects.insert(data.handle, ObjectType::XRecord(data));
            doc.objects.insert(entries.handle, ObjectType::Dictionary(entries));

            // The record names its dictionary, which `raw_record` writes for none.
            let root = doc.header.named_objects_dict_handle.value();
            let mut w = DwgMergedWriter::new(DwgVersion::from_dxf_version(version).unwrap(), version);
            w.write_object_type(RAW_CLASS);
            w.save_position_for_size();
            w.main_mut().write_handle_undefined(RAW_HANDLE);
            w.write_bit_short(0);
            w.write_handle(DwgReferenceType::SoftPointer, root);
            w.write_bit_long(0);
            if version >= AC1018 { w.write_bit(false); }
            w.write_handle(DwgReferenceType::HardOwnership, dictionary);
            w.write_bit_long(1);
            w.write_bit(true);
            w.write_cm_color(&Color::Index(7));
            w.write_bit_double(0.75);
            w.write_bit(true);
            w.write_bit_long(2_455_000);
            w.write_bit_long(1000);
            w.write_bit(false);
            w.write_bit_long(1);
            w.write_bit_short(256);
            w.write_byte(1);
            let sun = RawRecord { version, code: RAW_CLASS, handle: RAW_HANDLE, bytes: w.merge(), handle_bits: 0 };
            let source = sun.write_into(doc, "SUN", false);

            let held = |file: &[u8]| {
                let raw = RawDrawing::read(file);
                let kinds = raw.inventory();
                [RAW_HANDLE, dictionary, child].map(|handle| {
                    kinds.get(&handle).map(|kind| {
                        let (code, mut frame) = raw.record(handle);
                        (kind.clone(), raw.objects.read_common_non_entity_data(&mut frame, code).owner_handle)
                    })
                })
            };
            let expected = [("SUN/AcDbSun", root), ("DICTIONARY", RAW_HANDLE), ("XRECORD", dictionary)];
            let expected = expected.map(|(kind, owner)| Some((kind.to_owned(), owner)));
            assert_eq!(held(&source), expected, "{version:?}");
            assert_eq!(held(&rewrite_ordinary(&source)), [None, None, None], "{version:?}");
            check_index_is_kept(&source);
            assert_eq!(held(&rewrite_stored(&source)), expected, "{version:?}");
            // One that a caller changes goes, as in any save.
            let mut doc = read_stored(&source).unwrap();
            let Some(ObjectType::ClassObject(sun)) = doc.objects.get_mut(&Handle::new(RAW_HANDLE)) else { panic!("sun") };
            let acadrust::objects::ClassObjectData::Sun(values) = &mut sun.data else { panic!("sun") };
            values.is_on = false;
            assert_eq!(held(&write(&doc)), [None, None, None], "{version:?}: changed");
        }
    }

    #[test]
    fn a_table_whose_block_is_not_in_the_file_is_refused() {
        use acadrust::entities::Table;
        const TABLE: u64 = 0x72110;
        in_each_format(|version| {
            let mut doc = CadDocument::with_version(version);
            let mut style = DimStyle::new("Own");
            style.handle = Handle::new(STYLE);
            doc.dim_styles.add(style).unwrap();
            let mut block = BlockRecord::new("*T1");
            block.handle = Handle::new(BLOCK);
            block.block_entity_handle = Handle::new(BLOCK_BEGIN);
            block.block_end_handle = Handle::new(BLOCK_END);
            block.flags.anonymous = true;
            doc.block_records.add(block).unwrap();
            let mut table = Table::new(Vector3::ZERO, 1, 1);
            table.common.handle = Handle::new(TABLE);
            table.block_record_handle = Some(Handle::new(BLOCK));
            table.block_name = "*T1".into();
            doc.add_entity(EntityType::Table(Box::new(table))).unwrap();
            let sound = write(&doc);
            check_index_is_kept(&sound);
            for (cause, block) in [
                ("a table that names no block", 0), ("a table whose block is not there", NOBODY),
                ("a table that names a record of another kind", STYLE),
            ] {
                let mut source = sound.clone();
                edit_record(&mut source, TABLE, |record| set_reference(record, 2..=5, BLOCK, block));
                only_stored_read_refuses(&source, cause, &[&[&hex(TABLE)], &["names no block"]])?;
            }
            Ok(())
        });
    }

    /// The record of a reference says whether attributes and their end record
    /// follow it, also where there are none.
    #[test]
    fn a_reference_that_says_it_has_attributes_needs_its_end_record() {
        in_each_format(|version| {
            let mut doc = read_ordinary(&structured_source(version));
            let Some(EntityType::Insert(insert)) = doc.get_entity_mut(Handle::new(INSERT)) else { panic!("reference") };
            insert.attributes.clear();
            insert.seqend_handle = Some(Handle::new(INSERT_END));
            let source = write(&doc);
            let kinds = RawDrawing::read(&source).inventory();
            assert_eq!((kinds.get(&INSERT_END).map(String::as_str), kinds.contains_key(&ATTRIBUTE)), (Some("SEQEND"), false));
            check_index_is_kept(&source);
            let source = without(&source, INSERT_END);
            only_stored_read_refuses(&source, "an empty sequence without its end", &[&[&hex(INSERT)], &["end record"]])
        });
    }

    /// Two attributes that name one extension dictionary: the one that a caller
    /// changes gets its own.
    #[test]
    fn an_attribute_keeps_the_dictionary_that_a_changed_one_shared_with_it() {
        let mut doc = CadDocument::with_version(AC1021);
        let both = ["FIRST", "SECOND"].map(|name| add_masked_definition(&mut doc, name, "One line\\PAnother line"));
        let mut source = write(&doc);
        let dictionary = |file: &[u8], attribute: u64| {
            let raw = RawDrawing::read(file);
            let (code, mut frame) = raw.record(attribute);
            raw.objects.read_common_entity_data(&mut frame, code).xdictionary_handle.unwrap()
        };
        let [shared, former] = both.map(|attribute| dictionary(&source, attribute));
        edit_record(&mut source, both[1], |record| set_reference(record, 2..=5, former, shared));
        assert_eq!(both.map(|attribute| dictionary(&source, attribute)), [shared; 2]);
        check_index_is_kept(&source);
        let links = RawDrawing::read(&source).dictionary(shared);
        for (changed, untouched) in [(both[0], both[1]), (both[1], both[0])] {
            let mut doc = read_stored(&source).unwrap();
            let Some(EntityType::AttributeDefinition(definition)) = doc.get_entity_mut(Handle::new(changed)) else {
                panic!("definition")
            };
            definition.default_value = "Changed line\\PAnother line".into();
            make_masked(definition, "Changed line\\PAnother line");
            let written = write(&doc);
            assert_eq!(dictionary(&written, untouched), shared);
            let (before, after) = (RawDrawing::read(&source), RawDrawing::read(&written));
            assert_eq!(after.dictionary(shared), links);
            for record in links.values() { assert_eq!(after.xrecord(*record), before.xrecord(*record)); }
            let own = dictionary(&written, changed);
            assert_ne!(own, shared);
            let entries = after.xrecord(after.dictionary(own)["ACAD_MLATT"]);
            assert!(entries.contains(&XRecordEntry::string(1, "Changed line\\PAnother line")));
        }
    }

    /// The same sound page, listed twice at the same place: the ordinary
    /// reading takes the list, and only the check has something against it.
    #[test]
    fn a_list_of_files_whose_page_is_listed_twice_is_carried_and_not_supplied() {
        for (source, version) in [(COLUMNS_2004, AC1018), (BLOCK_2013, AC1027)] {
            let mut paged = Paged::take(source, version, MANIFEST);
            let part = section_bytes(source, MANIFEST).unwrap();
            let page = paged.page().clone();
            paged.entry().pages.push(page);
            paged.entry().page_count = 2;
            let file = paged.lay();
            assert_eq!(tellings(&file), [""; 0]);
            assert_eq!(section_bytes(&rewrite_ordinary(&file), MANIFEST).unwrap(), part, "{version:?}");
            let error = read_stored(&file).unwrap_err();
            assert!(error.contains(NOT_SUPPLIED) && error.contains(MANIFEST), "{version:?}: {error}");
        }
    }

    /// Both pages are there and each states its own place. Only the list gives
    /// the second the place of the first, and the ordinary reading does not go
    /// by the list.
    #[test]
    fn a_list_of_files_that_gives_two_pages_one_place_is_carried_and_not_supplied() {
        for (source, version) in [(COLUMNS_2004, AC1018), (BLOCK_2013, AC1027)] {
            let mut paged = Paged::take(source, version, MANIFEST);
            let part = paged.fill_two_pages();
            let sound = paged.lay();
            assert_eq!(section_bytes(&rewrite_stored(&sound), MANIFEST).unwrap(), part, "{version:?}");
            paged.entry().pages[1].offset = 0;
            let file = paged.lay();
            assert_eq!(tellings(&file), [""; 0], "{version:?}");
            assert_eq!(section_bytes(&rewrite_ordinary(&file), MANIFEST).unwrap(), part, "{version:?}");
            let error = read_stored(&file).unwrap_err();
            assert!(error.contains(NOT_SUPPLIED) && error.contains(MANIFEST), "{version:?}: {error}");
        }
    }

    // ── What a caller is told ───────────────────────────────────────────────

    /// The list of a decomposed drawing names an object that is no copy: the
    /// rebuilding runs and changes nothing.
    #[test]
    fn a_rebuilding_that_changed_nothing_is_not_named() {
        let mut doc = read_stored(BLOCK_2007).unwrap();
        let circle = doc.add_entity(EntityType::Circle(Circle::new())).unwrap();
        let list = doc.named_objects_dictionary().unwrap().get(RECOMPOSE).unwrap();
        let Some(ObjectType::XRecord(record)) = doc.objects.get_mut(&list) else { panic!("list") };
        record.entries.retain(|entry| entry.code != 330);
        record.entries.push(XRecordEntry::handle(330, circle));
        let source = write(&doc);
        let ordinary = read_ordinary(&source);
        assert!(ordinary.named_objects_dictionary().unwrap().get(RECOMPOSE).is_some());
        assert!(matches!(ordinary.get_entity(Handle::new(0x3c6)), Some(EntityType::Insert(_))), "a copy is left");
        assert!(!ordinary.dwg_rebuildings().contains(&DwgRebuilding::AnnotativeObjects));
        assert!(read_ordinary(BLOCK_2007).dwg_rebuildings().contains(&DwgRebuilding::AnnotativeObjects));
    }

    /// Each entry that the reader does not take is a part that a save loses.
    #[test]
    fn a_part_that_the_file_names_more_than_once_is_told_and_refused() {
        let mut made = Vec::new();
        for version in [AC1018, AC1021, AC1032] {
            let mut paged = Paged::take(&rich_source(version), version, SUMMARY);
            let mut second = paged.entry().clone();
            second.compressed_size = 777;
            second.pages[0].page_number = MISSING_ID;
            paged.entries.push(second);
            made.push((format!("{version:?}"), paged.lay(), SUMMARY, 777));
        }
        // Seven locators, of which the last names the template again.
        let (mut seven, _) = with_unknown_numbers(true);
        // Six, of which two name the template: the last of them is taken.
        let mut six = small_paged_source(AC1015);
        // Seven, of which the last alone names the third part.
        let (mut behind, _) = with_unknown_numbers(true);
        for (file, numbers) in [
            (&mut seven, &[(201, 3), (203, 4)][..]), (&mut six, &[(3, 4)]), (&mut behind, &[(203, 3)]),
        ] {
            let end = 0x19 + 9 * number_at(file, 0x15, 4) as usize;
            for locator in file[0x19..end].chunks_exact_mut(9) {
                if let Some((_, number)) = numbers.iter().find(|(from, _)| *from == locator[0]) { locator[0] = *number; }
            }
            let checksum = crc16(CRC16_SEED, &file[..end]);
            file[end..end + 2].copy_from_slice(&checksum.to_le_bytes());
        }
        made.push(("a seventh locator".into(), seven, TEMPLATE, 777));
        let first = six[0x19..][..54].chunks_exact(9).find(|locator| locator[0] == 4).unwrap();
        let length = number_at(first, 5, 4);
        made.push(("two of six locators".into(), six, TEMPLATE, length));
        for (label, file, name, length) in made {
            // The checksum of a head with seven locators is not compared, and
            // the second header behind it is made anew.
            let mut parts = vec![Part::new(name, length)];
            if label == "a seventh locator" { parts.insert(0, Part::new(AUX_HEADER, 123)); }
            assert_eq!(untold(&file, &parts), None, "{label}");
            assert_eq!(listed(&read_ordinary(&file)), lost(&parts), "{label}");
            let error = read_stored(&file).unwrap_err();
            assert_eq!(class_of(&error), Some(Refusal::NotGivenBack), "{label}: {error}");
            assert!(error.contains(name) && holds_word(&error, &length.to_string()), "{label}: {error}");
        }
        let told = tellings(&behind);
        assert_eq!(told.len(), 3, "{told:?}");
        assert!(told.iter().any(|text| text.contains(FREE) && text.contains("behind the locators")), "{told:?}");
        assert!(told.iter().any(|text| text.contains(AUX_HEADER)), "{told:?}");
        let error = read_stored(&behind).unwrap_err();
        assert!(error.contains(FREE) && error.contains("behind the locators"), "{error}");
    }

    /// The oldest formats too: what the reader takes no value from is written
    /// back with the rest of the part.
    #[test]
    fn a_longer_template_of_a_format_before_ac1015_is_written_back() {
        for version in [AC1012, AC1014] {
            let source = rich_source(version);
            let part = [&section_bytes(&source, TEMPLATE).unwrap()[..], b"\x01\x02\x03"].concat();
            let start = source.len() as i64;
            let source = with_locator(&[&source[..], &part].concat(), 4, start, part.len() as i64);
            assert_eq!(section_bytes(&rewrite_stored(&source), TEMPLATE).unwrap(), part, "{version:?}");
        }
    }

    /// The name of the last entry runs past the end of the list, and nothing
    /// else says that something is missing.
    #[test]
    fn a_list_of_parts_that_is_cut_off_is_refused() {
        let mut source = small_paged_source(AC1021);
        let mut map = ac21_map(&source);
        put_long(&mut map, &[0, 0, 0, 0, 0x1000, 0, 1, 0]);
        set_ac21_map(&mut source, &map);
        assert!(read_ordinary(&source).dwg_unwritten_parts().is_empty());
        let error = read_stored(&source).unwrap_err();
        assert!(error.contains(BEGINNING) && error.contains("list of its parts is cut off"), "{error}");
    }

    /// The parts of one read and the warnings behind them share one bound.
    #[test]
    fn the_diagnostics_of_a_whole_read_have_one_bound() {
        use acadrust::io::read::MAX_READ_DIAGNOSTICS;
        for count in [3, 1203] {
            let parts: Vec<_> = (0..count).map(|n| Part::new(&format!("Vendor:Part{n}"), 5)).collect();
            let mut paged = Paged::take(&with_parts(AC1032, &parts), AC1032, SUMMARY);
            paged.pages[0].bytes[24] ^= 1;
            let outcome = DwgReader::from_stream(Cursor::new(paged.lay())).read_with_stats().unwrap();
            let codes: Vec<_> = outcome.stats.diagnostics.iter().map(|found| found.code.as_str()).collect();
            assert_eq!(listed(&outcome.document).len(), count);
            let reached: Vec<_> = (0..codes.len()).filter(|at| codes[*at] == "diagnostic-limit-reached").collect();
            if count == 3 {
                assert!(codes.contains(&"checksum-mismatch") && reached.is_empty(), "{codes:?}");
            } else {
                assert_eq!((codes.len(), reached), (MAX_READ_DIAGNOSTICS, vec![MAX_READ_DIAGNOSTICS - 1]));
            }
        }
    }

    /// A caller outside the crate can name every field of the outcome.
    #[test]
    fn the_outcome_of_a_build_has_public_fields_alone() {
        use acadrust::io::dwg::dwg_document_builder::DwgBuildOutcome;
        let outcome = DwgBuildOutcome {
            notifications: Default::default(), decoded_records: 1, skipped_records: 2,
            consumed_records: 3, ignored_records: 4, diagnostics: Vec::new(),
        };
        let DwgBuildOutcome {
            notifications, decoded_records, skipped_records, consumed_records, ignored_records, diagnostics,
        } = outcome;
        assert!(notifications.is_empty() && diagnostics.is_empty());
        assert_eq!([decoded_records, skipped_records, consumed_records, ignored_records], [1, 2, 3, 4]);
    }

    #[test]
    fn small_parts_that_do_not_decode_are_refused_as_the_others() {
        for name in [TEMPLATE, FILES] {
            let mut paged = Paged::take(&rich_source(AC1032), AC1032, name);
            let mut bytes = section_bytes(&paged.base, name).unwrap();
            bytes[..2].copy_from_slice(&[0xff, 0x7f]);
            paged.set_page(ac18_page(&ac18_packed(&bytes), 0), bytes.len(), 0, 2);
            let error = read_stored(&paged.lay()).unwrap_err();
            assert_eq!(class_of(&error), Some(Refusal::NotDecoded), "{error}");
            assert!(error.contains(name), "{error}");
        }
    }

    /// The check reads the part, and what it has to say of it is not lost.
    #[test]
    fn a_warning_of_a_large_part_is_given_by_both_ways_of_reading() {
        let mut paged = Paged::take(&small_paged_source(AC1032), AC1032, OBJECTS);
        let mut bytes = section_bytes(&paged.base, OBJECTS).unwrap();
        bytes.resize(bytes.len().next_multiple_of(32), 0);
        paged.set_page(ac18_page(&ac18_packed(&bytes), 0), bytes.len(), 0, 2);
        paged.entry().decompressed_size = bytes.len() as u64;
        paged.entry().compressed_size = bytes.len() as u64 + 8;
        let source = paged.lay();
        for (way, doc) in [("ordinary", read_ordinary(&source)), ("stored", read_stored(&source).unwrap())] {
            let said = doc.notifications.iter()
                .filter(|said| said.message.contains(OBJECTS) && said.message.contains("slightly larger")).count();
            assert_eq!(said, 1, "{way}");
        }
    }

    /// A drawing with a password whose own part fails its check. Its other parts
    /// are not marked, so that they are read as they stand.
    #[test]
    fn the_part_with_the_key_is_checked_like_the_others() {
        const SECURITY: &str = "AcDb:Security";
        let mut key = vec![0x0c, 0, 0, 0, 0x64, 0, 0, 0, 0xcd, 0xab, 0xcd, 0xab, 1, 0, 0, 0, 16, 0, 0, 0];
        key.extend("TestProv".encode_utf16().flat_map(u16::to_le_bytes));
        key.extend([1, 0x68, 0, 0, 0x38, 0, 0, 0, 16, 0, 0, 0]);
        key.extend([0x83, 0xf8, 0xc2, 0x56, 0x46, 0x24, 0x41, 0x5f, 0x36, 0x1c, 0x80, 0xba, 0x10, 0x39, 0x69, 0xc4]);
        let mut paged = Paged::take(&small_paged_source(AC1032), AC1032, SUMMARY);
        // The part of the summary stays, and its pages at their old numbers.
        let mut entry = paged.entry().clone();
        paged.entries = info_of(&paged.base).section_descriptors;
        paged.entries.iter_mut().for_each(|entry| entry.encrypted = 0);
        entry.name = SECURITY.into();
        entry.hash_code = 0;
        paged.entries.push(entry);
        paged.at = paged.entries.len() - 1;
        paged.set_page(ac18_page(&key, 0), key.len(), 0, 1);
        paged.entry().compressed_size = key.len() as u64;
        paged.entry().encrypted = 0;
        let read = |file: &[u8], stored| {
            let options = DwgReadOptions::default().with_password("budweiser");
            let reader = DwgReader::from_stream_with_options(Cursor::new(file), options);
            let mut reader = if stored { reader.with_stored_form() } else { reader };
            reader.read().map_err(|error| error.to_string())
        };
        let sound = paged.lay();
        read(&sound, true).unwrap();
        paged.pages[0].bytes[24] ^= 1;
        let damaged = paged.lay();
        read(&damaged, false).unwrap();
        let error = read(&damaged, true).unwrap_err();
        assert!(error.contains(NOT_SUPPLIED) && error.contains(SECURITY), "{error}");
    }

    // ── The sweep over damage ───────────────────────────────────────────────

    /// What a damage is, decided before the file is read.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    enum Class {
        /// The part and what says where it lies are as they were, or a number
        /// contradicts them that leaves, in this layout, the bytes the reader
        /// takes and their coverage unchanged.
        Kept,
        /// The file says by itself that the part is zeros, with no page.
        Zeros,
        /// The file states another length or size, and nothing speaks against it.
        Stated,
        /// A contradiction that the check has no comparison for: the reader
        /// takes other bytes, as many as it needs.
        Limit,
        /// Bytes of the part changed that no compared checksum covers.
        Unseen,
        /// A compared checksum, a number that the reader goes by, a page that
        /// failed or bytes that are missing tell of it.
        MustTell,
        /// An instruction of packed data became another. Whether it still
        /// unpacks to as many bytes cannot be said without an unpacker of the
        /// test's own: the one either-or.
        Open,
    }

    struct Case { name: String, class: Class, file: Vec<u8>, carried: Option<Vec<u8>> }

    struct Sweep { version: DxfVersion, part: &'static str, cases: Vec<Case>, index: Inventory }

    /// Parts that are written back as they were read.
    const CARRIED: [&str; 7] = [TEMPLATE, FILES, SUMMARY, FREE, AUX_HEADER, MANIFEST, DATA_STORE];
    const MAIN: [&str; 4] = [CLASSES, HEADER, HANDLES, OBJECTS];

    /// What a refusal is about, by the sentences the library has for it.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Refusal { NotSupplied, NotGivenBack, NotDecoded, NoPlace }

    fn class_of(error: &str) -> Option<Refusal> {
        let cause = error.split_once(BEGINNING)?.1;
        let has = |words: &[&str]| words.iter().any(|word| cause.contains(word));
        Some(if cause.starts_with("the file does not supply ") {
            Refusal::NotSupplied
        } else if cause.starts_with("a save cannot give back ") {
            Refusal::NotGivenBack
        } else if has(&[" does not decode", " is not whole"]) {
            Refusal::NotDecoded
        } else if has(&[
            "names the parent", "two end records", "as the root dictionary", "space is not in the file",
            "has no begin record", "has no end record", "as its begin record", "as its end record",
            "the index gives", "would be written", "would write", "nothing in the drawing holds",
            "would leave out", "would add", "names no block", "a save of it fails",
        ]) {
            Refusal::NoPlace
        } else {
            return None;
        })
    }

    impl Sweep {
        fn new(version: DxfVersion, part: &'static str, source: &[u8]) -> Self {
            Self { version, part, cases: Vec::new(), index: RawDrawing::read(source).inventory() }
        }

        /// `carried` is what a save has to hold of the part, where it is one
        /// that a save carries and it still is what its carrying asks for.
        fn add(&mut self, name: impl Into<String>, class: Class, file: Vec<u8>, carried: Option<&[u8]>) {
            let carried = carried.filter(|_| CARRIED.contains(&self.part)).map(<[u8]>::to_vec);
            self.cases.push(Case { name: name.into(), class, file, carried });
        }

        fn judge(&self, case: &Case) -> Result<&'static str, String> {
            let read = read_stored(&case.file);
            if let Err(error) = &read {
                if error.contains("DWG reader failed") { return Err(format!("a panic: {error}")); }
            }
            // Each refusal is of a class that the test knows.
            let refused = match &read {
                Ok(_) => None,
                Err(error) => Some(class_of(error).ok_or_else(|| format!("of no known class: {error}"))?),
            };
            let named = |error: &str| error.contains(self.part);
            let document = match (case.class, read) {
                (Class::MustTell, Ok(_)) => return Err("read in spite of it".into()),
                (Class::MustTell, Err(error)) => {
                    // The entry of a list of files is asked before its bytes.
                    let told = refused == Some(Refusal::NotSupplied)
                        || self.part == MANIFEST && refused == Some(Refusal::NotGivenBack);
                    return if told && named(&error) { Ok("refused") } else { Err(error) };
                }
                (Class::Open, Err(error)) if refused == Some(Refusal::NotSupplied) && named(&error) => {
                    return Ok("refused");
                }
                (Class::Zeros, Err(error)) if MAIN.contains(&self.part) => {
                    let right = refused == Some(Refusal::NotDecoded) && named(&error);
                    return if right { Ok("not decoded") } else { Err(error) };
                }
                (Class::Kept, Err(error)) => return Err(error),
                (Class::Zeros, Err(error)) if self.part != FILES => return Err(error),
                (_, Err(_)) if matches!(refused, Some(Refusal::NotDecoded | Refusal::NoPlace)) => {
                    return Ok("not decoded");
                }
                (_, Err(error)) => return Err(error),
                (_, Ok(document)) => document,
            };
            if !document.is_read_as_stored() { return Err("does not say so".into()); }
            if case.class == Class::Kept || case.carried.is_some() {
                let written = write(&document);
                if case.class == Class::Kept && RawDrawing::read(&written).inventory() != self.index {
                    return Err("another index is written".into());
                }
                if let Some(carried) = &case.carried {
                    let actual = section_bytes(&written, self.part);
                    if actual.as_ref().ok() != Some(carried) { return Err("the part is not carried".into()); }
                }
            }
            Ok("read")
        }

        fn run(self) -> Vec<String> {
            let threads = std::thread::available_parallelism().map_or(1, usize::from);
            let results: Vec<_> = std::thread::scope(|scope| {
                let sweep = &self;
                let threads: Vec<_> = sweep.cases.chunks(sweep.cases.len().div_ceil(threads)).map(|cases| {
                    scope.spawn(move || cases.iter().map(|case| (case, sweep.judge(case))).collect::<Vec<_>>())
                }).collect();
                threads.into_iter().flat_map(|thread| thread.join().unwrap()).collect()
            });
            let label = format!("{:?} {}", self.version, self.part);
            let (mut counts, mut failures) = (BTreeMap::new(), Vec::new());
            for (case, result) in results {
                match result {
                    Ok(outcome) => *counts.entry((case.class, outcome)).or_insert(0) += 1,
                    Err(error) => failures.push(format!("{label}, {:?}: {}: {error}", case.class, case.name)),
                }
            }
            for ((class, outcome), count) in counts {
                println!("SWEEP\t{label}\tas stored\t{class:?}\t{outcome}\t{count}");
            }
            failures
        }
    }

    fn assert_none_failed(failures: &[String]) {
        assert!(failures.is_empty(), "{} reads went otherwise:\n{}", failures.len(), failures[..failures.len().min(60)].join("\n"));
    }

    const FAR: u64 = 1 << 30;

    /// The numbers in the maps, one at a time. `paged` has one page; `length`
    /// is how many bytes that page gives, `payload` how many it stores.
    fn change_numbers(sweep: &mut Sweep, sound: &Paged, part: &[u8], payload: usize) {
        use Class::*;
        let (version, name) = (sound.version, sweep.part);
        let ac21 = version == AC1021;
        let packed = sound.entries[sound.at].encoding != 1;
        let length = part.len() as u64;
        let page_size = sound.entries[sound.at].decompressed_size;
        let info = info_of(&sound.base);
        let other = info.section_descriptors.iter().find(|entry| entry.name == HEADER).unwrap();
        let (other, other_page_size) = (other.pages[0].clone(), other.decompressed_size as usize);
        let other_room = info.page_records[&(other.page_number as i32)].1 as usize;
        let other_length = section_bytes(&sound.base, HEADER).unwrap().len();
        let mut change = |what: String, class: Class, carried: Option<&[u8]>, edit: &dyn Fn(&mut Paged)| {
            let mut paged = sound.clone();
            edit(&mut paged);
            // A list of files is carried by its entry too.
            let entry = &paged.entries[paged.at];
            let as_carried = entry.encrypted == 0 && entry.encoding == sound.entries[sound.at].encoding
                && entry.decompressed_size == page_size && entry.page_count == 1 && entry.compressed_size != 0;
            let class = if name == MANIFEST && !as_carried { MustTell } else { class };
            sweep.add(what, class, paged.lay(), carried);
        };
        // What a save has to hold where the part is another one than it was. A
        // second header is only carried where it has the length and the first
        // values of its layout.
        let other_part = |bytes: Vec<u8>| (name != AUX_HEADER).then_some(bytes);
        change("nothing".into(), Kept, Some(part), &|_| ());
        let shorter = other_part(part[..part.len() - 1].to_vec());
        change("part one byte shorter".into(), Stated, shorter.as_deref(), &|paged| {
            paged.entry().compressed_size = length - 1;
        });
        for value in [length + 1, 2 * page_size.max(length) + 1, FAR + 1, u64::MAX] {
            change(format!("part of {value} bytes"), MustTell, None, &|paged| paged.entry().compressed_size = value);
        }
        // A second header is not all zeros: without a page it is not supplied.
        let class = if ac21 || name == AUX_HEADER { MustTell } else { Zeros };
        let zeros = other_part(vec![0; part.len()]);
        change("no page".into(), class, zeros.as_deref(), &|paged| {
            paged.entry().pages.clear();
            paged.entry().page_count = 0;
        });
        for (what, id, bad) in [("is not in the file", MISSING_ID, false), ("fails", FIRST_ID + 1, true)] {
            change(format!("a later page over the same bytes, which {what}"), MustTell, None, &|paged| {
                let mut page = paged.page().clone();
                page.page_number = id;
                paged.entry().pages.push(page);
                paged.entry().page_count = 2;
                let mut page = paged.pages[0].clone();
                page.id = id;
                if bad { page.bytes[24] ^= 1; }
                paged.pages.push(page);
            });
        }
        for value in [0, MISSING_ID] {
            change(format!("page number {value}"), MustTell, None, &|paged| paged.page().page_number = value);
        }
        // Nothing compares which part a page says it belongs to.
        let enough = if ac21 && !packed { other_room >= part.len() } else { other_length >= part.len() };
        // A packed page of AC1018 is filled with zeros to the size of its pages.
        let enough = enough || !ac21 && other_page_size >= part.len();
        let class = if ac21 && packed { Open } else if enough { Limit } else { MustTell };
        if ac21 || packed {
            // Which the reader takes as this part's page is stored.
            let of_header = if ac21 {
                let start = info.page_records[&(other.page_number as i32)].0 as usize + 0x480;
                sound.base.get(start..start + part.len()).map(<[u8]>::to_vec)
            } else {
                let mut header = section_bytes(&sound.base, HEADER).unwrap();
                header.resize(part.len(), 0);
                Some(header)
            };
            let of_header = of_header.filter(|_| enough).and_then(other_part);
            change("the page of the header".into(), class, of_header.as_deref(), &|paged| {
                paged.page().page_number = other.page_number;
            });
        }
        for value in [1, FAR] {
            // A page of AC1018 is put where it says itself, but is not the
            // page listed then.
            change(format!("page at byte {value}"), MustTell, None, &|paged| paged.page().offset = value);
        }
        for value in [0, 1, length - 1, length, FAR] {
            // A page that holds more than its size was cut.
            let class = if ac21 || value == length { Kept } else { MustTell };
            // A part that its pages do not fit is read, and made anew.
            let carried = (value == length).then_some(part);
            change(format!("pages of {value} bytes"), class, carried, &|paged| paged.entry().decompressed_size = value);
        }
        for mark in [1, 2] {
            let plain = (ac21 && packed) || (mark == 2 && name == FILES);
            change(format!("mark {mark}"), if plain { Kept } else { MustTell }, Some(part), &|paged| {
                paged.entry().encrypted = mark;
            });
        }
        for value in [0, 1] {
            change(format!("page of {value} bytes in the page map"), MustTell, None, &|paged| {
                paged.pages[0].record = value;
            });
        }
        change("page 16 MB further on".into(), MustTell, None, &|paged| paged.shift = 1 << 24);
        if ac21 {
            for value in [0, length - 1, length + 1, FAR] {
                change(format!("unpacked length {value}"), MustTell, None, &|paged| {
                    paged.page().decompressed_size = value;
                });
            }
            for value in [0, 1, payload as u64 - 1, FAR] {
                change(format!("stored length {value}"), MustTell, None, &|paged| paged.page().compressed_size = value);
            }
            // Only the read of a second header compares the first two.
            let (class, carried) = if name == AUX_HEADER { (MustTell, None) } else { (Kept, Some(part)) };
            change("page checksum".into(), class, carried, &|paged| paged.page().checksum = 1);
            change("page CRC".into(), class, carried, &|paged| paged.page().crc = 1);
            change("page size at the page".into(), Kept, Some(part), &|paged| paged.page().size = 1);
            if !packed {
                change("stored length one higher".into(), Kept, Some(part), &|paged| {
                    paged.page().compressed_size = length + 1;
                });
                change("page record one byte short".into(), MustTell, None, &|paged| paged.pages[0].record = length as i64 - 1);
                // One of the two limits of this format: the lanes of a page
                // that is not laid in lanes. One block has the same order.
                let one_block = part.len() <= 251;
                let factor = part.len().next_multiple_of(8).div_ceil(251);
                let mut lanes = vec![0; factor * 251];
                reed_solomon_decode(&sound.pages[0].bytes, &mut lanes, factor, 251);
                lanes.truncate(part.len());
                let lanes = if one_block { Some(lanes) } else { other_part(lanes) };
                change("stored page read as laid in lanes".into(), if one_block { Kept } else { Limit }, lanes.as_deref(), &|paged| {
                    paged.entry().encoding = 4;
                });
            }
        } else {
            for value in [0, 1, FAR] {
                // A second header is held to a length that is too short for
                // it. 0 states none.
                let short = name == AUX_HEADER && value == 1;
                let (class, carried) = if short { (MustTell, None) } else { (Kept, Some(part)) };
                change(format!("stored length {value} in the map"), class, carried, &|paged| {
                    paged.page().compressed_size = value;
                });
            }
            change("a count of pages below zero".into(), MustTell, None, &|paged| {
                paged.entry().pages.clear();
                paged.entry().page_count = u64::MAX;
            });
            // Packed data ends with three bytes that give nothing.
            let short = if packed { 4 } else { 1 };
            change(format!("page record {short} bytes short"), MustTell, None, &|paged| {
                paged.pages[0].record = 32 + payload as i64 - short;
            });
            for shift in [-1, 1] {
                change(format!("page moved by {shift}"), MustTell, None, &|paged| paged.shift = shift);
            }
            change("page says that it begins one byte on".into(), MustTell, None, &|paged| {
                let bytes = paged.pages[0].bytes[32..32 + payload].to_vec();
                paged.pages[0].bytes = ac18_page(&bytes, 1);
                paged.pages[0].record = 32 + payload as i64;
            });
            if packed {
                let longer = other_part([part, &[0]].concat());
                change("part one byte longer, in a page that has a zero for it".into(), Stated, longer.as_deref(), &|paged| {
                    paged.pages[0].bytes = ac18_page(&ac18_packed(&[part, &[0]].concat()), 0);
                    paged.pages[0].record = paged.pages[0].bytes.len() as i64;
                    paged.entry().compressed_size = length + 1;
                });
                let class = if payload >= part.len() { Limit } else { MustTell };
                let raw = sound.pages[0].bytes[32..].get(..part.len()).and_then(|raw| other_part(raw.to_vec()));
                change("packed page read as stored".into(), class, raw.as_deref(), &|paged| paged.entry().encoding = 1);
            } else {
                change("stored page read as packed".into(), Open, None, &|paged| paged.entry().encoding = 2);
            }
        }
    }

    /// The -1 behind the first save count of a second header, in the formats
    /// before AC1032.
    const MINUS_ONE: std::ops::Range<usize> = 11..15;

    /// Whether another bit in this byte of a second header, in the formats
    /// before AC1032, makes it something else: the second byte of the version
    /// number, which is zero, and the -1, or in AC1015 the 1 of two bytes.
    fn tells_a_second_header(version: DxfVersion, byte: usize) -> bool {
        byte == 4 || if version == AC1015 { 41..43 } else { MINUS_ONE }.contains(&byte)
    }

    /// One bit of each of the bytes, and every bit of the first `all`.
    fn bits(count: usize, all: usize, step: usize) -> impl Iterator<Item = (usize, usize)> {
        (0..count).flat_map(move |byte| {
            let one = byte >= all;
            (0..8).filter(move |bit| !one || (byte % step == 0 && *bit == byte / step % 8)).map(move |bit| (byte, bit))
        })
    }

    fn sweep_ac18(version: DxfVersion, source: &[u8], parts: &[&'static str], flip: bool) -> Vec<String> {
        let mut failures = Vec::new();
        for &name in parts {
            let part = section_bytes(source, name).unwrap();
            let mut sound = Paged::take(source, version, name);
            // In one page that gives the part's bytes and no more: a writer fills
            // a page with zeros, which serve a greater length too.
            let encoding = if sound.pages.len() == 1 { sound.entry().encoding } else { 2 };
            let stored = if encoding == 1 { part.clone() } else { ac18_packed(&part) };
            sound.set_page(ac18_page(&stored, 0), part.len(), 0, encoding);
            let size = &mut sound.entry().decompressed_size;
            *size = (*size).max(part.len().next_multiple_of(32) as u64);
            let payload = number_at(&sound.pages[0].bytes, 8, 4) as usize;
            let mut sweep = Sweep::new(version, name, source);
            change_numbers(&mut sweep, &sound, &part, payload);
            if flip {
                let file = sound.lay();
                let info = info_of(&file);
                let (at, size) = info.page_records[&(FIRST_ID as i32)];
                let step = if payload > 1000 { 3 } else { 1 };
                for (byte, bit) in bits((size as usize).min(32 + payload + 8), 32, step) {
                    let mut changed = file.clone();
                    changed[at as usize + byte] ^= 1 << bit;
                    // Two checksums cover the header and the stored data.
                    let class = if byte < 32 + payload { Class::MustTell } else { Class::Kept };
                    sweep.add(format!("bit {bit} of byte {byte} of the page"), class, changed, Some(&part));
                }
            }
            failures.extend(sweep.run());
        }
        failures
    }

    const SMALL: [&str; 10] =
        [CLASSES, HEADER, HANDLES, OBJECTS, TEMPLATE, FILES, SUMMARY, AUX_HEADER, FREE, PREVIEW];

    #[test]
    fn damage_in_the_container_of_ac1018_is_refused_or_read_by_what_it_is() {
        let mut failures = Vec::new();
        for version in [AC1018, AC1024, AC1027, AC1032] {
            failures.extend(sweep_ac18(version, &rich_source(version), &SMALL, version == AC1024));
        }
        failures.extend(sweep_ac18(AC1027, BLOCK_2013, &[MANIFEST, DATA_STORE], false));
        failures.extend(sweep_ac18(AC1018, COLUMNS_2004, &[MANIFEST], true));
        assert_none_failed(&failures);
    }

    #[test]
    fn damage_in_the_container_of_ac1021_is_refused_or_read_by_what_it_is() {
        let source = rich_source(AC1021);
        let mut failures = Vec::new();
        for name in SMALL {
            let part = section_bytes(&source, name).unwrap();
            let mut sound = Paged::take(&source, AC1021, name);
            sound.store_plainly(&part);
            let mut sweep = Sweep::new(AC1021, name, &source);
            change_numbers(&mut sweep, &sound, &part, part.len());
            let file = sound.lay();
            let at = info_of(&file).page_records[&(FIRST_ID as i32)].0 as usize + 0x480;
            let step = (part.len() / 400).max(1);
            for (byte, bit) in bits(part.len() + 8, 16, step) {
                let mut changed = file.clone();
                changed[at + byte] ^= 1 << bit;
                let class = if byte < part.len() { Class::Unseen } else { Class::Kept };
                let mut expected = part.clone();
                if let Some(value) = expected.get_mut(byte) { *value ^= 1 << bit; }
                let known = name != AUX_HEADER || !tells_a_second_header(AC1021, byte);
                let carried = known.then_some(&expected[..]);
                sweep.add(format!("bit {bit} of byte {byte}"), class, changed, carried);
            }
            failures.extend(sweep.run());
        }
        // The list of files is carried in the packed form alone.
        let part = section_bytes(COLUMNS_SINGLE, MANIFEST).unwrap();
        let sound = Paged::take(COLUMNS_SINGLE, AC1021, MANIFEST);
        let stored = sound.entries[sound.at].pages[0].compressed_size as usize;
        let mut sweep = Sweep::new(AC1021, MANIFEST, COLUMNS_SINGLE);
        change_numbers(&mut sweep, &sound, &part, stored);
        failures.extend(sweep.run());
        assert_none_failed(&failures);
    }

    /// The other limit of AC1021: a page whose two lengths are equal over
    /// bytes that are packed. The reader takes them as they stand, and what it
    /// takes is what a save carries.
    #[test]
    fn a_packed_page_of_equal_lengths_is_read_as_it_stands() {
        let source = rich_source(AC1021);
        let part = section_bytes(&source, SUMMARY).unwrap();
        assert!((23..=249).contains(&part.len()));
        let mut packed = vec![0x0f, (part.len() - 23) as u8];
        packed.extend(part.iter().rev());
        let mut sound = Paged::take(&source, AC1021, SUMMARY);
        let mut page = vec![0; 255];
        reed_solomon_encode(&packed, &mut page, 1, 251, RS_DATA_PRIM_POLY);
        sound.set_page(page, part.len(), part.len(), 4);
        let document = read_stored(&sound.lay()).unwrap();
        assert_eq!(section_bytes(&write(&document), SUMMARY).unwrap(), packed[..part.len()]);
    }

    fn with_locator(file: &[u8], number: u8, start: i64, size: i64) -> Vec<u8> {
        let mut file = file.to_vec();
        let end = 0x19 + 9 * number_at(&file, 0x15, 4) as usize;
        let locator = file[0x19..end].chunks_exact_mut(9).find(|locator| locator[0] == number).unwrap();
        locator[1..5].copy_from_slice(&(start as i32).to_le_bytes());
        locator[5..9].copy_from_slice(&(size as i32).to_le_bytes());
        let checksum = crc16(CRC16_SEED, &file[..end]);
        file[end..end + 2].copy_from_slice(&checksum.to_le_bytes());
        file
    }

    #[test]
    fn damage_in_the_formats_before_ac1018_is_refused_or_read_by_what_it_is() {
        let mut failures = Vec::new();
        for version in [AC1012, AC1014, AC1015] {
            let source = rich_source(version);
            for (number, name) in
                [(0, HEADER), (1, CLASSES), (2, HANDLES), (3, FREE), (4, TEMPLATE), (5, AUX_HEADER)]
            {
                let Some(&(start, size)) = info_of(&source).section_locators.get(name) else { continue };
                let mut sweep = Sweep::new(version, name, &source);
                // The reader takes nothing from this part in the oldest formats.
                let unread = name == AUX_HEADER && version < AC1015;
                let end = source.len() as i64;
                sweep.add("nothing", Class::Kept, with_locator(&source, number, start, size), None);
                for (what, start, size) in [
                    ("start beyond the file", end + 1, size), ("start below zero", -1, size),
                    ("length zero", start, 0), ("length below zero", start, -1),
                    ("length beyond the file", start, i64::from(i32::MAX)),
                    ("one byte more than the file has", start, end - start + 1),
                    ("the last byte missing", end - size + 1, size),
                ] {
                    if unread { continue; }
                    sweep.add(what, Class::MustTell, with_locator(&source, number, start, size), None);
                }
                if !MAIN.contains(&name) {
                    let part = section_bytes(&source, name).unwrap();
                    let shorter = (name == TEMPLATE || name == FREE && version >= AC1015)
                        .then_some(&part[..part.len() - 1]);
                    sweep.add("one byte shorter", Class::Stated, with_locator(&source, number, start, size - 1), shorter);
                }
                for (byte, bit) in bits(size as usize, 0, (size as usize / 200).max(1)) {
                    let mut changed = source.clone();
                    changed[start as usize + byte] ^= 1 << bit;
                    let expected = &changed[start as usize..][..size as usize];
                    // The oldest formats state in the third part where the first
                    // record lies: another place is not carried.
                    let known = match name {
                        AUX_HEADER => version >= AC1015 && !tells_a_second_header(version, byte),
                        FREE => version >= AC1015 || !(16..20).contains(&byte),
                        _ => true,
                    };
                    let mut expected = known.then(|| expected.to_vec());
                    if let Some(part) = expected.as_mut().filter(|_| name == AUX_HEADER) {
                        // The place of the record of the drawing's properties,
                        // which this drawing does not have.
                        part[MINUS_ONE].fill(0xff);
                    }
                    sweep.add(format!("bit {bit} of byte {byte}"), Class::Unseen, changed, expected.as_deref());
                }
                failures.extend(sweep.run());
            }
        }
        assert_none_failed(&failures);
    }

    // ── The sweep over the drawings of the repository ───────────────────────

    fn drawings() -> Vec<(String, Vec<u8>)> {
        fn collect(folder: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() { collect(&path, out) }
                else if path.extension().is_some_and(|kind| kind.eq_ignore_ascii_case("dwg")) { out.push(path) }
            }
        }
        let mut paths = Vec::new();
        collect("tests".as_ref(), &mut paths);
        paths.sort();
        paths.into_iter().map(|path| {
            let name = path.strip_prefix("tests").unwrap().display().to_string().replace('\\', "/");
            (name, std::fs::read(path).unwrap())
        }).collect()
    }

    const REFUSED: &str = "r2004_short_header_trailer.dwg";

    #[test]
    fn every_drawing_of_the_repository_is_written_with_the_index_of_its_source() {
        let (mut kept, mut refused, mut not_offered, mut failures) = (0, 0, 0, Vec::new());
        for (name, source) in drawings() {
            let old = source.starts_with(b"AC1009") || source.starts_with(b"AC1006");
            if old == ORDINARY.iter().any(|(listed, ..)| *listed == name) {
                failures.push(format!("{name} is not on the list of drawings"));
            }
            if source.starts_with(b"AC1009") || source.starts_with(b"AC1006") {
                let format = std::str::from_utf8(&source[..6]).unwrap();
                match read_stored(&source) {
                    Err(error) if error.contains(format) => not_offered += 1,
                    other => failures.push(format!("{name}: {:?}", other.map(|_| "read"))),
                }
                continue;
            }
            match read_stored(&source) {
                Err(error) if name == REFUSED && holds_word(&error, "18") && holds_word(&error, "19") => refused += 1,
                Err(error) => failures.push(format!("{name} is refused: {error}")),
                Ok(_) if name == REFUSED => failures.push(format!("{name} is read")),
                Ok(document) => {
                    let original = RawDrawing::read(&source).inventory();
                    let written = RawDrawing::read(&write(&document)).inventory();
                    if original == written { kept += 1; } else {
                        failures.push(format!("{name}: {}", difference(&original, &written)));
                    }
                }
            }
        }
        println!("REPOSITORY\tkept {kept}\trefused {refused}\tnot offered {not_offered}");
        assert_none_failed(&failures);
        assert_eq!((kept, refused, not_offered), (ORDINARY.len() - 1, 1, 35));
    }

    /// The length and an FNV-1a sum of each drawing read in the ordinary way
    /// and written, as they were before a drawing could be read as it is
    /// stored. A change to what the writer gives changes them. Of a drawing
    /// in `WITH_ROWS` they are those of what stands beside the rows.
    const ORDINARY: &[(&str, usize, u64)] = &[
        ("anonymous-names.dwg", 17806, 0xeac11f0603cb1eac),
        ("datatable/point_object_id.dwg", 11469, 0xcd61f2f45ea603c3),
        ("fixtures/annotative-mtext-columns/annotative-columns-2004.dwg", 54664, 0x9226a9894a065984),
        ("fixtures/annotative-mtext-columns/annotative-columns-2007.dwg", 85888, 0xdaa4b082b71c7484),
        ("fixtures/annotative-mtext-columns/annotative-columns-2018.dwg", 32351, 0x73048612a0b01410),
        ("fixtures/annotative-mtext-columns/annotative-columns-single-2007.dwg", 85632, 0x5a6ee629029002ae),
        ("fixtures/associative/dimassoc-perpendicular.dwg", 30202, 0x7b6c0592e1f0bc09),
        ("fixtures/associative/r2010-v2-inline-group.dwg", 6018, 0x82acfd33df809f9b),
        ("fixtures/dynamic-blocks/constraints.dwg", 41656, 0x9df154686eaa4f88),
        ("fixtures/dynamic-blocks/lookup.dwg", 36858, 0xfe916ffdcc3bbea3),
        ("fixtures/dynamic-blocks/point.dwg", 31284, 0xbdec5c6afe61dc5),
        ("fixtures/dynamic-blocks/polar.dwg", 34040, 0x50912d743bd24cbe),
        ("fixtures/dynamic-blocks/xy.dwg", 33370, 0x7852a3c29f697f5f),
        ("fixtures/issue1583/annotative-block-2007.dwg", 85344, 0xc221f3712eae349),
        ("fixtures/issue1583/annotative-block-2013.dwg", 31066, 0x5cac5288a241b444),
        ("fixtures/issue1583/annotative-block-2018.dwg", 29342, 0x14f9b9dcceba4d2e),
        ("fixtures/issue1583/annotative-mixed-2007.dwg", 88160, 0x3d0542a830771787),
        ("fixtures/issue1583/annotative-mixed-2010.dwg", 85340, 0x65ec9556767bd83d),
        ("fixtures/issue1583/annotative-single-2007.dwg", 83584, 0xbff1d341b1c618cc),
        ("fixtures/issue1583/annotative_2007.dwg", 86144, 0x6ae5e61e723968c5),
        ("fixtures/issue177/annotative_2018.dwg", 31137, 0x67417e2af855fd0d),
        ("fixtures/issue234/poly_self_intersection.dwg", 26220, 0xfbeedad0f6a5441b),
        ("fixtures/legacy_escapes/ac1015_ansi_936_cif.dwg", 5410, 0xd94e20515213a177),
        ("fixtures/legacy_escapes/ac1015_ansi_936_mif.dwg", 5400, 0x954cbb31d958d71c),
        ("fixtures/legacy_escapes/ac1015_held_0.dwg", 5403, 0x9759b92a9cdb5243),
        ("fixtures/legacy_escapes/ac1015_held_1.dwg", 5403, 0x9759b92a9cdb5243),
        ("fixtures/legacy_escapes/ac1015_held_2.dwg", 5403, 0x891ab5684bb45f1a),
        ("fixtures/legacy_escapes/ac1015_not_held.dwg", 5415, 0x6907376740054f21),
        ("fixtures/legacy_escapes/ac1018_held_0.dwg", 7105, 0xb9ef5847b4268f9),
        ("fixtures/legacy_escapes/ac1018_held_1.dwg", 7105, 0x48c367ff50be9fb7),
        ("fixtures/legacy_escapes/ac1018_held_2.dwg", 7105, 0x2820b291bcd8e96),
        ("fixtures/mtext-frame/frame-without-scale.dwg", 21321, 0x79c1203215a08fe2),
        ("fixtures/proxy_r13_r14/oda_r13.dwg", 18119, 0xc1a3c7bb2fc6ed86),
        ("fixtures/proxy_r13_r14/oda_r14.dwg", 18042, 0x34a03365e6715e6b),
        ("fixtures/subentity-data/subentities-AC1015.dwg", 7893, 0x2e5b9b8459e3483f),
        ("fixtures/subentity-data/subentities-AC1032.dwg", 8008, 0xee934ecd6bda4e20),
        ("fixtures/viewport-status-flags/viewport-status-flags.dwg", 20940, 0x7a46691514bd0879),
        ("mpolygon-fixture.dwg", 16649, 0x7be2b09fe89a630),
        ("r2004_short_header_trailer.dwg", 16933, 0x94bbb6054e7d3af),
    ];

    /// The drawings of AC1018 or later that hold an old-style polyline, a mesh
    /// or a block reference with attributes: an entity with a row of records
    /// behind it, which goes back by its bytes.
    const WITH_ROWS: [&str; 2] = ["anonymous-names.dwg", "fixtures/subentity-data/subentities-AC1032.dwg"];

    /// The records of such rows, with the entities that own them.
    fn rows(raw: &RawDrawing) -> std::collections::BTreeSet<u64> {
        let mut rows = std::collections::BTreeSet::new();
        for &(handle, _) in &raw.pairs {
            let (code, mut frame) = raw.record(handle);
            // An attribute, an end marker, a corner or a face.
            if matches!(code, 2 | 6 | 10..=14) {
                rows.insert(handle);
                rows.insert(raw.objects.read_common_entity_data(&mut frame, code).owner_handle);
            }
        }
        rows
    }

    /// Each part of a file but the index, and of the part with the records each
    /// record in its order. Of one in `rows` its handle alone.
    fn beside_rows(file: &[u8], rows: &std::collections::BTreeSet<u64>) -> Vec<u8> {
        let mut out = Vec::new();
        for entry in entries(file) {
            let name = entry.part.name.as_str();
            if entry.pages == 0 || name.is_empty() || [HANDLES, OBJECTS].contains(&name) { continue; }
            out.extend_from_slice(name.as_bytes());
            out.extend(section_bytes(file, name).unwrap());
        }
        let (raw, objects) = (RawDrawing::read(file), section_bytes(file, OBJECTS).unwrap());
        let mut pairs = raw.pairs.clone();
        pairs.sort_unstable_by_key(|(_, place)| *place);
        for (handle, _) in pairs {
            out.extend(handle.to_le_bytes());
            if !rows.contains(&handle) {
                out.extend_from_slice(&objects[record_place(&raw, &objects, handle)]);
            }
        }
        out
    }

    #[test]
    fn every_drawing_read_in_the_ordinary_way_is_written_as_before() {
        let (mut found, mut lost) = (Vec::new(), Vec::new());
        for (name, source) in drawings() {
            if source.starts_with(b"AC1009") || source.starts_with(b"AC1006") { continue; }
            let mut written = rewrite_ordinary(&source);
            let rows = rows(&RawDrawing::read(&source));
            let is_kept = !source.starts_with(b"AC1015") && !source.starts_with(b"AC1014") && !source.starts_with(b"AC1012");
            assert_eq!(WITH_ROWS.contains(&name.as_str()), is_kept && !rows.is_empty(), "{name}: the list of drawings with rows");
            if WITH_ROWS.contains(&name.as_str()) {
                lost.extend(rows.iter().filter(|handle| record_bytes(&written, **handle) != record_bytes(&source, **handle))
                    .map(|handle| format!("{name}: {handle:X} has other bytes than its source's")));
                written = beside_rows(&written, &rows);
            }
            let sum = written.iter().fold(0xcbf2_9ce4_8422_2325u64, |sum, &byte| {
                (sum ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
            });
            println!("        (\"{name}\", {}, {sum:#x}),", written.len());
            found.push((name, written.len(), sum));
        }
        let differs: Vec<_> = found.iter().filter(|(name, length, sum)| {
            !ORDINARY.contains(&(name.as_str(), *length, *sum))
        }).collect();
        assert!(differs.is_empty() && found.len() == ORDINARY.len(), "{} drawings: {differs:?}", found.len());
        assert_none_failed(&lost);
    }
}

// Two things that a record states in one of two forms. The number of its line
// weight: 28 and 29 both say "by the layer". And the kind of the reference by
// which a solid holds its history: as its own, or softly. The library knows
// one form of each, so its document cannot show which one a file has. Both are
// read here from the bits of the records.
mod one_of_two_forms {
    use super::*;

    use acadrust::entities::{acis::primitives::build_box, EntityCommon, Line, Solid3D};
    use acadrust::io::dwg::dwg_stream_readers::object_reader::entities::read_acis_entity;
    use acadrust::objects::{SolidHistoryBox, SolidHistoryNodeBase, SolidHistoryOperation};
    use acadrust::types::LineWeight;
    use acadrust::DxfVersion::{AC1015, AC1018, AC1021, AC1024, AC1027, AC1032};

    // ── The number of a line weight ─────────────────────────────────────────

    const FORMATS: [DxfVersion; 3] = [AC1015, AC1021, AC1032];

    /// Two sets of the same records, each at its place behind the set's own.
    const SETS: [u64; 2] = [0x5a000, 0x5b000];
    const BEGIN_AT: u64 = 0x110;
    const END_AT: u64 = 0x120;
    const POLYLINE_AT: u64 = 0x210;
    const VERTICES_AT: [u64; 2] = [0x220, 0x230];
    const POLYLINE_END_AT: u64 = 0x240;
    const INSERT_AT: u64 = 0x310;
    const ATTRIBUTE_AT: u64 = 0x320;
    const INSERT_END_AT: u64 = 0x330;
    const LINE_AT: u64 = 0x410;
    const POLYLINE_3D_AT: u64 = 0x510;
    const VERTICES_3D_AT: [u64; 2] = [0x520, 0x530];
    const MESH_AT: u64 = 0x610;
    const MESH_VERTICES_AT: [u64; 2] = [0x620, 0x630];
    const FACES_AT: u64 = 0x710;
    const FACES_VERTICES_AT: [u64; 2] = [0x720, 0x730];
    const FACE_AT: u64 = 0x740;

    const LINE_KIND: &str = "line";
    const KINDS: [(&str, u64); 20] = [
        ("beginning of a block", BEGIN_AT),
        ("end of a block", END_AT),
        ("2D polyline", POLYLINE_AT),
        ("vertex of a 2D polyline", VERTICES_AT[0]),
        ("vertex of a 2D polyline", VERTICES_AT[1]),
        ("end marker of a 2D polyline", POLYLINE_END_AT),
        ("block reference", INSERT_AT),
        ("attribute", ATTRIBUTE_AT),
        ("end marker of a block reference", INSERT_END_AT),
        (LINE_KIND, LINE_AT),
        ("3D polyline", POLYLINE_3D_AT),
        ("vertex of a 3D polyline", VERTICES_3D_AT[0]),
        ("vertex of a 3D polyline", VERTICES_3D_AT[1]),
        ("polygon mesh", MESH_AT),
        ("vertex of a polygon mesh", MESH_VERTICES_AT[0]),
        ("vertex of a polygon mesh", MESH_VERTICES_AT[1]),
        ("polyface mesh", FACES_AT),
        ("vertex of a polyface mesh", FACES_VERTICES_AT[0]),
        ("vertex of a polyface mesh", FACES_VERTICES_AT[1]),
        ("face of a polyface mesh", FACE_AT),
    ];

    /// A record's kind and the number it is to state, by its handle.
    type Numbers = BTreeMap<u64, (&'static str, u64)>;

    /// The records of the first set state 28 and those of the second 29, but
    /// of two vertices of one owner the second states the other number: what
    /// one record states says nothing of its owner or of its neighbour.
    fn stated() -> Numbers {
        SETS.into_iter().flat_map(|set| KINDS.map(|(kind, at)| {
            let second = [VERTICES_AT, VERTICES_3D_AT, MESH_VERTICES_AT, FACES_VERTICES_AT].iter().any(|v| v[1] == at);
            (set + at, (kind, if (set == SETS[0]) != second { 28 } else { 29 }))
        })).collect()
    }

    fn that_state(number: u64) -> Numbers {
        stated().into_iter().filter(|(_, (_, stated))| *stated == number).collect()
    }

    fn all_state(number: u64) -> Numbers {
        stated().into_iter().map(|(handle, (kind, _))| (handle, (kind, number))).collect()
    }

    /// The record's bytes in the part that holds the objects, and the bit
    /// place there at which the record's own data begins.
    fn framed(raw: &RawDrawing, objects: &[u8], handle: u64) -> (std::ops::Range<usize>, usize) {
        let place = record_place(raw, objects, handle);
        let size = usize::from(u16::from_le_bytes([objects[place.start], objects[place.start + 1]]));
        let begin = (place.end - 2 - size) * 8;
        (place, begin)
    }

    /// The bit place of a record's line weight: the byte that ends the data
    /// which every entity has.
    fn weight_place(raw: &RawDrawing, objects: &[u8], handle: u64) -> usize {
        let (code, mut frame) = raw.record(handle);
        let common = raw.objects.read_common_entity_data(&mut frame, code);
        frame.check_error().expect("common data of an entity");
        let place = framed(raw, objects, handle).1 + frame.position_in_bits() as usize - 8;
        assert_eq!(bits(objects, place, 8), u64::from(common.line_weight), "the place of {handle:X}'s line weight");
        place
    }

    fn numbers_in(file: &[u8], handles: impl IntoIterator<Item = u64>) -> BTreeMap<u64, u64> {
        let raw = RawDrawing::read(file);
        let objects = section_bytes(file, OBJECTS).unwrap();
        handles.into_iter().map(|handle| (handle, bits(&objects, weight_place(&raw, &objects, handle), 8))).collect()
    }

    /// A line for each kind of record of which one states another number than
    /// it is to.
    fn wrong_numbers(what: &str, file: &[u8], wanted: &Numbers) -> Vec<String> {
        let mut wrong: BTreeMap<_, Vec<String>> = BTreeMap::new();
        for (handle, stated) in numbers_in(file, wanted.keys().copied()) {
            let (kind, number) = wanted[&handle];
            if stated != number {
                wrong.entry((kind, stated, number)).or_default().push(hex(handle));
            }
        }
        wrong.into_iter().map(|((kind, stated, number), handles)| {
            format!("{what}, {kind}: {} of the records state {stated} and not {number}: {handles:?}", handles.len())
        }).collect()
    }

    fn assert_right(what: &str, wrong: &[String]) {
        assert!(wrong.is_empty(), "{what}, by the bits of the written records:\n{}", wrong.join("\n"));
    }

    const OTHER_LAYER: &str = "Other";

    fn drawing_of_two_sets(version: DxfVersion) -> CadDocument {
        let mut doc = CadDocument::with_version(version);
        let mut layer = Layer::new(OTHER_LAYER);
        layer.handle = doc.allocate_handle();
        doc.layers.add(layer).unwrap();
        for set in SETS {
            let at = |place: u64| Handle::new(set + place);
            let point = |place: u64| Vector3::new((set + place) as f64, 1.0, 0.0);
            let name = format!("Tagged{set:X}");
            let mut block = BlockRecord::new(&name);
            block.handle = at(0x100);
            block.block_entity_handle = at(BEGIN_AT);
            block.block_end_handle = at(END_AT);
            doc.block_records.add(block).unwrap();
            doc.add_entity(EntityType::Polyline2D(polyline(set))).unwrap();
            doc.add_entity(EntityType::Insert(reference(set, &name))).unwrap();
            doc.add_entity(EntityType::Line(line(set))).unwrap();
            let mut polyline = Polyline3D::new();
            polyline.common.handle = at(POLYLINE_3D_AT);
            polyline.vertices = VERTICES_3D_AT.map(|place| {
                let mut vertex = Vertex3DPolyline::new(point(place));
                vertex.handle = at(place);
                vertex
            }).into();
            doc.add_entity(EntityType::Polyline3D(polyline)).unwrap();
            let mut mesh = PolygonMeshEntity::new();
            mesh.common.handle = at(MESH_AT);
            (mesh.m_vertex_count, mesh.n_vertex_count) = (1, 2);
            mesh.vertices = MESH_VERTICES_AT.map(|place| {
                let mut vertex = PolygonMeshVertex::new();
                vertex.common.handle = at(place);
                vertex.location = point(place);
                vertex
            }).into();
            doc.add_entity(EntityType::PolygonMesh(mesh)).unwrap();
            let mut faces = PolyfaceMesh::new();
            faces.common.handle = at(FACES_AT);
            for place in FACES_VERTICES_AT {
                let mut vertex = PolyfaceVertex::new(point(place));
                vertex.common.handle = at(place);
                faces.add_vertex(vertex);
            }
            let mut face = PolyfaceFace::triangle(1, 2, 1);
            face.common.handle = at(FACE_AT);
            faces.add_face(face);
            doc.add_entity(EntityType::PolyfaceMesh(faces)).unwrap();
        }
        doc
    }

    fn polyline(set: u64) -> Polyline2D {
        let mut polyline = Polyline2D::new();
        polyline.common.handle = Handle::new(set + POLYLINE_AT);
        polyline.seqend_handle = Some(Handle::new(set + POLYLINE_END_AT));
        polyline.vertices = VERTICES_AT.map(|place| {
            let mut vertex = Vertex2D::new(Vector3::new(place as f64, 1.0, 0.0));
            vertex.handle = Handle::new(set + place);
            vertex
        }).into();
        polyline
    }

    fn reference(set: u64, block: &str) -> Insert {
        let mut insert = Insert::new(block, Vector3::ZERO);
        insert.common.handle = Handle::new(set + INSERT_AT);
        insert.seqend_handle = Some(Handle::new(set + INSERT_END_AT));
        let mut attribute = AttributeEntity::simple("TAG", "text");
        attribute.common.handle = Handle::new(set + ATTRIBUTE_AT);
        insert.attributes.push(attribute);
        insert
    }

    fn line(set: u64) -> Line {
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 1.0, 1.0, 0.0);
        line.common.handle = Handle::new(set + LINE_AT);
        line
    }

    /// The library writes the drawing with 29 in every record, and then the
    /// bits of those that are to state 28 are changed.
    fn source_of_numbers(version: DxfVersion) -> Vec<u8> {
        let mut file = write(&drawing_of_two_sets(version));
        assert_eq!(wrong_numbers("made", &file, &all_state(29)), [""; 0]);
        let raw = RawDrawing::read(&file);
        let mut objects = section_bytes(&file, OBJECTS).unwrap();
        for handle in that_state(28).into_keys() {
            let place = weight_place(&raw, &objects, handle);
            set_bits(&mut objects, place, 8, 28);
            let record = record_place(&raw, &objects, handle);
            close_record(&mut objects[record]);
        }
        set_part(&mut file, OBJECTS, &objects);
        assert_eq!(wrong_numbers("source", &file, &stated()), [""; 0], "{version:?}: what the source states");
        file
    }

    fn read_source(source: &[u8]) -> CadDocument {
        read_as_stored(source, ReadMode::Ordinary).expect("the source is read as it is stored")
    }

    /// Change what every entity has on each record of the two sets that a
    /// caller can reach.
    fn change_each(doc: &mut CadDocument, change: impl Fn(&mut EntityCommon)) {
        for set in SETS {
            for place in [BEGIN_AT, END_AT, POLYLINE_AT, INSERT_AT, LINE_AT, POLYLINE_3D_AT, MESH_AT, FACES_AT] {
                let entity = doc.get_entity_mut(Handle::new(set + place)).unwrap_or_else(|| panic!("{:X}", set + place));
                change(entity.common_mut());
                if let EntityType::Insert(insert) = entity {
                    insert.attributes.iter_mut().for_each(|attribute| change(&mut attribute.common));
                }
            }
        }
    }

    /// Each file that `make` gives in one of the formats states `wanted`.
    fn check_numbers(what: &str, wanted: &Numbers, make: impl Fn(&[u8]) -> Vec<(&'static str, Vec<u8>)>) {
        let wrong: Vec<_> = FORMATS.into_iter().flat_map(|version| {
            make(&source_of_numbers(version)).into_iter()
                .flat_map(move |(way, file)| wrong_numbers(&format!("{version:?} {way}"), &file, wanted))
        }).collect();
        assert_right(what, &wrong);
    }

    fn saves_after(source: &[u8], change: impl Fn(&mut CadDocument)) -> Vec<(&'static str, Vec<u8>)> {
        let mut doc = read_source(source);
        change(&mut doc);
        write_each_way(&doc)
    }

    fn give_a_colour(doc: &mut CadDocument) { change_each(doc, |common| common.color = Color::Index(3)); }

    fn give_a_layer(doc: &mut CadDocument) {
        change_each(doc, |common| {
            common.layer = OTHER_LAYER.into();
            common.layer_handle = None;
        });
    }

    #[test]
    fn a_record_that_states_28_for_its_line_weight_keeps_it() {
        check_numbers("the number of a line weight", &that_state(28), saves_of);
    }

    #[test]
    fn a_record_of_a_cloned_document_keeps_28_for_its_line_weight() {
        check_numbers("the number of a line weight in a clone", &that_state(28), |source| {
            let clone = read_source(source).clone();
            write_each_way(&clone)
        });
    }

    #[test]
    fn a_record_that_is_given_another_colour_keeps_28_for_its_line_weight() {
        check_numbers("the number of a line weight after a change of colour", &that_state(28), |source| {
            saves_after(source, give_a_colour)
        });
    }

    #[test]
    fn a_record_that_is_given_another_layer_keeps_28_for_its_line_weight() {
        check_numbers("the number of a line weight after a change of layer", &that_state(28), |source| {
            saves_after(source, give_a_layer)
        });
    }

    /// An entity that owns no other records is copied from its stored bytes
    /// from AC1018 on while nobody changes it. A change has it written anew,
    /// and AC1015 writes every one anew.
    #[test]
    fn a_line_that_is_written_anew_keeps_28_for_its_line_weight() {
        let line = SETS[0] + LINE_AT;
        let wanted = Numbers::from([(line, (LINE_KIND, 28))]);
        check_numbers("the number of a line's weight", &wanted, |source| {
            let changed = saves_after(source, |doc| {
                doc.get_entity_mut(Handle::new(line)).unwrap().common_mut().color = Color::Index(3);
            });
            for (way, file) in &changed {
                assert_ne!(record_bytes(source, line), record_bytes(file, line), "{way}: the line is written anew");
            }
            changed
        });
        let wrong: Vec<_> = write_each_way(&read_source(&source_of_numbers(AC1015))).into_iter()
            .flat_map(|(way, file)| wrong_numbers(way, &file, &wanted)).collect();
        assert_right("the number of an unchanged line's weight in AC1015", &wrong);
    }

    /// What was taken out and put back as an undo does is what was read. Each
    /// entity is given a colour after that, since a copy of its stored bytes
    /// would state 28 in any case.
    #[test]
    fn a_record_that_is_taken_out_and_put_back_keeps_28_for_its_line_weight() {
        let entities = [BEGIN_AT, END_AT, LINE_AT, POLYLINE_AT, INSERT_AT].map(|at| SETS[0] + at);
        let put_back = [
            BEGIN_AT, END_AT, LINE_AT, POLYLINE_AT, VERTICES_AT[0], POLYLINE_END_AT, INSERT_AT, ATTRIBUTE_AT,
            INSERT_END_AT,
        ];
        let mut wanted = that_state(28);
        wanted.retain(|handle, _| handle & !0xfff == SETS[0] && put_back.contains(&(handle & 0xfff)));
        assert_eq!(wanted.len(), put_back.len());
        check_numbers("the number of a line weight after an undo", &wanted, |source| {
            save_put_back_and_recoloured(source, &entities)
        });
    }

    /// The files after an undo and a change of colour, which all state it.
    fn save_put_back_and_recoloured(source: &[u8], entities: &[u64]) -> Vec<(&'static str, Vec<u8>)> {
        let files = saves_after(source, |doc| {
            let handles = || entities.iter().map(|handle| Handle::new(*handle));
            let images: Vec<_> = handles().map(|handle| doc.remove_entity_arc(handle).expect("an entity")).collect();
            assert!(handles().all(|handle| doc.get_entity(handle).is_none()));
            for (handle, image) in handles().zip(images) {
                assert_eq!(doc.restore_entity_arc(image), Some(handle));
                doc.get_entity_mut(handle).unwrap().common_mut().color = Color::Index(3);
            }
        });
        for (way, file) in &files {
            for handle in entities {
                assert_eq!(colour_and_layer_in(file, *handle).0, Color::Index(3), "{way}, {handle:X}: its new colour");
            }
        }
        files
    }

    /// The two ways in which an entity is taken out of a document.
    #[derive(Clone, Copy, Debug)]
    enum Removal {
        ForGood,
        /// As for an undo, which leaves the handle in its block's list. It is
        /// taken off there, since another entity is to have it.
        ForAnUndo,
    }

    const REMOVALS: [Removal; 2] = [Removal::ForGood, Removal::ForAnUndo];

    fn take_out(doc: &mut CadDocument, handle: u64, removal: Removal) {
        let handle = Handle::new(handle);
        let is_out = match removal {
            Removal::ForGood => doc.remove_entity(handle).is_some(),
            Removal::ForAnUndo => {
                let is_out = doc.remove_entity_arc(handle).is_some();
                doc.block_records.iter_mut().for_each(|block| block.entity_handles.retain(|held| *held != handle));
                is_out
            }
        };
        assert!(is_out, "{:X}: an entity to take out", handle.value());
    }

    /// What is taken out says nothing of the records that stay. Of these the
    /// line alone would be copied, and so it is given a colour.
    #[test]
    fn a_record_that_stays_when_others_are_taken_out_keeps_28_for_its_line_weight() {
        let gone = [SETS[1] + LINE_AT, SETS[0] + MESH_AT];
        let mut wanted = that_state(28);
        for of_the_mesh in [MESH_AT, MESH_VERTICES_AT[0]] {
            assert!(wanted.remove(&(SETS[0] + of_the_mesh)).is_some());
        }
        check_numbers("the number of a line weight beside what was taken out", &wanted, |source| {
            REMOVALS.into_iter().flat_map(|removal| saves_after(source, |doc| {
                gone.into_iter().for_each(|handle| take_out(doc, handle, removal));
                doc.get_entity_mut(Handle::new(SETS[0] + LINE_AT)).unwrap().common_mut().color = Color::Index(3);
            })).collect()
        });
    }

    /// Control. Both numbers stand in each source, and it is read as stored.
    #[test]
    fn control_the_sources_state_both_numbers() {
        for version in FORMATS {
            let source = source_of_numbers(version);
            let numbers = numbers_in(&source, stated().into_keys());
            for (kind, _) in KINDS {
                for number in [28, 29] {
                    assert!(stated().iter().any(|(h, (k, _))| *k == kind && numbers[h] == number), "{kind} {number}");
                }
            }
            check_index_is_kept(&source);
        }
    }

    /// Control.
    #[test]
    fn control_a_record_that_states_29_for_its_line_weight_keeps_it() {
        check_numbers("the number of a line weight", &that_state(29), |source| {
            let mut files = saves_of(source);
            files.extend(saves_after(source, give_a_colour));
            files.extend(saves_after(source, give_a_layer));
            files.extend(write_each_way(&read_source(source).clone()));
            files
        });
    }

    /// Control.
    #[test]
    fn control_a_line_copied_from_its_stored_bytes_keeps_its_number() {
        for version in [AC1021, AC1032] {
            let source = source_of_numbers(version);
            for (way, file) in saves_of(&source) {
                for (line, number) in [(SETS[0] + LINE_AT, 28), (SETS[1] + LINE_AT, 29)] {
                    assert_eq!(record_bytes(&source, line), record_bytes(&file, line), "{version:?} {way}: copied");
                    assert_eq!(numbers_in(&file, [line])[&line], number, "{version:?} {way}: the line's number");
                }
            }
        }
    }

    /// Control. A caller's weight is written, whichever number the record had.
    #[test]
    fn control_a_line_weight_that_a_caller_sets_is_written() {
        for (weight, number) in [(LineWeight::W0_25, 7), (LineWeight::ByBlock, 30), (LineWeight::Default, 31)] {
            let reached: Numbers = all_state(number).into_iter().filter(|(handle, _)| {
                [BEGIN_AT, END_AT, POLYLINE_AT, INSERT_AT, ATTRIBUTE_AT, LINE_AT, POLYLINE_3D_AT, MESH_AT, FACES_AT]
                    .contains(&(handle & 0xfff))
            }).collect();
            assert_eq!(reached.len(), 18);
            check_numbers(&format!("{weight:?} set by a caller"), &reached, |source| {
                saves_after(source, |doc| change_each(doc, |common| common.line_weight = weight))
            });
        }
    }

    const ENTITIES: [&str; 6] = ["LINE", "INSERT", "ATTRIB", "SEQEND", "BLOCK", "ENDBLK"];

    /// The numbers of the entities that `file` has and `source` has not.
    fn added_numbers(source: &[u8], file: &[u8]) -> BTreeMap<u64, (String, u64)> {
        let before = RawDrawing::read(source).inventory();
        let mut added = RawDrawing::read(file).inventory();
        added.retain(|handle, kind| {
            !before.contains_key(handle)
                && (ENTITIES.contains(&kind.as_str()) || kind.starts_with("VERTEX") || kind.starts_with("POLYLINE"))
        });
        let numbers = numbers_in(file, added.keys().copied());
        added.into_iter().map(|(handle, kind)| (handle, (kind, numbers[&handle]))).collect()
    }

    /// Control. A new record states 29, and so does a copy of one that states 28.
    #[test]
    fn control_new_records_and_copies_state_29() {
        let set = SETS[0];
        let add_new = |doc: &mut CadDocument| {
            let mut block = BlockRecord::new("New");
            block.handle = doc.allocate_handle();
            block.block_entity_handle = doc.allocate_handle();
            block.block_end_handle = doc.allocate_handle();
            doc.block_records.add(block).unwrap();
            vec![EntityType::Line(line(set)), EntityType::Polyline2D(polyline(set)),
                EntityType::Insert(reference(set, "New"))]
        };
        let copy = |doc: &mut CadDocument| -> Vec<EntityType> {
            [LINE_AT, POLYLINE_AT, INSERT_AT].map(|at| doc.get_entity(Handle::new(set + at)).unwrap().clone()).into()
        };
        let ways: [(&str, &dyn Fn(&mut CadDocument) -> Vec<EntityType>, usize); 2] =
            [("new", &add_new, 10), ("copied", &copy, 8)];
        for version in FORMATS {
            let source = source_of_numbers(version);
            for (what, entities, count) in ways {
                for (way, file) in saves_after(&source, |doc| {
                    for mut entity in entities(doc) {
                        without_handles(&mut entity);
                        doc.add_entity(entity).unwrap();
                    }
                }) {
                    let added = added_numbers(&source, &file);
                    assert_eq!(added.len(), count, "{version:?} {way}, {what} records: {added:?}");
                    assert!(added.values().all(|(_, number)| *number == 29), "{version:?} {way}, {what}: {added:?}");
                }
            }
        }
    }

    /// The records of the first set's polyline and block reference, as read.
    fn records_of_the_copied() -> Numbers {
        let copied = [
            POLYLINE_AT, VERTICES_AT[0], VERTICES_AT[1], POLYLINE_END_AT, INSERT_AT, ATTRIBUTE_AT, INSERT_END_AT,
        ];
        let mut wanted = stated();
        wanted.retain(|handle, _| handle & !0xfff == SETS[0] && copied.contains(&(handle & 0xfff)));
        assert_eq!(wanted.len(), copied.len());
        wanted
    }

    /// Add a copy of the polyline and one of the reference. Only the copy's
    /// own handle is cleared, and where it is asked those of its attributes:
    /// it still brings the handles of the other records the original owns.
    fn add_copies(doc: &mut CadDocument, clear_attributes: bool) -> [Handle; 2] {
        [POLYLINE_AT, INSERT_AT].map(|at| {
            let mut copy = doc.get_entity(Handle::new(SETS[0] + at)).unwrap().clone();
            copy.common_mut().handle = Handle::NULL;
            if let (EntityType::Insert(insert), true) = (&mut copy, clear_attributes) {
                insert.attributes.iter_mut().for_each(|attribute| attribute.common.handle = Handle::NULL);
            }
            doc.add_entity(copy).unwrap()
        })
    }

    /// A copy takes nothing from the original, and states 29 itself. An
    /// attribute that keeps the original's handle is written under one of its
    /// own.
    #[test]
    fn a_record_of_an_entity_that_is_copied_keeps_28_for_its_line_weight() {
        for clear_attributes in [false, true] {
            let what = format!("the number of a line weight beside a copy, attributes cleared: {clear_attributes}");
            check_numbers(&what, &records_of_the_copied(), |source| {
                let files = saves_after(source, |doc| { add_copies(doc, clear_attributes); });
                for (way, file) in &files {
                    let added = added_numbers(source, file);
                    assert_eq!(added.len(), 7, "{way}, records of the copies: {added:?}");
                    assert!(added.values().all(|(_, number)| *number == 29), "{way}, the copies: {added:?}");
                }
                files
            });
        }
    }

    #[test]
    fn a_record_of_an_entity_whose_copy_is_taken_out_keeps_28_for_its_line_weight() {
        for clear_attributes in [false, true] {
            let what = format!("the number of a line weight after a copy, attributes cleared: {clear_attributes}");
            check_numbers(&what, &records_of_the_copied(), |source| {
                let files = saves_after(source, |doc| {
                    for copy in add_copies(doc, clear_attributes) {
                        take_out(doc, copy.value(), Removal::ForGood);
                    }
                });
                for (way, file) in &files {
                    assert_eq!(added_numbers(source, file), BTreeMap::new(), "{way}: the copies are out");
                }
                files
            });
        }
    }

    /// A new polyline may bring a corner under the handle of an entity that
    /// stands: the save gives the corner another. The line is given a colour,
    /// since a copy of its stored bytes would state 28 in any case.
    #[test]
    fn a_line_whose_handle_a_new_corner_brings_keeps_28_for_its_line_weight() {
        let line = SETS[0] + LINE_AT;
        let wanted = Numbers::from([(line, (LINE_KIND, 28))]);
        check_numbers("the number of a line's weight beside a corner under its handle", &wanted, |source| {
            let files = saves_after(source, |doc| {
                doc.get_entity_mut(Handle::new(line)).unwrap().common_mut().color = Color::Index(3);
                let mut added = EntityType::Polyline2D(polyline(SETS[0]));
                without_handles(&mut added);
                if let EntityType::Polyline2D(added) = &mut added {
                    added.vertices[0].handle = Handle::new(line);
                }
                doc.add_entity(added).unwrap();
            });
            for (way, file) in &files {
                assert_eq!(RawDrawing::read(file).inventory()[&line], "LINE", "{way}: what has the line's handle");
                assert_eq!(colour_and_layer_in(file, line).0, Color::Index(3), "{way}: the line's new colour");
                let added = added_numbers(source, file);
                assert_eq!(added.len(), 4, "{way}, records of the new polyline: {added:?}");
                assert!(added.values().all(|(_, number)| *number == 29), "{way}, the new polyline: {added:?}");
            }
            files
        });
    }

    /// The document gives each record of the entity a handle.
    fn without_handles(entity: &mut EntityType) {
        entity.common_mut().handle = Handle::NULL;
        match entity {
            EntityType::Polyline2D(polyline) => {
                polyline.seqend_handle = None;
                polyline.vertices.iter_mut().for_each(|vertex| vertex.handle = Handle::NULL);
            }
            EntityType::Insert(insert) => {
                insert.seqend_handle = None;
                insert.attributes.iter_mut().for_each(|attribute| attribute.common.handle = Handle::NULL);
            }
            _ => {}
        }
    }

    /// Control. A new record under a handle that another had, which stated 28,
    /// in whichever way that one was taken out.
    #[test]
    fn control_a_new_record_under_a_freed_handle_states_29() {
        for removal in REMOVALS {
            check_freed_handles(removal);
        }
    }

    /// Control. The same for the two markers of a new block. No caller adds
    /// them as entities: the writer makes them, since the document has none.
    #[test]
    fn control_a_new_block_with_the_markers_handles_of_another_states_29() {
        let [begin, end] = [BEGIN_AT, END_AT].map(|at| SETS[0] + at);
        let mut wanted = all_state(29);
        wanted.retain(|handle, _| [begin, end].contains(handle));
        assert_eq!(wanted.len(), 2);
        for removal in REMOVALS {
            check_numbers(&format!("the markers of a new block, {removal:?}"), &wanted, |source| {
                saves_after(source, |doc| {
                    for marker in [begin, end] {
                        take_out(doc, marker, removal);
                    }
                    let name = format!("Tagged{:X}", SETS[0]);
                    let old = doc.block_records.remove(&name).expect("the block to take out");
                    let markers = [old.block_entity_handle, old.block_end_handle].map(|marker| marker.value());
                    assert_eq!(markers, [begin, end]);
                    let mut block = BlockRecord::new(&name);
                    block.handle = old.handle;
                    block.block_entity_handle = Handle::new(begin);
                    block.block_end_handle = Handle::new(end);
                    doc.block_records.add(block).unwrap();
                    assert!(markers.iter().all(|marker| doc.get_entity(Handle::new(*marker)).is_none()));
                })
            });
        }
    }

    fn check_freed_handles(removal: Removal) {
        let set = SETS[0];
        let freed = [LINE_AT, POLYLINE_AT, VERTICES_AT[0], POLYLINE_END_AT, INSERT_AT, ATTRIBUTE_AT, INSERT_END_AT];
        let wanted = all_state(29).into_iter()
            .filter(|(handle, _)| handle & !0xfff == set && freed.contains(&(handle & 0xfff))).collect();
        let take_all_out = |doc: &mut CadDocument| {
            for at in [LINE_AT, POLYLINE_AT, INSERT_AT] {
                take_out(doc, set + at, removal);
            }
        };
        check_numbers(&format!("new records of the same kinds, {removal:?}"), &wanted, |source| {
            saves_after(source, |doc| {
                take_all_out(doc);
                for entity in [EntityType::Line(line(set)), EntityType::Polyline2D(polyline(set)),
                    EntityType::Insert(reference(set, &format!("Tagged{set:X}")))] {
                    doc.add_entity(entity).unwrap();
                }
            })
        });
        // An entity of another kind under the handle of a record that an
        // entity owned.
        let owned: Vec<_> = [VERTICES_AT[0], POLYLINE_END_AT, ATTRIBUTE_AT].map(|at| set + at).into();
        let wanted = owned.iter().map(|handle| (*handle, ("circle", 29))).collect();
        check_numbers(&format!("circles, {removal:?}"), &wanted, |source| {
            saves_after(source, |doc| {
                take_all_out(doc);
                for handle in &owned {
                    let mut circle = Circle::new();
                    circle.common.handle = Handle::new(*handle);
                    doc.add_entity(EntityType::Circle(circle)).unwrap();
                }
            })
        });
    }

    /// Control. The ordinary way of reading gives 29 for a record that is
    /// written anew without its stored bytes. From AC1018 on each entity that
    /// nobody changed is copied from them, with the corners, faces, attributes
    /// and end marker it owns, and keeps the number it states; the beginning
    /// and the end of a block are written anew. A record that a caller changed
    /// keeps the number too, as long as it means the line weight.
    #[test]
    fn control_an_ordinary_read_folds_the_two_numbers() {
        for version in FORMATS {
            let source = source_of_numbers(version);
            let anew = all_state(29);
            let mut untouched = anew.clone();
            if version >= AC1018 {
                untouched = stated();
                for set in SETS {
                    for marker in [BEGIN_AT, END_AT] {
                        untouched.insert(set + marker, anew[&(set + marker)]);
                    }
                }
            }
            for (way, file) in write_each_way(&read_ordinary(&source)) {
                assert_right("an ordinary read", &wrong_numbers(&format!("{version:?} {way}"), &file, &untouched));
            }
            let mut changed = read_ordinary(&source);
            give_a_colour(&mut changed);
            let kept = if version >= AC1018 { stated() } else { anew };
            for (way, file) in write_each_way(&changed) {
                let what = format!("{version:?} {way}, changed");
                assert_right("an ordinary read, changed", &wrong_numbers(&what, &file, &kept));
            }
        }
    }

    /// Control.
    #[test]
    fn control_a_save_in_another_format_states_29() {
        for from in FORMATS {
            let mut doc = read_source(&source_of_numbers(from));
            for to in [AC1015, AC1018, AC1021, AC1024, AC1027, AC1032].into_iter().filter(|to| *to != from) {
                doc.version = to;
                for (way, file) in write_each_way(&doc) {
                    assert_eq!(RawDrawing::read(&file).version, to);
                    let what = format!("{from:?} to {to:?} {way}");
                    assert_right("another format", &wrong_numbers(&what, &file, &all_state(29)));
                }
            }
        }
    }

    // ── How a solid holds its history ───────────────────────────────────────

    /// The formats in which a solid's record names a history.
    const SOLID_FORMATS: [DxfVersion; 4] = [AC1021, AC1024, AC1027, AC1032];
    /// Those of them in which a solid is never copied from its stored bytes.
    const WRITTEN_ANEW: [DxfVersion; 2] = [AC1027, AC1032];

    const HOLDS_AS_ITS_OWN: u64 = 0x5c100;
    const HOLDS_SOFTLY: u64 = 0x5c200;
    const WITHOUT_HISTORY: u64 = 0x5c300;
    const SOLIDS: [u64; 3] = [HOLDS_AS_ITS_OWN, HOLDS_SOFTLY, WITHOUT_HISTORY];

    /// The codes by which a reference states its kind.
    const AS_ITS_OWN: u64 = 3;
    const SOFTLY: u64 = 4;
    const BY_A_HARD_POINTER: u64 = 5;

    /// The code of the reference by which a solid's record names its history,
    /// the handle it gives, and the bit place of the code in the part that
    /// holds the objects. It is the record's last reference.
    fn history_in(file: &[u8], solid: u64) -> (u64, u64, usize) {
        let raw = RawDrawing::read(file);
        let objects = section_bytes(file, OBJECTS).unwrap();
        let (code, mut frame) = raw.record(solid);
        assert_eq!(fixed_type_name(code), Some("3DSOLID"), "{solid:X}");
        let common = raw.objects.read_common_entity_data(&mut frame, code);
        read_acis_entity(&mut frame, raw.dwg_version(), raw.version, common.has_ds_data);
        frame.check_error().expect("a solid's data");
        let end = (record_place(&raw, &objects, solid).end - 2) * 8;
        let place = end - frame.handle_remaining_bits() as usize;
        let length = bits(&objects, place + 4, 4) as usize;
        let behind = end - (place + 8 + 8 * length);
        assert!(behind < 8, "{solid:X}: {behind} bits behind the reference to the history");
        (bits(&objects, place, 4), bits(&objects, place + 8, 8 * length), place)
    }

    fn history_of(doc: &CadDocument, solid: u64) -> Option<Handle> {
        match doc.get_entity(Handle::new(solid)) {
            Some(EntityType::Solid3D(solid)) => solid.history_handle,
            other => panic!("{solid:X}: {other:?}"),
        }
    }

    fn solid_mut(doc: &mut CadDocument, solid: u64) -> &mut Solid3D {
        match doc.get_entity_mut(Handle::new(solid)) {
            Some(EntityType::Solid3D(solid)) => solid,
            other => panic!("{solid:X}: {other:?}"),
        }
    }

    fn boxed(handle: u64) -> EntityType {
        let mut solid = Solid3D::from_sat(&build_box([0.0; 3], 2.0, 3.0, 4.0).to_sat_string());
        solid.common.handle = Handle::new(handle);
        EntityType::Solid3D(solid)
    }

    fn make_history(doc: &mut CadDocument, solid: u64) -> u64 {
        doc.create_solid_history(Handle::new(solid), SolidHistoryOperation::Box(Box::new(SolidHistoryBox {
            base: SolidHistoryNodeBase::new(1), ..Default::default()
        }))).expect("a history for the solid");
        history_of(doc, solid).unwrap().value()
    }

    struct Solids {
        file: Vec<u8>,
        /// The histories of the first two solids.
        histories: [u64; 2],
    }

    fn source_of_solids(version: DxfVersion) -> Solids { source_of_solids_held(version, AS_ITS_OWN) }

    /// Two solids with a history and one without. The library writes both
    /// references softly, and the code of the first is made `held` in its bits.
    fn source_of_solids_held(version: DxfVersion, held: u64) -> Solids {
        let mut doc = CadDocument::with_version(version);
        let mut layer = Layer::new(OTHER_LAYER);
        layer.handle = doc.allocate_handle();
        doc.layers.add(layer).unwrap();
        for solid in SOLIDS {
            doc.add_entity(boxed(solid)).unwrap();
        }
        let histories = [HOLDS_AS_ITS_OWN, HOLDS_SOFTLY].map(|solid| make_history(&mut doc, solid));
        let mut file = write(&doc);
        let (kind, history, place) = history_in(&file, HOLDS_AS_ITS_OWN);
        assert_eq!((kind, history), (SOFTLY, histories[0]), "{version:?}: as the library writes it");
        let raw = RawDrawing::read(&file);
        let mut objects = section_bytes(&file, OBJECTS).unwrap();
        set_bits(&mut objects, place, 4, held);
        let record = record_place(&raw, &objects, HOLDS_AS_ITS_OWN);
        close_record(&mut objects[record]);
        set_part(&mut file, OBJECTS, &objects);
        let source = Solids { file, histories };
        assert_eq!(wrong_history("source", &source.file, HOLDS_AS_ITS_OWN, held, histories[0]), None);
        assert_eq!(wrong_history("source", &source.file, HOLDS_SOFTLY, SOFTLY, histories[1]), None);
        source
    }

    fn wrong_history(what: &str, file: &[u8], solid: u64, kind: u64, history: u64) -> Option<String> {
        let (stated, named, _) = history_in(file, solid);
        ((stated, named) != (kind, history)).then(|| format!(
            "{what}, solid {solid:X}: its history {named:X} is held by a reference of code {stated}, \
             and not {history:X} by one of code {kind}"
        ))
    }

    /// In each file that `make` gives, the solid holds its history as `kind`.
    fn check_held(
        what: &str, formats: &[DxfVersion], kinds: &[(usize, u64)],
        make: impl Fn(&[u8]) -> Vec<(&'static str, Vec<u8>)>,
    ) {
        check_held_in(what, formats, source_of_solids, kinds, make);
    }

    fn check_held_in(
        what: &str, formats: &[DxfVersion], source: impl Fn(DxfVersion) -> Solids, kinds: &[(usize, u64)],
        make: impl Fn(&[u8]) -> Vec<(&'static str, Vec<u8>)>,
    ) {
        let mut wrong = Vec::new();
        for version in formats {
            let source = source(*version);
            for (way, file) in make(&source.file) {
                wrong.extend(kinds.iter().filter_map(|&(at, kind)| {
                    wrong_history(&format!("{version:?} {way}"), &file, SOLIDS[at], kind, source.histories[at])
                }));
            }
        }
        assert_right(what, &wrong);
    }

    fn give_solids_a_colour(doc: &mut CadDocument) {
        for solid in SOLIDS {
            solid_mut(doc, solid).common.color = Color::Index(3);
        }
    }

    fn give_solids_a_layer(doc: &mut CadDocument) {
        for solid in SOLIDS {
            let common = &mut solid_mut(doc, solid).common;
            common.layer = OTHER_LAYER.into();
            common.layer_handle = None;
        }
    }

    /// The colour and the layer's handle that a written record states.
    fn colour_and_layer_in(file: &[u8], handle: u64) -> (Color, u64) {
        let raw = RawDrawing::read(file);
        let (code, mut frame) = raw.record(handle);
        let common = raw.objects.read_common_entity_data(&mut frame, code);
        frame.check_error().expect("common data of an entity");
        (common.color, common.layer_handle)
    }

    /// The files of `doc` with its solids recoloured, which all state it.
    fn save_recoloured_solids(mut doc: CadDocument) -> Vec<(&'static str, Vec<u8>)> {
        give_solids_a_colour(&mut doc);
        let files = write_each_way(&doc);
        for (way, file) in &files {
            for solid in SOLIDS {
                assert_eq!(colour_and_layer_in(file, solid).0, Color::Index(3), "{way}, solid {solid:X}: its new colour");
            }
        }
        files
    }

    /// The same with its solids on the other layer.
    fn save_solids_on_another_layer(mut doc: CadDocument) -> Vec<(&'static str, Vec<u8>)> {
        give_solids_a_layer(&mut doc);
        let layer = doc.layers.get(OTHER_LAYER).expect("the other layer").handle.value();
        let files = write_each_way(&doc);
        for (way, file) in &files {
            for solid in SOLIDS {
                assert_eq!(colour_and_layer_in(file, solid).1, layer, "{way}, solid {solid:X}: its new layer");
            }
        }
        files
    }

    #[test]
    fn a_solid_that_holds_its_history_as_its_own_keeps_it_so() {
        check_held("how a solid holds its history", &WRITTEN_ANEW, &[(0, AS_ITS_OWN)], saves_of);
    }

    #[test]
    fn a_solid_of_a_cloned_document_holds_its_history_as_its_own() {
        check_held("how a solid holds its history in a clone", &WRITTEN_ANEW, &[(0, AS_ITS_OWN)], |source| {
            write_each_way(&read_source(source).clone())
        });
    }

    #[test]
    fn a_recoloured_solid_of_a_cloned_document_holds_its_history_as_its_own() {
        let kinds = [(0, AS_ITS_OWN)];
        check_held("how a recoloured solid of a clone holds its history", &SOLID_FORMATS, &kinds, |source| {
            save_recoloured_solids(read_source(source).clone())
        });
    }

    /// Also in the two formats in which an unchanged solid is copied.
    #[test]
    fn a_solid_that_is_given_another_colour_holds_its_history_as_its_own() {
        check_held("how a recoloured solid holds its history", &SOLID_FORMATS, &[(0, AS_ITS_OWN)], |source| {
            save_recoloured_solids(read_source(source))
        });
    }

    #[test]
    fn a_solid_that_is_given_another_layer_holds_its_history_as_its_own() {
        check_held("how a solid on another layer holds its history", &SOLID_FORMATS, &[(0, AS_ITS_OWN)], |source| {
            save_solids_on_another_layer(read_source(source))
        });
    }

    #[test]
    fn a_solid_that_stays_when_others_are_taken_out_holds_its_history_as_its_own() {
        let kinds = [(0, AS_ITS_OWN)];
        check_held("how a solid beside what was taken out holds its history", &SOLID_FORMATS, &kinds, |source| {
            REMOVALS.into_iter().flat_map(|removal| {
                let files = saves_after(source, |doc| {
                    [HOLDS_SOFTLY, WITHOUT_HISTORY].into_iter().for_each(|solid| take_out(doc, solid, removal));
                    solid_mut(doc, HOLDS_AS_ITS_OWN).common.color = Color::Index(3);
                });
                for (way, file) in &files {
                    assert_eq!(colour_and_layer_in(file, HOLDS_AS_ITS_OWN).0, Color::Index(3), "{way}: its new colour");
                }
                files
            }).collect()
        });
    }

    #[test]
    fn a_solid_that_is_taken_out_and_put_back_holds_its_history_as_its_own() {
        check_held("how a solid holds its history after an undo", &SOLID_FORMATS, &[(0, AS_ITS_OWN)], |source| {
            save_put_back_and_recoloured(source, &[HOLDS_AS_ITS_OWN])
        });
    }

    /// The kind that was read comes back, and not only the one of code 3.
    #[test]
    fn a_solid_that_holds_its_history_by_a_hard_pointer_keeps_it_so() {
        let held = |version| source_of_solids_held(version, BY_A_HARD_POINTER);
        for version in SOLID_FORMATS {
            check_index_is_kept(&held(version).file);
        }
        check_held_in("a hard pointer to a history", &WRITTEN_ANEW, held, &[(0, BY_A_HARD_POINTER)], saves_of);
    }

    #[test]
    fn a_recoloured_solid_holds_its_history_by_a_hard_pointer() {
        let held = |version| source_of_solids_held(version, BY_A_HARD_POINTER);
        let kinds = [(0, BY_A_HARD_POINTER)];
        check_held_in("a recoloured solid's hard pointer", &SOLID_FORMATS, held, &kinds, |source| {
            save_recoloured_solids(read_source(source))
        });
    }

    /// Control. Both kinds stand in each source, and it is read as stored.
    #[test]
    fn control_the_sources_hold_a_history_in_both_ways() {
        for version in SOLID_FORMATS {
            let source = source_of_solids(version);
            let found = SOLIDS.map(|solid| history_in(&source.file, solid)).map(|(kind, history, _)| (kind, history));
            let [own, soft] = source.histories;
            assert_eq!(found, [(AS_ITS_OWN, own), (SOFTLY, soft), (SOFTLY, 0)], "{version:?}");
            check_index_is_kept(&source.file);
        }
    }

    /// Control.
    #[test]
    fn control_a_solid_that_holds_its_history_softly_keeps_it_so() {
        check_held("how a solid holds its history", &SOLID_FORMATS, &[(1, SOFTLY)], |source| {
            let mut files = saves_of(source);
            files.extend(saves_after(source, give_solids_a_colour));
            files.extend(saves_after(source, give_solids_a_layer));
            files.extend(write_each_way(&read_source(source).clone()));
            files
        });
    }

    /// Control.
    #[test]
    fn control_a_solid_copied_from_its_stored_bytes_keeps_how_it_holds_its_history() {
        check_held("a copied solid", &[AC1021, AC1024], &[(0, AS_ITS_OWN), (1, SOFTLY)], |source| {
            let files = saves_of(source);
            for (way, file) in &files {
                assert_eq!(record_bytes(source, SOLIDS[0]), record_bytes(file, SOLIDS[0]), "{way}: copied");
            }
            files
        });
    }

    /// What `change` leaves of the first solid's reference: softly, by the
    /// handle that it gives.
    fn check_soft_after(what: &str, change: impl Fn(&mut CadDocument, [u64; 2]) -> (u64, u64)) {
        let mut wrong = Vec::new();
        for version in SOLID_FORMATS {
            let source = source_of_solids(version);
            let mut doc = read_source(&source.file);
            let (solid, history) = change(&mut doc, source.histories);
            for (way, file) in write_each_way(&doc) {
                wrong.extend(wrong_history(&format!("{version:?} {way}"), &file, solid, SOFTLY, history));
            }
        }
        assert_right(what, &wrong);
    }

    /// Control. As the library writes it today, for the solid that held its
    /// first history as its own.
    #[test]
    fn control_another_history_is_held_softly() {
        check_soft_after("a new history", |doc, histories| {
            let history = make_history(doc, HOLDS_AS_ITS_OWN);
            assert!(!histories.contains(&history));
            (HOLDS_AS_ITS_OWN, history)
        });
        check_soft_after("the history of another solid", |doc, [_, other]| {
            solid_mut(doc, HOLDS_SOFTLY).history_handle = None;
            solid_mut(doc, HOLDS_AS_ITS_OWN).history_handle = Some(Handle::new(other));
            (HOLDS_AS_ITS_OWN, other)
        });
        check_soft_after("no history", |doc, _| {
            assert!(!doc.delete_solid_history(Handle::new(HOLDS_AS_ITS_OWN)).is_empty());
            (HOLDS_AS_ITS_OWN, 0)
        });
    }

    /// Control. A new solid and a copy hold a history softly.
    #[test]
    fn control_new_solids_and_copies_hold_a_history_softly() {
        const NEW: u64 = 0x5d100;
        check_soft_after("a new solid", |doc, _| {
            doc.add_entity(boxed(NEW)).unwrap();
            (NEW, make_history(doc, NEW))
        });
        let copy = |doc: &mut CadDocument| {
            let mut solid = doc.get_entity(Handle::new(HOLDS_AS_ITS_OWN)).unwrap().clone();
            solid.common_mut().handle = Handle::new(NEW);
            doc.add_entity(solid).unwrap();
        };
        check_soft_after("a copy that names the same history", |doc, [own, _]| {
            copy(doc);
            (NEW, own)
        });
        check_soft_after("a copy with a history of its own", |doc, [own, _]| {
            copy(doc);
            doc.copy_solid_history(Handle::new(HOLDS_AS_ITS_OWN), Handle::new(NEW)).expect("a copy of the history");
            let history = history_of(doc, NEW).unwrap().value();
            assert_ne!(history, own);
            (NEW, history)
        });
    }

    /// Control. A new solid at the handle of one that was taken out, in
    /// whichever way, naming a history at the handle of the old one's.
    #[test]
    fn control_a_new_solid_under_a_freed_handle_holds_its_history_softly() {
        for removal in REMOVALS {
            check_freed_solid(removal);
        }
    }

    fn check_freed_solid(removal: Removal) {
        check_soft_after(&format!("a new solid under a freed handle, {removal:?}"), |doc, [own, _]| {
            let objects = doc.objects.clone();
            take_out(doc, HOLDS_AS_ITS_OWN, removal);
            objects.into_iter().for_each(|(handle, object)| {
                doc.objects.entry(handle).or_insert(object);
            });
            let mut solid = boxed(HOLDS_AS_ITS_OWN);
            if let EntityType::Solid3D(solid) = &mut solid {
                solid.history_handle = Some(Handle::new(own));
            }
            doc.add_entity(solid).unwrap();
            (HOLDS_AS_ITS_OWN, own)
        });
    }

    /// Control. The ordinary way of reading, in which AC1021 and AC1024 copy
    /// an unchanged solid.
    #[test]
    fn control_an_ordinary_read_holds_a_history_softly() {
        let ordinary = |source: &[u8]| write_each_way(&read_ordinary(source));
        check_held("an ordinary read", &WRITTEN_ANEW, &[(0, SOFTLY), (1, SOFTLY)], ordinary);
        check_held("an ordinary read", &[AC1021, AC1024], &[(0, AS_ITS_OWN), (1, SOFTLY)], ordinary);
        check_held("an ordinary read, recoloured", &SOLID_FORMATS, &[(0, SOFTLY), (1, SOFTLY)], |source| {
            let mut doc = read_ordinary(source);
            give_solids_a_colour(&mut doc);
            write_each_way(&doc)
        });
    }

    /// Control.
    #[test]
    fn control_a_save_in_another_format_holds_a_history_softly() {
        for from in SOLID_FORMATS {
            let source = source_of_solids(from);
            let mut doc = read_source(&source.file);
            for to in SOLID_FORMATS.into_iter().filter(|to| *to != from) {
                doc.version = to;
                for (way, file) in write_each_way(&doc) {
                    assert_eq!(RawDrawing::read(&file).version, to);
                    let what = format!("{from:?} to {to:?} {way}");
                    let wrong = [0, 1].into_iter().filter_map(|at| {
                        wrong_history(&what, &file, SOLIDS[at], SOFTLY, source.histories[at])
                    }).collect::<Vec<_>>();
                    assert_right("another format", &wrong);
                }
            }
        }
    }
}

// The point, the wires and the silhouettes that a solid, a region, a body or a
// surface holds beside its shape. From the format of 2013 on the shape itself,
// the body, lies in the drawing's data store, and the record of the entity
// holds what shows it: a point, a number of isolines, wires and silhouettes. A
// drawing that is read as it is stored keeps that part of the record, bit for
// bit and whole, while the body and the second body behind the part are the
// ones that were read and nobody changed the number of isolines or the mark of
// the wires' list. In every other case the record has the short form of the
// part: the number of isolines and the mark, and no point, wire or silhouette.
// A solid, a region or a body whose record held a point and neither list has
// a rule of its own: while its body is the one that was read, the point stands
// in the short form, whatever a caller makes of the number of isolines, of the
// mark and of the second body.
//
// The library writes no such list for an entity of its own, so each source is
// written by the library and the part is then put into the records, bit by
// bit. A written record is held against those bits and by its length. The
// document is no measure of it: where a record has no point, the library's
// reader puts the middle of the body there, and it gives values, which do not
// tell in what form a number was stored.
mod points_beside_bodies {
    use super::*;

    use acadrust::entities::acis::primitives::build_box;
    use acadrust::entities::solid3d::{AcisData, Body, Region, Silhouette, Solid3D, Wire, WireType};
    use acadrust::entities::{EmbeddedEntity, Line, Surface, SurfaceData, SurfaceKind};
    use acadrust::io::dwg::dwg_stream_writers::{
        handle_writer::write_handles, object_writer::DwgObjectWriter, DwgBitWriter,
    };
    use acadrust::DxfVersion::{AC1018, AC1021, AC1024, AC1027, AC1032};
    use acadrust::SabWriter;

    const DATA_STORE: &str = "AcDb:AcDsPrototype_1b";
    const VERSIONS: [DxfVersion; 2] = [AC1027, AC1032];
    const KINDS: [Kind; 3] = [Kind::Solid, Kind::Region, Kind::Body];
    /// Away from every body, so that no point worked out from one is taken
    /// for it. None of the numbers has a short form in binary.
    const POINT: Vector3 = Vector3 { x: 4550.1, y: -8200.3, z: 150.7 };

    const ISOLINES: i32 = 4;

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Kind {
        Solid,
        Region,
        Body,
        Surface,
        /// A surface whose record holds the profiles of a loft behind the part.
        Loft,
    }

    impl Kind {
        /// One of the kinds has no list of wires at all.
        fn has_wire_list(self) -> bool {
            self != Self::Region
        }
    }

    /// What a record of a source holds to show its body.
    #[derive(Clone, Copy, Default)]
    struct Holds {
        /// The record says that it has no such part, and all else is unset.
        nothing: bool,
        point: Option<Vector3>,
        wire: bool,
        silhouette: bool,
    }

    const WITH_POINT: Holds = Holds { nothing: false, point: Some(POINT), wire: false, silhouette: false };

    fn number_bits(point: Vector3) -> [u64; 3] {
        [point.x, point.y, point.z].map(f64::to_bits)
    }

    // The forms in which a record stores its numbers.

    /// Bits as they stand in a record.
    type Bits = Vec<bool>;

    fn code(text: &str) -> Bits {
        text.bytes().map(|bit| bit == b'1').collect()
    }

    fn whole(bytes: &[u8]) -> Bits {
        (0..bytes.len() * 8).map(|at| bits(bytes, at, 1) == 1).collect()
    }

    /// The long form of a number, which can hold any.
    fn long_in_full(value: i32) -> Bits {
        [code("00"), whole(&value.to_le_bytes())].concat()
    }

    fn short_in_full(value: i16) -> Bits {
        [code("00"), whole(&value.to_le_bytes())].concat()
    }

    fn double_in_full(value: f64) -> Bits {
        [code("00"), whole(&value.to_le_bytes())].concat()
    }

    /// The shortest form of a number.
    fn long(value: i32) -> Bits {
        match value {
            0 => code("10"),
            1..=255 => [code("01"), whole(&[value as u8])].concat(),
            _ => long_in_full(value),
        }
    }

    fn double(value: f64) -> Bits {
        if value.to_bits() == 0 {
            code("10")
        } else if value.to_bits() == 1f64.to_bits() {
            code("01")
        } else {
            double_in_full(value)
        }
    }

    fn vector(value: Vector3) -> Bits {
        [value.x, value.y, value.z].map(double).concat()
    }

    /// A wire of a list, each number of it in the form it is given.
    struct WireBits {
        kind: u8,
        marker: Bits,
        colour: Bits,
        index: Bits,
        count: Bits,
        points: Bits,
        transform: Bits,
    }

    impl WireBits {
        /// A visible edge in the colour of its layer, 256, in the narrow form.
        fn new(marker: i32, index: i32, points: &[Vector3]) -> Self {
            Self {
                kind: 2,
                marker: long(marker),
                colour: code("11"),
                index: long(index),
                count: long(points.len() as i32),
                points: points.iter().flat_map(|point| vector(*point)).collect(),
                transform: code("0"),
            }
        }

        fn bits(&self) -> Bits {
            [
                &whole(&[self.kind]), &self.marker, &self.colour, &self.index,
                &self.count, &self.points, &self.transform,
            ].into_iter().flatten().copied().collect()
        }
    }

    /// A silhouette for the viewport of a number, with or without a list of
    /// wires of its own.
    fn silhouette(viewport: u8, wires: Option<&[Bits]>) -> Bits {
        let vectors = [Vector3::new(7.5, 8.5, 9.5), Vector3::UNIT_Z, Vector3::UNIT_Y].map(vector).concat();
        let wires = wires.map_or(code("0"), |wires| [code("1"), long(wires.len() as i32), wires.concat()].concat());
        [code("001"), whole(&[viewport]), vectors, code("0"), wires].concat()
    }

    /// The part of a record from behind its first mark to the end of the
    /// silhouettes, and what the library's reader has to find in it.
    #[derive(Clone)]
    struct Part {
        bits: Bits,
        /// The mark that a list of wires follows.
        marked: bool,
        wires: usize,
        silhouettes: usize,
    }

    fn part(point: Option<Vector3>, wires: Option<&[Bits]>, silhouettes: &[Bits]) -> Part {
        let bits = [
            point.map_or(code("0"), |point| [code("1"), vector(point)].concat()),
            long(ISOLINES),
            wires.map_or(code("0"), |wires| [code("1"), long(wires.len() as i32), wires.concat()].concat()),
            long(silhouettes.len() as i32),
            silhouettes.concat(),
        ].concat();
        Part { bits, marked: wires.is_some(), wires: wires.map_or(0, <[Bits]>::len), silhouettes: silhouettes.len() }
    }

    /// The part with neither point nor wire nor silhouette.
    fn short(isolines: i32, marked: bool) -> Bits {
        [code("0"), long(isolines), if marked { [code("1"), long(0)].concat() } else { code("0") }, long(0)].concat()
    }

    /// The second body, which stands in the record itself behind the part.
    #[derive(Clone)]
    enum Second {
        Binary(Vec<u8>),
        Text(String),
    }

    impl Second {
        fn data(&self) -> AcisData {
            match self {
                Self::Binary(body) => AcisData::from_sab(body.clone()),
                Self::Text(text) => AcisData::from_sat(text),
            }
        }
    }

    /// What stands behind the part: the mark that no second body follows, or
    /// that body.
    fn behind(second: Option<&Second>) -> Bits {
        match second {
            None => code("1"),
            Some(Second::Binary(body)) => [code("00"), code("01"), whole(&[2]), whole(body)].concat(),
            Some(Second::Text(text)) => {
                let hidden: Vec<_> = AcisData::strip_sat_terminator(text).bytes()
                    .map(|byte| if byte <= 32 { byte } else { 159u8.wrapping_sub(byte) }).collect();
                let blocks = hidden.chunks(4096).map(|block| [long(block.len() as i32), whole(block)].concat());
                [code("00"), code("01"), whole(&[1]), blocks.flatten().collect(), long(0)].concat()
            }
        }
    }

    /// What a record of a source is given.
    #[derive(Clone)]
    struct Given {
        says: String,
        /// The first mark: the part is there, and what stands behind it.
        present: bool,
        part: Part,
        second: Option<Second>,
        in_store: bool,
    }

    impl Given {
        fn new(says: &str, part: Part) -> Self {
            Self { says: format!(" with {says}"), present: true, part, second: None, in_store: true }
        }

        fn kept(&self) -> Expected {
            if !self.present {
                return Expected::nothing();
            }
            Expected { present: true, part: self.part.bits.clone(), behind: behind(self.second.as_ref()), in_store: self.in_store }
        }

        /// The short form of what the record was given, with a number of
        /// isolines and a mark of the wires' list.
        fn short(&self, isolines: i32, marked: bool) -> Expected {
            Expected { part: short(isolines, marked), ..self.kept() }
        }

        /// What the library writes where the part does not go back.
        fn dropped(&self) -> Expected {
            if self.present { self.short(ISOLINES, self.part.marked) } else { self.kept() }
        }
    }

    fn given(kind: Kind, holds: Holds) -> Given {
        let edge = [WireBits::new(0, 0, &[Vector3::new(1.5, 2.5, 3.5), Vector3::new(4.5, 5.5, 6.5)]).bits()];
        let wires: Option<&[Bits]> = match (holds.wire, kind.has_wire_list()) {
            (true, _) => Some(&edge),
            (false, true) => Some(&[]),
            (false, false) => None,
        };
        let outline: &[Bits] = &[silhouette(2, None)];
        let says = [
            (holds.nothing, "nothing"), (holds.point.is_some(), "a point"),
            (holds.wire, "a wire"), (holds.silhouette, "a silhouette"),
        ].into_iter().filter(|(held, _)| *held).map(|(_, what)| what).collect::<Vec<_>>().join(" and ");
        let part = part(holds.point, wires, if holds.silhouette { outline } else { &[] });
        Given { present: !holds.nothing, ..Given::new(&says, part) }
    }

    /// What a written record has to hold.
    #[derive(Clone)]
    struct Expected {
        present: bool,
        part: Bits,
        behind: Bits,
        in_store: bool,
    }

    impl Expected {
        /// Neither the part nor anything behind it.
        fn nothing() -> Self {
            Self { present: false, part: Vec::new(), behind: Vec::new(), in_store: true }
        }

        fn length(&self) -> usize {
            self.part.len() + self.behind.len()
        }
    }

    /// A record as its bits state it.
    struct Record {
        /// The kind that the record's number or its class states.
        kind: Kind,
        /// The record's mark that its body is in the data store.
        in_store: bool,
        data: Vec<u8>,
        /// The place of the first mark.
        mark: usize,
        /// The end of the last reference. Bits without a meaning fill the
        /// record's last byte.
        end: usize,
        /// The length that the record states for its references.
        references: usize,
    }

    impl Record {
        fn of(raw: &RawDrawing, handle: Handle) -> Self {
            let handle = handle.value();
            let (code, mut reader) = raw.record(handle);
            let common = raw.objects.read_common_entity_data(&mut reader, code);
            let kind = match (code, raw.classes.get(&code)) {
                (37, _) => Kind::Region,
                (38, _) => Kind::Solid,
                (39, _) => Kind::Body,
                (_, Some((name, _))) if name == "PLANESURFACE" => Kind::Surface,
                (_, Some((name, _))) if name == "LOFTEDSURFACE" => Kind::Loft,
                other => panic!("{handle:X} is of another kind: {other:?}"),
            };
            let mark = reader.position_in_bits() as usize;
            // No reference is shorter than a byte.
            while reader.handle_remaining_bits() >= 8 {
                reader.read_handle();
            }
            reader.check_error().unwrap();
            let data = reader.raw_merged_data();
            let end = data.len() * 8 - reader.handle_remaining_bits() as usize;
            let filling = data.len() * 8 - end;
            let ones = bits(&data, end, filling);
            assert!(ones == 0 || ones == (1 << filling) - 1, "{handle:X}: only what fills the last byte");
            Self { kind, in_store: common.has_ds_data, data, mark, end, references: reader.get_handle_bits() as usize }
        }

        fn bits(&self, place: std::ops::Range<usize>) -> Bits {
            place.map(|at| bits(&self.data, at, 1) == 1).collect()
        }

        fn present(&self) -> bool {
            bits(&self.data, self.mark, 1) == 1
        }

        /// What of the record is not as expected, by the first bit that
        /// differs or by the length.
        fn wrong(&self, kind: Kind, expected: &Expected, length: Option<usize>) -> Option<String> {
            if (self.kind, self.in_store, self.present()) != (kind, expected.in_store, expected.present) {
                return Some(format!(
                    "is a {:?}, body in the store: {}, first mark: {}", self.kind, self.in_store, self.present()
                ));
            }
            let lengths = length.map_or(String::new(), |length| {
                format!("; the record has {} bits with a meaning, for {length}", self.end)
            });
            let found = self.bits(self.mark + 1..self.end);
            let differs = |wanted: &Bits, from: usize| {
                (0..wanted.len()).find(|at| found.get(from + at) != wanted.get(*at))
            };
            if let Some(at) = differs(&expected.part, 0) {
                return Some(format!("differs in bit {at} of the part, which has {} bits{lengths}", expected.part.len()));
            }
            if let Some(at) = differs(&expected.behind, expected.part.len()) {
                return Some(format!("has the part, and differs in bit {at} of the {} behind it{lengths}", expected.behind.len()));
            }
            length.filter(|length| *length != self.end)
                .map(|_| format!("has the part and what stands behind it{lengths}"))
        }
    }

    /// Put what a record is given into it, and leave all else as it was. The
    /// library has written the short form of the part.
    fn encode(file: &mut Vec<u8>, handle: Handle, given: &Given) {
        let raw = RawDrawing::read(file);
        let record = Record::of(&raw, handle);
        let was = Expected {
            present: true, part: short(ISOLINES, record.kind.has_wire_list()),
            behind: behind(given.second.as_ref()), in_store: given.in_store,
        };
        assert_eq!(record.wrong(record.kind, &was, None), None, "{handle:?}: as the library wrote it");
        let mut rest = record.mark + 1 + was.part.len();
        if !given.present {
            rest += was.behind.len();
        }
        let part = if given.present { given.part.bits.as_slice() } else { &[] };
        let (before, rest) = (record.bits(0..record.mark), record.bits(rest..record.end));
        let mut body = [before.as_slice(), &[given.present], part, &rest].concat();
        // The references end with the record's last byte, and their length in
        // bits counts what fills it.
        let mut references = record.references - (record.data.len() * 8 - record.end);
        while body.len() % 8 != 0 {
            body.push(true);
            references += 1;
        }
        let body: Vec<_> = body.chunks(8).map(|byte| byte.iter().fold(0, |value, bit| value << 1 | u8::from(*bit))).collect();
        let mut record = DwgBitWriter::new(raw.dwg_version(), raw.version);
        record.write_modular_short(body.len());
        record.write_modular_char(references);
        record.write_bytes(&body);
        record.write_bytes(&[0; 2]);
        let mut record = record.into_bytes();
        close_record(&mut record);
        put_record(file, handle.value(), &record);
    }

    /// The body, the public point, the wires and the silhouettes.
    fn parts_of(entity: &mut EntityType) -> (&mut AcisData, &mut Vector3, &mut Vec<Wire>, &mut Vec<Silhouette>) {
        macro_rules! parts {
            ($entity:expr) => {
                (&mut $entity.acis_data, &mut $entity.point_of_reference, &mut $entity.wires, &mut $entity.silhouettes)
            };
        }
        match entity {
            EntityType::Solid3D(entity) => parts!(entity),
            EntityType::Region(entity) => parts!(entity),
            EntityType::Body(entity) => parts!(entity),
            EntityType::Surface(entity) => parts!(entity),
            other => panic!("no entity with a body: {other:?}"),
        }
    }

    /// An entity whose body is a box about a place of its own.
    fn entity(kind: Kind, at: f64) -> EntityType {
        let body = build_box([10.0 * at + 1.0, 2.0, 3.0], 2.0, 3.0, 4.0).to_sat_string();
        let mut entity = match kind {
            Kind::Solid => EntityType::Solid3D(Solid3D::from_sat(&body)),
            Kind::Region => EntityType::Region(Region::from_sat(&body)),
            Kind::Body => EntityType::Body(Body::from_sat(&body)),
            Kind::Surface => {
                let mut surface = Surface::new(SurfaceKind::Plane);
                surface.acis_data = AcisData::from_sat(&body);
                EntityType::Surface(Box::new(surface))
            }
            Kind::Loft => {
                let mut surface = Surface::new(SurfaceKind::Lofted);
                let SurfaceData::Lofted { cross_section_entities, .. } = &mut surface.surface_data else { panic!("a loft") };
                cross_section_entities.extend([(0.0, 2.0), (5.0, 4.0)].map(|(height, radius)| {
                    EmbeddedEntity::Circle(Circle::from_center_radius(Vector3::new(3.0, 0.0, height), radius))
                }));
                (surface.u_isolines, surface.v_isolines) = (7, 13);
                surface.acis_data = AcisData::from_sat(&body);
                EntityType::Surface(Box::new(surface))
            }
        };
        let (data, ..) = parts_of(&mut entity);
        data.wireframe_data_present = true;
        data.wireframe_isolines = ISOLINES;
        data.wireframe_isoline_present = kind.has_wire_list();
        entity
    }

    /// The drawing without what a save lays beside a loft for older readers:
    /// the profiles are in the loft's own record alone, as a native one has it.
    fn with_a_native_loft(file: &[u8], loft: Handle) -> Vec<u8> {
        let mut bare = read_ordinary(file);
        let dictionary = bare.extension_dictionary_handle(loft).unwrap();
        let Some(ObjectType::Dictionary(entries)) = bare.objects.remove(&dictionary) else { panic!("the loft's dictionary") };
        for (_, entry) in &entries.entries {
            bare.objects.remove(entry).unwrap();
        }
        bare.get_entity_mut(loft).unwrap().common_mut().xdictionary_handle = None;
        let version = bare.version;
        let (objects, places, ..) = DwgObjectWriter::new(&bare).unwrap().write();
        let index = write_handles(&places.iter().map(|(handle, place)| (*handle, i64::from(*place))).collect::<Vec<_>>(), 0);
        let native = repack(file, version, &[], Some((OBJECTS, &objects)));
        repack(&native, version, &[], Some((HANDLES, &index)))
    }

    /// A drawing of these entities, whose records hold what each is given.
    struct Made {
        name: String,
        /// As the library wrote it, without a point in any record.
        plain: Vec<u8>,
        file: Vec<u8>,
        handles: Vec<Handle>,
        entities: Vec<(Kind, Given)>,
    }

    impl Made {
        fn new(version: DxfVersion, entities: &[(Kind, Holds)]) -> Self {
            Self::with_lines(version, entities, 0)
        }

        /// With so many lines between the first half of the entities and the
        /// second.
        fn with_lines(version: DxfVersion, entities: &[(Kind, Holds)], lines: usize) -> Self {
            Self::of(version, entities.iter().map(|(kind, holds)| (*kind, given(*kind, *holds))).collect(), lines)
        }

        fn of(version: DxfVersion, entities: Vec<(Kind, Given)>, lines: usize) -> Self {
            let names: Vec<_> = entities.iter().map(|(kind, given)| format!("{kind:?}{}", given.says)).collect();
            let name = format!("{version:?}, {}", names.join(", "));
            let mut doc = CadDocument::with_version(version);
            let mut handles = Vec::new();
            for (at, (kind, given)) in entities.iter().enumerate() {
                if at == entities.len() / 2 {
                    for line in 0..lines {
                        let line = Line::from_points(Vector3::ZERO, Vector3::new(1.0, line as f64, 0.0));
                        doc.add_entity(EntityType::Line(line)).unwrap();
                    }
                }
                let mut entity = entity(*kind, at as f64);
                let (data, ..) = parts_of(&mut entity);
                if !given.in_store {
                    data.sat_data.clear();
                }
                data.extra_acis_data = given.second.as_ref().map(|second| Box::new(second.data()));
                handles.push(doc.add_entity(entity).unwrap());
            }
            let mut plain = write(&doc);
            for (handle, _) in handles.iter().zip(&entities).filter(|(_, (kind, _))| *kind == Kind::Loft) {
                plain = with_a_native_loft(&plain, *handle);
            }
            let mut file = plain.clone();
            for (handle, (_, given)) in handles.iter().zip(&entities) {
                encode(&mut file, *handle, given);
            }
            let made = Self { name, plain, file, handles, entities };
            made.show();
            made
        }

        /// The records hold what they were given, the bodies are in the data
        /// store, unless it is said that they are not, and the drawing is read
        /// as it is stored.
        fn show(&self) {
            let store = section_bytes(&self.file, DATA_STORE).unwrap();
            let raw = RawDrawing::read(&self.file);
            let mut document = self.read();
            for (handle, (kind, given)) in self.handles.iter().zip(&self.entities) {
                let wrong = Record::of(&raw, *handle).wrong(*kind, &given.kept(), None);
                assert_eq!(wrong, None, "{}: record {handle:?} of the source", self.name);
                let (data, _, wires, silhouettes) = parts_of(document.get_entity_mut(*handle).unwrap());
                assert_eq!(
                    (wires.len(), silhouettes.len()), (given.part.wires, given.part.silhouettes),
                    "{}: the lists of {handle:?} are read", self.name
                );
                if given.present {
                    assert_eq!((data.wireframe_isolines, data.wireframe_isoline_present), (ISOLINES, given.part.marked));
                }
                let [second, expected] = [data.extra_acis_data.as_deref(), given.second.as_ref().map(Second::data).as_ref()]
                    .map(|second| second.map(|data| (data.is_binary, data.sab_data.clone(), data.sat_data.clone())));
                assert!(second == expected, "{}: the second body of {handle:?} is read", self.name);
                if !given.in_store {
                    assert!(data.sab_data.is_empty() && data.sat_data.is_empty(), "{}: a body of {handle:?}", self.name);
                    continue;
                }
                assert!(
                    !data.sab_data.is_empty() && store.windows(data.sab_data.len()).any(|bytes| bytes == data.sab_data),
                    "{}: the body of {handle:?} is in the data store", self.name
                );
            }
        }

        fn read(&self) -> CadDocument {
            let document = read_as_stored(&self.file, ReadMode::Ordinary)
                .unwrap_or_else(|error| panic!("{}: {error}", self.name));
            assert!(document.is_read_as_stored());
            document
        }

        /// What of a written record is not as expected. All else in it is as
        /// it was in the source, by its length, while the format is the same.
        fn wrong(&self, raw: &RawDrawing, handle: Handle, expected: &Expected) -> Option<String> {
            let at = self.handles.iter().position(|own| *own == handle).unwrap();
            let (kind, given) = &self.entities[at];
            let source = RawDrawing::read(&self.file);
            let length = Record::of(&source, handle).end + expected.length() - given.kept().length();
            Record::of(raw, handle).wrong(*kind, expected, (raw.version == source.version).then_some(length))
        }

        /// Every record has what `expected` makes of what it was given.
        fn assert_each(&self, cause: &str, written: &[u8], expected: impl Fn(&Given) -> Expected) {
            let raw = RawDrawing::read(written);
            for (handle, (_, given)) in self.handles.iter().zip(&self.entities) {
                let wrong = self.wrong(&raw, *handle, &expected(given));
                assert_eq!(wrong, None, "{}, {cause}: record {:X}", self.name, handle.value());
            }
        }

        /// Every record has the short form of the part it was given.
        fn assert_no_points(&self, cause: &str, written: &[u8]) {
            self.assert_each(cause, written, Given::dropped);
        }
    }

    /// The document as every writer of its format gives it.
    fn written_each_way(document: &CadDocument) -> [(&'static str, Vec<u8>); 3] {
        let mut stream = Cursor::new(Vec::new());
        DwgWriter::write_to_writer(&mut stream, document).unwrap();
        static FILES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let number = FILES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("acadrust-point-{}-{number}.dwg", std::process::id()));
        DwgWriter::write_to_file(&path, document).unwrap();
        let file = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        [("to bytes", write(document)), ("to a stream", stream.into_inner()), ("to a file", file)]
    }

    /// Each record holds what the source's record held, bit for bit.
    fn wrong_of_kept(made: &Made, handles: &[Handle], way: &str, written: &[u8]) -> Vec<String> {
        let raw = RawDrawing::read(written);
        handles.iter().filter_map(|handle| {
            let at = made.handles.iter().position(|own| own == handle).unwrap();
            let (kind, given) = &made.entities[at];
            made.wrong(&raw, *handle, &given.kept()).map(|wrong| format!(
                "{}, {way}: record {:X}, {kind:?}{}, {wrong}", made.name, handle.value(), given.says
            ))
        }).collect()
    }

    fn assert_none_wrong(wrong: Vec<String>) {
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// The record is of its kind and has the short form of the part that `was`
    /// says, whether it was read or is new. The mark of the wires stays.
    fn assert_no_point(name: &str, written: &[u8], handle: Handle, kind: Kind, was: Holds) {
        assert_dropped(name, written, handle, kind, &given(kind, was));
    }

    fn assert_dropped(name: &str, written: &[u8], handle: Handle, kind: Kind, was: &Given) {
        let wrong = Record::of(&RawDrawing::read(written), handle).wrong(kind, &was.dropped(), None);
        assert_eq!(wrong, None, "{name}: record {:X}", handle.value());
    }

    #[test]
    fn a_solid_a_region_and_a_body_keep_the_point_of_their_records() {
        let mut wrong = Vec::new();
        for version in VERSIONS {
            let made = Made::new(version, &KINDS.map(|kind| (kind, WITH_POINT)));
            let document = made.read();
            for (way, written) in written_each_way(&document) {
                wrong.extend(wrong_of_kept(&made, &made.handles, way, &written));
            }
            let again = rewrite_stored(&write(&document));
            wrong.extend(wrong_of_kept(&made, &made.handles, "read and saved again", &again));
        }
        assert_none_wrong(wrong);
    }

    /// More records than the reader takes in one part.
    const LINES: usize = 600;

    /// Unlike points, of one kind and of several, among records that the
    /// reader takes in two parts.
    #[test]
    fn each_record_of_a_long_drawing_keeps_its_own_point() {
        let kinds = [
            Kind::Solid, Kind::Solid, Kind::Region, Kind::Body,
            Kind::Body, Kind::Region, Kind::Solid, Kind::Solid,
        ];
        let mut number = 0.0;
        let entities = kinds.map(|kind| {
            number += 1.0;
            let point = Vector3::new(POINT.x + number, POINT.y - number, POINT.z * number);
            (kind, Holds { point: Some(point), ..Holds::default() })
        });
        let mut wrong = Vec::new();
        for version in VERSIONS {
            let made = Made::with_lines(version, &entities, LINES);
            let raw = RawDrawing::read(&made.file);
            // The reader takes the records in the order of the handle index.
            let between = raw.pairs.iter().map(|pair| pair.0)
                .skip_while(|handle| *handle != made.handles[3].value())
                .take_while(|handle| *handle != made.handles[4].value())
                .filter(|handle| raw.record(*handle).0 == 19).count();
            assert_eq!(between, LINES, "{version:?}: the lines lie between the two halves");
            wrong.extend(wrong_of_kept(&made, &made.handles, "of a long drawing", &write(&made.read())));
        }
        assert_none_wrong(wrong);
    }

    /// The library's reader takes the origin for no point.
    #[test]
    fn a_point_at_the_origin_is_kept_as_one() {
        let origin = Holds { point: Some(Vector3::ZERO), ..Holds::default() };
        let mut wrong = Vec::new();
        for version in VERSIONS {
            let made = Made::new(version, &KINDS.map(|kind| (kind, origin)));
            wrong.extend(wrong_of_kept(&made, &made.handles, "at the origin", &write(&made.read())));
        }
        assert_none_wrong(wrong);
    }

    /// What a caller does to one entity says nothing of another.
    #[test]
    fn an_unchanged_solid_keeps_its_point_beside_what_a_caller_changes() {
        let changes: [(&str, fn(&mut CadDocument, Handle)); 4] = [
            ("another solid moved", |document, other| {
                document.get_entity_mut(other).unwrap().translate(Vector3::new(5.0, 0.0, 0.0));
            }),
            ("another solid erased", |document, other| {
                document.remove_entity(other).unwrap();
            }),
            ("a solid added", |document, _| {
                document.add_entity(entity(Kind::Solid, 7.0)).unwrap();
            }),
            ("another solid copied", |document, other| {
                copy_of(document, other);
            }),
        ];
        let mut wrong = Vec::new();
        for version in VERSIONS {
            let made = Made::new(version, &[(Kind::Solid, WITH_POINT), (Kind::Solid, WITH_POINT)]);
            for (cause, change) in changes {
                let mut document = made.read();
                change(&mut document, made.handles[1]);
                wrong.extend(wrong_of_kept(&made, &made.handles[..1], cause, &write(&document)));
            }
        }
        assert_none_wrong(wrong);
    }

    /// An undo puts back the entity that was read, and its point with it.
    #[test]
    fn an_entity_that_an_undo_puts_back_keeps_its_point() {
        let undos: [(&str, fn(&mut CadDocument, Handle)); 2] = [
            ("taken out and put back", |document, handle| {
                let image = document.remove_entity_arc(handle).unwrap();
                assert!(document.get_entity(handle).is_none());
                assert_eq!(document.restore_entity_arc(image), Some(handle));
            }),
            ("replaced by an image of itself", |document, handle| {
                let image = std::sync::Arc::new(document.get_entity(handle).unwrap().clone());
                document.replace_entity_arc(handle, image).unwrap();
            }),
        ];
        let mut wrong = Vec::new();
        for version in VERSIONS {
            let made = Made::new(version, &KINDS.map(|kind| (kind, WITH_POINT)));
            for (cause, undo) in undos {
                let mut document = made.read();
                made.handles.iter().for_each(|handle| undo(&mut document, *handle));
                wrong.extend(wrong_of_kept(&made, &made.handles, cause, &write(&document)));
            }
        }
        assert_none_wrong(wrong);
    }

    #[test]
    fn a_clone_is_written_with_the_points_as_its_document_is() {
        let mut wrong = Vec::new();
        for version in VERSIONS {
            let made = Made::new(version, &KINDS.map(|kind| (kind, WITH_POINT)));
            let document = made.read();
            let copied = write(&document.clone());
            assert!(copied == write(&document), "{}: the clone is written otherwise", made.name);
            wrong.extend(wrong_of_kept(&made, &made.handles, "a clone", &copied));
        }
        assert_none_wrong(wrong);
    }

    /// The point that is kept is the record's. The entity has a point and a
    /// mark of its own, which a caller can set, and they do not reach the file.
    #[test]
    fn a_point_is_kept_as_it_was_read_and_not_as_a_caller_sets_it() {
        let mut wrong = Vec::new();
        for version in VERSIONS {
            let made = Made::new(version, &KINDS.map(|kind| (kind, WITH_POINT)));
            for (cause, other, mark) in [
                ("another point", Some(Vector3::new(1.25, 2.25, 3.25)), true),
                ("the mark taken away", None, false),
                ("another point and no mark", Some(Vector3::ZERO), false),
            ] {
                let mut document = made.read();
                for handle in &made.handles {
                    let (data, point, ..) = parts_of(document.get_entity_mut(*handle).unwrap());
                    data.wireframe_point_present = mark;
                    *point = other.unwrap_or(*point);
                }
                wrong.extend(wrong_of_kept(&made, &made.handles, cause, &write(&document)));
            }
        }
        assert_none_wrong(wrong);
    }

    const WITH_MORE: [Holds; 3] = [
        Holds { wire: true, ..WITH_POINT },
        Holds { silhouette: true, ..WITH_POINT },
        Holds { wire: true, silhouette: true, ..WITH_POINT },
    ];

    #[test]
    fn a_record_with_a_wire_or_a_silhouette_keeps_it_and_its_point() {
        let mut wrong = Vec::new();
        for (version, kind) in VERSIONS.into_iter().flat_map(|version| KINDS.map(|kind| (version, kind))) {
            let made = Made::new(version, &WITH_MORE.map(|holds| (kind, holds)));
            wrong.extend(wrong_of_kept(&made, &made.handles, "unchanged", &write(&made.read())));
        }
        assert_none_wrong(wrong);
    }

    /// What the record held at the read decides, and not what is left of it
    /// in the entity.
    #[test]
    fn wires_and_silhouettes_that_a_caller_clears_are_kept_as_the_record_held_them() {
        let mut wrong = Vec::new();
        for (version, kind) in VERSIONS.into_iter().flat_map(|version| KINDS.map(|kind| (version, kind))) {
            let made = Made::new(version, &WITH_MORE.map(|holds| (kind, holds)));
            let mut document = made.read();
            for handle in &made.handles {
                let (_, _, wires, silhouettes) = parts_of(document.get_entity_mut(*handle).unwrap());
                wires.clear();
                silhouettes.clear();
            }
            wrong.extend(wrong_of_kept(&made, &made.handles, "cleared", &write(&document)));
        }
        assert_none_wrong(wrong);
    }

    // Controls: what is written as before.

    #[test]
    fn control_an_entity_whose_body_a_caller_changes_has_no_point() {
        // The body is in `sab_data` where `is_binary` says so, else in `sat_data`.
        let body_of = |entity: &mut EntityType| {
            let (data, ..) = parts_of(entity);
            (data.is_binary, data.sab_data.clone(), data.sat_data.clone())
        };
        let changes: [(&str, fn(&mut EntityType)); 4] = [
            ("moved", |entity| entity.translate(Vector3::new(5.0, 6.0, 7.0))),
            ("turned", |entity| entity.rotate(Vector3::ZERO, 0.5)),
            ("with another body", |changed| {
                let other = Made::new(AC1032, &[(Kind::Solid, WITH_POINT), (Kind::Solid, WITH_POINT)]);
                let mut document = other.read();
                let body = parts_of(document.get_entity_mut(other.handles[1]).unwrap()).0.sab_data.clone();
                parts_of(changed).0.sab_data = body;
            }),
            ("with another body as text", |changed| {
                let text = std::mem::take(&mut parts_of(&mut entity(Kind::Solid, 7.0)).0.sat_data);
                assert!(!text.is_empty());
                let (data, ..) = parts_of(changed);
                (data.is_binary, data.sat_data) = (false, text);
            }),
        ];
        for (version, kind) in VERSIONS.into_iter().flat_map(|version| KINDS.map(|kind| (version, kind))) {
            let made = Made::new(version, &[(kind, WITH_POINT)]);
            for (cause, change) in changes {
                let mut document = made.read();
                let changed = document.get_entity_mut(made.handles[0]).unwrap();
                let before = body_of(changed);
                change(changed);
                assert!(
                    parts_of(changed).0.wireframe_point_present && body_of(changed) != before,
                    "{}, {cause}: the body", made.name
                );
                let written = write(&document);
                made.assert_no_points(cause, &written);
                let mut back = read_as_stored(&written, ReadMode::Ordinary).unwrap();
                let (back, ..) = parts_of(back.get_entity_mut(made.handles[0]).unwrap());
                assert!(back.sab_data != before.1, "{}, {cause}: the old body is written", made.name);
            }
        }
    }

    fn copy_of(document: &mut CadDocument, handle: Handle) -> Handle {
        let mut copy = document.get_entity(handle).unwrap().clone();
        copy.common_mut().handle = Handle::NULL;
        let copied = document.add_entity(copy).unwrap();
        assert_ne!(copied, handle);
        copied
    }

    #[test]
    fn control_an_entity_that_a_caller_adds_has_no_point() {
        for version in VERSIONS {
            let made = Made::new(version, &KINDS.map(|kind| (kind, WITH_POINT)));
            let mut document = made.read();
            let mut added: Vec<_> = made.handles.iter().zip(KINDS)
                .map(|(handle, kind)| (copy_of(&mut document, *handle), kind)).collect();
            for kind in KINDS {
                let mut entity = entity(kind, 7.0);
                let (data, point, ..) = parts_of(&mut entity);
                data.wireframe_point_present = true;
                *point = POINT;
                added.push((document.add_entity(entity).unwrap(), kind));
            }
            let written = write(&document);
            for (handle, kind) in added {
                assert_no_point(&made.name, &written, handle, kind, WITH_POINT);
            }
        }
    }

    /// Neither one with a body made for it, nor a copy of another one, nor the
    /// erased one itself, which is new to the drawing when it is added again.
    #[test]
    fn control_a_new_entity_under_the_handle_of_an_erased_one_has_no_point() {
        for (version, kind) in VERSIONS.into_iter().flat_map(|version| KINDS.map(|kind| (version, kind))) {
            let made = Made::new(version, &[(kind, WITH_POINT), (kind, WITH_POINT)]);
            let [erased, other] = made.handles[..] else { panic!("two entities") };
            for body in ["its own", "another's", "the erased one's", "the erased one's, taken out with another"] {
                let mut document = made.read();
                let removed = if body.ends_with("with another") {
                    document.remove_entities([erased, other]).swap_remove(0)
                } else {
                    document.remove_entity(erased).unwrap()
                };
                assert_eq!(removed.common().handle, erased);
                let mut new = match body {
                    "its own" => entity(kind, 7.0),
                    "another's" => document.get_entity(other).unwrap().clone(),
                    _ => removed,
                };
                let (data, point, ..) = parts_of(&mut new);
                data.wireframe_point_present = true;
                *point = POINT;
                new.common_mut().handle = erased;
                assert_eq!(document.add_entity(new).unwrap(), erased, "{}", made.name);
                let name = format!("{}, the body {body}", made.name);
                assert_no_point(&name, &write(&document), erased, kind, WITH_POINT);
            }
        }
    }

    #[test]
    fn control_a_record_that_had_no_point_gets_none() {
        for version in VERSIONS {
            let made = Made::new(version, &KINDS.map(|kind| (kind, Holds::default())));
            let mut document = made.read();
            made.assert_no_points("unchanged", &write(&document));
            // Nor where the caller says that there is one.
            for handle in &made.handles {
                let (data, point, ..) = parts_of(document.get_entity_mut(*handle).unwrap());
                data.wireframe_point_present = true;
                *point = POINT;
            }
            made.assert_no_points("with a caller's point", &write(&document));
        }
    }

    /// A record can say that it holds nothing at all to show its body, which
    /// is in the data store all the same. It says so when it is written.
    #[test]
    fn control_a_record_that_holds_nothing_beside_its_body_gets_nothing() {
        let nothing = Holds { nothing: true, ..Holds::default() };
        for version in VERSIONS {
            let made = Made::new(version, &[Kind::Solid, Kind::Region, Kind::Body, Kind::Surface].map(|kind| (kind, nothing)));
            let document = made.read();
            for (way, written) in written_each_way(&document) {
                made.assert_no_points(way, &written);
            }
            made.assert_no_points("of the ordinary reading", &write(&read_ordinary(&made.file)));
        }
    }

    /// A surface has the same part in its record.
    #[test]
    fn a_surface_keeps_the_point_of_its_record() {
        let mut wrong = Vec::new();
        for version in VERSIONS {
            let made = Made::new(version, &[(Kind::Surface, WITH_POINT)]);
            wrong.extend(wrong_of_kept(&made, &made.handles, "unchanged", &write(&made.read())));
        }
        assert_none_wrong(wrong);
    }

    #[test]
    fn control_the_ordinary_reading_leads_to_no_point() {
        for version in VERSIONS {
            let made = Made::new(version, &KINDS.map(|kind| (kind, WITH_POINT)));
            let document = read_ordinary(&made.file);
            assert!(!document.is_read_as_stored());
            for (way, written) in written_each_way(&document) {
                made.assert_no_points(way, &written);
            }
        }
    }

    /// From one of the two formats to the other no point is written. The
    /// formats before them hold the point that the entity has, and hold it
    /// as before.
    #[test]
    fn control_a_save_in_another_format_is_as_before() {
        for (version, others) in [(AC1027, [AC1032, AC1024, AC1018]), (AC1032, [AC1027, AC1024, AC1018])] {
            let made = Made::new(version, &KINDS.map(|kind| (kind, WITH_POINT)));
            for other in others {
                let mut document = made.read();
                document.version = other;
                let set = Vector3::new(1.25, 2.25, 3.25);
                *parts_of(document.get_entity_mut(made.handles[0]).unwrap()).1 = set;
                let written = write(&document);
                assert_eq!(RawDrawing::read(&written).version, other);
                if other >= AC1027 {
                    made.assert_no_points(&format!("as {other:?}"), &written);
                    continue;
                }
                let mut back = read_ordinary(&written);
                for (handle, expected) in made.handles.iter().zip([set, POINT, POINT]) {
                    let (data, point, ..) = parts_of(back.get_entity_mut(*handle).unwrap());
                    assert!(data.wireframe_point_present, "{} as {other:?}", made.name);
                    assert_eq!(number_bits(*point), number_bits(expected), "{} as {other:?}", made.name);
                }
            }
        }
    }

    /// A DXF holds nothing of the point: it is the same for the drawing with
    /// the points and for the one without.
    #[test]
    fn control_a_dxf_is_as_before() {
        for version in VERSIONS {
            let made = Made::new(version, &KINDS.map(|kind| (kind, WITH_POINT)));
            let plain = read_as_stored(&made.plain, ReadMode::Ordinary).unwrap();
            let [plain, pointed] = [&plain, &made.read()]
                .map(|document| acadrust::DxfWriter::new(document).write_to_vec().unwrap());
            assert!(plain == pointed, "{}: the DXF tells of the points", made.name);
        }
    }

    // The lists as the record held them.

    const ALL: [Kind; 4] = [Kind::Solid, Kind::Region, Kind::Body, Kind::Surface];

    fn point(x: f64, y: f64, z: f64) -> Vector3 {
        Vector3::new(x, y, z)
    }

    /// A part with a point and lists, unlike that of any other number.
    fn lists(number: i32) -> Given {
        let at = f64::from(number);
        let wires: Vec<_> = (0..=number % 3)
            .map(|index| WireBits::new(100 + number, index, &[point(at + 0.5, 1.5, 2.5), point(at, 3.5, 4.5)]).bits()).collect();
        let outlines: Vec<_> = (0..number % 2).map(|_| silhouette(3, Some(&wires))).collect();
        let part = part(Some(point(POINT.x + at, POINT.y - at, POINT.z * at)), Some(&wires), &outlines);
        Given::new(&format!("lists of its own, {number}"), part)
    }

    /// A point, two wires and a silhouette with two wires.
    const FULL: i32 = 1;

    fn full(kind: Kind) -> (Kind, Given) {
        (kind, lists(FULL))
    }

    /// A point and neither list.
    fn pointed_surface() -> (Kind, Given) {
        (Kind::Surface, given(Kind::Surface, WITH_POINT))
    }

    /// A body unlike that of any entity here.
    fn another_body() -> Vec<u8> {
        SabWriter::write(&build_box([500.0, 2.0, 3.0], 5.0, 6.0, 7.0))
    }

    fn another_text() -> String {
        build_box([600.0, 2.0, 3.0], 5.0, 6.0, 7.0).to_sat_string()
    }

    /// What a caller does to an entity.
    type Change = (&'static str, fn(&mut EntityType));

    /// What a caller does to a drawing, to an entity of it above all.
    type DrawingChange = (&'static str, fn(&mut CadDocument, Handle));

    /// What a caller does to the second body, and what is then written as it.
    type SecondChange = (&'static str, fn(&mut AcisData), Option<Second>);

    fn with_second((kind, given): (Kind, Given)) -> (Kind, Given) {
        let second = SabWriter::write(&build_box([400.0, 2.0, 3.0], 1.5, 2.5, 3.5));
        (kind, Given { says: format!("{} and a second body", given.says), second: Some(Second::Binary(second)), ..given })
    }

    /// The records after a caller changed each entity.
    fn wrong_after(made: &Made, cause: &str, change: impl Fn(&mut CadDocument, Handle)) -> Vec<String> {
        let mut document = made.read();
        made.handles.iter().for_each(|handle| change(&mut document, *handle));
        wrong_of_kept(made, &made.handles, cause, &write(&document))
    }

    #[test]
    fn a_solid_a_region_a_body_and_a_surface_keep_their_wires() {
        let wires = [
            WireBits::new(0, 0, &[point(1.5, 2.5, 3.5), point(4.5, 5.5, 6.5)]).bits(),
            WireBits { kind: 1, ..WireBits::new(300, 1, &[point(0.0, 1.0, 7.5)]) }.bits(),
        ];
        let mut wrong = Vec::new();
        for version in VERSIONS {
            let made = Made::of(version, ALL.map(|kind| {
                (kind, Given::new("a point and wires", part(Some(POINT), Some(&wires), &[])))
            }).into(), 0);
            let document = made.read();
            for (way, written) in written_each_way(&document) {
                wrong.extend(wrong_of_kept(&made, &made.handles, way, &written));
            }
            let again = rewrite_stored(&write(&document));
            wrong.extend(wrong_of_kept(&made, &made.handles, "read and saved again", &again));
        }
        assert_none_wrong(wrong);
    }

    #[test]
    fn silhouettes_are_kept_with_and_without_wires_of_their_own() {
        let wires = [WireBits::new(7, 2, &[point(1.5, 2.5, 3.5), point(4.5, 5.5, 6.5)]).bits()];
        let mut wrong = Vec::new();
        for version in VERSIONS {
            let made = Made::of(version, ALL.into_iter().flat_map(|kind| [
                ("a silhouette", part(Some(POINT), None, &[silhouette(2, None)])),
                ("silhouettes with wires", part(Some(POINT), None, &[silhouette(2, Some(&wires)), silhouette(5, Some(&wires))])),
                ("a silhouette with an empty list", part(None, Some(&[]), &[silhouette(2, Some(&[]))])),
            ].map(|(says, part)| (kind, Given::new(says, part)))).collect(), 0);
            wrong.extend(wrong_of_kept(&made, &made.handles, "unchanged", &write(&made.read())));
        }
        assert_none_wrong(wrong);
    }

    /// The number 1.0 has a short form of two bits, and need not be in it.
    #[test]
    fn a_surface_keeps_a_number_of_its_point_in_the_form_it_is_stored_in() {
        let bits = [code("1"), double(POINT.x), double_in_full(1.0), double(POINT.z), short(ISOLINES, true).split_off(1)].concat();
        let stored = Part { bits, marked: true, wires: 0, silhouettes: 0 };
        let mut wrong = Vec::new();
        for version in VERSIONS {
            let made = Made::of(version, vec![(Kind::Surface, Given::new("a 1.0 in full", stored.clone()))], 0);
            let read = *parts_of(made.read().get_entity_mut(made.handles[0]).unwrap()).1;
            assert_eq!(number_bits(read), number_bits(point(POINT.x, 1.0, POINT.z)));
            wrong.extend(wrong_of_kept(&made, &made.handles, "unchanged", &write(&made.read())));
        }
        assert_none_wrong(wrong);
    }

    /// Twelve wires without points of their own, which name the edges 0 to 11
    /// of the second body behind them, with their colour in either width.
    fn twelve_edges(kind: Kind) -> [(Kind, Given); 2] {
        let narrow = |index| WireBits::new(0x0102_0304, index, &[]);
        let wide = |index| WireBits { colour: long_in_full(256), ..WireBits::new(0, index, &[]) };
        let edges = |wire: &dyn Fn(i32) -> WireBits| (0..12).map(|index| wire(index).bits()).collect::<Vec<_>>();
        [("narrow", edges(&narrow)), ("wide", edges(&wide))].map(|(width, wires)| {
            let says = format!("12 wires without points, {width},");
            with_second((kind, Given::new(&says, part(Some(POINT), Some(&wires), &[]))))
        })
    }

    fn wrong_of_twelve_edges(made: &Made) -> Vec<String> {
        let mut document = made.read();
        for handle in &made.handles {
            let (_, _, wires, _) = parts_of(document.get_entity_mut(*handle).unwrap());
            assert!(wires.iter().zip(0..).all(|(wire, index)| {
                wire.acis_index == index && wire.points.is_empty() && wire.color == Color::ByLayer
            }), "{}: {handle:?} is read", made.name);
        }
        wrong_of_kept(made, &made.handles, "unchanged", &write(&document))
    }

    #[test]
    fn a_surface_keeps_wires_without_points_and_the_second_body_behind_them() {
        assert_none_wrong(VERSIONS.into_iter().flat_map(|version| {
            wrong_of_twelve_edges(&Made::of(version, twelve_edges(Kind::Surface).into(), 0))
        }).collect());
    }

    /// The record of a loft goes on behind the part and the second body, with
    /// its profiles and what shapes it.
    #[test]
    fn a_lofted_surface_keeps_wires_without_points_and_the_second_body_behind_them() {
        assert_none_wrong(twelve_edges(Kind::Loft).into_iter().flat_map(|loft| {
            wrong_of_twelve_edges(&Made::of(AC1032, vec![loft], 0))
        }).collect());
    }

    /// A drawing can store the second body as text.
    #[test]
    fn lists_are_kept_before_a_second_body_of_text() {
        let mut wrong = Vec::new();
        for version in VERSIONS {
            let made = Made::of(version, ALL.map(|kind| (kind, Given {
                says: " with lists and a second body of text".into(), second: Some(Second::Text(another_text())), ..lists(FULL)
            })).into(), 0);
            wrong.extend(wrong_of_kept(&made, &made.handles, "unchanged", &write(&made.read())));
        }
        assert_none_wrong(wrong);
    }

    /// A body is written from its binary where it says that it is one, and a
    /// text beside that is no part of it.
    #[test]
    fn lists_are_kept_beside_a_text_that_no_save_writes() {
        let mut wrong = Vec::new();
        for version in VERSIONS {
            let made = Made::of(version, ALL.map(|kind| with_second(full(kind))).into(), 0);
            let texts: [Change; 2] = [
                ("a text beside the body", |entity| {
                    let (data, ..) = parts_of(entity);
                    data.sat_data = another_text();
                    assert!(data.is_binary && !data.sab_data.is_empty());
                }),
                ("a text beside the second body", |entity| {
                    let second = parts_of(entity).0.extra_acis_data.as_mut().unwrap();
                    second.sat_data = another_text();
                    assert!(second.is_binary && !second.sab_data.is_empty());
                }),
            ];
            for (cause, change) in texts {
                wrong.extend(wrong_after(&made, cause, |document, handle| change(document.get_entity_mut(handle).unwrap())));
            }
        }
        assert_none_wrong(wrong);
    }

    #[test]
    fn wires_without_a_point_are_kept_and_get_none() {
        let wires = [WireBits::new(7, 2, &[point(1.5, 2.5, 3.5), point(4.5, 5.5, 6.5)]).bits()];
        let mut wrong = Vec::new();
        for version in VERSIONS {
            let made = Made::of(version, ALL.map(|kind| {
                (kind, Given::new("a wire and no point", part(None, Some(&wires), &[])))
            }).into(), 0);
            wrong.extend(wrong_of_kept(&made, &made.handles, "unchanged", &write(&made.read())));
        }
        assert_none_wrong(wrong);
    }

    /// Values that a wire of the document does not hold, and forms that a
    /// value does not tell.
    #[test]
    fn a_list_is_kept_in_the_form_it_is_stored_in() {
        let ends = [point(1.5, 2.5, 3.5), point(4.5, 5.5, 6.5)];
        let wire = || WireBits::new(7, 2, &ends);
        let one = |wire: WireBits| part(Some(POINT), Some(&[wire.bits()]), &[]);
        // The reader tries the narrow colour first, and takes the wide one
        // where that fails, as it does over these wires.
        let wide = |colour, index| WireBits { colour: long_in_full(colour), ..WireBits::new(0, index, &ends) }.bits();
        let in_full = {
            let numbers = [0.0, 1.0, 2.5, 1.0, 0.0, 3.5].map(double_in_full);
            let wire = WireBits {
                marker: long_in_full(5), colour: short_in_full(256), index: long_in_full(3),
                count: long_in_full(2), points: numbers.concat(), ..wire()
            };
            let bits = [
                code("1"), [0.0, 1.0, 9.5].map(double_in_full).concat(), long_in_full(ISOLINES),
                code("1"), long_in_full(1), wire.bits(), long_in_full(0),
            ].concat();
            Part { bits, marked: true, wires: 1, silhouettes: 0 }
        };
        let unused_code = WireBits {
            marker: code("11"), count: long(1), points: [code("11"), double(2.5), code("11")].concat(), ..wire()
        };
        let minus_zero = WireBits { count: long(1), points: [double(-0.0), double(0.0), double(-0.0)].concat(), ..wire() };
        let placed = WireBits {
            transform: [
                code("1"), vector(Vector3::UNIT_Y), vector(Vector3::UNIT_Z), vector(Vector3::UNIT_X),
                vector(point(10.5, 20.5, 30.5)), double(2.5), code("101"),
            ].concat(),
            ..wire()
        };
        let forms = [
            ("a wide colour", part(Some(POINT), Some(&[wide(256, 0), wide(7, 1)]), &[silhouette(2, Some(&[wide(0, 2)]))])),
            ("a kind above 4", one(WireBits { kind: 7, ..wire() })),
            ("a colour above 256", one(WireBits { colour: short_in_full(300), ..wire() })),
            ("a colour below 0", one(WireBits { colour: short_in_full(-2), ..wire() })),
            ("numbers in full", in_full),
            ("numbers by an unused code", one(unused_code)),
            ("a minus zero", one(minus_zero)),
            ("a minus zero in the point", part(Some(point(-0.0, 2.5, 0.0)), Some(&[wire().bits()]), &[])),
            ("a transform and a scale", one(placed)),
        ];
        let mut wrong = Vec::new();
        for version in VERSIONS {
            let made = Made::of(version, forms.iter().flat_map(|(says, part)| {
                [Kind::Solid, Kind::Surface].map(|kind| (kind, Given::new(says, part.clone())))
            }).collect(), 0);
            // The wide colour is read as one, so its list ends where it does.
            let mut document = made.read();
            let (_, _, wires, silhouettes) = parts_of(document.get_entity_mut(made.handles[0]).unwrap());
            assert_eq!([wires[0].color, wires[1].color], [Color::ByLayer, Color::Index(7)], "{version:?}");
            assert_eq!(wires[1].points, ends, "{version:?}");
            assert_eq!(silhouettes[0].wires[0].color, Color::ByBlock, "{version:?}");
            wrong.extend(wrong_of_kept(&made, &made.handles, "unchanged", &write(&document)));
        }
        assert_none_wrong(wrong);
    }

    /// Among records that the reader takes in two parts.
    #[test]
    fn each_record_of_a_long_drawing_keeps_its_own_lists() {
        let mut wrong = Vec::new();
        for version in VERSIONS {
            let kinds = ALL.into_iter().chain(ALL.into_iter().rev()).zip(1..);
            let made = Made::of(version, kinds.map(|(kind, number)| (kind, lists(number))).collect(), LINES);
            let raw = RawDrawing::read(&made.file);
            let between = raw.pairs.iter().map(|pair| pair.0)
                .skip_while(|handle| *handle != made.handles[3].value())
                .take_while(|handle| *handle != made.handles[4].value())
                .filter(|handle| raw.record(*handle).0 == 19).count();
            assert_eq!(between, LINES, "{version:?}: the lines lie between the two halves");
            wrong.extend(wrong_of_kept(&made, &made.handles, "of a long drawing", &write(&made.read())));
        }
        assert_none_wrong(wrong);
    }

    /// The byte of a body's head that counts its records.
    const COUNT_OF_RECORDS: usize = 19;

    /// Bodies whose heads count 9 records, where the library writes 0.
    fn with_counted_records(version: DxfVersion) -> Made {
        let mut made = Made::of(version, ALL.map(full).into(), 0);
        let mut document = made.read();
        let mut store = section_bytes(&made.file, DATA_STORE).unwrap();
        for handle in &made.handles {
            let body = &parts_of(document.get_entity_mut(*handle).unwrap()).0.sab_data;
            let at = store.windows(body.len()).position(|bytes| bytes == body.as_slice()).unwrap();
            assert_eq!(store[at + COUNT_OF_RECORDS], 0, "{}", made.name);
            store[at + COUNT_OF_RECORDS] = 9;
        }
        set_part(&mut made.file, DATA_STORE, &store);
        made.show();
        made
    }

    /// Where a caller changes the body of one entity, a save makes the store
    /// anew. It then encodes the others' bodies anew too, if the library itself
    /// once wrote them: here ones whose heads count records, which the library
    /// writes as 0. They are the bodies that were read all the same.
    #[test]
    fn a_body_that_a_save_encodes_anew_keeps_its_lists() {
        let mut wrong = Vec::new();
        for version in VERSIONS {
            let made = with_counted_records(version);
            for (changed, kind) in made.handles.iter().zip(ALL) {
                let mut document = made.read();
                parts_of(document.get_entity_mut(*changed).unwrap()).0.sab_data = another_body();
                let others: Vec<_> = made.handles.iter().copied().filter(|handle| handle != changed).collect();
                for handle in &others {
                    let body = &parts_of(document.get_entity_mut(*handle).unwrap()).0.sab_data;
                    assert_eq!(body[COUNT_OF_RECORDS], 9, "{}", made.name);
                }
                let written = write(&document);
                let mut back = read_as_stored(&written, ReadMode::Ordinary).unwrap();
                for handle in &others {
                    let body = &parts_of(back.get_entity_mut(*handle).unwrap()).0.sab_data;
                    assert_eq!(body[COUNT_OF_RECORDS], 0, "{}: the save encodes the body anew", made.name);
                }
                let cause = format!("encoded anew beside a changed {kind:?}");
                assert_dropped(&format!("{}, {cause}", made.name), &written, *changed, kind, &lists(FULL));
                wrong.extend(wrong_of_kept(&made, &others, &cause, &written));
            }
        }
        assert_none_wrong(wrong);
    }

    #[test]
    fn unchanged_entities_keep_their_lists_beside_what_a_caller_changes() {
        let changes: [DrawingChange; 6] = [
            ("a solid with the body of an unchanged surface", |document, other| {
                let body = document.entities().find_map(|entity| match entity {
                    EntityType::Surface(surface) => Some(surface.acis_data.sab_data.clone()),
                    _ => None,
                }).unwrap();
                parts_of(document.get_entity_mut(other).unwrap()).0.sab_data = body;
            }),
            ("a solid moved", |document, other| {
                document.get_entity_mut(other).unwrap().translate(point(5.0, 0.0, 0.0));
            }),
            ("a solid with another body", |document, other| {
                parts_of(document.get_entity_mut(other).unwrap()).0.sab_data = another_body();
            }),
            ("a solid erased", |document, other| {
                document.remove_entity(other).unwrap();
            }),
            ("a solid added", |document, _| {
                document.add_entity(entity(Kind::Solid, 70.0)).unwrap();
            }),
            ("a solid copied", |document, other| {
                copy_of(document, other);
            }),
        ];
        let mut wrong = Vec::new();
        for version in VERSIONS {
            let kinds = [Kind::Solid, Kind::Region, Kind::Body, Kind::Surface, Kind::Solid].into_iter().zip(1..);
            let made = Made::of(version, kinds.map(|(kind, number)| (kind, lists(number))).collect(), 0);
            for (cause, change) in changes {
                let mut document = made.read();
                change(&mut document, made.handles[4]);
                wrong.extend(wrong_of_kept(&made, &made.handles[..4], cause, &write(&document)));
            }
        }
        assert_none_wrong(wrong);
    }

    #[test]
    fn an_entity_that_an_undo_puts_back_keeps_its_lists() {
        let mut wrong = Vec::new();
        for version in VERSIONS {
            let made = Made::of(version, ALL.map(full).into(), 0);
            wrong.extend(wrong_after(&made, "taken out and put back", |document, handle| {
                let image = document.remove_entity_arc(handle).unwrap();
                assert_eq!(document.restore_entity_arc(image), Some(handle));
            }));
            wrong.extend(wrong_after(&made, "replaced by an image of itself", |document, handle| {
                let image = std::sync::Arc::new(document.get_entity(handle).unwrap().clone());
                document.replace_entity_arc(handle, image).unwrap();
            }));
            wrong.extend(wrong_after(&made, "moved and put back", |document, handle| {
                let image = std::sync::Arc::new(document.get_entity(handle).unwrap().clone());
                document.get_entity_mut(handle).unwrap().translate(point(5.0, 6.0, 7.0));
                document.replace_entity_arc(handle, image).unwrap();
            }));
        }
        assert_none_wrong(wrong);
    }

    #[test]
    fn a_clone_is_written_with_the_lists_as_its_document_is() {
        let mut wrong = Vec::new();
        for version in VERSIONS {
            let made = Made::of(version, ALL.map(full).into(), 0);
            let document = made.read();
            let copied = write(&document.clone());
            assert!(copied == write(&document), "{}: the clone is written otherwise", made.name);
            wrong.extend(wrong_of_kept(&made, &made.handles, "a clone", &copied));
        }
        assert_none_wrong(wrong);
    }

    /// The entity has a point, wires and silhouettes of its own, which a
    /// caller can set, and they do not reach the file.
    #[test]
    fn lists_are_kept_as_they_were_read_and_not_as_a_caller_sets_them() {
        let changes: [Change; 6] = [
            ("another point", |entity| *parts_of(entity).1 = point(1.25, 2.25, 3.25)),
            ("the point's mark taken away", |entity| parts_of(entity).0.wireframe_point_present = false),
            ("the wires cleared", |entity| parts_of(entity).2.clear()),
            ("other wires", |entity| {
                let (_, _, wires, _) = parts_of(entity);
                wires[0].selection_marker = 77;
                wires.push(Wire::from_points(vec![point(1.25, 2.25, 3.25)]));
            }),
            ("the silhouettes cleared", |entity| parts_of(entity).3.clear()),
            ("other silhouettes", |entity| {
                let (_, _, _, silhouettes) = parts_of(entity);
                silhouettes[0].wires.clear();
                silhouettes.push(Silhouette::new(9));
            }),
        ];
        let mut wrong = Vec::new();
        for version in VERSIONS {
            let made = Made::of(version, ALL.map(full).into(), 0);
            for (cause, change) in changes {
                wrong.extend(wrong_after(&made, cause, |document, handle| change(document.get_entity_mut(handle).unwrap())));
            }
        }
        assert_none_wrong(wrong);
    }

    // Controls: where the lists do not go back, and what never had any.

    /// The number of isolines and the mark of the wires' list are the
    /// caller's, and a stored list does not stand beside others than its own.
    #[test]
    fn control_a_caller_s_isolines_or_mark_leaves_neither_point_nor_list() {
        for version in VERSIONS {
            let mut entities = ALL.map(full).to_vec();
            entities.push(pointed_surface());
            let made = Made::of(version, entities, 0);
            for (cause, isolines, marked) in [("isolines 9", 9, true), ("isolines 0", 0, true), ("no mark", ISOLINES, false)] {
                let mut document = made.read();
                for handle in &made.handles {
                    let (data, ..) = parts_of(document.get_entity_mut(*handle).unwrap());
                    (data.wireframe_isolines, data.wireframe_isoline_present) = (isolines, marked);
                }
                made.assert_each(cause, &write(&document), |given| given.short(isolines, marked));
            }
            // A mark that a caller sets where the record had none.
            let outline = part(Some(POINT), None, &[silhouette(2, None)]);
            let made = Made::of(version, ALL.map(|kind| (kind, Given::new("a silhouette and no mark", outline.clone()))).into(), 0);
            let mut document = made.read();
            for handle in &made.handles {
                parts_of(document.get_entity_mut(*handle).unwrap()).0.wireframe_isoline_present = true;
            }
            made.assert_each("a mark set", &write(&document), |given| given.short(ISOLINES, true));
        }
    }

    /// A point beside which the record held neither list stands by itself in
    /// these three kinds. It stays where a caller changes what is around it.
    #[test]
    fn control_a_point_without_lists_stands_beside_what_a_caller_changes() {
        for version in VERSIONS {
            let made = Made::new(version, &KINDS.map(|kind| (kind, WITH_POINT)));
            let with_point = |isolines, marked| [code("1"), vector(POINT), short(isolines, marked).split_off(1)].concat();
            for (cause, isolines, turned, second) in [
                ("isolines 9", 9, false, None), ("isolines 0", 0, false, None), ("the mark turned", ISOLINES, true, None),
                ("a second body added", ISOLINES, false, Some(Second::Binary(another_body()))),
            ] {
                let mut document = made.read();
                for handle in &made.handles {
                    let (data, ..) = parts_of(document.get_entity_mut(*handle).unwrap());
                    data.wireframe_isolines = isolines;
                    data.wireframe_isoline_present ^= turned;
                    data.extra_acis_data = second.as_ref().map(|second| Box::new(second.data()));
                }
                made.assert_each(cause, &write(&document), |given| Expected {
                    part: with_point(isolines, given.part.marked ^ turned), behind: behind(second.as_ref()), ..given.kept()
                });
            }
        }
    }

    /// These three kinds keep such a point by its value and not by its stored
    /// bits: a 1.0 that the record holds in full is written in two bits.
    #[test]
    fn control_a_point_without_lists_is_written_in_the_short_form_of_its_numbers() {
        let rest = short(ISOLINES, true).split_off(1);
        let in_full = [code("1"), double(POINT.x), double_in_full(1.0), double(POINT.z), rest.clone()].concat();
        let by_value = [code("1"), vector(point(POINT.x, 1.0, POINT.z)), rest].concat();
        assert_eq!(in_full.len(), by_value.len() + 64);
        let stored = Part { bits: in_full, marked: true, wires: 0, silhouettes: 0 };
        for version in VERSIONS {
            let made = Made::of(version, KINDS.map(|kind| (kind, Given::new("a 1.0 in full", stored.clone()))).into(), 0);
            made.assert_each("unchanged", &write(&made.read()), |given| Expected { part: by_value.clone(), ..given.kept() });
        }
    }

    #[test]
    fn control_the_mark_of_an_empty_list_of_wires_is_as_in_the_source() {
        for version in VERSIONS {
            let made = Made::of(version, ALL.into_iter().flat_map(|kind| {
                [("an empty list", Some([].as_slice())), ("no list", None)]
                    .map(|(says, wires)| (kind, Given::new(says, part(None, wires, &[]))))
            }).collect(), 0);
            made.assert_each("unchanged", &write(&made.read()), Given::kept);
        }
    }

    /// The body is in `sab_data` where `is_binary` says so, else in `sat_data`.
    #[test]
    fn control_an_entity_whose_body_a_caller_changes_has_no_lists() {
        let changes: [Change; 5] = [
            ("moved", |entity| entity.translate(point(5.0, 6.0, 7.0))),
            ("turned", |entity| entity.rotate(Vector3::ZERO, 0.5)),
            ("with another body", |entity| parts_of(entity).0.sab_data = another_body()),
            ("with a text for a body", |entity| {
                let (data, ..) = parts_of(entity);
                (data.is_binary, data.sat_data) = (false, another_text());
                data.sab_data.clear();
            }),
            ("with a text for a body beside the old one", |entity| {
                let (data, ..) = parts_of(entity);
                (data.is_binary, data.sat_data) = (false, another_text());
                assert!(!data.sab_data.is_empty());
            }),
        ];
        for version in VERSIONS {
            let mut entities = ALL.map(full).to_vec();
            entities.push(pointed_surface());
            let made = Made::of(version, entities, 0);
            for (cause, change) in changes {
                let mut document = made.read();
                let before: Vec<_> = made.handles.iter().map(|handle| {
                    let entity = document.get_entity_mut(*handle).unwrap();
                    let before = parts_of(entity).0.sab_data.clone();
                    change(entity);
                    before
                }).collect();
                let written = write(&document);
                made.assert_no_points(cause, &written);
                let mut back = read_as_stored(&written, ReadMode::Ordinary).unwrap();
                for (handle, before) in made.handles.iter().zip(before) {
                    let body = &parts_of(back.get_entity_mut(*handle).unwrap()).0.sab_data;
                    assert!(!body.is_empty() && *body != before, "{}, {cause}: the old body is written", made.name);
                }
            }
        }
    }

    /// The body of a neighbour is in the drawing's store, and is another one
    /// for the entity that takes it.
    #[test]
    fn control_an_entity_that_takes_the_body_of_another_has_no_lists() {
        for version in VERSIONS {
            let mut entities = ALL.map(full).to_vec();
            entities.push(pointed_surface());
            let made = Made::of(version, entities, 0);
            let mut document = made.read();
            let mut bodies: Vec<_> = made.handles.iter().map(|handle| {
                parts_of(document.get_entity_mut(*handle).unwrap()).0.sab_data.clone()
            }).collect();
            bodies.rotate_left(1);
            // One alone, whose neighbour is unchanged, and then each.
            parts_of(document.get_entity_mut(made.handles[0]).unwrap()).0.sab_data.clone_from(&bodies[0]);
            let name = format!("{}, one with the body of the next", made.name);
            assert_dropped(&name, &write(&document), made.handles[0], Kind::Solid, &lists(FULL));
            for (handle, body) in made.handles.iter().zip(&bodies) {
                let own = &mut parts_of(document.get_entity_mut(*handle).unwrap()).0.sab_data;
                own.clone_from(body);
            }
            let written = write(&document);
            made.assert_no_points("each with the body of the next", &written);
            let mut back = read_as_stored(&written, ReadMode::Ordinary).unwrap();
            for (handle, body) in made.handles.iter().zip(&bodies) {
                let found = &parts_of(back.get_entity_mut(*handle).unwrap()).0.sab_data;
                assert!(found == body, "{}: the body of the next is written", made.name);
            }
        }
    }

    /// A caller changes the body to the very bytes that a save makes of the
    /// one that was read. What is written of the body is the same with and
    /// without the change, and the body is another one than was read.
    #[test]
    fn control_a_body_changed_to_what_a_save_makes_of_it_has_no_lists() {
        for version in VERSIONS {
            let made = with_counted_records(version);
            let mut document = made.read();
            // With one body more a save makes the store anew.
            document.add_entity(entity(Kind::Solid, 9.0)).unwrap();
            let unchanged = section_bytes(&write(&document), DATA_STORE).unwrap();
            for handle in &made.handles {
                let body = &mut parts_of(document.get_entity_mut(*handle).unwrap()).0.sab_data;
                assert_eq!(std::mem::take(&mut body[COUNT_OF_RECORDS]), 9);
                assert!(unchanged.windows(body.len()).any(|bytes| bytes == body.as_slice()), "{}", made.name);
            }
            let written = write(&document);
            assert!(section_bytes(&written, DATA_STORE).unwrap() == unchanged, "{}: the same bodies are written", made.name);
            made.assert_no_points("with the bytes that a save writes", &written);
        }
    }

    /// The wires can name edges of the second body, so they do not stand
    /// beside another one.
    #[test]
    fn control_a_second_body_that_a_caller_changes_leaves_no_lists() {
        let changes: [SecondChange; 3] = [
            ("another second body", |data| {
                data.extra_acis_data = Some(Box::new(AcisData::from_sab(another_body())));
            }, Some(Second::Binary(another_body()))),
            ("the second body taken out", |data| data.extra_acis_data = None, None),
            ("a text for the second body beside the old one", |data| {
                let second = data.extra_acis_data.as_mut().unwrap();
                (second.is_binary, second.sat_data) = (false, another_text());
                assert!(!second.sab_data.is_empty());
            }, Some(Second::Text(another_text()))),
        ];
        for version in VERSIONS {
            let mut entities = ALL.map(full).to_vec();
            entities.push(pointed_surface());
            let made = Made::of(version, entities.into_iter().map(with_second).collect(), 0);
            for (cause, change, second) in &changes {
                let mut document = made.read();
                for handle in &made.handles {
                    change(parts_of(document.get_entity_mut(*handle).unwrap()).0);
                }
                made.assert_each(cause, &write(&document), |given| {
                    Given { second: second.clone(), ..given.clone() }.dropped()
                });
            }
            // A second body that a caller adds where the record had none.
            let made = Made::of(version, ALL.map(full).into(), 0);
            let mut document = made.read();
            for handle in &made.handles {
                let (data, ..) = parts_of(document.get_entity_mut(*handle).unwrap());
                data.extra_acis_data = Some(Box::new(AcisData::from_sab(another_body())));
            }
            made.assert_each("a second body added", &write(&document), |given| {
                Given { second: Some(Second::Binary(another_body())), ..given.clone() }.dropped()
            });
        }
    }

    /// A record can hold lists and say that no body of it is in the store.
    /// There is then no body that could be the one that was read.
    #[test]
    fn control_lists_without_a_body_in_the_store_are_not_kept() {
        for version in VERSIONS {
            let mut entities = ALL.map(|kind| (kind, Given {
                says: " with lists and no body".into(), in_store: false, ..lists(FULL)
            })).to_vec();
            entities.push((Kind::Solid, given(Kind::Solid, Holds::default())));
            let made = Made::of(version, entities, 0);
            made.assert_no_points("unchanged", &write(&made.read()));
        }
    }

    #[test]
    fn control_an_entity_that_a_caller_adds_or_copies_has_no_lists() {
        for version in VERSIONS {
            let made = Made::of(version, ALL.map(full).into(), 0);
            let mut document = made.read();
            let mut added = Vec::new();
            for (handle, kind) in made.handles.iter().zip(ALL) {
                added.push((copy_of(&mut document, *handle), kind, lists(FULL)));
                let new = document.add_entity(with_public_lists(kind)).unwrap();
                added.push((new, kind, given(kind, Holds::default())));
            }
            let written = write(&document);
            for (handle, kind, was) in added {
                assert_dropped(&made.name, &written, handle, kind, &was);
            }
        }
    }

    /// An entity whose public fields have a point and both lists.
    fn with_public_lists(kind: Kind) -> EntityType {
        let mut entity = entity(kind, 7.0);
        let (data, place, wires, silhouettes) = parts_of(&mut entity);
        data.wireframe_point_present = true;
        *place = POINT;
        wires.push(Wire::from_points(vec![point(1.5, 2.5, 3.5), point(4.5, 5.5, 6.5)]));
        let mut outline = Silhouette::new(2);
        outline.add_wire(Wire::from_points(vec![point(1.5, 2.5, 3.5)]));
        silhouettes.push(outline);
        entity
    }

    #[test]
    fn control_a_new_entity_under_the_handle_of_an_erased_one_has_no_lists() {
        for (version, kind) in VERSIONS.into_iter().flat_map(|version| ALL.map(|kind| (version, kind))) {
            let made = Made::of(version, vec![full(kind), full(kind)], 0);
            let [erased, other] = made.handles[..] else { panic!("two entities") };
            for body in [
                "its own", "another's", "the erased one's", "the erased one's, taken out with another",
                "the erased one's, taken out as for an undo",
            ] {
                let mut document = made.read();
                let removed = if body.ends_with("with another") {
                    document.remove_entities([erased, other]).swap_remove(0)
                } else if body.ends_with("for an undo") {
                    (*document.remove_entity_arc(erased).unwrap()).clone()
                } else {
                    document.remove_entity(erased).unwrap()
                };
                let (mut new, was) = match body {
                    "its own" => (with_public_lists(kind), given(kind, Holds::default())),
                    "another's" => (document.get_entity(other).unwrap().clone(), lists(FULL)),
                    _ => (removed, lists(FULL)),
                };
                new.common_mut().handle = erased;
                assert_eq!(document.add_entity(new).unwrap(), erased, "{}", made.name);
                assert_dropped(&format!("{}, the body {body}", made.name), &write(&document), erased, kind, &was);
            }
        }
    }

    #[test]
    fn control_a_drawing_that_nobody_read_has_no_lists() {
        for version in VERSIONS {
            let mut document = CadDocument::with_version(version);
            let handles = ALL.map(|kind| document.add_entity(with_public_lists(kind)).unwrap());
            let written = write(&document);
            for (handle, kind) in handles.into_iter().zip(ALL) {
                assert_dropped(&format!("{version:?}, made"), &written, handle, kind, &given(kind, Holds::default()));
            }
        }
    }

    #[test]
    fn control_nothing_stands_behind_a_first_mark_that_a_caller_takes_away() {
        for version in VERSIONS {
            let mut entities = ALL.map(full).to_vec();
            entities.extend([pointed_surface(), with_second(full(Kind::Surface))]);
            let made = Made::of(version, entities, 0);
            let mut document = made.read();
            for handle in &made.handles {
                parts_of(document.get_entity_mut(*handle).unwrap()).0.wireframe_data_present = false;
            }
            made.assert_each("no first mark", &write(&document), |_| Expected::nothing());
        }
    }

    /// In the format of 2007 the body stands in the record, which is written
    /// from its stored bytes: also with a kind of wire that no value tells.
    #[test]
    fn control_a_record_of_ac1021_is_the_one_that_was_read() {
        const MARKER: i32 = 0x1234_5678;
        for kind in ALL {
            let mut entity = with_public_lists(kind);
            parts_of(&mut entity).2[0].selection_marker = MARKER;
            let mut document = CadDocument::with_version(AC1021);
            let handle = document.add_entity(entity).unwrap();
            let mut file = write(&document);
            edit_record(&mut file, handle.value(), |record| {
                let edge = [whole(&[2]), long_in_full(MARKER)].concat();
                let stored = whole(record);
                let places: Vec<_> = stored.windows(edge.len()).enumerate()
                    .filter(|(_, bits)| *bits == edge).map(|(at, _)| at).collect();
                let [place] = places[..] else { panic!("{kind:?}: the wire stands at {places:?}") };
                set_bits(record, place, 8, 7);
                close_record(record);
            });
            // Who takes an entity to change it takes its stored bytes away.
            let document = read_as_stored(&file, ReadMode::Ordinary).unwrap();
            let mut entity = document.get_entity(handle).unwrap().clone();
            let (_, _, wires, silhouettes) = parts_of(&mut entity);
            assert_eq!((wires.len(), wires[0].wire_type, silhouettes.len()), (1, WireType::from(7), 1), "{kind:?}");
            let [source, written] = [&file, &write(&document)].map(|file| record_bytes(file, handle.value()));
            assert!(source == written, "{kind:?}: the record is another one");
        }
    }

    #[test]
    fn control_the_ordinary_reading_leads_to_no_lists() {
        for version in VERSIONS {
            let mut entities = ALL.map(full).to_vec();
            entities.extend([pointed_surface(), with_second(full(Kind::Surface))]);
            let made = Made::of(version, entities, 0);
            made.assert_no_points("read in the ordinary way", &write(&read_ordinary(&made.file)));
            // A reading that hands out the entities can be asked for as it is
            // stored, and the document it gives is not one.
            let visited = read_as_stored(&made.file, ReadMode::Visitor).unwrap();
            assert!(!visited.is_read_as_stored());
            made.assert_no_points("read with a visitor", &write(&visited));
        }
    }

    /// From one of the two formats to the other no list is written. The
    /// formats before them hold the point and the lists that the entity has.
    #[test]
    fn control_lists_in_another_format_are_as_before() {
        for (version, others) in [(AC1027, [AC1032, AC1024, AC1018]), (AC1032, [AC1027, AC1024, AC1018])] {
            let made = Made::of(version, ALL.map(full).into(), 0);
            for other in others {
                let mut document = made.read();
                document.version = other;
                for handle in &made.handles {
                    let (_, _, wires, _) = parts_of(document.get_entity_mut(*handle).unwrap());
                    wires.push(Wire::from_points(vec![point(1.25, 2.25, 3.25)]));
                }
                let written = write(&document);
                assert_eq!(RawDrawing::read(&written).version, other);
                if other >= AC1027 {
                    made.assert_no_points(&format!("as {other:?}"), &written);
                    continue;
                }
                let mut back = read_ordinary(&written);
                for handle in &made.handles {
                    let [(point, wires, silhouettes), found] = [&mut document, &mut back].map(|document| {
                        let (_, point, wires, silhouettes) = parts_of(document.get_entity_mut(*handle).unwrap());
                        (number_bits(*point), wires.clone(), silhouettes.clone())
                    });
                    assert_eq!(wires.len(), 3);
                    assert_eq!(found, (point, wires, silhouettes), "{} as {other:?}: {handle:?}", made.name);
                }
            }
        }
    }
}

// What becomes of a member of a record's lists that names nothing in the file
// a drawing was read from, and of an empty slot. A read as stored and a save
// in the same format write each back where it stood, a handle only as long as
// no object has taken it. What a caller took away stays away, and a member
// that a caller brings has to name something.
//
// The lists are read from the records of the two files, and held against each
// other by member and place. A null member of a record's reactors or of a
// block record's list goes as it always did, so the places are counted
// without them.
mod names_nothing {
    use std::fmt::Debug;
    use std::sync::Arc;

    use super::*;

    use acadrust::document::{HandleReservation, HandleReservationError};
    use acadrust::entities::{EntityCommon, SubentityData, Table};
    use acadrust::io::dwg::crc::{crc16, CRC16_SEED};
    use acadrust::io::dwg::dwg_stream_readers::object_reader::entities::read_circle;
    use acadrust::objects::{BreakData, DataObject, DataObjectData, ImageDefinition};
    use acadrust::DxfWriter;
    use acadrust::DxfVersion::{AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032};

    const FORMATS: [DxfVersion; 8] = [AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032];
    /// The formats in which a dictionary's empty slots are lost.
    const OLDEST: &[DxfVersion] = &[AC1012, AC1014];
    /// The formats in which every entity is written anew.
    const BEFORE_AC1018: &[DxfVersion] = &[AC1012, AC1014, AC1015];
    /// The formats in which an entity nobody changed is written from its
    /// stored bytes.
    const FROM_AC1018: &[DxfVersion] = &[AC1018, AC1021, AC1024, AC1027, AC1032];

    // ── The drawing that is made ────────────────────────────────────────────

    /// Three circles and three references to a block, which the lists name.
    const LIVE: [u64; 3] = [0x61110, 0x61220, 0x61330];
    const REFERENCES: [u64; 3] = [0x62110, 0x62220, 0x62330];
    /// Circles that hold the places of the members that are to name nothing.
    /// They stay in the drawing, and no list names them any more.
    const STANDS_IN: [u64; 5] = [0x63110, 0x63220, 0x63330, 0x63440, 0x63550];
    const STANDS_IN_ALONE: u64 = 0x63660;
    /// Handles that nothing in the drawing has.
    const NOTHING: [u64; 3] = [0x64110, 0x64220, 0x64330];
    const NOTHING_ALONE: u64 = 0x64440;
    const NEVER_SEEN: u64 = 0x64550;

    const DIMENSION_STYLE: u64 = 0x65110;
    const WATCHING: u64 = 0x65220;
    const RECORD: u64 = 0x65330;
    const LONE_RECORD: u64 = 0x65440;
    const PART: u64 = 0x65550;
    const PART_BEGIN: u64 = 0x65660;
    const PART_END: u64 = 0x65770;
    const ELSEWHERE: u64 = 0x65880;
    const ELSEWHERE_BEGIN: u64 = 0x65990;
    const ELSEWHERE_END: u64 = 0x65aa0;
    /// A reference to that other block.
    const TO_ELSEWHERE: u64 = 0x62440;
    const PATH: u64 = 0x66110;
    const PATH_VERTICES: [u64; 2] = [0x66220, 0x66330];
    const PATH_END: u64 = 0x66440;
    const NAMES: u64 = 0x67110;
    const HOLDER: u64 = 0x67220;
    const NAMED: [u64; 3] = [0x67330, 0x67440, 0x67550];
    const HELD: [u64; 2] = [0x67660, 0x67770];

    /// The watching circle's radius, by which it is found under any handle.
    const RADIUS: f64 = 7.25;

    fn handles(numbers: &[u64]) -> Vec<Handle> { numbers.iter().copied().map(Handle::new).collect() }

    fn circle(handle: u64) -> EntityType {
        let mut circle = Circle::new();
        circle.common.handle = Handle::new(handle);
        circle.center = Vector3::new((handle & 0xffff) as f64, 1.0, 0.0);
        EntityType::Circle(circle)
    }

    fn reference(handle: u64) -> EntityType {
        let mut insert = Insert::new("Part", Vector3::new((handle & 0xffff) as f64, 2.0, 0.0));
        insert.common.handle = Handle::new(handle);
        EntityType::Insert(insert)
    }

    /// Let a block reference stand for another block.
    fn point_at(doc: &mut CadDocument, reference: u64, block: &str) {
        let Some(EntityType::Insert(insert)) = doc.get_entity_mut(Handle::new(reference)) else {
            panic!("{reference:X} is no block reference")
        };
        insert.block_name = block.into();
    }

    fn record(handle: u64, owner: Handle, reactors: Vec<Handle>) -> ObjectType {
        let mut record = XRecord::new();
        record.handle = Handle::new(handle);
        record.owner = owner;
        record.reactors = reactors;
        record.entries.push(XRecordEntry::string(1, format!("record {handle:X}")));
        ObjectType::XRecord(record)
    }

    fn dictionary(doc: &mut CadDocument, handle: Handle) -> &mut Dictionary {
        let Some(ObjectType::Dictionary(dictionary)) = doc.objects.get_mut(&handle) else {
            panic!("{handle:X} is no dictionary")
        };
        dictionary
    }

    fn xrecord(doc: &mut CadDocument, handle: u64) -> &mut XRecord {
        let Some(ObjectType::XRecord(record)) = doc.objects.get_mut(&Handle::new(handle)) else {
            panic!("{handle:X} is no XRECORD")
        };
        record
    }

    fn put_object(doc: &mut CadDocument, name: &str, object: ObjectType) {
        let (root, handle) = (doc.header.named_objects_dict_handle, object.intrinsic_handle());
        dictionary(doc, root).entries.push((name.into(), handle));
        doc.objects.insert(handle, object);
    }

    /// A list of a record in the made drawing. Each has the same form: see
    /// [`form`].
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum List {
        /// The reactors of a dimension style, which the document holds beside
        /// the style.
        Style,
        /// The reactors of an XRECORD, which are a field of its own.
        Record,
        /// The reactors of a circle.
        Circle,
        /// The list of the references to it that a block record holds.
        Block,
    }

    const LISTS: [List; 4] = [List::Style, List::Record, List::Circle, List::Block];

    impl List {
        fn record(self) -> u64 {
            match self {
                Self::Style => DIMENSION_STYLE,
                Self::Record => RECORD,
                Self::Circle => WATCHING,
                Self::Block => PART,
            }
        }

        fn live(self) -> [u64; 3] { if self == Self::Block { REFERENCES } else { LIVE } }

        fn is_in(self, version: DxfVersion) -> bool { self != Self::Block || version >= AC1015 }

        /// The list as a file holds it, null members and all.
        fn stored_in(self, file: &[u8]) -> Vec<u64> {
            let raw = RawDrawing::read(file);
            match self {
                Self::Block => block_header(&raw, PART).0,
                _ => reactors(&raw, self.record()),
            }
        }

        /// The list in a document. A dimension style's can only be added to.
        fn of(self, doc: &mut CadDocument) -> &mut Vec<Handle> {
            match self {
                Self::Record => &mut xrecord(doc, RECORD).reactors,
                Self::Circle => &mut doc.get_entity_mut(Handle::new(WATCHING)).unwrap().common_mut().reactors,
                Self::Block => &mut doc.block_records.get_mut("Part").unwrap().insert_handles,
                Self::Style => panic!("the reactors of a dimension style cannot be reached"),
            }
        }
    }

    fn lists_of(version: DxfVersion) -> Vec<List> {
        LISTS.into_iter().filter(|list| list.is_in(version)).collect()
    }

    /// Every format with every list it has.
    fn each_list() -> impl Iterator<Item = (DxfVersion, List)> {
        FORMATS.into_iter().flat_map(|version| lists_of(version).into_iter().map(move |list| (version, list)))
    }

    /// The list of references to it that a block record holds, and the bytes
    /// that count them.
    fn block_header(raw: &RawDrawing, handle: u64) -> (Vec<u64>, Vec<u8>) {
        let (code, mut frame) = raw.record(handle);
        raw.objects.read_common_non_entity_data(&mut frame, code);
        let block = read_block_header(&mut frame, raw.dwg_version());
        (block.insert_handles, block.insert_count_bytes)
    }

    fn reactors(raw: &RawDrawing, handle: u64) -> Vec<u64> {
        let (code, mut frame) = raw.record(handle);
        if fixed_type_name(code) == Some("CIRCLE") {
            raw.objects.read_common_entity_data(&mut frame, code).reactors
        } else {
            raw.objects.read_common_non_entity_data(&mut frame, code).reactors
        }
    }

    /// The entries of a dictionary in their order.
    fn entries(raw: &RawDrawing, handle: u64) -> Vec<(String, u64)> {
        let (code, mut frame) = raw.record(handle);
        raw.objects.read_common_non_entity_data(&mut frame, code);
        read_dictionary(&mut frame, raw.dwg_version()).entries.into_iter()
            .map(|entry| (entry.name, entry.handle)).collect()
    }

    /// The members of each list: what names nothing stands before, between
    /// and behind what names something, one handle twice, and a null member
    /// among them.
    fn form(live: [u64; 3]) -> Vec<u64> {
        vec![NOTHING[0], live[0], 0, NOTHING[1], live[1], NOTHING[2], live[2], NOTHING[1]]
    }

    /// The same with every handle one that something has.
    fn form_before(live: [u64; 3]) -> Vec<Handle> {
        let [a, b, c, d, e] = STANDS_IN;
        handles(&[a, live[0], b, c, live[1], d, live[2], e])
    }

    /// What each stand-in becomes in the lists.
    const BECOMES: [(u64, u64); 5] = [
        (STANDS_IN[0], NOTHING[0]), (STANDS_IN[1], 0), (STANDS_IN[2], NOTHING[1]),
        (STANDS_IN[3], NOTHING[2]), (STANDS_IN[4], NOTHING[1]),
    ];

    fn version_of(file: &[u8]) -> DxfVersion {
        DxfVersion::parse(std::str::from_utf8(&file[..6]).unwrap()).unwrap()
    }

    /// Let references in one record name other handles, in their places.
    fn rename(file: &mut Vec<u8>, record: u64, names: &[(u64, u64)]) {
        let mut objects = section_bytes(file, OBJECTS).unwrap();
        let raw = RawDrawing::read(file);
        let place = record_place(&raw, &objects, record);
        for &(from, to) in names { set_reference(&mut objects[place.clone()], 2..=5, from, to); }
        if raw.version < AC1015 {
            // Stored plainly, as in AC1015.
            let base = raw.base as usize;
            file[base..base + objects.len()].copy_from_slice(&objects);
        } else {
            set_part(file, OBJECTS, &objects);
        }
        assert!(section_bytes(file, OBJECTS).unwrap() == objects, "{record:X}: the file holds the changed record");
    }

    /// The drawing before any member of its lists names nothing.
    fn sound_document(version: DxfVersion) -> CadDocument {
        let mut doc = CadDocument::with_version(version);
        for handle in LIVE.into_iter().chain(STANDS_IN).chain([STANDS_IN_ALONE]) {
            doc.add_entity(circle(handle)).unwrap();
        }
        let mut path = Polyline2D::new();
        path.common.handle = Handle::new(PATH);
        path.seqend_handle = Some(Handle::new(PATH_END));
        path.vertices = PATH_VERTICES.map(|handle| {
            let mut vertex = Vertex2D::new(Vector3::new((handle & 0xffff) as f64, 3.0, 0.0));
            vertex.handle = Handle::new(handle);
            vertex
        }).into();
        doc.add_entity(EntityType::Polyline2D(path)).unwrap();
        let mut watching = circle(WATCHING);
        let EntityType::Circle(shape) = &mut watching else { panic!("a circle was made") };
        (shape.radius, shape.common.reactors) = (RADIUS, form_before(LIVE));
        doc.add_entity(watching).unwrap();

        let mut style = DimStyle::new("Own");
        style.handle = Handle::new(DIMENSION_STYLE);
        doc.dim_styles.add(style).unwrap();
        for member in form_before(LIVE) { doc.add_object_reactor(Handle::new(DIMENSION_STYLE), member); }

        let mut part = BlockRecord::new("Part");
        part.handle = Handle::new(PART);
        part.block_entity_handle = Handle::new(PART_BEGIN);
        part.block_end_handle = Handle::new(PART_END);
        part.insert_handles = form_before(REFERENCES);
        doc.block_records.add(part).unwrap();
        for handle in REFERENCES { doc.add_entity(reference(handle)).unwrap(); }
        let mut elsewhere = BlockRecord::new("Elsewhere");
        elsewhere.handle = Handle::new(ELSEWHERE);
        (elsewhere.block_entity_handle, elsewhere.block_end_handle) =
            (Handle::new(ELSEWHERE_BEGIN), Handle::new(ELSEWHERE_END));
        doc.block_records.add(elsewhere).unwrap();
        doc.add_entity(reference(TO_ELSEWHERE)).unwrap();
        point_at(&mut doc, TO_ELSEWHERE, "Elsewhere");
        for member in [LIVE[0], STANDS_IN_ALONE] {
            doc.add_object_reactor(Handle::new(PART), Handle::new(member));
        }

        let root = doc.header.named_objects_dict_handle;
        put_object(&mut doc, "OWN_RECORD", record(RECORD, root, form_before(LIVE)));
        put_object(&mut doc, "OWN_LONE_RECORD", record(LONE_RECORD, root, handles(&[STANDS_IN_ALONE])));
        // The second dictionary holds the two records that hold the places of
        // the first one's empty slots.
        let [a, b, c] = NAMED;
        let [d, e] = HELD;
        for (handle, name, named) in [
            (NAMES, "OWN_NAMES", vec![("A", a), ("", d), ("B", b), ("EMPTY", e), ("C", c)]),
            (HOLDER, "OWN_HOLDER", vec![("D", d), ("E", e)]),
        ] {
            let mut dictionary = Dictionary::new();
            (dictionary.handle, dictionary.owner) = (Handle::new(handle), root);
            dictionary.entries = named.into_iter().map(|(name, handle)| (name.into(), Handle::new(handle))).collect();
            put_object(&mut doc, name, ObjectType::Dictionary(dictionary));
        }
        for (owner, held) in [(NAMES, &NAMED[..]), (HOLDER, &HELD)] {
            for &handle in held {
                doc.objects.insert(Handle::new(handle), record(handle, Handle::new(owner), Vec::new()));
            }
        }
        doc
    }

    /// The drawing with its lists as [`form`] has them. It is shown here, by
    /// its bytes, to hold them.
    fn made(version: DxfVersion) -> Vec<u8> {
        let mut file = write(&sound_document(version));
        for list in lists_of(version) {
            rename(&mut file, list.record(), &BECOMES);
        }
        rename(&mut file, LONE_RECORD, &[(STANDS_IN_ALONE, NOTHING_ALONE)]);
        rename(&mut file, PART, &[(STANDS_IN_ALONE, NOTHING_ALONE)]);
        rename(&mut file, NAMES, &HELD.map(|handle| (handle, 0)));
        let raw = RawDrawing::read(&file);
        let inventory = raw.inventory();
        for list in lists_of(version) {
            assert_eq!(list.stored_in(&file), form(list.live()), "{version:?}: the source's {list:?}");
            for live in list.live() { assert!(inventory.contains_key(&live), "{version:?}: {live:X}"); }
        }
        for nothing in NOTHING.into_iter().chain([NOTHING_ALONE, NEVER_SEEN]) {
            assert!(!inventory.contains_key(&nothing), "{version:?}: something is at {nothing:X}");
        }
        assert_eq!(reactors(&raw, LONE_RECORD), [NOTHING_ALONE], "{version:?}");
        assert_eq!(reactors(&raw, PART), [LIVE[0], NOTHING_ALONE], "{version:?}");
        assert_eq!(entries(&raw, NAMES), names(), "{version:?}: the source's dictionary");
        file
    }

    fn names() -> Vec<(String, u64)> {
        let [a, b, c] = NAMED;
        [("A", a), ("", 0), ("B", b), ("EMPTY", 0), ("C", c)].map(|(name, handle)| (name.to_owned(), handle)).into()
    }

    fn read(source: &[u8]) -> CadDocument {
        read_as_stored(source, ReadMode::Ordinary).unwrap_or_else(|error| panic!("the source is refused: {error}"))
    }

    // ── Two lists held against each other ───────────────────────────────────

    fn without_nulls(list: &[u64]) -> Vec<u64> { list.iter().copied().filter(|member| *member != 0).collect() }

    /// A list without what names nothing in the made drawing.
    fn live_alone(list: &[u64]) -> Vec<u64> {
        list.iter().copied().filter(|member| *member != 0 && !NOTHING.contains(member) && *member != NOTHING_ALONE).collect()
    }

    /// What differs between the lists of two files, over all that were looked at.
    #[derive(Default)]
    struct Found { gone: usize, moved: usize, another: usize, added: usize, lists: Vec<String> }

    impl Found {
        /// Hold a written list against the one that it has to be: each member
        /// by its value, its occurrence and its place.
        fn compare<T: PartialEq + Debug + Clone>(&mut self, what: &str, expected: &[T], written: &[T]) {
            fn numbered<T: PartialEq + Clone>(list: &[T]) -> Vec<(T, usize)> {
                list.iter().enumerate().map(|(at, member)| {
                    (member.clone(), list[..at].iter().filter(|other| *other == member).count())
                }).collect()
            }
            if expected == written { return; }
            let (before, after) = (numbered(expected), numbered(written));
            let mut told = Vec::new();
            for (place, member) in before.iter().enumerate() {
                match after.iter().position(|other| other == member) {
                    Some(there) if there == place => {}
                    Some(there) => { self.moved += 1; told.push(format!("{:X?} moved from {place} to {there}", member.0)) }
                    None if after.get(place).is_some_and(|other| !before.contains(other)) => {
                        self.another += 1;
                        told.push(format!("{:X?} at {place} is another, {:X?}", member.0, after[place].0));
                    }
                    None => { self.gone += 1; told.push(format!("{:X?} at {place} is gone", member.0)) }
                }
            }
            for (place, member) in after.iter().enumerate() {
                let replaces = before.get(place).is_some_and(|other| !after.contains(other));
                if !before.contains(member) && !replaces {
                    self.added += 1;
                    told.push(format!("{:X?} at {place} is added", member.0));
                }
            }
            self.lists.push(format!("{what}: {expected:X?} -> {written:X?}: {}", told.join(", ")));
        }

        fn assert_none(self) {
            let Self { gone, moved, another, added, lists } = self;
            assert!(
                lists.is_empty(),
                "{gone} members gone, {moved} moved, {another} another, {added} added, in {} lists:\n{}",
                lists.len(), lists.join("\n")
            );
        }
    }

    /// Read the made drawing in each format, let a caller change it, and hold
    /// the lists of the written file against what `expected` makes of the
    /// source's, without its null members.
    fn check(
        lists: &[List],
        versions: &[DxfVersion],
        change: impl Fn(List, &mut CadDocument),
        expected: impl Fn(List, Vec<u64>) -> Vec<u64>,
    ) {
        let mut found = Found::default();
        for &version in versions {
            let source = made(version);
            for &list in lists.iter().filter(|list| list.is_in(version)) {
                let mut doc = read(&source);
                change(list, &mut doc);
                let written = write(&doc);
                found.compare(
                    &format!("{version:?} {list:?}"),
                    &expected(list, without_nulls(&list.stored_in(&source))),
                    &without_nulls(&list.stored_in(&written)),
                );
            }
        }
        found.assert_none();
    }

    /// Nobody changes the drawing: every way of saving it gives the lists back.
    fn check_unchanged(list: List, versions: &[DxfVersion]) {
        let mut found = Found::default();
        for &version in versions {
            let source = made(version);
            let expected = without_nulls(&list.stored_in(&source));
            for (save, written) in saves_of(&source) {
                found.compare(&format!("{version:?} {save}"), &expected, &without_nulls(&list.stored_in(&written)));
            }
        }
        found.assert_none();
    }

    // ── What names nothing comes back ───────────────────────────────────────

    #[test]
    fn a_dimension_styles_reactors_that_name_nothing_are_written_back() { check_unchanged(List::Style, &FORMATS); }

    #[test]
    fn an_objects_reactors_that_name_nothing_are_written_back() { check_unchanged(List::Record, &FORMATS); }

    #[test]
    fn an_entitys_reactors_that_name_nothing_are_written_back_before_ac1018() {
        check_unchanged(List::Circle, BEFORE_AC1018);
    }

    /// From AC1018 on, an entity that a caller changed is written anew too.
    #[test]
    fn a_changed_entitys_reactors_that_name_nothing_are_written_back() {
        check(&[List::Circle], FROM_AC1018, |_, doc| recolour(doc, WATCHING), |_, list| list);
    }

    fn recolour(doc: &mut CadDocument, handle: u64) {
        doc.get_entity_mut(Handle::new(handle)).unwrap().common_mut().color = Color::from_index(3);
    }

    #[test]
    fn a_block_records_references_that_name_nothing_are_written_back() {
        check_unchanged(List::Block, &FORMATS[2..]);
    }

    /// Each member of a block record's list has a byte that counts it. The
    /// list has no null member here, so that every byte has its member.
    #[test]
    fn a_block_records_count_bytes_stay_with_their_members() {
        let mut found = Found::default();
        for version in &FORMATS[2..] {
            let mut doc = sound_document(*version);
            let part = doc.block_records.get_mut("Part").unwrap();
            part.insert_handles.remove(2);
            part.insert_count_bytes = (11..18).collect();
            let mut source = write(&doc);
            rename(&mut source, PART, &[BECOMES[0], BECOMES[2], BECOMES[3], BECOMES[4]]);
            let pairs = |file: &[u8]| -> Vec<(u64, u8)> {
                let (members, counts) = block_header(&RawDrawing::read(file), PART);
                assert_eq!(members.len(), counts.len());
                members.into_iter().zip(counts).collect()
            };
            let expected = pairs(&source);
            assert_eq!(expected.iter().map(|pair| pair.0).collect::<Vec<_>>(), without_nulls(&form(REFERENCES)));
            assert!(expected.iter().map(|pair| pair.1).eq(11..18), "{expected:X?}");
            for (save, written) in saves_of(&source) {
                found.compare(&format!("{version:?} {save}"), &expected, &pairs(&written));
            }
        }
        found.assert_none();
    }

    /// The byte of a null member goes with it, and no other is moved.
    #[test]
    fn a_null_members_count_byte_goes_with_it() {
        let mut found = Found::default();
        for version in &FORMATS[2..] {
            let mut doc = sound_document(*version);
            doc.block_records.get_mut("Part").unwrap().insert_count_bytes = (11..19).collect();
            let mut source = write(&doc);
            rename(&mut source, PART, &BECOMES);
            let raw = RawDrawing::read(&source);
            let (members, counts) = block_header(&raw, PART);
            assert_eq!((members, counts), (form(REFERENCES), (11..19).collect()), "{version:?}: the source's list");
            for (save, written) in saves_of(&source) {
                let written = counted(&RawDrawing::read(&written), PART);
                found.compare(&format!("{version:?} {save}"), &counted(&raw, PART), &written);
            }
        }
        found.assert_none();
    }

    /// The document holds this object's reactors in the object alone, and not
    /// beside it as well.
    #[test]
    fn an_image_definitions_reactors_that_name_nothing_are_written_back() {
        const DEFINITION: u64 = 0x68660;
        let mut found = Found::default();
        for version in &FORMATS[2..] {
            let mut doc = sound_document(*version);
            let mut definition = ImageDefinition::with_dimensions("picture.png", 64, 32);
            (definition.handle, definition.owner) = (Handle::new(DEFINITION), doc.header.named_objects_dict_handle);
            definition.reactors = form_before(LIVE);
            put_object(&mut doc, "OWN_DEFINITION", ObjectType::ImageDefinition(definition));
            let mut source = write(&doc);
            rename(&mut source, DEFINITION, &BECOMES);
            let list = |file: &[u8]| reactors(&RawDrawing::read(file), DEFINITION);
            assert_eq!(list(&source), form(LIVE), "{version:?}: the source's list");
            for (save, written) in saves_of(&source) {
                found.compare(&format!("{version:?} {save}"), &without_nulls(&form(LIVE)), &without_nulls(&list(&written)));
            }
        }
        found.assert_none();
    }

    const BREAKS: u64 = 0x68550;
    const WITH_BREAKS: [DxfVersion; 2] = [AC1018, AC1032];

    /// A drawing with the breaks of a dimension, whose reactors have the form
    /// of the others.
    fn made_with_breaks(version: DxfVersion) -> Vec<u8> {
        let mut doc = sound_document(version);
        let mut breaks = DataObject::new(DataObjectData::BreakData(BreakData {
            version: 1,
            dimension_reference: Handle::new(LIVE[0]),
            ..BreakData::default()
        }));
        (breaks.handle, breaks.owner) = (Handle::new(BREAKS), doc.header.named_objects_dict_handle);
        breaks.reactors = form_before(LIVE);
        put_object(&mut doc, "OWN_BREAKS", ObjectType::DataObject(breaks));
        let mut source = write(&doc);
        rename(&mut source, BREAKS, &BECOMES);
        assert_eq!(reactors(&RawDrawing::read(&source), BREAKS), form(LIVE), "{version:?}: the source's list");
        source
    }

    /// This object writes its references by a way of its own.
    #[test]
    fn a_dimension_breaks_reactors_that_name_nothing_are_written_back() {
        let mut found = Found::default();
        for version in WITH_BREAKS {
            let source = made_with_breaks(version);
            let list = |file: &[u8]| reactors(&RawDrawing::read(file), BREAKS);
            let expected = without_nulls(&list(&source));
            for (save, written) in saves_of(&source) {
                found.compare(&format!("{version:?} {save}"), &expected, &without_nulls(&list(&written)));
            }
        }
        found.assert_none();
    }

    #[test]
    fn a_dictionarys_empty_slots_are_written_back_in_the_oldest_formats() {
        let mut found = Found::default();
        for version in OLDEST {
            for (save, written) in saves_of(&made(*version)) {
                found.compare(&format!("{version:?} {save}"), &names(), &entries(&RawDrawing::read(&written), NAMES));
            }
        }
        found.assert_none();
    }

    /// The dictionaries of a drawing that have empty slots, with their entries.
    fn dictionaries_with_empty_slots(file: &[u8]) -> BTreeMap<u64, Vec<(String, u64)>> {
        let raw = RawDrawing::read(file);
        raw.inventory().into_iter().filter(|(_, kind)| kind == "DICTIONARY")
            .map(|(handle, _)| (handle, entries(&raw, handle)))
            .filter(|(_, entries)| entries.iter().any(|(_, handle)| *handle == 0)).collect()
    }

    #[test]
    fn the_empty_slots_of_two_drawings_of_the_oldest_formats_are_written_back() {
        let mut found = Found::default();
        for (name, source) in [
            ("oda_r13.dwg", &include_bytes!("fixtures/proxy_r13_r14/oda_r13.dwg")[..]),
            ("oda_r14.dwg", include_bytes!("fixtures/proxy_r13_r14/oda_r14.dwg")),
        ] {
            let expected = dictionaries_with_empty_slots(source);
            let empty = expected.values().flatten().filter(|(_, handle)| *handle == 0).count();
            assert_eq!(empty, 2, "{name}: empty slots in the source");
            let written = RawDrawing::read(&rewrite_stored(source));
            for (handle, slots) in expected {
                found.compare(&format!("{name} {handle:X}"), &slots, &entries(&written, handle));
            }
        }
        found.assert_none();
    }

    // ── What names nothing beside what a caller changed ─────────────────────

    const CHANGEABLE: [List; 3] = [List::Record, List::Circle, List::Block];

    /// A new reference to the block is behind the others, and so is a reactor
    /// that a caller puts there.
    #[test]
    fn a_member_added_stands_behind_those_that_name_nothing() {
        const NEW: u64 = 0x68110;
        check(&CHANGEABLE, &FORMATS, |list, doc| {
            if list == List::Block {
                doc.add_entity(reference(NEW)).unwrap();
            } else {
                doc.add_entity(circle(NEW)).unwrap();
                list.of(doc).push(Handle::new(NEW));
            }
        }, |_, mut list| { list.push(NEW); list });
    }

    /// What goes stands before members that name nothing, which are found all
    /// the same.
    #[test]
    fn those_that_name_nothing_stay_where_an_object_is_erased() {
        check(&LISTS, &FORMATS, |list, doc| {
            // Else the circle is written from its stored bytes.
            recolour(doc, WATCHING);
            doc.remove_entity(Handle::new(list.live()[0])).unwrap();
        }, |of, mut list| { list.retain(|member| *member != of.live()[0]); list });
    }

    #[test]
    fn those_that_name_nothing_stay_where_a_caller_takes_a_member_out() {
        check(&CHANGEABLE, &FORMATS, |list, doc| {
            list.of(doc).retain(|member| member.value() != list.live()[0]);
        }, |of, mut list| { list.retain(|member| *member != of.live()[0]); list });
    }

    /// One that names nothing goes too where a caller takes it out.
    #[test]
    fn a_member_that_names_nothing_goes_alone_where_a_caller_takes_it_out() {
        check(&CHANGEABLE, &FORMATS, |list, doc| {
            list.of(doc).retain(|member| member.value() != NOTHING[0]);
        }, |_, mut list| { list.retain(|member| *member != NOTHING[0]); list });
    }

    #[test]
    fn those_that_name_nothing_stand_in_a_callers_order() {
        check(&CHANGEABLE, &FORMATS, |list, doc| list.of(doc).reverse(), |_, mut list| { list.reverse(); list });
    }

    #[test]
    fn a_clone_of_the_document_writes_what_names_nothing() {
        let mut found = Found::default();
        for version in FORMATS {
            let source = made(version);
            let first = read(&source);
            let mut second = first.clone();
            recolour(&mut second, WATCHING);
            second.remove_entity(Handle::new(LIVE[0])).unwrap();
            second.remove_entity(Handle::new(REFERENCES[0])).unwrap();
            for (which, doc, erased) in [("the clone", &second, true), ("the first", &first, false)] {
                let written = write(doc);
                for list in lists_of(version) {
                    let mut expected = without_nulls(&list.stored_in(&source));
                    expected.retain(|member| !erased || *member != list.live()[0]);
                    let written = without_nulls(&list.stored_in(&written));
                    found.compare(&format!("{version:?} {list:?} of {which}"), &expected, &written);
                }
            }
        }
        found.assert_none();
    }

    /// A block record has two such lists. A handle that named nothing in one
    /// of them has no place in the other, where a caller puts it.
    #[test]
    fn a_handle_that_names_nothing_is_written_in_the_list_that_held_it_alone() {
        let mut found = Found::default();
        for version in &FORMATS[2..] {
            let source = made(*version);
            let (references, _) = block_header(&RawDrawing::read(&source), PART);
            for into_reactors in [true, false] {
                let mut doc = read(&source);
                if into_reactors {
                    doc.add_object_reactor(Handle::new(PART), Handle::new(NOTHING[0]));
                } else {
                    List::Block.of(&mut doc).push(Handle::new(NOTHING_ALONE));
                }
                let written = RawDrawing::read(&write(&doc));
                let what = format!("{version:?}, into the reactors {into_reactors}");
                let expected = without_nulls(&references);
                found.compare(&format!("{what}: the references"), &expected, &without_nulls(&block_header(&written, PART).0));
                found.compare(&format!("{what}: the reactors"), &[LIVE[0], NOTHING_ALONE], &reactors(&written, PART));
            }
        }
        found.assert_none();
    }

    /// The document has the reactors as they were read beside the record too.
    #[test]
    fn a_list_that_a_caller_emptied_stays_empty() {
        let mut back = Vec::new();
        for version in FORMATS {
            let mut doc = read(&made(version));
            let list = List::Record.of(&mut doc);
            assert!(list.contains(&Handle::new(LIVE[0])) && list.contains(&Handle::new(NOTHING[0])));
            list.clear();
            let written = List::Record.stored_in(&write(&doc));
            if !written.is_empty() {
                let live: Vec<_> = written.iter().filter(|member| LIVE.contains(member)).collect();
                back.push(format!("{version:?}: {written:X?}, of which {live:X?} name something"));
            }
        }
        assert!(back.is_empty(), "reactors that a caller took away came back:\n{}", back.join("\n"));
    }

    /// The same of the reactors of another kind of object, which `list` finds
    /// with the object's handle.
    fn check_emptied(
        versions: &[DxfVersion],
        made: impl Fn(DxfVersion) -> Vec<u8>,
        list: impl Fn(&mut CadDocument) -> (Handle, &mut Vec<Handle>),
    ) {
        let mut back = Vec::new();
        for &version in versions {
            let mut doc = read(&made(version));
            let (handle, reactors_read) = list(&mut doc);
            assert_eq!(*reactors_read, handles(&form(LIVE)), "{version:?}: the document's list");
            reactors_read.clear();
            let written = reactors(&RawDrawing::read(&write(&doc)), handle.value());
            if !written.is_empty() { back.push(format!("{version:?}: {written:X?}")); }
        }
        assert!(back.is_empty(), "reactors that a caller took away came back:\n{}", back.join("\n"));
    }

    fn model_layout(doc: &mut CadDocument) -> (Handle, &mut Vec<Handle>) {
        doc.objects.values_mut().find_map(|object| match object {
            ObjectType::Layout(layout) if layout.name == "Model" => Some((layout.handle, &mut layout.reactors)),
            _ => None,
        }).unwrap()
    }

    #[test]
    fn a_layouts_reactors_that_a_caller_emptied_stay_empty() {
        check_emptied(&FORMATS[2..], |version| {
            let mut doc = sound_document(version);
            let (handle, list) = model_layout(&mut doc);
            *list = form_before(LIVE);
            let mut source = write(&doc);
            rename(&mut source, handle.value(), &BECOMES);
            assert_eq!(reactors(&RawDrawing::read(&source), handle.value()), form(LIVE), "{version:?}: the source's list");
            source
        }, model_layout);
    }

    #[test]
    fn a_dimension_breaks_reactors_that_a_caller_emptied_stay_empty() {
        check_emptied(&WITH_BREAKS, made_with_breaks, |doc| {
            let Some(ObjectType::DataObject(breaks)) = doc.objects.get_mut(&Handle::new(BREAKS)) else { panic!("breaks") };
            (breaks.handle, &mut breaks.reactors)
        });
    }

    // ── The reactors of the records that an entity owns ─────────────────────

    const TAGGED: u64 = 0x6a110;
    const TAG: u64 = 0x6a220;
    const TAGGED_END: u64 = 0x6a330;
    const SPACE_PATH: u64 = 0x6a440;
    const SPACE_VERTICES: [u64; 2] = [0x6a550, 0x6a660];
    const SPACE_END: u64 = 0x6a770;
    /// The records of a block reference, a 2D and a 3D polyline that have
    /// reactors: an attribute, a vertex of each and the three end markers.
    const OWNED: [u64; 6] = [TAG, TAGGED_END, PATH_VERTICES[0], PATH_END, SPACE_VERTICES[0], SPACE_END];

    fn owned_reactors(raw: &RawDrawing, handle: u64) -> Vec<u64> {
        let (code, mut frame) = raw.record(handle);
        raw.objects.read_common_entity_data(&mut frame, code).reactors
    }

    /// A drawing in which each of these records has two reactors, the first of
    /// which names nothing.
    fn made_with_owned_reactors(version: DxfVersion) -> Vec<u8> {
        let two = || handles(&[STANDS_IN[0], LIVE[0]]);
        let data = || Some(Box::new(SubentityData { reactors: two(), ..SubentityData::default() }));
        let mut doc = sound_document(version);
        let Some(EntityType::Polyline2D(path)) = doc.get_entity_mut(Handle::new(PATH)) else { panic!("polyline") };
        path.vertices[0].subentity = data();
        path.seqend_data = data();
        let mut space = Polyline3D::new();
        space.common.handle = Handle::new(SPACE_PATH);
        space.vertices = SPACE_VERTICES.map(|handle| {
            let mut vertex = Vertex3DPolyline::new(Vector3::new((handle & 0xffff) as f64, 4.0, 0.0));
            vertex.handle = Handle::new(handle);
            vertex
        }).into();
        space.vertices[0].subentity = data();
        (space.seqend_handle, space.seqend_data) = (Some(Handle::new(SPACE_END)), data());
        doc.add_entity(EntityType::Polyline3D(space)).unwrap();
        let mut tagged = Insert::new("Elsewhere", Vector3::ZERO);
        tagged.common.handle = Handle::new(TAGGED);
        let mut attribute = AttributeEntity::simple("TAG", "text");
        (attribute.common.handle, attribute.common.reactors) = (Handle::new(TAG), two());
        tagged.attributes.push(attribute);
        (tagged.seqend_handle, tagged.seqend_data) = (Some(Handle::new(TAGGED_END)), data());
        doc.add_entity(EntityType::Insert(tagged)).unwrap();
        let mut file = write(&doc);
        for record in OWNED {
            rename(&mut file, record, &[(STANDS_IN[0], NOTHING[0])]);
            let members = owned_reactors(&RawDrawing::read(&file), record);
            assert_eq!(members, [NOTHING[0], LIVE[0]], "{version:?}: the source's {record:X}");
        }
        file
    }

    #[test]
    fn the_reactors_of_attributes_vertices_and_end_markers_that_name_nothing_are_written_back() {
        let mut found = Found::default();
        for version in FORMATS {
            let source = made_with_owned_reactors(version);
            for (save, written) in saves_of(&source) {
                let written = RawDrawing::read(&written);
                for record in OWNED {
                    let (code, _) = written.record(record);
                    found.compare(
                        &format!("{version:?} {save}, {record:X} {:?}", fixed_type_name(code)),
                        &[NOTHING[0], LIVE[0]], &owned_reactors(&written, record),
                    );
                }
            }
        }
        found.assert_none();
    }

    // ── A block's reference that its list does not hold ─────────────────────

    /// A member of a block record's list with the byte that counts it.
    type Counted = (u64, u8);

    /// A block record's list, without null members.
    fn counted(raw: &RawDrawing, block: u64) -> Vec<Counted> {
        let (members, counts) = block_header(raw, block);
        assert_eq!(members.len(), counts.len(), "{block:X}: members and the bytes that count them");
        members.into_iter().zip(counts).filter(|(member, _)| *member != 0).collect()
    }

    /// The made drawing with a block whose list lacks the second of its three
    /// references. Every member names something, so that nothing else is lost.
    fn made_with_one_unlisted(version: DxfVersion) -> Vec<u8> {
        let mut doc = sound_document(version);
        let part = doc.block_records.get_mut("Part").unwrap();
        part.insert_handles = handles(&[REFERENCES[2], REFERENCES[0]]);
        part.insert_count_bytes = vec![21, 22];
        let mut file = write(&doc);
        assert_eq!(List::Block.stored_in(&file), [REFERENCES[2], REFERENCES[0], REFERENCES[1]], "{version:?}");
        // A null member is none, and is not written.
        rename(&mut file, PART, &[(REFERENCES[1], 0)]);
        let raw = RawDrawing::read(&file);
        assert_eq!(counted(&raw, PART), [(REFERENCES[2], 21), (REFERENCES[0], 22)], "{version:?}: the source's list");
        assert_eq!(unlisted(&raw), [(PART, REFERENCES[1])], "{version:?}: the source's reference");
        file
    }

    /// The block references of a drawing that are not in the list of the
    /// block they stand for, each behind that block.
    fn unlisted(raw: &RawDrawing) -> Vec<(u64, u64)> {
        raw.inventory().into_iter().filter(|(_, kind)| kind == "INSERT").filter_map(|(handle, _)| {
            let block = block_named_by(raw, handle).unwrap();
            (!block_header(raw, block).0.contains(&handle)).then_some((block, handle))
        }).collect()
    }

    /// The block that a block reference stands for or that draws a table, whose
    /// record begins as a reference's does; none where the file has no such
    /// record.
    fn block_named_by(raw: &RawDrawing, handle: u64) -> Option<u64> {
        raw.pairs.iter().any(|(stated, _)| *stated == handle).then(|| {
            let (code, mut frame) = raw.record(handle);
            raw.objects.read_common_entity_data(&mut frame, code);
            read_insert(&mut frame, raw.dwg_version()).block_handle
        })
    }

    /// The references of the made drawing are in the written one, whatever the
    /// list says, and stand for the same block.
    fn assert_references_stay(what: &str, written: &RawDrawing) {
        for handle in REFERENCES {
            assert_eq!(block_named_by(written, handle), Some(PART), "{what}: the block that {handle:X} stands for");
        }
    }

    /// Changes the made drawing in each format that has these lists, and
    /// holds the block's list against what `expected` makes of the source's.
    fn check_unlisted(change: impl Fn(&mut CadDocument), expected: impl Fn(Vec<Counted>) -> Vec<Counted>) {
        let mut found = Found::default();
        for version in &FORMATS[2..] {
            let source = made_with_one_unlisted(*version);
            let mut doc = read(&source);
            change(&mut doc);
            let expected = expected(counted(&RawDrawing::read(&source), PART));
            let written = RawDrawing::read(&write(&doc));
            assert_references_stay(&format!("{version:?}"), &written);
            found.compare(&format!("{version:?}"), &expected, &counted(&written, PART));
        }
        found.assert_none();
    }

    #[test]
    fn a_reference_that_its_blocks_list_did_not_hold_is_not_added() {
        let mut found = Found::default();
        for version in &FORMATS[2..] {
            let source = made_with_one_unlisted(*version);
            let expected = counted(&RawDrawing::read(&source), PART);
            for (save, written) in saves_of(&source) {
                let written = RawDrawing::read(&written);
                assert_references_stay(&format!("{version:?} {save}"), &written);
                found.compare(&format!("{version:?} {save}"), &expected, &counted(&written, PART));
            }
        }
        found.assert_none();
    }

    /// It stays one that the list did not hold when a caller changes something
    /// else of it.
    #[test]
    fn a_changed_reference_that_its_blocks_list_did_not_hold_is_not_added() {
        check_unlisted(|doc| recolour(doc, REFERENCES[1]), |list| list);
    }

    const NEW_REFERENCE: u64 = 0x68110;

    fn with_new_reference(doc: &mut CadDocument) { doc.add_entity(reference(NEW_REFERENCE)).unwrap(); }

    #[test]
    fn a_new_reference_brings_none_that_its_blocks_list_did_not_hold() {
        check_unlisted(with_new_reference, |mut list| { list.push((NEW_REFERENCE, 1)); list });
    }

    #[test]
    fn a_reference_pointed_at_a_block_brings_none_that_the_blocks_list_did_not_hold() {
        check_unlisted(|doc| point_at(doc, TO_ELSEWHERE, "Part"), |mut list| { list.push((TO_ELSEWHERE, 1)); list });
    }

    /// The reference is still in the drawing.
    #[test]
    fn a_reference_that_a_caller_takes_off_its_blocks_list_stays_off() {
        check_unlisted(|doc| {
            doc.block_records.get_mut("Part").unwrap().insert_handles.retain(|member| member.value() != REFERENCES[0]);
            assert!(doc.get_entity(Handle::new(REFERENCES[0])).is_some());
        }, |mut list| { list.retain(|(member, _)| *member != REFERENCES[0]); list });
    }

    /// A table is drawn by a block of its own, whose list names it as it names
    /// a block reference.
    #[test]
    fn a_table_that_its_blocks_list_did_not_hold_is_not_added() {
        const TABLE: u64 = 0x6b110;
        const TABLE_BLOCK: u64 = 0x6b220;
        let mut found = Found::default();
        for version in &FORMATS[2..] {
            let mut doc = sound_document(*version);
            let mut block = BlockRecord::new("*T1");
            block.handle = Handle::new(TABLE_BLOCK);
            (block.block_entity_handle, block.block_end_handle) =
                (Handle::new(TABLE_BLOCK + 1), Handle::new(TABLE_BLOCK + 2));
            block.flags.anonymous = true;
            doc.block_records.add(block).unwrap();
            let mut table = Table::new(Vector3::ZERO, 1, 1);
            table.common.handle = Handle::new(TABLE);
            table.block_record_handle = Some(Handle::new(TABLE_BLOCK));
            table.block_name = "*T1".into();
            doc.add_entity(EntityType::Table(Box::new(table))).unwrap();
            let mut source = write(&doc);
            assert_eq!(block_header(&RawDrawing::read(&source), TABLE_BLOCK).0, [TABLE], "{version:?}");
            // A null member is none, and is not written.
            rename(&mut source, TABLE_BLOCK, &[(TABLE, 0)]);
            let raw = RawDrawing::read(&source);
            assert_eq!(counted(&raw, TABLE_BLOCK), [], "{version:?}: the source's list");
            assert_eq!(block_named_by(&raw, TABLE), Some(TABLE_BLOCK), "{version:?}: the source's table");
            for (save, written) in saves_of(&source) {
                let written = RawDrawing::read(&written);
                assert_eq!(block_named_by(&written, TABLE), Some(TABLE_BLOCK), "{version:?} {save}: the written table");
                found.compare(&format!("{version:?} {save}"), &[], &counted(&written, TABLE_BLOCK));
            }
        }
        found.assert_none();
    }

    /// Take an entity out and put it back, as a program does that undoes an
    /// erasure.
    fn undo_an_erasure(doc: &mut CadDocument, handle: u64) {
        let entity = doc.remove_entity_arc(Handle::new(handle)).unwrap();
        assert!(doc.get_entity(Handle::new(handle)).is_none());
        assert_eq!(doc.restore_entity_arc(entity), Some(Handle::new(handle)));
    }

    #[test]
    fn an_undone_erasure_keeps_an_entitys_reactors_that_name_nothing() {
        check(&[List::Circle], &FORMATS, |_, doc| {
            // Else the circle is written from its stored bytes.
            recolour(doc, WATCHING);
            undo_an_erasure(doc, WATCHING);
        }, |_, list| list);
    }

    /// A program undoes a change so: it puts an image of the entity in its place.
    #[test]
    fn an_entity_replaced_by_an_image_of_itself_keeps_reactors_that_name_nothing() {
        check(&[List::Circle], &FORMATS, |_, doc| {
            let handle = Handle::new(WATCHING);
            let mut image = doc.get_entity(handle).unwrap().clone();
            image.common_mut().color = Color::from_index(3);
            assert!(doc.replace_entity_arc(handle, Arc::new(image)).is_some());
        }, |_, list| list);
    }

    #[test]
    fn an_undone_erasure_adds_no_reference_that_its_blocks_list_did_not_hold() {
        check_unlisted(|doc| undo_an_erasure(doc, REFERENCES[1]), |list| list);
    }

    /// Every drawing of the repository that is read as stored, in the formats
    /// that have these lists. Four of them have references that the lists of
    /// their blocks do not hold.
    #[test]
    fn the_block_records_lists_of_the_repositorys_drawings_are_written_as_read() {
        fn collect(folder: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() { collect(&path, out) }
                else if path.extension().is_some_and(|kind| kind.eq_ignore_ascii_case("dwg")) { out.push(path) }
            }
        }
        let mut paths = Vec::new();
        collect("tests".as_ref(), &mut paths);
        paths.sort();
        let (mut found, mut lacking, mut lists) = (Found::default(), Vec::new(), 0);
        for path in paths {
            let (name, source) = (path.display(), std::fs::read(&path).unwrap());
            // A name of an old format may be one that the library gives no
            // version; and one drawing is refused by a read as stored.
            let version = std::str::from_utf8(&source[..6]).ok().and_then(DxfVersion::parse);
            if version.is_none_or(|version| version < AC1015) || path.ends_with("r2004_short_header_trailer.dwg") { continue; }
            let (before, after) = (RawDrawing::read(&source), RawDrawing::read(&rewrite_stored(&source)));
            lacking.extend(unlisted(&before));
            for (block, _) in before.inventory().into_iter().filter(|(_, kind)| kind == "BLOCK_RECORD") {
                lists += 1;
                found.compare(&format!("{name} {block:X}"), &counted(&before, block), &counted(&after, block));
            }
        }
        println!("{lists} lists of block records, {} references that they lack", lacking.len());
        assert_eq!(lacking.len(), 27, "references that the sources' lists lack");
        found.assert_none();
    }

    #[test]
    fn control_a_reference_that_a_caller_adds_stands_behind_the_list() {
        for version in &FORMATS[2..] {
            for source in [made(*version), made_with_one_unlisted(*version)] {
                let mut doc = read(&source);
                with_new_reference(&mut doc);
                point_at(&mut doc, TO_ELSEWHERE, "Part");
                let read_list = live_alone(&List::Block.stored_in(&source));
                let written = live_alone(&List::Block.stored_in(&write(&doc)));
                assert!(written.starts_with(&read_list), "{version:?}: {read_list:X?} -> {written:X?}");
                // Behind it today the one that the list lacked stands too.
                let mut added = written[read_list.len()..].to_vec();
                added.retain(|member| *member != REFERENCES[1]);
                added.sort_unstable();
                assert_eq!(added, [TO_ELSEWHERE, NEW_REFERENCE], "{version:?}: {read_list:X?} -> {written:X?}");
            }
        }
    }

    #[test]
    fn control_an_erased_reference_goes_from_a_list_that_lacks_another() {
        for version in &FORMATS[2..] {
            for erased in [REFERENCES[0], REFERENCES[1]] {
                let mut doc = read(&made_with_one_unlisted(*version));
                doc.remove_entity(Handle::new(erased)).unwrap();
                let written = List::Block.stored_in(&write(&doc));
                assert!(!written.contains(&erased), "{version:?}, {erased:X} erased: {written:X?}");
                assert_eq!(written[0], REFERENCES[2], "{version:?}, {erased:X} erased: {written:X?}");
            }
        }
    }

    /// In another format the list gets every reference there is.
    #[test]
    fn control_a_save_in_another_format_adds_a_reference_that_the_list_did_not_hold() {
        for (at, version) in FORMATS[2..].iter().enumerate() {
            let other = FORMATS[2..][(at + 1) % 6];
            let mut doc = read(&made_with_one_unlisted(*version));
            doc.version = other;
            let written = write(&doc);
            assert_eq!(version_of(&written), other);
            let members = without_nulls(&List::Block.stored_in(&written));
            assert_eq!(members, [REFERENCES[2], REFERENCES[0], REFERENCES[1]], "{version:?} as {other:?}");
        }
    }

    /// The first block's list did not hold this reference. Pointed at another
    /// block it is that block's new one.
    #[test]
    fn control_a_reference_that_no_list_held_stands_in_that_of_the_block_it_is_pointed_at() {
        for version in &FORMATS[2..] {
            let source = made_with_one_unlisted(*version);
            let of = |file: &[u8], block| counted(&RawDrawing::read(file), block);
            assert_eq!(of(&source, ELSEWHERE), [(TO_ELSEWHERE, 1)], "{version:?}: the source's other list");
            let mut doc = read(&source);
            point_at(&mut doc, REFERENCES[1], "Elsewhere");
            let written = write(&doc);
            assert_eq!(of(&written, ELSEWHERE), [(TO_ELSEWHERE, 1), (REFERENCES[1], 1)], "{version:?}: the block's list");
            assert_eq!(of(&written, PART), of(&source, PART), "{version:?}: the first block's");
        }
    }

    /// The two ways in which an entity is taken out.
    const TAKES_OUT: [fn(&mut CadDocument, Handle); 2] = [
        |doc, handle| drop(doc.remove_entity(handle).unwrap()),
        |doc, handle| drop(doc.remove_entity_arc(handle).unwrap()),
    ];

    /// What the read knew of an entity goes with it: a new one under its
    /// handle is a caller's.
    #[test]
    fn control_a_new_entity_under_an_erased_ones_handle_loses_what_names_nothing() {
        for (version, take_out) in FORMATS.into_iter().flat_map(|version| TAKES_OUT.map(|out| (version, out))) {
            let mut doc = read(&made(version));
            take_out(&mut doc, Handle::new(WATCHING));
            let mut new = circle(WATCHING);
            new.common_mut().reactors = handles(&form(LIVE));
            doc.add_entity(new).unwrap();
            assert_eq!(List::Circle.stored_in(&write(&doc)), LIVE, "{version:?}: the new circle's reactors");
        }
    }

    #[test]
    fn control_a_new_reference_under_an_erased_ones_handle_stands_behind_the_list() {
        for (version, take_out) in FORMATS[2..].iter().flat_map(|version| TAKES_OUT.map(|out| (*version, out))) {
            let source = made_with_one_unlisted(version);
            let mut doc = read(&source);
            take_out(&mut doc, Handle::new(REFERENCES[1]));
            doc.add_entity(reference(REFERENCES[1])).unwrap();
            let mut expected = counted(&RawDrawing::read(&source), PART);
            expected.push((REFERENCES[1], 1));
            assert_eq!(counted(&RawDrawing::read(&write(&doc)), PART), expected, "{version:?}");
        }
    }

    /// The ordinary way of reading gives the list every reference there is.
    #[test]
    fn control_the_ordinary_way_adds_a_reference_that_the_list_did_not_hold() {
        for version in &FORMATS[2..] {
            let written = List::Block.stored_in(&rewrite_ordinary(&made_with_one_unlisted(*version)));
            assert_eq!(written, [REFERENCES[2], REFERENCES[0], REFERENCES[1]], "{version:?}");
        }
    }

    // ── A handle that an object has taken ───────────────────────────────────

    /// A caller puts a circle under a handle that named nothing at the read,
    /// one that the list held twice.
    fn check_taken(list: List, versions: &[DxfVersion]) {
        let (mut strangers, mut found) = (Vec::new(), Found::default());
        for &version in versions {
            let source = made(version);
            let mut doc = read(&source);
            doc.add_entity(circle(NOTHING[1])).unwrap();
            let written = write(&doc);
            let kind = RawDrawing::read(&written).inventory().remove(&NOTHING[1]);
            assert_eq!(kind.as_deref(), Some("CIRCLE"), "{version:?}: the new circle under {:X}", NOTHING[1]);
            let members = without_nulls(&list.stored_in(&written));
            if members.contains(&NOTHING[1]) {
                strangers.push(format!(
                    "{version:?}: {list:?}, the list of {:X}, names the new circle {:X}: {members:X?}",
                    list.record(), NOTHING[1]
                ));
            }
            let mut expected = without_nulls(&list.stored_in(&source));
            expected.retain(|member| *member != NOTHING[1]);
            found.compare(&format!("{version:?} {list:?}"), &expected, &members);
        }
        assert!(strangers.is_empty(), "lists name an object that they never named:\n{}", strangers.join("\n"));
        found.assert_none();
    }

    #[test]
    fn a_block_records_list_does_not_come_to_name_a_new_object() { check_taken(List::Block, &FORMATS[2..]); }

    #[test]
    fn a_dimension_styles_reactors_do_not_come_to_name_a_new_object() { check_taken(List::Style, &FORMATS); }

    #[test]
    fn an_entitys_reactors_do_not_come_to_name_a_new_object_before_ac1018() {
        check_taken(List::Circle, BEFORE_AC1018);
    }

    /// A new record of each of these kinds under the handle: the kind that the
    /// file then states, and how a caller makes it.
    type Taker = (&'static str, fn(&mut CadDocument, Handle));
    const TAKERS: [Taker; 6] = [
        ("XRECORD", |doc, handle| {
            let root = doc.header.named_objects_dict_handle;
            put_object(doc, "OWN_NEW", record(handle.value(), root, Vec::new()));
        }),
        ("LAYER", |doc, handle| {
            let mut layer = Layer::new("New");
            layer.handle = handle;
            doc.layers.add(layer).unwrap();
        }),
        ("BLOCK_RECORD", |doc, handle| {
            let mut block = BlockRecord::new("New");
            block.handle = handle;
            (block.block_entity_handle, block.block_end_handle) = (doc.allocate_handle(), doc.allocate_handle());
            doc.block_records.add(block).unwrap();
        }),
        ("ATTRIB", |doc, handle| {
            let mut insert = Insert::new("Elsewhere", Vector3::ZERO);
            let mut attribute = AttributeEntity::simple("TAG", "text");
            attribute.common.handle = handle;
            insert.attributes.push(attribute);
            doc.add_entity(EntityType::Insert(insert)).unwrap();
        }),
        ("VERTEX", |doc, handle| add_faces(doc, handle, Handle::NULL)),
        ("VERTEX", |doc, handle| add_faces(doc, Handle::NULL, handle)),
    ];

    /// Add a polyface mesh whose first corner and whose face have these handles.
    fn add_faces(doc: &mut CadDocument, corner: Handle, face: Handle) {
        let mut faces = PolyfaceMesh::new();
        for x in [1.0, 2.0, 3.0] { faces.add_vertex(PolyfaceVertex::new(Vector3::new(x, x * x, 0.0))); }
        faces.vertices[0].common.handle = corner;
        let mut triangle = PolyfaceFace::triangle(1, 2, 3);
        triangle.common.handle = face;
        faces.add_face(triangle);
        doc.add_entity(EntityType::PolyfaceMesh(faces)).unwrap();
    }

    #[test]
    fn no_list_comes_to_name_a_new_object_of_another_kind() {
        let (mut strangers, mut found) = (Vec::new(), Found::default());
        for version in FORMATS {
            let source = made(version);
            for (at, (kind, take)) in TAKERS.into_iter().enumerate() {
                let mut doc = read(&source);
                take(&mut doc, Handle::new(NOTHING[1]));
                let written = write(&doc);
                let stated = RawDrawing::read(&written).inventory().remove(&NOTHING[1]);
                assert!(
                    stated.as_ref().is_some_and(|stated| stated.starts_with(kind)),
                    "{version:?}, taker {at}: {stated:?} under {:X} and no {kind}", NOTHING[1]
                );
                for list in lists_of(version) {
                    let members = without_nulls(&list.stored_in(&written));
                    if members.contains(&NOTHING[1]) {
                        strangers.push(format!("{version:?}: {list:?} names the new {kind} of taker {at}: {members:X?}"));
                    }
                    let mut expected = without_nulls(&list.stored_in(&source));
                    expected.retain(|member| *member != NOTHING[1]);
                    found.compare(&format!("{version:?} {list:?}, taker {at}, {kind}"), &expected, &members);
                }
            }
        }
        assert!(strangers.is_empty(), "lists name an object that they never named:\n{}", strangers.join("\n"));
        found.assert_none();
    }

    /// Everything that the watching circle's record says beside its reactors.
    fn says_beside_its_reactors(file: &[u8]) -> String {
        let raw = RawDrawing::read(file);
        let (code, mut frame) = raw.record(WATCHING);
        let mut common = raw.objects.read_common_entity_data(&mut frame, code);
        common.reactors.clear();
        format!("{common:?} {:?}", read_circle(&mut frame))
    }

    /// From AC1018 on such an entity is written from its stored bytes, which
    /// name the handle.
    #[test]
    fn an_entity_nobody_changed_does_not_come_to_name_a_new_object() {
        for version in FROM_AC1018 {
            let (source, mut doc) = (made(*version), read(&made(*version)));
            doc.add_entity(circle(NOTHING[1])).unwrap();
            assert_eq!(says_beside_its_reactors(&write(&doc)), says_beside_its_reactors(&source), "{version:?}");
        }
        check_taken(List::Circle, FROM_AC1018);
    }

    /// The made drawing of which these lists hold, in the places of the first
    /// two handles that name nothing, the next two that the document would
    /// give out; and the first of the two. No other list holds them.
    fn made_with_next(version: DxfVersion, lists: &[List]) -> (Vec<u8>, u64) {
        let mut file = write(&sound_document(version));
        let next = read(&file).next_handle();
        let inventory = RawDrawing::read(&file).inventory();
        assert!(!inventory.contains_key(&next) && !inventory.contains_key(&(next + 1)));
        for list in lists {
            rename(&mut file, list.record(), &[(STANDS_IN[0], next), (STANDS_IN[2], next + 1)]);
            let members = list.stored_in(&file);
            assert_eq!([members[0], members[3]], [next, next + 1], "{version:?}: the source's {list:?}");
        }
        (file, next)
    }

    /// Both of the document's counts stand at the handle.
    fn assert_is_next(doc: &CadDocument, next: u64, version: DxfVersion) {
        assert_eq!([doc.next_handle(), doc.header.handle_seed], [next; 2], "{version:?}: the document's two counts");
    }

    #[test]
    fn the_library_gives_no_new_object_a_handle_that_a_list_holds() {
        let (mut given, mut found) = (Vec::new(), Found::default());
        for (version, list) in each_list() {
            let (source, next) = made_with_next(version, &[list]);
            let mut doc = read(&source);
            assert_is_next(&doc, next, version);
            let mut asked = doc.clone();
            for _ in 0..2 {
                let handle = asked.allocate_handle().value();
                if [next, next + 1].contains(&handle) {
                    given.push(format!("{version:?}: {handle:X}, which {list:?} alone holds, is given when asked for"));
                }
            }
            let mut new = circle(0);
            new.common_mut().handle = Handle::NULL;
            let handle = doc.add_entity(new).unwrap().value();
            if [next, next + 1].contains(&handle) {
                given.push(format!("{version:?}: {handle:X}, which {list:?} alone holds, is given to a new circle"));
            }
            let written = write(&doc);
            assert_eq!(RawDrawing::read(&written).inventory().get(&handle).map(String::as_str), Some("CIRCLE"));
            found.compare(
                &format!("{version:?} {list:?}"),
                &without_nulls(&list.stored_in(&source)), &without_nulls(&list.stored_in(&written)),
            );
        }
        assert!(given.is_empty(), "handles given that lists hold:\n{}", given.join("\n"));
        found.assert_none();
    }

    /// The vertices of the polyline in a file.
    fn path_vertices(raw: &RawDrawing) -> Vec<u64> {
        raw.inventory().into_keys().filter(|handle| {
            let (code, mut frame) = raw.record(*handle);
            fixed_type_name(code).is_some_and(|name| name.starts_with("VERTEX"))
                && raw.objects.read_common_entity_data(&mut frame, code).owner_handle == PATH
        }).collect()
    }

    /// The writer gives a vertex without a handle one by itself, apart from
    /// the document's counts.
    #[test]
    fn a_vertex_without_a_handle_is_not_written_under_one_that_a_list_holds() {
        let (mut given, mut found) = (Vec::new(), Found::default());
        for (version, list) in each_list() {
            let (source, next) = made_with_next(version, &[list]);
            let mut doc = read(&source);
            assert_is_next(&doc, next, version);
            let Some(EntityType::Polyline2D(path)) = doc.get_entity_mut(Handle::new(PATH)) else { panic!("polyline") };
            assert_eq!(path.vertices.iter().map(|vertex| vertex.handle.value()).collect::<Vec<_>>(), PATH_VERTICES);
            path.vertices.push(Vertex2D::new(Vector3::new(5.0, 6.0, 0.0)));
            let written = write(&doc);
            let vertices = path_vertices(&RawDrawing::read(&written));
            assert_eq!(vertices.len(), 3, "{version:?}: {vertices:X?}");
            for handle in [next, next + 1].into_iter().filter(|handle| vertices.contains(handle)) {
                given.push(format!("{version:?}: {handle:X}, which {list:?} alone holds, is written as a new vertex's"));
            }
            found.compare(
                &format!("{version:?} {list:?}"),
                &without_nulls(&list.stored_in(&source)), &without_nulls(&list.stored_in(&written)),
            );
        }
        assert!(given.is_empty(), "handles given that lists hold:\n{}", given.join("\n"));
        found.assert_none();
    }

    // ── Controls: what a caller took away, and what he brings ───────────────

    /// The lists of the written file hold no member of `gone`, and those that
    /// name something stand in their order. What became of the members that
    /// named nothing is for the tests above.
    fn check_gone(lists: &[List], versions: &[DxfVersion], change: impl Fn(List, &mut CadDocument)) {
        for &version in versions {
            let source = made(version);
            for &list in lists.iter().filter(|list| list.is_in(version)) {
                let mut doc = read(&source);
                change(list, &mut doc);
                let written = live_alone(&list.stored_in(&write(&doc)));
                assert_eq!(written, list.live()[1..], "{version:?} {list:?}: the members that name something");
            }
        }
    }

    #[test]
    fn control_a_reference_that_is_erased_leaves_its_blocks_list() {
        check_gone(&[List::Block], &FORMATS, |_, doc| drop(doc.remove_entity(Handle::new(REFERENCES[0])).unwrap()));
    }

    #[test]
    fn control_an_object_that_is_erased_leaves_the_reactors_that_name_it() {
        let erase = |_, doc: &mut CadDocument| drop(doc.remove_entity(Handle::new(LIVE[0])).unwrap());
        check_gone(&[List::Style, List::Record], &FORMATS, erase);
        check_gone(&[List::Circle], BEFORE_AC1018, erase);
    }

    #[test]
    fn control_a_reactor_that_a_caller_takes_out_is_gone_with_its_object_still_there() {
        check_gone(&[List::Record, List::Circle], &FORMATS, |list, doc| {
            list.of(doc).retain(|member| member.value() != LIVE[0]);
            assert!(doc.get_entity(Handle::new(LIVE[0])).is_some());
        });
    }

    /// The document still has the list as it was read, beside the record.
    #[test]
    fn control_a_list_of_one_missing_member_that_a_caller_emptied_stays_empty() {
        for version in FORMATS {
            let mut doc = read(&made(version));
            assert_eq!(xrecord(&mut doc, LONE_RECORD).reactors, handles(&[NOTHING_ALONE]), "{version:?}");
            xrecord(&mut doc, LONE_RECORD).reactors.clear();
            assert_eq!(doc.object_reactors(Handle::new(LONE_RECORD)), handles(&[NOTHING_ALONE]), "{version:?}");
            let written = reactors(&RawDrawing::read(&write(&doc)), LONE_RECORD);
            assert_eq!(written, [0; 0], "{version:?}: reactors that a caller took away: {written:X?}");
        }
    }

    /// A handle that names nothing in one record's list is none that a caller
    /// may put into another record's, by hand or by a copy of the list.
    #[test]
    fn control_a_callers_own_list_is_written_without_what_names_nothing() {
        const STYLE_COPY: u64 = 0x68110;
        const CIRCLE_COPY: u64 = 0x68220;
        const RECORD_COPY: u64 = 0x68330;
        const BLOCK_COPY: u64 = 0x68440;
        for version in FORMATS {
            let mut doc = read(&made(version));
            let list = List::Record.of(&mut doc).clone();
            let references = doc.block_records.get("Part").unwrap().insert_handles.clone();
            let mut style = DimStyle::new("Copy");
            style.handle = Handle::new(STYLE_COPY);
            doc.dim_styles.add(style).unwrap();
            for member in &list { doc.add_object_reactor(Handle::new(STYLE_COPY), *member); }
            let mut copy = circle(CIRCLE_COPY);
            copy.common_mut().reactors.clone_from(&list);
            doc.add_entity(copy).unwrap();
            let root = doc.header.named_objects_dict_handle;
            put_object(&mut doc, "OWN_COPY", record(RECORD_COPY, root, list));
            let mut block = BlockRecord::new("Copy");
            block.handle = Handle::new(BLOCK_COPY);
            (block.block_entity_handle, block.block_end_handle) = (Handle::new(BLOCK_COPY + 1), Handle::new(BLOCK_COPY + 2));
            block.insert_handles = references;
            doc.block_records.add(block).unwrap();
            let written = RawDrawing::read(&write(&doc));
            for copy in [STYLE_COPY, CIRCLE_COPY, RECORD_COPY] {
                assert_eq!(reactors(&written, copy), LIVE, "{version:?}: the reactors of {copy:X}");
            }
            if version >= AC1015 {
                assert_eq!(block_header(&written, BLOCK_COPY).0, REFERENCES, "{version:?}: the references to the copy");
            }
        }
    }

    /// A handle that nothing named at the read is none that a caller may add,
    /// not even beside others that name nothing.
    #[test]
    fn control_a_handle_that_a_caller_brings_has_to_name_something() {
        for version in FORMATS {
            let source = made(version);
            for list in CHANGEABLE.into_iter().filter(|list| list.is_in(version)) {
                let mut doc = read(&source);
                list.of(&mut doc).insert(0, Handle::new(NEVER_SEEN));
                let written = list.stored_in(&write(&doc));
                assert!(!written.contains(&NEVER_SEEN), "{version:?} {list:?}: {written:X?}");
                assert_eq!(live_alone(&written), list.live(), "{version:?} {list:?}");
            }
        }
    }

    /// The repair gives an entity that has lost its handle another.
    #[test]
    fn control_an_entity_that_a_repair_gives_another_handle_loses_what_names_nothing() {
        for version in FORMATS {
            let mut doc = read(&made(version));
            doc.get_entity_mut(Handle::new(WATCHING)).unwrap().common_mut().handle = Handle::NULL;
            doc.repair();
            let new = doc.entities().find_map(|entity| match entity {
                EntityType::Circle(circle) if circle.radius.to_bits() == RADIUS.to_bits() => Some(circle.common.handle.value()),
                _ => None,
            }).unwrap();
            assert!(new != 0 && new != WATCHING, "{version:?}: {new:X}");
            assert_eq!(doc.get_entity(Handle::new(new)).unwrap().common().reactors.len(), form(LIVE).len());
            let written = reactors(&RawDrawing::read(&write(&doc)), new);
            assert_eq!(written, LIVE, "{version:?}: the reactors of {new:X}");
        }
    }

    /// Two records under one handle: an entity that is put back keeps it, and
    /// the object is given another.
    #[test]
    fn control_an_object_that_passes_its_handle_on_loses_what_names_nothing() {
        for version in FORMATS {
            let mut doc = read(&made(version));
            let mut other = circle(RECORD);
            other.common_mut().owner_handle = doc.header.model_space_block_handle;
            doc.block_records.get_mut("*Model_Space").unwrap().entity_handles.push(Handle::new(RECORD));
            doc.restore_entity_arc(Arc::new(other)).unwrap();
            doc.resolve_references();
            let root = doc.header.named_objects_dict_handle;
            let new = dictionary(&mut doc, root).get("OWN_RECORD").unwrap().value();
            assert!(new != 0 && new != RECORD, "{version:?}: {new:X}");
            assert_eq!(xrecord(&mut doc, new).reactors.len(), form(LIVE).len());
            let written = RawDrawing::read(&write(&doc));
            assert_eq!(reactors(&written, new), LIVE, "{version:?}: the reactors of {new:X}");
            assert_eq!(reactors(&written, RECORD), [0; 0], "{version:?}: the circle's");
        }
    }

    // ── Controls: null members, other formats and other ways of reading ─────

    /// Null members are not written, and the others keep their order.
    #[test]
    fn control_a_null_member_goes_as_ever() {
        for version in FORMATS {
            let source = made(version);
            let mut doc = read(&source);
            recolour(&mut doc, WATCHING);
            let written = write(&doc);
            for list in lists_of(version) {
                assert!(list.stored_in(&source).contains(&0));
                let members = list.stored_in(&written);
                assert!(!members.contains(&0), "{version:?} {list:?}: a null member is written: {members:X?}");
                assert_eq!(live_alone(&members), list.live(), "{version:?} {list:?}");
            }
        }
    }

    #[test]
    fn control_the_two_null_reactors_of_a_drawing_go_as_ever() {
        let source = include_bytes!("fixtures/dynamic-blocks/constraints.dwg");
        let written = RawDrawing::read(&rewrite_stored(source));
        let raw = RawDrawing::read(source);
        let mut nulls = 0;
        for (handle, kind) in raw.inventory() {
            if !kind.starts_with("PDFDEFINITION") { continue; }
            let list = reactors(&raw, handle);
            nulls += list.iter().filter(|member| **member == 0).count();
            assert_eq!(reactors(&written, handle), without_nulls(&list), "the reactors of {handle:X}");
        }
        assert_eq!(nulls, 2, "null reactors in the source");
    }

    /// Lists that hold only what names something.
    fn assert_live_alone(what: &str, file: &[u8]) {
        for list in lists_of(version_of(file)) {
            let mut members = list.stored_in(file);
            // A format without this list has the references in an order of
            // their own.
            if list == List::Block { members.sort_unstable(); }
            assert_eq!(members, list.live(), "{what} {list:?}");
        }
    }

    fn assert_no_empty_slot(what: &str, file: &[u8]) {
        let slots = entries(&RawDrawing::read(file), NAMES);
        assert!(slots.iter().map(|slot| slot.1).eq(NAMED), "{what}: {slots:X?}");
    }

    #[test]
    fn control_a_save_in_another_format_drops_what_names_nothing() {
        for (at, version) in FORMATS.into_iter().enumerate() {
            let source = made(version);
            for other in [FORMATS[(at + 1) % 8], FORMATS[(at + 7) % 8]] {
                let mut doc = read(&source);
                doc.version = other;
                // Without its stored bytes in any case.
                recolour(&mut doc, WATCHING);
                let (what, written) = (format!("{version:?} as {other:?}"), write(&doc));
                assert_eq!(version_of(&written), other);
                assert_live_alone(&what, &written);
                assert_no_empty_slot(&what, &written);
            }
        }
    }

    /// The ordinary way of reading keeps a dictionary's empty slots from
    /// AC1015 on, and nothing else of what names nothing.
    #[test]
    fn control_a_drawing_read_in_the_ordinary_way_is_written_as_ever() {
        for version in FORMATS {
            let source = made(version);
            let mut doc = read_ordinary(&source);
            recolour(&mut doc, WATCHING);
            let (what, written) = (format!("{version:?}"), write(&doc));
            assert_live_alone(&what, &written);
            if OLDEST.contains(&version) {
                assert_no_empty_slot(&what, &written);
            } else {
                assert_eq!(entries(&RawDrawing::read(&written), NAMES), names(), "{version:?}");
            }
        }
    }

    #[test]
    fn control_a_dictionarys_empty_slots_are_kept_from_ac1015_on() {
        for version in &FORMATS[2..] {
            let written = RawDrawing::read(&rewrite_stored(&made(*version)));
            assert_eq!(entries(&written, NAMES), names(), "{version:?}");
        }
    }

    /// The members of each list of reactors and of references to a block that
    /// a DXF has, by the record that holds it.
    fn dxf_lists(doc: &CadDocument) -> BTreeMap<String, Vec<String>> {
        let text = String::from_utf8(DxfWriter::new(doc).write_to_vec().unwrap()).unwrap();
        let (mut lists, mut record, mut open) = (BTreeMap::<_, Vec<_>>::new(), "", None);
        let mut lines = text.lines().map(str::trim);
        while let (Some(code), Some(value)) = (lines.next(), lines.next()) {
            match (code, value) {
                ("5" | "105", handle) => record = handle,
                ("102", "}") => open = None,
                ("102", "{ACAD_REACTORS" | "{BLKREFS") => open = Some(format!("{value} of {record}")),
                (_, member) => if let Some(list) = &open {
                    lists.entry(list.clone()).or_default().push(member.to_owned());
                }
            }
        }
        lists
    }

    #[test]
    fn control_a_save_as_dxf_has_the_same_lists_for_both_ways_of_reading() {
        for version in FORMATS {
            let source = made(version);
            let (stored, ordinary) = (dxf_lists(&read(&source)), dxf_lists(&read_ordinary(&source)));
            assert_eq!(stored, ordinary, "{version:?}");
            for list in lists_of(version) {
                let at = |name| stored.get(&format!("{name} of {:X}", list.record()));
                let members = at("{BLKREFS").or(at("{ACAD_REACTORS")).unwrap_or_else(|| panic!("{version:?} {list:?}: no list"));
                let members: Vec<_> = members.iter().map(|member| u64::from_str_radix(member, 16).unwrap()).collect();
                assert_eq!(live_alone(&members), list.live(), "{version:?} {list:?}");
                // This list a DXF has as the document does, with all that
                // names nothing in it.
                if list == List::Record { assert_eq!(members, form(LIVE), "{version:?} {list:?}"); }
            }
        }
    }

    /// Nothing was read, so nothing named nothing at a read.
    #[test]
    fn control_a_document_made_from_nothing_is_written_without_what_names_nothing() {
        for version in FORMATS {
            let mut doc = sound_document(version);
            for list in CHANGEABLE { *list.of(&mut doc) = handles(&form(list.live())); }
            dictionary(&mut doc, Handle::new(NAMES)).entries =
                names().into_iter().map(|(name, handle)| (name, Handle::new(handle))).collect();
            for handle in STANDS_IN { doc.remove_entity(Handle::new(handle)).unwrap(); }
            let written = write(&doc);
            assert_live_alone(&format!("{version:?}"), &written);
            assert_no_empty_slot(&format!("{version:?}"), &written);
        }
    }

    // ── Controls: which handles are given out ───────────────────────────────

    fn stated_next(file: &[u8]) -> u64 {
        let info = DwgReader::from_stream(Cursor::new(file)).read_file_header().unwrap();
        read_header_with_encoding(
            &section_bytes(file, HEADER).unwrap(), version_of(file), info.acad_maintenance_version,
            encoding_from_dwg_code_page(info.code_page),
        ).unwrap().handle_seed
    }

    /// That a list holds the next handle changes nothing in a drawing that
    /// nobody changed: the file states the same next handle.
    #[test]
    fn control_a_drawing_nobody_changed_states_the_next_handle_of_its_source() {
        for version in FORMATS {
            let (source, next) = made_with_next(version, &lists_of(version));
            assert_eq!(stated_next(&source), next, "{version:?}: the source");
            let doc = read(&source);
            assert_is_next(&doc, next, version);
            assert_eq!(stated_next(&write(&doc)), next, "{version:?}: the written file");
        }
    }

    /// A caller who names such a handle may have it, though the library gives
    /// it to nobody.
    #[test]
    fn control_a_caller_may_name_a_handle_that_a_list_holds() {
        for version in FORMATS {
            let mut doc = read(&made(version));
            assert_eq!(doc.add_entity(circle(NOTHING[0])).unwrap().value(), NOTHING[0], "{version:?}");
        }
    }

    /// A range is given above every handle that a list names. This is asked of
    /// a drawing every record of which can be looked at.
    #[test]
    fn control_a_reserved_range_holds_no_handle_that_a_list_names() {
        for list in [List::Style, List::Circle, List::Block] {
            let mut doc = CadDocument::with_version(AC1032);
            let mut part = BlockRecord::new("Part");
            part.handle = doc.allocate_handle();
            part.block_entity_handle = doc.allocate_handle();
            part.block_end_handle = doc.allocate_handle();
            let part_handle = part.handle;
            doc.block_records.add(part).unwrap();
            let watching = doc.add_entity(EntityType::Circle(Circle::new())).unwrap();
            let next = doc.next_handle();
            let held = Handle::new(next + 1);
            match list {
                List::Block => doc.block_records.get_mut("Part").unwrap().insert_handles.push(held),
                List::Circle => doc.get_entity_mut(watching).unwrap().common_mut().reactors.push(held),
                _ => doc.add_object_reactor(part_handle, held),
            }
            assert_is_next(&doc, next, AC1032);
            let range = doc.try_reserve_handles(3).unwrap_or_else(|error| panic!("{list:?}: {error}"));
            let range: Vec<_> = range.into_iter().collect();
            assert_eq!(range.len(), 3);
            assert!(!range.contains(&held), "{list:?} names {held:X}, which is in the range {range:X?}");
        }
    }

    #[test]
    fn control_no_range_is_reserved_in_a_drawing_with_an_entity_kept_as_stored_bytes() {
        for version in FROM_AC1018 {
            let mut doc = read(&made(*version));
            let counts = [doc.next_handle(), doc.header.handle_seed];
            doc.try_reserve_handles(3).unwrap_err();
            assert_eq!([doc.next_handle(), doc.header.handle_seed], counts, "{version:?}");

            // The bytes of one entity are enough, in a drawing whose other
            // records can all be looked at.
            let kept = doc.remove_entity_arc(Handle::new(WATCHING)).unwrap();
            let mut plain = CadDocument::with_version(*version);
            assert_eq!(kept.common().owner_handle, plain.header.model_space_block_handle, "{version:?}");
            let mut with_bytes = plain.clone();
            // An entity that is added loses its bytes, one that is put back
            // has them.
            plain.add_entity(kept.as_ref().clone()).unwrap();
            let _range: HandleReservation =
                plain.try_reserve_handles(3).unwrap_or_else(|error| panic!("{version:?}: {error}"));
            with_bytes.block_records.get_mut("*Model_Space").unwrap().entity_handles.push(Handle::new(WATCHING));
            with_bytes.restore_entity_arc(kept).unwrap();
            let error = with_bytes.try_reserve_handles(3).unwrap_err();
            assert!(matches!(error, HandleReservationError::UninspectableData { .. }), "{version:?}: {error}");
        }
    }

    // ── The limit ───────────────────────────────────────────────────────────

    /// A limit: from AC1018 on an entity that nobody changed is written from
    /// its stored bytes, with the reactor whose object was erased.
    #[test]
    fn limit_an_entity_nobody_changed_keeps_the_reactor_whose_object_was_erased() {
        for version in FROM_AC1018 {
            let source = made(*version);
            let mut doc = read(&source);
            doc.remove_entity(Handle::new(LIVE[0])).unwrap();
            let written = write(&doc);
            assert!(!RawDrawing::read(&written).inventory().contains_key(&LIVE[0]));
            assert_eq!(List::Circle.stored_in(&written), List::Circle.stored_in(&source), "{version:?}");
        }
    }

    // ── The empty slot for a plot style ─────────────────────────────────────

    /// The type numbers of an end marker and of a vertex of a 2D and of a 3D
    /// polyline.
    const END_MARKER: i16 = 6;
    const POLYLINE_VERTICES: [i16; 2] = [10, 11];

    /// What an entity's record says of its plot style: two bits, of which the
    /// value 3 says that a handle follows, and the handle, if one is there in
    /// a form that a handle has.
    type PlotStyle = (u8, Option<u64>);
    const EMPTY_SLOT: PlotStyle = (3, Some(0));
    const NO_SLOT: PlotStyle = (0, None);

    fn is_slotted_kind(code: i16) -> bool { code == END_MARKER || POLYLINE_VERTICES.contains(&code) }

    /// The absolute reference behind `before` others, which begin at a bit
    /// place; none where the record ends before it or its tag is no such one.
    fn reference_at(bytes: &[u8], start: usize, before: usize) -> Option<u64> {
        let mut at = start;
        for n in 0..=before {
            if at + 8 > bytes.len() * 8 { return None; }
            let (code, length) = (bits(bytes, at, 4), usize::try_from(bits(bytes, at + 4, 4)).unwrap());
            if length > 8 || at + 8 + 8 * length > bytes.len() * 8 { return None; }
            if n == before { return matches!(code, 0 | 2..=5).then(|| bits(bytes, at + 8, 8 * length)); }
            at += 8 + 8 * length;
        }
        None
    }

    /// The plot styles of the end markers and of the two polylines' vertices.
    fn plot_styles(file: &[u8]) -> BTreeMap<u64, PlotStyle> {
        let raw = RawDrawing::read(file);
        raw.pairs.iter().filter_map(|&(handle, _)| {
            let (code, mut frame) = raw.record(handle);
            let common = is_slotted_kind(code).then(|| raw.objects.read_common_entity_data(&mut frame, code))?;
            if common.plotstyle_flags != 3 { return Some((handle, (common.plotstyle_flags, None))); }
            // The references before it: the owner, the reactors, the extension
            // dictionary, the neighbours, the colour's book, the layer, the
            // linetype and the material.
            let early = raw.version < AC1018;
            let before = usize::from(common.entity_mode == 0) + common.reactors.len()
                + usize::from(early || common.xdictionary_handle.is_some())
                + 2 * usize::from(common.prev_entity_handle.is_some())
                + usize::from(common.color_book_handle.is_some()) + 1
                + usize::from(common.linetype_flags == 3) + usize::from(common.material_flags == 3);
            let start = usize::try_from(frame.handle_start()).unwrap();
            Some((handle, (3, reference_at(&frame.raw_merged_data(), start, before))))
        }).collect()
    }

    /// The record of such an entity, framed as a file holds it, encoded anew
    /// with an empty slot or without.
    fn encoded(raw: &RawDrawing, handle: u64, slot: bool) -> Vec<u8> {
        let version = raw.version;
        let (code, mut frame) = raw.record(handle);
        let common = raw.objects.read_common_entity_data(&mut frame, code);
        assert!(common.common.eed_raw.is_empty() && !common.has_graphic && common.reactors.is_empty());
        assert!(common.xdictionary_handle.is_none_or(|handle| handle == 0) && common.linetype_flags != 3);
        assert_eq!((common.entity_mode, common.plotstyle_flags, common.material_flags), (0, 0, 0));
        let mut w = DwgMergedWriter::new(raw.dwg_version(), version);
        w.write_object_type(code);
        if version < AC1024 { w.save_position_for_size(); }
        w.main_mut().write_handle_undefined(handle);
        w.write_bit_short(0);
        w.write_bit(false);
        w.write_2bits(0);
        w.write_handle(DwgReferenceType::SoftPointer, common.owner_handle);
        w.write_bit_long(0);
        if version < AC1018 {
            w.write_handle(DwgReferenceType::HardOwnership, 0);
        } else {
            w.write_bit(true);
        }
        if version >= AC1027 { w.write_bit(common.has_ds_data); }
        if version < AC1018 {
            let links = [common.prev_entity_handle, common.next_entity_handle].map(Option::unwrap_or_default);
            assert!(links != [handle - 1, handle + 1]);
            w.write_bit(false);
            for link in links { w.write_handle(DwgReferenceType::SoftPointer, link); }
        }
        w.write_en_color(&common.color, &common.transparency);
        w.write_bit_double(common.linetype_scale);
        w.write_handle(DwgReferenceType::HardPointer, common.layer_handle);
        w.write_2bits(common.linetype_flags);
        if version >= AC1021 {
            w.write_2bits(0);
            w.write_byte(common.shadow_flags);
        }
        w.write_2bits(if slot { 3 } else { 0 });
        if slot { w.write_handle(DwgReferenceType::HardPointer, 0); }
        if version >= AC1024 {
            for _ in 0..3 { w.write_bit(false); }
        }
        w.write_bit_short(i16::from(common.invisible));
        w.write_byte(common.line_weight);
        // What is the entity's own, up to where its references begin; from
        // AC1021 on, a bit before them says that no text follows.
        let end = frame.handle_start() - i64::from(version >= AC1021);
        while frame.position_in_bits() < end { w.write_bit(frame.read_bit()); }
        let bytes = w.merge();
        let mut record = u16::try_from(bytes.len()).unwrap().to_le_bytes().to_vec();
        if version >= AC1024 {
            let mut length = bytes.len() as i64 * 8 - w.handle_start_bits();
            while length > 0x7f {
                record.push(length as u8 & 0x7f | 0x80);
                length >>= 7;
            }
            record.push(length as u8);
        }
        record.extend(bytes);
        record.extend(crc16(CRC16_SEED, &record).to_le_bytes());
        record
    }

    const OUTER: u64 = 0x69110;
    const OUTER_BEGIN: u64 = 0x69220;
    const OUTER_END: u64 = 0x69330;
    const OUTER_REFERENCE: u64 = 0x69440;

    /// Take the handles from an entity that owns records, and from them.
    fn bare(mut entity: EntityType) -> EntityType {
        entity.common_mut().handle = Handle::NULL;
        match &mut entity {
            EntityType::Insert(insert) => {
                for attribute in &mut insert.attributes { attribute.common.handle = Handle::NULL; }
                insert.seqend_handle = None;
            }
            EntityType::Polyline2D(polyline) => {
                for vertex in &mut polyline.vertices { vertex.handle = Handle::NULL; }
                polyline.seqend_handle = None;
            }
            EntityType::Polyline3D(polyline) => {
                for vertex in &mut polyline.vertices { vertex.handle = Handle::NULL; }
                polyline.seqend_handle = None;
            }
            EntityType::PolygonMesh(mesh) => {
                for vertex in &mut mesh.vertices { vertex.common.handle = Handle::NULL; }
                mesh.seqend_handle = None;
            }
            other => panic!("{} is not copied here", other.as_entity().entity_type()),
        }
        entity
    }

    /// The owners of the sequences that are copied and changed below.
    const OWNERS: [u64; 4] = [INSERT, POLYLINE, POLYLINE_3D, MESH];

    /// A drawing with a block reference with an attribute, a 2D and a 3D
    /// polyline and two meshes, and in a block of its own one more of the
    /// first three.
    fn sequences(version: DxfVersion) -> Vec<u8> {
        let mut doc = read_ordinary(&structured_source(version));
        let mut block = BlockRecord::new("Outer");
        block.handle = Handle::new(OUTER);
        block.block_entity_handle = Handle::new(OUTER_BEGIN);
        block.block_end_handle = Handle::new(OUTER_END);
        doc.block_records.add(block).unwrap();
        for owner in &OWNERS[..3] {
            let mut inner = bare(doc.get_entity(Handle::new(*owner)).unwrap().clone());
            inner.common_mut().owner_handle = Handle::new(OUTER);
            doc.add_entity(inner).unwrap();
        }
        let mut reference = Insert::new("Outer", Vector3::ZERO);
        reference.common.handle = Handle::new(OUTER_REFERENCE);
        doc.add_entity(EntityType::Insert(reference)).unwrap();
        write(&doc)
    }

    /// The same drawing with an empty slot for a plot style in every end
    /// marker and in every vertex of the two kinds of polyline.
    fn slotted(version: DxfVersion) -> Vec<u8> {
        let mut file = sequences(version);
        let raw = RawDrawing::read(&file);
        let plain = plot_styles(&file);
        assert!(plain.values().all(|style| *style == NO_SLOT), "{version:?}: {plain:X?}");
        let count = |code| raw.pairs.iter().filter(|(handle, _)| raw.record(*handle).0 == code).count();
        assert_eq!([END_MARKER, 10, 11].map(count), [8, 4, 4], "{version:?}: end markers and vertices");
        for handle in plain.into_keys() {
            assert!(encoded(&raw, handle, false) == record_bytes(&file, handle), "{version:?}: {handle:X} is encoded as it is");
            put_record(&mut file, handle, &encoded(&raw, handle, true));
        }
        assert_eq!(RawDrawing::read(&file).inventory(), raw.inventory());
        let slots = plot_styles(&file);
        assert!(slots.values().all(|style| *style == EMPTY_SLOT), "{version:?}: the source's slots: {slots:X?}");
        file
    }

    /// The end markers and vertices of `expected` have what it says in the
    /// written file, and are there.
    fn lost_slots(what: &str, expected: &BTreeMap<u64, PlotStyle>, written: &[u8]) -> Vec<String> {
        let written = plot_styles(written);
        expected.iter().filter(|(handle, style)| written.get(handle) != Some(style)).map(|(handle, style)| {
            format!("{what}: {handle:X} {style:X?} -> {:X?}", written.get(handle))
        }).collect()
    }

    fn assert_no_slot_lost(lost: &[String]) {
        assert!(lost.is_empty(), "{} empty slots for a plot style gone:\n{}", lost.len(), lost.join("\n"));
    }

    const ANONYMOUS_NAMES: &[u8] = include_bytes!("anonymous-names.dwg");

    #[test]
    fn the_empty_slots_of_a_drawings_end_markers_are_written_back() {
        let mut slots = plot_styles(ANONYMOUS_NAMES);
        slots.retain(|_, style| *style == EMPTY_SLOT);
        let raw = RawDrawing::read(ANONYMOUS_NAMES);
        assert_eq!(slots.len(), 5);
        assert!(slots.keys().all(|handle| raw.record(*handle).0 == END_MARKER));
        let lost: Vec<_> = saves_of(ANONYMOUS_NAMES).into_iter()
            .flat_map(|(save, written)| lost_slots(save, &slots, &written)).collect();
        assert_no_slot_lost(&lost);
    }

    fn check_slots(vertices: bool) {
        let mut lost = Vec::new();
        for version in STRUCTURED {
            let source = slotted(version);
            let raw = RawDrawing::read(&source);
            let mut slots = plot_styles(&source);
            slots.retain(|handle, _| vertices == POLYLINE_VERTICES.contains(&raw.record(*handle).0));
            for (save, written) in saves_of(&source) {
                lost.extend(lost_slots(&format!("{version:?} {save}"), &slots, &written));
            }
        }
        assert_no_slot_lost(&lost);
    }

    #[test]
    fn an_end_markers_empty_slot_is_written_back() { check_slots(false); }

    #[test]
    fn a_polyline_vertexs_empty_slot_is_written_back() { check_slots(true); }

    /// The slot is the record's own and says nothing of its owner.
    #[test]
    fn an_empty_slot_stays_where_a_caller_changes_the_owner() {
        let changes: [(&str, fn(&mut EntityCommon)); 3] = [
            ("plot style", |common| (common.plotstyle_flags, common.plotstyle_handle) = (1, None)),
            ("layer", |common| common.layer = "Another".into()),
            ("colour", |common| common.color = Color::from_index(3)),
        ];
        let mut lost = Vec::new();
        for version in STRUCTURED {
            let source = slotted(version);
            for (what, change) in changes {
                let mut doc = read(&source);
                let mut layer = Layer::new("Another");
                layer.handle = doc.allocate_handle();
                doc.layers.add(layer).unwrap();
                for owner in OWNERS.into_iter().chain([FACES]) {
                    change(doc.get_entity_mut(Handle::new(owner)).unwrap().common_mut());
                }
                lost.extend(lost_slots(&format!("{version:?}, another {what}"), &plot_styles(&source), &write(&doc)));
            }
        }
        assert_no_slot_lost(&lost);
    }

    #[test]
    fn an_undone_erasure_of_the_owner_keeps_the_empty_slots() {
        let mut lost = Vec::new();
        for version in STRUCTURED {
            let source = slotted(version);
            let mut doc = read(&source);
            for owner in OWNERS.into_iter().chain([FACES]) { undo_an_erasure(&mut doc, owner); }
            lost.extend(lost_slots(&format!("{version:?}"), &plot_styles(&source), &write(&doc)));
        }
        assert_no_slot_lost(&lost);
    }

    /// New end markers and vertices under the handles of erased ones.
    #[test]
    fn control_a_new_owner_under_an_erased_ones_handles_has_no_empty_slot() {
        for (version, take_out) in STRUCTURED.into_iter().flat_map(|version| TAKES_OUT.map(|out| (version, out))) {
            let source = slotted(version);
            let raw = RawDrawing::read(&source);
            let mut doc = read(&source);
            for owner in OWNERS {
                let new = doc.get_entity(Handle::new(owner)).unwrap().clone();
                take_out(&mut doc, Handle::new(owner));
                doc.add_entity(new).unwrap();
            }
            let written = write(&doc);
            for (handle, style) in plot_styles(&written) {
                let (code, mut frame) = raw.record(handle);
                let owner = raw.objects.read_common_entity_data(&mut frame, code).owner_handle;
                if OWNERS.contains(&owner) { assert_eq!(style, NO_SLOT, "{version:?}: {handle:X} of {owner:X}"); }
            }
            assert_eq!(plot_styles(&written).len(), plot_styles(&source).len(), "{version:?}");
        }
    }

    /// The handle of an owner that is given the number of an erased end marker.
    const FRESH: u64 = 0x6c110;

    /// Erase the block reference and give its end marker's number to that of a
    /// new one.
    fn use_a_markers_number_again(doc: &mut CadDocument, take_out: fn(&mut CadDocument, Handle)) {
        take_out(doc, Handle::new(INSERT));
        let mut fresh = Insert::new("Tagged", Vector3::ZERO);
        fresh.common.handle = Handle::new(FRESH);
        fresh.attributes.push(AttributeEntity::simple("TAG", "text"));
        fresh.seqend_handle = Some(Handle::new(INSERT_END));
        doc.add_entity(EntityType::Insert(fresh)).unwrap();
    }

    /// Those of the owners that nobody touched.
    #[test]
    fn the_other_empty_slots_stay_when_an_erased_end_markers_number_is_used_again() {
        let mut lost = Vec::new();
        for (version, take_out) in STRUCTURED.into_iter().flat_map(|version| TAKES_OUT.map(|out| (version, out))) {
            let source = slotted(version);
            let mut others = plot_styles(&source);
            assert_eq!(others.remove(&INSERT_END), Some(EMPTY_SLOT), "{version:?}: the source's end marker");
            assert!(others.contains_key(&POLYLINE_END), "{version:?}: the source's others: {others:X?}");
            let mut doc = read(&source);
            use_a_markers_number_again(&mut doc, take_out);
            lost.extend(lost_slots(&format!("{version:?}"), &others, &write(&doc)));
        }
        assert_no_slot_lost(&lost);
    }

    #[test]
    fn control_an_erased_end_markers_number_brings_no_empty_slot() {
        for (version, take_out) in STRUCTURED.into_iter().flat_map(|version| TAKES_OUT.map(|out| (version, out))) {
            let mut doc = read(&slotted(version));
            use_a_markers_number_again(&mut doc, take_out);
            let written = write(&doc);
            assert_eq!(entity_owner(&written, INSERT_END), FRESH, "{version:?}: the end marker's owner");
            assert_eq!(plot_styles(&written)[&INSERT_END], NO_SLOT, "{version:?}: the end marker");
        }
    }

    fn clear_attributes(doc: &mut CadDocument) -> &mut Insert {
        let Some(EntityType::Insert(insert)) = doc.get_entity_mut(Handle::new(INSERT)) else { panic!("reference") };
        assert_eq!((insert.attributes.len(), insert.seqend_handle), (1, Some(Handle::new(INSERT_END))));
        insert.attributes.clear();
        insert
    }

    #[test]
    fn an_end_markers_empty_slot_stays_when_the_attributes_are_cleared() {
        let mut lost = Vec::new();
        for version in STRUCTURED {
            let mut doc = read(&slotted(version));
            clear_attributes(&mut doc);
            let slot = BTreeMap::from([(INSERT_END, EMPTY_SLOT)]);
            lost.extend(lost_slots(&format!("{version:?}"), &slot, &write(&doc)));
        }
        assert_no_slot_lost(&lost);
    }

    #[test]
    fn control_an_end_marker_stays_when_the_attributes_are_cleared() {
        for version in STRUCTURED {
            let mut doc = read(&slotted(version));
            assert!(clear_attributes(&mut doc).seqend_data.is_none(), "{version:?}: the marker has data of its own");
            let written = RawDrawing::read(&write(&doc)).inventory();
            assert_eq!(written.get(&INSERT_END).map(String::as_str), Some("SEQEND"), "{version:?}");
            assert!(!written.contains_key(&ATTRIBUTE), "{version:?}");
        }
    }

    #[test]
    fn control_an_end_marker_goes_with_its_sequence_or_its_owner() {
        for version in STRUCTURED {
            let source = slotted(version);
            for owner_too in [false, true] {
                let mut doc = read(&source);
                if owner_too {
                    doc.remove_entity(Handle::new(INSERT)).unwrap();
                } else {
                    clear_attributes(&mut doc).seqend_handle = None;
                }
                let written = plot_styles(&write(&doc));
                assert!(!written.contains_key(&INSERT_END), "{version:?}, the owner too {owner_too}: {written:X?}");
            }
        }
    }

    /// The end markers and vertices that the source does not have say nothing
    /// of a plot style.
    fn assert_new_ones_have_no_slot(what: &str, source: &[u8], doc: &CadDocument, at_least: usize) {
        let (before, mut new) = (plot_styles(source), plot_styles(&write(doc)));
        new.retain(|handle, _| !before.contains_key(handle));
        assert!(new.len() >= at_least, "{what}: {} new end markers and vertices", new.len());
        assert!(new.values().all(|style| *style == NO_SLOT), "{what}: {new:X?}");
    }

    #[test]
    fn control_a_copy_has_an_end_marker_and_vertices_without_the_slot() {
        for version in STRUCTURED {
            let source = slotted(version);
            let mut doc = read(&source);
            for owner in OWNERS {
                let copy = bare(doc.get_entity(Handle::new(owner)).unwrap().clone());
                doc.add_entity(copy).unwrap();
            }
            assert_new_ones_have_no_slot(&format!("{version:?}, copied"), &source, &doc, 8);
        }
    }

    #[test]
    fn control_the_parts_of_an_exploded_reference_have_no_slot() {
        for version in STRUCTURED {
            let source = slotted(version);
            let mut doc = read(&source);
            let reference = doc.get_entity(Handle::new(OUTER_REFERENCE)).unwrap().clone();
            let parts = doc.explode_entity(&reference);
            assert_eq!(parts.len(), 3, "{version:?}");
            for part in parts { doc.add_entity(part).unwrap(); }
            assert_new_ones_have_no_slot(&format!("{version:?}, exploded"), &source, &doc, 1);
        }
    }

    #[test]
    fn control_a_save_in_another_format_has_no_empty_slot() {
        for (version, other) in [(AC1015, AC1018), (AC1018, AC1032), (AC1032, AC1015)] {
            let mut doc = read(&slotted(version));
            doc.version = other;
            let written = write(&doc);
            assert_eq!(version_of(&written), other);
            let styles = plot_styles(&written);
            assert!(styles.values().all(|style| *style == NO_SLOT), "{version:?} as {other:?}: {styles:X?}");
        }
    }

    /// An end marker without a slot gets none. In the ordinary way of reading
    /// one keeps its slot from AC1018 on, also where its owner was changed and
    /// it is written anew. Before that it has none.
    #[test]
    fn control_an_end_marker_gets_no_slot_that_its_file_does_not_hold() {
        for version in STRUCTURED {
            let (plain, source) = (sequences(version), slotted(version));
            let mut changed = read_ordinary(&source);
            for entity in changed.entities_mut() { entity.common_mut().color = Color::from_index(3); }
            for (what, written) in [
                ("without a slot", rewrite_stored(&plain)),
                ("without a slot, in the ordinary way", rewrite_ordinary(&plain)),
            ] {
                let styles = plot_styles(&written);
                assert!(styles.values().all(|style| *style == NO_SLOT), "{version:?} {what}: {styles:X?}");
            }
            for (what, written) in [("untouched", rewrite_ordinary(&source)), ("changed", write(&changed))] {
                let styles = plot_styles(&written);
                if version < AC1018 {
                    assert!(styles.values().all(|style| *style == NO_SLOT), "{version:?} {what}: {styles:X?}");
                } else {
                    assert_eq!(styles, plot_styles(&source), "{version:?}: in the ordinary way, {what}");
                }
            }
        }
        // One drawing that has both kinds of end marker keeps them apart.
        let (before, after) = (plot_styles(ANONYMOUS_NAMES), plot_styles(&rewrite_stored(ANONYMOUS_NAMES)));
        for (handle, style) in before.iter().filter(|(_, style)| **style != EMPTY_SLOT) {
            assert_eq!(after.get(handle), Some(style), "{handle:X}");
        }
        assert_eq!(plot_styles(&rewrite_ordinary(ANONYMOUS_NAMES)), before, "in the ordinary way, untouched");
    }
}

mod native_loft {
    use super::*;
    use acadrust::entities::acis::{primitives::build_box, SabWriter};
    use acadrust::entities::solid3d::AcisData;
    use acadrust::entities::{Ellipse, EmbeddedEntity, Line, Surface, SurfaceData, SurfaceKind};
    use acadrust::io::dwg::dwg_stream_readers::{
        bit_reader::DwgBitReader,
        object_reader::{common::{OBJ_CIRCLE, OBJ_ELLIPSE, OBJ_LINE}, entities::read_surface},
    };
    use acadrust::io::dwg::dwg_stream_writers::{
        handle_writer::write_handles, object_writer::DwgObjectWriter, DwgBitWriter,
    };
    use acadrust::objects::XRecordValue;

    const CURVES: &str = "CADCODEC_LOFT_CURVES_V1";
    const REFERENCES: &str = "CADCODEC_LOFT_REFERENCES_V1";
    const CLASS: &str = "LOFTEDSURFACE/AcDbLoftedSurface";
    const ACDS: &str = "AcDb:AcDsPrototype_1b";
    const VERSIONS: [DxfVersion; 4] = [
        DxfVersion::AC1021, DxfVersion::AC1024, DxfVersion::AC1027, DxfVersion::AC1032,
    ];

    #[derive(Debug, Clone, Copy)]
    enum Profiles {
        Circles,
        Guide,
        Path,
    }

    impl Profiles {
        fn apply(self, surface: &mut Surface) {
            let SurfaceData::Lofted {
                loft_transform, cross_section_entities, guide_entities, path_entity,
                plane_normal_lofting_type, start_draft_angle, end_draft_angle,
                start_draft_magnitude, end_draft_magnitude, arc_length_parameterization,
                no_twist, align_direction, simple_surfaces, closed_surfaces, solid,
                ruled_surface, virtual_guide, ..
            } = &mut surface.surface_data else { panic!("expected a loft") };
            *loft_transform = [
                1.0, 0.0, 0.0, 2.5, 0.0, 1.0, 0.0, -3.75,
                0.0, 0.0, 1.0, 4.125, 0.0, 0.0, 0.0, 1.0,
            ];
            *plane_normal_lofting_type = 2;
            *start_draft_angle = 0.125;
            *end_draft_angle = 0.375;
            *start_draft_magnitude = 1.5;
            *end_draft_magnitude = 2.75;
            *arc_length_parameterization = true;
            *no_twist = matches!(self, Self::Guide);
            *align_direction = true;
            *simple_surfaces = false;
            *closed_surfaces = false;
            *solid = false;
            *ruled_surface = matches!(self, Self::Circles);
            *virtual_guide = matches!(self, Self::Path);
            if matches!(self, Self::Guide) {
                cross_section_entities.extend([
                    EmbeddedEntity::Ellipse(Ellipse::from_center_axes(
                        Vector3::new(1.0, 2.0, 0.0), Vector3::new(4.0, 0.0, 0.0), 0.75,
                    )),
                    EmbeddedEntity::Ellipse(Ellipse::from_center_axes(
                        Vector3::new(1.5, 2.0, 5.0), Vector3::new(2.0, 0.0, 0.0), 0.5,
                    )),
                ]);
                guide_entities.push(EmbeddedEntity::Line(Line::from_points(
                    Vector3::new(5.0, 2.0, 0.0), Vector3::new(3.5, 2.0, 5.0),
                )));
            } else {
                cross_section_entities.extend([
                    EmbeddedEntity::Circle(Circle::from_center_radius(Vector3::new(3.0, 0.0, 0.0), 2.0)),
                    EmbeddedEntity::Circle(Circle::from_center_radius(Vector3::new(3.0, 0.0, 5.0), 4.0)),
                ]);
            }
            if matches!(self, Self::Path) {
                *path_entity = Some(EmbeddedEntity::Line(Line::from_points(
                    Vector3::new(3.0, 0.0, 0.0), Vector3::new(3.0, 0.0, 5.0),
                )));
            }
        }
    }

    fn surface(profiles: Profiles) -> Surface {
        let mut surface = Surface::new(SurfaceKind::Lofted);
        profiles.apply(&mut surface);
        surface.u_isolines = 7;
        surface.v_isolines = 13;
        surface
    }

    fn body() -> Vec<u8> {
        SabWriter::write(&build_box([10.0, 20.0, -5.0], 2.0, 3.0, 4.0))
    }

    fn secondary_body() -> Vec<u8> {
        SabWriter::write(&build_box([-7.0, 11.0, 2.0], 8.0, 1.0, 6.0))
    }

    // A native CIRCLE body uses full coordinates and normal. The extra byte
    // is part of the framed profile length but not of the decoded circle.
    fn pad_first_circle(surface: &mut Surface) {
        let SurfaceData::Lofted { cross_section_entities, .. } = &mut surface.surface_data else {
            panic!("expected a loft");
        };
        let EmbeddedEntity::Circle(circle) = &cross_section_entities[0] else {
            panic!("expected a circle");
        };
        assert_eq!(circle.normal, Vector3::UNIT_Z);
        let version = DxfVersion::AC1021;
        let mut bits = DwgBitWriter::new(DwgVersion::from_dxf_version(version).unwrap(), version);
        bits.write_3bit_double(circle.center);
        bits.write_bit_double(circle.radius);
        bits.write_3bit_double(circle.normal);
        bits.write_byte(0);
        cross_section_entities[0] = EmbeddedEntity::Unknown {
            type_code: i32::from(OBJ_CIRCLE),
            bit_count: bits.position_in_bits() as usize,
            bytes: bits.into_bytes(),
        };
    }

    fn merged_record(source: &DwgObjectReader, offset: usize) -> Vec<u8> {
        source.read_record_at(offset).unwrap().1.raw_merged_data()
    }

    struct Fixture {
        native: Vec<u8>,
        compatible: Vec<u8>,
        handle: Handle,
        destination_layer: Handle,
        expected: SurfaceData,
        padded: bool,
    }

    fn fixture(version: DxfVersion, profiles: Profiles) -> Fixture {
        let mut doc = CadDocument::with_version(version);
        let [source_layer, destination_layer] = ["Original layer", "Edited layer"].map(|name| {
            let mut layer = Layer::new(name);
            layer.handle = doc.allocate_handle();
            let handle = layer.handle;
            doc.layers.add(layer).unwrap();
            handle
        });
        let reactor = doc.add_entity(EntityType::Circle(Circle::new())).unwrap();
        let owner = doc.header.model_space_block_handle;
        let app_id = doc.app_ids.get("ACAD").unwrap().handle;

        let mut entity = surface(profiles);
        entity.acis_data = AcisData::from_sab(body());
        let extra = (version == DxfVersion::AC1032 && matches!(profiles, Profiles::Guide))
            .then(secondary_body);
        if let Some(bytes) = &extra {
            entity.acis_data.wireframe_data_present = true;
            entity.acis_data.extra_acis_data = Some(Box::new(AcisData::from_sab(bytes.clone())));
        }
        entity.common.owner_handle = owner;
        entity.common.entity_mode = Some(0);
        entity.common.layer = "Original layer".into();
        entity.common.color = Color::Index(5);
        entity.common.reactors.push(reactor);
        let mut xdata = ExtendedDataRecord::new("ACAD");
        xdata.values.push(XDataValue::String("loft witness".into()));
        entity.common.extended_data.upsert_record(xdata);
        let expected = entity.surface_data.clone();
        let handle = doc.add_entity(EntityType::Surface(Box::new(entity))).unwrap();

        // The high-level save supplies the container, including the class
        // numbers and (when separate) the modeler body. Encode the objects
        // again without its compatibility preparation.
        let compatible = write(&doc);
        let mut bare = read_ordinary(&compatible);
        let dict = bare.extension_dictionary_handle(handle).unwrap();
        let Some(ObjectType::Dictionary(entries)) = bare.objects.remove(&dict) else {
            panic!("expected the writer's curve dictionary")
        };
        bare.objects.remove(&entries.get(CURVES).unwrap()).unwrap();
        bare.get_entity_mut(handle).unwrap().common_mut().xdictionary_handle = None;
        let padded = version == DxfVersion::AC1021 && matches!(profiles, Profiles::Circles);
        let canonical = padded.then(|| {
            let (objects, places, ..) = DwgObjectWriter::new(&bare).unwrap().write();
            let offset = places.iter().find(|(h, _)| *h == handle.value()).unwrap().1;
            merged_record(&DwgObjectReader::new(objects, version, Default::default()).unwrap(), offset as usize)
        });
        if padded {
            let Some(EntityType::Surface(loft)) = bare.get_entity_mut(handle) else {
                panic!("bare drawing lacks the loft");
            };
            pad_first_circle(loft);
        }
        let (objects, places, _, sab) = DwgObjectWriter::new(&bare).unwrap().write();
        if version >= DxfVersion::AC1027 {
            assert_eq!(sab, [(handle, body())], "bare encoding queues the same owned body");
        }
        let native = repack_objects(&compatible, version, &objects, &places);

        let raw = RawDrawing::read(&native);
        assert_eq!(raw.pairs.len(), places.len());
        assert_eq!(raw.classes, RawDrawing::read(&compatible).classes, "same class numbers");
        let original = inspect(&native, &raw, handle);
        assert_eq!(original.data, expected, "{version:?} {profiles:?}: native profiles and options");
        assert_eq!(original.isolines, (7, 13));
        assert_eq!(original.body, body(), "{version:?}: native modeler body");
        assert_eq!(
            original.extra_body.as_ref().map(|body| &body.sab_data),
            extra.as_ref(),
            "{version:?}: second body stored inline"
        );
        if let Some(canonical) = canonical {
            let stored = raw.record(handle.value()).1.raw_merged_data();
            assert_eq!(stored.len(), canonical.len() + 1, "the source contains a padded circle");
            // The unchanged source can already use the bare writer's copy
            // path, unlike the high-level ordinary save which adds metadata.
            let doc = read_ordinary(&native);
            let (objects, places, ..) = DwgObjectWriter::new(&doc).unwrap().write();
            let offset = places.iter().find(|(h, _)| *h == handle.value()).unwrap().1;
            assert_eq!(
                merged_record(&DwgObjectReader::new(objects, version, Default::default()).unwrap(), offset as usize),
                stored,
                "the existing copy path preserves the padded record"
            );
        }
        assert_eq!(original.owner, owner.value());
        assert_eq!(original.reactors, [reactor.value()]);
        assert_eq!(original.layer, source_layer.value());
        assert_eq!(original.color, Color::Index(5));
        let witness: Vec<_> = "loft witness".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert!(
            original.eed.iter().any(|(app, bytes)| {
                *app == app_id.value() && bytes.windows(witness.len()).any(|window| window == witness)
            }),
            "{version:?}: source loft {handle} lacks the ACAD extended-data witness"
        );
        assert_eq!(original.dictionary, None, "{version:?}: no dictionary pointer at all");
        verify_no_loft_metadata(&raw);
        Fixture { native, compatible, handle, destination_layer, expected, padded }
    }

    fn repack_objects(base: &[u8], version: DxfVersion, objects: &[u8], places: &[(u64, u32)]) -> Vec<u8> {
        let pairs: Vec<_> = places.iter().map(|&(h, off)| (h, i64::from(off))).collect();
        let index = write_handles(&pairs, 0);
        let with_objects = repack(base, version, &[], Some((OBJECTS, objects)));
        repack(&with_objects, version, &[], Some((HANDLES, &index)))
    }

    #[derive(Debug, PartialEq)]
    struct StoredLoft {
        data: SurfaceData,
        isolines: (i16, i16),
        body: Vec<u8>,
        extra_body: Option<AcisData>,
        owner: u64,
        reactors: Vec<u64>,
        dictionary: Option<u64>,
        layer: u64,
        color: Color,
        eed: Vec<(u64, Vec<u8>)>,
    }

    fn inspect(file: &[u8], raw: &RawDrawing, handle: Handle) -> StoredLoft {
        let (kind, mut record) = raw.record(handle.value());
        let (dxf, cpp) = &raw.classes[&kind];
        assert_eq!(format!("{dxf}/{cpp}"), CLASS, "{handle}: the native loft class");
        let common = raw.objects.read_common_entity_data(&mut record, kind);
        assert_eq!(common.common.handle, handle.value(), "record's own identity");
        let stored = read_surface(
            &mut record, raw.dwg_version(), raw.version, common.has_ds_data, SurfaceKind::Lofted,
        );
        record.check_error().expect("complete loft record");
        let body = if common.has_ds_data {
            acds_body(file, handle)
        } else {
            stored.acis.sab_data
        };
        StoredLoft {
            data: stored.surface_data,
            isolines: (stored.u_isolines, stored.v_isolines),
            body,
            extra_body: stored.acis.extra_acis_data,
            owner: common.owner_handle,
            reactors: common.reactors,
            dictionary: common.xdictionary_handle,
            layer: common.layer_handle,
            color: common.color,
            eed: common.common.eed_raw,
        }
    }

    // The small authored body fits inline in one AcDs data-segment entry.
    // Read it by the entry's owner, not by scanning for the SAB signature.
    fn acds_body(file: &[u8], handle: Handle) -> Vec<u8> {
        let bytes = section_bytes(file, ACDS).unwrap();
        assert_eq!(&bytes[..4], b"jard");
        let index = number_at(&bytes, 24, 4) as usize;
        assert_eq!(&bytes[index + 2..index + 8], b"segidx");
        let segment = |id: usize, name: &[u8]| {
            assert!(id < number_at(&bytes, 32, 4) as usize);
            let p = index + 48 + 12 * id;
            let at = number_at(&bytes, p, 8) as usize;
            let size = number_at(&bytes, p + 8, 4) as usize;
            let segment = &bytes[at..at + size];
            assert_eq!(&segment[2..8], name);
            segment
        };
        let data_index = segment(number_at(&bytes, 40, 4) as usize, b"datidx");
        let count = number_at(data_index, 48, 4) as usize;
        for p in (0..count).map(|i| 56 + 12 * i) {
            let id = number_at(data_index, p, 4) as usize;
            if id == 0 { continue; }
            let data = segment(id, b"_data_");
            let at = 48 + number_at(data_index, p + 4, 4) as usize;
            assert_eq!(number_at(data, at, 4), 20);
            if number_at(data, at + 8, 8) != handle.value() { continue; }
            let body = 16 * number_at(data, 36, 4) as usize + number_at(data, at + 16, 4) as usize;
            let size = number_at(data, body, 4) as usize;
            return data[body + 4..body + 4 + size].to_vec();
        }
        panic!("AcDs body for loft {handle} is missing")
    }

    fn verify_no_loft_metadata(raw: &RawDrawing) {
        for (handle, kind) in raw.inventory() {
            if kind == "DICTIONARY" {
                let entries = raw.dictionary(handle);
                for key in [CURVES, REFERENCES] {
                    assert!(!entries.contains_key(key), "dictionary {handle:X} holds {key}");
                }
            }
        }
    }

    fn curve_record(raw: &RawDrawing, loft: Handle) -> (u64, u64) {
        let (code, mut reader) = raw.record(loft.value());
        let dict = raw.objects.read_common_entity_data(&mut reader, code).xdictionary_handle
            .unwrap_or_else(|| panic!("loft {loft} must have its compatibility dictionary"));
        let record = raw.dictionary(dict)[CURVES];
        assert_eq!(raw.inventory()[&record], "XRECORD");
        assert!(!raw.xrecord(record).is_empty(), "{CURVES} {record:X} has no data");
        (dict, record)
    }

    fn read_native(fixture: &Fixture) -> Result<CadDocument, String> {
        read_as_stored(&fixture.native, ReadMode::Ordinary).map_err(|error| {
            let error = error.to_string();
            assert_added_records(&error, fixture.handle, CLASS);
            error
        })
    }

    fn assert_added_records(error: &str, owner: Handle, class: &str) {
        for kind in ["DICTIONARY", "XRECORD"] {
            let reason = format!("a save would add the {kind} record ");
            let holder = format!("for the {class} record {:#X}", owner.value());
            assert!(error.split(';').any(|item| item.contains(&reason) && item.contains(&holder)),
                "expected added {kind} for {holder}: {error}");
        }
    }

    fn assert_native_saves(fixture: &Fixture, document: &CadDocument, expected: &StoredLoft) {
        let source = RawDrawing::read(&fixture.native);
        let inventory = source.inventory();
        let padded = fixture.padded.then(|| record_bytes(&fixture.native, fixture.handle.value()));
        for (method, file) in write_each_way(document) {
            let back = RawDrawing::read(&file);
            assert_eq!(back.version, source.version, "{method}");
            let back_index = back.inventory();
            assert!(inventory == back_index, "{method}: {}", difference(&inventory, &back_index));
            assert_eq!(&inspect(&file, &back, fixture.handle), expected, "{method}: stored loft");
            if let Some(original) = &padded {
                assert_eq!(&record_bytes(&file, fixture.handle.value()), original, "{method}: copy the padded surface record");
            }
            verify_no_loft_metadata(&back);
        }
    }

    fn check_native_roundtrip(profiles: Profiles) {
        let mut refusals = Vec::new();
        for version in VERSIONS {
            let fixture = fixture(version, profiles);
            match read_native(&fixture) {
                Ok(document) => {
                    let original = inspect(&fixture.native, &RawDrawing::read(&fixture.native), fixture.handle);
                    assert_native_saves(&fixture, &document, &original);
                }
                Err(error) => refusals.push(format!("{version:?} {profiles:?}: {error}")),
            }
        }
        assert!(refusals.is_empty(), "native loft should read as stored:\n{}", refusals.join("\n"));
    }

    #[test]
    fn two_native_circles_keep_their_loft_in_every_save_path() {
        check_native_roundtrip(Profiles::Circles);
    }

    #[test]
    fn native_ellipses_and_a_guide_keep_their_loft_in_every_save_path() {
        check_native_roundtrip(Profiles::Guide);
    }

    #[test]
    fn a_native_path_keeps_its_loft_in_every_save_path() {
        check_native_roundtrip(Profiles::Path);
    }

    fn inspect_document(fixture: &Fixture, doc: &CadDocument) {
        let Some(EntityType::Surface(surface)) = doc.get_entity(fixture.handle) else {
            panic!("the caller did not get the decoded surface {}", fixture.handle);
        };
        assert_eq!(surface.kind, SurfaceKind::Lofted);
        assert_eq!(surface.surface_data, fixture.expected, "the caller gets every typed native profile and option");
    }

    #[test]
    fn stored_read_exposes_typed_native_loft_profiles_to_the_caller() {
        let fixture = fixture(DxfVersion::AC1027, Profiles::Guide);
        match read_native(&fixture) {
            Ok(doc) => inspect_document(&fixture, &doc),
            Err(error) => panic!("stored read should expose typed profiles: {error}"),
        }
    }

    #[test]
    fn editing_a_native_lofts_colour_and_layer_keeps_everything_else() {
        let fixture = fixture(DxfVersion::AC1021, Profiles::Path);
        let mut doc = match read_native(&fixture) {
            Ok(doc) => doc,
            Err(error) => panic!("stored read should let its caller edit the loft: {error}"),
        };
        let common = doc.get_entity_mut(fixture.handle).unwrap().common_mut();
        common.color = Color::Index(3);
        common.layer = "Edited layer".into();

        let mut expected = inspect(&fixture.native, &RawDrawing::read(&fixture.native), fixture.handle);
        expected.color = Color::Index(3);
        expected.layer = fixture.destination_layer.value();
        assert_native_saves(&fixture, &doc, &expected);
    }

    #[test]
    fn a_new_loft_gets_its_record_beside_the_native_loft_in_the_same_save() {
        let fixture = fixture(DxfVersion::AC1032, Profiles::Circles);
        let mut doc = match read_native(&fixture) {
            Ok(doc) => doc,
            Err(error) => panic!("stored read should let its caller add a loft: {error}"),
        };
        let added = doc.add_entity(EntityType::Surface(Box::new(surface(Profiles::Guide)))).unwrap();
        let original = RawDrawing::read(&fixture.native);
        let mut expected = original.inventory();
        let stored_loft = inspect(&fixture.native, &original, fixture.handle);
        let file = write(&doc);
        let raw = RawDrawing::read(&file);
        let (dict, record) = curve_record(&raw, added);
        expected.extend([(added.value(), CLASS.into()), (dict, "DICTIONARY".into()), (record, "XRECORD".into())]);
        let written = raw.inventory();
        assert!(expected == written, "{}", difference(&expected, &written));
        assert_eq!(inspect(&file, &raw, fixture.handle), stored_loft);
        assert!(!raw.dictionary(dict).contains_key(REFERENCES));
    }

    #[test]
    fn cloning_a_stored_loft_drawing_keeps_its_native_save_policy() {
        let fixture = fixture(DxfVersion::AC1032, Profiles::Guide);
        let doc = match read_native(&fixture) {
            Ok(doc) => doc,
            Err(error) => panic!("stored read should give a drawing that can be cloned and saved: {error}"),
        };
        let original = inspect(&fixture.native, &RawDrawing::read(&fixture.native), fixture.handle);
        assert_native_saves(&fixture, &doc.clone(), &original);
    }

    #[test]
    fn control_ordinary_native_loft_saves_make_the_compatibility_record() {
        for version in VERSIONS {
            let fixture = fixture(version, Profiles::Circles);
            for (method, file) in write_each_way(&read_ordinary(&fixture.native)) {
                let output = RawDrawing::read(&file);
                let (dictionary, record) = curve_record(&output, fixture.handle);
                let mut expected = RawDrawing::read(&fixture.native).inventory();
                assert!(expected.insert(dictionary, "DICTIONARY".into()).is_none(), "{method}");
                assert!(expected.insert(record, "XRECORD".into()).is_none(), "{method}");
                assert_eq!(output.inventory(), expected, "{version:?}: {method}");
            }
        }
    }

    #[test]
    fn control_existing_loft_compatibility_record_keeps_its_handle_and_data() {
        for version in VERSIONS {
            let fixture = fixture(version, Profiles::Guide);
            let source = RawDrawing::read(&fixture.compatible);
            let (dict, record) = curve_record(&source, fixture.handle);
            let doc = read_as_stored(&fixture.compatible, ReadMode::Ordinary).expect("read stored source with existing curve record");
            for (method, file) in write_each_way(&doc) {
                let output = RawDrawing::read(&file);
                assert_eq!(curve_record(&output, fixture.handle), (dict, record), "{method}");
                assert_eq!(output.xrecord(record), source.xrecord(record), "{method}: curve data");
            }
        }
    }

    #[test]
    fn control_a_loft_added_to_a_stored_drawing_gets_its_curve_record() {
        let source = write(&CadDocument::with_version(DxfVersion::AC1021));
        let mut doc = read_as_stored(&source, ReadMode::Ordinary).expect("read stored base");
        let expected = surface(Profiles::Path).surface_data;
        let SurfaceData::Lofted { cross_section_entities, path_entity, .. } = &expected else {
            panic!("expected a loft");
        };
        let sections = cross_section_entities.iter().map(|curve| {
            let EmbeddedEntity::Circle(circle) = curve else { panic!("expected a section circle") };
            doc.add_entity(EntityType::Circle(circle.clone())).unwrap()
        }).collect::<Vec<_>>();
        let Some(EmbeddedEntity::Line(line)) = path_entity else { panic!("expected a path line") };
        let path = doc.add_entity(EntityType::Line(line.clone())).unwrap();

        let mut loft = Surface::new(SurfaceKind::Lofted);
        let SurfaceData::Lofted { cross_sections, path_curve, .. } = &mut loft.surface_data else {
            panic!("expected a loft");
        };
        cross_sections.clone_from(&sections);
        *path_curve = Some(path);
        let handle = doc.add_entity(EntityType::Surface(Box::new(loft))).unwrap();
        let references = [
            XRecordEntry::int32(90, 1),
            XRecordEntry::int32(91, 2), // sections
            XRecordEntry::int32(92, 0), // guides
            XRecordEntry::int32(93, 1), // path
            XRecordEntry::handle(330, sections[0]),
            XRecordEntry::handle(330, sections[1]),
            XRecordEntry::handle(330, path),
        ];
        for (method, file) in write_each_way(&doc) {
            let raw = RawDrawing::read(&file);
            let (dict, curves) = curve_record(&raw, handle);
            let dictionary = raw.dictionary(dict);
            let record = dictionary.get(REFERENCES)
                .unwrap_or_else(|| panic!("{method}: loft {handle} lacks {REFERENCES}"));
            assert_eq!(raw.xrecord(*record), references, "{method}: references by role");
            assert_curve_payload(&raw.xrecord(curves), &expected);
        }
    }

    fn assert_curve_payload(entries: &[XRecordEntry], expected: &SurfaceData) {
        let SurfaceData::Lofted { cross_section_entities, guide_entities, path_entity, .. } = expected else {
            panic!("expected a loft");
        };
        let mut remaining = entries;
        assert_eq!(remaining.split_off_first(), Some(&XRecordEntry::int32(90, 1)), "{CURVES} version");
        let profiles = cross_section_entities.iter().map(|profile| (0, profile))
            .chain(guide_entities.iter().map(|profile| (1, profile)))
            .chain(path_entity.iter().map(|profile| (2, profile)));
        for (role, profile) in profiles {
            assert_eq!(remaining.split_off_first(), Some(&XRecordEntry::int16(70, role)), "{CURVES} role");
            let code = match profile {
                EmbeddedEntity::Circle(_) => OBJ_CIRCLE,
                EmbeddedEntity::Ellipse(_) => OBJ_ELLIPSE,
                EmbeddedEntity::Line(_) => OBJ_LINE,
                other => panic!("no curve witness for {other:?}"),
            };
            assert_eq!(remaining.split_off_first(), Some(&XRecordEntry::int32(91, i32::from(code))), "{CURVES} type");
            let size = remaining.split_off_first().unwrap();
            assert_eq!(size.code, 92, "{CURVES} curve length");
            let bits = size.value.as_i32().unwrap() as usize;
            let mut bytes = Vec::new();
            while let Some((entry, rest)) = remaining.split_first().filter(|(entry, _)| entry.code == 310) {
                let XRecordValue::Chunk(chunk) = &entry.value else { panic!("expected curve bytes") };
                bytes.extend_from_slice(chunk);
                remaining = rest;
            }
            assert_eq!(bytes.len(), bits.div_ceil(8), "{CURVES} framed curve bytes");
            let dxf = DxfVersion::AC1032;
            let version = DwgVersion::from_dxf_version(dxf).unwrap();
            let reader = DwgBitReader::new(bytes, version, dxf);
            let mut reader = DwgMergedReader::from_readers(reader, None, None, dxf);
            reader.set_main_data_end(bits as i64);
            match profile {
                EmbeddedEntity::Circle(circle) => {
                    assert_eq!(reader.read_3bit_double(), circle.center);
                    assert_eq!(reader.read_bit_double(), circle.radius);
                    assert_eq!(reader.read_3bit_double(), circle.normal);
                }
                EmbeddedEntity::Ellipse(ellipse) => {
                    assert_eq!(reader.read_3bit_double(), ellipse.center);
                    assert_eq!(reader.read_3bit_double(), ellipse.normal);
                    assert_eq!(reader.read_3bit_double(), ellipse.major_axis);
                    assert_eq!(reader.read_bit_double(), ellipse.minor_axis_ratio);
                    assert_eq!(reader.read_bit_double(), ellipse.start_parameter);
                    assert_eq!(reader.read_bit_double(), ellipse.end_parameter);
                }
                EmbeddedEntity::Line(line) => {
                    assert_eq!(reader.read_3bit_double(), line.start);
                    assert_eq!(reader.read_3bit_double(), line.end);
                    assert_eq!(reader.read_3bit_double(), line.normal);
                }
                other => panic!("no curve witness for {other:?}"),
            }
            reader.check_error().unwrap();
            assert_eq!(reader.position_in_bits(), bits as i64, "{CURVES} complete curve body");
        }
        assert!(remaining.is_empty(), "{CURVES} has extra profiles or groups: {remaining:?}");
    }

    fn assert_dxf_curves(doc: &CadDocument, loft: Handle, expected: &SurfaceData) {
        let dxf = acadrust::DxfWriter::new(doc).write_to_vec().expect("write DXF");
        let drawing = acadrust::DxfReader::from_reader(Cursor::new(dxf)).unwrap().read().unwrap();
        let record = drawing.xrecord(loft, CURVES).unwrap_or_else(|| panic!("DXF loft {loft} lacks {CURVES}"));
        assert_curve_payload(&record.entries, expected);
    }

    fn assert_other_format_curves(mut doc: CadDocument, loft: Handle, expected: &SurfaceData) {
        assert_eq!(doc.version, DxfVersion::AC1027);
        doc.version = DxfVersion::AC1032;
        let file = write(&doc);
        let raw = RawDrawing::read(&file);
        assert_eq!(raw.version, DxfVersion::AC1032, "save in another DWG format");
        let (_, record) = curve_record(&raw, loft);
        assert_curve_payload(&raw.xrecord(record), expected);
    }

    // Regression: the stored native-only source must first become readable.
    #[test]
    fn a_stored_native_loft_gets_compatibility_curves_when_saved_as_dxf() {
        let fixture = fixture(DxfVersion::AC1027, Profiles::Circles);
        match read_native(&fixture) {
            Ok(doc) => assert_dxf_curves(&doc, fixture.handle, &fixture.expected),
            Err(error) => panic!("stored read should allow DXF output: {error}"),
        }
    }

    // Regression: the stored native-only source must first become readable.
    #[test]
    fn a_stored_native_loft_gets_compatibility_curves_in_another_dwg_format() {
        let fixture = fixture(DxfVersion::AC1027, Profiles::Guide);
        match read_native(&fixture) {
            Ok(doc) => assert_other_format_curves(doc, fixture.handle, &fixture.expected),
            Err(error) => panic!("stored read should allow a save in another DWG format: {error}"),
        }
    }

    // Control: a native-only source already reads by the ordinary path.
    #[test]
    fn control_an_ordinary_native_loft_gets_compatibility_curves_in_dxf_and_other_dwg_format() {
        let fixture = fixture(DxfVersion::AC1027, Profiles::Guide);
        let doc = read_ordinary(&fixture.native);
        assert_dxf_curves(&doc, fixture.handle, &fixture.expected);
        assert_other_format_curves(doc, fixture.handle, &fixture.expected);
    }

    // Control: a stored source that already has the record is already readable.
    #[test]
    fn control_a_stored_loft_with_compatibility_curves_keeps_them_in_dxf_and_other_dwg_format() {
        let fixture = fixture(DxfVersion::AC1027, Profiles::Path);
        let doc = read_as_stored(&fixture.compatible, ReadMode::Ordinary).expect("read stored loft with curve record");
        assert_dxf_curves(&doc, fixture.handle, &fixture.expected);
        assert_other_format_curves(doc, fixture.handle, &fixture.expected);
    }

    #[test]
    fn control_lofted_solid_keeps_its_settings() {
        use acadrust::entities::Solid3D;
        use acadrust::objects::{
            DynamicBlockData, SolidHistoryLoft, SolidHistoryLoftParameters, SolidHistoryNodeBase,
            SolidHistoryOperation,
        };
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        let handle = doc.add_entity(EntityType::Solid3D(Solid3D::new())).unwrap();
        doc.create_solid_history(handle, SolidHistoryOperation::Loft(Box::new(SolidHistoryLoft {
            base: SolidHistoryNodeBase::new(1),
            parameters: Some(SolidHistoryLoftParameters {
                start_magnitude: 1.25, end_magnitude: 3.75, ..Default::default()
            }),
            ..Default::default()
        }))).unwrap();
        let source = write(&doc);
        check_index_is_kept(&source);
        let written = rewrite_stored(&source);
        for bytes in [&source, &written] {
            let raw = RawDrawing::read(bytes);
            verify_no_loft_metadata(&raw);
            let doc = read_as_stored(bytes, ReadMode::Ordinary).unwrap();
            let magnitudes = doc.objects.values().find_map(|object| {
                let ObjectType::DynamicBlock(node) = object else { return None };
                let DynamicBlockData::SolidHistoryNode(SolidHistoryOperation::Loft(loft)) = &node.data else { return None };
                loft.parameters.as_ref().map(|p| (p.start_magnitude, p.end_magnitude))
            });
            assert_eq!(magnitudes, Some((1.25, 3.75)), "solid history loft settings");
        }
    }

    #[test]
    fn control_extruded_surface_keeps_its_native_profile_and_body() {
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        let mut entity = Surface::new(SurfaceKind::Extruded);
        entity.acis_data = AcisData::from_sab(body());
        let SurfaceData::Extruded { sweep_entity, sweep_vector, .. } = &mut entity.surface_data else {
            panic!("expected extrusion")
        };
        *sweep_entity = Some(EmbeddedEntity::Circle(Circle::from_center_radius(Vector3::ZERO, 6.0)));
        *sweep_vector = Vector3::new(0.0, 0.0, 7.0);
        let expected = entity.surface_data.clone();
        let handle = doc.add_entity(EntityType::Surface(Box::new(entity))).unwrap();
        let source = write(&doc);
        let raw = RawDrawing::read(&source);
        assert_eq!(raw.inventory()[&handle.value()], "EXTRUDEDSURFACE/AcDbExtrudedSurface");
        check_index_is_kept(&source);
        let back = rewrite_stored(&source);
        for bytes in [&source, &back] {
            let raw = RawDrawing::read(bytes);
            let (code, mut frame) = raw.record(handle.value());
            let common = raw.objects.read_common_entity_data(&mut frame, code);
            let stored = read_surface(&mut frame, raw.dwg_version(), raw.version, common.has_ds_data, SurfaceKind::Extruded);
            frame.check_error().unwrap();
            assert_eq!(stored.surface_data, expected);
            assert_eq!(acds_body(bytes, handle), body());
            verify_no_loft_metadata(&raw);
        }
    }

    #[test]
    fn native_loft_keeps_the_section_reference_a_caller_adds() {
        let fixture = fixture(DxfVersion::AC1032, Profiles::Circles);
        let mut doc = match read_native(&fixture) {
            Ok(doc) => doc,
            Err(error) => panic!("stored read should let its caller name a section: {error}"),
        };
        let circle = Circle::from_center_radius(Vector3::new(3.0, 0.0, 7.0), 6.0);
        let section = doc.add_entity(EntityType::Circle(circle)).unwrap();
        let Some(EntityType::Surface(loft)) = doc.get_entity_mut(fixture.handle) else {
            panic!("expected the stored loft");
        };
        let SurfaceData::Lofted { cross_sections, .. } = &mut loft.surface_data else {
            panic!("expected decoded loft data");
        };
        cross_sections.push(section);
        let file = write(&doc);
        let raw = RawDrawing::read(&file);
        assert_eq!(raw.inventory()[&section.value()], "CIRCLE");
        let stored = inspect(&file, &raw, fixture.handle);
        assert_eq!(stored.data, fixture.expected, "native profiles are still in the surface");
        let dictionary = raw.dictionary(stored.dictionary.expect("the new reference needs a dictionary"));
        assert!(!dictionary.contains_key(CURVES), "native curves do not need a second copy");
        let record = dictionary[REFERENCES];
        assert_eq!(raw.xrecord(record), [
            XRecordEntry::int32(90, 1),
            XRecordEntry::int32(91, 1), // sections
            XRecordEntry::int32(92, 0), // guides
            XRecordEntry::int32(93, 0), // path
            XRecordEntry::handle(330, section),
        ]);
    }

    #[test]
    fn native_loft_with_a_foreign_extension_record_keeps_its_dictionary() {
        const NOTE: &str = "PROFILE_NOTE";
        let mut refusals = Vec::new();
        for version in VERSIONS {
            let fixture = fixture(version, Profiles::Guide);
            let mut doc = read_ordinary(&fixture.native);
            let note = doc.ensure_xrecord(fixture.handle, NOTE);
            let entries = [XRecordEntry::string(1, "Profile inspection note"), XRecordEntry::int32(90, 17)];
            doc.xrecord_mut(fixture.handle, NOTE).unwrap().entries.extend(entries.clone());
            let (objects, places, ..) = DwgObjectWriter::new(&doc).unwrap().write();
            let source = repack_objects(&fixture.native, version, &objects, &places);

            let raw = RawDrawing::read(&source);
            let original = inspect(&source, &raw, fixture.handle);
            assert_eq!(original.data, fixture.expected, "{version:?}: native profiles");
            let dictionary = original.dictionary.expect("the source loft points to its own dictionary");
            let (kind, mut dict_record) = raw.record(dictionary);
            let common = raw.objects.read_common_non_entity_data(&mut dict_record, kind);
            assert_eq!(common.owner_handle, fixture.handle.value());
            let expected_keys = BTreeMap::from([(NOTE.into(), note.value())]);
            assert_eq!(raw.dictionary(dictionary), expected_keys);
            assert_eq!(raw.xrecord(note.value()), entries);
            let inventory = raw.inventory();

            match read_as_stored(&source, ReadMode::Ordinary) {
                Ok(doc) => {
                    for (method, file) in write_each_way(&doc) {
                        let back = RawDrawing::read(&file);
                        let written = back.inventory();
                        assert!(written == inventory, "{version:?} {method}: {}", difference(&inventory, &written));
                        assert_eq!(inspect(&file, &back, fixture.handle), original, "{version:?} {method}: native loft");
                        assert_eq!(back.dictionary(dictionary), expected_keys);
                        assert_eq!(back.xrecord(note.value()), entries);
                    }
                }
                Err(error) => {
                    // The trial names the first owner already in the source:
                    // here the dictionary, whose raw owner is the loft.
                    let error = error.to_string();
                    let holder = format!("for the DICTIONARY record {dictionary:#X}");
                    assert!(error.split(';').any(|item| {
                        item.contains("a save would add the XRECORD record ") && item.contains(&holder)
                    }), "{version:?}: unexpected refusal for loft {}: {error}", fixture.handle);
                    refusals.push(format!("{version:?} loft {}: {error}", fixture.handle));
                }
            }
        }
        assert!(refusals.is_empty(), "a native loft with a foreign record should read as stored:\n{}", refusals.join("\n"));
    }

    #[test]
    fn control_an_existing_compatibility_record_follows_an_edited_profile_list() {
        let fixture = fixture(DxfVersion::AC1032, Profiles::Circles);
        let source = RawDrawing::read(&fixture.compatible);
        let (dictionary, record) = curve_record(&source, fixture.handle);
        assert_curve_payload(&source.xrecord(record), &fixture.expected);

        let mut expected = fixture.expected.clone();
        let SurfaceData::Lofted { cross_section_entities, .. } = &mut expected else {
            panic!("expected authored loft profiles");
        };
        assert_eq!(cross_section_entities.len(), 2);
        cross_section_entities.remove(1);

        let mut doc = read_as_stored(&fixture.compatible, ReadMode::Ordinary)
            .expect("read stored loft with its compatibility record");
        let Some(EntityType::Surface(loft)) = doc.get_entity_mut(fixture.handle) else {
            panic!("expected the stored loft");
        };
        let SurfaceData::Lofted { cross_section_entities, .. } = &mut loft.surface_data else {
            panic!("expected decoded loft profiles");
        };
        cross_section_entities.remove(1);
        let file = write(&doc);
        let raw = RawDrawing::read(&file);
        assert_eq!(curve_record(&raw, fixture.handle), (dictionary, record));
        assert_eq!(inspect(&file, &raw, fixture.handle).data, expected);
        assert_curve_payload(&raw.xrecord(record), &expected);
    }
}

// The record of a solid, a region, a body or a surface from the format of 2013
// on holds, behind what all entities have, what shows its shape: a point, a
// number of isolines, wires and silhouettes. Behind these lists stand a second
// body or the mark that there is none, the materials, the revision of the
// shape and, for a surface, data of its own. A wire's colour is stored in one
// of two forms, a narrow or a wide one, and nothing in the record says in
// which. The wrong one can run through the lists without a fault and end in
// another place, and all behind it is then read from there.
//
// The record states to the bit where its own data ends, before its texts and
// its references. So the form is taken with which the reading ends there
// without a fault. Where neither does, the narrow form stands unless it fails
// in the lists themselves; where both do, it stands too. A drawing that is
// read as it is stored is refused then: where the reading that stands does not
// end there, and where both do after lists of unlike lengths. The ordinary
// read refuses neither.
//
// The lists are fixed bits. A reading of this module's own, apart from the
// library's, says of each what either form makes of it. The lists themselves
// are not looked for in a written record; all that stands behind them is.
mod ends_of_solid_records {
    use super::*;

    use acadrust::entities::acis::primitives::build_box;
    use acadrust::entities::solid3d::{AcisData, AcisMaterial, AcisRevision, Body, Region, Silhouette, Solid3D, Wire};
    use acadrust::entities::{EmbeddedEntity, Line, Surface, SurfaceData, SurfaceKind};
    use acadrust::io::dwg::dwg_stream_writers::DwgBitWriter;
    use acadrust::DxfVersion::{AC1018, AC1021, AC1024, AC1027, AC1032};
    use acadrust::{SabReader, SabWriter};

    const VERSIONS: [DxfVersion; 2] = [AC1027, AC1032];
    /// The formats before those that have the two forms as well.
    const OLDER: [DxfVersion; 3] = [AC1018, AC1021, AC1024];
    const KINDS: [Kind; 4] = [Kind::Solid, Kind::Region, Kind::Body, Kind::Surface(SurfaceKind::Plane)];
    const SURFACES: [SurfaceKind; 7] = [
        SurfaceKind::Generic, SurfaceKind::Plane, SurfaceKind::Extruded, SurfaceKind::Lofted, SurfaceKind::Revolved,
        SurfaceKind::Swept, SurfaceKind::Nurb,
    ];
    const ISOLINES: i32 = 4;
    const NOT_TO_THE_END: &str = "the record is not read to its end:";
    const IMPOSSIBLE: &str = "Invalid DWG array count";
    const IN_TWO_WAYS: &str = "the record can be read to its end in two ways";

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Kind {
        Solid,
        Region,
        Body,
        Surface(SurfaceKind),
    }

    // The lists that are read.

    /// One wire in the wide colour, of two points. The narrow form finds one
    /// without points and ends 167 bits too early, in the second point.
    const ENDS_EARLY: Lists = Lists {
        bits: "8bcc2a2c798a96d8045421182f8cce1201b19578e03b434a8082501028000100009020babb9b67905ac500f4b8ff0f3e\
               79c1c03dbea9a34b222ab0000d7fe3b64bc46400e344519193830300fc9f49ea86a6a14040",
        length: 675,
        revision: REVISION,
    };

    /// One wire in the wide colour, without points. With this revision behind
    /// it the narrow form ends 16 bits too late, and yet reads the record to
    /// its last bit.
    const ENDS_TWICE: Lists = Lists {
        bits: "99dfd344062cd7980605edb8e1915cbe01496c1146a94560808250102800010000a4",
        length: 271,
        revision: (0x22D7_D866, -0x47A9, 0x56D2, [0x70, 0x13, 0x4E, 0x5D, 0x17, 0x23, 0xF0, 0xEA]),
    };

    /// Two wires and a silhouette with one, in the wide colours 256, 7 and 0.
    /// The narrow form ends 873 bits too early and finds an impossible number
    /// of materials there.
    const ENDS_IN_A_FAULT: Lists = Lists {
        bits: "935333332338d628033333333130260600cccccccccdacc480825020241c00010000409020000000000003e0fc000000\
               0000000440000000000000031000000000000001240000000000000059000000000000001a400120e038000002048100\
               00000000001f07e000000000000022000000000000001880000000000000092000000000000002c800000000000000d2\
               01012040000000000000f200000000000000428000000000000011a05332808120e00000000204810000000000001f07\
               e000000000000022000000000000001880000000000000092000000000000002c800000000000000d200",
        length: 1870,
        revision: REVISION,
    };

    /// No list of wires, and one silhouette with a wire in the wide colour. The
    /// narrow form ends 396 bits too early.
    const IN_A_SILHOUETTE: Lists = Lists {
        bits: "80862930b91c17a8047e06d3f70a45f601bd2bbe41e30f8480821012040000000000000f200000000000000428000000\
               000000011a0500000000000000081000000000000000812808120c0000800020681173919dffff0f87801e7025c81ca5\
               d6e01c93ffa95e06f8480402e4d49349b61e0029491f24e77d768050301805a3bce12000",
        length: 1050,
        revision: REVISION,
    };

    /// One wire of two points with a narrow colour in its long form. The wide
    /// form runs through as well, ends 223 bits too early and leaves the rest.
    const NARROW_AT_LENGTH: Lists = Lists {
        bits: "898d16eaf29077b8078031b4ae0245f2011d7d8659957f7b808250102800019021acc92a9221cf0700723481ffd822c0\
               40136794bf100c2fb001cd0500ae343bdc02d8517d9b9dbf090020f3a765ea9c894040",
        length: 659,
        revision: REVISION,
    };

    type Revision = (u32, i16, i16, [u8; 8]);

    const REVISION: Revision = (0x1A2B_3C4D, 0x5E6F, 0x7182, [0x93, 0xA4, 0xB5, 0xC6, 0xD7, 0xE8, 0xF9, 0x0A]);

    /// The lists of a record, from the mark of the point to the silhouettes,
    /// and the revision that stands behind them.
    struct Lists {
        bits: &'static str,
        length: usize,
        revision: Revision,
    }

    /// Bits as they stand in a record.
    type Bits = Vec<bool>;

    fn whole(bytes: &[u8]) -> Bits {
        (0..bytes.len() * 8).map(|at| bits(bytes, at, 1) == 1).collect()
    }

    fn code(text: &str) -> Bits {
        text.bytes().map(|bit| bit == b'1').collect()
    }

    impl Lists {
        fn part(&self) -> Bits {
            let digits: Vec<_> = self.bits.chars().map(|digit| digit.to_digit(16).unwrap() as u8).collect();
            let mut part = whole(&digits.chunks(2).map(|pair| pair[0] << 4 | pair[1]).collect::<Vec<_>>());
            assert!(part.split_off(self.length).iter().all(|bit| !bit) && part.len() == self.length);
            part
        }

        fn source(&self, says: &str) -> Source {
            Source { revision: self.revision, ..Source::new(says, self.part()) }
        }
    }

    // Lists in the usual forms, put together here.

    fn long(value: i32) -> Bits {
        match value {
            0 => code("10"),
            1..=255 => [code("01"), whole(&[value as u8])].concat(),
            _ => [code("00"), whole(&value.to_le_bytes())].concat(),
        }
    }

    fn point(place: [f64; 3]) -> Bits {
        place.iter().flat_map(|number| match number.to_bits() {
            0 => code("10"),
            _ => [code("00"), whole(&number.to_le_bytes())].concat(),
        }).collect()
    }

    /// A visible edge with this colour, given as its bits.
    fn edge(marker: i32, colour: &str, index: i32, points: &[[f64; 3]]) -> Bits {
        let points = [long(points.len() as i32), points.iter().flat_map(|place| point(*place)).collect()].concat();
        [whole(&[2]), long(marker), code(colour), long(index), points, code("0")].concat()
    }

    /// The colour 256 in the wide form, and in the narrow one.
    const WIDE: &str = "0000000000000000010000000000000000";
    const NARROW: &str = "11";

    const ENDS: [[f64; 3]; 2] = [[1.5, 2.5, 3.5], [4.5, 5.5, 6.5]];

    fn lists(wires: Option<&[Bits]>, silhouettes: &[Bits]) -> Bits {
        [
            code("1"), point([4550.1, -8200.3, 150.7]), long(ISOLINES),
            wires.map_or(code("0"), |wires| [code("1"), long(wires.len() as i32), wires.concat()].concat()),
            long(silhouettes.len() as i32), silhouettes.concat(),
        ].concat()
    }

    /// A silhouette for the second viewport, with these wires of its own.
    fn silhouette(wires: &[Bits]) -> Bits {
        let views = [[7.5, 8.5, 9.5], [0.0, 0.0, 2.0], [0.0, 2.0, 0.0]].map(point).concat();
        [code("001"), whole(&[2]), views, code("0"), code("1"), long(wires.len() as i32), wires.concat()].concat()
    }

    /// Wires in the narrow colours of a layer, of a block and of an index.
    fn narrow_lists() -> Bits {
        let wires = [edge(0, NARROW, 0, &ENDS), edge(-1, "10", 1, &ENDS), edge(7, "0100000111", 300, &[])];
        lists(Some(&wires), &[silhouette(&wires)])
    }

    /// Twelve wires in the wide colour over which the narrow form fails.
    fn wide_lists() -> Bits {
        lists(Some(&(0..12).map(|index| edge(0, WIDE, index, &[])).collect::<Vec<_>>()), &[])
    }

    // What either form makes of a record.

    #[derive(Clone, Debug, PartialEq)]
    struct Edge {
        kind: u8,
        marker: i32,
        colour: i32,
        index: i32,
        points: Vec<[u64; 3]>,
    }

    /// What stands behind the lists.
    #[derive(Clone, Debug, Default, PartialEq)]
    struct Behind {
        no_second_body: bool,
        second_body: bool,
        /// The two numbers of each material.
        materials: Vec<(i32, i32)>,
        revision: AcisRevision,
        isolines: (i16, i16),
    }

    #[derive(Clone, Debug, Default, PartialEq)]
    struct Reading {
        /// The record says that it has the lists.
        shown: bool,
        /// The length of the lists.
        part: usize,
        /// The bits of the record's own data that are left when all is read.
        left: usize,
        /// The references that it asks for and that the record does not have.
        lacking: usize,
        wires: Vec<Edge>,
        /// The wires of each silhouette.
        silhouettes: Vec<Vec<Edge>>,
        behind: Behind,
    }

    /// The place at which a reading fails, and the words for it.
    #[derive(Clone, Debug, PartialEq)]
    enum Fault {
        InTheLists(String),
        BehindThem(String),
    }

    struct Steps<'a> {
        bits: &'a [bool],
        at: usize,
        /// The bits of the references behind those that all entities have: a
        /// count can stand for one of them each.
        references: usize,
    }

    type Step<T> = Result<T, String>;

    impl<'a> Steps<'a> {
        fn take(&mut self, count: usize) -> Step<&'a [bool]> {
            let taken = self.bits.get(self.at..self.at + count).ok_or("behind the end of the record")?;
            self.at += count;
            Ok(taken)
        }

        fn mark(&mut self) -> Step<bool> {
            Ok(self.take(1)?[0])
        }

        fn bytes<const N: usize>(&mut self) -> Step<[u8; N]> {
            let taken = self.take(8 * N)?;
            Ok(std::array::from_fn(|at| taken[8 * at..][..8].iter().fold(0, |value, bit| value << 1 | u8::from(*bit))))
        }

        fn long(&mut self) -> Step<i32> {
            Ok(match self.take(2)? {
                [false, false] => i32::from_le_bytes(self.bytes()?),
                [false, true] => i32::from(self.bytes::<1>()?[0]),
                _ => 0,
            })
        }

        fn short(&mut self) -> Step<i16> {
            Ok(match self.take(2)? {
                [false, false] => i16::from_le_bytes(self.bytes()?),
                [false, true] => i16::from(self.bytes::<1>()?[0]),
                [true, false] => 0,
                _ => 256,
            })
        }

        fn double(&mut self) -> Step<u64> {
            Ok(match self.take(2)? {
                [false, false] => u64::from_le_bytes(self.bytes()?),
                [false, true] => 1f64.to_bits(),
                _ => 0,
            })
        }

        fn point(&mut self) -> Step<[u64; 3]> {
            Ok([self.double()?, self.double()?, self.double()?])
        }

        fn count(&mut self) -> Step<usize> {
            let count = self.long()?;
            let left = self.bits.len() - self.at + self.references;
            // The library says it so.
            usize::try_from(count).ok().filter(|count| *count <= left)
                .ok_or_else(|| format!("Invalid DWG array count {count}: {left} record bits remain"))
        }

        fn edges(&mut self, wide: bool) -> Step<Vec<Edge>> {
            (0..self.count()?).map(|_| {
                let ([kind], marker) = (self.bytes()?, self.long()?);
                let colour = if wide { self.long()? } else { i32::from(self.short()?) };
                let index = self.long()?;
                let points = (0..self.count()?).map(|_| self.point()).collect::<Step<_>>()?;
                if self.mark()? {
                    for _ in 0..4 { self.point()?; }
                    self.double()?;
                    self.take(3)?;
                }
                Ok(Edge { kind, marker, colour, index, points })
            }).collect()
        }

        /// Whether a second body is there that can be told.
        fn second_body(&mut self) -> Step<bool> {
            let start = self.at;
            if self.bits.len() - start < 11 { return Ok(false); }
            self.take(1)?;
            let form = self.short()?;
            if form == 2 {
                let rest: Vec<u8> = self.bits[self.at..].as_chunks::<8>().0.iter()
                    .map(|byte| byte.iter().fold(0, |value, bit| value << 1 | u8::from(*bit))).collect();
                if let Ok((_, length)) = SabReader::read_with_consumed(&rest) {
                    self.at += 8 * length;
                    return Ok(true);
                }
            }
            assert_ne!(form, 1, "no source is read as one with a second body of text");
            self.at = start;
            Ok(false)
        }

        /// From the mark that the lists are there to the silhouettes.
        fn lists(&mut self, wide: bool, reading: &mut Reading) -> Step<()> {
            reading.shown = self.mark()?;
            if !reading.shown { return Ok(()); }
            if self.mark()? { self.point()?; }
            self.long()?;
            if self.mark()? { reading.wires = self.edges(wide)?; }
            for _ in 0..self.count()? {
                let length = self.take(3)?.iter().fold(0, |value, bit| value << 1 | usize::from(*bit));
                self.take(8 * length)?;
                for _ in 0..3 { self.point()?; }
                self.take(1)?;
                reading.silhouettes.push(if self.mark()? { self.edges(wide)? } else { Vec::new() });
            }
            reading.part = self.at - 1;
            Ok(())
        }

        fn behind(&mut self, record: &Record, shown: bool) -> Step<Behind> {
            let mut behind = Behind::default();
            if shown {
                behind.no_second_body = self.mark()?;
                if !behind.no_second_body { behind.second_body = self.second_body()?; }
            }
            let materials = if record.version >= AC1021 { self.count()? } else { 0 };
            behind.materials = (0..materials).map(|_| Ok((self.long()?, self.long()?))).collect::<Step<_>>()?;
            if record.version >= AC1027 {
                behind.revision = AcisRevision {
                    has_guid: self.mark()?,
                    major: self.long()?.cast_unsigned(),
                    minor1: self.short()?,
                    minor2: self.short()?,
                    bytes: self.bytes()?,
                    end_marker: self.long()?.cast_unsigned(),
                };
            }
            if matches!(record.kind, Some(Kind::Surface(_))) { behind.isolines = (self.short()?, self.short()?); }
            Ok(behind)
        }
    }

    /// The record read with the colour in one form, from the mark that the
    /// lists are there to the end of its own data. What a kind of surface has
    /// of its own behind its isolines is left.
    fn reading(record: &Record, wide: bool) -> Result<Reading, Fault> {
        let own = record.bits(record.mark..record.end);
        let mut steps = Steps { bits: &own, at: 0, references: record.open };
        let mut reading = Reading::default();
        steps.lists(wide, &mut reading).map_err(Fault::InTheLists)?;
        reading.behind = steps.behind(record, reading.shown).map_err(Fault::BehindThem)?;
        reading.left = own.len() - steps.at;
        let materials = reading.behind.materials.len();
        // A body's history is asked for only where a reference is left.
        let history = record.has_history() && (record.kind == Some(Kind::Solid) || materials < record.named || record.is_cut);
        reading.lacking = (materials + usize::from(history)).saturating_sub(record.named);
        Ok(reading)
    }

    // The records.

    struct Record {
        version: DxfVersion,
        /// `None` for a record of another kind.
        kind: Option<Kind>,
        data: Vec<u8>,
        /// The place of the mark that the lists are there: behind what all
        /// entities have and, before AC1027, behind the body.
        mark: usize,
        /// The end of the record's own data.
        end: usize,
        /// The begin and the end of the last reference. What fills the last
        /// byte follows.
        last: usize,
        meaning: usize,
        /// The length that the record states for its references.
        references: usize,
        /// The bits of the references behind those that all entities have, and
        /// how many these are.
        open: usize,
        named: usize,
        /// Behind the last one stands the begin of another.
        is_cut: bool,
    }

    impl Record {
        fn of(raw: &RawDrawing, handle: Handle) -> Self {
            let (code, mut reader) = raw.record(handle.value());
            raw.objects.read_common_entity_data(&mut reader, code);
            let kind = match (code, raw.classes.get(&code)) {
                (37, _) => Some(Kind::Region),
                (38, _) => Some(Kind::Solid),
                (39, _) => Some(Kind::Body),
                (_, Some((name, _))) => surface_named(name).map(Kind::Surface),
                _ => None,
            };
            if raw.version < AC1027 && kind.is_some() {
                assert!(!reader.read_bit(), "{handle:?} has a body");
                reader.read_bit();
                assert_eq!(reader.read_bit_short(), 2, "{handle:?} has a body of bytes");
                let rest = reader.clone().read_bytes(reader.remaining_bytes());
                let (_, length) = SabReader::read_with_consumed(&rest).unwrap();
                reader.read_bytes(length);
            }
            let mark = reader.position_in_bits() as usize;
            let open = reader.handle_remaining_bits() as usize;
            let bytes = reader.raw_merged_data().len();
            let place = |reader: &DwgMergedReader| bytes * 8 - reader.handle_remaining_bits() as usize;
            let (mut named, mut last) = (0, 0);
            let mut is_cut = false;
            while reader.handle_remaining_bits() >= 8 {
                let length = bits(&reader.raw_merged_data(), place(&reader) + 4, 4) as i64;
                is_cut = reader.handle_remaining_bits() < 8 + 8 * length;
                if is_cut { break; }
                last = place(&reader);
                reader.read_handle();
                named += 1;
            }
            reader.check_error().unwrap();
            let data = reader.raw_merged_data();
            let references = if raw.version >= AC1024 {
                reader.get_handle_bits() as usize
            } else {
                data.len() * 8 - bytes_at(&data, stated_end(&data))
            };
            let mut end = data.len() * 8 - references;
            if raw.version >= AC1021 {
                // The bit before the references says whether texts stand there.
                end -= 1;
                assert_eq!(bits(&data, end, 1), 0, "{handle:?} has no texts");
            }
            let meaning = place(&reader);
            Self { version: raw.version, kind, data, mark, end, last, meaning, references, open, named, is_cut }
        }

        /// From AC1021 on a solid has a reference for its history, and before
        /// AC1027 a body has one too.
        fn has_history(&self) -> bool {
            match self.kind {
                Some(Kind::Solid) => self.version >= AC1021,
                Some(Kind::Body) => (AC1021..AC1027).contains(&self.version),
                _ => false,
            }
        }

        fn bits(&self, place: std::ops::Range<usize>) -> Bits {
            place.map(|at| bits(&self.data, at, 1) == 1).collect()
        }
    }

    fn surface_named(name: &str) -> Option<SurfaceKind> {
        Some(match name {
            "SURFACE" => SurfaceKind::Generic,
            "PLANESURFACE" => SurfaceKind::Plane,
            "EXTRUDEDSURFACE" => SurfaceKind::Extruded,
            "LOFTEDSURFACE" => SurfaceKind::Lofted,
            "REVOLVEDSURFACE" => SurfaceKind::Revolved,
            "SWEPTSURFACE" => SurfaceKind::Swept,
            "NURBSURFACE" => SurfaceKind::Nurb,
            _ => return None,
        })
    }

    /// Before AC1024 a record says itself where its references begin, in four
    /// bytes behind the number of its type. This is their place.
    fn stated_end(data: &[u8]) -> usize {
        match bits(data, 0, 2) {
            0 => 18,
            1 => 10,
            _ => 2,
        }
    }

    fn bytes_at(data: &[u8], place: usize) -> usize {
        u32::from_le_bytes(std::array::from_fn(|at| bits(data, place + 8 * at, 8) as u8)) as usize
    }

    /// Other bits in the place of a record's from one place to another.
    fn replace(file: &mut Vec<u8>, handle: Handle, place: std::ops::Range<usize>, by: &[bool]) {
        let raw = RawDrawing::read(file);
        let record = Record::of(&raw, handle);
        let mut body = [record.bits(0..place.start), by.to_vec(), record.bits(place.end..record.meaning)].concat();
        let mut references = record.references - (record.data.len() * 8 - record.meaning);
        if place.start > record.end { references = references - place.len() + by.len(); }
        while body.len() % 8 != 0 {
            body.push(true);
            references += 1;
        }
        let mut body: Vec<_> = body.chunks(8).map(|byte| byte.iter().fold(0, |value, bit| value << 1 | u8::from(*bit))).collect();
        let mut framed = DwgBitWriter::new(raw.dwg_version(), raw.version);
        framed.write_modular_short(body.len());
        if raw.version >= AC1024 {
            framed.write_modular_char(references);
        } else {
            let begin = u32::try_from(body.len() * 8 - references).unwrap();
            let place = stated_end(&body);
            set_bits(&mut body, place, 32, u64::from(begin.swap_bytes()));
        }
        framed.write_bytes(&body);
        framed.write_bytes(&[0; 2]);
        let mut framed = framed.into_bytes();
        close_record(&mut framed);
        put_record(file, handle.value(), &framed);
    }

    /// What a drawing is made from.
    #[derive(Clone)]
    struct Source {
        says: String,
        /// The lists, or `None` for a record that says that it has none.
        part: Option<Bits>,
        /// The form of the colours in the lists.
        wide: bool,
        revision: Revision,
        /// A second body, and a material, behind the lists.
        more: bool,
        /// A material without a reference of its own.
        alone: bool,
        /// A solid or a body without the slot for its history.
        no_history: bool,
        /// The begin of a reference behind the last one.
        is_cut: bool,
        /// Bits behind all that is known of the record's own data.
        unknown: usize,
    }

    impl Source {
        fn new(says: &str, part: Bits) -> Self {
            Self { says: says.into(), part: Some(part), wide: true, revision: REVISION, more: false, alone: false, no_history: false, is_cut: false, unknown: 0 }
        }

        fn with_more(self) -> Self {
            Self { says: format!("{}, with a second body and a material", self.says), more: true, ..self }
        }

        fn with_a_material_alone(self) -> Self {
            Self { says: format!("{}, with a material that has no reference", self.says), alone: true, ..self }
        }

        fn without_history(self) -> Self {
            Self { says: format!("{}, without the reference for the history", self.says), no_history: true, ..self }
        }

        fn with_the_begin_of_a_reference(self) -> Self {
            Self { says: format!("{}, with the begin of a reference behind the last", self.says), is_cut: true, ..self }
        }

        /// Of lists that only the narrow form reads rightly.
        fn in_narrow_form(self) -> Self {
            Self { wide: false, ..self }
        }

        fn with_unknown(self, count: usize) -> Self {
            Self { says: format!("{}, with {count} bits more", self.says), unknown: count, ..self }
        }

        /// A drawing of a line, of a solid that nothing is wrong with, and of
        /// an entity with this record.
        fn drawing(&self, version: DxfVersion, kind: Kind) -> Drawing {
            let mut doc = CadDocument::with_version(version);
            let line = doc.add_entity(EntityType::Line(Line::from_points(Vector3::ZERO, Vector3::UNIT_X))).unwrap();
            let sound = doc.add_entity(entity(Kind::Solid, 0.0)).unwrap();
            let mut entity = entity(kind, 1.0);
            let (data, ..) = parts_of(&mut entity);
            data.wireframe_data_present = self.part.is_some();
            let (major, minor1, minor2, bytes) = self.revision;
            data.revision = AcisRevision { has_guid: true, major, minor1, minor2, bytes, end_marker: 0 };
            if self.more {
                let second = SabWriter::write(&build_box([400.0, 2.0, 3.0], 1.5, 2.5, 3.5));
                data.extra_acis_data = Some(Box::new(AcisData::from_sab(second)));
                data.materials = vec![AcisMaterial { array_index: 3, absolute_reference: 5, material_handle: Some(sound) }];
            }
            // Behind a material the history names something else. The slot of
            // any other solid is empty.
            if self.more || self.alone {
                if let EntityType::Solid3D(solid) = &mut entity { solid.history_handle = Some(line); }
            }
            let handle = doc.add_entity(entity).unwrap();
            let mut file = write(&doc);
            let place = |file: &[u8]| Record::of(&RawDrawing::read(file), handle);
            let own = reading(&place(&file), true).unwrap().left;
            if let Some(part) = &self.part {
                // The library writes neither point nor wire nor silhouette.
                let short = [code("0"), long(ISOLINES), code("1"), long(0), long(0)].concat();
                let start = place(&file).mark + 1;
                assert!(place(&file).bits(start..start + short.len()) == short, "{}: the lists as the library writes them", self.says);
                replace(&mut file, handle, start..start + short.len(), part);
                if self.alone {
                    let count = start + part.len() + 1;
                    assert!(place(&file).bits(count - 1..count + 2) == code("110"), "{}: no second body, no material", self.says);
                    replace(&mut file, handle, count..count + 2, &[long(1), long(3), long(5)].concat());
                }
            }
            let end = place(&file).end;
            replace(&mut file, handle, end..end, &(0..self.unknown).map(|at| at % 3 != 1).collect::<Vec<_>>());
            if self.no_history {
                let record = place(&file);
                assert!(record.has_history() && record.named == 1, "{}: the last reference is the history's", self.says);
                replace(&mut file, handle, record.last..record.meaning, &[]);
            }
            if self.is_cut {
                let record = place(&file);
                assert!(record.has_history() && record.named == 1, "{}: the last reference is the history's", self.says);
                // The same kind of reference twice, the second without its number.
                let two = [0x41, u8::try_from(line.value()).unwrap(), 0x41];
                replace(&mut file, handle, record.last..record.meaning, &whole(&two));
                assert!(place(&file).is_cut, "{}: the begin of a reference", self.says);
            }
            let name = format!("{version:?}, {kind:?}, {}", self.says);
            let part = self.part.as_ref().map_or(0, Vec::len);
            let Self { wide, more, alone, no_history, unknown, .. } = *self;
            let drawing = Drawing { name, file, handle, line, sound, part, wide, more, alone, no_history, own, unknown };
            drawing.show(kind);
            drawing
        }
    }

    struct Drawing {
        name: String,
        file: Vec<u8>,
        handle: Handle,
        /// The line, which a solid or a body names as its history.
        line: Handle,
        /// The other solid.
        sound: Handle,
        part: usize,
        wide: bool,
        more: bool,
        alone: bool,
        no_history: bool,
        /// The bits that its kind of surface has behind the isolines.
        own: usize,
        unknown: usize,
    }

    /// The two ways of reading.
    const WAYS: [&str; 2] = ["as stored", "in the ordinary way"];

    impl Drawing {
        fn record(&self) -> Record {
            Record::of(&RawDrawing::read(&self.file), self.handle)
        }

        /// The record is of its kind, its lists are as long as those that it
        /// was given, and a reading to the end of them leaves the unknown bits.
        fn show(&self, kind: Kind) {
            let record = self.record();
            assert_eq!(record.kind, Some(kind), "{}", self.name);
            let history = usize::from(record.has_history() && !self.no_history);
            assert_eq!(record.named, history + usize::from(self.more), "{}", self.name);
            let right = self.right();
            // A body needs no such slot.
            let lacking = usize::from(self.alone) + usize::from(self.no_history && kind == Kind::Solid);
            assert_eq!((right.part, right.left, right.lacking), (self.part, self.own + self.unknown, lacking), "{}", self.name);
            let plain = !matches!(kind, Kind::Surface(of) if !matches!(of, SurfaceKind::Generic | SurfaceKind::Plane));
            assert_eq!(self.own == 0, plain, "{}: {} bits of its own", self.name, self.own);
        }

        /// The reading in the form in which the lists are stored.
        fn right(&self) -> Reading {
            reading(&self.record(), self.wide).unwrap_or_else(|fault| panic!("{}: {fault:?}", self.name))
        }

        /// What the narrow form makes of the record, and the wide one.
        fn readings(&self) -> [Result<Reading, Fault>; 2] {
            [false, true].map(|wide| reading(&self.record(), wide))
        }

        /// The reading that stands for this record. The narrow form gives way
        /// to a wide one that ends exactly, or where it fails in the lists.
        fn standing(&self) -> Reading {
            let [narrow, wide] = self.readings();
            match (narrow, wide) {
                (Ok(narrow), _) if (narrow.left, narrow.lacking) == (0, 0) => narrow,
                (_, Ok(wide)) if (wide.left, wide.lacking) == (0, 0) => wide,
                (Ok(standing), _) | (Err(Fault::InTheLists(_)), Ok(standing)) if standing.lacking == 0 => standing,
                faults => panic!("{}: no reading stands: {faults:?}", self.name),
            }
        }

        fn read(&self, way: &str) -> Result<CadDocument, String> {
            let read = if way == WAYS[0] {
                read_as_stored(&self.file, ReadMode::Ordinary)
            } else {
                DwgReader::from_stream(Cursor::new(self.file.as_slice())).read()
            };
            read.map_err(|error| error.to_string())
        }

        /// What of the wires that a read gives, and of what stands behind the
        /// lists, is not as in `right`.
        fn other_values(&self, way: &str, right: &Reading) -> Result<CadDocument, String> {
            let name = format!("{}, read {way}", self.name);
            let document = self.read(way).map_err(|error| format!("{name}: refused: {error}"))?;
            let mut entity = document.get_entity(self.handle).unwrap().clone();
            let (_, wires, silhouettes) = parts_of(&mut entity);
            let found: Vec<_> = std::iter::once(&*wires).chain(silhouettes.iter().map(|outline| &outline.wires))
                .map(|wires| wires.iter().map(values_of).collect::<Vec<_>>()).collect();
            let expected: Vec<_> = std::iter::once(&right.wires).chain(&right.silhouettes)
                .map(|edges| edges.iter().map(Edge::values).collect::<Vec<_>>()).collect();
            if found != expected { return Err(format!("{name}: the lists are {found:?} for {expected:?}")); }
            let behind = behind_of(&mut entity);
            if behind != right.behind { return Err(format!("{name}: behind the lists stands {behind:?} for {:?}", right.behind)); }
            Ok(document)
        }

        /// What is not as in the reading that stands, or that another history
        /// than this is read.
        fn other_history(&self, way: &str, right: Option<Handle>) -> Option<String> {
            let document = match self.other_values(way, &self.standing()) {
                Ok(document) => document,
                Err(wrong) => return Some(wrong),
            };
            let history = match document.get_entity(self.handle) {
                Some(EntityType::Solid3D(solid)) => solid.history_handle,
                Some(EntityType::Body(body)) => body.history_handle,
                other => panic!("{}: no entity with a history: {other:?}", self.name),
            };
            (history != right).then(|| format!("{}, read {way}: the history is {history:?} for {right:?}", self.name))
        }

        /// What of the values is not as in `right`, and what of a save stands
        /// otherwise behind the lists.
        fn wrong(&self, way: &str, right: &Reading) -> Option<String> {
            let name = format!("{}, read {way}", self.name);
            let document = match self.other_values(way, right) {
                Ok(document) => document,
                Err(wrong) => return Some(wrong),
            };
            let source = self.record();
            let behind = source.bits(source.mark + 1 + self.part..source.meaning);
            let written = Record::of(&RawDrawing::read(&write(&document)), self.handle);
            let start = written.meaning.checked_sub(behind.len());
            let back = start.map_or(Vec::new(), |start| written.bits(start..written.meaning));
            let first = (0..behind.len()).find(|at| back.get(*at) != behind.get(*at));
            first.map(|at| format!("{name}: bit {at} of the {} behind the lists is written otherwise", behind.len()))
        }

        /// What is wrong of a drawing that both ways of reading have to refuse
        /// with the record's handle and this older fault.
        fn not_refused_with(&self, fault: &str) -> Vec<String> {
            let place = format!("at handle {:#X},", self.handle.value());
            WAYS.into_iter().filter_map(|way| match self.read(way) {
                Err(error) if error.ends_with(fault) && error.contains(&place) => None,
                Err(error) => Some(format!("{}, read {way}: refused without {fault:?}: {error}", self.name)),
                Ok(_) => Some(format!("{}, read {way}: the read did not refuse", self.name)),
            }).collect()
        }

        /// What is wrong of a drawing that has to be refused as it is stored,
        /// with the record's handle and with these words at the end.
        fn not_refused(&self, words: &str) -> Option<String> {
            match self.read(WAYS[0]) {
                Ok(_) => Some(format!("{}: the read did not refuse", self.name)),
                Err(error) => {
                    let names = |handle: Handle| error.contains(&format!("at handle {:#X},", handle.value()));
                    (!error.ends_with(words) || !names(self.handle) || names(self.sound))
                        .then(|| format!("{}: refused without {words:?} for {:?}: {error}", self.name, self.handle))
                }
            }
        }
    }

    /// A wire's kind, marker, colour and index, and the bits of its points.
    type Values = (u8, i32, Color, i32, Vec<[u64; 3]>);

    fn values_of(wire: &Wire) -> Values {
        let points = wire.points.iter().map(|place| [place.x, place.y, place.z].map(f64::to_bits)).collect();
        (wire.wire_type as u8, wire.selection_marker, wire.color, wire.acis_index, points)
    }

    impl Edge {
        fn values(&self) -> Values {
            let colour = match self.colour {
                0 => Color::ByBlock,
                256 => Color::ByLayer,
                index => Color::Index(u8::try_from(index).unwrap()),
            };
            (self.kind, self.marker, colour, self.index, self.points.clone())
        }
    }

    /// The body with what stands beside it, the wires and the silhouettes.
    fn parts_of(entity: &mut EntityType) -> (&mut AcisData, &mut Vec<Wire>, &mut Vec<Silhouette>) {
        macro_rules! parts {
            ($entity:expr) => { (&mut $entity.acis_data, &mut $entity.wires, &mut $entity.silhouettes) };
        }
        match entity {
            EntityType::Solid3D(entity) => parts!(entity),
            EntityType::Region(entity) => parts!(entity),
            EntityType::Body(entity) => parts!(entity),
            EntityType::Surface(entity) => parts!(entity),
            other => panic!("no entity with a body: {other:?}"),
        }
    }

    fn behind_of(entity: &mut EntityType) -> Behind {
        let isolines = if let EntityType::Surface(surface) = &*entity { (surface.u_isolines, surface.v_isolines) } else { (0, 0) };
        let (data, ..) = parts_of(entity);
        Behind {
            no_second_body: data.acis_empty_bit,
            second_body: data.extra_acis_data.is_some(),
            materials: data.materials.iter().map(|material| (material.array_index, material.absolute_reference)).collect(),
            revision: data.revision.clone(),
            isolines,
        }
    }

    fn circle(height: f64, radius: f64) -> EmbeddedEntity {
        EmbeddedEntity::Circle(Circle::from_center_radius(Vector3::new(3.0, 0.0, height), radius))
    }

    /// A surface with something in what its kind has of its own. A loft has no
    /// profiles here, since a save would lay a copy of them beside it.
    fn surface(kind: SurfaceKind) -> Surface {
        let mut surface = Surface::new(kind);
        match &mut surface.surface_data {
            SurfaceData::Extruded { sweep_entity, sweep_vector, .. } => {
                *sweep_entity = Some(circle(0.0, 2.0));
                *sweep_vector = Vector3::new(0.0, 0.0, 7.0);
            }
            SurfaceData::Revolved { revolve_entity, revolve_angle, .. } => {
                *revolve_entity = Some(circle(0.0, 2.0));
                *revolve_angle = 1.25;
            }
            SurfaceData::Swept { sweep_entity, path_entity, .. } => {
                *sweep_entity = Some(circle(0.0, 2.0));
                *path_entity = Some(circle(5.0, 40.0));
            }
            SurfaceData::Nurb { u_vector1, v_vector2, .. } => {
                *u_vector1 = Vector3::new(1.5, 2.5, 3.5);
                *v_vector2 = Vector3::new(4.5, 5.5, 6.5);
            }
            SurfaceData::Generic | SurfaceData::Plane { .. } | SurfaceData::Lofted { .. } => {}
        }
        surface
    }

    fn entity(kind: Kind, at: f64) -> EntityType {
        let body = build_box([10.0 * at + 1.0, 2.0, 3.0], 2.0, 3.0, 4.0).to_sat_string();
        let mut entity = match kind {
            Kind::Solid => EntityType::Solid3D(Solid3D::from_sat(&body)),
            Kind::Region => EntityType::Region(Region::from_sat(&body)),
            Kind::Body => EntityType::Body(Body::from_sat(&body)),
            Kind::Surface(kind) => {
                let mut surface = surface(kind);
                surface.acis_data = AcisData::from_sat(&body);
                (surface.u_isolines, surface.v_isolines) = (7, 13);
                EntityType::Surface(Box::new(surface))
            }
        };
        let (data, ..) = parts_of(&mut entity);
        data.wireframe_data_present = true;
        data.wireframe_isolines = ISOLINES;
        data.wireframe_isoline_present = true;
        entity
    }

    fn drawings_of(kinds: &[Kind], sources: &[Source]) -> Vec<Drawing> {
        VERSIONS.into_iter().flat_map(|version| kinds.iter().map(move |kind| (version, *kind)))
            .flat_map(|(version, kind)| sources.iter().map(move |source| source.drawing(version, kind))).collect()
    }

    fn drawings(sources: &[Source]) -> Vec<Drawing> {
        drawings_of(&KINDS, sources)
    }

    /// The same of the seven kinds of surface.
    fn surfaces(sources: &[Source]) -> Vec<Drawing> {
        drawings_of(&SURFACES.map(Kind::Surface), sources)
    }

    fn assert_none_wrong(wrong: impl Iterator<Item = String>) {
        let wrong: Vec<_> = wrong.collect();
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// Both ways of reading give the wires of this reading and the save writes
    /// what stands behind them as the source has it.
    fn wrong_of(drawings: &[Drawing], right: impl Fn(&Drawing) -> Reading) -> Vec<String> {
        drawings.iter().flat_map(|drawing| {
            let right = right(drawing);
            WAYS.into_iter().filter_map(|way| drawing.wrong(way, &right)).collect::<Vec<_>>()
        }).collect()
    }

    // The regressions.

    #[test]
    fn a_record_that_the_narrow_colour_ends_too_early_is_read_with_the_wide_one() {
        let source = ENDS_EARLY.source("a wide colour that ends early in the narrow form");
        let drawings = drawings(&[source.clone(), source.with_more()]);
        assert_none_wrong(wrong_of(&drawings, |drawing| {
            let [narrow, wide] = drawing.readings().map(Result::unwrap);
            assert_eq!((narrow.part, narrow.wires[0].points.len()), (508, 0), "{}", drawing.name);
            assert!(narrow.left > 0 && wide.left == 0 && wide.wires[0].points.len() == 2, "{}", drawing.name);
            wide
        }).into_iter());
    }

    #[test]
    fn a_record_that_the_narrow_colour_ends_in_a_fault_is_read_with_the_wide_one() {
        let source = ENDS_IN_A_FAULT.source("wide colours that end in a fault in the narrow form");
        assert_none_wrong(wrong_of(&drawings(&[source]), |drawing| {
            let [narrow, wide] = drawing.readings();
            assert!(matches!(narrow, Err(Fault::BehindThem(fault)) if fault.starts_with(IMPOSSIBLE)), "{}", drawing.name);
            let wide = wide.unwrap();
            assert_eq!((wide.left, wide.wires.len(), wide.silhouettes.len()), (0, 2, 1), "{}", drawing.name);
            wide
        }).into_iter());
    }

    #[test]
    fn a_record_whose_only_wire_is_in_a_silhouette_is_read_with_the_wide_colour() {
        let source = IN_A_SILHOUETTE.source("a wide colour in a silhouette alone");
        assert_none_wrong(wrong_of(&drawings(&[source.clone(), source.with_more()]), |drawing| {
            let [narrow, wide] = drawing.readings().map(Result::unwrap);
            assert!(narrow.left > 0 && narrow.part < wide.part && wide.left == 0, "{}", drawing.name);
            assert!(wide.wires.is_empty() && wide.silhouettes[0].len() == 1, "{}", drawing.name);
            wide
        }).into_iter());
    }

    /// What such a kind has of its own is read before the end is asked for.
    #[test]
    fn a_surface_of_any_kind_that_the_narrow_colour_ends_too_early_is_read_with_the_wide_one() {
        let source = ENDS_EARLY.source("a wide colour that ends early in the narrow form");
        assert_none_wrong(wrong_of(&surfaces(&[source]), |drawing| {
            assert!(!matches!(drawing.readings(), [Err(Fault::InTheLists(_)), _]), "{}", drawing.name);
            drawing.right()
        }).into_iter());
    }

    /// The formats before that of 2013 have the two forms as well. What was
    /// read is looked at, since a save copies the bytes of such a record. The
    /// solid's slot for its history is empty, and the body has none.
    #[test]
    fn a_record_of_an_older_format_that_the_narrow_colour_ends_too_early_is_read_with_the_wide_one() {
        let source = ENDS_EARLY.source("a wide colour that ends early in the narrow form");
        let mut drawings: Vec<_> = OLDER.into_iter().map(|version| source.drawing(version, Kind::Solid)).collect();
        let source = source.without_history();
        drawings.extend([AC1021, AC1024].map(|version| source.drawing(version, Kind::Body)));
        assert_none_wrong(drawings.iter().flat_map(|drawing| {
            let [narrow, wide] = drawing.readings().map(Result::unwrap);
            assert_eq!((narrow.part, narrow.left, wide.left), (508, 167, 0), "{}", drawing.name);
            assert_eq!(drawing.standing(), wide, "{}", drawing.name);
            WAYS.into_iter().filter_map(|way| drawing.other_history(way, None)).collect::<Vec<_>>()
        }));
    }

    #[test]
    fn a_record_that_ends_in_both_forms_after_unlike_lists_is_refused_by_name() {
        let source = ENDS_TWICE.source("a wide colour that ends in either form");
        assert_none_wrong(drawings(&[source]).iter().filter_map(|drawing| {
            let [narrow, wide] = drawing.readings().map(Result::unwrap);
            assert_eq!([(narrow.part, narrow.left), (wide.part, wide.left)], [(287, 0), (271, 0)], "{}", drawing.name);
            drawing.not_refused(IN_TWO_WAYS)
        }));
    }

    const UNKNOWN: [usize; 4] = [1, 7, 8, 33];

    /// Records with bits that neither form uses.
    fn unfinished() -> Vec<Drawing> {
        drawings(&UNKNOWN.into_iter().flat_map(|count| [
            Source::new("narrow colours", narrow_lists()), Source::new("wide colours", wide_lists()),
            Source::new("no wires", lists(None, &[])), Source::new("narrow colours", narrow_lists()).with_more(),
        ].map(|source| source.with_unknown(count))).collect::<Vec<_>>())
    }

    #[test]
    fn a_record_with_bits_that_neither_form_uses_is_refused_by_name() {
        assert_none_wrong(unfinished().iter().filter_map(|drawing| {
            // One form fails over the wide colours, and no form leaves less.
            let left: Vec<_> = drawing.readings().into_iter().flatten().map(|reading| reading.left).collect();
            assert!(!left.is_empty() && left.iter().all(|left| *left == drawing.unknown), "{}: {left:?}", drawing.name);
            drawing.not_refused(&format!("{NOT_TO_THE_END} {} bits are left", drawing.unknown))
        }));
    }

    #[test]
    fn a_surface_of_any_kind_with_a_bit_more_is_refused_by_name() {
        let sources = [Source::new("narrow colours", narrow_lists()), Source::new("no wires", lists(None, &[]))];
        assert_none_wrong(surfaces(&sources.map(|source| source.with_unknown(1))).iter().filter_map(|drawing| {
            drawing.not_refused(&format!("{NOT_TO_THE_END} 1 bits are left"))
        }));
    }

    /// Neither form ends such a record, and the narrow one did not fail in the
    /// lists: it stands, and the number is of what it leaves.
    fn ends_early_with_a_bit_more() -> Vec<Drawing> {
        drawings(&[ENDS_EARLY.source("a wide colour that ends early in the narrow form").with_unknown(1)])
    }

    #[test]
    fn the_bits_that_are_left_are_counted_by_the_form_that_stands() {
        assert_none_wrong(ends_early_with_a_bit_more().iter().filter_map(|drawing| {
            let [narrow, wide] = drawing.readings().map(Result::unwrap);
            assert!(narrow.left > 100 && wide.left == 1 && drawing.standing() == narrow, "{}", drawing.name);
            drawing.not_refused(&format!("{NOT_TO_THE_END} {} bits are left", narrow.left))
        }));
    }

    /// The wide form ends the record's data and takes the reference for the
    /// history as that of a material: then none is left for the history, and
    /// it does not end such a record. The narrow one leaves 219 bits.
    fn without_a_material_reference() -> Vec<Drawing> {
        let source = ENDS_EARLY.source("a wide colour that ends early in the narrow form").with_a_material_alone();
        let drawings = drawings_of(&[Kind::Solid], &[source]);
        for drawing in &drawings {
            let [narrow, wide] = drawing.readings().map(Result::unwrap);
            assert_eq!([(narrow.left, narrow.lacking), (wide.left, wide.lacking)], [(219, 0), (0, 1)], "{}", drawing.name);
            assert_eq!(drawing.standing(), narrow, "{}", drawing.name);
        }
        drawings
    }

    #[test]
    fn a_reading_that_leaves_no_reference_for_the_history_does_not_end_the_record() {
        assert_none_wrong(without_a_material_reference().iter().filter_map(|drawing| {
            drawing.not_refused(&format!("{NOT_TO_THE_END} 219 bits are left"))
        }));
    }

    // Controls: what is read as before.

    #[test]
    fn control_the_ordinary_read_keeps_the_history_that_the_wide_form_takes_for_a_material() {
        assert_none_wrong(without_a_material_reference().iter().filter_map(|drawing| drawing.other_history(WAYS[1], Some(drawing.line))));
    }

    /// A body asks for its history where a reference is left. Behind the wide
    /// reading's material only the begin of one is, and so that form does not
    /// end such a record either. No such format is held to its end.
    #[test]
    fn control_an_older_body_keeps_the_history_that_the_wide_form_takes_for_a_material() {
        let source = ENDS_EARLY.source("a wide colour that ends early in the narrow form")
            .with_a_material_alone().with_the_begin_of_a_reference();
        assert_none_wrong([AC1021, AC1024].into_iter().flat_map(|version| {
            let drawing = source.drawing(version, Kind::Body);
            let [narrow, wide] = drawing.readings().map(Result::unwrap);
            assert_eq!([(narrow.left, narrow.lacking), (wide.left, wide.lacking)], [(195, 0), (0, 1)], "{}", drawing.name);
            WAYS.into_iter().filter_map(|way| drawing.other_history(way, Some(drawing.line))).collect::<Vec<_>>()
        }));
    }

    /// Both forms end the record's data, and then a reference is missing: that
    /// is said as before, and not that there are two ways.
    #[test]
    fn control_a_missing_reference_is_told_before_the_two_ways() {
        let source = ENDS_TWICE.source("a wide colour that ends in either form").without_history();
        assert_none_wrong(drawings_of(&[Kind::Solid], &[source]).iter().flat_map(|drawing| {
            let [narrow, wide] = drawing.readings().map(Result::unwrap);
            assert_eq!([(narrow.left, narrow.lacking), (wide.left, wide.lacking)], [(0, 1); 2], "{}", drawing.name);
            let record = drawing.record();
            let fault = format!(
                "Truncated DWG stream at bit {}: requested 8 bits, {} remain", record.meaning, record.data.len() * 8 - record.meaning,
            );
            drawing.not_refused_with(&fault)
        }));
    }

    /// Of the records that the ordinary read has always read. It gives the
    /// values of the reading that stands, before and behind the end of the lists.
    #[test]
    fn control_the_ordinary_read_refuses_no_record_over_its_end() {
        let mut all = unfinished();
        all.extend(ends_early_with_a_bit_more());
        all.extend(drawings(&[ENDS_TWICE.source("a wide colour that ends in either form")]));
        assert_none_wrong(all.iter().filter_map(|drawing| drawing.other_values(WAYS[1], &drawing.standing()).err()));
    }

    /// The narrow form does not fail in the lists but behind them, and the wide
    /// one does not end such a record: the narrow one's fault stands.
    #[test]
    fn control_a_fault_behind_the_lists_stands_where_the_wide_colour_leaves_a_bit() {
        let source = ENDS_IN_A_FAULT.source("wide colours that end in a fault in the narrow form").with_unknown(1);
        assert_none_wrong(drawings(&[source]).iter().flat_map(|drawing| {
            let [narrow, wide] = drawing.readings();
            let Err(Fault::BehindThem(fault)) = narrow else { panic!("{}: {narrow:?}", drawing.name) };
            assert!(fault.starts_with(IMPOSSIBLE) && wide.unwrap().left == 1, "{}", drawing.name);
            drawing.not_refused_with(&fault)
        }));
    }

    /// The formats before that of 2013 hold the body in the record, and a record
    /// that nobody changed is written from its stored bytes.
    #[test]
    fn control_a_record_of_ac1024_is_not_held_to_its_end() {
        for kind in KINDS {
            let mut doc = CadDocument::with_version(AC1024);
            let handle = doc.add_entity(entity(kind, 1.0)).unwrap();
            let mut file = write(&doc);
            let end = Record::of(&RawDrawing::read(&file), handle).end;
            replace(&mut file, handle, end..end, &[true]);
            let source = Record::of(&RawDrawing::read(&file), handle);
            assert_eq!((source.kind, source.end), (Some(kind), end + 1));
            let document = read_as_stored(&file, ReadMode::Ordinary).unwrap_or_else(|error| panic!("{kind:?} with a bit more: {error}"));
            let [source, written] = [&file, &write(&document)].map(|file| record_bytes(file, handle.value()));
            assert!(source == written, "{kind:?} with a bit more: the record is another one");
        }
    }

    /// Either form ends such a record at the same bit, after the same lists,
    /// and gives other colours: it is no record that is read in two ways.
    #[test]
    fn control_a_record_with_narrow_colours_is_read_as_before() {
        let narrow = Source::new("narrow colours", narrow_lists());
        assert_none_wrong(wrong_of(&drawings(&[narrow.clone(), narrow.with_more()]), |drawing| {
            let [narrow, wide] = drawing.readings().map(Result::unwrap);
            assert_eq!([(narrow.part, narrow.left), (wide.part, wide.left)], [(drawing.part, 0); 2], "{}", drawing.name);
            let colours = |reading: &Reading| reading.wires.iter().map(|edge| edge.colour).collect::<Vec<_>>();
            assert_eq!((colours(&narrow), colours(&wide)), (vec![256, 0, 7], vec![0, 0, 7]), "{}", drawing.name);
            narrow
        }).into_iter());
    }

    /// Only the narrow form ends such a record. That the wide one runs through
    /// as well, and leaves bits, says nothing.
    #[test]
    fn control_a_narrow_colour_in_its_long_form_is_read_as_before() {
        let source = NARROW_AT_LENGTH.source("a narrow colour in its long form").in_narrow_form();
        assert_none_wrong(wrong_of(&drawings(&[source]), |drawing| {
            let [narrow, wide] = drawing.readings().map(Result::unwrap);
            assert_eq!((narrow.part, narrow.left, wide.part), (659, 0, 436), "{}", drawing.name);
            assert!(wide.left > 200, "{}", drawing.name);
            narrow
        }).into_iter());
    }

    /// Nor does it say anything that the wide one fails.
    #[test]
    fn control_a_narrow_colour_over_which_the_wide_form_fails_is_read_as_before() {
        let wires = [edge(0, "000000011100000000", 513, &[])];
        let source = Source::new("a narrow colour over which the wide form fails", lists(Some(&wires), &[])).in_narrow_form();
        assert_none_wrong(wrong_of(&drawings(&[source]), |drawing| {
            let [narrow, wide] = drawing.readings();
            let narrow = narrow.unwrap();
            assert_eq!((narrow.left, narrow.wires[0].colour, narrow.wires[0].index), (0, 7, 513), "{}", drawing.name);
            assert!(matches!(wide, Err(Fault::InTheLists(fault)) if fault.starts_with(IMPOSSIBLE)), "{}", drawing.name);
            narrow
        }).into_iter());
    }

    #[test]
    fn control_a_surface_of_any_kind_is_read_as_before() {
        let sources = [Source::new("narrow colours", narrow_lists()).in_narrow_form(), Source::new("no wires", lists(None, &[]))];
        assert_none_wrong(wrong_of(&surfaces(&sources), Drawing::right).into_iter());
    }

    #[test]
    fn control_a_record_whose_narrow_reading_fails_is_read_with_the_wide_colour_as_before() {
        let wide = Source::new("wide colours", wide_lists());
        assert_none_wrong(wrong_of(&drawings(&[wide.clone(), wide.with_more()]), |drawing| {
            let [narrow, wide] = drawing.readings();
            let wide = wide.unwrap();
            assert!(matches!(narrow, Err(Fault::InTheLists(_))) && wide.left == 0 && wide.wires.len() == 12, "{}", drawing.name);
            wide
        }).into_iter());
    }

    #[test]
    fn control_a_record_without_a_wire_is_read_as_before() {
        let sources = [
            Source::new("an empty list", lists(Some(&[]), &[])), Source::new("no list", lists(None, &[])),
            Source::new("a silhouette without wires", lists(None, &[silhouette(&[])])),
            Source { part: None, ..Source::new("nothing that shows the shape", Vec::new()) },
        ];
        assert_none_wrong(wrong_of(&drawings(&sources), |drawing| {
            let [narrow, wide] = drawing.readings().map(Result::unwrap);
            assert_eq!((&narrow, narrow.left), (&wide, 0), "{}", drawing.name);
            narrow
        }).into_iter());
    }

    /// The name under which a save lays a copy of a loft's profiles beside it.
    const COPY: &str = "CADCODEC_LOFT_CURVES_V1";

    fn names_beside(file: &[u8], loft: Handle) -> (u64, BTreeMap<String, u64>) {
        let raw = RawDrawing::read(file);
        let (code, mut reader) = raw.record(loft.value());
        let dictionary = raw.objects.read_common_entity_data(&mut reader, code).xdictionary_handle.unwrap();
        (dictionary, raw.dictionary(dictionary))
    }

    /// Give the copy another name, so that no read finds it.
    fn hide_copy(file: &mut Vec<u8>, loft: Handle) {
        let (dictionary, names) = names_beside(file, loft);
        assert!(names.contains_key(COPY), "the copy beside the loft");
        let name: Bits = COPY.encode_utf16().flat_map(|unit| whole(&unit.to_le_bytes())).collect();
        edit_record(file, dictionary, |record| {
            let all = whole(record);
            let places: Vec<_> = (0..=all.len() - name.len()).filter(|at| all[*at..][..name.len()] == name[..]).collect();
            let [place] = places.as_slice() else { panic!("the name stands at {places:?}") };
            set_bits(record, place + name.len() - 16, 8, u64::from(b'X'));
            close_record(record);
        });
    }

    /// A loft has profiles behind the revision, in its own record. They are
    /// read from there, since the copy beside it is hidden.
    #[test]
    fn control_a_loft_with_a_second_body_is_read_as_before() {
        for version in VERSIONS {
            let mut surface = Surface::new(SurfaceKind::Lofted);
            let SurfaceData::Lofted { cross_section_entities, .. } = &mut surface.surface_data else { panic!("a loft") };
            cross_section_entities.extend([circle(0.0, 2.0), circle(5.0, 4.0)]);
            let profiles = surface.surface_data.clone();
            surface.acis_data = AcisData::from_sat(&build_box([1.0, 2.0, 3.0], 2.0, 3.0, 4.0).to_sat_string());
            surface.acis_data.wireframe_data_present = true;
            let second = SabWriter::write(&build_box([400.0, 2.0, 3.0], 1.5, 2.5, 3.5));
            surface.acis_data.extra_acis_data = Some(Box::new(AcisData::from_sab(second.clone())));
            let mut doc = CadDocument::with_version(version);
            let handle = doc.add_entity(EntityType::Surface(Box::new(surface))).unwrap();
            let mut file = write(&doc);
            hide_copy(&mut file, handle);
            for save in ["the source", "its first save"] {
                assert!(!names_beside(&file, handle).1.contains_key(COPY), "{version:?}, {save}: no copy");
                let document = read_as_stored(&file, ReadMode::Ordinary).unwrap_or_else(|error| panic!("{version:?}, {save}: {error}"));
                let Some(EntityType::Surface(loft)) = document.get_entity(handle) else { panic!("{version:?}, {save}: the loft") };
                assert_eq!(loft.surface_data, profiles, "{version:?}, {save}");
                assert!(loft.acis_data.extra_acis_data.as_ref().unwrap().sab_data == second, "{version:?}, {save}: the second body");
                file = write(&document);
            }
        }
    }

    #[test]
    fn control_a_record_of_another_kind_is_not_held_to_its_end() {
        for (version, unknown) in VERSIONS.into_iter().flat_map(|version| UNKNOWN.map(|count| (version, count))) {
            let mut doc = CadDocument::with_version(version);
            let handle = doc.add_entity(EntityType::Line(Line::from_points(Vector3::ZERO, Vector3::UNIT_X))).unwrap();
            let mut file = write(&doc);
            let end = Record::of(&RawDrawing::read(&file), handle).end;
            replace(&mut file, handle, end..end, &vec![true; unknown]);
            let source = Record::of(&RawDrawing::read(&file), handle);
            assert_eq!((source.kind, source.end), (None, end + unknown), "{version:?}");
            let document = read_as_stored(&file, ReadMode::Ordinary)
                .unwrap_or_else(|error| panic!("{version:?}, a line with {unknown} bits more: {error}"));
            let [source, written] = [&file, &write(&document)].map(|file| record_bytes(file, handle.value()));
            assert!(source == written, "{version:?}, a line with {unknown} bits more: the record is another one");
        }
    }
}

/// The list of classes states how many records of each class a drawing has.
/// From AC1018 on an entity nobody changed is copied by its stored bytes, and
/// it counts like one that is written anew. The tests need nothing of the
/// modules below.
mod numbers_of_records_in_the_list_of_classes {
    use super::*;
    use acadrust::entities::Light;
    use acadrust::DxfVersion::{AC1018, AC1021, AC1024, AC1032};

    const LIGHT: &str = "LIGHT";
    /// A class that the drawings declare and have no record of.
    const WITHOUT_RECORD: &str = "WIPEOUT";

    /// The number that the list of classes in a file states, by the library's
    /// decoder of that part alone, which counts no records, and the number of
    /// records of that class that the index leads to.
    pub(super) fn stated_and_held(file: &[u8], class: &str) -> (i32, usize) {
        let info = DwgReader::from_stream(Cursor::new(file)).read_file_header().unwrap();
        let raw = RawDrawing::read(file);
        let encoding = encoding_from_dwg_code_page(info.code_page);
        let classes = read_classes_with_encoding(
            &section_bytes(file, CLASSES).unwrap(), raw.version, info.acad_maintenance_version, encoding,
        ).unwrap();
        let mut stated = classes.iter().filter(|held| held.dxf_name == class);
        let number = stated.next().unwrap_or_else(|| panic!("no class {class}")).instance_count;
        assert!(stated.next().is_none(), "{class} is declared once");
        let held = raw.inventory().values().filter(|kind| kind.split('/').next() == Some(class)).count();
        (number, held)
    }

    fn change(doc: &mut CadDocument, light: Handle) { doc.get_entity_mut(light).expect("the light").common_mut().color = Color::Index(1); }

    /// Three lights, read and changed by a caller, and saved in their format:
    /// both numbers have to be `expected`. A class without a record states 0.
    fn check(expected: usize, edit: fn(&mut CadDocument, [Handle; 3])) {
        let mut wrong = Vec::new();
        for version in [AC1018, AC1021, AC1024, AC1032] {
            let mut doc = CadDocument::with_version(version);
            doc.classes.add_or_update(DxfClass::new_entity(WITHOUT_RECORD, "AcDbWipeout"));
            let lights = [(); 3].map(|()| doc.add_entity(EntityType::Light(Box::new(Light::new()))).unwrap());
            let source = write(&doc);
            assert_eq!(stated_and_held(&source, LIGHT), (3, 3), "{version:?}: the source");
            assert_eq!(stated_and_held(&source, WITHOUT_RECORD), (0, 0), "{version:?}: the source");
            let ways = [("in the ordinary way", read_ordinary(&source)), ("as stored", read_as_stored(&source, ReadMode::Ordinary).unwrap())];
            for (way, mut doc) in ways {
                edit(&mut doc, lights);
                let written = write(&doc);
                let (stated, held) = stated_and_held(&written, LIGHT);
                assert_eq!(held, expected, "{version:?}, read {way}: the records");
                if stated != expected as i32 { wrong.push(format!("{version:?}, read {way}: {stated} stated, {held} held")); }
                assert_eq!(stated_and_held(&written, WITHOUT_RECORD), (0, 0), "{version:?}, read {way}: a class without a record");
            }
        }
        assert!(wrong.is_empty(), "another number than the drawing has\n{}", wrong.join("\n"));
    }

    #[test]
    fn control_three_untouched_are_three() { check(3, |_, _| {}); }

    #[test]
    fn control_three_changed_are_three() { check(3, |doc, lights| for light in lights { change(doc, light); }); }
}

/// Blocks of extended data of one application, with others between them, on
/// records that are no entities. The tests need nothing of the module below.
mod blocks_in_their_places {
    use super::*;
    use acadrust::classes::ProxyFlags;
    use acadrust::entities::UnderlayDefinition;
    use acadrust::objects::Field;
    use acadrust::xdata::ExtendedData;
    use acadrust::DxfVersion::{AC1015, AC1018, AC1021, AC1024, AC1027, AC1032};

    /// The bits at which a record holds these bytes.
    pub(super) fn places(record: &[u8], bytes: &[u8]) -> Vec<usize> {
        let Some(last) = record.len().checked_sub(bytes.len()) else { return Vec::new() };
        (0..=8 * last).filter(|at| bytes.iter().enumerate().all(|(n, byte)| bits(record, at + 8 * n, 8) == u64::from(*byte))).collect()
    }

    /// Put other bytes, as many, in the one place of a record that holds
    /// `from`, at whatever bit it begins. The library would not write such a
    /// record itself, or would write it in another form.
    pub(super) fn put(file: &mut Vec<u8>, handle: u64, from: &[u8], to: &[u8]) {
        assert_eq!(from.len(), to.len());
        edit_record(file, handle, |record| {
            let places = places(record, from);
            let [place] = places.as_slice() else { panic!("{handle:X} holds {from:X?} at {places:?}") };
            for (n, byte) in to.iter().enumerate() { set_bits(record, place + 8 * n, 8, u64::from(*byte)); }
            close_record(record);
        });
    }

    pub(super) type Read = fn(&[u8]) -> CadDocument;

    pub(super) const ALL_WAYS: [(&str, Read); 2] = [
        ("as stored", |file| read_as_stored(file, ReadMode::Ordinary).unwrap_or_else(|error| panic!("read as stored: {error}"))),
        ("in the ordinary way", read_ordinary),
    ];

    /// A record that is no entity, with data of an application of which the
    /// library may read or write something itself.
    struct Host {
        app: &'static str,
        /// The values before the number by which a block is told.
        first: Vec<XDataValue>,
        second: Vec<XDataValue>,
        put: fn(&mut CadDocument, Handle),
    }

    const HELD: &str = "HELD_DATA";
    const OTHER: &str = "OTHER_DATA";

    fn own_data(put: fn(&mut CadDocument, Handle)) -> Host { Host { app: "OWN_DATA", first: vec![], second: vec![], put } }

    fn put_object(doc: &mut CadDocument, handle: Handle, object: ObjectType) {
        doc.objects.insert(handle, object);
        let root = doc.header.named_objects_dict_handle;
        let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&root) else { panic!("the root dictionary") };
        entries.add_entry("HOLDER", handle);
    }

    fn put_layer(doc: &mut CadDocument, handle: Handle) {
        let mut layer = Layer::new("Holder");
        layer.handle = handle;
        doc.layers.add(layer).unwrap();
    }

    fn put_field(doc: &mut CadDocument, handle: Handle) {
        let mut class = DxfClass::new("FIELD", "AcDbField");
        class.proxy_flags = ProxyFlags(1152);
        doc.classes.add_or_update(class);
        let owner = doc.header.named_objects_dict_handle;
        put_object(doc, handle, ObjectType::Field(Box::new(Field { handle, owner, ..Default::default() })));
    }

    fn data_of(doc: &mut CadDocument, handle: Handle) -> &mut ExtendedData {
        if let Some(ObjectType::Field(field)) = doc.objects.get_mut(&handle) { return &mut field.xdata; }
        doc.object_xdata.entry(handle).or_default()
    }

    /// Give the block that ends with the number `from` the number `to`.
    fn change_number(data: &mut ExtendedData, from: i16, to: i16) -> bool {
        let mut records = data.records().to_vec();
        let Some(record) = records.iter_mut().find(|record| record.values.last() == Some(&XDataValue::Integer16(from))) else { return false };
        *record.values.last_mut().unwrap() = XDataValue::Integer16(to);
        for record in &records { while data.remove_record(&record.application_name).is_some() {} }
        for record in records { data.add_record(record); }
        true
    }

    /// The number in the place of a block that does not decode, which the
    /// library is given instead of it.
    const OPAQUE: i16 = 0x7777;

    pub(super) type Block = (u64, Vec<u8>);

    /// A file with these blocks on a record, each by whether it is `app`'s or
    /// another application's, the record's handle, and the blocks as stored.
    /// The library is given those of `app` under an application of which it
    /// knows nothing, so that it writes them as they are.
    fn blocks_on(
        app: &str, put_record: fn(&mut CadDocument, Handle), version: DxfVersion, blocks: &[(bool, Vec<XDataValue>)],
    ) -> (Vec<u8>, u64, Vec<Block>) {
        let mut doc = CadDocument::with_version(version);
        let mut add = |name: &str, handle: Option<Handle>| {
            let mut app = AppId::new(name);
            app.handle = handle.unwrap_or_else(|| doc.allocate_handle());
            let handle = app.handle;
            doc.app_ids.add(app).unwrap();
            handle
        };
        add(OTHER, None);
        let bytes_of = |handle: Handle| handle.value().to_be_bytes().into_iter().skip_while(|byte| *byte == 0).collect::<Vec<_>>();
        let own = CadDocument::with_version(version).app_ids.get(app).map(|app| app.handle);
        let own = own.unwrap_or_else(|| add(app, None));
        // Each block has an application of its own at first, since a record can
        // lose one of two under the same. The handles have to be as long in the
        // record as the application's.
        let used = RawDrawing::read(&write(&CadDocument::with_version(version))).inventory();
        let mut short = (1..=0xFF).rev().filter(|handle| !used.contains_key(handle));
        let names: Vec<_> = (0..blocks.len()).map(|at| format!("{HELD}_{at}")).collect();
        let held: Vec<_> = names.iter().map(|name| {
            add(name, (bytes_of(own).len() == 1).then(|| Handle::new(short.next().expect("a free handle"))))
        }).collect();
        let record = doc.allocate_handle();
        put_record(&mut doc, record);
        for ((is_own, values), name) in blocks.iter().zip(&names) {
            let mut block = ExtendedDataRecord::new(if *is_own { name.as_str() } else { OTHER });
            block.values = values.clone();
            data_of(&mut doc, record).add_record(block);
        }
        let mut file = write(&doc);
        let record = record.value();
        let given = blocks_of(&file, record);
        assert_eq!(given.len(), blocks.len(), "{app} {version:?}: {given:X?}");
        let mut stored = Vec::new();
        for (((owner, bytes), (is_own, _)), held) in given.into_iter().zip(blocks).zip(held) {
            assert_eq!(owner == held.value(), *is_own, "{app} {version:?}: the order");
            if !is_own {
                stored.push((owner, bytes));
                continue;
            }
            let is = if bytes == [70, 0x77, 0x77] { vec![200, 0x77, 0x77] } else { bytes.clone() };
            put(&mut file, record, &[bytes_of(held), bytes].concat(), &[bytes_of(own), is.clone()].concat());
            stored.push((own.value(), is));
        }
        assert_eq!(blocks_of(&file, record), stored, "{app} {version:?}: the source");
        (file, record, stored)
    }

    impl Host {
        /// Four blocks: one that ends with 1, one of another application with
        /// 9, one that does not decode, and one that ends with 2.
        fn source(&self, version: DxfVersion) -> (Vec<u8>, u64, Vec<Block>) {
            let ending = |values: &[XDataValue], last| [values, &[XDataValue::Integer16(last)]].concat();
            blocks_on(self.app, self.put, version, &[
                (true, ending(&self.first, 1)), (false, ending(&[], 9)), (true, ending(&[], OPAQUE)), (true, ending(&self.second, 2)),
            ])
        }

        fn check(&self) {
            let mut wrong = Vec::new();
            for version in [AC1015, AC1018, AC1032] {
                let (source, record, stored) = self.source(version);
                for (way, read) in ALL_WAYS {
                    for (at, from, to) in [(0, 0, 0), (0, 1, 3), (1, 9, 8), (3, 2, 4)] {
                        let mut doc = read(&source);
                        let what = if from == 0 { "nothing changed".into() } else { format!("{from} changed to {to}") };
                        let what = format!("{version:?}, read {way}, {what}");
                        let mut expected = stored.clone();
                        if from != 0 {
                            let number = expected[at].1.len() - 2;
                            expected[at].1[number] = u8::try_from(to).unwrap();
                            if !change_number(data_of(&mut doc, Handle::new(record)), from, to) {
                                wrong.push(format!("{what}: the document does not have the block"));
                                continue;
                            }
                        }
                        let written = blocks_of(&write(&doc), record);
                        if written != expected { wrong.push(format!("{what}: {written:X?}")); }
                    }
                }
            }
            assert!(wrong.is_empty(), "not the stored blocks in their places\n{}", wrong.join("\n"));
        }
    }

    pub(super) fn blocks_of(file: &[u8], handle: u64) -> Vec<(u64, Vec<u8>)> {
        let raw = RawDrawing::read(file);
        let (code, mut frame) = raw.record(handle);
        raw.objects.read_common_non_entity_data(&mut frame, code).common.eed_raw
    }

    #[test]
    fn blocks_on_a_dictionary_keep_their_places() {
        own_data(put_dictionary).check();
    }

    #[test]
    fn blocks_on_a_layer_keep_their_places() { own_data(put_layer).check(); }

    #[test]
    fn blocks_on_a_field_keep_their_places() { own_data(put_field).check(); }

    /// Two blocks and nothing else, on an object that holds its data itself.
    #[test]
    fn two_blocks_on_a_field_both_stay() {
        let blocks = [1, 2].map(|number| (true, vec![XDataValue::Integer16(number)]));
        check_stored("OWN_DATA", put_field, &[AC1015, AC1018, AC1032], &blocks, &NOTHING);
    }

    #[test]
    fn blocks_beside_a_layers_description_keep_their_places() {
        let text = |text: &str| vec![XDataValue::String(String::new()), XDataValue::String(text.into())];
        Host { app: "AcAecLayerStandard", first: text("first"), second: text("second"), put: put_layer }.check();
    }

    #[test]
    fn blocks_beside_a_text_styles_typeface_keep_their_places() {
        let typeface = vec![XDataValue::String("Arial".into()), XDataValue::Integer32(34)];
        Host { app: "ACAD", first: typeface, second: vec![], put: put_style }.check();
    }

    #[test]
    fn blocks_beside_the_mark_of_an_underlay_that_is_not_loaded_keep_their_places() {
        Host { app: "ACAD", first: vec![XDataValue::String("NOLOAD".into())], second: vec![], put: put_definition }.check();
    }

    /// Nobody changed the drawing, or something else than the blocks.
    fn check_stored(
        app: &str, put_record: fn(&mut CadDocument, Handle), versions: &[DxfVersion], blocks: &[(bool, Vec<XDataValue>)],
        changes: &[(&str, fn(&mut CadDocument))],
    ) {
        let mut wrong = Vec::new();
        for version in versions {
            let (source, record, stored) = blocks_on(app, put_record, *version, blocks);
            for ((way, read), (what, change)) in ALL_WAYS.into_iter().flat_map(|way| changes.iter().map(move |change| (way, change))) {
                let mut doc = read(&source);
                change(&mut doc);
                let written = blocks_of(&write(&doc), record);
                if written != stored { wrong.push(format!("{version:?}, read {way}, {what}: {written:X?}, not {stored:X?}")); }
            }
        }
        assert!(wrong.is_empty(), "nobody changed the blocks\n{}", wrong.join("\n"));
    }

    const NOTHING: [(&str, fn(&mut CadDocument)); 1] = [("nothing changed", |_| {})];

    fn opaque() -> (bool, Vec<XDataValue>) { (true, vec![XDataValue::Integer16(OPAQUE)]) }

    fn put_style(doc: &mut CadDocument, handle: Handle) {
        let mut style = TextStyle::new("Holder");
        style.handle = handle;
        doc.text_styles.add(style).unwrap();
    }

    fn in_braces(label: &str, numbers: [i16; 2]) -> Vec<XDataValue> {
        let [first, second] = numbers.map(XDataValue::Integer16);
        let text = |text: &str| XDataValue::String(text.into());
        vec![text(label), XDataValue::ControlString("{".into()), first, second, XDataValue::ControlString("}".into())]
    }

    #[test]
    fn a_layers_description_behind_a_block_that_does_not_decode_stays() {
        let description = vec![XDataValue::String(String::new()), XDataValue::String("own".into())];
        check_stored("AcAecLayerStandard", put_layer, &[AC1015, AC1018, AC1032], &[opaque(), (true, description)], &NOTHING);
    }

    /// The first text is none of the library's: it is usually empty.
    #[test]
    fn a_text_before_a_layers_description_stays() {
        let texts = ["x", "text"].map(|text| XDataValue::String(text.into())).to_vec();
        check_stored("AcAecLayerStandard", put_layer, &[AC1015, AC1018, AC1032], &[(true, texts)], &NOTHING);
    }

    #[test]
    fn the_annotative_mark_behind_a_number_without_its_label_stays() {
        let blocks = [(true, vec![XDataValue::Integer16(0)]), (true, in_braces("AnnotativeData", [1, 1]))];
        check_stored("AcadAnnotative", put_style, &[AC1015, AC1018, AC1032], &blocks, &NOTHING);
    }

    /// The numbers that go with a typeface are not in the file.
    #[test]
    fn a_typeface_without_its_flags_stays_so_before_another_block() {
        let blocks = [(true, vec![XDataValue::String("Arial".into())]), (true, vec![XDataValue::Integer16(5)])];
        check_stored("ACAD", put_style, &[AC1015, AC1018, AC1032], &blocks, &NOTHING);
    }

    #[test]
    fn the_mark_of_an_underlay_that_is_not_loaded_stays_before_another_applications_block() {
        let blocks = [(true, vec![XDataValue::String("NOLOAD".into())]), (false, vec![XDataValue::Integer16(9)])];
        check_stored("ACAD", put_definition, &[AC1015, AC1018, AC1032], &blocks, &NOTHING);
    }

    #[test]
    fn the_annotative_mark_behind_a_block_that_does_not_decode_stays() {
        check_stored("AcadAnnotative", put_style, &[AC1015, AC1018, AC1032], &[opaque(), (true, in_braces("AnnotativeData", [1, 1]))], &NOTHING);
    }

    /// Before AC1021 the units of a block are in its extended data.
    #[test]
    fn a_blocks_units_behind_other_data_stay_where_they_are() {
        check_units(&[(true, vec![XDataValue::Integer16(5)]), (true, in_braces("DesignCenter Data", [1, 4]))]);
    }

    #[test]
    fn a_blocks_units_of_which_the_first_are_none_stay_both() {
        check_units(&[(true, in_braces("DesignCenter Data", [1, 0])), (true, in_braces("DesignCenter Data", [1, 4]))]);
    }

    fn check_units(blocks: &[(bool, Vec<XDataValue>)]) {
        check_stored("ACAD", put_block, &[AC1015, AC1018], blocks, &NOTHING);
    }

    /// The bytes of a visual style's mark stand behind other data of the same
    /// application. For the formats in which the library makes the mark see
    /// `a_visual_styles_mark_and_what_is_beside_it_stay_before_ac1024`.
    #[test]
    fn a_visual_styles_mark_behind_other_data_stays_the_only_one() {
        let put_visual_style = |doc: &mut CadDocument, handle: Handle| {
            let added = Handle::new(add_visual_style(doc, "Marked", false, false));
            let Some(ObjectType::VisualStyle(mut style)) = doc.objects.remove(&added) else { panic!("the visual style") };
            style.handle = handle;
            doc.objects.insert(handle, ObjectType::VisualStyle(style));
        };
        let mark = vec![XDataValue::String("AcDbSavedByObjectVersion".into()), XDataValue::Integer16(0)];
        check_stored("ACAD", put_visual_style, &[AC1032], &[(true, vec![XDataValue::Integer16(5)]), (true, mark)], &NOTHING);
    }

    /// Two texts that read the same and have other bytes, since each names a
    /// code page of its own: with the first taken out the second stays as it
    /// is, and with both taken out neither comes back.
    #[test]
    fn a_block_that_a_caller_takes_out_is_the_one_that_goes() {
        let texts = [30_u8, 29].map(|page| [&[0, 3, 0, page][..], b"own"].concat());
        let mut wrong = Vec::new();
        for version in [AC1015, AC1018] {
            let (source, line, app) = line_with(version, &texts);
            for (way, read) in ALL_WAYS {
                for removed in [1, 2] {
                    let mut doc = read(&source);
                    let data = &mut doc.get_entity_mut(Handle::new(line)).expect("the line").common_mut().extended_data;
                    assert_eq!(data.records().len(), 2, "{version:?}, read {way}: the document has both");
                    for _ in 0..removed { data.remove_record("OWN_DATA").expect("a record"); }
                    let written = blocks_of_entity(&write(&doc), line);
                    let expected: Vec<_> = texts[removed..].iter().map(|bytes| (app, bytes.clone())).collect();
                    if written != expected { wrong.push(format!("{version:?}, read {way}, {removed} taken out: {written:X?}")); }
                }
            }
        }
        assert!(wrong.is_empty(), "not the blocks that were left\n{}", wrong.join("\n"));
    }

    /// A block by the text in it, whose bytes name another code page than the
    /// library would, or one that does not decode.
    fn paged(text: Option<&str>) -> Vec<u8> {
        text.map_or(vec![200, 0x77, 0x77], |text| [&[0, text.len() as u8, 0, 29][..], text.as_bytes()].concat())
    }

    /// The same blocks on a line or on a dictionary, with the application's
    /// handle.
    fn with_texts(version: DxfVersion, on_a_line: bool, texts: &[Option<&str>]) -> (Vec<u8>, u64, u64) {
        let blocks: Vec<_> = texts.iter().map(|text| paged(*text)).collect();
        if on_a_line { return line_with(version, &blocks); }
        let values: Vec<_> = texts.iter()
            .map(|text| (true, vec![text.map_or(XDataValue::Integer16(OPAQUE), |text| XDataValue::String(text.into()))])).collect();
        let (mut file, record, stored) = blocks_on("OWN_DATA", put_dictionary, version, &values);
        for ((_, bytes), block) in stored.iter().zip(&blocks) { if bytes != block { put(&mut file, record, bytes, block); } }
        let app = stored[0].0;
        assert_eq!(blocks_of(&file, record), blocks.into_iter().map(|bytes| (app, bytes)).collect::<Vec<_>>(), "{version:?}: the source");
        (file, record, app)
    }

    /// What a caller does with the data, one step after the other, and the
    /// blocks that a save has to give after each.
    enum Step { TakeOut, Put }

    /// Where one stored block of an application decodes, taking its record out
    /// alone does not take the block out. Where several do, each that is taken
    /// out goes. Data that a caller puts in stands alone.
    #[test]
    fn what_a_caller_takes_out_and_puts_in_decides_which_blocks_go() {
        use Step::{Put, TakeOut};
        let given = Some("given");
        type Case<'a> = (&'a str, &'a [Option<&'a str>], &'a [(Step, &'a [Option<&'a str>])]);
        let cases: [Case<'_>; 5] = [
            ("one beside one that does not decode, taken out", &[None, Some("one")], &[(TakeOut, &[None, Some("one")])]),
            ("two, the first and then the other taken out", &[Some("one"), Some("two")], &[(TakeOut, &[Some("two")]), (TakeOut, &[])]),
            ("one taken out and another put in", &[Some("one")], &[(TakeOut, &[Some("one")]), (Put, &[given])]),
            ("the same, and the other taken out", &[Some("one")], &[(TakeOut, &[Some("one")]), (Put, &[given]), (TakeOut, &[Some("one")])]),
            ("two taken out and another put in", &[Some("one"), Some("two")], &[(TakeOut, &[Some("two")]), (TakeOut, &[]), (Put, &[given])]),
        ];
        let mut wrong = Vec::new();
        for (version, on_a_line) in [AC1015, AC1018].into_iter().flat_map(|version| [(version, true), (version, false)]) {
            for (what, stored, steps) in &cases {
                let (source, record, app) = with_texts(version, on_a_line, stored);
                for (way, read) in ALL_WAYS {
                    let mut doc = read(&source);
                    for (at, (step, expected)) in steps.iter().enumerate() {
                        let handle = Handle::new(record);
                        let data = if on_a_line {
                            &mut doc.get_entity_mut(handle).expect("the line").common_mut().extended_data
                        } else {
                            data_of(&mut doc, handle)
                        };
                        match step {
                            TakeOut => assert!(data.remove_record("OWN_DATA").is_some(), "{version:?}, {what}, step {at}: no record"),
                            Put => {
                                let mut record = ExtendedDataRecord::new("OWN_DATA");
                                record.add_value(XDataValue::String("given".into()));
                                data.add_record(record);
                            }
                        }
                        let file = write(&doc);
                        let written = if on_a_line { blocks_of_entity(&file, record) } else { blocks_of(&file, record) };
                        // A caller's own text is written in the drawing's code page.
                        let expected: Vec<_> = expected.iter().map(|text| {
                            let mut bytes = paged(*text);
                            if *text == given { bytes[3] = 30; }
                            (app, bytes)
                        }).collect();
                        if written != expected {
                            wrong.push(format!("{version:?}, on a line {on_a_line}, read {way}, {what}, step {at}: {written:X?}"));
                        }
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "not the blocks that were left\n{}", wrong.join("\n"));
    }

    fn put_dictionary(doc: &mut CadDocument, handle: Handle) {
        let mut dictionary = Dictionary::new();
        (dictionary.handle, dictionary.owner) = (handle, doc.header.named_objects_dict_handle);
        put_object(doc, handle, ObjectType::Dictionary(dictionary));
    }

    /// One block that decodes, and one that does not, each by itself, on every
    /// kind of record of these tests.
    #[test]
    fn a_single_block_that_nobody_touched_stays_by_its_bytes() {
        let mut wrong = Vec::new();
        let kinds: [fn(&mut CadDocument, Handle); 6] = [put_dictionary, put_layer, put_field, put_style, put_definition, put_block];
        for put_record in kinds {
            for version in [AC1015, AC1018] {
                let (mut file, record, stored) =
                    blocks_on("OWN_DATA", put_record, version, &[(true, vec![XDataValue::String("one".into())])]);
                put(&mut file, record, &stored[0].1, &paged(Some("one")));
                for (way, read) in ALL_WAYS {
                    let written = blocks_of(&write(&read(&file)), record);
                    if written != [(stored[0].0, paged(Some("one")))] {
                        wrong.push(format!("{version:?}, read {way}, {}: {written:X?}", kind_of(&file, record)));
                    }
                }
            }
            check_stored("OWN_DATA", put_record, &[AC1015, AC1018, AC1032], &[opaque()], &NOTHING);
        }
        assert!(wrong.is_empty(), "nobody changed the block\n{}", wrong.join("\n"));
    }

    #[test]
    fn control_a_record_without_any_block_gets_none() {
        let kinds: [fn(&mut CadDocument, Handle); 6] = [put_dictionary, put_layer, put_field, put_style, put_definition, put_block];
        for put_record in kinds { check_stored("OWN_DATA", put_record, &[AC1015, AC1018, AC1032], &[], &NOTHING); }
    }

    fn kind_of(file: &[u8], handle: u64) -> String { RawDrawing::read(file).inventory()[&handle].clone() }

    fn put_definition(doc: &mut CadDocument, handle: Handle) {
        let mut definition = UnderlayDefinition::pdf("own.pdf", "1");
        (definition.handle, definition.owner_handle) = (handle, doc.header.named_objects_dict_handle);
        put_object(doc, handle, ObjectType::UnderlayDefinition(definition));
    }

    fn put_block(doc: &mut CadDocument, handle: Handle) {
        let mut block = BlockRecord::new("HOLDER");
        block.handle = handle;
        block.block_entity_handle = doc.allocate_handle();
        block.block_end_handle = doc.allocate_handle();
        doc.block_records.add(block).unwrap();
    }

    /// A limit: with the whole entry taken out of the public `object_xdata` the
    /// document no longer tells that a caller cleared the data, and the stored
    /// blocks come back. Empty data in the place of an entity's leaves none.
    #[test]
    fn limit_stored_blocks_come_back_where_a_caller_takes_the_whole_entry_out() {
        for version in [AC1015, AC1018, AC1032] {
            let numbers = [1, 2].map(|number| (true, vec![XDataValue::Integer16(number)]));
            let (source, record, stored) = blocks_on("OWN_DATA", put_dictionary, version, &numbers);
            let (with_line, line, _) = line_with(version, &[vec![70, 1, 0], vec![70, 2, 0]]);
            for (way, read) in ALL_WAYS {
                let mut doc = read(&source);
                assert!(doc.object_xdata.remove(&Handle::new(record)).is_some(), "{version:?}, read {way}: no entry");
                assert_eq!(blocks_of(&write(&doc), record), stored, "{version:?}, read {way}: a dictionary");
                let mut doc = read(&with_line);
                doc.get_entity_mut(Handle::new(line)).expect("the line").common_mut().extended_data = ExtendedData::default();
                assert_eq!(blocks_of_entity(&write(&doc), line), [], "{version:?}, read {way}: a line");
            }
        }
    }

    /// The reader can be told to keep no bytes of whole records.
    #[test]
    fn a_block_that_does_not_decode_stays_beside_one_that_does_without_the_bytes_of_records() {
        let [opaque, number] = [vec![200, 1, 2], vec![70, 2, 0]];
        let mut wrong = Vec::new();
        for blocks in [[number.clone(), opaque.clone()], [opaque, number]] {
            for version in [AC1015, AC1018, AC1032] {
                let (source, line, app) = line_with(version, &blocks);
                let options = DwgReadOptions::default().without_roundtrip_data();
                let doc = DwgReader::from_stream_with_options(Cursor::new(&source[..]), options).read().unwrap();
                let (written, stored) = (blocks_of_entity(&write(&doc), line), blocks.clone().map(|bytes| (app, bytes)));
                if written != stored { wrong.push(format!("{version:?}: {written:X?}, not {stored:X?}")); }
            }
        }
        assert_given_back(wrong);
    }

    fn line_with(version: DxfVersion, blocks: &[Vec<u8>]) -> (Vec<u8>, u64, u64) {
        let mut doc = CadDocument::with_version(version);
        let mut app = AppId::new("OWN_DATA");
        app.handle = doc.allocate_handle();
        let handle = app.handle.value();
        doc.app_ids.add(app).unwrap();
        let mut line = acadrust::Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        line.common.extended_data.raw_dwg_eed = blocks.iter().map(|bytes| (handle, bytes.clone())).collect();
        let line = doc.add_entity(EntityType::Line(line)).unwrap().value();
        let source = write(&doc);
        assert_eq!(blocks_of_entity(&source, line), blocks.iter().map(|bytes| (handle, bytes.clone())).collect::<Vec<_>>(), "the source");
        (source, line, handle)
    }

    pub(super) fn blocks_of_entity(file: &[u8], handle: u64) -> Vec<Block> {
        let raw = RawDrawing::read(file);
        let (code, mut frame) = raw.record(handle);
        raw.objects.read_common_entity_data(&mut frame, code).common.eed_raw
    }

    /// The number that a caller sets for a layer's transparency has no room in
    /// a block that is full, and the block is not given up for the number.
    #[test]
    fn a_full_block_is_not_given_up_for_a_layers_transparency() {
        let mut full = vec![XDataValue::BinaryData(vec![7; 255]); 127];
        full.push(XDataValue::BinaryData(vec![7; 126]));
        let mut lost = Vec::new();
        for version in [AC1015, AC1018, AC1032] {
            let (source, record, stored) = blocks_on("AcCmTransparency", put_layer, version, &[(true, full.clone())]);
            assert_eq!(stored[0].1.len(), 0x7FFF, "{version:?}: the block is full");
            for (way, read) in ALL_WAYS {
                let mut doc = read(&source);
                doc.layers.get_mut("Holder").expect("the layer").transparency = Transparency::Explicit(33);
                let written = blocks_of(&write(&doc), record);
                // The number stands in a block of its own beside the full one.
                let number = [&[71][..], &0x0200_00DE_u32.to_le_bytes()].concat();
                let mut others: Vec<_> = written.iter().filter(|block| **block != stored[0]).collect();
                let is_whole = others.len() + 1 == written.len();
                if !is_whole || others.pop() != Some(&(stored[0].0, number)) || !others.is_empty() {
                    let sizes: Vec<_> = written.iter().map(|(app, bytes)| (app, bytes.len())).collect();
                    lost.push(format!("{version:?}, read {way}: blocks of {sizes:X?} bytes"));
                }
            }
        }
        assert!(lost.is_empty(), "the stored block is gone\n{}", lost.join("\n"));
    }

    /// The block holds the layer's handle.
    #[test]
    fn a_block_that_names_a_layer_stays_when_a_caller_renames_or_removes_the_layer() {
        let put_both = |doc: &mut CadDocument, handle| {
            let mut layer = Layer::new("NAMED");
            layer.handle = doc.allocate_handle();
            doc.layers.add(layer).unwrap();
            put_dictionary(doc, handle);
        };
        let blocks = [(true, vec![XDataValue::LayerName("NAMED".into())]), (true, vec![XDataValue::Integer16(2)])];
        check_stored("OWN_DATA", put_both, &[AC1015, AC1018, AC1032], &blocks, &[
            NOTHING[0],
            ("the layer renamed", |doc| { doc.rename_layer("NAMED", "RENAMED").unwrap(); }),
            ("the layer removed", |doc| { doc.layers.remove("NAMED").expect("the layer"); }),
        ]);
    }

    // The ways into a record that the tests above do not take.

    /// A number of the same length for each of two applications: `HELD_DATA`,
    /// of which the library knows nothing, and one that every drawing has.
    pub(super) fn held_beside(doc: &mut CadDocument, app: &str) -> [Handle; 2] {
        let used = RawDrawing::read(&write(&CadDocument::with_version(doc.version))).inventory();
        let mut held = AppId::new(HELD);
        held.handle = Handle::new((1..=0xFF).rev().find(|handle| !used.contains_key(handle)).expect("a free handle"));
        let own = doc.app_ids.get(app).expect("the application").handle;
        assert!(own.value() <= 0xFF);
        let handles = [held.handle, own];
        doc.app_ids.add(held).unwrap();
        handles
    }

    fn other_app(doc: &mut CadDocument) -> u64 {
        let mut app = AppId::new(OTHER);
        app.handle = doc.allocate_handle();
        let handle = app.handle.value();
        doc.app_ids.add(app).unwrap();
        handle
    }

    /// Give the blocks of `held` on a record to `own`, at their places, and
    /// the blocks as they are then. Up to AC1015 a record is found by its
    /// place in the file, and later by its place in a part.
    fn give(file: &mut Vec<u8>, handle: u64, entity: bool, [held, own]: [Handle; 2]) -> Vec<Block> {
        let blocks = |file: &[u8]| if entity { blocks_of_entity(file, handle) } else { blocks_of(file, handle) };
        for (app, bytes) in blocks(file) {
            if app != held.value() { continue; }
            let [from, to] = [held, own].map(|app| [&[app.value() as u8][..], &bytes].concat());
            let raw = RawDrawing::read(file);
            if raw.version > AC1015 {
                put(file, handle, &from, &to);
                continue;
            }
            let place = record_place(&RawDrawing { base: 0, ..raw }, file, handle);
            let record = &mut file[place];
            let found = places(record, &from);
            let [at] = found[..] else { panic!("{handle:X} holds {from:X?} at {found:?}") };
            for (n, byte) in to.iter().enumerate() { set_bits(record, at + 8 * n, 8, u64::from(*byte)); }
            close_record(record);
        }
        blocks(file)
    }

    /// The blocks that each way of reading and a save in the same format give,
    /// where they are not `stored`.
    fn not_given_back(
        what: &str, source: &[u8], handle: u64, entity: bool, stored: &[Block], edit: fn(&mut CadDocument, Handle),
    ) -> Vec<String> {
        ALL_WAYS.into_iter().filter_map(|(way, read)| {
            let mut doc = read(source);
            edit(&mut doc, Handle::new(handle));
            let written = write(&doc);
            let written = if entity { blocks_of_entity(&written, handle) } else { blocks_of(&written, handle) };
            (written != stored).then(|| format!("{what}, read {way}: {written:X?}, not {stored:X?}"))
        }).collect()
    }

    fn assert_given_back(wrong: Vec<String>) { assert!(wrong.is_empty(), "not the stored blocks\n{}", wrong.join("\n")); }

    fn recolour(doc: &mut CadDocument, handle: Handle) { doc.get_entity_mut(handle).expect("the entity").common_mut().color = Color::Index(1); }

    type Edit = fn(&mut CadDocument, Handle);

    const R13_AND_R14: [DxfVersion; 2] = [DxfVersion::AC1012, DxfVersion::AC1014];

    /// In a format before AC1021 a text of extended data has at most 255
    /// bytes. A longer one of a drawing of 2018 is not written with its length
    /// cut: its block ends before it, or the save is refused by the layer. The
    /// other blocks of the application stay.
    #[test]
    fn a_long_text_beside_a_layers_description_is_not_cut_in_an_older_format() {
        let text = |text: &str| XDataValue::String(text.into());
        let long = "x".repeat(300);
        let number = || vec![XDataValue::Integer16(7)];
        let cases: [(&str, Vec<Vec<XDataValue>>); 3] = [
            ("the description", vec![vec![text(""), text(&long)], number()]),
            ("the text before it", vec![vec![text(&long), text("own")], number()]),
            ("a text of a second block", vec![vec![text(""), text("own")], vec![XDataValue::Integer16(5), text(&long)], number()]),
        ];
        let mut wrong = Vec::new();
        for (what, stored) in cases {
            let blocks: Vec<_> = stored.iter().map(|values| (true, values.clone())).collect();
            let (source, record, _) = blocks_on("AcAecLayerStandard", put_layer, AC1032, &blocks);
            for (way, read) in ALL_WAYS {
                let mut doc = read(&source);
                doc.version = AC1018;
                let written = match DwgWriter::write_to_vec(&doc) {
                    Ok(written) => blocks_of(&written, record),
                    Err(error) => {
                        println!("{what}, read {way}: {error}");
                        if !says(&error.to_string(), &[&hex(record), "Holder"]) { wrong.push(format!("{what}, read {way}, not named: {error}")); }
                        continue;
                    }
                };
                let values: Vec<_> = written.iter().map(|(_, bytes)| acadrust::io::dwg::eed_codec::decode_values(bytes, false, |_| None)).collect();
                let sound = values.iter().all(|values| values.as_ref().is_some_and(|values| {
                    // What does not fit is left out with what stands behind it.
                    stored.iter().any(|stored| stored.starts_with(values) || (values.len() == 2 && stored[1..] == values[1..] && values[0] == text("")))
                }));
                let short = stored.iter().filter(|block| !block.contains(&text(&long)));
                let all = short.clone().all(|block| values.contains(&Some(block.clone())));
                if !sound || !all { wrong.push(format!("{what}, read {way}, sound {sound}, the others there {all}: {written:X?}")); }
            }
        }
        assert!(wrong.is_empty(), "a text is cut, or another block lost\n{}", wrong.join("\n"));
    }

    /// Before AC1024 the library gives a visual style the mark. Here the file
    /// has it behind other data of the application, and a number behind it.
    #[test]
    fn a_visual_styles_mark_and_what_is_beside_it_stay_before_ac1024() {
        let mut wrong = Vec::new();
        for version in [AC1015, AC1018, AC1021] {
            let mut doc = CadDocument::with_version(version);
            let apps = held_beside(&mut doc, "ACAD");
            let style = add_visual_style(&mut doc, "Marked", false, false);
            let mark = XDataValue::String("AcDbSavedByObjectVersion".into());
            for (app, values) in [(HELD, vec![XDataValue::Integer16(5)]), ("ACAD", vec![mark, XDataValue::Integer16(0), XDataValue::Integer16(7)])] {
                let mut record = ExtendedDataRecord::new(app);
                record.values = values;
                doc.object_xdata.entry(Handle::new(style)).or_default().add_record(record);
            }
            let mut source = write(&doc);
            let stored = give(&mut source, style, false, apps);
            assert_eq!(stored.iter().map(|(_, bytes)| bytes[bytes.len() - 2]).collect::<Vec<_>>(), [5, 7], "{version:?}: the source, {stored:X?}");
            wrong.extend(not_given_back(&format!("{version:?}"), &source, style, false, &stored, |_, _| {}));
        }
        assert_given_back(wrong);
    }

    /// In R13 and R14 every record is written anew by every save.
    #[test]
    fn two_blocks_of_one_application_stay_in_r13_and_r14() {
        let mut wrong = Vec::new();
        for version in R13_AND_R14 {
            let (source, line, app) = line_with(version, &[vec![70, 1, 0], vec![70, 2, 0]]);
            let stored = [(app, vec![70, 1, 0]), (app, vec![70, 2, 0])];
            wrong.extend(not_given_back(&format!("{version:?}, a line"), &source, line, true, &stored, |_, _| {}));
            let kinds: [(&str, Edit); 2] = [("a layer", put_layer), ("a dictionary", put_dictionary)];
            for (what, put_record) in kinds {
                let (source, record, app) = plain_blocks(version, put_record, &[1, 2]);
                let stored = [(app, vec![70, 1, 0]), (app, vec![70, 2, 0])];
                assert_eq!(blocks_of(&source, record), stored, "{version:?}, {what}: the source");
                wrong.extend(not_given_back(&format!("{version:?}, {what}"), &source, record, false, &stored, |_, _| {}));
            }
        }
        assert_given_back(wrong);
    }

    /// Blocks of `OWN_DATA`, a number each, on a record that the library
    /// writes as it is given them.
    fn plain_blocks(version: DxfVersion, put_record: fn(&mut CadDocument, Handle), numbers: &[i16]) -> (Vec<u8>, u64, u64) {
        let mut doc = CadDocument::with_version(version);
        let mut app = AppId::new("OWN_DATA");
        app.handle = doc.allocate_handle();
        let own = app.handle.value();
        doc.app_ids.add(app).unwrap();
        let record = doc.allocate_handle();
        put_record(&mut doc, record);
        for number in numbers {
            let mut block = ExtendedDataRecord::new("OWN_DATA");
            block.add_value(XDataValue::Integer16(*number));
            data_of(&mut doc, record).add_record(block);
        }
        (write(&doc), record.value(), own)
    }

    /// A viewport of R13 and R14 has its view in a block of ACAD.
    #[test]
    fn the_blocks_beside_a_viewports_view_stay_in_r13_and_r14() {
        let mut wrong = Vec::new();
        for version in R13_AND_R14 {
            for (what, beside) in [("a number before it", vec![70, 5, 0]), ("one that does not decode", vec![200, 1, 2])] {
                let mut doc = CadDocument::with_version(version);
                let apps = held_beside(&mut doc, "ACAD");
                let mut viewport = acadrust::entities::Viewport::new();
                (viewport.id, viewport.view_height, viewport.width, viewport.height) = (2, 7.25, 4.0, 3.0);
                viewport.common.extended_data.raw_dwg_eed.push((apps[0].value(), beside.clone()));
                let handle = doc.add_paper_space_entity(EntityType::Viewport(Box::new(viewport))).unwrap();
                let mut source = write(&doc);
                let stored = give(&mut source, handle.value(), true, apps);
                let is_view = |bytes: &[u8]| bytes.windows(5).any(|text| text == b"MVIEW");
                assert!(stored.len() == 2 && stored[0].1 == beside && is_view(&stored[1].1), "{version:?}, {what}: the source, {stored:X?}");
                for (way, read) in ALL_WAYS {
                    let doc = read(&source);
                    let Some(EntityType::Viewport(viewport)) = doc.get_entity(handle) else { panic!("the viewport") };
                    if viewport.view_height != 7.25 { wrong.push(format!("{version:?}, {what}, read {way}: a view of height {}", viewport.view_height)); }
                }
                wrong.extend(not_given_back(&format!("{version:?}, {what}"), &source, handle.value(), true, &stored, |_, _| {}));
            }
        }
        assert_given_back(wrong);
    }

    /// A hatch has the origin of its pattern in a block of ACAD.
    #[test]
    fn the_blocks_beside_a_hatchs_origin_keep_their_places() {
        let origin = [&[10][..], &[1.5_f64, 2.5, 0.0].map(f64::to_le_bytes).concat()].concat();
        let mut wrong = Vec::new();
        let edits: [(DxfVersion, Edit); 2] = [(AC1015, |_, _| {}), (AC1018, recolour)];
        for (version, edit) in edits {
            for several in [false, true] {
                let mut doc = CadDocument::with_version(version);
                let other = other_app(&mut doc);
                let acad = doc.app_ids.get("ACAD").unwrap().handle.value();
                let mut stored = vec![(acad, origin.clone()), (other, vec![70, 9, 0])];
                if several { stored.extend([(acad, vec![200, 1, 2]), (acad, vec![70, 5, 0])]); }
                let mut hatch = acadrust::entities::Hatch::new();
                hatch.common.extended_data.raw_dwg_eed = stored.clone();
                let handle = doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
                let source = write(&doc);
                assert_eq!(blocks_of_entity(&source, handle.value()), stored, "{version:?}: the source");
                let read = read_ordinary(&source);
                let Some(EntityType::Hatch(hatch)) = read.get_entity(handle) else { panic!("the hatch") };
                assert_eq!(hatch.stored_pattern_origin(), Some(Vector2::new(1.5, 2.5)), "{version:?}: the source");
                wrong.extend(not_given_back(&format!("{version:?}, several blocks {several}"), &source, handle.value(), true, &stored, edit));
            }
        }
        assert_given_back(wrong);
    }

    /// The two forms of a text in extended data change at AC1021, so all
    /// blocks are written anew.
    #[test]
    fn two_blocks_go_into_a_format_with_the_other_form_of_texts() {
        let texts = ["one", "two"].map(|text| vec![XDataValue::String(text.into())]);
        let mut wrong = Vec::new();
        for (from, to) in [(AC1018, AC1032), (AC1032, AC1018)] {
            let kinds: [(&str, Option<Edit>); 4] =
                [("a line", None), ("a dictionary", Some(put_dictionary)), ("a layer", Some(put_layer)), ("a field", Some(put_field))];
            for (what, put_record) in kinds {
                let (source, record) = if let Some(put_record) = put_record {
                    let (source, record, _) = blocks_on("OWN_DATA", put_record, from, &texts.clone().map(|values| (true, values)));
                    (source, record)
                } else {
                    let bytes = texts.clone().map(|values| {
                        let XDataValue::String(text) = &values[0] else { panic!("a text") };
                        if from >= AC1021 {
                            [vec![0, 3, 0], text.encode_utf16().flat_map(u16::to_le_bytes).collect()].concat()
                        } else {
                            [&[0, 3, 0, 30][..], text.as_bytes()].concat()
                        }
                    });
                    let (source, line, _) = line_with(from, &bytes);
                    (source, line)
                };
                for (way, read) in ALL_WAYS {
                    let mut doc = read(&source);
                    doc.version = to;
                    let file = write(&doc);
                    let written = if put_record.is_some() { blocks_of(&file, record) } else { blocks_of_entity(&file, record) };
                    let values: Vec<_> = written.iter()
                        .map(|(_, bytes)| acadrust::io::dwg::eed_codec::decode_values(bytes, to >= AC1021, |_| None).unwrap_or_default()).collect();
                    if values != texts { wrong.push(format!("{what}, {from:?} to {to:?}, read {way}: {values:?}")); }
                }
            }
        }
        assert!(wrong.is_empty(), "not the two texts\n{}", wrong.join("\n"));
    }

    /// A caller changes the first of two blocks by giving the application
    /// another record, which takes the first one's place.
    #[test]
    fn a_first_block_changed_in_its_place_stands_beside_the_second() {
        let mut wrong = Vec::new();
        for version in [AC1015, AC1018, AC1032] {
            let changed = || {
                let mut record = ExtendedDataRecord::new("OWN_DATA");
                record.add_value(XDataValue::Integer16(3));
                record
            };
            let (on_a_line, line, own) = line_with(version, &[vec![70, 1, 0], vec![70, 2, 0]]);
            let (source, record, app) = plain_blocks(version, put_dictionary, &[1, 2]);
            assert_eq!(blocks_of(&source, record), [(app, vec![70, 1, 0]), (app, vec![70, 2, 0])], "{version:?}: the source");
            for (way, read) in ALL_WAYS {
                let mut doc = read(&on_a_line);
                doc.get_entity_mut(Handle::new(line)).expect("the line").common_mut().extended_data.upsert_record(changed());
                let written = blocks_of_entity(&write(&doc), line);
                if written != [(own, vec![70, 3, 0]), (own, vec![70, 2, 0])] { wrong.push(format!("{version:?}, a line, read {way}: {written:X?}")); }
                let mut doc = read(&source);
                doc.object_xdata.get_mut(&Handle::new(record)).expect("the data").upsert_record(changed());
                let written = blocks_of(&write(&doc), record);
                if written != [(app, vec![70, 3, 0]), (app, vec![70, 2, 0])] { wrong.push(format!("{version:?}, a dictionary, read {way}: {written:X?}")); }
            }
        }
        assert!(wrong.is_empty(), "not the changed block and the second\n{}", wrong.join("\n"));
    }

    /// `set_object_xdata_record` gives the first of two blocks other values;
    /// the second and another application's stay as they are stored. A number
    /// that is the same but for its sign is another one.
    #[test]
    fn data_set_for_an_application_takes_the_first_blocks_place() {
        let real = |value: f64| [&[40][..], &value.to_le_bytes()].concat();
        let mut wrong = Vec::new();
        for (version, second) in [(AC1015, paged(Some("two"))), (AC1018, paged(Some("two")))] {
            let values = [(true, vec![XDataValue::Real(0.0)]), (false, vec![XDataValue::Integer16(9)]), (true, vec![XDataValue::String("two".into())])];
            let (mut source, record, mut stored) = blocks_on("OWN_DATA", put_dictionary, version, &values);
            put(&mut source, record, &stored[2].1, &second);
            stored[2].1 = second;
            assert_eq!(blocks_of(&source, record), stored, "{version:?}: the source");
            for (value, bytes) in [(XDataValue::Integer16(3), vec![70, 3, 0]), (XDataValue::Real(-0.0), real(-0.0))] {
                for (way, read) in ALL_WAYS {
                    let mut doc = read(&source);
                    let mut set = ExtendedDataRecord::new("OWN_DATA");
                    set.add_value(value.clone());
                    doc.set_object_xdata_record(Handle::new(record), set);
                    let mut expected = stored.clone();
                    expected[0].1.clone_from(&bytes);
                    let written = blocks_of(&write(&doc), record);
                    if written != expected { wrong.push(format!("{version:?}, read {way}: {written:X?}, not {expected:X?}")); }
                }
            }
        }
        assert_given_back(wrong);
    }

    /// Where a block of the application does not decode, the save is refused
    /// by the object's handle, and the block is not dropped.
    #[test]
    fn data_set_beside_a_block_that_does_not_decode_is_refused_by_name() {
        let mut wrong = Vec::new();
        for (version, blocks) in [AC1015, AC1018, AC1032].into_iter().flat_map(|version| {
            let number = |number| (true, vec![XDataValue::Integer16(number)]);
            [(version, vec![number(1), opaque()]), (version, vec![number(1), opaque(), number(2)])]
        }) {
            let (source, record, _) = blocks_on("OWN_DATA", put_dictionary, version, &blocks);
            for (way, read) in ALL_WAYS {
                let mut doc = read(&source);
                let mut set = ExtendedDataRecord::new("OWN_DATA");
                set.add_value(XDataValue::Integer16(3));
                doc.set_object_xdata_record(Handle::new(record), set);
                match DwgWriter::write_to_vec(&doc) {
                    Ok(written) => wrong.push(format!("{version:?}, {} blocks, read {way}: saved as {:X?}", blocks.len(), blocks_of(&written, record))),
                    Err(error) if says(&error.to_string(), &[&hex(record)]) => {}
                    Err(error) => wrong.push(format!("{version:?}, {} blocks, read {way}, not named: {error}", blocks.len())),
                }
            }
        }
        assert!(wrong.is_empty(), "not refused by name\n{}", wrong.join("\n"));
    }

    /// The mark by itself, twice and in small letters, before other data of
    /// the same application.
    #[test]
    fn the_marks_of_an_underlay_that_is_not_loaded_stay_each_in_its_place() {
        let mark = |mark: &str| (true, vec![XDataValue::String(mark.into())]);
        let number = |own, number| (own, vec![XDataValue::Integer16(number)]);
        let cases = [
            vec![mark("NOLOAD"), number(false, 9), opaque(), number(true, 2)],
            vec![number(true, 5), number(false, 9), mark("NOLOAD")],
            vec![mark("NOLOAD"), mark("NOLOAD"), number(true, 5)],
            vec![mark("noload"), number(false, 9)],
        ];
        for blocks in cases { check_stored("ACAD", put_definition, &[AC1015, AC1018, AC1032], &blocks, &NOTHING); }
    }

    /// Each of the two texts fits. The first is none of the library's.
    #[test]
    fn a_layers_first_text_stays_where_a_caller_gives_the_layer_another_description() {
        let [first, old, new] = ["f".repeat(200), "old".into(), "n".repeat(100)].map(XDataValue::String);
        let number = vec![XDataValue::Integer16(7)];
        let mut wrong = Vec::new();
        for version in [AC1015, AC1018, AC1032] {
            let blocks = [(true, vec![first.clone(), old.clone()]), (true, number.clone())];
            let (source, record, stored) = blocks_on("AcAecLayerStandard", put_layer, version, &blocks);
            for (way, read) in ALL_WAYS {
                let mut doc = read(&source);
                let layer = doc.layers.get_mut("Holder").expect("the layer");
                assert_eq!(layer.description, "old", "{version:?}, read {way}");
                layer.description = "n".repeat(100);
                let written = blocks_of(&write(&doc), record);
                let values: Vec<_> = written.iter()
                    .map(|(_, bytes)| acadrust::io::dwg::eed_codec::decode_values(bytes, version >= AC1021, |_| None)).collect();
                if values != [Some(vec![first.clone(), new.clone()]), Some(number.clone())] || written[1] != stored[1] {
                    wrong.push(format!("{version:?}, read {way}: {:?}", written.iter().map(|(_, bytes)| bytes.len()).collect::<Vec<_>>()));
                }
            }
        }
        assert!(wrong.is_empty(), "not the first text, the new description and the other block; the blocks' sizes:\n{}", wrong.join("\n"));
    }

    /// Two numbers stand behind the typeface. The one that the flags are read
    /// from takes the change, and the other stays.
    #[test]
    fn a_changed_flag_of_a_typeface_lands_in_the_number_it_was_read_from() {
        let mut wrong = Vec::new();
        for version in [AC1015, AC1018, AC1032] {
            let values = |numbers: [i32; 2]| {
                [vec![XDataValue::String("Arial".into())], numbers.map(XDataValue::Integer32).to_vec()].concat()
            };
            let (source, record, _) = blocks_on("ACAD", put_style, version, &[(true, values([34, 7]))]);
            for (way, read) in ALL_WAYS {
                let mut doc = read(&source);
                let style = doc.text_styles.get_mut("Holder").expect("the style");
                let expected = match style.true_type_font_flags {
                    34 => values([50, 7]),
                    7 => values([34, 50]),
                    flags => panic!("{version:?}, read {way}: the flags {flags}"),
                };
                style.true_type_font_flags = 50;
                let file = write(&doc);
                let written: Vec<_> = blocks_of(&file, record).iter()
                    .map(|(_, bytes)| acadrust::io::dwg::eed_codec::decode_values(bytes, version >= AC1021, |_| None)).collect();
                let read_back = read_ordinary(&file).text_styles.get("Holder").expect("the style").true_type_font_flags;
                if written != [Some(expected.clone())] || read_back != 50 {
                    wrong.push(format!("{version:?}, read {way}: {written:?}, not {expected:?}; read back as {read_back}"));
                }
            }
        }
        assert!(wrong.is_empty(), "the change is in another number\n{}", wrong.join("\n"));
    }

    /// The first of two blocks is taken out, and one of a third application
    /// is added: what is left keeps its order, and the new one is the last.
    #[test]
    fn what_is_left_keeps_its_order_beside_a_block_of_a_new_application() {
        let mut wrong = Vec::new();
        for version in [AC1015, AC1018, AC1032] {
            let numbers = [(true, 1), (false, 9), (true, 2)].map(|(own, number)| (own, vec![XDataValue::Integer16(number)]));
            let (source, record, stored) = blocks_on("OWN_DATA", put_dictionary, version, &numbers);
            for (way, read) in ALL_WAYS {
                let mut doc = read(&source);
                let mut app = AppId::new("THIRD_DATA");
                app.handle = doc.allocate_handle();
                let third = app.handle.value();
                doc.app_ids.add(app).unwrap();
                let data = data_of(&mut doc, Handle::new(record));
                data.remove_record("OWN_DATA").expect("the first");
                let mut added = ExtendedDataRecord::new("THIRD_DATA");
                added.add_value(XDataValue::Integer16(4));
                data.add_record(added);
                let written = blocks_of(&write(&doc), record);
                let expected = [stored[1].clone(), stored[2].clone(), (third, vec![70, 4, 0])];
                if written != expected { wrong.push(format!("{version:?}, read {way}: {written:X?}, not {expected:X?}")); }
            }
        }
        assert_given_back(wrong);
    }

    #[test]
    fn a_viewport_saved_in_ac1009_keeps_a_second_block_of_acad() {
        let mut doc = CadDocument::with_version(DxfVersion::AC1009);
        let mut viewport = acadrust::entities::Viewport::new();
        (viewport.id, viewport.width, viewport.height) = (2, 4.0, 3.0);
        for number in [51, 52] {
            let mut record = ExtendedDataRecord::new("ACAD");
            record.add_value(XDataValue::Integer16(number));
            viewport.common.extended_data.add_record(record);
        }
        doc.add_paper_space_entity(EntityType::Viewport(Box::new(viewport))).unwrap();
        let read = read_ordinary(&write(&doc));
        let numbers: Vec<_> = read.entities().filter(|entity| matches!(entity, EntityType::Viewport(_)))
            .flat_map(|entity| entity.common().extended_data.records()).flat_map(|record| &record.values)
            .filter(|value| matches!(value, XDataValue::Integer16(51 | 52))).collect();
        assert_eq!(numbers, [&XDataValue::Integer16(51), &XDataValue::Integer16(52)]);
    }

    /// Each record of a field is a block, also where no DWG gave it.
    #[test]
    fn two_records_of_a_field_from_a_dxf_or_from_a_caller_are_two_blocks() {
        let mut wrong = Vec::new();
        // A DXF of AC1015 has no FIELD.
        for version in [AC1018, AC1021, AC1032] {
            let mut made = CadDocument::with_version(version);
            let mut app = AppId::new("OWN_DATA");
            app.handle = made.allocate_handle();
            made.app_ids.add(app).unwrap();
            let field = made.allocate_handle();
            put_field(&mut made, field);
            for number in [1, 2] {
                let mut record = ExtendedDataRecord::new("OWN_DATA");
                record.add_value(XDataValue::Integer16(number));
                data_of(&mut made, field).add_record(record);
            }
            let dxf = acadrust::DxfWriter::new(&made).write_to_vec().expect("write DXF");
            let mut read = acadrust::DxfReader::from_reader(Cursor::new(dxf)).unwrap().read().expect("read DXF");
            for (from, doc) in [("made by a caller", &mut made), ("read from a DXF", &mut read)] {
                assert_eq!(data_of(doc, field).records().len(), 2, "{version:?}, {from}: the document has both");
                let mut class = doc.classes.get_by_name("FIELD").expect("the class").clone();
                class.proxy_flags = ProxyFlags(1152);
                doc.classes.add_or_update(class);
                let written: Vec<_> = blocks_of(&write(doc), field.value()).into_iter().map(|(_, bytes)| bytes).collect();
                if written != [vec![70, 1, 0], vec![70, 2, 0]] { wrong.push(format!("{version:?}, {from}: {written:X?}")); }
            }
        }
        assert!(wrong.is_empty(), "not two blocks\n{}", wrong.join("\n"));
    }

    /// From AC1021 to AC1027 a text has its columns in a block of ACAD.
    #[test]
    fn the_block_beside_a_texts_columns_stays() {
        let mut wrong = Vec::new();
        for version in [AC1021, AC1024, AC1027] {
            let mut doc = CadDocument::with_version(version);
            let apps = held_beside(&mut doc, "ACAD");
            let mut text = MText::with_value("Text", Vector3::ZERO);
            text.column_data.column_type = 1;
            (text.column_data.column_count, text.column_data.width, text.column_data.gutter) = (2, 5.25, 1.25);
            text.common.extended_data.raw_dwg_eed.push((apps[0].value(), vec![70, 5, 0]));
            let handle = doc.add_entity(EntityType::MText(Box::new(text))).unwrap().value();
            let mut source = write(&doc);
            let stored = give(&mut source, handle, true, apps);
            assert!(stored.len() == 2 && stored.iter().any(|(_, bytes)| *bytes == [70, 5, 0]), "{version:?}: the source, {stored:X?}");
            wrong.extend(not_given_back(&format!("{version:?}"), &source, handle, true, &stored, recolour));
        }
        assert_given_back(wrong);
    }

    fn put_dimension_style(doc: &mut CadDocument, handle: Handle) {
        let mut style = DimStyle::new("Holder");
        style.handle = handle;
        doc.dim_styles.add(style).unwrap();
    }

    #[test]
    fn blocks_on_a_dimension_style_keep_their_places() { own_data(put_dimension_style).check(); }

    #[test]
    fn the_annotative_mark_of_a_dimension_style_behind_another_block_stays() {
        let blocks = [opaque(), (true, in_braces("AnnotativeData", [1, 1]))];
        check_stored("AcadAnnotative", put_dimension_style, &[AC1015, AC1018, AC1032], &blocks, &NOTHING);
    }

    /// A record of a program that builds on the drawing's own, an object and,
    /// before AC1018, an entity: its class body is kept as bytes.
    #[cfg(feature = "arch")]
    #[test]
    fn two_blocks_on_a_record_of_a_toolset_both_stay() {
        let mut wrong = Vec::new();
        for (version, entity) in [(AC1015, false), (AC1018, false), (AC1032, false), (AC1015, true)] {
            let [name, cpp] = if entity { ["AEC_WALL", "AecDbWall"] } else { ["AEC_WALL_STYLE", "AecDbWallStyle"] };
            let mut doc = CadDocument::with_version(version);
            let app = other_app(&mut doc);
            doc.dwg_source_version = Some(version);
            doc.classes.clear();
            let mut class = if entity { DxfClass::new_entity(name, cpp) } else { DxfClass::new(name, cpp) };
            class.class_number = RAW_CLASS;
            doc.classes.push_preserving(class);
            let stored = vec![(app, vec![70, 1, 0]), (app, vec![200, 1, 2]), (app, vec![70, 2, 0])];
            let record = raw_record_with_data(&doc, RAW_CLASS, entity, 0, &stored, |w| w.write_bit_long(300));
            let source = record.write_into(doc, name, entity);
            assert!(record.is_kept_in(&source), "{version:?}, {name}: the source");
            let read = read_ordinary(&source);
            let handle = Handle::new(record.handle);
            let is_known = if entity { matches!(read.get_entity(handle), Some(EntityType::Extended(_))) } else { matches!(read.objects.get(&handle), Some(ObjectType::Arch(_))) };
            assert!(is_known, "{version:?}, {name}: not taken for a toolset's record");
            wrong.extend(not_given_back(&format!("{version:?}, {name}"), &source, record.handle, entity, &stored, |_, _| {}));
        }
        assert_given_back(wrong);
    }

    /// Two blocks of a layer's transparency that read the same and have other
    /// bytes: the first taken out, the second stays by its bytes; both taken
    /// out, neither comes back.
    #[test]
    fn a_block_of_a_layers_transparency_that_a_caller_takes_out_goes() {
        let text = |text: &str| (true, vec![XDataValue::String(text.into())]);
        let mut wrong = Vec::new();
        for version in [AC1015, AC1018] {
            let (mut source, record, stored) = blocks_on("AcCmTransparency", put_layer, version, &[text("own"), text("oth")]);
            let second = paged(Some("own"));
            put(&mut source, record, &stored[1].1, &second);
            assert_eq!(blocks_of(&source, record), [stored[0].clone(), (stored[0].0, second.clone())], "{version:?}: the source");
            for ((way, read), removed) in ALL_WAYS.into_iter().flat_map(|way| [(way, 1), (way, 2)]) {
                let mut doc = read(&source);
                let data = data_of(&mut doc, Handle::new(record));
                assert_eq!(data.records().len(), 2, "{version:?}, read {way}: the document has both");
                for _ in 0..removed { data.remove_record("AcCmTransparency").expect("a record"); }
                let written: Vec<_> = blocks_of(&write(&doc), record).into_iter().map(|(_, bytes)| bytes).collect();
                let expected = if removed == 1 { vec![second.clone()] } else { Vec::new() };
                if written != expected { wrong.push(format!("{version:?}, read {way}, {removed} taken out: {written:X?}")); }
            }
        }
        assert!(wrong.is_empty(), "not the blocks that were left\n{}", wrong.join("\n"));
    }
}

/// Records that the library has a reason of its own to change on the way from
/// one file to the next: the widths of a polyline, the ids of its corners, and
/// the mark of an older version. Where nobody changed them and the drawing is
/// read as it is stored, they come back as they were stored.
///
/// A test whose name begins with `control_` holds what stays as it is beside
/// that, in the ordinary read and in another format.
mod untouched {
    use super::*;
    use acadrust::entities::acis::{primitives::build_box, SabWriter, SatRecord, SatVersion};
    use acadrust::entities::solid3d::AcisData;
    use super::numbers_of_records_in_the_list_of_classes::stated_and_held;
    use super::blocks_in_their_places::{blocks_of, blocks_of_entity, held_beside, places, put, Block, Read, ALL_WAYS};
    use acadrust::entities::{
        Dimension, EmbeddedEntity, EntityCommon, Light, LwPolyline, LwVertex, R12EntityMetadata, Solid3D, Surface, SurfaceData,
        SurfaceKind, UnderlayDefinition,
    };
    use acadrust::io::dwg::dwg_stream_readers::object_reader::associative::read_associative_data;
    use acadrust::io::dwg::dwg_stream_readers::object_reader::entities::{
        read_attribute_definition, read_lwpolyline, read_mtext, read_polyline2d, read_vertex2d,
    };
    use acadrust::objects::{
        Assoc2dConstraintGroup, AssocAction, AssocActionBody, AssocAnnotationActionBody, AssocAnnotationKind,
        AssocCurveValue, AssocDependency, AssocEdgeActionParam, AssocEvalValue, AssocEvalVariant, AssocImpliedSurfaceActionBody,
        AssocGeomDependency, AssocNetwork, AssocPersistentSubentId,
        AssocSurfaceActionBody, AssocSurfaceActionKind, AssocValueParam, AssocValueParamVariable, AssocVariable, AssociativeData, AssociativeObject,
        DynamicBlockData, DynamicBlockObject, SolidHistoryBrep, SolidHistoryNodeBase, SolidHistoryOperation, SolidHistorySweep, XRecordValue,
    };
    use acadrust::DxfVersion::{AC1009, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032};
    use acadrust::{DxfReader, DxfWriter};

    // ── What is changed in a written file, and how two files are compared ───

    /// The same for a text, as the format spells it.
    fn put_text(file: &mut Vec<u8>, version: DxfVersion, handle: u64, from: &str, to: &str) {
        let spelt = |text: &str| -> Vec<u8> {
            if version >= AC1021 { text.encode_utf16().flat_map(u16::to_le_bytes).collect() } else { text.into() }
        };
        put(file, handle, &spelt(from), &spelt(to));
    }

    /// A real that the library writes as the number 1 in two bits, in the
    /// long form that the format allows as well: it shows whether a record is
    /// the stored one or one with the same meaning.
    fn put_long_one(file: &mut Vec<u8>, handle: u64) {
        put(file, handle, &1.5_f64.to_le_bytes(), &1.0_f64.to_le_bytes());
    }

    /// What a save of `source`, read as it is stored and changed by nobody,
    /// does not give back: the read is refused, or a record is another one.
    fn alterations(source: &[u8], records: &[(&str, u64)]) -> Vec<String> {
        let document = match read_as_stored(source, ReadMode::Ordinary) {
            Ok(document) => document,
            Err(error) => return vec![format!("the drawing is refused: {error}")],
        };
        let written = write(&document);
        let [before, after] = [source, &written].map(|file| RawDrawing::read(file).inventory());
        let mut found: Vec<_> = records.iter().filter(|(_, handle)| {
            !after.contains_key(handle) || record_bytes(source, *handle) != record_bytes(&written, *handle)
        }).map(|(name, handle)| format!("{name} {handle:X} is not the stored one")).collect();
        if before != after { found.push(difference(&before, &after)); }
        found
    }

    fn assert_unaltered(found: Vec<String>) {
        assert!(found.is_empty(), "nobody changed the drawing, and\n{}", found.join("\n"));
    }

    fn converted(source: &[u8], version: DxfVersion) -> Vec<u8> {
        let mut doc = read_as_stored(source, ReadMode::Ordinary).expect("read as stored");
        doc.version = version;
        write(&doc)
    }

    // ── A polyline's default widths ─────────────────────────────────────────

    type Widths = (f64, f64);
    const DEFAULTS: Widths = (0.2, 0.1);
    /// A head that runs to a point, a thin line, a part that widens from a
    /// point, and one with a width at both ends. The last corner begins no
    /// segment.
    const OWN: [Widths; 5] = [(0.2, 0.0), (0.0, 0.0), (0.0, 0.5), (0.3, 0.4), (0.0, 0.0)];
    const NONE: [Widths; 5] = [(0.0, 0.0); 5];
    const CORNERS: [u64; 5] = [0x53220, 0x53330, 0x53550, 0x53660, 0x53770];

    /// A polyline with default widths, whose corners have `widths`.
    fn wide(version: DxfVersion, widths: [Widths; 5]) -> Vec<u8> {
        let mut polyline = Polyline2D::new();
        polyline.common.handle = Handle::new(POLYLINE);
        polyline.seqend_handle = Some(Handle::new(POLYLINE_END));
        (polyline.start_width, polyline.end_width) = DEFAULTS;
        for (at, (handle, (start, end))) in CORNERS.into_iter().zip(widths).enumerate() {
            let mut corner = Vertex2D::new(Vector3::new(at as f64, 0.0, 0.0));
            corner.handle = Handle::new(handle);
            (corner.start_width, corner.end_width) = (start, end);
            polyline.vertices.push(corner);
        }
        let mut doc = CadDocument::with_version(version);
        doc.add_entity(EntityType::Polyline2D(polyline)).unwrap();
        let source = write(&doc);
        assert_eq!(stored_widths(&source), (DEFAULTS, widths.to_vec()), "{version:?}: the source");
        source
    }

    /// The default widths and those of each corner, by the file's records.
    fn stored_widths(file: &[u8]) -> (Widths, Vec<Widths>) {
        let raw = RawDrawing::read(file);
        let (code, mut frame) = raw.record(POLYLINE);
        raw.objects.read_common_entity_data(&mut frame, code);
        let polyline = read_polyline2d(&mut frame, raw.dwg_version());
        let corners = CORNERS.map(|handle| {
            let (code, mut frame) = raw.record(handle);
            raw.objects.read_common_entity_data(&mut frame, code);
            let corner = read_vertex2d(&mut frame, raw.dwg_version());
            (corner.start_width, corner.end_width)
        });
        ((polyline.start_width, polyline.end_width), corners.to_vec())
    }

    fn polyline(doc: &mut CadDocument) -> &mut Polyline2D {
        let Some(EntityType::Polyline2D(polyline)) = doc.get_entity_mut(Handle::new(POLYLINE)) else {
            panic!("the polyline is gone")
        };
        polyline
    }

    #[test]
    fn a_polylines_default_widths_are_written_back_beside_a_corners_own() {
        let records = [("the polyline", POLYLINE), ("its first corner", CORNERS[0]), ("its end marker", POLYLINE_END)];
        assert_unaltered(STRUCTURED.into_iter().flat_map(|version| {
            let source = wide(version, OWN);
            let mut found = alterations(&source, &records);
            if !found.is_empty() {
                found.push(format!("the widths written: {:?}", stored_widths(&rewrite_stored(&source))));
            }
            found.into_iter().map(move |found| format!("{version:?}: {found}"))
        }).collect());
    }

    #[test]
    fn the_ordinary_read_keeps_a_polylines_default_widths_beside_a_corners_own() {
        let wrong: Vec<_> = STRUCTURED.into_iter().filter_map(|version| {
            let mut doc = read_ordinary(&wide(version, OWN));
            let written = stored_widths(&write(&doc)).0;
            let read = polyline(&mut doc);
            let read = (read.start_width, read.end_width);
            ([read, written] != [DEFAULTS; 2]).then(|| format!("{version:?}: read {read:?}, written {written:?}"))
        }).collect();
        assert!(wrong.is_empty(), "the stored default widths are {DEFAULTS:?}\n{}", wrong.join("\n"));
    }

    #[test]
    fn a_polylines_default_widths_go_into_another_format_as_stored() {
        let wrong: Vec<_> = [(AC1015, AC1032), (AC1018, AC1032), (AC1032, AC1018)].into_iter().filter_map(|(from, to)| {
            let written = stored_widths(&converted(&wide(from, OWN), to));
            (written != (DEFAULTS, OWN.to_vec())).then(|| format!("{from:?} to {to:?}: {written:?}"))
        }).collect();
        assert!(wrong.is_empty(), "the stored default widths are {DEFAULTS:?}\n{}", wrong.join("\n"));
    }

    /// A caller moves a corner, so the polyline is written anew.
    #[test]
    fn a_polyline_whose_corner_a_caller_moves_keeps_its_default_widths() {
        let mut wrong = Vec::new();
        for from in STRUCTURED {
            for (way, read) in ALL_WAYS {
                for to in [from, if from == AC1032 { AC1018 } else { AC1032 }] {
                    let mut doc = read(&wide(from, OWN));
                    polyline(&mut doc).vertices[1].location.y = 4.25;
                    let held = polyline(&mut doc);
                    let held = (held.start_width, held.end_width);
                    doc.version = to;
                    let file = write(&doc);
                    let raw = RawDrawing::read(&file);
                    let (code, mut frame) = raw.record(CORNERS[1]);
                    raw.objects.read_common_entity_data(&mut frame, code);
                    assert_eq!(read_vertex2d(&mut frame, raw.dwg_version()).y, 4.25, "{from:?} to {to:?}: the caller's change");
                    let written = stored_widths(&file);
                    if held != DEFAULTS || written != (DEFAULTS, OWN.to_vec()) {
                        wrong.push(format!("{from:?} to {to:?}, read {way}: the document has {held:?}, the file {written:?}"));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "the stored default widths are {DEFAULTS:?}\n{}", wrong.join("\n"));
    }

    #[test]
    fn control_the_default_widths_that_a_caller_gives_are_written() {
        for version in STRUCTURED {
            for given in [(0.4, 0.3), (0.0, 0.0)] {
                let mut doc = read_as_stored(&wide(version, OWN), ReadMode::Ordinary).unwrap();
                let polyline = polyline(&mut doc);
                (polyline.start_width, polyline.end_width) = given;
                polyline.vertices[1].start_width = 0.7;
                let mut expected = OWN.to_vec();
                expected[1].0 = 0.7;
                assert_eq!(stored_widths(&write(&doc)), (given, expected), "{version:?}");
            }
        }
    }

    #[test]
    fn control_default_widths_stay_where_no_corner_has_one() {
        for version in STRUCTURED {
            let source = wide(version, NONE);
            for written in [rewrite_stored(&source), rewrite_ordinary(&source)] {
                assert_eq!(stored_widths(&written), (DEFAULTS, NONE.to_vec()), "{version:?}");
            }
        }
    }

    // How such a polyline is drawn. Four places give a segment the default
    // where its corner has no width: three that write a DXF, and the renderer.

    /// The widths of the segments of the one polyline of a DXF, and whether
    /// it is an LWPOLYLINE.
    fn dxf_widths(writer: DxfWriter<'_>) -> (bool, Vec<Widths>) {
        let bytes = writer.write_to_vec().expect("write DXF");
        let doc = DxfReader::from_reader(Cursor::new(bytes)).unwrap().read().expect("read DXF");
        let mut found: Vec<_> = doc.entities().filter_map(|entity| match entity {
            EntityType::Polyline2D(p) => Some((false, p.vertices.iter().map(|v| (v.start_width, v.end_width)).collect())),
            EntityType::LwPolyline(p) => Some((true, p.vertices.iter().map(|v| (v.start_width, v.end_width)).collect())),
            _ => None,
        }).collect();
        assert_eq!(found.len(), 1, "one polyline in the DXF");
        found.remove(0)
    }

    /// The width with which each segment begins and ends, corner by corner,
    /// as `place` draws a polyline that was read from a DWG in the ordinary
    /// way. The last corner begins no segment.
    fn check_drawn(place: fn(CadDocument) -> Vec<Widths>, widths: [Widths; 5], expected: [Widths; 4]) {
        let wrong: Vec<_> = STRUCTURED.into_iter().filter_map(|version| {
            let drawn = place(read_ordinary(&wide(version, widths)));
            (drawn[..4] != expected).then(|| format!("{version:?}: drawn {:?}, not {expected:?}", &drawn[..4]))
        }).collect();
        assert!(wrong.is_empty(), "with corners of {widths:?} a segment is drawn with another width\n{}", wrong.join("\n"));
    }

    const OWN_SEGMENTS: [Widths; 4] = [OWN[0], OWN[1], OWN[2], OWN[3]];

    fn as_polyline(doc: CadDocument) -> Vec<Widths> {
        let (light, widths) = dxf_widths(DxfWriter::new(&doc));
        assert!(!light, "a polyline read from a file stays a POLYLINE");
        widths
    }

    /// A polyline whose corners have no handles is one that a caller made, and
    /// is written as an LWPOLYLINE.
    fn as_lwpolyline(mut doc: CadDocument) -> Vec<Widths> {
        for corner in &mut polyline(&mut doc).vertices { corner.handle = Handle::NULL; }
        let (light, widths) = dxf_widths(DxfWriter::new(&doc));
        assert!(light, "a polyline whose corners have no handles becomes an LWPOLYLINE");
        widths
    }

    fn in_release_12(doc: CadDocument) -> Vec<Widths> { dxf_widths(DxfWriter::new(&doc).with_version(AC1009)).1 }

    #[test]
    fn control_a_dxf_polyline_draws_each_segment_by_its_own_width() { check_drawn(as_polyline, OWN, OWN_SEGMENTS); }

    #[test]
    fn control_a_dxf_lwpolyline_draws_each_segment_by_its_own_width() { check_drawn(as_lwpolyline, OWN, OWN_SEGMENTS); }

    #[test]
    fn control_a_dxf_of_release_12_draws_each_segment_by_its_own_width() { check_drawn(in_release_12, OWN, OWN_SEGMENTS); }

    #[test]
    fn a_dxf_polyline_is_drawn_by_its_default_where_no_corner_has_a_width() { check_drawn(as_polyline, NONE, [DEFAULTS; 4]); }

    #[test]
    fn a_dxf_polyline_of_release_12_is_drawn_by_its_default_where_no_corner_has_a_width() {
        check_drawn(in_release_12, NONE, [DEFAULTS; 4]);
    }

    #[test]
    fn control_a_dxf_lwpolyline_is_drawn_by_its_default_where_no_corner_has_a_width() {
        check_drawn(as_lwpolyline, NONE, [DEFAULTS; 4]);
    }

    #[cfg(feature = "render")]
    fn rendered(doc: CadDocument) -> Vec<Widths> {
        use acadrust::render::{compile, CompileOptions};
        let scene = compile(&doc, &CompileOptions::default());
        let mut widths = vec![(0.0, 0.0); 4];
        for triangle in scene.fills.iter().flat_map(|fill| fill.triangles.chunks_exact(3)) {
            let first = triangle.iter().map(|point| point.x).fold(f64::INFINITY, f64::min);
            let (start, end): &mut Widths = &mut widths[first as usize];
            for point in triangle {
                let side = if point.x == first { &mut *start } else { &mut *end };
                *side = side.max(2.0 * point.y.abs());
            }
        }
        widths
    }

    #[cfg(feature = "render")]
    #[test]
    fn control_the_renderer_draws_each_segment_by_its_own_width() { check_drawn(rendered, OWN, OWN_SEGMENTS); }

    /// Each segment goes from the first default to the second, as in a DXF.
    #[cfg(feature = "render")]
    #[test]
    fn the_renderer_draws_each_segment_by_both_defaults_where_no_corner_has_a_width() { check_drawn(rendered, NONE, [DEFAULTS; 4]); }

    /// A limit: a drawing of AC1009 is read by way of a DXF, whose reader gives
    /// the defaults up where a corner has a width. The corners keep theirs.
    #[test]
    fn limit_a_polylines_default_widths_are_lost_in_ac1009() {
        let defaults = (2.0625, 1.0625);
        let mut line = Polyline2D::new();
        (line.start_width, line.end_width) = defaults;
        for (at, widths) in [(0.0, 0.0), (0.3125, 0.4375), (0.0, 0.0)].into_iter().enumerate() {
            let mut corner = Vertex2D::new(Vector3::new(at as f64, 0.0, 0.0));
            (corner.start_width, corner.end_width) = widths;
            line.vertices.push(corner);
        }
        let mut doc = CadDocument::with_version(AC1009);
        doc.add_entity(EntityType::Polyline2D(line)).unwrap();
        let source = write(&doc);
        let holds = |file: &[u8], real: f64| file.windows(8).any(|bytes| bytes == real.to_le_bytes());
        assert!(holds(&source, defaults.0) && holds(&source, defaults.1), "the source has the defaults");
        let written = rewrite_ordinary(&source);
        assert!(!holds(&written, defaults.0) && !holds(&written, defaults.1), "the defaults have come back");
        assert!(holds(&written, 0.3125) && holds(&written, 0.4375), "the corner's own widths");
    }

    // ── The ids of a polyline's corners ─────────────────────────────────────

    // From AC1024 on the ids are in the polyline. Before that they are in a
    // record of its extension dictionary: a name, then the count of the
    // numbers, itself among them, and the ids.

    const IDS: &str = "VERTEXIDENTIFIER";
    /// The name that the source is written with, so that the library leaves
    /// the record alone then.
    const HIDDEN_IDS: &str = "VERTEXIDENTIFIEX";
    const STORED_IDS: [i32; 3] = [6, 7, 8];
    const BEFORE_AC1024: [DxfVersion; 3] = [AC1015, AC1018, AC1021];
    const FROM_AC1024: [DxfVersion; 3] = [AC1024, AC1027, AC1032];

    fn ids_entries(name: &str) -> Vec<XRecordEntry> {
        let numbers = [4].into_iter().chain(STORED_IDS).flat_map(i32::to_le_bytes).collect();
        vec![XRecordEntry::string(102, name), XRecordEntry::new(310, XRecordValue::Chunk(numbers))]
    }

    fn other_entries() -> [XRecordEntry; 2] { [XRecordEntry::string(102, "OTHER"), XRecordEntry::int32(90, 5)] }

    struct WithIds {
        file: Vec<u8>,
        polyline: u64,
        dictionary: u64,
        record: u64,
    }

    impl WithIds {
        /// A polyline of `corners` corners with a record of three ids, beside
        /// other entries or alone; with `own`, the ids are in it as well.
        fn new(version: DxfVersion, corners: usize, others: bool, own: bool) -> Self {
            let own = if own { STORED_IDS.to_vec() } else { vec![0; corners] };
            Self::with_own(version, &own, others)
        }

        /// The same with a corner for each of the ids `own` in the polyline.
        fn with_own(version: DxfVersion, own: &[i32], others: bool) -> Self {
            let mut light = LwPolyline::new();
            light.elevation = 1.5;
            for (at, id) in own.iter().enumerate() {
                let mut corner = LwVertex::from_coords(10.0 * at as f64, 0.0);
                corner.vertex_id = *id;
                light.vertices.push(corner);
            }
            let mut doc = CadDocument::with_version(version);
            let polyline = doc.add_entity(EntityType::LwPolyline(light)).unwrap();
            let record = doc.ensure_xrecord(polyline, STYLE_ROUNDTRIP);
            let dictionary = doc.extension_dictionary_handle(polyline).unwrap().value();
            let mut entries = ids_entries(HIDDEN_IDS);
            if others { entries.extend(other_entries()); }
            doc.xrecord_mut(polyline, STYLE_ROUNDTRIP).unwrap().entries = entries;
            let mut file = write(&doc);
            let (polyline, record) = (polyline.value(), record.value());
            put_text(&mut file, version, record, HIDDEN_IDS, IDS);
            // Before AC1018 every entity is written anew.
            if version >= AC1018 { put_long_one(&mut file, polyline); }
            let source = Self { file, polyline, dictionary, record };
            let mut entries = ids_entries(IDS);
            if others { entries.extend(other_entries()); }
            assert_eq!(source.stored_in(&source.file), Some(entries), "{version:?}: the source");
            assert_eq!(source.ids_in(&source.file), own, "{version:?}: the source");
            source
        }

        /// The entries of the record that the polyline's dictionary names.
        fn stored_in(&self, file: &[u8]) -> Option<Vec<XRecordEntry>> {
            let raw = RawDrawing::read(file);
            let (code, mut frame) = raw.record(self.polyline);
            let dictionary = raw.objects.read_common_entity_data(&mut frame, code).xdictionary_handle
                .filter(|dictionary| *dictionary != 0)?;
            Some(raw.xrecord(*raw.dictionary(dictionary).get(STYLE_ROUNDTRIP)?))
        }

        fn ids_in(&self, file: &[u8]) -> Vec<i32> {
            let raw = RawDrawing::read(file);
            let (code, mut frame) = raw.record(self.polyline);
            raw.objects.read_common_entity_data(&mut frame, code);
            let light = read_lwpolyline(&mut frame, raw.dwg_version());
            light.vertices.iter().map(|corner| corner.vertex_id).collect()
        }

        fn alterations(&self, what: &str) -> Vec<String> {
            let records = [("the polyline", self.polyline), ("its dictionary", self.dictionary), ("the record of ids", self.record)];
            alterations(&self.file, &records).into_iter().map(|found| format!("{what}: {found}")).collect()
        }
    }

    fn ids_of(doc: &CadDocument, polyline: u64) -> Vec<i32> {
        let Some(EntityType::LwPolyline(light)) = doc.get_entity(Handle::new(polyline)) else { panic!("the polyline is gone") };
        light.vertices.iter().map(|corner| corner.vertex_id).collect()
    }

    /// The two marks by which the tests below see a loss: the polyline that
    /// the library writes anew has another record than the stored one.
    #[test]
    fn control_a_polyline_that_a_caller_takes_is_written_in_the_librarys_own_form() {
        for version in [AC1018, AC1021, AC1024, AC1027, AC1032] {
            let source = WithIds::new(version, 3, false, false);
            let mut doc = read_ordinary(&source.file);
            assert!(doc.get_entity_mut(Handle::new(source.polyline)).is_some());
            assert!(record_bytes(&write(&doc), source.polyline) != record_bytes(&source.file, source.polyline), "{version:?}");
        }
    }

    #[test]
    fn a_polyline_whose_ids_are_in_a_record_is_written_back_as_stored() {
        assert_unaltered([AC1018, AC1021].into_iter().flat_map(|version| [false, true].into_iter().flat_map(move |others| {
            WithIds::new(version, 3, others, false).alterations(&format!("{version:?}, other entries {others}"))
        })).collect());
    }

    #[test]
    fn a_record_with_ids_for_fewer_corners_is_written_back_as_stored() {
        assert_unaltered(BEFORE_AC1024.into_iter().flat_map(|version| [false, true].into_iter().flat_map(move |others| {
            WithIds::new(version, 4, others, false).alterations(&format!("{version:?}, other entries {others}"))
        })).collect());
    }

    fn check_from_ac1024(others: bool) {
        assert_unaltered(FROM_AC1024.into_iter().flat_map(|version| [false, true].into_iter().flat_map(move |own| {
            WithIds::new(version, 3, others, own).alterations(&format!("{version:?}, ids in the polyline {own}"))
        })).collect());
    }

    #[test]
    fn a_record_of_ids_alone_is_written_back_from_ac1024_on() { check_from_ac1024(false); }

    #[test]
    fn a_record_of_ids_and_other_entries_is_written_back_from_ac1024_on() { check_from_ac1024(true); }

    #[test]
    fn control_before_ac1018_a_record_of_ids_that_fits_is_written_back() {
        for others in [false, true] {
            assert_unaltered(WithIds::new(AC1015, 3, others, false).alterations(&format!("other entries {others}")));
        }
    }

    #[test]
    fn control_a_polyline_that_a_caller_changes_keeps_its_record_of_ids() {
        for (version, others) in [AC1015, AC1018, AC1021].into_iter().flat_map(|version| [(version, false), (version, true)]) {
            let source = WithIds::new(version, 3, others, false);
            let mut doc = read_as_stored(&source.file, ReadMode::Ordinary).unwrap();
            let Some(EntityType::LwPolyline(light)) = doc.get_entity_mut(Handle::new(source.polyline)) else { panic!("{version:?}") };
            light.vertices[1].location.y = 4.25;
            let written = write(&doc);
            let raw = RawDrawing::read(&written);
            let (code, mut frame) = raw.record(source.polyline);
            raw.objects.read_common_entity_data(&mut frame, code);
            assert_eq!(read_lwpolyline(&mut frame, raw.dwg_version()).vertices[1].y, 4.25, "{version:?}: the caller's change");
            for record in [source.dictionary, source.record] {
                assert!(record_bytes(&written, record) == record_bytes(&source.file, record), "{version:?}: {record:X}");
            }
        }
    }

    /// The handles of the polyline's dictionary and of the record in it.
    fn link_of(file: &[u8], polyline: u64) -> Option<(u64, u64)> {
        let raw = RawDrawing::read(file);
        let (code, mut frame) = raw.record(polyline);
        let dictionary = raw.objects.read_common_entity_data(&mut frame, code).xdictionary_handle.filter(|handle| *handle != 0)?;
        Some((dictionary, *raw.dictionary(dictionary).get(STYLE_ROUNDTRIP)?))
    }

    /// From AC1024 on nothing takes the ids of the record into the polyline.
    /// Where the polyline has none, or others, or another number of them, the
    /// record holds what stands nowhere else.
    #[test]
    fn a_record_of_ids_that_the_polyline_does_not_have_stays_from_ac1024_on() {
        let mut lost = Vec::new();
        for version in FROM_AC1024 {
            for (own, others) in [&[0, 0, 0][..], &[1, 2, 3], &[1, 2], &[1, 2, 3, 4]].into_iter().flat_map(|own| [(own, false), (own, true)]) {
                let source = WithIds::with_own(version, own, others);
                let stored = (link_of(&source.file, source.polyline), source.stored_in(&source.file), own.to_vec());
                assert_eq!(stored.0, Some((source.dictionary, source.record)), "{version:?}: the source");
                for (way, read) in ALL_WAYS {
                    for changed in [false, true] {
                        let doc = read(&source.file);
                        let written = if changed { recoloured(doc, source.polyline).expect("write") } else { write(&doc) };
                        if changed { assert_eq!(colour_in(&written, source.polyline), RED, "the caller's change"); }
                        let held = (link_of(&written, source.polyline), source.stored_in(&written), source.ids_in(&written));
                        if held != stored { lost.push(format!("{version:?}, {own:?}, read {way}, changed {changed}: {held:X?}")); }
                    }
                }
            }
        }
        assert_kept(lost);
    }

    #[test]
    fn control_before_ac1024_the_ordinary_read_keeps_a_record_with_ids_for_fewer_corners() {
        for (version, others) in BEFORE_AC1024.into_iter().flat_map(|version| [(version, false), (version, true)]) {
            let source = WithIds::new(version, 4, others, false);
            let written = rewrite_ordinary(&source.file);
            assert_eq!(source.stored_in(&written), source.stored_in(&source.file), "{version:?}");
            assert_eq!(link_of(&written, source.polyline), Some((source.dictionary, source.record)), "{version:?}");
        }
    }

    /// The record repeats the polyline's ids until a caller gives it others.
    #[test]
    fn a_record_of_ids_stays_where_a_caller_gives_the_polyline_other_ids() {
        let mut lost = Vec::new();
        for version in FROM_AC1024 {
            let source = WithIds::new(version, 3, true, true);
            for (way, read) in ALL_WAYS {
                let mut doc = read(&source.file);
                let Some(EntityType::LwPolyline(light)) = doc.get_entity_mut(Handle::new(source.polyline)) else { panic!("the polyline") };
                for (corner, id) in light.vertices.iter_mut().zip([21, 22, 23]) { corner.vertex_id = id; }
                let written = write(&doc);
                assert_eq!(source.ids_in(&written), [21, 22, 23], "{version:?}, read {way}: the caller's ids");
                if source.stored_in(&written) != source.stored_in(&source.file) { lost.push(format!("{version:?}, read {way}")); }
            }
        }
        assert_kept(lost);
    }

    /// A DXF of the drawing's own release, and a record that is encoded for
    /// another program in a newer format, tell the ids as well.
    #[test]
    fn control_ids_go_into_a_dxf_and_into_a_record_encoded_by_itself() {
        for version in BEFORE_AC1024 {
            let source = WithIds::new(version, 3, false, false);
            for (way, read) in ALL_WAYS {
                let mut doc = read(&source.file);
                let dxf = DxfWriter::new(&doc).write_to_vec().expect("write DXF");
                let back = DxfReader::from_reader(Cursor::new(dxf)).unwrap().read().expect("read DXF");
                let ids = back.entities().find_map(|entity| match entity {
                    EntityType::LwPolyline(light) => Some(light.vertices.iter().map(|corner| corner.vertex_id).collect::<Vec<_>>()),
                    _ => None,
                });
                let numbers = [4].into_iter().chain(STORED_IDS).flat_map(i32::to_le_bytes).collect();
                let entry = XRecordEntry::new(310, XRecordValue::Chunk(numbers));
                let in_record = back.objects.values().any(|object| matches!(object, ObjectType::XRecord(record) if record.entries.contains(&entry)));
                assert!(ids == Some(STORED_IDS.to_vec()) || in_record, "{version:?}, read {way}: the DXF has {ids:?}, and no record of them");

                doc.version = AC1032;
                let handle = Handle::new(source.polyline);
                let record = DwgWriter::encode_records(&doc, [handle]).unwrap().remove(&handle).expect("the record");
                let file = write(&doc);
                assert_eq!(source.ids_in(&file), STORED_IDS, "{version:?}, read {way}: the file");
                let written = record_bytes(&file, source.polyline);
                assert!(!places(&written, &record.data).is_empty(), "{version:?}, read {way}: the record by itself is another one");
            }
        }
    }

    // What the library makes of the ids elsewhere.

    #[test]
    fn control_the_ordinary_read_gives_a_polyline_its_ids_from_the_record() {
        for version in BEFORE_AC1024 {
            for others in [false, true] {
                let source = WithIds::new(version, 3, others, false);
                assert_eq!(ids_of(&read_ordinary(&source.file), source.polyline), STORED_IDS, "{version:?}");
                assert_eq!(source.stored_in(&rewrite_ordinary(&source.file)), source.stored_in(&source.file), "{version:?}");
            }
        }
    }

    /// The record's ids are the polyline's own, so nothing is lost with it.
    #[test]
    fn control_the_ordinary_read_drops_the_record_of_ids_from_ac1024_on() {
        for version in FROM_AC1024 {
            for others in [false, true] {
                let source = WithIds::new(version, 3, others, true);
                let written = rewrite_ordinary(&source.file);
                assert_eq!(source.ids_in(&written), STORED_IDS, "{version:?}");
                // One with another entry beside the ids is kept whole.
                let whole = others.then(|| [ids_entries(IDS), other_entries().to_vec()].concat());
                assert_eq!(source.stored_in(&written), whole, "{version:?}");
                if others {
                    assert!(record_bytes(&written, source.record) == record_bytes(&source.file, source.record), "{version:?}: the record");
                }
            }
        }
    }

    #[test]
    fn control_a_drawing_read_as_stored_takes_its_ids_into_another_format() {
        for (version, others) in [(AC1015, false), (AC1018, false), (AC1018, true), (AC1021, true)] {
            let source = WithIds::new(version, 3, others, false);
            let newer = converted(&source.file, AC1032);
            assert_eq!(source.ids_in(&newer), STORED_IDS, "{version:?} to AC1032");
            assert_eq!(source.stored_in(&newer), others.then(|| other_entries().to_vec()), "{version:?} to AC1032");
        }
        let source = WithIds::new(AC1032, 3, true, true);
        assert_eq!(source.stored_in(&converted(&source.file, AC1018)), source.stored_in(&source.file), "AC1032 to AC1018");
    }

    /// Each corner that was read keeps its id, a caller's own corner gets none
    /// of theirs.
    #[test]
    fn control_ids_go_into_a_newer_format_with_the_corners_they_belong_to() {
        type Edit = fn(&mut Vec<LwVertex>);
        let edits: [(&str, Edit, &[i32]); 3] = [
            ("one taken out and another put in", |corners| { corners.remove(0); corners.push(LwVertex::from_coords(40.0, 5.0)); }, &[7, 8, 0]),
            ("one put in between", |corners| corners.insert(1, LwVertex::from_coords(4.0, 5.0)), &[6, 0, 7, 8]),
            ("one taken out", |corners| { corners.remove(1); }, &[6, 8]),
        ];
        let mut wrong = Vec::new();
        for (version, (what, edit, expected)) in [AC1018, AC1021].into_iter().flat_map(|version| edits.map(|edit| (version, edit))) {
            let source = WithIds::new(version, 3, false, false);
            for (way, read) in ALL_WAYS {
                let mut doc = read(&source.file);
                let Some(EntityType::LwPolyline(light)) = doc.get_entity_mut(Handle::new(source.polyline)) else { panic!("the polyline") };
                edit(&mut light.vertices);
                doc.version = AC1032;
                let ids = source.ids_in(&write(&doc));
                let right = ids.len() == expected.len()
                    && ids.iter().zip(expected).all(|(id, is)| if *is == 0 { !STORED_IDS.contains(id) } else { id == is });
                if !right { wrong.push(format!("{version:?}, read {way}, {what}: {ids:?}, not {expected:?}")); }
            }
        }
        assert!(wrong.is_empty(), "ids on other corners, or lost\n{}", wrong.join("\n"));
    }

    #[test]
    fn control_ids_that_a_caller_gives_go_into_the_record() {
        for version in BEFORE_AC1024 {
            let source = WithIds::new(version, 3, true, false);
            let mut doc = read_as_stored(&source.file, ReadMode::Ordinary).unwrap();
            let Some(EntityType::LwPolyline(light)) = doc.get_entity_mut(Handle::new(source.polyline)) else { panic!("{version:?}") };
            for (corner, id) in light.vertices.iter_mut().zip([21, 22, 23]) { corner.vertex_id = id; }
            let entries = source.stored_in(&write(&doc)).unwrap_or_default();
            let numbers = [4, 21, 22, 23].into_iter().flat_map(i32::to_le_bytes).collect();
            assert!(entries.contains(&XRecordEntry::new(310, XRecordValue::Chunk(numbers))), "{version:?}: {entries:?}");
            assert!(other_entries().iter().all(|entry| entries.contains(entry)), "{version:?}: {entries:?}");
        }
    }

    const EDGE_IDS: [i32; 3] = [40, 41, 42];

    /// The edges that a constraint names on a polyline of three corners.
    fn add_edges(doc: &mut CadDocument, polyline: Handle) {
        for edge in EDGE_IDS.windows(2) {
            let handle = doc.allocate_handle();
            let geometry = AssocGeomDependency {
                dependency: AssocDependency { dependent_on: polyline, ..Default::default() },
                persistent_subent: AssocPersistentSubentId {
                    class_name: "AcDbAssocEdgePersSubentId".into(), values: vec![0, edge[0], edge[1]], ..Default::default()
                },
                ..Default::default()
            };
            doc.objects.insert(handle, ObjectType::Associative(AssociativeObject {
                handle,
                owner: doc.header.named_objects_dict_handle,
                dxf_name: "ACDBASSOCGEOMDEPENDENCY".into(),
                cpp_class_name: "AcDbAssocGeomDependency".into(),
                data: AssociativeData::GeomDependency(Box::new(geometry)),
                ..Default::default()
            }));
        }
    }

    /// A polyline without ids and without a record of them, of whose edges a
    /// constraint speaks.
    fn with_edges(version: DxfVersion) -> (Vec<u8>, u64) {
        let mut light = LwPolyline::new();
        light.elevation = 1.5;
        light.vertices = (0..3).map(|at| LwVertex::from_coords(f64::from(at), 0.0)).collect();
        let mut doc = CadDocument::with_version(version);
        let polyline = doc.add_entity(EntityType::LwPolyline(light)).unwrap();
        add_edges(&mut doc, polyline);
        let mut file = write(&doc);
        if version >= AC1018 { put_long_one(&mut file, polyline.value()); }
        (file, polyline.value())
    }

    #[test]
    fn a_polyline_whose_edges_a_constraint_names_is_written_back_as_stored_before_ac1024() {
        assert_unaltered(BEFORE_AC1024.into_iter().flat_map(|version| {
            let (source, polyline) = with_edges(version);
            alterations(&source, &[("the polyline", polyline)]).into_iter().map(move |found| format!("{version:?}: {found}"))
        }).collect());
    }

    #[test]
    fn control_a_drawing_read_as_stored_before_ac1024_shows_its_ids() {
        for version in BEFORE_AC1024 {
            let recorded = WithIds::new(version, 3, false, false);
            let (edges, polyline) = with_edges(version);
            for (what, source, polyline, ids) in [("a record", recorded.file, recorded.polyline, STORED_IDS), ("edges", edges, polyline, EDGE_IDS)] {
                assert_eq!(ids_of(&read_as_stored(&source, ReadMode::Ordinary).unwrap(), polyline), ids, "{version:?}: from {what}");
            }
        }
    }

    #[test]
    fn control_a_constraints_edges_give_a_polyline_its_ids_in_another_format() {
        for version in BEFORE_AC1024 {
            let (source, polyline) = with_edges(version);
            let written = converted(&source, AC1032);
            let raw = RawDrawing::read(&written);
            let (code, mut frame) = raw.record(polyline);
            raw.objects.read_common_entity_data(&mut frame, code);
            let ids: Vec<_> = read_lwpolyline(&mut frame, raw.dwg_version()).vertices.iter().map(|corner| corner.vertex_id).collect();
            assert_eq!(ids, EDGE_IDS, "{version:?}");
        }
    }

    /// One polyline has its ids in a record, another is numbered along the
    /// edges that a constraint names.
    #[test]
    fn control_polylines_numbered_from_a_record_and_from_edges_are_counted_together() {
        let mut doc = CadDocument::with_version(AC1018);
        let [recorded, constrained] = [(); 2].map(|()| {
            let mut light = LwPolyline::new();
            light.vertices = (0..3).map(|at| LwVertex::from_coords(f64::from(at), 0.0)).collect();
            doc.add_entity(EntityType::LwPolyline(light)).unwrap()
        });
        doc.ensure_xrecord(recorded, STYLE_ROUNDTRIP);
        doc.xrecord_mut(recorded, STYLE_ROUNDTRIP).unwrap().entries = ids_entries(IDS);
        add_edges(&mut doc, constrained);
        assert_eq!(doc.restore_constraint_vertex_ids(), 2);
        assert_eq!(ids_of(&doc, recorded.value()), STORED_IDS);
        assert_eq!(ids_of(&doc, constrained.value()), EDGE_IDS);
    }

    // ── The mark of an older version ────────────────────────────────────────

    const MARK: &str = "AcDbSavedByObjectVersion";
    /// The name that the source is written with where the format's own form of
    /// the record is the newer one, so that the library leaves the mark alone.
    const HIDDEN_MARK: &str = "AcDbSavedByObjectVersioX";

    #[derive(Clone, Copy, Debug)]
    enum Marked { VisualStyle, Extruded, Swept }

    fn marked_values(mark: &str) -> Vec<XDataValue> {
        vec![XDataValue::String(mark.into()), XDataValue::Integer16(0), XDataValue::String("own".into())]
    }

    impl Marked {
        fn surface(self) -> Surface {
            let kind = if let Self::Extruded = self { SurfaceKind::Extruded } else { SurfaceKind::Swept };
            let mut surface = Surface::new(kind);
            let circle = || Some(EmbeddedEntity::Circle(Circle::from_center_radius(Vector3::ZERO, 6.0)));
            match &mut surface.surface_data {
                SurfaceData::Extruded { sweep_entity, sweep_vector, .. } => {
                    (*sweep_entity, *sweep_vector) = (circle(), Vector3::new(0.0, 0.0, 7.0));
                }
                SurfaceData::Swept { sweep_entity, path_entity, .. } => {
                    (*sweep_entity, *path_entity) = (circle(), circle());
                }
                other => panic!("{other:?} is neither of the two kinds"),
            }
            surface.acis_data = AcisData::from_sat(&build_box([1.0, 2.0, 3.0], 2.0, 3.0, 4.0).to_sat_string());
            surface
        }

        /// A file with one such record, which holds the mark in its extended
        /// data, and the record's handle.
        fn source(self, version: DxfVersion) -> (Vec<u8>, u64) {
            let mut doc = CadDocument::with_version(version);
            let mut data = ExtendedDataRecord::new("ACAD");
            let is_older = version < if let Self::VisualStyle = self { AC1024 } else { AC1021 };
            data.values = marked_values(if is_older { MARK } else { HIDDEN_MARK });
            let handle = if let Self::VisualStyle = self {
                let handle = add_visual_style(&mut doc, "Marked", false, false);
                doc.set_object_xdata_record(Handle::new(handle), data);
                handle
            } else {
                let mut surface = self.surface();
                surface.common.extended_data.add_record(data);
                doc.add_entity(EntityType::Surface(Box::new(surface))).unwrap().value()
            };
            let mut file = write(&doc);
            if !is_older { put_text(&mut file, version, handle, HIDDEN_MARK, MARK); }
            assert_eq!(self.values_in(&file, handle), marked_values(MARK), "{version:?} {self:?}: the source");
            (file, handle)
        }

        /// The values of the application ACAD on the record.
        fn values_in(self, file: &[u8], handle: u64) -> Vec<XDataValue> {
            let raw = RawDrawing::read(file);
            let (code, mut frame) = raw.record(handle);
            let blocks = if let Self::VisualStyle = self {
                raw.objects.read_common_non_entity_data(&mut frame, code).common.eed_raw
            } else {
                raw.objects.read_common_entity_data(&mut frame, code).common.eed_raw
            };
            let [(_, bytes)] = blocks.as_slice() else { panic!("{self:?} {handle:X}: {} blocks", blocks.len()) };
            acadrust::io::dwg::eed_codec::decode_values(bytes, raw.version >= AC1021, |_| None).unwrap()
        }
    }

    fn check_mark(kinds: &[Marked], versions: &[DxfVersion]) {
        assert_unaltered(versions.iter().flat_map(|version| kinds.iter().flat_map(move |kind| {
            let (source, handle) = kind.source(*version);
            alterations(&source, &[("the record", handle)]).into_iter().map(move |found| format!("{version:?} {kind:?}: {found}"))
        })).collect());
    }

    #[test]
    fn a_visual_style_keeps_the_mark_of_an_older_version() { check_mark(&[Marked::VisualStyle], &FROM_AC1024); }

    #[test]
    fn an_extruded_surface_keeps_the_mark_of_an_older_version() { check_mark(&[Marked::Extruded], &[AC1027, AC1032]); }

    #[test]
    fn a_swept_surface_keeps_the_mark_of_an_older_version() { check_mark(&[Marked::Swept], &[AC1027, AC1032]); }

    /// Before AC1024 a visual style has the mark in any case, and up to
    /// AC1024 a surface nobody changed is written from its stored bytes.
    #[test]
    fn control_the_mark_stays_in_the_older_formats() {
        check_mark(&[Marked::VisualStyle], &[AC1018, AC1021]);
        check_mark(&[Marked::Extruded, Marked::Swept], &[AC1018, AC1021, AC1024]);
    }

    const MARKED: [Marked; 3] = [Marked::VisualStyle, Marked::Extruded, Marked::Swept];

    /// The mark, or a number of a caller's own beside it, on each of the kinds
    /// of record that the library marks itself, in a format in which it would
    /// have none and in formats in which it would have the number 0.
    #[test]
    fn a_stored_mark_is_neither_taken_out_nor_set_to_another_number() {
        let mut found = Vec::new();
        let cases = [(AC1015, 3), (AC1018, 3), (AC1021, 0), (AC1024, 3), (AC1032, 0), (AC1032, 3)];
        for (version, number) in cases {
            let mut stored = marked_values(MARK);
            stored[1] = XDataValue::Integer16(number);
            let mut sources: Vec<_> = marked_entities().into_iter().map(|(what, make, class)| (what, if version < AC1021 {
                with_body_and_data(make(), version, class, &[mark_bytes(version, number)])
            } else {
                let mut entity = make();
                let mut data = ExtendedDataRecord::new("ACAD");
                data.values = stored.clone();
                // A light has the mark up to AC1021 in any case.
                let is_marked = class == LIGHT && version == AC1021;
                if !is_marked { data.values[0] = XDataValue::String(HIDDEN_MARK.into()); }
                entity.common_mut().extended_data.add_record(data);
                at_raw_handle(version, entity, !is_marked)
            }, true)).collect();
            if version == AC1018 {
                for class in HISTORIES { sources.push((class[0], history(class, version, &[mark_bytes(version, number)]), false)); }
            } else if version >= AC1021 {
                for class in HISTORIES {
                    let mut object = history_object(class);
                    let mut doc = CadDocument::with_version(version);
                    (object.handle, object.owner) = (Handle::new(RAW_HANDLE), doc.header.named_objects_dict_handle);
                    doc.objects.insert(object.handle, ObjectType::DynamicBlock(object));
                    let mut data = ExtendedDataRecord::new("ACAD");
                    data.values = stored.clone();
                    data.values[0] = XDataValue::String(HIDDEN_MARK.into());
                    doc.set_object_xdata_record(Handle::new(RAW_HANDLE), data);
                    let mut file = write(&doc);
                    put_text(&mut file, version, RAW_HANDLE, HIDDEN_MARK, MARK);
                    sources.push((class[0], file, false));
                }
            }
            for (what, source, entity) in sources {
                assert_eq!(acad_values(&source, RAW_HANDLE, entity), stored, "{what} in {version:?}: the source");
                for (way, read) in ALL_WAYS {
                    let written = if entity { recoloured(read(&source), RAW_HANDLE).expect("write") } else { with_other_data(read(&source)) };
                    if entity { assert_eq!(colour_in(&written, RAW_HANDLE), RED, "the caller's change"); }
                    let values = acad_values(&written, RAW_HANDLE, entity);
                    if values != stored { found.push(format!("{what} in {version:?}, read {way}: {values:?}")); }
                }
            }
        }
        assert_kept(found);
    }

    #[test]
    fn control_a_mark_that_a_caller_gives_a_light_without_one_is_taken_out() {
        let mut light = new_light();
        light.common_mut().handle = Handle::new(RAW_HANDLE);
        let mut doc = CadDocument::with_version(AC1032);
        doc.add_entity(light).unwrap();
        let source = write(&doc);
        assert_eq!(acad_values(&source, RAW_HANDLE, true), [], "the source");
        for (way, read) in ALL_WAYS {
            let mut doc = read(&source);
            let mut data = ExtendedDataRecord::new("ACAD");
            data.values = marked_values(MARK);
            doc.get_entity_mut(Handle::new(RAW_HANDLE)).expect("the light").common_mut().extended_data.add_record(data);
            assert_eq!(acad_values(&write(&doc), RAW_HANDLE, true), marked_values(MARK)[2..], "read {way}");
        }
    }

    #[test]
    fn a_lights_mark_behind_other_data_stays_the_only_one() {
        let mut found = Vec::new();
        let stored = [vec![XDataValue::Integer16(5)], marked_values(MARK)].concat();
        for (version, changed) in [(AC1015, false), (AC1018, true)] {
            let source = with_body_and_data(new_light(), version, LIGHT, &[vec![70, 5, 0], mark_bytes(version, 0)]);
            found.extend(check_own_format(&format!("{version:?}"), &source, RAW_HANDLE, changed, &ALL_WAYS, |file| {
                let values = acad_values(file, RAW_HANDLE, true);
                (values != stored).then(|| format!("{values:?}"))
            }));
        }
        assert_kept(found);
    }

    /// A visual style without the mark, in a format in which the library gives
    /// it one: the block that it wrote is given another label and to another
    /// application. `acad` is the data that ACAD has on it, if any.
    fn unmarked_visual_style(version: DxfVersion, acad: Option<Vec<XDataValue>>) -> (Vec<u8>, u64, Vec<Block>) {
        let mut doc = CadDocument::with_version(version);
        let [held, own] = held_beside(&mut doc, "ACAD").map(|app| app.value() as u8);
        let style = add_visual_style(&mut doc, "Unmarked", false, false);
        if let Some(values) = &acad {
            let mut data = ExtendedDataRecord::new("HELD_DATA");
            data.values = values.clone();
            doc.object_xdata.entry(Handle::new(style)).or_default().add_record(data);
        }
        let mut file = write(&doc);
        put_text(&mut file, version, style, MARK, HIDDEN_MARK);
        for (app, bytes) in blocks_of(&file, style) {
            let [from, to] = if app == u64::from(own) { [own, held] } else { [held, own] };
            put(&mut file, style, &[&[from][..], &bytes].concat(), &[&[to][..], &bytes].concat());
        }
        let stored = blocks_of(&file, style);
        let own: Vec<_> = stored.iter().filter(|(app, _)| *app == u64::from(own)).collect();
        assert_eq!((stored.len(), own.len()), if acad.is_some() { (2, 1) } else { (1, 0) }, "{version:?}: the source");
        (file, style, stored)
    }

    fn saved_with_another_name(mut doc: CadDocument, style: u64, changed: bool) -> Result<Vec<u8>, DxfError> {
        if changed {
            let Some(ObjectType::VisualStyle(style)) = doc.objects.get_mut(&Handle::new(style)) else { panic!("the visual style") };
            style.description.push('X');
        }
        DwgWriter::write_to_vec(&doc)
    }

    #[test]
    fn a_visual_style_without_the_mark_gets_none() {
        let mut found = Vec::new();
        for version in [AC1015, AC1018, AC1021] {
            for acad in [None, Some(vec![XDataValue::Integer16(5)])] {
                let (source, style, stored) = unmarked_visual_style(version, acad);
                for changed in [false, true] {
                    let written = saved_with_another_name(ALL_WAYS[0].1(&source), style, changed).expect("write");
                    let blocks = blocks_of(&written, style);
                    if blocks != stored { found.push(format!("{version:?}, changed {changed}: {blocks:X?}")); }
                }
            }
        }
        assert_kept(found);
    }

    #[test]
    fn control_the_ordinary_read_gives_a_visual_style_the_mark() {
        for version in [AC1015, AC1018, AC1021] {
            let (source, style, _) = unmarked_visual_style(version, None);
            for changed in [false, true] {
                let written = saved_with_another_name(read_ordinary(&source), style, changed).expect("write");
                assert_eq!(acad_values(&written, style, false), marked_values(MARK)[..2], "{version:?}, changed {changed}");
            }
        }
    }

    /// The block is full, so the mark has no room in it.
    #[test]
    fn a_visual_style_whose_data_has_no_room_for_the_mark_is_written_back() {
        let mut full = vec![XDataValue::BinaryData(vec![7; 255]); 127];
        full.push(XDataValue::BinaryData(vec![7; 126]));
        let mut found = Vec::new();
        for version in [AC1015, AC1018, AC1021] {
            let (source, style, stored) = unmarked_visual_style(version, Some(full.clone()));
            for (way, read) in ALL_WAYS {
                match saved_with_another_name(read(&source), style, false) {
                    Ok(written) if blocks_of(&written, style) == stored => {}
                    Ok(_) => found.push(format!("{version:?}, read {way}: other data")),
                    Err(error) => found.push(format!("{version:?}, read {way}: {error}")),
                }
            }
        }
        assert_kept(found);
    }

    /// Before AC1024 the library gives a visual style the mark with the number
    /// 0. The file has another number.
    fn numbered_visual_style(version: DxfVersion) -> (Vec<u8>, u64, Vec<XDataValue>) {
        let (mut file, handle) = Marked::VisualStyle.source(version);
        put(&mut file, handle, &mark_bytes(version, 0), &mark_bytes(version, 3));
        let mut stored = marked_values(MARK);
        stored[1] = XDataValue::Integer16(3);
        assert_eq!(Marked::VisualStyle.values_in(&file, handle), stored, "{version:?}: the source");
        (file, handle, stored)
    }

    #[test]
    fn the_number_beside_a_visual_styles_mark_stays_before_ac1024() {
        let mut found = Vec::new();
        for version in [AC1015, AC1018, AC1021] {
            let (source, handle, stored) = numbered_visual_style(version);
            for (way, read) in ALL_WAYS {
                let values = Marked::VisualStyle.values_in(&write(&read(&source)), handle);
                if values != stored { found.push(format!("{version:?}, read {way}: {values:?}")); }
            }
        }
        assert_kept(found);
    }

    #[test]
    fn control_a_visual_style_has_the_number_0_beside_its_mark_in_another_format() {
        let (source, handle, _) = numbered_visual_style(AC1018);
        for (way, read) in ALL_WAYS {
            assert_eq!(Marked::VisualStyle.values_in(&converted_by(read, &source, AC1015), handle), marked_values(MARK), "read {way}");
        }
    }

    #[test]
    fn the_ordinary_read_keeps_the_mark_of_a_visual_style() {
        let found = FROM_AC1024.into_iter().filter_map(|version| {
            let (source, handle) = Marked::VisualStyle.source(version);
            let values = Marked::VisualStyle.values_in(&rewrite_ordinary(&source), handle);
            (values != marked_values(MARK)).then(|| format!("{version:?}: {values:?}"))
        }).collect();
        assert_kept(found);
    }

    /// A file with the entity at `RAW_HANDLE`. A hidden mark gets its name in
    /// the file.
    fn at_raw_handle(version: DxfVersion, mut entity: EntityType, is_hidden: bool) -> Vec<u8> {
        entity.common_mut().handle = Handle::new(RAW_HANDLE);
        let mut doc = CadDocument::with_version(version);
        assert_eq!(doc.add_entity(entity).unwrap(), Handle::new(RAW_HANDLE));
        let mut file = write(&doc);
        if is_hidden { put_text(&mut file, version, RAW_HANDLE, HIDDEN_MARK, MARK); }
        file
    }

    /// The values of `marked_values` as a file has them, with a number.
    fn mark_bytes(version: DxfVersion, number: i16) -> Vec<u8> {
        [text_bytes(version, MARK), vec![70, u8::try_from(number).unwrap(), 0], text_bytes(version, "own")].concat()
    }

    fn text_bytes(version: DxfVersion, text: &str) -> Vec<u8> {
        let length = u8::try_from(text.len()).unwrap();
        if version >= AC1021 {
            [vec![0, length, 0], text.encode_utf16().flat_map(u16::to_le_bytes).collect()].concat()
        } else {
            // Its length, and the number of the code page, high byte first.
            [&[0, length, 0, 30][..], text.as_bytes()].concat()
        }
    }

    type Made = (&'static str, fn() -> EntityType, [&'static str; 2]);

    fn marked_entities() -> [Made; 3] {
        [
            ("a light", new_light, LIGHT),
            ("an extruded surface", || EntityType::Surface(Box::new(Marked::Extruded.surface())), ["EXTRUDEDSURFACE", "AcDbExtrudedSurface"]),
            ("a swept surface", || EntityType::Surface(Box::new(Marked::Swept.surface())), ["SWEPTSURFACE", "AcDbSweptSurface"]),
        ]
    }

    /// The data of one application on a record holds 32,767 bytes at most. A
    /// light or a surface whose data has no room for the mark goes back as it
    /// was read, in both ways of reading, and no save is refused for the mark.
    #[test]
    fn a_record_without_the_mark_whose_data_is_at_the_limit_is_written_back() {
        let mut data = text_bytes(AC1015, &"x".repeat(254)).repeat(126);
        data.extend(text_bytes(AC1015, &"x".repeat(255)));
        assert_eq!(data.len(), 32_767);
        let mut wrong = Vec::new();
        for ((what, make, class), (version, changed)) in marked_entities().into_iter()
            .flat_map(|made| [(AC1015, false), (AC1018, true)].map(|case| (made, case))) {
            let source = with_body_and_data(make(), version, class, std::slice::from_ref(&data));
            let stored = acad_values(&source, RAW_HANDLE, true);
            assert_eq!(stored.len(), 127, "{what} in {version:?}: the source");
            for (way, read) in ALL_WAYS {
                let mut doc = read(&source);
                if changed { doc.get_entity_mut(Handle::new(RAW_HANDLE)).unwrap().common_mut().color = RED; }
                match DwgWriter::write_to_vec(&doc) {
                    Ok(written) if acad_values(&written, RAW_HANDLE, true) == stored => {}
                    Ok(_) => wrong.push(format!("{what} in {version:?}, read {way}: other data")),
                    Err(error) => wrong.push(format!("{what} in {version:?}, read {way}: {error}")),
                }
            }
        }
        assert_kept(wrong);
    }

    #[test]
    fn control_a_drawing_read_as_stored_has_the_mark_of_the_format_it_is_converted_to() {
        for kind in MARKED {
            let (source, handle) = kind.source(AC1018);
            assert_eq!(kind.values_in(&converted(&source, AC1032), handle), marked_values(MARK)[2..], "{kind:?} to AC1032");
            let (source, handle) = kind.source(AC1032);
            assert_eq!(kind.values_in(&converted(&source, AC1018), handle), marked_values(MARK), "{kind:?} to AC1018");
        }
    }

    // ── The form of a constraint's action ───────────────────────────────────

    // From AC1027 on an action is of class version 2, before that of version
    // 1. A file of AC1024 can hold the later form all the same.

    const INLINE_GROUP: &[u8] = include_bytes!("fixtures/associative/r2010-v2-inline-group.dwg");
    const GROUP: u64 = 0x32;

    fn action_version(group: &AssociativeData) -> i16 {
        let AssociativeData::ConstraintGroup(group) = group else { panic!("a constraint group: {group:?}") };
        group.action.class_version
    }

    /// The constraint group that a file holds, by its record.
    fn group_in(file: &[u8]) -> AssociativeData { group_at(file, GROUP) }

    fn group_at(file: &[u8], handle: u64) -> AssociativeData {
        let raw = RawDrawing::read(file);
        let (code, mut frame) = raw.record(handle);
        raw.objects.read_common_non_entity_data(&mut frame, code);
        read_associative_data(&mut frame, &raw.classes[&code].0, raw.dwg_version(), raw.version).expect("a constraint group")
    }

    /// The drawing saved after a caller gave the group extended data, for
    /// which its record is written anew.
    fn with_data_on_the_group(mut doc: CadDocument) -> Vec<u8> {
        let mut data = ExtendedDataRecord::new("ACAD");
        data.add_value(XDataValue::Integer16(7));
        doc.set_object_xdata_record(Handle::new(GROUP), data);
        let written = write(&doc);
        let raw = RawDrawing::read(&written);
        let (code, mut frame) = raw.record(GROUP);
        assert_eq!(raw.objects.read_common_non_entity_data(&mut frame, code).common.eed_raw.len(), 1, "the caller's data");
        written
    }

    #[test]
    fn a_constraint_that_a_caller_gives_data_keeps_the_stored_form_of_its_action() {
        let source = group_in(INLINE_GROUP);
        assert_eq!(action_version(&source), 2, "the source");
        let read = read_as_stored(INLINE_GROUP, ReadMode::Ordinary).unwrap();
        let wrong: Vec<_> = [("as stored", read), ("in the ordinary way", read_ordinary(INLINE_GROUP))].into_iter()
            .filter_map(|(way, doc)| {
                let written = group_in(&with_data_on_the_group(doc));
                (written != source).then(|| format!("read {way}: {written:?}"))
            }).collect();
        assert!(wrong.is_empty(), "nobody changed the action, and it is another one\n{}", wrong.join("\n"));
    }

    #[test]
    fn control_a_constraint_nobody_changed_is_written_back_by_both_ways_of_reading() {
        assert_unaltered(alterations(INLINE_GROUP, &[("the constraint", GROUP)]));
        assert!(record_bytes(&rewrite_ordinary(INLINE_GROUP), GROUP) == record_bytes(INLINE_GROUP, GROUP));
    }

    #[test]
    fn control_a_constraints_action_takes_the_form_of_the_format_it_is_converted_to() {
        assert_eq!(action_version(&group_in(&converted(INLINE_GROUP, AC1021))), 1);
        assert_eq!(action_version(&group_in(&converted(INLINE_GROUP, AC1032))), 2);
    }

    #[test]
    fn control_a_constraints_action_in_a_format_of_the_later_form_keeps_it() {
        for version in [AC1027, AC1032] {
            let source = converted(INLINE_GROUP, version);
            let group = group_in(&source);
            assert_eq!(action_version(&group), 2, "{version:?}");
            assert_unaltered(alterations(&source, &[("the constraint", GROUP)]));
            for doc in [read_ordinary(&source), read_as_stored(&source, ReadMode::Ordinary).unwrap()] {
                assert!(group_in(&with_data_on_the_group(doc)) == group, "{version:?}: the action is another one");
            }
        }
    }

    const HOLDER: u64 = 0x61110;
    const BODY: u64 = 0x61220;

    /// An action of the later form with one value, which nothing but the
    /// action itself holds.
    fn action_with_a_value() -> AssocAction {
        AssocAction {
            class_version: 2,
            values: vec![AssocValueParam { name: "own".into(), ..Default::default() }],
            ..Default::default()
        }
    }

    /// An AC1032 drawing with these objects, by handle, class and owner.
    fn document_with(objects: Vec<(u64, [&str; 2], Option<u64>, AssociativeData)>) -> CadDocument {
        let mut doc = CadDocument::with_version(AC1032);
        for (handle, [name, class], owner, data) in objects {
            let mut object = AssociativeObject::new(name, class);
            object.handle = Handle::new(handle);
            object.owner = owner.map_or(doc.header.named_objects_dict_handle, Handle::new);
            object.data = data;
            doc.objects.insert(object.handle, ObjectType::Associative(object));
        }
        doc
    }

    /// The names of the values that a record of a file holds.
    fn value_names(file: &[u8], handle: u64) -> Vec<String> {
        let raw = RawDrawing::read(file);
        let (code, mut frame) = raw.record(handle);
        raw.objects.read_common_non_entity_data(&mut frame, code);
        let data = read_associative_data(&mut frame, &raw.classes[&code].0, raw.dwg_version(), raw.version).expect("associative data");
        let values = match &data {
            AssociativeData::Action(action) => &action.values,
            AssociativeData::ConstraintGroup(group) => &group.action.values,
            AssociativeData::Network(network) => &network.action.values,
            AssociativeData::Variable(variable) => &variable.action.values,
            AssociativeData::SurfaceActionBody(body) => &body.parameter_body.values,
            _ => panic!("{handle:X}: {data:?}"),
        };
        values.iter().map(|value| value.name.clone()).collect()
    }

    /// The kinds of object that have an action of their own, each with a value.
    fn actions_with_a_value() -> Vec<(&'static str, [&'static str; 2], AssociativeData)> {
        let action = action_with_a_value;
        vec![
            ("a constraint group", ["ACDBASSOC2DCONSTRAINTGROUP", "AcDbAssoc2dConstraintGroup"],
                AssociativeData::ConstraintGroup(Box::new(Assoc2dConstraintGroup { action: action(), ..Default::default() }))),
            ("a network", ["ACDBASSOCNETWORK", "AcDbAssocNetwork"],
                AssociativeData::Network(Box::new(AssocNetwork { action: action(), ..Default::default() }))),
            ("a variable", ["ACDBASSOCVARIABLE", "AcDbAssocVariable"],
                AssociativeData::Variable(Box::new(AssocVariable { action: action(), ..Default::default() }))),
            ("an action without a body", ["ACDBASSOCACTION", "AcDbAssocAction"], AssociativeData::Action(action())),
            ("an action whose body has no place for values", ["ACDBASSOCACTION", "AcDbAssocAction"],
                AssociativeData::Action(AssocAction { action_body: Handle::new(BODY), ..action() })),
        ]
    }

    /// A drawing with such an object, and with a body that has no place for
    /// values, which the last of the kinds names.
    fn holding(names: [&str; 2], data: AssociativeData) -> CadDocument {
        let body = AssocImpliedSurfaceActionBody { action_body: AssocActionBody { version: 2 }, ..Default::default() };
        document_with(vec![
            (HOLDER, names, None, data),
            (BODY, ["ACDBASSOCIMPLIEDSURFACEORSOLIACTIONBODY", "AcDbAssocImpliedSurfaceOrSolidActionBody"], Some(HOLDER),
                AssociativeData::ImpliedSurfaceActionBody(body)),
        ])
    }

    /// The formats before AC1027 that hold such objects.
    const BEFORE_AC1027: [DxfVersion; 5] = [DxfVersion::AC1014, AC1015, AC1018, AC1021, AC1024];

    /// From AC1027 on a body has no place for values, and an action of the
    /// older form has none in any format.
    #[test]
    fn a_save_in_a_newer_format_that_would_lose_a_value_is_refused_by_name() {
        let other = vec![AssocValueParam { name: "other".into(), ..Default::default() }];
        let over = AssocAction { class_version: 2, action_body: Handle::new(BODY), ..Default::default() };
        let mut wrong = Vec::new();
        for version in [AC1027, AC1032] {
            let mut doc = document_with(vec![plain_action(over.clone()), trim_body(Some(HOLDER), other.clone())]);
            doc.version = version;
            if let Some(found) = not_refused(&doc, BODY).filter(|_| not_refused(&doc, HOLDER).is_some()) {
                wrong.push(format!("a value in a body, {version:?}: {found}"));
            }
            let mut doc = document_with(vec![plain_action(AssocAction { class_version: 1, ..action_with_a_value() })]);
            doc.version = version;
            wrong.extend(not_refused(&doc, HOLDER).map(|found| format!("a value in an action of the older form, {version:?}: {found}")));
        }
        assert!(wrong.is_empty(), "not refused by name\n{}", wrong.join("\n"));
    }

    const ACTION: [&str; 2] = ["ACDBASSOCACTION", "AcDbAssocAction"];

    /// A file of a format before AC1027 whose action is of the later form and
    /// has a parameter.
    fn later_action(version: DxfVersion) -> Vec<u8> {
        let mut donor = document_with(vec![plain_action(AssocAction { class_version: 2, ..Default::default() })]);
        let Some(ObjectType::Associative(object)) = donor.objects.get_mut(&Handle::new(HOLDER)) else { panic!("the action") };
        let AssociativeData::Action(action) = &mut object.data else { panic!("the action") };
        action.owned_parameters = vec![donor.layers.get("0").unwrap().handle];
        with_record(CadDocument::with_version(version), ACTION, &[], false, write_body(body_of(&write(&donor), HOLDER, false)))
    }

    #[test]
    fn an_action_of_the_later_form_is_written_back_in_the_format_it_was_read_in() {
        for version in [AC1018, AC1021, AC1024] {
            let source = later_action(version);
            let body = body_of(&source, RAW_HANDLE, false);
            for (way, read) in ALL_WAYS {
                let untouched = DwgWriter::write_to_vec(&read(&source)).unwrap_or_else(|error| panic!("{version:?}, read {way}: {error}"));
                assert!(record_bytes(&untouched, RAW_HANDLE) == record_bytes(&source, RAW_HANDLE), "{version:?}, read {way}: untouched");
                assert!(body_of(&with_other_data(read(&source)), RAW_HANDLE, false) == body, "{version:?}, read {way}: with a caller's data");
            }
        }
    }

    /// A limit: a document that was taken through `serde` no longer tells what
    /// of it was read. The drawing nobody touched may be refused then, by the
    /// action's handle; what comes of it is printed.
    #[cfg(feature = "serde")]
    #[test]
    fn limit_a_drawing_with_such_an_action_may_be_refused_after_serde() {
        let source = later_action(AC1024);
        for (way, read) in ALL_WAYS {
            let text = serde_json::to_string(&read(&source)).unwrap();
            let doc: CadDocument = serde_json::from_str(&text).unwrap();
            match DwgWriter::write_to_vec(&doc) {
                Ok(written) => {
                    let same = body_of(&written, RAW_HANDLE, false) == body_of(&source, RAW_HANDLE, false);
                    println!("read {way}: written, the action as stored {same}");
                    assert!(same, "read {way}: the parameter went in silence");
                }
                Err(error) => {
                    println!("read {way}: {error}");
                    assert!(says(&error.to_string(), &[&hex(RAW_HANDLE)]), "read {way}: {error}");
                }
            }
        }
    }

    /// The way that encodes records by themselves leaves out the object it
    /// refuses, and gives another one that was asked for.
    #[test]
    fn an_action_that_would_be_emptied_is_left_out_of_the_records_encoded_by_themselves() {
        let mut doc = document_with(vec![plain_action(action_with_a_value()), parameter(None, Vec::new(), 0)]);
        doc.version = AC1024;
        let [action, other] = [HOLDER, PARAMETER].map(Handle::new);
        let records = DwgWriter::encode_records(&doc, [action, other]).unwrap();
        assert!(records.contains_key(&other), "the other object");
        assert!(!records.contains_key(&action), "the action, without its value");
    }

    /// The parameter belongs to the body already, which is where it goes.
    #[test]
    fn control_a_save_whose_parameter_belongs_to_the_receiving_body_goes_through() {
        let action = AssocAction {
            class_version: 2, action_body: Handle::new(BODY), owned_parameters: vec![Handle::new(PARAMETER)], ..Default::default()
        };
        let mut doc = document_with(vec![plain_action(action), trim_body(Some(HOLDER), Vec::new()), parameter(Some(BODY), Vec::new(), 0)]);
        doc.version = AC1024;
        let read = read_ordinary(&write(&doc));
        let Some(ObjectType::Associative(body)) = read.objects.get(&Handle::new(BODY)) else { panic!("the body") };
        let AssociativeData::SurfaceActionBody(data) = &body.data else { panic!("the body") };
        assert_eq!(data.parameter_body.dependencies, [Handle::new(PARAMETER)]);
        let Some(ObjectType::Associative(parameter)) = read.objects.get(&Handle::new(PARAMETER)) else { panic!("the parameter") };
        assert_eq!(parameter.owner, Handle::new(BODY));
    }

    /// A limit: AC1009 holds no such objects, and a save in it writes none.
    #[test]
    fn limit_a_save_in_ac1009_of_a_drawing_with_an_actions_value_goes_through() {
        for (what, names, data) in actions_with_a_value() {
            let source = write(&holding(names, data));
            for (way, read) in ALL_WAYS {
                let mut doc = read(&source);
                doc.version = AC1009;
                assert!(write(&doc).starts_with(b"AC1009"), "{what}, read {way}");
            }
        }
    }

    /// The save has to end with an error that names the object and what of it
    /// would be lost.
    fn not_refused_for_values(doc: &CadDocument) -> Option<String> {
        not_refused(doc, HOLDER).or_else(|| {
            let error = DwgWriter::write_to_vec(doc).unwrap_err().to_string();
            (!says(&error, &["value", "parameter"])).then(|| format!("not what is lost: {error}"))
        })
    }

    /// The save has to end with an error that names the object, by each of
    /// the ways into a save.
    fn not_refused(doc: &CadDocument, handle: u64) -> Option<String> {
        let plain = DwgWriter::write_to_vec(doc).map(drop);
        let uncompressed = (doc.version == AC1021).then(|| DwgWriter::write_to_writer_no_lz77(Cursor::new(Vec::new()), doc));
        [("", Some(plain)), (" without compression", uncompressed)].into_iter().find_map(|(way, result)| match result? {
            Ok(()) => Some(format!("saved{way}")),
            Err(error) if says(&error.to_string(), &[&hex(handle)]) => None,
            Err(error) => Some(format!("not named{way}: {error}")),
        })
    }

    const PARAMETER: u64 = 0x61330;

    type Object = (u64, [&'static str; 2], Option<u64>, AssociativeData);

    fn parameter(owner: Option<u64>, curve: Vec<AssocCurveValue>, action_type: i32) -> Object {
        let data = AssocEdgeActionParam { has_action: !curve.is_empty(), action_type, curve, ..Default::default() };
        (PARAMETER, ["ACDBASSOCEDGEACTIONPARAM", "AcDbAssocEdgeActionParam"], owner, AssociativeData::EdgeActionParam(data))
    }

    fn plain_action(action: AssocAction) -> Object { (HOLDER, ["ACDBASSOCACTION", "AcDbAssocAction"], None, AssociativeData::Action(action)) }

    fn trim_body(owner: Option<u64>, values: Vec<AssocValueParam>) -> Object {
        let mut body = AssocSurfaceActionBody { kind: AssocSurfaceActionKind::Trim, ..Default::default() };
        body.action_body.version = 2;
        body.parameter_body.values = values;
        (BODY, ["ACDBASSOCTRIMSURFACEACTIONBODY", "AcDbAssocTrimSurfaceActionBody"], owner, AssociativeData::SurfaceActionBody(Box::new(body)))
    }

    fn annotation(kind: AssocAnnotationKind, class: [&'static str; 2], version: i16, dependency: Handle) -> Object {
        let mut body = AssocAnnotationActionBody { kind, ..Default::default() };
        body.action_body.version = 2;
        body.annotation.action_body.version = 2;
        (body.annotation.version, body.annotation.dependency) = (version, dependency);
        (BODY, class, Some(HOLDER), AssociativeData::AnnotationActionBody(Box::new(body)))
    }

    /// What an action hands to its body would be lost there, or something of
    /// the body's own would be. Some of these no file of AC1032 can hold, so
    /// they are new drawings.
    #[test]
    fn a_save_in_which_the_transfer_to_a_body_would_lose_something_is_refused_by_name() {
        let with_body = |action: AssocAction| plain_action(AssocAction { action_body: Handle::new(BODY), ..action });
        let empty = || AssocAction { class_version: 2, ..Default::default() };
        let other = || vec![AssocValueParam { name: "other".into(), ..Default::default() }];
        let vectors = || [Vector3::ZERO, Vector3::UNIT_Z, Vector3::UNIT_X].map(AssocCurveValue::Point).to_vec();
        let reals = |count: usize| (1..=count).map(|n| AssocCurveValue::Real(n as f64 + 0.25)).collect::<Vec<_>>();
        let cases: Vec<(&str, u64, Vec<Object>)> = vec![
            ("a parameter alone, and no body", HOLDER, vec![
                plain_action(AssocAction { owned_parameters: vec![Handle::new(PARAMETER)], ..empty() }), parameter(Some(HOLDER), Vec::new(), 0),
            ]),
            ("an empty action over a body with a value", BODY, vec![with_body(empty()), trim_body(Some(HOLDER), other())]),
            ("an action with a value over a body with another", BODY, vec![with_body(action_with_a_value()), trim_body(Some(HOLDER), other())]),
            ("a body that belongs to no action", HOLDER, vec![with_body(action_with_a_value()), trim_body(None, Vec::new())]),
            ("a body that writes no such section", HOLDER, vec![with_body(action_with_a_value()), annotation(
                AssocAnnotationKind::RestoreEntityState,
                ["ACDBASSOCRESTOREENTITYSTATEACTIONBODY", "AcDbAssocRestoreEntityStateActionBody"], 0, Handle::NULL,
            )]),
            ("a value in the place of an annotation's version and dependency", BODY, vec![
                with_body(action_with_a_value()),
                annotation(AssocAnnotationKind::MLeader, ["ACDBASSOCMLEADERACTIONBODY", "AcDbAssocMLeaderActionBody"], 3, Handle::new(PARAMETER)),
                parameter(None, Vec::new(), 0),
            ]),
            ("an action of the older form that has a value", HOLDER, vec![plain_action(AssocAction { class_version: 1, ..action_with_a_value() })]),
            ("the last real of an arc", PARAMETER, vec![parameter(None, [vectors(), reals(4)].concat(), 11)]),
            ("the last real of an ellipse", PARAMETER, vec![parameter(None, [vectors(), reals(5)].concat(), 17)]),
            ("the last real of an arc inside a curve of parts", PARAMETER, vec![
                parameter(None, [vec![AssocCurveValue::Int(1), AssocCurveValue::Int(11)], vectors(), reals(4)].concat(), 47),
            ]),
        ];
        let mut wrong = Vec::new();
        for (what, named, objects) in cases {
            let mut doc = document_with(objects);
            for version in BEFORE_AC1027 {
                doc.version = version;
                // The object that loses something, or the action it is lost for.
                if let Some(found) = not_refused(&doc, named) {
                    if named != BODY || not_refused(&doc, HOLDER).is_some() { wrong.push(format!("{what}, to {version:?}: {found}")); }
                }
            }
        }
        assert!(wrong.is_empty(), "not refused by name\n{}", wrong.join("\n"));
    }

    #[test]
    fn a_new_drawing_and_one_from_a_dxf_are_refused_where_an_action_would_be_emptied() {
        let mut wrong = Vec::new();
        for (what, names, data) in actions_with_a_value() {
            let mut new = holding(names, data);
            let dxf = DxfWriter::new(&new).write_to_vec().expect("write DXF");
            let mut read = DxfReader::from_reader(Cursor::new(dxf)).unwrap().read().expect("read DXF");
            assert_eq!(value_names(&write(&read), HOLDER), ["own"], "{what}: the drawing from a DXF");
            for (from, doc) in [("new", &mut new), ("from a DXF", &mut read)] {
                doc.version = AC1024;
                wrong.extend(not_refused_for_values(doc).map(|wrong| format!("{what}, {from}: {wrong}")));
            }
        }
        assert!(wrong.is_empty(), "not refused by name\n{}", wrong.join("\n"));
    }

    /// Before AC1027 an action has no place for its values. Only a plain
    /// action has a body that can take them over, and not every body can. All
    /// others would lose them, so the drawing is not saved in such a format.
    #[test]
    fn a_save_that_would_empty_an_action_is_refused_by_name() {
        let mut wrong = Vec::new();
        for (what, names, data) in actions_with_a_value() {
            let source = write(&holding(names, data));
            assert_eq!(value_names(&source, HOLDER), ["own"], "{what}: the source");
            assert!(kind_in(&source, BODY).contains("IMPLIEDSURFACE"), "{what}: the body");
            for (way, doc) in [("as stored", read_as_stored(&source, ReadMode::Ordinary).unwrap()), ("in the ordinary way", read_ordinary(&source))] {
                for version in BEFORE_AC1027 {
                    let mut doc = doc.clone();
                    doc.version = version;
                    wrong.extend(not_refused_for_values(&doc).map(|wrong| format!("{what}, read {way}, to {version:?}: {wrong}")));
                }
            }
        }
        assert!(wrong.is_empty(), "not refused by name\n{}", wrong.join("\n"));
    }

    /// The action has the older form then, its body holds the value and the
    /// parameter, and the parameter belongs to the body.
    #[test]
    fn control_a_save_in_which_the_body_takes_an_actions_values_over_goes_through() {
        let action = AssocAction {
            action_body: Handle::new(BODY), owned_parameters: vec![Handle::new(PARAMETER)], ..action_with_a_value()
        };
        let source = write(&document_with(vec![
            plain_action(action), trim_body(Some(HOLDER), Vec::new()), parameter(Some(HOLDER), Vec::new(), 0),
        ]));
        let form = |file: &[u8]| {
            let doc = read_ordinary(file);
            let object = |handle| match doc.objects.get(&Handle::new(handle)) {
                Some(ObjectType::Associative(object)) => object,
                held => panic!("{handle:X}: {held:?}"),
            };
            let AssociativeData::Action(action) = &object(HOLDER).data else { panic!("the action") };
            let AssociativeData::SurfaceActionBody(body) = &object(BODY).data else { panic!("the body") };
            let names = |values: &[AssocValueParam]| values.iter().map(|value| value.name.clone()).collect::<Vec<_>>();
            (
                (action.class_version, names(&action.values), action.owned_parameters.clone(), action.action_body.value()),
                (body.action_body.version, names(&body.parameter_body.values), body.parameter_body.dependencies.clone()),
                [BODY, PARAMETER].map(|handle| object(handle).owner.value()),
            )
        };
        let (own, parameters) = (vec!["own".to_string()], vec![Handle::new(PARAMETER)]);
        assert_eq!(form(&source), ((2, own.clone(), parameters.clone(), BODY), (2, vec![], vec![]), [HOLDER, HOLDER]), "the source");
        for version in [AC1018, AC1021, AC1024] {
            for (way, read) in ALL_WAYS {
                let mut doc = read(&source);
                doc.version = version;
                let expected = ((1, vec![], vec![], BODY), (1, own.clone(), parameters.clone()), [HOLDER, BODY]);
                assert_eq!(form(&write(&doc)), expected, "read {way}, to {version:?}");
            }
        }
    }

    // ── Records written anew in their own format ────────────────────────────

    // Before AC1018 every entity is written anew by every save, and in the
    // later formats one that a caller changed. What the library writes of
    // itself in a format would not always be what the file has, so the sources
    // below are made of records whose bodies the library wrote elsewhere, or
    // that are written bit by bit, and put into a drawing under their class.

    /// The bits of a record behind what all records have, up to its
    /// references, and the references it has of its own. It has no texts.
    fn body_of(file: &[u8], handle: u64, entity: bool) -> (Vec<bool>, Vec<(u64, DwgReferenceType)>) {
        let raw = RawDrawing::read(file);
        let (code, mut frame) = raw.record(handle);
        if entity {
            raw.objects.read_common_entity_data(&mut frame, code);
        } else {
            raw.objects.read_common_non_entity_data(&mut frame, code);
        }
        let start = usize::try_from(frame.position_in_bits()).unwrap();
        let data = frame.raw_merged_data();
        let mut end = if raw.version >= AC1024 {
            data.len() * 8 - usize::try_from(frame.get_handle_bits()).unwrap()
        } else {
            // Behind the number of its type a record says where its
            // references begin.
            let at = match bits(&data, 0, 2) { 0 => 18, 1 => 10, _ => 2 };
            u32::from_le_bytes(std::array::from_fn(|n| bits(&data, at + 8 * n, 8) as u8)) as usize
        };
        if raw.version >= AC1021 {
            end -= 1;
            assert_eq!(bits(&data, end, 1), 0, "{handle:X} has no texts");
        }
        let mut references = Vec::new();
        while frame.handle_remaining_bits() >= 8 { references.push(frame.read_typed_handle()); }
        ((start..end).map(|at| bits(&data, at, 1) == 1).collect(), references)
    }

    /// `doc` with a record of `class`, at `RAW_HANDLE`, whose body is written
    /// by `body`. A drawing declares this class and those of `others` alone.
    fn with_record(
        doc: CadDocument, class: [&str; 2], others: &[[&str; 2]], entity: bool, body: impl FnOnce(&mut DwgMergedWriter),
    ) -> Vec<u8> {
        with_record_and_data(doc, class, others, entity, &[], body)
    }

    /// The same with data of the application ACAD on the record. If `doc` states
    /// a number of records for the class, the file states it.
    fn with_record_and_data(
        mut doc: CadDocument, class: [&str; 2], others: &[[&str; 2]], entity: bool, data: &[Vec<u8>],
        body: impl FnOnce(&mut DwgMergedWriter),
    ) -> Vec<u8> {
        let acad = doc.app_ids.get("ACAD").expect("the application").handle.value();
        let data: Vec<_> = data.iter().map(|bytes| (acad, bytes.clone())).collect();
        doc.dwg_source_version = Some(doc.version);
        let stated = doc.classes.get_by_name(class[0]).map_or(0, |class| class.instance_count);
        doc.classes.clear();
        let mut declare = |number, [name, cpp]: [&str; 2], entity| {
            let mut class = if entity { DxfClass::new_entity(name, cpp) } else { DxfClass::new(name, cpp) };
            class.class_number = number;
            if number == RAW_CLASS { class.instance_count = stated; }
            doc.classes.push_preserving(class);
        };
        let fixed = (0..500).find(|code| fixed_type_name(*code) == Some(class[0]));
        if fixed.is_none() { declare(RAW_CLASS, class, entity); }
        for (number, other) in (RAW_CLASS + 1..).zip(others) { declare(number, *other, false); }
        let record = raw_record_with_data(&doc, fixed.unwrap_or(RAW_CLASS), entity, 0, &data, body);
        let file = record.write_into(doc, class[0], entity);
        assert!(record.is_kept_in(&file), "{class:?}: the source");
        assert!(kind_in(&file, RAW_HANDLE).starts_with(class[0]), "{class:?}: {}", kind_in(&file, RAW_HANDLE));
        file
    }

    /// Writes a body that was taken from a record.
    fn write_body((body, references): (Vec<bool>, Vec<(u64, DwgReferenceType)>)) -> impl FnOnce(&mut DwgMergedWriter) {
        move |w| {
            for bit in body { w.write_bit(bit); }
            for (handle, kind) in references { w.write_handle(kind, handle); }
        }
    }

    fn kind_in(file: &[u8], handle: u64) -> String { RawDrawing::read(file).inventory()[&handle].clone() }

    /// The body that the library writes of one entity in a drawing of its own,
    /// under another class or without what is added to it.
    fn with_body_of(entity: EntityType, version: DxfVersion, class: [&str; 2]) -> Vec<u8> {
        with_body_and_data(entity, version, class, &[])
    }

    fn with_body_and_data(entity: EntityType, version: DxfVersion, class: [&str; 2], data: &[Vec<u8>]) -> Vec<u8> {
        let mut donor = CadDocument::with_version(version);
        let handle = donor.add_entity(entity).unwrap();
        let body = write_body(body_of(&write(&donor), handle.value(), true));
        with_record_and_data(CadDocument::with_version(version), class, &[], true, data, body)
    }

    fn converted_by(read: fn(&[u8]) -> CadDocument, source: &[u8], version: DxfVersion) -> Vec<u8> {
        let mut doc = read(source);
        doc.version = version;
        write(&doc)
    }

    const RED: Color = Color::Index(1);

    fn recoloured(mut doc: CadDocument, handle: u64) -> Result<Vec<u8>, DxfError> {
        doc.get_entity_mut(Handle::new(handle)).expect("the entity").common_mut().color = RED;
        DwgWriter::write_to_vec(&doc)
    }

    fn colour_in(file: &[u8], handle: u64) -> Color {
        let raw = RawDrawing::read(file);
        let (code, mut frame) = raw.record(handle);
        raw.objects.read_common_entity_data(&mut frame, code).color
    }

    /// `source` saved in its format, untouched or with another colour, after
    /// each way of reading. `same` says what is wrong with a file, if anything.
    fn check_own_format(
        what: &str, source: &[u8], handle: u64, changed: bool, ways: &[(&str, fn(&[u8]) -> CadDocument)],
        same: impl Fn(&[u8]) -> Option<String>,
    ) -> Vec<String> {
        assert_eq!(same(source), None, "{what}: the source");
        ways.iter().filter_map(|(way, read)| {
            let doc = read(source);
            let written = if changed { recoloured(doc, handle).expect("write") } else { write(&doc) };
            if changed { assert_eq!(colour_in(&written, handle), RED, "{what}: the caller's change"); }
            same(&written).map(|wrong| format!("{what}, read {way}, {}: {wrong}", if changed { "recoloured" } else { "untouched" }))
        }).collect()
    }

    fn assert_kept(found: Vec<String>) { assert!(found.is_empty(), "what was stored is another\n{}", found.join("\n")); }

    // The kind of a NURBS surface.

    const NURBS: [&str; 2] = ["NURBSURFACE", "AcDbNurbSurface"];

    fn solid_data(release: u32) -> Vec<u8> {
        let mut data = build_box([1.0, 2.0, 3.0], 2.0, 3.0, 4.0);
        data.header.version = SatVersion::new(release, 0, 0);
        SabWriter::write(&data)
    }

    fn nurbs_surface(version: DxfVersion) -> Vec<u8> {
        let mut surface = Surface::new(SurfaceKind::Generic);
        surface.acis_data = AcisData::from_sat(&build_box([1.0, 2.0, 3.0], 2.0, 3.0, 4.0).to_sat_string());
        with_body_of(EntityType::Surface(Box::new(surface)), version, NURBS)
    }

    #[test]
    fn a_nurbs_surface_before_ac1027_stays_one_in_its_own_format() {
        let mut found = Vec::new();
        for (version, changed) in [(AC1015, false), (AC1018, true), (AC1024, true)] {
            let source = nurbs_surface(version);
            let body = body_of(&source, RAW_HANDLE, true);
            found.extend(check_own_format(&format!("{version:?}"), &source, RAW_HANDLE, changed, &ALL_WAYS, |file| {
                let kind = kind_in(file, RAW_HANDLE);
                (!kind.starts_with(NURBS[0]) || body_of(file, RAW_HANDLE, true) != body).then_some(kind)
            }));
        }
        assert_kept(found);
    }

    #[test]
    fn control_a_nurbs_surface_goes_into_another_format_before_ac1027_as_a_plain_one() {
        for (_, read) in ALL_WAYS {
            let mut doc = read(&nurbs_surface(AC1024));
            doc.classes.add_or_update(DxfClass::new_entity("SURFACE", "AcDbSurface"));
            doc.version = AC1021;
            assert_eq!(kind_in(&write(&doc), RAW_HANDLE), "SURFACE/AcDbSurface");
        }
    }

    #[test]
    fn control_a_plain_surface_that_a_caller_makes_a_nurbs_one_stays_plain_before_ac1027() {
        let mut surface = Surface::new(SurfaceKind::Generic);
        surface.acis_data = AcisData::from_sab(solid_data(215));
        let source = with_body_of(EntityType::Surface(Box::new(surface)), AC1024, ["SURFACE", "AcDbSurface"]);
        for (way, read) in ALL_WAYS {
            let mut doc = read(&source);
            let Some(EntityType::Surface(surface)) = doc.get_entity_mut(Handle::new(RAW_HANDLE)) else { panic!("the surface") };
            surface.kind = SurfaceKind::Nurb;
            assert_eq!(kind_in(&write(&doc), RAW_HANDLE), "SURFACE/AcDbSurface", "read {way}");
        }
    }

    // The release of the data of a solid.

    const LATER: u32 = 223;

    /// An AC1024 file whose entity of a kind has solid data of a later release
    /// than the format's own. The library is given data of the format's own,
    /// and the later data stands in its place in the record.
    fn with_later_data(entity: EntityType, class: [&str; 2]) -> Vec<u8> { with_solid_data(entity, class, solid_data(LATER)) }

    fn with_solid_data(entity: EntityType, class: [&str; 2], data: Vec<u8>) -> Vec<u8> {
        let mut donor = CadDocument::with_version(AC1024);
        let handle = donor.add_entity(entity).unwrap();
        let (mut body, references) = body_of(&write(&donor), handle.value(), true);
        let bits_of = |data: Vec<u8>| -> Vec<bool> { data.iter().flat_map(|byte| (0..8).map(move |n| byte >> (7 - n) & 1 == 1)).collect() };
        let own = bits_of(solid_data(215));
        let place = body.windows(own.len()).position(|bits| bits == own).expect("the format's own data in the record");
        body.splice(place..place + own.len(), bits_of(data));
        with_record(CadDocument::with_version(AC1024), class, &[], true, write_body((body, references)))
    }

    fn later_solid() -> Vec<u8> {
        let mut solid = Solid3D::new();
        solid.acis_data = AcisData::from_sab(solid_data(215));
        with_later_data(EntityType::Solid3D(solid), ["3DSOLID", ""])
    }

    fn lacks(file: &[u8], handle: u64, data: &[u8], what: &str) -> Option<String> {
        places(&record_bytes(file, handle), data).is_empty().then(|| format!("{what} is not the stored one"))
    }

    #[test]
    fn solid_data_of_a_later_release_stays_in_its_own_format() {
        assert_kept(check_own_format("a solid", &later_solid(), RAW_HANDLE, true, &ALL_WAYS, |file| {
            lacks(file, RAW_HANDLE, &solid_data(LATER), "the body")
        }));
    }

    /// Data of the format's own release, whose head has the number 0 last: it
    /// says neither that there is a history nor anything of the geometry.
    fn check_head(product: Option<&str>) {
        const NUMBER: std::ops::Range<usize> = 27..31;
        let mut data = build_box([1.0, 2.0, 3.0], 2.0, 3.0, 4.0);
        data.header.version = SatVersion::new(215, 0, 0);
        if let Some(product) = product { data.header.product_id = product.into(); }
        let mut data = SabWriter::write(&data);
        assert_eq!(data[15..19], 21500_u32.to_le_bytes(), "the release begins the head");
        data[NUMBER].copy_from_slice(&[0; 4]);
        let mut solid = Solid3D::new();
        solid.acis_data = AcisData::from_sab(solid_data(215));
        let source = with_solid_data(EntityType::Solid3D(solid), ["3DSOLID", ""], data.clone());
        assert_kept(check_own_format("a solid", &source, RAW_HANDLE, true, &ALL_WAYS, |file| {
            lacks(file, RAW_HANDLE, &data[..NUMBER.end], "the head").or_else(|| lacks(file, RAW_HANDLE, &data, "the body"))
        }));
    }

    #[test]
    fn solid_data_of_another_product_keeps_the_last_number_of_its_head() { check_head(Some("Another product")); }

    #[test]
    fn solid_data_of_this_librarys_own_keeps_the_last_number_of_its_head() { check_head(None); }

    #[test]
    fn the_second_body_of_a_surface_with_later_data_stays_in_its_own_format() {
        let (source, second) = two_bodies();
        assert_kept(check_own_format("a surface", &source, RAW_HANDLE, true, &ALL_WAYS, |file| {
            lacks(file, RAW_HANDLE, &solid_data(LATER), "the body").or_else(|| lacks(file, RAW_HANDLE, &second, "the second body"))
        }));
    }

    fn two_bodies() -> (Vec<u8>, Vec<u8>) {
        let second = SabWriter::write(&build_box([400.0, 2.0, 3.0], 1.5, 2.5, 3.5));
        let mut surface = Surface::new(SurfaceKind::Plane);
        surface.acis_data = AcisData::from_sab(solid_data(215));
        surface.acis_data.wireframe_data_present = true;
        surface.acis_data.extra_acis_data = Some(Box::new(AcisData::from_sab(second.clone())));
        (with_later_data(EntityType::Surface(Box::new(surface)), ["PLANESURFACE", "AcDbPlaneSurface"]), second)
    }

    /// The library writes a body that was moved anew, but nobody gave the
    /// surface another one: its release stays, and so does the second body.
    #[test]
    fn a_surface_that_a_caller_moves_keeps_its_second_body_and_the_release_of_its_first() {
        let (source, second) = two_bodies();
        let release = &solid_data(LATER)[..19];
        let mut lost = Vec::new();
        for (way, read) in ALL_WAYS {
            let mut doc = read(&source);
            doc.get_entity_mut(Handle::new(RAW_HANDLE)).expect("the surface").translate(Vector3::new(10.0, 0.0, 0.0));
            let written = write(&doc);
            assert!(record_bytes(&written, RAW_HANDLE) != record_bytes(&source, RAW_HANDLE), "read {way}: the caller's change");
            lost.extend(lacks(&written, RAW_HANDLE, release, "the release").map(|lost| format!("read {way}: {lost}")));
            lost.extend(lacks(&written, RAW_HANDLE, &second[15..], "the second body").map(|lost| format!("read {way}: {lost}")));
        }
        assert_kept(lost);
    }

    #[test]
    fn a_surfaces_second_body_stays_where_a_caller_replaces_the_first() {
        let (source, second) = two_bodies();
        let mut data = build_box([5.0, 6.0, 7.0], 1.0, 2.0, 3.0);
        data.header.version = SatVersion::new(LATER, 0, 0);
        let given = SabWriter::write(&data);
        let mut lost = Vec::new();
        for (way, read) in ALL_WAYS {
            let mut doc = read(&source);
            let Some(EntityType::Surface(surface)) = doc.get_entity_mut(Handle::new(RAW_HANDLE)) else { panic!("the surface") };
            surface.acis_data.sab_data = given.clone();
            let written = write(&doc);
            assert!(lacks(&written, RAW_HANDLE, &solid_data(LATER), "").is_some(), "read {way}: the stored first body is still there");
            lost.extend(lacks(&written, RAW_HANDLE, &second, "the second body").map(|lost| format!("read {way}: {lost}")));
        }
        assert_kept(lost);
    }

    /// A limit: a body of curved surfaces that a caller gives cannot be taken
    /// back to an old release, and is written as it was given.
    #[test]
    fn limit_a_body_that_cannot_be_converted_is_written_as_a_caller_gave_it() {
        let mut data = build_box([5.0, 6.0, 7.0], 1.0, 2.0, 3.0);
        data.header.version = SatVersion::new(LATER, 0, 0);
        data.records.push(SatRecord::new(data.records.len() as i32, "spline-surface"));
        let given = SabWriter::write(&data);
        let mut solid = Solid3D::new();
        solid.acis_data = AcisData::from_sab(given.clone());
        let mut doc = CadDocument::with_version(AC1021);
        let handle = doc.add_entity(EntityType::Solid3D(solid)).unwrap().value();
        match DwgWriter::write_to_vec(&doc) {
            Ok(written) => assert_eq!(lacks(&written, handle, &given[..19], "the release"), None),
            Err(error) => assert!(says(&error.to_string(), &[&hex(handle)]), "{error}"),
        }
    }

    /// A body inside an extruded surface, of a later release.
    #[test]
    fn the_later_data_of_a_surfaces_profile_stays_in_its_own_format() {
        let [own, later] = own_and_later();
        let mut surface = Marked::Extruded.surface();
        surface.common.handle = Handle::new(RAW_HANDLE);
        surface.acis_data = AcisData::from_sab(SabWriter::write(&build_box([50.0, 2.0, 3.0], 1.5, 2.5, 3.5)));
        let SurfaceData::Extruded { sweep_entity, .. } = &mut surface.surface_data else { panic!("an extruded surface") };
        *sweep_entity = Some(EmbeddedEntity::Body { type_code: 15, acis_data: AcisData::from_sab(own.clone()) });
        let mut doc = CadDocument::with_version(AC1024);
        doc.add_entity(EntityType::Surface(Box::new(surface))).unwrap();
        let mut source = write(&doc);
        read_as_stored(&source, ReadMode::Ordinary).expect("the drawing before the later data stands in it");
        put(&mut source, RAW_HANDLE, &own, &later);
        assert_kept(check_own_format("a surface", &source, RAW_HANDLE, true, &ALL_WAYS, |file| {
            lacks(file, RAW_HANDLE, &later, "the profile")
        }));
    }

    #[test]
    fn control_solid_data_of_a_later_release_is_converted_for_another_format() {
        let source = later_solid();
        for (way, read) in ALL_WAYS {
            let mut doc = read(&source);
            doc.version = AC1021;
            assert!(lacks(&write(&doc), RAW_HANDLE, &solid_data(LATER), "").is_some(), "read {way}: the later data is in an AC1021 file");
        }
    }

    // The letters of a text behind a font with a code page of its own.

    /// A text whose font names code page 1250, in a drawing of 1252: a letter
    /// that both know as another one, and a byte that 1250 has no letter for.
    fn text_with_letters(version: DxfVersion) -> (Vec<u8>, u64) {
        let mut text = MText::new();
        text.value = r"{\fArial|c238;#~}".into();
        let mut doc = CadDocument::with_version(version);
        let handle = doc.add_entity(EntityType::MText(Box::new(text))).unwrap().value();
        let mut file = write(&doc);
        put(&mut file, handle, b"|c238;#~}", b"|c238;\xB3\x88}");
        (file, handle)
    }

    #[test]
    fn a_texts_letters_behind_a_font_with_a_code_page_are_written_back_as_stored() {
        let mut found = Vec::new();
        for (version, changed) in [(AC1015, false), (AC1015, true), (AC1018, true)] {
            let (source, handle) = text_with_letters(version);
            found.extend(check_own_format(&format!("{version:?}"), &source, handle, changed, &ALL_WAYS, |file| {
                lacks(file, handle, b"|c238;\xB3\x88}", "the text")
            }));
        }
        assert_kept(found);
    }

    /// Such a text beside a record that holds what a newer release wrote: the
    /// document has the newer text, the file keeps the older one's bytes.
    #[test]
    fn a_texts_letters_stay_beside_the_record_of_a_newer_text() {
        const NEWER: &str = "The newer text";
        let mut found = Vec::new();
        for (version, changed) in [(AC1015, false), (AC1018, true)] {
            let (plain, handle) = text_with_letters(version);
            let Some(EntityType::MText(text)) = read_ordinary(&plain).get_entity(Handle::new(handle)).cloned() else { panic!("the text") };
            // The record names the older text by this sum over its letters.
            let sum: f64 = text.value.encode_utf16().enumerate().map(|(at, unit)| (at as f64 + 1.0) * f64::from(unit)).sum();
            let mut text = MText::new();
            text.value = r"{\fArial|c238;#~}".into();
            let mut doc = CadDocument::with_version(version);
            let handle = doc.add_entity(EntityType::MText(Box::new(text))).unwrap();
            doc.ensure_xrecord(handle, "ACAD_MTEXT_2008_RT");
            doc.xrecord_mut(handle, "ACAD_MTEXT_2008_RT").unwrap().entries =
                vec![XRecordEntry::new(40, XRecordValue::Double(sum)), XRecordEntry::string(1, NEWER)];
            let mut source = write(&doc);
            put(&mut source, handle.value(), b"|c238;#~}", b"|c238;\xB3\x88}");
            for (way, read) in ALL_WAYS {
                let doc = read(&source);
                let Some(EntityType::MText(text)) = doc.get_entity(handle) else { panic!("the text") };
                assert_eq!(text.value, NEWER, "{version:?}, read {way}: the document's text");
            }
            found.extend(check_own_format(&format!("{version:?}"), &source, handle.value(), changed, &ALL_WAYS, |file| {
                lacks(file, handle.value(), b"|c238;\xB3\x88}", "the older text")
            }));
        }
        assert_kept(found);
    }

    #[test]
    fn control_a_text_with_such_letters_goes_into_another_format_with_escapes() {
        let (source, handle) = text_with_letters(AC1018);
        for (way, read) in ALL_WAYS {
            let mut doc = read(&source);
            doc.version = AC1015;
            assert_eq!(lacks(&write(&doc), handle, br"|c238;\U+0142", "the escape"), None, "read {way}");
        }
    }

    #[test]
    fn control_a_callers_own_text_is_written() {
        let (source, handle) = text_with_letters(AC1015);
        for (way, read) in ALL_WAYS {
            let mut doc = read(&source);
            let Some(EntityType::MText(text)) = doc.get_entity_mut(Handle::new(handle)) else { panic!("the text is gone") };
            text.value = "Another text".into();
            assert_eq!(lacks(&write(&doc), handle, b"Another text", "the text"), None, "read {way}");
        }
    }

    // A text's direction of no length.

    fn text_without_direction(version: DxfVersion) -> (Vec<u8>, u64) { tilted_text(version, Vector3::UNIT_Z) }

    fn tilted_text(version: DxfVersion, normal: Vector3) -> (Vec<u8>, u64) {
        let mut text = MText::new();
        text.normal = normal;
        text.value = "Text".into();
        text.dwg_x_direction = Some(Vector3::new(1.2345678, 2.7654321, 0.0));
        text.rotation = 2.7654321_f64.atan2(1.2345678);
        let mut doc = CadDocument::with_version(version);
        let handle = doc.add_entity(EntityType::MText(Box::new(text))).unwrap().value();
        let mut file = write(&doc);
        clear_direction(&mut file, handle);
        (file, handle)
    }

    /// Put zeros for the direction. An AC1032 text has it a second time, for
    /// its columns.
    fn clear_direction(file: &mut Vec<u8>, handle: u64) {
        edit_record(file, handle, |record| {
            let found = [1.2345678_f64, 2.7654321].map(|real| places(record, &real.to_le_bytes()));
            assert!(found[0].len() == found[1].len() && matches!(found[0].len(), 1 | 2), "{found:?}");
            for at in found.concat() { set_bits(record, at, 64, 0); }
            close_record(record);
        });
    }

    /// The text inside a definition of an attribute has a direction as well.
    #[test]
    fn the_direction_of_no_length_of_an_attributes_text_is_written_back_as_stored() {
        let mut definition = AttributeDefinition::new("TAG".into(), "Prompt".into(), "Two\\Plines".into());
        make_masked(&mut definition, "Two\\Plines");
        let text = definition.embedded_mtext.as_mut().unwrap();
        text.dwg_x_direction = Some(Vector3::new(1.2345678, 2.7654321, 0.0));
        text.rotation = 2.7654321_f64.atan2(1.2345678);
        let mut doc = CadDocument::with_version(AC1032);
        let handle = doc.add_entity(EntityType::AttributeDefinition(definition)).unwrap().value();
        let mut source = write(&doc);
        clear_direction(&mut source, handle);
        assert_kept(check_own_format("a definition", &source, handle, true, &ALL_WAYS, |file| {
            let raw = RawDrawing::read(file);
            let (code, mut frame) = raw.record(handle);
            raw.objects.read_common_entity_data(&mut frame, code);
            let direction = read_attribute_definition(&mut frame, raw.dwg_version(), raw.version).embedded_mtext.expect("its text").x_direction;
            (direction != Vector3::ZERO).then(|| format!("{direction:?}"))
        }));
    }

    fn direction_in(file: &[u8], handle: u64) -> Vector3 {
        let raw = RawDrawing::read(file);
        let (code, mut frame) = raw.record(handle);
        raw.objects.read_common_entity_data(&mut frame, code);
        read_mtext(&mut frame, raw.dwg_version(), raw.version).x_direction
    }

    #[test]
    fn a_texts_direction_of_no_length_is_written_back_as_stored() {
        let mut found = Vec::new();
        for (version, changed) in [(AC1015, false), (AC1018, true), (AC1024, true), (AC1032, true)] {
            for normal in [Vector3::UNIT_Z, Vector3::UNIT_Y] {
                let (source, handle) = tilted_text(version, normal);
                found.extend(check_own_format(&format!("{version:?}, {normal:?}"), &source, handle, changed, &ALL_WAYS, |file| {
                    let direction = direction_in(file, handle);
                    (direction != Vector3::ZERO).then(|| format!("{direction:?}"))
                }));
            }
        }
        assert_kept(found);
    }

    #[test]
    fn control_a_text_without_direction_that_a_caller_turns_gets_that_of_its_angle() {
        let (source, handle) = text_without_direction(AC1015);
        for (way, read) in ALL_WAYS {
            let mut doc = read(&source);
            let Some(EntityType::MText(text)) = doc.get_entity_mut(Handle::new(handle)) else { panic!("the text") };
            text.rotation = 0.5;
            let direction = direction_in(&write(&doc), handle);
            let expected = Vector3::new(0.5_f64.cos(), 0.5_f64.sin(), 0.0);
            assert!((direction - expected).length() < 1e-9, "read {way}: {direction:?}");
        }
    }

    /// A tilted text is drawn in the same place from the file as from its
    /// rewrite: no direction is another thing there than the first axis.
    #[cfg(feature = "render")]
    #[test]
    fn a_tilted_text_without_direction_is_drawn_as_before() {
        use acadrust::render::{compile, CompileOptions};
        let drawn = |doc: &CadDocument| {
            let scene = compile(doc, &CompileOptions::default());
            assert!(!scene.glyphs.is_empty() || !scene.strokes.is_empty() || !scene.fills.is_empty(), "nothing is drawn");
            format!("{:?} {:?} {:?}", scene.glyphs, scene.strokes, scene.fills)
        };
        for version in [AC1015, AC1018] {
            let (source, handle) = tilted_text(version, Vector3::UNIT_Y);
            for (way, read) in ALL_WAYS {
                let mut doc = read(&source);
                doc.get_entity_mut(Handle::new(handle)).expect("the text").common_mut().color = RED;
                assert!(drawn(&read_ordinary(&write(&doc))) == drawn(&doc), "{version:?}, read {way}: drawn elsewhere");
            }
        }
    }

    // A picture of a map, and an underlay under the class of a reference.

    /// A map of one pixel, whose stated size is not that of its pixel and
    /// whose flags hold one that the library does not know.
    fn map(version: DxfVersion) -> Vec<u8> { map_in(CadDocument::with_version(version)) }

    const MAP: [&str; 2] = ["GEOMAPIMAGE", "AcDbGeoMap"];

    fn map_in(doc: CadDocument) -> Vec<u8> {
        let (version, point) = (doc.version, Vector3::new);
        with_record(doc, MAP, &[], true, |w| {
            w.write_bit_long(0);
            for place in [Vector3::ZERO, Vector3::UNIT_X, Vector3::UNIT_Y] { w.write_3bit_double(place); }
            w.write_2raw_double(Vector2::new(1.0, 1.0));
            w.write_bit_short(0x17);
            w.write_bit(false); // not cut
            for byte in [50, 50, 0] { w.write_byte(byte); }
            if version >= AC1024 { w.write_bit(false); }
            w.write_bit_short(0);
            w.write_bit_long(0);
            w.write_3bit_double(point(10.0, 20.0, 0.0));
            w.write_3bit_double(point(11.0, 21.0, 0.0));
            w.write_bit_double(3.0);
            w.write_bit_double(4.0);
            for byte in [17, 0, 1] { w.write_byte(byte); }
            w.write_3bit_double(point(2.0, 0.0, 0.0));
            w.write_3bit_double(point(0.0, 2.0, 0.0));
            for byte in [60, 40, 10] { w.write_byte(byte); }
            w.write_bit(false);
            w.write_bit_long(1);
            w.write_bit_long(1);
            w.write_bytes(&[10, 20, 30, 255]);
            for number in [4, 8, 8] { w.write_bit_long(number); }
            for (x, y) in [(10.0, 22.0), (12.0, 22.0), (12.0, 20.0), (10.0, 20.0)] { w.write_3bit_double(point(x, y, 0.0)); }
            w.write_bit_long(1);
            w.write_variable_text("Own map");
            w.write_cm_color(&Color::ByLayer);
            w.write_bit_double(0.5);
            w.write_bit_long(2);
            w.write_bit_long(4);
            for (x, y) in [(-0.5, 0.5), (0.5, 0.5), (0.5, -0.5), (-0.5, -0.5)] { w.write_2raw_double(Vector2::new(x, y)); }
            for kind in [DwgReferenceType::HardPointer, DwgReferenceType::HardOwnership, DwgReferenceType::SoftPointer, DwgReferenceType::HardPointer] {
                w.write_handle(kind, 0);
            }
        })
    }

    fn underlay(version: DxfVersion) -> Vec<u8> {
        let mut doc = CadDocument::with_version(version);
        let mut definition = UnderlayDefinition::pdf("own.pdf", "1");
        definition.handle = doc.allocate_handle();
        definition.owner_handle = doc.header.named_objects_dict_handle;
        let definition_handle = definition.handle;
        doc.objects.insert(definition_handle, ObjectType::UnderlayDefinition(definition));
        with_record(doc, ["PDFREFERENCE", "AcDbPdfReference"], &[["PDFDEFINITION", "AcDbPdfDefinition"]], true, |w| {
            w.write_3bit_double(Vector3::UNIT_Z);
            w.write_3bit_double(Vector3::new(3.0, 4.0, 0.0));
            w.write_bit_double(0.25);
            for scale in [2.0, 2.0, 1.0] { w.write_bit_double(scale); }
            // Shown and cut, and a flag that the library does not know.
            for byte in [0x43, 100, 0] { w.write_byte(byte); }
            w.write_handle(DwgReferenceType::HardPointer, definition_handle.value());
            w.write_bit_long(0);
        })
    }

    const DECODED: [(&str, fn(DxfVersion) -> Vec<u8>); 2] = [("a map", map), ("an underlay", underlay)];

    #[test]
    fn a_map_and_an_underlay_nobody_changed_are_written_back_as_stored() {
        let mut found = Vec::new();
        for (what, make) in DECODED {
            for version in [AC1015, AC1018, AC1032] {
                let source = make(version);
                let kind = kind_in(&source, RAW_HANDLE);
                let record = record_bytes(&source, RAW_HANDLE);
                found.extend(check_own_format(&format!("{what} in {version:?}"), &source, RAW_HANDLE, false, &ALL_WAYS, |file| {
                    let now = RawDrawing::read(file).inventory().get(&RAW_HANDLE).cloned().unwrap_or("nothing".into());
                    (now != kind || record_bytes(file, RAW_HANDLE) != record).then(|| format!("{kind} is now {now}"))
                }));
            }
        }
        assert_kept(found);
    }

    /// With another colour each keeps its class and its body, or the save is
    /// refused by name.
    #[test]
    fn a_map_and_an_underlay_that_a_caller_recolours_lose_nothing_in_silence() {
        let mut found = Vec::new();
        for (what, make) in DECODED {
            for version in [AC1018, AC1032] {
                let source = make(version);
                let kind = kind_in(&source, RAW_HANDLE);
                let body = (what == "an underlay").then(|| body_of(&source, RAW_HANDLE, true));
                let is_stored = |file: &[u8]| {
                    // A map has a text, so its body is held by its size, 3 by 4.
                    kind_in(file, RAW_HANDLE) == kind
                        && body.as_ref().is_none_or(|body| body_of(file, RAW_HANDLE, true) == *body)
                        && (what != "a map" || {
                            let record = record_bytes(file, RAW_HANDLE);
                            // The corners' number and the flags end the numbers of the picture.
                            [3.0_f64, 4.0].iter().all(|size| !places(&record, &size.to_le_bytes()).is_empty())
                                && !places(&record, &[17, 0, 1]).is_empty()
                        })
                };
                assert!(is_stored(&source), "{what} in {version:?}: the source");
                for (way, read) in ALL_WAYS {
                    match recoloured(read(&source), RAW_HANDLE) {
                        Ok(written) if is_stored(&written) && colour_in(&written, RAW_HANDLE) == RED => {}
                        Ok(written) => found.push(format!("{what} in {version:?}, read {way}: written as {}", kind_in(&written, RAW_HANDLE))),
                        Err(error) if says(&error.to_string(), &[&hex(RAW_HANDLE)]) => println!("{what} in {version:?}, read {way}: {error}"),
                        Err(error) => found.push(format!("{what} in {version:?}, read {way}: {error}")),
                    }
                }
            }
        }
        assert_kept(found);
    }

    #[test]
    fn control_a_map_and_an_underlay_go_into_another_format_in_the_librarys_own_form() {
        for (way, read) in ALL_WAYS {
            let mut doc = read(&underlay(AC1032));
            doc.classes.add_or_update(DxfClass::new_entity("PDFUNDERLAY", "AcDbPdfReference"));
            doc.version = AC1024;
            assert_eq!(kind_in(&write(&doc), RAW_HANDLE), "PDFUNDERLAY/AcDbPdfReference", "read {way}");
            let written = converted_by(read, &map(AC1032), AC1024);
            assert!(kind_in(&written, RAW_HANDLE).starts_with("GEOMAPIMAGE"), "read {way}");
            let size = lacks(&written, RAW_HANDLE, &3.0_f64.to_le_bytes(), "the size");
            assert!(size.is_some(), "read {way}: the size is computed from the pixel");
        }
    }

    // The data that AutoLISP keeps in a drawing.

    /// A real number in the long form, which the library would write short.
    fn lisp_data(version: DxfVersion) -> Vec<u8> {
        with_record(CadDocument::with_version(version), ["VLO-VL", "vlo_VL"], &[], false, |w| {
            let text = b"((&VLO-R . 0) \"own\")";
            w.write_bit_long(-64512);
            w.write_bit_long(text.len() as i32);
            w.write_bit_long(1);
            w.write_byte(2);
            w.write_2bits(0);
            w.write_bytes(&1.0_f64.to_le_bytes());
            w.write_bytes(text);
        })
    }

    #[test]
    fn control_autolisp_data_goes_into_another_format_in_the_librarys_own_form() {
        for (way, read) in ALL_WAYS {
            let written = converted_by(read, &lisp_data(AC1032), AC1024);
            assert!(kind_in(&written, RAW_HANDLE).starts_with("VLO-VL"), "read {way}");
            assert!(lacks(&written, RAW_HANDLE, &1.0_f64.to_le_bytes(), "the real").is_some(), "read {way}: the real is written short");
        }
    }

    #[test]
    fn autolisp_data_nobody_changed_is_written_back_as_stored() {
        let mut found = Vec::new();
        for version in [AC1015, AC1021, AC1032] {
            let source = lisp_data(version);
            let record = record_bytes(&source, RAW_HANDLE);
            found.extend(check_own_format(&format!("{version:?}"), &source, RAW_HANDLE, false, &ALL_WAYS, |file| {
                let kept = RawDrawing::read(file).inventory().contains_key(&RAW_HANDLE) && record_bytes(file, RAW_HANDLE) == record;
                (!kept).then(|| "the record is another one or gone".into())
            }));
        }
        assert_kept(found);
    }

    // The order of a constraint group's nodes.

    /// Bytes of the text that the drawing's code page has no letter for stay
    /// where a caller changes another field of the record.
    #[test]
    fn autolisp_datas_text_keeps_its_bytes_where_a_caller_changes_another_field() {
        use acadrust::objects::ClassObjectData;
        let mut lost = Vec::new();
        for version in [AC1015, AC1018, AC1032] {
            let mut source = lisp_data(version);
            put(&mut source, RAW_HANDLE, b"\"own\"", b"\"\x81\x8D\xB3\"");
            for (way, read) in ALL_WAYS {
                let mut doc = read(&source);
                let Some(ObjectType::ClassObject(object)) = doc.objects.get_mut(&Handle::new(RAW_HANDLE)) else { panic!("the data") };
                let ClassObjectData::VisualLispData(data) = &mut object.data else { panic!("the data") };
                data.flags = 77;
                let written = write(&doc);
                assert!(!places(&record_bytes(&written, RAW_HANDLE), &[77]).is_empty(), "{version:?}: the caller's change");
                lost.extend(lacks(&written, RAW_HANDLE, b"\"\x81\x8D\xB3\"", "the text").map(|lost| format!("{version:?}, read {way}: {lost}")));
            }
        }
        assert_kept(lost);
    }

    /// The group in a file of `version`, whose nodes go by the numbers of
    /// `base` with 7 in the place `at`. The library is given 1 and 2 there,
    /// which keeps the nodes in their order: where the two records differ, a
    /// number of that node stands.
    fn group_with_seven(version: DxfVersion, base: [i32; 3], at: usize) -> Vec<u8> {
        let numbered = |number: i32| {
            let mut numbers = base;
            numbers[at] = number;
            let mut doc = read_ordinary(INLINE_GROUP);
            let Some(ObjectType::Associative(object)) = doc.objects.get_mut(&Handle::new(GROUP)) else { panic!("the group") };
            let AssociativeData::ConstraintGroup(group) = &mut object.data else { panic!("the group") };
            const FIRST: [i32; 3] = [0, 1, 4];
            assert_eq!(group.nodes.iter().map(|node| node.node_id).collect::<Vec<_>>(), FIRST);
            for id in group.nodes.iter_mut().flat_map(|node| std::iter::once(&mut node.node_id).chain(&mut node.connections)) {
                *id = numbers[FIRST.iter().position(|first| first == id).expect("a node's number")];
            }
            doc.version = version;
            write(&doc)
        };
        let mut file = numbered(1);
        let (one, two) = (record_bytes(&file, GROUP), record_bytes(&numbered(2), GROUP));
        assert_eq!(one.len(), two.len());
        // The checksum behind a record differs as well.
        let differing: Vec<_> = (0..8 * (one.len() - 2)).filter(|at| bits(&one, *at, 1) != bits(&two, *at, 1)).collect();
        edit_record(&mut file, GROUP, |record| {
            // 1 and 2 differ in the last two bits of a byte.
            for pair in differing.chunks(2) {
                let [at, next] = pair else { panic!("{differing:?}") };
                assert_eq!((*next, bits(&one, at - 6, 8), bits(&two, at - 6, 8)), (at + 1, 1, 2));
                set_bits(record, at - 6, 8, 7);
            }
            close_record(record);
        });
        let mut numbers = base;
        numbers[at] = 7;
        assert_eq!(node_numbers(&file), numbers);
        file
    }

    fn group_out_of_order(version: DxfVersion) -> Vec<u8> { group_with_seven(version, [0, 0, 4], 1) }

    /// The first node of a group is its root, whatever its number.
    #[test]
    fn a_constraints_root_stays_the_first_node_with_both_nodes_contents() {
        let mut wrong = Vec::new();
        for version in [AC1027, AC1032] {
            let source = group_with_seven(version, [0, 3, 4], 0);
            for (way, read) in ALL_WAYS {
                let written = with_data_on_the_group(read(&source));
                if group_in(&written) != group_in(&source) {
                    wrong.push(format!("{version:?}, read {way}: the nodes {:?}, or their contents", node_numbers(&written)));
                }
            }
        }
        assert!(wrong.is_empty(), "the stored nodes are 7, 3, 4\n{}", wrong.join("\n"));
    }

    fn node_numbers(file: &[u8]) -> Vec<i32> {
        let AssociativeData::ConstraintGroup(group) = group_in(file) else { panic!("the group") };
        group.nodes.iter().map(|node| node.node_id).collect()
    }

    #[test]
    fn a_constraints_nodes_stay_in_the_stored_order_where_a_caller_gives_it_data() {
        let wrong: Vec<_> = [AC1027, AC1032].into_iter().filter_map(|version| {
            let source = group_out_of_order(version);
            let written = with_data_on_the_group(read_as_stored(&source, ReadMode::Ordinary).unwrap());
            (group_in(&written) != group_in(&source)).then(|| format!("{version:?}: {:?}", node_numbers(&written)))
        }).collect();
        assert!(wrong.is_empty(), "the stored order is 0, 7, 4\n{}", wrong.join("\n"));
    }

    #[test]
    fn control_the_ordinary_read_writes_a_changed_constraints_nodes_by_their_numbers() {
        assert_eq!(node_numbers(&with_data_on_the_group(read_ordinary(&group_out_of_order(AC1032)))), [0, 4, 7]);
    }

    /// A node that a caller adds to the group goes with the others below the
    /// root, by their numbers.
    #[test]
    fn control_a_node_that_a_caller_adds_to_a_constraint_puts_them_in_order() {
        let source = group_out_of_order(AC1032);
        for (way, read) in ALL_WAYS {
            let mut doc = read(&source);
            let Some(ObjectType::Associative(object)) = doc.objects.get_mut(&Handle::new(GROUP)) else { panic!("the group") };
            let AssociativeData::ConstraintGroup(group) = &mut object.data else { panic!("the group") };
            let mut node = group.nodes[1].clone();
            node.node_id = 5;
            group.nodes.push(node);
            assert_eq!(node_numbers(&write(&doc)), [0, 4, 5, 7], "read {way}");
        }
    }

    // What a caller adds to a drawing that was read, or puts in the place of
    // what was read, is new, and takes the form that the library gives a new
    // drawing. What was read beside it keeps its own.

    const ADDED: u64 = 0x62110;

    fn with_added(source: &[u8], read: fn(&[u8]) -> CadDocument, mut entity: EntityType) -> Vec<u8> {
        let mut doc = read(source);
        entity.common_mut().handle = Handle::new(ADDED);
        assert_eq!(doc.add_entity(entity).unwrap(), Handle::new(ADDED));
        doc.classes.add_or_update(DxfClass::new_entity("SURFACE", "AcDbSurface"));
        recoloured(doc, RAW_HANDLE).expect("write")
    }

    fn new_nurbs() -> EntityType {
        let mut surface = Surface::new(SurfaceKind::Nurb);
        surface.acis_data = AcisData::from_sab(solid_data(215));
        EntityType::Surface(Box::new(surface))
    }

    fn new_later_solid() -> EntityType {
        let mut solid = Solid3D::new();
        solid.acis_data = AcisData::from_sab(solid_data(LATER));
        EntityType::Solid3D(solid)
    }

    fn new_light() -> EntityType { EntityType::Light(Box::new(Light::new())) }

    #[test]
    fn what_was_read_keeps_its_form_beside_what_a_caller_adds() {
        let mut lost = Vec::new();
        for (way, read) in ALL_WAYS {
            let written = with_added(&nurbs_surface(AC1024), read, new_nurbs());
            if !kind_in(&written, RAW_HANDLE).starts_with(NURBS[0]) { lost.push(format!("the NURBS surface, read {way}")); }
            let written = with_added(&later_solid(), read, new_later_solid());
            lost.extend(lacks(&written, RAW_HANDLE, &solid_data(LATER), "the solid's body").map(|lost| format!("{lost}, read {way}")));
        }
        let written = with_added(&with_body_of(new_light(), AC1018, LIGHT), ALL_WAYS[0].1, new_light());
        if !acad_values(&written, RAW_HANDLE, true).is_empty() { lost.push("the light has a mark".into()); }
        assert_kept(lost);
    }

    #[test]
    fn control_what_a_caller_adds_takes_the_form_of_a_new_drawing() {
        for (way, read) in ALL_WAYS {
            assert_eq!(kind_in(&with_added(&nurbs_surface(AC1024), read, new_nurbs()), ADDED), "SURFACE/AcDbSurface", "read {way}");
            assert!(lacks(&with_added(&later_solid(), read, new_later_solid()), ADDED, &solid_data(LATER), "").is_some(), "read {way}");
            let written = with_added(&with_body_of(new_light(), AC1018, LIGHT), read, new_light());
            assert_eq!(acad_values(&written, ADDED, true), marked_values(MARK)[..2], "read {way}");
        }
    }

    #[test]
    fn control_a_constraint_that_a_caller_adds_takes_the_older_form() {
        for (way, read) in ALL_WAYS {
            let mut doc = read(INLINE_GROUP);
            let Some(ObjectType::Associative(object)) = doc.objects.get(&Handle::new(GROUP)) else { panic!("the group") };
            let mut added = object.clone();
            added.handle = Handle::new(ADDED);
            let AssociativeData::ConstraintGroup(group) = &mut added.data else { panic!("the group") };
            (group.action.owned_parameters, group.action.values) = (Vec::new(), Vec::new());
            assert_eq!(group.action.class_version, 2);
            doc.objects.insert(added.handle, ObjectType::Associative(added));
            let written = write(&doc);
            assert_eq!(action_version(&group_at(&written, ADDED)), 1, "read {way}: the added one");
            assert_eq!(action_version(&group_in(&written)), 2, "read {way}: the one that was read");
        }
    }

    #[test]
    fn control_the_nodes_of_a_constraint_that_a_caller_adds_are_written_by_their_numbers() {
        let source = group_out_of_order(AC1032);
        for (way, read) in ALL_WAYS {
            let mut doc = read(&source);
            let Some(ObjectType::Associative(object)) = doc.objects.get(&Handle::new(GROUP)) else { panic!("the group") };
            let mut added = object.clone();
            added.handle = Handle::new(ADDED);
            doc.objects.insert(added.handle, ObjectType::Associative(added));
            let AssociativeData::ConstraintGroup(group) = group_at(&write(&doc), ADDED) else { panic!("the added group") };
            assert_eq!(group.nodes.iter().map(|node| node.node_id).collect::<Vec<_>>(), [0, 4, 7], "read {way}");
        }
    }

    /// The text of a drawing, put into it a second time, into its paper space
    /// and into another drawing that was read.
    fn copies(source: &[u8], handle: u64, read: Read) -> [(&'static str, Vec<u8>); 3] {
        let read_from = read(source);
        let mut copy = read_from.get_entity(Handle::new(handle)).expect("the text").clone();
        copy.common_mut().handle = Handle::new(ADDED);
        let another = write(&CadDocument::with_version(read_from.version));
        let places = [("within the drawing", false), ("into the paper space", true), ("into another drawing", false)];
        places.map(|(what, in_paper_space)| {
            let mut doc = if what == "into another drawing" { read(&another) } else { read_from.clone() };
            let copy = copy.clone();
            let added = if in_paper_space { doc.add_paper_space_entity(copy) } else { doc.add_entity(copy) };
            assert_eq!(added.unwrap(), Handle::new(ADDED));
            (what, write(&doc))
        })
    }

    #[test]
    fn control_a_text_without_direction_that_a_caller_adds_or_copies_gets_that_of_its_angle() {
        let (source, handle) = text_without_direction(AC1018);
        for (way, read) in ALL_WAYS {
            for (what, written) in copies(&source, handle, read) {
                assert_eq!(direction_in(&written, ADDED), Vector3::UNIT_X, "read {way}, copied {what}");
            }
            let mut text = MText::new();
            text.value = "Added".into();
            text.dwg_x_direction = Some(Vector3::ZERO);
            text.common.handle = Handle::new(ADDED);
            let mut doc = read(&source);
            doc.add_entity(EntityType::MText(Box::new(text))).unwrap();
            assert_eq!(direction_in(&write(&doc), ADDED), Vector3::UNIT_X, "read {way}, added");
        }
    }

    /// A visitor of the read gives a light in the place of a line. It was not
    /// read, and has the mark that the format asks for.
    #[test]
    fn control_an_entity_that_a_visitor_gives_in_anothers_place_is_new() {
        let mut line = acadrust::Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        line.common.handle = Handle::new(RAW_HANDLE);
        let mut doc = CadDocument::with_version(AC1018);
        doc.classes.add_or_update(DxfClass::new_entity(LIGHT[0], LIGHT[1]));
        doc.add_entity(EntityType::Line(line)).unwrap();
        let source = write(&doc);
        for stored in [true, false] {
            let reader = DwgReader::from_stream(Cursor::new(&source[..]));
            let mut reader = if stored { reader.with_stored_form() } else { reader };
            let doc = reader.read_visiting(|_, entity| {
                let mut light = new_light();
                *light.common_mut() = entity.common().clone();
                Some(if let EntityType::Line(_) = entity { light } else { entity })
            }).unwrap();
            assert!(matches!(doc.get_entity(Handle::new(RAW_HANDLE)), Some(EntityType::Light(_))), "the visitor's light");
            assert_eq!(acad_values(&write(&doc), RAW_HANDLE, true), marked_values(MARK)[..2], "as stored {stored}");
        }
    }

    #[test]
    fn control_a_text_with_such_letters_that_a_caller_copies_is_written_with_escapes() {
        let (source, handle) = text_with_letters(AC1018);
        for (way, read) in ALL_WAYS {
            for (what, written) in copies(&source, handle, read) {
                assert_eq!(lacks(&written, ADDED, br"|c238;\U+0142", "the escape"), None, "read {way}, copied {what}");
            }
        }
    }

    #[test]
    fn control_a_later_body_that_a_caller_gives_a_solid_is_converted() {
        let given = {
            let mut data = build_box([5.0, 6.0, 7.0], 1.0, 2.0, 3.0);
            data.header.version = SatVersion::new(LATER, 0, 0);
            SabWriter::write(&data)
        };
        for (way, read) in ALL_WAYS {
            let mut doc = read(&later_solid());
            let Some(EntityType::Solid3D(solid)) = doc.get_entity_mut(Handle::new(RAW_HANDLE)) else { panic!("the solid") };
            solid.acis_data = AcisData::from_sab(given.clone());
            let written = write(&doc);
            assert!(lacks(&written, RAW_HANDLE, &solid_data(LATER), "").is_some(), "read {way}: the stored body is still there");
            assert!(lacks(&written, RAW_HANDLE, &given, "").is_some(), "read {way}: the later body is in the file");
        }
    }

    /// The definition of an underlay is another record than the underlay, and
    /// the list of classes is no record at all.
    #[test]
    fn a_save_adds_nothing_to_an_untouched_drawing_with_an_underlay() {
        let mut found = Vec::new();
        for version in [AC1015, AC1018, AC1032] {
            let source = underlay(version);
            let of = |file: &[u8]| {
                let raw = RawDrawing::read(file);
                let definition = raw.inventory().into_iter().find(|(_, kind)| kind.starts_with("PDFDEFINITION")).expect("the definition").0;
                (raw.classes.values().any(|(name, _)| name == "PDFUNDERLAY"), record_bytes(file, definition))
            };
            let stored = of(&source);
            assert!(!stored.0, "{version:?}: the source declares no other class");
            for (way, read) in ALL_WAYS {
                let written = of(&write(&read(&source)));
                if written.0 { found.push(format!("{version:?}, read {way}: another class is declared")); }
                if written.1 != stored.1 { found.push(format!("{version:?}, read {way}: the definition is another record")); }
            }
        }
        assert_kept(found);
    }

    // The mark of an older version where the file has none, or another number.

    const LIGHT: [&str; 2] = ["LIGHT", "AcDbLight"];

    /// The values that the application ACAD has on a record.
    fn acad_values(file: &[u8], handle: u64, entity: bool) -> Vec<XDataValue> {
        let raw = RawDrawing::read(file);
        let (code, mut frame) = raw.record(handle);
        let blocks = if entity {
            raw.objects.read_common_entity_data(&mut frame, code).common.eed_raw
        } else {
            raw.objects.read_common_non_entity_data(&mut frame, code).common.eed_raw
        };
        let acad = read_ordinary(file).app_ids.get("ACAD").map(|app| app.handle.value());
        blocks.iter().filter(|(app, _)| Some(*app) == acad)
            .flat_map(|(_, bytes)| acadrust::io::dwg::eed_codec::decode_values(bytes, raw.version >= AC1021, |_| None).unwrap()).collect()
    }

    fn unmarked() -> Vec<(&'static str, fn() -> EntityType, [&'static str; 2], DxfVersion, bool)> {
        marked_entities().into_iter()
            .flat_map(|(what, make, class)| [(what, make, class, AC1015, false), (what, make, class, AC1018, true)]).collect()
    }

    #[test]
    fn a_light_and_two_kinds_of_surface_without_the_mark_get_none() {
        let mut found = Vec::new();
        for (what, make, class, version, changed) in unmarked() {
            let source = with_body_of(make(), version, class);
            found.extend(check_own_format(&format!("{what} in {version:?}"), &source, RAW_HANDLE, changed, &ALL_WAYS[..1], |file| {
                let values = acad_values(file, RAW_HANDLE, true);
                (!values.is_empty()).then(|| format!("{values:?}"))
            }));
        }
        assert_kept(found);
    }

    /// A record of a solid's history, whose body the library wrote in a
    /// drawing of its own.
    fn history(class: [&str; 2], version: DxfVersion, data: &[Vec<u8>]) -> Vec<u8> {
        let body = write_body(history_body(history_object(class), version));
        with_record_and_data(CadDocument::with_version(version), class, &[], false, data, body)
    }

    fn history_object(class: [&str; 2]) -> DynamicBlockObject {
        let sweep = Box::<SolidHistorySweep>::default();
        let mut object = DynamicBlockObject::new(class[0], class[1]);
        object.data = DynamicBlockData::SolidHistoryNode(match class[0] {
            "ACSH_SWEEP_CLASS" => SolidHistoryOperation::Sweep(sweep),
            _ => SolidHistoryOperation::Extrusion(sweep),
        });
        object
    }

    fn history_body(mut object: DynamicBlockObject, version: DxfVersion) -> (Vec<bool>, Vec<(u64, DwgReferenceType)>) {
        let mut donor = CadDocument::with_version(version);
        object.handle = donor.allocate_handle();
        object.owner = donor.header.named_objects_dict_handle;
        let handle = object.handle;
        donor.objects.insert(handle, ObjectType::DynamicBlock(object));
        body_of(&write(&donor), handle.value(), false)
    }

    fn with_other_data(mut doc: CadDocument) -> Vec<u8> {
        let mut app = AppId::new("OTHER_DATA");
        app.handle = doc.allocate_handle();
        doc.app_ids.add(app).unwrap();
        let mut data = ExtendedDataRecord::new("OTHER_DATA");
        data.add_value(XDataValue::Integer16(7));
        doc.set_object_xdata_record(Handle::new(RAW_HANDLE), data);
        write(&doc)
    }

    const MATERIAL: [&str; 2] = ["ACSH_SUBENT_MATERIAL_CLASS", "AcDbShSubentMaterial"];

    /// A step of a solid's history that gives a face a material: any record of
    /// the drawing serves as that, here a layer.
    fn material_in(doc: CadDocument, kind: DwgReferenceType) -> Vec<u8> {
        let mut donor = DynamicBlockObject::new("ACSH_BOOLEAN_CLASS", "AcDbShBoolean");
        donor.data = DynamicBlockData::SolidHistoryNode(SolidHistoryOperation::Boolean(Box::default()));
        let (mut bits, references) = history_body(donor, doc.version);
        // Its last fields are a byte and two integers, each 0 in two bits.
        let shared = bits.len() - 12;
        assert!(bits.split_off(shared).iter().zip([false; 8].into_iter().chain([true, false, true, false])).all(|(bit, is)| *bit == is));
        let material = doc.layers.get("0").expect("the layer").handle.value();
        with_record(doc, MATERIAL, &[], false, |w| {
            write_body((bits, references))(w);
            w.write_bit_long(300);
            w.write_bit_long(400);
            w.write_handle(kind, material);
        })
    }

    /// The list of classes states a number of records, which another program
    /// may not have counted. It comes back while each record of the class is
    /// copied, and is counted once a caller changes one.
    #[test]
    fn a_map_and_a_faces_material_nobody_changed_leave_the_stated_number() {
        type Case = ([&'static str; 2], bool, fn(CadDocument) -> Vec<u8>);
        let cases: [Case; 2] = [(MAP, true, map_in), (MATERIAL, false, |doc| material_in(doc, DwgReferenceType::HardPointer))];
        let mut found = Vec::new();
        for ([name, cpp], is_entity, make) in cases {
            for (version, stated) in [AC1018, AC1021, AC1024, AC1032].into_iter().flat_map(|version| [3, 7].map(|stated| (version, stated))) {
                let mut doc = CadDocument::with_version(version);
                let mut class = if is_entity { DxfClass::new_entity(name, cpp) } else { DxfClass::new(name, cpp) };
                class.instance_count = stated;
                doc.classes.add_or_update(class);
                let source = make(doc);
                assert_eq!(stated_and_held(&source, name), (stated, 1), "{name} in {version:?}: the source");
                let record = record_bytes(&source, RAW_HANDLE);
                for (way, read) in ALL_WAYS {
                    let what = format!("{name} in {version:?}, {stated} stated, read {way}");
                    let written = write(&read(&source));
                    if stated_and_held(&written, name) != (stated, 1) {
                        found.push(format!("{what}: {} are stated", stated_and_held(&written, name).0));
                    }
                    if record_bytes(&written, RAW_HANDLE) != record { found.push(format!("{what}: another record")); }

                    let mut doc = read(&source);
                    if is_entity {
                        doc.get_entity_mut(Handle::new(RAW_HANDLE)).expect("the map").common_mut().color = RED;
                    } else {
                        let Some(ObjectType::DynamicBlock(object)) = doc.objects.get_mut(&Handle::new(RAW_HANDLE)) else { panic!("the step") };
                        let DynamicBlockData::SolidHistoryNode(SolidHistoryOperation::SubentMaterial(step)) = &mut object.data else { panic!("the step") };
                        assert_eq!(step.ordinal, 300);
                        step.ordinal = 301;
                    }
                    let written = write(&doc);
                    assert_eq!(stated_and_held(&written, name), (1, 1), "{what}: changed by a caller");
                    if is_entity {
                        assert_eq!(colour_in(&written, RAW_HANDLE), RED, "{what}: the caller's change");
                    } else {
                        assert!(record_bytes(&written, RAW_HANDLE) != record, "{what}: the caller's change");
                        let back = read_ordinary(&written);
                        let Some(ObjectType::DynamicBlock(object)) = back.objects.get(&Handle::new(RAW_HANDLE)) else { panic!("the step") };
                        assert!(matches!(&object.data, DynamicBlockData::SolidHistoryNode(SolidHistoryOperation::SubentMaterial(step)) if step.ordinal == 301), "{what}");
                    }
                }
            }
        }
        assert_kept(found);
    }

    /// A step of a solid's history that gives a face a material. A caller's
    /// other data on it is written, or refused by the object's handle.
    #[test]
    fn the_kind_of_reference_to_a_faces_material_stays() {
        let mut lost = Vec::new();
        for (version, kind) in [AC1018, AC1024, AC1032].into_iter()
            .flat_map(|version| [DwgReferenceType::HardPointer, DwgReferenceType::HardOwnership, DwgReferenceType::SoftPointer].map(|kind| (version, kind))) {
            let doc = CadDocument::with_version(version);
            let material = doc.layers.get("0").expect("the layer").handle.value();
            let source = material_in(doc, kind);
            let stored = body_of(&source, RAW_HANDLE, false);
            assert!(matches!(stored.1.last(), Some((handle, held)) if *handle == material && *held == kind), "{version:?}: the source");
            for (way, read) in ALL_WAYS {
                assert!(body_of(&write(&read(&source)), RAW_HANDLE, false) == stored, "{version:?}, read {way}: nobody changed it");
                let mut doc = read(&source);
                let mut data = ExtendedDataRecord::new("ACAD");
                data.add_value(XDataValue::Integer16(7));
                doc.set_object_xdata_record(Handle::new(RAW_HANDLE), data);
                match DwgWriter::write_to_vec(&doc) {
                    Ok(written) => {
                        assert_eq!(acad_values(&written, RAW_HANDLE, false), [XDataValue::Integer16(7)], "the caller's change");
                        let held = body_of(&written, RAW_HANDLE, false);
                        if held != stored { lost.push(format!("{version:?}, read {way}: {:X?}, not {kind:?}", held.1.last())); }
                    }
                    Err(error) if says(&error.to_string(), &[&hex(RAW_HANDLE)]) => println!("{version:?}, read {way}: {error}"),
                    Err(error) => lost.push(format!("{version:?}, read {way}: {error}")),
                }
            }
        }
        assert_kept(lost);
    }

    const HISTORIES: [[&str; 2]; 2] = [["ACSH_EXTRUSION_CLASS", "AcDbShExtrusion"], ["ACSH_SWEEP_CLASS", "AcDbShSweep"]];

    #[test]
    fn a_solids_history_without_the_mark_gets_none_where_a_caller_gives_it_other_data() {
        let wrong: Vec<_> = HISTORIES.into_iter().filter_map(|class| {
            let source = history(class, AC1018, &[]);
            assert_eq!(acad_values(&source, RAW_HANDLE, false), [], "{class:?}: the source");
            let values = acad_values(&with_other_data(read_as_stored(&source, ReadMode::Ordinary).unwrap()), RAW_HANDLE, false);
            (!values.is_empty()).then(|| format!("{}: {values:?}", class[0]))
        }).collect();
        assert!(wrong.is_empty(), "the file had no mark\n{}", wrong.join("\n"));
    }

    #[test]
    fn control_the_ordinary_read_gives_the_mark_where_the_record_is_written_anew() {
        let mark = marked_values(MARK)[..2].to_vec();
        for (what, make, class, version, _) in unmarked() {
            let source = with_body_of(make(), version, class);
            let written = recoloured(read_ordinary(&source), RAW_HANDLE).unwrap();
            assert_eq!(acad_values(&written, RAW_HANDLE, true), mark, "{what} in {version:?}");
        }
        for class in HISTORIES {
            assert_eq!(acad_values(&with_other_data(read_ordinary(&history(class, AC1018, &[]))), RAW_HANDLE, false), mark, "{class:?}");
        }
    }

    // ── What an AC1009 drawing holds and a DXF has no need of ───────────────

    /// A drawing with a linear dimension whose extension lines stand at 20
    /// degrees, and with a definition of an attribute and an attribute whose
    /// second points are stored although both are aligned to the left on
    /// their base line. This library's own writer made it.
    const STATED: &[u8] = include_bytes!("fixtures/r12/stated-angle-and-second-points.dwg");

    type InRelease12 = (Option<f64>, Option<Vector3>, Option<Vector3>);

    fn stated(file: &[u8]) -> InRelease12 {
        let doc = read_ordinary(file);
        let mut held = InRelease12::default();
        for entity in doc.entities() {
            match entity {
                EntityType::Dimension(dimension) => if let Dimension::Linear(linear) = &**dimension {
                    held.0 = Some((linear.ext_line_rotation.to_degrees() * 1e6).round() / 1e6);
                },
                EntityType::AttributeDefinition(definition) => held.1 = Some(definition.alignment_point),
                EntityType::Insert(insert) => held.2 = insert.attributes.first().map(|attribute| attribute.alignment_point),
                _ => {}
            }
        }
        held
    }

    #[test]
    fn an_ac1009_drawing_keeps_a_dimensions_angle() {
        assert_eq!(&STATED[..6], b"AC1009");
        assert_eq!(stated(STATED).0, Some(20.0), "the source");
        assert_eq!(stated(&rewrite_ordinary(STATED)).0, Some(20.0));
    }

    #[test]
    fn an_ac1009_drawing_keeps_the_second_points_of_attributes() {
        let points = (Some(Vector3::new(2.0, 3.0, 0.0)), Some(Vector3::new(22.0, 3.0, 0.0)));
        let held = |file: &[u8]| { let (_, definition, attribute) = stated(file); (definition, attribute) };
        assert_eq!(held(STATED), points, "the source");
        assert_eq!(held(&rewrite_ordinary(STATED)), points);
    }

    /// With an entity that AC1009 does not have the drawing is written by
    /// another way. Nobody touched the definition and the attribute: they keep
    /// their second points there too, or the save is refused by the name of
    /// the block or by a handle. Once more without the block's reference,
    /// beside which the library may refuse the drawing for another reason.
    #[test]
    fn an_ac1009_drawing_with_an_added_ellipse_keeps_the_second_points_or_is_refused() {
        let mut wrong = Vec::new();
        for with_reference in [true, false] {
            let mut doc = read_ordinary(STATED);
            let mut names = vec!["TAGGED".to_string()];
            let mut reference = None;
            for entity in doc.entities() {
                match entity {
                    EntityType::AttributeDefinition(definition) => names.push(hex(definition.common.handle.value())),
                    EntityType::Insert(insert) => reference = Some(insert.common.handle),
                    _ => {}
                }
            }
            if !with_reference { doc.remove_entity(reference.expect("the block's reference")).unwrap(); }
            let ellipse = acadrust::Ellipse::from_center_axes(Vector3::ZERO, Vector3::new(4.0, 0.0, 0.0), 0.5);
            doc.add_entity(EntityType::Ellipse(ellipse)).unwrap();
            match DwgWriter::write_to_vec(&doc) {
                Ok(written) => {
                    let (_, definition, attribute) = stated(&written);
                    let expected = (Some(Vector3::new(2.0, 3.0, 0.0)), with_reference.then(|| Vector3::new(22.0, 3.0, 0.0)));
                    if (definition, attribute) != expected { wrong.push(format!("with the reference {with_reference}: {definition:?}, {attribute:?}")); }
                }
                Err(error) => {
                    println!("with the reference {with_reference}: {error}");
                    if !names.iter().any(|name| says(&error.to_string(), &[name])) { wrong.push(format!("not named: {error}")); }
                }
            }
        }
        assert!(wrong.is_empty(), "the second points are lost\n{}", wrong.join("\n"));
    }

    // ── A macro project inside a record ─────────────────────────────────────

    /// AC1015 can hold the project in the object's own record. Its storage has
    /// bytes that say nothing, and one built anew would have none of them.
    #[test]
    fn a_macro_project_inside_a_record_is_not_built_anew() {
        use acadrust::compound_file::{
            BinaryRecord, CompoundEntry, CompoundFile, CompoundStream, CompoundStreamContent, StructuredStoragePayload,
        };
        let mut file = CompoundFile::default();
        file.root.entries.push(CompoundEntry::Stream(CompoundStream {
            name: "Module1".into(), class_id: [0; 16], state_bits: 0, creation_time: 0, modified_time: 0,
            content: CompoundStreamContent::Binary(BinaryRecord::split(&[7; 5000], 4096)),
        }));
        let mut storage = StructuredStoragePayload { compound_file: Some(file), ..Default::default() }.encode();
        storage[34..40].copy_from_slice(b"stored");
        let doc = CadDocument::with_version(AC1015);
        let record = raw_record(&doc, 81, false, 0, |w| {
            w.write_bit_long(storage.len() as i32);
            w.write_bytes(&storage);
        });
        let source = record.write_into(doc, "VBA_PROJECT", false);
        assert!(record.is_kept_in(&source), "the source");
        let mut wrong = Vec::new();
        for (way, read) in ALL_WAYS {
            let written = write(&read(&source));
            let [before, after] = [&source, &written].map(|file| {
                RawDrawing::read(file).inventory().contains_key(&record.handle).then(|| record_bytes(file, record.handle))
            }).map(Option::unwrap_or_default);
            if before != after {
                let differing: Vec<_> = before.iter().zip(&after).enumerate().filter(|(_, (before, after))| before != after)
                    .map(|(at, (before, after))| format!("{at}: {before:02X} to {after:02X}")).take(40).collect();
                wrong.push(format!("read {way}: {} bytes, not {}; {differing:?}", after.len(), before.len()));
            }
        }
        assert!(wrong.is_empty(), "the record is another one\n{}", wrong.join("\n"));
    }

    // ── A text of extended data in another code page ────────────────────────

    /// The stored text is in the code page that its block names. The same text
    /// under a caller's application would be written in the drawing's own
    /// code page, and has no room there.
    #[test]
    fn a_callers_text_that_has_no_room_is_not_let_through_by_a_stored_one() {
        let text = "\u{65E5}".repeat(60);
        let bytes = encoding_rs::SHIFT_JIS.encode(&text).0.into_owned();
        let page = (0..=60_u16).find(|page| encoding_from_dwg_code_page(*page) == encoding_rs::SHIFT_JIS.into()).expect("the page's number");
        let [high, low] = page.to_be_bytes();
        let block = [&[0, bytes.len() as u8, high, low][..], &bytes].concat();
        let mut wrong = Vec::new();
        for version in [AC1015, AC1018] {
            let mut doc = CadDocument::with_version(version);
            let [stored, given] = ["STORED_DATA", "GIVEN_DATA"].map(|name| {
                let mut app = AppId::new(name);
                app.handle = doc.allocate_handle();
                let handle = app.handle.value();
                doc.app_ids.add(app).unwrap();
                handle
            });
            let mut line = acadrust::Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0);
            line.common.extended_data.raw_dwg_eed.push((stored, block.clone()));
            let line = doc.add_entity(EntityType::Line(line)).unwrap();
            let source = write(&doc);
            let blocks = |file: &[u8]| {
                let raw = RawDrawing::read(file);
                let (code, mut frame) = raw.record(line.value());
                raw.objects.read_common_entity_data(&mut frame, code).common.eed_raw
            };
            assert_eq!(blocks(&source), [(stored, block.clone())], "{version:?}: the source");
            for (way, read) in ALL_WAYS {
                let mut doc = read(&source);
                let data = &mut doc.get_entity_mut(line).expect("the line").common_mut().extended_data;
                assert_eq!(data.records()[0].values, [XDataValue::String(text.clone())], "{version:?}: the stored text");
                let mut record = ExtendedDataRecord::new("GIVEN_DATA");
                record.add_value(XDataValue::String(text.clone()));
                data.add_record(record);
                match DwgWriter::write_to_vec(&doc) {
                    Ok(written) => {
                        let back = read_ordinary(&written);
                        let data = &back.get_entity(line).expect("the line").common().extended_data;
                        let whole = data.get_record("GIVEN_DATA").is_some_and(|record| record.values == [XDataValue::String(text.clone())]);
                        if !whole || blocks(&written)[0] != (stored, block.clone()) {
                            wrong.push(format!("{version:?}, read {way}: written as {:X?}", blocks(&written).iter().find(|(app, _)| *app == given)));
                        }
                    }
                    Err(error) if says(&error.to_string(), &[&hex(line.value())]) => println!("{version:?}, read {way}: {error}"),
                    Err(error) => wrong.push(format!("{version:?}, read {way}: {error}")),
                }
            }
        }
        assert!(wrong.is_empty(), "the text is cut or lost\n{}", wrong.join("\n"));
    }

    // ── Whether a record was read ───────────────────────────────────────────

    #[test]
    fn a_second_save_and_a_copy_of_the_document_write_the_same_records() {
        for (what, source) in [("a solid", later_solid()), ("a surface", nurbs_surface(AC1024)), ("a constraint", INLINE_GROUP.to_vec())] {
            for (way, read) in ALL_WAYS {
                let mut doc = read(&source);
                if what != "a constraint" { doc.get_entity_mut(Handle::new(RAW_HANDLE)).expect("the entity").common_mut().color = RED; }
                let first = write(&doc);
                assert!(RawDrawing::read(&write(&doc)).inventory() == RawDrawing::read(&first).inventory(), "{what}, read {way}");
                let handle = if what == "a constraint" { GROUP } else { RAW_HANDLE };
                for (again, file) in [("saved again", write(&doc)), ("a copy", write(&doc.clone()))] {
                    assert!(record_bytes(&file, handle) == record_bytes(&first, handle), "{what}, read {way}, {again}");
                }
            }
        }
    }

    #[test]
    fn control_a_solid_that_a_caller_takes_out_and_adds_again_is_new() {
        let source = later_solid();
        for (way, read) in ALL_WAYS {
            let mut doc = read(&source);
            let handle = Handle::new(RAW_HANDLE);
            let solid = doc.remove_entity(handle).expect("the solid");
            assert_eq!(doc.add_entity(solid).unwrap(), handle);
            assert!(lacks(&write(&doc), RAW_HANDLE, &solid_data(LATER), "").is_some(), "read {way}: the later data is in the file");
        }
    }

    /// Data of AC1024's own release and of a later one, as long as each other,
    /// so that one can stand in a record in the place of the other. They name
    /// another product than this library.
    fn own_and_later() -> [Vec<u8>; 2] {
        let of_release = |release, product: String| {
            let mut data = build_box([1.0, 2.0, 3.0], 2.0, 3.0, 4.0);
            data.header.version = SatVersion::new(release, 0, 0);
            data.header.product_id = product;
            SabWriter::write(&data)
        };
        let own = of_release(215, "Another product".into());
        // The name makes the two as long as each other.
        let later = (0..16).map(|more| of_release(LATER, format!("Another product{}", ".".repeat(more))))
            .find(|later| later.len() == own.len()).expect("data of the same length");
        [own, later]
    }

    /// An AC1024 drawing with a solid at `RAW_HANDLE` and a history, both of
    /// which hold data of a later release, which it gives, with the handle of
    /// the history's step.
    fn later_solid_with_history() -> (Vec<u8>, u64, Vec<u8>) {
        let [own, later] = own_and_later();
        let mut doc = CadDocument::with_version(AC1024);
        let mut solid = Solid3D::new();
        solid.common.handle = Handle::new(RAW_HANDLE);
        solid.acis_data = AcisData::from_sab(own.clone());
        let solid = doc.add_entity(EntityType::Solid3D(solid)).unwrap();
        let step = SolidHistoryBrep { base: SolidHistoryNodeBase::new(1), acis_data: AcisData::from_sab(own.clone()), ..Default::default() };
        let step = doc.create_solid_history(solid, SolidHistoryOperation::Brep(Box::new(step))).expect("a history").nodes[0].value();
        let mut file = write(&doc);
        for handle in [RAW_HANDLE, step] { put(&mut file, handle, &own, &later); }
        (file, step, later)
    }

    /// The solid copied within the drawing, with its history: the file, and
    /// the handle of the copied step.
    fn with_copied_history(source: &[u8], read: Read) -> (Vec<u8>, u64) {
        let mut doc = read(source);
        let mut solid = doc.get_entity(Handle::new(RAW_HANDLE)).expect("the solid").clone();
        solid.common_mut().handle = Handle::new(ADDED);
        doc.add_entity(solid).unwrap();
        let copied = doc.copy_solid_history(Handle::new(RAW_HANDLE), Handle::new(ADDED)).expect("a copy").nodes[0].value();
        (write(&doc), copied)
    }

    #[test]
    fn a_solid_and_its_history_keep_their_later_data_beside_a_copy() {
        let (source, step, later) = later_solid_with_history();
        let mut lost = Vec::new();
        for (way, read) in ALL_WAYS {
            let (written, _) = with_copied_history(&source, read);
            for (what, handle) in [("the solid's body", RAW_HANDLE), ("the history's body", step)] {
                lost.extend(lacks(&written, handle, &later, what).map(|lost| format!("read {way}: {lost}")));
            }
        }
        assert_kept(lost);
    }

    #[test]
    fn control_a_copied_solid_and_its_history_are_converted() {
        let (source, _, later) = later_solid_with_history();
        for (way, read) in ALL_WAYS {
            let (written, copied) = with_copied_history(&source, read);
            for (what, handle) in [("the solid", ADDED), ("the history", copied)] {
                assert!(lacks(&written, handle, &later, "").is_some(), "read {way}: the copy of {what} has the later data");
            }
        }
    }

    /// A layer that a caller puts at the constraint's handle makes the repair
    /// move one of the two. The constraint was read, wherever it stands then.
    #[test]
    fn a_constraint_that_a_repair_moves_keeps_the_stored_form_of_its_action() {
        for (way, read) in ALL_WAYS {
            let mut doc = read(INLINE_GROUP);
            let mut layer = Layer::new("AT_THE_SAME_HANDLE");
            layer.handle = Handle::new(GROUP);
            doc.layers.add(layer).unwrap();
            let report = doc.repair();
            println!("read {way}: {:?}", report.actions);
            let group = doc.objects.iter().find_map(|(handle, object)| match object {
                ObjectType::Associative(object) if matches!(object.data, AssociativeData::ConstraintGroup(_)) => Some(handle.value()),
                _ => None,
            }).expect("the constraint");
            assert_eq!(action_version(&group_at(&write(&doc), group)), 2, "read {way}");
        }
    }

    /// A limit: another object that a caller puts at the key of one that was
    /// read, in the public `objects`, can count as read. Whether it gets the
    /// mark of a new one is printed; it gets no other.
    #[test]
    fn limit_an_object_put_at_the_key_of_one_that_was_read_may_count_as_read() {
        for class in HISTORIES {
            let source = history(class, AC1018, &[]);
            let mut doc = read_as_stored(&source, ReadMode::Ordinary).unwrap();
            let mut object = history_object(class);
            (object.handle, object.owner) = (Handle::new(RAW_HANDLE), doc.header.named_objects_dict_handle);
            assert!(doc.objects.insert(object.handle, ObjectType::DynamicBlock(object)).is_some(), "{class:?}: the one that was read");
            let values = acad_values(&write(&doc), RAW_HANDLE, false);
            println!("{}: {values:?}", class[0]);
            assert!(values.is_empty() || values == marked_values(MARK)[..2], "{class:?}: {values:?}");
        }
    }

    // ── The form of a polyface mesh's references ────────────────────────────

    /// A limit: a polyface mesh names its corners, its faces and its end
    /// marker by references that own them, whatever form the file has for
    /// them. The drawing was made by a library that writes plain ones. The
    /// objects, their order and the owner each of them names stay the same;
    /// the form is printed and not demanded.
    #[test]
    fn limit_a_polyface_meshs_references_to_its_parts_take_the_librarys_own_form() {
        const MADE: &[u8] = include_bytes!("fixtures/subentity-data/subentities-AC1032.dwg");
        const MESH_OF_FACES: u64 = 0x73;
        let written = rewrite_stored(MADE);
        let [before, after] = [MADE, &written].map(|file| body_of(file, MESH_OF_FACES, true));
        println!("the references as stored {:?}, as written {:?}", before.1, after.1);
        let named = |references: &[(u64, DwgReferenceType)]| references.iter().map(|(handle, _)| *handle).collect::<Vec<_>>();
        assert_eq!(named(&before.1), [0x75, 0x76, 0x77, 0x78, 0x74]);
        assert_eq!(named(&after.1), named(&before.1));
        assert_eq!(after.0, before.0, "the mesh's own data");
        for (part, _) in &before.1 {
            assert_eq!([MADE, &written].map(|file| entity_owner(file, *part)), [MESH_OF_FACES; 2], "{part:X}");
        }
    }

    // ── Macros ──────────────────────────────────────────────────────────────

    #[test]
    fn control_a_drawing_with_macros_is_refused_as_stored_by_the_name_of_the_part() {
        for version in [AC1018, AC1021, AC1024, AC1027, AC1032] {
            let source = with_parts(version, &[Part::new(MACROS, 5213)]);
            assert_refused(&source, ReadMode::Ordinary, &format!("{version:?}, macros"), &[MACROS]);
        }
    }

    // ── A caller's change of what few entities have ─────────────────────────

    // An entity of a class that the library does not know is kept as the
    // bytes it was read from. A change of it cannot be written, so the save is
    // refused and says what was changed.

    const GRAPHICS: [u8; 12] = [12, 0, 0, 0, 1, 0, 0, 0, 0xA5, 0x5A, 0xC3, 0x3C];

    /// A field that nearly every entity leaves empty: its name here, a word
    /// for it in the refusal, and a change of it alone.
    type Field = (&'static str, &'static str, fn(&mut EntityCommon, Handle));

    /// The last two have no place in the record of an entity in this format; a
    /// change of them is refused like one of the others.
    const FIELDS: [Field; 11] = [
        ("reactors", "reactors", |c, h| c.reactors = vec![h]),
        ("extension dictionary", "extension dictionary", |c, h| c.xdictionary_handle = Some(h)),
        ("stored graphics", "stored graphics", |c, _| c.graphic_data = Some(GRAPHICS.to_vec())),
        ("colour book", "color book handle", |c, h| c.color_book_handle = Some(h)),
        ("visual style", "visual style", |c, h| c.full_visual_style_handle = Some(h)),
        ("visual style of the faces", "visual style", |c, h| c.face_visual_style_handle = Some(h)),
        ("visual style of the edges", "visual style", |c, h| c.edge_visual_style_handle = Some(h)),
        ("material", "material", |c, h| c.material_handle = Some(h)),
        ("plot style", "plot style", |c, h| c.plotstyle_handle = Some(h)),
        ("colour name", "color", |c, _| c.color_name = Some("BOOK$Own".into())),
        ("data of release 12", "R12 data", |c, _| {
            c.r12_metadata = Some(R12EntityMetadata { viewport: Some(2), child_viewports: Vec::new() });
        }),
    ];

    #[test]
    fn control_a_callers_change_of_a_field_that_few_entities_have_is_refused_where_the_bytes_are_kept() {
        let entity = Handle::new(RAW_HANDLE);
        let mut doc = drawing_with_class(AC1032, &("OWNENTITY", "AcDbOwnEntity"), true);
        let record = raw_record(&doc, RAW_CLASS, true, 0, |w| w.write_bit_long(0x0123_4567));
        let mut circle = Circle::new();
        circle.common.handle = Handle::new(CIRCLE);
        doc.add_entity(EntityType::Circle(circle)).unwrap();
        // The entity owns a dictionary that its record does not name: when a
        // caller names it, the field changes and the entity's dictionary not.
        let mut dictionary = Dictionary::new();
        dictionary.handle = doc.allocate_handle();
        dictionary.owner = entity;
        let owned = dictionary.handle;
        doc.objects.insert(owned, ObjectType::Dictionary(dictionary));
        let root = doc.header.named_objects_dict_handle;
        let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&root) else { panic!("the root dictionary") };
        entries.add_entry("OWNED", owned);
        let source = record.write_into(doc, "OWNENTITY", true);

        let read = read_as_stored(&source, ReadMode::Ordinary).unwrap();
        let common = read.get_entity(entity).unwrap().common();
        assert!(read.get_entity(entity).unwrap().is_kept_as_stored_bytes());
        assert_eq!((common.xdictionary_handle, read.extension_dictionary_handle(entity)), (None, Some(owned)));
        assert!(record.is_kept_in(&write(&read)), "nobody changed the entity");
        let encode = |doc: &CadDocument| DwgWriter::encode_records(doc, [entity, Handle::new(CIRCLE)]).unwrap();
        let before = encode(&read);
        assert!(before.contains_key(&entity) && before.contains_key(&Handle::new(CIRCLE)));

        let mut wrong = Vec::new();
        for (name, word, set) in FIELDS {
            let mut doc = read.clone();
            set(doc.get_entity_mut(entity).unwrap().common_mut(), owned);
            assert_ne!(doc.get_entity(entity).unwrap().common(), common, "{name}: changed");
            let mut out = Cursor::new(Vec::new());
            match DwgWriter::write_to_writer(&mut out, &doc) {
                Ok(()) => wrong.push(format!("{name}: saved without a word")),
                Err(error) => {
                    let error = error.to_string();
                    if !says(&error, &[&hex(RAW_HANDLE)]) || !error.contains(word) || !out.into_inner().is_empty() {
                        wrong.push(format!("{name}: {error}"));
                    }
                }
            }
            let after = encode(&doc);
            if after.contains_key(&entity) || after.get(&Handle::new(CIRCLE)) != before.get(&Handle::new(CIRCLE)) {
                wrong.push(format!("{name}: a record for the changed entity, or another one for the circle"));
            }
            // Put back, the entity is again what was read.
            *doc.get_entity_mut(entity).unwrap().common_mut() = common.clone();
            assert!(record.is_kept_in(&write(&doc)), "{name}: put back as it was");
        }
        assert!(wrong.is_empty(), "a caller's change is lost or not named:\n{}", wrong.join("\n"));
    }

    // ── What the readers of the change found ────────────────────────────────

    /// A real that is no number, as a file can hold one, and one that a source
    /// is written with, to be found and replaced.
    const NO_NUMBER: u64 = 0x7ff8_0000_0000_00a5;
    const REAL: f64 = 1.234_567_8;

    fn put_no_number(file: &mut Vec<u8>, handle: u64) { put(file, handle, &REAL.to_le_bytes(), &NO_NUMBER.to_le_bytes()); }

    /// What becomes of a record nobody touched, in both ways of reading: the
    /// drawing is refused, or the record is another one.
    fn refused_or_altered(what: &str, source: &[u8], handle: u64) -> Vec<String> {
        let stored = read_as_stored(source, ReadMode::Ordinary).map_err(|error| error.to_string());
        [("as stored", stored), ("in the ordinary way", Ok(read_ordinary(source)))].into_iter().filter_map(|(way, doc)| {
            match doc.and_then(|doc| DwgWriter::write_to_vec(&doc).map_err(|error| error.to_string())) {
                Ok(written) if record_bytes(&written, handle) == record_bytes(source, handle) => None,
                Ok(_) => Some(format!("{what}, read {way}: another record")),
                Err(error) => Some(format!("{what}, read {way}: {error}")),
            }
        }).collect()
    }

    fn assert_as_read(found: Vec<String>) { assert!(found.is_empty(), "nobody touched it\n{}", found.join("\n")); }

    fn action_in(data: &mut AssociativeData) -> &mut AssocAction {
        match data {
            AssociativeData::Action(action) => action,
            AssociativeData::ConstraintGroup(group) => &mut group.action,
            AssociativeData::Network(network) => &mut network.action,
            AssociativeData::Variable(variable) => &mut variable.action,
            _ => panic!("no action: {data:?}"),
        }
    }

    fn value_of(real: f64) -> AssocValueParam {
        let value = AssocEvalVariant { code: 40, value: AssocEvalValue::Real(real) };
        AssocValueParam { name: "own".into(), variables: vec![AssocValueParamVariable { value, handle: Handle::NULL }], ..Default::default() }
    }

    #[test]
    fn a_value_that_is_no_number_in_an_action_refuses_no_drawing() {
        let mut found = Vec::new();
        for version in [AC1027, AC1032] {
            for (what, names, mut data) in actions_with_a_value() {
                action_in(&mut data).values = vec![value_of(REAL)];
                let mut doc = holding(names, data);
                doc.version = version;
                let mut source = write(&doc);
                put_no_number(&mut source, HOLDER);
                found.extend(refused_or_altered(&format!("{what} in {version:?}"), &source, HOLDER));
            }
        }
        assert_as_read(found);
    }

    #[test]
    fn a_number_that_is_none_in_an_edges_curve_refuses_no_drawing() {
        let mut found = Vec::new();
        for version in [AC1015, AC1018, AC1024, AC1032] {
            let ends = [Vector3::new(REAL, 2.0, 3.0), Vector3::UNIT_X].map(AssocCurveValue::Point).to_vec();
            let mut doc = document_with(vec![parameter(None, ends, 23)]);
            doc.version = version;
            let mut source = write(&doc);
            put_no_number(&mut source, PARAMETER);
            found.extend(refused_or_altered(&format!("{version:?}"), &source, PARAMETER));
        }
        assert_as_read(found);
    }

    /// A value that a caller adds where the format has no place for it stays
    /// refused, be it a number or none.
    #[test]
    fn control_a_value_that_is_no_number_and_that_a_caller_adds_is_refused() {
        let mut doc = document_with(vec![plain_action(AssocAction { class_version: 1, ..Default::default() })]);
        doc.version = AC1024;
        let source = write(&doc);
        for (way, read) in ALL_WAYS {
            let mut doc = read(&source);
            let Some(ObjectType::Associative(object)) = doc.objects.get_mut(&Handle::new(HOLDER)) else { panic!("the action") };
            action_in(&mut object.data).values.push(value_of(f64::from_bits(NO_NUMBER)));
            assert_eq!(not_refused_for_values(&doc), None, "read {way}");
        }
    }

    const DESCRIPTION: &str = "AcAecLayerStandard";

    /// Values of so many bytes, and those bytes: another block takes their
    /// place in a record.
    fn as_long_as(mut length: usize, byte: u8) -> (Vec<XDataValue>, Vec<u8>) {
        let (mut values, mut bytes) = (Vec::new(), Vec::new());
        while length > 0 {
            let piece = if length > 257 { 200 } else { length };
            length -= piece;
            let filler = vec![byte; piece - 2];
            bytes.extend([4, filler.len() as u8]);
            bytes.extend(&filler);
            values.push(XDataValue::BinaryData(filler));
        }
        (values, bytes)
    }

    /// A drawing with these blocks of `app` on a record, each by whether it is
    /// under the second registration of the application, which the drawing has
    /// then, and the blocks as stored.
    fn registered(
        app: &str, put_record: fn(&mut CadDocument, Handle), version: DxfVersion, blocks: &[(bool, Vec<u8>)],
    ) -> (Vec<u8>, u64, Vec<Block>) {
        let used = RawDrawing::read(&write(&CadDocument::with_version(version))).inventory();
        // Handles of one byte: another takes its place in a record.
        let mut free = (1..=0xFF).rev().filter(|handle| !used.contains_key(handle)).map(Handle::new);
        let mut doc = CadDocument::with_version(version);
        let first = match doc.app_ids.get(app) {
            Some(app) => app.handle,
            None => {
                let mut own = AppId::new(app);
                own.handle = free.next().unwrap();
                let handle = own.handle;
                doc.app_ids.add(own).unwrap();
                handle
            }
        };
        let second = free.next().unwrap();
        if blocks.iter().any(|(is_second, _)| *is_second) {
            let mut again = AppId::new(app);
            again.handle = second;
            doc.app_ids.add_allow_duplicate(again);
        }
        let record = doc.allocate_handle();
        put_record(&mut doc, record);
        let mut exchanges = Vec::new();
        // One without bytes only has the application registered again.
        for (at, (is_second, bytes)) in blocks.iter().filter(|(_, bytes)| !bytes.is_empty()).enumerate() {
            let mut held = AppId::new(format!("HELD_DATA_{at}"));
            held.handle = free.next().unwrap();
            let own = if *is_second { second } else { first };
            let (values, pieces) = as_long_as(bytes.len(), 0xA0 | at as u8);
            let given = [&[held.handle.value() as u8][..], &pieces].concat();
            exchanges.push((given, [&[own.value() as u8][..], bytes].concat(), (own.value(), bytes.clone())));
            let mut block = ExtendedDataRecord::new(&held.name);
            block.values = values;
            doc.app_ids.add(held).unwrap();
            match doc.objects.get_mut(&record) {
                Some(ObjectType::Field(field)) => field.xdata.add_record(block),
                _ => doc.object_xdata.entry(record).or_default().add_record(block),
            }
        }
        let mut file = write(&doc);
        let record = record.value();
        for (from, to, _) in &exchanges { put(&mut file, record, from, to); }
        let stored: Vec<Block> = exchanges.into_iter().map(|(_, _, block)| block).collect();
        assert_eq!(blocks_of(&file, record), stored, "{version:?}: the source");
        (file, record, stored)
    }

    fn put_layer(doc: &mut CadDocument, handle: Handle) {
        let mut layer = Layer::new("Holder");
        layer.handle = handle;
        doc.layers.add(layer).unwrap();
    }

    /// 40 letters of another code page than the drawing's, in which they take
    /// 280 bytes and have no room.
    fn letters_without_room() -> Vec<u8> { [&[0, 40, 0, 33][..], &[0xFE; 40]].concat() }

    /// A layer that nobody touched has a text beside its description that this
    /// library could not write itself. The ordinary read keeps the last of two
    /// registrations of an application, and its data under that one.
    #[test]
    fn a_layer_with_a_text_that_has_no_room_beside_its_description_is_written_back() {
        let described = [&[0, 0, 0, 30, 0, 9, 0, 30][..], b"described"].concat();
        let with_no_number = [&letters_without_room()[..], &[40], &NO_NUMBER.to_le_bytes()].concat();
        let mut found = Vec::new();
        for version in [AC1015, AC1018] {
            for long in [letters_without_room(), with_no_number.clone()] {
                for (first, second) in [(false, false), (false, true), (true, false), (true, true)] {
                    for blocks in [[(first, described.clone()), (second, long.clone())], [(first, long.clone()), (second, described.clone())]] {
                        let what = format!("{version:?}, registered {first} and {second}, {} bytes first", blocks[0].1.len());
                        let (source, layer, stored) = registered(DESCRIPTION, put_layer, version, &blocks);
                        let as_stored = read_as_stored(&source, ReadMode::Ordinary).map_err(|error| error.to_string());
                        for (way, doc) in [("as stored", as_stored), ("in the ordinary way", Ok(read_ordinary(&source)))] {
                            let written = doc.and_then(|doc| {
                                assert_eq!(doc.layers.get("Holder").unwrap().description, "described", "{what}, read {way}");
                                DwgWriter::write_to_vec(&doc).map_err(|error| error.to_string())
                            });
                            let mut expected = stored.clone();
                            if way != "as stored" && (first || second) {
                                let last = stored[usize::from(!first)].0;
                                expected.iter_mut().for_each(|block| block.0 = last);
                            }
                            match written.map(|file| blocks_of(&file, layer)) {
                                Ok(written) if written == expected => {}
                                other => found.push(format!("{what}, read {way}: {other:X?}")),
                            }
                        }
                    }
                }
            }
        }
        assert_as_read(found);
    }

    /// The same where one block holds both, the long text being the description
    /// itself, and for the application of a layer's transparency, whose number
    /// stands in the first block or in none.
    #[test]
    fn a_layers_texts_that_have_no_room_are_written_back_in_one_block_and_beside_its_transparency() {
        let long = letters_without_room();
        let number = vec![71, 0xDF, 0, 0, 2];
        let no_number = [&[40][..], &NO_NUMBER.to_le_bytes()].concat();
        let first_text = vec![0, 0, 0, 30];
        let cases = [
            (DESCRIPTION, vec![(false, [&first_text[..], &long].concat())]),
            (DESCRIPTION, vec![(false, [&first_text[..], &long, &no_number].concat())]),
            (DESCRIPTION, vec![(true, [&no_number[..], &first_text, &long].concat())]),
            ("AcCmTransparency", vec![(false, number.clone()), (true, long.clone())]),
            ("AcCmTransparency", vec![(true, [&number[..], &long].concat())]),
            ("AcCmTransparency", vec![(false, long.clone()), (true, [&number[..], &long, &no_number].concat())]),
        ];
        let mut found = Vec::new();
        for (app, blocks) in cases {
            for version in [AC1015, AC1018] {
                let (source, layer, stored) = registered(app, put_layer, version, &blocks);
                let as_stored = read_as_stored(&source, ReadMode::Ordinary).map_err(|error| error.to_string());
                for (way, doc) in [("as stored", as_stored), ("in the ordinary way", Ok(read_ordinary(&source)))] {
                    let written = doc.and_then(|doc| DwgWriter::write_to_vec(&doc).map_err(|error| error.to_string()));
                    match written.map(|file| blocks_of(&file, layer)) {
                        // The ordinary read keeps one registration of the two.
                        Ok(written) if written.iter().map(|block| &block.1).eq(stored.iter().map(|block| &block.1))
                            && (way != "as stored" || written == stored) => {}
                        other => found.push(format!("{app}, {version:?}, read {way}: {other:X?}, not {stored:X?}")),
                    }
                }
            }
        }
        assert_as_read(found);
    }

    /// A light or a surface without the version mark has a text that fits in
    /// the code page it names and has no room in the drawing's. The mark of the
    /// ordinary read would have that text written anew: it is left out.
    #[test]
    fn a_record_without_the_mark_whose_text_has_no_room_is_written_back() {
        let mut found = Vec::new();
        for (what, make, class) in marked_entities() {
            for (version, changed) in [(AC1015, false), (AC1018, false), (AC1018, true)] {
                let source = with_body_and_data(make(), version, class, &[letters_without_room()]);
                let stored = blocks_of_entity(&source, RAW_HANDLE);
                for (way, read) in ALL_WAYS {
                    let mut doc = read(&source);
                    if changed { doc.get_entity_mut(Handle::new(RAW_HANDLE)).unwrap().common_mut().color = RED; }
                    match DwgWriter::write_to_vec(&doc) {
                        Ok(written) if blocks_of_entity(&written, RAW_HANDLE) == stored => {}
                        Ok(written) => found.push(format!("{what} in {version:?}, read {way}: {:X?}", blocks_of_entity(&written, RAW_HANDLE))),
                        Err(error) => found.push(format!("{what} in {version:?}, read {way}: {error}")),
                    }
                }
            }
        }
        assert_as_read(found);
    }

    /// The same for a visual style, which is no entity.
    #[test]
    fn a_visual_style_without_the_mark_whose_text_has_no_room_is_written_back() {
        let filler = vec![0xA5; letters_without_room().len() - 2];
        let mut found = Vec::new();
        for version in [AC1015, AC1018] {
            let (mut source, style, _) = unmarked_visual_style(version, Some(vec![XDataValue::BinaryData(filler.clone())]));
            put(&mut source, style, &[&[4, filler.len() as u8][..], &filler].concat(), &letters_without_room());
            let stored = blocks_of(&source, style);
            for ((way, read), changed) in ALL_WAYS.into_iter().flat_map(|way| [(way, false), (way, true)]) {
                match saved_with_another_name(read(&source), style, changed) {
                    Ok(written) if blocks_of(&written, style) == stored => {}
                    Ok(written) => found.push(format!("{version:?}, read {way}, changed {changed}: {:X?}", blocks_of(&written, style))),
                    Err(error) => found.push(format!("{version:?}, read {way}, changed {changed}: {error}")),
                }
            }
        }
        assert_as_read(found);
    }

    /// 150 texts of 32 letters in another code page than the drawing's: 5,400
    /// bytes. In the drawing's page each text still has room, and all of them
    /// together would take 34,200.
    fn texts_without_room_together() -> Vec<u8> { [&[0, 32, 0, 33][..], &[0xFE; 32]].concat().repeat(150) }

    /// The bound of a block is that of what the writer writes. A light without
    /// the version mark keeps its block as it was read: the mark is left out
    /// where the block would be written anew with it.
    #[test]
    fn a_block_that_would_be_too_long_when_written_anew_is_copied() {
        let mut found = Vec::new();
        for (version, changed) in [(AC1015, false), (AC1018, false), (AC1018, true)] {
            let source = with_body_and_data(new_light(), version, LIGHT, &[texts_without_room_together()]);
            let stored = blocks_of_entity(&source, RAW_HANDLE);
            let as_stored = read_as_stored(&source, ReadMode::Ordinary).map_err(|error| error.to_string());
            for (way, doc) in [("as stored", as_stored), ("in the ordinary way", Ok(read_ordinary(&source)))] {
                let written = doc.and_then(|mut doc| {
                    if changed { doc.get_entity_mut(Handle::new(RAW_HANDLE)).unwrap().common_mut().color = RED; }
                    DwgWriter::write_to_vec(&doc).map_err(|error| error.to_string())
                });
                match written.map(|file| blocks_of_entity(&file, RAW_HANDLE) == stored) {
                    Ok(true) => {}
                    other => found.push(format!("a light in {version:?}, changed {changed}, read {way}: {other:?}")),
                }
            }
        }
        // On a layer, under the application of its transparency, of which the
        // drawing has a second registration, and under others.
        let (long, described) = (texts_without_room_together(), [&[0, 0, 0, 30, 0, 9, 0, 30][..], b"described"].concat());
        let cases = [
            ("AcCmTransparency", vec![(false, long.clone()), (true, Vec::new())]),
            ("AcCmTransparency", vec![(false, vec![71, 0xDF, 0, 0, 2]), (false, long.clone())]),
            (DESCRIPTION, vec![(false, described), (false, long.clone())]),
            ("ACAD", vec![(false, long)]),
        ];
        for (app, blocks) in cases {
            for version in [AC1015, AC1018] {
                let (source, layer, stored) = registered(app, put_layer, version, &blocks);
                let as_stored = read_as_stored(&source, ReadMode::Ordinary).map_err(|error| error.to_string());
                for (way, doc) in [("as stored", as_stored), ("in the ordinary way", Ok(read_ordinary(&source)))] {
                    let written = doc.and_then(|doc| DwgWriter::write_to_vec(&doc).map_err(|error| error.to_string()));
                    let kept = written.map(|file| {
                        blocks_of(&file, layer).iter().map(|block| &block.1).eq(stored.iter().map(|block| &block.1))
                    });
                    if kept != Ok(true) { found.push(format!("{app} in {version:?}, read {way}: {kept:?}")); }
                }
            }
        }
        assert_as_read(found);
    }

    fn change_first_text(data: &mut acadrust::xdata::ExtendedData) {
        let mut record = data.records()[0].clone();
        record.values[0] = XDataValue::String("changed".into());
        data.remove_record("ACAD");
        data.add_record(record);
    }

    /// The same block with one text changed is written anew, and has no room.
    #[test]
    fn control_a_block_that_is_written_anew_and_too_long_is_refused_by_name() {
        for version in [AC1015, AC1018] {
            let source = with_body_and_data(new_light(), version, LIGHT, &[texts_without_room_together()]);
            let (of_layer, layer, _) = registered("ACAD", put_layer, version, &[(false, texts_without_room_together())]);
            for (way, read) in ALL_WAYS {
                let mut doc = read(&source);
                let data = &mut doc.get_entity_mut(Handle::new(RAW_HANDLE)).unwrap().common_mut().extended_data;
                change_first_text(data);
                let error = DwgWriter::write_to_vec(&doc).map(drop).expect_err("a block of 34,000 bytes").to_string();
                assert!(says(&error, &[&hex(RAW_HANDLE)]) && error.contains("32767"), "a light in {version:?}, read {way}: {error}");

                let mut doc = read(&of_layer);
                change_first_text(doc.object_xdata.get_mut(&Handle::new(layer)).expect("the layer's data"));
                let error = DwgWriter::write_to_vec(&doc).map(drop).expect_err("a block of 34,000 bytes").to_string();
                assert!(says(&error, &[&hex(layer)]) && error.contains("32767"), "a layer in {version:?}, read {way}: {error}");
            }
        }
    }

    /// Before AC1021 a block's units and a style's mark and font are data of an
    /// application. Read as it is stored, a drawing keeps two registrations of
    /// one, and what is under the second stays there.
    #[test]
    fn a_value_under_the_second_of_two_registrations_is_read_as_stored() {
        let text = |text: &str| [&[0, text.len() as u8, 0, 30][..], text.as_bytes()].concat();
        let units = [text("DesignCenter Data"), vec![2, 0, 70, 1, 0, 70, 4, 0, 2, 1]].concat();
        let mark = [text("AnnotativeData"), vec![2, 0, 70, 1, 0, 70, 1, 0, 2, 1]].concat();
        let font = [text("Arial"), vec![71, 34, 0, 0, 0]].concat();
        fn put_style(doc: &mut CadDocument, handle: Handle) {
            let mut style = TextStyle::new("Holder");
            style.handle = handle;
            doc.text_styles.add(style).unwrap();
        }
        fn put_block(doc: &mut CadDocument, handle: Handle) {
            let mut record = BlockRecord::new("Holder");
            record.handle = handle;
            (record.block_entity_handle, record.block_end_handle) = (doc.allocate_handle(), doc.allocate_handle());
            doc.block_records.add(record).unwrap();
        }
        type Case<'a> = (&'a str, fn(&mut CadDocument, Handle), &'a [u8], fn(&CadDocument, Handle) -> bool);
        let cases: [Case<'_>; 3] = [
            ("ACAD", put_block, &units, |doc, handle| doc.block_records.iter().any(|record| record.handle == handle && record.units == 4)),
            ("AcadAnnotative", put_style, &mark, |doc, handle| doc.text_styles.iter().any(|style| style.handle == handle && style.annotative)),
            ("ACAD", put_style, &font, |doc, handle| doc.text_styles.iter().any(|style| style.handle == handle && style.true_type_font == "Arial")),
        ];
        let mut found = Vec::new();
        for (app, put_record, bytes, is_read) in cases {
            for version in [AC1015, AC1018] {
                let (source, record, stored) = registered(app, put_record, version, &[(true, bytes.to_vec())]);
                let doc = read_as_stored(&source, ReadMode::Ordinary).expect("the drawing");
                if !is_read(&doc, Handle::new(record)) { found.push(format!("{app} in {version:?}: {bytes:X?} is not read")); }
                let written = blocks_of(&write(&doc), record);
                if written != stored { found.push(format!("{app} in {version:?}: {written:X?} for {stored:X?}")); }
            }
        }
        assert_as_read(found);
    }

    /// The ordinary read keeps the last registration alone, and gives it only
    /// a layer's own data. Another block under the first is lost where the
    /// record is written anew.
    #[test]
    fn limit_the_ordinary_read_loses_other_data_under_the_first_of_two_registrations() {
        for version in [AC1015, AC1018] {
            let own = [&[0, 4, 0, 30][..], b"text"].concat();
            let (source, layer, stored) = registered("ACAD", put_layer, version, &[(false, own), (true, Vec::new())]);
            assert!(blocks_of(&rewrite_ordinary(&source), layer).is_empty(), "{version:?}: read in the ordinary way");
            let doc = read_as_stored(&source, ReadMode::Ordinary).expect("the drawing");
            assert_eq!(blocks_of(&write(&doc), layer), stored, "{version:?}: read as stored");
        }
    }

    /// So many letters of a page that the drawing's does not hold.
    fn foreign(version: DxfVersion, letters: u16) -> Vec<u8> {
        let count = usize::from(letters);
        if version >= AC1021 {
            [&[0][..], &letters.to_le_bytes(), &[0x5F_u8, 0x01].repeat(count)].concat()
        } else {
            [&[0, u8::try_from(letters).unwrap(), 0, 33][..], &vec![0xFE_u8; count]].concat()
        }
    }

    /// A line, or an insert with an attribute, with one block of the
    /// application ACAD on the line or the attribute.
    fn on_an_entity(is_part: bool, version: DxfVersion, bytes: &[u8]) -> (Vec<u8>, u64) {
        let used = RawDrawing::read(&write(&CadDocument::with_version(version))).inventory();
        let mut doc = CadDocument::with_version(version);
        let acad = doc.app_ids.get("ACAD").expect("the application").handle.value() as u8;
        let mut held = AppId::new("HELD_DATA");
        held.handle = Handle::new((1..=0xFF).rev().find(|handle| !used.contains_key(handle)).unwrap());
        let (values, pieces) = as_long_as(bytes.len(), 0xA0);
        let given = [&[held.handle.value() as u8][..], &pieces].concat();
        let mut block = ExtendedDataRecord::new("HELD_DATA");
        block.values = values;
        doc.app_ids.add(held).unwrap();
        let record = if is_part {
            let mut host = BlockRecord::new("Tagged");
            host.handle = doc.allocate_handle();
            (host.block_entity_handle, host.block_end_handle) = (doc.allocate_handle(), doc.allocate_handle());
            doc.block_records.add(host).unwrap();
            let mut attribute = AttributeEntity::new("TAG".into(), "value".into());
            attribute.common.handle = doc.allocate_handle();
            attribute.common.extended_data.add_record(block);
            let record = attribute.common.handle;
            let mut insert = Insert::new("Tagged", Vector3::ZERO);
            insert.attributes.push(attribute);
            doc.add_entity(EntityType::Insert(insert)).unwrap();
            record
        } else {
            let mut line = acadrust::Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0);
            line.common.extended_data.add_record(block);
            doc.add_entity(EntityType::Line(line)).unwrap()
        };
        let mut file = write(&doc);
        put(&mut file, record.value(), &given, &[&[acad][..], bytes].concat());
        assert_eq!(blocks_of_entity(&file, record.value()), [(u64::from(acad), bytes.to_vec())], "{version:?}: the source");
        (file, record.value())
    }

    /// The values of an application on a record, or none if a drawing does not
    /// have the record.
    fn values_under(doc: &CadDocument, record: u64, app: &str) -> Option<Vec<XDataValue>> {
        let handle = Handle::new(record);
        let of_entity = doc.entities().find_map(|entity| match entity {
            EntityType::Insert(insert) => insert.attributes.iter().find(|part| part.common.handle == handle).map(|part| &part.common),
            _ => Some(entity.common()).filter(|common| common.handle == handle),
        });
        let is_there = of_entity.is_some() || doc.objects.contains_key(&handle) || doc.layers.iter().any(|layer| layer.handle == handle);
        let data = of_entity.map(|common| &common.extended_data).or_else(|| doc.object_xdata.get(&handle));
        let values = data.into_iter().flat_map(|data| data.records()).filter(|record| record.application_name == app);
        is_there.then(|| values.flat_map(|record| record.values.clone()).collect())
    }

    /// Whether texts have no room when they are written anew: for one before
    /// AC1021 a byte says its length, and a letter that the page of the drawing
    /// does not hold takes seven bytes.
    fn have_no_room(values: &[XDataValue], version: DxfVersion) -> bool {
        let lengths = values.iter().map(|value| match value {
            XDataValue::String(text) if version >= AC1021 => 2 * text.encode_utf16().count(),
            XDataValue::String(text) => text.chars().map(|letter| if letter.is_ascii() { 1_usize } else { 7 }).sum(),
            other => panic!("{other:?}"),
        });
        let lengths: Vec<usize> = lengths.collect();
        let in_front = if version >= AC1021 { 3 } else { 4 };
        (version < AC1021 && lengths.iter().any(|length| *length > 255))
            || lengths.iter().map(|length| length + in_front).sum::<usize>() > 32767
    }

    fn put_dictionary(doc: &mut CadDocument, handle: Handle) {
        let owner = doc.header.named_objects_dict_handle;
        let mut dictionary = Dictionary::new();
        (dictionary.handle, dictionary.owner) = (handle, owner);
        doc.objects.insert(handle, ObjectType::Dictionary(dictionary));
        let Some(ObjectType::Dictionary(root)) = doc.objects.get_mut(&owner) else { panic!("the root") };
        root.entries.push(("HOLDER".into(), handle));
    }

    /// What a save lets through comes back. A block that nobody changed is
    /// never refused where a text is stored as it was read; across AC1021 it is
    /// refused where the format has no room for it, and nowhere else.
    #[test]
    fn a_save_writes_a_block_of_extended_data_or_refuses_it_by_name() {
        type Build = fn(DxfVersion, &[u8]) -> (Vec<u8>, u64);
        // Whether the record goes out whole by its bytes, and so into a file of
        // its own format alone.
        let kinds: [(&str, &str, bool, Build); 7] = [
            ("a line", "ACAD", false, |version, bytes| on_an_entity(false, version, bytes)),
            ("an attribute", "ACAD", false, |version, bytes| on_an_entity(true, version, bytes)),
            ("a dictionary", "ACAD", false, |version, bytes| {
                let (file, record, _) = registered("ACAD", put_dictionary, version, &[(false, bytes.to_vec())]);
                (file, record)
            }),
            ("a layer's transparency", "AcCmTransparency", false, |version, bytes| {
                let (file, record, _) = registered("AcCmTransparency", put_layer, version, &[(false, bytes.to_vec())]);
                (file, record)
            }),
            ("a layer's description", DESCRIPTION, false, |version, bytes| {
                let (file, record, _) = registered(DESCRIPTION, put_layer, version, &[(false, bytes.to_vec())]);
                (file, record)
            }),
            ("an object of an unknown class", "ACAD", true, |version, bytes| {
                let class = ["UNKNOWN_THING", "AcDbUnknownThing"];
                let file = with_record_and_data(CadDocument::with_version(version), class, &[], false, &[bytes.to_vec()], |w| w.write_bit_long(77));
                (file, RAW_HANDLE)
            }),
            ("a record with entries that do not decode", "ACAD", true, |version, bytes| {
                let class = ["XRECORD", "AcDbXrecord"];
                let file = with_record_and_data(CadDocument::with_version(version), class, &[], false, &[bytes.to_vec()], |w| {
                    let entries = [0xFF, 0x7F, 1, 2, 3];
                    w.write_bit_long(entries.len() as i32);
                    for byte in entries { w.write_byte(byte); }
                    w.write_bit_short(1);
                });
                (file, RAW_HANDLE)
            }),
        ];
        let mut found = Vec::new();
        for version in [AC1015, AC1018, AC1032] {
            let plain = text_bytes(version, &"a".repeat(200));
            let mut blocks = vec![
                ("one text", text_bytes(version, "text")),
                ("150 foreign texts", foreign(version, 32).repeat(150)),
                ("a foreign text of 40 letters", foreign(version, 40)),
                ("plain texts", plain.repeat(if version >= AC1021 { 80 } else { 100 })),
            ];
            if version >= AC1021 { blocks.push(("a foreign text of 16,000 letters", foreign(version, 16_000))); }
            for ((kind, app, is_whole, build), (what, bytes)) in kinds.iter().flat_map(|kind| blocks.iter().map(move |block| (*kind, block))) {
                let (source, record) = build(version, bytes);
                let stored = values_under(&read_ordinary(&source), record, app).expect("the record");
                assert!(!stored.is_empty(), "{kind} in {version:?} with {what}: the source");
                for target in [AC1015, AC1018, AC1021, AC1032] {
                    let is_alike = (version >= AC1021) == (target >= AC1021);
                    let has_no_room = !is_alike && have_no_room(&stored, target);
                    for mode in ["as stored", "in the ordinary way"] {
                        let case = format!("{kind} in {version:?} with {what}, read {mode}, as {target:?}");
                        let read = if mode == "as stored" { read_as_stored(&source, ReadMode::Ordinary) } else { Ok(read_ordinary(&source)) };
                        let written = read.and_then(|mut doc| {
                            doc.version = target;
                            DwgWriter::write_to_vec(&doc)
                        });
                        match written {
                            Ok(file) => match values_under(&read_ordinary(&file), record, app) {
                                None if is_whole && target != version => {}
                                Some(values) if values == stored && !has_no_room => {}
                                values => found.push(format!("{case}: written with {} values for {}", values.map_or(0, |values| values.len()), stored.len())),
                            },
                            Err(error) => {
                                let error = error.to_string();
                                let is_named = says(&error, &[&hex(record)]) && error.contains("XDATA of");
                                if !(has_no_room && is_named || is_whole && target != version && !is_named) { found.push(format!("{case}: {error}")); }
                            }
                        }
                    }
                }
            }
        }
        assert_as_read(found);
    }

    fn put_text_style(doc: &mut CadDocument, handle: Handle) {
        let mut style = TextStyle::new("Holder");
        style.handle = handle;
        doc.text_styles.add(style).unwrap();
    }

    /// A caller's font takes the place of the one in the first of a style's
    /// blocks, which is then written anew, and no block like it hides that.
    #[test]
    fn a_block_with_a_callers_font_is_measured_as_it_is_written() {
        let font = |first: Vec<u8>, texts: usize| [first, foreign(AC1015, 32).repeat(texts), vec![71, 34, 0, 0, 0]].concat();
        let short = || text_bytes(AC1015, "Arial");
        let (twin, small) = (font(short(), 149), text_bytes(AC1015, "small"));
        let with_long_text = [short(), foreign(AC1015, 40), vec![71, 34, 0, 0, 0]].concat();
        // The blocks, the caller's font, and whether the first has room with it.
        let cases = [
            ("two equal blocks", vec![twin.clone(), twin], "Other", false),
            ("a block that has room without its long font", vec![font(foreign(AC1015, 32), 143), small.clone()], "A", true),
            ("a long text beside the font", vec![with_long_text, small], "Other", false),
        ];
        for (what, blocks, name, has_room) in cases {
            let blocks: Vec<_> = blocks.into_iter().map(|bytes| (false, bytes)).collect();
            let (source, record, _) = registered("ACAD", put_text_style, AC1015, &blocks);
            for (way, read) in ALL_WAYS {
                let mut doc = read(&source);
                doc.text_styles.iter_mut().find(|style| style.handle.value() == record).expect("the style").true_type_font = name.into();
                match DwgWriter::write_to_vec(&doc) {
                    Ok(file) => {
                        assert!(has_room, "{what}, read {way}: not refused");
                        let written = blocks_of(&file, record);
                        assert_eq!((written.len(), written[0].1.len()), (2, 32614), "{what}, read {way}");
                        assert_eq!(written[1].1, blocks[1].1, "{what}, read {way}");
                    }
                    Err(error) => {
                        let error = error.to_string();
                        assert!(!has_room && says(&error, &[&hex(record)]) && error.contains("XDATA of ACAD"), "{what}, read {way}: {error}");
                    }
                }
            }
        }
    }

    /// The version mark goes into the block that has it, and the one before it
    /// is copied.
    #[test]
    fn a_block_before_that_with_the_version_mark_is_not_measured_with_it() {
        let large = texts_without_room_together();
        let source = with_body_and_data(new_light(), AC1018, LIGHT, &[large.clone(), mark_bytes(AC1018, 25)]);
        for (way, read) in ALL_WAYS {
            let mut doc = read(&source);
            doc.version = AC1015;
            let written = DwgWriter::write_to_vec(&doc).map(|file| blocks_of_entity(&file, RAW_HANDLE)[0].1 == large);
            assert_eq!(written.map_err(|error| error.to_string()), Ok(true), "read {way}");
        }
    }

    /// The records are written before the output is opened, so one that is
    /// refused leaves a file at the path as it was, and nothing in a stream.
    #[test]
    fn a_save_refused_for_a_block_without_room_writes_nothing() {
        let (source, record) = on_an_entity(false, AC1018, &text_bytes(AC1018, &"a".repeat(200)).repeat(100));
        let mut doc = read_ordinary(&source);
        doc.version = AC1032;
        let path = std::env::temp_dir().join(format!("acadrust-refused-{}.dwg", std::process::id()));
        std::fs::write(&path, b"the file before").unwrap();
        let to_path = DwgWriter::write_to_file(&path, &doc);
        let left = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let mut stream = Cursor::new(Vec::new());
        let to_stream = DwgWriter::write_to_writer(&mut stream, &doc);
        for error in [to_path, to_stream, DwgWriter::write_to_vec(&doc).map(drop)] {
            let error = error.expect_err("a block of 40,300 bytes").to_string();
            assert!(says(&error, &[&hex(record), "XDATA of ACAD"]), "{error}");
        }
        assert_eq!(left, b"the file before");
        assert!(stream.into_inner().is_empty());
        let handle = Handle::new(record);
        assert!(DwgWriter::encode_records(&doc, [handle]).unwrap().is_empty(), "the record by itself");
        doc.version = AC1018;
        assert!(DwgWriter::encode_records(&doc, [handle]).unwrap().contains_key(&handle), "the record by itself in its format");
    }

    /// The records REPEAT and ENDREP are of AC1009 alone. A drawing with them
    /// is saved in its format like any other, although the two definitions at
    /// one place could not be told apart where the records have no handles.
    #[test]
    fn an_ac1009_drawing_with_a_repeated_part_is_written_back() {
        use acadrust::entities::{ExtendedEntity, ExtendedEntityData, LegacyEntityData};
        let mut doc = read_ordinary(STATED);
        let definition = doc.entities().find(|entity| matches!(entity, EntityType::AttributeDefinition(_))).expect("a definition").clone();
        let end = LegacyEntityData::EndRepeat { columns: 2, rows: 3, column_spacing: 4.5, row_spacing: 5.5 };
        let [begin, end] = [LegacyEntityData::Repeat, end]
            .map(|data| EntityType::Extended(Box::new(ExtendedEntity { common: EntityCommon::default(), data: ExtendedEntityData::Legacy(data) })));
        let mut copy = definition;
        copy.common_mut().handle = Handle::NULL;
        for entity in [copy, begin, end] { doc.add_entity(entity).unwrap(); }
        let source = write(&doc);
        let repeated = |file: &[u8]| -> Vec<LegacyEntityData> {
            let doc = read_ordinary(file);
            let data = doc.entities().filter_map(|entity| match entity {
                EntityType::Extended(extended) => Some(&extended.data),
                _ => None,
            });
            data.filter_map(|data| match data {
                ExtendedEntityData::Legacy(data) => Some(data.clone()),
                _ => None,
            }).collect()
        };
        let definitions = |file: &[u8]| read_ordinary(file).entities().filter(|entity| matches!(entity, EntityType::AttributeDefinition(_))).count();
        assert_eq!((repeated(&source).len(), definitions(&source)), (2, 2), "the source");
        let written = rewrite_ordinary(&source);
        assert_eq!(repeated(&written), repeated(&source));
        assert_eq!(stated(&written), stated(&source));
        assert_eq!(definitions(&written), 2);
    }
}
