//! DWG preview / thumbnail image container codec (shared by reader + writer).
//!
//! Across every DWG version the preview lives at a raw file offset recorded in
//! the file header's "preview seeker" (byte `0x0D`). The image data itself is
//! stored **uncompressed**, wrapped in a sentinel-bracketed container:
//!
//! ```text
//! [start sentinel : 16 bytes]
//! [overall size   : RL]            // bytes from here (count) to end of image data
//! [images present : RC]            // number of image descriptors that follow
//! images present × {
//!     [code  : RC]                 // 1 = header, 2 = BMP(DIB), 3 = WMF, 6 = PNG
//!     [start : RL]                 // ABSOLUTE file offset of this image's data
//!     [size  : RL]
//! }
//! [image data ...]                 // descriptors' data, contiguous
//! [end sentinel   : 16 bytes]
//! ```
//!
//! `start` is an absolute file offset, so the writer needs to know where the
//! container will be placed (`base`) before it can emit the descriptors.
//! Verified against a real AC1024 file (preview at 0x1C0, header+BMP images).

use std::ops::Range;
use std::sync::Arc;

use crate::document::{CadDocument, Preview, PreviewFormat};
use crate::io::dwg::file_headers::section_definition::{end_sentinels, start_sentinels};

/// Image descriptor codes.
const CODE_HEADER: u8 = 1;
const CODE_BMP: u8 = 2;
const CODE_WMF: u8 = 3;
const CODE_PNG: u8 = 6;

/// Size of the reserved header entry used when authoring a BMP preview.
const HEADER_LEN: usize = 80;
const COUNT_OFFSET: usize = 20;
const DESCRIPTORS_START: usize = COUNT_OFFSET + 1;
const DESCRIPTOR_LEN: usize = 9;
/// Exclusive limit on the on-disk body, from the count through the last byte of data.
pub(crate) const BODY_LIMIT: usize = 64 * 1024 * 1024;

fn payload_start(count: usize) -> usize {
    DESCRIPTORS_START + count * DESCRIPTOR_LEN
}

fn picture_format(kind: u8) -> Option<PreviewFormat> {
    match kind {
        CODE_BMP => Some(PreviewFormat::Bmp),
        CODE_WMF => Some(PreviewFormat::Wmf),
        CODE_PNG => Some(PreviewFormat::Png),
        _ => None,
    }
}

type PrimaryPicture = (PreviewFormat, Range<usize>);

/// The validated source container also holds the original bytes for the
/// value comparison with the public, independently editable picture.
#[derive(Debug)]
pub(crate) struct SourcePreview {
    bytes: Vec<u8>,
    base: u64,
    primary: Option<PrimaryPicture>,
}

impl SourcePreview {
    fn primary(&self) -> Option<(PreviewFormat, &[u8])> {
        let (format, range) = self.primary.as_ref()?;
        Some((*format, &self.bytes[range.clone()]))
    }

    fn entries(&self) -> impl ExactSizeIterator<Item = (u8, &[u8])> + Clone + '_ {
        let table_end = payload_start(usize::from(self.bytes[COUNT_OFFSET]));
        self.bytes[DESCRIPTORS_START..table_end]
            .as_chunks::<DESCRIPTOR_LEN>().0.iter()
            .map(move |descriptor| {
                let range = data_range(descriptor, self.base).expect("validated preview entry");
                (descriptor[0], &self.bytes[range])
            })
    }
}

impl PartialEq for SourcePreview {
    fn eq(&self, other: &Self) -> bool {
        self.entries().eq(other.entries())
    }
}

fn data_range(descriptor: &[u8], base: u64) -> Option<Range<usize>> {
    let start = u32::from_le_bytes(descriptor[1..5].try_into().ok()?);
    let start = usize::try_from(u64::from(start).checked_sub(base)?).ok()?;
    let len = u32::from_le_bytes(descriptor[5..9].try_into().ok()?) as usize;
    Some(start..start.checked_add(len)?)
}

