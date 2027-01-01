//! What becomes of a drawing's records when an entity is added that brings handles of its own.
//!
//! An entity brings its own handle and those of the records it owns: a block reference's
//! attributes, the corners of a 2D and of a 3D polyline and of a polygon mesh, the corners and
//! faces of a polyface mesh, and the end marker (SEQEND) of each of the five. A DWG file has one
//! record at a handle, so where the drawing already holds one of these handles, two records claim
//! one place and the file keeps one of them.
//!
//! What the tests ask of the functions a caller adds an entity with, `add_entity`,
//! `add_paper_space_entity` and `add_entity_to_layout`:
//! - every handle the entity brings is counted, before the entity is given one of its own;
//! - where the entity's own handle, an attribute's, a 3D polyline's or a mesh's corner's or a face's
//!   is held by another entity, an object, a table's record, a table itself or the record that
//!   begins or ends a block, the add is refused and the document is as it was. One table is left out:
//!   the viewports' headers table, whose records hold their handles and which itself does not;
//! - where an end marker's or a 2D polyline's corner's is held, the writer gives the record another
//!   handle, and with a 2D polyline every corner and the end marker. Such a record keeps its extended
//!   data and loses its reactors and its extension dictionary. So the add is refused where one of the
//!   records that would get another handle carries a reactor or an extension dictionary, and else taken.
//!   In the oldest format, AC1009, the end marker of a block reference and of a polyface mesh keeps the
//!   held handle all the same, and the file has both records under it. The writer gives another handle
//!   to a part of any other kind too, but no add brings it one that is held as above;
//! - where only a part of another entity holds the handle, nothing is refused. The writer then renews one
//!   of the two parts, which loses its reactors and its extension dictionary without a word. It need not
//!   be the added one: attributes, 3D polylines' and meshes' corners and faces claim their handles before
//!   end markers and 2D polylines;
//! - the refusal is a `DxfError::Custom` that says, in any order and case, the handle in hexadecimal;
//!   what was to be added, the entity by its kind or which of its parts; and what holds the handle,
//!   an entity by its kind, an object, or a table by its name with the record's name. It says those and
//!   no other: not every part an entity can have, nor every kind or table there is. A table's name is
//!   the one the file has for it, `LTYPE` or `APPID`, or one of those that stand beside it in `TABLES`,
//!   and for the viewports' headers one of `VIEWPORT_HEADERS`; another word for the table, "application"
//!   for `APPID`, is not its name. A kind of entity counts as named beside the two where it is written
//!   as the library writes it, in capitals: "cannot insert" names no block reference.
//!
//! A test whose name begins with `control_` holds what stays as it is. One whose name begins with
//! `limit_` holds what the refusal does not see: it says what happens, not what is wished for.
//!
//! A written file is read here by its bytes. The library's reader keeps one entity to a handle, and
//! would not show a record that stands twice or is gone; and since a clone has the kind of what it
//! replaces, each record is held by its content and its owner as well.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

use acadrust::entities::{
    AttributeEntity, Block, BlockEnd, Circle, EntityCommon, Insert, Line, PolyfaceFace, PolyfaceMesh,
    PolyfaceVertex, PolygonMeshEntity, PolygonMeshVertex, Polyline2D, Polyline3D, SubentityData,
    Vertex2D, Vertex3DPolyline, Viewport,
};
use acadrust::io::dwg::dwg_stream_readers::object_reader::{
    common as code, entities as entity_data, objects as object_data, tables as table_data,
    DwgObjectReader,
};
use acadrust::objects::{Dictionary, ObjectType};
use acadrust::tables::{
    AppId, BlockRecord, Layer, Table, TableEntry, Ucs, View, VxTableRecord,
};
use acadrust::xdata::{ExtendedData, ExtendedDataRecord, XDataValue};
use acadrust::{
    AuditIssue, AuditIssueCode, AuditLocation, AuditSeverity, CadDocument, Color, DwgReader, DwgWriter,
    DxfError,
    DxfReader, DxfVersion, DxfWriter, EntityType, Handle, RepairAction, Vector3,
};

// ── A written file, read by its bytes ───────────────────────────────────────

#[derive(Clone, Debug, PartialEq)]
enum Content {
    Line([f64; 3], [f64; 3]),
    Circle([f64; 3], f64),
    /// Insertion point, rotation, the block's record, whether a sequence of attributes follows.
    Insert([f64; 3], f64, u64, bool),
    /// A 2D polyline's thickness and widths, and whether it is closed.
    Flat([f64; 3], bool),
    /// Whether a 3D polyline is closed.
    Spatial(bool),
    /// A polygon mesh's two counts and two densities.
    Mesh([i16; 4]),
    /// How many corners and faces a polyface mesh has.
    Polyface(i16, i16),
    Attribute(String, String),
    Corner([f64; 3]),
    Face([i16; 4]),
    Dictionary(Vec<(String, u64)>),
    /// A table's record: its name.
    Named(String),
    /// A block's record: its name, the records that begin and end it, its layout, its entities.
    Block(String, u64, u64, u64, Vec<u64>),
    /// Anything else is held by its bytes alone.
    Bytes,
}

#[derive(Clone, Debug)]
struct Record {
    kind: i16,
    owner: u64,
    /// How often the handle stands in the file's index.
    times: usize,
    content: Content,
    /// An entity's colour and linetype scale.
    look: Option<(Color, f64)>,
    eed: Vec<(u64, Vec<u8>)>,
    links: Vec<u64>,
    bytes: Vec<u8>,
    /// Up to AC1015, what an entity's record holds after the part every entity has, bit by bit and
    /// without its references: no neighbour is named here.
    body: Vec<bool>,
}

#[derive(Clone)]
struct File {
    version: DxfVersion,
    records: BTreeMap<u64, Record>,
}

/// The pairs of a file's index, a handle and where its record lies, as they stand. The library's own
/// reading of the index is a map, in which a handle that stands twice is one.
fn index(section: &[u8]) -> Vec<(u64, i64)> {
    let mut pairs = Vec::new();
    let mut at = 0;
    while at + 2 <= section.len() {
        let end = at + usize::from(u16::from_be_bytes([section[at], section[at + 1]]));
        at += 2;
        if end <= at {
            break;
        }
        let (mut handle, mut offset) = (0_u64, 0_i64);
        while at < end {
            // Seven bits a byte, the lowest first; the high bit says that another byte follows.
            let (mut step, mut shift) = (0_u64, 0);
            loop {
                let byte = section[at];
                at += 1;
                step |= u64::from(byte & 0x7F) << shift;
                shift += 7;
                if byte & 0x80 == 0 {
                    break;
                }
            }
            handle += step;
            // The same with a sign, the second bit of the last byte.
            let (mut step, mut shift) = (0_i64, 0);
            let negative = loop {
                let byte = section[at];
                at += 1;
                if byte & 0x80 == 0 {
                    step |= i64::from(byte & 0x3F) << shift;
                    break byte & 0x40 != 0;
                }
                step |= i64::from(byte & 0x7F) << shift;
                shift += 7;
            };
            offset += if negative { -step } else { step };
            pairs.push((handle, offset));
        }
        at += 2; // the chunk's checksum
    }
    pairs
}

fn xyz(v: Vector3) -> [f64; 3] {
    [v.x, v.y, v.z]
}

impl File {
    fn read(bytes: &[u8]) -> Self {
        let mut reader = DwgReader::from_stream(Cursor::new(bytes));
        let info = reader.read_file_header().unwrap();
        let version = DxfVersion::from_version_string(&info.version_string);
        let pairs = index(&reader.get_section_buffer("AcDb:Handles", &info).unwrap());
        let mut times = BTreeMap::<u64, usize>::new();
        for (handle, _) in &pairs {
            *times.entry(*handle).or_default() += 1;
        }
        let offsets = pairs
            .into_iter()
            .map(|(handle, offset)| (handle, offset - info.objects_base_offset))
            .collect();
        let section = reader.get_section_buffer("AcDb:AcDbObjects", &info).unwrap();
        let raw = DwgObjectReader::new(section, version, offsets).unwrap();

        let mut records = BTreeMap::new();
        let mut spaces = [0_u64; 2];
        for (&handle, &times) in &times {
            let offset = usize::try_from(raw.offset_for(handle).unwrap()).unwrap();
            let (kind, mut bits) = raw
                .read_record_at(offset)
                .unwrap_or_else(|error| panic!("the record at {handle:X}: {error}"));
            let bytes = bits.raw_merged_data();
            let mut record = Record {
                kind,
                owner: 0,
                times,
                content: Content::Bytes,
                look: None,
                eed: Vec::new(),
                links: Vec::new(),
                bytes,
                body: Vec::new(),
            };
            if code::is_entity_type(kind) {
                let common = raw.read_common_entity_data(&mut bits, kind);
                assert_eq!(common.common.handle, handle, "the handle the record at {handle:X} states");
                // An entity of the paper or of the model space states no owner but which of the two.
                record.owner = match common.entity_mode {
                    0 => common.owner_handle,
                    mode => u64::MAX - u64::from(mode),
                };
                record.look = Some((common.color, common.linetype_scale));
                if version <= DxfVersion::AC1015 {
                    let start = bits.position_in_bits();
                    while bits.position_in_bits() < bits.handle_start() {
                        record.body.push(bits.read_bit());
                    }
                    bits.set_position_in_bits(start);
                }
                record.eed = common.common.eed_raw;
                record.links = common.reactors;
                record.links.extend(common.xdictionary_handle);
            } else if matches!(kind, 42 | 48..=53 | 56 | 57 | 60..=69 | 71..=73 | 79..=82) {
                let common = raw.read_common_non_entity_data(&mut bits, kind);
                assert_eq!(common.common.handle, handle, "the handle the record at {handle:X} states");
                record.owner = common.owner_handle;
            }
            record.content = match kind {
                code::OBJ_LINE => {
                    let line = entity_data::read_line(&mut bits, raw.version());
                    Content::Line(xyz(line.start), xyz(line.end))
                }
                code::OBJ_CIRCLE => {
                    let circle = entity_data::read_circle(&mut bits);
                    Content::Circle(xyz(circle.center), circle.radius)
                }
                code::OBJ_INSERT => {
                    let insert = entity_data::read_insert(&mut bits, raw.version());
                    let (at, block) = (xyz(insert.insert_point), insert.block_handle);
                    Content::Insert(at, insert.rotation, block, insert.has_attribs)
                }
                code::OBJ_POLYLINE_2D => {
                    let own = entity_data::read_polyline2d(&mut bits, raw.version());
                    Content::Flat([own.thickness, own.start_width, own.end_width], own.flags & 1 != 0)
                }
                code::OBJ_POLYLINE_3D => {
                    let own = entity_data::read_polyline3d(&mut bits, raw.version());
                    Content::Spatial(own.closed_flag & 1 != 0)
                }
                code::OBJ_POLYLINE_MESH => {
                    let (_, _, m, n, dense_m, dense_n, _) =
                        entity_data::read_polygon_mesh(&mut bits, raw.version());
                    Content::Mesh([m, n, dense_m, dense_n])
                }
                code::OBJ_POLYLINE_PFACE => {
                    let (corners, faces, _) = entity_data::read_polyface_mesh(&mut bits, raw.version());
                    Content::Polyface(corners, faces)
                }
                code::OBJ_ATTRIB => {
                    let text = entity_data::read_attribute_entity(&mut bits, raw.version(), version);
                    Content::Attribute(text.tag, text.text_data.value)
                }
                code::OBJ_VERTEX_2D => {
                    let corner = entity_data::read_vertex2d(&mut bits, raw.version());
                    Content::Corner([corner.x, corner.y, corner.z])
                }
                code::OBJ_VERTEX_3D | code::OBJ_VERTEX_MESH | code::OBJ_VERTEX_PFACE => {
                    Content::Corner(xyz(entity_data::read_vertex3d(&mut bits).position))
                }
                code::OBJ_VERTEX_PFACE_FACE => {
                    let face = entity_data::read_pface_face(&mut bits);
                    Content::Face([face.index1, face.index2, face.index3, face.index4])
                }
                code::OBJ_DICTIONARY => {
                    let dictionary = object_data::read_dictionary(&mut bits, raw.version());
                    let entries = dictionary.entries.into_iter();
                    Content::Dictionary(entries.map(|entry| (entry.name, entry.handle)).collect())
                }
                code::OBJ_BLOCK_HEADER => {
                    let block = table_data::read_block_header(&mut bits, raw.version());
                    Content::Block(
                        block.name,
                        block.block_entity_handle,
                        block.endblk_handle,
                        block.layout_handle.unwrap_or(0),
                        block.entity_handles,
                    )
                }
                code::OBJ_BLOCK_CONTROL => {
                    let control = table_data::read_block_control(&mut bits);
                    spaces = [control.paper_space_handle, control.model_space_handle];
                    Content::Bytes
                }
                code::OBJ_LAYER | code::OBJ_STYLE | code::OBJ_LTYPE | code::OBJ_APPID
                | code::OBJ_DIMSTYLE | code::OBJ_VPORT | code::OBJ_VIEW | code::OBJ_UCS
                | code::OBJ_VPENT_HDR => {
                    Content::Named(bits.read_variable_text())
                }
                _ => Content::Bytes,
            };
            bits.check_error()
                .unwrap_or_else(|error| panic!("the record at {handle:X}: {error}"));
            records.insert(handle, record);
        }
        for record in records.values_mut() {
            if record.owner >= u64::MAX - 2 {
                record.owner = spaces[usize::from(record.owner == u64::MAX - 2)];
            }
        }
        Self { version, records }
    }

    fn told(&self, handle: Handle) -> String {
        match self.records.get(&handle.value()) {
            Some(record) => record.to_string(),
            None => "nothing".to_string(),
        }
    }

    /// The blocks whose list holds `handle`, once for each time. A list stands in a block's record
    /// from AC1018 on.
    fn lists(&self, handle: Handle) -> Vec<&str> {
        let mut found = Vec::new();
        for record in self.records.values() {
            if let Content::Block(name, .., entities) = &record.content {
                let times = entities.iter().filter(|listed| **listed == handle.value()).count();
                found.extend(std::iter::repeat_n(name.as_str(), times));
            }
        }
        found
    }
}

fn kind_name(kind: i16) -> String {
    match kind {
        code::OBJ_VERTEX_2D => "2D VERTEX".to_string(),
        code::OBJ_VERTEX_3D => "3D VERTEX".to_string(),
        code::OBJ_VERTEX_MESH => "MESH VERTEX".to_string(),
        code::OBJ_VERTEX_PFACE => "POLYFACE VERTEX".to_string(),
        code::OBJ_VERTEX_PFACE_FACE => "POLYFACE FACE".to_string(),
        _ => code::fixed_type_name(kind).map_or_else(|| format!("type {kind}"), str::to_string),
    }
}

impl fmt::Display for Record {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", kind_name(self.kind))?;
        match &self.content {
            Content::Block(name, .., listed) => write!(f, " {name:?} with {listed:X?}")?,
            Content::Dictionary(entries) => {
                let names: Vec<&str> = entries.iter().map(|(name, _)| name.as_str()).collect();
                write!(f, " {names:?}")?;
            }
            Content::Bytes => {}
            content => write!(f, " {content:?}")?,
        }
        write!(f, " of {:X}", self.owner)?;
        if self.times != 1 {
            write!(f, ", {} times in the index", self.times)?;
        }
        Ok(())
    }
}

/// Whether `new` is the record `old` was. A block's record may list more than it did.
fn same(old: &Record, new: &Record, version: DxfVersion) -> bool {
    if (old.kind, old.owner) != (new.kind, new.owner) {
        return false;
    }
    match (&old.content, &new.content) {
        (Content::Block(name, begin, end, layout, listed), Content::Block(n, b, e, l, now)) => {
            let times = |handle| now.iter().filter(|other| *other == handle).count();
            (name, begin, end, layout) == (n, b, e, l) && listed.iter().all(|h| times(h) == 1)
        }
        // Up to AC1015 an entity names the ones before and after it, which an add changes.
        _ if version <= DxfVersion::AC1015 && code::is_entity_type(old.kind) => {
            old.content == new.content
                && old.look == new.look
                && old.body == new.body
                && old.eed == new.eed
                && old.links == new.links
        }
        _ => old.bytes == new.bytes,
    }
}

/// What `after` no longer holds of the records of `before`, each at its handle, once, of its kind, with
/// its content and its owner. Records at `free` and above are not the document's: the writer made them.
fn losses(before: &File, after: &File, free: u64) -> Vec<String> {
    assert_eq!(before.version, after.version);
    let mut found = Vec::new();
    for (handle, old) in before.records.range(..free) {
        assert_eq!(old.times, 1, "{handle:X} in the file written before");
        match after.records.get(handle) {
            None => found.push(format!("{handle:X} held {old} and holds nothing")),
            Some(new) if new.times != 1 || !same(old, new, after.version) => {
                found.push(format!("{handle:X} held {old} and holds {new}"));
            }
            Some(_) => {}
        }
    }
    found
}

fn write(doc: &CadDocument, version: DxfVersion) -> File {
    let bytes = if doc.version == version {
        DwgWriter::write_to_vec(doc)
    } else {
        let mut doc = doc.clone();
        doc.version = version;
        DwgWriter::write_to_vec(&doc)
    };
    let file = File::read(&bytes.unwrap_or_else(|error| panic!("the write failed: {error}")));
    assert_eq!(file.version, version);
    file
}

// ── The entities that own records ───────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Polyline2D,
    Polyline3D,
    PolygonMesh,
    PolyfaceMesh,
    Insert,
}

use Kind::{
    Insert as Reference, PolyfaceMesh as Polyface, PolygonMesh, Polyline2D as Flat,
    Polyline3D as Spatial,
};

const KINDS: [Kind; 5] = [Flat, Spatial, PolygonMesh, Polyface, Reference];

const MODERN: DxfVersion = DxfVersion::AC1032;
const VERSIONS: [DxfVersion; 2] = [DxfVersion::AC1015, DxfVersion::AC1032];

/// A number that stands nowhere else, for an end marker's extended data.
const MARK: i16 = 0x4D4E;
const MARK_APP: &str = "KEPT_DATA";

/// The largest handle there is, and the one value the library keeps for "no handle", as
/// `Handle::new` states it.
const LARGEST: u64 = u64::MAX;
const NO_HANDLE: u64 = 0x5C9D_E1B7_A3F2_468B;

impl Kind {
    /// The records an entity of the kind owns here, the end marker last.
    fn parts(self) -> &'static [&'static str] {
        match self {
            Flat | Spatial => &["corner", "corner", "end marker"],
            PolygonMesh => &["corner", "corner", "corner", "corner", "end marker"],
            Polyface => &["corner", "corner", "corner", "face", "end marker"],
            Reference => &["attribute", "attribute", "end marker"],
        }
    }

    /// Whether an add is refused where the drawing holds the handle of this part, whatever the part
    /// carries. An end marker and a 2D polyline's corner are given another handle by the writer.
    fn refused(self, part: usize) -> bool {
        self != Flat && self.parts()[part] != "end marker"
    }

    fn entity(self, block: &str, at: f64) -> EntityType {
        let points = [
            Vector3::new(at, 0.5, 0.0),
            Vector3::new(at + 1.0, 0.5, 0.0),
            Vector3::new(at, 1.5, 0.0),
            Vector3::new(at + 1.0, 1.5, 0.0),
        ];
        let mut entity = match self {
            Flat => {
                let mut p = Polyline2D::new();
                p.close();
                (p.thickness, p.start_width, p.end_width) = (2.25, 0.5, 0.75);
                p.vertices = points[..2].iter().map(|point| Vertex2D::new(*point)).collect();
                EntityType::Polyline2D(Box::new(p))
            }
            Spatial => {
                let mut p = Polyline3D::new();
                p.close();
                p.vertices = points[..2].iter().map(|point| Vertex3DPolyline::new(*point)).collect();
                EntityType::Polyline3D(Box::new(p))
            }
            PolygonMesh => {
                let mut p = PolygonMeshEntity::new();
                (p.m_vertex_count, p.n_vertex_count) = (2, 2);
                (p.m_smooth_density, p.n_smooth_density) = (5, 7);
                p.vertices = points.iter().map(|point| PolygonMeshVertex::at(*point)).collect();
                EntityType::PolygonMesh(p)
            }
            Polyface => {
                let mut p = PolyfaceMesh::new();
                p.vertices = points[..3].iter().map(|point| PolyfaceVertex::new(*point)).collect();
                p.add_face(PolyfaceFace::triangle(1, 2, 3));
                EntityType::PolyfaceMesh(Box::new(p))
            }
            Reference => {
                let mut insert = Insert::new(block, points[3]);
                insert.rotation = 0.5;
                insert.attributes = ["FIRST", "SECOND"]
                    .iter()
                    .map(|tag| AttributeEntity::new(tag.to_string(), format!("{tag} at {at}")))
                    .collect();
                EntityType::Insert(Box::new(insert))
            }
        };
        entity.common_mut().color = Color::from_index(3);
        entity.common_mut().linetype_scale = 2.5;
        entity
    }
}

/// The handles of the records an entity owns, in the order of [`Kind::parts`].
fn parts(entity: &EntityType) -> Vec<Handle> {
    let (mut handles, marker): (Vec<Handle>, _) = match entity {
        EntityType::Polyline2D(p) => (p.vertices.iter().map(|v| v.handle).collect(), p.seqend_handle),
        EntityType::Polyline3D(p) => (p.vertices.iter().map(|v| v.handle).collect(), p.seqend_handle),
        EntityType::PolygonMesh(p) => {
            (p.vertices.iter().map(|v| v.common.handle).collect(), p.seqend_handle)
        }
        EntityType::PolyfaceMesh(p) => {
            let corners = p.vertices.iter().map(|v| v.common.handle);
            (corners.chain(p.faces.iter().map(|f| f.common.handle)).collect(), p.seqend_handle)
        }
        EntityType::Insert(p) => {
            (p.attributes.iter().map(|a| a.common.handle).collect(), p.seqend_handle)
        }
        _ => return Vec::new(),
    };
    handles.push(marker.unwrap_or(Handle::NULL));
    handles
}

fn set_part(entity: &mut EntityType, part: usize, handle: Handle) {
    let marker = (!handle.is_null()).then_some(handle);
    match entity {
        EntityType::Polyline2D(p) => match p.vertices.get_mut(part) {
            Some(corner) => corner.handle = handle,
            None => p.seqend_handle = marker,
        },
        EntityType::Polyline3D(p) => match p.vertices.get_mut(part) {
            Some(corner) => corner.handle = handle,
            None => p.seqend_handle = marker,
        },
        EntityType::PolygonMesh(p) => match p.vertices.get_mut(part) {
            Some(corner) => corner.common.handle = handle,
            None => p.seqend_handle = marker,
        },
        EntityType::PolyfaceMesh(p) => {
            let corners = p.vertices.iter_mut().map(|v| &mut v.common);
            match corners.chain(p.faces.iter_mut().map(|f| &mut f.common)).nth(part) {
                Some(common) => common.handle = handle,
                None => p.seqend_handle = marker,
            }
        }
        EntityType::Insert(p) => match p.attributes.get_mut(part) {
            Some(attribute) => attribute.common.handle = handle,
            None => p.seqend_handle = marker,
        },
        other => panic!("{} owns no records", other.as_entity().entity_type()),
    }
}

/// Where the extended data and the references of a part are kept: a corner of a 2D or 3D polyline and an
/// end marker have a place of their own for them, the other parts have them as an entity has.
enum Place<'a> {
    Own(&'a mut Option<Box<SubentityData>>),
    Common(&'a mut EntityCommon),
}

fn place(entity: &mut EntityType, part: usize) -> Place<'_> {
    match entity {
        EntityType::Polyline2D(p) => match p.vertices.get_mut(part) {
            Some(corner) => Place::Own(&mut corner.subentity),
            None => Place::Own(&mut p.seqend_data),
        },
        EntityType::Polyline3D(p) => match p.vertices.get_mut(part) {
            Some(corner) => Place::Own(&mut corner.subentity),
            None => Place::Own(&mut p.seqend_data),
        },
        EntityType::PolygonMesh(p) => match p.vertices.get_mut(part) {
            Some(corner) => Place::Common(&mut corner.common),
            None => Place::Own(&mut p.seqend_data),
        },
        EntityType::PolyfaceMesh(p) => {
            let corners = p.vertices.iter_mut().map(|v| &mut v.common);
            match corners.chain(p.faces.iter_mut().map(|f| &mut f.common)).nth(part) {
                Some(common) => Place::Common(common),
                None => Place::Own(&mut p.seqend_data),
            }
        }
        EntityType::Insert(p) => match p.attributes.get_mut(part) {
            Some(attribute) => Place::Common(&mut attribute.common),
            None => Place::Own(&mut p.seqend_data),
        },
        other => panic!("{} owns no records", other.as_entity().entity_type()),
    }
}

