//! A drawing with one of each entity that is stored as a row of records: a 2D
//! and a 3D polyline, a polygon mesh, a polyface mesh and a block reference
//! with attributes. Every record of a row states what the library does not
//! write by itself, so a record that is made anew has other bytes.

#![allow(dead_code, reason = "each test file uses a part of it")]

#[path = "record_bits.rs"]
pub mod record_bits;

use crate::dwg_records::{bits, framed, read, read_without_bytes, section, with_records, write, Reading, Records};
use acadrust::entities::{
    AttributeEntity, EntityCommon, Insert, PolyfaceFace, PolyfaceMesh, PolyfaceVertex, PolygonMeshEntity,
    PolygonMeshVertex, Polyline2D, Polyline3D, SubentityData, Vertex2D, Vertex3DPolyline,
};
use acadrust::io::dwg::dwg_document_builder::DwgDocumentBuilder;
use acadrust::io::dwg::dwg_reference_type::DwgReferenceType::{HardOwnership, HardPointer, SoftPointer};
use acadrust::io::dwg::dwg_stream_readers::object_reader::common::{
    OBJ_ATTRIB, OBJ_INSERT, OBJ_MINSERT, OBJ_POLYLINE_2D, OBJ_POLYLINE_3D, OBJ_POLYLINE_MESH, OBJ_POLYLINE_PFACE, OBJ_SEQEND,
    OBJ_VERTEX_2D, OBJ_VERTEX_3D, OBJ_VERTEX_MESH, OBJ_VERTEX_PFACE, OBJ_VERTEX_PFACE_FACE,
};
use acadrust::io::dwg::dwg_stream_readers::object_reader::DwgObjectReader;
use acadrust::io::dwg::dwg_stream_writers::DwgMergedWriter;
use acadrust::io::dwg::DwgVersion;
use acadrust::objects::{BookColor, Dictionary, Material, ObjectType, PlaceHolder, VisualStyle, XRecord};
use acadrust::tables::{AppId, BlockRecord, Layer, LineType, TextStyle};
use acadrust::types::{Color, LineWeight, Vector3};
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};
use record_bits::{bytes_without_index, Common, Record, StoredColor};

/// An entity and the records behind it: its corners, faces or attributes and
/// its end marker, by their handles.
pub struct Sequence {
    pub what: &'static str,
    pub owner: u64,
    pub parts: &'static [u64],
    pub end: u64,
}

impl Sequence {
    pub fn records(&self) -> impl Iterator<Item = u64> + '_ {
        std::iter::once(self.owner).chain(self.parts.iter().copied()).chain([self.end])
    }
}

pub const POLYLINE: u64 = 0x53110;
pub const CORNERS: [u64; 3] = [0x53220, 0x53330, 0x53440];
pub const POLYLINE_3D: u64 = 0x54110;
pub const CORNERS_3D: [u64; 3] = [0x54220, 0x54330, 0x54440];
pub const MESH: u64 = 0x55110;
pub const MESH_CORNERS: [u64; 4] = [0x55220, 0x55330, 0x55440, 0x55550];
pub const FACES: u64 = 0x56110;
pub const FACES_PARTS: [u64; 6] = [0x56220, 0x56330, 0x56440, 0x56550, 0x56660, 0x56770];
pub const REFERENCE: u64 = 0x57110;
pub const ATTRIBUTES: [u64; 3] = [0x57220, 0x57330, 0x57440];

pub static SEQUENCES: [Sequence; 5] = [
    Sequence { what: "2D polyline", owner: POLYLINE, parts: &CORNERS, end: 0x53990 },
    Sequence { what: "3D polyline", owner: POLYLINE_3D, parts: &CORNERS_3D, end: 0x54990 },
    Sequence { what: "polygon mesh", owner: MESH, parts: &MESH_CORNERS, end: 0x55990 },
    Sequence { what: "polyface mesh", owner: FACES, parts: &FACES_PARTS, end: 0x56990 },
    Sequence { what: "block reference", owner: REFERENCE, parts: &ATTRIBUTES, end: 0x57990 },
];

pub fn sequence(owner: u64) -> &'static Sequence {
    SEQUENCES.iter().find(|sequence| sequence.owner == owner).expect("owner")
}

/// What only the parts of a sequence name, and what is there to be given to
/// one instead.
pub const PART_LAYER: u64 = 0x60110;
pub const PART_LINE_TYPE: u64 = 0x60120;
pub const MATERIAL: u64 = 0x60130;
pub const PLOT_STYLE: u64 = 0x60140;
pub const VISUAL_STYLES: [u64; 3] = [0x60150, 0x60160, 0x60170];
pub const BOOK_COLOR: u64 = 0x60180;
pub const REACTOR: u64 = 0x60190;
pub const APPLICATION: u64 = 0x601a0;
pub const OTHER_REACTOR: u64 = 0x601b0;
pub const OTHER_DICTIONARY: u64 = 0x601c0;
/// A layer that nothing names, but for the data in [`source_with_layer_data`].
pub const DATA_LAYER: u64 = 0x601d0;
/// Numbers that name nothing in the source.
pub const NOBODY: u64 = 0x5fff1;
pub const NO_DICTIONARY: u64 = 0x5fff3;

pub const OWNER_LAYER: &str = "Owner";
pub const PART_LAYER_NAME: &str = "Part";
pub const DATA_LAYER_NAME: &str = "Named in data";
pub const OTHER_LAYER: &str = "Other";
pub const PART_LINE_TYPE_NAME: &str = "Part line";
pub const OTHER_LINE_TYPE: &str = "Other line";
pub const APPLICATION_NAME: &str = "PART_DATA";
pub const OTHER_APPLICATION: &str = "OTHER_DATA";

/// The extension dictionary of a record that has one.
pub const fn dictionary_of(record: u64) -> u64 {
    record + 1
}

/// Which of the three kinds of stored values a record has, see [`stated`].
/// Every kind of end marker's owner differs from its neighbour in the list.
fn variant(record: u64) -> usize {
    let ends = SEQUENCES.iter().zip([0, 2, 1, 0, 2]);
    let end = ends.into_iter().find_map(|(sequence, variant)| (sequence.end == record).then_some(variant));
    let part = || SEQUENCES.iter().find_map(|sequence| sequence.parts.iter().position(|part| *part == record));
    end.or_else(part).map_or(0, |nth| nth % 3)
}

fn has_dictionary(record: u64) -> bool {
    variant(record) == 2
}

fn place(record: u64) -> Vector3 {
    // Every corner has a place of its own.
    let n = (record >> 4 & 0xf) as f64;
    Vector3::new(if n == 2.0 { 0.0 } else { n }, n * n / 4.0, 0.0)
}

