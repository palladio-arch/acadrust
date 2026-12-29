//! The vertex ids of a polyline in a file before R2010.
//!
//! An LWPOLYLINE holds an id for each vertex from R2010 on, by which a
//! constraint names its edges. In an older file AutoCAD keeps them in the
//! `ACAD_XREC_ROUNDTRIP` record of the polyline's extension dictionary:
//! `102 VERTEXIDENTIFIER`, then groups 310 of at most 127 bytes with 32-bit
//! numbers, the count of the numbers (the ids and itself) and the ids.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use super::CadDocument;
use crate::entities::{EntityType, LwPolyline, RawRecord};
use crate::objects::{ObjectType, XRecordEntry, XRecordValue};
use crate::types::{DxfVersion, Handle};

const RECORD: &str = "ACAD_XREC_ROUNDTRIP";
const KEY: &str = "VERTEXIDENTIFIER";
const CHUNK: usize = 127;

fn is_key(entry: &XRecordEntry) -> bool {
    entry.code == 102 && entry.value.as_string() == Some(KEY)
}

/// The place of the key and its chunks among the entries.
fn section(entries: &[XRecordEntry]) -> Option<std::ops::Range<usize>> {
    let start = entries.iter().position(is_key)?;
    let chunks = entries[start + 1..]
        .iter()
        .take_while(|entry| matches!(entry.value, XRecordValue::Chunk(_)))
        .count();
    Some(start..start + 1 + chunks)
}

