//! A drawn record that is made anew because a caller changed something of it
//! keeps the numbers that it states beside its values.
//!
//! Every common value of a drawn record is in a field of its entity, but for
//! three numbers: the one beside a true colour, with the byte that says the
//! colour's kind; the full number of an invisibility, of which a field has the
//! lowest bit; and the number of a line weight, where 28 and 29 say the same.
//! The first edit of an entity takes its stored bytes away, and a save then
//! states the library's own numbers.
//!
//! The kinds are a line, a circle, a text, a multiline text, a light polyline,
//! a dimension, a block reference, and a block reference with attributes, of
//! which one is changed. The numbers are read from the bits of the records, in
//! each format from AC1018 on and in both ways of reading.
//!
//! What the records state beside these numbers is held against a save after
//! the same change that knows no stored bytes.

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/old_sequences.rs"]
mod old_sequences;

use acadrust::entities::{
    AttributeEntity, Circle, Dimension, DimensionLinear, EntityCommon, Insert, Line, LwPolyline, MText, Text, Viewport,
};
use acadrust::objects::{BookColor, Dictionary, ObjectType, XRecord};
use acadrust::tables::BlockRecord;
use acadrust::types::{Color, Vector2, Vector3};
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};
use dwg_records::{
    assert_none, framed, read, read_visiting, read_visiting_without_bytes, with_records, write, Reading, Records, FORMATS, READINGS,
};
use old_sequences::record_bits::{record_bits, Common, Record, StoredColor, Written, CHANGES};
use old_sequences::{
    build_again, common_of, edit, long_of_kind, move_a_part, put_object, read_either, renumber_object, renumbered,
    Saved, ATTRIBUTES, MATERIAL, NOBODY, PART_LAYER, PART_LAYER_NAME, PART_LINE_TYPE, PART_LINE_TYPE_NAME, PLOT_STYLE,
    REFERENCE, REPLACEMENTS, VISUAL_STYLES,
};
use std::ptr::from_ref;
use std::sync::Arc;

/// The colour of every entity, and of the colour in the book.
const COLOR: Color = Color::Rgb { r: 10, g: 20, b: 30 };
const RGB: u32 = 0x000a_141e;
/// The colour as the library states it, with the nearest index beside it.
const MADE_ANEW: StoredColor = StoredColor::long(0xc200_0000 | RGB, 168);
/// The number beside the colour in the source.
const BESIDE: u16 = 17;

/// One entity of a kind.
struct Drawn {
    kind: &'static str,
    entity: Handle,
    /// Its records but for an end marker, the changed one first.
    records: Vec<u64>,
}

struct Drawing {
    file: Vec<u8>,
    drawn: Vec<Drawn>,
    /// A colour of a book, of the same red, green and blue.
    book: Handle,
}

/// The three numbers of every record.
#[derive(Clone, Copy)]
struct Numbers {
    /// The byte for the kind of the colour.
    kind: u8,
    invisibility: u16,
    line_weight: u8,
}

const STATED: Numbers = Numbers { kind: 0xc2, invisibility: 2, line_weight: 28 };

fn block(doc: &mut CadDocument, name: &str) {
    let mut block = BlockRecord::new(name);
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    doc.block_records.add(block).unwrap();
}

/// One entity of each kind.
fn entities(doc: &mut CadDocument) -> Vec<(&'static str, EntityType)> {
    let mut dimension = DimensionLinear::new(Vector3::new(0.0, 0.0, 0.0), Vector3::new(10.0, 0.0, 0.0));
    dimension.definition_point = Vector3::new(10.0, 5.0, 0.0);
    dimension.base.block_name = "Drawn dimension".into();
    let mut reference = Insert::new("Tagged", Vector3::new(1.0, 1.0, 0.0));
    for tag in ["FIRST", "SECOND"] {
        let mut attribute = AttributeEntity::simple(tag, "as read");
        attribute.common.handle = doc.allocate_handle();
        reference.attributes.push(attribute);
    }
    reference.seqend_handle = Some(doc.allocate_handle());
    let light = [Vector2::new(0.0, 0.0), Vector2::new(4.0, 0.0), Vector2::new(4.0, 3.0)];
    let place = Vector3::new(1.0, 2.0, 0.0);
    vec![
        ("line", EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0))),
        ("circle", EntityType::Circle(Circle::from_coords(5.0, 5.0, 0.0, 3.0))),
        ("text", EntityType::Text(Box::new(Text::with_value("as read", place)))),
        ("multiline text", EntityType::MText(Box::new(MText::with_value("as read", place)))),
        ("light polyline", EntityType::LwPolyline(LwPolyline::from_points(light.to_vec()))),
        ("dimension", EntityType::Dimension(Box::new(Dimension::Linear(dimension)))),
        ("block reference", EntityType::Insert(Box::new(Insert::new("Own block", Vector3::new(7.0, 8.0, 0.0))))),
        ("attribute", EntityType::Insert(Box::new(reference))),
    ]
}

