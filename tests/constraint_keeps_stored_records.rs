//! A geometric constraint on an edge lets the library number the vertices of
//! a polyline that has no numbers. These tests show what becomes of the
//! stored records of the drawing's entities when it does.

use acadrust::entities::{Entity, Line, LwPolyline, LwVertex, RawRecord};
use acadrust::io::dwg::{
    dwg_stream_readers::{
        classes_reader::read_classes,
        handle_reader::read_handles,
        header_reader::read_header,
        merged_reader::DwgMergedReader,
        object_reader::{
            associative::read_associative_data,
            common::{OBJ_LINE, OBJ_LWPOLYLINE},
            entities::read_lwpolyline,
            DwgObjectReader, EntityCommonData,
        },
    },
    dwg_version::DwgVersion,
};
use acadrust::objects::{
    AssocDependency, AssocGeomDependency, AssocPersistentSubentId, AssociativeData,
    AssociativeObject, ObjectType,
};
use acadrust::{CadDocument, DwgReadOptions, DwgReader, DwgWriter, DxfVersion, EntityType, Handle};
use std::{collections::BTreeMap, io::Cursor, sync::Arc};

const MODERN: &[u8] = include_bytes!("fixtures/issue234/poly_self_intersection.dwg");
const EARLIER: &[u8] = include_bytes!("fixtures/issue1583/annotative-mixed-2007.dwg");
const FORK: &[(i32, i32)] = &[(8, 99), (41, 8), (8, 23)];
const FORK_IDS: &[i32] = &[41, 8, 23];
const INCOMPLETE: &[(i32, i32)] = &[(40, 42), (42, 43), (40, 41)];
const PARTIAL_IDS: &[i32] = &[0, -777, 0];

fn read(bytes: &[u8]) -> CadDocument {
    DwgReader::from_stream(Cursor::new(bytes)).read().expect("read drawing")
}

fn write(doc: &CadDocument) -> Vec<u8> {
    DwgWriter::write_to_vec(doc).expect("write drawing")
}

fn polyline(doc: &mut CadDocument, ids: &[i32]) -> Handle {
    let mut polyline = LwPolyline::new();
    for (index, &id) in ids.iter().enumerate() {
        let mut vertex = LwVertex::from_coords(10.0 * index as f64, (index % 2) as f64);
        vertex.vertex_id = id;
        polyline.vertices.push(vertex);
    }
    doc.add_entity(EntityType::LwPolyline(polyline)).unwrap()
}

fn edge(doc: &mut CadDocument, host: Handle, from: i32, to: i32) -> Handle {
    let handle = doc.allocate_handle();
    doc.objects.insert(handle, ObjectType::Associative(AssociativeObject {
        handle,
        owner: doc.header.named_objects_dict_handle,
        dxf_name: "ACDBASSOCGEOMDEPENDENCY".into(),
        cpp_class_name: "AcDbAssocGeomDependency".into(),
        data: AssociativeData::GeomDependency(Box::new(AssocGeomDependency {
            dependency: AssocDependency { dependent_on: host, ..Default::default() },
            persistent_subent: AssocPersistentSubentId {
                class_name: "AcDbAssocEdgePersSubentId".into(),
                values: vec![0, from, to],
                ..Default::default()
            },
            ..Default::default()
        })),
        ..Default::default()
    }));
    handle
}

fn edges(doc: &mut CadDocument, host: Handle, chain: &[(i32, i32)]) {
    for &(from, to) in chain {
        edge(doc, host, from, to);
    }
}

fn line(doc: &mut CadDocument) -> Handle {
    doc.add_entity(EntityType::Line(Line::from_coords(1.0, 4.0, 0.0, 5.0, 7.0, 0.0)))
        .expect("add line")
}

fn qualifying_edges(doc: &CadDocument) -> Vec<(Handle, Handle, i32, i32)> {
    let mut edges = Vec::new();
    #[expect(clippy::iter_over_hash_type, reason = "sorts the dependencies by handle below")]
    for (&handle, object) in &doc.objects {
        let ObjectType::Associative(object) = object else { continue };
        let AssociativeData::GeomDependency(geom) = &object.data else { continue };
        let subent = &geom.persistent_subent;
        if !subent.class_name.ends_with("EdgePersSubentId") { continue }
        let [_, from, to, ..] = subent.values[..] else { continue };
        edges.push((handle, geom.dependency.dependent_on, from, to));
    }
    edges.sort_unstable();
    edges
}

