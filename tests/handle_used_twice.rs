//! A DWG file can use one handle for two records: its object index gives the
//! handle twice, within one block of the index or in two; or the index is
//! sound and a record states a handle that is another's. Of two such records a
//! read keeps one. A drawing that is read as it is stored is refused instead,
//! before anything is lost, with an error that names the part at fault.
//!
//! In a fourth way the record states another's handle and the index does not
//! list it at all. Such a file is made here too, and what becomes of it is
//! printed and not demanded.
//!
//! Every file is made by the library and changed afterwards, in its bytes,
//! since the library writes no handle twice.

use std::io::Cursor;
use std::ops::RangeInclusive;

use acadrust::entities::{
    AttributeEntity, Circle, Insert, Line, PolyfaceFace, PolyfaceMesh, PolyfaceVertex, PolygonMeshEntity,
    PolygonMeshVertex, Polyline2D, Polyline3D, Vertex2D, Vertex3DPolyline,
};
use acadrust::io::dwg::crc::{crc16, CRC16_SEED};
use acadrust::io::dwg::dwg_stream_readers::handle_reader::read_handles;
use acadrust::io::dwg::dwg_stream_readers::object_reader::DwgObjectReader;
use acadrust::io::dwg::dwg_stream_writers::handle_writer::write_handles;
use acadrust::io::dwg::file_headers::DwgFileHeaderWriterAC18;
use acadrust::tables::{BlockRecord, DimStyle};
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfVersion, EntityType, Handle, Vector3};

const VERSIONS: [DxfVersion; 3] = [DxfVersion::AC1015, DxfVersion::AC1018, DxfVersion::AC1032];

const HANDLES: &str = "AcDb:Handles";
const OBJECTS: &str = "AcDb:AcDbObjects";

const STYLE: u64 = 0x51110;
const FLAT: u64 = 0x53110;
const FLAT_CORNERS: [u64; 2] = [0x53220, 0x53330];
const FLAT_END: u64 = 0x53440;
const REFERENCE: u64 = 0x54110;
const ATTRIBUTE: u64 = 0x54220;
const REFERENCE_END: u64 = 0x54330;
const CIRCLE: u64 = 0x55110;
const LINE: u64 = 0x55220;
const SPATIAL: u64 = 0x57110;
const SPATIAL_CORNERS: [u64; 2] = [0x57220, 0x57330];
const MESH: u64 = 0x58110;
const MESH_CORNERS: [u64; 2] = [0x58220, 0x58330];
const FACES: u64 = 0x59110;
const FACES_CORNERS: [u64; 2] = [0x59220, 0x59330];
const FACE: u64 = 0x59440;

/// The record that takes another's handle, and whose it takes.
const CASES: [(&str, u64, u64); 12] = [
    ("a line at a circle's", LINE, CIRCLE),
    ("a 2D polyline's corner at a circle's", FLAT_CORNERS[1], CIRCLE),
    ("a 3D polyline's corner at a circle's", SPATIAL_CORNERS[1], CIRCLE),
    ("a polygon mesh's corner at a circle's", MESH_CORNERS[1], CIRCLE),
    ("a polyface mesh's corner at a circle's", FACES_CORNERS[1], CIRCLE),
    ("a polyface mesh's face at a circle's", FACE, CIRCLE),
    ("an attribute at a circle's", ATTRIBUTE, CIRCLE),
    ("a 2D polyline's end marker at a circle's", FLAT_END, CIRCLE),
    ("a block reference's end marker at a circle's", REFERENCE_END, CIRCLE),
    ("a 2D polyline's corner at its neighbour's", FLAT_CORNERS[1], FLAT_CORNERS[0]),
    ("a 3D polyline's corner at a mesh corner's", SPATIAL_CORNERS[1], MESH_CORNERS[0]),
    ("a 3D polyline's corner at a dimension style's", SPATIAL_CORNERS[1], STYLE),
];

#[derive(Clone, Copy, Debug)]
enum Way {
    /// The index gives the handle twice in one of its blocks.
    TwiceInOneBlock,
    /// It gives the handle in two of its blocks.
    InTwoBlocks,
    /// The index lists the record under its former handle.
    StatedByTheRecord,
    /// The index does not list the record.
    Unlisted,
}

// ── The sound drawing ───────────────────────────────────────────────────────