/// A change of something else than a colour, a visibility or a line weight:
/// of a reference with attributes, the text of its first one.
fn change(entity: &mut EntityType) {
    match entity {
        EntityType::Line(line) => line.end.x += 1.0,
        EntityType::Circle(circle) => circle.radius = 12.5,
        EntityType::Text(text) => text.value = "as changed".into(),
        EntityType::MText(text) => text.value = "as changed".into(),
        EntityType::LwPolyline(polyline) => polyline.vertices[1].location.x += 1.0,
        EntityType::Dimension(dimension) => match dimension.as_mut() {
            Dimension::Linear(dimension) => dimension.definition_point = Vector3::new(10.0, 9.0, 0.0),
            other => panic!("{other:?} is another dimension"),
        },
        EntityType::Insert(reference) => match reference.attributes.first_mut() {
            Some(attribute) => attribute.set_value("as changed"),
            None => reference.insert_point.x += 1.0,
        },
        other => panic!("{other:?} is of another kind"),
    }
}

/// The drawing with the handle of the book's colour, before its records get
/// other numbers.
fn plain(version: DxfVersion) -> (CadDocument, Vec<Drawn>, Handle) {
    let mut doc = CadDocument::with_version(version);
    for name in ["Own block", "Tagged", "Drawn dimension"] {
        block(&mut doc, name);
    }
    let mut book = BookColor::new();
    book.handle = doc.allocate_handle();
    book.owner = doc.ensure_subdictionary("OWN_COLORS");
    book.color = COLOR;
    (book.book_name, book.color_name) = ("Book".into(), "Page".into());
    let (color, colors) = (book.handle, book.owner);
    let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&colors) else { panic!("dictionary") };
    entries.add_entry("PAGE", color);
    doc.objects.insert(color, ObjectType::BookColor(book));

    let mut drawn = Vec::new();
    for (kind, mut entity) in entities(&mut doc) {
        entity.common_mut().color = COLOR;
        let mut parts = Vec::new();
        if let EntityType::Insert(reference) = &mut entity {
            for attribute in &mut reference.attributes {
                attribute.common.color = COLOR;
                parts.push(attribute.common.handle.value());
            }
        }
        let entity = doc.add_entity(entity).unwrap();
        // The attribute is what is changed, and then its reference.
        let own = parts.len().min(1);
        parts.insert(own, entity.value());
        drawn.push(Drawn { kind, entity, records: parts });
    }
    (doc, drawn, color)
}

/// `file` with these numbers in the records, which state the colour above.
fn stating(file: &[u8], records: &[u64], numbers: Numbers) -> Vec<u8> {
    let made = Records::of(file);
    let stated: Vec<(u64, Vec<u8>)> = records
        .iter()
        .map(|handle| {
            let mut record = Record::of(&made, *handle);
            assert_eq!(record.common.color, MADE_ANEW, "{handle:X}: the colour of the made drawing");
            record.common.color = StoredColor::long(long_of_kind(numbers.kind, RGB), BESIDE);
            record.common.invisibility = numbers.invisibility;
            record.common.line_weight = numbers.line_weight;
            (*handle, record.encoded())
        })
        .collect();
    let file = with_records(file, &stated);
    let held = Records::of(&file);
    for handle in records {
        let common = Record::of(&held, *handle).common;
        let states = (common.color, common.invisibility, common.line_weight);
        let color = StoredColor::long(long_of_kind(numbers.kind, RGB), BESIDE);
        assert_eq!(states, (color, numbers.invisibility, numbers.line_weight), "{handle:X} is in the source");
    }
    file
}

fn drawing(version: DxfVersion, numbers: Numbers) -> Drawing {
    let (doc, drawn, book) = plain(version);
    let records: Vec<u64> = drawn.iter().flat_map(|drawn| drawn.records.iter().copied()).collect();
    Drawing { file: stating(&write(&doc), &records, numbers), drawn, book }
}

/// A way by which a caller changes an entity: the drawing read, without its
/// stored bytes if the last says so, and the entity changed.
type Way = fn(&[u8], Reading, &Drawn, bool) -> CadDocument;

