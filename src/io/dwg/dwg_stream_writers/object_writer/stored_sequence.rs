//! Writing a polyline, a mesh or a block reference together with its corners,
//! faces, attributes and end marker by the records it was read from.

use super::DwgObjectWriter;
use crate::document::{part_commons, subentity_records, NameTable, Named, NamedKind, StoredParts};
use crate::entities::{EntityCommon, EntityType, RawRecord};
use crate::io::dwg::dwg_stream_readers::object_reader::DwgObjectReader;
use crate::objects::ObjectType;
use crate::types::Handle;
use crate::xdata::ExtendedData;
use std::collections::{HashMap, HashSet};

/// What no longer stands in this save for what it did at the read.
pub(super) struct BrokenNames {
    /// The numbers in the stored records, and whether what the document has
    /// under them is another since the end of the read. One that names what a
    /// save does not write is broken in a drawing nobody changed too.
    numbers: HashMap<Handle, bool>,
    /// The names that entities carry.
    names: HashSet<(NameTable, String)>,
}

/// One of the records, with what the save checks of it and queues for it.
struct SequenceRecord<'r> {
    handle: Handle,
    data: &'r [u8],
    handle_bits: i64,
    has_store_data: bool,
    /// The common data, but for a part that has none of its own.
    common: Option<&'r EntityCommon>,
    extended_data: Option<&'r ExtendedData>,
    extension_dictionary: Option<Handle>,
}

