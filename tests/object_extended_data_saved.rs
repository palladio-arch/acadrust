//! A DWG save must not silently substitute an object's old extended data.

use std::io::Cursor;

use acadrust::classes::DxfClass;
use acadrust::entities::{EntityType, Line, RawRecord};
use acadrust::io::dwg::dwg_reference_type::DwgReferenceType;
use acadrust::io::dwg::dwg_stream_readers::{
    handle_reader::read_handles, merged_reader::DwgMergedReader, object_reader::DwgObjectReader,
};
use acadrust::io::dwg::dwg_stream_writers::DwgMergedWriter;
use acadrust::io::dwg::{eed_codec::decode_values, DwgVersion};
use acadrust::objects::{
    ClassObject, ClassObjectData, CsacDocumentOptions, Dictionary, ObjectType, ProxyPayload,
    ProxyObjectReference, ProxyReferenceKind, RegisteredClassObject, XRecord,
};
use acadrust::tables::AppId;
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfVersion, Handle};

const ORIGINAL: &str = "TEST_ORIGINAL_EED";
const OTHER: &str = "TEST_OTHER_EED";
const NEW: &str = "TEST_NEW_EED";
const EXISTING: &str = "ACAD";
const OLD: [XDataValue; 2] = [XDataValue::Integer16(-307), XDataValue::Integer32(97_531)];
const ADDED: [XDataValue; 1] = [XDataValue::Integer16(972)];
const GUARD: [XDataValue; 1] = [XDataValue::Integer32(-57_290)];
const BAD_EED: &[u8] = &[0x63, 0x79, 0x4C];
const OLD_EED: &[u8] = &[70, 0xCD, 0xFE, 71, 0xFB, 0x7C, 0x01, 0x00];

fn read(bytes: &[u8]) -> CadDocument {
    DwgReader::from_stream(Cursor::new(bytes)).read().expect("read DWG")
}

fn save(doc: &CadDocument) -> Vec<u8> {
    DwgWriter::write_to_vec(doc).expect("write DWG")
}

fn file_objects(bytes: &[u8]) -> DwgObjectReader {
    let mut reader = DwgReader::from_stream(Cursor::new(bytes));
    let header = reader.read_file_header().expect("DWG file header");
    let mut handles = read_handles(
        &reader.get_section_buffer("AcDb:Handles", &header).expect("handle section"),
    ).expect("handle index");
    #[expect(clippy::iter_over_hash_type, reason = "each offset is rebased independently")]
    for offset in handles.values_mut() {
        *offset -= header.objects_base_offset;
    }
    DwgObjectReader::new(
        reader.get_section_buffer("AcDb:AcDbObjects", &header).expect("objects section"),
        DxfVersion::from_version_string(&header.version_string),
        handles,
    ).expect("object records")
}

fn file_record(objects: &DwgObjectReader, handle: Handle) -> RawRecord {
    let offset = objects.offset_for(handle.value()).expect("handle in DWG index");
    let (_, bits) = objects.read_record_at(offset.try_into().expect("object offset"))
        .expect("record at indexed offset");
    RawRecord {
        data: bits.raw_merged_data(),
        handle_bits: bits.get_handle_bits(),
        version: objects.dxf_version(),
    }
}

fn record_reader(raw: &RawRecord) -> (DwgObjectReader, i16, DwgMergedReader) {
    let objects = DwgObjectReader::new(Vec::new(), raw.version, Default::default()).unwrap();
    let (code, bits) = objects.read_raw_record(&raw.data, raw.handle_bits).expect("record framing");
    (objects, code, bits)
}

fn blocks(raw: &RawRecord, handle: Handle) -> Vec<(u64, Vec<u8>)> {
    let (objects, code, mut bits) = record_reader(raw);
    let common = objects.read_common_data(&mut bits, code);
    bits.check_error().expect("record identity and EED framing");
    assert_eq!(common.handle, handle.value(), "indexed record identity");
    common.eed_raw
}

fn app(doc: &CadDocument, name: &str) -> Handle {
    doc.app_ids.get(name).expect("registered application").handle
}

fn register_at(doc: &mut CadDocument, name: &str, handle: Handle) {
    assert!(doc.app_ids.get(name).is_none());
    let mut id = AppId::new(name);
    id.handle = handle;
    doc.app_ids.add(id).expect("register application");
}

fn register(doc: &mut CadDocument, name: &str) -> Handle {
    let handle = doc.allocate_handle();
    register_at(doc, name, handle);
    handle
}

fn decoded<'a>(doc: &'a CadDocument, handle: Handle, name: &str) -> Option<&'a [XDataValue]> {
    doc.object_xdata(handle)?.get_record(name).map(|r| r.values.as_slice())
}

fn check_values(
    raw: &RawRecord, doc: &CadDocument, handle: Handle, name: &str,
    expected: Option<&[XDataValue]>, route: Route,
) {
    let id = app(doc, name).value();
    let actual: Vec<_> = blocks(raw, handle).into_iter().filter_map(|(h, data)| {
        (h == id).then(|| decode_values(&data, raw.version >= DxfVersion::AC1021, |layer| {
            doc.layers.iter().find(|entry| entry.handle.value() == layer).map(|entry| entry.name.clone())
        }))
    }).collect();
    let wanted: Vec<_> = expected.map(|v| Some(v.to_vec())).into_iter().collect();
    println!("{route:?} {handle} {name}: written {actual:?}; expected {wanted:?}");
    assert_eq!(actual, wanted, "{route:?} record {handle} has wrong extended data for {name}");
}

fn check_verbatim(actual: &RawRecord, source: &RawRecord, handle: Handle, route: Route) {
    let equal = actual == source;
    println!("{route:?} {handle}: stored record unchanged = {equal} ({} bytes)", source.data.len());
    assert!(equal, "{route:?} record {handle} was not written verbatim");
}

#[derive(Clone, Copy, Debug)]
enum Route { File, Single }

#[derive(Clone, Copy, Debug)]
enum Way { Api, Field }

fn record(name: &str, values: &[XDataValue]) -> ExtendedDataRecord {
    ExtendedDataRecord { application_name: name.into(), values: values.to_vec() }
}

fn put(doc: &mut CadDocument, handle: Handle, name: &str, values: &[XDataValue], way: Way) {
    let record = record(name, values);
    match way {
        Way::Api => doc.set_object_xdata_record(handle, record),
        Way::Field => doc.object_xdata.entry(handle).or_default().upsert_record(record),
    }
}

fn remove(doc: &mut CadDocument, handle: Handle, name: &str, way: Way) {
    let removed = match way {
        Way::Api => doc.remove_object_xdata_record(handle, name),
        Way::Field => doc.object_xdata.get_mut(&handle).unwrap().remove_record(name).is_some(),
    };
    assert!(removed, "caller must actually remove the application {name} on {handle}");
}

#[derive(Clone, Copy, Debug)]
enum Change { Existing, New, Replace, Item, DropItem, Remove, ValuesOnly, Restore, AddUndo, #[cfg(feature = "arch")] Empty }

impl Change {
    fn requested(self, doc: &mut CadDocument) -> (&'static str, Option<Vec<XDataValue>>) {
        match self {
            Self::Existing => (EXISTING, Some(ADDED.to_vec())),
            Self::New | Self::AddUndo => {
                register(doc, NEW);
                (NEW, Some(ADDED.to_vec()))
            }
            Self::Replace => (ORIGINAL, Some(vec![XDataValue::String("replacement".into())])),
            Self::Item => (ORIGINAL, Some(vec![OLD[0].clone(), XDataValue::Integer32(-123_456)])),
            Self::DropItem => (ORIGINAL, Some(OLD[1..].to_vec())),
            Self::Remove | Self::ValuesOnly => (ORIGINAL, None),
            Self::Restore => (ORIGINAL, Some(ADDED.to_vec())),
            #[cfg(feature = "arch")]
            Self::Empty => (ORIGINAL, Some(Vec::new())),
        }
    }

