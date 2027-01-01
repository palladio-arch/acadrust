//! Before AC1021 a record of a table has a bit right behind its name: whether
//! something in the drawing used the entry when the drawing was last edited. A
//! drawing that is read and saved in the format it came in has that bit as it
//! was, for a layer, a linetype, a text style, a block record and an
//! application.
//!
//! The library's reader drops the bit for most of these, so it is read here
//! from both files' own bytes.

mod stored_records;

use acadrust::tables::{AppId, BlockRecord, Layer, LineType, TextStyle};
use acadrust::types::DxfVersion::{
    self, AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
};
use acadrust::{CadDocument, DxfWriter, Handle};
use stored_records::*;

/// The formats that have the bit.
const FORMATS: [DxfVersion; 4] = [AC1012, AC1014, AC1015, AC1018];
const LATER: [DxfVersion; 4] = [AC1021, AC1024, AC1027, AC1032];
const KINDS: [i16; 5] = [LAYER, LINETYPE, TEXT_STYLE, BLOCK_RECORD, APPLICATION];
/// The kinds of which the library writes the bit as 0 whatever it has read.
/// Applications have a field for it.
const WITHOUT_A_FIELD: [i16; 4] = [LAYER, LINETYPE, TEXT_STYLE, BLOCK_RECORD];

const R13: &str = "fixtures/proxy_r13_r14/oda_r13.dwg";
const R14: &str = "fixtures/proxy_r13_r14/oda_r14.dwg";
/// It is refused where it is read as it is stored, for another reason.
const SHORT_TRAILER: &str = "r2004_short_header_trailer.dwg";
/// The drawings of the repository in these formats, and how many records of the
/// five kinds have the bit set. Those of AC1015 have none. The one that
/// AutoCAD saved has it on every record.
const DRAWINGS: [(&str, usize); 14] = [
    (R13, 12),
    (R14, 12),
    ("fixtures/legacy_escapes/ac1015_ansi_936_cif.dwg", 0),
    ("fixtures/legacy_escapes/ac1015_ansi_936_mif.dwg", 0),
    ("fixtures/legacy_escapes/ac1015_held_0.dwg", 0),
    ("fixtures/legacy_escapes/ac1015_held_1.dwg", 0),
    ("fixtures/legacy_escapes/ac1015_held_2.dwg", 0),
    ("fixtures/legacy_escapes/ac1015_not_held.dwg", 0),
    ("fixtures/subentity-data/subentities-AC1015.dwg", 0),
    ("fixtures/legacy_escapes/ac1018_held_0.dwg", 0),
    ("fixtures/legacy_escapes/ac1018_held_1.dwg", 0),
    ("fixtures/legacy_escapes/ac1018_held_2.dwg", 0),
    ("fixtures/annotative-mtext-columns/annotative-columns-2004.dwg", 56),
    (SHORT_TRAILER, 1),
];

fn drawing(path: &str) -> Vec<u8> {
    std::fs::read(format!("tests/{path}")).unwrap_or_else(|error| panic!("{path}: {error}"))
}

/// A drawing with more than one record of each of the five kinds.
fn with_all_kinds(version: DxfVersion) -> CadDocument {
    let mut document = CadDocument::with_version(version);
    for name in ["Walls", "Doors"] {
        let mut layer = Layer::new(name);
        layer.handle = document.allocate_handle();
        document.layers.add(layer).unwrap();
        let mut style = TextStyle::new(name);
        style.handle = document.allocate_handle();
        document.text_styles.add(style).unwrap();
        let mut linetype = LineType::new(name);
        linetype.handle = document.allocate_handle();
        document.line_types.add(linetype).unwrap();
        let mut application = AppId::new(name);
        application.handle = document.allocate_handle();
        document.app_ids.add(application).unwrap();
        let mut block = BlockRecord::new(name);
        block.handle = document.allocate_handle();
        block.block_entity_handle = document.allocate_handle();
        block.block_end_handle = document.allocate_handle();
        document.block_records.add(block).unwrap();
    }
    document
}

fn set_flag(record: &mut Record) {
    let at = record.name_and_flag().1;
    record.bits[at] = true;
}

