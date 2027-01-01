//! What a caller takes away or changes is in the written drawing, and no byte
//! that was read for it comes back in its place: the items of an extension
//! record, a handle among them, and the name of a text style's font. What
//! nobody changed stays, also where the library computes with it: the advanced
//! values of a material.

#[path = "support/dwg_records.rs"]
mod dwg_records;

use acadrust::entities::Line;
use acadrust::io::dwg::dwg_stream_readers::object_reader::DwgObjectReader;
use acadrust::objects::{
    Dictionary, DictionaryCloningFlags, Material, ObjectType, ProxyObjectReference, ProxyReferenceKind, XRecord,
    XRecordEntry, XRecordValue,
};
use acadrust::tables::{BlockRecord, TextStyle};
#[cfg(feature = "serde")]
use acadrust::types::Vector3;
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::DxfVersion::{self, AC1012, AC1014, AC1015, AC1018, AC1032};
use acadrust::{CadDocument, DxfReader, DxfWriter, EntityType, Handle};
use dwg_records::{read, read_without_bytes, section, write, Reading, Records, READINGS};
use std::collections::HashMap;
use std::io::Cursor;

const FORMATS: [DxfVersion; 5] = [AC1012, AC1014, AC1015, AC1018, AC1032];

/// A drawing with an extension record of a text and a handle.
fn with_record(version: DxfVersion) -> (Vec<u8>, Handle) {
    let mut doc = CadDocument::with_version(version);
    let root = doc.header.named_objects_dict_handle;
    let mut record = XRecord::new();
    record.handle = doc.allocate_handle();
    record.owner = root;
    record.add_string(1, "kept");
    record.add_entry(XRecordEntry { code: 330, value: XRecordValue::Handle(root) });
    let handle = record.handle;
    doc.objects.insert(handle, ObjectType::XRecord(record));
    let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&root) else { panic!("the root dictionary") };
    entries.add_entry("HOLDER", handle);
    (write(&doc), handle)
}

fn record_of(doc: &mut CadDocument, handle: Handle) -> &mut XRecord {
    let Some(ObjectType::XRecord(record)) = doc.objects.get_mut(&handle) else { panic!("the extension record") };
    record
}

#[test]
fn an_extension_record_that_a_caller_empties_holds_nothing() {
    for version in FORMATS {
        let (source, handle) = with_record(version);
        for reading in READINGS {
            let mut doc = read(&source, reading);
            assert_eq!(record_of(&mut doc, handle).entries.len(), 2, "{version:?}, {reading:?}: the source");
            record_of(&mut doc, handle).clear();
            let mut back = read(&write(&doc), Reading::Ordinary);
            let record = record_of(&mut back, handle);
            assert_eq!(record.entries, [], "{version:?}, {reading:?}");
            assert!(record.raw_data.is_empty(), "{version:?}, {reading:?}");
        }
    }
}

/// A handle is among the items and among the record's references. The stored
/// items name the old one also where both were changed.
#[test]
fn control_a_changed_handle_is_among_the_items_and_the_references() {
    for version in FORMATS {
        let (source, handle) = with_record(version);
        for reading in READINGS {
            let mut doc = read(&source, reading);
            let other = doc.layers.get("0").expect("the layer").handle;
            let record = record_of(&mut doc, handle);
            record.entries[1].value = XRecordValue::Handle(other);
            record.object_references[0].handle = other;
            let mut back = read(&write(&doc), Reading::Ordinary);
            let record = record_of(&mut back, handle);
            assert_eq!(record.entries[1].value, XRecordValue::Handle(other), "{version:?}, {reading:?}");
            assert_eq!(record.object_references[0].handle, other, "{version:?}, {reading:?}");
            assert!(record.raw_data.ends_with(&other.value().to_le_bytes()), "{version:?}, {reading:?}: the items");
        }
    }
}

