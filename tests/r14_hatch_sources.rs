use acadrust::{
    entities::{Circle, Insert},
    tables::BlockRecord,
    xdata::{ExtendedDataRecord, XDataValue},
    CadDocument, DwgReader, DwgWriter, DxfVersion, EntityType, Handle, Vector3,
};
use std::io::Cursor;

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/record_bits.rs"]
mod record_bits;

fn source(valid: bool, null: bool) -> (CadDocument, Handle, Handle) {
    let (doc, hatch, boundary) = source_document(valid, null);
    (cycle(&doc), hatch, boundary)
}

fn source_document(valid: bool, null: bool) -> (CadDocument, Handle, Handle) {
    use XDataValue::{Integer16 as s, Integer32 as n, Point3D as p, Real as r};
    let mut d = CadDocument::with_version(DxfVersion::AC1018);
    let mut block = BlockRecord::new("*X1");
    block.handle = d.allocate_handle();
    d.block_records.add(block).unwrap();
    let boundary = d.add_entity(EntityType::Circle(Circle::new())).unwrap();
    let mut ins = Insert::new("*X1", Vector3::ZERO);
    let mut record = ExtendedDataRecord::new("ACAD");
    let link = if null {
        XDataValue::Handle(Handle::NULL)
    } else if valid {
        XDataValue::Handle(boundary)
    } else {
        s(1)
    };
    record.values = vec![
        XDataValue::String("R14_HATCH_DATA".into()),
        p(Vector3::UNIT_X),
        p(Vector3::UNIT_Y),
        p(Vector3::UNIT_Z),
        r(0.),
        p(Vector3::UNIT_Z),
        XDataValue::String("SOLID".into()),
        s(1),
        s(1),
        n(1),
        n(1),
        n(1),
        s(2),
        r(0.),
        r(0.),
        r(1.),
        r(0.),
        r(std::f64::consts::TAU),
        s(1),
        n(1),
        link,
        s(0),
        s(1),
        n(0),
    ];
    ins.common.extended_data.upsert_record(record);
    let h = d.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
    (d, h, boundary)
}
fn cycle(d: &CadDocument) -> CadDocument {
    let bytes = DwgWriter::write_to_vec(d).unwrap();
    DwgReader::from_stream(Cursor::new(bytes)).read().unwrap()
}
#[test]
fn a_promoted_hatch_boundary_keeps_its_colour_index_after_an_edit() {
    use dwg_records::{read, with_records, write, Reading, Records};
    use record_bits::{Record, StoredColor};

    let (doc, hatch, boundary) = source_document(true, false);
    let handle = boundary.value();
    let source = write(&doc);
    let mut record = Record::of(&Records::of(&source), handle);
    let color = StoredColor::long(0xc27a_7b7c, 251);
    record.common.color = color;
    let source = with_records(&source, &[(handle, record.encoded())]);

    let mut doc = read(&source, Reading::Ordinary);
    assert!(matches!(doc.get_entity(hatch), Some(EntityType::Hatch(_))));
    let Some(EntityType::Circle(boundary)) = doc.get_entity_mut(boundary) else {
        panic!("missing boundary circle");
    };
    assert!(boundary.common.reactors.contains(&hatch));
    boundary.radius = 2.0;
    let output = Records::of(&write(&doc));
    assert_eq!(Record::of(&output, handle).common.color, color);
}

#[test]
fn a_boundary_with_the_hatch_reactor_keeps_its_record_after_promotion() {
    use dwg_records::{read, with_records, write, Reading, Records};
    use record_bits::Record;

    let (doc, hatch, boundary) = source_document(true, false);
    let handle = boundary.value();
    let source = write(&doc);
    let mut record = Record::of(&Records::of(&source), handle);
    record.common.reactors.push(hatch.value());
    let source = with_records(&source, &[(handle, record.encoded())]);

    let doc = read(&source, Reading::Ordinary);
    assert!(matches!(doc.get_entity(hatch), Some(EntityType::Hatch(_))));
    let output = Records::of(&write(&doc));
    assert_eq!(output.bytes(handle), Records::of(&source).bytes(handle));
}

#[test]
fn preserve_loop_source_on_conversion_and_rewrite() {
    let (d, h, b) = source(true, false);
    for doc in [&d, &cycle(&d)] {
        let Some(EntityType::Hatch(hatch)) = doc.get_entity(h) else {
            panic!("expected hatch")
        };
        assert!(hatch.is_associative);
        assert_eq!(hatch.paths[0].boundary_handles, [b]);
    }
}
#[test]
fn leave_an_unrecognised_reference_on_the_insert() {
    let (d, h, _) = source(false, false);
    assert!(matches!(d.get_entity(h), Some(EntityType::Insert(_))));
}
#[test]
fn explicit_null_source_is_not_a_live_association() {
    let (d, h, _) = source(true, true);
    let Some(EntityType::Hatch(hatch)) = d.get_entity(h) else {
        panic!("expected hatch")
    };
    assert!(!hatch.is_associative);
    assert!(hatch.paths[0].boundary_handles.is_empty());
}
