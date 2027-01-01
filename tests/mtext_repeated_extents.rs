//! The size of a multiline text's laid-out lines stands twice in a drawing of
//! 2018 (AC1032), and both times it is the same.
//!
//! From that format on a multiline text that is not annotative holds a block of
//! fields a second time: the attachment, the direction, the insertion point, the
//! width and the height of the rectangle, and the width and the height of the
//! laid-out text, its extents. AutoCAD writes them again as they are.
//!
//! The order is not the same both times: the height of the extents comes before
//! the width the first time, and the width before the height the second time.
//! The text inside an attribute of several lines, inside the definition of one
//! and inside a geographic position marker is the same kind of object and has the
//! same two orders.
//!
//! Each test holds the record in the saved file by its fields, read here one by
//! one: the library's reader lets the second ones go. What each group checks:
//!
//! - *A text by itself:* that both pairs are the text's own, where it is new,
//!   changed, brought from the format before, or one that AutoCAD wrote. Among
//!   the sizes are some with a zero.
//! - *A text inside another object, read or saved again:* a pair that is read and
//!   written the other way round does not show in the file. So these drawings
//!   have their pairs laid by hand, and what is read is held against the width
//!   and the height that they were made with, which are never the same.
//! - *A text inside another object, new:* what a save gives it, with nothing laid
//!   by hand; for a marker also in AC1027, and read and changed there.
//! - *The tests whose name begins with `control`:* the other fields that stand
//!   twice, the texts that have their extents once or have none, and records that
//!   nobody changed, which go back by their bytes.

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/own_bits.rs"]
mod own_bits;

use acadrust::entities::attribute_definition::MTextFlag;
use acadrust::entities::{
    AttributeDefinition, AttributeEntity, EntityCommon, ExtendedEntity, ExtendedEntityData, GeoPositionMarkerData, Insert,
    MText,
};
use acadrust::io::dwg::dwg_stream_readers::merged_reader::DwgMergedReader;
use acadrust::io::dwg::dwg_stream_readers::object_reader::entities::{read_mtext, read_text};
use acadrust::io::dwg::DwgVersion;
use acadrust::types::Vector3;
use acadrust::{CadDocument, DxfVersion, DxfWriter, EntityType, Handle};
use dwg_records::{assert_none, read, write, Records, READINGS};
use own_bits::{add_block, as_bits, with_bits, with_changed, written_with_own_bits};
use std::collections::BTreeMap;

const WIDTH: f64 = 37.5;
const HEIGHT: f64 = 12.25;

/// The fields that a text of AC1032 has twice, as its record has them.
#[derive(Debug, PartialEq)]
struct Sizes {
    attachment: i32,
    direction: Vector3,
    insertion: Vector3,
    rectangle: (f64, f64),
    extents_width: f64,
    extents_height: f64,
}

#[derive(Debug)]
struct Fields {
    first: Sizes,
    /// `None` in an annotative text.
    again: Option<Again>,
}

#[derive(Debug)]
struct Again {
    version: i16,
    flag: bool,
    application: u64,
    sizes: Sizes,
}

