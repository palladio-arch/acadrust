//! Single records as a DWG file of the drawing would hold them, and the
//! changes that a file would not hold, for which a save is refused.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::{prepared_for_save, DwgWriter};
use crate::document::{CadDocument, XDataNote};
use crate::entities::{EntityType, ExtendedEntityData, RawRecord};
use crate::error::{DxfError, Result};
use crate::io::dwg::dwg_stream_readers::object_reader::DwgObjectReader;
use crate::io::dwg::dwg_stream_writers::object_writer::objects::{
    has_no_fixed_code, has_undeclared_class,
};
use crate::io::dwg::dwg_stream_writers::object_writer::{are_same_items, WrittenXData};
use crate::io::dwg::dwg_stream_writers::DwgObjectWriter;
use crate::objects::{ClassObjectData, ObjectType};
use crate::tables::layer::LAYER_DESCRIPTION_APP;
use crate::types::{DxfVersion, Handle};
use crate::xdata::{ExtendedDataRecord, XDataValue};

impl DwgWriter {
    /// The records a DWG file of `document`, at its version, holds for the
    /// entities and objects in `handles`.
    ///
    /// Only the DWG bytes hold the content of a class this crate has no
    /// fields for, and those bytes also name the record's layer, owner and
    /// reactors as they are now. Put back as an unknown entity or object
    /// under the same class numbers and handles, they read as the original.
    ///
    /// A file repairs links that a record given here does not:
    /// - where a block was taken out and made again under its name, a table
    ///   names the old block, and an entity in that block the old one as its
    ///   owner;
    /// - where a book colour was made again, an entity of that colour names none;
    /// - a hatch names a boundary that was erased;
    /// - an entity that a new hatch follows does not name that hatch among its
    ///   reactors;
    /// - a layer or any other entry of a table that was added without a handle
    ///   gets one in a file. Here it has none, and a record that names it does
    ///   not lead to it, on such a layer to the layer `0`: give every entry that
    ///   a record names its handle before the call.
    ///
    /// A record that cannot be written at this version, or whose content is
    /// stored outside it, is not in the result. Nor is one for which
    /// [`write_to_file`](Self::write_to_file) refuses the document: an object
    /// whose extended data was changed and cannot be written, the record under
    /// a handle where [`CadDocument::set_object_xdata_record`] set data that
    /// the file would not hold, and a changed entity that is
    /// [kept as stored bytes](EntityType::is_kept_as_stored_bytes).
    ///
    /// Nor is an object with extended data of an application that has no handle
    /// in the document, where a file gives it one: an application that an
    /// entity uses and nobody registered, or one that was added without a
    /// handle. The record would name a handle that is not in the document. Give
    /// the application its handle in [`CadDocument::app_ids`] first, and the
    /// object's record is in the result with the data. The same holds for a
    /// layer without a handle that data set through
    /// [`CadDocument::set_object_xdata_record`] names.
    ///
    /// Nor is an object whose extended data was set or changed and whose class
    /// [`CadDocument::classes`] does not declare, though a file declares it.
    /// Where the document cannot tell a change of its extended data, that is
    /// every such object that has any. Declare the class first, and the
    /// object's record is in the result with the data. Any other object of an
    /// undeclared class is in the result where the document was read in the
    /// format it is in now, and its record may state no class or the wrong one.
    ///
    /// # Errors
    /// Returns an error if the document's version cannot be written as DWG.
    pub fn encode_records(
        document: &CadDocument,
        handles: impl IntoIterator<Item = Handle>,
    ) -> Result<HashMap<Handle, RawRecord>> {
        let mut writer = DwgObjectWriter::new(document)?;
        writer.find_gone_names();
        let handles: Vec<Handle> = handles.into_iter().collect();
        let left_out = left_out_records(document, &handles)?;
        let mut records = HashMap::new();
        for handle in handles {
            if left_out.contains(&handle) {
                continue;
            }
            let encoded = if let Some(entity) = document.get_entity(handle) {
                holds_entity(entity, document.version).then(|| {
                    writer.encode_record(handle, |writer| match entity {
                        EntityType::Block(_) | EntityType::BlockEnd(_) => writer.write_marker(handle),
                        _ => writer.write_entity(entity),
                    })
                })
            } else if let Some(object) = document.objects.get(&handle) {
                holds_object(object, document.version)
                    .then(|| writer.encode_record(handle, |writer| writer.write_object(object)))
            } else {
                None
            };
            if let Some((data, handle_bits)) = encoded.flatten() {
                let version = document.version;
                records.insert(handle, RawRecord { data, handle_bits, version });
            }
        }
        Ok(records)
    }
}

