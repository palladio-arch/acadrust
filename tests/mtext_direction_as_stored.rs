//! The direction of a multiline text is a number from 1 to 5. Two of them, 2 and
//! 4, are not in the DXF reference; a drawing that states one keeps it.

mod stored_records;

use acadrust::entities::{DrawingDirection, EntityType, MText};
use acadrust::types::DxfVersion::{
    self, AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
};
use acadrust::types::Vector3;
use acadrust::{CadDocument, DxfReader, DxfWriter, Handle};
use stored_records::*;

const FORMATS: [DxfVersion; 8] = [
    AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
];

fn text(document: &mut CadDocument, handle: Handle) -> &mut MText {
    match document.get_entity_mut(handle) {
        Some(EntityType::MText(text)) => text,
        other => panic!("not a multiline text: {other:?}"),
    }
}

#[test]
fn a_direction_that_is_read_is_written_when_the_text_is_changed() {
    let mut faults = Vec::new();
    for version in FORMATS {
        let mut document = CadDocument::with_version(version);
        let made = MText::with_value("a note", Vector3::new(1.0, 2.0, 0.0));
        let handle = document
            .add_entity(EntityType::MText(Box::new(made)))
            .unwrap();
        let files =
            [DrawingDirection::LeftToRight, DrawingDirection::TopToBottom].map(|direction| {
                text(&mut document, handle).drawing_direction = direction;
                write(&document)
            });
        for direction in 1..=5 {
            let source = with_small_number(&files, handle, direction);
            for way in WAYS {
                let mut document = read(&source, way);
                text(&mut document, handle).height = 7.0;
                let mut in_dwg = read(&write(&document), Way::Stored);
                let dxf = DxfWriter::new(&document)
                    .write_to_vec()
                    .expect("write a DXF drawing");
                let mut in_dxf = DxfReader::from_reader(std::io::Cursor::new(dxf))
                    .unwrap()
                    .read()
                    .unwrap();
                let now = [&mut document, &mut in_dwg, &mut in_dxf]
                    .map(|document| text(document, handle).drawing_direction as i16);
                if now != [i16::from(direction); 3] {
                    faults.push(format!("{version:?} {way:?}: {direction} is {now:?} when read, in the DWG and in the DXF"));
                }
            }
        }
    }
    assert_none(&faults);
}
