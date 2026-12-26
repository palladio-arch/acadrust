//! A table style stores flags in DWG. These tests check which flags the library
//! returns after reading a drawing, writing it, and reading it back.

use std::{fmt::Display, io::Cursor};

use acadrust::objects::{ObjectType, TableStyle, TableStyleFlags};
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfVersion};

const BIT_8: i16 = 8;
const VERSIONS: [DxfVersion; 2] = [DxfVersion::AC1018, DxfVersion::AC1032];

fn table_style(document: &CadDocument) -> &TableStyle {
    let mut styles = document.objects.values().filter_map(|object| match object {
        ObjectType::TableStyle(style) => Some(style.as_ref()),
        _ => None,
    });
    let style = styles.next().expect("drawing must have a table style");
    assert!(
        styles.next().is_none(),
        "drawing must have only one table style"
    );
    style
}

fn table_style_mut(document: &mut CadDocument) -> &mut TableStyle {
    let handle = table_style(document).handle;
    match document.objects.get_mut(&handle) {
        Some(ObjectType::TableStyle(style)) => style,
        _ => panic!("table style is missing at its handle"),
    }
}

fn roundtrip_flags(document: &CadDocument, context: &impl Display) -> i16 {
    let dwg = DwgWriter::write_to_vec(document).expect("write DWG");
    let reopened = DwgReader::from_stream(Cursor::new(dwg))
        .read()
        .expect("read written DWG");
    assert_eq!(reopened.version, document.version, "{context}: DWG version");
    table_style(&reopened).flags.bits()
}

fn assert_roundtrip_flags(document: &CadDocument, context: impl Display) {
    let before = table_style(document).flags.bits();
    let after = roundtrip_flags(document, &context);
    assert_eq!(
        after, before,
        "{context}: table style flags went from {before} to {after}"
    );
}

fn assert_fixture_flags(name: &str, dwg: &[u8]) {
    let document = DwgReader::from_stream(Cursor::new(dwg))
        .read()
        .expect("read fixture DWG");
    assert_eq!(
        table_style(&document).flags.bits(),
        BIT_8,
        "{name}: input flags"
    );
    assert_roundtrip_flags(&document, name);
}

#[test]
fn point_table_style_keeps_flags() {
    assert_fixture_flags(
        "point.dwg",
        include_bytes!("fixtures/dynamic-blocks/point.dwg"),
    );
}

#[test]
fn polar_table_style_keeps_flags() {
    assert_fixture_flags(
        "polar.dwg",
        include_bytes!("fixtures/dynamic-blocks/polar.dwg"),
    );
}

#[test]
fn xy_table_style_keeps_flags() {
    assert_fixture_flags("xy.dwg", include_bytes!("fixtures/dynamic-blocks/xy.dwg"));
}

fn assert_new_style_keeps_bit_8(version: DxfVersion) {
    let mut document = CadDocument::with_version(version);
    table_style_mut(&mut document).flags = TableStyleFlags::from_bits_retain(BIT_8);
    assert_roundtrip_flags(&document, version);
}

#[test]
fn new_ac1018_table_style_keeps_bit_8() {
    assert_new_style_keeps_bit_8(DxfVersion::AC1018);
}

#[test]
fn new_ac1032_table_style_keeps_bit_8() {
    assert_new_style_keeps_bit_8(DxfVersion::AC1032);
}

#[test]
fn default_table_style_keeps_flags_clear() {
    for version in VERSIONS {
        let document = CadDocument::with_version(version);
        assert_eq!(
            table_style(&document).flags.bits(),
            0,
            "{version:?}: default flags"
        );
        assert_roundtrip_flags(&document, version);
    }
}

#[test]
fn table_style_keeps_title_suppressed_flag() {
    for version in VERSIONS {
        let mut document = CadDocument::with_version(version);
        let style = table_style_mut(&mut document);
        style.set_title_visible(false);
        assert_eq!(
            style.flags,
            TableStyleFlags::TITLE_SUPPRESSED,
            "{version:?}: input flags"
        );
        assert_roundtrip_flags(&document, version);
    }
}

#[test]
fn table_style_keeps_header_suppressed_flag() {
    for version in VERSIONS {
        let mut document = CadDocument::with_version(version);
        let style = table_style_mut(&mut document);
        style.set_header_visible(false);
        assert_eq!(
            style.flags,
            TableStyleFlags::HEADER_SUPPRESSED,
            "{version:?}: input flags"
        );
        assert_roundtrip_flags(&document, version);
    }
}

#[test]
fn title_suppressed_field_sets_flag_on_write() {
    for version in VERSIONS {
        let mut document = CadDocument::with_version(version);
        let style = table_style_mut(&mut document);
        style.title_suppressed = true;
        assert_eq!(style.flags.bits(), 0, "{version}: input flags");

        assert_eq!(
            roundtrip_flags(&document, &version),
            1,
            "{version}: only the title suppression flag should be set"
        );
    }
}

#[test]
fn header_suppressed_field_sets_flag_on_write() {
    for version in VERSIONS {
        let mut document = CadDocument::with_version(version);
        let style = table_style_mut(&mut document);
        style.header_suppressed = true;
        assert_eq!(style.flags.bits(), 0, "{version}: input flags");

        assert_eq!(
            roundtrip_flags(&document, &version),
            2,
            "{version}: only the header suppression flag should be set"
        );
    }
}

#[test]
fn new_ac1032_table_style_keeps_bit_8_with_both_rows_suppressed() {
    let version = DxfVersion::AC1032;
    let mut document = CadDocument::with_version(version);
    let style = table_style_mut(&mut document);
    style.flags = TableStyleFlags::from_bits_retain(BIT_8);
    style.title_suppressed = true;
    style.header_suppressed = true;

    let before = style.flags.bits();
    let after = roundtrip_flags(&document, &version);
    assert_eq!(
        after, 11,
        "{version}: flags went from {before} to {after}; expected bit 8 and both suppression flags"
    );
}
