//! DWG Object / Entity Writer (Sprint 4)
//!
//! Writes all DWG object records — table controls, table entries,
//! block headers, entities in each block, and non-graphical objects
//! (dictionaries, layouts, etc.).
//!
//! Ported from the reference `DwgObjectWriter` (partial class across
//! `DwgObjectWriter.cs`, `…Common.cs`, `…Entities.cs`, `…Objects.cs`).
//!
//! ## Record format
//!
//! Each object record in the output stream is:
//! ```text
//! [ModularShort(len)] [merged-stream bytes] [CRC16]
//! ```
//! The merged-stream bytes contain main + text + handle sub-streams
//! interleaved per the DWG spec.

pub mod associative;
pub mod class_object;
pub mod common;
pub mod data_objects;
pub mod dynamic_block;
pub mod entities;
mod entity_chain;
pub mod field;
pub(crate) mod native_aec;
pub mod objects;
mod stored_sequence;
mod stored_values;

use crate::io::dwg::dwg_reference_type::HandleRefForm;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use crate::document::{CadDocument, DwgList, LineTypeAsRead};
use crate::entities::{EntityCommon, EntityType};
use crate::error::DxfError;
use crate::io::dwg::dwg_reference_type::DwgReferenceType;
use crate::io::dwg::dwg_stream_readers::object_reader::tables::LinetypeSegment;
use crate::io::dwg::dwg_stream_writers::DwgMergedWriter;
use crate::io::dwg::dwg_version::DwgVersion;
use crate::io::dwg::library_eed;
use crate::objects::{ClassObject, ClassObjectData, ObjectType};
use crate::tables::{BlockRecord, LineType, TableEntry};
use crate::types::{BoundingBox3D, DxfVersion, Handle};

// ── Helpers ─────────────────────────────────────────────────────────

pub(crate) fn paper_space_block_handle(document: &CadDocument) -> Handle {
    document
        .block_records
        .iter()
        .find(|record| {
            record.handle == document.header.paper_space_block_handle && record.is_paper_space()
        })
        .or_else(|| document.block_records.get("*Paper_Space"))
        .or_else(|| {
            document
                .block_records
                .iter()
                .find(|record| record.is_paper_space())
        })
        .map_or(Handle::NULL, |record| record.handle)
}

/// Reserve the bare paper-space name for the active record without colliding
/// with other layouts. An anonymous name is stored bare (`*U`), as AutoCAD
/// stores it in the BLOCK_HEADER; the BLOCK marker keeps the number.
#[expect(
    clippy::string_slice,
    reason = "the cuts follow the leading `*` and ASCII letters"
)]
fn dwg_block_name<'a>(
    document: &'a CadDocument,
    record: &'a BlockRecord,
    active: Handle,
) -> &'a str {
    if let Some(bare) = record.paper_space_name() {
        if record.handle == active {
            return bare;
        }
        if record.name.eq_ignore_ascii_case("*Paper_Space") {
            if let Some(active_record) = document.block_records.iter().find(|r| r.handle == active)
            {
                return &active_record.name;
            }
        }
    }
    if record.flags.anonymous && record.name.starts_with('*') {
        let prefix_end = record.name[1..]
            .find(|c: char| !c.is_ascii_alphabetic())
            .map_or(record.name.len(), |pos| pos + 1);
        if record.name[prefix_end..]
            .chars()
            .all(|c| c.is_ascii_digit())
        {
            return &record.name[..prefix_end];
        }
    }
    &record.name
}

/// The letters that the file had for a sheet's block in its record and at its
/// begin, while the block is still named as it was read.
fn sheet_letters<'a>(document: &'a CadDocument, record: &BlockRecord) -> Option<&'a crate::tables::SheetLetters> {
    let letters = document.block_records.sheet_letters(record.handle)?;
    (record.paper_space_name()?.as_bytes() == letters.named).then_some(letters)
}

/// The block records BLOCK_CONTROL lists, in its order: all but the model
/// space and the active paper space, which it names apart.
fn control_order(document: &CadDocument, active: Handle) -> impl Iterator<Item = &BlockRecord> {
    document
        .block_records
        .iter()
        .filter(move |record| !record.name.eq_ignore_ascii_case("*Model_Space") && record.handle != active)
}

/// The place in BLOCK_CONTROL of each block record that it lists.
fn block_ordinals(document: &CadDocument, active: Handle) -> HashMap<Handle, usize> {
    control_order(document, active)
        .enumerate()
        .map(|(ordinal, record)| (record.handle, ordinal))
        .collect()
}

/// The name that a save writes at the beginning of a block.
///
/// An anonymous header stores the bare name (`*U`); its marker keeps the
/// number (`*U2`), as AutoCAD writes them, so readers that name a definition
/// after its marker can tell the definitions apart. The number is the
/// definition's place in BLOCK_CONTROL, which readers count again: a
/// definition removed before it moves it down.
fn begin_name<'a>(
    document: &'a CadDocument,
    record: &'a BlockRecord,
    active: Handle,
    ordinals: &HashMap<Handle, usize>,
) -> std::borrow::Cow<'a, str> {
    let stored = dwg_block_name(document, record, active);
    if let Some(letters) = sheet_letters(document, record) {
        let number = stored.get(letters.begin.len()..).unwrap_or_default();
        return std::borrow::Cow::Owned(format!("{}{number}", String::from_utf8_lossy(&letters.begin)));
    }
    match ordinals.get(&record.handle) {
        Some(ordinal) if stored != record.name && stored.len() == 2 => {
            std::borrow::Cow::Owned(format!("{stored}{ordinal}"))
        }
        _ if record.flags.anonymous && record.name.starts_with('*') => {
            std::borrow::Cow::Borrowed(record.name.as_str())
        }
        _ => std::borrow::Cow::Borrowed(stored),
    }
}

/// Every block record with its [`begin_name`].
pub(crate) fn begin_names(
    document: &CadDocument,
) -> impl Iterator<Item = (&BlockRecord, std::borrow::Cow<'_, str>)> {
    let active = paper_space_block_handle(document);
    let ordinals = block_ordinals(document, active);
    document
        .block_records
        .iter()
        .map(move |record| (record, begin_name(document, record, active, &ordinals)))
}

/// Whether two lists of items are the same to the last bit: a real of minus
/// zero is not one of zero, and one that is no number is itself.
pub(crate) fn are_same_items(a: &[crate::xdata::XDataValue], b: &[crate::xdata::XDataValue]) -> bool {
    use crate::xdata::XDataValue::{
        Direction3D, Displacement3D, Distance, Point3D, Position3D, Real, ScaleFactor,
    };

    a.len() == b.len()
        && a.iter().zip(b).all(|items| match items {
            (Real(a), Real(b)) | (Distance(a), Distance(b)) | (ScaleFactor(a), ScaleFactor(b)) => {
                a.to_bits() == b.to_bits()
            }
            (Point3D(a), Point3D(b))
            | (Position3D(a), Position3D(b))
            | (Displacement3D(a), Displacement3D(b))
            | (Direction3D(a), Direction3D(b)) => {
                [a.x, a.y, a.z].map(f64::to_bits) == [b.x, b.y, b.z].map(f64::to_bits)
            }
            (a, b) => a == b,
        })
}

/// The items of an application's data before the first one that `decode`, which
/// takes whole items alone, does not know.
fn leading_eed_items(
    bytes: &[u8],
    decode: impl Fn(&[u8]) -> Option<Vec<crate::xdata::XDataValue>>,
) -> Vec<crate::xdata::XDataValue> {
    let mut items = Vec::new();
    let mut start = 0;
    // The shortest stretch that decodes is one item.
    while let Some((end, item)) = (start + 1..=bytes.len())
        .find_map(|end| decode(&bytes[start..end]).map(|item| (end, item)))
    {
        items.extend(item);
        start = end;
    }
    items
}

/// What the written format has no size for in a block of extended data that is
/// put together anew. A block that is copied fits as it was read.
#[derive(Debug, Clone, Copy)]
enum EedCut {
    /// A text of so many bytes.
    Text(usize),
    /// The whole, of so many bytes.
    Whole(usize),
}

/// A block of extended data that a record cannot hold whole.
struct RefusedEed {
    handle: Handle,
    application: String,
    cut: EedCut,
}

impl RefusedEed {
    fn error(&self) -> DxfError {
        let Self { handle, application, .. } = self;
        DxfError::Encoding(match self.cut {
            EedCut::Text(bytes) => format!(
                "XDATA of {application} on {handle} has a string of {bytes} bytes; a DWG before 2007 holds at most {}",
                u8::MAX
            ),
            EedCut::Whole(bytes) => format!(
                "XDATA of {application} on {handle} encodes to {bytes} bytes; a DWG XDATA block holds at most {}",
                i16::MAX
            ),
        })
    }
}

/// How many records with one type code a save has written.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ClassRecords {
    /// Those that were encoded.
    pub(crate) anew: i32,
    /// Those that went back by the bytes they were read from.
    pub(crate) copied: i32,
}

/// What [`DwgObjectWriter::write_with_class_metadata`] gives: the records, the
/// place of each, the extents of model space, the bodies for a section of their
/// own, the number of records of each class and whether all were encoded.
pub(crate) type WrittenRecords = (
    Vec<u8>,
    HandleOffsets,
    Option<BoundingBox3D>,
    SabEntries,
    HashMap<i16, ClassRecords>,
    bool,
);

// ── Public struct ───────────────────────────────────────────────────


/// What a re-encoded record's own header stored beyond the entity model:
/// the form of each header reference, with the handle it named, and the
/// colour index its true colour kept. A reference to a handle still listed
/// is written in that form, a colour that is still that true colour keeps
/// its index; anything else takes the crate's choice.
#[derive(Debug, Clone, Default)]
pub(crate) struct StoredHeader {
    pub(crate) handles: Vec<(u64, HandleRefForm)>,
    pub(crate) true_color_index: Option<(crate::types::Color, u16)>,
}

impl StoredHeader {
    /// The stored form of the first listed reference to `handle`, taken
    /// off the list.
    fn take_form(&mut self, handle: u64) -> Option<HandleRefForm> {
        let index = self.handles.iter().position(|(named, _)| *named == handle)?;
        Some(self.handles.remove(index).1)
    }
}

/// Which of the entities that no block lists a save writes all the same: those
/// that the reader kept with an owner that is not in the drawing, and from
/// R2004 on those of a definition that does not list them.
pub(crate) struct UnlistedEntities<'a> {
    document: &'a CadDocument,
    excluded_owners: foldhash::HashSet<Handle>,
}

impl<'a> UnlistedEntities<'a> {
    pub(crate) fn of(document: &'a CadDocument) -> Self {
        let excluded_owners = document
            .block_records
            .iter()
            .filter(|record| {
                !(document.version >= DxfVersion::AC1018
                    && crate::io::dwg::explicit_definition(document.dwg_source_version, record)
                    && document.block_entity_handles.contains_key(&record.handle))
            })
            .map(|record| record.handle)
            .collect();
        Self { document, excluded_owners }
    }

    pub(crate) fn keep(&self, entity: &EntityType) -> bool {
        let owner = entity.common().owner_handle;
        !matches!(
            entity,
            EntityType::AttributeEntity(_) | EntityType::Block(_) | EntityType::BlockEnd(_)
        ) && !owner.is_null()
            && !self.excluded_owners.contains(&owner)
            && !self.document.entity_index.contains_key(&owner)
            && !self.document.objects.contains_key(&owner)
    }
}

/// Writes all DWG object records (entities + table entries + objects)
/// into a contiguous byte stream, tracking handle→offset pairs for
/// the handle section.
pub struct DwgObjectWriter<'a> {
    /// Target DWG version (controls which fields are emitted)
    pub(super) version: DwgVersion,
    /// DXF version (for R2013/R2018 flag checks)
    pub(super) dxf_version: DxfVersion,
    /// Active paper-space record shared by names, controls and implicit owners.
    pub(super) paper_space_block_handle: Handle,
    /// Reference to the CAD document being written
    pub(super) document: &'a CadDocument,
    /// The long word the file's head states at 0x3C, where the document brings
    /// it: it was read from a file of the format written. `None` where this
    /// library gives the file its number, `own_maintenance_word`.
    pub(super) source_maintenance_word: Option<u32>,
    /// Per-object scratch writer (main + text + handle streams)
    pub(super) writer: DwgMergedWriter,
    /// Accumulated output bytes (all object records)
    pub(super) output: Vec<u8>,
    /// Handle → byte-offset map (for handle section)
    pub(super) handle_map: Vec<(u64, u32)>,
    /// Queue of non-graphical objects still to be written
    pub(super) object_queue: VecDeque<Handle>,
    /// Previous entity handle for pre-R2004 entity chain
    pub(super) prev_handle: Option<Handle>,
    /// Next entity handle for pre-R2004 entity chain
    pub(super) next_handle: Option<Handle>,
    /// Next handle value for allocating sub-entity handles (vertices, seqend)
    pub(super) next_alloc_handle: u64,
    /// Computed model space extents for VPort view adjustment and header EXTMIN/EXTMAX
    pub(crate) model_space_extents: Option<BoundingBox3D>,
    /// SAB data entries collected during entity writing (AC1027+).
    /// Each entry is (entity_handle, sab_binary_data).
    pub(super) sab_entries: Vec<(Handle, Vec<u8>)>,
    /// Set by a modeler-entity writer immediately before it emits the common
    /// entity data, so the R2013+ `has_ds_data` bit is written `true` for a
    /// 3DSOLID/REGION/BODY/SURFACE that contributes a SAB blob to the AcDs
    /// section. `write_common_entity_data` consumes and clears it; an entity
    /// whose writer leaves it `None` keeps the bit it was read with.
    pub(super) pending_has_ds_data: Option<bool>,
    /// What a re-encoded record's own header stored beyond the entity
    /// model (see [`StoredHeader`]). `write_common_entity_data` consumes
    /// and clears it.
    pub(super) pending_stored_header: Option<StoredHeader>,
    /// Tracks which object handles have already been written to prevent duplicates.
    pub(super) visited_objects: HashSet<Handle>,
    /// Number of emitted records for every type code that is of a class.
    pub(super) class_instance_counts: HashMap<i16, ClassRecords>,
    /// Type code belonging to the record currently being assembled.
    pub(super) pending_type_code: Option<i16>,
    /// False once a record was copied by its stored bytes.
    pub(super) class_counts_complete: bool,
    /// Every handle actually emitted to the object map. Central guard against
    /// writing the same handle twice (e.g. an xdictionary XRECORD reachable
    /// from more than one path): a duplicate handle is a hard DWG integrity
    /// error that strict audits reject, so register_* skips repeats.
    pub(super) registered_handles: HashSet<u64>,
    /// Each block record's place in BLOCK_CONTROL, which numbers the
    /// anonymous ones.
    pub(super) block_ordinals: std::sync::Arc<HashMap<Handle, usize>>,
    /// Records selected for serialization by the raw-all exclusion filter.
    /// Shared with parallel entity writers so their passthrough decisions agree.
    pub(super) raw_excluded_handles: std::sync::Arc<HashSet<u64>>,
    /// Owner handle overrides for extension dictionaries whose parent entity
    /// was re-allocated (e.g. ATTRIB children of INSERT).
    pub(super) owner_overrides: HashMap<Handle, Handle>,
    /// Pre-allocated handles for table entries that have Handle::NULL in the
    /// document (e.g. user-created linetypes). Keyed by linetype name (uppercase).
    /// Populated before writing any table controls so controls and records agree.
    #[expect(dead_code, reason = "never filled nor read: the pre-allocation it describes is not written yet")]
    pub(super) linetype_handles: HashMap<String, Handle>,
    /// Layer handle written for each entity layer name, as spelled on the
    /// entity; filled by `entity_layer_handle` on first use.
    pub(super) entity_layer_handles: foldhash::HashMap<String, Handle>,
    /// Cached fallback for owners without a direct extension-dictionary handle.
    pub(super) xdic_owner_index: std::sync::Arc<HashMap<Handle, Handle>>,
    pub(super) block_users: std::sync::Arc<HashMap<Handle, Vec<Handle>>>,
    /// Entity mode by owner block record handle (see `get_entity_mode`), built once: looking
    /// the owner up among the block records for every entity made writing a drawing with many
    /// blocks quadratic.
    pub(super) entity_modes: std::sync::Arc<HashMap<Handle, u8>>,
    /// Every handle that will exist in the written file (entities incl. their
    /// attributes, objects, table records, tables). Reactors pointing anywhere
    /// else are dropped on write — a deleted DIMENSION otherwise stays listed in
    /// its DIMSTYLE's reactors (and a deleted VIEWPORT in its layout's), and
    /// readers report "Object handle not found" / "Object was erased".
    pub(super) live_handles: std::sync::Arc<HashSet<u64>>,
    /// See [`Self::build_taken_handles`].
    pub(super) taken_handles: std::sync::Arc<HashSet<Handle>>,
    /// The number that the read gave the record being written, where a body in
    /// it can be one it was read with.
    body_record: Option<u64>,
    /// See [`CadDocument::changed_reactors`].
    changed_reactors: std::sync::Arc<HashSet<Handle>>,
    /// The numbers that no longer stand for what they did at the read (see
    /// [`Self::names_gone`]).
    gone_names: std::sync::Arc<HashSet<Handle>>,
    /// See [`Self::find_broken_names`]; `None` where that cannot be asked.
    broken_names: Option<std::sync::Arc<stored_sequence::BrokenNames>>,
    /// What the entity that is being made anew was read from (see
    /// [`Self::find_records_read`]).
    records_read: Option<std::sync::Arc<stored_values::RecordsRead>>,
    /// The parts of that entity that are new in it.
    new_parts: HashSet<Handle>,
    /// The extended data written, by application, while
    /// [`Self::written_xdata`] asks for it; a save does not keep it.
    pub(super) kept_xdata: Option<Vec<(u64, Vec<u8>)>>,
    /// The first block of extended data that the record being written cannot
    /// hold, with its application. This is the one place that decides it: the
    /// writer tells it where it puts a block together, and a save is refused.
    eed_cut: std::sync::OnceLock<(String, EedCut)>,
    /// Those of the records written.
    refused_eed: Vec<RefusedEed>,
}

type EedBlock = (u64, Vec<u8>);

/// What [`DwgObjectWriter::written_xdata`] finds: the blocks of each record,
/// each with the handle of its application.
pub(crate) type WrittenXData = HashMap<Handle, Vec<(u64, Vec<u8>)>>;
/// Each written object's handle and the byte offset of its record.
type HandleOffsets = Vec<(u64, u32)>;

/// The SAB data of the ACIS entities written: (entity handle, SAB bytes).
type SabEntries = Vec<(Handle, Vec<u8>)>;