type RecordEdit = (&'static str, fn(&mut XRecord));

/// The ways of the library to take every item out of a record of texts and
/// one handle.
const EMPTIED: [RecordEdit; 2] = [
    ("cleared", XRecord::clear),
    ("each code taken out", |record| {
        record.remove_by_code(1);
        record.remove_by_code(330);
    }),
];

fn assert_empty(doc: &CadDocument, handle: Handle, what: &str) {
    let mut back = read(&write(doc), Reading::Ordinary);
    let record = record_of(&mut back, handle);
    assert_eq!(record.entries, [], "{what}");
    assert!(record.raw_data.is_empty(), "{what}: {:02X?}", record.raw_data);
}

#[cfg(feature = "serde")]
#[test]
fn an_emptied_extension_record_stays_empty_through_a_copy_by_json() {
    let copy = |doc: &CadDocument| -> CadDocument {
        serde_json::from_str(&serde_json::to_string(doc).unwrap()).unwrap()
    };
    for version in FORMATS {
        let (source, handle) = with_record(version);
        for (what, empty) in EMPTIED {
            let mut before = read(&source, Reading::Ordinary);
            empty(record_of(&mut before, handle));
            assert_empty(&copy(&before), handle, &format!("{version:?}, {what} before the copy"));
            let mut behind = copy(&read(&source, Reading::Ordinary));
            empty(record_of(&mut behind, handle));
            assert_empty(&behind, handle, &format!("{version:?}, {what} behind the copy"));
        }
    }
}

#[test]
fn an_emptied_extension_record_of_a_block_stays_empty_in_another_drawing() {
    let with_block = |version| {
        let mut doc = CadDocument::with_version(version);
        let mut block = BlockRecord::new("Holder");
        let [record, begin, end] = [(); 3].map(|()| doc.allocate_handle());
        (block.handle, block.block_entity_handle, block.block_end_handle) = (record, begin, end);
        doc.block_records.add(block).unwrap();
        (doc, record)
    };
    for version in FORMATS {
        let (mut doc, block) = with_block(version);
        doc.ensure_xrecord(block, "DATA");
        doc.xrecord_mut(block, "DATA").expect("the new record").add_string(1, "kept");
        let source = write(&doc);
        for (what, empty) in EMPTIED {
            let mut doc = read(&source, Reading::Ordinary);
            let record = doc.xrecord_mut(block, "DATA").expect("the record read");
            assert_eq!(record.entries.len(), 1, "{version:?}: the source");
            empty(record);
            let graph = doc.export_block_graph(block).expect("the block's objects");
            let (mut other, target) = with_block(version);
            other.import_block_graph(&graph, target, &HashMap::new());
            let taken = other.xrecord(target, "DATA").expect("the record taken over").handle;
            assert_empty(&other, taken, &format!("{version:?}, {what}"));
        }
    }
}

/// A copy without a handle of its own gets one from the repair, which lets go
/// of the stored form.
#[test]
fn an_emptied_extension_record_stays_empty_after_a_repair() {
    for version in FORMATS {
        let (source, handle) = with_record(version);
        for (what, empty) in EMPTIED {
            let mut doc = read(&source, Reading::Ordinary);
            let mut copy = record_of(&mut doc, handle).clone();
            empty(&mut copy);
            copy.handle = Handle::NULL;
            let key = doc.allocate_handle();
            doc.objects.insert(key, ObjectType::XRecord(copy));
            let root = doc.header.named_objects_dict_handle;
            let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&root) else { panic!("the root dictionary") };
            entries.add_entry("COPY", key);
            doc.repair();
            assert_eq!(record_of(&mut doc, key).handle, key, "{version:?}: the repair");
            assert_empty(&doc, key, &format!("{version:?}, {what}"));
        }
    }
}

/// From a DXF the record keeps the bytes of a chunk alone, which are no items.
#[test]
fn an_extension_record_of_a_dxf_that_a_caller_empties_holds_nothing() {
    let mut doc = CadDocument::with_version(AC1015);
    let root = doc.header.named_objects_dict_handle;
    let mut record = XRecord::new();
    record.handle = doc.allocate_handle();
    record.owner = root;
    record.add_entry(XRecordEntry { code: 310, value: XRecordValue::Chunk(vec![1, 0, 2, 0, 30, 65, 66]) });
    record.add_entry(XRecordEntry { code: 310, value: XRecordValue::Chunk(UNKNOWN.to_vec()) });
    let handle = record.handle;
    doc.objects.insert(handle, ObjectType::XRecord(record));
    let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&root) else { panic!("the root dictionary") };
    entries.add_entry("HOLDER", handle);
    let dxf = DxfWriter::new(&doc).write_to_vec().unwrap();
    let ways: [RecordEdit; 2] =
        [("cleared", XRecord::clear), ("its code taken out", |record| record.remove_by_code(310))];
    for (what, empty) in ways {
        let mut doc = DxfReader::from_reader(Cursor::new(dxf.clone())).unwrap().read().unwrap();
        assert_eq!(record_of(&mut doc, handle).entries.len(), 2, "the source");
        empty(record_of(&mut doc, handle));
        assert_empty(&doc, handle, what);
    }
}

/// The same with a text and chunks under two codes, in whatever order they go,
/// and with a chunk that the caller put in himself.
#[test]
fn an_extension_record_of_a_dxf_is_empty_in_whatever_order_its_items_go() {
    let mut doc = CadDocument::with_version(AC1015);
    let root = doc.header.named_objects_dict_handle;
    let mut record = XRecord::new();
    record.handle = doc.allocate_handle();
    record.owner = root;
    record.add_string(1, "kept");
    let chunk = |code: i32, bytes: &[u8]| XRecordEntry { code, value: XRecordValue::Chunk(bytes.to_vec()) };
    record.add_entry(chunk(310, &[0xDE, 0xAD, 0xBE, 0xEF]));
    record.add_entry(chunk(311, &UNKNOWN));
    let handle = record.handle;
    doc.objects.insert(handle, ObjectType::XRecord(record));
    let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&root) else { panic!("the root dictionary") };
    entries.add_entry("HOLDER", handle);
    let dxf = DxfWriter::new(&doc).write_to_vec().unwrap();
    for order in [[1, 310, 311], [1, 311, 310], [310, 1, 311], [310, 311, 1], [311, 1, 310], [311, 310, 1]] {
        for adds in [false, true] {
            let mut doc = DxfReader::from_reader(Cursor::new(dxf.clone())).unwrap().read().unwrap();
            let record = record_of(&mut doc, handle);
            assert_eq!(record.entries.len(), 3, "the source");
            if adds {
                record.add_entry(chunk(310, &[7]));
            }
            for code in order {
                record.remove_by_code(code);
            }
            assert_empty(&doc, handle, &format!("{order:?}, {adds}"));
        }
    }
}

