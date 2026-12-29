//! The records that a polyline, a mesh or a block reference was read from, its
//! own and those of its corners, faces, attributes and end marker, and what
//! they name. A save writes them back together, or makes all of them anew. A
//! record that is made anew because a caller changed something takes from them
//! what no field holds.

use super::{
    drawn_range, for_each_owned_handle, part_commons, subentity_records, AsRead, CadDocument,
    DrawnRecord, DwgList, OwnedRecord, SeededMap,
};
use crate::entities::{AttributeEntity, EntityType, RawRecord};
use crate::io::dwg::dwg_stream_readers::object_reader::DwgObjectReader;
use crate::io::dwg::parallel::map_slice;
use crate::objects::ObjectType;
use crate::tables::{normalize_name, Table, TableEntry};
use crate::types::{DxfVersion, Handle};
use crate::xdata::{ExtendedData, XDataValue};
use std::collections::{HashMap, HashSet};
use std::mem::Discriminant;
use std::sync::Arc;

/// A record's bytes as [`crate::entities::RawRecord`] has them.
#[derive(Clone)]
pub(crate) struct PartRecord {
    pub(crate) data: Vec<u8>,
    pub(crate) handle_bits: i64,
    /// Whether the record says that it has data in the data store.
    pub(crate) has_store_data: bool,
}

#[derive(Debug, PartialEq)]
struct StoredPart {
    /// Where its bytes end; they begin where those of the part before end.
    end: usize,
    handle_bits: i64,
    has_store_data: bool,
}

/// The records of the parts of an entity.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct StoredParts {
    /// Of those that it holds without a record of their own: the corners of a
    /// 2D and of a 3D polyline in the order of the entity, and the end marker
    /// of every kind, last. In one buffer, since a drawing can have very many
    /// corners.
    bytes: Vec<u8>,
    parts: Vec<StoredPart>,
    /// Whether a part came without its record.
    lacks_one: bool,
    /// Of the others, the corners and faces of a mesh and the attributes. They
    /// share the records with the entity, which loses them when it is changed.
    with_common: Vec<Arc<RawRecord>>,
}

impl StoredParts {
    pub(crate) fn push(&mut self, record: Option<PartRecord>) {
        let Some(record) = record else {
            self.lacks_one = true;
            return;
        };
        self.bytes.extend_from_slice(&record.data);
        self.parts.push(StoredPart {
            end: self.bytes.len(),
            handle_bits: record.handle_bits,
            has_store_data: record.has_store_data,
        });
    }

    /// Each record: its bytes, the size of its row of references in bits and
    /// whether it says that it has data in the data store.
    pub(crate) fn records(&self) -> impl Iterator<Item = (&[u8], i64, bool)> {
        let mut start = 0;
        self.parts.iter().map(move |part| {
            let data = &self.bytes[start..part.end];
            start = part.end;
            (data, part.handle_bits, part.has_store_data)
        })
    }

    /// The records of all parts, those of [`Self::records`] last: their bytes
    /// and the size of their row of references in bits.
    pub(crate) fn all_records(&self) -> impl Iterator<Item = (&[u8], i64)> {
        let with_common =
            self.with_common.iter().map(|record| (record.data.as_slice(), record.handle_bits));
        with_common.chain(self.records().map(|(data, handle_bits, _)| (data, handle_bits)))
    }
}

/// A multiline attribute as it was read, with its record.
#[derive(Debug, Clone)]
pub(super) struct AttributeNote {
    owner: Handle,
    read: AttributeEntity,
    record: Arc<RawRecord>,
}

/// The kind of what a number stands for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum NamedKind {
    TableControl,
    Layer,
    LineType,
    TextStyle,
    DimStyle,
    Application,
    Block,
    BlockMark,
    View,
    Viewport,
    Ucs,
    ViewportEntityHeader,
    Object(Discriminant<ObjectType>),
    Entity(Discriminant<EntityType>),
    Part(OwnedRecord),
}

/// What a number that one of these records names stood for at the read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Named {
    /// The file has no record under it.
    Nothing,
    /// A record of this kind; `None` where the document does not hold it.
    Record(Option<NamedKind>),
    /// An object that a repair gave another number since.
    Moved,
}

impl Named {
    /// Whether the number still stands for what it did, given what it stands
    /// for `now`.
    pub(crate) fn holds(self, now: Option<NamedKind>) -> bool {
        match self {
            Self::Nothing => now.is_none(),
            Self::Record(read) => read.is_some() && read == now,
            Self::Moved => false,
        }
    }
}