struct ParallelEntityBatch {
    output: Vec<u8>,
    handle_map: Vec<(u64, u32)>,
    object_queue: VecDeque<Handle>,
    registered_handles: HashSet<u64>,
    class_instance_counts: HashMap<i16, ClassRecords>,
    class_counts_complete: bool,
    refused_eed: Vec<RefusedEed>,
}

impl<'a> DwgObjectWriter<'a> {
    // ── Constructor ─────────────────────────────────────────────────

    /// Create a new object writer for the given document and version.
    pub fn new(document: &'a CadDocument) -> crate::error::Result<Self> {
        let version = DwgVersion::from_dxf_version(document.version)?;
        let dxf_version = document.version;
        let encoding = crate::io::dxf::code_page::encoding_from_dwg_code_page(
            crate::io::dxf::code_page::dwg_code_page_index(&document.header.code_page),
        );
        let mut writer = DwgMergedWriter::with_encoding(version, dxf_version, encoding);
        writer.close_texts(document.closes_texts(dxf_version));

        // Compute safe starting handle for allocation.
        // document.header.handle_seed may be stale (e.g. DWG roundtrip
        // without resolve_references), so scan all handles and use whichever
        // value is higher.
        let mut max_h = document.header.handle_seed.max(document.next_handle());
        for entity in document.entities() {
            match entity {
                EntityType::PolygonMesh(mesh) => {
                    for child in mesh.child_handles() {
                        max_h = max_h.max(child.value().saturating_add(1));
                    }
                }
                EntityType::PolyfaceMesh(mesh) => {
                    if let Some(end) = mesh.seqend_handle {
                        max_h = max_h.max(end.value().saturating_add(1));
                    }
                }
                _ => {}
            }
            let h = entity.common().handle.value() + 1;
            if h > max_h {
                max_h = h;
            }
        }
        for (handle, object) in crate::document::in_key_order(&document.objects) {
            if let ObjectType::ClassObject(ClassObject {
                data: ClassObjectData::DataTable(table),
                ..
            }) = object
            {
                table.validate()?;
            }
            let h = handle.value() + 1;
            if h > max_h {
                max_h = h;
            }
        }
        for br in document.block_records.iter() {
            let h = br.handle().value() + 1;
            if h > max_h {
                max_h = h;
            }
            // Also scan block entity and endblk entity handles:
            // these are written verbatim by write_block_begin/write_block_end
            // but are NOT part of document.entities(), so they would otherwise
            // be missed and cause alloc_handle() to re-issue their handle values.
            let h2 = br.block_entity_handle.value() + 1;
            if h2 > max_h {
                max_h = h2;
            }
            let h3 = br.block_end_handle.value() + 1;
            if h3 > max_h {
                max_h = h3;
            }
        }
        for ly in document.layers.iter() {
            let h = ly.handle().value() + 1;
            if h > max_h {
                max_h = h;
            }
        }
        for lt in document.line_types.iter() {
            let h = lt.handle().value() + 1;
            if h > max_h {
                max_h = h;
            }
        }
        for ts in document.text_styles.iter() {
            let h = ts.handle().value() + 1;
            if h > max_h {
                max_h = h;
            }
        }
        // Also scan the remaining table entries that were previously missed:
        // app_ids, dim_styles, views, vports, ucss
        for a in document.app_ids.iter() {
            let h = a.handle().value() + 1;
            if h > max_h {
                max_h = h;
            }
        }
        for ds in document.dim_styles.iter() {
            let h = ds.handle().value() + 1;
            if h > max_h {
                max_h = h;
            }
        }
        for v in document.views.iter() {
            let h = v.handle().value() + 1;
            if h > max_h {
                max_h = h;
            }
        }
        for vp in document.vports.iter() {
            let h = vp.handle().value() + 1;
            if h > max_h {
                max_h = h;
            }
        }
        for u in document.ucss.iter() {
            let h = u.handle().value() + 1;
            if h > max_h {
                max_h = h;
            }
        }

        let live_handles = Self::build_live_handles(document);
        let mut made = Self {
            version,
            dxf_version,
            paper_space_block_handle: paper_space_block_handle(document),
            document,
            source_maintenance_word: document
                .dwg_source_maintenance_word
                .filter(|_| document.is_format_read(dxf_version)),
            writer,
            output: Vec::with_capacity(64 * 1024),
            handle_map: Vec::with_capacity(1024),
            object_queue: VecDeque::new(),
            registered_handles: HashSet::new(),
            raw_excluded_handles: std::sync::Arc::new(HashSet::new()),
            prev_handle: None,
            next_handle: None,
            next_alloc_handle: max_h,
            model_space_extents: None,
            sab_entries: Vec::new(),
            pending_has_ds_data: None,
            pending_stored_header: None,
            visited_objects: HashSet::new(),
            class_instance_counts: HashMap::new(),
            pending_type_code: None,
            class_counts_complete: true,
            owner_overrides: HashMap::new(),
            linetype_handles: HashMap::new(),
            entity_layer_handles: foldhash::HashMap::default(),
            xdic_owner_index: std::sync::Arc::new(Self::build_xdic_owner_index(document)),
            block_users: std::sync::Arc::new(Self::build_block_users(document)),
            entity_modes: std::sync::Arc::new(Self::build_entity_modes(
                document,
                paper_space_block_handle(document),
            )),
            taken_handles: std::sync::Arc::new(Self::build_taken_handles(document, &live_handles)),
            body_record: None,
            live_handles: std::sync::Arc::new(live_handles),
            block_ordinals: std::sync::Arc::new(block_ordinals(
                document,
                paper_space_block_handle(document),
            )),
            changed_reactors: std::sync::Arc::new(document.changed_reactors()),
            gone_names: std::sync::Arc::clone(document.gone_names()),
            broken_names: None,
            records_read: None,
            new_parts: HashSet::new(),
            kept_xdata: None,
            eed_cut: std::sync::OnceLock::new(),
            refused_eed: Vec::new(),
        };
        made.broken_names = made.find_broken_names().map(std::sync::Arc::new);
        Ok(made)
    }

    /// The long word for 0x3C of the file's head that the document brings. The
    /// records are written by the same value, so the file takes it from here.
    pub(crate) fn source_maintenance_word(&self) -> Option<u32> {
        self.source_maintenance_word
    }

    pub(crate) fn build_block_users(document: &CadDocument) -> HashMap<Handle, Vec<Handle>> {
        let mut users: HashMap<Handle, Vec<Handle>> =
            HashMap::new();
        for entity in document.entities() {
            let record = match entity {
                EntityType::Insert(insert) => document
                    .block_records
                    .get(&insert.block_name)
                    .map(|r| r.handle),
                EntityType::Table(table) => table.block_record_handle.or_else(|| {
                    document
                        .block_records
                        .get(&table.block_name)
                        .map(|r| r.handle)
                }),
                _ => None,
            };
            if let Some(record) = record.filter(|h| !h.is_null()) {
                users
                    .entry(record)
                    .or_default()
                    .push(entity.common().handle);
            }
        }
        #[expect(clippy::iter_over_hash_type, reason = "each value is changed on its own")]
        for list in users.values_mut() {
            list.sort();
        }
        users
    }

    fn block_insert_handles(&self, record: &BlockRecord) -> Vec<Handle> {
        // The insert list holds INSERT entities, and also block records when
        // one xref is nested in another. Keeping only entities dropped the
        // nested xref references, and AutoCAD then purges those xrefs.
        let mut out = self.written_members(record.handle, DwgList::BlockReferences, &record.insert_handles);
        // The stored entries stay as they are (a repeat included); an insert
        // found in the drawing is added once. A set beside the list keeps the
        // check linear: a search of the list made the inserts of one block
        // quadratic to write (#1781).
        let mut listed: HashSet<Handle> = out.iter().copied().collect();
        for h in self.block_users.get(&record.handle).into_iter().flatten() {
            // One that named the block in the file read is not added: the list
            // lacked it there, or a caller took it off.
            let as_read = self.is_format_read()
                && self.document.dwg_read_notes.references.get(h) == Some(&record.handle);
            if !as_read && listed.insert(*h) {
                out.push(*h);
            }
        }
        out
    }

    /// Add the handles of an entity and of the records it owns.
    fn add_entity_handles(e: &EntityType, s: &mut HashSet<u64>) {
        s.insert(e.common().handle.value());
        if let EntityType::Insert(i) = e {
            for a in &i.attributes { s.insert(a.common.handle.value()); }
            if let Some(h) = i.seqend_handle { s.insert(h.value()); }
        }
        if let EntityType::Polyline3D(p) = e {
            s.extend(p.vertices.iter().map(|v| v.handle.value()));
            if let Some(h) = p.seqend_handle { s.insert(h.value()); }
        }
        if let EntityType::PolygonMesh(mesh) = e {
            s.extend(mesh.child_handles().map(|h| h.value()));
        }
        if let EntityType::PolyfaceMesh(mesh) = e {
            s.extend(mesh.seqend_handle.filter(|h| !h.is_null()).map(|h| h.value()));
        }
        if let EntityType::Polyline2D(p) = e {
            s.extend(p.vertices.iter().map(|v| v.handle.value()));
            if let Some(h) = p.seqend_handle { s.insert(h.value()); }
        }
    }

    /// Index the fallback ownership lookup used by `extension_dictionary_handle`.
    fn build_live_handles(document: &CadDocument) -> HashSet<u64> {
        let mut s: HashSet<u64> = HashSet::new();
        for e in document.entities() {
            Self::add_entity_handles(e, &mut s);
        }
        #[expect(clippy::iter_over_hash_type, reason = "fills a set")]
        for (h, object) in &document.objects {
            if !document.is_unwritten_object(object) {
                s.insert(h.value());
            }
        }
        macro_rules! tbl { ($t:expr) => { s.insert($t.handle().value()); for x in $t.iter() { s.insert(x.handle().value()); } } }
        tbl!(document.layers); tbl!(document.line_types); tbl!(document.text_styles); tbl!(document.block_records);
        tbl!(document.dim_styles); tbl!(document.app_ids); tbl!(document.views); tbl!(document.vports); tbl!(document.ucss);
        for b in document.block_records.iter() { s.insert(b.block_entity_handle.value()); s.insert(b.block_end_handle.value()); }
        s
    }

    /// The handles that named nothing in the file read and that something has
    /// now, a record that `live` does not count among them.
    fn build_taken_handles(document: &CadDocument, live: &HashSet<u64>) -> HashSet<Handle> {
        let held = &document.dwg_read_notes.held;
        if held.is_empty() {
            return HashSet::new();
        }
        let mut taken: HashSet<Handle> =
            held.iter().copied().filter(|h| live.contains(&h.value())).collect();
        let mut take = |h: Handle| if held.contains(&h) { taken.insert(h); };
        for entity in document.entities() {
            crate::document::for_each_owned_handle(entity, |h, _| take(h));
        }
        document.objects.keys().for_each(|h| take(*h));
        document.vx_table.iter().for_each(|record| take(record.handle));
        take(document.vx_table.handle());
        taken
    }

    /// Whether the file is written in the format the document was read in.
    pub(super) fn is_format_read(&self) -> bool {
        self.document.is_format_read(self.dxf_version)
    }

    /// Whether the record that an entry of `table` was read from said that
    /// something used the entry, for a save in the format of that record.
    fn was_used<T: TableEntry>(&self, table: &crate::tables::Table<T>, entry: Handle) -> bool {
        self.is_format_read() && table.note(entry).is_used
    }

    /// Whether the record keeps the form it was read in: it was read, and the
    /// file is written in the format of its own.
    pub(super) fn keeps_read_form(&self, record: Handle) -> bool {
        self.is_format_read() && self.document.has_read_form(record)
    }

    /// Write an object that can hold a body.
    fn write_object_with_body(&mut self, object: Handle, write: impl FnOnce(&mut Self)) {
        self.body_record = self.document.body_record(object);
        write(self);
        self.body_record = None;
    }

    /// The members of a record's list that are written: those that name
    /// something, and in the format read those that named nothing in the file
    /// as well, as long as nothing has their handle.
    pub(super) fn written_members(&self, record: Handle, list: DwgList, members: &[Handle]) -> Vec<Handle> {
        let missing = self.document.dwg_read_notes.missing.get(&(record, list));
        // Of an object that was copied by its bytes until now.
        let read: &[Handle] = if list == DwgList::ObjectReactors && !self.changed_reactors.is_empty() {
            self.document.read_reactors(record)
        } else {
            &[]
        };
        let is_new_there = |member: &Handle| self.changed_reactors.contains(member) && read.contains(member);
        let is_asked = |member: &Handle| {
            list == DwgList::ObjectReactors
                && self.live_handles.contains(&member.value())
                && self.document.is_asked_reactor(record, *member)
        };
        let is_written = |member: &Handle| is_asked(member) || match missing {
            Some(missing) if missing.contains(member) => {
                self.is_format_read() && !self.taken_handles.contains(member)
            }
            _ => self.live_handles.contains(&member.value()) && !is_new_there(member),
        };
        members.iter().copied().filter(is_written).collect()
    }

    /// Whether a reactor of the record named nothing in the file and names
    /// something now, so that the record's stored bytes are not to be written.
    pub(super) fn has_taken_reactor(&self, record: Handle, list: DwgList) -> bool {
        !self.taken_handles.is_empty()
            && self.document.dwg_read_notes.missing.get(&(record, list))
                .is_some_and(|missing| !missing.is_disjoint(&self.taken_handles))
    }

    /// Whether a reactor in the stored bytes of this object says something else
    /// than at the read: it named nothing and names something now, or what it
    /// named is gone, also where another kind of object has the number.
    pub(super) fn has_changed_reactor(&self, object: Handle) -> bool {
        self.has_taken_reactor(object, DwgList::ObjectReactors)
            || (!self.changed_reactors.is_empty()
                && self.document.read_reactors(object).iter().any(|reactor| self.changed_reactors.contains(reactor)))
    }

    /// Whether the stored bytes of this object name the reactors that it has,
    /// each for what it was.
    pub(super) fn names_read_reactors(&self, handle: Handle, object: &ObjectType) -> bool {
        self.document.has_read_reactors(handle, object) && !self.has_changed_reactor(handle)
    }

    /// owner → child dictionary (see `xdic_owner_index`). Mirrors the fallback in
    /// `CadDocument::extension_dictionary_handle`: only dictionaries with a non-null
    /// handle count, and a dictionary owned by another dictionary is *not* treated as
    /// that dictionary's extension dictionary (ordinary child dictionaries live there).
    fn build_xdic_owner_index(document: &CadDocument) -> HashMap<Handle, Handle> {
        let mut index = HashMap::new();
        // Several dictionaries can share one non-dictionary owner, and
        // `or_insert` keeps the first one seen. `objects` is a hash map, so
        // "first" would be a different dictionary on every write and the
        // extension-dictionary handle that lands in the file would change with
        // it. Walk in handle order so the lowest handle always wins.
        let mut handles: Vec<Handle> = document.objects.keys().copied().collect();
        handles.sort_by_key(|handle| handle.value());
        for handle in handles {
            if let Some(ObjectType::Dictionary(dictionary)) =
                document.objects.get(&handle)
            {
                if handle.is_null() || dictionary.owner.is_null() {
                    continue;
                }
                if matches!(
                    document.objects.get(&dictionary.owner),
                    Some(ObjectType::Dictionary(_))
                ) {
                    continue;
                }
                index.entry(dictionary.owner).or_insert(handle);
            }
        }
        index
    }

    /// Resolve an extension dictionary without scanning every object per call.
    pub(super) fn extension_dictionary_handle(&self, owner: Handle) -> Option<Handle> {
        let document = self.document;
        if let Some(entity) = document.get_entity(owner) {
            if let Some(handle) = entity.common().xdictionary_handle {
                return (!handle.is_null()).then_some(handle);
            }
        }
        if let Some(handle) = document.xdic_by_handle.get(&owner).copied() {
            return (!handle.is_null()).then_some(handle);
        }
        if let Some(handle) = match document.objects.get(&owner) {
            Some(ObjectType::Dictionary(value)) => value.xdictionary_handle,
            Some(ObjectType::Layout(value)) => value.xdictionary_handle,
            Some(ObjectType::XRecord(value)) => value.xdictionary_handle,
            Some(ObjectType::PlotSettings(value)) => value.xdictionary_handle,
            Some(ObjectType::VisualStyle(value)) => value.xdictionary_handle,
            Some(ObjectType::Material(value)) => value.xdictionary_handle,
            Some(ObjectType::ProxyObject(value)) => value.xdictionary_handle,
            _ => None,
        } {
            if !handle.is_null() {
                return Some(handle);
            }
        }
        if matches!(
            document.objects.get(&owner),
            Some(ObjectType::Dictionary(_))
        ) {
            return None;
        }
        self.xdic_owner_index.get(&owner).copied()
    }

    // ── Main entry point ────────────────────────────────────────────

    pub fn write(
        self,
    ) -> (
        Vec<u8>,
        HandleOffsets,
        Option<BoundingBox3D>,
        SabEntries,
    ) {
        let ((output, handles, extents, sab_entries, _, _), _) = self.write_records();
        (output, handles, extents, sab_entries)
    }

    /// Write all objects and return the encoded records and their derived metadata.
    ///
    /// For AC1027+, ACIS entities (3DSOLID, REGION, BODY) are written with
    /// `acis_empty=true` in the entity stream; their SAB binary data is
    /// collected into `sab_entries` for writing into the `AcDb:AcDsPrototype_1b`
    /// section.
    ///
    /// # Errors
    /// A record cannot hold a block of its extended data whole.
    pub(crate) fn write_with_class_metadata(self) -> crate::error::Result<WrittenRecords> {
        let (records, refused) = self.write_records();
        match refused.iter().min_by_key(|refused| refused.handle) {
            Some(refused) => Err(refused.error()),
            None => Ok(records),
        }
    }