/// An item of a kind that the library does not know, and all behind it.
const UNKNOWN: [u8; 5] = [0xF4, 1, 7, 7, 7];

/// A record that is not read whole keeps its bytes: where a call takes nothing
/// out of it, and where one takes out the only item that was read.
#[test]
fn a_record_that_is_not_read_whole_keeps_its_bytes_when_items_are_taken_out() {
    let ways: [RecordEdit; 3] = [
        ("a code", |record| record.remove_by_code(1)),
        ("a code of a handle", |record| record.remove_by_code(330)),
        ("the coordinates", |record| record.set_mesh_texture_coordinates(&[])),
    ];
    let (nothing, number) = (Vec::new(), real_item(43, 2.0));
    for version in FORMATS {
        let text = if version == AC1032 { vec![1, 0, 1, 0, b'A', 0] } else { vec![1, 0, 1, 0, 30, b'A'] };
        for before in [&nothing, &text, &number] {
            let given = [&before[..], &UNKNOWN].concat();
            let (source, handle) = with_bytes(version, &given);
            for (what, take_out) in ways {
                let mut doc = read(&source, Reading::Ordinary);
                let record = record_of(&mut doc, handle);
                assert!(!record.entries_complete, "{version:?}: the source");
                take_out(record);
                let mut back = read(&write(&doc), Reading::Ordinary);
                assert_eq!(record_of(&mut back, handle).raw_data, given, "{version:?}, {what} from {before:02X?}");
            }
        }
    }
}

/// The same where the items go one after the other, and where a caller put the
/// item in himself. While another item is left his removal shows.
#[test]
fn a_record_that_is_not_read_whole_keeps_its_bytes_however_its_last_item_goes() {
    let number = [70, 0, 5, 0];
    for version in FORMATS {
        let text = if version == AC1032 { vec![1, 0, 1, 0, b'A', 0] } else { vec![1, 0, 1, 0, 30, b'A'] };
        let given = [&text[..], &number, &UNKNOWN].concat();
        let (source, handle) = with_bytes(version, &given);
        let mut doc = read(&source, Reading::Ordinary);
        record_of(&mut doc, handle).remove_by_code(1);
        let mut back = read(&write(&doc), Reading::Ordinary);
        assert_eq!(record_of(&mut back, handle).raw_data, number, "{version:?}: one item left");
        record_of(&mut doc, handle).remove_by_code(70);
        let mut back = read(&write(&doc), Reading::Ordinary);
        assert_eq!(record_of(&mut back, handle).raw_data, given, "{version:?}: one after the other");

        let (source, handle) = with_bytes(version, &UNKNOWN);
        let mut doc = read(&source, Reading::Ordinary);
        let record = record_of(&mut doc, handle);
        record.add_int16(70, 5);
        record.remove_by_code(70);
        let mut back = read(&write(&doc), Reading::Ordinary);
        assert_eq!(record_of(&mut back, handle).raw_data, UNKNOWN, "{version:?}: put in and taken out");
        record_of(&mut doc, handle).clear();
        assert_empty(&doc, handle, &format!("{version:?}: cleared"));
    }
}

/// Its bytes go out behind the head that the record has now.
#[test]
fn a_record_that_is_not_read_whole_has_a_callers_head_once_its_item_is_taken_out() {
    let given = [&[70, 0, 5, 0][..], &UNKNOWN].concat();
    for version in FORMATS {
        let (source, handle) = with_bytes(version, &given);
        for reading in READINGS {
            let mut doc = read(&source, reading);
            record_of(&mut doc, handle).remove_by_code(70);
            let expected = with_another_head(&mut doc, handle);
            let back = read(&write(&doc), reading);
            assert_head(back, handle, &given, expected, &format!("{version:?}, {reading:?}"));
        }
    }
}

/// Give a record another owner, two reactors and another flag, and say the
/// owner and the reactors.
fn with_another_head(doc: &mut CadDocument, handle: Handle) -> (Handle, [Handle; 2]) {
    let root = doc.header.named_objects_dict_handle;
    let layer = doc.layers.get("0").expect("the layer").handle;
    let mut owner = Dictionary::new();
    owner.handle = doc.allocate_handle();
    owner.owner = root;
    owner.add_entry("HOLDER", handle);
    let owner_handle = owner.handle;
    doc.objects.insert(owner_handle, ObjectType::Dictionary(owner));
    let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&root) else { panic!("the root dictionary") };
    entries.remove("HOLDER");
    entries.add_entry("OWNER", owner_handle);
    let record = record_of(doc, handle);
    record.owner = owner_handle;
    record.reactors = vec![owner_handle, layer];
    record.cloning_flags = DictionaryCloningFlags::UseClone;
    (owner_handle, [owner_handle, layer])
}