#[derive(Clone, PartialEq)]
struct State {
    kind: &'static str,
    raw: Option<Arc<RawRecord>>,
    ids: Option<Vec<i32>>,
}

fn state(entity: &EntityType) -> State {
    State {
        kind: entity.entity_type(),
        raw: entity.common().raw_record.clone(),
        ids: match entity {
            EntityType::LwPolyline(polyline) => Some(polyline.vertices.iter().map(|v| v.vertex_id).collect()),
            _ => None,
        },
    }
}

fn states(doc: &CadDocument) -> BTreeMap<Handle, State> {
    doc.entities().map(|entity| (entity.common().handle, state(entity))).collect()
}

fn changes(
    before: &BTreeMap<Handle, State>,
    after: &BTreeMap<Handle, State>,
    numbered: &[(Handle, &[i32])],
) -> Vec<String> {
    let mut problems = Vec::new();
    for (handle, old) in before {
        let Some(new) = after.get(handle) else {
            problems.push(format!("{handle} {} disappeared", old.kind));
            continue;
        };
        if old.kind != new.kind {
            problems.push(format!("{handle} changed kind from {} to {}", old.kind, new.kind));
        }
        let numbers = numbered.iter().find(|(host, _)| host == handle).map(|(_, ids)| *ids);
        let expected_raw = if numbers.is_some() { None } else { old.raw.as_deref() };
        if new.raw.as_deref() != expected_raw {
            let what = match (expected_raw, &new.raw) {
                (Some(_), None) => "lost its stored record",
                (Some(_), Some(_)) => "changed its stored bytes or framing",
                (None, Some(_)) => "unexpectedly holds a stored record",
                (None, None) => panic!("expected different stored record states for {handle}"),
            };
            problems.push(format!("{handle} {} {what}", old.kind));
        }
        let expected_ids = numbers.or(old.ids.as_deref());
        if new.ids.as_deref() != expected_ids {
            problems.push(format!("{handle} {} IDs: expected {expected_ids:?}, got {:?}", old.kind, new.ids));
        }
    }
    for handle in after.keys().filter(|h| !before.contains_key(h)) {
        problems.push(format!("unexpected entity {handle}"));
    }
    problems
}

