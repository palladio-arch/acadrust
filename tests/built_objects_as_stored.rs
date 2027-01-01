//! What a program leaves unset in an object it builds, a save fills in, so that
//! a CAD program draws the object and finds no fault in it: the length of a line
//! type's pattern, the kind of a leader's annotation and the text style of a
//! dimension's text. What the program stated stays, and so does what a drawing
//! stated that was read.

mod stored_records;

use acadrust::entities::{
    Dimension, DimensionLinear, EntityType, Insert, Leader, LeaderCreationType, Line, MText,
    Tolerance,
};
use acadrust::nested_copy::NestedCopyMode;
use acadrust::tables::{BlockRecord, DimStyle, LineType, LineTypeElement, TextStyle};
use acadrust::types::DxfVersion::{
    self, AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
};
use acadrust::types::{Color, Vector3};
use acadrust::{CadDocument, DxfReader, DxfWriter, Handle};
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

// ── Leaders ─────────────────────────────────────────────────────────────────

fn leader() -> Leader {
    Leader::two_point(Vector3::ZERO, Vector3::new(4.0, 3.0, 0.0))
}

fn add_leader(document: &mut CadDocument, leader: Leader) -> Handle {
    document
        .add_entity(EntityType::Leader(Box::new(leader)))
        .unwrap()
}

fn annotation_of(document: &CadDocument, handle: Handle) -> LeaderCreationType {
    match document.get_entity(handle) {
        Some(EntityType::Leader(leader)) => leader.creation_type,
        other => panic!("not a leader: {other:?}"),
    }
}

/// A text, a tolerance and a block reference.
fn annotations(document: &mut CadDocument) -> [(Handle, LeaderCreationType); 3] {
    let mut block = BlockRecord::new("Balloon");
    block.handle = document.allocate_handle();
    block.block_entity_handle = document.allocate_handle();
    block.block_end_handle = document.allocate_handle();
    document.block_records.add(block).unwrap();
    let at = Vector3::new(4.0, 3.0, 0.0);
    [
        (
            EntityType::MText(Box::new(MText::with_value("a note", at))),
            LeaderCreationType::WithText,
        ),
        (
            EntityType::Tolerance(Box::new(Tolerance::with_text(at, "{\\Fgdt;p}%%v0.5"))),
            LeaderCreationType::WithTolerance,
        ),
        (
            EntityType::Insert(Box::new(Insert::new("Balloon", at))),
            LeaderCreationType::WithBlock,
        ),
    ]
    .map(|(entity, kind)| (document.add_entity(entity).unwrap(), kind))
}

/// AutoCAD's audit counts a leader as damaged that says it has a text and names
/// none.
#[test]
fn a_leader_that_a_program_built_is_saved_with_the_kind_of_annotation_it_has() {
    let mut faults = Vec::new();
    for version in FORMATS {
        let mut document = CadDocument::with_version(version);
        let mut expected = vec![(
            add_leader(&mut document, leader()),
            LeaderCreationType::NoAnnotation,
        )];
        for (annotation, kind) in annotations(&mut document) {
            expected.push((
                add_leader(&mut document, leader().with_annotation(annotation)),
                kind,
            ));
            // One that is given its annotation where it stands.
            let later = add_leader(&mut document, leader());
            let Some(EntityType::Leader(leader)) = document.get_entity_mut(later) else {
                panic!("the leader");
            };
            leader.annotation_handle = annotation;
            expected.push((later, kind));
        }
        let stated = leader().with_creation_type(LeaderCreationType::WithText);
        expected.push((
            add_leader(&mut document, stated),
            LeaderCreationType::WithText,
        ));
        for (form, saved) in written(&document) {
            for &(handle, kind) in &expected {
                let now = annotation_of(&saved, handle);
                if now != kind {
                    faults.push(format!(
                        "{version:?} {form}: {handle:?}: {now:?}, not {kind:?}"
                    ));
                }
            }
        }
    }
    assert_none(&faults);
}

/// The DXF with no annotation stated in the one leader that says it has a block.
fn unsaid_in_dxf(file: &[u8]) -> Vec<u8> {
    const KIND: &str = " 73\r\n     2\r\n";
    let (before, leaders) = std::str::from_utf8(file)
        .unwrap()
        .split_once("\r\nLEADER\r\n")
        .expect("the leaders");
    assert_eq!(
        leaders.matches(KIND).count(),
        1,
        "the kind that the leader states"
    );
    [
        before,
        "\r\nLEADER\r\n",
        &leaders.replace(KIND, " 73\r\n     3\r\n"),
    ]
    .concat()
    .into_bytes()
}

