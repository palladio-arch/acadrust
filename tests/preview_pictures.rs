//! A DWG preview is a list of pictures, each with a kind, and may begin with
//! a header image. These tests show what the library writes for a file it has read.

use std::io::Cursor;
use std::ops::Range;

use acadrust::document::{Preview, PreviewFormat};
use acadrust::io::dwg::crc::{crc16, crc32, CRC16_SEED};
use acadrust::io::dwg::file_headers::section_definition::{end_sentinels, start_sentinels};
use acadrust::{types::DxfVersion, CadDocument, DwgReader, DwgWriter};

const HEADER: u8 = 1;
const BMP: u8 = 2;
const PNG: u8 = 6;
const PREVIEW_SEEKER: usize = 0x0d;
const SIZE_OFFSET: usize = 16;
const COUNT_OFFSET: usize = 20;
const DESCRIPTOR_LEN: usize = 9;

const HEADER_AND_PNG: &[u8] =
    include_bytes!("fixtures/annotative-mtext-columns/annotative-columns-2018.dwg");
const HEADER_ONLY: &[u8] = include_bytes!("anonymous-names.dwg");
const AC1021_HEADER_AND_BMP: &[u8] = include_bytes!("fixtures/issue1583/annotative_2007.dwg");

// A 1×1, 24-bit DIB: a 40-byte info header and one padded BGR row.
const DIB: [u8; 44] = [
    40, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 24, 0, 0, 0, 0, 0, 4, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 42, 65, 255, 0,
];

type Entry<'a> = (u8, &'a [u8]);

fn le_u32(bytes: &[u8], offset: usize) -> usize {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize
}

fn preview_bounds(file: &[u8]) -> Range<usize> {
    let base = le_u32(file, PREVIEW_SEEKER);
    assert_eq!(
        file.get(base..base + SIZE_OFFSET),
        Some(start_sentinels::PREVIEW.as_slice()),
        "preview seeker {base:#x} must point at the start sentinel",
    );
    let data_end = base + COUNT_OFFSET + le_u32(file, base + SIZE_OFFSET);
    assert_eq!(
        file.get(data_end..data_end + 16),
        Some(end_sentinels::PREVIEW.as_slice()),
        "preview size must place the end sentinel at {data_end:#x}",
    );
    base..data_end
}

// Read the on-disk entries, not the library's single-picture view. An entry
// must point into this file's preview payload, not into the table or elsewhere.
fn preview_entries(file: &[u8]) -> Vec<Entry<'_>> {
    let bounds = preview_bounds(file);
    let count_at = bounds.start + COUNT_OFFSET;
    assert!(count_at < bounds.end, "preview must contain an entry count");
    let table_start = count_at + 1;
    let data_start = table_start + DESCRIPTOR_LEN * usize::from(file[count_at]);
    assert!(
        data_start <= bounds.end,
        "preview table extends past the payload end",
    );
    file[table_start..data_start]
        .as_chunks::<DESCRIPTOR_LEN>().0.iter()
        .enumerate()
        .map(|(index, descriptor)| {
            let start = le_u32(descriptor, 1);
            let end = start + le_u32(descriptor, 5);
            assert!(
                start >= data_start && end <= bounds.end,
                "preview entry {index} (kind {}) points at {start:#x}..{end:#x}, outside this file's payload {data_start:#x}..{:#x}",
                descriptor[0], bounds.end,
            );
            (descriptor[0], &file[start..end])
        })
        .collect()
}