/// The handles among `handles` that [`DwgWriter::encode_records`] gives no
/// record for, because a file is refused for them or because the record would
/// name an application, a layer or a class that the document does not have.
fn left_out_records(document: &CadDocument, handles: &[Handle]) -> Result<HashSet<Handle>> {
    let asked: BTreeSet<Handle> = handles.iter().copied().collect();
    let (mut changed, depends_on_marks) = stored_entity_changes(document);
    if depends_on_marks {
        let prepared = prepared_for_save(document).unwrap_or(Cow::Borrowed(document));
        changed = stored_entity_changes_with(document, &prepared);
    }
    let mut left_out: HashSet<Handle> = changed.into_iter().map(|(handle, _)| handle).collect();
    if document.version == DxfVersion::AC1009 {
        left_out.extend(r12_xdata_refusals(document).into_keys());
        return Ok(left_out);
    }
    left_out.extend(asked.iter().filter(|handle| {
        let object = document.objects.get(handle);
        object.is_some_and(|object| super::lost_associative_data(document, object).is_some())
    }));
    left_out.extend(lost_reactors(document).into_iter().map(|(handle, _)| handle));
    left_out.extend(misnumbered_records(document).into_iter().map(|(handle, _)| handle));
    let without_handle = |handle: &Handle| {
        let mut names = xdata_applications(document, *handle);
        names.any(|name| document.app_ids.get(name).is_none_or(|app| app.handle.is_null()))
    };

    let noted: HashSet<Handle> = document.noted_xdata().map(|(handle, ..)| handle).collect();
    let unnamed_layers: HashSet<Handle> = document
        .noted_xdata()
        .filter(|(_, _, record)| lost_layer(document, record).is_some())
        .map(|(handle, ..)| handle)
        .collect();
    let needs_undeclared_class = |object: &ObjectType| {
        has_undeclared_class(document, object)
            && (has_no_fixed_code(object) || object.toolset_record().is_some())
    };
    // For the kinds of object whose data is held against the read, and for
    // every other where the data was set through the function. No other change
    // can be told, so an object that waits for its class counts as changed
    // where it has data.
    let is_changed = |handle: &Handle, object: &ObjectType| {
        let is_held = matches!(
            object,
            ObjectType::DynamicBlock(_)
                | ObjectType::Associative(_)
                | ObjectType::ClassObject(_)
                | ObjectType::RegisteredClass(_)
        );
        noted.contains(handle)
            || if is_held {
                document.object_xdata_changed(*handle)
            } else {
                needs_undeclared_class(object) && has_xdata(document, *handle)
            }
    };
    let touched: BTreeSet<Handle> = asked
        .into_iter()
        // An object that cannot be written has no record to ask about.
        .filter(|handle| {
            let object = document.objects.get(handle);
            object.is_none_or(|object| holds_object(object, document.version))
        })
        .filter(|handle| {
            noted.contains(handle)
                || without_handle(handle)
                || document.objects.get(handle).is_some_and(|object| {
                    is_changed(handle, object)
                        || (stored_record(object, document.version).is_some()
                            && document.object_xdata_changed(*handle))
                })
        })
        .collect();
    if touched.is_empty() {
        return Ok(left_out);
    }
    // A document that cannot be prepared is refused for another reason, which
    // is no reason to leave these records out.
    let prepared = prepared_for_save(document).unwrap_or(Cow::Borrowed(document));
    left_out.extend(xdata_refusals(document, &prepared, Some(&touched))?.into_keys());
    for handle in touched {
        // Data nobody touched goes with the stored record. Data of an
        // application that a file does not register either is in neither.
        let untouched =
            document.was_read_with_xdata(handle) && !document.object_xdata_changed(handle);
        let unnamed = xdata_applications(document, handle).any(|name| match document.app_ids.get(name) {
            Some(app) => app.handle.is_null(),
            None => prepared.app_ids.contains(name),
        });
        // A record states the number of its class, which a file alone gives a
        // class that the document does not declare.
        let without_class = document.objects.get(&handle).is_some_and(|object| {
            is_changed(&handle, object)
                && needs_undeclared_class(object)
                && !has_undeclared_class(&prepared, object)
        });
        if (unnamed && !untouched)
            || unnamed_layers.contains(&handle)
            || without_class
        {
            left_out.insert(handle);
        }
    }
    Ok(left_out)
}

/// Whether an object has extended data, in a keeping of the document or its
/// own.
fn has_xdata(document: &CadDocument, handle: Handle) -> bool {
    xdata_applications(document, handle).next().is_some()
        || document.object_xdata(handle).is_some_and(|xdata| !xdata.raw_dwg_eed.is_empty())
        || document.eed_by_handle.get(&handle).is_some_and(|blocks| !blocks.is_empty())
}

