//! Before AC1021 a text is a length and that many bytes. Some programs count a
//! zero behind the last letter, AutoCAD among them, and others do not; in no
//! drawing are the two mixed. A drawing that is read and saved in one of these
//! formats has its texts as the program that wrote it stores them.
//!
//! The library's reader takes the zeros away, so both files are read here by
//! their bits. The texts of the drawing's settings have tests of their own,
//! beside the reader of the settings.

mod stored_records;

use std::collections::HashSet;

use acadrust::entities::{EntityType, Table, Text as TextEntity};
use acadrust::objects::{Dictionary, ObjectType, XRecord};
use acadrust::tables::{
    linetype::LineTypeComplexContent, AppId, BlockRecord, DimStyle, Layer, LineType, LineTypeComplexData,
    LineTypeElement, TextStyle, Ucs, View,
};
use acadrust::types::DxfVersion::{
    self, AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
};
use acadrust::types::{Color, Vector3};
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::CadDocument;
use stored_records::*;

/// The formats in which a text is stored so.
const FORMATS: [DxfVersion; 4] = [AC1012, AC1014, AC1015, AC1018];
const LATER: [DxfVersion; 4] = [AC1021, AC1024, AC1027, AC1032];
/// The one drawing of the repository in these formats that AutoCAD saved.
const COLUMNS_2004: &str = "tests/fixtures/annotative-mtext-columns/annotative-columns-2004.dwg";
/// What a text has that is no letter of ASCII: the byte 80 in the code page of
/// 1252 and 88 in that of 1251.
const PRICE: &str = "Preis €";
const NOTE: &str = "A note beside the wall";
const IN_EXTENDED_DATA: &str = "in extended data";
const IN_A_RECORD: &str = "in a record of data";
const IN_A_DASH: &str = "GAS";
const IN_A_CELL: &str = "in a cell of a table";
const DATA: &str = "Data";

/// A drawing with a record of each kind that a table has, a dictionary, a drawn
/// text, and the texts that are stored in another way.
fn drawing(version: DxfVersion) -> CadDocument {
    let mut document = CadDocument::with_version(version);
    document.header.code_page = "ANSI_1252".into();
    document.header.menu_name = "acad".into();
    macro_rules! add {
        ($table:ident, $entry:expr) => {{
            let mut entry = $entry;
            entry.handle = document.allocate_handle();
            let handle = entry.handle;
            document.$table.add(entry).unwrap();
            handle
        }};
    }
    add!(layers, Layer::new("Walls"));
    add!(layers, Layer::new(PRICE));
    let style = add!(text_styles, TextStyle { font_file: "romans.shx".into(), ..TextStyle::new("Notes") });
    add!(app_ids, AppId::new("OWN_APPLICATION"));
    add!(dim_styles, DimStyle { dimpost: "<> cm".into(), ..DimStyle::new("Outside") });
    add!(views, View::new("From above"));
    add!(ucss, Ucs::new("Turned"));
    let mut dash = LineTypeElement::dash(0.0);
    let content = LineTypeComplexContent::Text { text: IN_A_DASH.into() };
    dash.complex = Some(LineTypeComplexData { content, style_handle: style, ..Default::default() });
    let mut linetype = LineType::new("Gas line");
    linetype.description = "Gas line ----GAS----".into();
    linetype.elements = vec![dash, LineTypeElement::space(1.0)];
    linetype.pattern_length = 1.0;
    add!(line_types, linetype);
    let mut block = BlockRecord::new("Door");
    block.handle = document.allocate_handle();
    block.block_entity_handle = document.allocate_handle();
    block.block_end_handle = document.allocate_handle();
    document.block_records.add(block).unwrap();

    let root = document.header.named_objects_dict_handle;
    let mut record = XRecord::named(DATA);
    record.handle = document.allocate_handle();
    record.add_string(1, IN_A_RECORD);
    let mut dictionary = Dictionary::new();
    dictionary.handle = document.allocate_handle();
    dictionary.owner = root;
    dictionary.add_entry(DATA, record.handle);
    record.owner = dictionary.handle;
    document.named_objects_dictionary_mut().unwrap().add_entry("OWN_RECORDS", dictionary.handle);
    document.objects.insert(record.handle, ObjectType::XRecord(record));
    document.objects.insert(dictionary.handle, ObjectType::Dictionary(dictionary));

    let mut note = TextEntity::with_value(NOTE, Vector3::new(1.0, 2.0, 0.0));
    let mut data = ExtendedDataRecord::new("OWN_APPLICATION");
    data.add_value(XDataValue::String(IN_EXTENDED_DATA.into()));
    note.common.extended_data.add_record(data);
    document.add_entity(EntityType::Text(Box::new(note))).unwrap();
    document.summary_info.title = "The title".into();
    document
}