/// A table that an entity names a record of by its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum NameTable {
    Layers,
    LineTypes,
    TextStyles,
    Blocks,
    Applications,
}

/// Whether a line type is one of the table. Without a number these are said by
/// a mark in the record and name none.
fn names_line_type(name: &str, number: Option<Handle>) -> bool {
    number.is_some_and(|number| !number.is_null())
        || !["", "ByLayer", "ByBlock", "Continuous"].iter().any(|mark| name.eq_ignore_ascii_case(mark))
}

/// Give `note` every name that `entity` and its parts carry. A record made
/// anew goes by these, where a stored one has numbers.
fn each_carried_name(entity: &EntityType, note: &mut impl FnMut(NameTable, &str)) {
    fn of_xdata(data: &ExtendedData, note: &mut impl FnMut(NameTable, &str)) {
        for record in data.records() {
            note(NameTable::Applications, &record.application_name);
            for value in &record.values {
                if let XDataValue::LayerName(layer) = value {
                    note(NameTable::Layers, layer);
                }
            }
        }
    }

    for common in std::iter::once(entity.common()).chain(part_commons(entity)) {
        note(NameTable::Layers, &common.layer);
        if names_line_type(&common.linetype, common.linetype_handle) {
            note(NameTable::LineTypes, &common.linetype);
        }
        of_xdata(&common.extended_data, note);
    }
    for (_, data) in subentity_records(entity) {
        if let Some(data) = data {
            of_xdata(&data.extended_data, note);
        }
    }
    match entity {
        EntityType::Polyline3D(polyline) => {
            polyline.vertices.iter().for_each(|vertex| note(NameTable::Layers, &vertex.layer));
        }
        EntityType::Insert(insert) => {
            note(NameTable::Blocks, &insert.block_name);
            for attribute in &insert.attributes {
                note(NameTable::TextStyles, &attribute.text_style);
                if let Some(text) = &attribute.embedded_mtext {
                    note(NameTable::TextStyles, &text.style);
                    note(NameTable::Layers, &text.common.layer);
                }
            }
        }
        _ => {}
    }
}

/// The handles of the records that `entity` owns, sorted; `None` where one has
/// none or two have the same.
fn owned_handles(entity: &EntityType) -> Option<Vec<u64>> {
    let mut owned = Vec::new();
    for_each_owned_handle(entity, |handle, _| owned.push(handle.value()));
    let records = part_commons(entity).count() + subentity_records(entity).count();
    let given = owned.len();
    owned.sort_unstable();
    owned.dedup();
    (given == records && owned.len() == records).then_some(owned)
}

/// The numbers that the records of a row name whose owner a reading's visitor
/// changed. They do not stand for the row, but a record made anew takes values
/// from them.
fn names_of_changed(entity: &EntityType, own: &RawRecord, parts: &StoredParts) -> Option<Vec<u64>> {
    let objects = DwgObjectReader::new(Vec::new(), own.version, Default::default()).ok()?;
    let with_common = part_commons(entity).filter_map(|part| part.raw_record.as_deref());
    let mut names = Vec::new();
    for (data, handle_bits) in std::iter::once(own)
        .chain(with_common)
        .map(|record| (record.data.as_slice(), record.handle_bits))
        .chain(parts.records().map(|(data, handle_bits, _)| (data, handle_bits)))
    {
        let (named, xdata) = objects.record_references(data, handle_bits)?;
        names.extend(named.into_iter().chain(xdata).filter(|name| *name != 0));
    }
    names.sort_unstable();
    names.dedup();
    Some(names)
}