    fn write_records(mut self) -> (WrittenRecords, Vec<RefusedEed>) {
        // Compute model space extents for VPort view adjustment
        self.model_space_extents = self.compute_model_space_extents();

        // R2004+: 0x0DCA marker at the start
        if self.version.r2004_plus() {
            self.output.extend_from_slice(&0x0DCAi32.to_le_bytes());
        }

        // Debug bisection aid (ACADRUST_RAW_ALL): re-emit source records verbatim.
        self.preregister_raw_records();

        // Enqueue root dictionary for later.
        // If the header handle is NULL (e.g., after a DWG read where the
        // header reader failed to parse handles), scan document.objects to
        // find the root dictionary (a Dictionary with owner == NULL).
        let mut root_dict_handle = self.document.header.named_objects_dict_handle;
        if root_dict_handle.is_null() {
            root_dict_handle = self.find_root_dict_handle();
        }
        if !root_dict_handle.is_null() {
            self.object_queue.push_back(root_dict_handle);
        }

        // ── Table controls ──────────────────────────────────────
        self.write_block_control();
        self.write_table_control(
            self.document.layers.handle(),
            common::OBJ_LAYER_CONTROL,
            &self
                .document
                .layers
                .iter()
                .map(|l| l.handle)
                .collect::<Vec<_>>(),
        );
        self.write_text_style_control();
        self.write_ltype_control();
        self.write_table_control(
            self.document.views.handle(),
            common::OBJ_VIEW_CONTROL,
            &self
                .document
                .views
                .iter()
                .map(|v| v.handle)
                .collect::<Vec<_>>(),
        );
        self.write_table_control(
            self.document.ucss.handle(),
            common::OBJ_UCS_CONTROL,
            &self
                .document
                .ucss
                .iter()
                .map(|u| u.handle)
                .collect::<Vec<_>>(),
        );
        self.write_table_control(
            self.document.vports.handle(),
            common::OBJ_VPORT_CONTROL,
            &self
                .document
                .vports
                .iter()
                .map(|v| v.handle)
                .collect::<Vec<_>>(),
        );
        let acad_first = self.document.app_ids.acad_goes_first();
        let mut appid_handles: Vec<_> = self
            .document
            .app_ids
            .iter()
            .map(|a| (acad_first && a.name.eq_ignore_ascii_case("ACAD"), a.handle))
            .collect();
        appid_handles.sort_by_key(|(is_acad, _)| !*is_acad);
        self.write_table_control(
            self.document.app_ids.handle(),
            common::OBJ_APPID_CONTROL,
            &appid_handles
                .into_iter()
                .map(|(_, handle)| handle)
                .collect::<Vec<_>>(),
        );
        self.write_dimstyle_control();

        // R13-R2000 only: VPEntHdr control (viewport entity header table)
        if self.version.r13_15_only() {
            self.write_vpent_hdr_control();
        }

        // ── Table entries ───────────────────────────────────────
        self.write_layer_entries();
        self.write_text_style_entries();
        self.write_ltype_entries();
        self.write_view_entries();
        self.write_ucs_entries();
        self.write_vport_entries();
        self.write_appid_entries();
        self.write_dimstyle_entries();
        if self.version.r13_15_only() {
            self.write_vx_entries();
        }

        // ── Block entities ──────────────────────────────────────
        self.write_block_entities();
        self.write_retained_orphans();

        // ── Drain object queue ──────────────────────────────────
        self.write_objects();

        let records = (
            self.output,
            self.handle_map,
            self.model_space_extents,
            self.sab_entries,
            self.class_instance_counts,
            self.class_counts_complete,
        );
        (records, self.refused_eed)
    }

    /// Whether this version stores ACIS data externally (AcDsPrototype_1b section)
    /// rather than inline in the entity stream.
    /// Currently disabled: always write inline because the DWG reader doesn't yet
    /// parse the AcDsPrototype_1b section, which causes ACIS data loss on read-back.
    fn needs_acds_section(&self) -> bool {
        // R2013+ stores ACIS (3DSOLID/REGION/BODY/SURFACE) geometry in the
        // AcDsPrototype_1b section rather than inline in the entity stream.
        self.version.r2013_plus(self.dxf_version)
    }

    /// Find the root dictionary handle by scanning document.objects.
    ///
    /// The root dictionary is a Dictionary with `owner == Handle::NULL`.
    /// If multiple candidates exist, prefer the one with the most entries.
    fn find_root_dict_handle(&self) -> Handle {
        let mut best_handle = Handle::NULL;
        let mut best_entry_count = 0usize;

        #[expect(clippy::iter_over_hash_type, reason = "a tie goes to the highest handle")]
        for (handle, obj) in &self.document.objects {
            if let ObjectType::Dictionary(dict) = obj {
                if dict.owner.is_null()
                    && (dict.entries.len() > best_entry_count
                        || (dict.entries.len() == best_entry_count
                            && handle.value() > best_handle.value()))
                    {
                        best_handle = *handle;
                        best_entry_count = dict.entries.len();
                    }
            }
        }

        best_handle
    }

    /// Compute the bounding box of all entities in the *Model_Space block.
    fn compute_model_space_extents(&self) -> Option<BoundingBox3D> {
        let ms_block = self.document.block_records.get("*Model_Space")?;
        let mut extents: Option<BoundingBox3D> = None;
        for eh in &ms_block.entity_handles {
            if let Some(&idx) = self.document.entity_index.get(eh) {
                let bbox = self.document.entities[idx].as_entity().bounding_box();
                extents = Some(match extents {
                    Some(existing) => existing.merge(&bbox),
                    None => bbox,
                });
            }
        }
        extents
    }

    // ── Table control writers ───────────────────────────────────────

    /// Generic table control object: type code, count, soft-owner handles.
    fn write_table_control(
        &mut self,
        table_handle: Handle,
        type_code: i16,
        entry_handles: &[Handle],
    ) {
        // Owner is always 0 for table controls (owned by header)
        self.write_common_non_entity_data(type_code, table_handle, Handle::NULL, &[], &None);

        // Entry count
        self.writer.write_bit_long(entry_handles.len() as i32);

        // Entry handles (soft ownership)
        for h in entry_handles {
            self.writer
                .write_handle(DwgReferenceType::SoftOwnership, h.value());
        }

        self.register_object(table_handle);
    }

    /// BLOCK_CONTROL — special: excludes *Model_Space and *Paper_Space
    /// from the count, writes them as hard-owner references at the end.
    fn write_block_control(&mut self) {
        let table_handle = self.document.block_records.handle();

        self.write_common_non_entity_data(
            common::OBJ_BLOCK_CONTROL,
            table_handle,
            Handle::NULL,
            &[],
            &None,
        );

        // Gather handles
        let mut regular: Vec<Handle> = Vec::new();
        let mut ms_handle = Handle::NULL;
        let ps_handle = self.paper_space_block_handle;

        for br in self.document.block_records.iter() {
            if br.name.eq_ignore_ascii_case("*Model_Space") {
                ms_handle = br.handle;
            }
        }
        regular.extend(control_order(self.document, ps_handle).map(|br| br.handle));

        // Count excludes model/paper space
        self.writer.write_bit_long(regular.len() as i32);

        for h in &regular {
            self.writer
                .write_handle(DwgReferenceType::SoftOwnership, h.value());
        }

        // *Model_Space, *Paper_Space (hard owner)
        self.writer
            .write_handle(DwgReferenceType::HardOwnership, ms_handle.value());
        self.writer
            .write_handle(DwgReferenceType::HardOwnership, ps_handle.value());

        self.register_object(table_handle);
    }

    /// STYLE_CONTROL
    fn write_text_style_control(&mut self) {
        let handles: Vec<Handle> = self.document.text_styles.iter().map(|s| s.handle).collect();
        self.write_table_control(
            self.document.text_styles.handle(),
            common::OBJ_STYLE_CONTROL,
            &handles,
        );
    }

    /// LTYPE_CONTROL — special: excludes ByLayer/ByBlock from count.
    fn write_ltype_control(&mut self) {
        let table_handle = self.document.line_types.handle();
        self.write_common_non_entity_data(
            common::OBJ_LTYPE_CONTROL,
            table_handle,
            Handle::NULL,
            &[],
            &None,
        );

        let mut regular = Vec::new();
        let mut byblock_handle = Handle::NULL;
        let mut bylayer_handle = Handle::NULL;

        for lt in self.document.line_types.iter() {
            if lt.name.eq_ignore_ascii_case("ByBlock") {
                byblock_handle = lt.handle;
            } else if lt.name.eq_ignore_ascii_case("ByLayer") {
                bylayer_handle = lt.handle;
            } else {
                regular.push(lt.handle);
            }
        }

        self.writer.write_bit_long(regular.len() as i32);
        for h in &regular {
            self.writer
                .write_handle(DwgReferenceType::SoftOwnership, h.value());
        }
        // ByBlock, ByLayer (hard owner)
        self.writer
            .write_handle(DwgReferenceType::HardOwnership, byblock_handle.value());
        self.writer
            .write_handle(DwgReferenceType::HardOwnership, bylayer_handle.value());

        self.register_object(table_handle);
    }

    /// DIMSTYLE_CONTROL — R2000+ also stores a list of hard pointers.
    fn write_dimstyle_control(&mut self) {
        let styles = &self.document.dim_styles;
        let table_handle = styles.handle();

        self.write_common_non_entity_data(
            common::OBJ_DIMSTYLE_CONTROL,
            table_handle,
            Handle::NULL,
            &[],
            &None,
        );

        self.writer.write_bit_long(styles.len() as i32);
        for style in styles.iter() {
            self.writer
                .write_handle(DwgReferenceType::SoftOwnership, style.handle.value());
        }

        if self.version.r2000_plus() {
            let mut count = 0;
            for &handle in &self.document.header.dimstyle_control_pointers {
                if !handle.is_null() && styles.iter().any(|style| style.handle == handle) {
                    self.writer
                        .write_handle(DwgReferenceType::HardPointer, handle.value());
                    count += 1;
                    if count == u8::MAX {
                        break;
                    }
                }
            }
            // The main stream's count byte precedes both lists in the handle stream.
            self.writer.write_byte(count);
        }

        self.register_object(table_handle);
    }

    /// VPENT_HDR_CONTROL — R13-R2000 only.
    /// Viewport entity header table control.
    /// The header section references this via hard-ownership handle.
    fn write_vpent_hdr_control(&mut self) {
        let table_handle = self.document.vx_table.handle();
        if table_handle.is_null() {
            return;
        }

        let mut handles = self.document.vx_control_entries.clone();
        for record in self.document.vx_table.iter() {
            if !handles.contains(&record.handle) {
                handles.push(record.handle);
            }
        }

        self.write_common_non_entity_data(
            common::OBJ_VPENT_HDR_CONTROL,
            table_handle,
            Handle::NULL,
            &[],
            &None,
        );
        self.writer.write_bit_short(handles.len() as i16);
        for handle in &handles {
            self.writer
                .write_handle(DwgReferenceType::SoftOwnership, handle.value());
        }
        self.register_object(table_handle);
    }

    // ── Table entry writers ─────────────────────────────────────────

    fn write_vx_entries(&mut self) {
        let entries: Vec<_> = self.document.vx_table.iter().cloned().collect();
        for entry in &entries {
            self.write_vx_entry(entry);
        }
    }

    fn write_vx_entry(&mut self, entry: &crate::tables::VxTableRecord) {
        self.write_common_non_entity_data(
            common::OBJ_VPENT_HDR,
            entry.handle,
            self.document.vx_table.handle(),
            &[],
            &None,
        );

        self.writer.write_variable_text(&entry.name);
        self.writer.write_bit(entry.is_xref_reference);
        self.writer
            .write_bit_short(if entry.is_xref_resolved { 256 } else { 0 });
        self.writer.write_bit(entry.is_xref_dependent);
        self.writer.write_bit(entry.is_on);
        self.writer
            .write_handle(DwgReferenceType::HardPointer, entry.xref_handle.value());
        self.writer
            .write_handle(DwgReferenceType::SoftPointer, entry.viewport.value());
        self.writer
            .write_handle(DwgReferenceType::HardPointer, entry.previous_entry.value());
        self.register_object(entry.handle);
    }

    fn write_layer_entries(&mut self) {
        let entries: Vec<_> = self.document.layers.iter().cloned().collect();
        for layer in &entries {
            self.write_layer(layer);
        }
    }

    /// The data under `AcCmTransparency` for this layer's record, one stretch
    /// for each that the document holds; an empty one is not written. No
    /// stretch at all where the data is written as any application's is.
    ///
    /// Only a number that leads the first stretch is the layer's transparency.
    /// More than one number says the same transparency, so the number is kept
    /// while the layer still is what the reader takes from it, and gives way to
    /// the crate's own number otherwise. Data that no number leads gets the
    /// crate's own at its head, unless the layer is opaque. Everything else in
    /// the data stays in its order, numbers further on included.
    fn layer_transparency_eed(&self, layer: &crate::tables::Layer) -> Vec<(u64, Vec<u8>)> {
        use crate::types::Transparency;
        use crate::xdata::XDataValue;
        const APPLICATION: &str = "AcCmTransparency";

        let Some(app) = self.document.app_ids.get(APPLICATION) else {
            return Vec::new();
        };
        let app = app.handle.value();
        let data = self.document.object_xdata(layer.handle);
        let mut stretches = self.layer_eed_stretches(layer, data, APPLICATION, app);

        // A first stretch of which nothing can be written leaves the lead to
        // a later one, whose number is not the layer's.
        let first = stretches.iter().position(|(_, data)| !data.is_empty());
        let lead = match first.map(|index| stretches[index].1.as_slice()) {
            Some([71, a, b, c, d, ..]) => Some(i32::from_le_bytes([*a, *b, *c, *d])),
            _ => None,
        };
        let says = lead.map_or(Transparency::OPAQUE, Transparency::of_layer_number);
        if says != layer.transparency {
            let own_number = layer.transparency.to_dxf_value().to_le_bytes();
            if stretches.is_empty() {
                stretches.push((app, Vec::new()));
            }
            let index = first.unwrap_or(0);
            let app = stretches[index].0;
            let data = &mut stretches[index].1;
            if lead.is_some() && index == 0 {
                data[1..5].copy_from_slice(&own_number);
            } else {
                let own_number = std::iter::once(71).chain(own_number);
                // The size of a stretch is a signed 16-bit number. A full one
                // that was read stays, and the number gets a stretch of its own
                // before it.
                let is_full = data.len() + 5 > i16::MAX as usize;
                if is_full && self.has_stored_eed(layer.handle, APPLICATION) {
                    stretches.insert(index, (app, own_number.collect()));
                } else {
                    if is_full {
                        self.cut_eed(APPLICATION, EedCut::Whole(data.len() + 5));
                        data.clear();
                    }
                    data.splice(0..0, own_number);
                }
            }
        } else if !self.document.eed_by_handle.contains_key(&layer.handle) {
            // Data without a number keeps its place among the applications of
            // a layer that was not read, if it is written there just the same.
            let mut record = crate::xdata::ExtendedDataRecord::new(APPLICATION);
            record.values = self
                .existing_xdata_values(layer.handle, APPLICATION)
                .unwrap_or_default();
            let has_number = record
                .values
                .iter()
                .any(|item| matches!(item, XDataValue::Integer32(_)));
            if !has_number
                && stretches.len() == 1
                && self
                    .encode_xdata_record(&record)
                    .is_some_and(|(_, bytes)| bytes == stretches[0].1)
            {
                return Vec::new();
            }
        }
        stretches
    }

    /// The stretches of data an application has on a layer, as the written
    /// format stores them, each at the place it has among those that were
    /// read, and under the registration of the application it was read under:
    /// a drawing can have two. `app` is the one for the others. A stretch of
    /// which nothing can be written is empty.
    ///
    /// The bytes that were read are used wherever their items are still those
    /// of `data`, the records of the layer, or `data` holds none, and text is
    /// stored alike. Bytes from the first item that does not decode on may hold
    /// text: they stay where text is stored alike and are left out where it is
    /// not. Of several stretches those go whose records a caller took out.
    fn layer_eed_stretches(
        &self,
        layer: &crate::tables::Layer,
        data: Option<&crate::xdata::ExtendedData>,
        application: &str,
        app: u64,
    ) -> Vec<(u64, Vec<u8>)> {
        use crate::xdata::XDataValue;

        let source_version = self.document.dwg_source_version.unwrap_or(self.dxf_version);
        let source_wide = source_version >= DxfVersion::AC1021;
        let same_text_storage = source_wide == self.version.r2007_plus();
        let decode = |bytes: &[u8]| {
            crate::io::dwg::eed_codec::decode_values(bytes, source_wide, |handle| {
                self.document
                    .layers
                    .iter()
                    .find(|layer| layer.handle.value() == handle)
                    .map(|layer| layer.name.clone())
            })
        };

        let apps = crate::io::dwg::standing_eed::registrations(self.document, application);
        let read: Vec<_> = self
            .document
            .eed_by_handle
            .get(&layer.handle)
            .into_iter()
            .flatten()
            .filter(|(handle, bytes)| apps.contains(handle) && !bytes.is_empty())
            .map(|(handle, bytes)| (*handle, bytes, decode(bytes)))
            .collect();
        let records = data.map_or(&[][..], |data| data.records());
        let held: Vec<usize> =
            data.into_iter().flat_map(|data| data.indices_of(application)).collect();
        let taken_out: Vec<usize> =
            data.into_iter().flat_map(|data| data.taken_out(application)).collect();
        let items_of = |record: usize| records[record].values.as_slice();
        // Bytes that do not decode are written, and items put beside them are
        // not, as in any application's data. They give way to items that hold
        // a number or have to take one, and where they cannot be written.
        let decoded = read.iter().filter(|(_, _, items)| items.is_some()).count();
        // An only one stays without its record, as any application's does.
        let bytes_alone = held.is_empty() && (taken_out.is_empty() || decoded == 1);
        let undecoded = decoded < read.len();
        let undecoded_give_way = held.len() > decoded
            && (!same_text_storage
                || !layer.transparency.is_opaque()
                || held.iter().any(|record| {
                    items_of(*record).iter().any(|item| matches!(item, XDataValue::Integer32(_)))
                }));
        let mut beside = held.iter().skip(decoded).map(|record| items_of(*record));
        let mut standing =
            crate::io::dwg::standing_eed::pair(decoded, &held, &taken_out).into_iter();

        let mut stretch = |bytes: &[u8], items: &Option<Vec<XDataValue>>| match items {
            Some(items) => {
                let current = if bytes_alone {
                    Some(items.as_slice())
                } else {
                    standing.next().flatten().map(items_of)
                };
                match current {
                    Some(current) if same_text_storage && are_same_items(current, items) => {
                        bytes.to_vec()
                    }
                    Some(current) => self.encode_eed_items(application, current),
                    None => Vec::new(),
                }
            }
            None if undecoded_give_way => beside
                .next()
                .map_or_else(Vec::new, |items| self.encode_eed_items(application, items)),
            None if same_text_storage => bytes.to_vec(),
            None => self.encode_eed_items(application, &leading_eed_items(bytes, decode)),
        };
        let mut stretches: Vec<(u64, Vec<u8>)> =
            read.iter().map(|(app, bytes, items)| (*app, stretch(bytes, items))).collect();
        if undecoded_give_way || !undecoded {
            stretches.extend(beside.map(|items| (app, self.encode_eed_items(application, items))));
        }
        stretches
    }

