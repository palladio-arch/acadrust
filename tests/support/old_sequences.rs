//! A drawing with one of each entity that is stored as a row of records: a 2D
//! and a 3D polyline, a polygon mesh, a polyface mesh and a block reference
//! with attributes. Every record of a row states what the library does not
//! write by itself, so a record that is made anew has other bytes.

#![allow(dead_code, reason = "each test file uses a part of it")]

use crate::dwg_records::{bits, framed, with_records, write, Records};
use acadrust::entities::{
    AttributeEntity, EntityCommon, Insert, PolyfaceFace, PolyfaceMesh, PolyfaceVertex, PolygonMeshEntity,
    PolygonMeshVertex, Polyline2D, Polyline3D, SubentityData, Vertex2D, Vertex3DPolyline,
};
use acadrust::io::dwg::dwg_reference_type::DwgReferenceType::{HardOwnership, HardPointer, SoftPointer};
use acadrust::io::dwg::dwg_stream_readers::object_reader::common::{
    OBJ_ATTRIB, OBJ_INSERT, OBJ_POLYLINE_2D, OBJ_POLYLINE_3D, OBJ_POLYLINE_MESH, OBJ_POLYLINE_PFACE, OBJ_SEQEND,
    OBJ_VERTEX_2D, OBJ_VERTEX_3D, OBJ_VERTEX_MESH, OBJ_VERTEX_PFACE, OBJ_VERTEX_PFACE_FACE,
};
use acadrust::io::dwg::dwg_stream_writers::DwgMergedWriter;
use acadrust::io::dwg::DwgVersion;
use acadrust::objects::{BookColor, Dictionary, Material, ObjectType, PlaceHolder, VisualStyle, XRecord};
use acadrust::tables::{AppId, BlockRecord, Layer, LineType, TextStyle};
use acadrust::types::{Color, Vector3};
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};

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
    doc.add_entity(EntityType::Polyline2D(polyline)).unwrap();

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
    doc.add_entity(EntityType::Polyline3D(polyline)).unwrap();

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
    doc.add_entity(EntityType::PolyfaceMesh(faces)).unwrap();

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
    doc.add_entity(EntityType::Insert(reference)).unwrap();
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
