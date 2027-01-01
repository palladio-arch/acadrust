//! A table of draw order can have a key for an entity that the drawing no longer
//! has, or for none at all. A drawing read as it is stored keeps such an entry
//! when it is saved. One for an entity that a program took out goes with it. It
//! can also have several keys for one entity, for an absent one or for none: all
//! of them stay, and the library's table holds the last.

mod stored_records;

use acadrust::entities::{EntityType, Line};
use acadrust::objects::{ObjectType, SortEntitiesTable};
use acadrust::types::DxfVersion::{
    self, AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
};
use acadrust::{CadDocument, Handle};
use stored_records::*;

const FORMATS: [DxfVersion; 8] = [
    AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
];
const SOFT_POINTER: u8 = 4;

struct Source {
    file: Vec<u8>,
    table: Handle,
    lines: [Handle; 2],
    gone: Handle,
}

fn add_line(document: &mut CadDocument) -> Handle {
    document
        .add_entity(EntityType::Line(Line::from_coords(
            0.0, 0.0, 0.0, 1.0, 0.0, 0.0,
        )))
        .unwrap()
}

/// Each entity that the table lists, by its handle, with its key.
fn entries(file: &[u8], table: Handle) -> Vec<(u64, u64)> {
    let record = Stored::open(file).record(table.value());
    let mut own = record.own();
    let count = own.long() as usize;
    let keys: Vec<_> = (0..count).map(|_| own.handle().1).collect();
    let places = record.places_of_references();
    let sorted = places[places.len() - count..]
        .iter()
        .map(|place| Walk::new(&record.bits, place.start).handle().1);
    sorted.zip(keys).collect()
}

/// A drawing with a key for each of two lines, for a handle between theirs that
/// nothing has, and for none, and with a second one for the first line, for that
/// handle and for none.
fn source(version: DxfVersion) -> Source {
    let mut document = CadDocument::with_version(version);
    let first = add_line(&mut document);
    let gone = document.allocate_handle();
    let others = [(); 6].map(|()| add_line(&mut document));
    let model = document.block_records.get("*Model_Space").unwrap().handle;
    let mut made = SortEntitiesTable::for_block(model);
    made.handle = document.allocate_handle();
    made.owner_handle = document.ensure_extension_dictionary(model);
    for (entity, key) in [
        (first, others[0]),
        (others[1], first),
        (others[2], gone),
        (others[0], others[1]),
        (others[3], others[2]),
        (others[4], others[3]),
        (others[5], others[4]),
    ] {
        made.add_entry(entity, key);
    }
    let table = made.handle;
    document
        .objects
        .insert(table, ObjectType::SortEntitiesTable(made));
    let stored = Stored::open(&write(&document));
    let mut record = stored.record(table.value());
    for place in record.places_of_references().into_iter().rev() {
        let named = Walk::new(&record.bits, place.start).handle();
        for (line, other) in [
            (others[1], gone.value()),
            (others[2], 0),
            (others[3], 0),
            (others[4], first.value()),
            (others[5], gone.value()),
        ] {
            if named == (SOFT_POINTER, line.value()) {
                record.replace(place.clone(), &reference(SOFT_POINTER, other));
            }
        }
    }
    Source {
        file: stored.with_records(&[record]),
        table,
        lines: [first, others[0]],
        gone,
    }
}

#[test]
fn a_key_for_an_entity_that_is_not_there_stays_in_a_drawing_read_as_stored() {
    let mut faults = Vec::new();
    for version in FORMATS {
        let Source {
            file,
            table,
            lines,
            gone,
        } = source(version);
        let stated = entries(&file, table);
        let named: Vec<_> = stated.iter().map(|entry| entry.0).collect();
        assert_eq!(
            named,
            [
                lines[0].value(),
                gone.value(),
                0,
                lines[1].value(),
                0,
                lines[0].value(),
                gone.value()
            ],
            "{version:?}: the source"
        );
        let mut hold = |what: &str, document: &CadDocument, expected: &[(u64, u64)]| {
            let now = entries(&write(document), table);
            if now != expected {
                faults.push(format!("{version:?}, {what}: {now:X?}, not {expected:X?}"));
            }
        };
        let mut document = read(&file, Way::Stored);
        hold("unchanged", &document, &stated);

        let added = add_line(&mut document);
        assert_ne!(
            added, gone,
            "{version:?}: a new line is not taken for the one that is gone"
        );
        let key = document.allocate_handle();
        let Some(ObjectType::SortEntitiesTable(keys)) = document.objects.get_mut(&table) else {
            panic!("the table");
        };
        assert_eq!(
            keys.get_sort_handle(lines[0]),
            Some(Handle::new(stated[5].1)),
            "{version:?}: the last key of a line"
        );
        keys.add_entry(added, key);
        let mut expected = stated.clone();
        expected.push((added.value(), key.value()));
        hold("with a line more", &document, &expected);

        let mut moved = document.clone();
        let Some(ObjectType::SortEntitiesTable(keys)) = moved.objects.get_mut(&table) else {
            panic!("the table");
        };
        keys.add_entry(lines[0], added);
        let mut once = expected.clone();
        once[0].1 = added.value();
        once.remove(5);
        hold("with another key for the first line", &moved, &once);

        document.remove_entity(lines[0]).expect("the first line");
        expected.retain(|entry| entry.0 != lines[0].value());
        hold("with a line less", &document, &expected);

        // What the ordinary reading puts right is as before.
        let live = [stated[5], stated[3]];
        hold(
            "read in the ordinary way",
            &read(&file, Way::Ordinary),
            &live,
        );
    }
    assert_none(&faults);
}
