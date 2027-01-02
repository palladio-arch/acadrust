//! A file can write the name of a sheet's block in capitals. It comes back in the
//! same letters, in the block's record, where it has no number, and at the
//! block's beginning, which has one for a sheet that is not shown. The two can have
//! other letters, and each keeps its own.

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/own_bits.rs"]
mod own_bits;

use acadrust::entities::Line;
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};
use dwg_records::{read, write, Records, READINGS};
use own_bits::{
    add_layer, begin_name, block_header, block_of, letters as letters_of, with_bits, with_changed,
};
use DxfVersion::{AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032};

fn names(file: &[u8], document: &CadDocument, block: Handle) -> [String; 2] {
    let begin = block_of(document, block).block_entity_handle;
    [
        block_header(file, block).1.name,
        begin_name(&Records::of(file), begin.value()),
    ]
}

#[test]
fn the_block_of_a_sheet_keeps_the_letters_of_its_name() {
    for version in [
        AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
    ] {
        for letters in ["*PAPER_SPACE", "*Paper_Space"] {
            let mut document = CadDocument::with_version(version);
            document.add_layout("Another").unwrap();
            let mut sheets = Vec::new();
            for block in document.block_records.iter_mut() {
                if let Some(number) = block.name.strip_prefix("*Paper_Space") {
                    sheets.push((block.handle, format!("{letters}{number}")));
                    block.name = format!("{letters}{number}");
                }
            }
            assert_eq!(sheets.len(), 2);
            let source = write(&document);
            for reading in READINGS {
                let mut document = read(&source, reading);
                let line = EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0));
                let unchanged = write(&document);
                document.add_entity_to_layout(line, "Another").unwrap();
                for file in [&source, &unchanged, &write(&document)] {
                    for (block, name) in &sheets {
                        assert_eq!(
                            names(file, &document, *block),
                            [letters, name],
                            "{version:?}, {reading:?}"
                        );
                    }
                }
            }
        }
    }
}

/// `file` with `*PAPER_SPACE` in these records, where it has `*Paper_Space`.
fn in_capitals(file: &[u8], records: &[Handle]) -> Vec<u8> {
    let stored = Records::of(file);
    let bits = |name| letters_of(stored.version, name);
    let changed: Vec<_> = records
        .iter()
        .map(|handle| {
            let record = stored.bytes(handle.value());
            let other = with_bits(record, &bits("*Paper_Space"), &bits("*PAPER_SPACE"));
            (handle.value(), other)
        })
        .collect();
    with_changed(file, &changed)
}

#[test]
fn a_sheets_record_and_its_begin_keep_their_own_letters() {
    for version in [
        AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
    ] {
        let mut document = CadDocument::with_version(version);
        document.add_layout("Another").unwrap();
        if version >= AC1015 {
            document.add_layout("Third").unwrap();
        }
        add_layer(&mut document, "Other");
        let sheets: Vec<_> = document
            .block_records
            .iter()
            .filter(|block| block.is_paper_space())
            .map(|block| {
                let begin = block.block_entity_handle;
                (
                    block.handle,
                    begin,
                    block.name["*Paper_Space".len()..].to_string(),
                )
            })
            .collect();
        assert_eq!(sheets.len(), if version >= AC1015 { 3 } else { 2 });
        for (in_record, in_begin) in [
            ("*Paper_Space", "*PAPER_SPACE"),
            ("*PAPER_SPACE", "*Paper_Space"),
        ] {
            let capitals: Vec<_> = sheets
                .iter()
                .map(|(block, begin, _)| {
                    if in_record == "*PAPER_SPACE" {
                        *block
                    } else {
                        *begin
                    }
                })
                .collect();
            let source = in_capitals(&write(&document), &capitals);
            for reading in READINGS {
                let read_anew = || read(&source, reading);
                let unchanged = read_anew();
                // The begin is made anew in every format where it is changed itself.
                let mut on_a_layer = read_anew();
                for (_, begin, _) in &sheets {
                    let begin = on_a_layer.get_entity_mut(*begin).expect("the begin");
                    begin.common_mut().layer = "Other".into();
                }
                for file in [&source, &write(&unchanged), &write(&on_a_layer)] {
                    let again = read(file, reading);
                    for (block, _, number) in &sheets {
                        assert_eq!(
                            names(file, &unchanged, *block),
                            [in_record.to_string(), format!("{in_begin}{number}")],
                            "{version:?}, {reading:?}"
                        );
                        let name = &block_of(&again, *block).name;
                        assert!(
                            name.eq_ignore_ascii_case(&format!("*Paper_Space{number}")),
                            "{version:?}, {reading:?}: {name}"
                        );
                    }
                }
                // A name that is given wins over both.
                let mut renamed = read_anew();
                for block in renamed.block_records.iter_mut() {
                    if block.is_paper_space() {
                        block.name = block.name.to_ascii_lowercase();
                    }
                }
                let file = write(&renamed);
                for (block, _, number) in &sheets {
                    assert_eq!(
                        names(&file, &renamed, *block),
                        ["*paper_space".to_string(), format!("*paper_space{number}")],
                        "{version:?}, {reading:?}: with a given name"
                    );
                }
            }
        }
    }
}