/// The bit set in every second record of these kinds: in each table one record
/// has it and one has not.
fn flagged(version: DxfVersion, kinds: &[i16]) -> Vec<u8> {
    let source = Stored::open(&write(&with_all_kinds(version)));
    let mut seen = [0; 128];
    let file = source.with_changed(|record| {
        if kinds.contains(&record.code) {
            let count = &mut seen[record.code as usize];
            *count += 1;
            if *count % 2 == 0 {
                set_flag(record);
            }
        }
    });
    for kind in KINDS {
        let flags = flags(&file, kind);
        assert!(flags.iter().any(|(_, set)| !set), "{version:?}, kind {kind}: a record without it");
        assert_eq!(flags.iter().any(|(_, set)| *set), kinds.contains(&kind), "{version:?}, kind {kind}");
    }
    file
}

/// The bit of each record of a kind, by its handle.
fn flags(file: &[u8], kind: i16) -> Vec<(u64, bool)> {
    let records = Stored::open(file).records();
    records.iter().filter(|record| record.code == kind).map(|record| (record.handle, record.flag())).collect()
}

/// The records of a kind that have `stated` in the source, and not in the
/// written file. The ordinary way of reading may leave a record out.
fn changed(what: &str, way: Way, source: &[u8], written: &[u8], kind: i16, stated: bool) -> Vec<String> {
    let written = flags(written, kind);
    let mut faults = Vec::new();
    for (handle, set) in flags(source, kind).into_iter().filter(|(_, set)| *set == stated) {
        match written.iter().find(|entry| entry.0 == handle) {
            Some((_, now)) if *now != set => {
                faults.push(format!("{what} {way:?}: record {handle:X} of kind {kind}: {set} became {now}"));
            }
            Some(_) => {}
            None => assert_eq!(way, Way::Ordinary, "{what}: record {handle:X} of kind {kind} is gone"),
        }
    }
    faults
}

fn check(kind: i16, stated: bool) {
    let mut faults = Vec::new();
    for version in FORMATS {
        let source = flagged(version, &KINDS);
        for way in WAYS {
            let written = write(&read(&source, way));
            assert_eq!(flags(&written, kind).len(), flags(&source, kind).len(), "{version:?} {way:?}: records");
            faults.extend(changed(&format!("{version:?}"), way, &source, &written, kind, stated));
        }
    }
    assert_none(&faults);
}

#[test]
fn a_layer_that_was_used_says_so_when_written() {
    check(LAYER, true);
}

#[test]
fn a_linetype_that_was_used_says_so_when_written() {
    check(LINETYPE, true);
}

#[test]
fn a_text_style_that_was_used_says_so_when_written() {
    check(TEXT_STYLE, true);
}

#[test]
fn a_block_record_that_was_used_says_so_when_written() {
    check(BLOCK_RECORD, true);
}

/// Applications have the bit in a field of their own.
#[test]
fn control_an_application_that_was_used_says_so_when_written() {
    check(APPLICATION, true);
}

/// The records of the repository's own drawings that have the bit set.
#[test]
fn the_used_records_of_the_repositorys_drawings_say_so_when_written() {
    let mut faults = Vec::new();
    for (path, count) in DRAWINGS {
        let source = drawing(path);
        let set: usize = KINDS.iter().map(|&kind| flags(&source, kind).iter().filter(|(_, set)| *set).count()).sum();
        assert_eq!(set, count, "{path}: records with the bit");
        for way in WAYS.into_iter().filter(|&way| way == Way::Ordinary || path != SHORT_TRAILER) {
            let written = write(&read(&source, way));
            for kind in KINDS {
                for stated in [true, false] {
                    faults.extend(changed(path, way, &source, &written, kind, stated));
                }
            }
        }
    }
    assert_none(&faults);
}