const WAYS: [(&str, Way); 6] = [
    ("get_entity_mut", |file, reading, drawn, without| {
        let mut doc = read_either(file, reading, without);
        edit(&mut doc, drawn.entity.value(), change);
        doc
    }),
    ("entities_mut", |file, reading, drawn, without| {
        let mut doc = read_either(file, reading, without);
        for entity in doc.entities_mut() {
            if entity.common().handle == drawn.entity {
                change(entity);
            }
        }
        doc
    }),
    ("remove_entity_arc, restore_entity_arc", |file, reading, drawn, without| {
        let mut doc = read_either(file, reading, without);
        let mut taken = doc.remove_entity_arc(drawn.entity).expect("take out");
        change(Arc::make_mut(&mut taken));
        assert_eq!(doc.restore_entity_arc(taken), Some(drawn.entity));
        doc
    }),
    ("get_entity_arc, replace_entity_arc", |file, reading, drawn, without| {
        let mut doc = read_either(file, reading, without);
        let mut image = doc.get_entity_arc(drawn.entity).expect("the entity is in the document");
        change(Arc::make_mut(&mut image));
        assert!(doc.replace_entity_arc(drawn.entity, image).is_some());
        doc
    }),
    ("get_entity_mut while a recorder holds the images for an undo", |file, reading, drawn, without| {
        let mut doc = read_either(file, reading, without);
        let recorder = doc.begin_entity_change_recording();
        edit(&mut doc, drawn.entity.value(), change);
        doc.end_entity_change_recording();
        assert!(!recorder.take_before_images().is_empty(), "the recorder has the image");
        doc
    }),
    ("get_entity_mut in a copy of the drawing", |file, reading, drawn, without| {
        let original = read_either(file, reading, without);
        let mut doc = original.clone();
        edit(&mut doc, drawn.entity.value(), change);
        drop(original);
        doc
    }),
];

/// Every record of each changed entity keeps its numbers, and states
/// everything else as a save does that knows no stored bytes.
fn check(ways: &[(&str, Way)], numbers: Numbers) {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let source = drawing(version, numbers);
        let before = Records::of(&source.file);
        for reading in READINGS {
            for drawn in &source.drawn {
                for (name, way) in ways {
                    let what = format!("{version:?} {reading:?} {}, {name}", drawn.kind);
                    let saved = Saved::of(&before, |without| way(&source.file, reading, drawn, without));
                    let changed = drawn.records[0];
                    assert!(
                        !Record::of(&saved.anew, changed).has_own_data_of(&Record::of(&before, changed)),
                        "{what}: the change changes something"
                    );
                    wrong.extend(saved.wrong_numbers(&what, &drawn.records));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// Beside the colour stands 17, the invisibility is 2 and the line weight's
/// number 28. Today they become 0, 0 and, in the ordinary way of reading, 29,
/// by each of the ways.
#[test]
fn a_changed_drawn_record_keeps_the_numbers_beside_its_values() {
    check(&WAYS, STATED);
}

/// The byte is 0 here, or that of an index in the place of a colour. Today it
/// becomes `C2`, and the index is written without these 32 bits.
#[test]
fn a_changed_drawn_record_keeps_the_byte_that_says_its_colours_kind() {
    for kind in [0x00, 0xc3] {
        check(&WAYS[..1], Numbers { kind, ..STATED });
    }
}

/// A hidden record states 5, of which a field has the lowest bit. Today it
/// becomes 1. The number 25 has no meaning of its own and is read as the
/// default weight: today it becomes 31.
#[test]
fn a_changed_hidden_record_keeps_its_numbers() {
    check(&WAYS[..1], Numbers { invisibility: 5, line_weight: 25, ..STATED });
}

/// `entities_mut` takes the bytes of every entity. Those that the caller only
/// looked at keep their numbers as well. Today they lose them.
#[test]
fn records_that_were_handed_out_and_not_changed_keep_their_numbers() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let source = drawing(version, STATED);
        let before = Records::of(&source.file);
        for reading in READINGS {
            let saved = Saved::after(&source.file, &before, reading, |doc| {
                for entity in doc.entities_mut() {
                    assert!(entity.common().raw_record.is_none(), "the bytes are taken from what is handed out");
                }
            });
            for drawn in &source.drawn {
                let what = format!("{version:?} {reading:?} {}", drawn.kind);
                wrong.extend(saved.wrong_numbers(&what, &drawn.records));
            }
        }
    }
    assert_none(&wrong);
}

/// What a reading's visitor changed is a caller's change too. A visitor gets a
/// block reference without its attributes, so that kind is left out. Today
/// each number is the library's own.
#[test]
fn a_record_that_a_readings_visitor_changed_keeps_its_numbers() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let source = drawing(version, STATED);
        let before = Records::of(&source.file);
        for reading in READINGS {
            for drawn in source.drawn.iter().filter(|drawn| drawn.kind != "attribute") {
                let saved = Saved::of(&before, |without| {
                    let visit = |_: &CadDocument, mut entity: EntityType| {
                        if entity.common().handle == drawn.entity {
                            change(&mut entity);
                        }
                        Some(entity)
                    };
                    if without {
                        read_visiting_without_bytes(&source.file, reading, visit)
                    } else {
                        read_visiting(&source.file, reading, visit)
                    }
                });
                let what = format!("{version:?} {reading:?} {}", drawn.kind);
                wrong.extend(saved.wrong_numbers(&what, &drawn.records));
            }
        }
    }
    assert_none(&wrong);
}