fn open_drawing(version: DxfVersion) -> Vec<u8> {
    write(&drawing(version))
}

fn closed_drawing(version: DxfVersion) -> Vec<u8> {
    closed(&open_drawing(version))
}

/// The caller changes the drawn text, so that its record is written anew, but
/// not what it says.
fn recolour_note(document: &mut CadDocument) {
    let is_note = |entity: &&EntityType| matches!(entity, EntityType::Text(text) if text.value == NOTE);
    let handle = document.entities().find(is_note).expect("the note").common().handle;
    document.get_entity_mut(handle).unwrap().common_mut().color = Color::Index(3);
}

fn letters_of(text: &Text) -> String {
    String::from_utf8_lossy(&text.letters).into_owned()
}

/// The texts of the source that the written file does not have as they were, of
/// the records for which `asked` holds.
fn lost(what: &str, source: &[u8], written: &[u8], asked: impl Fn(&Record) -> bool) -> Vec<String> {
    let known = Texts::of(source);
    let asked: HashSet<_> =
        Stored::open(source).records().iter().filter(|record| asked(record)).map(|record| record.handle).collect();
    let stated: Vec<_> = known.in_records(source).into_iter().filter(|text| asked.contains(&text.handle)).collect();
    assert!(!stated.is_empty(), "{what}: the source has such texts");
    let found = known.in_records(written);
    stated
        .iter()
        .filter(|text| !found.contains(text))
        .map(|text| format!("{what}: {:?} in {:X} is not written as {}", letters_of(text), text.handle,
            if text.closed { "a closed text" } else { "an open one" }))
        .collect()
}

/// Every text of these records is closed in the save, as in the source.
fn check(asked: impl Fn(&Record) -> bool) {
    let mut faults = Vec::new();
    for version in FORMATS {
        let source = closed_drawing(version);
        for way in WAYS {
            let mut document = read(&source, way);
            recolour_note(&mut document);
            faults.extend(lost(&format!("{version:?} {way:?}"), &source, &write(&document), &asked));
        }
    }
    assert_none(&faults);
}

/// The seven kinds that real drawings were asked for, and two more.
#[test]
fn the_names_of_tables_records_keep_their_closing_zero() {
    for version in FORMATS {
        let records = Stored::open(&open_drawing(version)).records();
        for kind in TABLE_RECORDS {
            assert!(records.iter().any(|record| record.code == kind), "{version:?}: a record of kind {kind}");
        }
    }
    check(|record| TABLE_RECORDS.contains(&record.code));
}

#[test]
fn the_names_of_a_dictionarys_entries_keep_their_closing_zero() {
    check(|record| record.code == DICTIONARY);
}

/// Layouts, styles that are objects, and what else a new drawing holds.
#[test]
fn the_texts_of_the_other_objects_keep_their_closing_zero() {
    check(|record| record.own.is_some() && record.code != DICTIONARY && !TABLE_RECORDS.contains(&record.code));
}

#[test]
fn a_text_of_a_drawn_record_that_is_written_anew_keeps_its_closing_zero() {
    check(|record| record.own.is_none());
}

#[test]
fn the_three_texts_of_a_class_keep_their_closing_zero() {
    let mut faults = Vec::new();
    for version in FORMATS {
        let source = closed_drawing(version);
        let stated = Texts::of(&source).in_classes(&source);
        assert_eq!(stated.len(), 3 * Stored::open(&source).classes().len(), "{version:?}: three for each class");
        for way in WAYS {
            let found = Texts::of(&source).in_classes(&write(&read(&source, way)));
            if found != stated {
                let open = found.iter().filter(|text| !text.closed).count();
                faults.push(format!("{version:?} {way:?}: {open} of {} texts are not closed", found.len()));
            }
        }
    }
    assert_none(&faults);
}