/// The library's own linetypes and its own text style stand in the tables while
/// the ordinary way reads the records of a file, each under a handle that
/// another record of the file can have.
#[test]
fn a_used_record_under_the_handle_of_one_of_the_librarys_own_says_so_when_written() {
    let mut faults = Vec::new();
    for version in FORMATS {
        let mut document = with_all_kinds(version);
        let [first, last] = ["Continuous", "ByBlock"].map(|name| document.line_types.get(name).unwrap().handle);
        assert!(first.value() < last.value());
        document.line_types.get_mut("ByBlock").unwrap().handle = first;
        document.line_types.get_mut("Continuous").unwrap().handle = last;
        let own = document.text_styles.get("Standard").unwrap().handle;
        document.text_styles.get_mut("Standard").unwrap().handle = document.allocate_handle();
        document.text_styles.get_mut("Walls").unwrap().handle = own;
        let source = Stored::open(&write(&document)).with_changed(|record| {
            if [LINETYPE, TEXT_STYLE].contains(&record.code) {
                set_flag(record);
            }
        });
        let used = |kind, handle: Handle| flags(&source, kind).contains(&(handle.value(), true));
        assert!(used(LINETYPE, first) && used(LINETYPE, last) && used(TEXT_STYLE, own), "{version:?}: the source");
        for way in WAYS {
            let written = write(&read(&source, way));
            for kind in [LINETYPE, TEXT_STYLE] {
                assert_eq!(flags(&written, kind).len(), flags(&source, kind).len(), "{version:?} {way:?}: records");
                faults.extend(changed(&format!("{version:?}"), way, &source, &written, kind, true));
            }
        }
    }
    assert_none(&faults);
}

/// The bit of each record is the source's in what `save` makes of the drawing.
fn check_after(save: impl Fn(CadDocument) -> Vec<u8>) {
    let mut faults = Vec::new();
    for version in FORMATS {
        let source = flagged(version, &KINDS);
        for way in WAYS {
            let written = save(read(&source, way));
            for kind in WITHOUT_A_FIELD {
                assert_eq!(flags(&written, kind).len(), flags(&source, kind).len(), "{version:?} {way:?}: records");
                for stated in [true, false] {
                    faults.extend(changed(&format!("{version:?}"), way, &source, &written, kind, stated));
                }
            }
        }
    }
    assert_none(&faults);
}

/// The two entries of each table that are not the library's own: one of them
/// has the bit.
#[test]
fn a_renamed_record_keeps_whether_it_was_used() {
    check_after(|mut document| {
        for (old, new) in [("Walls", "Inner walls"), ("Doors", "Outer doors")] {
            document.layers.rename(old, new).unwrap();
            document.line_types.rename(old, new).unwrap();
            document.text_styles.rename(old, new).unwrap();
            document.block_records.rename(old, new).unwrap();
        }
        write(&document)
    });
}

#[test]
fn a_record_of_which_another_value_is_changed_keeps_whether_it_was_used() {
    check_after(|mut document| {
        for name in ["Walls", "Doors"] {
            document.layers.get_mut(name).unwrap().flags.locked = true;
            document.line_types.get_mut(name).unwrap().description = "changed".into();
            document.text_styles.get_mut(name).unwrap().width_factor = 0.75;
            document.block_records.get_mut(name).unwrap().description = "changed".into();
        }
        write(&document)
    });
}

#[test]
fn a_record_of_a_cloned_document_keeps_whether_it_was_used() {
    check_after(|document| write(&document.clone()));
}

/// Beside records that have the bit, those without it stay without.
#[test]
fn control_a_record_that_was_not_used_does_not_come_to_say_so() {
    for kind in KINDS {
        check(kind, false);
    }
}

/// A record that a caller adds has no bit set, also under the handle of one
/// that had it.
#[test]
fn control_a_record_that_a_caller_adds_does_not_say_that_it_was_used() {
    for version in FORMATS {
        let source = flagged(version, &KINDS);
        let had = |kind: i16, handle: Handle| flags(&source, kind).contains(&(handle.value(), true));
        for way in WAYS {
            let mut document = read(&source, way);
            let mut added = Vec::new();
            for reused in [true, false] {
                let name = format!("Added {reused}");
                macro_rules! add {
                    ($table:ident, $entry:expr, $kind:expr) => {{
                        let mut entry = $entry;
                        entry.handle = if reused {
                            let taken = document.$table.iter()
                                .find(|entry| had($kind, entry.handle) && ["Walls", "Doors"].contains(&entry.name.as_str()));
                            let taken = taken.expect("an added record with the bit").name.clone();
                            document.$table.remove(&taken).unwrap().handle
                        } else {
                            document.allocate_handle()
                        };
                        added.push(($kind, entry.handle.value()));
                        document.$table.add(entry).unwrap();
                    }};
                }
                add!(layers, Layer::new(&name), LAYER);
                add!(line_types, LineType::new(&name), LINETYPE);
                add!(text_styles, TextStyle::new(&name), TEXT_STYLE);
                add!(app_ids, AppId::new(&name), APPLICATION);
            }
            let mut block = BlockRecord::new("Added block");
            block.handle = document.allocate_handle();
            block.block_entity_handle = document.allocate_handle();
            block.block_end_handle = document.allocate_handle();
            added.push((BLOCK_RECORD, block.handle.value()));
            document.block_records.add(block).unwrap();
            let written = write(&document);
            for (kind, handle) in added {
                assert!(
                    flags(&written, kind).contains(&(handle, false)),
                    "{version:?} {way:?}: the added record {handle:X} of kind {kind}"
                );
            }
        }
    }
}