/// Whether a part brings extended data, and the reactors and the extension dictionary it brings.
fn carried(entity: &EntityType, part: usize) -> (bool, Vec<u64>) {
    let (data, reactors, dictionary) = match place(&mut entity.clone(), part) {
        Place::Own(None) => return (false, Vec::new()),
        Place::Own(Some(own)) => {
            (!own.extended_data.is_empty(), own.reactors.clone(), own.xdictionary_handle)
        }
        Place::Common(common) => {
            (!common.extended_data.is_empty(), common.reactors.clone(), common.xdictionary_handle)
        }
    };
    (data, reactors.into_iter().chain(dictionary).map(|handle| handle.value()).collect())
}

/// The extension dictionaries `entity`, at `own`, and its parts bring, each with the record that owns it.
fn dictionaries(entity: &EntityType, own: Handle) -> Vec<(Handle, Handle)> {
    let mut found: Vec<_> = entity.common().xdictionary_handle.map(|at| (at, own)).into_iter().collect();
    for (part, handle) in parts(entity).into_iter().enumerate() {
        let dictionary = match place(&mut entity.clone(), part) {
            Place::Own(data) => data.as_ref().and_then(|data| data.xdictionary_handle),
            Place::Common(common) => common.xdictionary_handle,
        };
        found.extend(dictionary.map(|at| (at, handle)));
    }
    found
}

/// The same of a record in a file.
fn carries(record: &Record) -> (bool, Vec<u64>) {
    let mark = MARK.to_le_bytes();
    let marked = record.eed.iter().any(|(_, bytes)| bytes.windows(2).any(|pair| pair == mark));
    (marked, record.links.clone())
}

/// The records `entity` owns as a file holds them, without the end marker: kind, content, handle.
fn owned(entity: &EntityType) -> Vec<(i16, Content, Handle)> {
    let corner = |kind, at: Vector3, handle| (kind, Content::Corner(xyz(at)), handle);
    match entity {
        EntityType::Polyline2D(p) => {
            p.vertices.iter().map(|v| corner(code::OBJ_VERTEX_2D, v.location, v.handle)).collect()
        }
        EntityType::Polyline3D(p) => {
            p.vertices.iter().map(|v| corner(code::OBJ_VERTEX_3D, v.position, v.handle)).collect()
        }
        EntityType::PolygonMesh(p) => p
            .vertices
            .iter()
            .map(|v| corner(code::OBJ_VERTEX_MESH, v.location, v.common.handle))
            .collect(),
        EntityType::PolyfaceMesh(p) => {
            let corners = p
                .vertices
                .iter()
                .map(|v| corner(code::OBJ_VERTEX_PFACE, v.location, v.common.handle));
            let faces = p.faces.iter().map(|f| {
                let content = Content::Face([f.index1, f.index2, f.index3, f.index4]);
                (code::OBJ_VERTEX_PFACE_FACE, content, f.common.handle)
            });
            corners.chain(faces).collect()
        }
        EntityType::Insert(p) => p
            .attributes
            .iter()
            .map(|a| {
                let content = Content::Attribute(a.tag.clone(), a.value.clone());
                (code::OBJ_ATTRIB, content, a.common.handle)
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// How a file holds an entity's end marker.
#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    /// At the handle the entity brought, as the corners and attributes are.
    Kept,
    /// Under whichever handle; and so the corners of a 2D polyline.
    Somewhere,
    None,
}

/// What the file lacks of `entity`, which the document holds at `own` in the block `space`: the record
/// itself, once and in its block's list once, and every record it owns with its content.
fn missing(
    file: &File,
    doc: &CadDocument,
    entity: &EntityType,
    own: Handle,
    space: Handle,
    end: End,
) -> Vec<String> {
    let mut found = Vec::new();
    let block = |name: &str| doc.block_records.get(name).unwrap().handle.value();
    let (kind, content) = match entity {
        EntityType::Line(l) => (code::OBJ_LINE, Content::Line(xyz(l.start), xyz(l.end))),
        EntityType::Circle(c) => (code::OBJ_CIRCLE, Content::Circle(xyz(c.center), c.radius)),
        EntityType::Insert(i) => {
            let sequence = !i.attributes.is_empty() || end != End::None;
            let (at, block) = (xyz(i.insert_point), block(&i.block_name));
            (code::OBJ_INSERT, Content::Insert(at, i.rotation, block, sequence))
        }
        EntityType::Polyline2D(p) => {
            let own = [p.thickness, p.start_width, p.end_width];
            (code::OBJ_POLYLINE_2D, Content::Flat(own, p.is_closed()))
        }
        EntityType::Polyline3D(p) => (code::OBJ_POLYLINE_3D, Content::Spatial(p.is_closed())),
        EntityType::PolygonMesh(p) => {
            let own = [p.m_vertex_count, p.n_vertex_count, p.m_smooth_density, p.n_smooth_density];
            (code::OBJ_POLYLINE_MESH, Content::Mesh(own))
        }
        EntityType::PolyfaceMesh(p) => {
            let (corners, faces) = (p.vertices.len(), p.faces.len());
            let own = Content::Polyface(corners.try_into().unwrap(), faces.try_into().unwrap());
            (code::OBJ_POLYLINE_PFACE, own)
        }
        other => panic!("{} is not added here", other.as_entity().entity_type()),
    };
    let look = Some((entity.common().color, entity.common().linetype_scale));
    let there = file.records.get(&own.value()).is_some_and(|record| {
        record.kind == kind
            && record.content == content
            && record.look == look
            && record.owner == space.value()
            && record.times == 1
    });
    if !there {
        found.push(format!(
            "the added {} {content:?} with {look:?} of {space:X} is not at {own:X}, which holds {} with {:?}",
            kind_name(kind),
            file.told(own),
            file.records.get(&own.value()).and_then(|record| record.look)
        ));
    }
    if file.version > DxfVersion::AC1015 && file.lists(own).len() != 1 {
        found.push(format!("{own:X} stands in the lists of {:?}", file.lists(own)));
    }

    let common = entity.common();
    let mut links: Vec<u64> = common.reactors.iter().map(|handle| handle.value()).collect();
    links.extend(common.xdictionary_handle.map(|handle| handle.value()));
    if file.records.get(&own.value()).is_some_and(|record| record.links != links) {
        let held = &file.records[&own.value()].links;
        found.push(format!("the added {own:X} referred to {links:X?} and refers to {held:X?}"));
    }
    // Whose each is comes from the entity as it was brought, and not from the document after the add.
    for (at, handle) in dictionaries(entity, own) {
        let there = file.records.get(&at.value()).is_some_and(|record| {
            record.kind == code::OBJ_DICTIONARY && record.owner == handle.value() && record.times == 1
        });
        if !there {
            found.push(format!("the dictionary {at:X} of {handle:X} is {}", file.told(at)));
        }
    }

    let owner = own.value();
    let children = || file.records.iter().filter(move |(_, record)| record.owner == owner);
    for (part, (kind, content, handle)) in owned(entity).into_iter().enumerate() {
        let anywhere = end == End::Somewhere && kind == code::OBJ_VERTEX_2D;
        let times = children()
            .filter(|(at, record)| {
                record.kind == kind
                    && record.content == content
                    && record.times == 1
                    && carries(record) == carried(entity, part)
                    && (anywhere || **at == handle.value())
            })
            .count();
        if times != 1 {
            found.push(format!(
                "the {} {content:?} of the added {own:X} with {:X?} stands {times} times; \
                 {handle:X} holds {}",
                kind_name(kind),
                carried(entity, part),
                file.told(handle)
            ));
        }
    }
    // Its extension dictionary is owned by it as well, and is no entity.
    let entities = children().filter(|(_, record)| record.look.is_some());
    let count = entities.filter(|(_, record)| record.kind != code::OBJ_SEQEND).count();
    if count != owned(entity).len() {
        found.push(format!("the added {own:X} owns {count} records and an end marker"));
    }
    if let Some(&marker) = parts(entity).last() {
        let markers: Vec<_> = children().filter(|(_, r)| r.kind == code::OBJ_SEQEND).collect();
        let brought = carried(entity, parts(entity).len() - 1);
        let right = match end {
            End::None => markers.is_empty(),
            End::Kept | End::Somewhere => {
                markers.len() == 1
                    && markers[0].1.times == 1
                    && carries(markers[0].1) == brought
                    && (end == End::Somewhere || *markers[0].0 == marker.value())
            }
        };
        if !right {
            let markers: Vec<String> = markers
                .iter()
                .map(|(at, record)| format!("{at:X} {record} with {:X?}", carries(record)))
                .collect();
            found.push(format!(
                "the added {own:X} brought an end marker with {brought:X?} and has {markers:?}; \
                 {marker:X} holds {}",
                file.told(marker)
            ));
        }
    }
    found
}

// ── The drawings ────────────────────────────────────────────────────────────

struct Drawing {
    name: &'static str,
    doc: CadDocument,
    /// A layout whose block is not the first paper space where there is one.
    layout: String,
    /// The block that references are made to, and whose record, beginning and end hold handles.
    block: String,
    layer: String,
    /// A line in the model space, and one in a block that is written after it.
    line: Handle,
    later: Handle,
    dictionary: Handle,
    /// A handle below the count that nothing holds, where one is known.
    unused: Handle,
}

/// What holds a handle, and the words by one of which each part of a refusal says so.
struct Holder {
    what: String,
    handle: Handle,
    words: Vec<Vec<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum By {
    Line,
    LaterLine,
    Dictionary,
    Root,
    Layer,
    BlockRecord,
    BlockBegin,
    BlockEnd,
    Table(usize),
    /// The last record of a table.
    Record(usize),
}

/// The tables that stand in every file, under the names a refusal may give them.
const TABLES: [&[&str]; 9] = [
    &["BLOCK_RECORD", "BLOCK_RECORDS", "BLOCK", "BLOCKS"],
    &["LAYER", "LAYERS"],
    &["STYLE", "STYLES", "TEXTSTYLE", "TEXT_STYLES"],
    &["LTYPE", "LINETYPE", "LINETYPES", "LINE_TYPE", "LINE_TYPES"],
    &["VIEW", "VIEWS"],
    &["UCS", "UCSS", "UCSES"],
    &["VPORT", "VPORTS", "VIEWPORT", "VIEWPORTS"],
    &["APPID", "APPIDS", "APP_ID", "APP_IDS"],
    &["DIMSTYLE", "DIMSTYLES", "DIM_STYLE", "DIM_STYLES", "DIMENSION_STYLE"],
];

/// The same of the table of the viewports' headers, which a file has in the formats up to AC1015.
const VIEWPORT_HEADERS: &[&str] =
    &["VXTABLE", "VX_TABLE", "VX", "VPENT_HDR", "VPENTHDR", "VIEWPORT_HEADER"];

fn table_handle(doc: &CadDocument, table: usize) -> Handle {
    [
        doc.block_records.handle(),
        doc.layers.handle(),
        doc.text_styles.handle(),
        doc.line_types.handle(),
        doc.views.handle(),
        doc.ucss.handle(),
        doc.vports.handle(),
        doc.app_ids.handle(),
        doc.dim_styles.handle(),
    ][table]
}

/// Handle and name of a table's last record.
fn last_record(doc: &CadDocument, table: usize) -> Option<(Handle, String)> {
    fn last<T: TableEntry>(table: &Table<T>) -> Option<(Handle, String)> {
        table.iter().last().map(|record| (record.handle(), record.name().to_string()))
    }
    match table {
        0 => last(&doc.block_records),
        1 => last(&doc.layers),
        2 => last(&doc.text_styles),
        3 => last(&doc.line_types),
        4 => last(&doc.views),
        5 => last(&doc.ucss),
        6 => last(&doc.vports),
        7 => last(&doc.app_ids),
        _ => last(&doc.dim_styles),
    }
}

fn words(any: &[&str]) -> Vec<String> {
    any.iter().map(|word| word.to_string()).collect()
}

impl Drawing {
    fn holder(&self, by: By) -> Holder {
        let block = self.doc.block_records.get(&self.block).unwrap();
        let name = || words(&[self.block.as_str()]);
        let (handle, words) = match by {
            By::Line => (self.line, vec![words(&["LINE"])]),
            By::LaterLine => (self.later, vec![words(&["LINE"])]),
            By::Dictionary => (self.dictionary, vec![words(&["OBJECT", "DICTIONARY"])]),
            By::Root => {
                (self.doc.header.named_objects_dict_handle, vec![words(&["OBJECT", "DICTIONARY"])])
            }
            By::Layer => {
                let handle = self.doc.layers.get(&self.layer).unwrap().handle;
                (handle, vec![words(TABLES[1]), words(&[self.layer.as_str()])])
            }
            By::BlockRecord => (block.handle, vec![words(TABLES[0]), name()]),
            By::BlockBegin | By::BlockEnd => {
                let (handle, kind) = match by {
                    By::BlockBegin => (block.block_entity_handle, "BLOCK"),
                    _ => (block.block_end_handle, "ENDBLK"),
                };
                // A drawing as read has the two as entities as well, which a refusal may name.
                let mut words = name();
                if self.doc.get_entity(handle).is_some() {
                    words.push(kind.to_string());
                }
                (handle, vec![words])
            }
            By::Table(table) => (table_handle(&self.doc, table), vec![words(TABLES[table])]),
            By::Record(table) => {
                let (handle, name) = last_record(&self.doc, table).unwrap();
                (handle, vec![words(TABLES[table]), vec![name]])
            }
        };
        let what = match by {
            By::Table(table) => format!("the {} table", TABLES[table][0]),
            By::Record(table) => format!("a record of the {} table", TABLES[table][0]),
            _ => format!("{by:?}"),
        };
        assert!(!handle.is_null(), "{}: {what} has no handle", self.name);
        Holder { what, handle, words }
    }
}

fn line(x: f64) -> EntityType {
    EntityType::Line(Line::from_coords(x, 7.25, 0.0, x + 3.5, 8.75, 0.0))
}

fn with_handle(mut entity: EntityType, handle: Handle) -> EntityType {
    entity.common_mut().handle = handle;
    entity
}

/// The handle the document gives next.
fn next(doc: &CadDocument) -> u64 {
    doc.next_handle().max(doc.header.handle_seed)
}

fn add_block(doc: &mut CadDocument, name: &str) -> Handle {
    let mut record = BlockRecord::new(name);
    record.handle = doc.allocate_handle();
    record.block_entity_handle = doc.allocate_handle();
    record.block_end_handle = doc.allocate_handle();
    let handle = record.handle;
    doc.block_records.add(record).unwrap();
    handle
}

/// An entity of `kind` that owns records, itself and each of them under a handle of the document's.
fn fresh(kind: Kind, doc: &mut CadDocument, block: &str, at: f64) -> EntityType {
    let mut entity = with_handle(kind.entity(block, at), doc.allocate_handle());
    for part in 0..kind.parts().len() {
        set_part(&mut entity, part, doc.allocate_handle());
    }
    entity
}

/// A new document with one of everything that can hold a handle, and one of each kind of entity that
/// owns records.
fn built() -> Drawing {
    built_as(MODERN)
}

fn built_as(version: DxfVersion) -> Drawing {
    let mut doc = CadDocument::with_version(version);
    let mut app = AppId::new(MARK_APP);
    app.handle = doc.allocate_handle();
    doc.app_ids.add(app).unwrap();
    let mut layer = Layer::new("KEPT_ONE");
    layer.handle = doc.allocate_handle();
    doc.layers.add(layer).unwrap();
    let (mut view, mut ucs) = (View::new("KEPT_VIEW"), Ucs::new("KEPT_AXES"));
    (view.handle, ucs.handle) = (doc.allocate_handle(), doc.allocate_handle());
    doc.views.add(view).unwrap();
    doc.ucss.add(ucs).unwrap();
    doc.add_layout("Kept sheet").unwrap();
    let block = add_block(&mut doc, "KEPT_TWO");
    let line_handle = doc.add_entity(line(100.0)).unwrap();
    let mut inside = line(200.0);
    inside.common_mut().owner_handle = block;
    let later = doc.add_entity(inside).unwrap();
    let dictionary = doc.ensure_subdictionary("KEPT_THREE");
    if let Some(ObjectType::Dictionary(d)) = doc.objects.get_mut(&dictionary) {
        d.add_entry("LINE", line_handle);
    }
    for (kind, at) in KINDS.into_iter().zip([300.0, 310.0, 320.0, 330.0, 340.0]) {
        let entity = fresh(kind, &mut doc, "KEPT_TWO", at);
        doc.add_entity(entity).unwrap();
    }
    let unused = doc.allocate_handle();
    doc.add_entity(line(400.0)).unwrap();
    Drawing {
        name: if version == MODERN { "a new document" } else { "a new AC1015 document" },
        doc,
        layout: "Kept sheet".to_string(),
        block: "KEPT_TWO".to_string(),
        layer: "KEPT_ONE".to_string(),
        line: line_handle,
        later,
        dictionary,
        unused,
    }
}

/// That document written as AC1015 and read: a drawing as read that is at the older format when something
/// is added to it.
fn reread() -> Drawing {
    let mut drawing = built_as(VERSIONS[0]);
    let bytes = DwgWriter::write_to_vec(&drawing.doc).unwrap();
    drawing.name = "an AC1015 drawing";
    drawing.doc = DwgReader::from_stream(Cursor::new(bytes)).read().unwrap();
    assert_eq!(drawing.doc.version, VERSIONS[0]);
    assert!(line_ends(drawing.doc.get_entity(drawing.line).unwrap()).is_some());
    drawing
}

/// The document as it is made and the two as read, each with the formats its files are written in: the
/// one it has when something is added to it, and for the new document the older one as well.
fn drawings() -> [(Drawing, &'static [DxfVersion]); 4] {
    [
        (built(), &VERSIONS),
        (read(), &VERSIONS[1..]),
        (built_as(VERSIONS[0]), &VERSIONS[..1]),
        (reread(), &VERSIONS[..1]),
    ]
}

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// A drawing of the repository, as read.
fn read() -> Drawing {
    let doc = DwgReader::from_file(root().join("tests/fixtures/issue177/annotative_2018.dwg"))
        .unwrap()
        .read()
        .unwrap();
    assert_eq!(doc.version, MODERN);
    let lines: Vec<(Handle, Handle)> = doc
        .entities()
        .filter(|entity| matches!(entity, EntityType::Line(_)))
        .map(|entity| (entity.common().handle, entity.common().owner_handle))
        .collect();
    let model = doc.header.model_space_block_handle;
    let line = lines.iter().find(|(_, owner)| *owner == model).unwrap().0;
    let later = lines.iter().find(|(_, owner)| *owner != model).unwrap().0;
    let dictionary = doc.get_subdictionary("ACAD_GROUP").unwrap();
    let layout = doc
        .objects
        .values()
        .filter_map(|object| match object {
            ObjectType::Layout(layout) if layout.block_record != model => Some(layout.name.clone()),
            _ => None,
        })
        .max()
        .unwrap();
    let block = doc.block_records.iter().last().unwrap().name.clone();
    let layer = doc.layers.iter().last().unwrap().name.clone();
    Drawing {
        name: "annotative_2018.dwg",
        doc,
        layout,
        block,
        layer,
        line,
        later,
        dictionary,
        unused: Handle::NULL,
    }
}

// ── The ways an entity comes into a document ────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    AddEntity,
    AddPaperSpaceEntity,
    AddEntityToLayout,
    RestoreEntityArc,
    ReplaceEntityArc,
}

const ADDS: [Way; 3] = [Way::AddEntity, Way::AddPaperSpaceEntity, Way::AddEntityToLayout];
const PUTS: [Way; 2] = [Way::RestoreEntityArc, Way::ReplaceEntityArc];
const WAYS: [Way; 5] = [
    Way::AddEntity,
    Way::AddPaperSpaceEntity,
    Way::AddEntityToLayout,
    Way::RestoreEntityArc,
    Way::ReplaceEntityArc,
];

impl Way {
    /// The block an entity that names no owner comes into.
    fn space(self, drawing: &Drawing) -> Handle {
        match self {
            Self::AddPaperSpaceEntity => drawing.doc.block_records.get("*Paper_Space").unwrap().handle,
            Self::AddEntityToLayout => drawing
                .doc
                .objects
                .values()
                .find_map(|object| match object {
                    ObjectType::Layout(layout) if layout.name == drawing.layout => {
                        Some(layout.block_record)
                    }
                    _ => None,
                })
                .unwrap(),
            _ => drawing.doc.header.model_space_block_handle,
        }
    }

    /// To restore and to replace, the document first has an entity under the same handle, whose parts
    /// have none; for a restore it is taken out again.
    fn prepare(self, doc: &mut CadDocument, entity: &mut EntityType) {
        if !PUTS.contains(&self) {
            return;
        }
        entity.common_mut().owner_handle = doc.header.model_space_block_handle;
        let mut before = entity.clone();
        for part in 0..parts(entity).len() {
            set_part(&mut before, part, Handle::NULL);
        }
        let handle = doc.add_entity(before).unwrap();
        if self == Self::RestoreEntityArc {
            doc.remove_entity_arc(handle).unwrap();
        }
    }

    /// `Err(None)` where the function gives nothing.
    fn put(
        self,
        doc: &mut CadDocument,
        layout: &str,
        entity: EntityType,
    ) -> Result<Handle, Option<DxfError>> {
        match self {
            Self::AddEntity => doc.add_entity(entity).map_err(Some),
            Self::AddPaperSpaceEntity => doc.add_paper_space_entity(entity).map_err(Some),
            Self::AddEntityToLayout => doc.add_entity_to_layout(entity, layout).map_err(Some),
            Self::RestoreEntityArc => doc.restore_entity_arc(Arc::new(entity)).ok_or(None),
            Self::ReplaceEntityArc => {
                let handle = entity.common().handle;
                doc.replace_entity_arc(handle, Arc::new(entity)).map(|_| handle).ok_or(None)
            }
        }
    }
}

/// Fails with every finding, and says how many cases there were.
fn report(cases: usize, found: &[String]) {
    assert!(cases > 0, "no case was made");
    assert!(found.is_empty(), "{} of {cases} cases:\n{}", found.len(), found.join("\n"));
}

// ── The refusal ─────────────────────────────────────────────────────────────

/// The words of `text` in capitals.
fn plain(text: &str) -> Vec<String> {
    let capitals = text.to_uppercase();
    let words = capitals.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty());
    words.map(str::to_string).collect()
}

/// How often `text` has one of `any`, by whole words.
fn said(text: &str, any: &[String]) -> usize {
    let text = plain(text);
    let times = |words: Vec<String>| text.windows(words.len()).filter(|w| *w == words).count();
    any.iter().map(|words| times(plain(words))).max().unwrap_or(0)
}

/// Whether `text` has the whole word `word` as it is written, in capitals.
fn written(text: &str, word: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric()).any(|other| other == word)
}

fn part_words(part: &str) -> Vec<String> {
    words(match part {
        "corner" => &["CORNER", "VERTEX"],
        "face" => &["FACE"],
        "attribute" => &["ATTRIBUTE", "ATTRIB"],
        _ => &["END_MARKER", "SEQEND", "ENDMARKER"],
    })
}

fn kind_words(entity: &EntityType) -> Vec<String> {
    words(&[entity.as_entity().entity_type()])
}

/// The kinds of entity a refusal could list.
const ENTITIES: [&str; 14] = [
    "LINE", "CIRCLE", "ARC", "ELLIPSE", "POINT", "TEXT", "MTEXT", "SPLINE", "HATCH", "INSERT",
    "POLYLINE", "LWPOLYLINE", "DIMENSION", "VIEWPORT",
];

/// What an error leaves out, the handle, what was to be added or what holds the handle; and what it names
/// beside them, another part, another kind of entity or another table. `also` it may name: the kind of the
/// entity whose part it is. A kind beside them is one written in capitals, as the library writes it; the
/// verb "insert" is none.
fn unsaid(
    error: &DxfError,
    handle: Handle,
    added: &[String],
    also: &[String],
    holder: &[Vec<String>],
) -> Vec<String> {
    let text = error.to_string();
    let mut found = Vec::new();
    if !matches!(error, DxfError::Custom(_)) {
        found.push(format!("the error is {error:?}"));
    }
    let number = format!("{handle:X}");
    if said(&text, &[number.clone(), format!("0x{number}")]) == 0 {
        found.push(format!("{text:?} does not say the handle {number}"));
    }
    // A line under a line's handle may be told in one word for the two.
    if said(&text, added) == 0 {
        found.push(format!("{text:?} does not say what was to be added, by {added:?}"));
    }
    for group in holder {
        if said(&text, group) == 0 {
            found.push(format!("{text:?} does not say what holds the handle, by {group:?}"));
        }
    }
    let named = |word: &String| {
        [added, also].into_iter().chain(holder.iter().map(Vec::as_slice)).any(|group| {
            group.iter().any(|right| said(right, std::slice::from_ref(word)) > 0)
        })
    };
    let others = ["corner", "face", "attribute", "end marker"].map(part_words).into_iter();
    // "Block" stands in a right sentence too, of a block's beginning for one.
    let tables = TABLES[1..].iter().map(|table| words(table));
    let others = others.chain(tables).filter(|other| said(&text, other) > 0);
    let kinds = ENTITIES.into_iter().filter(|kind| written(&text, kind)).map(|kind| words(&[kind]));
    for other in others.chain(kinds).filter(|other| !other.iter().any(named)) {
        found.push(format!("{text:?} names another thing as well, one of {other:?}"));
    }
    found
}

/// What differs in a document that was to be left as it was.
fn changes(before: &CadDocument, after: &CadDocument, recorded: usize, handle: Handle) -> Vec<String> {
    let mut found = Vec::new();
    let mut hold = |what: &str, same: bool| {
        if !same {
            found.push(format!("{what} changed"));
        }
    };
    hold("the number of its entities", before.entity_count() == after.entity_count());
    let entity = format!("what its index gives for {handle:X}");
    hold(&entity, before.get_entity(handle) == after.get_entity(handle));
    let lists = |doc: &CadDocument| -> Vec<Vec<Handle>> {
        doc.block_records.iter().map(|record| record.entity_handles.clone()).collect()
    };
    hold("a block's list", lists(before) == lists(after));
    hold("its own next handle", before.next_handle() == after.next_handle());
    hold("the seed in its header", before.header.handle_seed == after.header.handle_seed);
    hold("what it recorded as changed", recorded == 0);
    hold("something of it", before == after);
    found
}

/// Files a drawing gives before anything is added to it, one for each version asked for.
fn files(drawing: &Drawing, versions: &[DxfVersion]) -> Vec<File> {
    versions.iter().map(|version| write(&drawing.doc, *version)).collect()
}

struct Refused<'a> {
    drawing: &'a Drawing,
    before: &'a [File],
    entity: EntityType,
    /// What was to be added, as a failure says it and by the words a refusal may use.
    added: (&'a str, Vec<String>),
    holder: Holder,
}

impl Refused<'_> {
    /// What is wrong with the answer of one function and with the document and its file after it.
    fn check(&self, way: Way) -> Option<String> {
        let Self { drawing, before, entity, added, holder } = self;
        let mut doc = drawing.doc.clone();
        let recorder = doc.begin_entity_change_recording();
        let answer = way.put(&mut doc, &drawing.layout, entity.clone());
        let recorded = recorder.take_before_images().len();
        doc.end_entity_change_recording();
        let mut found = Vec::new();
        match &answer {
            Ok(own) => {
                found.push(format!("an error was expected that names both, and the add gave {own:X}"));
            }
            Err(None) => found.push("nothing came back".to_string()),
            Err(Some(error)) => {
                let kind = kind_words(entity);
                found.extend(unsaid(error, holder.handle, &added.1, &kind, &holder.words));
                found.extend(changes(&drawing.doc, &doc, recorded, holder.handle));
            }
        }
        for file in *before {
            let after = write(&doc, file.version);
            let mut lost = losses(file, &after, next(&drawing.doc));
            let apart = matches!(
                entity,
                EntityType::Viewport(_) | EntityType::Block(_) | EntityType::BlockEnd(_)
            );
            if let (Ok(own), false) = (&answer, apart) {
                lost.extend(missing(&after, &doc, entity, *own, way.space(drawing), End::Kept));
            }
            found.extend(lost.iter().map(|lost| format!("in the {:?} file {lost}", file.version)));
        }
        (!found.is_empty()).then(|| {
            format!(
                "{}: {way:?} of {} under {:X}, held by {}: {}",
                drawing.name,
                added.0,
                holder.handle,
                holder.what,
                found.join("; ")
            )
        })
    }
}

/// Makes an entity for a drawing, with the handle that is held.
type Make<'a> = Box<dyn Fn(&mut Drawing, Handle) -> EntityType + 'a>;

/// Something to be added: what a failure calls it, what is to hold the handle it brings, the words by
/// which a refusal may say what it was, and the entity for a drawing and a handle.
struct Variant<'a> {
    what: String,
    held: &'a [By],
    words: Vec<String>,
    entity: Make<'a>,
}