/// A drawing that AutoCAD saved: every text of its records and its classes. The
/// ordinary way of reading puts some of its records together anew, and leaves
/// others out.
#[test]
fn every_text_of_a_drawing_of_autocads_keeps_its_closing_zero() {
    let source = std::fs::read(COLUMNS_2004).unwrap();
    let known = Texts::of(&source);
    let texts = known.in_records(&source);
    let open: Vec<_> = texts.iter().filter(|text| !text.closed).map(|text| (text.handle, letters_of(text))).collect();
    assert!(open.is_empty(), "the source has open texts: {open:?}");
    assert!(texts.len() > 400, "{} texts are found", texts.len());
    assert_eq!(known.in_classes(&source).len(), 798);
    let mut faults = Vec::new();
    for way in WAYS {
        let written = write(&read(&source, way));
        let found = known.in_records(&written);
        if way == Way::Stored {
            faults.extend(lost("as stored", &source, &written, |_| true));
            assert_eq!(found.len(), texts.len(), "as stored: the texts");
        }
        for (part, found) in [("records", found), ("classes", known.in_classes(&written))] {
            let open = found.iter().filter(|text| !text.closed).count();
            if open > 0 {
                faults.push(format!("{way:?}: {open} of {} texts of the {part} are not closed", found.len()));
            }
        }
    }
    assert_none(&faults);
}

/// A text that is changed, and those of a record that is added, are stored as
/// the drawing's others are.
#[test]
fn a_changed_and_an_added_text_are_closed_as_the_drawings_others_are() {
    let mut faults = Vec::new();
    for version in FORMATS {
        for way in WAYS {
            let mut document = read(&closed_drawing(version), way);
            document.layers.rename("Walls", "Inner walls").unwrap();
            let mut layer = Layer::new("Added");
            layer.handle = document.allocate_handle();
            document.layers.add(layer).unwrap();
            let written = write(&document);
            for text in Texts::of(&written).in_records(&written) {
                if ["Inner walls", "Added"].contains(&letters_of(&text).as_str()) && !text.closed {
                    faults.push(format!("{version:?} {way:?}: {:?} is not closed", letters_of(&text)));
                }
            }
        }
    }
    assert_none(&faults);
}

/// Also in another format in which a text is stored so.
#[test]
fn texts_stay_closed_in_a_save_in_another_format_before_ac1021() {
    let mut faults = Vec::new();
    for version in FORMATS {
        let source = closed_drawing(version);
        for way in WAYS {
            for target in FORMATS.into_iter().filter(|&target| target != version) {
                let written = saved_as(&source, way, target);
                let known = Texts::of(&written);
                for (part, found) in [("records", known.in_records(&written)), ("classes", known.in_classes(&written))] {
                    assert!(!found.is_empty());
                    let open = found.iter().filter(|text| !text.closed).count();
                    if open > 0 {
                        faults.push(format!("{version:?} {way:?} as {target:?}: {open} of {} texts of the {part}", found.len()));
                    }
                }
            }
        }
    }
    assert_none(&faults);
}

/// No text of the file is closed.
fn assert_open(what: &str, file: &[u8]) {
    let known = Texts::of(file);
    for (part, found) in [("records", known.in_records(file)), ("classes", known.in_classes(file))] {
        assert!(!found.is_empty(), "{what}: texts of the {part}");
        let closed: Vec<_> = found.iter().filter(|text| text.closed).map(letters_of).collect();
        assert!(closed.is_empty(), "{what}: closed texts of the {part}: {closed:?}");
    }
}

#[test]
fn control_a_drawing_whose_texts_have_no_zero_gets_none() {
    for version in FORMATS {
        let source = open_drawing(version);
        assert_open(&format!("{version:?}, the source"), &source);
        for way in WAYS {
            let mut document = read(&source, way);
            recolour_note(&mut document);
            let written = write(&document);
            assert_open(&format!("{version:?} {way:?}"), &written);
            assert_eq!(lost(&format!("{version:?} {way:?}"), &source, &written, |_| true), [""; 0]);
        }
    }
}

