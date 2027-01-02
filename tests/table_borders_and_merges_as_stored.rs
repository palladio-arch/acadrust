//! A cell of a table lists its borders by their numbers, which are not in the
//! order of the cell's sides, and a table can list a merged range of one cell.

mod stored_records;

use std::io::Cursor;

use acadrust::entities::table::{CellBorder, CellEdgeFlags, CellRange, CellStyle};
use acadrust::entities::{EntityType, Table};
use acadrust::objects::ObjectType;
use acadrust::types::DxfVersion::{AC1018, AC1021, AC1024, AC1027, AC1032};
use acadrust::types::Vector3;
use acadrust::{CadDocument, DxfReader, DxfWriter, Handle};
use stored_records::*;

const NUMBERS: [u32; 6] = [1, 2, 4, 8, 16, 32];

/// A border that is found in a record by the number of its edge.
fn border(number: u32) -> CellBorder {
    CellBorder {
        double_spacing: 100.5 + f64::from(number),
        ..CellBorder::new()
    }
}

/// Two columns and three rows, with one cell merged with itself and two others
/// with each other, and a cell with all borders.
fn table() -> Table {
    let mut style = CellStyle::new();
    style.applied_border_edges =
        CellEdgeFlags::TOP | CellEdgeFlags::RIGHT | CellEdgeFlags::BOTTOM | CellEdgeFlags::LEFT;
    (style.top_border, style.right_border) = (border(1), border(32));
    (style.bottom_border, style.left_border) = (border(4), border(8));
    style.additional_borders = vec![(2, border(2)), (16, border(16))];
    let mut table = Table::new(Vector3::ZERO, 3, 2);
    table.rows[0].cells[0].style = Some(style);
    table.merged_ranges = ranges();
    table
}

fn ranges() -> Vec<CellRange> {
    vec![CellRange::new(0, 0, 0, 0), CellRange::new(2, 0, 2, 1)]
}

fn with_content(version: acadrust::DxfVersion) -> (CadDocument, Handle) {
    let mut document = CadDocument::with_version(version);
    let handle = document.allocate_handle();
    let owner = document.header.named_objects_dict_handle;
    let dictionary = document.named_objects_dictionary_mut().unwrap();
    dictionary.add_entry("CONTENT", handle);
    let mut content = table();
    (content.common.handle, content.common.owner_handle) = (handle, owner);
    let content = ObjectType::TableContent(Box::new(content));
    document.objects.insert(handle, content);
    (document, handle)
}

fn content(document: &mut CadDocument, handle: Handle) -> &mut Table {
    match document.objects.get_mut(&handle) {
        Some(ObjectType::TableContent(table)) => table,
        other => panic!("not a table's content: {other:?}"),
    }
}

#[test]
fn a_tables_content_keeps_its_borders_in_order_and_a_merge_of_one_cell() {
    for version in [AC1018, AC1021, AC1024, AC1027, AC1032] {
        let (document, handle) = with_content(version);
        let file = write(&document);
        let record = Stored::open(&file).record(handle.value());
        let places = NUMBERS.map(|number| {
            let spacing = double(border(number).double_spacing);
            let mut windows = record.bits.windows(spacing.len());
            windows.position(|bits| bits == spacing).expect("a border")
        });
        assert!(
            places.is_sorted(),
            "{version:?}: the borders {NUMBERS:?} stand at {places:?}"
        );
        for way in WAYS {
            let mut document = read(&file, way);
            assert_eq!(
                content(&mut document, handle).merged_ranges,
                ranges(),
                "{version:?} {way:?}"
            );
            let written = Stored::open(&write(&document)).record(handle.value());
            assert!(
                written.bits[..written.references] == record.bits[..record.references],
                "{version:?} {way:?}: an unchanged content"
            );
            let changed = content(&mut document, handle);
            changed.insert_row(0);
            changed.remove_row(2);
            assert_eq!(
                changed.merged_ranges,
                [CellRange::new(1, 0, 1, 0), CellRange::new(2, 0, 2, 1)],
                "{version:?} {way:?}: with a row before it and one less behind it"
            );
            changed.unmerge_cell(1, 0);
            assert_eq!(changed.merged_ranges, [CellRange::new(2, 0, 2, 1)]);
        }
    }
}

/// A merge of one cell inside another one takes nothing from it.
#[test]
fn a_merge_of_one_cell_marks_no_cell() {
    let mut document = with_content(AC1032).0;
    let handle = document
        .named_objects_dictionary_mut()
        .unwrap()
        .get("CONTENT")
        .unwrap();
    content(&mut document, handle).merged_ranges =
        vec![CellRange::new(2, 0, 2, 1), CellRange::new(2, 1, 2, 1)];
    let mut document = read(&write(&document), Way::Ordinary);
    let table = content(&mut document, handle);
    assert_eq!(table.merged_ranges.len(), 2);
    let cells = &table.rows[2].cells;
    assert_eq!((cells[0].merged, cells[0].merge_width), (0, 2));
    assert_eq!((cells[1].merged, cells[1].merge_width), (1, 1));
    assert_eq!(
        table.canonical_merged_ranges(),
        [CellRange::new(2, 0, 2, 1)]
    );
}