/// A drawing with a block of its own and a viewport in paper space, of which
/// the block's beginning and end and the viewport state the numbers, and these
/// three. The reading touches the first and the last by itself.
fn marks_and_viewport(version: DxfVersion) -> (Vec<u8>, [u64; 3]) {
    let (mut doc, ..) = plain(version);
    let mut viewport = Viewport::new();
    viewport.common.color = COLOR;
    let viewport = doc.add_paper_space_entity(EntityType::Viewport(Box::new(viewport))).unwrap();
    let own = doc.block_records.get("Own block").expect("block");
    let marks = [own.block_entity_handle.value(), own.block_end_handle.value()];
    let records = [marks[0], marks[1], viewport.value()];
    let made = write(&doc);
    // The marks have the layer's colour until they are encoded anew.
    let painted: Vec<(u64, Vec<u8>)> = marks
        .iter()
        .map(|mark| {
            let mut record = Record::of(&Records::of(&made), *mark);
            record.common.color = MADE_ANEW;
            (*mark, record.encoded())
        })
        .collect();
    (stating(&with_records(&made, &painted), &records, STATED), records)
}

/// The three of them changed one by one. This fails where the reading takes
/// the bytes of an entity that it touches and leaves no note of them.
#[test]
fn a_changed_viewport_and_the_marks_of_a_block_keep_their_numbers() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let (file, records) = marks_and_viewport(version);
        let before = Records::of(&file);
        for reading in READINGS {
            for (what, record) in ["the beginning of a block", "its end", "the viewport"].into_iter().zip(records) {
                let saved = Saved::after(&file, &before, reading, |doc| {
                    edit(doc, record, |entity| match entity {
                        EntityType::Viewport(viewport) => viewport.width += 1.0,
                        other => other.common_mut().linetype_scale = 2.0,
                    });
                });
                wrong.extend(saved.wrong_numbers(&format!("{version:?} {reading:?}, {what}"), &[record]));
            }
        }
    }
    assert_none(&wrong);
}

/// The key that the library gives the dictionary of a later line of a
/// multiline attribute, and one of the same length that it lets be.
const LINE_KEY: &str = "ACAD_MLATT_LINE_1";
const OTHER_KEY: &str = "ACAD_MLATT_XINE_1";

/// A line with a dictionary that has only an entry for the later line of a
/// multiline attribute. The library's writer leaves such an entry out, so it is
/// put into the file under another key, and the key is changed there.
fn line_with_such_a_dictionary(version: DxfVersion) -> (Vec<u8>, u64) {
    let mut doc = CadDocument::with_version(version);
    let [dictionary, entry] = [(); 2].map(|()| doc.allocate_handle());
    let mut line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
    line.common.color = COLOR;
    line.common.xdictionary_handle = Some(dictionary);
    let line = doc.add_entity(EntityType::Line(line)).unwrap();
    let mut held = XRecord::named(OTHER_KEY);
    (held.handle, held.owner) = (entry, dictionary);
    doc.objects.insert(entry, ObjectType::XRecord(held));
    let mut holder = Dictionary::new();
    (holder.handle, holder.owner, holder.hard_owner) = (dictionary, line, true);
    holder.add_entry(OTHER_KEY, entry);
    doc.objects.insert(dictionary, ObjectType::Dictionary(holder));

    let file = stating(&write(&doc), &[line.value()], STATED);
    let (mut all, references) = record_bits(&Records::of(&file), dictionary.value());
    let key = |key: &str| {
        let mut bits = Written::default();
        for letter in key.bytes() {
            bits.bytes(&[letter]);
            if version >= DxfVersion::AC1021 {
                bits.bytes(&[0]);
            }
        }
        bits.0
    };
    let (other, wanted) = (key(OTHER_KEY), key(LINE_KEY));
    let at = all.windows(other.len()).position(|bits| bits == other).expect("the key is in the record");
    all.splice(at..at + other.len(), wanted);
    let bytes: Vec<u8> =
        all.chunks(8).map(|byte| byte.iter().fold(0, |value, bit| value << 1 | u8::from(*bit))).collect();
    let record = framed(version, &bytes, references.unwrap_or(0) as i64);
    (with_records(&file, &[(dictionary.value(), record)]), line.value())
}