/// The applications of the extended data an object has, in the document's
/// keeping or its own.
fn xdata_applications(document: &CadDocument, handle: Handle) -> impl Iterator<Item = &str> {
    let object = document.objects.get(&handle);
    let own = match object {
        Some(ObjectType::Field(field)) => Some(&field.xdata),
        _ => None,
    };
    object
        .and_then(|_| document.object_xdata(handle))
        .into_iter()
        .chain(own)
        .flat_map(|xdata| xdata.records())
        .map(|record| record.application_name.as_str())
}

/// The changed entities that the library keeps as stored bytes, and whether
/// there may be more: those on a layer that was renamed to a name like that of
/// a layer's settings in one viewport. Such a one is changed unless the file
/// marks the layer as one of an annotative decomposition, which only the
/// finished copy shows ([`stored_entity_changes_with`]).
fn stored_entity_changes(document: &CadDocument) -> (Vec<(Handle, String)>, bool) {
    let depends_on_marks = Cell::new(false);
    let changed = document.changed_stored_entities(|_| {
        depends_on_marks.set(true);
        true
    });
    (changed, depends_on_marks.get())
}

/// All changed entities that the library keeps as stored bytes, for a file
/// written from `prepared`. That copy is asked for the marks of its layers and
/// for nothing else.
fn stored_entity_changes_with(
    document: &CadDocument,
    prepared: &CadDocument,
) -> Vec<(Handle, String)> {
    let decomposed = prepared.decomposition_layers();
    document.changed_stored_entities(|layer| decomposed.contains(&layer))
}

/// Refuse a changed entity that the library keeps as stored bytes. Where the
/// result is true, [`validate_stored_entities_with`] has to be asked as well.
pub(super) fn validate_stored_entities(document: &CadDocument) -> Result<bool> {
    let (changed, depends_on_marks) = stored_entity_changes(document);
    refuse_stored_entity(changed)?;
    Ok(depends_on_marks)
}

/// [`validate_stored_entities`] once `prepared`, the copy the file is written
/// from, is finished.
pub(super) fn validate_stored_entities_with(
    document: &CadDocument,
    prepared: &CadDocument,
) -> Result<()> {
    refuse_stored_entity(stored_entity_changes_with(document, prepared))
}

fn refuse_stored_entity(changed: Vec<(Handle, String)>) -> Result<()> {
    match changed.into_iter().next() {
        Some((handle, changes)) => Err(DxfError::NotImplemented(format!(
            "Cannot write entity {handle}: the library keeps it as the bytes it was read from and can write no change of it, but {changes}"
        ))),
        None => Ok(()),
    }
}

/// Refuse changed extended data of objects and tables' records that a file
/// written from `prepared`, the finished copy of `document`, would not hold.
pub(super) fn validate_object_xdata(document: &CadDocument, prepared: &CadDocument) -> Result<()> {
    first_refusal(xdata_refusals(document, prepared, None)?)
}

/// [`validate_object_xdata`] for AC1009.
pub(super) fn validate_r12_xdata(document: &CadDocument) -> Result<()> {
    first_refusal(r12_xdata_refusals(document))
}

fn first_refusal(refusals: BTreeMap<Handle, String>) -> Result<()> {
    match refusals.into_values().next() {
        Some(refusal) => Err(DxfError::NotImplemented(refusal)),
        None => Ok(()),
    }
}

/// Refuse a save that would lose a reactor which a caller added, or write a
/// record that states another handle than its object has, where the library
/// keeps the object only as bytes.
pub(super) fn validate_kept_bytes(document: &CadDocument) -> Result<()> {
    if let Some((handle, stated)) = misnumbered_records(document).first() {
        return Err(DxfError::NotImplemented(format!(
            "Cannot write object {handle}: a repair gave it this handle, and the bytes it was read from, which are all that the library keeps of it, state the handle {stated}"
        )));
    }
    match lost_reactors(document).first() {
        Some((handle, reactor)) => Err(DxfError::NotImplemented(format!(
            "Cannot write object {handle}: the reactor {reactor} was added to it and cannot be written, because the library keeps the object only as the bytes it was read from"
        ))),
        None => Ok(()),
    }
}

/// The objects that a repair gave another handle than their stored bytes state,
/// each with the handle in the bytes, where these are the one whole form.
fn misnumbered_records(document: &CadDocument) -> BTreeSet<(Handle, Handle)> {
    document
        .renumbered_objects()
        .filter_map(|(handle, object)| {
            let (stated, _) = stored_head(stored_record(object, document.version)?, document.version)?;
            (stated != handle).then_some((handle, stated))
        })
        .collect()
}