fn given(common: &mut EntityCommon, handle: u64) {
    common.handle = Handle::new(handle);
    if has_dictionary(handle) {
        common.xdictionary_handle = Some(Handle::new(dictionary_of(handle)));
    }
}

fn given_data(handle: u64) -> Option<Box<SubentityData>> {
    has_dictionary(handle).then(|| {
        Box::new(SubentityData {
            xdictionary_handle: Some(Handle::new(dictionary_of(handle))),
            ..SubentityData::default()
        })
    })
}

/// The drawing as the library makes it, before its rows are encoded anew.
fn plain(version: DxfVersion, closed: bool) -> CadDocument {
    let mut doc = CadDocument::with_version(version);
    // Objects and table records that are put in with a handle of their own are
    // not counted. The document gives out its handles above all of these.
    doc.header.handle_seed = 0x80000;
    let layers = [
        (OWNER_LAYER, None),
        (OTHER_LAYER, None),
        (PART_LAYER_NAME, Some(PART_LAYER)),
        (DATA_LAYER_NAME, Some(DATA_LAYER)),
    ];
    for (name, handle) in layers {
        let mut layer = Layer::new(name);
        layer.handle = handle.map_or_else(|| doc.allocate_handle(), Handle::new);
        doc.layers.add(layer).unwrap();
    }
    for (name, handle) in [("Owner line", None), (OTHER_LINE_TYPE, None), (PART_LINE_TYPE_NAME, Some(PART_LINE_TYPE))] {
        let mut line_type = LineType::new(name);
        line_type.handle = handle.map_or_else(|| doc.allocate_handle(), Handle::new);
        doc.line_types.add(line_type).unwrap();
    }
    for (name, handle) in [(APPLICATION_NAME, Some(APPLICATION)), (OTHER_APPLICATION, None)] {
        let mut application = AppId::new(name);
        application.handle = handle.map_or_else(|| doc.allocate_handle(), Handle::new);
        doc.app_ids.add(application).unwrap();
    }
    let mut style = TextStyle::new("Other style");
    style.handle = doc.allocate_handle();
    doc.text_styles.add(style).unwrap();
    for name in ["Tagged", "Other block"] {
        let mut block = BlockRecord::new(name);
        block.handle = doc.allocate_handle();
        block.block_entity_handle = doc.allocate_handle();
        block.block_end_handle = doc.allocate_handle();
        doc.block_records.add(block).unwrap();
    }
    add_objects(&mut doc);

    let owner = |common: &mut EntityCommon, handle: u64| {
        common.handle = Handle::new(handle);
        common.layer = OWNER_LAYER.into();
        common.linetype = "Owner line".into();
    };
    let [first, second, third, fourth, last] = &SEQUENCES;

    let mut polyline = Polyline2D::new();
    owner(&mut polyline.common, first.owner);
    polyline.flags.set_closed(closed);
    (polyline.elevation, polyline.thickness) = (1.5, 0.75);
    polyline.vertices = CORNERS
        .map(|handle| {
            let mut corner = Vertex2D::new(place(handle));
            corner.handle = Handle::new(handle);
            corner.subentity = given_data(handle);
            corner
        })
        .into();
    polyline.seqend_handle = Some(Handle::new(first.end));
    polyline.seqend_data = given_data(first.end);
    doc.add_entity(EntityType::Polyline2D(Box::new(polyline))).unwrap();

    let mut polyline = Polyline3D::new();
    owner(&mut polyline.common, second.owner);
    polyline.flags.closed = closed;
    polyline.vertices = CORNERS_3D
        .map(|handle| {
            let mut corner = Vertex3DPolyline::new(place(handle));
            corner.handle = Handle::new(handle);
            corner.subentity = given_data(handle);
            corner
        })
        .into();
    polyline.seqend_handle = Some(Handle::new(second.end));
    polyline.seqend_data = given_data(second.end);
    doc.add_entity(EntityType::Polyline3D(Box::new(polyline))).unwrap();

    let mut mesh = PolygonMeshEntity::new();
    owner(&mut mesh.common, third.owner);
    (mesh.m_vertex_count, mesh.n_vertex_count) = (2, 2);
    mesh.vertices = MESH_CORNERS
        .map(|handle| {
            let mut corner = PolygonMeshVertex::at(place(handle));
            given(&mut corner.common, handle);
            corner
        })
        .into();
    mesh.seqend_handle = Some(Handle::new(third.end));
    mesh.seqend_data = given_data(third.end);
    doc.add_entity(EntityType::PolygonMesh(mesh)).unwrap();

    let mut faces = PolyfaceMesh::new();
    owner(&mut faces.common, fourth.owner);
    for handle in &FACES_PARTS[..3] {
        let mut corner = PolyfaceVertex::new(place(*handle));
        given(&mut corner.common, *handle);
        faces.add_vertex(corner);
    }
    for handle in &FACES_PARTS[3..] {
        let mut face = PolyfaceFace::triangle(1, 2, 3);
        given(&mut face.common, *handle);
        faces.add_face(face);
    }
    faces.seqend_handle = Some(Handle::new(fourth.end));
    faces.seqend_data = given_data(fourth.end);
    doc.add_entity(EntityType::PolyfaceMesh(Box::new(faces))).unwrap();

    let mut reference = Insert::new("Tagged", Vector3::new(3.0, 4.0, 0.0));
    owner(&mut reference.common, last.owner);
    for handle in ATTRIBUTES {
        let mut attribute = AttributeEntity::simple(format!("TAG{handle:X}"), format!("text {handle:X}"));
        given(&mut attribute.common, handle);
        attribute.insertion_point = place(handle);
        reference.attributes.push(attribute);
    }
    reference.seqend_handle = Some(Handle::new(last.end));
    reference.seqend_data = given_data(last.end);
    doc.add_entity(EntityType::Insert(Box::new(reference))).unwrap();
    doc
}

