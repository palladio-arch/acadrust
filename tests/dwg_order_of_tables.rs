//! The lists of a DWG drawing's text styles, line types, views, coordinate systems
//! and viewports have an order of their own, which is not that of the handles. It
//! is the same after a save, and a new record comes behind the others.

mod stored_records;

use acadrust::tables::{LineType, TableEntry, TextStyle, Ucs, VPort, View};
use acadrust::types::DxfVersion::{
    self, AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
};
use acadrust::CadDocument;
use stored_records::*;

const FORMATS: [DxfVersion; 8] = [
    AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
];
/// The records that hold the lists, and the kind of reference they list with.
const LISTS: [(&str, i16); 5] = [
    ("text styles", 52),
    ("line types", 56),
    ("views", 60),
    ("coordinate systems", 62),
    ("viewports", 64),
];
const OWNED: u8 = 2;

fn listed(list: &Record) -> Vec<(std::ops::Range<usize>, u64)> {
    let places = list.places_of_references().into_iter();
    let read = places.map(|place| (Walk::new(&list.bits, place.start).handle(), place));
    read.filter(|((kind, _), _)| *kind == OWNED)
        .map(|((_, handle), place)| (place, handle))
        .collect()
}

fn orders(file: &[u8]) -> [Vec<u64>; 5] {
    let records = Stored::open(file).records();
    LISTS.map(|(_, code)| {
        let list = records
            .iter()
            .find(|record| record.code == code)
            .expect("the list");
        listed(list).into_iter().map(|(_, handle)| handle).collect()
    })
}

fn with_handle<T: TableEntry>(document: &mut CadDocument, mut entry: T) -> T {
    entry.set_handle(document.allocate_handle());
    entry
}

/// A record of this name in each of the tables, and their handles.
fn add(document: &mut CadDocument, name: &str) -> [u64; 5] {
    let style = with_handle(document, TextStyle::new(name));
    let line = with_handle(document, LineType::new(name));
    let view = with_handle(document, View::new(name));
    let ucs = with_handle(document, Ucs::new(name));
    let port = with_handle(document, VPort::new(name));
    let handles = [
        style.handle,
        line.handle,
        view.handle,
        ucs.handle,
        port.handle,
    ]
    .map(|handle| handle.value());
    document.text_styles.add(style).unwrap();
    document.line_types.add(line).unwrap();
    document.views.add(view).unwrap();
    document.ucss.add(ucs).unwrap();
    document.vports.add(port).unwrap();
    handles
}

/// A drawing in which each of the lists is turned round.
fn turned_round(version: DxfVersion) -> Vec<u8> {
    let mut document = CadDocument::with_version(version);
    for name in ["First", "Second", "Third"] {
        add(&mut document, name);
    }
    let stored = Stored::open(&write(&document));
    let mut lists = stored.records();
    lists.retain(|record| LISTS.iter().any(|(_, code)| *code == record.code));
    for list in &mut lists {
        let places = listed(list);
        for (index, (place, _)) in places.iter().enumerate().rev() {
            let other = reference(OWNED, places[places.len() - 1 - index].1);
            list.replace(place.clone(), &other);
        }
    }
    stored.with_records(&lists)
}

#[test]
fn the_records_of_a_table_come_back_in_the_order_of_its_list() {
    let mut faults = Vec::new();
    for version in FORMATS {
        let source = turned_round(version);
        let expected = orders(&source);
        assert!(
            expected
                .iter()
                .all(|list| list.len() > 2 && !list.is_sorted()),
            "{version:?}: the source {expected:X?}"
        );
        for way in WAYS {
            let mut document = read(&source, way);
            let first = document.line_types.iter().take(2);
            let first: Vec<_> = first.map(|line| line.name.to_ascii_uppercase()).collect();
            assert!(
                first.contains(&"BYBLOCK".into()) && first.contains(&"BYLAYER".into()),
                "{version:?} {way:?}: the two line types that are named apart come first"
            );
            let unchanged = orders(&write(&document));
            let added = add(&mut document, "New");
            let changed = orders(&write(&document));
            for (n, (table, _)) in LISTS.iter().enumerate() {
                let with_new = [&expected[n][..], &[added[n]]].concat();
                if unchanged[n] != expected[n] || changed[n] != with_new {
                    faults.push(format!(
                        "{version:?} {way:?}, {table}: {:X?} came back as {:X?}, and with {:X} as {:X?}",
                        expected[n], unchanged[n], added[n], changed[n]
                    ));
                }
            }
        }
    }
    assert_none(&faults);
}

/// The ordinary reading gives a drawing the text style that every one has.
#[test]
fn a_text_style_of_the_library_comes_behind_those_of_the_file() {
    for version in FORMATS {
        let mut document = CadDocument::with_version(version);
        add(&mut document, "Own");
        document.text_styles.rename("Standard", "Renamed").unwrap();
        let document = read(&write(&document), Way::Ordinary);
        let names: Vec<_> = document
            .text_styles
            .iter()
            .map(|style| &style.name)
            .collect();
        let place = |name: &str| names.iter().position(|style| *style == name);
        assert!(
            place("Standard").is_none_or(|last| Some(last) > place("Own").max(place("Renamed"))),
            "{version:?}: {names:?}"
        );
    }
}