/// A drawing of which one table's record is named without the zero, among texts
/// that all have it, gets none where a record is written anew: no program is
/// known to write such a drawing, and nobody can say how it would store another
/// text. A record that goes back by its bytes keeps what it has.
#[test]
fn control_a_drawing_that_mixes_the_two_gets_no_closing_zero_in_a_new_record() {
    for version in FORMATS {
        let source = Stored::open(&closed_drawing(version)).with_changed(|record| {
            if record.code == LAYER {
                let (name, end) = record.name_and_flag();
                if name == b"Walls\0" {
                    record.replace(record.own.unwrap()..end, &text(b"Walls", false));
                }
            }
        });
        for way in WAYS {
            let mut document = read(&source, way);
            recolour_note(&mut document);
            let written = write(&document);
            let what = format!("{version:?} {way:?}");
            let known = Texts::of(&written);
            assert!(known.in_classes(&written).iter().all(|text| !text.closed), "{what}: the classes");
            let (before, after) = (Stored::open(&source), Stored::open(&written));
            let texts = known.in_records(&written);
            let note = texts.iter().find(|text| text.letters == NOTE.as_bytes()).expect("the note");
            for text in texts.iter().filter(|text| text.closed) {
                let record = after.record(text.handle);
                let is_new = text.handle == note.handle || [&TABLE_RECORDS[..], &[DICTIONARY]].concat().contains(&record.code);
                assert!(!is_new, "{what}: {:?} is closed in a record that is written anew", letters_of(text));
                assert!(record == before.record(text.handle), "{what}: {:?} is closed in a changed record", letters_of(text));
            }
        }
    }
}

/// The number of a text's bytes has no room for more than 32767. A text of that
/// length is written without the zero, and one that is a letter shorter with it.
#[test]
fn control_a_text_of_the_greatest_length_is_not_closed() {
    const GREATEST: usize = i16::MAX as usize;
    for version in FORMATS {
        for way in WAYS {
            for (letters, end) in [(GREATEST, b'a'), (GREATEST - 1, 0)] {
                let mut document = read(&closed_drawing(version), way);
                let is_note = |entity: &&EntityType| matches!(entity, EntityType::Text(text) if text.value == NOTE);
                let handle = document.entities().find(is_note).expect("the note").common().handle;
                let Some(EntityType::Text(note)) = document.get_entity_mut(handle) else { panic!("the note") };
                note.value = "a".repeat(letters);
                let written = write(&document);
                let what = format!("{version:?} {way:?}, {letters} letters");
                let record = Stored::open(&written).record(handle.value());
                let begins = [short(i16::MAX), bits_of(b"aaaa")].concat();
                let at = record.bits.windows(begins.len()).position(|bits| bits == begins).expect(&what);
                let stored = Walk::new(&record.bits, at).text();
                assert_eq!((stored.len(), stored.last()), (GREATEST, Some(&end)), "{what}: the bytes");
                let again = read(&written, way);
                let Some(EntityType::Text(note)) = again.get_entity(handle) else { panic!("{what}: the note") };
                assert_eq!(note.value.len(), letters, "{what}: read again");
            }
        }
    }
}

#[test]
fn control_a_new_drawing_has_no_closing_zero() {
    for version in FORMATS {
        assert_open(&format!("{version:?}"), &write(&drawing(version)));
    }
}

/// Of a drawing from AC1021 or later nobody can say how its texts would be
/// closed.
#[test]
fn control_a_later_drawing_saved_in_an_earlier_format_has_no_closing_zero() {
    for version in LATER {
        let source = open_drawing(version);
        for way in WAYS {
            for target in FORMATS {
                assert_open(&format!("{version:?} {way:?} as {target:?}"), &saved_as(&source, way, target));
            }
        }
    }
}

