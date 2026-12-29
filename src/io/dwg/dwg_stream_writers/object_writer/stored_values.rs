//! What a record that is made anew, because a caller changed something, takes
//! from the record it was read from: the values that no field holds.
//!
//! A corner of a 2D or a 3D polyline and an end marker have no fields for most
//! of their common values, so those come from their records. Each is the part's
//! own, but for a layer, a colour and a line type that were the owner's: those
//! follow the owner. A value that a caller can set wins over the stored one.
//!
//! The other records have a field for every common value, but for three
//! numbers: the bits of a true colour beside its red, green and blue, the full
//! number for the visibility, and the one of two that says the line weight.
//! Each is taken only while the value it belongs to is what the record says.
//!
//! The text inside a multiline attribute has fields for its common values that
//! the reader does not fill, and none for the data behind it that make it
//! annotative. All of it is taken while the attribute is what was read; a
//! caller who changes it has changed what these data describe. Its reactors and
//! its dictionary stay lost, and so does all of it for an attribute definition
//! and for an attribute without a block reference.
//!
//! What the records of a polyline, a mesh or a block reference name and is gone
//! is not written, whether the number comes from a record or from a field.
//!
//! Nothing is taken for a new entity, in another format than the one read or
//! before R2004, after a read without the stored bytes, for a corner that got
//! another handle, or for a row whose records the read did not keep. What stays
//! lost of a part is its stored picture, a colour's name in the record itself,
//! and a reference to an object that a repair gave another number.

use super::common::{
    OBJ_INSERT, OBJ_MINSERT, OBJ_POLYLINE_2D, OBJ_SEQEND, OBJ_VERTEX_2D, OBJ_VERTEX_3D,
};
use super::DwgObjectWriter;
use crate::document::{NameTable, Named};
use crate::entities::EntityType;
use crate::io::dwg::dwg_reference_type::DwgReferenceType;
use crate::io::dwg::dwg_stream_readers::object_reader::{
    entities::{read_attribute_entity_with_text_values, EmbeddedCommon, EmbeddedTextValues},
    DwgObjectReader, EntityCommonData, EntityNumbers,
};
use crate::objects::ObjectType;
use crate::tables::normalize_name;
use crate::types::{Color, Handle, LineWeight, Transparency};
use std::collections::HashMap;

/// The common data of a record as the file has it.
pub(super) struct StoredRecord {
    data: EntityCommonData,
    numbers: EntityNumbers,
}

impl StoredRecord {
    /// The number for the visibility, while the record is as visible as it was.
    pub(super) fn invisibility(&self, invisible: bool) -> i16 {
        if self.data.invisible == invisible {
            self.numbers.invisibility
        } else {
            i16::from(invisible)
        }
    }

    /// The number for the line weight, while it means the one there is now.
    pub(super) fn line_weight(&self, line_weight: LineWeight) -> Option<u8> {
        Some(self.data.line_weight).filter(|number| LineWeight::from_dwg_index(*number) == line_weight)
    }

    /// The 32 bits of a colour and what stands beside them in its word, while
    /// it is the colour there is now and that is not of a book.
    pub(super) fn color(&self, color: &Color, book: Option<Handle>) -> Option<(u32, u16)> {
        let is_same = self.data.color == *color && book.is_none_or(|book| book.is_null());
        self.numbers.color.filter(|_| is_same).map(|long| (long, self.data.color_word & 0x1FFF))
    }

    /// What it names but for its owner, its layer and its extended data.
    fn references(&self) -> impl Iterator<Item = Handle> + '_ {
        let data = &self.data;
        let single = [
            data.xdictionary_handle,
            data.color_book_handle,
            (data.linetype_flags == 0b11).then_some(data.linetype_handle),
            data.material_handle,
            data.plotstyle_handle,
            data.full_visual_style_handle,
            data.face_visual_style_handle,
            data.edge_visual_style_handle,
        ];
        data.reactors.iter().copied().chain(single.into_iter().flatten()).map(Handle::new)
    }
}

