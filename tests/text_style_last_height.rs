//! A text style states the height that was last given to a text of it. A
//! drawing that is read and saved in the format it came in has that height as
//! it was, also where it is 0.
//!
//! The library's reader and writer both stand between the two files, so the
//! number is read here from the bits of each file's own record.

mod stored_records;

use std::ops::Range;

use acadrust::tables::TextStyle;
use acadrust::types::DxfVersion::{
    self, AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
};
use acadrust::{CadDocument, DxfWriter};
use stored_records::*;

const FORMATS: [DxfVersion; 8] = [AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032];
/// The two drawings of the repository with a text style whose last height is 0.
/// Another library made them.
const DRAWINGS: [&str; 2] = ["subentities-AC1015.dwg", "subentities-AC1032.dwg"];
/// What the library writes for a style that has no last height.
const USUAL: f64 = 2.5;

/// The place of the last height in the record of a text style.
fn place(version: DxfVersion, record: &Record) -> Range<usize> {
    let mut walk = record.own();
    if version < AC1021 {
        walk.text(); // its name
        walk.bit();
    }
    walk.short();
    if version < AC1021 {
        walk.bit();
    }
    walk.take(2); // a file of shapes, vertical
    walk.doubles(3); // height, width, slant
    walk.byte();
    let start = walk.at;
    walk.double();
    start..walk.at
}

/// Every text style of a file: its handle, and its last height in bits.
fn heights(file: &[u8]) -> Vec<(u64, Bits)> {
    let stored = Stored::open(file);
    let records = stored.records().into_iter().filter(|record| record.code == TEXT_STYLE);
    records.map(|record| (record.handle, record.bits[place(stored.version, &record)].to_vec())).collect()
}

fn height_of(file: &[u8], handle: u64) -> Bits {
    heights(file).into_iter().find(|entry| entry.0 == handle).expect("the text style").1
}

/// A drawing with a text style of its own that has this last height, and the
/// style's handle.
fn with_height(version: DxfVersion, height: f64) -> (Vec<u8>, u64) {
    let mut document = CadDocument::with_version(version);
    let mut style = TextStyle::new("Notes");
    style.handle = document.allocate_handle();
    let handle = style.handle.value();
    document.text_styles.add(style).unwrap();
    let mut file = write(&document);
    assert_eq!(height_of(&file, handle), double(USUAL), "{version:?}: the place of the last height");
    if double(height) != double(USUAL) {
        file = Stored::open(&file).with_changed(|record| {
            if record.handle == handle {
                record.replace(place(version, record), &double(height));
            }
        });
    }
    assert_eq!(height_of(&file, handle), double(height), "{version:?}: the source has it");
    (file, handle)
}

/// The last height comes back from a save in the format read, and the whole
/// record with it.
fn check(height: f64) {
    let mut faults = Vec::new();
    for version in FORMATS {
        let (source, handle) = with_height(version, height);
        for way in WAYS {
            let written = write(&read(&source, way));
            let now = height_of(&written, handle);
            if now != double(height) {
                faults.push(format!("{version:?} {way:?}: {height} became the bits {}", shown(&now)));
            } else if Stored::open(&written).record(handle) != Stored::open(&source).record(handle) {
                faults.push(format!("{version:?} {way:?}: the last height {height} is kept, and the record is another"));
            }
        }
    }
    assert_none(&faults);
}

#[test]
fn a_last_height_of_zero_is_written_as_read() {
    check(0.0);
}

/// The library's own text style stands in the table while the ordinary way
/// reads the records of a file, under a handle that a style of the file can have.
#[test]
fn a_last_height_of_zero_under_the_handle_of_the_librarys_own_style_is_written_as_read() {
    let mut faults = Vec::new();
    for version in FORMATS {
        let mut document = CadDocument::with_version(version);
        let own = document.text_styles.get("Standard").unwrap().handle;
        document.text_styles.get_mut("Standard").unwrap().handle = document.allocate_handle();
        let mut style = TextStyle::new("Notes");
        style.handle = own;
        document.text_styles.add(style).unwrap();
        let own = own.value();
        let source = Stored::open(&write(&document)).with_changed(|record| {
            if record.handle == own {
                record.replace(place(version, record), &double(0.0));
            }
        });
        assert_eq!(height_of(&source, own), double(0.0), "{version:?}: the source has it");
        for way in WAYS {
            let now = height_of(&write(&read(&source, way)), own);
            if now != double(0.0) {
                faults.push(format!("{version:?} {way:?}: 0 became the bits {}", shown(&now)));
            }
        }
    }
    assert_none(&faults);
}