/// Nobody changes the drawing. In the ordinary way of reading a save leaves
/// that dictionary out, so the line that names it is made anew: it keeps its
/// numbers. Today it loses them.
#[test]
fn a_line_whose_dictionary_a_save_leaves_out_keeps_its_numbers() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let (file, line) = line_with_such_a_dictionary(version);
        let before = Records::of(&file);
        let named = Record::of(&before, line).common.dictionary;
        for reading in READINGS {
            let held = read(&file, reading);
            let dictionary = Handle::new(named.expect("the line names it"));
            let Some(ObjectType::Dictionary(entries)) = held.objects.get(&dictionary) else { panic!("dictionary") };
            assert!(entries.get(LINE_KEY).is_some(), "{version:?} {reading:?}: the entry as it is read");
            let written = Record::of(&Records::of(&write(&held)), line).common;
            if reading == Reading::Ordinary {
                assert_eq!(written.dictionary, None, "{version:?}: the save leaves the dictionary out");
            }
            let wanted = Record::of(&before, line).common;
            let states = |common: &Common| (common.color, common.invisibility, common.line_weight);
            if states(&written) != states(&wanted) {
                wrong.push(format!("{version:?} {reading:?}: it states {:X?}", states(&written)));
            }
        }
    }
    assert_none(&wrong);
}

// ── A caller's value wins ───────────────────────────────────────────────────