/// Adds each under a held handle, through each of the three functions, to each of [`drawings`].
fn check_variants(variants: &[Variant<'_>]) {
    let (mut cases, mut found) = (0, Vec::new());
    for (mut drawing, versions) in drawings() {
        let mut asked = Vec::new();
        for variant in variants {
            for by in variant.held {
                // A drawing as read may have no view and no coordinate system; the new document does.
                if matches!(by, By::Record(table) if last_record(&drawing.doc, *table).is_none()) {
                    assert_eq!(drawing.name, "annotative_2018.dwg");
                    continue;
                }
                let holder = drawing.holder(*by);
                let entity = (variant.entity)(&mut drawing, holder.handle);
                asked.push((variant, holder, entity));
            }
        }
        let before = files(&drawing, versions);
        for (variant, holder, entity) in asked {
            let added = (variant.what.as_str(), variant.words.clone());
            let case = Refused { drawing: &drawing, before: &before, entity, added, holder };
            for way in ADDS {
                cases += 1;
                found.extend(case.check(way));
            }
        }
    }
    report(cases, &found);
}

fn check_refused(
    what: &str,
    held: &[By],
    words: &[String],
    entity: impl Fn(&mut Drawing, Handle) -> EntityType,
) {
    let (what, words) = (what.to_string(), words.to_vec());
    check_variants(&[Variant { what, held, words, entity: Box::new(entity) }]);
}

/// A clone of the drawing's own line, moved.
fn moved_clone(drawing: &mut Drawing, handle: Handle) -> EntityType {
    let mut entity = drawing.doc.get_entity(drawing.line).unwrap().clone();
    if let EntityType::Line(line) = &mut entity {
        line.start = Vector3::new(777_123.25, 888_321.5, 0.0);
        line.end = Vector3::new(777_200.75, 888_400.5, 0.0);
    }
    entity.common_mut().owner_handle = Handle::NULL;
    with_handle(entity, handle)
}

/// A circle as another drawing held it under `handle`.
fn from_another_drawing(_: &mut Drawing, handle: Handle) -> EntityType {
    let mut other = CadDocument::new();
    let circle = Circle::from_coords(555.25, 666.5, 0.0, 55.125);
    let own = other.add_entity(EntityType::Circle(circle)).unwrap();
    with_handle(other.get_entity(own).unwrap().clone(), handle)
}

#[test]
fn a_moved_clone_is_not_added_under_the_handle_of_a_line() {
    check_refused("a moved clone", &[By::Line, By::LaterLine], &words(&["LINE"]), moved_clone);
}

/// A circle under a line's handle and a line under a circle's are two things to be told, and each names
/// the two. Which of them a sentence says is held is for a reader to see.
#[test]
fn the_refusal_of_a_circle_at_a_line_is_not_that_of_a_line_at_a_circle() {
    let circle = || EntityType::Circle(Circle::from_coords(555.25, 666.5, 0.0, 55.125));
    let mut found = Vec::new();
    for way in ADDS {
        let mut sentences = Vec::new();
        for (held, added) in [(line(1.0), circle()), (circle(), line(1.0))] {
            let mut doc = CadDocument::new();
            let (words, holder) = (kind_words(&added), [kind_words(&held)]);
            let handle = doc.add_entity(held).unwrap();
            let error = match way.put(&mut doc, "Layout1", with_handle(added, handle)) {
                Ok(own) => panic!("{way:?}: an error was expected, and the add gave {own:X}"),
                Err(error) => error.unwrap(),
            };
            let lacks = unsaid(&error, handle, &words, &[], &holder);
            if !lacks.is_empty() {
                found.push(format!("{way:?} of {words:?} under {handle:X}: {}", lacks.join("; ")));
            }
            sentences.push(error.to_string());
        }
        assert_ne!(sentences[0], sentences[1], "{way:?}");
    }
    report(2 * ADDS.len(), &found);
}

#[test]
fn an_entity_of_another_drawing_is_not_added_under_the_handle_of_a_line() {
    let held = [By::Line, By::LaterLine];
    check_refused("a circle", &held, &words(&["CIRCLE"]), from_another_drawing);
}

#[test]
fn an_entity_is_not_added_under_the_handle_of_an_object() {
    let held = [By::Dictionary, By::Root];
    check_refused("a circle", &held, &words(&["CIRCLE"]), from_another_drawing);
}

#[test]
fn an_entity_is_not_added_under_the_handle_of_a_tables_record() {
    let held: Vec<By> = (0..TABLES.len()).map(By::Record).collect();
    check_refused("a circle", &held, &words(&["CIRCLE"]), from_another_drawing);
}

#[test]
fn an_entity_is_not_added_under_the_handle_of_a_table() {
    let held: Vec<By> = (0..TABLES.len()).map(By::Table).collect();
    check_refused("a circle", &held, &words(&["CIRCLE"]), from_another_drawing);
}

#[test]
fn an_entity_is_not_added_under_the_handle_of_a_blocks_beginning_or_end() {
    let held = [By::BlockBegin, By::BlockEnd];
    check_refused("a circle", &held, &words(&["CIRCLE"]), from_another_drawing);
}

/// An entity of `kind` whose part at `part` has the handle that is held, for every part of that name.
fn check_refused_part(kind: Kind, name: &str) {
    let parts = (0..kind.parts().len()).filter(|part| kind.parts()[*part] == name);
    let variants: Vec<Variant<'_>> = parts
        .map(|part| Variant {
            what: format!("{kind:?} with {name} {part}"),
            held: &[By::Line, By::LaterLine, By::Dictionary, By::Layer],
            words: part_words(name),
            entity: Box::new(move |drawing, handle| {
                let mut entity = fresh(kind, &mut drawing.doc, &drawing.block, 500.0);
                set_part(&mut entity, part, handle);
                entity
            }),
        })
        .collect();
    check_variants(&variants);
}

#[test]
fn a_block_reference_is_not_added_where_an_attributes_handle_is_held() {
    check_refused_part(Reference, "attribute");
}

#[test]
fn a_3d_polyline_is_not_added_where_a_corners_handle_is_held() {
    check_refused_part(Spatial, "corner");
}

#[test]
fn a_polygon_mesh_is_not_added_where_a_corners_handle_is_held() {
    check_refused_part(PolygonMesh, "corner");
}

#[test]
fn a_polyface_mesh_is_not_added_where_a_corners_handle_is_held() {
    check_refused_part(Polyface, "corner");
}

#[test]
fn a_polyface_mesh_is_not_added_where_a_faces_handle_is_held() {
    check_refused_part(Polyface, "face");
}

/// `add_entity_to_layout` enters a viewport in its layout as well.
#[test]
fn a_refused_viewport_is_not_entered_in_its_layout() {
    check_refused("a viewport", &[By::Line, By::Layer], &words(&["VIEWPORT"]), |_, handle| {
        with_handle(EntityType::Viewport(Box::new(Viewport::new())), handle)
    });
}

/// What a refused entity brings beside the handle that is held is not counted, and an entity that has no
/// handle is given none.
#[test]
fn a_refused_add_counts_nothing_of_what_it_brings() {
    let held = [By::Line, By::Dictionary, By::Layer];
    let variant = |own: Option<u64>| Variant {
        what: format!("Polyline3D with corner 0, corner 1 above the count and its own handle {own:?}"),
        held: &held,
        words: part_words("corner"),
        entity: Box::new(move |drawing, handle| {
            let end = drawing.doc.allocate_handle();
            let count = next(&drawing.doc);
            let mut entity = Spatial.entity("", 500.0);
            set_part(&mut entity, 0, handle);
            set_part(&mut entity, 1, Handle::new(count + 0x20));
            set_part(&mut entity, 2, end);
            with_handle(entity, own.map_or(Handle::NULL, |above| Handle::new(count + above)))
        }),
    };
    check_variants(&[variant(None), variant(Some(0x30))]);
}

#[test]
fn control_an_add_to_a_layout_that_is_not_there_changes_nothing() {
    let mut drawing = built();
    let entity = fresh(Spatial, &mut drawing.doc, "KEPT_TWO", 500.0);
    let handle = Handle::new(next(&drawing.doc) + 9);
    let mut doc = drawing.doc.clone();
    let recorder = doc.begin_entity_change_recording();
    let error = doc.add_entity_to_layout(with_handle(entity, handle), "No such sheet").unwrap_err();
    let recorded = recorder.take_before_images().len();
    doc.end_entity_change_recording();
    assert!(error.to_string().contains("No such sheet"), "{error}");
    report(1, &changes(&drawing.doc, &doc, recorded, handle));
}

// ── A block's own beginning and end ─────────────────────────────────────────

fn beginning(record: &BlockRecord) -> EntityType {
    let mut entity = with_handle(
        EntityType::Block(Box::new(Block::new(record.name.clone(), Vector3::ZERO))),
        record.block_entity_handle,
    );
    entity.common_mut().owner_handle = record.handle;
    entity
}

fn ending(record: &BlockRecord) -> EntityType {
    let mut entity = with_handle(EntityType::BlockEnd(BlockEnd::new()), record.block_end_handle);
    entity.common_mut().owner_handle = record.handle;
    entity
}

/// The library's own makers of blocks add both under the handles the block's record keeps for them.
#[test]
fn control_a_blocks_own_beginning_and_end_are_added_and_added_again() {
    let (new, dwg) = (built(), read());
    let from_dxf = read_dxf(dxf(&new.doc).into_bytes());
    for (name, doc, block) in [
        (new.name, &new.doc, &new.block),
        (dwg.name, &dwg.doc, &dwg.block),
        ("a DXF", &from_dxf, &new.block),
    ] {
        let record = doc.block_records.get(block).unwrap();
        // Adding the block's own markers again must leave no record missing,
        // duplicated or changed. Touch the markers on a baseline copy so both
        // files write them anew instead of comparing against stored bytes.
        let mut baseline = doc.clone();
        for handle in [record.block_entity_handle, record.block_end_handle] {
            let _marker = baseline.get_entity_mut(handle);
        }
        let before = write(&baseline, MODERN);
        let count = next(doc);
        let mut doc = doc.clone();
        for entity in [beginning(record), ending(record)] {
            let handle = entity.common().handle;
            let kind = entity.as_entity().entity_type();
            if doc.get_entity(handle).is_none() {
                assert_eq!(doc.add_entity(entity).unwrap(), handle, "{name}: {kind}");
            }
            let out = doc.remove_entity(handle).unwrap();
            assert_eq!(doc.add_entity(out).unwrap(), handle, "{name}: {kind} again");
            assert_eq!(doc.get_entity(handle).unwrap().as_entity().entity_type(), kind);
        }
        assert_eq!(next(&doc), count, "{name}");
        report(1, &losses(&before, &write(&doc, MODERN), count));
    }
}

/// The record and the entity are one; a second entity is another.
#[test]
fn a_blocks_beginning_that_the_document_has_is_not_added_a_second_time() {
    let mut drawing = built();
    let record = drawing.doc.block_records.get(&drawing.block).unwrap().clone();
    let mut found = Vec::new();
    for (by, entity) in [(By::BlockBegin, beginning(&record)), (By::BlockEnd, ending(&record))] {
        drawing.doc.add_entity(entity.clone()).unwrap();
        let before = files(&drawing, &VERSIONS);
        let (words, holder) = (kind_words(&entity), drawing.holder(by));
        let added = ("a second one", words);
        let case = Refused { drawing: &drawing, before: &before, entity, added, holder };
        found.extend(case.check(Way::AddEntity));
    }
    report(2, &found);
}

/// What is let through is the block's own beginning and end, each under its own handle.
#[test]
fn a_blocks_beginning_or_end_is_not_added_under_the_handle_of_another() {
    let mut drawing = built();
    add_block(&mut drawing.doc, "KEPT_FOUR");
    let before = files(&drawing, &VERSIONS);
    let record = |name: &str| drawing.doc.block_records.get(name).unwrap().clone();
    let (own, other) = (record(&drawing.block), record("KEPT_FOUR"));
    let begin = || drawing.holder(By::BlockBegin);
    let end = || drawing.holder(By::BlockEnd);
    let cases = [
        ("another block's beginning", with_handle(beginning(&other), own.block_entity_handle), begin()),
        ("another block's end", with_handle(ending(&other), own.block_end_handle), end()),
        ("the block's beginning", with_handle(beginning(&own), own.block_end_handle), end()),
        ("the block's end", with_handle(ending(&own), own.block_entity_handle), begin()),
    ];
    let mut found = Vec::new();
    for (what, entity, holder) in cases {
        let words = kind_words(&entity);
        let added = (what, words);
        let case = Refused { drawing: &drawing, before: &before, entity, added, holder };
        found.extend(case.check(Way::AddEntity));
    }
    report(4, &found);
}

/// `add_paper_space_entity` and `add_entity_to_layout` put the entity into a block of their own choice,
/// whatever owner it names: that block's marker is let through, also where it names none.
#[test]
fn control_a_paper_space_blocks_own_beginning_and_end_are_added_into_it() {
    for (drawing, versions) in drawings() {
        for way in [Way::AddPaperSpaceEntity, Way::AddEntityToLayout] {
            let space = way.space(&drawing);
            let record = drawing.doc.block_records.iter().find(|r| r.handle == space).unwrap();
            for marker in [beginning(record), ending(record)] {
                let handle = marker.common().handle;
                // Adding the paper-space block's own marker again must leave no
                // record missing, duplicated or changed. Touch only that marker
                // on a baseline copy so both files write it anew.
                let mut baseline = drawing.doc.clone();
                let _marker = baseline.get_entity_mut(handle);
                let before: Vec<_> = versions.iter().map(|&version| write(&baseline, version)).collect();
                for owner in [space, Handle::NULL] {
                    let mut doc = drawing.doc.clone();
                    let mut marker = marker.clone();
                    marker.common_mut().owner_handle = owner;
                    // A drawing as read has it as an entity.
                    doc.remove_entity(handle);
                    let what = format!("{}: {way:?} of {handle:X} of {owner:X}", drawing.name);
                    let given = way.put(&mut doc, &drawing.layout, marker.clone());
                    assert_eq!(given.unwrap_or_else(|error| panic!("{what}: {error:?}")), handle);
                    let held = doc.get_entity(handle).unwrap();
                    assert_eq!(held.as_entity().entity_type(), marker.as_entity().entity_type());
                    assert_eq!(held.common().owner_handle, space, "{what}");
                    assert_eq!(next(&doc), next(&drawing.doc), "{what}");
                    for file in &before {
                        report(1, &losses(file, &write(&doc, file.version), next(&drawing.doc)));
                    }
                }
            }
        }
    }
}

/// Another block's marker does not become this block's by naming its own block, or this one, as its owner.
#[test]
fn another_blocks_beginning_or_end_is_not_added_into_a_paper_space_block() {
    let (mut cases, mut found) = (0, Vec::new());
    for (mut drawing, versions) in drawings() {
        let record = drawing.doc.block_records.get(&drawing.block).unwrap().clone();
        let markers = [(By::BlockBegin, beginning(&record)), (By::BlockEnd, ending(&record))];
        for (_, marker) in &markers {
            drawing.doc.remove_entity(marker.common().handle);
        }
        let before = files(&drawing, versions);
        for way in [Way::AddPaperSpaceEntity, Way::AddEntityToLayout] {
            for (by, marker) in &markers {
                for owner in [record.handle, way.space(&drawing), Handle::NULL] {
                    cases += 1;
                    let mut entity = marker.clone();
                    entity.common_mut().owner_handle = owner;
                    let what = format!("the marker of another block, of {owner:X}");
                    let added = (what.as_str(), kind_words(&entity));
                    let holder = drawing.holder(*by);
                    let case = Refused { drawing: &drawing, before: &before, entity, added, holder };
                    found.extend(case.check(way));
                }
            }
        }
    }
    report(cases, &found);
}

// ── The table of the viewports' headers ─────────────────────────────────────

/// A document with an entry in that table, and the entry as what holds its handle.
fn with_viewport_header() -> (Drawing, impl Fn() -> Holder) {
    let mut drawing = built_as(VERSIONS[0]);
    let mut entry = VxTableRecord::new("KEPT_FIVE");
    entry.handle = drawing.doc.allocate_handle();
    let handle = entry.handle;
    drawing.doc.vx_table.add(entry).unwrap();
    let holder = move || Holder {
        what: "a viewport header".to_string(),
        handle,
        words: vec![words(VIEWPORT_HEADERS), words(&["KEPT_FIVE"])],
    };
    (drawing, holder)
}

#[test]
fn an_entity_is_not_added_under_the_handle_of_a_viewport_header() {
    let (mut drawing, holder) = with_viewport_header();
    let handle = holder().handle;
    let before = files(&drawing, &VERSIONS[..1]);
    assert_eq!(before[0].records[&handle.value()].content, Content::Named("KEPT_FIVE".to_string()));
    let mut found = Vec::new();
    for way in ADDS {
        let entity = from_another_drawing(&mut drawing, handle);
        let added = ("a circle", kind_words(&entity));
        let holder = holder();
        let case = Refused { drawing: &drawing, before: &before, entity, added, holder };
        found.extend(case.check(way));
    }
    report(ADDS.len(), &found);
}

/// A part meets an entry as it meets any other record: one that the writer gives another handle and that
/// has no references is let through, and both records are kept.
#[test]
fn control_an_owner_is_added_where_a_viewport_header_holds_a_plain_parts_handle() {
    let (drawing, holder) = with_viewport_header();
    let before = files(&drawing, &VERSIONS[..1]);
    let (mut cases, mut found) = (0, Vec::new());
    for kind in KINDS {
        for part in (0..kind.parts().len()).filter(|part| !kind.refused(*part)) {
            let (load, end) = (Load { data: false, link: None }, End::Somewhere);
            let taken = Taken { kind, attributes: true, part, carrier: part, load, own: None, end };
            let (made, lost) = taken.look_at(&drawing, &before, &holder());
            cases += made;
            found.extend(lost);
        }
    }
    report(cases, &found);
}

/// One that has references, or that keeps its handle, is refused.
#[test]
fn an_owner_is_not_added_where_a_viewport_header_holds_a_parts_handle() {
    let (mut drawing, holder) = with_viewport_header();
    let mut asked = Vec::new();
    for kind in KINDS {
        for part in 0..kind.parts().len() {
            let links = if kind.refused(part) { vec![None] } else { LINKS.map(Some).to_vec() };
            for link in links {
                let (load, end) = (Load { data: false, link }, End::Kept);
                let taken =
                    Taken { kind, attributes: true, part, carrier: part, load, own: None, end };
                let entity = taken.entity(&mut drawing.doc, &drawing.block, Some(holder().handle));
                let name = kind.parts()[part];
                let what = format!("{kind:?} with {name} {part} with {load:?}");
                asked.push((what, part_words(name), entity));
            }
        }
    }
    let before = files(&drawing, &VERSIONS[..1]);
    let (mut cases, mut found) = (0, Vec::new());
    for (what, words, entity) in asked {
        let (added, holder) = ((what.as_str(), words), holder());
        let case = Refused { drawing: &drawing, before: &before, entity, added, holder };
        for way in ADDS {
            cases += 1;
            found.extend(case.check(way));
        }
    }
    report(cases, &found);
}

/// A limit, and the one exception among the tables: the record of that table itself, which a file has in
/// the older formats alone, is not looked at, in whichever format the document is.
#[test]
fn limit_an_entity_is_added_under_the_handle_of_the_viewport_headers_table() {
    for (mut drawing, _) in drawings() {
        let handle = drawing.doc.vx_table.handle();
        let taken = drawing.doc.get_entity(handle).is_some() || drawing.doc.objects.contains_key(&handle);
        if handle.is_null() || taken {
            assert_eq!(drawing.name, "annotative_2018.dwg");
            continue;
        }
        for way in ADDS {
            let mut doc = drawing.doc.clone();
            let circle = from_another_drawing(&mut drawing, handle);
            let given = way.put(&mut doc, &drawing.layout, circle);
            assert_eq!(given.ok(), Some(handle), "{}: {way:?}", drawing.name);
            assert!(matches!(doc.get_entity(handle), Some(EntityType::Circle(_))));
        }
    }
}

// ── The count ───────────────────────────────────────────────────────────────

/// An owner put into the drawing with one part `above` the handle the document gives next, and then a
/// line that brings none.
struct Counted {
    what: String,
    doc: CadDocument,
    entity: EntityType,
    own: Handle,
    space: Handle,
    brought: Handle,
    line: Handle,
}

impl Counted {
    fn new(drawing: &Drawing, kind: Kind, part: usize, above: u64, way: Way, own_handle: bool) -> Self {
        let mut doc = drawing.doc.clone();
        let mut entity = fresh(kind, &mut doc, &drawing.block, 500.0);
        way.prepare(&mut doc, &mut entity);
        let brought = Handle::new(next(&doc) + above);
        set_part(&mut entity, part, brought);
        if !own_handle {
            entity.common_mut().handle = Handle::NULL;
        }
        let what = format!("{way:?} of {kind:?} with {} {part} at {brought:X}", kind.parts()[part]);
        let own = way
            .put(&mut doc, &drawing.layout, entity.clone())
            .unwrap_or_else(|error| panic!("{what}: {error:?}"));
        if own_handle {
            assert_eq!(own, entity.common().handle, "{what}: the handle given is not the one brought");
        }
        let line = doc.add_entity(line(900.0)).unwrap();
        Self { what, doc, entity, own, space: way.space(drawing), brought, line }
    }

    /// What the file does not hold of the drawing, the owner with its parts, and the line.
    fn unsaved(&self, drawing: &Drawing, before: &File) -> Option<String> {
        let file = write(&self.doc, before.version);
        let end = if self.line == self.brought { End::Somewhere } else { End::Kept };
        let mut found = losses(before, &file, next(&drawing.doc));
        found.extend(missing(&file, &self.doc, &self.entity, self.own, self.space, end));
        let model = drawing.doc.header.model_space_block_handle;
        found.extend(missing(&file, &self.doc, &line(900.0), self.line, model, End::None));
        (!found.is_empty()).then(|| {
            let (what, line, version) = (&self.what, self.line, before.version);
            format!("{what}, then a line at {line:X}: in the {version:?} file {}", found.join("; "))
        })
    }
}

/// The handle given next is above every handle the owner brought, whatever a file then holds.
fn check_counted(kind: Kind) {
    let (mut cases, mut found) = (0, Vec::new());
    for (drawing, _) in drawings() {
        for part in 0..kind.parts().len() {
            for above in [0, 5] {
                for way in WAYS {
                    cases += 1;
                    let case = Counted::new(&drawing, kind, part, above, way, true);
                    assert!(case.own < case.brought, "{}", case.what);
                    if case.line <= case.brought {
                        let (what, line) = (case.what, case.line);
                        found.push(format!("{}: {what}: the handle given next is {line:X}", drawing.name));
                    }
                }
            }
        }
    }
    report(cases, &found);
}

/// Puts `entity` in by `way` and gives a line that brings no handle: the line's.
fn given_after(drawing: &Drawing, doc: &mut CadDocument, way: Way, entity: &EntityType) -> Handle {
    let what = || format!("{way:?} with {:X?}", parts(entity));
    way.put(doc, &drawing.layout, entity.clone()).unwrap_or_else(|error| panic!("{}: {error:?}", what()));
    doc.add_entity(line(900.0)).unwrap()
}

/// An owner's parts above the count, each of them the highest in turn and the others after it in the order
/// they stand; its own handle below the count, or above it and below the parts.
#[test]
fn the_highest_of_the_handles_an_owner_brings_is_counted() {
    let drawing = built();
    let (mut cases, mut found) = (0, Vec::new());
    for kind in KINDS {
        let count = kind.parts().len();
        for (highest, own_above) in (0..count).flat_map(|part| [(part, false), (part, true)]) {
            for way in WAYS {
                cases += 1;
                let mut doc = drawing.doc.clone();
                let mut entity = fresh(kind, &mut doc, &drawing.block, 500.0);
                let free = next(&doc);
                if own_above {
                    entity.common_mut().handle = Handle::new(free + 2);
                }
                way.prepare(&mut doc, &mut entity);
                for part in 0..count {
                    let place = (part + count - highest - 1) % count;
                    let above = free + 0x10 + u64::try_from(place).unwrap();
                    set_part(&mut entity, part, Handle::new(above));
                }
                let top = parts(&entity)[highest];
                assert_eq!(parts(&entity).into_iter().max(), Some(top));
                let given = given_after(&drawing, &mut doc, way, &entity);
                if given <= top {
                    let own = entity.common().handle;
                    found.push(format!(
                        "{way:?} of {kind:?} at {own:X}, parts at {:X?}: the handle given next is {given:X}",
                        parts(&entity).iter().map(Handle::value).collect::<Vec<_>>()
                    ));
                }
            }
        }
    }
    report(cases, &found);
}

#[test]
fn control_an_owners_own_handle_above_those_of_its_parts_is_counted() {
    let drawing = built();
    for kind in KINDS {
        for way in WAYS {
            let mut doc = drawing.doc.clone();
            let mut entity = fresh(kind, &mut doc, &drawing.block, 500.0);
            let own = Handle::new(next(&doc) + 0x40);
            entity.common_mut().handle = own;
            way.prepare(&mut doc, &mut entity);
            for (part, above) in (0..kind.parts().len()).zip(0x10_u64..) {
                set_part(&mut entity, part, Handle::new(own.value() - 0x40 + above));
            }
            let given = given_after(&drawing, &mut doc, way, &entity);
            assert!(given > own, "{way:?} of {kind:?} at {own:X}: {given:X}");
        }
    }
}

/// An end marker, or a 2D polyline's corner, is let through at a held handle, and what else the owner
/// brings is counted all the same.
#[test]
fn a_part_beside_one_whose_handle_is_held_is_counted() {
    let (mut cases, mut found) = (0, Vec::new());
    for (drawing, _) in drawings() {
        for kind in KINDS {
            let count = kind.parts().len();
            for held in (0..count).filter(|part| !kind.refused(*part)) {
                for other in (0..count).filter(|other| *other != held) {
                    for way in WAYS {
                        cases += 1;
                        let mut doc = drawing.doc.clone();
                        let mut entity = fresh(kind, &mut doc, &drawing.block, 500.0);
                        way.prepare(&mut doc, &mut entity);
                        let brought = Handle::new(next(&doc));
                        set_part(&mut entity, held, drawing.line);
                        set_part(&mut entity, other, brought);
                        let given = given_after(&drawing, &mut doc, way, &entity);
                        if given <= brought {
                            found.push(format!(
                                "{}: {way:?} of {kind:?}, part {held} at the held {:X}, part {other} at \
                                 {brought:X}: the handle given next is {given:X}",
                                drawing.name, drawing.line
                            ));
                        }
                    }
                }
            }
        }
    }
    report(cases, &found);
}

/// And it hides no other handle that is held as well, another part's or the owner's own.
#[test]
fn an_owner_with_a_plain_held_end_marker_is_not_added_where_another_part_is_held_as_well() {
    let mut variants = Vec::new();
    for kind in KINDS {
        for part in (0..kind.parts().len()).filter(|part| kind.refused(*part)) {
            let name = kind.parts()[part];
            variants.push(Variant {
                what: format!("{kind:?} with its end marker at a line and {name} {part}"),
                held: &[By::LaterLine, By::Dictionary, By::Layer],
                words: part_words(name),
                entity: Box::new(move |drawing, handle| {
                    let mut entity = fresh(kind, &mut drawing.doc, &drawing.block, 500.0);
                    set_part(&mut entity, kind.parts().len() - 1, drawing.line);
                    set_part(&mut entity, part, handle);
                    entity
                }),
            });
        }
        for part in (0..kind.parts().len()).filter(|part| !kind.refused(*part)) {
            variants.push(Variant {
                what: format!("{kind:?} with its {} {part} at a line and its own handle", kind.parts()[part]),
                held: &[By::LaterLine, By::Dictionary, By::Layer],
                words: kind_words(&kind.entity("", 0.0)),
                entity: Box::new(move |drawing, handle| {
                    let mut entity = fresh(kind, &mut drawing.doc, &drawing.block, 500.0);
                    set_part(&mut entity, part, drawing.line);
                    with_handle(entity, handle)
                }),
            });
        }
    }
    check_variants(&variants);
}

/// Whether the audit says that the document's count is too low.
fn told_too_low(doc: &CadDocument) -> bool {
    doc.audit().issues.iter().any(|issue| issue.code == AuditIssueCode::InvalidHandleSeed)
}

/// What a caller sees of the count between the add and the next handle that is given, which may put a
/// count right that the add left too low: the audit has nothing to say of it, and both counts are above
/// every handle that was brought. The header's count stands with the document's own or above it, with the
/// part between the two or above both; and the part has the last handle but one, above which one is left.
#[test]
fn a_part_is_counted_before_another_handle_is_given() {
    let drawing = built();
    let (mut cases, mut found) = (0, Vec::new());
    for (kind, way) in KINDS.into_iter().flat_map(|kind| WAYS.map(|way| (kind, way))) {
        for part in 0..kind.parts().len() {
            for (seed, above) in [(0, Some(0)), (0x100, Some(5)), (0x100, Some(0x105)), (0, None)] {
                cases += 1;
                let mut doc = drawing.doc.clone();
                let mut entity = fresh(kind, &mut doc, &drawing.block, 500.0);
                way.prepare(&mut doc, &mut entity);
                let count = next(&doc);
                assert_eq!(count, doc.next_handle());
                doc.header.handle_seed = count + seed;
                let brought = above.map_or(LARGEST - 1, |above| count + above);
                set_part(&mut entity, part, Handle::new(brought));
                assert!(!told_too_low(&doc));
                let own = entity.common().handle;
                assert_eq!(way.put(&mut doc, &drawing.layout, entity).ok(), Some(own));
                let (told, counts) = (told_too_low(&doc), [doc.next_handle(), doc.header.handle_seed]);
                if told || counts.iter().any(|count| *count <= brought) {
                    found.push(format!(
                        "{way:?} of {kind:?} with part {part} at {brought:X}, the header's count {seed:X} \
                         above {count:X}: the counts are {counts:X?}, and the audit reports it: {told}"
                    ));
                }
            }
        }
    }
    report(cases, &found);
}

/// To restore and to replace take a part whose handle is held, and count the others all the same,
/// whichever stands first.
#[test]
fn a_restore_and_a_replacing_count_a_part_beside_one_whose_handle_is_held() {
    let drawing = built();
    let (mut cases, mut found) = (0, Vec::new());
    for (kind, way) in KINDS.into_iter().flat_map(|kind| PUTS.map(|way| (kind, way))) {
        let count = kind.parts().len();
        for held in (0..count).filter(|part| kind.refused(*part)) {
            for other in (0..count).filter(|other| *other != held) {
                cases += 1;
                let mut doc = drawing.doc.clone();
                let mut entity = fresh(kind, &mut doc, &drawing.block, 500.0);
                way.prepare(&mut doc, &mut entity);
                let brought = Handle::new(next(&doc) + 0x40);
                set_part(&mut entity, held, drawing.line);
                set_part(&mut entity, other, brought);
                let given = given_after(&drawing, &mut doc, way, &entity);
                if given <= brought {
                    found.push(format!(
                        "{way:?} of {kind:?}, part {held} at the held {:X}, part {other} at {brought:X}: \
                         the handle given next is {given:X}",
                        drawing.line
                    ));
                }
            }
        }
    }
    report(cases, &found);
}

/// A document counts in two places, and the header's seed may stand above its own next handle: the reader
/// raises it alone over objects it has read. A part above both is counted from the seed.
fn check_seed(above: impl Fn(u64) -> u64, wrong: impl Fn(Handle, Handle, u64) -> bool) {
    let drawing = built();
    let (mut cases, mut found) = (0, Vec::new());
    for kind in KINDS {
        for part in 0..kind.parts().len() {
            for way in WAYS {
                cases += 1;
                let mut doc = drawing.doc.clone();
                let mut entity = fresh(kind, &mut doc, &drawing.block, 500.0);
                way.prepare(&mut doc, &mut entity);
                let own = doc.next_handle();
                let seed = own + 0x100;
                doc.header.handle_seed = seed;
                let brought = Handle::new(above(own));
                set_part(&mut entity, part, brought);
                way.put(&mut doc, &drawing.layout, entity).unwrap();
                let after = doc.header.handle_seed;
                let given = doc.add_entity(line(900.0)).unwrap();
                if after < seed || wrong(given, brought, seed) {
                    found.push(format!(
                        "{way:?} of {kind:?} with part {part} at {brought:X}, the seed at {seed:X}: the seed \
                         is {after:X} and the handle given next {given:X}"
                    ));
                }
            }
        }
    }
    report(cases, &found);
}

#[test]
fn control_a_part_below_the_headers_seed_leaves_the_seed() {
    check_seed(|own| own + 5, |given, _, seed| given.value() != seed);
}

#[test]
fn a_part_above_the_headers_seed_is_counted() {
    check_seed(|own| own + 0x105, |given, brought, _| given <= brought);
}

#[test]
fn the_handles_a_2d_polyline_brings_are_counted() {
    check_counted(Flat);
}

#[test]
fn the_handles_a_3d_polyline_brings_are_counted() {
    check_counted(Spatial);
}

#[test]
fn the_handles_a_polygon_mesh_brings_are_counted() {
    check_counted(PolygonMesh);
}

#[test]
fn the_handles_a_polyface_mesh_brings_are_counted() {
    check_counted(Polyface);
}

#[test]
fn the_handles_a_block_reference_brings_are_counted() {
    check_counted(Reference);
}

/// An owner that has no handle is given one above those of its parts, so not one of them.
#[test]
fn an_owner_with_no_handle_is_not_given_that_of_its_own_part() {
    let drawing = built();
    let before = write(&drawing.doc, MODERN);
    let (mut cases, mut found) = (0, Vec::new());
    for kind in KINDS {
        for part in 0..kind.parts().len() {
            for way in ADDS {
                cases += 1;
                let case = Counted::new(&drawing, kind, part, 0, way, false);
                let lost = case.unsaved(&drawing, &before);
                if case.own <= case.brought || lost.is_some() {
                    let lost = lost.unwrap_or_default();
                    found.push(format!("{}: the owner is given {:X}. {lost}", case.what, case.own));
                }
            }
        }
    }
    report(cases, &found);
}

/// The file holds the drawing, an owner whose part has the handle the document gave next or one above it,
/// and a line added after it, for the parts `holds` names.
fn check_saved(holds: impl Fn(Kind, usize, u64) -> bool) {
    let drawing = built();
    let before = files(&drawing, &VERSIONS);
    let (mut cases, mut found) = (0, Vec::new());
    for kind in KINDS {
        for part in 0..kind.parts().len() {
            for above in [0, 5] {
                if !holds(kind, part, above) {
                    continue;
                }
                for way in WAYS {
                    let case = Counted::new(&drawing, kind, part, above, way, true);
                    for file in &before {
                        cases += 1;
                        found.extend(case.unsaved(&drawing, file));
                    }
                }
            }
        }
    }
    report(cases, &found);
}

/// The writer gives an end marker or a 2D polyline's corner another handle where the line has taken the
/// one it brought; and nothing takes a handle above the next one.
#[test]
fn control_an_owner_and_a_line_added_after_it_are_both_saved() {
    check_saved(|kind, part, above| above > 0 || !kind.refused(part));
}

/// Any other part is lost to the line, or the line to it.
#[test]
fn an_owner_and_a_line_added_after_it_are_both_saved_where_a_part_brought_the_next_handle() {
    check_saved(|kind, part, above| above == 0 && kind.refused(part));
}

// ── The top of the range ────────────────────────────────────────────────────

/// Each part of each kind, with the handle that leaves no room above it, put in by each way; `own` says
/// whether the owner has a handle of its own.
fn check_no_room(brought: u64, own: bool, ways: &[Way]) {
    let drawing = built();
    let brought = Handle::new(brought);
    let (mut cases, mut found) = (0, Vec::new());
    for kind in KINDS {
        for (part, name) in kind.parts().iter().enumerate() {
            for way in ways {
                cases += 1;
                let mut doc = drawing.doc.clone();
                let mut entity = fresh(kind, &mut doc, &drawing.block, 500.0);
                way.prepare(&mut doc, &mut entity);
                set_part(&mut entity, part, brought);
                if !own {
                    entity.common_mut().handle = Handle::NULL;
                }
                let before = doc.clone();
                let recorder = doc.begin_entity_change_recording();
                let answer = way.put(&mut doc, &drawing.layout, entity.clone());
                let recorded = recorder.take_before_images().len();
                doc.end_entity_change_recording();
                let mut wrong = match answer {
                    Ok(handle) => vec![format!("it was taken and gave {handle:X}")],
                    Err(None) if PUTS.contains(way) => Vec::new(),
                    Err(None) => vec!["it gave nothing".to_string()],
                    Err(Some(error)) => {
                        let mut added = kind_words(&entity);
                        added.extend(part_words(name));
                        unsaid(&error, brought, &added, &[], &[])
                    }
                };
                wrong.extend(changes(&before, &doc, recorded, brought));
                if !wrong.is_empty() {
                    let wrong = wrong.join("; ");
                    found.push(format!("{way:?} of {kind:?} with {name} {part} at {brought:X}: {wrong}"));
                }
            }
        }
    }
    report(cases, &found);
}

/// No handle is above the largest there is, so it cannot be counted. A part has it here: with the
/// entity's own handle there, counting it runs over.
#[test]
fn a_part_with_the_largest_handle_is_refused_by_the_adds() {
    check_no_room(LARGEST, true, &ADDS);
}

#[test]
fn a_part_with_the_largest_handle_is_not_restored_and_replaces_nothing() {
    check_no_room(LARGEST, true, &PUTS);
}

/// The same of the entity's own handle. A library that stops on it is told by this test's own assertion.
#[test]
fn an_entity_whose_own_handle_is_the_largest_is_refused_and_not_restored() {
    let drawing = built();
    let largest = Handle::new(LARGEST);
    let (mut cases, mut found) = (0, Vec::new());
    let subjects = [None].into_iter().chain(KINDS.map(Some));
    for (kind, way) in subjects.flat_map(|kind| WAYS.map(|way| (kind, way))) {
        // Nothing in the document has the handle, so there is nothing to replace.
        if way == Way::ReplaceEntityArc {
            continue;
        }
        cases += 1;
        let mut doc = drawing.doc.clone();
        let entity = match kind {
            Some(kind) => fresh(kind, &mut doc, &drawing.block, 500.0),
            None => line(500.0),
        };
        let words = kind_words(&entity);
        let entity = with_handle(entity, largest);
        let before = doc.clone();
        let recorder = doc.begin_entity_change_recording();
        let put = std::panic::AssertUnwindSafe(|| way.put(&mut doc, &drawing.layout, entity));
        let answer = std::panic::catch_unwind(put);
        let recorded = recorder.take_before_images().len();
        doc.end_entity_change_recording();
        let mut wrong = match answer {
            Err(_) => {
                found.push(format!("{way:?} of {kind:?} at {largest:X}: the library stopped"));
                continue;
            }
            Ok(Ok(own)) => vec![format!("it was taken and gave {own:X}")],
            Ok(Err(None)) if way == Way::RestoreEntityArc => Vec::new(),
            Ok(Err(None)) => vec!["it gave nothing".to_string()],
            Ok(Err(Some(error))) => unsaid(&error, largest, &words, &[], &[]),
        };
        wrong.extend(changes(&before, &doc, recorded, largest));
        if !wrong.is_empty() {
            found.push(format!("{way:?} of {kind:?} at {largest:X}: {}", wrong.join("; ")));
        }
    }
    report(cases, &found);
}

/// The count can go above the part, and no handle is then left for the entity.
#[test]
fn an_entity_for_which_no_handle_is_left_is_refused() {
    check_no_room(LARGEST - 1, false, &ADDS);
}

#[test]
fn control_an_entity_with_no_handle_is_not_restored_and_replaces_nothing() {
    check_no_room(LARGEST - 1, false, &PUTS);
}

/// With a handle of its own the entity needs none, and the part's can be counted.
#[test]
fn control_a_part_one_below_the_largest_handle_is_taken_where_the_entity_has_its_own() {
    let drawing = built();
    for kind in KINDS {
        for part in 0..kind.parts().len() {
            for way in WAYS {
                let mut doc = drawing.doc.clone();
                let mut entity = fresh(kind, &mut doc, &drawing.block, 500.0);
                way.prepare(&mut doc, &mut entity);
                set_part(&mut entity, part, Handle::new(LARGEST - 1));
                let own = entity.common().handle;
                let given = way.put(&mut doc, &drawing.layout, entity.clone());
                assert_eq!(given.ok(), Some(own), "{way:?} of {kind:?}, part {part}");
                assert_eq!(parts(doc.get_entity(own).unwrap()), parts(&entity));
            }
        }
    }
}

/// One value is not a handle, and the count does not stop on it.
#[test]
fn after_the_value_below_the_one_that_is_no_handle_a_handle_is_given() {
    let drawing = built();
    let below = Handle::new(NO_HANDLE - 1);
    assert_eq!(below.value() + 1, NO_HANDLE);
    assert!(Handle::new(NO_HANDLE).is_null());
    let (mut cases, mut found) = (0, Vec::new());
    let mut hold = |what: String, given: Handle| {
        cases += 1;
        if given <= below {
            found.push(format!("{what} at {below:X}: the handle given next is {given:X}"));
        }
    };
    for way in WAYS {
        if way != Way::ReplaceEntityArc {
            let mut doc = drawing.doc.clone();
            let mut entity = with_handle(line(500.0), below);
            way.prepare(&mut doc, &mut entity);
            way.put(&mut doc, &drawing.layout, entity).unwrap();
            hold(format!("{way:?} of a line"), doc.add_entity(line(900.0)).unwrap());
        }
        for kind in KINDS {
            for (part, name) in kind.parts().iter().enumerate() {
                for own in [true, false] {
                    if !own && PUTS.contains(&way) {
                        continue;
                    }
                    let mut doc = drawing.doc.clone();
                    let mut entity = fresh(kind, &mut doc, &drawing.block, 500.0);
                    way.prepare(&mut doc, &mut entity);
                    set_part(&mut entity, part, below);
                    let what = format!("{way:?} of {kind:?} with {name} {part}");
                    if !own {
                        entity.common_mut().handle = Handle::NULL;
                        let given = way.put(&mut doc, &drawing.layout, entity).unwrap();
                        hold(format!("{what} and no handle of its own, itself"), given);
                        continue;
                    }
                    way.put(&mut doc, &drawing.layout, entity).unwrap();
                    hold(what, doc.add_entity(line(900.0)).unwrap());
                }
            }
        }
    }
    report(cases, &found);
}

/// The last handle before that value may be given out, and the count is then not left on the value: neither
/// of the document's two, after the entity that brings a handle and after the one that is given one.
#[test]
fn the_count_does_not_stop_on_the_value_that_is_no_handle() {
    let drawing = built();
    let (mut cases, mut found) = (0, Vec::new());
    let mut hold = |what: String, doc: &CadDocument, given: Option<Handle>| {
        cases += 1;
        let counts = [doc.next_handle(), doc.header.handle_seed];
        if counts.contains(&NO_HANDLE) || given.is_some_and(|given| given.is_null()) {
            found.push(format!("{what}: given {given:X?}, the counts are {counts:X?}"));
        }
    };
    for brought in [NO_HANDLE - 2, NO_HANDLE - 1] {
        for way in WAYS {
            for kind in KINDS {
                let count = kind.parts().len();
                // The last of the places is the owner itself.
                for part in 0..=count {
                    for own in [true, false] {
                        if !own && (part == count || PUTS.contains(&way)) {
                            continue;
                        }
                        let mut doc = drawing.doc.clone();
                        let mut entity = fresh(kind, &mut doc, &drawing.block, 500.0);
                        if part == count {
                            entity.common_mut().handle = Handle::new(brought);
                        }
                        way.prepare(&mut doc, &mut entity);
                        if part < count {
                            set_part(&mut entity, part, Handle::new(brought));
                        }
                        if !own {
                            entity.common_mut().handle = Handle::NULL;
                        }
                        let what = format!("{way:?} of {kind:?} with part {part} at {brought:X}, {own}");
                        let given = way.put(&mut doc, &drawing.layout, entity).unwrap();
                        hold(what.clone(), &doc, (!own).then_some(given));
                        let given = doc.add_entity(line(900.0)).unwrap();
                        hold(format!("{what}, and a line"), &doc, Some(given));
                    }
                }
            }
        }
    }
    report(cases, &found);
}

// ── The sweep ───────────────────────────────────────────────────────────────

/// What the handle an entity brings meets.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Meets {
    Held(By),
    NothingBelowTheCount,
    NothingAboveTheCount,
}