/// The reactors that a caller added to an object of which the stored bytes are
/// the one whole form, and that these bytes do not name, each behind its object.
fn lost_reactors(document: &CadDocument) -> BTreeSet<(Handle, Handle)> {
    document
        .asked_reactors()
        .filter(|(handle, reactor)| {
            // One of a class with a name alone is made anew.
            let object = document.objects.get(handle).filter(|object| !matches!(object, ObjectType::RegisteredClass(_)));
            object
                .and_then(|object| stored_record(object, document.version))
                .is_some_and(|stored| {
                    let head = stored_head(stored, document.version);
                    head.is_none_or(|(_, reactors)| !reactors.contains(&reactor.value()))
                })
        })
        .collect()
}

/// Every record set through [`CadDocument::set_object_xdata_record`] that the
/// document still keeps, unless what it was set on was taken out: an AC1009
/// file is written without any.
fn r12_xdata_refusals(document: &CadDocument) -> BTreeMap<Handle, String> {
    let reason = "a drawing in the AC1009 format holds no extended data of objects or of tables' records";
    document
        .noted_xdata()
        .filter(|(handle, note, _)| !document.lost_xdata_owner(*handle, note))
        .map(|(handle, _, record)| (handle, record_refusal(handle, record, reason)))
        .collect()
}

/// The handles among `asked`, or among all, whose extended data was changed
/// and would not be in a file written from `prepared`, each with the error.
fn xdata_refusals(
    document: &CadDocument,
    prepared: &CadDocument,
    asked: Option<&BTreeSet<Handle>>,
) -> Result<BTreeMap<Handle, String>> {
    let is_asked = |handle: &Handle| asked.is_none_or(|asked| asked.contains(handle));
    let stored: Vec<Handle> = prepared
        .objects
        .iter()
        .filter(|(handle, object)| {
            is_asked(handle)
                && stored_record(object, prepared.version).is_some_and(|record| {
                    document.object_xdata_changed(**handle)
                        && !holds_xdata(record, document, prepared, **handle)
                })
        })
        .map(|(handle, _)| *handle)
        .collect();
    let noted: Vec<_> = document.noted_xdata().filter(|(handle, ..)| is_asked(handle)).collect();
    let mut refusals = BTreeMap::new();
    if stored.is_empty() && noted.is_empty() {
        return Ok(refusals);
    }

    let handles = stored.iter().copied().chain(noted.iter().map(|(handle, ..)| *handle)).collect();
    let written = DwgObjectWriter::new(prepared)?.written_xdata(&handles);
    for handle in stored {
        if written.contains_key(&handle) {
            let refusal = match unnamed_application(document, prepared, handle) {
                Some(record) => record_refusal(
                    handle,
                    record,
                    "the application is registered without a handle (`CadDocument::app_ids`), and the bytes that the library keeps the object as name none in its place",
                ),
                None => format!(
                    "Cannot write object {handle}: its extended data was changed and cannot be written, because the library keeps the object only as the bytes it was read from"
                ),
            };
            refusals.insert(handle, refusal);
        }
    }
    let encoding = XDataEncoding::of(prepared);
    let written_marked = [
        encoding.written_with_mark(&noted, MARKS[0])?,
        encoding.written_with_mark(&noted, MARKS[1])?,
    ];
    for (handle, note, record) in noted {
        let as_stored = |object| stored_record(object, prepared.version).is_some();
        if refusals.contains_key(&handle)
            // Not refused above, so its stored bytes hold the record.
            || (written.contains_key(&handle) && prepared.objects.get(&handle).is_some_and(as_stored))
        {
            continue;
        }
        let reason = match written.get(&handle) {
            Some(_) if encoding.texts_too_long(&record.values) => {
                let blocks = written_marked
                    .each_ref()
                    .map(|written| written.get(&handle).map_or(&[][..], Vec::as_slice));
                unwritten_record(prepared, handle, &encoding.marked(record, MARKS[0]), blocks)
            }
            Some(blocks) => unwritten_record(prepared, handle, record, [blocks, blocks]),
            None if document.lost_xdata_owner(handle, note) => None,
            None if document.get_entity(handle).is_some() => Some(
                "the library writes no extended data kept under that handle, and an entity's extended data is its own (`EntityCommon::extended_data`)".into(),
            ),
            None => Some("the library writes no extended data kept under that handle".into()),
        };
        if let Some(reason) = reason {
            refusals.insert(handle, record_refusal(handle, record, &reason));
        }
    }
    Ok(refusals)
}