fn direct_scene(modern: bool) -> (CadDocument, Vec<(Handle, &'static [i32])>) {
    let mut doc = read(if modern { MODERN } else { EARLIER });
    assert!(qualifying_edges(&doc).is_empty());
    if modern {
        assert_eq!(doc.version, DxfVersion::AC1032);
        // Give one of the drawing's polylines a single nonzero ID, then read
        // it back so that the partial IDs and its stored record agree.
        let partial = Handle::new(90);
        let Some(EntityType::LwPolyline(p)) = doc.get_entity_mut(partial) else {
            panic!("missing fixture polyline {partial}");
        };
        assert_eq!(p.vertices.len(), PARTIAL_IDS.len());
        for (vertex, &id) in p.vertices.iter_mut().zip(PARTIAL_IDS) { vertex.vertex_id = id; }
        doc = read(&write(&doc));
        let complete = Handle::new(89);
        let incomplete = Handle::new(91);
        let unreferenced = Handle::new(88);
        let another = Handle::new(153);
        for (host, ids) in [(complete, &[0; 3][..]), (incomplete, &[0; 4]),
            (unreferenced, &[0; 6]), (partial, PARTIAL_IDS), (another, &[0; 5])] {
            let entity = state(doc.get_entity(host).expect("fixture polyline"));
            assert!(entity.raw.is_some(), "{host} must start with stored bytes");
            assert_eq!(entity.ids.as_deref(), Some(ids), "{host}");
        }
        let non_polyline = doc.entities().find(|e| !matches!(e, EntityType::LwPolyline(_))
            && e.common().raw_record.is_some()).unwrap().common().handle;
        edge(&mut doc, non_polyline, 5, 6);
        edges(&mut doc, complete, FORK);
        edges(&mut doc, incomplete, INCOMPLETE);
        edges(&mut doc, partial, &[(10, 11), (11, 12)]);
        edges(&mut doc, another, &[(60, 61), (61, 62), (62, 63), (63, 64), (64, 60)]);
        line(&mut doc); // An entity without stored bytes keeps that absence.
        (doc, vec![(complete, FORK_IDS), (another, &[60, 61, 62, 63, 64])])
    } else {
        assert_eq!(doc.version, DxfVersion::AC1021);
        let complete = Handle::new(731);
        let incomplete = Handle::new(742);
        for host in [complete, incomplete] {
            let entity = state(doc.get_entity(host).expect("fixture polyline"));
            assert_eq!(entity.ids.as_deref(), Some(&[0; 4][..]));
            assert!(entity.raw.is_some(), "{host} must start with stored bytes");
        }
        edges(&mut doc, complete, &[(20, 21), (21, 22), (22, 23)]);
        edges(&mut doc, incomplete, INCOMPLETE);
        (doc, vec![(complete, &[20, 21, 22, 23])])
    }
}

// These structural records are hidden by entities() but reachable by handle.
fn modern_marker_states(doc: &CadDocument) -> BTreeMap<Handle, State> {
    [0x4, 0x14, 0x1A, 0x1B].map(Handle::new).into_iter().map(|handle| {
        let entity = doc.get_entity(handle).expect("fixture block marker");
        assert!(matches!(entity, EntityType::Block(_) | EntityType::BlockEnd(_)));
        (handle, state(entity))
    }).collect()
}

fn check_direct_pass(modern: bool, shared: bool, watched: bool) {
    let (mut doc, numbered) = direct_scene(modern);
    let before = states(&doc);
    let marker_before = modern.then(|| modern_marker_states(&doc));
    if let Some(markers) = &marker_before {
        assert!(markers.values().any(|s| s.kind == "ENDBLK" && s.raw.is_some()));
    }
    let snapshot = shared.then(|| doc.clone());
    let recorder = watched.then(|| doc.begin_entity_change_recording());
    assert_eq!(doc.restore_constraint_vertex_ids(), numbered.len(), "number of changed polylines");
    let mut problems = changes(&before, &states(&doc), &numbered);
    if let Some(markers) = &marker_before {
        problems.extend(changes(markers, &modern_marker_states(&doc), &[]));
    }
    if let Some(recorder) = recorder {
        doc.end_entity_change_recording();
        let images: BTreeMap<_, _> = recorder.take_before_images().into_iter().collect();
        let expected: BTreeMap<_, _> = numbered.iter().map(|(h, _)| (*h, &before[h])).collect();
        for (&handle, old) in &expected {
            if images.get(&handle).and_then(Option::as_deref).map(state).as_ref() != Some(*old) {
                problems.push(format!("{handle} missing its pre-edit IDs or stored record in the before-image"));
            }
        }
        for handle in images.keys().filter(|h| !expected.contains_key(h)) {
            problems.push(format!("{handle} was recorded without being numbered"));
        }
    }
    if let Some(snapshot) = snapshot {
        problems.extend(changes(&before, &states(&snapshot), &[]));
        for entity in snapshot.entities() {
            let handle = entity.common().handle;
            let expected_shared = !numbered.iter().any(|(numbered, _)| *numbered == handle);
            let still_shared = doc.get_entity(handle).is_some_and(|live| std::ptr::eq(live, entity));
            if still_shared != expected_shared {
                problems.push(format!("{handle} {} shared={still_shared}, expected {expected_shared}", entity.entity_type()));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn direct_pass_keeps_records_it_does_not_change_in_ac1032() {
    check_direct_pass(true, false, false);
}

#[test]
fn direct_pass_keeps_records_it_does_not_change_in_ac1021() {
    check_direct_pass(false, false, false);
}

#[test]
fn direct_pass_keeps_records_when_an_undo_snapshot_shares_entities() {
    check_direct_pass(true, true, false);
}

#[test]
fn direct_pass_records_only_numbered_polylines_with_their_before_images() {
    check_direct_pass(true, false, true);
}

#[test]
fn direct_pass_preserves_sharing_and_before_images_with_a_watched_snapshot() {
    check_direct_pass(true, true, true);
}

#[test]
fn direct_pass_keeps_records_when_no_polyline_is_numbered() {
    let mut doc = read(MODERN);
    assert!(qualifying_edges(&doc).is_empty());
    let host = Handle::new(91);
    // The higher start can fill the polyline, but the lowest start cannot.
    edges(&mut doc, host, &[(1, 2), (7, 8), (8, 9), (9, 10)]);
    assert_eq!(qualifying_edges(&doc).len(), 4);
    let before = states(&doc);
    assert_eq!(before[&host].ids.as_deref(), Some(&[0; 4][..]));
    assert!(before[&host].raw.is_some());

    let marker_before = modern_marker_states(&doc);
    assert!(marker_before.values().any(|s| s.kind == "ENDBLK" && s.raw.is_some()));

    assert_eq!(doc.restore_constraint_vertex_ids(), 0, "the higher chain must not be tried");
    let mut problems = changes(&before, &states(&doc), &[]);
    problems.extend(changes(&marker_before, &modern_marker_states(&doc), &[]));
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

struct Wire {
    version: DxfVersion,
    objects: DwgObjectReader,
}

impl Wire {
    fn file(bytes: &[u8]) -> Self {
        let mut input = DwgReader::from_stream(Cursor::new(bytes));
        let info = input.read_file_header().expect("DWG file header");
        let version = DxfVersion::from_version_string(&info.version_string);
        let mut handles = read_handles(&input.get_section_buffer("AcDb:Handles", &info).unwrap()).unwrap();
        #[expect(clippy::iter_over_hash_type, reason = "each offset is adjusted independently")]
        for offset in handles.values_mut() { *offset -= info.objects_base_offset; }
        let section = input.get_section_buffer("AcDb:AcDbObjects", &info).unwrap();
        Self { version, objects: DwgObjectReader::new(section, version, handles).unwrap() }
    }

    fn record(&self, handle: Handle) -> (i16, DwgMergedReader) {
        let offset = self.objects.offset_for(handle.value()).unwrap_or_else(|| panic!("missing stored record {handle}"));
        self.objects.read_record_at(offset as usize).expect("object record framing")
    }

    fn raw(&self, handle: Handle) -> RawRecord {
        let (_, bits) = self.record(handle);
        RawRecord { version: self.version, handle_bits: bits.get_handle_bits(), data: bits.raw_merged_data() }
    }

    fn entity(&self, handle: Handle) -> (i16, EntityCommonData, DwgMergedReader) {
        let (kind, mut bits) = self.record(handle);
        let common = self.objects.read_common_entity_data(&mut bits, kind);
        bits.check_error().expect("entity common data");
        assert_eq!(common.common.handle, handle.value());
        (kind, common, bits)
    }

    fn ids(&self, handle: Handle) -> Vec<i32> {
        let (kind, _, mut bits) = self.entity(handle);
        assert_eq!(kind, OBJ_LWPOLYLINE, "polyline {handle}");
        let polyline = read_lwpolyline(&mut bits, DwgVersion::from_dxf_version(self.version).unwrap());
        bits.check_error().expect("polyline record");
        polyline.vertices.into_iter().map(|v| v.vertex_id).collect()
    }
}

fn handseed(bytes: &[u8]) -> u64 {
    let mut input = DwgReader::from_stream(Cursor::new(bytes));
    let info = input.read_file_header().unwrap();
    let version = DxfVersion::from_version_string(&info.version_string);
    let header = input.get_section_buffer("AcDb:Header", &info).unwrap();
    read_header(&header, version, info.acad_maintenance_version).unwrap().handle_seed
}

fn assert_wire_dependencies(bytes: &[u8], wire: &Wire, dependencies: &[(Handle, Handle, i32, i32)]) {
    let mut input = DwgReader::from_stream(Cursor::new(bytes));
    let info = input.read_file_header().unwrap();
    let section = input.get_section_buffer("AcDb:Classes", &info).unwrap();
    let classes = read_classes(&section, wire.version, info.acad_maintenance_version).unwrap();
    let version = DwgVersion::from_dxf_version(wire.version).unwrap();
    for &(handle, host, from, to) in dependencies {
        let (kind, mut bits) = wire.record(handle);
        let ty = classes.iter().find(|class| class.class_number == kind).expect("dependency class");
        assert_eq!(ty.dxf_name, "ACDBASSOCGEOMDEPENDENCY");
        let common = wire.objects.read_common_non_entity_data(&mut bits, kind);
        assert_eq!(common.common.handle, handle.value());
        let Some(AssociativeData::GeomDependency(geom)) = read_associative_data(&mut bits, &ty.dxf_name, version, wire.version) else {
            panic!("geometric dependency record {handle}");
        };
        bits.check_error().expect("geometric dependency body");
        assert_eq!(geom.dependency.dependent_on, host);
        assert_eq!(geom.persistent_subent.class_name, "AcDbAssocEdgePersSubentId");
        assert_eq!(geom.persistent_subent.values, [0, from, to]);
    }
}

struct Twins {
    constrained: Vec<u8>,
    plain: Vec<u8>,
    complete: Handle,
    incomplete: Handle,
    partial: Handle,
    untouched: Handle,
    marker: Handle,
}

fn twins() -> Twins {
    let mut doc = read(MODERN);
    assert_eq!(doc.version, DxfVersion::AC1032);
    assert!(qualifying_edges(&doc).is_empty());
    let complete = polyline(&mut doc, &[0; 3]);
    let incomplete = polyline(&mut doc, &[0; 4]);
    let partial = polyline(&mut doc, PARTIAL_IDS);
    let untouched = polyline(&mut doc, &[0; 3]);
    edges(&mut doc, complete, FORK);
    edges(&mut doc, incomplete, INCOMPLETE);
    edges(&mut doc, partial, &[(10, 11), (11, 12)]);
    let marker = line(&mut doc);
    edge(&mut doc, marker, 5, 6);
    // Keep a live handle beyond the dependency handles in both files.
    let tail = line(&mut doc);
    let dependencies = qualifying_edges(&doc);
    assert_eq!(dependencies.len(), 9);
    assert!(dependencies.iter().all(|(handle, ..)| *handle < tail));

    // Indices 28 and 29 decode alike. Mark a model-space line's record with
    // 28, so losing the record is visible as a 29 after re-encoding.
    let seed = Wire::file(&write(&doc));
    let (kind, common, bits) = seed.entity(marker);
    assert_eq!((kind, common.line_weight), (OBJ_LINE, 29));
    let last_bit = usize::try_from(bits.position_in_bits() - 1).unwrap();
    let mut raw = seed.raw(marker);
    raw.data[last_bit / 8] &= !(0x80 >> (last_bit % 8));
    doc.get_entity_mut(marker).unwrap().common_mut().raw_record = Some(Arc::new(raw));

    let constrained = write(&doc);
    let mut plain_doc = doc.clone();
    for (handle, ..) in &dependencies { assert!(plain_doc.objects.remove(handle).is_some()); }
    assert!(qualifying_edges(&plain_doc).is_empty());
    assert_eq!(doc.next_handle(), plain_doc.next_handle());
    let plain = write(&plain_doc);
    assert_eq!(handseed(&constrained), handseed(&plain), "twins' stored next handle");

    let constrained_wire = Wire::file(&constrained);
    let plain_wire = Wire::file(&plain);
    assert_eq!(constrained_wire.version, plain_wire.version);
    for entity in doc.entities() {
        let handle = entity.common().handle;
        for (name, twin) in [("plain", &plain_wire), ("constrained", &constrained_wire)] {
            assert!(
                twin.objects.offset_for(handle.value()).is_some(),
                "{name} twin is missing prepared {} {handle}",
                entity.entity_type()
            );
        }
    }
    assert_wire_dependencies(&constrained, &constrained_wire, &dependencies);
    assert_same_indexed_records_except_dependencies(&plain_wire, &constrained_wire, &dependencies);
    for (host, ids) in [(complete, &[0; 3][..]), (incomplete, &[0; 4]), (partial, PARTIAL_IDS), (untouched, &[0; 3])] {
        assert_eq!(constrained_wire.ids(host), ids, "source IDs of {host}");
    }
    assert_eq!(constrained_wire.entity(marker).1.line_weight, 28, "wire marker");
    Twins { constrained, plain, complete, incomplete, partial, untouched, marker }
}

fn assert_same_indexed_records_except_dependencies(
    plain: &Wire,
    constrained: &Wire,
    dependencies: &[(Handle, Handle, i32, i32)],
) {
    let mut expected = plain.objects.handles();
    assert!(!expected.is_empty());
    for &handle in &expected {
        let handle = Handle::new(handle);
        assert!(plain.raw(handle) == constrained.raw(handle), "twins' source record {handle} differs");
    }
    for &(handle, ..) in dependencies {
        assert!(plain.objects.offset_for(handle.value()).is_none());
        expected.push(handle.value());
    }
    expected.sort_unstable();
    let mut actual = constrained.objects.handles();
    actual.sort_unstable();
    assert_eq!(actual, expected, "the constrained twin adds exactly the dependencies");
}

#[test]
fn reading_constraints_keeps_every_unmodified_entity_record() {
    let twins = twins();
    let before = read(&twins.plain);
    let after = read(&twins.constrained);
    assert!(qualifying_edges(&before).is_empty());
    assert_eq!(qualifying_edges(&after).len(), 9);
    let before = states(&before);
    for handle in [twins.complete, twins.incomplete, twins.partial, twins.untouched, twins.marker] {
        assert!(before[&handle].raw.is_some(), "control twin must keep {handle}");
    }
    let problems = changes(&before, &states(&after), &[(twins.complete, FORK_IDS)]);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn rewriting_a_constrained_drawing_copies_untouched_records_but_writes_new_ids() {
    let twins = twins();
    let original = Wire::file(&twins.constrained);
    // These simple model-space records have no compound children, external
    // application data or owner changes. The handles come from construction,
    // not from the presence of a stored record in the read document.
    let selected = [twins.marker, twins.incomplete, twins.partial, twins.untouched];
    for (handle, kind) in selected.into_iter().zip([OBJ_LINE, OBJ_LWPOLYLINE, OBJ_LWPOLYLINE, OBJ_LWPOLYLINE]) {
        let (actual, common, _) = original.entity(handle);
        assert_eq!(actual, kind);
        assert_eq!((common.entity_mode, common.owner_handle), (2, 0));
        assert!(common.common.eed_raw.is_empty());
    }
    let rewritten = Wire::file(&write(&read(&twins.constrained)));
    assert_eq!(rewritten.version, original.version);
    assert_eq!(rewritten.ids(twins.complete), FORK_IDS, "written IDs, without rerunning the read pass");
    let differences: Vec<_> = selected
        .into_iter()
        .filter(|&handle| rewritten.raw(handle) != original.raw(handle))
        .map(|handle| {
            let (kind, before, _) = original.entity(handle);
            let after = rewritten.entity(handle).1;
            (handle, kind, before.line_weight, after.line_weight)
        })
        .collect();
    assert!(differences.is_empty(), "written (handle, kind, source weight index, output weight index): {differences:?}");
}

#[test]
fn control_new_document_follows_the_lowest_fork_and_requires_a_complete_chain() {
    let mut doc = CadDocument::new();
    let complete = polyline(&mut doc, &[0; 3]);
    let incomplete = polyline(&mut doc, &[0; 4]);
    let partial = polyline(&mut doc, PARTIAL_IDS);
    edges(&mut doc, complete, FORK);
    // All four IDs occur in these edges, but the chosen chain is too short.
    edges(&mut doc, incomplete, INCOMPLETE);
    edges(&mut doc, partial, &[(10, 11), (11, 12)]);
    let before = states(&doc);
    assert_eq!(doc.restore_constraint_vertex_ids(), 1);
    let problems = changes(&before, &states(&doc), &[(complete, FORK_IDS)]);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn control_read_without_an_edge_constraint_keeps_fixture_records() {
    let doc = read(MODERN);
    assert!(qualifying_edges(&doc).is_empty());
    assert_eq!(doc.entity_count(), 8);
    let original = Wire::file(MODERN);
    for entity in doc.entities() {
        let common = entity.common();
        assert_eq!(common.raw_record.as_deref(), Some(&original.raw(common.handle)), "{} {}", common.handle, entity.entity_type());
    }
}

#[test]
fn control_read_without_roundtrip_data_has_no_records_in_either_twin() {
    let twins = twins();
    for (bytes, expected) in [(&twins.plain, &[0, 0, 0][..]), (&twins.constrained, FORK_IDS)] {
        let doc = DwgReader::from_stream_with_options(
            Cursor::new(bytes), DwgReadOptions::default().without_roundtrip_data(),
        ).read().expect("read without roundtrip data");
        assert_eq!(state(doc.get_entity(twins.complete).unwrap()).ids.as_deref(), Some(expected));
        let stored: Vec<_> = doc.entities().filter(|e| e.common().raw_record.is_some()).map(|e| e.common().handle).collect();
        assert!(stored.is_empty(), "unexpected stored records {stored:?}");
        // With no stored record, this semantically identical line is re-encoded.
        assert_eq!(Wire::file(&write(&doc)).entity(twins.marker).1.line_weight, 29);
    }
}

#[test]
fn control_numbering_stops_at_vertex_count_and_chooses_the_lowest_start() {
    let mut doc = CadDocument::new();
    let longer = polyline(&mut doc, &[0; 3]);
    let disconnected = polyline(&mut doc, &[0; 3]);
    edges(&mut doc, longer, &[(1, 2), (2, 3), (3, 4), (4, 5)]);
    edges(&mut doc, disconnected, &[(7, 8), (8, 9), (1, 2), (2, 3)]);
    let ids = |handle| state(doc.get_entity(handle).expect("test polyline")).ids.unwrap();
    assert_eq!((ids(longer), ids(disconnected)), (vec![0; 3], vec![0; 3]));

    let assigned = doc.restore_constraint_vertex_ids();
    let ids = |handle| state(doc.get_entity(handle).expect("test polyline")).ids.unwrap();
    assert_eq!(
        (assigned, ids(longer), ids(disconnected)),
        (2, vec![1, 2, 3], vec![1, 2, 3]),
        "(changed hosts, longer chain, disconnected chains)"
    );
}

#[test]
fn reading_ac1021_restores_ids_and_keeps_other_records() {
    let mut doc = read(EARLIER);
    let host = Handle::new(731);
    assert!(qualifying_edges(&doc).is_empty());
    edges(&mut doc, host, &[(20, 21), (21, 22), (22, 23)]);
    line(&mut doc);
    let dependencies = qualifying_edges(&doc);
    assert_eq!(dependencies.len(), 3);
    let constrained = write(&doc);
    for (handle, ..) in &dependencies {
        assert!(doc.objects.remove(handle).is_some());
    }
    let plain = write(&doc);
    let original = Wire::file(&constrained);
    let control = Wire::file(&plain);
    assert_eq!(original.version, DxfVersion::AC1021);
    assert_eq!(control.version, original.version);
    assert_eq!(handseed(&plain), handseed(&constrained));
    assert_eq!(original.ids(host), [0; 4]);
    assert_wire_dependencies(&constrained, &original, &dependencies);
    assert_same_indexed_records_except_dependencies(&control, &original, &dependencies);

    let before = read(&plain);
    let after = read(&constrained);
    assert_eq!(qualifying_edges(&after), dependencies);
    let before = states(&before);
    assert!(before[&host].raw.is_some());
    let problems = changes(&before, &states(&after), &[(host, &[20, 21, 22, 23])]);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn control_dxf_reader_restores_vertex_ids_from_edges() {
    let mut source = CadDocument::with_version(DxfVersion::AC1015);
    let host = polyline(&mut source, &[0; 3]);
    edges(&mut source, host, FORK);
    let expected_edges = qualifying_edges(&source);
    let bytes = acadrust::DxfWriter::new(&source).write_to_vec().unwrap();
    let doc = acadrust::DxfReader::from_reader(Cursor::new(bytes)).unwrap().read().unwrap();
    assert_eq!(qualifying_edges(&doc), expected_edges);
    let Some(EntityType::LwPolyline(polyline)) = doc.get_entity(host) else {
        panic!("missing polyline {host}");
    };
    let ids: Vec<_> = polyline.vertices.iter().map(|vertex| vertex.vertex_id).collect();
    assert_eq!(ids, FORK_IDS);
}
