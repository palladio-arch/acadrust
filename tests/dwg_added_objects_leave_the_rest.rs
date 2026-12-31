//! Compare the records and logical sections that the DWG itself lists. The
//! account ends at indexed records: a record absent from the index is not
//! examined (see `handle_used_twice.rs`). Physical page layout and compression
//! are not part of the comparison. For new records we check scene membership
//! and its block, layer and APPID references, not all default style pointers
//! and not every geometric field.

use std::{collections::{BTreeMap, BTreeSet}, fs, io::{Cursor, Read}, ops::Range, path::Path, sync::Arc};

#[path = "support/dwg_addition_scene.rs"]
mod scene;
#[path = "support/dwg_appended_members.rs"]
mod members;
#[path = "support/dwg_added_header.rs"]
mod header_bytes;

use acadrust::classes::DxfClass;
use acadrust::document::HeaderVariables;
use acadrust::entities::Line;
use acadrust::objects::{ObjectType, UnderlayDefinition};
use acadrust::io::dwg::dwg_stream_readers::{
    classes_reader::read_classes_with_encoding,
    header_reader::read_header_with_encoding,
    object_reader::{common::*, entities as entity_bytes, tables::read_table_control, DwgObjectReader},
};
use acadrust::io::dwg::{
    crc::{crc16, CRC16_SEED}, dwg_reference_type::DwgReferenceType::{HardPointer, SoftPointer}, eed_codec::decode_values,
};
use acadrust::io::dxf::code_page::encoding_from_dwg_code_page;
use acadrust::xdata::XDataValue;
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfVersion, EntityType, Vector3};

const HEADER: &str = "AcDb:Header";
const HANDLES: &str = "AcDb:Handles";
const OBJECTS: &str = "AcDb:AcDbObjects";
const FREE: &str = "AcDb:ObjFreeSpace";
const AUX: &str = "AcDb:AuxHeader";
const PREVIEW: &str = "AcDb:Preview";
const APP: &str = "AcDb:AppInfo";
const NOT_CARRIED: [&str; 2] = ["AcDb:AppInfoHistory", "AcDb:Security"];
const CLASSES: &str = "AcDb:Classes";
const UNDERLAY: &str = "PDF definition without a PDFUNDERLAY class";
const REFUSED: &str = "r2004_short_header_trailer.dwg";
const REFUSAL: &str = "Parse error: the drawing cannot be read as it is stored: a save cannot give back part number 18 of 2250 bytes (it has no name, and this library does not know it), part number 19 of 10240 bytes (it has no name, and this library does not know it)";

const FIXTURES: &[&str] = &[
    "anonymous-names.dwg",
    "datatable/point_object_id.dwg",
    "fixtures/annotative-mtext-columns/annotative-columns-2004.dwg",
    "fixtures/annotative-mtext-columns/annotative-columns-2007.dwg",
    "fixtures/annotative-mtext-columns/annotative-columns-2018.dwg",
    "fixtures/annotative-mtext-columns/annotative-columns-single-2007.dwg",
    "fixtures/associative/dimassoc-perpendicular.dwg",
    "fixtures/associative/r2010-v2-inline-group.dwg",
    "fixtures/dynamic-blocks/constraints.dwg",
    "fixtures/dynamic-blocks/lookup.dwg",
    "fixtures/dynamic-blocks/point.dwg",
    "fixtures/dynamic-blocks/polar.dwg",
    "fixtures/dynamic-blocks/xy.dwg",
    "fixtures/issue1583/annotative-block-2007.dwg",
    "fixtures/issue1583/annotative-block-2013.dwg",
    "fixtures/issue1583/annotative-block-2018.dwg",
    "fixtures/issue1583/annotative-mixed-2007.dwg",
    "fixtures/issue1583/annotative-mixed-2010.dwg",
    "fixtures/issue1583/annotative-single-2007.dwg",
    "fixtures/issue1583/annotative_2007.dwg",
    "fixtures/issue177/annotative_2018.dwg",
    "fixtures/issue234/poly_self_intersection.dwg",
    "fixtures/legacy_escapes/ac1018_held_0.dwg",
    "fixtures/legacy_escapes/ac1018_held_1.dwg",
    "fixtures/legacy_escapes/ac1018_held_2.dwg",
    "fixtures/mtext-frame/frame-without-scale.dwg",
    "fixtures/subentity-data/subentities-AC1032.dwg",
    "fixtures/viewport-status-flags/viewport-status-flags.dwg",
    "mpolygon-fixture.dwg",
];

// These immediate subdirectories are gitignored for local CAD drawings. Do
// not descend into them or read any file they contain.
const LOCAL_DRAWINGS: &[&str] = &["autocad", "bricscad", "acad", "bcad"];

