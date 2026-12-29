//! Before AC1021 a text in an extension record, and one in extended data,
//! states the code page of its own bytes, which need not be the one that the
//! head of the drawing states. A record that nobody changed goes back by its
//! stored bytes: with the page it states, also where the library has no table
//! for it, and with its letters, also where the head's page lacks them.
//!
//! So do the name of a text style's font, a block's units and the mark of an
//! underlay that is not loaded, each in the only block of its record. The
//! library keeps these three in fields of its own, and a caller's change of
//! the field wins over the stored block.
//!
//! The library itself states the head's page for every text it writes. The
//! sources here are therefore made by hand: the items of an extension record
//! are given to the writer as bytes, and a block of extended data is put into
//! the written file in the place of another one of the same length.

#[path = "support/dwg_records.rs"]
mod dwg_records;

use acadrust::entities::UnderlayDefinition;
use acadrust::io::dwg::crc::{crc16, CRC16_SEED};
use acadrust::io::dwg::dwg_stream_readers::merged_reader::DwgMergedReader;
use acadrust::io::dwg::dwg_stream_readers::object_reader::objects::{read_xrecord, XRecordData};
use acadrust::io::dwg::dwg_stream_readers::object_reader::{DwgObjectReader, NonEntityCommonData};
use acadrust::objects::{
    Dictionary, Material, ObjectType, ProxyObjectReference, ProxyReferenceKind, XRecord, XRecordEntry, XRecordValue,
};
use acadrust::tables::{BlockRecord, TextStyle};
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::DxfVersion::{self, AC1012, AC1014, AC1015, AC1018, AC1032};
use acadrust::{CadDocument, DwgReader, DwgWriter, Handle};
use dwg_records::{assert_none, bits, read, section, with_sections, write, Reading, Records, READINGS};
use std::io::Cursor;

/// The formats whose texts state a page.
const BEFORE_AC1021: [DxfVersion; 4] = [AC1012, AC1014, AC1015, AC1018];

const OBJECTS: &str = "AcDb:AcDbObjects";

/// The page of a drawing's head, by its name and by its number.
type Head = (&'static str, u8);

const WESTERN: Head = ("ANSI_1252", 30);
const CYRILLIC: Head = ("ANSI_1251", 29);

/// The number of the page 1250, which the texts of the sources state unless a
/// case says otherwise.
const CENTRAL: u8 = 28;

/// Two letters in the page 1250. The first is U+0151, which 1252 lacks.
const FOREIGN: &[u8] = b"\xF5r";
/// The same letters as the library writes them in the page 1252.
const ESCAPED: &[u8] = b"\\U+0151r";
/// The same letters.
const FOREIGN_TEXT: &str = "\u{151}r";

/// A text under a head of another page.
struct Case {
    what: &'static str,
    head: Head,
    page: u8,
    bytes: &'static [u8],
}

const fn case(what: &'static str, head: Head, page: u8, bytes: &'static [u8]) -> Case {
    Case { what, head, page, bytes }
}

const AT_ANOTHER_BYTE: [Case; 2] = [
    case("DOS 850 under 1252", WESTERN, 12, b"caf\x82"),
    case("DOS 866 under 1251", CYRILLIC, 27, b"\x86\xA0\xE0"),
];

const AT_THE_SAME_BYTE: [Case; 1] = [case("1250 under 1252", WESTERN, CENTRAL, b"caf\xE9")];

const LACKED: [Case; 4] = [
    case("1250 under 1252", WESTERN, CENTRAL, FOREIGN),
    case("1251 under 1252", WESTERN, 29, b"\xC6\xF3\xEA"),
    case("936 under 1252", WESTERN, 39, b"\xCB\xCE\xCC\xE5"),
    case("1250 under 1251", CYRILLIC, CENTRAL, FOREIGN),
];

const WITHOUT_A_TABLE: [Case; 10] = [
    case("0 under 1252", WESTERN, 0, b"caf\xE9"),
    case("1 under 1252", WESTERN, 1, b"caf\xE9"),
    case("43 under 1252", WESTERN, 43, b"caf\xC3\xA9"),
    case("45 under 1252", WESTERN, 45, b"caf\xE9"),
    case("255 under 1252", WESTERN, 255, b"caf\xE9"),
    case("0 under 1251", CYRILLIC, 0, b"caf\xE9"),
    case("1 under 1251", CYRILLIC, 1, b"caf\xE9"),
    case("43 under 1251", CYRILLIC, 43, b"caf\xC3\xA9"),
    case("45 under 1251", CYRILLIC, 45, b"caf\xE9"),
    case("255 under 1251", CYRILLIC, 255, b"caf\xE9"),
];

/// The first byte of a pair without its second, and a byte that begins none.
const NOT_VALID: [Case; 4] = [
    case("932 under 1252", WESTERN, 22, b"ab\x81"),
    case("936 under 1252", WESTERN, 39, b"ab\xFF"),
    case("932 under 1251", CYRILLIC, 22, b"ab\x81"),
    case("936 under 1251", CYRILLIC, 39, b"ab\xFF"),
];

const PLAIN: [Case; 2] = [
    case("1250 under 1252", WESTERN, CENTRAL, b"plain"),
    case("1252 under 1251", CYRILLIC, 30, b"plain"),
];

fn drawing(version: DxfVersion, head: Head) -> CadDocument {
    let mut doc = CadDocument::with_version(version);
    doc.header.code_page = head.0.into();
    doc
}

/// A record's common data, and the reader behind it.
fn object(file: &[u8], handle: Handle) -> (NonEntityCommonData, DwgMergedReader) {
    let records = Records::of(file);
    let place = *records.index.get(&handle.value()).unwrap_or_else(|| panic!("{handle:?} is not in the index"));
    let decoder = DwgObjectReader::new(section(file, OBJECTS), records.version, Default::default()).expect("records");
    let (kind, mut reader) = decoder.read_record_at(place).unwrap_or_else(|error| panic!("{handle:?}: {error}"));
    let common = decoder.read_common_non_entity_data(&mut reader, kind);
    (common, reader)
}

fn extension_record(file: &[u8], handle: Handle) -> XRecordData {
    read_xrecord(&mut object(file, handle).1)
}

fn items(file: &[u8], handle: Handle) -> Vec<u8> {
    extension_record(file, handle).raw_data
}

/// The blocks of extended data of a record that is no entity.
fn blocks(file: &[u8], handle: Handle) -> Vec<(u64, Vec<u8>)> {
    object(file, handle).0.common.eed_raw
}

/// Read, change and save a drawing.
fn saved(source: &[u8], reading: Reading, change: impl Fn(&mut CadDocument)) -> Result<Vec<u8>, String> {
    let mut doc = read(source, reading);
    change(&mut doc);
    DwgWriter::write_to_vec(&doc).map_err(|error| error.to_string())
}

fn untouched(_: &mut CadDocument) {}

/// A source has a record that is whole, and both readings give its head's page.
fn assert_sound(file: &[u8], handle: Handle, head: Head) {
    assert!(Records::of(file).checksum_is_right(handle.value()), "the source: the checksum");
    for reading in READINGS {
        assert_eq!(read(file, reading).header.code_page, head.0, "the source, {reading:?}: the head's page");
    }
}

fn add_object(doc: &mut CadDocument, handle: Handle, object: ObjectType) {
    doc.objects.insert(handle, object);
    let root = doc.header.named_objects_dict_handle;
    let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&root) else { panic!("the root dictionary") };
    entries.add_entry(format!("HOLDER_{handle:X}"), handle);
}