/// From AC1021 on the records of the tables, whose names stand apart there, and
/// the dictionaries come back bit for bit.
#[test]
fn control_the_later_formats_are_written_as_read() {
    for version in LATER {
        let source = open_drawing(version);
        for way in WAYS {
            let written = write(&read(&source, way));
            let found = Stored::open(&written).records();
            for record in Stored::open(&source).records() {
                if TABLE_RECORDS.contains(&record.code) || record.code == DICTIONARY {
                    assert!(found.contains(&record), "{version:?} {way:?}: record {:X}", record.handle);
                }
            }
            assert!(section(&written, CLASSES) == section(&source, CLASSES), "{version:?} {way:?}: the classes");
        }
    }
}

/// A closed drawing saved in a format from AC1021 on is the same file as an open
/// one.
#[test]
fn control_a_closed_drawing_saved_in_a_later_format_is_as_before() {
    for version in FORMATS {
        let [open, closed] = [open_drawing(version), closed_drawing(version)];
        for way in WAYS {
            for target in LATER {
                let what = format!("{version:?} {way:?} as {target:?}");
                assert!(saved_as(&open, way, target) == saved_as(&closed, way, target), "{what}");
            }
        }
    }
}

/// Whether the bytes stand anywhere among the bits.
fn holds(bits: &[bool], bytes: &[u8]) -> bool {
    let sought = bits_of(bytes);
    bits.windows(sought.len()).any(|window| window == sought)
}

/// Extended data and the data of an XRECORD have never a zero. They come back
/// bit for bit beside texts that are closed.
#[test]
fn control_the_two_other_ways_of_storing_a_text_are_left_alone() {
    for version in FORMATS {
        let source = closed_drawing(version);
        let records = Stored::open(&source).records();
        for way in WAYS {
            let mut document = read(&source, way);
            recolour_note(&mut document);
            let written = Stored::open(&write(&document)).records();
            let now = |handle| written.iter().find(|record| record.handle == handle).expect("the record");
            let (mut extended, mut data) = (0, 0);
            for record in &records {
                let what = format!("{version:?} {way:?}: record {:X}", record.handle);
                let stated = &record.bits[record.extended.clone()];
                if holds(stated, IN_EXTENDED_DATA.as_bytes()) {
                    let now = now(record.handle);
                    assert_eq!(shown(&now.bits[now.extended.clone()]), shown(stated), "{what}: extended data");
                    extended += 1;
                }
                if record.code == XRECORD || holds(&record.bits, IN_A_RECORD.as_bytes()) {
                    assert_eq!(now(record.handle).bits, record.bits, "{what}: its data");
                    data += 1;
                }
            }
            assert!(extended == 1 && data >= 1, "{version:?} {way:?}: {extended} and {data}");
        }
    }
}

/// An empty text has the length 0 in a closed drawing too: the second font file
/// of each text style, and the description of a linetype.
#[test]
fn control_an_empty_text_keeps_the_length_zero() {
    let empty = short(0);
    for version in FORMATS {
        let source = closed_drawing(version);
        for way in WAYS {
            for (what, file) in [("the source", source.clone()), ("the save", write(&read(&source, way)))] {
                let (mut fonts, mut descriptions) = (0, 0);
                for record in Stored::open(&file).records() {
                    if ![TEXT_STYLE, LINETYPE].contains(&record.code) {
                        continue;
                    }
                    let mut walk = record.own();
                    match record.code {
                        TEXT_STYLE => {
                            walk.text();
                            walk.bit();
                            walk.short();
                            walk.take(3);
                            walk.doubles(3);
                            walk.byte();
                            walk.double();
                            walk.text();
                            fonts += 1;
                        }
                        LINETYPE if walk.text().starts_with(b"By") => {
                            walk.bit();
                            walk.short();
                            walk.bit();
                            descriptions += 1;
                        }
                        _ => continue,
                    }
                    assert_eq!(walk.take(2), empty, "{version:?} {way:?}, {what}: record {:X}", record.handle);
                }
                assert!(fonts > 1 && descriptions == 2, "{version:?} {way:?}, {what}: {fonts}, {descriptions}");
            }
        }
    }
}

