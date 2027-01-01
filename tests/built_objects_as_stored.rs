//! What a program leaves unset in an object it builds, a save fills in, so that
//! a CAD program draws the object and finds no fault in it. What the program
//! stated stays, and so does what a drawing stated that was read.

mod stored_records;

use acadrust::entities::{EntityType, Line};
use acadrust::nested_copy::NestedCopyMode;
use acadrust::tables::{BlockRecord, LineType, LineTypeElement};
use acadrust::types::DxfVersion::{
    self, AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
};
use acadrust::{CadDocument, DxfReader, DxfWriter};
use stored_records::*;

const FORMATS: [DxfVersion; 8] = [
    AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
];

fn dxf(document: &CadDocument) -> Vec<u8> {
    DxfWriter::new(document)
        .write_to_vec()
        .expect("write a DXF drawing")
}

fn read_dxf(file: Vec<u8>) -> CadDocument {
    DxfReader::from_reader(std::io::Cursor::new(file))
        .expect("open a DXF drawing")
        .read()
        .expect("read it")
}

/// The drawing as its DWG and as its DXF hold it.
fn written(document: &CadDocument) -> [(&'static str, CadDocument); 2] {
    [
        ("DWG", read(&write(document), Way::Stored)),
        ("DXF", read_dxf(dxf(document))),
    ]
}

// ── Line types ──────────────────────────────────────────────────────────────

/// A dash of 3, a gap of 1, a dot and a gap of 1.
fn pattern() -> Vec<LineTypeElement> {
    vec![
        LineTypeElement::dash(3.0),
        LineTypeElement::space(1.0),
        LineTypeElement::dot(),
        LineTypeElement::space(1.0),
    ]
}

fn line_type(name: &str) -> LineType {
    let mut made = LineType::new(name);
    pattern()
        .into_iter()
        .for_each(|element| made.add_element(element));
    made
}

fn length_of(document: &CadDocument, name: &str) -> f64 {
    document
        .line_types
        .get(name)
        .expect("the line type")
        .pattern_length
}

/// AutoCAD draws a line type of length 0 as an unbroken line, whatever dashes
/// it has.
#[test]
fn a_line_type_that_a_program_built_is_saved_with_its_length() {
    let mut faults = Vec::new();
    for version in FORMATS {
        let mut document = CadDocument::with_version(version);
        document.line_types.add(line_type("Added")).unwrap();
        document.line_types.add(LineType::new("Replaced")).unwrap();
        document.line_types.add_or_replace(line_type("Replaced"));
        document
            .line_types
            .add(LineType::new("Filled later"))
            .unwrap();
        document
            .line_types
            .get_mut("Filled later")
            .unwrap()
            .elements = pattern();
        document.line_types.add(line_type("Changed later")).unwrap();
        document
            .line_types
            .get_mut("Changed later")
            .unwrap()
            .elements[0]
            .length = 9.0;
        document
            .line_types
            .add(LineType {
                pattern_length: 7.5,
                ..line_type("Stated")
            })
            .unwrap();
        for (form, saved) in written(&document) {
            for (name, expected) in [
                ("Added", 5.0),
                ("Replaced", 5.0),
                ("Filled later", 5.0),
                ("Changed later", 11.0),
                ("Stated", 7.5),
                ("Continuous", 0.0),
            ] {
                let now = length_of(&saved, name);
                if now != expected {
                    faults.push(format!("{version:?} {form}: {name}: {now}, not {expected}"));
                }
            }
        }
    }
    assert_none(&faults);
}

/// A file with a line type whose length is 0 beside its dashes.
fn with_an_unbroken_line_type(version: DxfVersion) -> Vec<u8> {
    const MARK: f64 = 1234.5;
    let mut document = CadDocument::with_version(version);
    let handle = document.allocate_handle();
    document
        .line_types
        .add(LineType {
            handle,
            pattern_length: MARK,
            ..line_type("Unbroken")
        })
        .unwrap();
    let stored = Stored::open(&write(&document));
    let mut record = stored.record(handle.value());
    let mark = double(MARK);
    let at = record
        .bits
        .windows(mark.len())
        .position(|bits| bits == mark)
        .expect("the length in the record");
    record.replace(at..at + mark.len(), &double(0.0));
    stored.with_records(&[record])
}

/// Whoever stored a length of 0 has an unbroken line, and keeps it.
#[test]
fn a_line_type_that_was_read_without_a_length_stays_without_one() {
    let mut faults = Vec::new();
    for version in FORMATS {
        let source = with_an_unbroken_line_type(version);
        for way in WAYS {
            let mut document = read(&source, way);
            let mut hold = |what: &str, document: &CadDocument| {
                for (form, saved) in written(document) {
                    let now = length_of(&saved, "Unbroken");
                    // The one that came by DXF is read too.
                    let again = length_of(&read(&write(&saved), Way::Stored), "Unbroken");
                    if (now, again) != (0.0, 0.0) {
                        faults.push(format!(
                            "{version:?} {way:?}, {what}, {form}: {now}, then {again}"
                        ));
                    }
                }
            };
            hold("unchanged", &document);
            document.line_types.get_mut("Unbroken").unwrap().description = "another".into();
            hold("described anew", &document);
            document.version = if version == AC1032 { AC1018 } else { AC1032 };
            hold("in another format", &document);
        }
    }
    assert_none(&faults);
}

/// The library's own copies of such a line type are unbroken too: the row of an
/// attached drawing's line type, and that of an extracted entity's.
#[test]
fn a_copy_of_a_line_type_that_was_read_without_a_length_has_none() {
    let source = with_an_unbroken_line_type(AC1032);
    let unbroken = read(&source, Way::Stored)
        .line_types
        .get("Unbroken")
        .unwrap()
        .clone();
    let mut document = CadDocument::with_version(AC1032);
    let mut block = BlockRecord::new("X");
    block.flags.is_xref = true;
    block.xref_path = "./x.dwg".into();
    block.handle = document.allocate_handle();
    block.block_entity_handle = document.allocate_handle();
    block.block_end_handle = document.allocate_handle();
    document.block_records.add(block).unwrap();
    document.add_xref_linetype("X", &unbroken).unwrap();

    let mut document = read(&write(&document), Way::Ordinary);
    let mut line = Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0);
    line.common.linetype = "X|Unbroken".into();
    let names = document.nested_copy_symbol_names(NestedCopyMode::Insert);
    assert_eq!(
        document.localize_nested_copy_symbols(&mut [EntityType::Line(line)], &names),
        0
    );
    for (form, saved) in written(&document) {
        assert_eq!(
            length_of(&saved, "X|Unbroken"),
            0.0,
            "{form}: the row of the attached drawing"
        );
        assert_eq!(
            length_of(&saved, "Unbroken"),
            0.0,
            "{form}: the row of the copied line"
        );
    }
}

/// The DXF of release 12 has the field too.
#[test]
fn an_unbroken_line_type_stays_unbroken_in_a_dxf_of_release_12() {
    let mut document = read(&with_an_unbroken_line_type(AC1018), Way::Ordinary);
    document.line_types.add(line_type("Built")).unwrap();
    let file = DxfWriter::new(&document)
        .with_version(DxfVersion::AC1009)
        .write_to_vec()
        .unwrap();
    let saved = read_dxf(file);
    assert_eq!(
        (length_of(&saved, "UNBROKEN"), length_of(&saved, "BUILT")),
        (0.0, 5.0)
    );
}