fn record_refusal(handle: Handle, record: &ExtendedDataRecord, reason: &str) -> String {
    format!(
        "Cannot write the extended data of application {} set under handle {handle}: {reason}",
        record.application_name
    )
}

/// The layer that a value of `record` names and that `document` has no handle
/// for: the value would be written as no layer. An empty name is none and
/// reads back as it is.
fn lost_layer<'a>(document: &CadDocument, record: &'a ExtendedDataRecord) -> Option<&'a str> {
    record.values.iter().find_map(|value| match value {
        XDataValue::LayerName(name) if !name.is_empty() => {
            let is_lost = document.layers.get(name).is_none_or(|layer| layer.handle.is_null());
            is_lost.then_some(name.as_str())
        }
        _ => None,
    })
}

/// Why `record` is not written on the object or table's record at `handle`;
/// `None` if it is. `blocks` are what the writer writes there, the same twice.
/// Where the record has a text that is too long, it stands here with
/// `MARKS[0]` in its place, and `blocks` are written with each of the marks.
fn unwritten_record(
    prepared: &CadDocument,
    handle: Handle,
    record: &ExtendedDataRecord,
    blocks: [&[(u64, Vec<u8>)]; 2],
) -> Option<Cow<'static, str>> {
    let Some(app) = prepared.app_ids.get(&record.application_name) else {
        return Some("the application has to be registered in the drawing (`CadDocument::app_ids`)".into());
    };
    if app.handle.is_null() {
        return Some(
            "the application is registered without a handle and has to be given one (`CadDocument::app_ids`)".into(),
        );
    }
    if let Some(ObjectType::Field(field)) = prepared.objects.get(&handle) {
        if field.xdata.get_record(&record.application_name).is_some() {
            return Some(
                "this object's extended data is changed on the object (`Field::xdata`), which holds data of that application".into(),
            );
        }
    }
    if record.values.iter().all(|value| matches!(value, XDataValue::BinaryData(data) if data.is_empty())) {
        return Some("a DWG cannot hold a record with no value in it".into());
    }
    if let Some(layer) = lost_layer(prepared, record) {
        return Some(
            format!("a value of it names the layer \"{layer}\", which the drawing does not have under a handle").into(),
        );
    }
    let app = app.handle.value();
    let [written, with_other_mark] = blocks.map(|blocks| -> Vec<&[u8]> {
        let of_app = blocks.iter().filter(|(owner, bytes)| *owner == app && !bytes.is_empty());
        of_app.map(|(_, bytes)| bytes.as_slice()).collect()
    });
    if written != with_other_mark {
        return Some("a text in extended data is longer than the 255 bytes a DWG before AC1021 can hold".into());
    }
    if !written.is_empty()
        && (written.iter().all(|bytes| stands_before(prepared, handle, app, &record.values, bytes))
            || written.iter().any(|bytes| is_undecoded(prepared, handle, app, bytes)))
    {
        return Some(
            "bytes of that application which the library cannot decode stand before the record and are written instead of it; remove the application's data there first".into(),
        );
    }
    let encoding = XDataEncoding::of(prepared);
    let lost = written
        .iter()
        .map(|bytes| encoding.lost(&record.values, bytes).map(|lost| (lost, bytes.len())))
        .min_by_key(|lost| lost.map_or(usize::MAX, |(lost, _)| lost));
    match lost {
        Some(Some((0, _))) => None,
        Some(Some((lost, held)))
            if lost + held <= i16::MAX as usize
                && !encoding.is_cut_at_description(handle, &record.application_name) =>
        {
            Some(
                "the library writes its own value for that application there, and a part of the record has no place beside it".into(),
            )
        }
        _ => Some(
            "the library writes no such record there: together with its own value the data of that application would be longer than a DWG can hold (32,767 bytes in all, and 255 for a text before AC1021)".into(),
        ),
    }
}

/// What stands in turn for a text that is too long; see
/// [`XDataEncoding::written_with_mark`].
const MARKS: [&str; 2] = ["\u{1}", "\u{2}"];

/// How a file written from a document stores extended data.
struct XDataEncoding<'a> {
    document: &'a CadDocument,
    wide: bool,
    code_page: u16,
}

impl<'a> XDataEncoding<'a> {
    fn of(document: &'a CadDocument) -> Self {
        Self {
            document,
            wide: document.version >= DxfVersion::AC1021,
            code_page: crate::io::dxf::code_page::dwg_code_page_index(&document.header.code_page),
        }
    }

    fn encode(&self, values: &[XDataValue]) -> Vec<u8> {
        crate::io::dwg::eed_codec::encode_values_with_encoding(
            self.wide,
            values,
            crate::io::dxf::code_page::encoding_from_dwg_code_page(self.code_page),
            self.code_page,
            |name| self.document.layers.get(name).map_or(0, |layer| layer.handle.value()),
        )
    }