#[track_caller]
fn assert_roundtrip(source: &[u8], original: &[Entry<'_>]) {
    let doc = DwgReader::from_stream(Cursor::new(source))
        .read()
        .expect("read source DWG");
    let written = DwgWriter::write_to_vec(&doc).expect("rewrite source DWG");
    let actual = preview_entries(&written);
    assert_eq!(
        original,
        actual.as_slice(),
        "original preview at {:#x} (left), rewritten preview at {:#x} (right)",
        le_u32(source, PREVIEW_SEEKER),
        le_u32(&written, PREVIEW_SEEKER),
    );
}

#[test]
fn keeps_header_image_before_png() {
    let original = preview_entries(HEADER_AND_PNG);
    assert_eq!(original.len(), 2);
    assert_eq!(original[0], (HEADER, &[0; 80][..]));
    assert_eq!((original[1].0, original[1].1.len()), (PNG, 1214));
    assert_roundtrip(HEADER_AND_PNG, &original);
}

#[test]
fn keeps_header_image_without_a_picture() {
    let original = preview_entries(HEADER_ONLY);
    assert_eq!(original, [(HEADER, &[0; 80][..])]);
    assert_roundtrip(HEADER_ONLY, &original);
}

fn ac1015_with_preview(entries: &[Entry<'_>]) -> Vec<u8> {
    let doc = CadDocument::with_version(DxfVersion::AC1015);
    let mut source = DwgWriter::write_to_vec(&doc).expect("write a fresh AC1015 DWG");
    let old = preview_bounds(&source);
    assert_eq!(old.end + 16, source.len(), "AC1015 preview is last");
    source.truncate(old.start);

    // Leave a gap before the replacement so a rewrite cannot reuse the source
    // offsets when it places the preview directly after the previous section.
    let base = old.start + 4096;
    source.resize(base, 0);
    source[PREVIEW_SEEKER..PREVIEW_SEEKER + 4].copy_from_slice(&(base as u32).to_le_bytes());
    const AC1015_HEADER_CRC: usize = 0x4f;
    let crc = crc16(CRC16_SEED, &source[..AC1015_HEADER_CRC]);
    source[AC1015_HEADER_CRC..AC1015_HEADER_CRC + 2].copy_from_slice(&crc.to_le_bytes());

    let table_len = DESCRIPTOR_LEN * entries.len();
    let payload_len: usize = entries.iter().map(|(_, data)| data.len()).sum();
    let size = (1 + table_len + payload_len) as u32;
    source.extend_from_slice(&start_sentinels::PREVIEW);
    source.extend_from_slice(&size.to_le_bytes());
    source.push(entries.len() as u8);
    let mut start = source.len() as u32 + table_len as u32;
    for &(kind, data) in entries {
        let len = data.len() as u32;
        source.push(kind);
        source.extend_from_slice(&start.to_le_bytes());
        source.extend_from_slice(&len.to_le_bytes());
        start += len;
    }
    for &(_, data) in entries {
        source.extend_from_slice(data);
    }
    source.extend_from_slice(&end_sentinels::PREVIEW);
    source
}

#[track_caller]
fn assert_ac1015_preview_roundtrip(entries: &[Entry<'_>]) {
    let source = ac1015_with_preview(entries);
    let original = preview_entries(&source);
    assert_eq!(original.as_slice(), entries);
    assert_roundtrip(&source, &original);
}

#[test]
fn keeps_two_pictures_and_nonzero_header_in_order_with_written_offsets() {
    let header = [0x5a; 80];
    let png = preview_entries(HEADER_AND_PNG)[1];
    assert_ac1015_preview_roundtrip(&[(HEADER, &header), png, (BMP, &DIB)]);
}

#[test]
fn keeps_a_bmp_without_adding_a_header() {
    assert_ac1015_preview_roundtrip(&[(BMP, &DIB)]);
}

#[test]
fn keeps_both_bmps_and_the_unrecognized_kind_between_them() {
    let mut second_dib = DIB;
    second_dib[40..43].copy_from_slice(&[255, 65, 42]);
    assert_ac1015_preview_roundtrip(&[
        (HEADER, &[0; 80]),
        (BMP, &DIB),
        (0x7f, &[0xde, 0xad, 0xbe, 0xef]),
        (BMP, &second_dib),
    ]);
}

#[test]
fn keeps_header_and_bmp_in_ac1021() {
    assert_eq!(&AC1021_HEADER_AND_BMP[..6], b"AC1021");
    let original = preview_entries(AC1021_HEADER_AND_BMP);
    assert_eq!(original.len(), 2);
    assert_eq!(original[0], (HEADER, &[0; 80][..]));
    assert_eq!(original[1].0, BMP);
    assert_roundtrip(AC1021_HEADER_AND_BMP, &original);
}

#[test]
fn keeps_one_picture_without_adding_a_header() {
    let png = preview_entries(HEADER_AND_PNG)[1];
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    doc.preview = Some(Preview {
        format: PreviewFormat::Png,
        data: png.1.to_vec(),
    });
    let source = DwgWriter::write_to_vec(&doc).expect("write a DWG with one PNG");
    let original = preview_entries(&source);
    assert_eq!(original, [png]);
    assert_roundtrip(&source, &original);
}

#[test]
fn fresh_document_writes_the_empty_preview_container() {
    let doc = CadDocument::with_version(DxfVersion::AC1015);
    let written = DwgWriter::write_to_vec(&doc).expect("write a fresh DWG");
    let bounds = preview_bounds(&written);
    assert_eq!(
        &written[bounds.start + SIZE_OFFSET..bounds.end],
        &[1, 0, 0, 0, 0],
        "an empty preview has a one-byte body containing a zero entry count",
    );
}

fn read_two_picture_source() -> CadDocument {
    let png = preview_entries(HEADER_AND_PNG)[1];
    let source = ac1015_with_preview(&[(HEADER, &[0x5a; 80]), png, (BMP, &DIB)]);
    let doc = DwgReader::from_stream(Cursor::new(&source))
        .read()
        .expect("read source with two pictures");
    let first = doc.preview.as_ref().expect("first picture");
    assert_eq!(
        (first.format, first.data.as_slice()),
        (PreviewFormat::Png, png.1),
    );
    doc
}

#[test]
fn replacing_the_preview_drops_all_source_entries() {
    let mut doc = read_two_picture_source();
    // Change the first palette byte, keeping the PNG format and length.
    let mut replacement = doc.preview.take().unwrap();
    assert_eq!(&replacement.data[37..41], b"PLTE");
    replacement.data[41] ^= 1;
    let crc = crc32(&replacement.data[37..809]);
    replacement.data[809..813].copy_from_slice(&crc.to_be_bytes());
    doc.preview = Some(replacement);

    let written = DwgWriter::write_to_vec(&doc).expect("write replacement preview");
    let data = doc.preview.as_ref().unwrap().data.as_slice();
    assert_eq!(preview_entries(&written), [(PNG, data)]);
}

#[test]
fn clearing_the_preview_drops_all_source_entries() {
    let mut doc = read_two_picture_source();
    doc.preview = None;

    let written = DwgWriter::write_to_vec(&doc).expect("write cleared preview");
    assert!(preview_entries(&written).is_empty());
}

#[test]
fn falls_back_to_the_first_picture_when_overlapping_entries_exceed_the_part() {
    let png = preview_entries(HEADER_AND_PNG)[1];
    let mut source = ac1015_with_preview(&[(HEADER, &[0x5a; 80]), png, (PNG, &[])]);
    let bounds = preview_bounds(&source);
    assert!(2 * png.1.len() > bounds.end + 16 - bounds.start);
    let png_descriptor = bounds.start + COUNT_OFFSET + 1 + DESCRIPTOR_LEN;
    let alias_descriptor = png_descriptor + DESCRIPTOR_LEN;
    source.copy_within(png_descriptor + 1..alias_descriptor, alias_descriptor + 1);

    assert_roundtrip(&source, &[png]);
}

#[test]
fn falls_back_to_the_first_picture_when_an_entry_points_outside_the_part() {
    let png = preview_entries(HEADER_AND_PNG)[1];
    let mut source = ac1015_with_preview(&[(HEADER, &[0x5a; 80]), png, (BMP, &[])]);
    let base = preview_bounds(&source).start;
    let outside = (base - 4) as u32; // The gap before the preview is outside the part.
    let bmp_descriptor = base + COUNT_OFFSET + 1 + 2 * DESCRIPTOR_LEN;
    source[bmp_descriptor + 1..bmp_descriptor + 5].copy_from_slice(&outside.to_le_bytes());
    source[bmp_descriptor + 5..bmp_descriptor + 9].copy_from_slice(&4u32.to_le_bytes());

    assert_roundtrip(&source, &[png]);
}

fn preview_with_one_shared_byte(extra_payload: usize) -> Vec<u8> {
    let png = preview_entries(HEADER_AND_PNG)[1];
    let mut source = ac1015_with_preview(&[png, (0x7f, &[])]);
    let bounds = preview_bounds(&source);
    let old_body_len = bounds.end - bounds.start - COUNT_OFFSET;
    source.truncate(bounds.end);
    source.resize(bounds.end + extra_payload, 0x42);
    source.extend_from_slice(&end_sentinels::PREVIEW);
    let size = (old_body_len + extra_payload) as u32;
    source[bounds.start + SIZE_OFFSET..bounds.start + COUNT_OFFSET]
        .copy_from_slice(&size.to_le_bytes());

    let alias_descriptor = bounds.start + COUNT_OFFSET + 1 + DESCRIPTOR_LEN;
    let start = (bounds.end - 1) as u32;
    let len = (1 + extra_payload) as u32;
    source[alias_descriptor + 1..alias_descriptor + 5].copy_from_slice(&start.to_le_bytes());
    source[alias_descriptor + 5..alias_descriptor + 9].copy_from_slice(&len.to_le_bytes());
    source
}

#[test]
fn shared_preview_bytes_survive_two_saves_or_fall_back_at_the_body_limit() {
    let source = preview_with_one_shared_byte(3);
    let original = preview_entries(&source);
    let doc = DwgReader::from_stream(Cursor::new(&source))
        .read()
        .expect("read preview with shared bytes");
    let first_write = DwgWriter::write_to_vec(&doc).expect("write preview with shared bytes");
    assert_eq!(preview_entries(&first_write), original);
    assert_roundtrip(&first_write, &original);

    const BODY_LIMIT: usize = 64 * 1024 * 1024;
    let png = preview_entries(HEADER_AND_PNG)[1];
    let unpadded_body_len = 1 + 2 * DESCRIPTOR_LEN + png.1.len();
    let source = preview_with_one_shared_byte(BODY_LIMIT - 1 - unpadded_body_len);
    let bounds = preview_bounds(&source);
    assert_eq!(bounds.end - bounds.start - COUNT_OFFSET, BODY_LIMIT - 1);
    let doc = DwgReader::from_stream(Cursor::new(&source))
        .read()
        .expect("read preview just below the body limit");

    let written = DwgWriter::write_to_vec(&doc).expect("write legacy fallback preview");
    let base = le_u32(&written, PREVIEW_SEEKER);
    let actual = preview_entries(&written);
    let kinds: Vec<_> = actual.iter().map(|(kind, _)| *kind).collect();
    assert_eq!(
        kinds,
        [PNG],
        "a duplicate of the shared byte would reach the reader's body limit; wrote {} bytes",
        le_u32(&written, base + SIZE_OFFSET),
    );
    assert_eq!(actual, [png]);
    assert_roundtrip(&written, &[png]);
}

#[test]
fn keeps_noncanonical_preview_entries_when_writing_ac1021_and_ac1032() {
    let png = preview_entries(HEADER_AND_PNG)[1];
    let entries = [(HEADER, &[0x5a; 80][..]), png, (BMP, &DIB[..])];
    let mut doc = read_two_picture_source();
    for (version, signature) in [
        (DxfVersion::AC1021, b"AC1021"),
        (DxfVersion::AC1032, b"AC1032"),
    ] {
        doc.version = version;
        let written = DwgWriter::write_to_vec(&doc).expect("write drawing in destination version");
        assert_eq!(&written[..6], signature);
        assert_eq!(preview_entries(&written), entries, "{version:?}");
        assert_roundtrip(&written, &entries);
    }
}

#[test]
fn replacement_bmp_gets_a_new_zero_header_not_the_source_header() {
    let mut doc = read_two_picture_source();
    let mut dib = DIB;
    dib[40..43].copy_from_slice(&[255, 65, 42]);
    doc.preview = Some(Preview {
        format: PreviewFormat::Bmp,
        data: dib.to_vec(),
    });
    let written = DwgWriter::write_to_vec(&doc).expect("write replacement BMP preview");
    assert_eq!(
        preview_entries(&written),
        [(HEADER, &[0; 80][..]), (BMP, dib.as_slice())],
    );
}