/// The numbers that the records of `entity` name, but for those of the entity
/// itself and of its parts, which are held against the entity. `None` where the
/// records cannot stand for the whole entity: one is missing or cannot be read
/// to its end, or the entity's own lists other parts than the entity has.
///
/// The list is taken as a set. The order of its parts in the document is what
/// the read made of it, and nobody changed that where the entity is as read.
fn names_of(entity: &EntityType, parts: &StoredParts) -> Option<Vec<u64>> {
    let own = entity.common().raw_record.as_deref()?;
    let handle = entity.common().handle.value();
    let owned = owned_handles(entity)?;
    let has_end = subentity_records(entity).last().is_some_and(|(end, _)| !end.is_null());
    if parts.lacks_one || !has_end || parts.parts.len() != subentity_records(entity).count() {
        return None;
    }
    let objects = DwgObjectReader::new(Vec::new(), own.version, Default::default()).ok()?;

    // The list of the parts closes the entity's row of references.
    let (mut names, xdata) = objects.record_references(&own.data, own.handle_bits)?;
    let mut listed = names.get(names.len().checked_sub(owned.len())?..)?.to_vec();
    listed.sort_unstable();
    if listed != owned {
        return None;
    }
    names.extend(xdata);
    for part in part_commons(entity) {
        let record = part.raw_record.as_deref()?;
        let (named, xdata) = objects.record_references(&record.data, record.handle_bits)?;
        names.extend(named.into_iter().chain(xdata));
    }
    for (data, handle_bits, _) in parts.records() {
        let (named, xdata) = objects.record_references(data, handle_bits)?;
        names.extend(named.into_iter().chain(xdata));
    }
    names.sort_unstable();
    names.dedup();
    names.retain(|name| *name != 0 && *name != handle && owned.binary_search(name).is_err());
    Some(names)
}

impl CadDocument {
    /// Keep the record of an entity that a reading's visitor changed. The
    /// entity itself has none any more.
    pub(crate) fn keep_changed_record(&mut self, entity: Handle, record: Arc<RawRecord>) {
        Arc::make_mut(&mut self.as_read).records.changed_in_read.insert(entity, record);
    }

    /// Keep the record of an entity that is about to lose it, while a reading
    /// goes on: what the reading fills in is no change, and once a caller
    /// changes the entity, the numbers beside its values are in the record
    /// alone.
    pub(super) fn note_filled_in(&mut self, index: usize) {
        if self.as_read.records.drawn.is_some() {
            return;
        }
        let entity = &self.entities[index];
        if !self.has_read_record(entity) {
            return;
        }
        if let Some(record) = entity.common().raw_record.clone() {
            let entity = entity.common().handle;
            Arc::make_mut(&mut self.as_read).records.filled_in_read.insert(entity, record);
        }
    }

    /// Keep the records of the parts that `owner` took in, if it is in the
    /// document and its own record is kept.
    pub(crate) fn keep_stored_parts(&mut self, owner: Handle, mut parts: StoredParts) {
        let has_record = self.get_entity(owner).is_some_and(|entity| {
            entity.common().raw_record.is_some()
                || self.as_read.records.changed_in_read.contains_key(&owner)
        });
        if has_record && !parts.lacks_one {
            parts.bytes.shrink_to_fit();
            parts.parts.shrink_to_fit();
            Arc::make_mut(&mut self.as_read).records.stored_parts.insert(owner, Arc::new(parts));
        }
    }

    /// Hold the kept records against the entities that the read left, let go of
    /// those that cannot stand for them, and list what the others name.
    pub(crate) fn settle_stored_parts(&mut self, is_in_file: impl Fn(Handle) -> bool) {
        if self.as_read.records.stored_parts.is_empty() {
            return;
        }
        let kept = std::mem::take(&mut Arc::make_mut(&mut self.as_read).records.stored_parts);
        let kept: Vec<(Handle, Arc<StoredParts>)> = kept.into_iter().collect();
        let names = map_slice(&kept, |(owner, parts)| {
            let entity = self.get_entity(*owner)?;
            match self.as_read.records.changed_in_read.get(owner) {
                Some(own) => names_of_changed(entity, own, parts),
                None => names_of(entity, parts),
            }
        });
        let mut named = SeededMap::default();
        let mut stored_parts = SeededMap::default();
        for ((owner, mut parts), names) in kept.into_iter().zip(names) {
            let Some(names) = names else { continue };
            // Shared only with a document that this one was a clone of.
            if let (Some(parts), Some(entity)) = (Arc::get_mut(&mut parts), self.get_entity(owner)) {
                parts.with_common =
                    part_commons(entity).filter_map(|part| part.raw_record.clone()).collect();
            }
            stored_parts.insert(owner, parts);
            for name in names.into_iter().map(Handle::new) {
                named.entry(name).or_insert_with(|| {
                    if is_in_file(name) { Named::Record(None) } else { Named::Nothing }
                });
            }
        }
        let as_read = Arc::make_mut(&mut self.as_read);
        as_read.records.stored_parts = stored_parts;
        as_read.records.named = named;
    }

