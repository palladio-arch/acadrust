//! A caller shows another sheet of a drawing and touches nothing else.
//!
//! A drawing shows one of its sheets. The record of an entity on that sheet
//! says so by a number and names no owner; that of an entity on any other sheet
//! names the sheet. So when another sheet is shown, the records of the first
//! one's entities say the wrong thing and are made anew. A caller's act is why:
//! each keeps what its record states beside its values, and a corner or an end
//! marker what no field of it holds.
//!
//! Where the reading itself is why, an entity takes nothing, as before.

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/old_sequences.rs"]
mod old_sequences;

use acadrust::entities::Line;
use acadrust::objects::ObjectType;
use acadrust::tables::BlockRecord;
use acadrust::types::Color;
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};
use dwg_records::{assert_none, read, with_records, write, Reading, Records, FORMATS, READINGS};
use old_sequences::record_bits::{Record, StoredColor};
use old_sequences::*;

const LINE: u64 = 0x7_0070;
/// The three numbers of the line, and those of one that takes nothing: the
/// colour is neither new nor a caller's, so no index is chosen for it.
const STATED: (StoredColor, u16, u8) = (StoredColor::long(0xc20a_141e, 17), 2, 28);
const MADE_ANEW: (StoredColor, u16, u8) = (StoredColor::long(0xc20a_141e, 0), 0, 29);

fn numbers_of(records: &Records, handle: u64) -> (StoredColor, u16, u8) {
    let common = Record::of(records, handle).common;
    (common.color, common.invisibility, common.line_weight)
}

fn line() -> EntityType {
    let mut line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
    line.common.handle = Handle::new(LINE);
    line.common.color = Color::Rgb { r: 10, g: 20, b: 30 };
    EntityType::Line(line)
}

/// `file` with the numbers above in the line's record.
fn stating(file: &[u8]) -> Vec<u8> {
    let mut record = Record::of(&Records::of(file), LINE);
    (record.common.color, record.common.invisibility, record.common.line_weight) = STATED;
    let file = with_records(file, &[(LINE, record.encoded())]);
    assert_eq!(numbers_of(&Records::of(&file), LINE), STATED, "the source");
    file
}

/// The drawing with the line and all of its rows on the sheet that it shows,
/// and the block of its other sheet.
fn source_on_a_sheet(version: DxfVersion) -> (Vec<u8>, Handle) {
    let mut doc = read(&source(version), Reading::Stored);
    doc.add_entity(line()).expect("add");
    let mut rows: Vec<Vec<u64>> = SEQUENCES.iter().map(|row| row.records().collect()).collect();
    rows.push(vec![LINE]);
    on_the_shown_sheet(&stating(&write(&doc)), &rows)
}