/// A present result means the whole nonempty list can be retained. The inner
/// option identifies the first picture, if any of its entries are pictures.
fn validated_primary(bytes: &[u8], base: u64) -> Option<Option<PrimaryPicture>> {
    let data_end = bytes.len().checked_sub(end_sentinels::PREVIEW.len())?;
    if overall_size(bytes)? != data_end.checked_sub(COUNT_OFFSET)?
        || bytes[data_end..] != end_sentinels::PREVIEW
    {
        return None;
    }
    let count = usize::from(*bytes.get(COUNT_OFFSET)?);
    if count == 0 {
        return None;
    }
    let data_start = payload_start(count);
    let table = bytes.get(..data_end)?.get(DESCRIPTORS_START..data_start)?;
    // The writer lays out the entries separately. Their combined bytes must
    // fit both the source budget and a body the reader will accept on the next save.
    let body_prefix_len = data_start - COUNT_OFFSET;
    let mut remaining = bytes.len().min(BODY_LIMIT - 1 - body_prefix_len);
    let mut primary = None;
    for descriptor in table.as_chunks::<DESCRIPTOR_LEN>().0 {
        let range = data_range(descriptor, base)?;
        if range.start < data_start || range.end > data_end {
            return None;
        }
        // Count each descriptor's payload even when it aliases another entry.
        remaining = remaining.checked_sub(range.len())?;
        if primary.is_none() && !range.is_empty() {
            primary = picture_format(descriptor[0]).map(|format| (format, range));
        }
    }
    Some(primary)
}

pub(crate) fn read_preview(document: &mut CadDocument, bytes: Vec<u8>, base: u64) {
    if let Some(primary) = validated_primary(&bytes, base) {
        let source = SourcePreview {
            bytes,
            base,
            primary,
        };
        document.preview = source.primary().map(|(format, data)| Preview {
            format,
            data: data.to_vec(),
        });
        document.source_preview = Some(Arc::new(source));
    } else {
        // A malformed list still exposes the legacy best-effort picture.
        document.preview = parse_preview(&bytes, base);
    }
}

/// Total byte length of a preview container given its `overall size` field.
///
/// `overall size` spans the count byte through the end of the image data, so
/// the whole container is `sentinel(16) + size(4) + overall + end sentinel(16)`.
pub fn container_len(overall_size: usize) -> usize {
    16 + 4 + overall_size + 16
}

/// Read the `overall size` field from the start of a container, if `bytes`
/// begins with the preview start sentinel. Lets the reader learn how many bytes
/// to read before parsing.
pub fn overall_size(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 20 || bytes[..16] != start_sentinels::PREVIEW {
        return None;
    }
    Some(u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) as usize)
}

/// Parse a preview container beginning at file offset `base` (the preview
/// seeker value). `bytes` must start at `base` and cover the image data.
/// Returns the first BMP/WMF/PNG image found, or `None`.
pub fn parse_preview(bytes: &[u8], base: u64) -> Option<Preview> {
    if bytes.len() < 21 || bytes[..16] != start_sentinels::PREVIEW {
        return None;
    }
    let count = bytes[20] as usize;
    let mut off = 21usize;
    for _ in 0..count {
        if off + 9 > bytes.len() {
            break;
        }
        let code = bytes[off];
        let start = u32::from_le_bytes([
            bytes[off + 1],
            bytes[off + 2],
            bytes[off + 3],
            bytes[off + 4],
        ]) as u64;
        let size = u32::from_le_bytes([
            bytes[off + 5],
            bytes[off + 6],
            bytes[off + 7],
            bytes[off + 8],
        ]) as usize;
        off += 9;
        let Some(format) = picture_format(code) else {
            continue; // header or unrecognized entry
        };
        // `start` is absolute; translate to a slice offset within `bytes`.
        let rel = start.checked_sub(base)? as usize;
        let end = rel.checked_add(size)?;
        if size == 0 || end > bytes.len() {
            continue;
        }
        return Some(Preview {
            format,
            data: bytes[rel..end].to_vec(),
        });
    }
    None
}

pub(crate) fn build_document_preview(document: &CadDocument, base: u64) -> Vec<u8> {
    let picture = document.preview.as_ref();
    if let Some(source) = &document.source_preview {
        if source.primary() == picture.map(|p| (p.format, p.data.as_slice())) {
            return build_entries(source.entries(), base);
        }
    }
    build_preview(picture, base)
}