/// Each record of each kind after `act` on its common values, where `is_right`
/// does not hold of what it states.
fn check_given(
    numbers: Numbers,
    given: &str,
    act: impl Fn(&mut EntityCommon, Handle),
    is_right: impl Fn(&Common, Handle) -> bool,
) {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let source = drawing(version, numbers);
        let before = Records::of(&source.file);
        for reading in READINGS {
            for drawn in &source.drawn {
                for record in &drawn.records {
                    let saved = Saved::after(&source.file, &before, reading, |doc| {
                        edit(doc, drawn.entity.value(), |entity| act(common_of(entity, *record), source.book));
                    });
                    let common = Record::of(&saved.written, *record).common;
                    if !is_right(&common, source.book) {
                        wrong.push(format!(
                            "{version:?} {reading:?} {}, {record:X} given {given}: it states {:X?}, {} and {}",
                            drawn.kind, common.color, common.invisibility, common.line_weight
                        ));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The caller's colour, visibility and line weight win over what the file
/// said. This passes where no number is taken from the stored bytes, and fails
/// where one is taken without a look at the value it belongs to.
#[test]
fn a_number_goes_with_the_value_it_belongs_to() {
    for given in &CHANGES {
        check_given(STATED, given.what, |common, _| (given.act)(common), |common, _| (given.is_stated)(common));
    }
    let hidden = Numbers { invisibility: 5, ..STATED };
    check_given(hidden, "to be shown", |common, _| common.invisible = false, |common, _| common.invisibility == 0);
}

/// A colour of a book that shows the very colour the record had: the record
/// names the book, and has no true colour. This passes where no number is
/// taken from the stored bytes, and fails where the colour alone is compared.
#[test]
fn a_colour_of_a_book_takes_no_number_of_a_true_colour() {
    check_given(
        STATED,
        "a colour of a book",
        |common, book| common.color_book_handle = Some(book),
        |common, book| {
            common.color.book == Some(book.value()) && common.color.long.is_none() && common.color.word & 0xc000 == 0xc000
        },
    );
}

/// The other way round: a caller takes the book from a colour and leaves the
/// colour. This passes where no number is taken from the stored bytes, and
/// fails where the colour alone is compared.
#[test]
fn a_colour_that_left_its_book_takes_no_number_of_it() {
    let [_, in_a_book, _] = ATTRIBUTES;
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = old_sequences::source(version);
        let before = Records::of(&file);
        assert!(Record::of(&before, in_a_book).common.color.book.is_some(), "{version:?}: the source");
        for reading in READINGS {
            let saved = Saved::after(&file, &before, reading, |doc| {
                edit(doc, REFERENCE, |entity| {
                    let common = common_of(entity, in_a_book);
                    common.color = COLOR;
                    common.color_book_handle = None;
                    common.color_name = None;
                });
            });
            let color = Record::of(&saved.written, in_a_book).common.color;
            if color != MADE_ANEW {
                wrong.push(format!("{version:?} {reading:?}: it states {color:X?}"));
            }
        }
    }
    assert_none(&wrong);
}

// ── What is new ─────────────────────────────────────────────────────────────

/// The entity of a drawing as a caller can build it anew, with the same values
/// and the same numbers for its records.
fn built_anew(doc: &CadDocument, entity: Handle) -> EntityType {
    let mut new = doc.get_entity(entity).expect("the entity is in the document").clone();
    new.common_mut().owner_handle = Handle::NULL;
    new
}

/// What of these records states a number of the file's.
fn wrong_numbers_of_new(what: &str, written: &Records, records: &[u64]) -> Vec<String> {
    other_than((MADE_ANEW, 0, 29), what, written, records)
}

fn other_than(wanted: (StoredColor, u16, u8), what: &str, written: &Records, records: &[u64]) -> Vec<String> {
    let mut wrong = Vec::new();
    for record in records {
        let common = Record::of(written, *record).common;
        let states = (common.color, common.invisibility, common.line_weight);
        if states != wanted {
            wrong.push(format!("{what}: {record:X} states {states:X?}"));
        }
    }
    wrong
}

/// A new entity under the number of one that was taken out, of the same kind
/// with the same values or of another kind with the same colour. It is added
/// by each way, and also while a copy of the drawing is alive, whose notes of
/// the old one cannot be emptied. This passes where no number is taken from
/// the stored bytes, and fails where the old entity is not forgotten.
#[test]
fn a_new_entity_under_an_old_number_gets_none_of_its_numbers() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let source = drawing(version, STATED);
        for reading in READINGS {
            for drawn in &source.drawn {
                for (way, replace) in REPLACEMENTS {
                    for (with_copy, same_kind) in [(false, true), (true, true), (true, false)] {
                        let mut doc = read_either(&source.file, reading, false);
                        let copy = with_copy.then(|| doc.clone());
                        let mut records = drawn.records.clone();
                        let new = if same_kind {
                            built_anew(&doc, drawn.entity)
                        } else {
                            records = vec![drawn.entity.value()];
                            let mut new = match drawn.kind {
                                "circle" => EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 1.0, 1.0, 0.0)),
                                _ => EntityType::Circle(Circle::from_coords(0.0, 0.0, 0.0, 1.0)),
                            };
                            new.common_mut().handle = drawn.entity;
                            new.common_mut().color = COLOR;
                            new
                        };
                        replace(&mut doc, new);
                        let what = format!(
                            "{version:?} {reading:?} {}, {way}, a copy {with_copy}, the same kind {same_kind}",
                            drawn.kind
                        );
                        wrong.extend(wrong_numbers_of_new(&what, &Records::of(&write(&doc)), &records));
                        drop(copy);
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// A visitor changes an entity, the caller puts a new one under its number, and
/// more records are built into the document. The new one is still new. This
/// fails where the old record, kept for the visitor's change, counts again
/// after the second build.
#[test]
fn a_new_entity_gets_no_numbers_of_one_that_a_visitor_changed_after_a_second_build() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let source = drawing(version, STATED);
        // The same drawing without these entities.
        let (mut others, drawn, _) = plain(version);
        for drawn in &drawn {
            others.remove_entity(drawn.entity).expect("the made drawing has it");
        }
        let others = write(&others);
        for drawn in source.drawn.iter().filter(|drawn| drawn.kind != "attribute") {
            let visit = |_: &CadDocument, mut entity: EntityType| {
                if entity.common().handle == drawn.entity {
                    change(&mut entity);
                }
                Some(entity)
            };
            for (way, replace) in REPLACEMENTS {
                let mut doc = read_visiting(&source.file, Reading::Ordinary, visit);
                let new = built_anew(&doc, drawn.entity);
                replace(&mut doc, new);
                build_again(&mut doc, &others);
                let what = format!("{version:?} {}, {way}", drawn.kind);
                let written = Records::of(&write(&doc));
                assert!(written.holds(drawn.entity.value()), "{what}: the new one is in the file");
                wrong.extend(wrong_numbers_of_new(&what, &written, &drawn.records));
            }
        }
    }
    assert_none(&wrong);
}

/// The entity of another reading of the same drawing, put in the place of this
/// one's as a shared image. It is not the one that this document read.
#[test]
fn an_entity_of_another_reading_gets_no_numbers_of_the_one_it_replaces() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let source = drawing(version, STATED);
        for reading in READINGS {
            let other = read(&source.file, reading);
            for drawn in &source.drawn {
                let mut doc = read(&source.file, reading);
                let image = other.get_entity_arc(drawn.entity).expect("the other drawing has it");
                assert!(doc.replace_entity_arc(drawn.entity, image).is_some());
                let what = format!("{version:?} {reading:?} {}", drawn.kind);
                wrong.extend(wrong_numbers_of_new(&what, &Records::of(&write(&doc)), &drawn.records));
            }
        }
    }
    assert_none(&wrong);
}

/// A copy under a number of its own is a new entity, beside its original. This
/// passes today, and fails where an entity carries its numbers along.
#[test]
fn a_copy_of_an_entity_gets_none_of_its_numbers() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let source = drawing(version, STATED);
        for reading in READINGS {
            for drawn in &source.drawn {
                let mut doc = read_either(&source.file, reading, false);
                let mut new = built_anew(&doc, drawn.entity);
                new.common_mut().handle = Handle::NULL;
                let mut count = 0;
                if let EntityType::Insert(reference) = &mut new {
                    reference.attributes.iter_mut().for_each(|attribute| attribute.common.handle = Handle::NULL);
                    reference.seqend_handle = None;
                    count = reference.attributes.len();
                }
                let new = doc.add_entity(new).expect("add").value();
                let written = Records::of(&write(&doc));
                let mut records = vec![new];
                if count > 0 {
                    // The reference lists its attributes, then its end marker.
                    let listed = Record::of(&written, new).own_targets();
                    records.extend_from_slice(&listed[listed.len() - 1 - count..listed.len() - 1]);
                }
                let what = format!("{version:?} {reading:?} {}", drawn.kind);
                wrong.extend(wrong_numbers_of_new(&what, &written, &records));
            }
        }
    }
    assert_none(&wrong);
}