type ShowSheet = (&'static str, fn(&mut CadDocument, Handle));

/// The ways of showing another sheet: the header names it, and the names of the
/// two blocks stay or change places. Which sheet is shown is the header's word.
const WAYS: [ShowSheet; 2] = [
    ("the header alone", |doc, other| doc.header.paper_space_block_handle = other),
    ("the header and the names", |doc, other| {
        doc.header.paper_space_block_handle = other;
        doc.block_records.rename("*Paper_Space", "*Paper_Space9").expect("rename");
        doc.block_records.rename("*Paper_Space0", "*Paper_Space").expect("rename");
        doc.block_records.rename("*Paper_Space9", "*Paper_Space0").expect("rename");
        assert_eq!(doc.block_records.get("*Paper_Space").expect("the shown sheet").handle, other);
    }),
];

/// Today each takes nothing: the line and every owner state 0 beside their
/// colour, a corner of the 2D polyline is on the polyline's layer and has no
/// transparency.
#[test]
fn what_stands_on_a_sheet_keeps_its_values_when_another_is_shown() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let (file, other) = source_on_a_sheet(version);
        let before = Records::of(&file);
        for reading in READINGS {
            let shown = read(&file, reading).header.paper_space_block_handle;
            assert_ne!(shown, other, "{version:?}: the drawing has two sheets");
            for (way, show) in WAYS {
                let what = format!("{version:?} {reading:?}, {way}");
                let saved = Saved::after(&file, &before, reading, |doc| show(doc, other));
                for owner in SEQUENCES.iter().map(|row| row.owner).chain([LINE]) {
                    let common = Record::of(&saved.written, owner).common;
                    assert_eq!((common.mode, common.owner), (0, shown.value()), "{what}: {owner:X} is where it was");
                }
                wrong.extend(saved.wrong_numbers(&format!("{what}: the line"), &[LINE]));
                for row in &SEQUENCES {
                    wrong.extend(saved.wrong_row(&format!("{what}: {}", row.what), row.owner, None));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The same drawing with the sheet left shown goes back by its bytes. This
/// passes today, and fails where a save takes the sheet for changed.
#[test]
fn control_what_stands_on_the_shown_sheet_goes_back_as_stored() {
    for version in FORMATS {
        let (file, _) = source_on_a_sheet(version);
        let before = Records::of(&file);
        for reading in READINGS {
            let written = Records::of(&write(&read(&file, reading)));
            for record in SEQUENCES.iter().flat_map(|row| row.records()).chain([LINE]) {
                let is_same = written.bytes(record) == before.bytes(record);
                assert!(is_same, "{version:?} {reading:?}: other bytes in {record:X}");
            }
        }
    }
}

/// A damaged drawing of three sheets: the second one lists the line, and the
/// line's record says that it is on the shown one, which is the first. The
/// beginning of a block of its own states the three numbers too.
struct Damaged {
    file: Vec<u8>,
    second: Handle,
    third: Handle,
    beginning: u64,
}

fn damaged(version: DxfVersion) -> Damaged {
    let mut doc = CadDocument::with_version(version);
    doc.header.handle_seed = 0x8_0000;
    let mut block = BlockRecord::new("Own block");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let beginning = block.block_entity_handle.value();
    doc.block_records.add(block).expect("a block");
    let [second, third] = ["Another sheet", "A third sheet"].map(|name| {
        let layout = doc.add_layout(name).expect("a sheet");
        let Some(ObjectType::Layout(layout)) = doc.objects.get(&layout) else { panic!("the sheet {name}") };
        layout.block_record
    });
    doc.add_entity_to_layout(line(), "Another sheet").expect("on the second sheet");
    let made = stating(&write(&doc));
    let records = Records::of(&made);
    let mut mark = Record::of(&records, beginning);
    (mark.common.color, mark.common.invisibility, mark.common.line_weight) = STATED;
    let stated = [(LINE, records.with_owner(LINE, 1, None)), (beginning, mark.encoded())];
    let file = with_records(&made, &stated);
    let held = Records::of(&file);
    assert_eq!([LINE, beginning].map(|record| numbers_of(&held, record)), [STATED; 2], "{version:?}: the source");
    for reading in READINGS {
        let doc = read(&file, reading);
        let common = doc.get_entity(Handle::new(LINE)).expect("the line").common();
        assert_eq!((common.owner_handle, common.entity_mode), (second, Some(1)), "{version:?} {reading:?}: as read");
        let shown = doc.header.paper_space_block_handle;
        assert!(shown != second && shown != third, "{version:?} {reading:?}: the first sheet is shown");
    }
    Damaged { file, second, third, beginning }
}

/// The numbers of something that takes nothing. The line weight's 28 stays in
/// the reading as stored by a way of its own, and says what 29 does.
fn taking_nothing(reading: Reading) -> (StoredColor, u16, u8) {
    let (color, invisibility, new_weight) = MADE_ANEW;
    (color, invisibility, if reading == Reading::Stored { 28 } else { new_weight })
}

/// The reading goes by the second sheet's list, so the line's record is made
/// anew without any act of a caller, and takes nothing. This passes today.
#[test]
fn control_a_line_that_the_reading_moves_to_another_sheet_takes_nothing() {
    for version in FORMATS {
        let Damaged { file, .. } = damaged(version);
        for reading in READINGS {
            let written = Records::of(&write(&read(&file, reading)));
            assert_eq!(numbers_of(&written, LINE), taking_nothing(reading), "{version:?} {reading:?}");
        }
    }
}

/// The same drawing, and the caller shows the third sheet. The line was never
/// on the sheet that was shown, whatever its record says, so the caller's act is
/// not why it is made anew. The beginning of a block of its own has nothing to do
/// with the sheets: it keeps the numbers that it states, with the act and
/// without. This fails where another sheet alone lets an entity take values.
#[test]
fn control_a_third_sheet_gives_nothing_to_what_was_not_on_the_shown_one() {
    for version in FORMATS {
        let Damaged { file, second, third, beginning } = damaged(version);
        for reading in READINGS {
            let what = format!("{version:?} {reading:?}");
            let mut doc = read(&file, reading);
            let untouched = Records::of(&write(&doc));
            doc.header.paper_space_block_handle = third;
            let saved = write(&doc);
            let shown = read(&saved, Reading::Ordinary).header.paper_space_block_handle;
            assert_eq!(shown, third, "{what}: the sheet that the saved drawing shows");
            let written = Records::of(&saved);
            let common = Record::of(&written, LINE).common;
            assert_eq!((common.mode, common.owner), (0, second.value()), "{what}: the line is on the second sheet");
            assert_eq!(numbers_of(&written, LINE), taking_nothing(reading), "{what}: the line");
            assert_eq!(numbers_of(&written, beginning), STATED, "{what}: the block's beginning");
            assert_eq!(numbers_of(&untouched, beginning), STATED, "{what}: the beginning without the act");
        }
    }
}
