//! Central CAD document structure.
//!
//! [`CadDocument`] is the top-level container that holds everything in a
//! drawing: header variables, tables (layers, line types, text styles, …),
//! entities, non-graphical objects, block definitions, and classes.
//!
//! # Creating a document
//!
//! ```rust
//! use acadrust::CadDocument;
//!
//! // Default version (R2018 / AC1032)
//! let doc = CadDocument::new();
//!
//! // Specific version
//! use acadrust::types::DxfVersion;
//! let doc = CadDocument::with_version(DxfVersion::AC1015); // R2000
//! ```

use crate::classes::DxfClassCollection;
use crate::entities::solid3d::{AcisData, BodyPlace};
use crate::entities::{
    Dimension, EntityCommon, EntityExtras, EntityType, RawRecord, ReadAs, SubentityData, Vertex2D,
    Vertex3DPolyline,
};
use crate::io::dwg::dwg_document_builder::{viewport_override_base_layer, DECOMPOSITION_APP};
use crate::io::dwg::dwg_reference_type::DwgReferenceType;
use crate::io::dwg::dwg_stream_readers::object_reader::tables::LinetypeData;
use crate::io::dwg::dwg_stream_readers::object_reader::OwnData;
use crate::io::dwg::dwg_stream_writers::object_writer::{are_same_items, paper_space_block_handle};
use crate::io::dwg::dwg_stream_writers::object_writer::common::is_of_class;
use crate::io::dwg::dwg_stream_writers::DwgObjectWriter;
use crate::io::dwg::embedded_entity::{CurveAsRead, CurveList, CurveSlot};
use crate::objects::{
    AssociativeData, BlockEvaluationEdge, BlockEvaluationGraph, BlockEvaluationNode,
    DataObjectData, DynamicBlockData, DynamicBlockObject, MaterialColor, MaterialTexture,
    ObjectType, SolidHistory, SolidHistoryBoolean, SolidHistoryNodeBase, SolidHistoryOperation,
    SolidHistoryTree, XRecordEntry,
};
use crate::tables::*;
use crate::types::{Color, DxfVersion, Handle, Vector2, Vector3};
use crate::xdata::XDataValue;
use crate::Result;
use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;

/// Maps the read path fills on every record, keyed by values from the file.
/// See [`SeededState`].
pub(crate) type SeededMap<K, V> = HashMap<K, V, SeededState>;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

/// The entries of `map`, lowest key first. A map iterates in an order of its
/// own, different on every run: walk it this way when the order reaches a
/// file, a returned list or an error.
pub(crate) fn in_key_order<K: Ord, V, S>(map: &HashMap<K, V, S>) -> Vec<(&K, &V)> {
    let mut entries: Vec<_> = map.iter().collect();
    entries.sort_unstable_by_key(|(key, _)| *key);
    entries
}

/// The compact VERTEX and SEQEND records carried by a compound entity.
pub(crate) fn subentity_records(
    entity: &EntityType,
) -> impl Iterator<Item = (Handle, Option<&SubentityData>)> {
    let (vertices_2d, vertices_3d, handle, data): (&[Vertex2D], &[Vertex3DPolyline], _, _) =
        match entity {
            EntityType::Polyline2D(p) => {
                (&p.vertices, &[], p.seqend_handle, p.seqend_data.as_deref())
            }
            EntityType::Polyline3D(p) => {
                (&[], &p.vertices, p.seqend_handle, p.seqend_data.as_deref())
            }
            EntityType::PolyfaceMesh(p) => (&[], &[], p.seqend_handle, p.seqend_data.as_deref()),
            EntityType::PolygonMesh(p) => (&[], &[], p.seqend_handle, p.seqend_data.as_deref()),
            EntityType::Insert(p) => (&[], &[], p.seqend_handle, p.seqend_data.as_deref()),
            _ => (&[], &[], None, None),
        };
    vertices_2d
        .iter()
        .map(|v| (v.handle, v.subentity.as_deref()))
        .chain(vertices_3d.iter().map(|v| (v.handle, v.subentity.as_deref())))
        .chain(
            (handle.is_some() || data.is_some()).then_some((handle.unwrap_or(Handle::NULL), data)),
        )
}

/// The records inside a compound entity that have an entity's common data:
/// the attributes of an INSERT, the vertices and faces of a mesh.
pub(crate) fn part_commons(entity: &EntityType) -> impl Iterator<Item = &EntityCommon> {
    let (attributes, mesh, vertices, faces): (&[crate::entities::AttributeEntity], &[_], &[_], &[_]) = match entity {
        EntityType::Insert(i) => (&i.attributes, &[], &[], &[]),
        EntityType::PolygonMesh(m) => (&[], &m.vertices, &[], &[]),
        EntityType::PolyfaceMesh(m) => (&[], &[], &m.vertices, &m.faces),
        _ => (&[], &[], &[], &[]),
    };
    attributes
        .iter()
        .map(|a| &a.common)
        .chain(mesh.iter().map(|v| &v.common))
        .chain(vertices.iter().map(|v| &v.common))
        .chain(faces.iter().map(|f| &f.common))
}

/// [`part_commons`], to change them.
pub(crate) fn for_each_part_common(entity: &mut EntityType, visit: &mut dyn FnMut(&mut EntityCommon)) {
    match entity {
        EntityType::Insert(i) => i.attributes.iter_mut().for_each(|a| visit(&mut a.common)),
        EntityType::PolygonMesh(m) => m.vertices.iter_mut().for_each(|v| visit(&mut v.common)),
        EntityType::PolyfaceMesh(m) => {
            m.vertices.iter_mut().for_each(|v| visit(&mut v.common));
            m.faces.iter_mut().for_each(|f| visit(&mut f.common));
        }
        _ => {}
    }
}

/// The data that [`subentity_records`] gives, to change it.
fn for_each_subentity_data(entity: &mut EntityType, visit: &mut dyn FnMut(&mut SubentityData)) {
    let seqend = match entity {
        EntityType::Polyline2D(p) => {
            p.vertices.iter_mut().filter_map(|v| v.subentity.as_deref_mut()).for_each(&mut *visit);
            &mut p.seqend_data
        }
        EntityType::Polyline3D(p) => {
            p.vertices.iter_mut().filter_map(|v| v.subentity.as_deref_mut()).for_each(&mut *visit);
            &mut p.seqend_data
        }
        EntityType::PolyfaceMesh(p) => &mut p.seqend_data,
        EntityType::PolygonMesh(p) => &mut p.seqend_data,
        EntityType::Insert(p) => &mut p.seqend_data,
        _ => return,
    };
    if let Some(data) = seqend.as_deref_mut() {
        visit(data);
    }
}

/// Visits each reference to an object that an entity holds in a field: those of
/// its common data in the first function, those of its own in the second.
macro_rules! object_references {
    ($of_common:ident, $of_entity:ident, $as_deref:ident $(, $mutable:tt)?) => {
        fn $of_common(
            common: &$($mutable)? EntityCommon,
            visit: &mut dyn FnMut(&$($mutable)? Handle),
        ) {
            let Some(extras) = common.extras.$as_deref() else {
                return;
            };
            let named = [
                &$($mutable)? extras.color_book_handle,
                &$($mutable)? extras.xdictionary_handle,
                &$($mutable)? extras.material_handle,
                &$($mutable)? extras.plotstyle_handle,
                &$($mutable)? extras.full_visual_style_handle,
                &$($mutable)? extras.face_visual_style_handle,
                &$($mutable)? extras.edge_visual_style_handle,
            ];
            for handle in named.into_iter().flatten() {
                visit(handle);
            }
        }

        fn $of_entity(
            entity: &$($mutable)? EntityType,
            visit: &mut dyn FnMut(&$($mutable)? Handle),
        ) {
            use crate::entities::ExtendedEntityData;
            match entity {
                EntityType::Insert(insert) => {
                    if let Some(handle) = &$($mutable)? insert.view_rep_handle {
                        visit(handle);
                    }
                }
                EntityType::Underlay(underlay) => visit(&$($mutable)? underlay.definition_handle),
                EntityType::RasterImage(image) => {
                    if let Some(handle) = &$($mutable)? image.definition_handle {
                        visit(handle);
                    }
                }
                EntityType::SectionSymbol(symbol) => {
                    visit(&$($mutable)? symbol.style_handle);
                    visit(&$($mutable)? symbol.view_rep_handle);
                }
                EntityType::ViewBorder(border) => {
                    visit(&$($mutable)? border.active_viewport);
                    visit(&$($mutable)? border.scale_handle);
                }
                EntityType::Extended(entity) => match &$($mutable)? entity.data {
                    ExtendedEntityData::RegisteredClass(value) => {
                        for property in &$($mutable)? value.properties {
                            if let crate::objects::SemanticPropertyValue::Handle(handle) =
                                &$($mutable)? property.value
                            {
                                visit(handle);
                            }
                        }
                        for reference in &$($mutable)? value.object_ids {
                            visit(&$($mutable)? reference.handle);
                        }
                    }
                    ExtendedEntityData::Proxy(value) => {
                        for reference in &$($mutable)? value.object_ids {
                            visit(&$($mutable)? reference.handle);
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    };
}

object_references!(objects_of_common, objects_of_entity, as_deref);
object_references!(objects_of_common_mut, objects_of_entity_mut, as_deref_mut, mut);

/// Give `visit` each reference to an object that the entity or one of its parts
/// holds in a field.
fn for_each_named_object(entity: &EntityType, visit: &mut dyn FnMut(&Handle)) {
    objects_of_common(entity.common(), visit);
    part_commons(entity).for_each(|part| objects_of_common(part, visit));
    objects_of_entity(entity, visit);
}

/// [`for_each_named_object`], to change them.
fn for_each_named_object_mut(entity: &mut EntityType, visit: &mut dyn FnMut(&mut Handle)) {
    objects_of_common_mut(entity.common_mut(), visit);
    for_each_part_common(entity, &mut |part| objects_of_common_mut(part, visit));
    objects_of_entity_mut(entity, visit);
}

/// Which of its records an entity brings a handle for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum OwnedRecord {
    Attribute,
    Corner,
    Face,
    EndMarker,
}

impl OwnedRecord {
    fn name(self) -> &'static str {
        match self {
            Self::Attribute => "attribute",
            Self::Corner => "corner",
            Self::Face => "face",
            Self::EndMarker => "end marker",
        }
    }
}

/// Give `each` the handle of every record `entity` owns: a block reference's
/// attributes, a polyline's or a mesh's corners and faces, and the end marker.
/// A record that has no handle is passed over.
pub(crate) fn for_each_owned_handle(
    entity: &EntityType,
    mut each: impl FnMut(Handle, OwnedRecord),
) {
    let mut give = |handle: Handle, record| {
        if !handle.is_null() {
            each(handle, record);
        }
    };
    let end = match entity {
        EntityType::Polyline2D(p) => {
            p.vertices.iter().for_each(|v| give(v.handle, OwnedRecord::Corner));
            p.seqend_handle
        }
        EntityType::Polyline3D(p) => {
            p.vertices.iter().for_each(|v| give(v.handle, OwnedRecord::Corner));
            p.seqend_handle
        }
        EntityType::PolygonMesh(p) => {
            p.vertices.iter().for_each(|v| give(v.common.handle, OwnedRecord::Corner));
            p.seqend_handle
        }
        EntityType::PolyfaceMesh(p) => {
            p.vertices.iter().for_each(|v| give(v.common.handle, OwnedRecord::Corner));
            p.faces.iter().for_each(|f| give(f.common.handle, OwnedRecord::Face));
            p.seqend_handle
        }
        EntityType::Insert(p) => {
            p.attributes.iter().for_each(|a| give(a.common.handle, OwnedRecord::Attribute));
            p.seqend_handle
        }
        _ => None,
    };
    if let Some(end) = end {
        give(end, OwnedRecord::EndMarker);
    }
}

/// The highest handle `entity` brings, its own or that of a record it owns.
fn highest_brought(entity: &EntityType) -> u64 {
    let mut highest = entity.common().handle.value();
    for_each_owned_handle(entity, |handle, _| highest = highest.max(handle.value()));
    highest
}

/// Whether something is lost when the DWG writer gives another handle to those
/// records of `entity` that an add lets through under a taken one: the end
/// marker, and with a 2D polyline every corner too. The writer does so for a
/// part of any kind whose handle is taken, but an entity that brings another
/// part under a taken handle is refused whatever the part carries. A renewed
/// record keeps its extended data, but not its reactors or its extension
/// dictionary. In AC1009 the end marker of a block reference and of a polyface
/// mesh keeps the taken handle.
fn renewal_loses_links(entity: &EntityType) -> bool {
    let linked = |data: Option<&SubentityData>| {
        data.is_some_and(|data| {
            !data.reactors.is_empty()
                || !matches!(data.xdictionary_handle, None | Some(Handle::NULL))
        })
    };
    match entity {
        EntityType::Polyline2D(_) => subentity_records(entity).any(|(_, data)| linked(data)),
        EntityType::Polyline3D(p) => linked(p.seqend_data.as_deref()),
        EntityType::PolygonMesh(p) => linked(p.seqend_data.as_deref()),
        EntityType::PolyfaceMesh(p) => linked(p.seqend_data.as_deref()),
        EntityType::Insert(p) => linked(p.seqend_data.as_deref()),
        _ => false,
    }
}

/// `count`, or the next number where `count` is the one that is no handle.
fn usable_handle(count: u64) -> u64 {
    count + u64::from(count == Handle::RESERVED)
}

/// The number after `handle`. With `if_left` the largest stays what it is,
/// where it otherwise runs over.
fn number_after(handle: u64, if_left: bool) -> u64 {
    if if_left {
        handle.saturating_add(1)
    } else {
        handle + 1
    }
}

/// Take the next free handle off a document's two counts, its own and that of
/// its header; `None`, with nothing changed, where they could not go above it.
fn take_handle_if_left(count: &mut u64, seed: &mut u64, notes: &DwgReadNotes) -> Option<Handle> {
    let free = notes.free_handle((*count).max(*seed))?;
    let above = usable_handle(free.checked_add(1)?);
    (*count, *seed) = (above, above);
    Some(Handle::new(free))
}

/// [`take_handle_if_left`] with `if_left`; without it, the number `count`
/// stands on, whatever it is and `seed` says.
fn take_handle(count: &mut u64, seed: &mut u64, notes: &DwgReadNotes, if_left: bool) -> Option<Handle> {
    if if_left {
        return take_handle_if_left(count, seed, notes);
    }
    let next = if notes.is_held(Handle::new(*count)) { notes.free_handle(*count)? } else { *count };
    *count = next + 1;
    Some(Handle::new(next))
}

/// Drop the references belonging to a source record, leaving its extended data.
pub(crate) fn clear_subentity_links(data: &mut Option<Box<SubentityData>>) {
    if let Some(data) = data {
        data.reactors.clear();
        data.xdictionary_handle = None;
    }
}

#[cfg(test)]
#[path = "document/evaluated_block_tests.rs"]
mod evaluated_block_tests;

#[cfg(test)]
#[path = "document/map_seed_tests.rs"]
mod map_seed_tests;
#[cfg(test)]
mod stored_parts_tests;

/// foldhash under a seed drawn for each map and kept in the map. A file cannot
/// be crafted in advance to collide, as it can against a fixed seed, and a
/// plugin in another binary hashes exactly as the host did, which foldhash's
/// `RandomState` does not allow (see [`CadDocument::entity_index`]).
#[derive(Clone, Debug)]
pub(crate) struct SeededState(foldhash::fast::FixedState);

impl Default for SeededState {
    fn default() -> Self {
        let seed = std::collections::hash_map::RandomState::new().hash_one(0u64);
        Self(foldhash::fast::FixedState::with_seed(seed))
    }
}

impl BuildHasher for SeededState {
    type Hasher = <foldhash::fast::FixedState as BuildHasher>::Hasher;

    #[inline(always)]
    fn build_hasher(&self) -> Self::Hasher {
        self.0.build_hasher()
    }
}

fn material_checker_texture(entries: &[XRecordEntry]) -> Option<MaterialTexture> {
    if !entries.iter().any(|entry| {
        entry.code == 301
            && entry
                .value
                .as_string()
                .is_some_and(|value| value.eq_ignore_ascii_case("Checker"))
    }) {
        return None;
    }

    let mut active_color = None;
    let mut colors = [None, None];
    for entry in entries {
        if entry.code == 300 {
            active_color = match entry.value.as_string() {
                Some(value) if value.eq_ignore_ascii_case("Map1") => Some(0),
                Some(value) if value.eq_ignore_ascii_case("Map2") => Some(1),
                Some(value) if value.eq_ignore_ascii_case("Mapper") => None,
                _ => active_color,
            };
        } else if entry.code == 420 {
            if let (Some(index), Some(value)) = (active_color, entry.value.as_i32()) {
                colors[index] = Some(value);
            }
        }
    }

    Some(MaterialTexture {
        color1: MaterialColor {
            flag: 1,
            factor: 1.0,
            rgb: Some(colors[0]?),
        },
        color2: MaterialColor {
            flag: 1,
            factor: 1.0,
            rgb: Some(colors[1]?),
        },
        ..MaterialTexture::default()
    })
}

mod dim_header;
mod dimension_block;
mod xclip;
pub use xclip::InvertedClip;
pub(crate) mod georeference;
pub use georeference::{
    GeoAxis, GeoCoordinateSystem, GeoCoordinateSystemKind, GEODATA_DICTIONARY_KEY,
};
mod handle_reservation;
pub(crate) mod handle_usage;
pub use handle_reservation::{HandleReservation, HandleReservationError, HandleReservationIter};
mod app_id_usage;
mod gone_names;
mod legacy_header;
mod semantic_inventory;
mod stored_parts;
pub(crate) use stored_parts::{NameTable, Named, NamedKind, PartRecord, StoredParts};
pub(crate) use dim_header::{
    apply_dimension_arrow_header, dimension_arrow_dxf_name, sync_dimension_arrow_header,
};
pub use legacy_header::LegacyHeaderState;
pub use semantic_inventory::*;
mod block_graph;
pub use block_graph::BlockGraph;
mod dynamic_properties;
mod explode;
mod mirror;
pub(crate) mod vertex_ids;
pub use dynamic_properties::DynamicBlockProperty;

#[cfg(feature = "serde")]
fn default_sketch_tolerance() -> f64 {
    0.5
}

#[cfg(feature = "serde")]
fn default_show_history_mode() -> i16 {
    1
}

#[derive(Default)]
struct EntityChangeRecorderInner {
    before: HashMap<Handle, Option<Arc<EntityType>>>,
    order: Vec<Handle>,
}

/// First-touch entity recorder used by document transactions.
///
/// It lives outside `CadDocument`, so serialization/equality and ordinary
/// document clones remain pure drawing data. The active recorder is associated
/// with a document address only for the synchronous mutation scope.
#[derive(Default)]
pub struct EntityChangeRecorder {
    inner: Mutex<EntityChangeRecorderInner>,
}

impl EntityChangeRecorder {
    fn record(&self, handle: Handle, before: Option<Arc<EntityType>>) {
        let mut inner = self.inner.lock().unwrap_or_else(|err| err.into_inner());
        if !inner.before.contains_key(&handle) {
            inner.order.push(handle);
            inner.before.insert(handle, before);
        }
    }

    pub fn take_before_images(&self) -> Vec<(Handle, Option<Arc<EntityType>>)> {
        let mut inner = self.inner.lock().unwrap_or_else(|err| err.into_inner());
        let order = std::mem::take(&mut inner.order);
        order
            .into_iter()
            .map(|handle| (handle, inner.before.remove(&handle).flatten()))
            .collect()
    }
}

thread_local! {
    static ENTITY_CHANGE_RECORDERS:
        std::cell::RefCell<HashMap<usize, Arc<EntityChangeRecorder>>> =
        std::cell::RefCell::new(HashMap::new());
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SolidHistoryGraph {
    pub root: Handle,
    pub nodes: Vec<Handle>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub evaluation_graph: Option<Handle>,
}

const SOLID_HISTORY_NODE_FLAGS: i32 = 32;

fn solid_history_node_id(base: &SolidHistoryNodeBase) -> i32 {
    base.node_id()
}

/// DWG header variables containing drawing settings
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct HeaderVariables {
    /// Independent current view/drafting state from an R12 header.
    #[cfg_attr(feature = "serde", serde(default))]
    pub legacy: Option<LegacyHeaderState>,
    /// The `$DIM…` header variables a DXF file carried. `None` when the header
    /// was read from a DWG or made new: every dimension variable is then the
    /// drawing's own. A dimension variable a DXF left out keeps its default
    /// here, and stands for the current dimension style's value.
    #[cfg_attr(feature = "serde", serde(default))]
    pub dxf_dim_variables: Option<std::collections::BTreeSet<String>>,
    // ==================== Version-specific Flags ====================
    /// REQUIREDVERSIONS (R2013+) - Bit coded required versions
    pub required_versions: i64,
    /// `$ACADMAINTVER` as a DXF header carries it (AutoCAD's maintenance build
    /// number, for example 329 for an AC1032 save). 0 when the file has none, as a
    /// DWG's header does not. Not the DWG file-header byte that
    /// [`CadDocument::maintenance_version`] holds, which is a different quantity.
    pub acad_maintenance_version: i32,

    // ==================== Drawing Mode Flags ====================
    /// DIMASO - Associates dimensions with geometry
    pub associate_dimensions: bool,
    /// DIMSHO - Updates dimensions while dragging
    pub update_dimensions_while_dragging: bool,
    /// ORTHOMODE - Orthogonal mode on/off
    pub ortho_mode: bool,
    /// FILLMODE - Fill mode for solids/hatches
    pub fill_mode: bool,
    /// QTEXTMODE - Quick text mode (boxes instead of text)
    pub quick_text_mode: bool,
    /// MIRRTEXT - Mirror text on/off
    pub mirror_text: bool,
    /// REGENMODE - Auto regeneration mode
    pub regen_mode: bool,
    /// LIMCHECK - Limits checking on/off
    pub limit_check: bool,
    /// PLIMCHECK - Paper space limits checking
    pub paper_space_limit_check: bool,
    /// PLINEGEN - Line type pattern generation for polylines
    pub polyline_linetype_generation: bool,
    /// PSLTSCALE - Paper space line type scaling (0=viewport, 1=normal)
    pub paper_space_linetype_scaling: bool,
    /// TILEMODE - Show model space (tile mode)
    pub show_model_space: bool,
    /// USRTIMER - User timer on/off
    pub user_timer: bool,
    /// SKPOLY - Object type generated by SKETCH (0=line, 1=polyline, 2=spline)
    #[cfg_attr(feature = "serde", serde(default))]
    pub sketch_type: i16,
    /// WORLDVIEW - World view on/off
    pub world_view: bool,
    /// VISRETAIN - Retain xref visibility settings
    pub retain_xref_visibility: bool,
    /// DISPSILH - Silhouette display for 3D objects
    pub display_silhouette: bool,
    /// PELLIPSE - ELLIPSE draws a polyline approximation instead of a true
    /// ellipse (DWG header only; DXF has no such variable).
    pub create_ellipse_as_polyline: bool,
    /// SPLFRAME - Display spline control polygon
    pub spline_frame: bool,
    /// DELOBJ - Delete source objects for regions/solids
    pub delete_objects: bool,
    /// SOLIDHIST - Record construction history for subsequently created solids
    #[cfg_attr(feature = "serde", serde(default))]
    pub record_solid_history: bool,
    /// SHOWHIST - Global solid-history display override (0=hide, 1=per-object, 2=show)
    #[cfg_attr(feature = "serde", serde(default = "default_show_history_mode"))]
    pub show_solid_history: i16,
    /// DRAGMODE - Drag mode (0=off, 1=on request, 2=auto)
    pub drag_mode: i16,
    /// BLIPMODE - Blip mode on/off
    pub blip_mode: bool,
    /// ATTREQ - Attribute entry dialogs
    pub attribute_request: bool,
    /// ATTDIA - Attribute dialog mode
    pub attribute_dialog: bool,

    // ==================== Unit Settings ====================
    /// LUNITS - Linear units format (0=Scientific, 1=Decimal, 2=Engineering, 3=Architectural, 4=Fractional)
    pub linear_unit_format: i16,
    /// LUPREC - Linear unit precision (0-8)
    pub linear_unit_precision: i16,
    /// AUNITS - Angular units format (0=Decimal degrees, 1=DMS, 2=Gradians, 3=Radians, 4=Surveyor)
    pub angular_unit_format: i16,
    /// AUPREC - Angular unit precision (0-8)
    pub angular_unit_precision: i16,
    /// INSUNITS - Insertion units (0=Unitless, 1=Inches, 2=Feet, etc.)
    pub insertion_units: i16,
    /// ATTMODE - Attribute display mode (0=off, 1=normal, 2=all)
    pub attribute_visibility: i16,
    /// PDMODE - Point display mode
    pub point_display_mode: i16,
    /// USERI1-5 - User integer variables
    pub user_int1: i16,
    pub user_int2: i16,
    pub user_int3: i16,
    pub user_int4: i16,
    pub user_int5: i16,
    /// COORDS - Coordinate display mode
    pub coords_mode: i16,
    /// OSMODE - Object snap mode bits
    pub object_snap_mode: i32,
    /// PICKSTYLE - Pick style
    pub pick_style: i16,
    /// SPLINETYPE - Spline type (5=quadratic, 6=cubic)
    pub spline_type: i16,
    /// SPLINESEGS - Spline segments for approximation
    pub spline_segments: i16,
    /// SPLINESEGQS - Spline segments for surface fit
    pub spline_segs_surface: i16,
    /// SURFU - Surface U density
    pub surface_u_density: i16,
    /// SURFV - Surface V density
    pub surface_v_density: i16,
    /// SURFTYPE - Surface type
    pub surface_type: i16,
    /// SURFTAB1 - Surface tabulation 1
    pub surface_tab1: i16,
    /// SURFTAB2 - Surface tabulation 2
    pub surface_tab2: i16,
    /// SHADEDGE - Shade edge mode
    pub shade_edge: i16,
    /// SHADEDIF - Shade diffuse percentage
    pub shade_diffuse: i16,
    /// MAXACTVP - Maximum active viewports
    pub max_active_viewports: i16,
    /// ISOLINES - Isolines on surfaces
    pub isolines: i16,
    /// CMLJUST - Multiline justification
    pub multiline_justification: i16,
    /// TEXTQLTY - Text quality for TrueType
    pub text_quality: i16,
    /// SORTENTS - Entity sort flags
    pub sort_entities: i16,
    /// INDEXCTL - Index control flags
    pub index_control: i16,
    /// HIDETEXT - Hide text during HIDE command
    pub hide_text: i16,
    /// XCLIPFRAME - Xref clipping frame visibility
    pub xclip_frame: i16,
    pub dwf_frame: i16,
    pub dgn_frame: i16,
    /// HALOGAP - Halo gap percentage
    pub halo_gap: i16,
    /// OBSCOLOR - Obscured line color
    pub obscured_color: i16,
    /// OBSLTYPE - Obscured line type
    pub obscured_linetype: i16,
    /// INTERSECTIONDISPLAY - Intersection polyline display
    pub intersection_display: i16,
    /// INTERSECTIONCOLOR - Intersection polyline color
    pub intersection_color: i16,
    /// INTERFERECOLOR - Color of interference objects
    pub interference_color: Color,
    /// INTERFEREOBJVS - Visual style handle for interference objects
    pub interference_object_visual_style_handle: Handle,
    /// INTERFEREVPVS - Visual style handle for interference viewports
    pub interference_viewport_visual_style_handle: Handle,
    /// REALWORLDSCALE - Materials use real-world scale
    pub real_world_scale: bool,
    /// LIGHTGLYPHDISPLAY - Light glyphs shown
    pub light_glyph_display: u8,
    /// TILEMODELIGHTSYNCH - Lighting synchronized between model and layouts
    pub tile_model_light_synch: u8,
    /// PSOLWIDTH - Default polysolid width
    pub polysolid_width: f64,
    /// PSOLHEIGHT - Default polysolid height
    pub polysolid_height: f64,
    /// 3DDWFPREC - 3D DWF precision
    pub dwf_3d_precision: f64,
    /// DIMFXL - Fixed extension line length
    pub dim_fixed_ext_line_length: f64,
    /// DIMFXLON - Extension lines have the fixed length DIMFXL
    pub dim_fixed_ext_line_on: bool,
    /// DIMARCSYM - Arc length symbol placement (0 before the text, 1 above, 2 none)
    pub dim_arc_symbol: i16,
    /// DIMJOGANG - Jogged radius dimension angle (radians)
    pub dim_jog_angle: f64,
    /// DIMTFILL - Dimension text background fill
    pub dim_text_fill: i16,
    /// DIMTFILLCLR - Dimension text background fill color
    pub dim_text_fill_color: Color,
    /// DIMTXTDIRECTION - Dimension text reads right to left
    pub dim_text_direction: bool,
    /// DIMALTMZF - Alternate units zero suppression scale factor
    pub dim_alt_mzf: f64,
    /// DIMALTMZS - Alternate units zero suppression text
    pub dim_alt_mzs: String,
    /// DIMMZF - Zero suppression scale factor
    pub dim_mzf: f64,
    /// DIMMZS - Zero suppression text
    pub dim_mzs: String,
    /// CSHADOW - Shadow casting mode of new objects
    pub cast_shadow: i16,
    /// UCSORGTOP, BOTTOM, LEFT, RIGHT, FRONT, BACK
    pub ucs_ortho_origins: [Vector3; 6],
    /// PUCSORGTOP, BOTTOM, LEFT, RIGHT, FRONT, BACK
    pub paper_ucs_ortho_origins: [Vector3; 6],
    /// DIMASSOC - Dimension associativity (0=no, 1=non-exploded, 2=associative)
    pub dimension_associativity: i16,
    /// PROJECTNAME - Project name
    pub project_name: String,

    // ==================== Scale/Size Defaults ====================
    /// LTSCALE - Global linetype scale
    pub linetype_scale: f64,
    /// TEXTSIZE - Default text height
    pub text_height: f64,
    /// TRACEWID - Default trace width
    pub trace_width: f64,
    /// SKETCHINC - Sketch increment
    pub sketch_increment: f64,
    /// SKTOLERANCE - Fit tolerance used when SKETCH creates splines
    #[cfg_attr(feature = "serde", serde(default = "default_sketch_tolerance"))]
    pub sketch_tolerance: f64,
    /// THICKNESS - Default thickness
    pub thickness: f64,
    /// PDSIZE - Point display size
    pub point_display_size: f64,
    /// PLINEWID - Default polyline width
    pub polyline_width: f64,
    /// CELTSCALE - Current entity linetype scale
    pub current_entity_linetype_scale: f64,
    /// VIEWTWIST - View twist angle
    pub view_twist: f64,
    /// FILLETRAD - Fillet radius
    pub fillet_radius: f64,
    /// CHAMFERA - Chamfer distance A
    pub chamfer_distance_a: f64,
    /// CHAMFERB - Chamfer distance B
    pub chamfer_distance_b: f64,
    /// CHAMFERC - Chamfer length
    pub chamfer_length: f64,
    /// CHAMFERD - Chamfer angle
    pub chamfer_angle: f64,
    /// ANGBASE - Base angle
    pub angle_base: f64,
    /// ANGDIR - Angular direction (0=counterclockwise, 1=clockwise)
    pub angle_direction: i16,
    /// ELEVATION - Current elevation
    pub elevation: f64,
    /// PELEVATION - Paper space elevation
    pub paper_elevation: f64,
    /// FACETRES - Facet resolution
    pub facet_resolution: f64,
    /// CMLSCALE - Multiline scale
    pub multiline_scale: f64,
    /// USERR1-5 - User real variables
    pub user_real1: f64,
    pub user_real2: f64,
    pub user_real3: f64,
    pub user_real4: f64,
    pub user_real5: f64,
    /// PSVPSCALE - Viewport default view scale factor (R2000+)
    pub viewport_scale_factor: f64,
    /// CANNOSCALE - Name of the current annotation scale for the active
    /// space, e.g. "1:50" (R2008+). Default "1:1".
    pub current_annotation_scale: String,
    /// CANNOSCALEVALUE - Value of the current annotation scale as a
    /// paper/drawing factor: 1:50 -> 0.02, 2:1 -> 2.0 (R2008+). Default 1.0.
    pub annotation_scale_value: f64,
    /// SHADOWPLANELOCATION - Shadow plane Z location
    pub shadow_plane_location: f64,
    /// LOFTANG1 - Loft angle 1
    pub loft_angle1: f64,
    /// LOFTANG2 - Loft angle 2
    pub loft_angle2: f64,
    /// LOFTMAG1 - Loft magnitude 1
    pub loft_magnitude1: f64,
    /// LOFTMAG2 - Loft magnitude 2
    pub loft_magnitude2: f64,
    /// LOFTPARAM - Loft parameters
    pub loft_param: i16,
    /// LOFTNORMALS - Loft normals mode
    pub loft_normals: i16,
    /// LATITUDE - Geographic latitude
    pub latitude: f64,
    /// LONGITUDE - Geographic longitude
    pub longitude: f64,
    /// NORTHDIRECTION - North direction angle
    pub north_direction: f64,
    /// TIMEZONE - Time zone
    pub timezone: i32,
    /// STEPSPERSEC - Steps per second for walk/fly
    pub steps_per_second: f64,
    /// STEPSIZE - Step size for walk/fly
    pub step_size: f64,
    /// LENSLENGTH - Camera lens length
    pub lens_length: f64,
    /// CAMERAHEIGHT - Camera height
    pub camera_height: f64,
    /// CAMERADISPLAY - Camera display mode
    pub camera_display: bool,

    // ==================== Current Entity Settings ====================
    /// CECOLOR - Current entity color
    pub current_entity_color: Color,
    /// CELWEIGHT - Current line weight
    pub current_line_weight: i16,
    /// CEPSNTYPE - Current plot style name type (0 ByLayer, 1 ByBlock,
    /// 2 the dictionary default, 3 the style in `current_plotstyle_handle`)
    pub current_plotstyle_type: i16,
    /// CEPSNID - The current plot style when CEPSNTYPE is 3: a placeholder
    /// in the ACAD_PLOTSTYLENAME dictionary
    pub current_plotstyle_handle: Handle,
    /// ENDCAPS - Line end cap style
    pub end_caps: i16,
    /// JOINSTYLE - Line join style
    pub join_style: i16,
    /// LWDISPLAY - Lineweight display on/off
    pub lineweight_display: bool,
    /// XEDIT - In-place xref editing
    pub xedit: bool,
    /// EXTNAMES - Extended symbol names (R2000+)
    pub extended_names: bool,
    /// PSTYLEMODE - Plot style mode (0=named, 1=color-dependent)
    pub plotstyle_mode: bool,
    /// OLESTARTUP - OLE startup
    pub ole_startup: bool,

    // ==================== Dimension Variables ====================
    /// DIMSCALE - Overall dimension scale factor
    pub dim_scale: f64,
    /// DIMASZ - Dimension arrow size
    pub dim_arrow_size: f64,
    /// DIMEXO - Extension line offset
    pub dim_ext_line_offset: f64,
    /// DIMDLI - Dimension line increment
    pub dim_line_increment: f64,
    /// DIMEXE - Extension line extension
    pub dim_ext_line_extension: f64,
    /// DIMRND - Dimension rounding
    pub dim_rounding: f64,
    /// DIMDLE - Dimension line extension
    pub dim_line_extension: f64,
    /// DIMTP - Dimension tolerance plus
    pub dim_tolerance_plus: f64,
    /// DIMTM - Dimension tolerance minus
    pub dim_tolerance_minus: f64,
    /// DIMTXT - Dimension text height
    pub dim_text_height: f64,
    /// DIMCEN - Center mark size
    pub dim_center_mark: f64,
    /// DIMTSZ - Tick size
    pub dim_tick_size: f64,
    /// DIMALTF - Alternate unit scale factor
    pub dim_alt_scale: f64,
    /// DIMLFAC - Linear measurements scale factor
    pub dim_linear_scale: f64,
    /// DIMTVP - Text vertical position
    pub dim_text_vertical_pos: f64,
    /// DIMTFAC - Tolerance text height scale factor
    pub dim_tolerance_scale: f64,
    /// DIMGAP - Dimension line gap
    pub dim_line_gap: f64,
    /// DIMALTRND - Alternate units rounding
    pub dim_alt_rounding: f64,
    /// DIMTOL - Tolerance generation on/off
    pub dim_tolerance: bool,
    /// DIMLIM - Limits generation on/off
    pub dim_limits: bool,
    /// DIMTIH - Text inside horizontal
    pub dim_text_inside_horizontal: bool,
    /// DIMTOH - Text outside horizontal
    pub dim_text_outside_horizontal: bool,
    /// DIMSE1 - Suppress extension line 1
    pub dim_suppress_ext1: bool,
    /// DIMSE2 - Suppress extension line 2
    pub dim_suppress_ext2: bool,
    /// DIMTAD - Text above dimension line
    pub dim_text_above: i16,
    /// DIMZIN - Zero suppression
    pub dim_zero_suppression: i16,
    /// DIMAZIN - Alternate zero suppression
    pub dim_alt_zero_suppression: i16,
    /// DIMALT - Alternate units on/off
    pub dim_alternate_units: bool,
    /// DIMALTD - Alternate decimal places
    pub dim_alt_decimal_places: i16,
    /// DIMTOFL - Force line inside
    pub dim_force_line_inside: bool,
    /// DIMSAH - Separate arrow blocks
    pub dim_separate_arrows: bool,
    /// DIMTIX - Force text inside
    pub dim_force_text_inside: bool,
    /// DIMSOXD - Suppress outside extension dim
    pub dim_suppress_outside_ext: bool,
    /// DIMCLRD - Dimension line color
    pub dim_line_color: Color,
    /// DIMCLRE - Extension line color
    pub dim_ext_line_color: Color,
    /// DIMCLRT - Dimension text color
    pub dim_text_color: Color,
    /// DIMADEC - Angular decimal places
    pub dim_angular_decimal_places: i16,
    /// DIMDEC - Decimal places
    pub dim_decimal_places: i16,
    /// DIMTDEC - Tolerance decimal places
    pub dim_tolerance_decimal_places: i16,
    /// DIMALTU - Alternate units format
    pub dim_alt_units_format: i16,
    /// DIMALTTD - Alternate tolerance decimal places
    pub dim_alt_tolerance_decimal_places: i16,
    /// DIMAUNIT - Angular units format
    pub dim_angular_units: i16,
    /// DIMFRAC - Fraction format
    pub dim_fraction_format: i16,
    /// DIMLUNIT - Linear unit format
    pub dim_linear_unit_format: i16,
    /// DIMDSEP - Decimal separator
    pub dim_decimal_separator: char,
    /// DIMTMOVE - Text movement
    pub dim_text_movement: i16,
    /// DIMJUST - Horizontal text justification
    pub dim_horizontal_justification: i16,
    /// DIMSD1 - Suppress dimension line 1
    pub dim_suppress_line1: bool,
    /// DIMSD2 - Suppress dimension line 2
    pub dim_suppress_line2: bool,
    /// DIMTOLJ - Tolerance vertical justification
    pub dim_tolerance_justification: i16,
    /// DIMTZIN - Tolerance zero suppression
    pub dim_tolerance_zero_suppression: i16,
    /// DIMALTZ - Alternate tolerance zero suppression
    pub dim_alt_tolerance_zero_suppression: i16,
    /// DIMALTTZ - Alternate tolerance zero suppression (tight)
    pub dim_alt_tolerance_zero_tight: i16,
    /// DIMFIT/DIMATFIT - Fit options
    pub dim_fit: i16,
    /// DIMFIT - the R13 fit variable that R2000 replaced with DIMATFIT
    pub dim_fit_r13: i16,
    /// DIMUNIT - the R13 unit format variable that R2000 replaced with DIMLUNIT
    pub dim_unit: i16,
    /// UNITMODE - display of fractional, feet and inches units
    pub unit_mode: i16,
    /// DIMUPT - User positioned text
    pub dim_user_positioned_text: bool,
    /// DIMPOST - Primary units suffix
    pub dim_post: String,
    /// DIMAPOST - Alternate units suffix
    pub dim_alt_post: String,
    /// DIMBLK - Arrow block name
    pub dim_arrow_block: String,
    /// DIMBLK1 - First arrow block name
    pub dim_arrow_block1: String,
    /// DIMBLK2 - Second arrow block name
    pub dim_arrow_block2: String,
    /// DIMLDRBLK - Leader arrow block name
    pub dim_leader_arrow_block: String,

    // ==================== Extents and Limits ====================
    /// INSBASE - Model space insertion base point
    pub model_space_insertion_base: Vector3,
    /// EXTMIN - Model space extents min
    pub model_space_extents_min: Vector3,
    /// EXTMAX - Model space extents max
    pub model_space_extents_max: Vector3,
    /// LIMMIN - Model space limits min
    pub model_space_limits_min: Vector2,
    /// LIMMAX - Model space limits max
    pub model_space_limits_max: Vector2,

    /// Paper space insertion base point
    pub paper_space_insertion_base: Vector3,
    /// Paper space extents min
    pub paper_space_extents_min: Vector3,
    /// Paper space extents max
    pub paper_space_extents_max: Vector3,
    /// Paper space limits min
    pub paper_space_limits_min: Vector2,
    /// Paper space limits max
    pub paper_space_limits_max: Vector2,

    // ==================== UCS Settings ====================
    /// UCSBASE - UCS base name
    pub ucs_base: String,
    /// Model space UCS name
    pub model_space_ucs_name: String,
    /// Paper space UCS name  
    pub paper_space_ucs_name: String,
    /// Model space UCS origin
    pub model_space_ucs_origin: Vector3,
    /// Model space UCS X axis
    pub model_space_ucs_x_axis: Vector3,
    /// Model space UCS Y axis
    pub model_space_ucs_y_axis: Vector3,
    /// Paper space UCS origin
    pub paper_space_ucs_origin: Vector3,
    /// Paper space UCS X axis
    pub paper_space_ucs_x_axis: Vector3,
    /// Paper space UCS Y axis
    pub paper_space_ucs_y_axis: Vector3,
    /// UCSORTHOREF - UCS orthographic reference
    pub ucs_ortho_ref: Handle,
    /// UCSORTHOVIEW - UCS orthographic view type
    pub ucs_ortho_view: i16,
    /// PUCSORTHOREF - Paper space UCS orthographic reference  
    pub paper_ucs_ortho_ref: Handle,
    /// PUCSORTHOVIEW - Paper space UCS orthographic view type
    pub paper_ucs_ortho_view: i16,
    /// PUCSBASE - name of the UCS the paper space orthographic origins are relative to
    pub paper_ucs_base: String,
    /// UCSNAME (MSPACE) - handle of the UCS record `model_space_ucs_name` names.
    /// A DWG stores this handle; the DWG writer sets it from the name.
    pub model_space_ucs_handle: Handle,
    /// UCSNAME (PSPACE) - handle of the UCS record `paper_space_ucs_name` names.
    /// A DWG stores this handle; the DWG writer sets it from the name.
    pub paper_space_ucs_handle: Handle,

    // ==================== Handles/References ====================
    /// HANDSEED - Next available handle
    pub handle_seed: u64,
    /// Current layer handle
    pub current_layer_handle: Handle,
    /// Current text style handle
    pub current_text_style_handle: Handle,
    /// Current linetype handle
    pub current_linetype_handle: Handle,
    /// Current dimension style handle
    pub current_dimstyle_handle: Handle,
    /// Current multiline style handle
    pub current_multiline_style_handle: Handle,
    /// Current material handle
    pub current_material_handle: Handle,
    /// Dimension text style handle
    pub dim_text_style_handle: Handle,
    /// Dimension linetype handle
    pub dim_linetype_handle: Handle,
    /// Dimension linetype 1 handle
    pub dim_linetype1_handle: Handle,
    /// Dimension linetype 2 handle
    pub dim_linetype2_handle: Handle,
    /// Dimension arrow block handle
    pub dim_arrow_block_handle: Handle,
    /// Dimension arrow block 1 handle
    pub dim_arrow_block1_handle: Handle,
    /// Dimension arrow block 2 handle
    pub dim_arrow_block2_handle: Handle,
    /// Leader arrow block handle (DIMLDRBLK)
    pub dim_leader_arrow_block_handle: Handle,
    /// DIMTXSTY - name of the dimension text style
    pub dim_text_style_name: String,
    /// DIMLTYPE - name of the dimension line linetype
    pub dim_linetype_name: String,
    /// DIMLTEX1 - name of the first extension line linetype
    pub dim_linetype1_name: String,
    /// DIMLTEX2 - name of the second extension line linetype
    pub dim_linetype2_name: String,
    /// DIMLWD - Dimension line weight
    pub dim_line_weight: i16,
    /// DIMLWE - Extension line weight
    pub dim_ext_line_weight: i16,

    // ==================== Table Control Object Handles ====================
    /// Block table control object
    pub block_control_handle: Handle,
    /// Layer table control object
    pub layer_control_handle: Handle,
    /// Text style table control object
    pub style_control_handle: Handle,
    /// Linetype table control object
    pub linetype_control_handle: Handle,
    /// View table control object
    pub view_control_handle: Handle,
    /// UCS table control object
    pub ucs_control_handle: Handle,
    /// Viewport table control object
    pub vport_control_handle: Handle,
    /// AppId table control object
    pub appid_control_handle: Handle,
    /// Dimension style table control object
    pub dimstyle_control_handle: Handle,
    /// Additional pointers stored in order after the DWG dimension style table entries.
    pub dimstyle_control_pointers: Vec<Handle>,
    /// VPEntHdr table control object
    pub vpent_hdr_control_handle: Handle,
    /// Current legacy viewport-entity table record (R13-R2000)
    pub current_vx_handle: Handle,

    // ==================== Dictionary Handles ====================
    /// Named objects dictionary
    pub named_objects_dict_handle: Handle,
    /// ACAD_GROUP dictionary
    pub acad_group_dict_handle: Handle,
    /// ACAD_MLINESTYLE dictionary
    pub acad_mlinestyle_dict_handle: Handle,
    /// ACAD_LAYOUT dictionary (R2000+)
    pub acad_layout_dict_handle: Handle,
    /// ACAD_PLOTSETTINGS dictionary (R2000+)
    pub acad_plotsettings_dict_handle: Handle,
    /// ACAD_PLOTSTYLENAME dictionary (R2000+)
    pub acad_plotstylename_dict_handle: Handle,
    /// ACAD_MATERIAL dictionary (R2007+)
    pub acad_material_dict_handle: Handle,
    /// ACAD_COLOR dictionary (R2007+)
    pub acad_color_dict_handle: Handle,
    /// ACAD_VISUALSTYLE dictionary (R2007+)
    pub acad_visualstyle_dict_handle: Handle,

    // ==================== Block Record Handles ====================
    /// *MODEL_SPACE block record
    pub model_space_block_handle: Handle,
    /// *PAPER_SPACE block record
    pub paper_space_block_handle: Handle,
    /// BYLAYER linetype
    pub bylayer_linetype_handle: Handle,
    /// BYBLOCK linetype
    pub byblock_linetype_handle: Handle,
    /// CONTINUOUS linetype
    pub continuous_linetype_handle: Handle,

    // ==================== Date/Time ====================
    /// Document creation time (Julian date)
    pub create_date_julian: f64,
    /// Document update time (Julian date)
    pub update_date_julian: f64,
    pub universal_create_date_julian: f64,
    pub universal_update_date_julian: f64,
    /// Total editing time in days
    pub total_editing_time: f64,
    /// User elapsed time in days
    pub user_elapsed_time: f64,

    // ==================== Metadata ====================
    /// Fingerprint GUID
    pub fingerprint_guid: String,
    /// Version GUID
    pub version_guid: String,
    /// Menu file name
    pub menu_name: String,
    /// DWGCODEPAGE
    pub code_page: String,
    /// LASTSAVEDBY
    pub last_saved_by: String,
    /// HYPERLINKBASE
    pub hyperlink_base: String,
    /// STYLESHEET
    pub stylesheet: String,

    // ==================== Misc ====================
    /// MEASUREMENT - Drawing units (0=English, 1=Metric)
    pub measurement: i16,
    /// The template description, asked when a drawing is saved as a DWT (DWG only)
    pub template_description: String,
    /// PROXYGRAPHICS - Show proxy graphics
    pub proxy_graphics: i16,
    /// TREEDEPTH - Tree depth for spatial index
    pub tree_depth: i16,
    /// CMLSTYLE - Current multiline style name
    pub multiline_style: String,
    /// CELTYPE - Current linetype name
    pub current_linetype_name: String,
    /// CLAYER - Current layer name
    pub current_layer_name: String,
    /// TEXTSTYLE - Current text style name
    pub current_text_style_name: String,
    /// DIMSTYLE - Current dimension style name
    pub current_dimstyle_name: String,
    /// CTABLESTYLE - Current table style name
    pub current_table_style_name: String,
    /// CMLEADERSTYLE - Current multileader style name
    pub current_mleader_style_name: String,
}

impl HeaderVariables {
    pub fn universal_create_or_local(&self) -> f64 {
        if self.universal_create_date_julian != 0.0 {
            self.universal_create_date_julian
        } else {
            self.create_date_julian
        }
    }

    pub fn universal_update_or_local(&self) -> f64 {
        if self.universal_update_date_julian != 0.0 {
            self.universal_update_date_julian
        } else {
            self.update_date_julian
        }
    }
}

impl Default for HeaderVariables {
    fn default() -> Self {
        Self {
            legacy: None,
            dxf_dim_variables: None,
            // Version-specific flags
            required_versions: 0,
            acad_maintenance_version: 0,

            // Drawing mode flags
            associate_dimensions: true,
            update_dimensions_while_dragging: true,
            ortho_mode: false,
            fill_mode: true,
            quick_text_mode: false,
            mirror_text: false,
            regen_mode: true,
            limit_check: false,
            paper_space_limit_check: false,
            polyline_linetype_generation: false,
            paper_space_linetype_scaling: true,
            show_model_space: true,
            user_timer: true,
            sketch_type: 0,
            world_view: true,
            retain_xref_visibility: true,
            display_silhouette: true,
            create_ellipse_as_polyline: false,
            spline_frame: false,
            delete_objects: true,
            record_solid_history: false,
            show_solid_history: 1,
            drag_mode: 2,
            blip_mode: false,
            attribute_request: true,
            attribute_dialog: true,

            // Unit settings
            linear_unit_format: 2, // Decimal
            linear_unit_precision: 4,
            angular_unit_format: 0, // Decimal degrees
            angular_unit_precision: 0,
            insertion_units: 0, // Unitless
            attribute_visibility: 1,
            point_display_mode: 0,
            user_int1: 0,
            user_int2: 0,
            user_int3: 0,
            user_int4: 0,
            user_int5: 0,
            coords_mode: 2,
            object_snap_mode: 0,
            pick_style: 1,
            spline_type: 6,
            spline_segments: 8,
            spline_segs_surface: 6,
            surface_u_density: 6,
            surface_v_density: 6,
            surface_type: 6,
            surface_tab1: 6,
            surface_tab2: 6,
            shade_edge: 3,
            shade_diffuse: 70,
            max_active_viewports: 64,
            isolines: 4,
            multiline_justification: 0,
            text_quality: 50,
            sort_entities: 127,
            index_control: 0,
            hide_text: 1,
            // ACAD's default: clip frames display (not plotted). Older
            // headers (R2000) don't carry the variable at all, so the default
            // must match what ACAD shows for them.
            xclip_frame: 2,
            // New drawings show DWF frames without plotting them and hide
            // DGN frames.
            dwf_frame: 2,
            dgn_frame: 0,
            halo_gap: 0,
            obscured_color: 257,
            obscured_linetype: 0,
            intersection_display: 0,
            intersection_color: 257,
            interference_color: Color::from_index(1),
            interference_object_visual_style_handle: Handle::NULL,
            interference_viewport_visual_style_handle: Handle::NULL,
            real_world_scale: true,
            light_glyph_display: 1,
            tile_model_light_synch: 1,
            polysolid_width: 0.25,
            polysolid_height: 4.0,
            dwf_3d_precision: 2.0,
            dim_fixed_ext_line_length: 1.0,
            dim_fixed_ext_line_on: false,
            dim_arc_symbol: 0,
            dim_jog_angle: std::f64::consts::FRAC_PI_4,
            dim_text_fill: 0,
            dim_text_fill_color: Color::ByBlock,
            dim_text_direction: false,
            dim_alt_mzf: 100.0,
            dim_alt_mzs: String::new(),
            dim_mzf: 100.0,
            dim_mzs: String::new(),
            cast_shadow: 0,
            ucs_ortho_origins: [Vector3::ZERO; 6],
            paper_ucs_ortho_origins: [Vector3::ZERO; 6],
            dimension_associativity: 2,
            project_name: String::new(),

            // Scale/size defaults
            linetype_scale: 1.0,
            text_height: 2.5,
            trace_width: 0.05,
            sketch_increment: 0.1,
            sketch_tolerance: 0.5,
            thickness: 0.0,
            point_display_size: 0.0,
            polyline_width: 0.0,
            current_entity_linetype_scale: 1.0,
            view_twist: 0.0,
            fillet_radius: 0.0,
            chamfer_distance_a: 0.0,
            chamfer_distance_b: 0.0,
            chamfer_length: 0.0,
            chamfer_angle: 0.0,
            angle_base: 0.0,
            angle_direction: 0,
            elevation: 0.0,
            paper_elevation: 0.0,
            facet_resolution: 0.5,
            multiline_scale: 1.0,
            user_real1: 0.0,
            user_real2: 0.0,
            user_real3: 0.0,
            user_real4: 0.0,
            user_real5: 0.0,
            viewport_scale_factor: 0.0,
            current_annotation_scale: "1:1".to_string(),
            annotation_scale_value: 1.0,
            shadow_plane_location: 0.0,
            loft_angle1: std::f64::consts::FRAC_PI_2,
            loft_angle2: std::f64::consts::FRAC_PI_2,
            loft_magnitude1: 0.0,
            loft_magnitude2: 0.0,
            loft_param: 7,
            loft_normals: 1,
            latitude: 37.795,
            longitude: -122.394,
            north_direction: 0.0,
            timezone: -8000,
            steps_per_second: 2.0,
            step_size: 6.0,
            lens_length: 50.0,
            camera_height: 0.0,
            camera_display: false,

            // Current entity settings
            current_entity_color: Color::ByLayer,
            current_line_weight: -1, // ByLayer
            current_plotstyle_type: 0,
            current_plotstyle_handle: Handle::NULL,
            end_caps: 0,
            join_style: 0,
            lineweight_display: false,
            xedit: true,
            extended_names: true,
            plotstyle_mode: true,
            ole_startup: false,

            // Dimension variables
            dim_scale: 1.0,
            dim_arrow_size: 0.18,
            dim_ext_line_offset: 0.0625,
            dim_line_increment: 0.38,
            dim_ext_line_extension: 0.18,
            dim_rounding: 0.0,
            dim_line_extension: 0.0,
            dim_tolerance_plus: 0.0,
            dim_tolerance_minus: 0.0,
            dim_text_height: 0.18,
            dim_center_mark: 0.09,
            dim_tick_size: 0.0,
            dim_alt_scale: 25.4,
            dim_linear_scale: 1.0,
            dim_text_vertical_pos: 0.0,
            dim_tolerance_scale: 1.0,
            dim_line_gap: 0.09,
            dim_alt_rounding: 0.0,
            dim_tolerance: false,
            dim_limits: false,
            dim_text_inside_horizontal: true,
            dim_text_outside_horizontal: true,
            dim_suppress_ext1: false,
            dim_suppress_ext2: false,
            dim_text_above: 0,
            dim_zero_suppression: 0,
            dim_alt_zero_suppression: 0,
            dim_alternate_units: false,
            dim_alt_decimal_places: 2,
            dim_force_line_inside: false,
            dim_separate_arrows: false,
            dim_force_text_inside: false,
            dim_suppress_outside_ext: false,
            dim_line_color: Color::ByBlock,
            dim_ext_line_color: Color::ByBlock,
            dim_text_color: Color::ByBlock,
            dim_angular_decimal_places: 0,
            dim_decimal_places: 4,
            dim_tolerance_decimal_places: 4,
            dim_alt_units_format: 2,
            dim_alt_tolerance_decimal_places: 4,
            dim_angular_units: 0,
            dim_fraction_format: 0,
            dim_linear_unit_format: 2,
            dim_decimal_separator: '.',
            dim_text_movement: 0,
            dim_horizontal_justification: 0,
            dim_suppress_line1: false,
            dim_suppress_line2: false,
            dim_tolerance_justification: 1,
            dim_tolerance_zero_suppression: 0,
            dim_alt_tolerance_zero_suppression: 0,
            dim_alt_tolerance_zero_tight: 0,
            dim_fit: 3,
            dim_fit_r13: 0,
            dim_unit: 0,
            unit_mode: 0,
            dim_user_positioned_text: false,
            dim_post: String::new(),
            dim_alt_post: String::new(),
            dim_arrow_block: String::new(),
            dim_arrow_block1: String::new(),
            dim_arrow_block2: String::new(),
            dim_leader_arrow_block: String::new(),

            // Extents and limits - Model space
            model_space_insertion_base: Vector3::ZERO,
            model_space_extents_min: Vector3::new(1e20, 1e20, 1e20),
            model_space_extents_max: Vector3::new(-1e20, -1e20, -1e20),
            model_space_limits_min: Vector2::new(0.0, 0.0),
            model_space_limits_max: Vector2::new(0.0, 0.0),

            // Extents and limits - Paper space
            paper_space_insertion_base: Vector3::ZERO,
            paper_space_extents_min: Vector3::new(1e20, 1e20, 1e20),
            paper_space_extents_max: Vector3::new(-1e20, -1e20, -1e20),
            paper_space_limits_min: Vector2::new(0.0, 0.0),
            paper_space_limits_max: Vector2::new(0.0, 0.0),

            // UCS settings
            ucs_base: String::new(),
            model_space_ucs_name: String::new(),
            paper_space_ucs_name: String::new(),
            model_space_ucs_origin: Vector3::ZERO,
            model_space_ucs_x_axis: Vector3::new(1.0, 0.0, 0.0),
            model_space_ucs_y_axis: Vector3::new(0.0, 1.0, 0.0),
            paper_space_ucs_origin: Vector3::ZERO,
            paper_space_ucs_x_axis: Vector3::new(1.0, 0.0, 0.0),
            paper_space_ucs_y_axis: Vector3::new(0.0, 1.0, 0.0),
            ucs_ortho_ref: Handle::NULL,
            ucs_ortho_view: 0,
            paper_ucs_ortho_ref: Handle::NULL,
            paper_ucs_ortho_view: 0,
            paper_ucs_base: String::new(),
            model_space_ucs_handle: Handle::NULL,
            paper_space_ucs_handle: Handle::NULL,

            // Handles
            handle_seed: 1,
            current_layer_handle: Handle::NULL,
            current_text_style_handle: Handle::NULL,
            current_linetype_handle: Handle::NULL,
            current_dimstyle_handle: Handle::NULL,
            current_multiline_style_handle: Handle::NULL,
            current_material_handle: Handle::NULL,
            dim_text_style_handle: Handle::NULL,
            dim_linetype_handle: Handle::NULL,
            dim_linetype1_handle: Handle::NULL,
            dim_linetype2_handle: Handle::NULL,
            dim_arrow_block_handle: Handle::NULL,
            dim_arrow_block1_handle: Handle::NULL,
            dim_arrow_block2_handle: Handle::NULL,
            dim_leader_arrow_block_handle: Handle::NULL,
            dim_text_style_name: String::from("Standard"),
            dim_linetype_name: String::from("ByBlock"),
            dim_linetype1_name: String::from("ByBlock"),
            dim_linetype2_name: String::from("ByBlock"),
            dim_line_weight: -2,     // ByBlock
            dim_ext_line_weight: -2, // ByBlock

            // Table control handles
            block_control_handle: Handle::NULL,
            layer_control_handle: Handle::NULL,
            style_control_handle: Handle::NULL,
            linetype_control_handle: Handle::NULL,
            view_control_handle: Handle::NULL,
            ucs_control_handle: Handle::NULL,
            vport_control_handle: Handle::NULL,
            appid_control_handle: Handle::NULL,
            dimstyle_control_handle: Handle::NULL,
            dimstyle_control_pointers: Vec::new(),
            vpent_hdr_control_handle: Handle::NULL,
            current_vx_handle: Handle::NULL,

            // Dictionary handles
            named_objects_dict_handle: Handle::NULL,
            acad_group_dict_handle: Handle::NULL,
            acad_mlinestyle_dict_handle: Handle::NULL,
            acad_layout_dict_handle: Handle::NULL,
            acad_plotsettings_dict_handle: Handle::NULL,
            acad_plotstylename_dict_handle: Handle::NULL,
            acad_material_dict_handle: Handle::NULL,
            acad_color_dict_handle: Handle::NULL,
            acad_visualstyle_dict_handle: Handle::NULL,

            // Block record handles
            model_space_block_handle: Handle::NULL,
            paper_space_block_handle: Handle::NULL,
            bylayer_linetype_handle: Handle::NULL,
            byblock_linetype_handle: Handle::NULL,
            continuous_linetype_handle: Handle::NULL,

            // Date/time
            create_date_julian: 0.0,
            update_date_julian: 0.0,
            universal_create_date_julian: 0.0,
            universal_update_date_julian: 0.0,
            total_editing_time: 0.0,
            user_elapsed_time: 0.0,

            // Metadata
            fingerprint_guid: String::new(),
            version_guid: String::new(),
            menu_name: String::new(),
            code_page: String::from("ANSI_1252"),
            last_saved_by: String::new(),
            hyperlink_base: String::new(),
            stylesheet: String::new(),

            // Misc
            measurement: 0,
            template_description: String::new(),
            proxy_graphics: 1,
            tree_depth: 3020,
            multiline_style: String::from("Standard"),
            current_linetype_name: String::from("ByLayer"),
            current_layer_name: String::from("0"),
            current_text_style_name: String::from("Standard"),
            current_dimstyle_name: String::from("Standard"),
            current_table_style_name: String::from("Standard"),
            current_mleader_style_name: String::from("Standard"),
        }
    }
}

/// Format of an embedded DWG preview/thumbnail image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum PreviewFormat {
    /// Windows DIB — a `BITMAPINFOHEADER` + palette + pixels, WITHOUT the
    /// 14-byte `BITMAPFILEHEADER`. Prepend a file header to save as `.bmp`.
    Bmp,
    /// Windows Metafile.
    Wmf,
    /// PNG (written by R2013+).
    Png,
}

/// An embedded preview/thumbnail image stored in a DWG file.
///
/// DWG files carry a small raster preview of the drawing, shown by file
/// browsers and the Open dialog. `data` holds the raw stored image bytes in
/// `format`. A DWG can also have preview entries that are not pictures, such
/// as a header entry, even when [`CadDocument::preview`] is `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Preview {
    /// Image encoding of `data`.
    pub format: PreviewFormat,
    /// Raw image bytes exactly as stored in the file (a DIB for `Bmp`).
    pub data: Vec<u8>,
}

/// The program that writes a DWG, as the file names it in its application
/// information. See [`CadDocument::written_by`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct WritingProgram {
    pub name: String,
    pub version: String,
}

/// A decoded `AcDbField` definition (a dynamic text field).
///
/// `evaluator` is the field's evaluator id (DXF 1) — e.g. `"AcVar"` or
/// `"AcDiesel"`. `code` is the field-code string (DXF 2): for a *leaf* field it
/// is the expression to evaluate (e.g. `\AcDiesel $(getvar,"cdate")`); for a
/// *container* field it is the display template with `%<\_FldIdx N>%` markers
/// that reference child fields. Child fields are the fields whose `owner` is
/// this field's handle; `N` counts them in the order of the FIELD object's
/// [`child_fields`](crate::objects::Field::child_fields).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FieldDef {
    pub handle: Handle,
    pub owner: Handle,
    pub evaluator: String,
    pub code: String,
    /// Referenced-object handles targeted by `%<\_ObjIdx N>%` markers in an
    /// `AcObjProp` field code. Empty for other field kinds.
    pub objects: Vec<Handle>,
}

/// Document summary information (the DWG `SummaryInfo` section — the same
/// properties ACAD's DWGPROPS dialog edits). Backs the Document-category
/// dynamic-text fields (Author, Title, Subject, Keywords, Comments,
/// HyperlinkBase, RevisionNumber) plus arbitrary custom properties.
#[derive(Debug, Clone, PartialEq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SummaryInfo {
    pub title: String,
    pub subject: String,
    pub author: String,
    pub keywords: String,
    pub comments: String,
    pub last_saved_by: String,
    pub revision_number: String,
    pub hyperlink_base: String,
    /// Custom document properties as `(name, value)` pairs.
    pub custom_properties: Vec<(String, String)>,
}

/// One physical DWG FileDepList record. Stored and found paths are independent.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FileDependency {
    pub feature: String,
    pub file_name: String,
    pub found_path: String,
    pub fingerprint_guid: Option<String>,
    pub version_guid: Option<String>,
    /// Seconds since 1980-01-01.
    pub timestamp: u32,
    pub file_size: u32,
    pub affects_graphics: bool,
    pub reference_count: u32,
}

/// Where the block record an entity was last listed in stands in the table. Entities arrive in runs with one owner, so
/// this saves a search through every record for each. Only a hint, checked before use: it is no part of the drawing.
#[derive(Debug, Clone, Copy, Default)]
struct LastOwner(usize);

impl PartialEq for LastOwner {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct LegacyMText(pub(crate) HashMap<Handle, Arc<(String, String)>>);

impl PartialEq for LegacyMText {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

// Read provenance is neither drawing content nor a live handle reference.
#[derive(Debug, Clone, Default)]
pub(crate) struct RecompositionTrace(pub(crate) Vec<Handle>);

impl PartialEq for RecompositionTrace {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SourceHatchLinks {
    pub paths: Vec<Vec<Handle>>,
    pub missing: HashSet<Handle>,
}

/// Independent graphic and stroke overrides of a DWG child record folded into
/// a compound parent (`OBJ_VERTEX_2D`, `OBJ_VERTEX_3D`, `OBJ_SEQEND`).
///
/// Only fields that differ from what the writer derives from the parent (or
/// its fixed child default) are populated, so ordinary polylines allocate no
/// entries and parent edits still propagate to unoverridden children.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FoldedRecord {
    pub owner: Handle,
    pub kind: i16,
    pub color: Option<Color>,
    pub invisible: Option<bool>,
    pub linetype_scale: Option<f64>,
    pub line_weight: Option<crate::types::LineWeight>,
    pub linetype: Option<(String, Option<Handle>)>,
}

impl FoldedRecord {
    pub(crate) fn is_empty(&self) -> bool {
        self.color.is_none()
            && self.invisible.is_none()
            && self.linetype_scale.is_none()
            && self.line_weight.is_none()
            && self.linetype.is_none()
    }
}

/// The six independent values retained from the DWG AuxHeader section.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct DwgAuxHeaderValues {
    pub first_save_count: i32,
    pub save_count_part1: i16,
    pub save_count_part2: i16,
    pub later_save_count: i16,
    pub last_save_count: i32,
    pub educational_mark: i32,
}

impl Default for DwgAuxHeaderValues {
    fn default() -> Self {
        Self {
            first_save_count: 1,
            save_count_part1: 1,
            save_count_part2: 0,
            later_save_count: 1,
            last_save_count: 1,
            educational_mark: 0,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DwgXrefManifest {
    pub(crate) source_version: DxfVersion,
    pub(crate) bytes: Vec<u8>,
}

/// The values of the DWG header that the AuxHeader section repeats: its two
/// universal dates, as Julian day and milliseconds, and its next free handle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct DwgAuxHeaderRepeats {
    pub created: (i32, i32),
    pub updated: (i32, i32),
    pub handle_seed: u64,
}

/// A DWG AuxHeader section as the drawing's file held it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DwgSourceAuxHeader {
    /// The exact format of the file.
    pub version: DxfVersion,
    /// The whole section, unpacked.
    pub bytes: Vec<u8>,
    /// What the header of the same file said, as the file stores it: before
    /// the reader converts the dates or changes the document's.
    pub header: DwgAuxHeaderRepeats,
}

/// What the DWG header holds that is no variable of [`HeaderVariables`], and a
/// bit of the list of classes. The
/// meaning of these values is not known. The default is what the writer puts
/// there when it has no file's values, with `None` for what it lays itself.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DwgHeaderUnnamed {
    /// Four numbers, four texts and two longs at the beginning. The texts are
    /// kept as stored: some have a closing zero, which a string has not.
    pub numbers: [f64; 4],
    pub texts: Option<DwgBitRun>,
    pub longs: [i32; 2],
    /// R13 and R14: a short behind them, and the bits DIMSAV and WIREFRAME.
    pub short: i16,
    pub dimsav: bool,
    pub wireframe: bool,
    /// From AC1018 on.
    pub behind_limcheck: bool,
    pub before_useri1: [i32; 3],
    pub behind_tdupdate: [i32; 3],
    /// The days and the milliseconds of TDINDWG and of TDUSRTIMER, which are
    /// variables: one span has several such pairs.
    pub spans: [(i32, i32); 2],
    /// From AC1015 on: TSTACKALIGN and TSTACKSIZE.
    pub text_stack: [i16; 2],
    /// From AC1015 on: the flags without [`Self::NAMED_FLAGS`].
    pub flags: i32,
    /// From AC1021 on.
    pub behind_camera_display: ([i32; 2], f64),
    /// From AC1027 on: a pointer to a dictionary, behind that to the visual
    /// styles.
    pub behind_visual_styles: Handle,
    /// Behind the last field: from AC1021 on up to the texts, before that up
    /// to the end of the data, with the bits that fill the last byte.
    pub behind_fields: Option<DwgBitRun>,
    /// From AC1021 on: behind the last handle, with the bits that fill the
    /// last byte.
    pub behind_handles: Option<DwgBitRun>,
    /// From AC1018 on, of the list of classes: the bit before the first class.
    pub before_classes: bool,
    /// The bytes behind the end mark.
    pub behind_end_mark: Option<Vec<u8>>,
    /// EXTMIN and EXTMAX of model space as read, which are variables: the bits
    /// of x, y and z of each. They tell whether the document's are still the
    /// file's, also where one is no number, which equals nothing.
    pub model_space_extents: Option<[u64; 6]>,
}

impl DwgHeaderUnnamed {
    /// The bits of the flags that [`HeaderVariables`] has variables for.
    pub(crate) const NAMED_FLAGS: i32 = 0x6FFF;
}

impl Default for DwgHeaderUnnamed {
    fn default() -> Self {
        Self {
            numbers: [412148564080.0, 1.0, 1.0, 1.0],
            texts: None,
            longs: [24, 0],
            short: 0,
            dimsav: false,
            wireframe: false,
            behind_limcheck: false,
            before_useri1: [0; 3],
            behind_tdupdate: [0; 3],
            spans: [(0, 0); 2],
            text_stack: [1, 70],
            flags: 0,
            behind_camera_display: ([0; 2], 0.0),
            behind_visual_styles: Handle::NULL,
            behind_fields: None,
            behind_handles: None,
            before_classes: true,
            behind_end_mark: None,
            model_space_extents: None,
        }
    }
}

/// Bits in a row, the first in the highest bit of the first byte.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DwgBitRun {
    pub bytes: Vec<u8>,
    /// How many of the bits in `bytes` count.
    pub count: usize,
}

impl DwgBitRun {
    /// `count` bits of `data` from bit `at` on, or as many as `data` has.
    pub(crate) fn copied(data: &[u8], at: usize, count: usize) -> Self {
        let count = count.min((data.len() * 8).saturating_sub(at));
        let bytes = (0..count.div_ceil(8))
            .map(|index| {
                let first = at / 8 + index;
                let pair = [data[first], data.get(first + 1).copied().unwrap_or(0)];
                (u16::from_be_bytes(pair) << (at % 8)).to_be_bytes()[0]
            })
            .collect();
        Self { bytes, count }
    }
}

/// A section of a DWG file as the file supplied it, whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DwgStoredSection {
    /// The section, unpacked.
    pub bytes: Vec<u8>,
    /// The mark for encryption of the section's entry, as stated.
    pub mark: u64,
    /// Whether the section was decrypted with a password.
    pub decrypted: bool,
    /// The size of the section's pages, as its entry states it; 0 in the
    /// formats before AC1018, which have no pages.
    pub page_size: usize,
    /// Up to which byte the file gave pages. What follows is zeros.
    pub paged_to: usize,
}

impl DwgStoredSection {
    /// The mark for the section's plain bytes: the one read, unless that one
    /// says that they are encrypted.
    pub(crate) fn plain_mark(&self) -> u64 {
        const ENCRYPTED: u64 = 1;
        if self.decrypted || self.mark == ENCRYPTED {
            0
        } else {
            self.mark
        }
    }
}

/// What a DWG file held of one section, with what the document said of the
/// same things when it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DwgSourcePart<T> {
    /// `None` where the file names no such section.
    pub section: Option<DwgStoredSection>,
    pub restated: T,
}

/// The four small sections of a DWG file that a drawing gets back as they
/// were read. One that the file names but did not supply whole is `None`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DwgSourceParts {
    /// The exact format of the file.
    pub version: DxfVersion,
    /// The code page that texts are stored in before AC1021.
    pub code_page: String,
    /// Restates the description and the unit of measurement.
    pub template: Option<DwgSourcePart<(String, i16)>>,
    pub file_dependencies: Option<DwgSourcePart<Vec<FileDependency>>>,
    /// Restates the texts and properties, and the three times.
    pub summary: Option<DwgSourcePart<(SummaryInfo, [u8; 24])>>,
    /// Restates the date of the last save, as Julian day and milliseconds.
    /// Its number moves with the header's next free handle. Both are what the
    /// file's header stated.
    /// Before AC1018 a section without bytes is one that the file lists with
    /// the place 0 and the length 0.
    pub free_space: Option<DwgSourcePart<((i32, i32), u64)>>,
}

/// Forms in which records of a drawing read as it is stored state what the
/// document holds. A save in the same format gives them while it still does.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct DwgStatedForms {
    /// By an entity's record, a line weight's number that says "by the layer"
    /// and is not the one that the writer has for it.
    pub line_weights: HashMap<Handle, u8>,
    /// By a solid, the history it names and how, where that is not softly.
    pub histories: HashMap<Handle, (Handle, DwgReferenceType)>,
    /// The underlays read under the class of a reference, in either way of
    /// reading.
    pub underlays: HashMap<Handle, ReadUnderlay>,
    /// By a step of a solid's history, the material it gives a face and how it
    /// names it, where that is not softly. In either way of reading.
    pub materials: HashMap<Handle, (Handle, DwgReferenceType)>,
}

/// An underlay as its record stated it, under the class
/// [`UnderlayType::reference_name`](crate::entities::UnderlayType::reference_name).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ReadUnderlay {
    pub underlay_type: crate::entities::UnderlayType,
    pub type_code: i16,
    pub definition: Handle,
    /// The bits of its flags that have no name.
    pub unknown_flags: u8,
}

impl DwgStatedForms {
    pub(crate) fn forget(&mut self, record: Handle) {
        self.line_weights.remove(&record);
        self.forget_solid(record);
    }

    /// Forget all but the line weight's number, which is asked for by where the
    /// entity comes from.
    fn forget_solid(&mut self, record: Handle) {
        self.histories.remove(&record);
        self.underlays.remove(&record);
        self.materials.remove(&record);
    }
}

/// An entity that is added to a document is a new one there, also where it is
/// a copy of one that was read or was read itself and taken out.
fn forget_read_form(entity: &mut EntityType) {
    for_each_body(entity, &mut |body, _| body.dwg_read_form = Default::default());
    entity.common_mut().extended_data.set_copied();
    for_each_part_common(entity, &mut |part| part.extended_data.set_copied());
    for_each_subentity_data(entity, &mut |data| data.extended_data.set_copied());
    match entity {
        EntityType::MText(text) => {
            text.dwg_frame_form = Default::default();
            text.forget_read_text();
        }
        EntityType::AttributeDefinition(definition) => {
            definition.embedded_mtext.iter_mut().for_each(|text| text.forget_read_text());
        }
        EntityType::AttributeEntity(attribute) => {
            attribute.embedded_mtext.iter_mut().for_each(|text| text.forget_read_text());
        }
        EntityType::RasterImage(image) => {
            let map = image.stored_class.as_mut().and_then(|class| class.online_map.as_mut());
            if let Some(map) = map {
                map.forget_read_form();
            }
        }
        EntityType::Insert(insert) => {
            let texts = insert.attributes.iter_mut().flat_map(|attribute| &mut attribute.embedded_mtext);
            texts.for_each(|text| text.forget_read_text());
        }
        _ => {}
    }
}

/// An entity as a reading's visitor is handed it, see
/// [`CadDocument::note_visited`].
pub(crate) struct VisitedRecord {
    handle: Handle,
    kind: std::mem::Discriminant<EntityType>,
    surface: Option<crate::entities::SurfaceKind>,
    /// The sums of its bodies that a save would write otherwise.
    bodies: Vec<(u64, usize, u64)>,
    /// The number of its record in the notes of how its bodies are stored, or 0
    /// where it has none.
    record: u64,
}

impl VisitedRecord {
    pub(crate) fn of(entity: &mut EntityType, version: DxfVersion) -> Self {
        let mut bodies = Vec::new();
        let mut record = 0;
        for_each_body(entity, &mut |body, place| {
            if body.is_rewritten_for(version) {
                bodies.push(second_body_sum(body).1);
            }
            body.note_place(place, || {
                if record == 0 {
                    record = next_body_record();
                }
                record
            });
        });
        let surface = Self::surface_of(entity);
        Self { handle: entity.common().handle, kind: std::mem::discriminant(entity), surface, bodies, record }
    }

    /// Each kind of surface is a class of its own in a file.
    fn surface_of(entity: &EntityType) -> Option<crate::entities::SurfaceKind> {
        match entity {
            EntityType::Surface(surface) => Some(surface.kind),
            _ => None,
        }
    }
}

/// A rebuilding by which a DWG read puts another form in the place of what the
/// file stores. A read asked for with
/// [`DwgReader::with_stored_form`](crate::DwgReader::with_stored_form) runs none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DwgRebuilding {
    /// The copies of an annotative object, one for each scale, put together
    /// into one object with a record for each scale.
    AnnotativeObjects,
    /// A block reference that carries a hatch definition of release 14 turned
    /// into a hatch.
    LegacyHatches,
    /// Properties of a visual style restored from its round-trip record.
    VisualStyles,
    /// Cell styles, row types or the starting table of a table style restored
    /// from its round-trip records.
    TableStyles,
}

/// How a DWG file tells one of its parts from the others.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DwgPartId {
    /// The part's name.
    Name(String),
    /// The number the file gives a part that has no name.
    Number(i32),
    /// The place in the file's list, from 1, of a part that has neither a name
    /// nor a number.
    Place(usize),
}

impl std::fmt::Display for DwgPartId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Name(name) => f.write_str(name),
            Self::Number(number) => write!(f, "number {number}"),
            Self::Place(place) => write!(f, "place {place} of the list"),
        }
    }
}

/// Why a part of a DWG file is not in a file written from its drawing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DwgUnwrittenKind {
    /// The library leaves it out on purpose; the drawing loses nothing by it.
    LeftOutByDesign,
    /// The library cannot give it back.
    CannotBeGivenBack,
}

/// A part that a DWG file lists and that a file written from the drawing does
/// not hold.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DwgUnwrittenPart {
    pub id: DwgPartId,
    /// The length the file's list states for the part, in bytes.
    pub length: u64,
    pub kind: DwgUnwrittenKind,
    /// The reason in words.
    pub reason: &'static str,
}

impl std::fmt::Display for DwgUnwrittenPart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "part {} of {} bytes ({})", self.id, self.length, self.reason)
    }
}

/// What a DWG read says of itself, set by the reader alone.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct DwgReadRecord {
    /// Set where the document is a whole drawing read as it is stored.
    pub stored: Option<DwgStoredForm>,
    pub rebuildings: Vec<DwgRebuilding>,
    pub unwritten_parts: Vec<DwgUnwrittenPart>,
}

/// What the file held of the records that a DWG save completes or folds into
/// others, for a drawing read as it is stored. A save in the same format
/// leaves those that are still the same as they are ([`HeldRecords`]), and
/// prepares the others.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DwgStoredForm {
    /// The exact format of the file.
    version: DxfVersion,
    /// Visual styles, table styles, the multileader styles that do not name
    /// the version of their record, a plain dictionary of plot style names,
    /// and the suns of a format that has none.
    records: HashMap<Handle, Vec<StoredRecord>>,
    /// The block records of the paper spaces that have viewports of their author
    /// and no overall one.
    without_overall: HashSet<Handle>,
    /// Entries of dictionaries under the name that the reader and the writer
    /// use between them for the dictionary of a later line of an attribute.
    lines: HashMap<LineEntry, Vec<StoredRecord>>,
    /// The lofted surfaces that the file held with their curves in their own
    /// record alone, filled by the reader. A surface stays here when it is
    /// changed.
    pub lofts: HashSet<Handle>,
}

/// An entry of a dictionary: the dictionary, the key and the record.
type LineEntry = (Handle, String, Handle);

/// A record with what a file holds of it beside its own fields.
#[derive(Debug, Clone, PartialEq)]
struct StoredRecord {
    handle: Handle,
    /// `None` for a handle that names no object.
    object: Option<ObjectType>,
    xdata: Option<crate::xdata::ExtendedData>,
    eed: Option<Vec<(u64, Vec<u8>)>>,
    dictionary: Option<Handle>,
    reactors: Option<Vec<Handle>>,
}

impl StoredRecord {
    /// `root` and the records under it: its extension dictionary, the starting
    /// table of a table style, the entries of each dictionary there, and what
    /// is under those that it owns.
    fn tree(document: &CadDocument, root: Handle, owned: &HashMap<Handle, Handle>) -> Vec<Self> {
        let mut tree = Vec::new();
        let mut seen = HashSet::from([root]);
        // Each with whether what is under it belongs to `root`.
        let mut open = vec![(root, true)];
        while let Some((handle, belongs)) = open.pop() {
            let dictionary = document.extension_dictionary_handle_in(handle, owned);
            let object = document.objects.get(&handle).cloned();
            if belongs {
                let entries = match &object {
                    Some(ObjectType::Dictionary(entries)) => &entries.entries[..],
                    _ => &[],
                };
                let template = match &object {
                    Some(ObjectType::TableStyle(style)) => style.template(),
                    _ => None,
                };
                let children = entries
                    .iter()
                    .map(|(_, child)| (*child, document.object_owner(*child) == Some(handle)));
                let own = dictionary.into_iter().chain(template).map(|child| (child, true));
                for (child, belongs) in children.chain(own) {
                    if seen.insert(child) {
                        open.push((child, belongs));
                    }
                }
            }
            tree.push(Self {
                handle,
                object,
                xdata: document.object_xdata.get(&handle).cloned(),
                eed: document.eed_by_handle.get(&handle).cloned(),
                dictionary,
                reactors: document.reactors_by_handle.get(&handle).cloned(),
            });
        }
        tree
    }
}

/// Whether nothing of a record changed. A number that is no number is not
/// equal to itself, and reads the same all the same.
pub(crate) fn is_unchanged<T: PartialEq + std::fmt::Debug>(stored: &T, now: &T) -> bool {
    stored == now || format!("{stored:?}") == format!("{now:?}")
}

impl DwgStoredForm {
    pub(crate) fn of(document: &CadDocument) -> Self {
        let owned = document.owned_dictionaries();
        let tree = |handle| StoredRecord::tree(document, handle, &owned);
        let mut records = HashMap::new();
        let mut lines = HashMap::new();
        #[expect(clippy::iter_over_hash_type, reason = "each record goes under its own key")]
        for (&handle, object) in &document.objects {
            match object {
                ObjectType::VisualStyle(_) | ObjectType::TableStyle(_) => {
                    records.insert(handle, tree(handle));
                }
                ObjectType::MultiLeaderStyle(_) if !document.names_mleader_version(handle) => {
                    records.insert(handle, tree(handle));
                }
                ObjectType::ClassObject(object)
                    if document.version < DxfVersion::AC1021
                        && matches!(object.data, crate::objects::ClassObjectData::Sun(_)) =>
                {
                    records.insert(handle, tree(handle));
                }
                ObjectType::Dictionary(dictionary) => {
                    for (key, line) in &dictionary.entries {
                        if key.starts_with(crate::io::dxf::multiline_attributes::LINE_DICTIONARY) {
                            lines.insert((handle, key.clone(), *line), tree(*line));
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(plot_styles) = document.plain_plot_style_dictionary() {
            records.insert(plot_styles, tree(plot_styles));
        }
        let has_no_overall = |record: &&BlockRecord| {
            let mut ids = record.entity_handles.iter().filter_map(|handle| match document.get_entity(*handle) {
                Some(EntityType::Viewport(viewport)) => Some(viewport.id),
                _ => None,
            });
            ids.next().is_some_and(|first| first > 1) && ids.all(|id| id > 1)
        };
        let papers = document.block_records.iter().filter(|record| record.is_paper_space());
        let without_overall = papers.filter(has_no_overall).map(|record| record.handle).collect();
        Self { version: document.version, records, without_overall, lines, lofts: HashSet::new() }
    }
}

/// The records of a drawing read as it is stored that are still as its file
/// held them, taken before a DWG save in the file's format prepares anything.
/// Empty for every other document and for a save in another format, and never
/// taken by a save as DXF.
#[derive(Debug, Default)]
pub(crate) struct HeldRecords {
    records: HashSet<Handle>,
    without_overall: HashSet<Handle>,
    lines: HashSet<LineEntry>,
    /// Whether there is a stored form at all.
    pub stored: bool,
}

impl HeldRecords {
    pub(crate) fn of(document: &CadDocument) -> Self {
        let read = document.dwg_read.as_ref();
        let Some(stored) =
            read.and_then(|read| read.stored.as_ref()).filter(|stored| stored.version == document.version)
        else {
            return Self::default();
        };
        let owned = document.owned_dictionaries();
        let unchanged = |handle: Handle, tree: &Vec<StoredRecord>| {
            is_unchanged(tree, &StoredRecord::tree(document, handle, &owned))
        };
        let records = stored
            .records
            .iter()
            .filter(|(handle, tree)| unchanged(**handle, tree))
            .map(|(handle, _)| *handle)
            .collect();
        let lines = stored
            .lines
            .iter()
            .filter(|((_, _, line), tree)| unchanged(*line, tree))
            .map(|(entry, _)| entry.clone())
            .collect();
        Self { records, without_overall: stored.without_overall.clone(), lines, stored: true }
    }

    /// Whether the file held this style, this dictionary of plot style names,
    /// or this sun, as it is now.
    pub(crate) fn record(&self, handle: Handle) -> bool {
        self.records.contains(&handle)
    }

    /// Whether the file held the paper space of this block record with viewports
    /// of its author alone, and no overall one.
    pub(crate) fn had_no_overall(&self, block_record: Handle) -> bool {
        self.without_overall.contains(&block_record)
    }

    /// Whether the file held this entry of a dictionary, and the record that
    /// it names as it is now.
    pub(crate) fn line(&self, dictionary: Handle, entry: &(String, Handle)) -> bool {
        !self.lines.is_empty() && self.lines.contains(&(dictionary, entry.0.clone(), entry.1))
    }
}

/// A call of [`CadDocument::set_object_xdata_record`].
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct XDataNote {
    /// The application's name in upper case, as names are compared.
    application: String,
    /// Whether the handle named an object, a table or a table's record then.
    had_owner: bool,
}

/// The records that were set through [`CadDocument::set_object_xdata_record`]
/// and not removed through its counterpart, by the handle they were set under.
/// The DWG writer refuses to save a drawing without one of them.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
pub(crate) struct XDataNotes(Arc<SeededMap<Handle, Vec<XDataNote>>>);

impl XDataNotes {
    #[cfg(feature = "serde")]
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn set(&mut self, handle: Handle, app: &str, had_owner: bool) {
        let application: String = app.chars().map(upper_case).collect();
        let notes = Arc::make_mut(&mut self.0).entry(handle).or_default();
        notes.retain(|note| note.application != application);
        notes.push(XDataNote { application, had_owner });
    }

    fn remove(&mut self, handle: Handle, app: &str) {
        if !self.0.contains_key(&handle) {
            return;
        }
        let map = Arc::make_mut(&mut self.0);
        if let Some(notes) = map.get_mut(&handle) {
            notes.retain(|note| !note.application.chars().eq(app.chars().map(upper_case)));
            if notes.is_empty() {
                map.remove(&handle);
            }
        }
    }

    fn rename(&mut self, old: Handle, new: Handle) {
        if self.0.contains_key(&old) {
            let map = Arc::make_mut(&mut self.0);
            if let Some(notes) = map.remove(&old) {
                map.insert(new, notes);
            }
        }
    }
}

/// An object's extended data, as values and as the bytes of the file.
#[derive(Debug, Clone, Default, PartialEq)]
struct ObjectXData {
    values: crate::xdata::ExtendedData,
    blocks: Vec<(u64, Vec<u8>)>,
}

/// Where the document holds an entity.
#[derive(Debug, Clone, PartialEq)]
struct EntityPlace {
    /// The block records whose lists hold it.
    blocks: Vec<Handle>,
    extension_dictionary: Option<Handle>,
}

#[derive(Debug, Clone, PartialEq)]
struct EntityAsRead {
    entity: Arc<EntityType>,
    place: EntityPlace,
    /// The layer that the entity's layer name stood for.
    layer: Option<Handle>,
}

/// What a DWG read left of the records that the DWG writer writes from their
/// stored bytes, so that it can tell whether a caller changed one since, and
/// what a record states that its public type has no field for. Written by the
/// reader alone.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct AsRead {
    /// Extended data of objects. An object that had none is not listed.
    object_xdata: SeededMap<Handle, ObjectXData>,
    /// The entities kept as stored bytes.
    entities: Vec<EntityAsRead>,
    /// What a reading's visitor changed on such an entity, by the stored
    /// bytes of the entity it gave back.
    visited: HashMap<Vec<u8>, VisitedEntity>,
    /// By the handle of an image's reactor, the image that owned it and the
    /// class version its record stated.
    image_reactors: SeededMap<Handle, (Handle, i32)>,
    /// The point that the record of a solid, a region or a body held to show
    /// its shape, where it held neither wires nor silhouettes. Of a drawing
    /// read as it is stored alone.
    pub(crate) solid_points: SeededMap<Handle, Vector3>,
    /// The same of a record that held a wire or a silhouette, and of a surface
    /// that held a point as well.
    pub(crate) solid_lists: SeededMap<Handle, Arc<SolidLists>>,
    /// The curves in a surface's record of which a save would make other bytes. A
    /// surface without one is not listed.
    pub(crate) surface_curves: SeededMap<Handle, Arc<[CurveAsRead]>>,
    /// The records before AC1027 that stated the point (0, 0, 0), or none,
    /// where the entity was given one. Of a drawing read as it is stored alone.
    pub(crate) given_points: SeededMap<Handle, GivenPoint>,
    /// The table styles before AC1024 whose record says in its flags that the
    /// title or the head is suppressed and behind the margins that it is not, or
    /// the other way: what the flags say of the title and of the head, where the
    /// two differ.
    pub(crate) table_style_rows: SeededMap<Handle, [Option<bool>; 2]>,
    /// The names of the layers by their handles.
    layer_names: SeededMap<Handle, String>,
    /// The records read whose form or extended data depends on the format: a
    /// save in the format they were read in keeps the form they had.
    formed: SeededMap<Handle, ReadForm>,
    /// The entities a reading's visitor put in the place of another.
    substituted: HashSet<Handle, SeededState>,
    /// The records that were read with a body of which a save in their format
    /// would write another, by a number that no other record has, in any
    /// drawing. The body names it.
    bodies: BodyRecords,
    /// The reactors of every object that a save can copy by its bytes.
    kept_reactors: SeededMap<Handle, Vec<Handle>>,
    /// Each of those reactors, and the kind of what it named at the end of the
    /// read, or nothing.
    reactor_standing: SeededMap<Handle, Option<NamedKind>>,
    /// The reactors that a caller asked for in a document that was read, each
    /// behind its object.
    asked_reactors: HashSet<(Handle, Handle), SeededState>,
    /// The handles that a repair gave to objects.
    given_handles: HashSet<Handle, SeededState>,
    /// The ids of the nodes of the constraint groups, in their order.
    group_nodes: SeededMap<Handle, Box<[i32]>>,
    /// The vertex ids of the polylines for which the file has a record of ids,
    /// or which the read numbered.
    vertex_ids: SeededMap<Handle, vertex_ids::ReadVertexIds>,
    /// The attributes and definitions of an AC1009 drawing whose record has a
    /// second point that their justification does not use.
    pub(crate) r12_second_points: HashSet<Handle, SeededState>,
    /// The REPEAT records of an AC1009 file that state a handle, by it.
    pub(crate) r12_stated_repeats: HashSet<Handle, SeededState>,
    records: RecordNotes,
}

/// See [`AsRead::bodies`]. Every read gives other numbers, so two of these are
/// the same where they number the same records.
#[derive(Debug, Clone, Default)]
struct BodyRecords(SeededMap<Handle, u64>);

impl PartialEq for BodyRecords {
    fn eq(&self, other: &Self) -> bool {
        self.0.len() == other.0.len() && self.0.keys().all(|record| other.0.contains_key(record))
    }
}

/// The entities as they were read, and what the stored records beside them say
/// of the drawing.
///
/// How a drawing was read is no content of it, and an edit lets go of a note:
/// this has no part in comparing two documents.
#[derive(Debug, Clone, Default)]
struct RecordNotes {
    /// Every entity that has its record ([`EntityCommon::raw_record`]) at the
    /// end of the read, by its handle in rising order, and those of
    /// `changed_in_read`. `None` until then, and in a document that was not
    /// read from a DWG.
    drawn: Option<Arc<[DrawnNote]>>,
    /// The records of the entities that a reading's visitor changed.
    changed_in_read: SeededMap<Handle, Arc<RawRecord>>,
    /// The records of the entities that the reading itself filled something in
    /// on and took their record from: the beginning of a block that it gave
    /// another name, a polyline whose vertices it numbered.
    filled_in_read: SeededMap<Handle, Arc<RawRecord>>,
    /// The last reading that built this document.
    reading: Option<NonZeroU64>,
    /// The owner of each part, at the end of its reading, of which something is
    /// kept by its handle beside its record: that it has data in the data
    /// store, a number for its line weight, an empty slot for a plot style.
    noted_parts: SeededMap<Handle, Handle>,
    /// The sheet that was shown at the end of the read. A record can say that
    /// it lies on the shown one without a name for it.
    shown_sheet: Handle,
    /// The records of the corners and end markers in those entities, by the
    /// handle of the polyline, the mesh or the block reference.
    stored_parts: SeededMap<Handle, Arc<StoredParts>>,
    /// The numbers that these records and those of their owners name.
    named: SeededMap<Handle, Named>,
    /// What each name in the tables led to, if there are such records.
    names: SeededMap<(NameTable, String), Handle>,
    /// The line types that no name led to, each with the name that it shared
    /// with another.
    hidden_line_types: SeededMap<Handle, String>,
    /// The multiline attributes in those block references, from R2018 on: what
    /// their records state of the text inside is in no field, and belongs to
    /// an attribute that nobody changed alone.
    multiline_attributes: SeededMap<Handle, stored_parts::AttributeNote>,
    /// How many records the file has of each type code that is of a class.
    /// `None` where its list of classes states no such numbers.
    classes: Option<HashMap<i16, i32>>,
    /// The classes of the file's list of which it had no record, by their two
    /// names.
    unused_classes: HashSet<(String, String)>,
    /// The drawing was read in a format before AC1021 and stores a text there
    /// with a zero behind the last letter, which the text's length counts.
    closes_texts: bool,
    /// By the block's record, whether the block was marked as unnamed at the
    /// read, and the name that a save would have given its beginning, where
    /// that is not the block's own. A block without either is not listed.
    begins: SeededMap<Handle, (bool, Option<String>)>,
    /// By the block's record, the attribute definitions that a block held at the
    /// end of the read although it is marked as one without any.
    unmarked_definitions: SeededMap<Handle, Vec<Handle>>,
    /// The hidden true name of each unnamed block to which the reading would
    /// have given it, had it not kept the name that is stored.
    hidden_block_names: SeededMap<Handle, String>,
    /// What the tables and the objects held at the end of the read, if there
    /// are stored records that can name them.
    numbers: Option<Arc<gone_names::NumbersRead>>,
    /// See [`CadDocument::gone_names`].
    gone: Arc<HashSet<Handle>>,
    /// See [`CadDocument::keep_body_data`]. By the handle in rising order.
    body_data: Vec<BodyData>,
}

/// The own data that the file has for a record that can hold a body.
#[derive(Debug, Clone)]
pub(crate) struct BodyData {
    pub(crate) handle: Handle,
    pub(crate) is_entity: bool,
    /// `None` where they cannot be read.
    pub(crate) data: Option<OwnData>,
}

impl PartialEq for RecordNotes {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// What a record of [`AsRead::formed`] was read as.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ReadForm {
    /// Of a surface.
    kind: Option<crate::entities::SurfaceKind>,
    /// The number of its version mark ([`crate::xdata::version_mark`]).
    mark: Option<i16>,
}

/// What is kept of an entity that was read.
#[derive(Debug, Clone)]
enum DrawnRecord {
    /// The entity as it was at the end of the read. The document shares it, so
    /// as long as it is held here nothing changes it in place.
    Entity(Arc<EntityType>),
    /// The same of an entity that has its record no more, since the reading
    /// filled in what the record does not say, with that record. It is always
    /// made anew, so this does not hold it: whoever takes it out has it alone.
    Filled(Box<(Weak<EntityType>, Arc<RawRecord>)>),
    /// Its record alone, once the entity was handed out to be changed or is
    /// gone. It never counts as unchanged then.
    Bytes(Arc<RawRecord>),
}

type DrawnNote = (Handle, DrawnRecord);

/// The notes under one handle.
fn drawn_range(drawn: &[DrawnNote], handle: Handle) -> std::ops::Range<usize> {
    let start = drawn.partition_point(|(noted, _)| *noted < handle);
    let count = drawn[start..].iter().take_while(|(noted, _)| *noted == handle).count();
    start..start + count
}

impl AsRead {
    /// The entity as it was read, where `entity` has the record of one that was
    /// read and is still equal to it.
    fn unchanged(&self, entity: &EntityType) -> Option<&Arc<EntityType>> {
        let record = entity.common().raw_record.as_ref()?;
        let drawn = self.records.drawn.as_deref()?;
        drawn[drawn_range(drawn, entity.common().handle)].iter().find_map(|(_, note)| {
            let DrawnRecord::Entity(read) = note else {
                return None;
            };
            let is_same = std::ptr::eq(Arc::as_ptr(read), entity)
                || read.common().raw_record.as_ref().is_some_and(|read| Arc::ptr_eq(read, record))
                    && **read == *entity;
            is_same.then_some(read)
        })
    }

    /// The one note under this handle.
    fn drawn_record(&self, handle: Handle) -> Option<&DrawnRecord> {
        let drawn = self.records.drawn.as_deref()?;
        match &drawn[drawn_range(drawn, handle)] {
            [(_, record)] => Some(record),
            _ => None,
        }
    }

    /// Let go of an entity that is about to be changed or is gone, so that it
    /// is not copied for the note alone, and keep its record: the numbers that
    /// stand beside its values are in no field. Where something else shares it,
    /// an image for an undo for one, it is copied in any case and the note
    /// stays: the image may be put back.
    fn release_drawn(this: &mut Arc<Self>, entity: &Arc<EntityType>) {
        let Some(record) = entity.common().raw_record.as_ref() else {
            return;
        };
        if Arc::strong_count(entity) != 2 {
            return;
        }
        let drawn = Arc::get_mut(this).and_then(|read| read.records.drawn.as_mut()).and_then(Arc::get_mut);
        let Some(drawn) = drawn else {
            return;
        };
        let range = drawn_range(drawn, entity.common().handle);
        for (_, note) in &mut drawn[range] {
            if matches!(note, DrawnRecord::Entity(read) if Arc::ptr_eq(read, entity)) {
                *note = DrawnRecord::Bytes(Arc::clone(record));
            }
        }
    }
}

/// The point, the wires and the silhouettes beside the shape of a solid.
#[derive(Debug, PartialEq)]
pub(crate) struct SolidLists {
    /// The DXF name of the entity that the record held.
    pub(crate) kind: &'static str,
    /// Their bits as stored, from the point's mark on, and the count of them.
    pub(crate) bits: (Vec<u8>, usize),
    /// The count of isolines and the mark of the wires' list in these bits.
    pub(crate) isolines: (i32, bool),
    pub(crate) second_body: Option<(bool, (u64, usize, u64))>,
}

/// What an entity was read with whose record stated the point (0, 0, 0) or
/// none. While the entity still has all of it, a save states what the record did.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct GivenPoint {
    /// The DXF name of the entity that the record held.
    kind: &'static str,
    /// The point that the entity was given: the centre of its shape.
    given: Vector3,
    /// Whether the record had the mark of a point.
    is_marked: bool,
    body: (bool, (u64, usize, u64)),
    second_body: Option<(bool, (u64, usize, u64))>,
}

impl GivenPoint {
    pub(crate) fn of(kind: &'static str, given: Vector3, acis: &AcisData) -> Self {
        let second_body = acis.extra_acis_data.as_deref().map(second_body_sum);
        let is_marked = acis.wireframe_point_present;
        Self { kind, given, is_marked, body: second_body_sum(acis), second_body }
    }
}

fn has_bodies(entity: &EntityType) -> bool {
    matches!(
        entity,
        EntityType::Solid3D(_) | EntityType::Region(_) | EntityType::Body(_) | EntityType::Surface(_)
    )
}

/// A number for a record with bodies that no other has, in any drawing. The one
/// behind it is the second body's.
fn next_body_record() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(2, Ordering::Relaxed) + 1
}

/// Every body in the entity with its place in the record, those of a surface's
/// profiles and the second one of a body among them.
fn for_each_body(entity: &mut EntityType, visit: &mut dyn FnMut(&mut AcisData, BodyPlace)) {
    use crate::entities::SurfaceData::{Extruded, Lofted, Revolved, Swept};
    use CurveList::{Guides, Path, Profiles};
    let main = match entity {
        EntityType::Solid3D(solid) => &mut solid.acis_data,
        EntityType::Region(region) => &mut region.acis_data,
        EntityType::Body(body) => &mut body.acis_data,
        EntityType::Surface(surface) => {
            let kind = surface.kind;
            match &mut surface.surface_data {
                Extruded { sweep_entity, .. } => for_each_curve_body(kind, Profiles, sweep_entity, visit),
                Revolved { revolve_entity, .. } => for_each_curve_body(kind, Profiles, revolve_entity, visit),
                Swept { sweep_entity, path_entity, .. } => {
                    for_each_curve_body(kind, Profiles, sweep_entity, visit);
                    for_each_curve_body(kind, Path, path_entity, visit);
                }
                Lofted { cross_section_entities, guide_entities, path_entity, .. } => {
                    for_each_curve_body(kind, Profiles, cross_section_entities, visit);
                    for_each_curve_body(kind, Guides, guide_entities, visit);
                    for_each_curve_body(kind, Path, path_entity, visit);
                }
                _ => {}
            }
            &mut surface.acis_data
        }
        _ => return,
    };
    visit(main, BodyPlace::First);
    if let Some(second) = main.extra_acis_data.as_deref_mut() {
        visit(second, BodyPlace::Second);
    }
}

/// Those in one list of the curves that a surface of this kind is made from.
fn for_each_curve_body<'a>(
    surface: crate::entities::SurfaceKind,
    list: CurveList,
    curves: impl IntoIterator<Item = &'a mut crate::entities::EmbeddedEntity>,
    visit: &mut dyn FnMut(&mut AcisData, BodyPlace),
) {
    for (index, curve) in curves.into_iter().enumerate() {
        if let crate::entities::EmbeddedEntity::Body { acis_data, .. } = curve {
            visit(acis_data, BodyPlace::Curve(CurveSlot { surface, list, index }));
        }
    }
}

/// The first body of an entity.
fn main_body(entity: &mut EntityType) -> Option<&mut AcisData> {
    match entity {
        EntityType::Solid3D(solid) => Some(&mut solid.acis_data),
        EntityType::Region(region) => Some(&mut region.acis_data),
        EntityType::Body(body) => Some(&mut body.acis_data),
        EntityType::Surface(surface) => Some(&mut surface.acis_data),
        _ => None,
    }
}

/// [`for_each_body`] for an object: a step in a solid's history, and a
/// constraint's parameter that is a body or holds one.
fn for_each_object_body(object: &mut ObjectType, visit: &mut dyn FnMut(&mut AcisData, BodyPlace)) {
    use crate::entities::SurfaceKind::{Lofted, Revolved, Swept};
    use crate::objects::SolidHistoryOperation::{Brep, Extrusion, Loft, Revolve, Sweep};
    use CurveList::{Guides, Path, Profiles};
    match object {
        ObjectType::Associative(object) => {
            match &mut object.data {
                AssociativeData::AsmBodyActionParam(value) => visit(&mut value.acis_data, BodyPlace::First),
                AssociativeData::TrimmingBodyActionParam(value) => visit(&mut value.body.acis_data, BodyPlace::First),
                _ => {}
            }
        }
        ObjectType::DynamicBlock(object) => {
            let DynamicBlockData::SolidHistoryNode(node) = &mut object.data else {
                return;
            };
            match node {
                Brep(value) => visit(&mut value.acis_data, BodyPlace::First),
                Sweep(value) | Extrusion(value) => {
                    for_each_curve_body(Swept, Profiles, &mut value.sweep_entity, visit);
                    for_each_curve_body(Swept, Path, &mut value.path_entity, visit);
                }
                Loft(value) => {
                    for_each_curve_body(Lofted, Profiles, &mut value.cross_sections, visit);
                    for_each_curve_body(Lofted, Guides, &mut value.guides, visit);
                    for_each_curve_body(Lofted, Path, &mut value.path_entity, visit);
                    // A save writes one of the two for the path.
                    let parameters = value.parameters.as_mut().and_then(|loft| loft.path_entity.as_mut());
                    for_each_curve_body(Lofted, Path, parameters, visit);
                }
                Revolve(value) => for_each_curve_body(Revolved, Profiles, &mut value.sweep_entity, visit),
                _ => {}
            }
        }
        _ => {}
    }
}

/// Whether an object is of a kind whose record can hold a body: any step of a
/// solid's history, and the two parameters of [`for_each_object_body`]. What
/// this one holds is not asked: a profile can be kept as bytes, and a reading
/// can put another one in its place.
fn can_hold_body(object: &ObjectType) -> bool {
    match object {
        ObjectType::DynamicBlock(object) => matches!(object.data, DynamicBlockData::SolidHistoryNode(_)),
        ObjectType::Associative(object) => matches!(
            object.data,
            AssociativeData::AsmBodyActionParam(_) | AssociativeData::TrimmingBodyActionParam(_)
        ),
        _ => false,
    }
}

/// Whether the writer writes a second body as binary, and the sum of what it writes.
pub(crate) fn second_body_sum(body: &AcisData) -> (bool, (u64, usize, u64)) {
    let sum = |contents: &[u8]| crate::io::dwg::sab_fingerprint([(Handle::NULL, contents)])[0];
    if body.is_binary && !body.sab_data.is_empty() {
        return (true, sum(&body.sab_data));
    }
    (false, sum(AcisData::strip_sat_terminator(&body.sat_data).as_bytes()))
}

#[derive(Debug, Clone, PartialEq)]
struct VisitedEntity {
    changes: String,
    /// The format of the stored bytes, as the visitor was handed them.
    version: Option<DxfVersion>,
}

fn same_xdata(a: &crate::xdata::ExtendedData, b: &crate::xdata::ExtendedData) -> bool {
    a.raw_dwg_eed == b.raw_dwg_eed
        && a.len() == b.len()
        && a.records().iter().zip(b.records()).all(|(a, b)| {
            a.application_name == b.application_name && are_same_items(&a.values, &b.values)
        })
}

/// What of an entity kept as stored bytes differs, bit for bit, from what was
/// read. `same_layer` says whether the layer's name does, for which the names
/// alone are not enough. The cache of an ordinary entity's record is no part
/// of it.
fn stored_entity_changes(
    read: &EntityType,
    now: &EntityType,
    same_layer: bool,
) -> Vec<&'static str> {
    let EntityCommon {
        handle,
        layer: _,
        layer_handle,
        color,
        line_weight,
        linetype,
        linetype_handle,
        linetype_scale,
        transparency,
        invisible,
        extended_data,
        owner_handle,
        material_flags,
        shadow_flags,
        plotstyle_flags,
        entity_mode,
        has_ds_data,
        raw_record: _,
        read_as: _,
        extras: _,
    } = read.common();
    let EntityExtras {
        color_name,
        graphic_data,
        reactors,
        xdictionary_handle,
        color_book_handle,
        full_visual_style_handle,
        face_visual_style_handle,
        edge_visual_style_handle,
        material_handle,
        plotstyle_handle,
        r12_metadata,
    } = &**read.common();
    let common = now.common();
    let mut changes = Vec::new();
    let mut hold = |same: bool, what: &'static str| {
        if !same {
            changes.push(what);
        }
    };
    hold(*handle == common.handle, "handle");
    hold(same_layer && *layer_handle == common.layer_handle, "layer");
    hold(*color == common.color && *color_name == common.color_name, "color");
    hold(*color_book_handle == common.color_book_handle, "color book handle");
    hold(*linetype == common.linetype && *linetype_handle == common.linetype_handle, "linetype");
    hold(linetype_scale.to_bits() == common.linetype_scale.to_bits(), "linetype scale");
    hold(*line_weight == common.line_weight, "lineweight");
    hold(*transparency == common.transparency, "transparency");
    hold(*invisible == common.invisible, "visibility");
    hold(same_xdata(extended_data, &common.extended_data), "extended data");
    hold(*graphic_data == common.graphic_data, "stored graphics");
    hold(*reactors == common.reactors, "list of reactors");
    hold(*xdictionary_handle == common.xdictionary_handle, "extension dictionary");
    hold(*owner_handle == common.owner_handle, "owner");
    hold(*entity_mode == common.entity_mode, "entity mode");
    hold(
        *full_visual_style_handle == common.full_visual_style_handle
            && *face_visual_style_handle == common.face_visual_style_handle
            && *edge_visual_style_handle == common.edge_visual_style_handle,
        "visual style",
    );
    hold(
        *material_flags == common.material_flags && *material_handle == common.material_handle,
        "material",
    );
    hold(*shadow_flags == common.shadow_flags, "shadow setting");
    hold(
        *plotstyle_flags == common.plotstyle_flags && *plotstyle_handle == common.plotstyle_handle,
        "plot style",
    );
    hold(*r12_metadata == common.r12_metadata, "R12 data");
    hold(*has_ds_data == common.has_ds_data, "data store mark");

    use crate::entities::ExtendedEntityData as Data;
    match (read, now) {
        (EntityType::Unknown(read), EntityType::Unknown(now)) => {
            let crate::entities::UnknownEntity {
                common: _,
                dxf_name,
                dwg_type_code,
                raw_dwg_data,
                dwg_handle_bits,
                raw_dxf_codes,
                dwg_source_version,
            } = read.as_ref();
            hold(
                *dxf_name == now.dxf_name
                    && *dwg_type_code == now.dwg_type_code
                    && *raw_dxf_codes == now.raw_dxf_codes,
                "kind",
            );
            hold(
                *raw_dwg_data == now.raw_dwg_data
                    && *dwg_handle_bits == now.dwg_handle_bits
                    && *dwg_source_version == now.dwg_source_version,
                "stored record",
            );
        }
        (EntityType::Extended(read), EntityType::Extended(now)) => match (&read.data, &now.data) {
            (Data::Format(read), Data::Format(now)) => hold(read == now, "stored record"),
            (Data::LayoutPrintConfig(read), Data::LayoutPrintConfig(now)) => {
                let crate::entities::LayoutPrintConfigData {
                    class_version,
                    flag,
                    raw_dwg_data,
                    raw_dwg_handle_bits,
                    raw_dwg_version,
                } = read;
                hold(*class_version == now.class_version, "class version");
                hold(*flag == now.flag, "flag");
                hold(
                    *raw_dwg_data == now.raw_dwg_data
                        && *raw_dwg_handle_bits == now.raw_dwg_handle_bits
                        && *raw_dwg_version == now.raw_dwg_version,
                    "stored record",
                );
            }
            _ => hold(false, "kind"),
        },
        _ => hold(false, "kind"),
    }
    changes
}

/// The changes of an entity that was read under the handle `read`, in words.
fn describe_changes(changes: &[&str], read: Handle) -> String {
    let words: Vec<String> = changes
        .iter()
        .map(|change| match *change {
            "handle" => format!("its handle was changed (the original handle is {read})"),
            what => format!("its {what} was changed"),
        })
        .collect();
    words.join(", ")
}

/// A list of a DWG record whose members can name nothing. The reactors of an
/// entity and of any other record are told apart, so that a record of the one
/// kind takes over nothing from one of the other that had its handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum DwgList {
    EntityReactors,
    ObjectReactors,
    /// The references to it that a block record lists.
    BlockReferences,
    /// The entities that a table of draw order has a key for. An entry for none
    /// at all is among the missing ones too.
    SortedEntities,
}

/// What a DWG drawing read as it is stored held that its objects do not tell,
/// so that a save in its format writes it again. Set by the reader alone.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct DwgReadNotes {
    /// The members of a record's list that the file's index does not give.
    pub missing: HashMap<(Handle, DwgList), HashSet<Handle>>,
    /// All of those members. The library gives them to no new object.
    pub held: HashSet<Handle>,
    /// The numbers without a record in the file that the stored records of a
    /// polyline, a mesh or a block reference and of its parts name, in either
    /// way of reading. The library gives them to no new object, and a save
    /// asks them for nothing else.
    pub missing_in_rows: HashSet<Handle>,
    /// The references of the drawing, each with the block it named. The list of
    /// that block says which of them it holds; a save adds none to it.
    pub references: HashMap<Handle, Handle>,
    /// The objects whose own list of reactors was not empty at the end of the
    /// read, in either way of reading.
    pub own_reactors: HashSet<Handle>,
    /// The end markers and polyline vertices that say a plot style's handle
    /// follows, which is null.
    pub empty_plot_styles: HashSet<Handle>,
    /// All entries of each table of draw order that has several for one entity,
    /// or for none.
    pub doubled_keys: HashMap<Handle, Vec<crate::objects::SortEntsEntry>>,
    /// See [`CadDocument::note_remade`]. It is noted on the copy of a save alone.
    pub remade: HashSet<Handle>,
    /// The line types by their handles.
    pub line_types: HashMap<Handle, LineTypeAsRead>,
    /// The status word of each viewport of which the fields say another, and
    /// that other one: the word with 0x8000 left clear, which the reader sets
    /// where the viewport is not off, and with bits that have no field.
    pub viewport_status: HashMap<Handle, (i32, i32)>,
    /// The layout of model space where it does not say that it is one.
    pub unmarked_models: HashSet<Handle>,
}

/// What the record of a line type stated, and the elements that were read from
/// it. They have no place for what a dash without a shape and a text stores
/// beside its length, so the record's own numbers are written for the elements
/// that are the same.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LineTypeAsRead {
    pub elements: Vec<LineTypeElement>,
    pub record: LinetypeData,
}

impl DwgReadNotes {
    pub(crate) fn note(&mut self, record: Handle, list: DwgList, missing: HashSet<Handle>) {
        if !missing.is_empty() {
            self.missing.insert((record, list), missing);
        }
    }

    /// Forget an object that goes, or that is given another handle.
    fn forget_object(&mut self, record: Handle) {
        self.missing.remove(&(record, DwgList::ObjectReactors));
        self.missing.remove(&(record, DwgList::SortedEntities));
        self.doubled_keys.remove(&record);
        self.own_reactors.remove(&record);
    }

    /// Forget what an entity had that `new`, which is to be added, takes the
    /// place of. One that is taken out keeps its notes until then, for an undo
    /// that puts it back. A copy still brings the handles of the records its
    /// original owns: those that one of the `others` has or owns stay its own.
    fn forget_before(&mut self, new: &EntityType, others: &[Arc<EntityType>]) {
        let own = new.common().handle;
        self.missing.remove(&(own, DwgList::EntityReactors));
        self.references.remove(&own);
        let mut gone = HashSet::new();
        for_each_owned_handle(new, |handle, _| {
            if self.missing.contains_key(&(handle, DwgList::EntityReactors)) {
                gone.insert(handle);
            }
        });
        for other in others {
            if gone.is_empty() {
                return;
            }
            gone.remove(&other.common().handle);
            for_each_owned_handle(other, |handle, _| {
                gone.remove(&handle);
            });
        }
        gone.iter().for_each(|record| {
            self.missing.remove(&(*record, DwgList::EntityReactors));
        });
    }

    /// `count`, or the next number that is a handle and that is not held;
    /// `None` where there is none above it.
    pub(crate) fn free_handle(&self, count: u64) -> Option<u64> {
        let mut free = usable_handle(count);
        while self.is_held(Handle::new(free)) {
            free = usable_handle(free.checked_add(1)?);
        }
        Some(free)
    }

    /// Whether the drawing names this number for something it does not have, so
    /// that a new object with it would be taken for that.
    fn is_held(&self, number: Handle) -> bool {
        self.held.contains(&number) || self.missing_in_rows.contains(&number)
    }
}

/// The reactors that an object holds in a field of its own.
fn own_reactors(object: &ObjectType) -> &[Handle] {
    macro_rules! own {
        ($($kind:ident),*) => {
            match object {
                $(ObjectType::$kind(value) => &value.reactors,)*
                ObjectType::TableContent(value) | ObjectType::TableTemplate(value) => &value.common.reactors,
                _ => object.toolset_record().map_or(&[], |(_, value)| &value.reactors),
            }
        };
    }
    own!(
        Dictionary, Layout, XRecord, ImageDefinition, UnderlayDefinition, PlotSettings, ObjectContextData,
        VisualStyle, Material, GeoData, DynamicBlock, Associative, ClassObject, DataObject, RegisteredClass,
        DgnLineStyle, ProxyObject
    )
}

/// [`own_reactors`] for a change; `None` for an object without such a field.
fn own_reactors_mut(object: &mut ObjectType) -> Option<&mut Vec<Handle>> {
    macro_rules! own {
        ($($kind:ident),*) => {
            match object {
                $(ObjectType::$kind(value) => Some(&mut value.reactors),)*
                ObjectType::TableContent(value) | ObjectType::TableTemplate(value) => Some(&mut value.common.reactors),
                _ => object.toolset_record_mut().map(|(_, value)| &mut value.reactors),
            }
        };
    }
    own!(
        Dictionary, Layout, XRecord, ImageDefinition, UnderlayDefinition, PlotSettings, ObjectContextData,
        VisualStyle, Material, GeoData, DynamicBlock, Associative, ClassObject, DataObject, RegisteredClass,
        DgnLineStyle, ProxyObject
    )
}

/// A CAD document containing all drawing data
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CadDocument {
    /// Document version
    pub version: DxfVersion,

    /// ACAD maintenance release version (from file header byte 0x0B).
    ///
    /// Used to determine encoding variations within a major DWG version.
    /// For AC1024 (R2010), maintenance > 3 triggers an extra 4-byte RL field
    /// in the Classes and Header sections.  A DWG written in the format it was
    /// read from keeps it, but for a value of 3 or less in AC1024 and AC1027.
    pub maintenance_version: u8,

    /// Header variables containing drawing settings
    pub header: HeaderVariables,

    /// Typed external file identities, independent of the drawing header GUID.
    #[cfg_attr(feature = "serde", serde(default))]
    pub file_dependencies: Vec<FileDependency>,

    /// Layer table
    pub layers: Table<Layer>,

    /// Line type table
    pub line_types: Table<LineType>,

    /// Text style table
    pub text_styles: Table<TextStyle>,

    /// Block record table
    pub block_records: Table<BlockRecord>,

    /// Dimension style table
    pub dim_styles: Table<DimStyle>,

    /// Application ID table
    pub app_ids: Table<AppId>,

    /// View table
    pub views: Table<View>,

    /// Viewport table
    pub vports: Table<VPort>,

    /// UCS table
    pub ucss: Table<Ucs>,

    /// Legacy viewport-entity table (R13-R2000)
    pub vx_table: Table<VxTableRecord>,

    /// Ordered soft-owner references stored by VX_CONTROL. This preserves
    /// dangling records and source ordering as well as the decoded records.
    pub vx_control_entries: Vec<Handle>,

    /// DXF class definitions (CLASSES section)
    pub classes: DxfClassCollection,

    /// Notifications collected during the last read/write operation
    pub notifications: crate::notification::NotificationCollection,

    /// All entities in the document (contiguous storage for cache locality).
    /// Each entity is behind an `Arc` so cloning the whole document — the undo
    /// snapshot on every edit — is O(entities) atomic bumps that structurally
    /// share the geometry, not an O(entities) deep copy. A single-entity edit
    /// (`get_entity_mut`) copies just that one entity out of the shared Arc
    /// (`Arc::make_mut`), so the snapshot and the live doc diverge only where
    /// they actually differ.
    pub(crate) entities: Vec<Arc<EntityType>>,

    /// Handle → index mapping for O(1) entity lookup by handle.
    ///
    /// The hasher must not depend on the process: plugins read a document the
    /// host built through a shared reference across a dynamic-library
    /// boundary, and foldhash's `RandomState` mixes in a per-process global
    /// seed, so every lookup from the other binary missed. [`SeededState`]
    /// keeps its seed in the map, where the other binary finds it.
    pub(crate) entity_index: SeededMap<Handle, usize>,
    #[cfg_attr(feature = "serde", serde(skip))]
    last_owner: LastOwner,

    /// All objects in the document (indexed by handle)
    pub objects: HashMap<Handle, ObjectType>,

    /// Parsed dynamic-block visibility parameters, keyed by parameter handle.
    /// A *side* view: the objects themselves are still kept verbatim in
    /// `objects` as `ObjectType::Unknown` for DWG round-trip. Lets consumers
    /// enumerate visibility states and their per-state visible-entity sets
    /// without re-decoding the raw object stream.
    pub block_visibility_params: HashMap<Handle, crate::objects::BlockVisibilityParameter>,

    /// Annotation-scale handle for each annotative object-context leaf (an
    /// `*OBJECTCONTEXTDATA` object). A *side* view: the leaves stay verbatim in
    /// `objects` as `ObjectType::Unknown` for DWG round-trip. Maps the context
    /// object handle → its `AcDbScale` handle (in `ACAD_SCALELIST`), so a
    /// consumer can resolve an annotative entity's applied annotation scale.
    pub context_scales: HashMap<Handle, Handle>,

    // Original and restored text only for MTEXTs with a matching 2008
    // round-trip record. Source provenance, not a drawing reference.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) legacy_mtext: LegacyMText,
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) recomposed_layers: RecompositionTrace,

    /// AcDbBlockRepresentationData link: representation-object handle → the
    /// dynamic block-definition handle it represents (group code 340). Lets a
    /// consumer connect an anonymous evaluated block to its dynamic definition
    /// (and thus to that definition's visibility parameter). Side view; the
    /// objects stay verbatim as `ObjectType::Unknown`.
    pub block_representations: HashMap<Handle, Handle>,

    /// AcDbField definitions, keyed by field-object handle. A *side* view: the
    /// FIELD objects stay verbatim in `objects` as `ObjectType::Unknown` for DWG
    /// round-trip, while this exposes the evaluator id and field-code string so
    /// a consumer can (re-)evaluate dynamic text fields without decoding the raw
    /// object stream. The container→child link is recovered from each field's
    /// `owner` (a child field is owned by its container field).
    pub fields: HashMap<Handle, FieldDef>,

    /// Document summary information (Author, Title, Subject, …) from the DWG
    /// SummaryInfo section. Backs the Document-category dynamic-text fields.
    pub summary_info: SummaryInfo,

    /// DWG summary editing time, creation date, and last-save date in on-disk
    /// order. These lossless bytes are independent of the header's times.
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) dwg_summary_times: [u8; 24],

    /// Filesystem path the document was read from, when known (set by the DWG /
    /// DXF file readers). Backs the `Filename` / `FilePath` dynamic-text fields.
    /// `None` for documents built in memory or read from a bare stream.
    pub source_path: Option<String>,

    /// DGN line-style definitions (`AcDbLSDefinition`), keyed by handle. Present
    /// for drawings converted from MicroStation DGN, whose custom linetypes are
    /// empty in the standard `LTYPE` table and defined here instead. Read-side
    /// view; the objects stay verbatim as `ObjectType::Unknown` for round-trip.
    /// See [`crate::objects::DgnLsDefinition`].
    pub dgn_ls_definitions: HashMap<Handle, crate::objects::DgnLsDefinition>,

    /// DGN line-style components (`AcDbLS{Compound,StrokePattern,Point,Symbol}
    /// Component`), keyed by handle — the nodes of a [`crate::objects::DgnLsDefinition`]'s
    /// component tree. Read-side view; objects stay verbatim as `Unknown`.
    pub dgn_ls_components: HashMap<Handle, crate::objects::DgnLsComponent>,

    /// Raw EED blobs per object or table-entry handle, read from DWG or
    /// supplied when constructing an object.
    pub(crate) eed_by_handle: SeededMap<Handle, Vec<(u64, Vec<u8>)>>,

    /// Handles whose current raw EED entry came from a DWG read. In-memory
    /// provenance only: deserialization does not establish source order.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) read_dwg_eed: HashSet<Handle, SeededState>,

    /// Structured XDATA for objects and symbol-table records, keyed by handle.
    /// Entity XDATA lives in `EntityCommon::extended_data`.
    ///
    /// A DWG save holds the records of an application against the blocks that
    /// were read for it, in their order. A collection knows which of its records
    /// were taken out, and a new one put in its place does not, nor does one
    /// that went through `serde`: where an application had several blocks,
    /// change the collection that is here. An entry that is taken out of this
    /// map leaves the blocks as they were read.
    pub object_xdata: HashMap<Handle, crate::xdata::ExtendedData>,

    /// The records of `object_xdata` that were set through
    /// [`set_object_xdata_record`](Self::set_object_xdata_record). A document
    /// without one is serialized as if there were no such field.
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "XDataNotes::is_empty"))]
    pub(crate) xdata_notes: XDataNotes,

    /// What the DWG writer holds a caller's changes against. It is not
    /// serialized, as most stored records are not.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) as_read: Arc<AsRead>,

    /// Non-entity object xdictionary handles — populated during DWG read, consumed during DWG write.
    pub(crate) xdic_by_handle: SeededMap<Handle, Handle>,

    /// Non-entity object reactors — populated during DWG read, consumed during DWG write.
    pub(crate) reactors_by_handle: SeededMap<Handle, Vec<Handle>>,

    /// The DWG file's entity list or chain for each block, kept in the order it was read.
    /// The reader uses it to order the block's members.
    /// The writer uses its presence to decide which unlisted entities to save.
    pub(crate) block_entity_handles: SeededMap<Handle, Vec<Handle>>,

    /// DWG version this document was read from (set by the DWG reader).
    /// Verbatim raw blobs (Unknown objects, EED) are encoded for this version
    /// and cannot be re-emitted to a different encoding family without
    /// corruption; the writer drops them on an incompatible cross-version save.
    /// `None` when not loaded from DWG (new/DXF).
    pub dwg_source_version: Option<DxfVersion>,

    /// The long word at 0x3C of the head of the DWG file read, from AC1018 on:
    /// the file's maintenance version once more, as a value of its own. A zero
    /// that was read is `Some(0)`. A drawing written in the format it was read
    /// from keeps it.
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) dwg_source_maintenance_word: Option<u32>,

    /// DWG save counts and educational mark, retained across DWG versions.
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) dwg_aux_header: DwgAuxHeaderValues,

    /// The AuxHeader section as read, set by the DWG reader alone. A drawing
    /// written in the format it was read in keeps it, with the dates and the
    /// next free handle that have changed since, and in AC1015 with the place
    /// that the record of the drawing's properties has in the written file. It
    /// is not serialized: a deserialized document, like a new one and one
    /// written in another format, gets the writer's own section with the
    /// values of `dwg_aux_header`.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) dwg_source_aux_header: Option<Arc<DwgSourceAuxHeader>>,

    /// The values of the DWG header that `header` has no place for, with the
    /// format they were read in, set by the DWG reader alone and only from a
    /// header that the file supplied whole. A drawing written in that format
    /// keeps them. Not serialized.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) dwg_header_unnamed: Option<Arc<(DxfVersion, DwgHeaderUnnamed)>>,

    /// The Template, FileDepList, SummaryInfo and ObjFreeSpace sections as
    /// read, or that the file had none, set by the DWG reader alone. A drawing
    /// written in the format it was read in keeps each while the document
    /// says of it what it said then. Not serialized.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) dwg_source_parts: Option<Arc<DwgSourceParts>>,

    /// How the DWG reader read the drawing, set by that reader alone. Not
    /// serialized: a deserialized document says nothing of its reading.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) dwg_read: Option<Arc<DwgReadRecord>>,

    /// Set by a DWG read as stored alone, and not serialized.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) dwg_stated_forms: DwgStatedForms,
    /// Empty but in a drawing read as it is stored. Not serialized.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) dwg_read_notes: DwgReadNotes,

    /// Source associations with an empty source list or missing reverse links.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) source_hatch_links: SeededMap<Handle, SourceHatchLinks>,

    /// Only non-null dictionary slots whose target had no source record.
    /// The ordinal disambiguates repeated names and repeated handles.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) unresolved_dictionary_slots: SeededMap<(Handle, usize), (String, Handle)>,

    /// Imported `XRecord` objects whose owner record was already absent from
    /// the source DWG handle map, kept so an unchanged orphan preserves its
    /// original owner reactor on same-version saves.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) source_orphan_xrecords: SeededMap<Handle, crate::objects::XRecord>,

    /// Independent DWG display and stroke overrides of folded child records,
    /// keyed by the original child handle.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) folded_records: SeededMap<Handle, FoldedRecord>,

    /// The first picture in the DWG preview. On rewrite the source entries
    /// are preserved while this value is unchanged. Setting a different
    /// picture replaces the source entries; clearing a picture removes them.
    /// Not part of DXF.
    pub preview: Option<Preview>,
    /// The program that a DWG from AC1018 on names as the one that wrote it. The
    /// file names this library where it is `None`, which it is after every read.
    /// The first 32 characters of the name and of the version are written, and
    /// control characters are left out.
    pub written_by: Option<WritingProgram>,
    /// Original DWG preview list, shared across document snapshots.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) source_preview: Option<Arc<crate::io::dwg::preview::SourcePreview>>,

    /// Original decompressed `AcDb:AcDsPrototype_1b` section. Same-version
    /// saves can reuse it when every attached SAB body is still unchanged.
    /// Shared so document snapshots do not duplicate large modeler data.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) raw_acds_data: Option<Arc<Vec<u8>>>,

    /// Original DWG file references. The library does not check their handles
    /// or names against the document's objects.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) dwg_xref_manifest: Option<Arc<DwgXrefManifest>>,
    /// Original AC1009 fixed-layout header, retaining legacy fields without
    /// counterparts in `HeaderVariables` for native R12 saves.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) r12_header_raw: Option<Vec<u8>>,
    /// Native AC1009 symbol-table usage words keyed by the synthetic handle
    /// assigned to each imported row.  These words are not represented in
    /// DXF, but preserving them keeps an R11/R12 read/write cycle lossless.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) r12_table_usage: HashMap<Handle, i16>,
    /// Native high-byte tags from AC1009 BLOCK table locators, keyed by the
    /// synthetic handle assigned to each imported row.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) r12_block_tags: HashMap<Handle, u32>,
    /// Original paper-space marker and table names keyed by the imported definition.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) r12_paper_markers: HashMap<Handle, (String, String)>,
    /// Debug aid: every record of the source DWG, verbatim, keyed by handle
    /// (type code, bytes). Only filled when `ACADRUST_RAW_ALL` is set in the
    /// environment; the writer then re-emits these instead of re-serialising
    /// so that a writer defect can be bisected by object type
    /// (`ACADRUST_RAW_EXCLUDE`).
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) raw_records: SeededMap<u64, (i16, Arc<RawRecord>)>,
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) original_objects: SeededMap<Handle, ObjectType>,
    /// Child record -> compound entity handle, captured with `raw_records`.
    /// Exclusions must serialize each compound entity and its children together.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) raw_record_owners: SeededMap<u64, u64>,

    /// `(handle, byte length, hash)` of SAB bodies when `raw_acds_data` was
    /// captured. Used to reject stale section passthrough after geometry edits.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) raw_acds_fingerprint: Vec<(u64, usize, u64)>,

    /// Non-entity objects whose source record points into the AcDs data store.
    /// Retained for same-version saves together with the original section.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) dwg_data_store_handles: HashSet<Handle>,

    /// The site container edges (container handle, edge id) the civil
    /// writers added in this session: the others came with the file,
    /// which the application marks once another member joins.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) civil_session_edges: HashSet<(u64, i32)>,

    /// The site container edges (container handle, edge id) the grading
    /// writer added in this session: a later grading in the same session
    /// marks them as the application does within one, not as edges read
    /// with the file.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) civil_session_graded: HashSet<(u64, i32)>,

    /// The site container edges the file came with that a change in this
    /// session split (0x80): they keep the mark through later changes,
    /// while one read with it loses it at the first change not splitting
    /// it again.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) civil_session_crossed: HashSet<(u64, i32)>,

    /// The site containers a grading was taken back from in this session:
    /// the application holds their faces in the order they are listed
    /// (as it held them before the grading went), not as opening the
    /// drawing rebuilds them from the edges.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) civil_session_faces: HashSet<u64>,

    /// The grading records taken back in this session, as they were: one
    /// written again from the same record is put back so.
    #[cfg(feature = "civil")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) civil_kept_records: Vec<crate::classes::aec::civil::create::KeptRecord>,

    /// Section-view style (`AcDbSectionViewStyle`) display fields, decoded from
    /// the DWG for rendering section marks (arrow size, label height, …). A file
    /// normally has one; the first decoded is kept. `None` for new/DXF documents
    /// or files without section views.
    pub section_view_style: Option<crate::entities::SectionViewStyle>,

    /// Model-documentation drawing-view graph, decoded from the DWG so section
    /// marks can derive their true viewing direction. Empty for new/DXF files.
    ///
    /// `AcDbViewRep` handle → its object-specific handle references (they
    /// include the view's `AcDbViewBorder` entity, its template viewport, its
    /// block reference, and — for the parent of a section — the section
    /// symbol).
    pub view_rep_refs: HashMap<Handle, Vec<Handle>>,

    /// `AcDbViewRep` handles that own an `AcDbViewRepSectionDefinition` —
    /// i.e. the section (result) views.
    pub section_view_reps: Vec<Handle>,

    /// Next handle to assign
    next_handle: u64,
}

impl CadDocument {
    /// Whether this drawing carries an XrefManifest read from DWG.
    pub fn has_dwg_xref_manifest(&self) -> bool {
        self.dwg_xref_manifest.is_some()
    }

    /// Discard the read XrefManifest so it is not written on a same-format save.
    pub fn drop_dwg_xref_manifest(&mut self) {
        self.dwg_xref_manifest = None;
    }

    /// The unnamed values of the header for a save as `version`, if they were
    /// read in that format. What their pointer leads to has to be there still.
    pub(crate) fn dwg_header_unnamed_for(
        &self,
        version: DxfVersion,
    ) -> Option<std::borrow::Cow<'_, DwgHeaderUnnamed>> {
        use std::borrow::Cow;
        let (source_version, unnamed) = self.dwg_header_unnamed.as_deref()?;
        if *source_version != version {
            return None;
        }
        let pointer = unnamed.behind_visual_styles;
        if pointer.is_null() || self.objects.contains_key(&pointer) {
            return Some(Cow::Borrowed(unnamed));
        }
        Some(Cow::Owned(DwgHeaderUnnamed { behind_visual_styles: Handle::NULL, ..unnamed.clone() }))
    }

    /// The bit before the first class for a save as `version`.
    pub(crate) fn mark_before_classes(&self, version: DxfVersion) -> bool {
        self.dwg_header_unnamed_for(version).is_none_or(|unnamed| unnamed.before_classes)
    }

    pub(crate) fn dwg_xref_manifest_for(&self, version: DxfVersion) -> Option<&[u8]> {
        let manifest = self.dwg_xref_manifest.as_deref()?;
        (manifest.source_version == version).then_some(manifest.bytes.as_slice())
    }

    /// Whether this is a whole DWG drawing read as it is stored, with
    /// [`DwgReader::with_stored_form`](crate::DwgReader::with_stored_form): the
    /// reader added no object, took none out and gave none another handle or
    /// kind. A shard, and a drawing whose entities were handed to a visitor,
    /// does not say so. A clone says what the document says; a document made
    /// from nothing, read from DXF or taken through `serde` does not say so.
    pub fn is_read_as_stored(&self) -> bool {
        self.dwg_read.as_ref().is_some_and(|read| read.stored.is_some())
    }

    /// Whether a DWG save as `version` writes the format this document was
    /// read in.
    pub(crate) fn is_format_read(&self, version: DxfVersion) -> bool {
        self.dwg_source_version == Some(version)
    }

    /// How the file of a save as `version` held this underlay, where that was
    /// under the class of a reference and it still shows the same definition:
    /// it goes back under that class.
    pub(crate) fn read_reference_underlay(
        &self,
        underlay: &crate::entities::Underlay,
        version: DxfVersion,
    ) -> Option<&ReadUnderlay> {
        let read = self.dwg_stated_forms.underlays.get(&underlay.common.handle)?;
        (self.is_format_read(version)
            && read.underlay_type == underlay.underlay_type
            && read.definition == underlay.definition_handle
            && self.classes.get_by_name(read.underlay_type.reference_name()).is_some())
        .then_some(read)
    }

    /// The bits without a name that this underlay was read with, for a save in
    /// the format of the file. They are its own, whatever it shows.
    pub(crate) fn read_underlay_flags(&self, underlay: &crate::entities::Underlay, version: DxfVersion) -> u8 {
        let read = self.dwg_stated_forms.underlays.get(&underlay.common.handle);
        read.filter(|_| self.is_format_read(version)).map_or(0, |read| read.unknown_flags)
    }

    /// Whether this record was read, and is of a kind whose form depends on
    /// the format. One that a caller added is not, nor a copy of one. An object
    /// that a caller put at the key of one that was read counts as read: the
    /// document cannot see it.
    pub(crate) fn has_read_form(&self, record: Handle) -> bool {
        self.as_read.formed.contains_key(&record)
    }

    /// The kind a DWG of `version` states a surface as. A NURBS surface is a
    /// plain one before R2013, but not one that such a file held as one.
    pub(crate) fn written_surface_kind(
        &self,
        surface: &crate::entities::Surface,
        version: DxfVersion,
    ) -> crate::entities::SurfaceKind {
        let kind = surface.kind.for_version(version);
        if kind != surface.kind && self.is_format_read(version)
            && self.as_read.formed.get(&surface.common.handle)
                .is_some_and(|form| form.kind == Some(surface.kind))
        {
            surface.kind
        } else {
            kind
        }
    }

    /// Whether a save as `version` leaves the pair of
    /// [`crate::xdata::mark_object_version`] in the ACAD data of a record as it
    /// is: the record was read in that format, and the pair it was read with is
    /// still there, or it had none and has none, in a drawing read as it is
    /// stored or where a block cannot hold the pair with the data. The last goes
    /// for every save into a format before R2007 of a record read from one: the
    /// block is then copied.
    pub(crate) fn keeps_version_mark(
        &self,
        version: DxfVersion,
        record: Handle,
        data: Option<&crate::xdata::ExtendedData>,
    ) -> bool {
        let Some(form) = self.as_read.formed.get(&record) else {
            return false;
        };
        let mark = data.and_then(crate::xdata::version_mark).map(|(_, number)| number);
        if !self.is_format_read(version) {
            let are_bytes_alike = version < DxfVersion::AC1021
                && self.dwg_source_version.is_some_and(|source| source < DxfVersion::AC1021);
            return are_bytes_alike && mark.is_none() && form.mark.is_none() && !self.has_room_for_mark(version, data);
        }
        mark == form.mark
            && (mark.is_some() || self.is_read_as_stored() || !self.has_room_for_mark(version, data))
    }

    /// Whether the first of the ACAD records can take up the pair of
    /// [`crate::xdata::mark_object_version`] in a DWG of `version`. It is then
    /// written anew, in the code page of the drawing, and a text that had room
    /// in another one can have none there.
    fn has_room_for_mark(&self, version: DxfVersion, data: Option<&crate::xdata::ExtendedData>) -> bool {
        use crate::io::dxf::code_page::{dwg_code_page_index, encoding_from_dwg_code_page};
        let Some(record) = data.and_then(|data| data.get_record("ACAD")) else {
            return true;
        };
        let mut values = record.values.clone();
        crate::xdata::mark_object_version(&mut values, true);
        let code_page = dwg_code_page_index(&self.header.code_page);
        let encoding = encoding_from_dwg_code_page(code_page);
        let wide = version >= DxfVersion::AC1021;
        // Before R2007 one byte holds a text's length.
        let has_room = |text: &str| {
            wide || crate::io::dxf::code_page::encode_legacy_string(text, encoding).len() <= usize::from(u8::MAX)
        };
        let bytes = crate::io::dwg::eed_codec::encode_values_with_encoding(wide, &values, encoding, code_page, |_| 0);
        crate::io::dwg::library_eed::texts(&values).all(has_room) && bytes.len() <= i16::MAX as usize
    }

    /// The lofted surfaces whose curves a DWG save leaves to their own record:
    /// those of [`DwgStoredForm::lofts`], for a save in the format of the file.
    pub(crate) fn stored_lofts(&self) -> Option<&HashSet<Handle>> {
        let stored = self.dwg_read.as_ref()?.stored.as_ref()?;
        (stored.version == self.version).then_some(&stored.lofts)
    }

    /// Take the entity with this handle, which is removed or new, off
    /// [`DwgStoredForm::lofts`].
    fn forget_stored_loft(&mut self, handle: Handle) {
        let stored = self.dwg_read.as_ref().and_then(|read| read.stored.as_ref());
        if !stored.is_some_and(|stored| stored.lofts.contains(&handle)) {
            return;
        }
        if let Some(stored) = self.dwg_read.as_mut().and_then(|read| Arc::make_mut(read).stored.as_mut()) {
            stored.lofts.remove(&handle);
        }
    }

    /// The rebuildings that found something in the DWG file this document was
    /// read from and changed it, each named once. Empty for a drawing read as
    /// it is stored, and for a document that was not read from DWG or was
    /// taken through `serde`: [`Self::is_read_as_stored`] tells these apart.
    pub fn dwg_rebuildings(&self) -> &[DwgRebuilding] {
        self.dwg_read.as_ref().map_or(&[], |read| &read.rebuildings)
    }

    /// The parts that the DWG file this document was read from lists and that
    /// a file written from the document does not hold, in the order of the
    /// file's list. `AcDb:AuxHeader` is among them where a new one is written
    /// in its place or, before AC1015, none is, and `AcDb:VBAProject` where its
    /// project is written with other bytes than the file's. The list is whole
    /// however many there are, unlike the read's diagnostics. Empty for a
    /// document that was not read from DWG or was taken through `serde`.
    pub fn dwg_unwritten_parts(&self) -> &[DwgUnwrittenPart] {
        self.dwg_read.as_ref().map_or(&[], |read| &read.unwritten_parts)
    }

    /// Keep `notes`, and beside them what the document tells once it is read
    /// whole. `is_in_file` says whether the file's index gives a handle.
    pub(crate) fn keep_read_notes(&mut self, mut notes: DwgReadNotes, is_in_file: impl Fn(Handle) -> bool) {
        let missing = |list: &[Handle]| {
            list.iter().copied().filter(|h| !h.is_null() && !is_in_file(*h)).collect()
        };
        self.reactors_by_handle.iter().for_each(|(record, list)| {
            notes.note(*record, DwgList::ObjectReactors, missing(list));
        });
        // An image definition's list is no longer beside it.
        let owns = self.objects.iter().map(|(record, object)| (*record, own_reactors(object)));
        owns.filter(|(_, list)| !list.is_empty()).for_each(|(record, list)| {
            notes.note(record, DwgList::ObjectReactors, missing(list));
        });
        for record in self.block_records.iter() {
            notes.note(record.handle, DwgList::BlockReferences, missing(&record.insert_handles));
        }
        self.objects.iter().for_each(|(record, object)| {
            if matches!(object, ObjectType::Layout(layout) if layout.name == "Model" && !layout.plot_flags.model_type) {
                notes.unmarked_models.insert(*record);
            }
            if let ObjectType::SortEntitiesTable(table) = object {
                let sorted = table.entries().map(|entry| entry.entity_handle);
                notes.note(*record, DwgList::SortedEntities, sorted.filter(|entity| !is_in_file(*entity)).collect());
            }
        });
        let users = DwgObjectWriter::build_block_users(self).into_iter();
        notes.references = users.flat_map(|(block, list)| list.into_iter().map(move |h| (h, block))).collect();
        notes.held = notes.missing.values().flatten().copied().filter(|handle| !handle.is_null()).collect();
        self.dwg_read_notes = notes;
    }

    /// Whether a multileader style names the version of its record in XDATA.
    pub(crate) fn names_mleader_version(&self, style: Handle) -> bool {
        self.object_xdata
            .get(&style)
            .is_some_and(|data| data.get_record(crate::io::dwg::dwg_writer::MLEADER_VERSION_APP).is_some())
    }

    /// The dictionary of plot style names, where it is a plain dictionary.
    pub(crate) fn plain_plot_style_dictionary(&self) -> Option<Handle> {
        let handle = self.named_objects_dictionary()?.get("ACAD_PLOTSTYLENAME")?;
        matches!(self.objects.get(&handle), Some(ObjectType::Dictionary(_))).then_some(handle)
    }

    /// Source layer handles removed while rebuilding annotation copies, in
    /// layer table order. These are historical IDs, not live references.
    /// Empty for new documents. Not serialized or written to the drawing.
    pub fn recomposed_layer_handles(&self) -> &[Handle] {
        &self.recomposed_layers.0
    }

    fn active_entity_change_recorder(&self) -> Option<Arc<EntityChangeRecorder>> {
        let key = std::ptr::from_ref::<Self>(self) as usize;
        ENTITY_CHANGE_RECORDERS.with(|recorders| recorders.borrow().get(&key).cloned())
    }

    fn record_entity_before(&self, handle: Handle, before: Option<Arc<EntityType>>) {
        if let Some(recorder) = self.active_entity_change_recorder() {
            recorder.record(handle, before);
        }
    }

    /// Begin automatic first-touch recording for entity mutations performed
    /// through this document's public mutation APIs.
    pub fn begin_entity_change_recording(&mut self) -> Arc<EntityChangeRecorder> {
        let key = std::ptr::from_ref::<Self>(self) as usize;
        let recorder = Arc::new(EntityChangeRecorder::default());
        ENTITY_CHANGE_RECORDERS.with(|recorders| {
            recorders.borrow_mut().insert(key, Arc::clone(&recorder));
        });
        recorder
    }

    /// End automatic entity recording for this document.
    pub fn end_entity_change_recording(&mut self) {
        let key = std::ptr::from_ref::<Self>(self) as usize;
        ENTITY_CHANGE_RECORDERS.with(|recorders| {
            recorders.borrow_mut().remove(&key);
        });
    }

    /// Record every currently stored entity without detaching any `Arc`.
    /// Needed before a whole-document replacement such as CLEAR.
    pub fn record_all_entities_for_transaction(&self) {
        if let Some(recorder) = self.active_entity_change_recorder() {
            for entity in &self.entities {
                recorder.record(entity.common().handle, Some(Arc::clone(entity)));
            }
        }
    }

    /// Remove entity-add bookkeeping from a structure snapshot.
    ///
    /// `add_entity` appends the new handle to an existing block record and
    /// advances HANDSEED. Entity undo deliberately leaves that membership
    /// dangling while the entity is absent, so redo can restore the flat store
    /// without re-linking. Align those intrinsic add-side fields to the after
    /// structure; unrelated block reorders/record creation remain undoable.
    pub fn align_added_entity_structure(before: &mut Self, after: &Self, added_handles: &[Handle]) {
        if added_handles.is_empty() {
            return;
        }
        let added: HashSet<Handle> = added_handles.iter().copied().collect();
        before.next_handle = after.next_handle;
        before.header.handle_seed = after.header.handle_seed;
        for before_record in before.block_records.iter_mut() {
            let Some(after_record) = after
                .block_records
                .iter()
                .find(|record| record.handle == before_record.handle)
            else {
                continue;
            };
            let before_without_added: Vec<Handle> = before_record
                .entity_handles
                .iter()
                .copied()
                .filter(|handle| !added.contains(handle))
                .collect();
            let after_without_added: Vec<Handle> = after_record
                .entity_handles
                .iter()
                .copied()
                .filter(|handle| !added.contains(handle))
                .collect();
            if before_without_added == after_without_added {
                before_record.entity_handles = after_record.entity_handles.clone();
            }
        }
    }

    /// Clone every document component except the flat entity store/index.
    ///
    /// This is the structural half of a transaction snapshot: layers, tables,
    /// block records, objects, header variables and handle allocation state are
    /// preserved without walking or incrementing every entity `Arc`.
    pub fn snapshot_structure(&mut self) -> Self {
        let entities = std::mem::take(&mut self.entities);
        let entity_index = std::mem::take(&mut self.entity_index);
        let snapshot = self.clone();
        self.entities = entities;
        self.entity_index = entity_index;
        snapshot
    }

    /// Swap a structure-only snapshot into the document while keeping the live
    /// flat entity store/index. Returns the displaced structure as another
    /// structure-only snapshot, so undo/redo can move the same allocation back
    /// and forth without cloning it on every step.
    pub fn swap_structure(&mut self, mut snapshot: Self) -> Self {
        debug_assert!(snapshot.entities.is_empty());
        debug_assert!(snapshot.entity_index.is_empty());
        let entities = std::mem::take(&mut self.entities);
        let entity_index = std::mem::take(&mut self.entity_index);
        std::mem::swap(self, &mut snapshot);
        self.entities = entities;
        self.entity_index = entity_index;
        snapshot
    }

    /// Create a new empty CAD document
    pub fn new() -> Self {
        let mut doc = CadDocument {
            version: DxfVersion::AC1032, // DXF 2018
            maintenance_version: 0,
            header: HeaderVariables::default(),
            file_dependencies: Vec::new(),
            layers: Table::new(),
            line_types: Table::new(),
            text_styles: Table::new(),
            block_records: Table::new(),
            dim_styles: Table::new(),
            app_ids: Table::new(),
            views: Table::new(),
            vports: Table::new(),
            ucss: Table::new(),
            vx_table: Table::new(),
            vx_control_entries: Vec::new(),
            classes: DxfClassCollection::new(),
            notifications: crate::notification::NotificationCollection::new(),
            entities: Vec::new(),
            entity_index: Default::default(),
            last_owner: Default::default(),
            objects: HashMap::new(),
            block_visibility_params: HashMap::new(),
            context_scales: HashMap::new(),
            legacy_mtext: LegacyMText::default(),
            recomposed_layers: RecompositionTrace::default(),
            block_representations: HashMap::new(),
            fields: HashMap::new(),
            summary_info: SummaryInfo::default(),
            dwg_summary_times: [0; 24],
            source_path: None,
            dgn_ls_definitions: HashMap::new(),
            dgn_ls_components: HashMap::new(),
            eed_by_handle: SeededMap::default(),
            read_dwg_eed: HashSet::default(),
            object_xdata: HashMap::new(),
            xdata_notes: XDataNotes::default(),
            as_read: Arc::default(),
            xdic_by_handle: SeededMap::default(),
            reactors_by_handle: SeededMap::default(),
            block_entity_handles: SeededMap::default(),
            dwg_source_version: None,
            dwg_source_maintenance_word: None,
            dwg_aux_header: DwgAuxHeaderValues::default(),
            dwg_source_aux_header: None,
            dwg_header_unnamed: None,
            dwg_source_parts: None,
            dwg_read: None,
            dwg_stated_forms: DwgStatedForms::default(),
            dwg_read_notes: DwgReadNotes::default(),
            source_hatch_links: SeededMap::default(),
            unresolved_dictionary_slots: SeededMap::default(),
            source_orphan_xrecords: SeededMap::default(),
            folded_records: SeededMap::default(),
            preview: None,
            written_by: None,
            source_preview: None,
            raw_acds_data: None,
            dwg_xref_manifest: None,
            r12_header_raw: None,
            r12_table_usage: HashMap::new(),
            r12_block_tags: HashMap::new(),
            r12_paper_markers: HashMap::new(),
            raw_records: SeededMap::default(),
            original_objects: SeededMap::default(),
            raw_record_owners: SeededMap::default(),
            raw_acds_fingerprint: Vec::new(),
            dwg_data_store_handles: HashSet::new(),
            civil_session_edges: HashSet::new(),
            civil_session_graded: HashSet::new(),
            civil_session_crossed: HashSet::new(),
            civil_session_faces: HashSet::new(),
            #[cfg(feature = "civil")]
            civil_kept_records: Vec::new(),
            section_view_style: None,
            view_rep_refs: HashMap::new(),
            section_view_reps: Vec::new(),
            // Start handle allocation above reserved table handles (0x1-0xA)
            // Table handles are well-known fixed values used by ACAD
            next_handle: 0x10,
        };

        // Initialize with standard entries
        doc.initialize_defaults();
        doc
    }

    /// Create a document with a specific version
    pub fn with_version(version: DxfVersion) -> Self {
        let mut doc = Self::new();
        doc.version = version;
        doc
    }

    /// Add the row an attached xref's layer has in the host drawing's layer table,
    /// named `<xref block name>|<layer name>` and tied to the xref's block record.
    ///
    /// `xref_name` is the name of the xref's block record **in this drawing**, which
    /// need not be its file's name. The row starts as a copy of `template` (colour,
    /// linetype, lineweight, plot flag, on / frozen / locked, transparency), so it can
    /// be given a layer state before it is written; AutoCAD and BricsCAD keep such
    /// rows' states for an xref when `VISRETAIN` is on (`header.retain_xref_visibility`).
    /// Returns the new layer's handle, or an error if the xref is unknown, is not an
    /// xref, or the row exists already.
    pub fn add_xref_layer(
        &mut self,
        xref_name: &str,
        layer_name: &str,
        template: &Layer,
    ) -> Result<Handle> {
        let Some(record) = self.block_records.get(xref_name) else {
            return Err(format!("Block '{xref_name}' does not exist").into());
        };
        if !record.flags.is_xref {
            return Err(format!("Block '{xref_name}' is not an xref").into());
        }
        let record_name = record.name.clone();
        let record_handle = record.handle;
        let mut layer = template.clone();
        // A linetype of the xref's own file: its row here is `<xref>|<name>`
        // (see `add_xref_linetype`); a plain name would read back Continuous.
        let dependent = format!("{record_name}|{}", layer.line_type);
        if !layer.line_type.contains('|') && self.line_types.get(&dependent).is_some() {
            layer.line_type = dependent;
        }
        layer.name = format!("{record_name}|{layer_name}");
        layer.handle = self.allocate_handle();
        layer.flags.xref_dependent = true;
        layer.xref_block_record_handle = record_handle;
        let handle = layer.handle;
        self.layers.add(layer)?;
        Ok(handle)
    }

    /// Add the row a linetype of an attached xref's file has in this drawing's
    /// linetype table, named `<xref block name>|<linetype name>` and tied to the
    /// xref's block record. Returns its handle; a row that exists already is kept.
    ///
    /// Add it before [`Self::add_xref_layer`]: a layer whose template names the
    /// linetype then lands on this row. Shapes and text of a complex linetype
    /// must name a text style of this drawing. A pattern length of 0 stays, as
    /// the xref's file states it.
    pub fn add_xref_linetype(
        &mut self,
        xref_name: &str,
        line_type: &LineType,
    ) -> Result<Handle> {
        let Some(record) = self.block_records.get(xref_name) else {
            return Err(format!("Block '{xref_name}' does not exist").into());
        };
        if !record.flags.is_xref {
            return Err(format!("Block '{xref_name}' is not an xref").into());
        }
        let name = format!("{}|{}", record.name, line_type.name);
        let record_handle = record.handle;
        if let Some(existing) = self.line_types.get(&name) {
            return Ok(existing.handle);
        }
        let mut row = line_type.clone();
        row.name = name;
        row.handle = self.allocate_handle();
        row.xref_dependent = true;
        row.xref_block_record_handle = record_handle;
        let handle = row.handle;
        let has_no_length = row.missing_length().is_some();
        self.line_types.add(row)?;
        if has_no_length {
            self.line_types.keep_length(handle);
        }
        Ok(handle)
    }

    /// Rename a layer and every name-based reference to it.
    pub fn rename_layer(&mut self, old_name: &str, new_name: &str) -> Result<Handle> {
        let mut handles = self.rename_layers(&[(old_name, new_name)])?;
        handles.pop().ok_or_else(|| "Invalid layer rename".into())
    }

    /// Rename many layers, and every name-based reference to them, in one
    /// pass over the drawing. The renames apply in order, as if
    /// [`rename_layer`](Self::rename_layer) were called for each, but every
    /// one is checked first: if any is refused, nothing changes. Returns the
    /// layer handle for each pair.
    pub fn rename_layers<S: AsRef<str>>(
        &mut self,
        renames: &[(S, S)],
    ) -> Result<Vec<Handle>> {
        // What the table holds after each rename, and which original layer is
        // behind each current name.
        let mut present: HashMap<String, (String, String)> = self
            .layers
            .iter()
            .map(|layer| {
                let key = normalize_name(&layer.name);
                (key.clone(), (key, layer.name.clone()))
            })
            .collect();
        let zero = normalize_name("0");
        for (old, new) in renames {
            let (old, new) = (old.as_ref(), new.as_ref());
            if old == new || !valid_symbol_table_name(new) {
                return Err("Invalid layer rename".into());
            }
            let old_key = normalize_name(old);
            let Some((origin, name)) = present.get(&old_key).cloned() else {
                return Err(format!("Layer '{old}' does not exist").into());
            };
            if old_key == zero || name.contains('|') {
                return Err(format!("Layer '{name}' cannot be renamed").into());
            }
            let new_key = normalize_name(new);
            if old_key != new_key && present.contains_key(&new_key) {
                return Err(format!("Entry '{new}' already exists in table").into());
            }
            present.remove(&old_key);
            present.insert(new_key, (origin, new.to_string()));
        }

        // Original key -> (final name, original handle), for the layers named.
        let mut changed: HashMap<String, (String, Handle)> = HashMap::new();
        // the original layer each rename acted on
        let mut origins = Vec::with_capacity(renames.len());
        for (old, new) in renames {
            let (old, new) = (old.as_ref(), new.as_ref());
            let old_key = normalize_name(old);
            let origin = changed
                .iter()
                .find(|(_, (name, _))| normalize_name(name) == old_key)
                .map(|(origin, _)| origin.clone())
                .unwrap_or_else(|| old_key.clone());
            let handle = self.layers.get(old).map_or(Handle::NULL, |layer| layer.handle);
            self.layers.rename(old, new.to_string())?;
            origins.push(origin.clone());
            changed
                .entry(origin)
                .and_modify(|entry| entry.0 = new.to_string())
                .or_insert_with(|| (new.to_string(), handle));
        }

        let mut layer_handles: HashMap<String, Handle> = HashMap::new();
        // In list order, not map order: the same renames give the same handles.
        for (name, _) in origins.iter().filter_map(|origin| changed.get(origin)) {
            let Some(layer) = self.layers.get(name) else { continue };
            let mut handle = layer.handle;
            if !handle.is_valid() {
                handle = self.allocate_handle();
                if let Some(layer) = self.layers.get_mut(name) {
                    layer.handle = handle;
                }
            }
            layer_handles.insert(normalize_name(name), handle);
        }

        let app_handles: HashMap<String, u64> = self
            .app_ids
            .iter()
            .map(|app| (normalize_name(&app.name), app.handle.value()))
            .collect();
        // A block reference's attributes live inside it, each with its own layer.
        let names_a_changed_layer = |common: &EntityCommon| {
            changed.contains_key(&normalize_name(&common.layer))
                || common.extended_data.records().iter().any(|record| {
                    record.values.iter().any(|value| {
                        matches!(value, XDataValue::LayerName(name) if changed.contains_key(&normalize_name(name)))
                    })
                })
        };
        let affected: Vec<Handle> = self
            .entities
            .iter()
            .filter(|entity| {
                names_a_changed_layer(entity.common())
                    || matches!(entity.as_ref(), EntityType::Insert(insert)
                        if insert.attributes.iter().any(|attribute| names_a_changed_layer(&attribute.common)))
            })
            .map(|entity| entity.common().handle)
            .collect();
        let current_key = normalize_name(&self.header.current_layer_name);
        let current = self.header.current_layer_handle;
        let current = changed
            .iter()
            .find(|(origin, (_, handle))| {
                **origin == current_key || (handle.is_valid() && current == *handle)
            })
            .map(|(_, (name, _))| name.clone());

        let states: HashMap<String, String> = changed
            .iter()
            .map(|(origin, (name, _))| (origin.clone(), name.clone()))
            .collect();
        self.rename_layer_state_references(&states);
        let repoint = |common: &mut EntityCommon| {
            // Apps whose raw extended data names a layer by a handle that
            // no longer is that layer's.
            let mut changed_apps = Vec::new();
            for record in common.extended_data.records_mut() {
                let mut replaced_handle = false;
                for value in &mut record.values {
                    let XDataValue::LayerName(name) = value else {
                        continue;
                    };
                    if let Some((new_name, old_handle)) = changed.get(&normalize_name(name)) {
                        replaced_handle |=
                            layer_handles.get(&normalize_name(new_name)) != Some(old_handle);
                        *name = new_name.clone();
                    }
                }
                if replaced_handle {
                    if let Some(handle) =
                        app_handles.get(&normalize_name(&record.application_name))
                    {
                        changed_apps.push(*handle);
                    }
                }
            }
            if !changed_apps.is_empty() {
                common
                    .extended_data
                    .raw_dwg_eed
                    .retain(|(handle, _)| !changed_apps.contains(handle));
            }
            if let Some((new_name, _)) = changed.get(&normalize_name(&common.layer)) {
                common.layer = new_name.clone();
            }
        };
        for handle in affected {
            if let Some(entity) = self.get_entity_mut(handle) {
                repoint(entity.common_mut());
                if let EntityType::Insert(insert) = entity {
                    for attribute in &mut insert.attributes {
                        repoint(&mut attribute.common);
                    }
                }
            }
        }
        if let Some(name) = current {
            if let Some(handle) = layer_handles.get(&normalize_name(&name)) {
                self.header.current_layer_handle = *handle;
            }
            self.header.current_layer_name = name;
        }
        Ok(origins
            .iter()
            .filter_map(|origin| changed.get(origin))
            .filter_map(|(name, _)| layer_handles.get(&normalize_name(name)).copied())
            .collect())
    }

    /// Whether writing this document to `target` would lose or corrupt data
    /// that was captured verbatim from the source DWG version.
    ///
    /// Unsupported objects (e.g. AEC/Civil3D), unknown graphical records and
    /// EED blobs are stored as the source version's bytes; they can only be
    /// re-emitted to the exact source version. When `target` differs the writer must drop
    /// them, so a caller that wants a lossless round-trip should save in
    /// [`dwg_source_version`](Self::dwg_source_version) instead. Returns false
    /// when there is nothing version-locked (or the document is not from DWG).
    /// A text style's font, a block's units and the mark of an underlay that is
    /// not loaded are written in every format and lock none.
    pub fn has_version_locked_data(&self, target: DxfVersion) -> bool {
        let src = match self.dwg_source_version {
            Some(v) => v,
            None => return false,
        };
        if src == target {
            return false;
        }
        // Unsupported non-graphical objects preserved as raw bytes.
        let raw_objects = self.objects.values().any(|object| match object {
            ObjectType::Unknown {
                raw_dwg_data: Some(_),
                ..
            } => true,
            other => other
                .toolset_record()
                .is_some_and(|(_, value)| value.raw_dwg_data.is_some()),
        });
        if raw_objects {
            return true;
        }
        // Unknown graphical records + per-entity EED.
        let raw_entities = self.entities.iter().any(|e| {
            let raw = match e.as_ref() {
                EntityType::Unknown(u) => u.raw_dwg_data.is_some(),
                EntityType::Extended(entity) => entity
                    .data
                    .toolset_record()
                    .is_some_and(|(_, data)| data.raw_dwg_data.is_some()),
                _ => false,
            };
            raw || !e.common().extended_data.raw_dwg_eed.is_empty()
                || subentity_records(e)
                    .any(|(_, data)| data.is_some_and(|d| !d.extended_data.raw_dwg_eed.is_empty()))
        });
        raw_entities || self.object_eed_without_fields(false).any(|blocks| !blocks.is_empty())
    }

    /// The blocks of extended data of each object or table's record that has
    /// any, but for the only block of a record that a field of it stands for: a
    /// text style's font, before AC1021 a block's units, and the mark of an
    /// underlay that is not loaded. The writer makes that one from the field
    /// where it cannot copy it. A list that such a record has left empty is
    /// passed over as well. With `asks_handles` a block that names a handle, by
    /// itself or as a layer's, is among them whatever else it holds.
    pub(crate) fn object_eed_without_fields(
        &self,
        asks_handles: bool,
    ) -> impl Iterator<Item = &[(u64, Vec<u8>)]> {
        use crate::io::dwg::{eed_codec::decode_values, library_eed::typeface_in};
        use crate::tables::block_record::design_center_units;
        use crate::xdata::is_unloaded_mark;

        let wide = self.dwg_source_version.unwrap_or(self.version) >= DxfVersion::AC1021;
        let acad = self.app_ids.get("ACAD").map(|app| app.handle.value());
        let styles: HashSet<Handle> = self.text_styles.iter().map(|style| style.handle).collect();
        let records: HashSet<Handle> = self.block_records.iter().map(|record| record.handle).collect();
        let has_field = move |handle: &Handle, blocks: &[(u64, Vec<u8>)]| {
            let is_style = styles.contains(handle);
            let is_record = records.contains(handle);
            let is_definition = matches!(self.objects.get(handle), Some(ObjectType::UnderlayDefinition(_)));
            if !is_style && !is_record && !is_definition {
                return false;
            }
            match blocks {
                [] => true,
                [(app, bytes)] if Some(*app) == acad => {
                    decode_values(bytes, wide, |_| None).is_some_and(|values| {
                        let names_handle =
                            |value: &XDataValue| matches!(value, XDataValue::Handle(_) | XDataValue::LayerName(_));
                        let is_field = (is_style && typeface_in(&values).is_some())
                            || (is_record && !wide && design_center_units(&values).is_some())
                            || (is_definition && is_unloaded_mark(&values));
                        is_field && !(asks_handles && values.iter().any(names_handle))
                    })
                }
                _ => false,
            }
        };
        self.eed_by_handle
            .iter()
            .filter(move |(handle, blocks)| !has_field(handle, blocks))
            .map(|(_, blocks)| blocks.as_slice())
    }

    /// Initialize default tables with standard entries
    fn initialize_defaults(&mut self) {
        // Allocate table control handles first (these are well-known handles in DWG)
        self.header.block_control_handle = Handle::new(0x01);
        self.header.layer_control_handle = Handle::new(0x02);
        self.header.style_control_handle = Handle::new(0x03);
        self.header.linetype_control_handle = Handle::new(0x05);
        self.header.view_control_handle = Handle::new(0x06);
        self.header.ucs_control_handle = Handle::new(0x07);
        self.header.vport_control_handle = Handle::new(0x08);
        self.header.appid_control_handle = Handle::new(0x09);
        self.header.dimstyle_control_handle = Handle::new(0x0A);
        self.header.vpent_hdr_control_handle = Handle::new(0x0B);
        self.header.named_objects_dict_handle = Handle::new(0x0C);

        // Assign allocated table control handles TO the Table objects so the
        // object writer uses the same handles the header section references.
        // Without this, Table<T>.handle() returns Handle::NULL and every
        // table control is written with handle 0, not registered in the
        // handle map, and unreachable by readers → "invalid data" for all objects.
        self.block_records
            .set_handle(self.header.block_control_handle);
        self.layers.set_handle(self.header.layer_control_handle);
        self.text_styles
            .set_handle(self.header.style_control_handle);
        self.line_types
            .set_handle(self.header.linetype_control_handle);
        self.views.set_handle(self.header.view_control_handle);
        self.ucss.set_handle(self.header.ucs_control_handle);
        self.vports.set_handle(self.header.vport_control_handle);
        self.app_ids.set_handle(self.header.appid_control_handle);
        self.dim_styles
            .set_handle(self.header.dimstyle_control_handle);
        self.vx_table
            .set_handle(self.header.vpent_hdr_control_handle);

        // Add standard layer "0"
        let mut layer0 = Layer::layer_0();
        layer0.set_handle(self.allocate_handle());
        // Store the layer handle for CLAYER
        self.header.current_layer_handle = layer0.handle;
        _ = self.layers.add(layer0);

        // Add standard line types
        let mut continuous = LineType::continuous();
        continuous.set_handle(self.allocate_handle());
        self.header.continuous_linetype_handle = continuous.handle;
        _ = self.line_types.add(continuous);

        let mut by_layer = LineType::by_layer();
        by_layer.set_handle(self.allocate_handle());
        self.header.bylayer_linetype_handle = by_layer.handle;
        self.header.current_linetype_handle = by_layer.handle; // Default linetype is ByLayer
        _ = self.line_types.add(by_layer);

        let mut by_block = LineType::by_block();
        by_block.set_handle(self.allocate_handle());
        self.header.byblock_linetype_handle = by_block.handle;
        _ = self.line_types.add(by_block);

        // Add standard text style
        let mut standard_style = TextStyle::standard();
        standard_style.set_handle(self.allocate_handle());
        self.header.current_text_style_handle = standard_style.handle;
        _ = self.text_styles.add(standard_style);

        // Add model space and paper space blocks
        let mut model_space = BlockRecord::model_space();
        model_space.set_handle(self.allocate_handle());
        model_space.block_entity_handle = self.allocate_handle();
        model_space.block_end_handle = self.allocate_handle();
        self.header.model_space_block_handle = model_space.handle;
        _ = self.block_records.add(model_space);

        let mut paper_space = BlockRecord::paper_space();
        paper_space.set_handle(self.allocate_handle());
        paper_space.block_entity_handle = self.allocate_handle();
        paper_space.block_end_handle = self.allocate_handle();
        self.header.paper_space_block_handle = paper_space.handle;
        _ = self.block_records.add(paper_space);

        // Add standard dimension style
        let mut standard_dimstyle = DimStyle::standard();
        standard_dimstyle.set_handle(self.allocate_handle());
        // DIMTXSTY must reference the Standard text style
        standard_dimstyle.dimtxsty_handle = self.header.current_text_style_handle;
        self.header.current_dimstyle_handle = standard_dimstyle.handle;
        // Header dim text style handle must also point to Standard
        self.header.dim_text_style_handle = self.header.current_text_style_handle;
        // Dim linetype handles: reference ByBlock linetype for R2007+
        self.header.dim_linetype_handle = self.header.byblock_linetype_handle;
        self.header.dim_linetype1_handle = self.header.byblock_linetype_handle;
        self.header.dim_linetype2_handle = self.header.byblock_linetype_handle;
        _ = self.dim_styles.add(standard_dimstyle);

        // Add standard application ID
        let mut acad = AppId::acad();
        acad.set_handle(self.allocate_handle());
        _ = self.app_ids.add(acad);

        // Application ID under which annotative styles store their flag (XDATA).
        let mut annotative = AppId::new("AcadAnnotative");
        annotative.set_handle(self.allocate_handle());
        _ = self.app_ids.add(annotative);

        // Layer transparency is stored as AcCmTransparency XDATA/EED.
        let mut layer_transparency = AppId::new("AcCmTransparency");
        layer_transparency.set_handle(self.allocate_handle());
        _ = self.app_ids.add(layer_transparency);

        // ... and a layer description as AcAecLayerStandard XDATA/EED. On DWG
        // an EED block is keyed by the application's handle, so the entry has
        // to exist before a description can be written at all.
        let mut layer_description = AppId::new(layer::LAYER_DESCRIPTION_APP);
        layer_description.set_handle(self.allocate_handle());
        _ = self.app_ids.add(layer_description);

        // Add standard viewport
        let mut active_vport = VPort::active();
        active_vport.set_handle(self.allocate_handle());
        _ = self.vports.add(active_vport);

        // ── Standard dictionary objects (required for DWG format) ────
        // Allocate handles for core dictionaries
        self.header.acad_group_dict_handle = self.allocate_handle();
        self.header.acad_mlinestyle_dict_handle = self.allocate_handle();
        self.header.acad_layout_dict_handle = self.allocate_handle();
        self.header.acad_plotsettings_dict_handle = self.allocate_handle();
        self.header.acad_plotstylename_dict_handle = self.allocate_handle();
        // R2004+/R2007+ dictionaries (ACAD requires these even if empty)
        self.header.acad_material_dict_handle = self.allocate_handle();
        self.header.acad_color_dict_handle = self.allocate_handle();
        self.header.acad_visualstyle_dict_handle = self.allocate_handle();

        // Allocate handles for objects that live inside dictionaries
        let mleaderstyle_dict_handle = self.allocate_handle();
        let tablestyle_dict_handle = self.allocate_handle();
        let mlinestyle_std_handle = self.allocate_handle();
        let mleaderstyle_std_handle = self.allocate_handle();
        let tablestyle_std_handle = self.allocate_handle();
        let model_layout_handle = self.allocate_handle();
        let paper_layout_handle = self.allocate_handle();
        let plotstylename_placeholder_handle = self.allocate_handle();

        // Store the current MLineStyle handle in the header (for CMLSTYLE)
        self.header.current_multiline_style_handle = mlinestyle_std_handle;

        // Link block records to their layouts
        if let Some(ms) = self.block_records.get_mut("*Model_Space") {
            ms.layout = model_layout_handle;
        }
        if let Some(ps) = self.block_records.get_mut("*Paper_Space") {
            ps.layout = paper_layout_handle;
        }

        // -- Root dictionary (NAMED_OBJECTS_DICTIONARY) --
        let root_dict_handle = self.header.named_objects_dict_handle;
        let mut root_dict = crate::objects::Dictionary::new();
        root_dict.handle = root_dict_handle;
        root_dict.owner = Handle::NULL; // owned by document
        root_dict.add_entry("ACAD_GROUP", self.header.acad_group_dict_handle);
        root_dict.add_entry("ACAD_MLINESTYLE", self.header.acad_mlinestyle_dict_handle);
        root_dict.add_entry("ACAD_LAYOUT", self.header.acad_layout_dict_handle);
        root_dict.add_entry(
            "ACAD_PLOTSETTINGS",
            self.header.acad_plotsettings_dict_handle,
        );
        root_dict.add_entry(
            "ACAD_PLOTSTYLENAME",
            self.header.acad_plotstylename_dict_handle,
        );
        root_dict.add_entry("ACAD_MATERIAL", self.header.acad_material_dict_handle);
        root_dict.add_entry("ACAD_COLOR", self.header.acad_color_dict_handle);
        root_dict.add_entry("ACAD_VISUALSTYLE", self.header.acad_visualstyle_dict_handle);
        root_dict.add_entry("ACAD_MLEADERSTYLE", mleaderstyle_dict_handle);
        root_dict.add_entry("ACAD_TABLESTYLE", tablestyle_dict_handle);
        self.objects
            .insert(root_dict_handle, ObjectType::Dictionary(root_dict));
        // AUDIT expects every drawing to carry the variable dictionary, even empty (#408).
        self.ensure_subdictionary(crate::drawing_variables::VARIABLES);

        // -- ACAD_GROUP dictionary (empty) --
        let mut group_dict = crate::objects::Dictionary::new();
        group_dict.handle = self.header.acad_group_dict_handle;
        group_dict.owner = root_dict_handle;
        self.objects
            .insert(group_dict.handle, ObjectType::Dictionary(group_dict));

        // -- ACAD_MLINESTYLE dictionary (contains "Standard") --
        let mut mlinestyle_dict = crate::objects::Dictionary::new();
        mlinestyle_dict.handle = self.header.acad_mlinestyle_dict_handle;
        mlinestyle_dict.owner = root_dict_handle;
        mlinestyle_dict.add_entry("Standard", mlinestyle_std_handle);
        self.objects.insert(
            mlinestyle_dict.handle,
            ObjectType::Dictionary(mlinestyle_dict),
        );

        // -- MLineStyle Standard object --
        let mut mlinestyle_std = crate::objects::MLineStyle::standard();
        mlinestyle_std.handle = mlinestyle_std_handle;
        mlinestyle_std.owner = self.header.acad_mlinestyle_dict_handle;
        self.objects.insert(
            mlinestyle_std_handle,
            ObjectType::MLineStyle(mlinestyle_std),
        );

        // -- ACAD_MLEADERSTYLE dictionary (contains "Standard") --
        let mut mleaderstyle_dict = crate::objects::Dictionary::new();
        mleaderstyle_dict.handle = mleaderstyle_dict_handle;
        mleaderstyle_dict.owner = root_dict_handle;
        mleaderstyle_dict.add_entry("Standard", mleaderstyle_std_handle);
        self.objects.insert(
            mleaderstyle_dict_handle,
            ObjectType::Dictionary(mleaderstyle_dict),
        );

        // -- MultiLeaderStyle Standard object --
        let mut mleaderstyle_std = crate::objects::MultiLeaderStyle::standard();
        mleaderstyle_std.handle = mleaderstyle_std_handle;
        mleaderstyle_std.owner_handle = mleaderstyle_dict_handle;
        mleaderstyle_std.text_style_handle = Some(self.header.current_text_style_handle);
        self.objects.insert(
            mleaderstyle_std_handle,
            ObjectType::MultiLeaderStyle(Box::new(mleaderstyle_std)),
        );

        // -- ACAD_TABLESTYLE dictionary (contains "Standard") --
        let mut tablestyle_dict = crate::objects::Dictionary::new();
        tablestyle_dict.handle = tablestyle_dict_handle;
        tablestyle_dict.owner = root_dict_handle;
        tablestyle_dict.add_entry("Standard", tablestyle_std_handle);
        self.objects.insert(
            tablestyle_dict_handle,
            ObjectType::Dictionary(tablestyle_dict),
        );

        // -- TableStyle Standard object --
        let mut tablestyle_std = crate::objects::TableStyle::standard();
        tablestyle_std.handle = tablestyle_std_handle;
        tablestyle_std.owner_handle = tablestyle_dict_handle;
        tablestyle_std.set_all_text_styles("Standard", Some(self.header.current_text_style_handle));
        self.objects.insert(
            tablestyle_std_handle,
            ObjectType::TableStyle(Box::new(tablestyle_std)),
        );

        // -- ACAD_LAYOUT dictionary (Model + Layout1) --
        let mut layout_dict = crate::objects::Dictionary::new();
        layout_dict.handle = self.header.acad_layout_dict_handle;
        layout_dict.owner = root_dict_handle;
        layout_dict.add_entry("Model", model_layout_handle);
        layout_dict.add_entry("Layout1", paper_layout_handle);
        self.objects
            .insert(layout_dict.handle, ObjectType::Dictionary(layout_dict));

        // -- Layout: Model --
        let mut model_layout = crate::objects::Layout::new("Model");
        model_layout.handle = model_layout_handle;
        model_layout.owner = self.header.acad_layout_dict_handle;
        model_layout.reactors.push(self.header.acad_layout_dict_handle);
        model_layout.tab_order = 0;
        model_layout.flags = 1; // model space
        model_layout.block_record = self.header.model_space_block_handle;
        self.objects
            .insert(model_layout_handle, ObjectType::Layout(Box::new(model_layout)));

        // -- Layout: Layout1 (paper space) --
        let mut paper_layout = crate::objects::Layout::new("Layout1");
        paper_layout.handle = paper_layout_handle;
        paper_layout.owner = self.header.acad_layout_dict_handle;
        paper_layout.reactors.push(self.header.acad_layout_dict_handle);
        paper_layout.tab_order = 1;
        paper_layout.block_record = self.header.paper_space_block_handle;

        self.objects
            .insert(paper_layout_handle, ObjectType::Layout(Box::new(paper_layout)));

        // -- ACAD_PLOTSETTINGS dictionary (empty) --
        let mut plotsettings_dict = crate::objects::Dictionary::new();
        plotsettings_dict.handle = self.header.acad_plotsettings_dict_handle;
        plotsettings_dict.owner = root_dict_handle;
        self.objects.insert(
            plotsettings_dict.handle,
            ObjectType::Dictionary(plotsettings_dict),
        );

        // -- ACAD_MATERIAL dictionary (empty, required R2004+) --
        let mut material_dict = crate::objects::Dictionary::new();
        material_dict.handle = self.header.acad_material_dict_handle;
        material_dict.owner = root_dict_handle;
        self.objects
            .insert(material_dict.handle, ObjectType::Dictionary(material_dict));

        // -- ACAD_COLOR dictionary (empty, required R2004+) --
        let mut color_dict = crate::objects::Dictionary::new();
        color_dict.handle = self.header.acad_color_dict_handle;
        color_dict.owner = root_dict_handle;
        self.objects
            .insert(color_dict.handle, ObjectType::Dictionary(color_dict));

        // -- ACAD_VISUALSTYLE dictionary (empty, required R2007+) --
        let mut visualstyle_dict = crate::objects::Dictionary::new();
        visualstyle_dict.handle = self.header.acad_visualstyle_dict_handle;
        visualstyle_dict.owner = root_dict_handle;
        self.objects.insert(
            visualstyle_dict.handle,
            ObjectType::Dictionary(visualstyle_dict),
        );

        // -- ACAD_PLOTSTYLENAME dictionary (DictionaryWithDefault with PlaceHolder) --
        let mut plotstyle_dict = crate::objects::DictionaryWithDefault::new();
        plotstyle_dict.handle = self.header.acad_plotstylename_dict_handle;
        plotstyle_dict.owner = root_dict_handle;
        plotstyle_dict.default_handle = plotstylename_placeholder_handle;
        plotstyle_dict
            .entries
            .push(("Normal".to_string(), plotstylename_placeholder_handle));
        self.objects.insert(
            plotstyle_dict.handle,
            ObjectType::DictionaryWithDefault(plotstyle_dict),
        );

        // -- PlaceHolder for ACAD_PLOTSTYLENAME "Normal" --
        let mut placeholder = crate::objects::PlaceHolder::new();
        placeholder.handle = plotstylename_placeholder_handle;
        placeholder.owner = self.header.acad_plotstylename_dict_handle;
        self.objects.insert(
            plotstylename_placeholder_handle,
            ObjectType::PlaceHolder(placeholder),
        );

        // Register standard DXF classes required by the DWG format.
        // For pre-R2004, "unlisted" object types (LAYOUT, PLOTSETTINGS, etc.)
        // need a class entry so the writer can emit the class number instead of
        // the R2004+ fixed type code.
        use crate::classes::{DxfClass, ProxyFlags};
        let standard_classes = [
            DxfClass {
                dxf_name: "ACDBDICTIONARYWDFLT".to_string(),
                cpp_class_name: "AcDbDictionaryWithDefault".to_string(),
                application_name: "ObjectDBX Classes".to_string(),
                proxy_flags: ProxyFlags::NONE,
                instance_count: 0,
                was_zombie: false,
                is_an_entity: false,
                class_number: 0, // will be assigned (500+)
                item_class_id: 0x1F3,
                dwg_version: 0,
                maintenance_version: 0,
                unknown1: 0,
                unknown2: 0,
            },
            DxfClass {
                dxf_name: "DICTIONARYVAR".to_string(),
                cpp_class_name: "AcDbDictionaryVar".to_string(),
                application_name: "ObjectDBX Classes".to_string(),
                proxy_flags: ProxyFlags::NONE,
                instance_count: 0,
                was_zombie: false,
                is_an_entity: false,
                class_number: 0,
                item_class_id: 0x1F3,
                dwg_version: 0,
                maintenance_version: 0,
                unknown1: 0,
                unknown2: 0,
            },
            DxfClass {
                dxf_name: "LAYOUT".to_string(),
                cpp_class_name: "AcDbLayout".to_string(),
                application_name: "ObjectDBX Classes".to_string(),
                proxy_flags: ProxyFlags::NONE,
                instance_count: 0,
                was_zombie: false,
                is_an_entity: false,
                class_number: 0,
                item_class_id: 0x1F3,
                dwg_version: 0,
                maintenance_version: 0,
                unknown1: 0,
                unknown2: 0,
            },
            DxfClass {
                dxf_name: "ACDBPLACEHOLDER".to_string(),
                cpp_class_name: "AcDbPlaceHolder".to_string(),
                application_name: "ObjectDBX Classes".to_string(),
                proxy_flags: ProxyFlags::NONE,
                instance_count: 0,
                was_zombie: false,
                is_an_entity: false,
                class_number: 0,
                item_class_id: 0x1F3,
                dwg_version: 0,
                maintenance_version: 0,
                unknown1: 0,
                unknown2: 0,
            },
            DxfClass {
                dxf_name: "PLOTSETTINGS".to_string(),
                cpp_class_name: "AcDbPlotSettings".to_string(),
                application_name: "ObjectDBX Classes".to_string(),
                proxy_flags: ProxyFlags::NONE,
                instance_count: 0,
                was_zombie: false,
                is_an_entity: false,
                class_number: 0,
                item_class_id: 0x1F3,
                dwg_version: 0,
                maintenance_version: 0,
                unknown1: 0,
                unknown2: 0,
            },
            DxfClass {
                dxf_name: "SCALE".to_string(),
                cpp_class_name: "AcDbScale".to_string(),
                application_name: "ObjectDBX Classes".to_string(),
                proxy_flags: ProxyFlags::NONE,
                instance_count: 0,
                was_zombie: false,
                is_an_entity: false,
                class_number: 0,
                item_class_id: 0x1F3,
                dwg_version: 0,
                maintenance_version: 0,
                unknown1: 0,
                unknown2: 0,
            },
        ];
        for cls in standard_classes {
            self.classes.add_or_update(cls);
        }

        // Register default DXF classes for all entity/object types.
        // Unlisted types like MESH, MULTILEADER, IMAGE need class entries
        // so the writer emits the correct 500+ type code instead of a
        // wrong fixed code.
        self.classes.update_defaults();
    }

    /// Ensure the CLASSES table carries the entry for an annotative
    /// `AcDb*ObjectContextData` leaf class, so the DWG/DXF writer can emit its
    /// 500+ class number. Call this when synthesizing a per-object annotation
    /// context whose class the drawing does not already declare. No-op if the
    /// class is already present or the name is unrecognised.
    ///
    /// Deliberately *not* part of [`initialize_defaults`](Self::initialize_defaults):
    /// the DWG writer emits every class in this table, so auto-registering these
    /// would inject spurious CLASSES entries into files that carry no annotative
    /// context objects.
    pub fn register_object_context_class(&mut self, dxf_name: &str) {
        let cpp = match dxf_name {
            "ACDB_BLKREFOBJECTCONTEXTDATA_CLASS" => "AcDbBlkRefObjectContextData",
            "ACDB_TEXTOBJECTCONTEXTDATA_CLASS" => "AcDbTextObjectContextData",
            "ACDB_MTEXTOBJECTCONTEXTDATA_CLASS" => "AcDbMTextObjectContextData",
            "ACDB_ALDIMOBJECTCONTEXTDATA_CLASS" => "AcDbAlignedDimensionObjectContextData",
            "ACDB_ANGDIMOBJECTCONTEXTDATA_CLASS" => "AcDbAngularDimensionObjectContextData",
            "ACDB_DMDIMOBJECTCONTEXTDATA_CLASS" => "AcDbDiametricDimensionObjectContextData",
            "ACDB_RADIMOBJECTCONTEXTDATA_CLASS" => "AcDbRadialDimensionObjectContextData",
            "ACDB_RADIMLRGOBJECTCONTEXTDATA_CLASS" | "ACDB_RADIMLGOBJECTCONTEXTDATA_CLASS" => "AcDbRadialDimensionLargeObjectContextData",
            "ACDB_ORDDIMOBJECTCONTEXTDATA_CLASS" => "AcDbOrdinateDimensionObjectContextData",
            "ACDB_HATCHSCALECONTEXTDATA_CLASS" => "AcDbHatchScaleContextData",
            "ACDB_HATCHVIEWCONTEXTDATA_CLASS" => "AcDbHatchViewContextData",
            "ACDB_MLEADEROBJECTCONTEXTDATA_CLASS" => "AcDbMLeaderObjectContextData",
            "ACDB_LEADEROBJECTCONTEXTDATA_CLASS" => "AcDbLeaderObjectContextData",
            _ => return,
        };
        if self.classes.get_by_name(dxf_name).is_some() {
            return;
        }
        use crate::classes::{DxfClass, ProxyFlags};
        // Erase | Cloning | DisablesProxyWarningDialog — the flags real files
        // carry on these proxy classes.
        let proxy_flags = ProxyFlags(
            ProxyFlags::ERASE_ALLOWED.0
                | ProxyFlags::CLONING_ALLOWED.0
                | ProxyFlags::DISABLES_PROXY_WARNING_DIALOG.0,
        );
        self.classes.add_or_update(DxfClass {
            dxf_name: dxf_name.to_string(),
            cpp_class_name: cpp.to_string(),
            application_name: "ObjectDBX Classes".to_string(),
            proxy_flags,
            instance_count: 0,
            was_zombie: false,
            is_an_entity: false,
            class_number: 0,
            item_class_id: 0x1F3,
            dwg_version: 0,
            maintenance_version: 0,
            unknown1: 0,
            unknown2: 0,
        });
    }

    /// Wipeout frame mode of the drawing (WIPEOUTFRAME): group 70 of the
    /// `AcDbWipeoutVariables` object under `ACAD_WIPEOUT_VARS` in the named
    /// object dictionary. 0 = hidden, 1 = displayed and plotted, 2 = displayed
    /// but not plotted. Without the object AutoCAD uses 1.
    pub fn wipeout_frame(&self) -> i16 {
        self.wipeout_variables_handle()
            .and_then(|handle| match self.objects.get(&handle) {
                Some(ObjectType::WipeoutVariables(variables)) => Some(variables.display_frame),
                _ => None,
            })
            .unwrap_or(1)
    }

    /// Sets the wipeout frame mode of the drawing (see [`Self::wipeout_frame`]),
    /// creating the `ACAD_WIPEOUT_VARS` object when the drawing has none.
    pub fn set_wipeout_frame(&mut self, mode: i16) {
        if let Some(handle) = self.wipeout_variables_handle() {
            if let Some(ObjectType::WipeoutVariables(variables)) = self.objects.get_mut(&handle) {
                variables.display_frame = mode;
                return;
            }
        }
        let root = self.header.named_objects_dict_handle;
        if !matches!(self.objects.get(&root), Some(ObjectType::Dictionary(_))) {
            return;
        }
        let handle = self.allocate_handle();
        let mut variables = crate::objects::WipeoutVariables::new();
        variables.handle = handle;
        variables.owner = root;
        variables.display_frame = mode;
        self.objects
            .insert(handle, ObjectType::WipeoutVariables(variables));
        if let Some(ObjectType::Dictionary(dictionary)) = self.objects.get_mut(&root) {
            dictionary.add_entry("ACAD_WIPEOUT_VARS", handle);
        }
    }

    /// Handle stored under `ACAD_WIPEOUT_VARS` in the named object dictionary.
    fn wipeout_variables_handle(&self) -> Option<Handle> {
        match self.objects.get(&self.header.named_objects_dict_handle) {
            Some(ObjectType::Dictionary(dictionary)) => dictionary.get("ACAD_WIPEOUT_VARS"),
            _ => None,
        }
    }

    /// Allocate a new unique handle
    pub fn allocate_handle(&mut self) -> Handle {
        // The DWG reader inserts objects straight into `objects` without
        // bumping `next_handle`, but it does fix `header.handle_seed` up to the
        // true max+1. Respect that as a floor so a post-load add (a new
        // linetype, a drawn entity) never re-issues a higher-handled existing
        // object's handle — which silently overwrites it and corrupts the file.
        let next = self.next_handle.max(self.header.handle_seed);
        self.next_handle = self.dwg_read_notes.free_handle(next).unwrap_or(u64::MAX);
        let handle = Handle::new(self.next_handle);
        self.next_handle = usable_handle(self.next_handle + 1);
        // Keep HANDSEED in sync — DWG header requires this to be ≥ next_handle
        self.header.handle_seed = self.next_handle;
        handle
    }

    /// [`allocate_handle`](Self::allocate_handle) where one is left; `None`,
    /// with nothing changed, where the count could not go above it.
    pub(crate) fn allocate_handle_if_left(&mut self) -> Option<Handle> {
        take_handle_if_left(&mut self.next_handle, &mut self.header.handle_seed, &self.dwg_read_notes)
    }

    /// Let the document's own count of handles start from what the header
    /// states: the reader fills a new document, which has given out some.
    pub(crate) fn count_handles_from_header(&mut self) {
        self.next_handle = self.header.handle_seed.max(1);
    }

    /// Advance the allocator above every stored record identity.
    ///
    /// File readers populate tables and objects through several paths, not all
    /// of which call `allocate_handle()`. Synchronizing before a repair pass
    /// prevents freshly assigned handles from colliding with parsed records.
    pub(crate) fn synchronize_handle_allocator(&mut self) {
        let mut next_handle = self.next_handle;
        macro_rules! include_handle {
            ($handle:expr) => {{
                next_handle = next_handle.max($handle.value().saturating_add(1));
            }};
        }
        macro_rules! include_table {
            ($table:expr) => {{
                include_handle!($table.handle());
                for entry in $table.iter() {
                    include_handle!(entry.handle());
                }
            }};
        }

        include_table!(self.layers);
        include_table!(self.line_types);
        include_table!(self.text_styles);
        include_table!(self.dim_styles);
        include_table!(self.app_ids);
        include_table!(self.views);
        include_table!(self.vports);
        include_table!(self.ucss);
        include_table!(self.vx_table);
        include_table!(self.block_records);

        for record in self.block_records.iter() {
            include_handle!(record.block_entity_handle);
            include_handle!(record.block_end_handle);
            for handle in &record.entity_handles {
                include_handle!(*handle);
            }
        }
        for entity in &self.entities {
            include_handle!(entity.common().handle);
        }
        #[expect(clippy::iter_over_hash_type, reason = "takes a maximum")]
        for handle in self.objects.keys() {
            include_handle!(*handle);
        }
        #[expect(clippy::iter_over_hash_type, reason = "takes a maximum")]
        for object in self.objects.values() {
            include_handle!(object.intrinsic_handle());
        }

        self.next_handle = next_handle;
        self.header.handle_seed = self.header.handle_seed.max(next_handle);
    }

    /// Advance the allocator above the handles of the records entities own.
    ///
    /// [`synchronize_handle_allocator`](Self::synchronize_handle_allocator)
    /// leaves them out, and the readers with it; a repair counts them.
    pub(crate) fn count_owned_handles(&mut self) {
        let mut highest = 0;
        for entity in &self.entities {
            for_each_owned_handle(entity, |handle, _| highest = highest.max(handle.value()));
        }
        if highest >= self.next_handle.min(self.header.handle_seed) {
            let count = self.count_above(highest).unwrap_or(u64::MAX);
            self.raise_count(highest, count);
        }
    }

    /// The next free handle once `highest` is in use, never below the present
    /// one; `None` where no number is above `highest`.
    fn count_above(&self, highest: u64) -> Option<u64> {
        let above = highest.checked_add(1)?;
        Some(usable_handle(above.max(self.next_handle).max(self.header.handle_seed)))
    }

    /// Set each of the document's two counts to `count`, from
    /// [`count_above`](Self::count_above), if it is not above `highest` or
    /// stands on the value that is no handle.
    fn raise_count(&mut self, highest: u64, count: u64) {
        for counted in [&mut self.next_handle, &mut self.header.handle_seed] {
            if *counted <= highest || *counted == Handle::RESERVED {
                *counted = count;
            }
        }
    }

    /// Count every handle `entity` brings; `None`, with nothing changed, where
    /// the next free handle cannot be above them.
    fn count_brought(&mut self, entity: &EntityType) -> Option<()> {
        let highest = highest_brought(entity);
        let count = self.count_above(highest)?;
        self.raise_count(highest, count);
        Some(())
    }

    /// Forget how the records of `entity` stated what they state: it has left the
    /// document for good. A record it owns can share its
    /// handle with one still there, as a copy's do: what that one stated is kept.
    fn forget_stated_forms(&mut self, entity: &EntityType) {
        let forms = &mut self.dwg_stated_forms;
        if forms.line_weights.is_empty() && forms.histories.is_empty() && forms.underlays.is_empty() {
            return;
        }
        forms.forget(entity.common().handle);
        let mut owned = HashSet::new();
        for_each_owned_handle(entity, |handle, _| {
            if forms.line_weights.contains_key(&handle) && !self.entity_index.contains_key(&handle) {
                owned.insert(handle);
            }
        });
        for other in &self.entities {
            if owned.is_empty() {
                return;
            }
            for_each_owned_handle(other, |handle, _| {
                owned.remove(&handle);
            });
        }
        forms.line_weights.retain(|handle, _| !owned.contains(handle));
    }

    /// Count every handle `entity` brings, or refuse it with nothing changed:
    /// see [`add_entity`](Self::add_entity). `owner` is the block it goes into.
    fn admit(&mut self, entity: &EntityType, owner: Handle) -> Result<()> {
        let own = entity.common().handle;
        let highest = highest_brought(entity);
        let count = self
            .count_above(highest)
            .filter(|count| !own.is_null() || *count != u64::MAX)
            .ok_or_else(|| self.no_handle_left(entity, highest))?;

        // The handles the drawing must not hold yet. Any other is an end
        // marker's or a 2D polyline's corner's, which the writer renews.
        let renewed_freely = !renewal_loses_links(entity);
        let mut brought: Vec<(Handle, Option<OwnedRecord>)> = Vec::new();
        if !own.is_null() {
            brought.push((own, None));
        }
        for_each_owned_handle(entity, |handle, record| {
            let renewed = record == OwnedRecord::EndMarker
                || matches!(entity, EntityType::Polyline2D(_));
            if !(renewed && renewed_freely) {
                brought.push((handle, Some(record)));
            }
        });
        if !brought.is_empty() {
            // Stable, so the entity's own handle stays ahead of an equal one.
            brought.sort_by_key(|(handle, _)| *handle);
            if let Some((handle, record, holder)) = self.holder_of(&brought, entity, owner) {
                let kind = entity.as_entity().entity_type();
                let what = match record {
                    None => format!("its own handle {handle:X}"),
                    Some(record) => format!("the handle {handle:X} of its {}", record.name()),
                };
                return Err(crate::error::DxfError::Custom(format!(
                    "Cannot add {kind}: {what} is already held by {holder}"
                )));
            }
        }
        self.raise_count(highest, count);
        self.dwg_stated_forms.forget_solid(own);
        Ok(())
    }

    /// Forget the data-store marks of an entity that goes for good, and of the
    /// records it owns, but not where another has the handle, as the original of a copy.
    fn forget_store_marks(&mut self, entity: &EntityType, owner: Handle) {
        let mut marks = std::mem::take(&mut self.dwg_data_store_handles);
        let mut forget = |handle: Handle, record: Option<OwnedRecord>| {
            let mut held = !marks.contains(&handle) || self.holder_of(&[(handle, record)], entity, owner).is_some();
            if !held && record.is_some() {
                self.entities().for_each(|other| for_each_owned_handle(other, |own, _| held |= own == handle));
            }
            if !held {
                marks.remove(&handle);
            }
        };
        forget(entity.common().handle, None);
        for_each_owned_handle(entity, |handle, record| forget(handle, Some(record)));
        self.dwg_data_store_handles = marks;
    }

    /// Why no next free handle is left with `entity`, whose highest handle is
    /// `highest`.
    fn no_handle_left(&self, entity: &EntityType, highest: u64) -> crate::error::DxfError {
        let kind = entity.as_entity().entity_type();
        if highest < u64::MAX - 1 {
            return crate::error::DxfError::Custom(format!(
                "Cannot add {kind}: the document has no handle left to give it"
            ));
        }
        let mut what = String::from("its own handle");
        for_each_owned_handle(entity, |handle, record| {
            if handle.value() == highest {
                what = format!("the handle of its {}", record.name());
            }
        });
        crate::error::DxfError::Custom(format!(
            "Cannot add {kind}: {what}, {highest:X}, leaves none above it to give out"
        ))
    }

    /// The first of `brought`, in handle order, that a record of the document
    /// holds, and what holds it. `entity` brings them into the block `owner`;
    /// where it is that block's own beginning or end, the handle the block's
    /// record keeps for it is not another's.
    ///
    /// Not looked at: a handle only a record owned by another entity holds,
    /// which nothing indexes, and that of the VX table, which only some formats
    /// have a record for.
    fn holder_of(
        &self,
        brought: &[(Handle, Option<OwnedRecord>)],
        entity: &EntityType,
        owner: Handle,
    ) -> Option<(Handle, Option<OwnedRecord>, String)> {
        for &(handle, record) in brought {
            if let Some(held) = self.get_entity(handle) {
                let kind = held.as_entity().entity_type();
                return Some((handle, record, format!("another entity, {kind}")));
            }
            if self.objects.contains_key(&handle) {
                return Some((handle, record, String::from("an object")));
            }
        }

        let find = |handle: Handle| {
            let at = brought.partition_point(|(other, _)| *other < handle);
            brought.get(at).filter(|(other, _)| *other == handle).copied()
        };
        macro_rules! records {
            ($table:expr, $name:literal) => {
                for entry in $table.iter() {
                    if let Some((handle, record)) = find(entry.handle()) {
                        let holder = format!("the record '{}' of the {} table", entry.name(), $name);
                        return Some((handle, record, holder));
                    }
                }
            };
        }
        macro_rules! table {
            ($table:expr, $name:literal) => {
                if let Some((handle, record)) = find($table.handle()) {
                    return Some((handle, record, format!("the {} table", $name)));
                }
                records!($table, $name);
            };
        }
        table!(self.block_records, "BLOCK_RECORD");
        table!(self.layers, "LAYER");
        table!(self.text_styles, "STYLE");
        table!(self.line_types, "LTYPE");
        table!(self.views, "VIEW");
        table!(self.ucss, "UCS");
        table!(self.vports, "VPORT");
        table!(self.app_ids, "APPID");
        table!(self.dim_styles, "DIMSTYLE");
        records!(self.vx_table, "VXTABLE");

        for block in self.block_records.iter() {
            let begins = matches!(entity, EntityType::Block(_)) && owner == block.handle;
            let ends = matches!(entity, EntityType::BlockEnd(_)) && owner == block.handle;
            for (marker, is_own, which) in [
                (block.block_entity_handle, begins, "beginning"),
                (block.block_end_handle, ends, "end"),
            ] {
                if is_own {
                    continue;
                }
                if let Some((handle, record)) = find(marker) {
                    let holder = format!("the {which} of block '{}'", block.name);
                    return Some((handle, record, holder));
                }
            }
        }
        None
    }

    /// Get the next handle value (without allocating)
    pub fn next_handle(&self) -> u64 {
        self.next_handle
    }

    fn entity_history_handle(&self, handle: Handle) -> Option<Handle> {
        match self.get_entity(handle)? {
            EntityType::Solid3D(value) => value.history_handle,
            EntityType::Region(value) => value.history_handle,
            EntityType::Body(value) => value.history_handle,
            EntityType::Surface(value) => value.history_handle,
            _ => None,
        }
        .filter(|value| value.is_valid())
    }

    fn set_entity_history_handle(&mut self, handle: Handle, history: Option<Handle>) -> bool {
        match self.get_entity_mut(handle) {
            Some(EntityType::Solid3D(value)) => value.history_handle = history,
            Some(EntityType::Region(value)) => value.history_handle = history,
            Some(EntityType::Body(value)) => value.history_handle = history,
            Some(EntityType::Surface(value)) => value.history_handle = history,
            _ => return false,
        }
        true
    }

    pub fn solid_history_graph(&self, entity: Handle) -> Option<SolidHistoryGraph> {
        let root = self.entity_history_handle(entity)?;
        let ObjectType::DynamicBlock(root_object) = self.objects.get(&root)? else {
            return None;
        };
        if !matches!(root_object.data, DynamicBlockData::SolidHistory(_)) {
            return None;
        }
        let mut nodes = self
            .objects
            .iter()
            .filter_map(|(handle, object)| match object {
                ObjectType::DynamicBlock(value)
                    if matches!(value.data, DynamicBlockData::SolidHistoryNode(_))
                        && self.owner_chain_reaches(value.owner, root) =>
                {
                    Some(*handle)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        nodes.sort_by_key(|handle| {
            let step = match self.objects.get(handle) {
                Some(ObjectType::DynamicBlock(value)) => match &value.data {
                    DynamicBlockData::SolidHistoryNode(operation) => operation
                        .base()
                        .map(|base| base.step_id)
                        .unwrap_or(i32::MAX),
                    _ => i32::MAX,
                },
                _ => i32::MAX,
            };
            (step, handle.value())
        });
        let evaluation_graph = self.solid_history_evaluation_graph(root);
        Some(SolidHistoryGraph {
            root,
            nodes,
            evaluation_graph,
        })
    }

    fn solid_history_evaluation_graph(&self, root: Handle) -> Option<Handle> {
        let ObjectType::DynamicBlock(root_object) = self.objects.get(&root)? else {
            return None;
        };
        let DynamicBlockData::SolidHistory(history) = &root_object.data else {
            return None;
        };
        match self.objects.get(&history.owner) {
            Some(ObjectType::DynamicBlock(value))
                if matches!(value.data, DynamicBlockData::EvaluationGraph(_)) =>
            {
                Some(history.owner)
            }
            _ => None,
        }
    }

    fn solid_history_node_operation(&self, handle: Handle) -> Option<&SolidHistoryOperation> {
        match self.objects.get(&handle)? {
            ObjectType::DynamicBlock(value) => match &value.data {
                DynamicBlockData::SolidHistoryNode(operation) => Some(operation),
                _ => None,
            },
            _ => None,
        }
    }

    fn solid_history_active_node(&self, graph: &SolidHistoryGraph) -> Option<Handle> {
        let active = match self.objects.get(&graph.root)? {
            ObjectType::DynamicBlock(value) => match &value.data {
                DynamicBlockData::SolidHistory(history) => history.history_node_id,
                _ => return None,
            },
            _ => return None,
        };
        let mut matches = graph.nodes.iter().copied().filter(|handle| {
            self.solid_history_node_operation(*handle)
                .and_then(SolidHistoryOperation::base)
                .is_some_and(|base| solid_history_node_id(base) == active)
        });
        let node = matches.next()?;
        matches.next().is_none().then_some(node)
    }

    fn solid_history_graph_chain(&self, graph: &SolidHistoryGraph) -> Option<Vec<Handle>> {
        let ObjectType::DynamicBlock(object) = self.objects.get(&graph.evaluation_graph?)? else {
            return None;
        };
        let DynamicBlockData::EvaluationGraph(evaluation) = &object.data else {
            return None;
        };
        let active = self.solid_history_active_node(graph)?;
        let mut node = evaluation
            .nodes
            .iter()
            .find(|node| node.expression == active)?;
        let mut chain = Vec::new();
        loop {
            if chain.contains(&node.expression) {
                return None;
            }
            chain.push(node.expression);
            let first_in = node.node_data[0];
            if first_in < 0 {
                break;
            }
            let source = evaluation
                .edges
                .iter()
                .find(|edge| edge.id == first_in)?
                .source_node;
            node = evaluation.nodes.iter().find(|node| node.id == source)?;
        }
        chain.reverse();
        Some(chain)
    }

    pub(crate) fn ensure_solid_history_evaluation_graph(
        &mut self,
        entity: Handle,
    ) -> Option<SolidHistoryGraph> {
        let graph = self.solid_history_graph(entity)?;
        if graph.evaluation_graph.is_some() {
            return Some(graph);
        }
        let chain = self.solid_history_operations(entity)?;
        if chain.len() != graph.nodes.len() {
            return None;
        }
        let handles = chain
            .iter()
            .map(|operation| {
                let id = solid_history_node_id(operation.base()?);
                graph.nodes.iter().copied().find(|handle| {
                    self.solid_history_node_operation(*handle)
                        .and_then(SolidHistoryOperation::base)
                        .is_some_and(|base| solid_history_node_id(base) == id)
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let count = handles.len() as i32;
        let evaluation = self.allocate_handle();
        let mut nodes = Vec::with_capacity(handles.len());
        let mut edges = Vec::new();
        for (index, handle) in handles.iter().enumerate() {
            let id = index as i32;
            let incoming = if id > 0 { id - 1 } else { -1 };
            let outgoing = if id + 1 < count { id } else { -1 };
            nodes.push(BlockEvaluationNode {
                id,
                edge_flags: SOLID_HISTORY_NODE_FLAGS,
                next_id: id + 1,
                expression: *handle,
                node_data: [incoming, incoming, outgoing, outgoing],
                active_cycles: None,
            });
            if id + 1 < count {
                edges.push(Self::solid_history_edge(id, id, id + 1));
            }
            let ObjectType::DynamicBlock(value) = self.objects.get_mut(handle)? else {
                return None;
            };
            value.owner = evaluation;
            if let DynamicBlockData::SolidHistoryNode(operation) = &mut value.data {
                let base = operation.base_mut()?;
                base.eval.node_id = id + 1;
                base.eval.parent_id = SolidHistoryNodeBase::ROOT_PARENT;
            }
        }
        self.insert_solid_history_evaluation_graph(
            evaluation,
            graph.root,
            BlockEvaluationGraph {
                first_node_id: count,
                first_node_id_copy: count,
                nodes,
                edges,
            },
        );
        if let Some(ObjectType::DynamicBlock(value)) = self.objects.get_mut(&graph.root) {
            if let DynamicBlockData::SolidHistory(history) = &mut value.data {
                history.owner = evaluation;
                history.history_node_id = count;
            }
        }
        self.solid_history_graph(entity)
    }

    pub(crate) fn legacy_solid_history_entities(&self) -> Vec<Handle> {
        self.entities()
            .map(|entity| entity.common().handle)
            .filter(|handle| {
                self.entity_history_handle(*handle).is_some_and(|root| {
                    matches!(self.objects.get(&root), Some(ObjectType::DynamicBlock(value))
                        if matches!(value.data, DynamicBlockData::SolidHistory(_)))
                        && self.solid_history_evaluation_graph(root).is_none()
                })
            })
            .collect()
    }

    fn solid_history_edge(id: i32, source: i32, destination: i32) -> BlockEvaluationEdge {
        BlockEvaluationEdge {
            id,
            next_id: 0,
            incoming_edge: 1,
            source_node: source,
            destination_node: destination,
            outgoing_edges: [-1; 5],
        }
    }

    fn insert_solid_history_evaluation_graph(
        &mut self,
        handle: Handle,
        root: Handle,
        graph: BlockEvaluationGraph,
    ) {
        if !self.classes.contains("ACAD_EVALUATION_GRAPH") {
            self.classes.add_or_update(crate::classes::DxfClass::new(
                "ACAD_EVALUATION_GRAPH",
                "AcDbEvalGraph",
            ));
        }
        let mut object = DynamicBlockObject::new("ACAD_EVALUATION_GRAPH", "AcDbEvalGraph");
        object.handle = handle;
        object.owner = root;
        object.data = DynamicBlockData::EvaluationGraph(graph);
        self.objects
            .insert(handle, ObjectType::DynamicBlock(object));
    }

    pub fn solid_history_operation(&self, entity: Handle) -> Option<&SolidHistoryOperation> {
        let graph = self.solid_history_graph(entity)?;
        let history_node_id = match self.objects.get(&graph.root)? {
            ObjectType::DynamicBlock(value) => match &value.data {
                DynamicBlockData::SolidHistory(history) => history.history_node_id,
                _ => return None,
            },
            _ => return None,
        };
        graph
            .nodes
            .iter()
            .filter_map(|handle| match self.objects.get(handle) {
                Some(ObjectType::DynamicBlock(value)) => match &value.data {
                    DynamicBlockData::SolidHistoryNode(operation) => Some(operation),
                    _ => None,
                },
                _ => None,
            })
            .find(|operation| {
                operation.base().is_some_and(|base| {
                    if base.eval.node_id > 0 {
                        base.eval.node_id == history_node_id
                    } else {
                        base.step_id == history_node_id
                    }
                })
            })
            .or_else(|| {
                let handle = graph.nodes.last()?;
                match self.objects.get(handle) {
                    Some(ObjectType::DynamicBlock(value)) => match &value.data {
                        DynamicBlockData::SolidHistoryNode(operation) => Some(operation),
                        _ => None,
                    },
                    _ => None,
                }
            })
    }

    /// Return the active solid-history chain in root-to-active order.
    ///
    /// Parent evaluation ids, rather than step ordering, determine the chain.
    /// Missing, cyclic, or ambiguous links make the graph unusable.
    pub fn solid_history_operations(&self, entity: Handle) -> Option<Vec<SolidHistoryOperation>> {
        let graph = self.solid_history_graph(entity)?;
        if graph.evaluation_graph.is_some() {
            return self
                .solid_history_graph_chain(&graph)?
                .into_iter()
                .map(|handle| self.solid_history_node_operation(handle).cloned())
                .collect();
        }
        let active_step = match self.objects.get(&graph.root)? {
            ObjectType::DynamicBlock(value) => match &value.data {
                DynamicBlockData::SolidHistory(history) => history.history_node_id,
                _ => return None,
            },
            _ => return None,
        };
        let operations = graph
            .nodes
            .iter()
            .filter_map(|handle| match self.objects.get(handle) {
                Some(ObjectType::DynamicBlock(value)) => match &value.data {
                    DynamicBlockData::SolidHistoryNode(operation) => Some(operation),
                    _ => None,
                },
                _ => None,
            })
            .collect::<Vec<_>>();
        let mut active_matches = operations.iter().copied().filter(|operation| {
            operation.base().is_some_and(|base| {
                if base.eval.node_id > 0 {
                    base.eval.node_id == active_step
                } else {
                    base.step_id == active_step
                }
            })
        });
        let mut current = active_matches.next()?;
        if active_matches.next().is_some() {
            return None;
        }

        let mut reversed = Vec::new();
        let mut visited = Vec::new();
        loop {
            let base = current.base()?;
            let node_id = if base.eval.node_id > 0 {
                base.eval.node_id
            } else {
                base.step_id
            };
            let parent_id = base.eval.parent_id;
            if node_id <= 0 || visited.contains(&node_id) {
                return None;
            }
            visited.push(node_id);
            reversed.push((*current).clone());
            if parent_id <= 0 {
                break;
            }
            let mut parent_matches = operations.iter().copied().filter(|operation| {
                operation.base().is_some_and(|candidate| {
                    let node_id = if candidate.eval.node_id > 0 {
                        candidate.eval.node_id
                    } else {
                        candidate.step_id
                    };
                    node_id == parent_id
                })
            });
            current = parent_matches.next()?;
            if parent_matches.next().is_some() {
                return None;
            }
        }
        reversed.reverse();
        Some(reversed)
    }

    /// The active history as it evaluates, operands under the operation that
    /// combines them. A boolean step has both solids it joined as operands.
    pub fn solid_history_tree(&self, entity: Handle) -> Option<SolidHistoryTree> {
        let graph = self.solid_history_graph(entity)?;
        let evaluation =
            graph
                .evaluation_graph
                .and_then(|handle| match self.objects.get(&handle) {
                    Some(ObjectType::DynamicBlock(value)) => match &value.data {
                        DynamicBlockData::EvaluationGraph(evaluation) => Some(evaluation),
                        _ => None,
                    },
                    _ => None,
                });
        let Some(evaluation) = evaluation else {
            // A parent-linked history is a chain: each step over the last.
            let mut chain = self.solid_history_operations(entity)?.into_iter();
            let mut tree = SolidHistoryTree {
                operation: chain.next()?,
                operands: Vec::new(),
            };
            for operation in chain {
                tree = SolidHistoryTree {
                    operation,
                    operands: vec![tree],
                };
            }
            return Some(tree);
        };
        let active = self.solid_history_active_node(&graph)?;
        let index = evaluation
            .nodes
            .iter()
            .position(|node| node.expression == active)?;
        self.solid_history_subtree(evaluation, index, &mut Vec::new())
    }

    /// The node at `index` over the sources of its incoming edges, which run
    /// from the node's first incoming edge through each edge's next one.
    fn solid_history_subtree(
        &self,
        evaluation: &BlockEvaluationGraph,
        index: usize,
        path: &mut Vec<usize>,
    ) -> Option<SolidHistoryTree> {
        if path.contains(&index) {
            return None;
        }
        path.push(index);
        let node = evaluation.nodes.get(index)?;
        let mut operands = Vec::new();
        let mut edge_id = node.node_data[0];
        while edge_id >= 0 {
            if operands.len() > evaluation.edges.len() {
                return None;
            }
            let edge = evaluation.edges.iter().find(|edge| edge.id == edge_id)?;
            let source = evaluation
                .nodes
                .iter()
                .position(|node| node.id == edge.source_node)?;
            operands.push(self.solid_history_subtree(evaluation, source, path)?);
            edge_id = edge.outgoing_edges[1];
        }
        path.pop();
        let operation = self.solid_history_node_operation(node.expression)?.clone();
        // The boolean names its first operand; edge order is only a fallback.
        if let SolidHistoryOperation::Boolean(value) = &operation {
            if operands.len() == 2
                && operands[1]
                    .operation
                    .base()
                    .is_some_and(|base| base.node_id() == value.first_operand)
            {
                operands.swap(0, 1);
            }
        }
        Some(SolidHistoryTree {
            operation,
            operands,
        })
    }

    /// Join `tool`'s history into `target`'s under a boolean step whose first
    /// operand is `target`'s result and second `tool`'s; the boolean becomes
    /// `target`'s active result and `tool` is left without a history.
    ///
    /// `operation` is a [`SolidHistoryBoolean`] code. The tool's nodes keep
    /// their handles and move to the target's evaluation graph, renumbered
    /// past the target's own.
    pub fn merge_solid_history_boolean(
        &mut self,
        target: Handle,
        tool: Handle,
        operation: u8,
    ) -> Option<SolidHistoryGraph> {
        if target == tool {
            return None;
        }
        let target_graph = self.ensure_solid_history_evaluation_graph(target)?;
        let tool_graph = self.ensure_solid_history_evaluation_graph(tool)?;
        let target_evaluation = target_graph.evaluation_graph?;
        let tool_evaluation = tool_graph.evaluation_graph?;
        let target_active = self.solid_history_active_node(&target_graph)?;
        let tool_active = self.solid_history_active_node(&tool_graph)?;
        let evaluation_data = |document: &Self, handle: Handle| match document.objects.get(&handle)
        {
            Some(ObjectType::DynamicBlock(value)) => match &value.data {
                DynamicBlockData::EvaluationGraph(evaluation) => Some(evaluation.clone()),
                _ => None,
            },
            _ => None,
        };
        let mut merged = evaluation_data(self, target_evaluation)?;
        let tool_data = evaluation_data(self, tool_evaluation)?;
        // An active node is the latest result and so has no outgoing edge.
        let latest = |data: &BlockEvaluationGraph, expression: Handle| {
            data.nodes
                .iter()
                .find(|node| node.expression == expression)
                .is_some_and(|node| node.node_data[2] < 0)
        };
        if !latest(&merged, target_active) || !latest(&tool_data, tool_active) {
            return None;
        }

        let target_bases = target_graph
            .nodes
            .iter()
            .filter_map(|handle| self.solid_history_node_operation(*handle)?.base())
            .collect::<Vec<_>>();
        // One offset for node and step ids keeps a node whose two ids agree
        // in agreement: the history root names its active node by either.
        let offset = target_bases
            .iter()
            .flat_map(|base| [base.step_id.max(0), base.eval.node_id.max(0)])
            .max()?;
        let graph_offset = merged.nodes.iter().map(|node| node.id).max()? + 1;
        let edge_offset = merged
            .edges
            .iter()
            .map(|edge| edge.id)
            .max()
            .map_or(0, |id| id + 1);
        let shift = |value: i32, by: i32| if value >= 0 { value + by } else { value };

        for mut node in tool_data.nodes {
            node.id += graph_offset;
            node.next_id += graph_offset;
            node.node_data = node.node_data.map(|value| shift(value, edge_offset));
            merged.nodes.push(node);
        }
        for mut edge in tool_data.edges {
            edge.id += edge_offset;
            edge.source_node += graph_offset;
            edge.destination_node += graph_offset;
            edge.outgoing_edges = edge.outgoing_edges.map(|value| shift(value, edge_offset));
            merged.edges.push(edge);
        }
        let mut tool_active_id = None;
        let mut highest = offset;
        for handle in &tool_graph.nodes {
            let ObjectType::DynamicBlock(value) = self.objects.get_mut(handle)? else {
                return None;
            };
            value.owner = target_evaluation;
            let DynamicBlockData::SolidHistoryNode(node) = &mut value.data else {
                return None;
            };
            if let SolidHistoryOperation::Boolean(value) = node {
                value.first_operand = shift(value.first_operand, offset);
                value.second_operand = shift(value.second_operand, offset);
            }
            let base = node.base_mut()?;
            if base.eval.node_id > 0 {
                base.eval.node_id += offset;
            }
            if base.step_id > 0 {
                base.step_id += offset;
            }
            highest = highest.max(base.step_id).max(base.eval.node_id);
            if *handle == tool_active {
                tool_active_id = Some(base.node_id());
            }
        }
        let target_active_id = self
            .solid_history_node_operation(target_active)?
            .base()?
            .node_id();

        let id = merged.nodes.iter().map(|node| node.id).max()? + 1;
        let first_edge = merged
            .edges
            .iter()
            .map(|edge| edge.id)
            .max()
            .map_or(0, |id| id + 1);
        let second_edge = first_edge + 1;
        for (expression, edge) in [(target_active, first_edge), (tool_active, second_edge)] {
            let node = merged
                .nodes
                .iter_mut()
                .find(|node| node.expression == expression)?;
            node.node_data[2] = edge;
            node.node_data[3] = edge;
            let source = node.id;
            let mut link = Self::solid_history_edge(edge, source, id);
            if edge == first_edge {
                link.outgoing_edges[1] = second_edge;
            } else {
                link.outgoing_edges[0] = first_edge;
            }
            merged.edges.push(link);
        }
        let boolean = self.allocate_handle();
        merged.nodes.push(BlockEvaluationNode {
            id,
            edge_flags: SOLID_HISTORY_NODE_FLAGS,
            next_id: id + 1,
            expression: boolean,
            node_data: [first_edge, second_edge, -1, -1],
            active_cycles: None,
        });
        merged.first_node_id = id + 1;
        merged.first_node_id_copy = id + 1;

        let boolean_id = highest + 1;
        let base = SolidHistoryNodeBase::new(boolean_id);
        let step = SolidHistoryOperation::Boolean(Box::new(SolidHistoryBoolean {
            base,
            operation_major: 1,
            operation,
            first_operand: target_active_id,
            second_operand: tool_active_id?,
            ..SolidHistoryBoolean::default()
        }));
        let (dxf_name, cpp_class_name) = step.class_names()?;
        if !self.classes.contains(dxf_name) {
            self.classes
                .add_or_update(crate::classes::DxfClass::new(dxf_name, cpp_class_name));
        }
        let mut node_object = DynamicBlockObject::new(dxf_name, cpp_class_name);
        node_object.handle = boolean;
        node_object.owner = target_evaluation;
        node_object.data = DynamicBlockData::SolidHistoryNode(step);
        self.objects
            .insert(boolean, ObjectType::DynamicBlock(node_object));
        if let Some(ObjectType::DynamicBlock(value)) = self.objects.get_mut(&target_evaluation) {
            value.data = DynamicBlockData::EvaluationGraph(merged);
        }
        if let Some(ObjectType::DynamicBlock(value)) = self.objects.get_mut(&target_graph.root) {
            if let DynamicBlockData::SolidHistory(history) = &mut value.data {
                history.history_node_id = boolean_id;
            }
        }
        self.objects.remove(&tool_graph.root);
        self.objects.remove(&tool_evaluation);
        self.set_entity_history_handle(tool, None);
        self.solid_history_graph(target)
    }

    pub fn create_solid_history(
        &mut self,
        entity: Handle,
        mut operation: SolidHistoryOperation,
    ) -> Option<SolidHistoryGraph> {
        self.get_entity(entity)?;
        let (dxf_name, cpp_class_name) = operation.class_names()?;
        let base = operation.base_mut()?;
        if base.step_id <= 0 {
            base.step_id = 1;
        }
        // Node ids follow the evaluation graph: the first node is 1.
        base.eval.node_id = 1;
        base.eval.parent_id = SolidHistoryNodeBase::ROOT_PARENT;

        self.delete_solid_history(entity);
        let root = self.allocate_handle();
        let evaluation = self.allocate_handle();
        let node = self.allocate_handle();

        if !self.classes.contains("ACSH_HISTORY_CLASS") {
            self.classes.add_or_update(crate::classes::DxfClass::new(
                "ACSH_HISTORY_CLASS",
                "AcDbShHistory",
            ));
        }
        if !self.classes.contains(dxf_name) {
            self.classes
                .add_or_update(crate::classes::DxfClass::new(dxf_name, cpp_class_name));
        }

        let mut root_object = DynamicBlockObject::new("ACSH_HISTORY_CLASS", "AcDbShHistory");
        root_object.handle = root;
        root_object.owner = entity;
        root_object.data = DynamicBlockData::SolidHistory(SolidHistory {
            major: 1,
            owner: evaluation,
            history_node_id: 1,
            record_history: self.header.record_solid_history,
            ..SolidHistory::default()
        });

        let mut node_object = DynamicBlockObject::new(dxf_name, cpp_class_name);
        node_object.handle = node;
        node_object.owner = evaluation;
        node_object.data = DynamicBlockData::SolidHistoryNode(operation);
        self.objects
            .insert(root, ObjectType::DynamicBlock(root_object));
        self.insert_solid_history_evaluation_graph(
            evaluation,
            root,
            BlockEvaluationGraph {
                first_node_id: 1,
                first_node_id_copy: 1,
                nodes: vec![BlockEvaluationNode {
                    id: 0,
                    edge_flags: SOLID_HISTORY_NODE_FLAGS,
                    next_id: 1,
                    expression: node,
                    node_data: [-1; 4],
                    active_cycles: None,
                }],
                edges: Vec::new(),
            },
        );
        self.objects
            .insert(node, ObjectType::DynamicBlock(node_object));
        if !self.set_entity_history_handle(entity, Some(root)) {
            self.objects.remove(&root);
            self.objects.remove(&evaluation);
            self.objects.remove(&node);
            return None;
        }
        Some(SolidHistoryGraph {
            root,
            nodes: vec![node],
            evaluation_graph: Some(evaluation),
        })
    }

    /// Append a new operation to an entity's existing solid-history graph.
    ///
    /// The existing root and nodes remain intact. The appended operation is
    /// assigned a new step/evaluation id, linked to the active node, and made
    /// the graph's active operation.
    pub fn append_solid_history(
        &mut self,
        entity: Handle,
        mut operation: SolidHistoryOperation,
    ) -> Option<SolidHistoryGraph> {
        let (dxf_name, cpp_class_name) = operation.class_names()?;
        self.solid_history_operations(entity)?;
        let mut graph = self.ensure_solid_history_evaluation_graph(entity)?;
        let evaluation = graph.evaluation_graph?;
        let parent = self.solid_history_active_node(&graph)?;
        let bases = graph
            .nodes
            .iter()
            .filter_map(|handle| self.solid_history_node_operation(*handle)?.base())
            .collect::<Vec<_>>();
        let node_id = bases
            .iter()
            .map(|base| solid_history_node_id(base))
            .max()
            .unwrap_or(0)
            .checked_add(1)?;
        let step_id = bases
            .iter()
            .flat_map(|base| [base.step_id.max(0), base.eval.node_id.max(0)])
            .max()
            .unwrap_or(0)
            .checked_add(1)?;
        let base = operation.base_mut()?;
        base.step_id = step_id;
        base.eval.node_id = node_id;
        base.eval.parent_id = SolidHistoryNodeBase::ROOT_PARENT;

        let node = self.allocate_handle();
        let ObjectType::DynamicBlock(object) = self.objects.get_mut(&evaluation)? else {
            return None;
        };
        let DynamicBlockData::EvaluationGraph(evaluation_data) = &mut object.data else {
            return None;
        };
        let source = evaluation_data
            .nodes
            .iter()
            .position(|item| item.expression == parent)?;
        // The active node is the latest result and so has no outgoing edge.
        if evaluation_data.nodes[source].node_data[2] >= 0 {
            return None;
        }
        let id = evaluation_data.nodes.iter().map(|item| item.id).max()? + 1;
        let edge = evaluation_data
            .edges
            .iter()
            .map(|item| item.id)
            .max()
            .map_or(0, |value| value + 1);
        let source_id = evaluation_data.nodes[source].id;
        evaluation_data.nodes[source].node_data[2] = edge;
        evaluation_data.nodes[source].node_data[3] = edge;
        evaluation_data.nodes.push(BlockEvaluationNode {
            id,
            edge_flags: SOLID_HISTORY_NODE_FLAGS,
            next_id: id + 1,
            expression: node,
            node_data: [edge, edge, -1, -1],
            active_cycles: None,
        });
        evaluation_data
            .edges
            .push(Self::solid_history_edge(edge, source_id, id));
        evaluation_data.first_node_id = id + 1;
        evaluation_data.first_node_id_copy = id + 1;

        if !self.classes.contains(dxf_name) {
            self.classes
                .add_or_update(crate::classes::DxfClass::new(dxf_name, cpp_class_name));
        }
        let mut node_object = DynamicBlockObject::new(dxf_name, cpp_class_name);
        node_object.handle = node;
        node_object.owner = evaluation;
        node_object.data = DynamicBlockData::SolidHistoryNode(operation);
        self.objects
            .insert(node, ObjectType::DynamicBlock(node_object));
        if let Some(ObjectType::DynamicBlock(value)) = self.objects.get_mut(&graph.root) {
            if let DynamicBlockData::SolidHistory(history) = &mut value.data {
                history.history_node_id = node_id;
            }
        }
        graph.nodes.push(node);
        Some(graph)
    }

    pub fn update_solid_history(
        &mut self,
        entity: Handle,
        mut operation: SolidHistoryOperation,
    ) -> Option<SolidHistoryOperation> {
        let (dxf_name, cpp_class_name) = operation.class_names()?;
        let graph = self.solid_history_graph(entity)?;
        let current_id = match self.objects.get(&graph.root)? {
            ObjectType::DynamicBlock(value) => match &value.data {
                DynamicBlockData::SolidHistory(history) => history.history_node_id,
                _ => return None,
            },
            _ => return None,
        };
        let node = graph
            .nodes
            .iter()
            .copied()
            .find(|handle| match self.objects.get(handle) {
                Some(ObjectType::DynamicBlock(value)) => match &value.data {
                    DynamicBlockData::SolidHistoryNode(current) => {
                        current.base().is_some_and(|base| {
                            if base.eval.node_id > 0 {
                                base.eval.node_id == current_id
                            } else {
                                base.step_id == current_id
                            }
                        })
                    }
                    _ => false,
                },
                _ => false,
            })
            .or_else(|| graph.nodes.last().copied())?;

        let old_step = match self.objects.get(&node)? {
            ObjectType::DynamicBlock(value) => match &value.data {
                DynamicBlockData::SolidHistoryNode(current) => current.base()?.step_id,
                _ => return None,
            },
            _ => return None,
        };
        let base = operation.base_mut()?;
        if base.step_id <= 0 {
            base.step_id = old_step;
        }
        if base.eval.node_id <= 0 {
            base.eval.node_id = base.step_id;
        }
        let step_id = base.step_id;

        if !self.classes.contains(dxf_name) {
            self.classes
                .add_or_update(crate::classes::DxfClass::new(dxf_name, cpp_class_name));
        }
        if let Some(ObjectType::DynamicBlock(value)) = self.objects.get_mut(&graph.root) {
            if let DynamicBlockData::SolidHistory(history) = &mut value.data {
                history.history_node_id = step_id;
            }
        }
        let ObjectType::DynamicBlock(value) = self.objects.get_mut(&node)? else {
            return None;
        };
        value.dxf_name = dxf_name.to_string();
        value.cpp_class_name = cpp_class_name.to_string();
        let DynamicBlockData::SolidHistoryNode(current) = &mut value.data else {
            return None;
        };
        Some(std::mem::replace(current, operation))
    }

    /// Replace one existing operation in the active history chain without
    /// changing which node is active.
    ///
    /// The operation's evaluation node id identifies the node to replace. Its
    /// step id is used for older histories that do not carry evaluation ids.
    pub fn update_solid_history_step(
        &mut self,
        entity: Handle,
        mut operation: SolidHistoryOperation,
    ) -> Option<SolidHistoryOperation> {
        let (dxf_name, cpp_class_name) = operation.class_names()?;
        let tree = self.solid_history_tree(entity)?;
        let graph = self.solid_history_graph(entity)?;
        let replacement_id = operation.base()?.node_id();
        if replacement_id <= 0 {
            return None;
        }
        tree.find(replacement_id)?;
        let mut node_matches = graph.nodes.iter().copied().filter(|handle| {
            let Some(ObjectType::DynamicBlock(value)) = self.objects.get(handle) else {
                return false;
            };
            let DynamicBlockData::SolidHistoryNode(current) = &value.data else {
                return false;
            };
            current.base().is_some_and(|base| {
                let node_id = if base.eval.node_id > 0 {
                    base.eval.node_id
                } else {
                    base.step_id
                };
                node_id == replacement_id
            })
        });
        let node = node_matches.next()?;
        if node_matches.next().is_some() {
            return None;
        }

        let current_base = match self.objects.get(&node)? {
            ObjectType::DynamicBlock(value) => match &value.data {
                DynamicBlockData::SolidHistoryNode(current) => current.base()?.clone(),
                _ => return None,
            },
            _ => return None,
        };
        let replacement_base = operation.base_mut()?;
        replacement_base.step_id = current_base.step_id;
        replacement_base.eval.node_id = current_base.eval.node_id;
        replacement_base.eval.parent_id = current_base.eval.parent_id;

        if !self.classes.contains(dxf_name) {
            self.classes
                .add_or_update(crate::classes::DxfClass::new(dxf_name, cpp_class_name));
        }
        let ObjectType::DynamicBlock(value) = self.objects.get_mut(&node)? else {
            return None;
        };
        value.dxf_name = dxf_name.to_string();
        value.cpp_class_name = cpp_class_name.to_string();
        let DynamicBlockData::SolidHistoryNode(current) = &mut value.data else {
            return None;
        };
        Some(std::mem::replace(current, operation))
    }

    pub fn copy_solid_history(
        &mut self,
        source: Handle,
        target: Handle,
    ) -> Option<SolidHistoryGraph> {
        if source == target {
            return self.solid_history_graph(source);
        }
        self.get_entity(target)?;
        let graph = self.solid_history_graph(source)?;
        let mut source_handles = Vec::with_capacity(graph.nodes.len() + 2);
        source_handles.push(graph.root);
        source_handles.extend(graph.evaluation_graph);
        source_handles.extend(graph.nodes.iter().copied());
        let source_objects = source_handles
            .iter()
            .map(|handle| Some((*handle, self.objects.get(handle)?.clone())))
            .collect::<Option<Vec<_>>>()?;

        if self.entity_history_handle(target) == Some(graph.root) {
            self.set_entity_history_handle(target, None);
        } else {
            self.delete_solid_history(target);
        }
        let mut remap = HashMap::new();
        for (handle, _) in &source_objects {
            remap.insert(*handle, self.allocate_handle());
        }
        let new_root = remap[&graph.root];
        let mut new_nodes = Vec::with_capacity(graph.nodes.len());
        for (old_handle, mut object) in source_objects {
            let new_handle = remap[&old_handle];
            let ObjectType::DynamicBlock(value) = &mut object else {
                return None;
            };
            value.handle = new_handle;
            if old_handle == graph.root {
                value.owner = target;
                // Without an evaluation graph (older releases of this crate)
                // the root's handle names the solid.
                if graph.evaluation_graph.is_none() {
                    if let DynamicBlockData::SolidHistory(history) = &mut value.data {
                        history.owner = target;
                    }
                }
            } else {
                value.owner = remap.get(&value.owner).copied().unwrap_or(value.owner);
                if Some(old_handle) != graph.evaluation_graph {
                    new_nodes.push(new_handle);
                }
            }
            value.visit_handles_mut(&mut |handle| {
                if let Some(mapped) = remap.get(handle) {
                    *handle = *mapped;
                }
            });
            self.objects.insert(new_handle, object);
            // Node XDATA (e.g. loft end-profile data) travels with the node.
            if let Some(eed) = self.eed_by_handle.get(&old_handle).cloned() {
                self.set_created_object_eed(new_handle, eed);
            }
            if let Some(xdata) = self.object_xdata.get(&old_handle).cloned() {
                self.object_xdata.insert(new_handle, xdata);
            }
        }
        let new_evaluation = graph.evaluation_graph.map(|handle| remap[&handle]);
        if !self.set_entity_history_handle(target, Some(new_root)) {
            self.objects.remove(&new_root);
            for handle in new_nodes.iter().chain(&new_evaluation) {
                self.objects.remove(handle);
            }
            return None;
        }
        Some(SolidHistoryGraph {
            root: new_root,
            nodes: new_nodes,
            evaluation_graph: new_evaluation,
        })
    }

    pub fn delete_solid_history(&mut self, entity: Handle) -> Vec<(Handle, ObjectType)> {
        let Some(root) = self.entity_history_handle(entity) else {
            return Vec::new();
        };
        let mut handles = self
            .objects
            .keys()
            .copied()
            .filter(|handle| self.owner_chain_reaches(*handle, root))
            .collect::<Vec<_>>();
        handles.sort_by_key(|handle| handle.value());
        let removed = handles
            .into_iter()
            .filter_map(|handle| self.objects.remove(&handle).map(|value| (handle, value)))
            .collect();
        self.set_entity_history_handle(entity, None);
        removed
    }

    /// Add an entity to the document (model space).
    ///
    /// The entity is stored in both the flat entity map (used by the DXF
    /// writer) and the *Model_Space block record (used by the DWG writer).
    ///
    /// An entity without a handle is given the next free one. The handles it
    /// brings, its own and those of the records it owns (attributes, corners,
    /// faces, the end marker), are kept and counted: the next free handle is
    /// then above all of them. In a document whose handles are all different
    /// and counted, no handle is given out twice. For any other document
    /// nothing is promised; [`audit`](Self::audit) reports such a one.
    ///
    /// # Errors
    ///
    /// The document is as it was, and the error names the handle, what brought
    /// it and what holds it, where
    /// - another entity, an object, a table or a record of one, or the
    ///   beginning or end of a block already holds the entity's own handle or
    ///   that of an attribute, of a corner or of a face. A block's own beginning
    ///   and end are added under the handles the block's record keeps for them.
    ///   Of the table of the viewports' headers ([`vx_table`](Self::vx_table))
    ///   the records count, but the handle of the table itself does not;
    /// - one of them holds the handle of an end marker or of a 2D polyline's
    ///   corner, and a reactor or an extension dictionary would be lost by it.
    ///   The DWG writer gives a part of any kind whose handle is taken another
    ///   one, and with a 2D polyline every corner and the end marker, and drops
    ///   what a renewed part refers to. If none of these refers to anything, the
    ///   entity is added. In the oldest format, AC1009, the end marker of a block
    ///   reference and of a polyface mesh keeps the taken handle all the same:
    ///   the file then has both records, under the one handle;
    /// - the entity brings a handle so high that no free one is left above it.
    ///
    /// A handle that only a record owned by another entity holds is not looked
    /// for. The writer then gives one of the two parts another handle, and that
    /// part loses its links, the reactors and the extension dictionary, without
    /// a word. It need not be the part that was added: attributes, the corners
    /// of 3D polylines and meshes and the faces claim their handles before end
    /// markers and 2D polylines do.
    pub fn add_entity(&mut self, entity: EntityType) -> Result<Handle> {
        let owner = self.owner_or_space(entity.common());
        self.admit(&entity, owner)?;
        Ok(self.push_entity(entity))
    }

    /// The owner of an entity to be added: the one it names, else model space,
    /// or paper space when it carries the paper-space flag (R12 code 67 →
    /// entity_mode 1). Without the paper-space branch, R12 paper-space entities
    /// (layout viewports, etc.) fall into model space.
    fn owner_or_space(&self, common: &EntityCommon) -> Handle {
        let paper_space = self.header.paper_space_block_handle;
        if !common.owner_handle.is_null() {
            common.owner_handle
        } else if common.entity_mode == Some(1) && !paper_space.is_null() {
            paper_space
        } else {
            self.header.model_space_block_handle
        }
    }

    /// [`add_entity`](Self::add_entity) as the readers and the library's own
    /// makers of entities add: nothing is refused, and of the handles the
    /// entity brings its own alone is counted.
    pub(crate) fn push_entity(&mut self, mut entity: EntityType) -> Handle {
        entity.common_mut().release_empty_extras();
        forget_read_form(&mut entity);
        entity.common_mut().raw_record = None; // (re)placed in the document: owner/handle may differ from the source bytes
        entity.common_mut().read_as = ReadAs::default();
                                               // Allocate a handle if the entity doesn't have one
        let handle = if entity.common().handle.is_null() {
            let h = self.allocate_handle();
            entity.as_entity_mut().set_handle(h);
            h
        } else {
            let h = entity.common().handle;
            // Ensure the handle counter stays above this handle so
            // future allocations (e.g., vertex sub-entities) don't
            // collide with it.
            if h.value() >= self.next_handle {
                self.next_handle = h.value() + 1;
                self.header.handle_seed = self.header.handle_seed.max(self.next_handle);
            }
            h
        };
        self.record_entity_before(handle, None);
        self.forget_solid_point(handle);
        self.forget_second_points(&entity);
        self.dwg_read_notes.forget_before(&entity, &self.entities);
        self.forget_stored_loft(handle);

        let owner = self.owner_or_space(entity.common());
        entity.common_mut().owner_handle = owner;

        // AttributeEntity is a sub-entity owned by INSERT, not a direct
        // block-record child.  Never add it to entity_handles.
        // Block/BlockEnd are structural markers with separate handle fields.
        let is_excluded = matches!(
            &entity,
            EntityType::AttributeEntity(_) | EntityType::Block(_) | EntityType::BlockEnd(_)
        );

        // Route entity handle to the correct block record based on owner handle.
        let mut added_to_block = false;
        if !is_excluded && !owner.is_null() {
            if let Some(br) = self.block_record_owning(owner) {
                br.entity_handles.push(handle);
                added_to_block = true;
            }
        }
        // Fallback: add to *Model_Space if owner didn't match any block record
        if !is_excluded && !added_to_block {
            if let Some(ms) = self.block_records.get_mut("*Model_Space") {
                ms.entity_handles.push(handle);
                // Fix the entity's owner so the writer can determine
                // entity_mode correctly (model-space = 2).
                entity.common_mut().owner_handle = ms.handle;
            }
        }

        // Store in the flat entity map (DXF writer reads from here)
        let idx = self.entities.len();
        self.entities.push(Arc::new(entity));
        self.entity_index.insert(handle, idx);
        handle
    }

    /// The block record with this handle, the one found last time first.
    fn block_record_owning(&mut self, owner: Handle) -> Option<&mut BlockRecord> {
        let last = self.last_owner.0;
        if self.block_records.at(last).is_none_or(|br| br.handle != owner) {
            self.last_owner.0 = self.block_records.iter().position(|br| br.handle == owner)?;
        }
        self.block_records.at_mut(self.last_owner.0)
    }

    /// Reserve room for at least `additional` more entities, so a run of
    /// [`add_entity`](Self::add_entity) calls does not grow the entity storage
    /// and the handle index step by step.
    ///
    /// Only capacity changes: the document, and what `add_entity` does with
    /// each entity afterwards, are the same as without the call.
    pub fn reserve_entities(&mut self, additional: usize) {
        self.reserve_loaded_entities(additional);
    }

    /// Reserve and append entities decoded by the DWG loader without routing
    /// each one through a linear block-record scan. The loader rebuilds block
    /// membership once after all owner handles are available.
    pub(crate) fn reserve_loaded_entities(&mut self, additional: usize) {
        self.entities.reserve(additional);
        self.entity_index.reserve(additional);
    }

    pub(crate) fn add_loaded_entity(&mut self, mut entity: EntityType) -> Handle {
        let handle = if entity.common().handle.is_null() {
            let handle = self.allocate_handle();
            entity.as_entity_mut().set_handle(handle);
            handle
        } else {
            let handle = entity.common().handle;
            if handle.value() >= self.next_handle {
                self.next_handle = handle.value() + 1;
                self.header.handle_seed = self.header.handle_seed.max(self.next_handle);
            }
            handle
        };
        let index = self.entities.len();
        self.entities.push(Arc::new(entity));
        self.entity_index.insert(handle, index);
        handle
    }

    pub(crate) fn add_loaded_entity_batch(&mut self, entities: &mut Vec<Arc<EntityType>>) {
        if entities.is_empty() {
            return;
        }

        let mut next_handle = self.next_handle.max(self.header.handle_seed);
        for entity in entities.iter_mut() {
            let handle = entity.common().handle;
            if handle.is_null() {
                let handle = Handle::new(next_handle);
                next_handle += 1;
                Arc::make_mut(entity).as_entity_mut().set_handle(handle);
            } else {
                next_handle = next_handle.max(handle.value() + 1);
            }
        }

        let base = self.entities.len();
        self.entities.append(entities);
        for (offset, entity) in self.entities[base..].iter().enumerate() {
            self.entity_index
                .insert(entity.common().handle, base + offset);
        }
        self.next_handle = next_handle;
        self.header.handle_seed = self.header.handle_seed.max(next_handle);
    }

    /// Get an entity by handle
    pub fn get_entity(&self, handle: Handle) -> Option<&EntityType> {
        self.entity_index
            .get(&handle)
            .map(|&idx| self.entities[idx].as_ref())
    }

    /// Get a shared entity image without cloning its geometry.
    ///
    /// History/transaction users can retain this `Arc` as a before/after image.
    /// A later [`get_entity_mut`](Self::get_entity_mut) call copy-on-writes only
    /// that entity, leaving the retained image unchanged.
    pub fn get_entity_arc(&self, handle: Handle) -> Option<Arc<EntityType>> {
        let idx = *self.entity_index.get(&handle)?;
        Some(Arc::clone(&self.entities[idx]))
    }

    /// Get a mutable entity by handle. Copies just this entity out of any shared
    /// Arc (`Arc::make_mut`), so an undo snapshot that shares it keeps the old
    /// value while the live doc gets a private, mutable copy.
    pub fn get_entity_mut(&mut self, handle: Handle) -> Option<&mut EntityType> {
        let idx = *self.entity_index.get(&handle)?;
        self.record_entity_before(handle, Some(Arc::clone(&self.entities[idx])));
        AsRead::release_drawn(&mut self.as_read, &self.entities[idx]);
        self.note_filled_in(idx);
        let entity = Arc::make_mut(&mut self.entities[idx]);
        entity.common_mut().raw_record = None; // may be modified: verbatim bytes no longer trustworthy
        Some(entity)
    }

    /// [`get_entity_mut`](Self::get_entity_mut) for the reader, which gives an
    /// entity what its record does not hold: that is no change of the record,
    /// and the entity keeps it.
    pub(crate) fn get_loaded_entity_mut(&mut self, handle: Handle) -> Option<&mut EntityType> {
        let idx = *self.entity_index.get(&handle)?;
        Some(Arc::make_mut(&mut self.entities[idx]))
    }

    /// Replace an existing entity with a shared image, preserving its storage
    /// slot and block-record membership.
    ///
    /// The image is meant to be one of the same entity of the same drawing, as
    /// an undo puts back, and nothing is taken away from it: an MTEXT keeps the
    /// form it was read in (`MText::dwg_frame_form`). Add an entity that comes
    /// from another drawing with [`add_entity`](Self::add_entity) or another of
    /// the ways of adding one, or set that field of a text to its default first.
    ///
    /// The handles the image brings are counted as
    /// [`add_entity`](Self::add_entity) counts them, but not held against those
    /// in use. `None`, with nothing changed, where the image has another handle
    /// than `handle`, no entity has that, or no free handle would be left above
    /// one the image brings.
    pub fn replace_entity_arc(
        &mut self,
        handle: Handle,
        entity: Arc<EntityType>,
    ) -> Option<Arc<EntityType>> {
        if entity.common().handle != handle || !self.entity_index.contains_key(&handle) {
            return None;
        }
        self.count_brought(&entity)?;
        self.replace_loaded_entity(handle, entity)
    }

    /// [`replace_entity_arc`](Self::replace_entity_arc) for the readers, with
    /// an image that has the handle `handle`: it counts no handle, and declines
    /// only where no entity has that one.
    pub(crate) fn replace_loaded_entity(
        &mut self,
        handle: Handle,
        entity: Arc<EntityType>,
    ) -> Option<Arc<EntityType>> {
        let idx = *self.entity_index.get(&handle)?;
        self.record_entity_before(handle, Some(Arc::clone(&self.entities[idx])));
        Some(std::mem::replace(&mut self.entities[idx], entity))
    }

    /// Restore an entity removed by [`remove_entity_arc`](Self::remove_entity_arc)
    /// without adding its handle to a block record again.
    ///
    /// Removal deliberately leaves the original block-record membership in
    /// place. Re-linking through `add_entity` would duplicate that handle and
    /// would require an O(all block members) cleanup pass. This method restores
    /// only the flat entity storage/index and therefore keeps the exact existing
    /// owner membership.
    ///
    /// The image is meant to be one of the same entity of the same drawing, as
    /// an undo puts back, and nothing is taken away from it: an MTEXT keeps the
    /// form it was read in (`MText::dwg_frame_form`). Add an entity that comes
    /// from another drawing with [`add_entity`](Self::add_entity) or another of
    /// the ways of adding one, or set that field of a text to its default first.
    ///
    /// The handles the entity brings are counted as
    /// [`add_entity`](Self::add_entity) counts them. `None`, with nothing
    /// changed, where it has no handle, another entity has the same, or no free
    /// handle would be left above one it brings.
    pub fn restore_entity_arc(&mut self, entity: Arc<EntityType>) -> Option<Handle> {
        let handle = entity.common().handle;
        if handle.is_null() || self.entity_index.contains_key(&handle) {
            return None;
        }
        self.count_brought(&entity)?;
        self.record_entity_before(handle, None);
        let idx = self.entities.len();
        self.entities.push(entity);
        self.entity_index.insert(handle, idx);
        Some(handle)
    }

    /// Explode an entity into simpler primitives, allocating valid handles.
    ///
    /// Each resulting entity receives a unique handle from the document's
    /// handle allocator and inherits the original entity's owner handle.
    /// The caller can then add the returned entities to the document via
    /// [`add_entity`](Self::add_entity) or use them directly.
    ///
    /// Returns an empty `Vec` for atomic entities that cannot be decomposed.
    pub fn explode_entity(&mut self, entity: &EntityType) -> Vec<EntityType> {
        // The document-aware INSERT path already allocates fresh identities and
        // remaps extension dictionaries. Do not run its results through the
        // generic handle allocator below, or dictionary owners would point at
        // the pre-remap handle.
        if let EntityType::Insert(insert) = entity {
            return self.explode_insert_with_context(insert);
        }
        // A dimension draws its block; exploding it gives that block's
        // contents, as a reference to the block would. Without one the
        // geometry is rebuilt from the dimension and its style below.
        if let EntityType::Dimension(dimension) = entity {
            let base = dimension.base();
            let has_block = self
                .block_records
                .get(&base.block_name)
                .is_some_and(|record| !record.entity_handles.is_empty());
            if has_block {
                let mut insert =
                    crate::entities::Insert::new(&base.block_name, base.insertion_point);
                insert.common = base.common.clone();
                insert.common.handle = Handle::NULL;
                let parts = self.explode_insert_with_context(&insert);
                if !parts.is_empty() {
                    return parts;
                }
            }
        }
        let mut parts = match entity {
            EntityType::MLine(mline) => self.explode_mline_with_context(mline),
            EntityType::MultiLeader(leader) => self.explode_multileader_with_context(leader),
            // An angle's arc and arrows are those of the block it would
            // draw, when that can be built as ACAD builds it.
            EntityType::Dimension(dimension) => match matches!(
                dimension.as_ref(),
                Dimension::Angular2Ln(_) | Dimension::Angular3Pt(_)
            )
            .then(|| self.dimension_block_parts(dimension, &mut |_| None))
            {
                Some(Ok(parts)) => parts,
                _ => {
                    let base = dimension.base();
                    let style = self
                        .dim_styles
                        .get(&base.style_name)
                        .map(|style| self.dim_style_in_effect(style, &base.common.extended_data));
                    let mut parts =
                        crate::entities::modification::explode::explode_dimension_with_style(
                            dimension,
                            style.as_ref(),
                        );
                    self.name_linetypes(&mut parts, Some(&base.common));
                    parts
                }
            },
            // The hook line is one arrow of the leader's dimension style.
            EntityType::Leader(leader) => {
                use crate::entities::modification::explode as ex;
                let style = self.dim_styles.get(&leader.dimension_style);
                ex::explode_leader_hooked(leader, ex::leader_hook_size(leader, style))
            }
            _ => entity.explode(),
        };
        let owner = entity.common().owner_handle;
        for part in &mut parts {
            let h = self.allocate_handle();
            part.as_entity_mut().set_handle(h);
            if !owner.is_null() && part.common().owner_handle.is_null() {
                part.common_mut().owner_handle = owner;
            }
            if let EntityType::Insert(insert) = part {
                for attribute in &mut insert.attributes {
                    attribute.common.handle = self.allocate_handle();
                    attribute.common.owner_handle = h;
                }
            }
        }
        parts
    }

    /// Add an entity to the default paper space (`*Paper_Space` / "Layout1").
    ///
    /// This sets the entity's owner to the `*Paper_Space` block record and
    /// stores it there.  Viewports must be placed in paper space to be
    /// visible in a layout.
    ///
    /// For documents with multiple layouts, use
    /// [`add_entity_to_layout`](Self::add_entity_to_layout) instead.
    ///
    /// Handles are counted, and an entity refused, as by
    /// [`add_entity`](Self::add_entity).
    pub fn add_paper_space_entity(&mut self, entity: EntityType) -> Result<Handle> {
        self.add_entity_to_block(entity, "*Paper_Space")
    }

    /// Add an entity to a named layout.
    ///
    /// Looks up the [`Layout`](crate::objects::Layout) object by name (e.g.
    /// `"Layout1"`, `"Layout2"`) and adds the entity to the layout's
    /// backing block record.  Returns an error if the layout is not found, or
    /// where [`add_entity`](Self::add_entity) refuses an entity for a handle it
    /// brings.
    ///
    /// # Example
    /// ```ignore
    /// use acadrust::entities::{Viewport, EntityType};
    ///
    /// let vp = Viewport::new();
    /// document.add_entity_to_layout(EntityType::Viewport(vp), "Layout1")?;
    /// ```
    pub fn add_entity_to_layout(
        &mut self,
        mut entity: EntityType,
        layout_name: &str,
    ) -> Result<Handle> {
        if let EntityType::Viewport(viewport) = &mut entity {
            if viewport.id > 1 && viewport.frozen_layers.is_empty() {
                viewport.frozen_layers = self
                    .layers
                    .iter()
                    .filter(|layer| layer.flags.frozen_in_new_viewport)
                    .map(|layer| layer.handle)
                    .collect();
            }
        }
        // Find the Layout object by name to get its block_record handle
        let block_handle = self
            .objects
            .values()
            .find_map(|obj| match obj {
                ObjectType::Layout(layout) if layout.name == layout_name => {
                    Some(layout.block_record)
                }
                _ => None,
            })
            .ok_or_else(|| {
                crate::error::DxfError::Custom(format!("Layout '{}' not found", layout_name))
            })?;

        // Find the block record name for this handle
        let block_name = self
            .block_records
            .iter()
            .find(|br| br.handle == block_handle)
            .map(|br| br.name().to_string())
            .ok_or_else(|| {
                crate::error::DxfError::Custom(format!(
                    "Block record for layout '{}' not found",
                    layout_name
                ))
            })?;

        let is_viewport = matches!(&entity, EntityType::Viewport(_));
        let handle = self.add_entity_to_block(entity, &block_name)?;
        if is_viewport {
            if let Some(ObjectType::Layout(layout)) = self.objects.values_mut().find(|object| {
                matches!(
                    object,
                    ObjectType::Layout(layout)
                        if layout.name == layout_name
                )
            }) {
                if !layout.viewports.contains(&handle) {
                    layout.viewports.push(handle);
                }
                if layout.viewport.is_null() {
                    layout.viewport = handle;
                }
            }
        }
        Ok(handle)
    }

    /// Add an entity to a named block record.
    ///
    /// Sets the entity's owner handle and routes it to the specified block
    /// record.  Used internally by
    /// [`add_paper_space_entity`](Self::add_paper_space_entity) and
    /// [`add_entity_to_layout`](Self::add_entity_to_layout).
    fn add_entity_to_block(&mut self, mut entity: EntityType, block_name: &str) -> Result<Handle> {
        // The target block record is the owner
        let owner = self
            .block_records
            .get(block_name)
            .map_or(entity.common().owner_handle, |br| br.handle);
        self.admit(&entity, owner)?;
        forget_read_form(&mut entity);
        entity.common_mut().raw_record = None;
        entity.common_mut().read_as = ReadAs::default();
        entity.common_mut().owner_handle = owner;
        // Allocate a handle if the entity doesn't have one
        let handle = if entity.common().handle.is_null() {
            let h = self.allocate_handle();
            entity.as_entity_mut().set_handle(h);
            h
        } else {
            entity.common().handle
        };
        self.record_entity_before(handle, None);
        self.forget_solid_point(handle);
        self.forget_second_points(&entity);
        self.dwg_read_notes.forget_before(&entity, &self.entities);
        self.forget_stored_loft(handle);

        // Route entity handle to the block record
        let mut added_to_block = false;
        if !owner.is_null() {
            for br in self.block_records.iter_mut() {
                if br.handle == owner {
                    br.entity_handles.push(handle);
                    added_to_block = true;
                    break;
                }
            }
        }
        if !added_to_block {
            if let Some(target) = self.block_records.get_mut(block_name) {
                target.entity_handles.push(handle);
            }
        }

        // Store in the flat entity map
        let idx = self.entities.len();
        self.entities.push(Arc::new(entity));
        self.entity_index.insert(handle, idx);
        Ok(handle)
    }

    /// Remove an entity by handle while retaining its shared allocation.
    ///
    /// The owner block record intentionally keeps the handle so an undo can
    /// restore the flat entity storage with [`restore_entity_arc`](Self::restore_entity_arc)
    /// without scanning or rewriting large block membership lists.
    pub fn remove_entity_arc(&mut self, handle: Handle) -> Option<Arc<EntityType>> {
        let idx = *self.entity_index.get(&handle)?;
        self.record_entity_before(handle, Some(Arc::clone(&self.entities[idx])));
        self.entity_index.remove(&handle);
        let entity = self.entities.swap_remove(idx);
        // If the swap moved an element, update its index
        if idx < self.entities.len() {
            let moved_handle = self.entities[idx].common().handle;
            self.entity_index.insert(moved_handle, idx);
        }
        Some(entity)
    }

    /// Remove an entity by handle, and take it off its block record's
    /// `entity_handles`; a viewport also off its layout's `viewports`.
    ///
    /// The result is not for [`restore_entity_arc`](Self::restore_entity_arc),
    /// which expects the listing to be still there; use
    /// [`remove_entity_arc`](Self::remove_entity_arc) for that.
    ///
    /// Arch entities anchored to this one (a door, window, opening, or
    /// window corner on a wall) are removed with it, along with the anchor and
    /// associative objects they own.
    ///
    /// Each call looks through every object of the drawing for the ones the
    /// entity owns. To remove many entities, use
    /// [`remove_entities`](Self::remove_entities), which looks once.
    pub fn remove_entity(&mut self, handle: Handle) -> Option<EntityType> {
        self.remove_entities([handle]).pop()
    }

    /// Remove several entities: the same result as
    /// [`remove_entity`](Self::remove_entity) for each handle, searching the
    /// drawing's objects once for all of them.
    ///
    /// Returns the named entities that were removed, in the order named.
    /// Handles with no entity are skipped, and a handle named twice is
    /// returned once. Arch entities removed because their host was named are
    /// not returned unless they were named too.
    pub fn remove_entities(
        &mut self,
        handles: impl IntoIterator<Item = Handle>,
    ) -> Vec<EntityType> {
        let mut named = Vec::new();
        let mut wanted = HashSet::new();
        let mut doomed = Vec::new();
        let mut seen = HashSet::new();
        for handle in handles {
            if self.get_entity(handle).is_none() {
                continue;
            }
            if wanted.insert(handle) {
                named.push(handle);
            }
            let mut queue = vec![handle];
            while let Some(handle) = queue.pop() {
                if !seen.insert(handle) {
                    continue;
                }
                #[cfg(feature = "aec")]
                if crate::classes::aec::is_aec_entity(self, handle) {
                    queue.extend(crate::classes::aec::entities_anchored_to(self, handle));
                }
                doomed.push(handle);
            }
        }
        if doomed.is_empty() {
            return Vec::new();
        }
        // Sorted rather than hashed: every step of every object's owner chain is
        // looked up here, and for a single entity this is one comparison.
        let mut roots = doomed.clone();
        roots.sort_unstable();
        let is_root = |owner: Handle| roots.binary_search(&owner).is_ok();
        let has_requests = !self.as_read.asked_reactors.is_empty();
        let mut gone = HashSet::new();
        for owned in objects_owned_by(self, is_root) {
            self.objects.remove(&owned);
            self.reactors_by_handle.remove(&owned);
            if self.as_read.image_reactors.contains_key(&owned) {
                Arc::make_mut(&mut self.as_read).image_reactors.remove(&owned);
            }
            if has_requests {
                gone.insert(owned);
            }
            self.dwg_read_notes.forget_object(owned);
        }
        let mut listed = Vec::with_capacity(doomed.len());
        let mut removed = HashMap::new();
        let mut viewports = Vec::new();
        for handle in doomed {
            let Some(entity) = self.remove_entity_arc(handle) else {
                continue;
            };
            self.forget_solid_point(handle);
            self.forget_stored_loft(handle);
            AsRead::release_drawn(&mut self.as_read, &entity);
            let entity = Arc::try_unwrap(entity).unwrap_or_else(|arc| (*arc).clone());
            if has_requests {
                gone.insert(handle);
                for_each_owned_handle(&entity, |part, _| {
                    gone.insert(part);
                });
            }
            // One read from AC1009 does not say where it is from.
            self.forget_second_points(&entity);
            // Of a new one nothing is kept: what is there under its handles is
            // of the record that was read, which can come back.
            if self.is_from_reading(entity.common()) {
                self.forget_stated_forms(&entity);
                self.forget_store_marks(&entity, entity.common().owner_handle);
            }
            listed.push((handle, entity.common().owner_handle));
            if matches!(entity, EntityType::Viewport(_)) {
                viewports.push(handle);
            }
            if wanted.contains(&handle) {
                removed.insert(handle, entity);
            }
        }
        self.forget_requests(&gone);
        self.unlist_entities(&listed);
        self.unlist_viewports(&viewports);
        named
            .iter()
            .filter_map(|handle| removed.remove(handle))
            .collect()
    }

    /// Take removed viewports off the layouts that list them. A layout whose
    /// active viewport was one of them gets its first one, the sheet's.
    fn unlist_viewports(&mut self, removed: &[Handle]) {
        if removed.is_empty() {
            return;
        }
        #[expect(clippy::iter_over_hash_type, reason = "each layout is changed on its own")]
        for object in self.objects.values_mut() {
            let ObjectType::Layout(layout) = object else {
                continue;
            };
            layout.viewports.retain(|handle| !removed.contains(handle));
            if removed.contains(&layout.viewport) {
                layout.viewport = layout.viewports.first().copied().unwrap_or(Handle::NULL);
            }
        }
    }

    /// Take `handle` off the block record that lists it. The owner is tried
    /// first; the other records only if it does not list the handle. Searching
    /// from the end keeps erasing recently added entities cheap.
    fn unlist_entity(&mut self, handle: Handle, owner: Handle) {
        let unlist = |record: &mut BlockRecord| {
            let members = &mut record.entity_handles;
            let index = members.iter().rposition(|member| *member == handle);
            index.map(|index| members.remove(index)).is_some()
        };
        let in_owner = self
            .block_records
            .iter_mut()
            .find(|record| record.handle == owner)
            .is_some_and(unlist);
        if !in_owner {
            self.block_records.iter_mut().any(unlist);
        }
    }

    /// [`unlist_entity`](Self::unlist_entity) for many `(handle, owner)`
    /// pairs, going through each owning block record once.
    fn unlist_entities(&mut self, removed: &[(Handle, Handle)]) {
        if let [(handle, owner)] = *removed {
            return self.unlist_entity(handle, owner);
        }
        let mut waiting: HashMap<Handle, Handle> = removed.iter().copied().collect();
        let owners: HashSet<Handle> = removed.iter().map(|(_, owner)| *owner).collect();
        for record in self.block_records.iter_mut() {
            if !owners.contains(&record.handle) {
                continue;
            }
            // From the end, so a handle listed twice loses its later listing.
            let members = &mut record.entity_handles;
            members.reverse();
            members.retain(|member| {
                let going = waiting.get(member) == Some(&record.handle);
                if going {
                    waiting.remove(member);
                }
                !going
            });
            members.reverse();
        }
        // Those their owner did not list.
        for (handle, owner) in removed {
            if waiting.contains_key(handle) {
                self.unlist_entity(*handle, *owner);
            }
        }
    }

    /// Add a new paper space layout to the document.
    ///
    /// Creates the backing `*Paper_Space<N>` block record, a [`Layout`]
    /// object, and registers both in the ACAD_LAYOUT dictionary.  Returns
    /// the layout handle.
    ///
    /// # Example
    /// ```ignore
    /// let layout_handle = document.add_layout("Layout2")?;
    /// // Then add entities to it:
    /// document.add_entity_to_layout(EntityType::Viewport(vp), "Layout2")?;
    /// ```
    pub fn add_layout(&mut self, name: &str) -> Result<Handle> {
        // Check for duplicate layout name
        let already_exists = self
            .objects
            .values()
            .any(|obj| matches!(obj, ObjectType::Layout(l) if l.name == name));
        if already_exists {
            return Err(crate::error::DxfError::Custom(format!(
                "Layout '{}' already exists",
                name
            )));
        }

        // Determine the next *Paper_Space block name.
        // ACAD uses: *Paper_Space, *Paper_Space0, *Paper_Space1, …
        // A new layout goes after every existing tab. Counting the layouts
        // would repeat a tab order once one before the last was deleted.
        let tab_order = self
            .objects
            .values()
            .filter_map(|obj| match obj {
                ObjectType::Layout(l) => Some(l.tab_order),
                _ => None,
            })
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        let block_name = if self.block_records.get("*Paper_Space").is_none() {
            "*Paper_Space".to_string()
        } else {
            (0..)
                .map(|n| format!("*Paper_Space{n}"))
                .find(|n| self.block_records.get(n).is_none())
                .unwrap()
        };

        // Create the block record
        let mut block_record = BlockRecord::new(&block_name);
        block_record.set_handle(self.allocate_handle());
        block_record.block_entity_handle = self.allocate_handle();
        block_record.block_end_handle = self.allocate_handle();
        let br_handle = block_record.handle;

        // Create the Layout object
        let layout_handle = self.allocate_handle();
        let mut layout = crate::objects::Layout::new(name);
        layout.handle = layout_handle;
        layout.owner = self.header.acad_layout_dict_handle;
        layout.reactors.push(self.header.acad_layout_dict_handle);
        layout.tab_order = tab_order;
        layout.block_record = br_handle;

        // Link block record → layout
        block_record.layout = layout_handle;
        self.block_records.add(block_record)?;

        // Create the overall paper space viewport (ID=1) for this layout.
        // Every paper space layout requires this entity.
        let mut overall_vp = crate::entities::Viewport::new();
        overall_vp.id = 1;
        overall_vp.status = crate::entities::ViewportStatusFlags::default_on();
        let overall_vp_handle = self.allocate_handle();
        overall_vp.common.handle = overall_vp_handle;
        overall_vp.common.owner_handle = br_handle;
        layout.viewport = overall_vp_handle;
        layout.viewports.push(overall_vp_handle);

        if let Some(br) = self.block_records.get_mut(&block_name) {
            br.entity_handles.push(overall_vp_handle);
        }
        self.record_entity_before(overall_vp_handle, None);
        let idx = self.entities.len();
        self.entities
            .push(Arc::new(EntityType::Viewport(Box::new(overall_vp))));
        self.entity_index.insert(overall_vp_handle, idx);

        // Register in ACAD_LAYOUT dictionary
        if let Some(ObjectType::Dictionary(dict)) =
            self.objects.get_mut(&self.header.acad_layout_dict_handle)
        {
            dict.add_entry(name, layout_handle);
        }

        // Store the Layout object
        self.objects
            .insert(layout_handle, ObjectType::Layout(Box::new(layout)));

        Ok(layout_handle)
    }

    /// Delete a paper space layout (a tab), with its viewports and everything drawn on it.
    ///
    /// Removes the entities the layout's block record holds, the layout's entry in the
    /// `ACAD_LAYOUT` dictionary, the `Layout` object and its `*Paper_Space` block record. The
    /// remaining paper space tabs are renumbered from 1 in their existing order, and the
    /// header's paper space block is pointed at a tab that is still there. The name is matched
    /// without regard to case.
    ///
    /// Refused: the Model layout, a name that is not a layout, and the drawing's last paper
    /// space layout (a drawing keeps one).
    ///
    /// Returns the number of entities removed, viewports included.
    pub fn remove_layout(&mut self, name: &str) -> Result<usize> {
        let (layout_handle, record_handle) = self
            .objects
            .iter()
            .find_map(|(h, o)| match o {
                ObjectType::Layout(l) if l.name.eq_ignore_ascii_case(name) => {
                    Some((*h, l.block_record))
                }
                _ => None,
            })
            .ok_or_else(|| crate::error::DxfError::Custom(format!("No layout named '{name}'")))?;
        let model_record = self
            .block_records
            .iter()
            .find(|r| r.is_model_space())
            .map(|r| r.handle);
        if Some(record_handle) == model_record || name.eq_ignore_ascii_case("Model") {
            return Err(crate::error::DxfError::Custom(
                "The Model layout cannot be removed".to_string(),
            ));
        }
        let paper_layouts = self
            .objects
            .values()
            .filter(|o| matches!(o, ObjectType::Layout(l) if Some(l.block_record) != model_record && !l.name.eq_ignore_ascii_case("Model")))
            .count();
        if paper_layouts <= 1 {
            return Err(crate::error::DxfError::Custom(format!(
                "'{name}' is the last paper space layout, and a drawing keeps one"
            )));
        }

        let mut doomed: Vec<Handle> = self
            .block_records
            .iter()
            .find(|r| r.handle == record_handle)
            .map(|r| r.entity_handles.clone())
            .unwrap_or_default();
        doomed.extend(
            self.entities
                .iter()
                .filter(|e| e.common().owner_handle == record_handle)
                .map(|e| e.common().handle),
        );
        doomed.sort();
        doomed.dedup();
        let removed = self.remove_entities(doomed).len();

        if let Some(ObjectType::Dictionary(dict)) =
            self.objects.get_mut(&self.header.acad_layout_dict_handle)
        {
            let keys: Vec<String> = dict
                .entries
                .iter()
                .filter(|(k, h)| *h == layout_handle || k.eq_ignore_ascii_case(name))
                .map(|(k, _)| k.clone())
                .collect();
            for key in keys {
                dict.remove(&key);
            }
        }
        self.objects.remove(&layout_handle);
        self.reactors_by_handle.remove(&layout_handle);
        self.dwg_read_notes.forget_object(layout_handle);
        let record_name = self
            .block_records
            .iter()
            .find(|r| r.handle == record_handle)
            .map(|r| r.name.clone());
        if let Some(record_name) = record_name {
            self.block_records.remove(&record_name);
        }

        let mut rest: Vec<(i16, Handle, Handle)> = self
            .objects
            .iter()
            .filter_map(|(h, o)| match o {
                ObjectType::Layout(l)
                    if Some(l.block_record) != model_record
                        && !l.name.eq_ignore_ascii_case("Model") =>
                {
                    Some((l.tab_order, *h, l.block_record))
                }
                _ => None,
            })
            .collect();
        rest.sort();
        if self.header.paper_space_block_handle == record_handle {
            if let Some((_, _, record)) = rest.first() {
                self.header.paper_space_block_handle = *record;
                // The active paper space is the record named `*Paper_Space`;
                // the removed one held that name, so the new active one takes it.
                let name = self
                    .block_records
                    .iter()
                    .find(|r| r.handle == *record)
                    .map(|r| r.name.clone());
                if let Some(name) = name {
                    if self.block_records.get("*Paper_Space").is_none() {
                        self.block_records.rename(&name, "*Paper_Space")?;
                    }
                }
            }
        }
        for (n, (_, handle, _)) in rest.iter().enumerate() {
            if let Some(ObjectType::Layout(layout)) = self.objects.get_mut(handle) {
                layout.tab_order = (n + 1) as i16;
            }
        }
        Ok(removed)
    }

    pub fn ensure_model_layout(&mut self) {
        self.ensure_layout_dictionary_registration();
        // Layouts name their record; a record left without the back link
        // (R13/R14 block headers have none) takes it from its layout.
        let owners: HashMap<Handle, Handle> = self
            .objects
            .iter()
            .filter_map(|(handle, object)| match object {
                ObjectType::Layout(layout) => Some((layout.block_record, *handle)),
                _ => None,
            })
            .collect();
        for record in self.block_records.iter_mut() {
            // Preserve an explicitly saved self-reference. ACAD leaves this
            // unresolved when the drawing is loaded as an xref; callers can use
            // the Layout's reverse link when opening it as the root drawing.
            if record.layout == record.handle {
                continue;
            }
            if !matches!(
                self.objects.get(&record.layout),
                Some(ObjectType::Layout(_))
            ) {
                record.layout = owners.get(&record.handle).copied().unwrap_or(Handle::NULL);
            }
        }
        let Some(model) = self
            .block_records
            .iter()
            .find(|record| record.is_model_space())
            .map(|record| record.handle)
        else {
            return;
        };
        let has_layout = self.objects.values().any(
            |object| matches!(object, ObjectType::Layout(layout) if layout.block_record == model),
        );
        if has_layout {
            return;
        }

        // A minimal DXF may have no root, or a handle-less empty dictionary
        // that only received its handle during reference resolution. Resolve
        // that role before creating anything owned by it.
        let current_root = self.header.named_objects_dict_handle;
        let root = if !current_root.is_null()
            && matches!(self.objects.get(&current_root), Some(ObjectType::Dictionary(d))
            if d.handle == current_root && d.owner.is_null())
        {
            current_root
        } else {
            let mut roots = self
                .objects
                .iter()
                .filter_map(|(handle, object)| match object {
                    ObjectType::Dictionary(d)
                        if !handle.is_null() && d.handle == *handle && d.owner.is_null() =>
                    {
                        Some(*handle)
                    }
                    _ => None,
                });
            match (roots.next(), roots.next()) {
                (Some(root), None) => root,
                (None, None) => {
                    self.synchronize_handle_allocator();
                    let handle = self.allocate_handle();
                    let mut root = crate::objects::Dictionary::new();
                    root.handle = handle;
                    self.objects.insert(handle, ObjectType::Dictionary(root));
                    handle
                }
                _ => {
                    self.notifications.notify(
                        crate::notification::NotificationType::Warning,
                        "Model layout not synthesized: named root dictionary is ambiguous",
                    );
                    return;
                }
            }
        };
        self.header.named_objects_dict_handle = root;
        #[expect(clippy::unreachable, reason = "`root` is a dictionary, found or created above")]
        let Some(ObjectType::Dictionary(root_dictionary)) = self.objects.get(&root) else {
            unreachable!();
        };
        let mut entries = root_dictionary
            .entries
            .iter()
            .filter(|(name, _)| name == "ACAD_LAYOUT");
        let dict_handle =
            match (entries.next(), entries.next()) {
                (Some((_, handle)), None)
                    if !handle.is_null()
                        && *handle != root
                        && matches!(self.objects.get(handle), Some(ObjectType::Dictionary(d))
                    if d.handle == *handle && (d.owner == root || d.owner.is_null())) =>
                {
                    Some(*handle)
                }
                (None, None) => None,
                _ => {
                    self.notifications.notify(crate::notification::NotificationType::Warning,
                    "Model layout not synthesized: ACAD_LAYOUT membership or ownership conflicts");
                    return;
                }
            };
        let dict_handle = if let Some(handle) = dict_handle {
            // The reader accepts an ownerless member (old files leave it
            // unset); complete its ownership like a synthesized one.
            if let Some(ObjectType::Dictionary(dict)) = self.objects.get_mut(&handle) {
                dict.owner = root;
            }
            handle
        } else {
            let handle = self.allocate_handle();
            let mut dict = crate::objects::Dictionary::new();
            dict.handle = handle;
            dict.owner = root;
            if let Some(ObjectType::Dictionary(root)) = self.objects.get_mut(&root) {
                root.add_entry("ACAD_LAYOUT", handle);
            }
            self.objects.insert(handle, ObjectType::Dictionary(dict));
            handle
        };
        self.header.acad_layout_dict_handle = dict_handle;

        let handle = self.allocate_handle();
        let mut layout = crate::objects::Layout::new("Model");
        layout.handle = handle;
        layout.owner = dict_handle;
        layout.reactors.push(dict_handle);
        layout.tab_order = 0;
        layout.flags = 1; // model space
        layout.block_record = model;
        if let Some(ObjectType::Dictionary(dict)) = self.objects.get_mut(&dict_handle) {
            dict.add_entry("Model", handle);
        }
        if let Some(record) = self.block_records.iter_mut().find(|r| r.handle == model) {
            record.layout = handle;
        }
        self.objects.insert(handle, ObjectType::Layout(Box::new(layout)));
    }

    /// Complete the root dictionary's `ACAD_LAYOUT` registration.
    ///
    /// An R13 DWG carries no `ACAD_LAYOUT` entry in the root dictionary: the
    /// writer strips it, as it once did for R14, while the layout dictionary
    /// itself survives as a regular object owned by the root.
    /// Loading such a file used to leave the model non-canonical — the
    /// layout dictionary reachable only through its own `owner` back-link —
    /// so every later save (DXF or DWG, any version) serialized it as an
    /// orphan and strict handle-graph verification rejected the output.
    ///
    /// This is the entry-side mirror of the owner completion for ownerless
    /// layout-dictionary members: when the layout dictionary exists but the
    /// root lost its entry, complete the registration and re-point the
    /// header handle. Idempotent — of a document whose root carries an
    /// `ACAD_LAYOUT` entry only a null header handle is completed: an R14
    /// header has none.
    fn ensure_layout_dictionary_registration(&mut self) {
        let root = self.header.named_objects_dict_handle;

        // Any root entry, even an ambiguous or dangling one, is the reader's
        // to resolve; only a stripped entry is completed here, and the null
        // header handle beside the one entry that names a dictionary.
        let Some(ObjectType::Dictionary(dict)) = self.objects.get(&root) else {
            return;
        };
        let mut entries = dict
            .entries
            .iter()
            .filter(|(name, _)| name == "ACAD_LAYOUT")
            .map(|(_, handle)| *handle);
        match (entries.next(), entries.next()) {
            (None, _) => {}
            (Some(entry), None) => {
                if self.header.acad_layout_dict_handle.is_null()
                    && entry != root
                    && matches!(self.objects.get(&entry), Some(ObjectType::Dictionary(_)))
                {
                    self.header.acad_layout_dict_handle = entry;
                }
                return;
            }
            _ => return,
        }

        // Resolve the layout dictionary: the header pointer, then the
        // dictionary that owns LAYOUT objects (prefer one owned by the root;
        // lowest handle keeps the choice deterministic).
        let mut dict_handle = Handle::NULL;
        let header = self.header.acad_layout_dict_handle;
        if matches!(self.objects.get(&header), Some(ObjectType::Dictionary(_))) {
            dict_handle = header;
        }
        if dict_handle.is_null() {
            let mut candidates: Vec<Handle> = self
                .objects.values().filter_map(|object| match object {
                    ObjectType::Layout(layout) if !layout.owner.is_null() => Some(layout.owner),
                    _ => None,
                })
                .filter(|owner| matches!(self.objects.get(owner), Some(ObjectType::Dictionary(_))))
                .collect();
            candidates.sort_unstable();
            candidates.dedup();
            dict_handle = candidates
                .iter()
                .copied()
                .find(|&owner| {
                    matches!(self.objects.get(&owner),
                        Some(ObjectType::Dictionary(dict)) if dict.owner == root)
                })
                .or_else(|| candidates.first().copied())
                .unwrap_or(Handle::NULL);
        }
        if dict_handle.is_null() {
            // No layout dictionary anywhere — `ensure_model_layout`'s own
            // path creates one together with the Model layout when needed.
            return;
        }

        // Complete the registration. A null owner is completed to the root
        // (the ACAD_LAYOUT dictionary is a root child in every well-formed
        // drawing); a non-null owner is left for the existing repair passes
        // to normalize.
        if let Some(ObjectType::Dictionary(dict)) = self.objects.get_mut(&dict_handle) {
            if dict.owner.is_null() {
                dict.owner = root;
            }
        }
        if let Some(ObjectType::Dictionary(root_dict)) = self.objects.get_mut(&root) {
            root_dict.add_entry("ACAD_LAYOUT", dict_handle);
        }
        self.header.acad_layout_dict_handle = dict_handle;
    }

    /// Get the number of entities.
    ///
    /// Structural BLOCK/ENDBLK markers are not counted — they delimit block
    /// definitions and are emitted from block records, not the entity list.
    pub fn entity_count(&self) -> usize {
        self.entities().count()
    }

    /// Iterate over all drawing entities.
    ///
    /// Structural BLOCK/ENDBLK markers are stored in the backing vector (the
    /// DWG reader records them so block base points etc. survive a round-trip)
    /// but are hidden here: they are block delimiters, not drawing entities, so
    /// a freshly-built document and a round-tripped one report the same set.
    ///
    /// Note that this covers *every* entity in the document, including geometry
    /// stored inside block definitions (the BLOCKS section). CAD applications
    /// only draw model-space (and paper-space) entities plus inserted block
    /// references, so use [`model_space_entities`](Self::model_space_entities)
    /// or [`entities_in_block`](Self::entities_in_block) to iterate the drawable
    /// set (issue #52).
    pub fn entities(&self) -> impl Iterator<Item = &EntityType> {
        self.entities
            .iter()
            .map(|e| e.as_ref())
            .filter(|e| !matches!(e, EntityType::Block(_) | EntityType::BlockEnd(_)))
    }

    /// Iterate over all entities mutably. Copy-on-write per entity: iterating
    /// this after an undo snapshot detaches each entity from the shared Arc, so
    /// it is O(entities) deep only for bulk passes (save prep, handle reassign),
    /// not the single-entity edit path (which uses `get_entity_mut`).
    pub fn entities_mut(&mut self) -> impl Iterator<Item = &mut EntityType> {
        if let Some(recorder) = self.active_entity_change_recorder() {
            for entity in &self.entities {
                recorder.record(entity.common().handle, Some(Arc::clone(entity)));
            }
        }
        let as_read = &mut self.as_read;
        self.entities.iter_mut().map(move |entity| {
            AsRead::release_drawn(as_read, entity);
            let e = Arc::make_mut(entity);
            e.common_mut().raw_record = None;
            e
        })
    }

    /// The entities that `needs_change` picks, to fill in *derived* fields
    /// (names resolved from handles, colour-book lookups) that the record does
    /// not encode. During a read they keep `raw_record`; once it is over, one
    /// that is changed is written anew. So the others are not touched.
    fn entities_mut_where(
        &mut self,
        needs_change: impl Fn(&EntityType) -> bool,
    ) -> impl Iterator<Item = &mut EntityType> {
        let recorder = self.active_entity_change_recorder();
        self.entities.iter_mut().filter(move |entity| needs_change(entity)).map(move |entity| {
            if let Some(recorder) = &recorder {
                recorder.record(entity.common().handle, Some(Arc::clone(entity)));
            }
            Arc::make_mut(entity)
        })
    }

    /// Like [`entities_mut`](Self::entities_mut) but keeps `raw_record`: for
    /// read-time passes that only fill in *derived* fields (names resolved from
    /// handles, colour-book lookups) and never change what the record encodes.
    pub(crate) fn entities_mut_keep_raw(&mut self) -> impl Iterator<Item = &mut EntityType> {
        if let Some(recorder) = self.active_entity_change_recorder() {
            for entity in &self.entities {
                recorder.record(entity.common().handle, Some(Arc::clone(entity)));
            }
        }
        self.entities.iter_mut().map(Arc::make_mut)
    }

    /// Iterate over the entities belonging to a named block record.
    ///
    /// This is the set of entities a CAD application associates with that
    /// block — for `*Model_Space` (and the `*Paper_Space*` layout records)
    /// this is what gets drawn; for regular block names it is the geometry of
    /// the block *definition*, which is only rendered when the block is
    /// INSERTed (issue #52).
    pub fn entities_in_block(&self, block_name: &str) -> impl Iterator<Item = &EntityType> + '_ {
        self.block_records
            .get(block_name)
            .into_iter()
            .flat_map(|br| br.entity_handles.iter())
            .filter_map(|handle| self.get_entity(*handle))
    }

    /// Iterate over the model-space entities — the primary drawable set.
    ///
    /// Equivalent to [`entities_in_block`](Self::entities_in_block) for
    /// `*Model_Space`. Block-definition geometry and paper-space entities are
    /// excluded, matching what CAD applications render by default (issue #52).
    pub fn model_space_entities(&self) -> impl Iterator<Item = &EntityType> + '_ {
        self.entities_in_block("*Model_Space")
    }

    /// Owner handle of a database object, for ownership-chain walks.
    ///
    /// Dynamic-block, associative and context records are normally reached
    /// through several typed dictionaries/objects. Keeping this exhaustive for
    /// native object families lets consumers resolve those graphs without
    /// depending on their original raw-object representation.
    pub fn object_owner(&self, h: Handle) -> Option<Handle> {
        match self.objects.get(&h)? {
            ObjectType::Dictionary(d) => Some(d.owner),
            ObjectType::Layout(value) => Some(value.owner),
            ObjectType::XRecord(value) => Some(value.owner),
            ObjectType::Group(value) => Some(value.owner),
            ObjectType::MLineStyle(value) => Some(value.owner),
            ObjectType::ImageDefinition(value) => Some(value.owner),
            ObjectType::PlotSettings(value) => Some(value.owner),
            ObjectType::MultiLeaderStyle(value) => Some(value.owner_handle),
            ObjectType::TableStyle(value) => Some(value.owner_handle),
            ObjectType::TableContent(value) | ObjectType::TableTemplate(value) => {
                Some(value.common.owner_handle)
            }
            ObjectType::Scale(value) => Some(value.owner_handle),
            ObjectType::ObjectContextData(value) => Some(value.owner_handle),
            ObjectType::SortEntitiesTable(value) => Some(value.owner_handle),
            ObjectType::DictionaryVariable(value) => Some(value.owner_handle),
            ObjectType::VisualStyle(value) => Some(value.owner),
            ObjectType::Material(value) => Some(value.owner),
            ObjectType::ImageDefinitionReactor(value) => Some(value.owner),
            ObjectType::GeoData(value) => Some(value.owner),
            ObjectType::SpatialFilter(value) => Some(value.owner),
            ObjectType::RasterVariables(value) => Some(value.owner),
            ObjectType::BookColor(value) => Some(value.owner),
            ObjectType::PlaceHolder(value) => Some(value.owner),
            ObjectType::DictionaryWithDefault(value) => Some(value.owner),
            ObjectType::WipeoutVariables(value) => Some(value.owner),
            ObjectType::BlockVisibilityParameter(value) => Some(value.owner),
            ObjectType::DynamicBlock(value) => Some(value.owner),
            ObjectType::Associative(value) => Some(value.owner),
            ObjectType::ClassObject(value) => Some(value.owner),
            ObjectType::DataObject(value) => Some(value.owner),
            ObjectType::Field(value) => Some(value.owner),
            ObjectType::FieldList(value) => Some(value.owner),
            ObjectType::RegisteredClass(value) => Some(value.owner),
            ObjectType::DgnLineStyle(value) => Some(value.owner),
            ObjectType::ProxyObject(value) => Some(value.owner),
            ObjectType::Unknown { owner, .. } => Some(*owner),
            ObjectType::UnderlayDefinition(_) => None,
            #[cfg_attr(
                not(any(feature = "aec", feature = "arch", feature = "mep", feature = "civil", feature = "mechanical", feature = "plant", feature = "map", feature = "raster")),
                expect(unreachable_patterns, reason = "without a toolset feature every variant has its arm")
            )]
            other => other.toolset_record().map(|(_, value)| value.owner),
        }
    }

    /// Resolve the extension dictionary attached to an entity, table record or
    /// non-graphical object.
    /// The XDATA of a non-entity object or table record (a block record's
    /// dynamic-block tags, for one), when it has any.
    pub fn object_xdata(&self, handle: Handle) -> Option<&crate::xdata::ExtendedData> {
        self.object_xdata.get(&handle)
    }

    /// Store `record` as object `handle`'s XDATA for its application. An
    /// earlier record goes, of several the first, and with it any verbatim DWG
    /// EED of that application that no other record stands for, so the new
    /// values are the ones written. Beside a block that decodes one that does
    /// not stays, and a save is refused over it.
    ///
    /// The handle is not checked here. While the document keeps the record, a
    /// DWG save that could not write it returns an error that names the handle
    /// and the application, before anything is written: a record under a
    /// handle that names no object and no table's record, as an entity's does
    /// not (an entity's extended data is its own, in
    /// [`EntityCommon::extended_data`]), one for an application the drawing
    /// does not register, one that holds no value, one whose application would
    /// have more data there than a block can hold, one with a text longer than
    /// the 255 bytes a format before AC1021 can hold, or one where the read left
    /// bytes of that application that cannot be decoded. An object or a table's
    /// record that is taken out of the document afterwards takes its records
    /// with it. A value the writer makes from the object itself, such as a
    /// layer's transparency, is written as the object has it.
    pub fn set_object_xdata_record(
        &mut self,
        handle: Handle,
        record: crate::xdata::ExtendedDataRecord,
    ) {
        let had_owner = self.names_object_or_table_record(handle);
        self.xdata_notes.set(handle, &record.application_name, had_owner);
        // The first of several records gives way, in its block's place.
        let first = self.object_xdata.get(&handle).and_then(|data| {
            let several = data.indices_of(&record.application_name).nth(1).is_some();
            data.get_record(&record.application_name).filter(|_| several)
        });
        let keeps_others = first.is_some();
        // A number that is equal and not the same, as minus zero, goes into
        // that block at once. The writer would see it as well: it holds a block
        // against its record by the bits.
        if first.is_some_and(|first| {
            first.values == record.values && !are_same_items(&first.values, &record.values)
        }) {
            self.renew_first_block(handle, &record);
        }
        self.drop_object_raw_eed(handle, &record.application_name, keeps_others, true);
        self.object_xdata
            .entry(handle)
            .or_default()
            .upsert_record(record);
    }

    /// Give the block that an application's first record stands for the values
    /// of `record`.
    fn renew_first_block(&mut self, handle: Handle, record: &crate::xdata::ExtendedDataRecord) {
        use crate::io::dwg::{eed_codec, standing_eed};
        use crate::io::dxf::code_page::{dwg_code_page_index, encoding_from_dwg_code_page};
        let name = &record.application_name;
        let (Some(app), Some(data)) = (self.app_ids.get(name), self.object_xdata.get(&handle)) else {
            return;
        };
        let app = app.handle.value();
        let wide = self.dwg_source_version.unwrap_or(self.version) >= DxfVersion::AC1021;
        let code_page = dwg_code_page_index(&self.header.code_page);
        let bytes = eed_codec::encode_values_with_encoding(
            wide,
            &record.values,
            encoding_from_dwg_code_page(code_page),
            code_page,
            |layer| self.layers.get(layer).map_or(0, |layer| layer.handle.value()),
        );
        let held: Vec<usize> = data.indices_of(name).collect();
        let taken_out: Vec<usize> = data.taken_out(name).collect();
        let Some(blocks) = self.eed_by_handle.get_mut(&handle) else {
            return;
        };
        let mut own: Vec<&mut Vec<u8>> = blocks
            .iter_mut()
            .filter(|(owner, bytes)| {
                *owner == app && eed_codec::decode_values(bytes, wide, |_| None).is_some()
            })
            .map(|(_, bytes)| bytes)
            .collect();
        let first = standing_eed::pair(own.len(), &held, &taken_out)
            .iter()
            .position(|record| record.is_some() && *record == held.first().copied());
        if let Some(block) = first.and_then(|first| own.get_mut(first)) {
            **block = bytes;
        }
    }

    /// Remove object `handle`'s XDATA for application `app`, verbatim DWG EED
    /// included. True when there was any.
    pub fn remove_object_xdata_record(&mut self, handle: Handle, app: &str) -> bool {
        self.xdata_notes.remove(handle, app);
        let keeps_others = self
            .object_xdata
            .get(&handle)
            .is_some_and(|data| data.indices_of(app).count() > 1);
        let raw = self.drop_object_raw_eed(handle, app, keeps_others, false);
        let record = self
            .object_xdata
            .get_mut(&handle)
            .and_then(|xdata| xdata.remove_record(app))
            .is_some();
        if self
            .object_xdata
            .get(&handle)
            .is_some_and(|xdata| xdata.is_empty())
        {
            self.object_xdata.remove(&handle);
        }
        raw || record
    }

    /// Whether `handle` names an object, a table or a table's record: what the
    /// DWG writer writes the data of `object_xdata` on.
    fn names_object_or_table_record(&self, handle: Handle) -> bool {
        fn names<T: TableEntry>(table: &Table<T>, handle: Handle) -> bool {
            table.handle() == handle || table.iter().any(|entry| entry.handle() == handle)
        }
        !handle.is_null()
            && (self.objects.contains_key(&handle)
                || names(&self.layers, handle)
                || names(&self.block_records, handle)
                || names(&self.text_styles, handle)
                || names(&self.dim_styles, handle)
                || names(&self.line_types, handle)
                || names(&self.app_ids, handle)
                || names(&self.views, handle)
                || names(&self.vports, handle)
                || names(&self.ucss, handle)
                || names(&self.vx_table, handle))
    }

    /// The records set through [`Self::set_object_xdata_record`] that the
    /// document still keeps, each with its handle.
    pub(crate) fn noted_xdata(
        &self,
    ) -> impl Iterator<Item = (Handle, &XDataNote, &crate::xdata::ExtendedDataRecord)> {
        self.xdata_notes
            .0
            .iter()
            .filter_map(|(handle, notes)| Some((*handle, notes, self.object_xdata.get(handle)?)))
            .flat_map(|(handle, notes, data)| {
                notes
                    .iter()
                    .filter_map(move |note| Some((handle, note, data.get_record(&note.application)?)))
            })
    }

    /// Whether what a record was set on has been taken out of the document
    /// since.
    pub(crate) fn lost_xdata_owner(&self, handle: Handle, note: &XDataNote) -> bool {
        note.had_owner && !self.names_object_or_table_record(handle)
    }

    /// The name a layer had when the DWG was read.
    pub(crate) fn layer_name_read(&self, layer: Handle) -> Option<&str> {
        self.as_read.layer_names.get(&layer).map(String::as_str)
    }

    /// The layer that had this name when the DWG was read, if it is still
    /// there.
    pub(crate) fn layer_read_as(&self, name: &str) -> Option<Handle> {
        let name = normalize_name(name);
        self.layers
            .iter()
            .map(|layer| layer.handle)
            .find(|layer| self.layer_name_read(*layer).is_some_and(|read| normalize_name(read) == name))
    }

    /// Keep what the DWG writer holds a caller's changes against: the last
    /// step of every way of reading a DWG. A repair does not renew it, since
    /// what a repair changes the stored bytes do not hold either.
    pub(crate) fn keep_as_read(&mut self) {
        self.keep_forms_read();
        self.keep_records_read();
    }

    /// The part of [`Self::keep_as_read`] that a read asks for before it ends.
    pub(crate) fn keep_forms_read(&mut self) {
        self.note_bodies();
        let object_xdata = self
            .objects
            .iter()
            .filter(|(_, object)| match object {
                ObjectType::DynamicBlock(_)
                | ObjectType::Associative(_)
                | ObjectType::ClassObject(_)
                | ObjectType::RegisteredClass(_)
                | ObjectType::Unknown { .. } => true,
                ObjectType::XRecord(record) => !record.entries_complete,
                _ => false,
            })
            .filter_map(|(handle, _)| {
                let values = self.object_xdata.get(handle);
                let blocks = self.eed_by_handle.get(handle);
                (values.is_some() || blocks.is_some()).then(|| {
                    let data = ObjectXData {
                        values: values.cloned().unwrap_or_default(),
                        blocks: blocks.cloned().unwrap_or_default(),
                    };
                    (*handle, data)
                })
            })
            .collect();
        let stored: Vec<Arc<EntityType>> = self
            .entities
            .iter()
            .filter(|entity| entity.is_kept_as_stored_bytes())
            .map(Arc::clone)
            .collect();
        let places = self.entity_places(&stored.iter().map(Arc::as_ref).collect::<Vec<_>>());
        let entities = stored
            .into_iter()
            .zip(places)
            .map(|(entity, place)| {
                let layer = self.layers.get(&entity.common().layer).map(|layer| layer.handle);
                EntityAsRead { entity, place, layer }
            })
            .collect();
        let formed = self.formed_records();
        let kept_reactors: SeededMap<Handle, Vec<Handle>> = self
            .objects
            .iter()
            .filter(|(_, object)| {
                matches!(
                    object,
                    ObjectType::DynamicBlock(_)
                        | ObjectType::Associative(_)
                        | ObjectType::ClassObject(_)
                        | ObjectType::RegisteredClass(_)
                ) || object.toolset_record().is_some()
            })
            .map(|(handle, object)| (*handle, self.reactors_of(*handle, object).to_vec()))
            .collect();
        let named = kept_reactors.values().flatten().filter(|reactor| !reactor.is_null());
        let reactor_standing = self.standing_now(&named.map(|reactor| (*reactor, None)).collect());
        let group_nodes: SeededMap<Handle, Box<[i32]>> = self
            .objects
            .iter()
            .filter_map(|(handle, object)| {
                let ObjectType::Associative(object) = object else {
                    return None;
                };
                Some((*handle, object.node_ids()?.collect()))
            })
            .collect();
        let owns = self.objects.iter().filter(|(_, object)| !own_reactors(object).is_empty());
        self.dwg_read_notes.own_reactors = owns.map(|(handle, _)| *handle).collect();
        let layer_names = self.layers.iter().map(|layer| (layer.handle, layer.name.clone())).collect();
        let as_read = Arc::make_mut(&mut self.as_read);
        as_read.layer_names = layer_names;
        as_read.object_xdata = object_xdata;
        as_read.entities = entities;
        as_read.formed = formed;
        as_read.kept_reactors = kept_reactors;
        as_read.reactor_standing = reactor_standing;
        as_read.asked_reactors = HashSet::default();
        as_read.group_nodes = group_nodes;
    }

    /// The other part: the notes of the entities and of the records beside
    /// them. They cost time for each entity, so they are taken once, at the end.
    pub(crate) fn keep_records_read(&mut self) {
        let filled = &self.as_read.records.filled_in_read;
        let mut drawn: Vec<DrawnNote> = self
            .entities
            .iter()
            .filter_map(|entity| {
                let common = entity.common();
                let note = match &common.raw_record {
                    Some(_) if !self.has_read_record(entity) => return None,
                    Some(_) => DrawnRecord::Entity(Arc::clone(entity)),
                    None => {
                        let record = filled.get(&common.handle)?;
                        DrawnRecord::Filled(Box::new((Arc::downgrade(entity), Arc::clone(record))))
                    }
                };
                Some((common.handle, note))
            })
            .collect();
        let changed = &self.as_read.records.changed_in_read;
        drawn.extend(changed.iter().map(|(handle, record)| (*handle, DrawnRecord::Bytes(Arc::clone(record)))));
        drawn.sort_unstable_by_key(|(handle, _)| *handle);
        let named = self.named_now();
        let names = self.names_now();
        let hidden_line_types = self.hidden_line_types();
        let multiline_attributes = self.multiline_attributes();
        let unmarked_definitions = self.unmarked_definitions();
        let noted_parts = self.noted_parts();
        let shown_sheet = paper_space_block_handle(self);
        let numbers = (!drawn.is_empty()).then(|| Arc::new(gone_names::NumbersRead::of(self)));
        let as_read = Arc::make_mut(&mut self.as_read);
        as_read.records.drawn = Some(drawn.into());
        as_read.records.noted_parts = noted_parts;
        as_read.records.shown_sheet = shown_sheet;
        as_read.records.named = named;
        as_read.records.names = names;
        as_read.records.hidden_line_types = hidden_line_types;
        as_read.records.multiline_attributes = multiline_attributes;
        as_read.records.unmarked_definitions = unmarked_definitions;
        as_read.records.numbers = numbers;
    }

    /// Keep how many records of each class the file has, from the type codes of
    /// all its records.
    pub(crate) fn keep_class_records(&mut self, type_codes: impl Iterator<Item = i16>) {
        let mut records: HashMap<i16, i32> = HashMap::new();
        for code in type_codes.filter(|code| is_of_class(*code)) {
            *records.entry(code).or_default() += 1;
        }
        Arc::make_mut(&mut self.as_read).records.classes = Some(records);
    }

    /// Keep which classes of the file's list have none of its records.
    pub(crate) fn keep_unused_classes(&mut self, type_codes: impl Iterator<Item = i16>) {
        let used: HashSet<i16> = type_codes.collect();
        let unused = self.classes.iter().filter(|class| !used.contains(&class.class_number));
        let unused = unused.map(|class| (class.dxf_name.clone(), class.cpp_class_name.clone())).collect();
        Arc::make_mut(&mut self.as_read).records.unused_classes = unused;
    }

    /// Whether the file's list had this class and the file no record of it.
    pub(crate) fn was_unused(&self, class: &crate::classes::DxfClass) -> bool {
        let unused = &self.as_read.records.unused_classes;
        !unused.is_empty() && unused.contains(&(class.dxf_name.clone(), class.cpp_class_name.clone()))
    }

    /// How many records of each class the file had, by their type codes, where
    /// its list of classes states a number for each.
    pub(crate) fn class_records_read(&self) -> Option<&HashMap<i16, i32>> {
        self.as_read.records.classes.as_ref()
    }

    pub(crate) fn keep_text_ends(&mut self, closes_texts: bool) {
        Arc::make_mut(&mut self.as_read).records.closes_texts = closes_texts;
    }

    /// Whether a DWG of `version` gets a zero behind each text that is not
    /// empty, as the drawing that was read stores its texts. From AC1021 on
    /// none has one.
    pub(crate) fn closes_texts(&self, version: DxfVersion) -> bool {
        version < DxfVersion::AC1021 && self.as_read.records.closes_texts
    }

    /// Let go of the notes that [`Self::keep_as_read`] took of the drawn
    /// entities: the read goes on, and what it fills in is no change. With them
    /// go those of [`Self::keep_body_data`].
    pub(crate) fn release_drawn_notes(&mut self) {
        let records = &mut Arc::make_mut(&mut self.as_read).records;
        records.drawn = None;
        records.body_data = Vec::new();
    }

    /// Note the own data of every record that can hold a body, by its kind, for
    /// the check that ends a read as stored. `own_data` gives those that the
    /// file has for the record of an entity, or of an object.
    pub(crate) fn keep_body_data(&mut self, own_data: impl Fn(Handle, bool) -> Option<OwnData>) {
        let entities = self.entities.iter().filter(|entity| has_bodies(entity));
        let mut holders: Vec<(Handle, bool)> = entities.map(|entity| (entity.common().handle, true)).collect();
        #[expect(clippy::iter_over_hash_type, reason = "the handles are sorted behind it")]
        for (handle, object) in &self.objects {
            if can_hold_body(object) {
                holders.push((*handle, false));
            }
        }
        if holders.is_empty() {
            return;
        }
        holders.sort_unstable();
        Arc::make_mut(&mut self.as_read).records.body_data = holders
            .into_iter()
            .map(|(handle, is_entity)| BodyData { handle, is_entity, data: own_data(handle, is_entity) })
            .collect();
    }

    /// See [`Self::keep_body_data`].
    pub(crate) fn body_data(&self) -> &[BodyData] {
        &self.as_read.records.body_data
    }

    /// Whether the record that `entity` carries still says what the entity
    /// does: it is, or equals, the one that was read with that record. In a
    /// document that was not read there is nothing to hold it against, and a
    /// record that a caller gave an entity counts as it is.
    pub(crate) fn is_as_read(&self, entity: &EntityType) -> bool {
        entity.common().raw_record.is_some()
            && (self.as_read.records.drawn.is_none() || self.as_read.unchanged(entity).is_some())
    }

    /// Note each body as the file's that a save in its format would write
    /// otherwise, but those a reading's visitor put in.
    fn note_bodies(&mut self) {
        let version = self.version;
        let mut bodies: SeededMap<Handle, u64> = SeededMap::default();
        let mut record_of = |handle: Handle| *bodies.entry(handle).or_insert_with(next_body_record);
        let substituted = &self.as_read.substituted;
        for entity in self.entities.iter_mut().filter(|entity| has_bodies(entity)) {
            let handle = entity.common().handle;
            if substituted.contains(&handle) {
                continue;
            }
            let entity = Arc::make_mut(entity);
            for_each_body(entity, &mut |body, place| {
                if body.is_rewritten_for(version) && !body.is_replaced() {
                    body.note_read_form(record_of(handle));
                }
                body.note_place(place, || record_of(handle));
            });
            // A conversion of the first body would take the second away.
            if let Some(second) = main_body(entity).and_then(|body| body.extra_acis_data.as_deref_mut()) {
                let is_noted = version < DxfVersion::AC1027 || second.is_rewritten_for(version);
                if is_noted && !second.is_replaced() {
                    // The second body has the number after that of the record.
                    second.note_read_form(record_of(handle) + 1);
                }
            }
        }
        #[expect(clippy::iter_over_hash_type, reason = "each body gets its own note")]
        for (handle, object) in &mut self.objects {
            for_each_object_body(object, &mut |body, place| {
                if body.is_rewritten_for(version) && !body.is_replaced() {
                    body.note_read_form(record_of(*handle));
                }
                body.note_place(place, || record_of(*handle));
            });
        }
        if !(bodies.is_empty() && self.as_read.bodies.0.is_empty()) {
            Arc::make_mut(&mut self.as_read).bodies = BodyRecords(bodies);
        }
    }

    /// The reactors that a record made anew of this object names: those in the
    /// object, or where it has none, those the document keeps beside it.
    fn reactors_of<'a>(&'a self, handle: Handle, object: &'a ObjectType) -> &'a [Handle] {
        let own = own_reactors(object);
        if own.is_empty() { self.object_reactors(handle) } else { own }
    }

    /// The reactors that an object which a save can copy by its bytes was read
    /// with.
    pub(crate) fn read_reactors(&self, object: Handle) -> &[Handle] {
        self.as_read.kept_reactors.get(&object).map_or(&[], Vec::as_slice)
    }

    /// Whether the object has the reactors it was read with. One that this
    /// document was not read with counts as it is.
    pub(crate) fn has_read_reactors(&self, handle: Handle, object: &ObjectType) -> bool {
        let read = self.as_read.kept_reactors.get(&handle);
        read.is_none_or(|read| *read == self.reactors_of(handle, object))
    }

    /// Whether the object's own list of reactors was read with members and has
    /// none now: then the list kept beside it does not stand for it.
    pub(crate) fn is_emptied(&self, record: Handle) -> bool {
        self.dwg_read_notes.own_reactors.contains(&record)
            && self.objects.get(&record).is_some_and(|object| own_reactors(object).is_empty())
    }

    /// Whether a caller asked for this reactor of an object, also where the
    /// object had its number before.
    pub(crate) fn is_asked_reactor(&self, object: Handle, reactor: Handle) -> bool {
        self.as_read.asked_reactors.contains(&(object, reactor))
    }

    /// What had these handles is gone for good. A caller who asked for one of
    /// them as a reactor of an object that was read with one of this number did
    /// not ask for something new that takes the number. A request stays where
    /// something else stands under its number.
    fn forget_requests(&mut self, gone: &HashSet<Handle>) {
        let requested = self.as_read.asked_reactors.iter().map(|(_, reactor)| (*reactor, ()));
        let mut void: SeededMap<Handle, ()> = requested.filter(|(reactor, ())| gone.contains(reactor)).collect();
        let standing = self.kinds_of(&void);
        void.retain(|reactor, ()| !standing.contains_key(reactor));
        if !void.is_empty() {
            let AsRead { asked_reactors, kept_reactors, .. } = Arc::make_mut(&mut self.as_read);
            asked_reactors.retain(|(object, reactor)| {
                !void.contains_key(reactor) || !kept_reactors.get(object).is_some_and(|read| read.contains(reactor))
            });
        }
    }

    /// The objects that a save writes under a handle which a repair gave.
    pub(crate) fn renumbered_objects(&self) -> impl Iterator<Item = (Handle, &ObjectType)> {
        let given = self.as_read.given_handles.iter();
        given
            .filter_map(move |handle| Some((*handle, self.objects.get(handle)?)))
            .filter(move |(_, object)| !self.is_unwritten_object(object))
    }

    /// The reactors that a caller asked for, each behind its object, of the
    /// objects that still have them and that a save writes. The reactor still
    /// names something.
    pub(crate) fn asked_reactors(&self) -> impl Iterator<Item = (Handle, Handle)> + '_ {
        let named = self.as_read.asked_reactors.iter().map(|(_, reactor)| (*reactor, ()));
        let kinds = self.kinds_of(&named.filter(|(reactor, ())| !reactor.is_null()).collect());
        self.as_read.asked_reactors.iter().copied().filter(move |(object, reactor)| {
            self.objects.get(object).is_some_and(|held| {
                !self.is_unwritten_object(held)
                    && !self.is_emptied(*object)
                    && self.reactors_of(*object, held).contains(reactor)
            }) && kinds.contains_key(reactor)
        })
    }

    /// The kind of what each of these numbers names now, where a save writes it.
    fn standing_now(
        &self,
        asked: &SeededMap<Handle, Option<NamedKind>>,
    ) -> SeededMap<Handle, Option<NamedKind>> {
        let kinds = self.kinds_of(asked);
        let standing = |reactor: &Handle| {
            let is_unwritten = self.objects.get(reactor).is_some_and(|object| self.is_unwritten_object(object));
            kinds.get(reactor).copied().filter(|_| !is_unwritten)
        };
        asked.keys().map(|reactor| (*reactor, standing(reactor))).collect()
    }

    /// The reactors of the objects that a save can copy by their bytes which
    /// name something of another kind than at the read, or nothing, or something
    /// where they named nothing.
    pub(crate) fn changed_reactors(&self) -> HashSet<Handle> {
        let read = &self.as_read.reactor_standing;
        if read.is_empty() {
            return HashSet::new();
        }
        let now = self.standing_now(read);
        read.iter().filter(|(reactor, stood)| now.get(*reactor) != Some(*stood)).map(|(reactor, _)| *reactor).collect()
    }

    /// This is a copy of `document` for a save. What a step of the save took out
    /// is no change of what a reactor of the drawing names: an object that is
    /// copied by its bytes still is.
    pub(crate) fn keep_standing_of(&mut self, document: &Self) {
        let mut taken_out = self.changed_reactors();
        if taken_out.is_empty() {
            return;
        }
        let before = document.changed_reactors();
        let read = &mut Arc::make_mut(&mut self.as_read).reactor_standing;
        taken_out.retain(|reactor| !before.contains(reactor) && read.get(reactor).is_some_and(Option::is_some));
        read.retain(|reactor, _| !taken_out.contains(reactor));
    }

    /// The ids of the nodes that this constraint group was read with.
    pub(crate) fn read_node_ids(&self, group: Handle) -> Option<&[i32]> {
        self.as_read.group_nodes.get(&group).map(|ids| &**ids)
    }

    /// The number of this record in [`AsRead::bodies`].
    pub(crate) fn body_record(&self, record: Handle) -> Option<u64> {
        self.as_read.bodies.0.get(&record).copied()
    }

    /// The records for [`AsRead::formed`].
    fn formed_records(&self) -> SeededMap<Handle, ReadForm> {
        use crate::entities::SurfaceKind::{Extruded, Nurb, Swept};
        let mark = |data: Option<&crate::xdata::ExtendedData>| {
            data.and_then(crate::xdata::version_mark).map(|(_, number)| number)
        };
        let entities = self.entities.iter().filter_map(|entity| {
            let kind = match entity.as_ref() {
                EntityType::Light(_) => None,
                EntityType::Surface(surface) if matches!(surface.kind, Extruded | Swept | Nurb) => {
                    Some(surface.kind)
                }
                _ => return None,
            };
            let common = entity.common();
            let form = ReadForm { kind, mark: mark(Some(&common.extended_data)) };
            (!self.as_read.substituted.contains(&common.handle)).then_some((common.handle, form))
        });
        let objects = self.objects.iter().filter_map(|(handle, object)| {
            let is_formed = matches!(
                object,
                ObjectType::VisualStyle(_) | ObjectType::DynamicBlock(_) | ObjectType::Associative(_)
            );
            is_formed.then(|| (*handle, ReadForm { kind: None, mark: mark(self.object_xdata.get(handle)) }))
        });
        entities.chain(objects).collect()
    }

    /// Tell the entity a reading's visitor gives back in the place of `handed`
    /// from the one that was read: one of another handle or kind is new, and so
    /// is a body it did not have.
    pub(crate) fn note_visited(&mut self, handed: &VisitedRecord, returned: &mut EntityType) {
        let handle = returned.common().handle;
        let surface = VisitedRecord::surface_of(returned);
        if (handle, std::mem::discriminant(returned), surface) != (handed.handle, handed.kind, handed.surface) {
            Arc::make_mut(&mut self.as_read).substituted.insert(handle);
        }
        let version = self.version;
        for_each_body(returned, &mut |body, place| {
            if body.is_rewritten_for(version) && !handed.bodies.contains(&second_body_sum(body).1) {
                body.note_replaced();
            }
            body.forget_stored_elsewhere(handed.record, place);
        });
    }

    /// Hold the entity a reading's visitor gave back against the one it was
    /// handed. What it changed on an entity kept as stored bytes is the
    /// caller's change, whatever the read leaves of the entity.
    pub(crate) fn keep_visited(&mut self, handed: &EntityType, returned: &EntityType) {
        let Some(bytes) = returned.stored_bytes() else {
            return;
        };
        // The document has no layers yet to hold the names against.
        let same_layer = handed.common().layer == returned.common().layer;
        let changes = stored_entity_changes(handed, returned, same_layer);
        if !changes.is_empty() {
            let visited = VisitedEntity {
                changes: describe_changes(&changes, handed.common().handle),
                version: handed.stored_version(),
            };
            Arc::make_mut(&mut self.as_read).visited.insert(bytes.to_vec(), visited);
        }
    }

    /// The attributes of this block reference are new, or gone for good. One
    /// whose handle another reference still uses is that one's.
    fn forget_second_points(&mut self, entity: &EntityType) {
        let EntityType::Insert(insert) = entity else {
            return;
        };
        for attribute in &insert.attributes {
            let handle = attribute.common.handle;
            let is_held = |other: &Arc<EntityType>| {
                matches!(other.as_ref(), EntityType::Insert(other)
                    if other.attributes.iter().any(|attribute| attribute.common.handle == handle))
            };
            if self.as_read.r12_second_points.contains(&handle) && !self.entities.iter().any(is_held) {
                Arc::make_mut(&mut self.as_read).r12_second_points.remove(&handle);
            }
        }
    }

    /// The record read under this handle is gone for good. One that an undo can
    /// put back is not.
    fn forget_solid_point(&mut self, handle: Handle) {
        if self.as_read.solid_points.contains_key(&handle) {
            Arc::make_mut(&mut self.as_read).solid_points.remove(&handle);
        }
        if self.as_read.solid_lists.contains_key(&handle) {
            Arc::make_mut(&mut self.as_read).solid_lists.remove(&handle);
        }
        if self.as_read.surface_curves.contains_key(&handle) {
            Arc::make_mut(&mut self.as_read).surface_curves.remove(&handle);
        }
        if self.as_read.given_points.contains_key(&handle) {
            Arc::make_mut(&mut self.as_read).given_points.remove(&handle);
        }
        if self.as_read.formed.contains_key(&handle) {
            Arc::make_mut(&mut self.as_read).formed.remove(&handle);
        }
        if self.as_read.vertex_ids.contains_key(&handle) {
            Arc::make_mut(&mut self.as_read).vertex_ids.remove(&handle);
        }
        if self.as_read.bodies.0.contains_key(&handle) {
            Arc::make_mut(&mut self.as_read).bodies.0.remove(&handle);
        }
        if self.as_read.r12_second_points.contains(&handle) {
            Arc::make_mut(&mut self.as_read).r12_second_points.remove(&handle);
        }
        if self.as_read.substituted.contains(&handle) {
            Arc::make_mut(&mut self.as_read).substituted.remove(&handle);
        }
    }

    /// Whether either form of an object's extended data, the values or the
    /// bytes of the file, is no longer what the DWG read left. For an object
    /// the document was not read with, whether it has any.
    pub(crate) fn object_xdata_changed(&self, handle: Handle) -> bool {
        let none = ObjectXData::default();
        let read = self.as_read.object_xdata.get(&handle).unwrap_or(&none);
        let values = self.object_xdata.get(&handle).unwrap_or(&none.values);
        let blocks = self.eed_by_handle.get(&handle).unwrap_or(&none.blocks);
        read.blocks != *blocks || !same_xdata(&read.values, values)
    }

    /// Keep the image and the class version of each image's reactor read.
    pub(crate) fn keep_image_reactors(&mut self, read: impl Iterator<Item = (Handle, (Handle, i32))>) {
        Arc::make_mut(&mut self.as_read).image_reactors.extend(read);
    }

    /// The class version `reactor` was read with, or 0. A caller can put a
    /// reactor of another image under the handle of one that was read, so it
    /// counts only while both links name the image the record was read with.
    pub(crate) fn image_reactor_class_version(
        &self,
        reactor: &crate::objects::ImageDefinitionReactor,
    ) -> i32 {
        match self.as_read.image_reactors.get(&reactor.handle) {
            Some(&(image, version)) if reactor.owner == image && reactor.image_handle == image => version,
            _ => 0,
        }
    }

    /// Whether the document was read with extended data under this handle, on
    /// an object that is written from its stored bytes.
    pub(crate) fn was_read_with_xdata(&self, handle: Handle) -> bool {
        self.as_read.object_xdata.contains_key(&handle)
    }

    /// The layers with a name like that of a layer's settings in one viewport
    /// on whose records the writer writes extended data under the application
    /// of an annotative decomposition.
    pub(crate) fn decomposition_layers(&self) -> HashSet<Handle> {
        let Some(app) = self.app_ids.get(DECOMPOSITION_APP) else {
            return HashSet::new();
        };
        let Ok(writer) = DwgObjectWriter::new(self) else {
            return HashSet::new();
        };
        let layers = self
            .layers
            .iter()
            .filter(|layer| viewport_override_base_layer(&layer.name).is_some())
            .map(|layer| layer.handle)
            .collect();
        let is_mark = |(owner, bytes): &(u64, Vec<u8>)| *owner == app.handle.value() && !bytes.is_empty();
        writer
            .written_xdata(&layers)
            .into_iter()
            .filter(|(_, blocks)| blocks.iter().any(is_mark))
            .map(|(layer, _)| layer)
            .collect()
    }

    fn entity_places(&self, entities: &[&EntityType]) -> Vec<EntityPlace> {
        if entities.is_empty() {
            return Vec::new();
        }
        let mut blocks: HashMap<Handle, Vec<Handle>> = entities
            .iter()
            .map(|entity| (entity.common().handle, Vec::new()))
            .collect();
        for record in self.block_records.iter() {
            for handle in &record.entity_handles {
                if let Some(blocks) = blocks.get_mut(handle) {
                    blocks.push(record.handle);
                }
            }
        }
        let owned = self.owned_dictionaries();
        entities
            .iter()
            .map(|entity| {
                let common = entity.common();
                let mut blocks = blocks.get(&common.handle).cloned().unwrap_or_default();
                blocks.sort_unstable();
                let extension_dictionary = common
                    .xdictionary_handle
                    .or_else(|| self.extension_dictionary_handle_in(common.handle, &owned));
                EntityPlace { blocks, extension_dictionary }
            })
            .collect()
    }

    /// The entities kept as stored bytes that are no longer as the document
    /// was read, each with what was changed, for a save in the format of those
    /// bytes. The format is asked of the entity as it was read: a document that
    /// a caller built with the DWG document builder does not say what it was
    /// read from, and the entity now says what a caller wrote on it.
    ///
    /// An entity is found by its stored bytes, whatever handle it has now and
    /// wherever it stands. Entities with the same bytes are held each against
    /// one that was read so, and one more than were read is a change. An
    /// entity with bytes the document was not read with is the caller's own.
    ///
    /// The stored bytes name the entity's layer by its handle, so another name
    /// than the one read is no change where it stands for that layer. For a
    /// layer whose name is like that of a layer's settings in one viewport
    /// `is_decomposed` says whether it is one of an annotative decomposition.
    /// The file says that, so it is a question to the copy a save has finished
    /// ([`Self::decomposition_layers`]).
    pub(crate) fn changed_stored_entities(
        &self,
        is_decomposed: impl Fn(Handle) -> bool,
    ) -> Vec<(Handle, String)> {
        let AsRead {
            layer_names: _,
            object_xdata: _,
            entities,
            visited,
            image_reactors: _,
            solid_points: _,
            solid_lists: _,
            surface_curves: _,
            given_points: _,
            table_style_rows: _,
            formed: _,
            bodies: _,
            kept_reactors: _,
            reactor_standing: _,
            asked_reactors: _,
            given_handles: _,
            group_nodes: _,
            substituted: _,
            vertex_ids: _,
            r12_second_points: _,
            r12_stated_repeats: _,
            records: _,
        } = &*self.as_read;
        if entities.is_empty() && visited.is_empty() {
            return Vec::new();
        }
        // Each entity as read, and whether one in the document is still it.
        let is_saved_as_read =
            |version: Option<DxfVersion>| version.is_none_or(|version| version == self.version);
        let mut read: HashMap<&[u8], Vec<(&EntityAsRead, bool)>> = HashMap::new();
        for entity in entities {
            if let Some(bytes) = entity.entity.stored_bytes() {
                // What a visitor gave back can state another format than the
                // bytes have.
                let visited = visited.get(bytes).map(|visited| visited.version);
                if is_saved_as_read(visited.unwrap_or_else(|| entity.entity.stored_version())) {
                    read.entry(bytes).or_default().push((entity, false));
                }
            }
        }
        let (stored, bytes): (Vec<&EntityType>, Vec<&[u8]>) = self
            .entities()
            .filter_map(|entity| Some((entity, entity.stored_bytes()?)))
            .filter(|(_, bytes)| {
                read.contains_key(bytes)
                    || visited.get(*bytes).is_some_and(|visited| is_saved_as_read(visited.version))
            })
            .unzip();
        let places = self.entity_places(&stored);
        let mut changed = Vec::new();
        let mut unmatched = Vec::new();
        for ((entity, bytes), place) in stored.into_iter().zip(bytes).zip(&places) {
            if let Some(visited) = visited.get(bytes) {
                changed.push((entity.common().handle, visited.changes.clone()));
                continue;
            }
            let same = read
                .get_mut(bytes)
                .and_then(|read| {
                    read.iter_mut()
                        .find(|(read, found)| {
                            !found && read.changes(entity, place, &self.layers, &is_decomposed).is_empty()
                        })
                });
            match same {
                Some((_, found)) => *found = true,
                None => unmatched.push((entity, bytes, place)),
            }
        }
        for (entity, bytes, place) in unmatched {
            // Named by the closest that is not matched, or for a copy by the
            // closest of all.
            let closest = read
                .get(bytes)
                .into_iter()
                .flatten()
                .map(|(read, found)| {
                    let changes = read.changes(entity, place, &self.layers, &is_decomposed);
                    (*found, changes, read.entity.common().handle)
                })
                .min_by_key(|(found, changes, _)| (*found, changes.len()));
            let changes = match closest {
                Some((_, changes, handle)) if !changes.is_empty() => describe_changes(&changes, handle),
                _ => "it was added a second time".to_owned(),
            };
            changed.push((entity.common().handle, changes));
        }
        changed
    }

    pub(crate) fn set_read_object_eed(&mut self, handle: Handle, blocks: Vec<(u64, Vec<u8>)>) {
        self.eed_by_handle.insert(handle, blocks);
        self.read_dwg_eed.insert(handle);
    }

    pub(crate) fn has_read_eed(&self, handle: Handle) -> bool {
        self.read_dwg_eed.contains(&handle)
    }

    fn set_created_object_eed(&mut self, handle: Handle, blocks: Vec<(u64, Vec<u8>)>) {
        self.eed_by_handle.insert(handle, blocks);
        self.read_dwg_eed.remove(&handle);
    }

    pub(crate) fn move_object_eed(&mut self, old: Handle, new: Handle) {
        if old != new {
            let form = self.as_read.formed.get(&old).copied();
            let ids = self.as_read.vertex_ids.get(&old).cloned();
            if let Some(bodies) = self.body_record(old) {
                Arc::make_mut(&mut self.as_read).bodies.0.insert(new, bodies);
            }
            if self.as_read.kept_reactors.contains_key(&old) {
                let kept = &mut Arc::make_mut(&mut self.as_read).kept_reactors;
                if let Some(reactors) = kept.remove(&old) {
                    kept.insert(new, reactors);
                }
            }
            if self.dwg_read_notes.own_reactors.remove(&old) {
                self.dwg_read_notes.own_reactors.insert(new);
            }
            if !self.as_read.asked_reactors.is_empty() {
                let moved = |handle: Handle| if handle == old { new } else { handle };
                let asked = &mut Arc::make_mut(&mut self.as_read).asked_reactors;
                *asked = asked.drain().map(|(object, reactor)| (moved(object), moved(reactor))).collect();
            }
            if self.as_read.group_nodes.contains_key(&old) {
                let nodes = &mut Arc::make_mut(&mut self.as_read).group_nodes;
                if let Some(ids) = nodes.remove(&old) {
                    nodes.insert(new, ids);
                }
            }
            self.forget_solid_point(old);
            if let Some(ids) = ids {
                Arc::make_mut(&mut self.as_read).vertex_ids.insert(new, ids);
            }
            if let Some(form) = form {
                Arc::make_mut(&mut self.as_read).formed.insert(new, form);
            }
            if let Some(underlay) = self.dwg_stated_forms.underlays.remove(&old) {
                self.dwg_stated_forms.underlays.insert(new, underlay);
            }
            if let Some(material) = self.dwg_stated_forms.materials.remove(&old) {
                self.dwg_stated_forms.materials.insert(new, material);
            }
            self.xdata_notes.rename(old, new);
            if self.as_read.object_xdata.contains_key(&old) {
                let read = &mut Arc::make_mut(&mut self.as_read).object_xdata;
                if let Some(data) = read.remove(&old) {
                    read.insert(new, data);
                }
            }
            if self.as_read.image_reactors.contains_key(&old) {
                let read = &mut Arc::make_mut(&mut self.as_read).image_reactors;
                let moved = self.objects.get(&new);
                if let Some(reactor) = read.remove(&old) {
                    // A caller can have put another object in the reactor's place.
                    if moved.is_none_or(|object| matches!(object, ObjectType::ImageDefinitionReactor(_))) {
                        read.insert(new, reactor);
                    }
                }
            }
            if let Some(blocks) = self.eed_by_handle.remove(&old) {
                self.eed_by_handle.insert(new, blocks);
                if self.read_dwg_eed.remove(&old) {
                    self.read_dwg_eed.insert(new);
                } else {
                    self.read_dwg_eed.remove(&new);
                }
            }
        }
    }

    /// Drop the blocks an application has on an object, but those that decode
    /// where `keeps_others`, since the records left stand for them, and with
    /// `keeps_opaque` those that do not, where another does: a save is refused
    /// over them.
    fn drop_object_raw_eed(
        &mut self,
        handle: Handle,
        app: &str,
        keeps_others: bool,
        keeps_opaque: bool,
    ) -> bool {
        let Some(app_handle) = self.app_ids.get(app).map(|entry| entry.handle.value()) else {
            return false;
        };
        let Some(raw) = self.eed_by_handle.get_mut(&handle) else {
            return false;
        };
        let before = raw.len();
        let wide = self.dwg_source_version.unwrap_or(self.version) >= DxfVersion::AC1021;
        let decodes =
            |bytes: &[u8]| crate::io::dwg::eed_codec::decode_values(bytes, wide, |_| None).is_some();
        let keeps_opaque =
            keeps_opaque && raw.iter().any(|(owner, bytes)| *owner == app_handle && decodes(bytes));
        raw.retain(|(owner, bytes)| {
            *owner != app_handle || if decodes(bytes) { keeps_others } else { keeps_opaque }
        });
        raw.len() != before
    }

    /// The reactors an image definition lists (DXF Reference, IMAGEDEF):
    /// its owner dictionary, then the IMAGEDEF_REACTOR of each image that
    /// uses it. The ones a DWG read kept win; a drawing read from DXF, or
    /// built in code, gets them from its images. AutoCAD lists an image whose
    /// definition has none as unreferenced.
    pub(crate) fn image_definition_reactors(
        &self,
        definition: &crate::objects::ImageDefinition,
    ) -> Vec<Handle> {
        if let Some(saved) = self.reactors_by_handle.get(&definition.handle) {
            return saved.clone();
        }
        let mut reactors = Vec::new();
        if !definition.owner.is_null() {
            reactors.push(definition.owner);
        }
        for entity in self.entities() {
            let EntityType::RasterImage(image) = entity else {
                continue;
            };
            if image.definition_handle != Some(definition.handle) {
                continue;
            }
            if let Some(reactor) = image.definition_reactor_handle.filter(|r| {
                !r.is_null()
                    && matches!(
                        self.objects.get(r),
                        Some(ObjectType::ImageDefinitionReactor(_))
                    )
            }) {
                if !reactors.contains(&reactor) {
                    reactors.push(reactor);
                }
            }
        }
        reactors
    }

    /// The reactors the RASTERVARIABLES object lists: its owner, the named
    /// object dictionary (DXF Reference, RASTERVARIABLES), unless a DWG read
    /// kept others.
    pub(crate) fn raster_variables_reactors(
        &self,
        variables: &crate::objects::RasterVariables,
    ) -> Vec<Handle> {
        if let Some(saved) = self.reactors_by_handle.get(&variables.handle) {
            return saved.clone();
        }
        if variables.owner.is_null() {
            Vec::new()
        } else {
            vec![variables.owner]
        }
    }

    pub fn extension_dictionary_handle(&self, owner: Handle) -> Option<Handle> {
        self.extension_dictionary_handle_or(owner, || {
            self.objects
                .iter()
                .filter_map(|(handle, object)| match object {
                    ObjectType::Dictionary(dictionary)
                        if dictionary.owner == owner && !handle.is_null() =>
                    {
                        Some(*handle)
                    }
                    _ => None,
                })
                .min()
        })
    }

    /// [`Self::extension_dictionary_handle`] with its last step, the walk over
    /// every object for a dictionary `owner` owns, answered from `owned`
    /// ([`Self::owned_dictionaries`]). For a caller that asks for many owners
    /// while the document does not change: the DXF writer asks for every
    /// table record, and walking every object each time made writing
    /// quadratic in records times objects.
    pub fn extension_dictionary_handle_in(
        &self,
        owner: Handle,
        owned: &HashMap<Handle, Handle>,
    ) -> Option<Handle> {
        self.extension_dictionary_handle_or(owner, || owned.get(&owner).copied())
    }

    /// Each owner of a dictionary and that dictionary, the one with the
    /// lowest handle for an owner of several: what the walk in
    /// [`Self::extension_dictionary_handle`] finds for each owner, gathered in
    /// one walk.
    pub fn owned_dictionaries(&self) -> HashMap<Handle, Handle> {
        let mut owned = HashMap::new();
        #[expect(clippy::iter_over_hash_type, reason = "keeps the lowest handle of each owner")]
        for (handle, object) in &self.objects {
            if let ObjectType::Dictionary(dictionary) = object {
                if !handle.is_null() {
                    let first = owned.entry(dictionary.owner).or_insert(*handle);
                    *first = (*first).min(*handle);
                }
            }
        }
        owned
    }

    /// The steps of [`Self::extension_dictionary_handle`] before its walk over
    /// every object, which `walk` takes.
    fn extension_dictionary_handle_or(
        &self,
        owner: Handle,
        walk: impl FnOnce() -> Option<Handle>,
    ) -> Option<Handle> {
        // A record without a handle owns nothing; the search below would
        // otherwise return the root dictionary, whose owner is NULL too.
        if owner.is_null() {
            return None;
        }
        if let Some(entity) = self.get_entity(owner) {
            if let Some(handle) = entity.common().xdictionary_handle {
                return (!handle.is_null()).then_some(handle);
            }
        }
        if let Some(handle) = self.xdic_by_handle.get(&owner).copied() {
            return (!handle.is_null()).then_some(handle);
        }
        if let Some(handle) = match self.objects.get(&owner) {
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
        // A dictionary can own ordinary child dictionaries, so ownership alone
        // is not sufficient to identify an extension dictionary for that
        // specific owner type. Other objects and symbol-table records have at
        // most one owned dictionary here: their extension dictionary.
        if matches!(self.objects.get(&owner), Some(ObjectType::Dictionary(_))) {
            return None;
        }
        walk()
    }

    /// Resolve a named XRecord in `owner`'s extension dictionary.
    pub fn xrecord(&self, owner: Handle, key: &str) -> Option<&crate::objects::XRecord> {
        let dictionary_handle = self.extension_dictionary_handle(owner)?;
        let record_handle = match self.objects.get(&dictionary_handle)? {
            ObjectType::Dictionary(dictionary) => dictionary.get(key)?,
            _ => return None,
        };
        match self.objects.get(&record_handle)? {
            ObjectType::XRecord(record) => Some(record),
            _ => None,
        }
    }

    /// Mutable counterpart of [`CadDocument::xrecord`].
    pub fn xrecord_mut(
        &mut self,
        owner: Handle,
        key: &str,
    ) -> Option<&mut crate::objects::XRecord> {
        let dictionary_handle = self.extension_dictionary_handle(owner)?;
        let record_handle = match self.objects.get(&dictionary_handle)? {
            ObjectType::Dictionary(dictionary) => dictionary.get(key)?,
            _ => return None,
        };
        match self.objects.get_mut(&record_handle)? {
            ObjectType::XRecord(record) => Some(record),
            _ => None,
        }
    }

    /// Reactors of a non-entity object such as a block record.
    pub fn object_reactors(&self, object: Handle) -> &[Handle] {
        self.reactors_by_handle
            .get(&object)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Add `reactor` to a non-entity object's reactors, once.
    ///
    /// An object that was read from a DWG and that the library keeps only as the
    /// bytes of its record can take none that these bytes do not name already: a
    /// save in the format of the file then returns an error that names both, as
    /// long as the reactor names something in the document. Where the object had
    /// reactors in a public list of its own, taking the new one out of that list
    /// takes it back. Where it had none, it cannot be taken back, and the save
    /// goes through once the object or what the reactor names is taken out of
    /// the document.
    pub fn add_object_reactor(&mut self, object: Handle, reactor: Handle) {
        let reactors = self.reactors_by_handle.entry(object).or_default();
        if !reactors.contains(&reactor) {
            reactors.push(reactor);
        }
        if self.dwg_source_version.is_some() {
            Arc::make_mut(&mut self.as_read).asked_reactors.insert((object, reactor));
        }
        // The writers go by the list in the object where that has a member, or
        // had one when it was read, and with a toolset's record in any case.
        let had_own = self.dwg_read_notes.own_reactors.contains(&object);
        let Some(held) = self.objects.get_mut(&object) else {
            return;
        };
        let goes_by_own = had_own || !own_reactors(held).is_empty() || held.toolset_record().is_some();
        if let Some(own) = own_reactors_mut(held).filter(|own| goes_by_own && !own.contains(&reactor)) {
            own.push(reactor);
        }
    }

    /// Whether `object` is the DIMASSOC of a dimension that is no longer in
    /// the drawing (erased). Such an association points at nothing a reader
    /// can resolve, so the writers leave it out. One naming no dimension at
    /// all is kept as it was read.
    pub fn is_orphan_dimension_association(&self, object: &ObjectType) -> bool {
        match object {
            ObjectType::Associative(object) => match &object.data {
                AssociativeData::DimensionAssociation(association) => {
                    !association.dimension.is_null()
                        && self.get_entity(association.dimension).is_none()
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// Whether the writers leave `object` out: an orphan dimension association
    /// (see [`Self::is_orphan_dimension_association`]) or a spatial or layer
    /// index cache, which AutoCAD rebuilds (it discards a DXF one and crashes
    /// on a DWG one without its acceleration data). What a layer index lists goes
    /// with it: see [`Self::layer_index_buffers`].
    pub fn is_unwritten_object(&self, object: &ObjectType) -> bool {
        match object {
            ObjectType::ClassObject(object)
                if matches!(object.data, crate::objects::ClassObjectData::SpatialIndex(_)) =>
            {
                true
            }
            ObjectType::DataObject(object)
                if matches!(object.data, DataObjectData::LayerIndex(_)) =>
            {
                true
            }
            // the same caches kept as opaque records
            ObjectType::Unknown { type_name, .. } => {
                type_name == "SPATIAL_INDEX" || type_name == "LAYER_INDEX"
            }
            _ => self.is_orphan_dimension_association(object),
        }
    }

    /// The `IDBUFFER`s that a layer index names, one for each layer with the
    /// objects on it. They have no owner and nothing else leads to them, so the
    /// writers leave them out with the index. Looks at every object once.
    pub fn layer_index_buffers(&self) -> HashSet<Handle> {
        let indexes = self.objects.values().filter_map(|object| match object {
            ObjectType::DataObject(object) => match &object.data {
                DataObjectData::LayerIndex(index) => Some(index),
                _ => None,
            },
            _ => None,
        });
        let named = indexes.flat_map(|index| index.entries.iter().map(|entry| entry.id_buffer));
        named
            .filter(|handle| {
                matches!(self.objects.get(handle), Some(ObjectType::DataObject(object))
                    if matches!(object.data, DataObjectData::IdBuffer(_)))
            })
            .collect()
    }

    /// Ensure an extension dictionary exists for `owner`.
    pub fn ensure_extension_dictionary(&mut self, owner: Handle) -> Handle {
        if let Some(handle) = self.extension_dictionary_handle(owner) {
            return handle;
        }
        let handle = self.allocate_handle();
        let mut dictionary = crate::objects::Dictionary::new();
        dictionary.handle = handle;
        dictionary.owner = owner;
        dictionary.hard_owner = true;
        self.objects
            .insert(handle, ObjectType::Dictionary(dictionary));
        self.set_extension_dictionary(owner, handle);
        handle
    }

    /// Make `dictionary` the extension dictionary of `owner`: an entity, a
    /// symbol table record or an object.
    pub fn set_extension_dictionary(&mut self, owner: Handle, dictionary: Handle) {
        if let Some(entity) = self.get_entity_mut(owner) {
            entity.common_mut().xdictionary_handle = Some(dictionary);
        }
        self.xdic_by_handle.insert(owner, dictionary);
    }

    /// Ensure a named XRecord and its extension dictionary exist.
    ///
    /// The created dictionary owns its records and is attached through both
    /// the entity common data and the non-entity side map so DWG and DXF
    /// writers observe the same graph.
    pub fn ensure_xrecord(&mut self, owner: Handle, key: &str) -> Handle {
        let dictionary_handle = self.ensure_extension_dictionary(owner);

        if let Some(ObjectType::Dictionary(dictionary)) = self.objects.get(&dictionary_handle) {
            if let Some(handle) = dictionary.get(key) {
                if matches!(self.objects.get(&handle), Some(ObjectType::XRecord(_))) {
                    return handle;
                }
            }
        }

        let record_handle = self.allocate_handle();
        let mut record = crate::objects::XRecord::named(key);
        record.handle = record_handle;
        record.owner = dictionary_handle;
        // A dictionary entry names its dictionary among its reactors, as
        // AutoCAD writes it (`102 {ACAD_REACTORS 330 <dictionary>`).
        record.reactors = vec![dictionary_handle];
        self.objects
            .insert(record_handle, ObjectType::XRecord(record));
        if let Some(ObjectType::Dictionary(dictionary)) = self.objects.get_mut(&dictionary_handle) {
            if let Some((_, handle)) = dictionary
                .entries
                .iter_mut()
                .find(|(name, _)| name.eq_ignore_ascii_case(key))
            {
                *handle = record_handle;
            } else {
                dictionary.add_entry(key, record_handle);
            }
        }
        record_handle
    }

    /// Returns the Named Objects Dictionary (root dictionary) if present.
    pub fn named_objects_dictionary(&self) -> Option<&crate::objects::Dictionary> {
        match self.objects.get(&self.header.named_objects_dict_handle)? {
            ObjectType::Dictionary(dict) => Some(dict),
            _ => None,
        }
    }

    /// Mutable counterpart of [`CadDocument::named_objects_dictionary`].
    pub fn named_objects_dictionary_mut(&mut self) -> Option<&mut crate::objects::Dictionary> {
        match self
            .objects
            .get_mut(&self.header.named_objects_dict_handle)?
        {
            ObjectType::Dictionary(dict) => Some(dict),
            _ => None,
        }
    }

    /// Ensure the Named Objects Dictionary exists, allocating and inserting a new root dictionary if missing.
    pub fn ensure_named_objects_dictionary(&mut self) -> Handle {
        let mut root_handle = self.header.named_objects_dict_handle;
        if root_handle.is_null()
            || !matches!(
                self.objects.get(&root_handle),
                Some(ObjectType::Dictionary(_))
            )
        {
            root_handle = self.allocate_handle();
            let mut root = crate::objects::Dictionary::new();
            root.handle = root_handle;
            self.objects
                .insert(root_handle, ObjectType::Dictionary(root));
            self.header.named_objects_dict_handle = root_handle;
        }
        root_handle
    }

    /// Resolve a sub-dictionary by name from the Named Objects Dictionary.
    pub fn get_subdictionary(&self, name: &str) -> Option<Handle> {
        self.named_objects_dictionary()?.get(name)
    }

    /// Ensure a named sub-dictionary exists under the Named Objects Dictionary.
    /// If it already exists, its handle is returned; otherwise, a new dictionary is allocated,
    /// owned by the root dictionary, inserted into `objects`, and registered under `name`.
    pub fn ensure_subdictionary(&mut self, name: &str) -> Handle {
        let root_handle = self.ensure_named_objects_dictionary();
        if let Some(ObjectType::Dictionary(root)) = self.objects.get(&root_handle) {
            if let Some(existing) = root.get(name) {
                if matches!(self.objects.get(&existing), Some(ObjectType::Dictionary(_))) {
                    return existing;
                }
            }
        }

        let sub_handle = self.allocate_handle();
        let mut sub_dict = crate::objects::Dictionary::new();
        sub_dict.handle = sub_handle;
        sub_dict.owner = root_handle;
        self.objects
            .insert(sub_handle, ObjectType::Dictionary(sub_dict));

        if let Some(ObjectType::Dictionary(root)) = self.objects.get_mut(&root_handle) {
            root.insert(name, sub_handle);
        }

        sub_handle
    }

    /// Remove a named sub-dictionary from the Named Objects Dictionary and remove its object from the document.
    /// Returns the removed sub-dictionary handle if found.
    pub fn remove_subdictionary(&mut self, name: &str) -> Option<Handle> {
        let root_handle = self.header.named_objects_dict_handle;
        let sub_handle = match self.objects.get_mut(&root_handle)? {
            ObjectType::Dictionary(root) => root.remove(name)?,
            _ => return None,
        };
        self.objects.remove(&sub_handle);
        Some(sub_handle)
    }

    /// Return the group with the given name from the `ACAD_GROUP` dictionary.
    pub fn get_group(&self, name: &str) -> Option<&crate::objects::Group> {
        let group_dict_handle = self.header.acad_group_dict_handle;
        let ObjectType::Dictionary(dict) = self.objects.get(&group_dict_handle)? else {
            return None;
        };
        let group_handle = dict.get(name)?;
        match self.objects.get(&group_handle)? {
            ObjectType::Group(group) => Some(group),
            _ => None,
        }
    }

    /// Mutable counterpart of [`CadDocument::get_group`].
    pub fn get_group_mut(&mut self, name: &str) -> Option<&mut crate::objects::Group> {
        let group_dict_handle = self.header.acad_group_dict_handle;
        let group_handle = match self.objects.get(&group_dict_handle)? {
            ObjectType::Dictionary(dict) => dict.get(name)?,
            _ => return None,
        };
        match self.objects.get_mut(&group_handle)? {
            ObjectType::Group(group) => Some(group),
            _ => None,
        }
    }

    /// Return the group with the given handle.
    pub fn get_group_by_handle(&self, handle: Handle) -> Option<&crate::objects::Group> {
        match self.objects.get(&handle)? {
            ObjectType::Group(group) => Some(group),
            _ => None,
        }
    }

    /// Mutable counterpart of [`CadDocument::get_group_by_handle`].
    pub fn get_group_by_handle_mut(
        &mut self,
        handle: Handle,
    ) -> Option<&mut crate::objects::Group> {
        match self.objects.get_mut(&handle)? {
            ObjectType::Group(group) => Some(group),
            _ => None,
        }
    }

    /// Iterate over all groups defined in the document.
    pub fn groups(&self) -> impl Iterator<Item = &crate::objects::Group> + '_ {
        self.objects.values().filter_map(|obj| match obj {
            ObjectType::Group(group) => Some(group),
            _ => None,
        })
    }

    /// Create a named group containing the given entity handles, registering it in `ACAD_GROUP`
    /// and adding the group reactor to each referenced entity.
    pub fn create_group(
        &mut self,
        name: &str,
        entities: &[Handle],
    ) -> Result<Handle> {
        if name.is_empty() {
            return Err(crate::error::DxfError::Custom(
                "group name cannot be empty".into(),
            ));
        }

        let mut group_dict_handle = self.header.acad_group_dict_handle;
        if group_dict_handle.is_null()
            || !matches!(
                self.objects.get(&group_dict_handle),
                Some(ObjectType::Dictionary(_))
            )
        {
            group_dict_handle = self.ensure_subdictionary("ACAD_GROUP");
            self.header.acad_group_dict_handle = group_dict_handle;
        }

        let group_handle = self.allocate_handle();
        let mut group = crate::objects::Group::new(name);
        group.handle = group_handle;
        group.owner = group_dict_handle;

        for &e in entities {
            group.add_entity(e);
            if let Some(entity) = self.get_entity_mut(e) {
                if !entity.common().reactors.contains(&group_handle) {
                    entity.common_mut().reactors.push(group_handle);
                }
            }
        }

        self.objects.insert(group_handle, ObjectType::Group(group));

        if let Some(ObjectType::Dictionary(dict)) = self.objects.get_mut(&group_dict_handle) {
            dict.insert(name, group_handle);
        }

        Ok(group_handle)
    }

    /// Create an unnamed group containing the given entity handles.
    /// Allocates an auto-incremented `*An` name according to AutoCAD conventions.
    pub fn create_unnamed_group(&mut self, entities: &[Handle]) -> Result<Handle> {
        let mut group_dict_handle = self.header.acad_group_dict_handle;
        if group_dict_handle.is_null()
            || !matches!(
                self.objects.get(&group_dict_handle),
                Some(ObjectType::Dictionary(_))
            )
        {
            group_dict_handle = self.ensure_subdictionary("ACAD_GROUP");
            self.header.acad_group_dict_handle = group_dict_handle;
        }

        let name = {
            let dict = match self.objects.get(&group_dict_handle) {
                Some(ObjectType::Dictionary(d)) => d,
                _ => return Err(crate::error::DxfError::Custom("ACAD_GROUP missing".into())),
            };
            let mut i = 1;
            loop {
                let candidate = format!("*A{}", i);
                if !dict.contains_key(&candidate) {
                    break candidate;
                }
                i += 1;
            }
        };

        let group_handle = self.allocate_handle();
        let mut group = crate::objects::Group::new(&name);
        group.handle = group_handle;
        group.owner = group_dict_handle;
        group.unnamed = true;

        for &e in entities {
            group.add_entity(e);
            if let Some(entity) = self.get_entity_mut(e) {
                if !entity.common().reactors.contains(&group_handle) {
                    entity.common_mut().reactors.push(group_handle);
                }
            }
        }

        self.objects.insert(group_handle, ObjectType::Group(group));

        if let Some(ObjectType::Dictionary(dict)) = self.objects.get_mut(&group_dict_handle) {
            dict.insert(&name, group_handle);
        }

        Ok(group_handle)
    }

    /// Add an entity to an existing group, updating both the group's entity list and the entity's reactors.
    pub fn add_entity_to_group(
        &mut self,
        group_name: &str,
        entity: Handle,
    ) -> Result<()> {
        let group_dict_handle = self.header.acad_group_dict_handle;
        let group_handle = match self.objects.get(&group_dict_handle) {
            Some(ObjectType::Dictionary(dict)) => dict.get(group_name).ok_or_else(|| {
                crate::error::DxfError::Custom(format!("group not found: {}", group_name))
            })?,
            _ => {
                return Err(crate::error::DxfError::Custom(
                    "ACAD_GROUP dictionary missing".into(),
                ))
            }
        };

        if let Some(ObjectType::Group(group)) = self.objects.get_mut(&group_handle) {
            group.add_entity(entity);
        } else {
            return Err(crate::error::DxfError::Custom(
                "group object missing".into(),
            ));
        }

        if let Some(e) = self.get_entity_mut(entity) {
            if !e.common().reactors.contains(&group_handle) {
                e.common_mut().reactors.push(group_handle);
            }
        }

        Ok(())
    }

    /// Remove an entity from a group, updating both the group's entity list and detaching the group reactor.
    pub fn remove_entity_from_group(
        &mut self,
        group_name: &str,
        entity: Handle,
    ) -> Result<()> {
        let group_dict_handle = self.header.acad_group_dict_handle;
        let group_handle = match self.objects.get(&group_dict_handle) {
            Some(ObjectType::Dictionary(dict)) => dict.get(group_name).ok_or_else(|| {
                crate::error::DxfError::Custom(format!("group not found: {}", group_name))
            })?,
            _ => {
                return Err(crate::error::DxfError::Custom(
                    "ACAD_GROUP dictionary missing".into(),
                ))
            }
        };

        if let Some(ObjectType::Group(group)) = self.objects.get_mut(&group_handle) {
            group.remove_entity(entity);
        } else {
            return Err(crate::error::DxfError::Custom(
                "group object missing".into(),
            ));
        }

        if let Some(e) = self.get_entity_mut(entity).filter(|e| e.common().has_extras()) {
            e.common_mut().reactors.retain(|&r| r != group_handle);
        }

        Ok(())
    }

    /// Remove a group from `ACAD_GROUP`, delete the group object, and remove its reactor handle from grouped entities.
    /// Returns the removed `Group` if found.
    pub fn remove_group(&mut self, name: &str) -> Option<crate::objects::Group> {
        let group_dict_handle = self.header.acad_group_dict_handle;
        let group_handle = match self.objects.get_mut(&group_dict_handle)? {
            ObjectType::Dictionary(dict) => dict.remove(name)?,
            _ => return None,
        };

        let group = match self.objects.remove(&group_handle)? {
            ObjectType::Group(g) => g,
            other => {
                self.objects.insert(group_handle, other);
                return None;
            }
        };

        for &e in &group.entities {
            if let Some(entity) = self.get_entity_mut(e).filter(|e| e.common().has_extras()) {
                entity.common_mut().reactors.retain(|&r| r != group_handle);
            }
        }

        Some(group)
    }

    /// Assign dictionary keys to XRecord objects after file loading.
    pub fn resolve_xrecord_names(&mut self) {
        let mut names: Vec<(Handle, String)> = self
            .objects
            .values()
            .filter_map(|object| match object {
                ObjectType::Dictionary(dictionary) => Some(
                    dictionary
                        .entries
                        .iter()
                        .map(|(name, handle)| (*handle, name.clone()))
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            })
            .flatten()
            .collect();
        names.sort_by_key(|(handle, name)| (handle.value(), name.clone()));
        for (handle, name) in names {
            if let Some(ObjectType::XRecord(record)) = self.objects.get_mut(&handle) {
                record.name = name;
            }
        }
    }

    /// A table style's name is its key in the table style dictionary; the
    /// record's own string is its description, empty for most styles, and is
    /// what the writers store there. Each row's text style is the one its
    /// handle points at.
    pub fn resolve_table_style_names(&mut self) {
        let names: HashMap<Handle, String> = self
            .objects
            .values()
            .filter_map(|object| match object {
                ObjectType::Dictionary(dictionary) => Some(dictionary.entries.iter()),
                _ => None,
            })
            .flatten()
            .filter(|(_, handle)| {
                matches!(self.objects.get(handle), Some(ObjectType::TableStyle(_)))
            })
            .map(|(name, handle)| (*handle, name.clone()))
            .collect();
        let text_styles: HashMap<Handle, String> = self
            .text_styles
            .iter()
            .map(|style| (style.handle, style.name.clone()))
            .collect();
        #[expect(clippy::iter_over_hash_type, reason = "each value is changed on its own")]
        for (handle, object) in self.objects.iter_mut() {
            let ObjectType::TableStyle(style) = object else {
                continue;
            };
            if let Some(name) = names.get(handle) {
                style.name = name.clone();
            }
            for row in [
                &mut style.data_row_style,
                &mut style.header_row_style,
                &mut style.title_row_style,
            ] {
                if let Some(name) = row.text_style_handle.and_then(|h| text_styles.get(&h)) {
                    row.text_style_name = name.clone();
                }
            }
        }
    }

    /// An MLEADERSTYLE's name is its key in the ACAD_MLEADERSTYLE dictionary;
    /// group 3 is only its description (AutoCAD's "Annotative" style has
    /// `3 Standard`). Name every style the dictionary lists; the others keep the
    /// name taken from group 3.
    pub(crate) fn name_mleader_styles_from_dictionary(&mut self) {
        let Some(ObjectType::Dictionary(root)) =
            self.objects.get(&self.header.named_objects_dict_handle)
        else {
            return;
        };
        let Some(dictionary) = root.get("ACAD_MLEADERSTYLE") else {
            return;
        };
        let Some(ObjectType::Dictionary(styles)) = self.objects.get(&dictionary) else {
            return;
        };
        let names: Vec<(Handle, String)> = styles
            .entries
            .iter()
            .map(|(name, handle)| (*handle, name.clone()))
            .collect();
        for (handle, name) in names {
            if let Some(ObjectType::MultiLeaderStyle(style)) = self.objects.get_mut(&handle) {
                style.name = name;
            }
        }
    }

    /// Assign dictionary keys to Group objects after file loading.
    pub fn resolve_group_names(&mut self) {
        let group_dict_handle = self.header.acad_group_dict_handle;
        let group_names: Vec<(Handle, String)> = match self.objects.get(&group_dict_handle) {
            Some(ObjectType::Dictionary(dict)) => dict
                .entries
                .iter()
                .map(|(name, handle)| (*handle, name.clone()))
                .collect(),
            _ => Vec::new(),
        };
        for (handle, name) in group_names {
            if let Some(ObjectType::Group(group)) = self.objects.get_mut(&handle) {
                group.name = name;
            }
        }
    }

    /// Project typed properties whose authoritative storage is a named
    /// XRecord onto their public object models.
    pub fn resolve_xrecord_backed_properties(&mut self) {
        // Older DWG versions down-save multiline attributes as TEXT plus an
        // ACAD_MLATT record. The outer tag may have an artificial _001 suffix;
        // group 2 before the embedded object is the actual attribute tag.
        let multiline_tags: HashMap<Handle, String> = self
            .objects
            .values()
            .filter_map(|object| {
                let ObjectType::Dictionary(dictionary) = object else {
                    return None;
                };
                let record = dictionary.get("ACAD_MLATT")?;
                let Some(ObjectType::XRecord(record)) = self.objects.get(&record) else {
                    return None;
                };
                if !record.entries_complete {
                    return None;
                }
                record
                    .entries
                    .iter()
                    .take_while(|e| e.code != 1)
                    .find_map(|e| match (e.code, &e.value) {
                        (2, crate::objects::XRecordValue::String(tag)) => {
                            Some((dictionary.owner, tag.clone()))
                        }
                        _ => None,
                    })
            })
            .collect();
        if !multiline_tags.is_empty() {
            let lacks_tag = |handle: Handle, tag: &str| {
                multiline_tags.get(&handle).is_some_and(|whole| whole != tag)
            };
            let changed = self.entities_mut_where(|entity| match entity {
                EntityType::AttributeDefinition(a) => lacks_tag(a.common.handle, &a.tag),
                EntityType::Insert(i) => {
                    i.attributes.iter().any(|a| lacks_tag(a.common.handle, &a.tag))
                }
                _ => false,
            });
            for entity in changed {
                match entity {
                    EntityType::AttributeDefinition(a) => {
                        if let Some(tag) = multiline_tags.get(&a.common.handle) {
                            a.tag = tag.clone();
                        }
                    }
                    EntityType::Insert(i) => {
                        for a in &mut i.attributes {
                            if let Some(tag) = multiline_tags.get(&a.common.handle) {
                                a.tag = tag.clone();
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let advanced_values: HashMap<Handle, Vec<XRecordEntry>> = self
            .objects
            .values()
            .filter_map(|object| match object {
                ObjectType::Dictionary(dictionary) => {
                    let record = dictionary.get("ADVMATERIAL")?;
                    match self.objects.get(&record) {
                        Some(ObjectType::XRecord(xrecord)) => {
                            Some((dictionary.handle, xrecord.entries.clone()))
                        }
                        _ => None,
                    }
                }
                _ => None,
            })
            .collect();
        let mut material_maps = HashMap::new();
        #[expect(clippy::iter_over_hash_type, reason = "each record goes under its own key")]
        for object in self.objects.values() {
            let ObjectType::Dictionary(dictionary) = object else {
                continue;
            };
            for name in [
                "DIFFUSE",
                "SPECULAR",
                "REFLECTION",
                "OPACITY",
                "BUMP",
                "REFRACTION",
                "NORMAL",
            ] {
                let Some(record) = dictionary.get(name) else {
                    continue;
                };
                let Some(ObjectType::XRecord(xrecord)) = self.objects.get(&record) else {
                    continue;
                };
                if let Some(texture) = material_checker_texture(&xrecord.entries) {
                    material_maps.insert((dictionary.handle, name), texture);
                }
            }
        }
        #[expect(clippy::iter_over_hash_type, reason = "each value is changed on its own")]
        for object in self.objects.values_mut() {
            let ObjectType::Material(material) = object else {
                continue;
            };
            let Some(dictionary) = material.xdictionary_handle else {
                continue;
            };
            if let Some(entries) = advanced_values.get(&dictionary) {
                material.advanced_data_present = true;
                material.take_advanced_values(entries);
            }

            for (name, map) in [
                ("DIFFUSE", &mut material.diffuse_map),
                ("SPECULAR", &mut material.specular_map),
                ("REFLECTION", &mut material.reflection_map),
                ("OPACITY", &mut material.opacity_map),
                ("BUMP", &mut material.bump_map),
                ("REFRACTION", &mut material.refraction_map),
                ("NORMAL", &mut material.normal_map),
            ] {
                // The checker texture comes from the asset XRecord; the
                // native map fields stay as read, because the DWG writer
                // re-emits them and a strict reader rejects a material
                // record whose map source no longer matches its body.
                if let Some(texture) = material_maps.get(&(dictionary, name)) {
                    map.texture = Some(texture.clone());
                }
            }
        }
    }

    /// Read the annotation scale attached to a viewport.
    pub fn viewport_annotation_scale(&self, viewport: Handle) -> Option<Handle> {
        self.xrecord(viewport, "ASDK_XREC_ANNOTATION_SCALE_INFO")?
            .annotation_scale_handle()
    }

    /// Set the annotation scale attached to a viewport.
    pub fn set_viewport_annotation_scale(&mut self, viewport: Handle, scale: Handle) {
        self.ensure_xrecord(viewport, "ASDK_XREC_ANNOTATION_SCALE_INFO");
        if let Some(record) = self.xrecord_mut(viewport, "ASDK_XREC_ANNOTATION_SCALE_INFO") {
            record.set_annotation_scale_handle(scale);
        }
    }

    /// Read Autodesk subdivision-mesh UVW coordinates.
    pub fn mesh_texture_coordinates(&self, mesh: Handle) -> Vec<Vector3> {
        self.xrecord(mesh, "ADSK_XREC_SUBDVERTEXTEXCOORDS")
            .map(|record| record.mesh_texture_coordinates())
            .unwrap_or_default()
    }

    /// Replace Autodesk subdivision-mesh UVW coordinates.
    pub fn set_mesh_texture_coordinates(&mut self, mesh: Handle, coordinates: &[Vector3]) {
        self.ensure_xrecord(mesh, "ADSK_XREC_SUBDVERTEXTEXCOORDS");
        if let Some(record) = self.xrecord_mut(mesh, "ADSK_XREC_SUBDVERTEXTEXCOORDS") {
            record.set_mesh_texture_coordinates(coordinates);
        }
    }

    /// Set an Autodesk viewport-specific layer override.
    pub fn set_layer_viewport_override(
        &mut self,
        layer: Handle,
        kind: crate::objects::KnownXRecordKind,
        viewport: Handle,
        value: crate::objects::XRecordValue,
    ) -> bool {
        let (key, section, value_code) = match kind {
            crate::objects::KnownXRecordKind::LayerViewportAlphaOverride => {
                ("ADSK_XREC_LAYER_ALPHA_OVR", "ADSK_LYR_ALPHA_OVERRIDE", 440)
            }
            crate::objects::KnownXRecordKind::LayerViewportColorOverride => {
                ("ADSK_XREC_LAYER_COLOR_OVR", "ADSK_LYR_COLOR_OVERRIDE", 420)
            }
            crate::objects::KnownXRecordKind::LayerViewportLinetypeOverride => (
                "ADSK_XREC_LAYER_LINETYPE_OVR",
                "ADSK_LYR_LINETYPE_OVERRIDE",
                343,
            ),
            crate::objects::KnownXRecordKind::LayerViewportLineweightOverride => {
                ("ADSK_XREC_LAYER_LINEWT_OVR", "ADSK_LYR_LINEWT_OVERRIDE", 91)
            }
            _ => return false,
        };
        let valid_value = match value_code {
            343 => matches!(value, crate::objects::XRecordValue::Handle(_)),
            91 | 420 | 440 => {
                matches!(value, crate::objects::XRecordValue::Int32(_))
            }
            _ => false,
        };
        if !valid_value {
            return false;
        }
        self.ensure_xrecord(layer, key);
        if let Some(record) = self.xrecord_mut(layer, key) {
            record.set_layer_viewport_override(section, value_code, viewport, value);
            true
        } else {
            false
        }
    }

    /// Read all viewport-specific overrides of one kind from a layer.
    pub fn layer_viewport_overrides(
        &self,
        layer: Handle,
        kind: crate::objects::KnownXRecordKind,
    ) -> Vec<(Handle, crate::objects::XRecordValue)> {
        let (key, value_code) = match kind {
            crate::objects::KnownXRecordKind::LayerViewportAlphaOverride => {
                ("ADSK_XREC_LAYER_ALPHA_OVR", 440)
            }
            crate::objects::KnownXRecordKind::LayerViewportColorOverride => {
                ("ADSK_XREC_LAYER_COLOR_OVR", 420)
            }
            crate::objects::KnownXRecordKind::LayerViewportLinetypeOverride => {
                ("ADSK_XREC_LAYER_LINETYPE_OVR", 343)
            }
            crate::objects::KnownXRecordKind::LayerViewportLineweightOverride => {
                ("ADSK_XREC_LAYER_LINEWT_OVR", 91)
            }
            _ => return Vec::new(),
        };
        // Renderers ask this once per entity for every viewport, so it must not
        // fall back to `xrecord`'s scan over all objects for the many layers
        // that have no extension dictionary. Every reader and
        // `ensure_extension_dictionary` register a layer's dictionary here.
        let Some(dictionary) = self.xdic_by_handle.get(&layer) else {
            return Vec::new();
        };
        let record = match self.objects.get(dictionary) {
            Some(ObjectType::Dictionary(dictionary)) => dictionary.get(key),
            _ => None,
        };
        match record.and_then(|handle| self.objects.get(&handle)) {
            Some(ObjectType::XRecord(record)) => record.layer_viewport_overrides(value_code),
            _ => Vec::new(),
        }
    }

    /// Walk the ownership chain upward from `start` (inclusive) and report
    /// whether it passes through `target`. Bounded to avoid cycles.
    pub fn owner_chain_reaches(&self, start: Handle, target: Handle) -> bool {
        let mut cur = start;
        for _ in 0..16 {
            if cur == target {
                return true;
            }
            match self.object_owner(cur) {
                Some(next) if next != cur && next.value() != 0 => cur = next,
                _ => break,
            }
        }
        cur == target
    }

    /// Resolve the visibility parameter governing a dynamic block definition,
    /// if that block carries one (via its ACAD_ENHANCEDBLOCK evaluation graph).
    pub fn block_visibility_param_for_def(
        &self,
        def_block: Handle,
    ) -> Option<&crate::objects::BlockVisibilityParameter> {
        self.block_visibility_params
            .values()
            .find(|p| self.owner_chain_reaches(p.owner, def_block))
    }

    /// Resolve the dynamic visibility parameter for a block reference (INSERT),
    /// returning `(dynamic_definition_block, parameter)`.
    ///
    /// An evaluated (anonymous) block reference records its dynamic definition
    /// through an `AcDbBlockRepresentationData` object reachable from the
    /// INSERT's extension dictionary. That definition's enhanced-block graph
    /// then carries the visibility parameter.
    pub fn dynamic_visibility_for_insert(
        &self,
        insert_handle: Handle,
    ) -> Option<(Handle, &crate::objects::BlockVisibilityParameter)> {
        let def_block = self.dynamic_definition_for_insert(insert_handle)?;
        let param = self.block_visibility_param_for_def(def_block)?;
        Some((def_block, param))
    }

    /// Resolve the original dynamic definition of an INSERT.
    ///
    /// Evaluated anonymous blocks point back through an
    /// `AcDbBlockRepresentationData` object. A direct reference to the
    /// definition needs no representation object and falls back to the INSERT
    /// block-record handle.
    pub fn dynamic_definition_for_insert(&self, insert_handle: Handle) -> Option<Handle> {
        let EntityType::Insert(insert) = self.get_entity(insert_handle)? else {
            return None;
        };
        // The representation lies under the INSERT's extension dictionary:
        // search down from it (as deep as an owner chain is followed), not
        // through every representation of the drawing.
        if let Some(xdict) = insert.common.xdictionary_handle {
            let mut level = vec![xdict];
            for _ in 0..16 {
                let mut next = Vec::new();
                for handle in level {
                    if let Some(definition) = self.block_representations.get(&handle) {
                        if self.owner_chain_reaches(handle, xdict) {
                            return Some(*definition);
                        }
                    }
                    match self.objects.get(&handle) {
                        Some(ObjectType::Dictionary(d)) => next.extend(d.entries.iter().map(|(_, h)| *h)),
                        Some(ObjectType::DictionaryWithDefault(d)) => next.extend(d.entries.iter().map(|(_, h)| *h)),
                        _ => {}
                    }
                }
                if next.is_empty() {
                    break;
                }
                level = next;
            }
        }
        self.block_records
            .get(&insert.block_name)
            .map(|record| record.handle)
    }

    /// Create the first (or a further) evaluated anonymous block `*U<n>` of a
    /// dynamic block, as AutoCAD does when a reference naming the dynamic
    /// block itself is evaluated: an anonymous block record carrying the
    /// `AcDbBlockRepBTag` extended data that points back at `definition`.
    /// Returns the new record's handle.
    ///
    /// The record starts empty; its geometry is up to the caller.
    pub fn create_evaluated_block(&mut self, definition: Handle) -> Result<Handle> {
        if !self.is_dynamic_block(definition) {
            return Err("Expected a dynamic block definition".into());
        }
        let next = self
            .block_records
            .iter()
            .filter_map(|b| b.name.strip_prefix("*U")?.parse::<u64>().ok())
            .max()
            .map_or(1, |n| n + 1);
        let tag = match self.app_ids.get("AcDbBlockRepBTag") {
            Some(app) => app.handle,
            None => {
                let mut app = AppId::new("AcDbBlockRepBTag");
                app.set_handle(self.allocate_handle());
                let handle = app.handle;
                self.app_ids.add(app)?;
                handle
            }
        };
        let mut record = BlockRecord::new(format!("*U{next}"));
        record.handle = self.allocate_handle();
        record.block_entity_handle = self.allocate_handle();
        record.block_end_handle = self.allocate_handle();
        record.flags.anonymous = true;
        let handle = record.handle;
        self.block_records.add(record)?;
        let wide = self.dwg_source_version.unwrap_or(self.version) >= DxfVersion::AC1021;
        let payload = crate::io::dwg::eed_codec::encode_values_with_encoding(
            wide,
            &[XDataValue::Integer16(1), XDataValue::Handle(definition)],
            encoding_rs::WINDOWS_1252.into(),
            30,
            |_| 0,
        );
        self.set_created_object_eed(handle, vec![(tag.value(), payload)]);
        Ok(handle)
    }

    pub fn copy_evaluated_block_metadata(&mut self, source: Handle, target: Handle) -> Result<()> {
        for handle in [source, target] {
            if !self
                .block_records
                .iter()
                .any(|b| b.handle == handle && b.name.starts_with("*U"))
            {
                return Err("Expected an evaluated anonymous block record".into());
            }
        }
        let dictionary = if let Some(handle) = self.extension_dictionary_handle(source) {
            match self.objects.get(&handle) {
                Some(ObjectType::Dictionary(d))
                    if d.entries.is_empty() && d.xdictionary_handle.is_none() =>
                {
                    Some(d.clone())
                }
                _ => return Err("Evaluated block has additional object relationships".into()),
            }
        } else {
            None
        };
        if source != target {
            if let Some(data) = self.eed_by_handle.get(&source).cloned() {
                self.set_created_object_eed(target, data);
            }
        }
        if let Some(mut dictionary) = dictionary {
            let handle = self.allocate_handle();
            dictionary.handle = handle;
            dictionary.owner = target;
            dictionary.reactors.clear();
            self.objects
                .insert(handle, ObjectType::Dictionary(dictionary));
            self.xdic_by_handle.insert(target, handle);
        }
        Ok(())
    }

    /// Resolve handle references after reading a DXF file.
    ///
    /// This performs a simplified version of the two-phase build:
    ///
    /// Whether any symbol-table entry carries a NULL handle (typical for
    /// programmatically added entries: `Layer::new` + `layers.add` never
    /// assigns one).
    pub(crate) fn has_null_table_entries(&self) -> bool {
        macro_rules! has_null {
            ($table:expr) => {
                $table.iter().any(|e| e.handle().is_null())
            };
        }
        has_null!(self.layers)
            || has_null!(self.line_types)
            || has_null!(self.text_styles)
            || has_null!(self.dim_styles)
            || has_null!(self.app_ids)
            || has_null!(self.views)
            || has_null!(self.vports)
            || has_null!(self.ucss)
            || has_null!(self.vx_table)
            || has_null!(self.block_records)
    }

    /// Re-key symbol-table entries renamed in place through `iter_mut` /
    /// `get_mut`, so name-based lookups resolve them again.
    ///
    /// Tables key entries by the normalized name captured at insertion.
    /// Assigning `layer.name` directly leaves the entry reachable only under
    /// its old name, and every later name lookup misses — the DWG writer then
    /// emits a NULL layer hard pointer for entities on that layer, leaving an
    /// invalid drawing (issue #80). The DWG and
    /// DXF writers call this on their output copy; call it directly after an
    /// in-place rename to repair the live document too.
    ///
    /// [`rename_layer`](Self::rename_layer) and [`Table::rename`] keep keys in
    /// sync on their own, so this is a no-op after either. Returns the number
    /// of re-keyed entries.
    ///
    /// Entities, and the header's current-layer/style names, are updated to the
    /// new name where the rename is unambiguous, so an in-place rename keeps
    /// the drawing's appearance rather than dropping entities to layer "0".
    pub fn resync_table_keys(&mut self) -> usize {
        let layers = self.layers.resync_keys();
        let line_types = self.line_types.resync_keys();
        let text_styles = self.text_styles.resync_keys();
        let renamed = layers.len()
            + line_types.len()
            + text_styles.len()
            + self.dim_styles.resync_keys().len()
            + self.app_ids.resync_keys().len()
            + self.views.resync_keys().len()
            + self.vports.resync_keys().len()
            + self.ucss.resync_keys().len()
            + self.vx_table.resync_keys().len()
            + self.block_records.resync_keys().len();
        if renamed == 0 {
            return 0;
        }
        self.apply_table_renames(&layers, &line_types, &text_styles);
        renamed
    }

    /// Rebuild missing polyline vertex ids from geometric constraint edges.
    ///
    /// Drawing formats before R2010 cannot store LWPOLYLINE vertex ids, but
    /// associative edge constraints already persist their endpoints as vertex
    /// id pairs, and AutoCAD keeps the ids in a round-trip record. A document
    /// read from such a format therefore carries
    /// resolvable constraint references into a polyline that has no ids at
    /// all, and re-encoding to R2010+ leaves those references dangling. A
    /// polyline with such a record takes its ids from it. Each other
    /// constrained polyline whose vertices are all unnumbered is renumbered
    /// along the edge chain described by its constraints; polylines that
    /// already carry ids, that no constraint references, or whose edge chain
    /// does not cover every vertex are left untouched. Returns the number of
    /// renumbered polylines.
    ///
    /// Only a renumbered polyline loses its stored record, which lacks the new
    /// ids, is reported to an active [`EntityChangeRecorder`] and is copied
    /// out of an `Arc` it shares with a clone of the document. Every other
    /// entity stays the one it was, stored record included.
    pub fn restore_constraint_vertex_ids(&mut self) -> usize {
        let owned = self.owned_dictionaries();
        self.number_polylines(&owned).len()
    }

    /// [`Self::restore_constraint_vertex_ids`]; `owned` is
    /// [`Self::owned_dictionaries`].
    fn number_polylines(&mut self, owned: &HashMap<Handle, Handle>) -> Vec<vertex_ids::Numbered> {
        use std::collections::BTreeSet;

        let mut assigned = Vec::new();
        let stored: Vec<(Handle, Vec<i32>)> = self
            .entities()
            .filter_map(|entity| match entity {
                EntityType::LwPolyline(polyline)
                    if polyline.vertices.iter().all(|vertex| vertex.vertex_id == 0) =>
                {
                    let ids = self.stored_vertex_ids(polyline.common.handle, owned)?;
                    (ids.len() == polyline.vertices.len()).then_some((polyline.common.handle, ids))
                }
                _ => None,
            })
            .collect();
        for (handle, ids) in stored {
            let record = self.get_entity(handle).and_then(|entity| entity.common().raw_record.clone());
            if let Some(EntityType::LwPolyline(polyline)) = self.get_entity_mut(handle) {
                for (vertex, id) in polyline.vertices.iter_mut().zip(ids) {
                    vertex.vertex_id = id;
                }
                assigned.push(vertex_ids::Numbered { polyline: handle, from_record: true, stored: record });
            }
        }

        // Directed edge endpoints referenced by geometric dependencies, keyed
        // by the host entity handle.
        let mut edges: HashMap<u64, Vec<(i32, i32)>> = HashMap::new();
        #[expect(clippy::iter_over_hash_type, reason = "the edges are sorted below")]
        for object in self.objects.values() {
            let ObjectType::Associative(object) = object else {
                continue;
            };
            let AssociativeData::GeomDependency(geom) = &object.data else {
                continue;
            };
            let subent = &geom.persistent_subent;
            if !subent.class_name.ends_with("EdgePersSubentId") || subent.values.len() < 3 {
                continue;
            }
            edges
                .entry(geom.dependency.dependent_on.value())
                .or_default()
                .push((subent.values[1], subent.values[2]));
        }
        if edges.is_empty() {
            return assigned;
        }

        // Find the polylines to renumber before changing anything: a mutable
        // walk over the entities would drop every stored record.
        let mut renumbered: Vec<(usize, Vec<i32>)> = Vec::new();
        for (index, entity) in self.entities.iter().enumerate() {
            let EntityType::LwPolyline(polyline) = entity.as_ref() else {
                continue;
            };
            if polyline.vertices.iter().any(|vertex| vertex.vertex_id != 0) {
                continue;
            }
            let Some(edge_list) = edges.get_mut(&polyline.common.handle.value()) else {
                continue;
            };
            edge_list.sort_unstable();
            let vertex_count = polyline.vertices.len();
            let mut successor: HashMap<i32, i32> = HashMap::new();
            let mut indegree: HashMap<i32, usize> = HashMap::new();
            for &mut (from, to) in edge_list {
                // Where the edges fork, follow the lowest id.
                successor.entry(from).or_insert(to);
                *indegree.entry(to).or_insert(0) += 1;
            }
            let mut start = successor
                .keys()
                .copied()
                .filter(|id| indegree.get(id).copied().unwrap_or(0) == 0)
                .min();
            if start.is_none() {
                start = successor.keys().copied().min();
            }
            let Some(mut current) = start else {
                continue;
            };
            let mut chain = Vec::with_capacity(vertex_count);
            let mut seen = BTreeSet::new();
            loop {
                if !seen.insert(current) {
                    break;
                }
                chain.push(current);
                match successor.get(&current) {
                    Some(&next) if chain.len() < vertex_count => current = next,
                    _ => break,
                }
            }
            if chain.len() == vertex_count {
                renumbered.push((index, chain));
            }
        }

        for (index, chain) in renumbered {
            self.note_filled_in(index);
            let before = Arc::clone(&self.entities[index]);
            let polyline = before.common().handle;
            self.record_entity_before(polyline, Some(before));
            let entity = Arc::make_mut(&mut self.entities[index]);
            let stored = entity.common_mut().raw_record.take(); // the stored bytes lack the new ids
            assigned.push(vertex_ids::Numbered { polyline, from_record: false, stored });
            if let EntityType::LwPolyline(polyline) = entity {
                for (vertex, id) in polyline.vertices.iter_mut().zip(chain) {
                    vertex.vertex_id = id;
                }
            }
        }
        assigned
    }

    /// Re-point name-based references at the entries `resync_keys` moved.
    ///
    /// A pair is applied only when the old name no longer resolves in its
    /// table: if some other entry still owns that name, references to it are
    /// legitimate and must stay put.
    fn apply_table_renames(
        &mut self,
        layers: &[(String, String)],
        line_types: &[(String, String)],
        text_styles: &[(String, String)],
    ) {
        // The stored key is already normalized; strip any duplicate-name suffix
        // `add_allow_duplicate` appended so the lookup key is comparable.
        let resolvable = |pairs: &[(String, String)], exists: &dyn Fn(&str) -> bool| {
            let map: HashMap<String, String> = pairs
                .iter()
                .filter_map(|(old_key, new_name)| {
                    let old = old_key.split('\u{0}').next().unwrap_or(old_key);
                    (!exists(old) && normalize_name(new_name) != old)
                        .then(|| (old.to_string(), new_name.clone()))
                })
                .collect();
            map
        };
        let layer_renames = resolvable(layers, &|name| self.layers.contains(name));
        let linetype_renames = resolvable(line_types, &|name| self.line_types.contains(name));
        let style_renames = resolvable(text_styles, &|name| self.text_styles.contains(name));
        if layer_renames.is_empty() && linetype_renames.is_empty() && style_renames.is_empty() {
            return;
        }

        if let Some(name) = layer_renames.get(&normalize_name(&self.header.current_layer_name)) {
            self.header.current_layer_name = name.clone();
        }
        if let Some(name) =
            linetype_renames.get(&normalize_name(&self.header.current_linetype_name))
        {
            self.header.current_linetype_name = name.clone();
        }
        if let Some(name) = style_renames.get(&normalize_name(&self.header.current_text_style_name))
        {
            self.header.current_text_style_name = name.clone();
        }

        for index in 0..self.entities.len() {
            let common = self.entities[index].common();
            let layer = layer_renames.get(&normalize_name(&common.layer));
            let linetype = linetype_renames.get(&normalize_name(&common.linetype));
            if layer.is_none() && linetype.is_none() {
                continue;
            }
            let layer = layer.cloned();
            let linetype = linetype.cloned();
            let common = Arc::make_mut(&mut self.entities[index]).common_mut();
            if let Some(name) = layer {
                common.layer = name;
            }
            if let Some(name) = linetype {
                common.linetype = name;
            }
            common.raw_record = None;
        }

        // A layer's own linetype reference is a name too.
        for layer in self.layers.iter_mut() {
            if let Some(name) = linetype_renames.get(&normalize_name(&layer.line_type)) {
                layer.line_type = name.clone();
            }
        }
    }

    /// Whether any symbol-table entry was renamed in place and is now
    /// unreachable under its own name. See [`resync_table_keys`](Self::resync_table_keys).
    pub fn has_stale_table_keys(&self) -> bool {
        macro_rules! stale {
            ($table:expr) => {
                $table.has_stale_keys()
            };
        }
        stale!(self.layers)
            || stale!(self.line_types)
            || stale!(self.text_styles)
            || stale!(self.dim_styles)
            || stale!(self.app_ids)
            || stale!(self.views)
            || stale!(self.vports)
            || stale!(self.ucss)
            || stale!(self.vx_table)
            || stale!(self.block_records)
    }

    /// Assigns fresh handles to every symbol-table entry that still carries
    /// a NULL handle.
    ///
    /// DWG table records must each carry a real handle - a record written
    /// with handle 0 is dropped by the handle map and disappears from the
    /// re-opened drawing. Programmatically added entries (e.g.
    /// `Layer::new` + `layers.add`) arrive without one, so the DWG writer
    /// calls this on a cloned document before writing (issue #51/#64
    /// class of bug).
    pub fn assign_table_entry_handles(&mut self) {
        self.give_table_entry_handles(|document| Some(document.allocate_handle()));
    }

    /// [`assign_table_entry_handles`](Self::assign_table_entry_handles) with
    /// the handles that `give` has, and only as long as it has one.
    pub(crate) fn give_table_entry_handles(&mut self, give: impl Fn(&mut Self) -> Option<Handle>) {
        let mut missing_handles: Vec<(&'static str, String)> = Vec::new();
        macro_rules! collect_missing {
            ($tag:literal, $table:expr) => {
                for entry in $table.iter() {
                    if entry.handle().is_null() {
                        missing_handles.push(($tag, entry.name().to_string()));
                    }
                }
            };
        }
        collect_missing!("layers", self.layers);
        collect_missing!("line_types", self.line_types);
        collect_missing!("text_styles", self.text_styles);
        collect_missing!("dim_styles", self.dim_styles);
        collect_missing!("app_ids", self.app_ids);
        collect_missing!("views", self.views);
        collect_missing!("vports", self.vports);
        collect_missing!("ucss", self.ucss);
        collect_missing!("vx_table", self.vx_table);
        collect_missing!("block_records", self.block_records);

        for (tag, name) in missing_handles.drain(..) {
            let Some(new) = give(self) else { break };
            macro_rules! apply_missing {
                ($t:literal, $table:expr) => {
                    if tag == $t {
                        if let Some(entry) = $table.get_mut(&name) {
                            entry.set_handle(new);
                        }
                    }
                };
            }
            apply_missing!("layers", self.layers);
            apply_missing!("line_types", self.line_types);
            apply_missing!("text_styles", self.text_styles);
            apply_missing!("dim_styles", self.dim_styles);
            apply_missing!("app_ids", self.app_ids);
            apply_missing!("views", self.views);
            apply_missing!("vports", self.vports);
            apply_missing!("ucss", self.ucss);
            apply_missing!("vx_table", self.vx_table);
            apply_missing!("block_records", self.block_records);
        }
    }

    /// 1. Assigns owner handles on model-space entities (owner = model space
    ///    block record handle) when the entity has no owner set.
    /// 2. Assigns owner handles on block-owned entities (owner = the block
    ///    record handle) when the entity has no owner set.
    /// 3. Updates `next_handle` to be above the maximum handle seen in the
    ///    document so that subsequent `allocate_handle()` calls produce unique
    ///    values.
    ///
    /// Call this once after loading (the DXF reader calls it automatically).
    pub fn resolve_references(&mut self) {
        self.resolve_references_giving(false);
    }

    /// [`resolve_references`](Self::resolve_references), for a repair with
    /// `if_left`: a record that needs a new handle then stays as it is where
    /// none is left to give. Returns the objects that gave way to another
    /// record with their handle, each by its old one and its new one.
    pub(crate) fn resolve_references_giving(&mut self, if_left: bool) -> Vec<(Handle, Handle)> {
        self.synchronize_handle_allocator();

        // --- 1. Find the max handle in use across the whole document ---
        let mut max_handle: u64 = self.next_handle;

        // Check entities
        for entity in self.entities.iter() {
            let h = entity.common().handle.value();
            if h >= max_handle {
                max_handle = number_after(h, if_left);
            }
        }

        // Check objects
        #[expect(clippy::iter_over_hash_type, reason = "takes a maximum")]
        for handle in self.objects.keys() {
            let h = handle.value();
            if h >= max_handle {
                max_handle = number_after(h, if_left);
            }
        }

        // Check block record handles
        for br in self.block_records.iter() {
            let h = br.handle.value();
            if h >= max_handle {
                max_handle = number_after(h, if_left);
            }
            for eh in &br.entity_handles {
                let h = eh.value();
                if h >= max_handle {
                    max_handle = number_after(h, if_left);
                }
            }
        }

        // Check table entries — without this, object handle remapping in
        // section 1d can assign handles that collide with table entry handles.
        macro_rules! scan_table {
            ($tbl:expr) => {
                for e in $tbl.iter() {
                    let h = e.handle().value();
                    if h >= max_handle {
                        max_handle = number_after(h, if_left);
                    }
                }
            };
        }
        scan_table!(self.layers);
        scan_table!(self.line_types);
        scan_table!(self.text_styles);
        scan_table!(self.dim_styles);
        scan_table!(self.app_ids);
        scan_table!(self.views);
        scan_table!(self.vports);
        scan_table!(self.ucss);
        scan_table!(self.vx_table);

        self.next_handle = max_handle;

        // --- 1a. Assign handles to records the file left without one ---
        // Handle-less sources (R12 and earlier carry no handle records at
        // all) leave table entries and objects with NULL handles; writing
        // them would emit invalid `5 / 0` handle records that CAD
        // applications reject (issue #51 comment by Apicqq). Entities
        // already receive handles in `add_entity`, so only table entries
        // and objects need this pass. Running after the max-handle scan
        // above keeps the fresh handles clear of file-sourced ones.
        let mut missing_handles: Vec<(&'static str, String)> = Vec::new();
        macro_rules! collect_missing {
            ($tag:literal, $table:expr) => {
                for entry in $table.iter() {
                    if entry.handle().is_null() {
                        missing_handles.push(($tag, entry.name().to_string()));
                    }
                }
            };
        }
        collect_missing!("layers", self.layers);
        collect_missing!("line_types", self.line_types);
        collect_missing!("text_styles", self.text_styles);
        collect_missing!("dim_styles", self.dim_styles);
        collect_missing!("app_ids", self.app_ids);
        collect_missing!("views", self.views);
        collect_missing!("vports", self.vports);
        collect_missing!("ucss", self.ucss);
        collect_missing!("vx_table", self.vx_table);
        collect_missing!("block_records", self.block_records);
        let null_object_keys: Vec<Handle> = self
            .objects
            .keys()
            .filter(|handle| handle.is_null())
            .copied()
            .collect();
        // Objects whose record handle is NULL but whose map key is valid:
        // align the record with its key (the key is the object's identity).
        let misaligned_object_keys: Vec<Handle> = self
            .objects
            .iter()
            .filter(|(key, object)| !key.is_null() && object.has_null_handle())
            .map(|(key, _)| *key)
            .collect();

        let give = |document: &mut Self| {
            if if_left {
                document.allocate_handle_if_left()
            } else {
                Some(document.allocate_handle())
            }
        };
        for (tag, name) in missing_handles.drain(..) {
            let Some(new) = give(self) else { break };
            macro_rules! apply_missing {
                ($t:literal, $table:expr) => {
                    if tag == $t {
                        if let Some(entry) = $table.get_mut(&name) {
                            entry.set_handle(new);
                        }
                    }
                };
            }
            apply_missing!("layers", self.layers);
            apply_missing!("line_types", self.line_types);
            apply_missing!("text_styles", self.text_styles);
            apply_missing!("dim_styles", self.dim_styles);
            apply_missing!("app_ids", self.app_ids);
            apply_missing!("views", self.views);
            apply_missing!("vports", self.vports);
            apply_missing!("ucss", self.ucss);
            apply_missing!("vx_table", self.vx_table);
            apply_missing!("block_records", self.block_records);
        }
        for _ in null_object_keys.iter() {
            let Some(new) = give(self) else { break };
            if let Some(mut object) = self.objects.remove(&Handle::NULL) {
                object.set_handle(new);
                self.objects.insert(new, object);
            }
        }
        for key in misaligned_object_keys {
            if let Some(object) = self.objects.get_mut(&key) {
                object.set_handle(key);
            }
        }

        // --- 1a-bis. The ACAD RegApp record must be the first APPID entry ---
        // Applications map XDATA applications by table index and require the
        // ACAD record at index 0 (issue #51 BricsCAD audit: "RegApp ACAD has
        // invalid index 1"). A DWG that was read keeps the order of its list.
        if !self
            .app_ids
            .iter()
            .next()
            .is_some_and(|entry| entry.name().eq_ignore_ascii_case("ACAD"))
            && self.app_ids.acad_goes_first()
        {
            let acad = self.app_ids.remove("ACAD").unwrap();
            let previous = std::mem::take(&mut self.app_ids);
            self.app_ids.set_handle(previous.handle());
            self.app_ids.add_or_replace(acad);
            for entry in previous.iter() {
                self.app_ids.add_or_replace(entry.clone());
            }
        }

        // --- 1b. Resolve table handle collisions ---
        // Collect ALL handles used by entries, entities, and objects so we can
        // detect when a table control handle collides with ANY of them.
        let mut used_handles = HashSet::new();
        for e in self.layers.iter() {
            if !e.handle().is_null() {
                used_handles.insert(e.handle().value());
            }
        }
        for e in self.line_types.iter() {
            if !e.handle().is_null() {
                used_handles.insert(e.handle().value());
            }
        }
        for e in self.text_styles.iter() {
            if !e.handle().is_null() {
                used_handles.insert(e.handle().value());
            }
        }
        for e in self.vports.iter() {
            if !e.handle().is_null() {
                used_handles.insert(e.handle().value());
            }
        }
        for e in self.views.iter() {
            if !e.handle().is_null() {
                used_handles.insert(e.handle().value());
            }
        }
        for e in self.ucss.iter() {
            if !e.handle().is_null() {
                used_handles.insert(e.handle().value());
            }
        }
        for e in self.app_ids.iter() {
            if !e.handle().is_null() {
                used_handles.insert(e.handle().value());
            }
        }
        for e in self.dim_styles.iter() {
            if !e.handle().is_null() {
                used_handles.insert(e.handle().value());
            }
        }
        for e in self.vx_table.iter() {
            if !e.handle().is_null() {
                used_handles.insert(e.handle().value());
            }
        }
        for e in self.block_records.iter() {
            if !e.handle().is_null() {
                used_handles.insert(e.handle().value());
            }
        }
        for e in self.entities.iter() {
            if !matches!(e.as_ref(), EntityType::Block(_) | EntityType::BlockEnd(_)) {
                let h = e.common().handle.value();
                if h > 0 {
                    used_handles.insert(h);
                }
            }
        }
        // The records inside a compound entity (attributes, vertices, faces, SEQEND) are the
        // file's too. Only those another record may have to give way to are kept, since a
        // drawing can hold millions of vertices.
        let part_handles = {
            let mut movable: HashSet<u64> = self.objects.keys().map(|h| h.value()).collect();
            movable.extend(self.app_ids.iter().map(|e| e.handle().value()));
            movable.extend(self.block_records.iter().flat_map(|br| {
                [br.block_entity_handle.value(), br.block_end_handle.value()]
            }));
            movable.extend([
                self.vports.handle().value(),
                self.line_types.handle().value(),
                self.layers.handle().value(),
                self.text_styles.handle().value(),
                self.views.handle().value(),
                self.ucss.handle().value(),
                self.app_ids.handle().value(),
                self.dim_styles.handle().value(),
                self.block_records.handle().value(),
                self.vx_table.handle().value(),
            ]);
            movable.remove(&0);
            let mut found: HashSet<u64> = HashSet::new();
            for e in &self.entities {
                found.extend(
                    part_commons(e)
                        .map(|c| c.handle)
                        .chain(subentity_records(e).map(|(h, _)| h))
                        .map(|h| h.value())
                        .filter(|h| movable.contains(h)),
                );
            }
            found
        };
        used_handles.extend(&part_handles);
        // Snapshot the handles used by NON-object records. Object keys are
        // unique in `self.objects`, so an object can only truly collide with a
        // record of a different kind (entity, table entry, block record). The
        // object-collision pass (1d) must decide against THIS set — using the
        // full `used_handles` (which also contains every object handle, added
        // just below) makes the check trivially true and remaps every object,
        // orphaning entity->object links like Underlay/RasterImage definitions.
        let non_object_used = used_handles.clone();
        #[expect(clippy::iter_over_hash_type, reason = "fills a set")]
        for h in self.objects.keys() {
            let v = h.value();
            if v > 0 {
                used_handles.insert(v);
            }
        }

        // Reassign any table control handle that collides with a used handle
        macro_rules! renew_control {
            ($table:expr, $control:expr) => {
                if used_handles.contains(&$table.handle().value()) {
                    let seed = &mut self.header.handle_seed;
                    if let Some(h) = take_handle(&mut self.next_handle, seed, &self.dwg_read_notes, if_left) {
                        $table.set_handle(h);
                        $control = h;
                    }
                }
            };
        }
        renew_control!(self.vports, self.header.vport_control_handle);
        renew_control!(self.line_types, self.header.linetype_control_handle);
        renew_control!(self.layers, self.header.layer_control_handle);
        renew_control!(self.text_styles, self.header.style_control_handle);
        renew_control!(self.views, self.header.view_control_handle);
        renew_control!(self.ucss, self.header.ucs_control_handle);
        renew_control!(self.app_ids, self.header.appid_control_handle);
        renew_control!(self.dim_styles, self.header.dimstyle_control_handle);
        renew_control!(self.block_records, self.header.block_control_handle);
        renew_control!(self.vx_table, self.header.vpent_hdr_control_handle);

        // --- 1c. Resolve missing or colliding BLOCK/ENDBLK handles ---
        // Reserve table controls as well as entry/entity/object identities,
        // then reserve each marker as it is accepted. This catches collisions
        // between two markers, not just marker-to-record collisions.
        for handle in [
            self.vports.handle(),
            self.line_types.handle(),
            self.layers.handle(),
            self.text_styles.handle(),
            self.views.handle(),
            self.ucss.handle(),
            self.app_ids.handle(),
            self.dim_styles.handle(),
            self.block_records.handle(),
            self.vx_table.handle(),
        ] {
            if !handle.is_null() {
                used_handles.insert(handle.value());
            }
        }
        let mut marker_remaps = Vec::new();
        for br in self.block_records.iter_mut() {
            let old_block_handle = br.block_entity_handle;
            if br.block_entity_handle.is_null()
                || used_handles.contains(&br.block_entity_handle.value())
            {
                let seed = &mut self.header.handle_seed;
                if let Some(h) = take_handle(&mut self.next_handle, seed, &self.dwg_read_notes, if_left) {
                    br.block_entity_handle = h;
                }
            }
            if old_block_handle != br.block_entity_handle {
                marker_remaps.push((old_block_handle, br.block_entity_handle, br.handle, true));
            }
            used_handles.insert(br.block_entity_handle.value());

            let old_end_handle = br.block_end_handle;
            if br.block_end_handle.is_null() || used_handles.contains(&br.block_end_handle.value())
            {
                let seed = &mut self.header.handle_seed;
                if let Some(h) = take_handle(&mut self.next_handle, seed, &self.dwg_read_notes, if_left) {
                    br.block_end_handle = h;
                }
            }
            if old_end_handle != br.block_end_handle {
                marker_remaps.push((old_end_handle, br.block_end_handle, br.handle, false));
            }
            used_handles.insert(br.block_end_handle.value());
        }
        for (old_handle, new_handle, owner, is_block) in marker_remaps {
            if old_handle.is_null() {
                continue;
            }
            let Some(index) = self.entities.iter().position(|entity| {
                entity.common().handle == old_handle
                    && if is_block {
                        matches!(entity.as_ref(), EntityType::Block(_))
                    } else {
                        matches!(entity.as_ref(), EntityType::BlockEnd(_))
                    }
            }) else {
                continue;
            };
            let marker = Arc::make_mut(&mut self.entities[index]);
            marker.common_mut().handle = new_handle;
            marker.common_mut().owner_handle = owner;
            marker.common_mut().raw_record = None; // the stored bytes hold the old handle
            self.dwg_stated_forms.forget(old_handle);
            self.entity_index.remove(&old_handle);
            if let Some((other_index, _)) = self
                .entities
                .iter()
                .enumerate()
                .find(|(_, entity)| entity.common().handle == old_handle)
            {
                self.entity_index.insert(old_handle, other_index);
            }
            self.entity_index.insert(new_handle, index);
        }

        // --- 1c-bis. Resolve APPID entries that share a handle ---
        // A file can give an application id the handle of another record (an
        // entry of another table, an entity, an object) or of an earlier
        // application id. Writers would emit both under one handle, which
        // CAD applications reject. The model refers to an application id by
        // name only (`ExtendedDataRecord::application_name`), so the APPID
        // entry takes a fresh handle and the other record keeps its own.
        let mut taken: HashSet<u64> = HashSet::new();
        macro_rules! take_table {
            ($tbl:expr) => {
                for e in $tbl.iter() {
                    taken.insert(e.handle().value());
                }
            };
        }
        take_table!(self.layers);
        take_table!(self.line_types);
        take_table!(self.text_styles);
        take_table!(self.dim_styles);
        take_table!(self.views);
        take_table!(self.vports);
        take_table!(self.ucss);
        take_table!(self.vx_table);
        take_table!(self.block_records);
        for e in self.entities.iter() {
            taken.insert(e.common().handle.value());
        }
        taken.extend(&part_handles);
        taken.extend(self.objects.keys().map(|handle| handle.value()));
        for control in [
            self.vports.handle(),
            self.line_types.handle(),
            self.layers.handle(),
            self.text_styles.handle(),
            self.views.handle(),
            self.ucss.handle(),
            self.app_ids.handle(),
            self.dim_styles.handle(),
            self.block_records.handle(),
            self.vx_table.handle(),
        ] {
            taken.insert(control.value());
        }
        let mut next_handle = self.next_handle;
        for entry in self.app_ids.iter_mut() {
            let handle = entry.handle.value();
            if handle != 0 && !taken.insert(handle) {
                let seed = &mut self.header.handle_seed;
                let Some(new) = take_handle(&mut next_handle, seed, &self.dwg_read_notes, if_left) else { break };
                entry.handle = new;
                taken.insert(new.value());
            }
        }
        self.next_handle = next_handle;

        // --- 1d. Resolve object handle collisions ---
        // Dictionary and other objects created by initialize_defaults() may
        // have handles that collide with file-sourced handles.
        let mut remap: Vec<(Handle, Handle)> = Vec::new();
        let mut obj_handles: Vec<Handle> = self.objects.keys().copied().collect();
        obj_handles.sort_by_key(|handle| handle.value());
        for old_h in obj_handles {
            if non_object_used.contains(&old_h.value()) {
                let seed = &mut self.header.handle_seed;
                let Some(new_h) = take_handle(&mut self.next_handle, seed, &self.dwg_read_notes, if_left) else { break };
                remap.push((old_h, new_h));
            }
        }
        for (old_h, new_h) in &remap {
            AsRead::forget_name(&mut self.as_read, *old_h);
            Arc::make_mut(&mut self.as_read).given_handles.insert(*new_h);
            if let Some(mut obj) = self.objects.remove(old_h) {
                obj.set_handle(*new_h);
                // Its bytes state the old handle, and it can be made anew, as in
                // the audit's repair. A text stream in its record, which the
                // library does not hold, is lost.
                if matches!(obj, ObjectType::RegisteredClass(_)) {
                    obj.clear_storage_data();
                }
                self.objects.insert(*new_h, obj);
            }
        }
        // Update cross-references: dictionary entries and owner handles
        if !remap.is_empty() {
            let remap_map: HashMap<u64, Handle> =
                remap.iter().map(|(o, n)| (o.value(), *n)).collect();
            let mut remap_object_handle = |handle: &mut Handle| {
                if let Some(new_handle) = remap_map.get(&handle.value()) {
                    *handle = *new_handle;
                }
            };

            // Update dictionary entry values that reference remapped handles
            #[expect(clippy::iter_over_hash_type, reason = "each value is changed on its own")]
            for obj in self.objects.values_mut() {
                match obj {
                    ObjectType::Dictionary(d) => {
                        if let Some(new_owner) = remap_map.get(&d.owner.value()) {
                            d.owner = *new_owner;
                        }
                        for (_, entry_handle) in d.entries.iter_mut() {
                            if let Some(new_h) = remap_map.get(&entry_handle.value()) {
                                *entry_handle = *new_h;
                            }
                        }
                    }
                    ObjectType::XRecord(x) => {
                        if let Some(new_owner) = remap_map.get(&x.owner.value()) {
                            x.owner = *new_owner;
                        }
                        for reactor in &mut x.reactors {
                            if let Some(new_handle) = remap_map.get(&reactor.value()) {
                                *reactor = *new_handle;
                            }
                        }
                        if let Some(xdictionary) = x.xdictionary_handle.as_mut() {
                            if let Some(new_handle) = remap_map.get(&xdictionary.value()) {
                                *xdictionary = *new_handle;
                            }
                        }
                        for entry in &mut x.entries {
                            if let crate::objects::XRecordValue::Handle(handle) = &mut entry.value {
                                if let Some(new_handle) = remap_map.get(&handle.value()) {
                                    *handle = *new_handle;
                                }
                            }
                        }
                        for reference in &mut x.object_references {
                            if let Some(new_handle) = remap_map.get(&reference.handle.value()) {
                                reference.handle = *new_handle;
                            }
                        }
                    }
                    ObjectType::Layout(l) => {
                        remap_object_handle(&mut l.owner);
                        for reactor in &mut l.reactors {
                            remap_object_handle(reactor);
                        }
                        if let Some(xdictionary) = l.xdictionary_handle.as_mut() {
                            remap_object_handle(xdictionary);
                        }
                        remap_object_handle(&mut l.block_record);
                        remap_object_handle(&mut l.viewport);
                        for viewport in &mut l.viewports {
                            remap_object_handle(viewport);
                        }
                        remap_object_handle(&mut l.base_ucs);
                        remap_object_handle(&mut l.named_ucs);
                        remap_object_handle(&mut l.plot_view_handle);
                        remap_object_handle(&mut l.visual_style_handle);
                        if let Some(codes) = l.raw_plot_settings_codes.as_mut() {
                            for (code, value) in codes {
                                if *code == 333 {
                                    if let Ok(old_handle) = u64::from_str_radix(value, 16) {
                                        if let Some(new_handle) = remap_map.get(&old_handle) {
                                            *value = format!("{:X}", new_handle.value(),);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    ObjectType::PlotSettings(p) => {
                        remap_object_handle(&mut p.owner);
                        for reactor in &mut p.reactors {
                            remap_object_handle(reactor);
                        }
                        if let Some(xdictionary) = p.xdictionary_handle.as_mut() {
                            remap_object_handle(xdictionary);
                        }
                        remap_object_handle(&mut p.plot_view_handle);
                        remap_object_handle(&mut p.visual_style_handle);
                    }
                    ObjectType::MLineStyle(m) => {
                        if let Some(new_owner) = remap_map.get(&m.owner.value()) {
                            m.owner = *new_owner;
                        }
                    }
                    ObjectType::PlaceHolder(p) => {
                        if let Some(new_owner) = remap_map.get(&p.owner.value()) {
                            p.owner = *new_owner;
                        }
                    }
                    ObjectType::DictionaryWithDefault(d) => {
                        if let Some(new_owner) = remap_map.get(&d.owner.value()) {
                            d.owner = *new_owner;
                        }
                        for (_, entry_handle) in d.entries.iter_mut() {
                            if let Some(new_h) = remap_map.get(&entry_handle.value()) {
                                *entry_handle = *new_h;
                            }
                        }
                        // The default entry (code 340) must follow its
                        // object when that object is remapped; leaving it
                        // behind points the dictionary at a handle that no
                        // longer exists (issue #51 comment by Apicqq).
                        if let Some(new_h) = remap_map.get(&d.default_handle.value()) {
                            d.default_handle = *new_h;
                        }
                    }
                    ObjectType::GeoData(g) => {
                        if let Some(new_owner) = remap_map.get(&g.owner.value()) {
                            g.owner = *new_owner;
                        }
                        for reactor in &mut g.reactors {
                            if let Some(new_handle) = remap_map.get(&reactor.value()) {
                                *reactor = *new_handle;
                            }
                        }
                        if let Some(xdictionary) = g.xdictionary_handle.as_mut() {
                            if let Some(new_handle) = remap_map.get(&xdictionary.value()) {
                                *xdictionary = *new_handle;
                            }
                        }
                        if let Some(new_host) = remap_map.get(&g.host_block.value()) {
                            g.host_block = *new_host;
                        }
                    }
                    ObjectType::DynamicBlock(d) => {
                        d.visit_handles_mut(&mut remap_object_handle);
                    }
                    ObjectType::DataObject(d) => {
                        if let Some(new_owner) = remap_map.get(&d.owner.value()) {
                            d.owner = *new_owner;
                        }
                        for reactor in &mut d.reactors {
                            if let Some(new_handle) = remap_map.get(&reactor.value()) {
                                *reactor = *new_handle;
                            }
                        }
                        if let Some(xdictionary) = d.xdictionary_handle.as_mut() {
                            if let Some(new_handle) = remap_map.get(&xdictionary.value()) {
                                *xdictionary = *new_handle;
                            }
                        }
                        match &mut d.data {
                            DataObjectData::BreakData(value) => {
                                if let Some(new_handle) =
                                    remap_map.get(&value.dimension_reference.value())
                                {
                                    value.dimension_reference = *new_handle;
                                }
                                if let Some(new_handle) =
                                    remap_map.get(&value.reserved_reference.value())
                                {
                                    value.reserved_reference = *new_handle;
                                }
                                for reference in &mut value.point_references {
                                    if let Some(new_handle) =
                                        remap_map.get(&reference.subentity_object.value())
                                    {
                                        reference.subentity_object = *new_handle;
                                    }
                                    if let Some(new_handle) =
                                        remap_map.get(&reference.reserved_reference.value())
                                    {
                                        reference.reserved_reference = *new_handle;
                                    }
                                }
                            }
                            DataObjectData::IdBuffer(value) => {
                                for reference in &mut value.object_ids {
                                    if let Some(new_handle) = remap_map.get(&reference.value()) {
                                        *reference = *new_handle;
                                    }
                                }
                            }
                            DataObjectData::LayerIndex(value) => {
                                for entry in &mut value.entries {
                                    if let Some(new_handle) =
                                        remap_map.get(&entry.id_buffer.value())
                                    {
                                        entry.id_buffer = *new_handle;
                                    }
                                }
                            }
                            DataObjectData::CellStyleMap(value) => {
                                for cell in &mut value.cells {
                                    let format = &mut cell.cell_style.content_format;
                                    if let Some(new_handle) =
                                        remap_map.get(&format.text_style.value())
                                    {
                                        format.text_style = *new_handle;
                                    }
                                    for border in &mut cell.cell_style.borders {
                                        if let Some(new_handle) =
                                            remap_map.get(&border.line_type.value())
                                        {
                                            border.line_type = *new_handle;
                                        }
                                    }
                                }
                            }
                            DataObjectData::TableGeometry(value) => {
                                for cell in &mut value.cells {
                                    if let Some(new_handle) =
                                        remap_map.get(&cell.table_geometry.value())
                                    {
                                        cell.table_geometry = *new_handle;
                                    }
                                }
                            }
                            DataObjectData::BreakPointRef
                            | DataObjectData::AcDsRecord
                            | DataObjectData::AcDsSchema
                            | DataObjectData::Dummy
                            | DataObjectData::Index(_)
                            | DataObjectData::LongTransaction
                            | DataObjectData::ObjectPointer
                            | DataObjectData::PartialViewingFilter(_) => {}
                        }
                    }
                    ObjectType::ClassObject(value) => {
                        value.visit_handles_mut(&mut remap_object_handle);
                    }
                    ObjectType::RegisteredClass(value) => {
                        if let Some(new_handle) = remap_map.get(&value.owner.value()) {
                            value.owner = *new_handle;
                        }
                        for reactor in &mut value.reactors {
                            if let Some(new_handle) = remap_map.get(&reactor.value()) {
                                *reactor = *new_handle;
                            }
                        }
                        if let Some(xdictionary) = value.xdictionary_handle.as_mut() {
                            if let Some(new_handle) = remap_map.get(&xdictionary.value()) {
                                *xdictionary = *new_handle;
                            }
                        }
                        for property in &mut value.properties {
                            if let crate::objects::SemanticPropertyValue::Handle(handle) =
                                &mut property.value
                            {
                                if let Some(new_handle) = remap_map.get(&handle.value()) {
                                    *handle = *new_handle;
                                }
                            }
                        }
                        for reference in &mut value.object_ids {
                            if let Some(new_handle) = remap_map.get(&reference.handle.value()) {
                                reference.handle = *new_handle;
                            }
                        }
                    }
                    ObjectType::DgnLineStyle(value) => {
                        if let Some(new_handle) = remap_map.get(&value.owner.value()) {
                            value.owner = *new_handle;
                        }
                        for reactor in &mut value.reactors {
                            if let Some(new_handle) = remap_map.get(&reactor.value()) {
                                *reactor = *new_handle;
                            }
                        }
                        if let Some(xdictionary) = value.xdictionary_handle.as_mut() {
                            if let Some(new_handle) = remap_map.get(&xdictionary.value()) {
                                *xdictionary = *new_handle;
                            }
                        }
                        match &mut value.data {
                            crate::objects::DgnLineStyleData::Definition {
                                root_component,
                                properties,
                                ..
                            } => {
                                if let Some(new_handle) = remap_map.get(&root_component.value()) {
                                    *root_component = *new_handle;
                                }
                                for property in properties {
                                    if let crate::objects::SemanticPropertyValue::Handle(handle) =
                                        &mut property.value
                                    {
                                        if let Some(new_handle) = remap_map.get(&handle.value()) {
                                            *handle = *new_handle;
                                        }
                                    }
                                }
                            }
                            crate::objects::DgnLineStyleData::Component {
                                component,
                                properties,
                                ..
                            } => {
                                match component {
                                    crate::objects::DgnLsComponentData::Symbol(value) => {
                                        if let Some(new_handle) =
                                            remap_map.get(&value.block.value())
                                        {
                                            value.block = *new_handle;
                                        }
                                    }
                                    crate::objects::DgnLsComponentData::Compound(value) => {
                                        for entry in &mut value.entries {
                                            if let Some(new_handle) =
                                                remap_map.get(&entry.component.value())
                                            {
                                                entry.component = *new_handle;
                                            }
                                        }
                                    }
                                    crate::objects::DgnLsComponentData::Point(value) => {
                                        if let Some(new_handle) =
                                            remap_map.get(&value.stroke_component.value())
                                        {
                                            value.stroke_component = *new_handle;
                                        }
                                        for symbol in &mut value.symbols {
                                            if let Some(new_handle) =
                                                remap_map.get(&symbol.symbol_component.value())
                                            {
                                                symbol.symbol_component = *new_handle;
                                            }
                                        }
                                    }
                                    crate::objects::DgnLsComponentData::Stroke(_)
                                    | crate::objects::DgnLsComponentData::Internal(_) => {}
                                }
                                for property in properties {
                                    if let crate::objects::SemanticPropertyValue::Handle(handle) =
                                        &mut property.value
                                    {
                                        if let Some(new_handle) = remap_map.get(&handle.value()) {
                                            *handle = *new_handle;
                                        }
                                    }
                                }
                            }
                            crate::objects::DgnLineStyleData::Registered {
                                properties,
                                object_ids,
                                ..
                            } => {
                                for property in properties {
                                    if let crate::objects::SemanticPropertyValue::Handle(handle) =
                                        &mut property.value
                                    {
                                        if let Some(new_handle) = remap_map.get(&handle.value()) {
                                            *handle = *new_handle;
                                        }
                                    }
                                }
                                for reference in object_ids {
                                    if let Some(new_handle) =
                                        remap_map.get(&reference.handle.value())
                                    {
                                        reference.handle = *new_handle;
                                    }
                                }
                            }
                        }
                    }
                    ObjectType::ObjectContextData(value) => {
                        remap_object_handle(&mut value.owner_handle);
                        for reactor in &mut value.reactors {
                            remap_object_handle(reactor);
                        }
                        if let Some(xdictionary) = value.xdictionary_handle.as_mut() {
                            remap_object_handle(xdictionary);
                        }
                        remap_object_handle(&mut value.scale);
                        match &mut value.kind {
                            crate::objects::ObjectContextKind::Dim(dimension) => {
                                remap_object_handle(&mut dimension.block);
                            }
                            crate::objects::ObjectContextKind::HatchView(hatch) => {
                                remap_object_handle(&mut hatch.view);
                            }
                            crate::objects::ObjectContextKind::MTextAttribute(attribute) => {
                                if let Some(context) = attribute.context.as_mut() {
                                    remap_object_handle(&mut context.scale);
                                }
                            }
                            crate::objects::ObjectContextKind::MLeader(context) => {
                                if let Some(handle) = context.text_style_handle.as_mut() {
                                    remap_object_handle(handle);
                                }
                                if let Some(handle) = context.block_content_handle.as_mut() {
                                    remap_object_handle(handle);
                                }
                                if let Some(handle) = context.scale_handle.as_mut() {
                                    remap_object_handle(handle);
                                }
                                for root in &mut context.leader_roots {
                                    for line in &mut root.lines {
                                        if let Some(handle) = line.line_type_handle.as_mut() {
                                            remap_object_handle(handle);
                                        }
                                        if let Some(handle) = line.arrowhead_handle.as_mut() {
                                            remap_object_handle(handle);
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    ObjectType::DictionaryVariable(value) => {
                        remap_object_handle(&mut value.owner_handle);
                    }
                    ObjectType::TableContent(value) | ObjectType::TableTemplate(value) => {
                        value.visit_object_handles_mut(&mut remap_object_handle);
                    }
                    ObjectType::BlockVisibilityParameter(value) => {
                        value.visit_handles_mut(&mut remap_object_handle);
                    }
                    ObjectType::Associative(value) => {
                        value.visit_handles_mut(&mut remap_object_handle);
                    }
                    ObjectType::Field(value) => {
                        value.visit_handles_mut(&mut remap_object_handle);
                    }
                    ObjectType::FieldList(value) => {
                        value.visit_handles_mut(&mut remap_object_handle);
                    }
                    ObjectType::ImageDefinition(value) => {
                        remap_object_handle(&mut value.owner);
                        value.reactors.iter_mut().for_each(&mut remap_object_handle);
                    }
                    ObjectType::ImageDefinitionReactor(value) => {
                        remap_object_handle(&mut value.owner);
                        remap_object_handle(&mut value.image_handle);
                    }
                    ObjectType::ProxyObject(value) => {
                        if let Some(new_handle) = remap_map.get(&value.owner.value()) {
                            value.owner = *new_handle;
                        }
                        for reactor in &mut value.reactors {
                            if let Some(new_handle) = remap_map.get(&reactor.value()) {
                                *reactor = *new_handle;
                            }
                        }
                        if let Some(xdictionary) = value.xdictionary_handle.as_mut() {
                            if let Some(new_handle) = remap_map.get(&xdictionary.value()) {
                                *xdictionary = *new_handle;
                            }
                        }
                        for reference in &mut value.object_ids {
                            if let Some(new_handle) = remap_map.get(&reference.handle.value()) {
                                reference.handle = *new_handle;
                            }
                        }
                    }
                    object => {
                        own_reactors_mut(object).into_iter().flatten().for_each(&mut remap_object_handle);
                    }
                }
            }

            for (old_handle, new_handle) in &remap {
                if let Some(mut value) = self.block_visibility_params.remove(old_handle) {
                    value.visit_handles_mut(&mut remap_object_handle);
                    self.block_visibility_params.insert(*new_handle, value);
                }
                if let Some(mut value) = self.fields.remove(old_handle) {
                    remap_object_handle(&mut value.handle);
                    remap_object_handle(&mut value.owner);
                    for handle in &mut value.objects {
                        remap_object_handle(handle);
                    }
                    self.fields.insert(*new_handle, value);
                }
                if let Some(mut value) = self.context_scales.remove(old_handle) {
                    remap_object_handle(&mut value);
                    self.context_scales.insert(*new_handle, value);
                }
                if let Some(mut value) = self.block_representations.remove(old_handle) {
                    remap_object_handle(&mut value);
                    self.block_representations.insert(*new_handle, value);
                }
                self.move_object_eed(*old_handle, *new_handle);
                self.dwg_read_notes.forget_object(*old_handle);
                if let Some(value) = self.object_xdata.remove(old_handle) {
                    self.object_xdata.insert(*new_handle, value);
                }
                if let Some(mut value) = self.xdic_by_handle.remove(old_handle) {
                    remap_object_handle(&mut value);
                    self.xdic_by_handle.insert(*new_handle, value);
                }
                if let Some(mut values) = self.reactors_by_handle.remove(old_handle) {
                    for handle in &mut values {
                        remap_object_handle(handle);
                    }
                    self.reactors_by_handle.insert(*new_handle, values);
                }
            }
            #[expect(clippy::iter_over_hash_type, reason = "each value is changed on its own")]
            for value in self.block_visibility_params.values_mut() {
                value.visit_handles_mut(&mut remap_object_handle);
            }
            #[expect(clippy::iter_over_hash_type, reason = "each value is changed on its own")]
            for value in self.fields.values_mut() {
                remap_object_handle(&mut value.owner);
                for handle in &mut value.objects {
                    remap_object_handle(handle);
                }
            }
            #[expect(clippy::iter_over_hash_type, reason = "each value is changed on its own")]
            for value in self.context_scales.values_mut() {
                remap_object_handle(value);
            }
            #[expect(clippy::iter_over_hash_type, reason = "each value is changed on its own")]
            for value in self.block_representations.values_mut() {
                remap_object_handle(value);
            }
            #[expect(clippy::iter_over_hash_type, reason = "each value is changed on its own")]
            for value in self.xdic_by_handle.values_mut() {
                remap_object_handle(value);
            }
            #[expect(clippy::iter_over_hash_type, reason = "each value is changed on its own")]
            for values in self.reactors_by_handle.values_mut() {
                for handle in values {
                    remap_object_handle(handle);
                }
            }

            // Update header handles that reference remapped objects
            let header_handles = [
                &mut self.header.named_objects_dict_handle,
                &mut self.header.acad_group_dict_handle,
                &mut self.header.acad_mlinestyle_dict_handle,
                &mut self.header.acad_layout_dict_handle,
                &mut self.header.acad_plotsettings_dict_handle,
                &mut self.header.acad_plotstylename_dict_handle,
                &mut self.header.acad_material_dict_handle,
                &mut self.header.acad_color_dict_handle,
                &mut self.header.acad_visualstyle_dict_handle,
                &mut self.header.current_multiline_style_handle,
                &mut self.header.interference_object_visual_style_handle,
                &mut self.header.interference_viewport_visual_style_handle,
            ];
            for handle in header_handles {
                if let Some(new_h) = remap_map.get(&handle.value()) {
                    *handle = *new_h;
                }
            }

            // Update block record layout references
            for br in self.block_records.iter_mut() {
                if let Some(new_h) = remap_map.get(&br.layout.value()) {
                    br.layout = *new_h;
                }
            }

            for view in self.views.iter_mut() {
                remap_object_handle(&mut view.background_handle);
                remap_object_handle(&mut view.live_section_handle);
                remap_object_handle(&mut view.visual_style_handle);
                remap_object_handle(&mut view.sun_handle);
            }
            for vport in self.vports.iter_mut() {
                remap_object_handle(&mut vport.background_handle);
                remap_object_handle(&mut vport.visual_style_handle);
                remap_object_handle(&mut vport.sun_handle);
            }
            // What the file stated of a reference goes with what it names.
            let stated = &mut self.dwg_stated_forms;
            stated.underlays.values_mut().for_each(|read| remap_object_handle(&mut read.definition));
            stated.materials.values_mut().for_each(|(target, _)| remap_object_handle(target));

            // Update entity -> object references so a genuinely remapped
            // definition object stays linked (RasterImage/Underlay renderers
            // look the definition up by this handle to find the file path).
            for shared in self.entities.iter_mut() {
                // Looked at before it is copied: one that names no moved object
                // stays the entity that was read, with its record.
                let mut names_moved = false;
                for_each_named_object(shared, &mut |handle| {
                    names_moved |= remap_map.contains_key(&handle.value());
                });
                if names_moved {
                    let mut renamed = (**shared).clone();
                    for_each_named_object_mut(&mut renamed, &mut remap_object_handle);
                    *shared = Arc::new(renamed);
                }
            }
        }
        let model_handle = self.header.model_space_block_handle;
        let paper_handle = self.header.paper_space_block_handle;
        // Only the active layout's `*Paper_Space` has the implicit paper
        // mode; inactive `*Paper_SpaceN` entities keep an explicit owner (#123).
        let active_paper = self
            .block_records
            .get("*Paper_Space")
            .map_or(paper_handle, |record| record.handle);

        // Block record entities — set owner handle on entities looked up from
        // the entity map. This MUST run before the model-space default below:
        // an R12 DXF carries no per-entity owner (code 330), so block content
        // starts null-owner; if the model-space default claimed it first, block
        // definitions would leak into model space and their block-local
        // geometry would pile up at the origin.
        for br in self.block_records.iter() {
            let br_handle = br.handle;
            for eh in &br.entity_handles {
                if let Some(&idx) = self.entity_index.get(eh) {
                    let entity = &mut self.entities[idx];
                    if entity.common().owner_handle.is_null() {
                        Arc::make_mut(entity).common_mut().owner_handle = br_handle;
                    }
                }
            }
        }

        // Default owner for anything still unowned after block assignment:
        // paper space when the entity carried the R12 paper-space flag
        // (code 67 → entity_mode 1), model space otherwise.
        for entity in self.entities.iter_mut() {
            let common = entity.common();
            let owner = if !common.owner_handle.is_null() {
                common.owner_handle
            } else if common.entity_mode == Some(1) {
                paper_handle
            } else {
                model_handle
            };
            let mode = Some(if owner == model_handle {
                2
            } else if owner == active_paper {
                1
            } else {
                0
            });
            // A stored record that names its owner outright is right as it is,
            // whichever space that is: the entity stays the one that was read.
            let states_owner = common.raw_record.is_some()
                && common.entity_mode == Some(0)
                && common.owner_handle == owner;
            if !states_owner && (common.owner_handle, common.entity_mode) != (owner, mode) {
                let common = Arc::make_mut(entity).common_mut();
                common.owner_handle = owner;
                common.entity_mode = mode;
            }
        }

        // Paper-space entities — if an entity's owner is the paper space block,
        // the entity is already correctly assigned by the reader.
        // We just skip further assignment here.

        // Cache each RasterImage's file path from its IMAGEDEF object. The OCS
        // renderer reads `RasterImage.file_path`, but DXF stores the path only
        // on the AcDbRasterImageDef object (code 1), so copy it across by the
        // image's definition handle. Mirrors the DWG builder's post-pass; runs
        // after the object-handle remap so definition handles are current.
        let def_paths: HashMap<Handle, String> = self
            .objects
            .iter()
            .filter_map(|(h, o)| match o {
                ObjectType::ImageDefinition(d) if !d.file_name.is_empty() => {
                    Some((*h, d.file_name.clone()))
                }
                _ => None,
            })
            .collect();
        if !def_paths.is_empty() {
            for entity in self.entities.iter_mut() {
                let needs = matches!(&**entity, EntityType::RasterImage(im)
                    if im.file_path.is_empty()
                        && im.definition_handle.is_some_and(|h| def_paths.contains_key(&h)));
                if !needs {
                    continue;
                }
                if let EntityType::RasterImage(im) = Arc::make_mut(entity) {
                    if let Some(p) = im.definition_handle.and_then(|h| def_paths.get(&h)) {
                        im.file_path = p.clone();
                    }
                }
            }
        }
        self.resolve_book_colors();
        self.resolve_xrecord_names();
        self.resolve_table_style_names();
        self.resolve_group_names();
        self.resolve_xrecord_backed_properties();
        if let Some(s) = self.text_styles.iter().find(|s| {
            s.name
                .eq_ignore_ascii_case(&self.header.current_text_style_name)
        }) {
            let is_default_name = self
                .header
                .current_text_style_name
                .eq_ignore_ascii_case("Standard");
            let handle_is_valid_custom = !self.header.current_text_style_handle.is_null()
                && self.text_styles.iter().any(|t| {
                    t.handle == self.header.current_text_style_handle
                        && !t.name.eq_ignore_ascii_case("Standard")
                });
            if !is_default_name || !handle_is_valid_custom {
                self.header.current_text_style_handle = s.handle;
            }
        }
        if let Some(s) = self.dim_styles.iter().find(|s| {
            s.name
                .eq_ignore_ascii_case(&self.header.current_dimstyle_name)
        }) {
            let is_default_name = self
                .header
                .current_dimstyle_name
                .eq_ignore_ascii_case("Standard");
            let handle_is_valid_custom = !self.header.current_dimstyle_handle.is_null()
                && self.dim_styles.iter().any(|d| {
                    d.handle == self.header.current_dimstyle_handle
                        && !d.name.eq_ignore_ascii_case("Standard")
                });
            if !is_default_name || !handle_is_valid_custom {
                self.header.current_dimstyle_handle = s.handle;
            }
        }
        self.header.handle_seed = self.header.handle_seed.max(self.next_handle);
        remap
    }

    pub(crate) fn resolve_book_colors(&mut self) {
        let colors: Vec<(Handle, Color, String, String)> = self
            .objects
            .iter()
            .filter_map(|(handle, object)| match object {
                ObjectType::BookColor(color) => Some((
                    *handle,
                    color.color,
                    color.book_name.clone(),
                    color.color_name.clone(),
                )),
                _ => None,
            })
            .collect();
        if colors.is_empty() {
            return;
        }

        // The colour an entity is to have, where it has another.
        let resolved = |common: &EntityCommon| {
            let (handle, color, book_name, color_name) = common
                .color_book_handle
                .and_then(|handle| colors.iter().find(|entry| entry.0 == handle))
                .or_else(|| {
                    let identity = common.color_name.as_deref()?;
                    let (book_name, color_name) = crate::io::dxf::split_color_book_name(identity);
                    let book_name = book_name.as_deref()?;
                    let color_name = color_name.as_deref()?;
                    colors.iter().find(|entry| {
                        entry.2.eq_ignore_ascii_case(book_name)
                            && entry.3.eq_ignore_ascii_case(color_name)
                    })
                })?;
            let name = crate::io::dxf::join_color_book_name(Some(book_name), Some(color_name));
            let is_other = common.color_book_handle != Some(*handle)
                || common.color != *color
                || common.color_name != name;
            is_other.then_some((*handle, *color, name))
        };
        let resolve = |common: &mut EntityCommon| {
            if let Some((handle, color, name)) = resolved(common) {
                common.color_book_handle = Some(handle);
                common.color = color;
                common.color_name = name;
            }
        };
        let changed = self.entities_mut_where(|entity| {
            resolved(entity.common()).is_some()
                || matches!(entity, EntityType::Insert(insert)
                    if insert.attributes.iter().any(|a| resolved(&a.common).is_some()))
        });
        for entity in changed {
            resolve(entity.common_mut());
            if let EntityType::Insert(insert) = entity {
                for attribute in &mut insert.attributes {
                    resolve(&mut attribute.common);
                }
            }
        }
    }
}

impl EntityAsRead {
    /// Whether the layer that the stored bytes name by its handle is still the
    /// one `entity` says, given the document's `layers` and which of them are
    /// layers of an annotative decomposition.
    ///
    /// Under the name read it is, unless another layer has that name since. A
    /// layer that lost the name in the table alone, or was taken out of it, is
    /// no change of the entity. Under another name it is only where that name
    /// stands for the handle in the bytes, a layer that was renamed, and the
    /// entity is read back under it. The reader gives an entity on the hidden
    /// record of a layer's settings in one viewport the name of that layer, so
    /// the name read can have stood for another record than the handle does,
    /// and a layer can be renamed to a name that is read as another's.
    fn has_same_layer(
        &self,
        entity: &EntityType,
        layers: &Table<Layer>,
        is_decomposed: impl Fn(Handle) -> bool,
    ) -> bool {
        let read = self.entity.common();
        let name = &entity.common().layer;
        match layers.get(name) {
            Some(layer) if *name == read.layer => self.layer == Some(layer.handle),
            Some(layer) => {
                read.layer_handle == Some(layer.handle)
                    && (viewport_override_base_layer(&layer.name).is_none()
                        || is_decomposed(layer.handle))
            }
            None => *name == read.layer,
        }
    }

    /// What differs on `entity`, which stands at `place`, from what was read.
    fn changes(
        &self,
        entity: &EntityType,
        place: &EntityPlace,
        layers: &Table<Layer>,
        is_decomposed: impl Fn(Handle) -> bool,
    ) -> Vec<&'static str> {
        let same_layer = self.has_same_layer(entity, layers, is_decomposed);
        let mut changes = if same_layer && std::ptr::eq(&*self.entity, entity) {
            Vec::new()
        } else {
            stored_entity_changes(&self.entity, entity, same_layer)
        };
        if self.place.blocks != place.blocks {
            changes.push("place in the lists of the blocks");
        }
        if self.place.extension_dictionary != place.extension_dictionary
            && !changes.contains(&"extension dictionary")
        {
            changes.push("extension dictionary");
        }
        changes
    }
}

impl Default for CadDocument {
    fn default() -> Self {
        Self::new()
    }
}

fn valid_symbol_table_name(name: &str) -> bool {
    !name.is_empty()
        && !name.chars().any(|character| {
            character.is_control()
                || matches!(
                    character,
                    '<' | '>' | '/' | '\\' | '"' | ':' | ';' | '?' | '*' | '|' | ',' | '=' | '`'
                )
        })
}

/// Non-graphical objects whose owner chain reaches a handle `is_root` accepts.
pub(crate) fn objects_owned_by(
    document: &CadDocument,
    is_root: impl Fn(Handle) -> bool,
) -> Vec<Handle> {
    document
        .objects
        .keys()
        .copied()
        .filter(|handle| owned_by(document, *handle, &is_root))
        .collect()
}

fn owned_by(document: &CadDocument, mut handle: Handle, is_root: &impl Fn(Handle) -> bool) -> bool {
    for _ in 0..24 {
        let Some(owner) = document.object_owner(handle) else {
            return false;
        };
        if is_root(owner) {
            return true;
        }
        if owner.is_null() || owner == handle {
            return false;
        }
        handle = owner;
    }
    false
}