/// The numbers are those of one format, and a save in another takes none. The
/// colour has 0 beside it there, since the record was read.
#[test]
fn a_changed_record_in_another_format_takes_no_stored_number() {
    let mut wrong = Vec::new();
    for from in FORMATS {
        let source = drawing(from, STATED);
        for to in FORMATS.into_iter().filter(|to| *to != from) {
            for reading in READINGS {
                let mut doc = read_either(&source.file, reading, false);
                for drawn in &source.drawn {
                    edit(&mut doc, drawn.entity.value(), change);
                }
                doc.version = to;
                let written = Records::of(&write(&doc));
                assert_eq!(written.version, to);
                for drawn in &source.drawn {
                    let what = format!("{from:?} to {to:?} {reading:?} {}", drawn.kind);
                    let wanted = (StoredColor::long(0xc200_0000 | RGB, 0), 0, 29);
                    wrong.extend(other_than(wanted, &what, &written, &drawn.records));
                }
            }
        }
    }
    assert_none(&wrong);
}

// ── What must not change ────────────────────────────────────────────────────

/// The first edit leaves an entity where it is. This passes today, and fails
/// where the document keeps the entity itself for the sake of its bytes: the
/// edit then copies it.
#[test]
fn a_first_edit_copies_nothing() {
    for version in FORMATS {
        for file in [drawing(version, STATED).file, old_sequences::source(version)] {
            for reading in READINGS {
                let mut doc = read_either(&file, reading, false);
                let held: Vec<(Handle, *const EntityType)> =
                    doc.entities().map(|entity| (entity.common().handle, from_ref(entity))).collect();
                assert!(held.len() >= 5, "{version:?} {reading:?}");
                for (handle, before) in &held {
                    let after = from_ref::<EntityType>(doc.get_entity_mut(*handle).expect("the entity is there"));
                    assert_eq!(after, *before, "{version:?} {reading:?}: {handle:X} was copied");
                }
                let mut doc = read_either(&file, reading, false);
                let held: Vec<*const EntityType> = doc.entities().map(from_ref).collect();
                // This gives the beginnings and ends of blocks as well.
                let after: Vec<*const EntityType> = doc.entities_mut().map(|entity| from_ref::<EntityType>(entity)).collect();
                let copied = held.iter().filter(|before| !after.contains(before)).count();
                assert_eq!(copied, 0, "{version:?} {reading:?}: so many of {} were copied by entities_mut", held.len());
            }
        }
    }
}

/// What a drawing that nobody changed costs in bytes. A block's beginning and
/// end and a viewport on a sheet were made anew when it was first measured;
/// they go back by their records now, and the bytes are the source's.
#[test]
fn control_an_unchanged_drawing_keeps_its_measured_bytes() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let (file, records) = marks_and_viewport(version);
        let before = Records::of(&file);
        for reading in READINGS {
            let saved = Saved::after(&file, &before, reading, |_| {});
            for record in records {
                let what = format!("{version:?} {reading:?}: {record:X}");
                assert_ne!(saved.anew.bytes(record), before.bytes(record), "{what}: another when it is made anew");
                if saved.written.bytes(record) != before.bytes(record) {
                    let common = Record::of(&saved.written, record).common;
                    wrong.push(format!("{what} states {:X?} and {}", common.color, common.invisibility));
                }
            }
        }
    }
    assert_none(&wrong);
}

// ── What an attribute names ─────────────────────────────────────────────────