fn fixture_inventory(root: &Path) {
    fn visit(root: &Path, dir: &Path, inventory: &mut BTreeSet<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if dir == root && entry.file_name().to_str().is_some_and(|name| LOCAL_DRAWINGS.contains(&name)) {
                continue;
            }
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                visit(root, &path, inventory);
            } else if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("dwg")) {
                let mut version = [0; 6];
                fs::File::open(&path).and_then(|mut file| file.read_exact(&mut version))
                    .unwrap_or_else(|error| panic!("{}: cannot read DWG version: {error}", path.display()));
                if matches!(&version, b"AC1018" | b"AC1021" | b"AC1024" | b"AC1027" | b"AC1032") {
                    inventory.insert(path.strip_prefix(root).unwrap().iter()
                        .map(|part| part.to_str().unwrap()).collect::<Vec<_>>().join("/"));
                }
            }
        }
    }
    let mut inventory = BTreeSet::new();
    visit(root, root, &mut inventory);
    let expected: BTreeSet<_> = FIXTURES.iter().copied().chain([REFUSED]).collect();
    assert_eq!(expected.len(), FIXTURES.len() + 1, "duplicate accepted or refused fixture");
    let seen: BTreeSet<_> = inventory.iter().map(String::as_str).collect();
    let unlisted: Vec<_> = seen.difference(&expected).collect();
    let missing: Vec<_> = expected.difference(&seen).collect();
    assert!(unlisted.is_empty() && missing.is_empty(),
        "DWG fixture inventory (AC1018–AC1032): unlisted {unlisted:?}; missing or outside these formats {missing:?}");
    println!("EXCLUDED {REFUSED}: {REFUSAL}");
    println!("EXCLUDED other DWG formats: this check covers AC1018 through AC1032");
    println!("EXCLUDED tests/{{{}}}: gitignored directories for local CAD drawings", LOCAL_DRAWINGS.join(","));
}

fn modular_char(bytes: &mut &[u8], signed: bool) -> i128 {
    let mut value = 0;
    for shift in (0..70).step_by(7) {
        let (&byte, tail) = bytes.split_first().expect("complete modular char");
        *bytes = tail;
        let last = byte & 0x80 == 0;
        value |= i128::from(byte & if last && signed { 0x3f } else { 0x7f }) << shift;
        if last {
            return if signed && byte & 0x40 != 0 { -value } else { value };
        }
    }
    panic!("modular char too long");
}

// The on-disk pairs, before assigning any of them to a map. Each chunk
// delta-encodes handles and locations relative to the start of the chunk.
fn index_pairs(mut bytes: &[u8], written: bool) -> Vec<(u64, usize)> {
    let mut pairs = Vec::new();
    loop {
        let length = usize::from(u16::from_be_bytes(bytes[..2].try_into().unwrap()));
        if length == 0 {
            assert!(!written && bytes.iter().all(|&b| b == 0), "index trailer");
            return pairs;
        }
        assert!((2..=2048).contains(&length), "index chunk length {length}");
        if written {
            let crc = u16::from_be_bytes(bytes[length..length + 2].try_into().unwrap());
            assert_eq!(crc16(CRC16_SEED, &bytes[..length]), crc, "index chunk checksum");
        }
        if length == 2 {
            assert!(bytes[4..].iter().all(|&b| b == 0), "index trailer");
            return pairs;
        }
        let mut chunk = &bytes[2..length];
        bytes = &bytes[length + 2..];
        let (mut handle, mut offset) = (0, 0);
        while !chunk.is_empty() {
            handle += modular_char(&mut chunk, false);
            offset += modular_char(&mut chunk, true);
            pairs.push((handle.try_into().unwrap(), offset.try_into().unwrap()));
        }
    }
}

fn record_place(objects: &[u8], start: usize, version: DxfVersion) -> Range<usize> {
    let word = |at: usize| usize::from(u16::from_le_bytes(objects[at..at + 2].try_into().unwrap()));
    let mut size = word(start);
    let mut body = start + 2;
    if size & 0x8000 != 0 {
        size = (size & 0x7fff) | (word(body) << 15);
        body += 2;
    }
    if version >= DxfVersion::AC1024 {
        let mut rest = &objects[body..];
        modular_char(&mut rest, false);
        body = objects.len() - rest.len();
    }
    start..body + size + 2
}

struct Drawing {
    parts: BTreeMap<String, Arc<Vec<u8>>>,
    records: BTreeMap<u64, (i16, Range<usize>)>,
    header: HeaderVariables,
    version: DxfVersion,
    maintenance: u8,
    code_page: u16,
    file_header: [u8; 0x80],
    decoder: DwgObjectReader,
}