/// What the records of a row name, in a dictionary of its own.
fn add_objects(doc: &mut CadDocument) {
    let holder = doc.ensure_subdictionary("PART_OBJECTS");
    let mut objects = Vec::new();
    let named = |name: &str, handle: u64| {
        let mut record = XRecord::named(name);
        record.handle = Handle::new(handle);
        record.owner = holder;
        ObjectType::XRecord(record)
    };
    objects.push(("REACTOR", REACTOR, named("REACTOR", REACTOR)));
    objects.push(("OTHER_REACTOR", OTHER_REACTOR, named("OTHER_REACTOR", OTHER_REACTOR)));
    let mut style = PlaceHolder::new();
    style.handle = Handle::new(PLOT_STYLE);
    style.owner = holder;
    objects.push(("PLOT_STYLE", PLOT_STYLE, ObjectType::PlaceHolder(style)));
    let mut color = BookColor::new();
    color.handle = Handle::new(BOOK_COLOR);
    color.owner = holder;
    color.color = Color::Rgb { r: 10, g: 20, b: 30 };
    color.book_name = "Book".into();
    color.color_name = "Page".into();
    objects.push(("BOOK_COLOR", BOOK_COLOR, ObjectType::BookColor(color)));
    if doc.version >= DxfVersion::AC1021 {
        let mut material = Material::new();
        material.name = "Part".into();
        material.handle = Handle::new(MATERIAL);
        material.owner = holder;
        objects.push(("MATERIAL", MATERIAL, ObjectType::Material(Box::new(material))));
    }
    if doc.version >= DxfVersion::AC1024 {
        for (name, handle) in ["FULL", "FACE", "EDGE"].into_iter().zip(VISUAL_STYLES) {
            let mut style = VisualStyle::new();
            style.description = name.into();
            style.handle = Handle::new(handle);
            style.owner = holder;
            objects.push((name, handle, ObjectType::VisualStyle(style)));
        }
    }
    for (name, handle, object) in objects {
        let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&holder) else { panic!("dictionary") };
        entries.add_entry(name, Handle::new(handle));
        doc.objects.insert(Handle::new(handle), object);
    }
    let owned = SEQUENCES
        .iter()
        .flat_map(|sequence| sequence.records().collect::<Vec<_>>())
        .filter(|record| has_dictionary(*record))
        .map(|record| (record, dictionary_of(record)));
    for (owner, handle) in owned.chain([(holder.value(), OTHER_DICTIONARY)]) {
        let mut dictionary = Dictionary::new();
        dictionary.handle = Handle::new(handle);
        dictionary.owner = Handle::new(owner);
        dictionary.hard_owner = true;
        let mut entry = XRecord::named("ENTRY");
        entry.handle = Handle::new(handle + 1);
        entry.owner = Handle::new(handle);
        dictionary.add_entry("ENTRY", entry.handle);
        doc.objects.insert(entry.handle, ObjectType::XRecord(entry));
        doc.objects.insert(Handle::new(handle), ObjectType::Dictionary(dictionary));
    }
    if let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&holder) {
        entries.add_entry("OTHER_DICTIONARY", Handle::new(OTHER_DICTIONARY));
    }
}

// ── The encoding ────────────────────────────────────────────────────────────

/// A colour as a record states it.
#[derive(Clone, Copy)]
enum Paint {
    Index(u16),
    /// A true colour with the number that a program put beside it, and a
    /// transparency.
    True { rgb: u32, beside: u16, alpha: u32 },
    Book(u64),
}

/// The common data of a record, value by value as it is stored.
struct Stated {
    graphics: Option<&'static [u8]>,
    /// The data of the application, block by block.
    blocks: Vec<Vec<u8>>,
    /// The owner as a distance from the record, and not written out.
    relative_owner: bool,
    reactors: Vec<u64>,
    dictionary: Option<u64>,
    in_store: bool,
    color: Paint,
    scale: f64,
    layer: u64,
    line_type: (u8, u64),
    material: (u8, u64),
    shadow: u8,
    plot_style: (u8, u64),
    visual: bool,
    invisibility: i16,
    weight: u8,
    filled_with_zeros: bool,
}

/// The values of the drawings in which the library lost them, spread over
/// three records: a row has each of them at least once.
fn stated(record: u64, second_block: bool) -> Stated {
    let plain = Stated {
        graphics: None,
        blocks: Vec::new(),
        relative_owner: false,
        reactors: Vec::new(),
        dictionary: None,
        in_store: false,
        color: Paint::Index(256),
        scale: 1.0,
        layer: PART_LAYER,
        line_type: (0, 0),
        material: (0, 0),
        shadow: 0,
        plot_style: (0, 0),
        visual: false,
        invisibility: 0,
        weight: 29,
        filled_with_zeros: false,
    };
    match variant(record) {
        0 => Stated {
            graphics: Some(&[7, 6, 5, 4, 3, 2, 1]),
            color: Paint::True { rgb: 0x0040_80c0, beside: 251, alpha: 0x0200_0060 },
            scale: 0.25,
            line_type: (3, PART_LINE_TYPE),
            material: (3, MATERIAL),
            shadow: 1,
            plot_style: (3, PLOT_STYLE),
            visual: true,
            invisibility: 2,
            weight: 7,
            ..plain
        },
        1 => {
            // A number of the application; the second block has another.
            let mut blocks = vec![vec![70, 7, 0]];
            if second_block {
                blocks.push(vec![70, 9, 0]);
            }
            Stated {
                blocks,
                relative_owner: true,
                reactors: vec![REACTOR, NOBODY, 0],
                dictionary: Some(NO_DICTIONARY),
                color: Paint::Book(BOOK_COLOR),
                line_type: (2, 0),
                plot_style: (3, 0),
                invisibility: 10,
                weight: 28,
                filled_with_zeros: true,
                ..plain
            }
        }
        _ => Stated {
            relative_owner: true,
            reactors: vec![REACTOR],
            dictionary: Some(dictionary_of(record)),
            in_store: true,
            color: Paint::Index(3),
            line_type: (1, 0),
            invisibility: 4,
            weight: 25,
            ..plain
        },
    }
}

/// A number in its long form, also where a shorter one says the same.
fn long_double(w: &mut DwgMergedWriter, value: f64) {
    w.write_2bits(0);
    w.write_raw_double(value);
}

/// The record's own data where these tests state it by themselves.
fn own_data(kind: i16, nth: usize, record: u64, version: DxfVersion, w: &mut DwgMergedWriter) -> bool {
    let at = place(record);
    match kind {
        OBJ_VERTEX_2D => {
            w.write_byte(0);
            if nth == 0 {
                // Minus zero, a one in the long form, and two equal widths
                // that are stored one by one.
                long_double(w, -0.0);
                long_double(w, 1.0);
                w.write_bit_double(at.z);
                w.write_bit_double(0.25);
                w.write_bit_double(0.25);
            } else {
                w.write_3bit_double(at);
                w.write_bit_double(0.5);
                w.write_bit_double(0.75);
            }
            w.write_bit_double(if nth == 1 { 0.5 } else { 0.0 });
            if version >= DxfVersion::AC1024 {
                w.write_bit_long(nth as i32 + 11);
            }
            if nth == 2 { long_double(w, 0.0) } else { w.write_bit_double(1.25) }
        }
        OBJ_VERTEX_3D | OBJ_VERTEX_MESH | OBJ_VERTEX_PFACE => {
            w.write_byte(match kind {
                OBJ_VERTEX_3D => 32,
                OBJ_VERTEX_MESH => 64,
                _ => 192,
            });
            if nth == 0 {
                long_double(w, -0.0);
                long_double(w, 1.0);
                w.write_bit_double(at.z);
            } else {
                w.write_3bit_double(at);
            }
        }
        OBJ_VERTEX_PFACE_FACE => {
            for index in [1, 2, 3] {
                w.write_bit_short(index);
            }
            w.write_2bits(0);
            w.write_raw_short(0);
        }
        OBJ_SEQEND => {}
        _ => return false,
    }
    true
}