    /// `named` with the kinds that the numbers stand for now, for the numbers
    /// that the file has a record for.
    pub(super) fn named_now(&self) -> SeededMap<Handle, Named> {
        let kinds = self.kinds_of_named();
        let now = |(name, named): (&Handle, &Named)| match named {
            Named::Nothing => (*name, Named::Nothing),
            Named::Record(_) => (*name, Named::Record(kinds.get(name).copied())),
            Named::Moved => (*name, Named::Moved),
        };
        self.as_read.records.named.iter().map(now).collect()
    }

    /// Give `note` every name in the tables that an entity can carry, as the
    /// tables look names up, and the record it leads to.
    fn each_table_name(&self, mut note: impl FnMut(NameTable, String, Handle)) {
        fn table<T: TableEntry>(
            note: &mut impl FnMut(NameTable, String, Handle),
            table: &Table<T>,
            kind: NameTable,
        ) {
            for entry in table.iter() {
                // Of several of one name the table finds one.
                if let Some(found) = table.get(entry.name()) {
                    note(kind, normalize_name(entry.name()), found.handle());
                }
            }
        }

        table(&mut note, &self.layers, NameTable::Layers);
        table(&mut note, &self.line_types, NameTable::LineTypes);
        table(&mut note, &self.text_styles, NameTable::TextStyles);
        table(&mut note, &self.block_records, NameTable::Blocks);
        table(&mut note, &self.app_ids, NameTable::Applications);
    }

    /// What each name leads to now, if there are kept records to ask it for.
    pub(super) fn names_now(&self) -> SeededMap<(NameTable, String), Handle> {
        let mut names = SeededMap::default();
        if !self.as_read.records.stored_parts.is_empty() {
            self.each_table_name(|table, name, handle| {
                names.insert((table, name), handle);
            });
        }
        names
    }

    /// The names that lead to another record now than at the read, or to one
    /// where they led to none. One that leads nowhere any more is among them
    /// where the record it led to was taken out: the number in the bytes can be
    /// that of a layer's hidden record for one viewport, which is still there.
    /// Where it was renamed, the number is right.
    pub(crate) fn moved_names(&self) -> HashSet<(NameTable, String)> {
        let read = &self.as_read.records.names;
        let now = self.names_now();
        let gone = read.iter().filter(|(name, record)| {
            !now.contains_key(*name) && !self.has_table_record(name.0, **record)
        });
        now.iter()
            .filter(|(name, record)| read.get(*name) != Some(*record))
            .chain(gone)
            .map(|(name, _)| name.clone())
            .collect()
    }

    fn has_table_record(&self, table: NameTable, record: Handle) -> bool {
        fn holds<T: TableEntry>(table: &Table<T>, record: Handle) -> bool {
            table.iter().any(|entry| entry.handle() == record)
        }

        match table {
            NameTable::Layers => holds(&self.layers, record),
            NameTable::LineTypes => holds(&self.line_types, record),
            NameTable::TextStyles => holds(&self.text_styles, record),
            NameTable::Blocks => holds(&self.block_records, record),
            NameTable::Applications => holds(&self.app_ids, record),
        }
    }

    /// The line types that share their name with one that the table finds in
    /// their place, by that name.
    pub(super) fn hidden_line_types(&self) -> SeededMap<Handle, String> {
        self.line_types
            .iter()
            .filter(|entry| {
                self.line_types.get(entry.name()).is_some_and(|found| found.handle() != entry.handle())
            })
            .map(|entry| (entry.handle(), normalize_name(entry.name())))
            .collect()
    }

    /// The multiline attributes of the block references whose records are kept.
    pub(super) fn multiline_attributes(&self) -> SeededMap<Handle, AttributeNote> {
        if self.version < DxfVersion::AC1032 {
            return SeededMap::default();
        }
        let owners = self.as_read.records.stored_parts.keys();
        owners
            .filter_map(|owner| match self.get_entity(*owner)? {
                EntityType::Insert(insert) => Some(insert),
                _ => None,
            })
            .flat_map(|insert| insert.attributes.iter().map(|attribute| (insert.common.handle, attribute)))
            .filter(|(_, attribute)| attribute.embedded_mtext.is_some())
            .filter_map(|(owner, attribute)| {
                let record = attribute.common.raw_record.clone()?;
                let note = AttributeNote { owner, read: attribute.clone(), record };
                Some((attribute.common.handle, note))
            })
            .collect()
    }