impl Drawing {
    fn from_bytes(file: &[u8], written: bool) -> Self {
        let mut reader = DwgReader::from_stream(Cursor::new(file));
        let info = reader.read_file_header().unwrap();
        let version = DxfVersion::parse(&info.version_string).unwrap();
        let encoding = encoding_from_dwg_code_page(info.code_page);
        let mut parts = BTreeMap::new();
        for part in &info.section_descriptors {
            let name = &part.name;
            // Security can be encrypted. Only its omission is in scope.
            let mut bytes = if name == "AcDb:Security" {
                Vec::new()
            } else {
                reader.get_section_buffer(name, &info).unwrap_or_else(|error| panic!("{name}: {error}"))
            };
            if name == PREVIEW {
                relative_preview_addresses(&mut bytes, info.preview_address as u32);
            }
            assert!(parts.insert(name.clone(), Arc::new(bytes)).is_none(), "duplicate section {name}");
        }
        let header = read_header_with_encoding(&parts[HEADER], version, info.acad_maintenance_version, encoding).unwrap();
        let objects = &parts[OBJECTS];
        let decoder = DwgObjectReader::with_encoding(Arc::clone(objects), version, Default::default(), encoding).unwrap();
        let mut records = BTreeMap::new();
        let mut places = Vec::new();
        for (handle, offset) in index_pairs(&parts[HANDLES], written) {
            let place = record_place(objects, offset, version);
            assert!(place.end <= objects.len(), "record {handle:X} extends past the objects section");
            if written {
                let frame = &objects[place.clone()];
                let (body, crc) = frame.split_at(frame.len() - 2);
                assert_eq!(crc16(CRC16_SEED, body), u16::from_le_bytes(crc.try_into().unwrap()),
                    "record {handle:X} checksum");
            }
            let (kind, mut raw) = decoder.read_record_at(offset).unwrap();
            assert_eq!(decoder.read_common_data(&mut raw, kind).handle, handle, "record's own handle at {offset:X}");
            assert!(records.insert(handle, (kind, place.clone())).is_none(), "duplicate index handle {handle:X}");
            places.push(place);
        }
        places.sort_unstable_by_key(|place| place.start);
        assert!(places.windows(2).all(|p| p[0].end <= p[1].start), "indexed records overlap");
        Self { parts, records, header, version, maintenance: info.acad_maintenance_version, code_page: info.code_page,
            file_header: file[..0x80].try_into().unwrap(), decoder }
    }

    fn record(&self, handle: u64) -> Option<&[u8]> {
        let (_, place) = self.records.get(&handle)?;
        Some(&self.parts[OBJECTS][place.clone()])
    }
}

fn relative_preview_addresses(bytes: &mut [u8], base: u32) {
    if bytes.is_empty() { return; }
    let count = usize::from(bytes[20]);
    let start = 21 + count * 9;
    let end = bytes.len() - 16;
    for entry in bytes[21..start].as_chunks_mut::<9>().0 {
        let absolute = u32::from_le_bytes(entry[1..5].try_into().unwrap());
        let relative = absolute.checked_sub(base).expect("preview address points into section");
        let size = u32::from_le_bytes(entry[5..9].try_into().unwrap()) as usize;
        assert!(relative as usize >= start && relative as usize + size <= end, "preview entry lies inside payload");
        entry[1..5].copy_from_slice(&relative.to_le_bytes());
    }
}