    /// Items as the written format stores them. Encoded through the EED codec
    /// rather than by hand: a DWG string carries a length and a code page, and
    /// from R2007 it is UTF-16.
    ///
    /// Ends before the first item that the format cannot state the size of: a
    /// text longer than its length field, or one item too many for the size of
    /// the whole.
    fn encode_eed_items(&self, application: &str, items: &[crate::xdata::XDataValue]) -> Vec<u8> {
        use crate::xdata::XDataValue;

        let mut data = Vec::new();
        let mut record = crate::xdata::ExtendedDataRecord::new(application);
        for item in items {
            let bytes = match item {
                // The codec stores binary data in pieces, and no piece for none.
                XDataValue::BinaryData(binary) if binary.is_empty() => vec![4, 0],
                _ => {
                    record.values.clear();
                    record.values.push(item.clone());
                    let Some((_, bytes)) = self.encode_xdata_record(&record) else {
                        break;
                    };
                    bytes
                }
            };
            // Before R2007 one byte holds a text's length, behind it stand
            // two for the code page.
            if matches!(item, XDataValue::String(_))
                && !self.version.r2007_plus()
                && bytes.len() > 4 + usize::from(u8::MAX)
            {
                break;
            }
            if data.len() + bytes.len() > i16::MAX as usize {
                self.cut_eed(application, EedCut::Whole(data.len() + bytes.len()));
                break;
            }
            data.extend(bytes);
        }
        data
    }

    /// Whether one of the texts is longer than its length field can say: before
    /// R2007 that is one byte.
    fn has_text_too_long(&self, values: &[crate::xdata::XDataValue]) -> bool {
        self.text_too_long(values).is_some()
    }

    /// The bytes of the first such text.
    fn text_too_long(&self, values: &[crate::xdata::XDataValue]) -> Option<usize> {
        if self.version.r2007_plus() {
            return None;
        }
        let code_page =
            crate::io::dxf::code_page::dwg_code_page_index(&self.document.header.code_page);
        let encoding = crate::io::dxf::code_page::encoding_from_dwg_code_page(code_page);
        library_eed::texts(values).find_map(|text| {
            let bytes = crate::io::dxf::code_page::encode_legacy_string(text, encoding).len();
            (bytes > usize::from(u8::MAX)).then_some(bytes)
        })
    }

    /// Tell of a block of the record being written what has no room in it.
    fn cut_eed(&self, application: &str, cut: EedCut) {
        self.eed_cut.get_or_init(|| (application.to_string(), cut));
    }

    /// Put what was told of the record just written under its handle.
    fn refuse_cut_eed(&mut self, handle: Handle) {
        let refused = self.take_cut_eed(handle);
        self.refused_eed.extend(refused);
    }

    fn take_cut_eed(&mut self, handle: Handle) -> Option<RefusedEed> {
        self.eed_cut.take().map(|(application, cut)| RefusedEed { handle, application, cut })
    }

    /// The stretches of data under the description's application where one of
    /// its texts is too long: such a stretch ends before that text, unless it
    /// goes out as it was read. `changed` is what a changed description makes
    /// of the two texts.
    fn layer_description_stretches(
        &self,
        layer: &crate::tables::Layer,
        app: u64,
        changed: Option<Vec<crate::xdata::XDataValue>>,
    ) -> Vec<(u64, Vec<u8>)> {
        use crate::tables::layer::LAYER_DESCRIPTION_APP;
        use crate::xdata::ExtendedDataRecord;

        let mut data = self.document.object_xdata(layer.handle).cloned().unwrap_or_default();
        if data.get_record(LAYER_DESCRIPTION_APP).is_none()
            && data.taken_out(LAYER_DESCRIPTION_APP).next().is_none()
        {
            for values in self.existing_xdata_records(layer.handle, LAYER_DESCRIPTION_APP) {
                let mut record = ExtendedDataRecord::new(LAYER_DESCRIPTION_APP);
                record.values = values.into_owned();
                data.add_record(record);
            }
        }
        if let Some(changed) = changed {
            let mut record = ExtendedDataRecord::new(LAYER_DESCRIPTION_APP);
            record.values = changed;
            data.merge_modeled_in_place(record, |values| {
                library_eed::description_in(values).is_some()
            });
        }
        self.layer_eed_stretches(layer, Some(&data), LAYER_DESCRIPTION_APP, app)
    }

    /// The data under the description's application that a layer's record gets
    /// in the place of what was read: a block with the description where that
    /// has changed, or, where a text is too long, every stretch.
    ///
    /// A description is stored as two strings of which the second is the text.
    /// Encoded through the EED codec rather than by hand: a DWG string carries
    /// a length and a code page, and from R2007 it is UTF-16.
    fn layer_description_eed(
        &self,
        layer: &crate::tables::Layer,
    ) -> (Option<EedBlock>, Vec<EedBlock>) {
        let Some(app) = self.document.app_ids.get(crate::tables::layer::LAYER_DESCRIPTION_APP) else {
            return (None, Vec::new());
        };
        let stored = self.existing_xdata_records(
            layer.handle,
            crate::tables::layer::LAYER_DESCRIPTION_APP,
        );
        let holding = stored
            .iter()
            .find(|values| library_eed::description_in(values).is_some());
        let changed = crate::tables::layer::changed_description(
            holding.map_or(&[], AsRef::as_ref),
            &layer.description,
        );
        let app = app.handle.value();
        if stored.iter().map(AsRef::as_ref).chain(changed.as_ref().map(|values| values.as_slice()))
            .any(|values| self.has_text_too_long(values))
        {
            return (None, self.layer_description_stretches(layer, app, changed.map(Vec::from)));
        }
        let description = changed.map(|values| {
            let code_page = crate::io::dxf::code_page::dwg_code_page_index(
                &self.document.header.code_page,
            );
            let encoding =
                crate::io::dxf::code_page::encoding_from_dwg_code_page(code_page);
            let bytes = crate::io::dwg::eed_codec::encode_values_with_encoding(
                self.version.r2007_plus(),
                &values,
                encoding,
                code_page,
                |_| 0,
            );
            (app, bytes)
        });
        (description, Vec::new())
    }

    fn write_layer(&mut self, layer: &crate::tables::Layer) {
        let mut stored_eed = self.layer_transparency_eed(layer);
        let (description_eed, stretches) = self.layer_description_eed(layer);
        stored_eed.extend(stretches);
        self.write_common_non_entity_data_stored_eed(
            common::OBJ_LAYER,
            layer.handle,
            self.document.layers.handle(),
            &[],
            &None,
            description_eed.into_iter().collect(),
            &stored_eed,
        );

        // Entry name
        self.writer.write_variable_text(&layer.name);

        let is_used = self.was_used(&self.document.layers, layer.handle);
        self.write_xref_table_flags(is_used, false, layer.flags.xref_dependent);

        if self.version.r2000_plus() {
            let lw_index = layer.line_weight.to_dwg_index() as i16;
            let mut values: i16 = (lw_index & 0x1F) << 5; // lineweight in bits 5..9

            if layer.flags.frozen {
                values |= 0b0001;
            }
            // "off" flag goes in bit 1 (inverted: on → bit clear)
            if layer.flags.off {
                values |= 0b0010;
            }
            if layer.flags.frozen_in_new_viewport {
                values |= 0b0100;
            }
            if layer.flags.locked {
                values |= 0b1000;
            }
            if layer.is_plottable {
                values |= 0b10000;
            }
            self.writer.write_bit_short(values);
        } else {
            self.writer.write_bit(layer.flags.frozen);
            self.writer.write_bit(layer.flags.off); // off flag (0=on, 1=off, same as R2000+)
            self.writer.write_bit(layer.flags.frozen_in_new_viewport);
            self.writer.write_bit(layer.flags.locked);
        }

        // Color (CMC)
        self.writer.write_cm_color_with_names(
            &layer.color,
            layer.color_name.as_deref(),
            layer.book_name.as_deref(),
        );

        // External reference block handle
        self.writer.write_handle(
            DwgReferenceType::HardPointer,
            layer.xref_block_record_handle.value(),
        );

        if self.version.r2000_plus() {
            // Plotstyle handle
            self.writer.write_handle(
                DwgReferenceType::HardPointer,
                layer.plotstyle_handle.value(),
            );
        }

        if self.version.r2007_plus() {
            // Material handle
            let material = if self.is_writable_object(&layer.material) {
                layer.material
            } else {
                Handle::NULL
            };
            self.writer
                .write_handle(DwgReferenceType::HardPointer, material.value());
        }

        // Linetype handle — look up by name
        let lt_handle = self
            .document
            .line_types
            .get(&layer.line_type)
            .map(|lt| lt.handle)
            .unwrap_or(Handle::NULL);
        self.writer
            .write_handle(DwgReferenceType::HardPointer, lt_handle.value());

        if self.version.r2013_plus(self.dxf_version) {
            // Visual style, as it was read while it is one still
            let read = self.document.layers.note(layer.handle).visual_style;
            let is_kept = self.is_format_read()
                && matches!(self.document.objects.get(&read), Some(ObjectType::VisualStyle(_)));
            let visual_style = if is_kept { read } else { Handle::NULL };
            self.writer.write_handle(DwgReferenceType::HardPointer, visual_style.value());
        }

        self.register_object(layer.handle);
    }

    fn write_text_style_entries(&mut self) {
        let entries: Vec<_> = self
            .document
            .text_styles
            .iter().cloned()
            .collect();
        let shape_files = crate::io::dwg::dwg_writer::unnamed_shape_styles(self.document);
        for style in &entries {
            self.write_text_style(style, shape_files.contains(&style.handle));
        }
    }

    /// `as_shape_file`: an unnamed STYLE that linetype shape segments draw
    /// from, written with the shape-file flag (#370).
    fn write_text_style(&mut self, style: &crate::tables::TextStyle, as_shape_file: bool) {
        let mut eed: Vec<(u64, Vec<u8>)> = self
            .annotative_eed_block_for_handle(style.handle, style.annotative)
            .into_iter()
            .collect();
        // The TrueType typeface goes in `ACAD` EED; the record has no field.
        // While the stored block says what the fields say, it goes out by its
        // bytes. Once they differ the fields win, also where a caller took the
        // name away.
        let records = self.standing_xdata_records(style.handle, "ACAD");
        let stored = records.iter().find_map(|values| library_eed::typeface_in(values));
        let is_changed = stored != Some((style.true_type_font.as_str(), style.true_type_font_flags));
        let is_named = !style.true_type_font.trim().is_empty()
            || (stored.is_some() && self.has_stored_eed(style.handle, "ACAD"));
        if is_changed && is_named {
            if let Some(app) = self.document.app_ids.get("ACAD") {
                let name = crate::xdata::XDataValue::String(style.true_type_font.trim().to_string());
                if let Some(bytes) = self.text_too_long(&[name]) {
                    self.cut_eed("ACAD", EedCut::Text(bytes));
                }
                eed.push((
                    app.handle.value(),
                    crate::io::dwg::typeface_eed::encode(
                        self.version.r2007_plus(),
                        style.true_type_font.trim(),
                        style.true_type_font_flags,
                        crate::io::dxf::code_page::dwg_code_page_index(
                            &self.document.header.code_page,
                        ),
                    ),
                ));
            }
        }
        self.write_common_non_entity_data_eed(
            common::OBJ_STYLE,
            style.handle,
            self.document.text_styles.handle(),
            &[],
            &None,
            eed,
        );

        // Entry name
        self.writer.write_variable_text(&style.name);

        let is_used = self.was_used(&self.document.text_styles, style.handle);
        self.write_xref_table_flags(is_used, false, style.xref_dependent);

        // Shape file flag
        self.writer.write_bit(style.is_shape_file || as_shape_file);
        // Vertical flag
        self.writer.write_bit(style.is_vertical);

        // Fixed height
        self.writer.write_bit_double(style.height);
        // Width factor
        self.writer.write_bit_double(style.width_factor);
        // Oblique angle
        self.writer.write_bit_double(style.oblique_angle);
        // Generation (mirror flags: 2 = backward, 4 = upside down)
        let generation = (if style.flags.backward { 2u8 } else { 0 })
            | (if style.flags.upside_down { 4u8 } else { 0 });
        self.writer.write_byte(generation);
        // Last height: above 0, or as it was read while the style has it still
        let read = self.document.text_styles.note(style.handle).last_height;
        let last_height = read
            .filter(|read| self.is_format_read() && read.to_bits() == style.last_height.to_bits())
            .unwrap_or_else(|| style.effective_last_height());
        if last_height.to_bits() == (-0.0_f64).to_bits() {
            // The short form of 0 has no sign.
            self.writer.write_2bits(0);
            self.writer.write_raw_double(last_height);
        } else {
            self.writer.write_bit_double(last_height);
        }
        // Font name
        self.writer.write_variable_text(&style.font_file);
        // Big font name
        self.writer.write_variable_text(&style.big_font_file);

        // External reference block handle (hard pointer)
        self.writer.write_handle(
            DwgReferenceType::HardPointer,
            style.xref_block_record_handle.value(),
        );

        self.register_object(style.handle);
    }

    fn write_ltype_entries(&mut self) {
        let entries: Vec<_> = self
            .document
            .line_types
            .iter().cloned()
            .collect();
        for lt in &entries {
            self.write_line_type(lt);
        }
    }

    fn write_line_type(&mut self, ltype: &LineType) {
        self.write_common_non_entity_data(
            common::OBJ_LTYPE,
            ltype.handle,
            self.document.line_types.handle(),
            &[],
            &None,
        );

        // Entry name
        self.writer.write_variable_text(&ltype.name);
        // Xref-dependent flag (linetypes that came in through an xref keep it,
        // otherwise AUDIT renames every "xref|name" record).
        let is_used = self.was_used(&self.document.line_types, ltype.handle);
        self.write_xref_table_flags(is_used, false, ltype.xref_dependent);
        // Description
        self.writer.write_variable_text(&ltype.description);
        // Pattern length
        self.writer.write_bit_double(self.document.line_types.written_length(ltype));
        let read = self.document.dwg_read_notes.line_types.get(&ltype.handle).filter(|_| self.is_format_read());
        // Alignment
        self.writer.write_byte(read.map_or(b'A', |read| read.record.alignment));
        // Num dashes
        self.writer.write_byte(ltype.elements.len() as u8);

        let encoded;
        // The texts read are written while they say the same in the drawing's code page.
        let is_as_read = |read: &&LineTypeAsRead| {
            read.elements == ltype.elements
                && (self.version.r2007_plus() || read.record.says_its_texts_in(self.writer.legacy_encoding()))
        };
        let (segments, text_area) = match read.filter(is_as_read) {
            Some(read) => (&read.record.segments, &read.record.text_area),
            None => {
                encoded = self.encoded_dashes(ltype, read);
                (&encoded.0, &encoded.1)
            }
        };
        for segment in segments {
            self.writer.write_bit_double(segment.length);
            self.writer.write_bit_short(segment.shape_number);
            self.writer.write_raw_double(segment.offset_x);
            self.writer.write_raw_double(segment.offset_y);
            self.writer.write_bit_double(segment.scale);
            self.writer.write_bit_double(segment.rotation);
            self.writer.write_bit_short(segment.dwg_flags);
        }

        // R2004- always carries 256 encoded bytes. R2007+ carries 512
        // UTF-16LE bytes only when at least one text segment exists.
        for byte in text_area.iter().flatten() {
            self.writer.write_byte(*byte);
        }

        // External reference block handle
        self.writer.write_handle(
            DwgReferenceType::HardPointer,
            ltype.xref_block_record_handle.value(),
        );

        // Shape file handles for each segment
        for seg in &ltype.elements {
            let sh = seg.complex.as_ref().map_or(0, |cx| cx.style_handle.value());
            self.writer.write_handle(DwgReferenceType::HardPointer, sh);
        }

        self.register_object(ltype.handle);
    }

    /// The elements of a line type as a record holds them, and the area for their
    /// texts where it has one. One without a text that is where it was `read` and
    /// as it was keeps the record's own numbers.
    fn encoded_dashes(&self, ltype: &LineType, read: Option<&LineTypeAsRead>) -> (Vec<LinetypeSegment>, Option<Vec<u8>>) {
        let unicode_text = self.version.r2007_plus();
        let mut text_area = if unicode_text {
            ltype
                .elements
                .iter()
                .any(|seg| seg.complex.as_ref().is_some_and(|cx| cx.is_text()))
                .then(|| vec![0u8; 512])
        } else {
            Some(vec![0u8; 256])
        };
        let mut text_cursor = if self.dxf_version <= DxfVersion::AC1014 {
            1usize
        } else {
            0usize
        };
        let mut segments = Vec::with_capacity(ltype.elements.len());

        for seg in &ltype.elements {
            let c = seg.complex.as_ref();
            let flags = if let Some(cx) = c {
                let mut f: i16 = cx.source_flags as i16;
                f &= !(0x01 | 0x02 | 0x04 | 0x08);
                if cx.is_absolute_rotation() {
                    f |= 0x01;
                }
                if cx.is_upright() {
                    f |= 0x08;
                }
                if cx.is_text() {
                    f |= 0x02;
                }
                if cx.is_shape() {
                    f |= 0x04;
                }
                f
            } else {
                0
            };

            let mut shape_number = c.and_then(|cx| cx.shape_number()).unwrap_or(0);
            if let (Some(cx), Some(area)) = (c, text_area.as_mut()) {
                if let Some(text) = cx.text().filter(|text| !text.is_empty()) {
                    let bytes = if unicode_text {
                        text.encode_utf16()
                            .flat_map(u16::to_le_bytes)
                            .collect::<Vec<_>>()
                    } else {
                        self.writer.encode_legacy_text(text)
                    };
                    let terminator_len = if unicode_text { 2 } else { 1 };
                    if text_cursor + bytes.len() + terminator_len <= area.len() {
                        // R2007+ counts the offset in UTF-16 code units, earlier versions in bytes
                        shape_number = (if unicode_text { text_cursor / 2 } else { text_cursor }) as i16;
                        area[text_cursor..text_cursor + bytes.len()].copy_from_slice(&bytes);
                        text_cursor += bytes.len() + terminator_len;
                    } else {
                        shape_number = 0;
                    }
                }
            }
            segments.push(LinetypeSegment {
                length: seg.length,
                shape_number,
                offset_x: c.map_or(0.0, |cx| cx.offset[0]),
                offset_y: c.map_or(0.0, |cx| cx.offset[1]),
                scale: c.map_or(1.0, |cx| cx.scale),
                rotation: c.map_or(0.0, |cx| cx.rotation),
                dwg_flags: flags,
                text: String::new(),
            });
        }
        if let Some(read) = read {
            let stated = read.elements.iter().zip(&read.record.segments);
            for ((segment, element), (was, stated)) in segments.iter_mut().zip(&ltype.elements).zip(stated) {
                if element == was && !element.complex.as_ref().is_some_and(|complex| complex.is_text()) {
                    segment.clone_from(stated);
                }
            }
        }
        (segments, text_area)
    }