    /// The record of a multiline attribute of the block reference `owner`, while
    /// the attribute and the text inside it are what was read.
    pub(crate) fn unchanged_attribute_record(
        &self,
        owner: Handle,
        attribute: &AttributeEntity,
    ) -> Option<&RawRecord> {
        let note = self.as_read.records.multiline_attributes.get(&attribute.common.handle)?;
        // One that came from another reading has the record of that one.
        let record = attribute.common.raw_record.as_ref();
        let is_of_the_read = record.is_none_or(|record| Arc::ptr_eq(record, &note.record));
        (note.owner == owner && is_of_the_read && note.read == *attribute)
            .then_some(note.record.as_ref())
    }

    /// Whether an entity that says `name` and this number for its line type
    /// means the record of the number, although that has another name now. At
    /// the read the name led to another line type of the same name, so it was
    /// the number that told them apart, and it still does.
    pub(crate) fn is_line_type_by_number(&self, name: &str, number: Handle) -> bool {
        let hidden = self.as_read.records.hidden_line_types.get(&number);
        hidden.is_some_and(|read| *read == normalize_name(name))
    }

    /// Note what stored records the entities have before a build adds to them:
    /// the build did not decode those, so it does not vouch for them. An entity
    /// that is still what an earlier read left counts as such. The records of
    /// changed entities that an earlier build kept are forgotten: something new
    /// can have their numbers by now.
    pub(crate) fn note_records_before_build(&mut self) {
        let mut before: Vec<(Arc<RawRecord>, bool)> = self
            .entities
            .iter()
            .filter_map(|entity| {
                let record = entity.common().raw_record.as_ref()?;
                Some((Arc::clone(record), self.as_read.unchanged(entity).is_some()))
            })
            .collect();
        before.sort_unstable_by_key(|(record, _)| Arc::as_ptr(record));
        let records = &mut Arc::make_mut(&mut self.as_read).records;
        let taken_out = std::mem::take(&mut records.taken_out);
        let entities = &self.entity_index;
        self.folded_records.retain(|_, record| {
            entities.contains_key(&record.owner) || !taken_out.contains_key(&record.owner)
        });
        records.before_build = before;
        records.drawn = None;
        records.changed_in_read = SeededMap::default();
        records.filled_in_read = SeededMap::default();
    }

    /// Whether the record that this entity has at the end of a read is what the
    /// entity was read from.
    pub(super) fn has_read_record(&self, entity: &EntityType) -> bool {
        entity.common().raw_record.as_ref().is_some_and(|record| {
            let before = &self.as_read.records.before_build;
            match before.binary_search_by_key(&Arc::as_ptr(record), |(other, _)| Arc::as_ptr(other)) {
                Ok(index) => before[index].1,
                Err(_not_there_before) => true,
            }
        })
    }

    /// The numbers that the kept records name, with what each stood for.
    pub(crate) fn named_as_read(&self) -> &SeededMap<Handle, Named> {
        &self.as_read.records.named
    }

    /// What each number of [`Self::named_as_read`] stands for now. One that
    /// stands for nothing is not listed.
    pub(crate) fn kinds_of_named(&self) -> HashMap<Handle, NamedKind> {
        fn table<T: TableEntry>(
            note: &mut impl FnMut(Handle, NamedKind),
            table: &Table<T>,
            kind: NamedKind,
        ) {
            note(table.handle(), NamedKind::TableControl);
            for entry in table.iter() {
                note(entry.handle(), kind);
            }
        }

        let named = &self.as_read.records.named;
        let mut kinds = HashMap::with_capacity(named.len());
        if named.is_empty() {
            return kinds;
        }
        let mut note = |handle: Handle, kind| {
            if named.contains_key(&handle) {
                kinds.entry(handle).or_insert(kind);
            }
        };
        table(&mut note, &self.layers, NamedKind::Layer);
        table(&mut note, &self.line_types, NamedKind::LineType);
        table(&mut note, &self.text_styles, NamedKind::TextStyle);
        table(&mut note, &self.dim_styles, NamedKind::DimStyle);
        table(&mut note, &self.app_ids, NamedKind::Application);
        table(&mut note, &self.block_records, NamedKind::Block);
        table(&mut note, &self.views, NamedKind::View);
        table(&mut note, &self.vports, NamedKind::Viewport);
        table(&mut note, &self.ucss, NamedKind::Ucs);
        table(&mut note, &self.vx_table, NamedKind::ViewportEntityHeader);
        for block in self.block_records.iter() {
            note(block.block_entity_handle, NamedKind::BlockMark);
            note(block.block_end_handle, NamedKind::BlockMark);
        }
        #[expect(clippy::iter_over_hash_type, reason = "each number is looked up on its own")]
        for name in named.keys() {
            if let Some(object) = self.objects.get(name) {
                note(*name, NamedKind::Object(std::mem::discriminant(object)));
            } else if let Some(entity) = self.get_entity(*name) {
                note(*name, NamedKind::Entity(std::mem::discriminant(entity)));
            }
        }
        // Only a part of an entity is not found by its number.
        if kinds.len() < named.len() {
            for entity in self.entities() {
                for_each_owned_handle(entity, |handle, record| {
                    if named.contains_key(&handle) {
                        kinds.entry(handle).or_insert(NamedKind::Part(record));
                    }
                });
            }
        }
        kinds
    }

