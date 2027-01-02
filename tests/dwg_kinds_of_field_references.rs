//! A reference says whether its record owns what it names and whether that has to
//! be there. A field only names the objects it measures, and the table that shows
//! fields owns them.

mod stored_records;

use acadrust::classes::DxfClass;
use acadrust::entities::{EntityType, Line, Table};
use acadrust::objects::{Field, ObjectType};
use acadrust::types::DxfVersion::{AC1018, AC1021, AC1024, AC1027, AC1032};
use acadrust::types::Vector3;
use acadrust::{CadDocument, Handle};
use stored_records::*;

const HARD_OWNER: u8 = 3;
const SOFT_POINTER: u8 = 4;

fn in_named_objects(document: &mut CadDocument, name: &str) -> (Handle, Handle) {
    let handle = document.allocate_handle();
    let dictionary = document.named_objects_dictionary_mut().unwrap();
    dictionary.add_entry(name, handle);
    (handle, document.header.named_objects_dict_handle)
}

/// The kinds of the record's references to an object.
fn kinds(file: &[u8], record: Handle, named: Handle) -> Vec<u8> {
    let record = Stored::open(file).record(record.value());
    record
        .places_of_references()
        .iter()
        .map(|place| Walk::new(&record.bits, place.start).handle())
        .filter(|(_, handle)| *handle == named.value())
        .map(|(kind, _)| kind)
        .collect()
}

#[test]
fn a_field_names_the_objects_it_measures_and_owns_its_children() {
    for version in [AC1018, AC1021, AC1024, AC1027, AC1032] {
        let mut document = CadDocument::with_version(version);
        // A new drawing does not list the class.
        document
            .classes
            .add_or_update(DxfClass::new("FIELD", "AcDbField"));
        let line = Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        let line = document.add_entity(EntityType::Line(line)).unwrap();
        let (handle, owner) = in_named_objects(&mut document, "MEASURES");
        let child = document.allocate_handle();
        let inner = Field {
            handle: child,
            owner: handle,
            ..Default::default()
        };
        let outer = Field {
            handle,
            owner,
            child_fields: vec![child],
            referenced_objects: vec![line],
            ..Default::default()
        };
        for field in [inner, outer] {
            let object = ObjectType::Field(Box::new(field));
            document.objects.insert(object.intrinsic_handle(), object);
        }
        let file = write(&document);
        assert_eq!(kinds(&file, handle, line), [SOFT_POINTER], "{version:?}");
        assert_eq!(kinds(&file, handle, child), [HARD_OWNER], "{version:?}");
    }
}

#[test]
fn a_tables_content_owns_its_fields() {
    for version in [AC1024, AC1027, AC1032] {
        let mut document = CadDocument::with_version(version);
        let (handle, owner) = in_named_objects(&mut document, "CONTENT");
        let field = document.allocate_handle();
        let shown = Field {
            handle: field,
            owner: handle,
            ..Default::default()
        };
        let mut content = Table::new(Vector3::ZERO, 1, 1);
        content.common.handle = handle;
        content.common.owner_handle = owner;
        content.field_handles.push(field);
        for object in [
            ObjectType::Field(Box::new(shown)),
            ObjectType::TableContent(Box::new(content)),
        ] {
            document.objects.insert(object.intrinsic_handle(), object);
        }
        let file = write(&document);
        assert_eq!(kinds(&file, handle, field), [HARD_OWNER], "{version:?}");
    }
}