/// A record of the plain drawing, encoded anew with other common data.
fn encoded(records: &Records, handle: u64, owner: u64, nth: usize, stated: &Stated, lists: &[u64]) -> Vec<u8> {
    let version = records.version;
    let kind = records.kind(handle);
    let encode = |pad: Option<(u8, u32)>| {
        let (common, mut frame) = records.drawn(handle);
        let mut w = DwgMergedWriter::new(DwgVersion::from_dxf_version(version).unwrap(), version);
        w.write_object_type(kind);
        if version < DxfVersion::AC1024 {
            w.save_position_for_size();
        }
        w.main_mut().write_handle_undefined(handle);
        for block in &stated.blocks {
            w.write_bit_short(block.len() as i16);
            w.write_main_handle(HardPointer, APPLICATION);
            w.write_bytes(block);
        }
        w.write_bit_short(0);
        w.write_bit(stated.graphics.is_some());
        if let Some(graphics) = stated.graphics {
            if version >= DxfVersion::AC1024 {
                w.write_bit_long_long(graphics.len() as i64);
            } else {
                w.write_raw_long(graphics.len() as i32);
            }
            w.write_bytes(graphics);
        }
        w.write_2bits(if owner == 0 { common.entity_mode } else { 0 });
        if owner != 0 {
            if stated.relative_owner { w.write_handle_relative(handle, owner) } else { w.write_handle(SoftPointer, owner) }
        }
        w.write_bit_long(stated.reactors.len() as i32);
        for reactor in &stated.reactors {
            w.write_handle(SoftPointer, *reactor);
        }
        w.write_bit(stated.dictionary.is_none());
        if let Some(dictionary) = stated.dictionary {
            w.write_handle(HardOwnership, dictionary);
        }
        if version >= DxfVersion::AC1027 {
            w.write_bit(stated.in_store);
        }
        match stated.color {
            Paint::Index(index) => w.write_bit_short(index as i16),
            Paint::True { rgb, beside, alpha } => {
                w.write_bit_short((0x8000 | 0x2000 | beside) as i16);
                w.write_bit_long((0xc200_0000 | rgb) as i32);
                w.write_bit_long(alpha as i32);
            }
            Paint::Book(book) => {
                w.write_bit_short((0xc000_u16 | 7) as i16);
                w.write_handle(HardPointer, book);
            }
        }
        w.write_bit_double(stated.scale);
        w.write_handle(HardPointer, stated.layer);
        w.write_2bits(stated.line_type.0);
        if stated.line_type.0 == 3 {
            w.write_handle(HardPointer, stated.line_type.1);
        }
        if version >= DxfVersion::AC1021 {
            w.write_2bits(stated.material.0);
            if stated.material.0 == 3 {
                w.write_handle(HardPointer, stated.material.1);
            }
            w.write_byte(stated.shadow);
        }
        w.write_2bits(stated.plot_style.0);
        if stated.plot_style.0 == 3 {
            w.write_handle(HardPointer, stated.plot_style.1);
        }
        if version >= DxfVersion::AC1024 {
            for style in VISUAL_STYLES {
                w.write_bit(stated.visual);
                if stated.visual {
                    w.write_handle(HardPointer, style);
                }
            }
        }
        w.write_bit_short(stated.invisibility);
        w.write_byte(stated.weight);
        if !own_data(kind, nth, handle, version, &mut w) {
            // As the library wrote it, up to where the references begin. From
            // AC1021 on a bit before them says whether the text of the record
            // follows its data, and how long it is.
            let bytes = frame.raw_merged_data();
            let begin = usize::try_from(frame.position_in_bits()).unwrap();
            let mut end = usize::try_from(frame.handle_start()).unwrap();
            let mut text = end..end;
            if version >= DxfVersion::AC1021 {
                end -= 1;
                text = end..end;
                if bits(&bytes, end, 1) == 1 {
                    let length = bits(&bytes, end - 16, 8) | bits(&bytes, end - 8, 8) << 8;
                    text = end - 16 - usize::try_from(length).unwrap()..end - 16;
                    end = text.start;
                }
            }
            (begin..end).for_each(|at| w.write_bit(bits(&bytes, at, 1) == 1));
            text.for_each(|at| w.write_text_bit(bits(&bytes, at, 1) == 1));
            if kind == OBJ_ATTRIB || kind == OBJ_INSERT {
                // The style of the text, or the block.
                w.write_handle(HardPointer, frame.read_handle());
            }
        }
        for owned in lists {
            w.write_handle(HardOwnership, *owned);
        }
        w.set_final_pad(pad);
        let bytes = w.merge();
        let references = bytes.len() as i64 * 8 - w.handle_start_bits();
        framed(version, &bytes, references)
    };
    let filled_with_ones = encode(None);
    if stated.filled_with_zeros {
        // The fill is taken only where it has the width of the last byte.
        let with_zeros = (1..8).map(|width| encode(Some((0, width)))).find(|bytes| *bytes != filled_with_ones);
        return with_zeros.unwrap_or(filled_with_ones);
    }
    filled_with_ones
}

/// The drawing in one format: its polylines open or closed. With `twice` a
/// record of each row has two blocks of data of one application, which the
/// library folds into one when it makes the record anew.
pub fn source_of(version: DxfVersion, closed: bool, twice: bool) -> Vec<u8> {
    source_listing(version, closed, twice, |sequence| sequence.parts.to_vec())
}

/// The same with the parts that `listed` gives in each owner's own list, as
/// many as it has.
pub fn source_listing(
    version: DxfVersion,
    closed: bool,
    twice: bool,
    listed: impl Fn(&Sequence) -> Vec<u64>,
) -> Vec<u8> {
    made(version, closed, twice, false, listed)
}

/// The same with a part in each row whose extended data names a layer: the
/// kind 3, and the number of the layer in eight bytes.
pub fn source_with_layer_data(version: DxfVersion) -> Vec<u8> {
    made(version, false, false, true, |sequence| sequence.parts.to_vec())
}