    /// Whether `entity` or one of its parts carries one of the names in `moved`.
    pub(crate) fn carries_any(&self, entity: &EntityType, moved: &HashSet<(NameTable, String)>) -> bool {
        let mut is_moved = false;
        let mut ask = |table, name: &str| {
            is_moved = is_moved || moved.contains(&(table, normalize_name(name)));
        };
        each_carried_name(entity, &mut ask);
        // The line type of an end marker, which the entity has no field for.
        let end = subentity_records(entity).last().and_then(|(end, _)| self.folded_records.get(&end));
        if let Some((line_type, number)) = end.and_then(|end| end.linetype.as_ref()) {
            if names_line_type(line_type, *number) {
                ask(NameTable::LineTypes, line_type);
            }
        }
        is_moved
    }

    /// The entity as it was read and the records of its parts, where `entity`
    /// is still what was read and all of its records were kept.
    pub(crate) fn stored_sequence(
        &self,
        entity: &EntityType,
    ) -> Option<(&EntityType, &StoredParts)> {
        let parts = self.stored_parts(entity.common().handle)?;
        Some((self.as_read.unchanged(entity)?.as_ref(), parts))
    }

    /// The records of the parts of this entity, if they were kept.
    pub(crate) fn stored_parts(&self, owner: Handle) -> Option<&StoredParts> {
        self.as_read.records.stored_parts.get(&owner).map(Arc::as_ref)
    }

    /// The record that the entity under this handle was read from, changed or
    /// not, and whether the document still holds the very entity of the read.
    /// `None` for one that was added since, also under an old handle.
    pub(crate) fn record_read(&self, handle: Handle) -> Option<(&RawRecord, bool)> {
        match self.as_read.drawn_record(handle)? {
            DrawnRecord::Bytes(record) => Some((record, false)),
            DrawnRecord::Entity(read) => {
                Some((read.common().raw_record.as_deref()?, self.is_held(handle, Arc::as_ptr(read))))
            }
            DrawnRecord::Filled(read) => Some((&read.1, self.is_held(handle, read.0.as_ptr()))),
        }
    }

    /// Whether the document holds this very entity under the handle.
    fn is_held(&self, handle: Handle, entity: *const EntityType) -> bool {
        self.get_entity(handle).is_some_and(|now| std::ptr::eq(entity, now))
    }

    /// Something new is added under the handle of `entity`: what was read under
    /// it is another's, and what is kept of its parts by their handles is too.
    pub(super) fn forget_stored_record(&mut self, entity: &EntityType) {
        let owner = entity.common().handle;
        if self.as_read.drawn_record(owner).is_some() {
            Arc::make_mut(&mut self.as_read).records.replaced.insert(owner);
        }
        // Also of the parts that the new one does not bring: it can get one
        // under such a handle later.
        let mut gone: HashSet<Handle> = HashSet::new();
        if self.as_read.records.taken_out.contains_key(&owner) {
            let taken_out = Arc::make_mut(&mut self.as_read).records.taken_out.remove(&owner);
            gone.extend(taken_out.into_iter().flatten());
            self.folded_records.retain(|part, record| {
                let is_left = record.owner != owner;
                if !is_left {
                    gone.insert(*part);
                }
                is_left
            });
        } else if self.as_read.records.drawn.is_none() {
            // While a drawing is being read, what is noted is of the new one.
            return;
        }
        gone.insert(owner);
        for_each_owned_handle(entity, |part, _| {
            gone.insert(part);
        });
        gone.retain(|record| self.has_note_by_number(*record));
        // A copy brings the handles of its original's parts, and a part can
        // have gone from one polyline to another: what is noted stays theirs.
        for other in self.entities.iter().filter(|other| other.common().handle != owner) {
            if gone.is_empty() {
                return;
            }
            gone.remove(&other.common().handle);
            for_each_owned_handle(other, |part, _| {
                gone.remove(&part);
            });
        }
        gone.iter().for_each(|record| {
            self.dwg_stated_forms.forget(*record);
            self.dwg_read_notes.empty_plot_styles.remove(record);
            self.dwg_read_notes.missing.remove(&(*record, DwgList::EntityReactors));
            self.dwg_data_store_handles.remove(record);
        });
    }

