//! What a caller takes away or changes is in the written drawing, and no byte
//! that was read for it comes back in its place: the items of an extension
//! record, a handle among them, and the name of a text style's font.

#[path = "support/dwg_records.rs"]
mod dwg_records;

use acadrust::objects::{ObjectType, XRecord, XRecordEntry, XRecordValue};
use acadrust::tables::TextStyle;
use acadrust::DxfVersion::{self, AC1012, AC1014, AC1015, AC1018, AC1032};
use acadrust::{CadDocument, Handle};
use dwg_records::{read, write, Reading, READINGS};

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
