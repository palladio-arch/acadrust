//! The records that a polyline, a mesh or a block reference was read from, its
//! own and those of its corners, faces, attributes and end marker, and what
//! they name. A save writes them back together, or makes all of them anew. A
//! record that is made anew because a caller changed something takes from them
//! what no field holds.

use super::{
    for_each_owned_handle, part_commons, subentity_records, AsRead, CadDocument, DrawnRecord,
    OwnedRecord, RecordNotes, SeededMap,
};
use crate::entities::{AttributeEntity, Block, EntityCommon, EntityType, Leader, LeaderCreationType, RawRecord};
use crate::io::dwg::dwg_document_builder::HIDDEN_NAME_APP;
use crate::io::dwg::dwg_stream_readers::object_reader::DwgObjectReader;
use crate::io::dwg::dwg_stream_writers::object_writer::begin_names;
use crate::io::dwg::parallel::map_slice;
use crate::objects::ObjectType;
use crate::tables::{normalize_name, BlockRecord, Table, TableEntry};
use crate::types::{DxfVersion, Handle, Vector3};
use crate::xdata::{ExtendedData, XDataValue};
use std::borrow::Cow;
use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;
use std::mem::Discriminant;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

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

/// The number of a reading that begins. An entity can come over from another
/// document, or back from its serialized form in another process, and must not
/// be taken for one that this reading read. So each process counts on from a
/// start of its own: a hash with a random seed, over the time for a platform
/// that has no source of chance.
fn new_reading() -> NonZeroU64 {
    static START: OnceLock<u64> = OnceLock::new();
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let start = START.get_or_init(|| {
        let since = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH);
        RandomState::new().hash_one(since.map_or(0, |since| since.as_nanos()))
    });
    reading_number(*start, COUNT.fetch_add(1, Ordering::Relaxed))
}