fn sound(version: DxfVersion) -> Vec<u8> {
    let at = |handle: u64| Vector3::new(handle as f64, 1.0, 0.0);
    let mut doc = CadDocument::with_version(version);
    let mut style = DimStyle::new("Own");
    style.handle = Handle::new(STYLE);
    doc.dim_styles.add(style).unwrap();
    let mut block = BlockRecord::new("Tagged");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    doc.block_records.add(block).unwrap();

    let mut flat = Polyline2D::new();
    flat.common.handle = Handle::new(FLAT);
    flat.seqend_handle = Some(Handle::new(FLAT_END));
    for handle in FLAT_CORNERS {
        let mut corner = Vertex2D::new(at(handle));
        corner.handle = Handle::new(handle);
        flat.vertices.push(corner);
    }
    let mut reference = Insert::new("Tagged", Vector3::ZERO);
    reference.common.handle = Handle::new(REFERENCE);
    reference.seqend_handle = Some(Handle::new(REFERENCE_END));
    let mut attribute = AttributeEntity::simple("TAG", "text");
    attribute.common.handle = Handle::new(ATTRIBUTE);
    reference.attributes.push(attribute);
    let mut circle = Circle::new();
    circle.common.handle = Handle::new(CIRCLE);
    let mut line = Line::from_coords(1.0, 2.0, 0.0, 3.0, 4.0, 0.0);
    line.common.handle = Handle::new(LINE);
    let mut spatial = Polyline3D::new();
    spatial.common.handle = Handle::new(SPATIAL);
    for handle in SPATIAL_CORNERS {
        let mut corner = Vertex3DPolyline::new(at(handle));
        corner.handle = Handle::new(handle);
        spatial.vertices.push(corner);
    }
    let mut mesh = PolygonMeshEntity::new();
    mesh.common.handle = Handle::new(MESH);
    (mesh.m_vertex_count, mesh.n_vertex_count) = (1, 2);
    for handle in MESH_CORNERS {
        let mut corner = PolygonMeshVertex::new();
        corner.common.handle = Handle::new(handle);
        corner.location = at(handle);
        mesh.vertices.push(corner);
    }
    let mut faces = PolyfaceMesh::new();
    faces.common.handle = Handle::new(FACES);
    for handle in FACES_CORNERS {
        let mut corner = PolyfaceVertex::new(at(handle));
        corner.common.handle = Handle::new(handle);
        faces.add_vertex(corner);
    }
    let mut face = PolyfaceFace::triangle(1, 2, 1);
    face.common.handle = Handle::new(FACE);
    faces.add_face(face);
    for entity in [
        EntityType::Polyline2D(Box::new(flat)),
        EntityType::Insert(Box::new(reference)),
        EntityType::Circle(circle),
        EntityType::Line(line),
        EntityType::Polyline3D(Box::new(spatial)),
        EntityType::PolygonMesh(mesh),
        EntityType::PolyfaceMesh(Box::new(faces)),
    ] {
        doc.add_entity(entity).unwrap();
    }
    DwgWriter::write_to_vec(&doc).unwrap()
}

// ── The file, taken apart and put together ──────────────────────────────────

/// A file's records and its index, whose places count from the begin of the
/// part that holds the records.
struct File {
    bytes: Vec<u8>,
    version: DxfVersion,
    base: i64,
    objects: Vec<u8>,
    index: Vec<(u64, i64)>,
}

fn part(file: &[u8], name: &str) -> Vec<u8> {
    let mut reader = DwgReader::from_stream(Cursor::new(file));
    let info = reader.read_file_header().unwrap();
    reader.get_section_buffer(name, &info).unwrap()
}

impl File {
    fn open(bytes: Vec<u8>) -> Self {
        let info = DwgReader::from_stream(Cursor::new(&bytes)).read_file_header().unwrap();
        let base = info.objects_base_offset;
        let mut index: Vec<_> = read_handles(&part(&bytes, HANDLES)).unwrap().into_iter()
            .map(|(handle, place)| (handle, place - base)).collect();
        index.sort_unstable();
        let version = DxfVersion::parse(&info.version_string).unwrap();
        Self { version, base, objects: part(&bytes, OBJECTS), index, bytes }
    }

    fn place(&self, handle: u64) -> i64 {
        self.index.iter().find(|(listed, _)| *listed == handle).unwrap_or_else(|| panic!("{handle:X} in the index")).1
    }

    /// The bytes from a record's length to its checksum.
    fn record(&mut self, place: i64) -> &mut [u8] {
        let start = usize::try_from(place).unwrap();
        let size = u16::from_le_bytes([self.objects[start], self.objects[start + 1]]);
        assert!(size < 0x8000, "the record's length is one word");
        let mut length = 2;
        if self.version >= DxfVersion::AC1024 {
            // The length of the references follows.
            length += 1 + self.objects[start + 2..].iter().take_while(|byte| **byte & 0x80 != 0).count();
        }
        &mut self.objects[start..start + length + usize::from(size) + 2]
    }