/// The fields of a multiline text from its insertion point on. The first pair of
/// extents has the height first, and the second the width.
fn fields(bits: &mut DwgMergedReader) -> Fields {
    let insertion = bits.read_3bit_double();
    let _normal = bits.read_3bit_double();
    let direction = bits.read_3bit_double();
    let rectangle = (bits.read_bit_double(), bits.read_bit_double());
    let _text_height = bits.read_bit_double();
    let attachment = i32::from(bits.read_bit_short());
    let _drawing_direction = bits.read_bit_short();
    let (extents_height, extents_width) = (bits.read_bit_double(), bits.read_bit_double());
    let first = Sizes { attachment, direction, insertion, rectangle, extents_width, extents_height };
    let _style = bits.read_handle();
    let _spacing = (bits.read_bit_short(), bits.read_bit_double(), bits.read_bit());
    assert_eq!(bits.read_bit_long(), 0, "the texts of these tests have no fill and no frame");
    let is_not_annotative = bits.read_bit();
    let again = is_not_annotative.then(|| {
        let (version, flag, application) = (bits.read_bit_short(), bits.read_bit(), bits.read_handle());
        let attachment = bits.read_bit_long();
        let (direction, insertion) = (bits.read_3bit_double(), bits.read_3bit_double());
        let rectangle = (bits.read_bit_double(), bits.read_bit_double());
        let (extents_width, extents_height) = (bits.read_bit_double(), bits.read_bit_double());
        let sizes = Sizes { attachment, direction, insertion, rectangle, extents_width, extents_height };
        let columns = bits.read_bit_short();
        if columns != 0 {
            let count = bits.read_bit_long();
            let _size = (bits.read_bit_double(), bits.read_bit_double());
            let (has_own_height, _is_reversed) = (bits.read_bit(), bits.read_bit());
            if columns == 2 && !has_own_height {
                for _ in 0..count {
                    bits.read_bit_double();
                }
            }
        }
        Again { version, flag, application, sizes }
    });
    bits.check_error().expect("the text's fields");
    Fields { first, again }
}

/// Of the record of a text by itself, read to its end.
fn of_text(records: &Records, text: Handle) -> Fields {
    let (_, mut bits) = records.drawn(text.value());
    let fields = fields(&mut bits);
    assert_eq!(bits.main_remaining_bits(), 0, "{text:X}: the record ends with the text's fields");
    fields
}

/// Of the text inside a marker, an attribute or a definition.
fn of_text_inside(records: &Records, host: Handle, is_marker: bool) -> Fields {
    let (_, mut bits) = records.drawn(host.value());
    if is_marker {
        bits.read_bit_long();
        bits.read_3bit_double();
        bits.read_bit_double();
        bits.read_variable_text();
        bits.read_bit_double();
        bits.read_bit();
        bits.read_byte();
        assert!(bits.read_bit(), "{host:X}: it has a text inside");
    } else {
        let version = DwgVersion::from_dxf_version(records.version).expect("format");
        read_text(&mut bits, version);
        let _version = bits.read_byte();
        assert_eq!(bits.read_byte(), 2, "{host:X}: it has several lines");
    }
    // The common data of the text inside: its owner, no reactor and no
    // dictionary, the colour, the layer.
    assert_eq!(bits.main_mut().read_2bits(), 0, "{host:X}: a text inside has an owner");
    bits.read_handle();
    assert_eq!(bits.read_bit_long(), 0, "{host:X}: its reactors");
    assert!(bits.read_bit(), "{host:X}: it has no dictionary");
    bits.read_bit();
    let (_, _, has_book) = bits.read_en_color();
    assert!(!has_book, "{host:X}: its colour is of no book");
    bits.read_bit_double();
    bits.read_handle();
    let named = [bits.main_mut().read_2bits(), bits.main_mut().read_2bits()];
    bits.read_byte();
    assert_eq!((named, bits.main_mut().read_2bits()), ([0, 0], 0), "{host:X}: it names no more");
    assert!(!bits.read_bit() && !bits.read_bit() && !bits.read_bit(), "{host:X}: its visual styles");
    bits.read_bit_short();
    bits.read_byte();
    let fields = fields(&mut bits);
    if is_marker {
        assert_eq!(bits.main_remaining_bits(), 0, "{host:X}: the record ends with the text's fields");
    } else {
        // A number behind it follows only where this size is not 0.
        assert_eq!(bits.read_bit_short(), 0, "{host:X}: the size of its annotative data");
    }
    bits.check_error().expect("the record");
    fields
}

