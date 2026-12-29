//! The values this library keeps in fields of its own and writes as extended
//! data: a layer's description, the annotative mark, a text style's typeface
//! and, before R2007, a block's units.
//!
//! An application can have several blocks on one record. For each value one
//! function says whether a block holds it, and what: the reader takes it from
//! the first block that does, and the writer puts a changed one there.

use crate::tables::block_record::design_center_units;
use crate::xdata::XDataValue;

/// The description in a block of
/// [`LAYER_DESCRIPTION_APP`](crate::tables::layer::LAYER_DESCRIPTION_APP): the
/// second of its texts.
pub(crate) fn description_in(values: &[XDataValue]) -> Option<&str> {
    texts(values).nth(1)
}

pub(crate) fn texts(values: &[XDataValue]) -> impl Iterator<Item = &str> {
    values.iter().filter_map(|value| match value {
        XDataValue::String(text) => Some(text.as_str()),
        _ => None,
    })
}

/// The flag of the annotative mark, `AnnotativeData { 1 <flag> }`.
pub(crate) fn annotative_in(values: &[XDataValue]) -> Option<bool> {
    let label = values
        .iter()
        .position(|value| matches!(value, XDataValue::String(text) if text == "AnnotativeData"))?;
    match values.get(label + 1..)? {
        [XDataValue::ControlString(_), XDataValue::Integer16(_), XDataValue::Integer16(flag), ..] => {
            Some(*flag != 0)
        }
        _ => None,
    }
}

/// The flag that the `AcadAnnotative` blocks of a style say: that of the first
/// with the mark, or else, as another program can leave it, the last number of
/// 16 bits in the first block that has one.
pub(crate) fn annotative_among<'v>(
    blocks: impl Iterator<Item = &'v [XDataValue]> + Clone,
) -> Option<bool> {
    blocks.clone().find_map(annotative_in).or_else(|| {
        blocks.into_iter().find_map(|values| {
            values.iter().rev().find_map(|value| match value {
                XDataValue::Integer16(flag) => Some(*flag != 0),
                _ => None,
            })
        })
    })
}

/// The typeface in the `ACAD` data of a text style, its first text, and the
/// flags of its font, the last number of 32 bits.
pub(crate) fn typeface_in(values: &[XDataValue]) -> Option<(&str, i32)> {
    let typeface = texts(values).next()?;
    let flags = values.iter().rev().find_map(|value| match value {
        XDataValue::Integer32(flags) => Some(*flags),
        _ => None,
    });
    Some((typeface, flags.unwrap_or(super::typeface_eed::DEFAULT_FONT_FLAGS)))
}

/// Whether a block holds the value that `written`, a record this library makes
/// for one of the values above, updates.
pub(crate) fn holds(written: &[XDataValue], values: &[XDataValue]) -> bool {
    if design_center_units(written).is_some() {
        design_center_units(values).is_some()
    } else if annotative_in(written).is_some() {
        annotative_in(values).is_some()
    } else if matches!(written, [XDataValue::String(_), XDataValue::Integer32(_)]) {
        typeface_in(values).is_some()
    } else {
        description_in(values).is_some()
    }
}