/// The table that is drawn is written anew once something in it is changed.
#[test]
fn a_drawn_table_keeps_a_merge_of_one_cell_when_it_is_changed() {
    for version in [AC1024, AC1027, AC1032] {
        let mut document = CadDocument::with_version(version);
        let handle = document
            .add_entity(EntityType::Table(Box::new(table())))
            .unwrap();
        for way in WAYS {
            let mut document = read(&write(&document), way);
            let Some(EntityType::Table(table)) = document.get_entity_mut(handle) else {
                panic!("the table");
            };
            table.description = "changed".into();
            let document = read(&write(&document), way);
            let Some(EntityType::Table(table)) = document.get_entity(handle) else {
                panic!("the table");
            };
            assert_eq!(table.description, "changed");
            assert_eq!(table.merged_ranges, ranges(), "{version:?} {way:?}");
        }
    }
}

#[test]
fn a_dxf_lists_the_borders_in_the_same_order_and_the_merge() {
    let (document, handle) = with_content(AC1032);
    let file = DxfWriter::new(&document).write_to_vec().unwrap();
    let text = String::from_utf8(file.clone()).unwrap();
    let lines: Vec<_> = text.lines().map(str::trim).collect();
    let numbers: Vec<u32> = lines
        .windows(4)
        .filter(|lines| lines[0] == "95" && lines[2..] == ["302", "GRIDFORMAT"])
        .map(|lines| lines[1].parse().unwrap())
        .collect();
    assert!(
        numbers.windows(6).any(|numbers| numbers == NUMBERS),
        "{numbers:?}"
    );
    let mut document = DxfReader::from_reader(Cursor::new(file))
        .unwrap()
        .read()
        .unwrap();
    assert_eq!(content(&mut document, handle).merged_ranges, ranges());
}

/// The drawing with the borders of its content in another order.
fn listing(file: &[u8], handle: Handle, order: [u32; 6]) -> Vec<u8> {
    let stored = Stored::open(file);
    let mut record = stored.record(handle.value());
    let place = |number: u32| {
        let spacing = double(border(number).double_spacing);
        let mut windows = record.bits.windows(spacing.len());
        windows.position(|bits| bits == spacing).expect("a border")
    };
    // A border begins with the number of its edge, in the short form.
    let size = place(2) - place(1);
    let numbers_at = |at: usize| {
        let number = |n| match record.bits[at + n * size..][..2] {
            [false, true] => Walk::new(&record.bits, at + n * size).long(),
            _ => 0,
        };
        (0..6).map(number).eq(NUMBERS.map(|number| number as i32))
    };
    let first = (place(1) - size..place(1))
        .find(|at| numbers_at(*at))
        .expect("the number of the first border");
    let borders: Vec<&[bool]> = record.bits[first..first + 6 * size].chunks(size).collect();
    let at = |number: &u32| NUMBERS.iter().position(|other| other == number).unwrap();
    let listed = order.iter().map(|number| borders[at(number)]);
    let listed = listed.collect::<Vec<_>>().concat();
    record.replace(first..first + 6 * size, &listed);
    stored.with_records(&[record])
}

/// The numbers of the borders in the order in which a record lists them.
fn listed(file: &[u8], handle: Handle) -> Vec<u32> {
    let record = Stored::open(file).record(handle.value());
    let mut places: Vec<_> = NUMBERS
        .iter()
        .filter_map(|number| {
            let spacing = double(border(*number).double_spacing);
            let mut windows = record.bits.windows(spacing.len());
            Some((windows.position(|bits| bits == spacing)?, *number))
        })
        .collect();
    places.sort_unstable();
    places.into_iter().map(|(_, number)| number).collect()
}

#[test]
fn borders_that_a_file_lists_in_another_order_keep_it() {
    let order = [1, 32, 4, 8, 2, 16];
    for version in [AC1018, AC1021, AC1024, AC1027, AC1032] {
        let (document, handle) = with_content(version);
        let source = listing(&write(&document), handle, order);
        assert_eq!(listed(&source, handle), order, "{version:?}: the source");
        for way in WAYS {
            let mut document = read(&source, way);
            let [before, after] =
                [&source, &write(&document)].map(|file| Stored::open(file).record(handle.value()));
            assert!(
                before.bits[..before.references] == after.bits[..after.references],
                "{version:?} {way:?}: an unchanged content"
            );
            let style = |document: &mut CadDocument, change: fn(&mut CellStyle)| {
                let cell = &mut content(document, handle).rows[0].cells[0];
                change(cell.style.as_mut().expect("the style"));
                write(document)
            };
            let other_value = style(&mut document, |style| style.top_border.invisible = true);
            assert_eq!(
                listed(&other_value, handle),
                order,
                "{version:?} {way:?}: another value"
            );
            let one_less = style(&mut document, |style| {
                style.applied_border_edges =
                    style.applied_border_edges.difference(CellEdgeFlags::RIGHT);
            });
            assert_eq!(
                listed(&one_less, handle),
                [1, 2, 4, 8, 16],
                "{version:?} {way:?}: other borders"
            );
        }
    }
}

#[test]
fn a_dxf_keeps_the_order_in_which_a_file_lists_the_borders() {
    let order = [1, 32, 4, 8, 2, 16];
    let (document, handle) = with_content(AC1032);
    let document = read(&listing(&write(&document), handle, order), Way::Ordinary);
    let file = DxfWriter::new(&document).write_to_vec().unwrap();
    let document = DxfReader::from_reader(Cursor::new(file))
        .unwrap()
        .read()
        .unwrap();
    assert_eq!(listed(&write(&document), handle), order);
}
