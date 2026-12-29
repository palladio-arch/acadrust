//! Which record of extended data each block read from a DWG stands for.
//!
//! An application can have several blocks on one entity or object. Its n-th
//! block that decodes is its n-th record, but for those a caller took out
//! since ([`ExtendedData::taken_out`]). A block goes out as it was read while
//! its record still has its values, and else gives its place to the record.

use crate::document::CadDocument;
use crate::io::dwg::dwg_stream_writers::object_writer::are_same_items;
use crate::types::Handle;
use crate::xdata::{same_application, ExtendedData, XDataValue};

/// What a block read is written as.
#[derive(Clone, Copy)]
pub(crate) enum Standing {
    AsRead,
    /// The record of this index.
    Record(usize),
    Gone,
}

pub(crate) struct StandingBlocks {
    /// For each block.
    pub(crate) blocks: Vec<Standing>,
    /// For each record, whether it has a place among the blocks, or none at
    /// all behind bytes that do not decode.
    pub(crate) placed: Vec<bool>,
}

/// What becomes of a record without a block of its own, and the other way round.
#[derive(Clone, Copy)]
pub(crate) struct Unclaimed<'a> {
    /// The applications whose records are written also where they have blocks
    /// and none decodes; `None` for every one.
    pub(crate) beside_opaque: Option<&'a [u64]>,
    /// Whether a block that decodes goes where no record stands for it.
    pub(crate) goes: bool,
    /// Whether the records were not made from the blocks: then all of them are
    /// a caller's, and none stands for a block.
    pub(crate) is_apart: bool,
}

/// For each of the `decoded` blocks of an application, the record that stands
/// for it: `held` are its records in their order, and `taken_out` the places
/// of those a caller took out. First the blocks still there get one, in order,
/// then the free places.
pub(crate) fn pair(decoded: usize, held: &[usize], taken_out: &[usize]) -> Vec<Option<usize>> {
    let mut held = held.iter().copied();
    let mut records = vec![None; decoded];
    let (free, kept): (Vec<usize>, Vec<usize>) =
        (0..decoded).partition(|place| taken_out.contains(place));
    for place in kept.into_iter().chain(free) {
        records[place] = held.next();
    }
    records
}

/// The values of a block, its layers under the names they have now.
pub(crate) fn decode(document: &CadDocument, wide: bool, bytes: &[u8]) -> Option<Vec<XDataValue>> {
    super::eed_codec::decode_values(bytes, wide, |handle| {
        document
            .layers
            .iter()
            .find(|layer| layer.handle.value() == handle)
            .map(|layer| layer.name.clone())
    })
}

/// Whether the values of a block, decoded by [`decode`], are those of a record,
/// a real by its bits: a caller's minus zero is no zero.
/// The record can name a layer as it was named when the drawing was read.
fn is_record(
    document: &CadDocument,
    wide: bool,
    bytes: &[u8],
    values: &[XDataValue],
    record: &[XDataValue],
) -> bool {
    if are_same_items(values, record) {
        return true;
    }
    values.iter().any(|value| matches!(value, XDataValue::LayerName(_)))
        && super::eed_codec::decode_values(bytes, wide, |handle| {
            document.layer_name_read(Handle::new(handle)).map(str::to_string)
        })
        .is_some_and(|values| are_same_items(&values, record))
}

/// Whether two lists of values are equal as numbers, or the same bits: a real
/// that is no number is itself.
pub(crate) fn are_same_values(a: &[XDataValue], b: &[XDataValue]) -> bool {
    a == b || are_same_items(a, b)
}

/// The handles of an application's records in the drawing. A file can have
/// registered one twice.
pub(crate) fn registrations(document: &CadDocument, application: &str) -> Vec<u64> {
    let own = document.app_ids.iter().filter(|entry| same_application(&entry.name, application));
    own.map(|entry| entry.handle.value()).collect()
}

/// Holds `blocks` against the records of `xdata`. An application without a
/// name in the drawing keeps its blocks.
pub(crate) fn stand(
    document: &CadDocument,
    wide: bool,
    xdata: &ExtendedData,
    blocks: &[(u64, &[u8])],
    unclaimed: Unclaimed<'_>,
) -> StandingBlocks {
    let records = xdata.records();
    let mut standing = StandingBlocks {
        blocks: vec![Standing::AsRead; blocks.len()],
        placed: vec![false; records.len()],
    };
    if blocks.is_empty()
        || unclaimed.is_apart
        || (records.is_empty() && !unclaimed.goes && xdata.has_all())
    {
        return standing;
    }
    let names: Vec<Option<&str>> = blocks
        .iter()
        .map(|(app, _)| {
            let app = document.app_ids.iter().find(|entry| entry.handle.value() == *app);
            app.map(|app| app.name.as_str())
        })
        .collect();
    for (first, name) in names.iter().enumerate() {
        let Some(name) = *name else {
            continue;
        };
        let is_its = |other: &Option<&str>| other.is_some_and(|other| same_application(other, name));
        if names[..first].iter().any(is_its) {
            continue;
        }
        let held: Vec<usize> = xdata.indices_of(name).collect();
        let taken_out: Vec<usize> = xdata.taken_out(name).collect();
        if held.is_empty() && taken_out.is_empty() && !unclaimed.goes {
            continue;
        }
        let read: Vec<(usize, Vec<XDataValue>)> = names
            .iter()
            .enumerate()
            .filter(|(_, other)| is_its(other))
            .filter_map(|(index, _)| Some((index, decode(document, wide, blocks[index].1)?)))
            .collect();
        // The one block of an application that decodes stays without its record:
        // a caller takes it out by taking out its bytes as well
        // ([`ExtendedData::remove_record`]). It is the blocks as read that are
        // counted, whatever became of their records since.
        if read.len() == 1 && held.is_empty() && !unclaimed.goes {
            continue;
        }
        if read.is_empty() {
            let is_written = unclaimed
                .beside_opaque
                .is_none_or(|apps| apps.contains(&blocks[first].0));
            for record in held {
                standing.placed[record] = !is_written;
            }
            continue;
        }
        let records_of_blocks = pair(read.len(), &held, &taken_out);
        for (place, (index, values)) in read.iter().enumerate() {
            let Some(record) = records_of_blocks[place] else {
                if unclaimed.goes || taken_out.contains(&place) {
                    standing.blocks[*index] = Standing::Gone;
                }
                continue;
            };
            standing.placed[record] = true;
            standing.blocks[*index] =
                if is_record(document, wide, blocks[*index].1, values, &records[record].values) {
                    Standing::AsRead
                } else {
                    Standing::Record(record)
                };
        }
    }
    standing
}