fn assert_head(mut back: CadDocument, handle: Handle, items: &[u8], head: (Handle, [Handle; 2]), what: &str) {
    let version = back.version;
    let record = record_of(&mut back, handle);
    assert_eq!(record.raw_data, items, "{what}");
    assert_eq!(record.owner, head.0, "{what}");
    assert_eq!(record.reactors, head.1, "{what}");
    // The records before AC1015 have no such flags.
    if version >= AC1015 {
        assert_eq!(record.cloning_flags, DictionaryCloningFlags::UseClone, "{what}");
    }
}

/// A call that takes nothing out leaves the record as it is.
#[test]
fn a_call_that_takes_nothing_out_changes_nothing() {
    for version in FORMATS {
        let (source, handle) = with_record(version);
        let mut doc = read(&source, Reading::Ordinary);
        let record = record_of(&mut doc, handle);
        let before = record.clone();
        record.remove_by_code(70);
        record.remove_by_code(340);
        record.set_mesh_texture_coordinates(&[]);
        assert_eq!(*record, before, "{version:?}");
    }
}

#[cfg(feature = "serde")]
#[test]
fn emptied_texture_coordinates_of_a_mesh_stay_away_through_a_copy_by_json() {
    for version in FORMATS {
        let mut doc = CadDocument::with_version(version);
        // Any object can have the record; here it is a layer.
        let holder = doc.layers.get("0").expect("the layer").handle;
        doc.set_mesh_texture_coordinates(holder, &[Vector3::new(1.0, 2.0, 3.0)]);
        let mut doc = read(&write(&doc), Reading::Ordinary);
        assert_eq!(doc.mesh_texture_coordinates(holder).len(), 1, "{version:?}: the source");
        doc.set_mesh_texture_coordinates(holder, &[]);
        let copy: CadDocument = serde_json::from_str(&serde_json::to_string(&doc).unwrap()).unwrap();
        let back = read(&write(&copy), Reading::Ordinary);
        assert_eq!(back.mesh_texture_coordinates(holder), [], "{version:?}");
    }
}

/// A caller can give a record as bytes, also one that he emptied before.
#[test]
fn bytes_that_a_caller_gives_an_emptied_extension_record_are_in_the_file() {
    let given = [&70_u16.to_le_bytes()[..], &5_i16.to_le_bytes()].concat();
    let ways: [RecordEdit; 2] = [("cleared", XRecord::clear), ("items alone", |record| record.entries.clear())];
    for version in FORMATS {
        let (source, handle) = with_record(version);
        for (what, empty) in ways {
            let mut doc = read(&source, Reading::Ordinary);
            let record = record_of(&mut doc, handle);
            empty(record);
            record.raw_data.clone_from(&given);
            let mut back = read(&write(&doc), Reading::Ordinary);
            assert_eq!(record_of(&mut back, handle).raw_data, given, "{version:?}, {what}");
        }
        let mut doc = CadDocument::with_version(version);
        let root = doc.header.named_objects_dict_handle;
        let mut record = XRecord::new();
        record.handle = doc.allocate_handle();
        record.owner = root;
        record.raw_data.clone_from(&given);
        // It has no such item, and its bytes are not asked.
        record.remove_by_code(1);
        let handle = record.handle;
        doc.objects.insert(handle, ObjectType::XRecord(record));
        let mut back = read(&write(&doc), Reading::Ordinary);
        assert_eq!(record_of(&mut back, handle).raw_data, given, "{version:?}, new");
    }
}

/// A drawing with an extension record of these bytes, whose texts can state
/// another page than the head's before AC1021.
fn with_bytes(version: DxfVersion, items: &[u8]) -> (Vec<u8>, Handle) {
    with_bytes_and_references(version, items, &[])
}

fn with_bytes_and_references(version: DxfVersion, items: &[u8], references: &[Handle]) -> (Vec<u8>, Handle) {
    let mut doc = CadDocument::with_version(version);
    let root = doc.header.named_objects_dict_handle;
    let mut record = XRecord::new();
    record.handle = doc.allocate_handle();
    record.owner = root;
    record.raw_data = items.to_vec();
    record.entries_complete = false;
    let reference = |handle: &Handle| ProxyObjectReference { handle: *handle, kind: ProxyReferenceKind::SoftPointer };
    record.object_references = references.iter().map(reference).collect();
    record.preserve_object_reference_stream = true;
    let handle = record.handle;
    doc.objects.insert(handle, ObjectType::XRecord(record));
    let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&root) else { panic!("the root dictionary") };
    entries.add_entry("HOLDER", handle);
    (write(&doc), handle)
}