fn made(
    version: DxfVersion,
    closed: bool,
    twice: bool,
    layer_data: bool,
    listed: impl Fn(&Sequence) -> Vec<u64>,
) -> Vec<u8> {
    let made = write(&plain(version, closed));
    let records = Records::of(&made);
    let mut replaced = Vec::new();
    for sequence in &SEQUENCES {
        let mut lists = listed(sequence);
        assert_eq!(lists.len(), sequence.parts.len(), "the owner states how many it lists");
        lists.push(sequence.end);
        // The owner: a true colour with a number beside it, and the number 28
        // for its line weight. What an owner's parts state beside these is in
        // the owner's own fields and comes back today.
        let common = records.common(sequence.owner);
        let owner = Stated {
            graphics: None,
            color: Paint::True { rgb: 0x0011_2233, beside: 17, alpha: 0x0200_0080 },
            scale: 0.5,
            layer: common.layer_handle,
            line_type: (3, common.linetype_handle),
            material: (0, 0),
            shadow: 0,
            plot_style: (0, 0),
            visual: false,
            invisibility: 2,
            weight: 28,
            ..stated(sequence.owner, false)
        };
        replaced.push((sequence.owner, encoded(&records, sequence.owner, 0, 0, &owner, &lists)));
        for (nth, handle) in sequence.parts.iter().chain([&sequence.end]).enumerate() {
            let mut common = stated(*handle, twice);
            if layer_data && nth == 0 {
                common.blocks.push([&[3][..], &DATA_LAYER.to_be_bytes()].concat());
            }
            replaced.push((*handle, encoded(&records, *handle, sequence.owner, nth, &common, &[])));
        }
    }
    let file = with_records(&made, &replaced);
    let held = Records::of(&file);
    for (handle, record) in &replaced {
        assert!(held.bytes(*handle) == record, "{version:?}: {handle:X} is in the source");
    }
    file
}

pub fn source(version: DxfVersion) -> Vec<u8> {
    source_of(version, false, false)
}

pub fn kind_of(sequence: &Sequence) -> i16 {
    match sequence.owner {
        POLYLINE => OBJ_POLYLINE_2D,
        POLYLINE_3D => OBJ_POLYLINE_3D,
        MESH => OBJ_POLYLINE_MESH,
        FACES => OBJ_POLYLINE_PFACE,
        _ => OBJ_INSERT,
    }
}

// ── The same drawing with other common values ───────────────────────────────

/// The drawing with other common values in the records of its rows: `change`
/// gets each record's handle, the common values of its owner, or its own for
/// an owner, and those that it is to state.
pub fn source_with(version: DxfVersion, change: impl Fn(u64, &Common, &mut Common)) -> Vec<u8> {
    let file = source(version);
    let records = Records::of(&file);
    let mut replaced = Vec::new();
    for sequence in &SEQUENCES {
        let owner = Record::of(&records, sequence.owner).common;
        for handle in sequence.records() {
            let mut record = Record::of(&records, handle);
            change(handle, &owner, &mut record.common);
            replaced.push((handle, record));
        }
    }
    let encoded: Vec<_> = replaced.iter().map(|(handle, record)| (*handle, record.encoded())).collect();
    let file = with_records(&file, &encoded);
    let held = Records::of(&file);
    for (handle, record) in &replaced {
        assert_eq!(Record::of(&held, *handle), *record, "{version:?}: {handle:X} is in the source");
    }
    file
}

/// A true colour's 32 bits with this byte for its kind. Of the kind `C3` the
/// lowest byte is an index.
pub const fn long_of_kind(kind: u8, rgb: u32) -> u32 {
    (kind as u32) << 24 | if kind == 0xc3 { 5 } else { rgb }
}

/// The drawing with this byte for the kind of every true colour. The library
/// itself writes `C2` for a true colour, and an index without these bits.
pub fn source_of_kind(version: DxfVersion, kind: u8) -> Vec<u8> {
    source_with(version, |_, _, common| {
        common.color.long = common.color.long.map(|long| long_of_kind(kind, long & 0x00ff_ffff));
    })
}

// ── What a changed row is to state ──────────────────────────────────────────

/// The records of a row that have no common values which a caller can reach:
/// the corners of a 2D and a 3D polyline, and the end marker of every owner.
pub fn folded(sequence: &Sequence) -> Vec<u64> {
    let corners = matches!(sequence.owner, POLYLINE | POLYLINE_3D);
    sequence.parts.iter().copied().filter(|_| corners).chain([sequence.end]).collect()
}

/// The others: the owner, and a mesh's corners and faces or a reference's
/// attributes. All their common values but three numbers are in fields.
pub fn unfolded(sequence: &Sequence) -> Vec<u64> {
    let folded = folded(sequence);
    sequence.records().filter(|record| !folded.contains(record)).collect()
}

/// A number that no longer leads to what it led to when the drawing was read.
#[derive(Clone, Copy)]
pub struct Gone {
    number: u64,
    /// The number that a repair gave the object since.
    now: Option<u64>,
}

impl Gone {
    /// The number of something that was taken out, or that named nothing and
    /// is given to something new.
    pub const fn out(number: u64) -> Self {
        Self { number, now: None }
    }

    pub const fn moved(number: u64, now: u64) -> Self {
        Self { number, now: Some(now) }
    }

    /// What stands in a field that named it: the object's new number, or
    /// nothing.
    fn in_field(self, named: (u8, u64), otherwise: (u8, u64)) -> (u8, u64) {
        if named == (3, self.number) { self.now.map_or(otherwise, |now| (3, now)) } else { named }
    }
}

/// A drawing three times: as it was read, saved after a change, and saved
/// after the same change where no stored record could be used.
pub struct Saved<'s> {
    pub before: &'s Records,
    pub anew: Records,
    pub written: Records,
}

impl<'s> Saved<'s> {
    /// `file` read, changed by `act` and saved, with its stored bytes and
    /// without them.
    pub fn after(file: &[u8], before: &'s Records, reading: Reading, act: impl Fn(&mut CadDocument)) -> Self {
        Self::of(before, |without| {
            let mut doc = read_either(file, reading, without);
            act(&mut doc);
            doc
        })
    }

    /// The same with the changed drawing from `change`, which is told whether
    /// to read without the bytes.
    pub fn of(before: &'s Records, change: impl Fn(bool) -> CadDocument) -> Self {
        let [anew, written] = [true, false].map(|without| Records::of(&write(&change(without))));
        Self { before, anew, written }
    }

