//! A frame-only MTEXT (background flags 0x10: the text frame, no fill) has two
//! layouts in an R2018 DWG: a shorter one, with no fill properties after the
//! flags, and a longer one with the scale, colour and transparency there.
//!
//! In a drawing written in the format it was read from, an MTEXT that was read
//! as frame-only keeps the layout it was read in, and any other goes by the
//! maintenance version the file states at 0x3C: the longer layout from 2 on. In
//! a document made from nothing, as here, or written in another format than it
//! was read from, the library gives the file that number, zero, and every
//! frame-only MTEXT is written in the shorter layout (#142), also one that
//! brings fill properties.

use acadrust::entities::{EntityType, MText};
use acadrust::types::{Color, DxfVersion, Vector3};
use acadrust::{CadDocument, DwgReader, DwgWriter};
use std::io::Cursor;

fn frame_only(with_payload: bool) -> MText {
    let mut mtext = MText::with_value("frame", Vector3::new(-99.4, 2205.1, 0.0));
    mtext.height = 2.5;
    mtext.rectangle_width = 40.0;
    mtext.background_fill_flags = 0x10;
    mtext.background_scale = 2.0;
    mtext.background_color = Color::Index(4);
    mtext.frame_fill_properties = with_payload;
    mtext
}

fn after_dwg_save(mtext: MText) -> MText {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let handle = doc.add_entity(EntityType::MText(Box::new(mtext))).unwrap();
    let bytes = DwgWriter::write_to_vec(&doc).expect("write dwg");
    let back = DwgReader::from_stream(Cursor::new(bytes)).read().expect("read dwg");
    match back.get_entity(handle) {
        Some(EntityType::MText(m)) => (**m).clone(),
        other => panic!("MTEXT lost, read {other:?}"),
    }
}

#[test]
fn a_new_frame_only_mtext_has_no_fill_properties() {
    let m = after_dwg_save(frame_only(false));
    assert_eq!(m.background_fill_flags, 0x10);
    assert!(!m.frame_fill_properties);
    assert_eq!(m.background_scale, 1.5, "AutoCAD layout: the default comes back");
    assert_eq!(m.background_color, Color::ByLayer);
}

#[test]
fn a_new_document_writes_a_frame_only_mtext_without_its_fill_properties() {
    let first = after_dwg_save(frame_only(true));
    assert_eq!(first.background_fill_flags, 0x10);
    assert!(!first.frame_fill_properties, "the shorter layout");
    assert_eq!(first.background_scale, 1.5, "the default comes back");
    assert_eq!(first.background_color, Color::ByLayer);
    // and again, for a text read from that file and put into another new document
    let second = after_dwg_save(first);
    assert_eq!(second.background_fill_flags, 0x10);
    assert!(!second.frame_fill_properties);
    assert_eq!(second.background_scale, 1.5);
}

#[test]
fn fill_and_window_colour_always_carry_them() {
    for flags in [0x01, 0x03, 0x11, 0x12, 0x13] {
        let mut m = frame_only(false);
        m.background_fill_flags = flags;
        let back = after_dwg_save(m);
        assert_eq!(back.background_fill_flags, flags, "flags {flags:#x}");
        assert_eq!(back.background_scale, 2.0, "flags {flags:#x}");
    }
}