impl DwgObjectWriter<'_> {
    /// What the records that [`Self::write_stored_sequence`] writes name, and
    /// no longer stands for what it did. `None` in a save of another format
    /// than the document says it was read in, which cannot be held against
    /// the read.
    pub(super) fn find_broken_names(&self) -> Option<BrokenNames> {
        if !self.is_format_read() {
            return None;
        }
        let named = self.document.named_as_read();
        let kinds = self.document.kinds_of_named();
        let numbers = named
            .iter()
            .filter(|(name, named)| {
                let now = kinds.get(*name).copied().filter(|kind| match kind {
                    NamedKind::Object(_) | NamedKind::Entity(_) => self.is_writable_object(name),
                    _ => true,
                });
                !named.holds(now)
            })
            .map(|(name, named)| {
                let was_known = *named != Named::Record(None);
                (*name, was_known && !named.holds(kinds.get(name).copied()))
            })
            .collect();
        Some(BrokenNames { numbers, names: self.document.moved_names() })
    }

    /// Whether every application that the data belongs to is in the drawing.
    pub(super) fn has_applications_of(&self, data: &ExtendedData) -> bool {
        data.raw_dwg_eed
            .iter()
            .all(|(app, _)| self.document.app_ids.iter().any(|a| a.handle.value() == *app))
    }

    /// Write `entity` and all of its parts by the records they were read from,
    /// if each of them still says what the drawing does. The answer is one for
    /// all: a part made anew beside a stored owner, or the other way round,
    /// could say something else than it does. Where it is no, nothing is
    /// written. The entity's own record was found fit by [`Self::write_entity`].
    pub(super) fn write_stored_sequence(&mut self, entity: &EntityType) -> bool {
        let document = self.document;
        let Some((read, parts)) = document.stored_sequence(entity) else {
            return false;
        };
        let Some(records) = sequence_records(read, parts) else {
            return false;
        };
        if !records.iter().all(|record| self.is_record_fit(record))
            || self.names_broken(read, &records, false)
        {
            return false;
        }

        for record in &records {
            let is_attribute = matches!(read, EntityType::Insert(_))
                && record.common.is_some_and(|common| common.handle != read.common().handle);
            if let Some(dictionary) = record.extension_dictionary.filter(|h| is_attribute && !h.is_null()) {
                self.owner_overrides.insert(dictionary, record.handle);
            }
            self.queue_named_objects(record.extension_dictionary, record.common);
            // These records have the format's own type codes, but for a block
            // reference that is of a class.
            let is_complete = self.class_counts_complete;
            self.register_raw_object(record.handle, record.data, record.handle_bits);
            self.class_counts_complete = is_complete;
        }
        if let (EntityType::Insert(_), Some(own)) = (read, records.first()) {
            let code = DwgObjectReader::new(Vec::new(), self.dxf_version, Default::default())
                .and_then(|objects| objects.read_raw_record(own.data, own.handle_bits))
                .map(|(code, _)| code);
            if let Some(code) = code.ok().filter(|code| *code >= 500) {
                self.class_instance_counts.entry(code).or_default().has_sequence = true;
            }
        }
        true
    }

    /// Whether the record of a drawn entity, which goes back as it is stored,
    /// names something that is gone from the drawing since the read: a layer, a
    /// line type, a style, a block or an object. The same name can lead to
    /// another one now, so the record is made anew. One that cannot be read
    /// counts as one that does.
    ///
    /// What this does not catch:
    /// - a thing of the same kind under the old number. The record names that
    ///   one, which is right where it is the old thing put back, and a wrong
    ///   link where the name on the entity leads elsewhere. For a row that is
    ///   told by the name, for any other entity it is not;
    /// - an erased entity, a reactor for one: that is no reason to give up all
    ///   that a new record cannot hold;
    /// - a coordinate system that a viewport names;
    /// - what extended data names: its bytes are written again in a new record;
    /// - a number inside a body, a material's for one;
    /// - an entity of a class that is kept as its bytes alone, for which no
    ///   record can be made;
    /// - before AC1015, a picture of an online map and an underlay that are
    ///   stored as an entity of a class, the two kinds that go back by their
    ///   bytes in those formats too.
    ///
    /// A record made anew goes by the names on the entity. Where the entity has
    /// the number itself, the new record states the old one again, and whoever
    /// takes such a thing out has to give the entity the new one: a plot style;
    /// a line type that is gone for good; a tolerance's dimension style; a
    /// viewport's frozen layers, coordinate systems, background, visual style,
    /// shade plot and sun; a multileader's style, line type, arrowhead, text
    /// style and block; a shape's text style; the style of a multiline; the
    /// definition of a picture, a wipeout or an underlay; a table's style, the
    /// text style and the block of its cells and the line type of their borders;
    /// the style of a section's symbol; the scale of a view's border; the text
    /// style of a remote text.
    pub(super) fn names_gone(&self, record: &RawRecord) -> bool {
        if self.gone_names.is_empty() || !self.version.r2000_plus() {
            return false;
        }
        let objects = DwgObjectReader::new(Vec::new(), record.version, Default::default()).ok();
        let named = objects
            .and_then(|objects| objects.record_references(&record.data, record.handle_bits));
        named.is_none_or(|(names, _)| {
            names.iter().any(|name| self.gone_names.contains(&Handle::new(*name)))
        })
    }

    /// Whether an object that an entity names by its number is of the kind that
    /// it has to be, asked only where the number stood for something else at the
    /// read: any other is written as the entity has it.
    pub(super) fn is_still_of_kind(&self, number: &Handle, is_kind: fn(&ObjectType) -> bool) -> bool {
        !self.gone_names.contains(number) || self.document.objects.get(number).is_some_and(is_kind)
    }

    /// Write the caller's own document and no copy of it: what is gone from it
    /// has to be asked first.
    pub(crate) fn find_gone_names(&mut self) {
        self.gone_names = std::sync::Arc::new(self.document.names_gone_since_read());
    }

    /// Whether something around `entity`, which nobody changed and which was
    /// read from the record `own`, changed since the read: that record names
    /// what is gone, or the entity is a row that carries a name or a number
    /// that stands for something else, or that has data in the data store no
    /// longer; or the entity lies, as any can, on the sheet that was shown at
    /// the read, and another is shown now.
    pub(super) fn is_changed_around(&self, entity: &EntityType, own: &RawRecord) -> bool {
        self.document.is_on_sheet_shown_before(entity.common(), self.paper_space_block_handle)
            || self.names_gone(own)
            || self
                .document
                .stored_sequence(entity)
                .and_then(|(read, parts)| Some((read, sequence_records(read, parts)?)))
                .is_some_and(|(read, records)| {
                    records
                        .iter()
                        .any(|record| record.has_store_data && !self.has_kept_store_data(record.handle))
                        || self.names_broken(read, &records, true)
                })
    }

    /// Whether this number in a stored record no longer stands for what it did.
    pub(super) fn is_broken(&self, number: Handle) -> bool {
        self.broken_names.as_ref().is_some_and(|broken| broken.numbers.contains_key(&number))
    }

    fn is_record_fit(&self, record: &SequenceRecord<'_>) -> bool {
        !self.raw_excluded_handles.contains(&record.handle.value())
            && !self.registered_handles.contains(&record.handle.value())
            && record.extended_data.is_none_or(|data| self.has_applications_of(data))
            && record.has_store_data == self.has_kept_store_data(record.handle)
    }

    /// Whether the entity or a part carries a name, or one of the records a
    /// number, that no longer stands for what it did; with `since_read` only
    /// one that still did at the end of the read. What cannot be asked or read
    /// counts as one that does.
    fn names_broken(
        &self,
        read: &EntityType,
        records: &[SequenceRecord<'_>],
        since_read: bool,
    ) -> bool {
        let Some(broken) = self.broken_names.as_deref() else {
            return true;
        };
        if !broken.names.is_empty() && self.document.carries_any(read, &broken.names) {
            return true;
        }
        if broken.numbers.is_empty() {
            return false;
        }
        let Ok(objects) = DwgObjectReader::new(Vec::new(), self.dxf_version, Default::default()) else {
            return true;
        };
        // The numbers of the entity and its parts were held against the entity.
        let own: HashSet<u64> = records.iter().map(|record| record.handle.value()).collect();
        records.iter().any(|record| {
            objects.record_references(record.data, record.handle_bits).is_none_or(|(names, xdata)| {
                names.iter().chain(&xdata).any(|name| {
                    let is_broken = broken.numbers.get(&Handle::new(*name));
                    !own.contains(name) && is_broken.is_some_and(|since| *since || !since_read)
                })
            })
        })
    }

    /// Queue what `write_common_entity_data` queues for a record made anew, so
    /// that the objects of the drawing keep their order in the file.
    pub(super) fn queue_named_objects(
        &mut self,
        extension_dictionary: Option<Handle>,
        common: Option<&EntityCommon>,
    ) {
        let from_common = common.map_or([None; 4], |common| {
            [
                common.color_book_handle,
                common.full_visual_style_handle,
                common.face_visual_style_handle,
                common.edge_visual_style_handle,
            ]
        });
        for named in std::iter::once(extension_dictionary).chain(from_common).flatten() {
            if !named.is_null() && self.is_writable_object(&named) {
                self.object_queue.push_back(named);
            }
        }
    }
}