    /// What of these folded records is otherwise than it is to be. The values
    /// that a caller can reach are to be as he left them, and the record's own
    /// data with them. Every other value is to be the source's, but for what
    /// `change` says.
    pub fn wrong_folded(&self, what: &str, records: &[u64], change: impl Fn(u64, &mut Common)) -> Vec<String> {
        self.wrong(what, records, |record, anew, stored| {
            let mut wanted = Common {
                data: anew.data.clone(),
                // It would show the row as it was.
                picture: None,
                mode: anew.mode,
                owner: anew.owner,
                reactors: anew.reactors.clone(),
                dictionary: anew.dictionary,
                in_store: anew.in_store,
                ..stored.clone()
            };
            change(record, &mut wanted);
            wanted
        })
    }

    /// The same of records with all their values but the three numbers in
    /// fields, of which nobody changed the colour, the visibility or the line
    /// weight.
    pub fn wrong_numbers(&self, what: &str, records: &[u64]) -> Vec<String> {
        self.wrong(what, records, |_, anew, stored| anew.with_numbers_of(stored))
    }

    /// What of the row at `owner` is otherwise than a changed row is to be. Its
    /// owner lists what it lists in a save that knows no stored bytes, and each
    /// record has the data of its own that it has there. A record that is new is
    /// that save's as a whole. Any other states the source's common values, but
    /// for what the caller's fields say, what follows its owner, and what names
    /// a number that is `gone`. A field that named it has the object's new
    /// number, if a repair gave it one; else nothing is named there. A value
    /// that no field holds names nothing in either case.
    pub fn wrong_row(&self, what: &str, owner: u64, gone: Option<Gone>) -> Vec<String> {
        self.wrong_row_with(what, owner, gone, false)
    }

    /// The same of a row that nobody changed, where a record that the source
    /// has not under its number is a part that the save itself gave another
    /// one. Nobody chose its colour: it states 0 beside a true one, where the
    /// save that knows no stored bytes states the nearest index. All its other
    /// bits are that save's.
    pub fn wrong_renumbered_row(&self, what: &str, owner: u64) -> Vec<String> {
        self.wrong_row_with(what, owner, None, true)
    }

    fn wrong_row_with(&self, what: &str, owner: u64, gone: Option<Gone>, is_renumbered: bool) -> Vec<String> {
        let is_gone = |number: u64| gone.is_some_and(|gone| gone.number == number);
        let listed = |records: &Records| records.holds(owner).then(|| Record::of(records, owner).own_targets());
        let (has, wanted) = (listed(&self.written), listed(&self.anew));
        if has != wanted {
            return vec![format!("{what}: {owner:X} names {has:X?} and not {wanted:X?}")];
        }
        let is_part_of_row = |record: &u64| {
            self.anew.holds(*record)
                && is_part(self.anew.kind(*record))
                && Record::of(&self.anew, *record).common.owner == owner
        };
        let parts = wanted.into_iter().flatten().filter(is_part_of_row);
        let mut wrong = Vec::new();
        for record in std::iter::once(owner).chain(parts) {
            let kind = self.anew.kind(record);
            if !self.is_of_source(record, owner) {
                if is_renumbered {
                    let (has, index) = bytes_without_index(&self.written, record);
                    let is_as_anew = has == bytes_without_index(&self.anew, record).0;
                    if !is_as_anew || index != 0 {
                        wrong.push(format!("{what}: {record:X}, as made anew {is_as_anew}, has {index} beside its colour"));
                    }
                } else if self.written.bytes(record) != self.anew.bytes(record) {
                    wrong.push(format!("{what}: {record:X} is not as a new one"));
                }
                continue;
            }
            wrong.extend(self.wrong(what, &[record], |_, anew, stored| {
                let mut wanted = if matches!(kind, OBJ_VERTEX_2D | OBJ_VERTEX_3D | OBJ_SEQEND) {
                    self.folded_values(owner, kind, anew, stored, &is_gone)
                } else {
                    let wanted = with_kept_numbers(anew, stored);
                    match gone {
                        Some(gone) => self.without(gone, owner, kind, wanted, stored),
                        None => wanted,
                    }
                };
                wanted.reactors.retain(|reactor| !is_gone(*reactor));
                wanted.dictionary = wanted.dictionary.filter(|dictionary| !is_gone(*dictionary));
                wanted
            }));
        }
        wrong
    }

    /// `wanted` where its fields named what is gone. A corner of a polygon mesh
    /// whose line type is gone has its mesh's, any other record the layer's.
    fn without(&self, gone: Gone, owner: u64, kind: i16, mut wanted: Common, stored: &Common) -> Common {
        if stored.line_type == (3, gone.number) {
            let is_corner = kind == OBJ_VERTEX_MESH;
            let otherwise = if is_corner { Record::of(&self.anew, owner).common.line_type } else { (0, 0) };
            wanted.line_type = gone.in_field(stored.line_type, otherwise);
        }
        if stored.material == (3, gone.number) {
            wanted.material = gone.in_field(stored.material, (0, 0));
        }
        if stored.plot_style == (3, gone.number) {
            wanted.plot_style = gone.in_field(stored.plot_style, (0, 0));
        }
        for (style, named) in wanted.visual_styles.iter_mut().zip(stored.visual_styles) {
            if named == Some(gone.number) {
                *style = gone.now;
            }
        }
        if stored.color.book == Some(gone.number) {
            if gone.now.is_some() {
                wanted.color.book = gone.now;
            } else if kind == OBJ_ATTRIB {
                // An entity has the book's name beside the colour, and the save
                // makes the book's object again under a new number.
                let again = wanted.color.book.expect("the save makes the book again");
                assert!(again != gone.number && !self.before.holds(again), "{again:X} is the number of a new object");
            } else {
                // The index that the record has beside its book.
                wanted.color = StoredColor::index(stored.color.word & 0x1fff);
            }
        }
        wanted
    }

    /// Whether the record was in the source as the same part of this owner. A
    /// block reference that is one in rows and columns now is still the same.
    fn is_of_source(&self, record: u64, owner: u64) -> bool {
        if !self.before.holds(record) {
            return false;
        }
        let kinds = [self.before, &self.anew].map(|records| records.kind(record));
        if record == owner {
            return kinds[0] == kinds[1] || kinds == [OBJ_INSERT, OBJ_MINSERT];
        }
        kinds[0] == kinds[1] && Record::of(self.before, record).common.owner == owner
    }