// Extension records.

fn text_item(code: u16, page: u8, text: &[u8]) -> Vec<u8> {
    let length = u16::try_from(text.len()).unwrap();
    [&code.to_le_bytes()[..], &length.to_le_bytes(), &[page], text].concat()
}

fn wide_item(code: u16, text: &str) -> Vec<u8> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let length = u16::try_from(units.len()).unwrap();
    let units = units.into_iter().flat_map(u16::to_le_bytes);
    code.to_le_bytes().into_iter().chain(length.to_le_bytes()).chain(units).collect()
}

fn number_item(number: i16) -> Vec<u8> {
    [70_u16.to_le_bytes(), number.to_le_bytes()].concat()
}

/// A drawing with an extension record of these items. The writer takes the
/// bytes of a record that is not wholly decoded as they are.
fn with_items(version: DxfVersion, head: Head, items_given: &[u8], references: &[ProxyObjectReference]) -> (Vec<u8>, Handle) {
    let mut doc = drawing(version, head);
    let mut record = XRecord::new();
    record.handle = doc.allocate_handle();
    record.owner = doc.header.named_objects_dict_handle;
    record.raw_data = items_given.to_vec();
    record.entries_complete = false;
    record.object_references = references.to_vec();
    record.preserve_object_reference_stream = true;
    let handle = record.handle;
    add_object(&mut doc, handle, ObjectType::XRecord(record));
    let file = write(&doc);
    assert_eq!(items(&file, handle), items_given, "{version:?}: the source");
    assert_sound(&file, handle, head);
    (file, handle)
}

fn record_of(doc: &mut CadDocument, handle: Handle) -> &mut XRecord {
    let Some(ObjectType::XRecord(record)) = doc.objects.get_mut(&handle) else { panic!("the extension record") };
    record
}

/// Nobody changed the drawing: the items come back by their bytes.
fn check_items(wrong: &mut Vec<String>, version: DxfVersion, head: Head, what: &str, given: &[u8]) {
    let (source, handle) = with_items(version, head, given, &[]);
    assert!(extension_record(&source, handle).entries_complete, "{version:?}, {what}: the source is read whole");
    for reading in READINGS {
        let written = saved(&source, reading, untouched).map(|file| items(&file, handle));
        if written.as_deref() != Ok(given) {
            wrong.push(format!("{version:?}, {reading:?}, {what}: {written:02X?}, not {given:02X?}"));
        }
    }
}

fn check_items_of(cases: &[Case]) {
    let mut wrong = Vec::new();
    for version in BEFORE_AC1021 {
        for case in cases {
            let given = [text_item(102, case.page, case.bytes), number_item(5), text_item(1, case.page, b"behind")].concat();
            check_items(&mut wrong, version, case.head, case.what, &given);
        }
    }
    assert_none(&wrong);
}

#[test]
fn an_extension_records_letter_that_the_heads_page_has_at_another_byte_stays() {
    check_items_of(&AT_ANOTHER_BYTE);
}

#[test]
fn an_extension_records_letter_that_the_heads_page_has_at_the_same_byte_keeps_its_page() {
    check_items_of(&AT_THE_SAME_BYTE);
}

#[test]
fn an_extension_records_letter_that_the_heads_page_lacks_stays() {
    check_items_of(&LACKED);
}

#[test]
fn an_extension_records_text_of_a_page_without_a_table_stays() {
    check_items_of(&WITHOUT_A_TABLE);
}