    /// Whether `value` is a text that is longer as written than its length
    /// can say. Before AC1021 one byte holds the length, and behind it stand
    /// two for the code page.
    fn is_too_long(&self, value: &XDataValue) -> bool {
        !self.wide
            && matches!(value, XDataValue::String(_))
            && self.encode(std::slice::from_ref(value)).len() > 4 + usize::from(u8::MAX)
    }

    fn texts_too_long(&self, values: &[XDataValue]) -> bool {
        values.iter().any(|value| self.is_too_long(value))
    }

    /// `record` with `mark` in the place of each text that is too long.
    fn marked(&self, record: &ExtendedDataRecord, mark: &str) -> ExtendedDataRecord {
        let marked = |value: &XDataValue| {
            if self.is_too_long(value) {
                XDataValue::String(mark.to_owned())
            } else {
                value.clone()
            }
        };
        ExtendedDataRecord {
            application_name: record.application_name.clone(),
            values: record.values.iter().map(marked).collect(),
        }
    }

    /// What the writer writes for those of `records` that have a text which is
    /// too long, with `mark` in the place of each such text.
    ///
    /// Such a text is written malformed or ends the data, so what is written
    /// does not show whether it was to be written at all: a value the writer
    /// makes itself can have taken its place. Written once with each of two
    /// marks, the data differs where one of these texts was to be written, and
    /// nowhere else, whatever other texts there are.
    fn written_with_mark(
        &self,
        records: &[(Handle, &XDataNote, &ExtendedDataRecord)],
        mark: &str,
    ) -> Result<WrittenXData> {
        let mut marked: Option<(CadDocument, BTreeSet<Handle>)> = None;
        for &(handle, _, record) in records {
            if !self.texts_too_long(&record.values) {
                continue;
            }
            let (document, handles) =
                marked.get_or_insert_with(|| (self.document.clone(), BTreeSet::new()));
            document.object_xdata.entry(handle).or_default().upsert_record(self.marked(record, mark));
            handles.insert(handle);
        }
        match &marked {
            Some((document, handles)) => Ok(DwgObjectWriter::new(document)?.written_xdata(handles)),
            None => Ok(WrittenXData::new()),
        }
    }

    /// Whether the layer at `handle` has a description that ends the data of
    /// its application, because it is longer than a text there can be.
    fn is_cut_at_description(&self, handle: Handle, application: &str) -> bool {
        application.eq_ignore_ascii_case(LAYER_DESCRIPTION_APP)
            && self.document.layers.iter().any(|layer| {
                layer.handle == handle
                    && self.is_too_long(&XDataValue::String(layer.description.clone()))
            })
    }

    /// How many bytes of `values` the application's data `written` does not
    /// hold, because they do not fit behind a value of the writer's own or have
    /// no place beside it. `None` where `written` is malformed.
    ///
    /// A value it makes from the object itself, as a layer's transparency,
    /// takes the place of one of the same kind. So where the data is whole
    /// there are as many values of each kind as the record has, and more where
    /// the writer's was added.
    fn lost(&self, values: &[XDataValue], written: &[u8]) -> Option<usize> {
        let alone = self.encode(values);
        if alone == written {
            return Some(0);
        }
        let decode =
            |bytes: &[u8]| crate::io::dwg::eed_codec::decode_values(bytes, self.wide, |_| None);
        // The sizes of the record's values of each kind, and how many of the
        // kind are written.
        let mut kinds: HashMap<_, (Vec<usize>, usize)> = HashMap::new();
        for value in &decode(&alone)? {
            let size = self.encode(std::slice::from_ref(value)).len();
            kinds.entry(std::mem::discriminant(value)).or_default().0.push(size);
        }
        for value in &decode(written)? {
            if let Some((_, written)) = kinds.get_mut(&std::mem::discriminant(value)) {
                *written += 1;
            }
        }
        let lost = kinds.into_values().map(|(mut sizes, written)| {
            sizes.sort_unstable();
            sizes.iter().rev().take(sizes.len().saturating_sub(written)).sum::<usize>()
        });
        Some(lost.sum())
    }
}