/// A drawing can state what does not fit: a text that is gone, or none beside
/// one that is there. Both stay in a leader that is written anew.
#[test]
fn a_leader_that_was_read_keeps_the_kind_of_annotation_it_states() {
    let mut faults = Vec::new();
    for version in FORMATS {
        let mut document = CadDocument::with_version(version);
        let text_gone = add_leader(
            &mut document,
            leader().with_creation_type(LeaderCreationType::WithText),
        );
        let (text, _) = annotations(&mut document)[0];
        let unsaid = add_leader(&mut document, leader().with_annotation(text));
        let mut states = |kind| {
            let Some(EntityType::Leader(leader)) = document.get_entity_mut(unsaid) else {
                panic!("the leader");
            };
            leader.creation_type = kind;
            write(&document)
        };
        let files = [
            states(LeaderCreationType::WithTolerance),
            states(LeaderCreationType::WithBlock),
        ];
        let source = with_small_number(&files, unsaid, LeaderCreationType::NoAnnotation as u8);
        for way in WAYS {
            let mut document = read(&source, way);
            for handle in [text_gone, unsaid] {
                document
                    .get_entity_mut(handle)
                    .expect("the leader")
                    .common_mut()
                    .color = Color::Index(3);
            }
            let saved = read(&write(&document), Way::Stored);
            let now = [text_gone, unsaid].map(|handle| annotation_of(&saved, handle));
            if now
                != [
                    LeaderCreationType::WithText,
                    LeaderCreationType::NoAnnotation,
                ]
            {
                faults.push(format!("{version:?} {way:?}: {now:?}"));
            }
        }
        for (form, saved) in written(&read_dxf(unsaid_in_dxf(&dxf(&document)))) {
            let now = [text_gone, unsaid].map(|handle| annotation_of(&saved, handle));
            if now
                != [
                    LeaderCreationType::WithText,
                    LeaderCreationType::NoAnnotation,
                ]
            {
                faults.push(format!("{version:?} from a DXF to a {form}: {now:?}"));
            }
        }
    }
    assert_none(&faults);
}

// ── The text of a dimension ─────────────────────────────────────────────────

/// A text whose style is not in the drawing is stored with an empty reference,
/// which AutoCAD's audit counts as damage.
#[test]
fn the_text_of_a_dimension_taken_apart_names_a_text_style_of_the_drawing() {
    const HARD_POINTER: u8 = 5;
    let mut faults = Vec::new();
    for version in FORMATS {
        let mut document = CadDocument::with_version(version);
        let mut notes = TextStyle::new("Notes");
        notes.handle = document.allocate_handle();
        let notes_handle = notes.handle;
        document.text_styles.add(notes).unwrap();
        let standard = document.text_styles.get("Standard").unwrap().handle;
        document
            .dim_styles
            .add(DimStyle {
                dimtxsty: String::new(),
                ..DimStyle::new("Without a text style")
            })
            .unwrap();
        document
            .dim_styles
            .add(DimStyle {
                dimtxsty: "Notes".into(),
                dimtxsty_handle: notes_handle,
                ..DimStyle::new("With one")
            })
            .unwrap();
        let dimension = |style: &str| {
            let mut made = DimensionLinear::new(Vector3::ZERO, Vector3::new(8.0, 0.0, 0.0));
            made.definition_point = Vector3::new(8.0, 3.0, 0.0);
            made.base.style_name = style.into();
            EntityType::Dimension(Box::new(Dimension::Linear(made)))
        };
        let taken_apart = [
            (
                "without the drawing",
                dimension("With one").explode(),
                standard,
            ),
            (
                "a style without a text style",
                document.explode_entity(&dimension("Without a text style")),
                standard,
            ),
            (
                "a style that is not there",
                document.explode_entity(&dimension("Gone")),
                standard,
            ),
            (
                "a style with a text style",
                document.explode_entity(&dimension("With one")),
                notes_handle,
            ),
        ];
        let texts = taken_apart.map(|(what, parts, style)| {
            let text = parts
                .into_iter()
                .find(|part| matches!(part, EntityType::MText(_)))
                .expect("the text");
            (what, document.add_entity(text).unwrap(), style)
        });
        let stored = Stored::open(&write(&document));
        for (what, text, style) in texts {
            let record = stored.record(text.value());
            let references = record.places_of_references();
            let named = (HARD_POINTER, style.value());
            if !references
                .iter()
                .any(|place| Walk::new(&record.bits, place.start).handle() == named)
            {
                faults.push(format!(
                    "{version:?}: {what}: the text does not name {style:?}"
                ));
            }
        }
    }
    assert_none(&faults);
}