#[test]
fn an_extension_records_bytes_that_are_not_valid_in_their_page_stay() {
    for case in &NOT_VALID {
        let given = text_item(102, case.page, case.bytes);
        let (source, handle) = with_items(AC1015, case.head, &given, &[]);
        let entries = extension_record(&source, handle).entries;
        let text = entries[0].value.as_string().expect("the text");
        assert!(text.contains('\u{FFFD}'), "{}: the source is read as {text:?}", case.what);
    }
    check_items_of(&NOT_VALID);
}

/// Three texts of 9, 17 and 18 letters, each before a number, with the number
/// 28 under a head of 30, as drawings of AC1015 have them.
#[test]
fn an_extension_records_plain_texts_keep_their_page() {
    let given = [
        text_item(102, CENTRAL, b"{SETTINGS"), number_item(1),
        text_item(102, CENTRAL, b"{SETTINGS_OF_VIEW"), number_item(0),
        text_item(102, CENTRAL, b"{SETTINGS_OF_SHEET"), number_item(2),
    ]
    .concat();
    let mut wrong = Vec::new();
    for version in BEFORE_AC1021 {
        check_items(&mut wrong, version, WESTERN, "28 under 30", &given);
    }
    assert_none(&wrong);
    check_items_of(&PLAIN);
}

/// Items whose value does not say their bytes: a real that is no number, which
/// equals nothing, a flag of 2, and a handle that the record's references give
/// in the place of the stored one. A text of another page stands beside each.
#[test]
fn an_extension_record_with_an_item_that_reads_otherwise_than_its_bytes_stays() {
    let text = text_item(102, CENTRAL, FOREIGN);
    let no_number = [&40_u16.to_le_bytes()[..], &0x7FF8_0000_0000_0001_u64.to_le_bytes()].concat();
    let flag = [&290_u16.to_le_bytes()[..], &[2]].concat();
    let no_handle = [&330_u16.to_le_bytes()[..], &[0; 8]].concat();
    let mut wrong = Vec::new();
    for version in BEFORE_AC1021 {
        for (what, item) in [("a real that is no number", no_number.clone()), ("a flag of 2", flag.clone())] {
            check_items(&mut wrong, version, WESTERN, what, &[text.clone(), item].concat());
        }
        let root = drawing(version, WESTERN).header.named_objects_dict_handle;
        let given = [text.clone(), no_handle.clone()].concat();
        let reference = ProxyObjectReference { handle: root, kind: ProxyReferenceKind::SoftPointer };
        let (source, handle) = with_items(version, WESTERN, &given, &[reference]);
        let held = extension_record(&source, handle);
        assert_eq!(held.entries[1].value, XRecordValue::Handle(root), "{version:?}: the source");
        for reading in READINGS {
            let written = saved(&source, reading, untouched).map(|file| {
                let held = extension_record(&file, handle);
                (held.raw_data, held.object_references)
            });
            if written != Ok((given.clone(), held.object_references.clone())) {
                wrong.push(format!("{version:?}, {reading:?}, a handle: {written:02X?}, not {given:02X?}"));
            }
        }
    }
    assert_none(&wrong);
}

/// A text, a number and a second text, both texts of one page.
fn three_items(first: &[u8], number: i16, page: u8) -> Vec<u8> {
    [text_item(102, page, first), number_item(number), text_item(1, page, b"behind")].concat()
}

fn with_a_foreign_text(version: DxfVersion) -> (Vec<u8>, Handle) {
    with_items(version, WESTERN, &three_items(FOREIGN, 5, CENTRAL), &[])
}