/// Whether what the writer wrote for `app` are the bytes that were read, and
/// not `values`. It takes them where it cannot decode them. Numbers that are
/// equal and not the same, as minus zero, it writes anew; should it not, that
/// is told here too. A layer's transparency data is an exception: there it
/// writes the values, unless the layer has no number to write among them.
fn stands_before(
    document: &CadDocument,
    handle: Handle,
    app: u64,
    values: &[XDataValue],
    written: &[u8],
) -> bool {
    let wide = document.version >= DxfVersion::AC1021;
    document.eed_by_handle.get(&handle).into_iter().flatten().any(|(owner, bytes)| {
        *owner == app
            && bytes == written
            && crate::io::dwg::eed_codec::decode_values(bytes, wide, layer_name(document))
                .is_none_or(|read| read == values && !are_same_items(&read, values))
    })
}

/// Whether these bytes were read for `app` and cannot be decoded.
fn is_undecoded(document: &CadDocument, handle: Handle, app: u64, written: &[u8]) -> bool {
    let source = document.dwg_source_version.unwrap_or(document.version);
    let mut read = document.eed_by_handle.get(&handle).into_iter().flatten();
    read.any(|(owner, bytes)| {
        *owner == app
            && bytes == written
            && crate::io::dwg::eed_codec::decode_values(
                bytes,
                source >= DxfVersion::AC1021,
                layer_name(document),
            )
            .is_none()
    })
}

fn layer_name(document: &CadDocument) -> impl Fn(u64) -> Option<String> + '_ {
    move |handle| {
        document
            .layers
            .iter()
            .find(|layer| layer.handle.value() == handle)
            .map(|layer| layer.name.clone())
    }
}

/// The bytes, with the size of their handle stream in bits, as which a file of
/// `version` holds this object whatever extended data the document has for it:
/// they are the one form that holds all of the object.
fn stored_record(object: &ObjectType, version: DxfVersion) -> Option<(&[u8], i64)> {
    let (stored, handle_bits, source) = match object {
        ObjectType::XRecord(record) if !record.entries_complete => {
            (&record.raw_dwg_data, record.raw_dwg_handle_bits, record.raw_dwg_version)
        }
        ObjectType::ClassObject(object) => match &object.data {
            ClassObjectData::CsacDocumentOptions(data) => {
                (&data.raw_dwg_data, data.raw_dwg_handle_bits, data.raw_dwg_version)
            }
            _ => return None,
        },
        ObjectType::RegisteredClass(object) if object.properties.is_empty() => {
            (&object.raw_dwg_data, object.raw_dwg_handle_bits, object.raw_dwg_version)
        }
        ObjectType::Unknown { raw_dwg_data, raw_dwg_handle_bits, raw_dwg_version, .. } => {
            (raw_dwg_data, *raw_dwg_handle_bits, *raw_dwg_version)
        }
        _ => return None,
    };
    let stored = stored.as_deref()?;
    is_of(source, version).then_some((stored, handle_bits))
}

/// The blocks of extended data in a stored record.
fn stored_blocks((stored, handle_bits): (&[u8], i64), version: DxfVersion) -> Vec<(u64, Vec<u8>)> {
    DwgObjectReader::new(Vec::new(), version, Default::default())
        .and_then(|objects| {
            let (type_code, mut reader) = objects.read_raw_record(stored, handle_bits)?;
            let common = objects.read_common_data(&mut reader, type_code);
            reader.check_error()?;
            Ok(common.eed_raw)
        })
        .unwrap_or_default()
}

/// The handle and the reactors in the stored record of an object.
fn stored_head((stored, handle_bits): (&[u8], i64), version: DxfVersion) -> Option<(Handle, Vec<u64>)> {
    let objects = DwgObjectReader::new(Vec::new(), version, Default::default()).ok()?;
    let (type_code, mut reader) = objects.read_raw_record(stored, handle_bits).ok()?;
    let head = objects.read_common_non_entity_data(&mut reader, type_code);
    (!reader.has_error()).then(|| (Handle::new(head.common.handle), head.reactors))
}

/// The record of an application without a handle, on an object whose stored
/// bytes have data under no application.
fn unnamed_application<'a>(
    document: &'a CadDocument,
    prepared: &CadDocument,
    handle: Handle,
) -> Option<&'a ExtendedDataRecord> {
    let stored = stored_record(prepared.objects.get(&handle)?, prepared.version)?;
    let names_none = stored_blocks(stored, prepared.version).iter().any(|(owner, _)| *owner == 0);
    let mut records = document.object_xdata(handle)?.records().iter();
    records.find(|record| {
        let app = document.app_ids.get(&record.application_name);
        names_none && app.is_some_and(|app| app.handle.is_null())
    })
}