/// What is wrong with a text whose extents are to be these, both times.
fn wrong_extents(what: &str, fields: &Fields, (width, height): (f64, f64)) -> Option<String> {
    let first = (fields.first.extents_width, fields.first.extents_height);
    let again = fields.again.as_ref().unwrap_or_else(|| panic!("{what}: it has no second pair"));
    let second = (again.sizes.extents_width, again.sizes.extents_height);
    ((first, second) != ((width, height), (width, height))).then(|| {
        format!("{what}: width and height are {first:?} and the second time {second:?}, not {:?}", (width, height))
    })
}

fn text(at: f64, (width, height): (f64, f64)) -> MText {
    let mut text = MText::with_value("one line\\Panother", Vector3::new(at, 3.0, 0.0)).with_height(2.5);
    text.rectangle_width = 40.0;
    text.rectangle_height = Some(20.0);
    text.rotation = 0.25;
    (text.extents_width, text.extents_height) = (width, height);
    text
}

fn add(doc: &mut CadDocument, text: MText) -> Handle {
    doc.add_entity(EntityType::MText(Box::new(text))).unwrap()
}

fn text_mut(doc: &mut CadDocument, text: Handle) -> &mut MText {
    match doc.get_entity_mut(text) {
        Some(EntityType::MText(text)) => text,
        other => panic!("{other:?}"),
    }
}

// ── A text by itself ────────────────────────────────────────────────────────

/// One of the two can be zero, as in some texts of AutoCAD's.
#[test]
fn a_new_multiline_text_has_its_extents_twice() {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let texts = [(WIDTH, HEIGHT), (HEIGHT, WIDTH), (WIDTH, 0.0), (0.0, HEIGHT)].map(|size| (add(&mut doc, text(size.0, size)), size));
    let records = Records::of(&write(&doc));
    let wrong: Vec<_> =
        texts.iter().filter_map(|(text, size)| wrong_extents("a new text", &of_text(&records, *text), *size)).collect();
    assert_none(&wrong);
}

/// Added to a drawing that was read, and brought to AC1032 from the format
/// before it, whose record has the extents once.
#[test]
fn a_multiline_text_written_into_a_read_drawing_has_its_extents_twice() {
    let mut wrong = Vec::new();
    for version in [DxfVersion::AC1032, DxfVersion::AC1027] {
        let mut doc = CadDocument::with_version(version);
        let first = add(&mut doc, text(1.0, (WIDTH, HEIGHT)));
        let file = write(&doc);
        for reading in READINGS {
            let mut doc = read(&file, reading);
            doc.version = DxfVersion::AC1032;
            let added = add(&mut doc, text(2.0, (91.0, 17.0)));
            let records = Records::of(&write(&doc));
            wrong.extend(wrong_extents(&format!("{version:?} {reading:?}: added"), &of_text(&records, added), (91.0, 17.0)));
            if version != DxfVersion::AC1032 {
                let fields = of_text(&records, first);
                wrong.extend(wrong_extents(&format!("{version:?} {reading:?}: brought along"), &fields, (WIDTH, HEIGHT)));
            }
        }
    }
    assert_none(&wrong);
}

/// The other cases are a caller's who lays the text out anew, once with a width
/// of zero.
#[test]
fn a_changed_multiline_text_has_its_extents_twice() {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let made = add(&mut doc, text(1.0, (WIDTH, HEIGHT)));
    let file = write(&doc);
    let mut wrong = Vec::new();
    for reading in READINGS {
        let mut doc = read(&file, reading);
        text_mut(&mut doc, made).value = "other words".into();
        let fields = of_text(&Records::of(&write(&doc)), made);
        wrong.extend(wrong_extents(&format!("{reading:?}: other words"), &fields, (WIDTH, HEIGHT)));

        for size in [(61.0, 5.5), (0.0, 5.5)] {
            let mut doc = read(&file, reading);
            let text = text_mut(&mut doc, made);
            (text.extents_width, text.extents_height) = size;
            let fields = of_text(&Records::of(&write(&doc)), made);
            wrong.extend(wrong_extents(&format!("{reading:?}: other extents"), &fields, size));
        }
    }
    assert_none(&wrong);
}

