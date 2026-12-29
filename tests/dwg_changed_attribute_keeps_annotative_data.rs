//! An attribute of several lines keeps what stands behind the text inside it
//! when another attribute of its block reference is changed.
//!
//! From AC1032 on such an attribute has a whole multiline text inside. That
//! text states common values as a drawn record does: a layer, a line type, a
//! material, a colour, an invisibility. Behind it can stand data that make it
//! annotative, with the application they belong to and a short number. The
//! reader drops all of this. A block reference goes back by its stored bytes
//! only as a whole, so a change of one attribute loses it for its neighbours.
//!
//! It is the file's word on the text that was read. An attribute that a caller
//! changed is not that any more, and keeps none of it. Nor does one that is
//! new, and what was taken out of the drawing is not named.
//!
//! The values are read from the bits of the records, in both ways of reading.

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/old_sequences.rs"]
mod old_sequences;

use acadrust::entities::{AttributeDefinition, AttributeEntity, Insert, MText, MTextFlag};
use acadrust::objects::{Material, ObjectType};
use acadrust::tables::{AppId, BlockRecord, Layer, LineType};
use acadrust::types::{Color, Vector3};
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};
use dwg_records::{assert_none, read, with_records, write, Reading, Records, READINGS};
use old_sequences::record_bits::{reference, target, Bits, Common, Record, StoredColor, Written};
use old_sequences::{edit, renumber_object, Saved};

const VERSION: DxfVersion = DxfVersion::AC1032;

const REFERENCE: u64 = 0x62110;
/// An attribute of one line, one of several lines with data behind its text,
/// and one of several lines without.
const SINGLE: u64 = 0x62220;
const WITH_DATA: u64 = 0x62330;
const WITHOUT_DATA: u64 = 0x62440;
const DEFINITION: u64 = 0x62550;

const LAYER: u64 = 0x63110;
const LINE_TYPE: u64 = 0x63120;
const MATERIAL: u64 = 0x63130;
const APPLICATION: u64 = 0x63140;
const OTHER_LAYER: u64 = 0x63150;

const DATA: [u8; 6] = [70, 1, 0, 70, 1, 0];
/// The short number behind the application.
const NUMBER: u16 = 7;

// ── The text inside ─────────────────────────────────────────────────────────

/// What an attribute's record states of the text inside it and behind it.
#[derive(Debug, Clone, PartialEq)]
struct Inside {
    common: Common,
    /// The data, the application and the short number; none where the size of
    /// the data is 0.
    behind: Option<(Vec<u8>, u64, u16)>,
    /// The attribute's flags, which stand after all of it.
    flags: u8,
}

/// The bit places of the inner text's common values and of what stands behind
/// the text, among the record's own data, and which of the record's own
/// references are the inner common values' and which come behind the text.
struct Places {
    common: std::ops::Range<usize>,
    behind: std::ops::Range<usize>,
    common_references: std::ops::Range<usize>,
    behind_references: std::ops::Range<usize>,
}

/// A double that is left out where it is the default, or stated in part.
fn double_with_default(read: &mut Bits<'_>) {
    let bytes = [0, 4, 6, 8][read.number(2) as usize];
    read.bytes(bytes);
}

fn doubles(read: &mut Bits<'_>, count: usize) {
    for _ in 0..count {
        read.bit_double();
    }
}