/// Two letters under the page 1250, of which 1252 lacks the first.
const FOREIGN_ITEM: [u8; 7] = [102, 0, 2, 0, 28, 0xF5, b'r'];

/// A handle is stored as zero among the items and in full among the
/// references, from where the item has it. A caller empties the list of
/// references alone: the item he left has its handle in the file.
#[test]
fn an_item_keeps_its_handle_where_a_caller_takes_the_references_away() {
    let given = [&FOREIGN_ITEM[..], &330_u16.to_le_bytes(), &[0; 8]].concat();
    for version in [AC1012, AC1014, AC1015, AC1018, AC1032] {
        // In Unicode, without a page, from AC1021 on.
        let given = if version == AC1032 { given[FOREIGN_ITEM.len()..].to_vec() } else { given.clone() };
        let root = CadDocument::with_version(version).header.named_objects_dict_handle;
        let (source, handle) = with_bytes_and_references(version, &given, &[root]);
        for reading in READINGS {
            let mut doc = read(&source, reading);
            let record = record_of(&mut doc, handle);
            assert_eq!(record.entries.last().expect("the item").value, XRecordValue::Handle(root), "{version:?}: the source");
            record.object_references.clear();
            let mut back = read(&write(&doc), Reading::Ordinary);
            let entries = &record_of(&mut back, handle).entries;
            assert_eq!(entries.last().expect("the item").value, XRecordValue::Handle(root), "{version:?}, {reading:?}");
        }
    }
}

/// An unchanged record goes out by its bytes in every format, also without a
/// text: here a flag of 2, which is read as set.
#[test]
fn an_extension_record_without_a_text_stays_by_its_bytes() {
    let given = [34, 1, 2];
    for version in FORMATS {
        let (source, handle) = with_bytes(version, &given);
        for reading in READINGS {
            let doc = read(&source, reading);
            let mut back = read(&write(&doc), Reading::Ordinary);
            assert_eq!(record_of(&mut back, handle).raw_data, given, "{version:?}, {reading:?}");
        }
    }
}

/// A drawing with a style and a block under these handles. The one block of
/// extended data of each holds a real beside the font and beside the units.
fn with_a_real_beside(version: DxfVersion) -> (Vec<u8>, Handle, Handle) {
    let mut doc = CadDocument::with_version(version);
    let [style_handle, record, begin, end] = [(); 4].map(|()| doc.allocate_handle());
    let mut style = TextStyle::with_truetype("Holder", "Arial");
    style.handle = style_handle;
    doc.text_styles.add(style).unwrap();
    let mut block = BlockRecord::new("Holder");
    (block.handle, block.block_entity_handle, block.block_end_handle) = (record, begin, end);
    block.units = 4;
    doc.block_records.add(block).unwrap();
    let control = |text: &str| XDataValue::ControlString(text.into());
    let real = XDataValue::Real(0.0);
    let of_style = vec![XDataValue::String("Arial".into()), real.clone(), XDataValue::Integer32(34)];
    let of_block = vec![
        XDataValue::String("DesignCenter Data".into()), control("{"), XDataValue::Integer16(1),
        XDataValue::Integer16(4), control("}"), real,
    ];
    for (handle, values) in [(style_handle, of_style), (record, of_block)] {
        let mut data = ExtendedDataRecord::new("ACAD");
        data.values = values;
        doc.object_xdata.entry(handle).or_default().add_record(data);
    }
    (write(&doc), style_handle, record)
}

fn data_of(doc: &CadDocument, handle: Handle) -> Vec<XDataValue> {
    doc.object_xdata(handle).and_then(|data| data.get_record("ACAD")).expect("the data").values.clone()
}

/// A caller takes the values of the block out of the document's extended data,
/// and with them the font's name or the units. Where he leaves these, the block
/// stays with all it holds.
#[test]
fn a_changed_font_and_changed_units_are_in_the_file_without_their_values_beside() {
    for version in [AC1012, AC1014, AC1015, AC1018] {
        let (source, style, block) = with_a_real_beside(version);
        for reading in READINGS {
            for (name, units) in [("Arial", 4), ("", 0), ("Other", 6)] {
                let mut doc = read(&source, reading);
                let stored = [style, block].map(|handle| data_of(&doc, handle));
                for handle in [style, block] {
                    let data = doc.object_xdata.get_mut(&handle).expect("the data");
                    data.remove_record("ACAD").expect("the record");
                }
                doc.text_styles.get_mut("Holder").expect("the style").true_type_font = name.into();
                doc.block_records.get_mut("Holder").expect("the block").units = units;
                let back = read(&write(&doc), Reading::Ordinary);
                let what = format!("{version:?}, {reading:?}, {name:?}, {units}");
                assert_eq!(back.text_styles.get("Holder").expect("the style").true_type_font, name, "{what}");
                assert_eq!(back.block_records.get("Holder").expect("the block").units, units, "{what}");
                if units == 4 {
                    assert_eq!([style, block].map(|handle| data_of(&back, handle)), stored, "{what}");
                }
            }
        }
    }
}

