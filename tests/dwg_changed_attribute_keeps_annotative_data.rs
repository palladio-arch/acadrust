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
//! changed is not that any more, and keeps the line type and the material
//! alone, which do not hang on the text or its place. One that is new keeps
//! nothing, and what was taken out of the drawing is not named.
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
use dwg_records::{assert_none, read, read_visiting, with_records, write, Reading, Records, READINGS};
use old_sequences::record_bits::{reference, target, Bits, Common, Record, StoredColor, Written};
use old_sequences::{edit, on_the_shown_sheet, renumber_object, Saved};
use std::sync::Arc;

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
const OTHER_LINE_TYPE: u64 = 0x63160;
const OTHER_MATERIAL: u64 = 0x63170;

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

/// A changed attribute's record as a save makes it that knows no stored bytes,
/// with the source's line type and material for the text inside where that save
/// has none.
fn with_kept_styles(anew: Record) -> Record {
    let common = inside(&anew).0.common;
    let kept = |named, stored| if named == (0, 0) { (3, stored) } else { named };
    let common = Common {
        line_type: kept(common.line_type, LINE_TYPE),
        material: kept(common.material, MATERIAL),
        ..common
    };
    with_inside(anew, &common, None)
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
    for (name, handle) in [("Inside line", LINE_TYPE), ("Other line", OTHER_LINE_TYPE)] {
        let mut line_type = LineType::new(name);
        line_type.handle = Handle::new(handle);
        doc.line_types.add(line_type).unwrap();
    }
    let mut application = AppId::new("INSIDE_DATA");
    application.handle = Handle::new(APPLICATION);
    doc.app_ids.add(application).unwrap();
    let holder = doc.ensure_subdictionary("INSIDE_OBJECTS");
    for (name, handle) in [("Inside", MATERIAL), ("Other", OTHER_MATERIAL)] {
        let mut material = Material::new();
        material.name = name.into();
        (material.handle, material.owner) = (Handle::new(handle), holder);
        let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&holder) else { panic!("dictionary") };
        entries.add_entry(name, material.handle);
        doc.objects.insert(material.handle, ObjectType::Material(Box::new(material)));
    }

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
    doc.add_entity(EntityType::AttributeDefinition(Box::new(definition))).unwrap();

    let mut reference = Insert::new("Tagged", Vector3::new(3.0, 4.0, 0.0));
    reference.common.handle = Handle::new(REFERENCE);
    reference.common.layer = "Other".into();
    for (handle, annotative) in [(SINGLE, None), (WITH_DATA, Some(true)), (WITHOUT_DATA, Some(false))] {
        let mut attribute = AttributeEntity::simple(format!("TAG{handle:X}"), "as read");
        attribute.common.handle = Handle::new(handle);
        attribute.common.layer = "Other".into();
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
    doc.add_entity(EntityType::Insert(Box::new(reference))).unwrap();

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
    type EntityEdit = (&'static str, fn(&mut EntityType));
    let changes: [EntityEdit; 2] = [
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
/// it and nothing behind the text, but for the line type and the material of the
/// text inside, which stay. This passes today, and fails where the
/// data go back over a caller's change.
#[test]
fn a_changed_multiline_attribute_does_not_keep_what_stood_behind_its_text() {
    type AttributeEdit = (&'static str, fn(&mut AttributeEntity));
    let changes: [AttributeEdit; 5] = [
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
                if !has.has_own_data_of(&with_kept_styles(anew)) {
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

/// A caller changes an attribute, or moves or turns its block reference, which
/// changes each attribute. The change is written, and the line type and the
/// material that the file states for the text inside stay, since nobody changed
/// those. A named limit, shown as it is: the data that make the text annotative
/// are lost by each of the three.
#[test]
fn a_changed_moved_or_turned_multiline_attribute_keeps_its_line_type_and_material_and_is_not_annotative() {
    type EntityEdit = (&'static str, fn(&mut EntityType, u64));
    let acts: [EntityEdit; 3] = [
        ("another text", |entity, handle| attribute(entity, handle).set_value("first\\Pas changed")),
        ("the reference moved", |entity, _| entity.as_entity_mut().translate(Vector3::new(9.0, 9.0, 0.0))),
        ("the reference turned", |entity, _| entity.rotate(Vector3::new(3.0, 1.0, 0.0), 0.5)),
    ];
    let file = source();
    let before = Records::of(&file);
    for reading in READINGS {
        for (what, act) in acts {
            for handle in [WITH_DATA, WITHOUT_DATA] {
                let what = format!("{reading:?}, {what}, {handle:X}");
                let stated = |records: &Records| {
                    let inside = inside(&Record::of(records, handle)).0;
                    (inside.common.line_type, inside.common.material, inside.behind.is_some())
                };
                let source = ((3, LINE_TYPE), (3, MATERIAL), handle == WITH_DATA);
                assert_eq!(stated(&before), source, "{what}: the source");
                let mut doc = read(&file, reading);
                let values = |doc: &mut CadDocument| {
                    let entity = doc.get_entity_mut(Handle::new(REFERENCE)).expect("the reference");
                    let attribute = attribute(entity, handle);
                    (attribute.value.clone(), attribute.insertion_point, attribute.rotation)
                };
                let unchanged = values(&mut doc);
                edit(&mut doc, REFERENCE, |entity| act(entity, handle));
                let changed = values(&mut doc);
                assert_ne!(changed, unchanged, "{what}: it changes the attribute");
                let written = write(&doc);
                assert_eq!(stated(&Records::of(&written)), (source.0, source.1, false), "{what}");
                let saved = values(&mut read(&written, Reading::Ordinary));
                assert_eq!(saved.0, changed.0, "{what}: the text in the file");
                let is_near = (saved.1 - changed.1).length() < 1e-9 && (saved.2 - changed.2).abs() < 1e-9;
                assert!(is_near, "{what}: the file has {saved:?} and not {changed:?}");
            }
        }
    }
}

/// What a caller sets on the text inside is written: a layer, a line type, a
/// material, a colour, a visibility, and that it is not annotative any more, and
/// then nothing says that it is. Today a line type and a material are written
/// as none; the rest passes, and fails where the file's values go over the
/// caller's.
#[test]
fn what_a_caller_set_in_the_inner_text_wins() {
    let file = source();
    let before = Records::of(&file);
    let mut wrong = Vec::new();
    for reading in READINGS {
        let given = |act: fn(&mut MText)| {
            let saved = Saved::after(&file, &before, reading, |doc| {
                edit(doc, REFERENCE, |entity| act(text_of(attribute(entity, WITH_DATA))));
            });
            let record = Record::of(&saved.written, WITH_DATA);
            let anew = with_kept_styles(Record::of(&saved.anew, WITH_DATA));
            assert!(record.has_own_data_of(&anew), "{reading:?}: as made anew");
            inside(&record).0
        };
        let on_a_layer = given(|text| text.common.layer = "Other".into());
        assert_eq!(on_a_layer.common.layer, OTHER_LAYER, "{reading:?}: the layer");
        let with_line_type = given(|text| {
            text.common.linetype = "Other line".into();
            text.common.linetype_handle = Some(Handle::new(OTHER_LINE_TYPE));
        });
        let of_a_material = given(|text| {
            text.common.material_flags = 3;
            text.common.material_handle = Some(Handle::new(OTHER_MATERIAL));
        });
        let coloured = given(|text| text.common.color = Color::Index(5));
        assert_eq!(coloured.common.color, StoredColor::index(5), "{reading:?}: the colour");
        let hidden = given(|text| text.common.invisible = true);
        assert_eq!(hidden.common.invisibility, 1, "{reading:?}: the visibility");
        let not_annotative = given(|text| text.is_annotative = false);
        for text in [&on_a_layer, &with_line_type, &of_a_material, &coloured, &hidden, &not_annotative] {
            assert_eq!(text.behind, None, "{reading:?}: nothing behind a changed text");
        }
        for (what, has, wanted) in [
            ("line type", with_line_type.common.line_type, OTHER_LINE_TYPE),
            ("material", of_a_material.common.material, OTHER_MATERIAL),
        ] {
            if has != (3, wanted) {
                wrong.push(format!("{reading:?}: the {what} is {has:X?} and not {wanted:X}"));
            }
        }
    }
    assert_none(&wrong);
}

/// An attribute nobody touched, beside a changed one, names no line type, no
/// material and no application that was taken out of the drawing or has
/// another number, and has no data without the application they belong to. The
/// rest of what it states stays: the text is then on the layer that its own
/// field names, and in the place of the others stands nothing. The references
/// are taken from the stored bytes, so one to a renumbered object is left out.
/// Today the rest is lost.
#[test]
fn nothing_behind_the_text_names_what_is_gone() {
    type Removal = (&'static str, fn(&mut CadDocument));
    let gone: [Removal; 5] = [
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
        let zero = read(&file, reading).layers.get("0").expect("layer 0").handle.value();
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
                let mut wanted = inside(&Record::of(&before, handle)).0;
                match number {
                    LAYER => wanted.common.layer = zero,
                    LINE_TYPE => wanted.common.line_type = (0, 0),
                    MATERIAL => wanted.common.material = (0, 0),
                    _ => wanted.behind = None,
                }
                let other = text.common.other_than(&wanted.common);
                wrong.extend(other.iter().map(|other| format!("{reading:?}, {what}: the text in {handle:X} states {other}")));
                if text.behind != wanted.behind {
                    wrong.push(format!("{reading:?}, {what}: behind {handle:X} stands {:X?}", text.behind));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The text inside is on the layer "0", and a caller renames that one and puts
/// no other in its place. The layer is still in the drawing under its number,
/// and the text of an attribute beside a changed one still names it.
#[test]
fn a_text_on_layer_0_still_names_that_layer_after_it_is_renamed() {
    let file = source();
    let zero = read(&file, Reading::Ordinary).layers.get("0").expect("layer 0").handle.value();
    let records = Records::of(&file);
    let on_zero: Vec<(u64, Vec<u8>)> = [WITH_DATA, WITHOUT_DATA]
        .into_iter()
        .map(|handle| {
            let record = Record::of(&records, handle);
            let Inside { common, behind, .. } = inside(&record).0;
            let common = Common { layer: zero, ..common };
            let behind = behind.as_ref().map(|(data, owner, number)| (data.as_slice(), *owner, *number));
            (handle, with_inside(record, &common, behind).encoded())
        })
        .collect();
    let file = with_records(&file, &on_zero);
    let before = Records::of(&file);
    let mut wrong = Vec::new();
    for reading in READINGS {
        let saved = Saved::after(&file, &before, reading, |doc| {
            doc.layers.rename("0", "Zero before").unwrap();
            edit(doc, REFERENCE, |entity| attribute(entity, SINGLE).set_value("as changed"));
        });
        for handle in [WITH_DATA, WITHOUT_DATA] {
            let [has, wanted] = [&saved.written, &before].map(|records| inside(&Record::of(records, handle)).0);
            assert_eq!(wanted.common.layer, zero, "{handle:X}: the source");
            let other = has.common.other_than(&wanted.common);
            wrong.extend(other.iter().map(|other| format!("{reading:?}: the text in {handle:X} states {other}")));
        }
    }
    assert_none(&wrong);
}

/// An attribute is taken out of its reference, and the one of another reading of
/// the drawing comes in under its number, equal in every field and with the
/// record it was read from. That is not this drawing's record: nothing stands
/// behind the text, and the text states what its fields say. A mere copy, which
/// has no record, cannot be told from the attribute itself, and nothing is held
/// of it here.
#[test]
fn an_attribute_of_another_reading_under_an_old_number_has_nothing_of_the_old_one() {
    check_replaced(|doc, other, handle| {
        let mut taken = None;
        edit(other, REFERENCE, |entity| {
            let EntityType::Insert(reference) = entity else { panic!("a block reference") };
            taken = Some(reference.attributes.remove(place_of(reference, handle)));
        });
        let taken = taken.expect("the other drawing has it");
        assert!(taken.common.raw_record.is_some(), "it has its record");
        let mut at = 0;
        edit(doc, REFERENCE, |entity| {
            let EntityType::Insert(reference) = entity else { panic!("a block reference") };
            at = place_of(reference, handle);
            reference.attributes.remove(at);
        });
        edit(doc, REFERENCE, |entity| {
            let EntityType::Insert(reference) = entity else { panic!("a block reference") };
            reference.attributes.insert(at, taken);
        });
    });
}

/// The whole reference is taken out, and that of another reading is added under
/// all its numbers. This fails where the old one is not forgotten.
#[test]
fn a_new_reference_under_old_numbers_has_nothing_behind_its_texts() {
    check_replaced(|doc, other, _| {
        let new = other.remove_entity(Handle::new(REFERENCE)).expect("the other drawing has it");
        doc.remove_entity(Handle::new(REFERENCE)).expect("take out");
        doc.add_entity(new).expect("add");
    });
}

fn place_of(reference: &Insert, handle: u64) -> usize {
    let is_it = |held: &AttributeEntity| held.common.handle.value() == handle;
    reference.attributes.iter().position(is_it).expect("the attribute is in the reference")
}

/// `replace` puts something of another reading of the drawing, its second
/// argument, in the place of the attribute with this number.
fn check_replaced(replace: impl Fn(&mut CadDocument, &mut CadDocument, u64)) {
    let file = source();
    let before = Records::of(&file);
    let mut wrong = Vec::new();
    for reading in READINGS {
        for handle in [WITH_DATA, WITHOUT_DATA] {
            let saved = Saved::after(&file, &before, reading, |doc| replace(doc, &mut read(&file, reading), handle));
            let [has, anew] = [&saved.written, &saved.anew].map(|records| inside(&Record::of(records, handle)).0);
            let what = format!("{reading:?}: the text in {handle:X}");
            wrong.extend(has.common.other_than(&anew.common).iter().map(|other| format!("{what} states {other}")));
            if has.behind.is_some() {
                wrong.push(format!("{what} has behind it {:X?}", has.behind));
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

/// The line type and the material that the text inside each of the attributes
/// of several lines states after `act` on that text, where they are not
/// `wanted`, and its words in the saved file, where they are not `words`. The
/// value of the attribute itself stays what it was read as.
fn wrong_inner_styles(
    what: &str,
    wanted: [(u8, u64); 2],
    words: &str,
    act: fn(&mut AttributeEntity),
) -> Vec<String> {
    let file = source();
    let before = Records::of(&file);
    let styles = |records: &Records, handle: u64| {
        let common = inside(&Record::of(records, handle)).0.common;
        [common.line_type, common.material]
    };
    let mut wrong = Vec::new();
    for reading in READINGS {
        for handle in [WITH_DATA, WITHOUT_DATA] {
            assert_eq!(styles(&before, handle), [(3, LINE_TYPE), (3, MATERIAL)], "{handle:X}: the source");
            let mut doc = read(&file, reading);
            edit(&mut doc, REFERENCE, |entity| act(attribute(entity, handle)));
            let saved = write(&doc);
            let has = styles(&Records::of(&saved), handle);
            if has != wanted {
                wrong.push(format!("{reading:?}, {what}: the text in {handle:X} has {has:X?} and not {wanted:X?}"));
            }
            edit(&mut read(&saved, Reading::Ordinary), REFERENCE, |entity| {
                let says = &text_of(attribute(entity, handle)).value;
                if says != words {
                    wrong.push(format!("{reading:?}, {what}: the text in {handle:X} says {says:?} and not {words:?}"));
                }
            });
        }
    }
    wrong
}

/// A caller puts a text of his own into an old attribute. It is not the one
/// that was read, and the line type and the material that the file states for
/// that one are not its.
#[test]
fn a_fresh_inner_text_takes_no_line_type_or_material_of_the_old_one() {
    let wrong = wrong_inner_styles("a fresh text inside", [(0, 0); 2], "first\\Pas changed", |attribute| {
        let fresh = MText::with_value("first\\Pas changed", Vector3::new(1.0, 2.0, 0.0));
        attribute.embedded_mtext = Some(Box::new(fresh));
    });
    assert_none(&wrong);
}

/// The other half: the text that was read, with other words, keeps both.
#[test]
fn an_inner_text_with_other_words_keeps_its_line_type_and_material() {
    let styles = [(3, LINE_TYPE), (3, MATERIAL)];
    let wrong = wrong_inner_styles("other words inside", styles, "first\\Pas changed", |attribute| {
        text_of(attribute).value = "first\\Pas changed".into();
    });
    assert_none(&wrong);
}

/// A named limit, shown as it is. The reading leaves the two fields of the text
/// inside at their defaults, so a caller who sets the default changes nothing,
/// and the file's line type and material stay. By the name `ByLayer`, and by a
/// handle of nothing for the material, he takes them away. A stage in which the
/// reading fills these fields takes it up.
#[test]
fn limit_the_default_takes_no_line_type_or_material_from_an_inner_text() {
    type AttributeEdit = (&'static str, [(u8, u64); 2], fn(&mut AttributeEntity));
    let changes: [AttributeEdit; 3] = [
        ("the defaults", [(3, LINE_TYPE), (3, MATERIAL)], |attribute| {
            let common = &mut text_of(attribute).common;
            (common.linetype, common.linetype_handle) = (String::new(), None);
            (common.material_flags, common.material_handle) = (0, None);
        }),
        ("the name ByLayer", [(0, 0), (3, MATERIAL)], |attribute| {
            text_of(attribute).common.linetype = "ByLayer".into();
        }),
        ("a material of nothing", [(3, LINE_TYPE), (0, 0)], |attribute| {
            text_of(attribute).common.material_handle = Some(Handle::NULL);
        }),
    ];
    let wrong: Vec<String> = changes
        .into_iter()
        .flat_map(|(what, wanted, act)| wrong_inner_styles(what, wanted, "as read\\Psecond", act))
        .collect();
    assert_none(&wrong);
}

/// The block reference stands on the sheet that the drawing shows. A caller
/// shows another sheet and touches nothing else. The reference is made anew,
/// since its record says "the shown sheet", and the texts inside its attributes
/// keep what they state and what stands behind them.
#[test]
fn a_text_inside_keeps_its_values_when_another_sheet_is_shown() {
    let (file, other) = on_the_shown_sheet(&source(), &[vec![REFERENCE, SINGLE, WITH_DATA, WITHOUT_DATA, 0x62990]]);
    let before = Records::of(&file);
    let mut wrong = Vec::new();
    for reading in READINGS {
        let mut doc = read(&file, reading);
        doc.header.paper_space_block_handle = other;
        let written = Records::of(&write(&doc));
        assert_eq!(Record::of(&written, REFERENCE).common.mode, 0, "{reading:?}: the reference is made anew");
        for handle in [WITH_DATA, WITHOUT_DATA] {
            let [has, wanted] = [&written, &before].map(|records| inside(&Record::of(records, handle)).0);
            let what = format!("{reading:?}: the text in {handle:X}");
            wrong.extend(has.common.other_than(&wanted.common).iter().map(|other| format!("{what} states {other}")));
            if has.behind != wanted.behind {
                wrong.push(format!("{what} has behind it {:X?} and not {:X?}", has.behind, wanted.behind));
            }
        }
    }
    assert_none(&wrong);
}

type Change<'a> = &'a dyn Fn(&mut EntityType);

/// The drawing as `change` leaves the reference in it, and beside it a document
/// that nobody changed, where the way has one.
type Way = fn(&[u8], Reading, Change<'_>) -> (CadDocument, Option<CadDocument>);

/// The ways by which a caller comes to change an entity, but for the ordinary
/// call.
const WAYS: &[(&str, Way)] = &[
    ("entities_mut", |file, reading, change| {
        let mut doc = read(file, reading);
        let owner = Handle::new(REFERENCE);
        change(doc.entities_mut().find(|entity| entity.common().handle == owner).expect("the reference"));
        (doc, None)
    }),
    ("remove_entity, restore_entity_arc", |file, reading, change| {
        let mut doc = read(file, reading);
        let blocks = doc.block_records.clone();
        let mut taken = doc.remove_entity(Handle::new(REFERENCE)).expect("take out");
        change(&mut taken);
        doc.restore_entity_arc(Arc::new(taken)).expect("put back");
        doc.block_records = blocks;
        (doc, None)
    }),
    ("get_entity_arc, replace_entity_arc", |file, reading, change| {
        let mut doc = read(file, reading);
        let kept = doc.get_entity_arc(Handle::new(REFERENCE)).expect("the reference");
        let mut copy = (*kept).clone();
        change(&mut copy);
        doc.replace_entity_arc(Handle::new(REFERENCE), Arc::new(copy)).expect("replace");
        (doc, None)
    }),
    ("remove_entity_arc, restore_entity_arc", |file, reading, change| {
        let mut doc = read(file, reading);
        let taken = doc.remove_entity_arc(Handle::new(REFERENCE)).expect("take out");
        let mut copy = (*taken).clone();
        change(&mut copy);
        doc.restore_entity_arc(Arc::new(copy)).expect("put back");
        (doc, None)
    }),
    ("a clone of the document changed", |file, reading, change| {
        let first = read(file, reading);
        let mut doc = first.clone();
        edit(&mut doc, REFERENCE, change);
        (doc, Some(first))
    }),
    ("the document changed beside its clone", |file, reading, change| {
        let mut doc = read(file, reading);
        let clone = doc.clone();
        edit(&mut doc, REFERENCE, change);
        (doc, Some(clone))
    }),
    #[cfg(feature = "serde")]
    ("the serialized form, assigned in place", |file, reading, change| {
        let mut doc = read(file, reading);
        let form = serde_json::to_value(doc.get_entity(Handle::new(REFERENCE)).expect("the reference"));
        let mut entity: EntityType = serde_json::from_value(form.expect("the form")).expect("the reference from its form");
        change(&mut entity);
        edit(&mut doc, REFERENCE, |held| *held = entity);
        (doc, None)
    }),
    ("the reference moved by a first call, the attribute by a second", |file, reading, change| {
        let mut doc = read(file, reading);
        edit(&mut doc, REFERENCE, |entity| {
            let EntityType::Insert(reference) = entity else { panic!("a block reference") };
            reference.insert_point.x += 1.0;
        });
        edit(&mut doc, REFERENCE, change);
        (doc, None)
    }),
];

/// Where the block reference stands in a saved file.
fn place_in(file: &[u8]) -> Vector3 {
    let doc = read(file, Reading::Ordinary);
    let Some(EntityType::Insert(reference)) = doc.get_entity(Handle::new(REFERENCE)) else {
        panic!("a block reference")
    };
    reference.insert_point
}

/// What the text inside this attribute states otherwise than in the source.
fn wrong_untouched(what: &str, written: &Records, before: &Records, handle: u64) -> Vec<String> {
    let [has, wanted] = [written, before].map(|records| inside(&Record::of(records, handle)).0);
    let mut wrong = has.common.other_than(&wanted.common);
    if (&has.behind, has.flags) != (&wanted.behind, wanted.flags) {
        wrong.push(format!("{:X?}, {:?} behind it and not {:X?}, {:?}", has.behind, has.flags, wanted.behind, wanted.flags));
    }
    wrong.iter().map(|other| format!("{what}: the untouched text in {handle:X} states {other}")).collect()
}

/// One attribute of several lines gets other words, by each way that a caller
/// has. The text inside it keeps the line type and the material that the file
/// states and has nothing behind it; the other attribute of several lines, which
/// nobody changed, keeps all. The reference stands where the caller left it. A
/// document beside the changed one is saved as stored. This passes today, and
/// fails where what is kept of the attributes is taken after the change, or not
/// for each way.
#[test]
fn an_attribute_changed_by_any_way_keeps_what_was_read_of_its_text() {
    let file = source();
    let before = Records::of(&file);
    let mut wrong = Vec::new();
    for reading in READINGS {
        for (way, make) in WAYS {
            for (changed, untouched) in [(WITH_DATA, WITHOUT_DATA), (WITHOUT_DATA, WITH_DATA)] {
                let what = format!("{reading:?}, {way}");
                let change = |entity: &mut EntityType| attribute(entity, changed).set_value("first\\Pas changed");
                let (doc, beside) = make(&file, reading, &change);
                let file = write(&doc);
                let written = Records::of(&file);
                let text = inside(&Record::of(&written, changed)).0;
                let has = (text.common.line_type, text.common.material, text.behind);
                if has != ((3, LINE_TYPE), (3, MATERIAL), None) {
                    wrong.push(format!("{what}: the changed text in {changed:X} has {has:X?}"));
                }
                wrong.extend(wrong_untouched(&what, &written, &before, untouched));
                let mut saved = read(&file, Reading::Ordinary);
                let saved = saved.get_entity_mut(Handle::new(REFERENCE)).expect("the reference");
                assert_eq!(attribute(saved, changed).value, "first\\Pas changed", "{what}: the change is in the file");
                let x = if way.starts_with("the reference moved") { 4.0 } else { 3.0 };
                let place = place_in(&file);
                if place != Vector3::new(x, 4.0, 0.0) {
                    wrong.push(format!("{what}, {changed:X} changed: the reference stands at {place:?} and not at x {x}"));
                }
                if let Some(beside) = beside {
                    let written = Records::of(&write(&beside));
                    for record in [REFERENCE, SINGLE, WITH_DATA, WITHOUT_DATA, 0x62990] {
                        if written.bytes(record) != before.bytes(record) {
                            wrong.push(format!("{what}: {record:X} has other bytes in the document beside it"));
                        }
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// A reading's visitor gets the reference before its attributes, so it can
/// change none of them there. It moves the reference, which is saved in its new
/// place, and the texts inside its attributes keep all. This passes today.
#[test]
fn a_reference_that_a_readings_visitor_moved_keeps_the_texts_of_its_attributes() {
    let file = source();
    let before = Records::of(&file);
    let mut wrong = Vec::new();
    for reading in READINGS {
        let mut attributes = None;
        let doc = read_visiting(&file, reading, |_, mut entity| {
            if let EntityType::Insert(reference) = &mut entity {
                attributes = Some(reference.attributes.len());
                reference.insert_point.x += 1.0;
            }
            Some(entity)
        });
        assert_eq!(attributes, Some(0), "{reading:?}: what the visitor gets");
        let saved = write(&doc);
        let place = place_in(&saved);
        if place != Vector3::new(4.0, 4.0, 0.0) {
            wrong.push(format!("{reading:?}: the reference was moved and stands at {place:?}"));
        }
        let written = Records::of(&saved);
        for handle in [WITH_DATA, WITHOUT_DATA] {
            wrong.extend(wrong_untouched(&format!("{reading:?}"), &written, &before, handle));
        }
    }
    assert_none(&wrong);
}

// ── Many attributes ─────────────────────────────────────────────────────────

/// So many block references, each with two attributes of several lines and one
/// of a single line between them.
const MANY: u64 = 300;

/// The records of one of them: its own, its attributes and its end marker.
fn one_of_many(n: u64) -> [u64; 5] {
    [0, 1, 2, 3, 4].map(|part| 0x64000 + n * 8 + part)
}

/// What the text inside an attribute of the `n`th reference states, and the
/// data behind it. The colour, the scale and the data are of no other one. The
/// line type and the material both differ from those of the other attribute of
/// several lines beside it, and change from one reference to another.
fn of_its_own(n: u64, attribute: u64, common: &Common) -> (Common, [u8; 6]) {
    let common = Common {
        color: StoredColor::long(0xc200_0000 | attribute as u32, 17),
        scale: attribute as f64,
        line_type: (3, [LINE_TYPE, OTHER_LINE_TYPE][((n / 2 + attribute / 2) % 2) as usize]),
        material: (3, [MATERIAL, OTHER_MATERIAL][((n / 3 + attribute / 2) % 2) as usize]),
        ..odd(common)
    };
    let [low, high] = (attribute as u16).to_le_bytes();
    (common, [70, low, high, 70, 1, 0])
}

fn source_of_many() -> Vec<u8> {
    let mut doc = read(&source(), Reading::Ordinary);
    for n in 0..MANY {
        let [owner, first, plain, last, end] = one_of_many(n);
        let mut reference = Insert::new("Tagged", Vector3::new(n as f64, 4.0, 0.0));
        reference.common.handle = Handle::new(owner);
        for handle in [first, plain, last] {
            let mut attribute = AttributeEntity::simple(format!("TAG{handle:X}"), "as read");
            attribute.common.handle = Handle::new(handle);
            if handle != plain {
                attribute.value = "as read\\Psecond".into();
                attribute.is_multiline = true;
                attribute.mtext_flag = MTextFlag::MultiLine;
                attribute.embedded_mtext = text_inside(true);
            }
            reference.attributes.push(attribute);
        }
        reference.seqend_handle = Some(Handle::new(end));
        doc.add_entity(EntityType::Insert(Box::new(reference))).expect("add");
    }
    let made = write(&doc);
    let records = Records::of(&made);
    let mut stated = Vec::new();
    for n in 0..MANY {
        let [_, first, plain, last, _] = one_of_many(n);
        let mut record = Record::of(&records, plain);
        record.common.color = StoredColor::long(0xc200_0000 | plain as u32, 17);
        stated.push((plain, record.encoded()));
        for handle in [first, last] {
            let record = Record::of(&records, handle);
            let (common, data) = of_its_own(n, handle, &inside(&record).0.common);
            stated.push((handle, with_inside(record, &common, Some((&data[..], APPLICATION, NUMBER))).encoded()));
        }
    }
    with_records(&made, &stated)
}

/// In every reference of a drawing with many, one attribute of several lines
/// gets other words: the first in one reference, the last in the next. The text
/// inside the other one keeps all that the file states for it, and that inside
/// the changed one its line type and material: each its own, and not one of
/// another. So does the attribute of a single line between them. The library can
/// keep what it read of them by several threads, by a feature of its own, and by
/// one. The test asks for the file's values, so it says the same in both builds.
#[test]
fn many_attributes_of_several_lines_each_keep_their_own_text() {
    let file = source_of_many();
    let before = Records::of(&file);
    let mut wrong = Vec::new();
    for reading in READINGS {
        let mut doc = read(&file, reading);
        for n in 0..MANY {
            let [owner, first, _, last, _] = one_of_many(n);
            let changed = if n % 2 == 0 { first } else { last };
            edit(&mut doc, owner, |entity| attribute(entity, changed).set_value("first\\Pas changed"));
        }
        let written = Records::of(&write(&doc));
        for n in 0..MANY {
            let [_, first, plain, last, _] = one_of_many(n);
            let (changed, untouched) = if n % 2 == 0 { (first, last) } else { (last, first) };
            let source = inside(&Record::of(&before, untouched)).0;
            let (wanted, data) = of_its_own(n, untouched, &source.common);
            assert_eq!(source.common, wanted, "{untouched:X}: the source");
            assert_eq!(source.behind, Some((data.to_vec(), APPLICATION, NUMBER)), "{untouched:X}: the source");
            wrong.extend(wrong_untouched(&format!("{reading:?}"), &written, &before, untouched));

            let [has, had] = [&written, &before].map(|records| inside(&Record::of(records, changed)).0);
            let kept = (has.common.line_type, has.common.material);
            if kept != (had.common.line_type, had.common.material) || has.behind.is_some() {
                let behind = has.behind;
                wrong.push(format!("{reading:?}: the changed text in {changed:X} has {kept:X?}, behind it {behind:X?}"));
            }
            let [has, had] = [&written, &before].map(|records| Record::of(records, plain).common.color);
            if has != had {
                wrong.push(format!("{reading:?}: the single line {plain:X} has {has:X?} and not {had:X?}"));
            }
        }
    }
    assert_none(&wrong);
}
