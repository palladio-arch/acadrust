//! A block that AutoCAD left without a name keeps that in a drawing which is
//! read as it is stored and saved in the format it was read in.
//!
//! When a dynamic block is saved down to an older format its record is called
//! `*U`, is marked as unnamed, and has its true name in extended data of the
//! application AcDbDynamicBlockTrueName. The ordinary reading gives the block
//! that name and takes the mark away, on purpose: a caller then finds it by the
//! name its author gave it. A drawing that is read as it is stored has to come
//! back with the name and the mark that stand in it.
//!
//! Each test holds the saved file by the block's own record and the one at its
//! begin, in each format from AC1015 on. The tests whose name begins with
//! `control` hold what the reading as stored leaves as it is: the ordinary
//! reading, other blocks, and a caller's own name.

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/own_bits.rs"]
mod own_bits;

use acadrust::entities::{Insert, Line};
use acadrust::io::dwg::dwg_stream_readers::object_reader::entities::read_insert;
use acadrust::io::dwg::DwgVersion;
use acadrust::tables::AppId;
use acadrust::types::Vector3;
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};
use dwg_records::{assert_none, read, write, Reading, Records, FORMATS, READINGS};
use own_bits::{add_block, begin_name, block_header, block_of};

const APPLICATION: &str = "AcDbDynamicBlockTrueName";
const TRUE_NAME: &str = "Door";

fn formats() -> impl Iterator<Item = DxfVersion> {
    [DxfVersion::AC1015].into_iter().chain(FORMATS)
}

fn true_name(name: &str) -> ExtendedDataRecord {
    let mut data = ExtendedDataRecord::new(APPLICATION);
    data.add_value(XDataValue::String(name.into()));
    data
}

/// A drawing with these blocks, in this order in the list, each with a line, a
/// reference to it and the true name that is given.
struct Source {
    file: Vec<u8>,
    blocks: Vec<Handle>,
    references: Vec<Handle>,
}

fn source(version: DxfVersion, blocks: &[(&str, Option<&str>)]) -> Source {
    let mut doc = CadDocument::with_version(version);
    let mut application = AppId::new(APPLICATION);
    application.handle = doc.allocate_handle();
    doc.app_ids.add(application).unwrap();
    let (mut made, mut references) = (Vec::new(), Vec::new());
    for (name, hidden) in blocks {
        let block = add_block(&mut doc, name);
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 5.0, 5.0, 0.0);
        line.common.owner_handle = block;
        doc.add_entity(EntityType::Line(line)).unwrap();
        references.push(doc.add_entity(EntityType::Insert(Box::new(Insert::new(*name, Vector3::ZERO)))).unwrap());
        if let Some(hidden) = hidden {
            doc.set_object_xdata_record(block, true_name(hidden));
        }
        made.push(block);
    }
    let file = write(&doc);
    for ((name, hidden), block) in blocks.iter().zip(&made) {
        let said = said(&file, *block);
        let is_unnamed = name.starts_with('*');
        let stored = if is_unnamed { "*U" } else { *name };
        assert_eq!((said.name.as_str(), said.is_unnamed, said.begin.as_str()), (stored, is_unnamed, *name), "{version:?}");
        assert_eq!(said.data.len(), usize::from(hidden.is_some()), "{version:?}: {name}: the source");
    }
    Source { file, blocks: made, references }
}

/// What a file says of a block.
#[derive(Debug, PartialEq)]
struct Said {
    name: String,
    is_unnamed: bool,
    begin: String,
    /// The extended data as its bytes.
    data: Vec<(u64, Vec<u8>)>,
}

fn said(file: &[u8], block: Handle) -> Said {
    let (common, header) = block_header(file, block);
    Said {
        name: header.name,
        is_unnamed: header.anonymous,
        begin: begin_name(&Records::of(file), header.block_entity_handle),
        data: common.common.eed_raw,
    }
}

/// The name that the document has for a block, and whether it is marked as
/// unnamed; the reference to it is by that name.
fn known_as(doc: &CadDocument, source: &Source, at: usize) -> (String, bool) {
    let block = block_of(doc, source.blocks[at]);
    match doc.get_entity(source.references[at]) {
        Some(EntityType::Insert(insert)) => assert_eq!(insert.block_name, block.name, "the reference and its block"),
        other => panic!("{other:?}"),
    }
    assert_eq!(doc.block_records.get(&block.name).map(|found| found.handle), Some(block.handle), "{}", block.name);
    (block.name.clone(), block.flags.anonymous)
}

fn hidden_name(doc: &CadDocument, block: Handle) -> Option<XDataValue> {
    doc.object_xdata(block)?.get_record(APPLICATION)?.values.first().cloned()
}

fn block_named_by(file: &[u8], reference: Handle) -> u64 {
    let records = Records::of(file);
    let version = DwgVersion::from_dxf_version(records.version).expect("format");
    read_insert(&mut records.drawn(reference.value()).1, version).block_handle
}