#[test]
fn control_a_new_drawing_does_not_say_that_its_records_were_used() {
    for version in FORMATS {
        let file = write(&with_all_kinds(version));
        for kind in KINDS {
            assert!(flags(&file, kind).iter().all(|(_, set)| !set), "{version:?}, kind {kind}");
        }
    }
}

/// A save in another format is the same file whether the source had the bit or
/// not, for the four kinds that have no field for it.
#[test]
fn control_a_save_in_another_format_does_not_have_the_bit() {
    for source in FORMATS {
        let plain = write(&with_all_kinds(source));
        let flagged = flagged(source, &WITHOUT_A_FIELD);
        for way in WAYS {
            for version in FORMATS.into_iter().chain(LATER).filter(|&version| version != source) {
                let what = format!("{source:?} {way:?} as {version:?}");
                assert!(saved_as(&flagged, way, version) == saved_as(&plain, way, version), "{what}");
            }
        }
    }
}

/// The later formats have one number in the place of the bit and what follows
/// it. Their records of these kinds come back bit for bit.
#[test]
fn control_the_records_of_the_formats_without_the_bit_are_written_as_read() {
    for version in LATER {
        let source = write(&with_all_kinds(version));
        for way in WAYS {
            let written = Stored::open(&write(&read(&source, way))).records();
            for record in Stored::open(&source).records() {
                if KINDS.contains(&record.code) {
                    assert!(written.contains(&record), "{version:?} {way:?}: record {:X}", record.handle);
                }
            }
        }
    }
}

/// What group 70 has for each entry of a table of a DXF.
fn dxf_flags(dxf: &[u8], table: &str) -> Vec<i32> {
    let text = String::from_utf8_lossy(dxf);
    let lines: Vec<_> = text.lines().map(str::trim).collect();
    let pairs: Vec<_> = lines.as_chunks::<2>().0.iter().map(|pair| (pair[0], pair[1])).collect();
    // An entry's own groups follow the group 0 that names it.
    let names = pairs.iter().filter(|pair| pair.0 == "0").map(|pair| pair.1);
    let bodies = pairs.split(|pair| pair.0 == "0").skip(1);
    names
        .zip(bodies)
        .filter(|(name, _)| *name == table)
        .map(|(_, body)| body.iter().find(|pair| pair.0 == "70").map_or(0, |pair| pair.1.parse().unwrap()))
        .collect()
}

/// A DXF is as before: it says that applications were used, and not that the
/// others were.
#[test]
fn control_a_dxf_has_the_bit_for_applications_alone() {
    for version in FORMATS {
        let plain = write(&with_all_kinds(version));
        for way in WAYS {
            let dxf = |file: &[u8]| DxfWriter::new(&read(file, way)).write_to_vec().expect("write a DXF");
            assert!(dxf(&flagged(version, &WITHOUT_A_FIELD)) == dxf(&plain), "{version:?} {way:?}");
            let source = flagged(version, &[APPLICATION]);
            let used = flags(&source, APPLICATION).iter().filter(|(_, set)| *set).count();
            let stated = dxf_flags(&dxf(&source), "APPID");
            assert_eq!(stated.iter().filter(|&&flags| flags & 64 != 0).count(), used, "{version:?} {way:?}: {stated:?}");
        }
    }
}