/// Texts that AutoCAD wrote, two without columns and one with them: it has the
/// pair twice, and so has the changed text.
#[test]
fn a_changed_multiline_text_of_autocads_keeps_its_extents_twice() {
    let drawings: [(&[u8], &[u64]); 2] = [
        (include_bytes!("fixtures/issue177/annotative_2018.dwg"), &[0x2F2, 0x2FE]),
        (include_bytes!("fixtures/annotative-mtext-columns/annotative-columns-2018.dwg"), &[0x4D]),
    ];
    let mut wrong = Vec::new();
    for (file, texts) in drawings {
        let before = Records::of(file);
        for text in texts.iter().copied().map(Handle::new) {
            let had = of_text(&before, text);
            let size = (had.first.extents_width, had.first.extents_height);
            assert!(size.0 > 0.0 && size.1 > 0.0 && size.0 != size.1, "{text:X}: {size:?}");
            assert_eq!(wrong_extents("the source", &had, size), None);
            for reading in READINGS {
                let mut doc = read(file, reading);
                text_mut(&mut doc, text).value = "other words".into();
                let has = of_text(&Records::of(&write(&doc)), text);
                wrong.extend(wrong_extents(&format!("{text:X} {reading:?}"), &has, size));
            }
        }
    }
    assert_none(&wrong);
}

// ── A text inside another object ────────────────────────────────────────────

/// A block with the definition of an attribute of several lines, a reference to
/// it with the attribute, and a position marker with a text. No two of the texts
/// have the same size.
struct Hosts {
    doc: CadDocument,
    definition: Handle,
    insert: Handle,
    attribute: Handle,
    marker: Handle,
}

const INSIDE: [(f64, f64); 3] = [(WIDTH, HEIGHT), (HEIGHT, WIDTH), (91.0, 17.0)];

fn hosts(is_annotative: bool) -> Hosts {
    let inside = |size| {
        let mut text = text(1.0, size);
        text.is_annotative = is_annotative;
        Some(Box::new(text))
    };
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let block = add_block(&mut doc, "Title");
    let mut definition = AttributeDefinition::new("NOTES".into(), "Notes".into(), "one line".into());
    definition.common.owner_handle = block;
    definition.is_multiline = true;
    definition.mtext_flag = MTextFlag::MultiLine;
    definition.embedded_mtext = inside(INSIDE[0]);
    let definition = doc.add_entity(EntityType::AttributeDefinition(Box::new(definition))).unwrap();
    let mut held = AttributeEntity::new("NOTES".into(), "one line".into());
    held.is_multiline = true;
    held.mtext_flag = MTextFlag::MultiLine;
    held.embedded_mtext = inside(INSIDE[1]);
    held.common.handle = doc.allocate_handle();
    let attribute = held.common.handle;
    let mut insert = Insert::new("Title", Vector3::ZERO);
    insert.attributes.push(held);
    let insert = doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
    let marker = add_marker(&mut doc, inside(INSIDE[2]).map(|text| *text));
    Hosts { doc, definition, insert, attribute, marker }
}

fn add_marker(doc: &mut CadDocument, inside: Option<MText>) -> Handle {
    let data = GeoPositionMarkerData {
        class_version: 0,
        position: Vector3::new(1.0, 2.0, 0.0),
        radius: 3.0,
        notes: "one line".into(),
        landing_gap: 0.5,
        mtext_visible: true,
        text_alignment: 0,
        enable_frame_text: true,
        embedded_mtext: inside,
    };
    let marker = ExtendedEntity { common: EntityCommon::new(), data: ExtendedEntityData::GeoPositionMarker(data) };
    doc.add_entity(EntityType::Extended(Box::new(marker))).unwrap()
}

/// The text inside a marker as a caller has it.
fn text_in_marker(doc: &CadDocument, marker: Handle) -> &MText {
    let Some(EntityType::Extended(entity)) = doc.get_entity(marker) else {
        panic!("{marker:X} is no marker");
    };
    match &entity.data {
        ExtendedEntityData::GeoPositionMarker(marker) => marker.embedded_mtext.as_ref().expect("the text inside"),
        other => panic!("{other:?}"),
    }
}

