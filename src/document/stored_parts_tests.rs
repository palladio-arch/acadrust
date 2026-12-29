//! What a document notes of the records it was read from, where no save is
//! needed to see it.

use super::*;
use crate::entities::{Insert, Line};
use crate::io::dwg::dwg_document_builder::DwgDocumentBuilder;
use crate::io::dwg::dwg_stream_readers::object_reader::DwgObjectReader;

const VERSION: DxfVersion = DxfVersion::AC1032;

fn line(handle: u64) -> EntityType {
    let mut line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
    line.common.handle = Handle::new(handle);
    EntityType::Line(line)
}

/// Build the records of a drawing with these entities into `document`.
fn build_into(document: &mut CadDocument, entities: Vec<EntityType>) {
    let mut source = CadDocument::with_version(VERSION);
    let mut block = BlockRecord::new("Block");
    block.handle = source.allocate_handle();
    block.block_entity_handle = source.allocate_handle();
    block.block_end_handle = source.allocate_handle();
    source.block_records.add(block).unwrap();
    for entity in entities {
        source.add_entity(entity).unwrap();
    }
    let (bytes, records, ..) = DwgObjectWriter::new(&source).unwrap().write();
    let places = records.into_iter().map(|(handle, place)| (handle, i64::from(place))).collect();
    let objects = DwgObjectReader::new(bytes, VERSION, places).unwrap();
    DwgDocumentBuilder::new(objects).build(document);
}

/// A caller changes an entity, puts its record back on it by hand, and builds
/// more records into the same document. The build decoded others: the changed
/// entity is not what its record says, and the untouched one still is.
#[test]
fn a_second_build_vouches_for_no_record_that_it_did_not_decode() {
    let [changed, untouched, added] = [0x8_1000, 0x8_2000, 0x8_3000].map(Handle::new);
    let mut document = CadDocument::with_version(VERSION);
    build_into(&mut document, vec![line(changed.value()), line(untouched.value())]);
    let is_as_read = |document: &CadDocument, handle: Handle| {
        document.is_as_read(document.get_entity(handle).expect("the entity is in the document"))
    };
    assert!(is_as_read(&document, changed) && is_as_read(&document, untouched), "after the first build");

    let record = document.get_entity(changed).unwrap().common().raw_record.clone();
    let entity = document.get_entity_mut(changed).unwrap();
    entity.common_mut().invisible = true;
    entity.common_mut().raw_record = record;
    assert!(!is_as_read(&document, changed), "a changed entity");

    build_into(&mut document, vec![line(added.value())]);
    assert!(is_as_read(&document, added), "one that the second build decoded");
    assert!(is_as_read(&document, untouched), "one that nobody changed");
    assert!(!is_as_read(&document, changed), "a changed entity after the second build");
}

/// A repair gives one object another handle. A block reference that names no
/// such object is not touched, also where it is unequal to its own copy by a
/// number that is no number.
#[test]
fn a_repair_leaves_an_entity_that_names_no_moved_object_as_it_was_read() {
    let handle = Handle::new(0x8_1000);
    let mut reference = Insert::new("Block", Vector3::new(1.0, 2.0, 0.0));
    reference.common.handle = handle;
    reference.rotation = f64::NAN;
    let mut document = CadDocument::with_version(VERSION);
    build_into(&mut document, vec![EntityType::Insert(reference)]);
    let place = |document: &CadDocument| std::ptr::from_ref(document.get_entity(handle).unwrap());
    let before = place(&document);

    let taken = document.header.acad_group_dict_handle;
    let mut clash = Layer::new("Clash");
    clash.handle = taken;
    document.layers.add(clash).unwrap();
    document.resolve_references();
    assert!(!document.objects.contains_key(&taken), "the object got another handle");
    assert_eq!(place(&document), before, "the entity was copied");
    assert!(document.is_as_read(document.get_entity(handle).unwrap()));
}