/// The ids in the entries of a round-trip record.
fn decode(entries: &[XRecordEntry]) -> Option<Vec<i32>> {
    let bytes: Vec<u8> = entries[section(entries)?]
        .iter()
        .filter_map(|entry| match &entry.value {
            XRecordValue::Chunk(bytes) => Some(bytes.as_slice()),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();
    let mut numbers = bytes
        .as_chunks::<4>().0.iter()
        .map(|four| i32::from_le_bytes([four[0], four[1], four[2], four[3]]));
    let count = numbers.next()?;
    let ids: Vec<i32> = numbers.collect();
    (count as usize == ids.len() + 1).then_some(ids)
}

/// The vertex ids a polyline had at the end of a DWG read, where a record of
/// the file holds ids for it or the read gave it some.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ReadVertexIds {
    ids: Box<[i32]>,
    /// Whether they are those of the record: the polyline had none itself.
    from_record: bool,
}

impl ReadVertexIds {
    fn are_those_of(&self, polyline: &LwPolyline) -> bool {
        self.ids.iter().copied().eq(polyline.vertices.iter().map(|vertex| vertex.vertex_id))
    }
}

/// A polyline that was given vertex ids.
pub(super) struct Numbered {
    pub(super) polyline: Handle,
    pub(super) from_record: bool,
    /// Its stored record, which it lost with that.
    pub(super) stored: Option<Arc<RawRecord>>,
}

fn encode(ids: &[i32]) -> Vec<XRecordEntry> {
    let count = ids.len() as i32 + 1;
    let bytes: Vec<u8> = std::iter::once(&count)
        .chain(ids)
        .flat_map(|number| number.to_le_bytes())
        .collect();
    let chunks = bytes
        .chunks(CHUNK)
        .map(|chunk| XRecordEntry::new(310, XRecordValue::Chunk(chunk.to_vec())));
    std::iter::once(XRecordEntry::string(102, KEY))
        .chain(chunks)
        .collect()
}

impl CadDocument {
    /// The entries of the round-trip record of `polyline`; `owned` is
    /// [`Self::owned_dictionaries`], so that a drawing of many polylines is
    /// not walked for each.
    fn round_trip_entries(
        &self,
        polyline: Handle,
        owned: &HashMap<Handle, Handle>,
    ) -> Option<&[XRecordEntry]> {
        self.round_trip_entries_in(self.extension_dictionary_handle_in(polyline, owned)?)
    }

    fn round_trip_entries_in(&self, dictionary: Handle) -> Option<&[XRecordEntry]> {
        let Some(ObjectType::Dictionary(dictionary)) = self.objects.get(&dictionary) else {
            return None;
        };
        match self.objects.get(&dictionary.get(RECORD)?)? {
            ObjectType::XRecord(record) => Some(&record.entries),
            _ => None,
        }
    }

    /// The ids an older file keeps for the vertices of `polyline`.
    pub(super) fn stored_vertex_ids(
        &self,
        polyline: Handle,
        owned: &HashMap<Handle, Handle>,
    ) -> Option<Vec<i32>> {
        decode(self.round_trip_entries(polyline, owned)?)
    }

    /// [`Self::restore_constraint_vertex_ids`] at the end of a DWG read, with
    /// a note of the ids each polyline has then. In a drawing read as it is
    /// stored a polyline keeps its stored record unless a save in that format
    /// writes the ids into it.
    pub(crate) fn take_read_vertex_ids(&mut self, is_stored: bool) {
        let older = self.version < DxfVersion::AC1024;
        let owned = self.owned_dictionaries();
        let mut sources: HashMap<Handle, bool> = HashMap::new();
        for numbered in self.number_polylines(&owned) {
            if is_stored && (older || numbered.from_record) {
                if let Some(entity) = self.get_entity_mut(numbered.polyline) {
                    entity.common_mut().raw_record = numbered.stored;
                }
            }
            sources.insert(numbered.polyline, numbered.from_record);
        }
        let notes: Vec<(Handle, ReadVertexIds)> = self
            .entities()
            .filter_map(|entity| {
                let EntityType::LwPolyline(polyline) = entity else {
                    return None;
                };
                let handle = polyline.common.handle;
                if self.as_read.substituted.contains(&handle) {
                    return None;
                }
                let from_record = match sources.get(&handle) {
                    Some(from_record) => *from_record,
                    None if older => return None,
                    None => {
                        section(self.round_trip_entries(handle, &owned)?)?;
                        false
                    }
                };
                let ids = polyline.vertices.iter().map(|vertex| vertex.vertex_id).collect();
                Some((handle, ReadVertexIds { ids, from_record }))
            })
            .collect();
        if !notes.is_empty() {
            Arc::make_mut(&mut self.as_read).vertex_ids.extend(notes);
        }
    }

    /// Whether the vertex ids of the polyline stand in its round-trip record
    /// alone, as in the file: a save in the format of the file leaves them out
    /// of the polyline.
    pub(crate) fn has_ids_in_record_alone(&self, polyline: &LwPolyline) -> bool {
        let handle = polyline.common.handle;
        let Some(read) = self.as_read.vertex_ids.get(&handle) else {
            return false;
        };
        read.from_record
            && read.are_those_of(polyline)
            && self
                .extension_dictionary_handle(handle)
                .and_then(|dictionary| decode(self.round_trip_entries_in(dictionary)?))
                .is_some_and(|ids| *ids == *read.ids)
    }

    /// Whether the polyline had ids at the read and has none now. The next read
    /// would give it those of its record again.
    fn has_cleared_vertex_ids(&self, polyline: &LwPolyline) -> bool {
        let read = self.as_read.vertex_ids.get(&polyline.common.handle);
        read.is_some_and(|read| read.ids.iter().any(|id| *id != 0))
            && polyline.vertices.iter().all(|vertex| vertex.vertex_id == 0)
    }

    /// Whether a save in the format of the file leaves the round-trip record of
    /// a polyline as it is. `entries` is what it holds of the ids, and
    /// `has_others` says whether it holds anything beside them.
    fn keeps_stored_vertex_ids(
        &self,
        polyline: &LwPolyline,
        entries: &[XRecordEntry],
        has_others: bool,
    ) -> bool {
        let Some(read) = self.as_read.vertex_ids.get(&polyline.common.handle) else {
            return false;
        };
        if self.has_cleared_vertex_ids(polyline) {
            return false;
        }
        if self.version < DxfVersion::AC1024 {
            return read.are_those_of(polyline);
        }
        // An ordinary read lets go of a record that repeats the polyline's ids
        // and holds nothing else.
        self.is_read_as_stored()
            || has_others
            || (read.from_record && read.are_those_of(polyline))
            || decode(entries).is_none_or(|ids| {
                !ids.iter().copied().eq(polyline.vertices.iter().map(|vertex| vertex.vertex_id))
            })
    }

    /// Takes the ids out of the record, and the record out of the extension
    /// dictionary when nothing else is in it.
    fn drop_stored_vertex_ids(&mut self, polyline: Handle) {
        let Some(record) = self.xrecord_mut(polyline, RECORD) else {
            return;
        };
        let Some(range) = section(&record.entries) else {
            return;
        };
        record.entries.drain(range);
        if !record.entries.is_empty() {
            return;
        }
        let handle = record.handle;
        if let Some(ObjectType::Dictionary(dictionary)) = self
            .extension_dictionary_handle(polyline)
            .and_then(|extension| self.objects.get_mut(&extension))
        {
            dictionary.remove(RECORD);
        }
        self.objects.remove(&handle);
        self.reactors_by_handle.remove(&handle);
    }
}

/// Puts the vertex ids where a file of the version holds them.
pub(crate) fn prepare_vertex_ids(document: &mut Cow<'_, CadDocument>, version: DxfVersion) {
    prepare(document, version, false);
}

/// [`prepare_vertex_ids`] for a DWG save, which leaves the records of the file
/// as they are where it writes the format of the file.
pub(crate) fn prepare_dwg_vertex_ids(document: &mut Cow<'_, CadDocument>) {
    let version = document.version;
    let keeps_records = document.is_format_read(version);
    prepare(document, version, keeps_records);
}

fn prepare(document: &mut Cow<'_, CadDocument>, version: DxfVersion, keeps_records: bool) {
    let older = version < DxfVersion::AC1024;
    let owned = document.owned_dictionaries();
    let changed: Vec<(Handle, Vec<i32>)> = document
        .entities()
        .filter_map(|entity| {
            let EntityType::LwPolyline(polyline) = entity else {
                return None;
            };
            let handle = polyline.common.handle;
            let mut ids: Vec<i32> = Vec::new();
            if older {
                if polyline.vertices.iter().any(|vertex| vertex.vertex_id != 0) {
                    ids.extend(polyline.vertices.iter().map(|vertex| vertex.vertex_id));
                } else if !(keeps_records && document.has_cleared_vertex_ids(polyline)) {
                    return None; // a record it has stays
                }
            }
            let entries = document
                .round_trip_entries(handle, &owned)
                .unwrap_or_default();
            let stored = section(entries).map_or(&[][..], |range| &entries[range]);
            let has_others = entries.len() > stored.len();
            if keeps_records && document.keeps_stored_vertex_ids(polyline, stored, has_others) {
                return None;
            }
            let same = if ids.is_empty() {
                stored.is_empty()
            } else {
                stored == encode(&ids)
            };
            (!same).then_some((handle, ids))
        })
        .collect();
    if changed.is_empty() {
        return;
    }
    let document = document.to_mut();
    for (polyline, ids) in changed {
        document.drop_stored_vertex_ids(polyline);
        if ids.is_empty() {
            continue;
        }
        document.ensure_xrecord(polyline, RECORD);
        if let Some(record) = document.xrecord_mut(polyline, RECORD) {
            record.entries.extend(encode(&ids));
            record.entries_complete = true;
        }
    }
}