/// What is wrong with an annotative text inside another object, which has its
/// extents once and nothing behind them.
fn wrong_annotative(what: &str, fields: &Fields, size: (f64, f64)) -> Option<String> {
    let first = (fields.first.extents_width, fields.first.extents_height);
    (first != size || fields.again.is_some())
        .then(|| format!("{what}, annotative: width and height are {first:?}, not {size:?}, and again {:?}", fields.again))
}

impl Hosts {
    fn with_sizes(&self) -> [(&'static str, Handle, (f64, f64)); 3] {
        [
            ("the definition", self.definition, INSIDE[0]),
            ("the attribute", self.attribute, INSIDE[1]),
            ("the marker", self.marker, INSIDE[2]),
        ]
    }

    fn fields(&self, records: &Records, host: Handle) -> Fields {
        of_text_inside(records, host, host == self.marker)
    }

    /// The text inside `host` as a caller has it.
    fn text_of<'d>(&self, doc: &'d CadDocument, host: Handle) -> &'d MText {
        if host == self.marker {
            return text_in_marker(doc, host);
        }
        let holder = if host == self.attribute { self.insert } else { host };
        let text = match doc.get_entity(holder) {
            Some(EntityType::AttributeDefinition(definition)) => definition.embedded_mtext.as_deref(),
            Some(EntityType::Insert(insert)) => insert.attributes[0].embedded_mtext.as_deref(),
            other => panic!("{other:?}"),
        };
        text.expect("the text inside")
    }

    /// The drawing with both pairs laid by hand in AutoCAD's order, whatever
    /// order a save gives them.
    fn as_autocad_writes_it(&self) -> Vec<u8> {
        let file = self.with_second_pair(false);
        let records = Records::of(&file);
        for (what, host, size) in self.with_sizes() {
            let fields = self.fields(&records, host);
            assert_eq!((fields.first.extents_width, fields.first.extents_height), size, "{what}: the source");
            if fields.again.is_some() {
                assert_eq!(wrong_extents(what, &fields, size), None, "the source");
            }
        }
        file
    }

    /// The drawing with the first pair in AutoCAD's order, and the second in it
    /// or the other way round.
    fn with_second_pair(&self, is_exchanged: bool) -> Vec<u8> {
        let file = write(&self.doc);
        let records = Records::of(&file);
        let real = |value: f64| format!("00{}", as_bits(&value.to_le_bytes()));
        let changed: Vec<_> = self
            .with_sizes()
            .into_iter()
            .filter_map(|(_, host, (width, height))| {
                let old = records.bytes(host.value());
                let mut record = old.to_vec();
                // Two short numbers of 1 stand before the first pair, and the
                // height of the rectangle before the second.
                let ones = "0100000001".repeat(2);
                let (one, two) = if is_exchanged { (height, width) } else { (width, height) };
                for (before, first, second) in [(ones, height, width), (real(20.0), one, two)] {
                    let wanted = [before.as_str(), &real(first), &real(second)].concat();
                    let other = [before.as_str(), &real(second), &real(first)].concat();
                    if as_bits(&record).contains(&other) {
                        record = with_bits(&record, &other, &wanted);
                    }
                }
                (record != old).then_some((host.value(), record))
            })
            .collect();
        if changed.is_empty() { file } else { with_changed(&file, &changed) }
    }
}