#[derive(Debug, Default, PartialEq)]
struct Sweep {
    cases: usize,
    /// Cases by kind, by handle, by what it meets and by function: made, and lost something.
    by: BTreeMap<String, (usize, usize)>,
    found: Vec<String>,
}

/// Over the kinds of entity, the handle brought, what holds it and the functions: after the add, taken
/// or refused, and a write, the file holds every record the drawing held; and what was taken as well. An
/// entity's own handle that is held, or that of a part which keeps its handle, is refused; and an entity
/// that is taken has the handle it brought, in the answer and in the file.
fn sweep(drawing: &Drawing, before: &File) -> Sweep {
    let mut sweep = Sweep::default();
    let free = next(&drawing.doc);
    let mut met: Vec<Meets> = [
        By::Line,
        By::LaterLine,
        By::Dictionary,
        By::Layer,
        By::BlockRecord,
        By::BlockBegin,
        By::BlockEnd,
        By::Table(1),
    ]
    .map(Meets::Held)
    .to_vec();
    met.extend([Meets::NothingBelowTheCount, Meets::NothingAboveTheCount]);
    let mut subjects = vec![(None, None)];
    for kind in KINDS {
        subjects.push((Some(kind), None));
        subjects.extend((0..kind.parts().len()).map(|part| (Some(kind), Some(part))));
    }
    for (kind, part) in subjects {
        for meets in &met {
            let handle = match meets {
                Meets::Held(by) => drawing.holder(*by).handle,
                Meets::NothingBelowTheCount => drawing.unused,
                Meets::NothingAboveTheCount => Handle::new(free + 0x40),
            };
            for way in ADDS {
                let mut doc = drawing.doc.clone();
                let mut entity = match kind {
                    Some(kind) => fresh(kind, &mut doc, &drawing.block, 500.0),
                    None => line(500.0),
                };
                match part {
                    Some(part) => set_part(&mut entity, part, handle),
                    None => entity.common_mut().handle = handle,
                }
                let left = doc.clone();
                let answer = way.put(&mut doc, &drawing.layout, entity.clone());
                let file = write(&doc, before.version);
                let mut lost = losses(before, &file, free);
                let refused = kind.is_none_or(|kind| part.is_none_or(|part| kind.refused(part)));
                match answer {
                    Ok(own) => {
                        let end = match meets {
                            Meets::Held(_) if !refused => End::Somewhere,
                            Meets::Held(_) => {
                                lost.push(format!("a refusal was expected, and the add gave {own:X}"));
                                End::Kept
                            }
                            _ => End::Kept,
                        };
                        let brought = entity.common().handle;
                        if own != brought {
                            lost.push(format!("the entity brought {brought:X} and is given {own:X}"));
                        }
                        lost.extend(missing(&file, &doc, &entity, brought, way.space(drawing), end));
                    }
                    Err(_) if matches!(meets, Meets::Held(_)) && refused => {
                        if doc != left {
                            lost.push("a refused add changed the document".to_string());
                        }
                    }
                    Err(error) => lost.push(format!("the add was refused: {error:?}")),
                }
                let name = kind.map_or("Line".to_string(), |kind| format!("{kind:?}"));
                let which = match (kind, part) {
                    (Some(kind), Some(part)) => format!("{} {part}", kind.parts()[part]),
                    _ => "own handle".to_string(),
                };
                sweep.cases += 1;
                let which_name = which.trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ');
                for key in [
                    format!("kind {name}"),
                    format!("handle, {which_name}"),
                    format!("meets {meets:?}"),
                    format!("function {way:?}"),
                ] {
                    let count = sweep.by.entry(key).or_default();
                    count.0 += 1;
                    count.1 += usize::from(!lost.is_empty());
                }
                if !lost.is_empty() {
                    sweep.found.push(format!(
                        "{way:?} of {name}, its {which} at {handle:X}, which meets {meets:?}: {}",
                        lost.join("; ")
                    ));
                }
            }
        }
    }
    sweep
}