/// A mend that holds only a part of the items against the stored bytes, or
/// only their number, would write the stored ones.
#[test]
fn control_an_extension_records_changed_items_are_in_the_file() {
    type Change = fn(&mut XRecord);
    let cases: [(&str, Change, Vec<u8>); 5] = [
        ("a text changed", |record| record.entries[0] = XRecordEntry::string(102, "changed"), three_items(b"changed", 5, 30)),
        ("the last text changed", |record| record.entries[2] = XRecordEntry::string(1, "last"),
            [text_item(102, 30, ESCAPED), number_item(5), text_item(1, 30, b"last")].concat()),
        ("an item taken out", |record| { record.entries.remove(0); }, [number_item(5), text_item(1, 30, b"behind")].concat()),
        ("an item added", |record| record.add_int16(70, 6), [three_items(ESCAPED, 5, 30), number_item(6)].concat()),
        ("two items in another order", |record| record.entries.swap(0, 1),
            [number_item(5), text_item(102, 30, ESCAPED), text_item(1, 30, b"behind")].concat()),
    ];
    let mut wrong = Vec::new();
    for version in BEFORE_AC1021 {
        let (source, handle) = with_a_foreign_text(version);
        for reading in READINGS {
            for (what, change, expected) in &cases {
                let written = saved(&source, reading, |doc| change(record_of(doc, handle))).map(|file| items(&file, handle));
                if written.as_ref() != Ok(expected) {
                    wrong.push(format!("{version:?}, {reading:?}, {what}: {written:02X?}, not {expected:02X?}"));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The limit: no page is kept for a single item. With its number changed the
/// record is written anew, and the two texts beside it state the head's page.
#[test]
fn limit_an_extension_record_with_one_changed_item_states_the_heads_page_for_all_its_texts() {
    let expected = three_items(ESCAPED, 6, 30);
    for version in BEFORE_AC1021 {
        let (source, handle) = with_a_foreign_text(version);
        for reading in READINGS {
            let written = saved(&source, reading, |doc| record_of(doc, handle).entries[1] = XRecordEntry::int16(70, 6));
            assert_eq!(items(&written.expect("saved"), handle), expected, "{version:?}, {reading:?}");
        }
    }
}

/// From AC1021 on the texts are Unicode and state no page, so the bytes of one
/// side are none of the other's.
#[test]
fn control_an_extension_record_in_another_format_is_written_from_its_items() {
    let wide = [wide_item(102, FOREIGN_TEXT), number_item(5), wide_item(1, "behind")].concat();
    let mut wrong = Vec::new();
    for from in [AC1012, AC1014, AC1015, AC1018, AC1032] {
        let given = if from == AC1032 { wide.clone() } else { three_items(FOREIGN, 5, CENTRAL) };
        let (source, handle) = with_items(from, WESTERN, &given, &[]);
        for to in [AC1015, AC1018, AC1032].into_iter().filter(|to| *to != from) {
            let expected = if to == AC1032 { wide.clone() } else { three_items(ESCAPED, 5, 30) };
            for reading in READINGS {
                let written = saved(&source, reading, |doc| doc.version = to).map(|file| items(&file, handle));
                if written.as_ref() != Ok(&expected) {
                    wrong.push(format!("{from:?} to {to:?}, {reading:?}: {written:02X?}, not {expected:02X?}"));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// A new record has no stored bytes. One taken over from a drawing of a later
/// format has some, which are not of this format.
#[test]
fn control_a_record_that_the_drawing_did_not_hold_states_the_heads_page() {
    let expected = [text_item(102, 30, ESCAPED), number_item(5)].concat();
    let wide = [wide_item(102, FOREIGN_TEXT), number_item(5)].concat();
    let (later, taken) = with_items(AC1032, WESTERN, &wide, &[]);
    let taken = record_of(&mut read(&later, Reading::Ordinary), taken).clone();
    let mut made = XRecord::new();
    made.add_string(102, FOREIGN_TEXT);
    made.add_int16(70, 5);
    for version in BEFORE_AC1021 {
        let (source, _) = with_a_foreign_text(version);
        for reading in READINGS {
            for (what, record) in [("made", &made), ("taken over", &taken)] {
                let mut doc = read(&source, reading);
                let mut record = record.clone();
                record.handle = doc.allocate_handle();
                record.owner = doc.header.named_objects_dict_handle;
                let handle = record.handle;
                add_object(&mut doc, handle, ObjectType::XRecord(record));
                assert_eq!(items(&write(&doc), handle), expected, "{version:?}, {reading:?}, {what}");
            }
        }
    }
}

/// A record with an item of a kind that the library does not know goes back by
/// its bytes already, whatever page its texts state.
#[test]
fn control_an_extension_record_that_is_not_read_whole_stays() {
    let given = [text_item(102, CENTRAL, FOREIGN), vec![0xF4, 0x01, 7, 7, 7]].concat();
    for version in BEFORE_AC1021 {
        let (source, handle) = with_items(version, WESTERN, &given, &[]);
        assert!(!extension_record(&source, handle).entries_complete, "{version:?}: the source");
        for reading in READINGS {
            let written = saved(&source, reading, untouched).expect("saved");
            assert_eq!(items(&written, handle), given, "{version:?}, {reading:?}");
        }
    }
}

/// Some values of a material are in an extension record of its own, and a
/// caller changes them on the material: the record's items stay what they were
/// read as, and its stored bytes are out of date all the same.
#[test]
fn control_a_materials_changed_value_is_in_its_extension_record() {
    let scale = |percent: f64| [&460_u16.to_le_bytes()[..], &percent.to_le_bytes()].concat();
    let mut doc = drawing(AC1018, WESTERN);
    let [material_handle, dictionary_handle, handle] = [(); 3].map(|()| doc.allocate_handle());
    let mut material = Material::new();
    material.handle = material_handle;
    material.owner = doc.header.named_objects_dict_handle;
    material.name = "Held".into();
    material.xdictionary_handle = Some(dictionary_handle);
    let mut dictionary = Dictionary::new();
    (dictionary.handle, dictionary.owner) = (dictionary_handle, material_handle);
    dictionary.add_entry("ADVMATERIAL", handle);
    let mut record = XRecord::new();
    (record.handle, record.owner) = (handle, dictionary_handle);
    record.raw_data = [text_item(102, CENTRAL, b"plain"), scale(100.0)].concat();
    record.entries_complete = false;
    doc.objects.insert(dictionary_handle, ObjectType::Dictionary(dictionary));
    doc.objects.insert(handle, ObjectType::XRecord(record));
    add_object(&mut doc, material_handle, ObjectType::Material(Box::new(material)));
    let source = write(&doc);
    assert_eq!(items(&source, handle), [text_item(102, CENTRAL, b"plain"), scale(100.0)].concat(), "the source");
    assert_sound(&source, handle, WESTERN);
    for reading in READINGS {
        let written = saved(&source, reading, |doc| {
            let Some(ObjectType::Material(material)) = doc.objects.get_mut(&material_handle) else { panic!("the material") };
            assert_eq!(material.color_bleed_scale, 1.0, "{reading:?}: the value read");
            material.color_bleed_scale = 0.5;
        });
        let entries = extension_record(&written.expect("saved"), handle).entries;
        assert_eq!(entries[..2], [XRecordEntry::string(102, "plain"), XRecordEntry::double(460, 50.0)], "{reading:?}");
    }
}

// The three values that are read out of a record's only block.

fn text(page: u8, bytes: &[u8]) -> Vec<u8> {
    [&[0, u8::try_from(bytes.len()).unwrap(), 0, page][..], bytes].concat()
}

const FONT_FLAGS: [u8; 5] = [71, 34, 0, 0, 0];

fn font(page: u8, name: &[u8]) -> Vec<u8> {
    [&text(page, name)[..], &FONT_FLAGS].concat()
}

fn units(page: u8, number: u8) -> Vec<u8> {
    [&text(page, b"DesignCenter Data")[..], &[2, 0, 70, 1, 0, 70, number, 0, 2, 1]].concat()
}

fn mark(page: u8) -> Vec<u8> {
    text(page, b"NOLOAD")
}

/// 40 letters of the page 1250 that 1252 lacks: 280 bytes as escapes, where a
/// text of extended data has room for 255.
fn long_text() -> Vec<u8> {
    text(CENTRAL, &[0xF5; 40])
}

type Put = fn(&mut CadDocument, Handle);

fn put_style(doc: &mut CadDocument, handle: Handle) {
    let mut style = TextStyle::new("Holder");
    style.handle = handle;
    doc.text_styles.add(style).unwrap();
}

fn put_block(doc: &mut CadDocument, handle: Handle) {
    let mut block = BlockRecord::new("Holder");
    block.handle = handle;
    (block.block_entity_handle, block.block_end_handle) = (doc.allocate_handle(), doc.allocate_handle());
    doc.block_records.add(block).unwrap();
}

fn put_definition(doc: &mut CadDocument, handle: Handle) {
    let mut definition = UnderlayDefinition::pdf("own.pdf", "1");
    (definition.handle, definition.owner_handle) = (handle, doc.header.named_objects_dict_handle);
    add_object(doc, handle, ObjectType::UnderlayDefinition(definition));
}

fn style_of(doc: &mut CadDocument, handle: Handle) -> &mut TextStyle {
    doc.text_styles.iter_mut().find(|style| style.handle == handle).expect("the style")
}

fn block_of(doc: &mut CadDocument, handle: Handle) -> &mut BlockRecord {
    doc.block_records.iter_mut().find(|block| block.handle == handle).expect("the block")
}

fn definition_of(doc: &mut CadDocument, handle: Handle) -> &mut UnderlayDefinition {
    let Some(ObjectType::UnderlayDefinition(definition)) = doc.objects.get_mut(&handle) else { panic!("the definition") };
    definition
}

fn acad(doc: &CadDocument) -> u64 {
    doc.app_ids.get("ACAD").expect("the application").handle.value()
}

/// Values of extended data that take `length` bytes, and these bytes.
fn filler(length: usize) -> (Vec<XDataValue>, Vec<u8>) {
    let pieces = if length > 257 { vec![200, length - 200] } else { vec![length] };
    let mut bytes = Vec::with_capacity(length);
    let values = pieces.into_iter().map(|piece| {
        let data = vec![0xA0; piece - 2];
        bytes.extend([4, u8::try_from(data.len()).unwrap()]);
        bytes.extend_from_slice(&data);
        XDataValue::BinaryData(data)
    });
    (values.collect(), bytes)
}

/// Put other bytes, as many, in the one place of a record that holds `from`,
/// at whatever bit it begins, and close the record with its checksum.
fn replace(file: &[u8], handle: Handle, from: &[u8], to: &[u8]) -> Vec<u8> {
    assert_eq!(from.len(), to.len());
    let records = Records::of(file);
    let mut record = records.bytes(handle.value()).to_vec();
    let is_held = |at: &usize| from.iter().enumerate().all(|(n, byte)| bits(&record, at + 8 * n, 8) == u64::from(*byte));
    let places: Vec<usize> = (0..=8 * (record.len() - from.len())).filter(is_held).collect();
    let [place] = places[..] else { panic!("{handle:?} holds the filler at {places:?}") };
    for (bit, at) in (place..place + 8 * to.len()).enumerate() {
        let mask = 0x80 >> (at % 8);
        if bits(to, bit, 1) == 1 { record[at / 8] |= mask } else { record[at / 8] &= !mask }
    }
    let end = record.len() - 2;
    let sum = crc16(CRC16_SEED, &record[..end]);
    record[end..].copy_from_slice(&sum.to_le_bytes());
    let start = records.index[&handle.value()];
    if records.version >= AC1018 {
        let mut objects = section(file, OBJECTS);
        objects[start..start + record.len()].copy_from_slice(&record);
        return with_sections(file, &[(OBJECTS, objects)]);
    }
    // These formats hold their parts plainly.
    let info = DwgReader::from_stream(Cursor::new(file)).read_file_header().expect("file header");
    let start = usize::try_from(info.objects_base_offset).unwrap() + start;
    let mut file = file.to_vec();
    file[start..start + record.len()].copy_from_slice(&record);
    file
}

/// A drawing with a record whose only block is `block`, of the application
/// ACAD, which the drawing has registered once.
fn with_block(version: DxfVersion, head: Head, put: Put, block: &[u8]) -> (Vec<u8>, Handle) {
    let mut doc = drawing(version, head);
    let handle = doc.allocate_handle();
    put(&mut doc, handle);
    let (values, bytes) = filler(block.len());
    let mut data = ExtendedDataRecord::new("ACAD");
    data.values = values;
    doc.object_xdata.entry(handle).or_default().add_record(data);
    let file = write(&doc);
    assert_eq!(blocks(&file, handle), [(acad(&doc), bytes.clone())], "{version:?}: the block to be replaced");
    let file = replace(&file, handle, &bytes, block);
    assert_eq!(blocks(&file, handle), [(acad(&doc), block.to_vec())], "{version:?}: the source");
    assert_sound(&file, handle, head);
    (file, handle)
}

/// What a save leaves of a record's blocks, if it is not refused, and what was
/// expected: `wrong` gets a line where they differ.
fn hold(
    wrong: &mut Vec<String>, what: &str, source: &[u8], handle: Handle, change: impl Fn(&mut CadDocument),
    expected: &[Vec<u8>],
) {
    for reading in READINGS {
        let own = acad(&read(source, reading));
        let expected: Vec<_> = expected.iter().map(|block| (own, block.clone())).collect();
        let written = saved(source, reading, &change).map(|file| blocks(&file, handle));
        if written.as_ref() != Ok(&expected) {
            wrong.push(format!("{reading:?}, {what}: {written:02X?}, not {expected:02X?}"));
        }
    }
}

/// Nobody changed the drawing: the block comes back by its bytes. `is_read`
/// says that the source has the value in the library's own field.
fn check_block(
    wrong: &mut Vec<String>, version: DxfVersion, head: Head, what: &str, put: Put, block: &[u8],
    is_read: impl Fn(&mut CadDocument, Handle) -> bool,
) {
    let (source, handle) = with_block(version, head, put, block);
    for reading in READINGS {
        assert!(is_read(&mut read(&source, reading), handle), "{version:?}, {reading:?}, {what}: the source is not read");
    }
    hold(wrong, &format!("{version:?}, {what}"), &source, handle, untouched, &[block.to_vec()]);
}

fn check_fonts(cases: &[Case]) {
    let mut wrong = Vec::new();
    for version in BEFORE_AC1021 {
        for case in cases {
            check_block(&mut wrong, version, case.head, case.what, put_style, &font(case.page, case.bytes), |doc, handle| {
                !style_of(doc, handle).true_type_font.is_empty()
            });
        }
    }
    assert_none(&wrong);
}

#[test]
fn a_fonts_letter_that_the_heads_page_has_at_another_byte_stays() {
    check_fonts(&AT_ANOTHER_BYTE);
}

#[test]
fn a_fonts_letter_that_the_heads_page_lacks_stays() {
    check_fonts(&LACKED);
}

#[test]
fn a_fonts_name_of_a_page_without_a_table_stays() {
    check_fonts(&WITHOUT_A_TABLE);
}

#[test]
fn a_fonts_bytes_that_are_not_valid_in_their_page_stay() {
    check_fonts(&NOT_VALID);
}

#[test]
fn a_fonts_plain_name_keeps_its_page() {
    check_fonts(&PLAIN);
    check_fonts(&AT_THE_SAME_BYTE);
}

/// 40 letters take 280 bytes as escapes, and 255 are as many as there can be.
#[test]
fn a_fonts_name_that_has_no_room_as_escapes_stays() {
    let mut wrong = Vec::new();
    for version in BEFORE_AC1021 {
        for letters in [40, 255] {
            let block = font(CENTRAL, &vec![0xF5; letters]);
            check_block(&mut wrong, version, WESTERN, &format!("{letters} letters"), put_style, &block, |doc, handle| {
                style_of(doc, handle).true_type_font.chars().count() == letters
            });
        }
    }
    assert_none(&wrong);
}

/// Blocks that the library would not make itself: a name with a space around
/// it, one without letters, and a name without the flags behind it.
#[test]
fn a_fonts_block_of_another_form_stays() {
    let cases = [
        ("a space before the name", font(CENTRAL, b" Arial"), " Arial"),
        ("no letters", font(CENTRAL, b""), ""),
        ("no flags", text(CENTRAL, b"Arial"), "Arial"),
    ];
    let mut wrong = Vec::new();
    for version in BEFORE_AC1021 {
        for (what, block, name) in &cases {
            check_block(&mut wrong, version, WESTERN, what, put_style, block, |doc, handle| {
                style_of(doc, handle).true_type_font == *name
            });
        }
    }
    assert_none(&wrong);
}

/// The label of the units is a plain word, so that only its number can be
/// another one.
#[test]
fn a_blocks_units_keep_their_page() {
    let mut wrong = Vec::new();
    for version in BEFORE_AC1021 {
        for page in [CENTRAL, 0, 1, 43, 45] {
            for number in [4, 0] {
                let what = format!("the page {page}, the units {number}");
                check_block(&mut wrong, version, WESTERN, &what, put_block, &units(page, number), |doc, handle| {
                    block_of(doc, handle).units == i16::from(number)
                });
            }
        }
    }
    assert_none(&wrong);
}

/// A text behind the units, in the same block, has letters of its own.
#[test]
fn a_text_in_the_block_of_a_blocks_units_stays() {
    let mut wrong = Vec::new();
    for version in BEFORE_AC1021 {
        for case in AT_ANOTHER_BYTE.iter().chain(&LACKED).chain(&WITHOUT_A_TABLE).chain(&NOT_VALID) {
            let block = [units(case.page, 4), text(case.page, case.bytes)].concat();
            check_block(&mut wrong, version, case.head, case.what, put_block, &block, |doc, handle| {
                block_of(doc, handle).units == 4
            });
        }
    }
    assert_none(&wrong);
}

#[test]
fn the_mark_of_an_underlay_that_is_not_loaded_keeps_its_page_and_its_letters() {
    let mut wrong = Vec::new();
    for version in BEFORE_AC1021 {
        let pages = [CENTRAL, 0, 1, 43, 45].map(|page| (format!("the page {page}"), mark(page)));
        for (what, block) in pages.into_iter().chain([("small letters".into(), text(CENTRAL, b"noload"))]) {
            check_block(&mut wrong, version, WESTERN, &what, put_definition, &block, |doc, handle| {
                definition_of(doc, handle).unloaded
            });
        }
    }
    assert_none(&wrong);
}

/// The drawing that nobody changed can be saved, and its block stays.
#[test]
fn a_long_text_beside_a_fonts_name_does_not_refuse_the_drawing() {
    let block = [text(30, b"Arial"), long_text(), FONT_FLAGS.to_vec()].concat();
    let mut wrong = Vec::new();
    for version in BEFORE_AC1021 {
        check_block(&mut wrong, version, WESTERN, "a long text", put_style, &block, |doc, handle| {
            style_of(doc, handle).true_type_font == "Arial"
        });
    }
    assert_none(&wrong);
}

#[test]
fn a_long_text_beside_a_blocks_units_does_not_refuse_the_drawing() {
    let block = [units(30, 4), long_text()].concat();
    let mut wrong = Vec::new();
    for version in BEFORE_AC1021 {
        check_block(&mut wrong, version, WESTERN, "a long text", put_block, &block, |doc, handle| {
            block_of(doc, handle).units == 4
        });
    }
    assert_none(&wrong);
}

/// The mark is a block of its own: with a text beside it the block is none,
/// and it goes back as any other data. A mend that took such a block for the
/// mark would lose the text or have the drawing refused.
#[test]
fn control_a_long_text_beside_an_underlays_mark_stays() {
    let block = [mark(30), long_text()].concat();
    let mut wrong = Vec::new();
    for version in BEFORE_AC1021 {
        check_block(&mut wrong, version, WESTERN, "a long text", put_definition, &block, |doc, handle| {
            !definition_of(doc, handle).unloaded
        });
    }
    assert_none(&wrong);
}

/// The whole record, from its length to its checksum, of each of the four
/// kinds, whose texts state `page` under a head of 1252.
fn check_whole_records(page: u8) {
    let mut wrong = Vec::new();
    for version in BEFORE_AC1021 {
        let sources = [
            ("an extension record", with_items(version, WESTERN, &three_items(b"plain", 5, page), &[])),
            ("a text style", with_block(version, WESTERN, put_style, &font(page, b"Arial"))),
            ("a block", with_block(version, WESTERN, put_block, &units(page, 4))),
            ("an underlay", with_block(version, WESTERN, put_definition, &mark(page))),
        ];
        for (what, (source, handle)) in sources {
            let stored = Records::of(&source).bytes(handle.value()).to_vec();
            for reading in READINGS {
                let written = saved(&source, reading, untouched).map(|file| Records::of(&file).bytes(handle.value()).to_vec());
                if written.as_ref() != Ok(&stored) {
                    wrong.push(format!("{version:?}, {reading:?}, {what}: {written:02X?}, not {stored:02X?}"));
                }
            }
        }
    }
    assert_none(&wrong);
}

#[test]
fn a_record_whose_texts_state_another_page_comes_back_whole() {
    check_whole_records(CENTRAL);
}

/// Nothing but the page tells the records of the test above from these.
#[test]
fn control_a_record_whose_texts_state_the_heads_page_comes_back_whole() {
    check_whole_records(30);
}

/// The field a caller changed is in the file, in the head's page, and the
/// stored block is not there beside it.
#[test]
fn control_a_changed_font_is_the_only_one_in_the_file() {
    let mut wrong = Vec::new();
    for version in BEFORE_AC1021 {
        let (source, handle) = with_block(version, WESTERN, put_style, &font(CENTRAL, FOREIGN));
        hold(&mut wrong, &format!("{version:?}, the name"), &source, handle, |doc| {
            style_of(doc, handle).true_type_font = "Other".into();
        }, &[font(30, b"Other")]);
        let flags = [&text(30, ESCAPED)[..], &[71, 35, 0, 0, 0]].concat();
        hold(&mut wrong, &format!("{version:?}, the flags"), &source, handle, |doc| {
            style_of(doc, handle).true_type_font_flags = 35;
        }, &[flags]);
    }
    assert_none(&wrong);
}

#[test]
fn control_a_blocks_changed_units_are_the_only_ones_in_the_file() {
    let mut wrong = Vec::new();
    for version in BEFORE_AC1021 {
        let (source, handle) = with_block(version, WESTERN, put_block, &[units(CENTRAL, 4), text(CENTRAL, FOREIGN)].concat());
        for number in [6, 0] {
            hold(&mut wrong, &format!("{version:?}, the units {number}"), &source, handle, |doc| {
                block_of(doc, handle).units = i16::from(number);
            }, &[[units(30, number), text(30, ESCAPED)].concat()]);
        }
    }
    assert_none(&wrong);
}

#[test]
fn control_an_underlays_changed_mark_is_in_the_file() {
    let mut wrong = Vec::new();
    for version in BEFORE_AC1021 {
        let (source, handle) = with_block(version, WESTERN, put_definition, &mark(CENTRAL));
        hold(&mut wrong, &format!("{version:?}, loaded"), &source, handle, |doc| {
            definition_of(doc, handle).unloaded = false;
        }, &[]);
        let mut doc = drawing(version, WESTERN);
        let handle = doc.allocate_handle();
        put_definition(&mut doc, handle);
        let source = write(&doc);
        hold(&mut wrong, &format!("{version:?}, unloaded"), &source, handle, |doc| {
            definition_of(doc, handle).unloaded = true;
        }, &[mark(30)]);
    }
    assert_none(&wrong);
}

/// The font and the units are what they were read as, and a caller changed the
/// text beside them in the same block. A mend that holds only its own field
/// against the stored block would write the old text.
#[test]
fn control_a_changed_text_beside_the_font_or_the_units_is_in_the_file() {
    let mut wrong = Vec::new();
    for version in BEFORE_AC1021 {
        let of_style = |page: u8, beside: &[u8]| [text(page, b"Arial"), text(page, beside), FONT_FLAGS.to_vec()].concat();
        let of_block = |page: u8, beside: &[u8]| [units(page, 4), text(page, beside)].concat();
        let cases: [(&str, Put, Vec<u8>, Vec<u8>); 2] = [
            ("the font", put_style, of_style(CENTRAL, FOREIGN), of_style(30, b"changed")),
            ("the units", put_block, of_block(CENTRAL, FOREIGN), of_block(30, b"changed")),
        ];
        for (what, put, stored, expected) in cases {
            let (source, handle) = with_block(version, WESTERN, put, &stored);
            hold(&mut wrong, &format!("{version:?}, beside {what}"), &source, handle, |doc| {
                let data = doc.object_xdata.get_mut(&handle).expect("the record's data");
                let mut record = data.records()[0].clone();
                let beside = XDataValue::String(FOREIGN_TEXT.into());
                *record.values.iter_mut().find(|value| **value == beside).expect("the text") = XDataValue::String("changed".into());
                data.remove_record("ACAD");
                data.add_record(record);
            }, &[expected]);
        }
    }
    assert_none(&wrong);
}

/// In another format each of the three is read as before. Which page the block
/// states there is not held: other blocks keep theirs between two formats
/// before AC1021.
#[test]
fn control_the_font_the_units_and_the_mark_are_read_alike_from_another_format() {
    let mut wrong = Vec::new();
    for from in BEFORE_AC1021 {
        let (of_style, style) = with_block(from, WESTERN, put_style, &font(CENTRAL, FOREIGN));
        let (of_block, block) = with_block(from, WESTERN, put_block, &units(CENTRAL, 4));
        let (of_definition, definition) = with_block(from, WESTERN, put_definition, &mark(CENTRAL));
        for to in [AC1015, AC1018, AC1032].into_iter().filter(|to| *to != from) {
            for reading in READINGS {
                let mut back = |what: &str, source: &[u8], is_alike: &dyn Fn(&mut CadDocument) -> bool| {
                    let written = saved(source, reading, |doc| doc.version = to);
                    let alike = written.map(|file| is_alike(&mut read(&file, Reading::Ordinary)));
                    if alike != Ok(true) { wrong.push(format!("{from:?} to {to:?}, {reading:?}, {what}: {alike:?}")); }
                };
                back("the font", &of_style, &|doc| {
                    let style = style_of(doc, style);
                    (style.true_type_font.as_str(), style.true_type_font_flags) == (FOREIGN_TEXT, 34)
                });
                back("the units", &of_block, &|doc| block_of(doc, block).units == 4);
                back("the mark", &of_definition, &|doc| definition_of(doc, definition).unloaded);
            }
        }
    }
    assert_none(&wrong);
}

/// The other way across the border of AC1021: the stored blocks are Unicode,
/// which no format before it can hold, and are written anew.
#[test]
fn control_the_font_the_units_and_the_mark_of_a_later_format_are_written_in_the_heads_page() {
    let mut doc = drawing(AC1032, WESTERN);
    let [style, block, definition] = [(); 3].map(|()| doc.allocate_handle());
    put_style(&mut doc, style);
    put_block(&mut doc, block);
    put_definition(&mut doc, definition);
    style_of(&mut doc, style).true_type_font = FOREIGN_TEXT.into();
    block_of(&mut doc, block).units = 4;
    definition_of(&mut doc, definition).unloaded = true;
    let source = write(&doc);
    let mut wrong = Vec::new();
    for to in [AC1015, AC1018] {
        for (what, handle, expected) in
            [("the font", style, font(30, ESCAPED)), ("the units", block, units(30, 4)), ("the mark", definition, mark(30))]
        {
            hold(&mut wrong, &format!("to {to:?}, {what}"), &source, handle, |doc| doc.version = to, &[expected]);
        }
    }
    assert_none(&wrong);
}

/// Records that the drawing did not hold have no stored block.
#[test]
fn control_a_new_style_block_and_underlay_state_the_heads_page() {
    let kinds: [Put; 3] = [put_style, put_block, put_definition];
    for version in BEFORE_AC1021 {
        let (source, _) = with_block(version, WESTERN, |doc, handle| {
            let mut style = TextStyle::new("Stored");
            style.handle = handle;
            doc.text_styles.add(style).unwrap();
        }, &font(CENTRAL, FOREIGN));
        for reading in READINGS {
            let mut doc = read(&source, reading);
            let [style, block, definition] = kinds.map(|put| {
                let handle = doc.allocate_handle();
                put(&mut doc, handle);
                handle
            });
            style_of(&mut doc, style).true_type_font = FOREIGN_TEXT.into();
            block_of(&mut doc, block).units = 4;
            definition_of(&mut doc, definition).unloaded = true;
            let file = write(&doc);
            for (handle, expected) in [(style, font(30, ESCAPED)), (block, units(30, 4)), (definition, mark(30))] {
                assert_eq!(blocks(&file, handle), [(acad(&doc), expected)], "{version:?}, {reading:?}");
            }
        }
    }
}
