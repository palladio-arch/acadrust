//! Before R2010 the record of a table style says in two places whether its title
//! and its head are suppressed: in its flags, and in two bits behind the margins.
//! Where the two do not agree, the record comes back as it is stored.

mod stored_records;

use acadrust::objects::{ObjectType, TableStyle};
use acadrust::types::DxfVersion::{self, AC1018, AC1021};
use acadrust::{CadDocument, Handle};
use stored_records::*;

fn style(document: &mut CadDocument) -> &mut TableStyle {
    let mut styles = document
        .objects
        .values_mut()
        .filter_map(|object| match object {
            ObjectType::TableStyle(style) => Some(style),
            _ => None,
        });
    styles.next().expect("a table style")
}

/// What a record says in its flags of the title and the head, what it says behind
/// the margins, and the place of these two bits.
fn rows(version: DxfVersion, record: &Record) -> ([bool; 2], [bool; 2], usize) {
    let mut walk = record.own();
    if version < AC1021 {
        walk.text();
    }
    walk.short(); // the direction
    let flags = walk.short();
    walk.doubles(2);
    let at = walk.at;
    (
        [flags & 1 != 0, flags & 2 != 0],
        [walk.bit(), walk.bit()],
        at,
    )
}

fn stated(file: &[u8], handle: Handle) -> [[bool; 2]; 2] {
    let stored = Stored::open(file);
    let (in_flags, behind, _) = rows(stored.version, &stored.record(handle.value()));
    [in_flags, behind]
}

#[test]
fn a_suppressed_row_that_is_stated_in_one_place_alone_stays_so() {
    for version in [AC1018, AC1021] {
        for in_flags in [[false, false], [true, false], [false, true], [true, true]] {
            for behind in [[false, false], [true, false], [false, true], [true, true]] {
                let mut document = CadDocument::with_version(version);
                let made = style(&mut document);
                made.set_title_visible(!in_flags[0]);
                made.set_header_visible(!in_flags[1]);
                let handle = made.handle;
                let stored = Stored::open(&write(&document));
                let mut record = stored.record(handle.value());
                let (flags, _, at) = rows(version, &record);
                assert_eq!(flags, in_flags, "{version:?}");
                record.replace(at..at + 2, &behind);
                let source = stored.with_records(std::slice::from_ref(&record));
                assert_eq!(stated(&source, handle), [in_flags, behind]);
                for way in WAYS {
                    let what = format!("{version:?}, {way:?}, {in_flags:?} and {behind:?}");
                    let mut document = read(&source, way);
                    assert_eq!(
                        stated(&write(&document), handle),
                        [in_flags, behind],
                        "{what}: unchanged"
                    );
                    style(&mut document).horizontal_margin = 0.5;
                    assert_eq!(
                        stated(&write(&document), handle),
                        [in_flags, behind],
                        "{what}: with another margin"
                    );
                    style(&mut document).set_title_visible(true);
                    let head = [in_flags[1], behind[1]];
                    assert_eq!(
                        stated(&write(&document), handle),
                        [[false, head[0]], [false, head[1]]],
                        "{what}: with a title"
                    );
                    style(&mut document).set_header_visible(true);
                    assert_eq!(
                        stated(&write(&document), handle),
                        [[false; 2]; 2],
                        "{what}: with both"
                    );
                }
            }
        }
    }
}