#[test]
fn no_record_of_the_drawing_goes_missing_by_an_add() {
    let drawing = built();
    let before = write(&drawing.doc, MODERN);
    let first = sweep(&drawing, &before);
    println!("{} cases, {} of them lost something", first.cases, first.found.len());
    for (key, (made, lost)) in &first.by {
        println!("  {key}: {made} cases, {lost} lost something");
    }
    // Six own handles and nineteen parts, ten things met, three functions.
    assert_eq!(first.cases, (6 + 19) * 10 * 3);
    assert_eq!(first, sweep(&drawing, &before), "the sweep made again");
    report(first.cases, &first.found);
}

// ── Controls: the ordinary ways ─────────────────────────────────────────────

/// The entities of a drawing the ordinary ways are tried with: its line, and in the new document one of
/// each kind that owns records.
fn subjects(drawing: &Drawing) -> Vec<Handle> {
    let model = drawing.doc.header.model_space_block_handle;
    let owners = drawing.doc.entities().filter(|entity| {
        entity.common().owner_handle == model
            && !parts(entity).is_empty()
            && drawing.name == "a new document"
    });
    let mut found = vec![drawing.line];
    found.extend(owners.map(|entity| entity.common().handle));
    found
}

#[test]
fn control_an_entity_with_no_handle_is_added_under_the_next_one() {
    for mut drawing in [built(), read()] {
        let free = next(&drawing.doc);
        let entities: Vec<EntityType> = [line(500.0)]
            .into_iter()
            .chain(KINDS.map(|kind| fresh(kind, &mut drawing.doc, &drawing.block, 500.0)))
            .map(|entity| with_handle(entity, Handle::NULL))
            .collect();
        let before = write(&drawing.doc, MODERN);
        for entity in entities {
            for way in ADDS {
                let mut doc = drawing.doc.clone();
                let given = next(&doc);
                let own = way.put(&mut doc, &drawing.layout, entity.clone()).unwrap();
                assert_eq!(own.value(), given);
                assert_eq!(next(&doc), given + 1);
                let file = write(&doc, MODERN);
                let mut found = losses(&before, &file, free);
                found.extend(missing(&file, &doc, &entity, own, way.space(&drawing), End::Kept));
                report(1, &found);
            }
        }
    }
}

#[test]
fn control_an_entity_taken_out_and_added_again_is_saved_once() {
    for drawing in [built(), read()] {
        let before = write(&drawing.doc, MODERN);
        let free = next(&drawing.doc);
        for handle in subjects(&drawing) {
            for way in ADDS {
                let mut doc = drawing.doc.clone();
                let mut entity = doc.remove_entity(handle).unwrap();
                if way != Way::AddEntity {
                    entity.common_mut().owner_handle = Handle::NULL;
                }
                assert_eq!(way.put(&mut doc, &drawing.layout, entity.clone()).unwrap(), handle);
                assert_eq!(next(&doc), free);
                assert_eq!(doc.entity_count(), drawing.doc.entity_count());
                let file = write(&doc, MODERN);
                let mut found = missing(&file, &doc, &entity, handle, way.space(&drawing), End::Kept);
                // The one block no longer lists it and the entity has another owner.
                let mut rest = before.clone();
                rest.records.retain(|at, _| *at != handle.value());
                if way != Way::AddEntity {
                    for record in rest.records.values_mut() {
                        if let Content::Block(.., listed) = &mut record.content {
                            listed.retain(|listed| *listed != handle.value());
                        }
                    }
                }
                found.extend(losses(&rest, &file, free));
                report(1, &found);
            }
        }
    }
}

#[test]
fn control_an_erase_is_undone() {
    for drawing in [built(), read()] {
        let before = write(&drawing.doc, MODERN);
        for handle in subjects(&drawing) {
            let mut doc = drawing.doc.clone();
            let entity = doc.remove_entity_arc(handle).unwrap();
            assert!(doc.get_entity(handle).is_none());
            assert_eq!(doc.restore_entity_arc(Arc::clone(&entity)), Some(handle));
            assert_eq!(doc.get_entity(handle), Some(entity.as_ref()));
            assert_eq!(next(&doc), next(&drawing.doc));
            let file = write(&doc, MODERN);
            assert_eq!(file.records.len(), before.records.len());
            report(1, &losses(&before, &file, next(&drawing.doc)));
        }
    }
}

/// The block's list still has an entity that `remove_entity_arc` took out: a listing holds no handle.
#[test]
fn control_an_erased_entity_is_added_under_the_handle_its_block_still_lists() {
    for drawing in [built(), read()] {
        let before = write(&drawing.doc, MODERN);
        for handle in subjects(&drawing) {
            let mut doc = drawing.doc.clone();
            let entity = Arc::unwrap_or_clone(doc.remove_entity_arc(handle).unwrap());
            assert_eq!(doc.add_entity(entity).unwrap(), handle);
            let file = write(&doc, MODERN);
            let held = |r: &Record| (r.kind, r.owner, r.content.clone(), r.times);
            for (at, record) in &before.records {
                if !matches!(record.content, Content::Block(..)) {
                    assert_eq!(held(&file.records[at]), held(record), "{at:X}");
                }
            }
        }
    }
}

#[test]
fn control_an_entity_is_put_in_the_place_of_another() {
    for drawing in [built(), read()] {
        let before = write(&drawing.doc, MODERN);
        for handle in subjects(&drawing) {
            let mut doc = drawing.doc.clone();
            let old = doc.get_entity(handle).unwrap().clone();
            let mut new = old.clone();
            new.as_entity_mut().translate(Vector3::new(1000.0, 0.0, 0.0));
            assert_ne!(new, old);
            let given = doc.replace_entity_arc(handle, Arc::new(new.clone())).unwrap();
            assert_eq!(*given, old);
            assert_eq!(next(&doc), next(&drawing.doc));
            let file = write(&doc, MODERN);
            let space = Way::ReplaceEntityArc.space(&drawing);
            let mut found = missing(&file, &doc, &new, handle, space, End::Kept);
            let mut rest = before.clone();
            rest.records.retain(|at, record| *at != handle.value() && record.owner != handle.value());
            found.extend(losses(&rest, &file, next(&drawing.doc)));
            assert_eq!(file.records.len(), before.records.len());
            report(1, &found);
        }
    }
}

#[test]
fn control_a_restore_under_a_handle_an_entity_holds_gives_nothing() {
    for mut drawing in [built(), read()] {
        let handle = drawing.line;
        let clone = moved_clone(&mut drawing, handle);
        let mut doc = drawing.doc.clone();
        let recorder = doc.begin_entity_change_recording();
        assert_eq!(doc.restore_entity_arc(Arc::new(clone)), None);
        let recorded = recorder.take_before_images().len();
        doc.end_entity_change_recording();
        report(1, &changes(&drawing.doc, &doc, recorded, handle));
    }
}

/// To restore and to replace give no reason, and decline nothing for a handle that is held but the one of
/// the entity itself by another entity: an erase is undone and an edit is kept. The audit reports the
/// handle that stands twice where an entity, an object or a table's record holds it; a table itself and
/// the two records that begin and end a block it does not look at.
#[test]
fn control_a_restore_and_a_replacing_are_done_where_a_parts_handle_is_held() {
    let held = [
        By::Line,
        By::LaterLine,
        By::Dictionary,
        By::Layer,
        By::BlockRecord,
        By::BlockBegin,
        By::BlockEnd,
        By::Table(1),
    ];
    for drawing in [built(), read(), reread()] {
        for (kind, by) in KINDS.into_iter().flat_map(|kind| held.map(|by| (kind, by))) {
            for part in 0..kind.parts().len() {
                for (way, link) in PUTS.into_iter().flat_map(|way| [(way, None), (way, Some(Link::Reactor))]) {
                    let mut doc = drawing.doc.clone();
                    let mut entity = fresh(kind, &mut doc, &drawing.block, 500.0);
                    way.prepare(&mut doc, &mut entity);
                    set_part(&mut entity, part, drawing.holder(by).handle);
                    carry(&mut entity, &mut doc, part, Load { data: false, link });
                    let (own, count) = (entity.common().handle, next(&doc));
                    let what = format!("{}: {way:?} of {kind:?}, part {part} at {by:?}", drawing.name);
                    let given = way.put(&mut doc, &drawing.layout, entity.clone());
                    assert_eq!(given.ok(), Some(own), "{what}");
                    assert_eq!(doc.get_entity(own), Some(&entity), "{what}");
                    assert_eq!(next(&doc), count, "{what}");
                }
            }
        }
    }
}

#[test]
fn control_a_restore_is_done_under_a_handle_that_an_object_or_a_table_holds() {
    let held = [By::Dictionary, By::Root, By::Layer, By::BlockRecord, By::BlockBegin, By::Table(1)];
    for drawing in [built(), read(), reread()] {
        for by in held {
            let handle = drawing.holder(by).handle;
            let mut doc = drawing.doc.clone();
            // A drawing as read has a block's beginning as an entity, which holds the handle.
            doc.remove_entity_arc(handle);
            let mut entity = with_handle(line(500.0), handle);
            entity.common_mut().owner_handle = doc.header.model_space_block_handle;
            let count = next(&doc);
            let given = doc.restore_entity_arc(Arc::new(entity.clone()));
            assert_eq!(given, Some(handle), "{}: {by:?}", drawing.name);
            assert_eq!(doc.get_entity(handle), Some(&entity));
            assert_eq!(next(&doc), count);
        }
    }
}

// ── Controls: what is counted and not refused ───────────────────────────────

/// What a part brings beside its handle: extended data, and a reference.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Load {
    data: bool,
    link: Option<Link>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Link {
    Reactor,
    Dictionary,
}

const LINKS: [Link; 2] = [Link::Reactor, Link::Dictionary];

/// A reactor, an entity of the document's, or an extension dictionary, entered in the document with
/// `owner` as its owner.
fn links(doc: &mut CadDocument, link: Link, owner: Handle) -> (Vec<Handle>, Option<Handle>) {
    match link {
        Link::Reactor => (vec![doc.entities().next().unwrap().common().handle], None),
        Link::Dictionary => {
            let mut new = Dictionary::new();
            new.handle = doc.allocate_handle();
            new.owner = owner;
            let handle = new.handle;
            doc.objects.insert(handle, ObjectType::Dictionary(new));
            (Vec::new(), Some(handle))
        }
    }
}

/// Has the part carry `load`.
fn carry(entity: &mut EntityType, doc: &mut CadDocument, part: usize, load: Load) {
    let owner = parts(entity)[part];
    let (reactors, dictionary) = load.link.map_or_else(Default::default, |link| links(doc, link, owner));
    let extended_data = if load.data { mark() } else { ExtendedData::new() };
    match place(entity, part) {
        Place::Own(own) => {
            let data = SubentityData { extended_data, reactors, xdictionary_handle: dictionary };
            *own = Some(Box::new(data));
        }
        Place::Common(common) => {
            common.extended_data = extended_data;
            common.reactors = reactors;
            common.xdictionary_handle = dictionary;
        }
    }
}

/// An owner of `kind` whose part has the handle that is held, and of which one part carries something, is
/// taken, and the file holds both records with what each carried. `end` is how it holds the end marker.
struct Taken {
    kind: Kind,
    attributes: bool,
    part: usize,
    carrier: usize,
    load: Load,
    /// What the owner itself refers to.
    own: Option<Link>,
    end: End,
}

impl Taken {
    fn entity(&self, doc: &mut CadDocument, block: &str, handle: Option<Handle>) -> EntityType {
        let mut entity = fresh(self.kind, doc, block, 500.0);
        if let (EntityType::Insert(insert), false) = (&mut entity, self.attributes) {
            insert.attributes.clear();
        }
        let last = parts(&entity).len() - 1;
        if let Some(handle) = handle {
            set_part(&mut entity, self.part.min(last), handle);
        }
        carry(&mut entity, doc, self.carrier.min(last), self.load);
        if let Some(link) = self.own {
            let (reactors, dictionary) = links(doc, link, entity.common().handle);
            entity.common_mut().reactors = reactors;
            entity.common_mut().xdictionary_handle = dictionary;
        }
        entity
    }

    /// The cases made and what each lost, over the drawings, what holds the handle and the functions.
    fn look(&self, drawings: &[(Drawing, Vec<File>)]) -> (usize, Vec<String>) {
        let (mut cases, mut found) = (0, Vec::new());
        for ((drawing, before), by) in
            drawings.iter().flat_map(|drawing| RENEWED_AT.iter().map(move |by| (drawing, by)))
        {
            let (made, lost) = self.look_at(drawing, before, &drawing.holder(*by));
            cases += made;
            found.extend(lost);
        }
        (cases, found)
    }

    fn look_at(&self, drawing: &Drawing, before: &[File], holder: &Holder) -> (usize, Vec<String>) {
        let (mut cases, mut found) = (0, Vec::new());
        for way in ADDS {
            let mut doc = drawing.doc.clone();
            let entity = self.entity(&mut doc, &drawing.block, Some(holder.handle));
            let what = format!(
                "{}: {way:?} of {:?}, part {} at {:X}, held by {}, part {} with {:?}, itself with {:?}",
                drawing.name,
                self.kind,
                self.part,
                holder.handle,
                holder.what,
                self.carrier,
                self.load,
                self.own
            );
            let own = match way.put(&mut doc, &drawing.layout, entity.clone()) {
                Ok(own) => own,
                Err(error) => {
                    cases += before.len();
                    found.push(format!("{what}: {error:?}"));
                    continue;
                }
            };
            assert_eq!(own, entity.common().handle, "{what}: the handle given is not the one brought");
            assert_eq!(parts(doc.get_entity(own).unwrap()), parts(&entity));
            for file in before {
                cases += 1;
                let after = write(&doc, file.version);
                let mut lost = losses(file, &after, next(&drawing.doc));
                lost.extend(missing(&after, &doc, &entity, own, way.space(drawing), self.end));
                if !lost.is_empty() {
                    found.push(format!("{what}: in the {:?} file {}", file.version, lost.join("; ")));
                }
            }
        }
        (cases, found)
    }
}

/// What holds the handle of an end marker or a 2D polyline's corner: an entity, an object, a table's
/// record, a table itself, the record that begins a block and the one that ends it.
const RENEWED_AT: &[By] = &[
    By::Line,
    By::LaterLine,
    By::Dictionary,
    By::Layer,
    By::Table(1),
    By::BlockBegin,
    By::BlockEnd,
];

fn check_taken(all: &[Taken]) {
    let drawings: Vec<(Drawing, Vec<File>)> = drawings()
        .into_iter()
        .map(|(mut drawing, versions)| {
            // What the extended data is written under has to be in the drawing.
            if drawing.doc.app_ids.get(MARK_APP).is_none() {
                let mut app = AppId::new(MARK_APP);
                app.handle = drawing.doc.allocate_handle();
                drawing.doc.app_ids.add(app).unwrap();
            }
            let files = files(&drawing, versions);
            (drawing, files)
        })
        .collect();
    let (mut cases, mut found) = (0, Vec::new());
    for taken in all {
        let (made, lost) = taken.look(&drawings);
        cases += made;
        found.extend(lost);
    }
    report(cases, &found);
}

fn mark() -> ExtendedData {
    let mut record = ExtendedDataRecord::new(MARK_APP);
    record.add_value(XDataValue::Integer16(MARK));
    let mut data = ExtendedData::new();
    data.add_record(record);
    data
}

/// A kind's end marker, and for a 2D polyline each corner, with nothing but its handle, and with extended
/// data on each record the writer would give another handle.
fn check_let_through(kind: Kind, attributes: bool) {
    let last = kind.parts().len() - 1;
    let renewed = if kind == Flat { 0..=last } else { last..=last };
    let mut all = Vec::new();
    for part in renewed.clone() {
        for carrier in renewed.clone() {
            for data in [false, true] {
                let end = if attributes || data { End::Somewhere } else { End::None };
                let load = Load { data, link: None };
                all.push(Taken { kind, attributes, part, carrier, load, own: None, end });
            }
        }
    }
    check_taken(&all);
}

#[test]
fn control_a_2d_polyline_is_added_where_a_corners_or_end_markers_handle_is_held() {
    check_let_through(Flat, true);
}

#[test]
fn control_a_3d_polyline_is_added_where_its_end_markers_handle_is_held() {
    check_let_through(Spatial, true);
}

#[test]
fn control_a_polygon_mesh_is_added_where_its_end_markers_handle_is_held() {
    check_let_through(PolygonMesh, true);
}

#[test]
fn control_a_polyface_mesh_is_added_where_its_end_markers_handle_is_held() {
    check_let_through(Polyface, true);
}

#[test]
fn control_a_block_reference_with_attributes_is_added_where_its_end_markers_handle_is_held() {
    check_let_through(Reference, true);
}

/// With no attributes, an end marker that carries extended data is written under another handle. One that
/// carries nothing is not written, and nothing is lost.
#[test]
fn control_a_block_reference_without_attributes_is_added_where_its_end_markers_handle_is_held() {
    check_let_through(Reference, false);
}

// ── What is refused for what a record carries ───────────────────────────────

/// The owners of `kind` of which `part` brings the held handle and `carrier` a reference.
fn with_references(kind: Kind, attributes: bool, pairs: &[(usize, usize)]) -> Vec<Variant<'static>> {
    let mut variants = Vec::new();
    for &(part, carrier) in pairs {
        for link in LINKS {
            // Extended data beside it makes no difference; it is tried where the two are one record.
            for data in if part == carrier { vec![false, true] } else { vec![false] } {
                let load = Load { data, link: Some(link) };
                let taken = Taken { kind, attributes, part, carrier, load, own: None, end: End::Kept };
                let name = kind.parts()[part];
                let among = if attributes { "" } else { " without attributes" };
                variants.push(Variant {
                    what: format!("{kind:?}{among} with {name} {part}, whose part {carrier} has {load:?}"),
                    held: RENEWED_AT,
                    words: part_words(name),
                    entity: Box::new(move |drawing, handle| {
                        taken.entity(&mut drawing.doc, &drawing.block, Some(handle))
                    }),
                });
            }
        }
    }
    variants
}

#[test]
fn an_owner_is_not_added_where_the_handle_of_an_end_marker_with_references_is_held() {
    let mut variants = Vec::new();
    for kind in KINDS {
        let last = kind.parts().len() - 1;
        variants.extend(with_references(kind, true, &[(last, last)]));
    }
    check_variants(&variants);
}

/// Such a marker would not be written at all.
#[test]
fn a_block_reference_without_attributes_is_not_added_where_its_end_marker_has_references() {
    check_variants(&with_references(Reference, false, &[(2, 2)]));
}

/// Whichever of its records brings the held handle, all of them would get another.
#[test]
fn a_2d_polyline_is_not_added_where_a_handle_is_held_and_any_of_its_records_has_references() {
    let pairs = [(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2), (2, 0), (2, 1)];
    check_variants(&with_references(Flat, true, &pairs));
}

