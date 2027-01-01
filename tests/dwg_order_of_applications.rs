//! The list of a DWG drawing's applications has an order of its own, which is
//! not that of their handles. It is the same after a save, and a new application
//! comes behind the others.

mod stored_records;

use acadrust::tables::AppId;
use acadrust::types::DxfVersion::{
    self, AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
};
use acadrust::CadDocument;
use stored_records::*;

const FORMATS: [DxfVersion; 8] = [
    AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
];
/// The record that holds the list, and the kind of reference it lists with.
const LIST: i16 = 66;
const OWNED: u8 = 2;

fn list(file: &[u8]) -> Record {
    Stored::open(file)
        .records()
        .into_iter()
        .find(|record| record.code == LIST)
        .expect("the list of applications")
}

fn listed(list: &Record) -> Vec<(std::ops::Range<usize>, u64)> {
    let places = list.places_of_references().into_iter();
    let read = places.map(|place| (Walk::new(&list.bits, place.start).handle(), place));
    read.filter(|((kind, _), _)| *kind == OWNED)
        .map(|((_, handle), place)| (place, handle))
        .collect()
}

fn order(file: &[u8]) -> Vec<u64> {
    listed(&list(file))
        .into_iter()
        .map(|(_, handle)| handle)
        .collect()
}

fn add(document: &mut CadDocument, name: &str) -> u64 {
    let mut app = AppId::new(name);
    app.handle = document.allocate_handle();
    let handle = app.handle.value();
    document.app_ids.add(app).unwrap();
    handle
}

/// A drawing whose list is turned round, which puts ACAD last, with an empty
/// place in it if `has_gap`, as AutoCAD leaves one where an application was.
fn turned_round(version: DxfVersion, has_gap: bool) -> Vec<u8> {
    let mut document = CadDocument::with_version(version);
    for name in ["First", "Second", "Third"] {
        add(&mut document, name);
    }
    let stored = Stored::open(&write(&document));
    let mut list = list(&write(&document));
    let places = listed(&list);
    for (index, (place, _)) in places.iter().enumerate().rev() {
        let other = reference(OWNED, places[places.len() - 1 - index].1);
        let gap = if has_gap && index == 1 {
            reference(OWNED, 0)
        } else {
            Vec::new()
        };
        list.replace(place.clone(), &[gap, other].concat());
    }
    if has_gap {
        let mut count = list.own();
        let start = count.at;
        assert_eq!(count.long() as usize, places.len());
        let end = count.at;
        // A count below 256 has the same form as a small number.
        list.replace(start..end, &short(places.len() as i16 + 1));
    }
    stored.with_records(&[list])
}

#[test]
fn the_applications_come_back_in_the_order_of_the_list() {
    let mut faults = Vec::new();
    for version in FORMATS {
        for has_gap in [false, true] {
            let source = turned_round(version, has_gap);
            let mut expected = order(&source);
            assert_eq!(expected.contains(&0), has_gap, "{version:?}: the source");
            assert!(!expected.is_sorted(), "{version:?}: the source");
            expected.retain(|&handle| handle != 0);
            for way in WAYS {
                let mut document = read(&source, way);
                let unchanged = order(&write(&document));
                // A program may ask for this after it has changed a drawing.
                document.resolve_references();
                let added = add(&mut document, "New");
                let changed = order(&write(&document));
                if unchanged != expected || changed != [&expected[..], &[added]].concat() {
                    faults.push(format!(
                        "{version:?} {way:?}, gap {has_gap}: {expected:X?} came back as {unchanged:X?}, and with {added:X} as {changed:X?}"
                    ));
                }
            }
        }
    }
    assert_none(&faults);
}