    /// What a corner or an end marker is to state whose values no field holds.
    fn folded_values(
        &self,
        owner: u64,
        kind: i16,
        anew: &Common,
        stored: &Common,
        is_gone: &impl Fn(u64) -> bool,
    ) -> Common {
        let before = Record::of(self.before, owner).common;
        let now = Record::of(&self.anew, owner).common;
        let mut wanted = Common {
            data: anew.data.clone(),
            picture: None,
            mode: anew.mode,
            owner,
            reactors: anew.reactors.clone(),
            dictionary: anew.dictionary,
            in_store: anew.in_store,
            ..stored.clone()
        };
        if kind == OBJ_VERTEX_3D {
            // Its layer is in a field.
            wanted.layer = anew.layer;
        } else if stored.layer == before.layer || is_gone(stored.layer) {
            wanted.layer = now.layer;
        }
        if stored.color == before.color && !is_same_color(now.color, before.color) {
            wanted.color = now.color;
        }
        if stored.color.book.is_some_and(is_gone) {
            // The index that the record has beside its book.
            wanted.color = StoredColor::index(stored.color.word & 0x1fff);
        }
        if stored.line_type == before.line_type && stored.line_type.0 == 3 {
            wanted.line_type = now.line_type;
        } else if stored.line_type.0 == 3 && is_gone(stored.line_type.1) {
            wanted.line_type = if kind == OBJ_SEQEND { (0, 0) } else { now.line_type };
        }
        for named in [&mut wanted.material, &mut wanted.plot_style] {
            if named.0 == 3 && is_gone(named.1) {
                *named = (0, 0);
            }
        }
        for style in &mut wanted.visual_styles {
            *style = style.filter(|style| !is_gone(*style));
        }
        // The line weight of a 2D corner and of its polyline's end marker is in
        // a field.
        let is_in_field = self.anew.kind(owner) == OBJ_POLYLINE_2D;
        if is_in_field && !is_same_weight(anew.line_weight, stored.line_weight) {
            wanted.line_weight = anew.line_weight;
        }
        wanted
    }

    fn wrong(&self, what: &str, records: &[u64], wanted: impl Fn(u64, &Common, &Common) -> Common) -> Vec<String> {
        let mut wrong = Vec::new();
        for &record in records {
            if !self.written.holds(record) {
                wrong.push(format!("{what}: {record:X} is not in the file"));
                continue;
            }
            let [before, anew, written] =
                [self.before, &self.anew, &self.written].map(|records| Record::of(records, record));
            let wanted = wanted(record, &anew.common, &before.common);
            wrong.extend(
                written.common.other_than(&wanted).iter().map(|other| format!("{what}: {record:X} states {other}")),
            );
            if !written.has_own_data_of(&anew) {
                wrong.push(format!("{what}: {record:X} has other data of its own"));
            }
        }
        wrong
    }
}

fn is_part(kind: i16) -> bool {
    matches!(
        kind,
        OBJ_ATTRIB
            | OBJ_SEQEND
            | OBJ_VERTEX_2D
            | OBJ_VERTEX_3D
            | OBJ_VERTEX_MESH
            | OBJ_VERTEX_PFACE
            | OBJ_VERTEX_PFACE_FACE
    )
}

/// Whether two numbers of a line weight say the same.
fn is_same_weight(one: u8, other: u8) -> bool {
    LineWeight::from_dwg_index(one) == LineWeight::from_dwg_index(other)
}

/// Whether two colours say the same, neither by a book.
fn is_same_color(one: StoredColor, other: StoredColor) -> bool {
    let says = |color: StoredColor| match color.long {
        Some(long) if long >> 24 == 0xc3 => (false, long & 0xff),
        Some(long) => (true, long & 0x00ff_ffff),
        None => (false, u32::from(color.word & 0x1fff)),
    };
    one.book.is_none() && other.book.is_none() && says(one) == says(other)
}

/// `anew` with each of the three numbers of `stored` whose value it still has.
fn with_kept_numbers(anew: &Common, stored: &Common) -> Common {
    let mut wanted = anew.clone();
    if is_same_color(anew.color, stored.color) {
        wanted.color = stored.color;
    }
    if anew.invisibility & 1 == stored.invisibility & 1 {
        wanted.invisibility = stored.invisibility;
    }
    if is_same_weight(anew.line_weight, stored.line_weight) {
        wanted.line_weight = stored.line_weight;
    }
    wanted
}

pub fn read_either(file: &[u8], reading: Reading, without: bool) -> CadDocument {
    if without { read_without_bytes(file, reading) } else { read(file, reading) }
}

/// The common values of the record with this handle, the entity's own or one
/// of a mesh's corners, a face's or an attribute's.
pub fn common_of(entity: &mut EntityType, record: u64) -> &mut EntityCommon {
    let handle = Handle::new(record);
    if entity.common().handle == handle {
        return entity.common_mut();
    }
    let found = match entity {
        EntityType::PolygonMesh(mesh) => {
            mesh.vertices.iter_mut().map(|corner| &mut corner.common).find(|common| common.handle == handle)
        }
        EntityType::PolyfaceMesh(faces) => faces
            .vertices
            .iter_mut()
            .map(|corner| &mut corner.common)
            .chain(faces.faces.iter_mut().map(|face| &mut face.common))
            .find(|common| common.handle == handle),
        EntityType::Insert(reference) => {
            reference.attributes.iter_mut().map(|part| &mut part.common).find(|common| common.handle == handle)
        }
        _ => None,
    };
    found.unwrap_or_else(|| panic!("{record:X} has common values of its own"))
}

/// A change of the row at one of its corners, or at an attribute.
pub fn move_a_part(entity: &mut EntityType) {
    let moved = Vector3::new(7.5, -2.0, 0.0);
    match entity {
        EntityType::Polyline2D(polyline) => polyline.vertices[1].location = moved,
        EntityType::Polyline3D(polyline) => polyline.vertices[1].position = moved,
        EntityType::PolygonMesh(mesh) => mesh.vertices[1].location = moved,
        EntityType::PolyfaceMesh(faces) => faces.vertices[1].location = moved,
        // A reading's visitor gets the reference before its attributes.
        EntityType::Insert(reference) => match reference.attributes.get_mut(1) {
            Some(attribute) => attribute.insertion_point = moved,
            None => reference.insert_point = moved,
        },
        other => panic!("{other:?} is no row"),
    }
}

/// `act` on the entity with this handle, by the ordinary call.
pub fn edit(doc: &mut CadDocument, owner: u64, act: impl FnOnce(&mut EntityType)) {
    act(doc.get_entity_mut(Handle::new(owner)).expect("the entity is in the document"));
}

/// An object put into the drawing under this number.
pub fn put_object(doc: &mut CadDocument, name: &str, number: u64) {
    let root = doc.header.named_objects_dict_handle;
    let mut record = XRecord::named(name);
    (record.handle, record.owner) = (Handle::new(number), root);
    let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&root) else { panic!("root") };
    entries.add_entry(name, Handle::new(number));
    doc.objects.insert(Handle::new(number), ObjectType::XRecord(record));
}

