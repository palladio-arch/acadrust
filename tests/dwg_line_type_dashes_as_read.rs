//! A dash of a line type stores a scale, a rotation, two offsets, a number and
//! flags beside its length also where it has no shape and no text, and some
//! programs store other values there than the usual. They draw nothing, but a
//! drawing read as it is stored gives them back, with the line type's alignment
//! and with what stands behind the texts in the area that holds them.

mod stored_records;

use acadrust::tables::{LineType, LineTypeComplexContent, LineTypeComplexData, LineTypeElement};
use acadrust::types::DxfVersion::{
    self, AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
};
use acadrust::{CadDocument, Handle};
use stored_records::*;

const FORMATS: [DxfVersion; 8] = [
    AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
];
const LENGTHS: [f64; 3] = [3.25, 4.25, 5.25];
const NAME: &str = "Marked";

fn place(bits: &[bool], sought: &[bool]) -> usize {
    bits.windows(sought.len())
        .position(|window| window == sought)
        .expect("a part of the record")
}

/// The bits from the alignment to the end of the area for the texts.
fn dashes(record: &Record, version: DxfVersion) -> &[bool] {
    let start = place(&record.bits, &double(LENGTHS[0])) - 16;
    let (text, before, size): (&[u8], usize, usize) = match version {
        // The first text stands behind a zero.
        AC1012 | AC1014 => (b"GAS\0", 1, 256),
        AC1015 | AC1018 => (b"GAS\0", 0, 256),
        _ => (b"G\0A\0S\0\0\0", 0, 512),
    };
    let area = place(&record.bits, &bits_of(text)) - 8 * before;
    &record.bits[start..area + 8 * size]
}

/// A drawing with a line type of three dashes that store unusual values and a
/// text, and the handle of that line type.
fn source(version: DxfVersion) -> (Vec<u8>, Handle) {
    let mut document = CadDocument::with_version(version);
    let mut made = LineType::new(NAME);
    made.handle = document.allocate_handle();
    LENGTHS
        .into_iter()
        .for_each(|length| made.add_element(LineTypeElement::dash(length)));
    made.add_element(LineTypeElement {
        complex: Some(LineTypeComplexData {
            content: LineTypeComplexContent::Text { text: "GAS".into() },
            style_handle: document.text_styles.get("Standard").unwrap().handle,
            scale: 0.1,
            ..Default::default()
        }),
        ..LineTypeElement::space(2.0)
    });
    let handle = made.handle;
    document.line_types.add(made).unwrap();
    let stored = Stored::open(&write(&document));
    let mut record = stored.record(handle.value());

    let raw = |value: f64| bits_of(&value.to_le_bytes());
    let values = |number, offsets: [f64; 2], scale, rotation, flags| {
        [
            short(number),
            raw(offsets[0]),
            raw(offsets[1]),
            double(scale),
            double(rotation),
            short(flags),
        ]
        .concat()
    };
    let usual = values(0, [0.0; 2], 1.0, 0.0, 0);
    let unusual = [
        values(0, [0.0; 2], 0.0, 0.0, 0),
        values(0, [0.5, 0.25], 2.0, 1.5, 0x109),
        values(7, [0.0; 2], 0.0, 0.0, 0),
    ];
    for (length, unusual) in LENGTHS.into_iter().zip(unusual) {
        let length = double(length);
        let start = place(&record.bits, &length) + length.len();
        assert_eq!(
            record.bits[start..start + usual.len()],
            usual,
            "{version:?}: a plain dash as the library writes it"
        );
        record.replace(start..start + usual.len(), &unusual);
    }
    let alignment = place(&record.bits, &double(LENGTHS[0])) - 16;
    record.replace(alignment..alignment + 8, &bits_of(b"B"));
    let area = dashes(&record, version);
    let behind = alignment + area.len() - 16;
    record.replace(behind..behind + 16, &bits_of(&[0xDE, 0xAD]));
    (stored.with_records(&[record]), handle)
}

/// Before AC1021 the texts are in the drawing's code page. A program that sets
/// another has them written in that one.
#[test]
fn a_text_says_the_same_after_a_change_of_the_code_page() {
    for version in [AC1012, AC1014, AC1015, AC1018] {
        let mut document = CadDocument::with_version(version);
        let mut made = LineType::new(NAME);
        made.handle = document.allocate_handle();
        made.add_element(LineTypeElement {
            complex: Some(LineTypeComplexData {
                content: LineTypeComplexContent::Text {
                    text: "Maß".into()
                },
                style_handle: document.text_styles.get("Standard").unwrap().handle,
                ..Default::default()
            }),
            ..LineTypeElement::dash(2.0)
        });
        document.line_types.add(made).unwrap();
        let mut document = read(&write(&document), Way::Stored);
        document.header.code_page = "ANSI_1251".into();
        let saved = read(&write(&document), Way::Ordinary);
        let complex = saved.line_types.get(NAME).unwrap().elements[0]
            .complex
            .as_ref();
        let text = complex.and_then(|complex| complex.text());
        assert_eq!(text, Some("Maß"), "{version:?}");
    }
}

#[test]
fn a_line_type_comes_back_with_all_that_its_dashes_store() {
    let mut faults = Vec::new();
    for version in FORMATS {
        let (file, handle) = source(version);
        let stated = Stored::open(&file).record(handle.value());
        let mut document = read(&file, Way::Stored);
        if Stored::open(&write(&document)).record(handle.value()) != stated {
            faults.push(format!("{version:?}: the record is another"));
        }
        let line_type = document.line_types.get_mut(NAME).expect("the line type");
        line_type.description = "another".into();
        let described = Stored::open(&write(&document)).record(handle.value());
        if dashes(&described, version) != dashes(&stated, version) {
            faults.push(format!(
                "{version:?}: with another description the dashes are others"
            ));
        }
        document
            .line_types
            .get_mut(NAME)
            .expect("the line type")
            .elements[0]
            .length = 9.0;
        let file = write(&document);
        let changed = read(&file, Way::Stored);
        let elements = &changed
            .line_types
            .get(NAME)
            .expect("the line type")
            .elements;
        assert_eq!(
            elements,
            &document.line_types.get(NAME).unwrap().elements,
            "{version:?}: a changed dash is saved"
        );
        // The two dashes behind it, and no more: what follows is the text's.
        let (stated, changed) = (stated.bits, Stored::open(&file).record(handle.value()).bits);
        let second = |bits: &[bool]| place(bits, &double(LENGTHS[1]));
        let size =
            place(&stated, &double(LENGTHS[2])) + double(LENGTHS[2]).len() - second(&stated) + 142;
        if stated[second(&stated)..][..size] != changed[second(&changed)..][..size] {
            faults.push(format!(
                "{version:?}: with one dash changed the others are others"
            ));
        }
    }
    assert_none(&faults);
}