/// References are no reason to refuse where nothing holds a handle.
#[test]
fn control_an_owner_whose_records_have_references_is_added_and_saved_with_them() {
    let drawing = built();
    let before = files(&drawing, &VERSIONS);
    let (mut cases, mut found) = (0, Vec::new());
    for (kind, attributes) in KINDS.map(|kind| (kind, true)).into_iter().chain([(Reference, false)]) {
        let last = kind.parts().len() - 1;
        for carrier in if attributes { 0..=last } else { last..=last } {
            for link in LINKS {
                let load = Load { data: true, link: Some(link) };
                let taken =
                    Taken { kind, attributes, part: carrier, carrier, load, own: None, end: End::Kept };
                for way in ADDS {
                    let mut doc = drawing.doc.clone();
                    let entity = taken.entity(&mut doc, &drawing.block, None);
                    let own = way.put(&mut doc, &drawing.layout, entity.clone()).unwrap();
                    assert_eq!(
                        own,
                        entity.common().handle,
                        "{way:?} of {kind:?}, part {carrier} with {load:?}: the handle given is not the one brought"
                    );
                    for file in &before {
                        cases += 1;
                        let after = write(&doc, file.version);
                        let mut lost = losses(file, &after, next(&drawing.doc));
                        lost.extend(missing(&after, &doc, &entity, own, way.space(&drawing), End::Kept));
                        found.extend(lost.iter().map(|lost| format!("{way:?} of {kind:?}: {lost}")));
                    }
                }
            }
        }
    }
    report(cases, &found);
}

/// The writer gives the end marker alone another handle, so what another part refers to is no reason to
/// refuse: an attribute, a 3D polyline's or a mesh's corner and a face stay where they are, with it.
#[test]
fn control_an_owner_is_added_where_a_part_that_keeps_its_handle_has_references() {
    let mut all = Vec::new();
    for kind in [Reference, Spatial, PolygonMesh, Polyface] {
        let part = kind.parts().len() - 1;
        for carrier in 0..part {
            for link in LINKS {
                let load = Load { data: false, link: Some(link) };
                let (own, end) = (None, End::Somewhere);
                all.push(Taken { kind, attributes: true, part, carrier, load, own, end });
            }
        }
    }
    check_taken(&all);
}

/// The owner keeps its own handle too, so what it refers to is no reason either.
#[test]
fn control_an_owner_that_has_references_itself_is_added_where_a_plain_parts_handle_is_held() {
    let mut all = Vec::new();
    for kind in KINDS {
        for part in (0..kind.parts().len()).filter(|part| !kind.refused(*part)) {
            for own in LINKS.map(Some) {
                let load = Load { data: false, link: None };
                let end = End::Somewhere;
                all.push(Taken { kind, attributes: true, part, carrier: part, load, own, end });
            }
        }
    }
    check_taken(&all);
}

/// A limit: the rule looks at what a record carries that gets another handle, and not at what names it.
/// A 2D polyline's own reactor that names its corner is written where the end marker's handle is free, and
/// is not where it is held, since the corner then gets another handle too.
#[test]
fn limit_a_2d_polylines_reactor_that_names_its_corner_is_not_written_where_its_markers_handle_is_held() {
    let drawing = built();
    let before = files(&drawing, &VERSIONS);
    for (held, corner, way) in [false, true]
        .into_iter()
        .flat_map(|held| [0, 1].map(|corner| (held, corner)))
        .flat_map(|(held, corner)| ADDS.map(|way| (held, corner, way)))
    {
        let mut doc = drawing.doc.clone();
        let mut entity = fresh(Flat, &mut doc, "", 500.0);
        if held {
            set_part(&mut entity, 2, drawing.line);
        }
        let plain = entity.clone();
        let named = parts(&entity)[corner];
        entity.common_mut().reactors = vec![named];
        let own = way.put(&mut doc, &drawing.layout, entity.clone()).unwrap();
        assert_eq!(
            own,
            entity.common().handle,
            "{way:?}, held: {held}, corner {corner}: the handle given is not the one brought"
        );
        for file in &before {
            let after = write(&doc, file.version);
            let (end, expected) =
                if held { (End::Somewhere, &plain) } else { (End::Kept, &entity) };
            let mut found = losses(file, &after, next(&drawing.doc));
            found.extend(missing(&after, &doc, expected, own, way.space(&drawing), end));
            report(1, &found);
            let links: &[u64] = if held { &[] } else { &[named.value()] };
            assert_eq!(after.records[&own.value()].links, links, "{way:?}, held: {held}");
        }
    }
}

// ── What the refusal does not see ───────────────────────────────────────────

/// A limit: a handle that only a part of another entity holds is not looked for.
#[test]
fn limit_a_copy_of_a_block_reference_that_keeps_its_attributes_handles_is_added() {
    let drawing = built();
    let original = drawing
        .doc
        .entities()
        .find(|entity| matches!(entity, EntityType::Insert(_)))
        .unwrap()
        .clone();
    for way in ADDS {
        let mut doc = drawing.doc.clone();
        let copy = with_handle(original.clone(), Handle::NULL);
        let own = way.put(&mut doc, &drawing.layout, copy).unwrap();
        assert_eq!(parts(doc.get_entity(own).unwrap()), parts(&original));
        assert_eq!(doc.entity_count(), drawing.doc.entity_count() + 1);
    }
}

/// A limit: a table's own add looks at names alone.
#[test]
fn limit_a_layer_is_added_under_the_handle_of_an_entity() {
    let drawing = built();
    let mut doc = drawing.doc.clone();
    let mut layer = Layer::new("Another");
    layer.handle = drawing.line;
    doc.layers.add(layer).unwrap();
    assert_eq!(doc.layers.get("Another").unwrap().handle, drawing.line);
    assert_eq!(doc.get_entity(drawing.line), drawing.doc.get_entity(drawing.line));
}

fn dxf(doc: &CadDocument) -> String {
    String::from_utf8(DxfWriter::new(doc).write_to_vec().unwrap()).unwrap()
}

/// The text of a DXF with the handle `old` of a record, group 5, made `new`, which has to occur once.
fn renamed(text: &str, old: Handle, new: Handle) -> Vec<u8> {
    let old = format!("{old:X}");
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let mut times = 0;
    for at in (0..lines.len() - 1).step_by(2) {
        if lines[at].trim() == "5" && lines[at + 1].trim() == old {
            lines[at + 1] = format!("{new:X}");
            times += 1;
        }
    }
    assert_eq!(times, 1, "the records at {old}");
    let mut text = lines.join("\r\n");
    text.push_str("\r\n");
    text.into_bytes()
}

fn read_dxf(bytes: Vec<u8>) -> CadDocument {
    DxfReader::from_reader(Cursor::new(bytes)).unwrap().read().unwrap()
}

/// A limit: a DXF that holds one handle twice reads without a word, as a document with both.
#[test]
fn limit_a_dxf_with_two_lines_at_one_handle_reads() {
    let mut doc = CadDocument::new();
    let first = doc.add_entity(line(1.0)).unwrap();
    let second = doc.add_entity(line(20.0)).unwrap();
    let doc = read_dxf(renamed(&dxf(&doc), second, first));
    let lines: Vec<_> =
        doc.entities().map(|entity| (entity.common().handle, line_ends(entity))).collect();
    assert_eq!(lines, [(first, line_ends(&line(1.0))), (first, line_ends(&line(20.0)))]);
    assert_eq!(line_ends(doc.get_entity(first).unwrap()), line_ends(&line(20.0)));
}

fn line_ends(entity: &EntityType) -> Option<([f64; 3], [f64; 3])> {
    match entity {
        EntityType::Line(line) => Some((xyz(line.start), xyz(line.end))),
        _ => None,
    }
}

// ── Reading ─────────────────────────────────────────────────────────────────

