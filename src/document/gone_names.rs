//! What the tables and the objects of a drawing held when it was read. The
//! stored record of a drawn entity names a layer, a style, a block or an object
//! by its number, and nothing on the entity shows that the number stands for
//! nothing any more. So a save asks here what is gone.

use super::CadDocument;
use crate::objects::ObjectType;
use crate::tables::{Table, TableEntry};
use crate::types::{DxfVersion, Handle};
use std::borrow::Cow;
use std::collections::HashSet;
use std::mem::{discriminant, Discriminant};
use std::sync::Arc;

/// The tables whose records a drawn entity can name.
const TABLES: usize = 6;

/// The numbers that stood for a record of a table or for an object at the end
/// of the read. Drawn entities are left out: one is erased every day, and a
/// record that has it for a reactor would be made anew each time.
#[derive(Debug)]
pub(super) struct NumbersRead {
    /// In the order of [`numbers_in_tables`].
    tables: [Vec<Handle>; TABLES],
    objects: Vec<(Handle, Discriminant<ObjectType>)>,
}

impl NumbersRead {
    pub(super) fn of(document: &CadDocument) -> Self {
        Self {
            tables: numbers_in_tables(document),
            objects: document
                .objects
                .iter()
                .map(|(handle, object)| (*handle, discriminant(object)))
                .collect(),
        }
    }

    /// Those that stand for nothing in `document`, or for a thing of another
    /// kind. A record that only got another name is the same record.
    fn gone_from(&self, document: &CadDocument) -> HashSet<Handle> {
        let mut gone = HashSet::new();
        for (read, now) in self.tables.iter().zip(numbers_in_tables(document)) {
            if *read != now {
                let now: HashSet<Handle> = now.into_iter().collect();
                gone.extend(read.iter().copied().filter(|number| !now.contains(number)));
            }
        }
        let is_there = |(handle, kind): &&(Handle, Discriminant<ObjectType>)| {
            document.objects.get(handle).is_some_and(|object| discriminant(object) == *kind)
        };
        gone.extend(self.objects.iter().filter(|read| !is_there(read)).map(|(handle, _)| *handle));
        gone.remove(&Handle::NULL);
        gone
    }
}

fn numbers_in_tables(document: &CadDocument) -> [Vec<Handle>; TABLES] {
    fn numbers<T: TableEntry>(table: &Table<T>) -> Vec<Handle> {
        table.iter().map(TableEntry::handle).collect()
    }

    [
        numbers(&document.layers),
        numbers(&document.line_types),
        numbers(&document.text_styles),
        numbers(&document.dim_styles),
        numbers(&document.app_ids),
        numbers(&document.block_records),
    ]
}

impl CadDocument {
    /// Tell `prepared`, the copy of this document that a save completes and
    /// writes, what is gone from this one since the read. The copy cannot be
    /// asked: its preparation folds objects away and makes others of another
    /// kind, in a drawing that nobody changed too.
    pub(crate) fn note_gone_names(&self, prepared: &mut Cow<'_, Self>) {
        let gone = self.names_gone_since_read();
        if !gone.is_empty() {
            Arc::make_mut(&mut prepared.to_mut().as_read).records.gone = Arc::new(gone);
        }
    }

    /// The numbers that stood for a record of a table or an object at the read
    /// and no longer do, where this is a caller's document. None in another
    /// format than the one read, in which no stored record goes out, nor before
    /// AC1015, where the references of a record cannot be read without knowing
    /// its kind.
    pub(crate) fn names_gone_since_read(&self) -> HashSet<Handle> {
        if self.version < DxfVersion::AC1015 || !self.is_format_read(self.version) {
            return HashSet::new();
        }
        self.as_read.records.numbers.as_ref().map_or_else(HashSet::new, |read| read.gone_from(self))
    }

    /// What [`Self::note_gone_names`] noted, where this is the copy that a save
    /// writes.
    pub(crate) fn gone_names(&self) -> &Arc<HashSet<Handle>> {
        &self.as_read.records.gone
    }
}