/// The number of the reading `count` in a process that counts from `start`: no
/// two counts below the highest have one number, whatever the start.
pub(super) fn reading_number(start: u64, count: u64) -> NonZeroU64 {
    let number = (u128::from(start) + u128::from(count)) % u128::from(u64::MAX);
    NonZeroU64::MIN.saturating_add(number as u64)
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
        self.dwg_read_notes.missing_in_rows.clear();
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
        let missing = named.iter().filter(|(_, named)| **named == Named::Nothing);
        self.dwg_read_notes.missing_in_rows = missing.map(|(number, _)| *number).collect();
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
        let references: Vec<_> = owners
            .filter_map(|owner| match self.get_entity(*owner)? {
                EntityType::Insert(insert) => Some(insert),
                _ => None,
            })
            .collect();
        // Copies of whole texts: side by side, as the records were read.
        let notes = map_slice(&references, |insert| {
            let attributes = insert.attributes.iter().filter(|attribute| attribute.embedded_mtext.is_some());
            let note = |attribute: &AttributeEntity| {
                let record = attribute.common.raw_record.clone()?;
                let note = AttributeNote { owner: insert.common.handle, read: attribute.clone(), record };
                Some((attribute.common.handle, note))
            };
            attributes.filter_map(note).collect::<Vec<_>>()
        });
        notes.into_iter().flatten().collect()
    }

    /// The record of a multiline attribute of the block reference `owner`, and
    /// the attribute as it was read. `None` for one that is new, or that has a
    /// new text inside.
    pub(crate) fn attribute_read(
        &self,
        owner: Handle,
        attribute: &AttributeEntity,
    ) -> Option<(&RawRecord, &AttributeEntity)> {
        let note = self.as_read.records.multiline_attributes.get(&attribute.common.handle)?;
        let is_text_read = attribute.embedded_mtext.as_deref().is_none_or(|text| {
            text.common.read_as.reading_of(attribute.common.handle).is_some()
        });
        let is_the_same =
            note.owner == owner && is_text_read && self.is_from_reading(&attribute.common);
        is_the_same.then_some((note.record.as_ref(), &note.read))
    }

    /// Whether an entity that says `name` and this number for its line type
    /// means the record of the number, although that has another name now. At
    /// the read the name led to another line type of the same name, so it was
    /// the number that told them apart, and it still does.
    pub(crate) fn is_line_type_by_number(&self, name: &str, number: Handle) -> bool {
        let hidden = self.as_read.records.hidden_line_types.get(&number);
        hidden.is_some_and(|read| *read == normalize_name(name))
    }

    /// A build begins, and with it a reading, whose number this gives. What is
    /// kept of an earlier one is void: something new can have the numbers of its
    /// records by now, and the numbers they name can stand for something else.
    /// Its entities are new from here on.
    pub(crate) fn begin_reading(&mut self) -> NonZeroU64 {
        let reading = new_reading();
        let as_read = Arc::make_mut(&mut self.as_read);
        as_read.records = RecordNotes { reading: Some(reading), ..RecordNotes::default() };
        as_read.substituted.clear();
        as_read.given_handles.clear();
        reading
    }

    /// Whether the record that this entity has at the end of a read is what the
    /// entity was read from by it.
    pub(super) fn has_read_record(&self, entity: &EntityType) -> bool {
        entity.common().raw_record.is_some() && self.is_from_reading(entity.common())
    }

    pub(crate) fn keep_hidden_block_names(&mut self, names: impl Iterator<Item = (Handle, String)>) {
        Arc::make_mut(&mut self.as_read).records.hidden_block_names.extend(names);
    }

    /// The name that the author gave an unnamed block, where a drawing read as
    /// it is stored keeps the block's own: the one by which the ordinary
    /// reading knows it, for as long as the block's data has it.
    pub(crate) fn hidden_block_name(&self, block: &BlockRecord) -> Option<&str> {
        let name = self.as_read.records.hidden_block_names.get(&block.handle)?;
        // A drawing can have the application twice, and data under each.
        let data = self.object_xdata(block.handle)?;
        let has_name = data
            .indices_of(HIDDEN_NAME_APP)
            .flat_map(|index| &data.records()[index].values)
            .any(|value| matches!(value, XDataValue::String(text) if text == name));
        (has_name && block.name.starts_with("*U")).then_some(name)
    }

    /// The attribute definitions in a block, by their handles in rising order.
    fn definitions_in(&self, block: &BlockRecord) -> Vec<Handle> {
        let is_definition = |handle: &Handle| matches!(self.get_entity(*handle), Some(EntityType::AttributeDefinition(_)));
        let mut definitions: Vec<Handle> = block.entity_handles.iter().copied().filter(is_definition).collect();
        definitions.sort_unstable();
        definitions
    }

    /// See [`RecordNotes::unmarked_definitions`].
    pub(super) fn unmarked_definitions(&self) -> SeededMap<Handle, Vec<Handle>> {
        let definitions = self.entities.iter().filter(|entity| matches!(***entity, EntityType::AttributeDefinition(_)));
        let owners: HashSet<Handle> = definitions.map(|entity| entity.common().owner_handle).collect();
        if owners.is_empty() {
            return SeededMap::default();
        }
        let blocks = self.block_records.iter();
        blocks
            .filter(|block| !block.flags.has_attributes && owners.contains(&block.handle))
            .map(|block| (block.handle, self.definitions_in(block)))
            .collect()
    }

    /// Whether a block that was read as one without attribute definitions, but
    /// with some, still has these and no others.
    pub(crate) fn has_unmarked_definitions(&self, block: &BlockRecord) -> bool {
        let read = self.as_read.records.unmarked_definitions.get(&block.handle);
        read.is_some_and(|read| *read == self.definitions_in(block))
    }

    /// Note of each block what a save writes at its beginning by it now.
    pub(crate) fn note_begins(&mut self) {
        if self.version < DxfVersion::AC1018 {
            return;
        }
        let begins = begin_names(self)
            .map(|(block, name)| {
                let other_name = (*name != block.name).then(|| name.into_owned());
                (block.handle, (block.flags.anonymous, other_name))
            })
            .filter(|(_, (is_unnamed, other_name))| *is_unnamed || other_name.is_some())
            .collect();
        Arc::make_mut(&mut self.as_read).records.begins = begins;
    }

    /// Whether `begin`, which is as it was read, still stands for the block, to
    /// whose beginning a save gives `name` now. The name alone does not tell: a
    /// block that is unnamed no more can keep it, while the number in the
    /// stored record was one that readers count anew for an unnamed block.
    pub(crate) fn is_begin_of(&self, begin: &Block, block: &BlockRecord, name: &str) -> bool {
        let bits = |point: Vector3| [point.x, point.y, point.z].map(f64::to_bits);
        let (was_unnamed, name_read) = match self.as_read.records.begins.get(&block.handle) {
            Some((was_unnamed, other_name)) => (*was_unnamed, other_name.as_deref()),
            None => (false, None),
        };
        block.flags.anonymous == was_unnamed
            && name == name_read.unwrap_or(&begin.name)
            && bits(begin.base_point) == bits(block.base_point)
    }

    /// The numbers that the kept records name, with what each stood for.
    pub(crate) fn named_as_read(&self) -> &SeededMap<Handle, Named> {
        &self.as_read.records.named
    }

    /// What each number of [`Self::named_as_read`] stands for now. One that
    /// stands for nothing is not listed.
    pub(crate) fn kinds_of_named(&self) -> HashMap<Handle, NamedKind> {
        self.kinds_of(&self.as_read.records.named)
    }

    /// What each of these numbers stands for now. One that stands for nothing
    /// is not listed.
    pub(super) fn kinds_of<V>(&self, named: &SeededMap<Handle, V>) -> HashMap<Handle, NamedKind> {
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
    /// `None` for one that is new, also under an old handle.
    pub(crate) fn record_read(&self, handle: Handle) -> Option<(&RawRecord, bool)> {
        if !self.is_read_owner(handle) {
            return None;
        }
        match self.as_read.drawn_record(handle)? {
            DrawnRecord::Bytes(record) => Some((record, false)),
            DrawnRecord::Entity(read) => {
                Some((read.common().raw_record.as_deref()?, self.is_held(handle, Arc::as_ptr(read))))
            }
            DrawnRecord::Filled(read) => Some((&read.1, self.is_held(handle, read.0.as_ptr()))),
        }
    }

    /// Whether the reading kept the records of the entities.
    pub(crate) fn has_records_read(&self) -> bool {
        self.as_read.records.drawn.as_deref().is_some_and(|drawn| !drawn.is_empty())
    }

    /// Note on the copy that a save `prepared` which entities it made others
    /// though nobody changed them since the read: nobody chose what they state
    /// anew. The later lines that a definition is taken apart into, which a save
    /// adds behind all others, go with it.
    pub(crate) fn note_remade(&self, prepared: &mut Cow<'_, Self>) {
        let Cow::Owned(prepared) = prepared else {
            return;
        };
        if !self.has_records_read() {
            return;
        }
        let mut remade = HashSet::new();
        for (place, entity) in self.entities.iter().enumerate() {
            let handle = entity.common().handle;
            let is_same = prepared.entities.get(place).is_some_and(|now| Arc::ptr_eq(now, entity));
            if !is_same
                && self.is_read_owner(handle)
                && self.record_read(handle).is_none_or(|(_, is_held)| is_held)
            {
                remade.insert(handle);
            }
        }
        let added = prepared.entities.iter().rev().map(|entity| entity.common());
        for line in added.take_while(|common| !self.entity_index.contains_key(&common.handle)) {
            if line.read_as.record().is_some_and(|read| remade.contains(&read)) {
                remade.insert(line.handle);
            }
        }
        prepared.dwg_read_notes.remade = remade;
    }

    /// Whether the document holds this very entity under the handle.
    fn is_held(&self, handle: Handle, entity: *const EntityType) -> bool {
        self.get_entity(handle).is_some_and(|now| std::ptr::eq(entity, now))
    }

    /// Whether this is what a reading of this document read under its handle,
    /// changed or not. Anything else is new, also where it has the handle.
    pub(crate) fn is_from_reading(&self, common: &EntityCommon) -> bool {
        let reading = common.read_as.reading_of(common.handle);
        reading.is_some() && reading == self.as_read.records.reading
    }

    /// What a save states that `leader` has for its annotation. A program that
    /// gave it one and did not say of what kind gets the kind it is.
    pub(crate) fn written_annotation(&self, leader: &Leader) -> LeaderCreationType {
        let is_unstated = leader.creation_type == LeaderCreationType::NoAnnotation && !self.is_from_reading(&leader.common);
        match self.get_entity(leader.annotation_handle).filter(|_| is_unstated) {
            Some(EntityType::MText(_)) => LeaderCreationType::WithText,
            Some(EntityType::Tolerance(_)) => LeaderCreationType::WithTolerance,
            Some(EntityType::Insert(_)) => LeaderCreationType::WithBlock,
            _ => leader.creation_type,
        }
    }

    /// Whether what is kept under the number `record`, beside the bytes, is of
    /// the record that is being written there: of an entity that was read, or
    /// of a part that such an `owner` had at the read.
    pub(crate) fn is_noted_record(&self, record: Handle, owner: Handle) -> bool {
        match self.get_entity(record) {
            Some(entity) => self.is_from_reading(entity.common()),
            None => {
                self.as_read.records.noted_parts.get(&record) == Some(&owner)
                    && self.is_read_owner(owner)
            }
        }
    }

    /// Whether an entity whose record says that it lies on the shown sheet lies
    /// on the one that was shown at the end of the read, and `shown` is another.
    pub(crate) fn is_on_sheet_shown_before(&self, common: &EntityCommon, shown: Handle) -> bool {
        let before = self.as_read.records.shown_sheet;
        common.entity_mode == Some(1) && common.owner_handle == before && before != shown
    }

    /// Whether the entity under this handle is what was read there.
    pub(crate) fn is_read_owner(&self, owner: Handle) -> bool {
        self.get_entity(owner).is_some_and(|entity| self.is_from_reading(entity.common()))
    }

    /// The parts of this entity that have common data of their own and were not
    /// read under their handles: they are new in it. None where it is new itself.
    pub(crate) fn new_parts(&self, entity: &EntityType) -> HashSet<Handle> {
        if !self.is_from_reading(entity.common()) {
            return HashSet::new();
        }
        part_commons(entity)
            .filter(|part| !self.is_from_reading(part))
            .map(|part| part.handle)
            .collect()
    }

    /// See [`RecordNotes::noted_parts`].
    pub(super) fn noted_parts(&self) -> SeededMap<Handle, Handle> {
        let mut noted = SeededMap::default();
        let marks = &self.dwg_data_store_handles;
        let weights = &self.dwg_stated_forms.line_weights;
        let slots = &self.dwg_read_notes.empty_plot_styles;
        if marks.is_empty() && weights.is_empty() && slots.is_empty() {
            return noted;
        }
        for entity in self.entities.iter().filter(|entity| self.is_from_reading(entity.common())) {
            let owner = entity.common().handle;
            for_each_owned_handle(entity, |part, _| {
                if marks.contains(&part) || weights.contains_key(&part) || slots.contains(&part) {
                    noted.insert(part, owner);
                }
            });
        }
        noted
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