/// A layer that takes this number, and a repair, which gives the object that
/// had it another one: that one, by the dictionary that lists the object.
pub fn renumbered(doc: &mut CadDocument, number: u64) -> u64 {
    let old = Handle::new(number);
    let entry = doc.objects.iter().find_map(|(holder, object)| match object {
        ObjectType::Dictionary(held) => {
            held.entries.iter().find(|(_, handle)| *handle == old).map(|(key, _)| (*holder, key.clone()))
        }
        _ => None,
    });
    let (holder, key) = entry.expect("a dictionary lists the object");
    let mut clash = Layer::new("Clash");
    clash.handle = old;
    doc.layers.add(clash).unwrap();
    doc.resolve_references();
    assert!(!doc.objects.contains_key(&old), "the repair gave the object another handle");
    let Some(ObjectType::Dictionary(held)) = doc.objects.get(&holder) else { panic!("the dictionary is still there") };
    let now = held.get(&key).expect("the object is still listed");
    assert!(now != old && doc.objects.contains_key(&now), "the new number is the object's");
    now.value()
}

pub fn renumber_object(doc: &mut CadDocument, number: u64) {
    renumbered(doc, number);
}

/// The records of `file` built into a document that has been read, by the
/// public builder.
pub fn build_again(doc: &mut CadDocument, file: &[u8]) {
    builder_of(file).build(doc);
}

/// The public builder with the records of `file`.
pub fn builder_of(file: &[u8]) -> DwgDocumentBuilder {
    let records = Records::of(file);
    let places = records.index.into_iter().map(|(handle, place)| (handle, place as i64)).collect();
    let objects = DwgObjectReader::new(section(file, "AcDb:AcDbObjects"), records.version, places).expect("records");
    DwgDocumentBuilder::new(objects)
}

/// The drawing without its rows: the same tables and objects under the same
/// numbers.
pub fn source_without_rows(version: DxfVersion) -> Vec<u8> {
    let mut doc = plain(version, false);
    for sequence in &SEQUENCES {
        doc.remove_entity(Handle::new(sequence.owner)).expect("the plain drawing has it");
    }
    write(&doc)
}

/// `file` with each of these entities moved from model space to the sheet that
/// the drawing shows, and with a second sheet beside that. `rows` has the
/// records of each entity, its own first; they state what they did, but for
/// their owner, which an entity's own record says by the number for the shown
/// sheet. The second value is the block of the second sheet.
pub fn on_the_shown_sheet(file: &[u8], rows: &[Vec<u64>]) -> (Vec<u8>, Handle) {
    let before = Records::of(file);
    let mut doc = read(file, Reading::Ordinary);
    let layout = doc.add_layout("Another sheet").expect("a second sheet");
    let owners: Vec<Handle> = rows.iter().map(|row| Handle::new(row[0])).collect();
    for owner in &owners {
        let mut entity = (*doc.remove_entity_arc(*owner).expect("the entity is in the drawing")).clone();
        entity.common_mut().owner_handle = Handle::NULL;
        entity.common_mut().entity_mode = None;
        doc.add_paper_space_entity(entity).expect("on the shown sheet");
    }
    let model = doc.block_records.get_mut("*Model_Space").expect("model space");
    model.entity_handles.retain(|entity| !owners.contains(entity));
    let made = write(&doc);
    let placed = Records::of(&made);
    let stated: Vec<(u64, Vec<u8>)> = rows
        .iter()
        .flatten()
        .map(|record| {
            let mut stated = Record::of(&before, *record);
            let place = Record::of(&placed, *record).common;
            (stated.common.mode, stated.common.owner) = (place.mode, place.owner);
            (*record, stated.encoded())
        })
        .collect();
    let file = with_records(&made, &stated);
    let held = Records::of(&file);
    for owner in &owners {
        let common = Record::of(&held, owner.value()).common;
        assert_eq!((common.mode, common.owner), (1, 0), "{owner:X} is on the sheet that is shown");
    }
    let Some(ObjectType::Layout(layout)) = doc.objects.get(&layout) else { panic!("the second sheet") };
    (file, layout.block_record)
}

/// A new entity of the kind of the row at `owner`, with new parts, all under
/// the numbers that the row had. It has the row's layer, line type and colour,
/// and so has each part that can: only a number of the file's can be other.
pub fn new_row(version: DxfVersion, owner: u64) -> EntityType {
    let mut entity = plain(version, false).remove_entity(Handle::new(owner)).expect("the plain drawing has it");
    fn free(data: &mut Option<Box<SubentityData>>) {
        *data = None;
    }
    let paint = |common: &mut EntityCommon| {
        common.color = Color::Rgb { r: 0x11, g: 0x22, b: 0x33 };
        common.layer = OWNER_LAYER.into();
        common.xdictionary_handle = None;
        common.owner_handle = Handle::NULL;
    };
    paint(entity.common_mut());
    match &mut entity {
        EntityType::Polyline2D(polyline) => {
            polyline.vertices.iter_mut().for_each(|corner| free(&mut corner.subentity));
            free(&mut polyline.seqend_data);
        }
        EntityType::Polyline3D(polyline) => {
            for corner in &mut polyline.vertices {
                free(&mut corner.subentity);
                corner.layer = OWNER_LAYER.into();
            }
            free(&mut polyline.seqend_data);
        }
        EntityType::PolygonMesh(mesh) => {
            mesh.vertices.iter_mut().for_each(|corner| paint(&mut corner.common));
            free(&mut mesh.seqend_data);
        }
        EntityType::PolyfaceMesh(faces) => {
            faces.vertices.iter_mut().for_each(|corner| paint(&mut corner.common));
            faces.faces.iter_mut().for_each(|face| paint(&mut face.common));
            free(&mut faces.seqend_data);
        }
        EntityType::Insert(reference) => {
            reference.attributes.iter_mut().for_each(|attribute| paint(&mut attribute.common));
            free(&mut reference.seqend_data);
        }
        other => panic!("{other:?} is no row"),
    }
    entity
}

type Replacement = (&'static str, fn(&mut CadDocument, EntityType));

/// The ways to put a new entity in the place of an old one, under its number.
pub const REPLACEMENTS: [Replacement; 3] = [
    ("taken out for good, a new one added", |doc, new| {
        doc.remove_entity(new.common().handle).expect("take out");
        doc.add_entity(new).expect("add");
    }),
    ("taken out for an undo, a new one added", |doc, new| {
        doc.remove_entity_arc(new.common().handle).expect("take out");
        doc.add_entity(new).expect("add");
    }),
    ("taken out for good, a new one added to paper space", |doc, new| {
        doc.remove_entity(new.common().handle).expect("take out");
        doc.add_paper_space_entity(new).expect("add");
    }),
];