/// What a caller sees. An annotative text has the first pair alone.
#[test]
fn a_text_inside_another_object_is_read_with_its_own_width_and_height() {
    let mut wrong = Vec::new();
    for is_annotative in [false, true] {
        let hosts = hosts(is_annotative);
        let file = hosts.as_autocad_writes_it();
        for reading in READINGS {
            let doc = read(&file, reading);
            for (what, host, size) in hosts.with_sizes() {
                let text = hosts.text_of(&doc, host);
                let given = (text.extents_width, text.extents_height);
                if given != size {
                    wrong.push(format!(
                        "{reading:?}, annotative {is_annotative}: {what}: the width and the height are {given:?}, not {size:?}"
                    ));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The one other place where a caller's numbers go: groups 42 and 43 of the text
/// inside an attribute and inside a definition. A marker has neither in a DXF.
#[test]
fn a_dxf_of_a_dwg_has_the_width_and_the_height_of_a_text_inside_an_attribute() {
    let hosts = hosts(false);
    let file = hosts.as_autocad_writes_it();
    let mut wrong = Vec::new();
    for reading in READINGS {
        let dxf = DxfWriter::new(&read(&file, reading)).write_to_vec().expect("write DXF");
        let text = String::from_utf8(dxf).expect("text");
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        let (mut entity, mut is_inside, mut given) = ("", false, BTreeMap::new());
        for pair in lines.as_chunks::<2>().0 {
            match (pair[0], pair[1]) {
                ("0", name) => (entity, is_inside) = (name, false),
                ("101", "Embedded Object") => is_inside = true,
                (group @ ("42" | "43"), value) if is_inside => {
                    let before = given.insert((entity, group), value.parse::<f64>().expect("number"));
                    assert_eq!(before, None, "{entity} has group {group} once");
                }
                _ => {}
            }
        }
        for (entity, (width, height)) in [("ATTDEF", INSIDE[0]), ("ATTRIB", INSIDE[1])] {
            let [has_width, has_height] = ["42", "43"].map(|group| given.get(&(entity, group)).copied());
            if (has_width, has_height) != (Some(width), Some(height)) {
                wrong.push(format!("{reading:?}: {entity}: 42 is {has_width:?} and 43 {has_height:?}, not {width} and {height}"));
            }
        }
    }
    assert_none(&wrong);
}

/// Saved again with a change beside the text: of the block reference alone, by
/// which its attribute is made anew though nobody changed that, and of each
/// object itself.
#[test]
fn a_text_inside_another_object_keeps_its_extents_in_their_order() {
    let mut wrong = Vec::new();
    for is_annotative in [false, true] {
        let hosts = hosts(is_annotative);
        let file = hosts.as_autocad_writes_it();
        let before = Records::of(&file);
        for reading in READINGS {
            for is_each_changed in [false, true] {
                let mut doc = read(&file, reading);
                match doc.get_entity_mut(hosts.insert) {
                    Some(EntityType::Insert(insert)) => {
                        insert.insert_point = Vector3::new(4.0, 5.0, 6.0);
                        insert.attributes[0].common.invisible = is_each_changed;
                    }
                    other => panic!("{other:?}"),
                }
                if is_each_changed {
                    for changed in [hosts.definition, hosts.marker] {
                        doc.get_entity_mut(changed).expect("entity").common_mut().invisible = true;
                    }
                }
                let after = Records::of(&write(&doc));
                assert_ne!(after.bytes(hosts.insert.value()), before.bytes(hosts.insert.value()), "the reference");
                for (what, host, size) in hosts.with_sizes() {
                    let is_other = after.bytes(host.value()) != before.bytes(host.value());
                    assert!(is_other || !is_each_changed, "{what} is changed");
                    let fields = hosts.fields(&after, host);
                    let wrong_here = if is_annotative { wrong_annotative } else { wrong_extents };
                    wrong.extend(wrong_here(&format!("{reading:?}, each changed {is_each_changed}: {what}"), &fields, size));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// What a save gives a text that was never in a file, with nothing laid by hand:
/// a reading and a save that agree on a wrong order show here.
#[test]
fn a_new_text_inside_another_object_has_its_extents_in_their_order() {
    let mut wrong = Vec::new();
    for is_annotative in [false, true] {
        let hosts = hosts(is_annotative);
        let records = Records::of(&write(&hosts.doc));
        for (what, host, size) in hosts.with_sizes() {
            let wrong_here = if is_annotative { wrong_annotative } else { wrong_extents };
            wrong.extend(wrong_here(what, &hosts.fields(&records, host), size));
        }
    }
    assert_none(&wrong);
}

/// Alone among the three a marker has a text inside in the formats before AC1032
/// too, in the same layout: new, changed, and brought down from AC1032.
///
/// The order in these formats is not measured on a drawing of AutoCAD's. If one
/// says otherwise, this test turns and no other.
#[test]
fn a_text_inside_a_marker_of_ac1027_has_its_extents_in_the_same_order() {
    let size = INSIDE[2];
    let mut wrong = Vec::new();
    for from in [DxfVersion::AC1027, DxfVersion::AC1032] {
        let mut doc = CadDocument::with_version(from);
        let marker = add_marker(&mut doc, Some(text(1.0, size)));
        let file = write(&doc);
        wrong.extend(wrong_extents(&format!("{from:?}: new"), &of_text_inside(&Records::of(&file), marker, true), size));
        for reading in READINGS {
            let mut doc = read(&file, reading);
            let inside = text_in_marker(&doc, marker);
            let given = (inside.extents_width, inside.extents_height);
            if given != size {
                wrong.push(format!("{from:?} {reading:?}: the width and the height are {given:?}, not {size:?}"));
            }
            doc.version = DxfVersion::AC1027;
            doc.get_entity_mut(marker).expect("marker").common_mut().invisible = true;
            let records = Records::of(&write(&doc));
            assert_eq!(records.version, DxfVersion::AC1027);
            let fields = of_text_inside(&records, marker, true);
            wrong.extend(wrong_extents(&format!("{from:?} {reading:?}: changed, in AC1027"), &fields, size));
        }
    }
    assert_none(&wrong);
}

// ── What stands beside the extents ──────────────────────────────────────────

/// The version, the flag and the application stand before the block, and the
/// other fields of it are those of the first time.
fn assert_repeated(what: &str, fields: &Fields) {
    let again = fields.again.as_ref().unwrap_or_else(|| panic!("{what}: it has no second fields"));
    assert_eq!((again.version, again.flag, again.application), (4, true, 0), "{what}");
    let of = |sizes: &Sizes| (sizes.attachment, sizes.direction, sizes.insertion, sizes.rectangle);
    assert_eq!(of(&again.sizes), of(&fields.first), "{what}");
}

#[test]
fn control_the_other_fields_of_the_block_stay_as_they_are() {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let made = add(&mut doc, text(1.0, (WIDTH, HEIGHT)));
    let file = write(&doc);
    assert_repeated("new", &of_text(&Records::of(&file), made));
    for reading in READINGS {
        let mut doc = read(&file, reading);
        text_mut(&mut doc, made).insertion_point = Vector3::new(8.0, 9.0, 1.0);
        assert_repeated(&format!("{reading:?}: moved"), &of_text(&Records::of(&write(&doc)), made));
    }
    let hosts = hosts(false);
    let records = Records::of(&write(&hosts.doc));
    for (what, host, _) in hosts.with_sizes() {
        assert_repeated(what, &hosts.fields(&records, host));
    }
}

/// A text that was never laid out has no extents, and a save neither works them
/// out nor takes the rectangle's.
#[test]
fn control_a_multiline_text_without_extents_has_zeros_twice() {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let made = add(&mut doc, text(1.0, (0.0, 0.0)));
    let file = write(&doc);
    assert_eq!(wrong_extents("new", &of_text(&Records::of(&file), made), (0.0, 0.0)), None);
    for reading in READINGS {
        let mut doc = read(&file, reading);
        text_mut(&mut doc, made).value = "other words".into();
        let fields = of_text(&Records::of(&write(&doc)), made);
        assert_eq!(wrong_extents(&format!("{reading:?}: changed"), &fields, (0.0, 0.0)), None);
    }
}

/// An annotative text has its extents once and nothing behind them.
#[test]
fn control_an_annotative_multiline_text_has_its_extents_once() {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let mut annotative = text(1.0, (WIDTH, HEIGHT));
    annotative.is_annotative = true;
    let made = add(&mut doc, annotative);
    let file = write(&doc);
    let check = |file: &[u8], what: &str| {
        let fields = of_text(&Records::of(file), made);
        assert_eq!((fields.first.extents_width, fields.first.extents_height), (WIDTH, HEIGHT), "{what}");
        assert!(fields.again.is_none(), "{what}: it has the fields again: {:?}", fields.again);
    };
    check(&file, "new");
    for reading in READINGS {
        let mut doc = read(&file, reading);
        text_mut(&mut doc, made).value = "other words".into();
        check(&write(&doc), &format!("{reading:?}: changed"));
    }
}

/// The formats before have no such block: the record ends with the first
/// fields.
#[test]
fn control_a_multiline_text_before_ac1032_has_its_extents_once() {
    for version in [DxfVersion::AC1015, DxfVersion::AC1018, DxfVersion::AC1021, DxfVersion::AC1024, DxfVersion::AC1027] {
        let mut doc = CadDocument::with_version(version);
        let made = add(&mut doc, text(1.0, (WIDTH, HEIGHT)));
        let records = Records::of(&write(&doc));
        let (_, mut bits) = records.drawn(made.value());
        let data = read_mtext(&mut bits, DwgVersion::from_dxf_version(version).expect("format"), version);
        bits.check_error().expect("the text's fields");
        assert_eq!((data.extents_width, data.extents_height), (WIDTH, HEIGHT), "{version:?}");
        assert_eq!(bits.main_remaining_bits(), 0, "{version:?}: nothing stands behind them");
    }
}

/// A text that nobody changed goes back by its bytes, whatever they say: a text
/// by itself, one without extents, and two that AutoCAD wrote.
#[test]
fn control_a_multiline_text_that_nobody_changed_goes_back_by_its_bytes() {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let texts = [(WIDTH, HEIGHT), (0.0, 0.0)].map(|size| add(&mut doc, text(1.0, size)));
    let made = written_with_own_bits(&mut doc, &texts);
    let drawings: [(&[u8], Vec<Handle>); 2] = [
        (&made, texts.to_vec()),
        (include_bytes!("fixtures/issue177/annotative_2018.dwg"), [0x2F2, 0x2FE].map(Handle::new).to_vec()),
    ];
    for (file, texts) in drawings {
        let before = Records::of(file);
        for reading in READINGS {
            let after = Records::of(&write(&read(file, reading)));
            for text in &texts {
                assert_eq!(after.bytes(text.value()), before.bytes(text.value()), "{reading:?}: {text:X}");
            }
        }
    }
}

/// The same of a text inside another object. The second pair stands here in an
/// order that no save gives it, against a writer that makes the record of an
/// unchanged object anew, or puts its second pair right by the first.
#[test]
fn control_a_text_inside_an_object_that_nobody_changed_goes_back_by_its_bytes() {
    let hosts = hosts(false);
    let file = hosts.with_second_pair(true);
    let before = Records::of(&file);
    for (what, host, (width, height)) in hosts.with_sizes() {
        let fields = hosts.fields(&before, host);
        assert_eq!((fields.first.extents_width, fields.first.extents_height), (width, height), "{what}: the source");
        let again = fields.again.expect("a second pair").sizes;
        assert_eq!((again.extents_width, again.extents_height), (height, width), "{what}: the source");
    }
    let mut wrong = Vec::new();
    for reading in READINGS {
        let after = Records::of(&write(&read(&file, reading)));
        for (what, host, _) in hosts.with_sizes() {
            if after.bytes(host.value()) != before.bytes(host.value()) {
                wrong.push(format!("{reading:?}: {what} is another record"));
            }
        }
    }
    assert_none(&wrong);
}