/// The records that an entity and its parts were read from, and what the owner
/// has now of what a part can follow.
pub(super) struct RecordsRead {
    owner: StoredRecord,
    /// The numbers of the classes that a block reference can be of.
    reference_classes: Vec<i16>,
    /// Whether the records of the parts were kept, and what all of them name.
    pub(super) is_row: bool,
    parts: HashMap<u64, StoredRecord>,
    color: Color,
    book: Option<Handle>,
    /// Whether these two still are what the owner's record says.
    has_color_read: bool,
    pub(super) line_type: (String, Option<Handle>),
    /// What the records of the multiline attributes state of the text inside,
    /// by the attribute.
    texts: HashMap<u64, TextRead>,
}

/// What is left of what the record of a multiline attribute states of the text
/// inside it.
pub(super) enum TextRead {
    /// All of it: nobody changed the attribute.
    Whole(EmbeddedTextValues),
    /// Of a changed one, the line type and the material, each while the text's
    /// field for it is as it was read. They do not hang on the place, the size
    /// or the words of the text.
    Styles { line_type: Option<(u8, u64)>, material: Option<(u8, u64)> },
}

impl RecordsRead {
    /// The record that this one was read from: of the same handle, the same
    /// kind and the same owner.
    pub(super) fn record(
        &self,
        type_code: i16,
        handle: Handle,
        owner: Handle,
    ) -> Option<&StoredRecord> {
        let own = Handle::new(self.owner.data.common.handle);
        let stored = if handle == own {
            &self.owner
        } else {
            self.parts.get(&handle.value()).filter(|_| owner == own)?
        };
        // A block reference can have become one in rows and columns, and one of
        // a class is written as a plain one or as one of the other class.
        let read = stored.data.common.type_code;
        let is_reference = |kind: i16| {
            matches!(kind, OBJ_INSERT | OBJ_MINSERT)
                || handle == own && self.reference_classes.contains(&kind)
        };
        (read == type_code || is_reference(read) && is_reference(type_code)).then_some(stored)
    }

    pub(super) fn text_values(&self, attribute: Handle) -> Option<&TextRead> {
        self.texts.get(&attribute.value())
    }
}

/// The line type of a part that has no field for it.
pub(super) enum PartLineType {
    /// The one that its owner has now.
    Owners,
    /// The flags, and the line type where they are 3.
    Stated(u8, Handle),
}

/// The common values of a part that has no fields for them.
pub(super) struct PartValues {
    pub(super) color: Color,
    pub(super) book: Option<Handle>,
    pub(super) transparency: Transparency,
    pub(super) linetype_scale: f64,
    pub(super) invisible: bool,
    /// `None` where it is the one that the writer of the part gives.
    pub(super) layer: Option<Handle>,
    pub(super) line_type: PartLineType,
    /// `None` where the part has a field for it.
    pub(super) line_weight: Option<LineWeight>,
    pub(super) material: (u8, Option<Handle>),
    pub(super) shadow: u8,
    pub(super) plot_style: (u8, Option<Handle>),
    pub(super) visual_styles: [Option<Handle>; 3],
}

