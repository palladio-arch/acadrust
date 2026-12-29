//! Encode / decode the annotative flag carried in `AcadAnnotative` EED.
//!
//! STYLE / DIMSTYLE / TABLESTYLE records have no native annotative field, so
//! ACAD stores it as extended data under the `AcadAnnotative` application,
//! exactly mirroring the DXF XDATA form `AnnotativeData { 1 <flag> }`.
//!
//! These functions produce / parse the raw EED data-item byte block (the bytes
//! that follow the `[length][app handle]` header), per the ODA `.dwg`
//! specification, §28 "Extended Entity Data":
//!   * code `0` string — R2007+: 2-byte char count then UTF-16LE; earlier:
//!     1-byte length, 2-byte codepage, then single-byte chars.
//!   * code `2` control — one byte: `0` = `{`, `1` = `}`.
//!   * code `70` short — 2 bytes little-endian.

const ANNOTATIVE_DATA: &str = "AnnotativeData";

/// Build the `AcadAnnotative` EED data-item bytes for `flag`.
/// `wide` selects the R2007+ UTF-16 string encoding.
pub(crate) fn encode(wide: bool, flag: bool) -> Vec<u8> {
    let mut b = Vec::new();

    // code 0: string "AnnotativeData"
    b.push(0);
    if wide {
        let units: Vec<u16> = ANNOTATIVE_DATA.encode_utf16().collect();
        b.extend_from_slice(&(units.len() as u16).to_le_bytes());
        for u in units {
            b.extend_from_slice(&u.to_le_bytes());
        }
    } else {
        b.push(ANNOTATIVE_DATA.len() as u8);
        b.extend_from_slice(&0u16.to_le_bytes()); // codepage
        b.extend_from_slice(ANNOTATIVE_DATA.as_bytes());
    }

    // code 2: '{'
    b.push(2);
    b.push(0);
    // code 70: class version = 1
    b.push(70);
    b.extend_from_slice(&1i16.to_le_bytes());
    // code 70: annotative flag
    b.push(70);
    b.extend_from_slice(&(flag as i16).to_le_bytes());
    // code 2: '}'
    b.push(2);
    b.push(1);

    b
}

/// The annotative flag that `AcadAnnotative` EED data-item blocks say. `None`
/// if none of them parses as the expected items.
pub(crate) fn decode_flags<'b>(blocks: impl Iterator<Item = &'b [u8]>, wide: bool) -> Option<bool> {
    let blocks: Vec<_> = blocks
        .filter_map(|bytes| super::eed_codec::decode_values(bytes, wide, |_| None))
        .collect();
    super::library_eed::annotative_among(blocks.iter().map(Vec::as_slice))
}

#[cfg(test)]
fn decode_flag(bytes: &[u8], wide: bool) -> Option<bool> {
    decode_flags(std::iter::once(bytes), wide)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_wide() {
        assert_eq!(decode_flag(&encode(true, true), true), Some(true));
        assert_eq!(decode_flag(&encode(true, false), true), Some(false));
    }

    #[test]
    fn roundtrip_narrow() {
        assert_eq!(decode_flag(&encode(false, true), false), Some(true));
        assert_eq!(decode_flag(&encode(false, false), false), Some(false));
    }
}