/// Handle, kind and owner of an entity.
type Entry = (u64, &'static str, u64);

/// Every entity of a document, by handle.
fn listing(doc: &CadDocument) -> Vec<Entry> {
    let mut found: Vec<_> = doc
        .entities()
        .map(|entity| {
            let common = entity.common();
            (common.handle.value(), entity.as_entity().entity_type(), common.owner_handle.value())
        })
        .collect();
    found.sort_unstable();
    found
}

/// A document of the oldest format that is written: two lines, a 3D polyline and a block.
fn oldest() -> Vec<u8> {
    let mut doc = CadDocument::with_version(DxfVersion::AC1009);
    let block = add_block(&mut doc, "PART");
    let mut inside = line(30.0);
    inside.common_mut().owner_handle = block;
    doc.add_entity(inside).unwrap();
    doc.add_entity(line(1.0)).unwrap();
    doc.add_entity(line(20.0)).unwrap();
    doc.add_entity(Spatial.entity("PART", 40.0)).unwrap();
    let bytes = DwgWriter::write_to_vec(&doc).unwrap();
    assert!(bytes.starts_with(b"AC1009"));
    bytes
}

/// Reads [`oldest`] and has `change` alter one entity, the first that has the handle `of`.
fn visited(of: Handle, change: impl Fn(&CadDocument, &mut EntityType)) -> CadDocument {
    let mut changed = 0;
    let doc = DwgReader::from_stream(Cursor::new(oldest()))
        .read_visiting(|doc, mut entity| {
            if changed == 0 && entity.common().handle == of {
                change(doc, &mut entity);
                changed += 1;
            }
            Some(entity)
        })
        .unwrap_or_else(|error| panic!("the drawing did not read: {error}"));
    assert_eq!(changed, 1);
    doc
}

/// A document read from the oldest format, its two lines in the model space and its 3D polyline.
fn plain_oldest() -> (CadDocument, Handle, Handle, Handle) {
    let doc = DwgReader::from_stream(Cursor::new(oldest())).read().unwrap();
    let find = |wanted: &dyn Fn(&EntityType) -> bool| {
        doc.entities().find(|entity| wanted(entity)).unwrap().common().handle
    };
    let first = find(&|entity| line_ends(entity) == line_ends(&line(1.0)));
    let second = find(&|entity| line_ends(entity) == line_ends(&line(20.0)));
    let polyline = find(&|entity| matches!(entity, EntityType::Polyline3D(_)));
    (doc, first, second, polyline)
}

/// The listing of `doc` with the entry of `handle` made another.
fn with_entry(doc: &CadDocument, handle: Handle, change: impl Fn(&mut Entry)) -> Vec<Entry> {
    let mut listing = listing(doc);
    change(listing.iter_mut().find(|entry| entry.0 == handle.value()).unwrap());
    listing.sort_unstable();
    listing
}

#[test]
fn control_a_visitor_that_changes_an_owner_reads() {
    let (plain, first, _, polyline) = plain_oldest();
    let block = plain.block_records.get("PART").unwrap().handle;
    for of in [first, polyline] {
        let doc = visited(of, |doc, entity| {
            entity.common_mut().owner_handle = doc.block_records.get("PART").unwrap().handle;
        });
        assert_eq!(listing(&doc), with_entry(&plain, of, |entry| entry.2 = block.value()));
        assert!(doc.block_records.get("PART").unwrap().entity_handles.contains(&of));
        assert_eq!(next(&doc), next(&plain));
    }
}

/// Also to a handle the drawing holds: what a visitor gives is read, and nothing of it refused.
#[test]
fn control_a_visitor_that_changes_a_handle_reads() {
    let (plain, first, second, polyline) = plain_oldest();
    let free = Handle::new(next(&plain) + 0x40);
    let layer = plain.layers.get("0").unwrap().handle;
    let root = plain.header.named_objects_dict_handle;
    let block = plain.block_records.get("PART").unwrap().handle;
    for of in [first, polyline] {
        for new in [free, second, layer, root, block, plain.layers.handle()] {
            let doc = visited(of, |_, entity| entity.common_mut().handle = new);
            assert_eq!(listing(&doc), with_entry(&plain, of, |entry| entry.0 = new.value()), "{new:X}");
            let given = if new == free { free.value() + 1 } else { next(&plain) };
            assert_eq!(next(&doc), given, "{new:X}");
        }
    }
}

/// The part's handle is not counted by a reading, whether or not the owner's record changes as well.
#[test]
fn control_a_visitor_that_changes_a_parts_handle_reads() {
    let (plain, first, _, polyline) = plain_oldest();
    let free = Handle::new(next(&plain) + 0x40);
    let block = plain.block_records.get("PART").unwrap().handle;
    for part in 0..Spatial.parts().len() {
        for (new, moved) in [(free, false), (free, true), (first, false), (first, true)] {
            let doc = visited(polyline, |_, entity| {
                set_part(entity, part, new);
                if moved {
                    entity.common_mut().owner_handle = block;
                }
            });
            let owner = if moved { block } else { plain.header.model_space_block_handle };
            let expected = with_entry(&plain, polyline, |entry| entry.2 = owner.value());
            assert_eq!(listing(&doc), expected);
            assert_eq!(parts(doc.get_entity(polyline).unwrap())[part], new);
            assert_eq!(next(&doc), next(&plain), "part {part} at {new:X}, moved: {moved}");
        }
    }
}

/// A number for a listing, by which one that differs is told.
fn digest(text: &str) -> u64 {
    text.bytes().fold(0xCBF2_9CE4_8422_2325, |sum, byte| {
        (sum ^ u64::from(byte)).wrapping_mul(0x0100_0000_01B3)
    })
}

fn read_drawing(path: &str) -> acadrust::Result<CadDocument> {
    let path = root().join("tests").join(path);
    let extension = path.extension().unwrap().to_string_lossy().to_lowercase();
    if extension == "dwg" {
        DwgReader::from_file(path)?.read()
    } else {
        DxfReader::from_file(path)?.read()
    }
}

/// The drawings of the repository, under `tests/`, as they read: how many entities, the handle the
/// document gives next, the digest of its [`listing`], how many issues its audit reports, and the digest
/// of those in order, each as [`told`].
type Read = (&'static str, usize, u64, u64, usize, u64);
#[rustfmt::skip]
const DRAWINGS: &[Read] = &[
    ("anonymous-names.dwg", 10, 0xA1, 0xE88134C372FB8EDC, 0, 0xCBF29CE484222325),
    ("datatable/point_object_id.dwg", 0, 0x82, 0x09612B07B5ECB5A5, 0, 0xCBF29CE484222325),
    ("datatable/point_object_id.dxf", 0, 0x84, 0x09612B07B5ECB5A5, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/blank/BLANK.DWG", 0, 0x79, 0x09612B07B5ECB5A5, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/entity/3dface/3DFACE1.DWG", 1, 0x7A, 0x6578269C717351CE, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/entity/3dface/3DFACE2.DWG", 1, 0x7A, 0x6578269C717351CE, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/entity/3dline/3DLINE1.DWG", 1, 0x7A, 0xAEF53DD80D29AF72, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/entity/arc/ARC1.DWG", 1, 0x7A, 0xC1A6AFC685D445D0, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/entity/circle/CIRCLE1.DWG", 1, 0x7A, 0xECABCC344773716C, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/entity/circle/CIRCLE2.DWG", 1, 0x7A, 0xECABCC344773716C, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/entity/dim/DIM1.DWG", 12, 0x8A, 0xAAE5BD471766F9BD, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/entity/insert/INSERT1.DWG", 2, 0x7E, 0x9020E440343A41BC, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/entity/insert/INSERT2.DWG", 2, 0x7E, 0x9020E440343A41BC, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/entity/jump/JUMP1.DWG", 1, 0x80, 0x8FBA9BA398F91215, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/entity/line/LINE1.DWG", 1, 0x7A, 0xAEF53DD80D29AF72, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/entity/line/LINE2.DWG", 1, 0x7A, 0xAEF53DD80D29AF72, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/entity/point/POINT1.DWG", 1, 0x7A, 0xC5FA0A19EF221076, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/entity/polyline/PL1.DWG", 1, 0x7A, 0x49D4E87539E12E7C, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/entity/seqend/PL1.DWG", 1, 0x7A, 0x49D4E87539E12E7C, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/entity/shape/SHAPE1.DWG", 1, 0x7A, 0xA10A94AF3343F207, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/entity/solid/SOLID1.DWG", 1, 0x7A, 0x7775DBFBB35D30D9, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/entity/text/TEXT1.DWG", 1, 0x7A, 0xBD4E78A0A5ADB619, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/entity/vertex/PL1.DWG", 1, 0x7A, 0x49D4E87539E12E7C, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/header/dim_arrowhead_block1/DAB11.DWG", 1, 0x7D, 0xD86FCEE6AF8FF7A1, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/header/dim_arrowhead_block1/DAB12.DWG", 1, 0x7D, 0xD86FCEE6AF8FF7A1, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/header/dim_arrowhead_block2/DAB21.DWG", 1, 0x7D, 0xD86FCEE6AF8FF7A1, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/header/dim_arrowhead_block2/DAB22.DWG", 1, 0x7D, 0xD86FCEE6AF8FF7A1, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/header/dim_arrowhead_blocks_control/DS1.DWG", 0, 0x79, 0x09612B07B5ECB5A5, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/header/dim_arrowhead_suppress/DAS1.DWG", 0, 0x79, 0x09612B07B5ECB5A5, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/header/dim_text_between_ext_lines/DTBEL1.DWG", 0, 0x79, 0x09612B07B5ECB5A5, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/header/dim_text_vertical_position_size/DTVPS1.DWG", 0, 0x79, 0x09612B07B5ECB5A5, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/header/dim_tofl/DIMTOFL1.DWG", 0, 0x7A, 0x09612B07B5ECB5A5, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/header/handseed/HS1.DWG", 0, 0x7F, 0x09612B07B5ECB5A5, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/header/handseed/HS2.DWG", 1, 0x1234567890ABCE68, 0xF81FC0DBC75416C5, 0, 0xCBF29CE484222325),
    ("fixtures/ac1006/header/surftype/ST1.DWG", 0, 0x7A, 0x09612B07B5ECB5A5, 0, 0xCBF29CE484222325),
    ("fixtures/annotative-mtext-columns/annotative-columns-2004.dwg", 12, 0x58B, 0x88D0FF71031F3623, 51, 0x75197245C596E0B8),
    ("fixtures/annotative-mtext-columns/annotative-columns-2007.dwg", 12, 0x271, 0x613FD25F2A81C7B7, 41, 0x669945F69412768C),
    ("fixtures/annotative-mtext-columns/annotative-columns-2007.dxf", 12, 0x3EB, 0x573B1ABB0D9B41AA, 20, 0x7781832099870470),
    ("fixtures/annotative-mtext-columns/annotative-columns-2018.dwg", 11, 0xEB, 0x0F3A047FB657FC84, 0, 0xCBF29CE484222325),
    ("fixtures/annotative-mtext-columns/annotative-columns-single-2007.dwg", 14, 0x161, 0x21E016A4B45A4523, 1, 0x344689C78CA97155),
    ("fixtures/associative/dimassoc-perpendicular.dwg", 12, 0x41A, 0x384FE6127B9707A7, 0, 0xCBF29CE484222325),
    ("fixtures/associative/r2010-v2-inline-group.dwg", 1, 0x33, 0x293C5D5ABB1AB77C, 0, 0xCBF29CE484222325),
    ("fixtures/dynamic-blocks/constraints.dwg", 36, 0x572, 0xE9EBFCBD6566BD49, 0, 0xCBF29CE484222325),
    ("fixtures/dynamic-blocks/lookup.dwg", 59, 0x6DA, 0x656052EB0B45D47A, 0, 0xCBF29CE484222325),
    ("fixtures/dynamic-blocks/point.dwg", 12, 0x2AA, 0x809601FC5087897C, 0, 0xCBF29CE484222325),
    ("fixtures/dynamic-blocks/polar.dwg", 22, 0x421, 0xE8D0E90911AA5453, 0, 0xCBF29CE484222325),
    ("fixtures/dynamic-blocks/xy.dwg", 25, 0x2E7, 0xF7027E5C755DBE2A, 0, 0xCBF29CE484222325),
    ("fixtures/issue1583/annotative-block-2007.dwg", 3, 0x427, 0xA6399953E729EC4B, 4, 0x587969215B728DD5),
    ("fixtures/issue1583/annotative-block-2013.dwg", 3, 0x3F3, 0xA6399953E729EC4B, 4, 0xE99F34865D85A0D1),
    ("fixtures/issue1583/annotative-block-2018.dwg", 3, 0x431, 0xA6399953E729EC4B, 0, 0xCBF29CE484222325),
    ("fixtures/issue1583/annotative-mixed-2007.dwg", 38, 0x525, 0x3494B29784730ACF, 16, 0xD496506C57761021),
    ("fixtures/issue1583/annotative-single-2007.dwg", 11, 0x342, 0x1FAC7D54AE7D09F3, 0, 0xCBF29CE484222325),
    ("fixtures/issue1583/annotative_2007.dwg", 32, 0x4D5, 0x280DD3A9047C792D, 24, 0x8E35C74ED4184B49),
    ("fixtures/issue1583/annotative_2007.dxf", 32, 0x58B, 0xEDB7AA60E3A34C3C, 12, 0xB103F44357B208F7),
    ("fixtures/issue177/annotative_2018.dwg", 32, 0x412, 0x840081B15CB5E86A, 0, 0xCBF29CE484222325),
    ("fixtures/issue234/poly_self_intersection.dwg", 8, 0xAA, 0x1F37A5076B1A9667, 0, 0xCBF29CE484222325),
    ("fixtures/legacy_escapes/ac1009_escapes.dwg", 1, 0xAC, 0xEE1CDBC8C8ADF4BE, 0, 0xCBF29CE484222325),
    ("fixtures/legacy_escapes/ac1015_ansi_936_cif.dwg", 1, 0x33, 0x08797B704360FB2A, 0, 0xCBF29CE484222325),
    ("fixtures/legacy_escapes/ac1015_ansi_936_mif.dwg", 1, 0x33, 0x08797B704360FB2A, 0, 0xCBF29CE484222325),
    ("fixtures/legacy_escapes/ac1015_held_0.dwg", 1, 0x33, 0x08797B704360FB2A, 0, 0xCBF29CE484222325),
    ("fixtures/legacy_escapes/ac1015_held_1.dwg", 1, 0x33, 0x08797B704360FB2A, 0, 0xCBF29CE484222325),
    ("fixtures/legacy_escapes/ac1015_held_2.dwg", 1, 0x33, 0x08797B704360FB2A, 0, 0xCBF29CE484222325),
    ("fixtures/legacy_escapes/ac1015_not_held.dwg", 1, 0x33, 0x08797B704360FB2A, 0, 0xCBF29CE484222325),
    ("fixtures/legacy_escapes/ac1018_held_0.dwg", 1, 0x34, 0x08797B704360FB2A, 0, 0xCBF29CE484222325),
    ("fixtures/legacy_escapes/ac1018_held_1.dwg", 1, 0x34, 0x08797B704360FB2A, 0, 0xCBF29CE484222325),
    ("fixtures/legacy_escapes/ac1018_held_2.dwg", 1, 0x34, 0x08797B704360FB2A, 0, 0xCBF29CE484222325),
    ("fixtures/proxy_r13_r14/oda_r13.dwg", 2, 0xC9, 0x235A5D13F5E026D9, 8, 0x03675AA568707D90),
    ("fixtures/proxy_r13_r14/oda_r14.dwg", 2, 0xCB, 0x56895885CD6C7EFE, 8, 0xE06820F0D31C6B38),
    ("fixtures/r12/cad-created/native-geometry-edited.dxf", 10, 0xFE, 0x89C138BB63CB4BE2, 0, 0xCBF29CE484222325),
    ("fixtures/r12/cad-created/native-geometry.dxf", 9, 0xCC, 0x584DA66ADBDD6129, 0, 0xCBF29CE484222325),
    ("fixtures/r12/cad-created/native-header-edited.dxf", 1, 0xA7, 0x7A26A63E944305AF, 0, 0xCBF29CE484222325),
    ("fixtures/r12/cad-created/native-header.dxf", 1, 0x9E, 0x7A26A63E944305AF, 0, 0xCBF29CE484222325),
    ("fixtures/r12/cad-created/native-viewports-edited.dxf", 7, 0xC9, 0x74AA75C5F6F59966, 0, 0xCBF29CE484222325),
    ("fixtures/r12/cad-created/native-viewports.dxf", 7, 0xB3, 0x74AA75C5F6F59966, 0, 0xCBF29CE484222325),
    ("fixtures/r12_block_seqend_owner/source.dxf", 6, 0x3E, 0x44C71F7E81EF28E5, 0, 0xCBF29CE484222325),
    ("fixtures/r12_block_seqend_owner/untagged_block_seqend.dwg", 6, 0xC7, 0x53D55BC29758A831, 0, 0xCBF29CE484222325),
    ("fixtures/subentity-data/subentities-AC1015.dwg", 8, 0x80, 0x9DC8F2AF06172399, 9, 0x0D990E3DBF1A82CE),
    ("fixtures/subentity-data/subentities-AC1032.dwg", 8, 0x7F, 0x9DC8F2AF06172399, 9, 0x0D990E3DBF1A82CE),
    ("fixtures/viewport-status-flags/viewport-status-flags.dwg", 3, 0x35, 0x7115C6332EDE51A3, 0, 0xCBF29CE484222325),
    ("fixtures/viewports/reference-angle-units.dxf", 1, 0x1001, 0x4145205C6F15830E, 0, 0xCBF29CE484222325),
    ("fixtures/viewports/reference-clip-activation.dxf", 2, 0x1003, 0xBDBB2899BF28CCE5, 0, 0xCBF29CE484222325),
    ("issue260/escaped_ac1015.dxf", 1, 0x35, 0x4B8B29A24A2D43B3, 0, 0xCBF29CE484222325),
    ("issue260/escaped_ac1018.dxf", 1, 0x35, 0x4B8B29A24A2D43B3, 0, 0xCBF29CE484222325),
    ("issue68/r12_mleaderstyle_repro.dxf", 0, 0x1DD, 0x09612B07B5ECB5A5, 0, 0xCBF29CE484222325),
    ("mpolygon-fixture.dwg", 9, 0xBB, 0x4399C900AB984A34, 0, 0xCBF29CE484222325),
    ("r2004_short_header_trailer.dwg", 2, 0x37, 0x66E3FCFA241A7ECD, 0, 0xCBF29CE484222325),
];

/// The drawings of the repository read as they do: the entities, each by handle, kind and owner, and the
/// handle the document gives next.
#[test]
fn control_every_drawing_reads_as_it_does() {
    let mut found = Vec::new();
    for (path, entities, given, sum, ..) in DRAWINGS {
        let doc = match read_drawing(path) {
            Ok(doc) => doc,
            Err(error) => {
                found.push(format!("{path} does not read: {error}"));
                continue;
            }
        };
        let listing = listing(&doc);
        let now = (listing.len(), next(&doc), digest(&format!("{listing:X?}")));
        if now != (*entities, *given, *sum) {
            found.push(format!("{path}: {:?}, and it read as {:?}", now, (entities, given, sum)));
        }
    }
    report(DRAWINGS.len(), &found);
}

// ── The audit ───────────────────────────────────────────────────────────────

/// The issues of `code` that name `handle`.
fn issues(doc: &CadDocument, code: AuditIssueCode, handle: Option<Handle>) -> Vec<AuditIssue> {
    let issues = doc.audit().issues.into_iter();
    issues.filter(|issue| issue.code == code && issue.handle == handle).collect()
}

/// The new document's own entity of each kind.
fn own(drawing: &Drawing, kind: Kind) -> Handle {
    let found = drawing.doc.entities().find(|entity| {
        matches!(
            (kind, entity),
            (Flat, EntityType::Polyline2D(_))
                | (Spatial, EntityType::Polyline3D(_))
                | (PolygonMesh, EntityType::PolygonMesh(_))
                | (Polyface, EntityType::PolyfaceMesh(_))
                | (Reference, EntityType::Insert(_))
        )
    });
    found.unwrap().common().handle
}

/// The new document with the part of its own entity of `kind` given another handle after it was added, so
/// that no add is asked.
fn altered(drawing: &Drawing, kind: Kind, part: usize, handle: Handle) -> CadDocument {
    let mut doc = drawing.doc.clone();
    let entity = doc.get_entity_mut(own(drawing, kind)).unwrap();
    assert_ne!(parts(entity)[part], handle);
    set_part(entity, part, handle);
    doc
}

/// Every part of `kinds` with the handle that something else holds, and who that is.
fn clashes(drawing: &Drawing, kinds: &[Kind]) -> Vec<(String, Handle, CadDocument)> {
    let mut found = Vec::new();
    for &kind in kinds {
        for (part, name) in kind.parts().iter().enumerate() {
            let mut held: Vec<(String, Handle)> = [By::Line, By::Dictionary, By::Layer]
                .map(|by| drawing.holder(by))
                .map(|holder| (holder.what, holder.handle))
                .to_vec();
            for other in KINDS.into_iter().filter(|other| *other != kind) {
                let entity = drawing.doc.get_entity(own(drawing, other)).unwrap();
                for (part, handle) in parts(entity).into_iter().enumerate() {
                    held.push((format!("{} {part} of {other:?}", other.parts()[part]), handle));
                }
            }
            for (what, handle) in held {
                let doc = altered(drawing, kind, part, handle);
                let what = format!("{name} {part} of {kind:?} at {handle:X}, held by {what}");
                found.push((what, handle, doc));
            }
        }
    }
    found
}

const UNSEEN: [Kind; 4] = [Flat, Spatial, PolygonMesh, Polyface];

/// One report for each clash, of the weight a handle that stands twice has.
fn check_twice(kinds: &[Kind]) {
    let drawing = built();
    assert!(drawing.doc.audit().is_clean(), "{:?}", drawing.doc.audit().issues);
    let cases = clashes(&drawing, kinds);
    let mut found = Vec::new();
    for (what, handle, doc) in &cases {
        let told = issues(doc, AuditIssueCode::DuplicateHandle, Some(*handle));
        let all = doc.audit().count(AuditIssueCode::DuplicateHandle);
        let weight = |issue: &AuditIssue| (issue.severity, issue.repairable);
        if all != 1 || told.len() != 1 || weight(&told[0]) != (AuditSeverity::Error, false) {
            found.push(format!("{what}: {all} reports of a handle that stands twice, {told:?}"));
        }
    }
    report(cases.len(), &found);
}

#[test]
fn a_part_whose_handle_stands_twice_is_reported() {
    check_twice(&UNSEEN);
}

/// One part of an owner's at the handle of another of its own, or at the owner's.
fn check_twice_within(kinds: &[Kind]) {
    let drawing = built();
    let (mut cases, mut found) = (0, Vec::new());
    for &kind in kinds {
        let owner = own(&drawing, kind);
        let held = parts(drawing.doc.get_entity(owner).unwrap());
        for part in 0..held.len() {
            for handle in held.iter().copied().filter(|handle| *handle != held[part]).chain([owner]) {
                cases += 1;
                let report = altered(&drawing, kind, part, handle).audit();
                let told: Vec<&AuditIssue> =
                    report.issues.iter().filter(|i| i.code == AuditIssueCode::DuplicateHandle).collect();
                let right = matches!(told[..], [issue] if issue.handle == Some(handle)
                    && (issue.severity, issue.repairable) == (AuditSeverity::Error, false));
                if !right {
                    found.push(format!(
                        "{} {part} of {kind:?} {owner:X} at {handle:X}, which it has itself: {told:?}",
                        kind.parts()[part]
                    ));
                }
            }
        }
    }
    report(cases, &found);
}

#[test]
fn a_handle_that_stands_twice_within_one_owner_is_reported() {
    check_twice_within(&UNSEEN);
}

#[test]
fn control_a_handle_that_stands_twice_within_a_block_reference_is_reported() {
    check_twice_within(&[Reference]);
}

#[test]
fn control_an_attribute_whose_handle_stands_twice_is_reported() {
    let drawing = built();
    let reference = own(&drawing, Reference);
    for part in 0..Reference.parts().len() {
        for by in [By::Line, By::Dictionary, By::Layer] {
            let handle = drawing.holder(by).handle;
            let doc = altered(&drawing, Reference, part, handle);
            let told = issues(&doc, AuditIssueCode::DuplicateHandle, Some(handle));
            assert_eq!(told.len(), 1, "part {part} of {reference:X}, held by {by:?}");
            assert_eq!((told[0].severity, told[0].repairable), (AuditSeverity::Error, false));
        }
    }
}

fn check_too_low(kinds: &[Kind]) {
    let drawing = built();
    let above = Handle::new(next(&drawing.doc) + 0x10);
    let (mut cases, mut found) = (0, Vec::new());
    for &kind in kinds {
        for (part, name) in kind.parts().iter().enumerate() {
            cases += 1;
            let doc = altered(&drawing, kind, part, above);
            let told = issues(&doc, AuditIssueCode::InvalidHandleSeed, None);
            if told.len() != 1 || (told[0].severity, told[0].repairable) != (AuditSeverity::Warning, true) {
                found.push(format!("{name} {part} of {kind:?} at {above:X}, above the count: {told:?}"));
            }
        }
    }
    report(cases, &found);
}

#[test]
fn a_part_above_the_count_is_reported() {
    check_too_low(&UNSEEN);
}

#[test]
fn control_an_attribute_above_the_count_is_reported() {
    check_too_low(&[Reference]);
}

fn check_named(kinds: &[Kind]) {
    let drawing = built();
    let (mut cases, mut found) = (0, Vec::new());
    for &kind in kinds {
        for (part, name) in kind.parts().iter().enumerate() {
            cases += 1;
            let handle = parts(drawing.doc.get_entity(own(&drawing, kind)).unwrap())[part];
            let mut doc = drawing.doc.clone();
            doc.add_object_reactor(drawing.dictionary, handle);
            let told = doc.audit().issues;
            if !told.is_empty() {
                found.push(format!(
                    "an object's reactor names {name} {part} of {kind:?} at {handle:X}: {told:?}"
                ));
            }
        }
    }
    report(cases, &found);
}

#[test]
fn a_reference_to_a_part_is_not_reported_as_naming_nothing() {
    check_named(&UNSEEN);
}

#[test]
fn control_a_reference_to_an_attribute_is_not_reported_and_one_to_nothing_is() {
    check_named(&[Reference]);
    let drawing = built();
    let mut doc = drawing.doc.clone();
    doc.add_object_reactor(drawing.dictionary, drawing.unused);
    let told = issues(&doc, AuditIssueCode::DanglingReference, Some(drawing.unused));
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].severity, AuditSeverity::Warning);
}

#[test]
fn a_repair_counts_a_part_and_a_second_one_does_nothing() {
    let drawing = built();
    let above = Handle::new(next(&drawing.doc) + 0x10);
    let (mut cases, mut found) = (0, Vec::new());
    for kind in UNSEEN {
        for (part, name) in kind.parts().iter().enumerate() {
            cases += 1;
            let mut doc = altered(&drawing, kind, part, above);
            let first = doc.repair();
            let given = next(&doc);
            let second = doc.repair();
            let right = first.actions == [RepairAction::SynchronizeHandleAllocator]
                && first.after.is_clean()
                && given > above.value()
                && second.actions.is_empty()
                && parts(doc.get_entity(own(&drawing, kind)).unwrap())[part] == above;
            if !right {
                found.push(format!(
                    "{name} {part} of {kind:?} at {above:X}: a repair did {:?}, the handle given next \
                     is {given:X}, a second one did {:?}",
                    first.actions, second.actions
                ));
            }
        }
    }
    report(cases, &found);
}

#[test]
fn control_a_new_document_gives_no_report() {
    assert!(CadDocument::new().audit().is_clean());
    assert!(built().doc.audit().is_clean());
}

/// Every handle a document holds, with what has it.
fn handles(doc: &CadDocument) -> BTreeMap<String, Handle> {
    let mut found = BTreeMap::new();
    for (at, entity) in doc.entities().enumerate() {
        found.insert(format!("entity {at}"), entity.common().handle);
        for (part, handle) in parts(entity).into_iter().enumerate() {
            found.insert(format!("entity {at}, part {part}"), handle);
        }
    }
    for layer in doc.layers.iter() {
        found.insert(format!("layer {}", layer.name), layer.handle);
    }
    for block in doc.block_records.iter() {
        found.insert(format!("block {}", block.name), block.handle);
    }
    let objects: BTreeSet<Handle> = doc.objects.keys().copied().collect();
    for (at, handle) in objects.into_iter().enumerate() {
        found.insert(format!("object {at}"), handle);
    }
    found
}

/// With a handle that stands twice a repair renews neither, and says it did nothing.
#[test]
fn control_a_repair_leaves_a_handle_that_stands_twice() {
    let drawing = built();
    let (mut cases, mut found) = (0, Vec::new());
    for (what, handle, mut doc) in clashes(&drawing, &KINDS) {
        // A dictionary that shares its handle with a part moves, see below.
        if handle == drawing.dictionary { continue; }
        cases += 1;
        let before = handles(&doc);
        let actions = doc.repair().actions;
        let after = handles(&doc);
        if !actions.is_empty() || before != after {
            let changed: Vec<_> =
                before.iter().filter(|(key, handle)| after.get(*key) != Some(handle)).collect();
            found.push(format!("{what}: a repair did {actions:?} and changed {changed:?}"));
        }
    }
    report(cases, &found);
}

/// A dictionary at the handle of an entity's part: the repair moves the dictionary to a handle that
/// nothing held, leaves the part and everything else, and says which handle became which.
#[test]
fn a_repair_names_the_dictionary_that_it_moves_from_the_handle_of_a_part() {
    let drawing = built();
    let (mut cases, mut found) = (0, Vec::new());
    for (what, old, mut doc) in clashes(&drawing, &KINDS) {
        if old != drawing.dictionary { continue; }
        cases += 1;
        // Every repair works out anew in which space an entity lies, by its
        // owner. That moves nothing, so it is the one field left out.
        let entities = |doc: &CadDocument| {
            let without_space = |entity: &EntityType| {
                let mut entity = entity.clone();
                entity.common_mut().entity_mode = None;
                format!("{entity:?}")
            };
            doc.entities().map(without_space).collect::<Vec<_>>()
        };
        let all = |doc: &CadDocument| handles(doc).into_values().collect::<BTreeSet<_>>();
        let (entities_before, all_before) = (entities(&doc), all(&doc));
        let keys: BTreeSet<Handle> = doc.objects.keys().copied().collect();
        let Some(ObjectType::Dictionary(mut dictionary)) = doc.objects.get(&old).cloned() else { panic!("{what}: no dictionary") };
        let actions = doc.repair().actions;
        assert_eq!(entities(&doc), entities_before, "{what}: the part or another entity");
        let new: Vec<Handle> = doc.objects.keys().copied().filter(|key| !keys.contains(key)).collect();
        let [new] = new[..] else { panic!("{what}: moved to {new:X?}") };
        assert!(!all_before.contains(&new) && !doc.objects.contains_key(&old), "{what}: {old:X} to {new:X}");
        dictionary.handle = new;
        let held = doc.objects.get(&new).map(|object| format!("{object:?}"));
        assert_eq!(held, Some(format!("{:?}", ObjectType::Dictionary(dictionary))), "{what}: the dictionary is another one");
        let mut expected = all_before;
        expected.insert(new);
        assert_eq!(all(&doc), expected, "{what}: another handle has changed");
        let named: Vec<_> = actions.iter().filter(|action| matches!(action, RepairAction::ReindexObject { .. })).collect();
        if named != [&RepairAction::ReindexObject { old, new }] { found.push(format!("{what}: moved to {new:X}, and told {actions:?}")); }
        let again = doc.repair().actions;
        if !again.is_empty() { found.push(format!("{what}: a second repair did {again:?}")); }
    }
    report(cases, &found);
    assert_eq!(cases, 19);
}

/// Two entities at one handle: the repair writes the index again and leaves both.
#[test]
fn control_a_repair_leaves_two_entities_at_one_handle() {
    let drawing = built();
    let mut doc = drawing.doc.clone();
    doc.get_entity_mut(drawing.later).unwrap().common_mut().handle = drawing.line;
    assert_eq!(issues(&doc, AuditIssueCode::DuplicateHandle, Some(drawing.line)).len(), 1);
    let before = handles(&doc);
    let actions = doc.repair().actions;
    assert_eq!(handles(&doc), before);
    assert!(
        matches!(
            actions[..],
            [RepairAction::ReindexEntities { .. }, RepairAction::SynchronizeHandleAllocator]
        ),
        "{actions:?}"
    );
    assert_eq!(issues(&doc, AuditIssueCode::DuplicateHandle, Some(drawing.line)).len(), 1);
}

/// A DXF whose seed is below the handle of a 3D polyline's corner, 0x1001, as read.
fn below_a_corner() -> CadDocument {
    let corner = Handle::new(0x1001);
    let mut doc = CadDocument::with_version(MODERN);
    let polyline = fresh(Spatial, &mut doc, "", 10.0);
    let own = doc.add_entity(polyline.clone()).unwrap();
    let doc = read_dxf(renamed(&dxf(&doc), parts(&polyline)[1], corner));
    let held = parts(doc.get_entity(own).unwrap());
    assert_eq!(held[1], corner);
    assert!(next(&doc) < corner.value(), "the count is {:X}", next(&doc));
    doc
}

#[test]
fn a_dxf_whose_seed_is_below_a_corner_is_reported() {
    let doc = below_a_corner();
    let told = issues(&doc, AuditIssueCode::InvalidHandleSeed, None);
    let count = next(&doc);
    assert_eq!(told.len(), 1, "a corner at 1001 and a count of {count:X}: {:?}", doc.audit().issues);
    assert_eq!(told[0].severity, AuditSeverity::Warning);
}

/// The part the added owner brings is below the corner the document holds: counting that part alone
/// would give the owner the corner's handle.
#[test]
fn an_owner_added_after_a_repair_is_above_every_handle_of_the_document() {
    let (mut cases, mut found) = (0, Vec::new());
    for kind in UNSEEN {
        for part in 0..kind.parts().len() {
            for way in [Way::AddEntity, Way::AddPaperSpaceEntity] {
                cases += 1;
                let mut doc = below_a_corner();
                doc.repair();
                let highest = handles(&doc).into_values().max().unwrap();
                assert_eq!(highest, Handle::new(0x1001));
                let mut entity = kind.entity("", 500.0);
                set_part(&mut entity, part, Handle::new(0x1000));
                let own = way.put(&mut doc, "", entity).unwrap();
                if own <= highest {
                    found.push(format!(
                        "{way:?} of {kind:?} with {} {part} at 1000: the owner is given {own:X}, and the \
                         document holds {highest:X}",
                        kind.parts()[part]
                    ));
                }
            }
        }
    }
    report(cases, &found);
}

/// Asserts nothing. A document that holds a handle above its count is outside of what the count is good
/// for: raised over the part that is brought alone, it comes to stand on the corner's handle.
#[test]
fn printed_an_owner_added_to_a_document_that_is_not_counted() {
    let mut doc = below_a_corner();
    let mut entity = Spatial.entity("", 500.0);
    set_part(&mut entity, 2, Handle::new(0x1000));
    match doc.add_entity(entity) {
        Ok(own) => println!("the document holds a corner at 1001 and gives the owner {own:X}"),
        Err(error) => println!("the document holds a corner at 1001 and refuses: {error}"),
    }
}

/// An issue as the tables below hold it.
fn told(issue: &AuditIssue) -> String {
    let AuditIssue { code, severity, location, handle, message, repairable } = issue;
    let handle = handle.map_or(0, |handle| handle.value());
    format!("{severity:?} {code:?} {location:X?} {handle:X} {repairable} {message}")
}

/// A change of what the audit reports of the drawings as read: an issue that names a part and goes since
/// the audit knows the part, or one that comes.
struct Change {
    drawings: &'static [&'static str],
    comes: bool,
    handle: u64,
    record: &'static str,
    issue: Issue,
}

#[derive(Clone, Copy)]
enum Issue {
    /// The extension dictionary of the record was said to have an owner that is not there.
    OwnerOf(u64),
    /// The record stands above the handle the document gives next.
    AboveTheCount,
}

const fn dictionary(handle: u64, dictionary: u64, record: &'static str) -> Change {
    Change {
        drawings: &[
            "fixtures/subentity-data/subentities-AC1015.dwg",
            "fixtures/subentity-data/subentities-AC1032.dwg",
        ],
        comes: false,
        handle,
        record,
        issue: Issue::OwnerOf(dictionary),
    }
}

const CHANGES: &[Change] = &[
    dictionary(0x4C, 0x4E, "a corner of the 2D polyline 49"),
    dictionary(0x4A, 0x50, "the end marker of the 2D polyline 49"),
    dictionary(0x59, 0x5B, "a corner of the 3D polyline 56"),
    dictionary(0x57, 0x5D, "the end marker of the 3D polyline 56"),
    dictionary(0x6C, 0x6F, "a corner of the polygon mesh 69"),
    dictionary(0x6A, 0x71, "the end marker of the polygon mesh 69"),
    dictionary(0x76, 0x79, "a corner of the polyface mesh 73"),
    dictionary(0x78, 0x7B, "a face of the polyface mesh 73"),
    dictionary(0x74, 0x7D, "the end marker of the polyface mesh 73"),
    // Its corners 7A and 7B stand above the count as well, and the issue is one.
    Change {
        drawings: &[
            "fixtures/ac1006/entity/polyline/PL1.DWG",
            "fixtures/ac1006/entity/seqend/PL1.DWG",
            "fixtures/ac1006/entity/vertex/PL1.DWG",
        ],
        comes: true,
        handle: 0x7C,
        record: "the end marker of the polyline 79",
        issue: Issue::AboveTheCount,
    },
];

impl Change {
    fn is(&self, issue: &AuditIssue) -> bool {
        match self.issue {
            Issue::OwnerOf(dictionary) => {
                let location = AuditLocation::Reference {
                    owner: Handle::new(dictionary),
                    target: Handle::new(self.handle),
                };
                issue.code == AuditIssueCode::DanglingReference && issue.location == location
            }
            Issue::AboveTheCount => issue.code == AuditIssueCode::InvalidHandleSeed,
        }
    }

    /// The issue as the audit words it without the change.
    fn told(&self) -> String {
        match self.issue {
            Issue::OwnerOf(dictionary) => told(&AuditIssue {
                code: AuditIssueCode::DanglingReference,
                severity: AuditSeverity::Error,
                location: AuditLocation::Reference {
                    owner: Handle::new(dictionary),
                    target: Handle::new(self.handle),
                },
                handle: Some(Handle::new(self.handle)),
                message: "object owner handle is dangling".to_string(),
                repairable: false,
            }),
            Issue::AboveTheCount => String::new(),
        }
    }
}

/// The reports of the drawings that have a listed change, or of those that have none.
fn check_reports(changed: bool) {
    let (mut cases, mut found) = (0, Vec::new());
    for (path, .., count, sum) in DRAWINGS {
        let changes: Vec<&Change> =
            CHANGES.iter().filter(|change| change.drawings.contains(path)).collect();
        if changes.is_empty() == changed {
            continue;
        }
        cases += 1;
        let doc = read_drawing(path).unwrap();
        let owned: BTreeSet<Handle> = doc.entities().flat_map(parts).collect();
        let mut issues = doc.audit().issues;
        let mut wrong = Vec::new();
        // What the report was without the listed changes.
        let mut before = Vec::new();
        for change in changes {
            assert!(owned.contains(&Handle::new(change.handle)), "{path}: {}", change.record);
            let there = issues.iter().filter(|issue| change.is(issue)).count();
            if there != usize::from(change.comes) {
                let handle = change.handle;
                wrong.push(format!("{there} issues for {handle:X}, {}", change.record));
            }
            // The one that comes is the ordinary report of a count that is too low.
            let ordinary = (AuditSeverity::Warning, &AuditLocation::Document, None, true);
            for issue in issues.iter().filter(|issue| change.comes && change.is(issue)) {
                let told = (issue.severity, &issue.location, issue.handle, issue.repairable);
                if told != ordinary {
                    wrong.push(format!("the issue is {issue:?}"));
                }
            }
            issues.retain(|issue| !change.is(issue));
            if !change.comes {
                before.push(change.told());
            }
        }
        let rest: Vec<String> = issues.iter().map(told).collect();
        before.extend(rest.iter().cloned());
        before.sort_unstable();
        if (before.len(), digest(&before.join("\n"))) != (*count, *sum) {
            wrong.push(format!("the rest of the report differs: {rest:#?}"));
        }
        if !wrong.is_empty() {
            found.push(format!("{path}: {}", wrong.join("; ")));
        }
    }
    report(cases, &found);
}

#[test]
fn control_every_other_drawing_gives_the_report_it_gives() {
    check_reports(false);
}