    fn write_view_entries(&mut self) {
        let entries: Vec<_> = self.document.views.iter().cloned().collect();
        for view in &entries {
            self.write_view(view);
        }
    }

    fn write_view(&mut self, view: &crate::tables::View) {
        self.write_common_non_entity_data(
            common::OBJ_VIEW,
            view.handle,
            self.document.views.handle(),
            &[],
            &None,
        );

        self.writer.write_variable_text(&view.name);
        self.write_xref_table_flags(view.xref_reference, view.xref_resolved, view.xref_dependent);

        self.writer.write_bit_double(view.height);
        self.writer.write_bit_double(view.width);
        self.writer.write_2raw_double(crate::types::Vector2 {
            x: view.center.x,
            y: view.center.y,
        });
        self.writer.write_3bit_double(view.target);
        self.writer.write_3bit_double(view.direction);
        self.writer.write_bit_double(view.twist_angle);
        self.writer.write_bit_double(view.lens_length);
        self.writer.write_bit_double(view.front_clip);
        self.writer.write_bit_double(view.back_clip);

        // View mode (4 bits)
        self.writer.write_bit(view.perspective);
        self.writer.write_bit(view.front_clipping);
        self.writer.write_bit(view.back_clipping);
        // Set when the front clip is at the eye: the opposite of DXF bit 16.
        self.writer.write_bit(!view.front_clip_at_eye);

        if self.version.r2000_plus() {
            self.writer.write_byte(view.render_mode.to_value() as u8);
        }

        if self.version.r2007_plus() {
            self.writer.write_bit(view.use_default_lights);
            self.writer.write_byte(view.default_lighting_type as u8);
            self.writer.write_bit_double(view.brightness);
            self.writer.write_bit_double(view.contrast);
            self.writer.write_cm_color(&view.ambient_color);
        }

        self.writer.write_bit(view.paper_space);

        if self.version.r2000_plus() {
            self.writer.write_bit(view.ucs_associated);
            if view.ucs_associated {
                self.writer.write_3bit_double(view.ucs_origin);
                self.writer.write_3bit_double(view.ucs_x_axis);
                self.writer.write_3bit_double(view.ucs_y_axis);
                self.writer.write_bit_double(view.ucs_elevation);
                self.writer.write_bit_short(view.ucs_ortho_type);
            }
        }

        if self.version.r2007_plus() {
            self.writer.write_bit(view.camera_plottable);
        }

        self.writer
            .write_handle(DwgReferenceType::HardPointer, view.xref_handle.value());

        if self.version.r2007_plus() {
            self.writer.write_handle(
                DwgReferenceType::SoftPointer,
                view.background_handle.value(),
            );
            self.writer.write_handle(
                DwgReferenceType::HardPointer,
                view.visual_style_handle.value(),
            );
            self.writer
                .write_handle(DwgReferenceType::HardOwnership, view.sun_handle.value());
        }

        if self.version.r2000_plus() && view.ucs_associated {
            self.writer
                .write_handle(DwgReferenceType::HardPointer, view.named_ucs_handle.value());
            self.writer
                .write_handle(DwgReferenceType::HardPointer, view.base_ucs_handle.value());
        }

        if self.version.r2007_plus() {
            self.writer.write_handle(
                DwgReferenceType::SoftPointer,
                view.live_section_handle.value(),
            );
        }

        self.register_object(view.handle);
    }

    fn write_ucs_entries(&mut self) {
        let entries: Vec<_> = self.document.ucss.iter().cloned().collect();
        for ucs in &entries {
            self.write_ucs(ucs);
        }
    }

    fn write_ucs(&mut self, ucs: &crate::tables::Ucs) {
        self.write_common_non_entity_data(
            common::OBJ_UCS,
            ucs.handle,
            self.document.ucss.handle(),
            &[],
            &None,
        );

        self.writer.write_variable_text(&ucs.name);
        self.write_xref_table_flags(ucs.xref_reference, ucs.xref_resolved, ucs.xref_dependent);

        self.writer.write_3bit_double(ucs.origin);
        self.writer.write_3bit_double(ucs.x_axis);
        self.writer.write_3bit_double(ucs.y_axis);

        if self.version.r2000_plus() {
            self.writer.write_bit_double(ucs.elevation);
            self.writer.write_bit_short(ucs.ortho_view_type);
            self.writer.write_bit_short(ucs.ortho_type);
        }

        self.writer
            .write_handle(DwgReferenceType::HardPointer, ucs.xref_handle.value());

        if self.version.r2000_plus() {
            self.writer
                .write_handle(DwgReferenceType::HardPointer, ucs.base_ucs_handle.value());
            self.writer
                .write_handle(DwgReferenceType::HardPointer, ucs.named_ucs_handle.value());
        }

        self.register_object(ucs.handle);
    }

    fn write_vport_entries(&mut self) {
        let entries: Vec<_> = self.document.vports.iter().cloned().collect();
        for vp in &entries {
            self.write_vport(vp);
        }
    }

    fn write_vport(&mut self, vport: &crate::tables::VPort) {
        self.write_common_non_entity_data(
            common::OBJ_VPORT,
            vport.handle,
            self.document.vports.handle(),
            &[],
            &None,
        );

        // Common: Entry name TV 2
        self.writer.write_variable_text(&vport.name);
        self.write_xref_table_flags(
            vport.xref_reference,
            vport.xref_resolved,
            vport.xref_dependent,
        );

        // View height BD 40
        self.writer.write_bit_double(vport.view_height);
        // Aspect ratio BD 41 — DWG stores aspect_ratio * view_height
        // (R13 quirk; reader divides by view_height to get actual ratio)
        self.writer
            .write_bit_double(vport.aspect_ratio * vport.view_height);
        // View Center 2RD 12
        self.writer.write_2raw_double(crate::types::Vector2 {
            x: vport.view_center.x,
            y: vport.view_center.y,
        });
        // View target 3BD 17
        self.writer.write_3bit_double(vport.view_target);
        // View dir 3BD 16
        self.writer.write_3bit_double(vport.view_direction);
        // View twist BD 51
        self.writer.write_bit_double(vport.view_twist);
        // Lens length BD 42
        self.writer.write_bit_double(vport.lens_length);
        // Front clip BD 43
        self.writer.write_bit_double(vport.front_clip);
        // Back clip BD 44
        self.writer.write_bit_double(vport.back_clip);

        // View mode X 71 — 4 bits: 0123
        self.writer.write_bit(vport.perspective);
        self.writer.write_bit(vport.front_clipping);
        self.writer.write_bit(vport.back_clipping);
        self.writer.write_bit(vport.front_clip_at_eye);

        // R2000+: Render Mode RC 281
        if self.version.r2000_plus() {
            self.writer.write_byte(vport.render_mode.to_value() as u8);
        }

        // R2007+: lighting
        if self.version.r2007_plus() {
            // Use default lights B 292
            self.writer.write_bit(vport.use_default_lights);
            // Default lighting type RC 282
            self.writer.write_byte(vport.default_lighting_type as u8);
            // Brightness BD 141
            self.writer.write_bit_double(vport.brightness);
            // Contrast BD 142
            self.writer.write_bit_double(vport.contrast);
            // Ambient Color CMC 63
            self.writer.write_cm_color(&vport.ambient_color);
        }

        // Common: Lower left 2RD 10
        self.writer.write_2raw_double(crate::types::Vector2 {
            x: vport.lower_left.x,
            y: vport.lower_left.y,
        });
        // Common: Upper right 2RD 11
        self.writer.write_2raw_double(crate::types::Vector2 {
            x: vport.upper_right.x,
            y: vport.upper_right.y,
        });

        // UCSFOLLOW B 71
        self.writer.write_bit(vport.ucsfollow);
        // Circle zoom BS 72
        self.writer.write_bit_short(vport.circle_zoom);
        // Fast zoom B 73
        self.writer.write_bit(vport.fast_zoom);
        // UCSICON X 74 — 2 individual bits
        self.writer.write_bit(vport.ucsicon_lower);
        self.writer.write_bit(vport.ucsicon_origin);
        // Grid on/off B 76
        self.writer.write_bit(vport.grid_on);
        // Grid spacing 2RD 15
        self.writer.write_2raw_double(crate::types::Vector2 {
            x: vport.grid_spacing.x,
            y: vport.grid_spacing.y,
        });
        // Snap on/off B 75
        self.writer.write_bit(vport.snap_on);
        // Snap style B 77
        self.writer.write_bit(vport.snap_style);
        // Snap isopair BS 78
        self.writer.write_bit_short(vport.snap_isopair);
        // Snap rot BD 50
        self.writer.write_bit_double(vport.snap_rotation);
        // Snap base 2RD 13
        self.writer.write_2raw_double(crate::types::Vector2 {
            x: vport.snap_base.x,
            y: vport.snap_base.y,
        });
        // Snap spacing 2RD 14
        self.writer.write_2raw_double(crate::types::Vector2 {
            x: vport.snap_spacing.x,
            y: vport.snap_spacing.y,
        });

        // R2000+
        if self.version.r2000_plus() {
            self.writer.write_bit(vport.ucs_at_origin);
            self.writer.write_bit(vport.ucs_per_viewport);
            self.writer.write_3bit_double(vport.ucs_origin);
            self.writer.write_3bit_double(vport.ucs_x_axis);
            self.writer.write_3bit_double(vport.ucs_y_axis);
            self.writer.write_bit_double(vport.ucs_elevation);
            self.writer.write_bit_short(vport.ucs_ortho_type);
        }

        // R2007+
        if self.version.r2007_plus() {
            // Grid flags BS 60 — adaptive grid enabled
            self.writer.write_bit_short(vport.grid_flags.to_bits());
            // Grid major BS 61
            self.writer.write_bit_short(vport.grid_major);
        }

        // Common: External reference block handle (hard pointer)
        self.writer
            .write_handle(DwgReferenceType::HardPointer, vport.xref_handle.value());

        // R2007+
        if self.version.r2007_plus() {
            // Background handle H 332 soft pointer (code 4)
            self.writer.write_handle(
                DwgReferenceType::SoftPointer,
                vport.background_handle.value(),
            );
            // Visual Style handle H 348 hard pointer (code 5)
            self.writer.write_handle(
                DwgReferenceType::HardPointer,
                vport.visual_style_handle.value(),
            );
            // Sun handle H 361 hard owner (code 3)
            self.writer
                .write_handle(DwgReferenceType::HardOwnership, vport.sun_handle.value());
        }

        // R2000+
        if self.version.r2000_plus() {
            // Named UCS Handle H 345 hard pointer
            self.writer.write_handle(
                DwgReferenceType::HardPointer,
                vport.named_ucs_handle.value(),
            );
            // Base UCS Handle H 346 hard pointer
            self.writer
                .write_handle(DwgReferenceType::HardPointer, vport.base_ucs_handle.value());
        }

        self.register_object(vport.handle);
    }

    fn write_appid_entries(&mut self) {
        let mut entries: Vec<_> = self.document.app_ids.iter().collect();
        entries.sort_by_key(|app| !app.name.eq_ignore_ascii_case("ACAD"));
        for app in entries {
            self.write_appid(app);
        }
    }

    fn write_appid(&mut self, app: &crate::tables::AppId) {
        self.write_common_non_entity_data(
            common::OBJ_APPID,
            app.handle,
            self.document.app_ids.handle(),
            &[],
            &None,
        );

        self.writer.write_variable_text(&app.file_name());
        self.write_xref_table_flags(app.xref_reference, app.xref_resolved, app.xref_dependent);

        // Unknown byte (group 71)
        self.writer.write_byte(0);

        // A detached block must not leave a dangling hard pointer.
        let block = app.xref_block_record_handle.value();
        let target = if block != 0 && self.live_handles.contains(&block) {
            block
        } else {
            0
        };
        self.writer.write_handle(DwgReferenceType::HardPointer, target);

        self.register_object(app.handle);
    }

    fn write_dimstyle_entries(&mut self) {
        let entries: Vec<_> = self.document.dim_styles.iter().cloned().collect();
        for ds in &entries {
            self.write_dimstyle(ds);
        }
    }