impl DwgObjectWriter<'_> {
    /// What `entity` and its parts were read from, for a record of them that is
    /// made anew: where a caller changed the entity or something that its
    /// records name. An entity that is the very one read, and is made anew for
    /// another reason, takes nothing, unless `is_changed` says that the change
    /// is in what it belongs to.
    pub(super) fn find_records_read(
        &self,
        entity: &EntityType,
        is_changed: bool,
    ) -> Option<RecordsRead> {
        if !self.version.r2004_plus() || !self.is_format_read() {
            return None;
        }
        let common = entity.common();
        let (own, is_as_read) = self.document.record_read(common.handle)?;
        let parts = self.document.stored_parts(common.handle);
        if own.version != self.dxf_version
            || is_as_read && !is_changed && !self.is_changed_around(entity, own)
        {
            return None;
        }
        let objects = DwgObjectReader::new(Vec::new(), self.dxf_version, Default::default()).ok()?;
        let read = |data: &[u8], handle_bits: i64| {
            let (type_code, mut reader) = objects.read_raw_record(data, handle_bits).ok()?;
            let (data, numbers) = objects.read_common_entity_data_numbered(&mut reader, type_code);
            (!reader.has_error()).then_some(StoredRecord { data, numbers })
        };
        let owner = read(&own.data, own.handle_bits)?;
        let reference_classes = self
            .document
            .classes
            .iter()
            .filter(|class| {
                ["ACDBVIEWREPBLOCKREFERENCE", "ACIDBLOCKREFERENCE"]
                    .iter()
                    .any(|name| class.dxf_name.eq_ignore_ascii_case(name))
            })
            .map(|class| class.class_number)
            .collect();
        let is_row = parts.is_some();
        let parts = parts
            .into_iter()
            .flat_map(|parts| parts.all_records())
            .filter_map(|(data, handle_bits)| read(data, handle_bits))
            .map(|record| (record.data.common.handle, record))
            .filter(|(part, _)| !self.new_parts.contains(&Handle::new(*part)))
            .collect();

        let book = common.color_book_handle.filter(|book| !book.is_null());
        let has_color_read = match named(owner.data.color_book_handle) {
            None => book.is_none() && owner.data.color == common.color,
            // The document has the colour that the book gives.
            Some(read) => {
                book == Some(read)
                    && (owner.data.color == common.color
                        || matches!(self.document.objects.get(&read),
                            Some(ObjectType::BookColor(of_book)) if of_book.color == common.color))
            }
        };
        let line_type = if self.is_line_type_gone(&common.linetype, common.linetype_handle) {
            (String::new(), None)
        } else {
            (common.linetype.clone(), common.linetype_handle)
        };
        let texts = match entity {
            EntityType::Insert(insert) if self.version.r2018_plus(self.dxf_version) => insert
                .attributes
                .iter()
                .filter_map(|attribute| {
                    let (record, read) = self.document.attribute_read(common.handle, attribute)?;
                    let (type_code, mut reader) =
                        objects.read_raw_record(&record.data, record.handle_bits).ok()?;
                    objects.read_common_entity_data(&mut reader, type_code);
                    let (_, values) = read_attribute_entity_with_text_values(
                        &mut reader,
                        self.version,
                        self.dxf_version,
                    );
                    let values = values.filter(|_| !reader.has_error())?;
                    let text = if read == attribute {
                        TextRead::Whole(values)
                    } else {
                        let now = &attribute.embedded_mtext.as_deref()?.common;
                        let read = &read.embedded_mtext.as_deref()?.common;
                        let has_line_type = now.linetype == read.linetype
                            && now.linetype_handle == read.linetype_handle;
                        let has_material = now.material_flags == read.material_flags
                            && now.material_handle == read.material_handle;
                        TextRead::Styles {
                            line_type: has_line_type.then_some(values.common.line_type),
                            material: has_material.then_some(values.common.material),
                        }
                    };
                    Some((attribute.common.handle.value(), text))
                })
                .collect(),
            _ => HashMap::new(),
        };
        let color = common.color;
        Some(RecordsRead {
            owner,
            reference_classes,
            is_row,
            parts,
            color,
            book,
            has_color_read,
            line_type,
            texts,
        })
    }

    /// The index for a true colour that no stored record states: the nearest of
    /// the table, the lowest of several, as AutoCAD writes it. It is 0 for what
    /// was read and takes nothing from its record, since nobody chose its colour;
    /// but not where the reading kept no records, which would tell what is new.
    /// It is 0 too for what the save alone made another, and for its parts.
    pub(super) fn new_color_index(&self, color: &Color, record: Handle, owner: Handle) -> u16 {
        let is_read = |entity| self.document.is_read_owner(entity);
        let is_remade = |entity| self.document.dwg_read_notes.remade.contains(&entity);
        let takes_nothing = is_remade(record)
            || is_remade(owner)
            || self.records_read.is_none()
                && self.document.has_records_read()
                && (is_read(record) || is_read(owner));
        match color {
            Color::Rgb { .. } if !takes_nothing => color.approximate_index().unsigned_abs(),
            _ => 0,
        }
    }

    /// Whether what is kept under this number, beside the bytes, is of the
    /// record that is written there and not of one that had the number before.
    pub(super) fn is_noted_record(&self, record: Handle, owner: Handle) -> bool {
        !self.new_parts.contains(&record) && self.document.is_noted_record(record, owner)
    }

    /// Whether an entity's line type is one that its record names and that is
    /// gone, and none has its name.
    pub(super) fn is_line_type_gone(&self, name: &str, number: Option<Handle>) -> bool {
        number.is_some_and(|number| self.is_broken(number))
            && self.document.line_types.get(name).is_none()
    }

    /// Those of the numbers in a stored record that no longer stand for what
    /// they did. The same numbers in a field are not to be written either.
    pub(super) fn gone_from(&self, stored: &StoredRecord) -> Vec<Handle> {
        stored.references().filter(|number| self.is_broken(*number)).collect()
    }

    /// Whether a number in a stored record names a record of a table that is
    /// still there.
    pub(super) fn is_there(&self, number: Handle) -> bool {
        matches!(self.document.named_as_read().get(&number), Some(Named::Record(Some(_))))
            && !self.is_broken(number)
    }

    /// The values that a part without fields for them is written with, by what
    /// its record and its owner's said and what the owner has now. A reference
    /// among them can be one of [`Self::gone_from`].
    pub(super) fn part_values(&self, row: &RecordsRead, stored: &StoredRecord) -> PartValues {
        let (own, owners) = (&stored.data, &row.owner.data);
        let type_code = own.common.type_code;
        let is_end = type_code == OBJ_SEQEND;

        let was_owners =
            own.color == owners.color && named(own.color_book_handle) == named(owners.color_book_handle);
        let (color, book) = if was_owners && !row.has_color_read {
            (row.color, row.book)
        } else {
            (own.color, named(own.color_book_handle))
        };

        let layer = Handle::new(own.layer_handle);
        let layer = if type_code == OBJ_VERTEX_3D || own.layer_handle == owners.layer_handle {
            None
        } else if self.is_there(layer) {
            Some(layer)
        } else {
            let name = self.document.layer_name_read(layer);
            name.and_then(|name| self.document.layers.get(name)).map(|made_again| made_again.handle)
        };

        let line_type = Handle::new(own.linetype_handle);
        let was_owners = (own.linetype_flags, line_type)
            == (owners.linetype_flags, Handle::new(owners.linetype_handle));
        let line_type = if was_owners && !(is_end && own.linetype_flags == 0) {
            PartLineType::Owners
        } else if own.linetype_flags != 0b11 || self.is_there(line_type) {
            PartLineType::Stated(own.linetype_flags, line_type)
        } else {
            let name = self.document.name_read(NameTable::LineTypes, line_type);
            match name.and_then(|name| self.document.line_types.get(name)) {
                Some(made_again) => PartLineType::Stated(0b11, made_again.handle),
                None if is_end => PartLineType::Stated(0, Handle::NULL),
                None => PartLineType::Owners,
            }
        };

        let has_line_weight = type_code == OBJ_VERTEX_2D
            || is_end && owners.common.type_code == OBJ_POLYLINE_2D;
        PartValues {
            color,
            book,
            transparency: own.transparency,
            linetype_scale: own.linetype_scale,
            invisible: own.invisible,
            layer: layer.filter(|layer| !layer.is_null()),
            line_type,
            line_weight: (!has_line_weight).then(|| LineWeight::from_dwg_index(own.line_weight)),
            material: (own.material_flags, own.material_handle.map(Handle::new)),
            shadow: own.shadow_flags,
            plot_style: (own.plotstyle_flags, own.plotstyle_handle.map(Handle::new)),
            visual_styles: [
                own.full_visual_style_handle,
                own.face_visual_style_handle,
                own.edge_visual_style_handle,
            ]
            .map(|style| style.map(Handle::new)),
        }
    }
}