    /// The handle that the record at a place states, and its owner's.
    fn stated(&self, place: i64) -> (u64, u64) {
        let objects = DwgObjectReader::new(self.objects.clone(), self.version, Default::default()).unwrap();
        let (kind, mut bits) = objects.read_record_at(usize::try_from(place).unwrap()).unwrap();
        let common = objects.read_common_entity_data(&mut bits, kind);
        (common.common.handle, common.owner_handle)
    }

    /// The index in the form of a file, with the entries of `second` in a
    /// block of their own.
    fn index_part(&self, second: &[(u64, i64)]) -> Vec<u8> {
        let base = i32::try_from(self.base).unwrap();
        let mut index = write_handles(&self.index, base);
        if !second.is_empty() {
            // The block that ends the index has no entry: its length, 2, and
            // its checksum.
            assert_eq!(index[index.len() - 4..index.len() - 2], [0, 2]);
            index.truncate(index.len() - 4);
            index.extend(write_handles(second, base));
        }
        index
    }

    /// The file with the records and the index as they are now.
    fn close(self, second: &[(u64, i64)]) -> Vec<u8> {
        let index = self.index_part(second);
        let made = if self.version == DxfVersion::AC1015 {
            // The records stay where they are; the index goes to the end,
            // and the table at the head of the file says so.
            let mut file = self.bytes;
            let base = usize::try_from(self.base).unwrap();
            file[base..base + self.objects.len()].copy_from_slice(&self.objects);
            let end = 0x19 + 9 * usize::from(file[0x15]);
            let start = u32::try_from(file.len()).unwrap();
            let entry = file[0x19..end].as_chunks_mut::<9>().0.iter_mut().find(|entry| entry[0] == 2).unwrap();
            entry[1..5].copy_from_slice(&start.to_le_bytes());
            entry[5..].copy_from_slice(&u32::try_from(index.len()).unwrap().to_le_bytes());
            let sum = crc16(CRC16_SEED, &file[..end]);
            file[end..end + 2].copy_from_slice(&sum.to_le_bytes());
            file.extend_from_slice(&index);
            file
        } else {
            let mut reader = DwgReader::from_stream(Cursor::new(&self.bytes));
            let info = reader.read_file_header().unwrap();
            let mut out = Cursor::new(Vec::new());
            let mut writer = DwgFileHeaderWriterAC18::new(self.version, info.acad_maintenance_version, &mut out).unwrap();
            writer.set_code_page(info.code_page);
            for entry in &info.section_descriptors {
                let bytes = match entry.name.as_str() {
                    HANDLES => index.clone(),
                    OBJECTS => self.objects.clone(),
                    _ if entry.pages.is_empty() => vec![0; entry.compressed_size as usize],
                    name => reader.get_section_buffer(name, &info).unwrap(),
                };
                let page = entry.decompressed_size as usize;
                writer.add_section(&mut out, &entry.name, &bytes, entry.encoding == 2, page).unwrap();
            }
            writer.write_file(&mut out).unwrap();
            out.into_inner()
        };
        assert!(part(&made, HANDLES).starts_with(&index), "the file holds the index");
        assert!(part(&made, OBJECTS).starts_with(&self.objects), "the file holds the records");
        made
    }
}

fn bits(bytes: &[u8], at: usize, count: usize) -> u64 {
    (at..at + count).fold(0, |value, bit| value << 1 | u64::from(bytes[bit / 8] >> (7 - bit % 8) & 1))
}

/// The places of the references to `handle`, three bytes long, under one of
/// `codes`: 0 is a record's own handle, 2 to 5 are references to others.
fn places(record: &[u8], codes: RangeInclusive<u64>, handle: u64) -> Vec<usize> {
    (0..=8 * record.len() - 32).filter(|at| {
        codes.contains(&bits(record, *at, 4)) && bits(record, at + 4, 4) == 3 && bits(record, at + 8, 24) == handle
    }).collect()
}

/// Let the one reference at `place` name another handle.
fn point(record: &mut [u8], place: usize, handle: u64) {
    for n in 0..24 {
        let (bit, mask) = (place + 8 + n, 0x80 >> ((place + n) % 8));
        if handle >> (23 - n) & 1 == 1 { record[bit / 8] |= mask } else { record[bit / 8] &= !mask }
    }
    let end = record.len() - 2;
    let sum = crc16(CRC16_SEED, &record[..end]);
    record[end..].copy_from_slice(&sum.to_le_bytes());
}