/// The records of `read`, its own first, then those of its parts in the order
/// in which they are written anew.
fn sequence_records<'r>(
    read: &'r EntityType,
    parts: &'r StoredParts,
) -> Option<Vec<SequenceRecord<'r>>> {
    let with_common = |common: &'r EntityCommon| {
        let record = common.raw_record.as_deref()?;
        Some(SequenceRecord {
            handle: common.handle,
            data: &record.data,
            handle_bits: record.handle_bits,
            has_store_data: common.has_ds_data,
            common: Some(common),
            extended_data: Some(&common.extended_data),
            extension_dictionary: common.xdictionary_handle,
        })
    };
    type StoredPart<'a> = (
        (Handle, Option<&'a crate::entities::SubentityData>),
        (&'a [u8], i64, bool),
    );
    let without = |((handle, data), (bytes, handle_bits, has_store_data)): StoredPart<'r>| {
        Some(SequenceRecord {
            handle,
            data: bytes,
            handle_bits,
            has_store_data,
            common: None,
            extended_data: data.map(|data| &data.extended_data),
            extension_dictionary: data.and_then(|data| data.xdictionary_handle),
        })
    };
    std::iter::once(read.common())
        .chain(part_commons(read))
        .map(with_common)
        .chain(subentity_records(read).zip(parts.records()).map(without))
        .collect()
}