impl DwgObjectWriter<'_> {
    /// The line type that a record states of the text inside an attribute, or
    /// the one that has its name now; "by layer" where that is gone.
    pub(super) fn embedded_line_type(&self, (flags, number): (u8, u64)) -> (u8, Handle) {
        let line_type = Handle::new(number);
        if flags != 0b11 || self.is_there(line_type) {
            return (flags, line_type);
        }
        let name = self.document.name_read(NameTable::LineTypes, line_type);
        name.and_then(|name| self.document.line_types.get(name))
            .map_or((0, Handle::NULL), |made_again| (0b11, made_again.handle))
    }

    /// The common values of the text inside a multiline attribute, by the
    /// attribute's own record, for a text on the layer `layer`.
    pub(super) fn write_embedded_common(&mut self, stored: &EmbeddedCommon, layer: &str) {
        let left = |number: Option<u64>| {
            named(number).filter(|object| !self.is_broken(*object) && self.is_writable_object(object))
        };
        let book = left(stored.color_book);
        let material = left(Some(stored.material.1));
        let visual_styles = stored.visual_styles.map(left);

        // An empty slot for a plot style stays one.
        let plot_style = Handle::new(stored.plot_style.1);
        let plot_style = (stored.plot_style.0, Some(plot_style).filter(|style| !self.is_broken(*style)));

        // The text says the name of the layer "0" whatever its record names, so
        // the name counts only where the record named that layer, and only
        // while there is one of that name.
        let by_field = self.document.layers.get(layer).map(|layer| layer.handle);
        let on_layer = Handle::new(stored.layer);
        let name = self.document.layer_name_read(on_layer);
        let says_the_field =
            name.is_some_and(|name| normalize_name(name) == normalize_name(layer));
        let stated = if says_the_field && by_field.is_some() {
            by_field
        } else if self.is_there(on_layer) {
            Some(on_layer)
        } else {
            name.and_then(|name| self.document.layers.get(name)).map(|made_again| made_again.handle)
        };
        let on_layer = stated.filter(|layer| !layer.is_null()).or(by_field).unwrap_or(Handle::NULL);

        let line_type = self.embedded_line_type(stored.line_type);

        // Mode 0 with an owner that is null, no reactor, no dictionary and
        // nothing in the data store.
        let writer = &mut self.writer;
        writer.write_2bits(0);
        writer.write_handle(DwgReferenceType::SoftPointer, 0);
        writer.write_bit_long(0);
        writer.write_bit(true);
        writer.write_bit(false);
        match stored.color.long {
            Some(long) => {
                writer.write_en_color_stored(long, stored.color.word & 0x1FFF, &stored.transparency);
            }
            None => writer.write_en_color_with_book(
                &stored.color.color,
                &stored.transparency,
                book.is_some(),
            ),
        }
        let mut name = |handle: Handle| writer.write_handle(DwgReferenceType::HardPointer, handle.value());
        book.into_iter().for_each(&mut name);
        name(on_layer);
        if line_type.0 == 0b11 {
            name(line_type.1);
        }
        material.into_iter().for_each(&mut name);
        if plot_style.0 == 0b11 {
            plot_style.1.into_iter().for_each(&mut name);
        }
        visual_styles.into_iter().flatten().for_each(&mut name);

        writer.write_bit_double(stored.linetype_scale);
        writer.write_2bits(line_type.0);
        let has_material = stored.material.0 != 0b11 || material.is_some();
        writer.write_2bits(if has_material { stored.material.0 } else { 0 });
        writer.write_byte(stored.shadow);
        let has_plot_style = plot_style.0 != 0b11 || plot_style.1.is_some();
        writer.write_2bits(if has_plot_style { plot_style.0 } else { 0 });
        for style in visual_styles {
            writer.write_bit(style.is_some());
        }
        writer.write_bit_short(stored.invisibility);
        writer.write_byte(stored.line_weight);
        self.object_queue.extend(book.into_iter().chain(visual_styles.into_iter().flatten()));
    }

    /// What stands behind the text inside a multiline attribute: a size of 0,
    /// or the data that make the text annotative, with the application they
    /// belong to and a number. Without the application they are nobody's.
    pub(super) fn write_annotative_data(&mut self, stored: Option<&TextRead>) {
        let stored = stored
            .and_then(|stored| match stored {
                TextRead::Whole(values) => values.annotative.as_ref(),
                TextRead::Styles { .. } => None,
            })
            .filter(|stored| self.is_there(Handle::new(stored.application)));
        let Some(stored) = stored else {
            self.writer.write_bit_short(0);
            return;
        };
        self.writer.write_bit_short(stored.data.len() as i16);
        self.writer.write_bytes(&stored.data);
        self.writer.write_handle(DwgReferenceType::HardPointer, stored.application);
        self.writer.write_bit_short(stored.number);
    }
}

/// A number that names something.
fn named(number: Option<u64>) -> Option<Handle> {
    number.map(Handle::new).filter(|number| !number.is_null())
}
