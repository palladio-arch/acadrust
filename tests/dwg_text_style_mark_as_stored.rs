//! A text style can be marked as one that comes from a reference although its
//! record names no block for it. A drawing read as it is stored keeps the mark.

mod stored_records;

use acadrust::tables::TextStyle;
use acadrust::types::DxfVersion::{
    self, AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
};
use acadrust::CadDocument;
use stored_records::*;

const FORMATS: [DxfVersion; 8] = [
    AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
];

fn style(document: &mut CadDocument) -> &mut TextStyle {
    document.text_styles.get_mut("Marked").expect("the style")
}

#[test]
fn a_mark_without_a_block_stays_where_the_drawing_is_read_as_stored() {
    for version in FORMATS {
        let mut document = CadDocument::with_version(version);
        let mut made = TextStyle::new("Marked");
        made.handle = document.allocate_handle();
        made.xref_dependent = true;
        let handle = made.handle;
        document.text_styles.add(made).unwrap();
        let source = write(&document);
        style(&mut document).xref_dependent = false;
        let without = Stored::open(&write(&document)).record(handle.value());
        let record = Stored::open(&source).record(handle.value());
        assert_ne!(record, without, "{version:?}: the mark is in the record");

        let mut document = read(&source, Way::Stored);
        assert!(style(&mut document).xref_dependent, "{version:?}");
        let written = Stored::open(&write(&document)).record(handle.value());
        assert_eq!(written, record, "{version:?}: unchanged");
        style(&mut document).xref_dependent = false;
        let written = Stored::open(&write(&document)).record(handle.value());
        assert_eq!(written, without, "{version:?}: taken away");

        let mut document = read(&source, Way::Ordinary);
        assert!(
            !style(&mut document).xref_dependent,
            "{version:?}: the ordinary read takes the mark away"
        );
    }
}