/// The own data of an attribute's or a definition's record, by the format's
/// description. Texts stand in a part of their own behind it.
fn inside(record: &Record) -> (Inside, Places) {
    let mut read = Bits::new(&record.own, 0);
    // The common data of a text: a bit of the first byte says what is left out.
    let left_out = read.byte();
    let has = |bit: u8| left_out & bit == 0;
    if has(0x01) {
        read.double();
    }
    read.double();
    read.double();
    if has(0x02) {
        double_with_default(&mut read);
        double_with_default(&mut read);
    }
    if !read.bit() {
        doubles(&mut read, 3);
    }
    if !read.bit() {
        read.bit_double();
    }
    for is_there in [has(0x04), has(0x08), true, has(0x10)] {
        if is_there {
            read.double();
        }
    }
    for bit in [0x20, 0x40, 0x80] {
        if has(bit) {
            read.bit_short();
        }
    }
    read.byte();
    assert!(read.byte() > 1, "{:X}: a text inside", record.handle);

    // The first reference is the style of the attribute.
    let mut used = 1;
    let mut next = || {
        used += 1;
        target(record.handle, &record.own_references[used - 1])
    };
    let start = read.at;
    let common = Common::from_mode(&mut read, VERSION, &mut next);
    let common_at = start..read.at;
    let common_references = 1..used;

    doubles(&mut read, 9);
    doubles(&mut read, 3);
    read.bit_short();
    read.bit_short();
    doubles(&mut read, 2);
    // The style.
    used += 1;
    read.bit_short();
    read.bit_double();
    read.bit();
    let background = read.bit_long();
    assert_eq!(background, 0, "{:X}: no background", record.handle);
    if read.bit() {
        // Not annotative: some values once more, an application and columns.
        read.bit_short();
        read.bit();
        used += 1;
        read.bit_long();
        doubles(&mut read, 10);
        assert_eq!(read.bit_short(), 0, "{:X}: no columns", record.handle);
    }
    let start = read.at;
    let first = used;
    let size = read.bit_short();
    let behind = (size != 0).then(|| {
        let data = read.bytes(usize::from(size));
        used += 1;
        (data, target(record.handle, &record.own_references[used - 1]), read.bit_short())
    });
    let behind_at = start..read.at;
    assert_eq!(used, record.own_references.len(), "{:X}: every reference is met", record.handle);

    // The length of a field, then the flags.
    read.bit_short();
    let flags = read.byte();
    let places = Places {
        common: common_at,
        behind: behind_at,
        common_references,
        behind_references: first..used,
    };
    (Inside { common, behind, flags }, places)
}

/// The record with other values for the text inside, and other data behind it.
fn with_inside(mut record: Record, common: &Common, behind: Option<(&[u8], u64, u16)>) -> Record {
    let (_, places) = inside(&record);
    let (mut data, mut application) = (Written::default(), Vec::new());
    match behind {
        Some((bytes, owner, number)) => {
            data.bit_short(bytes.len() as u16);
            data.bytes(bytes);
            data.bit_short(number);
            application.push(reference(5, owner));
        }
        None => data.bit_short(0),
    }
    let (mut values, mut handles) = (Written::default(), Vec::new());
    common.put_from_mode(VERSION, &mut values, &mut handles);
    // From behind, so that the places before stay right.
    record.own.splice(places.behind, data.0);
    record.own.splice(places.common, values.0);
    record.own_references.splice(places.behind_references, application);
    record.own_references.splice(places.common_references, handles);
    record
}

// ── The drawing ─────────────────────────────────────────────────────────────

/// The values that the text inside states in the source.
fn odd(common: &Common) -> Common {
    Common {
        color: StoredColor::long(0xc20a_141e, 17),
        scale: 0.5,
        layer: LAYER,
        line_type: (3, LINE_TYPE),
        material: (3, MATERIAL),
        shadow: 1,
        invisibility: 2,
        line_weight: 28,
        ..common.clone()
    }
}

fn text_inside(annotative: bool) -> Option<Box<MText>> {
    let mut text = MText::with_value("as read\\Psecond", Vector3::new(1.0, 2.0, 0.0));
    text.is_annotative = annotative;
    Some(Box::new(text))
}