/// Build a preview container for a caller's picture at file offset `base`.
///
/// With `None` (or empty data), returns the minimal empty preview. A BMP is
/// preceded by an 80-byte reserved header; PNG/WMF use a single descriptor.
pub fn build_preview(preview: Option<&Preview>, base: u64) -> Vec<u8> {
    let p = match preview {
        Some(p) if !p.data.is_empty() => p,
        _ => return empty_preview(),
    };

    let (code, with_header) = match p.format {
        PreviewFormat::Bmp => (CODE_BMP, true),
        PreviewFormat::Wmf => (CODE_WMF, false),
        PreviewFormat::Png => (CODE_PNG, false),
    };
    let picture = (code, p.data.as_slice());
    if with_header {
        let header = (CODE_HEADER, &[0u8; HEADER_LEN][..]);
        build_entries([header, picture].into_iter(), base)
    } else {
        build_entries([picture].into_iter(), base)
    }
}

fn build_entries<'a>(
    entries: impl ExactSizeIterator<Item = (u8, &'a [u8])> + Clone,
    base: u64,
) -> Vec<u8> {
    let count = entries.len();
    let data_start = payload_start(count);
    let payload_len: usize = entries.clone().map(|(_, data)| data.len()).sum();
    let overall = data_start - COUNT_OFFSET + payload_len;

    let mut out = Vec::with_capacity(container_len(overall));
    out.extend_from_slice(&start_sentinels::PREVIEW);
    out.extend_from_slice(&(overall as u32).to_le_bytes());
    out.push(count as u8);
    let mut start = base + data_start as u64;
    for (code, data) in entries.clone() {
        push_descriptor(&mut out, code, start, data.len() as u32);
        start += data.len() as u64;
    }
    for (_, data) in entries {
        out.extend_from_slice(data);
    }
    out.extend_from_slice(&end_sentinels::PREVIEW);
    out
}

fn push_descriptor(out: &mut Vec<u8>, code: u8, start: u64, size: u32) {
    out.push(code);
    out.extend_from_slice(&(start as u32).to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
}

/// The minimal valid preview: sentinels wrapping `overall size = 1`, `count = 0`.
pub fn empty_preview() -> Vec<u8> {
    build_entries(std::iter::empty(), 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_roundtrips_to_none() {
        let base = 0x1c0;
        let bytes = build_preview(None, base);
        assert_eq!(bytes, empty_preview());
        assert_eq!(parse_preview(&bytes, base), None);
    }

    #[test]
    fn png_roundtrips() {
        let base = 0x300;
        let img = Preview {
            format: PreviewFormat::Png,
            data: vec![0x89, b'P', b'N', b'G', 1, 2, 3, 4, 5],
        };
        let bytes = build_preview(Some(&img), base);
        // one descriptor, no header
        assert_eq!(bytes[20], 1);
        assert_eq!(parse_preview(&bytes, base), Some(img));
    }

    #[test]
    fn bmp_roundtrips_with_header() {
        let base = 0x1c0;
        let dib = vec![0x28u8; 1200];
        let img = Preview {
            format: PreviewFormat::Bmp,
            data: dib,
        };
        let bytes = build_preview(Some(&img), base);
        // two descriptors: header + BMP
        assert_eq!(bytes[20], 2);
        // overall size == container minus the 36 wrapper bytes
        let overall = overall_size(&bytes).unwrap();
        assert_eq!(container_len(overall), bytes.len());
        assert_eq!(parse_preview(&bytes, base), Some(img));
    }

    #[test]
    fn absolute_start_offsets() {
        // Mirrors the real AC1024 file: header at data_rel, BMP after it.
        let base = 0x1c0;
        let img = Preview {
            format: PreviewFormat::Bmp,
            data: vec![7u8; 100],
        };
        let bytes = build_preview(Some(&img), base);
        // descriptor[1] (BMP) start field at container offset 21 + 9 + 1.
        let s = u32::from_le_bytes([bytes[31], bytes[32], bytes[33], bytes[34]]) as u64;
        // BMP data starts after: sentinel16 + size4 + count1 + 2*desc(18) + header80
        assert_eq!(s, base + 16 + 4 + 1 + 18 + 80);
    }
}