fn added_round(before: &Drawing, original: &Drawing, mut doc: CadDocument, round: usize, what: &str) -> Vec<u8> {
    let addition = scene::add(&mut doc, round);
    let seed = doc.header.handle_seed;
    let mut expected_new = BTreeMap::new();
    for (handle, kind) in [
        (addition.app, OBJ_APPID), (addition.layers[0], OBJ_LAYER), (addition.layers[1], OBJ_LAYER),
        (addition.block, OBJ_BLOCK_HEADER), (addition.block_start, OBJ_BLOCK), (addition.block_end, OBJ_ENDBLK),
    ].into_iter().chain(addition.block_members.iter().copied().zip([
        OBJ_LINE, OBJ_LINE, OBJ_CIRCLE, OBJ_ARC, OBJ_HATCH, OBJ_HATCH, OBJ_MTEXT,
    ])).chain(addition.model_members.iter().copied().zip([
        OBJ_INSERT, OBJ_INSERT, OBJ_LWPOLYLINE, OBJ_LWPOLYLINE, OBJ_HATCH, OBJ_MTEXT, OBJ_MTEXT,
    ])) {
        assert!(!original.records.contains_key(&handle.value()), "{what}: new record uses held handle {handle}");
        assert!(expected_new.insert(handle.value(), kind).is_none(), "{what}: additions share handle {handle}");
    }
    let file = DwgWriter::write_to_vec(&doc).unwrap();
    let after = Drawing::from_bytes(&file, true);
    assert_eq!(after.version, before.version, "{what}: addition retains format");
    for (field, span) in FILE_HEADER_VALUES {
        assert_eq!(after.file_header[span.clone()], before.file_header[span.clone()],
            "{what}: addition changed file header {field}");
    }
    let actual_new: BTreeMap<_, _> = after.records.iter().filter(|(h, _)| !original.records.contains_key(*h))
        .map(|(&h, &(k, _))| (h, k)).collect();
    assert_eq!(actual_new, expected_new, "{what}: exactly the planned additional index entries");
    let controls = [
        (before.header.model_space_block_handle, OBJ_BLOCK_HEADER, addition.model_members.as_slice()),
        (before.header.block_control_handle, OBJ_BLOCK_CONTROL, std::slice::from_ref(&addition.block)),
        (before.header.layer_control_handle, OBJ_LAYER_CONTROL, addition.layers.as_slice()),
        (before.header.appid_control_handle, OBJ_APPID_CONTROL, std::slice::from_ref(&addition.app)),
    ];
    for &(handle, code, list) in &controls {
        let handle = handle.value();
        let (kind, place) = before.records.get(&handle).expect("baseline membership record");
        let (written_type, written) = after.records.get(&handle).expect("written membership record");
        assert_eq!((*kind, *written_type), (code, code), "{what}: membership record {handle:X} type");
        members::appended(code, before.version,
            before.decoder.read_record_at(place.start).unwrap().1,
            after.decoder.read_record_at(written.start).unwrap().1, &before.decoder, list);
    }
    for (&handle, &(kind, _)) in &before.records {
        if !controls.iter().any(|(h, ..)| h.value() == handle) {
            assert!(before.record(handle) == after.record(handle), "{what}: untouched record {handle:X} kind {kind} changed or went missing");
        }
    }
    for (handle, expected, owner, table) in [
        (addition.app, addition.app_name.as_str(), before.header.appid_control_handle, "APPID"),
        (addition.layers[0], addition.layer_names[0].as_str(), before.header.layer_control_handle, "LAYER"),
        (addition.layers[1], addition.layer_names[1].as_str(), before.header.layer_control_handle, "LAYER"),
    ] {
        let (kind, place) = &after.records[&handle.value()];
        let (_, mut raw) = after.decoder.read_record_at(place.start).unwrap();
        let (entry, backlink) = after.decoder.read_common_non_entity_data_formed(&mut raw, *kind);
        assert_eq!(raw.read_variable_text(), expected, "{what}: added {table} name at {handle}");
        raw.check_error().expect("complete table entry name");
        assert_eq!((entry.owner_handle, backlink.map(|f| f.code)), (owner.value(), Some(SoftPointer.code())),
            "{what}: table backlink of added {table} {handle}");
    }
    let (_, place) = &after.records[&addition.block.value()];
    let (_, mut raw) = after.decoder.read_record_at(place.start).unwrap();
    members::application_reference(&mut raw.clone(), after.version, addition.app.value(), what);
    let (block, backlink) = after.decoder.read_common_non_entity_data_formed(&mut raw, OBJ_BLOCK_HEADER);
    assert_eq!((block.owner_handle, backlink.map(|f| f.code)), (before.header.block_control_handle.value(), Some(SoftPointer.code())),
        "{what}: table backlink of added block");
    assert_xdata(&block.common.eed_raw, addition.app.value(), "definition", round, after.version, what);
    let name = members::block_references(&mut raw, after.version, addition.block_start, &addition.block_members,
        addition.block_end, &addition.model_members[..2], what);
    assert_eq!(name, addition.block_name, "{what}: added block record name");
    let default_layer = doc.layers.get("0").expect("layer 0").handle.value();
    for handle in [addition.block_start, addition.block_end].iter().chain(&addition.block_members) {
        let (kind, place) = &after.records[&handle.value()];
        let (_, mut raw) = after.decoder.read_record_at(place.start).unwrap();
        if *kind == OBJ_BLOCK {
            members::entity_references(&mut raw.clone(), *kind, &after.decoder, after.version,
                members::EntityOwner::Block(addition.block.value()), default_layer, what);
            after.decoder.read_common_entity_data(&mut raw, OBJ_BLOCK);
            assert_eq!(raw.read_variable_text(), addition.block_name, "{what}: added BLOCK marker name");
            raw.check_error().expect("complete BLOCK marker name");
        } else {
            members::entity_references(&mut raw, *kind, &after.decoder, after.version,
                members::EntityOwner::Block(addition.block.value()), default_layer, what);
        }
    }
    for (i, handle) in addition.model_members.iter().enumerate() {
        let (kind, place) = &after.records[&handle.value()];
        let (_, mut raw) = after.decoder.read_record_at(place.start).unwrap();
        let layer = scene::MODEL_LAYER_INDICES[i];
        members::entity_references(&mut raw.clone(), *kind, &after.decoder, after.version,
            members::EntityOwner::Model(before.header.model_space_block_handle.value()), addition.layers[layer].value(), what);
        members::application_reference(&mut raw.clone(), after.version, addition.app.value(), what);
        let entity = after.decoder.read_common_entity_data(&mut raw, *kind);
        let owner = ["symbol", "symbol", "tray", "tray", "tray", "label", "label"][i];
        assert_xdata(&entity.common.eed_raw, addition.app.value(), owner, i, after.version, what);
        match i {
            0 | 1 => {
                assert_eq!(raw.clone().read_typed_handle(), (addition.block.value(), HardPointer), "{what}: INSERT block pointer");
                let insert = entity_bytes::read_insert(&mut raw, after.decoder.version());
                assert!(!insert.has_attribs, "{what}: added INSERT owns no attributes");
                assert_eq!(insert.rotation, [0.0, std::f64::consts::FRAC_PI_2][i], "{what}: reference angle");
            }
            4 => {
                assert_eq!(entity.color.true_color_rgb(), Some((221, 81, 76)), "{what}: true-colour hatch");
                assert!(entity_bytes::read_hatch(&mut raw, after.decoder.version()).is_solid, "{what}: solid hatch");
            }
            5 | 6 => {
                let text = entity_bytes::read_mtext(&mut raw, after.decoder.version(), after.version);
                if i == 5 {
                    assert_eq!((text.attachment_point, text.x_direction), (5, Vector3::UNIT_Y), "{what}: turned, middle-attached text");
                } else {
                    assert!(text.value == "Rise \u{21a5} Fall \u{21a7}" || text.value == r"Rise \U+21A5 Fall \U+21A7",
                        "{what}: both Unicode arrows survive: {:?}", text.value);
                }
            }
            _ => (),
        }
    }
    let mut expected = before.header.clone();
    expected.handle_seed = seed;
    if let Some(widened) = addition.bounds {
        expected.model_space_extents_min = widened.min;
        expected.model_space_extents_max = widened.max;
    }
    assert!(after.header == expected, "{what}: only HANDSEED and model extents may change in HEADER");
    header_bytes::check(&before.parts[HEADER], &after.parts[HEADER], before.version, before.maintenance, &before.header, &after.header, what);
    assert_parts_after_add(before, &after, what);
    file
}