    fn write_dimstyle(&mut self, ds: &crate::tables::DimStyle) {
        let dimclrd_color = ds
            .dimclrd_true_color
            .unwrap_or_else(|| crate::types::Color::from_index(ds.dimclrd));
        let dimclre_color = ds
            .dimclre_true_color
            .unwrap_or_else(|| crate::types::Color::from_index(ds.dimclre));
        let dimclrt_color = ds
            .dimclrt_true_color
            .unwrap_or_else(|| crate::types::Color::from_index(ds.dimclrt));
        let dimtfillclr_color = ds
            .dimtfillclr_true_color
            .unwrap_or_else(|| crate::types::Color::from_index(ds.dimtfillclr));
        let anno = self.annotative_eed_block_for_handle(ds.handle, ds.annotative);
        self.write_common_non_entity_data_eed(
            common::OBJ_DIMSTYLE,
            ds.handle,
            self.document.dim_styles.handle(),
            &[],
            &None,
            anno.into_iter().collect(),
        );

        // Common: Entry name TV 2
        self.writer.write_variable_text(&ds.name);
        self.write_xref_table_flags(ds.xref_reference, ds.xref_resolved, ds.xref_dependent);

        // ── R13/R14 Only: DimStyle fields ───────────────────────────
        // These fields are ONLY written for R13/R14 (not R2000+).
        // Field order matches the reference writeDimensionStyle() R13_14Only block.
        if self.version.r13_14_only() {
            // DIMTOL B 71
            self.writer.write_bit(ds.dimtol);
            // DIMLIM B 72
            self.writer.write_bit(ds.dimlim);
            // DIMTIH B 73
            self.writer.write_bit(ds.dimtih);
            // DIMTOH B 74
            self.writer.write_bit(ds.dimtoh);
            // DIMSE1 B 75
            self.writer.write_bit(ds.dimse1);
            // DIMSE2 B 76
            self.writer.write_bit(ds.dimse2);
            // DIMALT B 170
            self.writer.write_bit(ds.dimalt);
            // DIMTOFL B 172
            self.writer.write_bit(ds.dimtofl);
            // DIMSAH B 173
            self.writer.write_bit(ds.dimsah);
            // DIMTIX B 174
            self.writer.write_bit(ds.dimtix);
            // DIMSOXD B 175
            self.writer.write_bit(ds.dimsoxd);
            // DIMALTD RC 171
            self.writer.write_byte(ds.dimaltd as u8);
            // DIMZIN RC 78
            self.writer.write_byte(ds.dimzin as u8);
            // DIMSD1 B 281
            self.writer.write_bit(ds.dimsd1);
            // DIMSD2 B 282
            self.writer.write_bit(ds.dimsd2);
            // DIMTOLJ RC 283
            self.writer.write_byte(ds.dimtolj as u8);
            // DIMJUST RC 280
            self.writer.write_byte(ds.dimjust as u8);
            // DIMFIT RC 287
            self.writer.write_byte(ds.dimfit as u8);
            // DIMUPT B 288
            self.writer.write_bit(ds.dimupt);
            // DIMTZIN RC 284
            self.writer.write_byte(ds.dimtzin as u8);
            // DIMALTZ RC 285
            self.writer.write_byte(ds.dimaltz as u8);
            // DIMALTTZ RC 286
            self.writer.write_byte(ds.dimalttz as u8);
            // DIMTAD RC 77
            self.writer.write_byte(ds.dimtad as u8);
            // DIMUNIT BS 270
            self.writer.write_bit_short(ds.dimunit);
            // DIMAUNIT BS 275
            self.writer.write_bit_short(ds.dimaunit);
            // DIMDEC BS 271
            self.writer.write_bit_short(ds.dimdec);
            // DIMTDEC BS 272
            self.writer.write_bit_short(ds.dimtdec);
            // DIMALTU BS 273
            self.writer.write_bit_short(ds.dimaltu);
            // DIMALTTD BS 274
            self.writer.write_bit_short(ds.dimalttd);
            // DIMSCALE BD 40
            self.writer.write_bit_double(ds.dimscale);
            // DIMASZ BD 41
            self.writer.write_bit_double(ds.dimasz);
            // DIMEXO BD 42
            self.writer.write_bit_double(ds.dimexo);
            // DIMDLI BD 43
            self.writer.write_bit_double(ds.dimdli);
            // DIMEXE BD 44
            self.writer.write_bit_double(ds.dimexe);
            // DIMRND BD 45
            self.writer.write_bit_double(ds.dimrnd);
            // DIMDLE BD 46
            self.writer.write_bit_double(ds.dimdle);
            // DIMTP BD 47
            self.writer.write_bit_double(ds.dimtp);
            // DIMTM BD 48
            self.writer.write_bit_double(ds.dimtm);
            // DIMTXT BD 140
            self.writer.write_bit_double(ds.dimtxt);
            // DIMCEN BD 141
            self.writer.write_bit_double(ds.dimcen);
            // DIMTSZ BD 142
            self.writer.write_bit_double(ds.dimtsz);
            // DIMALTF BD 143
            self.writer.write_bit_double(ds.dimaltf);
            // DIMLFAC BD 144
            self.writer.write_bit_double(ds.dimlfac);
            // DIMTVP BD 145
            self.writer.write_bit_double(ds.dimtvp);
            // DIMTFAC BD 146
            self.writer.write_bit_double(ds.dimtfac);
            // DIMGAP BD 147
            self.writer.write_bit_double(ds.dimgap);
            // DIMPOST T 3
            self.writer.write_variable_text(&ds.dimpost);
            // DIMAPOST T 4
            self.writer.write_variable_text(&ds.dimapost);
            // DIMBLK T 5
            self.writer.write_variable_text(&ds.dimblk_name);
            // DIMBLK1 T 6
            self.writer.write_variable_text(&ds.dimblk1_name);
            // DIMBLK2 T 7
            self.writer.write_variable_text(&ds.dimblk2_name);
            // DIMCLRD BS 176
            self.writer.write_cm_color(&dimclrd_color);
            // DIMCLRE BS 177
            self.writer.write_cm_color(&dimclre_color);
            // DIMCLRT BS 178
            self.writer.write_cm_color(&dimclrt_color);
        }

        // ── R2000+ DimStyle fields ──────────────────────────────────
        // Field order, data types, and version guards match the reference implementation
        // DwgObjectWriter.writeDimensionStyle() exactly.
        if self.version.r2000_plus() {
            // DIMPOST TV 3
            self.writer.write_variable_text(&ds.dimpost);
            // DIMAPOST TV 4
            self.writer.write_variable_text(&ds.dimapost);
            // DIMSCALE BD 40
            self.writer.write_bit_double(ds.dimscale);
            // DIMASZ BD 41
            self.writer.write_bit_double(ds.dimasz);
            // DIMEXO BD 42
            self.writer.write_bit_double(ds.dimexo);
            // DIMDLI BD 43
            self.writer.write_bit_double(ds.dimdli);
            // DIMEXE BD 44
            self.writer.write_bit_double(ds.dimexe);
            // DIMRND BD 45
            self.writer.write_bit_double(ds.dimrnd);
            // DIMDLE BD 46
            self.writer.write_bit_double(ds.dimdle);
            // DIMTP BD 47
            self.writer.write_bit_double(ds.dimtp);
            // DIMTM BD 48
            self.writer.write_bit_double(ds.dimtm);
        }

        // R2007+
        if self.version.r2007_plus() {
            // DIMFXL BD 49
            self.writer.write_bit_double(ds.dimfxl);
            // DIMJOGANG BD 50 — clamp to valid range [5°..90°]
            self.writer
                .write_bit_double(ds.dimjogang.clamp(0.0873, std::f64::consts::FRAC_PI_2));
            // DIMTFILL BS 69
            self.writer.write_bit_short(ds.dimtfill);
            // DIMTFILLCLR CMC 70
            self.writer.write_cm_color(&dimtfillclr_color);
        }

        // R2000+
        if self.version.r2000_plus() {
            // DIMTOL B 71
            self.writer.write_bit(ds.dimtol);
            // DIMLIM B 72
            self.writer.write_bit(ds.dimlim);
            // DIMTIH B 73
            self.writer.write_bit(ds.dimtih);
            // DIMTOH B 74
            self.writer.write_bit(ds.dimtoh);
            // DIMSE1 B 75
            self.writer.write_bit(ds.dimse1);
            // DIMSE2 B 76
            self.writer.write_bit(ds.dimse2);
            // DIMTAD BS 77
            self.writer.write_bit_short(ds.dimtad);
            // DIMZIN BS 78
            self.writer.write_bit_short(ds.dimzin);
            // DIMAZIN BS 79
            self.writer.write_bit_short(ds.dimazin);
        }

        // R2007+
        if self.version.r2007_plus() {
            // DIMARCSYM BS 90
            self.writer.write_bit_short(ds.dimarcsym);
        }

        // R2000+
        if self.version.r2000_plus() {
            // DIMTXT BD 140
            self.writer.write_bit_double(ds.dimtxt);
            // DIMCEN BD 141
            self.writer.write_bit_double(ds.dimcen);
            // DIMTSZ BD 142
            self.writer.write_bit_double(ds.dimtsz);
            // DIMALTF BD 143
            self.writer.write_bit_double(ds.dimaltf);
            // DIMLFAC BD 144
            self.writer.write_bit_double(ds.dimlfac);
            // DIMTVP BD 145
            self.writer.write_bit_double(ds.dimtvp);
            // DIMTFAC BD 146
            self.writer.write_bit_double(ds.dimtfac);
            // DIMGAP BD 147
            self.writer.write_bit_double(ds.dimgap);
            // DIMALTRND BD 148
            self.writer.write_bit_double(ds.dimaltrnd);
            // DIMALT B 170
            self.writer.write_bit(ds.dimalt);
            // DIMALTD BS 171
            self.writer.write_bit_short(ds.dimaltd);
            // DIMTOFL B 172
            self.writer.write_bit(ds.dimtofl);
            // DIMSAH B 173
            self.writer.write_bit(ds.dimsah);
            // DIMTIX B 174
            self.writer.write_bit(ds.dimtix);
            // DIMSOXD B 175
            self.writer.write_bit(ds.dimsoxd);
            // DIMCLRD BS 176
            self.writer.write_cm_color(&dimclrd_color);
            // DIMCLRE BS 177
            self.writer.write_cm_color(&dimclre_color);
            // DIMCLRT BS 178
            self.writer.write_cm_color(&dimclrt_color);
            // DIMADEC BS 179
            self.writer.write_bit_short(ds.dimadec);
            // DIMDEC BS 271
            self.writer.write_bit_short(ds.dimdec);
            // DIMTDEC BS 272
            self.writer.write_bit_short(ds.dimtdec);
            // DIMALTU BS 273
            self.writer.write_bit_short(ds.dimaltu);
            // DIMALTTD BS 274
            self.writer.write_bit_short(ds.dimalttd);
            // DIMAUNIT BS 275
            self.writer.write_bit_short(ds.dimaunit);
            // DIMFRAC BS 276
            self.writer.write_bit_short(ds.dimfrac);
            // DIMLUNIT BS 277
            self.writer.write_bit_short(ds.dimlunit);
            // DIMDSEP BS 278
            self.writer.write_bit_short(ds.dimdsep);
            // DIMTMOVE BS 279
            self.writer.write_bit_short(ds.dimtmove);
            // DIMJUST BS 280
            self.writer.write_bit_short(ds.dimjust);
            // DIMSD1 B 281
            self.writer.write_bit(ds.dimsd1);
            // DIMSD2 B 282
            self.writer.write_bit(ds.dimsd2);
            // DIMTOLJ BS 283
            self.writer.write_bit_short(ds.dimtolj);
            // DIMTZIN BS 284
            self.writer.write_bit_short(ds.dimtzin);
            // DIMALTZ BS 285
            self.writer.write_bit_short(ds.dimaltz);
            // DIMALTTZ BS 286
            self.writer.write_bit_short(ds.dimalttz);
            // DIMUPT B 288
            self.writer.write_bit(ds.dimupt);
            // DIMATFIT BS 289
            self.writer.write_bit_short(ds.dimatfit);
        }

        // R2007+
        if self.version.r2007_plus() {
            // DIMFXLON B 290
            self.writer.write_bit(ds.dimfxlon);
        }

        // R2010+
        if self.version.r2010_plus() {
            // DIMTXTDIRECTION B 295
            self.writer.write_bit(ds.dimtxtdirection);
            // DIMALTMZF BD
            self.writer.write_bit_double(ds.dimaltmzf);
            // DIMALTMZS T
            self.writer.write_variable_text(&ds.dimaltmzs);
            // DIMMZF BD
            self.writer.write_bit_double(ds.dimmzf);
            // DIMMZS T
            self.writer.write_variable_text(&ds.dimmzs);
        }

        // R2000+
        if self.version.r2000_plus() {
            // DIMLWD BS 371
            self.writer.write_bit_short(ds.dimlwd);
            // DIMLWE BS 372
            self.writer.write_bit_short(ds.dimlwe);
        }

        // Common: Unknown B 70
        self.writer.write_bit(false);

        // ── Handle references ───────────────────────────────────────

        // External reference block handle (hard pointer)
        self.writer
            .write_handle(DwgReferenceType::HardPointer, ds.xref_handle.value());

        // 340 DIMTXSTY (hard pointer)
        self.writer
            .write_handle(DwgReferenceType::HardPointer, ds.dimtxsty_handle.value());

        // R2000+
        if self.version.r2000_plus() {
            // 341 DIMLDRBLK (hard pointer)
            self.writer
                .write_handle(DwgReferenceType::HardPointer, ds.dimldrblk.value());
            // 342 DIMBLK (hard pointer)
            self.writer
                .write_handle(DwgReferenceType::HardPointer, ds.dimblk.value());
            // 343 DIMBLK1 (hard pointer)
            self.writer
                .write_handle(DwgReferenceType::HardPointer, ds.dimblk1.value());
            // 344 DIMBLK2 (hard pointer)
            self.writer
                .write_handle(DwgReferenceType::HardPointer, ds.dimblk2.value());
        }

        // R2007+
        if self.version.r2007_plus() {
            // 345 dimltype (hard pointer)
            self.writer
                .write_handle(DwgReferenceType::HardPointer, ds.dimltex_handle.value());
            // 346 dimltex1 (hard pointer)
            self.writer
                .write_handle(DwgReferenceType::HardPointer, ds.dimltex1_handle.value());
            // 347 dimltex2 (hard pointer)
            self.writer
                .write_handle(DwgReferenceType::HardPointer, ds.dimltex2_handle.value());
        }

        self.register_object(ds.handle);
    }

    // ── Block entity writing ────────────────────────────────────────

    /// The entities a file holds of those that `record` lists: none of an
    /// external reference's, and else the live ones.
    ///
    /// An xref block record references an external drawing: its contents
    /// live in that file, not here. Some hosts merge the resolved xref
    /// geometry into the block record for display; serializing those as
    /// owned entities would bind/explode the xref into the host file on
    /// the next open. Its header is written with an empty owned list,
    /// leaving only the BLOCK/ENDBLK markers. This matches the reader, which
    /// writes/reads no owned-object count for an xref block (see the
    /// `is_xref` guards in the header).
    ///
    /// The reader keeps the order of the source in `entity_handles`, so this
    /// is that order unless the caller changed it.
    fn listed_entities(&self, record: &BlockRecord) -> Vec<Handle> {
        if record.flags.is_xref || record.flags.is_xref_overlay {
            return Vec::new();
        }
        record
            .entity_handles
            .iter()
            .copied()
            .filter(|h| self.document.entity_index.contains_key(h))
            .collect()
    }

    /// Write block begin/entities/end for every block record.
    fn write_block_entities(&mut self) {
        use crate::io::dwg::parallel::{map_chunks, worker_count};

        let block_records: Vec<BlockRecord> = self
            .document
            .block_records
            .iter().cloned()
            .collect();

        for br in &block_records {
            let live_handles = self.listed_entities(br);
            self.write_block_header_with_handles(br, &live_handles);
            self.write_block_begin(br);

            if !live_handles.is_empty() {
                // Look up entities by handle from the document. Iterate the
                // dangling-filtered list so the pre-R2004 prev/next links
                // never point at a handle that is not in the stream.
                let handles = &live_handles;
                let len = handles.len();
                let parallel = self.version.r2004_plus() && handles.len() >= 1_024;
                let mut i = 0usize;
                while i < len {
                    if parallel
                        && self
                            .document
                            .entity_index
                            .get(&handles[i])
                            .is_some_and(|idx| {
                                Self::parallel_entity_safe(self.document.entities[*idx].as_ref())
                            })
                    {
                        let start = i;
                        i += 1;
                        while i < len
                            && self
                                .document
                                .entity_index
                                .get(&handles[i])
                                .is_some_and(|idx| {
                                    Self::parallel_entity_safe(
                                        self.document.entities[*idx].as_ref(),
                                    )
                                })
                        {
                            i += 1;
                        }
                        let run = &handles[start..i];
                        let mut unique = foldhash::HashSet::default();
                        let safe_to_batch = run.len() >= 1_024
                            && run.iter().all(|handle| {
                                !self.registered_handles.contains(&handle.value())
                                    && unique.insert(handle.value())
                            });
                        if safe_to_batch {
                            let worker_count = worker_count();
                            let chunk_size =
                                run.len().div_ceil(worker_count * 4).max(512);
                            let batches: Vec<ParallelEntityBatch> =
                                map_chunks(run, chunk_size, |chunk| {
                                    self.serialize_parallel_entity_batch(chunk, br.handle)
                                });
                            for batch in batches {
                                self.append_parallel_entity_batch(batch);
                            }
                            continue;
                        }
                        for (offset, eh) in run.iter().enumerate() {
                            if let Some(&idx) = self.document.entity_index.get(eh) {
                                self.prev_handle =
                                    (start + offset > 0).then(|| handles[start + offset - 1]);
                                self.next_handle =
                                    (start + offset + 1 < len).then(|| handles[start + offset + 1]);
                                self.write_listed_entity(&self.document.entities[idx], br.handle);
                            }
                        }
                        continue;
                    }

                    let eh = &handles[i];
                    if let Some(&idx) = self.document.entity_index.get(eh) {
                        let entity = &self.document.entities[idx];
                        // Set prev/next for entity linking (pre-R2004)
                        self.prev_handle = (i > 0).then(|| handles[i - 1]);
                        self.next_handle = (i + 1 < len).then(|| handles[i + 1]);

                        self.write_listed_entity(entity, br.handle);
                    }
                    i += 1;
                }
            }

            self.prev_handle = None;
            self.next_handle = None;

            self.write_block_end(br);
        }
    }

    /// Write an entity of `record`'s entity list with the record as its
    /// owner, as the BLOCK/ENDBLK markers are and as the DXF writer writes
    /// group 330. The entity mode follows the owner handle, so an owner that
    /// names another record (a DXF 330 of `*Model_Space` on an entity of a
    /// named block) would write the entity in that space while this record
    /// lists it, and readers that go by the mode would drop it from the block.
    fn write_listed_entity(&mut self, entity: &EntityType, record: Handle) {
        if entity.common().owner_handle == record {
            self.write_entity(entity);
            return;
        }
        let mut entity = entity.clone();
        let common = entity.common_mut();
        common.owner_handle = record;
        // The verbatim record still holds the old owner.
        common.raw_record = None;
        self.write_entity(&entity);
    }

    /// Write back the entities the reader kept with a dangling owner (#133):
    /// records whose owner handle names no block record, entity or object,
    /// such as the picture of an erased anonymous dimension block. No block
    /// lists them, so `write_block_entities` never reaches them; they are
    /// written here unchanged, still naming their original owner, so a
    /// round-trip keeps them without making them members of a drawable block.
    /// R2004+ definitions can also have unlisted records with a valid
    /// owner. Keep those records outside the header on modern rewrites.
    fn write_retained_orphans(&mut self) {
        let written: foldhash::HashSet<u64> =
            self.handle_map.iter().map(|(handle, _)| *handle).collect();
        let orphans = self.retained_orphans(|handle| written.contains(&handle.value()));
        self.prev_handle = None;
        self.next_handle = None;
        for index in orphans {
            self.write_entity(&self.document.entities[index]);
        }
    }

    /// The places, among the document's entities, of those that
    /// [`Self::write_retained_orphans`] writes, given what `is_written` before.
    fn retained_orphans(&self, is_written: impl Fn(Handle) -> bool) -> Vec<usize> {
        let unlisted = UnlistedEntities::of(self.document);
        self.document
            .entities
            .iter()
            .enumerate()
            .filter(|(_, entity)| {
                unlisted.keep(entity) && !is_written(entity.common().handle)
            })
            .map(|(index, _)| index)
            .collect()
    }

    fn parallel_entity_safe(entity: &EntityType) -> bool {
        !matches!(
            entity,
            EntityType::Insert(_)
                | EntityType::Polyline2D(_)
                | EntityType::Polyline3D(_)
                | EntityType::PolyfaceMesh(_)
                | EntityType::PolygonMesh(_)
                | EntityType::Polyline(_)
                | EntityType::Solid3D(_)
                | EntityType::Region(_)
                | EntityType::Body(_)
                | EntityType::Surface(_)
                | EntityType::Block(_)
                | EntityType::BlockEnd(_)
        )
    }

    fn serialize_parallel_entity_batch(
        &self,
        handles: &[Handle],
        record: Handle,
    ) -> ParallelEntityBatch {
        let encoding = crate::io::dxf::code_page::encoding_from_dwg_code_page(
            crate::io::dxf::code_page::dwg_code_page_index(&self.document.header.code_page),
        );
        let mut worker = Self {
            version: self.version,
            dxf_version: self.dxf_version,
            paper_space_block_handle: self.paper_space_block_handle,
            document: self.document,
            source_maintenance_word: self.source_maintenance_word,
            writer: DwgMergedWriter::with_encoding(self.version, self.dxf_version, encoding),
            output: Vec::with_capacity(handles.len().saturating_mul(64)),
            handle_map: Vec::with_capacity(handles.len()),
            object_queue: VecDeque::new(),
            prev_handle: None,
            next_handle: None,
            next_alloc_handle: self.next_alloc_handle,
            model_space_extents: None,
            sab_entries: Vec::new(),
            pending_has_ds_data: None,
            pending_stored_header: None,
            visited_objects: HashSet::new(),
            class_instance_counts: HashMap::new(),
            pending_type_code: None,
            class_counts_complete: true,
            registered_handles: HashSet::with_capacity(handles.len()),
            raw_excluded_handles: std::sync::Arc::clone(&self.raw_excluded_handles),
            xdic_owner_index: std::sync::Arc::clone(&self.xdic_owner_index),
            block_users: std::sync::Arc::clone(&self.block_users),
            entity_modes: std::sync::Arc::clone(&self.entity_modes),
            live_handles: std::sync::Arc::clone(&self.live_handles),
            taken_handles: std::sync::Arc::clone(&self.taken_handles),
            body_record: None,
            changed_reactors: std::sync::Arc::clone(&self.changed_reactors),
            gone_names: std::sync::Arc::clone(&self.gone_names),
            broken_names: self.broken_names.clone(),
            records_read: None,
            new_parts: HashSet::new(),
            block_ordinals: std::sync::Arc::clone(&self.block_ordinals),
            owner_overrides: HashMap::new(),
            linetype_handles: HashMap::new(),
            entity_layer_handles: foldhash::HashMap::default(),
            kept_xdata: None,
            eed_cut: std::sync::OnceLock::new(),
            refused_eed: Vec::new(),
        };
        worker.writer.close_texts(self.document.closes_texts(self.dxf_version));
        for handle in handles {
            if let Some(&idx) = worker.document.entity_index.get(handle) {
                worker.write_listed_entity(&worker.document.entities[idx], record);
            }
        }
        ParallelEntityBatch {
            output: worker.output,
            handle_map: worker.handle_map,
            object_queue: worker.object_queue,
            registered_handles: worker.registered_handles,
            class_instance_counts: worker.class_instance_counts,
            class_counts_complete: worker.class_counts_complete,
            refused_eed: worker.refused_eed,
        }
    }

    fn append_parallel_entity_batch(&mut self, batch: ParallelEntityBatch) {
        debug_assert!(
            batch
                .registered_handles
                .iter()
                .all(|handle| !self.registered_handles.contains(handle)),
            "parallel entity batch emitted a duplicate handle"
        );
        let base = self.output.len() as u32;
        self.output.extend_from_slice(&batch.output);
        self.handle_map.extend(
            batch
                .handle_map
                .into_iter()
                .map(|(handle, offset)| (handle, base + offset)),
        );
        self.object_queue.extend(batch.object_queue);
        self.registered_handles.extend(batch.registered_handles);
        #[expect(clippy::iter_over_hash_type, reason = "each class has its own sum")]
        for (type_code, count) in batch.class_instance_counts {
            let sum = self.class_instance_counts.entry(type_code).or_default();
            sum.anew += count.anew;
            sum.copied += count.copied;
        }
        self.class_counts_complete &= batch.class_counts_complete;
        self.refused_eed.extend(batch.refused_eed);
    }