/// The attributes of a changed block reference name nothing that was taken out
/// or has another number now, and a plot style that a repair renumbered by its
/// new number. What they name stands in fields, so this holds of the fields
/// too. Today they name the old number of a line type that was
/// taken out and of a plot style that a repair renumbered, and in the ordinary
/// way of reading a new object under the number of a missing reactor.
#[test]
fn a_changed_references_attributes_name_nothing_that_is_gone() {
    type Removal = (&'static str, u64, fn(&mut CadDocument));
    let gone: [Removal; 3] = [
        ("line type", PART_LINE_TYPE, |doc| {
            doc.line_types.remove(PART_LINE_TYPE_NAME).expect("line type");
        }),
        ("plot style", PLOT_STYLE, |doc| renumber_object(doc, PLOT_STYLE)),
        ("reactor", NOBODY, |doc| put_object(doc, "NEW", NOBODY)),
    ];
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = old_sequences::source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            let plot_style = renumbered(&mut read_either(&file, reading, false), PLOT_STYLE);
            for (place, number, take) in gone {
                let saved = Saved::after(&file, &before, reading, |doc| {
                    take(doc);
                    edit(doc, REFERENCE, move_a_part);
                });
                for record in ATTRIBUTES {
                    let common = Record::of(&saved.written, record).common;
                    if common.names(place, number) {
                        wrong.push(format!("{version:?} {reading:?}: {record:X} still names {number:X} as its {place}"));
                    }
                    let is_moved = place == "plot style" && Record::of(&before, record).common.names(place, number);
                    if is_moved && !common.names(place, plot_style) {
                        wrong.push(format!("{version:?} {reading:?}: {record:X} does not name the {place} {plot_style:X}"));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The layer of the attributes is taken out: they are on the one that every
/// drawing has, as any other entity then is. This passes today, and fails
/// where the number of the layer is taken from the stored bytes.
#[test]
fn a_changed_references_attributes_whose_layer_is_gone_are_on_layer_0() {
    for version in FORMATS {
        let file = old_sequences::source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            let doc = read_either(&file, reading, false);
            let zero = doc.layers.get("0").expect("layer 0").handle.value();
            let saved = Saved::after(&file, &before, reading, |doc| {
                doc.layers.remove(PART_LAYER_NAME).expect("layer");
                edit(doc, REFERENCE, move_a_part);
            });
            for record in ATTRIBUTES {
                assert_eq!(Record::of(&before, record).common.layer, PART_LAYER, "{version:?}: the source");
                let layer = Record::of(&saved.written, record).common.layer;
                assert_eq!(layer, zero, "{version:?} {reading:?}: the layer of {record:X}");
            }
        }
    }
}

/// The same of a line, which holds its plot style in a field as an attribute
/// does: the repair gave the style its new number, so a changed line does not
/// name the old one.
#[test]
fn a_changed_line_names_no_plot_style_that_a_repair_renumbered() {
    // It names the object by its new number, and so with a material and with
    // each of the three visual styles, one renumbered after the other.
    let [full, face, edge] = VISUAL_STYLES;
    let mut wrong = Vec::new();
    for version in FORMATS {
        let mut doc = read_either(&old_sequences::source(version), Reading::Stored, false);
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
        line.common.plotstyle_flags = 3;
        line.common.plotstyle_handle = Some(Handle::new(PLOT_STYLE));
        let mut named = vec![PLOT_STYLE];
        if version >= DxfVersion::AC1021 {
            line.common.material_flags = 3;
            line.common.material_handle = Some(Handle::new(MATERIAL));
            named.push(MATERIAL);
        }
        if version >= DxfVersion::AC1024 {
            line.common.full_visual_style_handle = Some(Handle::new(full));
            line.common.face_visual_style_handle = Some(Handle::new(face));
            line.common.edge_visual_style_handle = Some(Handle::new(edge));
            named.extend(VISUAL_STYLES);
        }
        let line = doc.add_entity(EntityType::Line(line)).unwrap().value();
        let file = write(&doc);
        let names = |file: &[u8]| {
            let common = Record::of(&Records::of(file), line).common;
            [Some(common.plot_style.1), Some(common.material.1)].into_iter().chain(common.visual_styles).flatten()
                .filter(|number| *number != 0).collect::<Vec<_>>()
        };
        assert_eq!(names(&file), named, "{version:?}: the source");
        for reading in READINGS {
            for moved in &named {
                let mut doc = read_either(&file, reading, false);
                let now = renumbered(&mut doc, *moved);
                edit(&mut doc, line, change);
                let wanted: Vec<u64> = named.iter().map(|number| if number == moved { now } else { *number }).collect();
                let has = names(&write(&doc));
                if has != wanted {
                    wrong.push(format!("{version:?} {reading:?}, {moved:X} renumbered: it names {has:X?} and not {wanted:X?}"));
                }
            }
        }
    }
    assert_none(&wrong);
}