fn assert_xdata(blocks: &[(u64, Vec<u8>)], app: u64, kind: &str, id: usize, version: DxfVersion, what: &str) {
    let mut owned = blocks.iter().filter(|(a, _)| *a == app);
    let (_, data) = owned.next().expect("added object has its application's data");
    assert!(owned.next().is_none(), "{what}: exactly one block of application data");
    assert_eq!(decode_values(data, version >= DxfVersion::AC1021, |_| None), Some(vec![
        XDataValue::String("drawing.object/1".into()), XDataValue::String(kind.into()), XDataValue::Integer32(id as i32),
    ]), "{what}: application data payload");
}

fn assert_parts_after_add(before: &Drawing, after: &Drawing, what: &str) {
    assert!(before.parts.keys().eq(after.parts.keys()), "{what}: section inventory");
    for (name, section) in &before.parts {
        let written = &after.parts[name];
        match name.as_str() {
            HEADER | OBJECTS | HANDLES => (), // Header fields, physical index and indexed records are checked separately.
            AUX => {
                let at = if before.version >= DxfVersion::AC1032 { 85 } else { 79 };
                let mut expected = section.as_ref().clone();
                expected[at..at + 4].copy_from_slice(&u32::try_from(after.header.handle_seed).unwrap().to_le_bytes());
                assert!(written.as_slice() == expected, "{what}: only HANDSEED may change in the second header");
            }
            FREE if !section.is_empty() => {
                let mut expected = section.as_ref().clone();
                if section.len() == 53 {
                    let marker = 0xffff_0000u32.to_le_bytes();
                    if section[..4] != marker || section[4..8] != marker {
                        let number = u32::from_le_bytes(section[4..8].try_into().unwrap());
                        let delta = u32::try_from(after.header.handle_seed - before.header.handle_seed).unwrap();
                        expected[4..8].copy_from_slice(&(number + delta).to_le_bytes());
                    }
                } else {
                    let number = u64::from_le_bytes(section[8..16].try_into().unwrap());
                    let delta = after.header.handle_seed - before.header.handle_seed;
                    expected[8..16].copy_from_slice(&(number + delta).to_le_bytes());
                }
                assert!(written.as_slice() == expected, "{what}: only the free-space number may move with HANDSEED");
            }
            _ => assert!(written == section, "{what}: untouched section {name} changed"),
        }
    }
}