fn source() -> Vec<u8> {
    let mut doc = CadDocument::with_version(VERSION);
    // Objects and table records that are put in with a handle of their own are
    // not counted. The document gives out its handles above all of these.
    doc.header.handle_seed = 0x80000;
    for (name, handle) in [("Inside", LAYER), ("Other", OTHER_LAYER)] {
        let mut layer = Layer::new(name);
        layer.handle = Handle::new(handle);
        doc.layers.add(layer).unwrap();
    }
    let mut line_type = LineType::new("Inside line");
    line_type.handle = Handle::new(LINE_TYPE);
    doc.line_types.add(line_type).unwrap();
    let mut application = AppId::new("INSIDE_DATA");
    application.handle = Handle::new(APPLICATION);
    doc.app_ids.add(application).unwrap();
    let holder = doc.ensure_subdictionary("INSIDE_OBJECTS");
    let mut material = Material::new();
    material.name = "Inside".into();
    (material.handle, material.owner) = (Handle::new(MATERIAL), holder);
    let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&holder) else { panic!("dictionary") };
    entries.add_entry("MATERIAL", material.handle);
    doc.objects.insert(material.handle, ObjectType::Material(Box::new(material)));

    let mut block = BlockRecord::new("Tagged");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).unwrap();
    let mut definition = AttributeDefinition::new("NOTE".into(), "Note".into(), "as read\\Psecond".into());
    definition.common.handle = Handle::new(DEFINITION);
    definition.common.owner_handle = owner;
    definition.is_multiline = true;
    definition.mtext_flag = MTextFlag::MultiLine;
    definition.embedded_mtext = text_inside(false);
    definition.flags.verify = true;
    doc.add_entity(EntityType::AttributeDefinition(definition)).unwrap();

    let mut reference = Insert::new("Tagged", Vector3::new(3.0, 4.0, 0.0));
    reference.common.handle = Handle::new(REFERENCE);
    for (handle, annotative) in [(SINGLE, None), (WITH_DATA, Some(true)), (WITHOUT_DATA, Some(false))] {
        let mut attribute = AttributeEntity::simple(format!("TAG{handle:X}"), "as read");
        attribute.common.handle = Handle::new(handle);
        attribute.flags.verify = true;
        if let Some(annotative) = annotative {
            attribute.value = "as read\\Psecond".into();
            attribute.is_multiline = true;
            attribute.mtext_flag = MTextFlag::MultiLine;
            attribute.embedded_mtext = text_inside(annotative);
        }
        reference.attributes.push(attribute);
    }
    reference.seqend_handle = Some(Handle::new(0x62990));
    doc.add_entity(EntityType::Insert(reference)).unwrap();

    let made = write(&doc);
    let records = Records::of(&made);
    let changed: Vec<(u64, Vec<u8>)> = [WITH_DATA, WITHOUT_DATA]
        .into_iter()
        .map(|handle| {
            let record = Record::of(&records, handle);
            let common = odd(&inside(&record).0.common);
            let behind = (handle == WITH_DATA).then_some((&DATA[..], APPLICATION, NUMBER));
            (handle, with_inside(record, &common, behind).encoded())
        })
        .collect();
    let file = with_records(&made, &changed);
    let held = Records::of(&file);
    let [with, without] = [WITH_DATA, WITHOUT_DATA].map(|handle| inside(&Record::of(&held, handle)).0);
    assert_eq!(with.behind, Some((DATA.to_vec(), APPLICATION, NUMBER)), "the data in the source");
    assert_eq!(without.behind, None, "none in the other");
    for text in [&with, &without] {
        assert_eq!(text.common, odd(&text.common), "the values in the source");
        assert_eq!(text.flags, inside(&Record::of(&records, WITH_DATA)).0.flags, "the flags behind it");
    }
    file
}

fn attribute(entity: &mut EntityType, handle: u64) -> &mut AttributeEntity {
    let EntityType::Insert(reference) = entity else { panic!("a block reference") };
    let found = reference.attributes.iter_mut().find(|attribute| attribute.common.handle.value() == handle);
    found.expect("the attribute is in the reference")
}

fn text_of(attribute: &mut AttributeEntity) -> &mut MText {
    attribute.embedded_mtext.as_deref_mut().expect("a text inside")
}

// ── The tests ───────────────────────────────────────────────────────────────

/// Two attributes that nobody touched, beside one with another text and in a
/// reference that was moved. Today the first has a size of 0 for its data, and
/// both texts are on the layer `0`, without a line type and a material, with
/// the numbers of a new text.
#[test]
fn a_multiline_attribute_beside_a_changed_one_keeps_what_stands_behind_its_text() {
    let changes: [(&str, fn(&mut EntityType)); 2] = [
        ("another text beside it", |entity| attribute(entity, SINGLE).set_value("as changed")),
        ("the reference moved", |entity| {
            let EntityType::Insert(reference) = entity else { panic!("a block reference") };
            reference.insert_point.x += 1.0;
        }),
    ];
    let file = source();
    let before = Records::of(&file);
    let mut wrong = Vec::new();
    for reading in READINGS {
        for (what, act) in changes {
            let saved = Saved::after(&file, &before, reading, |doc| edit(doc, REFERENCE, act));
            for handle in [WITH_DATA, WITHOUT_DATA] {
                let [has, wanted] =
                    [&saved.written, &before].map(|records| inside(&Record::of(records, handle)).0);
                let what = format!("{reading:?}, {what}: the text in {handle:X}");
                wrong.extend(has.common.other_than(&wanted.common).iter().map(|other| format!("{what} states {other}")));
                if has.behind != wanted.behind {
                    wrong.push(format!("{what} has behind it {:X?} and not {:X?}", has.behind, wanted.behind));
                }
                assert_eq!(has.flags, wanted.flags, "{what}: the flags behind it");
            }
        }
    }
    assert_none(&wrong);
}