/// The blocks of extended data of a record that is no entity.
fn blocks(file: &[u8], handle: Handle) -> Vec<(u64, Vec<u8>)> {
    let records = Records::of(file);
    let decoder = DwgObjectReader::new(section(file, "AcDb:AcDbObjects"), records.version, Default::default());
    let decoder = decoder.expect("records");
    let (kind, mut reader) = decoder.read_record_at(records.index[&handle.value()]).expect("the record");
    decoder.read_common_non_entity_data(&mut reader, kind).common.eed_raw
}

/// The same with nothing changed, saved in another format: the font and the
/// units are written, also where it cannot hold the stored bytes. Where it can
/// they stay, with the page they state under a head of another.
#[test]
fn a_font_and_units_without_their_values_beside_go_into_another_format() {
    for (from, to) in [(AC1015, AC1032), (AC1018, AC1032), (AC1015, AC1018), (AC1032, AC1015), (AC1032, AC1018)] {
        let (source, style, block) = with_a_real_beside(from);
        for reading in READINGS {
            for takes_all in [false, true] {
                let mut doc = read(&source, reading);
                for handle in [style, block] {
                    if takes_all {
                        doc.object_xdata.remove(&handle).expect("the data");
                    } else {
                        let data = doc.object_xdata.get_mut(&handle).expect("the data");
                        data.remove_record("ACAD").expect("the record");
                    }
                }
                doc.version = to;
                doc.header.code_page = "ANSI_1251".into();
                let file = write(&doc);
                let back = read(&file, Reading::Ordinary);
                let what = format!("{from:?} to {to:?}, {reading:?}, {takes_all}");
                if (from, to) == (AC1015, AC1018) {
                    for handle in [style, block] {
                        assert_eq!(blocks(&file, handle), blocks(&source, handle), "{what}");
                    }
                }
                assert_eq!(back.text_styles.get("Holder").expect("the style").true_type_font, "Arial", "{what}");
                assert_eq!(back.block_records.get("Holder").expect("the block").units, 4, "{what}");
            }
        }
    }
}

/// The font and the units stay, and a caller makes a minus zero of the real
/// beside them, which is equal to it as a number.
#[test]
fn a_changed_sign_of_zero_beside_the_font_or_the_units_is_in_the_file() {
    for version in FORMATS {
        let (source, style, block) = with_a_real_beside(version);
        for reading in READINGS {
            let mut doc = read(&source, reading);
            for handle in [style, block] {
                let mut data = ExtendedDataRecord::new("ACAD");
                data.values = data_of(&doc, handle);
                let real = data.values.iter_mut().find(|value| matches!(value, XDataValue::Real(_)));
                *real.expect("the real") = XDataValue::Real(-0.0);
                doc.object_xdata.get_mut(&handle).expect("the data").upsert_record(data);
            }
            let back = read(&write(&doc), Reading::Ordinary);
            for handle in [style, block] {
                let values = data_of(&back, handle);
                let is_minus = |value: &XDataValue| matches!(value, XDataValue::Real(real) if real.is_sign_negative());
                assert!(values.iter().any(is_minus), "{version:?}, {reading:?}, {handle:?}: {values:?}");
            }
        }
    }
}

/// The same on an entity.
#[test]
fn a_changed_sign_of_zero_in_the_data_of_an_entity_is_in_the_file() {
    let data = |real: f64| {
        let mut data = ExtendedDataRecord::new("ACAD");
        data.values = vec![XDataValue::Real(real)];
        data
    };
    for version in FORMATS {
        let mut doc = CadDocument::with_version(version);
        let line = doc.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0))).unwrap();
        doc.get_entity_mut(line).expect("the line").common_mut().extended_data.add_record(data(0.0));
        let source = write(&doc);
        for reading in READINGS {
            let mut doc = read(&source, reading);
            doc.get_entity_mut(line).expect("the line").common_mut().extended_data.upsert_record(data(-0.0));
            let back = read(&write(&doc), Reading::Ordinary);
            let held = back.get_entity(line).expect("the line").common().extended_data.get_record("ACAD");
            let [XDataValue::Real(real)] = held.expect("the data").values[..] else { panic!("one real") };
            assert!(real.is_sign_negative(), "{version:?}, {reading:?}");
        }
    }
}

/// The items stay by their bytes, and what goes with the record is written as
/// a caller left it.
#[test]
fn control_a_record_whose_items_stay_has_a_callers_owner_reactors_and_flags() {
    for version in [AC1012, AC1014, AC1015, AC1018] {
        let (source, handle) = with_bytes(version, &FOREIGN_ITEM);
        for reading in READINGS {
            let mut doc = read(&source, reading);
            let expected = with_another_head(&mut doc, handle);
            let back = read(&write(&doc), reading);
            assert_head(back, handle, &FOREIGN_ITEM, expected, &format!("{version:?}, {reading:?}"));
        }
    }
}