/// The texts that a writer of their own closes are written as before: the text
/// of a linetype's dash and, in AC1018, the drawing's properties and the
/// statement of the program that saved it.
#[test]
fn control_a_text_with_a_writer_of_its_own_gets_no_second_zero() {
    for version in FORMATS {
        let sources = [open_drawing(version), closed_drawing(version)];
        for way in WAYS {
            let saves = [0, 1].map(|at| write(&read(&sources[at], way)));
            for save in &saves {
                // The dash has an area of 256 bytes, filled with zeros.
                let has_dash = |record: &&Record| record.code == LINETYPE && holds(&record.bits, b"GAS\0\0\0\0\0");
                assert_eq!(Stored::open(save).records().iter().filter(has_dash).count(), 1, "{version:?} {way:?}: the dash");
            }
            if version == AC1018 {
                for part in ["AcDb:SummaryInfo", "AcDb:AppInfo"] {
                    let [open, closed] = [&saves[0], &saves[1]].map(|save| section(save, part));
                    assert!(open == closed, "{version:?} {way:?}: {part}");
                }
            }
        }
    }
}

fn table() -> Table {
    let mut table = Table::new(Vector3::ZERO, 1, 1);
    assert!(table.set_cell_text(0, 0, IN_A_CELL));
    table
}

/// Before AC1021 the text of a table's cell is stored in the common way.
#[test]
fn a_text_in_a_cell_of_a_table_keeps_its_closing_zero() {
    let mut document = drawing(AC1018);
    let handle = document.add_entity(EntityType::Table(Box::new(table()))).unwrap();
    let source = closed(&write(&document));
    let mut faults = Vec::new();
    for way in WAYS {
        let mut document = read(&source, way);
        document.get_entity_mut(handle).unwrap().common_mut().color = Color::Index(3);
        let is_the_table = |record: &Record| record.handle == handle.value();
        faults.extend(lost(&format!("{way:?}"), &source, &write(&document), is_the_table));
    }
    assert_none(&faults);
}

/// The content of a table that is an object of its own, as a drawing of a later
/// format saved in AC1018 has it: there the cell's value has a writer of its own,
/// which closes it once in every drawing.
#[test]
fn control_a_value_in_a_tables_content_is_closed_once() {
    let mut document = drawing(AC1018);
    let mut content = table();
    content.common.handle = document.allocate_handle();
    content.common.owner_handle = document.header.named_objects_dict_handle;
    let handle = content.common.handle;
    document.named_objects_dictionary_mut().unwrap().add_entry("OWN_CONTENT", handle);
    document.objects.insert(handle, ObjectType::TableContent(Box::new(content)));
    let open = write(&document);
    for source in [closed(&open), open] {
        for way in WAYS {
            let mut document = read(&source, way);
            let Some(ObjectType::TableContent(content)) = document.objects.get_mut(&handle) else {
                panic!("{way:?}: the content of a table")
            };
            content.description = "Changed, so that it is written anew".into();
            let record = Stored::open(&write(&document)).record(handle.value());
            let holds = |bits: Bits| record.bits.windows(bits.len()).any(|window| window == bits);
            // Its length is stored in two bits and a byte, as that of another text.
            assert!(holds(text(IN_A_CELL.as_bytes(), true)), "{way:?}: closed once");
        }
    }
}

/// The code page alone is changed: a letter outside ASCII is written in the new
/// one, and it is the same letter when read again.
#[test]
fn control_a_text_follows_a_changed_code_page() {
    for version in FORMATS {
        for source in [open_drawing(version), closed_drawing(version)] {
            for way in WAYS {
                let mut document = read(&source, way);
                document.header.code_page = "ANSI_1251".into();
                let written = write(&document);
                let names: Vec<_> = Stored::open(&written).records().iter()
                    .filter(|record| record.code == LAYER)
                    .map(|record| record.name_and_flag().0)
                    .map(|name| name.strip_suffix(b"\0").map(<[u8]>::to_vec).unwrap_or(name)).collect();
                assert!(names.contains(&b"Preis \x88".to_vec()), "{version:?} {way:?}: {names:?}");
                let again = read(&written, way);
                assert!(again.layers.contains(PRICE), "{version:?} {way:?}: the letter");
                assert_eq!(again.header.code_page, "ANSI_1251");
            }
        }
    }
}