/// The sound drawing with `taker` at the handle of `holder`.
fn made(version: DxfVersion, taker: u64, holder: u64, way: Way) -> Vec<u8> {
    let mut file = File::open(sound(version));
    let place = file.place(taker);
    let (stated, owner) = file.stated(place);
    assert_eq!(stated, taker);
    if !matches!(way, Way::StatedByTheRecord) && owner != 0 {
        // The owner that lists its parts one by one names it by its new handle.
        let owner = file.place(owner);
        let record = file.record(owner);
        if let [at] = places(record, 2..=5, taker)[..] { point(record, at, holder); }
    }
    let record = file.record(place);
    let [at] = places(record, 0..=0, taker)[..] else { panic!("{taker:X}: its own handle") };
    point(record, at, holder);
    assert_eq!(file.stated(place).0, holder, "the record states the other's handle");
    let listed = file.index.iter().position(|(handle, _)| *handle == taker).unwrap();
    let mut second = Vec::new();
    match way {
        Way::StatedByTheRecord => {}
        Way::Unlisted => { file.index.remove(listed); }
        Way::TwiceInOneBlock => {
            file.index.remove(listed);
            let at = file.index.iter().position(|(handle, _)| *handle == holder).unwrap();
            file.index.insert(at + 1, (holder, place));
        }
        Way::InTwoBlocks => {
            file.index.remove(listed);
            second.push((holder, place));
        }
    }
    file.close(&second)
}

// ── The tests ───────────────────────────────────────────────────────────────

fn read_as_stored(file: &[u8]) -> Result<CadDocument, String> {
    DwgReader::from_stream(Cursor::new(file)).with_stored_form().read().map_err(|error| error.to_string())
}

fn cases() -> impl Iterator<Item = (DxfVersion, &'static str, u64, u64)> {
    VERSIONS.into_iter().flat_map(|version| CASES.map(|(name, taker, holder)| (version, name, taker, holder)))
}

/// Each of the twelve cases, in each format, is refused with an error that
/// names `part` and, where it is one record that is at fault, that record.
fn check_refused(way: Way, part: &str, names_record: bool) {
    let (mut count, mut wrong) = (0, Vec::new());
    for (version, name, taker, holder) in cases() {
        count += 1;
        match read_as_stored(&made(version, taker, holder, way)) {
            Ok(_) => wrong.push(format!("{version:?}, {name}: read without a word")),
            Err(error) => {
                let record = format!("{taker:x}");
                if !error.contains(part) || names_record && !error.to_ascii_lowercase().contains(&record) {
                    wrong.push(format!("{version:?}, {name}: {error}"));
                }
            }
        }
    }
    assert_eq!(count, 36);
    assert!(wrong.is_empty(), "{way:?}: {} of {count} not refused for {part}\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn control_a_drawing_taken_apart_and_put_together_is_read_as_stored() {
    for version in VERSIONS {
        let bytes = File::open(sound(version)).close(&[]);
        let document = read_as_stored(&bytes).unwrap_or_else(|error| panic!("{version:?}: {error}"));
        for handle in [CIRCLE, LINE, FLAT, REFERENCE, SPATIAL, MESH, FACES] {
            assert!(document.get_entity(Handle::new(handle)).is_some(), "{version:?}: {handle:X}");
        }
        // A second block of the index is no fault by itself.
        let mut file = File::open(sound(version));
        let last = file.index.pop().unwrap();
        read_as_stored(&file.close(&[last])).unwrap_or_else(|error| panic!("{version:?}, an index of two blocks: {error}"));
    }
}

#[test]
fn control_a_handle_that_the_index_gives_twice_in_one_block_is_refused() {
    check_refused(Way::TwiceInOneBlock, HANDLES, false);
}

#[test]
fn control_a_handle_that_the_index_gives_in_two_blocks_is_refused() {
    check_refused(Way::InTwoBlocks, HANDLES, false);
}

#[test]
fn control_a_record_that_states_anothers_handle_is_refused() {
    check_refused(Way::StatedByTheRecord, OBJECTS, true);
}

/// A limit, which this test does not hold in its place: a record that the
/// index does not list can be left out of the drawing without a word. The
/// files are as they are said to be, their reading ends, and the outcome is
/// printed.
#[test]
fn limit_a_record_that_the_index_does_not_list_can_be_left_out() {
    let (mut read, mut refused) = (0, 0);
    for (version, name, taker, holder) in cases() {
        let before = File::open(sound(version));
        let place = before.place(taker);
        let bytes = made(version, taker, holder, Way::Unlisted);
        let after = File::open(bytes.clone());
        assert_eq!(after.stated(place).0, holder, "{version:?}, {name}: the record stands in the file");
        assert!(after.index.iter().all(|(handle, at)| *handle != taker && *at != place), "{version:?}, {name}: it is not listed");
        assert_eq!(after.index.len() + 1, before.index.len(), "{version:?}, {name}: every other is listed");
        match read_as_stored(&bytes) {
            Ok(_) => read += 1,
            Err(error) => {
                refused += 1;
                println!("{version:?}, {name}: {error}");
            }
        }
    }
    println!("a record that the index does not list: {read} drawings read, {refused} refused");
    assert_eq!(read + refused, 36);
}