/// The block's name in the document, its mark, its hidden name, and after a
/// save its own record and its begin.
#[test]
fn an_unnamed_block_with_a_true_name_comes_back_as_stored() {
    let mut wrong = Vec::new();
    for version in formats() {
        let source = source(version, &[("Before", None), ("*U1", Some(TRUE_NAME)), ("After", None)]);
        let doc = read(&source.file, Reading::Stored);
        let block = source.blocks[1];
        // The number is the block's place in the list, as a reader counts it.
        let known = known_as(&doc, &source, 1);
        if known != ("*U1".to_owned(), true) {
            wrong.push(format!("{version:?}: the document has the name and the mark {known:?}"));
        }
        assert_eq!(hidden_name(&doc, block), Some(XDataValue::String(TRUE_NAME.into())), "{version:?}: the hidden name");
        let file = write(&doc);
        let (had, has) = (said(&source.file, block), said(&file, block));
        if had != has {
            wrong.push(format!("{version:?}: the saved file says {has:?}, not {had:?}"));
        }
        let [before, after] = [&source.file, &file].map(|file| Records::of(file).bytes(block.value()).to_vec());
        if before != after {
            wrong.push(format!("{version:?}: the block's record is another"));
        }
        assert_eq!(block_named_by(&file, source.references[1]), block.value(), "{version:?}: the reference");
    }
    assert_none(&wrong);
}

/// Several blocks can have the same true name: copies of one dynamic block. The
/// ordinary reading gives it to the first of them alone.
#[test]
fn unnamed_blocks_with_the_same_true_name_come_back_as_stored() {
    let mut wrong = Vec::new();
    for version in formats() {
        let source = source(version, &[("*U0", Some(TRUE_NAME)), ("*U1", Some(TRUE_NAME)), ("*U2", Some("Window"))]);
        let doc = read(&source.file, Reading::Stored);
        let file = write(&doc);
        for (at, name) in ["*U0", "*U1", "*U2"].into_iter().enumerate() {
            let known = known_as(&doc, &source, at);
            let (had, has) = (said(&source.file, source.blocks[at]), said(&file, source.blocks[at]));
            if known != (name.to_owned(), true) || had != has {
                wrong.push(format!("{version:?}: {name} is {known:?} in the document, and the file says {has:?}"));
            }
        }
    }
    assert_none(&wrong);
}

// ── What stays as it is ─────────────────────────────────────────────────────

/// The true name is for the callers of the ordinary reading.
#[test]
fn control_an_ordinary_reading_gives_the_block_its_true_name() {
    for version in formats() {
        let source = source(version, &[("Before", None), ("*U1", Some(TRUE_NAME)), ("After", None)]);
        let doc = read(&source.file, Reading::Ordinary);
        assert_eq!(known_as(&doc, &source, 1), (TRUE_NAME.to_owned(), false), "{version:?}");
        let saved = said(&write(&doc), source.blocks[1]);
        assert_eq!((saved.name.as_str(), saved.is_unnamed, saved.begin.as_str()), (TRUE_NAME, false, TRUE_NAME), "{version:?}");
        assert_eq!(saved.data, said(&source.file, source.blocks[1]).data, "{version:?}: the hidden name stays");
    }
}

/// An unnamed block without a true name, one whose true name a named block of
/// the drawing has, and named blocks with and without one.
#[test]
fn control_other_blocks_come_back_as_stored() {
    let blocks = [("*U0", None), ("*U1", Some(TRUE_NAME)), (TRUE_NAME, Some(TRUE_NAME)), ("Plain", None)];
    for version in formats() {
        let source = source(version, &blocks);
        for reading in READINGS {
            let doc = read(&source.file, reading);
            let file = write(&doc);
            for (at, (name, hidden)) in blocks.iter().enumerate() {
                let what = format!("{version:?} {reading:?}: {name}");
                assert_eq!(known_as(&doc, &source, at), ((*name).to_owned(), name.starts_with('*')), "{what}");
                let hidden = hidden.map(|hidden: &str| XDataValue::String(hidden.into()));
                assert_eq!(hidden_name(&doc, source.blocks[at]), hidden, "{what}: the hidden name");
                assert_eq!(said(&file, source.blocks[at]), said(&source.file, source.blocks[at]), "{what}");
            }
        }
    }
}

/// Against a save that writes the stored name back whatever the document says.
#[test]
fn control_a_block_that_a_caller_renames_has_his_name() {
    for version in formats() {
        let source = source(version, &[("*U0", Some(TRUE_NAME)), ("Plain", None)]);
        for reading in READINGS {
            let mut doc = read(&source.file, reading);
            let block = source.blocks[0];
            let old = block_of(&doc, block).name.clone();
            doc.block_records.rename(&old, "Gate").unwrap();
            let reference = doc.get_entity_mut(source.references[0]);
            match reference {
                Some(EntityType::Insert(insert)) => insert.block_name = "Gate".into(),
                other => panic!("{other:?}"),
            }
            let file = write(&doc);
            let saved = said(&file, block);
            assert_eq!((saved.name.as_str(), saved.begin.as_str()), ("Gate", "Gate"), "{version:?} {reading:?}");
            assert_eq!(block_named_by(&file, source.references[0]), block.value(), "{version:?} {reading:?}");
        }
    }
}