    fn apply(self, doc: &mut CadDocument, h: Handle, way: Way) -> (&'static str, Option<Vec<XDataValue>>) {
        let (name, values) = self.requested(doc);
        if matches!(self, Self::Existing | Self::New | Self::AddUndo) {
            assert!(decoded(doc, h, name).is_none());
        } else {
            assert_eq!(decoded(doc, h, name), Some(OLD.as_slice()));
        }
        if let Some(values) = &values {
            put(doc, h, name, values, way);
        } else {
            remove(doc, h, name, way);
        }
        assert_eq!(decoded(doc, h, name), values.as_deref(), "caller edit {self:?}/{way:?}");
        match self {
            Self::AddUndo => {
                remove(doc, h, name, Way::Api);
                assert!(decoded(doc, h, name).is_none());
                (name, None)
            }
            Self::Restore => {
                put(doc, h, name, &OLD, way);
                assert_eq!(decoded(doc, h, name), Some(OLD.as_slice()));
                (name, Some(OLD.to_vec()))
            }
            Self::ValuesOnly => (name, Some(OLD.to_vec())),
            #[cfg(feature = "arch")]
            Self::Empty => (name, None),
            _ => (name, values),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Compared { Dynamic, Associative, ConstraintGroup }

impl Compared {
    fn fixture(self) -> (&'static [u8], Handle) {
        let (bytes, handle) = match self {
            Self::Dynamic => (&include_bytes!("fixtures/dynamic-blocks/lookup.dwg")[..], 0x601),
            Self::Associative => (&include_bytes!("fixtures/associative/dimassoc-perpendicular.dwg")[..], 0x401),
            Self::ConstraintGroup => (&include_bytes!("fixtures/associative/r2010-v2-inline-group.dwg")[..], 0x32),
        };
        (bytes, Handle::from(handle))
    }

    fn name(self) -> &'static str {
        match self {
            Self::Dynamic => "BLOCKLINEARPARAMETER",
            Self::Associative => "DIMASSOC",
            Self::ConstraintGroup => "ACDBASSOC2DCONSTRAINTGROUP",
        }
    }

    fn check_kind(self, doc: &CadDocument, h: Handle) {
        match (&doc.objects[&h], self) {
            (ObjectType::DynamicBlock(v), Self::Dynamic) => assert_eq!(v.dxf_name, "BLOCKLINEARPARAMETER"),
            (ObjectType::Associative(v), Self::Associative) => assert_eq!(v.dxf_name, "DIMASSOC"),
            (ObjectType::Associative(v), Self::ConstraintGroup) => assert_eq!(v.dxf_name, "ACDBASSOC2DCONSTRAINTGROUP"),
            (other, _) => panic!("{self:?}: wrong object kind {other:?}"),
        }
    }
}

struct Source {
    doc: CadDocument,
    handle: Handle,
    raw: RawRecord,
}

impl Source {
    fn read(bytes: &[u8], handle: Handle) -> Self {
        Self::read_checked(bytes, handle, |_| {})
    }

    fn read_checked(bytes: &[u8], handle: Handle, check: impl FnOnce(&RawRecord)) -> Self {
        let raw = file_record(&file_objects(bytes), handle);
        blocks(&raw, handle);
        check(&raw);
        let doc = read(bytes);
        assert_eq!(doc.version, raw.version);
        Self { doc, handle, raw }
    }

    fn compared(kind: Compared) -> Self {
        let (bytes, h) = kind.fixture();
        let mut doc = read(bytes);
        kind.check_kind(&doc, h);
        assert!(doc.extension_dictionary_handle(h).is_none());
        doc.ensure_extension_dictionary(h);
        register(&mut doc, ORIGINAL);
        register(&mut doc, OTHER);
        put(&mut doc, h, ORIGINAL, &OLD, Way::Api);
        put(&mut doc, h, OTHER, &GUARD, Way::Api);
        let seeded = Self::read(&save(&doc), h);
        let mut carrier = seeded.doc;
        let patched = noncanonical_reactor_count(&seeded.raw);
        opaque_carrier(&mut carrier, h, kind.name(), &patched);
        let source = Self::read_checked(&save(&carrier), h, |raw| {
            check_verbatim(raw, &patched, h, Route::File);
            check_values(raw, &carrier, h, ORIGINAL, Some(&OLD), Route::File);
            check_values(raw, &carrier, h, OTHER, Some(&GUARD), Route::File);
        });
        kind.check_kind(&source.doc, h);
        assert_eq!(decoded(&source.doc, h, ORIGINAL), Some(OLD.as_slice()));
        source
    }

    fn write(&self, doc: &CadDocument, route: Route) -> (RawRecord, Option<CadDocument>) {
        match route {
            Route::File => {
                let out = save(doc);
                let raw = file_record(&file_objects(&out), self.handle);
                assert_eq!(raw.version, self.raw.version);
                (raw, Some(read(&out)))
            }
            Route::Single => {
                let mut records = DwgWriter::encode_records(doc, [self.handle]).expect("encode record");
                (records.remove(&self.handle).expect("target single record"), None)
            }
        }
    }
}

fn check_compared_body(kind: Compared, source: &RawRecord, written: &RawRecord, h: Handle) {
    use acadrust::io::dwg::dwg_stream_readers::object_reader::{associative, dynamic_block};
    assert_eq!(written.version, source.version, "{h}: record version");
    let (old_reader, old_code, mut old) = record_reader(source);
    let (reader, code, mut actual) = record_reader(written);
    assert_eq!(code, old_code, "{h}: object type");
    let a = old_reader.read_common_non_entity_data(&mut old, old_code);
    let b = reader.read_common_non_entity_data(&mut actual, code);
    assert_eq!(b.common.handle, a.common.handle, "{h}: handle");
    assert_eq!(b.owner_handle, a.owner_handle, "{h}: owner");
    assert_eq!(b.reactors, a.reactors, "{h}: reactors");
    assert_eq!(b.xdictionary_handle, a.xdictionary_handle, "{h}: extension dictionary");
    assert_eq!(b.has_ds_data, a.has_ds_data, "{h}: data-store flag");
    match kind {
        Compared::Dynamic => {
            let decode = |bits: &mut DwgMergedReader| {
                dynamic_block::read_dynamic_block_data(bits, kind.name()).expect("dynamic block body")
            };
            assert_eq!(decode(&mut actual), decode(&mut old), "{h}: dynamic payload");
        }
        _ => {
            let decode = |bits: &mut DwgMergedReader| {
                associative::read_associative_data(bits, kind.name(), reader.version(), written.version)
                    .expect("associative body")
            };
            assert_eq!(decode(&mut actual), decode(&mut old), "{h}: associative payload");
        }
    }
    old.check_error().expect("source object payload");
    actual.check_error().expect("written object payload");
}

fn check_other_applications(source: &RawRecord, written: &RawRecord, h: Handle, edited: &[u64]) {
    let unedited = |raw: &RawRecord| {
        blocks(raw, h).into_iter().filter(|(id, _)| !edited.contains(id)).collect::<Vec<_>>()
    };
    assert_eq!(unedited(written), unedited(source), "{h}: untouched application blocks");
}

fn check_compared(kind: Compared, route: Route, change: Change, way: Way, revisit: bool) {
    let mut source = Source::compared(kind);
    if revisit {
        source = Source::read(&save(&source.doc), source.handle);
        kind.check_kind(&source.doc, source.handle);
    }
    let h = source.handle;
    let mut doc = source.doc.clone();
    println!("{kind:?} {route:?} {change:?}/{way:?} revisit={revisit}");
    let (name, expected) = change.apply(&mut doc, h, way);
    let (raw, reread) = source.write(&doc, route);
    let registry = reread.as_ref().unwrap_or(&doc);
    check_values(&raw, registry, h, name, expected.as_deref(), route);
    check_values(&raw, registry, h, OTHER, Some(&GUARD), route);
    check_compared_body(kind, &source.raw, &raw, h);
    check_other_applications(&source.raw, &raw, h, &[app(registry, name).value()]);
    if let Some(out) = reread {
        kind.check_kind(&out, h);
        assert_eq!(decoded(&out, h, name), expected.as_deref(), "reread {name}");
        assert_eq!(decoded(&out, h, OTHER), Some(GUARD.as_slice()));
        assert_eq!(out.objects[&h], source.doc.objects[&h], "{h}: reread object fields");
    }
    if matches!(change, Change::AddUndo) {
        check_verbatim(&raw, &source.raw, h, route);
    }
}

fn compare_remove_and_add(kind: Compared, route: Route, add_way: Way) {
    let source = Source::compared(kind);
    let h = source.handle;
    let mut doc = source.doc.clone();
    remove(&mut doc, h, ORIGINAL, Way::Api);
    register(&mut doc, NEW);
    put(&mut doc, h, NEW, &ADDED, add_way);
    let (raw, reread) = source.write(&doc, route);
    let registry = reread.as_ref().unwrap_or(&doc);
    check_values(&raw, registry, h, NEW, Some(&ADDED), route);
    check_values(&raw, registry, h, ORIGINAL, None, route);
    check_values(&raw, registry, h, OTHER, Some(&GUARD), route);
    check_compared_body(kind, &source.raw, &raw, h);
    check_other_applications(&source.raw, &raw, h, &[app(registry, NEW).value(), app(registry, ORIGINAL).value()]);
    if let Some(out) = reread {
        kind.check_kind(&out, h);
        assert!(decoded(&out, h, ORIGINAL).is_none());
        assert_eq!(decoded(&out, h, NEW), Some(ADDED.as_slice()));
        assert_eq!(out.objects[&h], source.doc.objects[&h], "{h}: reread object fields");
    }
}

fn compare_untouched(kind: Compared, route: Route, edit_other: bool) {
    let (bytes, h) = kind.fixture();
    let source = Source::read(bytes, h);
    kind.check_kind(&source.doc, h);
    let mut doc = source.doc.clone();
    if !edit_other {
        let (raw, reread) = source.write(&doc, route);
        check_verbatim(&raw, &source.raw, h, route);
        if let Some(out) = reread {
            kind.check_kind(&out, h);
        }
        return;
    }
    let dictionary = doc.header.named_objects_dict_handle;
    register(&mut doc, NEW);
    put(&mut doc, dictionary, NEW, &ADDED, Way::Api);
    match route {
        Route::File => {
            let output = save(&doc);
            let objects = file_objects(&output);
            let reread = read(&output);
            check_values(&file_record(&objects, dictionary), &reread, dictionary, NEW, Some(&ADDED), route);
            check_verbatim(&file_record(&objects, h), &source.raw, h, route);
            kind.check_kind(&reread, h);
        }
        Route::Single => {
            let records = DwgWriter::encode_records(&doc, [h, dictionary]).unwrap();
            check_values(&records[&dictionary], &doc, dictionary, NEW, Some(&ADDED), route);
            check_verbatim(&records[&h], &source.raw, h, route);
        }
    }
}

fn compare_with_object_edit(kind: Compared, route: Route, way: Way, dictionary: bool) {
    let (bytes, h) = kind.fixture();
    let source = Source::read(bytes, h);
    let mut doc = source.doc.clone();
    register(&mut doc, NEW);
    let target = if dictionary {
        assert!(doc.extension_dictionary_handle(h).is_none());
        doc.ensure_extension_dictionary(h)
    } else {
        let reactor = doc.ensure_subdictionary("Test reactor target");
        match doc.objects.get_mut(&h).unwrap() {
            ObjectType::DynamicBlock(v) => v.reactors.push(reactor),
            ObjectType::Associative(v) => v.reactors.push(reactor),
            other => panic!("{h}: expected dynamic or associative data, found {other:?}"),
        }
        reactor
    };
    put(&mut doc, h, NEW, &ADDED, way);
    let (raw, reread) = source.write(&doc, route);
    let (reader, code, mut bits) = record_reader(&raw);
    let common = reader.read_common_non_entity_data(&mut bits, code);
    bits.check_error().unwrap();
    if dictionary {
        assert_eq!(common.xdictionary_handle, Some(target.value()), "new extension dictionary");
    } else {
        assert!(common.reactors.contains(&target.value()), "edited object reactor");
    }
    check_values(&raw, reread.as_ref().unwrap_or(&doc), h, NEW, Some(&ADDED), route);
    if let Some(out) = reread {
        kind.check_kind(&out, h);
        assert_eq!(decoded(&out, h, NEW), Some(ADDED.as_slice()));
    }
}

macro_rules! compared_tests {
    ($name:ident, $kind:ident, $route:ident) => {
        mod $name {
            use super::*;
            const KIND: Compared = Compared::$kind;
            const ROUTE: Route = Route::$route;
            compared_edits! {
                add_registered_api => Existing, Api;
                add_registered_field => Existing, Field;
                add_new_api => New, Api;
                add_new_field => New, Field;
                replace_api => Replace, Api;
                replace_field => Replace, Field;
                edit_item_api => Item, Api;
                edit_item_field => Item, Field;
                remove_item_api => DropItem, Api;
                remove_item_field => DropItem, Field;
                remove_record_api => Remove, Api;
                control_remove_values_only => ValuesOnly, Field;
                control_restore_values_api => Restore, Api;
                control_restore_values_field => Restore, Field;
                control_add_then_remove_api => AddUndo, Api;
                control_add_then_remove_field => AddUndo, Field;
            }
            #[test] fn control_untouched() { compare_untouched(KIND, ROUTE, false); }
            #[test] fn control_other_object_edited() { compare_untouched(KIND, ROUTE, true); }
            #[test] fn control_edit_object_and_eed_api() { compare_with_object_edit(KIND, ROUTE, Way::Api, false); }
            #[test] fn control_edit_object_and_eed_field() { compare_with_object_edit(KIND, ROUTE, Way::Field, false); }
            #[test] fn control_new_extension_dictionary_api() { compare_with_object_edit(KIND, ROUTE, Way::Api, true); }
            #[test] fn control_new_extension_dictionary_field() { compare_with_object_edit(KIND, ROUTE, Way::Field, true); }
            #[test] fn remove_then_add_api() { compare_remove_and_add(KIND, ROUTE, Way::Api); }
            #[test] fn remove_then_add_field() { compare_remove_and_add(KIND, ROUTE, Way::Field); }
            #[test] fn edit_after_a_second_read_api() { check_compared(KIND, ROUTE, Change::Item, Way::Api, true); }
            #[test] fn edit_after_a_second_read_field() { check_compared(KIND, ROUTE, Change::Item, Way::Field, true); }
            #[test] fn control_undecodable_application() { check_special(KIND, ROUTE, Special::Undecodable, false); }
            #[test] fn remove_undecodable_application() { check_special(KIND, ROUTE, Special::Undecodable, true); }
            #[test] fn control_duplicate_application() { check_special(KIND, ROUTE, Special::Duplicate, false); }
            #[test] fn control_unregistered_application() { check_special(KIND, ROUTE, Special::Unregistered, false); }
            #[test] fn register_then_remove_unregistered_application() { check_special(KIND, ROUTE, Special::Unregistered, true); }
            #[test] fn control_nan_application() { check_special(KIND, ROUTE, Special::Nan, false); }
            #[test] fn control_nan_distance_application() { check_special(KIND, ROUTE, Special::NanDistance, false); }
        }
    };
}

macro_rules! compared_edits {
    ($($name:ident => $change:ident, $way:ident;)*) => {
        $(#[test] fn $name() { check_compared(KIND, ROUTE, Change::$change, Way::$way, false); })*
    }
}

compared_tests!(dynamic_file, Dynamic, File);
compared_tests!(dynamic_single, Dynamic, Single);
compared_tests!(associative_file, Associative, File);
compared_tests!(associative_single, Associative, Single);

fn constraint_group_addition(route: Route, way: Way) {
    let kind = Compared::ConstraintGroup;
    let (bytes, h) = kind.fixture();
    let source = Source::read(bytes, h);
    kind.check_kind(&source.doc, h);
    let mut doc = source.doc.clone();
    register(&mut doc, NEW);
    put(&mut doc, h, NEW, &ADDED, way);
    let (raw, reread) = source.write(&doc, route);
    let registry = reread.as_ref().unwrap_or(&doc);
    check_values(&raw, registry, h, NEW, Some(&ADDED), route);
    check_compared_body(kind, &source.raw, &raw, h);
    check_other_applications(&source.raw, &raw, h, &[app(registry, NEW).value()]);
    if let Some(out) = reread {
        kind.check_kind(&out, h);
        assert_eq!(decoded(&out, h, NEW), Some(ADDED.as_slice()));
    }
}

#[test] fn ac1024_constraint_group_file_add_api() { constraint_group_addition(Route::File, Way::Api); }
#[test] fn ac1024_constraint_group_file_add_field() { constraint_group_addition(Route::File, Way::Field); }
#[test] fn ac1024_constraint_group_single_add_api() { constraint_group_addition(Route::Single, Way::Api); }
#[test] fn ac1024_constraint_group_single_add_field() { constraint_group_addition(Route::Single, Way::Field); }

// Splice the modern merged record at a main-stream boundary. The text and
// handle streams move intact; only the final byte padding and frame count
// have to be recalculated. No whole-file offsets or checksums are patched.
fn splice(raw: &RawRecord, start: i64, end: i64, fragment: &DwgMergedWriter) -> RawRecord {
    assert!(raw.version >= DxfVersion::AC1024);
    let mut result = DwgMergedWriter::new(DwgVersion::from_dxf_version(raw.version).unwrap(), raw.version);
    let fragment_bits = fragment.main().position_in_bits();
    let fragment = fragment.main().to_bytes_snapshot();
    let physical_bits = raw.data.len() as i64 * 8;
    let handle_start = physical_bits - raw.handle_bits;
    let used_bits = physical_bits - raw.handle_bits % 8;
    assert!(0 <= start && start <= end && end < handle_start);
    for (data, range) in [
        (raw.data.as_slice(), 0..start),
        (&fragment, 0..fragment_bits),
        (raw.data.as_slice(), end..used_bits),
    ] {
        for p in range {
            let p = p as usize;
            result.write_bit(data[p / 8] & (0x80 >> (p % 8)) != 0);
        }
    }
    result.main_mut().write_spear_shift_value(0xff);
    let data = result.main().to_bytes_snapshot();
    let new_handle_start = handle_start + fragment_bits - (end - start);
    let handle_bits = data.len() as i64 * 8 - new_handle_start;
    RawRecord { data, handle_bits, version: raw.version }
}

fn noncanonical_reactor_count(raw: &RawRecord) -> RawRecord {
    let (reader, code, mut bits) = record_reader(raw);
    reader.read_common_data(&mut bits, code);
    let start = bits.position_in_bits();
    let count = bits.read_bit_long();
    let end = bits.position_in_bits();
    assert!((0..256).contains(&count), "fixture reactor count");
    bits.check_error().unwrap();
    // A raw 32-bit BL and the short form represent the same value. The
    // ordinary writer chooses the short form, so this makes reuse observable.
    let mut fragment = DwgMergedWriter::new(DwgVersion::from_dxf_version(raw.version).unwrap(), raw.version);
    fragment.write_2bits(0);
    fragment.write_raw_long(count);
    splice(raw, start, end, &fragment)
}

fn inject_blocks(raw: &RawRecord, blocks: &[(Handle, &[u8])]) -> RawRecord {
    let (_, _, mut bits) = record_reader(raw);
    bits.main_mut().read_handle();
    let terminator = loop {
        let start = bits.position_in_bits();
        let size = bits.read_bit_short();
        if size == 0 {
            break start;
        }
        assert!(size > 0);
        bits.main_mut().read_handle();
        bits.read_bytes(size as usize);
    };
    bits.check_error().unwrap();
    let mut fragment = DwgMergedWriter::new(DwgVersion::from_dxf_version(raw.version).unwrap(), raw.version);
    for (handle, bytes) in blocks {
        fragment.write_bit_short(bytes.len().try_into().unwrap());
        fragment.main_mut().write_handle_undefined(handle.value());
        fragment.write_bytes(bytes);
    }
    splice(raw, terminator, terminator, &fragment)
}

fn opaque_carrier(doc: &mut CadDocument, handle: Handle, name: &str, raw: &RawRecord) {
    let (reader, code, mut bits) = record_reader(raw);
    let common = reader.read_common_non_entity_data(&mut bits, code);
    assert_eq!(common.common.handle, handle.value());
    bits.check_error().unwrap();
    doc.objects.insert(handle, ObjectType::Unknown {
        type_name: name.into(),
        handle,
        owner: Handle::from(common.owner_handle),
        raw_dxf_codes: None,
        raw_dwg_data: Some(raw.data.clone()),
        raw_dwg_handle_bits: raw.handle_bits,
        raw_dwg_version: Some(raw.version),
    });
}

#[derive(Clone, Copy, Debug)]
enum Special { Undecodable, Duplicate, Unregistered, Nan, NanDistance }

fn check_special(kind: Compared, route: Route, special: Special, remove_it: bool) {
    let (bytes, h) = kind.fixture();
    let mut doc = read(bytes);
    let raw = if remove_it {
        let reactor = doc.ensure_subdictionary("Test removal reactor");
        match doc.objects.get_mut(&h).expect("object for raw EED removal") {
            ObjectType::DynamicBlock(object) => object.reactors.push(reactor),
            ObjectType::Associative(object) => object.reactors.push(reactor),
            other => panic!("{h}: expected a compared object, found {other:?}"),
        }
        register(&mut doc, OTHER);
        put(&mut doc, h, OTHER, &GUARD, Way::Api);
        let seeded = save(&doc);
        let raw = file_record(&file_objects(&seeded), h);
        let (reader, code, mut bits) = record_reader(&raw);
        let common = reader.read_common_non_entity_data(&mut bits, code);
        assert!(common.reactors.contains(&reactor.value()), "source holds the removal reactor");
        check_values(&raw, &doc, h, OTHER, Some(&GUARD), Route::File);
        doc = read(&seeded);
        raw
    } else {
        file_record(&file_objects(bytes), h)
    };
    let raw = noncanonical_reactor_count(&raw);
    let id = if matches!(special, Special::Unregistered) {
        doc.allocate_handle()
    } else {
        register(&mut doc, ORIGINAL)
    };
    let nan = 0x7ff8_0000_0000_00a5u64;
    let mut nan_eed = vec![40]; // real
    nan_eed.extend_from_slice(&nan.to_le_bytes());
    nan_eed.push(10); // point
    nan_eed.extend_from_slice(&1.25f64.to_le_bytes());
    nan_eed.extend_from_slice(&nan.to_le_bytes());
    nan_eed.extend_from_slice(&(-3.5f64).to_le_bytes());
    let mut distance_eed = vec![41];
    distance_eed.extend_from_slice(&nan.to_le_bytes());
    let extra: Vec<_> = match special {
        Special::Undecodable => vec![(id, BAD_EED)],
        Special::Duplicate => vec![(id, OLD_EED), (id, BAD_EED)],
        Special::Unregistered => vec![(id, OLD_EED)],
        Special::Nan => vec![(id, nan_eed.as_slice())],
        Special::NanDistance => vec![(id, distance_eed.as_slice())],
    };
    let patched = inject_blocks(&raw, &extra);
    kind.check_kind(&doc, h);
    opaque_carrier(&mut doc, h, kind.name(), &patched);
    let source = Source::read_checked(&save(&doc), h, |raw| check_verbatim(raw, &patched, h, Route::File));
    kind.check_kind(&source.doc, h);
    let stored = blocks(&source.raw, h);
    let actual: Vec<_> = stored.iter().filter(|(a, _)| *a == id.value()).map(|(_, b)| b.as_slice()).collect();
    assert_eq!(actual, extra.iter().map(|(_, b)| *b).collect::<Vec<_>>(), "{special:?} input framing");
    match special {
        Special::Undecodable => {
            assert!(decode_values(BAD_EED, true, |_| None).is_none());
            assert!(decoded(&source.doc, h, ORIGINAL).is_none());
        }
        Special::Duplicate => {
            assert!(decode_values(BAD_EED, true, |_| None).is_none());
            assert_eq!(decoded(&source.doc, h, ORIGINAL), Some(OLD.as_slice()));
        }
        Special::Unregistered => {
            assert!(!source.doc.app_ids.iter().any(|a| a.handle == id));
            assert!(decoded(&source.doc, h, ORIGINAL).is_none());
        }
        Special::Nan => {
            let Some([XDataValue::Real(real), XDataValue::Point3D(point)]) = decoded(&source.doc, h, ORIGINAL) else {
                panic!("source has a real and a point");
            };
            assert_eq!((real.to_bits(), point.y.to_bits()), (nan, nan));
        }
        Special::NanDistance => {
            let Some([XDataValue::Distance(distance)]) = decoded(&source.doc, h, ORIGINAL) else {
                panic!("expected a distance value");
            };
            assert_eq!(distance.to_bits(), nan);
        }
    }
    let mut doc = source.doc.clone();
    if remove_it {
        if matches!(special, Special::Unregistered) {
            register_at(&mut doc, ORIGINAL, id);
        }
        remove(&mut doc, h, ORIGINAL, Way::Api);
    }
    let (raw, reread) = source.write(&doc, route);
    println!("{kind:?} {special:?} {route:?}, removed by public API: {remove_it}");
    if remove_it {
        check_values(&raw, reread.as_ref().unwrap_or(&doc), h, ORIGINAL, None, route);
        check_compared_body(kind, &source.raw, &raw, h);
        check_other_applications(&source.raw, &raw, h, &[id.value()]);
    } else {
        check_verbatim(&raw, &source.raw, h, route);
    }
    if let Some(out) = reread {
        kind.check_kind(&out, h);
        if remove_it {
            assert!(decoded(&out, h, ORIGINAL).is_none());
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Opaque { IncompleteXRecord, Csac, Registered, Unknown, #[cfg(feature = "arch")] Toolset }

const PAYLOAD: &[u8] = &[0x96, 0x34, 0x5A, 0xEB, 0x8D];
const TRUNCATED_XRECORD: &[u8] = &[70, 0, 0xAA, 0x21, 90, 0, 0xEF];
const CLASS_VERSION: i16 = 17;

fn sample_line(doc: &mut CadDocument) -> Handle {
    doc.add_entity(EntityType::Line(Line::from_coords(1.0, 0.0, 0.0, 11.0, 7.0, 0.0))).unwrap()
}

fn add_dictionary(doc: &mut CadDocument, handle: Handle, owner: Handle) {
    let mut dictionary = Dictionary::new();
    dictionary.handle = handle;
    dictionary.owner = owner;
    doc.objects.insert(handle, ObjectType::Dictionary(dictionary));
}

fn class_record(
    doc: &CadDocument, code: i16, handle: Handle, extension: Handle, reference: Handle,
    has_eed: bool, body: impl FnOnce(&mut DwgMergedWriter),
) -> RawRecord {
    let owner = doc.header.named_objects_dict_handle.value();
    let version = DwgVersion::from_dxf_version(doc.version).unwrap();
    let mut writer = DwgMergedWriter::new(version, doc.version);
    writer.write_object_type(code);
    if version.r2000_plus() && !version.r2010_plus() {
        writer.save_position_for_size();
    }
    writer.main_mut().write_handle_undefined(handle.value());
    if has_eed {
        writer.write_bit_short(OLD_EED.len() as i16);
        writer.main_mut().write_handle_undefined(app(doc, ORIGINAL).value());
        writer.write_bytes(OLD_EED);
    }
    writer.write_bit_short(0);
    writer.write_handle(DwgReferenceType::SoftPointer, owner);
    writer.write_bit_long(1);
    writer.write_handle(DwgReferenceType::SoftPointer, owner);
    writer.write_bit(false);
    writer.write_handle(DwgReferenceType::HardOwnership, extension.value());
    if version.r2013_plus(doc.version) {
        writer.write_bit(false);
    }
    body(&mut writer);
    writer.write_handle(DwgReferenceType::HardPointer, reference.value());
    let data = writer.merge();
    let handle_bits = data.len() as i64 * 8 - writer.handle_start_bits();
    RawRecord { data, handle_bits, version: doc.version }
}

fn register_class(doc: &mut CadDocument, name: &str, cpp: &str) -> i16 {
    doc.classes.add_or_update(DxfClass::new(name, cpp));
    doc.classes.get_by_name(name).expect("class registration").class_number
}

fn opaque_source(kind: Opaque, has_eed: bool) -> (Source, Handle) {
    opaque_source_at(kind, has_eed, DxfVersion::AC1032)
}

fn opaque_source_at(kind: Opaque, has_eed: bool, version: DxfVersion) -> (Source, Handle) {
    let mut doc = CadDocument::with_version(version);
    let other = sample_line(&mut doc);
    let root = doc.header.named_objects_dict_handle;
    let h = doc.allocate_handle();
    let extension = doc.allocate_handle();
    let reference = doc.allocate_handle();
    add_dictionary(&mut doc, extension, h);
    add_dictionary(&mut doc, reference, root);
    doc.named_objects_dictionary_mut().unwrap().add_entry("Test object", h);
    doc.named_objects_dictionary_mut().unwrap().add_entry("Test reference", reference);
    register(&mut doc, ORIGINAL);
    let ids = vec![ProxyObjectReference { handle: reference, kind: ProxyReferenceKind::HardPointer }];
    let name = match kind {
        Opaque::IncompleteXRecord => {
            let mut x = XRecord::new();
            x.handle = h;
            x.owner = root;
            x.reactors.push(root);
            x.xdictionary_handle = Some(extension);
            x.raw_data = TRUNCATED_XRECORD.to_vec();
            x.entries_complete = false;
            x.preserve_object_reference_stream = true;
            x.object_references = ids;
            doc.objects.insert(h, ObjectType::XRecord(x));
            "XRECORD"
        }
        Opaque::Csac => {
            let name = "CSACDOCUMENTOPTIONS";
            register_class(&mut doc, name, "CsacDocumentOptions");
            let mut object = ClassObject::new(ClassObjectData::CsacDocumentOptions(CsacDocumentOptions {
                class_version: CLASS_VERSION, ..Default::default()
            }));
            object.handle = h;
            object.owner = root;
            object.reactors.push(root);
            object.xdictionary_handle = Some(extension);
            doc.objects.insert(h, ObjectType::ClassObject(object));
            name
        }
        Opaque::Registered => {
            let name = "NPOCOLLECTION";
            let cpp = "NpoCollection";
            register_class(&mut doc, name, cpp);
            doc.objects.insert(h, ObjectType::RegisteredClass(Box::new(RegisteredClassObject {
                handle: h, owner: root, reactors: vec![root], xdictionary_handle: Some(extension),
                dxf_name: name.into(), cpp_class_name: cpp.into(),
                payload: ProxyPayload::from_bytes(PAYLOAD), object_ids: ids,
                ..Default::default()
            })));
            name
        }
        Opaque::Unknown => {
            let name = "TEST_OPAQUE_OBJECT";
            let code = register_class(&mut doc, name, "TestOpaqueObject");
            let raw = class_record(&doc, code, h, extension, reference, has_eed, |w| {
                w.write_bytes(PAYLOAD);
                w.write_variable_text("opaque class text");
            });
            opaque_carrier(&mut doc, h, name, &raw);
            name
        }
        #[cfg(feature = "arch")]
        Opaque::Toolset => {
            let name = "AEC_WALL_STYLE";
            let code = register_class(&mut doc, name, "AecDbWallStyle");
            let raw = class_record(&doc, code, h, extension, reference, has_eed, |w| {
                w.write_bytes(PAYLOAD);
                w.write_variable_text("opaque toolset text");
            });
            let mut object = acadrust::classes::ToolsetObject::new(name, h, root);
            object.reactors.push(root);
            object.xdictionary_handle = Some(extension);
            object.raw_dwg_data = Some(raw.data);
            object.raw_dwg_handle_bits = raw.handle_bits;
            object.raw_dwg_version = Some(raw.version);
            doc.objects.insert(h, ObjectType::Arch(object));
            name
        }
    };
    if has_eed && matches!(kind, Opaque::IncompleteXRecord | Opaque::Csac | Opaque::Registered) {
        put(&mut doc, h, ORIGINAL, &OLD, Way::Api);
    }
    let initial = save(&doc);
    let mut raw = file_record(&file_objects(&initial), h);
    if matches!(kind, Opaque::Csac) {
        // The typed model only reads the version. Add a tail it cannot
        // regenerate, and a class-specific hard pointer.
        let (reader, code, mut bits) = record_reader(&raw);
        reader.read_common_non_entity_data(&mut bits, code);
        assert_eq!(bits.read_bit_short(), CLASS_VERSION);
        assert_eq!(bits.main_remaining_bits(), 0);
        raw = class_record(&doc, code, h, extension, reference, has_eed, |w| {
            w.write_bit_short(CLASS_VERSION);
            w.write_bytes(PAYLOAD);
        });
    }
    let (source_bytes, registry) = if version >= DxfVersion::AC1024 {
        let mut carrier = read(&initial);
        raw = noncanonical_reactor_count(&raw);
        opaque_carrier(&mut carrier, h, name, &raw);
        (save(&carrier), carrier)
    } else {
        (initial, doc)
    };
    let source = Source::read_checked(&source_bytes, h, |on_disk| {
        check_verbatim(on_disk, &raw, h, Route::File);
        check_values(on_disk, &registry, h, ORIGINAL, has_eed.then_some(OLD.as_slice()), Route::File);
        let body = opaque_body(on_disk);
        assert_eq!(body.owner, root.value());
        assert_eq!(body.reactors, [root.value()]);
        assert_eq!(body.dictionary, Some(extension.value()));
        assert_eq!(body.references, [(reference.value(), DwgReferenceType::HardPointer)]);
        kind.check_payload(&body);
    });
    kind.check_kind(&source.doc, h);
    assert_eq!(decoded(&source.doc, h, ORIGINAL), has_eed.then_some(OLD.as_slice()));
    (source, other)
}

#[derive(Debug, PartialEq)]
struct OpaqueBody {
    code: i16,
    owner: u64,
    reactors: Vec<u64>,
    dictionary: Option<u64>,
    ds: bool,
    main: Vec<bool>,
    text: Vec<bool>,
    references: Vec<(u64, DwgReferenceType)>,
}

fn opaque_body(raw: &RawRecord) -> OpaqueBody {
    let (reader, code, mut bits) = record_reader(raw);
    let common = reader.read_common_non_entity_data(&mut bits, code);
    let main = (0..bits.main_remaining_bits()).map(|_| bits.read_bit()).collect();
    let text = (0..bits.text_remaining_bits()).map(|_| bits.read_text_bit()).collect();
    let mut references = Vec::new();
    while bits.handle_remaining_bits() >= 8 {
        references.push(bits.read_typed_handle());
    }
    bits.check_error().expect("complete opaque object body and handles");
    OpaqueBody {
        code, owner: common.owner_handle, reactors: common.reactors,
        dictionary: common.xdictionary_handle, ds: common.has_ds_data, main, text, references,
    }
}

fn byte_bits(data: &[u8]) -> impl Iterator<Item = bool> + '_ {
    data.iter().flat_map(|b| (0..8).map(move |p| b & (0x80 >> p) != 0))
}

impl Opaque {
    fn check_kind(self, doc: &CadDocument, h: Handle) {
        match (self, &doc.objects[&h]) {
            (Self::IncompleteXRecord, ObjectType::XRecord(x)) => {
                assert!(!x.entries_complete);
                assert_eq!(x.raw_data, TRUNCATED_XRECORD);
                assert_eq!(x.entries.len(), 1);
                assert!(x.raw_dwg_data.is_some());
            }
            (Self::Csac, ObjectType::ClassObject(x)) => {
                let ClassObjectData::CsacDocumentOptions(data) = &x.data else { panic!("expected CSACDOCUMENTOPTIONS"); };
                assert_eq!(data.class_version, CLASS_VERSION);
                assert!(data.raw_dwg_data.is_some());
            }
            (Self::Registered, ObjectType::RegisteredClass(x)) => {
                assert_eq!(x.dxf_name, "NPOCOLLECTION");
                assert!(x.properties.is_empty());
                assert_eq!(x.payload.data(), PAYLOAD);
                assert!(x.raw_dwg_data.is_some());
            }
            (Self::Unknown, ObjectType::Unknown { type_name, raw_dwg_data, .. }) => {
                assert_eq!(type_name, "TEST_OPAQUE_OBJECT");
                assert!(raw_dwg_data.is_some());
            }
            #[cfg(feature = "arch")]
            (Self::Toolset, ObjectType::Arch(x)) => {
                assert_eq!(x.dxf_name, "AEC_WALL_STYLE");
                assert!(x.raw_dwg_data.is_some());
            }
            (_, other) => panic!("expected {self:?}; read {other:?}"),
        }
    }

    fn check_payload(self, body: &OpaqueBody) {
        let payload: Vec<_> = byte_bits(PAYLOAD).collect();
        match self {
            Self::IncompleteXRecord => {
                let expected: Vec<_> = byte_bits(TRUNCATED_XRECORD).collect();
                assert!(body.main.windows(expected.len()).any(|w| w == expected));
            }
            Self::Csac => assert!(body.main.ends_with(&payload), "private class tail"),
            Self::Registered => assert_eq!(body.main, payload),
            Self::Unknown => {
                assert_eq!(body.main, payload);
                assert!(!body.text.is_empty());
            }
            #[cfg(feature = "arch")]
            Self::Toolset => {
                assert_eq!(body.main, payload);
                assert!(!body.text.is_empty());
            }
        }
    }
}

struct ExistingFile(std::path::PathBuf);

impl ExistingFile {
    const CONTENT: &'static [u8] = b"file content from before the save";

    fn new() -> Self {
        use std::io::Write;
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "object-eed-{}-{}.dwg", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    let temp = Self(path);
                    file.write_all(Self::CONTENT).unwrap();
                    return temp;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("create test file: {e}"),
            }
        }
    }

    fn bytes(&self) -> Vec<u8> {
        std::fs::read(&self.0).expect("existing destination file")
    }
}

impl Drop for ExistingFile {
    fn drop(&mut self) {
        let _cleanup: std::io::Result<()> = std::fs::remove_file(&self.0);
    }
}

fn check_refusal(message: &str, h: Handle) {
    let text = message.to_ascii_lowercase();
    assert!(identifies_handle(message, h), "refusal must identify object {h}: {message}");
    assert!(
        (text.contains("extended data") || text.contains("xdata") || text.contains("eed"))
            && (text.contains("changed") || text.contains("modified") || text.contains("edited"))
            && (text.contains("cannot") || text.contains("can't") || text.contains("unable")
                || text.contains("not supported") || text.contains("unsupported"))
            && (text.contains("writ") || text.contains("encod")),
        "refusal must say changed extended data cannot be written: {message}",
    );
}

fn check_opaque_edit(
    kind: Opaque, source: Source, other: Handle, change: Change, way: Way, may_refuse: bool,
) {
    let h = source.handle;
    let sibling = DwgWriter::encode_records(&source.doc, [other]).unwrap().remove(&other)
        .expect("unchanged sibling before edit");
    let mut doc = source.doc.clone();
    let (name, expected) = change.apply(&mut doc, h, way);
    println!("{kind:?} {change:?}/{way:?} on {h}");
    let existing = ExistingFile::new();
    let result = DwgWriter::write_to_file(&existing.0, &doc);
    let mut single = DwgWriter::encode_records(&doc, [h, other]).expect("encode both records");
    assert_eq!(single.remove(&other).as_ref(), Some(&sibling), "unedited sibling record");
    match result {
        Ok(()) => {
            let output = existing.bytes();
            let out_doc = read(&output);
            let raw = file_record(&file_objects(&output), h);
            assert_eq!(raw.version, source.raw.version);
            let one = single.remove(&h).expect("file write succeeded; single record must exist");
            let other_apps = |raw: &RawRecord| {
                let changed = app(&out_doc, name).value();
                blocks(raw, h).into_iter().filter(|(a, _)| *a != changed).collect::<Vec<_>>()
            };
            let original_apps = other_apps(&source.raw);
            let original_body = opaque_body(&source.raw);
            for (route, record) in [(Route::File, &raw), (Route::Single, &one)] {
                check_values(record, &out_doc, h, name, expected.as_deref(), route);
                assert_eq!(other_apps(record), original_apps, "{route:?} lost other extended data on {h}");
                assert_eq!(opaque_body(record), original_body, "{route:?} lost payload or references on {h}");
            }
            kind.check_kind(&out_doc, h);
            assert_eq!(decoded(&out_doc, h, name), expected.as_deref());
            #[cfg(feature = "arch")]
            if matches!(kind, Opaque::Toolset) && raw.version == DxfVersion::AC1021 {
                toolset::check_writes_without_packing(&doc, h, name, expected.as_deref(), &original_body);
            }
        }
        Err(err) => {
            println!("File refused object {h}: {err}");
            assert!(may_refuse, "the ordinary writer must save this edit: {err}");
            assert_eq!(existing.bytes(), ExistingFile::CONTENT, "refusal changed an existing file");
            check_refusal(&err.to_string(), h);
            assert!(!single.contains_key(&h), "file refused; single record must omit {h}");
            refused_before_output(&doc, |output| {
                let written = Source::read(output, h);
                check_values(&written.raw, &written.doc, h, name, expected.as_deref(), Route::File);
            }, |error| check_refusal(error, h));
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Unchanged { None, UndoApi, UndoField, Other }

fn check_opaque_control(kind: Opaque, case: Unchanged) {
    // A toolset object with EED, even untouched, takes the ordinary writer.
    let (source, sibling) = opaque_source(kind, false);
    let h = source.handle;
    let mut doc = source.doc.clone();
    println!("{kind:?} unchanged control {case:?}");
    match case {
        Unchanged::None => {}
        Unchanged::UndoApi | Unchanged::UndoField => {
            let way = if matches!(case, Unchanged::UndoApi) { Way::Api } else { Way::Field };
            Change::AddUndo.apply(&mut doc, h, way);
        }
        Unchanged::Other => {
            register(&mut doc, NEW);
            let sibling = doc.get_entity_mut(sibling).unwrap();
            sibling.common_mut().extended_data.upsert_record(record(NEW, &ADDED));
        }
    }
    let output = save(&doc);
    let objects = file_objects(&output);
    let reread = read(&output);
    if matches!(case, Unchanged::Other) {
        let raw = file_record(&objects, sibling);
        check_values(&raw, &reread, sibling, NEW, Some(&ADDED), Route::File);
        let one = DwgWriter::encode_records(&doc, [sibling]).unwrap().remove(&sibling).unwrap();
        check_values(&one, &doc, sibling, NEW, Some(&ADDED), Route::Single);
    }
    kind.check_kind(&reread, h);
    check_verbatim(&file_record(&objects, h), &source.raw, h, Route::File);
    check_verbatim(
        &DwgWriter::encode_records(&doc, [h]).unwrap().remove(&h).unwrap(),
        &source.raw, h, Route::Single,
    );
}

macro_rules! opaque_edits {
    ($($name:ident => $change:ident, $way:ident, $seeded:literal, $may_refuse:literal;)*) => {
        $(#[test] fn $name() {
            let (source, other) = opaque_source(KIND, $seeded);
            check_opaque_edit(KIND, source, other, Change::$change, Way::$way, $may_refuse);
        })*
    }
}

macro_rules! opaque_tests {
    ($module:ident, $kind:ident) => {
        mod $module {
            use super::*;
            const KIND: Opaque = Opaque::$kind;
            opaque_controls!();
            opaque_edits! {
                add_api => New, Api, true, true;
                add_field => New, Field, true, true;
                add_first_api => New, Api, false, true;
                add_first_field => New, Field, false, true;
                edit_api => Item, Api, true, true;
                edit_field => Item, Field, true, true;
                remove_api => Remove, Api, true, true;
                control_values_only_removed => ValuesOnly, Field, true, true;
            }
        }
    }
}

macro_rules! opaque_controls {
    () => {
        #[test] fn control_untouched() { check_opaque_control(KIND, Unchanged::None); }
        #[test] fn control_add_undo_api() { check_opaque_control(KIND, Unchanged::UndoApi); }
        #[test] fn control_add_undo_field() { check_opaque_control(KIND, Unchanged::UndoField); }
        #[test] fn control_other_record_changed() { check_opaque_control(KIND, Unchanged::Other); }
    }
}

opaque_tests!(incomplete_xrecord, IncompleteXRecord);
opaque_tests!(document_options, Csac);
opaque_tests!(registered_class, Registered);
opaque_tests!(unknown_object, Unknown);

#[test]
fn added_opaque_object_saves_data_or_refuses_by_name() {
    let (old, sibling) = opaque_source(Opaque::Unknown, false);
    let mut doc = old.doc;
    let h = doc.allocate_handle();
    let extension = doc.allocate_handle();
    add_dictionary(&mut doc, extension, h);
    doc.named_objects_dictionary_mut().unwrap().add_entry("Added opaque object", h);
    let name = "TEST_OPAQUE_OBJECT";
    let code = doc.classes.get_by_name(name).unwrap().class_number;
    let raw = class_record(&doc, code, h, extension, sibling, false, |w| {
        w.write_bytes(PAYLOAD);
        w.write_variable_text("opaque class text");
    });
    opaque_carrier(&mut doc, h, name, &raw);
    check_verbatim(&file_record(&file_objects(&save(&doc)), h), &raw, h, Route::File);
    check_opaque_edit(Opaque::Unknown, Source { doc, raw, handle: h }, sibling, Change::New, Way::Api, true);
}

fn added_read_object(kind: Opaque) {
    let (source, _) = opaque_source(kind, false);
    let h = source.handle;
    let body = opaque_body(&source.raw);
    let mut doc = CadDocument::with_version(source.raw.version);
    let sibling = sample_line(&mut doc);
    assert_eq!(doc.allocate_handle(), h);
    let extension = doc.allocate_handle();
    let reference = doc.allocate_handle();
    let root = doc.header.named_objects_dict_handle;
    assert_eq!(body.owner, root.value());
    assert_eq!(body.dictionary, Some(extension.value()));
    assert_eq!(body.references, [(reference.value(), DwgReferenceType::HardPointer)]);
    add_dictionary(&mut doc, extension, h);
    add_dictionary(&mut doc, reference, root);
    let dictionary = doc.named_objects_dictionary_mut().unwrap();
    dictionary.add_entry("Test object", h);
    dictionary.add_entry("Test reference", reference);
    register(&mut doc, ORIGINAL);
    doc.classes = source.doc.classes;
    doc.objects.insert(h, source.doc.objects[&h].clone());
    check_verbatim(&file_record(&file_objects(&save(&doc)), h), &source.raw, h, Route::File);
    check_opaque_edit(kind, Source { doc, raw: source.raw, handle: h }, sibling, Change::New, Way::Api, true);
}

#[test]
fn added_incomplete_xrecord_saves_data_or_refuses_by_name() {
    added_read_object(Opaque::IncompleteXRecord);
}

#[test]
fn added_document_options_saves_data_or_refuses_by_name() {
    added_read_object(Opaque::Csac);
}

#[test]
fn added_registered_class_saves_data_or_refuses_by_name() {
    added_read_object(Opaque::Registered);
}

#[cfg(feature = "arch")]
mod toolset {
    use super::*;
    const KIND: Opaque = Opaque::Toolset;
    opaque_controls!();
    opaque_edits! {
        add_first_api => New, Api, false, true;
        add_first_field => New, Field, false, true;
        control_add_after_reading_eed_api => New, Api, true, false;
        control_add_after_reading_eed_field => New, Field, true, false;
        control_edit_api => Item, Api, true, false;
        control_edit_field => Item, Field, true, false;
        control_remove_api => Remove, Api, true, false;
        control_values_only_removed => ValuesOnly, Field, true, false;
        control_empty_field => Empty, Field, true, false;
    }

    #[test]
    fn empty_api_is_refused() {
        let (mut source, _) = opaque_source(KIND, true);
        let h = source.handle;
        Change::Empty.apply(&mut source.doc, h, Way::Api);
        refused_before_output(&source.doc, |output| {
            let saved = Source::read(output, h);
            check_values(&saved.raw, &saved.doc, h, ORIGINAL, None, Route::File);
            assert_eq!(opaque_body(&saved.raw), opaque_body(&source.raw));
        }, |error| check_note_reason(error, h, ORIGINAL, NoteReason::Unencodable));
    }

    #[test]
    fn empty_api_single_omits_toolset_object() {
        let (mut source, sibling) = opaque_source(KIND, true);
        let h = source.handle;
        let healthy = companion_record(&source.doc, sibling);
        Change::Empty.apply(&mut source.doc, h, Way::Api);
        single_omits_only(&source.doc, h, sibling, &healthy);
    }

    #[test]
    fn control_edited_toolset_writes_without_packing() {
        let (Source { mut doc, handle: h, raw }, _) =
            opaque_source_at(KIND, true, DxfVersion::AC1021);
        let body = opaque_body(&raw);
        let (name, values) = Change::Item.apply(&mut doc, h, Way::Api);
        check_writes_without_packing(&doc, h, name, values.as_deref(), &body);
    }

    #[test]
    fn first_toolset_addition_without_packing() {
        let (source, sibling) = opaque_source_at(KIND, false, DxfVersion::AC1021);
        assert!(blocks(&source.raw, source.handle).is_empty(), "source has no EED");
        check_opaque_edit(KIND, source, sibling, Change::New, Way::Api, true);
    }

    pub(super) fn check_writes_without_packing(
        doc: &CadDocument, h: Handle, name: &str, values: Option<&[XDataValue]>, body: &OpaqueBody,
    ) {
        let path = ExistingFile::new();
        let mut stream = Cursor::new(Vec::new());
        DwgWriter::write_to_file_no_lz77(&path.0, doc).expect("write edited toolset object to file");
        DwgWriter::write_to_writer_no_lz77(&mut stream, doc).expect("write edited toolset object to stream");
        for (route, bytes) in [("path", path.bytes()), ("stream", stream.into_inner())] {
            println!("uncompressed {route}: toolset object {h}");
            let out = Source::read(&bytes, h);
            assert_eq!(out.raw.version, DxfVersion::AC1021);
            KIND.check_kind(&out.doc, h);
            check_values(&out.raw, &out.doc, h, name, values, Route::File);
            assert_eq!(&opaque_body(&out.raw), body, "{route}: toolset content and references");
        }
    }

    #[cfg(feature = "serde")]
    fn add_first_after_serde(way: Way) {
        let (mut source, other) = opaque_source(KIND, false);
        let serialized = serde_json::to_vec(&source.doc).expect("serialize read drawing");
        source.doc = serde_json::from_slice(&serialized).expect("deserialize drawing");
        KIND.check_kind(&source.doc, source.handle);
        check_verbatim(
            &file_record(&file_objects(&save(&source.doc)), source.handle),
            &source.raw, source.handle, Route::File,
        );
        check_opaque_edit(KIND, source, other, Change::New, way, true);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn add_first_after_serde_api() { add_first_after_serde(Way::Api); }

    #[cfg(feature = "serde")]
    #[test]
    fn add_first_after_serde_field() { add_first_after_serde(Way::Field); }
}

#[derive(Clone, Copy, Debug)]
enum Ordinary { Layer, Dictionary, Entity }

fn ordinary_control(kind: Ordinary) {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let h = match kind {
        Ordinary::Layer => doc.layers.get("0").unwrap().handle,
        Ordinary::Dictionary => {
            let h = doc.allocate_handle();
            let root = doc.header.named_objects_dict_handle;
            add_dictionary(&mut doc, h, root);
            doc.named_objects_dictionary_mut().unwrap().add_entry("Test dictionary", h);
            h
        }
        Ordinary::Entity => sample_line(&mut doc),
    };
    register(&mut doc, ORIGINAL);
    match kind {
        Ordinary::Entity => doc.get_entity_mut(h).unwrap().common_mut().extended_data.upsert_record(record(ORIGINAL, &OLD)),
        _ => put(&mut doc, h, ORIGINAL, &OLD, Way::Api),
    }
    let source = Source::read(&save(&doc), h);
    check_values(&source.raw, &source.doc, h, ORIGINAL, Some(&OLD), Route::File);
    let ways = if matches!(kind, Ordinary::Entity) { &[Way::Field][..] } else { &[Way::Api, Way::Field][..] };
    for &way in ways {
        for change in [Change::Existing, Change::New, Change::Replace, Change::Item, Change::DropItem, Change::Remove, Change::ValuesOnly, Change::Restore] {
            if !matches!(kind, Ordinary::Entity) && matches!((change, way),
                (Change::Remove, Way::Field) | (Change::ValuesOnly, Way::Api))
            {
                continue;
            }
            let mut doc = source.doc.clone();
            println!("ordinary control {kind:?} {change:?}/{way:?}");
            let (name, expected) = match kind {
                Ordinary::Entity => change_entity(&mut doc, h, change),
                _ => change.apply(&mut doc, h, way),
            };
            let (raw, reread) = source.write(&doc, Route::File);
            let out = reread.unwrap();
            check_values(&raw, &out, h, name, expected.as_deref(), Route::File);
            let saved = match kind {
                Ordinary::Entity => out.get_entity(h).unwrap().common().extended_data.get_record(name).map(|r| r.values.as_slice()),
                _ => decoded(&out, h, name),
            };
            assert_eq!(saved, expected.as_deref());
        }
    }
}

fn change_entity(doc: &mut CadDocument, h: Handle, change: Change) -> (&'static str, Option<Vec<XDataValue>>) {
    let (name, values) = change.requested(doc);
    let id = app(doc, name).value();
    let eed = &mut doc.get_entity_mut(h).unwrap().common_mut().extended_data;
    match change {
        Change::Remove => {
            assert!(eed.remove_record(name).is_some());
            eed.raw_dwg_eed.retain(|(a, _)| *a != id);
        }
        Change::ValuesOnly => { assert!(eed.remove_record(name).is_some()); }
        Change::Restore => {
            eed.upsert_record(record(name, &ADDED));
            eed.upsert_record(record(name, &OLD));
        }
        _ => eed.upsert_record(record(name, values.as_ref().unwrap())),
    }
    (name, if matches!(change, Change::ValuesOnly | Change::Restore) { Some(OLD.to_vec()) } else { values })
}

#[test] fn control_layer_writes_changed_eed() { ordinary_control(Ordinary::Layer); }
#[test] fn control_dictionary_writes_changed_eed() { ordinary_control(Ordinary::Dictionary); }
#[test] fn control_entity_writes_changed_eed() { ordinary_control(Ordinary::Entity); }

fn identifies_handle(message: &str, h: Handle) -> bool {
    let hex = format!("{:x}", h.value());
    let decimal = h.value().to_string();
    message.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| word == hex || word == decimal || word.strip_prefix("0x") == Some(hex.as_str()))
}

// Use each public file/stream route on the same drawing. Only the ordinary
// writer's output can be read as the original version; the uncompressed
// entry points use an AC1021 container.
fn refused_before_output(
    doc: &CadDocument,
    describe_success: impl FnOnce(&[u8]),
    check_error: impl Fn(&str),
) {
    refused_by_routes(doc, true, describe_success, check_error);
}

fn refused_by_routes(
    doc: &CadDocument,
    uncompressed: bool,
    describe_success: impl FnOnce(&[u8]),
    check_error: impl Fn(&str),
) {
    let plain = DwgWriter::write_to_vec(doc);
    let path = ExistingFile::new();
    let absent = ExistingFile::new();
    std::fs::remove_file(&absent.0).unwrap();
    let file = DwgWriter::write_to_file(&path.0, doc);
    let missing_file = DwgWriter::write_to_file(&absent.0, doc);
    let mut stream = Cursor::new(Vec::new());
    let streamed = DwgWriter::write_to_writer(&mut stream, doc);
    let unpacked = uncompressed.then(|| {
        let path = ExistingFile::new();
        let absent = ExistingFile::new();
        std::fs::remove_file(&absent.0).unwrap();
        let file = DwgWriter::write_to_file_no_lz77(&path.0, doc);
        let missing_file = DwgWriter::write_to_file_no_lz77(&absent.0, doc);
        let mut stream = Cursor::new(Vec::new());
        let streamed = DwgWriter::write_to_writer_no_lz77(&mut stream, doc);
        (file, missing_file, streamed, path, absent, stream)
    });
    println!(
        "ordinary vec={}, file={file:?}, absent file={missing_file:?}, stream={streamed:?}",
        plain.as_ref().map_or_else(|error| error.to_string(), |bytes| format!("wrote {} bytes", bytes.len())),
    );
    match plain {
        Ok(bytes) => {
            describe_success(&bytes);
            panic!("ordinary DWG write succeeded instead of refusing the edit");
        }
        Err(error) => check_error(&error.to_string()),
    }
    for (route, result) in [
        ("ordinary file", file), ("ordinary new file", missing_file), ("ordinary stream", streamed),
    ] {
        let error = result.expect_err(route);
        check_error(&error.to_string());
    }
    assert_eq!(path.bytes(), ExistingFile::CONTENT, "refusal changed existing ordinary file");
    assert!(!absent.0.exists(), "refusal created an ordinary file");
    assert!(stream.get_ref().is_empty(), "ordinary stream was written before refusal");
    if let Some((file, missing_file, streamed, path, absent, stream)) = unpacked {
        for (route, result) in [
            ("uncompressed file", file), ("uncompressed new file", missing_file),
            ("uncompressed stream", streamed),
        ] {
            check_error(&result.expect_err(route).to_string());
        }
        assert_eq!(path.bytes(), ExistingFile::CONTENT, "refusal changed existing uncompressed file");
        assert!(!absent.0.exists(), "refusal created an uncompressed file");
        assert!(stream.get_ref().is_empty(), "uncompressed stream was written before refusal");
    }
}

#[derive(Clone, Copy)]
enum NoteReason { Register, Native, Unencodable, OldFormat }

fn check_note_reason(message: &str, h: Handle, name: &str, reason: NoteReason) {
    let text = message.to_ascii_lowercase();
    assert!(identifies_handle(message, h), "refusal must identify {h}: {message}");
    assert!(text.contains(&name.to_ascii_lowercase()), "refusal must identify {name}: {message}");
    let explains = match reason {
        NoteReason::Register => text.contains("regist"),
        NoteReason::Native => text.contains("on the object") || text.contains("on the field")
            || text.contains("field itself") || text.contains("edit the field")
            || (text.contains("own") && text.contains("data")),
        NoteReason::Unencodable => text.contains("empty") || text.contains("no value")
            || text.contains("no encodable value") || text.contains("cannot hold"),
        NoteReason::OldFormat => explains_old_format(&text),
    };
    assert!(explains, "refusal must explain why the record will not be written: {message}");
}

fn explains_old_format(text: &str) -> bool {
    let reason = text.strip_prefix("invalid file format:").unwrap_or(text);
    ["ac1009", "r12", "release 12", "format", "version"].iter().any(|word| reason.contains(*word))
        && ["extended data", "xdata", "eed"].iter().any(|word| reason.contains(*word))
        && ["no extended data", "no object extended data", "cannot", "can't", "does not", "not support",
            "doesn't", "unsupported", "no representation"].iter().any(|word| reason.contains(*word))
}

#[test]
fn control_oldest_format_reason_is_independent_of_error_wrapper() {
    assert!(!explains_old_format("invalid file format: writes no extended data under that handle"));
    assert!(explains_old_format("invalid file format: ac1009 cannot store object extended data"));
    assert!(explains_old_format("object xdata is unsupported in the output version"));
    assert!(explains_old_format("release 12 does not write extended data on tables"));
    check_note_reason(
        "DWG Release 12 has no object extended data for handle 0x10, application TEST_ORIGINAL_EED.",
        Handle::from(0x10), ORIGINAL, NoteReason::OldFormat,
    );
}

fn companion_record(doc: &CadDocument, sibling: Handle) -> RawRecord {
    let healthy = DwgWriter::encode_records(doc, [sibling]).unwrap().remove(&sibling)
        .expect("healthy single record before any conflicting note");
    blocks(&healthy, sibling);
    healthy
}

fn single_omits_only(doc: &CadDocument, offender: Handle, sibling: Handle, healthy: &RawRecord) {
    let mut records = DwgWriter::encode_records(doc, [offender, sibling]).expect("answer both records");
    assert_eq!(records.remove(&sibling).as_ref(), Some(healthy), "healthy companion record");
    assert!(!records.contains_key(&offender), "single record writer returned refused object {offender}");
}

mod object_api_targets {
    use super::*;
    use acadrust::entities::{AttributeDefinition, AttributeEntity, Insert, PolyfaceMesh, Solid3D};
    use acadrust::io::dwg::dwg_stream_readers::object_reader::common::{
        OBJ_ATTRIB, OBJ_BLOCK, OBJ_LINE, OBJ_SEQEND, OBJ_VERTEX_PFACE, OBJ_VERTEX_PFACE_FACE,
    };
    use acadrust::objects::{
        DataObject, DataObjectData, Field, LayerIndex, SolidHistoryBox, SolidHistoryNodeBase,
        SolidHistoryOperation, SpatialIndex, VisualStyle,
    };
    use acadrust::tables::BlockRecord;
    use acadrust::types::Vector3;

    const BLOCK: &str = "Extended data test block";
    const FIXTURES: &[&[u8]] = &[
        include_bytes!("fixtures/associative/dimassoc-perpendicular.dwg"),
        include_bytes!("fixtures/associative/r2010-v2-inline-group.dwg"),
        include_bytes!("fixtures/dynamic-blocks/constraints.dwg"),
        include_bytes!("fixtures/dynamic-blocks/lookup.dwg"),
        include_bytes!("fixtures/dynamic-blocks/point.dwg"),
        include_bytes!("fixtures/dynamic-blocks/polar.dwg"),
        include_bytes!("fixtures/dynamic-blocks/xy.dwg"),
    ];

    #[derive(Clone, Copy, Debug)]
    enum Target { Line, Attribute, Corner, Face, Seqend, Block, Missing, Null, SpatialIndex, LayerIndex }

    fn add_block(doc: &mut CadDocument) -> (Handle, Handle) {
        let mut block = BlockRecord::new(BLOCK);
        block.handle = doc.allocate_handle();
        block.block_entity_handle = doc.allocate_handle();
        block.block_end_handle = doc.allocate_handle();
        let result = (block.handle, block.block_entity_handle);
        doc.block_records.add(block).unwrap();
        let mut definition = AttributeDefinition::new("TEST_TAG".into(), "Test attribute".into(), String::new());
        definition.common.owner_handle = result.0;
        doc.add_entity(EntityType::AttributeDefinition(Box::new(definition))).unwrap();
        result
    }

    fn insert(doc: &mut CadDocument, end: Option<Handle>) -> (Handle, Handle) {
        let mut insert = Insert::new(BLOCK, Vector3::ZERO);
        let mut attribute = AttributeEntity::new("TEST_TAG".into(), "example".into());
        attribute.common.handle = doc.allocate_handle();
        let h = attribute.common.handle;
        insert.attributes.push(attribute);
        insert.seqend_handle = end;
        (doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap(), h)
    }

    fn make(target: Target) -> (CadDocument, Handle) {
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        let nearby = sample_line(&mut doc);
        let (h, kind, parent) = match target {
            Target::Line => (nearby, Some(OBJ_LINE), None),
            Target::Attribute => {
                add_block(&mut doc);
                let (owner, h) = insert(&mut doc, None);
                (h, Some(OBJ_ATTRIB), Some(owner))
            }
            Target::Corner | Target::Face | Target::Seqend => {
                let mut mesh = PolyfaceMesh::new();
                mesh.add_vertex_xyz(0.0, 0.0, 0.0);
                mesh.add_vertex_xyz(2.0, 0.0, 3.0);
                mesh.add_vertex_xyz(0.0, 4.0, 5.0);
                mesh.add_triangle(1, 2, 3);
                let h = doc.allocate_handle();
                let kind = match target {
                    Target::Corner => { mesh.vertices[0].common.handle = h; OBJ_VERTEX_PFACE }
                    Target::Face => { mesh.faces[0].common.handle = h; OBJ_VERTEX_PFACE_FACE }
                    Target::Seqend => { mesh.seqend_handle = Some(h); OBJ_SEQEND }
                    _ => panic!("expected a mesh corner, face, or end marker, got {target:?}"),
                };
                let owner = doc.add_entity(EntityType::PolyfaceMesh(Box::new(mesh))).unwrap();
                (h, Some(kind), Some(owner))
            }
            Target::Block => {
                let (owner, begin) = add_block(&mut doc);
                (begin, Some(OBJ_BLOCK), Some(owner))
            }
            Target::Missing => (doc.allocate_handle(), None, None),
            Target::Null => (Handle::NULL, None, None),
            Target::SpatialIndex | Target::LayerIndex => {
                let h = doc.allocate_handle();
                let owner = doc.header.model_space_block_handle;
                let object = match target {
                    Target::SpatialIndex => ObjectType::ClassObject(ClassObject {
                        handle: h, owner, data: ClassObjectData::SpatialIndex(SpatialIndex::default()),
                        ..Default::default()
                    }),
                    Target::LayerIndex => ObjectType::DataObject(DataObject {
                        handle: h, owner, data: DataObjectData::LayerIndex(LayerIndex::default()),
                        ..Default::default()
                    }),
                    _ => panic!("expected a spatial or layer index, got {target:?}"),
                };
                doc.objects.insert(h, object);
                (h, None, None)
            }
        };
        register(&mut doc, ORIGINAL);
        let bytes = save(&doc);
        let objects = file_objects(&bytes);
        match kind {
            Some(kind) => {
                let source = read(&bytes);
                let raw = file_record(&objects, h);
                let (objects, code, mut bits) = record_reader(&raw);
                assert_eq!(code, kind, "{target:?} has the intended DWG record");
                let common = objects.read_common_entity_data(&mut bits, code);
                bits.check_error().expect("target entity preamble");
                assert_eq!(common.common.handle, h.value());
                assert!(common.common.eed_raw.is_empty());
                if let Some(parent) = parent {
                    assert_eq!(common.owner_handle, parent.value(), "{target:?} owner");
                }
                match target {
                    Target::Line => assert!(matches!(source.get_entity(h), Some(EntityType::Line(_)))),
                    Target::Attribute => {
                        let Some(EntityType::Insert(i)) = source.get_entity(parent.unwrap()) else {
                            panic!("attribute INSERT not read");
                        };
                        assert_eq!(i.attributes[0].common.handle, h);
                    }
                    Target::Corner | Target::Face | Target::Seqend => {
                        let Some(EntityType::PolyfaceMesh(mesh)) = source.get_entity(parent.unwrap()) else {
                            panic!("polyface mesh not read");
                        };
                        let nested = match target {
                            Target::Corner => mesh.vertices[0].common.handle,
                            Target::Face => mesh.faces[0].common.handle,
                            _ => mesh.seqend_handle.unwrap(),
                        };
                        assert_eq!(nested, h, "{target:?} read under its stored handle");
                    }
                    Target::Block => assert_eq!(source.block_records.get(BLOCK).unwrap().block_entity_handle, h),
                    _ => panic!("no entity record expected for {target:?} at {h}"),
                }
                println!("{target:?} {h}: verified indexed entity type {code} and owner {:#X}", common.owner_handle);
                (source, h)
            }
            None => {
                assert!(objects.offset_for(h.value()).is_none(), "{target:?} must not be emitted");
                println!("{target:?} {h}: no record in the file");
                (doc, h)
            }
        }
    }

    fn bad_target_error(message: &str, h: Handle, name: &str, line: bool) {
        let lower = message.to_ascii_lowercase();
        assert!(identifies_handle(message, h), "refusal must identify the handle {h}: {message}");
        assert!(lower.contains(&name.to_ascii_lowercase()), "refusal must identify application {name}: {message}");
        assert!(
            (lower.contains("extended data") || lower.contains("xdata") || lower.contains("eed"))
                && ["writ", "sav", "encod", "serializ", "represent"].iter().any(|word| lower.contains(*word)),
            "refusal must explain that no object extended data can be written there: {message}",
        );
        if line {
            assert!(
                lower.contains("entity")
                    && (lower.contains("own") || lower.contains("direct") || lower.contains("entitycommon")
                        || lower.contains("extended_data") || lower.contains("itself")),
                "refusal must explain where entity extended data belongs: {message}",
            );
        }
    }

    fn show_absence(output: &[u8], h: Handle, name: &str, indexed: bool) {
        let objects = file_objects(output);
        match objects.offset_for(h.value()) {
            Some(_) => {
                assert!(indexed, "save unexpectedly wrote an omitted object at {h}");
                let doc = read(output);
                check_values(&file_record(&objects, h), &doc, h, name, None, Route::File);
            }
            None => assert!(!indexed, "save unexpectedly dropped the entity record at {h}"),
        }
        println!("file index: {h} present={indexed}, object application {name} absent");
    }

    fn refuse(doc: &CadDocument, h: Handle, name: &str, indexed: bool, line: bool) {
        assert_eq!(decoded(doc, h, name), Some(ADDED.as_slice()), "caller record is in the document");
        refused_before_output(
            doc,
            |output| show_absence(output, h, name, indexed),
            |error| bad_target_error(error, h, name, line),
        );
    }

    fn check(target: Target) {
        let (mut doc, h) = make(target);
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        let indexed = !matches!(target, Target::Missing | Target::Null | Target::SpatialIndex | Target::LayerIndex);
        refuse(&doc, h, ORIGINAL, indexed, matches!(target, Target::Line));
    }

    macro_rules! bad_targets {
        ($($test:ident => $kind:ident),*) => {
            $(#[test] fn $test() { check(Target::$kind); })*
        };
    }

    bad_targets! {
        model_entity => Line,
        insert_attribute => Attribute,
        polyface_corner => Corner,
        polyface_face => Face,
        polyface_end_marker => Seqend,
        block_begin => Block,
        absent_handle => Missing,
        null_handle => Null,
        omitted_spatial_index => SpatialIndex,
        omitted_layer_index => LayerIndex
    }

    #[test]
    fn model_entity_in_read_fixture() {
        let mut doc = read(FIXTURES[0]);
        let h = doc.entities_in_block("*Model_Space").find(|e| matches!(e, EntityType::Line(_)))
            .expect("fixture model-space LINE").common().handle;
        register(&mut doc, ORIGINAL);
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        refuse(&doc, h, ORIGINAL, true, true);
    }

    fn folded_source() -> (CadDocument, Handle, Handle, Handle) {
        let mut doc = CadDocument::with_version(DxfVersion::AC1018);
        let solid = doc.add_entity(EntityType::Solid3D(Box::new(Solid3D::new()))).unwrap();
        let history = doc.create_solid_history(solid, SolidHistoryOperation::Box(Box::new(SolidHistoryBox {
            base: SolidHistoryNodeBase::new(1),
            length: 2.0, width: 3.0, height: 4.0, ..Default::default()
        }))).unwrap().root;
        let Some(EntityType::Solid3D(s)) = doc.get_entity_mut(solid) else { panic!("solid not found"); };
        s.history_handle = None;
        let dictionary = doc.ensure_extension_dictionary(solid);
        let mut record = XRecord::new();
        record.handle = doc.allocate_handle();
        let h = record.handle;
        record.owner = dictionary;
        record.add_string(102, "ACAD_SOLID_HIST");
        record.add_handle(360, history);
        doc.objects.insert(h, ObjectType::XRecord(record));
        let Some(ObjectType::Dictionary(d)) = doc.objects.get_mut(&dictionary) else {
            panic!("solid extension dictionary not found");
        };
        d.add_entry("ACAD_XREC_ROUNDTRIP", h);
        register(&mut doc, ORIGINAL);
        let early = save(&doc);
        file_record(&file_objects(&early), h);
        assert!(matches!(read(&early).objects[&h], ObjectType::XRecord(_)));
        (doc, solid, history, h)
    }

    #[test]
    fn folded_history_record() {
        let (mut doc, solid, history, record) = folded_source();
        doc.version = DxfVersion::AC1032;
        let before = save(&doc);
        let objects = file_objects(&before);
        assert!(objects.offset_for(record.value()).is_none(), "ordinary preparation folds the record");
        assert!(matches!(read(&before).get_entity(solid), Some(EntityType::Solid3D(s)) if s.history_handle == Some(history)));
        put(&mut doc, record, ORIGINAL, &ADDED, Way::Api);
        refused_before_output(
            &doc,
            |output| {
                show_absence(output, record, ORIGINAL, false);
                assert!(matches!(read(output).get_entity(solid), Some(EntityType::Solid3D(s)) if s.history_handle == Some(history)));
            },
            |error| bad_target_error(error, record, ORIGINAL, false),
        );
    }

    #[test]
    fn single_omits_folded_history_record() {
        let (mut doc, _, _, h) = folded_source();
        doc.version = DxfVersion::AC1032;
        let sibling = sample_line(&mut doc);
        assert!(file_objects(&save(&doc)).offset_for(h.value()).is_none());
        let healthy = companion_record(&doc, sibling);
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        single_omits_only(&doc, h, sibling, &healthy);
    }

    #[test]
    fn control_history_record_saved_in_earlier_format() {
        let (mut doc, _, _, h) = folded_source();
        let sibling = sample_line(&mut doc);
        let healthy = companion_record(&doc, sibling);
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        let records = DwgWriter::encode_records(&doc, [h, sibling]).expect("encode retained records");
        assert_eq!(records.get(&sibling), Some(&healthy), "healthy companion record");
        check_values(&records[&h], &doc, h, ORIGINAL, Some(&ADDED), Route::Single);
        let output = save(&doc);
        let out = Source::read(&output, h);
        assert_eq!(out.doc.version, DxfVersion::AC1018);
        check_values(&out.raw, &out.doc, h, ORIGINAL, Some(&ADDED), Route::File);
        assert_eq!(decoded(&out.doc, h, ORIGINAL), Some(ADDED.as_slice()));
    }

    fn partly_removed() -> (CadDocument, Handle) {
        let (mut doc, h) = make(Target::Line);
        register(&mut doc, OTHER);
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        put(&mut doc, h, OTHER, &ADDED, Way::Api);
        remove(&mut doc, h, &ORIGINAL.to_ascii_lowercase(), Way::Api);
        assert!(decoded(&doc, h, ORIGINAL).is_none());
        (doc, h)
    }

    #[test]
    fn remaining_application_still_refused() {
        let (doc, h) = partly_removed();
        refused_before_output(
            &doc,
            |output| show_absence(output, h, OTHER, true),
            |error| {
                bad_target_error(error, h, OTHER, true);
                assert!(!error.to_ascii_uppercase().contains(ORIGINAL), "removed app in refusal: {error}");
            },
        );
    }

    #[test]
    fn control_removing_both_applications_allows_save() {
        let (mut doc, h) = partly_removed();
        remove(&mut doc, h, OTHER, Way::Api);
        let output = save(&doc);
        show_absence(&output, h, ORIGINAL, true);
        show_absence(&output, h, OTHER, true);
    }

    #[test]
    fn clone_retains_refusal() {
        let (mut doc, h) = make(Target::Line);
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        refuse(&doc.clone(), h, ORIGINAL, true, true);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn serde_retains_refusal() {
        let (mut doc, h) = make(Target::Line);
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        let restored: CadDocument = serde_json::from_slice(&serde_json::to_vec(&doc).unwrap()).unwrap();
        refuse(&restored, h, ORIGINAL, true, true);
    }

    #[test]
    fn single_record_omits_only_the_refused_entity() {
        let (mut doc, h) = make(Target::Line);
        let other = doc.add_entity(EntityType::Line(Line::from_coords(3.0, 4.0, 5.0, 19.0, 0.0, 0.0))).unwrap();
        let before = DwgWriter::encode_records(&doc, [other]).unwrap().remove(&other).unwrap();
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        let records = DwgWriter::encode_records(&doc, [h, other]).expect("answer both record requests");
        assert_eq!(records.get(&other), Some(&before), "unchanged LINE single record");
        if let Some(old) = records.get(&h) {
            check_values(old, &doc, h, ORIGINAL, None, Route::Single);
        }
        assert!(!records.contains_key(&h), "single encode returned the refused handle {h}");
    }

    fn old_table_styles() -> (CadDocument, Handle, Handle) {
        let mut doc = CadDocument::with_version(DxfVersion::AC1015);
        register(&mut doc, ORIGINAL);
        register_class(&mut doc, "TABLESTYLE", "AcDbTableStyle");
        let root = doc.header.named_objects_dict_handle;
        let styles = doc.named_objects_dictionary_mut().unwrap().get("ACAD_TABLESTYLE").unwrap();
        let ObjectType::Dictionary(styles) = &doc.objects[&styles] else { panic!("table style dictionary"); };
        let dropped = styles.get("Standard").expect("default table style");
        assert!(matches!(doc.objects[&dropped], ObjectType::TableStyle(_)));
        let kept = doc.allocate_handle();
        let mut style = acadrust::objects::TableStyle::new("Retained style");
        style.handle = kept;
        style.owner_handle = root;
        doc.objects.insert(kept, ObjectType::TableStyle(Box::new(style)));
        doc.named_objects_dictionary_mut().unwrap().add_entry("Retained style", kept);
        (doc, dropped, kept)
    }

    #[test]
    fn late_preparation_refuses_removed_table_style() {
        let (mut doc, dropped, kept) = old_table_styles();
        let before = save(&doc);
        let objects = file_objects(&before);
        assert!(objects.offset_for(dropped.value()).is_none(), "old-format preparation removes the default style");
        file_record(&objects, kept);
        put(&mut doc, kept, ORIGINAL, &GUARD, Way::Api);
        put(&mut doc, dropped, ORIGINAL, &ADDED, Way::Api);
        refused_by_routes(&doc, false, |output| {
            let objects = file_objects(output);
            assert!(objects.offset_for(dropped.value()).is_none(), "ordinary save omitted the noted style");
            let back = read(output);
            check_values(&file_record(&objects, kept), &back, kept, ORIGINAL, Some(&GUARD), Route::File);
        }, |error| bad_target_error(error, dropped, ORIGINAL, false));
    }

    #[test]
    fn control_late_preparation_keeps_other_table_style() {
        let (mut doc, dropped, kept) = old_table_styles();
        put(&mut doc, kept, ORIGINAL, &GUARD, Way::Api);
        let output = save(&doc);
        let objects = file_objects(&output);
        assert!(objects.offset_for(dropped.value()).is_none());
        check_values(&file_record(&objects, kept), &read(&output), kept, ORIGINAL, Some(&GUARD), Route::File);
    }

    #[test]
    fn control_uncompressed_save_keeps_style_ordinary_preparation_drops() {
        let (mut doc, dropped, _) = old_table_styles();
        assert!(file_objects(&save(&doc)).offset_for(dropped.value()).is_none());
        put(&mut doc, dropped, ORIGINAL, &ADDED, Way::Api);
        let mut stream = Cursor::new(Vec::new());
        DwgWriter::write_to_writer_no_lz77(&mut stream, &doc)
            .expect("uncompressed write does not remove this table style");
        assert!(stream.get_ref().starts_with(b"AC1015"), "uncompressed output");
    }

    #[test]
    fn single_omits_late_removed_table_style() {
        let (mut doc, dropped, kept) = old_table_styles();
        let sibling = sample_line(&mut doc);
        let healthy = companion_record(&doc, sibling);
        put(&mut doc, kept, ORIGINAL, &GUARD, Way::Api);
        put(&mut doc, dropped, ORIGINAL, &ADDED, Way::Api);
        single_omits_only(&doc, dropped, sibling, &healthy);
        let records = DwgWriter::encode_records(&doc, [kept]).expect("encode retained table style");
        check_values(&records[&kept], &doc, kept, ORIGINAL, Some(&GUARD), Route::Single);
    }

    // AC1009 and the second preparation are specific to the ordinary writer.
    // The AC21 diagnostic routes have their own success and refusal cases.
    fn oldest_format(missing: bool) {
        let mut doc = CadDocument::with_version(DxfVersion::AC1009);
        register(&mut doc, ORIGINAL);
        let h = if missing { doc.allocate_handle() } else { doc.layers.get("0").unwrap().handle };
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        refused_by_routes(&doc, false, |output| {
            assert!(output.starts_with(b"AC1009"));
            let back = read(output);
            let layer = back.layers.get("0").unwrap().handle;
            assert!(decoded(&back, layer, ORIGINAL).is_none());
            assert!(decoded(&back, h, ORIGINAL).is_none());
            println!("AC1009 wrote no object extended data for {h}");
        }, |error| check_note_reason(error, h, ORIGINAL, NoteReason::OldFormat));
    }

    #[test] fn oldest_format_refuses_layer_note() { oldest_format(false); }
    #[test] fn oldest_format_refuses_missing_handle_note() { oldest_format(true); }

    #[test]
    fn control_oldest_format_ignores_removed_owner() {
        let mut doc = CadDocument::with_version(DxfVersion::AC1009);
        register(&mut doc, ORIGINAL);
        let mut layer = acadrust::tables::Layer::new("Discarded");
        layer.handle = doc.allocate_handle();
        let h = layer.handle;
        doc.layers.add(layer).unwrap();
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        assert!(doc.layers.remove("Discarded").is_some());
        assert_eq!(decoded(&doc, h, ORIGINAL), Some(ADDED.as_slice()));
        let output = save(&doc);
        assert!(output.starts_with(b"AC1009"));
        assert!(read(&output).layers.get("Discarded").is_none());
    }

    #[test]
    fn control_oldest_format_ignores_unnoted_values() {
        let mut doc = CadDocument::with_version(DxfVersion::AC1009);
        register(&mut doc, ORIGINAL);
        let layer = doc.layers.get("0").unwrap().handle;
        put(&mut doc, layer, ORIGINAL, &GUARD, Way::Field);
        assert_eq!(decoded(&doc, layer, ORIGINAL), Some(GUARD.as_slice()));
        let output = save(&doc);
        assert!(output.starts_with(b"AC1009"));
        let back = read(&output);
        assert!(decoded(&back, back.layers.get("0").unwrap().handle, ORIGINAL).is_none());
    }

    #[test]
    fn control_removed_values_do_not_keep_note_alive() {
        let (mut doc, h) = make(Target::Missing);
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        remove(&mut doc, h, ORIGINAL, Way::Field);
        show_absence(&save(&doc), h, ORIGINAL, false);
    }

    #[test]
    fn control_erased_layer_does_not_keep_note_alive() {
        let (mut doc, h) = make(Target::Missing);
        let mut layer = acadrust::tables::Layer::new("Discarded");
        layer.handle = h;
        doc.layers.add(layer).unwrap();
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        assert!(doc.layers.remove("Discarded").is_some());
        show_absence(&save(&doc), h, ORIGINAL, false);
    }

    #[test]
    fn control_text_style_and_block_record_keep_noted_values() {
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        register(&mut doc, ORIGINAL);
        let style = doc.text_styles.get("Standard").unwrap().handle;
        let block = doc.header.model_space_block_handle;
        put(&mut doc, style, ORIGINAL, &ADDED, Way::Api);
        put(&mut doc, block, ORIGINAL, &GUARD, Way::Api);
        let output = save(&doc);
        let objects = file_objects(&output);
        let back = read(&output);
        check_values(&file_record(&objects, style), &back, style, ORIGINAL, Some(&ADDED), Route::File);
        check_values(&file_record(&objects, block), &back, block, ORIGINAL, Some(&GUARD), Route::File);
    }

    #[derive(Clone, Copy)]
    enum AppPreparation { Entity, AnnotativeStyle, ZeroHandle }

    #[test]
    fn control_entity_registers_application_for_both_records() {
        prepared_application(AppPreparation::Entity, false);
    }

    #[test]
    fn prepared_application_does_not_allow_a_dictionary_single_record() {
        prepared_application(AppPreparation::Entity, true);
    }

    #[test]
    fn annotative_style_application_does_not_allow_a_dictionary_single_record() {
        prepared_application(AppPreparation::AnnotativeStyle, true);
    }

    #[test]
    fn zero_appid_does_not_allow_a_dictionary_single_record() {
        prepared_application(AppPreparation::ZeroHandle, true);
    }

    fn prepared_application(preparation: AppPreparation, check_single: bool) {
        let (mut doc, h) = registered_dictionary();
        let line = sample_line(&mut doc);
        let name = match preparation {
            AppPreparation::Entity => {
                doc.get_entity_mut(line).unwrap().common_mut().extended_data.upsert_record(record(NEW, &GUARD));
                NEW
            }
            AppPreparation::AnnotativeStyle => {
                const ANNOTATIVE: &str = "AcadAnnotative";
                if doc.app_ids.get(ANNOTATIVE).is_some() {
                    assert!(doc.app_ids.remove(ANNOTATIVE).is_some());
                }
                doc.text_styles.get_mut("Standard").unwrap().annotative = true;
                ANNOTATIVE
            }
            AppPreparation::ZeroHandle => {
                doc.app_ids.add(AppId::new(NEW)).unwrap();
                NEW
            }
        };
        let caller_handle = doc.app_ids.get(name).map(|app| app.handle);
        assert_eq!(caller_handle, matches!(preparation, AppPreparation::ZeroHandle).then_some(Handle::NULL));
        put(&mut doc, h, name, &ADDED, Way::Api);
        let output = save(&doc);
        assert_eq!(doc.app_ids.get(name).map(|app| app.handle), caller_handle, "preparation must not mutate the caller's APPID table");
        let objects = file_objects(&output);
        let back = read(&output);
        let written_app = app(&back, name);
        assert!(!written_app.is_null());
        file_record(&objects, written_app);
        check_values(&file_record(&objects, h), &back, h, name, Some(&ADDED), Route::File);
        if matches!(preparation, AppPreparation::Entity) {
            check_values(&file_record(&objects, line), &back, line, name, Some(&GUARD), Route::File);
        }
        if check_single {
            let before = DwgWriter::encode_records(&doc, [h, line]).expect("answer with no caller APPID");
            assert!(before.contains_key(&line), "sound entity companion omitted");
            let id = doc.allocate_handle();
            if let Some(entry) = doc.app_ids.get_mut(name) {
                entry.handle = id;
            } else {
                register_at(&mut doc, name, id);
            }
            let after = DwgWriter::encode_records(&doc, [h, line]).expect("answer with explicit caller APPID");
            assert!(after.contains_key(&line), "sound entity companion omitted after assignment");
            check_values(&after[&h], &doc, h, name, Some(&ADDED), Route::Single);
            if let Some(raw) = before.get(&h) {
                panic!("dictionary {h} was returned without a caller APPID: {:?}", blocks(raw, h));
            }
        }
    }

    fn control_generated_value(
        mut doc: CadDocument, h: Handle, name: &str, supplied: &[XDataValue], expected: &[XDataValue],
    ) {
        if doc.app_ids.get(name).is_none() {
            register(&mut doc, name);
        }
        assert_ne!(supplied, expected);
        let beside = |values: &[XDataValue]| {
            [XDataValue::BinaryData(vec![0xA5, 0x37])].into_iter()
                .chain(values.iter().cloned()).collect::<Vec<_>>()
        };
        let given = beside(supplied);
        let written = beside(expected);
        put(&mut doc, h, name, &given, Way::Api);
        assert_eq!(decoded(&doc, h, name), Some(given.as_slice()));
        let output = save(&doc);
        check_values(&file_record(&file_objects(&output), h), &doc, h, name, Some(&written), Route::File);
    }

    #[test]
    fn control_layer_description_still_wins() {
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        let layer = doc.layers.get_mut("0").unwrap();
        layer.description = "Description from layer".into();
        let h = layer.handle;
        control_generated_value(doc, h, "AcAecLayerStandard",
            &[XDataValue::String(String::new()), XDataValue::String("Description from caller".into())],
            &[XDataValue::String(String::new()), XDataValue::String("Description from layer".into())],
        );
    }

    #[test]
    fn control_annotative_style_mark_still_wins() {
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        let style = doc.text_styles.get_mut("Standard").unwrap();
        style.annotative = true;
        let h = style.handle;
        let annotation = |flag| [
            XDataValue::String("AnnotativeData".into()), XDataValue::ControlString("{".into()),
            XDataValue::Integer16(1), XDataValue::Integer16(flag), XDataValue::ControlString("}".into()),
        ];
        control_generated_value(doc, h, "AcadAnnotative", &annotation(0), &annotation(1));
    }

    #[test]
    fn control_text_style_typeface_still_wins() {
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        let h = doc.allocate_handle();
        let mut style = acadrust::tables::TextStyle::with_truetype("Test Typeface", "Test Font");
        style.handle = h;
        style.true_type_font_flags = 50;
        doc.text_styles.add(style).unwrap();
        control_generated_value(doc, h, EXISTING,
            &[XDataValue::String("Other Font".into()), XDataValue::Integer32(34)],
            &[XDataValue::String("Test Font".into()), XDataValue::Integer32(50)],
        );
    }

    #[test]
    fn control_unloaded_underlay_mark_still_wins() {
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        let h = doc.allocate_handle();
        let mut def = acadrust::entities::UnderlayDefinition::pdf("test.pdf", "1");
        def.handle = h;
        def.owner_handle = doc.header.named_objects_dict_handle;
        def.unloaded = true;
        doc.objects.insert(h, ObjectType::UnderlayDefinition(def));
        doc.named_objects_dictionary_mut().unwrap().add_entry("Test unloaded definition", h);
        control_generated_value(doc, h, EXISTING,
            &[XDataValue::String("LOAD".into())], &[XDataValue::String("NOLOAD".into())],
        );
    }

    #[test]
    fn control_legacy_block_units_still_win() {
        let mut doc = CadDocument::with_version(DxfVersion::AC1018);
        let h = doc.allocate_handle();
        let mut block = BlockRecord::new("Test Insertion Units");
        block.handle = h;
        block.units = 4;
        doc.block_records.add(block).unwrap();
        let units = |units| [
            XDataValue::String("DesignCenter Data".into()), XDataValue::ControlString("{".into()),
            XDataValue::Integer16(1), XDataValue::Integer16(units), XDataValue::ControlString("}".into()),
        ];
        control_generated_value(doc, h, EXISTING, &units(7), &units(4));
    }

    fn dictionary_with_unregistered_record() -> (CadDocument, Handle) {
        let (mut doc, h) = make(Target::Missing);
        let owner = doc.header.named_objects_dict_handle;
        add_dictionary(&mut doc, h, owner);
        doc.named_objects_dictionary_mut().unwrap().add_entry("Test dictionary", h);
        assert!(doc.app_ids.get(NEW).is_none());
        put(&mut doc, h, NEW, &ADDED, Way::Api);
        assert_eq!(decoded(&doc, h, NEW), Some(ADDED.as_slice()));
        (doc, h)
    }

    #[test]
    fn written_object_without_registered_application() {
        let (doc, h) = dictionary_with_unregistered_record();
        refused_before_output(
            &doc,
            |output| {
                let out = Source::read(output, h);
                assert!(matches!(out.doc.objects[&h], ObjectType::Dictionary(_)));
                assert!(out.doc.app_ids.get(NEW).is_none());
                assert!(blocks(&out.raw, h).is_empty());
                println!("dictionary {h} was written without {NEW}");
            },
            |error| check_note_reason(error, h, NEW, NoteReason::Register),
        );
    }

    fn registered_dictionary() -> (CadDocument, Handle) {
        let (mut doc, h) = make(Target::Missing);
        let owner = doc.header.named_objects_dict_handle;
        add_dictionary(&mut doc, h, owner);
        doc.named_objects_dictionary_mut().unwrap().add_entry("Test dictionary", h);
        (doc, h)
    }

    fn empty_value(name: &str, values: &[XDataValue]) {
        let (mut doc, h) = registered_dictionary();
        assert!(doc.app_ids.get(name).is_some());
        put(&mut doc, h, name, values, Way::Api);
        assert_eq!(decoded(&doc, h, name), Some(values));
        refused_before_output(
            &doc,
            |output| show_absence(output, h, name, true),
            |error| check_note_reason(error, h, name, NoteReason::Unencodable),
        );
    }

    #[test]
    fn written_object_with_empty_application_record() {
        empty_value(EXISTING, &[]);
    }

    #[test]
    fn written_object_with_empty_binary_only() {
        empty_value(ORIGINAL, &[XDataValue::BinaryData(Vec::new())]);
    }

    #[test]
    fn control_acad_application_on_plain_dictionary() {
        let (mut doc, h) = registered_dictionary();
        put(&mut doc, h, EXISTING, &ADDED, Way::Api);
        let out = Source::read(&save(&doc), h);
        check_values(&out.raw, &out.doc, h, EXISTING, Some(&ADDED), Route::File);
    }

    #[test]
    fn control_visual_style_owns_its_version_marker() {
        let mut doc = CadDocument::with_version(DxfVersion::AC1021);
        let mut style = VisualStyle::new();
        let h = doc.allocate_handle();
        style.handle = h;
        style.owner = doc.header.acad_visualstyle_dict_handle;
        style.description = "Version mark test style".into();
        let Some(ObjectType::Dictionary(table)) = doc.objects.get_mut(&style.owner) else {
            panic!("visual style dictionary");
        };
        table.add_entry("Version mark test style", h);
        doc.objects.insert(h, ObjectType::VisualStyle(style));
        let mut values = [
            XDataValue::String("AcDbSavedByObjectVersion".into()), XDataValue::Integer16(3),
            XDataValue::String("Additional setting".into()), XDataValue::Integer16(97),
        ];
        put(&mut doc, h, EXISTING, &values, Way::Api);
        assert_eq!(decoded(&doc, h, EXISTING), Some(values.as_slice()));
        values[1] = XDataValue::Integer16(0);
        let out = Source::read(&save(&doc), h);
        check_values(&out.raw, &out.doc, h, EXISTING, Some(&values), Route::File);
    }

    #[test]
    fn control_registration_before_write_saves_object_record() {
        let (mut doc, h) = dictionary_with_unregistered_record();
        register(&mut doc, NEW);
        let out = Source::read(&save(&doc), h);
        check_values(&out.raw, &out.doc, h, NEW, Some(&ADDED), Route::File);
    }

    const FIELD_VALUE: [XDataValue; 1] = [XDataValue::Integer16(7)];
    const OVERRIDE: [XDataValue; 1] = [XDataValue::Integer16(9)];

    fn field_source() -> Source {
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        register(&mut doc, ORIGINAL);
        register(&mut doc, OTHER);
        let h = doc.allocate_handle();
        let owner = doc.header.named_objects_dict_handle;
        let class = DxfClass::new("FIELD", "AcDbField");
        doc.classes.add_or_update(class);
        let mut field = Field { handle: h, owner, ..Default::default() };
        field.xdata.upsert_record(record(ORIGINAL, &FIELD_VALUE));
        doc.objects.insert(h, ObjectType::Field(Box::new(field)));
        doc.named_objects_dictionary_mut().unwrap().add_entry("Test field", h);
        let source = Source::read(&save(&doc), h);
        let ObjectType::Field(field) = &source.doc.objects[&h] else { panic!("FIELD not read"); };
        assert_eq!(field.xdata.get_record(ORIGINAL).unwrap().values, FIELD_VALUE);
        assert!(field.xdata.get_record(OTHER).is_none());
        assert!(decoded(&source.doc, h, ORIGINAL).is_none());
        check_values(&source.raw, &source.doc, h, ORIGINAL, Some(&FIELD_VALUE), Route::File);
        source
    }

    #[test]
    fn field_own_application_shadows_document_record() {
        let Source { mut doc, handle: h, .. } = field_source();
        put(&mut doc, h, ORIGINAL, &OVERRIDE, Way::Api);
        assert_eq!(decoded(&doc, h, ORIGINAL), Some(OVERRIDE.as_slice()));
        refused_before_output(
            &doc,
            |output| {
                let out = Source::read(output, h);
                check_values(&out.raw, &out.doc, h, ORIGINAL, Some(&FIELD_VALUE), Route::File);
            },
            |error| check_note_reason(error, h, ORIGINAL, NoteReason::Native),
        );
    }

    #[test]
    fn single_unregistered_application_omits_only_dictionary() {
        let (mut doc, h) = registered_dictionary();
        let sibling = sample_line(&mut doc);
        let healthy = companion_record(&doc, sibling);
        assert!(doc.app_ids.get(NEW).is_none());
        put(&mut doc, h, NEW, &ADDED, Way::Api);
        single_omits_only(&doc, h, sibling, &healthy);
    }

    #[test]
    fn single_empty_values_omit_only_dictionary() {
        single_unencodable_values(&[]);
    }

    #[test]
    fn single_empty_binary_omits_only_dictionary() {
        single_unencodable_values(&[XDataValue::BinaryData(Vec::new())]);
    }

    fn single_unencodable_values(values: &[XDataValue]) {
        let (mut doc, h) = registered_dictionary();
        let sibling = sample_line(&mut doc);
        let healthy = companion_record(&doc, sibling);
        put(&mut doc, h, ORIGINAL, values, Way::Api);
        single_omits_only(&doc, h, sibling, &healthy);
    }

    #[test]
    fn single_shadowed_application_omits_only_field() {
        let Source { mut doc, handle: h, .. } = field_source();
        let sibling = sample_line(&mut doc);
        let healthy = companion_record(&doc, sibling);
        put(&mut doc, h, ORIGINAL, &OVERRIDE, Way::Api);
        single_omits_only(&doc, h, sibling, &healthy);
    }

    #[test]
    fn control_uncompressed_stream_and_path_write_valid_data() {
        let mut doc = CadDocument::with_version(DxfVersion::AC1021);
        register(&mut doc, ORIGINAL);
        let h = doc.layers.get("0").unwrap().handle;
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        let path = ExistingFile::new();
        let mut stream = Cursor::new(Vec::new());
        DwgWriter::write_to_writer_no_lz77(&mut stream, &doc).expect("valid uncompressed stream");
        DwgWriter::write_to_file_no_lz77(&path.0, &doc).expect("valid uncompressed path");
        for bytes in [stream.into_inner(), path.bytes()] {
            let saved = Source::read(&bytes, h);
            assert_eq!(saved.raw.version, DxfVersion::AC1021);
            check_values(&saved.raw, &saved.doc, h, ORIGINAL, Some(&ADDED), Route::File);
        }
    }

    #[test]
    fn control_field_without_own_application_saves_document_record() {
        let Source { mut doc, handle: h, .. } = field_source();
        put(&mut doc, h, OTHER, &OVERRIDE, Way::Api);
        let out = Source::read(&save(&doc), h);
        check_values(&out.raw, &out.doc, h, ORIGINAL, Some(&FIELD_VALUE), Route::File);
        check_values(&out.raw, &out.doc, h, OTHER, Some(&OVERRIDE), Route::File);
    }

    #[test]
    fn control_layer_transparency_is_not_refused() {
        use acadrust::types::Transparency;
        const NAME: &str = "AcCmTransparency";
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        let layer = doc.layers.get_mut("0").unwrap();
        let h = layer.handle;
        layer.transparency = Transparency::T_50;
        let matching = [XDataValue::Integer32(Transparency::T_50.to_alpha_value())];
        if doc.app_ids.get(NAME).is_none() {
            register(&mut doc, NAME);
        }
        put(&mut doc, h, NAME, &matching, Way::Api);
        let out = Source::read(&save(&doc), h);
        check_values(&out.raw, &out.doc, h, NAME, Some(&matching), Route::File);
        put(&mut doc, h, NAME, &[XDataValue::Integer32(Transparency::T_70.to_alpha_value())], Way::Api);
        let out = Source::read(&save(&doc), h);
        check_values(&out.raw, &out.doc, h, NAME, Some(&matching), Route::File);
    }

    #[test]
    fn control_removed_object_does_not_refuse() {
        let (mut doc, h) = make(Target::Missing);
        let root = doc.header.named_objects_dict_handle;
        add_dictionary(&mut doc, h, root);
        doc.named_objects_dictionary_mut().unwrap().add_entry("Test child", h);
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        assert!(doc.objects.remove(&h).is_some());
        doc.named_objects_dictionary_mut().unwrap().entries.retain(|(_, target)| *target != h);
        assert_eq!(decoded(&doc, h, ORIGINAL), Some(ADDED.as_slice()), "object removal leaves the key");
        show_absence(&save(&doc), h, ORIGINAL, false);
    }

    #[test]
    fn control_removed_wrong_handle_data_does_not_refuse() {
        let (mut doc, h) = make(Target::Missing);
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        remove(&mut doc, h, ORIGINAL, Way::Api);
        show_absence(&save(&doc), h, ORIGINAL, false);
    }

    #[test]
    fn control_later_object_gains_the_data() {
        let (mut doc, h) = make(Target::Missing);
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        let root = doc.header.named_objects_dict_handle;
        add_dictionary(&mut doc, h, root);
        doc.named_objects_dictionary_mut().unwrap().add_entry("Test child", h);
        let out = Source::read(&save(&doc), h);
        assert!(matches!(out.doc.objects[&h], ObjectType::Dictionary(_)));
        check_values(&out.raw, &out.doc, h, ORIGINAL, Some(&ADDED), Route::File);
    }

    #[test]
    fn control_object_keeps_data_when_copied_seqend_claims_its_handle() {
        let (mut doc, h) = make(Target::Missing);
        let root = doc.header.named_objects_dict_handle;
        add_dictionary(&mut doc, h, root);
        doc.named_objects_dictionary_mut().unwrap().add_entry("Test child", h);
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        add_block(&mut doc);
        let (reference, attr) = insert(&mut doc, Some(h));
        let output = save(&doc);
        let out = Source::read(&output, h);
        assert!(matches!(out.doc.objects[&h], ObjectType::Dictionary(_)));
        check_values(&out.raw, &out.doc, h, ORIGINAL, Some(&ADDED), Route::File);
        let Some(EntityType::Insert(insert)) = out.doc.get_entity(reference) else { panic!("INSERT not read"); };
        assert_eq!(insert.attributes[0].common.handle, attr);
        let end = insert.seqend_handle.unwrap();
        assert_ne!(end, h, "the copied marker must be renewed, not the object");
        let raw = file_record(&file_objects(&output), end);
        let (_, code, _) = record_reader(&raw);
        assert_eq!(code, OBJ_SEQEND);
        println!("object {h} kept its data; copied SEQEND became {end}");
    }

    #[test]
    fn control_untouched_indexes_stay_omitted() {
        for target in [Target::SpatialIndex, Target::LayerIndex] {
            let (doc, h) = make(target);
            assert!(doc.objects.contains_key(&h));
            show_absence(&save(&doc), h, ORIGINAL, false);
        }
    }

    #[test]
    fn control_untouched_fixtures_are_not_refused() {
        for fixture in FIXTURES {
            let original = read(fixture);
            let output = save(&original);
            let objects = file_objects(&output);
            assert_eq!(objects.dxf_version(), original.version);
            assert_eq!(read(&output).version, original.version);
        }
    }
}

mod stored_entities {
    use super::*;
    use acadrust::entities::{
        ExtendedEntity, ExtendedEntityData, FormatData, LayoutPrintConfigData, UnknownEntity,
    };
    use acadrust::io::dwg::dwg_stream_readers::object_reader::{tables, EntityCommonData};
    use acadrust::tables::{BlockRecord, Layer, LineType};
    use acadrust::types::{Color, LineWeight, Transparency};
    use std::sync::Arc;

    const DESTINATION: &str = "Test destination block";
    const EDIT_LAYER: &str = "Test edit layer";
    const LINETYPE: &str = "DASHED";
    const NAN: u64 = 0x7ff8_0000_0000_00a5;

    #[derive(Clone, Copy, Debug)]
    enum Kind { Unknown, Format, PrintConfig, #[cfg(feature = "arch")] Wall }

    // The library's own answer; the ordinary entity cache is not this property.
    fn stored_only(entity: &EntityType) -> bool {
        entity.is_kept_as_stored_bytes()
    }

    impl Kind {
        fn names(self) -> (&'static str, &'static str) {
            match self {
                Self::Unknown => ("TEST_OPAQUE_ENTITY", "TestOpaqueEntity"),
                Self::Format => ("Format", "mcsDbObjectFormat"),
                Self::PrintConfig => ("LAYOUTPRINTCONFIG", "CAcLayoutPrintConfig"),
                #[cfg(feature = "arch")]
                Self::Wall => ("AEC_WALL", "AecDbWall"),
            }
        }

        fn check(self, entity: &EntityType) {
            match (self, entity) {
                (Self::Unknown, EntityType::Unknown(x)) => assert_eq!(x.dxf_name, self.names().0),
                (Self::Format, EntityType::Extended(x)) => {
                    assert!(matches!(&x.data, ExtendedEntityData::Format(_)));
                }
                (Self::PrintConfig, EntityType::Extended(x)) => {
                    let ExtendedEntityData::LayoutPrintConfig(d) = &x.data else { panic!("expected layout print configuration"); };
                    assert_eq!((d.class_version, d.flag), (17, 29));
                }
                #[cfg(feature = "arch")]
                (Self::Wall, EntityType::Extended(x)) => {
                    assert!(matches!(&x.data, ExtendedEntityData::Arch(_)));
                    assert!(!stored_only(entity));
                    return;
                }
                (_, other) => panic!("expected {self:?}; read {other:?}"),
            }
            assert!(stored_only(entity));
        }
    }

    fn support(doc: &mut CadDocument) -> Handle {
        for name in [ORIGINAL, OTHER, NEW] { register(doc, name); }
        let mut layer = Layer::new(EDIT_LAYER);
        layer.handle = doc.allocate_handle();
        doc.layers.add(layer).unwrap();
        if doc.line_types.get(LINETYPE).is_none() {
            let mut linetype = LineType::dashed();
            linetype.handle = doc.allocate_handle();
            doc.line_types.add(linetype).unwrap();
        }
        let mut block = BlockRecord::new(DESTINATION);
        block.handle = doc.allocate_handle();
        block.block_entity_handle = doc.allocate_handle();
        block.block_end_handle = doc.allocate_handle();
        doc.block_records.add(block).unwrap();
        sample_line(doc)
    }

    fn add_stored_entity(doc: &mut CadDocument, kind: Kind, other: Handle, nan: bool) -> (Handle, RawRecord) {
        let (name, cpp) = kind.names();
        if doc.classes.get_by_name(name).is_none() {
            doc.classes.add_or_update(DxfClass::new_entity(name, cpp));
        }
        let code = doc.classes.get_by_name(name).unwrap().class_number;
        let h = doc.allocate_handle();
        let mut writer = DwgMergedWriter::new(DwgVersion::AC24, doc.version);
        writer.write_object_type(code);
        writer.main_mut().write_handle_undefined(h.value());
        let mut nan_eed = vec![40];
        nan_eed.extend_from_slice(&NAN.to_le_bytes());
        let eed = if nan { nan_eed.as_slice() } else { OLD_EED };
        writer.write_bit_short(eed.len() as i16);
        writer.main_mut().write_handle_undefined(app(doc, ORIGINAL).value());
        writer.write_bytes(eed);
        writer.write_bit_short(0);
        writer.write_bit(false); // no graphics
        writer.write_2bits(2); // implicit model-space owner
        writer.write_bit_long(0); // no reactors
        writer.write_bit(true); // no dictionary
        writer.write_bit(false); // no data store
        writer.write_en_color(&Color::ByLayer, &Transparency::ByLayer);
        writer.write_bit_double(2.25);
        writer.write_handle(DwgReferenceType::HardPointer, doc.layers.get("0").unwrap().handle.value());
        writer.write_2bits(0); // by-layer linetype
        writer.write_2bits(0); // by-layer material
        writer.write_byte(0); // shadow
        writer.write_2bits(0); // by-layer plot style
        for _ in 0..3 { writer.write_bit(false); } // visual-style flags
        writer.write_bit_short(0); // visible
        writer.write_byte(29); // by-layer lineweight
        if matches!(kind, Kind::PrintConfig) {
            writer.write_bit_short(17);
            writer.write_bit_short(29);
        }
        writer.write_bytes(PAYLOAD);
        writer.write_variable_text("opaque entity text");
        writer.write_handle(DwgReferenceType::HardPointer, other.value());
        let data = writer.merge();
        let handle_bits = data.len() as i64 * 8 - writer.handle_start_bits();
        let raw = RawRecord { data, handle_bits, version: doc.version };
        let mut common = acadrust::entities::EntityCommon {
            handle: h, owner_handle: doc.header.model_space_block_handle, linetype_scale: 2.25,
            ..Default::default()
        };
        if !nan {
            common.extended_data.upsert_record(record(ORIGINAL, &OLD));
        }
        let entity = match kind {
            Kind::Unknown => {
                let mut x = UnknownEntity::new(name);
                x.common = common;
                x.dwg_type_code = code;
                x.raw_dwg_data = Some(raw.data.clone());
                x.dwg_handle_bits = raw.handle_bits;
                x.dwg_source_version = Some(raw.version);
                EntityType::Unknown(Box::new(x))
            }
            Kind::Format => EntityType::Extended(Box::new(ExtendedEntity {
                common,
                data: ExtendedEntityData::Format(FormatData {
                    raw_dwg_data: Some(raw.data.clone()), raw_dwg_handle_bits: raw.handle_bits,
                    raw_dwg_version: Some(raw.version), ..Default::default()
                }),
            })),
            Kind::PrintConfig => EntityType::Extended(Box::new(ExtendedEntity {
                common,
                data: ExtendedEntityData::LayoutPrintConfig(LayoutPrintConfigData {
                    class_version: 17, flag: 29, raw_dwg_data: Some(raw.data.clone()),
                    raw_dwg_handle_bits: raw.handle_bits, raw_dwg_version: Some(raw.version),
                }),
            })),
            #[cfg(feature = "arch")]
            Kind::Wall => {
                let mut x = acadrust::classes::ToolsetEntity::from_parts(name, cpp, None);
                x.dwg_type_code = code;
                x.raw_dwg_data = Some(raw.data.clone());
                x.dwg_handle_bits = raw.handle_bits;
                x.dwg_source_version = Some(raw.version);
                EntityType::Extended(Box::new(ExtendedEntity { common, data: ExtendedEntityData::Arch(x) }))
            }
        };
        kind.check(&entity);
        assert_eq!(doc.add_entity(entity).unwrap(), h);
        (h, raw)
    }

    fn preamble(raw: &RawRecord) -> EntityCommonData {
        let (reader, code, mut bits) = record_reader(raw);
        let data = reader.read_common_entity_data(&mut bits, code);
        bits.check_error().expect("entity preamble");
        data
    }

    struct Input {
        source: Source,
        bytes: Vec<u8>,
        other: Handle,
    }

    fn input(kind: Kind, nan: bool) -> Input {
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        let other = support(&mut doc);
        let (h, expected) = add_stored_entity(&mut doc, kind, other, nan);
        let bytes = save(&doc);
        #[cfg(feature = "arch")]
        let wall = matches!(kind, Kind::Wall);
        #[cfg(not(feature = "arch"))]
        let wall = false;
        let source = Source::read_checked(&bytes, h, |raw| {
            if !wall { check_verbatim(raw, &expected, h, Route::File); }
            let (reader, code, mut body) = record_reader(raw);
            let header = reader.read_common_entity_data(&mut body, code);
            assert_eq!(header.common.handle, h.value());
            assert_eq!((header.entity_mode, header.owner_handle), (2, 0), "implicit owner on disk");
            assert_eq!(header.layer_handle, doc.layers.get("0").unwrap().handle.value());
            assert_eq!(header.linetype_scale, 2.25);
            if matches!(kind, Kind::PrintConfig) {
                assert_eq!((body.read_bit_short(), body.read_bit_short()), (17, 29));
            }
            assert_eq!(body.read_bytes(PAYLOAD.len()), PAYLOAD);
            assert_eq!(body.read_variable_text(), "opaque entity text");
            assert_eq!(body.read_typed_handle(), (other.value(), DwgReferenceType::HardPointer));
            body.check_error().expect("opaque entity payload and reference");
            if nan {
                let wire = blocks(raw, h);
                assert_eq!(wire.len(), 1);
                assert_eq!(wire[0].1[1..], NAN.to_le_bytes());
            } else {
                check_values(raw, &doc, h, ORIGINAL, Some(&OLD), Route::File);
            }
        });
        let entity = source.doc.get_entity(h).unwrap();
        kind.check(entity);
        assert_eq!(entity.common().owner_handle, source.doc.header.model_space_block_handle);
        assert_eq!(entity.common().layer, "0");
        let values = &entity.common().extended_data.get_record(ORIGINAL).expect("read entity EED").values;
        if nan {
            let [XDataValue::Real(value)] = values.as_slice() else { panic!("expected real"); };
            assert_eq!(value.to_bits(), NAN);
        } else {
            assert_eq!(values, &OLD);
        }
        Input { source, bytes, other }
    }

    fn owners(objects: &DwgObjectReader, h: Handle) -> Vec<Handle> {
        use acadrust::io::dwg::dwg_stream_readers::object_reader::common::OBJ_BLOCK_HEADER;
        let mut found = Vec::new();
        for block in objects.handles() {
            let offset = objects.offset_for(block).unwrap().try_into().unwrap();
            if objects.type_code_at(offset).unwrap() != OBJ_BLOCK_HEADER {
                continue;
            }
            let (code, mut body) = objects.read_record_at(offset).unwrap();
            objects.read_common_non_entity_data(&mut body, code);
            let data = tables::read_block_header(&mut body, objects.version());
            body.check_error().expect("written block list");
            if data.entity_handles.contains(&h.value()) {
                found.push(Handle::from(block));
            }
        }
        found.sort_unstable();
        found
    }

    #[derive(Clone, Copy, Debug)]
    enum Edit {
        Layer, Color, Linetype, Lineweight, Visibility, ValuesAdd, ValuesReplace, ValuesRemove,
        RawAdd, RawReplace, RawRemove, Reactor, Dictionary, Version, Flag, MoveBlock, MoveSheet,
        ListsOnly, OwnerOnly, Handle, Reinsert, Duplicate, Replacement, Visitor, PlacementMode,
        LinetypeScale, Transparency, Material, PlotStyle, VisitorData,
        Shadow, FullVisualStyle, FaceVisualStyle, EdgeVisualStyle, MaterialHandle, PlotStyleHandle, ColorBookHandle,
    }

    fn move_lists(doc: &mut CadDocument, h: Handle) -> Handle {
        for block in doc.block_records.iter_mut() {
            block.entity_handles.retain(|item| *item != h);
        }
        let destination = doc.block_records.get_mut(DESTINATION).unwrap();
        destination.entity_handles.push(h);
        destination.handle
    }

    impl Edit {
        fn apply(self, doc: &mut CadDocument, h: Handle) -> Handle {
            let before = doc.get_entity_arc(h).unwrap();
            match self {
                Self::Dictionary => {
                    assert!(doc.extension_dictionary_handle(h).is_none());
                    let dictionary = doc.ensure_extension_dictionary(h);
                    assert_eq!(doc.extension_dictionary_handle(h), Some(dictionary));
                    return h;
                }
                Self::ListsOnly => {
                    let new_owner = move_lists(doc, h);
                    assert_ne!(new_owner, before.common().owner_handle);
                    assert!(doc.block_records.get(DESTINATION).unwrap().entity_handles.contains(&h));
                    assert_eq!(doc.get_entity(h).unwrap().common(), before.common());
                    return h;
                }
                Self::MoveSheet => {
                    let entity = doc.remove_entity(h).unwrap();
                    assert_eq!(doc.add_paper_space_entity(entity).unwrap(), h);
                    assert_eq!(doc.get_entity(h).unwrap().common().owner_handle, doc.header.paper_space_block_handle);
                    return h;
                }
                Self::Handle => {
                    let fresh = doc.allocate_handle();
                    doc.get_entity_mut(h).unwrap().common_mut().handle = fresh;
                    return fresh;
                }
                Self::Reinsert | Self::Duplicate => {
                    let mut entity = if matches!(self, Self::Reinsert) {
                        doc.remove_entity(h).unwrap()
                    } else {
                        before.as_ref().clone()
                    };
                    let fresh = doc.allocate_handle();
                    entity.common_mut().handle = fresh;
                    assert_eq!(doc.add_entity(entity).unwrap(), fresh);
                    return fresh;
                }
                Self::Replacement => {
                    let mut edit = before.as_ref().clone();
                    edit.common_mut().invisible = !edit.common().invisible;
                    assert!(doc.replace_entity_arc(h, Arc::new(edit)).is_some());
                    return h;
                }
                _ => {}
            }
            let destination = if matches!(self, Self::MoveBlock) {
                move_lists(doc, h)
            } else {
                doc.block_records.get(DESTINATION).unwrap().handle
            };
            let original_app = app(doc, ORIGINAL).value();
            let new_app = app(doc, NEW).value();
            let reactor = doc.header.named_objects_dict_handle;
            let entity = doc.get_entity_mut(h).unwrap();
            let common = entity.common_mut();
            match self {
                Self::Layer => { common.layer = EDIT_LAYER.into(); common.layer_handle = None; }
                Self::Color => { common.color = Color::from_index(6); common.color_name = None; }
                Self::Linetype => { common.linetype = LINETYPE.into(); common.linetype_handle = None; }
                Self::LinetypeScale => common.linetype_scale = 9.0,
                Self::Transparency => common.transparency = Transparency::T_50,
                Self::Material => common.material_flags = 1,
                Self::PlotStyle => common.plotstyle_flags = 1,
                Self::Shadow => common.shadow_flags = 1,
                Self::FullVisualStyle => common.full_visual_style_handle = Some(reactor),
                Self::FaceVisualStyle => common.face_visual_style_handle = Some(reactor),
                Self::EdgeVisualStyle => common.edge_visual_style_handle = Some(reactor),
                Self::MaterialHandle => common.material_handle = Some(reactor),
                Self::PlotStyleHandle => common.plotstyle_handle = Some(reactor),
                Self::ColorBookHandle => common.color_book_handle = Some(reactor),
                Self::Lineweight => common.line_weight = LineWeight::from_value(70),
                Self::Visibility => common.invisible = !common.invisible,
                Self::Reactor => common.reactors.push(reactor),
                Self::MoveBlock | Self::OwnerOnly => common.owner_handle = destination,
                Self::ValuesAdd => common.extended_data.upsert_record(record(NEW, &ADDED)),
                Self::ValuesReplace => common.extended_data.upsert_record(record(ORIGINAL, &ADDED)),
                Self::ValuesRemove => assert!(common.extended_data.remove_record(ORIGINAL).is_some()),
                Self::RawAdd => common.extended_data.raw_dwg_eed.push((new_app, vec![70, 0xcc, 0x03])),
                Self::RawReplace | Self::RawRemove => {
                    let raw = &mut common.extended_data.raw_dwg_eed;
                    assert_eq!(raw.len(), 1);
                    assert_eq!(raw[0].0, original_app);
                    if matches!(self, Self::RawReplace) { raw[0].1 = vec![70, 0xcc, 0x03]; } else { raw.clear(); }
                }
                Self::Version | Self::Flag => {
                    let EntityType::Extended(x) = entity else { panic!("layout print configuration"); };
                    let ExtendedEntityData::LayoutPrintConfig(d) = &mut x.data else { panic!("layout print configuration"); };
                    if matches!(self, Self::Version) { d.class_version += 1; } else { d.flag += 1; }
                }
                _ => panic!("{self:?} should have been handled before editing entity {h}"),
            }
            assert_ne!(doc.get_entity(h).unwrap(), before.as_ref(), "{self:?} must change the caller's entity");
            h
        }

        fn reason(self, message: &str) -> bool {
            let words: &[&str] = match self {
                Self::Layer => &["layer"],
                Self::Color => &["color", "colour"],
                Self::Linetype => &["linetype", "line type"],
                Self::LinetypeScale => &["linetype scale", "line type scale", "linetype_scale"],
                Self::Transparency => &["transparency"],
                Self::Material | Self::MaterialHandle => &["material"],
                Self::PlotStyle | Self::PlotStyleHandle => &["plot style", "plotstyle"],
                Self::Shadow => &["shadow"],
                Self::FullVisualStyle | Self::FaceVisualStyle | Self::EdgeVisualStyle => &["visual style", "visual_style"],
                Self::ColorBookHandle => &["color book", "colour book", "color_book"],
                Self::Lineweight => &["lineweight", "line weight"],
                Self::Visibility | Self::Replacement | Self::Visitor => &["visib"],
                Self::ValuesAdd | Self::ValuesReplace | Self::ValuesRemove
                | Self::RawAdd | Self::RawReplace | Self::RawRemove | Self::VisitorData => &["extended data", "xdata", "eed"],
                Self::Reactor => &["reactor"],
                Self::Dictionary => &["dictionary", "xdict"],
                Self::Version => &["class version", "class_version", "kind", "payload"],
                Self::Flag => &["flag", "kind", "payload"],
                Self::MoveBlock | Self::MoveSheet | Self::ListsOnly => &["block", "membership", "move", "owner"],
                Self::OwnerOnly => &["owner"],
                Self::PlacementMode => &["entity mode", "entity_mode", "owner", "space", "placement"],
                Self::Handle | Self::Reinsert | Self::Duplicate => &[
                    "identity", "handle changed", "handle was changed", "changed handle",
                    "original handle", "renumber", "duplicat", "copied",
                ],
            };
            let lower = message.to_ascii_lowercase();
            words.iter().any(|word| lower.contains(*word))
        }
    }

    fn observed_old(output: &[u8], source: &Source, edit: Edit, h: Handle) {
        let objects = file_objects(output);
        let indexed = if objects.offset_for(h.value()).is_some() { h } else { source.handle };
        let raw = file_record(&objects, indexed);
        let head = preamble(&raw);
        let old = preamble(&source.raw);
        println!(
            "{edit:?}: index={indexed}, record={:#X}, layer={:#X}, color={:?}, linetype={:#X}, scale={}, transparency={:?}, material={}, plot style={}, weight={}, visible={}, owner mode={}, owner={:#X}, reactors={:X?}, dictionary={:X?}, EED={:?}",
            head.common.handle, head.layer_handle, head.color, head.linetype_handle,
            head.linetype_scale, head.transparency, head.material_flags, head.plotstyle_flags,
            head.line_weight, !head.invisible, head.entity_mode, head.owner_handle, head.reactors,
            head.xdictionary_handle, head.common.eed_raw,
        );
        assert_eq!(head.common.handle, old.common.handle, "successful write did not contain the old identity");
        check_verbatim(&raw, &source.raw, indexed, Route::File);
        let expected_list = match edit {
            Edit::MoveBlock | Edit::ListsOnly => Some(source.doc.block_records.get(DESTINATION).unwrap().handle),
            Edit::MoveSheet => Some(source.doc.header.paper_space_block_handle),
            Edit::OwnerOnly => Some(source.doc.header.model_space_block_handle),
            _ => None,
        };
        if let Some(expected) = expected_list {
            let lists = owners(&objects, source.handle);
            println!("{edit:?}: written owner block lists {lists:X?}; record mode {}", head.entity_mode);
            assert_eq!(lists, [expected], "written membership for {edit:?}");
        }
    }

    fn reason(edit: Edit, h: Handle, old: Handle, message: &str) {
        assert!(identifies_handle(message, h), "refusal must identify entity {h} (from {old}): {message}");
        assert!(edit.reason(message), "refusal must identify {edit:?} edit: {message}");
        let lower = message.to_ascii_lowercase();
        for (changed, names) in [
            (matches!(edit, Edit::Transparency), &["transparency"][..]),
            (matches!(edit, Edit::Lineweight), &["lineweight", "line weight"][..]),
            (matches!(edit, Edit::LinetypeScale), &["linetype scale", "line type scale", "linetype_scale"][..]),
            (matches!(edit, Edit::Material | Edit::MaterialHandle), &["material flag", "material_flags"][..]),
            (matches!(edit, Edit::PlotStyle | Edit::PlotStyleHandle), &["plot style", "plotstyle"][..]),
        ] {
            if !changed {
                assert!(!names.iter().any(|name| lower.contains(*name)), "refusal names an unchanged field {names:?}: {message}");
            }
        }
        for (changed, names) in [
            (matches!(edit, Edit::Layer), &["layer"][..]),
            (matches!(edit, Edit::Color | Edit::ColorBookHandle), &["color", "colour"][..]),
            (matches!(edit, Edit::Visibility | Edit::Replacement | Edit::Visitor),
                &["visibility", "visible", "invisible", "invisibility"][..]),
            (matches!(edit, Edit::Reactor), &["reactor", "reactors"][..]),
            (matches!(edit, Edit::MoveBlock | Edit::MoveSheet | Edit::ListsOnly | Edit::OwnerOnly | Edit::PlacementMode),
                &["owner"][..]),
        ] {
            if !changed {
                assert!(!names_field(&lower, names),
                    "refusal names an unchanged field {names:?}: {message}");
            }
        }
    }

    fn names_field(text: &str, names: &[&str]) -> bool {
        let mut previous = "";
        text.split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|word| !word.is_empty())
            .any(|word| {
                let named = names.contains(&word) && !(word == "layer" && previous == "by");
                previous = word;
                named
            })
    }

    #[test]
    fn control_diagnostic_distinguishes_layer_from_color_value() {
        let h = Handle::from(0x10);
        for value in ["by-layer", "ByLayer", "BY_LAYER", "by layer"] {
            reason(Edit::Color, h, h, &format!("Entity {h}: colour changed from {value} to ACI 6"));
        }
        assert!(names_field("colour changed from by-layer to aci 6; layer changed", &["layer"]));
    }

    fn refuse(kind: Kind, edit: Edit) {
        let Input { source, bytes, .. } = input(kind, false);
        let old = source.handle;
        let (doc, h) = if matches!(edit, Edit::Visitor | Edit::VisitorData) {
            let mut seen = false;
            let doc = DwgReader::from_stream(Cursor::new(bytes)).read_visiting(|_, mut entity| {
                if entity.common().handle == old {
                    seen = true;
                    if matches!(edit, Edit::VisitorData) {
                        entity.common_mut().extended_data.upsert_record(record(ORIGINAL, &ADDED));
                    } else {
                        entity.common_mut().invisible = true;
                    }
                }
                Some(entity)
            }).expect("read with edited visitor entity");
            assert!(seen);
            let common = doc.get_entity(old).unwrap().common();
            if matches!(edit, Edit::VisitorData) {
                assert_eq!(common.extended_data.get_record(ORIGINAL).unwrap().values, ADDED);
            } else {
                assert!(common.invisible);
            }
            (doc, old)
        } else {
            let mut doc = source.doc.clone();
            let h = edit.apply(&mut doc, old);
            (doc, h)
        };
        println!("{kind:?} {edit:?}: requested edit on {old}, current handle {h}");
        refused_before_output(&doc, |bytes| observed_old(bytes, &source, edit, h), |err| reason(edit, h, old, err));
    }

    fn single(kind: Kind, edit: Edit) {
        let Input { source, other, .. } = input(kind, false);
        let old = source.handle;
        let mut doc = source.doc.clone();
        let before = DwgWriter::encode_records(&doc, [other]).unwrap().remove(&other).unwrap();
        let h = edit.apply(&mut doc, old);
        let current = DwgWriter::encode_records(&doc, [h, other]).expect("answer both record requests");
        assert_eq!(current.get(&other), Some(&before), "unchanged companion LINE");
        if let Some(raw) = current.get(&h) {
            check_verbatim(raw, &source.raw, h, Route::Single);
        }
        assert!(!current.contains_key(&h), "single record writer returned refused entity {h}");
    }

    macro_rules! edits {
        ($($name:ident => $edit:ident),* $(,)?) => {
            $(#[test] fn $name() { refuse(KIND, Edit::$edit); })*
        };
    }

    macro_rules! kinds {
        ($module:ident, $kind:ident) => {
            mod $module {
                use super::*;
                const KIND: Kind = Kind::$kind;
                edits! {
                    layer => Layer, color => Color, linetype => Linetype, lineweight => Lineweight,
                    visibility => Visibility, values_add => ValuesAdd, values_replace => ValuesReplace,
                    values_remove => ValuesRemove, raw_add => RawAdd, raw_replace => RawReplace,
                    raw_remove => RawRemove, reactor => Reactor, dictionary => Dictionary,
                    move_to_block => MoveBlock, move_to_sheet => MoveSheet, lists_only => ListsOnly,
                    owner_only => OwnerOnly, handle_in_place => Handle, reinsert => Reinsert,
                    duplicate => Duplicate, replace_arc => Replacement, edited_visitor => Visitor,
                    visitor_edits_extended_data => VisitorData, linetype_scale => LinetypeScale,
                    transparency => Transparency, material => Material, plot_style => PlotStyle
                }
                #[test] fn single_visibility() { single(KIND, Edit::Visibility); }
                #[test] fn single_values_edit() { single(KIND, Edit::ValuesReplace); }
                #[test] fn single_move() { single(KIND, Edit::MoveBlock); }
                #[test] fn control_untouched_borrowed_restored() { unchanged(KIND); }
                #[test] fn control_unedited_nan() { nan(KIND); }
                #[test] fn control_visitor_keeps_or_omits() { visitor_controls(KIND); }
                #[test] fn control_erased_by_all_apis() { erasures(KIND); }
                #[test] fn control_new_and_added_to_read_drawing() { new_entities(KIND); }
                #[test] fn control_other_version() { other_version(KIND); }
            }
        };
    }

    kinds!(unknown, Unknown);

    #[test]
    fn remaining_common_fields() {
        for edit in [
            Edit::Shadow, Edit::FullVisualStyle, Edit::FaceVisualStyle, Edit::EdgeVisualStyle,
            Edit::MaterialHandle, Edit::PlotStyleHandle, Edit::ColorBookHandle,
        ] {
            refuse(Kind::Unknown, edit);
        }
    }
    kinds!(format, Format);
    kinds!(print_config, PrintConfig);

    #[test] fn print_config_class_version() { refuse(Kind::PrintConfig, Edit::Version); }
    #[test] fn print_config_flag() { refuse(Kind::PrintConfig, Edit::Flag); }

    fn verbatim(doc: &CadDocument, source: &Source) {
        let h = source.handle;
        let output = save(doc);
        let objects = file_objects(&output);
        check_verbatim(&file_record(&objects, h), &source.raw, h, Route::File);
        let records = DwgWriter::encode_records(doc, [h]).expect("encode untouched stored entity");
        check_verbatim(&records[&h], &source.raw, h, Route::Single);
    }

    fn unchanged(kind: Kind) {
        let Input { source, .. } = input(kind, false);
        let mut doc = source.doc.clone();
        let h = source.handle;
        verbatim(&doc, &source);
        // The first save must not advance or invalidate the read baseline.
        verbatim(&doc, &source);
        assert!(doc.get_entity_mut(h).is_some());
        verbatim(&doc, &source);
        let was_invisible = doc.get_entity(h).unwrap().common().invisible;
        Edit::Visibility.apply(&mut doc, h);
        assert_ne!(doc.get_entity(h).unwrap().common().invisible, was_invisible);
        doc.get_entity_mut(h).unwrap().common_mut().invisible = was_invisible;
        verbatim(&doc, &source);
        let entity = doc.remove_entity_arc(h).unwrap();
        doc.restore_entity_arc(entity).expect("restore entity at the same handle");
        verbatim(&doc, &source);
    }

    fn nan(kind: Kind) {
        let Input { source, .. } = input(kind, true);
        let mut doc = source.doc.clone();
        verbatim(&doc, &source);
        assert!(doc.get_entity_mut(source.handle).is_some());
        verbatim(&doc, &source);
    }

    fn erased(doc: &CadDocument, h: Handle, sibling: Handle) {
        assert!(doc.get_entity(h).is_none());
        let bytes = save(doc);
        let objects = file_objects(&bytes);
        assert!(objects.offset_for(h.value()).is_none(), "erased entity {h} still indexed");
        assert!(owners(&objects, h).is_empty(), "block still lists erased entity {h}");
        assert!(objects.offset_for(sibling.value()).is_some());
        assert!(read(&bytes).get_entity(h).is_none());
        println!("erased entity {h} is absent in the index and block lists; {sibling} remains");
    }

    fn erasures(kind: Kind) {
        let Input { source, other, .. } = input(kind, false);
        let h = source.handle;
        let mut doc = source.doc.clone();
        assert!(doc.remove_entity(h).is_some());
        erased(&doc, h, other);
        let mut doc = source.doc.clone();
        assert!(doc.remove_entity_arc(h).is_some());
        assert!(doc.block_records.iter().any(|block| block.entity_handles.contains(&h)));
        erased(&doc, h, other);
        let mut doc = source.doc.clone();
        assert_eq!(doc.remove_entities([h]).len(), 1);
        erased(&doc, h, other);
        let mut doc = source.doc;
        const SHEET: &str = "Disposable test sheet";
        doc.add_layout(SHEET).unwrap();
        let entity = doc.remove_entity(h).unwrap();
        assert_eq!(doc.add_entity_to_layout(entity, SHEET).unwrap(), h);
        doc.remove_layout(SHEET).unwrap();
        erased(&doc, h, other);
    }

    fn visitor_controls(kind: Kind) {
        let Input { source, bytes, other } = input(kind, false);
        let h = source.handle;
        let unchanged = DwgReader::from_stream(Cursor::new(&bytes))
            .read_visiting(|_, e| Some(e)).expect("unchanged visitor read");
        verbatim(&unchanged, &source);
        let mut seen = false;
        let filtered = DwgReader::from_stream(Cursor::new(&bytes))
            .read_visiting(|_, e| {
                if e.common().handle == h {
                    seen = true;
                    None
                } else {
                    Some(e)
                }
            }).expect("filtered visitor read");
        assert!(seen);
        erased(&filtered, h, other);
    }

    fn new_entities(kind: Kind) {
        let mut fresh = CadDocument::with_version(DxfVersion::AC1032);
        let other = support(&mut fresh);
        let (h, expected) = add_stored_entity(&mut fresh, kind, other, false);
        let output = save(&fresh);
        check_verbatim(&file_record(&file_objects(&output), h), &expected, h, Route::File);
        let Input { source, other, .. } = input(kind, false);
        let mut doc = source.doc.clone();
        let (new, expected) = add_stored_entity(&mut doc, kind, other, false);
        let output = save(&doc);
        let objects = file_objects(&output);
        check_verbatim(&file_record(&objects, source.handle), &source.raw, source.handle, Route::File);
        check_verbatim(&file_record(&objects, new), &expected, new, Route::File);
        let saved = read(&output);
        kind.check(saved.get_entity(new).unwrap());
    }

    fn other_version(kind: Kind) {
        let Input { source, .. } = input(kind, false);
        let h = source.handle;
        let mut doc = source.doc;
        doc.version = DxfVersion::AC1027;
        Edit::Visibility.apply(&mut doc, h);
        if matches!(kind, Kind::PrintConfig) {
            let output = save(&doc);
            let saved = Source::read(&output, h);
            assert_eq!(saved.raw.version, DxfVersion::AC1027);
            assert!(preamble(&saved.raw).invisible);
            kind.check(saved.doc.get_entity(h).unwrap());
        } else {
            let err = DwgWriter::write_to_vec(&doc).expect_err("stored entity of another version");
            println!("{kind:?} cross-version error for {h}: {err}");
            assert!(identifies_handle(&err.to_string(), h));
            assert!(err.to_string().contains("compatible raw DWG data is required"));
        }
    }

    #[test]
    fn control_ordinary_entity_and_unstored_print_config_are_not_stored_only() {
        let line = EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 1.0, 2.0, 3.0));
        assert!(!stored_only(&line));
        let config = EntityType::Extended(Box::new(ExtendedEntity {
            common: Default::default(),
            data: ExtendedEntityData::LayoutPrintConfig(LayoutPrintConfigData::default()),
        }));
        assert!(!stored_only(&config));
    }

    #[cfg(feature = "arch")]
    #[test]
    fn control_toolset_wall_is_writable() {
        let Input { source, other, .. } = input(Kind::Wall, false);
        let h = source.handle;
        let mut doc = source.doc;
        Edit::Layer.apply(&mut doc, h);
        Edit::Layer.apply(&mut doc, other);
        let output = save(&doc);
        let objects = file_objects(&output);
        for target in [h, other] {
            let raw = file_record(&objects, target);
            assert_eq!(preamble(&raw).layer_handle, doc.layers.get(EDIT_LAYER).unwrap().handle.value());
        }
        let out = read(&output);
        Kind::Wall.check(out.get_entity(h).unwrap());
    }

    #[test]
    fn control_repository_unknown_entity_writes_without_edit() {
        let bytes = include_bytes!("fixtures/proxy_r13_r14/oda_r14.dwg");
        let doc = read(bytes);
        let h = Handle::from(0x32);
        let Some(EntityType::Unknown(entity)) = doc.get_entity(h) else { panic!("fixture's unknown entity"); };
        assert_eq!(entity.dxf_name, "SPDSNOTE");
        assert!(entity.raw_dwg_data.is_some());
        let output = save(&doc);
        let objects = file_objects(&output);
        assert_eq!(objects.dxf_version(), DxfVersion::AC1014);
        assert_eq!(preamble(&file_record(&objects, h)).common.handle, h.value());
        assert!(matches!(read(&output).get_entity(h), Some(EntityType::Unknown(_))));
    }

    #[test]
    fn recovery_does_not_hide_the_callers_layer_change() {
        use acadrust::io::recover::RecoverOutcome;
        let Input { source, bytes, .. } = input(Kind::Unknown, false);
        let h = source.handle;
        let mut outcome = DwgReader::from_stream(Cursor::new(&bytes)).read_with_stats().unwrap();
        Edit::Layer.apply(&mut outcome.document, h);
        let doc = RecoverOutcome::from_read_outcome(outcome).expect("repair read drawing").document;
        assert_eq!(doc.get_entity(h).unwrap().common().layer, EDIT_LAYER, "repair did not undo the caller's edit");
        refused_before_output(&doc,
            |output| observed_old(output, &source, Edit::Layer, h),
            |error| reason(Edit::Layer, h, h, error),
        );
    }

    #[test]
    fn control_repair_restores_the_read_owner() {
        use acadrust::audit::RepairAction;
        use acadrust::io::recover::RecoverOutcome;
        let Input { source, bytes, .. } = input(Kind::Unknown, false);
        let h = source.handle;
        let owner = source.doc.header.model_space_block_handle;
        let mut outcome = DwgReader::from_stream(Cursor::new(&bytes)).read_with_stats().unwrap();
        let common = outcome.document.get_entity_mut(h).unwrap().common_mut();
        assert_eq!(common.owner_handle, owner);
        common.owner_handle = Handle::NULL;
        let recovered = RecoverOutcome::from_read_outcome(outcome).expect("repair missing owner");
        assert!(recovered.repair.actions.iter().any(|action| {
            matches!(action, RepairAction::RepairBlockOwners { count } if *count > 0)
        }));
        assert_eq!(recovered.document.get_entity(h).unwrap().common().owner_handle, owner);
        println!("repair restored entity {h} to read-time owner {owner}");
        verbatim(&recovered.document, &source);
    }

    fn mismatched_owner_source() -> (Source, Vec<u8>, Handle) {
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        let sibling = support(&mut doc);
        let (h, expected) = add_stored_entity(&mut doc, Kind::Unknown, sibling, false);
        let destination = move_lists(&mut doc, h);
        assert_eq!(doc.get_entity(h).unwrap().common().owner_handle, doc.header.model_space_block_handle);
        let bytes = save(&doc);
        assert_eq!(owners(&file_objects(&bytes), h), [destination], "file lists the entity in the named block");
        let source = Source::read_checked(&bytes, h, |raw| {
            check_verbatim(raw, &expected, h, Route::File);
            let entity = preamble(raw);
            assert_eq!((entity.entity_mode, entity.owner_handle), (2, 0), "record says implicit model space");
        });
        let common = source.doc.get_entity(h).unwrap().common();
        assert_eq!(common.owner_handle, destination, "reader adopts the block list's owner");
        assert_eq!(common.entity_mode, Some(2), "reader retains the record's mode");
        println!("entity {h}: file lists owner {destination}, record says model space");
        (source, bytes, destination)
    }

    #[test]
    fn control_ordinary_read_of_mismatched_owner_keeps_record() {
        let (source, _, _) = mismatched_owner_source();
        verbatim(&source.doc, &source);
    }

    #[test]
    fn recovery_changes_mismatched_entity_mode() {
        let (source, bytes, destination) = mismatched_owner_source();
        let h = source.handle;
        let recovered = DwgReader::from_stream(Cursor::new(&bytes)).recover().expect("recover mismatched owner");
        let doc = recovered.document;
        let common = doc.get_entity(h).unwrap().common();
        assert_eq!(common.owner_handle, destination);
        assert_eq!(common.entity_mode, Some(0), "repair made the mode agree with the named block");
        println!("recovery changed entity {h} mode from implicit model space to explicit owner");
        refused_before_output(&doc, |output| observed_old(output, &source, Edit::PlacementMode, h),
            |error| reason(Edit::PlacementMode, h, h, error));
    }

    #[test]
    fn control_erasing_earlier_neighbour_does_not_move_entity() {
        let Input { source, other, .. } = input(Kind::Unknown, false);
        let h = source.handle;
        let mut doc = source.doc.clone();
        let members = &doc.block_records.get("*Model_Space").unwrap().entity_handles;
        assert!(members.iter().position(|e| *e == other).unwrap() < members.iter().position(|e| *e == h).unwrap());
        assert!(doc.remove_entity(other).is_some());
        verbatim(&doc, &source);
    }

    #[test]
    fn later_shard_still_refuses_an_edited_entity() {
        let Input { source, bytes, .. } = input(Kind::Unknown, false);
        let h = source.handle;
        let mut shard_index = 0;
        let mut found = None;
        DwgReader::from_stream(Cursor::new(bytes)).read_sharded(1, |shard| {
            if shard.document.get_entity(h).is_some() {
                assert!(found.replace((shard_index, shard.document)).is_none());
            }
            shard_index += 1;
            Ok(())
        }).unwrap();
        let (index, mut doc) = found.expect("opaque entity in a shard");
        assert!(index > 0, "edit a later shard, not the first");
        let common = doc.get_entity_mut(h).unwrap().common_mut();
        assert!(!common.invisible);
        common.invisible = true;
        refused_before_output(&doc, |output| observed_old(output, &source, Edit::Visibility, h),
            |error| reason(Edit::Visibility, h, h, error));
    }

    #[test]
    fn public_builder_still_refuses_an_edited_entity() {
        use acadrust::io::dwg::dwg_document_builder::DwgDocumentBuilder;
        let Input { source, bytes, .. } = input(Kind::Unknown, false);
        let h = source.handle;
        let mut doc = CadDocument::with_version(source.doc.version);
        doc.classes = source.doc.classes.clone();
        doc.header = source.doc.header.clone();
        assert!(doc.dwg_source_version.is_none(), "no document provenance was supplied to the builder");
        DwgDocumentBuilder::new(file_objects(&bytes)).build(&mut doc);
        let entity = doc.get_entity(h).unwrap();
        Kind::Unknown.check(entity);
        let EntityType::Unknown(unknown) = entity else { panic!("expected the builder's stored unknown entity"); };
        assert_eq!(unknown.dwg_source_version, Some(doc.version));
        verbatim(&doc, &source);
        Edit::Layer.apply(&mut doc, h);
        refused_before_output(&doc, |output| observed_old(output, &source, Edit::Layer, h),
            |error| reason(Edit::Layer, h, h, error));
    }

    #[test]
    fn legacy_unknown_entity_visibility_edit_is_refused() {
        let h = Handle::from(0x32);
        let mut source = Source::read(include_bytes!("fixtures/proxy_r13_r14/oda_r14.dwg"), h);
        assert_eq!(source.doc.version, DxfVersion::AC1014);
        assert!(stored_only(source.doc.get_entity(h).unwrap()));
        let old = preamble(&source.raw).invisible;
        let common = source.doc.get_entity_mut(h).unwrap().common_mut();
        assert_eq!(common.invisible, old);
        common.invisible = !old;
        refused_before_output(&source.doc, |output| {
            let raw = file_record(&file_objects(output), h);
            assert_eq!(preamble(&raw).invisible, old, "legacy written record still has old visibility");
            println!("legacy record {h}: old invisible={old}, requested {}", !old);
        }, |error| reason(Edit::Visibility, h, h, error));
    }

    #[test]
    fn control_reads_with_stats_shards_and_recovery_write_without_edit() {
        let Input { source, bytes, .. } = input(Kind::Unknown, false);
        let from_stats = DwgReader::from_stream(Cursor::new(&bytes)).read_with_stats().unwrap();
        verbatim(&from_stats.document, &source);
        let recovered = DwgReader::from_stream(Cursor::new(&bytes)).recover().unwrap();
        verbatim(&recovered.document, &source);
        let mut found = 0;
        let count = DwgReader::from_stream(Cursor::new(&bytes)).read_sharded(1, |shard| {
            if shard.document.get_entity(source.handle).is_some() {
                verbatim(&shard.document, &source);
                found += 1;
            } else {
                save(&shard.document);
            }
            Ok(())
        }).unwrap();
        assert!(count > 1, "exercise more than one shard");
        assert_eq!(found, 1);
    }
}

/// The one outcome of each place where the tests above take either a write that
/// holds the change or a refusal.
mod settled_outcomes {
    use super::*;

    const EDITS: [(Change, Way); 6] = [
        (Change::New, Way::Api), (Change::New, Way::Field), (Change::Item, Way::Api),
        (Change::Item, Way::Field), (Change::Remove, Way::Api), (Change::ValuesOnly, Way::Field),
    ];

    fn always_refused(kind: Opaque) {
        for (change, way) in EDITS {
            let (source, sibling) = opaque_source(kind, true);
            let (mut doc, h) = (source.doc, source.handle);
            change.apply(&mut doc, h, way);
            println!("{kind:?} {change:?}/{way:?}");
            refused_before_output(&doc, |_| {}, |error| check_refusal(error, h));
            let records = DwgWriter::encode_records(&doc, [h, sibling]).unwrap();
            assert!(!records.contains_key(&h), "single record of a refused object");
            assert!(records.contains_key(&sibling));
        }
    }

    #[test] fn incomplete_xrecord_is_refused() { always_refused(Opaque::IncompleteXRecord); }
    #[test] fn document_options_are_refused() { always_refused(Opaque::Csac); }
    #[test] fn registered_class_is_refused() { always_refused(Opaque::Registered); }
    #[test] fn unknown_object_is_refused() { always_refused(Opaque::Unknown); }

    #[cfg(feature = "arch")]
    #[test]
    fn toolset_object_is_written() {
        for seeded in [false, true] {
            for way in [Way::Api, Way::Field] {
                let (source, _) = opaque_source(Opaque::Toolset, seeded);
                let h = source.handle;
                let mut doc = source.doc.clone();
                let (name, expected) = Change::New.apply(&mut doc, h, way);
                for route in [Route::File, Route::Single] {
                    let (raw, reread) = source.write(&doc, route);
                    check_values(&raw, reread.as_ref().unwrap_or(&doc), h, name, expected.as_deref(), route);
                    assert_eq!(opaque_body(&raw), opaque_body(&source.raw));
                }
            }
        }
    }

    // A record a caller brings along may hold data the document has not read.
    #[cfg(feature = "arch")]
    #[test]
    fn toolset_object_gives_way_to_the_callers_record() {
        let (source, sibling) = opaque_source(Opaque::Toolset, false);
        let mut doc = source.doc;
        let (h, extension) = (doc.allocate_handle(), doc.allocate_handle());
        add_dictionary(&mut doc, extension, h);
        let ObjectType::Arch(mut object) = doc.objects[&source.handle].clone() else {
            panic!("toolset object");
        };
        let code = doc.classes.get_by_name(&object.dxf_name).unwrap().class_number;
        let raw = class_record(&doc, code, h, extension, sibling, true, |w| w.write_bytes(PAYLOAD));
        object.handle = h;
        object.xdictionary_handle = Some(extension);
        object.raw_dwg_data = Some(raw.data.clone());
        object.raw_dwg_handle_bits = raw.handle_bits;
        doc.objects.insert(h, ObjectType::Arch(object));
        doc.named_objects_dictionary_mut().unwrap().add_entry("Added toolset object", h);
        check_verbatim(&file_record(&file_objects(&save(&doc)), h), &raw, h, Route::File);
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        let out = Source::read(&save(&doc), h);
        check_values(&out.raw, &out.doc, h, ORIGINAL, Some(&ADDED), Route::File);
        assert_eq!(opaque_body(&out.raw), opaque_body(&raw));
    }

    // An object brought along with the data its own bytes hold loses nothing.
    #[test]
    fn added_unknown_object_with_its_own_data_is_written() {
        let (source, sibling) = opaque_source(Opaque::Unknown, false);
        let mut doc = source.doc;
        let (h, extension) = (doc.allocate_handle(), doc.allocate_handle());
        add_dictionary(&mut doc, extension, h);
        let name = "TEST_OPAQUE_OBJECT";
        let code = doc.classes.get_by_name(name).unwrap().class_number;
        let raw = class_record(&doc, code, h, extension, sibling, true, |w| w.write_bytes(PAYLOAD));
        opaque_carrier(&mut doc, h, name, &raw);
        doc.named_objects_dictionary_mut().unwrap().add_entry("Added object", h);
        for way in [Way::Field, Way::Api] {
            put(&mut doc, h, ORIGINAL, &OLD, way);
            check_verbatim(&file_record(&file_objects(&save(&doc)), h), &raw, h, Route::File);
            let single = DwgWriter::encode_records(&doc, [h]).unwrap().remove(&h).unwrap();
            check_verbatim(&single, &raw, h, Route::Single);
        }
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Field);
        refused_before_output(&doc, |_| {}, |error| check_refusal(error, h));
    }

    fn drawing(version: DxfVersion, name: &str) -> (CadDocument, Handle) {
        let mut doc = CadDocument::with_version(version);
        let h = doc.allocate_handle();
        let root = doc.header.named_objects_dict_handle;
        add_dictionary(&mut doc, h, root);
        doc.named_objects_dictionary_mut().unwrap().add_entry("Test dictionary", h);
        if doc.app_ids.get(name).is_none() {
            register(&mut doc, name);
        }
        (doc, h)
    }

    fn names_both(error: &str, h: Handle, name: &str) {
        assert!(identifies_handle(error, h) && error.contains(name), "handle and application: {error}");
    }

    fn no_single_record(doc: &CadDocument, h: Handle) {
        assert!(!DwgWriter::encode_records(doc, [h]).unwrap().contains_key(&h));
    }

    // The bytes name a handle that no application had when the record was set,
    // so setting it did not drop them.
    #[test]
    fn undecodable_bytes_before_the_record_are_refused() {
        let kind = Compared::Dynamic;
        let (bytes, h) = kind.fixture();
        let mut doc = read(bytes);
        let id = doc.allocate_handle();
        let raw = inject_blocks(&file_record(&file_objects(bytes), h), &[(id, BAD_EED)]);
        opaque_carrier(&mut doc, h, kind.name(), &raw);
        let mut doc = read(&save(&doc));
        kind.check_kind(&doc, h);
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        register_at(&mut doc, ORIGINAL, id);
        refused_before_output(&doc, |output| {
            let out = Source::read(output, h);
            check_values(&out.raw, &out.doc, h, ORIGINAL, Some(&ADDED), Route::File);
        }, |error| {
            names_both(error, h, ORIGINAL);
            assert!(error.contains("cannot decode"), "{error}");
        });
        no_single_record(&doc, h);
        // Set again now that the application is registered, it is saved.
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        let out = Source::read(&save(&doc), h);
        check_values(&out.raw, &out.doc, h, ORIGINAL, Some(&ADDED), Route::File);
    }

    #[test]
    fn record_too_long_with_the_writers_own_value_is_refused() {
        const NAME: &str = "AcAecLayerStandard";
        let (mut doc, _) = drawing(DxfVersion::AC1032, NAME);
        let h = doc.layers.get("0").unwrap().handle;
        put(&mut doc, h, NAME, &[XDataValue::BinaryData(vec![0x5A; 32_000])], Way::Api);
        save(&doc);
        doc.layers.get_mut("0").unwrap().description = "d".repeat(400);
        no_single_record(&doc, h);
        refused_before_output(&doc, |output| {
            let out = Source::read(output, h);
            assert!(!blocks(&out.raw, h).is_empty(), "the record was left out");
        }, |error| {
            names_both(error, h, NAME);
            assert!(error.contains("writes no such record there"), "{error}");
        });
    }

    // The layer's number goes to the head of this data. With the record behind
    // it the data is too long, and the number alone would be a silent loss.
    #[test]
    fn record_too_long_with_a_layers_transparency_is_refused() {
        const NAME: &str = "AcCmTransparency";
        let (mut doc, _) = drawing(DxfVersion::AC1032, NAME);
        let h = doc.layers.get("0").unwrap().handle;
        let values = [XDataValue::BinaryData(vec![0x5A; 127 * 255 + 126])];
        put(&mut doc, h, NAME, &values, Way::Api);
        let out = Source::read(&save(&doc), h);
        assert_eq!(blocks(&out.raw, h).iter().map(|(_, bytes)| bytes.len()).max(), Some(32_767));
        doc.layers.get_mut("0").unwrap().transparency = acadrust::types::Transparency::T_50;
        refused_before_output(&doc, |output| {
            let out = Source::read(output, h);
            let longest = blocks(&out.raw, h).iter().map(|(_, bytes)| bytes.len()).max();
            assert!(longest > Some(32_000), "the record was left out: {longest:?}");
        }, |error| {
            names_both(error, h, NAME);
            assert!(error.contains("writes no such record there"), "{error}");
        });
        no_single_record(&doc, h);
    }

    #[test]
    fn record_too_long_by_itself_is_refused_without_packing_too() {
        // 127 items of 255 bytes and one of 127, each behind a code and a
        // length: 32,768 bytes, one more than a file can hold.
        let longest = 127 * 255 + 126;
        let (mut doc, h) = drawing(DxfVersion::AC1021, ORIGINAL);
        put(&mut doc, h, ORIGINAL, &[XDataValue::BinaryData(vec![0x5A; longest])], Way::Api);
        let mut output = Cursor::new(Vec::new());
        DwgWriter::write_to_writer_no_lz77(&mut output, &doc).expect("the longest record");
        let out = Source::read(output.get_ref(), h);
        assert_eq!(blocks(&out.raw, h)[0].1.len(), 32_767);
        put(&mut doc, h, ORIGINAL, &[XDataValue::BinaryData(vec![0x5A; longest + 1])], Way::Api);
        refused_before_output(&doc, |_| {}, |error| names_both(error, h, ORIGINAL));
        no_single_record(&doc, h);
    }

    // Data that nobody set through the function: the writer without packing
    // refuses what the ordinary one does, and no longer leaves it out.
    #[test]
    fn data_too_long_is_refused_without_packing_wherever_it_stands() {
        let longest = 127 * 255 + 126;
        for on_entity in [false, true] {
            let (mut doc, mut h) = drawing(DxfVersion::AC1021, ORIGINAL);
            if on_entity {
                h = sample_line(&mut doc);
            }
            let set = |doc: &mut CadDocument, length| {
                let values = [XDataValue::BinaryData(vec![0x5A; length])];
                if on_entity {
                    let common = doc.get_entity_mut(h).unwrap().common_mut();
                    common.extended_data.upsert_record(record(ORIGINAL, &values));
                } else {
                    put(doc, h, ORIGINAL, &values, Way::Field);
                }
            };
            set(&mut doc, longest);
            let mut output = Cursor::new(Vec::new());
            DwgWriter::write_to_writer_no_lz77(&mut output, &doc).unwrap();
            assert_eq!(blocks(&file_record(&file_objects(output.get_ref()), h), h)[0].1.len(), 32_767);
            set(&mut doc, longest + 1);
            refused_before_output(&doc, |_| {}, |error| names_both(error, h, ORIGINAL));
        }
    }

    // Before AC1021 a text's length is one byte, and counts the bytes written
    // and not the letters. A longer text would leave data that is malformed.
    #[test]
    fn text_too_long_for_an_older_format_is_refused() {
        let layer_app = "AcCmTransparency";
        // A letter that code page 1252 does not hold takes seven bytes.
        let fits = ["t".repeat(255), "\u{15F}".repeat(36)];
        let too_long = ["t".repeat(256), "\u{15F}".repeat(40)];
        let values = |text: &String| vec![XDataValue::Integer16(3), XDataValue::String(text.clone())];
        let held = |doc: &CadDocument, h, name| {
            read(&save(doc)).object_xdata(h).unwrap().get_record(name).unwrap().values.clone()
        };
        for (name, on_layer) in [(ORIGINAL, false), (layer_app, true)] {
            let (mut doc, mut h) = drawing(DxfVersion::AC1018, name);
            if on_layer {
                h = doc.layers.get("0").unwrap().handle;
            }
            for text in &fits {
                put(&mut doc, h, name, &values(text), Way::Api);
                assert_eq!(held(&doc, h, name), values(text));
            }
            for text in &too_long {
                doc.version = DxfVersion::AC1018;
                put(&mut doc, h, name, &values(text), Way::Api);
                refused_before_output(&doc, |_| {}, |error| {
                    names_both(error, h, name);
                    assert!(error.contains("a text in extended data is longer than the 255 bytes"), "{error}");
                });
                no_single_record(&doc, h);
                doc.version = DxfVersion::AC1021;
                assert_eq!(held(&doc, h, name), values(text));
            }
        }
    }

    // A layer's description takes the place of the second text there. What it
    // replaces is not written, so its length refuses nothing.
    #[test]
    fn long_text_under_a_layers_description_is_refused_only_if_it_is_written() {
        const NAME: &str = "AcAecLayerStandard";
        for long in ["t".repeat(256), "\u{15F}".repeat(40)] {
            let (mut doc, _) = drawing(DxfVersion::AC1018, NAME);
            let layer = doc.layers.get_mut("0").unwrap();
            layer.description = "short".into();
            let h = layer.handle;
            let text = |text: &str| XDataValue::String(text.into());
            put(&mut doc, h, NAME, &[text(""), text(&long), text("third")], Way::Api);
            let out = read(&save(&doc));
            assert_eq!(out.object_xdata(h).unwrap().get_record(NAME).unwrap().values, [
                text(""), text("short"), text("third"),
            ]);
            put(&mut doc, h, NAME, &[text(""), text("second"), text(&long)], Way::Api);
            refused_before_output(&doc, |_| {}, |error| {
                names_both(error, h, NAME);
                assert!(error.contains("a text in extended data is longer than the 255 bytes"), "{error}");
            });
            no_single_record(&doc, h);
        }
    }

    // The file gives the application a handle, on the copy it is written from.
    // A single record could only name one that the document does not hold.
    #[test]
    fn single_record_waits_for_the_applications_handle() {
        for added_without_handle in [false, true] {
            for way in [Way::Api, Way::Field] {
                let (mut doc, h) = drawing(DxfVersion::AC1032, ORIGINAL);
                let line = sample_line(&mut doc);
                put(&mut doc, h, NEW, &ADDED, way);
                if added_without_handle {
                    doc.app_ids.add(AppId::new(NEW)).unwrap();
                } else {
                    let common = doc.get_entity_mut(line).unwrap().common_mut();
                    common.extended_data.upsert_record(record(NEW, &GUARD));
                }
                let out = Source::read(&save(&doc), h);
                check_values(&out.raw, &out.doc, h, NEW, Some(&ADDED), Route::File);
                let records = DwgWriter::encode_records(&doc, [h, line]).unwrap();
                assert!(!records.contains_key(&h), "a record without its data or with a strange handle");
                assert!(records.contains_key(&line));
                if added_without_handle {
                    let handle = doc.allocate_handle();
                    doc.app_ids.get_mut(NEW).unwrap().handle = handle;
                } else {
                    register(&mut doc, NEW);
                }
                let single = DwgWriter::encode_records(&doc, [h]).unwrap().remove(&h).unwrap();
                check_values(&single, &doc, h, NEW, Some(&ADDED), Route::Single);
            }
        }
    }

    #[test]
    fn record_on_a_table_itself_is_saved() {
        let (mut doc, _) = drawing(DxfVersion::AC1032, ORIGINAL);
        let h = doc.layers.handle();
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        let output = save(&doc);
        check_values(&file_record(&file_objects(&output), h), &doc, h, ORIGINAL, Some(&ADDED), Route::File);
    }

    // The writer gives a handle to one record, and entities come first.
    #[test]
    fn object_whose_handle_an_entity_has_is_refused() {
        let (mut doc, h) = drawing(DxfVersion::AC1032, ORIGINAL);
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 1.0, 1.0, 0.0);
        line.common.handle = h;
        // The drawing takes no entity under a handle that an object holds.
        let dictionary = doc.objects.remove(&h).unwrap();
        doc.add_entity(EntityType::Line(line)).unwrap();
        doc.objects.insert(h, dictionary);
        assert!(doc.get_entity(h).is_some() && doc.objects.contains_key(&h));
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        refused_before_output(&doc, |_| {}, |error| names_both(error, h, ORIGINAL));
    }

    #[cfg(feature = "serde")]
    #[test]
    fn document_without_a_set_record_is_stored_as_before() {
        let (mut doc, h) = drawing(DxfVersion::AC1032, ORIGINAL);
        let noted = |doc: &CadDocument| {
            serde_json::to_value(doc).unwrap().as_object().unwrap().contains_key("xdata_notes")
        };
        assert!(!noted(&doc));
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Field);
        assert!(!noted(&doc));
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
        assert!(noted(&doc));
        remove(&mut doc, h, ORIGINAL, Way::Api);
        assert!(!noted(&doc));
    }

    // An object that cannot be written has no single record, whatever was set
    // on it, and the others asked for beside it are answered.
    #[cfg(feature = "arch")]
    #[test]
    fn single_records_leave_out_a_toolset_object_that_cannot_be_written() {
        for bytes_are_gone in [true, false] {
            for way in [Way::Api, Way::Field] {
                let (source, line) = opaque_source(Opaque::Toolset, false);
                let (mut doc, h) = (source.doc, source.handle);
                put(&mut doc, h, ORIGINAL, &ADDED, way);
                if bytes_are_gone {
                    let Some(ObjectType::Arch(object)) = doc.objects.get_mut(&h) else {
                        panic!("toolset object");
                    };
                    object.raw_dwg_data = None;
                } else {
                    doc.version = DxfVersion::AC1018;
                }
                let records = DwgWriter::encode_records(&doc, [h, line]).unwrap();
                assert!(!records.contains_key(&h) && records.contains_key(&line));
            }
        }
    }

    // Any text a caller sets is a text. These are the ones that stand for a
    // text that is too long while the writer is asked what it would write.
    #[test]
    fn short_control_characters_are_saved_as_text() {
        for version in [DxfVersion::AC1018, DxfVersion::AC1032] {
            let (mut doc, h) = drawing(version, ORIGINAL);
            let values = ["\u{1}too long\u{1}", "\u{1}", "\u{2}"].map(|text| XDataValue::String(text.into()));
            put(&mut doc, h, ORIGINAL, &values, Way::Api);
            let out = Source::read(&save(&doc), h);
            check_values(&out.raw, &out.doc, h, ORIGINAL, Some(&values), Route::File);
            let single = DwgWriter::encode_records(&doc, [h]).unwrap().remove(&h).unwrap();
            check_values(&single, &doc, h, ORIGINAL, Some(&values), Route::Single);
        }
        // Beside a text that a layer's description replaces, too.
        const NAME: &str = "AcAecLayerStandard";
        let (mut doc, _) = drawing(DxfVersion::AC1018, NAME);
        let layer = doc.layers.get_mut("0").unwrap();
        layer.description = "\u{1}".into();
        let h = layer.handle;
        let values = ["", &"t".repeat(256), "\u{1}", "\u{2}"].map(|text| XDataValue::String(text.into()));
        put(&mut doc, h, NAME, &values, Way::Api);
        let out = read(&save(&doc));
        let written = out.object_xdata(h).unwrap().get_record(NAME).unwrap();
        assert_eq!(written.values, ["", "\u{1}", "\u{1}", "\u{2}"].map(|text| XDataValue::String(text.into())));
    }

    // The writers without packing give an application no handle.
    #[test]
    fn application_without_a_handle_is_refused_without_packing() {
        let (mut doc, h) = drawing(DxfVersion::AC1021, ORIGINAL);
        doc.app_ids.add(AppId::new(NEW)).unwrap();
        put(&mut doc, h, NEW, &ADDED, Way::Api);
        let out = Source::read(&save(&doc), h);
        assert!(!app(&out.doc, NEW).is_null());
        check_values(&out.raw, &out.doc, h, NEW, Some(&ADDED), Route::File);
        let path = ExistingFile::new();
        let mut stream = Cursor::new(Vec::new());
        for result in [
            DwgWriter::write_to_file_no_lz77(&path.0, &doc),
            DwgWriter::write_to_writer_no_lz77(&mut stream, &doc),
        ] {
            let error = result.unwrap_err().to_string();
            names_both(&error, h, NEW);
            assert!(error.contains("without a handle"), "{error}");
        }
        assert_eq!(path.bytes(), ExistingFile::CONTENT);
        assert!(stream.get_ref().is_empty());
        let handle = doc.allocate_handle();
        doc.app_ids.get_mut(NEW).unwrap().handle = handle;
        DwgWriter::write_to_writer_no_lz77(&mut stream, &doc).unwrap();
        let raw = file_record(&file_objects(stream.get_ref()), h);
        check_values(&raw, &doc, h, NEW, Some(&ADDED), Route::File);
    }

    // The writer stores a layer as its handle, and none for a name no layer
    // has: the value would come back empty.
    #[test]
    fn value_that_names_a_missing_layer_is_refused() {
        const LAYER: &str = "Test named layer";
        let (mut doc, h) = drawing(DxfVersion::AC1021, ORIGINAL);
        let unpacked = |doc: &CadDocument| {
            let mut stream = Cursor::new(Vec::new());
            let result = DwgWriter::write_to_writer_no_lz77(&mut stream, doc);
            result.map(|()| stream.into_inner())
        };
        let line = sample_line(&mut doc);
        let values = [XDataValue::Integer16(4), XDataValue::LayerName(LAYER.into())];
        put(&mut doc, h, ORIGINAL, &values, Way::Api);
        refused_before_output(&doc, |_| {}, |error| {
            names_both(error, h, ORIGINAL);
            assert!(error.contains(LAYER), "{error}");
        });
        let records = DwgWriter::encode_records(&doc, [h, line]).unwrap();
        assert!(!records.contains_key(&h) && records.contains_key(&line));
        // The ordinary writer gives a layer its handle. The one without packing
        // does not, and the document has none for a single record to name.
        doc.layers.add(acadrust::tables::Layer::new(LAYER)).unwrap();
        let out = Source::read(&save(&doc), h);
        check_values(&out.raw, &out.doc, h, ORIGINAL, Some(&values), Route::File);
        no_single_record(&doc, h);
        let error = unpacked(&doc).unwrap_err().to_string();
        names_both(&error, h, ORIGINAL);
        assert!(error.contains(LAYER), "{error}");
        let handle = doc.allocate_handle();
        doc.layers.get_mut(LAYER).unwrap().handle = handle;
        // An empty name is no layer's and comes back as it is.
        for values in [&values[..], &[XDataValue::LayerName(String::new())]] {
            put(&mut doc, h, ORIGINAL, values, Way::Api);
            let out = read(&save(&doc));
            assert_eq!(decoded(&out, h, ORIGINAL), Some(values));
            let raw = file_record(&file_objects(&unpacked(&doc).unwrap()), h);
            let single = DwgWriter::encode_records(&doc, [h]).unwrap().remove(&h).unwrap();
            assert_eq!(blocks(&raw, h), blocks(&single, h));
            let layer = if values.len() == 1 { Handle::NULL } else { handle };
            assert!(blocks(&single, h)[0].1.ends_with(&layer.value().to_be_bytes()));
        }
        // Data nobody set through the function is written as it was.
        doc.remove_object_xdata_record(h, ORIGINAL);
        put(&mut doc, h, ORIGINAL, &[XDataValue::LayerName("No such layer".into())], Way::Field);
        let out = read(&save(&doc));
        assert_eq!(decoded(&out, h, ORIGINAL), Some(&[XDataValue::LayerName(String::new())][..]));
    }

    // Its own bytes stand for an object that was brought along only where they
    // hold the document's data: all of it, in its order, and no more.
    #[test]
    fn added_unknown_object_with_other_data_in_its_bytes_is_refused() {
        for documents in [&[ORIGINAL, OTHER][..], &[ORIGINAL], &[OTHER], &[OTHER, ORIGINAL]] {
            let (source, sibling) = opaque_source(Opaque::Unknown, false);
            let mut doc = source.doc;
            let other = register(&mut doc, OTHER);
            let (h, extension) = (doc.allocate_handle(), doc.allocate_handle());
            add_dictionary(&mut doc, extension, h);
            let name = "TEST_OPAQUE_OBJECT";
            let code = doc.classes.get_by_name(name).unwrap().class_number;
            let raw = class_record(&doc, code, h, extension, sibling, true, |w| w.write_bytes(PAYLOAD));
            let raw = inject_blocks(&raw, &[(other, OLD_EED)]);
            assert_eq!(blocks(&raw, h).iter().map(|(app, _)| *app).collect::<Vec<_>>(), [
                app(&doc, ORIGINAL).value(), other.value(),
            ]);
            opaque_carrier(&mut doc, h, name, &raw);
            doc.named_objects_dictionary_mut().unwrap().add_entry("Added object", h);
            // The bytes alone.
            check_verbatim(&file_record(&file_objects(&save(&doc)), h), &raw, h, Route::File);
            for name in documents {
                put(&mut doc, h, name, &OLD, Way::Field);
            }
            if documents == [ORIGINAL, OTHER] {
                check_verbatim(&file_record(&file_objects(&save(&doc)), h), &raw, h, Route::File);
                let single = DwgWriter::encode_records(&doc, [h]).unwrap().remove(&h).unwrap();
                check_verbatim(&single, &raw, h, Route::Single);
            } else {
                refused_before_output(&doc, |_| {}, |error| check_refusal(error, h));
                no_single_record(&doc, h);
            }
        }
    }

    /// A drawing with an object of an unknown kind that was brought along, with
    /// the data `OLD` in its own bytes under `application`, where there is one.
    fn imported(version: DxfVersion, application: Option<Handle>) -> (CadDocument, Handle, RawRecord) {
        let (mut doc, reference) = drawing(version, ORIGINAL);
        let (h, extension) = (doc.allocate_handle(), doc.allocate_handle());
        add_dictionary(&mut doc, extension, h);
        let name = "TEST_OPAQUE_OBJECT";
        let code = register_class(&mut doc, name, "TestOpaqueObject");
        // The record's data goes under the handle that this application has.
        let own = app(&doc, ORIGINAL);
        doc.app_ids.get_mut(ORIGINAL).unwrap().handle = application.unwrap_or(own);
        let has_data = application.is_some();
        let raw = class_record(&doc, code, h, extension, reference, has_data, |w| w.write_bytes(PAYLOAD));
        doc.app_ids.get_mut(ORIGINAL).unwrap().handle = own;
        opaque_carrier(&mut doc, h, name, &raw);
        doc.named_objects_dictionary_mut().unwrap().add_entry("Added object", h);
        (doc, h, raw)
    }

    // The document can keep an object's data as bytes in its field as well.
    #[test]
    fn added_unknown_object_with_bytes_in_the_field_is_held_against_them() {
        let id = app(&drawing(DxfVersion::AC1032, ORIGINAL).0, ORIGINAL);
        for is_in_record in [false, true] {
            let (mut doc, h, raw) = imported(DxfVersion::AC1032, is_in_record.then_some(id));
            assert_eq!(app(&doc, ORIGINAL), id);
            check_verbatim(&file_record(&file_objects(&save(&doc)), h), &raw, h, Route::File);
            doc.object_xdata.entry(h).or_default().raw_dwg_eed.push((id.value(), OLD_EED.to_vec()));
            if is_in_record {
                // The one block answers for the bytes, and for the same as values.
                for with_values in [false, true] {
                    if with_values {
                        put(&mut doc, h, ORIGINAL, &OLD, Way::Field);
                    }
                    check_verbatim(&file_record(&file_objects(&save(&doc)), h), &raw, h, Route::File);
                    let single = DwgWriter::encode_records(&doc, [h]).unwrap().remove(&h).unwrap();
                    check_verbatim(&single, &raw, h, Route::Single);
                }
            } else {
                refused_before_output(&doc, |_| {}, |error| check_refusal(error, h));
                no_single_record(&doc, h);
            }
        }
    }

    // Data in an object's own bytes that names no application is under none,
    // though an application without a handle has the same number.
    #[test]
    fn imported_data_under_no_application_is_refused() {
        for way in [Way::Field, Way::Api] {
            let (mut doc, h, _) = imported(DxfVersion::AC1021, Some(Handle::NULL));
            doc.app_ids.add(AppId::new(NEW)).unwrap();
            put(&mut doc, h, NEW, &OLD, way);
            refused_before_output(&doc, |_| {}, |error| {
                names_both(error, h, NEW);
                assert!(error.contains("without a handle"), "{error}");
            });
            no_single_record(&doc, h);

            let id = app(&doc, ORIGINAL);
            let (mut doc, h, _) = imported(DxfVersion::AC1021, Some(id));
            assert_eq!(app(&doc, ORIGINAL), id);
            // As it is written from its bytes alone.
            let raw = file_record(&file_objects(&save(&doc)), h);
            assert_eq!(blocks(&raw, h), [(id.value(), OLD_EED.to_vec())]);
            put(&mut doc, h, ORIGINAL, &OLD, way);
            check_verbatim(&file_record(&file_objects(&save(&doc)), h), &raw, h, Route::File);
            let mut stream = Cursor::new(Vec::new());
            DwgWriter::write_to_writer_no_lz77(&mut stream, &doc).unwrap();
            check_verbatim(&file_record(&file_objects(stream.get_ref()), h), &raw, h, Route::File);
        }
    }

    // The style's own group takes the place of the record's, and an item more
    // in that has none. The record is short, so its length is not the reason.
    #[test]
    fn record_that_a_style_mark_replaces_is_refused_for_what_it_is() {
        const NAME: &str = "AcadAnnotative";
        let (mut doc, _) = drawing(DxfVersion::AC1032, NAME);
        let style = doc.text_styles.get_mut("Standard").unwrap();
        style.annotative = true;
        let h = style.handle;
        let group = |numbers: &[i16]| {
            let mut values = vec![XDataValue::String("AnnotativeData".into()), XDataValue::ControlString("{".into())];
            values.extend(numbers.iter().map(|number| XDataValue::Integer16(*number)));
            values.push(XDataValue::ControlString("}".into()));
            values
        };
        put(&mut doc, h, NAME, &group(&[1, 1, 7]), Way::Api);
        refused_before_output(&doc, |_| {}, |error| {
            names_both(error, h, NAME);
            assert!(error.contains("its own value") && !error.contains("32,767"), "{error}");
        });
        put(&mut doc, h, NAME, &group(&[1, 1]), Way::Api);
        save(&doc);
    }

    // A file declares the class. A single record would state a class that the
    // document does not have. One of an object nobody changed is what it was.
    #[test]
    fn single_record_waits_for_the_objects_class() {
        const CLASS: &str = "TEST_REGISTERED_OBJECT";
        for is_read in [false, true] {
            for way in [Way::Api, Way::Field] {
                let (mut doc, _) = drawing(DxfVersion::AC1032, ORIGINAL);
                if is_read {
                    doc = read(&save(&doc));
                }
                let (line, h) = (sample_line(&mut doc), doc.allocate_handle());
                doc.objects.insert(h, ObjectType::RegisteredClass(Box::new(RegisteredClassObject {
                    handle: h,
                    owner: doc.header.named_objects_dict_handle,
                    dxf_name: CLASS.into(),
                    cpp_class_name: "TestRegisteredObject".into(),
                    properties: vec![acadrust::objects::SemanticProperty {
                        subclass: "TestRegisteredObject".into(),
                        code: 70,
                        value: acadrust::objects::SemanticPropertyValue::Int16(5),
                    }],
                    ..Default::default()
                })));
                doc.named_objects_dictionary_mut().unwrap().add_entry("Registered object", h);
                let class_of = |raw: &RawRecord| {
                    let (reader, code, mut body) = record_reader(raw);
                    reader.read_common_non_entity_data(&mut body, code);
                    body.read_bit_long()
                };
                let unchanged = DwgWriter::encode_records(&doc, [h]).unwrap();
                assert_eq!(unchanged.get(&h).map(class_of), is_read.then_some(0));
                put(&mut doc, h, ORIGINAL, &ADDED, way);
                assert!(doc.classes.get_by_name(CLASS).is_none());
                let out = Source::read(&save(&doc), h);
                check_values(&out.raw, &out.doc, h, ORIGINAL, Some(&ADDED), Route::File);
                let records = DwgWriter::encode_records(&doc, [h, line]).unwrap();
                assert!(!records.contains_key(&h) && records.contains_key(&line));
                let class = register_class(&mut doc, CLASS, "TestRegisteredObject");
                let single = DwgWriter::encode_records(&doc, [h]).unwrap().remove(&h).unwrap();
                assert_eq!(class_of(&single), i32::from(class));
                check_values(&single, &doc, h, ORIGINAL, Some(&ADDED), Route::Single);
            }
        }
    }

    // An annotative context is not held against the read, so a change of its
    // data cannot be told. With data it waits for its class, without any it is
    // answered as ever.
    #[test]
    fn copied_context_with_data_waits_for_its_class() {
        use acadrust::objects::{ObjectContextData, ObjectContextKind};

        let (doc, _) = drawing(DxfVersion::AC1032, ORIGINAL);
        let mut doc = read(&save(&doc));
        let (line, h) = (sample_line(&mut doc), doc.allocate_handle());
        let context = ObjectContextData {
            handle: h,
            owner_handle: doc.header.named_objects_dict_handle,
            reactors: Vec::new(),
            xdictionary_handle: None,
            class_version: 4,
            has_file_to_extension_dictionary: true,
            uses_legacy_mleader_context_base: false,
            is_default: false,
            scale: Handle::NULL,
            kind: ObjectContextKind::AnnotScale,
        };
        let name = context.class_name();
        let others: Vec<DxfClass> =
            doc.classes.iter().filter(|class| class.dxf_name != name).cloned().collect();
        doc.classes.clear();
        for class in others {
            doc.classes.push_preserving(class);
        }
        assert!(doc.classes.get_by_name(name).is_none());
        doc.objects.insert(h, ObjectType::ObjectContextData(Box::new(context)));
        doc.named_objects_dictionary_mut().unwrap().add_entry("Copied context", h);
        let class_of = |raw: &RawRecord| record_reader(raw).1;

        let without_data = DwgWriter::encode_records(&doc, [h]).unwrap();
        assert_eq!(without_data.get(&h).map(class_of), Some(0));
        put(&mut doc, h, ORIGINAL, &ADDED, Way::Field);
        let out = Source::read(&save(&doc), h);
        check_values(&out.raw, &out.doc, h, ORIGINAL, Some(&ADDED), Route::File);
        let records = DwgWriter::encode_records(&doc, [h, line]).unwrap();
        assert!(!records.contains_key(&h) && records.contains_key(&line));
        let class = register_class(&mut doc, name, "AcDbAnnotScaleObjectContextData");
        let single = DwgWriter::encode_records(&doc, [h]).unwrap().remove(&h).unwrap();
        assert_eq!(class_of(&single), class);
        check_values(&single, &doc, h, ORIGINAL, Some(&ADDED), Route::Single);

        // One that was read with its data and that nobody touched waits as well.
        let mut doc = read(&save(&doc));
        assert!(matches!(doc.objects.get(&h), Some(ObjectType::ObjectContextData(_))));
        assert!(DwgWriter::encode_records(&doc, [h]).unwrap().contains_key(&h));
        doc.classes.clear();
        no_single_record(&doc, h);
    }

    // A file holds no entity of an external reference's block, so such an
    // entity takes no object's handle.
    #[test]
    fn entity_of_an_external_reference_takes_no_handle() {
        for is_xref in [false, true] {
            let (mut doc, h) = drawing(DxfVersion::AC1032, ORIGINAL);
            let mut block = acadrust::tables::BlockRecord::new("Test block");
            block.handle = doc.allocate_handle();
            block.block_entity_handle = doc.allocate_handle();
            block.block_end_handle = doc.allocate_handle();
            block.flags.is_xref = is_xref;
            if is_xref {
                block.xref_path = "reference.dwg".into();
            }
            let owner = block.handle;
            doc.block_records.add(block).unwrap();
            let mut line = Line::from_coords(0.0, 0.0, 0.0, 1.0, 1.0, 0.0);
            line.common.handle = h;
            line.common.owner_handle = owner;
            // The drawing takes no entity under a handle that an object holds.
            let dictionary = doc.objects.remove(&h).unwrap();
            doc.add_entity(EntityType::Line(line)).unwrap();
            doc.objects.insert(h, dictionary);
            assert_eq!(doc.block_records.get("Test block").unwrap().entity_handles, [h]);
            assert!(doc.objects.contains_key(&h));
            put(&mut doc, h, ORIGINAL, &ADDED, Way::Api);
            if is_xref {
                let out = Source::read(&save(&doc), h);
                assert!(matches!(out.doc.objects.get(&h), Some(ObjectType::Dictionary(_))));
                check_values(&out.raw, &out.doc, h, ORIGINAL, Some(&ADDED), Route::File);
            } else {
                refused_before_output(&doc, |_| {}, |error| names_both(error, h, ORIGINAL));
            }
        }
    }
}

/// An entity kept as stored bytes, on a layer that is renamed or replaced: the
/// bytes name the layer by its handle.
mod kept_entities {
    use super::*;
    use acadrust::entities::{
        EntityCommon, ExtendedEntity, ExtendedEntityData, FormatData, LayoutPrintConfigData, UnknownEntity,
    };
    use acadrust::tables::Layer;
    use acadrust::types::{Color, Transparency};

    const LAYER: &str = "Test entity layer";
    const RENAMED: &str = "Test renamed layer";

    #[derive(Clone, Copy, Debug)]
    enum Kind { Unknown, Format, PrintConfig }

    const KINDS: [Kind; 3] = [Kind::Unknown, Kind::Format, Kind::PrintConfig];

    /// What the entity's bytes name: `LAYER`, the hidden record of its settings
    /// in one viewport, or a handle that is no layer's.
    #[derive(Clone, Copy, Debug)]
    enum Named { Layer, Hidden, Nothing }

    /// A drawing as read with one such entity.
    fn source(kind: Kind, named: Named) -> Source {
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        let hidden = format!("{LAYER} @ 48");
        add_layer(&mut doc, LAYER);
        add_layer(&mut doc, &hidden);
        let layer = match named {
            Named::Layer => doc.layers.get(LAYER).unwrap().handle,
            Named::Hidden => doc.layers.get(&hidden).unwrap().handle,
            Named::Nothing => doc.allocate_handle(),
        };
        let (name, cpp) = match kind {
            Kind::Unknown => ("TEST_OPAQUE_ENTITY", "TestOpaqueEntity"),
            Kind::Format => ("Format", "mcsDbObjectFormat"),
            Kind::PrintConfig => ("LAYOUTPRINTCONFIG", "CAcLayoutPrintConfig"),
        };
        if doc.classes.get_by_name(name).is_none() {
            doc.classes.add_or_update(DxfClass::new_entity(name, cpp));
        }
        let code = doc.classes.get_by_name(name).unwrap().class_number;
        let h = doc.allocate_handle();
        let mut writer = DwgMergedWriter::new(DwgVersion::AC24, doc.version);
        writer.write_object_type(code);
        writer.main_mut().write_handle_undefined(h.value());
        writer.write_bit_short(0);
        writer.write_bit(false); // no graphics
        writer.write_2bits(2); // in the model space
        writer.write_bit_long(0); // no reactors
        writer.write_bit(true); // no dictionary
        writer.write_bit(false); // no data store
        writer.write_en_color(&Color::ByLayer, &Transparency::ByLayer);
        writer.write_bit_double(1.0);
        writer.write_handle(DwgReferenceType::HardPointer, layer.value());
        writer.write_2bits(0); // linetype by layer
        writer.write_2bits(0); // material by layer
        writer.write_byte(0); // shadow
        writer.write_2bits(0); // plot style by layer
        for _ in 0..3 { writer.write_bit(false); } // visual styles
        writer.write_bit_short(0); // visible
        writer.write_byte(29); // lineweight by layer
        if matches!(kind, Kind::PrintConfig) {
            writer.write_bit_short(17);
            writer.write_bit_short(29);
        }
        writer.write_bytes(PAYLOAD);
        let data = writer.merge();
        let handle_bits = data.len() as i64 * 8 - writer.handle_start_bits();
        let raw = RawRecord { data, handle_bits, version: doc.version };
        let common = EntityCommon {
            handle: h, owner_handle: doc.header.model_space_block_handle, ..Default::default()
        };
        let extended = |common, data| EntityType::Extended(Box::new(ExtendedEntity { common, data }));
        doc.add_entity(match kind {
            Kind::Unknown => {
                let mut entity = UnknownEntity::new(name);
                entity.common = common;
                entity.dwg_type_code = code;
                entity.raw_dwg_data = Some(raw.data.clone());
                entity.dwg_handle_bits = raw.handle_bits;
                entity.dwg_source_version = Some(raw.version);
                EntityType::Unknown(Box::new(entity))
            }
            Kind::Format => extended(common, ExtendedEntityData::Format(FormatData {
                raw_dwg_data: Some(raw.data.clone()),
                raw_dwg_handle_bits: raw.handle_bits,
                raw_dwg_version: Some(raw.version),
                ..Default::default()
            })),
            Kind::PrintConfig => extended(common, ExtendedEntityData::LayoutPrintConfig(LayoutPrintConfigData {
                class_version: 17,
                flag: 29,
                raw_dwg_data: Some(raw.data.clone()),
                raw_dwg_handle_bits: raw.handle_bits,
                raw_dwg_version: Some(raw.version),
            })),
        }).unwrap();
        let source = Source::read(&save(&doc), h);
        check_verbatim(&source.raw, &raw, h, Route::File);
        let entity = source.doc.get_entity(h).unwrap();
        assert!(entity.is_kept_as_stored_bytes());
        assert_eq!(entity.common().layer_handle, Some(layer));
        if !matches!(named, Named::Nothing) {
            assert_eq!(entity.common().layer, LAYER);
        }
        source
    }

    fn layer_of(doc: &CadDocument, h: Handle) -> &str {
        &doc.get_entity(h).unwrap().common().layer
    }

    fn set_layer(doc: &mut CadDocument, h: Handle, name: &str) {
        doc.get_entity_mut(h).unwrap().common_mut().layer = name.into();
    }

    fn add_layer(doc: &mut CadDocument, name: &str) {
        let mut layer = Layer::new(name);
        layer.handle = doc.allocate_handle();
        doc.layers.add(layer).unwrap();
    }

    fn saved(source: &Source, doc: &CadDocument) -> CadDocument {
        let h = source.handle;
        let out = Source::read(&save(doc), h);
        check_verbatim(&out.raw, &source.raw, h, Route::File);
        let single = DwgWriter::encode_records(doc, [h]).unwrap().remove(&h).unwrap();
        check_verbatim(&single, &source.raw, h, Route::Single);
        out.doc
    }

    fn refused(doc: &CadDocument, h: Handle, what: &str) {
        refused_before_output(doc, |_| {}, |error| {
            assert!(identifies_handle(error, h) && error.contains(what), "{what}: {error}");
        });
        assert!(!DwgWriter::encode_records(doc, [h]).unwrap().contains_key(&h));
    }

    const CHANGED: &str = "its layer was changed";

    #[test]
    fn renamed_layer_is_no_change() {
        for kind in KINDS {
            let source = source(kind, Named::Layer);
            let mut doc = source.doc.clone();
            doc.rename_layer(LAYER, RENAMED).unwrap();
            assert_eq!(layer_of(&doc, source.handle), RENAMED);
            assert_eq!(layer_of(&saved(&source, &doc), source.handle), RENAMED);
        }
    }

    #[test]
    fn another_layer_is_refused() {
        for kind in KINDS {
            for name in ["0", "No such layer"] {
                let source = source(kind, Named::Layer);
                let mut doc = source.doc;
                set_layer(&mut doc, source.handle, name);
                refused(&doc, source.handle, CHANGED);
            }
        }
    }

    // Every field is as it was read, and the name stands for another layer.
    #[test]
    fn new_layer_under_the_old_name_is_refused() {
        for kind in KINDS {
            let source = source(kind, Named::Layer);
            let mut doc = source.doc.clone();
            doc.rename_layer(LAYER, RENAMED).unwrap();
            add_layer(&mut doc, LAYER);
            saved(&source, &doc);
            set_layer(&mut doc, source.handle, LAYER);
            assert_eq!(doc.get_entity(source.handle), source.doc.get_entity(source.handle));
            refused(&doc, source.handle, CHANGED);
        }
    }

    // Nobody touched the entity, whose name stands for no layer now. A new layer
    // under that name is what the entity then says it is on.
    #[test]
    fn layer_renamed_in_the_table_alone_is_no_change() {
        for kind in KINDS {
            let source = source(kind, Named::Layer);
            let mut doc = source.doc.clone();
            doc.layers.rename(LAYER, RENAMED).unwrap();
            assert_eq!(layer_of(&doc, source.handle), LAYER);
            assert_eq!(layer_of(&saved(&source, &doc), source.handle), RENAMED);
            add_layer(&mut doc, LAYER);
            refused(&doc, source.handle, CHANGED);
        }
    }

    // The reader gives a viewport's hidden record the name of its layer. That
    // record keeps its name where the layer is renamed, and the entity would
    // come back under the old one.
    #[test]
    fn renamed_layer_of_a_viewports_record_is_refused() {
        for kind in KINDS {
            let source = source(kind, Named::Hidden);
            let mut doc = source.doc.clone();
            saved(&source, &doc);
            doc.rename_layer(LAYER, RENAMED).unwrap();
            assert_eq!(layer_of(&doc, source.handle), RENAMED);
            refused(&doc, source.handle, CHANGED);
        }
    }

    // Beside the layer `RENAMED` the reader takes this name for that layer's
    // settings in one viewport, and the entity would come back on it. A layer
    // of an annotative decomposition keeps its whole name.
    #[test]
    fn layer_renamed_to_a_viewports_record_is_refused() {
        const DECOMPOSITION: &str = "AcadAnnotativeDecomposition";
        for kind in KINDS {
            let source = source(kind, Named::Layer);
            let mut doc = source.doc.clone();
            add_layer(&mut doc, RENAMED);
            let name = format!("{RENAMED} @ 8");
            let layer = doc.rename_layer(LAYER, &name).unwrap();
            assert_eq!(layer_of(&doc, source.handle), name);
            refused(&doc, source.handle, CHANGED);
            if doc.app_ids.get(DECOMPOSITION).is_none() {
                register(&mut doc, DECOMPOSITION);
            }
            // Written as no bytes, so the reader does not meet it.
            put(&mut doc, layer, DECOMPOSITION, &[XDataValue::BinaryData(Vec::new())], Way::Field);
            refused(&doc, source.handle, CHANGED);
            put(&mut doc, layer, DECOMPOSITION, &[XDataValue::Integer16(1)], Way::Api);
            assert_eq!(layer_of(&saved(&source, &doc), source.handle), name);
        }
    }

    // The file registers the mark's application because an entity uses it. The
    // drawing itself does not, and the mark is written all the same.
    #[test]
    fn mark_of_an_application_that_a_file_registers_counts() {
        const DECOMPOSITION: &str = "AcadAnnotativeDecomposition";
        for kind in KINDS {
            let source = source(kind, Named::Layer);
            let mut doc = source.doc.clone();
            add_layer(&mut doc, RENAMED);
            let name = format!("{RENAMED} @ 8");
            let layer = doc.rename_layer(LAYER, &name).unwrap();
            doc.app_ids.remove(DECOMPOSITION);
            let line = sample_line(&mut doc);
            let common = doc.get_entity_mut(line).unwrap().common_mut();
            common.extended_data.upsert_record(record(DECOMPOSITION, &GUARD));
            for (value, is_written) in [(XDataValue::BinaryData(Vec::new()), false), (XDataValue::Integer16(1), true)] {
                put(&mut doc, layer, DECOMPOSITION, &[value], Way::Field);
                assert!(doc.app_ids.get(DECOMPOSITION).is_none());
                if is_written {
                    assert_eq!(layer_of(&saved(&source, &doc), source.handle), name);
                } else {
                    refused(&doc, source.handle, CHANGED);
                }
            }
        }
    }

    #[test]
    fn layer_that_never_was_is_no_change() {
        for kind in KINDS {
            let source = source(kind, Named::Nothing);
            saved(&source, &source.doc);
        }
    }

    // The stored bytes are of the format they were read in, whatever a caller
    // writes on the entity about it.
    #[test]
    fn changed_format_of_the_stored_bytes_is_refused() {
        for kind in KINDS {
            let source = source(kind, Named::Layer);
            let mut doc = source.doc;
            state_format(doc.get_entity_mut(source.handle).unwrap(), DxfVersion::AC1027);
            refused(&doc, source.handle, "");
        }
    }

    fn state_format(entity: &mut EntityType, version: DxfVersion) {
        let stated = match entity {
            EntityType::Unknown(entity) => &mut entity.dwg_source_version,
            EntityType::Extended(entity) => match &mut entity.data {
                ExtendedEntityData::Format(data) => &mut data.raw_dwg_version,
                ExtendedEntityData::LayoutPrintConfig(data) => &mut data.raw_dwg_version,
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        };
        *stated = Some(version);
    }

    // Nor does a visitor make another format the one that was read: a save in
    // that format does what it does for an entity changed after the read.
    #[test]
    fn format_changed_by_a_visitor_is_refused_in_the_format_read_alone() {
        for kind in KINDS {
            let source = source(kind, Named::Layer);
            let h = source.handle;
            let bytes = save(&source.doc);
            let mut visited = DwgReader::from_stream(Cursor::new(bytes.as_slice()))
                .read_visiting(|_, mut entity| {
                    if entity.common().handle == h {
                        state_format(&mut entity, DxfVersion::AC1027);
                    }
                    Some(entity)
                })
                .unwrap();
            refused(&visited, h, "");
            let mut changed = source.doc;
            state_format(changed.get_entity_mut(h).unwrap(), DxfVersion::AC1027);
            for version in [DxfVersion::AC1027, DxfVersion::AC1024] {
                visited.version = version;
                changed.version = version;
                let outcome = |doc: &CadDocument| {
                    let file = DwgWriter::write_to_vec(doc);
                    let single = DwgWriter::encode_records(doc, [h]).unwrap().remove(&h);
                    let index = |file: Vec<u8>| {
                        let objects = file_objects(&file);
                        objects.offset_for(h.value()).map(|_| file_record(&objects, h))
                    };
                    (file.map(index).map_err(|error| error.to_string()), single)
                };
                let (file, single) = outcome(&visited);
                assert!(version != DxfVersion::AC1027 || file.is_ok(), "{kind:?}: {file:?}");
                assert_eq!((file, single), outcome(&changed), "{kind:?} in {version:?}");
            }
        }
    }
}