    /// Write a BLOCK_HEADER (block record) object with explicit entity handles.
    fn write_block_header_with_handles(&mut self, record: &BlockRecord, entity_handles: &[Handle]) {
        // Before R2007 the block record has no insertion-units field; the
        // units travel in the ACAD `DesignCenter Data` EED (version 1). While
        // the stored block says the record's units, it goes out by its bytes.
        let stored_units = self
            .standing_xdata_records(record.handle, "ACAD")
            .iter()
            .find_map(|values| crate::tables::block_record::design_center_units(values));
        let extra = if self.version.r2007_plus() || stored_units.unwrap_or(0) == record.units {
            Vec::new()
        } else {
            let mut units = crate::xdata::ExtendedDataRecord::new("ACAD");
            units.values = crate::tables::block_record::design_center_units_values(record.units);
            self.encode_xdata_record(&units).into_iter().collect()
        };
        self.write_common_non_entity_data_eed(
            common::OBJ_BLOCK_HEADER,
            record.handle,
            self.document.block_records.handle(),
            &[],
            &None,
            extra,
        );

        // Paper-space headers store the bare name; BLOCK markers keep the
        // layout suffix so readers can recover distinct block-record names.
        let dwg_name = sheet_letters(self.document, record)
            .and_then(|letters| std::str::from_utf8(&letters.record).ok())
            .or_else(|| record.paper_space_name())
            .unwrap_or_else(|| dwg_block_name(self.document, record, self.paper_space_block_handle));
        self.writer.write_variable_text(dwg_name);
        let is_used = self.was_used(&self.document.block_records, record.handle);
        self.write_xref_table_flags(is_used, false, false);

        // Anonymous flag
        self.writer.write_bit(record.flags.anonymous);
        // Preserve the record's attribute flag, even on a layout block.
        // Infer it from attribute definitions only for non-layout blocks.
        let has_attributes = record.flags.has_attributes || {
            // A dangling layout handle does not make this a layout block.
            let is_layout = record.is_model_space()
                || record.is_paper_space()
                || matches!(
                    self.document.objects.get(&record.layout),
                    Some(ObjectType::Layout(_))
                );
            !is_layout
                && record.entity_handles.iter().any(|handle| {
                    matches!(
                        self.document.get_entity(*handle),
                        Some(EntityType::AttributeDefinition(_))
                    )
                })
                && !(self.is_format_read() && self.document.has_unmarked_definitions(record))
        };
        self.writer.write_bit(has_attributes);
        // Is xref
        self.writer.write_bit(record.flags.is_xref);
        // Is xref overlay
        self.writer.write_bit(record.flags.is_xref_overlay);

        // R2000+: "loaded" bit, 1 = xref currently unloaded (0 = loaded)
        if self.version.r2000_plus() {
            self.writer.write_bit(record.flags.is_xref_unloaded);
        }

        // R2004+: owned object count (non-xref)
        if self.version.r2004_plus() && !record.flags.is_xref && !record.flags.is_xref_overlay {
            self.writer.write_bit_long(entity_handles.len() as i32);
        }

        // Base point (from Block entity if found)
        let base_pt = record
            .entity_handles
            .iter()
            .find_map(|eh| {
                if let Some(EntityType::Block(b)) = self
                    .document
                    .entity_index
                    .get(eh)
                    .map(|&idx| self.document.entities[idx].as_ref())
                {
                    Some(b.base_point)
                } else {
                    None
                }
            })
            .unwrap_or(record.base_point);
        self.writer.write_3bit_double(base_pt);

        // Xref path
        self.writer.write_variable_text(&record.xref_path);

        // R2000+: insert count bytes + block description + preview data
        if self.version.r2000_plus() {
            // Insert count bytes: one non-zero byte per insert handle written
            // below, then a zero terminator. In a drawing read as it is stored
            // the byte of a null handle goes with it.
            let nulls_go = self.document.is_read_as_stored()
                && self.is_format_read()
                && !self.live_handles.contains(&0);
            let is_kept = |i: usize| !(nulls_go && record.insert_handles.get(i) == Some(&Handle::NULL));
            let mut counts = (0..).zip(&record.insert_count_bytes).filter(|(i, _)| is_kept(*i));
            for _ in self.block_insert_handles(record) {
                let b = counts
                    .next()
                    .map(|(_, b)| *b)
                    .filter(|b| *b != 0)
                    .unwrap_or(1);
                self.writer.write_byte(b);
            }
            self.writer.write_byte(0);

            // Block description
            self.writer.write_variable_text(&record.description);

            // Preview data
            self.writer.write_bit_long(record.preview_data.len() as i32);
            for &b in &record.preview_data {
                self.writer.write_byte(b);
            }
        }

        // R2007+: units, explodable, scaling
        if self.version.r2007_plus() {
            self.writer.write_bit_short(record.units);
            self.writer.write_bit(record.explodable);
            self.writer
                .write_byte(if record.scale_uniformly { 1 } else { 0 });
        }

        // NULL handle (hard pointer)
        self.writer.write_handle(DwgReferenceType::HardPointer, 0);

        // BLOCK entity handle (hard owner)
        self.writer.write_handle(
            DwgReferenceType::HardOwnership,
            record.block_entity_handle.value(),
        );

        // R13-R2000: first/last entity handles
        if self.version.r13_15_only() && !record.flags.is_xref && !record.flags.is_xref_overlay {
            let first = entity_handles.first().copied().unwrap_or(Handle::NULL);
            let last = entity_handles.last().copied().unwrap_or(Handle::NULL);
            self.writer
                .write_handle(DwgReferenceType::SoftPointer, first.value());
            self.writer
                .write_handle(DwgReferenceType::SoftPointer, last.value());
        }

        // R2004+: entity handles (hard owner). Xref blocks own no entities in
        // the format — the owned-object count is skipped above, so the reader
        // reads zero handles here. Writing any would desync the handle stream
        // and corrupt the block record on read, matching the R13-R2000 guard.
        if self.version.r2004_plus() && !record.flags.is_xref && !record.flags.is_xref_overlay {
            for h in entity_handles {
                self.writer
                    .write_handle(DwgReferenceType::HardOwnership, h.value());
            }
        }

        // ENDBLK handle (hard owner)
        self.writer.write_handle(
            DwgReferenceType::HardOwnership,
            record.block_end_handle.value(),
        );

        // R2000+: insert handles come BEFORE the layout handle (ODA spec
        // order: endblk, inserts[num_inserts], layout). Writing layout first
        // desyncs the handle stream for any block that is referenced by an
        // insert, making ACAD discard the block record (eWrongObjectType).
        if self.version.r2000_plus() {
            for ih in self.block_insert_handles(record) {
                self.writer
                    .write_handle(DwgReferenceType::SoftPointer, ih.value());
            }
        }

        // R2000+: layout handle
        if self.version.r2000_plus() {
            self.writer
                .write_handle(DwgReferenceType::HardPointer, record.layout.value());
        }

        self.register_object(record.handle);
    }

    /// Write a block's beginning, to which a save gives the name `name`, or
    /// its end, without one, by the record it was read from, if that still says
    /// what the drawing does. It does not where a caller changed the marker or
    /// put it in another block's place, where the block has another name, mark
    /// or base point or is another record, and for the number of an unnamed block
    /// or the name of a sheet where the blocks before it or the sheet that is
    /// shown are others. Where the answer is no, nothing is written.
    fn write_stored_marker(&mut self, record: &BlockRecord, marker: Handle, name: Option<&str>) -> bool {
        let document = self.document;
        let Some(entity) = document.get_entity(marker) else {
            return false;
        };
        let common = entity.common();
        let Some(raw) = &common.raw_record else {
            return false;
        };
        let is_of_the_block = match (entity, name) {
            (EntityType::Block(begin), Some(name)) => document.is_begin_of(begin, record, name),
            (EntityType::BlockEnd(_), None) => true,
            _ => false,
        };
        if !is_of_the_block
            || common.owner_handle != record.handle
            || !self.version.r2004_plus()
            || !self.is_record_in_place(common, raw)
            || !document.is_as_read(entity)
            || self.names_gone(raw)
        {
            return false;
        }
        self.queue_named_objects(common.xdictionary_handle, Some(common));
        // The two have the format's own type codes and count for no class.
        let is_complete = self.class_counts_complete;
        self.register_raw_entity(marker, &raw.data, raw.handle_bits);
        self.class_counts_complete = is_complete;
        true
    }

    /// Write a block's beginning or its end by itself, as the block has it now.
    /// One that no block names is not written.
    pub(crate) fn write_marker(&mut self, marker: Handle) {
        let document = self.document;
        for block in document.block_records.iter() {
            if block.block_entity_handle == marker {
                return self.write_block_begin(block);
            }
            if block.block_end_handle == marker {
                return self.write_block_end(block);
            }
        }
    }

    /// Write BLOCK entity (block begin).
    fn write_block_begin(&mut self, record: &BlockRecord) {
        let document = self.document;
        let marker_name =
            begin_name(document, record, self.paper_space_block_handle, &self.block_ordinals);
        if self.write_stored_marker(record, record.block_entity_handle, Some(&marker_name)) {
            return;
        }
        // New documents reserve marker handles in BlockRecord without storing
        // BLOCK entities. Synthesize those markers; imported ones retain metadata.
        let block = if !record.block_entity_handle.is_null() {
            self.document
                .entity_index
                .get(&record.block_entity_handle)
                .and_then(|&idx| {
                    if let EntityType::Block(b) = self.document.entities[idx].as_ref() {
                        Some(b.clone())
                    } else {
                        None
                    }
                })
        } else {
            None
        };

        let handle = if let Some(ref b) = block {
            b.common.handle
        } else {
            record.block_entity_handle
        };

        let mut common = block
            .as_ref()
            .map(|b| &b.common)
            .cloned()
            .unwrap_or_else(|| EntityCommon {
                handle,
                owner_handle: record.handle,
                ..Default::default()
            });
        // The block record is the structural owner even when a damaged or
        // loosely decoded BLOCK marker carried a different common owner.
        common.owner_handle = record.handle;

        self.records_read = self.find_marker_read(common.handle);
        self.write_common_entity_data(
            common::OBJ_BLOCK,
            common.handle,
            common.owner_handle,
            &common.layer,
            &common.color,
            &common.line_weight,
            &common.transparency,
            common.invisible,
            common.linetype_scale,
            &common.linetype,
            &common.linetype_handle,
            &common.extended_data,
            &common.reactors,
            &common.xdictionary_handle,
            common.graphic_data.as_deref(),
            common.entity_mode,
            common.material_flags,
            &common.material_handle,
            common.shadow_flags,
            common.plotstyle_flags,
            &common.plotstyle_handle,
            &common.color_book_handle,
            &common.full_visual_style_handle,
            &common.face_visual_style_handle,
            &common.edge_visual_style_handle,
        );
        self.records_read = None;

        self.writer.write_variable_text(&marker_name);

        self.register_object(common.handle);
    }

    /// What a block's begin or end was read from. These are written with their
    /// block and not by [`Self::write_entity`]. Each counts here as if a caller
    /// had changed it, whether or not one did: made anew, it takes the numbers of
    /// its record whatever the reason, also where the read gave its block another
    /// name and where it was not fit to go back by the record at the end of the
    /// read.
    fn find_marker_read(&self, marker: Handle) -> Option<std::sync::Arc<stored_values::RecordsRead>> {
        let marker = self.document.get_entity(marker)?;
        self.find_records_read(marker, true).map(std::sync::Arc::new)
    }

    /// Write ENDBLK entity (block end).
    fn write_block_end(&mut self, record: &BlockRecord) {
        if self.write_stored_marker(record, record.block_end_handle, None) {
            return;
        }
        let block_end = if !record.block_end_handle.is_null() {
            self.document
                .entity_index
                .get(&record.block_end_handle)
                .and_then(|&idx| {
                    if let EntityType::BlockEnd(be) = self.document.entities[idx].as_ref() {
                        Some(be.clone())
                    } else {
                        None
                    }
                })
        } else {
            None
        };

        let mut common = block_end
            .map(|be| be.common)
            .unwrap_or_else(|| EntityCommon {
                handle: record.block_end_handle,
                owner_handle: record.handle,
                ..Default::default()
            });
        common.owner_handle = record.handle;

        self.records_read = self.find_marker_read(common.handle);
        self.write_common_entity_data(
            common::OBJ_ENDBLK,
            common.handle,
            common.owner_handle,
            &common.layer,
            &common.color,
            &common.line_weight,
            &common.transparency,
            common.invisible,
            common.linetype_scale,
            &common.linetype,
            &common.linetype_handle,
            &common.extended_data,
            &common.reactors,
            &common.xdictionary_handle,
            common.graphic_data.as_deref(),
            common.entity_mode,
            common.material_flags,
            &common.material_handle,
            common.shadow_flags,
            common.plotstyle_flags,
            &common.plotstyle_handle,
            &common.color_book_handle,
            &common.full_visual_style_handle,
            &common.face_visual_style_handle,
            &common.edge_visual_style_handle,
        );
        self.records_read = None;

        self.register_object(common.handle);
    }

    // ── Object queue draining ───────────────────────────────────────

    /// Debug bisection aid. When `ACADRUST_RAW_ALL` is set, every record the
    /// reader captured from the source file (see `CadDocument::raw_records`)
    /// is registered verbatim up front, so the normal serialisers are only
    /// used for record types listed in `ACADRUST_RAW_EXCLUDE` (comma-separated
    /// numeric DWG type codes or class DXF names, case-insensitive). The
    /// duplicate-handle guards in `register_object` / `register_raw_object`
    /// and the early return in `write_entity` keep the normal path from
    /// emitting a second copy. Compound parents and children are excluded
    /// together because their serializers also write their child records.
    /// Only meaningful for an unmodified document written back to its own version.
    fn preregister_raw_records(&mut self) {
        if std::env::var_os("ACADRUST_RAW_ALL").is_none() || self.document.raw_records.is_empty() {
            return;
        }
        let exclude: Vec<String> = std::env::var("ACADRUST_RAW_EXCLUDE")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_ascii_uppercase())
            .filter(|s| !s.is_empty())
            .collect();
        let mut handles: Vec<u64> = self.document.raw_records.keys().copied().collect();
        handles.sort_unstable();
        let mut excluded_handles = HashSet::new();
        for &h in &handles {
            let (type_code, raw) = &self.document.raw_records[&h];
            if raw.version != self.dxf_version {
                continue;
            }
            let class_name = if *type_code >= 500 {
                self.document
                    .classes
                    .iter()
                    .find(|c| c.class_number == *type_code)
                    .map(|c| c.dxf_name.to_ascii_uppercase())
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let code_str = type_code.to_string();
            // Category tokens: TABLES (symbol tables + controls + block headers),
            // ENTITIES, OBJECTS (everything else).
            let is_table = crate::io::dwg::dwg_stream_readers::object_reader::common::is_table_type(
                *type_code,
            );
            let is_entity = if *type_code >= 500 {
                self.document
                    .classes
                    .iter()
                    .find(|c| c.class_number == *type_code)
                    .map(|c| c.is_an_entity)
                    .unwrap_or(false)
            } else {
                crate::io::dwg::dwg_stream_readers::object_reader::common::is_entity_type(
                    *type_code,
                )
            };
            let category = if is_table {
                "TABLES"
            } else if is_entity {
                "ENTITIES"
            } else {
                "OBJECTS"
            };
            if exclude.iter().any(|e| {
                *e == code_str || *e == category || (!class_name.is_empty() && *e == class_name)
            }) {
                excluded_handles.insert(h);
            }
        }

        // Child records are folded into their parent on read. Selecting any
        // member must run the parent writer and replace the whole child set.
        #[expect(clippy::iter_over_hash_type, reason = "an owner is never a child, so this only fills a set")]
        for (&child, &owner) in &self.document.raw_record_owners {
            if excluded_handles.contains(&child) {
                excluded_handles.insert(owner);
            }
        }
        #[expect(clippy::iter_over_hash_type, reason = "an owner is never a child, so this only fills a set")]
        for (&child, &owner) in &self.document.raw_record_owners {
            if excluded_handles.contains(&owner) {
                excluded_handles.insert(child);
            }
        }
        self.raw_excluded_handles = std::sync::Arc::new(excluded_handles);

        let (mut registered, mut excluded, mut skipped) = (0usize, 0usize, 0usize);
        for h in handles {
            let (_, raw) = &self.document.raw_records[&h];
            if raw.version != self.dxf_version {
                skipped += 1;
                continue;
            }
            if self.raw_excluded_handles.contains(&h) {
                excluded += 1;
                continue;
            }
            self.register_raw_object(Handle::from(h), &raw.data, raw.handle_bits);
            if let Some(entity) = self.document.get_entity(Handle::from(h)) {
                self.queue_raw_entity_sab(entity);
            }
            registered += 1;
        }
        diagnostic!(
            "[acadrust raw-all] registered={registered} excluded={excluded} version-skipped={skipped} exclude={exclude:?}"
        );
    }

    /// Drain the object queue, writing each non-graphical object.
    fn write_objects(&mut self) {
        // Phase 1: drain the queue (root dict entries + xdict handles)
        while let Some(handle) = self.object_queue.pop_front() {
            if self.visited_objects.contains(&handle) {
                continue;
            }
            if let Some(obj) = self.document.objects.get(&handle) {
                self.visited_objects.insert(handle);
                let obj = obj.clone();
                self.write_object(&obj);
            }
        }

        // Phase 2: write any remaining objects not yet visited.
        // Extension dictionaries on table entries (layers, block records,
        // etc.) may not be reachable from the root dictionary chain because
        // the table entry structs don't store xdictionary handles.  This
        // loop catches all orphaned dictionaries, XRecords, etc.
        //
        // First, seed visited_objects with ALL handles already written
        // (table controls, table entries, block entities, Phase 1 objects)
        // to prevent Phase 2 from creating duplicate handle→offset entries
        // that would corrupt the Object Map.
        for &(handle_val, _) in &self.handle_map {
            self.visited_objects.insert(Handle::from(handle_val));
        }

        let mut remaining: Vec<(Handle, ObjectType)> = self
            .document
            .objects
            .iter()
            .filter(|(h, _)| !self.visited_objects.contains(h))
            .map(|(h, o)| (*h, o.clone()))
            .collect();
        // `objects` is a HashMap: iterate in handle order so the same
        // document writes the same bytes on every call.
        remaining.sort_by_key(|(h, _)| h.value());

        for (handle, obj) in remaining {
            self.visited_objects.insert(handle);
            self.write_object(&obj);
            // Drain any newly enqueued objects (children of orphan dicts)
            while let Some(child) = self.object_queue.pop_front() {
                if self.visited_objects.contains(&child) {
                    continue;
                }
                if let Some(child_obj) = self.document.objects.get(&child) {
                    self.visited_objects.insert(child);
                    let child_obj = child_obj.clone();
                    self.write_object(&child_obj);
                }
            }
        }
    }