fn sum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |sum, &byte| {
        (sum ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn fingerprint(bytes: &[u8]) -> (usize, u64) {
    (bytes.len(), sum(bytes))
}

fn read_classes(drawing: &Drawing) -> acadrust::classes::DxfClassCollection {
    read_classes_with_encoding(&drawing.parts[CLASSES], drawing.version, drawing.maintenance,
        encoding_from_dwg_code_page(drawing.code_page)).unwrap()
}

const REWRITE_BYTES: &str = include_str!("support/dwg_empty_rewrite_bytes.txt");
const UNRESOLVED_VALUE_LOSSES: &str = include_str!("support/dwg_empty_rewrite_findings.txt");

fn manifest<const N: usize>(text: &'static str) -> BTreeMap<&'static str, Vec<[&'static str; N]>> {
    let mut result = BTreeMap::new();
    let mut fixture = None;
    for line in text.lines().filter(|line| !line.is_empty() && !line.starts_with('#')) {
        if let Some(name) = line.strip_prefix("@ ") {
            assert!(result.insert(name, Vec::new()).is_none(), "duplicate fixture {name}");
            fixture = Some(name);
        } else {
            let words: Vec<_> = line.split_ascii_whitespace().collect();
            result.get_mut(fixture.expect("fixture heading")).unwrap().push(
                words.try_into().unwrap_or_else(|_| panic!("malformed fixture row: {line}")),
            );
        }
    }
    result
}

fn fingerprint_text((len, digest): (usize, u64)) -> String {
    format!("{len}:{digest:016x}")
}

fn expected_fingerprint(pin: &str) -> (usize, u64) {
    let (len, digest) = pin.split_once(':').expect("length and byte sum");
    (len.parse().unwrap(), u64::from_str_radix(digest, 16).unwrap())
}

fn check_byte_change(
    pins: &mut BTreeMap<&str, (&str, &str, &str)>, key: &str, before: &[u8], after: &[u8],
    what: &str, differences: &mut Vec<String>,
) {
    let expected = pins.remove(key);
    let (before, after) = (fingerprint(before), fingerprint(after));
    if !expected.is_some_and(|(a, b, _)| before == expected_fingerprint(a) && after == expected_fingerprint(b)) {
        let (before, after) = (fingerprint_text(before), fingerprint_text(after));
        differences.push(format!("{what}: unexpected empty rewrite of {key}: {before} -> {after}, expected {expected:?}"));
    }
}

fn appid_order(drawing: &Drawing, handle: u64) -> Vec<u64> {
    let (kind, place) = &drawing.records[&handle];
    assert_eq!(*kind, OBJ_APPID_CONTROL, "record {handle:X} must be APPID_CONTROL");
    let (_, mut raw) = drawing.decoder.read_record_at(place.start).unwrap();
    drawing.decoder.read_common_non_entity_data(&mut raw, *kind);
    let order = read_table_control(&mut raw).entry_handles;
    raw.check_error().expect("complete APPID_CONTROL record");
    order
}

fn check_appid_order_loss(
    original: &Drawing, empty: &Drawing, handle: u64, [source, written, source_pin, written_pin]: [&str; 4],
    what: &str, differences: &mut Vec<String>,
) {
    let parse = |list: &str| list.split(',').map(|h| u64::from_str_radix(h, 16).unwrap()).collect::<Vec<_>>();
    let (before, after) = (appid_order(original, handle), appid_order(empty, handle));
    if before == after || before != parse(source) || after != parse(written)
        || fingerprint(original.record(handle).unwrap()) != expected_fingerprint(source_pin)
        || fingerprint(empty.record(handle).unwrap()) != expected_fingerprint(written_pin)
    {
        differences.push(format!("{what}: reported APPID order loss at {handle:X} not reproduced: \
            {before:X?} -> {after:X?}, expected [{source}] -> [{written}] with record pins {source_pin} -> {written_pin}"));
    }
}

fn check_unresolved_class_flags(
    original: &Drawing, empty: &Drawing, findings: Vec<[&str; 6]>, what: &str, differences: &mut Vec<String>,
) {
    // These were stated by AutoCAD and lost on an empty rewrite. The list is
    // a census of unresolved losses, not permission to clear those bits.
    if original.parts[CLASSES] == empty.parts[CLASSES] && findings.is_empty() { return; }
    let (old, new) = (read_classes(original), read_classes(empty));
    let (before_sum, after_sum) = (fingerprint(&original.parts[CLASSES]), fingerprint(&empty.parts[CLASSES]));
    let new: BTreeMap<_, _> = new.iter().map(|class| (class.class_number, class)).collect();
    let mut expected: BTreeMap<_, _> = findings.into_iter().map(|[number, name, a, b, source, written]| {
        (number.parse::<i16>().unwrap(), (name, a.parse::<bool>().unwrap(), b.parse::<bool>().unwrap(), source, written))
    }).collect();
    for class in old.iter() {
        let Some(written) = new.get(&class.class_number) else { continue; };
        if class.was_zombie == written.was_zombie { continue; }
        let known = expected.remove(&class.class_number);
        if !known.is_some_and(|(name, a, b, source, output)| {
            class.dxf_name == name && written.dxf_name == name && class.was_zombie == a && written.was_zombie == b
                && before_sum == expected_fingerprint(source) && after_sum == expected_fingerprint(output)
        }) {
            differences.push(format!("{what}: unexpected was-a-proxy change for class {}: {} -> {} (expected {known:?})",
                class.dxf_name, class.was_zombie, written.was_zombie));
        }
    }
    if !expected.is_empty() {
        differences.push(format!("{what}: reported AutoCAD value losses not reproduced: {expected:?}"));
    }
}

// Compare the format signature as a version and all other common file-head
// bytes as bytes, except the addresses below. Unknown bytes are not assumed
// to be padding. From 0x80 on, do not compare the format-specific container
// headers, which include page layout, compression metadata and unknown fields.
const FILE_HEADER_VALUES: &[(&str, Range<usize>)] = &[
    // 0x00..0x06: format signature, compared as the version.
    ("unknown-06", 0x06..0x0b),
    ("maintenance-byte", 0x0b..0x0c),
    ("format-marker", 0x0c..0x0d),
    // 0x0D..0x11: preview address; the preview is checked separately.
    ("writer-version", 0x11..0x12),
    ("writer-maintenance-byte", 0x12..0x13),
    ("code-page", 0x13..0x15),
    ("unknown-15", 0x15..0x16),
    ("writer-version-repeat", 0x16..0x18),
    ("security-type", 0x18..0x1c),
    ("unknown-1c", 0x1c..0x20),
    // 0x20..0x28: summary and VBA addresses; the sections are checked separately.
    ("marker-28", 0x28..0x2c),
    // 0x2C..0x30: AppInfo address; the section is checked separately.
    ("unknown-30", 0x30..0x34),
    ("unknown-34", 0x34..0x38),
    ("unknown-38", 0x38..0x3c),
    ("maintenance-word", 0x3c..0x40),
    ("writer-maintenance-word", 0x40..0x44),
    ("padding-or-unknown-44", 0x44..0x80),
];

fn empty_changes(
    original: &Drawing, empty: &Drawing, rows: Vec<[&str; 4]>, findings: Vec<[&str; 6]>,
    what: &str, differences: &mut Vec<String>,
) {
    assert_eq!(empty.version, original.version, "{what}: rewrite retains source format");
    // AppInfo names the program writing the new file instead of the previous
    // writer. The other two provenance sections are not carried on save.
    let app_sum = if empty.version < DxfVersion::AC1027 { 1373247370621783932 } else { 1275669468526640805 };
    assert_eq!(empty.parts.get(APP).map(|b| fingerprint(b)), Some((430, app_sum)), "{what}: writer's own AppInfo");
    for name in NOT_CARRIED {
        assert!(!empty.parts.contains_key(name), "{what}: {name} is not carried");
    }
    let mut pins = BTreeMap::new();
    for [key, source, written, reason] in rows {
        assert!(pins.insert(key, (source, written, reason)).is_none(), "{what}: duplicate pin for {key}");
    }
    for (field, span) in FILE_HEADER_VALUES {
        let (left, right) = (&original.file_header[span.clone()], &empty.file_header[span.clone()]);
        if left != right {
            check_byte_change(&mut pins, &format!("FileHeader:{field}"), left, right, what, differences);
        }
    }
    let mut appid_losses = BTreeMap::new();
    let mut class_findings = Vec::new();
    for row in findings {
        if let ["APPID_ORDER", handle, source, written, source_pin, written_pin] = row {
            let handle = u64::from_str_radix(handle, 16).unwrap();
            assert!(appid_losses.insert(handle, [source, written, source_pin, written_pin]).is_none(),
                "{what}: duplicate APPID order finding at {handle:X}");
        } else {
            class_findings.push(row);
        }
    }
    assert!(original.records.keys().eq(empty.records.keys()), "{what}: empty rewrite changed the handle inventory");
    for &handle in original.records.keys() {
        if let Some(loss) = appid_losses.remove(&handle) {
            check_appid_order_loss(original, empty, handle, loss, what, differences);
            continue;
        }
        let left = original.record(handle).unwrap();
        let right = empty.record(handle).unwrap();
        if left != right {
            check_byte_change(&mut pins, &format!("{handle:X}"), left, right, what, differences);
        }
    }
   fn section_names(drawing: &Drawing) -> impl Iterator<Item = &String> {
       drawing.parts.keys().filter(|name| {
           ![HANDLES, OBJECTS, APP].contains(&name.as_str()) && !NOT_CARRIED.contains(&name.as_str())
       })
   }
   assert!(section_names(original).eq(section_names(empty)), "{what}: empty rewrite changed the logical section inventory");
   for part in section_names(original) {
        let (left, right) = (&original.parts[part], &empty.parts[part]);
        if left != right {
            check_byte_change(&mut pins, part, left, right, what, differences);
        }
    }
    if !pins.is_empty() {
        differences.push(format!("{what}: listed byte changes not reproduced: {pins:?}"));
    }
    assert!(appid_losses.is_empty(), "{what}: APPID order loss names a record not compared");
    check_unresolved_class_flags(original, empty, class_findings, what, differences);
}

fn pdf_definition_without_reference_class() -> Vec<u8> {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    // Start the fixture with only the declaration it needs, not the fresh
    // drawing's default catalog, which includes PDFUNDERLAY.
    doc.dwg_source_version = Some(doc.version);
    doc.classes.clear();
    doc.classes.add_or_update(DxfClass::new("PDFDEFINITION", "AcDbPdfDefinition"));
    let dictionary = doc.ensure_subdictionary("ACAD_PDFDEFINITIONS");
    let mut definition = UnderlayDefinition::pdf("underlay.pdf", "1");
    definition.handle = doc.allocate_handle();
    definition.owner_handle = dictionary;
    let handle = definition.handle;
    doc.objects.insert(handle, ObjectType::UnderlayDefinition(definition));
    let Some(ObjectType::Dictionary(dictionary)) = doc.objects.get_mut(&dictionary) else {
        panic!("PDF definitions dictionary");
    };
    dictionary.add_entry("Underlay", handle);
    for x in [1.0, 2.0] {
        doc.add_entity(EntityType::Line(Line::from_coords(x, 0.0, 0.0, x, 1.0, 0.0))).unwrap();
    }
    DwgWriter::write_to_vec(&doc).unwrap()
}

#[test]
fn added_objects_leave_the_rest() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    fixture_inventory(&root);
    let refused = fs::read(root.join(REFUSED)).unwrap();
    let error = DwgReader::from_stream(Cursor::new(refused)).with_stored_form().read()
        .expect_err("the file with two unidentified sections should be refused");
    assert_eq!(error.to_string(), REFUSAL, "{REFUSED}");
    let mut differences = Vec::new();
    let mut rewrites = manifest(REWRITE_BYTES);
    let mut findings = manifest(UNRESOLVED_VALUE_LOSSES);
    let invented = std::iter::once_with(|| (UNDERLAY, pdf_definition_without_reference_class()));
    let files = FIXTURES.iter().map(|&name| (name, fs::read(root.join(name)).unwrap()));
    for (name, source) in files.chain(invented) {
        let doc = match DwgReader::from_stream(Cursor::new(&source)).with_stored_form().read() {
            Ok(doc) => doc,
            Err(error) => {
                differences.push(format!("{name}: {error}"));
                continue;
            }
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let written = DwgWriter::write_to_vec(&doc).unwrap();
            let original = Drawing::from_bytes(&source, false);
            let empty = Drawing::from_bytes(&written, true);
            if name == UNDERLAY {
                let classes = read_classes(&original);
                assert!(classes.get_by_name("PDFDEFINITION").is_some());
                assert!(classes.get_by_name("PDFUNDERLAY").is_none(), "the synthetic source has no PDFUNDERLAY class");
            }
            empty_changes(&original, &empty, rewrites.remove(name).unwrap_or_default(),
                findings.remove(name).unwrap_or_default(), name, &mut differences);
            let output = added_round(&empty, &original, doc, 1, name);
            let previous = Drawing::from_bytes(&output, true);
            let second = DwgReader::from_stream(Cursor::new(&output)).with_stored_form().read().unwrap();
            let second_empty = Drawing::from_bytes(&DwgWriter::write_to_vec(&second).unwrap(), true);
            let second_name = format!("{name}, second add");
            empty_changes(&previous, &second_empty, Vec::new(), Vec::new(), &second_name, &mut differences);
            added_round(&second_empty, &previous, second, 2, &second_name);
            println!("ADD BOTH ROUNDS {name}");
        }));
        if result.is_err() { differences.push(format!("{name}: byte inspection failed")); }
    }
    assert!(rewrites.is_empty() && findings.is_empty(), "fixture lists contain a drawing not compared");
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}