#[test]
fn a_drawing_gives_its_report_but_for_the_parts_the_audit_did_not_know() {
    check_reports(true);
}

/// What the fix of the refusal and of the count is held by beside the tests above.
mod added {
    use super::*;

    fn counts(doc: &CadDocument) -> [u64; 2] {
        [doc.next_handle(), doc.header.handle_seed]
    }

    /// The document with its header's count at the handle it gives next, returned, and its own count
    /// 0x20 above that one.
    fn header_below(doc: &mut CadDocument) -> u64 {
        let low = next(doc);
        for _ in 0..0x20 {
            doc.allocate_handle();
        }
        doc.header.handle_seed = low;
        assert_eq!(counts(doc), [low + 0x20, low]);
        low
    }

    /// The fourth position of the two counts and a brought handle, beside those of
    /// `a_part_is_counted_before_another_handle_is_given`: the document's own count stands above the
    /// header's, and the handle on the header's or between the two.
    #[test]
    fn a_handle_between_the_headers_count_and_a_higher_own_one_is_counted() {
        let drawing = built();
        let (mut cases, mut found) = (0, Vec::new());
        for (kind, way) in KINDS.into_iter().flat_map(|kind| WAYS.map(|way| (kind, way))) {
            let count = kind.parts().len();
            // The last of the places is the owner itself, which can be put in alone by an add.
            for part in 0..count + usize::from(ADDS.contains(&way)) {
                for above in [0, 5] {
                    cases += 1;
                    let mut doc = drawing.doc.clone();
                    let mut entity = fresh(kind, &mut doc, &drawing.block, 500.0);
                    way.prepare(&mut doc, &mut entity);
                    let low = header_below(&mut doc);
                    let brought = Handle::new(low + above);
                    if part == count {
                        entity.common_mut().handle = brought;
                    } else {
                        set_part(&mut entity, part, brought);
                    }
                    assert!(!told_too_low(&doc));
                    let own = entity.common().handle;
                    assert_eq!(way.put(&mut doc, &drawing.layout, entity).ok(), Some(own));
                    let (told, now) = (told_too_low(&doc), counts(&doc));
                    if told || now[0] != low + 0x20 || now[1] <= brought.value() {
                        found.push(format!(
                            "{way:?} of {kind:?} with place {part} at {brought:X}, the header's count {low:X}: \
                             the counts are {now:X?}, and the audit reports it: {told}"
                        ));
                    }
                }
            }
        }
        report(cases, &found);
    }

    /// A count that is above what is brought is left where it stands, on either side.
    #[test]
    fn control_a_count_that_is_high_enough_is_left() {
        let drawing = built();
        for (kind, way) in KINDS.into_iter().flat_map(|kind| WAYS.map(|way| (kind, way))) {
            let mut doc = drawing.doc.clone();
            let mut entity = fresh(kind, &mut doc, &drawing.block, 500.0);
            way.prepare(&mut doc, &mut entity);
            let low = header_below(&mut doc);
            way.put(&mut doc, &drawing.layout, entity).unwrap();
            assert_eq!(counts(&doc), [low + 0x20, low], "{way:?} of {kind:?}");
        }
    }

    #[test]
    fn control_a_refused_add_changes_neither_count() {
        let drawing = built();
        for way in ADDS {
            for on_no_handle in [false, true] {
                let mut doc = drawing.doc.clone();
                let mut entity = fresh(Spatial, &mut doc, &drawing.block, 500.0);
                let low = header_below(&mut doc);
                if on_no_handle {
                    doc.header.handle_seed = NO_HANDLE;
                } else {
                    set_part(&mut entity, 1, Handle::new(low + 5));
                }
                set_part(&mut entity, 0, drawing.line);
                let before = doc.clone();
                way.put(&mut doc, &drawing.layout, entity).unwrap_err();
                assert_eq!(counts(&doc), counts(&before), "{way:?}");
                assert!(doc == before, "{way:?}");
            }
        }
    }

    /// Nothing that is brought needs counting, and the count goes off the value all the same.
    #[test]
    fn a_count_on_the_value_that_is_no_handle_is_moved_off_it() {
        let drawing = built();
        let (mut cases, mut found) = (0, Vec::new());
        for (kind, way) in KINDS.into_iter().flat_map(|kind| WAYS.map(|way| (kind, way))) {
            cases += 1;
            let mut doc = drawing.doc.clone();
            let mut entity = fresh(kind, &mut doc, &drawing.block, 500.0);
            way.prepare(&mut doc, &mut entity);
            doc.header.handle_seed = NO_HANDLE;
            let own = entity.common().handle;
            assert_eq!(way.put(&mut doc, &drawing.layout, entity).ok(), Some(own));
            let now = counts(&doc);
            let given = doc.add_entity(line(900.0)).unwrap();
            if now.contains(&NO_HANDLE) || given != Handle::new(NO_HANDLE + 1) {
                found.push(format!("{way:?} of {kind:?}: the counts are {now:X?}, given next {given:X}"));
            }
        }
        report(cases, &found);
    }

    /// The report of a repair, or the failure of this test where the library stops.
    fn repaired(doc: &mut CadDocument) -> acadrust::RepairReport {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| doc.repair()))
            .unwrap_or_else(|_| panic!("the library stopped in a repair"))
    }

    /// It may report what is unmended, and that is all.
    fn assert_second_run_does_nothing(doc: &mut CadDocument) {
        let before = doc.clone();
        let report = repaired(doc);
        assert!(report.actions.is_empty(), "{:?}", report.actions);
        assert_eq!(report.before, report.after);
        assert!(*doc == before);
    }

    /// The document with the first corner of its 3D polyline at `corner`, and that polyline.
    fn with_corner(drawing: &Drawing, corner: u64) -> (CadDocument, Handle) {
        (altered(drawing, Spatial, 0, Handle::new(corner)), own(drawing, Spatial))
    }

    fn layer_handle(doc: &CadDocument, name: &str) -> Handle {
        doc.layers.get(name).unwrap().handle
    }

    #[test]
    fn a_repair_leaves_a_layer_without_a_handle_where_none_is_left_to_give() {
        let drawing = built();
        for corner in [LARGEST - 1, LARGEST] {
            let (mut doc, polyline) = with_corner(&drawing, corner);
            doc.layers.add(Layer::new("WITHOUT")).unwrap();
            for run in 0..2 {
                let report = repaired(&mut doc);
                assert_eq!(parts(doc.get_entity(polyline).unwrap())[0], Handle::new(corner));
                assert!(layer_handle(&doc, "WITHOUT").is_null());
                assert_eq!(counts(&doc), [LARGEST; 2]);
                assert_eq!(report.after.count(AuditIssueCode::NullHandle), 1);
                assert_eq!(report.after.count(AuditIssueCode::DuplicateHandle), 0);
                assert_eq!(report.unresolved, report.after.issues);
                // The count goes up once. At the largest value it is reported as too low for good.
                let actions: &[RepairAction] =
                    if run == 0 { &[RepairAction::SynchronizeHandleAllocator] } else { &[] };
                assert_eq!(report.actions, actions, "a corner at {corner:X}, run {run}");
                let too_low = report.after.count(AuditIssueCode::InvalidHandleSeed);
                assert_eq!(too_low, usize::from(corner == LARGEST));
            }
        }
    }

    /// The last handle there is to give is given once, and is said to be one.
    #[test]
    fn a_repair_gives_the_last_handle_once() {
        let drawing = built();
        let (mut doc, polyline) = with_corner(&drawing, LARGEST - 2);
        for name in ["WITHOUT_ONE", "WITHOUT_TWO"] {
            doc.layers.add(Layer::new(name)).unwrap();
        }
        let report = repaired(&mut doc);
        assert_eq!(parts(doc.get_entity(polyline).unwrap())[0], Handle::new(LARGEST - 2));
        let now = ["WITHOUT_ONE", "WITHOUT_TWO"].map(|name| layer_handle(&doc, name));
        assert_eq!(now, [Handle::new(LARGEST - 1), Handle::NULL]);
        assert!(report.actions.contains(&RepairAction::AssignTableHandles { count: 1 }));
        assert_eq!(report.after.count(AuditIssueCode::NullHandle), 1);
        assert_eq!(report.after.count(AuditIssueCode::DuplicateHandle), 0);
        assert_second_run_does_nothing(&mut doc);
    }

    /// Everything else a repair would give a handle to: an entity and an object without one, a block's
    /// record without those of its beginning and end, and an application's record, an object and a table
    /// at a handle that another record has. What needs no handle is repaired all the same.
    #[test]
    fn a_repair_leaves_every_record_as_it_is_where_no_handle_is_left() {
        let drawing = built();
        for corner in [LARGEST - 1, LARGEST] {
            let (mut doc, _) = with_corner(&drawing, corner);
            let line = drawing.line;
            doc.get_entity_mut(drawing.later).unwrap().common_mut().handle = Handle::NULL;
            let mut dictionary = Dictionary::new();
            doc.objects.insert(Handle::NULL, ObjectType::Dictionary(dictionary.clone()));
            dictionary.handle = line;
            doc.objects.insert(line, ObjectType::Dictionary(dictionary));
            let mut app = AppId::new("AT_A_LINE");
            app.handle = line;
            doc.app_ids.add(app).unwrap();
            let mut block = BlockRecord::new("WITHOUT_MARKERS");
            block.handle = drawing.unused;
            doc.block_records.add(block).unwrap();
            doc.layers.set_handle(line);
            let mut unnamed = AppId::new("");
            unnamed.handle = doc.allocate_handle();
            doc.app_ids.add(unnamed).unwrap();

            let report = repaired(&mut doc);
            assert_eq!(counts(&doc), [LARGEST; 2]);
            assert_eq!(doc.entities().filter(|entity| entity.common().handle.is_null()).count(), 1);
            assert!(doc.objects.contains_key(&Handle::NULL) && doc.objects.contains_key(&line));
            assert_eq!(doc.app_ids.get("AT_A_LINE").unwrap().handle, line);
            let block = doc.block_records.get("WITHOUT_MARKERS").unwrap();
            assert_eq!((block.block_entity_handle, block.block_end_handle), (Handle::NULL, Handle::NULL));
            assert_eq!(doc.layers.handle(), line);
            assert_eq!(line_ends(doc.get_entity(line).unwrap()), line_ends(drawing.doc.get_entity(line).unwrap()));
            for action in &report.actions {
                let gave = matches!(
                    action,
                    RepairAction::AssignTableHandles { .. }
                        | RepairAction::AssignEntityHandles { .. }
                        | RepairAction::ReindexObject { .. }
                );
                assert!(!gave, "{action:?}");
            }
            assert!(report.actions.contains(&RepairAction::RemoveUnnamedAppIds { count: 1 }));
            assert!(doc.app_ids.get("").is_none());
            assert_second_run_does_nothing(&mut doc);
        }
    }

    /// A block's record without handles for its beginning and end.
    fn without_markers(doc: &mut CadDocument, name: &str) {
        let mut block = BlockRecord::new(name);
        block.handle = doc.allocate_handle();
        doc.block_records.add(block).unwrap();
    }

    fn markers(doc: &CadDocument, name: &str) -> [Handle; 2] {
        let block = doc.block_records.get(name).unwrap();
        [block.block_entity_handle, block.block_end_handle]
    }

    /// What a repair gives in its pass over the references passes over that value as well: the beginning
    /// and the end of a block, the end of each of two blocks, and two tables whose own handle a line has.
    #[test]
    fn a_repair_gives_references_handles_over_the_value_that_is_no_handle() {
        let drawing = built();
        let given = [NO_HANDLE - 1, NO_HANDLE + 1].map(Handle::new);
        let corner = NO_HANDLE - 2;

        let (mut doc, _) = with_corner(&drawing, corner);
        without_markers(&mut doc, "ONE");
        repaired(&mut doc);
        assert_eq!(markers(&doc, "ONE"), given);
        assert_eq!(counts(&doc), [NO_HANDLE + 2; 2]);
        assert_second_run_does_nothing(&mut doc);

        let (mut doc, _) = with_corner(&drawing, corner);
        for name in ["ONE", "TWO"] {
            without_markers(&mut doc, name);
            let begin = doc.allocate_handle();
            doc.block_records.get_mut(name).unwrap().block_entity_handle = begin;
        }
        repaired(&mut doc);
        assert_eq!(["ONE", "TWO"].map(|name| markers(&doc, name)[1]), given);
        assert_second_run_does_nothing(&mut doc);

        let (mut doc, _) = with_corner(&drawing, corner);
        doc.layers.set_handle(drawing.line);
        doc.text_styles.set_handle(drawing.line);
        repaired(&mut doc);
        assert_eq!([doc.layers.handle(), doc.text_styles.handle()], given);
        assert_second_run_does_nothing(&mut doc);
    }

    /// The header's count alone at the largest value: no handle is above both counts.
    #[test]
    fn a_repair_gives_references_no_handle_where_the_headers_count_is_the_largest() {
        let mut drawing = built();
        let line = drawing.line;
        let doc = &mut drawing.doc;
        without_markers(doc, "ONE");
        doc.layers.set_handle(line);
        let mut app = AppId::new("AT_A_LINE");
        app.handle = line;
        doc.app_ids.add(app).unwrap();
        let mut dictionary = Dictionary::new();
        dictionary.handle = line;
        doc.objects.insert(line, ObjectType::Dictionary(dictionary));
        doc.header.handle_seed = LARGEST;
        let own = doc.next_handle();
        repaired(doc);
        assert_eq!(markers(doc, "ONE"), [Handle::NULL; 2]);
        assert_eq!(doc.layers.handle(), line);
        assert_eq!(doc.app_ids.get("AT_A_LINE").unwrap().handle, line);
        assert!(doc.objects.contains_key(&line));
        assert_eq!(counts(doc), [own, LARGEST]);
        assert_second_run_does_nothing(doc);
    }

    /// Two entities at one handle stay so, and the index is said to be written again only where it is
    /// another than it was, with handles left and without.
    #[test]
    fn a_second_repair_of_two_entities_at_one_handle_does_nothing() {
        let drawing = built();
        for corner in [None, Some(LARGEST - 1), Some(LARGEST)] {
            let mut doc = corner.map_or_else(|| drawing.doc.clone(), |at| with_corner(&drawing, at).0);
            doc.get_entity_mut(drawing.later).unwrap().common_mut().handle = drawing.line;
            let actions = repaired(&mut doc).actions;
            let right = matches!(
                actions[..],
                [RepairAction::ReindexEntities { .. }, RepairAction::SynchronizeHandleAllocator]
            );
            assert!(right, "a corner at {corner:X?}: {actions:?}");
            assert_second_run_does_nothing(&mut doc);
            assert_eq!(issues(&doc, AuditIssueCode::DuplicateHandle, Some(drawing.line)).len(), 1);
        }
    }

    /// Where the counts stand at the largest value already, a repair that needs no handle names itself alone.
    #[test]
    fn a_repair_does_not_name_a_count_that_did_not_move() {
        let drawing = built();
        for corner in [LARGEST - 1, LARGEST] {
            let (mut doc, _) = with_corner(&drawing, corner);
            assert_eq!(repaired(&mut doc).actions, [RepairAction::SynchronizeHandleAllocator]);
            let mut unnamed = AppId::new("");
            unnamed.handle = drawing.unused;
            doc.app_ids.add(unnamed).unwrap();
            assert_eq!(repaired(&mut doc).actions, [RepairAction::RemoveUnnamedAppIds { count: 1 }]);
            assert_eq!(counts(&doc), [LARGEST; 2]);
            assert_second_run_does_nothing(&mut doc);
        }
    }

    /// With handles left a repair gives them as before.
    #[test]
    fn control_a_repair_gives_handles_where_some_are_left() {
        let drawing = built();
        let mut doc = drawing.doc.clone();
        doc.layers.add(Layer::new("WITHOUT")).unwrap();
        let free = next(&doc);
        let report = repaired(&mut doc);
        assert_eq!(layer_handle(&doc, "WITHOUT"), Handle::new(free));
        assert!(report.actions.contains(&RepairAction::AssignTableHandles { count: 1 }));
        assert!(report.after.is_clean(), "{:?}", report.after.issues);
    }

    /// A drawing of the oldest format as text, with the count `seed` and `lines` lines without a handle.
    fn oldest_text(seed: u64, lines: usize) -> CadDocument {
        let seed = format!("{seed:X}");
        let mut pairs = vec![
            ("0", "SECTION"), ("2", "HEADER"), ("9", "$ACADVER"), ("1", "AC1009"), ("9", "$HANDSEED"),
            ("5", seed.as_str()), ("0", "ENDSEC"), ("0", "SECTION"), ("2", "ENTITIES"),
        ];
        for _ in 0..lines {
            pairs.extend([
                ("0", "LINE"), ("8", "0"), ("10", "1.0"), ("20", "2.0"), ("30", "0.0"), ("11", "3.0"),
                ("21", "4.0"), ("31", "0.0"),
            ]);
        }
        pairs.extend([("0", "ENDSEC"), ("0", "EOF")]);
        let text: String = pairs.iter().flat_map(|(code, value)| [*code, "\r\n", *value, "\r\n"]).collect();
        read_dxf(text.into_bytes())
    }

    fn entity_handles(doc: &CadDocument) -> Vec<Handle> {
        doc.entities().map(|entity| entity.common().handle).collect()
    }

    /// Where a read gives handles out over the value that is no handle, that value is passed over: the
    /// entity that would have been given none gets the next one, and the count is not left on the value.
    #[test]
    fn a_read_that_gives_handles_out_over_that_value_gives_none_of_them_no_handle() {
        for (lines, expected) in [(1, vec![NO_HANDLE - 1]), (2, vec![NO_HANDLE - 1, NO_HANDLE + 1])] {
            let mut doc = oldest_text(NO_HANDLE - 1, lines);
            let expected: Vec<Handle> = expected.into_iter().map(Handle::new).collect();
            assert_eq!(entity_handles(&doc), expected);
            let count = NO_HANDLE + u64::try_from(lines).unwrap();
            assert_eq!(counts(&doc), [count; 2], "{lines} lines");
            assert_eq!(doc.add_entity(line(1.0)).unwrap(), Handle::new(count), "{lines} lines");
        }
    }

    /// A limit: a read that takes that count over from the file and gives nothing out leaves it. The next
    /// handle given is one all the same.
    #[test]
    fn limit_a_read_that_gives_nothing_out_takes_that_count_over() {
        let mut doc = oldest_text(NO_HANDLE, 0);
        assert!(entity_handles(&doc).is_empty());
        // The document's own count is the one the same file gives with a count beside that value.
        for beside in [NO_HANDLE - 1, NO_HANDLE + 1] {
            let other = oldest_text(beside, 0);
            assert_eq!(counts(&other), [doc.next_handle(), beside]);
        }
        assert_eq!(doc.header.handle_seed, NO_HANDLE);
        assert_eq!(doc.allocate_handle(), Handle::new(NO_HANDLE + 1));
        assert_eq!(counts(&doc), [NO_HANDLE + 2; 2]);
    }

    /// The type numbers of the oldest format's records that are asked for here.
    const OLDEST_LINE: u8 = 1;
    const OLDEST_INSERT: u8 = 14;
    const OLDEST_ATTRIBUTE: u8 = 16;
    const OLDEST_END_MARKER: u8 = 17;
    const OLDEST_POLYLINE: u8 = 19;
    const OLDEST_CORNER: u8 = 20;

    /// Type number and handle of every entity's record in a file of the oldest format, in the order of
    /// the file, taken from its bytes: the drawing's own entities, then those of its blocks.
    fn oldest_records(bytes: &[u8]) -> Vec<(u8, u64)> {
        let layout = acadrust::io::dwg::r12::header::read_header(bytes).unwrap().layout;
        let short = |at: usize| usize::from(u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap()));
        let mut records = Vec::new();
        let sections = [
            (layout.entities_start, layout.entities_end),
            (layout.blocks_start, layout.blocks_start + layout.blocks_size),
        ];
        for (start, end) in sections {
            let mut record = start as usize;
            while record < end as usize {
                let (kind, flags) = (bytes[record], bytes[record + 1]);
                assert!(kind & 0x80 == 0, "a new file has no deleted record");
                let has = |flag: u8| flags & flag != 0;
                // Type, flags, size, layer and options are before the parts that the flags name.
                let mut at = record + 8;
                if has(0x40) {
                    let extra = bytes[at];
                    at += 1;
                    if extra & 2 != 0 {
                        at += 2 + short(at);
                    }
                }
                at += usize::from(has(0x01)) + 2 * usize::from(has(0x02));
                // A line's record has no elevation of its own, whatever this flag says.
                at += 8 * usize::from(has(0x04) && kind != OLDEST_LINE) + 8 * usize::from(has(0x08));
                assert!(has(0x20), "record of type {kind} without a handle");
                let size = usize::from(bytes[at]);
                let handle = bytes[at + 1..=at + size].iter().fold(0, |all, byte| all << 8 | u64::from(*byte));
                records.push((kind, handle));
                record += short(record + 2);
            }
            assert_eq!(record, end as usize, "the records end where the section does");
        }
        records
    }

    /// A limit, in the oldest format alone: the end marker of a block reference and of a polyface mesh is
    /// written under a handle that another record has, and the file has both records under the one handle.
    /// The end marker of a 3D polyline and of a polygon mesh, and every corner of a 2D polyline with its
    /// end marker, get handles of their own there, as in the later formats.
    #[test]
    fn limit_the_oldest_format_writes_a_held_part_under_its_handle() {
        for kind in KINDS {
            for part in (0..kind.parts().len()).filter(|part| !kind.refused(*part)) {
                let mut drawing = built_as(DxfVersion::AC1009);
                let mut entity = fresh(kind, &mut drawing.doc, &drawing.block, 500.0);
                set_part(&mut entity, part, drawing.line);
                let brought = parts(&entity);
                let own = drawing.doc.add_entity(entity).unwrap();
                let bytes = DwgWriter::write_to_vec(&drawing.doc).unwrap();
                let what = format!("{kind:?}, part {part}");
                let line = drawing.line.value();

                let records = oldest_records(&bytes);
                let under = |handle: u64| -> Vec<u8> {
                    records.iter().filter(|record| record.1 == handle).map(|record| record.0).collect()
                };
                // The entity's record, and behind it one for each of its parts, the end marker last.
                let (owner_type, part_type) = match kind {
                    Reference => (OLDEST_INSERT, OLDEST_ATTRIBUTE),
                    _ => (OLDEST_POLYLINE, OLDEST_CORNER),
                };
                assert_eq!(under(own.value()), [owner_type], "{what}");
                let at = records.iter().position(|record| record.1 == own.value()).unwrap();
                let last = kind.parts().len() - 1;
                let owned = &records[at + 1..=at + 1 + last];
                let types: Vec<u8> = owned.iter().map(|record| record.0).collect();
                let mut expected = vec![part_type; last];
                expected.push(OLDEST_END_MARKER);
                assert_eq!(types, expected, "{what}: the records of its parts");

                match kind {
                    // Both records are there, under the one handle.
                    Polyface | Reference => {
                        assert_eq!(under(line), [OLDEST_LINE, OLDEST_END_MARKER], "{what}");
                        assert_eq!(owned[part].1, line, "{what}");
                    }
                    // Both records are there, and the part's has a handle that no other has.
                    Flat | Spatial | PolygonMesh => {
                        assert_eq!(under(line), [OLDEST_LINE], "{what}");
                        for (index, (_, handle)) in owned.iter().enumerate() {
                            assert_eq!(under(*handle).len(), 1, "{what}: {handle:X} of part {index}");
                            let renewed = kind == Flat || index == part;
                            assert_eq!(*handle != brought[index].value(), renewed, "{what}: part {index}");
                        }
                    }
                }

                let read = DwgReader::from_stream(Cursor::new(bytes)).read().unwrap();
                assert!(line_ends(read.get_entity(drawing.line).unwrap()).is_some(), "{what}");
                let read_parts = parts(read.get_entity(own).unwrap());
                assert_eq!(read_parts.len(), last + 1, "{what}");
                if matches!(kind, Polyface | Reference) {
                    assert_eq!(read_parts[part], drawing.line, "{what}");
                    assert_eq!(
                        issues(&read, AuditIssueCode::DuplicateHandle, Some(drawing.line)).len(), 1, "{what}"
                    );
                }
            }
        }
    }
}