    // ── Extended data of single records ─────────────────────────────

    /// The extended data, by application, that a save writes on the table, the
    /// table's record or the object at each of `handles`. A handle under which
    /// it writes none of these is not in the result.
    ///
    /// Each record asked for is encoded and dropped. So the answer is what the
    /// writer does, and no list is kept beside it of what it leaves out.
    pub(crate) fn written_xdata(mut self, handles: &BTreeSet<Handle>) -> WrittenXData {
        let document = self.document;
        let mut written = WrittenXData::new();
        self.kept_xdata = Some(Vec::new());
        // The writer of a table's record, with each table of the document.
        macro_rules! table {
            ($table:expr, $code:expr, $write:expr) => {
                if handles.contains(&$table.handle()) {
                    self.write_table_control($table.handle(), $code, &[]);
                    self.take_written_xdata($table.handle(), &mut written);
                }
                for entry in $table.iter().filter(|entry| handles.contains(&entry.handle())) {
                    $write(&mut self, entry);
                    self.take_written_xdata(entry.handle(), &mut written);
                }
            };
        }
        table!(document.layers, common::OBJ_LAYER_CONTROL, Self::write_layer);
        table!(document.text_styles, common::OBJ_STYLE_CONTROL, |writer: &mut Self, style| {
            writer.write_text_style(style, false);
        });
        table!(document.line_types, common::OBJ_LTYPE_CONTROL, Self::write_line_type);
        table!(document.views, common::OBJ_VIEW_CONTROL, Self::write_view);
        table!(document.ucss, common::OBJ_UCS_CONTROL, Self::write_ucs);
        table!(document.vports, common::OBJ_VPORT_CONTROL, Self::write_vport);
        table!(document.app_ids, common::OBJ_APPID_CONTROL, Self::write_appid);
        table!(document.dim_styles, common::OBJ_DIMSTYLE_CONTROL, Self::write_dimstyle);
        table!(document.block_records, common::OBJ_BLOCK_CONTROL, |writer: &mut Self, record| {
            writer.write_block_header_with_handles(record, &[]);
        });
        if self.version.r13_15_only() {
            table!(document.vx_table, common::OBJ_VPENT_HDR_CONTROL, Self::write_vx_entry);
        }
        // Entities are written before objects, and a handle only once.
        let taken = self.entity_record_handles();
        for handle in handles {
            if written.contains_key(handle) || taken.contains(&handle.value()) {
                continue;
            }
            if let Some(object) = document.objects.get(handle) {
                self.write_object(object);
                self.take_written_xdata(*handle, &mut written);
            }
        }
        written
    }

    /// The handles of the records that a save writes for the entities, of
    /// which some have their own: vertices, attributes, ends of sequences.
    fn entity_record_handles(&self) -> HashSet<u64> {
        let document = self.document;
        let add = |entity: &EntityType, taken: &mut HashSet<u64>| {
            Self::add_entity_handles(entity, taken);
            if let EntityType::PolyfaceMesh(mesh) = entity {
                taken.extend(mesh.vertices.iter().map(|vertex| vertex.common.handle.value()));
                taken.extend(mesh.faces.iter().map(|face| face.common.handle.value()));
            }
        };
        let mut taken = HashSet::new();
        for record in document.block_records.iter() {
            for handle in self.listed_entities(record) {
                if let Some(&index) = document.entity_index.get(&handle) {
                    add(&document.entities[index], &mut taken);
                }
            }
            taken.extend([record.block_entity_handle.value(), record.block_end_handle.value()]);
        }
        for index in self.retained_orphans(|handle| taken.contains(&handle.value())) {
            add(&document.entities[index], &mut taken);
        }
        taken
    }

    /// List the extended data of the record just written if it is the one at
    /// `handle`, and drop the record.
    fn take_written_xdata(&mut self, handle: Handle, written: &mut WrittenXData) {
        let blocks = self.kept_xdata.replace(Vec::new()).unwrap_or_default();
        if self.handle_map.iter().any(|(record, _)| *record == handle.value()) {
            written.insert(handle, blocks);
        }
        self.output.clear();
        self.handle_map.clear();
        self.object_queue.clear();
    }

    // ── Access helpers ──────────────────────────────────────────────

    /// Get the output bytes.
    pub fn output(&self) -> &[u8] {
        &self.output
    }

    /// Get the handle map.
    pub fn handle_map(&self) -> &[(u64, u32)] {
        &self.handle_map
    }
}

// ── Tests ──────────────────────────────────────────────────────────
#[cfg(test)]
mod tests {
    use super::*;
    use crate::entities::Line;
    use crate::objects::Dictionary;

    #[test]
    fn object_writer_allocates_above_an_existing_polyface_end() {
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        let owner = doc
            .add_entity(EntityType::PolyfaceMesh(Box::default()))
            .unwrap();
        let marker = Handle::new(doc.next_handle());
        let Some(EntityType::PolyfaceMesh(mesh)) = doc.get_entity_mut(owner) else {
            panic!("missing polyface mesh");
        };
        mesh.seqend_handle = Some(marker);

        let mut writer = DwgObjectWriter::new(&doc).unwrap();
        let fresh = writer.alloc_handle();
        assert!(
            fresh > marker,
            "object writer allocated {fresh} over marker {marker}"
        );
    }

    #[test]
    fn object_writer_creates_for_default_document() {
        let doc = CadDocument::new();
        let writer = DwgObjectWriter::new(&doc);
        writer.unwrap();
    }

    #[test]
    fn object_writer_writes_basic_document() {
        let doc = CadDocument::new();
        let writer = DwgObjectWriter::new(&doc).unwrap();
        let (output, handle_map, _, _) = writer.write();
        // Should have produced some output (at least the 0x0DCA marker)
        assert!(!output.is_empty());
        // Should have recorded some handles (table controls + entries)
        assert!(!handle_map.is_empty());
    }

    #[test]
    fn object_writer_encodes_dca_marker() {
        let doc = CadDocument::new();
        let writer = DwgObjectWriter::new(&doc).unwrap();
        let (output, _, _, _) = writer.write();
        // First 4 bytes should be 0x0DCA as little-endian i32
        if output.len() >= 4 {
            let marker = i32::from_le_bytes([output[0], output[1], output[2], output[3]]);
            assert_eq!(marker, 0x0DCA);
        }
    }

    #[test]
    fn extension_dictionary_index_matches_document_fallback() {
        let mut document = CadDocument::new();
        let owner = document
            .add_entity(EntityType::Line(Line::from_coords(
                0.0, 0.0, 0.0, 1.0, 0.0, 0.0,
            )))
            .expect("line");
        let dictionary_handle = document.allocate_handle();
        let dictionary = Dictionary {
            handle: dictionary_handle,
            owner,
            ..Dictionary::new()
        };
        document
            .objects
            .insert(dictionary_handle, ObjectType::Dictionary(dictionary));

        let expected = document.extension_dictionary_handle(owner);
        let writer = DwgObjectWriter::new(&document).expect("writer");
        assert_eq!(writer.extension_dictionary_handle(owner), expected);
    }
}

/// Objects of a class the output does not register. A save to an older
/// version leaves them out (they would be written under the fallback type
/// code 500). A save back to the version the drawing was read from has no
/// such problem to solve, so the object stays.
#[cfg(test)]
mod unregistered_class_tests {
    use super::*;
    use crate::objects::{AssociativeObject, DataObject, DataObjectData};

    fn data_object_handles(version: DxfVersion, source: Option<DxfVersion>) -> Vec<u64> {
        let mut doc = CadDocument::with_version(version);
        doc.dwg_source_version = source;
        let handle = Handle::new(0x7000);
        let mut object = DataObject::new(DataObjectData::BreakPointRef);
        object.handle = handle;
        doc.objects.insert(handle, ObjectType::DataObject(object));
        doc.classes.clear();
        assert!(doc.classes.get_by_name("BREAKPOINTREF").is_none());
        let (_, handles, _, _) = DwgObjectWriter::new(&doc).unwrap().write();
        handles.into_iter().map(|(h, _)| h).collect()
    }

    fn associative_handles(version: DxfVersion, source: Option<DxfVersion>) -> Vec<u64> {
        let mut doc = CadDocument::with_version(version);
        doc.dwg_source_version = source;
        let handle = Handle::new(0x7100);
        let mut object =
            AssociativeObject::new("ACDBASSOCPERSSUBENTMANAGER", "AcDbAssocPersSubentManager");
        object.handle = handle;
        doc.objects.insert(handle, ObjectType::Associative(object));
        doc.classes.clear();
        let (_, handles, _, _) = DwgObjectWriter::new(&doc).unwrap().write();
        handles.into_iter().map(|(h, _)| h).collect()
    }

    #[test]
    fn an_object_with_no_registered_class_is_left_out_of_an_older_save() {
        for version in [DxfVersion::AC1014, DxfVersion::AC1015, DxfVersion::AC1018] {
            assert!(
                !data_object_handles(version, None).contains(&0x7000),
                "{version:?}: an object of an unregistered class was written (as type 500)"
            );
        }
    }

    #[test]
    fn an_object_with_no_registered_class_is_left_out_when_the_source_is_another_version() {
        assert!(
            !data_object_handles(DxfVersion::AC1015, Some(DxfVersion::AC1018)).contains(&0x7000)
        );
    }

    #[test]
    fn an_associative_object_with_no_registered_class_is_left_out_of_an_older_save() {
        for version in [DxfVersion::AC1014, DxfVersion::AC1015, DxfVersion::AC1018] {
            assert!(
                !associative_handles(version, None).contains(&0x7100),
                "{version:?}: an associative object of an unregistered class was written as type 500"
            );
        }
    }

    #[test]
    fn a_same_version_save_keeps_it() {
        assert!(
            data_object_handles(DxfVersion::AC1015, Some(DxfVersion::AC1015)).contains(&0x7000)
        );
    }

    #[test]
    fn a_same_version_save_keeps_an_associative_object() {
        assert!(
            associative_handles(DxfVersion::AC1018, Some(DxfVersion::AC1018)).contains(&0x7100)
        );
    }
}

/// Records of a registered class with semantic properties (#319, a custom class
/// read from DXF) are written as proxies. The proxy's class number must name
/// the record's class in the table: 498 and 499 are the proxy type codes, not
/// classes, and ODA refuses such a proxy ("No ClassId") and recovers the whole
/// file.
#[cfg(test)]
mod registered_class_proxy_tests {
    use super::*;
    use crate::classes::DxfClass;
    use crate::entities::{ExtendedEntity, ExtendedEntityData, RegisteredClassEntityData};
    use crate::io::dwg::dwg_stream_readers::object_reader::DwgObjectReader;
    use crate::objects::{RegisteredClassObject, SemanticProperty, SemanticPropertyValue};

    const ENTITY_CLASS: (&str, &str) = ("SPDSNOTE", "mcsDbObjectNote");
    const OBJECT_CLASS: (&str, &str) = ("SPDSDATACONTAINER", "mcsDbDataContainer");
    const OBJECT: Handle = Handle::new(0x7300);

    fn properties() -> Vec<SemanticProperty> {
        vec![SemanticProperty {
            subclass: ENTITY_CLASS.1.to_string(),
            code: 1,
            value: SemanticPropertyValue::Text("Note".to_string()),
        }]
    }

    /// A drawing with one registered-class entity and one registered-class
    /// object, both with properties, and their classes in the table.
    fn document(version: DxfVersion) -> (CadDocument, Handle) {
        let mut doc = CadDocument::with_version(version);
        doc.classes
            .add_or_update(DxfClass::new_entity(ENTITY_CLASS.0, ENTITY_CLASS.1));
        doc.classes
            .add_or_update(DxfClass::new(OBJECT_CLASS.0, OBJECT_CLASS.1));
        let entity = doc
            .add_entity(EntityType::Extended(Box::new(ExtendedEntity {
                common: Default::default(),
                data: ExtendedEntityData::RegisteredClass(RegisteredClassEntityData {
                    dxf_name: ENTITY_CLASS.0.to_string(),
                    cpp_class_name: ENTITY_CLASS.1.to_string(),
                    properties: properties(),
                    ..Default::default()
                }),
            })))
            .unwrap();
        doc.objects.insert(
            OBJECT,
            ObjectType::RegisteredClass(Box::new(RegisteredClassObject {
                handle: OBJECT,
                owner: doc.header.named_objects_dict_handle,
                dxf_name: OBJECT_CLASS.0.to_string(),
                cpp_class_name: OBJECT_CLASS.1.to_string(),
                properties: properties(),
                ..Default::default()
            })),
        );
        (doc, entity)
    }

    fn class_number(doc: &CadDocument, name: &str) -> i32 {
        i32::from(doc.classes.get_by_name(name).unwrap().class_number)
    }

    /// Type code and class number of the proxy records written for `entity`
    /// and [`OBJECT`].
    fn written_proxies(doc: &CadDocument, entity: Handle) -> [(i16, i32); 2] {
        let (output, handles, _, _) = DwgObjectWriter::new(doc).unwrap().write();
        let offsets: HashMap<u64, i64> = handles
            .iter()
            .map(|(handle, offset)| (*handle, i64::from(*offset)))
            .collect();
        let reader = DwgObjectReader::new(output, doc.version, offsets.clone()).unwrap();
        let record = |handle: Handle| {
            let offset = usize::try_from(offsets[&handle.value()]).unwrap();
            reader.read_record_at(offset).unwrap()
        };
        let (entity_type, mut merged) = record(entity);
        reader.read_common_entity_data(&mut merged, entity_type);
        let entity_class = merged.read_bit_long();
        let (object_type, mut merged) = record(OBJECT);
        reader.read_common_non_entity_data(&mut merged, object_type);
        let object_class = merged.read_bit_long();
        [(entity_type, entity_class), (object_type, object_class)]
    }

    #[test]
    fn proxies_of_registered_classes_name_their_class() {
        for version in [
            DxfVersion::AC1015,
            DxfVersion::AC1018,
            DxfVersion::AC1024,
            DxfVersion::AC1032,
        ] {
            let (doc, entity) = document(version);
            let [(entity_type, entity_class), (object_type, object_class)] =
                written_proxies(&doc, entity);
            assert_eq!(entity_type, common::OBJ_PROXY_ENTITY, "{version:?}");
            assert_eq!(object_type, common::OBJ_PROXY_OBJECT, "{version:?}");
            assert_eq!(
                entity_class,
                class_number(&doc, ENTITY_CLASS.0),
                "{version:?}: the proxy entity names no class"
            );
            assert_eq!(
                object_class,
                class_number(&doc, OBJECT_CLASS.0),
                "{version:?}: the proxy object names no class"
            );
        }
    }
}

/// The view mode of a VIEW record. A DWG stores four bits of DXF group 71,
/// the last one (front clip at the eye) as the opposite of DXF bit 16 (front
/// clip not at the eye).
#[cfg(test)]
mod view_mode_tests {
    use super::*;
    use crate::io::dwg::dwg_stream_readers::object_reader::DwgObjectReader;
    use crate::tables::View;
    use crate::DxfWriter;

    /// The four view mode bits written for the view `handle`.
    fn dwg_bits(doc: &CadDocument, handle: Handle) -> [bool; 4] {
        let (output, handles, _, _) = DwgObjectWriter::new(doc).unwrap().write();
        let offsets: HashMap<u64, i64> = handles
            .iter()
            .map(|(handle, offset)| (*handle, i64::from(*offset)))
            .collect();
        let offset = usize::try_from(offsets[&handle.value()]).unwrap();
        let reader = DwgObjectReader::new(output, doc.version, offsets).unwrap();
        let (type_code, mut record) = reader.read_record_at(offset).unwrap();
        assert_eq!(type_code, common::OBJ_VIEW);
        reader.read_common_non_entity_data(&mut record, type_code);
        assert_eq!(record.read_variable_text(), "V1");
        if reader.version().r2007_plus() {
            record.read_bit_short(); // xref resolved
        } else {
            record.read_bit(); // xref referenced
            record.read_bit_short(); // xref index
            record.read_bit(); // xref dependent
        }
        record.read_bit_double(); // height
        record.read_bit_double(); // width
        record.read_2raw_double(); // center
        record.read_3bit_double(); // target
        record.read_3bit_double(); // direction
        for _ in 0..4 {
            record.read_bit_double(); // twist, lens length, front and back clip
        }
        std::array::from_fn(|_| record.read_bit())
    }

    /// Group 71 of the only VIEW record in the DXF of `doc`.
    fn dxf_view_mode(doc: &CadDocument) -> i32 {
        let dxf = DxfWriter::new(doc).write_to_vec().unwrap();
        let text = String::from_utf8(dxf).unwrap();
        let mut lines = text.lines().map(str::trim);
        let mut in_view = false;
        while let Some(code) = lines.next() {
            let value = lines.next().expect("a value for each code");
            if code == "0" {
                in_view = value == "VIEW";
            } else if in_view && code == "71" {
                return value.parse().unwrap();
            }
        }
        panic!("no VIEW record with a group 71");
    }

    #[test]
    fn the_front_clip_bit_is_the_opposite_of_dxf_bit_16() {
        for version in [
            DxfVersion::AC1015,
            DxfVersion::AC1018,
            DxfVersion::AC1024,
            DxfVersion::AC1032,
        ] {
            for (front_clipping, bit_16) in [(false, false), (true, false), (true, true)] {
                let mut doc = CadDocument::with_version(version);
                let mut view = View::new("V1");
                view.handle = doc.allocate_handle();
                view.front_clipping = front_clipping;
                view.front_clip_at_eye = bit_16;
                let handle = view.handle;
                doc.views.add(view).unwrap();

                let mode = i32::from(front_clipping) * 2 + i32::from(bit_16) * 16;
                assert_eq!(dxf_view_mode(&doc), mode, "{version:?}");
                assert_eq!(
                    dwg_bits(&doc, handle),
                    [false, front_clipping, false, !bit_16],
                    "{version:?}: DXF 71 = {mode}"
                );
            }
        }
    }
}