/// The same value under another code, and a minus zero in the place of a zero,
/// which are equal as numbers.
#[test]
fn control_a_changed_code_and_a_changed_sign_of_zero_are_among_the_items() {
    let zero = |sign: f64| [&40_u16.to_le_bytes()[..], &(0.0_f64).copysign(sign).to_le_bytes()].concat();
    let text = |code: u8| [&[code, 0, 8, 0, 30][..], b"\\U+0151r"].concat();
    let given = [&FOREIGN_ITEM[..], &zero(1.0)].concat();
    type RecordEditWithBytes = (&'static str, fn(&mut XRecord), Vec<u8>);
    let cases: [RecordEditWithBytes; 2] = [
        ("the code", |record| record.entries[0].code = 1, [text(1), zero(1.0)].concat()),
        ("the sign", |record| record.entries[1].value = XRecordValue::Double(-0.0), [text(102), zero(-1.0)].concat()),
    ];
    for version in [AC1012, AC1014, AC1015, AC1018] {
        let (source, handle) = with_bytes(version, &given);
        for reading in READINGS {
            for (what, change, expected) in &cases {
                let mut doc = read(&source, reading);
                change(record_of(&mut doc, handle));
                let mut back = read(&write(&doc), Reading::Ordinary);
                assert_eq!(&record_of(&mut back, handle).raw_data, expected, "{version:?}, {reading:?}, {what}");
            }
        }
    }
}

const PERCENTAGES: [u16; 4] = [460, 461, 462, 463];

fn real_item(code: u16, value: f64) -> Vec<u8> {
    [&code.to_le_bytes()[..], &value.to_le_bytes()].concat()
}

/// A drawing of AC1018 with a material whose advanced values are these items,
/// in the extension record that holds them.
fn with_material(items: &[u8]) -> (Vec<u8>, Handle, Handle) {
    let mut doc = CadDocument::with_version(AC1018);
    let [material_handle, dictionary_handle, handle] = [(); 3].map(|()| doc.allocate_handle());
    let root = doc.header.named_objects_dict_handle;
    let mut material = Material::new();
    (material.handle, material.owner) = (material_handle, root);
    material.name = "Held".into();
    material.xdictionary_handle = Some(dictionary_handle);
    let mut dictionary = Dictionary::new();
    (dictionary.handle, dictionary.owner) = (dictionary_handle, material_handle);
    dictionary.add_entry("ADVMATERIAL", handle);
    let mut record = XRecord::new();
    (record.handle, record.owner) = (handle, dictionary_handle);
    record.raw_data = items.to_vec();
    record.entries_complete = false;
    doc.objects.insert(material_handle, ObjectType::Material(Box::new(material)));
    doc.objects.insert(dictionary_handle, ObjectType::Dictionary(dictionary));
    doc.objects.insert(handle, ObjectType::XRecord(record));
    let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&root) else { panic!("the root dictionary") };
    entries.add_entry("HELD", material_handle);
    let source = write(&doc);
    assert_eq!(record_of(&mut read(&source, Reading::Ordinary), handle).raw_data, items, "the source");
    (source, material_handle, handle)
}

fn material_of(doc: &mut CadDocument, handle: Handle) -> &mut Material {
    let Some(ObjectType::Material(material)) = doc.objects.get_mut(&handle) else { panic!("the material") };
    material
}

/// The library holds a percentage as a factor: 7 percent divided by 100 and
/// taken times 100 is another number. All ten values in the record, only some
/// of them, or one of them twice: nobody changed it, so it stays by its bytes.
#[test]
fn a_materials_record_that_nobody_changed_stays() {
    let mut whole = FOREIGN_ITEM.to_vec();
    whole.extend(PERCENTAGES.iter().zip([7.0, 14.0, 28.0, 29.0]).flat_map(|(code, value)| real_item(*code, value)));
    whole.extend([[34, 1, 1].as_slice(), &[14, 1, 1, 0], &real_item(464, 0.3), &[37, 1, 0], &[16, 1, 2, 0], &[17, 1, 3, 0]].concat());
    let some = [&FOREIGN_ITEM[..], &real_item(460, 7.0)].concat();
    let twice = [&FOREIGN_ITEM[..], &real_item(460, 50.0), &real_item(460, 7.0)].concat();
    for (what, items) in [("whole", whole), ("some", some), ("twice", twice)] {
        let (source, material, handle) = with_material(&items);
        for reading in READINGS {
            let mut doc = read(&source, reading);
            assert_eq!(material_of(&mut doc, material).color_bleed_scale, 7.0 / 100.0, "{what}, {reading:?}: the source");
            let mut back = read(&write(&doc), Reading::Ordinary);
            assert_eq!(record_of(&mut back, handle).raw_data, items, "{what}, {reading:?}");
        }
    }
}

