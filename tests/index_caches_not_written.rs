//! AutoCAD rebuilds the spatial and layer index caches: a DXF one is
//! discarded and a DWG spatial index without its acceleration data crashes it
//! (INDEXCTL=3), so neither writer writes them, nor the lists of objects that a
//! layer index names.
use acadrust::objects::{
    ClassObject, ClassObjectData, DataObject, DataObjectData, IdBuffer, LayerIndex,
    LayerIndexEntry, ObjectType, SpatialIndex,
};
use acadrust::types::DxfVersion;
use acadrust::xdata::{ExtendedData, ExtendedDataRecord};
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfReader, DxfWriter, Handle};
use std::io::Cursor;

fn caches(doc: &CadDocument) -> usize {
    doc.objects
        .values()
        .filter(|o| {
            matches!(
                o,
                ObjectType::ClassObject(ClassObject {
                    data: ClassObjectData::SpatialIndex(_),
                    ..
                }) | ObjectType::DataObject(DataObject {
                    data: DataObjectData::LayerIndex(_),
                    ..
                })
            )
        })
        .count()
}

/// A drawing holding a spatial index and a layer index; the layer index has
/// extended data of an application.
fn document_with_caches() -> CadDocument {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let model = doc.block_records.get("*Model_Space").unwrap().handle;
    let spatial = doc.allocate_handle();
    let layer = doc.allocate_handle();
    doc.objects.insert(
        spatial,
        ObjectType::ClassObject(ClassObject {
            handle: spatial,
            owner: model,
            data: ClassObjectData::SpatialIndex(SpatialIndex::default()),
            ..Default::default()
        }),
    );
    doc.objects.insert(
        layer,
        ObjectType::DataObject(DataObject {
            handle: layer,
            owner: model,
            data: DataObjectData::LayerIndex(LayerIndex::default()),
            ..Default::default()
        }),
    );
    let mut xdata = ExtendedData::new();
    xdata.add_record(ExtendedDataRecord::new("INDEX_CACHE_APP"));
    doc.object_xdata.insert(layer, xdata);
    assert_eq!(caches(&doc), 2);
    doc
}

#[test]
fn dxf_does_not_write_the_index_caches() {
    let doc = document_with_caches();
    let dxf = DxfWriter::new(&doc).write_to_vec().unwrap();
    let read = DxfReader::from_reader(Cursor::new(dxf))
        .unwrap()
        .read()
        .unwrap();
    assert_eq!(caches(&read), 0);
}

#[test]
fn dxf_extended_data_of_an_unwritten_cache_is_not_written() {
    let doc = document_with_caches();
    let dxf = String::from_utf8_lossy(&DxfWriter::new(&doc).write_to_vec().unwrap()).to_string();
    assert!(
        !dxf.contains("INDEX_CACHE_APP"),
        "the cache's extended data landed on another object"
    );
}

#[test]
fn dwg_does_not_write_the_index_caches() {
    let doc = document_with_caches();
    let dwg = DwgWriter::write_to_vec(&doc).unwrap();
    let read = DwgReader::from_stream(Cursor::new(dwg)).read().unwrap();
    assert_eq!(caches(&read), 0);
}

fn add_buffer(doc: &mut CadDocument, owner: Handle) -> Handle {
    let handle = doc.allocate_handle();
    let buffer = DataObject {
        handle,
        owner,
        data: DataObjectData::IdBuffer(IdBuffer::default()),
        ..Default::default()
    };
    doc.objects.insert(handle, ObjectType::DataObject(buffer));
    handle
}

#[test]
fn the_lists_of_a_layer_index_go_with_it() {
    for version in [
        DxfVersion::AC1012,
        DxfVersion::AC1014,
        DxfVersion::AC1015,
        DxfVersion::AC1018,
        DxfVersion::AC1021,
        DxfVersion::AC1024,
        DxfVersion::AC1027,
        DxfVersion::AC1032,
    ] {
        let mut doc = document_with_caches();
        doc.version = version;
        let index = doc
            .objects
            .iter()
            .find_map(|(handle, object)| match object {
                ObjectType::DataObject(object)
                    if matches!(object.data, DataObjectData::LayerIndex(_)) =>
                {
                    Some(*handle)
                }
                _ => None,
            });
        let index = index.unwrap();
        // As AutoCAD stores them: without an owner, and named by the index alone.
        let of_the_index = add_buffer(&mut doc, Handle::NULL);
        let of_nobody = add_buffer(&mut doc, Handle::NULL);
        let root = doc.header.named_objects_dict_handle;
        let of_another = add_buffer(&mut doc, root);
        doc.named_objects_dictionary_mut()
            .unwrap()
            .add_entry("BUFFER", of_another);
        let Some(ObjectType::DataObject(DataObject {
            data: DataObjectData::LayerIndex(data),
            ..
        })) = doc.objects.get_mut(&index)
        else {
            panic!("the layer index");
        };
        data.entries.push(LayerIndexEntry {
            layer_count: 1,
            name: "0".into(),
            id_buffer: of_the_index,
        });
        let dwg = DwgWriter::write_to_vec(&doc).unwrap();
        let mut saved = vec![(
            "DWG",
            DwgReader::from_stream(Cursor::new(dwg)).read().unwrap(),
        )];
        if version >= DxfVersion::AC1015 {
            let dxf = DxfWriter::new(&doc).write_to_vec().unwrap();
            saved.push((
                "DXF",
                DxfReader::from_reader(Cursor::new(dxf))
                    .unwrap()
                    .read()
                    .unwrap(),
            ));
        }
        for (form, saved) in saved {
            assert!(
                !saved.objects.contains_key(&of_the_index),
                "{version:?}, {form}: of the index"
            );
            assert!(
                saved.objects.contains_key(&of_nobody),
                "{version:?}, {form}: of no index"
            );
            assert!(
                saved.objects.contains_key(&of_another),
                "{version:?}, {form}: of another owner"
            );
        }
    }
}
