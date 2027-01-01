//! A DWG block record stores a flag that says its block holds attribute
//! definitions. These tests check that flag on layout blocks after the library
//! reads a drawing, writes it, and reads it back.

use std::{fmt::Display, io::Cursor};

use acadrust::entities::{AttributeDefinition, EntityType};
use acadrust::tables::BlockRecord;
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfVersion};

const MODEL_SPACE: &str = "*Model_Space";
const PAPER_SPACE: &str = "*Paper_Space";

fn has_attribute_flag(document: &CadDocument, name: &str) -> bool {
    document
        .block_records
        .get(name)
        .unwrap_or_else(|| panic!("block record {name} is missing"))
        .flags
        .has_attributes
}

fn roundtrip(document: &CadDocument) -> CadDocument {
    let bytes = DwgWriter::write_to_vec(document).expect("write DWG");
    DwgReader::from_stream(Cursor::new(bytes))
        .read()
        .expect("read written DWG")
}

fn assert_same_flag(before: &CadDocument, after: &CadDocument, name: &str, context: impl Display) {
    let stored = has_attribute_flag(before, name);
    let reopened = has_attribute_flag(after, name);
    assert_eq!(
        reopened, stored,
        "{context}: {name} attribute flag went from {stored} to {reopened}"
    );
}

fn assert_fixture_flag(name: &str, bytes: &[u8]) {
    let document = DwgReader::from_stream(Cursor::new(bytes))
        .read()
        .expect("read fixture DWG");
    assert!(
        has_attribute_flag(&document, MODEL_SPACE),
        "{name}: input {MODEL_SPACE} attribute flag must be set"
    );
    assert_same_flag(&document, &roundtrip(&document), MODEL_SPACE, name);
}

#[test]
fn annotative_2007_keeps_model_space_attribute_flag() {
    assert_fixture_flag(
        "annotative_2007.dwg",
        include_bytes!("fixtures/issue1583/annotative_2007.dwg"),
    );
}

#[test]
fn annotative_2018_keeps_model_space_attribute_flag() {
    assert_fixture_flag(
        "annotative_2018.dwg",
        include_bytes!("fixtures/issue177/annotative_2018.dwg"),
    );
}

#[test]
fn new_model_space_keeps_explicit_attribute_flag() {
    let mut document = CadDocument::new();
    document
        .block_records
        .get_mut(MODEL_SPACE)
        .expect("model space block record")
        .flags
        .has_attributes = true;
    assert_same_flag(&document, &roundtrip(&document), MODEL_SPACE, "new drawing");
}

#[test]
fn model_space_with_attribute_definition_does_not_gain_flag() {
    for version in [DxfVersion::AC1018, DxfVersion::AC1032] {
        let mut document = CadDocument::with_version(version);
        let attdef = AttributeDefinition::new("TAG".into(), "Prompt".into(), String::new());
        let handle = document
            .add_entity(EntityType::AttributeDefinition(Box::new(attdef)))
            .expect("add attribute definition to model space");
        let model = document
            .block_records
            .get(MODEL_SPACE)
            .expect("model space block record");
        assert!(!model.flags.has_attributes, "{version}: input flag");
        assert!(model.entity_handles.contains(&handle));

        let reopened = roundtrip(&document);
        assert!(
            reopened
                .model_space_entities()
                .any(|entity| matches!(entity, EntityType::AttributeDefinition(_))),
            "{version}: model space must still hold an attribute definition"
        );
        assert_same_flag(&document, &reopened, MODEL_SPACE, version);
    }
}

#[test]
fn non_layout_block_keeps_explicit_attribute_flag() {
    let mut document = CadDocument::new();
    let mut record = BlockRecord::new("Example");
    record.handle = document.allocate_handle();
    record.block_entity_handle = document.allocate_handle();
    record.block_end_handle = document.allocate_handle();
    record.flags.has_attributes = true;
    document.block_records.add(record).expect("add block record");

    assert_same_flag(&document, &roundtrip(&document), "Example", "new drawing");
}

#[test]
fn non_layout_block_with_attribute_definition_gains_flag() {
    let mut document = CadDocument::new();
    let mut record = BlockRecord::new("Example");
    record.handle = document.allocate_handle();
    record.block_entity_handle = document.allocate_handle();
    record.block_end_handle = document.allocate_handle();
    let mut attdef = EntityType::AttributeDefinition(Box::new(AttributeDefinition::new(
        "TAG".into(),
        "Prompt".into(),
        String::new(),
    )));
    attdef.common_mut().owner_handle = record.handle;
    document.block_records.add(record).expect("add block record");
    document
        .add_entity(attdef)
        .expect("add attribute definition");
    assert!(!has_attribute_flag(&document, "Example"), "input flag");
    assert_block_has_attribute_definition(&document, "Example");

    let reopened = roundtrip(&document);
    assert_block_has_attribute_definition(&reopened, "Example");
    assert!(
        has_attribute_flag(&reopened, "Example"),
        "ordinary block with an attribute definition must gain the flag"
    );
}

#[test]
fn paper_space_with_attribute_definition_does_not_gain_flag() {
    for version in [DxfVersion::AC1018, DxfVersion::AC1032] {
        let mut document = CadDocument::with_version(version);
        let attdef = AttributeDefinition::new("TAG".into(), "Prompt".into(), String::new());
        document
            .add_paper_space_entity(EntityType::AttributeDefinition(Box::new(attdef)))
            .expect("add attribute definition to paper space");
        assert!(
            !has_attribute_flag(&document, PAPER_SPACE),
            "{version}: input flag"
        );
        assert_block_has_attribute_definition(&document, PAPER_SPACE);

        let reopened = roundtrip(&document);
        assert_block_has_attribute_definition(&reopened, PAPER_SPACE);
        assert_same_flag(&document, &reopened, PAPER_SPACE, version);
    }
}

#[test]
fn new_paper_space_keeps_explicit_attribute_flag() {
    let mut document = CadDocument::new();
    document
        .block_records
        .get_mut(PAPER_SPACE)
        .expect("paper space block record")
        .flags
        .has_attributes = true;
    assert_same_flag(&document, &roundtrip(&document), PAPER_SPACE, "new drawing");
}

fn assert_block_has_attribute_definition(document: &CadDocument, name: &str) {
    assert!(
        document
            .entities_in_block(name)
            .any(|entity| matches!(entity, EntityType::AttributeDefinition(_))),
        "{name} must hold an attribute definition"
    );
}