/// A caller who changes an attribute has changed what the data describe. Its
/// record is as a save makes it that knows no stored bytes, with the change in
/// it and nothing behind the text. This passes today, and fails where the
/// data go back over a caller's change.
#[test]
fn a_changed_multiline_attribute_does_not_keep_what_stood_behind_its_text() {
    let changes: [(&str, fn(&mut AttributeEntity)); 5] = [
        ("another text", |attribute| attribute.set_value("first\\Pas changed")),
        ("another text inside alone", |attribute| text_of(attribute).value = "first\\Pas changed".into()),
        ("another place", |attribute| attribute.insertion_point = Vector3::new(9.0, 9.0, 0.0)),
        ("another colour", |attribute| attribute.common.color = Color::Index(5)),
        ("another width inside", |attribute| text_of(attribute).rectangle_width = 44.0),
    ];
    let file = source();
    let before = Records::of(&file);
    let mut wrong = Vec::new();
    for reading in READINGS {
        for (what, act) in changes {
            for handle in [WITH_DATA, WITHOUT_DATA] {
                let saved = Saved::after(&file, &before, reading, |doc| {
                    edit(doc, REFERENCE, |entity| act(attribute(entity, handle)));
                });
                let [has, anew] = [&saved.written, &saved.anew].map(|records| Record::of(records, handle));
                let what = format!("{reading:?}, {what} for {handle:X}");
                assert_ne!(
                    (&anew.common, &anew.own),
                    (&Record::of(&before, handle).common, &Record::of(&before, handle).own),
                    "{what}: the change changes something"
                );
                if inside(&has).0.behind.is_some() {
                    wrong.push(format!("{what}: data stand behind the text"));
                }
                if !has.has_own_data_of(&anew) {
                    wrong.push(format!("{what}: it is not as made anew"));
                }
            }
        }
    }
    let written = |reading| {
        let mut doc = read(&file, reading);
        edit(&mut doc, REFERENCE, |entity| attribute(entity, WITH_DATA).set_value("first\\Pas changed"));
        let mut saved = read(&write(&doc), Reading::Ordinary);
        attribute(saved.get_entity_mut(Handle::new(REFERENCE)).expect("the reference"), WITH_DATA).value.clone()
    };
    assert_eq!(READINGS.map(written), ["first\\Pas changed"; 2], "the change is in the file");
    assert_none(&wrong);
}

/// What a caller sets on the text inside is written: a layer, a colour, and
/// that it is not annotative any more, and then nothing says that it is. This
/// passes today, and fails where the file's values go over the caller's.
#[test]
fn what_a_caller_set_in_the_inner_text_wins() {
    let file = source();
    let before = Records::of(&file);
    for reading in READINGS {
        let given = |act: fn(&mut MText)| {
            let saved = Saved::after(&file, &before, reading, |doc| {
                edit(doc, REFERENCE, |entity| act(text_of(attribute(entity, WITH_DATA))));
            });
            let record = Record::of(&saved.written, WITH_DATA);
            assert!(record.has_own_data_of(&Record::of(&saved.anew, WITH_DATA)), "{reading:?}: as made anew");
            inside(&record).0
        };
        let on_a_layer = given(|text| text.common.layer = "Other".into());
        assert_eq!(on_a_layer.common.layer, OTHER_LAYER, "{reading:?}: the layer");
        let coloured = given(|text| text.common.color = Color::Index(5));
        assert_eq!(coloured.common.color, StoredColor::index(5), "{reading:?}: the colour");
        let hidden = given(|text| text.common.invisible = true);
        assert_eq!(hidden.common.invisibility, 1, "{reading:?}: the visibility");
        let not_annotative = given(|text| text.is_annotative = false);
        for text in [on_a_layer, coloured, hidden, not_annotative] {
            assert_eq!(text.behind, None, "{reading:?}: nothing behind a changed text");
        }
    }
}