/// Whether the stored record of an object that the document was not read with
/// holds the extended data the document has for it: the same applications with
/// the same data in the same order, and none more. A caller can bring such an
/// object along with its data, and then nothing is lost. Data under no
/// application is never that data.
fn holds_xdata(
    stored: (&[u8], i64),
    document: &CadDocument,
    prepared: &CadDocument,
    handle: Handle,
) -> bool {
    if document.was_read_with_xdata(handle) {
        return false;
    }
    let blocks = stored_blocks(stored, prepared.version);
    let wide = prepared.version >= DxfVersion::AC1021;
    // The document can keep an application's data as values, as bytes beside
    // them, and as bytes by the object's handle. Each stored block is the next
    // of one of them or of more.
    let xdata = document.object_xdata(handle);
    let mut values = xdata.map_or(&[][..], |xdata| xdata.records()).iter().peekable();
    let mut beside = xdata.map_or(&[][..], |xdata| xdata.raw_dwg_eed.as_slice()).iter().peekable();
    let mut bytes = document.eed_by_handle.get(&handle).into_iter().flatten().peekable();
    let is_held = blocks.iter().all(|block| {
        let (owner, stored) = block;
        let in_values = values.next_if(|record| {
            let app = prepared.app_ids.get(&record.application_name);
            app.is_some_and(|app| app.handle.value() == *owner)
                && crate::io::dwg::eed_codec::decode_values(stored, wide, layer_name(prepared))
                    .is_some_and(|stored| are_same_items(&stored, &record.values))
        });
        let in_beside = beside.next_if(|kept| *kept == block);
        let in_bytes = bytes.next_if(|kept| *kept == block);
        *owner != 0 && (in_values.is_some() || in_beside.is_some() || in_bytes.is_some())
    });
    is_held && values.next().is_none() && beside.next().is_none() && bytes.next().is_none()
}

fn is_of(source: Option<DxfVersion>, version: DxfVersion) -> bool {
    source.is_none_or(|source| source == version)
}

fn holds_entity(entity: &EntityType, version: DxfVersion) -> bool {
    match entity {
        EntityType::Extended(entity) => match &entity.data {
            data if data.toolset_record().is_some() => data.toolset_record().is_some_and(|(_, data)| {
                is_of(data.dwg_source_version, version)
                    && DwgObjectWriter::validate_aec_record(data, version).is_ok()
            }),
            ExtendedEntityData::Format(data) => {
                data.raw_dwg_data.is_some() && is_of(data.raw_dwg_version, version)
            }
            _ => true,
        },
        EntityType::Solid3D(_)
        | EntityType::Region(_)
        | EntityType::Body(_)
        | EntityType::Surface(_) => false,
        _ => true,
    }
}

fn holds_object(object: &ObjectType, version: DxfVersion) -> bool {
    match object.toolset_record() {
        Some((_, object)) => {
            is_of(object.raw_dwg_version, version)
                && DwgObjectWriter::validate_aec_object(object, version).is_ok()
        }
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tables::AppId;
    use crate::types::Transparency;

    /// A layer's transparency data is written from the values also where bytes
    /// that cannot be decoded stand under the application, as long as there is
    /// a number to write. Only without one do the bytes stand before them.
    #[test]
    fn undecodable_bytes_refuse_a_layers_record_only_where_they_are_written() {
        const APP: &str = "AcCmTransparency";
        let number = |transparency: Transparency| XDataValue::Integer32(transparency.to_alpha_value());
        let other = XDataValue::Integer16(5);
        for (transparency, values, written) in [
            (Transparency::T_50, vec![number(Transparency::T_50), other.clone()], true),
            (Transparency::T_50, vec![other.clone()], true),
            (Transparency::OPAQUE, vec![number(Transparency::OPAQUE), other.clone()], true),
            (Transparency::OPAQUE, vec![other.clone()], false),
        ] {
            let mut document = CadDocument::with_version(DxfVersion::AC1032);
            let app = document.allocate_handle();
            document.app_ids.remove(APP);
            document.app_ids.add(AppId { handle: app, ..AppId::new(APP) }).unwrap();
            let layer = document.layers.get_mut("0").unwrap();
            layer.transparency = transparency;
            let handle = layer.handle;
            document.set_object_xdata_record(
                handle,
                ExtendedDataRecord { application_name: APP.into(), values: values.clone() },
            );
            document.eed_by_handle.insert(handle, vec![(app.value(), vec![0x63, 0x79, 0x4C])]);
            let saved = DwgWriter::write_to_vec(&document);
            if written {
                let read = crate::DwgReader::from_stream(std::io::Cursor::new(saved.unwrap())).read();
                let read = read.unwrap();
                let data = read.object_xdata(handle).unwrap().get_record(APP).unwrap();
                assert_eq!(data.values, [number(transparency), other.clone()]);
            } else {
                let error = saved.unwrap_err().to_string();
                assert!(error.contains("cannot decode stand before the record"), "{error}");
            }
        }
    }
}