/// The short form of 0 has no sign, so a negative one is stored whole.
#[test]
fn a_last_height_of_negative_zero_is_written_as_read() {
    let stored = [vec![false; 2], bits_of(&(-0.0_f64).to_le_bytes())].concat();
    let mut faults = Vec::new();
    for version in FORMATS {
        let (file, handle) = with_height(version, 0.0);
        let source = Stored::open(&file).with_changed(|record| {
            if record.handle == handle {
                record.replace(place(version, record), &stored);
            }
        });
        assert_eq!(height_of(&source, handle), stored, "{version:?}: the source has it");
        for way in WAYS {
            let now = height_of(&write(&read(&source, way)), handle);
            if now != stored {
                faults.push(format!("{version:?} {way:?}: -0 became the bits {}", shown(&now)));
            }
        }
    }
    assert_none(&faults);
}

/// Nobody can say what it means, and it was read.
#[test]
fn a_last_height_below_zero_is_written_as_read() {
    check(-1.5);
}

#[test]
fn the_last_heights_of_two_drawings_of_the_repository_are_written_as_read() {
    let mut faults = Vec::new();
    for name in DRAWINGS {
        let source = std::fs::read(format!("tests/fixtures/subentity-data/{name}")).unwrap();
        let stated = heights(&source);
        assert!(stated.iter().any(|(_, height)| *height == double(0.0)), "{name}: a last height of 0");
        for way in WAYS {
            let written = write(&read(&source, way));
            for (handle, height) in &stated {
                let now = height_of(&written, *handle);
                if now != *height {
                    faults.push(format!("{name} {way:?}: style {handle:X}: {} became {}", shown(height), shown(&now)));
                }
            }
        }
    }
    assert_none(&faults);
}

/// One of its own, the usual one and one that takes two bits stay as they are.
#[test]
fn control_a_last_height_above_zero_is_written_as_read() {
    for height in [3.75, USUAL + 0.5, 1.0] {
        check(height);
    }
}

#[test]
fn control_a_last_height_that_a_caller_gives_is_written() {
    for version in FORMATS {
        for before in [0.0, 3.75] {
            let (source, handle) = with_height(version, before);
            for way in WAYS {
                let mut document = read(&source, way);
                document.text_styles.get_mut("Notes").unwrap().last_height = 4.25;
                assert_eq!(height_of(&write(&document), handle), double(4.25), "{version:?} {way:?}, {before} before");
            }
        }
    }
}

/// A style that a caller adds has the usual last height, where he gives none and
/// where he gives 0, in a new drawing and beside a style that was read with 0.
#[test]
fn control_a_new_text_style_has_the_usual_last_height() {
    for version in FORMATS {
        let (source, _) = with_height(version, 0.0);
        let documents = [CadDocument::with_version(version), read(&source, Way::Stored), read(&source, Way::Ordinary)];
        for (at, mut document) in documents.into_iter().enumerate() {
            let handles = [None, Some(0.0)].map(|height| {
                let mut style = TextStyle::new(format!("Added {height:?}"));
                style.handle = document.allocate_handle();
                style.last_height = height.unwrap_or(style.last_height);
                let handle = style.handle.value();
                document.text_styles.add(style).unwrap();
                handle
            });
            let written = write(&document);
            for handle in handles {
                assert_eq!(height_of(&written, handle), double(USUAL), "{version:?}, document {at}, style {handle:X}");
            }
        }
    }
}

#[test]
fn control_a_save_in_another_format_and_a_dxf_have_the_usual_last_height() {
    for version in FORMATS {
        let (source, handle) = with_height(version, 0.0);
        let (usual, _) = with_height(version, USUAL);
        for way in WAYS {
            for target in FORMATS.into_iter().filter(|&target| target != version) {
                let written = saved_as(&source, way, target);
                assert_eq!(height_of(&written, handle), double(USUAL), "{version:?} {way:?} as {target:?}");
            }
            let dxf = |file: &[u8]| DxfWriter::new(&read(file, way)).write_to_vec().expect("write a DXF");
            assert!(dxf(&source) == dxf(&usual), "{version:?} {way:?} as DXF");
        }
    }
}