/// A caller changes one value: it is in the file, beside the stored bits of the
/// others, and a value that the record did not have is added.
#[test]
fn a_materials_changed_value_moves_no_other() {
    let items = [&FOREIGN_ITEM[..], &real_item(460, 7.0), &real_item(461, 14.0)].concat();
    let (source, material, handle) = with_material(&items);
    for reading in READINGS {
        let mut doc = read(&source, reading);
        material_of(&mut doc, material).indirect_bump_scale = 0.5;
        material_of(&mut doc, material).luminance = 3.0;
        let mut back = read(&write(&doc), Reading::Ordinary);
        assert_eq!(material_of(&mut back, material).luminance, 3.0, "{reading:?}");
        let entries = &record_of(&mut back, handle).entries;
        let expected =
            [XRecordEntry::double(460, 7.0), XRecordEntry::double(461, 50.0), XRecordEntry::double(464, 3.0)];
        assert_eq!(entries[1..], expected, "{reading:?}");
    }
}

/// The least change of a factor is one, and of two items under one code it
/// lands in the one that is read.
#[test]
fn control_a_materials_least_change_and_one_under_a_code_twice_are_in_the_file() {
    let (source, material, handle) = with_material(&[&FOREIGN_ITEM[..], &real_item(460, 7.0)].concat());
    let mut doc = read(&source, Reading::Ordinary);
    let scale = &mut material_of(&mut doc, material).color_bleed_scale;
    *scale = f64::from_bits(scale.to_bits() + 1);
    let mut back = read(&write(&doc), Reading::Ordinary);
    let percentage = record_of(&mut back, handle).entries[1].value.as_double().expect("the percentage");
    assert_ne!(percentage.to_bits(), 7.0_f64.to_bits());

    let (source, material, _) = with_material(&[real_item(460, 50.0), real_item(460, 7.0)].concat());
    let mut doc = read(&source, Reading::Ordinary);
    material_of(&mut doc, material).color_bleed_scale = 0.25;
    let mut back = read(&write(&doc), Reading::Ordinary);
    assert_eq!(material_of(&mut back, material).color_bleed_scale, 0.25);
}

/// A caller changes the item in the record and not the material: the item goes
/// out as he left it, alone under its code or the last of two.
#[test]
fn a_changed_item_of_a_materials_record_is_in_the_file() {
    for before in [Vec::new(), real_item(460, 50.0)] {
        let (source, material, handle) = with_material(&[&before[..], &real_item(460, 7.0)].concat());
        for reading in READINGS {
            let mut doc = read(&source, reading);
            let last = record_of(&mut doc, handle).entries.last_mut().expect("the item");
            last.value = XRecordValue::Double(25.0);
            let mut back = read(&write(&doc), Reading::Ordinary);
            let expected = [&before[..], &real_item(460, 25.0)].concat();
            assert_eq!(record_of(&mut back, handle).raw_data, expected, "{reading:?}");
            assert_eq!(material_of(&mut back, material).color_bleed_scale, 0.25, "{reading:?}");
        }
    }
}

/// Before AC1021 a block's units are in its extended data, and the library
/// reads and writes them in every format. The reservation of handles answers
/// for the drawing as it does without them: whatever else it may refuse, it is
/// not the blocks of extended data.
#[test]
fn a_blocks_units_change_no_answer_of_the_reservation_of_handles() {
    for version in [AC1015, AC1018] {
        let reserves = |units: i16| {
            let mut doc = CadDocument::with_version(version);
            // These have extended data of their own in such a format.
            doc.objects.retain(|_, object| !matches!(object, ObjectType::MultiLeaderStyle(_) | ObjectType::VisualStyle(_)));
            let mut block = BlockRecord::new("Holder");
            let [record, begin, end] = [(); 3].map(|()| doc.allocate_handle());
            (block.handle, block.block_entity_handle, block.block_end_handle) = (record, begin, end);
            block.units = units;
            doc.block_records.add(block).unwrap();
            let mut doc = read_without_bytes(&write(&doc), Reading::Ordinary);
            assert_eq!(doc.block_records.get("Holder").expect("the block").units, units, "{version:?}");
            doc.try_reserve_handles(3).map(|range| range.len()).map_err(|error| error.to_string())
        };
        let without = reserves(0);
        assert!(!without.as_ref().is_err_and(|error| error.contains("eed_by_handle")), "{version:?}: {without:?}");
        assert_eq!(reserves(4), without, "{version:?}");
    }
}

#[test]
fn a_fonts_name_that_a_caller_takes_away_is_gone() {
    for version in FORMATS {
        let mut doc = CadDocument::with_version(version);
        let mut style = TextStyle::with_truetype("Holder", "Arial");
        style.handle = doc.allocate_handle();
        doc.text_styles.add(style).unwrap();
        let source = write(&doc);
        for reading in READINGS {
            let mut doc = read(&source, reading);
            let style = doc.text_styles.get_mut("Holder").expect("the style");
            assert_eq!(style.true_type_font, "Arial", "{version:?}, {reading:?}: the source");
            style.true_type_font.clear();
            let back = read(&write(&doc), Reading::Ordinary);
            assert_eq!(back.text_styles.get("Holder").expect("the style").true_type_font, "", "{version:?}, {reading:?}");
        }
    }
}