/// An attribute nobody touched, beside a changed one, names no line type, no
/// material and no application that was taken out of the drawing or has
/// another number, and has no data without the application they belong to.
/// This passes today, and fails where the references are taken from the stored
/// bytes without a look at what became of them.
#[test]
fn nothing_behind_the_text_names_what_is_gone() {
    let gone: [(&str, fn(&mut CadDocument)); 5] = [
        ("the layer taken out", |doc| {
            doc.layers.remove("Inside").expect("layer");
        }),
        ("the line type taken out", |doc| {
            doc.line_types.remove("Inside line").expect("line type");
        }),
        ("the material taken out", |doc| {
            doc.objects.remove(&Handle::new(MATERIAL)).expect("material");
        }),
        ("the material renumbered", |doc| renumber_object(doc, MATERIAL)),
        ("the application taken out", |doc| {
            doc.app_ids.remove("INSIDE_DATA").expect("application");
        }),
    ];
    let numbers = [LAYER, LINE_TYPE, MATERIAL, MATERIAL, APPLICATION];
    let file = source();
    let before = Records::of(&file);
    let mut wrong = Vec::new();
    for reading in READINGS {
        for ((what, take), number) in gone.into_iter().zip(numbers) {
            let saved = Saved::after(&file, &before, reading, |doc| {
                take(doc);
                edit(doc, REFERENCE, |entity| attribute(entity, SINGLE).set_value("as changed"));
            });
            for handle in [WITH_DATA, WITHOUT_DATA] {
                let record = Record::of(&saved.written, handle);
                if record.own_targets().contains(&number) {
                    wrong.push(format!("{reading:?}, {what}: {handle:X} still names {number:X}"));
                }
                // It reads the record to its end, whatever stands there.
                let text = inside(&record).0;
                if number == APPLICATION && text.behind.is_some() {
                    wrong.push(format!("{reading:?}, {what}: {handle:X} has data of nobody"));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// A definition of several lines has no such data, and its record then states
/// a size of 0 and no short number: with one the tag, the prompt and the flags
/// behind it would be read from a wrong place. This passes today, and fails
/// where the number is always written.
#[test]
fn a_definition_with_a_size_of_0_is_written_without_the_number() {
    let file = source();
    let before = Records::of(&file);
    let flags = inside(&Record::of(&before, DEFINITION)).0.flags;
    for reading in READINGS {
        let saved = Saved::after(&file, &before, reading, |doc| {
            edit(doc, DEFINITION, |entity| {
                let EntityType::AttributeDefinition(definition) = entity else { panic!("a definition") };
                definition.prompt = "Another".into();
            });
        });
        let record = Record::of(&saved.written, DEFINITION);
        assert!(!record.has_own_data_of(&Record::of(&before, DEFINITION)), "{reading:?}: the change is in the file");
        assert!(record.has_own_data_of(&Record::of(&saved.anew, DEFINITION)), "{reading:?}: as made anew");
        let text = inside(&record).0;
        assert_eq!((text.behind, text.flags), (None, flags), "{reading:?}");
    }
}

/// A copy of the attribute in the same reference is a new one, and gets
/// nothing of what stands behind the text of the first. This passes today, and
/// fails where a copy carries it along.
#[test]
fn a_copy_of_a_multiline_attribute_has_nothing_behind_its_text() {
    let file = source();
    let before = Records::of(&file);
    for reading in READINGS {
        let saved = Saved::after(&file, &before, reading, |doc| {
            let new = doc.allocate_handle();
            edit(doc, REFERENCE, |entity| {
                let mut copy = attribute(entity, WITH_DATA).clone();
                copy.common.handle = new;
                let EntityType::Insert(reference) = entity else { panic!("a block reference") };
                reference.attributes.push(copy);
            });
        });
        // The reference lists its attributes, then its end marker.
        let listed = Record::of(&saved.written, REFERENCE).own_targets();
        let new = listed[listed.len() - 2];
        assert!(!before.holds(new), "{reading:?}: {new:X} is new");
        let record = Record::of(&saved.written, new);
        assert_eq!(inside(&record).0.behind, None, "{reading:?}");
        assert!(record.has_own_data_of(&Record::of(&saved.anew, new)), "{reading:?}: as made anew");
    }
}