    /// Whether something is kept of how the record of this number was stored,
    /// beside its bytes.
    fn has_note_by_number(&self, record: Handle) -> bool {
        self.dwg_data_store_handles.contains(&record)
            || self.dwg_stated_forms.line_weights.contains_key(&record)
            || self.dwg_stated_forms.histories.contains_key(&record)
            || self.dwg_stated_forms.underlays.contains_key(&record)
            || self.dwg_read_notes.empty_plot_styles.contains(&record)
            || self.dwg_read_notes.missing.contains_key(&(record, DwgList::EntityReactors))
    }

    /// Whether an image that takes the place of an entity, or comes back for
    /// one, is of another reading and so something new. One that has a stored
    /// record of its own says it by that; `false` where it has none.
    pub(super) fn is_of_another_reading(&self, image: &EntityType) -> bool {
        let Some(record) = &image.common().raw_record else {
            return false;
        };
        let drawn = self.as_read.records.drawn.as_deref().unwrap_or_default();
        !drawn[drawn_range(drawn, image.common().handle)].iter().any(|(_, note)| {
            let read = match note {
                DrawnRecord::Entity(read) => read.common().raw_record.as_ref(),
                DrawnRecord::Filled(read) => Some(&read.1),
                DrawnRecord::Bytes(read) => Some(read),
            };
            read.is_some_and(|read| Arc::ptr_eq(read, record))
        })
    }

    /// An image is in the document now, in the place of `before` or as one that
    /// comes back.
    pub(super) fn note_image(&mut self, image: &EntityType, before: Option<&EntityType>) {
        let handle = image.common().handle;
        if self.is_of_another_reading(image) {
            if let Some(before) = before {
                self.note_taken_out(before);
            }
            self.forget_stored_record(image);
        } else if image.common().raw_record.is_some()
            && self.as_read.records.replaced.contains(&handle)
        {
            Arc::make_mut(&mut self.as_read).records.replaced.remove(&handle);
        }
    }

    /// An entity was taken out, for good or for an undo.
    pub(super) fn note_taken_out(&mut self, entity: &EntityType) {
        let was_read = self.as_read.records.drawn.is_some() || !self.folded_records.is_empty();
        // It can have lost its parts before.
        let can_have_parts = matches!(
            entity,
            EntityType::Polyline2D(_)
                | EntityType::Polyline3D(_)
                | EntityType::PolygonMesh(_)
                | EntityType::PolyfaceMesh(_)
                | EntityType::Insert(_)
        );
        if was_read && can_have_parts {
            let owner = entity.common().handle;
            let taken_out = &mut Arc::make_mut(&mut self.as_read).records.taken_out;
            let parts = taken_out.entry(owner).or_default();
            for_each_owned_handle(entity, |part, _| {
                parts.insert(part);
            });
        }
    }

    /// The name that led to this record of a table at the read.
    pub(crate) fn name_read(&self, table: NameTable, record: Handle) -> Option<&str> {
        let names = &self.as_read.records.names;
        names
            .iter()
            .find(|((of, _), led_to)| *of == table && **led_to == record)
            .map(|((_, name), _)| name.as_str())
    }
}

impl AsRead {
    /// The object under this number has another one now. Something else has the
    /// old number, perhaps of the same kind, so no kept record that names it is
    /// to be written.
    pub(super) fn forget_name(this: &mut Arc<Self>, moved: Handle) {
        if this.records.named.contains_key(&moved) {
            Arc::make_mut(this).records.named.insert(moved, Named::Moved);
        }
    }
}
