//! Known and open: these three tests fail at the commit that brings the stored
//! records of a polyline, a mesh or a block reference back whole. They are
//! closed by a commit that follows it, and then pass. None of them is ignored,
//! so that none is forgotten.
//!
//! Such a row of records goes back by its bytes while each name it carries
//! leads to the record it led to when the drawing was read. In three cases
//! that question is not asked of the right name: a line type that shares its
//! name with another, the layer of the text inside a multiline attribute, and
//! a layer that is taken out while the row stands on the hidden record that
//! has its settings for one viewport. In each a caller changes a table alone,
//! and nobody changes the row.

#[path = "support/dwg_records.rs"]
mod dwg_records;

use acadrust::entities::{AttributeEntity, Insert, MText, MTextFlag, Polyline2D, Vertex2D};
use acadrust::tables::{BlockRecord, Layer, LineType};
use acadrust::types::Vector3;
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};
use dwg_records::{assert_none, read, read_without_bytes, write, Records, FORMATS, READINGS};

fn layer(doc: &mut CadDocument, name: &str) -> Handle {
    let mut layer = Layer::new(name);
    layer.handle = doc.allocate_handle();
    let handle = layer.handle;
    doc.layers.add(layer).unwrap();
    handle
}

/// A 2D polyline of two corners, with numbers for all of its records.
fn polyline(doc: &mut CadDocument, layer: &str, line_type: Option<(&str, Handle)>) -> [Handle; 4] {
    let row = [(); 4].map(|()| doc.allocate_handle());
    let mut polyline = Polyline2D::new();
    polyline.common.handle = row[0];
    polyline.common.layer = layer.into();
    if let Some((name, handle)) = line_type {
        polyline.common.linetype = name.into();
        polyline.common.linetype_handle = Some(handle);
    }
    for (handle, x) in [(row[1], 1.0), (row[2], 2.0)] {
        let mut corner = Vertex2D::new(Vector3::new(x, 0.0, 0.0));
        corner.handle = handle;
        polyline.vertices.push(corner);
    }
    polyline.seqend_handle = Some(row[3]);
    doc.add_entity(EntityType::Polyline2D(Box::new(polyline))).unwrap();
    row
}

/// Two line types have one name, and the polyline is in the second. That one
/// is renamed in place. Which of the two the polyline then means, its number
/// or its name says, and this test does not decide it: the row that nobody
/// changed and the same row made anew have to name the same one.
#[test]
fn open_a_row_names_the_same_line_type_by_its_bytes_and_made_anew() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let mut doc = CadDocument::with_version(version);
        let [first, second] = [(); 2].map(|()| {
            let mut line_type = LineType::new("Twice");
            line_type.handle = doc.allocate_handle();
            let handle = line_type.handle;
            doc.line_types.add_allow_duplicate(line_type);
            handle
        });
        let row = polyline(&mut doc, "0", Some(("Twice", second)));
        let file = write(&doc);
        let named = Records::of(&file).common(row[0].value()).linetype_handle;
        assert_eq!(named, second.value(), "{version:?}: the source names the second");
        for reading in READINGS {
            let [stored, anew] = [read(&file, reading), read_without_bytes(&file, reading)].map(|mut doc| {
                let found = doc.line_types.get("Twice").map(|line_type| line_type.handle);
                assert_eq!(found, Some(first), "{version:?} {reading:?}: the name leads to the first");
                let renamed = doc.line_types.iter_mut().find(|line_type| line_type.handle == second);
                renamed.expect("the second").name = "Renamed".into();
                doc.resync_table_keys();
                Records::of(&write(&doc))
            });
            let [stored, anew] =
                [stored, anew].map(|records| row.map(|record| records.common(record.value()).linetype_handle));
            if stored != anew {
                wrong.push(format!("{version:?} {reading:?}: {stored:X?} by the bytes, {anew:X?} made anew"));
            }
        }
    }
    assert_none(&wrong);
}

/// The text inside a multiline attribute has a layer of its own, by a number
/// that the reader passes over. So the number is read from the record: the
/// style of the attribute, the owner of the text, which is none, its layer.
fn layer_of_inner_text(records: &Records, attribute: Handle) -> u64 {
    let (_, mut bits) = records.drawn(attribute.value());
    let [_style, owner, layer] = [(); 3].map(|()| bits.read_handle());
    assert_eq!(owner, 0, "the text inside an attribute states no owner");
    layer
}

/// Layer "0" is renamed and made again, and only the text inside the attribute
/// is on it.
#[test]
fn open_the_text_inside_an_attribute_is_written_on_the_layer_made_again_under_its_name() {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    layer(&mut doc, "Outer");
    let mut block = BlockRecord::new("Tagged");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    doc.block_records.add(block).unwrap();
    let mut attribute = AttributeEntity::simple("TAG", "one\\Ptwo");
    attribute.common.handle = doc.allocate_handle();
    attribute.common.layer = "Outer".into();
    attribute.is_multiline = true;
    attribute.mtext_flag = MTextFlag::MultiLine;
    attribute.embedded_mtext = Some(Box::new(MText::with_value("one\\Ptwo", Vector3::ZERO)));
    let held = attribute.common.handle;
    let mut reference = Insert::new("Tagged", Vector3::ZERO);
    reference.common.layer = "Outer".into();
    reference.attributes.push(attribute);
    reference.seqend_handle = Some(doc.allocate_handle());
    doc.add_entity(EntityType::Insert(Box::new(reference))).unwrap();
    let zero = doc.layers.get("0").expect("layer 0").handle;
    let file = write(&doc);
    assert_eq!(layer_of_inner_text(&Records::of(&file), held), zero.value(), "the source");

    let mut wrong = Vec::new();
    for reading in READINGS {
        let mut doc = read(&file, reading);
        doc.layers.rename("0", "Zero before").unwrap();
        let made_again = layer(&mut doc, "0");
        let named = layer_of_inner_text(&Records::of(&write(&doc)), held);
        if named != made_again.value() {
            wrong.push(format!("{reading:?}: the text is on {named:X}, and layer 0 is {made_again}"));
        }
    }
    assert_none(&wrong);
}

/// The polyline stands on the hidden record that holds a layer's settings for
/// one viewport, and reads as on that layer. The layer is taken out. The
/// polyline then names no layer of the drawing, and is written on layer "0" as
/// every entity is whose layer is gone.
#[test]
fn open_a_row_on_a_hidden_layer_record_leaves_it_when_its_layer_is_taken_out() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let mut doc = CadDocument::with_version(version);
        layer(&mut doc, "Walls");
        let hidden = layer(&mut doc, "Walls @ 8");
        let row = polyline(&mut doc, "Walls @ 8", None);
        let file = write(&doc);
        for record in row {
            let named = Records::of(&file).common(record.value()).layer_handle;
            assert_eq!(named, hidden.value(), "{version:?}: the source is on the hidden record");
        }
        for reading in READINGS {
            let mut doc = read(&file, reading);
            let owner = doc.get_entity(row[0]).expect("polyline");
            assert_eq!(owner.common().layer, "Walls", "{version:?} {reading:?}: as it reads");
            doc.layers.remove("Walls").expect("the layer");
            let zero = doc.layers.get("0").expect("layer 0").handle.value();
            let written = Records::of(&write(&doc));
            let named = row.map(|record| written.common(record.value()).layer_handle);
            if named != [zero; 4] {
                wrong.push(format!("{version:?} {reading:?}: on {named:X?}, and layer 0 is {zero:X}"));
            }
        }
    }
    assert_none(&wrong);
}
